//! VDP control-port command parser: the two-word command latch, code and
//! address decode, DMA trigger bits, and data-port address decode.
//!
//! # Hardware model
//!
//! A command is written to the control port as two 16-bit words:
//!
//! ```text
//! first  word: CD1 CD0 A13 A12 A11 A10 A9 A8 A7 A6 A5 A4 A3 A2 A1 A0
//! second word:  0   0   0   0   0   0   0  0 CD5 CD4 CD3 CD2 0 0 A15 A14
//! ```
//!
//! The VDP does not buffer the first word. It updates the code register
//! (CD1-CD0) and the low 14 address bits at once, and sets a *pending* flag
//! so the next control word is taken as the second half. The second word sets
//! CD5-CD2 and A15-A14 and clears the flag. A15-A14 are also kept in a
//! separate latch, which a later first word reuses on its own.
//!
//! A first word whose top two bits are `10` is a register write instead. It
//! still updates CD1-CD0 and A13-A0 (so the code register ends with
//! CD1-CD0 = `10`, which addresses nothing), but it does not set the pending
//! flag. While the flag is set, a register-shaped word is a second word.
//!
//! Reading the status register, or reading or writing the data port, clears
//! the pending flag.
//!
//! With CD5 set and DMA enabled (register 1 bit 4), the second word starts a
//! DMA whose kind comes from register 23 bits 7-6: `0x` 68000 bus to VDP,
//! `10` VRAM fill (started by the next data-port write), `11` VRAM copy.
//!
//! The data port decodes the code register as GPGX does: writes look at
//! CD3-CD0 (`0001` VRAM, `0011` CRAM, `0101` VSRAM), reads at CD4-CD0
//! (`00000` VRAM, `00100` VSRAM, `01000` CRAM, `01100` undocumented 8-bit VRAM
//! read). Addresses wrap within each memory: VRAM is word-addressed with A0
//! swapping the bytes of a write, CRAM and VSRAM use A6-A1.
//!
//! This follows Genesis Plus GX (`vdp_68k_ctrl_w`, `vdp_68k_ctrl_r`,
//! `vdp_bus_w` and `vdp_68k_data_r_m5` in `core/vdp_ctrl.c`). Mode 4
//! (register 1 bit 2 clear), in which the pending flag is never set, is not
//! modelled: the core emulates Mode 5 only.
//!
//! # Verification
//!
//! The functions here are pure, so `verus/vdp_command.rs` mirrors them and
//! proves their contracts (see `docs/adr/0005-vdp-command-latch.md`). The
//! tests below check the same properties against this code.

use serde::{Deserialize, Serialize};

/// Mask of the code register (CD5-CD0).
pub const CODE_MASK: u8 = 0x3F;
/// Code register bit 5: the command starts a DMA.
pub const CD5_DMA: u8 = 0x20;
/// Address bits set by the second command word (A15-A14).
pub const ADDR_HI_MASK: u16 = 0xC000;
/// Address bits set by the first command word (A13-A0).
pub const ADDR_LO_MASK: u16 = 0x3FFF;
/// Number of VSRAM entries that exist (40 x 11-bit).
pub const VSRAM_LEN: usize = 40;

/// Data-port target selected by the code register.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccessType {
    /// VRAM word read (code `00000`).
    VramRead,
    /// VRAM word write (CD3-CD0 `0001`).
    VramWrite,
    /// CRAM read (code `01000`).
    CramRead,
    /// CRAM write (CD3-CD0 `0011`).
    CramWrite,
    /// VSRAM read (code `00100`).
    VsramRead,
    /// VSRAM write (CD3-CD0 `0101`).
    VsramWrite,
    /// Undocumented 8-bit VRAM read (code `01100`): the byte at `addr ^ 1`.
    VramByteRead,
}

/// DMA started by a second command word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaKind {
    /// 68000 bus to VRAM/CRAM/VSRAM (register 23 bits 7-6 = `0x`).
    Memory,
    /// VRAM fill, started by the next data-port write (`10`).
    Fill,
    /// VRAM to VRAM copy, started at once (`11`).
    Copy,
}

