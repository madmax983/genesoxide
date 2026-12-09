//! Verus specification and proof of the VDP control-port command parser.
//!
//! This file mirrors `crates/genesoxide-core/src/vdp_command.rs` (same type,
//! same code) so its executable functions are checked against the specs
//! below. It proves, for every latch state and every control word:
//!
//! * the latch invariants hold in every reachable state: the code register
//!   fits CD5-CD0, the latch holds only A15-A14, and while a command is
//!   pending the address's A15-A14 equal the latch and CD1-CD0 are not `10`;
//! * a word written while idle updates CD1-CD0 and A13-A0 at once (A15-A14
//!   come from the latch); it is a register write (pending stays clear) iff
//!   its top bits are `10`, otherwise it sets the pending flag;
//! * a word written while pending is always a second word, whatever its
//!   shape: it sets CD5-CD2 and A15-A14, refreshes the latch and clears the
//!   pending flag;
//! * a two-word command sets exactly the documented code and address,
//!   whatever state the latch was in before;
//! * only a second word starts a DMA, exactly when CD5 is set and DMA is
//!   enabled, and its kind is register 23 bits 7-6 (`0x` 68000 bus, `10`
//!   fill, `11` copy);
//! * the data-port target never depends on CD5 (nor, for writes, on CD4);
//! * data-port addresses stay inside VRAM (an aligned word), CRAM (64
//!   entries) and VSRAM (40 entries), and a VRAM write's A0 byte swap undoes
//!   itself;
//! * replaying the saved first word rebuilds a pending latch exactly (save
//!   states).
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/vdp_command.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const CODE_MASK: u8 = 0x3F;

pub const CD5_DMA: u8 = 0x20;

pub const ADDR_HI_MASK: u16 = 0xC000;

pub const ADDR_LO_MASK: u16 = 0x3FFF;

pub const VSRAM_LEN: usize = 40;

pub enum AccessType {
    VramRead,
    VramWrite,
    CramRead,
    CramWrite,
    VsramRead,
    VsramWrite,
    VramByteRead,
}

pub enum DmaKind {
    Memory,
    Fill,
    Copy,
}

pub enum ControlWrite {
    Register { reg: u8, data: u8 },
    FirstWord,
    SecondWord { dma: Option<DmaKind> },
}

// ── Transition specs, in the hardware's own terms ────────────────────────────
/// A register write: top bits `10`.
pub open spec fn is_register_word(w: u16) -> bool {
    w & 0xC000u16 == 0x8000u16
}

/// Address after an idle word: latched A15-A14, A13-A0 from the word.
pub open spec fn first_addr(latch: u16, w: u16) -> u16 {
    latch | (w & 0x3FFFu16)
}

/// Code after an idle word: CD1-CD0 from its top bits, CD5-CD2 kept.
pub open spec fn first_code(code: u8, w: u16) -> u8 {
    (code & 0x3Cu8) | ((w >> 14u16) as u8)
}

/// Latch after a second word: A15-A14 from its bits 1-0.
pub open spec fn second_latch(w: u16) -> u16 {
    (w & 0x0003u16) << 14u16
}

/// Address after a second word: new A15-A14, A13-A0 kept.
pub open spec fn second_addr(addr: u16, w: u16) -> u16 {
    second_latch(w) | (addr & 0x3FFFu16)
}

/// Code after a second word: CD5-CD2 from its bits 7-4, CD1-CD0 kept.
pub open spec fn second_code(code: u8, w: u16) -> u8 {
    (code & 0x03u8) | (((w >> 2u16) as u8) & 0x3Cu8)
}

/// The DMA a second word starts: register 23 bits 7-6 pick the kind.
pub open spec fn dma_spec(code: u8, enabled: bool, reg23: u8) -> Option<DmaKind> {
    if code & 0x20u8 == 0 || !enabled {
        None
    } else if reg23 >> 6u8 <= 1 {
        Some(DmaKind::Memory)
    } else if reg23 >> 6u8 == 2 {
        Some(DmaKind::Fill)
    } else {
        Some(DmaKind::Copy)
    }
}

