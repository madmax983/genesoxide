//! Drawing a scanline.
//!
//! # When a line is drawn
//!
//! [`Vdp::draw_scanline`] draws the whole line at its start, before the CPU
//! runs, with the registers, scroll values and VRAM of that moment. CPU writes
//! during the line then correct the part of it the beam has not reached:
//!
//! * A *colour* change (CRAM, the backdrop register) needs no redraw. The line
//!   is kept as CRAM entry numbers, and [`Vdp::before_color_change`] converts
//!   the pixels left of the beam to colours first.
//! * A change of the display enable bit, a plane or window address, or VSRAM in
//!   2-cell mode redraws from the beam position to the right edge
//!   ([`Vdp::layout_change`]).
//! * Everything else (H-scroll, whole-screen V-scroll, plane size, window
//!   split, shadow/highlight mode) was read at the start of the line and
//!   shows from the next line on.
//!
//! A change during H-blank is before the picture starts, so it affects the
//! whole line. The redraw itself waits until its pixels are needed, so a burst
//! of writes in H-blank costs one redraw.
//!
//! The rules for H-blank are those of Genesis Plus GX, which redraws the line
//! for the same registers. Past H-blank GPGX defers most changes to the next
//! line; this renderer splits the line at the beam, as the hardware does.

use super::{CRAM_ENTRIES, VDP_REGISTER_COUNT, VRAM_SIZE, VSRAM_ENTRIES, Vdp};
use crate::vdp_color::{self, NoScanlines, Pixel, Scanline, ScanlineSink};
use crate::vdp_interlace::{self, InterlaceMode};
use crate::vdp_layers::{self, HIGH_TILE, LayerPixel};
use crate::vdp_pattern::{self, PatternRow};
use crate::vdp_plane::{self, PlaneSize};
use crate::vdp_sprite::{self, LineBudget, LineSprite, SpriteLine, Walk};
use crate::vdp_timing;

/// The widest line.
const MAX_WIDTH: usize = 320;

/// Sprite pixels drawn when the display is enabled late in H-blank.
const LATE_SPRITE_PIXELS: u16 = 128;

/// Scroll plane A.
const PLANE_A: usize = 0;
/// Scroll plane B.
const PLANE_B: usize = 1;

/// One output row of the line being drawn. Interlace mode 2 draws two.
#[derive(Debug, Clone)]
struct Row {
    /// What each dot shows: a CRAM entry (0 = backdrop) in bits 5-0, and in
    /// shadow/highlight mode an intensity in bits 7-6.
    shown: [u8; MAX_WIDTH],
    /// The sprite layer.
    sprites: [LayerPixel; MAX_WIDTH],
    /// The dots `[start, end)` that `sprites` may be opaque in.
    sprite_span: (u16, u16),
    /// Finished colours.
    pixels: [Pixel; MAX_WIDTH],
}

impl Row {
    const EMPTY: Self = Self {
        shown: [0; MAX_WIDTH],
        sprites: [0; MAX_WIDTH],
        sprite_span: (0, 0),
        pixels: [0; MAX_WIDTH],
    };

    /// Empties the sprite layer.
    fn clear_sprites(&mut self) {
        let (from, to) = self.sprite_span;
        if from < to {
            self.sprites[usize::from(from)..usize::from(to)].fill(0);
        }
        self.sprite_span = (MAX_WIDTH as u16, 0);
    }
}

/// The line being drawn. Rebuilt every line, so not part of a snapshot.
#[derive(Debug, Clone)]
pub(super) struct LineState {
    /// The line can still be corrected: it is active and not yet handed out.
    open: bool,
    /// Registers as this line sees them: latched at its start, with later
    /// display enable and address changes applied.
    regs: [u8; VDP_REGISTER_COUNT],
    /// H-scroll of planes A and B.
    hscroll: [u16; 2],
    /// Whole-screen V-scroll of planes A and B.
    vscroll: [u16; 2],
    /// Dots from here on must be drawn again before use.
    stale_from: u16,
    /// Dots before this one have their final colour.
    colored_to: u16,
    /// The sprites on this line, per output row.
    list: [SpriteLine; 2],
    /// `Row::sprites` holds `list`.
    sprites_drawn: bool,
    rows: [Row; 2],
}

impl LineState {
    pub(super) const fn new() -> Self {
        Self {
            open: false,
            regs: [0; VDP_REGISTER_COUNT],
            hscroll: [0; 2],
            vscroll: [0; 2],
            stale_from: 0,
            colored_to: 0,
            list: [SpriteLine::EMPTY; 2],
            sprites_drawn: false,
            rows: [Row::EMPTY; 2],
        }
    }

