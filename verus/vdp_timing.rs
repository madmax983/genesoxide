//! Verus specification and proof of the VDP's positions inside a scanline.
//!
//! This file mirrors `crates/genesoxide-core/src/vdp_timing.rs` (same
//! functions, same code) so its executable functions are checked against the
//! specs below. It proves:
//!
//! * the H counter only ever reads values the hardware shows: `0x00..=0xB6`
//!   and `0xE4..=0xFF` in H40, `0x00..=0x93` and `0xE9..=0xFF` in H32. The H40
//!   step table covers the line exactly (3420 ticks, 211 steps), so its
//!   fallback is never reached;
//! * the beam: a change up to offset 860 affects the whole line, later ones
//!   start at pixel 16 or beyond and never past the line's width, and a later
//!   change never starts further left;
//! * the FIFO: an entry leaves strictly after it reaches the head, on an
//!   access slot, and on the *first* one if it needs a single access. So
//!   entries leave in order and a full FIFO always drains.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/vdp_timing.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const LINE_TICKS: i32 = 3420;

pub const LAST_BLANK_TICK: i32 = 860;

// ── H counter ────────────────────────────────────────────────────────────────
pub open spec fn h40_steps() -> Seq<(i32, i32)> {
    seq![
        (16i32, 17i32),
        (8i32, 2i32),
        (16i32, 1i32),
        (17i32, 1i32),
        (20i32, 3i32),
        (18i32, 1i32),
        (20i32, 3i32),
        (19i32, 2i32),
        (20i32, 3i32),
        (18i32, 1i32),
        (20i32, 3i32),
        (17i32, 1i32),
        (16i32, 173i32),
    ]
}

exec const H40_STEPS: [(i32, i32); 13]
    ensures
        H40_STEPS@ == h40_steps(),
{
    let a = [
        (16, 17),
        (8, 2),
        (16, 1),
        (17, 1),
        (20, 3),
        (18, 1),
        (20, 3),
        (19, 2),
        (20, 3),
        (18, 1),
        (20, 3),
        (17, 1),
        (16, 173),
    ];
    assert(a@ =~= h40_steps());
    a
}

/// Ticks covered by the first `n` runs.
pub open spec fn ticks_to(n: nat) -> int
    decreases n,
{
    if n == 0 {
        0
    } else {
        ticks_to((n - 1) as nat) + h40_steps()[n - 1].0 * h40_steps()[n - 1].1
    }
}

/// Steps in the first `n` runs.
pub open spec fn steps_to(n: nat) -> int
    decreases n,
{
    if n == 0 {
        0
    } else {
        steps_to((n - 1) as nat) + h40_steps()[n - 1].1
    }
}

/// The runs fill the line exactly.
pub proof fn lemma_h40_table()
    ensures
        ticks_to(13) == LINE_TICKS,
        steps_to(13) == 211,
{
    assert(ticks_to(13) == 3420) by (compute);
    assert(steps_to(13) == 211) by (compute);
}

pub proof fn lemma_steps_bounded(n: nat)
    requires
        n <= 13,
    ensures
        0 <= steps_to(n) <= 211,
{
    reveal_with_fuel(steps_to, 14);
}

