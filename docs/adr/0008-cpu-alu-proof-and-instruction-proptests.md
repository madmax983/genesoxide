# ADR 0008: Prove the 68000 ADD/SUB core; property-test both CPUs' instructions

- **Status:** Accepted (2026-12-10)
- **Context:** last backlog item, "proptests on CPU instruction semantics"
  (CLAUDE.md)

## Context

Both CPUs are checked against the `SingleStepTests` per-opcode vectors (a
vendored subset in CI, the full corpus opt-in). Those vectors pin exact
hardware traces, but only for the inputs they happen to contain. Nothing
checked what the instructions *mean* across the input space: that C is the
unsigned carry, V the signed overflow, that Bcc after CMP branches on the
comparison its mnemonic names, that ADDX chains are multi-precision
arithmetic, and so on.

The 68000 flag logic was also spread over five near-duplicate helpers
(`set_flags_add`, `_addx`, `_sub`, `_subx`, `_cmp`) that each recomputed
carry and overflow with bit tricks, and every caller computed the result
separately with `wrapping_add`/`wrapping_sub`.

## Decision

1. **One ALU core.** `cpu/alu.rs` computes value and N/Z/V/C for every add
   (`alu::add`: ADD, ADDI, ADDQ, ADDX) and every subtract or compare
   (`alu::sub`: SUB, SUBI, SUBQ, SUBX, NEG, NEGX, CMP, CMPA, CMPI, CMPM) on
   operands truncated to the operation size, in `u64`, with comparisons instead
   of bit tricks. `alu::condition` is the condition table for Bcc/DBcc/Scc.
   The executor's `flags_add`/`flags_sub`/... wrappers only write the result
   into the SR, applying X (= C except for CMP) and sticky Z (ADDX/SUBX/NEGX).
2. **Proof.** `verus/cpu_alu.rs` mirrors `alu.rs` and proves, for every
   operand, size and extend bit, that the value is the sum or difference mod
   2^n, C is the unsigned carry/borrow, V is set exactly when the
   two's-complement result does not fit, N and Z describe the value, and after
   a compare each of HI/LS/CC/CS/NE/EQ/GE/LT/GT/LE holds exactly when the
   unsigned or signed comparison it names holds. It also proves the 16
   conditions form 8 complementary pairs.
3. **Instruction proptests.** `cpu/prop_tests.rs` and `z80/prop_tests.rs`
   run real opcodes through the executors on random registers and flags (biased
   towards 0, all-ones and sign boundaries) and compare with an independent
   model in `i64`/`i128` arithmetic. Besides values and flags they check what
   must *not* change (upper bits of byte/word destinations, other registers,
   X for CMP/MOVE/ROd, C for Z80 INC/DEC, S/Z/PV for `ADD HL`), and composite
   properties: ADDX/SUBX and `ADC/SBC HL` chains equal 64/32-bit arithmetic,
   ABCD/SBCD `-(Ay),-(Ax)` chains equal 8-digit decimal arithmetic, DAA after
   BCD ADD/SUB is decimal arithmetic, rotates round-trip, CMP→Scc/Bcc decide by
   the comparison.
4. **What stays unproved.** Shifts/rotates, multiply/divide, BCD and the whole
   Z80 are covered by the proptests and `SingleStepTests`, not by Verus. Their
   runtime code is loop- or table-shaped and the proofs would cost more than the
   bugs they could still find; revisit if a bug turns up there.

## Consequences

- The proptests found one real bug: `DIVS.W` of `0x8000_0000` by `-1` divided
  in `i32` and panicked the emulator (`i32::MIN / -1`). It now divides in `i64`
  and takes the ordinary overflow path (V set, Dx unchanged), as the 68000
  does: its quotient 2^31 does not fit in 16 bits. (Musashi special-cases this
  input to a zero result; the hardware's overflow check fires first.)
- A change to ADD/SUB/CMP flag behavior now has to change the Verus spec first,
  like the other proved modules.
- Default proptest runs (256 cases per property) add about a second to
  `cargo test -p genesoxide-core`. Set `PROPTEST_CASES` higher for a deeper
  local sweep; every property passed at 20,000 cases.
