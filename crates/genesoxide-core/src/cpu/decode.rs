//! 68000 instruction decoder.
//!
//! Decodes the first word of a 68000 instruction into an [`Instruction`]
//! enum. The 68000 uses variable-length instructions (1-5 words), where
//! the first word determines the instruction and addressing modes, and
//! subsequent words provide immediate data or extension words.
//!
//! The decoder is a pure function from u16 → Instruction with defined
//! behavior for every input. Opcodes that no 68000 instruction encodes,
//! including well-formed operations whose effective address is not one the
//! instruction accepts (see [`EaClass`]), decode as [`Instruction::Illegal`],
//! so executors never see them. `verus/decode.rs` mirrors this module and
//! proves that, plus that line A/F and every instruction come only from
//! their own opcode group; the property tests below check the same against
//! this code.
//!
//! Lint allows: the decoder keeps the plain `match`es (no `let ... else`, no
//! `map_or` closures) and the by-reference `ea_class` that the Verus mirror
//! verifies, so the clippy rewrites below are turned off for this module.

#![allow(clippy::option_if_let_else)]
#![allow(clippy::manual_let_else)]
#![allow(clippy::trivially_copy_pass_by_ref)]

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

// ── Helpers for extracting fields from opcode ──────────────────────────

/// Decode the standard 6-bit effective address field (mode:3, reg:3).
#[must_use]
pub const fn decode_ea(mode: u8, reg: u8) -> AddressingMode {
    match mode {
        0 => AddressingMode::DataDirect(reg),
        1 => AddressingMode::AddrDirect(reg),
        2 => AddressingMode::AddrIndirect(reg),
        3 => AddressingMode::AddrPostInc(reg),
        4 => AddressingMode::AddrPreDec(reg),
        5 => AddressingMode::AddrDisp(reg),
        6 => AddressingMode::AddrIndex(reg),
        7 => match reg {
            0 => AddressingMode::AbsShort,
            1 => AddressingMode::AbsLong,
            2 => AddressingMode::PcDisp,
            3 => AddressingMode::PcIndex,
            4 => AddressingMode::Immediate,
            // Reserved encodings: `decode` maps every opcode that uses one to
            // `Instruction::Illegal`, so executors never ask for them.
            _ => AddressingMode::DataDirect(0),
        },
        _ => AddressingMode::DataDirect(0),
    }
}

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

// ── Effective-address validity ─────────────────────────────────────────

/// The set of effective-address encodings an operand accepts, using the
/// categories of the MC68000 Programmer's Reference Manual.
///
/// An opcode whose EA field falls outside its operand's class is not an
/// instruction at all: the 68000 takes the illegal-instruction exception.
/// `verus/decode.rs` proves [`ea_allowed`] equal to the manual's tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EaClass {
    /// Every mode.
    All,
    /// Every mode except `An`.
    Data,
    /// Data modes except `#imm` (static BTST).
    DataNoImm,
    /// Data modes except PC-relative and `#imm`.
    DataAlterable,
    /// Memory modes except PC-relative and `#imm`.
    MemoryAlterable,
    /// Every mode except PC-relative and `#imm`.
    Alterable,
    /// `(An)`, `d16(An)`, `d8(An,Xn)`, absolute, PC-relative.
    Control,
    /// Control modes plus `(An)+` (MOVEM memory-to-register).
    ControlOrPostInc,
    /// Alterable control modes plus `-(An)` (MOVEM register-to-memory).
    ControlAlterableOrPreDec,
}

/// Whether the EA field `mode`/`reg` (each `0..=7`) is in `class`.
///
/// Mode 7 with register 5-7 is reserved and in no class.
#[must_use]
pub const fn ea_allowed(class: EaClass, mode: u8, reg: u8) -> bool {
    let valid = mode < 7 || reg <= 4;
    let dn = mode == 0;
    let an = mode == 1;
    let imm = mode == 7 && reg == 4;
    let pc_rel = mode == 7 && (reg == 2 || reg == 3);
    let alterable = !pc_rel && !imm;
    let control = !dn && !an && mode != 3 && mode != 4 && !imm;
    valid
        && match class {
            EaClass::All => true,
            EaClass::Data => !an,
            EaClass::DataNoImm => !an && !imm,
            EaClass::DataAlterable => !an && alterable,
            EaClass::MemoryAlterable => !dn && !an && alterable,
            EaClass::Alterable => alterable,
            EaClass::Control => control,
            EaClass::ControlOrPostInc => control || mode == 3,
            EaClass::ControlAlterableOrPreDec => (control && alterable) || mode == 4,
        }
}

