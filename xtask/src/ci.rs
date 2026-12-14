//! The `ci` job: format, build, clippy and the test suites.
//!
//! Each gate is a list of commands so tests can pin the argv CI runs.

use crate::plan::Cmd;

/// `cargo fmt --all --check`: the whole workspace is fmt-clean.
pub fn fmt() -> Vec<Cmd> {
    vec![Cmd::cargo(["fmt", "--all", "--check"])]
}

/// Builds every workspace crate.
pub fn build() -> Vec<Cmd> {
    vec![Cmd::cargo(["build", "--workspace", "--verbose"])]
}

/// Any clippy warning fails. The lint set (pedantic + nursery, minus
/// documented allows) comes from `[workspace.lints]` in the root Cargo.toml.
pub fn clippy() -> Vec<Cmd> {
    vec![Cmd::cargo([
        "clippy",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ])]
}

/// The per-crate test suites. The harness run includes the committed F1 boot
/// proof, the video goldens and the vendored SingleStepTests subsets, which
/// panic if a committed opcode file is missing.
pub fn test() -> Vec<Cmd> {
    [
        "genesoxide-core",
        "genesoxide-config",
        "genesoxide-test-harness",
        "genesoxide-esp32s3",
        "xtask",
    ]
    .into_iter()
    .map(|krate| Cmd::cargo(["test", "-p", krate]))
    .collect()
}

/// The honest skip report: prints which suites ran versus which were gated,
/// and fails if the vendored subsets were stripped.
pub fn test_summary() -> Vec<Cmd> {
    vec![Cmd::cargo([
        "test",
        "-p",
        "genesoxide-test-harness",
        "--test",
        "coverage_summary",
        "--",
        "--nocapture",
    ])]
}

/// Every gate of the `ci` job, in the order CI runs them.
pub fn all() -> Vec<Cmd> {
    [fmt(), build(), clippy(), test(), test_summary()].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(cmds: &[Cmd]) -> Vec<String> {
        cmds.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn ci_job_runs_the_same_gates_as_before() {
        assert_eq!(
            lines(&all()),
            [
                "cargo fmt --all --check",
                "cargo build --workspace --verbose",
                "cargo clippy --workspace --all-targets -- -D warnings",
                "cargo test -p genesoxide-core",
                "cargo test -p genesoxide-config",
                "cargo test -p genesoxide-test-harness",
                "cargo test -p genesoxide-esp32s3",
                "cargo test -p xtask",
                "cargo test -p genesoxide-test-harness --test coverage_summary -- --nocapture",
            ]
        );
    }
}
