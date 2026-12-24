//! The cartridge: ROM, bank switching, backup memory and the board's own I/O.
//!
//! Every address of cartridge space (`0x000000..=0x9FFFFF` and the `/TIME`
//! area `0xA13000..=0xA130FF`) goes through [`Cartridge`]. The lower 4 MB is a
//! table of 64 pages of 64 KB, each naming the ROM bank it shows. Backup RAM
//! covers pages on top of that, so banking a page while RAM hides it takes
//! effect when the RAM is unmapped. Pages with anything but plain ROM are
//! marked in a bit mask; the common read tests one bit and indexes the ROM.
//!
//! [`bank_page`], [`mirror_page`] and [`rom_index`] are mirrored and proved in
//! `verus/cartridge.rs`.

mod database;
pub mod eeprom;
mod info;
pub mod sram;
#[cfg(test)]
mod tests;

use alloc::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::io::Controllers;
use crate::prelude::*;
use database::{Board, BoardKind};
pub use eeprom::Eeprom;
pub use info::RomInfo;
pub use sram::CartSram;

/// 64 KB pages in the banked lower 4 MB.
const PAGES: usize = 64;
/// Bytes in a page.
const PAGE_SIZE: usize = 0x1_0000;
/// Largest ROM the bus can show: up to the Z80 area at `0xA00000`.
const MAX_ROM_PAGES: usize = 0xA0;

/// Page code: nothing answers, the bus floats.
const OPEN: u8 = 0xFF;
/// Page code: the Realtec boot ROM, 8 KB repeated.
const BOOT: u8 = 0xFE;
/// Page code: ROM whose 32 KB bank number also takes the bits of [`BoardState::bank`].
const BANK32: u8 = 0xFD;

/// Offset of the Realtec boot ROM.
const BOOT_ROM: usize = 0x7_E000;

/// Byte offset into the ROM of `addr`'s low 16 bits in 64 KB bank `bank`.
#[must_use]
pub const fn rom_index(bank: u8, addr: u32) -> usize {
    ((bank as usize) << 16) | (addr as usize & 0xFFFF)
}

/// Bank shown at `page` when a ROM of `pages` 64 KB pages (a power of two)
/// repeats through the address space.
#[must_use]
pub const fn mirror_page(page: usize, pages: usize) -> u8 {
    (page & (pages - 1)) as u8
}

/// Bank shown by page `page` of a 512 KB window that selects bank `value`.
#[must_use]
pub const fn bank_page(page: usize, value: u8, pages: usize) -> u8 {
    mirror_page(((value as usize) << 3) | (page & 7), pages)
}

/// Bank-switching state: everything a save state needs beside the ROM.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BoardState {
    /// ROM bank (or page code) of each page.
    pages: [u8; PAGES],
    /// Pages covered by backup RAM, one bit each.
    sram_pages: u64,
    /// Backup RAM ignores writes.
    sram_protected: bool,
    /// Board registers.
    regs: [u8; 4],
    /// Bank number of [`BANK32`] pages.
    bank: u8,
    /// The board ignores its bank registers until power-off.
    locked: bool,
}

/// Bank-switching state as save states hold it.
///
/// `Flat` and `Ssf2` are what states held before the page table; they load as
/// the page tables they stood for and are not written any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Mapper {
    /// Power-on mapping.
    #[default]
    Flat,
    /// 512 KB bank of each eighth of the lower 4 MB.
    Ssf2 {
        /// Bank of each window.
        banks: [u8; 8],
    },
    /// Page table and board registers.
    Paged {
        /// ROM bank (or page code) of each 64 KB page.
        pages: Vec<u8>,
        /// Pages covered by backup RAM, one bit each.
        sram_pages: u64,
        /// Backup RAM ignores writes.
        sram_protected: bool,
        /// Board registers.
        regs: [u8; 4],
        /// Bank number of 32 KB-banked pages.
        bank: u8,
        /// The bank registers are locked.
        locked: bool,
    },
}

