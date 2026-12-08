//! Memory bus routing for the 68000's 24-bit address space.
//!
//! The Genesis has a 24-bit address space (0x000000 to 0xFFFFFF). This module
//! defines the distinct regions and maps addresses to their hardware targets.

/// Distinct regions of the Genesis 68000 memory map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

/// Maps a 24-bit 68000 address to its corresponding [`BusRegion`].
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
pub fn map_region(addr: u32) -> BusRegion {
    // Mask to 24 bits
    let addr = addr & 0x00FF_FFFF;

    match addr {
        0x000000..=0x3FFFFF => BusRegion::CartridgeRom,
        0x400000..=0x7FFFFF => BusRegion::CartridgeExtended,
        0xA00000..=0xA0FFFF => BusRegion::Z80Area,
        0xA10000..=0xA1001F => BusRegion::IoRegisters,
        0xA11100..=0xA11201 => BusRegion::ControlRegisters,
        0xC00000..=0xC0001F => BusRegion::Vdp,
        0xE00000..=0xFFFFFF => BusRegion::WorkRam,
        _ => BusRegion::Unmapped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Reference memory map: inclusive 24-bit ranges, checked in order.
    const MAP: &[(u32, u32, BusRegion)] = &[
        (0x00_0000, 0x3F_FFFF, BusRegion::CartridgeRom),
        (0x40_0000, 0x7F_FFFF, BusRegion::CartridgeExtended),
        (0xA0_0000, 0xA0_FFFF, BusRegion::Z80Area),
        (0xA1_0000, 0xA1_001F, BusRegion::IoRegisters),
        (0xA1_1100, 0xA1_1201, BusRegion::ControlRegisters),
        (0xC0_0000, 0xC0_001F, BusRegion::Vdp),
        (0xE0_0000, 0xFF_FFFF, BusRegion::WorkRam),
    ];

    fn reference_region(addr: u32) -> BusRegion {
        let a = addr & 0x00FF_FFFF;
        MAP.iter()
            .find(|&&(lo, hi, _)| (lo..=hi).contains(&a))
            .map_or(BusRegion::Unmapped, |&(_, _, r)| r)
    }

    #[test]
    fn reference_map_ranges_are_disjoint_and_ordered() {
        for pair in MAP.windows(2) {
            assert!(pair[0].1 < pair[1].0, "{pair:?}");
        }
    }

    #[test]
    fn region_boundaries_match_reference() {
        for &(lo, hi, region) in MAP {
            assert_eq!(map_region(lo), region);
            assert_eq!(map_region(hi), region);
            if lo > 0 {
                assert_eq!(map_region(lo - 1), reference_region(lo - 1));
            }
            assert_eq!(
                map_region(hi.wrapping_add(1)),
                reference_region(hi.wrapping_add(1))
            );
        }
    }

    proptest::proptest! {
        /// `map_region` agrees with the reference memory map everywhere.
        #[test]
        fn map_region_matches_reference(addr: u32) {
            proptest::prop_assert_eq!(map_region(addr), reference_region(addr));
        }

        /// Only the low 24 address bits are decoded.
        #[test]
        fn upper_address_byte_is_ignored(addr: u32, upper: u8) {
            let aliased = (addr & 0x00FF_FFFF) | (u32::from(upper) << 24);
            proptest::prop_assert_eq!(map_region(addr), map_region(aliased));
        }

        /// Work RAM repeats every 64 KB from 0xE00000.
        #[test]
        fn work_ram_mirror_is_every_64k(offset in 0u32..0x1_0000, bank in 0u32..0x20) {
            proptest::prop_assert_eq!(map_region(0xE0_0000 + bank * 0x1_0000 + offset), BusRegion::WorkRam);
        }
    }
}
