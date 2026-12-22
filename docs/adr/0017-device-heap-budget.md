# ADR 0017: A device heap budget: borrowed ROM, start-up options, lazy SRAM

- Status: Accepted
- Date: 2026-12-14

## Context

The ESP32-S3 has about 320 KB of internal SRAM for the heap, and ADR 0014
keeps the core's state there rather than in PSRAM. ADR 0016 made the 600 KB
RGBA framebuffer optional (`Command::SetRgbaFramebuffer(false)`), but a heap
measurement of the device path (new core, framebuffer off, rewind off, load
the `scene` ROM, 60 frames) still peaked at about 770 KB:

| What | Bytes |
|------|------:|
| RGBA framebuffer allocated by `GenesisCore::new` before it can be turned off | 614,400 |
| The same framebuffer allocated again by `LoadRom` (its power cycle built a fresh `Vdp`), and by every later `PowerCycle` | 614,400 |
| A heap copy of the ROM (`Command::LoadRom(Vec<u8>)`): up to 4 MB, which cannot fit at all | ROM size |
| A 32 KB SRAM buffer for every cart whose header declares no SRAM (most of them) | 32,768 |
| Rewind, on by default: a 30-second history of snapshots | grows to MBs |

The second line is a bug in ADR 0016: turning the framebuffer off did not
survive a ROM load, power cycle or reset. ADR 0014 listed the ROM copy as
follow-up 2 and rewind as follow-up 4.

## Decision

1. **Borrowed ROM.** `Command::LoadStaticRom(&'static [u8])` loads a ROM
   the core reads in place, such as a cartridge image mapped from flash. The
   core holds its ROM as `Cow<'static, [u8]>`: `LoadRom` stays as it was
   (owned), `LoadStaticRom` borrows. Both run identically (same CRC, header,
   frames and snapshots; save states move between them). `GenesisCore::rom()`
   and `rom_is_borrowed()` expose it. The hot path is unchanged (the `scene`
   workload: 15,370,280 instructions per frame before and after).
2. **Start-up options.** `GenesisCore::with_options(CoreOptions)` chooses the
   heap-heavy features before anything is allocated. `CoreOptions::device()`
   has no RGBA framebuffer and no rewind, `CoreOptions::desktop()` has both,
   and `CoreOptions::default()` (what `GenesisCore::new` uses) keeps the
   framebuffer and enables rewind only with `std`.
3. **Settings survive power cycles.** `Vdp::power_cycle` resets the VDP in
   place, keeping the framebuffer setting and reusing its allocation (cleared),
   so `LoadRom`, `LoadStaticRom`, `PowerCycle` and `Reset` never allocate it.
4. **Rewind off on `no_std`.** `RewindConfig::default()` is enabled only with
   the `std` feature (ADR 0014 follow-up 4).
5. **Lazy header-less SRAM** (`cart_sram.rs`, moved out of `api.rs`). The
   default 32 KB buffer is allocated when the game enables SRAM (0xA130F1),
   first writes to its window, or the host loads a save file. The invariant
   that makes this safe, *an enabled SRAM always has its buffer*, and the
   stronger claim that every operation behaves exactly as on an eagerly
   allocated buffer, are proved in `verus/cart_sram.rs` and property-tested
   against an eager twin. `GenesisCore::sram()` is empty until then, which the
   desktop already treats as nothing to save (`sram_worth_saving`).
   *Amended by ADR 0020:* the code is now `cartridge/sram.rs`, unwritten bytes
   read 0xFF, and the buffer grows in 8 KB steps as it is written instead of
   being allocated when mapped.
6. **RAM arrays built on the heap.** Work RAM and Z80 RAM are allocated with
   `vec!` instead of `Box::new([0; N])`, which builds the 64 KB array on the
   stack first, a risk on a device task stack.
7. **A budget test.** `genesoxide-test-harness/tests/startup_heap.rs` tracks
   live heap bytes: a boxed core built with `CoreOptions::device()`, running
   each synthetic workload from a static ROM for 120 frames, must peak under
   192 KB (measured 162 KB, of which 72 KB is the `GenesisCore` struct). It
   also checks that a static ROM load copies nothing and that reloads and
   power cycles do not reallocate.

## Consequences

- The device path now peaks at about 162 KB instead of about 770 KB plus the
  ROM, which leaves room for the firmware's line buffers and audio.
- `GenesisCore` is still about 72 KB by value (VRAM is inline), and `new`
  returns it by value. Firmware should box it at start-up while the stack is
  shallow; constructing it straight on the heap is a possible follow-up.
- A frontend that relied on rewind being on by default in a `no_std` build
  must enable it (`CoreOptions::desktop()` or `Command::SetRewindConfig`).
- `GenesisCore::sram()` is empty for a header-less cart until the game uses
  its SRAM; before, it was 32 KB of zeros.
- Next on the device list (ADR 0014): the firmware crate that reports frame
  time (follow-up 1), then profiling on the device (follow-up 5).
