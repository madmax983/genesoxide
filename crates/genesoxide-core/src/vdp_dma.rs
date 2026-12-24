//! VDP DMA engine arithmetic: transfer length, 68000 source stepping, the
//! source registers left behind, and the VRAM byte a fill or copy touches.
//!
//! # Hardware model
//!
//! Registers 0x13/0x14 hold the DMA length and 0x15-0x17 the source. All of
//! this follows Genesis Plus GX (`core/vdp_ctrl.c`):
//!
//! * The length counter is pre-decrementing, so a length of 0 moves 0x10000
//!   units (words for a 68000 transfer, bytes for a fill or copy), not none.
//! * A 68000 transfer reads words from the byte address
//!   `reg17[6:0] << 17 | reg16 << 9 | reg15 << 1`. The source advances by 2
//!   inside the 128 KB window register 0x17 selects: it wraps at the window's
//!   end and never carries into register 0x17 (`vdp_dma_68k_*`).
//! * When the DMA ends, registers 0x15/0x16 hold the start word address plus
//!   the length register value, modulo 0x10000. This is true for every DMA
//!   type, a fill included; register 0x17 is never written. The length
//!   registers end at 0 (`vdp_dma_update`).
//! * A fill or copy addresses VRAM one byte at a time, and hits the *other*
//!   byte of the word: `WRITE_BYTE(vram, addr ^ 1, ...)` in GPGX's byte order,
//!   which is index `addr ^ 1` of this emulator's big-endian VRAM. A copy also
//!   reads its source at `source ^ 1` (`vdp_dma_fill`, `vdp_dma_copy`).
//!
//! * Transfers run at the rate of the external access slots
//!   ([`slots_per_line`]) and are split at the end of each line
//!   ([`line_part`], `vdp_dma_update`).
//!
//! The Verus proof of these functions is `verus/vdp_dma.rs`. It shows, among
//! other things, that the source registers written at the end are exactly
//! where the stepped source stopped. Keep the two in step: change the specs
//! there first, then this code.

use crate::vdp_timing::LINE_TICKS;

/// Units a DMA moves for length registers 0x13 (low) and 0x14 (high).
///
/// The hardware counter is pre-decrementing, so 0 means 0x10000.
#[must_use]
pub const fn length(reg13: u8, reg14: u8) -> u32 {
    let raw = (reg13 as u32) | ((reg14 as u32) << 8);
    if raw == 0 { 0x1_0000 } else { raw }
}

/// 68000 byte address of the first word of a 68000-to-VDP transfer.
#[must_use]
pub const fn source_68k(reg15: u8, reg16: u8, reg17: u8) -> u32 {
    (((reg17 & 0x7F) as u32) << 17) | ((reg16 as u32) << 9) | ((reg15 as u32) << 1)
}

/// The 68000 source address after one word: +2, wrapping inside the 128 KB
/// window that register 0x17 selects.
#[must_use]
pub const fn next_source_68k(source: u32, reg17: u8) -> u32 {
    (((reg17 & 0x7F) as u32) << 17) | (((source & 0x1_FFFF) + 2) & 0x1_FFFF)
}

/// Registers 0x15/0x16 at the end of any DMA: the start word address plus
/// the length register value, modulo 0x10000.
#[must_use]
pub const fn source_regs_after(reg15: u8, reg16: u8, reg13: u8, reg14: u8) -> (u8, u8) {
    let start = (reg15 as u32) | ((reg16 as u32) << 8);
    let raw = (reg13 as u32) | ((reg14 as u32) << 8);
    let end = (start + raw) & 0xFFFF;
    ((end & 0xFF) as u8, (end >> 8) as u8)
}

/// VRAM index a fill or copy reads or writes for VRAM address `addr`: the
/// other byte of the same word.
#[must_use]
pub const fn vram_byte(addr: u16) -> usize {
    (addr ^ 1) as usize
}

/// What a transfer uses its external access slots for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotUse {
    /// 68000 bus to VRAM: two slots per word (VRAM is a byte wide).
    MemoryToVram,
    /// 68000 bus to CRAM or VSRAM: one slot per word.
    MemoryToColorOrScroll,
    /// VRAM fill: one slot per byte.
    Fill,
    /// VRAM copy: a read and a write slot per byte.
    Copy,
}

/// Units a transfer moves per scanline: words from the 68000 bus, bytes for a
/// fill or copy. `blank` is vertical blanking or a disabled display.
#[must_use]
pub const fn slots_per_line(h40: bool, blank: bool, access: SlotUse) -> i32 {
    let slots = match (h40, blank) {
        (false, false) => 16,
        (true, false) => 18,
        (false, true) => 166,
        (true, true) => 204,
    };
    match access {
        SlotUse::MemoryToVram | SlotUse::Copy => slots / 2,
        // One more slot is lost next to each refresh slot.
        SlotUse::MemoryToColorOrScroll if blank => {
            if h40 {
                198
            } else {
                161
            }
        }
        SlotUse::MemoryToColorOrScroll | SlotUse::Fill => slots,
    }
}

