// Runs a test ROM without a window or audio and prints its result.
//
//     cargo run --release --example test_rom -- rom/test/apu_test/*.nes
//
// Understands blargg's test protocol: while running, $6000 holds 0x80 and $6001-$6003 hold DE B0 61;
// when done, $6000 holds the result code (0 = passed) and a message starts at $6004.
//
// Older blargg tests (e.g. sprite_hit_tests_2005.10.05) only show their result on screen and keep the
// code at $F8 (1 = passed, n >= 2 = check n failed). Run those with --result-at-f8:
//
//     cargo run --release --example test_rom -- --result-at-f8 rom/test/sprite_hit_tests/*.nes

use std::path::Path;
use nestea::nes::NES;
use nestea::nes::rom::ROM;

const MAX_CPU_CYCLES: usize = 60 * 1_789_773; // a minute of emulated time
const F8_TEST_CPU_CYCLES: usize = 20 * 1_789_773; // these finish within a few seconds, then loop forever

fn main() {
    let mut paths: Vec<String> = std::env::args().skip(1).collect();
    let result_at_f8 = paths.first().is_some_and(|arg| arg == "--result-at-f8");
    if result_at_f8 { paths.remove(0); }
    if paths.is_empty() {
        eprintln!("usage: test_rom <rom.nes>...");
        std::process::exit(2);
    }
    let mut failures = 0;
    for path in &paths {
        let (passed, message) = if result_at_f8 { run_f8(Path::new(path)) } else { run(Path::new(path)) };
        if !passed { failures += 1; }
        let name = Path::new(path).file_name().unwrap().to_string_lossy();
        println!("{} {}: {}", if passed { "PASS" } else { "FAIL" }, name, message.trim().replace('\n', " | "));
    }
    println!("{}/{} passed", paths.len() - failures, paths.len());
}

fn run(path: &Path) -> (bool, String) {
    let rom = match ROM::from_path(path) {
        Ok(rom) => rom,
        Err(e) => return (false, e),
    };
    let mut nes = NES::new();
    nes.load_rom(&rom);

    let mut reset_requested_at: Option<usize> = None;
    loop {
        let ppu = &mut nes.cpu.memory.ppu;
        if ppu.poll_nmi() {
            ppu.clear_nmi();
            nes.cpu.handle_nmi();
        } else if nes.cpu.memory.ppu.memory.rom.mapper_id == 4 && nes.cpu.memory.ppu.memory.rom.mapper4.poll_irq() {
            nes.cpu.handle_irq();
        } else if nes.cpu.memory.apu.poll_irq() {
            nes.cpu.handle_irq();
        }
        if nes.step().is_err() {
            return (false, format!("emulator stopped (BRK or error) at PC ${:04X}", nes.cpu.program_counter));
        }

        if nes.cpu.cycles % 1024 < 8 {
            let memory = &mut nes.cpu.memory;
            let signature = [memory.read_byte(0x6001), memory.read_byte(0x6002), memory.read_byte(0x6003)];
            if signature == [0xDE, 0xB0, 0x61] {
                match memory.read_byte(0x6000) {
                    0x80 => {}
                    0x81 => {
                        // the test wants a reset; give it a moment, then press reset
                        let at = *reset_requested_at.get_or_insert(nes.cpu.cycles);
                        if nes.cpu.cycles - at > 200_000 {
                            reset_requested_at = None;
                            nes.reset();
                        }
                    }
                    code => return (code == 0, read_message(&mut nes)),
                }
            }
        }
        if nes.cpu.cycles > MAX_CPU_CYCLES {
            return (false, "timed out".to_string());
        }
    }
}

/// Runs an older blargg test for a fixed time, then reads its result code from $F8.
fn run_f8(path: &Path) -> (bool, String) {
    let rom = match ROM::from_path(path) {
        Ok(rom) => rom,
        Err(e) => return (false, e),
    };
    let mut nes = NES::new();
    nes.load_rom(&rom);
    while nes.cpu.cycles < F8_TEST_CPU_CYCLES {
        let ppu = &mut nes.cpu.memory.ppu;
        if ppu.poll_nmi() {
            ppu.clear_nmi();
            nes.cpu.handle_nmi();
        } else if nes.cpu.memory.ppu.memory.rom.mapper_id == 4 && nes.cpu.memory.ppu.memory.rom.mapper4.poll_irq() {
            nes.cpu.handle_irq();
        } else if nes.cpu.memory.apu.poll_irq() {
            nes.cpu.handle_irq();
        }
        if nes.step().is_err() {
            return (false, format!("emulator stopped at PC ${:04X}", nes.cpu.program_counter));
        }
    }
    match nes.cpu.memory.read_byte(0xF8) {
        1 => (true, "passed".to_string()),
        code => (false, format!("failed check #{}", code)),
    }
}

fn read_message(nes: &mut NES) -> String {
    let mut text = String::new();
    for address in 0x6004..0x7000u16 {
        let byte = nes.cpu.memory.read_byte(address);
        if byte == 0 { break; }
        text.push(byte as char);
    }
    text
}
