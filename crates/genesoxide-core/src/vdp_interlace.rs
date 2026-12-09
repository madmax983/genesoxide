//! VDP interlace modes: the per-frame field state, the interlaced V counter,
//! and the double-resolution (interlace mode 2) pattern and sprite geometry.
//!
//! # Hardware model
//!
//! Mode register 4 (register 0x0C) bits 2-1 (LSM1-LSM0) select the scan mode:
//!
//! | LSM1-LSM0 | Mode                                              |
//! |-----------|---------------------------------------------------|
//! | `00`      | no interlace                                      |
//! | `01`      | interlace mode 1: same picture on both fields      |
//! | `10`      | prohibited, behaves as no interlace               |
//! | `11`      | interlace mode 2: double vertical resolution      |
//!
//! The mode is taken once per frame, at the frame boundary. While interlaced,
//! the VDP alternates even and odd fields and reports the current field in
//! status bit 4 (ODD); outside interlace that bit reads 0. Entering interlace
//! starts on an even field.
//!
//! The internal V counter is 9 bits wide. In an interlaced mode the external
//! (HV counter) V byte is built from it as Genesis Plus GX does: in mode 2 the
//! counter is first shifted left one bit, then in both modes bit 0 is replaced
//! by bit 8. Mode 2 therefore reports the low byte rotated left one bit.
//!
//! In interlace mode 2 each cell is 16 lines tall: a pattern is 64 bytes
//! (16 rows of 4 bytes), the pattern name is 10 bits, and vertical flip
//! mirrors 16 rows. A sprite's Y field is 10 bits with a 0x100 offset (a
//! normal sprite's is 9 bits with a 0x80 offset).
//!
//! This follows Genesis Plus GX: `system_frame_gen` (field toggle and status
//! bit at the frame start, `odd_frame = interlaced` when interlace turns on or
//! off), `vdp_hvc_r` (V counter) and `render_bg_m5_im2`, `parse_satb_m5_im2`
//! and `render_obj_m5_im2` (geometry), all in `core/`. One deliberate
//! difference: GPGX only re-reads LSM1 when LSM0 changes, so a direct switch
//! between modes 1 and 2 is missed; here every frame boundary re-reads both
//! bits. See `docs/adr/0006-interlace-field-state.md`.
//!
//! The Verus proof of these functions is `verus/vdp_interlace.rs`. Keep the
//! two in step: change the specs there first, then this code.

use serde::{Deserialize, Serialize};

/// Status register bit 4: the current field is odd (interlaced modes only).
pub const STATUS_ODD: u16 = 0x0010;

/// Scan mode selected by register 0x0C bits 2-1 (LSM1-LSM0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum InterlaceMode {
    /// `00` or the prohibited `10`: progressive scan.
    #[default]
    Off,
    /// `01`: interlace mode 1, normal vertical resolution.
    Normal,
    /// `11`: interlace mode 2, double vertical resolution.
    Double,
}

impl InterlaceMode {
    /// Decodes LSM1-LSM0 from a mode register 4 value.
    #[must_use]
    pub const fn from_mode_register(reg12: u8) -> Self {
        let lsm = (reg12 >> 1) & 0x03;
        if lsm == 0b01 {
            Self::Normal
        } else if lsm == 0b11 {
            Self::Double
        } else {
            Self::Off
        }
    }

    /// Whether this mode alternates fields (mode 1 or mode 2).
    #[must_use]
    pub const fn is_interlaced(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Whether this is interlace mode 2 (double vertical resolution).
    #[must_use]
    pub const fn is_double(self) -> bool {
        matches!(self, Self::Double)
    }
}

/// The scan mode in force for the current frame and the current field.
///
/// Invariant: the field is odd only while interlaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FieldState {
    mode: InterlaceMode,
    odd: bool,
}

