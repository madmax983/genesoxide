//! Memory bus routing for the 68000's 24-bit address space.
//!
//! The Genesis has a 24-bit address space (0x000000 to 0xFFFFFF). This module
//! defines the distinct regions and maps addresses to their hardware targets.

/// Distinct regions of the Genesis 68000 memory map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BusRegion {
    /// Cartridge ROM (0x000000..=0x3FFFFF). Up to 4MB.
    CartridgeRom,
    /// Extended cartridge space (0x400000..=0x9FFFFF). Used by large ROMs and
    /// some boards; with no device there, reads return open bus.
    CartridgeExtended,
    /// Z80 address space window (0xA00000..=0xA0FFFF). 64KB banked.
    Z80Area,
    /// I/O registers (0xA10000..=0xA1001F). Controllers, region, TMSS.
    IoRegisters,
    /// The cartridge's register area (0xA13000..=0xA130FF, the `/TIME` select
    /// line): bank and SRAM control.
    CartridgeTime,
    /// Control registers (0xA11100..=0xA112FF). Z80 bus request (0xA111xx) and
    /// reset (0xA112xx); A1-A7 are not decoded.
    ControlRegisters,
    /// VDP ports: data, control, HV counter and PSG. The 32 bytes at 0xC00000
    /// repeat wherever [`VDP_DECODE_MASK`] matches (0xC0xxxx, 0xC8xxxx,
    /// 0xD0xxxx and 0xD8xxxx).
    Vdp,
    /// 68K work RAM. 64KB at 0xFF0000, mirrored every 64KB across
    /// 0xE00000..=0xFFFFFF (the RAM ignores address lines A16-A20).
    WorkRam,
    /// Unmapped address. Reads return open bus, writes are ignored.
    Unmapped,
}

/// Mask of the 68000's 24 address lines (A0-A23). A24-A31 do not exist.
pub const ADDRESS_MASK: u32 = 0x00FF_FFFF;

/// Size of 68000 work RAM, and the period of its mirroring.
pub const WORK_RAM_SIZE: usize = 0x1_0000;

/// Address lines the VDP port decode looks at, besides A0-A4 which pick the
/// port: they must read as `0xC00000`. A8-A15, A19 and A20 are ignored.
pub const VDP_DECODE_MASK: u32 = 0x00E7_00E0;

/// Maps a 24-bit 68000 address to its corresponding [`BusRegion`].
///
/// Only A0-A23 take part: bits 24-31 are ignored. The regions are disjoint
/// and every address maps to exactly one of them (`verus/bus.rs` proves the
/// exact ranges; the property tests below check them against a table).
///
/// # Examples
///
/// ```
/// use genesoxide_core::bus::{map_region, BusRegion};
///
/// assert_eq!(map_region(0x000000), BusRegion::CartridgeRom);
/// assert_eq!(map_region(0xC00000), BusRegion::Vdp);
/// assert_eq!(map_region(0xFF0000), BusRegion::WorkRam);
/// ```
#[must_use]
#[allow(clippy::manual_range_contains)] // `RangeInclusive::contains` is not const.
pub const fn map_region(addr: u32) -> BusRegion {
    let a = addr & ADDRESS_MASK;
    // An if-chain rather than range patterns so `verus/bus.rs` can mirror it.
    if a <= 0x3F_FFFF {
        BusRegion::CartridgeRom
    } else if a <= 0x9F_FFFF {
        BusRegion::CartridgeExtended
    } else if a >= 0xA0_0000 && a <= 0xA0_FFFF {
        BusRegion::Z80Area
    } else if a >= 0xA1_0000 && a <= 0xA1_001F {
        BusRegion::IoRegisters
    } else if a >= 0xA1_1100 && a <= 0xA1_12FF {
        BusRegion::ControlRegisters
    } else if a >= 0xA1_3000 && a <= 0xA1_30FF {
        BusRegion::CartridgeTime
    } else if a & VDP_DECODE_MASK == 0xC0_0000 {
        BusRegion::Vdp
    } else if a >= 0xE0_0000 {
        BusRegion::WorkRam
    } else {
        BusRegion::Unmapped
    }
}