    /// Whether the line is active and not yet finished.
    #[cfg(test)]
    pub(super) const fn is_open(&self) -> bool {
        self.open
    }

    const fn display_enabled(&self) -> bool {
        self.regs[1] & 0x40 != 0
    }

    const fn shadow_highlight(&self) -> bool {
        self.regs[0x0C] & 0x08 != 0
    }
}

/// The packed pattern row of tile `name`, row `row`, in screen order.
#[inline]
const fn pattern_row(
    vram: &[u8; VRAM_SIZE],
    name: u16,
    row: u8,
    vflip: bool,
    hflip: bool,
    double: bool,
) -> PatternRow {
    // `at` is a 4-byte-aligned row inside VRAM (proved in
    // verus/vdp_interlace.rs), so the four pattern bytes are in bounds.
    let at = vdp_interlace::pattern_row_address(name, row, vflip, double);
    let row = vdp_pattern::row([vram[at], vram[at | 1], vram[at | 2], vram[at | 3]]);
    if hflip { vdp_pattern::hflip(row) } else { row }
}

/// What the planes of one output row are drawn from.
struct PlaneSource<'a> {
    vram: &'a [u8; VRAM_SIZE],
    vsram: &'a [u16; VSRAM_ENTRIES],
    regs: &'a [u8; VDP_REGISTER_COUNT],
    hscroll: [u16; 2],
    vscroll: [u16; 2],
    out_y: u16,
    double: bool,
}

impl PlaneSource<'_> {
    /// Draws the cell whose nametable entry is at `nt_addr` over `out`,
    /// starting at pixel column `col` of the cell.
    ///
    /// A run whose pixels are all transparent draws nothing and is skipped
    /// with one test: on real games most of plane A is transparent tile 0. With
    /// `SH` (shadow/highlight mode) a priority tile marks its whole run,
    /// transparent or not.
    #[inline]
    fn draw_cell<const SH: bool>(&self, nt_addr: u16, line: u8, col: u8, out: &mut [LayerPixel]) {
        let at = usize::from(nt_addr & 0xFFFE);
        let entry = u16::from_be_bytes([self.vram[at], self.vram[at | 1]]);
        if SH && entry & 0x8000 != 0 {
            for p in out.iter_mut() {
                *p |= HIGH_TILE;
            }
        }
        let row = pattern_row(
            self.vram,
            entry & 0x07FF,
            line,
            entry & 0x1000 != 0,
            entry & 0x0800 != 0,
            self.double,
        );
        let mut bits = vdp_pattern::run_bits(row, col, out.len() as u8);
        if bits == 0 {
            return;
        }
        let attr = vdp_layers::attributes(entry);
        for p in out {
            let front = attr | vdp_pattern::top(bits);
            bits = vdp_pattern::next(bits);
            if vdp_layers::opaque(front) && vdp_layers::over(front, *p) {
                *p = if SH { front | (*p & HIGH_TILE) } else { front };
            }
        }
    }

    /// Draws dots `[x0, x1)` of scroll plane `plane` over `out`.
    ///
    /// `left` is the first dot of the plane on this line: 0, or the right edge
    /// of a window on the left (a multiple of 16).
    fn draw_plane<const SH: bool>(
        &self,
        plane: usize,
        left: u16,
        (x0, x1): (u16, u16),
        out: &mut [LayerPixel; MAX_WIDTH],
    ) {
        let base = if plane == PLANE_A {
            u16::from(self.regs[0x02] & 0x38) << 10
        } else {
            u16::from(self.regs[0x04] & 0x07) << 13
        };
        let size = PlaneSize::from_register(self.regs[0x10]);
        let hscroll = self.hscroll[plane];
        let per_column = self.regs[0x0B] & 0x04 != 0;
        // The plane is fetched in 16-dot columns that start at the fine
        // scroll, so the first one is only partly on screen.
        let fine = hscroll & 15;
        let first_full = left + fine;
        let row_at = |vscroll: u16| size.row(self.out_y.wrapping_add(vscroll), self.double);

        let mut x = x0;
        let (mut row, mut line) = row_at(self.vscroll[plane]);
        while x < x1 {
            let partial = x < first_full;
            if per_column {
                (row, line) = row_at(if partial {
                    self.partial_column_vscroll()
                } else {
                    self.vsram[usize::from((x - fine) / 16) * 2 + plane]
                });
            }
            let mut plane_x = x.wrapping_sub(hscroll);
            if partial && left > 0 {
                // Hardware bug: next to a window on the left, the partial
                // column shows the column after it.
                plane_x = plane_x.wrapping_add(16);
            }
            let (cell, col) = size.column(plane_x);
            let run = (8 - u16::from(col)).min(x1 - x);
            self.draw_cell::<SH>(
                base + (row | cell),
                line,
                col,
                &mut out[usize::from(x)..usize::from(x + run)],
            );
            x += run;
        }
    }

    /// V-scroll of the partly visible leftmost column in 2-cell mode, which
    /// has no VSRAM entry of its own: 0 in H32, and in H40 the AND of the last
    /// column's two entries (for both planes).
    const fn partial_column_vscroll(&self) -> u16 {
        if self.regs[0x0C] & 1 != 0 {
            self.vsram[38] & self.vsram[39]
        } else {
            0
        }
    }

    /// Draws dots `[x0, x1)` of the window over `out`. It does not scroll.
    fn draw_window<const SH: bool>(&self, (x0, x1): (u16, u16), out: &mut [LayerPixel; MAX_WIDTH]) {
        let h40 = self.regs[0x0C] & 1;
        let base_mask = if h40 == 0 { 0x3E } else { 0x3C };
        let base = u16::from(self.regs[0x03] & base_mask) << 10;
        let cell_shift = if self.double { 4 } else { 3 };
        let row = base | ((self.out_y >> cell_shift) << (6 + h40));
        let line = (self.out_y & ((1 << cell_shift) - 1)) as u8;
        let mut x = x0;
        while x < x1 {
            let run = (8 - x % 8).min(x1 - x);
            self.draw_cell::<SH>(
                row + x / 8 * 2,
                line,
                (x % 8) as u8,
                &mut out[usize::from(x)..usize::from(x + run)],
            );
            x += run;
        }
    }

    /// Draws dots `[x0, x1)` of both planes and the window into `out`.
    fn draw_planes<const SH: bool>(
        &self,
        window: (u16, u16),
        width: u16,
        (x0, x1): (u16, u16),
        out: &mut [LayerPixel; MAX_WIDTH],
    ) {
        out[usize::from(x0)..usize::from(x1)].fill(0);
        self.draw_plane::<SH>(PLANE_B, 0, (x0, x1), out);
        // The window is at one edge, plane A fills the rest.
        let (left, right) = if window.0 == 0 {
            (window.1, width)
        } else {
            (0, window.0)
        };
        self.draw_plane::<SH>(PLANE_A, left, (x0.max(left), x1.min(right)), out);
        self.draw_window::<SH>((x0.max(window.0), x1.min(window.1)), out);
    }
}

