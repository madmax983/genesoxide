//! Cartridge backup RAM: which cartridges have it, where it sits and which
//! byte lanes it drives, and its contents.
//!
//! Whether it is currently mapped over the ROM is the board's business
//! ([`Cartridge`](super::Cartridge)). `verus/cart_sram.rs` mirrors
//! [`CartSram::index_of`], [`CartSram::read`] and [`CartSram::write`] and
//! proves that a write is read back and disturbs no other address.

use serde::{Deserialize, Serialize};

use super::info::RomInfo;
use crate::prelude::*;
use crate::rom::SramLayout;

/// Largest backup RAM: one 64 KB page of addresses.
const WINDOW: u32 = 0x1_0000;
/// The buffer grows in steps of this many bytes.
const GROWTH: usize = 0x2000;
/// Usual start of the backup RAM.
const DEFAULT_START: u32 = 0x20_0000;

/// Cartridge backup RAM.
///
/// The buffer holds only the bytes that exist: an odd-lane RAM stores one byte
/// per word address. It may be shorter than the window; bytes past its end read
/// as [`fill`](Self::fill) and it grows when they are written. So a header that
/// understates the size loses nothing, and a cartridge that never uses the RAM
/// its lack of a header makes us assume spends no memory on it (ADR 0017).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CartSram {
    /// Contents.
    pub data: Vec<u8>,
    /// True if the cartridge has (or must be assumed to have) backup RAM.
    #[serde(default)]
    pub fitted: bool,
    /// True if the header or a known-title rule declares the RAM.
    pub has_battery: bool,
    /// True once the game wrote to it.
    pub touched: bool,
    /// First address (68000 space).
    pub start: u32,
    /// Last address the header declares.
    pub end: u32,
    /// Byte lanes the RAM drives.
    pub layout: SramLayout,
    /// Set on every write; cleared by the host after flushing to disk.
    pub dirty: bool,
    /// Value of bytes never written. Most games expect 0xFF.
    #[serde(default = "erased")]
    pub fill: u8,
    /// Whether the RAM was mapped, in save states older than the board's page
    /// table. Read once by a load, never written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

const fn erased() -> u8 {
    0xFF
}

/// Header lies and omissions, by product code or title.
fn known_window(info: &RomInfo) -> Option<(u32, u32)> {
    let product = |code| info.product.contains(code);
    let sf_board = |number| info.program_type == "SF" && product(number);
    if product("T-26013") {
        // Psy-O-Blade: wrong header.
        return Some((0x20_0001, 0x20_3FFF));
    }
    if info.declares_ram() {
        return None;
    }
    if product("T-50086") || product("T-50286") {
        // PGA Tour Golf, Buck Rogers.
        Some((0x20_0001, 0x20_3FFF))
    } else if product("ACLD007") {
        // Winter Challenge.
        Some((0x20_0001, 0x20_0FFF))
    } else if info.checksum == 0x8104 && matches!(info.computed, 0xAEAA | 0x8DBA) {
        // Xin Qigai Wangzi: above the ROM area.
        Some((0x40_0001, 0x40_FFFF))
    } else if info.checksum == 0 && info.computed == 0x1F7F {
        // Radica Sensible Soccer Plus.
        Some((0x20_0001, 0x20_3FFF))
    } else if sf_board("001") {
        // The last board revision banks it in, older ones keep it above ROM.
        Some(if info.checksum == 0x3E08 {
            (0x3C_0001, 0x3C_FFFF)
        } else {
            (0x40_0001, 0x40_FFFF)
        })
    } else if sf_board("004")
        || (info.overseas.contains("SONIC & KNUCKLES") && info.size == 0x40_0000)
    {
        // SF-004; Sonic 3 & Knuckles, which uses the RAM on Sonic 3's board.
        Some((0x20_0001, 0x20_3FFF))
    } else {
        None
    }
}

