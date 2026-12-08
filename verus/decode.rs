//! Verus specification and proof of the 68000 instruction decoder.
//!
//! This file mirrors `crates/genesoxide-core/src/cpu/decode.rs` (same types,
//! same decoding code; only `AddressingMode`/`decode_ea`, which the proof
//! does not need, are left out) so its executable functions are checked
//! against the specs below. It proves, for all 65,536 opcode words:
//!
//! * line A / line F traps are exactly the `0xAxxx` / `0xFxxx` opcodes;
//! * every decoded instruction comes from its own opcode group (bits 15-12),
//!   so no group's decoder can claim another group's encodings;
//! * every accepted instruction's effective address (bits 5-0, and MOVE's
//!   destination in bits 11-6) is in the addressing category the MC68000
//!   Programmer's Reference Manual allows for it; every other encoding,
//!   including the reserved mode 7 / register 5-7, decodes as `Illegal`.
//!
//! The EA categories are stated independently of the decoder, as index
//! tables over the twelve addressing modes (`ea_index`, `class_admits`), and
//! `ea_allowed` is proved equal to them.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code, then regenerate the mirrored part with
//! `scripts/mirror-verus-decode.py` (CI checks it is current).
//!
//! Run with: `verus verus/decode.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

/// Index of an EA encoding among the 68000's twelve addressing modes, or
/// -1 for the reserved encodings (mode 7, register 5-7):
///
/// | idx | mode        | idx | mode           |
/// |-----|-------------|-----|----------------|
/// | 0   | `Dn`        | 6   | `d8(An,Xn)`    |
/// | 1   | `An`        | 7   | `(xxx).W`      |
/// | 2   | `(An)`      | 8   | `(xxx).L`      |
/// | 3   | `(An)+`     | 9   | `d16(PC)`      |
/// | 4   | `-(An)`     | 10  | `d8(PC,Xn)`    |
/// | 5   | `d16(An)`   | 11  | `#imm`         |
pub open spec fn ea_index(mode: u8, reg: u8) -> int {
    if mode < 7 {
        mode as int
    } else if reg <= 4 {
        7 + reg as int
    } else {
        -1
    }
}

/// The PRM's addressing categories, as sets of mode indices.
pub open spec fn class_admits(class: EaClass, i: int) -> bool {
    match class {
        EaClass::All => 0 <= i <= 11,
        EaClass::Data => i == 0 || 2 <= i <= 11,
        EaClass::DataNoImm => i == 0 || 2 <= i <= 10,
        EaClass::DataAlterable => i == 0 || 2 <= i <= 8,
        EaClass::MemoryAlterable => 2 <= i <= 8,
        EaClass::Alterable => 0 <= i <= 8,
        EaClass::Control => i == 2 || 5 <= i <= 10,
        EaClass::ControlOrPostInc => i == 2 || i == 3 || 5 <= i <= 10,
        EaClass::ControlAlterableOrPreDec => i == 2 || i == 4 || 5 <= i <= 8,
    }
}

/// The opcode groups (bits 15-12) each instruction is encoded in.
pub open spec fn in_group(i: Instruction, g: u16) -> bool {
    match i {
        Instruction::Move(_) | Instruction::MoveA(_) => 1 <= g <= 3,
        Instruction::MoveQ => g == 7,
        Instruction::Bcc | Instruction::Bsr => g == 6,
        Instruction::AddQ(_) | Instruction::SubQ(_) | Instruction::Scc | Instruction::DBcc => g == 5,
        Instruction::Or(_) | Instruction::DivU | Instruction::DivS | Instruction::Sbcd => g == 8,
        Instruction::Sub(_) | Instruction::SubA(_) | Instruction::SubX(_) => g == 9,
        Instruction::Cmp(_) | Instruction::CmpA(_) | Instruction::CmpM(_) | Instruction::Eor(_) => g
            == 0xB,
        Instruction::And(_) | Instruction::MulU | Instruction::MulS | Instruction::Abcd
        | Instruction::Exg => g == 0xC,
        Instruction::Add(_) | Instruction::AddA(_) | Instruction::AddX(_) => g == 0xD,
        Instruction::Asd(_) | Instruction::Lsd(_) | Instruction::Rod(_) | Instruction::Roxd(_)
        | Instruction::ShiftMem => g == 0xE,
        Instruction::LineA => g == 0xA,
        Instruction::LineF => g == 0xF,
        Instruction::OrI(_) | Instruction::AndI(_) | Instruction::SubI(_) | Instruction::AddI(_)
        | Instruction::EorI(_) | Instruction::CmpI(_) | Instruction::BTst | Instruction::BChg
        | Instruction::BClr | Instruction::BSet | Instruction::MoveP(_) | Instruction::OriCcr
        | Instruction::OriSr | Instruction::AndiCcr | Instruction::AndiSr | Instruction::EoriCcr
        | Instruction::EoriSr => g == 0,
        Instruction::Illegal => true,
        _ => g == 4,
    }
}

