pub mod registers;
pub mod mappers;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use serde::{Serialize, Deserialize};
use crate::nes::cpu::mem::Memory;
use crate::nes::rom::mappers::mapper::Mapper;
use crate::nes::rom::mappers::mapper0::Mapper0;
use crate::nes::rom::mappers::mapper1::Mapper1;
use crate::nes::rom::mappers::mapper2::Mapper2;
use crate::nes::rom::mappers::mapper3::Mapper3;
use crate::nes::rom::mappers::mapper4::Mapper4;
use crate::nes::rom::mappers::mapper66::Mapper66;

#[derive(Serialize, Deserialize,Debug, PartialEq, Clone)]
pub enum Mirroring {
    Vertical,
    Horizontal,
    OneScreenLower,
    OneScreenUpper,
    FourScreen,
}

#[derive(Clone)]
pub struct ROM {
    pub game_title: String,
    pub prg_rom: Vec<u8>,
    pub chr_rom: Vec<u8>,
    pub mapper_id: u8,
    pub is_prg_rom_mirror: bool,
    pub is_chr_ram: bool,
    pub has_save_ram: bool,
    pub screen_mirroring: Mirroring,

    pub mapper0: Mapper0,
    pub mapper1: Mapper1,
    pub mapper2: Mapper2,
    pub mapper3: Mapper3,
    pub mapper4: Mapper4,
    pub mapper66: Mapper66,
}

impl ROM {
    const NES_SIGNATURE: [u8; 4] = [0x4e, 0x45, 0x53, 0x1a];
    pub const SUPPORTED_MAPPERS: [u8; 6] = [0, 1, 2, 3, 4, 66];
    pub const CHR_ROM_PAGE_SIZE: usize = 0x2000; // 8kB
    pub const PRG_ROM_PAGE_SIZE: usize = 0x4000; // 16kB

    pub fn new() -> Self {
        ROM {
            game_title: String::new(),
            prg_rom: Vec::new(),
            chr_rom: Vec::new(),
            mapper_id: 0,
            is_prg_rom_mirror: false,
            is_chr_ram: false,
            has_save_ram: false,
            screen_mirroring: Mirroring::Horizontal,

            mapper0: Mapper0::new(),
            mapper1: Mapper1::new(),
            mapper2: Mapper2::new(),
            mapper3: Mapper3::new(),
            mapper4: Mapper4::new(),
            mapper66: Mapper66::new(),
        }
    }

    /// Loads a .nes file, or the first .nes file inside a .zip.
    pub fn from_path(path: &Path) -> Result<ROM, String> {
        let is_zip = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
        let (buffer, rom_name) = if is_zip {
            ROM::read_zip(path)?
        } else {
            let mut file = File::open(path).map_err(|e| format!("Could not open {}: {}", path.display(), e))?;
            let mut buffer = Vec::new();
            file.read_to_end(&mut buffer).map_err(|e| format!("Could not read {}: {}", path.display(), e))?;
            (buffer, path.to_path_buf())
        };
        let mut rom = ROM::from_buffer(&buffer)?;
        // save states are stored per game title, so a zipped ROM keeps the saves of its unzipped .nes
        rom.game_title = rom_name.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        Ok(rom)
    }

    /// Returns the bytes and name of the first .nes file in a zip archive.
    fn read_zip(path: &Path) -> Result<(Vec<u8>, PathBuf), String> {
        const MAX_ROM_SIZE: u64 = 8 * 1024 * 1024; // far above any NES ROM; guards against zip bombs

        let file = File::open(path).map_err(|e| format!("Could not open {}: {}", path.display(), e))?;
        let mut archive = zip::ZipArchive::new(file)
            .map_err(|e| format!("{} is not a readable zip file: {}", path.display(), e))?;
        for index in 0..archive.len() {
            let entry = archive.by_index(index).map_err(|e| format!("Could not read {}: {}", path.display(), e))?;
            let name = entry.name().map(|n| n.to_string()).unwrap_or_default();
            let is_rom = name.to_ascii_lowercase().ends_with(".nes") && !name.starts_with("__MACOSX/");
            if entry.is_dir() || !is_rom {
                continue;
            }
            if entry.size() > MAX_ROM_SIZE {
                return Err(format!("{} in {} is too large to be a NES ROM", name, path.display()));
            }
            let mut buffer = Vec::new();
            entry.take(MAX_ROM_SIZE).read_to_end(&mut buffer)
                .map_err(|e| format!("Could not unzip {} from {}: {}", name, path.display(), e))?;
            return Ok((buffer, PathBuf::from(name)));
        }
        Err(format!("{} doesn't contain a .nes file", path.display()))
    }