/// The data-port target: writes decode CD3-CD0, reads CD4-CD0.
pub open spec fn access_spec(code: u8) -> Option<AccessType> {
    if code & 0x01u8 != 0 {
        if code & 0x0Fu8 == 0x01 {
            Some(AccessType::VramWrite)
        } else if code & 0x0Fu8 == 0x03 {
            Some(AccessType::CramWrite)
        } else if code & 0x0Fu8 == 0x05 {
            Some(AccessType::VsramWrite)
        } else {
            None
        }
    } else {
        if code & 0x1Fu8 == 0x00 {
            Some(AccessType::VramRead)
        } else if code & 0x1Fu8 == 0x04 {
            Some(AccessType::VsramRead)
        } else if code & 0x1Fu8 == 0x08 {
            Some(AccessType::CramRead)
        } else if code & 0x1Fu8 == 0x0C {
            Some(AccessType::VramByteRead)
        } else {
            None
        }
    }
}

/// The first word that rebuilds a pending latch.
pub open spec fn echo_word(code: u8, address: u16) -> u16 {
    (((code as u16) & 0x03u16) << 14u16) | (address & 0x3FFFu16)
}

// ── Bit-level lemmas ─────────────────────────────────────────────────────────
proof fn lemma_second_word_wf(code: u8, addr: u16, w: u16)
    ensures
        second_code(code, w) <= 0x3F,
        second_latch(w) & 0x3FFFu16 == 0,
        second_addr(addr, w) & 0xC000u16 == second_latch(w),
{
    assert(((code & 0x03u8) | (((w >> 2u16) as u8) & 0x3Cu8)) <= 0x3Fu8) by (bit_vector);
    assert(((w & 0x0003u16) << 14u16) & 0x3FFFu16 == 0) by (bit_vector);
    assert((((w & 0x0003u16) << 14u16) | (addr & 0x3FFFu16)) & 0xC000u16 == ((w & 0x0003u16)
        << 14u16)) by (bit_vector);
}

proof fn lemma_first_word_wf(code: u8, latch: u16, w: u16)
    requires
        latch & 0x3FFFu16 == 0,
    ensures
        first_code(code, w) <= 0x3F,
        first_addr(latch, w) & 0xC000u16 == latch,
        (first_code(code, w) & 0x03u8 == 0x02u8) <==> is_register_word(w),
{
    assert(((code & 0x3Cu8) | ((w >> 14u16) as u8)) <= 0x3Fu8) by (bit_vector);
    assert((latch | (w & 0x3FFFu16)) & 0xC000u16 == latch) by (bit_vector)
        requires
            latch & 0x3FFFu16 == 0,
    ;
    assert((((code & 0x3Cu8) | ((w >> 14u16) as u8)) & 0x03u8 == 0x02u8) <==> (w & 0xC000u16
        == 0x8000u16)) by (bit_vector);
}

/// A two-word command sets the documented code and address, independent of
/// the latch's earlier state (given the invariant that the latch holds only
/// A15-A14).
pub proof fn lemma_two_word_command(code: u8, latch: u16, w1: u16, w2: u16)
    requires
        latch & 0x3FFFu16 == 0,
    ensures
        second_code(first_code(code, w1), w2) == (((w1 >> 14u16) as u8) & 0x03u8) | (((w2
            >> 2u16) as u8) & 0x3Cu8),
        second_addr(first_addr(latch, w1), w2) == (w1 & 0x3FFFu16) | ((w2 & 0x0003u16)
            << 14u16),
{
    assert((((code & 0x3Cu8) | ((w1 >> 14u16) as u8)) & 0x03u8) | (((w2 >> 2u16) as u8)
        & 0x3Cu8) == (((w1 >> 14u16) as u8) & 0x03u8) | (((w2 >> 2u16) as u8) & 0x3Cu8))
        by (bit_vector);
    assert(((w2 & 0x0003u16) << 14u16) | ((latch | (w1 & 0x3FFFu16)) & 0x3FFFu16) == (w1
        & 0x3FFFu16) | ((w2 & 0x0003u16) << 14u16)) by (bit_vector)
        requires
            latch & 0x3FFFu16 == 0,
    ;
}

