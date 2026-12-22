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
use crate::scheduler::{MASTER_PER_CPU, Region};
use crate::vdp_color::{self, Pixel};
pub use crate::vdp_command::AccessType;
use crate::vdp_command::{self, CommandLatch, ControlWrite};
use crate::vdp_interlace::{FieldState, InterlaceMode};
use crate::vdp_sprite::{self, SpriteCache, SpriteLine};
use crate::vdp_timing::{self, LINE_TICKS};

mod dma;
mod render;

pub use dma::{DmaMode, DmaState};
use render::LineState;

/// Active display height in V28 mode (NTSC and PAL default).
const ACTIVE_HEIGHT_V28: usize = 224;
/// Active display height in V30 mode (PAL only, reg 0x01 bit 3 set).
const ACTIVE_HEIGHT_V30: usize = 240;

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
    /// An X = 0 sprite hides the whole next line's sprites, because this line
    /// used up its sprite pixel budget (see [`crate::vdp_sprite`]).
    #[serde(default)]
    pub prev_line_sprite_overflow: bool,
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
    /// When each FIFO entry is written out (see [`Vdp`]'s `fifo_ready`).
    #[serde(default)]
    pub fifo_ready: [i32; 4],
    /// The transfer in progress. The default (none) is right for save states
    /// from before transfers were split by line: those ran at once.
    #[serde(default)]
    pub dma: DmaState,
    /// The VDP's internal sprite table copy. Empty in save states written
    /// before it existed; restore then copies the table from VRAM.
    #[serde(default)]
    pub sprite_cache: Vec<u8>,
    /// The first line's sprites, found on the last line of the frame. `None`
    /// in save states written before that; restore then finds them again.
    #[serde(default)]
    pub next_sprites: Option<[SpriteLine; 2]>,
    /// The frozen HV counter while register 0 bit 1 is set.
    #[serde(default)]
    pub hv_latch: Option<u16>,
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
    /// A 68000 transfer waits for the core to supply data ([`Vdp::run_dma`]).
    dma_pending: bool,
    /// DMA fill pending — the next data port write supplies the fill value.
    dma_fill_pending: bool,
    /// The transfer in progress.
    dma: DmaState,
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
    /// CPU cycles for which a 68000 transfer still keeps the CPU off its bus.
    /// Zero for a fill or copy, which leave the bus free.
    dma_busy_cpu_cycles: u32,
    /// The HV counter value frozen by register 0 bit 1, or `None` while the
    /// counter runs freely. Light guns and some raster code use it.
    hv_latch: Option<u16>,

    // ---- Sprite overflow / collision (persistent, read-to-clear) ----
    //
    /// Sprite-overflow flag (status bit 6): a line had more than 20 (H40) or 16
    /// (H32) sprites. Cleared by a status read.
    sprite_overflow: bool,
    /// Sprite-collision flag (status bit 5): two opaque sprite pixels fell on
    /// the same dot. Cleared by a status read.
    sprite_collision: bool,
    /// The line before used up its sprite pixel budget, which arms X = 0
    /// masking for the current one (see [`crate::vdp_sprite`]).
    sprite_mask_carried: bool,
    /// The VDP's internal copy of the sprite table.
    sprite_cache: SpriteCache,
    /// The next line's sprites, per output row (two in interlace mode 2).
    next_sprites: [SpriteLine; 2],

    // ---- Write FIFO ----
    //
    // A data-port write reaches VRAM, CRAM or VSRAM at once here. The FIFO
    // models only its timing: the status bits and the CPU's wait when it is
    // full.
    /// The last four words written to the VDP bus (data port and 68000 DMA),
    /// as the write FIFO's four entries hold them. GPGX keeps the same ring
    /// (`fifo[]`, `fifo_idx`): a VRAM fill takes its byte from the newest entry
    /// and a CRAM/VSRAM fill takes the oldest one.
    fifo_words: [u16; 4],
    /// Slot of `fifo_words` the next bus write fills; the oldest entry.
    fifo_index: u8,
    /// When each entry is written out, in ticks from the start of the current
    /// line. An entry is queued until then.
    fifo_ready: [i32; 4],
    /// CPU cycles the 68000 owes because a data-port write found the FIFO
    /// full. The core charges them after the instruction. Always 0 between
    /// instructions, so not part of [`VdpSnapshot`].
    pending_write_stall: u32,

    /// The line being drawn (see [`render`]). Per-line derived state, not part
    /// of [`VdpSnapshot`].
    line: LineState,
}

