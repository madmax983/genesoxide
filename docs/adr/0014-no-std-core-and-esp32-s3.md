# ADR 0014: `no_std` core and the ESP32-S3 port

- Status: Accepted (step 1 of the port: the core builds without `std`).
  Format 1 save states and `bincode` were dropped on 2026-12-22 (ADR 0012,
  amendment), so decision 3 no longer applies
- Date: 2026-12-11

## Context

We want Genesoxide to run on an ESP32-S3: dual-core Xtensa LX7 at 240 MHz,
about 512 KB of internal SRAM (some of it taken by the ROM code, caches and
the radio, so a few hundred KB are free), 2-8 MB of octal PSRAM and 8-16 MB of
flash on common modules (for example N16R8). There is no OS and no `std`:
firmware is written against `esp-hal` with `core` + `alloc`.

Before this ADR, `genesoxide-core` needed `std` for four things:

| Use | Where | Replacement |
|-----|-------|-------------|
| `Vec`, `Box`, `String`, `format!`, `vec!` from the `std` prelude | 8 modules | `crate::prelude` re-exports them from `alloc` |
| `std::{mem, array, fmt, error, f32}` paths | 9 modules | the same items under `core::` |
| `VecDeque` | `rewind.rs` | `alloc::collections::VecDeque` |
| float functions (`sin`, `cos`, `tan`, `tanh`, `exp`, `powf`, `sqrt`, `round`, `atan`) | audio filters in `api.rs` | `crate::math`, backed by `libm` |
| `bincode` 1 (format-1 save states) | `save_state.rs` | only with the `std` feature |

`serde`, `ciborium` (save-state format 2) and `thiserror` all support `no_std`
with `alloc`. `genesoxide-config` (TOML files) and `genesoxide-desktop` stay
`std`: firmware will configure the core in code.

## Decision

1. **`genesoxide-core` is `#![no_std]` unless its default `std` feature is
   on.** The desktop and the test harness get `std` through the default; a
   firmware crate depends on it with `default-features = false`. Tests always
   link `std` (`cfg_attr(not(any(feature = "std", test)), no_std)`), so
   `cargo test --no-default-features` runs the whole suite on the host with
   the `no_std` code paths selected.

2. **One float library everywhere.** `crate::math` calls `libm` (the musl
   port) in every build, `std` included, rather than `std` methods on the
   desktop and `libm` on the device. A filter coefficient is then the same
   bits on Linux, macOS, Windows and the ESP32-S3. Switching moved none of the
   audio goldens. A proptest pins `libm` close to the platform library (1 ulp,
   `tanhf` 3 ulp) so a future `libm` bump cannot silently change output much.

3. **Format-1 save states need `std`.** `bincode` 1 has no `no_std` mode and
   is unmaintained, so it becomes an optional dependency of the `std` feature.
   Without it, a format-1 file still passes the header checks (the range
   proved in `verus/save_state.rs` is unchanged) and then fails with
   `SaveStateError::Decode("format 1 (bincode) save states need the std
   feature")`. `MIN_DECODABLE_VERSION` names the oldest format a build can
   decode. No `no_std` build ever wrote a format-1 file, so nothing is lost.

4. **CI builds the core for both targets** (`no-std` job, `cargo xtask no-std`
   and `cargo xtask xtensa`):
   - `thumbv7em-none-eabihf` (stable, tier 2, 32-bit with an FPU like the
     LX7): build, clippy `-D warnings`, and the test suite with
     `--no-default-features`.
   - `xtensa-esp32s3-none-elf`, the real chip: a release build with the
     esp-rs toolchain (`espup`, Rust fork pinned to `1.100.0.0` in
     `xtask/src/no_std.rs`) and `-Zbuild-std=core,alloc`.

## Memory budget

Measured on the host with a counting allocator (blank 32 KB ROM, H32 mode):

| Item | Size | Where it should live on the S3 |
|------|------|--------------------------------|
| `GenesisCore` itself (CPU, VDP incl. 64 KB VRAM, CRAM, VSRAM, YM/PSG state) | 71.8 KB | internal SRAM |
| 68000 work RAM | 64 KB | internal SRAM |
| Z80 RAM | 8 KB | internal SRAM |
| Other heap at start-up (audio buffers, traces, tables) | ~88 KB | internal SRAM, trimmed later |
| Framebuffer, `Box<[u8; FRAME_RGBA_BYTES_MAX]>` (320 x 480 x RGBA) | 600 KB | does not fit SRAM: PSRAM, or replaced (below) |
| Cartridge ROM (`Vec<u8>`) | up to 4 MB (5 MB for SSF2-mapper games) | flash, memory-mapped, read in place |
| Rewind (on by default, 30 s of history) | ~440 KB after 1 s of a blank ROM, growing | off on the device |
| A save state | ~180 KB | written straight to flash or SD |

