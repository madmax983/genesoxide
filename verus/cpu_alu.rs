//! Verus specification and proof of the 68000 ADD/SUB family and its
//! condition codes.
//!
//! This file mirrors `crates/genesoxide-core/src/cpu/alu.rs` (same types, same
//! code; the rewrites are `extend as u64` on a bool, spelled `if extend { 1 } else { 0 }`
//! here, and `condition`'s `match` on the low nibble, spelled as an if-chain).
//! It proves, for every source, destination, operation size and extend
//! bit:
//!
//! * ADD/ADDX: the value is `(dst + src + x) mod 2^n`, C (and so X) is the
//!   unsigned carry out, V is set exactly when the two's-complement sum does
//!   not fit in n bits, N is the sign of the value and Z its zero test;
//! * SUB/SUBX/NEG/NEGX/CMP: the same for `dst - src - x`, with C the borrow;
//! * after a compare, each condition (HI, LS, CC, CS, NE, EQ, GE, LT, GT, LE)
//!   holds exactly when the unsigned or signed comparison it names holds, and
//!   the 16 conditions form 8 complementary pairs.
//!
//! The runtime module's unit tests and proptests check the same properties
//! against an independent `i64` model; the instruction-level proptests in
//! `cpu/prop_tests.rs` check that the executor wires these results into the
//! registers and SR correctly. Keep the two in step: change these specs first,
//! then the runtime code.
//!
//! Run with: `verus verus/cpu_alu.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

/// Instruction operand size.
#[derive(Clone, Copy)]
pub enum InstructionSize {
    Byte,
    Word,
    Long,
}

/// Value and condition flags of an add or subtract.
pub struct AluResult {
    pub value: u32,
    pub n: bool,
    pub z: bool,
    pub v: bool,
    pub c: bool,
}

// ── Specification ────────────────────────────────────────────────────────

/// 2^n for an n-bit operation.
pub open spec fn width(size: InstructionSize) -> int {
    match size {
        InstructionSize::Byte => 0x100,
        InstructionSize::Word => 0x1_0000,
        InstructionSize::Long => 0x1_0000_0000,
    }
}

/// The operand as the hardware sees it: its low n bits, unsigned.
pub open spec fn trunc(x: u32, size: InstructionSize) -> int {
    ((x as u64) & ((width(size) - 1) as u64)) as int
}

/// Two's-complement reading of an n-bit unsigned value.
pub open spec fn signed(u: int, size: InstructionSize) -> int {
    if u >= width(size) / 2 {
        u - width(size)
    } else {
        u
    }
}

pub open spec fn bit(x: bool) -> int {
    if x {
        1
    } else {
        0
    }
}

/// True when a two's-complement result does not fit in n bits.
pub open spec fn out_of_range(t: int, size: InstructionSize) -> bool {
    !(-(width(size) / 2) <= t && t < width(size) / 2)
}

/// Value and flags of `dst + src + x`.
pub open spec fn add_post(src: u32, dst: u32, x: bool, size: InstructionSize, r: AluResult) -> bool {
    let w = width(size);
    let t = trunc(dst, size) + trunc(src, size) + bit(x);
    &&& r.value as int == (if t >= w {
        t - w
    } else {
        t
    })
    &&& r.c == (t >= w)
    &&& r.z == (r.value == 0)
    &&& r.n == (r.value as int >= w / 2)
    &&& r.v == out_of_range(
        signed(trunc(dst, size), size) + signed(trunc(src, size), size) + bit(x),
        size,
    )
}

/// Value and flags of `dst - src - x`.
pub open spec fn sub_post(src: u32, dst: u32, x: bool, size: InstructionSize, r: AluResult) -> bool {
    let w = width(size);
    let t = trunc(dst, size) - trunc(src, size) - bit(x);
    &&& r.value as int == (if t < 0 {
        t + w
    } else {
        t
    })
    &&& r.c == (t < 0)
    &&& r.z == (r.value == 0)
    &&& r.n == (r.value as int >= w / 2)
    &&& r.v == out_of_range(
        signed(trunc(dst, size), size) - signed(trunc(src, size), size) - bit(x),
        size,
    )
}

