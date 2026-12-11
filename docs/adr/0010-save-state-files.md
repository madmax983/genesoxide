# ADR 0010: Save-state files

- **Status:** Accepted (2026-12-10); payload format and versioning superseded by
  ADR 0012 (format 2, CBOR, upgrade chain)
- **Context:** the core had `GenesisCore::snapshot` / `restore` (used by rewind)
  but no way to write a state to disk and read it back, and the desktop
  frontend had no save-state keys.

## Context

`GenesisCoreSnapshot` already captures every deterministic piece of machine
state, and rewind proves `snapshot` → `restore` reproduces emulation exactly.
What was missing is a file format and a safe load path. `restore` copies the
RAM/VRAM/CRAM/VSRAM/register buffers with `copy_from_slice`, so a snapshot
with a buffer of the wrong length panicked the emulator, and nothing stopped a
state from one game being loaded into another.

## Decision

1. **Container** (`save_state.rs`). A fixed 20-byte little-endian header
   (magic `GXSS`, format version, reserved 0, CRC-32 of the ROM, payload length,
   CRC-32 of the payload) followed by the `bincode` encoding of the snapshot.
   The ROM CRC is computed once in `load_rom`.
2. **Versioning.** `bincode` is positional, so `#[serde(default)]` does not
   give backward compatibility the way it does for JSON. Any change to the
   snapshot's serialized shape bumps `FORMAT_VERSION`; other versions are
   rejected with a clear error rather than misdecoded. A migration path can be
   added when the first bump happens.
3. **All-or-nothing load.** `GenesisCore::load_state` parses the header, checks
   the payload length (capped at 16 MiB), its CRC and the ROM CRC, decodes the
   payload, and checks the snapshot's buffer lengths (`check_shape`, which is
   exactly `restore`'s precondition) before changing anything. Only then does
   it `restore`. A failed load leaves the running game untouched.
4. **Rewind.** A successful load starts a fresh rewind timeline, because the
   recorded history belongs to the abandoned timeline.
5. **What is not saved.** As with rewind: the ROM, the framebuffer (it shows
   the old picture until the next frame renders) and the audio DSP scratch
   state (rebuilt by `restore`). Battery SRAM and EEPROM are part of the
   snapshot, so loading a state also restores the cartridge save it had then;
   the frontend flushes that to `.srm`/`.eep` as usual.
6. **Desktop.** F5 saves the current slot, F7 loads it, F6 cycles slots 0-9.
   Files are `<rom stem>.ss<slot>` next to the ROM or in `saves_dir`, written
   to a temporary name and renamed, so a failed write keeps the old state.
7. **Proof and tests.** `verus/save_state.rs` mirrors the pure part and proves
   the header round-trips (for any payload after it), `parse_header`,
   `check_body` and `check_shape` each accept exactly their specification, and
   a load reaches `restore` only when all of them pass. CRC-32 and `bincode`
   are unverified glue; proptests check that any single-byte corruption and any
   truncation are rejected and that arbitrary bytes never panic.
   `api/tests/save_state.rs` checks that a loaded state continues frame for
   frame like the original (68000, Z80, VDP timing), and that foreign, corrupt
   and malformed states are rejected without changing the core.

## Consequences

- States are tied to one ROM image by CRC; a re-dumped or patched ROM cannot
  load an old state. This is deliberate: a mismatched ROM would run the saved
  RAM against different code.
- Any field added to the snapshot invalidates existing files until a migration
  is written. Tests catch a forgotten bump only indirectly (decode fails), so
  the rule lives here and in the `FORMAT_VERSION` doc comment.
- Crafted files that pass the CRC can still hold out-of-range values in fields
  other than buffer lengths (for example a scanline past the frame). Those are
  trusted as they are in rewind; the CRC stops accidental corruption.
