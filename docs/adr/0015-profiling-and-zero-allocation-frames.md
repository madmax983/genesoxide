# ADR 0015: Profiling workloads, `cargo xtask profile`, and allocation-free frames

- Status: Accepted
- Date: 2026-12-11

## Context

ADR 0014 estimated an ESP32-S3 frame at 11-22 ms from one wall-clock number:
a blank-ROM frame on x86. A blank ROM renders nothing, plays nothing and runs
one 68000 instruction in a loop, so it says little about a game. Nothing in
the repository profiled the core, and nothing checked whether a frame touched
the heap, which matters on a `no_std` heap of a few hundred KB.

Commercial ROMs cannot live in the repository; the BCD verifier and the 240p
Test Suite are built in CI but are mostly idle CPU loops.

## Decision

1. **Shared workloads** (`genesoxide_test_harness::workloads`): `blank`,
   `midline` (every active line takes the mid-line span path) and `scene`, a
   game-like synthetic ROM built with `RomBuilder`: H40, both planes full of
   tiles with mixed palettes, priorities and flips, 80 sprites DMA'd every
   V-blank, H and V scrolling, a 68000 main loop doing read-modify-write and
   `mulu` work, and a Z80 driver keying all six FM channels and the PSG. Any
   ROM path is also a workload. Every workload boots with rewind off, as the
   device will.

2. **`cargo xtask profile [WORKLOAD...]`** builds `genesoxide-profile` with
   the `profiling` cargo profile (release + line tables) and runs each
   workload under callgrind, collecting only inside `measured_frames` (boot
   and warm-up excluded), then rebuilds with the `dhat-heap` feature and runs
   dhat. Outputs go to `target/profile/`: `<w>.callgrind.out` (for
   KCachegrind or `callgrind_annotate`), `<w>.callgrind.txt`, `<w>.dhat.json`
   (DHAT's `dh_view.html`) and `summary.md` (instructions and heap
   allocations per frame, top functions). `--cache-sim` adds cache and branch
   simulation. With no workloads it runs the three synthetic ones plus the
   ROMs that `GENESOXIDE_BCD_VERIFIER_ROM` / `GENESOXIDE_240P_ROM` name. It
   needs valgrind; it is a developer task, not a CI gate.

3. **Instruction counts are the unit for before/after.** They are
   deterministic and comparable across machines; wall time on a shared
   runner is not. Criterion benches (`cargo bench -p genesoxide-test-harness
   --bench hot_paths`: one frame per workload, a full VDP frame render, one
   YM2612 sample) give wall time locally. They replace the core's divan
   `frame_throughput` bench, which ran with rewind on.

4. **A steady-state frame allocates nothing.**
   `tests/frame_allocations.rs` counts the test thread's allocations over 120
   warmed-up frames of each synthetic workload and requires zero. To keep
   that true:
   - the timed YM2612/PSG write traces hold the current frame (cleared, not
     freed, at frame start) unless `GenesisCore::set_audio_trace_capture(true)`
     asks to keep them across frames (the Sonic audio diagnostics do);
   - scanline audio synthesis borrows the traces and moves the audio chips
     out and back instead of cloning them.

5. **Release builds use fat LTO and one codegen unit** (workspace
   `[profile.release]`, inherited by `profiling` and by the firmware).

## Consequences

- `ym2612_timed_write_trace()` / `psg_timed_write_trace()` now return the
  last frame's writes by default. Before, they grew for the whole session
  (an unbounded leak on a long run). Callers that record several frames turn
  capture on first.
- The plane renderer draws runs of pixels that share a cell row instead of
  fetching the nametable entry and pattern byte per pixel. A proptest
  (`plane_runs_match_per_pixel_reference`) keeps the old per-pixel renderer as
  the reference and checks the two are bit-identical for any VRAM, CRAM,
  VSRAM, scroll, window, plane size and span; `pattern_row_pixels` is checked
  against the per-pixel `tile_pixel`. `verus/vdp_interlace.rs` now also
  proves a pattern-row address is 4-byte aligned, so the whole-row read stays
  in VRAM.
- Release builds take longer to link.
- Numbers and the remaining hotspots: `docs/perf/2026-12-profile.md`.
