//! Scroll plane and window geometry: which nametable row and column a screen
//! pixel reads, and which part of a line the window covers.
//!
//! * A plane is 32, 64 or 128 cells wide and 32, 64 or 128 high, but its
//!   nametable is at most 8 KB. Row addresses wrap inside those 8 KB, so a
//!   128-cell-wide plane repeats every 32 rows. The prohibited width code
//!   `10` repeats the first row ([`PlaneSize`]).
//! * The window covers a whole line when the vertical split says so.
//!   Otherwise the horizontal split alone decides ([`window_range`]): the two
//!   are combined with OR, not AND.
//! * Pixels are fetched in 16-pixel columns that move with the fine
//!   horizontal scroll, and 2-cell vertical scroll follows those columns, not
//!   fixed screen columns.
//!
//! This follows Genesis Plus GX (`core/vdp_ctrl.c`: `shift_table`,
//! `col_mask_table`, `row_mask_table`, `hscroll_mask_table`;
//! `core/vdp_render.c`: `render_bg_m5`, `window_clip`). The Verus proof is
//! `verus/vdp_plane.rs`. Keep the two in step: change the specs there first,
//! then this code.

/// Bytes in a plane's nametable.
pub const NAMETABLE_BYTES: u16 = 0x2000;

/// The scroll plane size from register 0x10.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneSize {
    /// Width in pixels, minus one (a mask).
    x_mask: u16,
    /// Mask of a pixel row (not contiguous for the prohibited code `10`).
    y_mask: u16,
    /// log2 of the bytes in one nametable row (0 for the prohibited width).
    row_shift: u8,
}

impl PlaneSize {
    /// Decodes register 0x10.
    #[must_use]
    pub const fn from_register(reg10: u8) -> Self {
        let (x_mask, row_shift) = match reg10 & 0x03 {
            0 => (0x0FF, 6),
            1 => (0x1FF, 7),
            2 => (0x0FF, 0),
            _ => (0x3FF, 8),
        };
        let y_mask = match (reg10 >> 4) & 0x03 {
            0 => 0x0FF,
            1 => 0x1FF,
            2 => 0x2FF,
            _ => 0x3FF,
        };
        Self {
            x_mask,
            y_mask,
            row_shift,
        }
    }

    /// The nametable offset of the row that plane line `y` is in, and the
    /// pixel row inside its cells. In interlace mode 2 (`double`) cells are 16
    /// lines tall.
    #[inline]
    #[must_use]
    pub const fn row(self, y: u16, double: bool) -> (u16, u8) {
        let (cell_row, line) = if double {
            let y = y & ((self.y_mask << 1) | 1);
            (y >> 4, (y & 15) as u8)
        } else {
            let y = y & self.y_mask;
            (y >> 3, (y & 7) as u8)
        };
        ((cell_row << self.row_shift) & 0x1FC0, line)
    }

    /// The nametable offset, inside a row, of the cell that plane column `x`
    /// is in, and the pixel column inside the cell.
    #[inline]
    #[must_use]
    pub const fn column(self, x: u16) -> (u16, u8) {
        let x = x & self.x_mask;
        ((x >> 3) << 1, (x & 7) as u8)
    }
}

/// Byte offset of a line's entry in the H-scroll table for register 0x0B bits
/// 1-0: the whole screen, the prohibited code (the first 8 entries repeat),
/// every 8 lines, or every line.
#[inline]
#[must_use]
pub const fn hscroll_offset(reg0b: u8, line: u16) -> u16 {
    let mask = match reg0b & 0x03 {
        0 => 0x00,
        1 => 0x07,
        2 => 0xF8,
        _ => 0xFF,
    };
    (line & mask) << 2
}

/// The pixels `[start, end)` that the window covers in place of plane A.
///
/// `reg11` is the horizontal split, `reg12` the vertical one, `line` the
/// display line. Both ends are multiples of 16, and one of them is a screen edge.
#[inline]
#[must_use]
pub const fn window_range(reg11: u8, reg12: u8, line: u16, width: u16) -> (u16, u16) {
    let below = reg12 & 0x80 != 0;
    let split_line = (reg12 & 0x1F) as u16 * 8;
    if below == (line >= split_line) {
        return (0, width);
    }
    let split_x = (reg11 & 0x1F) as u16 * 16;
    let split_x = if split_x < width { split_x } else { width };
    if reg11 & 0x80 != 0 {
        (split_x, width)
    } else {
        (0, split_x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn window_is_the_union_of_both_splits() {
        // Top 4 cells only, no horizontal split: a status bar.
        assert_eq!(window_range(0x00, 0x04, 31, 320), (0, 320));
        assert_eq!(window_range(0x00, 0x04, 32, 320), (0, 0));
        // Bottom part.
        assert_eq!(window_range(0x00, 0x98, 191, 320), (0, 0));
        assert_eq!(window_range(0x00, 0x98, 192, 320), (0, 320));
        // Left 5 columns on every line, no vertical split.
        assert_eq!(window_range(0x05, 0x00, 100, 320), (0, 80));
        assert_eq!(window_range(0x85, 0x00, 100, 320), (80, 320));
        // Both registers zero: no window.
        assert_eq!(window_range(0x00, 0x00, 0, 320), (0, 0));
        // A split past the right edge.
        assert_eq!(window_range(0x1F, 0x00, 0, 256), (0, 256));
        assert_eq!(window_range(0x9F, 0x00, 0, 256), (256, 256));
    }

    #[test]
    fn wide_planes_repeat_every_32_rows() {
        let size = PlaneSize::from_register(0x33);
        assert_eq!(size.row(31 * 8, false), (0x1F00, 0));
        assert_eq!(size.row(32 * 8 + 3, false), (0, 3));
        let size = PlaneSize::from_register(0x11);
        assert_eq!(size.row(33 * 8, false), (0x1080, 0));
        assert_eq!(size.column(511), (126, 7));
    }

    #[test]
    fn prohibited_width_repeats_the_first_row() {
        let size = PlaneSize::from_register(0x02);
        assert_eq!(size.row(20 * 8 + 5, false), (0, 5));
        assert_eq!(size.column(260), (0, 4));
    }

    #[test]
    fn hscroll_modes() {
        assert_eq!(hscroll_offset(0, 223), 0);
        assert_eq!(hscroll_offset(1, 13), 5 * 4);
        assert_eq!(hscroll_offset(2, 13), 8 * 4);
        assert_eq!(hscroll_offset(3, 13), 13 * 4);
    }

    proptest! {
        #[test]
        fn nametable_offsets_stay_in_the_table(reg: u8, x: u16, y: u16, double: bool) {
            let size = PlaneSize::from_register(reg);
            let (row, line) = size.row(y, double);
            let (col, dot) = size.column(x);
            let height = if double { 16 } else { 8 };
            prop_assert!(line < height);
            prop_assert!(dot < 8);
            prop_assert_eq!(col % 2, 0);
            // A 128-cell row starts on a 256-byte boundary, and so on: the
            // column never carries into the row.
            prop_assert!(row | col < NAMETABLE_BYTES);
        }

        #[test]
        fn window_touches_a_screen_edge(r11: u8, r12: u8, line in 0u16..240, h40: bool) {
            let width = if h40 { 320 } else { 256 };
            let (start, end) = window_range(r11, r12, line, width);
            prop_assert!(start <= end && end <= width);
            prop_assert!(start == 0 || end == width);
            prop_assert!(start % 16 == 0 && end % 16 == 0);
        }
    }
}
