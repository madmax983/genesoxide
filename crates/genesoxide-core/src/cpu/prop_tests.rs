//! Property tests of 68000 instruction semantics.
//!
//! Each test runs real opcodes through [`execute_instruction`] on a random
//! register file and CCR and compares the outcome with an independent model
//! written in wide (`i64`/`i128`/`u64`) integer arithmetic. They complement
//! the per-opcode `SingleStepTests` vectors in the test harness: those pin
//! exact hardware traces for a fixed sample of inputs, these sweep the input
//! space and check the instruction's meaning, including
//!
//! * which bits of the destination change (byte/word ops keep the upper bits),
//! * which registers and flags an instruction must leave alone (CMP keeps X,
//!   MOVE keeps X, ROL/ROR keep X, nothing else touches other registers),
//! * multi-precision chains (ADDX/SUBX with sticky Z equal 64-bit arithmetic),
//! * shift and rotate counts of 0, 1..n and > n, from an immediate or Dn % 64,
//! * division identities and overflow, and BCD arithmetic on decimal values.
//!
//! The flag arithmetic itself is proved in `verus/cpu_alu.rs`.

// The reference models use the manuals' operand names (a, b, c, d, s, v, x, ...).
#![allow(clippy::many_single_char_names)]

use super::StatusRegister;
use super::decode::InstructionSize;
use super::engine::Cpu;
use super::execute::{Bus, execute_instruction};
use proptest::prelude::*;

// ── Harness ──────────────────────────────────────────────────────────────

/// 64 KiB of RAM mirrored across the address space.
struct Ram(Vec<u8>);

impl Bus for Ram {
    fn read_byte(&mut self, addr: u32) -> u8 {
        self.0[(addr & 0xFFFF) as usize]
    }
    fn read_word(&mut self, addr: u32) -> u16 {
        let a = (addr & 0xFFFF) as usize;
        u16::from_be_bytes([self.0[a], self.0[(a + 1) & 0xFFFF]])
    }
    fn write_byte(&mut self, addr: u32, val: u8) {
        self.0[(addr & 0xFFFF) as usize] = val;
    }
    fn write_word(&mut self, addr: u32, val: u16) {
        let a = (addr & 0xFFFF) as usize;
        let [hi, lo] = val.to_be_bytes();
        self.0[a] = hi;
        self.0[(a + 1) & 0xFFFF] = lo;
    }
}

/// Where the instruction's extension words go (the PC after the opcode).
const PC: u32 = 0x1000;

/// Runs one instruction: `opcode` followed by `ext` extension words, on data
/// registers `d`, address registers `a` (A7 = SSP) and condition codes `ccr`.
fn run(d: [u32; 8], a: [u32; 8], ccr: u8, opcode: u16, ext: &[u16]) -> Cpu {
    let mut bus = Ram(vec![0; 0x1_0000]);
    for (i, w) in ext.iter().enumerate() {
        bus.write_word(PC + 2 * i as u32, *w);
    }
    let mut cpu = Cpu::new();
    cpu.d = d;
    cpu.a.copy_from_slice(&a[..7]);
    cpu.ssp = a[7];
    cpu.usp = 0x5555_AAAA;
    cpu.pc = PC;
    cpu.sr = StatusRegister::new(0x2700 | u16::from(ccr & 0x1F));
    execute_instruction(&mut cpu, opcode, &mut bus);
    cpu
}

/// Runs a data-register-only instruction (address registers fixed).
fn run_d(d: [u32; 8], ccr: u8, opcode: u16) -> Cpu {
    run(d, ADDR, ccr, opcode, &[])
}

/// Address registers used by tests that don't exercise them.
const ADDR: [u32; 8] = [0x100, 0x200, 0x300, 0x400, 0x500, 0x600, 0x700, 0x8000];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // one bool per CCR flag
struct Ccr {
    x: bool,
    n: bool,
    z: bool,
    v: bool,
    c: bool,
}

impl Ccr {
    const fn of(ccr: u8) -> Self {
        Self {
            x: ccr & 0x10 != 0,
            n: ccr & 0x08 != 0,
            z: ccr & 0x04 != 0,
            v: ccr & 0x02 != 0,
            c: ccr & 0x01 != 0,
        }
    }
    const fn from_cpu(cpu: &Cpu) -> Self {
        Self::of(cpu.sr.ccr())
    }
}

const SIZES: [InstructionSize; 3] = [
    InstructionSize::Byte,
    InstructionSize::Word,
    InstructionSize::Long,
];

fn size_strategy() -> impl Strategy<Value = InstructionSize> {
    prop::sample::select(SIZES.to_vec())
}