impl CartSram {
    /// No backup RAM.
    pub(crate) const fn empty() -> Self {
        Self {
            data: Vec::new(),
            fitted: false,
            has_battery: false,
            touched: false,
            start: DEFAULT_START,
            end: DEFAULT_START + WINDOW - 1,
            layout: SramLayout::Both,
            dirty: false,
            fill: erased(),
            enabled: None,
        }
    }

    /// Works out the backup RAM of a cartridge.
    pub(crate) fn for_rom(info: &RomInfo) -> Self {
        let mut sram = Self::empty();
        if info.overseas.contains("Sonic 1 Remastered") {
            // Crashes unless the RAM starts out zeroed.
            sram.fill = 0;
        }
        if let Some((start, end)) = known_window(info) {
            sram.declare(start, end, SramLayout::OddOnly);
        } else if info.declares_ram() {
            let (start, mut end) = info.backup_window();
            if start == 0xFF_0000 {
                // The header describes the console's work RAM.
                return Self::empty();
            }
            if start >= 0x80_0000 {
                sram.declare(DEFAULT_START, DEFAULT_START + WINDOW - 1, SramLayout::Both);
            } else {
                if end < start || end - start >= WINDOW {
                    end = start + WINDOW - 1;
                }
                sram.declare(start, end, SramLayout::from_header(info.backup[2], start));
            }
        } else {
            // Without a header, assume RAM behind any ROM that leaves room for
            // it, except where games probe that area: Pugsy writes there as a
            // copy protection, and Sonic 2 expects its ROM mirrored there.
            let probes = info.product.contains("T-113016")
                || info.overseas.contains("SONIC THE HEDGEHOG 2")
                || info.overseas.contains("SONIC & KNUCKLES");
            sram.fitted = info.size <= 0x20_0000 && !probes;
        }
        sram
    }

    /// Fits a RAM whose window is known and allocates it.
    pub(crate) fn declare(&mut self, start: u32, end: u32, layout: SramLayout) {
        self.fitted = true;
        self.has_battery = true;
        self.start = start;
        self.end = end;
        self.layout = layout;
        let len = self.offset_of(end) as usize + 1;
        self.data = vec![self.fill; len.min(self.capacity())];
    }

    /// Most bytes the buffer can hold.
    pub(crate) const fn capacity(&self) -> usize {
        match self.layout {
            SramLayout::Both => WINDOW as usize,
            SramLayout::EvenOnly | SramLayout::OddOnly => WINDOW as usize / 2,
        }
    }

    /// Buffer offset of `addr`, ignoring its lane. The RAM decodes A0-A15
    /// relative to its start, so every address has an offset within
    /// [`capacity`](Self::capacity).
    const fn offset_of(&self, addr: u32) -> u32 {
        // Lane RAMs often declare the odd address as their start.
        match self.layout {
            SramLayout::Both => addr.wrapping_sub(self.start) & (WINDOW - 1),
            SramLayout::EvenOnly | SramLayout::OddOnly => {
                (addr.wrapping_sub(self.start & !1) & (WINDOW - 1)) >> 1
            }
        }
    }

    /// Buffer index behind `addr`, or `None` on a byte lane the RAM does not
    /// drive.
    const fn index_of(&self, addr: u32) -> Option<usize> {
        let driven = match self.layout {
            SramLayout::Both => true,
            SramLayout::EvenOnly => addr & 1 == 0,
            SramLayout::OddOnly => addr & 1 == 1,
        };
        if driven {
            Some(self.offset_of(addr) as usize)
        } else {
            None
        }
    }

    /// Reads the byte at `addr`. A lane without RAM reads 0xFF.
    pub(crate) fn read(&self, addr: u32) -> u8 {
        self.index_of(addr)
            .map_or(0xFF, |i| self.data.get(i).copied().unwrap_or(self.fill))
    }

