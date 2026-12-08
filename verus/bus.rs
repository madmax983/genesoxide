//! Verus specification and proof of the 68000 memory map.
//!
//! This file mirrors `crates/genesoxide-core/src/bus.rs` (`BusRegion` and
//! `map_region`; the runtime `match` on address ranges is written here as the
//! equivalent `if` chain) and proves, for every 32-bit address:
//!
//! * `map_region` is exactly the documented memory map (`region_of`), a
//!   total function of the low 24 address bits;
//! * the upper address byte is never decoded (the 68000 has 24 address
//!   lines);
//! * the regions are disjoint, ordered intervals;
//! * work RAM repeats every 64 KB from `0xE00000` to `0xFFFFFF`.
//!
//! The runtime module's tests and proptests check `map_region` against an
//! independent range table. Keep the two in step: change the spec first,
//! then the runtime code.
//!
//! Run with: `verus verus/bus.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub enum BusRegion {
    CartridgeRom,
    CartridgeExtended,
    Z80Area,
    IoRegisters,
    ControlRegisters,
    Vdp,
    WorkRam,
    Unmapped,
}

/// The documented memory map, over 24-bit addresses.
pub open spec fn region_of(a: int) -> BusRegion {
    if 0 <= a <= 0x3F_FFFF {
        BusRegion::CartridgeRom
    } else if 0x40_0000 <= a <= 0x7F_FFFF {
        BusRegion::CartridgeExtended
    } else if 0xA0_0000 <= a <= 0xA0_FFFF {
        BusRegion::Z80Area
    } else if 0xA1_0000 <= a <= 0xA1_001F {
        BusRegion::IoRegisters
    } else if 0xA1_1100 <= a <= 0xA1_1201 {
        BusRegion::ControlRegisters
    } else if 0xC0_0000 <= a <= 0xC0_001F {
        BusRegion::Vdp
    } else if 0xE0_0000 <= a <= 0xFF_FFFF {
        BusRegion::WorkRam
    } else {
        BusRegion::Unmapped
    }
}

pub fn map_region(addr: u32) -> (r: BusRegion)
    ensures
        r == region_of((addr & 0x00FF_FFFF) as int),
{
    // Mask to 24 bits
    let addr = addr & 0x00FF_FFFF;

    if addr <= 0x3F_FFFF {
        BusRegion::CartridgeRom
    } else if 0x40_0000 <= addr && addr <= 0x7F_FFFF {
        BusRegion::CartridgeExtended
    } else if 0xA0_0000 <= addr && addr <= 0xA0_FFFF {
        BusRegion::Z80Area
    } else if 0xA1_0000 <= addr && addr <= 0xA1_001F {
        BusRegion::IoRegisters
    } else if 0xA1_1100 <= addr && addr <= 0xA1_1201 {
        BusRegion::ControlRegisters
    } else if 0xC0_0000 <= addr && addr <= 0xC0_001F {
        BusRegion::Vdp
    } else if 0xE0_0000 <= addr && addr <= 0xFF_FFFF {
        BusRegion::WorkRam
    } else {
        BusRegion::Unmapped
    }
}

/// The upper address byte is never decoded.
pub proof fn lemma_upper_byte_ignored(addr: u32, upper: u32)
    requires
        upper <= 0xFF,
    ensures
        region_of((((addr & 0x00FF_FFFF) | (upper << 24u32)) & 0x00FF_FFFF) as int) == region_of(
            (addr & 0x00FF_FFFF) as int,
        ),
{
    assert((((addr & 0x00FF_FFFF) | (upper << 24u32)) & 0x00FF_FFFF) == (addr & 0x00FF_FFFF))
        by (bit_vector)
        requires
            upper <= 0xFF,
    ;
}

/// Every masked address is a 24-bit address.
pub proof fn lemma_mask_is_24_bit(addr: u32)
    ensures
        (addr & 0x00FF_FFFF) <= 0x00FF_FFFF,
{
    assert((addr & 0x00FF_FFFF) <= 0x00FF_FFFF) by (bit_vector);
}

/// Work RAM repeats every 64 KB across 0xE00000..=0xFFFFFF.
pub proof fn lemma_work_ram_mirror(bank: int, offset: int)
    requires
        0 <= bank < 0x20,
        0 <= offset < 0x1_0000,
    ensures
        region_of(0xE0_0000 + bank * 0x1_0000 + offset) == BusRegion::WorkRam,
{
    assert(0 <= bank * 0x1_0000 <= 0x1F_0000) by (nonlinear_arith)
        requires
            0 <= bank < 0x20,
    ;
}

/// The cartridge and work-RAM regions never overlap any device region:
/// a device address is never served by ROM or RAM.
pub proof fn lemma_device_windows_are_not_memory(a: int)
    requires
        region_of(a) == BusRegion::Z80Area || region_of(a) == BusRegion::IoRegisters
            || region_of(a) == BusRegion::ControlRegisters || region_of(a) == BusRegion::Vdp,
    ensures
        0x80_0000 <= a < 0xE0_0000,
{
}

fn main() {
}

} // verus!
