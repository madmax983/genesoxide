# ADR 0021: One line model for VDP rendering, FIFO, DMA and status

- Status: Accepted
- Date: 2026-12-22
- Amends: ADR 0007 (DMA timing), ADR 0015 (plane rendering), ADR 0019 (when an
  H-interrupt handler's writes show)

## Context

The July audit compared single VDP features with Genesis Plus GX (GPGX, commit
`6f6d34f4`). A fresh side-by-side reading of its `vdp_ctrl.c`, `vdp_render.c`
and `system.c` found 18 more differences. Most had one of two causes:

- **The line had no beginning.** The 68000 ran a whole line, then the line was
  drawn. Mid-line writes were recorded and replayed, H-blank was "the whole
  line", the FIFO drained at an average rate, and DMA took a rounded-up number
  of lines. A game that changes colours, scroll or sprites from an H-interrupt,
  or streams data by DMA during the picture, saw the wrong line or timing.
- **Sprites and planes were mixed in one pass.** Priority, shadow/highlight,
  masking and the pixel limit were decided per pixel against whatever had been
  drawn so far. The hardware resolves sprites among themselves first.

## Decision

### The line (`vdp_timing.rs`, `verus/vdp_timing.rs`)

A line is 3420 master ticks and starts where the V counter steps. Horizontal
blanking comes first, the picture last.

```mermaid
sequenceDiagram
    participant C as Core
    participant V as VDP
    participant M as 68000
    C->>V: begin_scanline (FIFO and DMA time, V-blank flag)
    C->>V: continue a 68000 DMA from the line before
    C->>V: draw_scanline (whole line, sprites found one line ahead)
    C->>V: clock_h_interrupt
    M->>V: writes at tick <= 860 change the whole line
    M->>V: later writes change it from the beam position on
    C->>V: finish_scanline_to (convert once, hand to the sink)
```

1. **A line is drawn at its start and corrected by later writes.** A write up to
   tick 860 redraws it, a later one from pixel `(tick - 860) / 8 + 16` (H40; 10
   ticks per pixel in H32). An H-interrupt handler therefore has about 120 CPU
   cycles to change the line its interrupt belongs to.
2. H-scroll and whole-screen V-scroll are latched when the line is drawn.
3. The H-blank and V-blank flags, the HV counter and the FIFO flags are read at
   the tick of the access. The V-blank bit also reads 1 while the display is
   off. Register 0 bit 1 freezes the HV counter.
4. **The FIFO has real slot times**: 16 or 18 access slots in a picture line. A
   VRAM word takes two. There is no limit in V-blank or with the display off.

### DMA (`vdp/dma.rs`, `vdp_dma.rs`, `verus/vdp_dma.rs`)

5. A transfer moves as many units as the line's slots allow and continues on
   the next line. Only a 68000 transfer stops the CPU. The busy bit is set for a
   fill or copy, and the second half of a long control write waits for a 68000
   transfer to end.
6. A 68000 transfer can read cartridge SRAM.

### Layers (`vdp_layers.rs`, `verus/vdp_layers.rs`)

7. The first opaque sprite in link order wins whatever its priority. Only that
   pixel is compared with the planes.
8. In shadow/highlight mode the brightness comes from any plane tile's priority
   bit, even where the tile is transparent. See `docs/shadow-highlight.md`.

### Sprites (`vdp_sprite.rs`, `verus/vdp_sprite.rs`)

9. Y, size and link come from the VDP's internal table copy, which moving the
   table (register 5) does not reload. Sprites are found one line ahead.
10. The sprite that reaches the pixel limit is cut to whole cells. Masked
    sprites use the limit too. An X = 0 sprite masks only after a sprite with
    X > 0, or after a line that ran out. The overflow flag is for the sprite
    count only. A link past the table ends the walk.
11. Turning the display on late in H-blank (ticks 361-860) leaves time for 128
    sprite pixels only.

### Planes and window (`vdp_plane.rs`, `verus/vdp_plane.rs`)

12. The window covers what *either* split selects.
13. A nametable is at most 8 KB and wraps inside it. The prohibited size and
    H-scroll codes behave as on hardware.
14. 2-cell V-scroll columns move with the fine H-scroll, and the partial left
    column has its own rule.

### Registers and memory

15. Only register 0x0C bit 0 selects H40, and the window and sprite tables then
    ignore their lowest address bit.
16. Registers above 0x0A need the Mode 5 bit (register 1 bit 2). With register 0
    bit 2 clear, only the lowest bit of each colour level counts.
17. The unused bits of CRAM, VSRAM and 8-bit VRAM reads come from the FIFO.

## Differences from GPGX kept on purpose

- Both interlace fields are woven into one frame (ADR 0006).
- NTSC with 240 lines selected still shows 224. A width change takes effect at
  line 0 of the next frame. GPGX accepts one until line 2.
- Display enable, registers 2-4, CRAM, the backdrop and 2-cell V-scroll split
  the line at the beam. GPGX applies some of these to whole lines.
- Status reads are not shifted by the length of the reading instruction.
- After a line with the display off, sprites are looked up afresh. GPGX can show
  a stale list.
- A 68000 transfer from the Z80 or I/O area reads 0.
- **Mode 4 is not rendered.** No Genesis game uses it, only Master System
  software. It would need a second renderer and a mapper.

## Verification

- Verus proves the bounds and rules in the four new specs and the DMA split. Two
  examples: a FIFO entry always leaves on the first slot after it reaches the
  head, and a line's sprites never draw more pixels than its budget.
- `line_matches_the_per_dot_model` draws random registers, scroll values,
  nametables and sprites and compares each line with a second, slow renderer
  written from the rules above, one dot at a time. Each difference in the
  Context also has its own regression test in `vdp/line_tests.rs`.
- The comparison with GPGX is by reading its source. Its code was not run
  against ours.

## Consequences

- `scene` costs 14.53M host instructions per frame instead of 14.88M, still
  without allocating: the recording of mid-line writes is gone.
- `midline_backdrop_split` and `midline_cram_swap` moved by a few pixels, and
  `hint_raster_bands` by one line (rule 1). `midline_vscroll_split` tested a
  split the hardware does not make and became `vscroll_per_line` (rule 2).
- The snapshot gains the FIFO slot times, the DMA state, the sprite table copy,
  the next line's sprites and the HV latch, all with `#[serde(default)]`. The
  save format stays at 2, and an older save rebuilds the sprite copy from VRAM.
- Test ROMs must set the Mode 5 bit, as games do.
- The firmware's reference checksums (ADR 0018) changed.