/// Draws `cells` cells of `sprite` into `row` behind the sprites already there.
/// Returns whether it hit one of them (the collision flag).
fn draw_sprite(
    vram: &[u8; VRAM_SIZE],
    sprite: LineSprite,
    cells: u16,
    width: u16,
    double: bool,
    row: &mut Row,
) -> bool {
    // Dot `d` of the sprite is at screen x `sprite.x + d - 128`.
    let end = sprite.x + cells * 8;
    if end <= 128 || sprite.x >= 128 + width {
        return false;
    }
    let (from, to) = row.sprite_span;
    row.sprite_span = (
        from.min(sprite.x.saturating_sub(128)),
        to.max((end - 128).min(width)),
    );

    let cell_height = if double { 16 } else { 8 };
    let height = sprite.height_cells();
    let hflip = sprite.attr & 0x0800 != 0;
    let y = if sprite.attr & 0x1000 != 0 {
        height * cell_height - 1 - sprite.row
    } else {
        sprite.row
    };
    let attr = vdp_layers::attributes(sprite.attr);
    let mut collision = false;
    for cell in 0..cells {
        // Patterns run down each column, then right.
        let column = if hflip {
            sprite.width_cells() - 1 - cell
        } else {
            cell
        };
        let name = (sprite.attr & 0x07FF) + column * u16::from(height) + u16::from(y / cell_height);
        let mut bits = pattern_row(vram, name, y % cell_height, false, hflip, double);
        if bits == 0 {
            continue;
        }
        for dot in 0..8 {
            let color = vdp_pattern::top(bits);
            bits = vdp_pattern::next(bits);
            let x = (sprite.x + cell * 8 + dot).wrapping_sub(128);
            if color == 0 || x >= width {
                continue;
            }
            let p = &mut row.sprites[usize::from(x)];
            if vdp_layers::opaque(*p) {
                collision = true;
            } else {
                *p = attr | color;
            }
        }
    }
    collision
}

