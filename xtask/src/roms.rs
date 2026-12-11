//! Freely licensed test ROMs, built from pinned commits (never committed)
//! and run through the real core. See docs/adr/0009-test-rom-corpora.md.

pub mod bcd;
pub mod suite_240p;

use std::path::Path;

use smop::prelude::*;

use crate::plan::{self, Cmd};

/// Where CI puts the BCD verifier ROM, relative to the repository root.
pub const BCD_ROM: &str = "test-roms/68k-bcd-verifier/bcd-verifier.bin";
/// Where CI puts the 240p Test Suite ROM, relative to the repository root.
pub const SUITE_240P_ROM: &str = "test-roms/240p/240pSuite.bin";

/// The ROM tests. `GENESOXIDE_REQUIRE_TEST_ROMS` turns a missing ROM into a
/// failure instead of a skip. The ROM paths default to where CI puts them.
pub fn test_commands(root: &Path, bcd_rom: Option<String>, rom_240p: Option<String>) -> Vec<Cmd> {
    let bcd_rom = bcd_rom.unwrap_or_else(|| root.join(BCD_ROM).display().to_string());
    let rom_240p = rom_240p.unwrap_or_else(|| root.join(SUITE_240P_ROM).display().to_string());
    ["bcd_verifier", "suite_240p"]
        .into_iter()
        .map(|test| {
            Cmd::cargo([
                "test",
                "--release",
                "-p",
                "genesoxide-test-harness",
                "--test",
                test,
            ])
            .args(["--", "--nocapture"])
            .env("GENESOXIDE_REQUIRE_TEST_ROMS", "1")
            .env("GENESOXIDE_BCD_VERIFIER_ROM", bcd_rom.as_str())
            .env("GENESOXIDE_240P_ROM", rom_240p.as_str())
        })
        .collect()
}

/// Runs the BCD verifier and 240p Test Suite tests against built ROMs.
pub fn test(root: &Path) -> Result<()> {
    let commands = test_commands(
        root,
        env::var_opt("GENESOXIDE_BCD_VERIFIER_ROM")?,
        env::var_opt("GENESOXIDE_240P_ROM")?,
    );
    plan::run_all(&commands, root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rom_tests_default_to_the_ci_paths() {
        let lines: Vec<String> = test_commands(Path::new("/r"), None, None)
            .iter()
            .map(ToString::to_string)
            .collect();
        let env = "GENESOXIDE_REQUIRE_TEST_ROMS=1 \
                   GENESOXIDE_BCD_VERIFIER_ROM=/r/test-roms/68k-bcd-verifier/bcd-verifier.bin \
                   GENESOXIDE_240P_ROM=/r/test-roms/240p/240pSuite.bin";
        assert_eq!(
            lines,
            [
                format!(
                    "{env} cargo test --release -p genesoxide-test-harness --test bcd_verifier -- --nocapture"
                ),
                format!(
                    "{env} cargo test --release -p genesoxide-test-harness --test suite_240p -- --nocapture"
                ),
            ]
        );
    }

    #[test]
    fn rom_paths_can_be_overridden() {
        let cmds = test_commands(
            Path::new("/r"),
            Some("/b.bin".into()),
            Some("/s.bin".into()),
        );
        assert_eq!(
            cmds[0].env[1],
            ("GENESOXIDE_BCD_VERIFIER_ROM".into(), "/b.bin".into())
        );
        assert_eq!(
            cmds[1].env[2],
            ("GENESOXIDE_240P_ROM".into(), "/s.bin".into())
        );
    }
}
