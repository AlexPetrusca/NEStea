use crate::nes::rom::{Mirroring, ROM};

// PPU memory map
#[macro_export] macro_rules! chr_rom_range { () => {0x0000..=0x1FFF} }
#[macro_export] macro_rules! vram_range { () => {0x2000..=0x3EFF} }
#[macro_export] macro_rules! palletes_ram_range { () => {0x3F00..=0x3FFF} }

pub struct PPUMemory {
    pub memory: [u8; PPUMemory::MEM_SIZE],
    pub rom: ROM,
}

impl PPUMemory {
    pub const MEM_SIZE: usize = 0x4000; // 16kB
    const PALETTE_VALUE_MASK: u8 = 0b0011_1111;
    pub const NAMETABLE_SIZE: usize = 0x03c0;

    pub const CHR_ROM_START: u16 = *chr_rom_range!().start();
    pub const VRAM_START: u16 = *vram_range!().start();
    pub const PALLETES_START: u16 = *palletes_ram_range!().start();

    pub const BACKGROUND_PALLETES_START: u16 = *palletes_ram_range!().start() + 0x01;
    pub const SPRITE_PALLETES_START: u16 = *palletes_ram_range!().start() + 0x11;

    pub fn new() -> Self {
        PPUMemory {
            memory: [0; PPUMemory::MEM_SIZE],
            rom: ROM::new(),
        }
    }

    pub fn load_rom(&mut self, rom: &ROM) {
        self.rom = rom.clone();
    }

    #[inline]
    pub fn read_byte(&self, address: u16) -> u8 {
        let ppu_addr = address % PPUMemory::MEM_SIZE as u16;
        match ppu_addr {
            chr_rom_range!() => {
                self.rom.read_chr_byte(ppu_addr)
            },
            vram_range!() => {
                let mirror_addr = self.mirror_vram_addr(ppu_addr);
                self.memory[mirror_addr as usize]
            },
            palletes_ram_range!() => {
                // palette RAM is 6 bits wide: colors are 0-63 (masked here too, for older save states)
                let mirror_addr = PPUMemory::mirror_palette_addr(ppu_addr);
                self.memory[mirror_addr as usize] & PPUMemory::PALETTE_VALUE_MASK
            },
            _ => {
                panic!("Attempt to read from unmapped PPU memory: 0x{:0>4X}", ppu_addr);
            }
        }
    }


    #[inline]
    pub fn write_byte(&mut self, address: u16, data: u8) {
        let ppu_addr = address % PPUMemory::MEM_SIZE as u16;
        match ppu_addr {
            chr_rom_range!() => {
                self.rom.write_chr_byte(ppu_addr, data)
            },
            vram_range!() => {
                let mirror_addr = self.mirror_vram_addr(ppu_addr);
                self.memory[mirror_addr as usize] = data;
            },
            palletes_ram_range!() => {
                // palette RAM is 6 bits wide: the top 2 bits of the written value are dropped
                let mirror_addr = PPUMemory::mirror_palette_addr(ppu_addr);
                self.memory[mirror_addr as usize] = data & PPUMemory::PALETTE_VALUE_MASK;
            },
            _ => {
                panic!("Attempt to write to unmapped PPU memory: 0x{:0>4X}", ppu_addr);
            }
        }
    }

    #[inline]
    fn mirror_vram_addr(&self, addr: u16) -> u16 {
        let mirrored_addr = addr & 0b0010_1111_1111_1111; // mirror down 0x3000-0x3eff to 0x2000-0x2eff
        let name_table = (mirrored_addr - PPUMemory::VRAM_START) / 0x400; // to the name table index
        match (&self.rom.screen_mirroring, name_table) {
            (Mirroring::Vertical, 2) | (Mirroring::Vertical, 3) => mirrored_addr - 0x800,
            (Mirroring::Horizontal, 1) | (Mirroring::Horizontal, 2) => mirrored_addr - 0x400,
            (Mirroring::Horizontal, 3) => mirrored_addr - 0x800,
            // single-screen: all four nametables show the same 1 KB page
            (Mirroring::OneScreenLower, _) => PPUMemory::VRAM_START + (mirrored_addr & 0x3FF),
            (Mirroring::OneScreenUpper, _) => PPUMemory::VRAM_START + 0x400 + (mirrored_addr & 0x3FF),
            _ => mirrored_addr,
        }
    }

    #[inline]
    fn mirror_palette_addr(ppu_addr: u16) -> u16 {
        let mirror_addr = ppu_addr & 0b0011_1111_0001_1111;
        match mirror_addr {
            0x3F10 => 0x3F00,
            0x3F14 => 0x3F04,
            0x3F18 => 0x3F08,
            0x3F1C => 0x3F0C,
            _ => mirror_addr
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_single_screen_mirroring_maps_all_nametables_to_one_page() {
        for (mirroring, page) in [(Mirroring::OneScreenLower, 0x2000), (Mirroring::OneScreenUpper, 0x2400)] {
            let mut memory = PPUMemory::new();
            memory.rom.screen_mirroring = mirroring;
            for nametable in [0x2000u16, 0x2400, 0x2800, 0x2C00] {
                assert_eq!(memory.mirror_vram_addr(nametable + 0x123), page + 0x123);
            }
        }
    }

    #[test]
    fn test_palette_ram_keeps_only_six_bits() {
        let mut memory = PPUMemory::new();
        memory.write_byte(0x3F11, 0x44); // Silver Surfer writes colors with the top bits set
        assert_eq!(memory.read_byte(0x3F11), 0x04);
        memory.memory[0x3F02] = 0xFF;   // e.g. loaded from an old save state
        assert_eq!(memory.read_byte(0x3F02), 0x3F);
    }

    const BYTE_A: u8 = 0x0a;
    const BYTE_B: u8 = 0x0b;

    // todo: add more tests for memory

    #[test]
    fn test_read_write() {
        let memory = PPUMemory::new();
    }
}