//! Sega Genesis VDP (Video Display Processor) — Yamaha YM7101.
//!
//! The VDP handles all video output: two scrollable tile planes (A and B),
//! a window plane, up to 80 sprites, and a DMA engine for bulk memory
//! transfers. Output resolution is 320x224 (NTSC H40 mode).
//!
//! Communication with the 68000 happens through two 16-bit ports:
//! - Data port (0xC00000): read/write VRAM, CRAM, VSRAM
//! - Control port (0xC00004): register writes, DMA setup, address setup
//!
//! The control port uses a two-word command sequence to set up the
//! destination and access type. This state machine is one of the
//! trickiest parts of Genesis emulation.

use crate::prelude::*;
use serde::{Deserialize, Serialize};

use crate::api::{FRAME_RGBA_BYTES_MAX, FRAME_WIDTH};
use crate::scheduler::Region;
use crate::timing::MASTER_TICKS_PER_LINE_H40;
use crate::vdp_color::{self, NoScanlines, Pixel, Scanline, ScanlineSink};
pub use crate::vdp_command::AccessType;
use crate::vdp_command::{self, CommandLatch, ControlWrite, DmaKind};
use crate::vdp_dma;
use crate::vdp_interlace::{self, FieldState, InterlaceMode};
use crate::vdp_pattern::{self, PatternRow};

/// Active display height in V28 mode (NTSC and PAL default).
const ACTIVE_HEIGHT_V28: usize = 224;
/// Active display height in V30 mode (PAL only, reg 0x01 bit 3 set).
const ACTIVE_HEIGHT_V30: usize = 240;

/// Number of distinct 8-bit `HCounter` values across one H40 (320px) line.
///
/// The counter runs `0x00..=0xB6` (183 values) then jumps to `0xE4..=0xFF`
/// (28 values): 183 + 28 = 211. Source: Charles MacDonald, "Sega Genesis VDP
/// documentation" (genvdp.txt), and the Kabuto hardware notes mirrored at
/// <https://plutiedev.com/mirror/kabuto-hardware-notes> (both give H40 `HCounter`
/// `0x00-0xB6, 0xE4-0xFF`).
const HCOUNTER_STEPS_H40: u64 = 211;

/// Number of distinct 8-bit `HCounter` values across one H32 (256px) line.
///
/// The counter runs `0x00..=0x93` (148 values) then jumps to `0xE9..=0xFF`
/// (23 values): 148 + 23 = 171. Same sources as [`HCOUNTER_STEPS_H40`] (H32
/// `HCounter` `0x00-0x93, 0xE9-0xFF`).
const HCOUNTER_STEPS_H32: u64 = 171;

/// Maps an intra-line master-tick offset to the documented 8-bit `HCounter` value.
///
/// `offset_ticks` is the beam's position within the current scanline, measured
/// in master-clock ticks from the line's start (`0..MASTER_TICKS_PER_LINE_H40`).
/// The returned value follows the hardware `HCounter` progression with its
/// mid-line jump:
/// - H40: `0x00..=0xB6` then `0xE4..=0xFF`
/// - H32: `0x00..=0x93` then `0xE9..=0xFF`
///
/// Source: Charles MacDonald "Sega Genesis VDP documentation" (genvdp.txt) and
/// the Kabuto hardware notes (plutiedev.com/mirror/kabuto-hardware-notes).
///
/// Granularity note: on this emulator the offset is sampled at 68000
/// instruction boundaries (the CPU steps whole instructions), so the returned H
/// value advances in per-instruction steps rather than per-dot. That is
/// sufficient to represent the counter's monotonic rise and the mid-line jump
/// for HV-based RNG / raster timing.
fn hcounter_from_offset(offset_ticks: u64, h40: bool) -> u8 {
    let (steps, visible_max, jump_start): (u64, u64, u64) = if h40 {
        (HCOUNTER_STEPS_H40, 0xB6, 0xE4)
    } else {
        (HCOUNTER_STEPS_H32, 0x93, 0xE9)
    };
    // Clamp so an offset exactly at (or past) the line length maps to the final
    // dot (0xFF) rather than overflowing into the next line's range.
    let clamped = offset_ticks.min(MASTER_TICKS_PER_LINE_H40 - 1);
    // Linear map: dot index 0..steps across the whole line.
    let dot = (clamped * steps) / MASTER_TICKS_PER_LINE_H40; // 0..=steps-1
    if dot <= visible_max {
        dot as u8
    } else {
        // Past the jump: continue from `jump_start` up through 0xFF.
        (dot - visible_max - 1 + jump_start) as u8
    }
}

/// VRAM size in bytes.
pub const VRAM_SIZE: usize = 0x10000; // 64KB
/// Number of CRAM entries (9-bit RGB color values stored as u16).
pub const CRAM_ENTRIES: usize = 64; // 4 palettes x 16 colors
/// Number of VSRAM entries (vertical scroll values).
pub const VSRAM_ENTRIES: usize = 40;
/// Number of VDP registers.
pub const VDP_REGISTER_COUNT: usize = 24;

/// Saved state of the control-port pending flag.
///
/// The latch itself is [`CommandLatch`]; this is its save-state form, kept
/// from before the latch existed so old save states still load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlState {
    /// Waiting for the first command word.
    Idle,
    /// A first word was written and the latch waits for the second. The word
    /// is replayed on restore: [`CommandLatch::pending_first_word`] makes
    /// that exact for new save states, and for old ones (which stored the
    /// word before applying it) it applies it.
    PendingSecond(u16),
}

/// DMA mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DmaMode {
    /// 68K to VRAM/CRAM/VSRAM transfer.
    MemoryToVram,
    /// VRAM fill.
    Fill,
    /// VRAM to VRAM copy.
    Copy,
}

/// Serializable VDP snapshot.
///
/// Captures the complete deterministic VDP state (everything except the RGBA
/// framebuffer, which is re-derived by rendering). This is used both for save
/// states and for time-travel rewind, so it must be complete enough that
/// `Vdp::restore` reproduces bit-identical subsequent emulation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VdpSnapshot {
    pub vram: Vec<u8>,
    pub cram: Vec<u16>,
    pub vsram: Vec<u16>,
    pub registers: Vec<u8>,
    pub control_state: ControlState,
    pub address: u16,
    pub scanline: u16,
    pub dot: u16,
    pub auto_increment: u16,
    pub access_type: Option<AccessType>,
    pub in_vblank: bool,
    pub in_hblank: bool,
    pub dma_pending: bool,
    pub dma_fill_pending: bool,
    pub h_interrupt_counter: i16,
    pub h_interrupt_pending: bool,
    pub control_code: u8,
    /// Current interlaced field is odd (status bit 4).
    pub odd_frame: bool,
    /// Latched V-interrupt-pending (VIP) flag — see [`Vdp::vint_pending`].
    pub vint_pending: bool,
    /// Remaining CPU cycles for which the DMA-busy status bit stays asserted
    /// and the 68000 is held off the bus — see [`Vdp::dma_busy_cpu_cycles`].
    pub dma_busy_cpu_cycles: u32,
    /// Console region. Selects PAL V-counter wrap and enables V30 (240-line)
    /// mode. Defaults to NTSC for save states written before region support.
    #[serde(default)]
    pub region: Region,
    /// Latched sprite-overflow status flag (status bit 6) — set during sprite
    /// rendering when the per-line sprite count or dot budget is exceeded,
    /// cleared when the status register is read.
    #[serde(default)]
    pub sprite_overflow: bool,
    /// Latched sprite-collision status flag (status bit 5) — set when two
    /// non-transparent sprite pixels overlap on a line, cleared when the status
    /// register is read.
    #[serde(default)]
    pub sprite_collision: bool,
    /// Whether the PREVIOUS scanline overflowed its sprite budget. Consumed by
    /// the X=0 sprite-masking "Mode 2" exception (see `render_sprites_on_line`).
    #[serde(default)]
    pub prev_line_sprite_overflow: bool,
    /// Number of entries currently queued in the VDP write FIFO (0..=4). Drives
    /// the FIFO-empty (status bit 9) and FIFO-full (status bit 8) bits.
    #[serde(default)]
    pub fifo_len: u8,
    /// CPU cycles remaining until the next FIFO slot drains an entry.
    #[serde(default)]
    pub fifo_drain_counter: u16,
    /// The control port's A15-A14 latch (see [`CommandLatch::addr_latch`]).
    /// `None` in save states written before the latch existed; restore then
    /// takes it from `address`.
    #[serde(default)]
    pub addr_latch: Option<u16>,
    /// Interlace scan mode taken at the last frame boundary (see
    /// [`Vdp::interlace_mode`]). `None` in save states written before it was
    /// latched; restore then decodes it from register 0x0C.
    #[serde(default)]
    pub interlace: Option<InterlaceMode>,
    /// The last four words written to the VDP bus, the FIFO's data (see
    /// [`Vdp::fifo_words`]). Zero in save states written before it existed.
    #[serde(default)]
    pub fifo_words: [u16; 4],
    /// Slot of `fifo_words` the next bus write fills (0..=3).
    #[serde(default)]
    pub fifo_index: u8,
}

/// Maximum sprites evaluated per frame (H40 mode).
const MAX_SPRITES_TOTAL_H40: usize = 80;
/// Maximum sprites per scanline in H40 mode.
const MAX_SPRITES_PER_LINE_H40: usize = 20;
/// Maximum sprites evaluated per frame (H32 mode).
const MAX_SPRITES_TOTAL_H32: usize = 64;
/// Maximum sprites per scanline in H32 mode.
const MAX_SPRITES_PER_LINE_H32: usize = 16;

// VDP register 0x0C (mode register 4) horizontal resolution select bits.
/// RS0 (bit 0) — horizontal resolution select, low bit.
const RS0: u8 = 0x01;
/// RS1 (bit 7) — horizontal resolution select, high bit.
const RS1: u8 = 0x80;

/// A single render-relevant state change recorded mid-scanline.
///
/// See [`LineEvent`]. `Register` carries the register index and its new 8-bit
/// value; `Cram`/`Vsram` carry the entry index and the already-masked value;
/// `Hscroll` carries the plane (0 = A, 1 = B) and the new horizontal-scroll word
/// (as written to the plane's HSCROLL slot in VRAM for this line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineChange {
    Register { reg: u8, value: u8 },
    Cram { index: u8, value: u16 },
    Vsram { index: u8, value: u16 },
    Hscroll { plane: u8, value: u16 },
}

/// A mid-line register/memory change recorded during the current scanline,
/// tagged with the beam dot (pixel column) at which it took effect.
///
/// Events are appended in ascending `dot` order because the 68000 executes
/// instructions in beam order across the line, so the recording path never
/// needs to sort. Transient per-line state — never serialized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LineEvent {
    dot: u16,
    change: LineChange,
}

/// Start-of-line snapshot of the render-relevant state, captured lazily on the
/// first recorded [`LineEvent`] of a scanline (before that write mutates the
/// live state). The span renderer replays from this baseline, applying each
/// event at its dot, so the pixels left of an event reflect the pre-write state
/// and the pixels right of it reflect the post-write state.
///
/// Transient per-line state — never serialized (not part of [`VdpSnapshot`]).
#[derive(Debug, Clone, Copy)]
struct LineBaseline {
    registers: [u8; VDP_REGISTER_COUNT],
    cram: [u16; CRAM_ENTRIES],
    vsram: [u16; VSRAM_ENTRIES],
    hscroll: (i16, i16),
}

/// One decoded pattern row of a plane or window cell, as the span renderer
/// caches it between neighbouring pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CellRow {
    /// Masked nametable address and row in the cell this row was decoded
    /// for, or [`Self::INVALID`].
    key: u32,
    /// The packed pattern row (see [`vdp_pattern`]), left to right on screen
    /// (horizontal flip already applied).
    pixels: PatternRow,
    /// First CRAM entry of the cell's palette (0, 16, 32 or 48).
    palette_base: u8,
    /// The nametable entry's priority bit.
    priority: bool,
}

impl CellRow {
    /// A key no cell row has (keys are below 2^20).
    const INVALID: u32 = u32::MAX;
    /// An empty cache.
    const EMPTY: Self = Self {
        key: Self::INVALID,
        pixels: 0,
        palette_base: 0,
        priority: false,
    };

    /// The cache key of nametable address `nt_addr` (below 64 KB) and row
    /// `row_in_cell` (below 16).
    const fn key(nt_addr: usize, row_in_cell: u8) -> u32 {
        (nt_addr as u32) | ((row_in_cell as u32) << 16)
    }
}

/// Draws pixels `col..col + run` of a decoded cell row at screen `x..x + run`
/// over the layers below: a non-transparent pixel wins when its priority
/// level (1 low, 2 high) is at least the level already there.
///
/// A run whose pixels are all transparent draws nothing and is skipped with
/// one test (`run_bits` is zero exactly then, proved in
/// `verus/vdp_pattern.rs`): on real games most of the foreground plane is
/// transparent tile 0.
#[inline]
fn composite_cell_run(
    row: &CellRow,
    col: u16,
    x: u16,
    run: u16,
    palette: &[Pixel; CRAM_ENTRIES],
    pixel_color: &mut [Pixel; 320],
    pixel_priority: &mut [u8; 320],
) {
    // `col < 8` and `1 <= run <= 8 - col` (a run never leaves its cell).
    let mut bits = vdp_pattern::run_bits(row.pixels, col as u8, run as u8);
    if bits == 0 {
        return;
    }
    let pri_level = if row.priority { 2 } else { 1 };
    let (x, run) = (usize::from(x), usize::from(run));
    let colors = &mut pixel_color[x..x + run];
    let priorities = &mut pixel_priority[x..x + run];
    for (color, priority) in colors.iter_mut().zip(priorities) {
        let index = vdp_pattern::top(bits);
        bits = vdp_pattern::next(bits);
        if index != 0 && pri_level >= *priority {
            *color = palette[usize::from(row.palette_base + index)];
            *priority = pri_level;
        }
    }
}

/// The VDP.
pub struct Vdp {
    /// 64KB Video RAM.
    vram: [u8; VRAM_SIZE],
    /// Color RAM — 64 entries of 9-bit RGB (stored in lower 9 bits of u16).
    cram: [u16; CRAM_ENTRIES],
    /// Vertical scroll RAM — per-column vertical scroll offsets.
    vsram: [u16; VSRAM_ENTRIES],
    /// VDP registers (24 registers, 8-bit each).
    registers: [u8; VDP_REGISTER_COUNT],
    /// Control-port command latch: pending flag, code and address registers.
    command: CommandLatch,
    /// Auto-increment value (register 0x0F).
    auto_increment: u16,
    /// Current scanline (0-261 NTSC, 0-312 PAL).
    scanline: u16,
    /// Current dot within scanline.
    dot: u16,
    /// Console region (NTSC/PAL). Governs the V-counter wrap and whether V30
    /// (240-line) mode is available.
    region: Region,
    /// RGBA framebuffer, or empty when RGBA output is off
    /// ([`Vdp::set_rgba_output`]). When on it is physically sized to the
    /// maximum (H40 width × doubled V30 height) so neither an H32↔H40 width
    /// change nor a V28↔V30 or interlace change ever reallocates. Only the
    /// active `frame_width × framebuffer_height()` prefix (packed at the latched
    /// width stride) is rendered and returned by [`Vdp::framebuffer`].
    framebuffer: Vec<u8>,
    /// Active display width (in pixels) latched for the current frame.
    ///
    /// Horizontal mode can change mid-frame if a game writes reg 0x0C between
    /// scanlines, but a single frame must use ONE consistent stride to stay
    /// coherent. This is captured once at the start of each frame (scanline 0 of
    /// `render_scanline`) and used as both the writeback stride and the returned
    /// framebuffer length for that whole frame; a mode change only takes effect
    /// at the next frame boundary. This is a per-frame derived cache recomputed
    /// every frame (and from the registers on `restore`), NOT persistent state,
    /// so it is intentionally excluded from `VdpSnapshot`.
    frame_width: u16,
    /// Active display height (224 V28 / 240 PAL V30) latched for the current
    /// frame (REG-2).
    ///
    /// Genesis Plus GX applies a V28/V30 change (reg 0x01 bit 3) only at the
    /// next frame boundary (`bitmap.viewport.changed |= 2`, taken in
    /// `system_frame_gen`). This is captured at the start of line 0 in
    /// [`Vdp::begin_scanline`], before that line's CPU time, and every user of
    /// the frame's shape reads it: the framebuffer height, the render loop, the
    /// H-interrupt counter's VBlank reload window, the window plane's bottom
    /// edge, and the core's VBlank entry line. Like `frame_width` it is a
    /// per-frame derived cache, recomputed on `restore` and not serialized.
    frame_height: u16,
    /// Whether the framebuffer being rendered holds an interlace mode 2 frame
    /// (both fields woven at double vertical resolution).
    ///
    /// Like `frame_width`, this is captured at scanline 0 of `render_scanline`
    /// (from `field`, which the frame boundary already set) and describes the
    /// framebuffer contents. It is kept apart from `field` because the frame
    /// boundary that takes the next frame's mode runs before the frontend
    /// reads the finished frame. It is a derived cache, not serialized.
    frame_interlace_double: bool,
    /// V-blank flag.
    in_vblank: bool,
    /// H-blank flag.
    in_hblank: bool,
    /// DMA pending flag — set when a control port write triggers DMA.
    dma_pending: bool,
    /// DMA fill pending — the next data port write supplies the fill value.
    dma_fill_pending: bool,
    /// H-interrupt counter (reloaded from register 0x0A each frame).
    h_interrupt_counter: i16,
    /// H-interrupt pending flag — set when counter expires and H-int is enabled.
    h_interrupt_pending: bool,
    /// Interlace scan mode and current field, taken at each frame boundary
    /// (see [`vdp_interlace`]).
    field: FieldState,
    /// Latched V-interrupt-pending (VIP) flag.
    ///
    /// The VDP raises this at the start of V-blank when the V-interrupt is
    /// enabled and holds it until the level-6 interrupt is actually taken by
    /// the 68000. Because the 68000 may be inside a mask-7 critical section at
    /// the instant V-blank begins, delivering the interrupt as a one-shot at
    /// that scanline would silently drop it (SGDK disables interrupts during
    /// boot for several frames). Latching it so it is taken as soon as the CPU
    /// mask falls below 6 matches the level-triggered IPL lines on hardware and
    /// is what lets SGDK's V-blank-driven tilemap/DMA path make progress.
    vint_pending: bool,
    /// Remaining CPU cycles for which a DMA holds the bus.
    ///
    /// While this is non-zero the DMA-busy status bit (bit 1) reads as set and
    /// the 68000 is stalled off the bus, matching hardware where a 68K→VRAM
    /// DMA / VRAM fill / VRAM copy freezes the CPU for the transfer's duration.
    /// It is decremented as CPU cycles elapse and reaches zero when the
    /// transfer completes.
    dma_busy_cpu_cycles: u32,

    // ---- Sprite overflow / collision (persistent, read-to-clear) ----
    //
    /// Latched sprite-overflow flag (status bit 6). Set during sprite rendering
    /// when a line exceeds the per-line sprite COUNT limit (20 H40 / 16 H32) or
    /// the per-line sprite pixel-DOT budget (320 H40 / 256 H32). Cleared when
    /// the status register is read (read-to-clear).
    sprite_overflow: bool,
    /// Latched sprite-collision flag (status bit 5). Set when two non-transparent
    /// sprite pixels would occupy the same screen position on a line. Cleared
    /// when the status register is read (read-to-clear).
    sprite_collision: bool,
    /// Whether the PREVIOUS scanline overflowed its sprite budget. The X=0
    /// sprite-masking "Mode 2" exception consults this (see
    /// [`Vdp::render_sprites_on_line`]); it is updated at the end of each line so
    /// the current line always sees the previous line's value.
    prev_line_sprite_overflow: bool,

    // ---- Write FIFO (persistent status/timing; data write is instant) ----
    //
    /// Number of entries queued in the VDP write FIFO (0..=4). The FIFO models
    /// write back-pressure timing and the empty/full status bits ONLY; the
    /// underlying VRAM/CRAM/VSRAM write is still applied instantly (see
    /// [`Vdp::write_data`]), a deliberate documented approximation that keeps
    /// memory contents and read-back deterministic.
    fifo_len: u8,
    /// The last four words written to the VDP bus (data port and 68000 DMA),
    /// as the write FIFO's four entries hold them. GPGX keeps the same ring
    /// (`fifo[]`, `fifo_idx`): a VRAM fill takes its byte from the newest entry
    /// and a CRAM/VSRAM fill takes the oldest one. Serialized.
    fifo_words: [u16; 4],
    /// Slot of `fifo_words` the next bus write fills; the oldest entry.
    fifo_index: u8,
    /// CPU cycles remaining until the next FIFO slot drains one queued entry.
    fifo_drain_counter: u16,
    /// Extra CPU cycles the 68000 owes because a data-port write found the FIFO
    /// full and was stalled off the bus. Accumulated by [`Vdp::write_data`] and
    /// drained by the core after the instruction completes. Transient (per
    /// instruction), so it is NOT part of [`VdpSnapshot`].
    pending_write_stall: u32,

    // ---- Mid-line raster recording (transient per-line state) ----
    //
    // These three fields implement TRUE mid-line raster: a register/CRAM/VSRAM/
    // HSCROLL write that lands part-way through an active scanline splits the
    // line so the pixels left of the write use the old state and the pixels
    // right of it use the new state. They are reset every scanline in
    // `begin_scanline` and are deliberately NOT part of `VdpSnapshot` (like
    // `frame_width`, they are per-line derived state, so save/rewind stays
    // byte-identical).
    /// Mid-line changes recorded during the current line, in ascending dot order.
    /// Empty on the overwhelmingly common line (fast render path).
    line_events: Vec<LineEvent>,
    /// Start-of-line snapshot, captured lazily on the first recorded event of a
    /// line. `None` until (and unless) a mid-line event is recorded.
    line_baseline: Option<LineBaseline>,
    /// True while an active, display-enabled line is being executed, so timed
    /// CPU writes on that line get recorded as [`LineEvent`]s.
    recording_line: bool,
}

impl Vdp {
    /// Creates a new VDP in its power-on state.
    #[must_use]
    pub fn new() -> Self {
        Self::with_rgba_output(true)
    }

    /// Creates a VDP in its power-on state, with the RGBA framebuffer
    /// allocated only if `rgba` is set ([`Vdp::set_rgba_output`]).
    #[must_use]
    #[allow(clippy::large_stack_arrays)] // one-time power-on allocation of VRAM
    #[allow(clippy::large_stack_frames)]
    pub fn with_rgba_output(rgba: bool) -> Self {
        Self {
            vram: [0; VRAM_SIZE],
            cram: [0; CRAM_ENTRIES],
            vsram: [0; VSRAM_ENTRIES],
            registers: [0; VDP_REGISTER_COUNT],
            command: CommandLatch::new(),
            auto_increment: 0,
            scanline: 0,
            dot: 0,
            region: Region::Ntsc,
            framebuffer: if rgba {
                vec![0; FRAME_RGBA_BYTES_MAX]
            } else {
                Vec::new()
            },
            frame_width: FRAME_WIDTH as u16,
            frame_height: ACTIVE_HEIGHT_V28 as u16,
            frame_interlace_double: false,
            in_vblank: false,
            in_hblank: false,
            dma_pending: false,
            dma_fill_pending: false,
            h_interrupt_counter: 0,
            h_interrupt_pending: false,
            field: FieldState::new(),
            vint_pending: false,
            dma_busy_cpu_cycles: 0,
            sprite_overflow: false,
            sprite_collision: false,
            prev_line_sprite_overflow: false,
            fifo_len: 0,
            fifo_words: [0; 4],
            fifo_index: 0,
            fifo_drain_counter: 0,
            pending_write_stall: 0,
            line_events: Vec::new(),
            line_baseline: None,
            recording_line: false,
        }
    }

    /// Returns to the power-on state in place. The RGBA framebuffer keeps
    /// its on/off setting and its allocation, cleared to zero, so a power
    /// cycle never allocates.
    pub fn power_cycle(&mut self) {
        let mut framebuffer = core::mem::take(&mut self.framebuffer);
        framebuffer.fill(0);
        let mut line_events = core::mem::take(&mut self.line_events);
        line_events.clear();
        *self = Self::with_rgba_output(false);
        self.framebuffer = framebuffer;
        self.line_events = line_events;
    }

    /// Returns the length in bytes of the active framebuffer for the current
    /// frame: `frame_width * framebuffer_height() * 4`. The width is the latched
    /// native display width (320 in H40, 256 in H32); the height is the latched
    /// 224 (V28) or 240 (PAL V30), doubled in interlace mode 2. Both dimensions
    /// are packed at the latched width stride.
    #[must_use]
    const fn framebuffer_len(&self) -> usize {
        self.frame_width as usize * self.framebuffer_height() * 4
    }

    /// Physical output height of the current frame's framebuffer, in pixels.
    /// Equals [`Vdp::frame_height`] normally, doubled when interlace mode 2
    /// (LSM=0b11, reg 0x0C bits 2:1) is latched for this frame (both fields
    /// woven into one buffer). Mirrors the per-frame non-serialized `frame_width`
    /// cache: latched at frame start so it is stable for the whole frame.
    #[inline]
    #[must_use]
    pub const fn framebuffer_height(&self) -> usize {
        if self.frame_interlace_double {
            self.frame_height as usize * 2
        } else {
            self.frame_height as usize
        }
    }