/// What sprite finding needs to know about a frame.
#[derive(Debug, Clone, Copy)]
struct FrameShape {
    width: u16,
    /// Interlace mode 2.
    double: bool,
    /// The current field is odd.
    odd: bool,
}

impl FrameShape {
    /// Whether output row `field` of a line is the one the hardware shows. In
    /// interlace mode 2 it shows one field per frame, so only that row may set
    /// status flags.
    const fn shows(self, field: usize) -> bool {
        !self.double || (field == 1) == self.odd
    }
}

impl Vdp {
    /// Output rows drawn per line: two in interlace mode 2.
    const fn rows_per_line(&self) -> usize {
        if self.frame_interlace_double { 2 } else { 1 }
    }

    /// Takes the frame's picture shape: width, and double height.
    pub(super) const fn latch_frame_shape(&mut self) {
        self.frame_width = self.screen_width();
        self.frame_interlace_double = self.field.mode().is_double();
    }

    /// The shape of the frame being drawn.
    const fn frame_shape(&self) -> FrameShape {
        FrameShape {
            width: self.frame_width,
            double: self.frame_interlace_double,
            odd: self.field.odd(),
        }
    }

    /// Reads what the line keeps for its whole length.
    fn latch_line(&mut self) {
        self.line.regs = self.registers;
        let table = u16::from(self.registers[0x0D] & 0x3F) << 10;
        let entry = vdp_plane::hscroll_offset(self.registers[0x0B], self.scanline);
        let at = usize::from(table | entry);
        self.line.hscroll = [self.vram_read_word(at), self.vram_read_word(at + 2)];
        self.line.vscroll = [self.vsram[0], self.vsram[1]];
    }

    /// Finds the sprites for display line `line`, to be drawn when that line
    /// starts. `pixels` is the sprite pixel budget, which also sets how many
    /// table entries there is time to look at. `shape` is that of the line's
    /// frame.
    fn find_sprites(&mut self, line: u16, pixels: u16, shape: FrameShape) {
        let (base, _) = vdp_sprite::table_base(self.registers[0x05], self.is_h40());
        let double = shape.double;
        for field in 0..if double { 2 } else { 1 } {
            let walk = Walk {
                out_y: if double {
                    line * 2 + field as u16
                } else {
                    line
                },
                double,
                base,
                max_entries: pixels / 4,
                table_entries: shape.width / 4,
                max_sprites: (shape.width / 16) as u8,
            };
            let (found, overflow) = vdp_sprite::parse_line(&self.sprite_cache, &self.vram, walk);
            self.next_sprites[field] = found;
            self.sprite_overflow |= overflow && shape.shows(field);
        }
    }

    /// Finds the sprites of the frame's first line. Called at the start of
    /// the last blanking line.
    pub(super) fn find_first_line_sprites(&mut self) {
        self.next_sprites = [SpriteLine::EMPTY; 2];
        if self.display_enabled() {
            // The next frame's shape: it is latched only when that frame starts.
            let mode = InterlaceMode::from_mode_register(self.registers[0x0C]);
            let shape = FrameShape {
                width: self.screen_width(),
                double: mode.is_double(),
                odd: self.field.mode().is_interlaced() && !self.field.odd(),
            };
            self.find_sprites(0, self.screen_width(), shape);
        }
    }

    /// Draws display line `line` with the current state and finds the next
    /// line's sprites. Lines past the active display draw nothing.
    ///
    /// Call at the start of the line, before the CPU runs. Writes during the
    /// line correct it, and [`Vdp::finish_scanline_to`] hands it out.
    pub fn draw_scanline(&mut self, line: u16) {
        self.line.open = line < self.frame_height;
        if !self.line.open {
            return;
        }
        if line == 0 {
            self.latch_frame_shape();
        }
        self.scanline = line;
        self.line.colored_to = 0;
        self.line.stale_from = 0;
        self.line.sprites_drawn = false;
        self.line.list = self.next_sprites;
        self.next_sprites = [SpriteLine::EMPTY; 2];
        self.latch_line();
        self.run_sprites(self.screen_width());
        self.redraw(self.frame_width);
    }

    /// If the display is on, draws the line's sprite layer (once) and finds
    /// the next line's sprites.
    fn run_sprites(&mut self, pixels: u16) {
        if !self.line.display_enabled() {
            return;
        }
        if !self.line.sprites_drawn {
            self.draw_sprites(pixels);
        }
        if self.scanline + 1 < self.frame_height {
            self.find_sprites(self.scanline + 1, pixels, self.frame_shape());
        }
    }

