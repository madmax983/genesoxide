# ADR 0003: The decoder rejects invalid effective addresses

- **Status:** Accepted (2026-12-08)
- **Context:** backlog item "Verus specs and proptests for bus mapping and the
  68000 decoder" (CLAUDE.md)

## Context

`cpu::decode` chose an instruction from the opcode's fixed fields and never
looked at whether the effective address (EA) in bits 5-0 suited it. So
`CLR.W #imm`, `LEA D0`, `MOVE.B A0,D1`, `JMP -(A0)`, MOVE to a PC-relative
destination, and the reserved encodings mode 7 / register 5-7 all decoded as
real instructions. `decode_ea` turned the reserved encodings into `D0` with a
comment that they "will be caught elsewhere"; nothing caught them. A real
68000 takes the illegal-instruction exception for every one of these.

Separately, line A (`0xAxxx`) and line F (`0xFxxx`) opcodes went to vector 4
instead of their own vectors 10 and 11, and all three exceptions stacked the
address of the *next* instruction rather than the offending opcode.

Writing the Verus spec made the gap obvious: there was no way to state
"every decoded instruction is a real 68000 instruction" that the code met.

## Decision

1. **EA classes.** `EaClass` names the addressing categories of the MC68000
   Programmer's Reference Manual (data, memory alterable, control, ...), plus
   the two MOVEM-specific sets. `ea_allowed(class, mode, reg)` says whether an
   encoding is in a class; `ea_class(instr, opcode)` gives the class an
   instruction's bits 5-0 must be in, or `None` if those bits are not an EA.
2. **One gate.** `decode` decodes the fixed fields, then returns `Illegal` if
   the EA is outside its class. `decode_move` checks MOVE's destination
   (data alterable) the same way. Executors therefore never see an invalid
   EA and need no checks of their own. Bit 11 of a memory shift (the 68020
   bit-field group) is also rejected.
3. **Exceptions.** `Illegal` uses vector 4, `LineA` 10, `LineF` 11, each
   costing 34 cycles and stacking the opcode's own address (PC − 2).
4. **Proof.** `verus/decode.rs` states the PRM categories as tables over the
   twelve addressing modes, proves `ea_allowed` equal to them, and proves
   `decode` admits only in-category EAs, decodes line A/F exactly from their
   groups, and never returns an instruction from another opcode group.
   `verus/bus.rs` does the same for the memory map.
5. **Mirror.** The Verus file's executable half is generated from the
   runtime decoder by `scripts/mirror-verus-decode.py` (now `cargo xtask decode-mirror`, ADR 0013); CI fails if it is
   stale, so the proof always covers the code that ships.

## Consequences

- Games that execute garbage (or deliberately use illegal opcodes as traps)
  now see the same exception as on hardware. The SingleStepTests 68000 subset
  and every existing test still pass, so valid encodings are unaffected.
- The decoder targets the 68000 only: modes the 68010/68020 added (for
  example `TST An` or `CMPI` to PC-relative) are illegal, as on the Genesis.
- Changing `cpu/decode.rs` now needs the mirror script run; the spec half of
  `verus/decode.rs` is edited by hand.
