//! VDP output colour: the composited pixel word and its conversion to RGBA
//! and RGB565, and the scanline sink that hands rendered rows to a frontend.
//!
//! # Pixel word
//!
//! The renderer composites each line as one 16-bit [`Pixel`] word per dot
//! instead of 4-byte RGBA:
//!
//! ```text
//! bit  15-11 | 10 9      | 8 7 6 | 5 4 3 | 2 1 0
//!          0 | intensity | blue  | green | red
//! ```
//!
//! Bits 8-0 are the colour's three 3-bit levels, packed from the CRAM word
//! (`0BBB0GGG0RRR`) by [`pixel`]; bits 10-9 hold the shadow/highlight
//! intensity, with [`NORMAL`] = 0. The renderer converts CRAM to pixel words
//! once per span (64 entries), so a mid-line CRAM write still affects only
//! the pixels drawn after it, and a finished row converts to RGBA or RGB565
//! with one table lookup per pixel: the word *is* the table index.
//!
//! # Colour levels
//!
//! Each 3-bit channel level `l` becomes the 8-bit value `l * 36 + l / 2`
//! (0, 36, 73, ..., 255) at normal intensity. Shadow halves it and highlight
//! adds 128 to the half, as on the hardware (shadow/highlight sit on either
//! side of the normal range). This is byte-for-byte the conversion the
//! renderer used before pixel words, so RGBA frames and golden images do not
//! change. RGB565 keeps the top 5/6/5 bits of those 8-bit channels.
//!
//! [`rgba`] and [`rgb565`] read two tables of all 2048 pixel values (four
//! intensity codes by 512 colours), built at compile time from [`rgba_of`]
//! and [`rgb565_of`]; tests check every entry.
//!
//! The Verus proof of these functions is `verus/vdp_color.rs`: the pixel word
//! round-trips its colour and intensity and is always a table index, the
//! levels are strictly increasing with shadow below 128 and highlight from 128
//! up, RGB565 holds the top bits of each channel, and the shadow/highlight
//! operator rule is a saturating step. Keep the two in step: change the specs
//! there first, then this code.

/// A composited output pixel: three 3-bit colour levels plus an intensity.
///
/// See the module documentation for the layout. Valid words are at most
/// [`PIXEL_MAX`] (intensity at most [`HIGHLIGHT`]).
pub type Pixel = u16;

/// The bits of a CRAM word: `0BBB0GGG0RRR`.
pub const CRAM_MASK: u16 = 0x0EEE;

/// The largest valid pixel word: white at highlight intensity.
pub const PIXEL_MAX: u16 = 0x05FF;

/// The lowest bit of each colour level: all that counts while register 0 bit
/// 2 is clear.
pub const LOW_LEVEL_BITS: Pixel = 0x0049;

/// Intensity: normal (no shadow/highlight).
pub const NORMAL: u8 = 0;
/// Intensity: shadow (half brightness).
pub const SHADOW: u8 = 1;
/// Intensity: highlight (half brightness plus 128).
pub const HIGHLIGHT: u8 = 2;

/// Shadow/highlight operator sprite: none.
pub const OP_NONE: u8 = 0;
/// Shadow/highlight operator sprite: shadow (palette 3, colour 15).
pub const OP_SHADOW: u8 = 1;
/// Shadow/highlight operator sprite: highlight (palette 3, colour 14).
pub const OP_HIGHLIGHT: u8 = 2;

/// Number of table entries: four intensity codes by 512 colours.
pub const TABLE_LEN: usize = 2048;

/// Builds a pixel word from a CRAM `color` and an `intensity`.
#[must_use]
pub const fn pixel(color: u16, intensity: u8) -> Pixel {
    ((color >> 1) & 0x007)
        | ((color >> 2) & 0x038)
        | ((color >> 3) & 0x1C0)
        | (((intensity & 3) as u16) << 9)
}

/// The CRAM colour word of a pixel.
#[must_use]
pub const fn color_of(p: Pixel) -> u16 {
    ((p & 0x007) << 1) | ((p & 0x038) << 2) | ((p & 0x1C0) << 3)
}

/// The intensity of a pixel (0-3; 3 never comes from [`pixel`] with a valid
/// intensity and converts as normal).
#[must_use]
pub const fn intensity_of(p: Pixel) -> u8 {
    ((p >> 9) & 3) as u8
}

/// The same colour at another intensity.
#[must_use]
pub const fn with_intensity(p: Pixel, intensity: u8) -> Pixel {
    (p & 0x1FF) | (((intensity & 3) as u16) << 9)
}

/// The intensity of a shadow/highlight-mode pixel before operator sprites:
/// a high-priority winner is normal, everything else (low priority, or the
/// backdrop) is shadowed.
#[must_use]
pub const fn base_intensity(high_priority: bool) -> u8 {
    if high_priority { NORMAL } else { SHADOW }
}

