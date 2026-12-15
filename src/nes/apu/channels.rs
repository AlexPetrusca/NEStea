// The five NES sound channels, emulated in step with the CPU.
// Reference: https://www.nesdev.org/wiki/APU (and the per-unit pages linked from it).
//
// Timing conventions:
//  - `clock_timer` is called once per CPU cycle for triangle, noise and DMC, and once per *APU* cycle
//    (every other CPU cycle) for the pulses, matching the hardware.
//  - `clock_quarter_frame` / `clock_half_frame` are driven by the frame counter in `apu.rs`.
//  - `output` returns the channel's current 4-bit level (7-bit for DMC), which the mixer combines.

pub const LENGTH_TABLE: [u8; 32] = [
    10, 254, 20, 2, 40, 4, 80, 6, 160, 8, 60, 10, 14, 12, 26, 14,
    12, 16, 24, 18, 48, 20, 96, 22, 192, 24, 72, 26, 16, 28, 32, 30,
];

const DUTY_TABLE: [[u8; 8]; 4] = [
    [0, 1, 0, 0, 0, 0, 0, 0], // 12.5%
    [0, 1, 1, 0, 0, 0, 0, 0], // 25%
    [0, 1, 1, 1, 1, 0, 0, 0], // 50%
    [1, 0, 0, 1, 1, 1, 1, 1], // 25% negated
];

const TRIANGLE_TABLE: [u8; 32] = [
    15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0,
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];

// NTSC periods in CPU cycles
const NOISE_PERIODS: [u16; 16] = [4, 8, 16, 32, 64, 96, 128, 160, 202, 254, 380, 508, 762, 1016, 2034, 4068];
const DMC_RATES: [u16; 16] = [428, 380, 340, 320, 286, 254, 226, 214, 190, 160, 142, 128, 106, 84, 72, 54];

// ---------- shared units ----------

#[derive(Default)]
pub struct LengthCounter {
    enabled: bool,
    pub halt: bool,
    pub value: u8,
}

impl LengthCounter {
    pub fn load(&mut self, index: u8) {
        if self.enabled {
            self.value = LENGTH_TABLE[index as usize & 0x1F];
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.value = 0;
        }
    }

    pub fn clock(&mut self) {
        if !self.halt && self.value > 0 {
            self.value -= 1;
        }
    }

    pub fn is_active(&self) -> bool {
        self.value > 0
    }
}

#[derive(Default)]
pub struct Envelope {
    pub start: bool,
    pub looping: bool,
    pub constant: bool,
    pub period: u8, // also the constant volume
    divider: u8,
    decay: u8,
}

impl Envelope {
    pub fn write(&mut self, data: u8) {
        self.looping = data & 0x20 != 0;
        self.constant = data & 0x10 != 0;
        self.period = data & 0x0F;
    }

    pub fn clock(&mut self) {
        if self.start {
            self.start = false;
            self.decay = 15;
            self.divider = self.period;
        } else if self.divider == 0 {
            self.divider = self.period;
            if self.decay > 0 {
                self.decay -= 1;
            } else if self.looping {
                self.decay = 15;
            }
        } else {
            self.divider -= 1;
        }
    }

    pub fn volume(&self) -> u8 {
        if self.constant { self.period } else { self.decay }
    }
}

// ---------- pulse ----------

pub struct Pulse {
    is_pulse_one: bool, // pulse 1's sweep negates with one's complement, pulse 2 with two's complement
    duty: u8,
    step: u8,
    timer: u16,
    pub timer_period: u16,
    pub envelope: Envelope,
    pub length: LengthCounter,
    sweep_enabled: bool,
    sweep_period: u8,
    sweep_negate: bool,
    sweep_shift: u8,
    sweep_divider: u8,
    sweep_reload: bool,
}

impl Pulse {
    pub fn new(is_pulse_one: bool) -> Self {
        Pulse {
            is_pulse_one, duty: 0, step: 0, timer: 0, timer_period: 0,
            envelope: Envelope::default(), length: LengthCounter::default(),
            sweep_enabled: false, sweep_period: 0, sweep_negate: false, sweep_shift: 0,
            sweep_divider: 0, sweep_reload: false,
        }
    }