Peak heap while loading a ROM was 1.45 MB, mostly the framebuffer and copies
of the ROM. The hot working set (CPU, VDP, RAMs: about 220 KB) fits in
internal SRAM. Nothing else does without the follow-ups below.

## Performance realism

On the CI-class x86 container, a release build steps a blank-ROM frame in
about 0.73 ms, 23 times faster than real time (16.7 ms per NTSC frame). An LX7
at 240 MHz runs branchy interpreter code roughly 15-30 times slower than one
modern x86 core, which puts the same frame at about 11-22 ms. Real games cost
more than a blank ROM (sprites, three planes, FM synthesis every sample), so
**the core as it is will not reach full speed on one LX7 core**. Prior art
says the hardware can: retro-go ships the gwenesis core on the ESP32-S3,
tuned with line rendering and a reduced audio path. The plan:

- Split across both cores: core 0 runs the 68000, Z80 and VDP; core 1 renders
  YM2612/PSG audio from the timed write traces (already the design: the audio
  renderer only replays `ym2612_timed_write_trace` / `psg_timed_write_trace`)
  and pushes lines to the display.
- Keep hot code and state in internal SRAM/IRAM (`esp-hal`'s `#[ram]`), never
  PSRAM. PSRAM is cached, but random VRAM or work-RAM access beyond 32 KB runs
  at PSRAM speed and evicts flash code from the shared cache.
- Lower audio rate (22-32 kHz) and frame skip as the release valve, chosen at
  run time.
- Measure on hardware before optimising: a frame-time counter in the firmware
  is step 1 of the device bring-up.

## Display, audio and input path

```mermaid
flowchart LR
    ROM[(Cartridge ROM<br/>flash, mmap)] --> CORE
    subgraph LX7 core 0
        CORE[GenesisCore<br/>68000 + Z80 + VDP]
    end
    CORE -- RGB565 scanlines --> LCD[SPI / 8080 LCD<br/>DMA from SRAM line buffers]
    CORE -- timed YM/PSG writes --> AUD
    subgraph LX7 core 1
        AUD[YM2612 + PSG render] --> I2S[I2S DAC / PDM]
    end
    PAD[GPIO buttons / BLE pad] -- Command::SetButton --> CORE
```

- **Display**: a 320x240 ILI9341/ST7789 over SPI (or an 8080 parallel bus for
  4x the bandwidth), fed by DMA from two small line buffers in internal SRAM
  (DMA from PSRAM is slow). The core will need a scanline sink that writes
  RGB565 (640 bytes a line) instead of the 600 KB RGBA framebuffer.
- **Audio**: `esp-hal` I2S to an external DAC (for example MAX98357A), or PDM.
  The audio renderer already produces interleaved samples per frame.
- **Input**: GPIO buttons mapped to `Command` button events, the same API the
  desktop uses; a BLE gamepad later.

## Follow-ups (in order)

1. A firmware crate (`genesoxide-esp32s3`, `esp-hal`, `no_std` binary) that
   links the core, embeds a homebrew test ROM, and reports frame time over
   serial. Built in the `no-std` CI job. Done in ADR 0018
   (`crates/genesoxide-esp32s3`, `cargo xtask xtensa`).
2. ROM as borrowed data: `Command::LoadRom` takes a `Vec<u8>`; add a
   `&'static [u8]` source so a flash-mapped ROM is never copied. Done in ADR 0017
   (`Command::LoadStaticRom`).
3. Scanline output in RGB565 and an opt-out of the 600 KB RGBA buffer (keep it
   for the desktop and goldens). Done in ADR 0016 (`step_frame_to`,
   `Command::SetRgbaFramebuffer`).
4. Rewind off by default on `no_std` builds; trim start-up heap (audio
   buffers sized for the device's sample rate). Done in ADR 0017
   (`CoreOptions::device()`, a 192 KB start-up heap budget test); the audio
   buffers turned out to be small (6 KB).
5. Profile on the device and move hot paths to IRAM; then decide on dual-core
   audio.

## Consequences

- Every new module in the core must build without `std`: use
  `crate::prelude::*` for `alloc` types, `core::` paths, and `crate::math`
  for float functions. The `no-std` CI job catches a slip.
- `libm` is a new dependency of the core; float results no longer depend on
  the host's C library.
- A `no_std` build cannot read format-1 save states.
- The `no-std` job downloads the esp toolchain (about 1 GB) on each run; the
  pin in `xtask/src/no_std.rs` moves only on purpose.
