//! Verus specification and proof of the VDP interlace modes.
//!
//! This file mirrors `crates/genesoxide-core/src/vdp_interlace.rs` (same
//! types, same code) so its executable functions are checked against the
//! specs below. It proves:
//!
//! * LSM1-LSM0 decode: `01` is interlace mode 1, `11` mode 2, `00` and the
//!   prohibited `10` are progressive scan, and no other bit matters;
//! * the field-state invariant: the field is odd only while interlaced, so
//!   status bit 4 is never set in progressive scan;
//! * the frame-boundary transition: it always takes the register's mode;
//!   turning interlace on starts on an even field; turning it off clears the
//!   flag; staying interlaced (in either mode) alternates the field, so two
//!   interlaced frames in a row always show opposite fields;
//! * the external V counter: progressive scan is the counter's low byte;
//!   mode 1 keeps bits 7-1 and shows bit 8 in bit 0; mode 2 is the low byte
//!   rotated left one bit; the field flag never reaches it;
//! * pattern rows: the address is inside the 64 KB VRAM and equals
//!   name * 32 + row * 4 (11-bit name, 8 rows) or, in mode 2,
//!   name * 64 + row * 4 (10-bit name, 16 rows), where vertical flip mirrors
//!   the row inside the cell and undoes itself; the address is 4-byte
//!   aligned, so the renderer's whole-row read (`r..r + 4`) stays in VRAM;
//! * sprite rows: a sprite covers output line `out_y` exactly when the line,
//!   offset by 0x80 (0x100 in mode 2), is within `height` lines below its
//!   9-bit (10-bit) Y; the row returned is that distance (so below `height`).
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/vdp_interlace.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const STATUS_ODD: u16 = 0x0010;

#[derive(Clone, Copy)]
pub enum InterlaceMode {
    Off,
    Normal,
    Double,
}

// ── Specs, in the hardware's own terms ───────────────────────────────────────
/// LSM1-LSM0 of a mode register 4 value.
pub open spec fn lsm(reg12: u8) -> u8 {
    (reg12 >> 1u8) & 0x03u8
}

pub open spec fn mode_spec(reg12: u8) -> InterlaceMode {
    if lsm(reg12) == 1 {
        InterlaceMode::Normal
    } else if lsm(reg12) == 3 {
        InterlaceMode::Double
    } else {
        InterlaceMode::Off
    }
}

pub open spec fn interlaced(m: InterlaceMode) -> bool {
    m != InterlaceMode::Off
}

/// Mode 1 keeps bits 7-1 and shows bit 8 in bit 0.
pub open spec fn v_mode1(v: u16) -> u8 {
    ((v & 0x00FEu16) | ((v >> 8u16) & 1u16)) as u8
}

/// Mode 2 shifts first, then shows (the new) bit 8 in bit 0.
pub open spec fn v_mode2(v: u16) -> u8 {
    (((v << 1u16) & 0x00FEu16) | (((v << 1u16) >> 8u16) & 1u16)) as u8
}

pub open spec fn v_spec(m: InterlaceMode, v_counter: u16) -> u8 {
    let vc = v_counter & 0x01FFu16;
    match m {
        InterlaceMode::Off => vc as u8,
        InterlaceMode::Normal => v_mode1(vc),
        InterlaceMode::Double => v_mode2(vc),
    }
}

// ── Bit-level lemmas ─────────────────────────────────────────────────────────
/// The decode looks at bits 2-1 only.
pub proof fn lemma_lsm_bits(reg12: u8)
    ensures
        lsm(reg12) <= 3,
        lsm(reg12) == lsm(reg12 & 0x06u8),
        (lsm(reg12) & 1 == 1) <==> (reg12 & 0x02u8 != 0),
        (lsm(reg12) == 3) <==> (reg12 & 0x06u8 == 0x06u8),
{
    assert(((reg12 >> 1u8) & 0x03u8) <= 3) by (bit_vector);
    assert(((reg12 >> 1u8) & 0x03u8) == (((reg12 & 0x06u8) >> 1u8) & 0x03u8)) by (bit_vector);
    assert(((((reg12 >> 1u8) & 0x03u8) & 1u8) == 1u8) <==> (reg12 & 0x02u8 != 0)) by (bit_vector);
    assert((((reg12 >> 1u8) & 0x03u8) == 3u8) <==> (reg12 & 0x06u8 == 0x06u8)) by (bit_vector);
}

/// Interlaced exactly when LSM0 (register 0x0C bit 1) is set.
pub proof fn lemma_interlaced_iff_lsm0(reg12: u8)
    ensures
        interlaced(mode_spec(reg12)) <==> (reg12 & 0x02u8 != 0),
        (mode_spec(reg12) == InterlaceMode::Double) <==> (reg12 & 0x06u8 == 0x06u8),
{
    lemma_lsm_bits(reg12);
    let l = lsm(reg12);
    assert((l & 1u8 == 1u8) <==> (l == 1u8 || l == 3u8)) by (bit_vector)
        requires
            l <= 3u8,
    ;
}