    /// Writes the byte at `addr`; ignored on a lane without RAM.
    pub(crate) fn write(&mut self, addr: u32, val: u8) {
        let Some(i) = self.index_of(addr) else {
            return;
        };
        if i >= self.data.len() {
            self.data.resize((i / GROWTH + 1) * GROWTH, self.fill);
        }
        self.data[i] = val;
        self.touched = true;
        self.dirty = true;
    }

    /// Loads a persisted save and leaves the RAM clean.
    pub(crate) fn load(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(self.capacity());
        if n > self.data.len() {
            self.data.resize(n, self.fill);
        }
        self.data[..n].copy_from_slice(&bytes[..n]);
        self.dirty = false;
    }

    /// Takes the contents of `saved`, which belongs to the same ROM. Where the
    /// RAM sits comes from the ROM, so a state written before a detection fix
    /// cannot bring the wrong wiring back.
    pub(crate) fn restore(&mut self, saved: &Self) {
        self.data.clone_from(&saved.data);
        self.data.truncate(self.capacity());
        self.touched = saved.touched;
        self.dirty = saved.dirty;
    }

    /// A copy without the contents, for the rewind delta encoder.
    pub(crate) const fn header_clone(&self) -> Self {
        Self {
            data: Vec::new(),
            fitted: self.fitted,
            has_battery: self.has_battery,
            touched: self.touched,
            start: self.start,
            end: self.end,
            layout: self.layout,
            dirty: self.dirty,
            fill: self.fill,
            enabled: self.enabled,
        }
    }

    /// Takes every field but the contents from `header`.
    pub(crate) fn restore_header(&mut self, header: &Self) {
        *self = Self {
            data: core::mem::take(&mut self.data),
            ..header.clone()
        };
    }

