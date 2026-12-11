//! Checking out third-party sources at a pinned commit.

use std::path::Path;

use smop::prelude::*;

use crate::plan::Cmd;

/// The git commands that leave `dir` checked out at `commit` of `repo`.
///
/// A shallow fetch of one commit; `dir` is created (`git init`) on first use
/// and reused after, so a cached work directory only fetches what changed.
pub fn fetch_commands(repo: &str, commit: &str, dir: &Path, fresh: bool) -> Vec<Cmd> {
    let dir = dir.display().to_string();
    let mut cmds = Vec::new();
    if fresh {
        cmds.push(Cmd::new("git").args(["init", "-q", dir.as_str()]));
    }
    cmds.push(Cmd::new("git").args([
        "-C",
        dir.as_str(),
        "fetch",
        "-q",
        "--depth",
        "1",
        repo,
        commit,
    ]));
    cmds.push(Cmd::new("git").args([
        "-C",
        dir.as_str(),
        "checkout",
        "-q",
        "--force",
        "FETCH_HEAD",
    ]));
    cmds
}

/// Checks out `commit` of `repo` into `dir`, running git from `root`.
pub fn fetch(repo: &str, commit: &str, dir: &Path, root: &Path) -> Result<()> {
    let fresh = !dir.join(".git").is_dir();
    crate::plan::run_all(&fetch_commands(repo, commit, dir, fresh), root)
        .with_context(|| format!("checking out {repo} at {commit}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_directory_is_initialised_first() {
        let cmds = fetch_commands("https://x/r", "abc", Path::new("w/r"), true);
        let lines: Vec<String> = cmds.iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "git init -q w/r",
                "git -C w/r fetch -q --depth 1 https://x/r abc",
                "git -C w/r checkout -q --force FETCH_HEAD",
            ]
        );
    }

    #[test]
    fn existing_checkout_is_reused() {
        let cmds = fetch_commands("https://x/r", "abc", Path::new("w/r"), false);
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].args[2], "fetch");
    }

    #[test]
    fn fetch_checks_out_a_local_commit() {
        let src = fs::temp_dir().unwrap();
        let git = |args: &[&str]| {
            sh::cmd("git")
                .args(args)
                .dir(src.path())
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .quiet()
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        fs::write_string(src.path().join("f.txt"), "pinned").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-q", "-m", "c"]);
        let commit = git(&["rev-parse", "HEAD"]);

        let work = fs::temp_dir().unwrap();
        let dest = work.path().join("checkout");
        let repo = src.path().display().to_string();
        // `--depth` needs a URL, not a plain path, to fetch shallow.
        let url = format!("file://{repo}");
        fetch(&url, &commit, &dest, work.path()).unwrap();
        assert_eq!(fs::read_string(dest.join("f.txt")).unwrap(), "pinned");
        // A second fetch reuses the checkout.
        fetch(&url, &commit, &dest, work.path()).unwrap();
    }
}