    /// Draws the sprite layer of the line, first sprite in front, and updates
    /// the collision flag and the X = 0 masking carried to the next line.
    fn draw_sprites(&mut self, max_pixels: u16) {
        self.line.sprites_drawn = true;
        let shape = self.frame_shape();
        let carried = self.sprite_mask_carried;
        for field in 0..self.rows_per_line() {
            let row = &mut self.line.rows[field];
            row.clear_sprites();
            let mut collision = false;
            let mut budget = LineBudget::new(max_pixels, carried);
            for &sprite in self.line.list[field].sprites() {
                if budget.spent() {
                    break;
                }
                let cells = budget.take(sprite.x, sprite.width_cells());
                collision |= draw_sprite(&self.vram, sprite, cells, shape.width, shape.double, row);
            }
            if shape.shows(field) {
                self.sprite_collision |= collision;
                self.sprite_mask_carried = budget.finish(shape.width);
            }
        }
    }

    /// Draws the line's stale dots left of `end`.
    fn redraw(&mut self, end: u16) {
        let start = self.line.stale_from;
        if start >= end {
            return;
        }
        self.line.stale_from = end;
        let row_count = self.rows_per_line();
        let width = self.frame_width;
        let double = self.frame_interlace_double;
        let enabled = self.line.display_enabled();
        let sh = self.line.shadow_highlight();
        let LineState {
            regs,
            hscroll,
            vscroll,
            rows,
            ..
        } = &mut self.line;
        let window = vdp_plane::window_range(regs[0x11], regs[0x12], self.scanline, width);
        let dots = usize::from(start)..usize::from(end);
        for (field, row) in rows[..row_count].iter_mut().enumerate() {
            if !enabled {
                // Entry 0 at normal intensity: the backdrop.
                row.shown[dots.clone()].fill(0);
                continue;
            }
            let source = PlaneSource {
                vram: &self.vram,
                vsram: &self.vsram,
                regs,
                hscroll: *hscroll,
                vscroll: *vscroll,
                out_y: if double {
                    self.scanline * 2 + field as u16
                } else {
                    self.scanline
                },
                double,
            };
            if sh {
                source.draw_planes::<true>(window, width, (start, end), &mut row.shown);
                let sprites = &row.sprites[dots.clone()];
                for (p, &s) in row.shown[dots.clone()].iter_mut().zip(sprites) {
                    *p = vdp_layers::merge_sh(*p, s);
                }
            } else {
                source.draw_planes::<false>(window, width, (start, end), &mut row.shown);
                let (from, to) = row.sprite_span;
                let (from, to) = (from.max(start), to.min(end));
                if from < to {
                    let span = usize::from(from)..usize::from(to);
                    let sprites = &row.sprites[span.clone()];
                    for (p, &s) in row.shown[span].iter_mut().zip(sprites) {
                        *p = vdp_layers::merge(*p, s);
                    }
                }
            }
            if regs[0] & 0x20 != 0 && start < 8 {
                row.shown[usize::from(start)..usize::from(end.min(8))].fill(0);
            }
        }
    }

    /// Converts the line's dots left of `end` to colours with the current
    /// CRAM and backdrop.
    fn color(&mut self, end: u16) {
        self.redraw(end);
        let start = self.line.colored_to;
        if start >= end {
            return;
        }
        self.line.colored_to = end;
        let palette = self.shown_palette();
        let row_count = self.rows_per_line();
        let sh = self.line.shadow_highlight();
        let dots = usize::from(start)..usize::from(end);
        for row in &mut self.line.rows[..row_count] {
            let shown = &row.shown[dots.clone()];
            let pixels = row.pixels[dots.clone()].iter_mut().zip(shown);
            if sh {
                for (pixel, &s) in pixels {
                    *pixel = vdp_color::with_intensity(palette[usize::from(s & 0x3F)], s >> 6);
                }
            } else {
                // Priority bits may still be set here; they do not matter.
                for (pixel, &s) in pixels {
                    *pixel = palette[usize::from(s & 0x3F)];
                }
            }
        }
    }

