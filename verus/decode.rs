//! Verus specification and proof of the 68000 instruction decoder.
//!
//! This file mirrors `crates/genesoxide-core/src/cpu/decode.rs` (the same
//! types and the same decoding code, with `matches!`, match guards and range
//! patterns written out as plain `match`/`if`, and shift amounts given an
//! explicit `u16` type) and proves, for every 16-bit
//! opcode:
//!
//! * addressing-mode validity: an accepted instruction's effective-address
//!   fields name real addressing modes, in the category the M68000
//!   Programmer's Reference Manual allows for that instruction (`ea_valid`);
//!   so the executor's `decode_ea` fallback is unreachable;
//! * size soundness: every sized instruction's size is its opcode's size
//!   field (`size_valid`), and MOVEA and byte operations never address an
//!   address register;
//! * line A / line F are exactly the opcodes with top nibble 1010 / 1111,
//!   and MOVEQ exactly the 0111 opcodes with bit 8 clear;
//! * the fixed opcodes (`RESET`, `NOP`, `STOP`, `RTE`, `RTS`, `TRAPV`, `RTR`)
//!   decode exactly from their single words.
//!
//! The runtime module's tests check every one of the 65,536 opcodes against
//! per-instruction counts cross-checked with an independent 68000 opcode
//! table, plus proptests of the EA categories. Keep the two in step: change
//! the specs here first, then the runtime code.
//!
//! Run with: `verus verus/decode.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

