//! The line-coverage gate (cargo-llvm-cov): the workspace test suite plus both
//! full CPU corpora. Nothing is excluded. See docs/adr/0011-coverage-gate.md.

use std::path::Path;

use smop::prelude::*;

use crate::corpus;
use crate::plan::{self, Cmd};

/// The gate's default minimum line coverage, in percent.
pub const DEFAULT_MIN_LINES: &str = "85";
/// Overrides [`DEFAULT_MIN_LINES`].
pub const MIN_LINES_VAR: &str = "COVERAGE_MIN_LINES";

/// The instrumented test runs, from a clean profile directory.
pub fn runs() -> Vec<Cmd> {
    let require = |cmd: Cmd| cmd.env("GENESOXIDE_REQUIRE_CORPUS", "1");
    vec![
        require(Cmd::cargo(["llvm-cov", "clean", "--workspace"])),
        require(Cmd::cargo(["llvm-cov", "--no-report", "--workspace"])),
        require(Cmd::cargo([
            "llvm-cov",
            "--no-report",
            "-p",
            "genesoxide-test-harness",
            "--test",
            "z80_suite",
            "--",
            "--ignored",
            "full_suite",
        ])),
        require(Cmd::cargo([
            "llvm-cov",
            "--no-report",
            "-p",
            "genesoxide-test-harness",
            "--test",
            "m68k_suite",
            "--",
            "--ignored",
            "no_exception_suite",
        ])),
    ]
}

/// Fetches both full corpora, runs everything under coverage, then writes
/// `lcov.info` and prints the summary (also to the GitHub step summary).
pub fn run(root: &Path) -> Result<()> {
    corpus::fetch(corpus::Set::M68kFull, root)?;
    corpus::fetch(corpus::Set::Z80Full, root)?;
    plan::run_all(&runs(), root)?;
    report(root)
}

fn report(root: &Path) -> Result<()> {
    Cmd::cargo(["llvm-cov", "report", "--lcov", "--output-path", "lcov.info"]).run(root)?;
    let summary = Cmd::cargo(["llvm-cov", "report", "--summary-only"])
        .builder(root)
        .output()?;
    if let Some(path) = env::var_opt::<String>("GITHUB_STEP_SUMMARY")? {
        fs::append(path, step_summary(&summary))?;
    }
    println!("{summary}");
    Ok(())
}

/// The Markdown block added to the GitHub Actions step summary.
pub fn step_summary(summary: &str) -> String {
    format!("### Line coverage\n```\n{summary}\n```\n")
}

/// The gate itself: fails below `min_lines` percent of lines covered.
pub fn gate_command(min_lines: &str) -> Cmd {
    Cmd::cargo([
        "llvm-cov",
        "report",
        "--summary-only",
        "--fail-under-lines",
        min_lines,
    ])
}

/// The minimum from `COVERAGE_MIN_LINES`, else [`DEFAULT_MIN_LINES`].
pub fn min_lines() -> Result<String> {
    let min = env::var_or(MIN_LINES_VAR, DEFAULT_MIN_LINES.to_string())?;
    let value: f64 = min
        .parse()
        .with_context(|| format!("{MIN_LINES_VAR}={min} is not a number"))?;
    ensure!(
        (0.0..=100.0).contains(&value),
        "{MIN_LINES_VAR}={min} is not a percentage"
    );
    Ok(min)
}

/// Runs the gate on the profile data [`run`] left behind.
pub fn gate(root: &Path) -> Result<()> {
    gate_command(&min_lines()?).run(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_runs_match_the_previous_workflow() {
        let lines: Vec<String> = runs().iter().map(ToString::to_string).collect();
        let req = "GENESOXIDE_REQUIRE_CORPUS=1 ";
        assert_eq!(
            lines,
            [
                format!("{req}cargo llvm-cov clean --workspace"),
                format!("{req}cargo llvm-cov --no-report --workspace"),
                format!(
                    "{req}cargo llvm-cov --no-report -p genesoxide-test-harness --test z80_suite -- --ignored full_suite"
                ),
                format!(
                    "{req}cargo llvm-cov --no-report -p genesoxide-test-harness --test m68k_suite -- --ignored no_exception_suite"
                ),
            ]
        );
    }

    #[test]
    fn gate_fails_under_the_minimum() {
        assert_eq!(
            gate_command("85").to_string(),
            "cargo llvm-cov report --summary-only --fail-under-lines 85"
        );
    }

    #[test]
    fn step_summary_wraps_the_table_in_a_code_block() {
        assert_eq!(
            step_summary("TOTAL 90%"),
            "### Line coverage\n```\nTOTAL 90%\n```\n"
        );
    }

    #[test]
    fn minimum_defaults_to_85_and_validates_overrides() {
        // One test owns the variable, so parallel tests never race on it.
        // SAFETY: no other test reads or writes COVERAGE_MIN_LINES.
        unsafe { std::env::remove_var(MIN_LINES_VAR) };
        assert_eq!(min_lines().unwrap(), "85");
        unsafe { std::env::set_var(MIN_LINES_VAR, "90.5") };
        assert_eq!(min_lines().unwrap(), "90.5");
        unsafe { std::env::set_var(MIN_LINES_VAR, "lots") };
        assert!(min_lines().is_err());
        unsafe { std::env::set_var(MIN_LINES_VAR, "101") };
        assert!(min_lines().is_err());
        unsafe { std::env::remove_var(MIN_LINES_VAR) };
    }
}