/// Applies an operator sprite `op` to a pixel of intensity `base`: a
/// highlight operator brightens by one step (shadow to normal, normal to
/// highlight), a shadow operator darkens by one step, both saturating.
#[must_use]
pub const fn apply_operator(base: u8, op: u8) -> u8 {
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

/// The 8-bit channel value of 3-bit level `level` (0-7) at `intensity`.
#[must_use]
pub const fn level8(level: u8, intensity: u8) -> u8 {
    let level = level & 7;
    let normal = level * 36 + level / 2;
    if intensity == SHADOW {
        normal >> 1
    } else if intensity == HIGHLIGHT {
        128 + (normal >> 1)
    } else {
        normal
    }
}

/// Index of a pixel in the conversion tables: the word itself, masked to the
/// table size.
#[must_use]
pub const fn table_index(p: Pixel) -> usize {
    (p & 0x7FF) as usize
}

/// RGBA of a pixel, computed (the table is built from this).
#[must_use]
pub const fn rgba_of(p: Pixel) -> [u8; 4] {
    let intensity = intensity_of(p);
    [
        level8((p & 7) as u8, intensity),
        level8(((p >> 3) & 7) as u8, intensity),
        level8(((p >> 6) & 7) as u8, intensity),
        0xFF,
    ]
}

/// RGB565 of a pixel, computed (the table is built from this): the top
/// 5, 6 and 5 bits of the 8-bit red, green and blue channels.
#[must_use]
pub const fn rgb565_of(p: Pixel) -> u16 {
    let intensity = intensity_of(p);
    let r = level8((p & 7) as u8, intensity) as u16;
    let g = level8(((p >> 3) & 7) as u8, intensity) as u16;
    let b = level8(((p >> 6) & 7) as u8, intensity) as u16;
    ((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3)
}

const fn build_rgba_table() -> [[u8; 4]; TABLE_LEN] {
    let mut table = [[0; 4]; TABLE_LEN];
    let mut i = 0;
    while i < TABLE_LEN {
        table[i] = rgba_of(i as Pixel);
        i += 1;
    }
    table
}

const fn build_rgb565_table() -> [u16; TABLE_LEN] {
    let mut table = [0; TABLE_LEN];
    let mut i = 0;
    while i < TABLE_LEN {
        table[i] = rgb565_of(i as Pixel);
        i += 1;
    }
    table
}

/// RGBA of every pixel value, by [`table_index`].
static RGBA_TABLE: [[u8; 4]; TABLE_LEN] = build_rgba_table();

/// RGB565 of every pixel value, by [`table_index`].
static RGB565_TABLE: [u16; TABLE_LEN] = build_rgb565_table();

/// RGBA of a pixel (table lookup; equal to [`rgba_of`]).
#[must_use]
#[inline]
pub fn rgba(p: Pixel) -> [u8; 4] {
    RGBA_TABLE[table_index(p)]
}

/// RGB565 of a pixel (table lookup; equal to [`rgb565_of`]).
#[must_use]
#[inline]
pub fn rgb565(p: Pixel) -> u16 {
    RGB565_TABLE[table_index(p)]
}

/// All 64 CRAM entries as normal-intensity pixel words: the palette the
/// renderer composites from.
#[must_use]
pub fn palette(cram: &[u16; 64]) -> [Pixel; 64] {
    core::array::from_fn(|i| pixel(cram[i], NORMAL))
}

/// One finished output row of the VDP, as pixel words.
///
/// Handed to a [`ScanlineSink`] as each row renders, so a frontend can
/// convert it straight into its own line buffer (for example the RGB565 DMA
/// buffer of an SPI display) without the 600 KB RGBA framebuffer.
#[derive(Debug, Clone, Copy)]
pub struct Scanline<'a> {
    y: u16,
    pixels: &'a [Pixel],
}

impl<'a> Scanline<'a> {
    /// A row `y` of `pixels`.
    #[must_use]
    pub const fn new(y: u16, pixels: &'a [Pixel]) -> Self {
        Self { y, pixels }
    }

    /// Output row: the scanline normally; in interlace mode 2 the woven row
    /// (`2 * line` for the even field, `2 * line + 1` for the odd one).
    #[must_use]
    pub const fn y(&self) -> u16 {
        self.y
    }

    /// Width in pixels: 320 in H40, 256 in H32 (latched for the frame).
    #[must_use]
    pub const fn width(&self) -> usize {
        self.pixels.len()
    }

    /// The row's pixel words (see the module documentation).
    #[must_use]
    pub const fn pixels(&self) -> &'a [Pixel] {
        self.pixels
    }

    /// Writes the row as native-endian RGB565 into `out`, one `u16` per
    /// pixel, up to the shorter of the two lengths. Swap the bytes for a
    /// display that takes big-endian pixels.
    pub fn write_rgb565(&self, out: &mut [u16]) {
        for (dst, &p) in out.iter_mut().zip(self.pixels) {
            *dst = rgb565(p);
        }
    }

    /// Writes the row as RGBA into `out`, four bytes per pixel, up to the
    /// shorter of the two lengths. Byte-identical to the framebuffer row.
    pub fn write_rgba(&self, out: &mut [u8]) {
        let (out, _) = out.as_chunks_mut::<4>();
        for (dst, &p) in out.iter_mut().zip(self.pixels) {
            *dst = rgba(p);
        }
    }
}