/// Register values that hit the edges often: 0, all ones, sign boundaries.
fn reg_value() -> impl Strategy<Value = u32> {
    prop_oneof![
        3 => any::<u32>(),
        1 => prop::sample::select(vec![
            0, 1, 0x7F, 0x80, 0xFF, 0x7FFF, 0x8000, 0xFFFF,
            0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFF, 0xFFFF_FF80, 0xFFFF_8000,
        ]),
    ]
}

fn regs() -> impl Strategy<Value = [u32; 8]> {
    prop::array::uniform8(reg_value())
}

const fn bits(size: InstructionSize) -> u32 {
    match size {
        InstructionSize::Byte => 8,
        InstructionSize::Word => 16,
        InstructionSize::Long => 32,
    }
}

/// The 2-bit size field used by most ALU opcodes (00 = B, 01 = W, 10 = L).
const fn size_field(size: InstructionSize) -> u16 {
    match size {
        InstructionSize::Byte => 0,
        InstructionSize::Word => 1,
        InstructionSize::Long => 2,
    }
}

fn mask(size: InstructionSize) -> u64 {
    (1u64 << bits(size)) - 1
}

/// Unsigned low `n` bits.
fn uns(x: u32, size: InstructionSize) -> i64 {
    (u64::from(x) & mask(size)) as i64
}

/// Two's-complement low `n` bits.
fn sgn(x: u32, size: InstructionSize) -> i64 {
    let u = uns(x, size);
    if u >= 1i64 << (bits(size) - 1) {
        u - (1i64 << bits(size))
    } else {
        u
    }
}

/// `old` with its low `n` bits replaced by `val`.
fn merge(old: u32, val: i64, size: InstructionSize) -> u32 {
    let m = mask(size) as u32;
    (old & !m) | ((val as u64 as u32) & m)
}

/// True when `t` does not fit in an `n`-bit two's-complement value.
fn overflows(t: i128, size: InstructionSize) -> bool {
    let half = 1i128 << (bits(size) - 1);
    t < -half || t >= half
}

/// N and Z of an `n`-bit result.
fn nz(val: i64, size: InstructionSize) -> (bool, bool) {
    let u = (val as u64) & mask(size);
    (u >> (bits(size) - 1) & 1 == 1, u == 0)
}

/// Asserts every register except `except` (a data register index) kept its
/// value, and that the system byte of the SR is unchanged.
fn assert_untouched(before: &[u32; 8], cpu: &Cpu, except: &[usize]) -> Result<(), TestCaseError> {
    for i in 0..8 {
        if !except.contains(&i) {
            prop_assert_eq!(cpu.d[i], before[i], "D{} changed", i);
        }
    }
    for i in 0..7 {
        prop_assert_eq!(cpu.a[i], ADDR[i], "A{} changed", i);
    }
    prop_assert_eq!(cpu.ssp, ADDR[7]);
    prop_assert_eq!(cpu.usp, 0x5555_AAAA);
    prop_assert_eq!(cpu.sr.0 & 0xFF00, 0x2700);
    Ok(())
}

// ── Binary arithmetic and logic: <op>.s Dy,Dx ────────────────────────────

#[derive(Debug, Clone, Copy)]
enum BinOp {
    Add,
    Sub,
    Cmp,
    And,
    Or,
    Eor,
}

fn bin_op() -> impl Strategy<Value = BinOp> {
    prop::sample::select(vec![
        BinOp::Add,
        BinOp::Sub,
        BinOp::Cmp,
        BinOp::And,
        BinOp::Or,
        BinOp::Eor,
    ])
}

/// Opcode for `<op>.size Dy,Dx` (EOR is `EOR.size Dy,Dx` too: Dx ^= Dy).
fn bin_opcode(op: BinOp, size: InstructionSize, rx: usize, ry: usize) -> u16 {
    let base: u16 = match op {
        BinOp::Add => 0xD000,
        BinOp::Sub => 0x9000,
        BinOp::Cmp => 0xB000,
        BinOp::And => 0xC000,
        BinOp::Or => 0x8000,
        // EOR Dn,<ea>: the register field is the source, the EA the destination.
        BinOp::Eor => 0xB100,
    };
    let (reg, ea) = if matches!(op, BinOp::Eor) {
        (ry, rx)
    } else {
        (rx, ry)
    };
    base | (reg as u16) << 9 | size_field(size) << 6 | ea as u16
}

