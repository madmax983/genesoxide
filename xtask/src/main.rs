//! Genesoxide's CI and maintenance tasks: `cargo xtask <task>`.
//!
//! Every CI job calls one of these tasks, so a contributor runs exactly what
//! CI runs. Each task's logic is plain data or plain functions with unit
//! tests; the functions that run cargo, git, gh or make are thin wrappers.
//! See docs/adr/0013-ci-in-xtask.md.

mod ci;
mod corpus;
mod coverage;
mod decode_mirror;
mod no_std;
mod pinned;
mod plan;
mod profile;
mod roms;
mod verus;

use std::path::{Path, PathBuf};

use smop::prelude::*;

/// `cargo xtask`: run a CI gate or a maintenance task.
#[derive(Debug, Parser)]
#[command(name = "cargo xtask", version, about)]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

#[derive(Debug, Subcommand)]
enum Task {
    /// Every gate of the `ci` job, in order: fmt, build, clippy, test, test-summary.
    Ci,
    /// `cargo fmt --all --check`.
    Fmt,
    /// Build the whole workspace.
    Build,
    /// Clippy with `-D warnings` (lint set from `[workspace.lints]`).
    Clippy,
    /// The core, config, test-harness, firmware and xtask test suites.
    Test,
    /// The honest skip report: which suites ran and which were gated.
    TestSummary,
    /// Fetch SingleStepTests vectors (committed subset or full corpora).
    FetchCorpus {
        /// Which vectors to fetch.
        #[arg(value_enum, default_value = "vendored")]
        set: corpus::Set,
    },
    /// Fetch and run the full SingleStepTests 68000 corpus.
    M68kCorpus,
    /// Fetch and run the full SingleStepTests Z80 corpus.
    Z80Corpus,
    /// Run the workspace tests and both full corpora under cargo-llvm-cov;
    /// write lcov.info and the summary.
    Coverage,
    /// Fail if line coverage is below `COVERAGE_MIN_LINES` (default 85).
    CoverageGate,
    /// Build Flamewing's BCD verifier ROM.
    BcdRom {
        /// Work directory; the ROM ends up in `<dir>/68k-bcd-verifier/`.
        #[arg(default_value = "test-roms")]
        work_dir: PathBuf,
    },
    /// Build the 240p Test Suite ROM into rom-240p/ (Windows only).
    Rom240p,
    /// Run the BCD verifier and 240p Test Suite tests against built ROMs.
    TestRoms,
    /// Install a Verus release (default: the pinned one).
    VerusInstall {
        /// Directory to install into; `<dir>/verus` is the executable.
        dir: PathBuf,
        /// Release tag.
        #[arg(long, default_value = verus::RELEASE, conflicts_with = "latest")]
        release: String,
        /// Install the latest release instead of the pinned one.
        #[arg(long)]
        latest: bool,
    },
    /// Verify every spec in verus/ with the Verus installed in DIR.
    Verus {
        /// Directory that holds the `verus` executable.
        dir: PathBuf,
    },
    /// Build, lint and test genesoxide-core without `std` (thumbv7em-none-eabihf).
    NoStd,
    /// Install the pinned espup and esp toolchain (Xtensa Rust) for the ESP32-S3.
    XtensaInstall,
    /// Build genesoxide-core and the frame-time firmware for the ESP32-S3, and
    /// lint the firmware (needs `xtensa-install` first).
    Xtensa,
    /// Profile the core under callgrind and dhat; writes target/profile/.
    Profile {
        /// Workloads: blank, midline, scene, or ROM paths (default: the three
        /// synthetic ones plus the test ROMs their variables point at).
        workloads: Vec<String>,
        /// Frames profiled per workload.
        #[arg(long, default_value_t = 60)]
        frames: u32,
        /// Frames run before profiling starts.
        #[arg(long, default_value_t = 60)]
        warmup: u32,
        /// Which profilers to run.
        #[arg(long, value_enum, default_value = "all")]
        tool: profile::Tool,
        /// Also simulate caches and branch prediction (slower).
        #[arg(long)]
        cache_sim: bool,
    },
    /// Regenerate the mirrored half of verus/decode.rs from cpu/decode.rs.
    DecodeMirror {
        /// Fail if the committed mirror is stale instead of rewriting it.
        #[arg(long)]
        check: bool,
    },
}

