//! The `no-std` job: genesoxide-core builds without `std`, for the targets
//! the ESP32-S3 port needs. See docs/adr/0014-no-std-core-and-esp32-s3.md.

use std::path::Path;

use smop::prelude::*;

use crate::plan::{self, Cmd};

/// A stable, tier-2 bare-metal target with an FPU, like the ESP32-S3's
/// LX7. rustup ships its `core` and `alloc`, so stable Rust checks it.
pub const THUMB_TARGET: &str = "thumbv7em-none-eabihf";

/// The ESP32-S3 itself. Xtensa needs the esp-rs toolchain (installed with
/// `espup`, named `esp` in rustup) and `-Zbuild-std`, which it allows.
pub const XTENSA_TARGET: &str = "xtensa-esp32s3-none-elf";

/// The rustup toolchain `espup install` creates.
pub const ESP_TOOLCHAIN: &str = "esp";

/// The espup release that installs the esp toolchain.
pub const ESPUP_VERSION: &str = "0.19.0";

/// The esp-rs Rust release (Xtensa fork of rustc), pinned so CI does not
/// move when esp-rs ships one. Given explicitly, espup asks no GitHub API
/// for the latest, so the install is not rate-limited.
pub const XTENSA_RUST_VERSION: &str = "1.100.0.0";

/// The core without `std`: built and linted for [`THUMB_TARGET`], then its
/// tests run on the host with the `std` feature off, which exercises the
/// `no_std` code paths (format-1 save states refused) under the full suite.
pub fn thumb() -> Vec<Cmd> {
    let core = ["-p", "genesoxide-core", "--no-default-features"];
    vec![
        Cmd::cargo(["build"])
            .args(core)
            .args(["--target", THUMB_TARGET]),
        Cmd::cargo(["clippy"])
            .args(core)
            .args(["--target", THUMB_TARGET, "--", "-D", "warnings"]),
        Cmd::cargo(["test"]).args(core),
    ]
}

/// Installs the pinned espup, then the pinned esp toolchain for the ESP32-S3
/// (rustc fork, `rust-src` for `-Zbuild-std`, Xtensa LLVM and GCC).
pub fn install() -> Vec<Cmd> {
    vec![
        Cmd::cargo(["install", "espup", "--locked", "--version", ESPUP_VERSION]),
        Cmd::new("espup").args([
            "install",
            "--targets",
            "esp32s3",
            "--toolchain-version",
            XTENSA_RUST_VERSION,
            "--skip-version-parse",
        ]),
    ]
}

/// The frame-time firmware (`crates/genesoxide-esp32s3`, ADR 0018).
pub const FIRMWARE: &str = "genesoxide-esp32s3";

/// `rustup run esp cargo <sub> -p <package> ... --release --target xtensa
/// -Zbuild-std=core,alloc`: a release build for the ESP32-S3.
fn esp_cargo(sub: &str, package: &[&str]) -> Cmd {
    Cmd::new("rustup")
        .args(["run", ESP_TOOLCHAIN, "cargo", sub, "-p"])
        .args(package.iter().copied())
        .args([
            "--release",
            "--target",
            XTENSA_TARGET,
            "-Zbuild-std=core,alloc",
        ])
}

/// The core built for the ESP32-S3 with the esp toolchain, then the firmware
/// that links it (release, as flashed), built and linted for the device.
///
/// `export_file` is the shell file `espup install` writes (`~/export-esp.sh`):
/// its `PATH` entry holds the Xtensa GCC the firmware links with, so each
/// command gets that `PATH` (prepended to `path`, the current one).
pub fn xtensa(export_file: Option<&str>, path: &str) -> Vec<Cmd> {
    let cmds = vec![
        esp_cargo("build", &["genesoxide-core", "--no-default-features"]),
        esp_cargo("build", &[FIRMWARE]),
        esp_cargo("clippy", &[FIRMWARE]).args(["--", "-D", "warnings"]),
    ];
    let env = export_file.map_or_else(Vec::new, |text| export_vars(text, path));
    cmds.into_iter()
        .map(|cmd| {
            env.iter().fold(cmd, |cmd, (key, value)| {
                cmd.env(key.as_str(), value.as_str())
            })
        })
        .collect()
}

