//! Verus specification and proof of the scroll plane and window geometry.
//!
//! This file mirrors `crates/genesoxide-core/src/vdp_plane.rs` (same
//! functions, same code) so its executable functions are checked against the
//! specs below. It proves:
//!
//! * a nametable read stays inside the plane's 8 KB: for every register 0x10
//!   value and every scrolled position, row offset plus column offset is even
//!   and below 0x2000, and the pixel inside the cell is below its size;
//! * an H-scroll entry is inside the 1 KB table and 4-byte aligned;
//! * the window range: a line the vertical split selects is covered whole,
//!   any other line exactly on the side of the horizontal split that register
//!   0x11 selects. The range is made of whole 16-pixel columns and always
//!   touches a screen edge, so plane A is left in one piece.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/vdp_plane.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const NAMETABLE_BYTES: u16 = 0x2000;

#[derive(Clone, Copy)]
pub struct PlaneSize {
    x_mask: u16,
    y_mask: u16,
    row_shift: u8,
}

/// A row offset from [`PlaneSize::row`] combines with every column offset of
/// the same plane inside the nametable.
pub open spec fn row_fits(row: u16, columns: u16) -> bool {
    row + columns <= 0x2000
}

impl PlaneSize {
    /// The sizes register 0x10 can select.
    pub closed spec fn valid(self) -> bool {
        &&& self.y_mask <= 0x3FF
        &&& {
            ||| self.x_mask == 0x0FF && self.row_shift == 6
            ||| self.x_mask == 0x1FF && self.row_shift == 7
            ||| self.x_mask == 0x0FF && self.row_shift == 0
            ||| self.x_mask == 0x3FF && self.row_shift == 8
        }
    }

    /// Bytes of one nametable row that columns can address.
    pub closed spec fn row_bytes(self) -> u16 {
        ((self.x_mask + 1) / 4) as u16
    }

    pub fn from_register(reg10: u8) -> (r: Self)
        ensures
            r.valid(),
    {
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
        Self { x_mask, y_mask, row_shift }
    }

    pub fn row(self, y: u16, double: bool) -> (r: (u16, u8))
        requires
            self.valid(),
        ensures
            row_fits(r.0, self.row_bytes()),
            r.0 & 0x3Fu16 == 0,
            r.1 < if double {
                16u8
            } else {
                8u8
            },
    {
        let (cell_row, line) = if double {
            let y = y & ((self.y_mask << 1) | 1);
            assert(y & 15u16 < 16) by (bit_vector);
            (y >> 4, (y & 15) as u8)
        } else {
            let y = y & self.y_mask;
            assert(y & 7u16 < 8) by (bit_vector);
            (y >> 3, (y & 7) as u8)
        };
        proof {
            let s = self.row_shift as u16;
            assert(((cell_row << s) & 0x1FC0u16) & 0x3Fu16 == 0) by (bit_vector);
            assert(s == 6 || s == 0 ==> (cell_row << s) & 0x1FC0u16 <= 0x1FC0u16) by (bit_vector);
            assert(s == 7 ==> (cell_row << s) & 0x1FC0u16 <= 0x1F80u16) by (bit_vector);
            assert(s == 8 ==> (cell_row << s) & 0x1FC0u16 <= 0x1F00u16) by (bit_vector);
        }
        ((cell_row << self.row_shift) & 0x1FC0, line)
    }

    pub fn column(self, x: u16) -> (r: (u16, u8))
        requires
            self.valid(),
        ensures
            r.0 + 2 <= self.row_bytes(),
            r.0 & 1u16 == 0,
            r.1 < 8,
    {
        proof {
            let m = self.x_mask;
            assert(x & m <= m) by (bit_vector);
        }
        let x = x & self.x_mask;
        proof {
            assert(((x >> 3u16) << 1u16) & 1u16 == 0) by (bit_vector);
            assert(x & 7u16 < 8) by (bit_vector);
            assert(x <= 0xFFu16 ==> (x >> 3u16) << 1u16 <= 0x3Eu16) by (bit_vector);
            assert(x <= 0x1FFu16 ==> (x >> 3u16) << 1u16 <= 0x7Eu16) by (bit_vector);
            assert(x <= 0x3FFu16 ==> (x >> 3u16) << 1u16 <= 0xFEu16) by (bit_vector);
        }
        ((x >> 3) << 1, (x & 7) as u8)
    }
}