    pub fn from_buffer(raw: &Vec<u8>) -> Result<ROM, String> {
        if raw.len() < 16 || &raw[0..4] != ROM::NES_SIGNATURE {
            return Err("File is not in iNES file format".to_string());
        }

        let ines_ver = (raw[7] >> 2) & 0b0011;
        if ines_ver != 0 {
            return Err("NES2.0 format is not supported".to_string());
        }

        let four_screen = raw[6] & 0b1000 != 0;
        let vertical_mirroring = raw[6] & 0b0001 != 0;

        let prg_rom_size = raw[4] as usize * ROM::PRG_ROM_PAGE_SIZE;
        let chr_rom_size = raw[5] as usize * ROM::CHR_ROM_PAGE_SIZE;

        let has_trainer = raw[6] & 0b0100 != 0;
        let has_save_ram = raw[6] & 0b0010 != 0;
        let prg_rom_start = 16 + if has_trainer { 512 } else { 0 };
        let chr_rom_start = prg_rom_start + prg_rom_size;

        let mut rom = ROM::new();
        rom.mapper_id = (raw[7] & 0b1111_0000) | (raw[6] >> 4);
        if !ROM::SUPPORTED_MAPPERS.contains(&rom.mapper_id) {
            return Err(format!("Mapper {} is not supported yet (supported: 0, 1, 2, 3, 4, 66)", rom.mapper_id));
        }
        if raw.len() < chr_rom_start + chr_rom_size {
            return Err("ROM file is truncated (smaller than its header says)".to_string());
        }
        rom.is_prg_rom_mirror = prg_rom_size == ROM::PRG_ROM_PAGE_SIZE;
        rom.is_chr_ram = chr_rom_size == 0;
        rom.has_save_ram = has_save_ram;
        rom.prg_rom = raw[prg_rom_start..(prg_rom_start + prg_rom_size)].to_vec();
        rom.chr_rom = if rom.is_chr_ram {
            vec![0; ROM::CHR_ROM_PAGE_SIZE]
        } else {
            raw[chr_rom_start..(chr_rom_start + chr_rom_size)].to_vec()
        };
        rom.screen_mirroring = match (four_screen, vertical_mirroring) {
            (true, _) => Mirroring::FourScreen,
            (false, true) => Mirroring::Vertical,
            (false, false) => Mirroring::Horizontal,
        };

        println!("ROM: mapper: {}, trainer: {}, save_ram: {}, screen_mirroring: {:?}, \
            is_prg_rom_mirroring: {}, is_chr_ram: {}, prg_rom_size: 0x{:x}, chr_rom_size: 0x{:x}",
            rom.mapper_id, has_trainer, rom.has_save_ram, rom.screen_mirroring,
            rom.is_prg_rom_mirror, rom.is_chr_ram, prg_rom_size, chr_rom_size);

        return Ok(rom);
    }

    #[inline]
    pub fn read_prg_byte(&mut self, address: u16) -> u8 {
        let mirror_address = self.mirror_prg_address(address);
        match self.mapper_id {
            0 => self.mapper0.read_prg_byte(mirror_address, &self.prg_rom),
            1 => self.mapper1.read_prg_byte(mirror_address, &self.prg_rom),
            2 => self.mapper2.read_prg_byte(mirror_address, &self.prg_rom),
            3 => self.mapper3.read_prg_byte(mirror_address, &self.prg_rom),
            4 => self.mapper4.read_prg_byte(mirror_address, &self.prg_rom),
            66 => self.mapper66.read_prg_byte(mirror_address, &self.prg_rom),
            _ => panic!("Unsupported mapper: {}", self.mapper_id)
        }
    }

