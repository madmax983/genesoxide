# ADR 0019: CPU, bus and interrupt parity with Genesis Plus GX

- Status: Accepted
- Date: 2026-12-22
- Amends: ADR 0001 (who may use the Z80's bus, and when it is granted)

## Context

The July parity audit is closed apart from F1 and F28, but it left two leads
open: the write-back of the 68000's `TAS`, and 68000 word writes to Z80 RAM.
Checking them against Genesis Plus GX (GPGX, commit `6f6d34f4`) meant reading
its memory map, interrupt and Z80 bus code side by side with ours, and that
turned up more differences. The ones a game can notice:

- V-blank and H-blank interrupts were dropped when they happened while
  disabled, and a V-interrupt could be lost to an H-interrupt acknowledge.
- The first H-interrupt of a frame came one line late.
- The V-interrupt was raised at the very start of the first blanking line,
  before a game polling the V-blank flag could see it.
- The 68000 could reach Z80 RAM without holding the Z80's bus, and a Z80 held
  in reset granted its bus.
- The VDP and the Z80 control registers answered only at their main
  addresses, not at their mirrors.
- The Z80 could read work RAM through its banked window, and could not
  reach the VDP through it.

## Decision

### Interrupts (`vdp_interrupt.rs`, `verus/vdp_interrupt.rs`)

1. **Pending and enabled are separate.** An event always sets its pending bit.
   The enable bits only gate the level the VDP drives, so enabling an
   interrupt late delivers the one that is waiting. V (6) wins over H (4).
2. **An acknowledge clears exactly the interrupt being driven.**
3. **Enabling a pending interrupt lets one more 68000 instruction run**, unless
   the write came from a `MOVE.L`, as in GPGX.
4. **The H counter is reloaded on the frame's last line.** With register
   `0x0A` = N the first H-interrupt is on line N. It is clocked on every
   active line and on the first blanking line.
5. **The V-interrupt is raised 788 (H40) or 770 (H32) master clocks into the
   first blanking line**, after the V-blank flag. The Z80's /INT rises with it
   and falls at the end of that line.

```mermaid
sequenceDiagram
    participant V as VDP
    participant M as 68000
    participant Z as Z80
    Note over V: first blanking line starts
    V->>V: V-blank flag set
    V->>M: level 4, if the H counter expired
    Note over V: +788 / +770 master clocks
    V->>M: level 6, if enabled (else stays pending)
    V->>Z: /INT low
    Note over V: line ends
    V->>Z: /INT high
```

### Z80 bus (`z80_arbiter.rs`, `verus/z80_arbiter.rs`)

6. **The bus is granted only while BUSREQ is set and /RESET is released.** The
   status bit at `0xA11100` reads 1 while the Z80 is in reset. This replaces
   ADR 0001's "in reset it asserts at once". Game boot code releases /RESET as
   part of the handshake.
7. **The 68000 reaches the Z80 area only under the same condition.** Otherwise
   its reads are open bus and its writes are lost. As in GPGX, the access is
   open from the request on: it does not wait for the ≤ 5 T-state BUSACK
   latency, which only the status bit shows.
8. A soft reset puts the arbiter, the Z80 and the bank register back in their
   power-on state.

### Memory map (`bus.rs`, `verus/bus.rs`)

9. The VDP answers at every address in `0xC00000`-`0xDFFFFF` whose masked bits
   (`0xE700E0`) are those of `0xC00000`; the rest of that range is open bus.
10. BUSREQ and /RESET decode by page (`0xA111xx`, `0xA112xx`). Only the even
    byte matters.
11. The Z80 area is 32 KB, mirrored at `0xA08000`.
12. Byte accesses to the VDP ports behave as GPGX's, and the six bits of the
    status word that the VDP does not drive are open bus.
13. **A 68000 word access to Z80 RAM moves one byte.** A write stores the high
    byte at the even address. A read returns that byte in both halves.
14. **`TAS` on memory does not write back.** `Bus::tas_writes_back` is true by
    default, so the CPU test corpora still see the documented instruction, and
    the console's bus returns false.
15. **The Z80's banked window** reads `0xFF` from work RAM and from the
    `0xA0xxxx`-`0xA1xxxx` control area, and reaches the VDP ports. A banked access made during a
    68000-stalling DMA waits until the DMA ends.

### 68000 refresh

16. The 68000 loses 2 cycles to RAM refresh every 126 cycles, as in GPGX.

## Consequences

- Games that depend on a pending V-interrupt, on exact H-interrupt lines or on
  VDP mirrors now see what GPGX gives them.
- Four goldens moved and were re-recorded. In `hint_raster_bands` each of the
  13 band edges is one line higher (rule 4). The three `midline_*` scenes are
  cycle-counted loops that shift with refresh (rule 16): with the refresh delay
  set to 0 they match the old goldens exactly.
- `RomBuilder::z80_busreq_poll` did not release /RESET, so it would hang under
  rule 6, and in GPGX. It now releases it first, as real boot code does.
- The snapshot gains the refresh and interrupt-delay counters, both with
  `#[serde(default)]`. The save-state format stays at 2 and older files load.
- The firmware's reference checksums (ADR 0018) changed: the scene's main loop
  moves its sprites as fast as the 68000 runs, and refresh slows it.
- The `scene` workload costs about 4% more host instructions per frame (14.30M
  to 14.88M) and still allocates nothing.

## Known differences left in place

- Address-error exceptions are not raised, and the privileged `SR`
  instructions do not check for supervisor mode.
- GPGX locks the 68000 up on some illegal addresses. We return open bus, and
  keep 68000 writes to the PSG through `0xA07Fxx` working.
- An H-interrupt is delivered at the end of its line, so its handler's writes
  show from the next line.
- The TMSS register is ignored (F28, harmless).
- YM2612 mirrors, status reads and word writes, and which DMA types stall the
  68000, are separate work.
