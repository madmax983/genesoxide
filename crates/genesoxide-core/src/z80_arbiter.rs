//! 68000 ⇄ Z80 bus arbitration: the BUSREQ/BUSACK handshake at `0xA11100`
//! and the Z80 /RESET line at `0xA11200`.
//!
//! # Hardware model
//!
//! The 68000 takes the Z80's bus by writing `1` to bit 0 (bit 8 for a word
//! write) of `0xA11100`, which drives the Z80's `/BUSREQ` low. The Z80 samples
//! `/BUSREQ` at the end of each machine cycle, finishes that cycle, then
//! tri-states its bus and drives `/BUSACK` low. Software polls bit 0 of
//! `0xA11100` until it reads `0` (bus granted) before touching Z80 RAM or the
//! YM2612 through the `0xA00000` window. Writing `0` releases the bus and the
//! Z80 resumes on the next cycle.
//!
//! Writing `0` to bit 0 of `0xA11200` asserts the Z80's `/RESET` (the Z80
//! stops); writing `1` releases it and the Z80 restarts at `PC = 0`. A Z80 held
//! in reset does not answer `/BUSREQ`, so the bus reads as not granted, and the
//! 68000 cannot reach Z80 space, until `/RESET` is released (as in Genesis Plus
//! GX, where the grant needs both lines). A request already waiting is then
//! granted at once.
//!
//! # Timing model
//!
//! All times are absolute master-clock ticks (the 53.69 MHz NTSC master clock:
//! one 68000 cycle is 7 ticks, one Z80 T-state is 15). The core keeps the Z80
//! synchronised to the 68000 at 68000-instruction granularity, so when a
//! BUSREQ write lands at tick `t` the Z80 has already been run up to its next
//! instruction boundary `z ≥ t`. Real hardware grants at the end of the
//! current *machine* cycle, which is never more than
//! [`BUSACK_MAX_LATENCY_TICKS`] away, so BUSACK asserts at
//! `t + min(z − t, BUSACK_MAX_LATENCY_TICKS)`.
//!
//! The arbiter is a pure state machine with no knowledge of the CPUs, so its
//! safety properties can be stated and checked in isolation (see the unit
//! tests, the property tests, and the Verus proof in
//! `verus/z80_arbiter.rs`):
//!
//! * **Mutual exclusion**: at no tick may the Z80 run while the 68000 holds the
//!   bus ([`Z80Arbiter::bus_granted`] and [`Z80Arbiter::z80_may_run`] are never
//!   both true).
//! * **Bounded latency**: a request made while the Z80 runs is granted no
//!   later than `t + BUSACK_MAX_LATENCY_TICKS`.
//! * **No grant in reset**: while `/RESET` is asserted the 68000 never owns the
//!   bus.
//! * **Prompt release**: once BUSREQ is cleared the 68000 never reads "granted".
//! * **Reset edge**: a reset release is latched exactly on the asserted →
//!   released edge, and the Z80 cannot run again until that latch is consumed.

use serde::{Deserialize, Serialize};

use crate::scheduler::MASTER_PER_Z80;

/// Longest Z80 machine cycle the 68000 can be kept waiting for, in Z80
/// T-states.
///
/// M1 opcode fetches are 4 T-states; with the extra T-state of
/// internal-operation M-cycles a request waits at most 5 T-states.
pub const BUSACK_MAX_LATENCY_Z80_CYCLES: u64 = 5;

/// [`BUSACK_MAX_LATENCY_Z80_CYCLES`] in master-clock ticks.
pub const BUSACK_MAX_LATENCY_TICKS: u64 = BUSACK_MAX_LATENCY_Z80_CYCLES * MASTER_PER_Z80;

/// Extra Z80 T-states charged when the Z80 reaches the 68000 bus through the
/// banked `0x8000..=0xFFFF` window.
///
/// The Z80 waits for the 68000 to give up the main bus. This is the typical arbitration delay measured on hardware and
/// used by `BlastEm`.
pub const Z80_BANK_ACCESS_Z80_PENALTY: u64 = 3;

/// 68000 cycles lost each time the Z80 takes the 68000 bus through the banked
/// window (the 68000 is held off the bus while the Z80 access completes).
pub const Z80_BANK_ACCESS_68K_PENALTY: u64 = 8;

