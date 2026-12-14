//! Verus specification and proof of the VDP output colour path.
//!
//! This file mirrors `crates/genesoxide-core/src/vdp_color.rs` (same functions,
//! same code) so its executable functions are checked against the specs
//! below. It proves:
//!
//! * the pixel word: a CRAM colour (`0BBB0GGG0RRR`) and an intensity of at
//!   most 2 pack into a word of at most 0x5FF and unpack to exactly what went
//!   in; every valid word is the pixel of its own colour and intensity, and
//!   changing the intensity keeps the colour;
//! * the table index: always below 2048, and the word itself for every
//!   valid pixel, so the conversion tables never confuse two pixels;
//! * the levels: at normal intensity 0 maps to 0, 7 to 255 and each step is
//!   strictly brighter; shadow is the dark half (below 128), highlight the
//!   bright half (128 and up), and shadow <= normal <= highlight per level;
//! * RGB565 (the spine for the scanline output): the three fields are exactly
//!   the top 5, 6 and 5 bits of the 8-bit channels the RGBA output uses;
//! * the shadow/highlight operator rule: a highlight operator is one
//!   saturating step brighter, a shadow operator one step darker.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code, and exhaustively check the compile-time
//! tables against these functions. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/vdp_color.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const CRAM_MASK: u16 = 0x0EEE;
pub const PIXEL_MAX: u16 = 0x05FF;
pub const NORMAL: u8 = 0;
pub const SHADOW: u8 = 1;
pub const HIGHLIGHT: u8 = 2;
pub const OP_NONE: u8 = 0;
pub const OP_SHADOW: u8 = 1;
pub const OP_HIGHLIGHT: u8 = 2;
pub const TABLE_LEN: usize = 2048;

// ── Specs, in the hardware's own terms ───────────────────────────────────────
/// A CRAM word as the VDP stores it: only the `0BBB0GGG0RRR` bits.
pub open spec fn valid_color(c: u16) -> bool {
    c & !CRAM_MASK == 0
}

/// A pixel word the renderer can produce: intensity at most 2.
pub open spec fn valid_pixel(p: u16) -> bool {
    p <= PIXEL_MAX
}

/// The pixel word of CRAM colour `c` at intensity `i` (`i <= 3`).
pub open spec fn pixel_spec(c: u16, i: u16) -> u16 {
    ((c >> 1u16) & 0x007u16) | ((c >> 2u16) & 0x038u16) | ((c >> 3u16) & 0x1C0u16) | (i << 9u16)
}

/// The CRAM colour of pixel word `p`.
pub open spec fn color_spec(p: u16) -> u16 {
    ((p & 0x007u16) << 1u16) | ((p & 0x038u16) << 2u16) | ((p & 0x1C0u16) << 3u16)
}

/// Brightness rank of an intensity: shadow 0, normal 1, highlight 2.
pub open spec fn rank(i: u8) -> int {
    if i == SHADOW {
        0
    } else if i == NORMAL {
        1
    } else {
        2
    }
}

/// The step an operator applies to the rank.
pub open spec fn delta(op: u8) -> int {
    if op == OP_HIGHLIGHT {
        1
    } else if op == OP_SHADOW {
        -1
    } else {
        0
    }
}

pub open spec fn clamp(x: int) -> int {
    if x < 0 {
        0
    } else if x > 2 {
        2
    } else {
        x
    }
}

/// Normal-intensity 8-bit value of 3-bit level `l`.
pub open spec fn normal_spec(l: int) -> int {
    l * 36 + l / 2
}

// ── Executable code (mirrors vdp_color.rs) ───────────────────────────────────
pub fn pixel(color: u16, intensity: u8) -> (p: u16)
    ensures
        p == pixel_spec(color, (intensity & 3) as u16),
        intensity <= 2 ==> valid_pixel(p),
        intensity <= 2 ==> p >> 9u16 == intensity as u16,
        color_spec(p) == color & CRAM_MASK,
{
    assert(intensity & 3u8 <= 3u8) by (bit_vector);
    let p = ((color >> 1) & 0x007) | ((color >> 2) & 0x038) | ((color >> 3) & 0x1C0) | (((
    intensity & 3) as u16) << 9);
    let i = (intensity & 3) as u16;
    assert(i <= 3u16);
    assert(intensity <= 2 ==> i == intensity as u16) by (bit_vector)
        requires
            i == (intensity & 3u8) as u16,
    ;
    proof {
        lemma_pixel_parts(color, i);
    }
    p
}

