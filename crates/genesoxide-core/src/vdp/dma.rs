//! Running a DMA transfer, line by line.
//!
//! A transfer moves as many units as the access slots of the line allow (see
//! [`vdp_dma::slots_per_line`]) and continues on the next line. Its data moves
//! at the start of each part, and the VDP is busy until the part's last slot.
//!
//! A transfer from the 68000 bus takes that bus: the CPU stands still
//! ([`Vdp::dma_busy_cpu_cycles`]). A fill or copy works inside the VDP, so
//! the CPU runs on and can watch the DMA-busy status bit.

use serde::{Deserialize, Serialize};

use super::{AccessType, Vdp};
use crate::scheduler::MASTER_PER_CPU;
use crate::vdp_command::{self, DmaKind};
use crate::vdp_dma::{self, SlotUse};
use crate::vdp_timing::LINE_TICKS;

/// Which transfer is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DmaMode {
    /// 68K to VRAM/CRAM/VSRAM transfer.
    #[default]
    MemoryToVram,
    /// VRAM fill.
    Fill,
    /// VRAM to VRAM copy.
    Copy,
}

/// The transfer in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DmaState {
    mode: DmaMode,
    /// Units left: words for a 68000 transfer, bytes otherwise.
    remaining: u32,
    /// Source: 68000 byte address, or VRAM byte address of a copy.
    source: u32,
    /// When the last part ends, in ticks from the start of the current line.
    end: i32,
    /// A control word the CPU wrote right after the one that started a 68000
    /// transfer (the second half of a long write). It takes effect when the
    /// transfer ends.
    held_control: Option<u16>,
}

impl DmaState {
    pub(super) const fn new() -> Self {
        Self {
            mode: DmaMode::MemoryToVram,
            remaining: 0,
            source: 0,
            end: 0,
            held_control: None,
        }
    }
}

impl Vdp {
    /// Starts the transfer a second command word asked for, `at` ticks into
    /// the line.
    pub(super) fn start_dma(&mut self, kind: DmaKind, at: i32) {
        match kind {
            // The core supplies the data after the instruction (`run_dma`).
            DmaKind::Memory => {
                self.begin_transfer(DmaMode::MemoryToVram);
                self.dma.source = vdp_dma::source_68k(
                    self.registers[0x15],
                    self.registers[0x16],
                    self.registers[0x17],
                );
                self.dma_pending = true;
            }
            // Runs after the next data-port write.
            DmaKind::Fill => self.dma_fill_pending = true,
            DmaKind::Copy => {
                self.begin_transfer(DmaMode::Copy);
                self.dma.source = u32::from(u16::from_le_bytes([
                    self.registers[0x15],
                    self.registers[0x16],
                ]));
                self.run_internal_dma(at);
            }
        }
    }

    const fn begin_transfer(&mut self, mode: DmaMode) {
        self.dma.mode = mode;
        self.dma.remaining = vdp_dma::length(self.registers[0x13], self.registers[0x14]);
        self.dma.end = 0;
    }

    /// Starts a pending fill after the data-port write that triggers it.
    pub(super) fn start_fill(&mut self, at: i32) {
        self.dma_fill_pending = false;
        self.begin_transfer(DmaMode::Fill);
        // The triggering write uses two slots first.
        self.run_internal_dma(at + 2 * (LINE_TICKS / self.dma_slots()));
    }

    /// Units per line of the current transfer.
    const fn dma_slots(&self) -> i32 {
        let blank = self.in_vblank || !self.display_enabled();
        let slot_use = match self.dma.mode {
            DmaMode::MemoryToVram if self.command.code() & 0x06 != 0 => {
                SlotUse::MemoryToColorOrScroll
            }
            DmaMode::MemoryToVram => SlotUse::MemoryToVram,
            DmaMode::Fill => SlotUse::Fill,
            DmaMode::Copy => SlotUse::Copy,
        };
        vdp_dma::slots_per_line(self.is_h40(), blank, slot_use)
    }

    /// Takes the part of the transfer that fits in this line from `at` on.
    /// Returns its units, and records when it ends.
    const fn next_part(&mut self, at: i32) -> u32 {
        let (units, ticks) =
            vdp_dma::line_part(self.dma.remaining, LINE_TICKS - at, self.dma_slots());
        self.dma.remaining -= units;
        self.dma.end = at + ticks;
        units
    }

    /// Runs the part of a fill or copy that fits in this line.
    fn run_internal_dma(&mut self, at: i32) {
        let units = self.next_part(at);
        if matches!(self.dma.mode, DmaMode::Copy) {
            self.copy(units);
        } else {
            self.fill(units);
        }
        if self.dma.remaining == 0 {
            self.finish_dma();
        }
    }

    /// Moves DMA time into the line that starts now and continues a fill or
    /// copy. A 68000 transfer stays pending for [`Vdp::run_dma`].
    pub(super) fn dma_new_line(&mut self) {
        self.dma.end = self.dma.end.saturating_sub(LINE_TICKS).max(-LINE_TICKS);
        if self.dma.remaining > 0 && !matches!(self.dma.mode, DmaMode::MemoryToVram) {
            self.run_internal_dma(self.dma.end.max(0));
        }
    }

