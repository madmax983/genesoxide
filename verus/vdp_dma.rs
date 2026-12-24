//! Verus specification and proof of the VDP DMA engine arithmetic.
//!
//! This file mirrors `crates/genesoxide-core/src/vdp_dma.rs` (same functions,
//! same code) so its executable functions are checked against the specs
//! below. It proves:
//!
//! * the length decode: registers 0x13/0x14 give 1..=0x10000 units, the
//!   register value itself unless it is 0, which means 0x10000;
//! * the 68000 source: the first address is even, inside the 128 KB window
//!   register 0x17 bits 6-0 select, and holds the 16-bit word address of
//!   registers 0x15/0x16; each step stays even and inside that window and
//!   moves to the next word address modulo 0x10000;
//! * the end state (the spine): after the whole transfer the stepped source
//!   is exactly the word address the hardware leaves in registers 0x15/0x16,
//!   the start plus the length register value modulo 0x10000;
//! * fill/copy byte addressing: `addr ^ 1` is in VRAM, in the same word as
//!   `addr`, and undoes itself;
//! * splitting a transfer over lines: a part never moves more than is left or
//!   than the access slots in its time allow, ends within the line, and a
//!   whole line always moves at least 8 units, so every transfer ends.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/vdp_dma.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

// ── Specs, in the hardware's own terms ───────────────────────────────────────
/// Length register value (0x13 low, 0x14 high).
pub open spec fn raw_len(reg13: u8, reg14: u8) -> u32 {
    (reg13 as u32) | ((reg14 as u32) << 8u32)
}

/// Source word address in registers 0x15 (low) and 0x16 (high).
pub open spec fn word16(reg15: u8, reg16: u8) -> u32 {
    (reg15 as u32) | ((reg16 as u32) << 8u32)
}

/// Base of the 128 KB window register 0x17 bits 6-0 select.
pub open spec fn window(reg17: u8) -> u32 {
    ((reg17 & 0x7Fu8) as u32) << 17u32
}

/// Word address (inside its window) of a 68000 source byte address.
pub open spec fn word_of(addr: u32) -> u32 {
    (addr & 0x1FFFFu32) >> 1u32
}

/// An even address inside the window of `reg17`.
pub open spec fn in_window(addr: u32, reg17: u8) -> bool {
    addr >> 17u32 == (reg17 & 0x7Fu8) as u32 && addr & 1u32 == 0
}

/// One source step, as `next_source_68k` computes it.
pub open spec fn next_spec(source: u32, reg17: u8) -> u32 {
    window(reg17) | ((((source & 0x1FFFFu32) + 2) as u32) & 0x1FFFFu32)
}

/// The source after `n` steps.
pub open spec fn steps(source: u32, reg17: u8, n: nat) -> u32
    decreases n,
{
    if n == 0 {
        source
    } else {
        next_spec(steps(source, reg17, (n - 1) as nat), reg17)
    }
}

// ── Bit-level lemmas ─────────────────────────────────────────────────────────
/// A 16-bit register pair is at most 0xFFFF, and masking is a modulus.
pub proof fn lemma_pair(lo: u8, hi: u8)
    ensures
        (lo as u32) | ((hi as u32) << 8u32) <= 0xFFFFu32,
{
    assert(((lo as u32) | ((hi as u32) << 8u32)) <= 0xFFFFu32) by (bit_vector);
}

pub proof fn lemma_mask16_is_mod(x: u32)
    ensures
        x & 0xFFFFu32 == x % 0x10000u32,
{
    assert(x & 0xFFFFu32 == x % 0x10000u32) by (bit_vector);
}

/// Window base and offset occupy disjoint bits.
pub proof fn lemma_window_parts(reg17: u8, off: u32)
    requires
        off <= 0x1FFFFu32,
    ensures
        (window(reg17) | off) >> 17u32 == (reg17 & 0x7Fu8) as u32,
        (window(reg17) | off) & 0x1FFFFu32 == off,
        (window(reg17) | off) & 1u32 == off & 1u32,
{
    let w = reg17 & 0x7Fu8;
    assert(w <= 0x7Fu8) by (bit_vector)
        requires
            w == reg17 & 0x7Fu8,
    ;
    assert(((((w as u32) << 17u32) | off) >> 17u32) == w as u32) by (bit_vector)
        requires
            off <= 0x1FFFFu32,
            w <= 0x7Fu8,
    ;
    assert(((((w as u32) << 17u32) | off) & 0x1FFFFu32) == off) by (bit_vector)
        requires
            off <= 0x1FFFFu32,
    ;
    assert(((((w as u32) << 17u32) | off) & 1u32) == off & 1u32) by (bit_vector);
}

