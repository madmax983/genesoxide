# ADR 0004: Clippy pedantic and nursery lints for every crate

- **Status:** Accepted (2026-12-08)
- **Context:** backlog item "enable clippy pedantic + nursery" (project coding
  standards ask for both groups; CI already ran clippy with `-D warnings` on the
  default lint set)

## Context

Turning on `clippy::pedantic` and `clippy::nursery` across the workspace raised
2,944 warnings. About two thirds came from a handful of lints that fight what an
emulator does on purpose (truncating casts on every bus access, float math on
sample counters), and one family whose suggested fix would change audio output.

## Decision

1. **One policy, in one place.** `[workspace.lints.clippy]` in the root
   `Cargo.toml` sets `pedantic` and `nursery` to `warn`; every crate opts in
   with `[lints] workspace = true`. CI's existing
   `cargo clippy --workspace --all-targets -- -D warnings` step enforces it, so
   there is no separate CI change and a new crate is covered by adding the two
   lines to its manifest.
2. **Workspace-wide allows, each with its reason in `Cargo.toml`:**

   | Lint | Why it is allowed |
   |---|---|
   | `cast_possible_truncation`, `cast_possible_wrap`, `cast_sign_loss` | 8/16/32-bit hardware emulation truncates and reinterprets on purpose. |
   | `cast_precision_loss` | Sample, cycle and ratio math on values far below 2^23. |
   | `suboptimal_flops`, `imprecise_flops`, `manual_midpoint` | The rewrites (`mul_add`, `midpoint`) round differently and would change audio output and the audio goldens. |
   | `similar_names` | Hardware naming comes in families (d0/d1, op1/op2). |
   | `too_many_lines` | Opcode dispatch and table-driven tests. |
   | `struct_excessive_bools` | Structs mirror flag registers. |
   | `unreadable_literal` | 24-bit addresses are written as six hex digits (`0xA11100`) to match the hardware docs. |
   | `match_same_arms` | Decode and cycle tables keep one arm per hardware encoding. |
   | `while_float` | Fractional resamplers loop on `phase >= 1.0`. |

3. **Local allows** carry a comment at the site. The notable ones:
   `cpu/decode.rs` keeps the plain `match`es and by-reference `ea_class` that
   `verus/decode.rs` mirrors (see ADR 0003); `large_stack_arrays` on the
   power-on constructors; test modules that assert bit-exact floats
   (`float_cmp`).
4. **Everything else was fixed**, mostly mechanically (`cargo clippy --fix`
   plus applying clippy's own suggestions): `From` instead of lossless `as`,
   `const fn`, `Self`, `let ... else`, inlined format args, backticks in docs,
   `# Errors` / `# Panics` sections, reasons on `#[ignore]`. No behavior change:
   the default test suite (video goldens, vendored 68000/Z80 SingleStepTests,
   VGM and audio unit tests) passes unchanged. The ROM-gated audio goldens are
   `#[ignore]`d and were not run.
5. `clippy.toml` adds hardware terms (`VBlank`, `HCounter`, `MacDonald`, ...) to
   `doc-valid-idents` instead of wrapping proper nouns in backticks.
6. `scripts/mirror-verus-decode.py` (now `cargo xtask decode-mirror`, ADR 0013) now drops `#![...]` lines and strips
   `const` before locating `decode_ea`, so decoder functions can be `const fn`.

## Consequences

- Nursery lints change between Rust releases, and CI tracks stable. A new
  release can add warnings that fail CI with no code change; fix them (or add a
  reasoned allow here) when that happens. The code is clean on Rust 1.97 and
  1.100.
- Reviewers should expect `#[must_use]`, `const fn` and `# Errors` sections on
  new public APIs.
