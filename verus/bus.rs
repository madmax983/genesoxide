//! Verus specification and proof of the 68000 bus memory map.
//!
//! This file mirrors `crates/genesoxide-core/src/bus.rs` (same type, same
//! code) so its executable functions are checked against the specs below.
//! It proves, for every 32-bit address:
//!
//! * `map_region` decodes exactly the documented 24-bit ranges, so the
//!   regions are disjoint and cover the whole address space (an address is
//!   in exactly one region; `Unmapped` is everything else);
//! * the VDP ports repeat in every bank where A21-A23 are `110` and A16-A18
//!   are 0, whatever A8-A15 hold, and never overlap another region;
//! * address lines A24-A31 never change the decoded region;
//! * work RAM decodes only A0-A15: every mirror in `0xE00000..=0xFFFFFF`
//!   reaches the same byte as the canonical bank at `0xFF0000`, and the
//!   offset (and its odd partner, `offset | 1`) is always inside the 64KB;
//! * the Z80 address space (seen by the 68000 at `0xA00000`) decodes to
//!   disjoint targets covering all 64KB: RAM (8KB, mirrored once, offset in
//!   bounds), YM2612 ports, the bank register, the PSG, the Z80-only banked
//!   window, and nothing else;
//! * a bank-register write keeps only A15-A23, puts the written bit in A23
//!   and shifts the old A16-A23 down, whatever the previous value held.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/bus.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const ADDRESS_MASK: u32 = 0x00FF_FFFF;

pub const VDP_DECODE_MASK: u32 = 0x00E7_00E0;

