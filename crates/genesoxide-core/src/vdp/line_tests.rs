//! Tests of whole lines: a slow per-dot model of the picture that the
//! renderer must match, and the rules it has to get right, one by one.

use proptest::prelude::*;

use super::*;
use crate::vdp_color::{HIGHLIGHT, NORMAL, SHADOW, Scanline};

/// Plane A, plane B, window, H-scroll and sprite tables in [`scene`].
const NT_A: u16 = 0xC000;
const NT_B: u16 = 0xE000;
const NT_WINDOW: u16 = 0xA000;
const HSCROLL: u16 = 0xDC00;
const SAT: u16 = 0xD800;

/// Tile `n` in 1..=15 is solid colour `n`, tiles 16-31 are solid colour 1 (for
/// wide sprites), and tile 0 is transparent.
fn scene() -> Vdp {
    let mut vdp = Vdp::new();
    for (reg, value) in [
        (0x00, 0x04),
        (0x01, 0x54),
        (0x02, 0x30),
        (0x03, 0x28),
        (0x04, 0x07),
        (0x05, 0x6C),
        (0x0C, 0x81),
        (0x0D, 0x37),
        (0x0F, 0x02),
    ] {
        vdp.write_register(reg, value, 0);
    }
    for tile in 1..16u16 {
        for byte in 0..32 {
            vdp.vram_write_byte(tile * 32 + byte, tile as u8 * 0x11);
        }
    }
    for at in 16 * 32..32 * 32 {
        vdp.vram_write_byte(at, 0x11);
    }
    // Every CRAM entry is a different colour.
    for i in 0..CRAM_ENTRIES as u16 {
        vdp.cram[usize::from(i)] = ((i & 7) << 1) | ((i >> 3) << 5);
    }
    vdp
}

fn poke(vdp: &mut Vdp, addr: u16, word: u16) {
    let [hi, lo] = word.to_be_bytes();
    vdp.vram_write_byte(addr, hi);
    vdp.vram_write_byte(addr | 1, lo);
}

/// Fills a 32-cell nametable row.
fn fill_row(vdp: &mut Vdp, table: u16, row: u16, entry: u16) {
    for cell in 0..32 {
        poke(vdp, table + row * 64 + cell * 2, entry);
    }
}

/// Writes sprite `slot`: `x` and `y` are table values (128 = screen edge).
fn sprite(vdp: &mut Vdp, slot: u16, x: u16, y: u16, size: u16, link: u16, attr: u16) {
    let at = SAT + slot * 8;
    poke(vdp, at, y);
    poke(vdp, at + 2, size << 8 | link);
    poke(vdp, at + 4, attr);
    poke(vdp, at + 6, x);
}

/// The rows of `line`, drawn on its own.
fn rows(vdp: &mut Vdp, line: u16) -> Vec<Vec<Pixel>> {
    let mut rows = Vec::new();
    vdp.render_scanline_to(line, &mut |row: &Scanline<'_>| {
        rows.push(row.pixels().to_vec());
    });
    rows
}

fn row(vdp: &mut Vdp, line: u16) -> Vec<Pixel> {
    rows(vdp, line).remove(0)
}

