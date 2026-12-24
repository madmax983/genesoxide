//! Verus specification and proof of the sprite table address and the pixel
//! budget of a line.
//!
//! This file mirrors parts of `crates/genesoxide-core/src/vdp_sprite.rs`
//! (`table_base`, `SpriteCache::write` and `LineBudget`, same code) so its
//! executable functions are checked against the specs below. It proves:
//!
//! * the table is aligned to its own size and lies inside VRAM, and the cache
//!   copy is written only for addresses inside it, at the matching offset;
//! * the budget (the spine): over a whole line the cells drawn never take more
//!   pixels than the line has, however the sprites are placed or masked, and a
//!   sprite that fits is drawn whole unless it is masked;
//! * masking: once an X = 0 sprite masks the line, nothing more is drawn; it
//!   masks only if a sprite with X > 0 came first or the line before ran out;
//! * a line hands masking on to the next one only when its budget ran out.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/vdp_sprite.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const CACHE_SIZE: usize = 0x400;

// ── Table address ────────────────────────────────────────────────────────────
pub fn table_base(reg5: u8, h40: bool) -> (r: (u16, u16))
    ensures
        r.1 == if h40 {
            0x400u16
        } else {
            0x200u16
        },
        r.0 & ((r.1 - 1) as u16) == 0,
        r.0 + r.1 <= 0x10000,
{
    let block: u16 = if h40 {
        0x400
    } else {
        0x200
    };
    assert((((reg5 & 0x7Fu8) as u16) << 9u16 & !(0x3FFu16)) & 0x3FFu16 == 0 && ((reg5
        & 0x7Fu8) as u16) << 9u16 & !(0x3FFu16) <= 0xFC00u16) by (bit_vector);
    assert((((reg5 & 0x7Fu8) as u16) << 9u16 & !(0x1FFu16)) & 0x1FFu16 == 0 && ((reg5
        & 0x7Fu8) as u16) << 9u16 & !(0x1FFu16) <= 0xFE00u16) by (bit_vector);
    ((((reg5 & 0x7F) as u16) << 9) & !(block - 1), block)
}

/// What [`table_base`] returns.
pub open spec fn valid_table(base: u16, block: u16) -> bool {
    (block == 0x400 || block == 0x200) && base & ((block - 1) as u16) == 0
}

pub struct SpriteCache {
    pub bytes: [u8; CACHE_SIZE],
}

impl SpriteCache {
    pub fn write(&mut self, table: (u16, u16), addr: u16, value: u8)
        requires
            valid_table(table.0, table.1),
        ensures
            final(self).bytes@ == if table.0 <= addr < table.0 + table.1 {
                old(self).bytes@.update(addr - table.0, value)
            } else {
                old(self).bytes@
            },
    {
        let (base, block) = table;
        proof {
            assert(base & 0x3FFu16 == 0 ==> (addr & !0x3FFu16 == base <==> base <= addr && addr - base
                < 0x400) && (addr & !0x3FFu16 == base ==> addr & 0x3FFu16 == addr - base))
                by (bit_vector);
            assert(base & 0x1FFu16 == 0 ==> (addr & !0x1FFu16 == base <==> base <= addr && addr - base
                < 0x200) && (addr & !0x1FFu16 == base ==> addr & 0x1FFu16 == addr - base))
                by (bit_vector);
        }
        if addr & !(block - 1) == base {
            self.bytes[(addr & (block - 1)) as usize] = value;
        }
    }
}

// ── Pixel budget ─────────────────────────────────────────────────────────────
#[derive(Clone, Copy)]
pub struct LineBudget {
    pub used: u16,
    pub max: u16,
    pub armed: bool,
    pub masked: bool,
}

/// `ceil(a / 8)`, as `u16::div_ceil(8)` computes it.
#[verifier::external_body]
fn div_ceil_8(a: u16) -> (r: u16)
    ensures
        r == (a + 7) / 8,
{
    a.div_ceil(8)
}

impl LineBudget {
    /// Holds between sprites: at most one sprite overshoots the budget.
    pub open spec fn valid(self) -> bool {
        &&& self.max == 256 || self.max == 320 || self.max == 128
        &&& self.used % 8 == 0
        &&& self.used < self.max + 32
        &&& self.masked ==> self.armed
    }

    pub open spec fn is_spent(self) -> bool {
        self.used >= self.max
    }

    pub fn new(max: u16, carried: bool) -> (r: Self)
        requires
            max == 256 || max == 320 || max == 128,
        ensures
            r.valid(),
            r.used == 0 && r.max == max && r.armed == carried && !r.masked,
    {
        Self { used: 0, max, armed: carried, masked: false }
    }

    pub fn spent(&self) -> (r: bool)
        ensures
            r == self.is_spent(),
    {
        self.used >= self.max
    }

    pub fn take(&mut self, x: u16, cells: u16) -> (drawn: u16)
        requires
            old(self).valid(),
            !old(self).is_spent(),
            1 <= cells <= 4,
        ensures
            final(self).valid(),
            final(self).max == old(self).max,
            final(self).used == old(self).used + cells * 8,
            final(self).masked == (old(self).masked || x == 0 && old(self).armed),
            final(self).armed == (old(self).armed || x != 0),
            drawn <= cells,
            // What is drawn fits in what was left.
            old(self).used + drawn * 8 <= old(self).max,
            // It is everything that fits, unless masked.
            final(self).masked ==> drawn == 0,
            !final(self).masked && old(self).used + cells * 8 <= old(self).max ==> drawn == cells,
            !final(self).masked && drawn < cells ==> old(self).used + (drawn + 1) * 8 > old(
                self,
            ).max,
    {
        if x != 0 {
            self.armed = true;
        } else if self.armed {
            self.masked = true;
        }
        self.used += cells * 8;
        if self.masked {
            0
        } else if self.used > self.max {
            cells - div_ceil_8(self.used - self.max)
        } else {
            cells
        }
    }

    pub fn finish(&self, width: u16) -> (r: bool)
        ensures
            r ==> self.is_spent(),
            r == (self.is_spent() && self.used >= width),
    {
        self.spent() && self.used >= width
    }
}

/// A sprite as the budget sees it.
pub struct Taken {
    pub x: u16,
    pub cells: u16,
}

/// The spine: drawing any list of sprites, stopping when the budget is spent
/// as the renderer does, draws at most `max` pixels.
pub fn check_line(max: u16, carried: bool, sprites: &Vec<Taken>) -> (pixels: u32)
    requires
        max == 256 || max == 320 || max == 128,
        forall|i: int| 0 <= i < sprites.len() ==> 1 <= #[trigger] sprites[i].cells <= 4,
    ensures
        pixels <= max,
{
    let mut budget = LineBudget::new(max, carried);
    let mut pixels: u32 = 0;
    let mut i = 0;
    while i < sprites.len() && !budget.spent()
        invariant
            budget.valid(),
            budget.max == max,
            pixels <= budget.used,
            pixels <= max,
            forall|i: int| 0 <= i < sprites.len() ==> 1 <= #[trigger] sprites[i].cells <= 4,
        decreases sprites.len() - i,
    {
        let drawn = budget.take(sprites[i].x, sprites[i].cells);
        pixels += drawn as u32 * 8;
        i += 1;
    }
    pixels
}

fn main() {
}

} // verus!
