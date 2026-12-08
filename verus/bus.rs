//! Verus specification and proof of the 68000 bus memory map.
//!
//! This file mirrors `crates/genesoxide-core/src/bus.rs` (same type, same
//! code) so its executable functions are checked against the specs below.
//! It proves, for every 32-bit address:
//!
//! * `map_region` decodes exactly the documented 24-bit ranges, so the
//!   regions are disjoint and cover the whole address space (an address is
//!   in exactly one region; `Unmapped` is everything else);
//! * address lines A24-A31 never change the decoded region;
//! * work RAM decodes only A0-A15: every mirror in `0xE00000..=0xFFFFFF`
//!   reaches the same byte as the canonical bank at `0xFF0000`, and the
//!   offset (and its odd partner, `offset | 1`) is always inside the 64KB.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/bus.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const ADDRESS_MASK: u32 = 0x00FF_FFFF;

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

/// The address the 68000 actually drives onto A0-A23.
pub open spec fn a24(addr: u32) -> u32 {
    addr & 0xFF_FFFFu32
}

/// The Genesis memory map, as inclusive ranges of 24-bit addresses.
pub open spec fn in_region(r: BusRegion, a: u32) -> bool {
    match r {
        BusRegion::CartridgeRom => a <= 0x3F_FFFF,
        BusRegion::CartridgeExtended => 0x40_0000 <= a <= 0x7F_FFFF,
        BusRegion::Z80Area => 0xA0_0000 <= a <= 0xA0_FFFF,
        BusRegion::IoRegisters => 0xA1_0000 <= a <= 0xA1_001F,
        BusRegion::ControlRegisters => 0xA1_1100 <= a <= 0xA1_1201,
        BusRegion::Vdp => 0xC0_0000 <= a <= 0xC0_001F,
        BusRegion::WorkRam => 0xE0_0000 <= a <= 0xFF_FFFF,
        BusRegion::Unmapped => !(a <= 0x7F_FFFF || 0xA0_0000 <= a <= 0xA0_FFFF || 0xA1_0000 <= a
            <= 0xA1_001F || 0xA1_1100 <= a <= 0xA1_1201 || 0xC0_0000 <= a <= 0xC0_001F || 0xE0_0000
            <= a),
    }
}

pub fn map_region(addr: u32) -> (r: BusRegion)
    ensures
        // Each region holds exactly its own range, so the regions are
        // disjoint and together cover every address.
        (r == BusRegion::CartridgeRom) <==> in_region(BusRegion::CartridgeRom, a24(addr)),
        (r == BusRegion::CartridgeExtended) <==> in_region(BusRegion::CartridgeExtended, a24(addr)),
        (r == BusRegion::Z80Area) <==> in_region(BusRegion::Z80Area, a24(addr)),
        (r == BusRegion::IoRegisters) <==> in_region(BusRegion::IoRegisters, a24(addr)),
        (r == BusRegion::ControlRegisters) <==> in_region(BusRegion::ControlRegisters, a24(addr)),
        (r == BusRegion::Vdp) <==> in_region(BusRegion::Vdp, a24(addr)),
        (r == BusRegion::WorkRam) <==> in_region(BusRegion::WorkRam, a24(addr)),
        (r == BusRegion::Unmapped) <==> in_region(BusRegion::Unmapped, a24(addr)),
{
    let a = addr & ADDRESS_MASK;
    assert(a == a24(addr));
    assert(addr & 0xFF_FFFFu32 <= 0xFF_FFFFu32) by (bit_vector);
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

pub fn work_ram_offset(addr: u32) -> (r: usize)
    ensures
        r as int == (addr & 0xFFFFu32) as int,
        r < 0x1_0000,
        // The odd byte of a word access is in bounds too.
        (addr & 0xFFFFu32) | 1u32 <= 0xFFFFu32,
{
    assert((addr & 0xFFFFu32) <= 0xFFFFu32 && ((addr & 0xFFFFu32) | 1u32) <= 0xFFFFu32)
        by (bit_vector);
    (addr & 0xFFFF) as usize
}

/// A24-A31 never change the decoded address.
pub proof fn lemma_upper_bits_ignored(addr: u32, high: u32)
    ensures
        a24((addr & 0xFF_FFFFu32) | (high << 24u32)) == a24(addr),
{
    assert(((addr & 0xFF_FFFFu32) | (high << 24u32)) & 0xFF_FFFFu32 == addr & 0xFF_FFFFu32)
        by (bit_vector);
}

/// Every work-RAM mirror aliases the canonical bank at `0xFF0000`.
pub proof fn lemma_work_ram_mirrors_alias(addr: u32)
    ensures
        (addr | 0xFF_0000u32) & 0xFFFFu32 == addr & 0xFFFFu32,
        in_region(BusRegion::WorkRam, a24(addr | 0xFF_0000u32)),
{
    assert((addr | 0xFF_0000u32) & 0xFFFFu32 == addr & 0xFFFFu32) by (bit_vector);
    assert(0xE0_0000u32 <= (addr | 0xFF_0000u32) & 0xFF_FFFFu32) by (bit_vector);
    assert((addr | 0xFF_0000u32) & 0xFF_FFFFu32 <= 0xFF_FFFFu32) by (bit_vector);
}

fn main() {
}

} // verus!
