//! Packed pattern rows: one 8-pixel tile row as a `u32`.
//!
//! The four VRAM bytes of a tile row, read big-endian, hold eight 4-bit
//! colour indices with the leftmost pixel in the top nibble (0 =
//! transparent). The renderer keeps rows in this form from the VRAM read to
//! the compositor instead of unpacking them into eight bytes:
//!
//! * [`hflip`] mirrors a row with three swap steps (nibbles, bytes, halves);
//! * [`run_bits`] keeps the pixels of one run of a row (a cell clipped by
//!   the scroll offset, a window edge or the span end), moved to the top and
//!   with everything after the run cleared, so a run whose pixels are all
//!   transparent is the single test `run_bits(..) == 0` and is skipped;
//! * [`top`] and [`next`] walk the run one pixel at a time.
//!
//! The Verus proof of these functions is `verus/vdp_pattern.rs`: a pixel is
//! always a colour index, flipping mirrors the columns and is its own
//! inverse, the run bits hold exactly the run's pixels (so they are zero
//! exactly when the run is transparent), and [`next`] moves each later pixel
//! one column left. Keep the two in step: change the specs there first, then
//! this code.

/// One tile row: eight 4-bit colour indices, leftmost in bits 31-28.
pub type PatternRow = u32;

/// The pattern row of four VRAM bytes, in address order.
#[inline]
#[must_use]
pub const fn row(bytes: [u8; 4]) -> PatternRow {
    u32::from_be_bytes(bytes)
}

/// The colour index (0-15, 0 = transparent) of column `col` (0-7, 0 =
/// leftmost) of `row`.
#[inline]
#[must_use]
pub const fn pixel(row: PatternRow, col: u8) -> u8 {
    debug_assert!(col < 8);
    ((row >> (28 - 4 * col as u32)) & 0xF) as u8
}

/// The colour index in the top nibble: the next pixel of a run.
#[inline]
#[must_use]
pub const fn top(bits: u32) -> u8 {
    (bits >> 28) as u8
}

/// Moves every pixel one column left (a transparent pixel comes in on the
/// right): the step from one pixel of a run to the next.
#[inline]
#[must_use]
pub const fn next(bits: u32) -> u32 {
    bits << 4
}

/// `row` mirrored horizontally: column `c` becomes column `7 - c`.
#[inline]
#[must_use]
pub const fn hflip(row: PatternRow) -> PatternRow {
    let r = ((row & 0x0F0F_0F0F) << 4) | ((row >> 4) & 0x0F0F_0F0F);
    let r = ((r & 0x00FF_00FF) << 8) | ((r >> 8) & 0x00FF_00FF);
    r.rotate_left(16)
}

/// The `run` pixels of `row` from column `col`, moved to the top (column
/// `i` is the row's column `col + i`) and followed by transparent pixels.
///
/// Zero exactly when every pixel of the run is transparent. Needs
/// `1 <= run` and `col + run <= 8`.
#[inline]
#[must_use]
pub const fn run_bits(row: PatternRow, col: u8, run: u8) -> u32 {
    debug_assert!(run >= 1 && col + run <= 8);
    (row << (4 * col as u32)) & (u32::MAX << (32 - 4 * run as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The pixels of a row, unpacked the obvious way.
    fn unpack(row: PatternRow) -> [u8; 8] {
        let bytes = row.to_be_bytes();
        core::array::from_fn(|c| {
            let byte = bytes[c / 2];
            if c % 2 == 0 { byte >> 4 } else { byte & 0xF }
        })
    }

    #[test]
    fn row_puts_the_first_byte_on_the_left() {
        let r = row([0x12, 0x34, 0x56, 0x78]);
        assert_eq!(unpack(r), [1, 2, 3, 4, 5, 6, 7, 8]);
        let columns: [u8; 8] = core::array::from_fn(|c| pixel(r, c as u8));
        assert_eq!(columns, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn hflip_reverses_a_known_row() {
        assert_eq!(hflip(0x1234_5678), 0x8765_4321);
        assert_eq!(hflip(0xF000_0000), 0x0000_000F);
    }

    #[test]
    fn run_bits_of_a_full_and_a_one_pixel_run() {
        assert_eq!(run_bits(0x1234_5678, 0, 8), 0x1234_5678);
        assert_eq!(run_bits(0x1234_5678, 7, 1), 0x8000_0000);
        assert_eq!(run_bits(0x1234_5678, 2, 3), 0x3450_0000);
    }

    #[test]
    fn a_transparent_run_inside_an_opaque_row_is_zero() {
        // Regression shape for the skip: pixels 2-5 transparent, the rest not.
        let r = 0x1100_0011;
        assert_eq!(run_bits(r, 2, 4), 0);
        assert_ne!(run_bits(r, 1, 4), 0);
        assert_ne!(run_bits(r, 2, 5), 0);
    }

    proptest! {
        #[test]
        fn pixel_matches_unpack(r in any::<u32>()) {
            let px = unpack(r);
            for c in 0..8u8 {
                prop_assert_eq!(pixel(r, c), px[usize::from(c)]);
            }
        }

        #[test]
        fn hflip_mirrors_and_is_an_involution(r in any::<u32>()) {
            let mut mirrored = unpack(r);
            mirrored.reverse();
            prop_assert_eq!(unpack(hflip(r)), mirrored);
            prop_assert_eq!(hflip(hflip(r)), r);
            // The bswap formulation the previous renderer used.
            let s = r.swap_bytes();
            prop_assert_eq!(hflip(r), ((s & 0x0F0F_0F0F) << 4) | ((s >> 4) & 0x0F0F_0F0F));
        }

        #[test]
        fn run_bits_walk_yields_the_run(r in any::<u32>(), col in 0u8..8, len in 1u8..=8) {
            let run = len.min(8 - col);
            let px = unpack(r);
            let mut bits = run_bits(r, col, run);
            let expected = &px[usize::from(col)..usize::from(col + run)];
            prop_assert_eq!(bits == 0, expected.iter().all(|&p| p == 0));
            for &p in expected {
                prop_assert_eq!(top(bits), p);
                bits = next(bits);
            }
            prop_assert_eq!(bits, 0);
        }
    }
}