    /// CRAM as the screen shows it: entry 0 is the backdrop, and with register
    /// 0 bit 2 clear only the lowest bit of each colour level counts.
    fn shown_palette(&self) -> [Pixel; CRAM_ENTRIES] {
        let mut palette = vdp_color::palette(&self.cram);
        palette[0] = self.background_pixel();
        if self.registers[0] & 0x04 == 0 {
            for p in &mut palette {
                *p &= vdp_color::LOW_LEVEL_BITS;
            }
        }
        palette
    }

    /// The first dot a change at `at` ticks into the line can affect.
    const fn dot_at(&self, at: i32) -> u16 {
        vdp_timing::beam_x(at, self.is_h40(), self.frame_width)
    }

    /// Call before a change of CRAM or the backdrop register at `at` ticks:
    /// the dots the beam has passed keep the old colours.
    #[inline]
    pub(super) fn before_color_change(&mut self, at: i32) {
        if self.line.open {
            self.color(self.dot_at(at));
        }
    }

    /// Makes the change `apply` at `at` ticks and redraws the line from the
    /// beam position on. `reg` is the register it changes, if any.
    pub(super) fn layout_change(
        &mut self,
        at: i32,
        reg: Option<usize>,
        apply: impl FnOnce(&mut Self),
    ) {
        if !self.line.open {
            apply(self);
            return;
        }
        let was_enabled = self.line.display_enabled();
        let x = self.dot_at(at);
        self.redraw(x);
        apply(self);
        if x == 0 {
            // Still blanking: the line starts over with the current state.
            self.latch_line();
        } else if let Some(reg) = reg {
            self.line.regs[reg] = self.registers[reg];
        }
        self.line.stale_from = self.line.stale_from.min(x);
        if !was_enabled {
            let late = x == 0 && at > vdp_timing::LATE_SPRITE_FETCH_TICK;
            self.run_sprites(if late {
                LATE_SPRITE_PIXELS
            } else {
                self.screen_width()
            });
        }
    }

    /// Finds the next line's sprites again after the sprite table moved during
    /// H-blank, at `at` ticks.
    pub(super) fn sprite_table_moved(&mut self, at: i32) {
        if self.line.open
            && self.display_enabled()
            && at <= vdp_timing::LAST_BLANK_TICK
            && self.scanline + 1 < self.frame_height
        {
            self.find_sprites(self.scanline + 1, self.screen_width(), self.frame_shape());
        }
    }

    /// Applies a new screen width to line 0. Games switch at the top of the
    /// frame; from line 1 on, the frame keeps its width.
    pub(super) fn width_changed(&mut self) {
        if self.line.open && self.scanline == 0 && self.frame_width != self.screen_width() {
            self.latch_frame_shape();
            self.latch_line();
            self.line.colored_to = 0;
            self.line.stale_from = 0;
            self.line.sprites_drawn = false;
            self.run_sprites(self.screen_width());
        }
    }

    /// Finishes the line and hands each output row to `sink`: one row, or two
    /// in interlace mode 2 (`y` = `2 * line` and `2 * line + 1`). Does nothing
    /// if no line is being drawn.
    pub fn finish_scanline_to<S: ScanlineSink>(&mut self, sink: &mut S) {
        if !self.line.open {
            return;
        }
        self.color(self.frame_width);
        self.line.open = false;
        let row_count = self.rows_per_line();
        let width = usize::from(self.frame_width);
        for (field, row) in self.line.rows[..row_count].iter().enumerate() {
            let y = usize::from(self.scanline) * row_count + field;
            let pixels = &row.pixels[..width];
            if !self.framebuffer.is_empty() {
                let start = y * width * 4;
                let (out, _) = self.framebuffer[start..start + width * 4].as_chunks_mut::<4>();
                for (out_px, &p) in out.iter_mut().zip(pixels) {
                    *out_px = vdp_color::rgba(p);
                }
            }
            sink.scanline(&Scanline::new(y as u16, pixels));
        }
    }

    /// Draws and finishes one line on its own, outside the frame loop: finds
    /// its sprites, draws it and writes it to the RGBA framebuffer (when on).
    pub fn render_scanline(&mut self, line: u16) {
        self.render_scanline_to(line, &mut NoScanlines);
    }

    /// Like [`Self::render_scanline`], and hands the rows to `sink`.
    pub fn render_scanline_to<S: ScanlineSink>(&mut self, line: u16, sink: &mut S) {
        if line == 0 {
            self.latch_frame_shape();
        }
        self.next_sprites = [SpriteLine::EMPTY; 2];
        if self.display_enabled() {
            self.find_sprites(line, self.screen_width(), self.frame_shape());
        }
        self.draw_scanline(line);
        self.finish_scanline_to(sink);
    }
}
