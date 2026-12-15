// The APU, emulated in step with the CPU: every CPU cycle clocks the channels and the frame counter,
// mixes the channel levels, and the result is averaged down to the audio device's sample rate.
// The audio thread only plays back what this produces (see util/audio.rs).
// Reference: https://www.nesdev.org/wiki/APU

use sdl2::Sdl;
use crate::nes::apu::channels::{Dmc, Noise, Pulse, Triangle};
use crate::nes::apu::registers::frame_counter::FrameCounterRegister;
use crate::nes::apu::registers::dmc::DMCRegisters;
use crate::nes::apu::registers::noise::NoiseRegisters;
use crate::nes::apu::registers::pulse::PulseRegisters;
use crate::nes::apu::registers::status::StatusRegister;
use crate::nes::apu::registers::triangle::TriangleRegisters;
use crate::util::audio::{AudioPlayer, AudioStyle, SampleSink};

pub mod registers;
pub mod channels;

pub struct APU {
    // raw register values, kept for reads of $4000-$4013
    pub pulse_one: PulseRegisters,
    pub pulse_two: PulseRegisters,
    pub triangle: TriangleRegisters,
    pub noise: NoiseRegisters,
    pub dmc: DMCRegisters,
    pub status: StatusRegister,
    pub frame_counter: FrameCounterRegister,

    // the emulated channels
    pub pulse_one_ch: Pulse,
    pub pulse_two_ch: Pulse,
    pub triangle_ch: Triangle,
    pub noise_ch: Noise,
    pub dmc_ch: Dmc,

    // frame counter (sequencer that clocks envelopes, sweeps and length counters)
    five_step_mode: bool,
    irq_inhibit: bool,
    pub frame_irq: bool,
    frame_cycle: u32,
    frame_reset_delay: u8, // a $4017 write takes effect 3 or 4 CPU cycles later

    // The CPU performs an instruction's memory access and *then* ticks its cycles, but real hardware
    // touches APU registers on the instruction's last cycle. Before such an access the APU runs the
    // cycles that come first (`catch_up`), and the instruction's tick skips them afterwards.
    pre_ticked: u8,

    pub cpu_cycles: usize,
    odd_cycle: bool,

    // output
    pub audio_player: Option<AudioPlayer>,
    sink: SampleSink,
    audio_style: AudioStyle,
    pub mute: bool,
    pub mute_pulse_one: bool,
    pub mute_pulse_two: bool,
    pub mute_triangle: bool,
    pub mute_noise: bool,
    pub mute_dmc: bool,
}

impl APU {
    pub const CPU_FREQUENCY: f64 = 1_789_773.0;

    // frame counter steps, in CPU cycles since the sequence started
    const STEP_1: u32 = 7457;
    const STEP_2: u32 = 14913;
    const STEP_3: u32 = 22371;
    const IRQ_START: u32 = 29828;
    const STEP_4: u32 = 29829;
    const FOUR_STEP_LENGTH: u32 = 29830;
    const STEP_5: u32 = 37281;
    const FIVE_STEP_LENGTH: u32 = 37282;
    const ACCESS_CYCLE: u8 = 3; // cycles before the access cycle of an absolute-addressed load/store

    pub fn new() -> Self {
        Self {
            pulse_one: PulseRegisters::new(),
            pulse_two: PulseRegisters::new(),
            triangle: TriangleRegisters::new(),
            noise: NoiseRegisters::new(),
            dmc: DMCRegisters::new(),
            status: StatusRegister::new(),
            frame_counter: FrameCounterRegister::new(),

            pulse_one_ch: Pulse::new(true),
            pulse_two_ch: Pulse::new(false),
            triangle_ch: Triangle::default(),
            noise_ch: Noise::new(),
            dmc_ch: Dmc::new(),

            five_step_mode: false,
            irq_inhibit: false,
            frame_irq: false,
            frame_cycle: 0,
            frame_reset_delay: 0,
            pre_ticked: 0,

            cpu_cycles: 0,
            odd_cycle: false,

            audio_player: None,
            sink: SampleSink::new(),
            audio_style: AudioStyle::FullBass,
            mute: false,
            mute_pulse_one: false,
            mute_pulse_two: false,
            mute_triangle: false,
            mute_noise: false,
            mute_dmc: false,
        }
    }