pub fn color_of(p: u16) -> (c: u16)
    ensures
        c == color_spec(p),
        valid_color(c),
{
    let c = ((p & 0x007) << 1) | ((p & 0x038) << 2) | ((p & 0x1C0) << 3);
    assert((((p & 0x007u16) << 1u16) | ((p & 0x038u16) << 2u16) | ((p & 0x1C0u16) << 3u16))
        & !0x0EEEu16 == 0u16) by (bit_vector);
    c
}

pub open spec fn intensity_of_spec(p: u16) -> u8 {
    ((p >> 9u16) & 3u16) as u8
}

pub fn intensity_of(p: u16) -> (i: u8)
    ensures
        i <= 3,
        i == intensity_of_spec(p),
        valid_pixel(p) ==> i as u16 == p >> 9u16 && i <= 2,
{
    assert((p >> 9u16) & 3u16 <= 3u16) by (bit_vector);
    let i = ((p >> 9) & 3) as u8;
    assert(p <= 0x05FFu16 ==> (p >> 9u16) & 3u16 == p >> 9u16 && p >> 9u16 <= 2u16)
        by (bit_vector);
    i
}

pub fn with_intensity(p: u16, intensity: u8) -> (r: u16)
    ensures
        r == pixel_spec(color_spec(p), (intensity & 3) as u16),
        color_spec(r) == color_spec(p),
        intensity <= 2 ==> valid_pixel(r) && r >> 9u16 == intensity as u16,
{
    assert(intensity & 3u8 <= 3u8) by (bit_vector);
    let r = (p & 0x1FF) | (((intensity & 3) as u16) << 9);
    let i = (intensity & 3) as u16;
    assert(i <= 3u16);
    assert((p & 0x1FFu16) | (i << 9u16) == pixel_spec(color_spec(p), i)) by (bit_vector)
        requires
            i <= 3u16,
    ;
    assert(intensity <= 2 ==> i == intensity as u16) by (bit_vector)
        requires
            i == (intensity & 3u8) as u16,
    ;
    proof {
        lemma_pixel_parts(color_spec(p), i);
    }
    assert(color_spec(p) & 0x0EEEu16 == color_spec(p)) by (bit_vector);
    r
}

pub fn base_intensity(high_priority: bool) -> (i: u8)
    ensures
        rank(i) == if high_priority { 1int } else { 0int },
{
    if high_priority {
        NORMAL
    } else {
        SHADOW
    }
}

pub fn apply_operator(base: u8, op: u8) -> (r: u8)
    requires
        base <= 2,
    ensures
        r <= 2,
        rank(r) == clamp(rank(base) + delta(op)),
{
    if op == OP_HIGHLIGHT {
        if base == SHADOW {
            NORMAL
        } else if base == NORMAL || base == HIGHLIGHT {
            HIGHLIGHT
        } else {
            base
        }
    } else if op == OP_SHADOW {
        if base == HIGHLIGHT {
            NORMAL
        } else if base == NORMAL || base == SHADOW {
            SHADOW
        } else {
            base
        }
    } else {
        base
    }
}

pub fn level8(level: u8, intensity: u8) -> (v: u8)
    ensures
        intensity != SHADOW && intensity != HIGHLIGHT ==> v as int == normal_spec(
            (level & 7) as int,
        ),
        intensity == SHADOW ==> v as int == normal_spec((level & 7) as int) / 2 && v < 128,
        intensity == HIGHLIGHT ==> v as int == 128 + normal_spec((level & 7) as int) / 2 && v
            >= 128,
{
    assert(level & 7u8 <= 7u8) by (bit_vector);
    let level = level & 7;
    assert(level <= 7);
    assert(level * 36 <= 252) by (nonlinear_arith)
        requires
            level <= 7,
    ;
    let normal = level * 36 + level / 2;
    assert(normal as int == normal_spec(level as int));
    assert(normal >> 1u8 == normal / 2) by (bit_vector);
    if intensity == SHADOW {
        normal >> 1
    } else if intensity == HIGHLIGHT {
        128 + (normal >> 1)
    } else {
        normal
    }
}

