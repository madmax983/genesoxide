//! Verus specification and proof of the YM2612 timer counters and busy window.
//!
//! This file mirrors `crates/genesoxide-core/src/ym2612_timer.rs` (same
//! functions and code; `saturating_sub` is written out as a comparison). What a
//! timer does is defined sample by sample: `stepped` applies [`step`] `n` times.
//! The proof shows:
//!
//! * `run`, the closed form the core uses when a CPU polls the status register,
//!   gives exactly the counter and the expiry of `stepped`, for any counter,
//!   any non-zero reload value and any number of samples;
//! * running in two parts is the same as running once, so how often the core
//!   catches the timers up cannot be observed (`stepped_splits`);
//! * `samples_before` counts exactly the samples due before a time;
//! * the busy window ends 32 internal clocks after the first clock edge at or
//!   after the write, so it lasts at least 32 and less than 33 clocks.
//!
//! The proptests in the runtime module check the same properties against the
//! production code. Change these specs first, then the runtime code.
//!
//! Run with: `verus verus/ym2612_timer.rs` (CI job `verus`).

use vstd::arithmetic::div_mod::{
    lemma_fundamental_div_mod, lemma_fundamental_div_mod_converse, lemma_mod_bound,
};
use vstd::prelude::*;

verus! {

pub const SAMPLE_TICKS: u64 = 1008;

pub const INTERNAL_TICKS: u64 = 42;

pub const BUSY_TICKS: u64 = 1344;

#[derive(Clone, Copy)]
pub struct TimerRun {
    pub counter: u16,
    pub expired: bool,
}

// ── Specification ───────────────────────────────────────────────────────

/// One sample.
pub open spec fn step_spec(counter: u16, reload: u16) -> TimerRun {
    if counter <= 1 {
        TimerRun { counter: reload, expired: true }
    } else {
        TimerRun { counter: (counter - 1) as u16, expired: false }
    }
}

/// `n` samples, one after the other.
pub open spec fn stepped(counter: u16, reload: u16, n: nat) -> TimerRun
    decreases n,
{
    if n == 0 {
        TimerRun { counter, expired: false }
    } else {
        let before = stepped(counter, reload, (n - 1) as nat);
        let last = step_spec(before.counter, reload);
        TimerRun { counter: last.counter, expired: before.expired || last.expired }
    }
}

/// Samples until the first expiry (a counter of 0 behaves like 1).
pub open spec fn first_expiry(counter: u16) -> int {
    if counter == 0 { 1 } else { counter as int }
}

/// The closed form of [`stepped`].
pub open spec fn run_spec(counter: u16, reload: u16, n: nat) -> TimerRun {
    let first = first_expiry(counter);
    if n == 0 {
        TimerRun { counter, expired: false }
    } else if n < first {
        TimerRun { counter: (first - n) as u16, expired: false }
    } else {
        TimerRun { counter: (reload - (n - first) % (reload as int)) as u16, expired: true }
    }
}

// ── Proofs ──────────────────────────────────────────────────────────────

pub proof fn closed_form_is_stepping(counter: u16, reload: u16, n: nat)
    requires
        reload > 0,
    ensures
        stepped(counter, reload, n) == run_spec(counter, reload, n),
    decreases n,
{
    if n > 0 {
        closed_form_is_stepping(counter, reload, (n - 1) as nat);
        let first = first_expiry(counter);
        let r = reload as int;
        if n > first {
            let past = n - 1 - first;
            let m = past % r;
            let q = past / r;
            lemma_fundamental_div_mod(past, r);
            lemma_mod_bound(past, r);
            if m + 1 < r {
                lemma_fundamental_div_mod_converse(past + 1, r, q, m + 1);
            } else {
                assert(r * q + r == (q + 1) * r) by (nonlinear_arith);
                assert(r * q == q * r) by (nonlinear_arith);
                lemma_fundamental_div_mod_converse(past + 1, r, q + 1, 0);
            }
        } else if n == first {
            assert(0int % r == 0) by (nonlinear_arith)
                requires r > 0;
        }
    }
}

/// Catching up in two parts gives what one run gives.
pub proof fn stepped_splits(counter: u16, reload: u16, a: nat, b: nat)
    ensures
        ({
            let first = stepped(counter, reload, a);
            let second = stepped(first.counter, reload, b);
            stepped(counter, reload, a + b) == TimerRun {
                counter: second.counter,
                expired: first.expired || second.expired,
            }
        }),
    decreases b,
{
    if b > 0 {
        stepped_splits(counter, reload, a, (b - 1) as nat);
        assert((a + b - 1) as nat == a + (b - 1) as nat);
    }
}

// ── Mirrored code ───────────────────────────────────────────────────────

pub fn step(counter: u16, reload: u16) -> (r: TimerRun)
    ensures
        r == step_spec(counter, reload),
{
    if counter <= 1 {
        TimerRun { counter: reload, expired: true }
    } else {
        TimerRun { counter: counter - 1, expired: false }
    }
}

pub fn run(counter: u16, reload: u16, samples: u64) -> (r: TimerRun)
    requires
        reload > 0,
    ensures
        r == stepped(counter, reload, samples as nat),
        samples > 0 && reload > 0 ==> r.counter > 0,
{
    proof {
        closed_form_is_stepping(counter, reload, samples as nat);
    }
    if samples == 0 {
        return TimerRun { counter, expired: false };
    }
    let first = if counter == 0 { 1 } else { counter as u64 };
    if samples < first {
        TimerRun { counter: (first - samples) as u16, expired: false }
    } else {
        let past = (samples - first) % (reload as u64);
        TimerRun { counter: (reload as u64 - past) as u16, expired: true }
    }
}

/// Exactly the samples due at `next_sample + k * SAMPLE_TICKS < now`.
pub fn samples_before(next_sample: u64, now: u64) -> (n: u64)
    ensures
        n > 0 ==> next_sample + (n - 1) * SAMPLE_TICKS < now,
        now <= next_sample + n * SAMPLE_TICKS,
{
    if now <= next_sample {
        0
    } else {
        (now - next_sample - 1) / SAMPLE_TICKS + 1
    }
}

pub fn busy_until(next_sample: u64, now: u64) -> (end: u64)
    requires
        now <= u64::MAX - 2 * BUSY_TICKS,
    ensures
        now + BUSY_TICKS <= end < now + BUSY_TICKS + INTERNAL_TICKS,
        // The internal clock has an edge at each sample.
        next_sample >= now ==> (next_sample - (end - BUSY_TICKS)) % (INTERNAL_TICKS as int) == 0,
{
    let to_sample = if next_sample > now { next_sample - now } else { 0 };
    now + to_sample % INTERNAL_TICKS + BUSY_TICKS
}

fn main() {
}

} // verus!