/// Class of the EA in bits 5-0 of `opcode` for the decoded `instr`, or
/// `None` if `instr` does not read those bits as an effective address.
///
/// Written without `matches!` or match guards so `verus/decode.rs` can
/// mirror it verbatim.
#[must_use]
pub const fn ea_class(instr: &Instruction, opcode: u16) -> Option<EaClass> {
    // Bit 8 picks the direction of two-operand ops: 0 = <ea>,Dn; 1 = Dn,<ea>.
    let to_ea = opcode & 0x0100 != 0;
    match instr {
        // The 68000 has no byte access to address registers.
        Instruction::Move(InstructionSize::Byte) | Instruction::Cmp(InstructionSize::Byte) => {
            Some(EaClass::Data)
        }
        Instruction::Move(_)
        | Instruction::MoveA(_)
        | Instruction::AddA(_)
        | Instruction::SubA(_)
        | Instruction::CmpA(_)
        | Instruction::Cmp(_) => Some(EaClass::All),
        Instruction::MulU
        | Instruction::MulS
        | Instruction::DivU
        | Instruction::DivS
        | Instruction::Chk
        | Instruction::MoveToSr
        | Instruction::MoveToCcr => Some(EaClass::Data),
        Instruction::Lea | Instruction::Pea | Instruction::Jmp | Instruction::Jsr => {
            Some(EaClass::Control)
        }
        Instruction::Add(InstructionSize::Byte) | Instruction::Sub(InstructionSize::Byte) => {
            if to_ea {
                Some(EaClass::MemoryAlterable)
            } else {
                Some(EaClass::Data)
            }
        }
        Instruction::Add(_) | Instruction::Sub(_) => {
            if to_ea {
                Some(EaClass::MemoryAlterable)
            } else {
                Some(EaClass::All)
            }
        }
        Instruction::And(_) | Instruction::Or(_) => {
            if to_ea {
                Some(EaClass::MemoryAlterable)
            } else {
                Some(EaClass::Data)
            }
        }
        Instruction::AddQ(InstructionSize::Byte) | Instruction::SubQ(InstructionSize::Byte) => {
            Some(EaClass::DataAlterable)
        }
        Instruction::AddQ(_) | Instruction::SubQ(_) => Some(EaClass::Alterable),
        Instruction::AddI(_)
        | Instruction::SubI(_)
        | Instruction::OrI(_)
        | Instruction::AndI(_)
        | Instruction::EorI(_)
        | Instruction::CmpI(_)
        | Instruction::Eor(_)
        | Instruction::Nbcd
        | Instruction::Tas
        | Instruction::Clr(_)
        | Instruction::Neg(_)
        | Instruction::NegX(_)
        | Instruction::Not(_)
        | Instruction::Tst(_)
        | Instruction::Scc
        | Instruction::MoveFromSr
        | Instruction::BChg
        | Instruction::BClr
        | Instruction::BSet => Some(EaClass::DataAlterable),
        Instruction::BTst => {
            // Dynamic BTST (bit 8 set) also reads #imm; static BTST cannot.
            if to_ea {
                Some(EaClass::Data)
            } else {
                Some(EaClass::DataNoImm)
            }
        }
        Instruction::ShiftMem => Some(EaClass::MemoryAlterable),
        Instruction::Movem(_) => {
            // Bit 10: 0 = registers to memory, 1 = memory to registers.
            if opcode & 0x0400 == 0 {
                Some(EaClass::ControlAlterableOrPreDec)
            } else {
                Some(EaClass::ControlOrPostInc)
            }
        }
        _ => None,
    }
}

// ── Main decoder ───────────────────────────────────────────────────────

/// Decodes a 68000 instruction from its first opcode word.
///
/// Returns the [`Instruction`] variant. Extension words (immediates,
/// displacements) are not consumed here — they're read during execution.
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
/// ```
#[must_use]
pub const fn decode(opcode: u16) -> Instruction {
    let instr = decode_fields(opcode);
    let mode = ((opcode >> 3) & 7) as u8;
    let reg = (opcode & 7) as u8;
    match ea_class(&instr, opcode) {
        Some(class) => {
            if ea_allowed(class, mode, reg) {
                instr
            } else {
                Instruction::Illegal
            }
        }
        None => instr,
    }
}

/// Decodes the operation from the opcode's fixed fields, before checking
/// that the effective address in bits 5-0 suits it.
const fn decode_fields(opcode: u16) -> Instruction {
    // An if-chain on the group nibble rather than range patterns so
    // `verus/decode.rs` can mirror it.
    let group = opcode >> 12;
    if group == 0x0 {
        decode_group0(opcode)
    } else if group <= 0x3 {
        decode_move(opcode)
    } else if group == 0x4 {
        decode_group4(opcode)
    } else if group == 0x5 {
        decode_group5(opcode)
    } else if group == 0x6 {
        decode_group6(opcode)
    } else if group == 0x7 {
        if opcode & 0x0100 == 0 {
            Instruction::MoveQ
        } else {
            Instruction::Illegal
        }
    } else if group == 0x8 {
        decode_group8(opcode)
    } else if group == 0x9 {
        decode_group9(opcode)
    } else if group == 0xA {
        Instruction::LineA
    } else if group == 0xB {
        decode_group_b(opcode)
    } else if group == 0xC {
        decode_group_c(opcode)
    } else if group == 0xD {
        decode_group_d(opcode)
    } else if group == 0xE {
        decode_group_e(opcode)
    } else {
        Instruction::LineF
    }
}