    pub fn init_audio_player(&mut self, sdl_context: &Sdl) {
        let audio_subsystem = sdl_context.audio().unwrap();
        let audio_player = AudioPlayer::new(audio_subsystem);
        self.sink = SampleSink::for_player(&audio_player);
        self.sink.set_style(self.audio_style);
        self.audio_player = Some(audio_player);
    }

    pub fn set_audio_style(&mut self, style: AudioStyle) {
        self.audio_style = style;
        self.sink.set_style(style);
    }

    // ---------- register writes ($4000-$4017) ----------

    pub fn write_pulse_one_registers(&mut self, register_idx: u8, data: u8) {
        self.catch_up();
        self.pulse_one.write(register_idx, data);
        self.pulse_one_ch.write(register_idx, data);
    }

    pub fn write_pulse_two_registers(&mut self, register_idx: u8, data: u8) {
        self.catch_up();
        self.pulse_two.write(register_idx, data);
        self.pulse_two_ch.write(register_idx, data);
    }

    pub fn write_triangle_registers(&mut self, register_idx: u8, data: u8) {
        self.catch_up();
        self.triangle.write(register_idx, data);
        self.triangle_ch.write(register_idx, data);
    }

    pub fn write_noise_registers(&mut self, register_idx: u8, data: u8) {
        self.catch_up();
        self.noise.write(register_idx, data);
        self.noise_ch.write(register_idx, data);
    }

    pub fn write_dmc_registers(&mut self, register_idx: u8, data: u8) {
        self.catch_up();
        self.dmc.write(register_idx, data);
        self.dmc_ch.write(register_idx, data);
    }

    /// $4015 write: enable/disable channels. Disabling a channel zeroes its length counter.
    pub fn write_status_register(&mut self, value: u8) {
        self.catch_up();
        self.status.set_value(value & 0b0001_1111);
        self.pulse_one_ch.length.set_enabled(value & 0b0000_0001 != 0);
        self.pulse_two_ch.length.set_enabled(value & 0b0000_0010 != 0);
        self.triangle_ch.length.set_enabled(value & 0b0000_0100 != 0);
        self.noise_ch.length.set_enabled(value & 0b0000_1000 != 0);
        self.dmc_ch.set_enabled(value & 0b0001_0000 != 0);
        self.dmc_ch.irq_flag = false;
    }

    /// $4015 read: which channels are still playing, plus the interrupt flags.
    /// Reading clears the frame interrupt flag.
    pub fn read_status_register(&mut self) -> u8 {
        self.catch_up();
        let value = (self.pulse_one_ch.length.is_active() as u8)
            | (self.pulse_two_ch.length.is_active() as u8) << 1
            | (self.triangle_ch.length.is_active() as u8) << 2
            | (self.noise_ch.length.is_active() as u8) << 3
            | ((self.dmc_ch.bytes_remaining > 0) as u8) << 4
            | (self.frame_irq as u8) << 6
            | (self.dmc_ch.irq_flag as u8) << 7;
        self.frame_irq = false;
        value
    }

    pub fn read_frame_counter_register(&self) -> u8 {
        self.frame_counter.read()
    }

    /// $4017 write: sequencer mode (bit 7) and IRQ inhibit (bit 6). Restarts the sequence;
    /// 5-step mode also clocks the units immediately.
    pub fn write_frame_counter_register(&mut self, value: u8) {
        self.catch_up();
        self.frame_counter.write(value);
        self.five_step_mode = value & 0b1000_0000 != 0;
        self.irq_inhibit = value & 0b0100_0000 != 0;
        if self.irq_inhibit {
            self.frame_irq = false;
        }
        // the sequencer restarts 3 cycles after a write during an APU cycle, 4 after one between them
        self.frame_reset_delay = if self.odd_cycle { 4 } else { 3 };
    }

