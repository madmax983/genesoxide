//! Integration tests for save-state files: determinism across save/load,
//! all-or-nothing loads, and rejection of foreign, corrupt or malformed files.

use super::*;
use crate::save_state::{self as container, FormatError, ShapeField};

/// 68000 program: enable the display, then loop forever bumping D0 and writing
/// it to CRAM entry 0 (the backdrop) and to work RAM. The backdrop color
/// changes many times per line, so the framebuffer depends on exact timing.
const PROGRAM: &[u8] = &[
    0x33, 0xFC, 0x81, 0x44, 0x00, 0xC0, 0x00, 0x04, // move.w #$8144,$C00004
    0x33, 0xFC, 0x87, 0x00, 0x00, 0xC0, 0x00, 0x04, // move.w #$8700,$C00004
    0x52, 0x40, // loop: addq.w #1,d0
    0x23, 0xFC, 0xC0, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x04, // move.l #$C0000000,$C00004
    0x33, 0xC0, 0x00, 0xC0, 0x00, 0x00, // move.w d0,$C00000
    0x33, 0xC0, 0x00, 0xFF, 0x00, 0x00, // move.w d0,$FF0000
    0x60, 0xE6, // bra.s loop
];

/// Z80 program: `ld hl,$1000; loop: inc (hl); jr loop`.
const Z80_PROGRAM: &[u8] = &[0x21, 0x00, 0x10, 0x34, 0x18, 0xFD];

/// ROM with reset vectors pointing at `prog` at 0x200, padded with `tag` so
/// different tags give different ROM CRCs.
fn rom(prog: &[u8], tag: u8) -> Vec<u8> {
    let mut rom = vec![tag; 0x400];
    rom[0..4].copy_from_slice(&0x00FF_0000u32.to_be_bytes());
    rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
    rom[0x200..0x200 + prog.len()].copy_from_slice(prog);
    rom
}

/// Core running [`PROGRAM`] with the Z80 out of reset running [`Z80_PROGRAM`].
fn running_core(tag: u8) -> GenesisCore {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom(PROGRAM, tag)));
    core.z80_ram[..Z80_PROGRAM.len()].copy_from_slice(Z80_PROGRAM);
    core.z80_arbiter = Z80Arbiter::from_parts(false, false, 0, false);
    core
}

fn run_frames(core: &mut GenesisCore, n: u32) {
    for _ in 0..n {
        core.execute(Command::StepFrame);
    }
}

/// The observable machine state two runs must agree on.
fn observe(core: &GenesisCore) -> (Vec<u8>, crate::cpu::CpuSnapshot, Vec<u8>, Vec<u8>, u64) {
    (
        core.framebuffer_rgba().to_vec(),
        core.cpu.snapshot(),
        core.work_ram.to_vec(),
        core.z80_ram.to_vec(),
        core.frame_count,
    )
}

#[test]
fn loaded_state_continues_exactly_like_the_original() {
    let mut original = running_core(0);
    run_frames(&mut original, 5);
    let file = original.save_state().expect("saves");

    let mut restored = running_core(0);
    restored.load_state(&file).expect("loads into a fresh core");

    run_frames(&mut original, 4);
    run_frames(&mut restored, 4);
    assert_eq!(observe(&restored), observe(&original));
    assert_ne!(original.work_ram[0..2], [0, 0], "program must be running");
    assert_ne!(original.z80_ram[0x1000], 0, "Z80 must be running");
}

#[test]
fn loading_rewinds_the_same_core_to_the_saved_point() {
    let mut core = running_core(0);
    run_frames(&mut core, 3);
    let file = core.save_state().expect("saves");
    run_frames(&mut core, 2);
    let expected = observe(&core);

    run_frames(&mut core, 7);
    core.load_state(&file).expect("loads");
    run_frames(&mut core, 2);
    assert_eq!(observe(&core), expected);
}

