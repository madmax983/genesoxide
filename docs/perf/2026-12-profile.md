# Core profile, December 2026: hotspots, allocations, and the first fixes

Tooling and method: ADR 0015. Reproduce with `cargo xtask profile` (needs
valgrind) and `cargo bench -p genesoxide-test-harness --bench hot_paths`.
All numbers are per emulated NTSC frame, release build, rewind off, after 60
warm-up frames, measured over 60 frames. "Before" is trunk with PR 40 (no_std
core) merged; "after" is this change.

## Workloads

| Workload | What it exercises |
|----------|-------------------|
| `blank` | 1 KB of zeros: `ori.b #0,d0` forever, display off. Frame bookkeeping, idle VDP lines, audio mixing. |
| `midline` | Backdrop register rewritten in a tight loop: every active line takes the mid-line span path. |
| `scene` | Game-like: two full scroll planes (mixed palettes, priorities, flips), 80 sprites DMA'd from work RAM each V-blank, H/V scrolling, a busy 68000 main loop, a Z80 driver keying all six FM channels and the PSG. |
| `bcd-verifier` | Flamewing's BCD verifier ROM (`cargo xtask bcd-rom`): a real 68000 program, CPU-bound, simple screen. |

The 240p Test Suite only builds on Windows; pass its path to
`cargo xtask profile` to add it. Any cartridge dump works the same way
(`cargo xtask profile path/to/game.bin`).

## Results

Instructions per frame (callgrind `Ir`, deterministic):

| Workload | Before | After | Change |
|----------|-------:|------:|-------:|
| blank | 12,846,004 | 11,649,117 | -9% |
| midline | 26,526,696 | 15,072,366 | -43% |
| scene | 32,356,878 | 15,397,465 | **-52%** |
| bcd-verifier | 10,101,253 | 9,553,891 | -5% |

Heap allocations per frame (dhat, measured frames only):

| Workload | Before | After |
|----------|-------:|------:|
| scene | 265 allocations, 365,149 bytes | **0** |
| blank, midline, bcd-verifier | 0 | 0 |

Wall time (criterion, 4-core Xeon @ 2.3 GHz container, median):

| Bench | Before | After | Speed-up |
|-------|-------:|------:|---------:|
| `frame/blank` | 677 µs | 581 µs | 1.17x |
| `frame/midline` | 1.727 ms | 0.826 ms | 2.09x |
| `frame/scene` | 2.757 ms | 1.075 ms | **2.57x** |
| `vdp/render_frame` (224 scene lines) | 2.075 ms | 0.477 ms | 4.35x |
| `ym2612/sample` | 112 ns | 105 ns | (unchanged code; LTO) |

Fat LTO alone accounts for the blank and BCD gains (blank: 12.85M to 11.65M
instructions, 21% less wall time) and about 0.4M instructions of the scene's.

## What was hot, and what changed

### 1. Plane rendering, per pixel (was 61% of the scene)

`render_plane_pixel` ran for every pixel of both planes: work out the cell,
read the nametable word, decode the entry, compute the pattern address, read
one byte, take a nibble, convert the CRAM word to RGBA. 104 instructions per
plane pixel.

Now `render_planes_span` walks runs of pixels that share one cell row (a run
ends at a cell edge, a 2-cell V-scroll column edge, a window edge or the span
end). Each run reads the nametable entry once and decodes the 8-pixel row
from one 32-bit read (`pattern_row_pixels`, horizontal flip as a nibble
reversal). Plane wraps are masks (plane sizes are powers of two), and CRAM is
converted to RGBA once per span (`cram_rgba`), not per pixel. Sprites use the
same row decode and colour table. Output is bit-identical: the old per-pixel
renderer is kept as a test reference and a proptest compares the two over
random VRAM, CRAM, VSRAM, scroll, window, plane size and span; the 15 video
goldens are unchanged.

### 2. Heap traffic in the audio path (all 265 allocations)

- `synthesize_audio_interval` cloned the whole audio YM2612 every scanline
  (262 times a frame) because it needed `&mut self`; the clone copied the
  chip's 500-entry debug write trace. It now moves the chip out and back.
- `step_frame` copied each line's YM2612/PSG writes into a new `Vec` before
  synthesising the line. It now lends the trace slices.
- The timed write traces were never cleared: every YM/PSG write of the
  session stayed in memory, and the vectors kept reallocating as they grew. A
  long session leaked; on the device it would have run out of heap. They now
  hold one frame unless `set_audio_trace_capture(true)` asks for more.

`tests/frame_allocations.rs` now fails if a warmed-up frame allocates.

### 3. Whole-program optimisation

`[profile.release]` now has `lto = "fat"` and `codegen-units = 1`.