#[derive(Clone, Copy)]
pub enum InstructionSize {
    Byte,
    Word,
    Long,
}
#[derive(Clone, Copy)]
pub enum AddressingMode {
    DataDirect(u8),
    AddrDirect(u8),
    AddrIndirect(u8),
    AddrPostInc(u8),
    AddrPreDec(u8),
    AddrDisp(u8),
    AddrIndex(u8),
    AbsShort,
    AbsLong,
    PcDisp,
    PcIndex,
    Immediate,
}
#[derive(Clone, Copy)]
pub enum Instruction {
    Move(InstructionSize),
    MoveA(InstructionSize),
    MoveQ,
    Lea,
    Pea,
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
    And(InstructionSize),
    AndI(InstructionSize),
    Or(InstructionSize),
    OrI(InstructionSize),
    Eor(InstructionSize),
    EorI(InstructionSize),
    Not(InstructionSize),
    Asd(InstructionSize),
    Lsd(InstructionSize),
    Rod(InstructionSize),
    Roxd(InstructionSize),
    ShiftMem,
    BTst,
    BSet,
    BClr,
    BChg,
    Cmp(InstructionSize),
    CmpA(InstructionSize),
    CmpI(InstructionSize),
    CmpM(InstructionSize),
    Tst(InstructionSize),
    Bcc,
    DBcc,
    Scc,
    Jmp,
    Jsr,
    Bsr,
    Rts,
    Rte,
    Rtr,
    Link,
    Unlk,
    Movem(InstructionSize),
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


#[derive(Clone, Copy)]
pub enum EaClass {
    All,
    Data,
    DataNoImmediate,
    Control,
    Alterable,
    DataAlterable,
    MemoryAlterable,
    MovemToMemory,
    MovemFromMemory,
}

// ── Specification ──────────────────────────────────────────────────────

/// The addressing mode named by a 6-bit EA field, if any.
pub open spec fn spec_ea_mode(mode: u8, reg: u8) -> Option<AddressingMode> {
    if reg > 7 {
        None
    } else if mode == 0 {
        Some(AddressingMode::DataDirect(reg))
    } else if mode == 1 {
        Some(AddressingMode::AddrDirect(reg))
    } else if mode == 2 {
        Some(AddressingMode::AddrIndirect(reg))
    } else if mode == 3 {
        Some(AddressingMode::AddrPostInc(reg))
    } else if mode == 4 {
        Some(AddressingMode::AddrPreDec(reg))
    } else if mode == 5 {
        Some(AddressingMode::AddrDisp(reg))
    } else if mode == 6 {
        Some(AddressingMode::AddrIndex(reg))
    } else if mode == 7 && reg == 0 {
        Some(AddressingMode::AbsShort)
    } else if mode == 7 && reg == 1 {
        Some(AddressingMode::AbsLong)
    } else if mode == 7 && reg == 2 {
        Some(AddressingMode::PcDisp)
    } else if mode == 7 && reg == 3 {
        Some(AddressingMode::PcIndex)
    } else if mode == 7 && reg == 4 {
        Some(AddressingMode::Immediate)
    } else {
        None
    }
}

pub open spec fn spec_is_data(m: AddressingMode) -> bool {
    !(m is AddrDirect)
}

pub open spec fn spec_is_memory(m: AddressingMode) -> bool {
    !(m is DataDirect) && !(m is AddrDirect)
}

pub open spec fn spec_is_control(m: AddressingMode) -> bool {
    m is AddrIndirect || m is AddrDisp || m is AddrIndex || m is AbsShort || m is AbsLong
        || m is PcDisp || m is PcIndex
}

pub open spec fn spec_is_alterable(m: AddressingMode) -> bool {
    !(m is PcDisp) && !(m is PcIndex) && !(m is Immediate)
}

/// The addressing-mode categories of the M68000 PRM (section 2.2.1).
pub open spec fn spec_allows(c: EaClass, m: AddressingMode) -> bool {
    match c {
        EaClass::All => true,
        EaClass::Data => spec_is_data(m),
        EaClass::DataNoImmediate => spec_is_data(m) && !(m is Immediate),
        EaClass::Control => spec_is_control(m),
        EaClass::Alterable => spec_is_alterable(m),
        EaClass::DataAlterable => spec_is_data(m) && spec_is_alterable(m),
        EaClass::MemoryAlterable => spec_is_memory(m) && spec_is_alterable(m),
        EaClass::MovemToMemory => (spec_is_control(m) && spec_is_alterable(m)) || m is AddrPreDec,
        EaClass::MovemFromMemory => spec_is_control(m) || m is AddrPostInc,
    }
}

/// The source EA field (bits 5-0) names a mode in category `c`.
pub open spec fn src_ok(opcode: u16, c: EaClass) -> bool {
    match spec_ea_mode(((opcode >> 3u16) & 7) as u8, (opcode & 7) as u8) {
        Some(m) => spec_allows(c, m),
        None => false,
    }
}

/// MOVE's destination EA field (mode bits 8-6, register bits 11-9) is data
/// alterable.
pub open spec fn move_dst_ok(opcode: u16) -> bool {
    match spec_ea_mode(((opcode >> 6u16) & 7) as u8, ((opcode >> 9u16) & 7) as u8) {
        Some(m) => spec_allows(EaClass::DataAlterable, m),
        None => false,
    }
}

/// The source EA field is `An`.
pub open spec fn src_is_an(opcode: u16) -> bool {
    ((opcode >> 3u16) & 7) as u8 == 1
}

/// Addressing-mode rules per instruction (M68000 PRM, chapter 4).
pub open spec fn ea_valid(opcode: u16, r: Instruction) -> bool {
    match r {
        Instruction::Lea | Instruction::Pea | Instruction::Jmp | Instruction::Jsr => src_ok(
            opcode,
            EaClass::Control,
        ),
        Instruction::Tas | Instruction::Nbcd | Instruction::MoveFromSr | Instruction::Scc
        | Instruction::BChg | Instruction::BClr | Instruction::BSet | Instruction::Neg(_)
        | Instruction::NegX(_) | Instruction::Clr(_) | Instruction::Not(_) | Instruction::Tst(_)
        | Instruction::OrI(_) | Instruction::AndI(_) | Instruction::SubI(_) | Instruction::AddI(_)
        | Instruction::EorI(_) | Instruction::CmpI(_) => src_ok(opcode, EaClass::DataAlterable),
        Instruction::BTst | Instruction::Chk | Instruction::MulU | Instruction::MulS
        | Instruction::DivU | Instruction::DivS | Instruction::MoveToCcr | Instruction::MoveToSr => src_ok(
            opcode,
            EaClass::Data,
        ),
        Instruction::ShiftMem => src_ok(opcode, EaClass::MemoryAlterable),
        Instruction::Movem(_) => src_ok(opcode, EaClass::MovemToMemory) || src_ok(
            opcode,
            EaClass::MovemFromMemory,
        ),
        Instruction::Move(s) => move_dst_ok(opcode) && src_ok(opcode, EaClass::All) && (s
            == InstructionSize::Byte ==> src_ok(opcode, EaClass::Data)),
        Instruction::MoveA(s) => s != InstructionSize::Byte && src_ok(opcode, EaClass::All),
        Instruction::AddQ(s) | Instruction::SubQ(s) => src_ok(opcode, EaClass::Alterable) && (s
            == InstructionSize::Byte ==> !src_is_an(opcode)),
        Instruction::Add(s) | Instruction::Sub(s) | Instruction::Cmp(s) => src_ok(
            opcode,
            EaClass::All,
        ) && (s == InstructionSize::Byte ==> src_ok(opcode, EaClass::Data)),
        Instruction::AddA(_) | Instruction::SubA(_) | Instruction::CmpA(_) => src_ok(
            opcode,
            EaClass::All,
        ),
        Instruction::Or(_) | Instruction::And(_) => src_ok(opcode, EaClass::Data),
        Instruction::Eor(_) => src_ok(opcode, EaClass::DataAlterable),
        _ => true,
    }
}

/// A 2-bit size field (00 = byte, 01 = word, 10 = long).
pub open spec fn spec_decode_size(bits: u8) -> Option<InstructionSize> {
    if bits == 0 {
        Some(InstructionSize::Byte)
    } else if bits == 1 {
        Some(InstructionSize::Word)
    } else if bits == 2 {
        Some(InstructionSize::Long)
    } else {
        None
    }
}

/// MOVE's size field (01 = byte, 11 = word, 10 = long).
pub open spec fn spec_decode_move_size(bits: u8) -> Option<InstructionSize> {
    if bits == 1 {
        Some(InstructionSize::Byte)
    } else if bits == 3 {
        Some(InstructionSize::Word)
    } else if bits == 2 {
        Some(InstructionSize::Long)
    } else {
        None
    }
}

/// Every sized instruction takes its size from its opcode's size field.
pub open spec fn size_valid(opcode: u16, r: Instruction) -> bool {
    match r {
        Instruction::Move(s) | Instruction::MoveA(s) => spec_decode_move_size(
            ((opcode >> 12u16) & 3) as u8,
        ) == Some(s),
        Instruction::OrI(s) | Instruction::AndI(s) | Instruction::SubI(s) | Instruction::AddI(s)
        | Instruction::EorI(s) | Instruction::CmpI(s) | Instruction::Neg(s) | Instruction::NegX(s)
        | Instruction::Clr(s) | Instruction::Not(s) | Instruction::Tst(s) | Instruction::AddQ(s)
        | Instruction::SubQ(s) | Instruction::Asd(s) | Instruction::Lsd(s) | Instruction::Roxd(s)
        | Instruction::Rod(s) => spec_decode_size(((opcode >> 6u16) & 3) as u8) == Some(s),
        _ => true,
    }
}

/// The single word a fixed opcode decodes from (0 for other instructions).
pub open spec fn fixed_code(r: Instruction) -> u16 {
    match r {
        Instruction::ResetInstr => 0x4E70,
        Instruction::Nop => 0x4E71,
        Instruction::Stop => 0x4E72,
        Instruction::Rte => 0x4E73,
        Instruction::Rts => 0x4E75,
        Instruction::TrapV => 0x4E76,
        Instruction::Rtr => 0x4E77,
        _ => 0,
    }
}

pub open spec fn is_fixed(r: Instruction) -> bool {
    fixed_code(r) != 0
}

pub open spec fn not_line(r: Instruction) -> bool {
    r != Instruction::LineA && r != Instruction::LineF && r != Instruction::MoveQ
}

/// What every opcode group other than group 4 guarantees.
pub open spec fn group_post(opcode: u16, r: Instruction) -> bool {
    ea_valid(opcode, r) && size_valid(opcode, r) && not_line(r) && !is_fixed(r)
}

// ── Effective addresses ────────────────────────────────────────────────

pub fn ea_mode(mode: u8, reg: u8) -> (r: Option<AddressingMode>)
    ensures
        r == spec_ea_mode(mode, reg),
{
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

pub fn decode_ea(mode: u8, reg: u8) -> (r: AddressingMode)
    ensures
        spec_ea_mode(mode, reg) is Some ==> spec_ea_mode(mode, reg) == Some(r),
{
    match ea_mode(mode, reg) {
        Some(m) => m,
        None => AddressingMode::DataDirect(0),
    }
}

pub fn is_data_mode(m: AddressingMode) -> (r: bool)
    ensures
        r == spec_is_data(m),
{
    match m {
        AddressingMode::AddrDirect(_) => false,
        _ => true,
    }
}

pub fn is_memory_mode(m: AddressingMode) -> (r: bool)
    ensures
        r == spec_is_memory(m),
{
    match m {
        AddressingMode::DataDirect(_) | AddressingMode::AddrDirect(_) => false,
        _ => true,
    }
}

pub fn is_control_mode(m: AddressingMode) -> (r: bool)
    ensures
        r == spec_is_control(m),
{
    match m {
        AddressingMode::AddrIndirect(_)
        | AddressingMode::AddrDisp(_)
        | AddressingMode::AddrIndex(_)
        | AddressingMode::AbsShort
        | AddressingMode::AbsLong
        | AddressingMode::PcDisp
        | AddressingMode::PcIndex => true,
        _ => false,
    }
}

pub fn is_alterable_mode(m: AddressingMode) -> (r: bool)
    ensures
        r == spec_is_alterable(m),
{
    match m {
        AddressingMode::PcDisp | AddressingMode::PcIndex | AddressingMode::Immediate => false,
        _ => true,
    }
}

impl EaClass {
    pub fn allows(self, m: AddressingMode) -> (r: bool)
        ensures
            r == spec_allows(self, m),
    {
        match self {
            EaClass::All => true,
            EaClass::Data => is_data_mode(m),
            EaClass::DataNoImmediate => is_data_mode(m) && match m {
                AddressingMode::Immediate => false,
                _ => true,
            },
            EaClass::Control => is_control_mode(m),
            EaClass::Alterable => is_alterable_mode(m),
            EaClass::DataAlterable => is_data_mode(m) && is_alterable_mode(m),
            EaClass::MemoryAlterable => is_memory_mode(m) && is_alterable_mode(m),
            EaClass::MovemToMemory => (is_control_mode(m) && is_alterable_mode(m)) || match m {
                AddressingMode::AddrPreDec(_) => true,
                _ => false,
            },
            EaClass::MovemFromMemory => is_control_mode(m) || match m {
                AddressingMode::AddrPostInc(_) => true,
                _ => false,
            },
        }
    }
}

fn src_in(opcode: u16, class: EaClass) -> (r: bool)
    ensures
        r == src_ok(opcode, class),
{
    match ea_mode(((opcode >> 3u16) & 7) as u8, (opcode & 7) as u8) {
        Some(m) => class.allows(m),
        None => false,
    }
}

fn if_src_in(opcode: u16, class: EaClass, instr: Instruction) -> (r: Instruction)
    ensures
        src_ok(opcode, class) ==> r == instr,
        !src_ok(opcode, class) ==> r == Instruction::Illegal,
{
    if src_in(opcode, class) {
        instr
    } else {
        Instruction::Illegal
    }
}

fn src_is_addr_reg(opcode: u16) -> (r: bool)
    ensures
        r == src_is_an(opcode),
{
    ((opcode >> 3u16) & 7) as u8 == 1
}

// ── Size fields ────────────────────────────────────────────────────────

pub fn decode_size(bits: u8) -> (r: Option<InstructionSize>)
    ensures
        r == spec_decode_size(bits),
{
    match bits {
        0 => Some(InstructionSize::Byte),
        1 => Some(InstructionSize::Word),
        2 => Some(InstructionSize::Long),
        _ => None,
    }
}

fn decode_move_size(bits: u8) -> (r: Option<InstructionSize>)
    ensures
        r == spec_decode_move_size(bits),
{
    match bits {
        1 => Some(InstructionSize::Byte),
        3 => Some(InstructionSize::Word),
        2 => Some(InstructionSize::Long),
        _ => None,
    }
}

fn data_alterable_size(opcode: u16) -> (r: Option<InstructionSize>)
    ensures
        r is Some ==> src_ok(opcode, EaClass::DataAlterable) && r == spec_decode_size(
            ((opcode >> 6u16) & 3) as u8,
        ),
{
    match decode_size(((opcode >> 6u16) & 3) as u8) {
        Some(size) => {
            if src_in(opcode, EaClass::DataAlterable) {
                Some(size)
            } else {
                None
            }
        },
        None => None,
    }
}

// ── Decoder ────────────────────────────────────────────────────────────

pub fn decode(opcode: u16) -> (r: Instruction)
    ensures
        ea_valid(opcode, r),
        size_valid(opcode, r),
        (r == Instruction::LineA) == (opcode >> 12u16 == 0xA),
        (r == Instruction::LineF) == (opcode >> 12u16 == 0xF),
        (r == Instruction::MoveQ) == (opcode >> 12u16 == 7 && opcode & 0x0100 == 0),
        is_fixed(r) == (0x4E70 <= opcode <= 0x4E77 && opcode != 0x4E74),
        is_fixed(r) ==> opcode == fixed_code(r),
{
    assert(0x4E70u16 <= opcode && opcode <= 0x4E77u16 ==> (opcode >> 12u16) == 4u16) by (bit_vector);
    match opcode >> 12u16 {
        0b0000 => decode_group0(opcode),
        0b0001 | 0b0010 | 0b0011 => decode_move(opcode),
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
fn bit_op(opcode: u16, btst_class: EaClass) -> (r: Instruction)
    ensures
        r == Instruction::BTst ==> src_ok(opcode, btst_class),
        r == Instruction::BChg || r == Instruction::BClr || r == Instruction::BSet ==> src_ok(
            opcode,
            EaClass::DataAlterable,
        ),
        r == Instruction::BTst || r == Instruction::BChg || r == Instruction::BClr || r
            == Instruction::BSet || r == Instruction::Illegal,
{
    match (opcode >> 6u16) & 3 {
        0 => if_src_in(opcode, btst_class, Instruction::BTst),
        1 => if_src_in(opcode, EaClass::DataAlterable, Instruction::BChg),
        2 => if_src_in(opcode, EaClass::DataAlterable, Instruction::BClr),
        _ => if_src_in(opcode, EaClass::DataAlterable, Instruction::BSet),
    }
}
fn decode_group0(opcode: u16) -> (r: Instruction)
    ensures
        group_post(opcode, r),
{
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
    match (opcode >> 9u16) & 7 {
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
fn decode_move(opcode: u16) -> (r: Instruction)
    ensures
        group_post(opcode, r),
{
    let size = match decode_move_size(((opcode >> 12u16) & 3) as u8) {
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
    let dst_mode = ((opcode >> 6u16) & 7) as u8;
    let dst_reg = ((opcode >> 9u16) & 7) as u8;

    // MOVEA: destination mode == 001 (address register direct). Word and
    // long only.
    if dst_mode == 1 {
        return match size {
            InstructionSize::Byte => Instruction::Illegal,
            _ => Instruction::MoveA(size),
        };
    }

    match ea_mode(dst_mode, dst_reg) {
        Some(dst) => {
            if EaClass::DataAlterable.allows(dst) {
                Instruction::Move(size)
            } else {
                Instruction::Illegal
            }
        },
        None => Instruction::Illegal,
    }
}
fn decode_group4(opcode: u16) -> (r: Instruction)
    ensures
        ea_valid(opcode, r),
        size_valid(opcode, r),
        not_line(r),
        is_fixed(r) == (0x4E70 <= opcode <= 0x4E77 && opcode != 0x4E74),
        is_fixed(r) ==> opcode == fixed_code(r),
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
fn decode_group5(opcode: u16) -> (r: Instruction)
    ensures
        group_post(opcode, r),
{
    let size_bits = ((opcode >> 6u16) & 3) as u8;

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
    let is_byte = match size {
        InstructionSize::Byte => true,
        _ => false,
    };
    if is_byte && src_is_addr_reg(opcode) {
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
fn decode_group6(opcode: u16) -> (r: Instruction)
    ensures
        group_post(opcode, r),
{
    // Condition 0001 is BSR; every other condition (0000 = BRA) is Bcc.
    if (opcode >> 8u16) & 0xF == 1 {
        Instruction::Bsr
    } else {
        Instruction::Bcc
    }
}
fn ea_to_dn(opcode: u16, size: InstructionSize, instr: Instruction) -> (r: Instruction)
    requires
        instr != Instruction::Illegal,
    ensures
        r == instr || r == Instruction::Illegal,
        r == instr ==> src_ok(opcode, EaClass::All),
        r == instr && size == InstructionSize::Byte ==> src_ok(opcode, EaClass::Data),
{
    let class = match size {
        InstructionSize::Byte => EaClass::Data,
        _ => EaClass::All,
    };
    if_src_in(opcode, class, instr)
}
fn decode_group8(opcode: u16) -> (r: Instruction)
    ensures
        group_post(opcode, r),
{
    let ea_mode = ((opcode >> 3u16) & 7) as u8;

    match (opcode >> 6u16) & 7 {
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
fn decode_group9(opcode: u16) -> (r: Instruction)
    ensures
        group_post(opcode, r),
{
    let ea_mode = ((opcode >> 3u16) & 7) as u8;
    match (opcode >> 6u16) & 7 {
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
fn decode_group_b(opcode: u16) -> (r: Instruction)
    ensures
        group_post(opcode, r),
{
    let ea_mode = ((opcode >> 3u16) & 7) as u8;
    let opmode = (opcode >> 6u16) & 7;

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
fn decode_group_c(opcode: u16) -> (r: Instruction)
    ensures
        group_post(opcode, r),
{
    let ea_mode = ((opcode >> 3u16) & 7) as u8;

    match (opcode >> 6u16) & 7 {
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
fn decode_group_d(opcode: u16) -> (r: Instruction)
    ensures
        group_post(opcode, r),
{
    let ea_mode = ((opcode >> 3u16) & 7) as u8;
    match (opcode >> 6u16) & 7 {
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
fn decode_group_e(opcode: u16) -> (r: Instruction)
    ensures
        group_post(opcode, r),
{
    let size_bits = ((opcode >> 6u16) & 3) as u8;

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
    match (opcode >> 3u16) & 3 {
        0 => Instruction::Asd(size),
        1 => Instruction::Lsd(size),
        2 => Instruction::Roxd(size),
        _ => Instruction::Rod(size),
    }
}

#[cfg(test)]

/// Instructions the 68000 rejects by addressing mode are illegal: the
/// official ILLEGAL opcode (0x4AFC, shaped like TAS #imm) never decodes as
/// TAS, and JMP/LEA never take a register operand.
pub proof fn lemma_examples()
    ensures
        !src_ok(0x4AFC, EaClass::DataAlterable),
        !src_ok(0x4EC0, EaClass::Control),
        !src_ok(0x41C8, EaClass::Control),
{
    assert(((0x4AFCu16 >> 3u16) & 7u16) as u8 == 7u8 && (0x4AFCu16 & 7u16) as u8 == 4u8) by (compute);
    assert(((0x4EC0u16 >> 3u16) & 7u16) as u8 == 0u8 && (0x4EC0u16 & 7u16) as u8 == 0u8) by (compute);
    assert(((0x41C8u16 >> 3u16) & 7u16) as u8 == 1u8 && (0x41C8u16 & 7u16) as u8 == 0u8) by (compute);
}

fn main() {
}

} // verus!