/// Runs [`xtensa`] with the export file `espup install` wrote to `$HOME`.
///
/// # Errors
///
/// Fails if a command fails or an environment variable is not UTF-8.
pub fn run_xtensa(root: &Path) -> Result<()> {
    let export_file = match env::var_opt::<String>("HOME")? {
        Some(home) => {
            let file = Path::new(&home).join("export-esp.sh");
            if file.is_file() {
                Some(fs::read_string(&file)?)
            } else {
                None
            }
        }
        None => None,
    };
    let path = env::var_or("PATH", String::new())?;
    plan::run_all(&xtensa(export_file.as_deref(), &path), root)
}

/// The `export NAME="value"` lines of an espup export file, with `$PATH`
/// replaced by `path`. Other lines are ignored.
pub fn export_vars(text: &str, path: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("export "))
        .filter_map(|assignment| assignment.split_once('='))
        .map(|(name, value)| {
            let value = value.trim().trim_matches('"').replace("$PATH", path);
            (name.trim().to_owned(), value)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(cmds: &[Cmd]) -> Vec<String> {
        cmds.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn thumb_builds_lints_and_tests_the_core_without_std() {
        assert_eq!(
            lines(&thumb()),
            [
                "cargo build -p genesoxide-core --no-default-features \
                 --target thumbv7em-none-eabihf",
                "cargo clippy -p genesoxide-core --no-default-features \
                 --target thumbv7em-none-eabihf -- -D warnings",
                "cargo test -p genesoxide-core --no-default-features",
            ]
        );
    }

    #[test]
    fn install_pins_espup_and_the_toolchain() {
        assert_eq!(
            lines(&install()),
            [
                "cargo install espup --locked --version 0.19.0",
                "espup install --targets esp32s3 --toolchain-version 1.100.0.0 \
                 --skip-version-parse",
            ]
        );
    }

    const EXPORT_FILE: &str = "export LIBCLANG_PATH=\"/esp/clang/lib\"\n\
        export PATH=\"/esp/xtensa-esp-elf/bin:$PATH\"\n\
        # comment\n";

    #[test]
    fn export_file_variables_are_read() {
        assert_eq!(
            export_vars(EXPORT_FILE, "/usr/bin"),
            [
                ("LIBCLANG_PATH".to_owned(), "/esp/clang/lib".to_owned()),
                (
                    "PATH".to_owned(),
                    "/esp/xtensa-esp-elf/bin:/usr/bin".to_owned()
                ),
            ]
        );
        assert_eq!(export_vars("echo hi\n", "/usr/bin").len(), 0);
    }

    #[test]
    fn xtensa_commands_get_the_esp_path() {
        for cmd in xtensa(Some(EXPORT_FILE), "/usr/bin") {
            assert!(
                cmd.env.contains(&(
                    "PATH".to_owned(),
                    "/esp/xtensa-esp-elf/bin:/usr/bin".to_owned()
                )),
                "{cmd}"
            );
        }
        assert!(
            xtensa(None, "/usr/bin")
                .iter()
                .all(|cmd| cmd.env.is_empty())
        );
    }

    #[test]
    fn xtensa_builds_the_core_with_the_esp_toolchain() {
        assert_eq!(
            lines(&xtensa(None, "/usr/bin")),
            [
                "rustup run esp cargo build -p genesoxide-core --no-default-features \
                 --release --target xtensa-esp32s3-none-elf -Zbuild-std=core,alloc",
                "rustup run esp cargo build -p genesoxide-esp32s3 \
                 --release --target xtensa-esp32s3-none-elf -Zbuild-std=core,alloc",
                "rustup run esp cargo clippy -p genesoxide-esp32s3 \
                 --release --target xtensa-esp32s3-none-elf -Zbuild-std=core,alloc \
                 -- -D warnings",
            ]
        );
    }
}
