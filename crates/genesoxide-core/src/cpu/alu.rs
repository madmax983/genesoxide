//! 68000 integer ALU core: the ADD/SUB family and condition-code tests.
//!
//! Every ADD, ADDA-free add (ADD, ADDI, ADDQ, ADDX) and every subtract or
//! compare (SUB, SUBI, SUBQ, SUBX, NEG, NEGX, CMP, CMPA, CMPI, CMPM) computes
//! its value and X/N/Z/V/C flags here. Bcc, DBcc and Scc evaluate their
//! condition field with [`condition`].
//!
//! The functions work on the operands truncated to the operation size, in
//! `u64` so that a long add cannot overflow, and use comparisons rather than
//! bit tricks so the code reads like the arithmetic it implements.
//! `verus/cpu_alu.rs` mirrors this file and proves, for every operand, size
//! and extend bit, that:
//!
//! * the value is the sum or difference modulo 2^n;
//! * C is the unsigned carry or borrow, V the signed overflow, N the sign of
//!   the value and Z its zero test;
//! * after a compare, each of the 16 conditions means the comparison its
//!   mnemonic names (HI is unsigned `dst > src`, GE is signed `dst >= src`, ...).
//!
//! The unit tests and property tests below check the same facts against an
//! independent model in `i64`/`u64` arithmetic. Change the Verus file first,
//! then this one.

use super::decode::InstructionSize;

/// Value and condition flags of an add or subtract.
///
/// `value` is truncated to the operation size. X is not listed: every
/// instruction that sets X sets it equal to C.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // one bool per CCR flag, as on hardware
pub struct AluResult {
    /// Result, truncated to the operation size.
    pub value: u32,
    /// Negative: the sign bit of `value`.
    pub n: bool,
    /// Zero: `value == 0`.
    pub z: bool,
    /// Overflow: the signed result does not fit the operation size.
    pub v: bool,
    /// Carry (add) or borrow (subtract) out of the operation size.
    pub c: bool,
}

/// All-ones mask of the operation size: `2^n - 1`.
#[must_use]
pub const fn mask(size: InstructionSize) -> u64 {
    match size {
        InstructionSize::Byte => 0xFF,
        InstructionSize::Word => 0xFFFF,
        InstructionSize::Long => 0xFFFF_FFFF,
    }
}

/// Sign bit of the operation size: `2^(n-1)`.
#[must_use]
pub const fn sign_bit(size: InstructionSize) -> u64 {
    match size {
        InstructionSize::Byte => 0x80,
        InstructionSize::Word => 0x8000,
        InstructionSize::Long => 0x8000_0000,
    }
}

/// `dst + src + x`, truncated to `size`, with its flags.
///
/// ADD, ADDI and ADDQ pass `x = false`; ADDX passes the X flag. ADDX keeps
/// Z set only if it was already set ("sticky" Z); the caller applies that.
#[must_use]
pub const fn add(src: u32, dst: u32, extend: bool, size: InstructionSize) -> AluResult {
    let max = mask(size);
    let half = sign_bit(size);
    let s = src as u64 & max;
    let d = dst as u64 & max;
    let sum = d + s + extend as u64;
    let carry = sum > max;
    let res = if carry { sum - (max + 1) } else { sum };
    let (s_neg, d_neg, r_neg) = (s >= half, d >= half, res >= half);
    AluResult {
        value: res as u32,
        n: r_neg,
        z: res == 0,
        // Operands of equal sign and a result of the other sign.
        v: s_neg == d_neg && r_neg != d_neg,
        c: carry,
    }
}

/// `dst - src - x`, truncated to `size`, with its flags.
///
/// SUB, SUBI, SUBQ and CMP pass `x = false`; SUBX passes the X flag. NEG and
/// NEGX are `sub(val, 0, ...)`. CMP leaves X unchanged; SUBX and NEGX keep Z
/// sticky. The callers apply both.
#[must_use]
pub const fn sub(src: u32, dst: u32, extend: bool, size: InstructionSize) -> AluResult {
    let max = mask(size);
    let half = sign_bit(size);
    let s = src as u64 & max;
    let d = dst as u64 & max;
    let sx = s + extend as u64;
    let borrow = sx > d;
    let res = if borrow { d + (max + 1) - sx } else { d - sx };
    let (s_neg, d_neg, r_neg) = (s >= half, d >= half, res >= half);
    AluResult {
        value: res as u32,
        n: r_neg,
        z: res == 0,
        // Operands of different sign and a result whose sign is not dst's.
        v: s_neg != d_neg && r_neg != d_neg,
        c: borrow,
    }
}

