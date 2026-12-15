// Runs a test ROM without a window or audio and prints its result.
//
//     cargo run --release --example test_rom -- rom/test/apu_test/*.nes
//
// Understands blargg's test protocol: while running, $6000 holds 0x80 and $6001-$6003 hold DE B0 61;
// when done, $6000 holds the result code (0 = passed) and a message starts at $6004.

use std::path::Path;
use nestea::nes::NES;
use nestea::nes::rom::ROM;

const MAX_CPU_CYCLES: usize = 60 * 1_789_773; // a minute of emulated time

fn main() {
    let paths: Vec<String> = std::env::args().skip(1).collect();
    if paths.is_empty() {
        eprintln!("usage: test_rom <rom.nes>...");
        std::process::exit(2);
    }
    let mut failures = 0;
    for path in &paths {
        let (passed, message) = run(Path::new(path));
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

fn read_message(nes: &mut NES) -> String {
    let mut text = String::new();
    for address in 0x6004..0x7000u16 {
        let byte = nes.cpu.memory.read_byte(address);
        if byte == 0 { break; }
        text.push(byte as char);
    }
    text
}
