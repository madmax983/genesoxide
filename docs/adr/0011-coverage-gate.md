# ADR 0011: Line-coverage gate in CI

- **Status:** Accepted (2026-12-11)
- **Context:** the project target is 85-90% test coverage, but nothing measured
  it. The `coverage_summary` test only reports which suites ran, not which
  lines they reached.

## Context

A first `cargo llvm-cov --workspace` run measured 84.4% of lines. Most of the
gap was one file: the Z80 executor (`z80/execute.rs`) at 42%, because the
committed SingleStepTests subset exercises only 27 of the 1604 Z80 opcode
files, and the full Z80 corpus was opt-in and never run in CI. Its fetch path
was also broken: it listed files through the GitHub contents API, which returns
at most 1000 entries.

Run against the full corpus (1.6M vectors), the Z80 passes every vector and
the executor reaches 97%. With the full 68000 corpus as well, the workspace
reaches 89.3% of lines.

## Decision

1. **Full Z80 corpus in CI.** `scripts/fetch-sst-corpus.sh --z80-full` clones
   SingleStepTests/z80 at a pinned commit (git, not the contents API). The
   `z80-corpus` job runs `full_suite` in release mode with
   `GENESOXIDE_REQUIRE_CORPUS=1`, which turns a missing or partial corpus into
   a failure, as the `m68k-corpus` job already does.
2. **Coverage job.** The `coverage` job runs the workspace tests and both full
   CPU corpora under `cargo-llvm-cov`, publishes the per-file summary to the
   job summary, uploads `lcov.info`, and fails when workspace line coverage is
   below `COVERAGE_MIN_LINES` (85).
3. **No exclusions.** Every crate counts, including the desktop frontend's
   window and audio-device glue (18% and 53%), which headless tests cannot
   reach. Excluding it would raise the number without testing anything more.
4. **Threshold.** 85 is the floor of the target range and leaves about four
   points of headroom over the measured 89.3%, so ordinary changes do not trip
   it while a large untested addition does. Raise it as coverage grows.

Dead code found on the way was removed: `z80/decode.rs` was an unused stub
decoder (the executor decodes inline).

## Consequences

- A PR that adds a large amount of untested code fails CI.
- Coverage is measured on debug instrumented builds, so the coverage job is
  the slowest CI job (a few minutes); the corpus jobs keep release-mode runs
  for fast correctness signal.
- Lowest files today, if the threshold needs room: `eeprom.rs` (74%),
  `ym2612.rs` (80%), the desktop crate, and `vgm.rs` / `ymfm_reference.rs` in
  the test harness.

## Running locally

```
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov --locked
scripts/fetch-sst-corpus.sh --m68k-full
scripts/fetch-sst-corpus.sh --z80-full
cargo llvm-cov clean --workspace
cargo llvm-cov --no-report --workspace
cargo llvm-cov --no-report -p genesoxide-test-harness --test z80_suite -- --ignored full_suite
cargo llvm-cov --no-report -p genesoxide-test-harness --test m68k_suite -- --ignored no_exception_suite
cargo llvm-cov report --summary-only --fail-under-lines 85
```
