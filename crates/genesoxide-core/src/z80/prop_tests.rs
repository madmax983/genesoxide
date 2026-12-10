//! Property tests of Z80 instruction semantics.
//!
//! Each test runs real opcodes through [`execute_instruction`] on a random
//! register file and flag byte and compares the outcome with an independent
//! model in wide integer arithmetic. They complement the per-opcode
//! `SingleStepTests/z80` vectors in the test harness (fixed samples of exact
//! hardware traces) by sweeping the input space and checking meaning:
//! unsigned carry and signed overflow, half carry, parity, the undocumented
//! X/Y bits, which flags an instruction must keep (INC/DEC keep C, ADD HL keeps
//! S/Z/PV, BIT keeps C), multi-precision chains, and DAA after BCD arithmetic.

// The reference models use the manuals' operand names (a, b, c, d, s, v, x, ...).
#![allow(clippy::many_single_char_names)]

use super::execute::{Bus, execute_instruction};
use super::{FLAG_C, FLAG_H, FLAG_N, FLAG_PV, FLAG_S, FLAG_X, FLAG_Y, FLAG_Z, Z80};
use proptest::prelude::*;

// ── Harness ──────────────────────────────────────────────────────────────

struct Ram(Vec<u8>);

impl Bus for Ram {
    fn read_byte(&mut self, addr: u16) -> u8 {
        self.0[usize::from(addr)]
    }
    fn write_byte(&mut self, addr: u16, val: u8) {
        self.0[usize::from(addr)] = val;
    }
    fn read_port(&mut self, _port: u16) -> u8 {
        0xFF
    }
    fn write_port(&mut self, _port: u16, _val: u8) {}
}

/// Where test programs start.
const PC: u16 = 0x0100;

/// The eight-register file a test controls: B, C, D, E, H, L, F, A.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Regs([u8; 8]);

impl Regs {
    /// Register by the 3-bit opcode index (B C D E H L - A); 6 is (HL).
    const fn get(self, r: usize) -> u8 {
        self.0[r]
    }
    const fn f(self) -> u8 {
        self.0[6]
    }
    const fn a(self) -> u8 {
        self.0[7]
    }
    const fn pair(self, hi: usize) -> u16 {
        u16::from_be_bytes([self.0[hi], self.0[hi + 1]])
    }
}

fn load(cpu: &mut Z80, r: Regs) {
    let [b, c, d, e, h, l, f, a] = r.0;
    cpu.b = b;
    cpu.c = c;
    cpu.d = d;
    cpu.e = e;
    cpu.h = h;
    cpu.l = l;
    cpu.f = f;
    cpu.a = a;
}

const fn save(cpu: &Z80) -> Regs {
    Regs([cpu.b, cpu.c, cpu.d, cpu.e, cpu.h, cpu.l, cpu.f, cpu.a])
}

/// Runs `program` from [`PC`] for `steps` instructions.
fn run(r: Regs, program: &[u8], steps: usize) -> Z80 {
    let mut bus = Ram(vec![0; 0x1_0000]);
    bus.0[usize::from(PC)..usize::from(PC) + program.len()].copy_from_slice(program);
    let mut cpu = Z80::new();
    load(&mut cpu, r);
    cpu.pc = PC;
    cpu.sp = 0xF000;
    cpu.ix = 0x1234;
    cpu.iy = 0x5678;
    for _ in 0..steps {
        execute_instruction(&mut cpu, &mut bus);
    }
    cpu
}

fn run1(r: Regs, program: &[u8]) -> Z80 {
    run(r, program, 1)
}

fn regs() -> impl Strategy<Value = Regs> {
    prop::array::uniform8(prop_oneof![
        3 => any::<u8>(),
        1 => prop::sample::select(vec![0u8, 1, 0x0F, 0x10, 0x7F, 0x80, 0xFF]),
    ])
    .prop_map(Regs)
}

/// An 8-bit register index other than (HL).
fn reg8() -> impl Strategy<Value = usize> {
    prop::sample::select(vec![0usize, 1, 2, 3, 4, 5, 7])
}

const fn parity(v: u8) -> bool {
    v.count_ones().is_multiple_of(2)
}