#[test]
fn state_from_another_rom_is_rejected_and_changes_nothing() {
    let mut other = running_core(0xAA);
    run_frames(&mut other, 2);
    let file = other.save_state().expect("saves");

    let mut core = running_core(0);
    run_frames(&mut core, 1);
    let before = core.snapshot();
    let err = core.load_state(&file).expect_err("foreign state");
    assert_eq!(
        err,
        SaveStateError::Format(FormatError::WrongRom {
            expected: core.rom_crc(),
            found: other.rom_crc(),
        })
    );
    assert_eq!(core.snapshot(), before);
}

#[test]
fn corrupt_state_is_rejected_and_changes_nothing() {
    let mut core = running_core(0);
    run_frames(&mut core, 2);
    let mut file = core.save_state().expect("saves");
    let mid = file.len() / 2;
    file[mid] ^= 0x40;
    run_frames(&mut core, 1);
    let before = core.snapshot();
    assert!(matches!(
        core.load_state(&file),
        Err(SaveStateError::Format(FormatError::ChecksumMismatch { .. }))
    ));
    assert_eq!(core.snapshot(), before);
}

/// Regression: `restore` copies buffers with `copy_from_slice`, which panicked
/// on a well-formed file whose snapshot had a short buffer.
/// Damages one buffer of a snapshot.
type Breaker = fn(&mut GenesisCoreSnapshot);

#[test]
fn malformed_snapshot_is_rejected_instead_of_panicking() {
    let mut core = running_core(0);
    run_frames(&mut core, 1);
    let cases: [(Breaker, ShapeField); 6] = [
        (|s| s.work_ram.truncate(10), ShapeField::WorkRam),
        (|s| s.z80_ram.push(0), ShapeField::Z80Ram),
        (|s| s.vdp.vram.clear(), ShapeField::Vram),
        (|s| s.vdp.cram.pop().map_or((), drop), ShapeField::Cram),
        (|s| s.vdp.vsram.push(0), ShapeField::Vsram),
        (|s| s.vdp.registers.truncate(3), ShapeField::VdpRegisters),
    ];
    for (break_it, field) in cases {
        let mut snap = core.snapshot();
        break_it(&mut snap);
        let file = container::encode(&snap, core.rom_crc()).expect("encodes");
        let before = core.snapshot();
        assert_eq!(
            core.load_state(&file),
            Err(SaveStateError::Format(FormatError::BadShape(field)))
        );
        assert_eq!(core.snapshot(), before);
    }
}

#[test]
fn no_rom_means_no_save_and_no_load() {
    let mut core = GenesisCore::new();
    assert_eq!(core.save_state(), Err(SaveStateError::NoRom));
    let file = running_core(0).save_state().expect("saves");
    assert_eq!(core.load_state(&file), Err(SaveStateError::NoRom));
}

#[test]
fn load_starts_a_fresh_rewind_timeline() {
    let mut core = running_core(0);
    core.execute(Command::SetRewindConfig(CoreOptions::desktop().rewind));
    let file = core.save_state().expect("saves");
    run_frames(&mut core, 6);
    assert!(core.rewind_frames_available() > 0);
    core.load_state(&file).expect("loads");
    assert_eq!(core.rewind_frames_available(), 0);
}

#[test]
fn file_is_versioned_rom_tagged_and_compact() {
    let core = running_core(0);
    let file = core.save_state().expect("saves");
    let header = container::parse_header(&file).expect("valid header");
    assert_eq!(header.rom_crc, core.rom_crc());
    assert_eq!(header.rom_crc, container::crc32(&rom(PROGRAM, 0)));
    assert_eq!(
        u64::from(header.payload_len),
        (file.len() - container::HEADER_LEN) as u64
    );
    assert!(file.len() < 1 << 20, "state is {} bytes", file.len());
}

// ---- Files written by earlier releases keep loading ----
//
// `tests/fixtures/save-states/v<N>.gxss` is the state of `running_core(0)`
// after FIXTURE_FRAMES frames, as format N wrote it. Each is committed once
// and never regenerated: it stands for files users already have. A snapshot
// change that breaks one of them needs a format bump and a migration step
// (see `save_state` module docs and docs/adr/0012-save-state-upgrades.md).

