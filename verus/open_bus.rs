//! Verus specification and proof of 68000 open-bus reads.
//!
//! This file mirrors `crates/genesoxide-core/src/open_bus.rs` (same type, same
//! code) so its executable functions are checked against the specs below. It
//! proves, for every floating bus word, address and BUSREQ status:
//!
//! * a byte read sees exactly one lane of the floating word, chosen by address
//!   parity;
//! * the BUSACK register drives only its status line (bit 0 of the even byte,
//!   bit 8 of the word); every other bit is open bus;
//! * BUSACK byte reads agree lane for lane with the BUSACK word read.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/open_bus.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

/// High byte (D15-D8) of a bus word.
pub open spec fn hi(w: u16) -> u8 {
    (w >> 8u16) as u8
}

/// Low byte (D7-D0) of a bus word.
pub open spec fn lo(w: u16) -> u8 {
    w as u8
}

/// The value floating on the 68000 data bus: the last prefetched word.
pub struct OpenBus(pub u16);

impl OpenBus {
    pub fn new(word: u16) -> (r: Self)
        ensures
            r.0 == word,
    {
        Self(word)
    }

    pub fn word(self) -> (r: u16)
        ensures
            r == self.0,
    {
        self.0
    }

    pub fn byte(self, addr: u32) -> (r: u8)
        ensures
            addr & 1 == 0 ==> r == hi(self.0),
            addr & 1 != 0 ==> r == lo(self.0),
    {
        if addr & 1 == 0 {
            (self.0 >> 8) as u8
        } else {
            self.0 as u8
        }
    }

    pub fn busack_byte(self, addr: u32, status: u8) -> (r: u8)
        ensures
            // Even byte: status in bit 0, open bus in bits 7-1.
            addr & 1 == 0 ==> r & 1 == status & 1 && r & 0xFE == hi(self.0) & 0xFE,
            // Odd byte: nothing drives it.
            addr & 1 != 0 ==> r == lo(self.0),
    {
        let open = self.byte(addr);
        if addr & 1 == 0 {
            let r = (open & 0xFE) | (status & 0x01);
            assert(r & 1 == status & 1 && r & 0xFE == open & 0xFE) by (bit_vector)
                requires
                    r == (open & 0xFE) | (status & 0x01),
            ;
            r
        } else {
            open
        }
    }

    pub fn busack_word(self, status: u8) -> (r: u16)
        ensures
            (r & 0x0100 != 0) == (status & 1 == 1),
            r & 0xFEFF == self.0 & 0xFEFF,
    {
        assert(status & 1 == 0 || status & 1 == 1) by (bit_vector);
        let s = (status & 0x01) as u16;
        let w = self.0;
        let r = (w & 0xFEFF) | (s << 8);
        assert((r & 0x0100 != 0) == (s == 1) && r & 0xFEFF == w & 0xFEFF) by (bit_vector)
            requires
                r == (w & 0xFEFF) | (s << 8),
                s <= 1,
        ;
        r
    }
}

/// BUSACK byte reads agree, lane for lane, with the BUSACK word read.
pub proof fn lemma_busack_lanes_agree(w: u16, s: u8)
    ensures
        ((((w >> 8u16) as u8) & 0xFE) | (s & 1)) == ((((w & 0xFEFF) | (((s & 1) as u16) << 8u16))
            >> 8u16) as u8),
        (w as u8) == (((w & 0xFEFF) | (((s & 1) as u16) << 8u16)) as u8),
{
    assert(((((w >> 8u16) as u8) & 0xFE) | (s & 1)) == ((((w & 0xFEFF) | (((s & 1) as u16)
        << 8u16)) >> 8u16) as u8)) by (bit_vector);
    assert((w as u8) == (((w & 0xFEFF) | (((s & 1) as u16) << 8u16)) as u8)) by (bit_vector);
}

/// A byte read sees one lane of the word and the two lanes rebuild it.
pub proof fn lemma_lanes_rebuild_word(w: u16)
    ensures
        ((hi(w) as u16) << 8u16) | (lo(w) as u16) == w,
{
    assert(((((w >> 8u16) as u8) as u16) << 8u16) | ((w as u8) as u16) == w) by (bit_vector);
}

fn main() {
}

} // verus!