proptest! {
    /// ADD/SUB/CMP/AND/OR/EOR Dy,Dx against the integer model: value, which
    /// bits of Dx change, all five flags, and nothing else touched.
    #[test]
    fn binary_ops_match_model(
        d in regs(), ccr in 0u8..32, op in bin_op(), size in size_strategy(),
        rx in 0usize..8, ry in 0usize..8,
    ) {
        let cpu = run_d(d, ccr, bin_opcode(op, size, rx, ry));
        let before = Ccr::of(ccr);
        let after = Ccr::from_cpu(&cpu);
        // When rx == ry the source is the destination.
        let (s, dd) = (d[ry], d[rx]);
        let (us, ud) = (uns(s, size), uns(dd, size));
        let (ss, sd) = (i128::from(sgn(s, size)), i128::from(sgn(dd, size)));
        let w = 1i64 << bits(size);

        let (val, v, c, writes, sets_x) = match op {
            BinOp::Add => {
                let t = ud + us;
                (t, overflows(sd + ss, size), t >= w, true, true)
            }
            BinOp::Sub => {
                let t = ud - us;
                (t, overflows(sd - ss, size), t < 0, true, true)
            }
            BinOp::Cmp => {
                let t = ud - us;
                (t, overflows(sd - ss, size), t < 0, false, false)
            }
            BinOp::And => (ud & us, false, false, true, false),
            BinOp::Or => (ud | us, false, false, true, false),
            BinOp::Eor => (ud ^ us, false, false, true, false),
        };
        let (n, z) = nz(val, size);
        prop_assert_eq!((after.n, after.z, after.v, after.c), (n, z, v, c));
        prop_assert_eq!(after.x, if sets_x { c } else { before.x });
        let expect = if writes { merge(dd, val, size) } else { dd };
        prop_assert_eq!(cpu.d[rx], expect);
        assert_untouched(&d, &cpu, &[rx])?;
    }

    /// ADDX/SUBX chains over two longs equal 64-bit arithmetic, and the
    /// sticky Z flag ends up set exactly when the whole 64-bit result is 0.
    #[test]
    fn addx_subx_chain_is_64_bit_arithmetic(
        a: u64, b: u64, subtract: bool, x_in: bool,
    ) {
        // D1:D0 = a, D3:D2 = b. Z starts set (as a multi-precision loop
        // primes it), X is the incoming carry.
        let mut d = [0u32; 8];
        d[0] = a as u32;
        d[1] = (a >> 32) as u32;
        d[2] = b as u32;
        d[3] = (b >> 32) as u32;
        let ccr = 0x04 | if x_in { 0x10 } else { 0 };
        // ADDX.L Dy,Dx = 0xD180 | x<<9 | y; SUBX.L = 0x9180 | x<<9 | y.
        let base: u16 = if subtract { 0x9180 } else { 0xD180 };
        let lo = run_d(d, ccr, base | 2);            // D0 op= D2
        let hi = run_d(lo.d, lo.sr.ccr(), base | 1 << 9 | 3); // D1 op= D3
        let got = u64::from(hi.d[1]) << 32 | u64::from(hi.d[0]);
        let xin = u128::from(x_in);
        let (want, carry) = if subtract {
            let t = i128::from(a) - i128::from(b) - xin as i128;
            (t.rem_euclid(1 << 64) as u64, t < 0)
        } else {
            let t = u128::from(a) + u128::from(b) + xin;
            (t as u64, t >> 64 != 0)
        };
        prop_assert_eq!(got, want);
        let f = Ccr::from_cpu(&hi);
        prop_assert_eq!(f.z, want == 0);
        prop_assert_eq!((f.c, f.x), (carry, carry));
        prop_assert_eq!(f.n, want >> 63 == 1);
        prop_assert_eq!((hi.d[2], hi.d[3]), (d[2], d[3]));
    }

    /// ADDQ/SUBQ #k,Dn set flags like ADD/SUB; on An they change all 32 bits
    /// and leave every flag alone.
    #[test]
    fn addq_subq(
        d in regs(), ccr in 0u8..32, k in 1u16..=8, sub: bool,
        size in size_strategy(), r in 0usize..8, an in 0u16..7,
    ) {
        let data = k & 7; // 0 encodes 8
        let base: u16 = if sub { 0x5100 } else { 0x5000 };
        let cpu = run_d(d, ccr, base | data << 9 | size_field(size) << 6 | r as u16);
        let (u, s) = (uns(d[r], size), i128::from(sgn(d[r], size)));
        let ki = i64::from(k);
        let (val, v, c) = if sub {
            (u - ki, overflows(s - i128::from(k), size), u < ki)
        } else {
            (u + ki, overflows(s + i128::from(k), size), u + ki >= 1i64 << bits(size))
        };
        let f = Ccr::from_cpu(&cpu);
        prop_assert_eq!(cpu.d[r], merge(d[r], val, size));
        prop_assert_eq!((f.n, f.z, f.v, f.c, f.x), (nz(val, size).0, nz(val, size).1, v, c, c));
        assert_untouched(&d, &cpu, &[r])?;

        // Address register: word and long both act on the whole register.
        if size != InstructionSize::Byte {
            let cpu = run_d(d, ccr, base | data << 9 | size_field(size) << 6 | 0x08 | an);
            let want = if sub {
                ADDR[an as usize].wrapping_sub(u32::from(k))
            } else {
                ADDR[an as usize].wrapping_add(u32::from(k))
            };
            prop_assert_eq!(cpu.a[an as usize], want);
            prop_assert_eq!(cpu.sr.ccr(), ccr);
        }
    }

    /// ADDI/SUBI/CMPI/ANDI/ORI/EORI #imm,Dn read their immediate from the
    /// instruction stream (one word, or two for long) and advance the PC.
    #[test]
    fn immediate_ops(
        d in regs(), ccr in 0u8..32, imm: u32, size in size_strategy(),
        r in 0usize..8, which in 0usize..6,
    ) {
        // ORI, ANDI, SUBI, ADDI, EORI, CMPI.
        let base = [0x0000u16, 0x0200, 0x0400, 0x0600, 0x0A00, 0x0C00][which];
        let ext: Vec<u16> = match size {
            InstructionSize::Byte => vec![(imm & 0xFF) as u16],
            InstructionSize::Word => vec![imm as u16],
            InstructionSize::Long => vec![(imm >> 16) as u16, imm as u16],
        };
        let cpu = run(d, ADDR, ccr, base | size_field(size) << 6 | r as u16, &ext);
        prop_assert_eq!(cpu.pc, PC + 2 * ext.len() as u32);
        let (ui, ud) = (uns(imm, size), uns(d[r], size));
        let (si, sd) = (i128::from(sgn(imm, size)), i128::from(sgn(d[r], size)));
        let before = Ccr::of(ccr);
        let (val, v, c, x) = match which {
            0 => (ud | ui, false, false, before.x),
            1 => (ud & ui, false, false, before.x),
            2 => (ud - ui, overflows(sd - si, size), ud < ui, ud < ui),
            3 => {
                let t = ud + ui;
                let c = t >= 1i64 << bits(size);
                (t, overflows(sd + si, size), c, c)
            }
            4 => (ud ^ ui, false, false, before.x),
            _ => (ud - ui, overflows(sd - si, size), ud < ui, before.x),
        };
        let f = Ccr::from_cpu(&cpu);
        let (n, z) = nz(val, size);
        prop_assert_eq!((f.x, f.n, f.z, f.v, f.c), (x, n, z, v, c));
        let want = if which == 5 { d[r] } else { merge(d[r], val, size) };
        prop_assert_eq!(cpu.d[r], want);
        assert_untouched(&d, &cpu, &[r])?;
    }

    /// CMP followed by Scc and Bcc: the branch decision is the comparison
    /// the condition names (signed or unsigned).
    #[test]
    fn cmp_then_scc_and_bcc_decide_by_the_comparison(
        d in regs(), size in size_strategy(), cc in 2u16..16, disp in 1u8..0x7F,
    ) {
        // CMP.size D1,D0 then Scc D7 / Bcc.S disp.
        let cmp = run_d(d, 0, 0xB000 | size_field(size) << 6 | 1);
        let (ud, us) = (uns(d[0], size), uns(d[1], size));
        let (sd, ss) = (sgn(d[0], size), sgn(d[1], size));
        let f = Ccr::from_cpu(&cmp);
        let want = match cc {
            0x2 => ud > us,
            0x3 => ud <= us,
            0x4 => ud >= us,
            0x5 => ud < us,
            0x6 => ud != us,
            0x7 => ud == us,
            0x8 => !f.v,
            0x9 => f.v,
            0xA => !f.n,
            0xB => f.n,
            0xC => sd >= ss,
            0xD => sd < ss,
            0xE => sd > ss,
            _ => sd <= ss,
        };
        let scc = run_d(cmp.d, cmp.sr.ccr(), 0x50C0 | cc << 8 | 7);
        prop_assert_eq!(scc.d[7] & 0xFF, if want { 0xFF } else { 0 });
        prop_assert_eq!(scc.d[7] & !0xFF, d[7] & !0xFF);
        prop_assert_eq!(scc.sr.ccr(), cmp.sr.ccr());
        let bcc = run_d(cmp.d, cmp.sr.ccr(), 0x6000 | cc << 8 | u16::from(disp));
        prop_assert_eq!(bcc.pc, if want { PC + u32::from(disp) } else { PC });
    }
}