/// Group 0 (0000): Bit manipulation / MOVEP / Immediate operations.
const fn decode_group0(opcode: u16) -> Instruction {
    let hi_reg = ((opcode >> 9) & 7) as u8;

    // If bit 8 is set, this is a dynamic bit operation or MOVEP
    if opcode & 0x0100 != 0 {
        let mode = ((opcode >> 3) & 7) as u8;

        // MOVEP: mode == 001 (address register direct)
        if mode == 1 {
            let size = if opcode & 0x0040 != 0 {
                InstructionSize::Long
            } else {
                InstructionSize::Word
            };
            return Instruction::MoveP(size);
        }

        // Dynamic bit operations (bit number in register)
        return match (opcode >> 6) & 3 {
            0 => Instruction::BTst,
            1 => Instruction::BChg,
            2 => Instruction::BClr,
            3 => Instruction::BSet,
            _ => Instruction::Illegal,
        };
    }

    // Bit 8 is clear: immediate operations or static bit operations
    match hi_reg {
        0 => {
            // ORI
            let size_bits = ((opcode >> 6) & 3) as u8;
            // ORI to CCR: 0000 0000 0011 1100
            if opcode == 0x003C {
                return Instruction::OriCcr;
            }
            // ORI to SR: 0000 0000 0111 1100
            if opcode == 0x007C {
                return Instruction::OriSr;
            }
            match decode_size(size_bits) {
                Some(size) => Instruction::OrI(size),
                None => Instruction::Illegal,
            }
        }
        1 => {
            // ANDI
            if opcode == 0x023C {
                return Instruction::AndiCcr;
            }
            if opcode == 0x027C {
                return Instruction::AndiSr;
            }
            let size_bits = ((opcode >> 6) & 3) as u8;
            match decode_size(size_bits) {
                Some(size) => Instruction::AndI(size),
                None => Instruction::Illegal,
            }
        }
        2 => {
            // SUBI
            let size_bits = ((opcode >> 6) & 3) as u8;
            match decode_size(size_bits) {
                Some(size) => Instruction::SubI(size),
                None => Instruction::Illegal,
            }
        }
        3 => {
            // ADDI
            let size_bits = ((opcode >> 6) & 3) as u8;
            match decode_size(size_bits) {
                Some(size) => Instruction::AddI(size),
                None => Instruction::Illegal,
            }
        }
        4 => {
            // Static bit operations (bit number is immediate)
            match (opcode >> 6) & 3 {
                0 => Instruction::BTst,
                1 => Instruction::BChg,
                2 => Instruction::BClr,
                3 => Instruction::BSet,
                _ => Instruction::Illegal,
            }
        }
        5 => {
            // EORI
            if opcode == 0x0A3C {
                return Instruction::EoriCcr;
            }
            if opcode == 0x0A7C {
                return Instruction::EoriSr;
            }
            let size_bits = ((opcode >> 6) & 3) as u8;
            match decode_size(size_bits) {
                Some(size) => Instruction::EorI(size),
                None => Instruction::Illegal,
            }
        }
        6 => {
            // CMPI
            let size_bits = ((opcode >> 6) & 3) as u8;
            match decode_size(size_bits) {
                Some(size) => Instruction::CmpI(size),
                None => Instruction::Illegal,
            }
        }
        _ => Instruction::Illegal,
    }
}

/// Groups 1-3 (0001, 0010, 0011): MOVE / MOVEA.
const fn decode_move(opcode: u16) -> Instruction {
    let size_bits = ((opcode >> 12) & 3) as u8;
    let size = match decode_move_size(size_bits) {
        Some(s) => s,
        None => return Instruction::Illegal,
    };

    // Destination mode is bits 8-6
    let dst_mode = ((opcode >> 6) & 7) as u8;

    // MOVEA: destination mode == 001 (address register direct)
    // Only valid for word and long
    if dst_mode == 1 {
        match size {
            InstructionSize::Byte => return Instruction::Illegal,
            _ => return Instruction::MoveA(size),
        }
    }

    // MOVE's destination must be data alterable.
    let dst_reg = ((opcode >> 9) & 7) as u8;
    if !ea_allowed(EaClass::DataAlterable, dst_mode, dst_reg) {
        return Instruction::Illegal;
    }

    Instruction::Move(size)
}

