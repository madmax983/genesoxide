//! 68000 open-bus ("floating bus") reads.
//!
//! # Hardware model
//!
//! When the 68000 reads an address that no device decodes, nothing drives the
//! data bus. The lines keep the last value driven onto them, which on the
//! Genesis is the instruction word the 68000 most recently prefetched: the
//! word at the program counter after the current instruction's opcode and
//! extension words. Registers that drive only some data lines behave the same
//! way on the lines they leave alone. The Z80 BUSACK register at `0xA11100`
//! drives only D8 (bit 0 of the even byte), so its other bits read as open
//! bus. *Time Killers* depends on this.
//!
//! This matches Genesis Plus GX (`m68k_read_bus_8/16` and the BUSACK read
//! in `ctrl_io_read_byte/word`), which samples the word at the 68000's
//! current PC when the read happens.
//!
//! # Model in the core
//!
//! [`OpenBus`] holds the floating 16-bit word. The core computes it from the
//! instruction stream (see `GenesisCore`'s `CoreBus::open_bus`) only when a
//! read falls on an undriven address, so tracking it costs nothing on mapped
//! accesses. The functions here are pure, so `verus/open_bus.rs` mirrors them
//! and proves their contracts; the tests below check the same properties
//! against this code.

/// The value floating on the 68000 data bus: the last prefetched word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct OpenBus(u16);

impl OpenBus {
    /// Wraps the floating bus word.
    #[must_use]
    pub const fn new(word: u16) -> Self {
        Self(word)
    }

    /// Open-bus value of a word read.
    #[must_use]
    pub const fn word(self) -> u16 {
        self.0
    }

    /// Open-bus value of a byte read at `addr`: the high byte (D15-D8) at an
    /// even address, the low byte (D7-D0) at an odd one.
    #[must_use]
    pub const fn byte(self, addr: u32) -> u8 {
        if addr & 1 == 0 {
            (self.0 >> 8) as u8
        } else {
            self.0 as u8
        }
    }

    /// Byte read of the Z80 BUSACK register (`0xA11100`/`0xA11101`).
    ///
    /// The even byte carries the BUSREQ status in bit 0 (`status & 1`: `0` =
    /// bus granted to the 68000, `1` = the Z80 still owns it) and open bus in
    /// bits 7-1. Nothing drives the odd byte, so it is entirely open bus.
    #[must_use]
    pub const fn busack_byte(self, addr: u32, status: u8) -> u8 {
        let open = self.byte(addr);
        if addr & 1 == 0 {
            (open & 0xFE) | (status & 0x01)
        } else {
            open
        }
    }

    /// Word read of the Z80 BUSACK register: the status in bit 8, open bus in
    /// every other bit.
    #[must_use]
    pub const fn busack_word(self, status: u8) -> u16 {
        (self.0 & 0xFEFF) | (((status & 0x01) as u16) << 8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn byte_lanes_follow_address_parity() {
        let bus = OpenBus::new(0x4E71);
        assert_eq!(bus.byte(0x80_0000), 0x4E);
        assert_eq!(bus.byte(0x80_0001), 0x71);
        assert_eq!(bus.word(), 0x4E71);
    }

    #[test]
    fn busack_even_byte_merges_status_into_bit_0() {
        // Regression for F26: the BUSACK register used to read 0x00/0x01 with
        // the unused bits forced to 0.
        let bus = OpenBus::new(0x6000);
        assert_eq!(bus.busack_byte(0xA1_1100, 0), 0x60);
        assert_eq!(bus.busack_byte(0xA1_1100, 1), 0x61);
        let bus = OpenBus::new(0xFFFF);
        assert_eq!(bus.busack_byte(0xA1_1100, 0), 0xFE);
        assert_eq!(bus.busack_byte(0xA1_1100, 1), 0xFF);
    }

    #[test]
    fn busack_odd_byte_is_pure_open_bus() {
        let bus = OpenBus::new(0x12A4);
        assert_eq!(bus.busack_byte(0xA1_1101, 0), 0xA4);
        assert_eq!(bus.busack_byte(0xA1_1101, 1), 0xA4);
    }

    #[test]
    fn busack_word_puts_status_in_bit_8() {
        assert_eq!(OpenBus::new(0x0000).busack_word(1), 0x0100);
        assert_eq!(OpenBus::new(0xFFFF).busack_word(0), 0xFEFF);
        assert_eq!(OpenBus::new(0x4E75).busack_word(1), 0x4F75);
        // Only bit 0 of the status is meaningful.
        assert_eq!(OpenBus::new(0x0000).busack_word(0xFE), 0x0000);
    }

    proptest! {
        /// A byte read sees exactly one lane of the floating word.
        #[test]
        fn byte_is_a_lane_of_word(word: u16, addr: u32) {
            let bus = OpenBus::new(word);
            let [hi, lo] = word.to_be_bytes();
            prop_assert_eq!(bus.byte(addr), if addr & 1 == 0 { hi } else { lo });
        }

        /// BUSACK bit 0 (byte) / bit 8 (word) is the status; every other bit
        /// is open bus.
        #[test]
        fn busack_only_drives_the_status_line(word: u16, status: u8) {
            let bus = OpenBus::new(word);
            let w = bus.busack_word(status);
            prop_assert_eq!(w & 0x0100, u16::from(status & 1) << 8);
            prop_assert_eq!(w & !0x0100, word & !0x0100);

            let even = bus.busack_byte(0xA1_1100, status);
            prop_assert_eq!(even & 1, status & 1);
            prop_assert_eq!(even & 0xFE, bus.byte(0xA1_1100) & 0xFE);
            prop_assert_eq!(bus.busack_byte(0xA1_1101, status), bus.byte(0xA1_1101));
        }

        /// Byte reads of the BUSACK register agree with the word read, lane
        /// for lane.
        #[test]
        fn busack_byte_and_word_agree(word: u16, status: u8) {
            let bus = OpenBus::new(word);
            let [hi, lo] = bus.busack_word(status).to_be_bytes();
            prop_assert_eq!(bus.busack_byte(0xA1_1100, status), hi);
            prop_assert_eq!(bus.busack_byte(0xA1_1101, status), lo);
        }
    }
}
