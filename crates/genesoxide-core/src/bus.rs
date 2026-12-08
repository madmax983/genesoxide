//! Memory bus routing for the 68000's 24-bit address space.
//!
//! The Genesis has a 24-bit address space (0x000000 to 0xFFFFFF). This module
//! defines the distinct regions and maps addresses to their hardware targets.

/// Distinct regions of the Genesis 68000 memory map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BusRegion {
    /// Cartridge ROM (0x000000..=0x3FFFFF). Up to 4MB.
    CartridgeRom,
    /// Extended cartridge space (0x400000..=0x7FFFFF). Used by some mappers;
    /// with no device there, reads return open bus.
    CartridgeExtended,
    /// Z80 address space window (0xA00000..=0xA0FFFF). 64KB banked.
    Z80Area,
    /// I/O registers (0xA10000..=0xA1001F). Controllers, region, TMSS.
    IoRegisters,
    /// Control registers (0xA11100..=0xA11201). Z80 bus request/reset.
    ControlRegisters,
    /// VDP ports (0xC00000..=0xC0001F). Data, control, HV counter.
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
    } else if a <= 0x7F_FFFF {
        BusRegion::CartridgeExtended
    } else if a >= 0xA0_0000 && a <= 0xA0_FFFF {
        BusRegion::Z80Area
    } else if a >= 0xA1_0000 && a <= 0xA1_001F {
        BusRegion::IoRegisters
    } else if a >= 0xA1_1100 && a <= 0xA1_1201 {
        BusRegion::ControlRegisters
    } else if a >= 0xC0_0000 && a <= 0xC0_001F {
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
    fn io_region() {
        assert_eq!(map_region(0xA10000), BusRegion::IoRegisters);
        assert_eq!(map_region(0xA1001F), BusRegion::IoRegisters);
    }

    #[test]
    fn unmapped_returns_unmapped() {
        assert_eq!(map_region(0x800000), BusRegion::Unmapped);
        assert_eq!(map_region(0xD00000), BusRegion::Unmapped);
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
        assert_eq!(map_region(0x7F_FFFF), BusRegion::CartridgeExtended);
        assert_eq!(map_region(0x9F_FFFF), BusRegion::Unmapped);
        assert_eq!(map_region(0xA0_0000), BusRegion::Z80Area);
        assert_eq!(map_region(0xA0_FFFF), BusRegion::Z80Area);
        assert_eq!(map_region(0xA1_0020), BusRegion::Unmapped);
        assert_eq!(map_region(0xA1_10FF), BusRegion::Unmapped);
        assert_eq!(map_region(0xA1_1100), BusRegion::ControlRegisters);
        assert_eq!(map_region(0xA1_1201), BusRegion::ControlRegisters);
        assert_eq!(map_region(0xA1_1202), BusRegion::Unmapped);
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
    const MAP: [(u32, u32, BusRegion); 7] = [
        (0x00_0000, 0x3F_FFFF, BusRegion::CartridgeRom),
        (0x40_0000, 0x7F_FFFF, BusRegion::CartridgeExtended),
        (0xA0_0000, 0xA0_FFFF, BusRegion::Z80Area),
        (0xA1_0000, 0xA1_001F, BusRegion::IoRegisters),
        (0xA1_1100, 0xA1_1201, BusRegion::ControlRegisters),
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
    }
}