fn h40_step(offset: i32) -> (r: i32)
    requires
        0 <= offset < LINE_TICKS,
    ensures
        0 <= r < 211,
        offset < 16 ==> r == 0,
{
    let mut left = offset;
    let mut step = 0;
    let mut i = 0;
    let steps = H40_STEPS;
    while i < steps.len()
        invariant
            0 <= i <= 13,
            steps@ == h40_steps(),
            0 <= left <= offset < LINE_TICKS,
            left == offset - ticks_to(i as nat),
            step == steps_to(i as nat),
            0 <= step <= 211,
            offset < 16 ==> i == 0,
        decreases 13 - i,
    {
        let (ticks, count) = steps[i];
        assert(ticks > 0 && 0 < count <= 173 && ticks <= 20);
        assert(0 <= ticks * count <= 3460) by (nonlinear_arith)
            requires
                0 < ticks <= 20,
                0 < count <= 173,
        ;
        proof {
            lemma_steps_bounded((i + 1) as nat);
        }
        if left < ticks * count {
            assert(0 <= left / ticks < count) by (nonlinear_arith)
                requires
                    0 <= left < ticks * count,
                    ticks > 0,
            ;
            assert(left < ticks ==> left / ticks == 0) by (nonlinear_arith)
                requires
                    0 <= left,
                    ticks > 0,
            ;
            return step + left / ticks;
        }
        left -= ticks * count;
        step += count;
        i += 1;
    }
    proof {
        lemma_h40_table();
        assert(false);
    }
    step - 1
}

pub fn h_counter(offset: i32, h40: bool) -> (r: u8)
    ensures
        h40 ==> r <= 0xB6 || 0xE4 <= r,
        !h40 ==> r <= 0x93 || 0xE9 <= r,
        offset <= 0 ==> r == if h40 {
            0xA5u8
        } else {
            0x85u8
        },
{
    let offset = if offset < 0 {
        0
    } else if offset >= LINE_TICKS {
        LINE_TICKS - 1
    } else {
        offset
    };
    let (step, first, jump_from, jump_to) = if h40 {
        (h40_step(offset), 0xA5i32, 0xB6i32, 0xE4i32)
    } else {
        (offset / 20, 0x85i32, 0x93i32, 0xE9i32)
    };
    let count = first + step;
    let count = if count > jump_from {
        count - jump_from - 1 + jump_to
    } else {
        count
    };
    assert(0 <= count < 512);
    assert(count & 0xFFi32 == count % 256i32 && 0 <= count & 0xFFi32 <= 255) by (bit_vector)
        requires
            0i32 <= count < 512i32,
    ;
    (count & 0xFF) as u8
}

pub fn in_hblank(offset: i32, h40: bool) -> (r: bool)
    ensures
        r ==> 0 < offset < 872,
        r == if h40 {
            228 <= offset < 872
        } else {
            280 <= offset < 860
        },
{
    if h40 {
        228 <= offset && offset < 872
    } else {
        280 <= offset && offset < 860
    }
}

// ── Beam position ────────────────────────────────────────────────────────────
pub open spec fn beam_spec(offset: int, h40: bool, width: int) -> int {
    let x = (offset - 860) / (if h40 {
        8int
    } else {
        10int
    }) + 16;
    if offset <= 860 {
        0
    } else if x < width {
        x
    } else {
        width
    }
}

pub fn beam_x(offset: i32, h40: bool, width: u16) -> (r: u16)
    requires
        width == 256 || width == 320,
    ensures
        r == beam_spec(offset as int, h40, width as int),
        r <= width,
        offset <= LAST_BLANK_TICK <==> r == 0,
        offset > LAST_BLANK_TICK ==> r >= 16,
{
    if offset <= LAST_BLANK_TICK {
        return 0;
    }
    let ticks_per_dot = if h40 {
        8
    } else {
        10
    };
    let x = (offset - LAST_BLANK_TICK) / ticks_per_dot + 16;
    if x < width as i32 {
        x as u16
    } else {
        width
    }
}

/// A later change never affects pixels further left.
pub proof fn lemma_beam_monotonic(a: int, b: int, h40: bool, width: int)
    requires
        a <= b,
        width >= 16,
    ensures
        beam_spec(a, h40, width) <= beam_spec(b, h40, width),
{
}

// ── FIFO slots ───────────────────────────────────────────────────────────────
#[verifier::opaque]
pub open spec fn slots_h32() -> Seq<i32> {
    seq![
        230i32, 510i32, 810i32, 970i32, 1130i32, 1450i32, 1610i32, 1770i32,
        2090i32, 2250i32, 2410i32, 2730i32, 2890i32, 3050i32, 3350i32, 3370i32,
    ]
}