/// The data-port target never depends on CD5; a write's never on CD4.
pub proof fn lemma_access_ignores_dma_bits(code: u8)
    ensures
        access_spec(code) == access_spec(code & 0x1Fu8),
        code & 0x01u8 != 0 ==> access_spec(code) == access_spec(code & 0x0Fu8),
{
    assert((code & 0x1Fu8) & 0x01u8 == code & 0x01u8) by (bit_vector);
    assert((code & 0x1Fu8) & 0x0Fu8 == code & 0x0Fu8) by (bit_vector);
    assert((code & 0x1Fu8) & 0x1Fu8 == code & 0x1Fu8) by (bit_vector);
    assert((code & 0x0Fu8) & 0x01u8 == code & 0x01u8) by (bit_vector);
    assert((code & 0x0Fu8) & 0x0Fu8 == code & 0x0Fu8) by (bit_vector);
}

/// A write target needs CD0 set, a read target CD0 clear.
pub proof fn lemma_access_direction(code: u8)
    ensures
        (access_spec(code) == Some(AccessType::VramWrite) || access_spec(code) == Some(
            AccessType::CramWrite,
        ) || access_spec(code) == Some(AccessType::VsramWrite)) ==> code & 0x01u8 != 0,
        (access_spec(code) == Some(AccessType::VramRead) || access_spec(code) == Some(
            AccessType::CramRead,
        ) || access_spec(code) == Some(AccessType::VsramRead) || access_spec(code) == Some(
            AccessType::VramByteRead,
        )) ==> code & 0x01u8 == 0,
{
}

/// The two bytes of a word, exchanged (A0 set on a VRAM write).
pub open spec fn swap(d: u16) -> u16 {
    (d >> 8u16) | ((d & 0x00FFu16) << 8u16)
}

/// A VRAM write's A0 byte swap undoes itself.
pub proof fn lemma_byte_swap_involution(data: u16)
    ensures
        swap(swap(data)) == data,
{
    let s = (data >> 8u16) | ((data & 0x00FFu16) << 8u16);
    assert((s >> 8u16) | ((s & 0x00FFu16) << 8u16) == data) by (bit_vector)
        requires
            s == (data >> 8u16) | ((data & 0x00FFu16) << 8u16),
    ;
}

// ── The latch ────────────────────────────────────────────────────────────────
pub struct CommandLatch {
    pub pending: bool,
    pub code: u8,
    pub address: u16,
    pub addr_latch: u16,
}

impl CommandLatch {
    /// The latch invariants.
    pub open spec fn wf(self) -> bool {
        &&& self.code <= 0x3F
        &&& self.addr_latch & 0x3FFFu16 == 0
        &&& self.pending ==> (self.address & 0xC000u16 == self.addr_latch && self.code & 0x03u8
            != 0x02u8)
    }

    pub fn new() -> (r: Self)
        ensures
            r.wf(),
            !r.pending,
            r.code == 0,
            r.address == 0,
            r.addr_latch == 0,
    {
        assert(0u16 & 0x3FFFu16 == 0) by (bit_vector);
        Self { pending: false, code: 0, address: 0, addr_latch: 0 }
    }

    pub fn from_parts(code: u8, address: u16, addr_latch: u16) -> (r: Self)
        ensures
            r.wf(),
            !r.pending,
            r.code == code & 0x3Fu8,
            r.address == address,
            r.addr_latch == addr_latch & 0xC000u16,
    {
        assert(code & 0x3Fu8 <= 0x3Fu8) by (bit_vector);
        assert((addr_latch & 0xC000u16) & 0x3FFFu16 == 0) by (bit_vector);
        Self {
            pending: false,
            code: code & CODE_MASK,
            address,
            addr_latch: addr_latch & ADDR_HI_MASK,
        }
    }

    pub fn pending(&self) -> (r: bool)
        ensures
            r == self.pending,
    {
        self.pending
    }

    pub fn code(&self) -> (r: u8)
        ensures
            r == self.code,
    {
        self.code
    }

    pub fn address(&self) -> (r: u16)
        ensures
            r == self.address,
    {
        self.address
    }

    pub fn addr_latch(&self) -> (r: u16)
        ensures
            r == self.addr_latch,
    {
        self.addr_latch
    }

    pub fn access(&self) -> (r: Option<AccessType>)
        ensures
            r == access_spec(self.code),
    {
        access_for(self.code)
    }