/// The two halves compose: every nametable address of a plane is a whole word
/// inside its 8 KB.
pub fn check_nametable_address(reg10: u8, x: u16, y: u16, double: bool) -> (offset: u16)
    ensures
        offset < NAMETABLE_BYTES,
        offset + 1 < NAMETABLE_BYTES,
{
    let size = PlaneSize::from_register(reg10);
    let (row, _) = size.row(y, double);
    let (column, _) = size.column(x);
    row + column
}

pub fn hscroll_offset(reg0b: u8, line: u16) -> (r: u16)
    ensures
        r <= 0x3FC,
        r & 3u16 == 0,
        // Whole screen, 8 lines repeated, every 8 lines, every line.
        reg0b & 3u8 == 0 ==> r == 0,
        reg0b & 3u8 == 1 ==> r == (line % 8) * 4,
        reg0b & 3u8 == 2 ==> r == (line % 256) / 8 * 32,
        reg0b & 3u8 == 3 ==> r == (line % 256) * 4,
{
    let mask = match reg0b & 0x03 {
        0 => 0x00,
        1 => 0x07,
        2 => 0xF8,
        _ => 0xFF,
    };
    proof {
        assert(reg0b & 3u8 <= 3) by (bit_vector);
        assert(mask <= 0xFFu16 ==> (line & mask) << 2u16 <= 0x3FCu16) by (bit_vector);
        assert(((line & mask) << 2u16) & 3u16 == 0) by (bit_vector);
        assert((line & 0u16) << 2u16 == 0) by (bit_vector);
        assert((line & 7u16) << 2u16 == (line % 8u16) * 4u16) by (bit_vector);
        assert((line & 0xF8u16) << 2u16 == (line % 256u16 / 8u16) * 32u16) by (bit_vector);
        assert((line & 0xFFu16) << 2u16 == (line % 256u16) * 4u16) by (bit_vector);
    }
    (line & mask) << 2
}

/// Whether the window covers pixel `x` of `line`: either split selects it.
pub open spec fn window_covers(reg11: u8, reg12: u8, line: u16, x: int) -> bool {
    let below = reg12 & 0x80u8 != 0;
    let right = reg11 & 0x80u8 != 0;
    let split_line = (reg12 & 0x1Fu8) * 8;
    let split_x = (reg11 & 0x1Fu8) * 16;
    below == (line >= split_line) || right == (x >= split_x)
}

pub fn window_range(reg11: u8, reg12: u8, line: u16, width: u16) -> (r: (u16, u16))
    requires
        width == 256 || width == 320,
    ensures
        r.0 <= r.1 <= width,
        r.0 % 16 == 0 && r.1 % 16 == 0,
        r.0 == 0 || r.1 == width,
        forall|x: int|
            0 <= x < width ==> (#[trigger] window_covers(reg11, reg12, line, x) <==> r.0 <= x < r.1),
{
    assert(reg12 & 0x1Fu8 <= 0x1F && reg11 & 0x1Fu8 <= 0x1F) by (bit_vector);
    let below = reg12 & 0x80 != 0;
    let split_line = (reg12 & 0x1F) as u16 * 8;
    if below == (line >= split_line) {
        return (0, width);
    }
    let split_x = (reg11 & 0x1F) as u16 * 16;
    let split_x = if split_x < width {
        split_x
    } else {
        width
    };
    if reg11 & 0x80 != 0 {
        (split_x, width)
    } else {
        (0, split_x)
    }
}

fn main() {
}

} // verus!