/// S, Z, X, Y and parity of an 8-bit result, as F bits.
const fn szxyp(v: u8) -> u8 {
    let mut f = v & (FLAG_S | FLAG_X | FLAG_Y);
    if v == 0 {
        f |= FLAG_Z;
    }
    if parity(v) {
        f |= FLAG_PV;
    }
    f
}

const fn bit(cond: bool, flag: u8) -> u8 {
    if cond { flag } else { 0 }
}

/// Asserts the registers outside `changed` (indices into [`Regs`]) and the
/// index/stack registers kept their values.
fn assert_kept(before: Regs, cpu: &Z80, changed: &[usize]) -> Result<(), TestCaseError> {
    let after = save(cpu);
    for i in 0..8 {
        if !changed.contains(&i) {
            prop_assert_eq!(after.0[i], before.0[i], "register {} changed", i);
        }
    }
    prop_assert_eq!((cpu.sp, cpu.ix, cpu.iy), (0xF000, 0x1234, 0x5678));
    Ok(())
}

// ── 8-bit arithmetic and logic ───────────────────────────────────────────

/// Reference model of `ALU A,v` (op = ADD ADC SUB SBC AND XOR OR CP).
/// Returns (new A, F).
fn alu_model(op: u8, a: u8, v: u8, f_in: u8) -> (u8, u8) {
    let c = i32::from(f_in & FLAG_C != 0 && (op == 1 || op == 3));
    let (ai, vi) = (i32::from(a), i32::from(v));
    let (sa, sv) = (i32::from(a as i8), i32::from(v as i8));
    match op {
        0 | 1 => {
            let t = ai + vi + c;
            let r = t as u8;
            let f = szxyp(r) & !FLAG_PV
                | bit((ai & 0xF) + (vi & 0xF) + c > 0xF, FLAG_H)
                | bit(!(-128..=127).contains(&(sa + sv + c)), FLAG_PV)
                | bit(t > 0xFF, FLAG_C);
            (r, f)
        }
        2 | 3 | 7 => {
            let t = ai - vi - c;
            let r = t as u8;
            let mut f = szxyp(r) & !FLAG_PV
                | FLAG_N
                | bit((ai & 0xF) - (vi & 0xF) - c < 0, FLAG_H)
                | bit(!(-128..=127).contains(&(sa - sv - c)), FLAG_PV)
                | bit(t < 0, FLAG_C);
            if op == 7 {
                // CP keeps A and takes X/Y from the operand.
                f = (f & !(FLAG_X | FLAG_Y)) | (v & (FLAG_X | FLAG_Y));
                return (a, f);
            }
            (r, f)
        }
        4 => (a & v, szxyp(a & v) | FLAG_H),
        5 => (a ^ v, szxyp(a ^ v)),
        _ => (a | v, szxyp(a | v)),
    }
}