/// What one control-port write did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlWrite {
    /// A register write: the caller stores `data` in register `reg` (0-31;
    /// registers 24-31 do not exist and are ignored).
    Register {
        /// Register number (bits 12-8 of the word).
        reg: u8,
        /// Register value (bits 7-0 of the word).
        data: u8,
    },
    /// The first word of a command; the latch now waits for the second.
    FirstWord,
    /// The second word of a command, and the DMA it starts, if any.
    SecondWord {
        /// DMA to start: CD5 set and DMA enabled.
        dma: Option<DmaKind>,
    },
}

/// The control-port command latch: pending flag, code and address registers.
///
/// Invariants (proved in `verus/vdp_command.rs`, checked by the tests):
/// `code <= 0x3F`; `addr_latch` holds only A15-A14; while `pending`, the
/// address's A15-A14 equal `addr_latch` and CD1-CD0 are not `10`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CommandLatch {
    pending: bool,
    code: u8,
    address: u16,
    addr_latch: u16,
}

impl CommandLatch {
    /// The power-on latch: idle, code 0, address 0.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: false,
            code: 0,
            address: 0,
            addr_latch: 0,
        }
    }

    /// An idle latch from saved register values. Out-of-range bits are
    /// dropped (code to CD5-CD0, latch to A15-A14).
    #[must_use]
    pub const fn from_parts(code: u8, address: u16, addr_latch: u16) -> Self {
        Self {
            pending: false,
            code: code & CODE_MASK,
            address,
            addr_latch: addr_latch & ADDR_HI_MASK,
        }
    }

    /// Whether the next control word is taken as a second command word.
    #[must_use]
    pub const fn pending(&self) -> bool {
        self.pending
    }

    /// The code register (CD5-CD0).
    #[must_use]
    pub const fn code(&self) -> u8 {
        self.code
    }

    /// The address register.
    #[must_use]
    pub const fn address(&self) -> u16 {
        self.address
    }

    /// The A15-A14 latch a lone first word reuses.
    #[must_use]
    pub const fn addr_latch(&self) -> u16 {
        self.addr_latch
    }

    /// The data-port target the code register selects.
    #[must_use]
    pub const fn access(&self) -> Option<AccessType> {
        access_for(self.code)
    }

    /// Writes one word to the control port.
    ///
    /// `dma_enabled` is register 1 bit 4; `reg23` is register 23, whose bits
    /// 7-6 pick the DMA kind.
    pub const fn write(&mut self, value: u16, dma_enabled: bool, reg23: u8) -> ControlWrite {
        if self.pending {
            self.pending = false;
            self.addr_latch = (value & 0x0003) << 14;
            self.address = self.addr_latch | (self.address & ADDR_LO_MASK);
            self.code = (self.code & 0x03) | ((value >> 2) as u8 & 0x3C);
            ControlWrite::SecondWord {
                dma: dma_for(self.code, dma_enabled, reg23),
            }
        } else {
            self.address = self.addr_latch | (value & ADDR_LO_MASK);
            self.code = (self.code & 0x3C) | (value >> 14) as u8;
            if value & 0xC000 == 0x8000 {
                ControlWrite::Register {
                    reg: ((value >> 8) & 0x1F) as u8,
                    data: value as u8,
                }
            } else {
                self.pending = true;
                ControlWrite::FirstWord
            }
        }
    }

    /// Clears the pending flag (status read, data-port read or write).
    pub const fn clear_pending(&mut self) {
        self.pending = false;
    }

    /// Advances the address register by the auto-increment, wrapping at 64 KB.
    ///
    /// Only a data-port access or a DMA moves the address, and both happen
    /// with the pending flag clear, which keeps the latch invariants.
    pub const fn advance(&mut self, increment: u16) {
        debug_assert!(!self.pending);
        self.address = self.address.wrapping_add(increment);
    }

    /// The word that, written as a first command word, rebuilds this pending
    /// latch: `Some` while pending. Save states store it so they keep the
    /// pre-latch format, and replaying it is exact (proved).
    #[must_use]
    pub const fn pending_first_word(&self) -> Option<u16> {
        if self.pending {
            Some(((self.code as u16 & 0x03) << 14) | (self.address & ADDR_LO_MASK))
        } else {
            None
        }
    }
}