// ── Unary operations on Dn ───────────────────────────────────────────────

proptest! {
    /// NEG, NEGX, NOT, CLR and TST on Dn.
    #[test]
    fn unary_ops_match_model(
        d in regs(), ccr in 0u8..32, size in size_strategy(), r in 0usize..8,
        which in 0usize..5,
    ) {
        // NEGX, CLR, NEG, NOT, TST.
        let base = [0x4000u16, 0x4200, 0x4400, 0x4600, 0x4A00][which];
        let cpu = run_d(d, ccr, base | size_field(size) << 6 | r as u16);
        let before = Ccr::of(ccr);
        let f = Ccr::from_cpu(&cpu);
        let (u, s) = (uns(d[r], size), i128::from(sgn(d[r], size)));
        let xin = i64::from(before.x);
        let (val, v, c, x, z_sticky) = match which {
            0 => {
                let t = -u - xin;
                (t, overflows(-s - i128::from(xin), size), t < 0, t < 0, true)
            }
            1 => (0, false, false, before.x, false),
            2 => (-u, overflows(-s, size), u != 0, u != 0, false),
            3 => (!u, false, false, before.x, false),
            _ => (u, false, false, before.x, false),
        };
        let (n, z) = nz(val, size);
        let z = if z_sticky { z && before.z } else { z };
        prop_assert_eq!((f.x, f.n, f.z, f.v, f.c), (x, n, z, v, c));
        let want = if which == 4 { d[r] } else { merge(d[r], val, size) };
        prop_assert_eq!(cpu.d[r], want);
        assert_untouched(&d, &cpu, &[r])?;
    }

    /// EXT.W, EXT.L, SWAP and MOVEQ.
    #[test]
    fn ext_swap_moveq(d in regs(), ccr in 0u8..32, r in 0usize..8, imm: u8) {
        let x = Ccr::of(ccr).x;
        let check = |cpu: &Cpu, want: u32, size| -> Result<(), TestCaseError> {
            let f = Ccr::from_cpu(cpu);
            let (n, z) = nz(i64::from(want), size);
            prop_assert_eq!(cpu.d[r], want);
            prop_assert_eq!((f.x, f.n, f.z, f.v, f.c), (x, n, z, false, false));
            assert_untouched(&d, cpu, &[r])
        };
        let ext_w = merge(d[r], i64::from(d[r] as u8 as i8), InstructionSize::Word);
        check(&run_d(d, ccr, 0x4880 | r as u16), ext_w, InstructionSize::Word)?;
        let ext_l = i32::from(d[r] as u16 as i16) as u32;
        check(&run_d(d, ccr, 0x48C0 | r as u16), ext_l, InstructionSize::Long)?;
        check(&run_d(d, ccr, 0x4840 | r as u16), d[r].rotate_left(16), InstructionSize::Long)?;
        let q = i32::from(imm as i8) as u32;
        check(&run_d(d, ccr, 0x7000 | (r as u16) << 9 | u16::from(imm)), q, InstructionSize::Long)?;
    }

    /// MOVE.s Dy,Dx copies the low bits, sets N/Z, clears V/C, keeps X.
    #[test]
    fn move_dn_to_dn(
        d in regs(), ccr in 0u8..32, size in size_strategy(),
        rx in 0usize..8, ry in 0usize..8,
    ) {
        let sz: u16 = match size {
            InstructionSize::Byte => 1,
            InstructionSize::Word => 3,
            InstructionSize::Long => 2,
        };
        let cpu = run_d(d, ccr, sz << 12 | (rx as u16) << 9 | ry as u16);
        let val = uns(d[ry], size);
        let (n, z) = nz(val, size);
        let f = Ccr::from_cpu(&cpu);
        prop_assert_eq!(cpu.d[rx], merge(d[rx], val, size));
        prop_assert_eq!((f.x, f.n, f.z, f.v, f.c), (Ccr::of(ccr).x, n, z, false, false));
        assert_untouched(&d, &cpu, &[rx])?;
    }

    /// EXG Dx,Dy swaps (and EXG Dx,Dx is a no-op); flags untouched.
    #[test]
    fn exg_data_registers(d in regs(), ccr in 0u8..32, rx in 0usize..8, ry in 0usize..8) {
        let cpu = run_d(d, ccr, 0xC140 | (rx as u16) << 9 | ry as u16);
        let mut want = d;
        want.swap(rx, ry);
        prop_assert_eq!(cpu.d, want);
        prop_assert_eq!(cpu.sr.ccr(), ccr);
    }

    /// BTST/BCHG/BCLR/BSET Dn,Dm: bit number mod 32, Z = old bit clear,
    /// other flags kept.
    #[test]
    fn bit_ops_on_data_registers(
        d in regs(), ccr in 0u8..32, rn in 0usize..8, rm in 0usize..8, which in 0u16..4,
    ) {
        let cpu = run_d(d, ccr, 0x0100 | which << 6 | (rn as u16) << 9 | rm as u16);
        // The bit number is read before the target changes (rn may be rm).
        let bit = 1u32 << (d[rn] % 32);
        let want = match which {
            0 => d[rm],
            1 => d[rm] ^ bit,
            2 => d[rm] & !bit,
            _ => d[rm] | bit,
        };
        prop_assert_eq!(cpu.d[rm], want);
        prop_assert_eq!(cpu.sr.ccr() & !0x04, ccr & !0x04);
        prop_assert_eq!(Ccr::from_cpu(&cpu).z, d[rm] & bit == 0);
        assert_untouched(&d, &cpu, &[rm])?;
    }
}

