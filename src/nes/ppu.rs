pub mod mem;
pub mod oam;
pub mod registers;

use crate::nes::io::frame::Frame;
use crate::nes::NES;
use crate::util::bitvec::BitVector;
use crate::nes::ppu::mem::PPUMemory;
use crate::nes::ppu::oam::OAM;
use crate::nes::ppu::registers::addr::AddressRegister;
use crate::nes::ppu::registers::scroll::ScrollRegister;
use crate::nes::ppu::registers::ctrl::ControlRegister;
use crate::nes::ppu::registers::ctrl::ControlFlag::{GenerateNmi, SpriteSize};
use crate::nes::ppu::registers::mask::{MaskFlag, MaskRegister};
use crate::nes::ppu::registers::mask::MaskFlag::{ShowBackground, ShowSprites};
use crate::nes::ppu::registers::scrollctx::ScrollContext;
use crate::nes::ppu::registers::status::StatusRegister;
use crate::nes::ppu::registers::status::StatusFlag::{SpriteZeroHit, VerticalBlank};

pub struct PPU {
    pub addr: AddressRegister,
    pub data: u8,
    pub ctrl: ControlRegister,
    pub status: StatusRegister,
    pub mask: MaskRegister,
    pub scroll: ScrollRegister,
    pub oam_addr: u8,
    pub oam_data: u8,

    // todo:
    //   Sprite data is delayed by one scanline; you must subtract 1 from the sprite's Y
    //   coordinate before writing it here. Hide a sprite by moving it down offscreen, by
    //   writing any values between #$EF-#$FF here. Sprites are never displayed on the first
    //   line of the picture, and it is impossible to place a sprite partially off the top of
    //   the screen.

    pub memory: PPUMemory,
    pub frame: Frame,
    pub oam: OAM,
    pub scroll_ctx: ScrollContext,
    pub data_buffer: u8,

    pub cycles: usize,
    pub scanline: isize,
    pub nmi_flag: bool,

    /// The dot on the current scanline where sprite 0 will hit the background, if it does.
    /// Scanlines are rendered whole when they end, so the hit is predicted when the scanline starts
    /// and the flag is raised once the game reads $2002 at or after that dot (or the scanline ends).
    sprite_zero_hit_dot: Option<usize>,
    /// Whether the current scanline has been drawn yet (see `PPU::RENDER_DOT`).
    scanline_rendered: bool,
    /// Whether the scroll position has advanced past the current scanline yet (at `PPU::RENDER_DOT`).
    scroll_advanced: bool,
    /// Whether the MMC3 scanline counter has been clocked on the current scanline (see `PPU::MMC3_CLOCK_DOT`).
    mapper_clocked: bool,
}

impl PPU {
    const PRE_RENDER_SCANLINE: isize = -1;
    const VISIBLE_SCANLINE_START: isize = 0;
    const VISIBLE_SCANLINE_END: isize = 239;
    const POST_RENDER_SCANLINE: isize = 240;
    const VBLANK_SCANLINE_START: isize = 241;
    const VBLANK_SCANLINE_END: isize = 260;
    const SCANLINE_CYCLES: usize = 341;
    /// A scanline's pixels are output at dots 1-256; it is drawn in one go once they're done. Register
    /// writes after that (in horizontal blank) only affect later scanlines, as on hardware.
    const RENDER_DOT: usize = 256;
    /// The MMC3 counter is clocked when the PPU starts fetching sprite patterns, around dot 260, on
    /// the visible scanlines and the pre-render line (after the game's NMI has set the counter up).
    const MMC3_CLOCK_DOT: usize = 260;
    /// A CPU write lands on the 4th cycle of a STA abs, 3 CPU cycles (9 dots) after `cycles`.
    const WRITE_DOT_DELAY: usize = 9;
    /// Sprite 0 hit timing: a hit at pixel x becomes visible to a $2002 read made at dot
    /// x + SPRITE_ZERO_HIT_DOT_OFFSET, where a read's dot is `cycles` (the start of the reading
    /// instruction) + STATUS_READ_DOT_DELAY. Only their difference matters. blargg's sprite_hit_tests
    /// 09-11 pass for differences of -5..=5 dots; these sit in the middle of that window.
    const SPRITE_ZERO_HIT_DOT_OFFSET: usize = 3;
    const STATUS_READ_DOT_DELAY: usize = 3;