/// The EA in bits 5-0 is in the category the instruction allows.
pub open spec fn ea_ok(i: Instruction, opcode: u16) -> bool {
    match ea_class_spec(i, opcode) {
        Some(class) => class_admits(
            class,
            ea_index(((opcode >> 3u16) & 7u16) as u8, (opcode & 7u16) as u8),
        ),
        None => true,
    }
}

/// MOVE's destination (mode in bits 8-6, register in bits 11-9) is data
/// alterable.
pub open spec fn move_dst_ok(i: Instruction, opcode: u16) -> bool {
    match i {
        Instruction::Move(_) => class_admits(
            EaClass::DataAlterable,
            ea_index(((opcode >> 6u16) & 7u16) as u8, ((opcode >> 9u16) & 7u16) as u8),
        ),
        _ => true,
    }
}

// ── Mirrored from cpu/decode.rs by scripts/mirror-verus-decode.py; do not edit below. ──

pub open spec fn ea_class_spec(instr: Instruction, opcode: u16) -> Option<EaClass> {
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

pub enum InstructionSize {
    Byte,
    Word,
    Long,
}

pub enum Instruction {
    // === Data Movement ===
    Move(InstructionSize),
    MoveA(InstructionSize),
    MoveQ,
    Lea,
    Pea,

    // === Arithmetic ===
    Add(InstructionSize),
    AddA(InstructionSize),
    AddI(InstructionSize),
    AddQ(InstructionSize),
    AddX(InstructionSize),
    Sub(InstructionSize),
    SubA(InstructionSize),
    SubI(InstructionSize),
    SubQ(InstructionSize),
    SubX(InstructionSize),
    MulU,
    MulS,
    DivU,
    DivS,
    Abcd,
    Sbcd,
    Nbcd,
    Chk,
    Tas,
    Clr(InstructionSize),
    Neg(InstructionSize),
    NegX(InstructionSize),
    Ext(InstructionSize),

    // === Logic ===
    And(InstructionSize),
    AndI(InstructionSize),
    Or(InstructionSize),
    OrI(InstructionSize),
    Eor(InstructionSize),
    EorI(InstructionSize),
    Not(InstructionSize),

    // === Shift/Rotate ===
    Asd(InstructionSize),
    Lsd(InstructionSize),
    Rod(InstructionSize),
    Roxd(InstructionSize),
    ShiftMem,

    // === Bit Manipulation ===
    BTst,
    BSet,
    BClr,
    BChg,

    // === Compare ===
    Cmp(InstructionSize),
    CmpA(InstructionSize),
    CmpI(InstructionSize),
    CmpM(InstructionSize),
    Tst(InstructionSize),

    // === Branch ===
    Bcc,
    DBcc,
    Scc,

    // === Jump/Subroutine ===
    Jmp,
    Jsr,
    Bsr,
    Rts,
    Rte,
    Rtr,

    // === Stack ===
    Link,
    Unlk,
    Movem(InstructionSize),

    // === System ===
    Nop,
    Stop,
    ResetInstr,
    Trap,
    TrapV,
    AndiCcr,
    AndiSr,
    OriCcr,
    OriSr,
    EoriCcr,
    EoriSr,
    MoveToSr,
    MoveFromSr,
    MoveToCcr,
    MoveUsp,
    Swap,
    Exg,
    MoveP(InstructionSize),

    LineA,
    LineF,
    Illegal,
}

// ── Helpers for extracting fields from opcode ──────────────────────────

pub fn decode_size(bits: u8) -> Option<InstructionSize> {
    match bits {
        0 => Some(InstructionSize::Byte),
        1 => Some(InstructionSize::Word),
        2 => Some(InstructionSize::Long),
        _ => None,
    }
}

fn decode_move_size(bits: u8) -> Option<InstructionSize> {
    match bits {
        1 => Some(InstructionSize::Byte),
        3 => Some(InstructionSize::Word),
        2 => Some(InstructionSize::Long),
        _ => None,
    }
}

// ── Effective-address validity ─────────────────────────────────────────

pub enum EaClass {
    All,
    Data,
    DataNoImm,
    DataAlterable,
    MemoryAlterable,
    Alterable,
    Control,
    ControlOrPostInc,
    ControlAlterableOrPreDec,
}

pub fn ea_allowed(class: EaClass, mode: u8, reg: u8) -> (r: bool)
    requires
        mode < 8,
        reg < 8,
    ensures
        r == class_admits(class, ea_index(mode, reg)),
{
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

pub fn ea_class(instr: &Instruction, opcode: u16) -> (r: Option<EaClass>)
    ensures
        r == ea_class_spec(*instr, opcode),
{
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

pub fn decode(opcode: u16) -> (r: Instruction)
    ensures
        (r == Instruction::LineA) <==> opcode >> 12u16 == 0xA,
        (r == Instruction::LineF) <==> opcode >> 12u16 == 0xF,
        in_group(r, opcode >> 12u16),
        ea_ok(r, opcode),
        move_dst_ok(r, opcode),
{
    let instr = decode_fields(opcode);
    let mode = ((opcode >> 3u16) & 7) as u8;
    let reg = (opcode & 7) as u8;
    assert((opcode >> 3u16) & 7u16 <= 7u16) by (bit_vector);
    assert(opcode & 7u16 <= 7u16) by (bit_vector);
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

fn decode_fields(opcode: u16) -> (r: Instruction)
    ensures
        (r == Instruction::LineA) <==> opcode >> 12u16 == 0xA,
        (r == Instruction::LineF) <==> opcode >> 12u16 == 0xF,
        in_group(r, opcode >> 12u16),
        move_dst_ok(r, opcode),
{
    // An if-chain on the group nibble rather than range patterns so
    // `verus/decode.rs` can mirror it.
    let group = opcode >> 12u16;
    assert(opcode >> 12u16 <= 15u16) by (bit_vector);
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

fn decode_group0(opcode: u16) -> (r: Instruction)
    ensures
        in_group(r, 0),
{
    let hi_reg = ((opcode >> 9u16) & 7) as u8;

    // If bit 8 is set, this is a dynamic bit operation or MOVEP
    if opcode & 0x0100 != 0 {
        let mode = ((opcode >> 3u16) & 7) as u8;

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
        return match (opcode >> 6u16) & 3 {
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
            let size_bits = ((opcode >> 6u16) & 3) as u8;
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
            let size_bits = ((opcode >> 6u16) & 3) as u8;
            match decode_size(size_bits) {
                Some(size) => Instruction::AndI(size),
                None => Instruction::Illegal,
            }
        }
        2 => {
            // SUBI
            let size_bits = ((opcode >> 6u16) & 3) as u8;
            match decode_size(size_bits) {
                Some(size) => Instruction::SubI(size),
                None => Instruction::Illegal,
            }
        }
        3 => {
            // ADDI
            let size_bits = ((opcode >> 6u16) & 3) as u8;
            match decode_size(size_bits) {
                Some(size) => Instruction::AddI(size),
                None => Instruction::Illegal,
            }
        }
        4 => {
            // Static bit operations (bit number is immediate)
            match (opcode >> 6u16) & 3 {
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
            let size_bits = ((opcode >> 6u16) & 3) as u8;
            match decode_size(size_bits) {
                Some(size) => Instruction::EorI(size),
                None => Instruction::Illegal,
            }
        }
        6 => {
            // CMPI
            let size_bits = ((opcode >> 6u16) & 3) as u8;
            match decode_size(size_bits) {
                Some(size) => Instruction::CmpI(size),
                None => Instruction::Illegal,
            }
        }
        _ => Instruction::Illegal,
    }
}

fn decode_move(opcode: u16) -> (r: Instruction)
    requires
        1 <= opcode >> 12u16 <= 3,
    ensures
        in_group(r, opcode >> 12u16),
        move_dst_ok(r, opcode),
{
    let size_bits = ((opcode >> 12u16) & 3) as u8;
    let size = match decode_move_size(size_bits) {
        Some(s) => s,
        None => return Instruction::Illegal,
    };

    // Destination mode is bits 8-6
    let dst_mode = ((opcode >> 6u16) & 7) as u8;

    // MOVEA: destination mode == 001 (address register direct)
    // Only valid for word and long
    if dst_mode == 1 {
        match size {
            InstructionSize::Byte => return Instruction::Illegal,
            _ => return Instruction::MoveA(size),
        }
    }

    // MOVE's destination must be data alterable.
    let dst_reg = ((opcode >> 9u16) & 7) as u8;
    assert((opcode >> 6u16) & 7u16 <= 7u16) by (bit_vector);
    assert((opcode >> 9u16) & 7u16 <= 7u16) by (bit_vector);
    if !ea_allowed(EaClass::DataAlterable, dst_mode, dst_reg) {
        return Instruction::Illegal;
    }

    Instruction::Move(size)
}

fn decode_group4(opcode: u16) -> (r: Instruction)
    ensures
        in_group(r, 4),
{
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

    let bits_7_6 = (opcode >> 6u16) & 3;
    let ea_mode = ((opcode >> 3u16) & 7) as u8;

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
        let size_bits = ((opcode >> 6u16) & 3) as u8;
        return match decode_size(size_bits) {
            Some(size) => Instruction::Neg(size),
            None => Instruction::Illegal,
        };
    }

    // NEGX: 0100 0000 ssmm mrrr
    if opcode & 0xFF00 == 0x4000 && bits_7_6 != 3 {
        let size_bits = ((opcode >> 6u16) & 3) as u8;
        return match decode_size(size_bits) {
            Some(size) => Instruction::NegX(size),
            None => Instruction::Illegal,
        };
    }

    // CLR: 0100 0010 ssmm mrrr
    if opcode & 0xFF00 == 0x4200 && bits_7_6 != 3 {
        let size_bits = ((opcode >> 6u16) & 3) as u8;
        return match decode_size(size_bits) {
            Some(size) => Instruction::Clr(size),
            None => Instruction::Illegal,
        };
    }

    // NOT: 0100 0110 ssmm mrrr
    if opcode & 0xFF00 == 0x4600 && bits_7_6 != 3 {
        let size_bits = ((opcode >> 6u16) & 3) as u8;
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
        let size_bits = ((opcode >> 6u16) & 3) as u8;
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

fn decode_group5(opcode: u16) -> (r: Instruction)
    ensures
        in_group(r, 5),
{
    let size_bits = ((opcode >> 6u16) & 3) as u8;

    // Scc / DBcc: size field = 11
    if size_bits == 3 {
        let ea_mode = ((opcode >> 3u16) & 7) as u8;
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

fn decode_group6(opcode: u16) -> (r: Instruction)
    ensures
        in_group(r, 6),
{
    let condition = ((opcode >> 8u16) & 0xF) as u8;
    match condition {
        0 => Instruction::Bcc, // BRA (condition = 0000 = True)
        1 => Instruction::Bsr, // BSR (condition = 0001)
        _ => Instruction::Bcc, // All other Bcc
    }
}

fn decode_group8(opcode: u16) -> (r: Instruction)
    ensures
        in_group(r, 8),
{
    let opmode = ((opcode >> 6u16) & 7) as u8;
    let ea_mode = ((opcode >> 3u16) & 7) as u8;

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

fn decode_group9(opcode: u16) -> (r: Instruction)
    ensures
        in_group(r, 9),
{
    let opmode = ((opcode >> 6u16) & 7) as u8;
    let ea_mode = ((opcode >> 3u16) & 7) as u8;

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

fn decode_group_b(opcode: u16) -> (r: Instruction)
    ensures
        in_group(r, 0xB),
{
    let opmode = ((opcode >> 6u16) & 7) as u8;
    let ea_mode = ((opcode >> 3u16) & 7) as u8;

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

fn decode_group_c(opcode: u16) -> (r: Instruction)
    ensures
        in_group(r, 0xC),
{
    let opmode = ((opcode >> 6u16) & 7) as u8;
    let ea_mode = ((opcode >> 3u16) & 7) as u8;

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

fn decode_group_d(opcode: u16) -> (r: Instruction)
    ensures
        in_group(r, 0xD),
{
    let opmode = ((opcode >> 6u16) & 7) as u8;
    let ea_mode = ((opcode >> 3u16) & 7) as u8;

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

fn decode_group_e(opcode: u16) -> (r: Instruction)
    ensures
        in_group(r, 0xE),
{
    let size_bits = ((opcode >> 6u16) & 3) as u8;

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
    let shift_type = ((opcode >> 3u16) & 3) as u8;
    match shift_type {
        0 => Instruction::Asd(size),
        1 => Instruction::Lsd(size),
        2 => Instruction::Roxd(size),
        3 => Instruction::Rod(size),
        _ => Instruction::Illegal,
    }
}

fn main() {
}

} // verus!
