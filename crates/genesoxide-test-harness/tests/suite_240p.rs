//! 240p Test Suite (Artemio Urbina, GPL-2) golden screens.
//!
//! CI builds the ROM from a pinned commit (`.github/workflows/ci.yml`, job
//! `build-240p`) and points [`SUITE_240P_ROM_ENV`] at it. Without the variable
//! these tests skip, unless `GENESOXIDE_REQUIRE_TEST_ROMS` is set.

use genesoxide_core::{Command, GenesisCore};
use genesoxide_test_harness::{SUITE_240P_ROM_ENV, external_test_rom};

#[test]
fn suite_240p_boots_to_a_visible_screen() {
    let Some(rom) = external_test_rom(SUITE_240P_ROM_ENV) else {
        return;
    };
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom));
    for _ in 0..300 {
        core.execute(Command::StepFrame);
    }
    assert!(
        core.framebuffer_rgba()
            .chunks(4)
            .any(|px| px[..3] != [0, 0, 0]),
        "240p Test Suite shows a blank screen after 300 frames"
    );
}
