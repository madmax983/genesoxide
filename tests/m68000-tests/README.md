# Vendored m68000 (68000) SingleStepTests subset

This directory holds a small, **committed** subset of Motorola 68000 processor
test vectors, consumed by `crates/genesoxide-test-harness/tests/m68k_suite.rs`.

## Source and license

- Upstream repo: <https://github.com/SingleStepTests/m68000>, generated from
  MAME's microcoded 68000 core.
- License: **MIT** (Copyright (c) 2024 SingleStepTests). The full text is in the
  upstream `LICENSE` file.
- Pinned commit: `64b253116a3de04aaac4346c43680960dc9b67e5` (`M68K_COMMIT` in
  `scripts/fetch-sst-corpus.sh`).
- Path in upstream: `v1/<OP>.json.bin`.

Until 2026-12 these vectors came from SingleStepTests/680x0, which has no
license file. See `docs/adr/0009-test-rom-corpora.md`.

## What is vendored

The upstream files are already in the binary format `m68k_tests.rs` parses, so
nothing is converted. Each vendored file is its upstream file cut to the first
**150 tests** (about 2.7 MB for 39 opcodes). The exact list is the `VENDORED`
constant in `m68k_suite.rs`, mirrored by `M68K_VENDORED` in the fetch script.

These files MUST be present in a clean checkout: `m68k_suite.rs` **panics** (does
not skip) if a vendored file is missing.

Two kinds of vectors are skipped at run time (`m68k_tests::is_skipped_vector`):

- address-error / privilege exception vectors, because the core does not
  implement the group-0 exception stack frames they assert;
- `LINK A7` (opcode 0x4E57), a documented divergence: the corpus pushes A7 from
  before the decrement, GPGX pushes the decremented A7, and the core follows
  GPGX.

## Regenerating / the full corpus

Refresh this vendored subset (both the 68000 and Z80 subsets):

```
scripts/fetch-sst-corpus.sh
```

Fetch the full 68000 corpus (127 files, ~317k vectors) into the gitignored
`tests/m68000-tests-full/v1/` and run it, as the `m68k-corpus` CI job does:

```
scripts/fetch-sst-corpus.sh --m68k-full
cargo test --release -p genesoxide-test-harness --test m68k_suite no_exception_suite -- --ignored --nocapture
```
