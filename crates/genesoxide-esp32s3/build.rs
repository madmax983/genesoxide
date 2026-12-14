//! Writes the profiling `scene` workload ROM to `OUT_DIR/scene.bin` for
//! `include_bytes!`, and adds the esp-hal linker script on the device target.

use std::path::PathBuf;

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let rom = genesoxide_test_harness::workloads::scene_rom();
    std::fs::write(out.join("scene.bin"), rom).expect("write scene.bin to OUT_DIR");

    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("xtensa") {
        // esp-hal's memory map and vector table; Xtensa links without crt0.
        println!("cargo:rustc-link-arg-bins=-Tlinkall.x");
        println!("cargo:rustc-link-arg-bins=-nostartfiles");
        // linkall.x maps IRAM code and data into one segment on purpose.
        println!("cargo:rustc-link-arg-bins=-Wl,--no-warn-rwx-segments");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
