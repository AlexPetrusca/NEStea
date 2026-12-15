// Audio output. The APU (nes/apu.rs) produces one mixed level per CPU cycle; `SampleSink` turns that
// ~1.79 MHz signal into device-rate samples and queues them. The SDL callback (`AudioOutput`) only plays
// back the queue.
//
// Resampling is band-limited so the square waves' overtones above the audible range don't fold back
// as harsh aliasing: the levels are averaged to 4x the output rate, then a windowed-sinc low-pass
// (`Decimator`) removes everything the output rate can't hold before every 4th sample is kept.
// The final tone is either the console's own output stage (`AudioStyle::Authentic`) or a full-range
// response that keeps the bass and treble the console's filters cut (`AudioStyle::FullBass`), turned
// down so switching between the two changes the tone, not the volume.
//
// The emulator paces itself with the display (60 fps) while the sound card has its own clock, so the
// two drift apart slowly. The sink nudges how many CPU cycles go into each sample (by up to 0.5%,
// inaudible) to keep the queue around `TARGET_LATENCY`, and drops audio if it piles up (fast-forward).

use std::collections::VecDeque;
use std::f32::consts::PI;
use std::sync::{Arc, Mutex};
use sdl2::audio::{AudioCallback, AudioDevice, AudioSpecDesired};
use sdl2::AudioSubsystem;

type Queue = Arc<Mutex<VecDeque<f32>>>;

const TARGET_LATENCY: f64 = 0.05; // seconds of audio kept queued
const MAX_RATE_ADJUST: f64 = 0.005;
const FLUSH_EVERY: usize = 256;
const OUTPUT_GAIN: f32 = 1.0;

pub struct AudioOutput {
    queue: Queue,
    last: f32,
}

impl AudioCallback for AudioOutput {
    type Channel = f32;

    fn callback(&mut self, out: &mut [f32]) {
        let mut queue = self.queue.lock().unwrap();
        for sample in out.iter_mut() {
            // on underrun (paused, loading, a slow frame) hold the last level instead of clicking to 0
            self.last = queue.pop_front().unwrap_or(self.last);
            *sample = self.last;
        }
    }
}

pub struct AudioPlayer {
    pub sdl_audio: AudioSubsystem,
    pub spec: AudioSpecDesired,
    pub device: AudioDevice<AudioOutput>,
    queue: Queue,
    sample_rate: u32,
}

impl AudioPlayer {
    pub const FREQ: i32 = 44100;
    pub const LENGTH_LOOKUP: [u16; 32] = [
        10, 254, 20,  2, 40,  4, 80,  6, 160,  8, 60, 10, 14, 12, 26, 14,
        12, 16,  24, 18, 48, 20, 96, 22, 192, 24, 72, 26, 16, 28, 32, 30
    ];