#[verifier::opaque]
pub open spec fn slots_h40() -> Seq<i32> {
    seq![
        352i32, 820i32, 948i32, 1076i32, 1332i32, 1460i32, 1588i32, 1844i32, 1972i32,
        2100i32, 2356i32, 2484i32, 2612i32, 2868i32, 2996i32, 3124i32, 3364i32, 3380i32,
    ]
}

pub open spec fn slots_of(h40: bool) -> Seq<i32> {
    if h40 {
        slots_h40()
    } else {
        slots_h32()
    }
}

exec const SLOTS_H32: [i32; 16]
    ensures
        SLOTS_H32@ == slots_h32(),
{
    let a = [
        230, 510, 810, 970, 1130, 1450, 1610, 1770, 2090, 2250, 2410, 2730, 2890, 3050, 3350, 3370,
    ];
    proof {
        reveal(slots_h32);
    }
    assert(a@ =~= slots_h32());
    a
}

exec const SLOTS_H40: [i32; 18]
    ensures
        SLOTS_H40@ == slots_h40(),
{
    let a = [
        352, 820, 948, 1076, 1332, 1460, 1588, 1844, 1972, 2100, 2356, 2484, 2612, 2868, 2996, 3124,
        3364, 3380,
    ];
    proof {
        reveal(slots_h40);
    }
    assert(a@ =~= slots_h40());
    a
}

/// Slot `n` on the endless timeline of lines (`n` may be negative).
#[verifier::opaque]
pub open spec fn slot(h40: bool, n: int) -> int {
    let len = slots_of(h40).len() as int;
    n / len * LINE_TICKS + slots_of(h40)[n % len]
}

/// Slot times inside a line are increasing and inside it.
pub proof fn lemma_slots(h40: bool)
    ensures
        slots_of(h40).len() == if h40 {
            18int
        } else {
            16int
        },
        forall|i: int|
            0 <= i < slots_of(h40).len() ==> 0 < #[trigger] slots_of(h40)[i] < LINE_TICKS,
        forall|i: int, j: int|
            0 <= i < j < slots_of(h40).len() ==> #[trigger] slots_of(h40)[i]
                < #[trigger] slots_of(h40)[j],
{
    reveal(slots_h32);
    reveal(slots_h40);
}

/// Slots are strictly increasing over the whole timeline.
pub proof fn lemma_slot_increases(h40: bool, n: int)
    ensures
        slot(h40, n) < slot(h40, n + 1),
{
    reveal(slot);
    lemma_slots(h40);
    let len = slots_of(h40).len() as int;
    if n % len == len - 1 {
        assert((n + 1) / len == n / len + 1 && (n + 1) % len == 0) by (nonlinear_arith)
            requires
                len == 16 || len == 18,
                n % len == len - 1,
        ;
        assert((n / len + 1) * LINE_TICKS == n / len * LINE_TICKS + LINE_TICKS)
            by (nonlinear_arith);
    } else {
        assert((n + 1) / len == n / len && (n + 1) % len == n % len + 1) by (nonlinear_arith)
            requires
                len == 16 || len == 18,
                n % len != len - 1,
        ;
    }
}

/// `r` is the slot that follows `start` directly.
pub open spec fn is_next_slot(r: int, start: int, h40: bool) -> bool {
    exists|n: int| #[trigger] slot(h40, n) == r && slot(h40, n - 1) <= start < r
}

/// `r` is the second slot after `start`.
pub open spec fn is_second_slot(r: int, start: int, h40: bool) -> bool {
    exists|n: int|
        #[trigger] slot(h40, n) == r && slot(h40, n - 2) <= start < slot(h40, n - 1)
}

/// `i32::div_euclid`, which rounds down for a positive divisor.
#[verifier::external_body]
fn div_euclid(a: i32, b: i32) -> (r: i32)
    requires
        b > 0,
    ensures
        r == a as int / b as int,
{
    a.div_euclid(b)
}

