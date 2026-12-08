//! 68000 instruction decoder.
//!
//! Decodes the first word of a 68000 instruction into an [`Instruction`]
//! enum. The 68000 uses variable-length instructions (1-5 words), where
//! the first word determines the instruction and addressing modes, and
//! subsequent words provide immediate data or extension words.
//!
//! This is the primary target for Verus verification: the decoder is a
//! pure function from u16 → Instruction with well-defined behavior for
//! every possible input.

/// Instruction operand size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionSize {
    /// Byte (8-bit).
    Byte,
    /// Word (16-bit).
    Word,
    /// Long (32-bit).
    Long,
}

/// 68000 addressing modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressingMode {
    /// Data register direct: Dn
    DataDirect(u8),
    /// Address register direct: An
    AddrDirect(u8),
    /// Address register indirect: (An)
    AddrIndirect(u8),
    /// Address register indirect with post-increment: (An)+
    AddrPostInc(u8),
    /// Address register indirect with pre-decrement: -(An)
    AddrPreDec(u8),
    /// Address register indirect with displacement: d16(An)
    AddrDisp(u8),
    /// Address register indirect with index: d8(An,Xn)
    AddrIndex(u8),
    /// Absolute short: (xxx).W
    AbsShort,
    /// Absolute long: (xxx).L
    AbsLong,
    /// PC with displacement: d16(PC)
    PcDisp,
    /// PC with index: d8(PC,Xn)
    PcIndex,
    /// Immediate: #imm
    Immediate,
}

/// Decoded 68000 instruction.
///
/// This represents the instruction opcode and addressing modes, but not
/// the extension words (immediates, displacements). Those are read during
/// execution from the instruction stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instruction {
    // === Data Movement ===
    /// MOVE source, destination
    Move(InstructionSize),
    /// MOVEA source, An
    MoveA(InstructionSize),
    /// MOVEQ #imm8, Dn (immediate in opcode)
    MoveQ,
    /// LEA ea, An
    Lea,
    /// PEA ea
    Pea,

    // === Arithmetic ===
    /// ADD source, Dn / Dn, destination
    Add(InstructionSize),
    /// ADDA source, An
    AddA(InstructionSize),
    /// ADDI #imm, destination
    AddI(InstructionSize),
    /// ADDQ #imm3, destination
    AddQ(InstructionSize),
    /// ADDX
    AddX(InstructionSize),
    /// SUB
    Sub(InstructionSize),
    /// SUBA
    SubA(InstructionSize),
    /// SUBI
    SubI(InstructionSize),
    /// SUBQ
    SubQ(InstructionSize),
    /// SUBX
    SubX(InstructionSize),
    /// MULU source, Dn
    MulU,
    /// MULS source, Dn
    MulS,
    /// DIVU source, Dn
    DivU,
    /// DIVS source, Dn
    DivS,
    /// ABCD (BCD add)
    Abcd,
    /// SBCD (BCD subtract)
    Sbcd,
    /// NBCD (BCD negate)
    Nbcd,
    /// CHK source, Dn
    Chk,
    /// TAS destination
    Tas,
    /// CLR destination
    Clr(InstructionSize),
    /// NEG destination
    Neg(InstructionSize),
    /// NEGX destination
    NegX(InstructionSize),
    /// EXT Dn
    Ext(InstructionSize),

    // === Logic ===
    /// AND
    And(InstructionSize),
    /// ANDI
    AndI(InstructionSize),
    /// OR
    Or(InstructionSize),
    /// ORI
    OrI(InstructionSize),
    /// EOR
    Eor(InstructionSize),
    /// EORI
    EorI(InstructionSize),
    /// NOT
    Not(InstructionSize),

    // === Shift/Rotate ===
    /// ASL / ASR
    Asd(InstructionSize),
    /// LSL / LSR
    Lsd(InstructionSize),
    /// ROL / ROR
    Rod(InstructionSize),
    /// ROXL / ROXR
    Roxd(InstructionSize),
    /// Memory shift (word, count=1): ASd/LSd/ROXd/ROd <ea>
    ShiftMem,

    // === Bit Manipulation ===
    /// BTST
    BTst,
    /// BSET
    BSet,
    /// BCLR
    BClr,
    /// BCHG
    BChg,

    // === Compare ===
    /// CMP source, Dn
    Cmp(InstructionSize),
    /// CMPA source, An
    CmpA(InstructionSize),
    /// CMPI #imm, destination
    CmpI(InstructionSize),
    /// CMPM (An)+, (Am)+
    CmpM(InstructionSize),
    /// TST destination
    Tst(InstructionSize),

    // === Branch ===
    /// BRA / Bcc (condition code in opcode)
    Bcc,
    /// DBcc Dn, displacement
    DBcc,
    /// Scc destination
    Scc,

    // === Jump/Subroutine ===
    /// JMP ea
    Jmp,
    /// JSR ea
    Jsr,
    /// BSR displacement
    Bsr,
    /// RTS
    Rts,
    /// RTE
    Rte,
    /// RTR
    Rtr,

    // === Stack ===
    /// LINK An, #disp
    Link,
    /// UNLK An
    Unlk,
    /// MOVEM registers, ea / ea, registers
    Movem(InstructionSize),

    // === System ===
    /// NOP
    Nop,
    /// STOP #imm
    Stop,
    /// RESET
    ResetInstr,
    /// TRAP #vector
    Trap,
    /// TRAPV
    TrapV,
    /// ANDI to CCR
    AndiCcr,
    /// ANDI to SR
    AndiSr,
    /// ORI to CCR
    OriCcr,
    /// ORI to SR
    OriSr,
    /// EORI to CCR
    EoriCcr,
    /// EORI to SR
    EoriSr,
    /// MOVE to SR
    MoveToSr,
    /// MOVE from SR
    MoveFromSr,
    /// MOVE to CCR
    MoveToCcr,
    /// MOVE USP
    MoveUsp,
    /// SWAP Dn
    Swap,
    /// EXG
    Exg,
    /// MOVEP
    MoveP(InstructionSize),

    /// Line A trap (unassigned opcode range 0xAxxx).
    LineA,
    /// Line F trap (unassigned opcode range 0xFxxx).
    LineF,
    /// Illegal / unrecognized opcode.
    Illegal,
}

// ── Effective addresses ────────────────────────────────────────────────

/// Decodes a 6-bit effective-address field (mode:3, reg:3).
///
/// Returns `None` for mode 7 with register 5-7 (and for out-of-range
/// inputs): those encodings name no addressing mode, so an opcode that
/// contains one is illegal.
#[must_use]
pub const fn ea_mode(mode: u8, reg: u8) -> Option<AddressingMode> {
    if reg > 7 {
        return None;
    }
    match mode {
        0 => Some(AddressingMode::DataDirect(reg)),
        1 => Some(AddressingMode::AddrDirect(reg)),
        2 => Some(AddressingMode::AddrIndirect(reg)),
        3 => Some(AddressingMode::AddrPostInc(reg)),
        4 => Some(AddressingMode::AddrPreDec(reg)),
        5 => Some(AddressingMode::AddrDisp(reg)),
        6 => Some(AddressingMode::AddrIndex(reg)),
        7 => match reg {
            0 => Some(AddressingMode::AbsShort),
            1 => Some(AddressingMode::AbsLong),
            2 => Some(AddressingMode::PcDisp),
            3 => Some(AddressingMode::PcIndex),
            4 => Some(AddressingMode::Immediate),
            _ => None,
        },
        _ => None,
    }
}

