//! Verus specification and proof of the firmware's frame-time statistics.
//!
//! This file mirrors `crates/genesoxide-esp32s3/src/stats.rs` (same fields and
//! code; `saturating_add` is written out as a comparison, and the frame count
//! is kept below `u32::MAX` by precondition rather than by saturation). The
//! statistics are modelled as the multiset of recorded frame times, a
//! `Seq<u32>` ghost field `times`, and the proof shows that the counters always
//! describe it:
//!
//! * [`FrameStats::inv`]: `frames == times.len()`, `total_us` is their sum,
//!   `min_us`/`max_us` are their minimum/maximum (`u32::MAX`/`0` when empty),
//!   `over_budget` counts the frames above the budget, and
//!   `min * frames <= total <= max * frames`;
//! * `record` appends to `times` and preserves the invariant;
//! * `mean_us` lies between `min_us` and `max_us`;
//! * `percent_of_real_time` is `floor(100 * budget * frames / total)`, so it is
//!   at least 100 exactly when the mean frame fits the budget (full speed).
//!
//! The runtime tests (`stats::tests`, including proptests of random windows)
//! check the same properties against the production code. Change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/frame_stats.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

/// One NTSC frame in whole microseconds (`stats::NTSC_FRAME_BUDGET_US`).
pub const NTSC_FRAME_BUDGET_US: u32 = 16_688;

pub open spec fn sum(s: Seq<u32>) -> int
    decreases s.len(),
{
    if s.len() == 0 { 0 } else { sum(s.drop_last()) + s.last() as int }
}

pub open spec fn smin(s: Seq<u32>) -> u32
    decreases s.len(),
{
    if s.len() == 0 {
        u32::MAX
    } else {
        let m = smin(s.drop_last());
        if s.last() < m { s.last() } else { m }
    }
}

pub open spec fn smax(s: Seq<u32>) -> u32
    decreases s.len(),
{
    if s.len() == 0 {
        0
    } else {
        let m = smax(s.drop_last());
        if s.last() > m { s.last() } else { m }
    }
}

pub open spec fn over(s: Seq<u32>) -> int
    decreases s.len(),
{
    if s.len() == 0 {
        0
    } else {
        over(s.drop_last()) + if s.last() > NTSC_FRAME_BUDGET_US { 1int } else { 0int }
    }
}

/// Every time lies between the minimum and maximum.
proof fn lemma_bounds(s: Seq<u32>, i: int)
    requires
        0 <= i < s.len(),
    ensures
        smin(s) <= s[i] <= smax(s),
    decreases s.len(),
{
    if i < s.len() - 1 {
        lemma_bounds(s.drop_last(), i);
    }
}

/// `min * n <= sum <= max * n`, and the sum fits comfortably in u64.
proof fn lemma_sum_bounds(s: Seq<u32>)
    ensures
        smin(s) as int * s.len() <= sum(s) || s.len() == 0,
        sum(s) <= smax(s) as int * s.len(),
        0 <= sum(s) <= u32::MAX as int * s.len(),
    decreases s.len(),
{
    if s.len() > 0 {
        let p = s.drop_last();
        lemma_sum_bounds(p);
        let x = s.last() as int;
        let (mn, mx) = (smin(s) as int, smax(s) as int);
        let (pmn, pmx) = (smin(p) as int, smax(p) as int);
        let n = p.len() as int;
        assert(s.drop_last() == p);
        assert(sum(s) == sum(p) + x);
        assert(mn <= pmn && mn <= x);
        assert(mx >= pmx && mx >= x);
        assert(mn * n <= pmn * n || n == 0) by (nonlinear_arith)
            requires mn <= pmn, n >= 0;
        assert(pmx * n <= mx * n) by (nonlinear_arith)
            requires pmx <= mx, n >= 0;
        if n == 0 {
            assert(sum(p) == 0);
            assert(mn == x);
        } else {
            assert(pmn * n <= sum(p));
        }
        assert(mn * n <= sum(p));
        assert(mn * (n + 1) == mn * n + mn) by (nonlinear_arith);
        assert(mx * (n + 1) == mx * n + mx) by (nonlinear_arith);
        assert(u32::MAX as int * (n + 1) == u32::MAX as int * n + u32::MAX as int)
            by (nonlinear_arith);
    }
}

pub struct FrameStats {
    pub frames: u32,
    pub total_us: u64,
    pub min_us: u32,
    pub max_us: u32,
    pub over_budget: u32,
    pub times: Ghost<Seq<u32>>,
}

impl FrameStats {
    pub open spec fn inv(&self) -> bool {
        &&& self.frames as int == self.times@.len()
        &&& self.total_us as int == sum(self.times@)
        &&& self.min_us == smin(self.times@)
        &&& self.max_us == smax(self.times@)
        &&& self.over_budget as int == over(self.times@)
    }

    pub fn new() -> (s: Self)
        ensures
            s.inv(),
            s.times@ == Seq::<u32>::empty(),
    {
        FrameStats {
            frames: 0,
            total_us: 0,
            min_us: u32::MAX,
            max_us: 0,
            over_budget: 0,
            times: Ghost(Seq::empty()),
        }
    }