    #[inline]
    pub fn write_prg_byte(&mut self, address: u16, data: u8) {
        match self.mapper_id {
            0 => self.mapper0.write_mapper(address, data),
            1 => {
                self.mapper1.write_mapper(address, data);
                self.screen_mirroring = self.mapper1.screen_mirroring.clone();
            },
            2 => self.mapper2.write_mapper(address, data),
            3 => self.mapper3.write_mapper(address, data),
            4 => {
                self.mapper4.write_mapper(address, data);
                self.screen_mirroring = self.mapper4.screen_mirroring.clone();
            },
            66 => self.mapper66.write_mapper(address, data),
            _ => panic!("Attempt to write to Cartridge PRG ROM space: 0x{:0>4X}", address)
        }
    }

    #[inline]
    pub fn read_chr_byte(&self, address: u16) -> u8 {
        match self.mapper_id {
            0 => self.mapper0.read_chr_byte(address, &self.chr_rom),
            1 => self.mapper1.read_chr_byte(address, &self.chr_rom),
            2 => self.mapper2.read_chr_byte(address, &self.chr_rom),
            3 => self.mapper3.read_chr_byte(address, &self.chr_rom),
            4 => self.mapper4.read_chr_byte(address, &self.chr_rom),
            66 => self.mapper66.read_chr_byte(address, &self.chr_rom),
            _ => panic!("Unsupported mapper: {}", self.mapper_id),
        }
    }

    #[inline]
    pub fn write_chr_byte(&mut self, address: u16, data: u8) {
        if self.is_chr_ram {
            self.chr_rom[address as usize] = data;
        } else {
            println!("[WARNING] Attempt to write to Cartridge CHR ROM space: 0x{:0>4X}", address)
        }
    }

    #[inline]
    fn mirror_prg_address(&mut self, address: u16) -> u16 {
        let mut offset = address - Memory::PRG_ROM_START;
        if self.is_prg_rom_mirror && address >= ROM::PRG_ROM_PAGE_SIZE as u16 {
            offset = offset % ROM::PRG_ROM_PAGE_SIZE as u16;
        }
        Memory::PRG_ROM_START + offset
    }

    #[inline]
    pub fn get_prg_bank_count(&self) -> usize {
        self.prg_rom.len() / ROM::PRG_ROM_PAGE_SIZE
    }

    #[inline]
    pub fn get_chr_bank_count(&self) -> usize {
        self.chr_rom.len() / ROM::CHR_ROM_PAGE_SIZE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Smallest valid iNES file: mapper 0, one 16 KB PRG bank, one 8 KB CHR bank.
    fn tiny_rom() -> Vec<u8> {
        let mut rom = vec![0x4e, 0x45, 0x53, 0x1a, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        rom.resize(16 + ROM::PRG_ROM_PAGE_SIZE + ROM::CHR_ROM_PAGE_SIZE, 0xEA);
        rom
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nestea-test-{}-{}", std::process::id(), name))
    }

    #[test]
    fn test_loads_first_nes_file_from_zip_and_skips_macos_junk() {
        let path = temp_path("game.zip");
        write_zip(&path, &[
            ("__MACOSX/._Contra (USA).nes", b"resource fork junk"),
            ("readme.txt", b"hello"),
            ("Contra (USA).nes", &tiny_rom()),
        ]);
        let rom = ROM::from_path(&path);
        std::fs::remove_file(&path).unwrap();
        let rom = rom.unwrap();
        assert_eq!(rom.game_title, "Contra (USA)");
        assert_eq!(rom.prg_rom.len(), ROM::PRG_ROM_PAGE_SIZE);
    }

    #[test]
    fn test_zip_without_a_rom_is_an_error() {
        let path = temp_path("empty.zip");
        write_zip(&path, &[("readme.txt", b"hello")]);
        let result = ROM::from_path(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(result.err().unwrap().contains("doesn't contain a .nes file"));
    }

    #[test]
    fn test_plain_nes_file_still_loads() {
        let path = temp_path("plain.nes");
        std::fs::write(&path, tiny_rom()).unwrap();
        let rom = ROM::from_path(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(rom.unwrap().game_title.ends_with("plain"));
    }
}