/// Ends the open line and returns its row.
fn finish(vdp: &mut Vdp) -> Vec<Pixel> {
    let mut out = Vec::new();
    vdp.finish_scanline_to(&mut |row: &Scanline<'_>| out = row.pixels().to_vec());
    out
}

/// CRAM entry `index` at normal intensity.
fn entry(vdp: &Vdp, index: usize) -> Pixel {
    vdp_color::pixel(vdp.cram[index], NORMAL)
}

/// The ticks at which the beam is at dot `x` in H40.
const fn tick_at(x: u32) -> u32 {
    860 + (x - 16) * 8
}

// ---- The per-dot model ----

/// What one tile dot shows.
#[derive(Clone, Copy)]
struct Dot {
    /// CRAM entry; a multiple of 16 is transparent.
    color: u8,
    priority: bool,
}

impl Dot {
    const fn opaque(self) -> bool {
        self.color & 15 != 0
    }
}

fn word(vdp: &Vdp, addr: u16) -> u16 {
    let at = usize::from(addr & 0xFFFE);
    u16::from_be_bytes([vdp.vram[at], vdp.vram[at + 1]])
}

/// Dot (`col`, `row`) of the tile in attribute word `entry`.
fn tile_dot(vdp: &Vdp, entry: u16, col: u16, row: u16, double: bool) -> Dot {
    let height = if double { 16 } else { 8 };
    let col = if entry & 0x0800 != 0 { 7 - col } else { col };
    let row = if entry & 0x1000 != 0 {
        height - 1 - row
    } else {
        row
    };
    let at = u32::from(entry & 0x07FF) * u32::from(height) * 4 + u32::from(row * 4 + col / 2);
    let byte = vdp.vram[(at & 0xFFFF) as usize];
    let color = if col & 1 == 0 { byte >> 4 } else { byte & 15 };
    Dot {
        color: ((entry >> 13) & 3) as u8 * 16 + color,
        priority: entry & 0x8000 != 0,
    }
}

/// Dot `x` of scroll plane `plane` (0 = A, 1 = B), which starts at `left`.
fn plane_dot(vdp: &Vdp, plane: u16, left: u16, x: u16, line: u16, y: u16, double: bool) -> Dot {
    let r = &vdp.registers;
    let h40 = r[0x0C] & 1 != 0;
    let table = u16::from(r[0x0D] & 0x3F) << 10;
    let scroll_line = match r[0x0B] & 3 {
        0 => 0,
        1 => line & 7,
        2 => line & !7,
        _ => line,
    };
    let hscroll = word(vdp, table + scroll_line * 4 + plane * 2) & 0x3FF;
    let base = if plane == 0 {
        u16::from(r[2] & 0x38) << 10
    } else {
        u16::from(r[4] & 7) << 13
    };
    let fine = hscroll % 16;
    let partial = x < left + fine;
    let vscroll = if r[0x0B] & 4 == 0 {
        vdp.vsram[usize::from(plane)]
    } else if !partial {
        vdp.vsram[usize::from((x - fine) / 16 * 2 + plane)]
    } else if h40 {
        vdp.vsram[38] & vdp.vsram[39]
    } else {
        0
    };
    let bug = if partial && left > 0 { 16 } else { 0 };
    let px = (x + 1024 - hscroll + bug) % 1024;
    let cell_height = if double { 16 } else { 8 };
    let py = y.wrapping_add(vscroll);
    let (cell_x, cell_y) = (px / 8, py / cell_height);
    // Register 0x10: the prohibited height code 2 drops bit 5 of the row, and
    // the prohibited width code 2 moves on one row in 64. Any table wraps at
    // 8 KB.
    let cell_y = cell_y & [0x1F, 0x3F, 0x5F, 0x7F][usize::from(r[0x10] >> 4 & 3)];
    let (row_start, width) = match r[0x10] & 3 {
        0 => (cell_y * 32, 32),
        1 => (cell_y * 64, 64),
        2 => (cell_y / 64 * 32, 32),
        _ => (cell_y * 128, 128),
    };
    let nt = row_start % 0x1000 + cell_x % width;
    let entry = word(vdp, base + nt * 2);
    tile_dot(vdp, entry, px % 8, py % cell_height, double)
}

/// Whether the window covers dot `x` of `line`, and where plane A starts.
fn window(vdp: &Vdp, x: u16, line: u16) -> (bool, u16) {
    let r = &vdp.registers;
    let split_y = u16::from(r[0x12] & 0x1F) * 8;
    let all = (line >= split_y) == (r[0x12] & 0x80 != 0);
    let split_x = (u16::from(r[0x11] & 0x1F) * 16).min(vdp.frame_width);
    let right = r[0x11] & 0x80 != 0;
    let covered = all || (x >= split_x) == right;
    (covered, if right { 0 } else { split_x })
}

/// The sprites of a row, front to back: attribute word, dot column, dot row.
fn sprite_dots(vdp: &Vdp, y: u16, double: bool) -> Vec<Option<Dot>> {
    let h40 = vdp.registers[0x0C] & 1 != 0;
    let (entries, per_line, max_dots) = if h40 { (80, 20, 320) } else { (64, 16, 256) };
    let base = (u16::from(vdp.registers[5]) << 9) & if h40 { 0xFC00 } else { 0xFE00 };
    let mut line = vec![None; 320];
    let (mut index, mut on_line, mut dots, mut visible_before) = (0, 0, 0, false);
    for _ in 0..entries {
        let at = base + index * 8;
        let cell = if double { 16 } else { 8 };
        let (y_mask, top) = if double { (0x3FF, 256) } else { (0x1FF, 128) };
        let size = word(vdp, at + 2) >> 8;
        let (w, h) = ((size >> 2 & 3) + 1, (size & 3) + 1);
        let sprite_row = (y + top).wrapping_sub(word(vdp, at) & y_mask);
        if sprite_row < h * cell {
            if on_line == per_line {
                break;
            }
            on_line += 1;
            let attr = word(vdp, at + 4);
            let x = word(vdp, at + 6) & 0x1FF;
            if x == 0 && visible_before {
                break;
            }
            visible_before |= x != 0;
            for dot in 0..w * 8 {
                dots += 1;
                if dots > max_dots {
                    return line;
                }
                let sx = (x + dot).wrapping_sub(128);
                if sx >= vdp.frame_width {
                    continue;
                }
                let tile_x = if attr & 0x0800 != 0 {
                    w * 8 - 1 - dot
                } else {
                    dot
                };
                let tile_y = if attr & 0x1000 != 0 {
                    h * cell - 1 - sprite_row
                } else {
                    sprite_row
                };
                let name = attr.wrapping_add(tile_x / 8 * h + tile_y / cell);
                let plain = (attr & 0xE000) | (name & 0x07FF);
                let shown = tile_dot(vdp, plain, tile_x % 8, tile_y % cell, double);
                let slot = &mut line[usize::from(sx)];
                if shown.opaque() && slot.is_none() {
                    *slot = Some(shown);
                }
            }
        }
        index = word(vdp, at + 2) & 0x7F;
        if index == 0 || index >= entries {
            break;
        }
    }
    line
}

/// The picture row `y` of `line`, dot by dot.
fn model_row(vdp: &Vdp, line: u16, y: u16, double: bool) -> Vec<Pixel> {
    let r = &vdp.registers;
    let sprites = sprite_dots(vdp, y, double);
    let shade = r[0x0C] & 8 != 0;
    (0..vdp.frame_width)
        .map(|x| {
            let b = plane_dot(vdp, 1, 0, x, line, y, double);
            let (in_window, left) = window(vdp, x, line);
            let a = if in_window {
                let h40 = r[0x0C] & 1 != 0;
                let base = u16::from(r[3] & if h40 { 0x3C } else { 0x3E }) << 10;
                let cell = if double { 16 } else { 8 };
                let width = if h40 { 64 } else { 32 };
                let entry = word(vdp, base + (y / cell * width + x / 8) * 2);
                tile_dot(vdp, entry, x % 8, y % cell, double)
            } else {
                plane_dot(vdp, 0, left, x, line, y, double)
            };
            // Front to back within a priority: sprite, A, B.
            let mut layers: Vec<Dot> = Vec::new();
            let bright = a.priority || b.priority;
            let mut intensity = if shade && !bright { SHADOW } else { NORMAL };
            if let Some(s) = sprites[usize::from(x)] {
                let hidden =
                    !s.priority && ((a.opaque() && a.priority) || (b.opaque() && b.priority));
                let operator = shade && s.color >= 0x3E;
                if !operator {
                    layers.push(s);
                    if !hidden && shade && (s.priority || s.color & 15 == 14) {
                        intensity = NORMAL;
                    }
                } else if !hidden {
                    intensity = match (s.color, bright) {
                        (0x3E, false) => NORMAL,
                        (0x3E, true) => HIGHLIGHT,
                        _ => SHADOW,
                    };
                }
            }
            layers.push(a);
            layers.push(b);
            let front = layers
                .iter()
                .filter(|d| d.opaque() && d.priority)
                .chain(layers.iter().filter(|d| d.opaque()))
                .next()
                .map_or(r[7] & 0x3F, |d| d.color);
            let (color, intensity) = if r[0] & 0x20 != 0 && x < 8 {
                (r[7] & 0x3F, NORMAL)
            } else {
                (front, intensity)
            };
            vdp_color::pixel(vdp.cram[usize::from(color)], intensity)
        })
        .collect()
}

/// Xorshift bytes: a whole random VRAM from one shrinkable number.
fn random_bytes(seed: u64) -> impl Iterator<Item = u8> {
    let mut state = seed | 1;
    core::iter::repeat_with(move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()
    })
    .flatten()
}