/// The data-port target a code register selects (GPGX decode: writes on
/// CD3-CD0, reads on CD4-CD0). CD5 never matters.
#[must_use]
#[allow(clippy::verbose_bit_mask)] // `code & 0x1F == 0` mirrors the Verus spec
pub const fn access_for(code: u8) -> Option<AccessType> {
    // If-chains rather than `match`, to stay line-for-line with the Verus
    // mirror.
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

/// The DMA a second command word starts: CD5 set and DMA enabled, with the
/// kind taken from register 23 bits 7-6.
#[must_use]
pub const fn dma_for(code: u8, dma_enabled: bool, reg23: u8) -> Option<DmaKind> {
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

/// Byte address of the VRAM word an access at `addr` touches (A0 ignored).
#[must_use]
pub const fn vram_word_addr(addr: u16) -> usize {
    (addr & 0xFFFE) as usize
}

/// A VRAM write's data as stored at [`vram_word_addr`]: byte-swapped when
/// A0 is set.
#[must_use]
pub const fn vram_write_data(addr: u16, data: u16) -> u16 {
    if addr & 1 == 0 {
        data
    } else {
        data.rotate_left(8)
    }
}

/// CRAM entry (0-63) an access at `addr` touches: A6-A1, wrapping.
#[must_use]
pub const fn cram_index(addr: u16) -> usize {
    ((addr & 0x7E) >> 1) as usize
}

/// VSRAM entry a write at `addr` stores to: A6-A1, or `None` past the 40
/// real entries (GPGX keeps such writes in spare storage nothing reads).
#[must_use]
pub const fn vsram_write_index(addr: u16) -> Option<usize> {
    let index = ((addr & 0x7E) >> 1) as usize;
    if index < VSRAM_LEN { Some(index) } else { None }
}

/// VSRAM entry a read at `addr` returns: A6-A1, or entry 0 past the 40 real
/// entries (as GPGX).
#[must_use]
pub const fn vsram_read_index(addr: u16) -> usize {
    let index = ((addr & 0x7E) >> 1) as usize;
    if index < VSRAM_LEN { index } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The latch invariants (`wf` in the Verus spec).
    fn wf(l: CommandLatch) -> bool {
        l.code <= CODE_MASK
            && l.addr_latch & ADDR_LO_MASK == 0
            && (!l.pending || (l.address & ADDR_HI_MASK == l.addr_latch && l.code & 0x03 != 0x02))
    }

    fn command(l: &mut CommandLatch, first: u16, second: u16) -> ControlWrite {
        assert_eq!(l.write(first, false, 0), ControlWrite::FirstWord);
        l.write(second, false, 0)
    }

    #[test]
    fn vram_write_command_decodes() {
        // 0x40000003 = VRAM write to 0xC000 (plane A nametable).
        let mut l = CommandLatch::new();
        assert_eq!(l.write(0x4000, false, 0), ControlWrite::FirstWord);
        assert!(l.pending());
        assert_eq!(
            l.write(0x0003, false, 0),
            ControlWrite::SecondWord { dma: None }
        );
        assert!(!l.pending());
        assert_eq!(l.code(), 0x01);
        assert_eq!(l.address(), 0xC000);
        assert_eq!(l.access(), Some(AccessType::VramWrite));
    }

    #[test]
    fn standard_commands_select_their_targets() {
        let cases = [
            (0x4000, 0x0000, AccessType::VramWrite),
            (0x0000, 0x0000, AccessType::VramRead),
            (0xC000, 0x0000, AccessType::CramWrite),
            (0x0000, 0x0020, AccessType::CramRead),
            (0x4000, 0x0010, AccessType::VsramWrite),
            (0x0000, 0x0010, AccessType::VsramRead),
            (0x0000, 0x0030, AccessType::VramByteRead),
        ];
        for (first, second, want) in cases {
            let mut l = CommandLatch::new();
            command(&mut l, first, second);
            assert_eq!(l.access(), Some(want), "{first:04X} {second:04X}");
        }
    }

    #[test]
    fn register_write_updates_code_and_address_but_not_pending() {
        let mut l = CommandLatch::new();
        command(&mut l, 0x4000, 0x0003); // VRAM write @ 0xC000
        assert_eq!(
            l.write(0x8F02, false, 0),
            ControlWrite::Register {
                reg: 0x0F,
                data: 0x02
            }
        );
        assert!(!l.pending());
        // CD1-CD0 become 10 (no target); A13-A0 from the word, A15-A14 latched.
        assert_eq!(l.code(), 0x02);
        assert_eq!(l.address(), 0xC000 | 0x0F02);
        assert_eq!(l.access(), None);
    }

    #[test]
    fn register_shaped_second_word_is_a_second_word() {
        let mut l = CommandLatch::new();
        l.write(0x4000, false, 0);
        assert_eq!(
            l.write(0x8000, false, 0),
            ControlWrite::SecondWord { dma: None }
        );
        assert!(!l.pending());
    }

    #[test]
    fn lone_first_word_reuses_latched_a15_a14() {
        let mut l = CommandLatch::new();
        command(&mut l, 0x4000, 0x0002); // VRAM write @ 0x8000
        l.clear_pending();
        l.write(0x4123, false, 0);
        l.clear_pending(); // e.g. a data-port write before a second word
        assert_eq!(l.address(), 0x8123);
        assert_eq!(l.access(), Some(AccessType::VramWrite));
    }

    #[test]
    fn dma_only_on_second_word_with_cd5_and_enable() {
        let mut l = CommandLatch::new();
        assert_eq!(l.write(0x4000, true, 0x00), ControlWrite::FirstWord);
        assert_eq!(
            l.write(0x0080, true, 0x00),
            ControlWrite::SecondWord {
                dma: Some(DmaKind::Memory)
            }
        );
        let mut l = CommandLatch::new();
        l.write(0x4000, false, 0x00);
        assert_eq!(
            l.write(0x0080, false, 0x00),
            ControlWrite::SecondWord { dma: None }
        );
        assert_eq!(dma_for(0x21, true, 0x40), Some(DmaKind::Memory));
        assert_eq!(dma_for(0x21, true, 0x80), Some(DmaKind::Fill));
        assert_eq!(dma_for(0x30, true, 0xC0), Some(DmaKind::Copy));
        assert_eq!(dma_for(0x01, true, 0xC0), None);
    }

    #[test]
    fn address_decode_wraps_like_gpgx() {
        assert_eq!(vram_word_addr(0xFFFF), 0xFFFE);
        assert_eq!(vram_write_data(0x0001, 0x1234), 0x3412);
        assert_eq!(vram_write_data(0x0002, 0x1234), 0x1234);
        assert_eq!(cram_index(0x0080), 0);
        assert_eq!(cram_index(0x007E), 63);
        assert_eq!(vsram_write_index(0x004E), Some(39));
        assert_eq!(vsram_write_index(0x0050), None);
        assert_eq!(vsram_read_index(0x0050), 0);
        assert_eq!(vsram_read_index(0x0082), 1);
    }

    #[test]
    fn pending_first_word_replays_exactly() {
        let mut l = CommandLatch::new();
        command(&mut l, 0x4000, 0x0003);
        l.write(0x0123, false, 0);
        let word = l.pending_first_word().expect("pending");
        let mut rebuilt = CommandLatch::from_parts(l.code(), l.address(), l.addr_latch());
        assert_eq!(rebuilt.write(word, false, 0), ControlWrite::FirstWord);
        assert_eq!(rebuilt, l);
    }

    fn op() -> impl Strategy<Value = (u8, u16, bool, u8)> {
        (0u8..3, any::<u16>(), any::<bool>(), any::<u8>())
    }

    proptest! {
        /// Any two-word command from any reachable idle state sets exactly the
        /// documented code and address, whatever came before.
        #[test]
        fn two_word_command_is_history_independent(
            history in proptest::collection::vec(op(), 0..32),
            w1 in any::<u16>().prop_filter("not a register write", |w| w & 0xC000 != 0x8000),
            w2 in any::<u16>(),
            en in any::<bool>(),
            r23 in any::<u8>(),
        ) {
            let mut l = CommandLatch::new();
            for (kind, v, e, r) in history {
                match kind {
                    0 => { l.write(v, e, r); }
                    1 => l.clear_pending(),
                    _ => { l.clear_pending(); l.advance(v); }
                }
            }
            l.clear_pending();
            prop_assert_eq!(l.write(w1, en, r23), ControlWrite::FirstWord);
            let code = ((w1 >> 14) as u8 & 0x03) | ((w2 >> 2) as u8 & 0x3C);
            prop_assert_eq!(
                l.write(w2, en, r23),
                ControlWrite::SecondWord { dma: dma_for(code, en, r23) }
            );
            prop_assert_eq!(l.code(), code);
            prop_assert_eq!(l.address(), (w1 & 0x3FFF) | ((w2 & 0x03) << 14));
            prop_assert_eq!(l.addr_latch(), (w2 & 0x03) << 14);
        }

        /// Every reachable state keeps the latch invariants, register writes
        /// never set the pending flag and only second words start DMA.
        #[test]
        fn invariants_hold_on_every_path(ops in proptest::collection::vec(op(), 1..64)) {
            let mut l = CommandLatch::new();
            for (kind, v, e, r) in ops {
                let was_pending = l.pending();
                match kind {
                    0 => match l.write(v, e, r) {
                        ControlWrite::Register { reg, data } => {
                            prop_assert!(!was_pending && v & 0xC000 == 0x8000);
                            prop_assert!(!l.pending());
                            prop_assert_eq!((reg, data), (((v >> 8) & 0x1F) as u8, v as u8));
                        }
                        ControlWrite::FirstWord => {
                            prop_assert!(!was_pending && v & 0xC000 != 0x8000 && l.pending());
                        }
                        ControlWrite::SecondWord { dma } => {
                            prop_assert!(was_pending && !l.pending());
                            prop_assert_eq!(dma.is_some(), l.code() & CD5_DMA != 0 && e);
                        }
                    },
                    1 => l.clear_pending(),
                    _ => { l.clear_pending(); l.advance(v); }
                }
                prop_assert!(wf(l), "{:?}", l);
            }
        }

        /// The target never depends on CD5, writes have CD0 set and reads
        /// have it clear.
        #[test]
        fn access_decode_properties(code in 0u8..=0x3F) {
            prop_assert_eq!(access_for(code), access_for(code & 0x1F));
            match access_for(code) {
                Some(AccessType::VramWrite | AccessType::CramWrite | AccessType::VsramWrite) => {
                    prop_assert!(code & 1 == 1);
                }
                Some(_) => prop_assert!(code & 1 == 0),
                None => {}
            }
        }

        /// Data-port address decode stays inside each memory.
        #[test]
        fn address_decode_in_bounds(addr in any::<u16>(), data in any::<u16>()) {
            let w = vram_word_addr(addr);
            prop_assert!(w.is_multiple_of(2) && w < 0x1_0000);
            prop_assert!(cram_index(addr) < 64);
            prop_assert!(vsram_read_index(addr) < VSRAM_LEN);
            if let Some(i) = vsram_write_index(addr) { prop_assert!(i < VSRAM_LEN); }
            let stored = vram_write_data(addr, data);
            prop_assert_eq!(vram_write_data(addr, stored), data);
        }

        /// Replaying the saved first word rebuilds a pending latch exactly.
        #[test]
        fn snapshot_echo_round_trips(ops in proptest::collection::vec(op(), 1..32)) {
            let mut l = CommandLatch::new();
            for (kind, v, e, r) in ops {
                match kind {
                    0 => { l.write(v, e, r); }
                    1 => l.clear_pending(),
                    _ => { l.clear_pending(); l.advance(v); }
                }
            }
            if let Some(word) = l.pending_first_word() {
                let mut rebuilt = CommandLatch::from_parts(l.code(), l.address(), l.addr_latch());
                prop_assert_eq!(rebuilt.write(word, false, 0), ControlWrite::FirstWord);
                prop_assert_eq!(rebuilt, l);
            }
        }
    }
}