## Where the time goes now (scene, 15.4M instructions)

| Subsystem | Instructions / frame | Share |
|-----------|---------------------:|------:|
| VDP line rendering (`render_row`: planes, window, sprites, write-out) | 6.86M | 45% |
| 68000 (`step_cpu_at`: fetch, decode, execute, bus) | 3.88M | 25% |
| YM2612 synthesis (`output_sample_raw_per_channel`) | 2.34M | 15% |
| Frame loop, audio mixing / filter chain, PSG, Z80 | 2.32M | 15% |

Top functions by self cost: `render_planes_span` 2.68M, YM2612 channel output
1.74M, `step_frame` (inlined audio mix + filter chain) 1.17M, `render_row`
(sprites + write-out) 1.12M, `plane_cell_row` 1.02M, `step_cpu_at` 0.83M.
Full lists: `target/profile/summary.md` after a run.

## Packed pattern rows and transparent runs

The plane path now keeps each tile row as the packed `u32` VRAM holds
(`vdp_pattern.rs`, proved in `verus/vdp_pattern.rs`) instead of unpacking it
into eight bytes, and the compositor walks a run by shifting that word. A run
whose pixels are all transparent is then one test (`run_bits(..) == 0`) and
is skipped; a sprite cell row that is all transparent is skipped whole the
same way. Output is unchanged (the per-pixel reference proptest now also
runs on sparse VRAM full of transparent rows; goldens unchanged).

| Measure | Before | After | Change |
|---------|-------:|------:|-------:|
| `scene` instructions / frame | 15,368,712 | 14,299,852 | -7% |
| `vdp/render_frame` (dense scene) | 618 µs | 479 µs | -22% |
| `vdp/render_frame_sparse` (3 in 4 plane A cells tile 0) | 593 µs | 414 µs | -30% |

(Criterion medians, same container, back to back.) The scene's planes use
tile 0 for only 1 cell in 16, so most of its gain is the packed row; a game's
mostly empty foreground plane gets the skip as well.

## What this means for the ESP32-S3

Two ways to scale the scene to one 240 MHz LX7 core disagree:

- **Wall-clock ratio** (ADR 0014's method, 15-30x slower than this x86 core):
  1.07 ms becomes 16-32 ms, around the 16.7 ms budget.
- **Instruction count**: this x86 core retires the scene's 15.4M instructions
  in 1.07 ms, about 14 billion a second, with deep out-of-order execution. An
  in-order LX7 manages at most 240 million a second, so even if Xtensa code
  needed no more instructions than x86, the frame would take about 65 ms.

The instruction-count view is the more pessimistic and, for an in-order
core, probably the more realistic one: a busy game is still several times
over budget on one core. Only a frame-time counter on the device (ADR 0014
follow-up 1) settles it. Either way the order of the remaining work is clear.

## Next steps, in order of expected payoff

1. **Rendering (45%)**: compose each line as palette indices plus priority
   (one byte per pixel) and convert once to RGB565 at output, instead of 4-byte
   RGBA per layer (also ADR 0014 follow-up 3, which removes the 600 KB
   framebuffer). Keep `cram_rgba` as a table updated on CRAM writes rather
   than rebuilt per span. Skip planes that are fully transparent or fully
   covered on a line. *Partly done (ADR 0016)*: lines are composited as
   16-bit pixel words and converted once, to RGBA or to RGB565 through a
   scanline sink, and the framebuffer is optional. On x86 that left `scene`
   at 15.37M instructions per frame (rendering about 1% cheaper). *Transparent
   runs done (see "Packed pattern rows" below)*; skipping covered planes is
   not planned: a plane is only covered by an opaque high-priority plane or
   sprite drawn after it, which real games rarely have.
2. **Audio to the second core (30% with the mix chain)**: the renderer
   already replays the timed write traces, which are now one frame long and
   allocation-free, so they can be handed to core 1 per frame. The audio
   workstream owns `ym2612.rs` and the post-filter chain (many biquads, a FIR
   and a delay per output sample); a device profile with a lower output rate
   and a shorter chain is the release valve.
3. **68000 interpreter (25%)**: per instruction the core builds a `CoreBus`,
   fetches the opcode through the generic byte-read path twice, and runs the
   full decoder (about 30 instructions). A fast path for ROM and work-RAM
   fetches and a smaller decode table are the candidates; a full 64K-entry
   handler table does not fit the S3's internal SRAM.
4. **Device measurement**: run `scene` and real games on the S3 with the
   hot code in IRAM (ADR 0014 follow-up 5), then re-rank.

Not a problem for real games, noted for completeness: the blank ROM's PC runs
off the end of its 1 KB image, so each of its instructions computes an
open-bus prefetch word (`prefetched_word`, 9% of that workload).
