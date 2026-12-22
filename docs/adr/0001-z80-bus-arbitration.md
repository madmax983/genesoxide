# ADR 0001: Lockstep Z80 execution and a timed bus arbiter

- **Status:** Accepted (2026-12-07); amended by ADR 0019 (no grant in reset)
- **Context:** parity audit findings F18 and F29 (`docs/parity-audit-2026-07.md`)

## Context

The 68000 shares the Z80's bus (Z80 RAM and the YM2612 at `0xA00000`) through
the BUSREQ/BUSACK handshake at `0xA11100`, and controls the Z80's /RESET at
`0xA11200`. Before this change:

- BUSREQ was a plain boolean and the grant bit read back with zero latency.
- The 68000 ran a whole scanline, then the Z80 ran 228 T-states in one burst if
  the bus had been free at *any* point during the line (a sticky
  `z80_bus_released_this_scanline` flag). A 68000 that held the bus for 95% of
  a line still gave the Z80 the full line.
- A Z80 reset release only took effect after the 68000's line, so a 68000
  handshake that released reset and then polled Z80 RAM could not see the Z80's
  work in the same line.
- Z80 accesses to the 68000 bus (banked window) cost nothing on either side.

## Decision

1. **Arbiter state machine** (`crates/genesoxide-core/src/z80_arbiter.rs`):
   pure, CPU-agnostic, timed in absolute master ticks. It holds BUSREQ, RESET,
   the tick at which BUSACK asserts, and a latched reset release. BUSACK for a
   fresh request asserts when the Z80 finishes its current machine cycle,
   bounded by 5 Z80 T-states. A Z80 held in reset never grants (ADR 0019).
2. **Lockstep Z80**: `GenesisCore::sync_z80_to(tick)` runs the Z80 to `tick`,
   executing only while `Z80Arbiter::z80_may_run` holds. It is called before
   every 68000 instruction (with that instruction's start tick) and at the end
   of each scanline. Arbitration and shared-RAM ordering are therefore exact to
   one 68000 instruction.
3. **Wait states** (values from BlastEm): a Z80 banked-window access costs the
   Z80 3 T-states and the 68000 8 cycles; a 68000 access to the Z80 area costs
   the 68000 one wait state.
4. **Proof and tests**: `verus/z80_arbiter.rs` mirrors the arbiter and proves
   mutual exclusion, bounded latency, prompt release, grant monotonicity and
   the reset-edge rule (CI job `verus`). The runtime module has unit tests and
   a proptest of the same properties; `api/tests/arbitration.rs` covers the
   integrated timing.

```mermaid
stateDiagram-v2
    [*] --> Reset: power on
    Reset --> ReleasePending: write 0xA11200 = 1
    ReleasePending --> Z80Owns: sync applies Z80 reset (PC = 0)
    Z80Owns --> AckPending: write 0xA11100 = 1
    AckPending --> M68kOwns: Z80 finishes M-cycle (≤ 5 T)
    M68kOwns --> Z80Owns: write 0xA11100 = 0
    AckPending --> Z80Owns: write 0xA11100 = 0
    Z80Owns --> Reset: write 0xA11200 = 0
    M68kOwns --> Reset: write 0xA11200 = 0
```

```mermaid
sequenceDiagram
    participant M as 68000 loop
    participant S as sync_z80_to
    participant A as Z80Arbiter
    participant Z as Z80
    loop each 68000 instruction
        M->>S: sync to instruction start tick
        S->>A: z80_may_run(z80_tick)?
        A-->>S: yes / no
        S->>Z: execute instructions (or let time pass)
        M->>M: execute instruction (may write BUSREQ / RESET)
        M->>A: write_busreq(tick, z80_tick)
    end
    M->>S: sync to line end
```

## Consequences

- The Z80 gets exactly the time the bus is free; tight 68000 polling loops see
  realistic BUSACK latency and Z80 progress within the same scanline.
- Z80-timed YM2612/PSG writes are now interleaved with 68000 writes in time
  order on the shared master-tick timeline (previously all 68000 writes of a
  line preceded all Z80 writes).
- Cost: roughly 5% more host time per frame (measured with the
  `frame_throughput` bench), from one sync check per 68000 instruction.
- Remaining approximation: the Z80 is advanced in whole instructions, so it can
  run up to one instruction past a 68000 write; the BUSACK latency is capped so
  the 68000 never waits longer than a real machine cycle.
- Snapshots carry the BUSACK remaining latency, the Z80's lead over the
  snapshot point, and owed 68000 stall cycles (all `serde(default)`, so older
  save states still load).