/// A VDP with random memory from `seed`. `sparse` clears about three 4-byte groups in
/// four: whole transparent pattern rows and tile-0 nametable entries, the runs
/// the renderer skips, as on a real foreground plane. The first `sprites`
/// table entries are on or near `line`.
fn random_vdp(
    seed: u64,
    regs: [u8; 12],
    sparse: bool,
    double: bool,
    sprites: u8,
    line: u16,
) -> Vdp {
    let mut vdp = Vdp::new();
    for (i, c) in vdp.cram.iter_mut().enumerate() {
        *c = (i as u16).wrapping_mul(0x2F3) & vdp_color::CRAM_MASK;
    }
    vdp.registers[0x00] = 0x04 | (regs[0] & 0x20);
    vdp.registers[0x01] = 0x44;
    vdp.registers[0x02..=0x05].copy_from_slice(&regs[1..5]);
    vdp.registers[0x07] = regs[5];
    vdp.registers[0x0B] = regs[6];
    vdp.registers[0x0C] = (regs[7] & 0x09) | if double { 0x06 } else { 0 };
    vdp.registers[0x0D] = regs[8];
    vdp.registers[0x10] = regs[9];
    vdp.registers[0x11] = regs[10];
    vdp.registers[0x12] = regs[11];
    let mut random = random_bytes(seed);
    let mut vram: Vec<u8> = random.by_ref().take(VRAM_SIZE).collect();
    if sparse {
        for group in vram.as_chunks_mut::<4>().0 {
            if group[0] < 192 {
                group.fill(0);
            }
        }
    }
    vdp.vram.copy_from_slice(&vram);
    for v in &mut vdp.vsram {
        *v = random.next().map_or(0, u16::from) * 8 + 3;
    }
    let (base, _) = vdp_sprite::table_base(vdp.registers[5], vdp.is_h40());
    for i in 0..u16::from(sprites) {
        let at = usize::from(base + i * 8);
        let seed = u16::from(vram[at]);
        let top = if double { 256 + line * 2 } else { 128 + line };
        let [hi, lo] = (top - seed % 24).to_be_bytes();
        vdp.vram[at] = hi;
        vdp.vram[at + 1] = lo;
        vdp.vram[at + 3] = (i + 1) as u8;
        // X stays random but for a few at 0.
        vdp.vram[at + 6] = u8::from(seed % 16 != 0) * (vram[at + 6] & 1);
        if seed % 16 == 0 {
            vdp.vram[at + 7] = 0;
        }
    }
    vdp.sprite_cache.load(&vdp.vram[usize::from(base)..]);
    vdp.end_frame(); // takes the interlace mode
    vdp.latch_frame_shape();
    vdp
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(384))]

    /// The run-based renderer shows what the per-dot model shows, for any
    /// memory, scroll, window, plane size, sprites and shadow/highlight.
    #[test]
    fn line_matches_the_per_dot_model(
        seed in any::<u64>(),
        regs in any::<[u8; 12]>(),
        line in 0u16..224,
        flags in any::<[bool; 2]>(),
        sprites in 0u8..40,
    ) {
        let [sparse, double] = flags;
        let mut vdp = random_vdp(seed, regs, sparse, double, sprites, line);
        let drawn = rows(&mut vdp, line);
        prop_assert_eq!(drawn.len(), if double { 2 } else { 1 });
        for (field, got) in drawn.iter().enumerate() {
            let y = if double { line * 2 + field as u16 } else { line };
            let want = model_row(&vdp, line, y, double);
            for x in 0..got.len() {
                prop_assert_eq!(got[x], want[x], "dot {} of row {}", x, y);
            }
        }
    }

    /// Drawing at line start and correcting for writes gives the same row as
    /// a line that had the final state from the start, when all writes come
    /// before the picture starts.
    #[test]
    fn hblank_writes_affect_the_whole_line(
        seed in any::<u64>(),
        regs in any::<[u8; 12]>(),
        writes in proptest::collection::vec((0usize..7, any::<u8>(), 0i32..=860), 1..8),
    ) {
        let mut regs = regs;
        regs[6] |= 0x04; // 2-cell V-scroll, which is not latched
        let mut early = random_vdp(seed, regs, true, false, 10, 50);
        let mut late = Vdp::new();
        late.restore(&early.snapshot());
        late.latch_frame_shape();
        let apply = |vdp: &mut Vdp, at_start: bool| {
            for &(what, value, at) in &writes {
                let at = if at_start { 0 } else { at };
                match what {
                    0..=2 => vdp.write_register(what + 2, value, at),
                    3 => vdp.write_register(7, value, at),
                    4 => vdp.cram_write(usize::from(value & 63), u16::from(value) * 0x101, at),
                    _ => vdp.vsram_write(usize::from(value) % 40, u16::from(value) * 5, at),
                }
            }
        };
        apply(&mut early, true);
        let want = row(&mut early, 50);

        late.next_sprites = [SpriteLine::EMPTY; 2];
        late.scanline = 49;
        late.draw_scanline(49);
        late.finish_scanline_to(&mut crate::vdp_color::NoScanlines);
        late.draw_scanline(50);
        apply(&mut late, false);
        prop_assert_eq!(finish(&mut late), want);
    }
}