    /// Whether a 68000 transfer has data to fetch: one was just started, or
    /// one continues from the line before.
    #[must_use]
    pub const fn dma_pending(&self) -> bool {
        self.dma_pending
    }

    /// Runs the part of a pending 68000 transfer that fits in this line, from
    /// `at` ticks into it. `read_word` reads a word of 68000 address space.
    ///
    /// The source is the byte address from registers 0x15-0x17 and advances
    /// inside its 128 KB window. While [`Vdp::dma_pending`] stays true, call
    /// again at the start of the next line.
    pub fn run_dma(&mut self, at: u32, read_word: &mut dyn FnMut(u32) -> u16) {
        if !self.dma_pending {
            return;
        }
        let at = at as i32;
        let units = self.next_part(at);
        let end = self.dma.end;
        // The 68000 stands still until the part ends. Cycles it still owes from
        // the line before stay owed.
        self.dma_busy_cpu_cycles += ((end - at) as u32).div_ceil(MASTER_PER_CPU as u32);
        let window = self.registers[0x17];
        for _ in 0..units {
            let word = read_word(self.dma.source);
            // Colours and scroll values that arrive before the picture starts
            // show on this line, later ones from the beam position on.
            self.bus_write(word, end);
            self.command.advance(self.auto_increment);
            self.dma.source = vdp_dma::next_source_68k(self.dma.source, window);
        }
        if self.dma.remaining == 0 {
            self.dma_pending = false;
            self.finish_dma();
            if let Some(word) = self.dma.held_control.take() {
                self.write_control(word, end as u32);
            }
        }
    }

    /// Keeps a control word written while a 68000 transfer waits for the bus.
    pub(super) const fn hold_control(&mut self, value: u16) {
        self.dma.held_control = Some(value);
    }

    /// The DMA-busy status bit at `at` ticks into the line: a fill or copy is
    /// waiting or running. (During a 68000 transfer the CPU cannot look.)
    pub(super) const fn dma_busy_at(&self, at: i32) -> bool {
        self.dma_fill_pending
            || (!matches!(self.dma.mode, DmaMode::MemoryToVram)
                && (self.dma.remaining > 0 || at < self.dma.end))
    }

    /// CPU cycles for which a transfer still keeps the 68000 off its bus.
    /// Always 0 for a fill or copy.
    #[must_use]
    pub const fn dma_busy_cpu_cycles(&self) -> u32 {
        self.dma_busy_cpu_cycles
    }

    /// Counts `cycles` CPU cycles off [`Vdp::dma_busy_cpu_cycles`]. Called by
    /// the core while it holds the 68000.
    pub const fn advance_dma_busy(&mut self, cycles: u32) {
        self.dma_busy_cpu_cycles = self.dma_busy_cpu_cycles.saturating_sub(cycles);
    }

    /// Leaves the DMA registers as the hardware does at the end of any
    /// transfer: 0x15/0x16 advanced by the length register value, 0x17
    /// untouched, and the length registers 0x13/0x14 at 0.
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

    /// Fills `units` steps at the command address:
    ///
    /// - VRAM: the high byte of the newest FIFO word, to the other byte of each
    ///   address (`addr ^ 1`);
    /// - CRAM / VSRAM: the *oldest* FIFO word, a hardware quirk;
    /// - anything else writes nothing, but the address still advances.
    fn fill(&mut self, units: u32) {
        let newest = self.fifo_words[usize::from((self.fifo_index + 3) & 3)];
        let oldest = self.fifo_words[usize::from(self.fifo_index)];
        let end = self.dma.end;
        let access = self.command.access();
        for _ in 0..units {
            let addr = self.command.address();
            match access {
                Some(AccessType::VramWrite) => {
                    self.vram_write_byte(addr ^ 1, (newest >> 8) as u8);
                }
                Some(AccessType::CramWrite) => {
                    self.cram_write(vdp_command::cram_index(addr), oldest, end);
                }
                Some(AccessType::VsramWrite) => {
                    if let Some(index) = vdp_command::vsram_write_index(addr) {
                        self.vsram_write(index, oldest, end);
                    }
                }
                _ => {}
            }
            self.command.advance(self.auto_increment);
        }
    }

    /// Copies `units` bytes inside VRAM, one at a time, so an overlapping
    /// forward copy repeats data. Byte `source ^ 1` goes to `addr ^ 1`.
    /// Needs CD4 set (CD3-CD0 do not matter); without it nothing is written,
    /// but both addresses still advance.
    fn copy(&mut self, units: u32) {
        let copies = self.command.code() & 0x10 != 0;
        let mut source = self.dma.source as u16;
        for _ in 0..units {
            if copies {
                let byte = self.vram[vdp_dma::vram_byte(source)];
                self.vram_write_byte(self.command.address() ^ 1, byte);
            }
            source = source.wrapping_add(1);
            self.command.advance(self.auto_increment);
        }
        self.dma.source = u32::from(source);
    }
}