/// The 68000 condition table (M68000 PRM table 3-19).
pub open spec fn cond_spec(n: bool, z: bool, v: bool, c: bool, cond: u8) -> bool {
    let k = cond & 0xF;
    if k == 0x0 {
        true
    } else if k == 0x1 {
        false
    } else if k == 0x2 {
        !c && !z
    } else if k == 0x3 {
        c || z
    } else if k == 0x4 {
        !c
    } else if k == 0x5 {
        c
    } else if k == 0x6 {
        !z
    } else if k == 0x7 {
        z
    } else if k == 0x8 {
        !v
    } else if k == 0x9 {
        v
    } else if k == 0xA {
        !n
    } else if k == 0xB {
        n
    } else if k == 0xC {
        n == v
    } else if k == 0xD {
        n != v
    } else if k == 0xE {
        !z && n == v
    } else {
        z || n != v
    }
}

// ── Implementation (mirrors cpu/alu.rs) ──────────────────────────────────

pub fn mask(size: InstructionSize) -> (m: u64)
    ensures
        m as int == width(size) - 1,
{
    match size {
        InstructionSize::Byte => 0xFF,
        InstructionSize::Word => 0xFFFF,
        InstructionSize::Long => 0xFFFF_FFFF,
    }
}

pub fn sign_bit(size: InstructionSize) -> (h: u64)
    ensures
        h as int == width(size) / 2,
{
    match size {
        InstructionSize::Byte => 0x80,
        InstructionSize::Word => 0x8000,
        InstructionSize::Long => 0x8000_0000,
    }
}

/// `x & m <= m`, and the truncated operand is what `trunc` names.
proof fn lemma_and_mask(x: u32, m: u64)
    ensures
        (x as u64) & m <= m,
{
    assert((x as u64) & m <= m) by (bit_vector);
}

pub fn add(src: u32, dst: u32, extend: bool, size: InstructionSize) -> (r: AluResult)
    ensures
        add_post(src, dst, extend, size, r),
{
    let max = mask(size);
    let half = sign_bit(size);
    let s = src as u64 & max;
    let d = dst as u64 & max;
    proof {
        assert(max == (width(size) - 1) as u64);
        lemma_and_mask(src, max);
        lemma_and_mask(dst, max);
        assert(s as int == trunc(src, size));
        assert(d as int == trunc(dst, size));
    }
    let xv: u64 = if extend {
        1
    } else {
        0
    };
    let sum = d + s + xv;
    let carry = sum > max;
    let res = if carry {
        sum - (max + 1)
    } else {
        sum
    };
    let s_neg = s >= half;
    let d_neg = d >= half;
    let r_neg = res >= half;
    AluResult {
        value: res as u32,
        n: r_neg,
        z: res == 0,
        v: s_neg == d_neg && r_neg != d_neg,
        c: carry,
    }
}

pub fn sub(src: u32, dst: u32, extend: bool, size: InstructionSize) -> (r: AluResult)
    ensures
        sub_post(src, dst, extend, size, r),
{
    let max = mask(size);
    let half = sign_bit(size);
    let s = src as u64 & max;
    let d = dst as u64 & max;
    proof {
        assert(max == (width(size) - 1) as u64);
        lemma_and_mask(src, max);
        lemma_and_mask(dst, max);
        assert(s as int == trunc(src, size));
        assert(d as int == trunc(dst, size));
    }
    let xv: u64 = if extend {
        1
    } else {
        0
    };
    let sx = s + xv;
    let borrow = sx > d;
    let res = if borrow {
        d + (max + 1) - sx
    } else {
        d - sx
    };
    let s_neg = s >= half;
    let d_neg = d >= half;
    let r_neg = res >= half;
    AluResult {
        value: res as u32,
        n: r_neg,
        z: res == 0,
        v: s_neg != d_neg && r_neg != d_neg,
        c: borrow,
    }
}