// ---- Window ----

/// The usual status bar: a horizontal split of 0 and a vertical one of n.
#[test]
fn window_covers_whole_lines_above_the_vertical_split() {
    let mut vdp = scene();
    fill_row(&mut vdp, NT_A, 0, 1);
    fill_row(&mut vdp, NT_A, 1, 1);
    for cell in 0..128 {
        poke(&mut vdp, NT_WINDOW + cell * 2, 2);
    }
    vdp.write_register(0x12, 1, 0);
    let window = entry(&vdp, 2);
    let plane = entry(&vdp, 1);
    assert!(row(&mut vdp, 7).iter().all(|&p| p == window));
    assert!(row(&mut vdp, 8).iter().all(|&p| p == plane));
    // From the split down.
    vdp.write_register(0x12, 0x81, 0);
    assert!(row(&mut vdp, 7).iter().all(|&p| p == plane));
    assert!(row(&mut vdp, 8).iter().all(|&p| p == window));
}

/// Hardware bug: right of a left window, the partial column of a scrolled
/// plane A shows the column after it.
#[test]
fn partial_column_next_to_a_left_window_is_wrong() {
    let mut vdp = scene();
    for cell in 0..32 {
        poke(&mut vdp, NT_A + cell * 2, cell / 2 % 15 + 1); // a colour per column
    }
    vdp.write_register(0x11, 2, 0); // window over dots 0-31
    poke(&mut vdp, HSCROLL, 8);
    let shown = row(&mut vdp, 0);
    // Dots 32-39 belong to plane dots 24-31 (column 1), but show column 2.
    assert_eq!(shown[32], entry(&vdp, 3));
    assert_eq!(shown[40], entry(&vdp, 3));
    assert_eq!(shown[56], entry(&vdp, 4));
    // Without the window the column is right.
    vdp.write_register(0x11, 0, 0);
    assert_eq!(row(&mut vdp, 0)[32], entry(&vdp, 2));
}