/// Receives each output row as the VDP renders it.
///
/// Passed by generic parameter (static dispatch), for example to
/// `GenesisCore::step_frame_to`. Any `FnMut(&Scanline)` is a sink.
pub trait ScanlineSink {
    /// Called once per rendered output row, top to bottom.
    fn scanline(&mut self, line: &Scanline<'_>);
}

impl<F: FnMut(&Scanline<'_>)> ScanlineSink for F {
    fn scanline(&mut self, line: &Scanline<'_>) {
        self(line);
    }
}

/// A sink that ignores every row (the RGBA framebuffer only).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoScanlines;

impl ScanlineSink for NoScanlines {
    #[inline]
    fn scanline(&mut self, _line: &Scanline<'_>) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::*;
    use proptest::prelude::*;

    /// Every CRAM word with every valid intensity, and its pixel word.
    fn valid_pixels() -> impl Iterator<Item = (u16, u8, Pixel)> {
        (0..0x1000u16)
            .filter(|c| c & !CRAM_MASK == 0)
            .flat_map(|c| [NORMAL, SHADOW, HIGHLIGHT].map(move |i| (c, i, pixel(c, i))))
    }

    #[test]
    fn levels_match_the_pre_pixel_word_renderer() {
        // The renderer's old conversion: r * 36 + r / 2, then shadow = n / 2
        // and highlight = 128 + n / 2 on the 8-bit value.
        let normal: [u8; 8] = [0, 36, 73, 109, 146, 182, 219, 255];
        for (l, &n) in normal.iter().enumerate() {
            let l = l as u8;
            assert_eq!(level8(l, NORMAL), n);
            assert_eq!(level8(l, SHADOW), n >> 1);
            assert_eq!(level8(l, HIGHLIGHT), 128 + (n >> 1));
            // Code 3 never comes from `pixel`; it converts as normal.
            assert_eq!(level8(l, 3), n);
        }
    }

    #[test]
    fn tables_equal_the_formulas_for_every_entry() {
        for i in 0..TABLE_LEN {
            let p = i as Pixel;
            assert_eq!(table_index(p), i, "index {i:#x}");
            assert_eq!(RGBA_TABLE[i], rgba_of(p), "rgba {i:#x}");
            assert_eq!(RGB565_TABLE[i], rgb565_of(p), "rgb565 {i:#x}");
        }
    }

    #[test]
    fn every_cram_colour_converts_like_the_old_renderer() {
        let mut count = 0;
        for (color, intensity, p) in valid_pixels() {
            assert!(p <= PIXEL_MAX);
            assert_eq!(color_of(p), color);
            assert_eq!(intensity_of(p), intensity);
            assert_eq!(rgba(p), rgba_of(p));
            assert_eq!(rgb565(p), rgb565_of(p));
            // The old renderer: r * 36 + r / 2 per channel, then the intensity.
            let level = |shift: u16| {
                let l = ((color >> shift) & 7) as u8;
                let n = l * 36 + l / 2;
                match intensity {
                    SHADOW => n >> 1,
                    HIGHLIGHT => 128 + (n >> 1),
                    _ => n,
                }
            };
            assert_eq!(rgba(p), [level(1), level(5), level(9), 0xFF]);
            count += 1;
        }
        assert_eq!(count, 512 * 3);
    }

    #[test]
    fn palette_converts_each_entry() {
        let cram: [u16; 64] = core::array::from_fn(|i| (i as u16 * 0x0123) & CRAM_MASK);
        let pal = palette(&cram);
        for (c, p) in cram.iter().zip(pal) {
            assert_eq!(p, pixel(*c, NORMAL));
            assert_eq!(color_of(p), *c);
        }
    }

    #[test]
    fn known_colours() {
        let n = |c| pixel(c, NORMAL);
        assert_eq!(rgba(n(0x0000)), [0, 0, 0, 0xFF]);
        assert_eq!(rgba(n(0x0EEE)), [255, 255, 255, 0xFF]);
        assert_eq!(rgb565(n(0x0EEE)), 0xFFFF);
        assert_eq!(rgb565(n(0x000E)), 0xF800); // full red
        assert_eq!(rgb565(n(0x00E0)), 0x07E0); // full green
        assert_eq!(rgb565(n(0x0E00)), 0x001F); // full blue
        assert_eq!(pixel(0x0EEE, HIGHLIGHT), PIXEL_MAX);
        assert_eq!(rgba(pixel(0x0EEE, SHADOW)), [127, 127, 127, 0xFF]);
        assert_eq!(rgba(pixel(0x0000, HIGHLIGHT)), [128, 128, 128, 0xFF]);
        assert_eq!(rgba(pixel(0x0EEE, HIGHLIGHT)), [255, 255, 255, 0xFF]);
    }

    #[test]
    fn operator_rule_matches_the_old_writeback_table() {
        // The renderer's old (base, op) table, with its own codes
        // 0 = shadow, 1 = normal, 2 = highlight for `base`.
        let old = |base: u8, op: u8| -> u8 {
            match (base, op) {
                (0, 2) => 1,
                (1 | 2, 2) => 2,
                (2, 1) => 1,
                (1 | 0, 1) => 0,
                _ => base,
            }
        };
        let to_old = |i: u8| match i {
            SHADOW => 0,
            NORMAL => 1,
            _ => 2,
        };
        for base in [NORMAL, SHADOW, HIGHLIGHT] {
            for op in [OP_NONE, OP_SHADOW, OP_HIGHLIGHT] {
                assert_eq!(
                    to_old(apply_operator(base, op)),
                    old(to_old(base), op),
                    "base {base} op {op}"
                );
            }
        }
        assert_eq!(base_intensity(true), NORMAL);
        assert_eq!(base_intensity(false), SHADOW);
    }

    #[test]
    fn scanline_writes_rgb565_and_rgba() {
        let pixels = [
            pixel(0x000E, NORMAL),
            pixel(0x00E0, NORMAL),
            pixel(0x0E00, SHADOW),
        ];
        let line = Scanline::new(5, &pixels);
        assert_eq!((line.y(), line.width()), (5, 3));
        assert_eq!(line.pixels(), &pixels);
        let mut rgb = [0u16; 4];
        line.write_rgb565(&mut rgb);
        assert_eq!(rgb, [0xF800, 0x07E0, rgb565(pixel(0x0E00, SHADOW)), 0]);
        let mut short = [0u16; 2];
        line.write_rgb565(&mut short);
        assert_eq!(short, [0xF800, 0x07E0]);
        let mut bytes = [0u8; 12];
        line.write_rgba(&mut bytes);
        assert_eq!(&bytes[..4], &[255, 0, 0, 0xFF]);
        assert_eq!(&bytes[8..], &[0, 0, 127, 0xFF]);
    }

    #[test]
    fn closures_are_sinks() {
        let mut rows = Vec::new();
        let mut sink = |line: &Scanline<'_>| rows.push((line.y(), line.width()));
        sink.scanline(&Scanline::new(1, &[0; 256]));
        sink.scanline(&Scanline::new(2, &[0; 320]));
        NoScanlines.scanline(&Scanline::new(3, &[]));
        assert_eq!(rows, [(1, 256), (2, 320)]);
    }

    proptest! {
        #[test]
        fn pixel_round_trips(color in 0u16..0x1000, intensity in 0u8..3) {
            let c = color & CRAM_MASK;
            let p = pixel(c, intensity);
            prop_assert_eq!(color_of(p), c);
            prop_assert_eq!(intensity_of(p), intensity);
            prop_assert!(p <= PIXEL_MAX);
            prop_assert_eq!(with_intensity(p, SHADOW), pixel(c, SHADOW));
        }

        #[test]
        fn rgb565_holds_the_top_bits_of_rgba(color in 0u16..0x1000, intensity in 0u8..3) {
            let p = pixel(color, intensity);
            let [r, g, b, a] = rgba(p);
            let v = rgb565(p);
            prop_assert_eq!(a, 0xFF);
            prop_assert_eq!(v >> 11, u16::from(r >> 3));
            prop_assert_eq!((v >> 5) & 0x3F, u16::from(g >> 2));
            prop_assert_eq!(v & 0x1F, u16::from(b >> 3));
        }

        #[test]
        fn shadow_is_dark_and_highlight_is_bright(level in 0u8..8) {
            prop_assert!(level8(level, SHADOW) < 128);
            prop_assert!(level8(level, HIGHLIGHT) >= 128);
            prop_assert!(level8(level, SHADOW) <= level8(level, NORMAL));
            prop_assert!(level8(level, NORMAL) <= level8(level, HIGHLIGHT));
        }
    }
}
