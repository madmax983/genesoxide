# ADR 0018: ESP32-S3 frame-time firmware

- Status: Accepted
- Date: 2026-12-14

## Context

ADR 0014 put the core on `no_std` for the ESP32-S3 and said to measure on
hardware before optimising: "a frame-time counter in the firmware is step 1 of
the device bring-up" (follow-up 1). ADRs 0016 and 0017 since gave the core
the device output path (RGB565 scanlines, no RGBA framebuffer) and a 192 KB
start-up heap with the ROM read in place from flash. The estimates of what a
frame costs on one 240 MHz LX7 core disagree by a factor of three or more:
11-22 ms from wall-clock scaling (ADR 0014), about 65 ms from x86 instruction
counts (`docs/perf/2026-12-profile.md`). Only the chip can settle it, and every
later device decision (IRAM placement, dual-core audio, frame skip) waits on
that number.

## Decision

A new workspace crate, `crates/genesoxide-esp32s3`, is the bring-up firmware.

```mermaid
flowchart LR
    BUILD[build.rs<br/>workloads::scene_rom] -->|OUT_DIR/scene.bin| ROM[(SCENE_ROM<br/>flash .rodata)]
    ROM -->|LoadStaticRom| CORE[Box&lt;GenesisCore&gt;<br/>CoreOptions::device]
    CORE -->|step_frame_to| SINK[LineSink<br/>RGB565 line + checksum]
    CLOCK[now_us<br/>systimer / Instant] --> MEASURE[bench::measure]
    CORE --> MEASURE --> STATS[FrameStats]
    STATS -->|report line| OUT[esp-println serial<br/>/ host stdout]
```

1. **One loop, two clocks.** The library (`no_std`) holds everything except
   board setup: `stats::FrameStats` (integer frame-time statistics),
   `bench` (the device-configured core, the RGB565 `LineSink`, the timed
   frame loop) and `run` (30 warm-up frames, then a report every 60 frames).
   `src/main.rs` supplies only a clock and a printer: on
   `xtensa-esp32s3-none-elf` the esp-hal system timer and `esp-println`; on
   any other target `std::time::Instant` and stdout. The host twin
   (`cargo run -p genesoxide-esp32s3 --release`) runs the exact code the
   device runs, and the library is tested and covered with the workspace.
2. **ESP dependencies are target-gated.** `esp-hal`, `esp-alloc`,
   `esp-println`, `esp-backtrace` and `esp-bootloader-esp-idf` sit under
   `[target.'cfg(target_arch = "xtensa")'.dependencies]`, pinned with `=`, so
   host builds, clippy, tests and coverage never compile them, and the crate
   can stay a normal workspace member (inheriting fat LTO and the lint policy).
   `build.rs` adds esp-hal's `linkall.x` and `-nostartfiles` only for Xtensa
   binaries.
3. **The ROM is built, not committed.** `build.rs` calls
   `genesoxide_test_harness::workloads::scene_rom()` (a build dependency, run
   on the host) and the library embeds the result with `include_bytes!`. The
   firmware runs the same `scene` workload the profiler and the criterion
   benches run, so device numbers line up with callgrind's. On the chip the
   bytes stay in flash `.rodata` and the core borrows them
   (`Command::LoadStaticRom`).
4. **Integer statistics, specified.** A window reports frames, mean, min and
   max in tenths of a millisecond, the percentage of real time
   (`floor(100 * 16,688 µs * frames / total)`) and the frames over one NTSC
   frame (16,688 µs). No floats, so the report does not depend on the LX7's
   single-precision FPU or on float formatting code. `verus/frame_stats.rs`
   proves the counters always describe the recorded times (sum, min, max,
   over-budget count), that the mean lies between min and max, and that the
   percentage is at least 100 exactly when the frames fit their budget;
   proptests check the runtime code against the same properties.
5. **A checksum ties device to host.** `LineSink` folds every RGB565 row into
   an FNV-1a checksum that each report prints. Emulation is deterministic, so
   window *n* must print the same checksum on the chip as on the host. A
   mismatch means a miscompile or a target-dependent bug, not a slow frame.
   The conversion also keeps the optimiser from dropping the output path.
6. **Memory layout.** A 192 KB heap in internal DRAM (the start-up budget
   ADR 0017 enforces, the boxed core included) plus the 64 KB the bootloader
   leaves behind (`#[ram(reclaimed)]`) as headroom. The rest of DRAM, about
   130 KB, is the stack: `GenesisCore::with_options` builds the 72 KB core on
   the stack before `Box::new` moves it, so a larger heap would overflow the
   stack at boot. Building the core in place on the heap (an open perf item)
   would free that.
7. **CI.** `cargo xtask xtensa` (in the `no-std` job) builds the core and the
   firmware for the ESP32-S3 and runs clippy on the firmware with
   `-D warnings`. The firmware links with the esp GCC, so the task reads the
   `PATH` from the `~/export-esp.sh` file `espup install` writes.

## How to measure

On a machine with the board on USB (ESP32-S3, any module with 4 MB flash or
more; PSRAM is not used):

```sh
cargo xtask xtensa-install         # once: espup + the pinned esp toolchain
cargo install espflash --locked    # once
. ~/export-esp.sh
rustup run esp cargo build -p genesoxide-esp32s3 --release \
    --target xtensa-esp32s3-none-elf -Zbuild-std=core,alloc
espflash flash --monitor --chip esp32s3 \
    target/xtensa-esp32s3-none-elf/release/genesoxide-esp32s3
```

The monitor shows lines like

```text
window 1: frames 60: mean 41.2 ms, min 40.1 ms, max 45.0 ms, 40% of real time, 60 over 16.6 ms, rows 20160, checksum ec209107
```

and the host twin prints the expected checksums:
`cargo run -p genesoxide-esp32s3 --release` (window 1: `ec209107`,
window 2: `d2d3b019`). On the CI-class x86 container the host twin runs a
scene frame in about 1.6 ms (1,020% of real time).

## Consequences

- The ADR 0014 performance question becomes a measurement: flash, read the
  mean, compare with the 16.7 ms budget. Follow-up 5 (IRAM placement,
  dual-core audio) starts from that number.
- The `no-std` job now links a complete ESP32-S3 image every run, so a core
  change that breaks the device build (code size, a `std` slip in a dependency,
  a linker section overflow) fails CI.
- The workspace lock file carries the esp-hal dependency tree. Host builds do
  not compile it.
- The firmware measures emulation plus RGB565 conversion only: no display
  transfer, no audio output, no input. Those come with the display/audio
  bring-up and will be measured the same way.
- The report needs a person with the board: CI only proves the firmware
  builds, links and lints.