    fn restart_frame_sequence(&mut self) {
        self.frame_cycle = 0;
        if self.five_step_mode {
            // 5-step mode clocks the units right away
            self.clock_quarter_frame();
            self.clock_half_frame();
        }
    }

    // ---------- interrupts & DMC memory access ----------

    /// Whether the APU is asserting the CPU's IRQ line (frame counter or DMC).
    pub fn poll_irq(&self) -> bool {
        self.frame_irq || self.dmc_ch.irq_flag
    }

    /// Address the DMC needs read next, if any (see `CPU::tick`, which reads it and calls `dmc_fill`).
    pub fn dmc_fetch_address(&self) -> Option<u16> {
        self.dmc_ch.fetch_address()
    }

    pub fn dmc_fill(&mut self, byte: u8) {
        self.dmc_ch.fill(byte);
    }

    // ---------- clocking ----------

    pub fn tick(&mut self, cycles: u8) {
        let remaining = cycles.saturating_sub(self.pre_ticked);
        self.pre_ticked = 0;
        for _ in 0..remaining {
            self.clock_cpu_cycle();
        }
    }

    /// Runs the current instruction's cycles that happen before its register access (see `pre_ticked`).
    fn catch_up(&mut self) {
        if self.pre_ticked == 0 {
            for _ in 0..APU::ACCESS_CYCLE {
                self.clock_cpu_cycle();
            }
            self.pre_ticked = APU::ACCESS_CYCLE;
        }
    }

    pub fn step(&mut self) -> Result<bool, bool> {
        Ok(true) // everything happens in `tick`
    }

    fn clock_cpu_cycle(&mut self) {
        self.cpu_cycles = self.cpu_cycles.wrapping_add(1);

        self.clock_frame_counter();

        self.triangle_ch.clock_timer();
        self.noise_ch.clock_timer();
        self.dmc_ch.clock_timer();
        if self.odd_cycle {
            self.pulse_one_ch.clock_timer();
            self.pulse_two_ch.clock_timer();
        }
        self.odd_cycle = !self.odd_cycle;

        let sample = self.mix();
        self.sink.push(sample);
    }

    fn clock_frame_counter(&mut self) {
        if self.frame_reset_delay > 0 {
            self.frame_reset_delay -= 1;
            if self.frame_reset_delay == 0 {
                self.restart_frame_sequence();
                return;
            }
        }
        self.frame_cycle += 1;
        match (self.frame_cycle, self.five_step_mode) {
            (APU::STEP_1, _) | (APU::STEP_3, _) => self.clock_quarter_frame(),
            (APU::STEP_2, _) => {
                self.clock_quarter_frame();
                self.clock_half_frame();
            }
            (APU::IRQ_START, false) => self.set_frame_irq(),
            (APU::STEP_4, false) => {
                self.clock_quarter_frame();
                self.clock_half_frame();
                self.set_frame_irq();
            }
            (APU::FOUR_STEP_LENGTH, false) => {
                self.set_frame_irq();
                self.frame_cycle = 0;
            }
            (APU::STEP_5, true) => {
                self.clock_quarter_frame();
                self.clock_half_frame();
            }
            (APU::FIVE_STEP_LENGTH, true) => self.frame_cycle = 0,
            _ => {}
        }
    }

    fn set_frame_irq(&mut self) {
        if !self.irq_inhibit {
            self.frame_irq = true;
        }
    }

    fn clock_quarter_frame(&mut self) {
        self.pulse_one_ch.clock_quarter_frame();
        self.pulse_two_ch.clock_quarter_frame();
        self.triangle_ch.clock_quarter_frame();
        self.noise_ch.clock_quarter_frame();
    }

