//! ESP32-S3 bring-up firmware for Genesoxide (ADR 0014 follow-up 1, ADR 0018).
//!
//! The firmware boots the core in its device configuration, runs the `scene`
//! profiling ROM (embedded in flash and read in place) and prints frame-time
//! statistics over serial once a second. This library holds everything but
//! the board setup, so it builds and tests on the host:
//!
//! * [`stats`]: integer frame-time statistics and the report line;
//! * [`bench`]: the device-configured core, the RGB565 line sink and the timed
//!   frame loop;
//! * [`run`]: warm-up, then report windows forever (device) or `n` times
//!   (host).
//!
//! The binary (`src/main.rs`) supplies the clock and the serial printer.

#![no_std]

extern crate alloc;

pub mod bench;
pub mod stats;

use core::fmt;

use genesoxide_core::GenesisCore;

use crate::bench::LineSink;

pub(crate) mod prelude {
    pub use alloc::boxed::Box;
}

/// The `scene` workload ROM, built by `build.rs`.
///
/// `genesoxide_test_harness::workloads::scene_rom`: H40, two full scroll
/// planes, 80 sprites DMA'd every V-blank, a 68000 main loop and a Z80 driver
/// playing FM + PSG.
pub static SCENE_ROM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/scene.bin"));

/// Frames run before the first report, so boot code is behind it.
pub const WARMUP_FRAMES: u32 = 30;

/// Frames per report window (about one second of game time).
pub const WINDOW_FRAMES: u32 = 60;

/// Something that takes the report lines: `esp_println` on the device,
/// stdout on the host.
pub trait Report {
    /// Prints one line.
    fn line(&mut self, args: fmt::Arguments<'_>);
}

impl<F: FnMut(fmt::Arguments<'_>)> Report for F {
    fn line(&mut self, args: fmt::Arguments<'_>) {
        self(args);
    }
}

/// Warms the core up, then measures `windows` windows of [`WINDOW_FRAMES`]
/// frames (`None`: forever) and reports each with its row checksum. Returns
/// the last window's statistics.
pub fn run<C: FnMut() -> u64, R: Report>(
    core: &mut GenesisCore,
    windows: Option<u32>,
    mut now_us: C,
    out: &mut R,
) -> stats::FrameStats {
    let mut sink = LineSink::new();
    let warmup = bench::measure(core, &mut sink, WARMUP_FRAMES, &mut now_us);
    out.line(format_args!("warm-up {warmup}"));
    let mut last = warmup;
    let mut window = 0u32;
    while windows.is_none_or(|n| window < n) {
        last = bench::measure(core, &mut sink, WINDOW_FRAMES, &mut now_us);
        window = window.wrapping_add(1);
        out.line(format_args!(
            "window {window}: {last}, rows {}, checksum {:08x}",
            sink.rows(),
            sink.checksum()
        ));
    }
    last
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::string::{String, ToString};
    use std::vec::Vec;

    use super::*;

    #[test]
    fn scene_rom_is_embedded() {
        // More than the vector table, with a reset PC inside the ROM.
        assert!(SCENE_ROM.len() > 0x200);
        let pc = u32::from_be_bytes([SCENE_ROM[4], SCENE_ROM[5], SCENE_ROM[6], SCENE_ROM[7]]);
        assert!(
            (0x200..SCENE_ROM.len() as u32).contains(&pc),
            "reset PC {pc:#x}"
        );
    }

    #[test]
    fn run_reports_warmup_and_each_window() {
        let mut core = bench::boot(SCENE_ROM);
        let mut lines = Vec::<String>::new();
        let mut t = 0u64;
        let last = run(
            &mut core,
            Some(2),
            || {
                t += 20_000;
                t
            },
            &mut |args: fmt::Arguments<'_>| lines.push(args.to_string()),
        );
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("warm-up frames 30: mean 20.0 ms"));
        assert!(lines[1].starts_with("window 1: frames 60: mean 20.0 ms"));
        assert!(lines[2].starts_with("window 2: frames 60:"));
        assert!(lines[2].contains("83% of real time, 60 over 16.6 ms"));
        assert!(lines[2].contains(&std::format!("rows {}", (30 + 120) * 224)));
        assert_eq!(last.frames(), WINDOW_FRAMES);
    }

    #[test]
    fn zero_windows_only_warms_up() {
        let mut core = bench::boot(SCENE_ROM);
        let mut count = 0;
        let last = run(&mut core, Some(0), || 0, &mut |_: fmt::Arguments<'_>| {
            count += 1;
        });
        assert_eq!(count, 1);
        assert_eq!(last.frames(), WARMUP_FRAMES);
    }
}