// ---- Sprites ----

#[test]
fn an_earlier_sprite_hides_a_later_one_of_higher_priority() {
    let mut vdp = scene();
    sprite(&mut vdp, 0, 128, 128, 0, 1, 0x0001);
    sprite(&mut vdp, 1, 128, 128, 0, 0, 0x8002);
    assert_eq!(row(&mut vdp, 0)[0], entry(&vdp, 1));
    assert_ne!(vdp.read_status(0) & 0x0020, 0, "and they collide");

    // Even where a plane hides the front sprite.
    fill_row(&mut vdp, NT_A, 0, 0x8003);
    assert_eq!(row(&mut vdp, 0)[0], entry(&vdp, 3));
}

#[test]
fn the_sprite_at_the_pixel_limit_is_cut_to_whole_cells() {
    let mut vdp = scene();
    // Nine 32-dot sprites left of the screen use 288 of 320 dots, then a
    // 24-dot one 24 more. Only one cell of the last is left.
    for i in 0..9 {
        sprite(&mut vdp, i, 1, 128, 0x0C, i + 1, 0x0001);
    }
    sprite(&mut vdp, 9, 1, 128, 0x08, 10, 0x0001);
    sprite(&mut vdp, 10, 128, 128, 0x0C, 0, 0x0002);
    let shown = row(&mut vdp, 0);
    assert_eq!(shown[7], entry(&vdp, 2));
    assert_eq!(shown[8], entry(&vdp, 0));
    assert_eq!(vdp.read_status(0) & 0x0040, 0, "not an overflow");
}

