//! Where the beam is inside a scanline: the H counter, the H-blank flag, the
//! pixel a write lands on, and the write FIFO's access slots.
//!
//! # Line layout
//!
//! Every position here is a master-clock offset into a scanline of
//! [`LINE_TICKS`] ticks. A line starts where the hardware increments the V
//! counter and raises the H interrupt: at the *end* of the previous line's
//! active display. So horizontal blanking comes first and the picture last:
//!
//! ```text
//! 0          228/280            860/872                              3420
//! | border   | H-blank flag set | active display (256 or 320 pixels)   |
//! ```
//!
//! That is why an H-interrupt handler has about 120 CPU cycles to change the
//! line that is about to be drawn, and why the H counter reads 0xA5 (H40) or
//! 0x85 (H32), not 0, at offset 0.
//!
//! All values follow Genesis Plus GX (`core/vdp_ctrl.c`, `core/hvc.h`), which
//! took them from measurements on hardware. See
//! `docs/adr/0021-vdp-line-model.md`. The Verus proof of these functions is
//! `verus/vdp_timing.rs`. Keep the two in step: change the specs there first,
//! then this code.

use crate::timing::MASTER_TICKS_PER_LINE_H40;

/// Master ticks in one scanline, in H32 and H40 alike.
pub const LINE_TICKS: i32 = MASTER_TICKS_PER_LINE_H40 as i32;

/// The last offset at which a write still changes the whole line: the picture
/// has not started yet.
pub const LAST_BLANK_TICK: i32 = 860;

/// Offset after which re-enabling the display inside H-blank leaves the VDP
/// too little time to fetch a full line of sprites.
pub const LATE_SPRITE_FETCH_TICK: i32 = 360;

/// External access slots of one active H32 line, in ticks.
const SLOTS_H32: [i32; 16] = [
    230, 510, 810, 970, 1130, 1450, 1610, 1770, 2090, 2250, 2410, 2730, 2890, 3050, 3350, 3370,
];

/// External access slots of one active H40 line, in ticks.
const SLOTS_H40: [i32; 18] = [
    352, 820, 948, 1076, 1332, 1460, 1588, 1844, 1972, 2100, 2356, 2484, 2612, 2868, 2996, 3124,
    3364, 3380,
];

/// H40 H-counter steps as `(ticks per step, steps)` runs from offset 0. The
/// dot clock slows down around the sync pulse, so the steps are uneven.
const H40_STEPS: [(i32, i32); 13] = [
    (16, 17),
    (8, 2),
    (16, 1),
    (17, 1),
    (20, 3),
    (18, 1),
    (20, 3),
    (19, 2),
    (20, 3),
    (18, 1),
    (20, 3),
    (17, 1),
    (16, 173),
];

/// Number of H-counter steps from offset 0 to `offset` in H40.
const fn h40_step(offset: i32) -> i32 {
    let mut left = offset;
    let mut step = 0;
    let mut i = 0;
    while i < H40_STEPS.len() {
        let (ticks, count) = H40_STEPS[i];
        if left < ticks * count {
            return step + left / ticks;
        }
        left -= ticks * count;
        step += count;
        i += 1;
    }
    step - 1
}

/// The H counter at `offset` ticks into a line. Offsets outside the line read
/// its first or last value.
///
/// H40 counts `0xA5..=0xB6`, `0xE4..=0xFF`, `0x00..=0xA4`; H32 counts
/// `0x85..=0x93`, `0xE9..=0xFF`, `0x00..=0x84`.
#[must_use]
pub const fn h_counter(offset: i32, h40: bool) -> u8 {
    let offset = if offset < 0 {
        0
    } else if offset >= LINE_TICKS {
        LINE_TICKS - 1
    } else {
        offset
    };
    let (step, first, jump_from, jump_to) = if h40 {
        (h40_step(offset), 0xA5, 0xB6, 0xE4)
    } else {
        (offset / 20, 0x85, 0x93, 0xE9)
    };
    let count = first + step;
    let count = if count > jump_from {
        count - jump_from - 1 + jump_to
    } else {
        count
    };
    (count & 0xFF) as u8
}

/// The H-blank status flag at `offset` ticks into a line.
#[must_use]
pub const fn in_hblank(offset: i32, h40: bool) -> bool {
    if h40 {
        228 <= offset && offset < 872
    } else {
        280 <= offset && offset < 860
    }
}

/// The first pixel a VDP change at `offset` ticks into a line can affect: 0
/// up to [`LAST_BLANK_TICK`], then the beam position, and `width` once the
/// picture is finished.
#[must_use]
pub const fn beam_x(offset: i32, h40: bool, width: u16) -> u16 {
    if offset <= LAST_BLANK_TICK {
        return 0;
    }
    let ticks_per_dot = if h40 { 8 } else { 10 };
    let x = (offset - LAST_BLANK_TICK) / ticks_per_dot + 16;
    if x < width as i32 { x as u16 } else { width }
}