    pub fn write(&mut self, register: u8, data: u8) {
        match register {
            0 => {
                self.duty = data >> 6;
                self.length.halt = data & 0x20 != 0;
                self.envelope.write(data);
            }
            1 => {
                self.sweep_enabled = data & 0x80 != 0;
                self.sweep_period = (data >> 4) & 0x07;
                self.sweep_negate = data & 0x08 != 0;
                self.sweep_shift = data & 0x07;
                self.sweep_reload = true;
            }
            2 => self.timer_period = (self.timer_period & 0x0700) | data as u16,
            _ => {
                self.timer_period = (self.timer_period & 0x00FF) | ((data as u16 & 0x07) << 8);
                self.length.load(data >> 3);
                self.step = 0;
                self.envelope.start = true;
            }
        }
    }

    /// Once per APU cycle (every other CPU cycle).
    pub fn clock_timer(&mut self) {
        if self.timer == 0 {
            self.timer = self.timer_period;
            self.step = (self.step + 1) % 8;
        } else {
            self.timer -= 1;
        }
    }

    fn sweep_target(&self) -> u16 {
        let change = self.timer_period >> self.sweep_shift;
        if self.sweep_negate {
            let extra = if self.is_pulse_one { 1 } else { 0 };
            self.timer_period.saturating_sub(change + extra)
        } else {
            self.timer_period + change
        }
    }

    /// The sweep unit silences the channel for very high notes and when the target overflows,
    /// even when the sweep itself is disabled.
    fn is_sweep_muted(&self) -> bool {
        self.timer_period < 8 || self.sweep_target() > 0x7FF
    }

    pub fn clock_half_frame(&mut self) {
        let target = self.sweep_target();
        if self.sweep_divider == 0 && self.sweep_enabled && self.sweep_shift > 0 && !self.is_sweep_muted() {
            self.timer_period = target;
        }
        if self.sweep_divider == 0 || self.sweep_reload {
            self.sweep_divider = self.sweep_period;
            self.sweep_reload = false;
        } else {
            self.sweep_divider -= 1;
        }
        self.length.clock();
    }

    pub fn clock_quarter_frame(&mut self) {
        self.envelope.clock();
    }

    pub fn output(&self) -> u8 {
        if !self.length.is_active() || self.is_sweep_muted() || DUTY_TABLE[self.duty as usize][self.step as usize] == 0 {
            0
        } else {
            self.envelope.volume()
        }
    }
}

// ---------- triangle ----------

#[derive(Default)]
pub struct Triangle {
    step: u8,
    timer: u16,
    pub timer_period: u16,
    pub length: LengthCounter,
    control: bool,
    linear_counter: u8,
    linear_reload_value: u8,
    linear_reload: bool,
}

impl Triangle {
    pub fn write(&mut self, register: u8, data: u8) {
        match register {
            0 => {
                self.control = data & 0x80 != 0;
                self.length.halt = self.control;
                self.linear_reload_value = data & 0x7F;
            }
            1 => {} // unused
            2 => self.timer_period = (self.timer_period & 0x0700) | data as u16,
            _ => {
                self.timer_period = (self.timer_period & 0x00FF) | ((data as u16 & 0x07) << 8);
                self.length.load(data >> 3);
                self.linear_reload = true;
            }
        }
    }

    /// Once per CPU cycle. The sequencer only advances while both counters are non-zero,
    /// so a silenced triangle holds its last level instead of dropping to 0 (avoids clicks).
    pub fn clock_timer(&mut self) {
        if self.timer == 0 {
            self.timer = self.timer_period;
            if self.length.is_active() && self.linear_counter > 0 {
                self.step = (self.step + 1) % 32;
            }
        } else {
            self.timer -= 1;
        }
    }

    pub fn clock_quarter_frame(&mut self) {
        if self.linear_reload {
            self.linear_counter = self.linear_reload_value;
        } else if self.linear_counter > 0 {
            self.linear_counter -= 1;
        }
        if !self.control {
            self.linear_reload = false;
        }
    }

    pub fn clock_half_frame(&mut self) {
        self.length.clock();
    }