/// The repository root: the xtask crate's parent directory.
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn run(task: Task, root: &Path) -> Result<()> {
    match task {
        Task::Ci => plan::run_all(&ci::all(), root),
        Task::Fmt => plan::run_all(&ci::fmt(), root),
        Task::Build => plan::run_all(&ci::build(), root),
        Task::Clippy => plan::run_all(&ci::clippy(), root),
        Task::Test => plan::run_all(&ci::test(), root),
        Task::TestSummary => plan::run_all(&ci::test_summary(), root),
        Task::FetchCorpus { set } => corpus::fetch(set, root),
        Task::M68kCorpus => corpus::run_full(corpus::Cpu::M68k, root),
        Task::Z80Corpus => corpus::run_full(corpus::Cpu::Z80, root),
        Task::Coverage => coverage::run(root),
        Task::CoverageGate => coverage::gate(root),
        Task::BcdRom { work_dir } => roms::bcd::build(&work_dir, root).map(drop),
        Task::Rom240p => roms::suite_240p::build(root),
        Task::TestRoms => roms::test(root),
        Task::VerusInstall {
            dir,
            release,
            latest,
        } => verus::install(&root.join(dir), (!latest).then_some(release.as_str()), root),
        Task::Verus { dir } => verus::verify(&root.join(dir), root),
        Task::Profile {
            workloads,
            frames,
            warmup,
            tool,
            cache_sim,
        } => profile::run(
            &profile::Options {
                workloads,
                frames,
                warmup,
                tool,
                cache_sim,
            },
            root,
        ),
        Task::DecodeMirror { check } => decode_mirror::run(root, check),
        Task::NoStd => plan::run_all(&no_std::thumb(), root),
        Task::XtensaInstall => plan::run_all(&no_std::install(), root),
        Task::Xtensa => no_std::run_xtensa(root),
    }
}

fn main() {
    let cli = Cli::parse();
    script::main(|| run(cli.task, &repo_root()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_is_well_formed() {
        <Cli as clap::CommandFactory>::command().debug_assert();
    }

    #[test]
    fn tasks_parse_from_their_ci_spelling() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(std::iter::once("xtask").chain(args.iter().copied()))
                .map(|c| c.task)
        };
        assert!(matches!(
            parse(&["fetch-corpus"]).unwrap(),
            Task::FetchCorpus {
                set: corpus::Set::Vendored
            }
        ));
        assert!(matches!(
            parse(&["fetch-corpus", "z80-full"]).unwrap(),
            Task::FetchCorpus {
                set: corpus::Set::Z80Full
            }
        ));
        assert!(matches!(
            parse(&["decode-mirror", "--check"]).unwrap(),
            Task::DecodeMirror { check: true }
        ));
        let Task::VerusInstall {
            release, latest, ..
        } = parse(&["verus-install", "/tmp/v"]).unwrap()
        else {
            panic!("verus-install");
        };
        assert_eq!((release.as_str(), latest), (verus::RELEASE, false));
        assert!(parse(&["verus-install", "/tmp/v", "--latest", "--release", "x"]).is_err());
        let Task::BcdRom { work_dir } = parse(&["bcd-rom"]).unwrap() else {
            panic!("bcd-rom")
        };
        assert_eq!(work_dir, Path::new("test-roms"));
        for task in [
            "ci",
            "fmt",
            "build",
            "clippy",
            "test",
            "test-summary",
            "m68k-corpus",
            "z80-corpus",
            "coverage",
            "coverage-gate",
            "rom240p",
            "test-roms",
            "no-std",
            "xtensa-install",
            "xtensa",
            "profile",
        ] {
            assert!(parse(&[task]).is_ok(), "{task}");
        }
    }

    #[test]
    fn repo_root_is_the_workspace() {
        assert!(repo_root().join("xtask/Cargo.toml").is_file());
        assert!(repo_root().join(".github/workflows/ci.yml").is_file());
    }

    #[test]
    fn decode_mirror_task_checks_the_committed_mirror() {
        run(Task::DecodeMirror { check: true }, &repo_root()).unwrap();
    }
}
