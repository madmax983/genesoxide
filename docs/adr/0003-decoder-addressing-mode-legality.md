# ADR 0003: The 68000 decoder enforces addressing-mode legality

- **Status:** Accepted (2026-12-08)
- **Context:** Verus specs for the 68000 decoder and memory map (backlog item
  in `CLAUDE.md`)

## Context

`cpu::decode` mapped each opcode to an instruction by its fixed bits only. It
never checked that the effective-address fields named a mode the instruction
accepts. Writing the spec made this visible: the decoder accepted 7,040
opcodes that a real 68000 traps as illegal, for example:

- `0x4AFC`, the official `ILLEGAL` instruction, decoded as `TAS #imm`;
- `JMP D0`, `LEA A0,A0`, `MOVE.B A0,D0`, `ADDQ.B #n,A0`, `CLR.L d16(PC)`;
- mode 7 with register 5-7, which names no addressing mode at all and which
  `decode_ea` silently turned into `D0`.

The executor also sent line-A (`0xAxxx`) and line-F (`0xFxxx`) opcodes to the
illegal-instruction vector (4) instead of vectors 10 and 11, and stacked the
address of the next instruction instead of the offending one.

## Decision

1. **Legality in the decoder.** Each instruction's source (and MOVE's
   destination) EA field is checked against its addressing-mode category from
   the M68000 Programmer's Reference Manual (`EaClass`: data, control,
   alterable, data alterable, memory alterable, and the two MOVEM sets).
   Byte operations on `An` and MOVEA.B are illegal. `decode` returns
   `Illegal` for anything else, so an accepted instruction never reaches
   `decode_ea`'s fallback.
2. **Exceptions.** `Illegal` takes vector 4, line A vector 10, line F
   vector 11. All three stack the opcode's own address, as the 68000 does.
3. **Spec and proof.** `verus/decode.rs` mirrors the decoder and proves, for
   every opcode, addressing-mode validity, size-field soundness, the exact
   line-A/line-F/MOVEQ ranges and the fixed opcodes. `verus/bus.rs` mirrors
   `bus::map_region` and proves it equals the documented memory map on the
   low 24 address bits, with work RAM mirrored every 64 KB.
4. **Tests.** The decoder's tests run all 65,536 opcodes against
   per-instruction counts. During development the decoder was compared opcode
   by opcode with the 68000 table of Genesis Plus GX's Musashi core: the two
   agree on legality, on the instruction and on its size for every opcode.
   Proptests cover the EA categories and the bus map.

## Consequences

- Games that execute one of these opcodes now take the exception the
  hardware takes, instead of running a made-up instruction. Some protection
  and debugger code uses `ILLEGAL` or line-A/line-F traps deliberately.
- The SingleStepTests 68000 suite and the existing CPU tests pass unchanged.
