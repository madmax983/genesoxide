//! Verus specification and proof of the controller port logic.
//!
//! This file mirrors `phase` and `count_rise` in
//! `crates/genesoxide-core/src/io/pad.rs` and `read_lines` in
//! `crates/genesoxide-core/src/io/mod.rs`. It proves:
//!
//! * a 6-button pad polled with TH going high, low, high, low... answers in
//!   exactly the documented order: three ordinary polls of which the third low
//!   is the signature, then the extra buttons, then the all-ones nibble, and
//!   from there on like a 3-button pad until it times out;
//! * a 3-button pad only ever shows its two ordinary groups;
//! * the edge counter never passes its maximum and never goes back;
//! * a data-register read takes each bit from exactly one side: the register
//!   for bit 7 and driven lines, the device for the rest.
//!
//! The runtime tests (`io::tests`) check the same properties against the
//! production code. Keep the two in step: change these specs first, then the
//! runtime code.
//!
//! Run with: `verus verus/controller_io.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const TH_COUNT_MAX: u8 = 4;

pub enum Phase {
    High,
    Low,
    Signature,
    Extras,
    ExtrasLow,
}

/// What a pad shows on read `n` (from 0) of a burst that starts with TH high
/// and toggles it before every further read.
pub open spec fn documented(six_button: bool, n: nat) -> Phase {
    if six_button && n == 5 {
        Phase::Signature
    } else if six_button && n == 6 {
        Phase::Extras
    } else if six_button && n == 7 {
        Phase::ExtrasLow
    } else if n % 2 == 0 {
        Phase::High
    } else {
        Phase::Low
    }
}

pub open spec fn spec_phase(six_button: bool, rises: u8, high: bool) -> Phase {
    if six_button && rises == 2 && !high {
        Phase::Signature
    } else if six_button && rises == 3 {
        if high {
            Phase::Extras
        } else {
            Phase::ExtrasLow
        }
    } else if high {
        Phase::High
    } else {
        Phase::Low
    }
}

pub fn phase(six_button: bool, rises: u8, high: bool) -> (r: Phase)
    ensures
        r == spec_phase(six_button, rises, high),
        // A 3-button pad never leaves its two groups.
        !six_button ==> r == if high {
            Phase::High
        } else {
            Phase::Low
        },
{
    if six_button && rises == 2 && !high {
        Phase::Signature
    } else if six_button && rises == 3 {
        if high {
            Phase::Extras
        } else {
            Phase::ExtrasLow
        }
    } else if high {
        Phase::High
    } else {
        Phase::Low
    }
}

pub open spec fn spec_count_rise(rises: u8) -> u8 {
    if rises < TH_COUNT_MAX {
        (rises + 1) as u8
    } else {
        TH_COUNT_MAX
    }
}

pub fn count_rise(rises: u8) -> (r: u8)
    ensures
        r == spec_count_rise(rises),
        r <= TH_COUNT_MAX,
        rises <= TH_COUNT_MAX ==> r >= rises,
{
    if rises < TH_COUNT_MAX {
        rises + 1
    } else {
        TH_COUNT_MAX
    }
}

/// Rising edges counted when read `n` of the burst happens. TH is already high
/// at read 0, so that one is no edge.
pub open spec fn rises_at(n: nat) -> u8
    decreases n,
{
    if n == 0 {
        0
    } else if n % 2 == 0 {
        spec_count_rise(rises_at((n - 1) as nat))
    } else {
        rises_at((n - 1) as nat)
    }
}

proof fn lemma_rises_at(n: nat)
    ensures
        rises_at(n) as int == if n / 2 < 4 {
            (n / 2) as int
        } else {
            4
        },
    decreases n,
{
    if n > 0 {
        lemma_rises_at((n - 1) as nat);
    }
}

/// The burst comes out in the documented order, however long it goes on.
pub proof fn lemma_burst_matches_documentation(six_button: bool, n: nat)
    ensures
        spec_phase(six_button, rises_at(n), n % 2 == 0) == documented(six_button, n),
{
    lemma_rises_at(n);
}

pub open spec fn bit(v: u8, i: u8) -> bool {
    (v >> i) & 1u8 == 1u8
}

pub fn read_lines(data: u8, ctrl: u8, device: u8) -> (r: u8)
    ensures
        forall|i: u8|
            i < 8 ==> #[trigger] bit(r, i) == if i == 7 || bit(ctrl, i) {
                bit(data, i)
            } else {
                bit(device, i)
            },
{
    let driven = ctrl | 0x80;
    let r = (data & driven) | (device & !driven);
    assert forall|i: u8| i < 8 implies #[trigger] bit(r, i) == if i == 7 || bit(ctrl, i) {
        bit(data, i)
    } else {
        bit(device, i)
    } by {
        assert(i < 8 && r == (data & (ctrl | 0x80u8)) | (device & !(ctrl | 0x80u8)) ==> (((r >> i)
            & 1u8 == 1u8) == if i == 7 || (ctrl >> i) & 1u8 == 1u8 {
            (data >> i) & 1u8 == 1u8
        } else {
            (device >> i) & 1u8 == 1u8
        })) by (bit_vector);
    }
    r
}

fn main() {
}

} // verus!
