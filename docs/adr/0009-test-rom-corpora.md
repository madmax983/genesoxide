# ADR 0009: Freely licensed CPU corpora and test ROMs in CI

- **Status:** Accepted (2026-12-10)
- **Context:** Mark asked whether there are golden test ROMs we can fetch and
  run in CI. The committed 68000 vectors came from SingleStepTests/680x0, which
  has no license file (`tests/m68000-tests/README.md` flagged it).

## Context

CI already ran the SingleStepTests Z80 subset (MIT), a 68000 subset from the
unlicensed 680x0 corpus, the F1 boot proof and video goldens built from our own
`RomBuilder` ROMs. Nothing exercised the core with third-party Genesis
software, and the 68000 data had no license.

Candidates and their licenses (checked 2026-12-09):

| Source | License | Used |
|---|---|---|
| SingleStepTests/m68000 (MAME microcoded 68000) | MIT | Yes: vendored subset + full corpus job |
| SingleStepTests/680x0 (Tom Harte) | none | Replaced |
| Flamewing 68k-bcd-verifier | GPL-3 | Yes: built in CI |
| 240p Test Suite (Artemio Urbina) | GPL-2 | Yes: built in CI |
| ZEXDOC/ZEXALL | GPL-2 | No: needs a CP/M shim, the Z80 SST suite covers more |
| Nemesis VDP FIFO / sprite masking ROMs | none | No |
| MD Soft Checker | (C) Sega | No |

The repository has no LICENSE file, so GPL ROMs are not committed.

## Decision

1. **68000 vectors come from the MIT corpus.** The format is the one
   `m68k_tests.rs` already parses, so the vendored files are upstream files cut
   to their first 150 tests (`scripts/fetch-sst-corpus.sh`, now `cargo xtask fetch-corpus`, ADR 0013), with no
   conversion. The commit is pinned. The `m68k-corpus` CI job runs every file
   (`no_exception_suite`, `GENESOXIDE_REQUIRE_CORPUS=1`).
2. **Core fixes the corpus found.** Each matches GPGX's cycle table too:
   - BCHG/BCLR with a data-register destination take 2 clocks less when the
     bit is in the low word (BCHG 6/8 dynamic, 10/12 static; BCLR 8/10,
     12/14), as BSET already did.
   - MOVE to SR and MOVE to CCR cost 12 + EA time (they were a flat 12).
   - DIVU overflow sets N and clears Z. The PRM calls them undefined. MAME's
     microcode sets N and clears Z. GPGX sets N ("fixes Blood Shot") and
     leaves Z. We follow the microcode for Z; the old code, which kept both,
     was tuned to the unlicensed 680x0 corpus.
3. **`LINK A7` stays on GPGX's behavior.** The MIT corpus pushes A7's value
   from before the decrement; GPGX and the 680x0 corpus push the decremented
   value. Until hardware evidence settles it, the core keeps GPGX's value and
   `m68k_tests::is_reference_divergence` skips opcode 0x4E57 in both suites.
   This is the only skipped non-exception vector.
4. **Third-party ROMs are built in CI from pinned commits and never
   committed.** `scripts/build-bcd-verifier.sh` (now `cargo xtask bcd-rom`, ADR 0013) builds Macroassembler AS and
   the BCD verifier on Linux. The 240p Test Suite only builds with its 2014
   SGDK 1.11 fork, whose toolchain is Windows binaries, so the `build-240p`
   job builds it on `windows-latest` (as the suite's own CI did) and passes
   it to `test-roms` as an artifact. Both ROMs are cached by commit.
   Tests read the ROM path from `GENESOXIDE_BCD_VERIFIER_ROM` /
   `GENESOXIDE_240P_ROM` and skip without it, except under
   `GENESOXIDE_REQUIRE_TEST_ROMS=1`, which CI sets.
5. **What the ROM tests assert.** The BCD verifier keeps its failure counts in
   work RAM (`$FFFF00`); the test requires all six counts to be zero after the
   run. The 240p tests drive the menu with scripted pad input and compare
   whole frames against goldens in `tests/goldens/240p/`, which are our
   emulator's output, checked by eye against the suite's documented patterns
   when blessed.

## Consequences

- The 68000 data is MIT, and the full corpus gates every PR.
- `move.w #imm,sr` costs 16 cycles, so the three `midline_*` video goldens,
  whose builder ROMs use it, were re-blessed; their pixel assertions still pass.
- CI gains three jobs. `build-240p` uses a Windows runner but is a cache hit
  after the first run.
- Bumping a pinned commit is a deliberate change: re-run locally, re-bless
  the 240p goldens if the suite's screens changed.