/// A cartridge plugged into the console.
#[derive(Debug, Clone)]
pub struct Cartridge {
    /// ROM image. Borrowed when it lives in flash (ADR 0017).
    rom: Cow<'static, [u8]>,
    /// 64 KB pages after which the ROM repeats; a power of two.
    rom_pages: usize,
    board: Board,
    /// Two controller sockets on the cartridge.
    jcart: bool,
    /// Backup RAM.
    pub sram: CartSram,
    /// Serial EEPROM.
    pub eeprom: Eeprom,
    power_on: PowerOn,
    /// Pages backup RAM covers at power-on.
    power_on_sram: u64,
    state: BoardState,
    /// Pages a plain ROM read cannot serve, one bit each. Derived from the
    /// other fields by [`refresh`](Self::refresh).
    special: u64,
}

/// ROM layouts that differ from a plain repeating image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PowerOn {
    /// The ROM repeats through 4 MB.
    Mirrored,
    /// Quackshot (Rev A): each 256 KB half repeats through 1 MB.
    Quackshot,
    /// Triple Play with its real 3 MB ROM: the last megabyte sits at
    /// `0x300000`, RAM at `0x200000`.
    TriplePlay,
}

impl Default for Cartridge {
    fn default() -> Self {
        Self::empty()
    }
}