    pub fn new() -> Self {
        Self {
            addr: AddressRegister::new(),
            data: 0,
            ctrl: ControlRegister::new(),
            status: StatusRegister::new(),
            mask: MaskRegister::new(),
            scroll: ScrollRegister::new(),
            oam_addr: 0,
            oam_data: 0,

            memory: PPUMemory::new(),
            frame: Frame::new(),
            oam: OAM::new(),
            scroll_ctx: ScrollContext::new(),
            data_buffer: 0,

            scanline: -1,
            cycles: 0,
            nmi_flag: false,
            sprite_zero_hit_dot: None,
            scanline_rendered: false,
            scroll_advanced: false,
            mapper_clocked: false,
        }
    }

    pub fn tick(&mut self, cycles: u8) {
        self.cycles += 3 * cycles as usize;
    }

    pub fn step(&mut self) -> Result<bool, bool> {
        // usually at most one scanline per CPU instruction, but an OAM DMA stall spans several
        loop {
            let visible = self.scanline >= PPU::VISIBLE_SCANLINE_START && self.scanline <= PPU::VISIBLE_SCANLINE_END;
            if !self.scroll_advanced && self.cycles >= PPU::RENDER_DOT {
                if visible && !self.scanline_rendered {
                    self.render_scanline();
                }
                self.scanline_rendered = true;
                self.scroll_advanced = true;
                if visible {
                    self.advance_scroll();
                }
            }
            if !self.mapper_clocked && self.cycles >= PPU::MMC3_CLOCK_DOT {
                self.mapper_clocked = true;
                if visible || self.scanline == PPU::PRE_RENDER_SCANLINE {
                    self.update_mapper4();
                }
            }
            if self.cycles < PPU::SCANLINE_CYCLES {
                break;
            }

            self.cycles = self.cycles - PPU::SCANLINE_CYCLES;
            self.latch_sprite_zero_hit(usize::MAX); // the scanline is over: any hit on it has happened

            // The scanline that just ended.
            if self.scanline == PPU::PRE_RENDER_SCANLINE {
                self.frame.clear();
            }

            if self.scanline == PPU::VBLANK_SCANLINE_END {
                self.scanline = -1;
            } else {
                self.scanline += 1;
            }

            // The scanline that's starting: its flags change at its first dots.
            if self.scanline == PPU::VBLANK_SCANLINE_START {
                self.status.set(VerticalBlank);
                if self.ctrl.is_set(GenerateNmi) {
                    // NMI is triggered when PPU enters VBLANK state
                    self.set_nmi();
                }
            }

            if self.scanline == PPU::PRE_RENDER_SCANLINE {
                self.clear_nmi();
                self.status.clear(VerticalBlank);
                self.status.clear(SpriteZeroHit);
            }

            self.sprite_zero_hit_dot = self.predict_sprite_zero_hit();
            self.scanline_rendered = false;
            self.scroll_advanced = false;
            self.mapper_clocked = false;
        }

        Ok(true)
    }

    /// Called before the CPU changes something that affects how a scanline looks (PPU registers,
    /// mapper banks). Scanlines are drawn whole, but on hardware a change partway through a line only
    /// affects the pixels after it. So if most of the current line has already been output, draw it now
    /// with the old settings and let the change start on the next line; otherwise it applies to the
    /// whole line. Without this, a game writing near the end of a line (SMB3's title screen IRQ) makes
    /// that line flip between two looks from frame to frame. The scroll position still advances at
    /// dot 256 (`advance_scroll`), after the change, as on hardware.
    pub fn before_mid_scanline_change(&mut self) {
        let visible = self.scanline >= PPU::VISIBLE_SCANLINE_START && self.scanline <= PPU::VISIBLE_SCANLINE_END;
        if visible && !self.scanline_rendered && self.cycles + PPU::WRITE_DOT_DELAY >= PPU::RENDER_DOT / 2 {
            self.scanline_rendered = true;
            self.render_scanline();
        }
    }