proptest! {
    /// ADD/ADC/SUB/SBC/AND/XOR/OR/CP A,r and A,n.
    #[test]
    fn alu_a_matches_model(r in regs(), op in 0u8..8, src in reg8(), imm: u8, immediate: bool) {
        let (cpu, v) = if immediate {
            // 0xC6 | op << 3, n.
            (run1(r, &[0xC6 | op << 3, imm]), imm)
        } else {
            (run1(r, &[0x80 | op << 3 | src as u8]), r.get(src))
        };
        let (a, f) = alu_model(op, r.a(), v, r.f());
        prop_assert_eq!((cpu.a, cpu.f), (a, f), "op {} a={:02X} v={:02X}", op, r.a(), v);
        prop_assert_eq!(cpu.pc, PC + if immediate { 2 } else { 1 });
        assert_kept(r, &cpu, &[6, 7])?;
    }

    /// INC r / DEC r: C is kept, PV flags the signed wrap (0x7F->0x80 for
    /// INC, 0x80->0x7F for DEC), H the nibble carry/borrow.
    #[test]
    fn inc_dec_keep_carry(r in regs(), dst in reg8(), dec: bool) {
        let opcode = (dst as u8) << 3 | if dec { 0x05 } else { 0x04 };
        let cpu = run1(r, &[opcode]);
        let v = r.get(dst);
        let want = if dec { v.wrapping_sub(1) } else { v.wrapping_add(1) };
        let f = szxyp(want) & !FLAG_PV
            | (r.f() & FLAG_C)
            | bit(dec, FLAG_N)
            | bit(if dec { v.trailing_zeros() >= 4 } else { v & 0xF == 0xF }, FLAG_H)
            | bit(if dec { v == 0x80 } else { v == 0x7F }, FLAG_PV);
        prop_assert_eq!(save(&cpu).get(dst), want);
        prop_assert_eq!(cpu.f, f);
        assert_kept(r, &cpu, &[dst, 6])?;
    }

    /// NEG is 0 - A; CPL is !A with H and N set and S/Z/PV/C kept.
    #[test]
    fn neg_and_cpl(r in regs()) {
        let cpu = run1(r, &[0xED, 0x44]);
        let (a, f) = alu_model(2, 0, r.a(), 0);
        prop_assert_eq!((cpu.a, cpu.f), (a, f));
        assert_kept(r, &cpu, &[6, 7])?;

        let cpu = run1(r, &[0x2F]);
        let keep = r.f() & (FLAG_S | FLAG_Z | FLAG_PV | FLAG_C);
        let na = !r.a();
        prop_assert_eq!(cpu.a, na);
        prop_assert_eq!(cpu.f, keep | FLAG_H | FLAG_N | (na & (FLAG_X | FLAG_Y)));
    }

    /// SCF sets C; CCF inverts it and moves the old C into H. Both clear N
    /// and keep S/Z/PV. (X/Y depend on the Q latch and are left to SST.)
    #[test]
    fn scf_ccf(r in regs()) {
        let keep = FLAG_S | FLAG_Z | FLAG_PV;
        let scf = run1(r, &[0x37]);
        prop_assert_eq!(scf.f & !(FLAG_X | FLAG_Y), (r.f() & keep) | FLAG_C);
        let ccf = run1(r, &[0x3F]);
        let old_c = r.f() & FLAG_C != 0;
        prop_assert_eq!(
            ccf.f & !(FLAG_X | FLAG_Y),
            (r.f() & keep) | bit(old_c, FLAG_H) | bit(!old_c, FLAG_C)
        );
    }

    /// ADD A,B then SUB B gives A back; ADD's carry is SUB's borrow.
    #[test]
    fn sub_undoes_add(r in regs()) {
        let cpu = run(r, &[0x80, 0x90], 1);
        let back = run(save(&cpu), &[0x90], 1);
        prop_assert_eq!(back.a, r.a());
        prop_assert_eq!(back.f & FLAG_C, cpu.f & FLAG_C);
    }
}

// ── 16-bit arithmetic ────────────────────────────────────────────────────

/// Index into [`Regs`] of the high byte of BC, DE, HL (rr = 0..=2).
const fn pair_hi(rr: usize) -> usize {
    rr * 2
}