    pub fn write(&mut self, value: u16, dma_enabled: bool, reg23: u8) -> (r: ControlWrite)
        requires
            old(self).wf(),
        ensures
            final(self).wf(),
            // While pending, every word is a second word.
            old(self).pending ==> {
                &&& !final(self).pending
                &&& final(self).addr_latch == second_latch(value)
                &&& final(self).address == second_addr(old(self).address, value)
                &&& final(self).code == second_code(old(self).code, value)
                &&& r == ControlWrite::SecondWord {
                    dma: dma_spec(final(self).code, dma_enabled, reg23),
                }
            },
            // While idle, the word updates CD1-CD0 and A13-A0 at once.
            !old(self).pending ==> {
                &&& final(self).addr_latch == old(self).addr_latch
                &&& final(self).address == first_addr(old(self).addr_latch, value)
                &&& final(self).code == first_code(old(self).code, value)
                &&& is_register_word(value) ==> {
                    &&& !final(self).pending
                    &&& r == ControlWrite::Register {
                        reg: ((value >> 8u16) & 0x1Fu16) as u8,
                        data: value as u8,
                    }
                }
                &&& !is_register_word(value) ==> {
                    &&& final(self).pending
                    &&& r == ControlWrite::FirstWord
                }
            },
    {
        if self.pending {
            proof {
                lemma_second_word_wf(self.code, self.address, value);
            }
            self.pending = false;
            self.addr_latch = (value & 0x0003) << 14;
            self.address = self.addr_latch | (self.address & ADDR_LO_MASK);
            self.code = (self.code & 0x03) | ((value >> 2) as u8 & 0x3C);
            ControlWrite::SecondWord { dma: dma_for(self.code, dma_enabled, reg23) }
        } else {
            proof {
                lemma_first_word_wf(self.code, self.addr_latch, value);
            }
            self.address = self.addr_latch | (value & ADDR_LO_MASK);
            self.code = (self.code & 0x3C) | (value >> 14) as u8;
            if value & 0xC000 == 0x8000 {
                ControlWrite::Register { reg: ((value >> 8) & 0x1F) as u8, data: value as u8 }
            } else {
                self.pending = true;
                ControlWrite::FirstWord
            }
        }
    }

    pub fn clear_pending(&mut self)
        requires
            old(self).wf(),
        ensures
            final(self).wf(),
            !final(self).pending,
            final(self).code == old(self).code,
            final(self).address == old(self).address,
            final(self).addr_latch == old(self).addr_latch,
    {
        self.pending = false;
    }

    /// Only data-port accesses and DMA advance the address, both with the
    /// pending flag clear (the runtime checks this with `debug_assert!`).
    pub fn advance(&mut self, increment: u16)
        requires
            old(self).wf(),
            !old(self).pending,
        ensures
            final(self).wf(),
            !final(self).pending,
            final(self).code == old(self).code,
            final(self).addr_latch == old(self).addr_latch,
    {
        self.address = self.address.wrapping_add(increment);
    }

    pub fn pending_first_word(&self) -> (r: Option<u16>)
        ensures
            self.pending ==> r == Some(echo_word(self.code, self.address)),
            !self.pending ==> r == Option::<u16>::None,
    {
        if self.pending {
            Some(((self.code as u16 & 0x03) << 14) | (self.address & ADDR_LO_MASK))
        } else {
            None
        }
    }
}

/// Replaying the saved first word on an idle latch with the same registers
/// rebuilds the pending latch exactly.
pub proof fn lemma_echo_replays(s: CommandLatch)
    requires
        s.wf(),
        s.pending,
    ensures
        !is_register_word(echo_word(s.code, s.address)),
        first_addr(s.addr_latch, echo_word(s.code, s.address)) == s.address,
        first_code(s.code, echo_word(s.code, s.address)) == s.code,
{
    let code = s.code;
    let address = s.address;
    let latch = s.addr_latch;
    assert(((((code as u16) & 0x03u16) << 14u16) | (address & 0x3FFFu16)) & 0xC000u16
        != 0x8000u16) by (bit_vector)
        requires
            code & 0x03u8 != 0x02u8,
    ;
    assert(latch | (((((code as u16) & 0x03u16) << 14u16) | (address & 0x3FFFu16))
        & 0x3FFFu16) == address) by (bit_vector)
        requires
            address & 0xC000u16 == latch,
    ;
    assert((code & 0x3Cu8) | ((((((code as u16) & 0x03u16) << 14u16) | (address & 0x3FFFu16))
        >> 14u16) as u8) == code) by (bit_vector)
        requires
            code <= 0x3Fu8,
    ;
}