/// One step on an even in-window address: still even and in the window, and
/// the word address advances by one modulo 0x10000.
pub proof fn lemma_step(source: u32, reg17: u8)
    requires
        in_window(source, reg17),
    ensures
        in_window(next_spec(source, reg17), reg17),
        word_of(next_spec(source, reg17)) == (word_of(source) + 1) % 0x10000,
{
    let o = source & 0x1FFFFu32;
    assert(o <= 0x1FFFFu32) by (bit_vector)
        requires
            o == source & 0x1FFFFu32,
    ;
    assert(o & 1u32 == 0) by (bit_vector)
        requires
            o == source & 0x1FFFFu32,
            source & 1u32 == 0,
    ;
    assert(o <= 0x1FFFEu32) by (bit_vector)
        requires
            o <= 0x1FFFFu32,
            o & 1u32 == 0,
    ;
    assert(word_of(source) == o >> 1u32) by (bit_vector)
        requires
            o == source & 0x1FFFFu32,
    ;
    assert(o >> 1u32 == o / 2u32) by (bit_vector);
    let n = (o + 2) as u32;
    assert(n == o + 2);
    let off = n & 0x1FFFFu32;
    assert(off <= 0x1FFFFu32) by (bit_vector)
        requires
            off == n & 0x1FFFFu32,
    ;
    lemma_window_parts(reg17, off);
    assert(next_spec(source, reg17) == window(reg17) | off);
    if o == 0x1FFFEu32 {
        assert(n == 0x20000u32);
        assert(0x20000u32 & 0x1FFFFu32 == 0u32) by (bit_vector);
        assert(off == 0u32);
        assert(off & 1u32 == 0u32) by (bit_vector)
            requires
                off == 0u32,
        ;
        assert(0u32 >> 1u32 == 0u32) by (bit_vector);
        assert(word_of(source) == 0xFFFF);
    } else {
        assert(n <= 0x1FFFFu32);
        assert(n & 0x1FFFFu32 == n) by (bit_vector)
            requires
                n <= 0x1FFFFu32,
        ;
        assert(n & 1u32 == 0) by (bit_vector)
            requires
                n == (o + 2) as u32,
                o & 1u32 == 0,
                o <= 0x1FFFEu32,
        ;
        assert(n >> 1u32 == n / 2u32) by (bit_vector);
        assert(word_of(next_spec(source, reg17)) == (off & 0x1FFFFu32) >> 1u32);
        assert(off & 0x1FFFFu32 == off) by (bit_vector)
            requires
                off <= 0x1FFFFu32,
        ;
        assert(off & 1u32 == 0u32) by (bit_vector)
            requires
                off == n & 0x1FFFFu32,
                n & 1u32 == 0u32,
        ;
        assert(n / 2 == o / 2 + 1);
        assert(o / 2 + 1 < 0x10000);
    }
}

pub proof fn lemma_word_bound(addr: u32)
    ensures
        word_of(addr) <= 0xFFFFu32,
{
    assert((addr & 0x1FFFFu32) >> 1u32 <= 0xFFFFu32) by (bit_vector);
}

/// `n` steps stay in the window and advance the word address by `n`.
pub proof fn lemma_steps(source: u32, reg17: u8, n: nat)
    requires
        in_window(source, reg17),
    ensures
        in_window(steps(source, reg17, n), reg17),
        word_of(steps(source, reg17, n)) == (word_of(source) + n) % 0x10000,
    decreases n,
{
    lemma_word_bound(source);
    if n == 0 {
        vstd::arithmetic::div_mod::lemma_small_mod(word_of(source) as nat, 0x10000);
    } else {
        let prev = steps(source, reg17, (n - 1) as nat);
        lemma_steps(source, reg17, (n - 1) as nat);
        lemma_step(prev, reg17);
        assert(steps(source, reg17, n) == next_spec(prev, reg17));
        let a = word_of(source) + (n - 1);
        assert(word_of(prev) == a % 0x10000);
        assert(word_of(steps(source, reg17, n)) == (a % 0x10000 + 1) % 0x10000);
        assert(a + 1 == word_of(source) + n);
        assert(((word_of(source) + (n - 1)) % 0x10000 + 1) % 0x10000 == (word_of(source) + n)
            % 0x10000) by {
            vstd::arithmetic::div_mod::lemma_add_mod_noop(
                word_of(source) + (n - 1),
                1,
                0x10000,
            );
            vstd::arithmetic::div_mod::lemma_mod_twice(word_of(source) + (n - 1), 0x10000);
            vstd::arithmetic::div_mod::lemma_small_mod(1, 0x10000);
        };
    }
}