/// Decodes the standard 6-bit effective address field (mode:3, reg:3).
///
/// Total version of [`ea_mode`] for the executor. [`decode`] rejects every
/// opcode whose EA field is invalid, so an instruction it accepted never
/// reaches the `DataDirect(0)` fallback.
#[must_use]
pub const fn decode_ea(mode: u8, reg: u8) -> AddressingMode {
    match ea_mode(mode, reg) {
        Some(m) => m,
        None => AddressingMode::DataDirect(0),
    }
}

/// Addressing-mode categories of the M68000 Programmer's Reference Manual
/// (section 2.2.1), plus the two MOVEM-specific sets. Each instruction
/// accepts only the modes in its category; any other mode is illegal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EaClass {
    /// Every addressing mode.
    All,
    /// Every mode except `An`.
    Data,
    /// Data modes except `#imm` (static `BTST #n,<ea>`).
    DataNoImmediate,
    /// `(An)`, `d16(An)`, `d8(An,Xn)`, absolute, and PC-relative modes.
    Control,
    /// Every mode except PC-relative and `#imm`.
    Alterable,
    /// Data and alterable.
    DataAlterable,
    /// Memory (not `Dn`/`An`) and alterable.
    MemoryAlterable,
    /// MOVEM registers to memory: control alterable or `-(An)`.
    MovemToMemory,
    /// MOVEM memory to registers: control or `(An)+`.
    MovemFromMemory,
}

/// True for data modes (every mode except `An`).
#[must_use]
pub const fn is_data_mode(m: AddressingMode) -> bool {
    !matches!(m, AddressingMode::AddrDirect(_))
}

/// True for memory modes (every mode except `Dn` and `An`).
#[must_use]
pub const fn is_memory_mode(m: AddressingMode) -> bool {
    !matches!(
        m,
        AddressingMode::DataDirect(_) | AddressingMode::AddrDirect(_)
    )
}

/// True for control modes (memory modes with no implicit size effect).
#[must_use]
pub const fn is_control_mode(m: AddressingMode) -> bool {
    matches!(
        m,
        AddressingMode::AddrIndirect(_)
            | AddressingMode::AddrDisp(_)
            | AddressingMode::AddrIndex(_)
            | AddressingMode::AbsShort
            | AddressingMode::AbsLong
            | AddressingMode::PcDisp
            | AddressingMode::PcIndex
    )
}

/// True for alterable modes (every mode except PC-relative and `#imm`).
#[must_use]
pub const fn is_alterable_mode(m: AddressingMode) -> bool {
    !matches!(
        m,
        AddressingMode::PcDisp | AddressingMode::PcIndex | AddressingMode::Immediate
    )
}

impl EaClass {
    /// True if the category contains addressing mode `m`.
    #[must_use]
    pub const fn allows(self, m: AddressingMode) -> bool {
        match self {
            Self::All => true,
            Self::Data => is_data_mode(m),
            Self::DataNoImmediate => is_data_mode(m) && !matches!(m, AddressingMode::Immediate),
            Self::Control => is_control_mode(m),
            Self::Alterable => is_alterable_mode(m),
            Self::DataAlterable => is_data_mode(m) && is_alterable_mode(m),
            Self::MemoryAlterable => is_memory_mode(m) && is_alterable_mode(m),
            Self::MovemToMemory => {
                (is_control_mode(m) && is_alterable_mode(m))
                    || matches!(m, AddressingMode::AddrPreDec(_))
            }
            Self::MovemFromMemory => {
                is_control_mode(m) || matches!(m, AddressingMode::AddrPostInc(_))
            }
        }
    }
}

/// True if the opcode's source EA field (bits 5-0) is in `class`.
#[must_use]
const fn src_in(opcode: u16, class: EaClass) -> bool {
    match ea_mode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8) {
        Some(m) => class.allows(m),
        None => false,
    }
}

/// `instr` if the opcode's source EA field is in `class`, else `Illegal`.
#[must_use]
const fn if_src_in(opcode: u16, class: EaClass, instr: Instruction) -> Instruction {
    if src_in(opcode, class) {
        instr
    } else {
        Instruction::Illegal
    }
}

/// True if the source EA field is `An` (mode 001).
#[must_use]
const fn src_is_addr_reg(opcode: u16) -> bool {
    ((opcode >> 3) & 7) as u8 == 1
}

// ── Size fields ────────────────────────────────────────────────────────

/// Decode a 2-bit size field (00=byte, 01=word, 10=long).
#[must_use]
pub const fn decode_size(bits: u8) -> Option<InstructionSize> {
    match bits {
        0 => Some(InstructionSize::Byte),
        1 => Some(InstructionSize::Word),
        2 => Some(InstructionSize::Long),
        _ => None,
    }
}

/// Decode a 2-bit size field for MOVE (01=byte, 11=word, 10=long).
#[must_use]
const fn decode_move_size(bits: u8) -> Option<InstructionSize> {
    match bits {
        1 => Some(InstructionSize::Byte),
        3 => Some(InstructionSize::Word),
        2 => Some(InstructionSize::Long),
        _ => None,
    }
}

/// Size of a sized operation on a data-alterable operand (`ORI`, `ANDI`,
/// `SUBI`, `ADDI`, `EORI`, `CMPI`, `NEGX`, `CLR`, `NEG`, `NOT`, `TST`):
/// the size field in bits 7-6, or `None` if that field is `11` or the
/// operand is not data alterable.
#[must_use]
const fn data_alterable_size(opcode: u16) -> Option<InstructionSize> {
    match decode_size(((opcode >> 6) & 3) as u8) {
        Some(size) if src_in(opcode, EaClass::DataAlterable) => Some(size),
        _ => None,
    }
}

// ── Main decoder ───────────────────────────────────────────────────────

/// Decodes a 68000 instruction from its first opcode word.
///
/// Returns the [`Instruction`] variant, or [`Instruction::Illegal`] for
/// every word that is not a 68000 instruction, including a known opcode
/// with an addressing mode the instruction does not accept (for example
/// `0x4AFC`, the official `ILLEGAL` instruction, which has the shape of
/// `TAS #imm`). Extension words (immediates, displacements) are not
/// consumed here; they're read during execution.
///
/// # Examples
///
/// ```
/// use genesoxide_core::cpu::{Instruction, decode};
///
/// // NOP = 0x4E71
/// assert_eq!(decode(0x4E71), Instruction::Nop);
/// // RTS = 0x4E75
/// assert_eq!(decode(0x4E75), Instruction::Rts);
/// // MOVEQ #0, D0 = 0x7000
/// assert_eq!(decode(0x7000), Instruction::MoveQ);
/// // ILLEGAL = 0x4AFC
/// assert_eq!(decode(0x4AFC), Instruction::Illegal);
/// ```
#[must_use]
pub fn decode(opcode: u16) -> Instruction {
    match opcode >> 12 {
        0b0000 => decode_group0(opcode),
        0b0001..=0b0011 => decode_move(opcode),
        0b0100 => decode_group4(opcode),
        0b0101 => decode_group5(opcode),
        0b0110 => decode_group6(opcode),
        0b0111 => {
            if opcode & 0x0100 == 0 {
                Instruction::MoveQ
            } else {
                Instruction::Illegal
            }
        }
        0b1000 => decode_group8(opcode),
        0b1001 => decode_group9(opcode),
        0b1010 => Instruction::LineA,
        0b1011 => decode_group_b(opcode),
        0b1100 => decode_group_c(opcode),
        0b1101 => decode_group_d(opcode),
        0b1110 => decode_group_e(opcode),
        0b1111 => Instruction::LineF,
        _ => Instruction::Illegal,
    }
}

