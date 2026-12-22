//! Test-only YM2612 reference renderer backed by ymfm.

use crate::vgm::{
    Vgm, VgmCommand, VgmRenderer, cross_correlation, left_channel, peak, right_channel, rms,
};
use std::ffi::c_void;
use std::ptr::NonNull;

/// YM2612 reference renderer backed by ymfm.
pub struct Ymfm2612Renderer {
    ym: Ymfm2612,
    output_rate: f64,
    ym_native_rate: f64,
    ym_phase: f64,
}

pub struct YmfmComparison {
    pub samples: usize,
    pub correlation_left: f32,
    pub correlation_right: f32,
    pub rms_ratio_left: f32,
    pub peak_ratio_left: f32,
}

struct Ymfm2612 {
    raw: NonNull<c_void>,
}

unsafe extern "C" {
    fn ymfm2612_create() -> *mut c_void;
    fn ymfm2612_destroy(handle: *mut c_void);
    fn ymfm2612_reset(handle: *mut c_void);
    fn ymfm2612_sample_rate(handle: *mut c_void, input_clock: u32) -> u32;
    fn ymfm2612_write(handle: *mut c_void, port: u8, reg: u8, value: u8);
    fn ymfm2612_generate(handle: *mut c_void, left: *mut i32, right: *mut i32);
}

impl Ymfm2612Renderer {
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(7_670_453)
    }

    #[must_use]
    pub fn with_clock(ym_clock: u32) -> Self {
        let ym = Ymfm2612::new();
        let ym_native_rate = f64::from(ym.sample_rate(ym_clock));

        Self {
            ym,
            output_rate: 44_100.0,
            ym_native_rate,
            ym_phase: 0.0,
        }
    }

    pub fn render(&mut self, vgm: &Vgm) -> Vec<f32> {
        self.ym.reset();
        self.ym_phase = 0.0;

        let capacity = (vgm.header.total_samples as usize + 1024) * 2;
        let mut output = Vec::with_capacity(capacity);

        for cmd in &vgm.commands {
            match *cmd {
                VgmCommand::Ym2612Port0 { reg, val } => {
                    self.ym.write(0, reg, val);
                }
                VgmCommand::Ym2612Port1 { reg, val } => {
                    self.ym.write(1, reg, val);
                }
                VgmCommand::Psg { .. } => {}
                VgmCommand::Ym2612Reset => self.ym.reset(),
                VgmCommand::DacWrite { offset, wait } => {
                    if let Some(&byte) = vgm.dac_data.get(offset as usize) {
                        self.ym.write(0, 0x2A, byte);
                    }
                    if wait > 0 {
                        self.render_samples(u32::from(wait), &mut output);
                    }
                }
                VgmCommand::Wait { samples } => {
                    self.render_samples(u32::from(samples), &mut output);
                }
                VgmCommand::End => break,
                VgmCommand::Unknown { .. } => {}
            }
        }

        output
    }

    fn render_samples(&mut self, count: u32, output: &mut Vec<f32>) {
        let ym_ratio = self.ym_native_rate / self.output_rate;

        for _ in 0..count {
            self.ym_phase += ym_ratio;

            let mut left_acc = 0.0f64;
            let mut right_acc = 0.0f64;
            let mut ym_count = 0u32;

            while self.ym_phase >= 1.0 {
                self.ym_phase -= 1.0;
                let (left, right) = self.ym.generate_sample();
                left_acc += f64::from(left);
                right_acc += f64::from(right);
                ym_count += 1;
            }

            let (left, right) = if ym_count > 0 {
                (
                    (left_acc / f64::from(ym_count) / 32_768.0) as f32,
                    (right_acc / f64::from(ym_count) / 32_768.0) as f32,
                )
            } else {
                (0.0, 0.0)
            };

            output.push(left.clamp(-1.0, 1.0));
            output.push(right.clamp(-1.0, 1.0));
        }
    }

    #[must_use]
    pub fn compare_against_genesoxide(vgm: &Vgm) -> YmfmComparison {
        let mut genesoxide = VgmRenderer::with_clock(vgm.header.ym2612_clock);
        let mut ymfm = Self::with_clock(vgm.header.ym2612_clock);

        let genesoxide_samples = genesoxide.render(vgm);
        let ymfm_samples = ymfm.render(vgm);

        let left_genesoxide = left_channel(&genesoxide_samples);
        let right_genesoxide = right_channel(&genesoxide_samples);
        let left_ymfm = left_channel(&ymfm_samples);
        let right_ymfm = right_channel(&ymfm_samples);

        let n = left_genesoxide.len().min(left_ymfm.len());
        let left_corr = cross_correlation(&left_genesoxide[..n], &left_ymfm[..n]);
        let right_corr = cross_correlation(&right_genesoxide[..n], &right_ymfm[..n]);
        let genesoxide_rms = rms(&left_genesoxide[..n]);
        let ymfm_rms = rms(&left_ymfm[..n]);
        let genesoxide_peak = peak(&left_genesoxide[..n]);
        let ymfm_peak = peak(&left_ymfm[..n]);

        YmfmComparison {
            samples: n,
            correlation_left: left_corr,
            correlation_right: right_corr,
            rms_ratio_left: if ymfm_rms > 1e-6 {
                genesoxide_rms / ymfm_rms
            } else {
                0.0
            },
            peak_ratio_left: if ymfm_peak > 1e-6 {
                genesoxide_peak / ymfm_peak
            } else {
                0.0
            },
        }
    }
}

