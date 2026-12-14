//! Verus specification and proof of the VDP's packed pattern rows.
//!
//! This file mirrors `crates/genesoxide-core/src/vdp_pattern.rs` (same
//! functions, same code) so its executable functions are checked against the
//! specs below. A pattern row is the four VRAM bytes of one 8-pixel tile row
//! read as a big-endian `u32`: eight 4-bit colour indices, the leftmost
//! pixel in the top nibble, 0 = transparent. It proves:
//!
//! * `pixel`: column `c` of a row is its `c`-th nibble from the top, and is
//!   always a colour index (below 16);
//! * `hflip` (the spine for flipped tiles): column `c` of the flipped row is
//!   column `7 - c` of the original, and flipping twice gives the row back;
//! * `run_bits` (the spine for skipping transparent runs): column `i` of the
//!   run bits is column `col + i` of the row inside the run and 0 after it,
//!   so the run bits are zero exactly when every pixel of the run is
//!   transparent, and the top nibble is always the run's next pixel;
//! * `next`: shifting the run bits by one pixel moves every later pixel one
//!   column left, which is how the compositor walks a run.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code, and the renderer's proptest compares the
//! whole plane path with the per-pixel reference renderer. Keep the two in
//! step: change these specs first, then the runtime code.
//!
//! Run with: `verus verus/vdp_pattern.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

// ── Specs, in the hardware's own terms ───────────────────────────────────────
/// The colour index (0-15) of column `c` (0 = leftmost) of pattern row `row`.
pub open spec fn pixel_spec(row: u32, c: u32) -> u32 {
    (row >> (28 - 4 * c) as u32) & 0xF
}

/// Every pixel of columns `col..col + run` of `row` is transparent.
pub open spec fn run_transparent(row: u32, col: u32, run: u32) -> bool {
    forall|i: u32| i < run ==> #[trigger] pixel_spec(row, (col + i) as u32) == 0
}

/// A run of `run` pixels starting at column `col` lies inside the row.
pub open spec fn valid_run(col: u32, run: u32) -> bool {
    1 <= run && col + run <= 8
}

// ── Bit-vector lemmas ────────────────────────────────────────────────────────
proof fn lemma_pixel_bound(row: u32, c: u32)
    requires
        c < 8,
    ensures
        pixel_spec(row, c) < 16,
{
    assert((row >> (28 - 4 * c) as u32) & 0xF < 16) by (bit_vector)
        requires
            c < 8,
    ;
}

proof fn lemma_hflip_column(row: u32, c: u32)
    requires
        c < 8,
    ensures
        pixel_spec(hflip_spec(row), c) == pixel_spec(row, (7 - c) as u32),
{
    let r1 = ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F);
    let r2 = ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF);
    let r3 = (r2 << 16u32) | (r2 >> 16u32);
    assert(hflip_spec(row) == r3);
    if c == 0 {
        assert(((r3 >> 28u32) & 0xF) == ((row >> 0u32) & 0xF)) by (bit_vector)
            requires
                r1 == ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F),
                r2 == ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF),
                r3 == (r2 << 16u32) | (r2 >> 16u32),
        ;
    } else if c == 1 {
        assert(((r3 >> 24u32) & 0xF) == ((row >> 4u32) & 0xF)) by (bit_vector)
            requires
                r1 == ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F),
                r2 == ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF),
                r3 == (r2 << 16u32) | (r2 >> 16u32),
        ;
    } else if c == 2 {
        assert(((r3 >> 20u32) & 0xF) == ((row >> 8u32) & 0xF)) by (bit_vector)
            requires
                r1 == ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F),
                r2 == ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF),
                r3 == (r2 << 16u32) | (r2 >> 16u32),
        ;
    } else if c == 3 {
        assert(((r3 >> 16u32) & 0xF) == ((row >> 12u32) & 0xF)) by (bit_vector)
            requires
                r1 == ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F),
                r2 == ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF),
                r3 == (r2 << 16u32) | (r2 >> 16u32),
        ;
    } else if c == 4 {
        assert(((r3 >> 12u32) & 0xF) == ((row >> 16u32) & 0xF)) by (bit_vector)
            requires
                r1 == ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F),
                r2 == ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF),
                r3 == (r2 << 16u32) | (r2 >> 16u32),
        ;
    } else if c == 5 {
        assert(((r3 >> 8u32) & 0xF) == ((row >> 20u32) & 0xF)) by (bit_vector)
            requires
                r1 == ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F),
                r2 == ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF),
                r3 == (r2 << 16u32) | (r2 >> 16u32),
        ;
    } else if c == 6 {
        assert(((r3 >> 4u32) & 0xF) == ((row >> 24u32) & 0xF)) by (bit_vector)
            requires
                r1 == ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F),
                r2 == ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF),
                r3 == (r2 << 16u32) | (r2 >> 16u32),
        ;
    } else {
        assert(((r3 >> 0u32) & 0xF) == ((row >> 28u32) & 0xF)) by (bit_vector)
            requires
                r1 == ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F),
                r2 == ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF),
                r3 == (r2 << 16u32) | (r2 >> 16u32),
        ;
    }
}