    #[inline]
    fn update_mapper4(&mut self) {
        if self.memory.rom.mapper_id != 4 { return }

        if self.mask.is_set(ShowBackground) && self.mask.is_set(ShowSprites) {
            self.memory.rom.mapper4.decrement_irq_counter();
        }
    }

    #[inline]
    pub fn render_scanline(&mut self) {
        self.render_background_scanline();
        self.render_sprites_scanline();
    }

    /// What the PPU does to the scroll position (v) over a visible scanline, applied at dot 256: the
    /// horizontal position is reloaded from t at the start of the line (all of it on line 0) and fine Y
    /// moves down a row at the end. (The coarse X steps in between are undone by the next reload.)
    #[inline]
    fn advance_scroll(&mut self) {
        self.scroll_ctx.handle_scanline_start(self.scanline);
        self.scroll_ctx.scroll_y_increment();
    }

    /// Draws the current scanline's background. Works on a copy of the scroll position: the real one
    /// advances separately (`advance_scroll`), so a line drawn early doesn't move it.
    #[inline]
    pub fn render_background_scanline(&mut self) {
        let mut scroll_ctx = self.scroll_ctx.clone();
        scroll_ctx.handle_scanline_start(self.scanline);

        let mut tile_lower_chr = 0;
        let mut tile_upper_chr = 0;
        let mut pallete = [0, 0, 0, 0];

        let background_bank = self.ctrl.get_background_chrtable_address();
        let screen_y = self.scanline as usize;
        for screen_x in 0..Frame::WIDTH {
            let pixel_x = screen_x + scroll_ctx.get_fine_scroll_x() as usize;
            if screen_x == 0 || pixel_x % 8 == 0 {
                (tile_lower_chr, tile_upper_chr) = self.background_tile_pattern(&scroll_ctx, background_bank);
                pallete = self.bg_palette(&scroll_ctx);
            }

            // The mask is checked per scanline (games change it mid-frame, e.g. to hide sprites behind a
            // status bar). With the background off, the PPU outputs the backdrop color.
            let show_background = self.mask.is_set(ShowBackground)
                && (self.mask.is_set(MaskFlag::ShowBackgroundLeftmostEight) || screen_x >= 8);
            if show_background {
                let chr_x = 7 - (pixel_x % 8);
                let lower = tile_lower_chr >> chr_x;
                let upper = tile_upper_chr >> chr_x;
                let palette_value = (1 & upper) << 1 | (1 & lower);
                let palette_index = pallete[palette_value as usize];
                let rgb = NES::SYSTEM_PALLETE[palette_index as usize];
                let priority = if palette_value == 0 { Frame::BG_PRIORITY } else { Frame::FG_PRIORITY };
                self.frame.set_background_pixel(screen_x, screen_y, rgb, priority);
            } else {
                let rgb = NES::SYSTEM_PALLETE[pallete[0] as usize];
                self.frame.set_background_pixel(screen_x, screen_y, rgb, Frame::BG_PRIORITY);
            }

            if pixel_x % 8 == 7 {
                scroll_ctx.scroll_x_increment();
            }
        }
    }