// ── Shifts and rotates ───────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shift {
    As,
    Ls,
    Rox,
    Ro,
}

/// Reference model of a register shift/rotate by `k` (0..=63).
/// Returns (value, X, V, C); X is `None` when the instruction keeps it.
fn shift_model(
    kind: Shift,
    left: bool,
    v: u32,
    k: u32,
    x: bool,
    size: InstructionSize,
) -> (u64, Option<bool>, bool, bool) {
    let n = bits(size);
    let m = u128::from(mask(size));
    let u = u128::from(v) & m;
    let s = i128::from(sgn(v, size));
    if k == 0 {
        let c = kind == Shift::Rox && x;
        return (u as u64, None, false, c);
    }
    match (kind, left) {
        (Shift::As | Shift::Ls, true) => {
            let wide = u << k; // k <= 63, u < 2^32: fits in u128
            let c = (wide >> n) & 1 == 1;
            let ov = kind == Shift::As && overflows(s << k, size);
            ((wide & m) as u64, Some(c), ov, c)
        }
        (Shift::Ls, false) => {
            let c = k <= n && (u >> (k - 1)) & 1 == 1;
            ((u >> k) as u64, Some(c), false, c)
        }
        (Shift::As, false) => {
            let c = (s >> (k - 1)) & 1 == 1;
            (((s >> k) as u128 & m) as u64, Some(c), false, c)
        }
        (Shift::Ro, _) => {
            let r = k % n;
            let val = if left {
                (u << r | u >> ((n - r) % n)) & m
            } else {
                (u >> r | u << ((n - r) % n)) & m
            };
            // The last bit rotated out lands in C: the low bit after a left
            // rotate, the sign bit after a right rotate.
            let c = if left {
                val & 1 == 1
            } else {
                (val >> (n - 1)) & 1 == 1
            };
            (val as u64, None, false, c)
        }
        (Shift::Rox, _) => {
            // Rotate the (n+1)-bit value X:v.
            let w = u | (u128::from(x) << n);
            let width = n + 1;
            let r = k % width;
            let full = (1u128 << width) - 1;
            let rot = if left {
                (w << r | w >> ((width - r) % width)) & full
            } else {
                (w >> r | w << ((width - r) % width)) & full
            };
            let xo = (rot >> n) & 1 == 1;
            ((rot & m) as u64, Some(xo), false, xo)
        }
    }
}

