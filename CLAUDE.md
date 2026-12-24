# Genesoxide

Sega Genesis / Mega Drive emulator in Rust. Part of the oxide emulator family.

## Architecture

- **genesoxide-core**: Pure emulation library. No I/O, no windowing. Owns all hardware state.
  - `no_std` + `alloc` unless the default `std` feature is on (target: ESP32-S3). Use
    `crate::prelude::*` for `Vec`/`Box`/`String`/`format!`, `core::` paths, and `crate::math`
    (libm, every build) for float functions.
    CI: `cargo xtask no-std` (thumbv7em build/clippy + tests without `std`) and
    `cargo xtask xtensa` (ESP32-S3 build, esp toolchain from `cargo xtask xtensa-install`).
    See `docs/adr/0014-no-std-core-and-esp32-s3.md`.
  - Frontends drive via `Command` enum, poll via `CoreQuery`
  - Extract framebuffer: `core.framebuffer_rgba()` (320x224 RGBA)
  - All state serializable for snapshots; `save_state()` / `load_state()` for files
- **genesoxide-config**: TOML config, `GenesisConfig::load_or_default()`
- **genesoxide-desktop**: CLI frontend. Winit + Pixels + cpal + ringbuf + Gilrs.
- **genesoxide-test-harness**: ROM-based integration tests, golden frame comparison.
- **genesoxide-esp32s3**: ESP32-S3 bring-up firmware. Runs the `scene` workload ROM (built by
  `build.rs`, never committed) through the device path and prints frame-time windows and an RGB565
  row checksum over serial; esp-hal deps are gated to `target_arch = "xtensa"`, so on the host the
  same loop runs (`cargo run -p genesoxide-esp32s3 --release`, checksums must match the device's).
  Built and linted for the chip by `cargo xtask xtensa`. Stats proved in `verus/frame_stats.rs`.
  See `docs/adr/0018-esp32s3-frame-time-firmware.md` (flashing steps there).
- **xtask**: every CI job and maintenance script, as `cargo xtask <task>` (written with
  the `smop` scripting crate). `cargo xtask --help` lists them; `cargo xtask ci` runs the
  whole `ci` job locally. New CI logic goes here, never in workflow YAML or shell/Python
  scripts. See `docs/adr/0013-ci-in-xtask.md`.

## Hardware Emulated (v0.1)

- Motorola 68000 CPU @ 7.67 MHz (24-bit address space)
- VDP (YM7101): tiles, sprites, scroll planes, DMA
- Controller I/O (3/6-button pads, Team Player, 4-Way Play, Mega Mouse, J-Cart pads)
- Cartridge boards: Sega bank mapper, unlicensed protection/bank boards, SRAM, serial EEPROM
- 64KB work RAM, 64KB VRAM, 128B CRAM, 80B VSRAM

## Not Yet Implemented

- SVP, Sega CD, 32X, light guns, flash saves (full list in ADR 0020)

The Z80 CPU (audio driver), YM2612 FM synth, and SN76489 PSG are all implemented;
audio is generated, not silent.
## Implemented Audio / Z80

- Z80 CPU: full instruction set, validated per-opcode against the
  SingleStepTests/z80 suite (see `genesoxide-test-harness --test z80_suite`).
  VBlank /INT is asserted to the Z80 from the V-int point (788/770 master clocks into the first
  blanking line) to the end of that line.
- Z80/68000 bus arbitration (`z80_arbiter.rs`): the Z80 runs in lockstep with
  the 68000 (`GenesisCore::sync_z80_to`, called before every 68000 instruction
  and at each line end) and only while it owns its bus. BUSACK latency is
  modeled (≤ 5 Z80 T-states); a Z80 held in reset never grants, and without the bus 68000
  accesses to the Z80 area are open bus / lost (ADR 0019); banked-window and Z80-area accesses cost wait
  states. See `docs/adr/0001-z80-bus-arbitration.md`.
- Open bus (`open_bus.rs`): undriven 68000 reads return the last prefetched
  word (the word at the PC after the current instruction's words), as in
  Genesis Plus GX. See `docs/adr/0002-open-bus-reads.md`.
- Z80 address space: the 68000 window (`0xA00000`) and the Z80's own bus both decode it
  with `bus::z80_window_target`. 68000 word writes to the bank register / PSG deliver the
  high byte (8-bit Z80 bus). PSG writes must go through the timed trace (`write_psg` /
  `record_psg`); the audio renderer replays only that trace.
- YM2612 FM synth and SN76489 PSG follow Genesis Plus GX (ADR 0022). Each exists twice: the
  bus-side copy (`ym2612`/`psg`) takes CPU writes and answers status reads, and the sounding copy
  (`audio_ym2612`/`audio_psg`) replays the timed trace. The bus-side timers are the closed form in
  `ym2612_timer.rs`; Z80 /RESET edges travel in the trace as `TimedYm2612Write::reset`. Snapshots
  merge both copies. After changing `ym2612.rs`, run the `ymfm_reference` tests: random register
  streams must equal ymfm exactly, except for the cases named there. PSG channels are unipolar;
  the output high-pass removes their DC.

## Patterns

- Same Command/CoreQuery API as NES emulator
- Concrete types, no trait objects. Enum dispatch for mappers.
- Snapshot-based save states via serde Serialize/Deserialize
- Verus specs live in `verus/` (one file per runtime module, mirroring its code)
  and are checked by the `verus` CI job (`cargo xtask verus-install` / `cargo xtask verus`, release pinned in
  `xtask/src/verus.rs`). So far:
  `verus/z80_arbiter.rs` (Z80 bus arbitration), `verus/open_bus.rs` (open-bus reads),
  `verus/bus.rs` (68000 memory map: exact disjoint regions, A24-A31 ignored, work-RAM
  mirroring; Z80-space decode `z80_window_target` and the bank shift register), `verus/decode.rs` (68000 decoder: line A/F, group soundness, PRM
  effective-address categories), `verus/vdp_command.rs` (VDP control-port command latch:
  invariants, two-word decode, register writes, DMA trigger bits, data-port address decode,
  save-state replay), `verus/vdp_interlace.rs` (interlace field state, interlaced V counter,
  mode 2 pattern/sprite geometry; pattern rows 4-byte aligned inside VRAM), `verus/vdp_dma.rs` (DMA length, 128 KB source window,
  end-of-DMA source registers, fill/copy `addr ^ 1`, slot rates and per-line split), `verus/cpu_alu.rs` (68000 ADD/SUB/CMP
  value and flags as integer arithmetic; condition codes after CMP mean their comparison),
  `verus/vdp_color.rs` (pixel word round-trip and table index, colour levels, RGB565 = top bits
  of RGBA),
  `verus/vdp_pattern.rs` (packed pattern rows: pixel extraction, horizontal flip mirrors and
  is an involution, a run's bits are zero exactly when the run is transparent),
  `verus/vdp_timing.rs` (H counter values, beam position, FIFO entries leave on the first slot),
  `verus/vdp_layers.rs` (layer priority and shadow/highlight), `verus/vdp_plane.rs` (nametable reads
  stay inside 8 KB, window = either split), `verus/vdp_sprite.rs` (table address, pixel budget and
  X = 0 masking),
  `verus/cart_sram.rs` (backup RAM: indexes in bounds, a write is read back and disturbs nothing
  else, a short lazily grown buffer is invisible), `verus/cartridge.rs` (bank arithmetic: mirrors,
  512 KB windows), `verus/controller_io.rs` (6-button poll order, edge counter, which side drives
  each data bit),
  `verus/frame_stats.rs` (firmware frame-time statistics: counters describe the recorded times,
  min ≤ mean ≤ max, real-time percentage ≥ 100 exactly at full speed),
  `verus/save_state.rs` (save-state header round-trip; header/body/shape checks accept exactly
  their specs, so a load reaches `restore` only with correctly sized buffers; supported version
  range and migration-chain start), `verus/ym2612_timer.rs` (closed-form YM2612 timers equal
  sample-by-sample stepping; busy window length) and `verus/vdp_interrupt.rs` (interrupt level, acknowledge
  clears exactly the driven interrupt, H-int counter).
- Interrupts (`vdp_interrupt.rs`): events always latch; the enable bits only gate the level. The
  H counter reloads on the frame's last line (first H-int on line N = reg 0x0A). `TAS` does not
  write back on the console bus. 68000 word accesses to Z80 RAM move one byte. The 68000 loses 2
  cycles per 126 to refresh. See `docs/adr/0019-cpu-bus-and-interrupt-parity.md`.
- Cartridge (`cartridge/`): one `Cartridge` owns ROM, SRAM, EEPROM and the board, and serves
  `0x000000..=0x9FFFFF` and `/TIME` (`0xA130xx`). 64 KB page table + `special` bit mask: call
  `refresh` after changing a page. New boards: a row in `database.rs` keyed by (header checksum,
  computed checksum), behaviour as a `BoardKind`. See
  `docs/adr/0020-cartridge-boards-and-controllers.md`.
- Controllers (`io/`): `Controllers` owns the I/O chip and devices. Button commands take a *player*
  number (port 1's pads, then port 2's, then the J-Cart's), not a port. Pad type follows the ROM
  header unless `SetPadType` chooses one.
- VDP control port: `vdp_command::CommandLatch` follows Genesis Plus GX (first word applies
  CD1-CD0/A13-A0 at once, A15-A14 latch, register writes update code/address, status read
  clears pending). The VDP keeps no other command state. See `docs/adr/0005-vdp-command-latch.md`.
- VDP line model: every VDP access carries its tick into the 3420-tick line (`vdp_timing.rs`). Per
  line the core calls `begin_scanline`, `draw_scanline` (line start), `clock_h_interrupt`, runs the
  68000, then `finish_scanline_to`. A write up to tick 860 (H-blank) changes the whole line, a later
  one from the beam on (`vdp/render.rs`). Sprites are found one line ahead and resolved before they
  meet the planes; DMA runs in per-line parts (`vdp/dma.rs`). Test ROMs must set the Mode 5 bit.
  `vdp/line_tests.rs` checks the renderer against a per-dot model. See
  `docs/adr/0021-vdp-line-model.md`.
- Interlace: `vdp_interlace::FieldState` takes LSM1-LSM0 and the field at each frame boundary
  (`Vdp::end_frame`), as in GPGX; status bit 4, the HV counter and rendering read that latched
  state. Mode 2 output weaves both fields into one 448/480-line buffer. See
  `docs/adr/0006-interlace-field-state.md`.
- DMA engine (`vdp_dma.rs`) and per-frame active height (`Vdp::frame_height`, latched at
  line 0) follow GPGX; audio filter rates come from the region's master clock
  (`AudioOutputConfig::spec_for_region`). See `docs/adr/0007-dma-engine-and-frame-height.md`.
- Save states: `GenesisCore::save_state` / `load_state` wrap the snapshot in a versioned,
  ROM-CRC-tagged, checksummed container (`save_state.rs`). Loads are all-or-nothing and reset
  the rewind timeline. Format 2 (current) is CBOR with field names: a new snapshot field with a
  correct `#[serde(default)]` needs no bump. A rename or type change bumps `FORMAT_VERSION` and
  appends a `MIGRATIONS` step (edits the CBOR `Value` tree). Format 1 (bincode) is refused
  since `MIN_FORMAT_VERSION` = 2 (ADR 0012, amendment). Fixtures in
  `crates/genesoxide-core/tests/fixtures/save-states/` are never regenerated. Desktop: F5 save,
  F7 load, F6 next slot (`<rom>.ss0`-`.ss9`). See `docs/adr/0010-save-state-files.md` and
  `docs/adr/0012-save-state-upgrades.md`.
- `verus/decode.rs` is mostly a mechanical mirror of `cpu/decode.rs`; after changing the
  decoder, regenerate the mirrored part with `cargo xtask decode-mirror` rather than
  hand-editing it (see ADR 0003).
- Decoder rejects invalid effective addresses: an opcode whose EA is outside its
  instruction's PRM category decodes as `Illegal` (vector 4). Line A/F use vectors 10/11;
  all three stack the opcode's own address. See `docs/adr/0003-decoder-ea-validation.md`.
- Performance: `cargo xtask profile` runs the shared workloads (`genesoxide_test_harness::workloads`:
  blank, midline, the game-like `scene`, or any ROM path) under callgrind and dhat; compare
  instruction counts (deterministic), not wall time. A warmed-up `StepFrame` must not allocate
  (`tests/frame_allocations.rs`): no per-line `to_vec`/`clone` of chips or traces. The timed
  YM/PSG write traces hold one frame unless `set_audio_trace_capture(true)`. Plane rendering works
  in cell-row runs on packed `u32` pattern rows (`vdp_pattern.rs`) and skips all-transparent runs
  and sprite cells; a per-dot model in `vdp/line_tests.rs` is the proptest reference. Release
  builds use fat LTO. See `docs/adr/0015-profiling-and-zero-allocation-frames.md` and
  `docs/perf/2026-12-profile.md`.
- Video output: the renderer composites 16-bit pixel words (`vdp_color::Pixel`: 3-bit RGB levels +
  shadow/highlight intensity; CRAM converted per span) and converts each finished row once.
  `GenesisCore::step_frame_to(&mut sink)` hands rows to a `ScanlineSink` (`Scanline::write_rgb565`
  / `write_rgba`); `Command::SetRgbaFramebuffer(false)` drops the 600 KB RGBA framebuffer (device
  path). RGBA output is byte-identical to before. See `docs/adr/0016-pixel-words-and-scanline-output.md`.
- Lints: clippy `pedantic` + `nursery` for every crate via `[workspace.lints]` in the root
  `Cargo.toml` (CI: `-D warnings`). Workspace-wide allows and their reasons live there; a
  local `#[allow]` needs a comment. Don't apply `mul_add`/`midpoint` rewrites: they change
  audio rounding. See `docs/adr/0004-clippy-pedantic-nursery.md`.
- Device memory: `GenesisCore::with_options(CoreOptions::device())` never allocates the RGBA
  framebuffer and keeps rewind off; `Command::LoadStaticRom(&'static [u8])` reads a flash-mapped
  ROM in place (core holds `Cow<'static, [u8]>`). Framebuffer/rewind settings survive ROM loads,
  power cycles and resets. Header-less SRAM is allocated only when the game enables/writes it or a
  save loads. Rewind defaults on only with `std`. `tests/startup_heap.rs` holds the device path
  under a 192 KB peak heap. See `docs/adr/0017-device-heap-budget.md`.
- Proptests: `z80_arbiter`, `open_bus`, `bus`, `cpu::decode`, `cpu::alu`, `vdp_command`, `vdp_interrupt`, `vdp_interlace`, `vdp_dma`, `vdp_color`, `vdp_pattern`, `vdp_timing`, `vdp_plane`, `vdp_sprite`, the line renderer, `cartridge`, `cartridge::sram`, `io`, `save_state`, `ym2612_timer`, `psg` and the firmware's `stats` have
  property tests of their invariants. `cpu/prop_tests.rs` and `z80/prop_tests.rs` run real opcodes on random
  registers against independent integer models (arith/logic/shift/rotate/BCD/mul/div, multi-precision chains,
  DAA). The 68000 add/subtract flags live in `cpu/alu.rs` only; the executor's `flags_*` wrappers just write the
  SR. See `docs/adr/0008-cpu-alu-proof-and-instruction-proptests.md`.

## Key Constants

- Frame: 320x224 RGBA (NTSC), 59.92 Hz
- CPU: ~7.67 MHz, 1 CPU cycle ≈ 2 VDP cycles
- Memory: 24-bit address space (16MB), 64KB work RAM at 0xFF0000, mirrored across 0xE00000-0xFFFFFF

## Commands

```
cargo run -p genesoxide-desktop -- run <rom> --scale 3
cargo test -p genesoxide-core
cargo test -p genesoxide-test-harness
cargo xtask ci                      # fmt, build, clippy, all tests, skip report
cargo xtask fetch-corpus [vendored|m68k-full|z80-full|full]
cargo xtask m68k-corpus | z80-corpus
cargo xtask coverage && cargo xtask coverage-gate
cargo xtask decode-mirror [--check]
cargo xtask no-std                  # core without std (needs thumbv7em-none-eabihf target)
cargo xtask xtensa-install && cargo xtask xtensa   # core + firmware for the ESP32-S3
cargo run -p genesoxide-esp32s3 --release [windows] # host twin of the frame-time firmware
cargo xtask profile [blank|midline|scene|ROM...] [--cache-sim]   # callgrind + dhat -> target/profile/
cargo bench -p genesoxide-test-harness --bench hot_paths        # criterion: frames, VDP, YM2612
```

## Test Tiers

1. CPU instruction tests — gate before VDP: SingleStepTests 68000 (MIT, vendored
   subset + full corpus in the `m68k-corpus` CI job) and Z80 (MIT), plus
   Flamewing's BCD verifier ROM (GPL-3, built in CI)
2. VDP register/rendering tests — golden frame comparison (`RomBuilder` scenes and
   the 240p Test Suite, GPL-2, built in CI)
3. Full game: Sonic the Hedgehog boots and plays

Third-party ROMs are built in CI from pinned commits (`cargo xtask bcd-rom`,
`cargo xtask rom240p`) and never committed; tests read them from
`GENESOXIDE_BCD_VERIFIER_ROM` / `GENESOXIDE_240P_ROM` (`cargo xtask test-roms` sets both). 68000 vectors are
from SingleStepTests/m68000; `LINK A7` is a documented divergence (core follows GPGX).
See `docs/adr/0009-test-rom-corpora.md`. The full Z80 corpus (1604 files, pinned commit)
runs in the `z80-corpus` CI job.

## Coverage Gate

The `coverage` CI job runs the workspace tests plus both full CPU corpora under
`cargo-llvm-cov` (`cargo xtask coverage`) and fails below 85% workspace line coverage
(`cargo xtask coverage-gate`, `COVERAGE_MIN_LINES`).
Nothing is excluded. Measured 89.3% when added. See `docs/adr/0011-coverage-gate.md`
for the local commands.
