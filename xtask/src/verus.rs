//! Formal verification: installing the pinned Verus release and checking
//! every spec in `verus/`.

use std::path::{Path, PathBuf};

use smop::prelude::*;

use crate::plan::Cmd;

/// Pinned: Verus syntax changes between releases (e.g. `final(self)`).
pub const RELEASE: &str = "release/0.2026.12.06.d8ac11a";
const REPO: &str = "verus-lang/verus";
const ASSET: &str = "*x86-linux.zip";

/// The `gh` command that downloads the release archive into `dir`.
/// `None` downloads the latest release.
pub fn download_command(tag: Option<&str>, dir: &Path) -> Cmd {
    let mut cmd = Cmd::new("gh").args(["release", "download"]);
    if let Some(tag) = tag {
        cmd = cmd.args([tag]);
    }
    cmd.args(["--repo", REPO, "--pattern", ASSET, "--dir"])
        .args([dir.display().to_string()])
}

/// Installs a Verus release so that `<dest>/verus` is the executable, plus
/// the exact Rust toolchain that release is built against.
///
/// Needs the GitHub CLI with `GH_TOKEN` set (GitHub Actions provides both),
/// `unzip` and `rustup`.
pub fn install(dest: &Path, tag: Option<&str>, root: &Path) -> Result<()> {
    let work = fs::temp_dir()?;
    if tag.is_none() {
        Cmd::new("gh")
            .args([
                "release", "view", "--repo", REPO, "--json", "tagName", "--jq", ".tagName",
            ])
            .run(root)?;
    }
    download_command(tag, work.path()).run(root)?;
    let zip = fs::walk(work.path())?
        .into_iter()
        .find(|p| p.extension().is_some_and(|e| e == "zip"))
        .context("the Verus release download has no .zip")?;
    let unzipped = work.path().join("unzipped");
    Cmd::new("unzip")
        .args([
            "-q".to_string(),
            zip.display().to_string(),
            "-d".into(),
            unzipped.display().to_string(),
        ])
        .run(root)?;

    let bin = find_binary(&unzipped)?.context("verus binary not found in release archive")?;
    let bin_dir = bin.parent().context("verus binary has no directory")?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::remove_if_exists(dest)?;
    fs::move_path(bin_dir, dest)?;

    // Verus is built against one exact Rust toolchain; install whatever it asks for.
    let verus = dest.join("verus");
    let probe = sh::cmd(&verus).arg("--version").capture()?;
    if !probe.success() {
        let out = format!("{}{}", probe.stdout(), probe.stderr());
        let Some(toolchain) = required_toolchain(&out)? else {
            eprintln!("{out}");
            bail!("verus --version failed and names no toolchain to install");
        };
        Cmd::new("rustup")
            .args([
                "toolchain",
                "install",
                toolchain.as_str(),
                "--profile",
                "minimal",
            ])
            .run(root)?;
    }
    sh::cmd(&verus).arg("--version").echo().run()
}

/// The first executable file named `verus` below `dir`, in path order.
fn find_binary(dir: &Path) -> Result<Option<PathBuf>> {
    for file in fs::walk(dir)? {
        if file.file_name().is_some_and(|n| n == "verus") && path::is_executable(&file)? {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

/// The toolchain a Verus binary asks for when it is missing, read from the
/// output of `verus --version`.
pub fn required_toolchain(output: &str) -> Result<Option<String>> {
    Ok(re::find(r"[0-9]+\.[0-9]+\.[0-9]+-x86_64-unknown-linux-gnu", output)?.map(str::to_owned))
}

/// The spec files, sorted as the shell glob `verus/*.rs` sorts them.
pub fn spec_files(root: &Path) -> Result<Vec<PathBuf>> {
    let dir = root.join("verus");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?;
    files.retain(|p| p.extension().is_some_and(|e| e == "rs") && p.is_file());
    files.sort();
    Ok(files)
}

/// Verifies every file in `verus/` with the Verus in `verus_dir`, each in
/// its own collapsible log group. Stops at the first file that fails.
pub fn verify(verus_dir: &Path, root: &Path) -> Result<()> {
    let verus = verus_dir.join("verus");
    for file in spec_files(root)? {
        let rel = file.strip_prefix(root).unwrap_or(&file);
        println!("::group::verus {}", rel.display());
        let result = sh::cmd(&verus).arg(rel).dir(root).echo().run();
        println!("::endgroup::");
        result?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_is_pinned_unless_asked_for_latest() {
        assert_eq!(
            download_command(Some(RELEASE), Path::new("/w")).to_string(),
            "gh release download release/0.2026.12.06.d8ac11a --repo verus-lang/verus \
             --pattern *x86-linux.zip --dir /w"
        );
        assert_eq!(
            download_command(None, Path::new("/w")).to_string(),
            "gh release download --repo verus-lang/verus --pattern *x86-linux.zip --dir /w"
        );
    }

    #[test]
    fn toolchain_is_read_from_the_version_error() {
        let out = "error: toolchain '1.88.0-x86_64-unknown-linux-gnu' is not installed\n";
        assert_eq!(
            required_toolchain(out).unwrap().as_deref(),
            Some("1.88.0-x86_64-unknown-linux-gnu")
        );
        assert_eq!(required_toolchain("verus 0.2026").unwrap(), None);
    }

    #[test]
    fn every_spec_file_is_verified_in_order() {
        let files = spec_files(&crate::repo_root()).unwrap();
        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
        for expected in ["bus.rs", "decode.rs", "z80_arbiter.rs"] {
            assert!(names.iter().any(|n| n == expected), "{expected}");
        }
    }

    #[test]
    fn binary_is_found_by_name_and_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = fs::temp_dir().unwrap();
        let docs = dir.path().join("a/verus");
        fs::write_with_parents(&docs, "not executable").unwrap();
        assert_eq!(find_binary(dir.path()).unwrap(), None);
        let bin = dir.path().join("b/verus");
        fs::write_with_parents(&bin, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_binary(dir.path()).unwrap(), Some(bin));
    }

    #[test]
    fn verify_runs_each_spec_and_stops_on_failure() {
        use std::os::unix::fs::PermissionsExt;
        let root = fs::temp_dir().unwrap();
        for name in ["a.rs", "b.rs", "c.rs"] {
            fs::write_with_parents(root.path().join("verus").join(name), "").unwrap();
        }
        fs::write_string(root.path().join("verus/notes.md"), "").unwrap();
        // A fake verus that logs its argument and fails on b.rs.
        let fake = root.path().join("bin/verus");
        fs::write_with_parents(
            &fake,
            "#!/bin/sh\necho \"$1\" >> log\n[ \"$1\" != verus/b.rs ]\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(verify(&root.path().join("bin"), root.path()).is_err());
        assert_eq!(
            fs::read_string(root.path().join("log")).unwrap(),
            "verus/a.rs\nverus/b.rs\n"
        );
    }
}
