//! VDP interrupt logic: which level the 68000 sees, what an acknowledge
//! clears, and when the horizontal-interrupt counter fires.
//!
//! # Hardware model
//!
//! The VDP latches a vertical interrupt once per frame and a horizontal
//! interrupt each time its line counter expires. Both latches are set whether
//! or not the interrupt is enabled; the enable bits (register 0 bit 4,
//! register 1 bit 5) only gate the level driven onto the 68000's IPL lines.
//! A game that enables an interrupt after the event therefore still takes it.
//! A latch is cleared only by the 68000 acknowledging it, never by disabling
//! it or by a masked frame going by.
//!
//! This follows Genesis Plus GX (`vdp_68k_irq_ack`, `vdp_reg_w` and
//! `system_frame_gen`). The functions are pure so `verus/vdp_interrupt.rs` can
//! mirror them and prove their contracts.

/// IPL level of the horizontal interrupt.
pub const HINT_LEVEL: u8 = 4;
/// IPL level of the vertical interrupt.
pub const VINT_LEVEL: u8 = 6;

/// Master ticks from the start of the first blanking line to the vertical
/// interrupt, in H40.
///
/// The V-blank status flag is already set by then, and games (Dracula, `OutRunners`, VR Troopers) depend on seeing it first.
pub const VINT_DELAY_H40: u64 = 788;
/// [`VINT_DELAY_H40`] for H32.
pub const VINT_DELAY_H32: u64 = 770;

/// The interrupt level the VDP drives onto the 68000's IPL lines.
///
/// `reg0` and `reg1` are the VDP mode registers holding the enable bits. The
/// vertical interrupt outranks the horizontal one.
#[must_use]
pub const fn irq_level(reg0: u8, reg1: u8, hint_pending: bool, vint_pending: bool) -> u8 {
    if vint_pending && reg1 & 0x20 != 0 {
        VINT_LEVEL
    } else if hint_pending && reg0 & 0x10 != 0 {
        HINT_LEVEL
    } else {
        0
    }
}

/// The `(hint_pending, vint_pending)` latches after the 68000 acknowledges an
/// interrupt: the enabled vertical one if it is pending, else the horizontal.
#[must_use]
pub const fn acknowledge(reg1: u8, hint_pending: bool, vint_pending: bool) -> (bool, bool) {
    if vint_pending && reg1 & 0x20 != 0 {
        (hint_pending, false)
    } else {
        (false, vint_pending)
    }
}

/// One line of the horizontal-interrupt counter: the new counter value and
/// whether an interrupt is latched.
///
/// The counter is reloaded from register 0x0A (`reload`) on the frame's last
/// line and whenever it expires. It counts down on active lines only; the
/// first blanking line can still fire if the last active line left it at 0.
/// So the first interrupt of a frame belongs to line `reload`, and later ones
/// follow every `reload + 1` lines.
#[must_use]
pub const fn clock_hint_counter(
    counter: u8,
    reload: u8,
    line: u16,
    active_lines: u16,
    total_lines: u16,
) -> (u8, bool) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Lines on which the counter fires in one frame.
    fn firing_lines(reload: u8, active: u16, total: u16) -> Vec<u16> {
        let mut counter = reload;
        let mut fired = Vec::new();
        for line in 0..total {
            let (next, fire) = clock_hint_counter(counter, reload, line, active, total);
            counter = next;
            if fire {
                fired.push(line);
            }
        }
        assert_eq!(counter, reload, "the last line re-arms the counter");
        fired
    }

    #[test]
    fn first_interrupt_is_on_the_programmed_line() {
        assert_eq!(firing_lines(100, 224, 262), [100, 201]);
        assert_eq!(firing_lines(223, 224, 262), [223]);
        assert_eq!(firing_lines(255, 224, 262), [] as [u16; 0]);
        // Every line, including the first blanking one.
        assert_eq!(firing_lines(0, 224, 262), (0..=224).collect::<Vec<_>>());
    }

    #[test]
    fn disabled_interrupts_stay_latched() {
        assert_eq!(irq_level(0, 0, true, true), 0);
        assert_eq!(irq_level(0x10, 0, true, true), 4);
        assert_eq!(irq_level(0x10, 0x20, true, true), 6);
        // Taking the V-int leaves the H-int to follow it.
        assert_eq!(acknowledge(0x20, true, true), (true, false));
        // With the V-int disabled the acknowledge is the H-int's.
        assert_eq!(acknowledge(0, true, true), (false, true));
    }

    proptest! {
        #[test]
        fn firing_lines_are_periodic(reload: u8, v30: bool) {
            let (active, total) = if v30 { (240, 313) } else { (224, 262) };
            let period = u16::from(reload) + 1;
            let want: Vec<u16> = (0..=active).filter(|l| (l + 1) % period == 0).collect();
            prop_assert_eq!(firing_lines(reload, active, total), want);
        }

        #[test]
        fn acknowledge_clears_exactly_the_driven_interrupt(
            reg0: u8, reg1: u8, hint: bool, vint: bool,
        ) {
            let level = irq_level(reg0, reg1, hint, vint);
            prop_assume!(level != 0);
            let (h, v) = acknowledge(reg1, hint, vint);
            prop_assert_eq!(h, hint && level != HINT_LEVEL);
            prop_assert_eq!(v, vint && level != VINT_LEVEL);
            prop_assert!(irq_level(reg0, reg1, h, v) < level);
        }
    }
}