impl FieldState {
    /// Power-on state: progressive scan, even field.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            mode: InterlaceMode::Off,
            odd: false,
        }
    }

    /// Rebuilds a field state (save states). An odd field outside interlace
    /// cannot occur, so `odd` is dropped when `mode` is not interlaced.
    #[must_use]
    pub const fn from_parts(mode: InterlaceMode, odd: bool) -> Self {
        Self {
            mode,
            odd: odd && mode.is_interlaced(),
        }
    }

    /// The scan mode taken at the last frame boundary.
    #[must_use]
    pub const fn mode(&self) -> InterlaceMode {
        self.mode
    }

    /// Whether the current field is odd.
    #[must_use]
    pub const fn odd(&self) -> bool {
        self.odd
    }

    /// Starts a frame: takes the scan mode from mode register 4 and advances
    /// the field. Turning interlace on starts on an even field; turning it off
    /// clears the field flag; staying interlaced alternates the field.
    pub const fn start_frame(&mut self, reg12: u8) {
        let next = InterlaceMode::from_mode_register(reg12);
        if next.is_interlaced() != self.mode.is_interlaced() {
            self.odd = next.is_interlaced();
        }
        self.mode = next;
        if next.is_interlaced() {
            self.odd = !self.odd;
        }
    }

    /// The status register bits this state drives: bit 4 (ODD).
    #[must_use]
    pub const fn status_bits(&self) -> u16 {
        if self.odd { STATUS_ODD } else { 0 }
    }

    /// The external V counter byte for the 9-bit internal counter
    /// `v_counter`. Progressive scan reports its low byte. Interlace mode 2
    /// shifts it left one bit first; both interlaced modes then replace bit 0
    /// with bit 8.
    #[must_use]
    pub const fn external_v_counter(&self, v_counter: u16) -> u8 {
        let vc = v_counter & 0x01FF;
        match self.mode {
            InterlaceMode::Off => vc as u8,
            InterlaceMode::Normal => ((vc & 0x00FE) | ((vc >> 8) & 1)) as u8,
            InterlaceMode::Double => {
                let shifted = vc << 1;
                ((shifted & 0x00FE) | ((shifted >> 8) & 1)) as u8
            }
        }
    }
}

/// VRAM byte address of row `row` of pattern `name`, with vertical flip.
///
/// Normally a pattern is 8 rows of 4 bytes and the name is 11 bits; in
/// interlace mode 2 (`double`) it is 16 rows and the name is 10 bits. Row bits
/// above the cell height are ignored. The address is always a 4-byte-aligned
/// row inside the 64 KB VRAM.
#[must_use]
pub const fn pattern_row_address(name: u16, row: u8, vflip: bool, double: bool) -> usize {
    let addr = if double {
        let r = if vflip {
            (row & 0x0F) ^ 0x0F
        } else {
            row & 0x0F
        };
        ((name & 0x03FF) as u32) * 64 + (r as u32) * 4
    } else {
        let r = if vflip {
            (row & 0x07) ^ 0x07
        } else {
            row & 0x07
        };
        ((name & 0x07FF) as u32) * 32 + (r as u32) * 4
    };
    addr as usize
}