/// A mask sprite works on the next line if this line ran out of pixels, even
/// as the first sprite there.
#[test]
fn a_full_line_lets_a_first_mask_sprite_work_on_the_next() {
    let mut vdp = scene();
    sprite(&mut vdp, 0, 0, 129, 0, 1, 0x0001); // mask on line 1 only
    sprite(&mut vdp, 1, 128, 128, 1, 2, 0x0002);
    for i in 2..13 {
        sprite(&mut vdp, i, 200, 128, 0x0C, i + 1, 0x0001);
    }
    sprite(&mut vdp, 13, 200, 300, 0, 0, 0);
    assert_eq!(row(&mut vdp, 0)[0], entry(&vdp, 2));
    assert_eq!(row(&mut vdp, 1)[0], entry(&vdp, 0), "masked");
    vdp.sprite_mask_carried = false;
    assert_eq!(
        row(&mut vdp, 1)[0],
        entry(&vdp, 2),
        "nothing before the mask"
    );
}

/// The VDP keeps its own copy of Y, size and link. Moving the table does not
/// reload it.
#[test]
fn moving_the_sprite_table_keeps_the_cached_part() {
    let mut vdp = scene();
    sprite(&mut vdp, 0, 128, 128, 0, 0, 0x0001);
    // 0xB800: attributes and X there, Y elsewhere.
    for (i, w) in [0x00F0, 0, 0x0002, 128].into_iter().enumerate() {
        poke(&mut vdp, 0xB800 + i as u16 * 2, w);
    }
    vdp.write_register(5, 0x5C, 0);
    assert_eq!(row(&mut vdp, 0)[0], entry(&vdp, 2));
    // A save state holds the copy; one from before it reads VRAM.
    let snap = vdp.snapshot();
    let mut restored = Vdp::new();
    restored.restore(&snap);
    assert_eq!(row(&mut restored, 0)[0], entry(&vdp, 2));
    let mut old = snap;
    old.sprite_cache.clear();
    old.next_sprites = None;
    restored.restore(&old);
    assert_eq!(row(&mut restored, 0)[0], entry(&vdp, 0));
    assert_eq!(row(&mut restored, 0x70)[0], entry(&vdp, 2));
}

/// Sprites are found one line ahead, so a table change shows a line later.
#[test]
fn sprite_table_writes_show_from_the_line_after_next() {
    let mut vdp = scene();
    sprite(&mut vdp, 0, 128, 128, 3, 0, 0x0001);
    vdp.begin_scanline(261);
    vdp.end_frame();
    vdp.begin_scanline(0);
    vdp.draw_scanline(0);
    sprite(&mut vdp, 0, 128, 300, 3, 0, 0x0001);
    assert_eq!(finish(&mut vdp)[0], entry(&vdp, 1));
    vdp.begin_scanline(1);
    vdp.draw_scanline(1);
    assert_eq!(finish(&mut vdp)[0], entry(&vdp, 1));
    vdp.begin_scanline(2);
    vdp.draw_scanline(2);
    assert_eq!(finish(&mut vdp)[0], entry(&vdp, 0));
}