    pub fn new(sdl_audio: AudioSubsystem) -> Self {
        let spec = AudioSpecDesired {
            freq: Some(AudioPlayer::FREQ),
            channels: Some(1),
            samples: Some(512),
        };
        let queue: Queue = Arc::new(Mutex::new(VecDeque::new()));
        let callback_queue = queue.clone();
        let device = sdl_audio.open_playback(None, &spec, |_| {
            AudioOutput { queue: callback_queue, last: 0.0 }
        }).unwrap();
        let sample_rate = device.spec().freq as u32;
        device.resume();
        AudioPlayer { sdl_audio, spec, device, queue, sample_rate }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum AudioStyle {
    /// The console's analog output stage: high-passes at 90 Hz and 440 Hz, low-pass at 14 kHz
    /// (https://www.nesdev.org/wiki/APU_Mixer). Thin bass, soft treble - what a real NES sounds like.
    Authentic,
    /// Only removes the DC offset (below ~20 Hz), keeping full bass and treble. Scaled by
    /// `FULL_BASS_GAIN` to play at about the same loudness as `Authentic`.
    FullBass,
}

/// Without the console's 440 Hz high-pass, music measured 1.6x-5.4x the RMS level of `Authentic`
/// (median ~2x, from the first 40 s of 12 games), so full-bass output is turned down by about 6 dB.
const FULL_BASS_GAIN: f32 = 0.5;

struct OutputFilter {
    style: AudioStyle,
    hp90: HighPass,
    hp440: HighPass,
    lp14k: LowPass,
    dc_blocker: HighPass,
}

impl OutputFilter {
    fn new(sample_rate: f32, style: AudioStyle) -> Self {
        OutputFilter {
            style,
            hp90: HighPass::new(90.0, sample_rate),
            hp440: HighPass::new(440.0, sample_rate),
            lp14k: LowPass::new(14_000.0, sample_rate),
            dc_blocker: HighPass::new(20.0, sample_rate),
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        match self.style {
            AudioStyle::Authentic => self.lp14k.process(self.hp440.process(self.hp90.process(x))),
            AudioStyle::FullBass => self.dc_blocker.process(x) * FULL_BASS_GAIN,
        }
    }
}

const OVERSAMPLE: usize = 4;
const TAPS: usize = 160;

/// Low-pass FIR + downsample by OVERSAMPLE. The kernel is a Blackman-windowed sinc with its cutoff just
/// under the output's Nyquist frequency, so almost nothing above it survives to alias.
struct Decimator {
    kernel: [f32; TAPS],
    history: [f32; 2 * TAPS], // each value is written twice so the newest TAPS values are always contiguous
    position: usize,
    phase: usize,
}

impl Decimator {
    /// `cutoff` as a fraction of the (oversampled) input rate.
    fn new(cutoff: f64) -> Self {
        let mut kernel = [0.0f32; TAPS];
        let middle = (TAPS - 1) as f64 / 2.0;
        let mut sum = 0.0;
        for (i, tap) in kernel.iter_mut().enumerate() {
            let x = i as f64 - middle;
            let sinc = if x == 0.0 { 2.0 * cutoff } else { (2.0 * std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x) };
            let t = i as f64 / (TAPS - 1) as f64;
            let window = 0.42 - 0.5 * (2.0 * std::f64::consts::PI * t).cos() + 0.08 * (4.0 * std::f64::consts::PI * t).cos();
            let value = sinc * window;
            *tap = value as f32;
            sum += value;
        }
        for tap in kernel.iter_mut() {
            *tap /= sum as f32; // unity gain at DC
        }
        Decimator { kernel, history: [0.0; 2 * TAPS], position: 0, phase: 0 }
    }

    /// Takes one oversampled value; returns an output sample every OVERSAMPLE calls.
    #[inline]
    fn push(&mut self, x: f32) -> Option<f32> {
        self.history[self.position] = x;
        self.history[self.position + TAPS] = x;
        self.position = (self.position + 1) % TAPS;
        self.phase += 1;
        if self.phase < OVERSAMPLE {
            return None;
        }
        self.phase = 0;
        let window = &self.history[self.position..self.position + TAPS];
        Some(window.iter().zip(self.kernel.iter()).map(|(a, b)| a * b).sum())
    }
}

struct HighPass { a: f32, prev_in: f32, prev_out: f32 }

impl HighPass {
    fn new(cutoff: f32, sample_rate: f32) -> Self {
        let rc = 1.0 / (2.0 * PI * cutoff);
        let dt = 1.0 / sample_rate;
        HighPass { a: rc / (rc + dt), prev_in: 0.0, prev_out: 0.0 }
    }

    fn process(&mut self, x: f32) -> f32 {
        self.prev_out = self.a * (self.prev_out + x - self.prev_in);
        self.prev_in = x;
        self.prev_out
    }
}

struct LowPass { b: f32, out: f32 }

impl LowPass {
    fn new(cutoff: f32, sample_rate: f32) -> Self {
        let rc = 1.0 / (2.0 * PI * cutoff);
        let dt = 1.0 / sample_rate;
        LowPass { b: dt / (rc + dt), out: 0.0 }
    }

    fn process(&mut self, x: f32) -> f32 {
        self.out += self.b * (x - self.out);
        self.out
    }
}

/// Collects the APU's per-CPU-cycle levels and turns them into audio samples.
pub struct SampleSink {
    queue: Option<Queue>,
    sample_rate: f64,
    cycles_per_subsample: f64,
    cycle_budget: f64,
    sum: f32,
    count: u32,
    decimator: Decimator,
    filter: OutputFilter,
    pending: Vec<f32>,
}

impl SampleSink {
    /// A sink with no audio device (tests, headless runs): samples are computed and dropped.
    pub fn new() -> Self {
        SampleSink::with_queue(None, AudioPlayer::FREQ as f64)
    }

    pub fn for_player(player: &AudioPlayer) -> Self {
        SampleSink::with_queue(Some(player.queue.clone()), player.sample_rate as f64)
    }

    fn with_queue(queue: Option<Queue>, sample_rate: f64) -> Self {
        let cycles_per_subsample = SampleSink::base_cycles_per_subsample(sample_rate);
        // pass up to ~43% of the output rate (19 kHz at 44.1 kHz), stop before its Nyquist (50%)
        let cutoff = 0.43 / OVERSAMPLE as f64;
        SampleSink {
            queue, sample_rate, cycles_per_subsample, cycle_budget: cycles_per_subsample,
            sum: 0.0, count: 0,
            decimator: Decimator::new(cutoff),
            filter: OutputFilter::new(sample_rate as f32, AudioStyle::FullBass),
            pending: Vec::with_capacity(FLUSH_EVERY),
        }
    }

    fn base_cycles_per_subsample(sample_rate: f64) -> f64 {
        crate::nes::apu::APU::CPU_FREQUENCY / (sample_rate * OVERSAMPLE as f64)
    }

    pub fn set_style(&mut self, style: AudioStyle) {
        if self.filter.style != style {
            self.filter = OutputFilter::new(self.sample_rate as f32, style);
        }
    }

    /// Adds one CPU cycle's mixed level. Every ~10 cycles this averages into an oversampled value,
    /// and every 4th of those comes out of the decimator as an audio sample.
    #[inline]
    pub fn push(&mut self, level: f32) {
        self.sum += level;
        self.count += 1;
        self.cycle_budget -= 1.0;
        if self.cycle_budget > 0.0 {
            return;
        }
        let average = self.sum / self.count as f32;
        self.sum = 0.0;
        self.count = 0;
        self.cycle_budget += self.cycles_per_subsample;

        if let Some(sample) = self.decimator.push(average) {
            let sample = self.filter.process(sample) * OUTPUT_GAIN;
            self.pending.push(sample);
            if self.pending.len() >= FLUSH_EVERY {
                self.flush();
            }
        }
    }

    fn flush(&mut self) {
        let Some(queue) = &self.queue else {
            self.pending.clear();
            return;
        };
        let target = (self.sample_rate * TARGET_LATENCY) as usize;
        let fill = {
            let mut queue = queue.lock().unwrap();
            queue.extend(self.pending.drain(..));
            if queue.len() > target * 4 {
                // way ahead (fast-forward, or the device stalled): drop the oldest audio
                let excess = queue.len() - target;
                queue.drain(..excess);
            }
            queue.len()
        };

        // more queued than wanted -> put more CPU cycles into each sample -> produce fewer samples
        let error = ((fill as f64 - target as f64) / target as f64).clamp(-1.0, 1.0);
        self.cycles_per_subsample = SampleSink::base_cycles_per_subsample(self.sample_rate) * (1.0 + MAX_RATE_ADJUST * error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sink_produces_device_rate_samples() {
        let queue: Queue = Arc::new(Mutex::new(VecDeque::new()));
        let mut sink = SampleSink::with_queue(Some(queue.clone()), 44100.0);
        for _ in 0..1_789_773 / 10 { sink.push(0.5); } // a tenth of a second of CPU cycles
        sink.flush();
        let produced = queue.lock().unwrap().len() as i64;
        assert!((produced - 4410).abs() < 40, "produced {}", produced);
    }

    #[test]
    fn test_both_styles_remove_constant_offset() {
        for style in [AudioStyle::Authentic, AudioStyle::FullBass] {
            let mut filter = OutputFilter::new(44100.0, style);
            let mut last = 1.0;
            for _ in 0..44100 { last = filter.process(0.8); }
            assert!(last.abs() < 0.001, "{:?}: DC leaked through: {}", style, last);
        }
    }

    /// Feeds a square wave (one value per CPU cycle) and returns the output's RMS after settling.
    fn square_wave_rms(frequency: f64) -> f32 {
        let queue: Queue = Arc::new(Mutex::new(VecDeque::new()));
        let mut sink = SampleSink::with_queue(Some(queue.clone()), 44100.0);
        let cpu = crate::nes::apu::APU::CPU_FREQUENCY;
        for cycle in 0..(cpu as usize / 2) {
            let phase = (cycle as f64 * frequency / cpu).fract();
            sink.push(if phase < 0.5 { 0.25 } else { 0.0 });
        }
        sink.flush();
        let samples: Vec<f32> = queue.lock().unwrap().iter().skip(4000).copied().collect();
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    #[test]
    fn test_audible_tones_pass_and_ultrasonic_tones_do_not_alias_back() {
        let audible = square_wave_rms(440.0);
        let ultrasonic = square_wave_rms(30_000.0); // inaudible: should come out (nearly) silent
        assert!(audible > 0.8 * 0.125 * FULL_BASS_GAIN, "440 Hz came out too quiet: {}", audible); // a 0..0.25 square has RMS 0.125
        assert!(ultrasonic < audible * 0.02, "30 kHz aliased back: {} vs {}", ultrasonic, audible);
    }

    #[test]
    fn test_sink_drops_backlog_when_far_ahead() {
        let queue: Queue = Arc::new(Mutex::new(VecDeque::new()));
        let mut sink = SampleSink::with_queue(Some(queue.clone()), 44100.0);
        for _ in 0..1_789_773 { sink.push(0.5); } // one second, nobody playing it
        sink.flush();
        assert!(queue.lock().unwrap().len() <= (44100.0 * TARGET_LATENCY) as usize * 4);
    }
}
