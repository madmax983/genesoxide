//! Frame-time statistics over a window of frames, in whole microseconds.
//!
//! Integer only: the report must not depend on the device's float formatting,
//! and the LX7's FPU is single precision. Verus spec: `verus/frame_stats.rs`
//! (min ≤ mean ≤ max, `min * frames ≤ total ≤ max * frames`, the over-budget
//! count, and what the real-time percentage means).

use core::fmt;

use genesoxide_core::scheduler::MASTER_CLOCK_NTSC;
use genesoxide_core::timing::MASTER_TICKS_PER_FRAME_NTSC;

/// One NTSC frame of real time, rounded down: 896,040 master ticks at
/// 53.693175 MHz is 16,688.1 µs (59.92 Hz). A frame that takes longer than
/// this cannot run at full speed.
pub const NTSC_FRAME_BUDGET_US: u32 =
    (MASTER_TICKS_PER_FRAME_NTSC * 1_000_000 / MASTER_CLOCK_NTSC) as u32;

/// Frame times seen in one measurement window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStats {
    frames: u32,
    total_us: u64,
    min_us: u32,
    max_us: u32,
    over_budget: u32,
}

impl Default for FrameStats {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameStats {
    /// An empty window.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            frames: 0,
            total_us: 0,
            min_us: u32::MAX,
            max_us: 0,
            over_budget: 0,
        }
    }

    /// Adds one frame that took `us` microseconds. Saturates rather than
    /// wrapping (a window would need 2^32 frames, over two years at 60 Hz).
    pub fn record(&mut self, us: u32) {
        self.frames = self.frames.saturating_add(1);
        self.total_us = self.total_us.saturating_add(u64::from(us));
        self.min_us = self.min_us.min(us);
        self.max_us = self.max_us.max(us);
        if us > NTSC_FRAME_BUDGET_US {
            self.over_budget = self.over_budget.saturating_add(1);
        }
    }

    /// Frames recorded.
    #[must_use]
    pub const fn frames(&self) -> u32 {
        self.frames
    }

    /// Sum of all frame times.
    #[must_use]
    pub const fn total_us(&self) -> u64 {
        self.total_us
    }

    /// Fastest frame, or `None` for an empty window.
    #[must_use]
    pub const fn min_us(&self) -> Option<u32> {
        if self.frames == 0 {
            None
        } else {
            Some(self.min_us)
        }
    }

    /// Slowest frame, or `None` for an empty window.
    #[must_use]
    pub const fn max_us(&self) -> Option<u32> {
        if self.frames == 0 {
            None
        } else {
            Some(self.max_us)
        }
    }

    /// Frames slower than [`NTSC_FRAME_BUDGET_US`].
    #[must_use]
    pub const fn over_budget(&self) -> u32 {
        self.over_budget
    }

    /// Mean frame time, rounded down, or `None` for an empty window.
    #[must_use]
    pub const fn mean_us(&self) -> Option<u32> {
        if self.frames == 0 {
            None
        } else {
            // total ≤ max * frames, so the quotient fits in u32.
            Some((self.total_us / self.frames as u64) as u32)
        }
    }

    /// Emulation speed as a percentage of real time (100 = exactly 59.92
    /// frames a second), rounded down; `None` for an empty window. A window
    /// whose frames took no measurable time reports `u32::MAX`.
    #[must_use]
    pub const fn percent_of_real_time(&self) -> Option<u32> {
        if self.frames == 0 {
            return None;
        }
        if self.total_us == 0 {
            return Some(u32::MAX);
        }
        let budget = NTSC_FRAME_BUDGET_US as u64 * self.frames as u64 * 100;
        let percent = budget / self.total_us;
        Some(if percent > u32::MAX as u64 {
            u32::MAX
        } else {
            percent as u32
        })
    }
}

/// Microseconds as milliseconds with one decimal (`16688` -> `16.6`).
struct Ms(u32);

impl fmt::Display for Ms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.0 / 1000, self.0 % 1000 / 100)
    }
}

/// One line of the serial report:
///
/// ```text
/// frames 60: mean 41.2 ms, min 40.1 ms, max 45.0 ms, 40% of real time, 60 over 16.6 ms
/// ```
impl fmt::Display for FrameStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.mean_us(), self.percent_of_real_time()) {
            (Some(mean), Some(percent)) => write!(
                f,
                "frames {}: mean {} ms, min {} ms, max {} ms, {}% of real time, {} over {} ms",
                self.frames,
                Ms(mean),
                Ms(self.min_us),
                Ms(self.max_us),
                percent,
                self.over_budget,
                Ms(NTSC_FRAME_BUDGET_US),
            ),
            _ => f.write_str("frames 0"),
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::string::ToString;
    use std::vec::Vec;

