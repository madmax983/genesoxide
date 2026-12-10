//! Flamewing's 68000 BCD verifier ROM (GPL-3, never committed).
//!
//! The ROM runs ABCD and SBCD over all 256 x 256 operand pairs and NBCD over
//! all 256 operands, each with the four X/Z input combinations, and compares
//! every result and flag set against a table taken from a real Model 1 Genesis.
//! It then prints the failure counts and turns the display on.
//!
//! CI builds the ROM from a pinned commit (`.github/workflows/ci.yml`, job
//! `test-roms`) and points [`BCD_VERIFIER_ROM_ENV`] at it. Without the variable
//! this test skips, unless `GENESOXIDE_REQUIRE_TEST_ROMS` is set.
//!
//! Run locally with:
//! `GENESOXIDE_BCD_VERIFIER_ROM=/path/to/bcd-verifier.bin cargo test --release
//!  -p genesoxide-test-harness --test bcd_verifier -- --nocapture`

use std::fmt::Write as _; // `write!` into a String cannot fail

use genesoxide_core::{Command, GenesisCore};
use genesoxide_test_harness::{BCD_VERIFIER_ROM_ENV, external_test_rom};

/// Work-RAM offset of `Failure_Counts` (`$FFFF00` in `memory.asm`): six longs,
/// (flag errors, value errors) for ABCD, SBCD and NBCD in that order.
const FAILURE_COUNTS: usize = 0xFF00;
/// Work-RAM offset of `Current_Op` (`$FFFEFE`): the tile word of the opcode
/// letter under test; its low byte is `'a'`, `'s'` or `'n'`.
const CURRENT_OP: usize = 0xFEFE;
/// VDP register 1 value the ROM writes once all results are on screen
/// (display on, V-int on, DMA on, V28).
const DONE_REG1: u8 = 0x74;
/// Frame budget. The full run takes a few hundred frames; this leaves a wide
/// margin while still failing fast if the ROM hangs.
const MAX_FRAMES: u32 = 3000;

const fn read_be32(ram: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        ram[offset],
        ram[offset + 1],
        ram[offset + 2],
        ram[offset + 3],
    ])
}

#[test]
fn bcd_verifier_reports_no_failures() {
    let Some(rom) = external_test_rom(BCD_VERIFIER_ROM_ENV) else {
        return;
    };

    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom));

    let mut frames = 0;
    while core.vdp_register(1) != DONE_REG1 {
        assert!(
            frames < MAX_FRAMES,
            "BCD verifier did not finish within {MAX_FRAMES} frames (PC {:#08X})",
            core.cpu_pc()
        );
        core.execute(Command::StepFrame);
        frames += 1;
    }
    // One more frame so the result screen is rendered.
    core.execute(Command::StepFrame);

    let ram = core.snapshot().work_ram;
    assert_eq!(
        ram[CURRENT_OP + 1],
        b'n',
        "the ROM stopped before reaching NBCD"
    );

    let names = ["abcd", "sbcd", "nbcd"];
    let mut report = String::new();
    let mut total = 0;
    for (i, name) in names.iter().enumerate() {
        let flags = read_be32(&ram, FAILURE_COUNTS + i * 8);
        let values = read_be32(&ram, FAILURE_COUNTS + i * 8 + 4);
        total += flags + values;
        let _ = writeln!(
            report,
            "  {name}: {values} value errors, {flags} flag errors"
        );
    }
    eprintln!("BCD verifier finished after {frames} frames:\n{report}");

    let fb = core.framebuffer_rgba();
    assert!(
        fb.chunks(4).any(|px| px[..3] != [0, 0, 0]),
        "result screen is blank"
    );
    assert_eq!(total, 0, "BCD verifier found errors:\n{report}");
}