/// Bit operation selected by bits 7-6: `BTST`, `BCHG`, `BCLR`, `BSET`.
/// `BTST` only reads its operand, so it takes `btst_class`; the others
/// write it back and need a data-alterable operand.
const fn bit_op(opcode: u16, btst_class: EaClass) -> Instruction {
    match (opcode >> 6) & 3 {
        0 => if_src_in(opcode, btst_class, Instruction::BTst),
        1 => if_src_in(opcode, EaClass::DataAlterable, Instruction::BChg),
        2 => if_src_in(opcode, EaClass::DataAlterable, Instruction::BClr),
        _ => if_src_in(opcode, EaClass::DataAlterable, Instruction::BSet),
    }
}

/// Group 0 (0000): Bit manipulation / MOVEP / Immediate operations.
fn decode_group0(opcode: u16) -> Instruction {
    // If bit 8 is set, this is a dynamic bit operation or MOVEP
    if opcode & 0x0100 != 0 {
        // MOVEP: mode == 001 (address register direct)
        if src_is_addr_reg(opcode) {
            let size = if opcode & 0x0040 != 0 {
                InstructionSize::Long
            } else {
                InstructionSize::Word
            };
            return Instruction::MoveP(size);
        }
        // Dynamic bit operations (bit number in a data register). BTST Dn
        // may test an immediate operand.
        return bit_op(opcode, EaClass::Data);
    }

    // Bit 8 is clear: immediate operations or static bit operations
    match (opcode >> 9) & 7 {
        0 => match opcode {
            0x003C => Instruction::OriCcr,
            0x007C => Instruction::OriSr,
            _ => match data_alterable_size(opcode) {
                Some(size) => Instruction::OrI(size),
                None => Instruction::Illegal,
            },
        },
        1 => match opcode {
            0x023C => Instruction::AndiCcr,
            0x027C => Instruction::AndiSr,
            _ => match data_alterable_size(opcode) {
                Some(size) => Instruction::AndI(size),
                None => Instruction::Illegal,
            },
        },
        2 => match data_alterable_size(opcode) {
            Some(size) => Instruction::SubI(size),
            None => Instruction::Illegal,
        },
        3 => match data_alterable_size(opcode) {
            Some(size) => Instruction::AddI(size),
            None => Instruction::Illegal,
        },
        // Static bit operations (bit number is immediate)
        4 => bit_op(opcode, EaClass::DataNoImmediate),
        5 => match opcode {
            0x0A3C => Instruction::EoriCcr,
            0x0A7C => Instruction::EoriSr,
            _ => match data_alterable_size(opcode) {
                Some(size) => Instruction::EorI(size),
                None => Instruction::Illegal,
            },
        },
        6 => match data_alterable_size(opcode) {
            Some(size) => Instruction::CmpI(size),
            None => Instruction::Illegal,
        },
        _ => Instruction::Illegal,
    }
}

/// Groups 1-3 (0001, 0010, 0011): MOVE / MOVEA.
fn decode_move(opcode: u16) -> Instruction {
    let size = match decode_move_size(((opcode >> 12) & 3) as u8) {
        Some(s) => s,
        None => return Instruction::Illegal,
    };
    // A byte cannot be read from an address register.
    let src_class = match size {
        InstructionSize::Byte => EaClass::Data,
        _ => EaClass::All,
    };
    if !src_in(opcode, src_class) {
        return Instruction::Illegal;
    }

    // Destination is mode bits 8-6, register bits 11-9.
    let dst_mode = ((opcode >> 6) & 7) as u8;
    let dst_reg = ((opcode >> 9) & 7) as u8;

    // MOVEA: destination mode == 001 (address register direct). Word and
    // long only.
    if dst_mode == 1 {
        return match size {
            InstructionSize::Byte => Instruction::Illegal,
            _ => Instruction::MoveA(size),
        };
    }

    match ea_mode(dst_mode, dst_reg) {
        Some(dst) if EaClass::DataAlterable.allows(dst) => Instruction::Move(size),
        _ => Instruction::Illegal,
    }
}

/// Group 4 (0100): Miscellaneous.
fn decode_group4(opcode: u16) -> Instruction {
    // Check fixed opcodes first
    match opcode {
        0x4E70 => return Instruction::ResetInstr,
        0x4E71 => return Instruction::Nop,
        0x4E72 => return Instruction::Stop,
        0x4E73 => return Instruction::Rte,
        0x4E75 => return Instruction::Rts,
        0x4E76 => return Instruction::TrapV,
        0x4E77 => return Instruction::Rtr,
        _ => {}
    }

    let bits_7_6 = (opcode >> 6) & 3;

    // TRAP: 0100 1110 0100 vvvv
    if opcode & 0xFFF0 == 0x4E40 {
        return Instruction::Trap;
    }

    // LINK: 0100 1110 0101 0rrr
    if opcode & 0xFFF8 == 0x4E50 {
        return Instruction::Link;
    }

    // UNLK: 0100 1110 0101 1rrr
    if opcode & 0xFFF8 == 0x4E58 {
        return Instruction::Unlk;
    }

    // MOVE USP: 0100 1110 0110 drrr
    if opcode & 0xFFF0 == 0x4E60 {
        return Instruction::MoveUsp;
    }

    // SWAP: 0100 1000 0100 0rrr
    if opcode & 0xFFF8 == 0x4840 {
        return Instruction::Swap;
    }

    // PEA: 0100 1000 01mm mrrr (mode != 000, which is SWAP)
    if opcode & 0xFFC0 == 0x4840 {
        return if_src_in(opcode, EaClass::Control, Instruction::Pea);
    }

    // EXT.W: 0100 1000 1000 0rrr
    if opcode & 0xFFF8 == 0x4880 {
        return Instruction::Ext(InstructionSize::Word);
    }

    // EXT.L: 0100 1000 1100 0rrr
    if opcode & 0xFFF8 == 0x48C0 {
        return Instruction::Ext(InstructionSize::Long);
    }

    // MOVEM: 0100 1d00 1smm mrrr (d = 0: registers to memory)
    if opcode & 0xFB80 == 0x4880 {
        let size = if opcode & 0x0040 != 0 {
            InstructionSize::Long
        } else {
            InstructionSize::Word
        };
        let class = if opcode & 0x0400 == 0 {
            EaClass::MovemToMemory
        } else {
            EaClass::MovemFromMemory
        };
        return if_src_in(opcode, class, Instruction::Movem(size));
    }

    // LEA: 0100 rrr1 11mm mrrr
    if opcode & 0xF1C0 == 0x41C0 {
        return if_src_in(opcode, EaClass::Control, Instruction::Lea);
    }

    // JSR: 0100 1110 10mm mrrr
    if opcode & 0xFFC0 == 0x4E80 {
        return if_src_in(opcode, EaClass::Control, Instruction::Jsr);
    }

    // JMP: 0100 1110 11mm mrrr
    if opcode & 0xFFC0 == 0x4EC0 {
        return if_src_in(opcode, EaClass::Control, Instruction::Jmp);
    }

    // MOVE from SR: 0100 0000 11mm mrrr
    if opcode & 0xFFC0 == 0x40C0 {
        return if_src_in(opcode, EaClass::DataAlterable, Instruction::MoveFromSr);
    }

    // MOVE to CCR: 0100 0100 11mm mrrr
    if opcode & 0xFFC0 == 0x44C0 {
        return if_src_in(opcode, EaClass::Data, Instruction::MoveToCcr);
    }

    // MOVE to SR: 0100 0110 11mm mrrr
    if opcode & 0xFFC0 == 0x46C0 {
        return if_src_in(opcode, EaClass::Data, Instruction::MoveToSr);
    }

    // NEG: 0100 0100 ssmm mrrr
    if opcode & 0xFF00 == 0x4400 && bits_7_6 != 3 {
        return match data_alterable_size(opcode) {
            Some(size) => Instruction::Neg(size),
            None => Instruction::Illegal,
        };
    }

    // NEGX: 0100 0000 ssmm mrrr
    if opcode & 0xFF00 == 0x4000 && bits_7_6 != 3 {
        return match data_alterable_size(opcode) {
            Some(size) => Instruction::NegX(size),
            None => Instruction::Illegal,
        };
    }

    // CLR: 0100 0010 ssmm mrrr
    if opcode & 0xFF00 == 0x4200 && bits_7_6 != 3 {
        return match data_alterable_size(opcode) {
            Some(size) => Instruction::Clr(size),
            None => Instruction::Illegal,
        };
    }

    // NOT: 0100 0110 ssmm mrrr
    if opcode & 0xFF00 == 0x4600 && bits_7_6 != 3 {
        return match data_alterable_size(opcode) {
            Some(size) => Instruction::Not(size),
            None => Instruction::Illegal,
        };
    }

    // TAS: 0100 1010 11mm mrrr. TAS #imm (0x4AFC) is the ILLEGAL opcode.
    if opcode & 0xFFC0 == 0x4AC0 {
        return if_src_in(opcode, EaClass::DataAlterable, Instruction::Tas);
    }

    // TST: 0100 1010 ssmm mrrr
    if opcode & 0xFF00 == 0x4A00 {
        return match data_alterable_size(opcode) {
            Some(size) => Instruction::Tst(size),
            None => Instruction::Illegal,
        };
    }

    // NBCD: 0100 1000 00mm mrrr
    if opcode & 0xFFC0 == 0x4800 {
        return if_src_in(opcode, EaClass::DataAlterable, Instruction::Nbcd);
    }

    // CHK: 0100 rrr1 10mm mrrr
    if opcode & 0xF1C0 == 0x4180 {
        return if_src_in(opcode, EaClass::Data, Instruction::Chk);
    }

    Instruction::Illegal
}