impl Vdp {
    /// Registers at power-on: all 0 but the H-interrupt interval, which is at
    /// its longest (as in GPGX).
    const POWER_ON_REGISTERS: [u8; VDP_REGISTER_COUNT] = {
        let mut registers = [0; VDP_REGISTER_COUNT];
        registers[0x0A] = 0xFF;
        registers
    };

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
            registers: Self::POWER_ON_REGISTERS,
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
            dma_pending: false,
            dma_fill_pending: false,
            dma: DmaState::new(),
            h_interrupt_counter: 0,
            h_interrupt_pending: false,
            field: FieldState::new(),
            vint_pending: false,
            dma_busy_cpu_cycles: 0,
            sprite_overflow: false,
            sprite_collision: false,
            sprite_mask_carried: false,
            sprite_cache: SpriteCache::new(),
            next_sprites: [SpriteLine::EMPTY; 2],
            fifo_words: [0; 4],
            fifo_index: 0,
            fifo_ready: [0; 4],
            pending_write_stall: 0,
            hv_latch: None,
            line: LineState::new(),
        }
    }

    /// Returns to the power-on state in place. The RGBA framebuffer keeps
    /// its on/off setting and its allocation, cleared to zero, so a power
    /// cycle never allocates.
    pub fn power_cycle(&mut self) {
        let mut framebuffer = core::mem::take(&mut self.framebuffer);
        framebuffer.fill(0);
        *self = Self::with_rgba_output(false);
        self.framebuffer = framebuffer;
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

    /// The beam position, in ticks into the line, of an access by an
    /// instruction that started its access at `at`: earlier FIFO waits of the
    /// same instruction have already delayed it.
    const fn access_tick(&self, at: u32) -> i32 {
        (at + self.pending_write_stall * MASTER_PER_CPU as u32) as i32
    }

    /// Writes to the VDP control port.
    ///
    /// Handles the two-word command sequence and register writes. `at` is the
    /// beam's position in the line, in master ticks from its start. It decides
    /// which part of the line a register change shows on (see [`render`]).
    pub fn write_control(&mut self, value: u16, at: u32) {
        let at = self.access_tick(at);
        if self.dma_pending && !self.command.pending() {
            // The second half of a long write whose first half started a
            // 68000 transfer waits for the end of that transfer.
            self.hold_control(value);
            return;
        }
        let dma_enabled = self.registers[1] & 0x10 != 0;
        match self.command.write(value, dma_enabled, self.registers[0x17]) {
            ControlWrite::Register { reg, data } => {
                self.write_register(usize::from(reg), data, at);
            }
            ControlWrite::FirstWord | ControlWrite::SecondWord { dma: None } => {}
            ControlWrite::SecondWord { dma: Some(kind) } => self.start_dma(kind, at),
        }
    }

    /// Sets register `reg` at `at` ticks into the line. Registers that do not
    /// exist are ignored, and so are those past 0x0A while register 1 bit 2
    /// selects the Master System display mode, which does not have them.
    fn write_register(&mut self, reg: usize, data: u8, at: i32) {
        if reg >= VDP_REGISTER_COUNT || (reg > 0x0A && self.registers[1] & 0x04 == 0) {
            return;
        }
        let changed = self.registers[reg] ^ data;
        if changed == 0 {
            return;
        }
        match reg {
            0x00 => {
                if changed & 0x04 != 0 {
                    self.before_color_change(at);
                }
                if changed & 0x02 != 0 {
                    self.hv_latch = if data & 0x02 != 0 {
                        Some(self.running_hv_counter(at as u32))
                    } else {
                        None
                    };
                }
                self.registers[reg] = data;
            }
            // Of register 1 only the display enable bit changes the picture.
            0x01 if changed & 0x40 == 0 => self.registers[reg] = data,
            0x01..=0x04 => {
                self.layout_change(at, Some(reg), |vdp| vdp.registers[reg] = data);
            }
            0x07 => {
                self.before_color_change(at);
                self.registers[reg] = data;
            }
            _ => self.registers[reg] = data,
        }
        match reg {
            0x05 => self.sprite_table_moved(at),
            0x0C => self.width_changed(),
            0x0F => self.auto_increment = u16::from(data),
            _ => {}
        }
    }

    /// Writes one word to the memory the code register targets, at the
    /// command address, decoded as GPGX does (see [`crate::vdp_command`]).
    /// Used by the data port and by 68K-to-VDP DMA. `at` is the beam position.
    fn bus_write(&mut self, value: u16, at: i32) {
        self.fifo_words[usize::from(self.fifo_index)] = value;
        self.fifo_index = (self.fifo_index + 1) & 3;
        let addr = self.command.address();
        match self.command.access() {
            Some(AccessType::VramWrite) => {
                let [hi, lo] = vdp_command::vram_write_data(addr, value).to_be_bytes();
                let word = addr & 0xFFFE;
                self.vram_write_byte(word, hi);
                self.vram_write_byte(word | 1, lo);
            }
            Some(AccessType::CramWrite) => {
                self.cram_write(vdp_command::cram_index(addr), value, at);
            }
            Some(AccessType::VsramWrite) => {
                if let Some(index) = vdp_command::vsram_write_index(addr) {
                    self.vsram_write(index, value, at);
                }
            }
            _ => {}
        }
    }

    /// Writes a VRAM byte, and its copy in the sprite table cache if the byte
    /// is in the sprite table.
    #[inline]
    fn vram_write_byte(&mut self, addr: u16, value: u8) {
        self.vram[usize::from(addr)] = value;
        self.sprite_cache.write(
            vdp_sprite::table_base(self.registers[0x05], self.is_h40()),
            addr,
            value,
        );
    }

    /// Writes a CRAM entry (`0BBB0GGG0RRR`) at `at` ticks into the line.
    fn cram_write(&mut self, index: usize, value: u16, at: i32) {
        let value = value & vdp_color::CRAM_MASK;
        if self.cram[index] != value {
            self.before_color_change(at);
            self.cram[index] = value;
        }
    }

    /// Writes an 11-bit VSRAM entry at `at` ticks into the line. In 2-cell
    /// mode the VDP reads VSRAM along the line, so the change shows from the
    /// beam position on. Whole-screen scroll is read once per line.
    fn vsram_write(&mut self, index: usize, value: u16, at: i32) {
        let value = value & 0x07FF;
        if self.vsram[index] == value {
            return;
        }
        if self.registers[0x0B] & 0x04 != 0 {
            self.layout_change(at, None, |vdp| vdp.vsram[index] = value);
        } else {
            self.vsram[index] = value;
        }
    }

    /// Writes to the VDP data port. `at` is the beam's position in the line,
    /// in master ticks from its start.
    ///
    /// Returns the extra CPU cycles the 68000 must wait because the write FIFO
    /// was full. The value is also added to `pending_write_stall`, so the core
    /// can charge it after the instruction even when the caller ignores it.
    pub fn write_data(&mut self, value: u16, at: u32) -> u32 {
        let at = self.access_tick(at);
        // A data-port access ends any half-written command.
        self.command.clear_pending();
        let stall = self.fifo_push(at);
        self.pending_write_stall = self.pending_write_stall.saturating_add(stall);
        let at = at + (stall * MASTER_PER_CPU as u32) as i32;
        self.bus_write(value, at);
        self.command.advance(self.auto_increment);
        // A pending fill starts after its trigger word is written normally.
        if self.dma_fill_pending {
            self.start_fill(at);
        }
        stall
    }

    /// Queues a data-port write at `at` ticks and returns the CPU cycles it
    /// waits for a free entry. While the VDP is blanking, by VBlank or with the
    /// display off, it empties the FIFO faster than the CPU can fill it.
    fn fifo_push(&mut self, at: i32) -> u32 {
        if self.in_vblank || !self.display_enabled() {
            return 0;
        }
        let index = usize::from(self.fifo_index);
        let oldest = self.fifo_ready[index];
        let newest = self.fifo_ready[(index + 3) & 3];
        // A VRAM word takes two accesses, a colour or scroll word one.
        let two_accesses = self.command.code() & 0x06 == 0;
        self.fifo_ready[index] = vdp_timing::fifo_slot(at.max(newest), self.is_h40(), two_accesses);
        ((oldest - at).max(0) as u32).div_ceil(MASTER_PER_CPU as u32)
    }

    /// Reads from the VDP data port. Bits a colour, scroll value or byte does
    /// not have come from the oldest FIFO entry.
    pub fn read_data(&mut self) -> u16 {
        // A data-port access ends any half-written command.
        self.command.clear_pending();
        let addr = self.command.address();
        let fifo = self.fifo_words[usize::from(self.fifo_index)];
        let result = match self.command.access() {
            Some(AccessType::VramRead) => self.vram_read_word(vdp_command::vram_word_addr(addr)),
            // The byte read port returns the other byte of the word (GPGX).
            Some(AccessType::VramByteRead) => {
                u16::from(self.vram[usize::from(addr ^ 1)]) | (fifo & !0x00FF)
            }
            Some(AccessType::CramRead) => {
                self.cram[vdp_command::cram_index(addr)] | (fifo & !vdp_color::CRAM_MASK)
            }
            Some(AccessType::VsramRead) => {
                self.vsram[vdp_command::vsram_read_index(addr)] | (fifo & !0x07FF)
            }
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

    /// Computes the VDP status-register value WITHOUT any read side effects,
    /// `at` master ticks into the line.
    ///
    /// This is the non-mutating peek used by the debug bus. The real 68000 /
    /// Z80 status read goes through [`Vdp::read_status`], which additionally
    /// clears the read-to-clear sprite flags.
    #[must_use]
    pub const fn status_bits(&self, at: u32) -> u16 {
        let at = self.access_tick(at);
        let index = self.fifo_index as usize;
        let mut status: u16 = 0x3400; // Always set bits
        // Bit 9: FIFO empty. The newest write has been written out.
        if at >= self.fifo_ready[(index + 3) & 3] {
            status |= 0x0200;
        }
        // Bit 8: FIFO full. The oldest of four writes still waits.
        if at < self.fifo_ready[index] {
            status |= 0x0100;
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
        // Bit 4: field flag (ODD). Set on odd fields of an interlaced frame,
        // 0 in progressive scan; taken at the frame boundary like GPGX.
        status |= self.field.status_bits();
        // Bit 3: V-blank. A disabled display reads as blanking too.
        if self.in_vblank || !self.display_enabled() {
            status |= 0x0008;
        }
        // Bit 2: H-blank.
        if vdp_timing::in_hblank(at, self.is_h40()) {
            status |= 0x0004;
        }
        // Bit 1: DMA busy.
        if self.dma_busy_at(at) {
            status |= 0x0002;
        }
        status
    }

    /// Reads the VDP status register `at` master ticks into the line, applying
    /// the hardware read-to-clear side effect: the sprite-overflow (bit 6) and
    /// sprite-collision (bit 5) latches are cleared once their state has been
    /// sampled into the returned value, and the control port's pending flag is
    /// cleared.
    pub const fn read_status(&mut self, at: u32) -> u16 {
        let status = self.status_bits(at);
        // A status read ends any half-written command (GPGX `vdp_68k_ctrl_r`).
        self.command.clear_pending();
        // Read-to-clear: the sprite overflow/collision flags reset on read.
        self.sprite_overflow = false;
        self.sprite_collision = false;
        status
    }

    /// Returns the current HV counter value for a given intra-line beam position.
    ///
    /// High byte = V counter (scanline number, with the NTSC mid-frame jump).
    /// Low byte = H counter (horizontal beam position, with the mid-line jump).
    ///
    /// `at` is the beam's position in the line, in master ticks from its start.
    /// While register 0 bit 1 is set, the value frozen when it was set is
    /// returned instead.
    ///
    /// # HV counter tables (source)
    ///
    /// - H counter: [`crate::vdp_timing`].
    /// - NTSC V (262-line): `VCounter` `0x00..=0xEA` then `0xE5..=0xFF`.
    /// - PAL V (313-line): `VCounter` `0x00..=0x102` then `0xCA..=0xFF` (the V
    ///   counter is region-aware, from PR #12's region model).
    ///
    /// From Charles MacDonald "Sega Genesis VDP documentation" (genvdp.txt) and
    /// the Kabuto hardware notes (plutiedev.com/mirror/kabuto-hardware-notes).
    #[must_use]
    pub fn read_hv_counter(&self, at: u32) -> u16 {
        self.hv_latch.unwrap_or_else(|| self.running_hv_counter(at))
    }

    /// The free-running HV counter at `at` ticks into the line.
    fn running_hv_counter(&self, at: u32) -> u16 {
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

        let h = vdp_timing::h_counter(at as i32, self.is_h40());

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

    // ---- Scanline timing ----

    /// Called at the start of each scanline, before anything else happens in
    /// it: moves the FIFO and DMA times into the new line, continues a fill or
    /// copy, sets the V-blank flag, and manages the H-interrupt counter.
    ///
    /// V-blank starts with the first line below the picture and ends with the
    /// last line of the frame, on which the VDP already prepares line 0.
    pub fn begin_scanline(&mut self, line: u16) {
        self.scanline = line;
        for ready in &mut self.fifo_ready {
            // Far in the past is all the same.
            *ready = ready.saturating_sub(LINE_TICKS).max(-LINE_TICKS);
        }
        let last_line = self.region.total_scanlines() - 1;
        if line == 0 {
            // REG-2: the frame's active height is fixed before line 0 runs.
            self.frame_height = self.active_height() as u16;
        }
        self.in_vblank = line >= self.frame_height && line != last_line;
        self.dma_new_line();
        if line == last_line {
            self.find_first_line_sprites();
        }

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
    /// Register 0x0C bit 0 selects it. Bit 7 switches the dot clock; software
    /// always sets both, and like GPGX only bit 0 counts here.
    ///
    /// Vertical timing (NTSC vs PAL line count) is owned separately; this
    /// helper is strictly about horizontal width.
    #[inline]
    #[must_use]
    const fn is_h40(&self) -> bool {
        self.registers[0x0C] & 0x01 != 0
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
            prev_line_sprite_overflow: self.sprite_mask_carried,
            addr_latch: Some(self.command.addr_latch()),
            interlace: Some(self.field.mode()),
            fifo_words: self.fifo_words,
            fifo_index: self.fifo_index,
            fifo_ready: self.fifo_ready,
            dma: self.dma,
            sprite_cache: self.sprite_cache.bytes().to_vec(),
            next_sprites: Some(self.next_sprites),
            hv_latch: self.hv_latch,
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
        self.sprite_mask_carried = snap.prev_line_sprite_overflow;
        self.fifo_ready = snap.fifo_ready;
        self.dma = snap.dma;
        self.hv_latch = snap.hv_latch;
        self.pending_write_stall = 0;
        // A snapshot is taken between lines.
        self.line = LineState::new();
        self.fifo_words = snap.fifo_words;
        self.fifo_index = snap.fifo_index & 3;
        // frame_width, frame_height and frame_interlace_double are derived
        // per-frame caches (not serialized). Recompute them from the restored
        // state so the returned framebuffer dimensions are coherent even before
        // the next frame renders.
        self.frame_width = self.screen_width();
        self.frame_height = self.active_height() as u16;
        self.frame_interlace_double = self.field.mode().is_double();
        if snap.sprite_cache.is_empty() {
            let (base, _) = vdp_sprite::table_base(self.registers[0x05], self.is_h40());
            self.sprite_cache.load(&self.vram[usize::from(base)..]);
        } else {
            self.sprite_cache.load(&snap.sprite_cache);
        }
        if let Some(found) = snap.next_sprites {
            self.next_sprites = found;
        } else {
            let overflow = self.sprite_overflow;
            self.find_first_line_sprites();
            self.sprite_overflow = overflow;
        }
    }
}

impl Default for Vdp {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod line_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vdp_command::DmaKind;
    // NTSC nominal active-scanline count, used by the H-interrupt VBlank-reload
    // test. Non-test code uses the region-aware `active_height()` instead.
    use crate::timing::ACTIVE_SCANLINES;
    use crate::vdp_color::Scanline;

    // Where `setup_vdp_for_rendering` puts the tables.
    const NT_A: usize = 0xC000;
    const NT_B: usize = 0xE000;
    const SAT: usize = 0xD800;
    /// The window tests' nametable.
    const NT_WINDOW: usize = 0xA000;

    #[test]
    fn register_write() {
        let mut vdp = Vdp::new();
        // Write 0x42 to register 5: command = 0x8542
        vdp.write_control(0x8542, 0);
        assert_eq!(vdp.registers[5], 0x42);
    }

    #[test]
    fn auto_increment_register() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8104, 0); // mode 5
        // Set auto-increment (reg 0x0F) to 2
        vdp.write_control(0x8F02, 0);
        assert_eq!(vdp.auto_increment, 2);
    }

    #[test]
    fn vram_write_and_read() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8104, 0); // mode 5
        // Set auto-increment to 2
        vdp.write_control(0x8F02, 0);
        // Set up VRAM write to address 0x0000
        // First word:  CD1-0=01 (VRAM write), A13-0=0x0000 -> 0x4000
        // Second word: CD5-2=0000, A15-14=00 -> 0x0000
        vdp.write_control(0x4000, 0);
        vdp.write_control(0x0000, 0);
        // Write data
        vdp.write_data(0xABCD, 0);

        // Set up VRAM read from address 0x0000
        vdp.write_control(0x0000, 0);
        vdp.write_control(0x0000, 0);
        let val = vdp.read_data();
        assert_eq!(val, 0xABCD);
    }

    #[test]
    fn cram_write_masks_to_9bit() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8104, 0); // mode 5
        vdp.write_control(0x8F02, 0);
        // CRAM write: CD=0011 -> first word has CD1-0=11, addr=0
        vdp.write_control(0xC000, 0);
        vdp.write_control(0x0000, 0);
        vdp.write_data(0xFFFF, 0);
        // Should be masked to 0x0EEE
        vdp.write_control(0x0000, 0); // CRAM read setup
        vdp.write_control(0x0020, 0); // CD5-2=1000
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
        vdp.registers[1] = 0x44;
        assert_eq!(vdp.read_status(0) & 0x0008, 0);
        vdp.in_vblank = true;
        assert_ne!(vdp.read_status(0) & 0x0008, 0);
    }

    // ---- Rendering tests ----

    /// Helper: set up VDP for basic rendering (display enabled, H40 mode,
    /// 32x32 scroll size, auto-increment 2).
    fn setup_vdp_for_rendering() -> Vdp {
        let mut vdp = Vdp::new();
        // Register 0: full colours
        vdp.registers[0] = 0x04;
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
        // Not a plain store: sprite table bytes also go to the cache.
        vdp.vram_write_byte(a as u16, (value >> 8) as u8);
        vdp.vram_write_byte(a1 as u16, value as u8);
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
        let nt_a_base = NT_A;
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
        let nt_a_base = NT_A;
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
        let nt_b_base = NT_B;
        vram_write_word(&mut vdp, nt_b_base, 0x8001); // priority + tile 1

        // Scroll A nametable: tile 2, LOW priority
        let nt_a_base = NT_A;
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
        assert!(!vdp.in_vblank());
        vdp.registers[1] = 0x44; // display on: the flag shows only V-blank
        assert_eq!(vdp.read_status(0) & 0x0008, 0);

        // It starts with line 224 and lasts until the last line, on which the
        // VDP prepares line 0.
        for line in 224..261 {
            vdp.begin_scanline(line);
            assert!(vdp.in_vblank(), "line {line}");
            assert_ne!(vdp.read_status(0) & 0x0008, 0);
        }
        vdp.begin_scanline(261);
        assert!(!vdp.in_vblank());
    }

    #[test]
    fn disabled_display_reads_as_vblank() {
        let mut vdp = Vdp::new();
        vdp.registers[1] = 0x04;
        assert_ne!(vdp.read_status(0) & 0x0008, 0);
        vdp.registers[1] = 0x44;
        assert_eq!(vdp.read_status(0) & 0x0008, 0);
    }

    #[test]
    fn begin_scanline_sets_scanline() {
        let mut vdp = Vdp::new();
        vdp.registers[0x0A] = 0x0A; // H-interrupt counter reload value

        vdp.begin_scanline(0);
        assert_eq!(vdp.scanline(), 0);
        assert_eq!(vdp.h_interrupt_counter, 10); // Reloaded at line 0

        vdp.begin_scanline(42);
        assert_eq!(vdp.scanline(), 42);
    }

    #[test]
    fn end_frame_resets_scanline() {
        let mut vdp = Vdp::new();
        vdp.scanline = 200;
        vdp.end_frame();
        assert_eq!(vdp.scanline(), 0);
    }

    #[test]
    fn display_disabled_renders_background() {
        let mut vdp = Vdp::new();
        // Display disabled (reg 1 bit 6 clear)
        vdp.registers[1] = 0x04;
        vdp.registers[0] = 0x04;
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
        vdp.start_dma(DmaKind::Memory, 0);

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

        vdp.run_dma(0, &mut read_word);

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
        vdp.write_data(0xFF00, 0);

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
        vdp.write_control(0x4000, 0);
        vdp.write_control(0x0080, 0);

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
        let nt_b = NT_B;
        vram_write_word(&mut vdp, nt_b, 0x0001);

        // Scroll A: tile 2 (green), no priority
        let nt_a = NT_A;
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
        let nt_b = NT_B;
        vram_write_word(&mut vdp, nt_b, 0x0001);

        // Scroll A: tile 0 (all transparent — default)
        // Already 0 by default

        vdp.render_scanline(0);

        // Scroll A is transparent, so Scroll B (red) shows through
        let expected = Vdp::color_to_rgba(0x000E);
        assert_eq!(&vdp.framebuffer[0..4], &expected);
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
        let nt_a = NT_A;
        let h_cells = 32;
        for col in 0..h_cells {
            vram_write_word(&mut vdp, nt_a + col as usize * 2, 0x0001);
        }

        // Window nametable at 0xA000 (reg 0x03 = 0x28 -> 0x28 & 0x3E = 0x28, 0x28 << 10 = 0xA000)
        vdp.registers[0x03] = 0x28;
        let nt_win = NT_WINDOW;

        // Fill window nametable with tile 2 (green) across the full row
        // Window nametable width in H40 mode = 64 cells
        let win_nt_width: u16 = 64;
        for col in 0..win_nt_width {
            vram_write_word(&mut vdp, nt_win + col as usize * 2, 0x0002);
        }

        // Configure window: left boundary at 160 px (10 cells * 16 px/unit = 160 px),
        // Register 0x11: left side (bit 7 = 0), count = 10 (0x0A)
        vdp.registers[0x11] = 0x0A;
        // Register 0x12: no whole lines of window at the top.
        vdp.registers[0x12] = 0x00;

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
        let nt_a = NT_A;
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
        let nt_a = NT_A;
        let h_cells = 32;
        for col in 0..h_cells {
            vram_write_word(&mut vdp, nt_a + col as usize * 2, 0x0001);
        }

        // Window nametable at 0xA000
        vdp.registers[0x03] = 0x28;
        let nt_win = NT_WINDOW;

        // Fill window nametable with tile 2 (green) across full row
        let win_nt_width: u16 = 64;
        for col in 0..win_nt_width {
            vram_write_word(&mut vdp, nt_win + col as usize * 2, 0x0002);
        }

        // Configure window on right side from x=160 rightward
        // (10 cells * 16 px/unit = 160 px boundary).
        // Register 0x11: right side (bit 7 = 1), count = 10 -> 0x80 | 0x0A = 0x8A
        vdp.registers[0x11] = 0x8A;
        // Register 0x12: no whole lines of window at the top.
        vdp.registers[0x12] = 0x00;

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
            vdp.read_status(0) & 0x0200,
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
            vdp.read_status(0) & 0x0010,
            0,
            "mode not taken until the frame boundary"
        );
        vdp.end_frame();
        let status1 = vdp.read_status(0);
        assert_eq!(status1 & 0x0010, 0, "first interlaced field is even");
        vdp.end_frame();
        let status2 = vdp.read_status(0);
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
        assert_ne!(vdp.read_status(0) & 0x0010, 0);
        // A mid-frame switch to progressive scan does not change the field flag
        // or the V counter shape until the next frame.
        vdp.registers[0x0C] = 0x81;
        vdp.scanline = 1;
        assert_ne!(vdp.read_status(0) & 0x0010, 0);
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0x02);
        vdp.end_frame();
        assert_eq!(vdp.interlace_mode(), InterlaceMode::Off);
        assert_eq!(vdp.read_status(0) & 0x0010, 0);
        vdp.scanline = 1;
        assert_eq!(vdp.read_hv_counter(0) >> 8, 0x01);
    }

    #[test]
    fn progressive_scan_never_reports_odd_field() {
        let mut vdp = Vdp::new();
        for _ in 0..4 {
            vdp.end_frame();
            assert_eq!(vdp.read_status(0) & 0x0010, 0);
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
        vdp.registers[0] = 0x04; // full colours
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
            vram_write_word(&mut vdp, sat + i * 2, *w);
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
        let sat = SAT;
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
        let nt_a = NT_A;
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
        let nt_a = NT_A;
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
        let nt_a = NT_A;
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
        let nt_a = NT_A;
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
        let nt_a = NT_A;
        vram_write_word(&mut vdp, nt_a, 0x8001); // high priority -> Normal base

        // Sentinel: if the operator wrongly drew its own color it would show red.
        vdp.cram[63] = 0x000E; // palette 3 color 15 -> red
        // Operator sprite: palette 3, color index 15 (shadow operator).
        write_single_sprite(&mut vdp, 3, 3, true, 15);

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
            let nt_a = NT_A;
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
            let nt_a = NT_A;
            vram_write_word(&mut vdp, nt_a, 0x8001); // high priority -> Normal base
            write_single_sprite(&mut vdp, 3, 3, true, 14);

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
        let nt_a = NT_A;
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

    // ---- DMA time and the DMA-busy bit ----

    /// A 68000 transfer of `len` words to `target` takes the CPU's bus for
    /// exactly its access slots.
    #[test]
    fn dma_from_68k_holds_the_cpu_for_its_slots() {
        // (target, display on, H40, words, CPU cycles)
        for (target, on, h40, words, cycles) in [
            (0x01, true, true, 9, 489),     // 18 slots, 2 per VRAM word: a line
            (0x03, true, true, 9, 245),     // CRAM takes one slot per word
            (0x01, false, true, 102, 489),  // 204 slots with the display off
            (0x01, true, false, 8, 489),    // H32: 16 slots
            (0x03, false, true, 198, 489),  // 6 slots go to refresh
            (0x03, false, false, 161, 489), // H32 blank: 166 slots, 5 to refresh
        ] {
            let mut vdp = setup_vdp_for_rendering();
            vdp.registers[0x0C] = if h40 { 0x81 } else { 0x00 };
            vdp.registers[1] = if on { 0x54 } else { 0x14 };
            start_68k_dma(&mut vdp, target, 0, 0, 0, words);
            vdp.run_dma(0, &mut |_| 0);
            let held = vdp.dma_busy_cpu_cycles();
            assert!(held.abs_diff(cycles) <= 1, "{target} {on} {h40}: {held}");
            vdp.advance_dma_busy(held);
            assert_eq!(vdp.dma_busy_cpu_cycles(), 0);
        }
    }

    #[test]
    fn long_dma_from_68k_continues_on_the_next_line() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.begin_scanline(10);
        start_68k_dma(&mut vdp, 0x01, 0x2000, 0, 0, 20);
        let mut reads = 0;
        let mut lines = 0;
        while vdp.dma_pending() {
            vdp.run_dma(0, &mut |_| {
                reads += 1;
                0x5555
            });
            lines += 1;
            assert_eq!(reads, (lines * 9).min(20));
            vdp.begin_scanline(10 + lines);
        }
        assert_eq!(lines, 3);
        assert!(vdp.vram[0x2000..0x2028].iter().all(|&b| b == 0x55));
        assert_eq!(vdp.vram[0x2028], 0);
    }

    /// `move.l` to the control port can start a transfer with its first word;
    /// the second waits for the end of it.
    #[test]
    fn control_word_after_a_dma_start_waits_for_the_transfer() {
        let mut vdp = setup_vdp_for_rendering();
        start_68k_dma(&mut vdp, 0x01, 0x2000, 0, 0, 2);
        vdp.write_control(0x8F04, 0);
        assert_eq!(vdp.auto_increment, 2, "held");
        vdp.run_dma(0, &mut |_| 0x1234);
        assert_eq!(vdp.vram[0x2000..0x2004], [0x12, 0x34, 0x12, 0x34]);
        assert_eq!(vdp.auto_increment, 4, "taken after the transfer");
    }

    /// A fill or copy leaves the CPU running: it sees the busy bit until the
    /// last slot.
    #[test]
    fn fill_and_copy_show_dma_busy_without_holding_the_cpu() {
        let mut vdp = setup_vdp_for_rendering();
        assert_eq!(vdp.read_status(0) & 0x0002, 0);
        arm_fill(&mut vdp, 0x01, 0, 20, 1);
        assert_ne!(vdp.read_status(0) & 0x0002, 0, "busy while it waits");
        vdp.write_data(0, 0);
        assert_eq!(vdp.dma_busy_cpu_cycles(), 0);
        assert_ne!(vdp.read_status(3000) & 0x0002, 0);
        vdp.begin_scanline(1);
        // 2 + 20 bytes at 18 a line: done 4 slots into the second line.
        assert_ne!(vdp.read_status(600) & 0x0002, 0);
        assert_eq!(vdp.read_status(900) & 0x0002, 0);

        // A copy is half as fast: 9 bytes a line.
        start_vram_copy(&mut vdp, 0x0000, 0x8000, 9, 1);
        assert_eq!(vdp.dma_busy_cpu_cycles(), 0);
        assert_ne!(vdp.read_status(3400) & 0x0002, 0);
        vdp.begin_scanline(2);
        assert_eq!(vdp.read_status(0) & 0x0002, 0);
    }

    /// Runs lines until no transfer is left.
    fn finish_dma(vdp: &mut Vdp) {
        while vdp.read_status(LINE_TICKS as u32) & 0x0002 != 0 {
            vdp.begin_scanline(1);
        }
    }

    // ---- VRAM→VRAM copy DMA (reg 0x17 mode 0b11) ----

    /// Programs a VRAM copy through the control port exactly as a game would:
    /// length (0x13/0x14), source byte address (0x15/0x16), mode bits (0x17 =
    /// 0xC0), auto-increment (0x0F), then the two-word command with CD = 0x30.
    fn start_vram_copy(vdp: &mut Vdp, src: u16, dst: u16, length: u16, inc: u8) {
        vdp.write_control(0x8F00 | u16::from(inc), 0);
        vdp.write_control(0x9300 | (length & 0xFF), 0);
        vdp.write_control(0x9400 | (length >> 8), 0);
        vdp.write_control(0x9500 | (src & 0xFF), 0);
        vdp.write_control(0x9600 | (src >> 8), 0);
        vdp.write_control(0x97C0, 0);
        // CD1:0 = 00 in the first word, CD5:2 = 0b1100 in the second.
        vdp.write_control(dst & 0x3FFF, 0);
        vdp.write_control(0x00C0 | (dst >> 14), 0);
    }

    #[test]
    fn dma_vram_copy_copies_bytes_and_updates_registers() {
        let mut vdp = setup_vdp_for_rendering();
        for i in 0..16u8 {
            vdp.vram[0x1000 + usize::from(i)] = 0xA0 | i;
        }

        start_vram_copy(&mut vdp, 0x1000, 0x2000, 16, 1);
        finish_dma(&mut vdp);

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
        finish_dma(&mut vdp);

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
        assert_eq!(vdp.read_status(0) & 0x0002, 0);
    }

    /// Copy only targets VRAM; with a CRAM/VSRAM code nothing is written but
    /// the destination address still advances.
    #[test]
    fn dma_vram_copy_with_non_vram_code_writes_nothing() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.vram[0x1000] = 0xEE;
        vdp.write_control(0x8F02, 0);
        vdp.write_control(0x9304, 0);
        vdp.write_control(0x9400, 0);
        vdp.write_control(0x9500, 0);
        vdp.write_control(0x9610, 0);
        vdp.write_control(0x97C0, 0);
        // CD = 0x23 (CRAM write | DMA): first word CD1:0 = 11, second CD5:2 = 1000.
        vdp.write_control(0xC000, 0);
        vdp.write_control(0x0080, 0);

        assert!(vdp.cram.iter().all(|&c| c == 0));
        assert_eq!(vdp.vram[0x0000], 0);
        assert_eq!(vdp.command.address(), 8);
    }

    /// The V-interrupt-pending (VIP) latch: setting it exposes status bit 7;
    /// clearing it hides it again.
    #[test]
    fn vint_pending_latch_shows_in_status_bit_7() {
        let mut vdp = Vdp::new();
        assert!(!vdp.vint_pending());
        assert_eq!(vdp.read_status(0) & 0x0080, 0);

        vdp.set_vint_pending();
        assert!(vdp.vint_pending());
        assert_ne!(
            vdp.read_status(0) & 0x0080,
            0,
            "status bit 7 (V-interrupt pending) tracks the latched flag"
        );

        vdp.clear_vint_pending();
        assert!(!vdp.vint_pending());
        assert_eq!(vdp.read_status(0) & 0x0080, 0);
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
        let sat = SAT;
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
        assert_ne!(vdp.read_status(0) & 0x0040, 0, "overflow bit 6 reported");
        assert_eq!(
            vdp.read_status(0) & 0x0040,
            0,
            "overflow bit is read-to-clear (cleared on the first read)"
        );
    }

    #[test]
    fn sprite_collision_bit_sets_and_clears_on_read() {
        let mut vdp = Vdp::new();
        vdp.sprite_collision = true;
        assert_ne!(vdp.read_status(0) & 0x0020, 0, "collision bit 5 reported");
        assert_eq!(
            vdp.read_status(0) & 0x0020,
            0,
            "collision bit is read-to-clear (cleared on the first read)"
        );
    }

    /// The FIFO empties at the access slots of the active line; the CPU waits
    /// only when all four entries are taken.
    #[test]
    fn fifo_drains_at_the_access_slots() {
        const EMPTY: u16 = 0x0200;
        const FULL: u16 = 0x0100;
        let mut vdp = setup_vdp_for_rendering();
        vdp.write_control(0xC000, 0); // CRAM: one slot per word
        vdp.write_control(0x0000, 0);
        assert_eq!(vdp.status_bits(400) & (EMPTY | FULL), EMPTY);
        for _ in 0..4 {
            assert_eq!(vdp.write_data(0, 400), 0, "room in the FIFO");
        }
        // The slots after tick 400 are at 820, 948, 1076 and 1332.
        assert_eq!(vdp.status_bits(819) & (EMPTY | FULL), FULL);
        assert_eq!(vdp.status_bits(820) & (EMPTY | FULL), 0);
        assert_eq!(vdp.status_bits(1331) & (EMPTY | FULL), 0);
        assert_eq!(vdp.status_bits(1332) & (EMPTY | FULL), EMPTY);
        // A fifth word waits for the first slot: 420 ticks, 60 CPU cycles.
        assert_eq!(vdp.write_data(0, 400), 60);
        assert_eq!(vdp.take_pending_write_stall(), 60);
        // The entries stay queued across the line boundary.
        for _ in 0..4 {
            let _ = vdp.write_data(0, 3300);
        }
        let _ = vdp.take_pending_write_stall();
        vdp.begin_scanline(1);
        assert_eq!(vdp.status_bits(0) & (EMPTY | FULL), 0);
        assert_eq!(vdp.status_bits(1100) & (EMPTY | FULL), EMPTY);
    }

    /// A VRAM word takes two slots, and there is no limit while blanking.
    #[test]
    fn fifo_vram_words_take_two_slots_and_blanking_is_free() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.write_control(0x4000, 0);
        vdp.write_control(0x0000, 0);
        let _ = vdp.write_data(0, 400);
        assert_eq!(vdp.status_bits(947) & 0x0200, 0);
        assert_ne!(vdp.status_bits(948) & 0x0200, 0);

        for (on, line) in [(false, 10), (true, 230)] {
            let mut vdp = setup_vdp_for_rendering();
            vdp.write_control(0x4000, 0);
            vdp.write_control(0x0000, 0);
            vdp.registers[1] = if on { 0x54 } else { 0x14 };
            vdp.begin_scanline(line);
            for _ in 0..20 {
                assert_eq!(vdp.write_data(0, 400), 0);
            }
            assert_ne!(vdp.status_bits(400) & 0x0200, 0);
        }
    }

    /// Writes later in one instruction see the time earlier ones waited.
    #[test]
    fn fifo_waits_add_up_within_an_instruction() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.write_control(0xC000, 0);
        vdp.write_control(0x0000, 0);
        for _ in 0..4 {
            let _ = vdp.write_data(0, 400);
        }
        // Slots 820 and 948: the sixth word waits only from the fifth's slot.
        assert_eq!(vdp.write_data(0, 400), 60);
        assert_eq!(vdp.write_data(0, 400), (948_u32 - 820).div_ceil(7));
    }

    #[test]
    fn unused_read_bits_come_from_the_fifo() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.write_control(0x4000, 0);
        vdp.write_control(0x0000, 0);
        for w in [0xFFFF, 0, 0, 0] {
            let _ = vdp.write_data(w, 0);
        }
        command(&mut vdp, 0x0000, 0x0020); // CRAM read
        assert_eq!(vdp.read_data(), 0xF111);
        command(&mut vdp, 0x0000, 0x0010); // VSRAM read
        assert_eq!(vdp.read_data(), 0xF800);
        command(&mut vdp, 0x0010, 0x0030); // 8-bit VRAM read
        assert_eq!(vdp.read_data(), 0xFF00);
    }

    #[test]
    fn hv_counter_latches_while_register_0_bit_1_is_set() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.begin_scanline(0x30);
        vdp.write_control(0x8006, 1700);
        let latched = vdp.read_hv_counter(1700);
        assert_eq!(latched >> 8, 0x30);
        vdp.begin_scanline(0x50);
        assert_eq!(vdp.read_hv_counter(300), latched);
        // The latch is part of a save state.
        let mut restored = Vdp::new();
        restored.restore(&vdp.snapshot());
        assert_eq!(restored.read_hv_counter(0), latched);
        vdp.write_control(0x8004, 0);
        assert_eq!(vdp.read_hv_counter(300) >> 8, 0x50);
    }

    #[test]
    fn registers_past_10_need_mode_5() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8104, 0);
        vdp.write_control(0x8C81, 0);
        vdp.write_control(0x8100, 0);
        vdp.write_control(0x8C00, 0);
        vdp.write_control(0x8A12, 0);
        assert_eq!(vdp.registers[0x0C], 0x81, "ignored without mode 5");
        assert_eq!(vdp.registers[0x0A], 0x12);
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
        assert_ne!(vdp.read_status(0) & 0x0040, 0, "overflow visible in status");
    }

    #[test]
    fn exceeding_dot_budget_does_not_set_overflow() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.cram[1] = 0x000E;
        write_tile_pattern(&mut vdp, 1, &[[1u8; 8]; 8]);

        // Eleven 4-cell-wide sprites (h_size field 3 -> 4 tiles = 32 px) on line
        // 0: 11 * 32 = 352 px > the 320-px H40 dot budget, while 11 sprites stays
        // under the 20/line COUNT limit. Only the count sets the flag.
        let attr = 0x0001;
        for slot in 0..11usize {
            let link = if slot == 10 { 0 } else { (slot + 1) as u8 };
            write_sprite_entry(&mut vdp, slot, 0x0080, 0, 3, link, attr, 128);
        }

        vdp.render_scanline(0);
        assert!(
            !vdp.sprite_overflow,
            "the sprite dot budget must not latch overflow"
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
        assert_ne!(
            vdp.read_status(0) & 0x0020,
            0,
            "collision visible in status"
        );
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
        vdp.write_control(first, 0);
        vdp.write_control(second, 0);
    }

    #[test]
    fn status_read_clears_pending_first_word() {
        let mut vdp = Vdp::new();
        vdp.registers[1] = 0x04; // mode 5
        vdp.write_control(0x4000, 0); // first word only
        let _ = vdp.read_status(0);
        // Taken as a register write, not as the second word.
        vdp.write_control(0x8F02, 0);
        assert_eq!(vdp.registers[0x0F], 0x02);
        assert_eq!(vdp.auto_increment, 2);
    }

    #[test]
    fn register_write_after_command_stops_data_writes() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8104, 0); // mode 5
        vdp.write_control(0x8F02, 0);
        command(&mut vdp, 0x4000, 0x0000); // VRAM write @ 0
        vdp.write_control(0x8F02, 0); // CD1-CD0 become 10: no target
        let _ = vdp.write_data(0xABCD, 0);
        assert_eq!(&vdp.vram[0..2], &[0, 0]);
    }

    #[test]
    fn cram_and_vsram_addresses_wrap() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8104, 0); // mode 5
        vdp.write_control(0x8F02, 0);
        command(&mut vdp, 0xC080, 0x0000); // CRAM write @ 0x80 -> entry 0
        let _ = vdp.write_data(0x0EEE, 0);
        assert_eq!(vdp.cram[0], 0x0EEE);

        command(&mut vdp, 0x4002, 0x0010); // VSRAM write @ 2
        let _ = vdp.write_data(0x0123, 0);
        command(&mut vdp, 0x4082, 0x0010); // VSRAM write @ 0x82 -> entry 1
        let _ = vdp.write_data(0x0456, 0);
        assert_eq!(vdp.vsram[1], 0x0456);
        command(&mut vdp, 0x4000, 0x0010);
        let _ = vdp.write_data(0x0077, 0);
        command(&mut vdp, 0x0050, 0x0010); // VSRAM read @ 0x50: past the end -> entry 0
        assert_eq!(vdp.read_data() & 0x07FF, 0x0077);
        command(&mut vdp, 0x0080, 0x0020); // CRAM read @ 0x80 -> entry 0
        assert_eq!(vdp.read_data() & 0x0EEE, 0x0EEE);
    }

    #[test]
    fn odd_vram_address_swaps_bytes_into_aligned_word() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8104, 0); // mode 5
        vdp.write_control(0x8F02, 0);
        command(&mut vdp, 0x4001, 0x0000); // VRAM write @ 1
        let _ = vdp.write_data(0x1234, 0);
        assert_eq!(&vdp.vram[0..3], &[0x34, 0x12, 0x00]);
        command(&mut vdp, 0x7FFF, 0x0003); // VRAM write @ 0xFFFF -> word 0xFFFE
        let _ = vdp.write_data(0xBEEF, 0);
        assert_eq!(&vdp.vram[0xFFFE..], &[0xEF, 0xBE]);
        command(&mut vdp, 0x3FFF, 0x0003); // VRAM read @ 0xFFFF -> word 0xFFFE
        assert_eq!(vdp.read_data(), 0xEFBE);
        command(&mut vdp, 0x0000, 0x0030); // 8-bit VRAM read @ 0 -> byte 1
        assert_eq!(vdp.read_data() & 0x00FF, 0x0012);
    }

    #[test]
    fn snapshot_mid_command_round_trips() {
        let mut vdp = Vdp::new();
        vdp.write_control(0x8104, 0); // mode 5
        vdp.write_control(0x8F02, 0);
        command(&mut vdp, 0x4000, 0x0002); // VRAM write @ 0x8000
        vdp.write_control(0x4010, 0); // first word of the next command
        let snap = vdp.snapshot();
        assert!(matches!(snap.control_state, ControlState::PendingSecond(_)));
        let mut restored = Vdp::new();
        restored.restore(&snap);
        assert_eq!(restored.command, vdp.command);
        restored.write_control(0x0000, 0); // second word: A15-A14 = 0
        let _ = restored.write_data(0x5566, 0);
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
        restored.write_control(0x0001, 0); // VRAM write, A15-A14 = 01
        let _ = restored.write_data(0x7788, 0);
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
        vdp.write_control(0x8100 | 0x4C, 0); // V30 on during VBlank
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
        vdp.write_control(0x8100 | 0x44, 0); // back to V28 at line 0
        for line in 1..=230 {
            vdp.begin_scanline(line);
        }
        // Line 230 is still active display in this V30 frame.
        vdp.draw_scanline(230);
        assert!(vdp.line.is_open());
        assert_eq!(vdp.h_interrupt_counter, 0xFF - 230);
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
                        vdp.write_control(0x8100 | if v30 { 0x4C } else { 0x44 }, 0);
                    }
                }
                vdp.begin_scanline(line);
                proptest::prop_assert_eq!(vdp.frame_height(), latched);
                proptest::prop_assert_eq!(vdp.framebuffer_height(), latched as usize);
                let in_active = line < latched;
                vdp.draw_scanline(line);
                proptest::prop_assert_eq!(vdp.line.is_open(), in_active);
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
        vdp.write_control(0x9300 | u16::from(len_lo), 0);
        vdp.write_control(0x9400 | u16::from(len_hi), 0);
        vdp.write_control(0x9500 | u16::from(src_lo), 0);
        vdp.write_control(0x9600 | u16::from(src_hi), 0);
        vdp.write_control(0x9700 | u16::from(reg17 & 0x7F), 0);
        let code = target | 0x20;
        vdp.write_control((u16::from(code & 0x03) << 14) | (addr & 0x3FFF), 0);
        vdp.write_control((u16::from(code & 0x3C) << 2) | (addr >> 14), 0);
        assert!(vdp.dma_pending, "DMA must be armed");
    }

    #[test]
    fn dma_68k_zero_length_moves_64k_words() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.write_control(0x8F00, 0); // increment 0: every word to CRAM 0
        start_68k_dma(&mut vdp, 0x03, 0, 0, 0, 0);
        let mut reads = 0u32;
        while vdp.dma_pending() {
            vdp.run_dma(0, &mut |_| {
                reads += 1;
                reads as u16
            });
        }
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
        vdp.run_dma(0, &mut |a| {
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
        vdp.write_control(0x8F00 | u16::from(inc), 0);
        vdp.write_control(0x9300 | u16::from(len_lo), 0);
        vdp.write_control(0x9400 | u16::from(len_hi), 0);
        vdp.write_control(0x9780, 0);
        let code = target | 0x20;
        vdp.write_control((u16::from(code & 0x03) << 14) | (addr & 0x3FFF), 0);
        vdp.write_control((u16::from(code & 0x3C) << 2) | (addr >> 14), 0);
        assert!(vdp.dma_fill_pending);
    }

    #[test]
    fn dma_fill_zero_length_fills_64k_bytes() {
        let mut vdp = setup_vdp_for_rendering();
        arm_fill(&mut vdp, 0x01, 0, 0, 1);
        vdp.write_data(0xA5_3C, 0);
        finish_dma(&mut vdp);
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
        vdp.write_data(0x7711, 0);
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
            vdp.write_control(0x8F02, 0);
            let code = target;
            vdp.write_control((u16::from(code & 0x03) << 14) | 0x40, 0);
            vdp.write_control(u16::from(code & 0x3C) << 2, 0);
            for w in [0x0246, 0x0ACE, 0x0123] {
                let _ = vdp.write_data(w, 0);
            }
            arm_fill(&mut vdp, target, 0x00, 3, 2);
            vdp.write_data(0x0FFF, 0);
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
        let _ = vdp.write_data(0xFFFF, 0);
        assert!(vdp.vram.iter().all(|&b| b == 0));
        assert!(vdp.cram.iter().all(|&c| c == 0));
        assert_eq!(vdp.command.address(), 0x0010 + 2 + 5 * 2);
    }

    /// GPGX copies whenever CD4 is set; CD3-CD0 are ignored.
    #[test]
    fn dma_vram_copy_ignores_cd3_to_cd0() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.vram[0x0201] = 0x42;
        vdp.write_control(0x8F01, 0);
        vdp.write_control(0x9301, 0);
        vdp.write_control(0x9400, 0);
        vdp.write_control(0x9500, 0);
        vdp.write_control(0x9602, 0);
        vdp.write_control(0x97C0, 0);
        // CD = 0x31: CD5 (DMA), CD4 (copy) and CD0.
        vdp.write_control(0x4000 | 0x0600, 0);
        vdp.write_control(0x00C0, 0);
        assert_eq!(vdp.vram[0x0601], 0x42);
    }

    #[test]
    fn fifo_words_survive_snapshot() {
        let mut vdp = setup_vdp_for_rendering();
        vdp.write_control(0x4000, 0);
        vdp.write_control(0x0000, 0);
        for w in [1, 2, 3, 4, 5] {
            let _ = vdp.write_data(w, 0);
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
}