proptest! {
    /// ADD HL,rr: C from bit 15, H from bit 11, N cleared, X/Y from the high
    /// byte of the result, S/Z/PV kept.
    #[test]
    fn add_hl(r in regs(), rr in 0usize..3) {
        let cpu = run1(r, &[0x09 | (rr as u8) << 4]);
        let (hl, v) = (u32::from(r.pair(4)), u32::from(r.pair(pair_hi(rr))));
        let t = hl + v;
        let res = t as u16;
        prop_assert_eq!(cpu.hl(), res);
        let f = (r.f() & (FLAG_S | FLAG_Z | FLAG_PV))
            | ((res >> 8) as u8 & (FLAG_X | FLAG_Y))
            | bit((hl & 0xFFF) + (v & 0xFFF) > 0xFFF, FLAG_H)
            | bit(t > 0xFFFF, FLAG_C);
        prop_assert_eq!(cpu.f, f);
        assert_kept(r, &cpu, &[4, 5, 6])?;
    }

    /// ADC HL,rr and SBC HL,rr: full 16-bit flags.
    #[test]
    fn adc_sbc_hl(r in regs(), rr in 0usize..3, sub: bool) {
        let opcode = if sub { 0x42 } else { 0x4A } | (rr as u8) << 4;
        let cpu = run1(r, &[0xED, opcode]);
        let c = i32::from(r.f() & FLAG_C != 0);
        let (hl, v) = (i32::from(r.pair(4)), i32::from(r.pair(pair_hi(rr))));
        let (shl, sv) = (i32::from(r.pair(4) as i16), i32::from(r.pair(pair_hi(rr)) as i16));
        let (t, st, h) = if sub {
            (hl - v - c, shl - sv - c, (hl & 0xFFF) - (v & 0xFFF) - c < 0)
        } else {
            (hl + v + c, shl + sv + c, (hl & 0xFFF) + (v & 0xFFF) + c > 0xFFF)
        };
        let res = t as u16;
        let f = ((res >> 8) as u8 & (FLAG_S | FLAG_X | FLAG_Y))
            | bit(res == 0, FLAG_Z)
            | bit(h, FLAG_H)
            | bit(!(-0x8000..=0x7FFF).contains(&st), FLAG_PV)
            | bit(sub, FLAG_N)
            | bit(!(0..=0xFFFF).contains(&t), FLAG_C);
        prop_assert_eq!(cpu.hl(), res);
        prop_assert_eq!(cpu.f, f);
        assert_kept(r, &cpu, &[4, 5, 6])?;
    }

    /// ADD HL,DE then ADC HL,BC over the high words is 32-bit addition;
    /// SBC HL,DE then SBC HL,BC (carry primed clear) is 32-bit subtraction.
    #[test]
    fn hl_chain_is_32_bit_arithmetic(a: u32, b: u32, sub: bool) {
        let mut r = Regs([0; 8]);
        r.0[2..4].copy_from_slice(&(b as u16).to_be_bytes()); // DE = b lo
        r.0[4..6].copy_from_slice(&(a as u16).to_be_bytes()); // HL = a lo
        let lo = run1(r, if sub { &[0xED, 0x52] } else { &[0x19] });
        let mut r2 = save(&lo);
        let lo_word = lo.hl();
        r2.0[0..2].copy_from_slice(&((b >> 16) as u16).to_be_bytes()); // BC = b hi
        r2.0[4..6].copy_from_slice(&((a >> 16) as u16).to_be_bytes()); // HL = a hi
        let hi = run1(r2, if sub { &[0xED, 0x42] } else { &[0xED, 0x4A] });
        let got = u32::from(hi.hl()) << 16 | u32::from(lo_word);
        let (want, carry) = if sub { a.overflowing_sub(b) } else { a.overflowing_add(b) };
        prop_assert_eq!(got, want);
        prop_assert_eq!(hi.f & FLAG_C != 0, carry);
    }
}

// ── DAA ──────────────────────────────────────────────────────────────────

fn bcd() -> impl Strategy<Value = u8> {
    (0u8..100).prop_map(|v| (v / 10) << 4 | (v % 10))
}

const fn dec(b: u8) -> i32 {
    ((b >> 4) * 10 + (b & 0xF)) as i32
}

proptest! {
    /// ADD/ADC/SUB/SBC A,B on BCD bytes followed by DAA is decimal
    /// arithmetic mod 100, with C the decimal carry or borrow.
    #[test]
    fn daa_after_bcd_arithmetic(a in bcd(), v in bcd(), carry: bool, op in 0u8..4) {
        let mut r = Regs([0; 8]);
        r.0[0] = v;
        r.0[7] = a;
        r.0[6] = bit(carry, FLAG_C);
        let cpu = run(r, &[0x80 | op << 3, 0x27], 2);
        let c = i32::from(carry && op % 2 == 1);
        let t = if op < 2 { dec(a) + dec(v) + c } else { dec(a) - dec(v) - c };
        let want = t.rem_euclid(100) as u8;
        prop_assert_eq!(cpu.a, ((want / 10) << 4) | (want % 10), "t={}", t);
        prop_assert_eq!(cpu.f & FLAG_C != 0, !(0..100).contains(&t));
        prop_assert_eq!(cpu.f & FLAG_Z != 0, want == 0);
        prop_assert_eq!(cpu.f & FLAG_N != 0, op >= 2);
        prop_assert_eq!(cpu.f & FLAG_PV != 0, parity(cpu.a));
    }
}

