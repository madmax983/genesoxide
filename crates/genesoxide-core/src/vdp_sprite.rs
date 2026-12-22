//! Sprite table walk: which sprites are on a line, in what order, and how
//! many of their pixels the VDP has time to draw.
//!
//! # Two-line pipeline
//!
//! While the VDP draws line `n` it walks the sprite list for line `n + 1`
//! ([`parse_line`]). The Y position, size and link of each sprite come from a
//! copy of the table inside the VDP ([`SpriteCache`]), which VRAM writes to the
//! table update but a change of the table address does not. The pattern name,
//! flags and X position are read from VRAM. The walk stops at link 0, at a
//! link past the table, after 80 (H40) or 64 (H32) entries, or when it finds
//! more than 20 or 16 sprites on the line, which sets the overflow flag.
//!
//! On line `n + 1` the found sprites are drawn in order ([`LineBudget`]):
//!
//! * Each sprite uses up its full width of a 320 or 256 pixel budget, on
//!   screen or not. The sprite that reaches the budget is cut to whole cells
//!   that fit, and the rest are dropped.
//! * A sprite with X = 0 hides every sprite after it, itself included, if a
//!   sprite with X > 0 came before it on the line, or if the line before ran
//!   out of its pixel budget. Hidden sprites still use the budget.
//!
//! This follows Genesis Plus GX (`core/vdp_render.c`: `parse_satb_m5`,
//! `render_obj_m5`). The Verus proof of the budget is
//! `verus/vdp_sprite.rs`. Keep the two in step: change the specs there first,
//! then this code.

use serde::{Deserialize, Serialize};

use crate::vdp::VRAM_SIZE;
use crate::vdp_interlace;

/// Bytes of the VDP's internal sprite table copy.
pub const CACHE_SIZE: usize = 0x400;

/// Most sprites on one line (H40).
pub const MAX_LINE_SPRITES: usize = 20;

/// The sprite table address and the size of its aligned block: 1 KB in H40
/// (register 5 bit 0 is ignored), 512 bytes in H32.
#[inline]
#[must_use]
pub const fn table_base(reg5: u8, h40: bool) -> (u16, u16) {
    let block = if h40 { 0x400 } else { 0x200 };
    (((reg5 & 0x7F) as u16) << 9 & !(block - 1), block)
}

/// The VDP's internal copy of the sprite table.
///
/// The walk reads Y, size and link from here. It keeps its contents when
/// register 5 moves the table, so a table written elsewhere has no effect on
/// those fields until VRAM writes reach it at the new address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpriteCache {
    bytes: [u8; CACHE_SIZE],
}

impl SpriteCache {
    /// An all-zero cache (power-on).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: [0; CACHE_SIZE],
        }
    }

    /// The cached bytes, for save states.
    #[must_use]
    pub const fn bytes(&self) -> &[u8; CACHE_SIZE] {
        &self.bytes
    }

    /// Replaces the contents. `bytes` shorter than the cache (a save state
    /// from before the cache existed stores none) fills only its start.
    pub fn load(&mut self, bytes: &[u8]) {
        self.bytes = [0; CACHE_SIZE];
        for (dst, &src) in self.bytes.iter_mut().zip(bytes) {
            *dst = src;
        }
    }

    /// Records the byte written at VRAM address `addr` if it is in the table
    /// at `base` (see [`table_base`]).
    #[inline]
    pub const fn write(&mut self, (base, block): (u16, u16), addr: u16, value: u8) {
        if addr & !(block - 1) == base {
            self.bytes[(addr & (block - 1)) as usize] = value;
        }
    }

    const fn word(&self, addr: usize) -> u16 {
        u16::from_be_bytes([
            self.bytes[addr & (CACHE_SIZE - 1)],
            self.bytes[(addr + 1) & (CACHE_SIZE - 1)],
        ])
    }
}

impl Default for SpriteCache {
    fn default() -> Self {
        Self::new()
    }
}

/// One sprite found on a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LineSprite {
    /// Table word 2: priority, palette, flips and pattern name.
    pub attr: u16,
    /// X position field (9 bits; screen X plus 128).
    pub x: u16,
    /// Row of the sprite on this line, before vertical flip.
    pub row: u8,
    /// Size bits: width in cells minus one in bits 3-2, height in bits 1-0.
    pub size: u8,
}

impl LineSprite {
    /// Width in cells (1-4).
    #[must_use]
    pub const fn width_cells(&self) -> u16 {
        ((self.size >> 2) & 3) as u16 + 1
    }

    /// Height in cells (1-4).
    #[must_use]
    pub const fn height_cells(&self) -> u8 {
        (self.size & 3) + 1
    }
}

/// The sprites found on one line, in link order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SpriteLine {
    sprites: [LineSprite; MAX_LINE_SPRITES],
    count: u8,
}

impl SpriteLine {
    /// A line without sprites.
    pub const EMPTY: Self = Self {
        sprites: [LineSprite {
            attr: 0,
            x: 0,
            row: 0,
            size: 0,
        }; MAX_LINE_SPRITES],
        count: 0,
    };