// ── Executable code (mirrors the runtime module) ────────────────────────────
pub fn length(reg13: u8, reg14: u8) -> (r: u32)
    ensures
        1 <= r <= 0x1_0000,
        raw_len(reg13, reg14) != 0 ==> r == raw_len(reg13, reg14),
        raw_len(reg13, reg14) == 0 ==> r == 0x1_0000,
        r % 0x10000 == raw_len(reg13, reg14),
{
    proof {
        lemma_pair(reg13, reg14);
    }
    let raw = (reg13 as u32) | ((reg14 as u32) << 8);
    assert(raw == raw_len(reg13, reg14));
    if raw == 0 {
        0x1_0000
    } else {
        raw
    }
}

pub fn source_68k(reg15: u8, reg16: u8, reg17: u8) -> (r: u32)
    ensures
        in_window(r, reg17),
        word_of(r) == word16(reg15, reg16),
{
    let r = (((reg17 & 0x7F) as u32) << 17) | ((reg16 as u32) << 9) | ((reg15 as u32) << 1);
    proof {
        let w = reg17 & 0x7Fu8;
        assert(w <= 0x7Fu8) by (bit_vector)
            requires
                w == reg17 & 0x7Fu8,
        ;
        assert(r >> 17u32 == w as u32) by (bit_vector)
            requires
                r == (((w as u32) << 17u32) | ((reg16 as u32) << 9u32) | ((reg15 as u32) << 1u32)),
                w <= 0x7Fu8,
        ;
        assert(r & 1u32 == 0u32) by (bit_vector)
            requires
                r == (((w as u32) << 17u32) | ((reg16 as u32) << 9u32) | ((reg15 as u32) << 1u32)),
        ;
        assert((r & 0x1FFFFu32) >> 1u32 == (reg15 as u32) | ((reg16 as u32) << 8u32))
            by (bit_vector)
            requires
                r == (((w as u32) << 17u32) | ((reg16 as u32) << 9u32) | ((reg15 as u32) << 1u32)),
        ;
    }
    r
}

pub fn next_source_68k(source: u32, reg17: u8) -> (r: u32)
    ensures
        r == next_spec(source, reg17),
        in_window(source, reg17) ==> in_window(r, reg17),
        in_window(source, reg17) ==> word_of(r) == (word_of(source) + 1) % 0x10000,
{
    proof {
        assert(source & 0x1FFFFu32 <= 0x1FFFFu32) by (bit_vector);
        if in_window(source, reg17) {
            lemma_step(source, reg17);
        }
    }
    (((reg17 & 0x7F) as u32) << 17) | (((source & 0x1_FFFF) + 2) & 0x1_FFFF)
}

pub fn source_regs_after(reg15: u8, reg16: u8, reg13: u8, reg14: u8) -> (r: (u8, u8))
    ensures
        word16(r.0, r.1) == (word16(reg15, reg16) + raw_len(reg13, reg14)) % 0x10000,
{
    proof {
        lemma_pair(reg15, reg16);
        lemma_pair(reg13, reg14);
    }
    let start = (reg15 as u32) | ((reg16 as u32) << 8);
    let raw = (reg13 as u32) | ((reg14 as u32) << 8);
    let end = (start + raw) & 0xFFFF;
    proof {
        lemma_mask16_is_mod((start + raw) as u32);
        assert(end <= 0xFFFFu32) by (bit_vector)
            requires
                end == ((start + raw) as u32) & 0xFFFFu32,
        ;
        assert(((end & 0xFFu32) as u8 as u32) | ((((end >> 8u32) as u8) as u32) << 8u32) == end)
            by (bit_vector)
            requires
                end <= 0xFFFFu32,
        ;
    }
    ((end & 0xFF) as u8, (end >> 8) as u8)
}

pub fn vram_byte(addr: u16) -> (r: usize)
    ensures
        r < 0x10000,
        r == (addr ^ 1u16) as usize,
        (r as u16) >> 1u16 == addr >> 1u16,
        (r as u16) ^ 1u16 == addr,
{
    proof {
        assert((addr ^ 1u16) >> 1u16 == addr >> 1u16) by (bit_vector);
        assert(((addr ^ 1u16) ^ 1u16) == addr) by (bit_vector);
    }
    (addr ^ 1) as usize
}

