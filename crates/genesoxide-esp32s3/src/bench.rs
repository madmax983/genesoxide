//! The measurement loop the firmware runs: step frames through the device
//! output path and time each one.
//!
//! The core is set up as on the device (`CoreOptions::device()`: no RGBA
//! framebuffer, rewind off, ROM borrowed in place) and every row goes through
//! [`LineSink`], which converts it to RGB565 like the line buffer an SPI
//! display's DMA would read. So a measured frame costs what a real frame on
//! the device will, minus the display transfer itself.

use genesoxide_core::{Command, CoreOptions, GenesisCore, Scanline, ScanlineSink};

use crate::prelude::Box;
use crate::stats::FrameStats;

/// Widest output row (H40).
pub const MAX_LINE_PIXELS: usize = 320;

/// RGB565 line buffer: the display-side half of the device frame.
#[derive(Debug, Clone)]
pub struct LineSink {
    line: [u16; MAX_LINE_PIXELS],
    rows: u32,
    checksum: u32,
}

impl Default for LineSink {
    fn default() -> Self {
        Self::new()
    }
}

impl LineSink {
    /// An empty buffer.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            line: [0; MAX_LINE_PIXELS],
            rows: 0,
            checksum: 0,
        }
    }

    /// Rows converted since the sink was made.
    #[must_use]
    pub const fn rows(&self) -> u32 {
        self.rows
    }

    /// A running checksum of every converted row (FNV-1a over the RGB565
    /// words), printed by the firmware so a run on the device can be checked
    /// against the host: the same ROM and frame count must give the same sum.
    /// It also keeps the conversion from being optimised away.
    #[must_use]
    pub const fn checksum(&self) -> u32 {
        self.checksum
    }

    /// The last converted row.
    #[must_use]
    pub const fn line(&self) -> &[u16; MAX_LINE_PIXELS] {
        &self.line
    }
}

impl ScanlineSink for LineSink {
    fn scanline(&mut self, line: &Scanline<'_>) {
        let width = line.width().min(MAX_LINE_PIXELS);
        line.write_rgb565(&mut self.line[..width]);
        let mut hash = self.checksum ^ u32::from(line.y());
        for &px in &self.line[..width] {
            hash = (hash ^ u32::from(px)).wrapping_mul(0x0100_0193);
        }
        self.checksum = hash;
        self.rows = self.rows.wrapping_add(1);
    }
}

/// A core configured as on the device, with `rom` loaded in place.
#[must_use]
pub fn boot(rom: &'static [u8]) -> Box<GenesisCore> {
    let mut core = Box::new(GenesisCore::with_options(CoreOptions::device()));
    core.execute(Command::LoadStaticRom(rom));
    core
}

/// Steps `frames` frames into `sink`, timing each with `now_us`.
///
/// `now_us` is any monotonic microsecond clock: the ESP32-S3 system timer on
/// the device, `std::time::Instant` on the host. A clock that goes backwards
/// counts as zero; a frame longer than `u32::MAX` µs saturates.
pub fn measure<C: FnMut() -> u64>(
    core: &mut GenesisCore,
    sink: &mut LineSink,
    frames: u32,
    mut now_us: C,
) -> FrameStats {
    let mut stats = FrameStats::new();
    for _ in 0..frames {
        let start = now_us();
        core.step_frame_to(sink);
        let end = now_us();
        let elapsed = end.saturating_sub(start);
        stats.record(u32::try_from(elapsed).unwrap_or(u32::MAX));
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SCENE_ROM;

    /// The scene ROM renders H40 at 224 lines.
    const ROWS_PER_FRAME: u32 = 224;

    #[test]
    fn measure_steps_and_converts_every_row() {
        let mut core = boot(SCENE_ROM);
        assert!(
            core.framebuffer_rgba().is_empty(),
            "device path keeps no RGBA buffer"
        );
        let mut sink = LineSink::new();
        let mut t = 0u64;
        let stats = measure(&mut core, &mut sink, 5, || {
            t += 7_000;
            t
        });
        assert_eq!(stats.frames(), 5);
        assert_eq!(stats.mean_us(), Some(7_000));
        assert_eq!(stats.over_budget(), 0);
        assert_eq!(sink.rows(), 5 * ROWS_PER_FRAME);
        assert_ne!(sink.checksum(), 0);
        assert!(
            sink.line().iter().any(|&px| px != 0),
            "the scene draws something"
        );
    }

    #[test]
    fn checksum_is_deterministic() {
        let run = || {
            let mut core = boot(SCENE_ROM);
            let mut sink = LineSink::default();
            let _ = measure(&mut core, &mut sink, 3, || 0);
            sink.checksum()
        };
        assert_eq!(run(), run());
    }

    #[test]
    fn backwards_and_huge_clock_steps_are_clamped() {
        let mut core = boot(SCENE_ROM);
        let mut sink = LineSink::new();
        let mut readings = [100u64, 50, 0, u64::MAX].into_iter();
        let stats = measure(&mut core, &mut sink, 2, || readings.next().unwrap_or(0));
        assert_eq!(stats.min_us(), Some(0));
        assert_eq!(stats.max_us(), Some(u32::MAX));
    }

    #[test]
    fn rows_wider_than_the_buffer_are_cut() {
        let mut sink = LineSink::new();
        let pixels = [0u16; MAX_LINE_PIXELS + 8];
        sink.scanline(&Scanline::new(3, &pixels));
        assert_eq!(sink.rows(), 1);
    }
}