/// Byte offset into the 64KB work RAM for a [`BusRegion::WorkRam`] address.
///
/// The RAM decodes only A0-A15, so all 32 64KB banks of `0xE00000..=0xFFFFFF`
/// alias the canonical bank at `0xFF0000`. The result is always below
/// [`WORK_RAM_SIZE`], so indexing a `[u8; WORK_RAM_SIZE]` with it (or with
/// `offset | 1`) cannot go out of bounds.
#[must_use]
pub const fn work_ram_offset(addr: u32) -> usize {
    (addr & 0xFFFF) as usize
}

/// What a byte access to a Z80-side address reaches.
///
/// The 68000 sees the whole 64KB Z80 address space through its
/// [`BusRegion::Z80Area`] window (`0xA00000 + z80_addr`), and the Z80 sees it
/// directly; both decode it with [`z80_window_target`], so a write lands on the
/// same device whichever CPU issues it. `verus/bus.rs` proves the ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Z80WindowTarget {
    /// Z80 RAM byte at this offset (8KB at `0x0000`, mirrored at `0x2000`).
    Ram(u16),
    /// YM2612 address latch of this port (`0x4000` port 0, `0x4002` port 1).
    YmAddress(u8),
    /// YM2612 data register of this port (`0x4001` port 0, `0x4003` port 1).
    YmData(u8),
    /// Sound-ROM bank shift register (`0x6000..=0x60FF`); see
    /// [`shift_z80_bank_bit`].
    BankRegister,
    /// SN76489 PSG (`0x7F00..=0x7FFF`; the Z80-side VDP window, where only
    /// the PSG is emulated).
    Psg,
    /// The Z80's banked window into 68000 space (`0x8000..=0xFFFF`). Only the
    /// Z80 can use it: the 68000 does not drive the Z80's A15, so it decodes
    /// `0xA08000..=0xA0FFFF` as `0xA00000..=0xA07FFF` (see [`m68k_z80_addr`]).
    BankedWindow,
    /// Nothing is decoded here (`0x4004..=0x5FFF`, `0x6100..=0x7EFF`).
    Unused,
}

/// Decodes a Z80-side address (see [`Z80WindowTarget`]).
///
/// # Examples
///
/// ```
/// use genesoxide_core::bus::{z80_window_target, Z80WindowTarget};
///
/// assert_eq!(z80_window_target(0x2010), Z80WindowTarget::Ram(0x0010));
/// assert_eq!(z80_window_target(0x6000), Z80WindowTarget::BankRegister);
/// assert_eq!(z80_window_target(0x7F11), Z80WindowTarget::Psg);
/// ```
#[must_use]
#[allow(clippy::manual_range_contains)] // `RangeInclusive::contains` is not const.
pub const fn z80_window_target(z80_addr: u16) -> Z80WindowTarget {
    // An if-chain rather than range patterns so `verus/bus.rs` can mirror it.
    if z80_addr <= 0x3FFF {
        Z80WindowTarget::Ram(z80_addr & 0x1FFF)
    } else if z80_addr == 0x4000 {
        Z80WindowTarget::YmAddress(0)
    } else if z80_addr == 0x4001 {
        Z80WindowTarget::YmData(0)
    } else if z80_addr == 0x4002 {
        Z80WindowTarget::YmAddress(1)
    } else if z80_addr == 0x4003 {
        Z80WindowTarget::YmData(1)
    } else if z80_addr >= 0x6000 && z80_addr <= 0x60FF {
        Z80WindowTarget::BankRegister
    } else if z80_addr >= 0x7F00 && z80_addr <= 0x7FFF {
        Z80WindowTarget::Psg
    } else if z80_addr >= 0x8000 {
        Z80WindowTarget::BankedWindow
    } else {
        Z80WindowTarget::Unused
    }
}