/// External V counter shapes.
pub proof fn lemma_v_counter(v: u16)
    ensures
        v_mode1(v & 0x01FFu16) & 0xFEu8 == (v as u8) & 0xFEu8,
        v_mode1(v & 0x01FFu16) & 1u8 == (((v & 0x01FFu16) >> 8u16) as u8),
        v_mode2(v & 0x01FFu16) == (((v as u8) << 1u8) | ((v as u8) >> 7u8)),
        (v_spec(InterlaceMode::Off, v)) == v as u8,
{
    let vc = v & 0x01FFu16;
    assert(((((vc & 0x00FEu16) | ((vc >> 8u16) & 1u16)) as u8) & 0xFEu8) == (v as u8) & 0xFEu8)
        by (bit_vector)
        requires
            vc == v & 0x01FFu16,
    ;
    assert(((((vc & 0x00FEu16) | ((vc >> 8u16) & 1u16)) as u8) & 1u8) == ((vc >> 8u16) as u8))
        by (bit_vector)
        requires
            vc == v & 0x01FFu16,
    ;
    assert(((((vc << 1u16) & 0x00FEu16) | (((vc << 1u16) >> 8u16) & 1u16)) as u8) == (((v as u8)
        << 1u8) | ((v as u8) >> 7u8))) by (bit_vector)
        requires
            vc == v & 0x01FFu16,
    ;
    assert(((v & 0x01FFu16) as u8) == v as u8) by (bit_vector);
}

// ── Mode decode ──────────────────────────────────────────────────────────────
impl InterlaceMode {
    pub fn from_mode_register(reg12: u8) -> (r: Self)
        ensures
            r == mode_spec(reg12),
    {
        let lsm = (reg12 >> 1) & 0x03;
        if lsm == 1 {
            InterlaceMode::Normal
        } else if lsm == 3 {
            InterlaceMode::Double
        } else {
            InterlaceMode::Off
        }
    }

    pub fn is_interlaced(self) -> (r: bool)
        ensures
            r == interlaced(self),
    {
        match self {
            InterlaceMode::Off => false,
            _ => true,
        }
    }

    pub fn is_double(self) -> (r: bool)
        ensures
            r == (self == InterlaceMode::Double),
    {
        match self {
            InterlaceMode::Double => true,
            _ => false,
        }
    }
}

// ── Field state ──────────────────────────────────────────────────────────────
#[derive(Clone, Copy)]
pub struct FieldState {
    pub mode: InterlaceMode,
    pub odd: bool,
}

impl FieldState {
    /// The field is odd only while interlaced.
    pub open spec fn wf(self) -> bool {
        self.odd ==> interlaced(self.mode)
    }

    pub fn new() -> (r: Self)
        ensures
            r.wf(),
            r.mode == InterlaceMode::Off,
            !r.odd,
    {
        FieldState { mode: InterlaceMode::Off, odd: false }
    }

    pub fn from_parts(mode: InterlaceMode, odd: bool) -> (r: Self)
        ensures
            r.wf(),
            r.mode == mode,
            r.odd == (odd && interlaced(mode)),
    {
        FieldState { mode, odd: odd && mode.is_interlaced() }
    }

    pub fn mode(&self) -> (r: InterlaceMode)
        ensures
            r == self.mode,
    {
        self.mode
    }

    pub fn odd(&self) -> (r: bool)
        ensures
            r == self.odd,
    {
        self.odd
    }

    pub fn start_frame(&mut self, reg12: u8)
        requires
            old(self).wf(),
        ensures
            final(self).wf(),
            final(self).mode == mode_spec(reg12),
            // Turning interlace on starts on an even field.
            !interlaced(old(self).mode) && interlaced(final(self).mode) ==> !final(self).odd,
            // Progressive scan never shows an odd field.
            !interlaced(final(self).mode) ==> !final(self).odd,
            // Staying interlaced, in either mode, alternates the field.
            interlaced(old(self).mode) && interlaced(final(self).mode) ==> final(self).odd
                == !old(self).odd,
    {
        let next = InterlaceMode::from_mode_register(reg12);
        if next.is_interlaced() != self.mode.is_interlaced() {
            self.odd = next.is_interlaced();
        }
        self.mode = next;
        if next.is_interlaced() {
            self.odd = !self.odd;
        }
    }

    pub fn status_bits(&self) -> (r: u16)
        requires
            self.wf(),
        ensures
            r == (if self.odd {
                STATUS_ODD
            } else {
                0u16
            }),
            r != 0 ==> interlaced(self.mode),
    {
        if self.odd {
            STATUS_ODD
        } else {
            0
        }
    }