    /// Returns a reference to the active RGBA framebuffer for the current frame.
    ///
    /// The slice covers exactly the current active display area
    /// (`frame_width × frame_height()`): 320×224 in H40/V28, 256×224 in H32/V28,
    /// or 320×240 in H40/PAL-V30. It is packed with a row stride equal to the
    /// latched active width (not the physical 320-wide allocation), and the
    /// backing buffer is always allocated at the 320×240 maximum, so only the
    /// active prefix is exposed.
    ///
    /// Empty while RGBA output is off ([`Vdp::set_rgba_output`]).
    #[must_use]
    pub fn framebuffer(&self) -> &[u8] {
        if self.framebuffer.is_empty() {
            &[]
        } else {
            &self.framebuffer[..self.framebuffer_len()]
        }
    }

    /// Turns the RGBA framebuffer on or off. Off frees its 600 KB and skips
    /// the RGBA conversion; rendered lines still reach a [`ScanlineSink`]
    /// (see [`Vdp::render_scanline_to`]). Turning it back on allocates a
    /// cleared buffer, which fills in as the next frame renders. On by default.
    pub fn set_rgba_output(&mut self, on: bool) {
        if on == self.rgba_output() {
            return;
        }
        self.framebuffer = if on {
            vec![0; FRAME_RGBA_BYTES_MAX]
        } else {
            Vec::new()
        };
    }

    /// Whether the RGBA framebuffer is kept ([`Vdp::set_rgba_output`]).
    #[must_use]
    pub const fn rgba_output(&self) -> bool {
        !self.framebuffer.is_empty()
    }

    /// Returns the width (in pixels) of the framebuffer returned by
    /// [`Vdp::framebuffer`] for the current frame.
    ///
    /// This is the latched per-frame width (320 in H40, 256 in H32), which
    /// matches the packed stride of the framebuffer slice. A mid-frame reg 0x0C
    /// write does not change it until the next frame boundary — so this is the
    /// value a frontend must size its output buffer to.
    #[must_use]
    pub const fn display_width(&self) -> u16 {
        self.frame_width
    }

    /// Console region (NTSC/PAL).
    #[must_use]
    pub const fn region(&self) -> Region {
        self.region
    }

    /// True when configured for a 50 Hz PAL region.
    #[must_use]
    pub const fn is_pal(&self) -> bool {
        self.region.is_pal()
    }

    /// Sets the console region. Governs the V-counter wrap and V30 availability.
    pub const fn set_region(&mut self, region: Region) {
        self.region = region;
    }

    /// Active display height in scanlines selected by the registers right now,
    /// derived purely from the region and reg 0x01 bit 3 (M2 / V30 select): 240
    /// lines in PAL V30 mode, otherwise 224 (V28). V30 is only valid on PAL
    /// hardware; on NTSC the bit is ignored.
    ///
    /// A change takes effect at the next frame boundary: the frame in progress
    /// uses [`Vdp::frame_height`].
    #[must_use]
    pub const fn active_height(&self) -> usize {
        if self.is_pal() && (self.registers[0x01] & 0x08 != 0) {
            ACTIVE_HEIGHT_V30
        } else {
            ACTIVE_HEIGHT_V28
        }
    }

    /// Active display height latched for the frame in progress (224 or 240).
    ///
    /// Taken from [`Vdp::active_height`] at the start of line 0, so a V28/V30
    /// switch written mid-frame changes neither the VBlank line nor the
    /// framebuffer height until the next frame, as in Genesis Plus GX.
    #[must_use]
    pub const fn frame_height(&self) -> u16 {
        self.frame_height
    }

    /// Returns the current scanline.
    #[must_use]
    pub const fn scanline(&self) -> u16 {
        self.scanline
    }

    /// Returns true if in vertical blanking interval.
    #[must_use]
    pub const fn in_vblank(&self) -> bool {
        self.in_vblank
    }

    /// Returns true if an H-interrupt is pending delivery to the CPU.
    #[must_use]
    pub const fn h_interrupt_pending(&self) -> bool {
        self.h_interrupt_pending
    }

    /// Clears the pending H-interrupt flag after the CPU acknowledges it.
    pub const fn clear_h_interrupt(&mut self) {
        self.h_interrupt_pending = false;
    }

    /// Writes to the VDP control port.
    ///
    /// Handles the two-word command sequence and register writes.
    ///
    /// `dot` is the intra-line beam position (pixel column) of a timed live-CPU
    /// write: `Some(x)` records a mid-line register change when the current line
    /// is being recorded (see [`Vdp::record_dot`]); `None` is an untimed write
    /// (DMA, debug, interrupt-handler / between-lines delivery) that applies
    /// globally and records nothing.
    pub fn write_control(&mut self, value: u16, dot: Option<u16>) {
        let dma_enabled = self.registers[1] & 0x10 != 0;
        match self.command.write(value, dma_enabled, self.registers[0x17]) {
            ControlWrite::Register { reg, data } => {
                let reg = usize::from(reg);
                if reg < VDP_REGISTER_COUNT {
                    // LAZY BASELINE: `self.registers` still holds the
                    // start-of-line value for this register (this write has
                    // not applied yet), so snapshot the baseline BEFORE
                    // mutating, then record the change at its dot.
                    if let Some(x) = self.record_dot(dot) {
                        self.record_change(
                            x,
                            LineChange::Register {
                                reg: reg as u8,
                                value: data,
                            },
                        );
                    }
                    self.registers[reg] = data;
                    if reg == 0x0F {
                        self.auto_increment = u16::from(data);
                    }
                }
            }
            ControlWrite::FirstWord | ControlWrite::SecondWord { dma: None } => {}
            // 68K-to-VDP DMA: executed by the caller (`run_dma`).
            ControlWrite::SecondWord {
                dma: Some(DmaKind::Memory),
            } => self.dma_pending = true,
            // VRAM fill: started by the next data-port write.
            ControlWrite::SecondWord {
                dma: Some(DmaKind::Fill),
            } => self.dma_fill_pending = true,
            // VRAM copy: runs at once; no data-port write.
            ControlWrite::SecondWord {
                dma: Some(DmaKind::Copy),
            } => self.execute_dma_copy(),
        }
    }

    /// Writes one word to the memory the code register targets, at the
    /// command address, decoded as GPGX does (see [`crate::vdp_command`]).
    /// Used by the data port and by 68K-to-VDP DMA.
    const fn bus_write(&mut self, value: u16) {
        self.fifo_words[self.fifo_index as usize] = value;
        self.fifo_index = (self.fifo_index + 1) & 3;
        let addr = self.command.address();
        match self.command.access() {
            Some(AccessType::VramWrite) => {
                let index = vdp_command::vram_word_addr(addr);
                let [hi, lo] = vdp_command::vram_write_data(addr, value).to_be_bytes();
                self.vram[index] = hi;
                self.vram[index + 1] = lo;
            }
            Some(AccessType::CramWrite) => {
                self.cram[vdp_command::cram_index(addr)] = value & 0x0EEE; // 0BBB0GGG0RRR
            }
            Some(AccessType::VsramWrite) => {
                if let Some(index) = vdp_command::vsram_write_index(addr) {
                    self.vsram[index] = value & 0x07FF; // 11-bit scroll value
                }
            }
            _ => {}
        }
    }

