# ADR 0013: CI runs `cargo xtask`, written with smop

- **Status:** Accepted (2026-12-11)
- **Context:** CI logic lived in four places: inline `run:` blocks in
  `.github/workflows/ci.yml` (cargo invocations, the coverage steps, a Windows
  `cmd` retry loop for the 240p ROM, the Verus loop), three bash scripts and a
  Python script in `scripts/`.

## Context

The scripts were `fetch-sst-corpus.sh` (198 lines, with two inline Python
programs), `install-verus.sh`, `build-bcd-verifier.sh` and
`mirror-verus-decode.py`. Nothing tested them, they needed bash, curl and
python3, and a contributor reproducing a CI failure had to copy commands out of
the workflow by hand. The YAML and the scripts also disagreed about where pins
lived: the 240p commits were job `env`, the Verus release was a workflow
argument, the corpus commits were script variables.

## Decision

1. **One `xtask` workspace member** (`publish = false`) holds every task.
   `.cargo/config.toml` aliases `xtask = "run --quiet --package xtask --"`;
   `cargo xtask --help` lists the tasks. Every workflow step that does work is
   `cargo xtask <task>`; the YAML only provisions runners (checkout,
   toolchains, apt packages, caches, artifacts).

   | Job | Tasks |
   |-----|-------|
   | `ci` | `fmt`, `build`, `clippy`, `test`, `test-summary` (`ci` runs all five) |
   | `m68k-corpus` / `z80-corpus` | `m68k-corpus` / `z80-corpus` (fetch + run) |
   | `coverage` | `coverage`, then `coverage-gate` after the lcov upload |
   | `build-240p` | `rom240p` |
   | `test-roms` | `bcd-rom`, `test-roms` |
   | `verus` | `verus-install`, `decode-mirror --check`, `verus` |

   Maintenance-only: `fetch-corpus vendored|full|m68k-full|z80-full` and
   `decode-mirror` (rewrite).

2. **smop for the scripting.** `smop` (crates.io, 0.4) with only the features
   used: `sh` (command builders, `echo`, logs, exit codes), `fs`, `path`,
   `env`, `cli` (clap subcommands), `re` (the decoder mirror's regexes) and
   `script` (`script::main` turns errors into exit codes, including a failed
   command's own code). Not `http`: its TLS stack (rustls with aws-lc) adds a
   C build to every job, Windows included, for downloads that only
   `fetch-corpus vendored` makes, so that one calls `curl -fsSL` as the script
   did.

3. **Commands are data.** Each gate builds a `Vec<Cmd>` (argv plus env) and
   `plan::run_all` hands it to smop. Unit tests pin the exact command lines,
   so they assert that each gate runs what the workflow ran before this
   change: the same cargo flags, filters, and `GENESOXIDE_REQUIRE_*`
   variables.

4. **Pins live next to the code that uses them**: corpus commits in
   `xtask/src/corpus.rs`, the Verus release in `xtask/src/verus.rs`, the BCD
   verifier / AS commits in `xtask/src/roms/bcd.rs`, the 240p suite / SGDK
   commits in `xtask/src/roms/suite_240p.rs`. The ROM caches are keyed on
   `hashFiles` of those two ROM files, as the BCD cache was keyed on its
   script, so bumping a pin rebuilds its ROM.

5. **Ports, not rewrites.** Each task keeps its script's behaviour and log
   lines. Checked equivalences:
   - `fetch-corpus vendored` regenerates all 66 committed vector files
     byte-for-byte (the Z80 JSON is written in Python's `json.dump` spacing
     with keys in upstream order, which tests also pin per file);
   - `fetch-corpus full` fetches the same 1604 Z80 and 127 68000 files;
   - `decode-mirror` produces the same `verus/decode.rs` as the Python script,
     on the committed decoder and on an edited one;
   - `test-roms` defaults the ROM paths to where the CI steps put them, so the
     workflow no longer repeats them.

6. **`scripts/` is gone.** New CI logic is a task in `xtask/src`, never a
   script or a multi-line `run:` block.

## Consequences

- `cargo xtask ci` reproduces the main CI job locally; `cargo xtask
  m68k-corpus`, `coverage` and the ROM tasks reproduce the others on Linux.
- The xtask is a workspace crate, so fmt, pedantic clippy, the test job and the
  coverage gate all cover it (no exclusions, ADR 0011).
- Every job compiles the xtask first (about 50 crates, mostly clap and regex).
  Jobs that compiled nothing before (`verus`, `build-240p`) now install a Rust
  toolchain and use the cargo cache; `build-240p` only does so on a ROM cache
  miss.
- `rom240p` runs SGDK's own `bin\make.exe` with SGDK's `GDK`, `GDK_WIN`,
  `SCD_LOADER` and `PATH`, retried up to 10 times as the `cmd` loop was. It
  only runs on Windows; its environment and retry logic are unit-tested on
  Linux.
- The Verus install still shells out to `gh` (release download), `unzip` and
  `rustup`, as the script did.