    pub fn output(&self) -> u8 {
        if self.timer_period < 2 {
            7 // ultrasonic: real hardware produces a frequency too high to hear, which averages out to mid-level
        } else {
            TRIANGLE_TABLE[self.step as usize]
        }
    }
}

// ---------- noise ----------

pub struct Noise {
    mode: bool,
    period: u16,
    timer: u16,
    shift: u16,
    pub envelope: Envelope,
    pub length: LengthCounter,
}

impl Noise {
    pub fn new() -> Self {
        Noise { mode: false, period: NOISE_PERIODS[0], timer: 0, shift: 1, envelope: Envelope::default(), length: LengthCounter::default() }
    }

    pub fn write(&mut self, register: u8, data: u8) {
        match register {
            0 => {
                self.length.halt = data & 0x20 != 0;
                self.envelope.write(data);
            }
            1 => {} // unused
            2 => {
                self.mode = data & 0x80 != 0;
                self.period = NOISE_PERIODS[data as usize & 0x0F];
            }
            _ => {
                self.length.load(data >> 3);
                self.envelope.start = true;
            }
        }
    }

    /// Once per CPU cycle (the period table is in CPU cycles).
    pub fn clock_timer(&mut self) {
        if self.timer == 0 {
            self.timer = self.period - 1;
            let tap = if self.mode { 6 } else { 1 };
            let feedback = (self.shift & 1) ^ ((self.shift >> tap) & 1);
            self.shift = (self.shift >> 1) | (feedback << 14);
        } else {
            self.timer -= 1;
        }
    }

    pub fn clock_quarter_frame(&mut self) {
        self.envelope.clock();
    }

    pub fn clock_half_frame(&mut self) {
        self.length.clock();
    }

    pub fn output(&self) -> u8 {
        if !self.length.is_active() || self.shift & 1 == 1 {
            0
        } else {
            self.envelope.volume()
        }
    }
}

// ---------- DMC (delta modulation: 1-bit samples read from cartridge memory) ----------

pub struct Dmc {
    pub irq_enabled: bool,
    pub irq_flag: bool,
    looping: bool,
    rate: u16,
    timer: u16,
    pub level: u8,
    sample_address: u16,
    sample_length: u16,
    current_address: u16,
    pub bytes_remaining: u16,
    buffer: Option<u8>,
    shift: u8,
    bits_remaining: u8,
    silent: bool,
}

impl Dmc {
    pub fn new() -> Self {
        Dmc {
            irq_enabled: false, irq_flag: false, looping: false, rate: DMC_RATES[0], timer: 0, level: 0,
            sample_address: 0xC000, sample_length: 1, current_address: 0xC000, bytes_remaining: 0,
            buffer: None, shift: 0, bits_remaining: 8, silent: true,
        }
    }