impl Ymfm2612 {
    fn new() -> Self {
        let raw = unsafe { ymfm2612_create() };
        let raw = NonNull::new(raw).expect("failed to create ymfm ym2612");
        Self { raw }
    }

    fn reset(&mut self) {
        unsafe { ymfm2612_reset(self.raw.as_ptr()) };
    }

    fn sample_rate(&self, input_clock: u32) -> u32 {
        unsafe { ymfm2612_sample_rate(self.raw.as_ptr(), input_clock) }
    }

    fn write(&mut self, port: u8, reg: u8, value: u8) {
        unsafe { ymfm2612_write(self.raw.as_ptr(), port, reg, value) };
    }

    fn generate_sample(&mut self) -> (i32, i32) {
        let mut left = 0;
        let mut right = 0;
        unsafe {
            ymfm2612_generate(self.raw.as_ptr(), &raw mut left, &raw mut right);
        }
        (left, right)
    }
}

impl Drop for Ymfm2612 {
    fn drop(&mut self) {
        unsafe { ymfm2612_destroy(self.raw.as_ptr()) };
    }
}

impl Default for Ymfm2612Renderer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vgm::VgmBuilder;
    use crate::vgm::{estimate_frequency, save_wav, zero_crossings};
    use genesoxide_core::ym2612::Ym2612;
    use std::path::Path;

    fn steady_window(samples: &[f32]) -> &[f32] {
        let start = 500.min(samples.len());
        let end = samples.len().saturating_sub(4_410).max(start);
        &samples[start..end]
    }

    #[test]
    fn ymfm_renderer_matches_vgm_sample_count() {
        let vgm = VgmBuilder::new().wait(4410).build();
        let mut renderer = Ymfm2612Renderer::new();
        let samples = renderer.render(&vgm);
        assert_eq!(samples.len(), 8820);
    }

    #[test]
    fn ymfm_renderer_produces_audible_single_operator_tone() {
        let vgm = VgmBuilder::new()
            .single_op_tone(541, 4, 0, 31)
            .wait(44100)
            .ym_write(0, 0x28, 0x00)
            .wait(4410)
            .build();

        let mut renderer = Ymfm2612Renderer::new();
        let samples = renderer.render(&vgm);
        let left = left_channel(&samples);
        let rms_val = rms(&left);
        let peak_val = peak(&left);

        assert!(
            rms_val > 0.001,
            "reference tone should be audible, got RMS {rms_val:.6}"
        );
        assert!(
            peak_val > 0.01,
            "reference tone peak too low: {peak_val:.6}"
        );
    }

    #[test]
    fn compare_genesoxide_against_ymfm_reports_metrics() {
        let vgm = VgmBuilder::new()
            .two_op_fm(653, 4, 0, 0, 1, 1, 0)
            .wait(22_050)
            .build();

        let metrics = Ymfm2612Renderer::compare_against_genesoxide(&vgm);

        assert_eq!(metrics.samples, 22_050);
        assert!(metrics.rms_ratio_left.is_finite());
        assert!(metrics.peak_ratio_left.is_finite());
    }

    #[test]
    fn carrier_only_two_op_pair_matches_ymfm() {
        let vgm = VgmBuilder::new()
            .two_op_fm(653, 4, 127, 0, 1, 1, 0)
            .wait(22_050)
            .build();

        let metrics = Ymfm2612Renderer::compare_against_genesoxide(&vgm);
        eprintln!(
            "carrier_only_two_op_pair: corr(L/R)=({:.4}, {:.4}), rms_ratio_left={:.4}, peak_ratio_left={:.4}",
            metrics.correlation_left,
            metrics.correlation_right,
            metrics.rms_ratio_left,
            metrics.peak_ratio_left,
        );

        assert!(metrics.correlation_left > 0.95);
        assert!((0.90..=1.10).contains(&metrics.rms_ratio_left));
    }

    #[test]
    fn op2_carrier_only_matches_ymfm() {
        let vgm = VgmBuilder::new()
            .ym_write(0, 0xB0, 0x07)
            .ym_write(0, 0xB4, 0xC0)
            .ym_write(0, 0x40, 127)
            .ym_write(0, 0x44, 127)
            .ym_write(0, 0x48, 127)
            .ym_write(0, 0x4C, 127)
            .ym_write(0, 0x38, 0x01)
            .ym_write(0, 0x48, 0x00)
            .ym_write(0, 0x58, 31)
            .ym_write(0, 0x68, 0)
            .ym_write(0, 0x78, 0)
            .ym_write(0, 0x88, 0x0F)
            .ym_write(0, 0xA4, (4 << 3) | ((1083 >> 8) as u8 & 0x07))
            .ym_write(0, 0xA0, (1083 % 256) as u8)
            // Slot 2 in register space is op2, but $28 key-on uses operator order.
            .ym_write(0, 0x28, 0x20)
            .wait(22_050)
            .build();

        let metrics = Ymfm2612Renderer::compare_against_genesoxide(&vgm);
        eprintln!(
            "op2_carrier_only: corr(L/R)=({:.4}, {:.4}), rms_ratio_left={:.4}, peak_ratio_left={:.4}",
            metrics.correlation_left,
            metrics.correlation_right,
            metrics.rms_ratio_left,
            metrics.peak_ratio_left,
        );

        assert!(metrics.correlation_left > 0.95);
        assert!((0.90..=1.10).contains(&metrics.rms_ratio_left));
    }

    #[test]
    fn dac_square_wave_matches_ymfm() {
        let mut builder = VgmBuilder::new()
            .ym_write(0, 0x2B, 0x80)
            .ym_write(1, 0xB6, 0xC0);

        for _ in 0..256 {
            builder = builder
                .ym_write(0, 0x2A, 0xFF)
                .wait(32)
                .ym_write(0, 0x2A, 0x00)
                .wait(32);
        }

        let vgm = builder.build();
        let metrics = Ymfm2612Renderer::compare_against_genesoxide(&vgm);
        eprintln!(
            "dac_square_wave: corr(L/R)=({:.4}, {:.4}), rms_ratio_left={:.4}, peak_ratio_left={:.4}",
            metrics.correlation_left,
            metrics.correlation_right,
            metrics.rms_ratio_left,
            metrics.peak_ratio_left,
        );

        assert!(metrics.correlation_left > 0.95);
        assert!((0.90..=1.10).contains(&metrics.rms_ratio_left));
    }

    /// Build a single-carrier tone driving the SSG-EG in a looping configuration:
    /// instant attack, moderate decay toward a high sustain level, and a fast
    /// sustain climb, so the attenuation repeatedly crosses the 0x200 SSG midpoint
    /// and the SSG-EG state machine actually cycles.
    fn ssg_eg_looping_vgm(mode: u8) -> crate::vgm::Vgm {
        let (fnum, block) = (1083u16, 4u8);
        let fnum_hi = ((block & 7) << 3) | ((fnum >> 8) & 0x07) as u8;
        let fnum_lo = (fnum & 0xFF) as u8;
        VgmBuilder::new()
            .ym_write(0, 0xB0, 0x07) // algorithm 7 (all operators are carriers)
            .ym_write(0, 0xB4, 0xC0) // L + R
            .ym_write(0, 0x40, 127)
            .ym_write(0, 0x44, 127)
            .ym_write(0, 0x48, 127)
            .ym_write(0, 0x4C, 127)
            .ym_write(0, 0x30, 0x01) // op1 MUL=1
            .ym_write(0, 0x40, 0x00) // op1 TL=0
            .ym_write(0, 0x50, 0x1F) // AR=31 (instant attack)
            .ym_write(0, 0x60, 0x10) // DR=16
            .ym_write(0, 0x70, 0x1F) // SR=31 (fast sustain climb)
            .ym_write(0, 0x80, 0xF0) // SL=15, RR=0
            .ym_write(0, 0x90, mode) // SSG-EG mode
            .ym_write(0, 0xA4, fnum_hi)
            .ym_write(0, 0xA0, fnum_lo)
            .ym_write(0, 0x28, 0x10) // key on op1
            .wait(22_050)
            .build()
    }

    /// Runs both chips sample by sample under a random register stream and
    /// returns the first difference. `setup` is written before the first
    /// sample; `writes` makes one random access.
    ///
    /// Outputs are compared as ymfm computes them from the summed 9-bit
    /// channel values, so they are equal only if every channel is.
    fn first_divergence(
        rng: &mut Lcg,
        setup: Vec<Write>,
        writes: &dyn Fn(&mut Lcg) -> Vec<Write>,
    ) -> Option<String> {
        // Raw units of `Ym2612::output_sample`: 1/32 DAC step.
        const STEP: f64 = 1.0 / (1536.0 * 0.9937);
        // The envelope counter skips 0 when it wraps after 4096 envelope
        // clocks (12288 samples), which ymfm does not model.
        const MAX_SAMPLES: u32 = 12_000;
        let mut ours = Ym2612::new();
        let mut theirs = Ymfm2612::new();
        theirs.reset();
        for (bank, reg, val) in setup {
            ours.write_address(bank, reg);
            ours.write_data(val);
            theirs.write(bank, reg, val);
        }
        let mut log = Vec::new();
        let mut elapsed = 0;
        while elapsed < MAX_SAMPLES {
            for _ in 0..=rng.below(5) {
                let mut key_change = false;
                for (bank, reg, val) in writes(rng) {
                    ours.write_address(bank, reg);
                    ours.write_data(val);
                    theirs.write(bank, reg, val);
                    log.push(format!("{bank}:{reg:02X}={val:02X}"));
                    key_change |= reg == 0x28;
                }
                // ymfm takes key changes at the next sample.
                if key_change {
                    break;
                }
            }
            let samples = if rng.below(10) == 0 {
                2000
            } else {
                rng.below(150) + 1
            }
            .min(MAX_SAMPLES - elapsed);
            elapsed += samples;
            for sample in 0..samples {
                // ymfm advances the chip before it computes a sample and ours
                // after, so compare with the sample ours would make next.
                ours.output_sample();
                let (l, r) = ours.clone().output_sample();
                // ymfm keeps the constant part of the DAC offset (4 steps per
                // channel) that ours leaves out.
                let scale = |v: f32| {
                    let steps = (f64::from(v) / STEP).round() as i32 + 24;
                    steps * 128 * 64 / (6 * 65)
                };
                let got = (scale(l), scale(r));
                let want = theirs.generate_sample();
                if got != want {
                    let tail = &log[log.len().saturating_sub(14)..];
                    return Some(format!(
                        "time {elapsed} sample {sample}: {got:?} vs {want:?} after {tail:?}"
                    ));
                }
            }
        }
        None
    }

    /// Bank, register, value.
    type Write = (u8, u8, u8);

    struct Lcg(u64);

    impl Lcg {
        fn below(&mut self, n: u32) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) as u32) % n
        }
    }

    /// A random write to one of the registers in `kinds`.
    ///
    /// Frequencies are written as latch/commit pairs: ymfm has one latch per
    /// bank and ignores a commit without a latch write. Three settings stay
    /// fixed because the order of ymfm's steps shows in them:
    /// - Both speakers are on: ymfm leaves the DAC offset of negative samples
    ///   off a muted side.
    /// - No feedback: ymfm takes a write after operator 1's previous sample,
    ///   ours before it (`feedback_matches_ymfm_exactly` covers feedback).
    /// - No LFO pitch: ymfm steps the LFO before the phases and ours after, as
    ///   Genesis Plus GX (`lfo_pm_depth_matches_ymfm` covers it).
    fn random_write(rng: &mut Lcg, kinds: &[u8], algorithms: &[u8]) -> Vec<Write> {
        let bank = rng.below(2) as u8;
        let ch = rng.below(3) as u8;
        let slot = rng.below(4) as u8 * 4;
        let val = rng.below(256) as u8;
        let kind = kinds[rng.below(kinds.len() as u32) as usize];
        let write = match kind {
            0x22 => (0, 0x22, val & 0x07),
            0x27 => (0, 0x27, val & 0x7F),
            0x28 | 0x2A | 0x2B => (0, kind, val),
            // Keep the sum of four carriers below the clipping point.
            0x40 => (bank, 0x40 + ch + slot, 24 + (val & 0x1F)),
            // Effective rates 2-7 step in a pattern ymfm rounds differently
            // from Genesis Plus GX, so keep the rates 0 or well above them.
            0x50..=0x7F if val & 0x1F != 0 => (bank, kind + ch + slot, val | 0x04),
            0x80 => (bank, kind + ch + slot, val | 0x02),
            0x30..=0x8F => (bank, kind + ch + slot, val),
            0xA0 => {
                let high = rng.below(64) as u8;
                return vec![(bank, 0xA4 + ch, high), (bank, 0xA0 + ch, val)];
            }
            0xA8 => {
                let high = rng.below(64) as u8;
                return vec![(0, 0xAC + ch, high), (0, 0xA8 + ch, val)];
            }
            0xB0 => {
                let algorithm = algorithms[(val & 0x3F) as usize % algorithms.len()];
                (bank, 0xB0 + ch, algorithm)
            }
            0xB4 => (bank, 0xB4 + ch, 0xC0 | (val & 0x30)),
            _ => unreachable!("no generator for register {kind:02X}"),
        };
        vec![write]
    }

    /// Runs 60 random streams, each starting with the writes of `setup`.
    fn assert_matches_ymfm(
        setup: &dyn Fn(&mut Lcg) -> Vec<Write>,
        writes: &dyn Fn(&mut Lcg) -> Vec<Write>,
    ) {
        let failures: Vec<_> = (1..=60)
            .filter_map(|seed| {
                let mut rng = Lcg(seed);
                let setup = setup(&mut rng);
                first_divergence(&mut rng, setup, writes).map(|at| format!("seed {seed} {at}"))
            })
            .collect();
        assert!(
            failures.is_empty(),
            "{} of 60 streams diverge from ymfm; first: {}",
            failures.len(),
            failures[0]
        );
    }

    /// Bank and register offset of all 24 operators.
    fn operators() -> impl Iterator<Item = (u8, u8)> {
        (0..2).flat_map(|bank| {
            (0..3).flat_map(move |ch| (0..4).map(move |slot| (bank, ch + 4 * slot)))
        })
    }

    /// A quiet algorithm 7 patch on every channel: no modulation, which ours
    /// delays and ymfm does not, and no clipping, whose limits differ by a step.
    fn quiet_patch() -> Vec<Write> {
        operators()
            .map(|(bank, op)| (bank, 0x40 + op, 24))
            .chain((0..6).map(|ch| (ch / 3, 0xB0 + ch % 3, 7)))
            .collect()
    }

    /// Notes and every envelope and frequency register.
    const NOTES: [u8; 12] = [
        0x28, 0x28, 0x28, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0xA0, 0xA0, 0xB0,
    ];

    #[test]
    fn random_notes_match_ymfm_exactly() {
        assert_matches_ymfm(&|_| quiet_patch(), &|rng| {
            random_write(rng, &NOTES, &[4, 6, 7])
        });
    }

    #[test]
    fn random_stopped_lfo_tremolo_matches_ymfm_exactly() {
        // A stopped LFO attenuates every operator with tremolo on.
        let kinds = [&NOTES[..], &[0x22, 0xB4, 0xB4]].concat();
        assert_matches_ymfm(&|_| quiet_patch(), &|rng| {
            random_write(rng, &kinds, &[4, 6, 7])
        });
    }

    #[test]
    fn running_lfo_tremolo_matches_ymfm() {
        // ymfm's first LFO step is two samples late, so this is not exact.
        for (ams, rate) in [(1, 7), (2, 7), (3, 7), (3, 6), (3, 0)] {
            let vgm = VgmBuilder::new()
                .ym_write(0, 0x22, 0x08 | rate)
                .ym_write(0, 0xB0, 0x07)
                .ym_write(0, 0xB4, 0xC0 | ams << 4)
                .ym_write(0, 0x44, 127)
                .ym_write(0, 0x48, 127)
                .ym_write(0, 0x4C, 127)
                .ym_write(0, 0x30, 0x01)
                .ym_write(0, 0x50, 0x1F)
                .ym_write(0, 0x60, 0x80)
                .ym_write(0, 0xA4, 0x24)
                .ym_write(0, 0xA0, 0x3B)
                .ym_write(0, 0x28, 0x10)
                .wait(44_100)
                .build();
            let m = Ymfm2612Renderer::compare_against_genesoxide(&vgm);
            assert!(
                m.correlation_left > 0.99 && (0.95..=1.05).contains(&m.rms_ratio_left),
                "tremolo depth {ams} rate {rate}: corr={:.4} rms_ratio={:.4}",
                m.correlation_left,
                m.rms_ratio_left
            );
        }
    }

    #[test]
    fn random_channel_3_mode_and_dac_match_ymfm_exactly() {
        // The DAC stays on or off: ours stops channel 6's phases meanwhile, as
        // Genesis Plus GX does, and ymfm does not.
        let setup = |rng: &mut Lcg| {
            let mut writes = quiet_patch();
            writes.push((0, 0x2B, rng.below(2) as u8 * 0x80));
            writes
        };
        let kinds = [&NOTES[..], &[0x27, 0xA8, 0xA8, 0x2A, 0xB4]].concat();
        assert_matches_ymfm(&setup, &|rng| random_write(rng, &kinds, &[4, 6, 7]));
    }

    #[test]
    fn feedback_matches_ymfm_exactly() {
        // One note per channel, keyed after the patch is set. The attack is not
        // instant, so operator 1 is silent when ymfm takes the key-on.
        let setup = |rng: &mut Lcg| {
            let mut writes = Vec::new();
            for (bank, op) in operators() {
                writes.push((bank, 0x30 + op, rng.below(128) as u8));
                writes.push((bank, 0x40 + op, 24 + rng.below(32) as u8));
                writes.push((bank, 0x50 + op, 10 + rng.below(15) as u8));
                writes.push((bank, 0x60 + op, 4 + rng.below(28) as u8));
                writes.push((bank, 0x80 + op, rng.below(256) as u8 | 0x02));
            }
            for bank in 0..2 {
                for ch in 0..3 {
                    let algorithm = [4, 6][rng.below(2) as usize];
                    let feedback = rng.below(8) as u8;
                    writes.push((bank, 0xB0 + ch, feedback << 3 | algorithm));
                    writes.push((bank, 0xA4 + ch, rng.below(64) as u8));
                    writes.push((bank, 0xA0 + ch, rng.below(256) as u8));
                    writes.push((0, 0x28, 0xF0 | bank << 2 | ch));
                }
            }
            writes
        };
        assert_matches_ymfm(&setup, &|_| vec![]);
    }

    /// A 4-operator tone on a single algorithm with operator 1 feedback, used to
    /// exercise each algorithm's operator-connection topology against ymfm.
    fn algorithm_vgm(algo: u8, feedback: u8, modulator_tl: u8) -> crate::vgm::Vgm {
        let (fnum, block) = (1083u16, 4u8);
        let fnum_hi = ((block & 7) << 3) | ((fnum >> 8) & 0x07) as u8;
        let fnum_lo = (fnum & 0xFF) as u8;
        let mut b = VgmBuilder::new()
            .ym_write(0, 0xB0, (feedback << 3) | (algo & 0x07))
            .ym_write(0, 0xB4, 0xC0);
        // register slot order: 0x00=op1, 0x08=op2, 0x04=op3, 0x0C=op4
        let modulators: &[u8] = match algo {
            0..=3 => &[0x00, 0x08, 0x04],
            4 => &[0x00, 0x04],
            // Operator 1 always modulates itself.
            _ => &[0x00],
        };
        for off in [0x00u8, 0x08, 0x04, 0x0C] {
            let tl = if modulators.contains(&off) {
                modulator_tl
            } else {
                0
            };
            b = b
                .ym_write(0, 0x30 + off, 0x01)
                .ym_write(0, 0x40 + off, tl)
                .ym_write(0, 0x50 + off, 0x1F)
                .ym_write(0, 0x60 + off, 0x00)
                .ym_write(0, 0x70 + off, 0x00)
                .ym_write(0, 0x80 + off, 0x0F);
        }
        b.ym_write(0, 0xA4, fnum_hi)
            .ym_write(0, 0xA0, fnum_lo)
            .ym_write(0, 0x28, 0xF0) // key on all four operators
            .wait(22_050)
            .build()
    }

    #[test]
    fn all_algorithms_match_ymfm() {
        // Regression for algorithm operator routing. Algorithm 2 had op1/op2 swapped
        // in the op3/op4 modulation inputs, which only showed up once a modulator was
        // driven hard (feedback or non-zero modulator TL): corr collapsed to ~0.05
        // while all other algorithms stayed > 0.99. Check every algorithm with op1
        // feedback so a topology error cannot hide behind silent modulators.
        //
        // Algorithms 0-3 and 5 have a modulation path that reaches its operator one
        // sample late on the chip and in ours, which ymfm leaves out, and ymfm's
        // output is one sample ahead of ours. At full modulator level feedback 6
        // makes noise, where one sample hides everything else, so run it lower.
        for algo in 0u8..=7 {
            let vgm = algorithm_vgm(algo, 6, 40);
            let m = Ymfm2612Renderer::compare_against_genesoxide(&vgm);
            eprintln!(
                "algorithm {algo} (fb=6): corr={:.4} rms_ratio={:.4}",
                m.correlation_left, m.rms_ratio_left
            );
            assert!(
                m.correlation_left > 0.95,
                "algorithm {algo} routing diverged from ymfm: corr={:.4}",
                m.correlation_left
            );
            assert!(
                (0.90..=1.10).contains(&m.rms_ratio_left),
                "algorithm {algo} level off vs ymfm: rms_ratio={:.4}",
                m.rms_ratio_left
            );
        }
    }

    /// Single sustained carrier with LFO phase modulation (vibrato) at a given
    /// PM sensitivity, used to check vibrato depth/shape against ymfm.
    fn lfo_pm_vgm(pms: u8, lfo_freq: u8) -> crate::vgm::Vgm {
        let (fnum, block) = (1083u16, 4u8);
        let fnum_hi = ((block & 7) << 3) | ((fnum >> 8) & 0x07) as u8;
        let fnum_lo = (fnum & 0xFF) as u8;
        VgmBuilder::new()
            .ym_write(0, 0x22, 0x08 | (lfo_freq & 0x07)) // LFO enable + rate
            .ym_write(0, 0xB0, 0x07)
            .ym_write(0, 0xB4, 0xC0 | (pms & 0x07)) // L+R, PMS
            .ym_write(0, 0x40, 127)
            .ym_write(0, 0x44, 127)
            .ym_write(0, 0x48, 127)
            .ym_write(0, 0x4C, 127)
            .ym_write(0, 0x30, 0x01)
            .ym_write(0, 0x40, 0x00)
            .ym_write(0, 0x50, 0x1F)
            .ym_write(0, 0x60, 0x00)
            .ym_write(0, 0x70, 0x00)
            .ym_write(0, 0x80, 0x00) // sustain forever
            .ym_write(0, 0xA4, fnum_hi)
            .ym_write(0, 0xA0, fnum_lo)
            .ym_write(0, 0x28, 0x10)
            .wait(44_100)
            .build()
    }

    #[test]
    fn lfo_pm_depth_matches_ymfm() {
        // Regression for LFO phase modulation (vibrato), which was 2x too deep and
        // badly decorrelated at high PM sensitivity (PMS 7 was corr ~0.05).
        for &(pms, min_corr) in &[(3u8, 0.97f32), (5, 0.97), (6, 0.93), (7, 0.85)] {
            let vgm = lfo_pm_vgm(pms, 4);
            let m = Ymfm2612Renderer::compare_against_genesoxide(&vgm);
            eprintln!(
                "lfo_pm pms={pms}: corr={:.4} rms_ratio={:.4}",
                m.correlation_left, m.rms_ratio_left
            );
            assert!(
                m.correlation_left > min_corr,
                "PM pms={pms} correlation {:.4} below {:.2} (vibrato depth/shape wrong)",
                m.correlation_left,
                min_corr
            );
            assert!(
                (0.90..=1.10).contains(&m.rms_ratio_left),
                "PM pms={pms} level off vs ymfm: rms_ratio={:.4}",
                m.rms_ratio_left
            );
        }
    }

    #[test]
    fn ssg_eg_modes_match_ymfm() {
        // Regression for the SSG-EG "attack"/invert modes (12-15, i.e. register
        // values 0x0C-0x0F) which were previously near-silent (rms ~0.03x ymfm).
        // All eight enabled SSG-EG modes should now track ymfm in level and shape.
        for mode in 0x08u8..=0x0F {
            let vgm = ssg_eg_looping_vgm(mode);
            let m = Ymfm2612Renderer::compare_against_genesoxide(&vgm);
            eprintln!(
                "ssg_eg mode {mode:#04x}: corr={:.4} rms_ratio={:.4} peak_ratio={:.4}",
                m.correlation_left, m.rms_ratio_left, m.peak_ratio_left
            );
            assert!(
                m.correlation_left > 0.95,
                "SSG mode {mode:#04x} shape diverged: corr={:.4}",
                m.correlation_left
            );
            // The attack modes must no longer collapse to silence. SSG-EG rms_ratio
            // still varies by mode (envelope shape/timing differences, not output
            // level — the FM output scale itself is now centered on ymfm at
            // rms_ratio ~1.0, see `Ym2612::FM_SCALE`), so this only guards against a
            // near-silent collapse rather than pinning a tight level window.
            assert!(
                m.rms_ratio_left > 0.5,
                "SSG mode {mode:#04x} too quiet vs ymfm: rms_ratio={:.4}",
                m.rms_ratio_left
            );
            assert!(
                (0.8..=1.2).contains(&m.peak_ratio_left),
                "SSG mode {mode:#04x} peak off vs ymfm: peak_ratio={:.4}",
                m.peak_ratio_left
            );
        }
    }

    #[test]
    #[ignore = "opt-in diagnostic: writes genesoxide-vs-ymfm comparison WAVs to tests/vgm_output/ymfm_compare/; run with -- --ignored"]
    fn dump_genesoxide_vs_ymfm_reference_cases() {
        let output_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("vgm_output")
            .join("ymfm_compare");
        std::fs::create_dir_all(&output_dir).expect("failed to create ymfm compare output dir");

        let cases = [
            (
                "single_operator_tone",
                VgmBuilder::new()
                    .single_op_tone(1083, 4, 0, 31)
                    .wait(44_100)
                    .ym_write(0, 0x28, 0x00)
                    .wait(4_410)
                    .build(),
            ),
            (
                "two_operator_fm",
                VgmBuilder::new()
                    .two_op_fm(653, 4, 0, 0, 1, 1, 0)
                    .wait(22_050)
                    .build(),
            ),
        ];

        for (name, vgm) in cases {
            let mut genesoxide = VgmRenderer::with_clock(vgm.header.ym2612_clock);
            let mut ymfm = Ymfm2612Renderer::with_clock(vgm.header.ym2612_clock);

            let genesoxide_samples = genesoxide.render(&vgm);
            let ymfm_samples = ymfm.render(&vgm);
            let metrics = Ymfm2612Renderer::compare_against_genesoxide(&vgm);
            let genesoxide_left = left_channel(&genesoxide_samples);
            let ymfm_left = left_channel(&ymfm_samples);
            let genesoxide_steady = steady_window(&genesoxide_left);
            let ymfm_steady = steady_window(&ymfm_left);
            let genesoxide_freq = estimate_frequency(genesoxide_steady, 44_100);
            let ymfm_freq = estimate_frequency(ymfm_steady, 44_100);
            let genesoxide_zc = zero_crossings(genesoxide_steady);
            let ymfm_zc = zero_crossings(ymfm_steady);

            save_wav(
                &output_dir.join(format!("{name}-genesoxide.wav")),
                &genesoxide_samples,
                44_100,
            )
            .expect("failed to save genesoxide comparison wav");
            save_wav(
                &output_dir.join(format!("{name}-ymfm.wav")),
                &ymfm_samples,
                44_100,
            )
            .expect("failed to save ymfm comparison wav");

            eprintln!(
                "{name}: samples={}, corr(L/R)=({:.4}, {:.4}), rms_ratio_left={:.4}, peak_ratio_left={:.4}, freq(genesoxide/ymfm)=({:.1}, {:.1}), zc(genesoxide/ymfm)=({}, {})",
                metrics.samples,
                metrics.correlation_left,
                metrics.correlation_right,
                metrics.rms_ratio_left,
                metrics.peak_ratio_left,
                genesoxide_freq,
                ymfm_freq,
                genesoxide_zc,
                ymfm_zc,
            );
        }
    }
}