// ---- Shadow / highlight ----

#[test]
fn a_transparent_priority_tile_keeps_the_dot_bright() {
    let mut vdp = scene();
    vdp.write_register(0x0C, 0x89, 0);
    fill_row(&mut vdp, NT_B, 0, 1);
    poke(&mut vdp, NT_A, 0x8000); // tile 0 with priority
    let shown = row(&mut vdp, 0);
    assert_eq!(shown[0], vdp_color::pixel(vdp.cram[1], NORMAL));
    assert_eq!(shown[8], vdp_color::pixel(vdp.cram[1], SHADOW));
}

#[test]
fn shadow_operators_respect_priority_and_sprite_order() {
    let mut vdp = scene();
    vdp.write_register(0x0C, 0x89, 0);
    fill_row(&mut vdp, NT_A, 0, 0x8001);
    // A low-priority operator behind a high-priority plane does nothing.
    sprite(&mut vdp, 0, 128, 128, 0, 1, 0x600F);
    // The sprite behind it stays hidden all the same.
    sprite(&mut vdp, 1, 128, 128, 0, 2, 0x8002);
    // A high-priority operator works.
    sprite(&mut vdp, 2, 136, 128, 0, 0, 0xE00F);
    let shown = row(&mut vdp, 0);
    assert_eq!(shown[0], vdp_color::pixel(vdp.cram[1], NORMAL));
    assert_eq!(shown[8], vdp_color::pixel(vdp.cram[1], SHADOW));
}

#[test]
fn sprite_colour_14_is_never_shadowed() {
    let mut vdp = scene();
    vdp.write_register(0x0C, 0x89, 0);
    sprite(&mut vdp, 0, 128, 128, 0, 1, 0x000E);
    sprite(&mut vdp, 1, 136, 128, 0, 0, 0x000D);
    let shown = row(&mut vdp, 0);
    assert_eq!(shown[0], vdp_color::pixel(vdp.cram[14], NORMAL));
    assert_eq!(shown[8], vdp_color::pixel(vdp.cram[13], SHADOW));
}

// ---- Changes during a line ----

/// Draws line 20 with `change` made while the beam is at dot 160.
fn split_at_160(vdp: &mut Vdp, change: impl FnOnce(&mut Vdp, u32)) -> Vec<Pixel> {
    vdp.begin_scanline(20);
    vdp.draw_scanline(20);
    change(vdp, tick_at(160));
    finish(vdp)
}

fn assert_split(shown: &[Pixel], left: Pixel, right: Pixel) {
    assert_ne!(left, right);
    assert_eq!(shown.iter().position(|&p| p != left), Some(160));
    assert!(shown[160..].iter().all(|&p| p == right));
}

#[test]
fn colour_change_shows_from_the_beam_on() {
    let mut vdp = scene();
    fill_row(&mut vdp, NT_A, 2, 1);
    let left = entry(&vdp, 1);
    let shown = split_at_160(&mut vdp, |vdp, at| {
        vdp.write_control(0xC002, 0);
        vdp.write_control(0x0000, 0);
        let _ = vdp.write_data(0x0E00, at);
    });
    assert_split(&shown, left, vdp_color::pixel(0x0E00, NORMAL));

    // Sprites too.
    let mut vdp = scene();
    for i in 0..10 {
        sprite(&mut vdp, i, 128 + i * 32, 148, 0x0C, (i + 1) % 10, 0x0010);
    }
    vdp.begin_scanline(19);
    vdp.draw_scanline(19);
    let _ = finish(&mut vdp);
    let shown = split_at_160(&mut vdp, |vdp, at| vdp.cram_write(1, 0x0E00, at as i32));
    assert_split(&shown, left, vdp_color::pixel(0x0E00, NORMAL));
}

#[test]
fn backdrop_change_shows_from_the_beam_on() {
    let mut vdp = scene();
    let shown = split_at_160(&mut vdp, |vdp, at| vdp.write_control(0x8705, at));
    assert_split(&shown, entry(&vdp, 0), entry(&vdp, 5));
}