/// The part of a transfer that fits in the rest of a line: its units, and the
/// master ticks it takes.
///
/// `remaining` units are left, `ticks` is the rest of the line, and `slots` the
/// units per whole line. A transfer that does not end in this line takes all
/// of `ticks`.
#[must_use]
pub const fn line_part(remaining: u32, ticks: i32, slots: i32) -> (u32, i32) {
    if ticks <= 0 {
        return (0, 0);
    }
    let fits = (ticks * slots / LINE_TICKS) as u32;
    if remaining < fits {
        (remaining, remaining as i32 * LINE_TICKS / slots)
    } else {
        (fits, ticks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn zero_length_means_64k() {
        assert_eq!(length(0, 0), 0x1_0000);
        assert_eq!(length(1, 0), 1);
        assert_eq!(length(0xFF, 0xFF), 0xFFFF);
        assert_eq!(length(0x00, 0x01), 0x100);
    }

    #[test]
    fn source_wraps_inside_its_128k_window() {
        // Last word of the window 0x020000-0x03FFFF wraps to its start.
        let last = source_68k(0xFF, 0xFF, 0x01);
        assert_eq!(last, 0x03_FFFE);
        assert_eq!(next_source_68k(last, 0x01), 0x02_0000);
        // Bit 7 of register 0x17 is the DMA mode, not an address bit.
        assert_eq!(source_68k(0, 0, 0xFF), 0x7F << 17);
    }

    #[test]
    fn slot_rates() {
        use SlotUse::{Copy, Fill, MemoryToColorOrScroll as Color, MemoryToVram as Vram};
        let rates = |h40, blank| [Vram, Color, Fill, Copy].map(|a| slots_per_line(h40, blank, a));
        assert_eq!(rates(false, false), [8, 16, 16, 8]);
        assert_eq!(rates(true, false), [9, 18, 18, 9]);
        assert_eq!(rates(false, true), [83, 161, 166, 83]);
        assert_eq!(rates(true, true), [102, 198, 204, 102]);
    }

    #[test]
    fn fill_and_copy_hit_the_other_byte() {
        assert_eq!(vram_byte(0x0000), 0x0001);
        assert_eq!(vram_byte(0x0001), 0x0000);
        assert_eq!(vram_byte(0xFFFF), 0xFFFE);
    }

    proptest! {
        #[test]
        fn length_is_raw_or_64k(lo: u8, hi: u8) {
            let raw = u32::from(lo) | (u32::from(hi) << 8);
            let n = length(lo, hi);
            prop_assert!((1..=0x1_0000).contains(&n));
            prop_assert_eq!(n & 0xFFFF, raw);
        }

        /// Stepping the source `length` words lands on the word the source
        /// registers report afterwards, and never leaves the window.
        #[test]
        fn end_registers_match_the_stepped_source(
            r15: u8, r16: u8, r17: u8, r13: u8, r14: u8,
        ) {
            let mut source = source_68k(r15, r16, r17);
            for _ in 0..length(r13, r14) {
                source = next_source_68k(source, r17);
                prop_assert_eq!(source >> 17, u32::from(r17 & 0x7F));
                prop_assert_eq!(source & 1, 0);
            }
            let (e15, e16) = source_regs_after(r15, r16, r13, r14);
            prop_assert_eq!(source, source_68k(e15, e16, r17));
        }

        /// A transfer run line by line moves every unit, a full line at a time
        /// after the first part, and only its last part ends early.
        #[test]
        fn parts_add_up_to_the_transfer(
            total in 1u32..=0x1_0000,
            start in 0..LINE_TICKS,
            h40: bool,
            blank: bool,
            access in prop_oneof![
                Just(SlotUse::MemoryToVram), Just(SlotUse::MemoryToColorOrScroll),
                Just(SlotUse::Fill), Just(SlotUse::Copy),
            ],
        ) {
            let slots = slots_per_line(h40, blank, access);
            let mut remaining = total;
            let mut at = start;
            while remaining > 0 {
                let (units, ticks) = line_part(remaining, LINE_TICKS - at, slots);
                prop_assert!(units <= remaining);
                prop_assert!(ticks <= LINE_TICKS - at);
                remaining -= units;
                if remaining > 0 {
                    prop_assert_eq!(ticks, LINE_TICKS - at);
                    prop_assert!(at > 0 || units == slots as u32);
                }
                at = 0;
            }
        }

        #[test]
        fn other_byte_is_an_involution_in_the_same_word(addr: u16) {
            let other = vram_byte(addr);
            prop_assert!(other < 0x1_0000);
            prop_assert_eq!(other >> 1, usize::from(addr >> 1));
            prop_assert_eq!(vram_byte(other as u16), usize::from(addr));
        }
    }
}