    pub fn write(&mut self, register: u8, data: u8) {
        match register {
            0 => {
                self.irq_enabled = data & 0x80 != 0;
                if !self.irq_enabled {
                    self.irq_flag = false;
                }
                self.looping = data & 0x40 != 0;
                self.rate = DMC_RATES[data as usize & 0x0F];
            }
            1 => self.level = data & 0x7F,
            2 => self.sample_address = 0xC000 + 64 * data as u16,
            _ => self.sample_length = 16 * data as u16 + 1,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if !enabled {
            self.bytes_remaining = 0;
        } else if self.bytes_remaining == 0 {
            self.restart();
        }
    }

    fn restart(&mut self) {
        self.current_address = self.sample_address;
        self.bytes_remaining = self.sample_length;
    }

    /// The address of the next sample byte, when the DMC wants one. The caller reads it from memory
    /// and passes it to `fill` (the APU can't read cartridge memory itself).
    pub fn fetch_address(&self) -> Option<u16> {
        if self.buffer.is_none() && self.bytes_remaining > 0 { Some(self.current_address) } else { None }
    }

    pub fn fill(&mut self, byte: u8) {
        self.buffer = Some(byte);
        self.current_address = if self.current_address == 0xFFFF { 0x8000 } else { self.current_address + 1 };
        self.bytes_remaining -= 1;
        if self.bytes_remaining == 0 {
            if self.looping {
                self.restart();
            } else if self.irq_enabled {
                self.irq_flag = true;
            }
        }
    }

    /// Once per CPU cycle (the rate table is in CPU cycles).
    pub fn clock_timer(&mut self) {
        if self.timer > 0 {
            self.timer -= 1;
            return;
        }
        self.timer = self.rate - 1;

        if !self.silent {
            if self.shift & 1 == 1 {
                if self.level <= 125 { self.level += 2; }
            } else if self.level >= 2 {
                self.level -= 2;
            }
        }
        self.shift >>= 1;
        self.bits_remaining -= 1;
        if self.bits_remaining == 0 {
            self.bits_remaining = 8;
            match self.buffer.take() {
                Some(byte) => { self.silent = false; self.shift = byte; }
                None => self.silent = true,
            }
        }
    }

    pub fn output(&self) -> u8 {
        self.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_pulse() -> Pulse {
        let mut pulse = Pulse::new(true);
        pulse.length.set_enabled(true);
        pulse
    }

    #[test]
    fn test_length_counter_loads_from_table_and_counts_down() {
        let mut pulse = enabled_pulse();
        pulse.write(0, 0b1001_1111); // 50% duty, constant volume 15, no halt
        pulse.write(2, 0xFD);
        pulse.write(3, 0b0000_1000); // length index 1 -> 254
        assert_eq!(pulse.length.value, 254);
        pulse.clock_half_frame();
        assert_eq!(pulse.length.value, 253);
    }

    #[test]
    fn test_length_counter_ignores_loads_while_channel_disabled() {
        let mut pulse = Pulse::new(true);
        pulse.write(3, 0b0000_1000);
        assert_eq!(pulse.length.value, 0);
    }

    #[test]
    fn test_halted_length_counter_does_not_count() {
        let mut pulse = enabled_pulse();
        pulse.write(0, 0b0010_0000);
        pulse.write(3, 0b0000_1000);
        pulse.clock_half_frame();
        assert_eq!(pulse.length.value, 254);
    }

    #[test]
    fn test_envelope_decays_from_15_and_loops_when_asked() {
        let mut env = Envelope::default();
        env.write(0b0000_0000); // period 0: decay every clock, no loop
        env.start = true;
        env.clock();
        assert_eq!(env.volume(), 15);
        for _ in 0..15 { env.clock(); }
        assert_eq!(env.volume(), 0);
        env.clock();
        assert_eq!(env.volume(), 0); // stays silent without loop

        env.write(0b0010_0000); // loop
        env.clock();
        assert_eq!(env.volume(), 15);
    }

    #[test]
    fn test_constant_volume_ignores_envelope() {
        let mut env = Envelope::default();
        env.write(0b0001_0111);
        env.start = true;
        env.clock();
        assert_eq!(env.volume(), 7);
    }

    #[test]
    fn test_pulse_silenced_by_low_period_and_sweep_overflow() {
        let mut pulse = enabled_pulse();
        pulse.write(0, 0b0111_1111); // 25% duty + constant volume 15 + halt
        pulse.write(3, 0b0000_1000);
        pulse.timer_period = 7;
        assert!(pulse.is_sweep_muted());
        pulse.timer_period = 0x600; // target = 0x600 + (0x600 >> 0) overflows 0x7FF
        assert!(pulse.is_sweep_muted());
        pulse.write(1, 0b0000_0001); // shift 1: target 0x900, still over
        assert!(pulse.is_sweep_muted());
        pulse.timer_period = 0x400;
        pulse.write(1, 0b0000_0001); // target 0x600: fine
        assert!(!pulse.is_sweep_muted());
    }

    #[test]
    fn test_sweep_negate_differs_between_pulse_one_and_two() {
        let mut one = Pulse::new(true);
        let mut two = Pulse::new(false);
        for p in [&mut one, &mut two] {
            p.timer_period = 0x100;
            p.write(1, 0b1000_1001); // enabled, period 0, negate, shift 1
        }
        assert_eq!(one.sweep_target(), 0x100 - 0x80 - 1);
        assert_eq!(two.sweep_target(), 0x100 - 0x80);
    }

    #[test]
    fn test_sweep_updates_period_on_half_frame() {
        let mut pulse = enabled_pulse();
        pulse.timer_period = 0x100;
        pulse.write(1, 0b1000_0001); // enabled, period 0, shift 1, up
        pulse.clock_half_frame(); // reload clock: divider was reset by the write, but it was 0 so it also sweeps
        assert_eq!(pulse.timer_period, 0x180);
    }

    #[test]
    fn test_pulse_duty_sequence_produces_square_wave() {
        let mut pulse = enabled_pulse();
        pulse.write(0, 0b1011_1111); // 50% duty, constant volume 15, halt
        pulse.write(2, 100);
        pulse.write(3, 0b0000_1000);
        let mut highs = 0;
        for _ in 0..8 {
            for _ in 0..=100 { pulse.clock_timer(); }
            if pulse.output() > 0 { highs += 1; }
        }
        assert_eq!(highs, 4);
    }

    #[test]
    fn test_triangle_needs_linear_counter_to_advance() {
        let mut tri = Triangle::default();
        tri.length.set_enabled(true);
        tri.write(0, 0b0000_0100); // linear reload 4, control off
        tri.write(2, 10);
        tri.write(3, 0b0000_1000);
        let start = tri.output();
        for _ in 0..50 { tri.clock_timer(); }
        assert_eq!(tri.output(), start); // linear counter not loaded yet
        tri.clock_quarter_frame(); // loads linear counter
        for _ in 0..11 { tri.clock_timer(); }
        assert_ne!(tri.output(), start);
        for _ in 0..5 { tri.clock_quarter_frame(); }
        let held = tri.output();
        for _ in 0..50 { tri.clock_timer(); }
        assert_eq!(tri.output(), held); // linear counter ran out: holds level
    }

    #[test]
    fn test_noise_lfsr_long_mode_period() {
        let mut noise = Noise::new();
        noise.write(2, 0); // period 4, long mode
        let start = noise.shift;
        let mut steps = 0;
        loop {
            for _ in 0..4 { noise.clock_timer(); }
            steps += 1;
            if noise.shift == start { break; }
        }
        assert_eq!(steps, 32767);
    }

    #[test]
    fn test_noise_lfsr_short_mode_period() {
        let mut noise = Noise::new();
        noise.write(2, 0x80); // short mode: tap bit 6
        for _ in 0..4 * 200 { noise.clock_timer(); } // get onto the short loop
        let start = noise.shift;
        let mut steps = 0;
        loop {
            for _ in 0..4 { noise.clock_timer(); }
            steps += 1;
            if noise.shift == start { break; }
        }
        assert!(steps == 93 || steps == 31, "short mode loop was {}", steps);
    }

    #[test]
    fn test_dmc_plays_bytes_and_raises_irq_at_end() {
        let mut dmc = Dmc::new();
        dmc.write(0, 0x8F); // irq on, fastest rate (54)
        dmc.write(1, 64);
        dmc.write(2, 0); // $C000
        dmc.write(3, 0); // 1 byte
        dmc.set_enabled(true);
        assert_eq!(dmc.fetch_address(), Some(0xC000));
        dmc.fill(0xFF); // all ones: level goes up
        assert!(dmc.irq_flag);
        assert_eq!(dmc.bytes_remaining, 0);
        for _ in 0..54 * 8 * 3 { dmc.clock_timer(); }
        assert!(dmc.output() > 64);
        assert!(dmc.output() <= 127);
    }

    #[test]
    fn test_dmc_loop_restarts_without_irq() {
        let mut dmc = Dmc::new();
        dmc.write(0, 0xC0); // irq + loop
        dmc.write(3, 1); // 17 bytes
        dmc.set_enabled(true);
        for _ in 0..17 {
            let addr = dmc.fetch_address().unwrap();
            dmc.fill(0);
            dmc.buffer = None; // pretend the output unit consumed it
            let _ = addr;
        }
        assert!(!dmc.irq_flag);
        assert_eq!(dmc.bytes_remaining, 17);
        assert_eq!(dmc.fetch_address(), Some(0xC000));
    }
}