/// Group 4 (0100): Miscellaneous.
const fn decode_group4(opcode: u16) -> Instruction {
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
    let ea_mode = ((opcode >> 3) & 7) as u8;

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

    // PEA: 0100 1000 01mm mrrr (mode != 000)
    if opcode & 0xFFC0 == 0x4840 && ea_mode != 0 {
        return Instruction::Pea;
    }

    // EXT.W: 0100 1000 1000 0rrr
    if opcode & 0xFFF8 == 0x4880 {
        return Instruction::Ext(InstructionSize::Word);
    }

    // EXT.L: 0100 1000 1100 0rrr
    if opcode & 0xFFF8 == 0x48C0 {
        return Instruction::Ext(InstructionSize::Long);
    }

    // MOVEM: 0100 1d00 1smm mrrr
    if opcode & 0xFB80 == 0x4880 {
        let size = if opcode & 0x0040 != 0 {
            InstructionSize::Long
        } else {
            InstructionSize::Word
        };
        return Instruction::Movem(size);
    }

    // LEA: 0100 rrr1 11mm mrrr
    if opcode & 0xF1C0 == 0x41C0 {
        return Instruction::Lea;
    }

    // JSR: 0100 1110 10mm mrrr
    if opcode & 0xFFC0 == 0x4E80 {
        return Instruction::Jsr;
    }

    // JMP: 0100 1110 11mm mrrr
    if opcode & 0xFFC0 == 0x4EC0 {
        return Instruction::Jmp;
    }

    // MOVE from SR: 0100 0000 11mm mrrr
    if opcode & 0xFFC0 == 0x40C0 {
        return Instruction::MoveFromSr;
    }

    // MOVE to CCR: 0100 0100 11mm mrrr
    if opcode & 0xFFC0 == 0x44C0 {
        return Instruction::MoveToCcr;
    }

    // MOVE to SR: 0100 0110 11mm mrrr
    if opcode & 0xFFC0 == 0x46C0 {
        return Instruction::MoveToSr;
    }

    // NEG: 0100 0100 ssmm mrrr
    if opcode & 0xFF00 == 0x4400 && bits_7_6 != 3 {
        let size_bits = ((opcode >> 6) & 3) as u8;
        return match decode_size(size_bits) {
            Some(size) => Instruction::Neg(size),
            None => Instruction::Illegal,
        };
    }

    // NEGX: 0100 0000 ssmm mrrr
    if opcode & 0xFF00 == 0x4000 && bits_7_6 != 3 {
        let size_bits = ((opcode >> 6) & 3) as u8;
        return match decode_size(size_bits) {
            Some(size) => Instruction::NegX(size),
            None => Instruction::Illegal,
        };
    }

    // CLR: 0100 0010 ssmm mrrr
    if opcode & 0xFF00 == 0x4200 && bits_7_6 != 3 {
        let size_bits = ((opcode >> 6) & 3) as u8;
        return match decode_size(size_bits) {
            Some(size) => Instruction::Clr(size),
            None => Instruction::Illegal,
        };
    }

    // NOT: 0100 0110 ssmm mrrr
    if opcode & 0xFF00 == 0x4600 && bits_7_6 != 3 {
        let size_bits = ((opcode >> 6) & 3) as u8;
        return match decode_size(size_bits) {
            Some(size) => Instruction::Not(size),
            None => Instruction::Illegal,
        };
    }

    // TAS: 0100 1010 11mm mrrr
    if opcode & 0xFFC0 == 0x4AC0 {
        return Instruction::Tas;
    }

    // TST: 0100 1010 ssmm mrrr
    if opcode & 0xFF00 == 0x4A00 {
        let size_bits = ((opcode >> 6) & 3) as u8;
        return match decode_size(size_bits) {
            Some(size) => Instruction::Tst(size),
            None => Instruction::Illegal,
        };
    }

    // NBCD: 0100 1000 00mm mrrr
    if opcode & 0xFFC0 == 0x4800 {
        return Instruction::Nbcd;
    }

    // CHK: 0100 rrr1 10mm mrrr
    if opcode & 0xF1C0 == 0x4180 {
        return Instruction::Chk;
    }

    Instruction::Illegal
}

/// Group 5 (0101): ADDQ / SUBQ / Scc / DBcc.
const fn decode_group5(opcode: u16) -> Instruction {
    let size_bits = ((opcode >> 6) & 3) as u8;

    // Scc / DBcc: size field = 11
    if size_bits == 3 {
        let ea_mode = ((opcode >> 3) & 7) as u8;
        // DBcc: mode = 001 (data register, but encoded specially)
        if ea_mode == 1 {
            return Instruction::DBcc;
        }
        return Instruction::Scc;
    }

    let size = match decode_size(size_bits) {
        Some(s) => s,
        None => return Instruction::Illegal,
    };

    // Bit 8: 0 = ADDQ, 1 = SUBQ
    if opcode & 0x0100 == 0 {
        Instruction::AddQ(size)
    } else {
        Instruction::SubQ(size)
    }
}

/// Group 6 (0110): Bcc / BRA / BSR.
const fn decode_group6(opcode: u16) -> Instruction {
    let condition = ((opcode >> 8) & 0xF) as u8;
    match condition {
        0 => Instruction::Bcc, // BRA (condition = 0000 = True)
        1 => Instruction::Bsr, // BSR (condition = 0001)
        _ => Instruction::Bcc, // All other Bcc
    }
}

/// Group 8 (1000): OR / DIVU / DIVS / SBCD.
const fn decode_group8(opcode: u16) -> Instruction {
    let opmode = ((opcode >> 6) & 7) as u8;
    let ea_mode = ((opcode >> 3) & 7) as u8;

    match opmode {
        // OR <ea>, Dn (byte/word/long)
        0 => Instruction::Or(InstructionSize::Byte),
        1 => Instruction::Or(InstructionSize::Word),
        2 => Instruction::Or(InstructionSize::Long),
        // DIVU: 1000 rrr0 11mm mrrr
        3 => Instruction::DivU,
        // OR Dn, <ea> / SBCD
        4 => {
            if ea_mode == 0 || ea_mode == 1 {
                // SBCD: 1000 rrr1 0000 mrrr (m=0: Dy,Dx  m=1: -(Ay),-(Ax))
                Instruction::Sbcd
            } else {
                Instruction::Or(InstructionSize::Byte)
            }
        }
        5 => Instruction::Or(InstructionSize::Word),
        6 => Instruction::Or(InstructionSize::Long),
        // DIVS: 1000 rrr1 11mm mrrr
        7 => Instruction::DivS,
        _ => Instruction::Illegal,
    }
}

