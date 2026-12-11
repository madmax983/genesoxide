//! A command as data: tasks build lists of [`Cmd`] so unit tests can check
//! the exact argv each CI gate runs, and [`run_all`] hands them to smop.

use std::fmt;
use std::path::Path;

use smop::prelude::*;

/// One program invocation: argv plus extra environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    /// The program; `cargo` resolves to the cargo that runs the xtask.
    pub program: String,
    /// The arguments, one entry per argv word.
    pub args: Vec<String>,
    /// Variables set for this command only, in order.
    pub env: Vec<(String, String)>,
}

impl Cmd {
    /// A command for `program` with no arguments.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
        }
    }

    /// `cargo <args>`.
    pub fn cargo<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::new("cargo").args(args)
    }

    /// Appends arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Sets an environment variable for this command.
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// The smop builder for this command, run in `root`, echoing its line.
    pub fn builder(&self, root: &Path) -> sh::CommandBuilder {
        let mut builder = if self.program == "cargo" {
            sh::cargo()
        } else {
            sh::cmd(&self.program)
        };
        builder = builder.args(&self.args).dir(root).echo();
        for (key, value) in &self.env {
            builder = builder.env(key, value);
        }
        builder
    }

    /// Runs the command in `root`; a non-zero exit is an error.
    pub fn run(&self, root: &Path) -> Result<()> {
        self.builder(root).run()
    }
}

impl fmt::Display for Cmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (key, value) in &self.env {
            write!(f, "{key}={value} ")?;
        }
        f.write_str(&self.program)?;
        for arg in &self.args {
            write!(f, " {arg}")?;
        }
        Ok(())
    }
}

/// Runs each command in order in `root`, stopping at the first failure.
pub fn run_all(cmds: &[Cmd], root: &Path) -> Result<()> {
    cmds.iter().try_for_each(|cmd| cmd.run(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_shows_env_program_and_args() {
        let cmd = Cmd::cargo(["test", "-p", "x"]).env("A", "1");
        assert_eq!(cmd.to_string(), "A=1 cargo test -p x");
    }

    #[test]
    fn run_all_runs_in_order_and_stops_at_failure() {
        let dir = fs::temp_dir().unwrap();
        let marker = dir.path().join("ran");
        let ok = Cmd::new("sh").args(["-c", "echo first >> ran"]);
        let fail = Cmd::new("sh").args(["-c", "exit 3"]);
        let never = Cmd::new("sh").args(["-c", "echo never >> ran"]);
        let err = run_all(&[ok, fail, never], dir.path()).unwrap_err();
        assert_eq!(sh::exit_code(&err), Some(3));
        assert_eq!(fs::read_string(&marker).unwrap(), "first\n");
    }

    #[test]
    fn env_reaches_the_command() {
        let dir = fs::temp_dir().unwrap();
        Cmd::new("sh")
            .args(["-c", "printf %s \"$XTASK_PROBE\" > out"])
            .env("XTASK_PROBE", "seen")
            .run(dir.path())
            .unwrap();
        assert_eq!(fs::read_string(dir.path().join("out")).unwrap(), "seen");
    }
}
