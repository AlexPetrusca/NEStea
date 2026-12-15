use crate::nes::rom::mappers::mapper::Mapper;
use crate::nes::rom::Mirroring;

// Mapper 7 (AxROM: AMROM/ANROM/AOROM, used by Rare games like Battletoads and Solstice).
// One register anywhere in $8000-$FFFF:
//   7  bit  0
//   ---- ----
//   xxxM xPPP
//      |  |||
//      |  +++- Select 32 KB PRG ROM bank for $8000-$FFFF
//      +------ Select 1 KB VRAM page for all 4 nametables (single-screen mirroring)
// CHR is 8 KB of unbanked RAM.
#[derive(Clone)]
pub struct Mapper7 {
    pub prg_bank_select: u8,
    pub screen_mirroring: Mirroring,
}

impl Mapper7 {
    const PRG_BANK_SIZE: usize = 0x8000; // 32 KB

    pub fn new() -> Self {
        Mapper7 {
            prg_bank_select: 0,
            screen_mirroring: Mirroring::OneScreenLower,
        }
    }
}

impl Mapper for Mapper7 {
    fn read_prg_byte(&mut self, address: u16, prg_rom: &Vec<u8>) -> u8 {
        let bank_start = Mapper7::PRG_BANK_SIZE * self.prg_bank_select as usize;
        prg_rom[(bank_start + (address - 0x8000) as usize) % prg_rom.len()]
    }

    fn read_chr_byte(&self, address: u16, chr_rom: &Vec<u8>) -> u8 {
        chr_rom[address as usize % chr_rom.len()]
    }

    fn write_mapper(&mut self, _address: u16, data: u8) {
        self.prg_bank_select = data & 0b0000_0111;
        self.screen_mirroring = if data & 0b0001_0000 == 0 { Mirroring::OneScreenLower } else { Mirroring::OneScreenUpper };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_switches_32kb_prg_banks() {
        let prg_rom: Vec<u8> = (0..4).flat_map(|bank| vec![bank as u8; Mapper7::PRG_BANK_SIZE]).collect();
        let mut mapper = Mapper7::new();
        assert_eq!(mapper.read_prg_byte(0x8000, &prg_rom), 0);
        mapper.write_mapper(0x8000, 0b0000_0010);
        assert_eq!(mapper.read_prg_byte(0x8000, &prg_rom), 2);
        assert_eq!(mapper.read_prg_byte(0xFFFF, &prg_rom), 2);
        mapper.write_mapper(0xC000, 0b0000_0111); // bank 7 on a 4-bank ROM wraps to bank 3
        assert_eq!(mapper.read_prg_byte(0x9000, &prg_rom), 3);
    }

    #[test]
    fn test_selects_single_screen_page() {
        let mut mapper = Mapper7::new();
        assert_eq!(mapper.screen_mirroring, Mirroring::OneScreenLower);
        mapper.write_mapper(0x8000, 0b0001_0000);
        assert_eq!(mapper.screen_mirroring, Mirroring::OneScreenUpper);
        mapper.write_mapper(0x8000, 0b0000_0000);
        assert_eq!(mapper.screen_mirroring, Mirroring::OneScreenLower);
    }
}
