//! Layer priority and shadow/highlight: which layer's pixel is shown, and at
//! which intensity.
//!
//! # Layer pixels
//!
//! Planes and sprites are drawn as one byte per pixel, a [`LayerPixel`]:
//!
//! ```text
//! bit  7          | 6        | 5 4     | 3 2 1 0
//!      high tile  | priority | palette | colour (0 = transparent)
//! ```
//!
//! A transparent pixel has bits 6-0 clear. Bit 7 is used only by the plane
//! layer in shadow/highlight mode: it is set where *any* plane tile, even a
//! transparent part of one, has its priority bit set. The hardware takes the
//! brightness from the tiles' priority bits, not from the pixel that wins.
//!
//! # Rules
//!
//! * Plane A or the window covers plane B unless it is transparent, or plane
//!   B is opaque with priority and the front pixel has none ([`over`]).
//! * Sprites are resolved among themselves first: the first opaque sprite
//!   pixel in link order wins whatever its priority bit. Only then is the
//!   winner compared with the planes ([`merge`]). So a low-priority sprite
//!   behind a high-priority plane still hides the sprites after it.
//! * In shadow/highlight mode ([`merge_sh`]) a pixel is shadowed unless a
//!   plane tile or the visible sprite has priority. A visible sprite pixel of
//!   palette 3 colour 15 shadows the plane pixel under it and colour 14
//!   brightens it by one step. Colour 14 of palettes 0-2 is always normal.
//!
//! This follows the priority tables of Genesis Plus GX
//! (`core/vdp_render.c`: `make_lut_bg_ste`, `make_lut_bgobj`,
//! `make_lut_obj`, `make_lut_bgobj_ste`). The Verus proof is
//! `verus/vdp_layers.rs`. Keep the two in step: change the specs there first,
//! then this code.

use crate::vdp_color::{HIGHLIGHT, NORMAL, SHADOW};

/// One pixel of a layer; see the module documentation.
pub type LayerPixel = u8;

/// The CRAM entry bits of a layer pixel (0-63).
pub const COLOR: u8 = 0x3F;
/// The priority bit of an opaque pixel.
pub const PRIORITY: u8 = 0x40;
/// Plane layer, shadow/highlight mode: some plane tile here has priority.
pub const HIGH_TILE: u8 = 0x80;

/// Priority and palette bits of a layer pixel from a nametable entry or a
/// sprite's attribute word.
#[inline]
#[must_use]
pub const fn attributes(word: u16) -> LayerPixel {
    ((word >> 9) & 0x70) as u8
}

/// Whether a layer pixel is opaque.
#[inline]
#[must_use]
pub const fn opaque(p: LayerPixel) -> bool {
    p & 0x0F != 0
}

/// Whether an opaque pixel `front` is shown over the layer pixel `behind`.
#[inline]
#[must_use]
pub const fn over(front: LayerPixel, behind: LayerPixel) -> bool {
    front & PRIORITY >= behind & PRIORITY
}

/// The CRAM entry shown for plane pixel `plane` and sprite pixel `sprite`
/// outside shadow/highlight mode. Entry 0 is the backdrop.
#[inline]
#[must_use]
pub const fn merge(plane: LayerPixel, sprite: LayerPixel) -> u8 {
    if opaque(sprite) && over(sprite, plane) {
        sprite & COLOR
    } else {
        plane & COLOR
    }
}

/// The CRAM entry (bits 5-0) and intensity (bits 7-6, a [`crate::vdp_color`]
/// intensity) shown in shadow/highlight mode.
#[inline]
#[must_use]
pub const fn merge_sh(plane: LayerPixel, sprite: LayerPixel) -> u8 {
    let lit = plane & HIGH_TILE != 0;
    let shown = opaque(sprite) && over(sprite, plane);
    let color = sprite & COLOR;
    if shown && color == 0x3F {
        return with_code(plane & COLOR, SHADOW);
    }
    if shown && color == 0x3E {
        return with_code(plane & COLOR, if lit { HIGHLIGHT } else { NORMAL });
    }
    if shown {
        let normal = lit || sprite & PRIORITY != 0 || color & 0x0F == 0x0E;
        return with_code(color, if normal { NORMAL } else { SHADOW });
    }
    with_code(plane & COLOR, if lit { NORMAL } else { SHADOW })
}

const fn with_code(color: u8, intensity: u8) -> u8 {
    color | (intensity << 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All opaque sprite pixels, plus the transparent one.
    fn sprites() -> impl Iterator<Item = u8> {
        (0..0x80u8).filter(|&p| opaque(p) || p == 0)
    }

    /// All plane pixels a line can hold.
    fn planes() -> impl Iterator<Item = u8> {
        (0..=0xFFu8).filter(|&p| opaque(p) || p & !HIGH_TILE == 0)
    }

    #[test]
    fn sprite_shows_unless_a_priority_plane_covers_it() {
        assert_eq!(merge(0x01, 0x12), 0x12);
        assert_eq!(merge(0x41, 0x12), 0x01);
        assert_eq!(merge(0x41, 0x52), 0x12);
        assert_eq!(merge(0x00, 0x12), 0x12);
        assert_eq!(merge(0x41, 0x00), 0x01);
    }

    #[test]
    fn brightness_comes_from_tile_priority_bits() {
        // Backdrop under a transparent high-priority tile is not shadowed.
        assert_eq!(merge_sh(HIGH_TILE, 0), NORMAL << 6);
        assert_eq!(merge_sh(0, 0), SHADOW << 6);
        // A low-priority sprite over that tile is lit too.
        assert_eq!(merge_sh(HIGH_TILE, 0x12), 0x12);
        assert_eq!(merge_sh(0, 0x12), 0x12 | (SHADOW << 6));
        assert_eq!(merge_sh(0, 0x52), 0x12);
    }

    #[test]
    fn operators_change_the_plane_below() {
        assert_eq!(merge_sh(0x81, 0x3F), 0x01 | (SHADOW << 6));
        assert_eq!(merge_sh(0x01, 0x3F), 0x01 | (SHADOW << 6));
        assert_eq!(merge_sh(0x81, 0x3E), 0x01 | (HIGHLIGHT << 6));
        assert_eq!(merge_sh(0x01, 0x3E), 0x01);
        // Behind a priority plane a low-priority operator does nothing.
        assert_eq!(merge_sh(0xC1, 0x3F), 0x01);
        assert_eq!(merge_sh(0xC1, 0x3E), 0x01);
    }

    #[test]
    fn colour_14_is_never_shadowed() {
        for color in [0x0E, 0x1E, 0x2E] {
            assert_eq!(merge_sh(0, color), color);
        }
        assert_eq!(merge_sh(0, 0x0D), 0x0D | (SHADOW << 6));
    }

    /// Without operators, shadow/highlight mode picks the same colours.
    #[test]
    fn both_modes_agree_on_colour_except_for_operators() {
        for plane in planes() {
            for sprite in sprites() {
                let plain = merge(plane & 0x7F, sprite);
                let sh = merge_sh(plane, sprite);
                assert!(sh >> 6 <= HIGHLIGHT);
                if sprite & 0x3E != 0x3E {
                    assert_eq!(sh & COLOR, plain, "{plane:02x} {sprite:02x}");
                }
            }
        }
    }
}