impl Cartridge {
    /// An empty slot: every read floats.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            rom: Cow::Borrowed(&[]),
            rom_pages: 1,
            board: Board::plain(BoardKind::Standard),
            jcart: false,
            sram: CartSram::empty(),
            eeprom: Eeprom::empty(),
            power_on: PowerOn::Mirrored,
            power_on_sram: 0,
            state: BoardState {
                pages: [OPEN; PAGES],
                sram_pages: 0,
                sram_protected: false,
                regs: [0; 4],
                bank: 0,
                locked: false,
            },
            special: u64::MAX,
        }
    }

    /// Plugs in a ROM. Returns the cartridge at power-on and the header facts
    /// its board was recognised by.
    #[must_use]
    pub fn new(rom: Cow<'static, [u8]>) -> (Self, RomInfo) {
        let info = RomInfo::new(&rom);
        let eeprom = Eeprom::for_rom(&info);
        let mut sram = if eeprom.is_present() {
            CartSram::empty()
        } else {
            CartSram::for_rom(&info)
        };
        let board = database::board_for(&info, &rom);
        if board.kind == BoardKind::Canon {
            sram.declare(0x20_0000, 0x20_1FFF, crate::rom::SramLayout::Both);
        }
        let rom_pages = if info.overseas.contains("SONIC & KNUCKLES") {
            // Leaves its upper half to the cartridge locked onto it.
            PAGES
        } else {
            rom.len().div_ceil(PAGE_SIZE).next_power_of_two()
        };
        let power_on = if info.product.contains("00004054-01")
            && info.size == 0x8_0000
            && info.checksum == 0xA4B3
        {
            PowerOn::Quackshot
        } else if Self::is_triple_play(&info) && rom.get(0x20_0000).is_some_and(|&b| b != 0xFF) {
            PowerOn::TriplePlay
        } else {
            PowerOn::Mirrored
        };
        let mut cart = Self {
            rom,
            rom_pages,
            board,
            jcart: eeprom::has_jcart(&info),
            sram,
            eeprom,
            power_on,
            ..Self::empty()
        };
        cart.power_on_sram = cart.power_on_sram_pages(&info);
        cart.power_cycle();
        (cart, info)
    }

    fn is_triple_play(info: &RomInfo) -> bool {
        ["T-172026", "T-172116"]
            .iter()
            .any(|code| info.product.contains(code))
    }

    /// Pages the backup RAM covers at power-on.
    fn power_on_sram_pages(&self, info: &RomInfo) -> u64 {
        let page = self.sram.start >> 16;
        if !self.sram.fitted || page as usize >= PAGES {
            return 0;
        }
        if matches!(
            self.board.kind,
            BoardKind::Sf001 | BoardKind::Sf004 | BoardKind::RadicaSram | BoardKind::Canon
        ) {
            return 0; // The game banks it in.
        }
        if Self::is_triple_play(info) {
            return page_range(0x20, 0x30);
        }
        if info.product.contains("T-119186") {
            // Barkley Shut Up and Jam 2 uses mirrors all over the upper half.
            return page_range(0x20, 0x40);
        }
        // RAM that overlaps the ROM starts hidden (Phantasy Star IV). So does
        // Sonic 3's, which shows its ROM mirrored there first.
        if (self.sram.start as usize) < info.size || info.overseas.contains("SONIC THE HEDGEHOG 3")
        {
            return 0;
        }
        1 << page
    }

    /// The ROM image.
    #[must_use]
    pub fn rom(&self) -> &[u8] {
        &self.rom
    }

    /// True if the ROM is read in place rather than from the heap.
    #[must_use]
    pub const fn rom_is_borrowed(&self) -> bool {
        matches!(self.rom, Cow::Borrowed(_))
    }

    /// True if the cartridge has two controller sockets.
    #[must_use]
    pub const fn has_jcart(&self) -> bool {
        self.jcart
    }

    /// Power-on: default banks, backup RAM contents kept.
    pub fn power_cycle(&mut self) {
        self.eeprom.power_cycle();
        self.state = BoardState {
            pages: self.default_pages(),
            sram_pages: self.power_on_sram,
            sram_protected: false,
            regs: self.board.ports.map(|p| p.initial),
            bank: 0,
            locked: false,
        };
        self.refresh();
    }

    /// The console's reset button. Only boards wired to the reset line return
    /// to their default banks.
    pub fn soft_reset(&mut self) {
        match self.board.kind {
            BoardKind::Realtec => self.power_cycle(),
            BoardKind::Standard if self.state.regs[0] == 0 => {}
            BoardKind::Fixed
            | BoardKind::FixedHigh
            | BoardKind::Latch
            | BoardKind::HalfLatch
            | BoardKind::Tekken
            | BoardKind::Radica
            | BoardKind::RadicaSram
            | BoardKind::Sf001
            | BoardKind::Sf002
            | BoardKind::Sf004 => {}
            _ => {
                self.state.pages = self.default_pages();
                self.refresh();
            }
        }
    }

    /// ROM banks at power-on.
    fn default_pages(&self) -> [u8; PAGES] {
        core::array::from_fn(|page| match (self.board.kind, self.power_on) {
            (BoardKind::Realtec, _) => BOOT,
            // The first 256 KB repeat; RAM and the rest are off.
            (BoardKind::Sf004, _) if page < 0x20 => (page & 3) as u8,
            (BoardKind::Sf004, _) => OPEN,
            (BoardKind::Sf001, _) => page as u8,
            (_, PowerOn::Quackshot) => ((page & 0x10) >> 2 | (page & 3)) as u8,
            (_, PowerOn::TriplePlay) if page >= 0x30 => (page - 0x10) as u8,
            _ => mirror_page(page, self.rom_pages),
        })
    }

    /// Recomputes [`special`](Self::special) after a mapping change.
    fn refresh(&mut self) {
        let mut special = self.state.sram_pages;
        for (page, &bank) in self.state.pages.iter().enumerate() {
            if usize::from(bank) >= MAX_ROM_PAGES {
                special |= 1 << page;
            }
        }
        if self.eeprom.is_present() || self.jcart {
            special |= page_range(0x20, 0x40);
        }
        self.special = special;
    }

    /// Sets the banks of pages `from..to`.
    fn map(&mut self, from: usize, to: usize, bank: impl Fn(usize) -> u8) {
        for (page, slot) in (from..to).zip(&mut self.state.pages[from..to]) {
            *slot = bank(page);
        }
        self.refresh();
    }

    // --- Reads ---

    /// The ROM byte at `index`. ROMs are padded to a power of two with 0xFF.
    #[inline]
    fn rom_at(&self, index: usize) -> u8 {
        self.rom.get(index).copied().unwrap_or(0xFF)
    }

    /// Reads a byte of `0x000000..=0x9FFFFF`, or `None` if nothing answers.
    #[inline]
    #[must_use]
    pub fn read_byte(&self, addr: u32, io: &Controllers) -> Option<u8> {
        let page = (addr >> 16) as usize;
        if page < PAGES && (self.special >> page) & 1 == 0 {
            Some(self.rom_at(rom_index(self.state.pages[page], addr)))
        } else {
            self.read_special(addr, io)
        }
    }

    /// Reads the word at `addr` (bit 0 is ignored, as on the bus).
    #[inline]
    #[must_use]
    pub fn read_word(&self, addr: u32, io: &Controllers) -> Option<u16> {
        let addr = addr & !1;
        let page = (addr >> 16) as usize;
        if page < PAGES && (self.special >> page) & 1 == 0 {
            let index = rom_index(self.state.pages[page], addr);
            if let Some(&[hi, lo]) = self.rom.get(index..index + 2) {
                return Some(u16::from_be_bytes([hi, lo]));
            }
        }
        self.read_word_slow(addr, io)
    }

    #[inline(never)]
    fn read_word_slow(&self, addr: u32, io: &Controllers) -> Option<u16> {
        if let Some(value) = self.read_port(addr) {
            return Some(match self.board.kind {
                BoardKind::FixedHigh => u16::from(value) << 8,
                _ => u16::from(value),
            });
        }
        // Both lanes belong to one page, so they answer together or not at all.
        let hi = self.read_byte(addr, io)?;
        let lo = self.read_byte(addr | 1, io)?;
        Some(u16::from_be_bytes([hi, lo]))
    }

    /// Reads a byte outside plain ROM pages.
    #[inline(never)]
    fn read_special(&self, addr: u32, io: &Controllers) -> Option<u8> {
        let page = (addr >> 16) as usize;
        if page >= PAGES {
            return self.read_high(addr);
        }
        if self.jcart && page >= 0x38 {
            let [hi, lo] = io.jcart_word().to_be_bytes();
            // The EEPROM's data line is bit 7 of the low byte.
            let data_line = self.eeprom.read(addr).unwrap_or(0);
            return Some(if addr & 1 == 0 { hi } else { lo | data_line });
        }
        if let Some(value) = self.eeprom.read(addr) {
            return Some(value);
        }
        if (self.state.sram_pages >> page) & 1 != 0 {
            return Some(self.sram.read(addr));
        }
        match self.state.pages[page] {
            OPEN => None,
            BOOT => Some(self.rom_at(BOOT_ROM | (addr as usize & 0x1FFF))),
            BANK32 => Some(self.rom_at(addr as usize | (usize::from(self.state.bank) << 15))),
            bank => Some(self.rom_at(rom_index(bank, addr))),
        }
    }

    /// Reads a byte above the banked 4 MB.
    fn read_high(&self, addr: u32) -> Option<u8> {
        if self.sram.fitted && self.sram.start >> 16 == addr >> 16 {
            return Some(self.sram.read(addr));
        }
        if let Some(value) = self.read_port(addr) {
            return Some(value);
        }
        // ROMs over 4 MB simply continue there.
        let mapped = self.rom_pages > PAGES && (addr as usize) < MAX_ROM_PAGES * PAGE_SIZE;
        mapped.then(|| self.rom_at(addr as usize))
    }

    /// The protection register at `addr`, if there is one.
    fn read_port(&self, addr: u32) -> Option<u8> {
        match self.board.kind {
            BoardKind::Tekken => {
                let selected = addr & 0xFF_000E == 0x40_0002;
                selected.then(|| self.state.regs[0].wrapping_sub(1))
            }
            BoardKind::Fixed
            | BoardKind::FixedHigh
            | BoardKind::Latch
            | BoardKind::HalfLatch
            | BoardKind::Scrambler
            | BoardKind::LatchBank64 => {
                let i = self.board.ports.iter().position(|p| p.decodes(addr))?;
                let value = self.state.regs[i];
                Some(if self.board.kind == BoardKind::HalfLatch {
                    value >> 1
                } else {
                    value
                })
            }
            _ => None,
        }
    }

    /// Reads the `/TIME` area (`0xA13000..=0xA130FF`) as a word. Some boards
    /// switch banks on it.
    pub fn read_time(&mut self, addr: u32) -> Option<u16> {
        let select = ((addr >> 1) & 0x3F) as u8;
        match self.board.kind {
            BoardKind::Radica => {
                self.map(0, PAGES, |page| select | page as u8);
                Some(0xFFFF)
            }
            BoardKind::RadicaSram => {
                self.state.sram_pages = page_range(0x20, 0x40);
                self.map(0, 0x20, |page| (select & 0x3E) | page as u8);
                Some(0xFFFF)
            }
            BoardKind::Multi128 => {
                let a = addr as u8;
                let bank = ((a & 0x02) << 2) | (a & 0x04) | ((a & 0x10) >> 3) | ((a & 0x20) >> 5);
                self.map(0, PAGES, |page| ((bank << 1) + page as u8) & 0x3F);
                // Menu size: 3 = the full 1800-in-1 list.
                Some(3)
            }
            BoardKind::Sf004 => Some(u16::from(self.state.regs[0] >> 2) << 4),
            _ => self.peek_time(addr),
        }
    }

    /// Reads the `/TIME` area without side effects.
    #[must_use]
    pub fn peek_time(&self, addr: u32) -> Option<u16> {
        self.read_port(addr).map(u16::from)
    }

    // --- Writes ---

    /// Writes a byte of `0x000000..=0x9FFFFF`.
    pub fn write_byte(&mut self, addr: u32, val: u8, io: &mut Controllers) {
        if self.eeprom.write(addr, val) || self.write_board(addr, u16::from(val), io) {
            return;
        }
        self.write_sram(addr, val);
    }

    /// Writes the word at `addr` (bit 0 is ignored, as on the bus).
    pub fn write_word(&mut self, addr: u32, val: u16, io: &mut Controllers) {
        let addr = addr & !1;
        if self.eeprom.write_word(addr, val) || self.write_board(addr, val, io) {
            return;
        }
        let [hi, lo] = val.to_be_bytes();
        self.write_sram(addr, hi);
        self.write_sram(addr | 1, lo);
    }

    fn write_sram(&mut self, addr: u32, val: u8) {
        let page = addr >> 16;
        let mapped = if (page as usize) < PAGES {
            (self.state.sram_pages >> page) & 1 != 0 && !self.state.sram_protected
        } else {
            self.sram.fitted && self.sram.start >> 16 == page
        };
        if mapped {
            self.sram.write(addr, val);
        }
    }

    /// Offers a write to the board's registers. Returns true if it took it.
    fn write_board(&mut self, addr: u32, val: u16, io: &mut Controllers) -> bool {
        let page = (addr >> 16) as usize;
        if self.jcart && (0x38..PAGES).contains(&page) {
            io.write_jcart(val & 1 != 0);
            return true;
        }
        let byte = val as u8;
        match self.board.kind {
            BoardKind::Sf001 if page == 0 => self.write_sf001(addr, byte),
            BoardKind::Sf002 if page == 0 => {
                let low_half = byte & 0x80 != 0;
                self.map(0x20, 0x3C, |page| {
                    (if low_half { page & 0x1F } else { page }) as u8
                });
            }
            BoardKind::Sf004 if page == 0 => self.write_sf004(addr, byte),
            BoardKind::Multi256 if page == 0x08 => {
                let bank = ((byte & 0x01) << 2) | (byte >> 6);
                self.map(0, PAGES, |page| ((bank << 2) + page as u8) & 0x3F);
            }
            BoardKind::Realtec if page == 0x40 => self.write_realtec(addr, byte),
            BoardKind::Tekken if page == 0x40 => match addr & 0x0E {
                0x00 => self.state.regs[0] = 0,
                // Each of these addresses sets one bit of the counter.
                select @ 0x04..=0x0A if byte & 1 != 0 => {
                    self.state.regs[0] |= 1 << ((select - 4) >> 1);
                }
                _ => {}
            },
            BoardKind::Latch => return self.write_port(addr, byte),
            BoardKind::LatchBank64 if page >= 0x60 => {
                // Bank 0 restores the normal layout.
                let bank = byte & 0x0F;
                self.map(0, 0x10, |page| if byte == 0 { page as u8 } else { bank });
            }
            BoardKind::LatchBank64 => return self.write_port(addr, byte),
            BoardKind::Scrambler if page >= 0x70 => {
                self.state.bank = byte & 0x3F;
                self.map(0, 0x10, |page| if byte == 0 { page as u8 } else { BANK32 });
            }
            BoardKind::Scrambler if page >= 0x60 => {
                self.write_port(addr, byte);
                self.state.regs[2] = scramble(self.state.regs[0], self.state.regs[1]);
            }
            _ => return false,
        }
        true
    }

    /// Writes the protection register at `addr`; false if there is none.
    fn write_port(&mut self, addr: u32, val: u8) -> bool {
        let port = self.board.ports.iter().position(|p| p.decodes(addr));
        if let Some(i) = port {
            self.state.regs[i] = val;
        }
        port.is_some()
    }

    /// Writes the `/TIME` area. `val` is the byte written, or the low byte of
    /// a word.
    pub fn write_time(&mut self, addr: u32, val: u8) {
        let register = addr & 0xFF;
        match self.board.kind {
            BoardKind::Standard => match register {
                0x00..=0x5F => {
                    // Multi-game boards take the bank from the address.
                    self.state.regs[0] = 1;
                    self.map(0, PAGES, |page| {
                        (register as u8).wrapping_add(page as u8) & 0x3F
                    });
                }
                0x60..=0xF1 => self.write_sram_control(val),
                _ => self.select_512k(register, val),
            },
            BoardKind::ExtendedSsf => self.select_512k(register, val),
            BoardKind::Ssf2 if register & 0x0E != 0 => self.select_512k(register, val),
            BoardKind::HalfLatch => {
                self.write_port(addr, val);
            }
            BoardKind::Canon if register & 0xFE == 0x02 => {
                self.state.sram_pages = page_range(0x20, 0x40);
                self.map(0, 0x20, |page| 0x20 + page as u8);
            }
            _ => {}
        }
    }

    /// `0xA130F1`: bit 0 maps the backup RAM, bit 1 write-protects it. Only the
    /// first page maps; real boards repeat it, but no game needs that and
    /// Sonic Megamix breaks with it.
    fn write_sram_control(&mut self, val: u8) {
        let page = self.sram.start >> 16;
        if !self.sram.fitted || page as usize >= PAGES {
            return;
        }
        if val & 1 != 0 {
            self.state.sram_pages |= 1 << page;
            self.state.sram_protected = val & 2 != 0;
        } else {
            self.state.sram_pages = 0;
        }
        self.refresh();
    }

    /// Selects the 512 KB bank of the window a `0xA130F0..=0xA130FF` register
    /// controls.
    fn select_512k(&mut self, register: u32, val: u8) {
        let first = (register as usize & 0x0E) << 2;
        self.map_512k(first, first + 8, |_| val);
    }

    /// Points pages `from..to` at the 512 KB banks `bank` gives per window.
    fn map_512k(&mut self, from: usize, to: usize, bank: impl Fn(usize) -> u8) {
        let pages = self.rom_pages;
        self.map(from, to, |page| {
            let bank = bank_page(page, bank(page >> 3), pages);
            // Past the largest ROM, where bank numbers would meet page codes.
            bank.min(MAX_ROM_PAGES as u8)
        });
    }

    /// Realtec: `0x402000` picks the bank bits to force, `0x404000` their
    /// value, and `0x400000` swaps the boot ROM for the main ROM for good.
    fn write_realtec(&mut self, addr: u32, val: u8) {
        match addr {
            0x40_2000 => self.state.regs[1] = (val & 3) << 1,
            0x40_4000 => self.state.regs[2] = (val & 3) << 1,
            0x40_0000 if val & 1 != 0 && self.state.regs[0] == 0 => {
                self.state.regs[0] = val;
                let [_, forced, value, _] = self.state.regs;
                self.map(0, PAGES, |page| {
                    (page as u8 & 7 & !forced) | (value & forced)
                });
            }
            _ => {}
        }
    }

    fn write_sf001(&mut self, addr: u32, val: u8) {
        if (addr >> 8) & 0x0F != 0x0E || self.state.locked {
            return;
        }
        self.state.sram_pages = 0;
        if val & 0x40 != 0 {
            self.map(0, PAGES, |_| OPEN);
        } else if val & 0x80 != 0 {
            let sram_page = ((self.sram.start >> 16) as usize).min(PAGES);
            self.state.sram_pages = page_range(sram_page, PAGES);
            self.map(0, PAGES, |page| {
                (if page < 4 { 0x38 + page } else { page }) as u8
            });
        } else {
            self.map(0, PAGES, |page| page as u8);
        }
        self.state.locked = val & 0x20 != 0;
    }

    /// SF-004. `regs[0]` is the first 64 KB bank, `regs[1]` whether 1.25 MB are
    /// mapped from there (else 256 KB repeat), `regs[2]` whether ROM is off.
    fn write_sf004(&mut self, addr: u32, val: u8) {
        if self.state.locked {
            return;
        }
        match (addr >> 8) & 0x0F {
            0x0D => {
                self.state.sram_pages = if val & 0x80 != 0 {
                    page_range(0x20, 0x30)
                } else {
                    0
                };
                self.refresh();
                return;
            }
            0x0E => {
                self.state.regs[2] = val & 0x20;
                if val & 0x20 == 0 {
                    self.state.regs[1] = val & 0x40;
                }
                self.state.locked = val & 0x80 == 0;
            }
            0x0F => self.state.regs[0] = ((val >> 4) & 7) << 2,
            _ => return,
        }
        let [first, linear, off, _] = self.state.regs;
        self.map(0, 0x20, |page| {
            let page = page as u8;
            if off != 0 || (linear != 0 && page >= 0x14) {
                OPEN
            } else if linear != 0 {
                (first + page) & 0x1F
            } else {
                first + (page & 3)
            }
        });
    }

    // --- Save states ---

    /// The bank-switching state.
    #[must_use]
    pub fn mapper(&self) -> Mapper {
        let s = &self.state;
        Mapper::Paged {
            pages: s.pages.to_vec(),
            sram_pages: s.sram_pages,
            sram_protected: s.sram_protected,
            regs: s.regs,
            bank: s.bank,
            locked: s.locked,
        }
    }

    /// Restores banks and backup memory saved with the same ROM. Values a
    /// damaged state could hold are harmless: unknown banks read as erased ROM.
    pub fn restore(&mut self, mapper: &Mapper, sram: &CartSram, eeprom: &Eeprom) {
        self.sram.restore(sram);
        self.eeprom.restore(eeprom);
        match mapper {
            Mapper::Paged {
                pages,
                sram_pages,
                sram_protected,
                regs,
                bank,
                locked,
            } => {
                self.state = BoardState {
                    pages: core::array::from_fn(|i| pages.get(i).copied().unwrap_or(OPEN)),
                    sram_pages: if self.sram.fitted { *sram_pages } else { 0 },
                    sram_protected: *sram_protected,
                    regs: *regs,
                    bank: *bank,
                    locked: *locked,
                };
            }
            Mapper::Flat | Mapper::Ssf2 { .. } => {
                let eeprom_bus = self.eeprom.clone();
                self.power_cycle();
                self.eeprom = eeprom_bus;
                if let Mapper::Ssf2 { banks } = mapper {
                    self.map_512k(8, PAGES, |window| banks[window]);
                }
                match sram.enabled {
                    Some(true) => self.write_sram_control(1),
                    // Undeclared RAM used to map itself on the first write; it
                    // is mapped from power-on now, so leave it.
                    Some(false) if self.sram.has_battery => self.write_sram_control(0),
                    _ => {}
                }
            }
        }
        self.refresh();
    }
}

/// Bits `from..to` of a page mask.
const fn page_range(from: usize, to: usize) -> u64 {
    let mut mask = 0;
    let mut page = from;
    while page < to {
        mask |= 1 << page;
        page += 1;
    }
    mask
}

/// The scrambler chip's answer: `value` rearranged as `mode` says.
const fn scramble(value: u8, mode: u8) -> u8 {
    match mode & 3 {
        0 => value << 1,
        1 => value >> 1,
        2 => value.rotate_left(4),
        _ => value.reverse_bits(),
    }
}