    /// Writes to the VDP data port.
    ///
    /// `dot` has the same meaning as in [`Vdp::write_control`]: `Some(x)` is a
    /// timed live-CPU write whose CRAM / VSRAM / (per-line HSCROLL-slot) VRAM
    /// change is recorded as a mid-line event; `None` applies globally without
    /// recording.
    ///
    /// Returns the extra CPU cycles the 68000 must stall because the write FIFO
    /// was full when this data-port write arrived (0 on the common non-full
    /// path). The value is also accumulated into `pending_write_stall` so the
    /// core can charge it after the instruction even when the caller ignores the
    /// return value.
    pub fn write_data(&mut self, value: u16, dot: Option<u16>) -> u32 {
        // A data-port access ends any half-written command.
        self.command.clear_pending();

        // Check if this data write triggers a DMA fill. As in GPGX the word is
        // first written normally, then the fill runs. The fill is charged via
        // the DMA-busy cycle budget, not the FIFO timing, so no stall here.
        if self.dma_fill_pending {
            self.dma_fill_pending = false;
            self.bus_write(value);
            self.command.advance(self.auto_increment);
            self.execute_dma_fill();
            return 0;
        }

        // Each data-port write enqueues one FIFO entry; if the FIFO was full the
        // CPU is stalled until a slot drains. The data itself is still written
        // instantly below (documented approximation — see the FIFO section).
        let stall = self.fifo_push(self.in_blanking());
        self.pending_write_stall = self.pending_write_stall.saturating_add(stall);

        // Record a mid-line change BEFORE the write mutates the live state (the
        // lazy baseline must see the start-of-line values).
        if let Some(x) = self.record_dot(dot) {
            let addr = self.command.address();
            match self.command.access() {
                // A VRAM write only produces a mid-line split if it lands on
                // this line's HSCROLL slot (plane A / B); ordinary nametable /
                // tile-data VRAM writes are applied to `self.vram` immediately
                // and thus already visible to the whole line's plane fetch
                // (out of scope for the span model).
                Some(AccessType::VramWrite) => {
                    if let Some(plane) = self.hscroll_slot_plane(self.scanline, addr) {
                        self.record_change(x, LineChange::Hscroll { plane, value });
                    }
                }
                Some(AccessType::CramWrite) => {
                    self.record_change(
                        x,
                        LineChange::Cram {
                            index: vdp_command::cram_index(addr) as u8,
                            value: value & 0x0EEE,
                        },
                    );
                }
                Some(AccessType::VsramWrite) => {
                    if let Some(index) = vdp_command::vsram_write_index(addr) {
                        self.record_change(
                            x,
                            LineChange::Vsram {
                                index: index as u8,
                                value: value & 0x07FF,
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        self.bus_write(value);
        self.command.advance(self.auto_increment);
        stall
    }

    /// Returns the recordable beam dot for a timed write, or `None` when the
    /// write must not be recorded.
    ///
    /// A change is recorded only when (a) the write is timed (`dot` is `Some`),
    /// (b) the current line is actively recording (an active, display-enabled
    /// line — see [`Vdp::begin_scanline`]), and (c) the dot lies strictly inside
    /// the active display (`1..width`). Dot 0 (and the line edges) are excluded:
    /// a write there is indistinguishable from a start-of-line / hblank write
    /// and applying it as the baseline is already correct.
    #[inline]
    fn record_dot(&self, dot: Option<u16>) -> Option<u16> {
        let x = dot?;
        if self.recording_line && x >= 1 && x < self.screen_width() {
            Some(x)
        } else {
            None
        }
    }

    /// Records a mid-line change at beam dot `x`: captures the start-of-line
    /// baseline (once per line) and appends the event. Must be called BEFORE the
    /// triggering write mutates the live state, so the lazy baseline snapshots the
    /// true start-of-line values (see [`Vdp::capture_line_baseline`]).
    fn record_change(&mut self, x: u16, change: LineChange) {
        self.capture_line_baseline();
        self.line_events.push(LineEvent { dot: x, change });
    }

    /// Captures the start-of-line baseline on the first recorded event of a line.
    ///
    /// Must be called BEFORE the triggering write mutates `self.registers` /
    /// `self.cram` / `self.vsram` / the HSCROLL VRAM slot, so the snapshot holds
    /// the true start-of-line values. Idempotent within a line.
    fn capture_line_baseline(&mut self) {
        if self.line_baseline.is_none() {
            self.line_baseline = Some(LineBaseline {
                registers: self.registers,
                cram: self.cram,
                vsram: self.vsram,
                hscroll: self.hscroll_for_line(self.scanline),
            });
        }
    }

    /// If `addr` is the VRAM word address of this `line`'s HSCROLL slot, returns
    /// the plane it belongs to (0 = A, 1 = B); otherwise `None`.
    ///
    /// Mirrors the addressing in [`Vdp::hscroll_for_line`]: base from reg 0x0D,
    /// offset by the reg 0x0B H-scroll mode (full / per-cell / per-line). Plane A
    /// occupies the slot word, plane B the following word.
    #[must_use]
    fn hscroll_slot_plane(&self, line: u16, addr: u16) -> Option<u8> {
        let base = self.hscroll_table_addr();
        let mode = self.registers[0x0B] & 0x03;
        let offset = match mode {
            0b00 => 0,
            0b10 => (line as usize / 8) * 4,
            0b11 => line as usize * 4,
            _ => 0,
        };
        let slot = (base + offset) & (VRAM_SIZE - 1);
        let a = addr as usize;
        if a == slot {
            Some(0)
        } else if a == (slot + 2) & (VRAM_SIZE - 1) {
            Some(1)
        } else {
            None
        }
    }

    /// Maps an intra-line master-tick offset to a beam dot (pixel column).
    ///
    /// Linear map `((offset.min(line-1) * width) / line)` where `width` is the
    /// current horizontal resolution (320 in H40, 256 in H32) and `line` is
    /// [`MASTER_TICKS_PER_LINE_H40`]. This is a deliberate approximation that
    /// ignores the ~13% horizontal-blank porch: it is monotonic and
    /// self-consistent (the same offset always maps to the same dot), which is
    /// what the span renderer needs. Exact dot-accurate positioning — including
    /// the `HCounter`'s mid-line jump over hblank, the accurate model used by
    /// [`Vdp::read_hv_counter`] / `hcounter_from_offset` — is a documented
    /// refinement, not required for the mid-line split mechanism.
    #[must_use]
    pub fn dot_from_line_offset(&self, offset: u64) -> u16 {
        let width = u64::from(self.screen_width());
        ((offset.min(MASTER_TICKS_PER_LINE_H40 - 1) * width) / MASTER_TICKS_PER_LINE_H40) as u16
    }

    /// Reads from the VDP data port.
    #[must_use]
    pub fn read_data(&mut self) -> u16 {
        // A data-port access ends any half-written command.
        self.command.clear_pending();

        let addr = self.command.address();
        let result = match self.command.access() {
            Some(AccessType::VramRead) => {
                let index = vdp_command::vram_word_addr(addr);
                u16::from_be_bytes([self.vram[index], self.vram[index + 1]])
            }
            // Undocumented 8-bit read: the byte at the other lane. The upper
            // bits come from the next FIFO entry on hardware; the FIFO model
            // keeps no data, so they read 0.
            Some(AccessType::VramByteRead) => u16::from(self.vram[usize::from(addr ^ 1)]),
            Some(AccessType::CramRead) => self.cram[vdp_command::cram_index(addr)],
            Some(AccessType::VsramRead) => self.vsram[vdp_command::vsram_read_index(addr)],
            _ => 0,
        };
        self.command.advance(self.auto_increment);
        result
    }

    /// Reads a VDP register value.
    #[must_use]
    pub const fn read_register(&self, reg: usize) -> u8 {
        if reg < VDP_REGISTER_COUNT {
            self.registers[reg]
        } else {
            0
        }
    }

    /// Computes the VDP status-register value WITHOUT any read side effects.
    ///
    /// This is the non-mutating peek used by the debug bus. The real 68000 /
    /// Z80 status read goes through [`Vdp::read_status`], which additionally
    /// clears the read-to-clear sprite flags.
    #[must_use]
    pub const fn status_bits(&self) -> u16 {
        let mut status: u16 = 0x3400; // Always set bits
        // Bit 9: FIFO empty — set only when the write FIFO has drained fully.
        if self.fifo_len == 0 {
            status |= 0x0200;
        }
        // Bit 8: FIFO full — set when all four FIFO slots are occupied.
        if self.fifo_len >= 4 {
            status |= 0x0100;
        }
        // Bit 3: V-blank
        if self.in_vblank {
            status |= 0x0008;
        }
        // Bit 4: field flag (ODD). Set on odd fields of an interlaced frame,
        // 0 in progressive scan; taken at the frame boundary like GPGX.
        status |= self.field.status_bits();
        // Bit 2: H-blank
        if self.in_hblank {
            status |= 0x0004;
        }
        // Bit 1: DMA busy — asserted for the whole duration of an in-flight
        // transfer (68K→VRAM/CRAM/VSRAM, VRAM fill, or VRAM copy), cleared once
        // the transfer's cycle budget has elapsed.
        if self.dma_busy_cpu_cycles > 0 {
            status |= 0x0002;
        }
        // Bit 7: V-interrupt pending (VIP) — latched at V-blank, cleared when
        // the level-6 interrupt is taken.
        if self.vint_pending {
            status |= 0x0080;
        }
        // Bit 6: Sprite overflow (latched, read-to-clear).
        if self.sprite_overflow {
            status |= 0x0040;
        }
        // Bit 5: Sprite collision (latched, read-to-clear).
        if self.sprite_collision {
            status |= 0x0020;
        }
        status
    }

    /// Reads the VDP status register, applying the hardware read-to-clear side
    /// effect: the sprite-overflow (bit 6) and sprite-collision (bit 5) latches
    /// are cleared once their state has been sampled into the returned value,
    /// and the control port's pending flag is cleared.
    pub const fn read_status(&mut self) -> u16 {
        let status = self.status_bits();
        // A status read ends any half-written command (GPGX `vdp_68k_ctrl_r`).
        self.command.clear_pending();
        // Read-to-clear: the sprite overflow/collision flags reset on read.
        self.sprite_overflow = false;
        self.sprite_collision = false;
        status
    }

    /// Returns true while the beam is in horizontal or vertical blanking. Used
    /// to select the FIFO drain rate (blanking has far more external access
    /// slots than active display).
    #[must_use]
    pub const fn in_blanking(&self) -> bool {
        self.in_vblank || self.in_hblank
    }

    /// Returns the current HV counter value for a given intra-line beam position.
    ///
    /// High byte = V counter (scanline number, with the NTSC mid-frame jump).
    /// Low byte = H counter (horizontal beam position, with the mid-line jump).
    ///
    /// `line_offset_ticks` is the beam's position within the current scanline,
    /// in master-clock ticks measured from the line's start
    /// (`0..MASTER_TICKS_PER_LINE_H40`). The caller derives it from the
    /// scheduler/master-tick timeline at the instant of the read, giving a real
    /// (per-instruction-granular) intra-line H value rather than a two-valued
    /// hblank stub.
    ///
    /// # HV counter tables (source)
    ///
    /// - H40: `HCounter` `0x00..=0xB6` then `0xE4..=0xFF`.
    /// - H32: `HCounter` `0x00..=0x93` then `0xE9..=0xFF`.
    /// - NTSC V (262-line): `VCounter` `0x00..=0xEA` then `0xE5..=0xFF`.
    /// - PAL V (313-line): `VCounter` `0x00..=0x102` then `0xCA..=0xFF` (the V
    ///   counter is region-aware, from PR #12's region model).
    ///
    /// From Charles MacDonald "Sega Genesis VDP documentation" (genvdp.txt) and
    /// the Kabuto hardware notes (plutiedev.com/mirror/kabuto-hardware-notes).
    #[must_use]
    pub fn read_hv_counter(&self, line_offset_ticks: u64) -> u16 {
        // The 8-bit V counter cannot represent every line of a >256-line frame,
        // so hardware repeats a value range mid-frame. The wrap point differs by
        // region.
        // The internal V counter is 9 bits; its low byte repeats a range
        // mid-frame because a frame has more than 256 lines. After the jump the
        // counter runs 0x1E5-0x1FF (NTSC) or 0x1CA-0x1FF (PAL) with bit 8 set,
        // which interlaced modes expose in bit 0.
        let vc: u16 = if self.region.is_pal() {
            // PAL (313 lines) V28: 0x000-0x102, then 0x1CA-0x1FF. Line 0x103
            // maps to 0x1CA and line 0x138 (312) to 0x1FF. In V30 the counter
            // runs to 0x10A first, then 0x1D2-0x1FF (GPGX `vc_table`, which
            // follows register 0x01 at once rather than at the frame boundary).
            let vc_max = if self.registers[0x01] & 0x08 != 0 {
                0x10A
            } else {
                0x102
            };
            if self.scanline <= vc_max {
                self.scanline
            } else {
                self.scanline.wrapping_add(0xC7) & 0x01FF
            }
        } else {
            // NTSC (262 lines): 0x000-0x0EA for lines 0-234, then 0x1E5-0x1FF.
            if self.scanline <= 0xEA {
                self.scanline
            } else {
                self.scanline.wrapping_add(0xFA) & 0x01FF
            }
        };
        // Interlaced modes rebuild the external byte (GPGX `vdp_hvc_r`).
        let v = self.field.external_v_counter(vc);

        // H counter: real intra-line beam position with the documented mid-line
        // jump, chosen by the current H40/H32 mode. Use `is_h40()` — the single
        // source of truth for horizontal resolution (reg 0x0C RS0|RS1) — so the
        // HCounter mode selection matches the same width detection that drives
        // per-frame width latching and rendering.
        let h = hcounter_from_offset(line_offset_ticks, self.is_h40());

        (u16::from(v) << 8) | u16::from(h)
    }

    /// Converts a 9-bit Genesis color (0BBB0GGG0RRR) to RGBA. The renderer's
    /// conversion before pixel words, kept as the tests' independent oracle
    /// for [`vdp_color`].
    #[cfg(test)]
    #[must_use]
    const fn color_to_rgba(color: u16) -> [u8; 4] {
        let r = ((color & 0x00E) >> 1) as u8;
        let g = ((color & 0x0E0) >> 5) as u8;
        let b = ((color & 0xE00) >> 9) as u8;
        // Scale 3-bit (0-7) to 8-bit (0-255)
        [r * 36 + r / 2, g * 36 + g / 2, b * 36 + b / 2, 0xFF]
    }

    /// Applies a shadow/highlight intensity to an already-Normal RGBA pixel.
    ///
    /// Because Shadow = Normal/2 and Highlight = 128 + Normal/2 are both linear
    /// in the 8-bit Normal value, the transform is applied directly to the
    /// stored RGBA rather than re-derived from CRAM. Only RGB is modified; the
    /// alpha channel is preserved. `intensity`: 0 = Shadow, 1 = Normal,
    /// 2 = Highlight. Test oracle, like [`Self::color_to_rgba`].
    #[cfg(test)]
    #[must_use]
    const fn apply_intensity(rgba: [u8; 4], intensity: u8) -> [u8; 4] {
        match intensity {
            0 => [rgba[0] >> 1, rgba[1] >> 1, rgba[2] >> 1, rgba[3]], // shadow
            2 => [
                128 + (rgba[0] >> 1),
                128 + (rgba[1] >> 1),
                128 + (rgba[2] >> 1),
                rgba[3],
            ], // highlight
            _ => rgba,                                                // normal
        }
    }

    /// Returns the background (backdrop) color as RGBA: the CRAM entry that
    /// register 7 selects.
    #[must_use]
    pub fn background_color(&self) -> [u8; 4] {
        vdp_color::rgba(self.background_pixel())
    }

    /// The backdrop as a pixel word: the CRAM entry register 7 bits 5-0 name.
    #[must_use]
    const fn background_pixel(&self) -> Pixel {
        vdp_color::pixel(
            self.cram[(self.registers[7] & 0x3F) as usize],
            vdp_color::NORMAL,
        )
    }

    // ---- DMA ----

    /// Returns true if a 68K-to-VRAM DMA is pending.
    #[must_use]
    pub const fn dma_pending(&self) -> bool {
        self.dma_pending
    }

    /// Sets the V-blank flag. Called by the core at the appropriate scanline.
    pub const fn set_vblank(&mut self, val: bool) {
        self.in_vblank = val;
    }

    /// Returns true while a DMA holds the bus (DMA-busy status bit is set).
    #[must_use]
    pub const fn dma_busy(&self) -> bool {
        self.dma_busy_cpu_cycles > 0
    }

    /// Returns the number of CPU cycles for which the current DMA still holds
    /// the bus. Zero when no DMA is in flight.
    #[must_use]
    pub const fn dma_busy_cpu_cycles(&self) -> u32 {
        self.dma_busy_cpu_cycles
    }

    /// Advances DMA-busy accounting by `cycles` CPU cycles, clearing the
    /// DMA-busy state once the transfer's budget has fully elapsed. Called by
    /// the core as the 68000 (or a stall) consumes cycles.
    pub const fn advance_dma_busy(&mut self, cycles: u32) {
        self.dma_busy_cpu_cycles = self.dma_busy_cpu_cycles.saturating_sub(cycles);
    }

    // ---- Write FIFO back-pressure ----
    //
    // PRECISION: the FIFO models write back-pressure timing (the CPU stall a
    // data-port write incurs when the FIFO is full) and the FIFO empty/full
    // status bits ONLY. The actual VRAM/CRAM/VSRAM data write is still applied
    // instantly in `write_data`, so memory contents and read-back stay correct
    // and deterministic. This is a deliberate, documented approximation.

    /// CPU cycles per FIFO drain slot for the current H32/H40 mode and beam
    /// phase. The external-access slot counts per scanline (18/205 in H40,
    /// 16/167 in H32 for active/blanking) mirror the same Software-Manual slot
    /// rates the DMA byte/line table uses; the period is the per-line CPU-cycle
    /// budget divided by the slots available on that line.
    #[must_use]
    fn fifo_slot_period_cpu(&self, blanking: bool) -> u16 {
        let h40 = self.is_h40();
        let slots_per_line: u32 = match (h40, blanking) {
            (true, true) => 205,
            (true, false) => 18,
            (false, true) => 167,
            (false, false) => 16,
        };
        (Self::CPU_CYCLES_PER_LINE / slots_per_line).max(1) as u16
    }

    /// Drains the write FIFO as `cpu_cycles` CPU cycles elapse, freeing one slot
    /// each time the per-slot drain period is reached. `blanking` selects the
    /// (much faster) blanking drain rate.
    pub fn advance_fifo(&mut self, cpu_cycles: u32, blanking: bool) {
        let period = self.fifo_slot_period_cpu(blanking).max(1);
        let mut c = cpu_cycles;
        while c > 0 && self.fifo_len > 0 {
            let d = u32::from(self.fifo_drain_counter);
            if c >= d {
                c -= d;
                self.fifo_len -= 1;
                self.fifo_drain_counter = period;
            } else {
                self.fifo_drain_counter = (d - c) as u16;
                c = 0;
            }
        }
        if self.fifo_len == 0 {
            self.fifo_drain_counter = period;
        }
    }

    /// Enqueues one entry into the write FIFO and returns the extra CPU cycles
    /// the 68000 must stall because the FIFO was full. When the FIFO already
    /// holds four entries the CPU is held off the bus until a slot drains, so
    /// the caller owes `fifo_drain_counter` cycles before the entry is accepted.
    fn fifo_push(&mut self, blanking: bool) -> u32 {
        let period = self.fifo_slot_period_cpu(blanking).max(1);
        // Filling a previously-empty FIFO arms the head entry with a full drain
        // period (mirrors `advance_fifo`'s empty-FIFO reset). Without this the
        // drain counter could still be 0 from power-on, making a full-FIFO push
        // report a zero stall.
        if self.fifo_len == 0 {
            self.fifo_drain_counter = period;
        }
        let mut stall = 0u32;
        if self.fifo_len >= 4 {
            // FIFO full: CPU is held off the bus until a slot drains.
            stall = u32::from(self.fifo_drain_counter);
            self.fifo_len -= 1;
            self.fifo_drain_counter = period;
        }
        self.fifo_len += 1;
        stall
    }

    /// Takes (and resets) the pending write-stall the CPU owes from a FIFO-full
    /// data write during the just-executed instruction. Called by the core so
    /// the stall cycles are charged to the 68000 / scheduler.
    #[must_use]
    pub fn take_pending_write_stall(&mut self) -> u32 {
        core::mem::take(&mut self.pending_write_stall)
    }

    /// Returns true if a V-interrupt (VIP) is latched and awaiting delivery.
    #[must_use]
    pub const fn vint_pending(&self) -> bool {
        self.vint_pending
    }

    /// Latches the V-interrupt-pending (VIP) flag. Called by the core at the
    /// start of V-blank when the V-interrupt is enabled.
    pub const fn set_vint_pending(&mut self) {
        self.vint_pending = true;
    }

    /// Clears the latched V-interrupt-pending flag. Called once the level-6
    /// interrupt has actually been taken by the 68000.
    pub const fn clear_vint_pending(&mut self) {
        self.vint_pending = false;
    }

    /// CPU cycles the CPU is stalled per scanline of active display.
    ///
    /// One NTSC scanline is 3420 master clocks; at 1 CPU cycle ≈ 7 master
    /// clocks that is ≈ 488 CPU cycles, matching the core's per-scanline budget.
    ///
    /// This is identical for H32 and H40: both consume 3420 master clocks per
    /// scanline (hence the same 488 CPU cycles/line). They differ only in the
    /// dot clock — H32 draws 256 dots at the slower EDCLK-derived pixel clock,
    /// H40 draws 320 dots at the faster clock — and in the DMA byte-per-line
    /// budget, which `dma_cost_cycles`'s `bytes_per_line` table accounts for
    /// via its `(h40, blanking)` key.
    ///
    /// Centralized in [`crate::timing`]; used here purely as the coarse per-line
    /// DMA word-transfer budget (the Software Manual quotes DMA slot rates per
    /// scanline).
    const CPU_CYCLES_PER_LINE: u32 = crate::timing::CPU_CYCLES_PER_LINE_H40;

    /// Computes the CPU-cycle cost (and hence DMA-busy duration / CPU stall) of
    /// a DMA transfer of `length` words.
    ///
    /// The Sega Genesis Software Manual specifies how many bytes a DMA can move
    /// per scanline; the figures differ between active display and blanking and
    /// between H32 and H40. In H40 a 68K→VRAM DMA moves ~205 bytes/line during
    /// blanking versus ~18 bytes/line during active display; in H32 it is ~167
    /// vs ~16 bytes/line (see plutiedev.com "DMA transfers" and Nemesis's timing
    /// research on SpritesMind, which tabulate the same slot rates). CRAM/VSRAM
    /// writes and VRAM fills move one word per slot like VRAM writes; a VRAM→VRAM
    /// copy needs a read *and* a write per unit and so runs at half the rate.
    ///
    /// A VRAM word occupies two bytes, so words/line = bytes/line ÷ 2. The cost
    /// is the fraction of scanlines the transfer occupies, rounded up, times the
    /// per-line CPU-cycle budget.
    #[must_use]
    fn dma_cost_cycles(&self, length: u32, copy: bool) -> u32 {
        if length == 0 {
            return 0;
        }
        let h40 = self.is_h40();
        let blanking = self.in_vblank || (self.registers[1] & 0x40 == 0);
        // Bytes movable per scanline, per the Software Manual DMA timing table.
        let bytes_per_line: u32 = match (h40, blanking) {
            (true, true) => 205,
            (true, false) => 18,
            (false, true) => 167,
            (false, false) => 16,
        };
        // Words per line (each VRAM word = 2 bytes); copy runs at half rate.
        let mut words_per_line = (bytes_per_line / 2).max(1);
        if copy {
            words_per_line = (words_per_line / 2).max(1);
        }
        // Fraction of scanlines occupied, rounded up, times the per-line budget.
        let lines = length.div_ceil(words_per_line);
        lines.saturating_mul(Self::CPU_CYCLES_PER_LINE)
    }

    /// Executes a pending 68K-to-VRAM/CRAM/VSRAM DMA transfer.
    ///
    /// `read_word` is a callback that reads a 16-bit word from the 68K address
    /// space. As in Genesis Plus GX (see [`crate::vdp_dma`]): the length in
    /// words comes from registers 0x13/0x14 with 0 meaning 0x10000; the source
    /// is the byte address built from registers 0x15-0x17 and advances inside
    /// the 128 KB window register 0x17 selects; afterwards registers 0x15/0x16
    /// hold the start plus the length register value and 0x13/0x14 are 0.
    pub fn run_dma(&mut self, read_word: &mut dyn FnMut(u32) -> u16) {
        if !self.dma_pending {
            return;
        }
        self.dma_pending = false;

        let length = vdp_dma::length(self.registers[0x13], self.registers[0x14]);

        // Hold the bus (assert DMA-busy and stall the 68000) for the transfer's
        // cycle cost. The data is moved in one shot below, but the busy window
        // and CPU stall are charged so software that overlaps DMA with CPU work,
        // polls DMA-busy, or spreads a transfer across V-blank stays in sync.
        self.dma_busy_cpu_cycles = self.dma_cost_cycles(length, false);

        let window = self.registers[0x17];
        let mut source = vdp_dma::source_68k(self.registers[0x15], self.registers[0x16], window);
        for _ in 0..length {
            let word = read_word(source);
            self.bus_write(word);
            self.command.advance(self.auto_increment);
            source = vdp_dma::next_source_68k(source, window);
        }

        self.finish_dma();
    }

    /// Leaves the DMA registers as the hardware does at the end of any DMA
    /// (GPGX `vdp_dma_update`): 0x15/0x16 advanced by the length register
    /// value, 0x17 untouched, and the length registers 0x13/0x14 at 0.
    const fn finish_dma(&mut self) {
        let (src_lo, src_hi) = vdp_dma::source_regs_after(
            self.registers[0x15],
            self.registers[0x16],
            self.registers[0x13],
            self.registers[0x14],
        );
        self.registers[0x15] = src_lo;
        self.registers[0x16] = src_hi;
        self.registers[0x13] = 0;
        self.registers[0x14] = 0;
    }

    /// Executes a DMA fill, after the data-port write that started it has
    /// been written normally (GPGX `vdp_dma_fill`).
    ///
    /// The fill then runs for the length in registers 0x13/0x14 (0 means
    /// 0x10000), advancing the command address by the auto-increment each
    /// step, with the target chosen by CD3-CD0:
    ///
    /// - VRAM: writes the high byte of the newest FIFO entry (the word just
    ///   written) to the other byte of each address (`addr ^ 1`);
    /// - CRAM / VSRAM: writes the *oldest* FIFO entry, a hardware quirk: the
    ///   word written three bus writes before the one that started the fill;
    /// - anything else writes nothing, but the address still advances.
    ///
    /// The source registers advance by the length as for any DMA.
    fn execute_dma_fill(&mut self) {
        let length = vdp_dma::length(self.registers[0x13], self.registers[0x14]);

        // Hold the bus for the fill's duration (see `run_dma`).
        self.dma_busy_cpu_cycles = self.dma_cost_cycles(length, false);

        let newest = self.fifo_words[usize::from((self.fifo_index + 3) & 3)];
        let oldest = self.fifo_words[usize::from(self.fifo_index)];
        let target = self.command.code() & 0x0F;
        for _ in 0..length {
            let addr = self.command.address();
            match target {
                0x01 => self.vram[vdp_dma::vram_byte(addr)] = (newest >> 8) as u8,
                0x03 => self.cram[vdp_command::cram_index(addr)] = oldest & 0x0EEE,
                0x05 => {
                    if let Some(index) = vdp_command::vsram_write_index(addr) {
                        self.vsram[index] = oldest & 0x07FF;
                    }
                }
                _ => {}
            }
            self.command.advance(self.auto_increment);
        }

        self.finish_dma();
    }

    /// Executes a VRAM→VRAM copy DMA (reg 0x17 bits 7-6 = `0b11`).
    ///
    /// Triggered directly by the second control-port word; unlike a fill it
    /// does not wait for a data-port write. As in Genesis Plus GX
    /// (`vdp_dma_copy`, see [`crate::vdp_dma`]):
    ///
    /// - The source is a VRAM *byte* address in regs 0x15/0x16 (not shifted,
    ///   reg 0x17's low bits are ignored) and advances by one per byte.
    /// - The destination is the command address and advances by the
    ///   auto-increment (reg 0x0F) per byte. Both wrap within 64 KB.
    /// - Each step copies byte `source ^ 1` to byte `addr ^ 1`: the other byte
    ///   of each word, as fills do.
    /// - Length (regs 0x13/0x14) counts bytes; 0 means 0x10000.
    /// - The copy is byte-serial, so overlapping forward copies replicate data.
    /// - Only a code with CD4 set copies (CD3-CD0 are ignored); with any other
    ///   code nothing is written but the destination address still advances.
    ///
    /// Afterwards the source registers hold the final source address and the
    /// length registers are zero. DMA-busy is held at the copy rate (half the
    /// fill rate, as each byte is a read plus a write).
    fn execute_dma_copy(&mut self) {
        let length = vdp_dma::length(self.registers[0x13], self.registers[0x14]);

        self.dma_busy_cpu_cycles = self.dma_cost_cycles(length, true);

        let mut source = u16::from(self.registers[0x15]) | (u16::from(self.registers[0x16]) << 8);
        let copies = self.command.code() & 0x10 != 0;

        for _ in 0..length {
            if copies {
                self.vram[vdp_dma::vram_byte(self.command.address())] =
                    self.vram[vdp_dma::vram_byte(source)];
            }
            source = source.wrapping_add(1);
            self.command.advance(self.auto_increment);
        }

        self.finish_dma();
    }

    // ---- Scanline timing ----

    /// Called at the start of each scanline. Sets H-blank flag and manages
    /// the H-interrupt counter.
    pub fn begin_scanline(&mut self, line: u16) {
        self.scanline = line;
        self.in_hblank = true;
        if line == 0 {
            // REG-2: the frame's active height is fixed before line 0 runs.
            self.frame_height = self.active_height() as u16;
        }

        // Reset the mid-line raster recording for this line. `Vec::clear`
        // retains capacity, so an active line that records events does not
        // allocate after the first frame. Recording is enabled only on an
        // active, display-enabled line — the only lines `render_scanline`
        // actually composites from planes; blanked / display-off lines just
        // fill the backdrop and never consult the events. This runs at the
        // very start of the line, BEFORE that line's CPU budget, so the
        // lazily-captured baseline sees untouched start-of-line state.
        self.line_events.clear();
        self.line_baseline = None;
        self.recording_line = line < self.frame_height && self.display_enabled();

        // H-interrupt counter (reg 0x0A) behaviour, per the Genesis Software
        // Manual / Charles MacDonald VDP notes: the counter is reloaded from
        // reg 0x0A at the top of the frame (line 0) AND on every VBlank line.
        // On each active display line it decrements; when it underflows past
        // zero it reloads and, if H-interrupts are enabled (reg 0 bit 4),
        // latches an H-interrupt.
        //
        // The active/blanking boundary is the frame's latched `frame_height`
        // (224 in NTSC/V28, 240 in PAL V30, from PR #12's region model), so the
        // VBlank reload window is `line >= frame_height` — the correct region's
        // vertical blanking. Reloading throughout VBlank (not only at line 0) is
        // what makes the first HINT of the next frame land on the correct line:
        // the counter always re-arms to its programmed period before active
        // display resumes.
        if line == 0 || line >= self.frame_height {
            self.h_interrupt_counter = i16::from(self.registers[0x0A]);
        } else {
            // Active scanlines (1..active_height): decrement counter.
            self.h_interrupt_counter -= 1;
            if self.h_interrupt_counter < 0 {
                // Counter expired — reload and fire interrupt if enabled.
                self.h_interrupt_counter = i16::from(self.registers[0x0A]);
                if self.registers[0] & 0x10 != 0 {
                    self.h_interrupt_pending = true;
                }
            }
        }
    }

    /// Called at the end of a visible frame. Resets scanline counter.
    pub const fn end_frame(&mut self) {
        self.scanline = 0;
        self.in_hblank = false;
        self.field.start_frame(self.registers[0x0C]);
    }

    /// Interlace scan mode in force for the current frame.
    #[must_use]
    pub const fn interlace_mode(&self) -> InterlaceMode {
        self.field.mode()
    }

    /// Whether the current interlaced field is odd (status bit 4).
    #[must_use]
    pub const fn odd_field(&self) -> bool {
        self.field.odd()
    }

    // ---- Rendering ----

    /// Returns true when the VDP is in H40 (40-cell / 320-pixel) horizontal
    /// mode. This is the single source of truth for horizontal resolution.
    ///
    /// H40 requires BOTH RS0 (reg 0x0C bit 0) and RS1 (bit 7) to be set;
    /// every other bit combination selects H32 (32-cell / 256-pixel) mode.
    /// Real software uses 0x81 for H40 and 0x00 for H32, so the "both bits"
    /// rule matches hardware while rejecting the ambiguous single-bit cases.
    ///
    /// Vertical timing (NTSC vs PAL line count) is owned separately; this
    /// helper is strictly about horizontal width.
    #[inline]
    #[must_use]
    const fn is_h40(&self) -> bool {
        (self.registers[0x0C] & (RS0 | RS1)) == (RS0 | RS1)
    }

    /// Returns the horizontal screen width based on the current mode.
    /// H40 = 320 pixels, H32 = 256 pixels.
    #[must_use]
    const fn screen_width(&self) -> u16 {
        if self.is_h40() { 320 } else { 256 }
    }

    /// Returns true if the display is enabled (register 1, bit 6).
    #[must_use]
    const fn display_enabled(&self) -> bool {
        self.registers[1] & 0x40 != 0
    }

    /// Reads a big-endian u16 word from VRAM at the given byte address.
    #[must_use]
    fn vram_read_word(&self, addr: usize) -> u16 {
        let a = addr & (VRAM_SIZE - 1);
        let a1 = (a + 1) & (VRAM_SIZE - 1);
        u16::from(self.vram[a]) << 8 | u16::from(self.vram[a1])
    }

    /// Decode scroll plane size from register 0x10.
    /// Returns (`h_cells`, `v_cells`).
    #[must_use]
    const fn scroll_size(&self) -> (u16, u16) {
        let reg = self.registers[0x10];
        let h = match reg & 0x03 {
            0b00 => 32,
            0b01 => 64,
            0b11 => 128,
            _ => 32, // 0b10 is invalid, treat as 32
        };
        let v = match (reg >> 4) & 0x03 {
            0b00 => 32,
            0b01 => 64,
            0b11 => 128,
            _ => 32,
        };
        (h, v)
    }

    /// Returns the nametable base address for Scroll A.
    #[must_use]
    fn scroll_a_nametable_addr(&self) -> usize {
        usize::from(self.registers[0x02] & 0x38) << 10
    }

    /// Returns the nametable base address for Scroll B.
    #[must_use]
    fn scroll_b_nametable_addr(&self) -> usize {
        usize::from(self.registers[0x04] & 0x07) << 13
    }

    /// Returns the nametable base address for the window plane.
    #[must_use]
    fn window_nametable_addr(&self) -> usize {
        usize::from(self.registers[0x03] & 0x3E) << 10
    }

    /// Returns the horizontal pixel range where the window plane is active.
    /// Returns (`left_pixel`, `right_pixel`).
    #[must_use]
    fn window_h_range(&self, screen_width: u16) -> (u16, u16) {
        let reg = self.registers[0x11];
        let cells = u16::from(reg & 0x1F);
        // WHP (reg 0x11) is in units of 2 cells = 16 px on hardware.
        let pixels = cells * 16;
        if reg & 0x80 != 0 {
            // Window on the right side
            (pixels.min(screen_width), screen_width)
        } else {
            // Window on the left side
            (0, pixels.min(screen_width))
        }
    }

    /// Returns the vertical scanline range where the window plane is active.
    /// Returns (`top_line`, `bottom_line`).
    #[must_use]
    fn window_v_range(&self) -> (u16, u16) {
        let reg = self.registers[0x12];
        let cells = u16::from(reg & 0x1F);
        let lines = cells * 8;
        if reg & 0x80 != 0 {
            // Window below the split line
            (lines, self.frame_height)
        } else {
            // Window above the split line
            (0, lines)
        }
    }

    /// Returns the nametable width in cells for the window plane.
    /// H40 mode = 64 cells wide, H32 mode = 32 cells wide.
    #[must_use]
    const fn window_nametable_width(&self) -> u16 {
        if self.is_h40() { 64 } else { 32 }
    }

    /// Returns the H-scroll data table base address.
    #[must_use]
    fn hscroll_table_addr(&self) -> usize {
        usize::from(self.registers[0x0D] & 0x3F) << 10
    }

    /// Returns the sprite attribute table base address.
    #[must_use]
    fn sprite_table_addr(&self) -> usize {
        usize::from(self.registers[0x05] & 0x7F) << 9
    }

    /// Get H-scroll values for a given scanline.
    /// Returns (`scroll_a`, `scroll_b`).
    #[must_use]
    fn hscroll_for_line(&self, line: u16) -> (i16, i16) {
        let base = self.hscroll_table_addr();
        let mode = self.registers[0x0B] & 0x03;
        let offset = match mode {
            0b00 => 0,                       // Full screen
            0b10 => (line as usize / 8) * 4, // Per-cell (8 lines)
            0b11 => line as usize * 4,       // Per-line
            _ => 0,                          // 0b01 invalid, treat as full
        };
        let addr = base + offset;
        let scroll_a = self.vram_read_word(addr) as i16;
        let scroll_b = self.vram_read_word(addr + 2) as i16;
        (scroll_a, scroll_b)
    }

    /// Get V-scroll value for a given column and plane.
    /// `plane`: 0 = Scroll A, 1 = Scroll B.
    ///
    /// # Hardware behaviour
    ///
    /// Register 0x0B bit 2 selects the vertical-scroll mode:
    /// - **Full-plane** (bit clear): a single VSRAM value scrolls the whole
    ///   plane — `vsram[0]` for Scroll A, `vsram[1]` for Scroll B. Every column
    ///   uses the same value.
    /// - **2-cell-column** (bit set): VSRAM holds an independent vertical scroll
    ///   for each 16-pixel (2-cell) column, stored as interleaved A/B pairs —
    ///   `vsram[2*c]` = Scroll A, `vsram[2*c+1]` = Scroll B for column pair `c`.
    ///
    /// VSCROLL is consumed per-column as the beam advances left-to-right across
    /// the line, so a VSRAM write made part-way through the active line only
    /// affects the 2-cell columns the beam has not yet rendered. The span-based
    /// renderer models this: a recorded mid-line VSRAM change is applied at its
    /// beam dot, so columns to its right pick up the new value while columns to
    /// its left keep the old one.
    ///
    /// Sources: Charles MacDonald, "Sega Genesis VDP documentation" (vdp.txt),
    /// and the plutiedev.com VDP scrolling documentation.
    #[must_use]
    fn vscroll_for_column(&self, col: u16, plane: u8) -> u16 {
        let per_2cell = self.registers[0x0B] & 0x04 != 0;
        if per_2cell {
            // Per-2-cell mode: VSRAM index = column / 2 * 2 + plane
            let index = ((col / 2) * 2 + u16::from(plane)) as usize;
            if index < VSRAM_ENTRIES {
                self.vsram[index]
            } else {
                0
            }
        } else {
            // Full screen mode
            self.vsram[plane as usize]
        }
    }

    /// Fetches a single pixel from a tile pattern in VRAM.
    ///
    /// `tile_index`: pattern number.
    /// `row`: pixel row within the cell (0-7 normally, 0-15 in interlace mode 2).
    /// `col`: pixel column within tile (0-7).
    /// `hflip`, `vflip`: mirror flags.
    /// `im2`: interlace mode 2 (LSM=0b11) — cells are 16px tall and each tile
    ///   occupies 64 bytes (16 rows × 4 bytes) instead of 32 (8 rows × 4 bytes);
    ///   vertical flip mirrors across 16 rows (`row ^ 15`) instead of 8 (`7-row`).
    ///
    /// Returns the 4-bit palette index (0 = transparent).
    ///
    /// The renderer decodes whole rows with [`Self::pattern_row`];
    /// this per-pixel form is the tests' reference for it.
    #[cfg(test)]
    #[must_use]
    fn tile_pixel(
        &self,
        tile_index: u16,
        row: u8,
        col: u8,
        hflip: bool,
        vflip: bool,
        im2: bool,
    ) -> u8 {
        // IM2 doubles the cell height: 16 rows / 64-byte tile stride vs 8 / 32.
        let actual_col = if hflip { 7 - col } else { col };
        let row_addr = vdp_interlace::pattern_row_address(tile_index, row, vflip, im2);
        let addr = row_addr | usize::from(actual_col / 2);
        let byte = self.vram[addr];

        if actual_col & 1 == 0 {
            (byte >> 4) & 0x0F // High nibble = left pixel
        } else {
            byte & 0x0F // Low nibble = right pixel
        }
    }

    /// The packed pattern row (see [`vdp_pattern`]) of tile `name`, row
    /// `row`: what [`Self::tile_pixel`] returns for columns 0-7, in screen
    /// order (horizontal flip applied).
    #[must_use]
    const fn pattern_row(
        &self,
        name: u16,
        row: u8,
        vflip: bool,
        hflip: bool,
        im2: bool,
    ) -> PatternRow {
        let row_addr = vdp_interlace::pattern_row_address(name, row, vflip, im2);
        // `row_addr` is a 4-byte-aligned row inside VRAM (proved in
        // verus/vdp_interlace.rs), so the four pattern bytes are in bounds.
        let row = vdp_pattern::row([
            self.vram[row_addr],
            self.vram[row_addr | 1],
            self.vram[row_addr | 2],
            self.vram[row_addr | 3],
        ]);
        if hflip { vdp_pattern::hflip(row) } else { row }
    }

    /// Resolve a CRAM color from palette + index as RGBA (test reference for
    /// the renderer's pixel words).
    #[cfg(test)]
    #[must_use]
    fn resolve_color(&self, palette: u8, color_index: u8) -> [u8; 4] {
        let cram_index = (usize::from(palette) * 16 + usize::from(color_index)) & 0x3F;
        Self::color_to_rgba(self.cram[cram_index])
    }

    /// Decodes the pattern row of the nametable cell at `nt_addr` that
    /// output row `row_in_cell` falls on, reusing `cache` when the previous
    /// pixel of the span hit the same cell row (it does for 7 pixels in 8).
    ///
    /// `row_in_cell` is 0-7, or 0-15 in interlace mode 2 (`im2`).
    #[must_use]
    fn plane_cell_row(
        &self,
        cache: &mut CellRow,
        nt_addr: usize,
        row_in_cell: u8,
        im2: bool,
    ) -> CellRow {
        let nt_addr = nt_addr & (VRAM_SIZE - 1);
        let key = CellRow::key(nt_addr, row_in_cell);
        if cache.key != key {
            *cache = self.decode_cell_row(self.vram_read_word(nt_addr), row_in_cell, im2);
            cache.key = key;
        }
        *cache
    }

    /// Decodes one 8-pixel pattern row of the cell named by nametable `entry`:
    /// the palette's CRAM base, the priority bit, and the eight 4-bit colour
    /// indices in screen order (horizontal flip applied; 0 = transparent).
    #[must_use]
    const fn decode_cell_row(&self, entry: u16, row_in_cell: u8, im2: bool) -> CellRow {
        let vflip = entry & 0x1000 != 0;
        let hflip = entry & 0x0800 != 0;
        CellRow {
            key: CellRow::INVALID,
            pixels: self.pattern_row(entry & 0x07FF, row_in_cell, vflip, hflip, im2),
            palette_base: ((entry >> 13) & 0x03) as u8 * 16,
            priority: entry & 0x8000 != 0,
        }
    }

    /// Renders one scanline into the framebuffer.
    ///
    /// For each of the visible pixels:
    /// 1. Fill with background color
    /// 2. Render Scroll B plane (lowest priority)
    /// 3. Render Scroll A / Window plane (window replaces Scroll A in active region)
    /// 4. Render sprites
    /// 5. Handle priority: high-priority tiles/sprites draw over low-priority
    ///
    /// The line goes to the RGBA framebuffer (when on) only; see
    /// [`Self::render_scanline_to`] to also receive it as a [`Scanline`].
    pub fn render_scanline(&mut self, line: u16) {
        self.render_scanline_to(line, &mut NoScanlines);
    }

    /// Renders one scanline like [`Self::render_scanline`] and hands each
    /// output row to `sink` (two rows in interlace mode 2, `y` = `2 * line`
    /// and `2 * line + 1`).
    pub fn render_scanline_to<S: ScanlineSink>(&mut self, line: u16, sink: &mut S) {
        // Latch the per-frame framebuffer shape once at the start of the frame so
        // the whole frame uses one consistent stride/height even if reg 0x0C is
        // written mid-frame; a mode change only takes effect at the next frame
        // boundary. `frame_width` fixes the horizontal stride (H32/H40) and
        // `frame_interlace_double` fixes whether interlace mode 2 (LSM=0b11) weaves
        // both fields into a double-height buffer.
        if line == 0 {
            self.frame_width = self.screen_width();
            self.frame_interlace_double = self.field.mode().is_double();
        }
        // Interlace mode 2 weaves BOTH fields into one framebuffer every frame:
        // for a source scanline `line`, emit output rows out_y in {2*line, 2*line+1}
        // (field = out_y & 1), each computed independently from its own doubled
        // vertical coordinate `out_y`. Otherwise a single row out_y == line.
        if self.frame_interlace_double {
            self.render_row(line, line << 1, true, sink);
            self.render_row(line, (line << 1) | 1, true, sink);
        } else {
            self.render_row(line, line, false, sink);
        }
    }

    /// Renders one output row `out_y` for source scanline `line` into the
    /// framebuffer.
    ///
    /// `out_y` is the physical framebuffer row (== `line` normally; the doubled
    /// weave coordinate `2*line` or `2*line+1` in interlace mode 2). `im2` selects
    /// interlace-mode-2 (LSM=0b11) addressing: plane/window/sprite vertical
    /// geometry is computed from `out_y` with 16px-tall cells and 64-byte tile
    /// strides, while horizontal geometry, hscroll (indexed by source `line`) and
    /// the window active-region test (per source field line) are unchanged. With
    /// `im2 == false` and `out_y == line` this reproduces the non-interlaced
    /// output byte-for-byte.
    fn render_row<S: ScanlineSink>(&mut self, line: u16, out_y: u16, im2: bool, sink: &mut S) {
        let width = self.frame_width;
        let stride = width as usize;
        let active_height = self.frame_height as usize;
        if line as usize >= active_height {
            return;
        }
        if !self.display_enabled() {
            // Display disabled: the whole line is the backdrop.
            let row = [self.background_pixel(); 320];
            self.emit_row(out_y, &row[..stride], sink);
            return;
        }

        // `out_y` is the physical output row: the source line normally, the
        // doubled weave coordinate (2*line or 2*line+1) in interlace mode 2. The
        // plane vertical geometry is threaded into `render_planes_span` (via
        // `out_y`/`im2`) so the fast and span paths both weave correctly.

        // Per-pixel compositing buffers
        // We use a simple layered approach with a priority scheme.
        // pixel_color[x] = final pixel word (see `vdp_color`)
        // pixel_priority[x] = priority level of the winning pixel
        //   0 = background only
        //   1 = low-priority plane/sprite pixel
        //   2 = high-priority plane/sprite pixel
        let mut pixel_color: [Pixel; 320] = [0; 320];
        let mut pixel_priority = [0u8; 320];
        // Per-pixel operator-sprite modifier: 0 = none, 1 = shadow op, 2 = highlight op.
        // Only populated by render_sprites_on_line when `sh` is true.
        let mut sh_op = [0u8; 320];

        // ---- Steps 1-3: backdrop + Scroll B + Scroll A/Window ----
        //
        // The plane layers are composited across the beam. On the common line no
        // mid-line write was recorded, so a SINGLE full-width span reproduces the
        // original atomic render byte-for-byte (FAST PATH). When mid-line events
        // exist, the line is split into spans: render from the start-of-line
        // baseline, apply each recorded change at its dot, and render the next
        // span — so a palette / backdrop / scroll / VSRAM write part-way across
        // the line is reflected only in the pixels to its right (SPAN PATH).
        // A span walk needs both recorded events and the start-of-line baseline.
        let span_baseline = if self.line_events.is_empty() {
            None
        } else {
            self.line_baseline
        };
        if let Some(baseline) = span_baseline {
            // SPAN PATH. Save end-of-line state, rewind the tracked quantities to
            // the baseline, walk events applying each at its dot, then restore
            // the end-of-line state (so sprites / S/H / left-column below use the
            // final register/CRAM values).
            //
            // The baseline is CLONED (not taken) and the event buffer is restored
            // below, so in interlace mode 2 the second woven field (`out_y | 1`)
            // re-runs this identical span walk from the same start-of-line state.
            // `begin_scanline` clears both per line.
            let saved_registers = self.registers;
            let saved_cram = self.cram;
            let saved_vsram = self.vsram;
            let events = core::mem::take(&mut self.line_events);

            self.registers = baseline.registers;
            self.cram = baseline.cram;
            self.vsram = baseline.vsram;
            let mut hscroll = baseline.hscroll;
            let mut span_start: u16 = 0;
            for ev in &events {
                let dot = ev.dot.min(width);
                self.render_planes_span(
                    line,
                    out_y,
                    span_start,
                    dot,
                    hscroll,
                    im2,
                    &mut pixel_color,
                    &mut pixel_priority,
                );
                match ev.change {
                    LineChange::Register { reg, value } => {
                        self.registers[reg as usize] = value;
                    }
                    LineChange::Cram { index, value } => {
                        self.cram[index as usize] = value;
                    }
                    LineChange::Vsram { index, value } => {
                        if (index as usize) < VSRAM_ENTRIES {
                            self.vsram[index as usize] = value;
                        }
                    }
                    LineChange::Hscroll { plane, value } => {
                        if plane == 0 {
                            hscroll.0 = value as i16;
                        } else {
                            hscroll.1 = value as i16;
                        }
                    }
                }
                span_start = dot;
            }
            // Final span from the last event to the right edge.
            self.render_planes_span(
                line,
                out_y,
                span_start,
                width,
                hscroll,
                im2,
                &mut pixel_color,
                &mut pixel_priority,
            );

            // Restore the end-of-line state and hand the (now-empty of interest)
            // event buffer back so its capacity is retained for the next line.
            self.registers = saved_registers;
            self.cram = saved_cram;
            self.vsram = saved_vsram;
            self.line_events = events;
        } else {
            // FAST PATH — byte-identical to the pre-mid-line atomic render.
            let hscroll = self.hscroll_for_line(line);
            self.render_planes_span(
                line,
                out_y,
                0,
                width,
                hscroll,
                im2,
                &mut pixel_color,
                &mut pixel_priority,
            );
        }

        // Shadow/highlight mode gate (reg 0x0C bit 3). When disabled, rendering
        // is byte-identical to a build without S/H support (no operator
        // special-casing, plain framebuffer copy at writeback). Sprites and the
        // S/H writeback use END-OF-LINE CRAM / registers: the supported mid-line
        // split is backdrop / plane / palette across the beam for the scroll
        // layers, while sprite colors and the S/H pass sample the final CRAM
        // (a documented approximation — mid-line CRAM changes are reflected in
        // plane pixels per span but not retroactively in sprites).
        let sh = self.registers[0x0C] & 0x08 != 0;
        let bg_color = self.background_pixel();

        // Step 4: Sprites
        self.render_sprites_on_line(
            out_y,
            width,
            &mut pixel_color,
            &mut pixel_priority,
            sh,
            &mut sh_op,
            im2,
        );

        // Step 5: Left column blank (register 0, bit 5)
        if self.registers[0] & 0x20 != 0 {
            for pixel in pixel_color.iter_mut().take(8) {
                *pixel = bg_color;
            }
        }

        // Fold the shadow/highlight intensity into the pixel words: the base
        // intensity comes from the winning pixel's priority (high = normal,
        // otherwise shadow), then any operator sprite steps it once.
        if sh {
            for ((color, &priority), &op) in pixel_color.iter_mut().zip(&pixel_priority).zip(&sh_op)
            {
                let base = vdp_color::base_intensity(priority == 2);
                *color = vdp_color::with_intensity(*color, vdp_color::apply_operator(base, op));
            }
        }
        self.emit_row(out_y, &pixel_color[..stride], sink);

        self.in_hblank = false;
    }

    /// Writes a finished output row of pixel words to the RGBA framebuffer
    /// (when on) at row `y` and hands it to `sink`.
    fn emit_row<S: ScanlineSink>(&mut self, y: u16, row: &[Pixel], sink: &mut S) {
        if !self.framebuffer.is_empty() {
            let stride = row.len();
            let start = usize::from(y) * stride * 4;
            let (out, _) = self.framebuffer[start..start + stride * 4].as_chunks_mut::<4>();
            for (out_px, &p) in out.iter_mut().zip(row) {
                *out_px = vdp_color::rgba(p);
            }
        }
        sink.scanline(&Scanline::new(y, row));
    }

    /// Composites the backdrop + Scroll B + Scroll A/Window planes into the
    /// pixel buffers for the half-open pixel range `[x0, x1)` of `line`.
    ///
    /// This is exactly the original `render_scanline` Steps 1-3, parameterised by
    /// an x span and the horizontal-scroll pair to use (passed in rather than
    /// re-derived, because HSCROLL for a span comes from the mid-line-tracked
    /// value, not a fresh VRAM read). Every other input — backdrop color, scroll
    /// sizes, nametable bases, VSRAM, CRAM, window geometry — is read from
    /// `self`, so the span reflects whatever register/CRAM/VSRAM state the caller
    /// has installed for this span. Called once at full width on the fast path
    /// (byte-identical to the atomic render) and once per span on the span path.
    ///
    /// `out_y` is the physical framebuffer row (== `line` normally, the doubled
    /// weave coordinate in interlace mode 2) and drives the plane vertical
    /// geometry; `im2` selects interlace-mode-2 addressing (16px-tall cells,
    /// `v_cells*16` vertical modulus, 64-byte tile stride). The window
    /// active-region test stays keyed on the source `line`. With `im2 == false`
    /// and `out_y == line` the span is byte-identical to the atomic render.
    #[allow(clippy::too_many_arguments)]
    fn render_planes_span(
        &self,
        line: u16,
        out_y: u16,
        x0: u16,
        x1: u16,
        hscroll: (i16, i16),
        im2: bool,
        pixel_color: &mut [Pixel; 320],
        pixel_priority: &mut [u8; 320],
    ) {
        let width = self.frame_width;
        let x0 = x0.min(width);
        let x1 = x1.min(width);
        if x0 >= x1 {
            return;
        }

        let (h_cells, v_cells) = self.scroll_size();
        let (hscroll_a, hscroll_b) = hscroll;
        let nt_a = self.scroll_a_nametable_addr();
        let nt_b = self.scroll_b_nametable_addr();
        let bg_color = self.background_pixel();
        // Plane vertical modulus: 8px cells normally, 16px cells in interlace
        // mode 2 (LSM=0b11), so the plane wraps over v_cells*16 doubled rows.
        let v_mod = if im2 { v_cells * 16 } else { v_cells * 8 };

        // Step 1: Background fill
        pixel_color[usize::from(x0)..usize::from(x1)].fill(bg_color);

        // CRAM as pixel words, per span because a mid-line CRAM write starts
        // a new span.
        let palette = &vdp_color::palette(&self.cram);
        // Cell is 8px tall normally, 16px in interlace mode 2 (LSM=0b11).
        let cell_h = if im2 { 16 } else { 8 };
        let cell_shift = if im2 { 4 } else { 3 };
        let plane_w = h_cells * 8;
        debug_assert!(h_cells.is_power_of_two() && v_cells.is_power_of_two());
        // In 2-cell vertical-scroll mode VSCROLL changes every 16 screen pixels.
        let per_2cell_vscroll = self.registers[0x0B] & 0x04 != 0;

        // The planes are drawn in runs of pixels that share one cell row:
        // a run ends at a cell edge, at a 2-cell V-scroll column edge, at a
        // window edge or at the span end. Within a run every input is fixed,
        // so the nametable entry and pattern row are fetched once per run.
        //
        // One scrolled plane's run starting at screen x: the decoded cell row,
        // the first pixel of the run within the cell, and the run length.
        let plane_run = |cache: &mut CellRow, nt_base: usize, plane: u8, hscroll: i16, x: u16| {
            let vscroll = self.vscroll_for_column(x / 8, plane);
            // Plane sizes are powers of two (32/64/128 cells), so the wraps
            // are masks; the plane coordinates are then inside the plane.
            let plane_y = out_y.wrapping_add(vscroll) & (v_mod - 1);
            // H-scroll: the scroll value is SUBTRACTED (scrolls right = positive value
            // moves the view left). Genesis H-scroll is a positive offset = scroll left.
            let plane_x = (x as i16).wrapping_sub(hscroll) as u16 & (plane_w - 1);
            let tile_col = plane_x / 8;
            let tile_row = plane_y >> cell_shift;
            let nt_addr = nt_base + (tile_row * h_cells + tile_col) as usize * 2;
            let row = self.plane_cell_row(cache, nt_addr, (plane_y & (cell_h - 1)) as u8, im2);
            let col = plane_x % 8;
            let mut run = (8 - col).min(x1 - x);
            if per_2cell_vscroll {
                run = run.min(16 - x % 16);
            }
            (row, col, run)
        };

        // Step 2: Scroll B (lowest priority plane). Scroll B can overwrite
        // the background.
        let mut cache = CellRow::EMPTY;
        let mut x = x0;
        while x < x1 {
            let (row, col, run) = plane_run(&mut cache, nt_b, 1, hscroll_b, x);
            composite_cell_run(&row, col, x, run, palette, pixel_color, pixel_priority);
            x += run;
        }

        // Step 3: Scroll A + Window plane
        // The window plane REPLACES Scroll A in its active region.
        // Compute window coverage for this scanline.
        let (win_left, win_right) = self.window_h_range(width);
        let (win_top, win_bottom) = self.window_v_range();
        let window_active_on_line = line >= win_top && line < win_bottom;
        let nt_win = self.window_nametable_addr();
        let win_nt_width = self.window_nametable_width();

        // A non-transparent window pixel replaces Scroll A; a transparent one
        // lets Scroll B (already composited) show through. Scroll A and the
        // window draw over Scroll B at the same or higher priority.
        let mut cache_a = CellRow::EMPTY;
        let mut cache_win = CellRow::EMPTY;
        let mut x = x0;
        while x < x1 {
            let in_window = window_active_on_line && x >= win_left && x < win_right;
            let (row, col, run) = if in_window {
                // Window plane: does NOT scroll, coordinates are screen-relative.
                // In interlace mode 2 the cell is 16px tall, so the cell row is
                // out_y>>4 and the row-in-cell is out_y&15 with 64-byte tile stride.
                let tile_col = x / 8;
                let tile_row = out_y / cell_h;
                let nt_addr = nt_win + (tile_row * win_nt_width + tile_col) as usize * 2;
                let row_in_cell = (out_y % cell_h) as u8;
                let row = self.plane_cell_row(&mut cache_win, nt_addr, row_in_cell, im2);
                let col = x % 8;
                (row, col, (8 - col).min(x1 - x).min(win_right - x))
            } else {
                let (row, col, mut run) = plane_run(&mut cache_a, nt_a, 0, hscroll_a, x);
                if window_active_on_line && x < win_left {
                    run = run.min(win_left - x);
                }
                (row, col, run)
            };
            composite_cell_run(&row, col, x, run, palette, pixel_color, pixel_priority);
            x += run;
        }
    }

    /// Renders sprites that intersect the given output row `out_y`.
    ///
    /// `out_y` is the doubled vertical weave coordinate in interlace mode 2
    /// (== the source line otherwise). When `im2` is set, sprite Y is un-doubled
    /// (`SAT_Y` - 0x100), sprite height and rows are doubled (`v_size`*16 lines,
    /// 16 rows/cell), the tile name is masked to 10 bits and the tile pattern
    /// uses the 64-byte-stride addressing. Horizontal geometry, per-line sprite
    /// limits, masking and shadow/highlight handling are unchanged.
    #[allow(clippy::too_many_arguments)]
    fn render_sprites_on_line(
        &mut self,
        out_y: u16,
        width: u16,
        pixel_color: &mut [Pixel; 320],
        pixel_priority: &mut [u8; 320],
        sh: bool,
        sh_op: &mut [u8; 320],
        im2: bool,
    ) {
        let sat_base = self.sprite_table_addr();
        let mut sprites_on_line: usize = 0;
        // Per-mode sprite limits: H40 evaluates 80 sprites/frame and 20/line,
        // H32 evaluates 64/frame and 16/line.
        let (max_total, max_per_line) = if self.is_h40() {
            (MAX_SPRITES_TOTAL_H40, MAX_SPRITES_PER_LINE_H40)
        } else {
            (MAX_SPRITES_TOTAL_H32, MAX_SPRITES_PER_LINE_H32)
        };
        // Per-line sprite pixel-DOT budget: H40 fetches up to 320 sprite pixels
        // per line, H32 up to 256. Once the cumulative width of the sprites
        // processed this line exceeds it, the remaining (lower-priority) sprites
        // are cut and the overflow flag is set — games rely on this for masking.
        let dot_budget: u32 = if self.is_h40() { 320 } else { 256 };
        let mut dot_total: u32 = 0;
        // Track which pixels already have a sprite — earlier sprites in the
        // link list have higher visual priority and should not be overwritten
        // by later sprites at the same priority level.
        let mut pixel_has_sprite = [false; 320];
        // Sprites take end-of-line CRAM (see `render_row`).
        let cram = vdp_color::palette(&self.cram);
        // X=0 sprite masking bookkeeping (see the mask handling below).
        let mut first_sprite_on_line = true;
        // Whether THIS line overflowed (count or dot budget). Recorded into
        // `prev_line_sprite_overflow` only at the very end, so the current line's
        // masking logic sees the PREVIOUS line's value, not this line's.
        let mut line_overflowed = false;

        // Walk the sprite link list
        let mut sprite_index: u8 = 0;
        let mut sprites_visited: usize = 0;

        loop {
            if sprites_visited >= max_total {
                break;
            }
            sprites_visited += 1;

            let entry_addr = sat_base + usize::from(sprite_index) * 8;
            let word0 = self.vram_read_word(entry_addr);
            let word1 = self.vram_read_word(entry_addr + 2);
            let word2 = self.vram_read_word(entry_addr + 4);
            let word3 = self.vram_read_word(entry_addr + 6);

            // Each vertical cell spans 8 lines, or 16 doubled lines in interlace
            // mode 2; `sprite_row` applies the matching Y width and offset.
            let cell: u8 = if im2 { 16 } else { 8 };
            let v_size = ((word1 >> 8) & 0x03) as u8 + 1; // 1-4 tiles
            let h_size = ((word1 >> 10) & 0x03) as u8 + 1;
            let link = (word1 & 0x7F) as u8;

            let sprite_height = u16::from(v_size) * u16::from(cell);

            // Check if this sprite intersects the current output row
            if let Some(row_in_sprite) = vdp_interlace::sprite_row(out_y, word0, sprite_height, im2)
            {
                // Per-line sprite COUNT limit reached: this is an overflow
                // condition (like exceeding the dot budget) — latch it and stop.
                if sprites_on_line >= max_per_line {
                    self.sprite_overflow = true;
                    line_overflowed = true;
                    break;
                }

                // Raw X BEFORE the -128 screen offset. A raw X of 0 marks a
                // "mask sprite" used for the sprite-masking mechanism.
                let raw_x = word3 & 0x01FF;

                // ---- X=0 sprite masking ----
                // Source: Charles MacDonald's Genesis VDP notes and the
                // Nemesis "Sprite Masking and Overflow Test" ROM, which document
                // two masking modes:
                //   Mode 1: a raw-X==0 mask sprite that is NOT the first sprite
                //           on the line hides every remaining (lower-priority)
                //           sprite on that scanline.
                //   Mode 2: if the FIRST sprite on the line is a mask sprite AND
                //           the PREVIOUS line overflowed its sprite budget, that
                //           first mask sprite also masks the line.
                // A first-on-line mask sprite with no prior-line overflow is
                // inert: it sits fully off-screen (X = -128) and draws nothing,
                // but still consumes a sprite/dot slot before the next sprite.
                if raw_x == 0 {
                    if !first_sprite_on_line || self.prev_line_sprite_overflow {
                        // Mode 1 (not first) or Mode 2 (first + prev-line
                        // overflow): masking triggers — stop the sprite walk.
                        break;
                    }
                    // Inert first-on-line mask: count it (sprite + dot slot) and
                    // move on without drawing anything.
                    first_sprite_on_line = false;
                    sprites_on_line += 1;
                    dot_total += u32::from(h_size) * 8;
                    if dot_total > dot_budget {
                        self.sprite_overflow = true;
                        line_overflowed = true;
                        break;
                    }
                    if link == 0 {
                        break;
                    }
                    sprite_index = link;
                    continue;
                }

                first_sprite_on_line = false;
                sprites_on_line += 1;

                // Per-line sprite dot budget: accumulate this sprite's pixel
                // width; if the running total exceeds the budget, cut it (and the
                // rest of the line) and latch overflow.
                dot_total += u32::from(h_size) * 8;
                if dot_total > dot_budget {
                    self.sprite_overflow = true;
                    line_overflowed = true;
                    break;
                }

                let sprite_x = raw_x.wrapping_sub(128);

                // Decode sprite attributes
                let priority = word2 & 0x8000 != 0;
                let palette = ((word2 >> 13) & 0x03) as u8;
                let vflip = word2 & 0x1000 != 0;
                let hflip = word2 & 0x0800 != 0;
                // IM2 masks the tile name to 10 bits (vs 11 normally).
                let base_tile = word2 & if im2 { 0x03FF } else { 0x07FF };

                // `sprite_row` bounds the row by the height (at most 64).
                let row_in_sprite = row_in_sprite as u8;
                let actual_row = if vflip {
                    v_size * cell - 1 - row_in_sprite
                } else {
                    row_in_sprite
                };

                let tile_row = actual_row / cell;
                let pixel_row = actual_row % cell;
                let palette_colors = &cram[usize::from(palette) * 16..][..16];

                for hcell in 0..h_size {
                    let actual_hcell = if hflip { h_size - 1 - hcell } else { hcell };
                    // Tile index: tiles are arranged column-major in multi-cell sprites
                    // tile = base + hcell * v_size + tile_row
                    let tile_index = base_tile
                        + u16::from(actual_hcell) * u16::from(v_size)
                        + u16::from(tile_row);
                    // One pattern-row fetch per cell (horizontal flip applied).
                    let mut bits = self.pattern_row(tile_index, pixel_row, false, hflip, im2);
                    // A transparent pixel draws, records and collides with
                    // nothing, so a transparent cell row is skipped whole.
                    if bits == 0 {
                        continue;
                    }

                    for pixel_col in 0u16..8 {
                        let color_index = vdp_pattern::top(bits);
                        bits = vdp_pattern::next(bits);
                        let screen_x = sprite_x.wrapping_add(u16::from(hcell) * 8 + pixel_col);
                        if screen_x >= width {
                            continue;
                        }

                        if color_index == 0 {
                            continue; // Transparent
                        }

                        let xi = screen_x as usize;

                        // Shadow/highlight operator sprites: palette 3, color
                        // index 14 (highlight) or 15 (shadow). They do NOT draw
                        // color or set priority; they record a modifier for the
                        // pixel behind them, but only if no color sprite has
                        // already drawn in front (front-to-back order) and no
                        // nearer operator was already recorded.
                        if sh && palette == 3 && (color_index == 14 || color_index == 15) {
                            if !pixel_has_sprite[xi] && sh_op[xi] == 0 {
                                sh_op[xi] = if color_index == 15 {
                                    vdp_color::OP_SHADOW
                                } else {
                                    vdp_color::OP_HIGHLIGHT
                                };
                            }
                            continue;
                        }

                        // Sprite collision: an opaque sprite pixel is about to be
                        // placed where another opaque sprite pixel already sits on
                        // this line — latch the collision flag (status bit 5).
                        if pixel_has_sprite[xi] {
                            self.sprite_collision = true;
                        }

                        let pri_level = if priority { 2 } else { 1 };

                        // Sprite compositing rules:
                        // - Sprites overwrite plane pixels at same or higher priority (>=)
                        // - Earlier sprites in link list win over later sprites at
                        //   same priority (only strictly higher priority can overwrite)
                        let can_draw = if pixel_has_sprite[xi] {
                            pri_level > pixel_priority[xi]
                        } else {
                            pri_level >= pixel_priority[xi]
                        };
                        if can_draw {
                            pixel_color[xi] = palette_colors[usize::from(color_index)];
                            pixel_priority[xi] = pri_level;
                            pixel_has_sprite[xi] = true;
                        }
                    }
                }
            }

            // Follow link list
            if link == 0 {
                break;
            }
            sprite_index = link;
        }

        // Publish this line's overflow state for the NEXT line's X=0 masking
        // (Mode 2 exception). Done last so the walk above saw the previous
        // line's value.
        self.prev_line_sprite_overflow = line_overflowed;
    }

    /// Snapshot for save states.
    #[must_use]
    pub fn snapshot(&self) -> VdpSnapshot {
        VdpSnapshot {
            vram: self.vram.to_vec(),
            cram: self.cram.to_vec(),
            vsram: self.vsram.to_vec(),
            registers: self.registers.to_vec(),
            control_state: self
                .command
                .pending_first_word()
                .map_or(ControlState::Idle, ControlState::PendingSecond),
            address: self.command.address(),
            scanline: self.scanline,
            dot: self.dot,
            auto_increment: self.auto_increment,
            access_type: self.command.access(),
            in_vblank: self.in_vblank,
            in_hblank: self.in_hblank,
            dma_pending: self.dma_pending,
            dma_fill_pending: self.dma_fill_pending,
            h_interrupt_counter: self.h_interrupt_counter,
            h_interrupt_pending: self.h_interrupt_pending,
            control_code: self.command.code(),
            odd_frame: self.field.odd(),
            vint_pending: self.vint_pending,
            dma_busy_cpu_cycles: self.dma_busy_cpu_cycles,
            region: self.region,
            sprite_overflow: self.sprite_overflow,
            sprite_collision: self.sprite_collision,
            prev_line_sprite_overflow: self.prev_line_sprite_overflow,
            fifo_len: self.fifo_len,
            fifo_drain_counter: self.fifo_drain_counter,
            addr_latch: Some(self.command.addr_latch()),
            interlace: Some(self.field.mode()),
            fifo_words: self.fifo_words,
            fifo_index: self.fifo_index,
        }
    }

    /// Restores VDP state from a snapshot. The framebuffer is left untouched
    /// (it is re-derived when subsequent scanlines are rendered).
    pub fn restore(&mut self, snap: &VdpSnapshot) {
        self.vram.copy_from_slice(&snap.vram);
        // CRAM holds only `0BBB0GGG0RRR` bits (every write masks them); mask a
        // loaded snapshot too, since the renderer uses CRAM words as pixels.
        for (dst, &src) in self.cram.iter_mut().zip(&snap.cram) {
            *dst = src & vdp_color::CRAM_MASK;
        }
        self.vsram.copy_from_slice(&snap.vsram);
        self.registers.copy_from_slice(&snap.registers);
        // The access type is derived from the code register, so the saved
        // `access_type` is not read back.
        self.command = CommandLatch::from_parts(
            snap.control_code,
            snap.address,
            snap.addr_latch
                .unwrap_or(snap.address & vdp_command::ADDR_HI_MASK),
        );
        if let ControlState::PendingSecond(first) = snap.control_state {
            // A register-shaped word cannot be pending; if a corrupt save
            // holds one, it is dropped rather than written to a register.
            let _ = self.command.write(first, false, 0);
        }
        self.scanline = snap.scanline;
        self.dot = snap.dot;
        self.auto_increment = snap.auto_increment;
        self.in_vblank = snap.in_vblank;
        self.in_hblank = snap.in_hblank;
        self.dma_pending = snap.dma_pending;
        self.dma_fill_pending = snap.dma_fill_pending;
        self.h_interrupt_counter = snap.h_interrupt_counter;
        self.h_interrupt_pending = snap.h_interrupt_pending;
        let interlace = snap
            .interlace
            .unwrap_or_else(|| InterlaceMode::from_mode_register(snap.registers[0x0C]));
        self.field = FieldState::from_parts(interlace, snap.odd_frame);
        self.vint_pending = snap.vint_pending;
        self.dma_busy_cpu_cycles = snap.dma_busy_cpu_cycles;
        self.region = snap.region;
        self.sprite_overflow = snap.sprite_overflow;
        self.sprite_collision = snap.sprite_collision;
        self.prev_line_sprite_overflow = snap.prev_line_sprite_overflow;
        self.fifo_len = snap.fifo_len;
        self.fifo_drain_counter = snap.fifo_drain_counter;
        self.fifo_words = snap.fifo_words;
        self.fifo_index = snap.fifo_index & 3;
        // frame_width, frame_height and frame_interlace_double are derived
        // per-frame caches (not serialized). Recompute them from the restored
        // state so the returned framebuffer dimensions are coherent even before
        // the next frame renders.
        self.frame_width = self.screen_width();
        self.frame_height = self.active_height() as u16;
        self.frame_interlace_double = self.field.mode().is_double();
    }
}

impl Default for Vdp {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // NTSC nominal active-scanline count, used by the H-interrupt VBlank-reload
    // test. Non-test code uses the region-aware `active_height()` instead.
    use crate::timing::ACTIVE_SCANLINES;

    #[test]
    fn register_write() {
        let mut vdp = Vdp::new();
        // Write 0x42 to register 5: command = 0x8542
        vdp.write_control(0x8542, None);
        assert_eq!(vdp.registers[5], 0x42);
    }

    #[test]
    fn auto_increment_register() {
        let mut vdp = Vdp::new();
        // Set auto-increment (reg 0x0F) to 2
        vdp.write_control(0x8F02, None);
        assert_eq!(vdp.auto_increment, 2);
    }

    #[test]
    fn vram_write_and_read() {
        let mut vdp = Vdp::new();
        // Set auto-increment to 2
        vdp.write_control(0x8F02, None);
        // Set up VRAM write to address 0x0000
        // First word:  CD1-0=01 (VRAM write), A13-0=0x0000 -> 0x4000
        // Second word: CD5-2=0000, A15-14=00 -> 0x0000
        vdp.write_control(0x4000, None);
        vdp.write_control(0x0000, None);
        // Write data
        vdp.write_data(0xABCD, None);

        // Set up VRAM read from address 0x0000
        vdp.write_control(0x0000, None);
        vdp.write_control(0x0000, None);
        let val = vdp.read_data();
        assert_eq!(val, 0xABCD);
    }

    #[test]
    fn cram_write_masks_to_9bit() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8F02, None);
        // CRAM write: CD=0011 -> first word has CD1-0=11, addr=0
        vdp.write_control(0xC000, None);
        vdp.write_control(0x0000, None);
        vdp.write_data(0xFFFF, None);
        // Should be masked to 0x0EEE
        vdp.write_control(0x0000, None); // CRAM read setup
        vdp.write_control(0x0020, None); // CD5-2=1000
        // Direct check via snapshot
        let snap = vdp.snapshot();
        assert_eq!(snap.cram[0], 0x0EEE);
    }

    #[test]
    fn color_conversion() {
        // Full white: 0x0EEE -> (7,7,7) -> (255,255,255) approximately
        let rgba = Vdp::color_to_rgba(0x0EEE);
        assert_eq!(rgba[0], 255); // R
        assert_eq!(rgba[1], 255); // G
        assert_eq!(rgba[2], 255); // B

        // Pure red: 0x000E
        let rgba = Vdp::color_to_rgba(0x000E);
        assert_eq!(rgba[0], 255);
        assert_eq!(rgba[1], 0);
        assert_eq!(rgba[2], 0);

        // Black: 0x0000
        let rgba = Vdp::color_to_rgba(0x0000);
        assert_eq!(rgba[0], 0);
        assert_eq!(rgba[1], 0);
        assert_eq!(rgba[2], 0);
    }

    #[test]
    fn status_register_vblank_flag() {
        let mut vdp = Vdp::new();
        assert_eq!(vdp.read_status() & 0x0008, 0);
        vdp.in_vblank = true;
        assert_ne!(vdp.read_status() & 0x0008, 0);
    }

    // ---- Rendering tests ----

    /// Helper: set up VDP for basic rendering (display enabled, H40 mode,
    /// 32x32 scroll size, auto-increment 2).
    fn setup_vdp_for_rendering() -> Vdp {
        let mut vdp = Vdp::new();
        // Register 1: display enable (bit 6) + DMA enable (bit 4)
        vdp.registers[1] = 0x74; // 0b0111_0100
        // Register 0x0C: H40 mode (bit 7)
        vdp.registers[0x0C] = 0x81;
        // Register 0x10: scroll size 32x32 (0x00)
        vdp.registers[0x10] = 0x00;
        // Register 0x0F: auto-increment = 2
        vdp.registers[0x0F] = 0x02;
        vdp.auto_increment = 2;
        // Scroll A nametable at 0xC000 (reg 2 = 0x30 -> bits 5-3 = 0b110 -> 6 * 0x2000 = 0xC000)
        vdp.registers[0x02] = 0x30;
        // Scroll B nametable at 0xE000 (reg 4 = 0x07 -> 7 * 0x2000 = 0xE000)
        vdp.registers[0x04] = 0x07;
        // Sprite table at 0xD800 (reg 5 = 0x6C -> 0x6C * 0x200 = 0xD800)
        vdp.registers[0x05] = 0x6C;
        // H-scroll table at 0xDC00 (reg 0x0D = 0x37 -> 0x37 * 0x400 = 0xDC00)
        vdp.registers[0x0D] = 0x37;
        // Background color: palette 0, color 0 (black by default)
        vdp.registers[0x07] = 0x00;
        // H-scroll mode: full screen
        vdp.registers[0x0B] = 0x00;
        vdp
    }

    /// Helper: write a 16-bit word to VRAM at a given address (big-endian).
    fn vram_write_word(vdp: &mut Vdp, addr: usize, value: u16) {
        let a = addr & (VRAM_SIZE - 1);
        let a1 = (a + 1) & (VRAM_SIZE - 1);
        vdp.vram[a] = (value >> 8) as u8;
        vdp.vram[a1] = value as u8;
    }

    /// Helper: write a tile pattern (8x8, 4bpp = 32 bytes) to VRAM.
    /// `rows` contains 8 rows of 8 pixel indices (4-bit each).
    fn write_tile_pattern(vdp: &mut Vdp, tile_index: u16, rows: &[[u8; 8]; 8]) {
        let base = usize::from(tile_index) * 32;
        for (row_idx, row) in rows.iter().enumerate() {
            let row_addr = base + row_idx * 4;
            for col_pair in 0..4 {
                let left = row[col_pair * 2] & 0x0F;
                let right = row[col_pair * 2 + 1] & 0x0F;
                vdp.vram[(row_addr + col_pair) & (VRAM_SIZE - 1)] = (left << 4) | right;
            }
        }
    }

    #[test]
    fn background_color_fills_framebuffer() {
        let mut vdp = setup_vdp_for_rendering();
        // Set background to palette 1, color 2 -> CRAM index 18
        vdp.registers[0x07] = 0x12; // palette 1, color 2
        // Set CRAM[18] to bright green: 0x00E0
        vdp.cram[18] = 0x00E0;

        // All nametable tiles are 0 (tile 0, palette 0, no priority) and
        // tile 0's pattern is all zeros (transparent), so background shows through.
        vdp.render_scanline(0);

        // Check pixel (0, 0) is the background color (green)
        let expected = Vdp::color_to_rgba(0x00E0);
        assert_eq!(vdp.framebuffer[0], expected[0]); // R
        assert_eq!(vdp.framebuffer[1], expected[1]); // G
        assert_eq!(vdp.framebuffer[2], expected[2]); // B
        assert_eq!(vdp.framebuffer[3], 0xFF); // A

        // Check another pixel mid-screen
        let offset = 160 * 4;
        assert_eq!(vdp.framebuffer[offset], expected[0]);
        assert_eq!(vdp.framebuffer[offset + 1], expected[1]);
    }

    #[test]
    fn simple_tile_renders_correctly() {
        let mut vdp = setup_vdp_for_rendering();

        // Put a solid color in palette 0, color 1
        // Red: 0x000E
        vdp.cram[1] = 0x000E;

        // Write a tile pattern at tile index 1: all pixels = color 1
        let solid_tile = [[1u8; 8]; 8];
        write_tile_pattern(&mut vdp, 1, &solid_tile);

        // Write nametable entry at position (0,0) in Scroll A to point to tile 1
        // No priority, palette 0, no flip, tile index 1
        let nt_a_base = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a_base, 0x0001); // tile index 1

        // Render scanline 0
        vdp.render_scanline(0);

        // Pixels 0-7 on line 0 should be red (tile 1, palette 0, color 1)
        let expected = Vdp::color_to_rgba(0x000E);
        for x in 0..8usize {
            let offset = x * 4;
            assert_eq!(
                &vdp.framebuffer[offset..offset + 4],
                &expected,
                "pixel at x={x} should be red"
            );
        }

        // Pixel 8 should be background (tile 0 is transparent -> BG)
        let bg = vdp.background_color();
        let offset = 8 * 4;
        assert_eq!(
            &vdp.framebuffer[offset..offset + 4],
            &bg,
            "pixel at x=8 should be background"
        );
    }

    #[test]
    fn tile_horizontal_flip() {
        let mut vdp = setup_vdp_for_rendering();

        // Palette 0, color 1 = red, color 2 = blue
        vdp.cram[1] = 0x000E; // red
        vdp.cram[2] = 0x0E00; // blue

        // Tile 1: left half red, right half blue
        let mut pattern = [[0u8; 8]; 8];
        for row in &mut pattern {
            row[..4].fill(1); // red
            row[4..8].fill(2); // blue
        }
        write_tile_pattern(&mut vdp, 1, &pattern);

        // Nametable entry: tile 1, hflip set (bit 11)
        let nt_a_base = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a_base, 0x0801); // hflip + tile 1

        vdp.render_scanline(0);

        // With hflip, left half should be blue, right half should be red
        let blue = Vdp::color_to_rgba(0x0E00);
        let red = Vdp::color_to_rgba(0x000E);
        for x in 0..4usize {
            let offset = x * 4;
            assert_eq!(
                &vdp.framebuffer[offset..offset + 4],
                &blue,
                "pixel at x={x} should be blue (flipped)"
            );
        }
        for x in 4..8usize {
            let offset = x * 4;
            assert_eq!(
                &vdp.framebuffer[offset..offset + 4],
                &red,
                "pixel at x={x} should be red (flipped)"
            );
        }
    }

    #[test]
    fn priority_high_overwrites_low() {
        let mut vdp = setup_vdp_for_rendering();

        vdp.cram[1] = 0x000E; // red (palette 0, color 1)
        vdp.cram[2] = 0x0E00; // blue (palette 0, color 2)

        // Tile 1: solid color 1 (red) - for Scroll B
        let solid_red = [[1u8; 8]; 8];
        write_tile_pattern(&mut vdp, 1, &solid_red);

        // Tile 2: solid color 2 (blue) - for Scroll A
        let solid_blue = [[2u8; 8]; 8];
        write_tile_pattern(&mut vdp, 2, &solid_blue);

        // Scroll B nametable: tile 1, HIGH priority (bit 15)
        let nt_b_base = vdp.scroll_b_nametable_addr();
        vram_write_word(&mut vdp, nt_b_base, 0x8001); // priority + tile 1

        // Scroll A nametable: tile 2, LOW priority
        let nt_a_base = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a_base, 0x0002); // no priority + tile 2

        vdp.render_scanline(0);

        // Scroll B has high priority, Scroll A has low priority.
        // Scroll A at low priority (level 1) should overwrite Scroll B at
        // high priority (level 2)? No: Scroll B is processed first, sets
        // priority level 2. Scroll A at level 1 cannot overwrite level 2.
        // So the pixel should be RED (Scroll B wins with high priority).
        let expected = Vdp::color_to_rgba(0x000E);
        assert_eq!(&vdp.framebuffer[0..4], &expected);
    }

    #[test]
    fn vblank_flag_set_at_correct_scanline() {
        let mut vdp = Vdp::new();

        // Before any scanlines, not in vblank
        assert!(!vdp.in_vblank());

        // Simulate scanlines 0..223 (active)
        for line in 0..224 {
            vdp.begin_scanline(line);
        }
        // Still not in vblank (set externally by core)
        assert!(!vdp.in_vblank());

        // Core sets vblank at scanline 224
        vdp.set_vblank(true);
        assert!(vdp.in_vblank());
        assert_ne!(vdp.read_status() & 0x0008, 0);

        // End frame clears it (actually core does via set_vblank(false))
        vdp.set_vblank(false);
        assert!(!vdp.in_vblank());
    }

    #[test]
    fn begin_scanline_sets_hblank_and_scanline() {
        let mut vdp = Vdp::new();
        vdp.registers[0x0A] = 0x0A; // H-interrupt counter reload value

        vdp.begin_scanline(0);
        assert_eq!(vdp.scanline(), 0);
        assert!(vdp.in_hblank);
        assert_eq!(vdp.h_interrupt_counter, 10); // Reloaded at line 0

        vdp.begin_scanline(42);
        assert_eq!(vdp.scanline(), 42);
        assert!(vdp.in_hblank);
    }

    #[test]
    fn end_frame_resets_scanline() {
        let mut vdp = Vdp::new();
        vdp.scanline = 200;
        vdp.in_hblank = true;
        vdp.end_frame();
        assert_eq!(vdp.scanline(), 0);
        assert!(!vdp.in_hblank);
    }

    #[test]
    fn display_disabled_renders_background() {
        let mut vdp = Vdp::new();
        // Display disabled (reg 1 bit 6 clear)
        vdp.registers[1] = 0x04;
        // Set background color
        vdp.registers[0x07] = 0x00;
        vdp.cram[0] = 0x0EEE; // white

        vdp.render_scanline(0);

        let expected = Vdp::color_to_rgba(0x0EEE);
        assert_eq!(&vdp.framebuffer[0..4], &expected);
    }

    // ---- DMA tests ----

    #[test]
    fn dma_68k_to_vram() {
        let mut vdp = setup_vdp_for_rendering();

        // Set up DMA source registers: address 0x000100 (word address = 0x80)
        // Source byte address = word_addr << 1 = 0x000100
        vdp.registers[0x15] = 0x80; // low byte of word address
        vdp.registers[0x16] = 0x00; // mid byte
        vdp.registers[0x17] = 0x00; // high byte (bits 6-7 = 00 = 68K to VRAM)

        // DMA length: 4 words
        vdp.registers[0x13] = 0x04;
        vdp.registers[0x14] = 0x00;

        // Set destination to VRAM address 0x0000
        vdp.command = CommandLatch::from_parts(0x01, 0x0000, 0);
        vdp.dma_pending = true;

        // Provide a source data callback (simulated ROM)
        let mut source_data: Vec<u8> = vec![0; 0x200];
        source_data[0x100] = 0xAB;
        source_data[0x101] = 0xCD;
        source_data[0x102] = 0x12;
        source_data[0x103] = 0x34;
        source_data[0x104] = 0x56;
        source_data[0x105] = 0x78;
        source_data[0x106] = 0x9A;
        source_data[0x107] = 0xBC;

        let source = source_data.clone();
        let mut read_word = |addr: u32| -> u16 {
            let offset = addr as usize;
            if offset + 1 < source.len() {
                u16::from(source[offset]) << 8 | u16::from(source[offset + 1])
            } else {
                0
            }
        };

        vdp.run_dma(&mut read_word);

        // Verify VRAM contents
        assert!(!vdp.dma_pending());
        assert_eq!(vdp.vram[0], 0xAB);
        assert_eq!(vdp.vram[1], 0xCD);
        assert_eq!(vdp.vram[2], 0x12);
        assert_eq!(vdp.vram[3], 0x34);
        assert_eq!(vdp.vram[4], 0x56);
        assert_eq!(vdp.vram[5], 0x78);
        assert_eq!(vdp.vram[6], 0x9A);
        assert_eq!(vdp.vram[7], 0xBC);

        // Length registers should be zeroed
        assert_eq!(vdp.registers[0x13], 0);
        assert_eq!(vdp.registers[0x14], 0);
    }

    #[test]
    fn dma_vram_fill() {
        let mut vdp = setup_vdp_for_rendering();

        // Set DMA length to 8 words
        vdp.registers[0x13] = 0x08;
        vdp.registers[0x14] = 0x00;
        // DMA mode: VRAM fill (reg 0x17 bits 7-6 = 10)
        vdp.registers[0x17] = 0x80;

        // Set destination address and access type
        vdp.command = CommandLatch::from_parts(0x01, 0x0000, 0);
        vdp.dma_fill_pending = true;

        // The data-port write is written normally first, then the fill writes
        // its high byte (0xFF) to the other byte (`addr ^ 1`) of the next 8
        // addresses, as in GPGX.
        vdp.write_data(0xFF00, None);

        // First word holds the full write value.
        assert_eq!(vdp.vram[0], 0xFF);
        assert_eq!(vdp.vram[1], 0x00);
        // Then 8 fill bytes at 2, 4, .., 16 (auto-increment 2), each landing
        // on the odd byte of its word.
        for i in 1..=8 {
            let addr = i * 2;
            assert_eq!(vdp.vram[addr + 1], 0xFF, "VRAM fill at addr {addr}");
            assert_eq!(vdp.vram[addr], 0x00, "even byte of {addr} untouched");
        }
        assert_eq!(vdp.vram[19], 0x00, "fill wrote more than its length");
        // Source registers advance by the length even for a fill.
        assert_eq!(vdp.registers[0x15], 0x08);

        // DMA fill pending should be cleared
        assert!(!vdp.dma_fill_pending);
        // Length registers should be zeroed
        assert_eq!(vdp.registers[0x13], 0);
        assert_eq!(vdp.registers[0x14], 0);
    }

    #[test]
    fn dma_trigger_via_control_port() {
        let mut vdp = setup_vdp_for_rendering();

        // Set up DMA registers for 68K-to-VRAM
        vdp.registers[0x13] = 0x10; // length = 16 words
        vdp.registers[0x14] = 0x00;
        vdp.registers[0x15] = 0x00; // source word address 0
        vdp.registers[0x16] = 0x00;
        vdp.registers[0x17] = 0x00; // mode = 00 (68K to VRAM)

        // DMA requires reg 1 bit 4 set (already done in setup_vdp_for_rendering)
        assert!(vdp.registers[1] & 0x10 != 0);

        // Two-word control port command with CD5 set:
        // First word: CD1-0=01 (VRAM write), address low bits
        // Second word: CD5=1 (DMA), remaining address/CD bits
        // CD = 0b10_0001 = 0x21 (VRAM write + DMA)
        // First word: bits 15-14 = CD1-0 = 01, bits 13-0 = addr low = 0
        // -> first = 0x4000
        // Second word: bits 7-2 = CD5-2 = 1000_00, bits 1-0 = addr high = 00
        // -> second = 0x0080
        vdp.write_control(0x4000, None);
        vdp.write_control(0x0080, None);

        // DMA should now be pending
        assert!(vdp.dma_pending());
    }

    #[test]
    fn scroll_b_renders_behind_scroll_a() {
        let mut vdp = setup_vdp_for_rendering();

        vdp.cram[1] = 0x000E; // red
        vdp.cram[2] = 0x00E0; // green

        // Tile 1: solid red
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
        // Tile 2: solid green
        write_tile_pattern(&mut vdp, 2, &[[2u8; 8]; 8]);

        // Scroll B: tile 1 (red), no priority
        let nt_b = vdp.scroll_b_nametable_addr();
        vram_write_word(&mut vdp, nt_b, 0x0001);

        // Scroll A: tile 2 (green), no priority
        let nt_a = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a, 0x0002);

        vdp.render_scanline(0);

        // Scroll A should overwrite Scroll B (both low priority, A drawn after B)
        let expected = Vdp::color_to_rgba(0x00E0); // green
        assert_eq!(&vdp.framebuffer[0..4], &expected);
    }