    /// The sprites, first in link order first.
    #[must_use]
    pub fn sprites(&self) -> &[LineSprite] {
        &self.sprites[..usize::from(self.count).min(MAX_LINE_SPRITES)]
    }
}

/// Inputs of a sprite table walk.
#[derive(Debug, Clone, Copy)]
pub struct Walk {
    /// Output line to find sprites for (doubled in interlace mode 2).
    pub out_y: u16,
    /// Interlace mode 2 geometry.
    pub double: bool,
    /// Table address ([`table_base`]).
    pub base: u16,
    /// Table entries the VDP has time to look at on this line.
    pub max_entries: u16,
    /// Entries in the table; a link at or past this ends the walk.
    pub table_entries: u16,
    /// Sprites that fit on one line.
    pub max_sprites: u8,
}

/// Walks the sprite list for one line. Returns the sprites found and whether
/// there were more than `max_sprites` (the overflow flag).
#[must_use]
pub fn parse_line(cache: &SpriteCache, vram: &[u8; VRAM_SIZE], walk: Walk) -> (SpriteLine, bool) {
    let mut line = SpriteLine::EMPTY;
    let cell = if walk.double { 16 } else { 8 };
    let mut entry = 0u16;
    for _ in 0..walk.max_entries {
        let offset = usize::from(entry) * 8;
        let size_link = cache.word(offset + 2);
        let size = (size_link >> 8) as u8 & 0x0F;
        let height = (u16::from(size & 3) + 1) * cell;
        if let Some(row) =
            vdp_interlace::sprite_row(walk.out_y, cache.word(offset), height, walk.double)
        {
            if line.count >= walk.max_sprites {
                return (line, true);
            }
            let at = (usize::from(walk.base) + offset) & (VRAM_SIZE - 1);
            // Entries are 8-byte aligned, so the last byte is still in VRAM.
            line.sprites[usize::from(line.count)] = LineSprite {
                attr: u16::from_be_bytes([vram[at | 4], vram[at | 5]]),
                x: u16::from_be_bytes([vram[at | 6], vram[at | 7]]) & 0x01FF,
                row: row as u8,
                size,
            };
            line.count += 1;
        }
        entry = size_link & 0x7F;
        if entry == 0 || entry >= walk.table_entries {
            break;
        }
    }
    (line, false)
}

/// Pixel budget and X = 0 masking while a line's sprites are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineBudget {
    used: u16,
    max: u16,
    /// An X = 0 sprite would hide the rest of the line.
    armed: bool,
    masked: bool,
}

impl LineBudget {
    /// Starts a line with `max` pixels. `carried` is what [`Self::finish`]
    /// returned for the line before.
    #[must_use]
    pub const fn new(max: u16, carried: bool) -> Self {
        Self {
            used: 0,
            max,
            armed: carried,
            masked: false,
        }
    }

    /// Whether the budget is used up: no further sprite is looked at.
    #[must_use]
    pub const fn spent(&self) -> bool {
        self.used >= self.max
    }

    /// Takes the next sprite, at X field `x` and `cells` wide (1-4). Returns
    /// how many of its cells to draw, counted from its left edge. Call only
    /// while the budget is not [`spent`](Self::spent).
    pub const fn take(&mut self, x: u16, cells: u16) -> u16 {
        if x != 0 {
            self.armed = true;
        } else if self.armed {
            self.masked = true;
        }
        self.used += cells * 8;
        if self.masked {
            0
        } else if self.used > self.max {
            cells - (self.used - self.max).div_ceil(8)
        } else {
            cells
        }
    }

