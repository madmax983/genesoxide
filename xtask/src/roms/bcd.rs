//! Flamewing's 68000 BCD verifier ROM (GPL-3), assembled with Macroassembler
//! AS (GPL-2). Both are built from pinned commits and never committed.
//!
//! Needs git, make, gcc and g++. CI caches the ROM keyed on this file, so a
//! pin bump here rebuilds it.

use std::path::{Path, PathBuf};

use smop::prelude::*;

use crate::plan::Cmd;

const ASL_REPO: &str = "https://github.com/Macroassembler-AS/asl-releases";
/// `upstream` branch, AS 1.42 Bld 306. Bump deliberately; the test expects
/// zero failures.
const ASL_COMMIT: &str = "c7155b4fd3d33110f0eb098dede4295a8c008772";
const BCD_REPO: &str = "https://github.com/flamewing/68k-bcd-verifier";
const BCD_COMMIT: &str = "39a01be528b0744302bf1dc9b3463fc22a3fc45f";

/// Lines of a failed build's log shown in the error.
const LOG_TAIL: usize = 50;

/// The last `n` lines of `text`.
pub fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// Runs `cmd` with its output in `log`; on failure, prints the log's tail.
fn run_logged(cmd: &Cmd, log: &Path, root: &Path) -> Result<()> {
    let result = cmd.builder(root).stdout_file(log).stderr_to_stdout().run();
    if result.is_err() {
        let text = fs::read_string(log).unwrap_or_default();
        eprintln!("{}", tail(&text, LOG_TAIL));
    }
    result
}

/// The make invocations: AS's binaries, then the ROM with AS on the PATH
/// (asl finds its message catalogs through `AS_MSGPATH`).
pub fn make_commands(asl: &Path, bcd: &Path, jobs: usize, path: &str) -> [Cmd; 2] {
    let asl_str = asl.display().to_string();
    [
        Cmd::new("make").args([
            "-C".to_string(),
            asl_str.clone(),
            format!("-j{jobs}"),
            "binaries".into(),
        ]),
        Cmd::new("make")
            .args(["-C".to_string(), bcd.display().to_string()])
            .env("PATH", format!("{asl_str}:{path}"))
            .env("AS_MSGPATH", asl_str),
    ]
}

/// Builds the ROM under `work` and returns its path
/// (`<work>/68k-bcd-verifier/bcd-verifier.bin`), printing it last.
pub fn build(work: &Path, root: &Path) -> Result<PathBuf> {
    let work = root.join(work);
    fs::create_dir_all(&work)?;
    let work = work.canonicalize()?;
    let asl = work.join("asl");
    let bcd = work.join("68k-bcd-verifier");

    crate::pinned::fetch(ASL_REPO, ASL_COMMIT, &asl, root)?;
    fs::copy(
        asl.join("Makefile.def-samples/Makefile.def-x86_64-unknown-linux"),
        asl.join("Makefile.def"),
    )?;
    let jobs = std::thread::available_parallelism().map_or(1, usize::from);
    let path = env::var_or("PATH", String::new())?;
    let [make_asl, make_rom] = make_commands(&asl, &bcd, jobs, &path);
    run_logged(&make_asl, &work.join("asl-build.log"), root)?;

    crate::pinned::fetch(BCD_REPO, BCD_COMMIT, &bcd, root)?;
    run_logged(&make_rom, &work.join("bcd-build.log"), root)?;

    let rom = bcd.join("bcd-verifier.bin");
    let size = std::fs::metadata(&rom).map_or(0, |m| m.len());
    ensure!(size > 0, "{} was not built", rom.display());
    println!("{}", rom.display());
    Ok(rom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn make_puts_asl_first_on_the_path() {
        let [asl, rom] = make_commands(Path::new("/w/asl"), Path::new("/w/bcd"), 4, "/usr/bin");
        assert_eq!(asl.to_string(), "make -C /w/asl -j4 binaries");
        assert_eq!(
            rom.to_string(),
            "PATH=/w/asl:/usr/bin AS_MSGPATH=/w/asl make -C /w/bcd"
        );
    }

    #[test]
    fn tail_keeps_the_last_lines() {
        assert_eq!(tail("a\nb\nc\n", 2), "b\nc");
        assert_eq!(tail("a", 5), "a");
        assert_eq!(tail("", 5), "");
    }

    #[test]
    fn failed_step_shows_its_log_tail() {
        let dir = fs::temp_dir().unwrap();
        let log = dir.path().join("x.log");
        let cmd = Cmd::new("sh").args(["-c", "echo one; echo two >&2; exit 2"]);
        assert!(run_logged(&cmd, &log, dir.path()).is_err());
        assert_eq!(fs::read_string(&log).unwrap(), "one\ntwo\n");
        let ok = Cmd::new("sh").args(["-c", "echo fine"]);
        run_logged(&ok, &log, dir.path()).unwrap();
    }
}
