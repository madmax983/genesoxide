# ADR 0007: DMA engine details, per-frame active height and region audio clocks follow Genesis Plus GX

- **Status:** Accepted (2026-12-09)
- **Context:** parity audit items REG-2 and REG-3, and the DMA details PR #31
  left out (`docs/parity-audit-2026-07.md`, finding F30 "Not changed").

## Context

Three small divergences from Genesis Plus GX (GPGX) remained:

- **REG-2, active height.** The framebuffer width was latched at line 0, but
  the active height (224 V28 / 240 PAL V30) was read live from register
  0x01 bit 3 by the render loop, the H-interrupt counter, the window plane and
  `framebuffer_height`, while the core latched its own copy for the VBlank
  line. A V30 toggle mid-frame therefore split the frame: a PAL frame switched
  to V30 during VBlank reported 240 rows, 16 of them never rendered, and the
  H-interrupt counter treated VBlank lines as active. GPGX defers the change
  to the next frame (`bitmap.viewport.changed |= 2` in `vdp_reg_w`, applied in
  `system_frame_gen`).
- **REG-3, audio clocks.** The YM native rate used by the output filters was
  derived from the NTSC master clock in every region, so a PAL console's
  filter cutoffs, side/pan decay times and key-on delays were ~0.9% off.
- **DMA engine.** The 68000 DMA moved nothing for length 0, let its source run
  past the 128 KB window, and rewrote register 0x17. Fills wrote `addr`
  instead of `addr ^ 1`, wrote `length - 1` bytes after the data word, wrote
  VRAM whatever the target code, and left the source registers alone. Copies
  used `addr`/`source` instead of `^ 1` and required CD3-CD1 clear.

## Decision

1. **Latch the active height per frame.** `Vdp::frame_height` is taken in
   `begin_scanline(0)` (before line 0's CPU time, where GPGX applies the
   deferred change) and is the only height the VDP and core use for the frame
   in progress. `Vdp::active_height` stays the register-selected value. Like
   `frame_width`, it is a derived cache, recomputed on restore.
2. **Derive every audio rate from the region's master clock.**
   `AudioOutputConfig::spec_for_region` builds the pipeline for a console. For
   NTSC it is exactly `spec_for_rates` at the NTSC YM rate (so NTSC output is
   bit-identical); for PAL the Legacy filter uses the PAL YM rate, the Model 1
   VA2 fixed coefficients are re-derived to keep their 3.39 kHz analog cutoff,
   and key-on delays use the PAL clock. `spec_for_rates` keeps its meaning for
   the VGM player, which supplies its own chip clocks.
3. **Model the DMA engine as GPGX does** (`vdp_dma_update`, `vdp_dma_68k_*`,
   `vdp_dma_fill`, `vdp_dma_copy`), with the arithmetic in `vdp_dma.rs` and
   proved in `verus/vdp_dma.rs`:
   - length 0 means 0x10000 units for every DMA type;
   - the 68000 source steps inside the 128 KB window of register 0x17;
   - at the end registers 0x15/0x16 hold start + length register value
     (mod 0x10000) for every type, register 0x17 is untouched, 0x13/0x14 = 0;
   - a fill first writes its data word normally, then `length` bytes; VRAM
     fills write the word's high byte at `addr ^ 1`; CRAM/VSRAM fills write
     the oldest of the last four bus words (the FIFO entry GPGX reads); other
     codes only advance the address;
   - a copy moves byte `source ^ 1` to `addr ^ 1` whenever CD4 is set.
4. **Keep the FIFO's data.** The last four bus words and the write index are
   VDP state (`VdpSnapshot::fifo_words` / `fifo_index`, defaulting to zero in
   older save states) and are carried by the rewind delta encoder.

## Consequences

- Video and audio goldens are unchanged: they run NTSC, and no golden ROM
  depends on the changed DMA corner cases.
- A V28/V30 switch now always takes effect at the next frame, even when
  written during active display. GPGX behaves the same.
- Still not modeled: the FIFO's contribution to the unused bits of CRAM/VSRAM
  reads, DMA from the Z80/I/O area (GPGX `vdp_dma_68k_io`), and data landing
  over time rather than in one shot (only the busy window is timed).
- The ADR 0006 leftover is closed too: in PAL V30 the V counter now runs to
  0x10A before jumping to 0x1D2 (GPGX `vc_table`), instead of using the V28
  jump after 0x102. Like GPGX it follows register 0x01 at once.
