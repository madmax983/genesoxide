//! The 240p Test Suite ROM (GPL-2). It only builds with the 2014 SGDK 1.11
//! fork, whose toolchain ships as Windows binaries, so this runs on a Windows
//! runner, the way its author's own CI builds it. CI caches the ROM keyed on
//! this file, so a pin bump here rebuilds it.

use std::path::Path;

use smop::prelude::*;

use crate::plan::Cmd;

const SUITE_REPO: &str = "https://github.com/ArtemioUrbina/240pTestSuite";
const SUITE_COMMIT: &str = "94e6f1a35752bb0365dcd60befb171ad5019af14";
const SGDK_REPO: &str = "https://github.com/ArtemioUrbina/SGDK_1_11_Suite";
const SGDK_COMMIT: &str = "ea1e49d156ec071c8759517a56d781cce8543d6c";

/// The suite's Genesis project, inside its checkout.
const PROJECT: &str = "240psuite/Genesis/240p";
/// SGDK 1.11's cygwin make sometimes dies on a fork error; it gets this many
/// attempts.
pub const MAKE_ATTEMPTS: u32 = 10;
/// Where the ROM is copied, relative to the repository root (CI caches and
/// uploads this directory).
pub const OUT_DIR: &str = "rom-240p";

/// The environment SGDK's makefile expects, given the Windows paths of the
/// SGDK checkout and the project directory and the current `PATH`.
pub fn make_env(sgdk: &str, project: &str, path: &str) -> Vec<(String, String)> {
    let forward = |p: &str| p.replace('\\', "/");
    vec![
        ("GDK".into(), forward(sgdk)),
        ("GDK_WIN".into(), sgdk.into()),
        (
            "SCD_LOADER".into(),
            format!("{}/segacdfiles/LukeProjectCD", forward(project)),
        ),
        ("PATH".into(), format!("{sgdk}\\bin;{path}")),
    ]
}

/// `make -f <sgdk>\makefile.gen`, using SGDK's own make.
pub fn make_command(sgdk: &str, project: &str, path: &str) -> Cmd {
    let mut cmd = Cmd::new(format!("{sgdk}\\bin\\make.exe"))
        .args(["-f".to_string(), format!("{sgdk}\\makefile.gen")]);
    cmd.env = make_env(sgdk, project, path);
    cmd
}

/// Runs `attempt` until it succeeds, at most `attempts` times.
pub fn retry(attempts: u32, mut attempt: impl FnMut() -> Result<()>) -> Result<()> {
    let mut last = None;
    for n in 1..=attempts {
        match attempt() {
            Ok(()) => return Ok(()),
            Err(err) => {
                eprintln!("attempt {n}/{attempts} failed: {err:#}");
                last = Some(err);
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("no attempts")))
}

/// Checks out the suite and SGDK at their pins under `root`, builds the ROM
/// and copies it to `rom-240p/240pSuite.bin`.
pub fn build(root: &Path) -> Result<()> {
    let suite = root.join("suite");
    let sgdk = root.join("sgdk");
    crate::pinned::fetch(SUITE_REPO, SUITE_COMMIT, &suite, root)?;
    crate::pinned::fetch(SGDK_REPO, SGDK_COMMIT, &sgdk, root)?;

    let project = suite.join(PROJECT);
    let path = env::var_or("PATH", String::new())?;
    let make = make_command(
        &sgdk.display().to_string(),
        &project.display().to_string(),
        &path,
    );
    retry(MAKE_ATTEMPTS, || make.run(&project))?;

    let out = root.join(OUT_DIR);
    fs::create_dir_all(&out)?;
    fs::copy(
        project.join("out/240pSuite-1.XX.bin"),
        out.join("240pSuite.bin"),
    )?;
    println!("{}", out.join("240pSuite.bin").display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgdk_gets_forward_and_back_slash_paths() {
        let cmd = make_command(
            r"D:\a\g\sgdk",
            r"D:\a\g\suite\240psuite\Genesis\240p",
            r"C:\bin",
        );
        assert_eq!(cmd.program, r"D:\a\g\sgdk\bin\make.exe");
        assert_eq!(cmd.args, ["-f", r"D:\a\g\sgdk\makefile.gen"]);
        let env: Vec<(&str, &str)> = cmd
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            env,
            [
                ("GDK", "D:/a/g/sgdk"),
                ("GDK_WIN", r"D:\a\g\sgdk"),
                (
                    "SCD_LOADER",
                    "D:/a/g/suite/240psuite/Genesis/240p/segacdfiles/LukeProjectCD"
                ),
                ("PATH", r"D:\a\g\sgdk\bin;C:\bin"),
            ]
        );
    }

    #[test]
    fn retry_stops_at_first_success() {
        let mut calls = 0;
        retry(MAKE_ATTEMPTS, || {
            calls += 1;
            ensure!(calls >= 3, "fork failed");
            Ok(())
        })
        .unwrap();
        assert_eq!(calls, 3);
    }

    #[test]
    fn retry_gives_up_after_the_last_attempt() {
        let mut calls = 0;
        let err = retry(MAKE_ATTEMPTS, || {
            calls += 1;
            bail!("fork failed {calls}")
        })
        .unwrap_err();
        assert_eq!(calls, MAKE_ATTEMPTS);
        assert_eq!(err.to_string(), "fork failed 10");
        assert!(retry(0, || Ok(())).is_err());
    }
}