    /// True if there is data worth writing to a `.srm` file.
    pub(crate) const fn worth_saving(&self) -> bool {
        self.fitted && (self.has_battery || self.touched)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn info(product: &str, backup: Option<(u8, u32, u32)>, size: usize) -> RomInfo {
        let mut rom = vec![0u8; size];
        rom[0x182..0x182 + product.len()].copy_from_slice(product.as_bytes());
        if let Some((flags, start, end)) = backup {
            rom[0x1B0..0x1B4].copy_from_slice(&[b'R', b'A', flags, 0x20]);
            rom[0x1B4..0x1B8].copy_from_slice(&start.to_be_bytes());
            rom[0x1B8..0x1BC].copy_from_slice(&end.to_be_bytes());
        }
        RomInfo::new(&rom)
    }

    fn sram(flags: u8, start: u32, end: u32) -> CartSram {
        CartSram::for_rom(&info("GAME", Some((flags, start, end)), 0x1000))
    }

    #[test]
    fn retail_odd_lane_header_backs_odd_addresses() {
        // "RA" F8 20, 0x200001-0x203FFF: the descriptor most retail games use.
        let mut s = sram(0xF8, 0x20_0001, 0x20_3FFF);
        assert_eq!(s.layout, SramLayout::OddOnly);
        assert_eq!(s.data.len(), 0x2000);
        s.write(0x20_0001, 0x12);
        s.write(0x20_0003, 0x34);
        assert_eq!(s.data[..2], [0x12, 0x34]);
        assert_eq!(s.read(0x20_0003), 0x34);
        assert_eq!(s.read(0x20_0002), 0xFF, "even lane is not connected");
    }

    #[test]
    fn even_and_word_wide_headers() {
        let mut s = sram(0xF0, 0x20_0000, 0x20_3FFE);
        assert_eq!(s.layout, SramLayout::EvenOnly);
        s.write(0x20_0002, 7);
        s.write(0x20_0003, 9);
        assert_eq!((s.read(0x20_0002), s.read(0x20_0003)), (7, 0xFF));

        let s = sram(0xE0, 0x20_0000, 0x20_3FFF);
        assert_eq!((s.layout, s.data.len()), (SramLayout::Both, 0x4000));
    }

    #[test]
    fn unwritten_ram_reads_erased() {
        assert_eq!(sram(0xE0, 0x20_0000, 0x20_3FFF).read(0x20_0000), 0xFF);
    }

    #[test]
    fn invalid_windows_are_repaired() {
        assert!(!sram(0xF8, 0xFF_0000, 0xFF_FFFF).fitted);
        let s = sram(0xF8, 0xA0_0000, 0xA0_FFFF);
        assert_eq!((s.start, s.end), (0x20_0000, 0x20_FFFF));
        let s = sram(0xE0, 0x20_0000, 0x10_0000);
        assert_eq!((s.start, s.end), (0x20_0000, 0x20_FFFF));
        let s = sram(0xE0, 0x20_0000, 0x3F_FFFF);
        assert_eq!(s.data.len(), 0x1_0000);
    }

    #[test]
    fn known_titles_without_a_header() {
        for (product, end) in [
            (" T-50086 -00", 0x20_3FFF),
            (" ACLD007 -00", 0x20_0FFF),
            (" T-50286 -00", 0x20_3FFF),
        ] {
            let s = CartSram::for_rom(&info(product, None, 0x1000));
            assert_eq!((s.start, s.end), (0x20_0001, end), "{product}");
            assert_eq!(s.layout, SramLayout::OddOnly);
            assert!(s.has_battery);
        }
        assert!(!CartSram::for_rom(&info(" T-113016-00", None, 0x1000)).fitted);
    }

    #[test]
    fn header_less_ram_needs_room_after_the_rom() {
        assert!(CartSram::for_rom(&info("GAME", None, 0x20_0000)).fitted);
        assert!(!CartSram::for_rom(&info("GAME", None, 0x20_0002)).fitted);
    }

    #[test]
    fn header_less_ram_allocates_only_what_is_written() {
        let mut s = CartSram::for_rom(&info("GAME", None, 0x1000));
        assert_eq!(s.data.len(), 0);
        assert!(!s.worth_saving());
        s.write(0x20_0010, 5);
        assert_eq!(s.data.len(), GROWTH);
        s.write(0x20_FFFF, 6);
        assert_eq!(s.data.len(), 0x1_0000);
        assert_eq!((s.read(0x20_0010), s.read(0x20_FFFF)), (5, 6));
        assert!(s.worth_saving());
    }

    #[test]
    fn a_window_that_starts_inside_a_page_keeps_its_offsets() {
        let mut s = sram(0xE0, 0x20_4000, 0x20_4FFF);
        s.write(0x20_4000, 1);
        assert_eq!(s.data[0], 1);
        assert_eq!(s.data.len(), 0x1000);
    }

    fn any_sram() -> impl Strategy<Value = CartSram> {
        (
            prop_oneof![Just(0xE0u8), Just(0xF0), Just(0xF8), Just(0xE8)],
            0u32..0x1_0000,
            0u32..0x1_8000,
        )
            .prop_map(|(flags, start, len)| sram(flags, 0x20_0000 + start, 0x20_0000 + start + len))
    }

    proptest! {
        /// Every access stays in the buffer's capacity, a write is read back,
        /// and it changes no other address of the page.
        #[test]
        fn writes_are_isolated(
            mut s in any_sram(),
            writes in proptest::collection::vec((0u32..0x1_0000, any::<u8>()), 1..24),
            other in 0u32..0x1_0000,
        ) {
            for (offset, val) in writes {
                let addr = 0x20_0000 + offset;
                let other = 0x20_0000 + other;
                let before = s.read(other);
                let driven = s.index_of(addr).is_some();
                s.write(addr, val);
                prop_assert!(s.data.len() <= s.capacity());
                prop_assert_eq!(s.read(addr), if driven { val } else { 0xFF });
                if other != addr {
                    prop_assert_eq!(s.read(other), before);
                }
            }
        }
    }
}