fn shift_kind() -> impl Strategy<Value = Shift> {
    prop::sample::select(vec![Shift::As, Shift::Ls, Shift::Rox, Shift::Ro])
}

proptest! {
    /// ASd/LSd/ROXd/ROd on Dn, count from an immediate (1-8) or from Dc % 64.
    #[test]
    fn register_shifts_match_model(
        d in regs(), ccr in 0u8..32, kind in shift_kind(), left: bool,
        size in size_strategy(), r in 0usize..8, cr in 0usize..8,
        from_reg: bool, imm in 1u32..=8, count in 0u32..70,
    ) {
        let mut d = d;
        let tt = match kind {
            Shift::As => 0,
            Shift::Ls => 1,
            Shift::Rox => 2,
            Shift::Ro => 3,
        };
        let (k, field, ir) = if from_reg {
            // Keep Dc's other bits random; only the count mod 64 matters.
            if cr != r {
                d[cr] = (d[cr] & !63) | (count % 64);
            }
            (d[cr] % 64, cr as u16, 1u16)
        } else {
            (imm, (imm % 8) as u16, 0)
        };
        let opcode = 0xE000 | field << 9 | u16::from(left) << 8 | size_field(size) << 6
            | ir << 5 | tt << 3 | r as u16;
        let cpu = run_d(d, ccr, opcode);
        let before = Ccr::of(ccr);
        let (val, x, v, c) = shift_model(kind, left, d[r], k, before.x, size);
        let (n, z) = nz(val as i64, size);
        let f = Ccr::from_cpu(&cpu);
        prop_assert_eq!(cpu.d[r], merge(d[r], val as i64, size));
        prop_assert_eq!(
            (f.x, f.n, f.z, f.v, f.c),
            (x.unwrap_or(before.x), n, z, v, c),
            "k={}", k
        );
        assert_untouched(&d, &cpu, &[r])?;
    }

    /// Rotating left by k then right by k is the identity (ROd and ROXd).
    #[test]
    fn rotate_round_trip(
        v: u32, x: bool, size in size_strategy(), k in 0u32..64, through_x: bool,
    ) {
        let mut d = [0u32; 8];
        d[0] = v;
        d[1] = k;
        let tt: u16 = if through_x { 2 } else { 3 };
        let ccr = if x { 0x10 } else { 0 };
        // ROd/ROXd.size D1,D0: 1110 001 d ss 1 tt 000.
        let base = 0xE000 | 1 << 9 | size_field(size) << 6 | 1 << 5 | tt << 3;
        let l = run_d(d, ccr, base | 1 << 8);
        let back = run_d(l.d, l.sr.ccr(), base);
        prop_assert_eq!(back.d[0], v);
        if through_x {
            prop_assert_eq!(Ccr::from_cpu(&back).x, x);
        }
    }
}

