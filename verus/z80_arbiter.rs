//! Verus specification and proof of the 68000 ⇄ Z80 bus arbiter.
//!
//! This file mirrors `crates/genesoxide-core/src/z80_arbiter.rs` (same fields,
//! same transition code) so its executable functions are checked against the
//! specs below, and proves the arbiter's safety properties for every state and
//! every tick:
//!
//! * mutual exclusion: the Z80 never runs while the 68000 holds its bus;
//! * bounded BUSACK latency for a fresh request, and no grant while in reset;
//! * a released bus is never reported as granted;
//! * a grant, once given, stays given until the 68000 writes again;
//! * a reset release is latched on exactly the asserted -> released edge and
//!   blocks the Z80 until it is consumed.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change the model and
//! these proofs first, then the runtime code.
//!
//! Run with: `verus verus/z80_arbiter.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

/// One Z80 T-state in master-clock ticks.
pub const MASTER_PER_Z80: u64 = 15;

/// Longest machine cycle a bus request can wait for, in master ticks.
pub const BUSACK_MAX_LATENCY_TICKS: u64 = 75;  // 5 Z80 T-states

pub struct Z80Arbiter {
    pub busreq: bool,
    pub reset: bool,
    pub busack_tick: u64,
    pub reset_release_pending: bool,
}

impl Z80Arbiter {
    /// BUSACK is asserted at `tick`: the 68000 owns the Z80 bus.
    pub open spec fn granted(self, tick: int) -> bool {
        self.busreq && !self.reset && tick >= self.busack_tick as int
    }

    /// The Z80 may start an instruction at `tick`.
    pub open spec fn may_run(self, tick: int) -> bool {
        !self.reset && !self.reset_release_pending && !(self.busreq && tick
            >= self.busack_tick as int)
    }

    pub fn power_on() -> (r: Self)
        ensures
            r.reset,
            !r.busreq,
            !r.reset_release_pending,
            forall|t: int| #![auto] !r.granted(t) && !r.may_run(t),
    {
        Z80Arbiter { busreq: false, reset: true, busack_tick: 0, reset_release_pending: false }
    }

    pub fn bus_granted(&self, tick: u64) -> (r: bool)
        ensures
            r == self.granted(tick as int),
    {
        self.busreq && !self.reset && tick >= self.busack_tick
    }

    pub fn m68k_access_open(&self) -> (r: bool)
        ensures
            r == (self.busreq && !self.reset),
            // A granted bus is always reachable, and once the latency has
            // passed a reachable bus is granted.
            forall|t: int| #![auto] self.granted(t) ==> r,
            forall|t: int| #![auto] r && t >= self.busack_tick ==> self.granted(t),
    {
        self.busreq && !self.reset
    }

    pub fn z80_may_run(&self, tick: u64) -> (r: bool)
        ensures
            r == self.may_run(tick as int),
    {
        !self.reset && !self.reset_release_pending && !(self.busreq && tick >= self.busack_tick)
    }

    pub fn write_busreq(&mut self, request: bool, tick: u64, z80_tick: u64)
        ensures
            final(self).busreq == request,
            final(self).reset == old(self).reset,
            final(self).reset_release_pending == old(self).reset_release_pending,
            // Bounded latency for a fresh request.
            request && !old(self).busreq ==> tick as int <= final(self).busack_tick as int
                && final(self).busack_tick as int <= tick as int + BUSACK_MAX_LATENCY_TICKS as int,
            request && !old(self).busreq && !old(self).reset ==> final(self).granted(
                tick as int + BUSACK_MAX_LATENCY_TICKS as int,
            ),
            // No machine cycle to finish: acknowledged at once.
            request && !old(self).busreq && z80_tick <= tick ==> final(self).busack_tick == tick,
            // Re-requesting never postpones the acknowledge.
            request && old(self).busreq ==> final(self).busack_tick == old(self).busack_tick,
            // A released bus is never reported as granted.
            !request ==> forall|t: int| #![auto] !final(self).granted(t),
    {
        if request && !self.busreq {
            let lag = if z80_tick > tick {
                z80_tick - tick
            } else {
                0
            };
            let lag = if lag < BUSACK_MAX_LATENCY_TICKS {
                lag
            } else {
                BUSACK_MAX_LATENCY_TICKS
            };
            self.busack_tick = if tick <= u64::MAX - lag {
                tick + lag
            } else {
                u64::MAX
            };
        }
        self.busreq = request;
    }

    pub fn write_reset(&mut self, assert: bool)
        ensures
            final(self).reset == assert,
            final(self).busreq == old(self).busreq,
            final(self).busack_tick == old(self).busack_tick,
            final(self).reset_release_pending == (old(self).reset_release_pending || (old(self).reset
                && !assert)),
    {
        if self.reset && !assert {
            self.reset_release_pending = true;
        }
        self.reset = assert;
    }

    pub fn take_reset_release(&mut self) -> (r: bool)
        ensures
            r == old(self).reset_release_pending,
            !final(self).reset_release_pending,
            final(self).reset == old(self).reset,
            final(self).busreq == old(self).busreq,
            final(self).busack_tick == old(self).busack_tick,
    {
        let pending = self.reset_release_pending;
        self.reset_release_pending = false;
        pending
    }
}

/// Mutual exclusion: at no tick do both CPUs own the Z80 bus.
pub proof fn lemma_mutual_exclusion(a: Z80Arbiter, t: int)
    ensures
        !(a.granted(t) && a.may_run(t)),
{
}

/// A grant persists for all later ticks until the 68000 writes again.
pub proof fn lemma_grant_is_monotone(a: Z80Arbiter, t1: int, t2: int)
    requires
        t1 <= t2,
        a.granted(t1),
    ensures
        a.granted(t2),
{
}

/// While the Z80 is in reset the 68000 never owns its bus.
pub proof fn lemma_reset_never_grants(a: Z80Arbiter, t: int)
    requires
        a.reset,
    ensures
        !a.granted(t),
{
}

/// A latched reset release blocks the Z80 until it has been consumed.
pub proof fn lemma_pending_release_blocks_z80(a: Z80Arbiter, t: int)
    requires
        a.reset_release_pending,
    ensures
        !a.may_run(t),
{
}

/// With the bus released and reset not asserted (and no pending release), the
/// Z80 owns its bus at every tick.
pub proof fn lemma_free_bus_lets_z80_run(a: Z80Arbiter, t: int)
    requires
        !a.busreq,
        !a.reset,
        !a.reset_release_pending,
    ensures
        a.may_run(t),
        !a.granted(t),
{
}

/// The canonical boot handshake: request the bus, release reset, then hand
/// the bus back. Every step keeps mutual exclusion and ends with the Z80
/// running after its reset has been applied.
pub fn boot_handshake(tick: u64) -> (r: Z80Arbiter)
    requires
        tick <= u64::MAX - BUSACK_MAX_LATENCY_TICKS,
    ensures
        r.may_run(tick as int),
        !r.granted(tick as int),
{
    let mut a = Z80Arbiter::power_on();
    a.write_busreq(true, tick, tick);
    assert(!a.granted(tick as int));
    a.write_reset(false);
    assert(a.granted(tick as int));
    assert(a.reset_release_pending);
    a.write_busreq(false, tick, tick);
    let applied = a.take_reset_release();
    assert(applied);
    a
}

fn main() {
}

} // verus!