#[cfg(test)]
mod pitch_accuracy {
    use super::*;
    use crate::vgm::{VgmBuilder, estimate_frequency, left_channel, zero_crossings};

    /// Theoretical YM2612 output frequency for a single MUL=1 operator:
    /// `f = fnum * clock / (144 * 2^(21 - block))`.
    fn theoretical_hz(fnum: u16, block: u8, clock: u32) -> f64 {
        f64::from(fnum) * f64::from(clock) / (144.0 * 2f64.powi(21 - i32::from(block)))
    }

    /// Build a single sustained carrier (algorithm 7, op1 only) at the given
    /// frequency register / detune / multiple, keyed on for `wait` samples.
    fn detuned_tone(fnum: u16, block: u8, dt: u8, mul: u8) -> crate::vgm::Vgm {
        let fnum_hi = ((block & 7) << 3) | ((fnum >> 8) & 0x07) as u8;
        let fnum_lo = (fnum & 0xFF) as u8;
        VgmBuilder::new()
            .ym_write(0, 0xB0, 0x07)
            .ym_write(0, 0xB4, 0xC0)
            .ym_write(0, 0x40, 127)
            .ym_write(0, 0x44, 127)
            .ym_write(0, 0x48, 127)
            .ym_write(0, 0x4C, 127)
            .ym_write(0, 0x30, (dt << 4) | (mul & 0x0F)) // op1 DT | MUL
            .ym_write(0, 0x40, 0x00) // op1 TL=0
            .ym_write(0, 0x50, 0x1F) // AR=31
            .ym_write(0, 0x60, 0x00)
            .ym_write(0, 0x70, 0x00)
            .ym_write(0, 0x80, 0x0F)
            .ym_write(0, 0xA4, fnum_hi)
            .ym_write(0, 0xA0, fnum_lo)
            .ym_write(0, 0x28, 0x10)
            .wait(88_200)
            .build()
    }