/// Group 5 (0101): ADDQ / SUBQ / Scc / DBcc.
fn decode_group5(opcode: u16) -> Instruction {
    let size_bits = ((opcode >> 6) & 3) as u8;

    // Scc / DBcc: size field = 11
    if size_bits == 3 {
        // DBcc: mode = 001 (data register, but encoded specially)
        if src_is_addr_reg(opcode) {
            return Instruction::DBcc;
        }
        return if_src_in(opcode, EaClass::DataAlterable, Instruction::Scc);
    }

    let size = match decode_size(size_bits) {
        Some(s) => s,
        None => return Instruction::Illegal,
    };
    // ADDQ/SUBQ to an address register is word or long only.
    if matches!(size, InstructionSize::Byte) && src_is_addr_reg(opcode) {
        return Instruction::Illegal;
    }

    // Bit 8: 0 = ADDQ, 1 = SUBQ
    let instr = if opcode & 0x0100 == 0 {
        Instruction::AddQ(size)
    } else {
        Instruction::SubQ(size)
    };
    if_src_in(opcode, EaClass::Alterable, instr)
}

/// Group 6 (0110): Bcc / BRA / BSR.
fn decode_group6(opcode: u16) -> Instruction {
    // Condition 0001 is BSR; every other condition (0000 = BRA) is Bcc.
    if (opcode >> 8) & 0xF == 1 {
        Instruction::Bsr
    } else {
        Instruction::Bcc
    }
}

/// `<ea>,Dn` form of ADD/SUB/CMP: any source, but a byte cannot be read
/// from an address register.
const fn ea_to_dn(opcode: u16, size: InstructionSize, instr: Instruction) -> Instruction {
    let class = match size {
        InstructionSize::Byte => EaClass::Data,
        _ => EaClass::All,
    };
    if_src_in(opcode, class, instr)
}

/// Group 8 (1000): OR / DIVU / DIVS / SBCD.
fn decode_group8(opcode: u16) -> Instruction {
    let ea_mode = ((opcode >> 3) & 7) as u8;

    match (opcode >> 6) & 7 {
        // OR <ea>, Dn (byte/word/long)
        0 => if_src_in(
            opcode,
            EaClass::Data,
            Instruction::Or(InstructionSize::Byte),
        ),
        1 => if_src_in(
            opcode,
            EaClass::Data,
            Instruction::Or(InstructionSize::Word),
        ),
        2 => if_src_in(
            opcode,
            EaClass::Data,
            Instruction::Or(InstructionSize::Long),
        ),
        // DIVU: 1000 rrr0 11mm mrrr
        3 => if_src_in(opcode, EaClass::Data, Instruction::DivU),
        // OR Dn, <ea> / SBCD
        4 => {
            if ea_mode == 0 || ea_mode == 1 {
                // SBCD: 1000 rrr1 0000 mrrr (m=0: Dy,Dx  m=1: -(Ay),-(Ax))
                Instruction::Sbcd
            } else {
                if_src_in(
                    opcode,
                    EaClass::MemoryAlterable,
                    Instruction::Or(InstructionSize::Byte),
                )
            }
        }
        5 => if_src_in(
            opcode,
            EaClass::MemoryAlterable,
            Instruction::Or(InstructionSize::Word),
        ),
        6 => if_src_in(
            opcode,
            EaClass::MemoryAlterable,
            Instruction::Or(InstructionSize::Long),
        ),
        // DIVS: 1000 rrr1 11mm mrrr
        _ => if_src_in(opcode, EaClass::Data, Instruction::DivS),
    }
}

/// Group 9 (1001): SUB / SUBA / SUBX.
fn decode_group9(opcode: u16) -> Instruction {
    let ea_mode = ((opcode >> 3) & 7) as u8;
    match (opcode >> 6) & 7 {
        // SUB <ea>, Dn
        0 => ea_to_dn(
            opcode,
            InstructionSize::Byte,
            Instruction::Sub(InstructionSize::Byte),
        ),
        1 => ea_to_dn(
            opcode,
            InstructionSize::Word,
            Instruction::Sub(InstructionSize::Word),
        ),
        2 => ea_to_dn(
            opcode,
            InstructionSize::Long,
            Instruction::Sub(InstructionSize::Long),
        ),
        // SUBA.W / SUBA.L <ea>, An
        3 => if_src_in(
            opcode,
            EaClass::All,
            Instruction::SubA(InstructionSize::Word),
        ),
        7 => if_src_in(
            opcode,
            EaClass::All,
            Instruction::SubA(InstructionSize::Long),
        ),
        // SUB Dn, <ea> / SUBX
        opmode => {
            let size = match opmode {
                4 => InstructionSize::Byte,
                5 => InstructionSize::Word,
                _ => InstructionSize::Long,
            };
            if ea_mode == 0 || ea_mode == 1 {
                Instruction::SubX(size)
            } else {
                if_src_in(opcode, EaClass::MemoryAlterable, Instruction::Sub(size))
            }
        }
    }
}