pub fn table_index(p: u16) -> (i: usize)
    ensures
        i < TABLE_LEN,
        valid_pixel(p) ==> i == p as usize,
{
    assert(p & 0x7FFu16 < 2048u16) by (bit_vector);
    assert(p <= 0x05FFu16 ==> p & 0x7FFu16 == p) by (bit_vector);
    (p & 0x7FF) as usize
}

// ── Pixel-word lemmas ────────────────────────────────────────────────────────
/// Packing a colour and an intensity: the word's colour is the CRAM colour,
/// its intensity bits are `i`, and with `i <= 2` it is a valid pixel.
pub proof fn lemma_pixel_parts(c: u16, i: u16)
    requires
        i <= 3u16,
    ensures
        color_spec(pixel_spec(c, i)) == c & CRAM_MASK,
        pixel_spec(c, i) >> 9u16 == i,
        i <= 2u16 ==> valid_pixel(pixel_spec(c, i)),
{
    assert(((((((c >> 1u16) & 0x007u16) | ((c >> 2u16) & 0x038u16) | ((c >> 3u16) & 0x1C0u16)
        | (i << 9u16)) & 0x007u16) << 1u16) | (((((c >> 1u16) & 0x007u16) | ((c >> 2u16)
        & 0x038u16) | ((c >> 3u16) & 0x1C0u16) | (i << 9u16)) & 0x038u16) << 2u16) | (((((c
        >> 1u16) & 0x007u16) | ((c >> 2u16) & 0x038u16) | ((c >> 3u16) & 0x1C0u16) | (i
        << 9u16)) & 0x1C0u16) << 3u16)) == c & 0x0EEEu16) by (bit_vector)
        requires
            i <= 3u16,
    ;
    assert((((c >> 1u16) & 0x007u16) | ((c >> 2u16) & 0x038u16) | ((c >> 3u16) & 0x1C0u16) | (i
        << 9u16)) >> 9u16 == i) by (bit_vector)
        requires
            i <= 3u16,
    ;
    assert(i <= 2u16 ==> (((c >> 1u16) & 0x007u16) | ((c >> 2u16) & 0x038u16) | ((c >> 3u16)
        & 0x1C0u16) | (i << 9u16)) <= 0x05FFu16) by (bit_vector);
}

/// Every valid pixel word is the pixel of its own colour and intensity, so
/// pixel words and (colour, intensity) pairs correspond one to one.
pub proof fn lemma_pixel_roundtrip(p: u16)
    requires
        valid_pixel(p),
    ensures
        pixel_spec(color_spec(p), (p >> 9u16)) == p,
{
    assert(p <= 0x05FFu16 ==> ((((((p & 0x007u16) << 1u16) | ((p & 0x038u16) << 2u16) | ((p
        & 0x1C0u16) << 3u16)) >> 1u16) & 0x007u16) | (((((p & 0x007u16) << 1u16) | ((p
        & 0x038u16) << 2u16) | ((p & 0x1C0u16) << 3u16)) >> 2u16) & 0x038u16) | (((((p
        & 0x007u16) << 1u16) | ((p & 0x038u16) << 2u16) | ((p & 0x1C0u16) << 3u16)) >> 3u16)
        & 0x1C0u16) | ((p >> 9u16) << 9u16)) == p) by (bit_vector);
}

// ── Levels ───────────────────────────────────────────────────────────────────
/// Normal intensity spans the full 8-bit range and is strictly increasing.
pub proof fn lemma_normal_levels()
    ensures
        normal_spec(0) == 0,
        normal_spec(7) == 255,
        forall|l: int| 0 <= l < 7 ==> #[trigger] normal_spec(l) < normal_spec(l + 1),
        forall|l: int| 0 <= l <= 7 ==> 0 <= #[trigger] normal_spec(l) <= 255,
{
    assert forall|l: int| 0 <= l < 7 implies #[trigger] normal_spec(l) < normal_spec(l + 1) by {
        assert(l / 2 <= (l + 1) / 2);
    }
    assert forall|l: int| 0 <= l <= 7 implies 0 <= #[trigger] normal_spec(l) <= 255 by {
        assert(l * 36 <= 252) by (nonlinear_arith)
            requires
                l <= 7,
        ;
        assert(l * 36 >= 0) by (nonlinear_arith)
            requires
                l >= 0,
        ;
    }
}