/// The offset at which the FIFO writes out an entry that reaches its head at
/// `start`: the first access slot after `start`, or the second for a VRAM
/// word, which takes two byte-wide accesses.
///
/// Offsets may be negative (an earlier line) or past the line's end.
#[must_use]
pub const fn fifo_slot(start: i32, h40: bool, two_accesses: bool) -> i32 {
    let slots: &[i32] = if h40 { &SLOTS_H40 } else { &SLOTS_H32 };
    let mut line = start.div_euclid(LINE_TICKS) * LINE_TICKS;
    let mut i = 0;
    while i < slots.len() && slots[i] <= start - line {
        i += 1;
    }
    if two_accesses {
        i += 1;
    }
    if i >= slots.len() {
        i -= slots.len();
        line += LINE_TICKS;
    }
    line + slots[i]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::*;
    use proptest::prelude::*;

    #[test]
    fn h40_steps_fill_the_line() {
        let ticks: i32 = H40_STEPS.iter().map(|(t, n)| t * n).sum();
        let steps: i32 = H40_STEPS.iter().map(|(_, n)| n).sum();
        assert_eq!(ticks, LINE_TICKS);
        assert_eq!(steps, 211);
    }

    /// Every value of the counter, in order, with the documented jump.
    #[test]
    fn h_counter_visits_each_value_once_in_order() {
        for (h40, first, jump_from, jump_to, len) in [
            (true, 0xA5u8, 0xB6, 0xE4, 211),
            (false, 0x85, 0x93, 0xE9, 171),
        ] {
            let mut seen: Vec<u8> = (0..LINE_TICKS).map(|t| h_counter(t, h40)).collect();
            seen.dedup();
            assert_eq!(seen.len(), len);
            assert_eq!(seen[0], first);
            assert_eq!(*seen.last().unwrap(), first - 1);
            for pair in seen.windows(2) {
                let want = if pair[0] == jump_from {
                    jump_to
                } else {
                    pair[0].wrapping_add(1)
                };
                assert_eq!(pair[1], want);
            }
        }
    }

    /// Spot values read from GPGX's `cycle2hc40` / `cycle2hc32` tables.
    #[test]
    fn h_counter_matches_measured_offsets() {
        for (t, want) in [
            (0, 0xA5),
            (272, 0xB6),
            (280, 0xE4),
            (3404, 0xA4),
            (3419, 0xA4),
        ] {
            assert_eq!(h_counter(t, true), want, "H40 offset {t}");
        }
        for (t, want) in [(0, 0x85), (280, 0x93), (300, 0xE9), (3400, 0x84)] {
            assert_eq!(h_counter(t, false), want, "H32 offset {t}");
        }
        assert_eq!(h_counter(-5, true), 0xA5);
        assert_eq!(h_counter(LINE_TICKS + 9, true), 0xA4);
    }

    #[test]
    fn hblank_flag_edges() {
        for (t, on) in [(227, false), (228, true), (871, true), (872, false)] {
            assert_eq!(in_hblank(t, true), on, "H40 offset {t}");
        }
        for (t, on) in [(279, false), (280, true), (859, true), (860, false)] {
            assert_eq!(in_hblank(t, false), on, "H32 offset {t}");
        }
    }

    #[test]
    fn beam_reaches_the_right_edge_before_the_line_ends() {
        assert_eq!(beam_x(860, true, 320), 0);
        assert_eq!(beam_x(868, true, 320), 17);
        assert_eq!(beam_x(LINE_TICKS - 1, true, 320), 320);
        assert_eq!(beam_x(LINE_TICKS - 1, false, 256), 256);
    }

    #[test]
    fn a_vram_word_takes_two_slots() {
        assert_eq!(fifo_slot(0, true, false), 352);
        assert_eq!(fifo_slot(0, true, true), 820);
        assert_eq!(fifo_slot(352, true, false), 820);
        assert_eq!(fifo_slot(3364, true, true), LINE_TICKS + 352);
        assert_eq!(fifo_slot(3380, false, false), LINE_TICKS + 230);
    }

    proptest! {
        #[test]
        fn beam_is_monotonic(a in 0..LINE_TICKS, b in 0..LINE_TICKS, h40: bool) {
            let width = if h40 { 320 } else { 256 };
            let (a, b) = (a.min(b), a.max(b));
            prop_assert!(beam_x(a, h40, width) <= beam_x(b, h40, width));
            prop_assert!(beam_x(b, h40, width) <= width);
        }

        /// A slot is always later than its start, within a line, and shifting
        /// the origin by a line shifts the slot by a line.
        #[test]
        fn slots_advance_and_repeat_each_line(
            start in -20_000..20_000i32, h40: bool, two: bool,
        ) {
            let slot = fifo_slot(start, h40, two);
            prop_assert!(slot > start && slot <= start + LINE_TICKS);
            prop_assert_eq!(fifo_slot(start + LINE_TICKS, h40, two), slot + LINE_TICKS);
        }
    }
}
