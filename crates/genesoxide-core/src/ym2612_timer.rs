//! YM2612 timer counters and busy window, as pure functions of elapsed time.
//!
//! Timers A and B count down once per FM sample (1008 master ticks) and set
//! their status flag when they expire. Software polls those flags at arbitrary
//! times, so [`run`] computes in constant time what stepping the counter
//! sample by sample would give; `verus/ym2612_timer.rs` proves the two equal.
//!
//! The busy flag (status bit 7) stays set for [`BUSY_TICKS`] after a data
//! write, counted from the chip's next internal clock edge, as in Genesis
//! Plus GX.

/// Master ticks per FM sample: 24 internal clocks of [`INTERNAL_TICKS`].
pub const SAMPLE_TICKS: u64 = 1008;

/// Master ticks per YM2612 internal clock (master / 7 / 6).
pub const INTERNAL_TICKS: u64 = 42;

/// How long a data write keeps the chip busy: 32 internal clocks.
pub const BUSY_TICKS: u64 = 32 * INTERNAL_TICKS;

/// A down-counter after some samples, and whether it expired on the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimerRun {
    /// Samples left until the next expiry.
    pub counter: u16,
    /// The timer expired at least once.
    pub expired: bool,
}

/// One sample: count down, and on reaching zero expire and take `reload`.
///
/// A counter of 0 (power-on) expires on its first sample, like a counter of 1.
#[must_use]
pub const fn step(counter: u16, reload: u16) -> TimerRun {
    if counter <= 1 {
        TimerRun {
            counter: reload,
            expired: true,
        }
    } else {
        TimerRun {
            counter: counter - 1,
            expired: false,
        }
    }
}

/// `samples` applications of [`step`] in constant time. `reload` must not be 0
/// (a timer period is always at least one sample).
#[must_use]
pub const fn run(counter: u16, reload: u16, samples: u64) -> TimerRun {
    if samples == 0 {
        return TimerRun {
            counter,
            expired: false,
        };
    }
    let first = if counter == 0 { 1 } else { counter as u64 };
    if samples < first {
        TimerRun {
            counter: (first - samples) as u16,
            expired: false,
        }
    } else {
        let past = (samples - first) % (reload as u64);
        TimerRun {
            counter: (reload as u64 - past) as u16,
            expired: true,
        }
    }
}

/// Samples clocked strictly before master tick `now`, when the next one is
/// due at `next_sample`.
#[must_use]
pub const fn samples_before(next_sample: u64, now: u64) -> u64 {
    if now <= next_sample {
        0
    } else {
        (now - next_sample - 1) / SAMPLE_TICKS + 1
    }
}

/// Tick at which the chip stops being busy after a data write at `now`.
///
/// `next_sample` (not before `now`) gives the phase of the internal clock: the
/// write is taken on the first clock edge at or after `now`.
#[must_use]
pub const fn busy_until(next_sample: u64, now: u64) -> u64 {
    now + next_sample.saturating_sub(now) % INTERNAL_TICKS + BUSY_TICKS
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn busy_window_is_32_internal_clocks_from_the_next_edge() {
        // A clock edge falls on the write itself, then one tick after it.
        assert_eq!(busy_until(1008, 0), 1344);
        assert_eq!(busy_until(1008, 1), 42 + 1344);
        assert_eq!(busy_until(1008, 1008), 1008 + 1344);
    }

    #[test]
    fn a_sample_due_now_has_not_been_clocked() {
        assert_eq!(samples_before(1008, 1007), 0);
        assert_eq!(samples_before(1008, 1008), 0);
        assert_eq!(samples_before(1008, 1009), 1);
        assert_eq!(samples_before(1008, 2016), 1);
        assert_eq!(samples_before(1008, 2017), 2);
    }

    proptest! {
        /// The closed form is the stepped counter.
        #[test]
        fn run_equals_stepping(counter in 0u16..=4096, reload in 1u16..=4096, samples in 0u64..9000) {
            let mut stepped = TimerRun { counter, expired: false };
            for _ in 0..samples {
                let next = step(stepped.counter, reload);
                stepped = TimerRun { counter: next.counter, expired: stepped.expired || next.expired };
            }
            prop_assert_eq!(run(counter, reload, samples), stepped);
        }

        /// The clocked samples are exactly those due before `now`.
        #[test]
        fn samples_before_counts_due_ticks(next in 0u64..5000, now in 0u64..50_000) {
            let n = samples_before(next, now);
            prop_assert!(next + n * SAMPLE_TICKS >= now);
            prop_assert!(n == 0 || next + (n - 1) * SAMPLE_TICKS < now);
        }
    }
}