// ── Rotates, shifts and bit operations ───────────────────────────────────

/// Reference model of the CB-prefixed rotate/shift `op` (RLC RRC RL RR SLA
/// SRA SLL SRL) applied to `v` with carry-in `c`. Returns (result, carry out).
const fn rot_model(op: u8, v: u8, c: bool) -> (u8, bool) {
    match op {
        0 => (v.rotate_left(1), v & 0x80 != 0),
        1 => (v.rotate_right(1), v & 1 != 0),
        2 => (v << 1 | c as u8, v & 0x80 != 0),
        3 => (v >> 1 | (c as u8) << 7, v & 1 != 0),
        4 => (v << 1, v & 0x80 != 0),
        5 => (v >> 1 | (v & 0x80), v & 1 != 0),
        6 => (v << 1 | 1, v & 0x80 != 0),
        _ => (v >> 1, v & 1 != 0),
    }
}

proptest! {
    /// CB rotates and shifts on registers: S/Z/X/Y/P from the result, C the
    /// bit shifted out, H and N cleared.
    #[test]
    fn cb_rotates(r in regs(), op in 0u8..8, dst in reg8()) {
        let cpu = run1(r, &[0xCB, op << 3 | dst as u8]);
        let (want, c) = rot_model(op, r.get(dst), r.f() & FLAG_C != 0);
        prop_assert_eq!(save(&cpu).get(dst), want);
        prop_assert_eq!(cpu.f, szxyp(want) | bit(c, FLAG_C));
        assert_kept(r, &cpu, &[dst, 6])?;
    }

    /// RLCA/RRCA/RLA/RRA rotate A like the CB forms but keep S, Z and PV.
    #[test]
    fn accumulator_rotates(r in regs(), op in 0u8..4) {
        let cpu = run1(r, &[0x07 | op << 3]);
        let (want, c) = rot_model(op, r.a(), r.f() & FLAG_C != 0);
        prop_assert_eq!(cpu.a, want);
        let f = (r.f() & (FLAG_S | FLAG_Z | FLAG_PV))
            | (want & (FLAG_X | FLAG_Y))
            | bit(c, FLAG_C);
        prop_assert_eq!(cpu.f, f);
    }

    /// RLC then RRC (and RL then RR, which carry through C) are identities.
    #[test]
    fn rotate_round_trip(r in regs(), dst in reg8(), through_carry: bool) {
        let (left, right) = if through_carry { (0x10, 0x18) } else { (0x00, 0x08) };
        let cpu = run(r, &[0xCB, left | dst as u8, 0xCB, right | dst as u8], 2);
        prop_assert_eq!(save(&cpu).get(dst), r.get(dst));
        if through_carry {
            prop_assert_eq!(cpu.f & FLAG_C, r.f() & FLAG_C);
        }
    }

    /// BIT b,r: Z and PV = bit clear, S = bit 7 set, H set, N clear, C kept,
    /// X/Y from the register. SET/RES change only that bit and no flags.
    #[test]
    fn bit_set_res(r in regs(), b in 0u8..8, dst in reg8()) {
        let v = r.get(dst);
        let set = v & (1 << b) != 0;
        let cpu = run1(r, &[0xCB, 0x40 | b << 3 | dst as u8]);
        let f = bit(!set, FLAG_Z | FLAG_PV)
            | bit(b == 7 && set, FLAG_S)
            | FLAG_H
            | (r.f() & FLAG_C)
            | (v & (FLAG_X | FLAG_Y));
        prop_assert_eq!(cpu.f, f);
        assert_kept(r, &cpu, &[6])?;

        let res = run1(r, &[0xCB, 0x80 | b << 3 | dst as u8]);
        prop_assert_eq!(save(&res).get(dst), v & !(1 << b));
        prop_assert_eq!(res.f, r.f());
        let set_ = run1(r, &[0xCB, 0xC0 | b << 3 | dst as u8]);
        prop_assert_eq!(save(&set_).get(dst), v | (1 << b));
        prop_assert_eq!(set_.f, r.f());
    }
}