/// Wait state, in 68000 cycles, for each 68000 access to the Z80 address space
/// (`0xA00000..=0xA0FFFF`).
pub const M68K_Z80_AREA_WAIT: u64 = 1;

/// The BUSREQ/BUSACK and /RESET state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Z80Arbiter {
    /// The 68000 is driving `/BUSREQ` (it wrote 1 to `0xA11100`).
    busreq: bool,
    /// `/RESET` is asserted (the 68000 wrote 0 to `0xA11200`).
    reset: bool,
    /// Master tick at which `/BUSACK` asserts for the current request. Only
    /// meaningful while `busreq` is set.
    busack_tick: u64,
    /// `/RESET` was released and the Z80 has not been reset yet. The Z80 may
    /// not run until [`Z80Arbiter::take_reset_release`] consumes this.
    reset_release_pending: bool,
}

impl Default for Z80Arbiter {
    fn default() -> Self {
        Self::power_on()
    }
}

impl Z80Arbiter {
    /// Power-on state: the Z80 is held in reset and the bus is not requested.
    #[must_use]
    pub const fn power_on() -> Self {
        Self {
            busreq: false,
            reset: true,
            busack_tick: 0,
            reset_release_pending: false,
        }
    }

    /// Rebuilds an arbiter from saved fields.
    #[must_use]
    pub const fn from_parts(
        busreq: bool,
        reset: bool,
        busack_tick: u64,
        reset_release_pending: bool,
    ) -> Self {
        Self {
            busreq,
            reset,
            busack_tick,
            reset_release_pending,
        }
    }

    /// The 68000 is requesting the bus.
    #[must_use]
    pub const fn bus_requested(&self) -> bool {
        self.busreq
    }

    /// The Z80's `/RESET` line is asserted.
    #[must_use]
    pub const fn in_reset(&self) -> bool {
        self.reset
    }

    /// A reset release is latched and has not been applied to the Z80 yet.
    #[must_use]
    pub const fn reset_release_pending(&self) -> bool {
        self.reset_release_pending
    }

    /// Master tick at which the current request is (or was) acknowledged.
    #[must_use]
    pub const fn busack_tick(&self) -> u64 {
        self.busack_tick
    }

    /// `/BUSACK` is asserted at `tick`: the 68000 owns the Z80 bus.
    #[must_use]
    pub const fn bus_granted(&self, tick: u64) -> bool {
        self.busreq && !self.reset && tick >= self.busack_tick
    }

    /// The 68000 reaches Z80 space (`0xA00000..=0xA0FFFF`): it requested the
    /// bus and the Z80 is out of reset.
    ///
    /// This does not wait for BUSACK. Some games touch Z80 RAM right after the
    /// request without polling, and Genesis Plus GX lets them.
    #[must_use]
    pub const fn m68k_access_open(&self) -> bool {
        self.busreq && !self.reset
    }

    /// Bit 0 of a `0xA11100` read at `tick`: `0` = bus granted to the 68000,
    /// `1` = the Z80 still owns it.
    #[must_use]
    pub const fn busreq_status_bit(&self, tick: u64) -> u8 {
        if self.bus_granted(tick) { 0 } else { 1 }
    }

    /// The Z80 may start an instruction at `tick`.
    #[must_use]
    pub const fn z80_may_run(&self, tick: u64) -> bool {
        !(self.reset || self.reset_release_pending || self.busreq && tick >= self.busack_tick)
    }

    /// The 68000 wrote the BUSREQ bit at master tick `tick`; the Z80 has been
    /// run up to its instruction boundary `z80_tick`.
    ///
    /// A fresh request is acknowledged once the Z80 finishes its current
    /// machine cycle, bounded by [`BUSACK_MAX_LATENCY_TICKS`]. Re-writing `1`
    /// while already requesting does not move the acknowledge point.
    pub const fn write_busreq(&mut self, request: bool, tick: u64, z80_tick: u64) {
        if request && !self.busreq {
            let lag = z80_tick.saturating_sub(tick);
            let lag = if lag < BUSACK_MAX_LATENCY_TICKS {
                lag
            } else {
                BUSACK_MAX_LATENCY_TICKS
            };
            self.busack_tick = tick.saturating_add(lag);
        }
        self.busreq = request;
    }