    #[inline]
    pub fn render_sprites_scanline(&mut self) {
        if !self.mask.is_set(ShowSprites) {
            return; // sprites are off on this scanline
        }
        let sprite_size = if self.ctrl.is_set(SpriteSize) { 16 } else { 8 };

        let screen_y = if self.scanline == 0 { 0 } else { self.scanline - 1 } as usize;
        for sprite_idx in (0..self.oam.memory.len()).step_by(4).rev() {
            let sprite_x = self.oam.memory[sprite_idx + 3] as usize;
            let sprite_y = self.oam.memory[sprite_idx] as usize;

            if screen_y < sprite_y || screen_y >= sprite_y + sprite_size { continue }

            let priority = if self.oam.memory[sprite_idx + 2] >> 5 & 1 == 0 { Frame::FG_PRIORITY } else { Frame::BG_PRIORITY } ;
            let flip_horizontal = self.oam.memory[sprite_idx + 2] >> 6 & 1 == 1;
            let palette_idx = self.oam.memory[sprite_idx + 2] & 0b0000_0011;
            let sprite_palette = self.sprite_palette(palette_idx);

            let (lower_chr, upper_chr) = self.sprite_pattern_row(sprite_idx, screen_y - sprite_y, sprite_size);
            for x in 0..8 {
                let screen_x = sprite_x + x;
                let chr_x = if flip_horizontal { x } else { 7 - x };
                let lower = lower_chr >> chr_x;
                let upper = upper_chr >> chr_x;
                let value = (1 & upper) << 1 | (1 & lower);
                let show_leftmost = self.mask.is_set(MaskFlag::ShowSpritesLeftmostEight) || screen_x >= 8;
                if value != 0 && show_leftmost {
                    let rgb = NES::SYSTEM_PALLETE[sprite_palette[value as usize] as usize];
                    self.frame.set_sprite_pixel(screen_x, screen_y + 1, rgb, priority);
                }
            }
        }
    }

    /// The pattern bits (low plane, high plane) of the background tile under `scroll_ctx`, for its
    /// current fine Y row.
    #[inline]
    fn background_tile_pattern(&self, scroll_ctx: &ScrollContext, background_bank: u16) -> (u8, u8) {
        let tile_value = self.memory.read_byte(scroll_ctx.get_tile_address()) as u16;
        let chr_address = background_bank + 16 * tile_value;
        let chr_y = scroll_ctx.get_fine_scroll_y() as u16;
        (self.memory.read_byte(chr_address + chr_y), self.memory.read_byte(chr_address + chr_y + 8))
    }

    /// The pattern bits (low plane, high plane) of row `y` (0 = top) of the sprite at OAM offset
    /// `sprite_idx`, with vertical flip and 8x16 tiles applied. Horizontal flip is left to the caller.
    #[inline]
    fn sprite_pattern_row(&self, sprite_idx: usize, y: usize, sprite_size: usize) -> (u8, u8) {
        let mut tile_value = self.oam.memory[sprite_idx + 1] as u16;
        let flip_vertical = self.oam.memory[sprite_idx + 2] >> 7 & 1 == 1;
        let mut chr_y = if flip_vertical { sprite_size - 1 - y } else { y } as u16;
        let mut tile_addr = self.ctrl.get_sprite_chrtable_address() + 16 * tile_value;
        if sprite_size == 16 {
            let sprites_bank = if tile_value & 1 == 1 { 0x1000 } else { 0x0000 };
            tile_value = if tile_value % 2 == 1 { tile_value - 1 } else { tile_value };
            tile_value = if chr_y >= 8 { tile_value + 1 } else { tile_value };
            tile_addr = sprites_bank + 16 * tile_value;
            chr_y = chr_y % 8;
        }
        (self.memory.read_byte(tile_addr + chr_y), self.memory.read_byte(tile_addr + chr_y + 8))
    }

