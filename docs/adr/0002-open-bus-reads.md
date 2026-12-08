# ADR 0002: Open-bus reads return the last prefetched word

- **Status:** Accepted (2026-12-08)
- **Context:** parity audit finding F26 (`docs/parity-audit-2026-07.md`)

## Context

Every 68000 read path ended in `_ => 0`, so a read of an address no device
drives returned 0. On hardware the data lines float and keep the last value
driven onto them. A few titles depend on this. The known case is *Time
Killers*, which reads the Z80 BUSACK register at `0xA11100` and expects the
bits other than the status bit to hold that floating value.

## Decision

1. **What floats.** An undriven read returns the word the 68000 most recently
   prefetched: the word at the program counter after the opcode and extension
   words of the current instruction. A byte read takes the high byte at an
   even address and the low byte at an odd one. This is the model Genesis
   Plus GX uses (`m68k_read_bus_8/16`), and it is accurate for the cases
   games rely on.
2. **How it is tracked.** The CPU's `Bus` trait gets a `fetch_word` method
   (defaulting to `read_word`) for instruction-stream reads. `CoreBus`
   overrides it to note the next prefetch address, and computes the floating
   word only when an undriven read happens. The computation reads cartridge
   space or work RAM without side effects. Mapped reads cost nothing extra and
   nothing new goes into snapshots, because the address comes from the PC.
3. **Where it applies.** The `Unmapped` region; `0x400000-0x7FFFFF` when no
   device is there; unused control registers in `0xA11100-0xA11201` (such as
   reads of the Z80 reset register); and the BUSACK register, which drives only
   bit 0 of its even byte (bit 8 of the word). Its odd byte is entirely open
   bus. Unused I/O-chip and VDP sub-registers still read 0, because those chips
   drive the bus.
4. **Z80 window.** The Z80 reading undriven 68000 space through its banked
   window gets `0xFF`, like Genesis Plus GX's `zbank_unused_r`. The Z80 sees
   no 68000 prefetch.
5. **Proof and tests.** `open_bus.rs` holds the pure lane and BUSACK rules.
   `verus/open_bus.rs` mirrors it and proves them for every word, address and
   status (CI job `verus`). The runtime module has unit tests and proptests of
   the same properties, and `api/tests/open_bus.rs` runs real 68000 code
   against undriven addresses.

## Consequences

- Reads of undriven space now return code words instead of 0. Software that
  happened to work with 0 and breaks with open bus would also break on
  hardware.
- Hardware lock-ups (for example, reading the PSG port at `0xC00011`) are still
  not modelled.
- Work RAM is now mirrored across `0xE00000-0xFFFFFF` (`bus::map_region`), as
  on hardware. Before, `0xE00000-0xFEFFFF` was treated as unmapped, which this
  change would otherwise have turned from reading 0 into reading open bus.