    pub fn external_v_counter(&self, v_counter: u16) -> (r: u8)
        ensures
            r == v_spec(self.mode, v_counter),
            // The field flag never reaches the counter.
            r == v_spec(self.mode, v_counter & 0x01FFu16),
    {
        proof {
            assert((v_counter & 0x01FFu16) & 0x01FFu16 == v_counter & 0x01FFu16) by (bit_vector);
        }
        let vc = v_counter & 0x01FF;
        match self.mode {
            InterlaceMode::Off => vc as u8,
            InterlaceMode::Normal => ((vc & 0x00FE) | ((vc >> 8) & 1)) as u8,
            InterlaceMode::Double => {
                let shifted = vc << 1;
                ((shifted & 0x00FE) | ((shifted >> 8) & 1)) as u8
            },
        }
    }
}

// ── Pattern and sprite geometry ──────────────────────────────────────────────
/// The row actually fetched: `row` inside the cell, mirrored by vertical flip.
pub open spec fn flip_row(row: u8, last: u8, vflip: bool) -> u8 {
    if vflip {
        (row & last) ^ last
    } else {
        row & last
    }
}

/// A pattern-row address `n * 64 + k * 4` or `n * 32 + k * 4` is a multiple
/// of 4.
pub proof fn lemma_row_offset_aligned(n: int, k: int)
    requires
        0 <= n,
        0 <= k,
    ensures
        (n * 64 + k * 4) % 4 == 0,
        (n * 32 + k * 4) % 4 == 0,
{
    assert(n * 64 + k * 4 == (n * 16 + k) * 4) by (nonlinear_arith);
    assert(n * 32 + k * 4 == (n * 8 + k) * 4) by (nonlinear_arith);
    assert(((n * 16 + k) * 4) % 4 == 0) by (nonlinear_arith)
        requires n * 16 + k >= 0;
    assert(((n * 8 + k) * 4) % 4 == 0) by (nonlinear_arith)
        requires n * 8 + k >= 0;
}

pub fn pattern_row_address(name: u16, row: u8, vflip: bool, double: bool) -> (r: usize)
    ensures
        r < 0x10000,
        r % 4 == 0,
        r + 3 < 0x10000,
        double ==> r == (name & 0x03FFu16) as int * 64 + flip_row(row, 15u8, vflip) as int * 4,
        !double ==> r == (name & 0x07FFu16) as int * 32 + flip_row(row, 7u8, vflip) as int * 4,
{
    proof {
        assert(name & 0x03FFu16 <= 0x03FFu16) by (bit_vector);
        assert(name & 0x07FFu16 <= 0x07FFu16) by (bit_vector);
        assert(row & 0x0Fu8 <= 15u8) by (bit_vector);
        assert((row & 0x0Fu8) ^ 0x0Fu8 <= 15u8) by (bit_vector);
        assert(row & 0x07u8 <= 7u8) by (bit_vector);
        assert((row & 0x07u8) ^ 0x07u8 <= 7u8) by (bit_vector);
        lemma_row_offset_aligned((name & 0x03FFu16) as int, flip_row(row, 15u8, vflip) as int);
        lemma_row_offset_aligned((name & 0x07FFu16) as int, flip_row(row, 7u8, vflip) as int);
    }
    let addr: u32 = if double {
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

/// Vertical flip mirrors the row inside the cell: the fetched row and the
/// unflipped row are complementary bit patterns of the cell's last row, and
/// flipping twice gives the row back.
pub proof fn lemma_flip_mirrors(row: u8, last: u8)
    requires
        last == 7u8 || last == 15u8,
    ensures
        flip_row(row, last, false) <= last,
        flip_row(row, last, true) <= last,
        flip_row(row, last, true) & flip_row(row, last, false) == 0,
        flip_row(row, last, true) | flip_row(row, last, false) == last,
        flip_row(flip_row(row, last, true), last, true) == flip_row(row, last, false),
{
    assert((row & last) <= last) by (bit_vector)
        requires
            last == 7u8 || last == 15u8,
    ;
    assert(((row & last) ^ last) <= last) by (bit_vector)
        requires
            last == 7u8 || last == 15u8,
    ;
    assert((((row & last) ^ last) & (row & last)) == 0u8) by (bit_vector);
    assert((((row & last) ^ last) | (row & last)) == last) by (bit_vector);
    assert(((((row & last) ^ last) & last) ^ last) == (row & last)) by (bit_vector);
}

pub open spec fn sprite_mask(double: bool) -> u16 {
    if double {
        0x03FFu16
    } else {
        0x01FFu16
    }
}

pub open spec fn sprite_offset(double: bool) -> int {
    if double {
        0x100
    } else {
        0x80
    }
}

pub fn sprite_row(out_y: u16, y_field: u16, height: u16, double: bool) -> (r: Option<u16>)
    ensures
        ({
            let pos = out_y as int + sprite_offset(double);
            let top = (y_field & sprite_mask(double)) as int;
            &&& (pos >= top && pos - top < height as int) ==> r == Some((pos - top) as u16)
            &&& !(pos >= top && pos - top < height as int) ==> r == Option::<u16>::None
        }),
{
    let (mask, offset): (u16, u32) = if double {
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

fn main() {
}

} // verus!