/// Group 9 (1001): SUB / SUBA / SUBX.
const fn decode_group9(opcode: u16) -> Instruction {
    let opmode = ((opcode >> 6) & 7) as u8;
    let ea_mode = ((opcode >> 3) & 7) as u8;

    match opmode {
        // SUB <ea>, Dn
        0 => Instruction::Sub(InstructionSize::Byte),
        1 => Instruction::Sub(InstructionSize::Word),
        2 => Instruction::Sub(InstructionSize::Long),
        // SUBA.W
        3 => Instruction::SubA(InstructionSize::Word),
        // SUB Dn, <ea> / SUBX
        4 => {
            if ea_mode == 0 || ea_mode == 1 {
                Instruction::SubX(InstructionSize::Byte)
            } else {
                Instruction::Sub(InstructionSize::Byte)
            }
        }
        5 => {
            if ea_mode == 0 || ea_mode == 1 {
                Instruction::SubX(InstructionSize::Word)
            } else {
                Instruction::Sub(InstructionSize::Word)
            }
        }
        6 => {
            if ea_mode == 0 || ea_mode == 1 {
                Instruction::SubX(InstructionSize::Long)
            } else {
                Instruction::Sub(InstructionSize::Long)
            }
        }
        // SUBA.L
        7 => Instruction::SubA(InstructionSize::Long),
        _ => Instruction::Illegal,
    }
}

/// Group B (1011): CMP / CMPA / EOR / CMPM.
const fn decode_group_b(opcode: u16) -> Instruction {
    let opmode = ((opcode >> 6) & 7) as u8;
    let ea_mode = ((opcode >> 3) & 7) as u8;

    match opmode {
        // CMP <ea>, Dn
        0 => Instruction::Cmp(InstructionSize::Byte),
        1 => Instruction::Cmp(InstructionSize::Word),
        2 => Instruction::Cmp(InstructionSize::Long),
        // CMPA.W
        3 => Instruction::CmpA(InstructionSize::Word),
        // EOR Dn, <ea> / CMPM
        4 => {
            if ea_mode == 1 {
                Instruction::CmpM(InstructionSize::Byte)
            } else {
                Instruction::Eor(InstructionSize::Byte)
            }
        }
        5 => {
            if ea_mode == 1 {
                Instruction::CmpM(InstructionSize::Word)
            } else {
                Instruction::Eor(InstructionSize::Word)
            }
        }
        6 => {
            if ea_mode == 1 {
                Instruction::CmpM(InstructionSize::Long)
            } else {
                Instruction::Eor(InstructionSize::Long)
            }
        }
        // CMPA.L
        7 => Instruction::CmpA(InstructionSize::Long),
        _ => Instruction::Illegal,
    }
}

/// Group C (1100): AND / MULU / MULS / EXG / ABCD.
const fn decode_group_c(opcode: u16) -> Instruction {
    let opmode = ((opcode >> 6) & 7) as u8;
    let ea_mode = ((opcode >> 3) & 7) as u8;

    match opmode {
        // AND <ea>, Dn
        0 => Instruction::And(InstructionSize::Byte),
        1 => Instruction::And(InstructionSize::Word),
        2 => Instruction::And(InstructionSize::Long),
        // MULU
        3 => Instruction::MulU,
        // AND Dn, <ea> / ABCD / EXG
        4 => {
            if ea_mode == 0 || ea_mode == 1 {
                // ABCD: 1100 rrr1 0000 mrrr (m=0: Dy,Dx  m=1: -(Ay),-(Ax))
                Instruction::Abcd
            } else {
                Instruction::And(InstructionSize::Byte)
            }
        }
        5 => {
            if ea_mode == 0 || ea_mode == 1 {
                // EXG
                Instruction::Exg
            } else {
                Instruction::And(InstructionSize::Word)
            }
        }
        6 => {
            if ea_mode == 1 {
                // EXG Dn, An
                Instruction::Exg
            } else {
                Instruction::And(InstructionSize::Long)
            }
        }
        // MULS
        7 => Instruction::MulS,
        _ => Instruction::Illegal,
    }
}

/// Group D (1101): ADD / ADDA / ADDX.
const fn decode_group_d(opcode: u16) -> Instruction {
    let opmode = ((opcode >> 6) & 7) as u8;
    let ea_mode = ((opcode >> 3) & 7) as u8;

    match opmode {
        // ADD <ea>, Dn
        0 => Instruction::Add(InstructionSize::Byte),
        1 => Instruction::Add(InstructionSize::Word),
        2 => Instruction::Add(InstructionSize::Long),
        // ADDA.W
        3 => Instruction::AddA(InstructionSize::Word),
        // ADD Dn, <ea> / ADDX
        4 => {
            if ea_mode == 0 || ea_mode == 1 {
                Instruction::AddX(InstructionSize::Byte)
            } else {
                Instruction::Add(InstructionSize::Byte)
            }
        }
        5 => {
            if ea_mode == 0 || ea_mode == 1 {
                Instruction::AddX(InstructionSize::Word)
            } else {
                Instruction::Add(InstructionSize::Word)
            }
        }
        6 => {
            if ea_mode == 0 || ea_mode == 1 {
                Instruction::AddX(InstructionSize::Long)
            } else {
                Instruction::Add(InstructionSize::Long)
            }
        }
        // ADDA.L
        7 => Instruction::AddA(InstructionSize::Long),
        _ => Instruction::Illegal,
    }
}