    /// The 68000 wrote the RESET control: `assert = true` holds the Z80 in
    /// reset, `false` releases it. Releasing latches a pending Z80 reset.
    pub const fn write_reset(&mut self, assert: bool) {
        if self.reset && !assert {
            self.reset_release_pending = true;
        }
        self.reset = assert;
    }

    /// Consumes a latched reset release. Returns `true` exactly once per
    /// release edge; the caller must then reset the Z80 before running it.
    pub const fn take_reset_release(&mut self) -> bool {
        let pending = self.reset_release_pending;
        self.reset_release_pending = false;
        pending
    }

    /// Ticks from `now` until the current request is acknowledged (0 when no
    /// request is outstanding or it is already granted). Used to save the
    /// arbiter relative to the frame boundary.
    #[must_use]
    pub const fn busack_remaining(&self, now: u64) -> u64 {
        if self.busreq {
            self.busack_tick.saturating_sub(now)
        } else {
            0
        }
    }

    /// Moves the acknowledge point to `now + remaining` (restoring a save made
    /// with [`Z80Arbiter::busack_remaining`] onto a new timeline).
    pub const fn rebase_busack(&mut self, now: u64, remaining: u64) {
        self.busack_tick = now.saturating_add(remaining);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn power_on_holds_reset_and_releases_bus() {
        let arb = Z80Arbiter::power_on();
        assert!(arb.in_reset());
        assert!(!arb.bus_requested());
        assert!(!arb.bus_granted(0));
        assert_eq!(arb.busreq_status_bit(0), 1);
        assert!(!arb.z80_may_run(0));
    }

    #[test]
    fn request_while_running_waits_for_machine_cycle() {
        let mut arb = Z80Arbiter::from_parts(false, false, 0, false);
        // Z80 is 30 ticks (2 T-states) into an instruction past the request.
        arb.write_busreq(true, 1_000, 1_030);
        assert!(!arb.bus_granted(1_000));
        assert!(!arb.bus_granted(1_029));
        assert!(arb.bus_granted(1_030));
        assert_eq!(arb.busreq_status_bit(1_029), 1);
        assert_eq!(arb.busreq_status_bit(1_030), 0);
        assert!(arb.z80_may_run(1_029));
        assert!(!arb.z80_may_run(1_030));
    }

    #[test]
    fn latency_is_capped_at_one_machine_cycle() {
        let mut arb = Z80Arbiter::from_parts(false, false, 0, false);
        // The Z80 overshot by a long instruction (23 T-states).
        arb.write_busreq(true, 2_000, 2_000 + 23 * MASTER_PER_Z80);
        assert_eq!(arb.busack_tick(), 2_000 + BUSACK_MAX_LATENCY_TICKS);
    }

    #[test]
    fn z80_behind_the_request_grants_at_once() {
        let mut arb = Z80Arbiter::from_parts(false, false, 0, false);
        arb.write_busreq(true, 500, 400);
        assert!(arb.bus_granted(500));
    }

    #[test]
    fn request_during_reset_is_granted_when_reset_is_released() {
        let mut arb = Z80Arbiter::power_on();
        arb.write_busreq(true, 10, 10);
        assert!(!arb.bus_granted(10));
        assert!(!arb.m68k_access_open());
        arb.write_reset(false);
        assert!(arb.bus_granted(10));
        assert!(arb.m68k_access_open());
    }

    #[test]
    fn rewriting_request_does_not_extend_latency() {
        let mut arb = Z80Arbiter::from_parts(false, false, 0, false);
        arb.write_busreq(true, 100, 130);
        arb.write_busreq(true, 120, 200);
        assert_eq!(arb.busack_tick(), 130);
    }

    #[test]
    fn release_frees_bus_immediately() {
        let mut arb = Z80Arbiter::from_parts(false, false, 0, false);
        arb.write_busreq(true, 100, 100);
        assert!(arb.bus_granted(100));
        arb.write_busreq(false, 150, 150);
        assert!(!arb.bus_granted(150));
        assert!(arb.z80_may_run(150));
    }

    #[test]
    fn reset_release_latches_once() {
        let mut arb = Z80Arbiter::power_on();
        arb.write_reset(false);
        assert!(arb.reset_release_pending());
        assert!(!arb.z80_may_run(0), "Z80 must be reset before it runs");
        assert!(arb.take_reset_release());
        assert!(!arb.take_reset_release());
        assert!(arb.z80_may_run(0));
        // Releasing an already-released line is not an edge.
        arb.write_reset(false);
        assert!(!arb.reset_release_pending());
    }

    #[test]
    fn reset_assert_stops_z80() {
        let mut arb = Z80Arbiter::from_parts(false, false, 0, false);
        arb.write_reset(true);
        assert!(!arb.z80_may_run(0));
        assert!(!arb.reset_release_pending());
    }

    #[test]
    fn busack_rebase_round_trips() {
        let mut arb = Z80Arbiter::from_parts(false, false, 0, false);
        arb.write_busreq(true, 1_000, 1_060);
        let remaining = arb.busack_remaining(1_010);
        assert_eq!(remaining, 50);
        arb.rebase_busack(0, remaining);
        assert!(!arb.bus_granted(49));
        assert!(arb.bus_granted(50));
    }

    #[derive(Debug, Clone)]
    enum Op {
        BusReq {
            request: bool,
            dt: u64,
            z80_lead: u64,
        },
        Reset {
            assert: bool,
            dt: u64,
        },
        TakeRelease {
            dt: u64,
        },
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (any::<bool>(), 0u64..2_000, 0u64..600).prop_map(|(request, dt, z80_lead)| {
                Op::BusReq {
                    request,
                    dt,
                    z80_lead,
                }
            }),
            (any::<bool>(), 0u64..2_000).prop_map(|(assert, dt)| Op::Reset { assert, dt }),
            (0u64..2_000).prop_map(|dt| Op::TakeRelease { dt }),
        ]
    }

