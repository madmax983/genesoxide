//! Verus specification and proof of layer priority and shadow/highlight.
//!
//! This file mirrors `crates/genesoxide-core/src/vdp_layers.rs` (same
//! functions, same code) so its executable functions are checked against the
//! specs below. It proves, for every pair of layer pixels:
//!
//! * a transparent sprite pixel never changes the picture, and an opaque one
//!   is hidden only by a plane pixel that has priority when it has none;
//! * the result is always one of the two layers' own CRAM entries;
//! * in shadow/highlight mode the same layer wins as outside it, except that
//!   an operator sprite pixel (palette 3, colours 14 and 15) shows the plane
//!   under it instead of itself;
//! * the intensity: an operator moves the plane's brightness one step down
//!   (colour 15) or up (colour 14), colour 14 of palettes 0-2 is always
//!   normal, and anything else is normal exactly when a plane tile or the
//!   visible sprite has priority. Highlight comes only from an operator.
//!
//! The runtime module's tests check the same rules exhaustively against the
//! production code. Keep the two in step: change these specs first, then the
//! runtime code.
//!
//! Run with: `verus verus/vdp_layers.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const NORMAL: u8 = 0;
pub const SHADOW: u8 = 1;
pub const HIGHLIGHT: u8 = 2;
pub const COLOR: u8 = 0x3F;
pub const PRIORITY: u8 = 0x40;
pub const HIGH_TILE: u8 = 0x80;

// ── Specs, in the hardware's own terms ───────────────────────────────────────
pub open spec fn is_opaque(p: u8) -> bool {
    p & 0x0Fu8 != 0
}

pub open spec fn has_priority(p: u8) -> bool {
    p & 0x40u8 != 0
}

pub open spec fn entry(p: u8) -> u8 {
    p & 0x3Fu8
}

/// Whether the sprite pixel is the one the priority rules select.
pub open spec fn sprite_wins(plane: u8, sprite: u8) -> bool {
    is_opaque(sprite) && (has_priority(sprite) || !has_priority(plane))
}

/// A sprite pixel that changes brightness instead of being drawn.
pub open spec fn is_operator(sprite: u8) -> bool {
    entry(sprite) == 0x3E || entry(sprite) == 0x3F
}

/// Whether some plane tile at this pixel has its priority bit set.
pub open spec fn lit(plane: u8) -> bool {
    plane & 0x80u8 != 0
}

/// Brightness as a number: shadow 0, normal 1, highlight 2.
pub open spec fn rank(intensity: u8) -> int {
    if intensity == SHADOW {
        0
    } else if intensity == NORMAL {
        1
    } else {
        2
    }
}

pub open spec fn plane_rank(plane: u8) -> int {
    if lit(plane) {
        1
    } else {
        0
    }
}

pub open spec fn shown_rank(plane: u8, sprite: u8) -> int {
    if !sprite_wins(plane, sprite) {
        plane_rank(plane)
    } else if entry(sprite) == 0x3F {
        // One step darker than the plane, never below shadow.
        0
    } else if entry(sprite) == 0x3E {
        plane_rank(plane) + 1
    } else if lit(plane) || has_priority(sprite) || entry(sprite) & 0x0Fu8 == 0x0E {
        1
    } else {
        0
    }
}

pub open spec fn shown_entry(plane: u8, sprite: u8) -> u8 {
    if sprite_wins(plane, sprite) && !is_operator(sprite) {
        entry(sprite)
    } else {
        entry(plane)
    }
}

// ── Executable code (mirrors vdp_layers.rs) ──────────────────────────────────
pub fn attributes(word: u16) -> (p: u8)
    ensures
        !is_opaque(p),
        has_priority(p) == (word & 0x8000u16 != 0),
        (p & 0x30u8) as u16 == ((word >> 13u16) & 3u16) << 4u16,
        !lit(p),
{
    assert(((word >> 9u16) & 0x70u16) as u8 & 0x0Fu8 == 0) by (bit_vector);
    assert((((word >> 9u16) & 0x70u16) as u8 & 0x40u8 != 0) == (word & 0x8000u16 != 0))
        by (bit_vector);
    assert((((word >> 9u16) & 0x70u16) as u8 & 0x30u8) as u16 == ((word >> 13u16) & 3u16) << 4u16)
        by (bit_vector);
    assert(((word >> 9u16) & 0x70u16) as u8 & 0x80u8 == 0) by (bit_vector);
    #[verifier::truncate]
    (((word >> 9) & 0x70) as u8)
}

pub fn opaque(p: u8) -> (r: bool)
    ensures
        r == is_opaque(p),
{
    p & 0x0F != 0
}

pub fn over(front: u8, behind: u8) -> (r: bool)
    ensures
        r == (has_priority(front) || !has_priority(behind)),
{
    assert((front & 0x40u8 >= behind & 0x40u8) == (front & 0x40u8 != 0 || behind & 0x40u8 == 0))
        by (bit_vector);
    front & PRIORITY >= behind & PRIORITY
}

pub fn merge(plane: u8, sprite: u8) -> (r: u8)
    ensures
        r == if sprite_wins(plane, sprite) {
            entry(sprite)
        } else {
            entry(plane)
        },
        r < 64,
{
    assert(plane & 0x3Fu8 < 64 && sprite & 0x3Fu8 < 64) by (bit_vector);
    if opaque(sprite) && over(sprite, plane) {
        sprite & COLOR
    } else {
        plane & COLOR
    }
}

pub fn merge_sh(plane: u8, sprite: u8) -> (r: u8)
    ensures
        entry(r) == shown_entry(plane, sprite),
        r >> 6u8 <= 2,
        rank(r >> 6u8) == shown_rank(plane, sprite),
        // Highlight needs an operator.
        r >> 6u8 == HIGHLIGHT ==> sprite_wins(plane, sprite) && entry(sprite) == 0x3E,
{
    let lit = plane & HIGH_TILE != 0;
    let shown = opaque(sprite) && over(sprite, plane);
    let color = sprite & COLOR;
    proof {
        assert(plane & 0x3Fu8 < 64 && sprite & 0x3Fu8 < 64) by (bit_vector);
    }
    if shown && color == 0x3F {
        return with_code(plane & COLOR, SHADOW);
    }
    if shown && color == 0x3E {
        return with_code(
            plane & COLOR,
            if lit {
                HIGHLIGHT
            } else {
                NORMAL
            },
        );
    }
    if shown {
        let normal = lit || sprite & PRIORITY != 0 || color & 0x0F == 0x0E;
        return with_code(
            color,
            if normal {
                NORMAL
            } else {
                SHADOW
            },
        );
    }
    with_code(
        plane & COLOR,
        if lit {
            NORMAL
        } else {
            SHADOW
        },
    )
}

fn with_code(color: u8, intensity: u8) -> (r: u8)
    requires
        color < 64,
        intensity <= 2,
    ensures
        entry(r) == color,
        r >> 6u8 == intensity,
{
    assert((color | (intensity << 6u8)) & 0x3Fu8 == color && (color | (intensity << 6u8)) >> 6u8
        == intensity) by (bit_vector)
        requires
            color < 64u8,
            intensity <= 2u8,
    ;
    color | (intensity << 6)
}

fn main() {
}

} // verus!