/// Evaluates a 68000 condition field (the low 4 bits of `cond`) against the
/// N, Z, V and C flags. Used by Bcc, DBcc and Scc.
#[must_use]
#[allow(clippy::fn_params_excessive_bools)] // the four CCR flags the test reads
pub const fn condition(n: bool, z: bool, v: bool, c: bool, cond: u8) -> bool {
    match cond & 0xF {
        0x0 => true,         // T
        0x1 => false,        // F
        0x2 => !c && !z,     // HI
        0x3 => c || z,       // LS
        0x4 => !c,           // CC (HS)
        0x5 => c,            // CS (LO)
        0x6 => !z,           // NE
        0x7 => z,            // EQ
        0x8 => !v,           // VC
        0x9 => v,            // VS
        0xA => !n,           // PL
        0xB => n,            // MI
        0xC => n == v,       // GE
        0xD => n != v,       // LT
        0xE => !z && n == v, // GT
        _ => z || n != v,    // LE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const SIZES: [InstructionSize; 3] = [
        InstructionSize::Byte,
        InstructionSize::Word,
        InstructionSize::Long,
    ];

    /// Bit width of a size, for the reference model.
    const fn bits(size: InstructionSize) -> u32 {
        match size {
            InstructionSize::Byte => 8,
            InstructionSize::Word => 16,
            InstructionSize::Long => 32,
        }
    }

    /// Unsigned value of the low `bits(size)` bits.
    fn unsigned(x: u32, size: InstructionSize) -> i64 {
        i64::from(x) & ((1i64 << bits(size)) - 1)
    }

    /// Two's-complement value of the low `bits(size)` bits.
    fn signed(x: u32, size: InstructionSize) -> i64 {
        let u = unsigned(x, size);
        if u >= 1i64 << (bits(size) - 1) {
            u - (1i64 << bits(size))
        } else {
            u
        }
    }

    fn size_strategy() -> impl Strategy<Value = InstructionSize> {
        prop::sample::select(SIZES.to_vec())
    }

    #[test]
    fn add_byte_examples() {
        // 0x7F + 1: signed overflow, no carry.
        let r = add(1, 0x7F, false, InstructionSize::Byte);
        assert_eq!(
            (r.value, r.n, r.z, r.v, r.c),
            (0x80, true, false, true, false)
        );
        // 0xFF + 1: carry out, zero result, no overflow.
        let r = add(1, 0xFF, false, InstructionSize::Byte);
        assert_eq!((r.value, r.n, r.z, r.v, r.c), (0, false, true, false, true));
        // Upper bits of the operands are ignored.
        let r = add(0xABCD_0001, 0x1234_00FF, false, InstructionSize::Byte);
        assert_eq!(r.value, 0);
    }

    #[test]
    fn addx_carry_in_reaches_the_carry_out() {
        // 0xFFFF + 0 + X: the carry comes only from the extend bit.
        let r = add(0, 0xFFFF, true, InstructionSize::Word);
        assert_eq!((r.value, r.z, r.c), (0, true, true));
        let r = add(0xFFFF_FFFF, 0xFFFF_FFFF, true, InstructionSize::Long);
        assert_eq!((r.value, r.c, r.v), (0xFFFF_FFFF, true, false));
    }

    #[test]
    fn sub_long_examples() {
        // 0 - 1: borrow, negative, no overflow.
        let r = sub(1, 0, false, InstructionSize::Long);
        assert_eq!(
            (r.value, r.n, r.z, r.v, r.c),
            (0xFFFF_FFFF, true, false, false, true)
        );
        // 0x8000_0000 - 1: signed overflow (MIN - 1), no borrow.
        let r = sub(1, 0x8000_0000, false, InstructionSize::Long);
        assert_eq!((r.value, r.v, r.c), (0x7FFF_FFFF, true, false));
    }

    #[test]
    fn negx_of_zero_with_extend_borrows() {
        // NEGX.B of 0 with X=1: 0 - 0 - 1 = 0xFF, borrow.
        let r = sub(0, 0, true, InstructionSize::Byte);
        assert_eq!((r.value, r.c, r.v, r.n), (0xFF, true, false, true));
        // NEG of the most negative value overflows to itself.
        let r = sub(0x8000, 0, false, InstructionSize::Word);
        assert_eq!((r.value, r.v, r.c), (0x8000, true, true));
    }

    #[test]
    fn condition_table_matches_the_prm() {
        // (n, z, v, c) = all clear: T, HI, CC, NE, VC, PL, GE, GT hold.
        let held: Vec<u8> = (0..16)
            .filter(|&cc| condition(false, false, false, false, cc))
            .collect();
        assert_eq!(held, vec![0x0, 0x2, 0x4, 0x6, 0x8, 0xA, 0xC, 0xE]);
        // Every flag set: T, LS, CS, EQ, VS, MI, GE (n == v), LE.
        let held: Vec<u8> = (0..16)
            .filter(|&cc| condition(true, true, true, true, cc))
            .collect();
        assert_eq!(held, vec![0x0, 0x3, 0x5, 0x7, 0x9, 0xB, 0xC, 0xF]);
    }

    proptest! {
        /// ADD/ADDX agree with wide integer arithmetic for every size.
        #[test]
        fn add_matches_integer_model(
            src: u32, dst: u32, x: bool, size in size_strategy()
        ) {
            let r = add(src, dst, x, size);
            let w = 1i64 << bits(size);
            let total = unsigned(dst, size) + unsigned(src, size) + i64::from(x);
            let stotal = signed(dst, size) + signed(src, size) + i64::from(x);
            prop_assert_eq!(i64::from(r.value), total % w);
            prop_assert_eq!(r.c, total >= w);
            prop_assert_eq!(r.v, stotal < -(w / 2) || stotal >= w / 2);
            prop_assert_eq!(r.z, r.value == 0);
            prop_assert_eq!(r.n, signed(r.value, size) < 0);
        }

        /// SUB/SUBX/NEG/NEGX/CMP agree with wide integer arithmetic.
        #[test]
        fn sub_matches_integer_model(
            src: u32, dst: u32, x: bool, size in size_strategy()
        ) {
            let r = sub(src, dst, x, size);
            let w = 1i64 << bits(size);
            let total = unsigned(dst, size) - unsigned(src, size) - i64::from(x);
            let stotal = signed(dst, size) - signed(src, size) - i64::from(x);
            prop_assert_eq!(i64::from(r.value), total.rem_euclid(w));
            prop_assert_eq!(r.c, total < 0);
            prop_assert_eq!(r.v, stotal < -(w / 2) || stotal >= w / 2);
            prop_assert_eq!(r.z, r.value == 0);
            prop_assert_eq!(r.n, signed(r.value, size) < 0);
        }

        /// After CMP, every condition means the comparison it names.
        #[test]
        fn conditions_after_cmp_mean_the_comparison(
            src: u32, dst: u32, size in size_strategy()
        ) {
            let r = sub(src, dst, false, size);
            let cc = |c: u8| condition(r.n, r.z, r.v, r.c, c);
            let (ud, us) = (unsigned(dst, size), unsigned(src, size));
            let (sd, ss) = (signed(dst, size), signed(src, size));
            prop_assert_eq!(cc(0x2), ud > us);  // HI
            prop_assert_eq!(cc(0x3), ud <= us); // LS
            prop_assert_eq!(cc(0x4), ud >= us); // CC/HS
            prop_assert_eq!(cc(0x5), ud < us);  // CS/LO
            prop_assert_eq!(cc(0x6), ud != us); // NE
            prop_assert_eq!(cc(0x7), ud == us); // EQ
            prop_assert_eq!(cc(0xC), sd >= ss); // GE
            prop_assert_eq!(cc(0xD), sd < ss);  // LT
            prop_assert_eq!(cc(0xE), sd > ss);  // GT
            prop_assert_eq!(cc(0xF), sd <= ss); // LE
        }

        /// Conditions come in complementary pairs (cc, cc | 1): T/F, HI/LS,
        /// CC/CS, NE/EQ, VC/VS, PL/MI, GE/LT, GT/LE.
        #[test]
        fn condition_pairs_are_complements(
            n: bool, z: bool, v: bool, c: bool, cc in 0u8..8
        ) {
            let even = condition(n, z, v, c, cc * 2);
            let odd = condition(n, z, v, c, cc * 2 + 1);
            prop_assert_ne!(even, odd);
        }

        /// Subtracting what was added gives the original operand back, and
        /// the carry of the add is the borrow of the undo.
        #[test]
        fn sub_undoes_add(src: u32, dst: u32, size in size_strategy()) {
            let sum = add(src, dst, false, size);
            let back = sub(src, sum.value, false, size);
            prop_assert_eq!(i64::from(back.value), unsigned(dst, size));
            prop_assert_eq!(back.c, sum.c);
        }
    }
}
