//! 240p Test Suite (Artemio Urbina, GPL-2) golden screens.
//!
//! Each scene powers on the ROM, drives its menus with scripted pad presses,
//! and compares the final frame against `tests/goldens/240p/<scene>.rgba`.
//! The emulator is deterministic, so the same script always lands on the same
//! frame.
//!
//! CI builds the ROM from a pinned commit (`.github/workflows/ci.yml`, job
//! `build-240p`) and points [`SUITE_240P_ROM_ENV`] at it. Without the variable
//! these tests skip, unless `GENESOXIDE_REQUIRE_TEST_ROMS` is set.
//!
//! * `GENESOXIDE_BLESS=1` writes the goldens instead of comparing.
//! * `GENESOXIDE_240P_DUMP=1` prints each frame as a gzip+hex line
//!   (`GOLDEN240P <scene> <width> <height> <hex>`), so a frame rendered on a CI
//!   runner can be inspected or blessed from the job log.

use std::fmt::Write as _; // `write!` into a String cannot fail
use std::io::Write as _;

use genesoxide_core::{Button, Command, GenesisCore};
use genesoxide_test_harness::{SUITE_240P_ROM_ENV, compare_framebuffers, external_test_rom};

/// One step of a pad script.
#[derive(Clone, Copy)]
enum Step {
    /// Run this many frames with no buttons held.
    Wait(u32),
    /// Hold a button on port 0 for [`PRESS_FRAMES`], release it, then run
    /// [`AFTER_PRESS_FRAMES`]. The suite reacts to presses (edges) once per frame.
    Press(Button),
}

use Step::{Press, Wait};

const PRESS_FRAMES: u32 = 3;
const AFTER_PRESS_FRAMES: u32 = 12;
/// Frames for the intro ("KORDAMP PRESENTS" fade) to finish and the main menu
/// to appear.
const BOOT: Step = Wait(300);
/// Frames for a menu change or a pattern to fade in and settle.
const SETTLE: Step = Wait(90);

fn run_script(rom: &[u8], script: &[Step]) -> (Vec<u8>, (u32, u32)) {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom.to_vec()));
    let frames = |core: &mut GenesisCore, n: u32| {
        for _ in 0..n {
            core.execute(Command::StepFrame);
        }
    };
    for &step in script {
        match step {
            Wait(n) => frames(&mut core, n),
            Press(button) => {
                core.execute(Command::PressButton { port: 0, button });
                frames(&mut core, PRESS_FRAMES);
                core.execute(Command::ReleaseButton { port: 0, button });
                frames(&mut core, AFTER_PRESS_FRAMES);
            }
        }
    }
    (
        core.framebuffer_rgba().to_vec(),
        core.framebuffer_dimensions(),
    )
}

fn dump_frame(scene: &str, frame: &[u8], (w, h): (u32, u32)) {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(frame).expect("gzip into memory");
    let bytes = gz.finish().expect("gzip into memory");
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(hex, "{b:02x}");
    }
    eprintln!("GOLDEN240P {scene} {w} {h} {hex}");
}

/// Runs `script` and checks the final frame against the scene's golden.
fn check_scene(scene: &str, script: &[Step]) {
    let Some(rom) = external_test_rom(SUITE_240P_ROM_ENV) else {
        return;
    };
    let (frame, dims) = run_script(&rom, script);
    assert!(
        frame.chunks(4).any(|px| px[..3] != [0, 0, 0]),
        "240p scene `{scene}` is blank"
    );
    if std::env::var_os("GENESOXIDE_240P_DUMP").is_some() {
        dump_frame(scene, &frame, dims);
    }

    let path = format!(
        "{}/tests/goldens/240p/{scene}.rgba",
        env!("CARGO_MANIFEST_DIR")
    );
    if std::env::var_os("GENESOXIDE_BLESS").is_some() {
        std::fs::create_dir_all(std::path::Path::new(&path).parent().expect("has parent"))
            .expect("create goldens dir");
        std::fs::write(&path, &frame).expect("write golden");
        eprintln!("blessed golden: {path}");
        return;
    }
    let golden = std::fs::read(&path).unwrap_or_else(|e| {
        panic!("missing golden {path}: {e}. Bless with GENESOXIDE_BLESS=1 (see README)")
    });
    let diff = compare_framebuffers(&frame, &golden);
    assert_eq!(
        diff, 0,
        "240p scene `{scene}`: {diff} pixels differ from golden"
    );
}

// Main menu: Test Patterns, Video tests, Audio tests, Hardware tools, Help,
// Options, Credits. Test Patterns: Color & Black Levels, Geometry, ...
// Color & Black Levels: Pluge, Color Bars, EBU, SMPTE, Referenced, Color Bleed,
// Gray Ramp, White & RGB, 100 IRE, Sharpness. Geometry: Monoscope, Grid, ...
// Video tests: Drop Shadow, Striped Sprite, Lag, Timing & Reflex, Scroll, Grid
// Scroll, Horiz/Vert Stripes, Checkerboard, ...

/// Main menu -> Test Patterns -> Color & Black Levels.
const COLOR_MENU: [Step; 5] = [BOOT, Press(Button::A), SETTLE, Press(Button::A), SETTLE];

fn color_pattern(downs: usize) -> Vec<Step> {
    let mut script = COLOR_MENU.to_vec();
    script.extend(std::iter::repeat_n(Press(Button::Down), downs));
    script.extend([Press(Button::A), SETTLE]);
    script
}

#[test]
fn main_menu() {
    check_scene("main_menu", &[BOOT]);
}

#[test]
fn color_bars() {
    check_scene("color_bars", &color_pattern(1));
}

#[test]
fn smpte_color_bars() {
    check_scene("smpte_color_bars", &color_pattern(3));
}

#[test]
fn gray_ramp() {
    check_scene("gray_ramp", &color_pattern(6));
}

#[test]
fn grid() {
    check_scene(
        "grid",
        &[
            BOOT,
            Press(Button::A),
            SETTLE,
            Press(Button::Down),
            Press(Button::A),
            SETTLE,
            Press(Button::Down),
            Press(Button::A),
            SETTLE,
            // "Display Mode" dialog: keep 320x224.
            Press(Button::A),
            SETTLE,
        ],
    );
}

#[test]
fn striped_sprites() {
    check_scene(
        "striped_sprites",
        &[
            BOOT,
            Press(Button::Down),
            Press(Button::A),
            SETTLE,
            Press(Button::Down),
            Press(Button::A),
            SETTLE,
        ],
    );
}

#[test]
fn checkerboard() {
    let mut script = vec![BOOT, Press(Button::Down), Press(Button::A), SETTLE];
    script.extend(std::iter::repeat_n(Press(Button::Down), 7));
    // Second A answers the "Display Mode" dialog with 320x224.
    script.extend([Press(Button::A), SETTLE, Press(Button::A), SETTLE]);
    check_scene("checkerboard", &script);
}