// ── Multiply and divide ──────────────────────────────────────────────────

proptest! {
    /// MULU/MULS Dy,Dx: 16x16 -> 32 bit product.
    #[test]
    fn multiply(d in regs(), ccr in 0u8..32, rx in 0usize..8, ry in 0usize..8, signed: bool) {
        let base: u16 = if signed { 0xC1C0 } else { 0xC0C0 };
        let cpu = run_d(d, ccr, base | (rx as u16) << 9 | ry as u16);
        let want = if signed {
            (i32::from(d[ry] as i16) * i32::from(d[rx] as i16)) as u32
        } else {
            u32::from(d[ry] as u16) * u32::from(d[rx] as u16)
        };
        let f = Ccr::from_cpu(&cpu);
        prop_assert_eq!(cpu.d[rx], want);
        prop_assert_eq!(
            (f.x, f.n, f.z, f.v, f.c),
            (Ccr::of(ccr).x, want >> 31 == 1, want == 0, false, false)
        );
        assert_untouched(&d, &cpu, &[rx])?;
    }

    /// DIVU/DIVS Dy,Dx: quotient in the low word, remainder (with the sign
    /// of the dividend) in the high word; on overflow Dx is unchanged and V
    /// is set. Division by zero is a trap and is tested separately.
    #[test]
    fn divide(
        d in regs(), ccr in 0u8..32, rx in 0usize..8, ry in 0usize..8, signed: bool,
        small_divisor in prop::sample::select(vec![1u16, 2, 0xFFFF, 0xFFFE, 7, 0x8000]),
        use_small: bool,
    ) {
        let mut d = d;
        if use_small && rx != ry {
            d[ry] = (d[ry] & 0xFFFF_0000) | u32::from(small_divisor);
        }
        if d[ry] as u16 == 0 {
            d[ry] |= 1;
        }
        let base: u16 = if signed { 0x81C0 } else { 0x80C0 };
        let cpu = run_d(d, ccr, base | (rx as u16) << 9 | ry as u16);
        let (q, r, ok) = if signed {
            let (n, dv) = (i64::from(d[rx] as i32), i64::from(d[ry] as i16));
            let (q, r) = (n / dv, n % dv);
            (q, r, (-0x8000..=0x7FFF).contains(&q))
        } else {
            let (n, dv) = (i64::from(d[rx]), i64::from(d[ry] as u16));
            let (q, r) = (n / dv, n % dv);
            (q, r, q <= 0xFFFF)
        };
        let f = Ccr::from_cpu(&cpu);
        prop_assert_eq!((f.x, f.c), (Ccr::of(ccr).x, false));
        if ok {
            let want = ((r as u32) << 16) | (q as u32 & 0xFFFF);
            prop_assert_eq!(cpu.d[rx], want);
            prop_assert_eq!((f.n, f.z, f.v), (q as u16 >> 15 == 1, q as u16 == 0, false));
        } else {
            prop_assert_eq!(cpu.d[rx], d[rx]);
            prop_assert!(f.v);
        }
        assert_untouched(&d, &cpu, &[rx])?;
    }
}

// ── BCD ──────────────────────────────────────────────────────────────────

fn bcd() -> impl Strategy<Value = u8> {
    (0u8..100).prop_map(|v| (v / 10) << 4 | (v % 10))
}

const fn dec(b: u8) -> i32 {
    ((b >> 4) * 10 + (b & 0xF)) as i32
}

fn to_bcd(v: i32) -> u8 {
    let v = v.rem_euclid(100) as u8;
    (v / 10) << 4 | (v % 10)
}