/// Shifts one bit into the Z80 sound-ROM bank register.
///
/// The bank register is a 9-bit serial shift register: each write feeds bit 0
/// of `val` in as the new top bit (ROM address bit 23) and shifts the prior
/// contents down, dropping the old bit 15. It supplies address bits 15-23 of
/// the Z80's `0x8000-0xFFFF` banked window, so the result only ever has bits
/// in `0xFF8000` (`verus/bus.rs` proves this and the shift).
#[must_use]
pub fn shift_z80_bank_bit(bank: u32, val: u8) -> u32 {
    // Mask the old value first: stray bits above A23 (e.g. from a hand-edited
    // snapshot) must not shift down into A23.
    (((bank & 0xFF_8000) >> 1) | ((u32::from(val) & 1) << 23)) & 0xFF_8000
}

/// The Z80 address a 68000 access to [`BusRegion::Z80Area`] reaches: A0-A14.
#[must_use]
pub const fn m68k_z80_addr(addr: u32) -> u16 {
    (addr & 0x7FFF) as u16
}

/// The byte a 68000 *word* write puts on the Z80's 8-bit data bus.
///
/// The Z80 area is 8 bits wide: a word write reaches its device with the
/// even-address (high) byte, as in Genesis Plus GX.
#[must_use]
pub const fn z80_window_word_byte(val: u16) -> u8 {
    (val >> 8) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn cartridge_rom_region() {
        assert_eq!(map_region(0x000000), BusRegion::CartridgeRom);
        assert_eq!(map_region(0x000100), BusRegion::CartridgeRom);
        assert_eq!(map_region(0x3FFFFF), BusRegion::CartridgeRom);
    }

    #[test]
    fn work_ram_region() {
        assert_eq!(map_region(0xFF0000), BusRegion::WorkRam);
        assert_eq!(map_region(0xFFFFFF), BusRegion::WorkRam);
    }

    #[test]
    fn work_ram_mirrors_from_e00000() {
        assert_eq!(map_region(0xE00000), BusRegion::WorkRam);
        assert_eq!(map_region(0xE0FFFF), BusRegion::WorkRam);
        assert_eq!(map_region(0xFE1234), BusRegion::WorkRam);
    }

    #[test]
    fn vdp_region() {
        assert_eq!(map_region(0xC00000), BusRegion::Vdp);
        assert_eq!(map_region(0xC00004), BusRegion::Vdp);
        assert_eq!(map_region(0xC00008), BusRegion::Vdp);
    }

    #[test]
    fn vdp_ports_are_mirrored() {
        for addr in [0xC0_0104, 0xC0_FF04, 0xC8_0004, 0xD0_0004, 0xD8_1204] {
            assert_eq!(map_region(addr), BusRegion::Vdp, "{addr:#08X}");
        }
    }

    #[test]
    fn io_region() {
        assert_eq!(map_region(0xA10000), BusRegion::IoRegisters);
        assert_eq!(map_region(0xA1001F), BusRegion::IoRegisters);
    }

    #[test]
    fn unmapped_returns_unmapped() {
        assert_eq!(map_region(0xB00000), BusRegion::Unmapped);
        assert_eq!(map_region(0xC10000), BusRegion::Unmapped);
        assert_eq!(map_region(0xC00020), BusRegion::Unmapped);
        assert_eq!(map_region(0xDFFFFF), BusRegion::Unmapped);
    }

    #[test]
    fn address_masked_to_24_bits() {
        // Bit 24+ should be ignored
        assert_eq!(map_region(0xFF_FF0000), BusRegion::WorkRam);
    }

    #[test]
    fn region_boundaries() {
        assert_eq!(map_region(0x40_0000), BusRegion::CartridgeExtended);
        assert_eq!(map_region(0x9F_FFFF), BusRegion::CartridgeExtended);
        assert_eq!(map_region(0xA0_0000), BusRegion::Z80Area);
        assert_eq!(map_region(0xA0_FFFF), BusRegion::Z80Area);
        assert_eq!(map_region(0xA1_0020), BusRegion::Unmapped);
        assert_eq!(map_region(0xA1_10FF), BusRegion::Unmapped);
        assert_eq!(map_region(0xA1_1100), BusRegion::ControlRegisters);
        assert_eq!(map_region(0xA1_12FF), BusRegion::ControlRegisters);
        assert_eq!(map_region(0xA1_1300), BusRegion::Unmapped);
        assert_eq!(map_region(0xA1_2FFF), BusRegion::Unmapped);
        assert_eq!(map_region(0xA1_3000), BusRegion::CartridgeTime);
        assert_eq!(map_region(0xA1_30FF), BusRegion::CartridgeTime);
        assert_eq!(map_region(0xA1_3100), BusRegion::Unmapped);
        assert_eq!(map_region(0xC0_001F), BusRegion::Vdp);
        assert_eq!(map_region(0xC0_0020), BusRegion::Unmapped);
    }

    #[test]
    fn work_ram_offset_aliases_every_mirror() {
        assert_eq!(work_ram_offset(0xFF_1234), 0x1234);
        assert_eq!(work_ram_offset(0xE0_1234), 0x1234);
        assert_eq!(work_ram_offset(0xFF_FFFF), 0xFFFF);
    }

    /// Reference memory map: inclusive 24-bit ranges, first match wins.
    #[test]
    fn z80_window_targets() {
        assert_eq!(z80_window_target(0x0000), Z80WindowTarget::Ram(0));
        assert_eq!(z80_window_target(0x1FFF), Z80WindowTarget::Ram(0x1FFF));
        assert_eq!(z80_window_target(0x3FFF), Z80WindowTarget::Ram(0x1FFF));
        assert_eq!(z80_window_target(0x4000), Z80WindowTarget::YmAddress(0));
        assert_eq!(z80_window_target(0x4001), Z80WindowTarget::YmData(0));
        assert_eq!(z80_window_target(0x4002), Z80WindowTarget::YmAddress(1));
        assert_eq!(z80_window_target(0x4003), Z80WindowTarget::YmData(1));
        assert_eq!(z80_window_target(0x4004), Z80WindowTarget::Unused);
        assert_eq!(z80_window_target(0x5FFF), Z80WindowTarget::Unused);
        assert_eq!(z80_window_target(0x6000), Z80WindowTarget::BankRegister);
        assert_eq!(z80_window_target(0x60FF), Z80WindowTarget::BankRegister);
        assert_eq!(z80_window_target(0x6100), Z80WindowTarget::Unused);
        assert_eq!(z80_window_target(0x7EFF), Z80WindowTarget::Unused);
        assert_eq!(z80_window_target(0x7F00), Z80WindowTarget::Psg);
        assert_eq!(z80_window_target(0x7F11), Z80WindowTarget::Psg);
        assert_eq!(z80_window_target(0x7FFF), Z80WindowTarget::Psg);
        assert_eq!(z80_window_target(0x8000), Z80WindowTarget::BankedWindow);
        assert_eq!(z80_window_target(0xFFFF), Z80WindowTarget::BankedWindow);
    }

    #[test]
    fn nine_bank_writes_load_a_full_bank() {
        // Program bank 0x1FF8000 >> 15 = bank number 0b1_0110_0101 (A15 first).
        let bank_number: u32 = 0b1_0110_0101;
        let mut bank = 0xFF_8000; // all-ones garbage from earlier writes
        for bit in 0..9 {
            bank = shift_z80_bank_bit(bank, ((bank_number >> bit) & 1) as u8 | 0xFE);
        }
        assert_eq!(bank, bank_number << 15);
    }

    #[test]
    fn word_write_drives_high_byte_onto_z80_bus() {
        assert_eq!(z80_window_word_byte(0x9F00), 0x9F);
        assert_eq!(z80_window_word_byte(0x0001), 0x00);
    }

    /// Reference Z80-space decode, written independently of the if-chain.
    fn z80_reference(a: u16) -> Z80WindowTarget {
        match a {
            0x0000..=0x3FFF => Z80WindowTarget::Ram(a % 0x2000),
            0x4000..=0x4003 => {
                let port = u8::from(a >= 0x4002);
                if a.is_multiple_of(2) {
                    Z80WindowTarget::YmAddress(port)
                } else {
                    Z80WindowTarget::YmData(port)
                }
            }
            0x6000..=0x60FF => Z80WindowTarget::BankRegister,
            0x7F00..=0x7FFF => Z80WindowTarget::Psg,
            0x8000..=0xFFFF => Z80WindowTarget::BankedWindow,
            _ => Z80WindowTarget::Unused,
        }
    }

    #[test]
    fn z80_window_target_matches_reference_for_every_address() {
        for a in 0..=u16::MAX {
            assert_eq!(z80_window_target(a), z80_reference(a), "{a:#06X}");
        }
    }

    const MAP: [(u32, u32, BusRegion); 8] = [
        (0x00_0000, 0x3F_FFFF, BusRegion::CartridgeRom),
        (0x40_0000, 0x9F_FFFF, BusRegion::CartridgeExtended),
        (0xA0_0000, 0xA0_FFFF, BusRegion::Z80Area),
        (0xA1_0000, 0xA1_001F, BusRegion::IoRegisters),
        (0xA1_1100, 0xA1_12FF, BusRegion::ControlRegisters),
        (0xA1_3000, 0xA1_30FF, BusRegion::CartridgeTime),
        (0xC0_0000, 0xC0_001F, BusRegion::Vdp),
        (0xE0_0000, 0xFF_FFFF, BusRegion::WorkRam),
    ];

    /// Addresses near every region boundary, plus anything else.
    fn interesting_addr() -> impl Strategy<Value = u32> {
        let edges: Vec<u32> = MAP
            .iter()
            .flat_map(|&(lo, hi, _)| [lo, hi])
            .flat_map(|e| [e.wrapping_sub(1), e, e.wrapping_add(1)])
            .collect();
        prop_oneof![
            proptest::sample::select(edges),
            any::<u32>(),
            0xA0_0000u32..0xC1_0000,
        ]
    }

    proptest! {
        /// `map_region` agrees with the reference table, and the table's
        /// ranges are disjoint, for any 32-bit address.
        #[test]
        fn map_region_matches_reference_table(addr in interesting_addr()) {
            let a = addr & ADDRESS_MASK;
            // Fold the VDP mirrors onto the ports the table lists.
            let bank = a >> 16;
            let mirror = [0xC0, 0xC8, 0xD0, 0xD8].contains(&bank) && a & 0xE0 == 0;
            let a = if mirror { 0xC0_0000 | (a & 0x1F) } else { a };
            let hits: Vec<BusRegion> = MAP
                .iter()
                .filter(|&&(lo, hi, _)| (lo..=hi).contains(&a))
                .map(|&(_, _, r)| r)
                .collect();
            prop_assert!(hits.len() <= 1, "overlapping regions at {a:#08X}");
            let expected = hits.first().copied().unwrap_or(BusRegion::Unmapped);
            prop_assert_eq!(map_region(addr), expected);
        }

        /// A24-A31 never change the decoded region.
        #[test]
        fn upper_address_bits_are_ignored(addr: u32, high: u8) {
            let aliased = (addr & ADDRESS_MASK) | (u32::from(high) << 24);
            prop_assert_eq!(map_region(addr), map_region(aliased));
        }

        /// Every work-RAM mirror reaches the same byte as `0xFF0000 + offset`,
        /// and the offset (and its odd partner) is always in bounds.
        #[test]
        fn work_ram_mirrors_alias(addr in 0xE0_0000u32..=0xFF_FFFF) {
            prop_assert_eq!(map_region(addr), BusRegion::WorkRam);
            let off = work_ram_offset(addr);
            prop_assert!(off < WORK_RAM_SIZE);
            // The odd byte of a word access is in bounds too.
            let odd_partner = off | 1;
            prop_assert!(odd_partner < WORK_RAM_SIZE);
            prop_assert_eq!(off, work_ram_offset(0xFF_0000 | addr));
        }

        /// A bank write keeps only A15-A23, puts bit 0 of the value in A23,
        /// and shifts the old A16-A23 down to A15-A22.
        #[test]
        fn bank_shift_register(bank: u32, val: u8) {
            let r = shift_z80_bank_bit(bank, val);
            prop_assert_eq!(r & !0xFF_8000, 0);
            prop_assert_eq!((r >> 23) & 1, u32::from(val & 1));
            prop_assert_eq!((r >> 15) & 0xFF, (bank >> 16) & 0xFF);
        }
    }
}