    #[test]
    fn transparent_tile_shows_layer_below() {
        let mut vdp = setup_vdp_for_rendering();

        vdp.cram[1] = 0x000E; // red

        // Tile 1: solid red
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);

        // Scroll B: tile 1 (red)
        let nt_b = vdp.scroll_b_nametable_addr();
        vram_write_word(&mut vdp, nt_b, 0x0001);

        // Scroll A: tile 0 (all transparent — default)
        // Already 0 by default

        vdp.render_scanline(0);

        // Scroll A is transparent, so Scroll B (red) shows through
        let expected = Vdp::color_to_rgba(0x000E);
        assert_eq!(&vdp.framebuffer[0..4], &expected);
    }

    #[test]
    fn tile_pixel_extracts_nibbles_correctly() {
        let mut vdp = Vdp::new();

        // Write tile 0 with a specific pattern
        // Row 0: pixels [0xA, 0xB, 0xC, 0xD, 0x1, 0x2, 0x3, 0x4]
        let row0 = [0xA, 0xB, 0xC, 0xD, 0x1, 0x2, 0x3, 0x4];
        let mut pattern = [[0u8; 8]; 8];
        pattern[0] = row0;
        write_tile_pattern(&mut vdp, 0, &pattern);

        for (col, &expected) in row0.iter().enumerate() {
            let got = vdp.tile_pixel(0, 0, col as u8, false, false, false);
            assert_eq!(got, expected, "tile_pixel at col {col}");
        }
    }

    #[test]
    fn scroll_size_decoding() {
        let mut vdp = Vdp::new();

        vdp.registers[0x10] = 0x00; // 32x32
        assert_eq!(vdp.scroll_size(), (32, 32));

        vdp.registers[0x10] = 0x01; // 64x32
        assert_eq!(vdp.scroll_size(), (64, 32));

        vdp.registers[0x10] = 0x11; // 64x64
        assert_eq!(vdp.scroll_size(), (64, 64));

        vdp.registers[0x10] = 0x33; // 128x128
        assert_eq!(vdp.scroll_size(), (128, 128));

        // Invalid (0b10) treated as 32
        vdp.registers[0x10] = 0x22;
        assert_eq!(vdp.scroll_size(), (32, 32));
    }

    // ---- Window plane tests ----

    #[test]
    fn window_plane_renders_over_scroll_a() {
        let mut vdp = setup_vdp_for_rendering();

        // Set up colors: palette 0 color 1 = red, palette 0 color 2 = green
        vdp.cram[1] = 0x000E; // red
        vdp.cram[2] = 0x00E0; // green

        // Tile 1: solid red (for Scroll A)
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
        // Tile 2: solid green (for window)
        write_tile_pattern(&mut vdp, 2, &[[2u8; 8]; 8]);

        // Fill Scroll A nametable with tile 1 (red) across the full row
        let nt_a = vdp.scroll_a_nametable_addr();
        let (h_cells, _) = vdp.scroll_size();
        for col in 0..h_cells {
            vram_write_word(&mut vdp, nt_a + col as usize * 2, 0x0001);
        }

        // Window nametable at 0xA000 (reg 0x03 = 0x28 -> 0x28 & 0x3E = 0x28, 0x28 << 10 = 0xA000)
        vdp.registers[0x03] = 0x28;
        let nt_win = vdp.window_nametable_addr();
        assert_eq!(nt_win, 0xA000);

        // Fill window nametable with tile 2 (green) across the full row
        // Window nametable width in H40 mode = 64 cells
        let win_nt_width: u16 = 64;
        for col in 0..win_nt_width {
            vram_write_word(&mut vdp, nt_win + col as usize * 2, 0x0002);
        }

        // Configure window: left boundary at 160 px (10 cells * 16 px/unit = 160 px),
        // full vertical.
        // Register 0x11: left side (bit 7 = 0), count = 10 (0x0A)
        vdp.registers[0x11] = 0x0A;
        // Register 0x12: full vertical (bit 7 = 0), cell count = 31 (0x1F) -> 248 lines, covers 224
        vdp.registers[0x12] = 0x1F;

        vdp.render_scanline(0);

        // Pixel 0 should be green (window plane)
        let green = Vdp::color_to_rgba(0x00E0);
        assert_eq!(
            &vdp.framebuffer[0..4],
            &green,
            "pixel 0 should be green (window)"
        );

        // Pixel 160 should be red (Scroll A, outside window)
        let red = Vdp::color_to_rgba(0x000E);
        let offset = 160 * 4;
        assert_eq!(
            &vdp.framebuffer[offset..offset + 4],
            &red,
            "pixel 160 should be red (scroll A outside window)"
        );
    }

    #[test]
    fn window_plane_disabled_shows_scroll_a() {
        let mut vdp = setup_vdp_for_rendering();

        // Set up color: palette 0 color 1 = red
        vdp.cram[1] = 0x000E; // red

        // Tile 1: solid red
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);

        // Scroll A nametable: tile 1 at position (0,0)
        let nt_a = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a, 0x0001);

        // Window registers at 0 — no coverage
        // Register 0x11 = 0x00: left side, 0 cells -> (0, 0) range = empty
        vdp.registers[0x11] = 0x00;
        // Register 0x12 = 0x00: top side, 0 cells -> (0, 0) range = empty
        vdp.registers[0x12] = 0x00;

        vdp.render_scanline(0);

        // Pixel 0 should be red (Scroll A, no window active)
        let red = Vdp::color_to_rgba(0x000E);
        assert_eq!(
            &vdp.framebuffer[0..4],
            &red,
            "pixel 0 should be red (scroll A, no window)"
        );
    }

    #[test]
    fn window_plane_right_side() {
        let mut vdp = setup_vdp_for_rendering();

        // Set up colors: palette 0 color 1 = red, palette 0 color 2 = green
        vdp.cram[1] = 0x000E; // red
        vdp.cram[2] = 0x00E0; // green

        // Tile 1: solid red (for Scroll A)
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
        // Tile 2: solid green (for window)
        write_tile_pattern(&mut vdp, 2, &[[2u8; 8]; 8]);

        // Fill Scroll A nametable with tile 1 (red) across full row
        let nt_a = vdp.scroll_a_nametable_addr();
        let (h_cells, _) = vdp.scroll_size();
        for col in 0..h_cells {
            vram_write_word(&mut vdp, nt_a + col as usize * 2, 0x0001);
        }

        // Window nametable at 0xA000
        vdp.registers[0x03] = 0x28;
        let nt_win = vdp.window_nametable_addr();

        // Fill window nametable with tile 2 (green) across full row
        let win_nt_width: u16 = 64;
        for col in 0..win_nt_width {
            vram_write_word(&mut vdp, nt_win + col as usize * 2, 0x0002);
        }

        // Configure window on right side from x=160 rightward, full vertical
        // (10 cells * 16 px/unit = 160 px boundary).
        // Register 0x11: right side (bit 7 = 1), count = 10 -> 0x80 | 0x0A = 0x8A
        vdp.registers[0x11] = 0x8A;
        // Register 0x12: full vertical coverage
        vdp.registers[0x12] = 0x1F;

        vdp.render_scanline(0);

        // Pixel 0 should be red (Scroll A, left of window)
        let red = Vdp::color_to_rgba(0x000E);
        assert_eq!(
            &vdp.framebuffer[0..4],
            &red,
            "pixel 0 should be red (scroll A, left of window)"
        );

        // Pixel 160 should be green (window, right side)
        let green = Vdp::color_to_rgba(0x00E0);
        let offset = 160 * 4;
        assert_eq!(
            &vdp.framebuffer[offset..offset + 4],
            &green,
            "pixel 160 should be green (window, right side)"
        );
    }

    #[test]
    fn h_interrupt_counter_fires_at_zero() {
        let mut vdp = Vdp::new();
        vdp.registers[0x0A] = 0x03; // fire every 4 scanlines
        vdp.registers[0] = 0x10; // enable H-interrupt

        vdp.begin_scanline(0); // counter loaded with 3
        assert!(!vdp.h_interrupt_pending());

        vdp.begin_scanline(1); // counter = 2
        assert!(!vdp.h_interrupt_pending());

        vdp.begin_scanline(2); // counter = 1
        assert!(!vdp.h_interrupt_pending());

        vdp.begin_scanline(3); // counter = 0
        assert!(!vdp.h_interrupt_pending());

        vdp.begin_scanline(4); // counter was 0, now -1 < 0, fire!
        assert!(vdp.h_interrupt_pending());
        vdp.clear_h_interrupt();

        vdp.begin_scanline(5); // counter reloaded to 3, decremented to 2
        assert!(!vdp.h_interrupt_pending());
    }

    #[test]
    fn h_interrupt_disabled_does_not_fire() {
        let mut vdp = Vdp::new();
        vdp.registers[0x0A] = 0x00; // fire every scanline
        vdp.registers[0] = 0x00; // H-interrupt DISABLED

        vdp.begin_scanline(0);
        vdp.begin_scanline(1); // would fire if enabled
        assert!(!vdp.h_interrupt_pending());
    }

    // ---- HV counter tests ----

    #[test]
    fn hv_counter_reflects_scanline() {
        let mut vdp = Vdp::new();
        vdp.begin_scanline(42);
        let hv = vdp.read_hv_counter(0);
        assert_eq!((hv >> 8) as u8, 42, "V counter should be scanline number");
    }

    #[test]
    fn hv_counter_v_wrap_ntsc() {
        let mut vdp = Vdp::new();
        // Scanline 0xEB (235) should wrap: 235 - 6 = 229 = 0xE5
        vdp.scanline = 0xEB;
        let hv = vdp.read_hv_counter(0);
        assert_eq!((hv >> 8) as u8, 0xE5);
    }

    #[test]
    fn hv_counter_h_increases_across_line_h40() {
        let mut vdp = Vdp::new();
        // H40 mode (reg 0x0C bit 0/7 set) — 320px.
        vdp.registers[0x0C] = 0x81;
        vdp.begin_scanline(10);

        let line = MASTER_TICKS_PER_LINE_H40;
        let h_start = (vdp.read_hv_counter(0) & 0xFF) as u8;
        let h_quarter = (vdp.read_hv_counter(line / 4) & 0xFF) as u8;
        let h_mid = (vdp.read_hv_counter(line / 2) & 0xFF) as u8;
        let h_end = (vdp.read_hv_counter(line - 1) & 0xFF) as u8;

        // Start of line is the low end of the counter.
        assert_eq!(h_start, 0x00, "H counter starts at 0x00");
        // H rises monotonically through the visible portion.
        assert!(
            h_start < h_quarter && h_quarter < h_mid,
            "H counter should increase across the line: {h_start:#x} < {h_quarter:#x} < {h_mid:#x}"
        );
        // By end of line the beam is past the mid-line jump, in the 0xE4..=0xFF
        // range (H40), and strictly higher than the pre-jump visible maximum.
        assert!(
            h_end >= 0xE4,
            "H counter at end of H40 line should be in the post-jump 0xE4..=0xFF range, got {h_end:#x}"
        );
        // The documented visible maximum for H40 is 0xB6; the post-jump value
        // exceeds it, and the just-before-jump region should reach up near 0xB6.
        assert!(h_end > 0xB6, "post-jump H exceeds visible max 0xB6");
    }

    #[test]
    fn hv_counter_h_jump_h32() {
        let mut vdp = Vdp::new();
        // H32 mode (reg 0x0C bits clear) — 256px.
        vdp.registers[0x0C] = 0x00;
        vdp.begin_scanline(10);
        let h_end = (vdp.read_hv_counter(MASTER_TICKS_PER_LINE_H40 - 1) & 0xFF) as u8;
        // H32 post-jump range is 0xE9..=0xFF.
        assert!(
            h_end >= 0xE9,
            "H counter at end of H32 line should be in 0xE9..=0xFF, got {h_end:#x}"
        );
    }

    #[test]
    fn h_interrupt_counter_reloads_during_vblank() {
        let mut vdp = Vdp::new();
        vdp.registers[0x0A] = 0x05; // HINT period
        vdp.registers[0] = 0x10; // enable H-interrupt

        // Run through several active lines so the counter is mid-count (not at
        // its reload value).
        vdp.begin_scanline(0); // reload -> 5
        vdp.begin_scanline(1); // -> 4
        vdp.begin_scanline(2); // -> 3
        assert_eq!(
            vdp.h_interrupt_counter, 3,
            "counter should be decremented mid-frame"
        );

        // Enter VBlank (line >= ACTIVE_SCANLINES): the counter must reload from
        // reg 0x0A even though we never hit line 0.
        vdp.begin_scanline(ACTIVE_SCANLINES);
        assert_eq!(
            vdp.h_interrupt_counter,
            i16::from(vdp.registers[0x0A]),
            "H-interrupt counter should reload from reg 0x0A during VBlank"
        );

        // A change to reg 0x0A during VBlank takes effect on the next VBlank line.
        vdp.registers[0x0A] = 0x07;
        vdp.begin_scanline(ACTIVE_SCANLINES + 10);
        assert_eq!(
            vdp.h_interrupt_counter, 0x07,
            "reload during VBlank tracks the current reg 0x0A value"
        );
    }

    // ---- Status register completeness tests ----

    #[test]
    fn status_register_fifo_empty_set() {
        let mut vdp = Vdp::new();
        assert_ne!(
            vdp.read_status() & 0x0200,
            0,
            "FIFO empty bit should be set"
        );
    }

    #[test]
    fn status_register_odd_frame_toggles() {
        let mut vdp = Vdp::new();
        // The field flag (status bit 4) is only reported while interlace is
        // enabled, and the mode is taken at the frame boundary: select
        // interlace mode 1 (reg 0x0C LSM0 = bit 1) and start a frame.
        vdp.registers[0x0C] |= 0x02;
        assert_eq!(
            vdp.read_status() & 0x0010,
            0,
            "mode not taken until the frame boundary"
        );
        vdp.end_frame();
        let status1 = vdp.read_status();
        assert_eq!(status1 & 0x0010, 0, "first interlaced field is even");
        vdp.end_frame();
        let status2 = vdp.read_status();
        assert_ne!(
            status1 & 0x0010,
            status2 & 0x0010,
            "odd frame bit should toggle"
        );
        assert!(vdp.odd_field());
    }

    #[test]
    fn interlace_mode_latched_at_frame_boundary() {
        let mut vdp = Vdp::new();
        vdp.registers[0x0C] = 0x81 | 0x06;
        vdp.end_frame();
        vdp.end_frame();
        assert_eq!(vdp.interlace_mode(), InterlaceMode::Double);
        assert_ne!(vdp.read_status() & 0x0010, 0);
        // A mid-frame switch to progressive scan does not change the field flag
        // or the V counter shape until the next frame.
        vdp.registers[0x0C] = 0x81;
        vdp.scanline = 1;
        assert_ne!(vdp.read_status() & 0x0010, 0);
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0x02);
        vdp.end_frame();
        assert_eq!(vdp.interlace_mode(), InterlaceMode::Off);
        assert_eq!(vdp.read_status() & 0x0010, 0);
        vdp.scanline = 1;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0x01);
    }

    #[test]
    fn progressive_scan_never_reports_odd_field() {
        let mut vdp = Vdp::new();
        for _ in 0..4 {
            vdp.end_frame();
            assert_eq!(vdp.read_status() & 0x0010, 0);
            assert!(!vdp.odd_field());
        }
    }

    #[test]
    fn hv_counter_interlace_mode1_shows_bit8_in_bit0() {
        let mut vdp = Vdp::new();
        vdp.registers[0x0C] = 0x02;
        vdp.end_frame();
        // NTSC line 0x0EB is counter 0x1E5 (bit 8 set): bit 0 reads 1.
        vdp.scanline = 0xEB;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0xE5);
        vdp.scanline = 0xEC;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0xE7);
        // Active display (bit 8 clear): bit 0 reads 0.
        vdp.scanline = 0x21;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0x20);
    }

    #[test]
    fn hv_counter_interlace_mode2_rotates_v() {
        let mut vdp = Vdp::new();
        vdp.registers[0x0C] = 0x06;
        vdp.end_frame();
        vdp.end_frame();
        assert!(vdp.odd_field(), "field parity must not reach the counter");
        vdp.scanline = 0x10;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0x20);
        vdp.scanline = 0x80;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0x01);
        vdp.scanline = 0xEB;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0xCB);
    }

    #[test]
    fn hv_counter_pal_interlace_mode1() {
        let mut vdp = Vdp::new();
        vdp.set_region(Region::Pal);
        vdp.registers[0x0C] = 0x02;
        vdp.end_frame();
        // PAL lines 0x100-0x102 are counter 0x100-0x102 (bit 8 set).
        vdp.scanline = 0x102;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0x03);
        // Line 0x103 jumps to 0x1CA.
        vdp.scanline = 0x103;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0xCB);
        vdp.scanline = 0x138;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0xFF);
    }

    #[test]
    fn snapshot_round_trips_field_state() {
        let mut vdp = Vdp::new();
        vdp.registers[0x0C] = 0x06;
        vdp.end_frame();
        vdp.end_frame();
        // Change the register mid-frame: the latched mode must survive restore.
        vdp.registers[0x0C] = 0x00;
        let snap = vdp.snapshot();
        let mut other = Vdp::new();
        other.restore(&snap);
        assert_eq!(other.interlace_mode(), InterlaceMode::Double);
        assert!(other.odd_field());
        assert_eq!(other.framebuffer_height(), other.active_height() * 2);

        // A save state from before the mode was latched decodes register 0x0C.
        let mut old = snap;
        old.interlace = None;
        old.registers[0x0C] = 0x02;
        other.restore(&old);
        assert_eq!(other.interlace_mode(), InterlaceMode::Normal);
        old.registers[0x0C] = 0x00;
        other.restore(&old);
        assert!(!other.odd_field(), "odd field dropped outside interlace");
    }

    #[test]
    fn sprite_straddling_top_edge_draws_lower_rows() {
        let mut vdp = Vdp::new();
        vdp.registers[1] = 0x44; // display on, Mode 5
        vdp.registers[0x0C] = 0x81; // H40
        vdp.registers[5] = 0x70; // SAT at 0xE000
        vdp.cram[1] = 0x000E; // red
        // Pattern 1: row r filled with colour 1 only on rows >= 4.
        for row in 4..8 {
            for b in 0..4 {
                vdp.vram[32 + row * 4 + b] = 0x11;
            }
        }
        // Sprite 0: Y = 0x80 - 4 (rows 4-7 on lines 0-3), 1x1, pattern 1, X = 0x80.
        let sat = 0xE000;
        let words = [0x007C_u16, 0x0000, 0x0001, 0x0080];
        for (i, w) in words.iter().enumerate() {
            vdp.vram[sat + i * 2] = (w >> 8) as u8;
            vdp.vram[sat + i * 2 + 1] = *w as u8;
        }
        vdp.render_scanline(0);
        let fb = vdp.framebuffer();
        assert_eq!(
            &fb[0..4],
            &Vdp::color_to_rgba(0x000E),
            "row 4 of the sprite is on line 0"
        );
    }

    // ---- Shadow / highlight tests ----

    /// A distinctive mid-gray (all three 3-bit components = 4).
    /// Normal = [146,146,146,255], Shadow = [73,73,73,255], Highlight = [201,201,201,255].
    const SH_GRAY: u16 = 0x0888;

    /// Enable shadow/highlight mode (reg 0x0C bit 3) while keeping H40.
    fn enable_shadow_highlight(vdp: &mut Vdp) {
        vdp.registers[0x0C] |= 0x08;
    }

    /// Write a 1x1 sprite as the sole entry of the sprite attribute table,
    /// positioned at screen (0,0). The sprite tile is filled with `color_index`.
    fn write_single_sprite(vdp: &mut Vdp, tile: u16, palette: u8, priority: bool, color_index: u8) {
        write_tile_pattern(vdp, tile, &[[color_index; 8]; 8]);
        let sat = vdp.sprite_table_addr();
        // word0: Y raw 128 -> screen Y 0
        vram_write_word(vdp, sat, 0x0080);
        // word1: v_size=1, h_size=1, link=0 (end of list)
        vram_write_word(vdp, sat + 2, 0x0000);
        // word2: priority | palette | tile
        let pri_bit = if priority { 0x8000 } else { 0x0000 };
        let pal_bits = (u16::from(palette) & 0x03) << 13;
        vram_write_word(vdp, sat + 4, pri_bit | pal_bits | (tile & 0x07FF));
        // word3: X raw 128 -> screen X 0
        vram_write_word(vdp, sat + 6, 0x0080);
    }

    #[test]
    fn shadow_highlight_disabled_is_unchanged() {
        let mut vdp = setup_vdp_for_rendering();
        // reg 0x0C bit 3 stays 0 (S/H disabled).
        vdp.cram[1] = SH_GRAY;
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
        // Scroll A: low-priority tile 1.
        let nt_a = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a, 0x0001);

        vdp.render_scanline(0);

        let normal = Vdp::color_to_rgba(SH_GRAY);
        assert_eq!(
            &vdp.framebuffer[0..4],
            &normal,
            "S/H disabled: low-priority plane must render at full normal color"
        );
    }

    /// Rows `render_scanline_to` hands out: `(y, pixel words)`.
    fn collect_rows(vdp: &mut Vdp, line: u16) -> Vec<(u16, Vec<Pixel>)> {
        let mut rows = Vec::new();
        vdp.render_scanline_to(line, &mut |row: &Scanline<'_>| {
            rows.push((row.y(), row.pixels().to_vec()));
        });
        rows
    }

    #[test]
    fn scanline_pixel_words_carry_shadow_highlight_intensity() {
        let mut vdp = setup_vdp_for_rendering();
        enable_shadow_highlight(&mut vdp);
        vdp.cram[1] = SH_GRAY;
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
        let nt_a = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a, 0x0001); // low priority: shadowed
        vram_write_word(&mut vdp, nt_a + 2, 0x8001); // high priority: normal
        let rows = collect_rows(&mut vdp, 0);
        assert_eq!(rows.len(), 1);
        let (y, px) = &rows[0];
        assert_eq!((*y, px.len()), (0, 320));
        assert_eq!(px[0], vdp_color::pixel(SH_GRAY, vdp_color::SHADOW));
        assert_eq!(px[8], vdp_color::pixel(SH_GRAY, vdp_color::NORMAL));
        // The framebuffer row is the same pixels converted.
        let shadow = Vdp::apply_intensity(Vdp::color_to_rgba(SH_GRAY), 0);
        assert_eq!(&vdp.framebuffer[0..4], &shadow);
        assert_eq!(vdp_color::rgba(px[0]), shadow);
    }

    #[test]
    fn interlace_mode_2_hands_out_both_woven_rows() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.registers[0x0C] = 0x87; // H40, LSM = 0b11 (interlace mode 2)
        vdp.end_frame(); // latch the interlace mode
        vdp.render_scanline(0);
        let rows = collect_rows(&mut vdp, 5);
        let ys: Vec<u16> = rows.iter().map(|r| r.0).collect();
        assert_eq!(ys, [10, 11]);
    }

    #[test]
    fn rgba_output_off_frees_the_framebuffer_but_still_renders_rows() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.cram[0] = 0x000E;
        vdp.set_rgba_output(false);
        assert!(!vdp.rgba_output());
        assert_eq!(vdp.framebuffer(), [0u8; 0]);
        let rows = collect_rows(&mut vdp, 0);
        assert_eq!(
            rows[0].1,
            vec![vdp_color::pixel(0x000E, vdp_color::NORMAL); 320]
        );
        vdp.set_rgba_output(true);
        assert_eq!(vdp.framebuffer().len(), 320 * 224 * 4);
        vdp.render_scanline(0);
        assert_eq!(&vdp.framebuffer()[..4], &Vdp::color_to_rgba(0x000E));
    }

    #[test]
    fn restore_masks_cram_to_its_stored_bits() {
        let mut vdp = Vdp::new();
        let mut snap = vdp.snapshot();
        snap.cram[3] = 0xFFFF;
        vdp.restore(&snap);
        assert_eq!(vdp.cram[3], 0x0EEE);
    }

    #[test]
    fn shadow_highlight_low_priority_plane_is_shadowed() {
        let mut vdp = setup_vdp_for_rendering();
        enable_shadow_highlight(&mut vdp);
        vdp.cram[1] = SH_GRAY;
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
        let nt_a = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a, 0x0001); // low priority

        vdp.render_scanline(0);

        let normal = Vdp::color_to_rgba(SH_GRAY);
        let shadow = Vdp::apply_intensity(normal, 0);
        assert_eq!(shadow[0], normal[0] >> 1, "shadow halves the component");
        assert_eq!(
            &vdp.framebuffer[0..4],
            &shadow,
            "S/H on: low-priority plane pixel must be shadowed (halved)"
        );
    }

    #[test]
    fn shadow_highlight_high_priority_plane_is_normal() {
        let mut vdp = setup_vdp_for_rendering();
        enable_shadow_highlight(&mut vdp);
        vdp.cram[1] = SH_GRAY;
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
        let nt_a = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a, 0x8001); // HIGH priority

        vdp.render_scanline(0);

        let normal = Vdp::color_to_rgba(SH_GRAY);
        assert_eq!(
            &vdp.framebuffer[0..4],
            &normal,
            "S/H on: high-priority plane pixel stays at full normal color"
        );
    }

    #[test]
    fn shadow_highlight_backdrop_is_shadowed() {
        let mut vdp = setup_vdp_for_rendering();
        enable_shadow_highlight(&mut vdp);
        // Backdrop = palette 0 color 0; give it a visible value.
        vdp.cram[0] = SH_GRAY;
        vdp.registers[0x07] = 0x00; // background = CRAM index 0

        // No tiles anywhere -> whole scanline is backdrop (priority 0).
        vdp.render_scanline(0);

        let normal = Vdp::color_to_rgba(SH_GRAY);
        let shadow = Vdp::apply_intensity(normal, 0);
        assert_eq!(
            &vdp.framebuffer[0..4],
            &shadow,
            "S/H on: backdrop (priority 0) must be shadowed"
        );
    }

    #[test]
    fn shadow_operator_sprite_darkens() {
        let mut vdp = setup_vdp_for_rendering();
        enable_shadow_highlight(&mut vdp);
        // High-priority (Normal) plane pixel behind the operator.
        vdp.cram[1] = SH_GRAY;
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
        let nt_a = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a, 0x8001); // high priority -> Normal base

        // Sentinel: if the operator wrongly drew its own color it would show red.
        vdp.cram[63] = 0x000E; // palette 3 color 15 -> red
        // Operator sprite: palette 3, color index 15 (shadow operator).
        write_single_sprite(&mut vdp, 3, 3, false, 15);

        vdp.render_scanline(0);

        let normal = Vdp::color_to_rgba(SH_GRAY);
        let shadow = Vdp::apply_intensity(normal, 0);
        assert_eq!(
            &vdp.framebuffer[0..4],
            &shadow,
            "shadow operator over a Normal pixel yields Shadow"
        );
        // Prove the operator did NOT draw its own (red) color.
        let sentinel = Vdp::color_to_rgba(0x000E);
        assert_ne!(
            &vdp.framebuffer[0..4],
            &sentinel,
            "operator sprite must not draw its own color"
        );
    }

    #[test]
    fn highlight_operator_sprite_brightens() {
        let normal = Vdp::color_to_rgba(SH_GRAY);

        // Case (a): highlight operator over a SHADOWED (low-priority) pixel -> Normal.
        {
            let mut vdp = setup_vdp_for_rendering();
            enable_shadow_highlight(&mut vdp);
            vdp.cram[1] = SH_GRAY;
            write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
            let nt_a = vdp.scroll_a_nametable_addr();
            vram_write_word(&mut vdp, nt_a, 0x0001); // low priority -> Shadow base
            // Operator sprite: palette 3, color index 14 (highlight operator).
            write_single_sprite(&mut vdp, 3, 3, false, 14);

            vdp.render_scanline(0);
            assert_eq!(
                &vdp.framebuffer[0..4],
                &normal,
                "highlight operator over a Shadow pixel yields Normal"
            );
        }

        // Case (b): highlight operator over a NORMAL (high-priority) pixel -> Highlight.
        {
            let mut vdp = setup_vdp_for_rendering();
            enable_shadow_highlight(&mut vdp);
            vdp.cram[1] = SH_GRAY;
            write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
            let nt_a = vdp.scroll_a_nametable_addr();
            vram_write_word(&mut vdp, nt_a, 0x8001); // high priority -> Normal base
            write_single_sprite(&mut vdp, 3, 3, false, 14);

            vdp.render_scanline(0);
            let highlight = Vdp::apply_intensity(normal, 2);
            assert_eq!(
                &vdp.framebuffer[0..4],
                &highlight,
                "highlight operator over a Normal pixel yields Highlight"
            );
            assert!(
                vdp.framebuffer[0] > normal[0],
                "highlight must increase brightness"
            );
        }
    }

    #[test]
    fn operator_sprite_draws_as_color_when_sh_disabled() {
        let mut vdp = setup_vdp_for_rendering();
        // S/H DISABLED (bit 3 left at 0).
        // palette 3 color 15 = a distinct color.
        vdp.cram[63] = 0x000E; // red
        write_single_sprite(&mut vdp, 3, 3, false, 15);

        vdp.render_scanline(0);

        let red = Vdp::color_to_rgba(0x000E);
        assert_eq!(
            &vdp.framebuffer[0..4],
            &red,
            "with S/H disabled, a palette-3 index-15 sprite draws its actual color"
        );
    }

    #[test]
    fn normal_low_priority_sprite_over_low_bg_is_shadowed() {
        let mut vdp = setup_vdp_for_rendering();
        enable_shadow_highlight(&mut vdp);
        // Low-priority plane behind (red), distinct from sprite color.
        vdp.cram[1] = 0x000E; // red
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);
        let nt_a = vdp.scroll_a_nametable_addr();
        vram_write_word(&mut vdp, nt_a, 0x0001); // low priority

        // Normal (non-operator) low-priority sprite, palette 0 color 2 = gray.
        vdp.cram[2] = SH_GRAY;
        write_single_sprite(&mut vdp, 3, 0, false, 2);

        vdp.render_scanline(0);

        let normal = Vdp::color_to_rgba(SH_GRAY);
        let shadow = Vdp::apply_intensity(normal, 0);
        assert_eq!(
            &vdp.framebuffer[0..4],
            &shadow,
            "low-priority sprite over low-priority bg: winning pixel is shadowed"
        );
    }

    #[test]
    fn high_priority_sprite_is_normal() {
        let mut vdp = setup_vdp_for_rendering();
        enable_shadow_highlight(&mut vdp);
        vdp.cram[2] = SH_GRAY;
        // High-priority, non-operator sprite (palette 0 color 2).
        write_single_sprite(&mut vdp, 3, 0, true, 2);

        vdp.render_scanline(0);

        let normal = Vdp::color_to_rgba(SH_GRAY);
        assert_eq!(
            &vdp.framebuffer[0..4],
            &normal,
            "high-priority sprite renders at full normal color"
        );
    }

    // ---- DMA-busy / VInt-latch / status bits (regression tests for the fix) ----

    /// The DMA-busy status bit (bit 1) is not set at reset and does not appear
    /// in `read_status` until a transfer charges its cycle countdown.
    #[test]
    fn dma_busy_defaults_clear() {
        let mut vdp = Vdp::new();
        assert_eq!(vdp.dma_busy_cpu_cycles(), 0);
        assert!(!vdp.dma_busy());
        assert_eq!(vdp.read_status() & 0x0002, 0);
    }

    /// `dma_cost_cycles` charges more cycles in H40 than in H32, and more
    /// during active display than during blanking (rates from the Sega
    /// Software Manual DMA timing table).
    #[test]
    fn dma_cost_reflects_mode_and_blanking() {
        let mut vdp = Vdp::new();
        // H40 mode, display enabled → active-display rates.
        vdp.registers[0x0C] = 0x81;
        vdp.registers[1] = 0x40;
        vdp.in_vblank = false;
        let h40_active = vdp.dma_cost_cycles(1000, false);
        // H40, blanking (display off).
        vdp.registers[1] = 0x00;
        let h40_blank = vdp.dma_cost_cycles(1000, false);
        // H32 blanking runs slower per line than H40 blanking.
        vdp.registers[0x0C] = 0x00;
        let h32_blank = vdp.dma_cost_cycles(1000, false);

        assert!(
            h40_active > h40_blank,
            "active-display DMA stalls the CPU for more cycles than blanking (h40_active={h40_active}, h40_blank={h40_blank})"
        );
        assert!(
            h32_blank > h40_blank,
            "H32 blanking DMA is slower per line than H40 blanking (h32_blank={h32_blank}, h40_blank={h40_blank})"
        );

        // Zero-length transfers cost nothing.
        assert_eq!(vdp.dma_cost_cycles(0, false), 0);
        // Copy DMA runs at half the rate → costs more than a normal move of
        // the same length.
        let move_cost = vdp.dma_cost_cycles(1000, false);
        let copy_cost = vdp.dma_cost_cycles(1000, true);
        assert!(copy_cost >= move_cost);
    }

    /// A pending 68K→VRAM DMA charges DMA-busy for the transfer's cycle cost;
    /// the status register reflects it; `advance_dma_busy` drains the countdown
    /// and clears the bit.
    #[test]
    fn dma_busy_asserted_by_run_dma_and_drains_to_zero() {
        let mut vdp = setup_vdp_for_rendering();
        // 8-word transfer from address 0 into VRAM at 0xE000.
        vdp.registers[0x13] = 0x08;
        vdp.registers[0x14] = 0x00;
        vdp.registers[0x15] = 0x00;
        vdp.registers[0x16] = 0x00;
        vdp.registers[0x17] = 0x00;
        vdp.command = CommandLatch::from_parts(0x01, 0xE000, 0xE000 & 0xC000);
        vdp.dma_pending = true;

        vdp.run_dma(&mut |_addr| 0xBEEF);

        let cost = vdp.dma_busy_cpu_cycles();
        assert!(cost > 0, "run_dma must charge DMA-busy cycles");
        assert!(vdp.dma_busy());
        assert_ne!(
            vdp.read_status() & 0x0002,
            0,
            "status register bit 1 (DMA busy) is set while the transfer holds the bus"
        );

        // Drain part-way: still busy.
        vdp.advance_dma_busy(cost / 2);
        assert!(vdp.dma_busy());

        // Drain the rest: DMA-busy clears.
        vdp.advance_dma_busy(cost);
        assert!(!vdp.dma_busy());
        assert_eq!(vdp.read_status() & 0x0002, 0);
    }

    /// A VRAM fill also charges DMA-busy and stalls the bus.
    #[test]
    fn dma_fill_asserts_dma_busy() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.registers[0x13] = 0x40;
        vdp.registers[0x14] = 0x00;
        vdp.registers[0x17] = 0x80; // fill
        vdp.command = CommandLatch::from_parts(0x01, 0x0000, 0);

        vdp.execute_dma_fill();

        assert!(vdp.dma_busy_cpu_cycles() > 0);
        assert_ne!(vdp.read_status() & 0x0002, 0);
    }

    // ---- VRAM→VRAM copy DMA (reg 0x17 mode 0b11) ----

    /// Programs a VRAM copy through the control port exactly as a game would:
    /// length (0x13/0x14), source byte address (0x15/0x16), mode bits (0x17 =
    /// 0xC0), auto-increment (0x0F), then the two-word command with CD = 0x30.
    fn start_vram_copy(vdp: &mut Vdp, src: u16, dst: u16, length: u16, inc: u8) {
        vdp.write_control(0x8F00 | u16::from(inc), None);
        vdp.write_control(0x9300 | (length & 0xFF), None);
        vdp.write_control(0x9400 | (length >> 8), None);
        vdp.write_control(0x9500 | (src & 0xFF), None);
        vdp.write_control(0x9600 | (src >> 8), None);
        vdp.write_control(0x97C0, None);
        // CD1:0 = 00 in the first word, CD5:2 = 0b1100 in the second.
        vdp.write_control(dst & 0x3FFF, None);
        vdp.write_control(0x00C0 | (dst >> 14), None);
    }

    #[test]
    fn dma_vram_copy_copies_bytes_and_updates_registers() {
        let mut vdp = setup_vdp_for_rendering();
        for i in 0..16u8 {
            vdp.vram[0x1000 + usize::from(i)] = 0xA0 | i;
        }

        start_vram_copy(&mut vdp, 0x1000, 0x2000, 16, 1);

        for i in 0..16 {
            assert_eq!(vdp.vram[0x2000 + i], vdp.vram[0x1000 + i], "byte {i}");
        }
        assert_eq!(vdp.vram[0x2010], 0, "copy must stop after `length` bytes");
        // Source registers advance by one per byte; length counts down to 0.
        assert_eq!(vdp.registers[0x15], 0x10);
        assert_eq!(vdp.registers[0x16], 0x10);
        assert_eq!(vdp.registers[0x17], 0xC0, "mode bits are preserved");
        assert_eq!(vdp.registers[0x13], 0);
        assert_eq!(vdp.registers[0x14], 0);
        // Destination advanced by auto-increment per byte.
        assert_eq!(vdp.command.address(), 0x2010);
        // The copy is not a 68K DMA and does not wait for a data-port write.
        assert!(!vdp.dma_pending);
        assert!(!vdp.dma_fill_pending);
    }

    #[test]
    fn dma_vram_copy_honours_auto_increment() {
        let mut vdp = setup_vdp_for_rendering();
        for i in 0..4u8 {
            vdp.vram[0x0100 + usize::from(i)] = 0x11 * (i + 1);
        }

        start_vram_copy(&mut vdp, 0x0100, 0x0400, 4, 2);

        // Source is read byte-consecutively; destination steps by reg 0x0F.
        // Both sides address the other byte of each word (`^ 1`, as in GPGX):
        // step k copies byte (0x100 + k) ^ 1 to byte (0x400 + 2k) ^ 1.
        assert_eq!(
            &vdp.vram[0x0400..0x0408],
            &[0, 0x22, 0, 0x11, 0, 0x44, 0, 0x33]
        );
        assert_eq!(vdp.command.address(), 0x0408);
        assert_eq!(vdp.registers[0x15], 0x04);
        assert_eq!(vdp.registers[0x16], 0x01);
    }

    /// The copy is byte-serial, so an overlapping forward copy replicates one
    /// byte — the classic hardware "VRAM copy fill" trick. With both sides at
    /// `^ 1`, step k reads (0x3000 + k) ^ 1 and writes (0x3001 + k) ^ 1, so the
    /// chain starts from byte 0x3001 and visits 0x3000, 0x3003, 0x3002, ...
    #[test]
    fn dma_vram_copy_overlapping_is_byte_serial() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.vram[0x3001] = 0x5A;

        start_vram_copy(&mut vdp, 0x3000, 0x3001, 8, 1);

        assert!(vdp.vram[0x3000..=0x3007].iter().all(|&b| b == 0x5A));
        assert_eq!(vdp.vram[0x3008], 0, "step 7 writes 0x3009, not 0x3008");
        assert_eq!(vdp.vram[0x3009], 0x5A);
        assert_eq!(vdp.vram[0x300A], 0);
    }

    #[test]
    fn dma_vram_copy_source_and_destination_wrap_at_64k() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.vram[0xFFFF] = 0x12;
        vdp.vram[0x0000] = 0x34;

        start_vram_copy(&mut vdp, 0xFFFF, 0xFFFF, 2, 1);

        // Byte 0: 0xFFFF -> 0xFFFF; byte 1: 0x0000 -> 0x0000 (both wrapped).
        assert_eq!(vdp.vram[0xFFFF], 0x12);
        assert_eq!(vdp.vram[0x0000], 0x34);
        assert_eq!(vdp.registers[0x15], 0x01);
        assert_eq!(vdp.registers[0x16], 0x00);
        assert_eq!(vdp.command.address(), 0x0001);
    }

    /// A length of zero means 0x10000 bytes, as for the other DMA modes on
    /// hardware.
    #[test]
    fn dma_vram_copy_zero_length_means_64k() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.vram[0xFFFE] = 0x77;

        // Increment 0 keeps writing the same destination byte (0x8000 ^ 1), so
        // it ends holding the last source byte read — 0xFFFF ^ 1 only if all
        // 0x10000 were copied.
        start_vram_copy(&mut vdp, 0x0000, 0x8000, 0, 0);

        assert_eq!(vdp.vram[0x8001], 0x77);
        assert_eq!(vdp.registers[0x15], 0x00);
        assert_eq!(vdp.registers[0x16], 0x00);
    }

    #[test]
    fn dma_vram_copy_requires_dma_enable() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.registers[1] &= !0x10; // DMA disabled
        vdp.vram[0x1000] = 0xEE;

        start_vram_copy(&mut vdp, 0x1000, 0x2000, 1, 1);

        assert_eq!(vdp.vram[0x2000], 0);
        assert_eq!(vdp.registers[0x13], 1, "length untouched when DMA is off");
        assert!(!vdp.dma_busy());
    }

    /// Copy only targets VRAM; with a CRAM/VSRAM code nothing is written but
    /// the destination address still advances.
    #[test]
    fn dma_vram_copy_with_non_vram_code_writes_nothing() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.vram[0x1000] = 0xEE;
        vdp.write_control(0x8F02, None);
        vdp.write_control(0x9304, None);
        vdp.write_control(0x9400, None);
        vdp.write_control(0x9500, None);
        vdp.write_control(0x9610, None);
        vdp.write_control(0x97C0, None);
        // CD = 0x23 (CRAM write | DMA): first word CD1:0 = 11, second CD5:2 = 1000.
        vdp.write_control(0xC000, None);
        vdp.write_control(0x0080, None);

        assert!(vdp.cram.iter().all(|&c| c == 0));
        assert_eq!(vdp.vram[0x0000], 0);
        assert_eq!(vdp.command.address(), 8);
    }

    /// A copy holds DMA-busy for longer than a fill of the same length, since
    /// each unit costs a read and a write.
    #[test]
    fn dma_vram_copy_asserts_dma_busy_at_half_fill_rate() {
        let mut fill = setup_vdp_for_rendering();
        fill.registers[0x13] = 0x00;
        fill.registers[0x14] = 0x04; // 1024
        fill.execute_dma_fill();
        let fill_cost = fill.dma_busy_cpu_cycles();

        let mut vdp = setup_vdp_for_rendering();
        start_vram_copy(&mut vdp, 0x0000, 0x8000, 0x0400, 1);

        assert!(vdp.dma_busy());
        assert_ne!(vdp.read_status() & 0x0002, 0);
        assert!(
            vdp.dma_busy_cpu_cycles() > fill_cost,
            "copy ({}) must take longer than fill ({fill_cost})",
            vdp.dma_busy_cpu_cycles()
        );
    }

    /// The V-interrupt-pending (VIP) latch: setting it exposes status bit 7;
    /// clearing it hides it again.
    #[test]
    fn vint_pending_latch_shows_in_status_bit_7() {
        let mut vdp = Vdp::new();
        assert!(!vdp.vint_pending());
        assert_eq!(vdp.read_status() & 0x0080, 0);

        vdp.set_vint_pending();
        assert!(vdp.vint_pending());
        assert_ne!(
            vdp.read_status() & 0x0080,
            0,
            "status bit 7 (V-interrupt pending) tracks the latched flag"
        );

        vdp.clear_vint_pending();
        assert!(!vdp.vint_pending());
        assert_eq!(vdp.read_status() & 0x0080, 0);
    }

    /// Snapshot round-trip preserves the new fields — mirrors the coverage the
    /// rewind determinism test in `genesoxide-test-harness` relies on.
    #[test]
    fn snapshot_roundtrip_covers_vint_and_dma_busy() {
        let mut vdp = Vdp::new();
        vdp.set_vint_pending();
        vdp.dma_busy_cpu_cycles = 1234;

        let snap = vdp.snapshot();
        assert!(snap.vint_pending);
        assert_eq!(snap.dma_busy_cpu_cycles, 1234);

        let mut restored = Vdp::new();
        restored.restore(&snap);
        assert!(restored.vint_pending());
        assert_eq!(restored.dma_busy_cpu_cycles(), 1234);
    }

    // ---- Sprite overflow / collision / masking + FIFO status ----

    /// Writes one sprite entry (4 words) at `slot` in the active sprite table.
    /// `y_raw`/`x_raw` are the raw hardware fields (screen = raw - 128).
    #[allow(clippy::too_many_arguments)]
    /// `v_size`/`h_size` are the raw 2-bit size FIELDS (0-3 → 1-4 tiles).
    fn write_sprite_entry(
        vdp: &mut Vdp,
        slot: usize,
        y_raw: u16,
        v_size: u8,
        h_size: u8,
        link: u8,
        attr: u16,
        x_raw: u16,
    ) {
        let sat = vdp.sprite_table_addr();
        let base = sat + slot * 8;
        let word1 =
            (u16::from(h_size & 3) << 10) | (u16::from(v_size & 3) << 8) | u16::from(link & 0x7F);
        vram_write_word(vdp, base, y_raw);
        vram_write_word(vdp, base + 2, word1);
        vram_write_word(vdp, base + 4, attr);
        vram_write_word(vdp, base + 6, x_raw);
    }

    #[test]
    fn sprite_overflow_bit_sets_and_clears_on_read() {
        let mut vdp = Vdp::new();
        vdp.sprite_overflow = true;
        assert_ne!(vdp.read_status() & 0x0040, 0, "overflow bit 6 reported");
        assert_eq!(
            vdp.read_status() & 0x0040,
            0,
            "overflow bit is read-to-clear (cleared on the first read)"
        );
    }

    #[test]
    fn sprite_collision_bit_sets_and_clears_on_read() {
        let mut vdp = Vdp::new();
        vdp.sprite_collision = true;
        assert_ne!(vdp.read_status() & 0x0020, 0, "collision bit 5 reported");
        assert_eq!(
            vdp.read_status() & 0x0020,
            0,
            "collision bit is read-to-clear (cleared on the first read)"
        );
    }

    #[test]
    fn fifo_empty_and_full_bits() {
        let mut vdp = setup_vdp_for_rendering();
        // Fresh: FIFO empty (bit 9 set), not full (bit 8 clear).
        assert_ne!(vdp.status_bits() & 0x0200, 0, "empty bit set when drained");
        assert_eq!(vdp.status_bits() & 0x0100, 0, "full bit clear when drained");

        // Push four entries -> FIFO full.
        for _ in 0..4 {
            vdp.fifo_push(false);
        }
        assert_ne!(vdp.status_bits() & 0x0100, 0, "full bit set at 4 entries");
        assert_eq!(vdp.status_bits() & 0x0200, 0, "empty bit clear when full");

        // Drain enough cycles to empty the FIFO -> empty bit set again.
        vdp.advance_fifo(10_000, false);
        assert_eq!(vdp.fifo_len, 0, "FIFO fully drained");
        assert_ne!(
            vdp.status_bits() & 0x0200,
            0,
            "empty bit set after draining"
        );
        assert_eq!(
            vdp.status_bits() & 0x0100,
            0,
            "full bit clear after draining"
        );
    }

    #[test]
    fn fifo_push_stalls_only_when_full() {
        let mut vdp = setup_vdp_for_rendering();
        // Not full: the first four pushes never stall.
        for _ in 0..4 {
            assert_eq!(vdp.fifo_push(false), 0, "no stall while the FIFO has room");
        }
        // Now full: the fifth push must stall for the current drain period.
        let period = vdp.fifo_slot_period_cpu(false);
        let stall = vdp.fifo_push(false);
        assert_eq!(
            stall,
            u32::from(period),
            "a full-FIFO push stalls for one drain period"
        );
    }

    #[test]
    fn exceeding_per_line_sprite_count_sets_overflow() {
        let mut vdp = setup_vdp_for_rendering();
        // A solid opaque tile so the sprites actually draw.
        vdp.cram[1] = 0x000E;
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);

        // 25 one-cell sprites all on line 0 (y_raw 128 -> screen y 0), chained
        // in link order 0->1->...->24, the last terminating the list. H40 allows
        // only 20 sprites/line, so the 21st trips the overflow latch.
        let attr = 0x0001; // palette 0, tile 1, low priority
        for slot in 0..25usize {
            let link = if slot == 24 { 0 } else { (slot + 1) as u8 };
            let x_raw = 128 + (slot as u16 % 30) * 8;
            write_sprite_entry(&mut vdp, slot, 0x0080, 1, 1, link, attr, x_raw);
        }

        vdp.render_scanline(0);
        assert!(
            vdp.sprite_overflow,
            "more than 20 sprites on a line must latch the overflow flag"
        );
        assert_ne!(vdp.read_status() & 0x0040, 0, "overflow visible in status");
    }

    #[test]
    fn exceeding_dot_budget_sets_overflow() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.cram[1] = 0x000E;
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);

        // Eleven 4-cell-wide sprites (h_size field 3 -> 4 tiles = 32 px) on line
        // 0: 11 * 32 = 352 px > the 320-px H40 dot budget, while 11 sprites stays
        // under the 20/line COUNT limit, isolating the DOT-budget overflow path.
        let attr = 0x0001;
        for slot in 0..11usize {
            let link = if slot == 10 { 0 } else { (slot + 1) as u8 };
            write_sprite_entry(&mut vdp, slot, 0x0080, 0, 3, link, attr, 128);
        }

        vdp.render_scanline(0);
        assert!(
            vdp.sprite_overflow,
            "exceeding the per-line sprite dot budget must latch overflow"
        );
    }

    #[test]
    fn overlapping_sprites_set_collision() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.cram[1] = 0x000E;
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);

        // Two opaque sprites occupying the same screen cell (x_raw 160 -> screen
        // x 32) on line 0. The second sprite's pixels overlap the first's, so the
        // collision flag must latch.
        write_sprite_entry(&mut vdp, 0, 0x0080, 1, 1, 1, 0x0001, 160);
        write_sprite_entry(&mut vdp, 1, 0x0080, 1, 1, 0, 0x0001, 160);

        vdp.render_scanline(0);
        assert!(
            vdp.sprite_collision,
            "two overlapping opaque sprite pixels must latch collision"
        );
        assert_ne!(vdp.read_status() & 0x0020, 0, "collision visible in status");
    }

    #[test]
    fn x0_mask_after_first_sprite_hides_later_sprites() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.cram[1] = 0x000E; // red, for the visible sprites
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);

        // Sprite 0: a normal, visible sprite at screen x=32 (raw 160).
        write_sprite_entry(&mut vdp, 0, 0x0080, 1, 1, 1, 0x0001, 160);
        // Sprite 1: a mask sprite (raw X == 0). It is NOT the first sprite on the
        // line, so it masks — every later sprite on the line is hidden.
        write_sprite_entry(&mut vdp, 1, 0x0080, 1, 1, 2, 0x0001, 0);
        // Sprite 2: a normal sprite at screen x=64 (raw 192) that MUST be hidden.
        write_sprite_entry(&mut vdp, 2, 0x0080, 1, 1, 0, 0x0001, 192);

        vdp.render_scanline(0);

        let red = Vdp::color_to_rgba(0x000E);
        // Sprite 0 drew at x=32.
        let off0 = 32 * 4;
        assert_eq!(
            &vdp.framebuffer[off0..off0 + 4],
            &red,
            "the first (pre-mask) sprite is visible"
        );
        // Sprite 2 at x=64 was masked -> background (black backdrop).
        let bg = vdp.background_color();
        let off2 = 64 * 4;
        assert_eq!(
            &vdp.framebuffer[off2..off2 + 4],
            &bg,
            "the sprite behind the X=0 mask is hidden"
        );
    }

    // ---- Control-port command latch (GPGX parity) ----

    /// Writes a two-word command.
    fn command(vdp: &mut Vdp, first: u16, second: u16) {
        vdp.write_control(first, None);
        vdp.write_control(second, None);
    }

    #[test]
    fn status_read_clears_pending_first_word() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x4000, None); // first word only
        let _ = vdp.read_status();
        // Taken as a register write, not as the second word.
        vdp.write_control(0x8F02, None);
        assert_eq!(vdp.registers[0x0F], 0x02);
        assert_eq!(vdp.auto_increment, 2);
    }

    #[test]
    fn register_write_after_command_stops_data_writes() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8F02, None);
        command(&mut vdp, 0x4000, 0x0000); // VRAM write @ 0
        vdp.write_control(0x8F02, None); // CD1-CD0 become 10: no target
        let _ = vdp.write_data(0xABCD, None);
        assert_eq!(&vdp.vram[0..2], &[0, 0]);
    }

    #[test]
    fn cram_and_vsram_addresses_wrap() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8F02, None);
        command(&mut vdp, 0xC080, 0x0000); // CRAM write @ 0x80 -> entry 0
        let _ = vdp.write_data(0x0EEE, None);
        assert_eq!(vdp.cram[0], 0x0EEE);

        command(&mut vdp, 0x4002, 0x0010); // VSRAM write @ 2
        let _ = vdp.write_data(0x0123, None);
        command(&mut vdp, 0x4082, 0x0010); // VSRAM write @ 0x82 -> entry 1
        let _ = vdp.write_data(0x0456, None);
        assert_eq!(vdp.vsram[1], 0x0456);
        command(&mut vdp, 0x4000, 0x0010);
        let _ = vdp.write_data(0x0077, None);
        command(&mut vdp, 0x0050, 0x0010); // VSRAM read @ 0x50: past the end -> entry 0
        assert_eq!(vdp.read_data(), 0x0077);
        command(&mut vdp, 0x0080, 0x0020); // CRAM read @ 0x80 -> entry 0
        assert_eq!(vdp.read_data(), 0x0EEE);
    }

    #[test]
    fn odd_vram_address_swaps_bytes_into_aligned_word() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8F02, None);
        command(&mut vdp, 0x4001, 0x0000); // VRAM write @ 1
        let _ = vdp.write_data(0x1234, None);
        assert_eq!(&vdp.vram[0..3], &[0x34, 0x12, 0x00]);
        command(&mut vdp, 0x7FFF, 0x0003); // VRAM write @ 0xFFFF -> word 0xFFFE
        let _ = vdp.write_data(0xBEEF, None);
        assert_eq!(&vdp.vram[0xFFFE..], &[0xEF, 0xBE]);
        command(&mut vdp, 0x3FFF, 0x0003); // VRAM read @ 0xFFFF -> word 0xFFFE
        assert_eq!(vdp.read_data(), 0xEFBE);
        command(&mut vdp, 0x0000, 0x0030); // 8-bit VRAM read @ 0 -> byte 1
        assert_eq!(vdp.read_data(), 0x0012);
    }

    #[test]
    fn snapshot_mid_command_round_trips() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8F02, None);
        command(&mut vdp, 0x4000, 0x0002); // VRAM write @ 0x8000
        vdp.write_control(0x4010, None); // first word of the next command
        let snap = vdp.snapshot();
        assert!(matches!(snap.control_state, ControlState::PendingSecond(_)));
        let mut restored = Vdp::new();
        restored.restore(&snap);
        assert_eq!(restored.command, vdp.command);
        restored.write_control(0x0000, None); // second word: A15-A14 = 0
        let _ = restored.write_data(0x5566, None);
        assert_eq!(&restored.vram[0x10..0x12], &[0x55, 0x66]);
    }

    #[test]
    fn pre_latch_snapshot_mid_command_restores() {
        // Save states written before the latch stored the unapplied first
        // word and no A15-A14 latch.
        let vdp = Vdp::new();
        let mut snap = vdp.snapshot();
        snap.control_state = ControlState::PendingSecond(0x4020);
        snap.address = 0x8000;
        snap.control_code = 0;
        snap.addr_latch = None;
        snap.auto_increment = 2;
        let mut restored = Vdp::new();
        restored.restore(&snap);
        assert!(restored.command.pending());
        restored.write_control(0x0001, None); // VRAM write, A15-A14 = 01
        let _ = restored.write_data(0x7788, None);
        assert_eq!(&restored.vram[0x4020..0x4022], &[0x77, 0x88]);
    }

    // ---- REG-2: active height latched per frame ----

    /// A PAL VDP with display on, Mode 5, and H-interrupts every `period` lines.
    fn pal_vdp_with_hint(v30: bool, period: u8) -> Vdp {
        let mut vdp = Vdp::new();
        vdp.set_region(Region::Pal);
        vdp.registers[0x01] = if v30 { 0x4C } else { 0x44 };
        vdp.registers[0x0A] = period;
        vdp.registers[0x00] = 0x10;
        vdp
    }

    #[test]
    fn v30_enabled_during_vblank_waits_for_next_frame() {
        let mut vdp = pal_vdp_with_hint(false, 5);
        for line in 0..230 {
            vdp.begin_scanline(line);
        }
        assert_eq!(vdp.frame_height(), 224);
        vdp.write_control(0x8100 | 0x4C, None); // V30 on during VBlank
        assert_eq!(vdp.active_height(), 240);

        // Regression: line 230 stays a VBlank line of this V28 frame. The old
        // live height made it "active", so the H-int counter decremented and the
        // finished frame reported 240 rows, 16 of them never rendered.
        vdp.h_interrupt_counter = 2;
        vdp.begin_scanline(230);
        assert_eq!(
            vdp.h_interrupt_counter, 5,
            "VBlank line reloads the counter"
        );
        assert!(!vdp.recording_line);
        assert_eq!(vdp.framebuffer_height(), 224);
        assert_eq!(vdp.framebuffer().len(), 320 * 224 * 4);

        // The next frame takes the new height.
        vdp.end_frame();
        vdp.begin_scanline(0);
        assert_eq!(vdp.frame_height(), 240);
        assert_eq!(vdp.framebuffer_height(), 240);
    }

    #[test]
    fn v30_disabled_mid_frame_keeps_lines_active_until_frame_end() {
        let mut vdp = pal_vdp_with_hint(true, 0xFF);
        vdp.begin_scanline(0);
        assert_eq!(vdp.frame_height(), 240);
        vdp.write_control(0x8100 | 0x44, None); // back to V28 at line 0
        for line in 1..=230 {
            vdp.begin_scanline(line);
        }
        // Line 230 is still active display in this V30 frame.
        assert!(vdp.recording_line);
        assert_eq!(vdp.h_interrupt_counter, 0xFF - 230);
        let (_, bottom) = {
            vdp.registers[0x12] = 0x80; // window below line 0
            vdp.window_v_range()
        };
        assert_eq!(bottom, 240);
        vdp.render_scanline(230);
        assert_eq!(vdp.framebuffer_height(), 240);

        vdp.end_frame();
        vdp.begin_scanline(0);
        assert_eq!(vdp.frame_height(), 224);
    }

    #[test]
    fn ntsc_ignores_v30_at_frame_start() {
        let mut vdp = Vdp::new();
        vdp.registers[0x01] = 0x4C;
        vdp.begin_scanline(0);
        assert_eq!(vdp.frame_height(), 224);
    }

    #[test]
    fn restore_recomputes_frame_height() {
        let mut vdp = pal_vdp_with_hint(true, 0);
        vdp.begin_scanline(0);
        let snap = vdp.snapshot();
        let mut restored = Vdp::new();
        restored.restore(&snap);
        assert_eq!(restored.frame_height(), 240);
        assert_eq!(restored.framebuffer_height(), 240);
    }

    proptest::proptest! {
        /// Whatever reg 0x01 writes land mid-frame, the frame keeps the height
        /// latched at line 0, and the next frame takes the height selected then.
        #[test]
        fn frame_height_is_constant_within_a_frame(
            pal in proptest::bool::ANY,
            start_v30 in proptest::bool::ANY,
            writes in proptest::collection::vec((0u16..313, proptest::bool::ANY), 0..8),
        ) {
            let mut vdp = Vdp::new();
            vdp.set_region(if pal { Region::Pal } else { Region::Ntsc });
            vdp.registers[0x01] = if start_v30 { 0x4C } else { 0x44 };
            let total = if pal { 313 } else { 262 };
            vdp.begin_scanline(0);
            let latched = vdp.frame_height();
            proptest::prop_assert_eq!(latched as usize, vdp.active_height());
            proptest::prop_assert!(latched == 224 || (pal && latched == 240));
            for line in 1..total {
                for &(at, v30) in &writes {
                    if at == line {
                        vdp.write_control(0x8100 | if v30 { 0x4C } else { 0x44 }, None);
                    }
                }
                vdp.begin_scanline(line);
                proptest::prop_assert_eq!(vdp.frame_height(), latched);
                proptest::prop_assert_eq!(vdp.framebuffer_height(), latched as usize);
                let in_active = line < latched;
                proptest::prop_assert_eq!(vdp.recording_line, in_active);
            }
            vdp.end_frame();
            vdp.begin_scanline(0);
            proptest::prop_assert_eq!(vdp.frame_height() as usize, vdp.active_height());
        }
    }

    // ---- DMA engine parity with GPGX (length 0, windows, fill targets) ----

    /// Starts a 68000-to-VDP DMA to `target` (a write code: 0x01 VRAM, 0x03
    /// CRAM, 0x05 VSRAM) at `addr`, from 68000 word address `src_word` in the
    /// window `reg17`, through the control port.
    fn start_68k_dma(vdp: &mut Vdp, target: u8, addr: u16, src_word: u16, reg17: u8, len: u16) {
        let [len_hi, len_lo] = len.to_be_bytes();
        let [src_hi, src_lo] = src_word.to_be_bytes();
        vdp.write_control(0x9300 | u16::from(len_lo), None);
        vdp.write_control(0x9400 | u16::from(len_hi), None);
        vdp.write_control(0x9500 | u16::from(src_lo), None);
        vdp.write_control(0x9600 | u16::from(src_hi), None);
        vdp.write_control(0x9700 | u16::from(reg17 & 0x7F), None);
        let code = target | 0x20;
        vdp.write_control((u16::from(code & 0x03) << 14) | (addr & 0x3FFF), None);
        vdp.write_control((u16::from(code & 0x3C) << 2) | (addr >> 14), None);
        assert!(vdp.dma_pending, "DMA must be armed");
    }

    #[test]
    fn dma_68k_zero_length_moves_64k_words() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.write_control(0x8F00, None); // increment 0: every word to CRAM 0
        start_68k_dma(&mut vdp, 0x03, 0, 0, 0, 0);
        let mut reads = 0u32;
        vdp.run_dma(&mut |_| {
            reads += 1;
            reads as u16
        });
        // Regression: length 0 used to transfer nothing.
        assert_eq!(reads, 0x1_0000);
        assert_eq!(vdp.cram[0], 0); // the last word read was 0x10000 as u16
        assert_eq!((vdp.registers[0x15], vdp.registers[0x16]), (0, 0));
    }

    #[test]
    fn dma_68k_source_wraps_inside_128k_window() {
        let mut vdp = setup_vdp_for_rendering();
        // Window 0x020000-0x03FFFF, starting on its last word.
        start_68k_dma(&mut vdp, 0x01, 0, 0xFFFF, 0x01, 3);
        let mut addrs = Vec::new();
        vdp.run_dma(&mut |a| {
            addrs.push(a);
            0
        });
        assert_eq!(addrs, [0x03_FFFE, 0x02_0000, 0x02_0002]);
        // 0x15/0x16 = 0xFFFF + 3 (mod 0x10000); 0x17 is never written.
        assert_eq!((vdp.registers[0x15], vdp.registers[0x16]), (0x02, 0x00));
        assert_eq!(vdp.registers[0x17], 0x01);
        assert_eq!((vdp.registers[0x13], vdp.registers[0x14]), (0, 0));
    }

    /// Arms a fill to `target` at `addr` with length `len` and increment `inc`.
    fn arm_fill(vdp: &mut Vdp, target: u8, addr: u16, len: u16, inc: u8) {
        let [len_hi, len_lo] = len.to_be_bytes();
        vdp.write_control(0x8F00 | u16::from(inc), None);
        vdp.write_control(0x9300 | u16::from(len_lo), None);
        vdp.write_control(0x9400 | u16::from(len_hi), None);
        vdp.write_control(0x9780, None);
        let code = target | 0x20;
        vdp.write_control((u16::from(code & 0x03) << 14) | (addr & 0x3FFF), None);
        vdp.write_control((u16::from(code & 0x3C) << 2) | (addr >> 14), None);
        assert!(vdp.dma_fill_pending);
    }

    #[test]
    fn dma_fill_zero_length_fills_64k_bytes() {
        let mut vdp = setup_vdp_for_rendering();
        arm_fill(&mut vdp, 0x01, 0, 0, 1);
        vdp.write_data(0xA5_3C, None);
        // The fill steps through every address once, so every byte is 0xA5
        // (the normal write's low byte at 1 is overwritten by step 0).
        assert!(vdp.vram.iter().all(|&b| b == 0xA5));
        assert_eq!(
            vdp.command.address(),
            1,
            "0x10000 steps of 1 after the write"
        );
    }

    /// The well-known fill quirk: with increment 1 the first fill byte lands on
    /// the even byte, so the word written normally keeps only its low byte.
    #[test]
    fn dma_fill_increment_one_writes_other_byte() {
        let mut vdp = setup_vdp_for_rendering();
        arm_fill(&mut vdp, 0x01, 0x0100, 4, 1);
        vdp.write_data(0x7711, None);
        // Normal write: 0x100 = 77, 0x101 = 11. Fill addresses 0x101..0x104
        // write bytes 0x100, 0x103, 0x102, 0x105.
        assert_eq!(
            &vdp.vram[0x0100..0x0107],
            &[0x77, 0x11, 0x77, 0x77, 0x00, 0x77, 0x00]
        );
    }

    #[test]
    fn dma_fill_cram_and_vsram_use_oldest_fifo_word() {
        for (target, mask) in [(0x03u8, 0x0EEEu16), (0x05, 0x07FF)] {
            let mut vdp = setup_vdp_for_rendering();
            // Three earlier bus writes (to CRAM/VSRAM 0x40, out of the way).
            vdp.write_control(0x8F02, None);
            let code = target;
            vdp.write_control((u16::from(code & 0x03) << 14) | 0x40, None);
            vdp.write_control(u16::from(code & 0x3C) << 2, None);
            for w in [0x0246, 0x0ACE, 0x0123] {
                let _ = vdp.write_data(w, None);
            }
            arm_fill(&mut vdp, target, 0x00, 3, 2);
            vdp.write_data(0x0FFF, None);
            let mem: &[u16] = if target == 0x03 {
                &vdp.cram
            } else {
                &vdp.vsram
            };
            // Entry 0 is the normal write; the fill writes 1..=3 with the
            // oldest of the four FIFO words (0x0246).
            assert_eq!(mem[0], 0x0FFF & mask);
            assert_eq!(&mem[1..4], &[0x0246 & mask; 3], "target {target:#x}");
            assert_eq!(mem[4], 0);
            assert!(vdp.vram.iter().all(|&b| b == 0), "no VRAM writes");
        }
    }

    #[test]
    fn dma_fill_invalid_target_only_advances_address() {
        let mut vdp = setup_vdp_for_rendering();
        // CD3-CD0 = 0b0111 is no write target.
        arm_fill(&mut vdp, 0x07, 0x0010, 5, 2);
        let _ = vdp.write_data(0xFFFF, None);
        assert!(vdp.vram.iter().all(|&b| b == 0));
        assert!(vdp.cram.iter().all(|&c| c == 0));
        assert_eq!(vdp.command.address(), 0x0010 + 2 + 5 * 2);
    }

    /// GPGX copies whenever CD4 is set; CD3-CD0 are ignored.
    #[test]
    fn dma_vram_copy_ignores_cd3_to_cd0() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.vram[0x0201] = 0x42;
        vdp.write_control(0x8F01, None);
        vdp.write_control(0x9301, None);
        vdp.write_control(0x9400, None);
        vdp.write_control(0x9500, None);
        vdp.write_control(0x9602, None);
        vdp.write_control(0x97C0, None);
        // CD = 0x31: CD5 (DMA), CD4 (copy) and CD0.
        vdp.write_control(0x4000 | 0x0600, None);
        vdp.write_control(0x00C0, None);
        assert_eq!(vdp.vram[0x0601], 0x42);
    }

    #[test]
    fn fifo_words_survive_snapshot() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.write_control(0x4000, None);
        vdp.write_control(0x0000, None);
        for w in [1, 2, 3, 4, 5] {
            let _ = vdp.write_data(w, None);
        }
        let mut restored = Vdp::new();
        restored.restore(&vdp.snapshot());
        assert_eq!(restored.fifo_words, [5, 2, 3, 4]);
        assert_eq!(restored.fifo_index, 1);
    }

    /// PAL V30 jumps after 0x10A (to 0x1D2), not after V28's 0x102.
    #[test]
    fn hv_counter_v_wrap_pal_v30() {
        let mut vdp = Vdp::new();
        vdp.set_region(Region::Pal);
        vdp.registers[0x01] = 0x4C; // display on, Mode 5, V30
        for (line, v) in [
            (0x102u16, 0x02u8),
            (0x103, 0x03),
            (0x10A, 0x0A),
            (0x10B, 0xD2),
            (312, 0xFF),
        ] {
            vdp.scanline = line;
            assert_eq!((vdp.read_hv_counter(0) >> 8) as u8, v, "line {line:#x}");
        }
        // V28 keeps the 0x102 jump.
        vdp.registers[0x01] = 0x44;
        vdp.scanline = 0x103;
        assert_eq!((vdp.read_hv_counter(0) >> 8) as u8, 0xCA);
    }

    /// The plane compositor as it was before run-based rendering: every
    /// pixel fetches its own nametable entry and pattern byte. The reference
    /// the fast `render_planes_span` must match bit for bit.
    #[allow(clippy::too_many_arguments)]
    fn reference_planes_span(
        vdp: &Vdp,
        line: u16,
        out_y: u16,
        x0: u16,
        x1: u16,
        hscroll: (i16, i16),
        im2: bool,
        pixel_color: &mut [[u8; 4]; 320],
        pixel_priority: &mut [u8; 320],
    ) {
        let width = vdp.frame_width;
        let (x0, x1) = (x0.min(width), x1.min(width));
        let (h_cells, v_cells) = vdp.scroll_size();
        let cell_h = if im2 { 16 } else { 8 };
        let v_mod = v_cells * cell_h;
        let plane_pixel = |nt: usize, px: u16, py: u16| {
            let entry = vdp.vram_read_word(
                nt + (((py / cell_h) % v_cells) * h_cells + (px / 8) % h_cells) as usize * 2,
            );
            let ci = vdp.tile_pixel(
                entry & 0x07FF,
                (py % cell_h) as u8,
                (px % 8) as u8,
                entry & 0x0800 != 0,
                entry & 0x1000 != 0,
                im2,
            );
            (ci != 0).then(|| {
                let pri = if entry & 0x8000 != 0 { 2 } else { 1 };
                (vdp.resolve_color(((entry >> 13) & 3) as u8, ci), pri)
            })
        };
        for x in x0..x1 {
            pixel_color[x as usize] = vdp.background_color();
        }
        let mut draw = |x: u16, hit: Option<([u8; 4], u8)>| {
            if let Some((color, pri)) = hit
                && pri >= pixel_priority[x as usize]
            {
                pixel_color[x as usize] = color;
                pixel_priority[x as usize] = pri;
            }
        };
        for x in x0..x1 {
            let py = out_y.wrapping_add(vdp.vscroll_for_column(x / 8, 1)) % v_mod;
            let px = (x as i16).wrapping_sub(hscroll.1) as u16 % (h_cells * 8);
            draw(x, plane_pixel(vdp.scroll_b_nametable_addr(), px, py));
        }
        let (win_left, win_right) = vdp.window_h_range(width);
        let (win_top, win_bottom) = vdp.window_v_range();
        for x in x0..x1 {
            let in_window = line >= win_top && line < win_bottom && x >= win_left && x < win_right;
            let hit = if in_window {
                let nt = vdp.window_nametable_addr()
                    + ((out_y / cell_h) * vdp.window_nametable_width() + x / 8) as usize * 2;
                let entry = vdp.vram_read_word(nt);
                let ci = vdp.tile_pixel(
                    entry & 0x07FF,
                    (out_y % cell_h) as u8,
                    (x % 8) as u8,
                    entry & 0x0800 != 0,
                    entry & 0x1000 != 0,
                    im2,
                );
                (ci != 0).then(|| {
                    let pri = if entry & 0x8000 != 0 { 2 } else { 1 };
                    (vdp.resolve_color(((entry >> 13) & 3) as u8, ci), pri)
                })
            } else {
                let py = out_y.wrapping_add(vdp.vscroll_for_column(x / 8, 0)) % v_mod;
                let px = (x as i16).wrapping_sub(hscroll.0) as u16 % (h_cells * 8);
                plane_pixel(vdp.scroll_a_nametable_addr(), px, py)
            };
            draw(x, hit);
        }
    }

    /// A VDP with random VRAM / CRAM / VSRAM and the plane-layout registers
    /// drawn from `regs`: scroll size, V-scroll mode, window position, plane
    /// bases, H40/H32 and the backdrop.
    fn random_plane_vdp(vram: &[u8], cram: &[u16], vsram: &[u16], regs: [u8; 9]) -> Vdp {
        let mut vdp = Vdp::new();
        vdp.vram.copy_from_slice(vram);
        // CRAM holds only the bits a write keeps (`0BBB0GGG0RRR`).
        for (dst, &c) in vdp.cram.iter_mut().zip(cram) {
            *dst = c & vdp_color::CRAM_MASK;
        }
        vdp.vsram.copy_from_slice(vsram);
        vdp.registers[0x01] = 0x44;
        vdp.registers[0x02] = regs[0];
        vdp.registers[0x03] = regs[1];
        vdp.registers[0x04] = regs[2];
        vdp.registers[0x07] = regs[3];
        vdp.registers[0x0B] = regs[4];
        vdp.registers[0x0C] = if regs[5] & 1 == 0 { 0x81 } else { 0x00 };
        vdp.registers[0x10] = regs[6];
        vdp.registers[0x11] = regs[7];
        vdp.registers[0x12] = regs[8];
        vdp.frame_width = vdp.screen_width();
        vdp
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        /// Run-based plane rendering is bit-identical to the per-pixel
        /// reference for any VRAM, scroll, window, plane size and span.
        #[test]
        fn plane_runs_match_per_pixel_reference(
            vram in proptest::collection::vec(proptest::num::u8::ANY, VRAM_SIZE),
            cram in proptest::collection::vec(0u16..0x1000, CRAM_ENTRIES),
            vsram in proptest::collection::vec(proptest::num::u16::ANY, VSRAM_ENTRIES),
            regs in proptest::array::uniform9(proptest::num::u8::ANY),
            line in 0u16..240,
            im2 in proptest::bool::ANY,
            span in (0u16..330, 0u16..330),
            hscroll in (proptest::num::i16::ANY, proptest::num::i16::ANY),
            sparse in proptest::bool::ANY,
        ) {
            // Sparse VRAM clears about three 4-byte groups in four: whole
            // transparent pattern rows (and tile-0 nametable entries), the
            // runs the renderer skips, as on a real foreground plane.
            let mut vram = vram;
            if sparse {
                for group in vram.as_chunks_mut::<4>().0 {
                    if group[0] < 192 {
                        group.fill(0);
                    }
                }
            }
            let vdp = random_plane_vdp(&vram, &cram, &vsram, regs);
            let out_y = if im2 { line * 2 + u16::from(regs[5] >> 1 & 1) } else { line };
            let (x0, x1) = (span.0.min(span.1), span.0.max(span.1));
            let seed_priority: [u8; 320] = core::array::from_fn(|i| vram[i] % 3);
            // Pixels outside the span keep the seed; the fast renderer's pixel
            // words must convert to exactly the reference's RGBA.
            let seed: Pixel = 0x0222;
            let (mut fast_c, mut fast_p) = ([seed; 320], seed_priority);
            let (mut ref_c, mut ref_p) = ([vdp_color::rgba(seed); 320], seed_priority);
            vdp.render_planes_span(line, out_y, x0, x1, hscroll, im2, &mut fast_c, &mut fast_p);
            reference_planes_span(&vdp, line, out_y, x0, x1, hscroll, im2, &mut ref_c, &mut ref_p);
            proptest::prop_assert_eq!(fast_c.map(vdp_color::rgba), ref_c);
            proptest::prop_assert_eq!(fast_p, ref_p);
        }

        /// A decoded pattern row is `tile_pixel` for columns 0-7.
        #[test]
        fn pattern_row_matches_tile_pixel(
            vram in proptest::collection::vec(proptest::num::u8::ANY, VRAM_SIZE),
            name in proptest::num::u16::ANY,
            row in 0u8..16,
            vflip in proptest::bool::ANY,
            hflip in proptest::bool::ANY,
            im2 in proptest::bool::ANY,
        ) {
            let mut vdp = Vdp::new();
            vdp.vram.copy_from_slice(&vram);
            let pixels = vdp.pattern_row(name, row, vflip, hflip, im2);
            for col in 0..8u8 {
                proptest::prop_assert_eq!(
                    vdp_pattern::pixel(pixels, col),
                    vdp.tile_pixel(name, row, col, hflip, vflip, im2)
                );
            }
        }
    }
}