/// Group B (1011): CMP / CMPA / EOR / CMPM.
fn decode_group_b(opcode: u16) -> Instruction {
    let ea_mode = ((opcode >> 3) & 7) as u8;
    let opmode = (opcode >> 6) & 7;

    match opmode {
        // CMP <ea>, Dn
        0 => ea_to_dn(
            opcode,
            InstructionSize::Byte,
            Instruction::Cmp(InstructionSize::Byte),
        ),
        1 => ea_to_dn(
            opcode,
            InstructionSize::Word,
            Instruction::Cmp(InstructionSize::Word),
        ),
        2 => ea_to_dn(
            opcode,
            InstructionSize::Long,
            Instruction::Cmp(InstructionSize::Long),
        ),
        // CMPA.W / CMPA.L
        3 => if_src_in(
            opcode,
            EaClass::All,
            Instruction::CmpA(InstructionSize::Word),
        ),
        7 => if_src_in(
            opcode,
            EaClass::All,
            Instruction::CmpA(InstructionSize::Long),
        ),
        // EOR Dn, <ea> / CMPM
        _ => {
            let size = match opmode {
                4 => InstructionSize::Byte,
                5 => InstructionSize::Word,
                _ => InstructionSize::Long,
            };
            if ea_mode == 1 {
                Instruction::CmpM(size)
            } else {
                if_src_in(opcode, EaClass::DataAlterable, Instruction::Eor(size))
            }
        }
    }
}

/// Group C (1100): AND / MULU / MULS / EXG / ABCD.
fn decode_group_c(opcode: u16) -> Instruction {
    let ea_mode = ((opcode >> 3) & 7) as u8;

    match (opcode >> 6) & 7 {
        // AND <ea>, Dn
        0 => if_src_in(
            opcode,
            EaClass::Data,
            Instruction::And(InstructionSize::Byte),
        ),
        1 => if_src_in(
            opcode,
            EaClass::Data,
            Instruction::And(InstructionSize::Word),
        ),
        2 => if_src_in(
            opcode,
            EaClass::Data,
            Instruction::And(InstructionSize::Long),
        ),
        // MULU
        3 => if_src_in(opcode, EaClass::Data, Instruction::MulU),
        // AND Dn, <ea> / ABCD
        4 => {
            if ea_mode == 0 || ea_mode == 1 {
                // ABCD: 1100 rrr1 0000 mrrr (m=0: Dy,Dx  m=1: -(Ay),-(Ax))
                Instruction::Abcd
            } else {
                if_src_in(
                    opcode,
                    EaClass::MemoryAlterable,
                    Instruction::And(InstructionSize::Byte),
                )
            }
        }
        // AND Dn, <ea> / EXG Dx,Dy / EXG Ax,Ay
        5 => {
            if ea_mode == 0 || ea_mode == 1 {
                Instruction::Exg
            } else {
                if_src_in(
                    opcode,
                    EaClass::MemoryAlterable,
                    Instruction::And(InstructionSize::Word),
                )
            }
        }
        // AND Dn, <ea> / EXG Dx,Ay
        6 => {
            if ea_mode == 1 {
                Instruction::Exg
            } else {
                if_src_in(
                    opcode,
                    EaClass::MemoryAlterable,
                    Instruction::And(InstructionSize::Long),
                )
            }
        }
        // MULS
        _ => if_src_in(opcode, EaClass::Data, Instruction::MulS),
    }
}

/// Group D (1101): ADD / ADDA / ADDX.
fn decode_group_d(opcode: u16) -> Instruction {
    let ea_mode = ((opcode >> 3) & 7) as u8;
    match (opcode >> 6) & 7 {
        // ADD <ea>, Dn
        0 => ea_to_dn(
            opcode,
            InstructionSize::Byte,
            Instruction::Add(InstructionSize::Byte),
        ),
        1 => ea_to_dn(
            opcode,
            InstructionSize::Word,
            Instruction::Add(InstructionSize::Word),
        ),
        2 => ea_to_dn(
            opcode,
            InstructionSize::Long,
            Instruction::Add(InstructionSize::Long),
        ),
        // ADDA.W / ADDA.L <ea>, An
        3 => if_src_in(
            opcode,
            EaClass::All,
            Instruction::AddA(InstructionSize::Word),
        ),
        7 => if_src_in(
            opcode,
            EaClass::All,
            Instruction::AddA(InstructionSize::Long),
        ),
        // ADD Dn, <ea> / ADDX
        opmode => {
            let size = match opmode {
                4 => InstructionSize::Byte,
                5 => InstructionSize::Word,
                _ => InstructionSize::Long,
            };
            if ea_mode == 0 || ea_mode == 1 {
                Instruction::AddX(size)
            } else {
                if_src_in(opcode, EaClass::MemoryAlterable, Instruction::Add(size))
            }
        }
    }
}

