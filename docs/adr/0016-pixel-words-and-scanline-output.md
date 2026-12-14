# ADR 0016: Pixel words and RGB565 scanline output

- Status: Accepted
- Date: 2026-12-14

## Context

The VDP composited every line as 4-byte RGBA and wrote it into a framebuffer
sized for the largest frame (320 x 480 x 4 = 600 KB, interlace mode 2). That
suits the desktop and the golden tests, but not the ESP32-S3 (ADR 0014): the
buffer alone is larger than the chip's internal SRAM, the display wants RGB565
lines (640 bytes each), and converting to RGBA first and then to RGB565 would
spend time on a format nobody reads. ADR 0014 listed this as follow-up 3, and
the December profile (`docs/perf/2026-12-profile.md`) put it first among the
rendering changes: compose in a compact form and convert once at output.

The renderer had two constraints. A CRAM write in the middle of a line must
change only the pixels to its right (the span path, ADR 0007), so a line
cannot hold bare CRAM indices and convert with end-of-line CRAM. And the
RGBA output must not change by a single byte, because the golden frames and
the 240p Test Suite images depend on it.

## Decision

1. **Pixel words** (`vdp_color.rs`). Every compositing buffer holds one
   16-bit `Pixel` per dot: the colour's three 3-bit levels in bits 8-0
   (red, green, blue) and the shadow/highlight intensity in bits 10-9
   (normal 0, shadow 1, highlight 2). The renderer converts the 64 CRAM
   entries to pixel words once per span (the same place it used to build an
   RGBA palette), so mid-line CRAM writes behave as before. The word is its
   own index into two 2048-entry tables (RGBA, 8 KB; RGB565, 4 KB) built at
   compile time from `rgba_of` / `rgb565_of`, so output costs one load per
   pixel. The levels are the old conversion (`l * 36 + l / 2`, shadow = half,
   highlight = 128 + half); tests check every table entry against it.

2. **Shadow/highlight as a rule, not a table.** The old `(base, op)` match is
   now `apply_operator`: a highlight operator is one saturating step
   brighter, a shadow operator one step darker. A test checks it against the
   old table for every input.

3. **Scanline sink.** `GenesisCore::step_frame_to(&mut sink)` runs a frame
   like `StepFrame` and hands each output row to a `ScanlineSink` as it is
   drawn (two rows per line in interlace mode 2). The trait is generic
   (static dispatch, no trait objects); any `FnMut(&Scanline)` is a sink.
   A `Scanline` exposes its row, width and pixel words, and writes itself as
   RGB565 or RGBA into a caller's buffer, so a device can fill its display's
   DMA line buffers directly. `StepFrame` is `step_frame_to(&mut
   NoScanlines)`.

4. **Optional framebuffer.** `Command::SetRgbaFramebuffer(false)` frees the
   RGBA framebuffer and skips the conversion; `framebuffer_rgba()` is then
   empty. It is on by default, so the desktop, goldens and every existing
   caller are unchanged. The framebuffer is now a heap `Vec` rather than a
   boxed array, so creating a `Vdp` never builds 600 KB on the stack.

5. **CRAM invariant on load.** `Vdp::restore` masks CRAM to `0BBB0GGG0RRR`
   as every CRAM write already does, so no snapshot can carry bits the
   renderer does not expect.

6. **Proof** (`verus/vdp_color.rs`): the pixel word round-trips its colour
   and intensity and every valid word is its own table index; the levels are
   strictly increasing, shadow is below 128 and highlight at least 128;
   RGB565 holds exactly the top 5/6/5 bits of the RGBA channels; the
   operator rule is the saturating step. Unit tests and proptests check the
   same properties on the runtime code.

```mermaid
flowchart LR
    CRAM[CRAM 64 words] -- per span --> PAL[palette: 64 pixel words]
    PAL --> LINE[line buffer: 320 x u16<br/>planes, sprites, S/H intensity]
    LINE -- rgba table --> FB[(RGBA framebuffer<br/>optional)]
    LINE -- Scanline --> SINK[ScanlineSink]
    SINK -- write_rgb565 --> LCD[device line buffer]
```

## Consequences

- On the device, a frame needs no framebuffer at all: the core's line buffer
  is 640 bytes and the sink converts straight into the display's buffer.
  `tests/frame_allocations.rs` checks that this configuration allocates
  nothing per frame, like the default one.
- On x86 the `scene` workload is unchanged within noise (15.40M to 15.37M
  instructions per frame; rendering about 1% cheaper). The gain is memory and
  the RGB565 path, not desktop speed. Making the frame loop generic changed
  its inlining, so `sync_z80_to` is now `#[inline(always)]` (without it the
  frame cost about 1% more).
- `Vdp::background_color()` is no longer `const` (it reads the RGBA table).
- `vdp/render_frame_rgb565` in `hot_paths` benchmarks the device path.
- Rendering still composites planes and sprites through the 320-entry line
  buffers; skipping fully covered or transparent planes (perf plan step 1)
  remains open.