    use proptest::prelude::*;

    use super::*;

    #[test]
    fn budget_is_one_ntsc_frame() {
        assert_eq!(NTSC_FRAME_BUDGET_US, 16_688);
    }

    #[test]
    fn empty_window_has_no_figures() {
        let s = FrameStats::new();
        assert_eq!(s, FrameStats::default());
        assert_eq!(s.frames(), 0);
        assert_eq!(s.total_us(), 0);
        assert_eq!(s.mean_us(), None);
        assert_eq!(s.min_us(), None);
        assert_eq!(s.max_us(), None);
        assert_eq!(s.percent_of_real_time(), None);
        assert_eq!(s.over_budget(), 0);
        assert_eq!(s.to_string(), "frames 0");
    }

    #[test]
    fn reports_a_slow_window() {
        let mut s = FrameStats::new();
        for us in [40_100, 45_000, 38_600] {
            s.record(us);
        }
        assert_eq!(s.mean_us(), Some(41_233));
        assert_eq!(s.min_us(), Some(38_600));
        assert_eq!(s.max_us(), Some(45_000));
        assert_eq!(s.over_budget(), 3);
        assert_eq!(s.percent_of_real_time(), Some(40));
        assert_eq!(
            s.to_string(),
            "frames 3: mean 41.2 ms, min 38.6 ms, max 45.0 ms, 40% of real time, 3 over 16.6 ms"
        );
    }

    #[test]
    fn frame_exactly_on_budget_is_not_over() {
        let mut s = FrameStats::new();
        s.record(NTSC_FRAME_BUDGET_US);
        assert_eq!(s.over_budget(), 0);
        assert_eq!(s.percent_of_real_time(), Some(100));
        s.record(NTSC_FRAME_BUDGET_US + 1);
        assert_eq!(s.over_budget(), 1);
        assert_eq!(s.percent_of_real_time(), Some(99));
    }

    #[test]
    fn zero_time_frames_report_saturated_speed() {
        let mut s = FrameStats::new();
        s.record(0);
        assert_eq!(s.mean_us(), Some(0));
        assert_eq!(s.percent_of_real_time(), Some(u32::MAX));
    }

    #[test]
    fn huge_speed_saturates() {
        let mut s = FrameStats::new();
        // 100 * 16,688 * 3,000 frames / 1 µs is past u32::MAX.
        for _ in 0..3000 {
            s.record(0);
        }
        s.record(1);
        assert_eq!(s.percent_of_real_time(), Some(u32::MAX));
    }

    proptest! {
        #[test]
        fn window_invariants(times in proptest::collection::vec(any::<u32>(), 1..200)) {
            let mut s = FrameStats::new();
            for &t in &times {
                s.record(t);
            }
            let n = times.len() as u64;
            let (min, max, mean) = (
                s.min_us().unwrap(),
                s.max_us().unwrap(),
                s.mean_us().unwrap(),
            );
            prop_assert_eq!(u64::from(s.frames()), n);
            prop_assert_eq!(s.total_us(), times.iter().map(|&t| u64::from(t)).sum::<u64>());
            prop_assert_eq!(min, *times.iter().min().unwrap());
            prop_assert_eq!(max, *times.iter().max().unwrap());
            prop_assert!(min <= mean && mean <= max);
            prop_assert!(u64::from(min) * n <= s.total_us() && s.total_us() <= u64::from(max) * n);
            let over = times.iter().filter(|&&t| t > NTSC_FRAME_BUDGET_US).count() as u32;
            prop_assert_eq!(s.over_budget(), over);
        }

        #[test]
        fn percent_matches_the_definition(times in proptest::collection::vec(1u32..1_000_000, 1..100)) {
            let mut s = FrameStats::new();
            for &t in &times {
                s.record(t);
            }
            let total: u64 = times.iter().map(|&t| u64::from(t)).sum();
            let budget = u64::from(NTSC_FRAME_BUDGET_US) * times.len() as u64;
            let p = u64::from(s.percent_of_real_time().unwrap());
            // p = floor(100 * budget / total)
            prop_assert!(p * total <= 100 * budget && 100 * budget < (p + 1) * total);
            // Full speed exactly when the mean frame fits the budget.
            prop_assert_eq!(p >= 100, total <= budget);
        }

        #[test]
        fn display_never_panics(times in proptest::collection::vec(any::<u32>(), 0..20)) {
            let mut s = FrameStats::new();
            for &t in &times {
                s.record(t);
            }
            let line = s.to_string();
            let words: Vec<&str> = line.split_whitespace().collect();
            prop_assert_eq!(words[0], "frames");
        }
    }
}