#[test]
fn display_off_shows_the_backdrop_from_the_beam_on() {
    let mut vdp = scene();
    fill_row(&mut vdp, NT_A, 2, 1);
    let shown = split_at_160(&mut vdp, |vdp, at| vdp.write_control(0x8114, at));
    assert_split(&shown, entry(&vdp, 1), entry(&vdp, 0));
    // And on again: the line was drawn blank up to the beam.
    let shown = split_at_160(&mut vdp, |vdp, at| vdp.write_control(0x8154, at));
    assert_split(&shown, entry(&vdp, 0), entry(&vdp, 1));
}

#[test]
fn plane_base_change_shows_from_the_beam_on() {
    let mut vdp = scene();
    fill_row(&mut vdp, NT_A, 2, 1);
    fill_row(&mut vdp, 0x8000, 2, 2);
    let shown = split_at_160(&mut vdp, |vdp, at| vdp.write_control(0x8220, at));
    assert_split(&shown, entry(&vdp, 1), entry(&vdp, 2));
}

/// Whole-screen V-scroll and H-scroll are read once, at the start of the line.
#[test]
fn whole_screen_scroll_change_waits_for_the_next_line() {
    let mut vdp = scene();
    for r in 0..32 {
        fill_row(&mut vdp, NT_A, r, if r == 2 { 1 } else { 2 });
    }
    let (one, two) = (entry(&vdp, 1), entry(&vdp, 2));
    let shown = split_at_160(&mut vdp, |vdp, at| vdp.vsram_write(0, 64, at as i32));
    assert!(shown.iter().all(|&p| p == one));
    vdp.draw_scanline(21);
    assert!(finish(&mut vdp).iter().all(|&p| p == two));
}

#[test]
fn two_cell_vertical_scroll_change_shows_from_the_beam_on() {
    let mut vdp = scene();
    vdp.write_register(0x0B, 0x04, 0);
    for r in 0..32 {
        fill_row(&mut vdp, NT_A, r, if r == 2 { 1 } else { 2 });
    }
    let shown = split_at_160(&mut vdp, |vdp, at| {
        for column in 0..20 {
            vdp.vsram_write(column * 2, 64, at as i32);
        }
    });
    assert_split(&shown, entry(&vdp, 1), entry(&vdp, 2));
}

/// Turning the display on late in H-blank leaves time for only 128 dots of
/// sprites.
#[test]
fn display_enabled_late_in_hblank_limits_sprites() {
    for (at, visible) in [(300, 10), (600, 4)] {
        let mut vdp = scene();
        for i in 0..10 {
            sprite(&mut vdp, i, 128 + i * 32, 148, 0x0C, (i + 1) % 10, 0x0010);
        }
        vdp.begin_scanline(19);
        vdp.draw_scanline(19);
        let _ = finish(&mut vdp);
        vdp.write_control(0x8114, 0);
        vdp.begin_scanline(20);
        vdp.draw_scanline(20);
        vdp.write_control(0x8154, at);
        let one = entry(&vdp, 1);
        let shown = finish(&mut vdp);
        assert_eq!(shown.iter().filter(|&&p| p == one).count(), visible * 32);
    }
}

#[test]
fn width_change_on_line_0_applies_to_the_frame() {
    let mut vdp = scene();
    vdp.begin_scanline(0);
    vdp.draw_scanline(0);
    vdp.write_control(0x8C00, 0);
    assert_eq!(finish(&mut vdp).len(), 256);
    vdp.begin_scanline(1);
    vdp.draw_scanline(1);
    vdp.write_control(0x8C81, 0);
    assert_eq!(finish(&mut vdp).len(), 256, "the frame keeps its width");
}

/// Register 0 bit 2 clear keeps only the lowest bit of each colour level.
#[test]
fn palette_select_bit_clear_keeps_one_bit_per_level() {
    let mut vdp = scene();
    vdp.cram[0] = 0x0EC2;
    vdp.write_register(0, 0, 0);
    assert_eq!(row(&mut vdp, 0)[0], vdp_color::pixel(0x0202, NORMAL));
    vdp.write_register(0, 4, 0);
    assert_eq!(row(&mut vdp, 0)[0], vdp_color::pixel(0x0EC2, NORMAL));
}