/// Group E (1110): Shift / Rotate.
const fn decode_group_e(opcode: u16) -> Instruction {
    let size_bits = ((opcode >> 6) & 3) as u8;

    // Memory shifts: size == 11, single word ea
    if size_bits == 3 {
        // Bit 11 set is the 68020 bit-field group; only shift types 0-3 exist.
        if opcode & 0x0800 != 0 {
            return Instruction::Illegal;
        }
        return Instruction::ShiftMem;
    }

    let size = match decode_size(size_bits) {
        Some(s) => s,
        None => return Instruction::Illegal,
    };

    // Register shifts: type is bits 4-3
    let shift_type = ((opcode >> 3) & 3) as u8;
    match shift_type {
        0 => Instruction::Asd(size),
        1 => Instruction::Lsd(size),
        2 => Instruction::Roxd(size),
        3 => Instruction::Rod(size),
        _ => Instruction::Illegal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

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

    // === Effective-address validity (MC68000 PRM, per-instruction EA tables) ===

    /// Opcodes whose EA field names a mode the instruction does not accept.
    /// A real 68000 takes the illegal-instruction exception on every one.
    const INVALID_EA: &[(u16, &str)] = &[
        (0x103D, "MOVE.B reserved mode 7/5"),
        (0x303F, "MOVE.W reserved mode 7/7"),
        (0x13C8, "MOVE.B An source"),
        (0x35C0, "MOVE.W to d16(PC)"),
        (0x39C0, "MOVE.W to #imm"),
        (0x3048 | 0x003D, "MOVEA.W reserved mode 7/5"),
        (0x41C0, "LEA Dn"),
        (0x41D8, "LEA (An)+"),
        (0x4EE0, "JMP -(An)"),
        (0x4848, "PEA An"),
        (0x4248, "CLR An"),
        (0x427C, "CLR #imm"),
        (0x4A48, "TST An"),
        (0x4AFB, "TST.B d8(PC,Xn) (68020+ only)"),
        (0x4AFC, "TAS #imm (ILLEGAL)"),
        (0x4808, "NBCD An"),
        (0x4188, "CHK An"),
        (0x40FA, "MOVE from SR to d16(PC)"),
        (0x46C8, "MOVE to SR from An"),
        (0x5208, "ADDQ.B to An"),
        (0x50FC, "Scc #imm"),
        (0xD008, "ADD.B An,Dn"),
        (0xD17C, "ADD.W Dn,#imm"),
        (0xB008, "CMP.B An,Dn"),
        (0xB17A, "EOR.W Dn,d16(PC)"),
        (0xC048, "AND.W An,Dn"),
        (0xC380, "AND.L Dn,Dn (destination form)"),
        (0x8340, "OR.W Dn,Dn (destination form)"),
        (0xC0C8, "MULU An"),
        (0x067A, "ADDI.W to d16(PC)"),
        (0x00BC, "ORI.L to #imm"),
        (0x083C, "BTST #n,#imm"),
        (0x01FA, "BSET Dn,d16(PC)"),
        (0x0848, "BCHG #n,An"),
        (0xE0C0, "ASR (memory) Dn"),
        (0xE8D0, "memory shift with bit 11 set"),
        (0x4898, "MOVEM.W regs,(An)+"),
        (0x48BA, "MOVEM.W regs,d16(PC)"),
        (0x4CA0, "MOVEM.W -(An),regs"),
        (0x4C80, "MOVEM.W Dn,regs"),
    ];

    /// Neighbours of the opcodes above that the 68000 does accept.
    const VALID_EA: &[(u16, Instruction)] = &[
        (0x103C, Instruction::Move(InstructionSize::Byte)),
        (0x33C8, Instruction::Move(InstructionSize::Word)),
        (0x307C, Instruction::MoveA(InstructionSize::Word)),
        (0x41D0, Instruction::Lea),
        (0x41FA, Instruction::Lea),
        (0x4EBA, Instruction::Jsr),
        (0x4878, Instruction::Pea),
        (0x4258, Instruction::Clr(InstructionSize::Word)),
        (0x44FC, Instruction::MoveToCcr),
        (0x46FC, Instruction::MoveToSr),
        (0x5248, Instruction::AddQ(InstructionSize::Word)),
        (0x50F9, Instruction::Scc),
        (0xD048, Instruction::Add(InstructionSize::Word)),
        (0xD07C, Instruction::Add(InstructionSize::Word)),
        (0xD150, Instruction::Add(InstructionSize::Word)),
        (0xD340, Instruction::AddX(InstructionSize::Word)),
        (0xB0C8, Instruction::CmpA(InstructionSize::Word)),
        (0xB048, Instruction::Cmp(InstructionSize::Word)),
        (0xB148, Instruction::CmpM(InstructionSize::Word)),
        (0xB141, Instruction::Eor(InstructionSize::Word)),
        (0x91FC, Instruction::SubA(InstructionSize::Long)),
        (0xC0FC, Instruction::MulU),
        (0xC348, Instruction::Exg),
        (0xC388, Instruction::Exg),
        (0x013C, Instruction::BTst),
        (0x013A, Instruction::BTst),
        (0x083A, Instruction::BTst),
        (0x0840, Instruction::BChg),
        (0xE1D0, Instruction::ShiftMem),
        (0xE6F9, Instruction::ShiftMem),
        (0x4C98, Instruction::Movem(InstructionSize::Word)),
        (0x4CBA, Instruction::Movem(InstructionSize::Word)),
        (0x48A0, Instruction::Movem(InstructionSize::Word)),
        (0x0A3C, Instruction::EoriCcr),
        (0x4AB9, Instruction::Tst(InstructionSize::Long)),
    ];

    #[test]
    fn invalid_effective_addresses_are_illegal() {
        for &(op, what) in INVALID_EA {
            assert_eq!(decode(op), Instruction::Illegal, "{op:#06X} {what}");
        }
    }

    #[test]
    fn valid_effective_addresses_still_decode() {
        for &(op, want) in VALID_EA {
            assert_eq!(decode(op), want, "{op:#06X}");
        }
    }

    /// Instructions whose low six bits are *not* an effective address.
    fn has_no_ea_field(i: Instruction) -> bool {
        use Instruction as I;
        matches!(
            i,
            I::MoveQ
                | I::Bcc
                | I::Bsr
                | I::DBcc
                | I::Trap
                | I::Link
                | I::Unlk
                | I::MoveUsp
                | I::Swap
                | I::Ext(_)
                | I::Exg
                | I::Abcd
                | I::Sbcd
                | I::AddX(_)
                | I::SubX(_)
                | I::CmpM(_)
                | I::MoveP(_)
                | I::Asd(_)
                | I::Lsd(_)
                | I::Rod(_)
                | I::Roxd(_)
                | I::Nop
                | I::Stop
                | I::ResetInstr
                | I::Rte
                | I::Rts
                | I::Rtr
                | I::TrapV
                | I::OriCcr
                | I::OriSr
                | I::AndiCcr
                | I::AndiSr
                | I::EoriCcr
                | I::EoriSr
                | I::LineA
                | I::LineF
                | I::Illegal
        )
    }

    /// The opcode groups (bits 15-12) an instruction may be decoded from.
    fn groups_of(i: Instruction) -> &'static [u16] {
        use Instruction as I;
        match i {
            I::Move(_) | I::MoveA(_) => &[1, 2, 3],
            I::MoveQ => &[7],
            I::Bcc | I::Bsr => &[6],
            I::AddQ(_) | I::SubQ(_) | I::Scc | I::DBcc => &[5],
            I::Or(_) | I::DivU | I::DivS | I::Sbcd => &[8],
            I::Sub(_) | I::SubA(_) | I::SubX(_) => &[9],
            I::Cmp(_) | I::CmpA(_) | I::CmpM(_) | I::Eor(_) => &[0xB],
            I::And(_) | I::MulU | I::MulS | I::Abcd | I::Exg => &[0xC],
            I::Add(_) | I::AddA(_) | I::AddX(_) => &[0xD],
            I::Asd(_) | I::Lsd(_) | I::Rod(_) | I::Roxd(_) | I::ShiftMem => &[0xE],
            I::LineA => &[0xA],
            I::LineF => &[0xF],
            I::OrI(_)
            | I::AndI(_)
            | I::SubI(_)
            | I::AddI(_)
            | I::EorI(_)
            | I::CmpI(_)
            | I::BTst
            | I::BChg
            | I::BClr
            | I::BSet
            | I::MoveP(_)
            | I::OriCcr
            | I::OriSr
            | I::AndiCcr
            | I::AndiSr
            | I::EoriCcr
            | I::EoriSr => &[0],
            I::Illegal => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0xA, 0xB, 0xC, 0xD, 0xE, 0xF],
            _ => &[4],
        }
    }

    /// Size, if any, carried by a decoded instruction.
    fn size_of(i: Instruction) -> Option<InstructionSize> {
        use Instruction as I;
        match i {
            I::Move(s)
            | I::MoveA(s)
            | I::Add(s)
            | I::AddA(s)
            | I::AddI(s)
            | I::AddQ(s)
            | I::AddX(s)
            | I::Sub(s)
            | I::SubA(s)
            | I::SubI(s)
            | I::SubQ(s)
            | I::SubX(s)
            | I::Clr(s)
            | I::Neg(s)
            | I::NegX(s)
            | I::Ext(s)
            | I::And(s)
            | I::AndI(s)
            | I::Or(s)
            | I::OrI(s)
            | I::Eor(s)
            | I::EorI(s)
            | I::Not(s)
            | I::Asd(s)
            | I::Lsd(s)
            | I::Rod(s)
            | I::Roxd(s)
            | I::Cmp(s)
            | I::CmpA(s)
            | I::CmpI(s)
            | I::CmpM(s)
            | I::Tst(s)
            | I::Movem(s)
            | I::MoveP(s) => Some(s),
            _ => None,
        }
    }

    /// `ea_allowed` against the PRM's addressing-category tables, for every
    /// class and every one of the 64 EA encodings.
    #[test]
    fn ea_allowed_matches_prm_categories() {
        // Mode indices: Dn An (An) (An)+ -(An) d16(An) d8(An,Xn) abs.W abs.L
        // d16(PC) d8(PC,Xn) #imm.
        let table: [(EaClass, &[u8]); 9] = [
            (EaClass::All, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
            (EaClass::Data, &[0, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
            (EaClass::DataNoImm, &[0, 2, 3, 4, 5, 6, 7, 8, 9, 10]),
            (EaClass::DataAlterable, &[0, 2, 3, 4, 5, 6, 7, 8]),
            (EaClass::MemoryAlterable, &[2, 3, 4, 5, 6, 7, 8]),
            (EaClass::Alterable, &[0, 1, 2, 3, 4, 5, 6, 7, 8]),
            (EaClass::Control, &[2, 5, 6, 7, 8, 9, 10]),
            (EaClass::ControlOrPostInc, &[2, 3, 5, 6, 7, 8, 9, 10]),
            (EaClass::ControlAlterableOrPreDec, &[2, 4, 5, 6, 7, 8]),
        ];
        for (class, admitted) in table {
            for mode in 0..8u8 {
                for reg in 0..8u8 {
                    let index = if mode < 7 {
                        Some(mode)
                    } else if reg <= 4 {
                        Some(7 + reg)
                    } else {
                        None
                    };
                    let want = index.is_some_and(|i| admitted.contains(&i));
                    assert_eq!(
                        ea_allowed(class, mode, reg),
                        want,
                        "{class:?} mode {mode} reg {reg}"
                    );
                }
            }
        }
    }

    proptest! {
        /// Line A / line F are exactly the 0xAxxx / 0xFxxx opcodes.
        #[test]
        fn line_traps_are_exactly_their_groups(op: u16) {
            prop_assert_eq!(decode(op) == Instruction::LineA, op >> 12 == 0xA);
            prop_assert_eq!(decode(op) == Instruction::LineF, op >> 12 == 0xF);
        }

        /// A decoded instruction always comes from its own opcode group.
        #[test]
        fn decoded_instruction_belongs_to_its_group(op: u16) {
            let i = decode(op);
            prop_assert!(groups_of(i).contains(&(op >> 12)), "{:#06X} -> {:?}", op, i);
        }

        /// The reserved EA encodings (mode 7, register 5-7) never reach an
        /// instruction that reads its low six bits as an effective address.
        #[test]
        fn reserved_ea_is_never_accepted(op: u16) {
            let i = decode(op);
            if op & 0x3F >= 0x3D && !has_no_ea_field(i) {
                prop_assert!(false, "{:#06X} -> {:?}", op, i);
            }
            if matches!(i, Instruction::Move(_) | Instruction::MoveA(_)) {
                // MOVE's destination field (reg 11-9, mode 8-6) only takes
                // data-alterable modes: never mode 7 beyond abs.L.
                let (dst_mode, dst_reg) = ((op >> 6) & 7, (op >> 9) & 7);
                prop_assert!(!(dst_mode == 7 && dst_reg > 1), "{:#06X} -> {:?}", op, i);
            }
        }

        /// Byte operations never take An as an operand: the 68000 has no
        /// byte access to address registers.
        #[test]
        fn byte_ops_never_address_an(op: u16) {
            let i = decode(op);
            if size_of(i) == Some(InstructionSize::Byte) && !has_no_ea_field(i) {
                prop_assert_ne!((op >> 3) & 7, 1, "{:#06X} -> {:?}", op, i);
            }
        }

        /// MOVE / MOVEA take their size from bits 13-12 (01 = byte,
        /// 11 = word, 10 = long).
        #[test]
        fn move_size_comes_from_bits_13_12(op in 0x1000u16..0x4000) {
            let want = match op >> 12 {
                1 => InstructionSize::Byte,
                3 => InstructionSize::Word,
                _ => InstructionSize::Long,
            };
            if let Some(s) = size_of(decode(op)) {
                prop_assert_eq!(s, want);
            }
        }

        /// Two-operand groups 8, 9, B, C, D take their size from opmode
        /// bits 7-6 (00 = byte, 01 = word, 10 = long); for the address
        /// forms (opmode x11) bit 8 picks word or long.
        #[test]
        fn binop_size_comes_from_opmode(hi in 0usize..5, low: u16) {
            let op = ([0x8u16, 0x9, 0xB, 0xC, 0xD][hi] << 12) | (low & 0x0FFF);
            let opmode = (op >> 6) & 7;
            let want = match opmode {
                0 | 4 => InstructionSize::Byte,
                1 | 5 | 3 => InstructionSize::Word,
                _ => InstructionSize::Long,
            };
            if let Some(s) = size_of(decode(op)) {
                prop_assert_eq!(s, want, "{:#06X}", op);
            }
        }
    }
}
