//! Verus specification and proof of the VDP interrupt logic.
//!
//! This file mirrors `crates/genesoxide-core/src/vdp_interrupt.rs` (same
//! code) so its executable functions are checked against the specs below. It
//! proves, for every register value and latch state:
//!
//! * a level is driven only for a latch that is both pending and enabled, and
//!   the vertical interrupt outranks the horizontal one;
//! * an acknowledge clears exactly the interrupt being driven, so the level
//!   strictly drops (no interrupt is taken twice) and the other latch survives
//!   (none is lost);
//! * the H-int counter never leaves its 8-bit range, fires on an active line
//!   exactly when it has reached 0, and starts every frame at its reload value;
//! * counting down from the reload value reaches line `reload` with 0, so the
//!   first interrupt of a frame is on the programmed line.
//!
//! Keep the two in step: change these specs first, then the runtime code.
//!
//! Run with: `verus verus/vdp_interrupt.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub open spec fn vint_driven(reg1: u8, vint: bool) -> bool {
    vint && reg1 & 0x20u8 != 0
}

pub open spec fn hint_driven(reg0: u8, hint: bool) -> bool {
    hint && reg0 & 0x10u8 != 0
}

pub open spec fn level(reg0: u8, reg1: u8, hint: bool, vint: bool) -> u8 {
    if vint_driven(reg1, vint) {
        6
    } else if hint_driven(reg0, hint) {
        4
    } else {
        0
    }
}

pub fn irq_level(reg0: u8, reg1: u8, hint_pending: bool, vint_pending: bool) -> (r: u8)
    ensures
        r == level(reg0, reg1, hint_pending, vint_pending),
        r != 0 <==> (vint_driven(reg1, vint_pending) || hint_driven(reg0, hint_pending)),
{
    if vint_pending && reg1 & 0x20 != 0 {
        6
    } else if hint_pending && reg0 & 0x10 != 0 {
        4
    } else {
        0
    }
}

pub open spec fn acked(reg1: u8, hint: bool, vint: bool) -> (bool, bool) {
    if vint_driven(reg1, vint) {
        (hint, false)
    } else {
        (false, vint)
    }
}

pub fn acknowledge(reg1: u8, hint_pending: bool, vint_pending: bool) -> (r: (bool, bool))
    ensures
        r == acked(reg1, hint_pending, vint_pending),
{
    if vint_pending && reg1 & 0x20 != 0 {
        (hint_pending, false)
    } else {
        (false, vint_pending)
    }
}

/// Acknowledging a driven interrupt clears it, keeps the other latch, and
/// lowers the level.
pub proof fn lemma_ack_is_exact(reg0: u8, reg1: u8, hint: bool, vint: bool)
    requires
        level(reg0, reg1, hint, vint) != 0,
    ensures
        ({
            let (h, v) = acked(reg1, hint, vint);
            &&& level(reg0, reg1, hint, vint) == 6 ==> !v && h == hint
            &&& level(reg0, reg1, hint, vint) == 4 ==> !h && v == vint
            &&& level(reg0, reg1, h, v) < level(reg0, reg1, hint, vint)
        }),
{
}

pub open spec fn clock(counter: u8, reload: u8, line: u16, active: u16, total: u16) -> (u8, bool) {
    if line < active {
        if counter == 0 {
            (reload, true)
        } else {
            ((counter - 1) as u8, false)
        }
    } else if line + 1 >= total {
        (reload, false)
    } else {
        (counter, line == active && counter == 0)
    }
}

pub fn clock_hint_counter(
    counter: u8,
    reload: u8,
    line: u16,
    active_lines: u16,
    total_lines: u16,
) -> (r: (u8, bool))
    requires
        active_lines < total_lines,
        line < total_lines,
    ensures
        r == clock(counter, reload, line, active_lines, total_lines),
        // Fires only with an expired counter, on lines 0 to `active_lines`.
        r.1 ==> counter == 0 && line <= active_lines,
        line < active_lines ==> r.1 == (counter == 0),
        // The last line always re-arms the counter for the next frame.
        line + 1 == total_lines ==> r.0 == reload,
{
    if line < active_lines {
        if counter == 0 {
            (reload, true)
        } else {
            (counter - 1, false)
        }
    } else if line + 1 >= total_lines {
        (reload, false)
    } else {
        (counter, line == active_lines && counter == 0)
    }
}

/// The counter's value when line `line` of a frame begins.
pub open spec fn counter_at(reload: u8, line: nat, active: u16, total: u16) -> u8
    decreases line,
{
    if line == 0 {
        reload
    } else {
        clock(
            counter_at(reload, (line - 1) as nat, active, total),
            reload,
            (line - 1) as u16,
            active,
            total,
        ).0
    }
}

/// Up to line `reload` the counter just counts down, so it first reads 0 (and
/// fires) on exactly that line.
pub proof fn lemma_first_interrupt_line(reload: u8, line: nat, active: u16, total: u16)
    requires
        line <= reload,
        line <= active,
        active < total,
    ensures
        counter_at(reload, line, active, total) == reload - line,
        line < active ==> clock(
            counter_at(reload, line, active, total),
            reload,
            line as u16,
            active,
            total,
        ).1 == (line == reload as nat),
    decreases line,
{
    if line > 0 {
        lemma_first_interrupt_line(reload, (line - 1) as nat, active, total);
    }
}

fn main() {
}

} // verus!