proptest! {
    /// ABCD/SBCD Dy,Dx and NBCD Dx on valid BCD bytes are decimal
    /// arithmetic mod 100, with C/X the decimal carry and Z sticky.
    #[test]
    fn bcd_is_decimal_arithmetic(
        d in regs(), src in bcd(), dst in bcd(), ccr in 0u8..32,
        rx in 0usize..8, ry_offset in 1usize..8, which in 0usize..3,
    ) {
        // ABCD/SBCD Dx,Dx doubles (or zeroes) Dx; keep the operands apart.
        let ry = (rx + ry_offset) % 8;
        let mut d = d;
        d[ry] = (d[ry] & !0xFF) | u32::from(src);
        d[rx] = (d[rx] & !0xFF) | u32::from(dst);
        let before = Ccr::of(ccr);
        let x = i32::from(before.x);
        let (opcode, t) = match which {
            0 => (0xC100 | (rx as u16) << 9 | ry as u16, dec(dst) + dec(src) + x),
            1 => (0x8100 | (rx as u16) << 9 | ry as u16, dec(dst) - dec(src) - x),
            _ => (0x4800 | rx as u16, -dec(dst) - x),
        };
        let cpu = run_d(d, ccr, opcode);
        let want = to_bcd(t);
        let carry = !(0..100).contains(&t);
        let f = Ccr::from_cpu(&cpu);
        prop_assert_eq!(cpu.d[rx], (d[rx] & !0xFF) | u32::from(want));
        prop_assert_eq!((f.x, f.c), (carry, carry));
        prop_assert_eq!(f.z, before.z && want == 0);
        assert_untouched(&d, &cpu, &[rx])?;
    }
}

proptest! {
    /// Multi-precision memory arithmetic: ADDX.B/SUBX.B and ABCD/SBCD with
    /// -(Ay),-(Ax) walked over 4-byte numbers equal 32-bit binary or 8-digit
    /// decimal arithmetic, with sticky Z over the whole number and A0/A1
    /// left pointing at the start of each operand.
    #[test]
    fn predecrement_chains_are_multi_precision(
        a in 0u32..100_000_000, b in 0u32..100_000_000, x_in: bool,
        which in 0usize..4,
    ) {
        let decimal = which >= 2;
        let subtract = which % 2 == 1;
        let encode = |v: u32| -> [u8; 4] {
            if decimal {
                let mut out = [0u8; 4];
                let mut v = v;
                for byte in out.iter_mut().rev() {
                    *byte = to_bcd((v % 100) as i32);
                    v /= 100;
                }
                out
            } else {
                v.to_be_bytes()
            }
        };
        // Source at 0x2000..0x2004 (A0 = 0x2004), destination at 0x3000.. (A1).
        let mut bus = Ram(vec![0; 0x1_0000]);
        for (i, (s, d)) in encode(b).iter().zip(encode(a)).enumerate() {
            bus.0[0x2000 + i] = *s;
            bus.0[0x3000 + i] = d;
        }
        let mut cpu = Cpu::new();
        cpu.pc = PC;
        cpu.a[0] = 0x2004;
        cpu.a[1] = 0x3004;
        cpu.sr = StatusRegister::new(0x2700 | 0x04 | if x_in { 0x10 } else { 0 });
        // 1101/1001/1100/1000 001 1 00 00 1 000: op -(A0),-(A1).
        let opcode = [0xD308u16, 0x9308, 0xC308, 0x8308][which];
        for _ in 0..4 {
            execute_instruction(&mut cpu, opcode, &mut bus);
        }
        let got: [u8; 4] = bus.0[0x3000..0x3004].try_into().unwrap();
        let x = i64::from(x_in);
        let t = if subtract {
            i64::from(a) - i64::from(b) - x
        } else {
            i64::from(a) + i64::from(b) + x
        };
        let modulus: i64 = if decimal { 100_000_000 } else { 1 << 32 };
        let want = encode(t.rem_euclid(modulus) as u32);
        let carry = !(0..modulus).contains(&t);
        prop_assert_eq!(got, want);
        let f = Ccr::from_cpu(&cpu);
        prop_assert_eq!((f.c, f.x), (carry, carry));
        prop_assert_eq!(f.z, want == [0; 4]);
        prop_assert_eq!((cpu.a[0], cpu.a[1]), (0x2000, 0x3000));
        let src: [u8; 4] = bus.0[0x2000..0x2004].try_into().unwrap();
        prop_assert_eq!(src, encode(b));
    }
}

// ── Regressions ──────────────────────────────────────────────────────────

/// DIVS of `0x8000_0000` by -1 overflows (the quotient 2^31 does not fit in
/// 16 bits). It used to panic: the executor divided in `i32`, where
/// `i32::MIN / -1` overflows.
#[test]
fn divs_min_by_minus_one_overflows_without_panicking() {
    let mut d = [0u32; 8];
    d[0] = 0x8000_0000;
    d[1] = 0xFFFF; // -1 as a word
    let cpu = run_d(d, 0, 0x81C1); // DIVS.W D1,D0
    assert_eq!(cpu.d[0], 0x8000_0000);
    assert!(cpu.sr.flag(StatusRegister::V));
    assert!(!cpu.sr.flag(StatusRegister::C));
}
