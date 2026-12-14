//! The ESP32-S3 frame-time firmware, and its host twin.
//!
//! On `xtensa-esp32s3-none-elf` this is the firmware: 240 MHz, heap in
//! internal SRAM, the scene ROM read from flash in place, a report line over
//! the USB serial/JTAG console (or UART0) every 60 frames, forever. Flash and
//! watch it with `espflash flash --monitor` (see the crate README).
//!
//! Anywhere else it runs the same loop on the host for a few windows, so the
//! checksums can be compared with the device's.

#![cfg_attr(target_arch = "xtensa", no_std, no_main)]

#[cfg(target_arch = "xtensa")]
mod device {
    // Panics print a backtrace over serial, then halt.
    use esp_backtrace as _;
    use esp_hal::clock::CpuClock;
    use esp_hal::time::Instant;
    use genesoxide_esp32s3::{SCENE_ROM, bench, run};

    esp_bootloader_esp_idf::esp_app_desc!();

    /// Main heap in internal SRAM: the device start-up heap, boxed
    /// `GenesisCore` included, is 162 KB on this ROM, and
    /// `genesoxide-test-harness/tests/startup_heap.rs` holds it under these
    /// 192 KB. The rest of internal DRAM (about 130 KB) is the stack, which
    /// must hold a 72 KB `GenesisCore` while `bench::boot` builds it before
    /// boxing it (see ADR 0018).
    const HEAP_BYTES: usize = 192 * 1024;

    /// The bootloader's DRAM (`dram2_seg`), free once the app runs: headroom.
    const RECLAIMED_HEAP_BYTES: usize = 64 * 1024;

    #[esp_hal::main]
    fn main() -> ! {
        let _peripherals =
            esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
        esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: RECLAIMED_HEAP_BYTES);
        esp_alloc::heap_allocator!(size: HEAP_BYTES);

        esp_println::println!(
            "genesoxide-esp32s3: scene ROM {} bytes, CPU 240 MHz",
            SCENE_ROM.len()
        );
        let mut core = bench::boot(SCENE_ROM);
        esp_println::println!(
            "heap after boot: {} of {} bytes used",
            esp_alloc::HEAP.used(),
            HEAP_BYTES + RECLAIMED_HEAP_BYTES
        );

        let clock = || Instant::now().duration_since_epoch().as_micros();
        run(&mut core, None, clock, &mut |args: core::fmt::Arguments<
            '_,
        >| {
            esp_println::println!("{args}");
        });
        unreachable!("run(None) reports forever")
    }
}

#[cfg(not(target_arch = "xtensa"))]
fn main() {
    use std::time::Instant;

    use genesoxide_esp32s3::{SCENE_ROM, bench, run};

    // Windows to run: first argument, default 3.
    let windows = std::env::args()
        .nth(1)
        .and_then(|arg| arg.parse().ok())
        .unwrap_or(3);
    println!(
        "genesoxide-esp32s3 (host): scene ROM {} bytes",
        SCENE_ROM.len()
    );
    let mut core = bench::boot(SCENE_ROM);
    let start = Instant::now();
    let clock = || u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    run(
        &mut core,
        Some(windows),
        clock,
        &mut |args: std::fmt::Arguments<'_>| {
            println!("{args}");
        },
    );
}