/// Per level, shadow <= normal <= highlight.
pub proof fn lemma_intensity_order(l: int)
    requires
        0 <= l <= 7,
    ensures
        normal_spec(l) / 2 <= normal_spec(l) <= 128 + normal_spec(l) / 2,
{
    lemma_normal_levels();
}

// ── RGB565 (the scanline output) ─────────────────────────────────────────────
pub fn rgb565_of(p: u16) -> (v: u16)
    ensures
        ({
            let i = intensity_of_spec(p);
            &&& (v >> 11u16) as int == level8_spec((p & 7u16) as int, i) / 8
            &&& ((v >> 5u16) & 0x3Fu16) as int == level8_spec(((p >> 3u16) & 7u16) as int, i) / 4
            &&& (v & 0x1Fu16) as int == level8_spec(((p >> 6u16) & 7u16) as int, i) / 8
        }),
{
    proof {
        assert(p & 7u16 <= 7u16) by (bit_vector);
        assert((p >> 3u16) & 7u16 <= 7u16) by (bit_vector);
        assert((p >> 6u16) & 7u16 <= 7u16) by (bit_vector);
    }
    let intensity = intensity_of(p);
    let r = level8((p & 7) as u8, intensity) as u16;
    let g = level8(((p >> 3) & 7) as u8, intensity) as u16;
    let b = level8(((p >> 6) & 7) as u8, intensity) as u16;
    proof {
        let lr = (p & 7u16) as u8;
        let lg = ((p >> 3u16) & 7u16) as u8;
        let lb = ((p >> 6u16) & 7u16) as u8;
        assert(lr & 7u8 == lr) by (bit_vector)
            requires
                lr <= 7u8,
        ;
        assert(lg & 7u8 == lg) by (bit_vector)
            requires
                lg <= 7u8,
        ;
        assert(lb & 7u8 == lb) by (bit_vector)
            requires
                lb <= 7u8,
        ;
        lemma_level8_matches(lr, intensity, r);
        lemma_level8_matches(lg, intensity, g);
        lemma_level8_matches(lb, intensity, b);
    }
    assert(r <= 255 && g <= 255 && b <= 255);
    let v = ((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3);
    assert((((r >> 3u16) << 11u16) | ((g >> 2u16) << 5u16) | (b >> 3u16)) >> 11u16 == r >> 3u16
        && ((((r >> 3u16) << 11u16) | ((g >> 2u16) << 5u16) | (b >> 3u16)) >> 5u16) & 0x3Fu16 == g
        >> 2u16 && (((r >> 3u16) << 11u16) | ((g >> 2u16) << 5u16) | (b >> 3u16)) & 0x1Fu16 == b
        >> 3u16) by (bit_vector)
        requires
            r <= 255u16,
            g <= 255u16,
            b <= 255u16,
    ;
    assert(r >> 3u16 == r / 8 && g >> 2u16 == g / 4 && b >> 3u16 == b / 8) by (bit_vector);
    v
}

/// The 8-bit channel value `level8` returns, as an integer function.
pub open spec fn level8_spec(l: int, i: u8) -> int {
    if i == SHADOW {
        normal_spec(l) / 2
    } else if i == HIGHLIGHT {
        128 + normal_spec(l) / 2
    } else {
        normal_spec(l)
    }
}

proof fn lemma_level8_matches(level: u8, i: u8, v: u16)
    requires
        level <= 7,
        level & 7u8 == level,
        (i != SHADOW && i != HIGHLIGHT ==> v as int == normal_spec((level & 7) as int)),
        (i == SHADOW ==> v as int == normal_spec((level & 7) as int) / 2),
        (i == HIGHLIGHT ==> v as int == 128 + normal_spec((level & 7) as int) / 2),
    ensures
        v as int == level8_spec(level as int, i),
{
}

} // verus!
fn main() {
}