    /// Finds where (if anywhere) sprite 0 overlaps the background on the scanline that's starting,
    /// using the same tiles and scroll the renderer will use. A hit needs an opaque sprite 0 pixel over
    /// an opaque background pixel, with both layers enabled, not at x = 255, and not in the leftmost
    /// 8 pixels while either layer is clipped there.
    fn predict_sprite_zero_hit(&self) -> Option<usize> {
        let rendering = self.mask.is_set(ShowBackground) && self.mask.is_set(ShowSprites);
        if !rendering || self.status.is_set(SpriteZeroHit)
            || self.scanline <= PPU::VISIBLE_SCANLINE_START || self.scanline > PPU::VISIBLE_SCANLINE_END {
            return None; // no sprites on scanline 0: they appear one line below their Y
        }
        let sprite_size = if self.ctrl.is_set(SpriteSize) { 16 } else { 8 };
        let row = self.scanline - 1 - self.oam.memory[0] as isize;
        if row < 0 || row >= sprite_size as isize {
            return None;
        }
        let (sprite_lower, sprite_upper) = self.sprite_pattern_row(0, row as usize, sprite_size);
        if sprite_lower | sprite_upper == 0 {
            return None;
        }
        let flip_horizontal = self.oam.memory[2] >> 6 & 1 == 1;
        let sprite_x = self.oam.memory[3] as usize;
        let clip_left = !self.mask.is_set(MaskFlag::ShowBackgroundLeftmostEight)
            || !self.mask.is_set(MaskFlag::ShowSpritesLeftmostEight);

        // walk the background like render_background_scanline will, on a copy of the scroll state
        let mut scroll_ctx = self.scroll_ctx.clone();
        scroll_ctx.handle_scanline_start(self.scanline);
        let background_bank = self.ctrl.get_background_chrtable_address();
        let (mut tile_lower, mut tile_upper) = (0, 0);
        for screen_x in 0..(sprite_x + 8).min(255) {
            let pixel_x = screen_x + scroll_ctx.get_fine_scroll_x() as usize;
            if screen_x == 0 || pixel_x % 8 == 0 {
                (tile_lower, tile_upper) = self.background_tile_pattern(&scroll_ctx, background_bank);
            }
            if screen_x >= sprite_x && !(clip_left && screen_x < 8) {
                let bg_bit = 7 - (pixel_x % 8);
                let sprite_bit = if flip_horizontal { screen_x - sprite_x } else { 7 - (screen_x - sprite_x) };
                let background_opaque = (tile_lower | tile_upper) >> bg_bit & 1 == 1;
                let sprite_opaque = (sprite_lower | sprite_upper) >> sprite_bit & 1 == 1;
                if background_opaque && sprite_opaque {
                    return Some(screen_x + PPU::SPRITE_ZERO_HIT_DOT_OFFSET);
                }
            }
            if pixel_x % 8 == 7 {
                scroll_ctx.scroll_x_increment();
            }
        }
        None
    }

    /// Raises the sprite 0 hit flag if the predicted hit on this scanline has happened by `dot`.
    #[inline]
    fn latch_sprite_zero_hit(&mut self, dot: usize) {
        if self.sprite_zero_hit_dot.is_some_and(|hit_dot| dot >= hit_dot) {
            self.status.set(SpriteZeroHit);
            self.sprite_zero_hit_dot = None;
        }
    }

    #[inline]
    fn bg_palette(&self, scroll_ctx: &ScrollContext) -> [u8; 4] {
        let attribute_address = scroll_ctx.get_attribute_address();
        let attr_byte = self.memory.read_byte(attribute_address);
        let tile_x = scroll_ctx.get_coarse_scroll_x();
        let tile_y = scroll_ctx.get_coarse_scroll_y();
        let pallete_val = match ((tile_x % 4) / 2, (tile_y % 4) / 2) {
            (0, 0) => attr_byte & 0b0000_0011,
            (1, 0) => (attr_byte >> 2) & 0b0000_0011,
            (0, 1) => (attr_byte >> 4) & 0b0000_0011,
            (1, 1) => (attr_byte >> 6) & 0b0000_0011,
            (_, _) => panic!("can't be"),
        };
        let pallete_idx = 4 * pallete_val as u16;
        [
            self.memory.read_byte(PPUMemory::PALLETES_START),
            self.memory.read_byte(PPUMemory::BACKGROUND_PALLETES_START + pallete_idx),
            self.memory.read_byte(PPUMemory::BACKGROUND_PALLETES_START + pallete_idx + 1),
            self.memory.read_byte(PPUMemory::BACKGROUND_PALLETES_START + pallete_idx + 2),
        ]
    }