proof fn lemma_hflip_involution(row: u32)
    ensures
        hflip_spec(hflip_spec(row)) == row,
{
    let r1 = ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F);
    let r2 = ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF);
    let f = (r2 << 16u32) | (r2 >> 16u32);
    let s1 = ((f & 0x0F0F_0F0F) << 4u32) | ((f >> 4u32) & 0x0F0F_0F0F);
    let s2 = ((s1 & 0x00FF_00FF) << 8u32) | ((s1 >> 8u32) & 0x00FF_00FF);
    let g = (s2 << 16u32) | (s2 >> 16u32);
    assert(g == row) by (bit_vector)
        requires
            r1 == ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F),
            r2 == ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF),
            f == (r2 << 16u32) | (r2 >> 16u32),
            s1 == ((f & 0x0F0F_0F0F) << 4u32) | ((f >> 4u32) & 0x0F0F_0F0F),
            s2 == ((s1 & 0x00FF_00FF) << 8u32) | ((s1 >> 8u32) & 0x00FF_00FF),
            g == (s2 << 16u32) | (s2 >> 16u32),
    ;
}

/// Column `i` of the run bits: the row's column `col + i` inside the run,
/// transparent after it.
proof fn lemma_run_bits_column(row: u32, col: u32, run: u32, i: u32)
    requires
        valid_run(col, run),
        i < 8,
    ensures
        pixel_spec(run_bits_spec(row, col, run), i) == if i < run {
            pixel_spec(row, (col + i) as u32)
        } else {
            0
        },
{
    let bits = (row << (4 * col) as u32) & (0xFFFF_FFFFu32 << (32 - 4 * run) as u32);
    assert(run_bits_spec(row, col, run) == bits);
    if i < run {
        assert((bits >> (28 - 4 * i) as u32) & 0xF == (row >> (28 - 4 * (col + i)) as u32)
            & 0xF) by (bit_vector)
            requires
                bits == (row << (4 * col) as u32) & (0xFFFF_FFFFu32 << (32 - 4 * run) as u32),
                1 <= run,
                col + run <= 8,
                i < run,
        ;
    } else {
        assert((bits >> (28 - 4 * i) as u32) & 0xF == 0) by (bit_vector)
            requires
                bits == (row << (4 * col) as u32) & (0xFFFF_FFFFu32 << (32 - 4 * run) as u32),
                1 <= run,
                col + run <= 8,
                run <= i,
                i < 8,
        ;
    }
}

/// A word is zero exactly when all eight of its pixels are.
proof fn lemma_zero_iff_all_transparent(bits: u32)
    ensures
        bits == 0 <==> forall|i: u32| i < 8 ==> #[trigger] pixel_spec(bits, i) == 0,
{
    if bits != 0 {
        assert(pixel_spec(bits, 0) != 0 || pixel_spec(bits, 1) != 0 || pixel_spec(bits, 2) != 0
            || pixel_spec(bits, 3) != 0 || pixel_spec(bits, 4) != 0 || pixel_spec(bits, 5) != 0
            || pixel_spec(bits, 6) != 0 || pixel_spec(bits, 7) != 0) by {
            assert(bits != 0 ==> ((bits >> 28u32) & 0xF) != 0 || ((bits >> 24u32) & 0xF) != 0
                || ((bits >> 20u32) & 0xF) != 0 || ((bits >> 16u32) & 0xF) != 0 || ((bits
                >> 12u32) & 0xF) != 0 || ((bits >> 8u32) & 0xF) != 0 || ((bits >> 4u32) & 0xF)
                != 0 || ((bits >> 0u32) & 0xF) != 0) by (bit_vector);
        }
    } else {
        assert forall|i: u32| i < 8 implies #[trigger] pixel_spec(bits, i) == 0 by {
            assert(bits == 0 ==> (bits >> (28 - 4 * i) as u32) & 0xF == 0) by (bit_vector)
                requires
                    i < 8,
            ;
        }
    }
}

/// Shifting the run bits one pixel left moves column `i + 1` to column `i`
/// and brings in a transparent pixel on the right.
proof fn lemma_next_column(bits: u32, i: u32)
    requires
        i < 8,
    ensures
        pixel_spec(next_spec(bits), i) == if i < 7 {
            pixel_spec(bits, (i + 1) as u32)
        } else {
            0
        },
{
    if i < 7 {
        assert(((bits << 4u32) >> (28 - 4 * i) as u32) & 0xF == (bits >> (28 - 4 * (i + 1))
            as u32) & 0xF) by (bit_vector)
            requires
                i < 7,
        ;
    } else {
        assert(((bits << 4u32) >> 0u32) & 0xF == 0) by (bit_vector);
    }
}