/// Group E (1110): Shift / Rotate.
fn decode_group_e(opcode: u16) -> Instruction {
    let size_bits = ((opcode >> 6) & 3) as u8;

    // Memory shifts: size == 11, one-bit shift of a memory word. Bit 11 must
    // be 0 (the 68000 has no bit-field instructions).
    if size_bits == 3 {
        if opcode & 0x0800 != 0 {
            return Instruction::Illegal;
        }
        return if_src_in(opcode, EaClass::MemoryAlterable, Instruction::ShiftMem);
    }

    let size = match decode_size(size_bits) {
        Some(s) => s,
        None => return Instruction::Illegal,
    };

    // Register shifts: type is bits 4-3
    match (opcode >> 3) & 3 {
        0 => Instruction::Asd(size),
        1 => Instruction::Lsd(size),
        2 => Instruction::Roxd(size),
        _ => Instruction::Rod(size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // === Fixed opcodes ===
    #[test]
    fn decode_nop() {
        assert_eq!(decode(0x4E71), Instruction::Nop);
    }
    #[test]
    fn decode_rts() {
        assert_eq!(decode(0x4E75), Instruction::Rts);
    }
    #[test]
    fn decode_rte() {
        assert_eq!(decode(0x4E73), Instruction::Rte);
    }
    #[test]
    fn decode_rtr() {
        assert_eq!(decode(0x4E77), Instruction::Rtr);
    }
    #[test]
    fn decode_reset() {
        assert_eq!(decode(0x4E70), Instruction::ResetInstr);
    }
    #[test]
    fn decode_stop() {
        assert_eq!(decode(0x4E72), Instruction::Stop);
    }
    #[test]
    fn decode_trapv() {
        assert_eq!(decode(0x4E76), Instruction::TrapV);
    }

    // === MOVEQ ===
    #[test]
    fn decode_moveq() {
        assert_eq!(decode(0x7000), Instruction::MoveQ); // MOVEQ #0, D0
        assert_eq!(decode(0x762A), Instruction::MoveQ); // MOVEQ #42, D3
        assert_eq!(decode(0x70FF), Instruction::MoveQ); // MOVEQ #-1, D0
    }

    // === MOVE ===
    #[test]
    fn decode_move_byte() {
        // MOVE.B D0, D1 = 0001 001 000 000 000 = 0x1200
        assert_eq!(decode(0x1200), Instruction::Move(InstructionSize::Byte));
    }
    #[test]
    fn decode_move_word() {
        // MOVE.W D0, D1 = 0011 001 000 000 000 = 0x3200
        assert_eq!(decode(0x3200), Instruction::Move(InstructionSize::Word));
    }
    #[test]
    fn decode_move_long() {
        // MOVE.L D0, D1 = 0010 001 000 000 000 = 0x2200
        assert_eq!(decode(0x2200), Instruction::Move(InstructionSize::Long));
    }
    #[test]
    fn decode_movea() {
        // MOVEA.L D0, A0 = 0010 000 001 000 000 = 0x2040
        assert_eq!(decode(0x2040), Instruction::MoveA(InstructionSize::Long));
        // MOVEA.W D0, A0 = 0011 000 001 000 000 = 0x3040
        assert_eq!(decode(0x3040), Instruction::MoveA(InstructionSize::Word));
    }

    // === LEA ===
    #[test]
    fn decode_lea() {
        // LEA (A0), A1 = 0100 001 111 010 000 = 0x43D0
        assert_eq!(decode(0x43D0), Instruction::Lea);
    }

    // === Branches ===
    #[test]
    fn decode_bra() {
        // BRA.S $+4 = 0110 0000 0000 0010 = 0x6002
        assert_eq!(decode(0x6002), Instruction::Bcc);
    }
    #[test]
    fn decode_bsr() {
        // BSR.S $+4 = 0110 0001 0000 0010 = 0x6102
        assert_eq!(decode(0x6102), Instruction::Bsr);
    }
    #[test]
    fn decode_beq() {
        // BEQ.S $+4 = 0110 0111 0000 0010 = 0x6702
        assert_eq!(decode(0x6702), Instruction::Bcc);
    }
    #[test]
    fn decode_bne() {
        // BNE.S $+4 = 0110 0110 0000 0010 = 0x6602
        assert_eq!(decode(0x6602), Instruction::Bcc);
    }

    // === Arithmetic ===
    #[test]
    fn decode_add() {
        // ADD.W D0, D1 = 1101 001 001 000 000 = 0xD240
        assert_eq!(decode(0xD240), Instruction::Add(InstructionSize::Word));
    }
    #[test]
    fn decode_adda() {
        // ADDA.L D0, A0 = 1101 000 111 000 000 = 0xD1C0
        assert_eq!(decode(0xD1C0), Instruction::AddA(InstructionSize::Long));
    }
    #[test]
    fn decode_addi() {
        // ADDI.W #imm, D0 = 0000 0110 0100 0000 = 0x0640
        assert_eq!(decode(0x0640), Instruction::AddI(InstructionSize::Word));
    }
    #[test]
    fn decode_addq() {
        // ADDQ.L #1, A0 = 0101 001 0 10 001 000 = 0x5288
        assert_eq!(decode(0x5288), Instruction::AddQ(InstructionSize::Long));
    }
    #[test]
    fn decode_sub() {
        // SUB.L D0, D1 = 1001 001 010 000 000 = 0x9280
        assert_eq!(decode(0x9280), Instruction::Sub(InstructionSize::Long));
    }
    #[test]
    fn decode_subi() {
        // SUBI.L #imm, D0 = 0000 0100 1000 0000 = 0x0480
        assert_eq!(decode(0x0480), Instruction::SubI(InstructionSize::Long));
    }
    #[test]
    fn decode_subq() {
        // SUBQ.W #1, D0 = 0101 001 1 01 000 000 = 0x5340
        assert_eq!(decode(0x5340), Instruction::SubQ(InstructionSize::Word));
    }

    // === Logic ===
    #[test]
    fn decode_and() {
        // AND.L D0, D1 = 1100 001 010 000 000 = 0xC280
        assert_eq!(decode(0xC280), Instruction::And(InstructionSize::Long));
    }
    #[test]
    fn decode_andi() {
        // ANDI.B #imm, D0 = 0000 0010 0000 0000 = 0x0200
        assert_eq!(decode(0x0200), Instruction::AndI(InstructionSize::Byte));
    }
    #[test]
    fn decode_or() {
        // OR.W (A0), D0 = 1000 000 001 010 000 = 0x8050
        assert_eq!(decode(0x8050), Instruction::Or(InstructionSize::Word));
    }
    #[test]
    fn decode_ori() {
        // ORI.W #imm, D0 = 0000 0000 0100 0000 = 0x0040
        assert_eq!(decode(0x0040), Instruction::OrI(InstructionSize::Word));
    }
    #[test]
    fn decode_eor() {
        // EOR.L D0, D1 = 1011 000 110 000 001 = 0xB181
        assert_eq!(decode(0xB181), Instruction::Eor(InstructionSize::Long));
    }
    #[test]
    fn decode_not() {
        // NOT.L D0 = 0100 0110 1000 0000 = 0x4680
        assert_eq!(decode(0x4680), Instruction::Not(InstructionSize::Long));
    }

    // === Compare ===
    #[test]
    fn decode_cmp() {
        // CMP.L D0, D1 = 1011 001 010 000 000 = 0xB280
        assert_eq!(decode(0xB280), Instruction::Cmp(InstructionSize::Long));
    }
    #[test]
    fn decode_cmpi() {
        // CMPI.W #imm, D0 = 0000 1100 0100 0000 = 0x0C40
        assert_eq!(decode(0x0C40), Instruction::CmpI(InstructionSize::Word));
    }
    #[test]
    fn decode_tst() {
        // TST.L D0 = 0100 1010 1000 0000 = 0x4A80
        assert_eq!(decode(0x4A80), Instruction::Tst(InstructionSize::Long));
    }

    // === CLR / NEG / SWAP / EXT ===
    #[test]
    fn decode_clr() {
        // CLR.W D0 = 0100 0010 0100 0000 = 0x4240
        assert_eq!(decode(0x4240), Instruction::Clr(InstructionSize::Word));
    }
    #[test]
    fn decode_neg() {
        // NEG.L D0 = 0100 0100 1000 0000 = 0x4480
        assert_eq!(decode(0x4480), Instruction::Neg(InstructionSize::Long));
    }
    #[test]
    fn decode_swap() {
        // SWAP D0 = 0100 1000 0100 0000 = 0x4840
        assert_eq!(decode(0x4840), Instruction::Swap);
    }
    #[test]
    fn decode_ext_word() {
        // EXT.W D0 = 0100 1000 1000 0000 = 0x4880
        assert_eq!(decode(0x4880), Instruction::Ext(InstructionSize::Word));
    }
    #[test]
    fn decode_ext_long() {
        // EXT.L D0 = 0100 1000 1100 0000 = 0x48C0
        assert_eq!(decode(0x48C0), Instruction::Ext(InstructionSize::Long));
    }

    // === Shifts ===
    #[test]
    fn decode_lsr() {
        // LSR.W #1, D0 = 1110 001 0 01 0 01 000 = 0xE248
        assert_eq!(decode(0xE248), Instruction::Lsd(InstructionSize::Word));
    }
    #[test]
    fn decode_asl() {
        // ASL.L D1, D0 = 1110 001 1 10 1 00 000 = 0xE3A0
        assert_eq!(decode(0xE3A0), Instruction::Asd(InstructionSize::Long));
    }

    // === Bit operations ===
    #[test]
    fn decode_btst_dynamic() {
        // BTST D0, D1 = 0000 000 1 00 000 001 = 0x0101
        assert_eq!(decode(0x0101), Instruction::BTst);
    }
    #[test]
    fn decode_btst_static() {
        // BTST #imm, D0 = 0000 1000 0000 0000 = 0x0800
        assert_eq!(decode(0x0800), Instruction::BTst);
    }

    // === Multiply / Divide ===
    #[test]
    fn decode_mulu() {
        // MULU D0, D1 = 1100 001 011 000 000 = 0xC2C0
        assert_eq!(decode(0xC2C0), Instruction::MulU);
    }
    #[test]
    fn decode_divu() {
        // DIVU D0, D1 = 1000 001 011 000 000 = 0x82C0
        assert_eq!(decode(0x82C0), Instruction::DivU);
    }

    // === Misc ===
    #[test]
    fn decode_jsr() {
        // JSR (A0) = 0100 1110 1001 0000 = 0x4E90
        assert_eq!(decode(0x4E90), Instruction::Jsr);
    }
    #[test]
    fn decode_jmp() {
        // JMP (A0) = 0100 1110 1101 0000 = 0x4ED0
        assert_eq!(decode(0x4ED0), Instruction::Jmp);
    }
    #[test]
    fn decode_dbcc() {
        // DBRA D0, disp = 0101 0001 1100 1000 = 0x51C8
        assert_eq!(decode(0x51C8), Instruction::DBcc);
    }
    #[test]
    fn decode_trap() {
        // TRAP #0 = 0100 1110 0100 0000 = 0x4E40
        assert_eq!(decode(0x4E40), Instruction::Trap);
    }
    #[test]
    fn decode_link() {
        // LINK A6, #disp = 0100 1110 0101 0110 = 0x4E56
        assert_eq!(decode(0x4E56), Instruction::Link);
    }
    #[test]
    fn decode_unlk() {
        // UNLK A6 = 0100 1110 0101 1110 = 0x4E5E
        assert_eq!(decode(0x4E5E), Instruction::Unlk);
    }
    #[test]
    fn decode_movem() {
        // MOVEM.L <list>, -(A7) = 0100 1000 1110 0111 = 0x48E7 (followed by register mask)
        assert_eq!(decode(0x48E7), Instruction::Movem(InstructionSize::Long));
    }
    #[test]
    fn decode_scc() {
        // ST D0 (Scc with True condition) = 0101 0000 1100 0000 = 0x50C0
        assert_eq!(decode(0x50C0), Instruction::Scc);
    }

    // === SR/CCR operations ===
    #[test]
    fn decode_ori_ccr() {
        assert_eq!(decode(0x003C), Instruction::OriCcr);
    }
    #[test]
    fn decode_ori_sr() {
        assert_eq!(decode(0x007C), Instruction::OriSr);
    }
    #[test]
    fn decode_andi_ccr() {
        assert_eq!(decode(0x023C), Instruction::AndiCcr);
    }
    #[test]
    fn decode_andi_sr() {
        assert_eq!(decode(0x027C), Instruction::AndiSr);
    }

    // === Line traps ===
    #[test]
    fn decode_line_a() {
        assert_eq!(decode(0xA000), Instruction::LineA);
    }
    #[test]
    fn decode_line_f() {
        assert_eq!(decode(0xF000), Instruction::LineF);
    }

    // === Exhaustiveness: every opcode decodes without panic ===
    #[test]
    fn all_opcodes_decode_without_panic() {
        for opcode in 0u16..=0xFFFF {
            let _ = decode(opcode);
        }
    }

    // === Exhaustive opcode-map checks ===

    /// Number of opcodes that decode to each instruction, over all 65,536
    /// words. Cross-checked opcode by opcode against the 68000 table of
    /// Genesis Plus GX's Musashi core: the two agree on which words are
    /// legal, on the instruction, and on its size for every opcode.
    const OPCODE_COUNTS: &[(&str, usize)] = &[
        ("Abcd", 128),
        ("Add(Byte)", 760),
        ("Add(Long)", 824),
        ("Add(Word)", 824),
        ("AddA(Long)", 488),
        ("AddA(Word)", 488),
        ("AddI(Byte)", 50),
        ("AddI(Long)", 50),
        ("AddI(Word)", 50),
        ("AddQ(Byte)", 400),
        ("AddQ(Long)", 464),
        ("AddQ(Word)", 464),
        ("AddX(Byte)", 128),
        ("AddX(Long)", 128),
        ("AddX(Word)", 128),
        ("And(Byte)", 760),
        ("And(Long)", 760),
        ("And(Word)", 760),
        ("AndI(Byte)", 50),
        ("AndI(Long)", 50),
        ("AndI(Word)", 50),
        ("AndiCcr", 1),
        ("AndiSr", 1),
        ("Asd(Byte)", 256),
        ("Asd(Long)", 256),
        ("Asd(Word)", 256),
        ("BChg", 450),
        ("BClr", 450),
        ("BSet", 450),
        ("BTst", 476),
        ("Bcc", 3840),
        ("Bsr", 256),
        ("Chk", 424),
        ("Clr(Byte)", 50),
        ("Clr(Long)", 50),
        ("Clr(Word)", 50),
        ("Cmp(Byte)", 424),
        ("Cmp(Long)", 488),
        ("Cmp(Word)", 488),
        ("CmpA(Long)", 488),
        ("CmpA(Word)", 488),
        ("CmpI(Byte)", 50),
        ("CmpI(Long)", 50),
        ("CmpI(Word)", 50),
        ("CmpM(Byte)", 64),
        ("CmpM(Long)", 64),
        ("CmpM(Word)", 64),
        ("DBcc", 128),
        ("DivS", 424),
        ("DivU", 424),
        ("Eor(Byte)", 400),
        ("Eor(Long)", 400),
        ("Eor(Word)", 400),
        ("EorI(Byte)", 50),
        ("EorI(Long)", 50),
        ("EorI(Word)", 50),
        ("EoriCcr", 1),
        ("EoriSr", 1),
        ("Exg", 192),
        ("Ext(Long)", 8),
        ("Ext(Word)", 8),
        ("Illegal", 11529),
        ("Jmp", 28),
        ("Jsr", 28),
        ("Lea", 224),
        ("LineA", 4096),
        ("LineF", 4096),
        ("Link", 8),
        ("Lsd(Byte)", 256),
        ("Lsd(Long)", 256),
        ("Lsd(Word)", 256),
        ("Move(Byte)", 2650),
        ("Move(Long)", 3050),
        ("Move(Word)", 3050),
        ("MoveA(Long)", 488),
        ("MoveA(Word)", 488),
        ("MoveFromSr", 50),
        ("MoveP(Long)", 128),
        ("MoveP(Word)", 128),
        ("MoveQ", 2048),
        ("MoveToCcr", 53),
        ("MoveToSr", 53),
        ("MoveUsp", 16),
        ("Movem(Long)", 70),
        ("Movem(Word)", 70),
        ("MulS", 424),
        ("MulU", 424),
        ("Nbcd", 50),
        ("Neg(Byte)", 50),
        ("Neg(Long)", 50),
        ("Neg(Word)", 50),
        ("NegX(Byte)", 50),
        ("NegX(Long)", 50),
        ("NegX(Word)", 50),
        ("Nop", 1),
        ("Not(Byte)", 50),
        ("Not(Long)", 50),
        ("Not(Word)", 50),
        ("Or(Byte)", 760),
        ("Or(Long)", 760),
        ("Or(Word)", 760),
        ("OrI(Byte)", 50),
        ("OrI(Long)", 50),
        ("OrI(Word)", 50),
        ("OriCcr", 1),
        ("OriSr", 1),
        ("Pea", 28),
        ("ResetInstr", 1),
        ("Rod(Byte)", 256),
        ("Rod(Long)", 256),
        ("Rod(Word)", 256),
        ("Roxd(Byte)", 256),
        ("Roxd(Long)", 256),
        ("Roxd(Word)", 256),
        ("Rte", 1),
        ("Rtr", 1),
        ("Rts", 1),
        ("Sbcd", 128),
        ("Scc", 800),
        ("ShiftMem", 336),
        ("Stop", 1),
        ("Sub(Byte)", 760),
        ("Sub(Long)", 824),
        ("Sub(Word)", 824),
        ("SubA(Long)", 488),
        ("SubA(Word)", 488),
        ("SubI(Byte)", 50),
        ("SubI(Long)", 50),
        ("SubI(Word)", 50),
        ("SubQ(Byte)", 400),
        ("SubQ(Long)", 464),
        ("SubQ(Word)", 464),
        ("SubX(Byte)", 128),
        ("SubX(Long)", 128),
        ("SubX(Word)", 128),
        ("Swap", 8),
        ("Tas", 50),
        ("Trap", 16),
        ("TrapV", 1),
        ("Tst(Byte)", 50),
        ("Tst(Long)", 50),
        ("Tst(Word)", 50),
        ("Unlk", 8),
    ];

    #[test]
    fn opcode_map_matches_reference_counts() {
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        for opcode in 0u16..=0xFFFF {
            *counts.entry(format!("{:?}", decode(opcode))).or_default() += 1;
        }
        let expected: std::collections::BTreeMap<String, usize> = OPCODE_COUNTS
            .iter()
            .map(|&(name, n)| (name.to_string(), n))
            .collect();
        assert_eq!(counts, expected);
    }

    /// Every accepted opcode's source EA field names a real addressing mode
    /// wherever the instruction has one, so the executor's `decode_ea`
    /// fallback is unreachable.
    #[test]
    fn accepted_opcodes_have_valid_ea_fields() {
        for opcode in 0u16..=0xFFFF {
            let instr = decode(opcode);
            let has_src_ea = matches!(
                instr,
                Instruction::Move(_)
                    | Instruction::MoveA(_)
                    | Instruction::Lea
                    | Instruction::Pea
                    | Instruction::Jmp
                    | Instruction::Jsr
                    | Instruction::Tst(_)
                    | Instruction::Tas
                    | Instruction::Clr(_)
                    | Instruction::Neg(_)
                    | Instruction::NegX(_)
                    | Instruction::Not(_)
                    | Instruction::Nbcd
                    | Instruction::Chk
                    | Instruction::MulU
                    | Instruction::MulS
                    | Instruction::DivU
                    | Instruction::DivS
                    | Instruction::Scc
                    | Instruction::ShiftMem
                    | Instruction::Movem(_)
                    | Instruction::MoveToSr
                    | Instruction::MoveFromSr
                    | Instruction::MoveToCcr
                    | Instruction::OrI(_)
                    | Instruction::AndI(_)
                    | Instruction::SubI(_)
                    | Instruction::AddI(_)
                    | Instruction::EorI(_)
                    | Instruction::CmpI(_)
            );
            if has_src_ea {
                let mode = ((opcode >> 3) & 7) as u8;
                let reg = (opcode & 7) as u8;
                assert!(ea_mode(mode, reg).is_some(), "{opcode:#06X} {instr:?}");
            }
            if let Instruction::Move(_) = instr {
                let mode = ((opcode >> 6) & 7) as u8;
                let reg = ((opcode >> 9) & 7) as u8;
                let dst = ea_mode(mode, reg);
                assert!(
                    dst.is_some_and(|m| EaClass::DataAlterable.allows(m)),
                    "{opcode:#06X}"
                );
            }
        }
    }

    #[test]
    fn line_a_and_line_f_are_exactly_their_nibbles() {
        for opcode in 0u16..=0xFFFF {
            assert_eq!(decode(opcode) == Instruction::LineA, opcode >> 12 == 0xA);
            assert_eq!(decode(opcode) == Instruction::LineF, opcode >> 12 == 0xF);
        }
    }

    #[test]
    fn byte_operations_never_touch_address_registers() {
        for opcode in 0u16..=0xFFFF {
            let byte_sized = matches!(
                decode(opcode),
                Instruction::Move(InstructionSize::Byte)
                    | Instruction::AddQ(InstructionSize::Byte)
                    | Instruction::SubQ(InstructionSize::Byte)
                    | Instruction::Add(InstructionSize::Byte)
                    | Instruction::Sub(InstructionSize::Byte)
                    | Instruction::Cmp(InstructionSize::Byte)
            );
            if byte_sized {
                assert_ne!((opcode >> 3) & 7, 1, "{opcode:#06X}");
            }
            assert!(
                !matches!(decode(opcode), Instruction::MoveA(InstructionSize::Byte)),
                "{opcode:#06X}"
            );
        }
    }

    // Regressions: opcodes the decoder used to accept with an addressing
    // mode the 68000 rejects.
    #[test]
    fn invalid_addressing_modes_are_illegal() {
        for (opcode, what) in [
            (0x4AFC, "ILLEGAL (TAS #imm shape)"),
            (0x4EC0, "JMP D0"),
            (0x41C8, "LEA A0,A0"),
            (0x11C0 | 0x0E00 | 0x0040, "MOVE.B D0,<mode 7 reg 7>"),
            (0x1008, "MOVE.B A0,D0"),
            (0x5008, "ADDQ.B #8,A0"),
            (0x0008 | 0x0040, "ORI.W #imm,A0"),
            (0x003D, "ORI.B #imm,<mode 7 reg 5>"),
            (0xE0C0, "ASR.W D0 (memory shift of a register)"),
            (0xE8D0, "memory shift with bit 11 set"),
            (0xC180, "AND.L D0,D0 in the Dn,<ea> form"),
            (0x4280 | 0x003A, "CLR.L d16(PC)"),
        ] {
            assert_eq!(decode(opcode), Instruction::Illegal, "{opcode:#06X} {what}");
        }
        // Positive controls: PC-relative is a valid MOVE source, and
        // -(An) is a valid MOVEM register-to-memory destination.
        assert_eq!(decode(0x13FA), Instruction::Move(InstructionSize::Byte));
        assert_eq!(decode(0x48E7), Instruction::Movem(InstructionSize::Long));
    }

    #[test]
    fn ea_mode_rejects_reserved_mode_7_registers() {
        for reg in 5..=7 {
            assert_eq!(ea_mode(7, reg), None);
        }
        assert_eq!(ea_mode(8, 0), None);
        assert_eq!(ea_mode(0, 8), None);
        assert_eq!(ea_mode(7, 4), Some(AddressingMode::Immediate));
    }

    proptest::proptest! {
        /// `ea_mode` round-trips with the encoding of every addressing mode.
        #[test]
        fn ea_mode_round_trips(mode in 0u8..8, reg in 0u8..8) {
            if let Some(m) = ea_mode(mode, reg) {
                let (m2, r2) = match m {
                    AddressingMode::DataDirect(r) => (0, r),
                    AddressingMode::AddrDirect(r) => (1, r),
                    AddressingMode::AddrIndirect(r) => (2, r),
                    AddressingMode::AddrPostInc(r) => (3, r),
                    AddressingMode::AddrPreDec(r) => (4, r),
                    AddressingMode::AddrDisp(r) => (5, r),
                    AddressingMode::AddrIndex(r) => (6, r),
                    AddressingMode::AbsShort => (7, 0),
                    AddressingMode::AbsLong => (7, 1),
                    AddressingMode::PcDisp => (7, 2),
                    AddressingMode::PcIndex => (7, 3),
                    AddressingMode::Immediate => (7, 4),
                };
                proptest::prop_assert_eq!((m2, r2), (mode, reg));
            } else {
                proptest::prop_assert!(mode == 7 && reg >= 5);
            }
        }

        /// The EA categories nest as the PRM defines them.
        #[test]
        fn ea_classes_nest(mode in 0u8..8, reg in 0u8..5) {
            if let Some(m) = ea_mode(mode, reg) {
                let c = |class: EaClass| class.allows(m);
                proptest::prop_assert!(c(EaClass::All));
                if c(EaClass::DataAlterable) { proptest::prop_assert!(c(EaClass::Data) && c(EaClass::Alterable)); }
                if c(EaClass::MemoryAlterable) { proptest::prop_assert!(c(EaClass::DataAlterable)); }
                if c(EaClass::Control) { proptest::prop_assert!(c(EaClass::DataNoImmediate) && c(EaClass::MovemFromMemory)); }
                if c(EaClass::DataNoImmediate) { proptest::prop_assert!(c(EaClass::Data)); }
                if c(EaClass::MovemToMemory) { proptest::prop_assert!(c(EaClass::MemoryAlterable)); }
            }
        }
    }
}