pub enum BusRegion {
    CartridgeRom,
    CartridgeExtended,
    Z80Area,
    IoRegisters,
    ControlRegisters,
    CartridgeTime,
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
        BusRegion::CartridgeExtended => 0x40_0000 <= a <= 0x9F_FFFF,
        BusRegion::Z80Area => 0xA0_0000 <= a <= 0xA0_FFFF,
        BusRegion::IoRegisters => 0xA1_0000 <= a <= 0xA1_001F,
        BusRegion::ControlRegisters => 0xA1_1100 <= a <= 0xA1_12FF,
        BusRegion::CartridgeTime => 0xA1_3000 <= a <= 0xA1_30FF,
        BusRegion::Vdp => a & 0xE7_00E0u32 == 0xC0_0000u32,
        BusRegion::WorkRam => 0xE0_0000 <= a <= 0xFF_FFFF,
        BusRegion::Unmapped => !(a <= 0x9F_FFFF || 0xA0_0000 <= a <= 0xA0_FFFF || 0xA1_0000 <= a
            <= 0xA1_001F || 0xA1_1100 <= a <= 0xA1_12FF || 0xA1_3000 <= a <= 0xA1_30FF || a
            & 0xE7_00E0u32 == 0xC0_0000u32 || 0xE0_0000 <= a),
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
        (r == BusRegion::CartridgeTime) <==> in_region(BusRegion::CartridgeTime, a24(addr)),
        (r == BusRegion::Vdp) <==> in_region(BusRegion::Vdp, a24(addr)),
        (r == BusRegion::WorkRam) <==> in_region(BusRegion::WorkRam, a24(addr)),
        (r == BusRegion::Unmapped) <==> in_region(BusRegion::Unmapped, a24(addr)),
{
    let a = addr & ADDRESS_MASK;
    assert(a == a24(addr));
    assert(addr & 0xFF_FFFFu32 <= 0xFF_FFFFu32) by (bit_vector);
    // The VDP mirrors stay between the I/O area and work RAM.
    assert(a & 0xE7_00E0u32 == 0xC0_0000u32 ==> 0xC0_0000u32 <= a && a <= 0xDF_FFFFu32)
        by (bit_vector)
        requires
            a <= 0xFF_FFFFu32,
    ;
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

// ── Z80 address space as seen through the 68000's 0xA00000 window ────────────
/// What a byte access to Z80-side address `z80_addr` reaches.
pub enum Z80WindowTarget {
    Ram(u16),
    YmAddress(u8),
    YmData(u8),
    BankRegister,
    Psg,
    BankedWindow,
    Unused,
}

pub fn z80_window_target(z80_addr: u16) -> (r: Z80WindowTarget)
    ensures
        // Each target holds exactly its own range: the targets are disjoint
        // and cover the 64KB Z80 space.
        (r matches Z80WindowTarget::Ram(_)) <==> z80_addr <= 0x3FFF,
        (r matches Z80WindowTarget::YmAddress(_)) <==> (z80_addr == 0x4000 || z80_addr == 0x4002),
        (r matches Z80WindowTarget::YmData(_)) <==> (z80_addr == 0x4001 || z80_addr == 0x4003),
        (r matches Z80WindowTarget::BankRegister) <==> (0x6000 <= z80_addr <= 0x60FF),
        (r matches Z80WindowTarget::Psg) <==> (0x7F00 <= z80_addr <= 0x7FFF),
        (r matches Z80WindowTarget::BankedWindow) <==> 0x8000 <= z80_addr,
        (r matches Z80WindowTarget::Unused) <==> ((0x4004 <= z80_addr <= 0x5FFF) || (0x6100
            <= z80_addr <= 0x7EFF)),
        // Z80 RAM is 8KB, mirrored once at 0x2000: the offset is in bounds and
        // both copies reach the same byte.
        r matches Z80WindowTarget::Ram(o) ==> o < 0x2000 && o == z80_addr & 0x1FFFu16,
        // YM2612 port 0 is 0x4000/0x4001, port 1 is 0x4002/0x4003.
        r matches Z80WindowTarget::YmAddress(p) ==> p == (if z80_addr == 0x4000 {
            0u8
        } else {
            1u8
        }),
        r matches Z80WindowTarget::YmData(p) ==> p == (if z80_addr == 0x4001 {
            0u8
        } else {
            1u8
        }),
{
    if z80_addr <= 0x3FFF {
        assert(z80_addr & 0x1FFFu16 < 0x2000u16) by (bit_vector);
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

/// The RAM mirror at `0x2000-0x3FFF` aliases `0x0000-0x1FFF`.
pub proof fn lemma_z80_ram_mirror_alias(a: u16)
    requires
        a <= 0x1FFF,
    ensures
        (a | 0x2000u16) & 0x1FFFu16 == a & 0x1FFFu16,
        a | 0x2000u16 <= 0x3FFF,
{
    assert((a | 0x2000u16) & 0x1FFFu16 == a & 0x1FFFu16) by (bit_vector);
    assert(a <= 0x1FFFu16 ==> a | 0x2000u16 <= 0x3FFFu16) by (bit_vector);
}

/// One write to the Z80 sound-ROM bank register (Z80 `0x6000`, 68000
/// `0xA06000`): a 9-bit serial shift register holding ROM address bits 15-23.
pub fn shift_z80_bank_bit(bank: u32, val: u8) -> (r: u32)
    ensures
        // Only address bits 15-23 are ever set.
        r & 0xFF_8000u32 == r,
        // The written bit becomes A23 ...
        (r >> 23u32) & 1u32 == (val as u32) & 1u32,
        // ... and A15-A22 take the previous A16-A23 (the old A15 drops out).
        (r >> 15u32) & 0xFFu32 == (bank >> 16u32) & 0xFFu32,
{
    let v: u32 = val as u32;
    let b: u32 = bank & 0xFF_8000u32;
    assert(b == bank & 0xFF_8000u32);
    assert(b == b & 0xFF_8000u32) by (bit_vector)
        requires
            b == bank & 0xFF_8000u32,
    ;
    assert(((b >> 1u32) | ((v & 1u32) << 23u32)) & 0xFF_8000u32 & 0xFF_8000u32 == ((b >> 1u32)
        | ((v & 1u32) << 23u32)) & 0xFF_8000u32) by (bit_vector);
    assert(((((b >> 1u32) | ((v & 1u32) << 23u32)) & 0xFF_8000u32) >> 23u32) & 1u32 == v & 1u32)
        by (bit_vector)
        requires
            b == b & 0xFF_8000u32,
    ;
    assert(((((b >> 1u32) | ((v & 1u32) << 23u32)) & 0xFF_8000u32) >> 15u32) & 0xFFu32 == (bank
        >> 16u32) & 0xFFu32) by (bit_vector)
        requires
            b == bank & 0xFF_8000u32,
    ;
    ((b >> 1) | ((v & 1) << 23)) & 0xFF_8000
}

fn main() {
}

} // verus!