/// Frames run before the fixtures were saved.
const FIXTURE_FRAMES: u64 = 5;

fn fixture_path(version: u16) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/save-states")
        .join(format!("v{version}.gxss"))
}

/// Loads the fixture for `version` into a fresh core.
fn core_from_fixture(version: u16) -> GenesisCore {
    let path = fixture_path(version);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| {
        panic!(
            "{}: {e}. Every format from MIN_FORMAT_VERSION to FORMAT_VERSION needs a \
             committed fixture; write the new one with `cargo test -p genesoxide-core \
             write_save_state_fixture -- --ignored`",
            path.display()
        )
    });
    let header = container::parse_header(&bytes).expect("fixture header parses");
    assert_eq!(
        header.version,
        version,
        "{} holds another version",
        path.display()
    );
    let mut core = running_core(0);
    core.load_state(&bytes)
        .unwrap_or_else(|e| panic!("format {version} fixture no longer loads: {e}"));
    core
}

#[test]
fn every_supported_format_has_a_fixture_that_loads() {
    for version in container::MIN_FORMAT_VERSION..=container::FORMAT_VERSION {
        let mut core = core_from_fixture(version);
        assert_eq!(core.frame_count(), FIXTURE_FRAMES, "format {version}");
        assert_eq!(
            core.z80_ram[..Z80_PROGRAM.len()],
            *Z80_PROGRAM,
            "format {version}"
        );
        assert_ne!(
            core.work_ram[0..2],
            [0, 0],
            "format {version}: program state"
        );
        run_frames(&mut core, 2);
        assert_eq!(core.frame_count(), FIXTURE_FRAMES + 2);
    }
}

#[test]
fn every_format_upgrades_to_the_same_state() {
    let current = core_from_fixture(container::FORMAT_VERSION).snapshot();
    // Empty while only one format is supported.
    #[allow(clippy::reversed_empty_ranges)]
    for version in container::MIN_FORMAT_VERSION..container::FORMAT_VERSION {
        assert_eq!(
            core_from_fixture(version).snapshot(),
            current,
            "format {version} fixture upgrades to a different state than format {}",
            container::FORMAT_VERSION
        );
    }
}

/// Format 1 (`bincode`) is refused by version, not misread, and the running
/// game is untouched. `v1.gxss` is a real file from that release.
#[test]
fn format_1_files_are_refused_by_version() {
    let bytes = std::fs::read(fixture_path(1)).expect("v1 fixture");
    let mut core = running_core(0);
    run_frames(&mut core, 1);
    let before = core.snapshot();
    assert_eq!(
        core.load_state(&bytes),
        Err(SaveStateError::Format(FormatError::UnsupportedVersion(1)))
    );
    assert_eq!(core.snapshot(), before);
}

#[test]
fn old_formats_load_but_saves_use_the_current_one() {
    let core = core_from_fixture(container::MIN_FORMAT_VERSION);
    let file = core.save_state().expect("saves");
    assert_eq!(
        container::parse_header(&file).map(|h| h.version),
        Ok(container::FORMAT_VERSION)
    );
}

/// Writes the fixture for the current format if it does not exist yet. Never
/// overwrites one: old fixtures stand for files already in users' hands.
#[test]
#[ignore = "writes tests/fixtures; run once after bumping FORMAT_VERSION"]
fn write_save_state_fixture() {
    let path = fixture_path(container::FORMAT_VERSION);
    assert!(
        !path.exists(),
        "{} exists; fixtures are never rewritten",
        path.display()
    );
    let mut core = running_core(0);
    run_frames(&mut core, FIXTURE_FRAMES as u32);
    std::fs::create_dir_all(path.parent().expect("has a parent")).expect("mkdir");
    std::fs::write(&path, core.save_state().expect("saves")).expect("writes");
}