    /// Ends the line: whether an X = 0 sprite hides the whole next line,
    /// which it does if this line drew at least `width` sprite pixels.
    #[must_use]
    pub const fn finish(&self, width: u16) -> bool {
        self.spent() && self.used >= width
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::*;
    use proptest::prelude::*;

    const BASE: u16 = 0xD800;

    /// Writes `(y, size, link, attr, x)` entries to VRAM and the cache.
    fn table(entries: &[(u16, u16, u16, u16, u16)]) -> (SpriteCache, Box<[u8; VRAM_SIZE]>) {
        let mut cache = SpriteCache::new();
        let mut vram: Box<[u8; VRAM_SIZE]> = vec![0; VRAM_SIZE].try_into().unwrap();
        for (i, &(y, size, link, attr, x)) in entries.iter().enumerate() {
            for (w, word) in [y, (size << 8) | link, attr, x].into_iter().enumerate() {
                for (b, byte) in word.to_be_bytes().into_iter().enumerate() {
                    let addr = BASE + (i * 8 + w * 2 + b) as u16;
                    vram[usize::from(addr)] = byte;
                    cache.write((BASE, 0x400), addr, byte);
                }
            }
        }
        (cache, vram)
    }

    const fn walk(out_y: u16) -> Walk {
        Walk {
            out_y,
            double: false,
            base: BASE,
            max_entries: 80,
            table_entries: 80,
            max_sprites: 20,
        }
    }

    #[test]
    fn walk_follows_links_and_reads_both_copies() {
        let (cache, mut vram) = table(&[
            (128, 0b0101, 2, 0x1111, 200),
            (128, 0, 0, 0x2222, 201),
            (130, 0, 1, 0x3333, 202),
        ]);
        let (line, overflow) = parse_line(&cache, &vram, walk(3));
        let attrs: Vec<u16> = line.sprites().iter().map(|s| s.attr).collect();
        assert_eq!(attrs, [0x1111, 0x3333, 0x2222]);
        assert_eq!(line.sprites()[1].row, 1);
        assert_eq!(line.sprites()[0].width_cells(), 2);
        assert!(!overflow);
        // Changing VRAM without the cache moves X but not Y.
        vram[usize::from(BASE)] = 0xFF;
        vram[usize::from(BASE) + 7] = 7;
        let (line, _) = parse_line(&cache, &vram, walk(3));
        assert_eq!(line.sprites()[0].x, 7);
    }

    #[test]
    fn a_link_past_the_table_ends_the_walk() {
        let (cache, vram) = table(&[(128, 0, 80, 1, 200)]);
        assert_eq!(parse_line(&cache, &vram, walk(0)).0.sprites().len(), 1);
        let h32 = Walk {
            table_entries: 64,
            max_entries: 64,
            ..walk(0)
        };
        let (cache, vram) = table(&[(128, 0, 64, 1, 200)]);
        assert_eq!(parse_line(&cache, &vram, h32).0.sprites().len(), 1);
        // A loop that never returns to entry 0 stops after `max_entries`.
        let (cache, vram) = table(&[(0, 0, 1, 1, 200), (0, 0, 1, 1, 200)]);
        assert_eq!(parse_line(&cache, &vram, walk(100)).0.sprites().len(), 0);
    }

    #[test]
    fn overflow_only_with_more_than_the_limit() {
        let entries: Vec<_> = (0..21)
            .map(|i| (128, 0, if i == 20 { 0 } else { i + 1 }, i, 200))
            .collect();
        let (cache, vram) = table(&entries);
        let (line, overflow) = parse_line(&cache, &vram, walk(0));
        assert_eq!((line.sprites().len(), overflow), (20, true));
        let exact = Walk {
            max_sprites: 20,
            max_entries: 20,
            ..walk(0)
        };
        assert!(!parse_line(&cache, &vram, exact).1);
    }

    #[test]
    fn cache_keeps_its_contents_when_the_table_moves() {
        let mut cache = SpriteCache::new();
        cache.write((0xD800, 0x400), 0xD801, 5);
        cache.write((0xD800, 0x400), 0xDC01, 9);
        assert_eq!(cache.word(0), 5);
        cache.write((0xF000, 0x400), 0xD801, 7);
        assert_eq!(cache.word(0), 5);
        assert_eq!(table_base(0x6D, true), (0xD800, 0x400));
        assert_eq!(table_base(0x6D, false), (0xDA00, 0x200));
    }

    #[test]
    fn masking_needs_an_earlier_sprite_or_a_full_line_before() {
        let mut first = LineBudget::new(320, false);
        assert_eq!(first.take(0, 1), 1);
        assert_eq!(first.take(0, 1), 1); // two X = 0 sprites do not mask
        assert_eq!(first.take(5, 1), 1);
        assert_eq!(first.take(0, 1), 0);
        assert_eq!(first.take(5, 1), 0);
        let mut carried = LineBudget::new(320, true);
        assert_eq!(carried.take(0, 1), 0);
    }

    #[test]
    fn masked_sprites_still_use_the_budget() {
        let mut b = LineBudget::new(320, true);
        for _ in 0..10 {
            assert_eq!(b.take(0, 4), 0);
        }
        assert!(b.spent() && b.finish(320));
    }

    #[test]
    fn last_sprite_is_cut_to_the_budget() {
        let mut b = LineBudget::new(320, false);
        for _ in 0..9 {
            assert_eq!(b.take(1, 4), 4);
        }
        assert_eq!(b.take(1, 3), 3);
        assert_eq!(b.take(1, 4), 1);
        assert!(b.spent());
        // A reduced budget (late display enable) does not mask the next line.
        let mut b = LineBudget::new(128, false);
        for _ in 0..4 {
            b.take(1, 4);
        }
        assert!(b.spent() && !b.finish(320));
    }

    proptest! {
        #[test]
        fn drawn_pixels_never_exceed_the_budget(
            sprites in proptest::collection::vec((0u16..512, 1u16..=4), 0..20),
            max in prop_oneof![Just(128u16), Just(256), Just(320)],
            carried: bool,
        ) {
            let mut b = LineBudget::new(max, carried);
            let mut drawn = 0;
            for (x, cells) in sprites {
                if b.spent() {
                    break;
                }
                let n = b.take(x, cells);
                prop_assert!(n <= cells);
                drawn += n * 8;
            }
            prop_assert!(drawn <= max);
        }
    }
}
