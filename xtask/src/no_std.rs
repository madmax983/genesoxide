//! The `no-std` job: genesoxide-core builds without `std`, for the targets
//! the ESP32-S3 port needs. See docs/adr/0014-no-std-core-and-esp32-s3.md.

use crate::plan::Cmd;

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

/// The core built for the ESP32-S3 with the esp toolchain (release, as the
/// firmware will be).
pub fn xtensa() -> Vec<Cmd> {
    vec![Cmd::new("rustup").args([
        "run",
        ESP_TOOLCHAIN,
        "cargo",
        "build",
        "-p",
        "genesoxide-core",
        "--no-default-features",
        "--release",
        "--target",
        XTENSA_TARGET,
        "-Zbuild-std=core,alloc",
    ])]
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

    #[test]
    fn xtensa_builds_the_core_with_the_esp_toolchain() {
        assert_eq!(
            lines(&xtensa()),
            [
                "rustup run esp cargo build -p genesoxide-core --no-default-features \
              --release --target xtensa-esp32s3-none-elf -Zbuild-std=core,alloc"
            ]
        );
    }
}