    fn clock_half_frame(&mut self) {
        self.pulse_one_ch.clock_half_frame();
        self.pulse_two_ch.clock_half_frame();
        self.triangle_ch.clock_half_frame();
        self.noise_ch.clock_half_frame();
    }

    /// The NES's non-linear mixer (https://www.nesdev.org/wiki/APU_Mixer), output 0.0..~1.0.
    fn mix(&self) -> f32 {
        if self.mute {
            return 0.0;
        }
        let level = |muted: bool, value: u8| if muted { 0.0 } else { value as f32 };
        let pulse = level(self.mute_pulse_one, self.pulse_one_ch.output()) + level(self.mute_pulse_two, self.pulse_two_ch.output());
        let pulse_out = if pulse == 0.0 { 0.0 } else { 95.88 / (8128.0 / pulse + 100.0) };

        let tnd = level(self.mute_triangle, self.triangle_ch.output()) / 8227.0
            + level(self.mute_noise, self.noise_ch.output()) / 12241.0
            + level(self.mute_dmc, self.dmc_ch.output()) / 22638.0;
        let tnd_out = if tnd == 0.0 { 0.0 } else { 159.79 / (1.0 / tnd + 100.0) };

        pulse_out + tnd_out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_four_step_sequence_raises_frame_irq_unless_inhibited() {
        let mut apu = APU::new();
        apu.tick_many(APU::IRQ_START - 1);
        assert!(!apu.poll_irq());
        apu.tick_many(1);
        assert!(apu.poll_irq());
        assert_eq!(apu.read_status_register() & 0x40, 0x40);
        assert!(!apu.poll_irq()); // reading $4015 acknowledges it

        let mut apu = APU::new();
        apu.write_frame_counter_register(0x40); // inhibit
        apu.tick_many(APU::FOUR_STEP_LENGTH * 2);
        assert!(!apu.poll_irq());
    }

    #[test]
    fn test_five_step_mode_never_raises_frame_irq() {
        let mut apu = APU::new();
        apu.write_frame_counter_register(0x80);
        apu.tick_many(APU::FIVE_STEP_LENGTH * 2);
        assert!(!apu.poll_irq());
    }

    #[test]
    fn test_status_reports_length_counters_and_disable_clears_them() {
        let mut apu = APU::new();
        apu.write_status_register(0b0000_0101); // pulse 1 + triangle
        apu.write_pulse_one_registers(3, 0b0000_1000);
        apu.write_triangle_registers(3, 0b0000_1000);
        apu.write_noise_registers(3, 0b0000_1000); // noise disabled: ignored
        assert_eq!(apu.read_status_register() & 0x0F, 0b0101);
        apu.write_status_register(0b0000_0100);
        assert_eq!(apu.read_status_register() & 0x0F, 0b0100);
    }

    #[test]
    fn test_length_counters_run_out_at_half_frames() {
        let mut apu = APU::new();
        apu.write_status_register(0b0000_0001);
        apu.write_pulse_one_registers(0, 0b0000_0000);
        apu.write_pulse_one_registers(3, 0b0001_1000); // length index 3 -> 2 half frames
        apu.tick_many(APU::STEP_2);
        assert_eq!(apu.read_status_register() & 1, 1);
        apu.tick_many(APU::STEP_4 - APU::STEP_2);
        assert_eq!(apu.read_status_register() & 1, 0);
    }

    #[test]
    fn test_mixer_channel_mutes() {
        let mut apu = APU::new();
        apu.mute_triangle = true; // the idle triangle rests at a non-zero level (a constant the output filter removes)
        assert_eq!(apu.mix(), 0.0);
        apu.write_dmc_registers(1, 127);
        assert!(apu.mix() > 0.0);
        apu.mute_dmc = true;
        assert_eq!(apu.mix(), 0.0);
        apu.mute_dmc = false;
        apu.mute = true;
        assert_eq!(apu.mix(), 0.0);
    }

    impl APU {
        fn tick_many(&mut self, cycles: u32) {
            for _ in 0..cycles {
                self.clock_cpu_cycle();
            }
        }
    }
}