    proptest! {
        /// Mutual exclusion, bounded latency, prompt release and the reset
        /// edge rule hold across arbitrary 68000 write sequences.
        #[test]
        fn arbitration_invariants(ops in proptest::collection::vec(op(), 1..64), probe in 0u64..4_000) {
            let mut arb = Z80Arbiter::power_on();
            let mut now = 0u64;
            for op in ops {
                match op {
                    Op::BusReq { request, dt, z80_lead } => {
                        now += dt;
                        let was_requested = arb.bus_requested();
                        let old_ack = arb.busack_tick();
                        arb.write_busreq(request, now, now + z80_lead);
                        if request && !was_requested {
                            prop_assert!(arb.busack_tick() >= now);
                            prop_assert!(arb.busack_tick() <= now + BUSACK_MAX_LATENCY_TICKS);
                            prop_assert_eq!(
                                arb.bus_granted(now + BUSACK_MAX_LATENCY_TICKS),
                                !arb.in_reset()
                            );
                        }
                        if request && was_requested {
                            prop_assert_eq!(arb.busack_tick(), old_ack);
                        }
                        if !request {
                            prop_assert!(!arb.bus_granted(now));
                            prop_assert!(!arb.bus_granted(now + probe));
                        }
                    }
                    Op::Reset { assert, dt } => {
                        now += dt;
                        let was_reset = arb.in_reset();
                        let was_pending = arb.reset_release_pending();
                        arb.write_reset(assert);
                        prop_assert_eq!(
                            arb.reset_release_pending(),
                            was_pending || (was_reset && !assert)
                        );
                    }
                    Op::TakeRelease { dt } => {
                        now += dt;
                        arb.take_reset_release();
                        prop_assert!(!arb.reset_release_pending());
                    }
                }
                for t in [now, now + probe, now.saturating_sub(probe)] {
                    prop_assert!(!(arb.bus_granted(t) && arb.z80_may_run(t)));
                    prop_assert!(!arb.bus_granted(t) || arb.m68k_access_open());
                    // Granted is monotone in time while no writes happen.
                    if arb.bus_granted(t) {
                        prop_assert!(arb.bus_granted(t + probe));
                    }
                    prop_assert_eq!(arb.busreq_status_bit(t) == 0, arb.bus_granted(t));
                }
            }
        }
    }
}