pub fn condition(n: bool, z: bool, v: bool, c: bool, cond: u8) -> (r: bool)
    ensures
        r == cond_spec(n, z, v, c, cond),
{
    let k = cond & 0xF;
    if k == 0x0 {
        true
    } else if k == 0x1 {
        false
    } else if k == 0x2 {
        !c && !z
    } else if k == 0x3 {
        c || z
    } else if k == 0x4 {
        !c
    } else if k == 0x5 {
        c
    } else if k == 0x6 {
        !z
    } else if k == 0x7 {
        z
    } else if k == 0x8 {
        !v
    } else if k == 0x9 {
        v
    } else if k == 0xA {
        !n
    } else if k == 0xB {
        n
    } else if k == 0xC {
        n == v
    } else if k == 0xD {
        n != v
    } else if k == 0xE {
        !z && n == v
    } else {
        z || n != v
    }
}

// ── Properties ───────────────────────────────────────────────────────────

/// After CMP (a subtract with x = 0), each condition means the comparison
/// its mnemonic names, unsigned for HI/LS/CC/CS and signed for GE/LT/GT/LE.
pub proof fn lemma_cmp_conditions(src: u32, dst: u32, size: InstructionSize, r: AluResult)
    requires
        sub_post(src, dst, false, size, r),
        trunc(src, size) < width(size),
        trunc(dst, size) < width(size),
        0 <= trunc(src, size),
        0 <= trunc(dst, size),
    ensures
        cond_spec(r.n, r.z, r.v, r.c, 0x2) == (trunc(dst, size) > trunc(src, size)),
        cond_spec(r.n, r.z, r.v, r.c, 0x3) == (trunc(dst, size) <= trunc(src, size)),
        cond_spec(r.n, r.z, r.v, r.c, 0x4) == (trunc(dst, size) >= trunc(src, size)),
        cond_spec(r.n, r.z, r.v, r.c, 0x5) == (trunc(dst, size) < trunc(src, size)),
        cond_spec(r.n, r.z, r.v, r.c, 0x6) == (trunc(dst, size) != trunc(src, size)),
        cond_spec(r.n, r.z, r.v, r.c, 0x7) == (trunc(dst, size) == trunc(src, size)),
        cond_spec(r.n, r.z, r.v, r.c, 0xC) == (signed(trunc(dst, size), size) >= signed(
            trunc(src, size),
            size,
        )),
        cond_spec(r.n, r.z, r.v, r.c, 0xD) == (signed(trunc(dst, size), size) < signed(
            trunc(src, size),
            size,
        )),
        cond_spec(r.n, r.z, r.v, r.c, 0xE) == (signed(trunc(dst, size), size) > signed(
            trunc(src, size),
            size,
        )),
        cond_spec(r.n, r.z, r.v, r.c, 0xF) == (signed(trunc(dst, size), size) <= signed(
            trunc(src, size),
            size,
        )),
{
    assert(0x2u8 & 0xF == 0x2) by (bit_vector);
    assert(0x3u8 & 0xF == 0x3) by (bit_vector);
    assert(0x4u8 & 0xF == 0x4) by (bit_vector);
    assert(0x5u8 & 0xF == 0x5) by (bit_vector);
    assert(0x6u8 & 0xF == 0x6) by (bit_vector);
    assert(0x7u8 & 0xF == 0x7) by (bit_vector);
    assert(0xCu8 & 0xF == 0xC) by (bit_vector);
    assert(0xDu8 & 0xF == 0xD) by (bit_vector);
    assert(0xEu8 & 0xF == 0xE) by (bit_vector);
    assert(0xFu8 & 0xF == 0xF) by (bit_vector);
}

/// Conditions come in complementary pairs: `cond` and `cond ^ 1` (T/F,
/// HI/LS, CC/CS, NE/EQ, VC/VS, PL/MI, GE/LT, GT/LE) never agree.
pub proof fn lemma_condition_pairs(n: bool, z: bool, v: bool, c: bool, cond: u8)
    ensures
        cond_spec(n, z, v, c, cond & 0xE) != cond_spec(n, z, v, c, (cond & 0xE) | 1),
{
    let k = cond & 0xE;
    assert((k & 0xF) == k && ((k | 1) & 0xF) == k + 1 && (k == 0 || k == 2 || k == 4 || k == 6
        || k == 8 || k == 10 || k == 12 || k == 14)) by (bit_vector)
        requires
            k == cond & 0xE,
    ;
}

fn main() {
}

} // verus!