/// Slot `q * len + k`, for `k` in the line `q`, just before it or in the next.
proof fn lemma_slot_at(h40: bool, q: int, k: int)
    requires
        -1 <= k < 2 * slots_of(h40).len(),
    ensures
        ({
            let len = slots_of(h40).len() as int;
            slot(h40, q * len + k) == if k < 0 {
                q * LINE_TICKS - LINE_TICKS + slots_of(h40)[len - 1]
            } else if k < len {
                q * LINE_TICKS + slots_of(h40)[k]
            } else {
                q * LINE_TICKS + LINE_TICKS + slots_of(h40)[k - len]
            }
        }),
{
    reveal(slot);
    lemma_slots(h40);
    let len = slots_of(h40).len() as int;
    let n = q * len + k;
    let (line, index) = if k < 0 {
        (q - 1, len - 1)
    } else if k < len {
        (q, k)
    } else {
        (q + 1, k - len)
    };
    assert(n == line * len + index) by (nonlinear_arith)
        requires
            n == q * len + k,
            line == q - 1 && index == k + len || line == q && index == k || line == q + 1 && index
                == k - len,
    ;
    vstd::arithmetic::div_mod::lemma_fundamental_div_mod_converse(n, len, line, index);
    assert(line * LINE_TICKS == q * LINE_TICKS + (line - q) * LINE_TICKS) by (nonlinear_arith);
}

pub fn fifo_slot(start: i32, h40: bool, two_accesses: bool) -> (r: i32)
    requires
        -1_000_000 < start < 1_000_000,
    ensures
        r > start,
        r <= start + 2 * LINE_TICKS,
        !two_accesses ==> is_next_slot(r as int, start as int, h40),
        two_accesses ==> is_second_slot(r as int, start as int, h40),
{
    let slots_h40 = SLOTS_H40;
    let slots_h32 = SLOTS_H32;
    let slots: &[i32] = if h40 {
        &slots_h40
    } else {
        &slots_h32
    };
    assert(slots@ =~= slots_of(h40));
    let ghost len = slots@.len() as int;
        let whole_lines = div_euclid(start, LINE_TICKS);
    assert(-300 <= whole_lines <= 300 && 0 <= start - whole_lines * LINE_TICKS < LINE_TICKS)
        by (nonlinear_arith)
        requires
            whole_lines == start as int / 3420,
            LINE_TICKS == 3420,
            -1_000_000 < start < 1_000_000,
    ;
    let mut line = whole_lines * LINE_TICKS;
    proof {
        lemma_slots(h40);
    }
    let mut i = 0;
    while i < slots.len() && slots[i] <= start - line
        invariant
            0 <= i <= slots.len(),
            slots@ == slots_of(h40),
            len == slots@.len(),
            len == 16 || len == 18,
            0 <= start - line < LINE_TICKS,
            -1_000_000 < start < 1_000_000,
            i > 0 ==> slots@[i - 1] <= start - line,
        decreases slots.len() - i,
    {
        i += 1;
    }
    let ghost q = whole_lines as int;
    let ghost k = i as int;
    proof {
        // Slot `q * len + k` is after `start`, the one before it is not.
        lemma_slot_at(h40, q, k);
        lemma_slot_at(h40, q, k - 1);
        lemma_slot_at(h40, q, k + 1);
        lemma_slot_increases(h40, q * len + k);
        assert(q * len + (k + 1) == (q * len + k) + 1);
        assert(q * len + (k - 1) == (q * len + k) - 1);
    }
    let ghost n = q * len + k + if two_accesses {
        1int
    } else {
        0int
    };
    if two_accesses {
        i += 1;
    }
    if i >= slots.len() {
        i -= slots.len();
        line += LINE_TICKS;
    }
    assert(line + slots@[i as int] == slot(h40, n));
    line + slots[i]
}

fn main() {
}

} // verus!