/// The row of a sprite drawn on output line `out_y`, or `None` if the sprite
/// does not cover that line.
///
/// `y_field` is SAT word 0 and `height` the sprite height in output lines
/// (8 or 16 per cell). Normally the Y position is 9 bits with an offset of
/// 0x80; in interlace mode 2 (`double`, where `out_y` counts doubled lines)
/// it is 10 bits with an offset of 0x100. A sprite above the screen top is
/// clipped, not wrapped.
#[must_use]
pub const fn sprite_row(out_y: u16, y_field: u16, height: u16, double: bool) -> Option<u16> {
    let (mask, offset) = if double {
        (0x03FF, 0x0100)
    } else {
        (0x01FF, 0x0080)
    };
    let pos = out_y as u32 + offset;
    let top = (y_field & mask) as u32;
    if pos >= top && pos - top < height as u32 {
        Some((pos - top) as u16)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const IM1: u8 = 0x02;
    const IM2: u8 = 0x06;

    #[test]
    fn decodes_lsm_bits() {
        assert_eq!(InterlaceMode::from_mode_register(0x00), InterlaceMode::Off);
        assert_eq!(
            InterlaceMode::from_mode_register(0x02),
            InterlaceMode::Normal
        );
        // `10` is prohibited and behaves as progressive scan.
        assert_eq!(InterlaceMode::from_mode_register(0x04), InterlaceMode::Off);
        assert_eq!(
            InterlaceMode::from_mode_register(0x06),
            InterlaceMode::Double
        );
        // Other register bits (RS0/RS1, S/TE) are ignored.
        assert_eq!(
            InterlaceMode::from_mode_register(0x8F),
            InterlaceMode::Double
        );
        assert_eq!(InterlaceMode::from_mode_register(0x81), InterlaceMode::Off);
    }

    #[test]
    fn entering_interlace_starts_on_even_field_then_alternates() {
        let mut f = FieldState::new();
        f.start_frame(IM1);
        assert_eq!(f.mode(), InterlaceMode::Normal);
        assert!(!f.odd(), "first interlaced field is even");
        assert_eq!(f.status_bits(), 0);
        f.start_frame(IM1);
        assert!(f.odd());
        assert_eq!(f.status_bits(), STATUS_ODD);
        f.start_frame(IM1);
        assert!(!f.odd());
    }

    #[test]
    fn leaving_interlace_clears_field_flag() {
        let mut f = FieldState::new();
        f.start_frame(IM2);
        f.start_frame(IM2);
        assert!(f.odd());
        f.start_frame(0x00);
        assert_eq!(f.mode(), InterlaceMode::Off);
        assert!(!f.odd());
        assert_eq!(f.status_bits(), 0);
        // Progressive scan never toggles the field.
        f.start_frame(0x00);
        assert!(!f.odd());
    }

    #[test]
    fn switching_between_interlace_modes_keeps_alternating() {
        // Regression for the GPGX shortcut: a direct mode 1 -> mode 2 switch
        // must still take effect and must not restart the field sequence.
        let mut f = FieldState::new();
        f.start_frame(IM1);
        assert!(!f.odd());
        f.start_frame(IM2);
        assert_eq!(f.mode(), InterlaceMode::Double);
        assert!(f.odd());
    }

    #[test]
    fn from_parts_drops_odd_field_outside_interlace() {
        assert!(!FieldState::from_parts(InterlaceMode::Off, true).odd());
        assert!(FieldState::from_parts(InterlaceMode::Normal, true).odd());
    }

    #[test]
    fn external_v_counter_progressive_is_low_byte() {
        let f = FieldState::new();
        assert_eq!(f.external_v_counter(0x0EA), 0xEA);
        assert_eq!(f.external_v_counter(0x1E5), 0xE5);
    }

    #[test]
    fn external_v_counter_mode1_replaces_bit0_with_bit8() {
        let f = FieldState::from_parts(InterlaceMode::Normal, false);
        // Active display (bit 8 clear): bit 0 reads 0.
        assert_eq!(f.external_v_counter(0x001), 0x00);
        assert_eq!(f.external_v_counter(0x0EA), 0xEA);
        // NTSC after the jump (0x1E5..0x1FF, bit 8 set): bit 0 reads 1.
        assert_eq!(f.external_v_counter(0x1E5), 0xE5);
        assert_eq!(f.external_v_counter(0x1E6), 0xE7);
    }

    #[test]
    fn external_v_counter_mode2_rotates_low_byte() {
        let f = FieldState::from_parts(InterlaceMode::Double, true);
        // The field flag does not reach the counter: GPGX `vdp_hvc_r`.
        assert_eq!(f.external_v_counter(0x000), 0x00);
        assert_eq!(f.external_v_counter(0x001), 0x02);
        assert_eq!(f.external_v_counter(0x080), 0x01);
        assert_eq!(f.external_v_counter(0x0EA), 0xD5);
        assert_eq!(f.external_v_counter(0x1E5), 0xCB);
    }

    #[test]
    fn pattern_rows_normal_and_double() {
        assert_eq!(pattern_row_address(1, 0, false, false), 32);
        assert_eq!(pattern_row_address(1, 7, false, false), 32 + 28);
        assert_eq!(pattern_row_address(1, 0, true, false), 32 + 28);
        assert_eq!(pattern_row_address(1, 0, false, true), 64);
        assert_eq!(pattern_row_address(1, 15, false, true), 64 + 60);
        assert_eq!(pattern_row_address(1, 0, true, true), 64 + 60);
        // Mode 2 names are 10 bits: name 0x400 aliases name 0.
        assert_eq!(pattern_row_address(0x400, 3, false, true), 12);
        assert_eq!(pattern_row_address(0x7FF, 7, false, false), 0xFFFC);
    }

    #[test]
    fn sprite_rows_normal() {
        // Y = 0x80 is screen line 0.
        assert_eq!(sprite_row(0, 0x80, 8, false), Some(0));
        assert_eq!(sprite_row(7, 0x80, 8, false), Some(7));
        assert_eq!(sprite_row(8, 0x80, 8, false), None);
        // A sprite straddling the top edge shows its lower rows.
        assert_eq!(sprite_row(0, 0x78, 16, false), Some(8));
        // Y is 9 bits: bit 9 is ignored.
        assert_eq!(sprite_row(0, 0x280, 8, false), Some(0));
    }

    #[test]
    fn sprite_rows_double() {
        // Y = 0x100 is doubled line 0; each cell spans 16 lines.
        assert_eq!(sprite_row(0, 0x100, 16, true), Some(0));
        assert_eq!(sprite_row(15, 0x100, 16, true), Some(15));
        assert_eq!(sprite_row(16, 0x100, 16, true), None);
        // Y is 10 bits.
        assert_eq!(sprite_row(0, 0x500, 16, true), Some(0));
    }

    fn reg12() -> impl Strategy<Value = u8> {
        any::<u8>()
    }

    proptest! {
        /// The field is odd only while interlaced, on every path.
        #[test]
        fn odd_only_while_interlaced(regs in proptest::collection::vec(reg12(), 1..64)) {
            let mut f = FieldState::new();
            for r in regs {
                f.start_frame(r);
                prop_assert_eq!(f.mode(), InterlaceMode::from_mode_register(r));
                prop_assert!(!f.odd() || f.mode().is_interlaced());
                prop_assert_eq!(f.status_bits() != 0, f.odd());
            }
        }

        /// Two interlaced frames in a row show opposite fields.
        #[test]
        fn interlaced_fields_alternate(start in reg12(), a in reg12(), b in reg12()) {
            let a = a | 0x02;
            let b = b | 0x02;
            let mut f = FieldState::new();
            f.start_frame(start);
            f.start_frame(a);
            let first = f.odd();
            f.start_frame(b);
            prop_assert_ne!(first, f.odd());
        }

        /// External V counter: progressive is the low byte, mode 1 keeps bits
        /// 7-1, mode 2 is the low byte rotated left; the result depends only
        /// on the 9 counter bits.
        #[test]
        fn external_v_counter_shape(vc in any::<u16>(), odd in any::<bool>()) {
            let v = vc & 0x1FF;
            let off = FieldState::from_parts(InterlaceMode::Off, odd);
            let im1 = FieldState::from_parts(InterlaceMode::Normal, odd);
            let im2 = FieldState::from_parts(InterlaceMode::Double, odd);
            prop_assert_eq!(off.external_v_counter(vc), v as u8);
            prop_assert_eq!(im1.external_v_counter(vc) & 0xFE, (v as u8) & 0xFE);
            prop_assert_eq!(im1.external_v_counter(vc) & 1, (v >> 8) as u8);
            prop_assert_eq!(im2.external_v_counter(vc), (v as u8).rotate_left(1));
        }

        /// Pattern rows stay 4-byte aligned inside VRAM; vertical flip mirrors
        /// the row within the cell and undoes itself.
        #[test]
        fn pattern_row_bounds(name in any::<u16>(), row in any::<u8>(), double in any::<bool>()) {
            let a = pattern_row_address(name, row, false, double);
            let f = pattern_row_address(name, row, true, double);
            prop_assert!(a < 0x1_0000 && f < 0x1_0000);
            prop_assert_eq!(a % 4, 0);
            let cell = if double { 64 } else { 32 };
            prop_assert_eq!(a / cell, f / cell);
            prop_assert_eq!((a % cell) + (f % cell), cell - 4);
            let last = if double { 15 } else { 7 };
            let flipped_row = last - (row & last);
            prop_assert_eq!(pattern_row_address(name, flipped_row, true, double), a);
        }

        /// A sprite covers exactly `height` consecutive output lines, rows
        /// 0..height in order.
        #[test]
        fn sprite_covers_height_lines(y in any::<u16>(), cells in 1u16..=4, double in any::<bool>()) {
            let height = cells * if double { 16 } else { 8 };
            let lines = if double { 480u16 } else { 240 };
            let mut covered = Vec::new();
            for out_y in 0..lines {
                if let Some(row) = sprite_row(out_y, y, height, double) {
                    covered.push((out_y, row));
                }
            }
            prop_assert!(covered.len() <= usize::from(height));
            for w in covered.windows(2) {
                prop_assert_eq!(w[1].0, w[0].0 + 1);
                prop_assert_eq!(w[1].1, w[0].1 + 1);
            }
            if let Some(&(_, row)) = covered.last() {
                prop_assert!(row < height);
            }
        }
    }
}
