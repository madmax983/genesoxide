# ADR 0012: Save-state format upgrades

- **Status:** Accepted (2026-12-11); amended 2026-12-22: format 1 is no longer read
- **Context:** ADR 0010 shipped save-state files as format 1 with a positional
  `bincode` payload and rejected every other version. Any later change to the
  snapshot would have made every existing file unloadable.

## Context

`bincode` writes fields in order with no names, so a file can only be decoded
by the exact type that wrote it. The snapshot types already carry
`#[serde(default)]` on fields added over time (EEPROM, mapper, region, Z80 bus
timing), but those defaults only work in a self-describing format; with
`bincode` they did nothing for files. Keeping old files loading therefore
needs either frozen copies of every old snapshot type tree (about 36 types)
or a payload that names its fields.

## Decision

1. **Format 2 is CBOR** (`ciborium`), which names struct fields and enum
   variants. Adding a snapshot field with a correct `#[serde(default)]`, or
   removing one, needs no version bump. The CBOR payload must be exactly one
   item; trailing bytes are rejected. Files are about the same size as before
   (180 KB vs 173 KB for the fixture).
2. **Version range.** `parse_header` accepts every version from
   `MIN_FORMAT_VERSION` (1) to `FORMAT_VERSION` (2). The header's version
   field is part of `Header` and `encode_header` writes whatever it names,
   so tests can build files as older releases wrote them (`encode_as`). Saves
   always use `FORMAT_VERSION`.
3. **Migration chain.** A change that old CBOR files cannot absorb through
   serde defaults (a rename, a type change, a default that would be wrong)
   bumps `FORMAT_VERSION` and appends a step to `MIGRATIONS`. Step `i`
   rewrites the decoded `ciborium::Value` tree from format
   `FIRST_CBOR_VERSION + i` to the next one, so steps are edits on the data
   rather than conversions between frozen Rust types. A file runs every step
   from `first_migration(version)` to the end, then deserializes into today's
   type. The array's length is `FORMAT_VERSION - FIRST_CBOR_VERSION`, so a
   version bump without a step does not compile.
4. **Format 1** has no field names. It is decoded with `bincode` into the
   format-2 snapshot type, converted to a CBOR tree and then runs the whole
   chain (`decode_with::<T, L>`, where `L` is that type). Today `L` is the
   current `GenesisCoreSnapshot`, which still has format 1's layout.
5. **Fixtures.** `crates/genesoxide-core/tests/fixtures/save-states/v<N>.gxss`
   holds one file per supported format, all from the same machine state. `v1`
   was written by the format-1 code on `trunk` (PR #36) itself. Tests check
   that each loads, that all of them upgrade to identical snapshots, and that
   every supported version has a fixture. Fixtures are never regenerated;
   `write_save_state_fixture` (ignored) writes only a missing current one.
6. **Proof.** `verus/save_state.rs` now proves the header round-trip for
   every supported version, that `parse_header` accepts exactly the supported
   range, that `payload_encoding` picks `bincode` exactly below format 2, and
   that `first_migration` starts each file at the step for its own version and
   never past the end of the chain. The CBOR/bincode codecs and the steps
   themselves are unverified glue covered by tests: a synthetic two-step chain
   (rename plus a new field, then a value rewrite) upgrades format-1 and
   format-2 files in order, a failing step names its version, and arbitrary
   payloads behind a valid header never panic either decoder.

## Consequences

- The first snapshot change that alters its `bincode` layout, even a field
  added with `#[serde(default)]`, breaks format-1 loading, and
  `every_supported_format_has_a_fixture_that_loads` fails (checked by adding a
  probe field). The change must then either freeze `L`: copy the format-2
  snapshot types into a `save_state::v2` module and pass them to
  `decode_with`, or raise `MIN_FORMAT_VERSION` to 2 so format-1 files get a
  clear "unsupported version" error. Format 1 shipped on 2026-12-11, so
  dropping it is likely the cheaper choice; the decision belongs to that PR.
- Format-2 and later files need neither: they keep loading through serde
  defaults and the migration chain.
- Loads build a `Value` tree before deserializing (a few MB of temporary
  memory for a 180 KB file). Save and load are user actions, not per-frame
  work, so this is acceptable. Rewind does not use this path.

## Amendment (2026-12-22): format 1 dropped

The first snapshot changes since this ADR (cartridge boards and controller
ports, the VDP, and the sound chips, in parallel) all alter the `bincode`
layout. Of the two choices above, `MIN_FORMAT_VERSION` is now 2:

- Format 1 was only written on 2026-12-11, between PR #36 and PR #38. Freezing
  about 36 snapshot types to keep those files is not worth it.
- A format-1 file is refused with `FormatError::UnsupportedVersion(1)` before
  anything is decoded, and the running game is untouched. The real `v1.gxss`
  fixture now tests exactly that. Battery saves (`.srm`, `.eep`) are separate
  files and are not affected.
- `bincode`, `PayloadEncoding`, `MIN_DECODABLE_VERSION` and the legacy type
  parameter of `decode_with` are gone; `MIN_FORMAT_VERSION` is also where the
  migration chain starts, with and without `std`.

Points 2, 4 and 6 of the decision and the first consequence describe format 1
as it was before this amendment. Format-2 files keep loading: a new snapshot
field needs only a correct `#[serde(default)]`.