// ── The runtime functions, as specs and as checked executable code ──────────
pub open spec fn hflip_spec(row: u32) -> u32 {
    let r1 = ((row & 0x0F0F_0F0F) << 4u32) | ((row >> 4u32) & 0x0F0F_0F0F);
    let r2 = ((r1 & 0x00FF_00FF) << 8u32) | ((r1 >> 8u32) & 0x00FF_00FF);
    (r2 << 16u32) | (r2 >> 16u32)
}

pub open spec fn run_bits_spec(row: u32, col: u32, run: u32) -> u32 {
    (row << (4 * col) as u32) & (0xFFFF_FFFFu32 << (32 - 4 * run) as u32)
}

pub open spec fn next_spec(bits: u32) -> u32 {
    bits << 4u32
}

/// Mirrors `vdp_pattern::row`: four pattern bytes, leftmost pixel on top.
pub fn row(bytes: [u8; 4]) -> (r: u32)
    ensures
        r == (bytes[0] as u32) << 24u32 | (bytes[1] as u32) << 16u32 | (bytes[2] as u32) << 8u32
            | bytes[3] as u32,
{
    (bytes[0] as u32) << 24u32 | (bytes[1] as u32) << 16u32 | (bytes[2] as u32) << 8u32
        | bytes[3] as u32
}

/// Mirrors `vdp_pattern::pixel`.
pub fn pixel(row: u32, col: u32) -> (p: u8)
    requires
        col < 8,
    ensures
        p as u32 == pixel_spec(row, col),
        p < 16,
{
    proof {
        lemma_pixel_bound(row, col);
    }
    ((row >> (28 - 4 * col)) & 0xF) as u8
}

/// Mirrors `vdp_pattern::top`: the next pixel of a run.
pub fn top(bits: u32) -> (p: u8)
    ensures
        p as u32 == pixel_spec(bits, 0),
        p < 16,
{
    proof {
        assert((bits >> 28u32) == (bits >> 28u32) & 0xF && (bits >> 28u32) < 16) by (bit_vector);
    }
    (bits >> 28) as u8
}

/// Mirrors `vdp_pattern::hflip` (whose last step is `rotate_left(16)`, the
/// same value as the two shifts here).
pub fn hflip(row: u32) -> (r: u32)
    ensures
        r == hflip_spec(row),
        forall|c: u32| c < 8 ==> #[trigger] pixel_spec(r, c) == pixel_spec(row, (7 - c) as u32),
        hflip_spec(r) == row,
{
    proof {
        assert forall|c: u32| c < 8 implies #[trigger] pixel_spec(hflip_spec(row), c)
            == pixel_spec(row, (7 - c) as u32) by {
            lemma_hflip_column(row, c);
        }
        lemma_hflip_involution(row);
    }
    let r = ((row & 0x0F0F_0F0F) << 4) | ((row >> 4) & 0x0F0F_0F0F);
    let r = ((r & 0x00FF_00FF) << 8) | ((r >> 8) & 0x00FF_00FF);
    (r << 16) | (r >> 16)
}

/// Mirrors `vdp_pattern::run_bits`.
pub fn run_bits(row: u32, col: u32, run: u32) -> (bits: u32)
    requires
        valid_run(col, run),
    ensures
        bits == run_bits_spec(row, col, run),
        forall|i: u32| i < 8 ==> #[trigger] pixel_spec(bits, i) == if i < run {
            pixel_spec(row, (col + i) as u32)
        } else {
            0
        },
        bits == 0 <==> run_transparent(row, col, run),
{
    let bits = (row << (4 * col)) & (u32::MAX << (32 - 4 * run));
    proof {
        assert forall|i: u32| i < 8 implies #[trigger] pixel_spec(bits, i) == if i < run {
            pixel_spec(row, (col + i) as u32)
        } else {
            0
        } by {
            lemma_run_bits_column(row, col, run, i);
        }
        lemma_zero_iff_all_transparent(bits);
        if bits == 0 {
            assert forall|i: u32| i < run implies #[trigger] pixel_spec(row, (col + i) as u32)
                == 0 by {
                assert(pixel_spec(bits, i) == 0);
            }
        }
        if run_transparent(row, col, run) {
            assert forall|i: u32| i < 8 implies #[trigger] pixel_spec(bits, i) == 0 by {
                if i < run {
                    assert(pixel_spec(row, (col + i) as u32) == 0);
                }
            }
        }
    }
    bits
}

/// Mirrors `vdp_pattern::next`.
pub fn next(bits: u32) -> (r: u32)
    ensures
        r == next_spec(bits),
        forall|i: u32| i < 8 ==> #[trigger] pixel_spec(r, i) == if i < 7 {
            pixel_spec(bits, (i + 1) as u32)
        } else {
            0
        },
{
    proof {
        assert forall|i: u32| i < 8 implies #[trigger] pixel_spec(next_spec(bits), i) == if i
            < 7 {
            pixel_spec(bits, (i + 1) as u32)
        } else {
            0
        } by {
            lemma_next_column(bits, i);
        }
    }
    bits << 4
}

} // verus!

fn main() {}