// ── The spine: the end registers are where the transfer stopped ─────────────
/// Stepping the source through a whole transfer of `length(reg13, reg14)`
/// words ends on the word address `source_regs_after` writes back, still in
/// the window of `reg17`.
pub proof fn theorem_end_registers_match_transfer(
    reg13: u8,
    reg14: u8,
    reg15: u8,
    reg16: u8,
    reg17: u8,
    start: u32,
    len: u32,
)
    requires
        in_window(start, reg17),
        word_of(start) == word16(reg15, reg16),
        1 <= len <= 0x1_0000,
        len % 0x10000 == raw_len(reg13, reg14),
    ensures
        in_window(steps(start, reg17, len as nat), reg17),
        word_of(steps(start, reg17, len as nat)) == (word16(reg15, reg16) + raw_len(reg13, reg14))
            % 0x10000,
{
    lemma_steps(start, reg17, len as nat);
    vstd::arithmetic::div_mod::lemma_add_mod_noop(word16(reg15, reg16) as int, len as int, 0x10000);
    vstd::arithmetic::div_mod::lemma_add_mod_noop(
        word16(reg15, reg16) as int,
        raw_len(reg13, reg14) as int,
        0x10000,
    );
    lemma_pair(reg13, reg14);
    vstd::arithmetic::div_mod::lemma_small_mod(raw_len(reg13, reg14) as nat, 0x10000);
}

/// The exec functions compose into the spine: a DMA programmed with
/// registers 0x13-0x17 ends on the word the source registers report.
pub fn check_dma_end(reg13: u8, reg14: u8, reg15: u8, reg16: u8, reg17: u8)
{
    let len = length(reg13, reg14);
    let start = source_68k(reg15, reg16, reg17);
    let (e15, e16) = source_regs_after(reg15, reg16, reg13, reg14);
    proof {
        theorem_end_registers_match_transfer(reg13, reg14, reg15, reg16, reg17, start, len);
        assert(word_of(steps(start, reg17, len as nat)) == word16(e15, e16));
    }
}

// ── Access slots and line parts ──────────────────────────────────────────────
pub const LINE_TICKS: i32 = 3420;

pub enum SlotUse {
    MemoryToVram,
    MemoryToColorOrScroll,
    Fill,
    Copy,
}

pub fn slots_per_line(h40: bool, blank: bool, access: SlotUse) -> (r: i32)
    ensures
        8 <= r <= 204,
        // A line without a picture always moves more.
        blank <==> r > 18,
{
    let slots = match (h40, blank) {
        (false, false) => 16,
        (true, false) => 18,
        (false, true) => 166,
        (true, true) => 204,
    };
    match access {
        SlotUse::MemoryToVram | SlotUse::Copy => slots / 2,
        // One more slot is lost next to each refresh slot.
        SlotUse::MemoryToColorOrScroll if blank => {
            if h40 {
                198
            } else {
                161
            }
        },
        SlotUse::MemoryToColorOrScroll | SlotUse::Fill => slots,
    }
}

pub fn line_part(remaining: u32, ticks: i32, slots: i32) -> (r: (u32, i32))
    requires
        ticks <= LINE_TICKS,
        8 <= slots <= 204,
    ensures
        r.0 <= remaining,
        0 <= r.1,
        r.1 <= if ticks > 0 {
            ticks as int
        } else {
            0
        },
        // No faster than the slots.
        ticks > 0 ==> r.0 * LINE_TICKS <= ticks * slots,
        // A part that leaves something for the next line used all its time.
        ticks > 0 && r.0 < remaining ==> r.1 == ticks,
        // A whole line always makes progress.
        ticks == LINE_TICKS ==> r.0 == remaining || r.0 == slots,
{
    if ticks <= 0 {
        return (0, 0);
    }
    assert(0 < ticks * slots <= 3420 * 204) by (nonlinear_arith)
        requires
            0 < ticks <= 3420,
            8 <= slots <= 204,
    ;
    assert(ticks == 3420 ==> ticks * slots / 3420 == slots) by (nonlinear_arith);
    let fits = (ticks * slots / LINE_TICKS) as u32;
    assert(fits * 3420 <= ticks * slots);
    if remaining < fits {
        assert(remaining * 3420 / slots as int <= ticks) by (nonlinear_arith)
            requires
                0 <= remaining,
                remaining * 3420 <= ticks * slots,
                slots >= 8,
        ;
        assert(0 <= remaining * 3420 / slots as int) by (nonlinear_arith)
            requires
                0 <= remaining,
                slots >= 8,
        ;
        (remaining, remaining as i32 * LINE_TICKS / slots)
    } else {
        (fits, ticks)
    }
}

/// Lines a transfer still needs when it gets whole lines from now on: the
/// loop the core runs, one part per line, ends.
pub fn check_transfer_ends(length: u32, slots: i32) -> (lines: u32)
    requires
        length <= 0x1_0000,
        8 <= slots <= 204,
    ensures
        lines <= length,
{
    let mut remaining = length;
    let mut lines: u32 = 0;
    while remaining > 0
        invariant
            8 <= slots <= 204,
            lines + remaining <= length,
            length <= 0x1_0000,
        decreases remaining,
    {
        let (units, _) = line_part(remaining, LINE_TICKS, slots);
        remaining -= units;
        lines += 1;
    }
    lines
}

fn main() {
}

} // verus!
