//! Floating-point functions the core needs that `core` does not provide.
//!
//! `core` has no `sin`, `exp`, `powf` and friends: they come from the platform
//! math library, which `no_std` targets lack. Every build, `std` or not, uses
//! the pure-Rust [`libm`] port of musl here, so a filter coefficient is the
//! same bits on the desktop, in CI and on an ESP32-S3.

/// `sin(x)`.
pub fn sin(x: f32) -> f32 {
    libm::sinf(x)
}

/// `cos(x)`.
pub fn cos(x: f32) -> f32 {
    libm::cosf(x)
}

/// `tan(x)`.
pub fn tan(x: f32) -> f32 {
    libm::tanf(x)
}

/// `tanh(x)`.
pub fn tanh(x: f32) -> f32 {
    libm::tanhf(x)
}

/// `sqrt(x)`, correctly rounded like every IEEE square root.
pub fn sqrt(x: f32) -> f32 {
    libm::sqrtf(x)
}

/// `e^x`.
pub fn exp(x: f32) -> f32 {
    libm::expf(x)
}

/// `base^e`.
pub fn powf(base: f32, e: f32) -> f32 {
    libm::powf(base, e)
}

/// `x` rounded to the nearest integer, halves away from zero.
pub fn round(x: f32) -> f32 {
    libm::roundf(x)
}

/// `x` rounded to the nearest integer, halves away from zero.
pub fn round_f64(x: f64) -> f64 {
    libm::round(x)
}

/// `tan(x)` in double precision.
pub fn tan_f64(x: f64) -> f64 {
    libm::tan(x)
}

/// `atan(x)` in double precision.
pub fn atan_f64(x: f64) -> f64 {
    libm::atan(x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Units in the last place between `a` and `b` (both finite, same sign).
    fn ulps32(a: f32, b: f32) -> u32 {
        a.to_bits().abs_diff(b.to_bits())
    }

    fn ulps64(a: f64, b: f64) -> u64 {
        a.to_bits().abs_diff(b.to_bits())
    }

    #[test]
    fn exact_values() {
        assert_eq!(sin(0.0), 0.0);
        assert_eq!(cos(0.0), 1.0);
        assert_eq!(tan(0.0), 0.0);
        assert_eq!(tanh(0.0), 0.0);
        assert_eq!(exp(0.0), 1.0);
        assert_eq!(sqrt(2.25), 1.5);
        assert_eq!(powf(10.0, 2.0), 100.0);
        assert_eq!(round(2.5), 3.0);
        assert_eq!(round(-2.5), -3.0);
        assert_eq!(round_f64(0.5), 1.0);
        assert_eq!(atan_f64(0.0), 0.0);
        assert_eq!(tan_f64(0.0), 0.0);
    }

    proptest! {
        /// Close to the platform library on the ranges the audio filters
        /// use: 1 ulp, except `tanhf` at up to 3 (a 2M-point sweep of
        /// -3.2..3.2 against glibc found no larger gap). The audio goldens
        /// did not move when the core switched to `libm`.
        #[test]
        fn f32_matches_platform(x in -3.2f32..3.2) {
            prop_assert!(ulps32(sin(x), x.sin()) <= 1 || (sin(x) - x.sin()).abs() < 1e-7);
            prop_assert!(ulps32(cos(x), x.cos()) <= 1 || (cos(x) - x.cos()).abs() < 1e-7);
            prop_assert!(ulps32(tanh(x), x.tanh()) <= 3 || (tanh(x) - x.tanh()).abs() < 1e-7);
            prop_assert!(ulps32(exp(x), x.exp()) <= 1);
            prop_assert!(ulps32(powf(10.0, x), 10.0f32.powf(x)) <= 1);
            prop_assert_eq!(round(x * 1000.0).to_bits(), (x * 1000.0).round().to_bits());
            prop_assert_eq!(sqrt(x.abs()).to_bits(), x.abs().sqrt().to_bits());
        }

        #[test]
        fn tan_matches_platform(x in -1.5f32..1.5) {
            prop_assert!(ulps32(tan(x), x.tan()) <= 1 || (tan(x) - x.tan()).abs() < 1e-7);
        }

        #[test]
        fn f64_matches_platform(x in -1.0e6f64..1.0e6) {
            prop_assert!(ulps64(atan_f64(x), x.atan()) <= 1);
            prop_assert!(ulps64(tan_f64(x / 1.0e6), (x / 1.0e6).tan()) <= 1);
            prop_assert_eq!(round_f64(x).to_bits(), x.round().to_bits());
        }
    }
}