    #[inline]
    fn sprite_palette(&self, pallete: u8) -> [u8; 4] {
        let pallete_idx = 4 * pallete as u16;
        [
            0,
            self.memory.read_byte(PPUMemory::SPRITE_PALLETES_START + pallete_idx),
            self.memory.read_byte(PPUMemory::SPRITE_PALLETES_START + pallete_idx + 1),
            self.memory.read_byte(PPUMemory::SPRITE_PALLETES_START + pallete_idx + 2),
        ]
    }

    pub fn write_scroll_register(&mut self, value: u8) {
        self.scroll.write(value);
        self.scroll_ctx.handle_scroll_reg_write(value);
        self.flip_address_latch();
    }

    pub fn write_addr_register(&mut self, value: u8) {
        self.addr.write(value);
        self.scroll_ctx.handle_addr_reg_write(value);
        self.flip_address_latch();
    }

    pub fn read_data_register(&mut self) -> u8 {
        let addr = self.addr.get();
        self.increment_vram_addr();

        let result = self.data_buffer;
        self.data_buffer = self.memory.read_byte(addr);
        self.scroll_ctx.handle_data_reg_read_write();
        result
    }

    pub fn write_data_register(&mut self, value: u8) {
        let addr = self.addr.get();
        self.increment_vram_addr();

        self.data = value;
        self.memory.write_byte(addr, value);
        self.scroll_ctx.handle_data_reg_read_write();
    }

    pub fn write_oam_addr_register(&mut self, value: u8) {
        self.oam_addr = value;
    }

    pub fn read_oam_data_register(&mut self) -> u8 {
        let addr = self.oam_addr;
        // todo: is this check necessary? https://www.nesdev.org/wiki/PPU_registers
        // if !self.stat.is_set(VerticalBlank) {
        //     self.oam_addr += 1;
        // }

        self.oam.read_byte(addr)
    }

    pub fn write_oam_data_register(&mut self, value: u8) {
        let addr = self.oam_addr;
        self.oam_addr += 1; // todo: handle oam_addr overflow

        self.oam.write_byte(addr, value);
    }

    pub fn write_ctrl_register(&mut self, value: u8) {
        // NMI is triggered if:
        //  1. PPU is in VBLANK state
        //  2. "Generate NMI" bit in the control Register is updated from 0 to 1.
        let before_nmi_status = self.ctrl.is_set(GenerateNmi);
        self.ctrl.set_value(value);
        self.scroll_ctx.handle_cntl_reg_write(value);
        if !before_nmi_status && self.ctrl.is_set(GenerateNmi) && self.status.is_set(VerticalBlank) {
            self.set_nmi();
        }
    }

    pub fn write_mask_register(&mut self, value: u8) {
        self.mask.set_value(value);
    }

    pub fn read_status_register(&mut self) -> u8 {
        self.latch_sprite_zero_hit(self.cycles + PPU::STATUS_READ_DOT_DELAY);
        let status = self.status.get_value();
        self.status.clear(VerticalBlank);
        self.clear_address_latch();
        status
    }

    #[inline]
    pub fn get_address_latch(&self) -> bool {
        self.scroll_ctx.w
    }

    #[inline]
    pub fn flip_address_latch(&mut self) {
        if self.get_address_latch() {
            self.clear_address_latch();
        } else {
            self.set_address_latch();
        }
    }

    #[inline]
    pub fn set_address_latch(&mut self) {
        self.scroll_ctx.w = true;
        self.scroll.latch = true;
        self.addr.latch = true;
    }

    #[inline]
    pub fn clear_address_latch(&mut self) {
        self.scroll_ctx.w = false;
        self.scroll.latch = false;
        self.addr.latch = false;
    }