    fn measured_hz(samples: &[f32]) -> f64 {
        let left = left_channel(samples);
        let start = 2_000.min(left.len());
        f64::from(estimate_frequency(&left[start..], 44_100))
    }

    /// The YM2612 phase increment must track ymfm's `compute_phase_step` in the
    /// doubled-fnum domain, including detune folded into the base step *before*
    /// the frequency multiple. Historically genesoxide's base step already
    /// matched ymfm bit-for-bit (the `(fnum<<block)>>1` vs `(fnum<<1<<block)>>2`
    /// forms are numerically identical, so there was never a low-fnum "flat"
    /// error), but detune was applied *after* the multiply. That left detuned,
    /// high-MUL notes up to ~2.5 cents off ymfm (e.g. fnum=601 block=4 DT=3
    /// MUL=8 measured 1954.34 Hz vs ymfm 1957.15 Hz, ~2.49 cents flat); DT=0 and
    /// MUL=1 notes were already exact. This guards both properties.
    #[test]
    fn low_fnum_and_detune_pitch_matches_ymfm() {
        let clock = 7_670_453u32;
        let cents = |meas: f64, refr: f64| 1200.0 * (meas / refr).log2();

        // (fnum, block, dt, mul). Low-fnum DT=0 tones across low blocks pin the
        // base-step precision to theory; detuned high-MUL tones pin the detune
        // folding to ymfm (these are the cases the fix corrects).
        let cases = [
            (73u16, 7u8, 0u8, 1u8),
            (101, 7, 0, 1),
            (151, 7, 0, 1),
            (73, 6, 0, 1),
            (101, 5, 0, 1),
            (301, 5, 0, 1),
            (601, 6, 1, 1),
            (601, 6, 3, 1),
            (601, 6, 7, 1),
            (601, 5, 1, 2),
            (601, 5, 3, 2),
            (601, 4, 1, 4),
            (601, 4, 3, 4),
            (601, 4, 3, 8),
        ];

        for (fnum, block, dt, mul) in cases {
            let vgm = detuned_tone(fnum, block, dt, mul);
            let gene = VgmRenderer::with_clock(clock).render(&vgm);
            let ymfm = Ymfm2612Renderer::with_clock(clock).render(&vgm);
            let gf = measured_hz(&gene);
            let yf = measured_hz(&ymfm);

            let vs_ymfm = cents(gf, yf);
            eprintln!(
                "fnum={fnum} block={block} dt={dt} mul={mul}: gene={gf:.4} ymfm={yf:.4} \
                 gene_vs_ymfm={vs_ymfm:+.3}c zc_g={} zc_y={}",
                zero_crossings(&left_channel(&gene)),
                zero_crossings(&left_channel(&ymfm)),
            );

            // Genesoxide must track ymfm within 1 cent for every fnum/detune/MUL
            // combination. The measurement is zero-crossing based so it is
            // exact when both cores emit identical crossings (the fix makes them
            // identical); 1 cent leaves headroom for resampling jitter.
            assert!(
                vs_ymfm.abs() < 1.0,
                "fnum={fnum} block={block} dt={dt} mul={mul}: pitch {gf:.4} Hz diverged \
                 from ymfm {yf:.4} Hz by {vs_ymfm:+.3} cents",
            );

            // For undetuned MUL=1 tones the phase step is exact, so the measured
            // pitch must also sit within 2 cents of the closed-form theoretical
            // frequency (bounded by zero-crossing quantization at these blocks).
            if dt == 0 && mul == 1 {
                let tf = theoretical_hz(fnum, block, clock);
                let vs_theo = cents(gf, tf);
                assert!(
                    vs_theo.abs() < 2.0,
                    "fnum={fnum} block={block}: pitch {gf:.4} Hz off theoretical \
                     {tf:.4} Hz by {vs_theo:+.3} cents",
                );
            }
        }
    }
}