pub fn access_for(code: u8) -> (r: Option<AccessType>)
    ensures
        r == access_spec(code),
{
    if code & 0x01 != 0 {
        if code & 0x0F == 0x01 {
            Some(AccessType::VramWrite)
        } else if code & 0x0F == 0x03 {
            Some(AccessType::CramWrite)
        } else if code & 0x0F == 0x05 {
            Some(AccessType::VsramWrite)
        } else {
            None
        }
    } else if code & 0x1F == 0x00 {
        Some(AccessType::VramRead)
    } else if code & 0x1F == 0x04 {
        Some(AccessType::VsramRead)
    } else if code & 0x1F == 0x08 {
        Some(AccessType::CramRead)
    } else if code & 0x1F == 0x0C {
        Some(AccessType::VramByteRead)
    } else {
        None
    }
}

pub fn dma_for(code: u8, dma_enabled: bool, reg23: u8) -> (r: Option<DmaKind>)
    ensures
        r == dma_spec(code, dma_enabled, reg23),
{
    assert((reg23 & 0x80u8 == 0) <==> (reg23 >> 6u8 <= 1)) by (bit_vector);
    assert((reg23 & 0x80u8 != 0 && reg23 & 0x40u8 == 0) <==> (reg23 >> 6u8 == 2))
        by (bit_vector);
    if code & CD5_DMA == 0 || !dma_enabled {
        None
    } else if reg23 & 0x80 == 0 {
        Some(DmaKind::Memory)
    } else if reg23 & 0x40 == 0 {
        Some(DmaKind::Fill)
    } else {
        Some(DmaKind::Copy)
    }
}

pub fn vram_word_addr(addr: u16) -> (r: usize)
    ensures
        r == (addr & 0xFFFEu16) as usize,
        r + 1 <= 0xFFFF,
        (addr & 0xFFFEu16) & 1u16 == 0,
{
    assert(addr & 0xFFFEu16 <= 0xFFFEu16 && (addr & 0xFFFEu16) & 1u16 == 0) by (bit_vector);
    (addr & 0xFFFE) as usize
}

/// Runtime: `data.rotate_left(8)`, spelled with shifts here.
pub fn vram_write_data(addr: u16, data: u16) -> (r: u16)
    ensures
        addr & 1u16 == 0 ==> r == data,
        addr & 1u16 != 0 ==> r == swap(data),
{
    if addr & 1 == 0 {
        data
    } else {
        (data >> 8) | ((data & 0x00FF) << 8)
    }
}

pub fn cram_index(addr: u16) -> (r: usize)
    ensures
        r == ((addr & 0x7Eu16) >> 1u16) as usize,
        r < 64,
{
    assert((addr & 0x7Eu16) >> 1u16 < 64u16) by (bit_vector);
    ((addr & 0x7E) >> 1) as usize
}

pub fn vsram_write_index(addr: u16) -> (r: Option<usize>)
    ensures
        ((addr & 0x7Eu16) >> 1u16) < 40 ==> r == Some(((addr & 0x7Eu16) >> 1u16) as usize),
        ((addr & 0x7Eu16) >> 1u16) >= 40 ==> r == Option::<usize>::None,
{
    let index = ((addr & 0x7E) >> 1) as usize;
    if index < VSRAM_LEN {
        Some(index)
    } else {
        None
    }
}

pub fn vsram_read_index(addr: u16) -> (r: usize)
    ensures
        ((addr & 0x7Eu16) >> 1u16) < 40 ==> r == ((addr & 0x7Eu16) >> 1u16) as usize,
        ((addr & 0x7Eu16) >> 1u16) >= 40 ==> r == 0,
        r < 40,
{
    let index = ((addr & 0x7E) >> 1) as usize;
    if index < VSRAM_LEN {
        index
    } else {
        0
    }
}

fn main() {
}

} // verus!