    #[inline]
    pub fn poll_nmi(&self) -> bool {
        return self.nmi_flag;
    }

    #[inline]
    pub fn set_nmi(&mut self) {
        self.nmi_flag = true;
    }

    #[inline]
    pub fn clear_nmi(&mut self) {
        self.nmi_flag = false;
    }

    #[inline]
    fn increment_vram_addr(&mut self) {
        self.addr.increment(self.ctrl.get_vram_addr_increment());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOLID_TILE: u8 = 1;

    /// A PPU with rendering on, the whole background made of `background_tile` (tile 0 is blank,
    /// tile 1 solid) and sprite 0 (solid) at (x, y), about to start the first scanline it covers.
    fn ppu_with_sprite_zero(x: u8, y: u8, background_tile: u8) -> PPU {
        let mut ppu = PPU::new();
        let mut rom = crate::nes::rom::ROM::new();
        rom.chr_rom = vec![0; 0x2000];
        rom.chr_rom[16..24].fill(0xFF); // tile 1, low plane: every pixel opaque
        ppu.memory.load_rom(&rom);
        for offset in 0..960 {
            ppu.memory.write_byte(0x2000 + offset, background_tile);
        }
        ppu.oam.memory[0..4].copy_from_slice(&[y, SOLID_TILE, 0, x]);
        ppu.mask.set_value(0b0001_1110); // background + sprites, including the leftmost 8 pixels
        ppu.scanline = y as isize + 1; // sprites appear one line below their Y
        ppu
    }

    #[test]
    fn test_sprite_zero_hits_over_opaque_background_at_its_left_edge() {
        let ppu = ppu_with_sprite_zero(40, 20, SOLID_TILE);
        assert_eq!(ppu.predict_sprite_zero_hit(), Some(40 + PPU::SPRITE_ZERO_HIT_DOT_OFFSET));
    }

    #[test]
    fn test_sprite_zero_misses_transparent_background() {
        let ppu = ppu_with_sprite_zero(40, 20, 0);
        assert_eq!(ppu.predict_sprite_zero_hit(), None);
    }

    #[test]
    fn test_sprite_zero_needs_both_layers_enabled() {
        for mask in [0b0000_1110, 0b0001_0110, 0] {
            let mut ppu = ppu_with_sprite_zero(40, 20, SOLID_TILE);
            ppu.mask.set_value(mask);
            assert_eq!(ppu.predict_sprite_zero_hit(), None, "mask {:08b}", mask);
        }
    }

    #[test]
    fn test_sprite_zero_never_hits_at_x_255() {
        let ppu = ppu_with_sprite_zero(255, 20, SOLID_TILE);
        assert_eq!(ppu.predict_sprite_zero_hit(), None);
    }

    #[test]
    fn test_left_clipping_moves_the_hit_to_x_8() {
        let mut ppu = ppu_with_sprite_zero(2, 20, SOLID_TILE);
        assert_eq!(ppu.predict_sprite_zero_hit(), Some(2 + PPU::SPRITE_ZERO_HIT_DOT_OFFSET));
        ppu.mask.set_value(0b0001_1100); // hide the background's leftmost 8 pixels
        assert_eq!(ppu.predict_sprite_zero_hit(), Some(8 + PPU::SPRITE_ZERO_HIT_DOT_OFFSET));
    }

    #[test]
    fn test_hit_flag_is_raised_by_a_read_at_or_after_the_hit_dot() {
        let mut ppu = ppu_with_sprite_zero(100, 20, SOLID_TILE);
        ppu.sprite_zero_hit_dot = ppu.predict_sprite_zero_hit();
        ppu.cycles = 0;
        assert_eq!(ppu.read_status_register() & 0x40, 0, "too early");
        ppu.cycles = 100 + PPU::SPRITE_ZERO_HIT_DOT_OFFSET - PPU::STATUS_READ_DOT_DELAY;
        assert_eq!(ppu.read_status_register() & 0x40, 0x40);
    }
}