    /// The runtime saturates at `u32::MAX` frames (over two years at 60 Hz);
    /// below that it never needs to.
    pub fn record(&mut self, us: u32)
        requires
            old(self).inv(),
            old(self).frames < u32::MAX,
        ensures
            final(self).inv(),
            final(self).times@ == old(self).times@.push(us),
    {
        let ghost t = self.times@.push(us);
        assert(t.drop_last() =~= self.times@);
        proof {
            lemma_sum_bounds(self.times@);
            lemma_over_bound(self.times@);
        }
        self.frames = self.frames + 1;
        self.total_us = self.total_us + us as u64;
        self.min_us = if us < self.min_us { us } else { self.min_us };
        self.max_us = if us > self.max_us { us } else { self.max_us };
        if us > NTSC_FRAME_BUDGET_US {
            self.over_budget = self.over_budget + 1;
        }
        self.times = Ghost(t);
    }

    pub fn mean_us(&self) -> (m: Option<u32>)
        requires
            self.inv(),
        ensures
            self.frames == 0 ==> m.is_none(),
            self.frames > 0 ==> m.is_some() && self.min_us <= m.unwrap() <= self.max_us
                && m.unwrap() as int == sum(self.times@) / (self.frames as int),
    {
        if self.frames == 0 {
            None
        } else {
            proof {
                lemma_sum_bounds(self.times@);
                let n = self.frames as int;
                let t = self.total_us as int;
                let q = t / n;
                assert(self.min_us as int * n <= t);
                assert(t <= self.max_us as int * n);
                assert(self.min_us as int <= q) by (nonlinear_arith)
                    requires self.min_us as int * n <= t, n > 0, q == t / n;
                assert(q <= self.max_us as int) by (nonlinear_arith)
                    requires t <= self.max_us as int * n, n > 0, q == t / n, t >= 0;
            }
            Some((self.total_us / self.frames as u64) as u32)
        }
    }

    pub fn percent_of_real_time(&self) -> (p: Option<u32>)
        requires
            self.inv(),
        ensures
            self.frames == 0 ==> p.is_none(),
            self.frames > 0 && self.total_us == 0 ==> p == Some(u32::MAX),
            self.frames > 0 && self.total_us > 0 ==> ({
                let budget = 100 * NTSC_FRAME_BUDGET_US as int * self.frames as int;
                let exact = budget / self.total_us as int;
                p.is_some() && (exact <= u32::MAX ==> p.unwrap() as int == exact)
                    && (exact > u32::MAX ==> p.unwrap() == u32::MAX)
                    // Full speed exactly when the frames fit their budget.
                    && (p.unwrap() >= 100 <==> self.total_us as int
                        <= NTSC_FRAME_BUDGET_US as int * self.frames as int)
            }),
    {
        if self.frames == 0 {
            return None;
        }
        if self.total_us == 0 {
            return Some(u32::MAX);
        }
        let budget = NTSC_FRAME_BUDGET_US as u64 * self.frames as u64 * 100;
        let percent = budget / self.total_us;
        proof {
            let b = NTSC_FRAME_BUDGET_US as int * self.frames as int;
            let t = self.total_us as int;
            assert(0 <= b <= NTSC_FRAME_BUDGET_US as int * u32::MAX as int) by (nonlinear_arith)
                requires b == NTSC_FRAME_BUDGET_US as int * self.frames as int,
                    self.frames as int <= u32::MAX as int, self.frames >= 0;
            assert(budget as int == 100 * b) by (nonlinear_arith)
                requires budget as int == NTSC_FRAME_BUDGET_US as int * self.frames as int * 100,
                    b == NTSC_FRAME_BUDGET_US as int * self.frames as int;
            assert(percent as int == (100 * b) / t);
            assert(100 * NTSC_FRAME_BUDGET_US as int * self.frames as int == 100 * b)
                by (nonlinear_arith) requires b == NTSC_FRAME_BUDGET_US as int * self.frames as int;
            lemma_full_speed(b, t);
        }
        Some(if percent > u32::MAX as u64 {
            u32::MAX
        } else {
            percent as u32
        })
    }
}

proof fn lemma_over_bound(s: Seq<u32>)
    ensures
        0 <= over(s) <= s.len(),
    decreases s.len(),
{
    if s.len() > 0 {
        lemma_over_bound(s.drop_last());
    }
}

/// `floor(100 b / t) >= 100` exactly when `t <= b`.
proof fn lemma_full_speed(b: int, t: int)
    requires
        b >= 0,
        t > 0,
    ensures
        (100 * b) / t >= 100 <==> t <= b,
{
    if t <= b {
        assert(100 * t <= 100 * b);
        assert((100 * t) / t == 100) by (nonlinear_arith) requires t > 0;
        vstd::arithmetic::div_mod::lemma_div_is_ordered(100 * t, 100 * b, t);
    } else {
        assert(100 * b < 100 * t);
        assert((100 * b) / t < 100) by (nonlinear_arith)
            requires 100 * b < 100 * t, t > 0, b >= 0;
    }
}

fn main() {
}

} // verus!
