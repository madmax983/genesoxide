//! YM2612 (OPN2) FM synthesis emulation.
//!
//! The YM2612 is a 6-channel FM synthesizer with 4 operators per channel,
//! 8 algorithm topologies, per-operator ADSR envelopes, an LFO, timers,
//! and DAC mode on channel 6. In the Genesis it is written by the Z80 (and
//! occasionally the 68000) via ports `0x4000`-`0x4003` and produces stereo
//! audio output mixed with the PSG.
//!
//! Register writes use a two-step address/data protocol. Banks 0 and 1
//! control channels 1-3 and 4-6 respectively.

use crate::prelude::*;
use crate::ym2612_timer;
use serde::{Deserialize, Serialize};

// ── Lookup Tables ────────────────────────────────────────────────────────

/// Quarter-wave log-sin table. Maps a 10-bit phase index to a 12-bit
/// logarithmic magnitude: `sin_table[i] = -log2(sin(i * pi / 1024)) * 256`.
/// The full sine wave is reconstructed via symmetry in the synthesis loop.
///
/// Pre-computed at build time and included as a static array to avoid
/// `LazyLock` overhead in the hot synthesis loop.
static SIN_TABLE: [u16; 256] = include!("ym2612_sin_table.inc");

/// Exponential table. Maps an 8-bit mantissa to a linear power-of-2 value:
/// `exp_table[i] = 2^(1 - i/256) * 1024`.
static EXP_TABLE: [u16; 256] = include!("ym2612_exp_table.inc");

/// Frequency multiplier table. MUL=0 means 0.5x (halved frequency).
/// Values are doubled so we can use integer arithmetic and divide by 2.
const MULTIPLY_TABLE: [u8; 16] = [1, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30];

/// Hardware detune table from MAME fm.c. Indexed by `[detune & 3][key_code]`
/// where `key_code` is the 5-bit value from `key_code()` (0-31).
/// Detune values 4-7 negate the offset (bit 2 = sign).
#[rustfmt::skip]
const DETUNE_TABLE: [[i32; 32]; 4] = [
    // DT = 0: no detune
    [ 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
      0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    // DT = 1
    [ 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2,
      2, 3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 8, 8, 8],
    // DT = 2
    [ 1, 1, 1, 1, 2, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5,
      5, 6, 6, 7, 8, 8, 9,10,11,12,13,14,16,16,16,16],
    // DT = 3
    [ 2, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7,
      8, 8, 9,10,11,12,13,14,16,17,19,20,22,22,22,22],
];

// ── LFO tables (Nuked-OPN2 reference) ────────────────────────────────────

/// LFO divider cycles. The LFO counter increments each FM sample; when it
/// reaches the threshold for the selected frequency, the 7-bit LFO phase
/// advances by one. Index is the LFO frequency register value (0-7).
const LFO_CYCLES: [u32; 8] = [108, 77, 71, 67, 62, 44, 8, 5];

/// PM (phase modulation / vibrato) shift tables from Nuked-OPN2 (ym3438.c).
/// Indexed by `[pms][pm_level]` where pms is the channel's PMS register (0-7)
/// and `pm_level` is the 3-bit LFO triangle magnitude (0-7).
/// `fnum >> 4` is right-shifted by these amounts; shift=7 means "no contribution"
/// since max fnum>>4 is 127, and 127>>7 = 0.
#[rustfmt::skip]
const PG_LFO_SH1: [[u8; 8]; 8] = [
    [7, 7, 7, 7, 7, 7, 7, 7], // pms=0: no PM
    [7, 7, 7, 7, 7, 7, 7, 7], // pms=1
    [7, 7, 7, 7, 7, 7, 1, 1], // pms=2
    [7, 7, 7, 7, 1, 1, 1, 1], // pms=3
    [7, 7, 7, 1, 1, 1, 1, 0], // pms=4
    [7, 7, 1, 1, 0, 0, 0, 0], // pms=5
    [7, 7, 1, 1, 0, 0, 0, 0], // pms=6
    [7, 7, 1, 1, 0, 0, 0, 0], // pms=7
];

#[rustfmt::skip]
const PG_LFO_SH2: [[u8; 8]; 8] = [
    [7, 7, 7, 7, 7, 7, 7, 7], // pms=0: no PM
    [7, 7, 7, 7, 2, 2, 2, 2], // pms=1
    [7, 7, 7, 2, 2, 2, 7, 7], // pms=2
    [7, 7, 2, 2, 7, 7, 2, 2], // pms=3
    [7, 7, 2, 7, 7, 7, 2, 7], // pms=4
    [7, 7, 7, 2, 7, 7, 2, 1], // pms=5
    [7, 7, 7, 2, 7, 7, 2, 1], // pms=6
    [7, 7, 7, 2, 7, 7, 2, 1], // pms=7
];

/// AM (amplitude modulation / tremolo) shift table from Nuked-OPN2.
/// Indexed by the channel's AMS value (0-3). The LFO AM output (0-126)
/// is right-shifted by this amount before being added to the envelope
/// attenuation.
const EG_AM_SHIFT: [u8; 4] = [8, 3, 1, 0];

// ── Operator register mapping ────────────────────────────────────────────

/// The YM2612's operator index in registers is *not* sequential.
/// Register slot 0→op1, 1→op3, 2→op2, 3→op4.
const SLOT_TO_OPERATOR: [usize; 4] = [0, 2, 1, 3];

// ── Envelope generator tables (MAME fm.c reference) ─────────────────────

/// EG rate shift table. Indexed by `effective_rate >> 2` (0-15).
/// Controls how often the EG updates: the update fires only when the
/// lower `shift` bits of the global EG counter are all zero.
/// Rates ≥ 48 (index ≥ 12) have shift=0 and update every EG tick.
const EG_RATE_SHIFT: [u8; 16] = [11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 0, 0, 0, 0];

/// MAME-reference EG increment patterns. 19 rows of 8 entries each.
/// When an update fires, `(eg_counter >> shift) & 7` selects the column.
///
/// Rows 0-3:   rates 0-47  (`rate & 3` selects row)
/// Rows 4-7:   rates 48-51 (`rate_high=12`)
/// Rows 8-11:  rates 52-55 (`rate_high=13`)
/// Rows 12-15: rates 56-59 (`rate_high=14`)
/// Row 16:     rates 60-63 (`rate_high=15`, all `rate_low` values)
/// Row 17:     instant attack (unused in normal flow)
/// Row 18:     zero/disabled
#[rustfmt::skip]
const EG_INC: [[u8; 8]; 19] = [
    [0,1, 0,1, 0,1, 0,1], //  0: rates 0-47, rate & 3 == 0
    [0,1, 0,1, 1,1, 0,1], //  1: rates 0-47, rate & 3 == 1
    [0,1, 1,1, 0,1, 1,1], //  2: rates 0-47, rate & 3 == 2
    [0,1, 1,1, 1,1, 1,1], //  3: rates 0-47, rate & 3 == 3
    [1,1, 1,1, 1,1, 1,1], //  4: rate 48-51, & 3 == 0
    [1,1, 1,2, 1,1, 1,2], //  5: rate 48-51, & 3 == 1
    [1,2, 1,2, 1,2, 1,2], //  6: rate 48-51, & 3 == 2
    [1,2, 2,2, 1,2, 2,2], //  7: rate 48-51, & 3 == 3
    [2,2, 2,2, 2,2, 2,2], //  8: rate 52-55, & 3 == 0
    [2,2, 2,4, 2,2, 2,4], //  9: rate 52-55, & 3 == 1
    [2,4, 2,4, 2,4, 2,4], // 10: rate 52-55, & 3 == 2
    [2,4, 4,4, 2,4, 4,4], // 11: rate 52-55, & 3 == 3
    [4,4, 4,4, 4,4, 4,4], // 12: rate 56-59, & 3 == 0
    [4,4, 4,8, 4,4, 4,8], // 13: rate 56-59, & 3 == 1
    [4,8, 4,8, 4,8, 4,8], // 14: rate 56-59, & 3 == 2
    [4,8, 8,8, 4,8, 8,8], // 15: rate 56-59, & 3 == 3
    [8,8, 8,8, 8,8, 8,8], // 16: rate 60-63
    [16,16,16,16,16,16,16,16], // 17: instant attack
    [0,0, 0,0, 0,0, 0,0], // 18: zero/disabled
];

// ── Envelope state ──────────────────────────────────────────────────────

/// ADSR envelope state machine. Each operator transitions through these
/// states based on key-on/off events and the current attenuation level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EnvState {
    /// Attenuation decreasing from 1023 toward 0.
    Attack,
    /// Attenuation increasing toward the sustain level.
    Decay,
    /// Attenuation increasing at the sustain rate until key-off.
    Sustain,
    /// Attenuation increasing toward maximum (1023) after key-off.
    Release,
}

// ── Operator ─────────────────────────────────────────────────────────────

/// A single FM operator with phase generator and envelope generator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operator {
    /// 20-bit phase accumulator.
    phase: u32,
    /// Current envelope attenuation (0 = maximum volume, 1023 = silent).
    envelope: u16,
    /// Current ADSR state.
    env_state: EnvState,
    /// Total level (0-127). Higher values = quieter.
    total_level: u8,
    /// Sustain level (0-15). Mapped to attenuation as `sl * 32`.
    sustain_level: u8,
    /// Attack rate (0-31).
    attack_rate: u8,
    /// Decay rate (0-31).
    decay_rate: u8,
    /// Sustain rate (secondary decay rate, 0-31).
    sustain_rate: u8,
    /// Release rate (0-15).
    release_rate: u8,
    /// Frequency multiplier (0-15). 0 = 0.5x.
    multiply: u8,
    /// Detune (0-7). Bits 0-2: magnitude, bit 2 inverts sign.
    detune: u8,
    /// Key scale (0-3). Scales envelope rates by note pitch.
    key_scale: u8,
    /// Whether this operator's key is currently on.
    key_on: bool,
    /// Whether amplitude modulation (LFO tremolo) is enabled for this operator.
    am_enable: bool,
    /// SSG-EG mode register (0-15). Bit 3 enables; bit 2 = attack (initial
    /// direction); bit 1 = alternate (toggle inversion each cycle); bit 0 = hold
    /// (stop after first cycle).
    ssg_eg: u8,
    /// SSG-EG inversion: the attenuation is mirrored around its midpoint while
    /// SSG-EG is enabled and the operator is not in release.
    ssg_output_invert: bool,
    /// Last output sample (kept for operator 1's feedback only).
    output: i32,
    /// Previous output sample (averaged with `output` for feedback).
    prev_output: i32,
}

/// Attenuation (10-bit) from which an operator's output is exactly zero: its
/// linear value would be shifted right by 13 or more.
const EG_QUIET: u32 = 832;

/// Attenuation at which the SSG-EG envelope turns around.
const SSG_MIDPOINT: u16 = 0x200;

/// Highest attenuation (silence).
const MAX_ATTENUATION: u16 = 0x3FF;

/// 5-bit key code: block plus a 2-bit note from the top fnum bits. Scales the
/// envelope rates and indexes the detune table.
const fn key_code(fnum: u16, block: u8) -> u8 {
    // Hardware table over fnum bits 10-7.
    const NOTE: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 3, 3, 3, 3, 3, 3];
    (block << 2) | NOTE[((fnum >> 7) & 0x0F) as usize]
}

/// Phase step of a channel frequency before detune and multiple.
///
/// The LFO's pitch offset has one more bit of precision than fnum, so it is
/// added to the doubled (12-bit) fnum, which wraps.
const fn base_phase_step(fnum: u16, block: u8, pm_offset: i32) -> u32 {
    let fnum = (((fnum as i32) << 1) + pm_offset) as u32 & 0xFFF;
    (fnum << block) >> 2
}

impl Operator {
    const fn new() -> Self {
        Self {
            phase: 0,
            envelope: MAX_ATTENUATION,
            env_state: EnvState::Release,
            total_level: 0,
            sustain_level: 0,
            attack_rate: 0,
            decay_rate: 0,
            sustain_rate: 0,
            release_rate: 0,
            multiply: 0,
            detune: 0,
            key_scale: 0,
            key_on: false,
            am_enable: false,
            ssg_eg: 0,
            ssg_output_invert: false,
            output: 0,
            prev_output: 0,
        }
    }

    const fn ssg_enabled(&self) -> bool {
        self.ssg_eg & 0x08 != 0
    }
    const fn ssg_attack(&self) -> bool {
        self.ssg_eg & 0x04 != 0
    }
    const fn ssg_alternate(&self) -> bool {
        self.ssg_eg & 0x02 != 0
    }
    const fn ssg_hold(&self) -> bool {
        self.ssg_eg & 0x01 != 0
    }

    /// The SSG-EG currently mirrors the attenuation around its midpoint. The
    /// inversion is not used during release.
    const fn ssg_inverted(&self) -> bool {
        self.ssg_enabled() && self.ssg_output_invert && !matches!(self.env_state, EnvState::Release)
    }

    /// Attenuation at which Decay hands over to Sustain (SL 15 means 31).
    const fn sustain_attenuation(&self) -> u16 {
        let level = if self.sustain_level == 15 {
            31
        } else {
            self.sustain_level as u16
        };
        level * 32
    }

    /// The state after the attenuation has reached 0: an operator whose sustain
    /// level is 0 has no decay phase.
    const fn state_after_attack(&self) -> EnvState {
        if self.sustain_level == 0 {
            EnvState::Sustain
        } else {
            EnvState::Decay
        }
    }

    /// Enters the attack phase. Rates 62-63 skip it and jump to full volume.
    fn start_attack(&mut self, kc: u8) {
        if self.effective_rate(self.attack_rate, kc) >= 62 {
            self.envelope = 0;
        }
        self.env_state = if self.envelope == 0 {
            self.state_after_attack()
        } else {
            EnvState::Attack
        };
    }

    /// Restarts the phase and the envelope.
    ///
    /// The attenuation is not reset: the attack starts from the current level.
    fn start_note(&mut self, kc: u8) {
        self.phase = 0;
        self.ssg_output_invert = self.ssg_attack();
        self.start_attack(kc);
    }

    /// Enters the release phase from the level heard now.
    const fn start_release(&mut self) {
        if matches!(self.env_state, EnvState::Release) {
            return;
        }
        if self.ssg_enabled() {
            if self.ssg_inverted() {
                self.envelope = SSG_MIDPOINT.wrapping_sub(self.envelope) & MAX_ATTENUATION;
            }
            if self.envelope >= SSG_MIDPOINT {
                self.envelope = MAX_ATTENUATION;
            }
        }
        self.env_state = EnvState::Release;
    }

    /// `$28` key-on. While CSM holds channel 3's keys (`csm`) only the key
    /// line changes.
    fn key_on(&mut self, kc: u8, csm: bool) {
        if !self.key_on && !csm {
            self.start_note(kc);
        }
        self.key_on = true;
    }

    /// `$28` key-off; see [`Self::key_on`] for `csm`.
    const fn key_off(&mut self, csm: bool) {
        if self.key_on && !csm {
            self.start_release();
        }
        self.key_on = false;
    }

    /// Changes the SSG-EG mode. The chip's own inversion flag is relative to
    /// the mode's attack bit and survives the write.
    const fn write_ssg_eg(&mut self, val: u8) {
        self.ssg_output_invert ^= (self.ssg_eg ^ val) & 0x04 != 0;
        self.ssg_eg = val & 0x0F;
    }

    /// Changes sustain level and release rate. A decay already past the new
    /// sustain level ends at once.
    const fn write_sl_rr(&mut self, val: u8) {
        self.release_rate = val & 0x0F;
        self.sustain_level = val >> 4;
        if matches!(self.env_state, EnvState::Decay) && self.envelope >= self.sustain_attenuation()
        {
            self.env_state = EnvState::Sustain;
        }
    }

    /// SSG-EG turnaround, checked before every sample: once the attenuation
    /// reaches the midpoint, hold the end level or start the next cycle.
    fn clock_ssg_eg(&mut self, kc: u8) {
        if !self.ssg_enabled()
            || self.envelope < SSG_MIDPOINT
            || self.env_state == EnvState::Release
        {
            return;
        }
        if self.ssg_hold() {
            if self.ssg_alternate() {
                self.ssg_output_invert = !self.ssg_attack();
            }
            if self.env_state != EnvState::Attack && !self.ssg_output_invert {
                self.envelope = MAX_ATTENUATION;
            }
        } else {
            if self.ssg_alternate() {
                self.ssg_output_invert = !self.ssg_output_invert;
            } else {
                self.phase = 0;
            }
            if self.env_state != EnvState::Attack {
                self.start_attack(kc);
            }
        }
    }

    /// Effective envelope rate (0-63) with key scaling applied.
    fn effective_rate(&self, base_rate: u8, kc: u8) -> u8 {
        if base_rate == 0 {
            return 0;
        }
        (base_rate * 2 + (kc >> 3u8.saturating_sub(self.key_scale))).min(63)
    }

    /// Attenuation step of `rate` at this envelope clock, or `None` when the
    /// rate does not update on it.
    fn eg_step(rate: u8, eg_counter: u32) -> Option<u16> {
        if rate == 0 {
            return None;
        }
        let rate = usize::from(rate);
        let shift = u32::from(EG_RATE_SHIFT[rate >> 2]);
        if eg_counter & ((1 << shift) - 1) != 0 {
            return None;
        }
        // Rates below 48 share one set of patterns; 60-63 are one pattern.
        let row = match rate {
            0..48 => rate & 3,
            48..60 => rate - 44,
            _ => 16,
        };
        Some(u16::from(EG_INC[row][((eg_counter >> shift) & 7) as usize]))
    }

    /// Attenuation change of a decay, sustain or release step. SSG-EG runs
    /// four times as fast and stops at the midpoint.
    const fn fall(&mut self, inc: u16) {
        if !self.ssg_enabled() {
            self.envelope += inc;
        } else if self.envelope < SSG_MIDPOINT {
            self.envelope += 4 * inc;
        }
        if self.envelope > MAX_ATTENUATION {
            self.envelope = MAX_ATTENUATION;
        }
    }

    /// One envelope clock (every third sample).
    fn clock_envelope(&mut self, kc: u8, eg_counter: u32) {
        let base_rate = match self.env_state {
            EnvState::Attack => self.attack_rate,
            EnvState::Decay => self.decay_rate,
            EnvState::Sustain => self.sustain_rate,
            EnvState::Release => self.release_rate * 2 + 1,
        };
        let rate = self.effective_rate(base_rate, kc);
        let Some(inc) = Self::eg_step(rate, eg_counter) else {
            return;
        };
        match self.env_state {
            EnvState::Attack => {
                // A rate raised to 62-63 during the attack freezes it.
                if rate < 62 {
                    let level = i32::from(self.envelope);
                    self.envelope = (level + ((!level * i32::from(inc)) >> 4)).max(0) as u16;
                    if self.envelope == 0 {
                        self.env_state = self.state_after_attack();
                    }
                }
            }
            EnvState::Decay => {
                self.fall(inc);
                if self.envelope >= self.sustain_attenuation() {
                    self.env_state = EnvState::Sustain;
                }
            }
            EnvState::Sustain => self.fall(inc),
            EnvState::Release => {
                self.fall(inc);
                if self.ssg_enabled() && self.envelope >= SSG_MIDPOINT {
                    self.envelope = MAX_ATTENUATION;
                }
            }
        }
    }

    /// Phase increment for a [`base_phase_step`], with this operator's detune
    /// (for key code `kc`) and multiple. Detune is added before the multiple
    /// and wraps in the chip's 17-bit adder.
    fn phase_increment(&self, base_step: u32, kc: u8) -> u32 {
        let detune = DETUNE_TABLE[(self.detune & 3) as usize][usize::from(kc & 31)] as u32;
        let detuned = if self.detune & 4 != 0 {
            base_step.wrapping_sub(detune)
        } else {
            base_step.wrapping_add(detune)
        } & 0x1_FFFF;
        // The table is doubled so that MUL 0 can mean one half.
        (detuned * u32::from(MULTIPLY_TABLE[self.multiply as usize])) >> 1
    }

    /// Output (14-bit signed) at the current phase, offset by `modulation`
    /// phase units. `am` is the LFO attenuation for operators that enable it.
    fn sample(&self, modulation: i32, am: u32) -> i32 {
        let level = if self.ssg_inverted() {
            SSG_MIDPOINT.wrapping_sub(self.envelope) & MAX_ATTENUATION
        } else {
            self.envelope
        };
        let attenuation = u32::from(level)
            + (u32::from(self.total_level) << 3)
            + if self.am_enable { am } else { 0 };
        if attenuation >= EG_QUIET {
            return 0;
        }

        // Bit 9 is the sign, bit 8 mirrors the quarter-wave table.
        let phase = ((self.phase >> 10) as i32).wrapping_add(modulation) as u32;
        let quarter = (phase & 0xFF) as usize;
        let index = if phase & 0x100 != 0 {
            255 - quarter
        } else {
            quarter
        };

        // Attenuations add in the log domain, 256 units per octave.
        let log = u32::from(SIN_TABLE[index]) + attenuation * 4;
        let linear = (i32::from(EXP_TABLE[(log & 0xFF) as usize]) << 2) >> (log >> 8);
        if phase & 0x200 != 0 { -linear } else { linear }
    }
}

// ── Channel ──────────────────────────────────────────────────────────────

/// One of six FM channels, containing four operators connected by an algorithm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    /// The four FM operators.
    operators: [Operator; 4],
    /// 11-bit frequency number.
    fnum: u16,
    /// 3-bit octave block.
    block: u8,
    /// Algorithm topology (0-7).
    algorithm: u8,
    /// Feedback level for operator 1 (0-7, where 0 = no feedback).
    feedback: u8,
    /// Left speaker enabled.
    panning_left: bool,
    /// Right speaker enabled.
    panning_right: bool,
    /// Phase modulation sensitivity (0-7). Controls vibrato depth.
    pms: u8,
    /// Amplitude modulation sensitivity (0-3). Controls tremolo depth.
    ams: u8,
    /// Modulation that reaches operators 3 or 4 one sample late: the chip runs
    /// the operators in the order 1, 3, 2, 4.
    #[serde(default)]
    delayed_modulation: i32,
}

impl Channel {
    const fn new() -> Self {
        Self {
            operators: [
                Operator::new(),
                Operator::new(),
                Operator::new(),
                Operator::new(),
            ],
            fnum: 0,
            block: 0,
            algorithm: 0,
            feedback: 0,
            panning_left: true,
            panning_right: true,
            pms: 0,
            ams: 0,
            delayed_modulation: 0,
        }
    }

    /// LFO pitch offset for `fnum`, in units of half an fnum step.
    ///
    /// `pm_level` is the 5-bit LFO position: a sign bit over a folded triangle.
    /// The depth is the sum of two shifts of the top 7 fnum bits, as the chip's
    /// barrel shifters compute it (Nuked-OPN2).
    fn lfo_pm_offset(pms: u8, fnum: u16, pm_level: u8) -> i32 {
        if pms == 0 {
            return 0;
        }
        let pms = usize::from(pms);
        let mut step = usize::from(pm_level & 0x0F);
        if step & 0x08 != 0 {
            step ^= 0x0F;
        }
        let fnum_high = i32::from(fnum >> 4);
        let sum = (fnum_high >> PG_LFO_SH1[pms][step]) + (fnum_high >> PG_LFO_SH2[pms][step]);
        let offset = (sum << pms.saturating_sub(5)) >> 2;
        if pm_level & 0x10 != 0 {
            -offset
        } else {
            offset
        }
    }

    /// Channel output before panning (14-bit signed, 9 bits significant).
    ///
    /// `am_level` is the LFO's tremolo attenuation (0-126). Only carriers go
    /// through the 9-bit DAC, so each is truncated before they are summed.
    fn synthesize(&mut self, am_level: u8) -> i32 {
        const DAC_MASK: i32 = !31;

        let am = u32::from(am_level) >> EG_AM_SHIFT[self.ams as usize];
        let delayed = self.delayed_modulation;
        let [op1, op2, op3, op4] = &mut self.operators;

        let feedback = if self.feedback > 0 {
            (op1.prev_output + op1.output) >> (10 - self.feedback)
        } else {
            0
        };
        let mut o1 = op1.sample(feedback, am);
        if self.algorithm == 7 {
            o1 &= DAC_MASK;
        }
        op1.prev_output = op1.output;
        op1.output = o1;

        let sum = match self.algorithm {
            // 1 → 2 → (late) 3 → 4
            0 => {
                let o3 = op3.sample(delayed >> 1, am);
                self.delayed_modulation = op2.sample(o1 >> 1, am);
                op4.sample(o3 >> 1, am) & DAC_MASK
            }
            // (1 + 2) → (late) 3 → 4
            1 => {
                let o3 = op3.sample(delayed >> 1, am);
                self.delayed_modulation = o1 + op2.sample(0, am);
                op4.sample(o3 >> 1, am) & DAC_MASK
            }
            // (1 + (2 → (late) 3)) → 4
            2 => {
                let o3 = op3.sample(delayed >> 1, am);
                self.delayed_modulation = op2.sample(0, am);
                op4.sample((o1 + o3) >> 1, am) & DAC_MASK
            }
            // ((1 → 2, late) + 3) → 4
            3 => {
                let o3 = op3.sample(0, am);
                self.delayed_modulation = op2.sample(o1 >> 1, am);
                op4.sample((delayed + o3) >> 1, am) & DAC_MASK
            }
            // (1 → 2) + (3 → 4)
            4 => {
                let o3 = op3.sample(0, am);
                (op2.sample(o1 >> 1, am) & DAC_MASK) + (op4.sample(o3 >> 1, am) & DAC_MASK)
            }
            // (1 → 2) + (1 → (late) 3) + (1 → 4)
            5 => {
                self.delayed_modulation = o1;
                (op3.sample(delayed >> 1, am) & DAC_MASK)
                    + (op2.sample(o1 >> 1, am) & DAC_MASK)
                    + (op4.sample(o1 >> 1, am) & DAC_MASK)
            }
            // (1 → 2) + 3 + 4
            6 => {
                (op3.sample(0, am) & DAC_MASK)
                    + (op2.sample(o1 >> 1, am) & DAC_MASK)
                    + (op4.sample(0, am) & DAC_MASK)
            }
            // 1 + 2 + 3 + 4
            _ => {
                o1 + (op3.sample(0, am) & DAC_MASK)
                    + (op2.sample(0, am) & DAC_MASK)
                    + (op4.sample(0, am) & DAC_MASK)
            }
        };
        sum.clamp(-8192, 8191)
    }

    /// Advances all four phases by one sample. `special` holds operators 1-3's
    /// own frequencies in channel 3 special mode.
    fn advance_phases(&mut self, pm_level: u8, special: Option<&Ch3Frequencies>) {
        let (pms, fnum, block) = (self.pms, self.fnum, self.block);
        let step = |fnum, block| {
            (
                base_phase_step(fnum, block, Self::lfo_pm_offset(pms, fnum, pm_level)),
                key_code(fnum, block),
            )
        };
        let channel = step(fnum, block);
        for (idx, op) in self.operators.iter_mut().enumerate() {
            let (base, kc) = match special {
                Some(freq) if idx < 3 => step(freq.fnum[idx], freq.block[idx]),
                _ => channel,
            };
            op.phase = op.phase.wrapping_add(op.phase_increment(base, kc));
        }
    }

    /// Key code of each operator (see [`Self::advance_phases`] for `special`).
    fn key_codes(&self, special: Option<&Ch3Frequencies>) -> [u8; 4] {
        let kc = key_code(self.fnum, self.block);
        special.map_or([kc; 4], |freq| {
            let own = |idx: usize| key_code(freq.fnum[idx], freq.block[idx]);
            [own(0), own(1), own(2), kc]
        })
    }
}

/// Operators 1-3's own frequencies in channel 3 special mode.
#[derive(Debug, Clone, Copy)]
struct Ch3Frequencies {
    fnum: [u16; 3],
    block: [u8; 3],
}

/// Pans one channel and adds the discrete chip's DAC "ladder effect".
///
/// The YM2612's 9-bit DAC has a gap around zero: a negative sample comes out
/// 7 steps too low, or 8 on a muted side, relative to a non-negative one.
/// Offsets are relative to an idle channel, so silence stays exactly 0; the
/// constant part Genesis Plus GX keeps is removed by its DC filter anyway.
const fn pan_with_ladder(out: i32, enabled: bool) -> i32 {
    let panned = if enabled { out } else { 0 };
    if out < 0 {
        panned - ((8 - enabled as i32) << 5)
    } else {
        panned
    }
}

// ── YM2612 ───────────────────────────────────────────────────────────────

/// Yamaha YM2612 (OPN2) FM synthesizer.
///
/// Provides 6 channels of 4-operator FM synthesis with 8 algorithm topologies,
/// per-operator ADSR envelopes, stereo panning, LFO, timers, and DAC mode
/// on channel 6.
///
/// # Usage
///
/// Write registers via the two-step address/data protocol:
/// ```ignore
/// ym.write_address(0, 0x28);   // latch key-on register
/// ym.write_data(0xF0);      // key-on all ops for channel 0
/// ```
///
/// Produce audio samples:
/// ```ignore
/// let (left, right) = ym.output_sample();
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ym2612 {
    /// The six FM channels.
    channels: [Channel; 6],
    /// Whether DAC mode is enabled (replaces channel 6 FM output).
    dac_enabled: bool,
    /// DAC output value (signed, from the 8-bit register).
    dac_value: i16,
    /// Last register address written to each port.
    address_latch: [u8; 2],
    /// Port the last address was written to. The chip has one address latch,
    /// so a data write on either port goes to this bank's register.
    #[serde(default)]
    address_bank: u8,
    /// Timer overflow status flags (bits 0-1).
    status: u8,
    /// 10-bit Timer A period register.
    timer_a_period: u16,
    /// Samples until Timer A expires (see [`ym2612_timer`]).
    timer_a_counter: u16,
    /// 8-bit Timer B period register.
    timer_b_period: u8,
    /// Samples until Timer B expires.
    timer_b_counter: u16,
    /// Timer control register (0x27).
    timer_control: u8,
    /// LFO enabled flag.
    lfo_enabled: bool,
    /// LFO frequency selector (0-7).
    lfo_frequency: u8,
    /// LFO internal counter.
    lfo_counter: u32,
    /// LFO phase accumulator.
    lfo_phase: u8,
    /// EG sample divider (counts 0, 1, 2 then resets — /3 timing).
    eg_timer: u32,
    /// Global EG cycle counter (12-bit, wraps at 4096).
    eg_counter: u32,
    /// Block / fnum high bits written to 0xA4-0xA6. One latch serves all six
    /// channels; a 0xA0-0xA2 write commits it to the channel it addresses.
    #[serde(default)]
    fnum_latch: u8,
    /// Channel 3 special mode: per-operator fnum (operators 1, 2, 3).
    /// Operator 4 uses the normal channel 3 frequency.
    /// Index maps: [0]=op1 (reg 0xA9/0xAD), [1]=op2 (reg 0xAA/0xAE),
    /// [2]=op3 (reg 0xA8/0xAC).
    ch3_fnum: [u16; 3],
    /// Channel 3 special mode: per-operator block.
    ch3_block: [u8; 3],
    /// Channel 3 special mode: the shared high-byte latch of 0xAC-0xAE.
    #[serde(default)]
    ch3_fnum_latch: u8,
    /// CSM mode: Timer A holds channel 3's keys down. Set when it expires,
    /// released one sample later unless it expires again.
    csm_key_on: bool,
    /// Master tick of the next sample on the bus-side timeline, which clocks
    /// only the timers (see [`Self::run_timers_to`]).
    #[serde(default)]
    next_sample: u64,
    /// Master tick at which the busy flag clears.
    #[serde(default)]
    busy_until: u64,
    /// Debug: count of register writes (address + data pairs).
    #[serde(skip)]
    write_count: u32,
    /// Debug: trace buffer of first N register writes (bank, addr, val).
    #[serde(skip)]
    write_trace: Vec<(u8, u8, u8)>,
}

impl Ym2612 {
    /// Create a new YM2612 in its power-on state.
    ///
    /// All channels are silenced (operators at max attenuation), DAC is off,
    /// timers are stopped, and all registers are zeroed.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            channels: [
                Channel::new(),
                Channel::new(),
                Channel::new(),
                Channel::new(),
                Channel::new(),
                Channel::new(),
            ],
            dac_enabled: false,
            dac_value: 0,
            address_latch: [0; 2],
            address_bank: 0,
            status: 0,
            timer_a_period: 0,
            timer_a_counter: 0,
            timer_b_period: 0,
            timer_b_counter: 0,
            timer_control: 0,
            lfo_enabled: false,
            lfo_frequency: 0,
            lfo_counter: 0,
            lfo_phase: 0,
            eg_timer: 0,
            eg_counter: 0,
            fnum_latch: 0,
            ch3_fnum: [0; 3],
            ch3_block: [0; 3],
            ch3_fnum_latch: 0,
            csm_key_on: false,
            next_sample: ym2612_timer::SAMPLE_TICKS,
            busy_until: 0,
            write_count: 0,
            write_trace: Vec::new(),
        }
    }

    /// Resets the chip, as its /RESET line (shared with the Z80) does: every
    /// note stops and every register returns to 0, with both speakers on. The
    /// address latch and the sample clock keep going.
    pub fn reset(&mut self) {
        *self = Self {
            address_latch: self.address_latch,
            address_bank: self.address_bank,
            next_sample: self.next_sample,
            write_count: self.write_count,
            write_trace: core::mem::take(&mut self.write_trace),
            ..Self::new()
        };
    }

    /// Latch the register address for a subsequent data write.
    ///
    /// `port` selects the register bank: 0 for channels 1-3, 1 for channels 4-6.
    pub const fn write_address(&mut self, port: u8, val: u8) {
        self.address_bank = port & 1;
        self.address_latch[self.address_bank as usize] = val;
    }

    /// The register the next data write goes to, as `(bank, address)`.
    #[must_use]
    pub const fn latched_register(&self) -> (u8, u8) {
        let bank = self.address_bank & 1;
        (bank, self.address_latch[bank as usize])
    }

    /// Write data to the latched register.
    ///
    /// Both data ports reach the same register: the bank was chosen by the
    /// address write.
    pub fn write_data(&mut self, val: u8) {
        let (bank, addr) = self.latched_register();
        self.write_register(usize::from(bank), addr, val);
    }

    /// [`Self::write_data`] by a CPU at master tick `now`: the timers first run
    /// up to `now`, and the chip is busy for a while afterwards.
    pub fn write_data_at(&mut self, val: u8, now: u64) {
        self.run_timers_to(now);
        self.busy_until = ym2612_timer::busy_until(self.next_sample, now);
        self.write_data(val);
    }

    /// Read the timer flags. Reading does NOT clear them; register 0x27 does.
    #[must_use]
    pub const fn read_status(&self) -> u8 {
        self.status
    }

    /// Status byte a CPU reads from `port` (address bits 0-1) at master tick
    /// `now`: bit 7 busy, bit 1 Timer B expired, bit 0 Timer A expired.
    ///
    /// Only port 0 drives the bus on the discrete YM2612; the others read 0,
    /// as in Genesis Plus GX.
    #[must_use]
    pub const fn status_at(&self, port: u8, now: u64) -> u8 {
        if port & 3 != 0 {
            return 0;
        }
        let samples = ym2612_timer::samples_before(self.next_sample, now);
        let mut status = self.status;
        if self.run_timer_a(samples).expired && self.timer_control & 0x04 != 0 {
            status |= 0x01;
        }
        if self.run_timer_b(samples).expired && self.timer_control & 0x08 != 0 {
            status |= 0x02;
        }
        if now < self.busy_until {
            status |= 0x80;
        }
        status
    }

    /// Clocks the timers through every sample due before master tick `now`.
    ///
    /// The core keeps two copies of the chip: the one on the CPUs' bus, which
    /// uses this, and the one that makes sound, whose timers run with
    /// [`Self::output_sample_per_channel`]. Both see the same sample clock.
    pub const fn run_timers_to(&mut self, now: u64) {
        let samples = ym2612_timer::samples_before(self.next_sample, now);
        self.advance_timers(samples);
        self.next_sample += samples * ym2612_timer::SAMPLE_TICKS;
    }

    /// Master tick of the next sample on the bus-side timeline.
    #[must_use]
    pub const fn next_sample(&self) -> u64 {
        self.next_sample
    }

    /// Moves the bus-side timeline so that tick `from` becomes tick `to`.
    pub const fn rebase(&mut self, from: u64, to: u64) {
        self.next_sample = self.next_sample.saturating_sub(from) + to;
        self.busy_until = self.busy_until.saturating_sub(from) + to;
    }

    /// Copies the sound generators' running state (phases, envelopes, LFO) from
    /// `sounding`, the copy that makes sound, for a snapshot. Registers, timers
    /// and the bus-side clock stay. A channel whose keys differ is left alone:
    /// the two copies have not seen the same writes.
    pub fn copy_generators_from(&mut self, sounding: &Self) {
        self.lfo_counter = sounding.lfo_counter;
        self.lfo_phase = sounding.lfo_phase;
        self.eg_timer = sounding.eg_timer;
        self.eg_counter = sounding.eg_counter;
        self.csm_key_on = sounding.csm_key_on;
        for (channel, from) in self.channels.iter_mut().zip(&sounding.channels) {
            let same_keys = channel
                .operators
                .iter()
                .zip(&from.operators)
                .all(|(a, b)| a.key_on == b.key_on);
            if !same_keys {
                continue;
            }
            channel.delayed_modulation = from.delayed_modulation;
            for (op, from) in channel.operators.iter_mut().zip(&from.operators) {
                op.phase = from.phase;
                op.envelope = from.envelope;
                op.env_state = from.env_state;
                op.ssg_output_invert = from.ssg_output_invert;
                op.output = from.output;
                op.prev_output = from.prev_output;
            }
        }
    }

    /// Internal register write dispatch.
    fn write_register(&mut self, bank: usize, addr: u8, val: u8) {
        self.write_count += 1;
        // Only capture non-DAC writes (skip 0x2A spam)
        if addr != 0x2A && self.write_trace.len() < 500 {
            self.write_trace.push((bank as u8, addr, val));
        }
        match addr {
            // ── Global registers (bank 0 only, but writes to bank 1 are ignored) ──
            0x22 if bank == 0 => {
                // A disabled LFO is held at position 0, where its tremolo
                // attenuation is highest (see `lfo_am_level`).
                self.lfo_enabled = val & 0x08 != 0;
                if !self.lfo_enabled {
                    self.lfo_phase = 0;
                    self.lfo_counter = 0;
                }
                self.lfo_frequency = val & 0x07;
            }
            0x24 if bank == 0 => {
                // Timer A high 8 bits
                self.timer_a_period = (self.timer_a_period & 0x003) | (u16::from(val) << 2);
            }
            0x25 if bank == 0 => {
                // Timer A low 2 bits
                self.timer_a_period = (self.timer_a_period & 0x3FC) | u16::from(val & 0x03);
            }
            0x26 if bank == 0 => {
                // Timer B
                self.timer_b_period = val;
            }
            0x27 if bank == 0 => {
                self.write_mode(val);
            }
            0x28 if bank == 0 => {
                // Key on/off
                let ch_sel = val & 0x07;
                let ch_idx = match ch_sel {
                    0..=2 => ch_sel as usize,
                    4..=6 => (ch_sel - 4 + 3) as usize,
                    _ => return, // Invalid channel
                };
                let kc = self.key_codes(ch_idx);
                let csm = ch_idx == 2 && self.csm_key_on;
                // $28 key-on bits use operator-number ordering, not register-slot
                // ordering: bit4=op1, bit5=op2, bit6=op3, bit7=op4.
                for (op_idx, op) in self.channels[ch_idx].operators.iter_mut().enumerate() {
                    if val & (0x10 << op_idx) != 0 {
                        op.key_on(kc[op_idx], csm);
                    } else {
                        op.key_off(csm);
                    }
                }
            }
            0x2A if bank == 0 => {
                // DAC data
                self.dac_value = i16::from(val) - 128;
            }
            0x2B if bank == 0 => {
                // DAC enable
                self.dac_enabled = val & 0x80 != 0;
            }

            // ── Per-operator registers ───────────────────────────────────
            0x30..=0x9F => {
                let ch_raw = addr & 0x03;
                if ch_raw == 3 {
                    return; // Invalid channel slot
                }
                let ch_idx = ch_raw as usize + bank * 3;
                if ch_idx >= 6 {
                    return;
                }
                let slot = ((addr >> 2) & 0x03) as usize;
                let op_idx = SLOT_TO_OPERATOR[slot];
                let op = &mut self.channels[ch_idx].operators[op_idx];

                match addr & 0xF0 {
                    0x30 => {
                        // DT1/MUL
                        op.multiply = val & 0x0F;
                        op.detune = (val >> 4) & 0x07;
                    }
                    0x40 => {
                        // TL
                        op.total_level = val & 0x7F;
                    }
                    0x50 => {
                        // RS/AR
                        op.attack_rate = val & 0x1F;
                        op.key_scale = (val >> 6) & 0x03;
                    }
                    0x60 => {
                        // AM/DR
                        op.am_enable = val & 0x80 != 0;
                        op.decay_rate = val & 0x1F;
                    }
                    0x70 => {
                        // SR
                        op.sustain_rate = val & 0x1F;
                    }
                    0x80 => {
                        // SL/RR
                        op.write_sl_rr(val);
                    }
                    0x90 => {
                        // SSG-EG
                        op.write_ssg_eg(val);
                    }
                    _ => {} // Should not happen given the 0x30..=0x9F range
                }
            }

            // ── Per-channel registers ────────────────────────────────────
            0xA0..=0xA2 => {
                // Frequency number low byte — commits both latched high and new low
                let ch_offset = (addr & 0x03) as usize;
                let ch_idx = ch_offset + bank * 3;
                if ch_idx < 6 {
                    let hi = self.fnum_latch;
                    self.channels[ch_idx].fnum = (u16::from(hi & 0x07) << 8) | u16::from(val);
                    self.channels[ch_idx].block = (hi >> 3) & 0x07;
                }
            }
            0xA4..=0xA6 => {
                // Block / frequency number high bits — latch only, committed
                // atomically when the corresponding 0xA0-0xA2 is written.
                self.fnum_latch = val;
            }
            0xA8..=0xAA if bank == 0 => {
                // Channel 3 special mode: per-operator frequency low bytes.
                // 0xA8 → op3 (index 2), 0xA9 → op1 (index 0), 0xAA → op2 (index 1)
                let slot = (addr - 0xA8) as usize;
                let idx = match slot {
                    0 => 2, // 0xA8 → op3
                    1 => 0, // 0xA9 → op1
                    _ => 1, // 0xAA → op2
                };
                let hi = self.ch3_fnum_latch;
                self.ch3_fnum[idx] = (u16::from(hi & 0x07) << 8) | u16::from(val);
                self.ch3_block[idx] = (hi >> 3) & 0x07;
            }
            0xAC..=0xAE if bank == 0 => {
                // Channel 3 special mode: per-operator frequency high bytes (latch).
                self.ch3_fnum_latch = val;
            }
            0xB0..=0xB2 => {
                // Algorithm / Feedback
                let ch_idx = (addr & 0x03) as usize + bank * 3;
                if ch_idx < 6 {
                    self.channels[ch_idx].algorithm = val & 0x07;
                    self.channels[ch_idx].feedback = (val >> 3) & 0x07;
                }
            }
            0xB4..=0xB6 => {
                // Panning / AMS / PMS
                let ch_idx = (addr & 0x03) as usize + bank * 3;
                if ch_idx < 6 {
                    self.channels[ch_idx].panning_left = val & 0x80 != 0;
                    self.channels[ch_idx].panning_right = val & 0x40 != 0;
                    self.channels[ch_idx].ams = (val >> 4) & 0x03;
                    self.channels[ch_idx].pms = val & 0x07;
                }
            }
            _ => {
                // Unhandled register — ignore silently
            }
        }
    }

    /// Register 0x27: channel 3 mode, timer start/stop and flag control.
    fn write_mode(&mut self, val: u8) {
        // Leaving CSM mode lets go of the keys Timer A was holding.
        if val & 0xC0 != 0x80 && self.csm_key_on {
            self.release_csm_keys();
        }
        // Starting a timer loads it; a running one keeps counting.
        let started = val & !self.timer_control;
        if started & 0x01 != 0 {
            self.timer_a_counter = self.timer_a_reload();
        }
        if started & 0x02 != 0 {
            self.timer_b_counter = self.timer_b_reload();
        }
        self.status &= !((val >> 4) & 0x03);
        self.timer_control = val;
    }

    /// Timer A's length in samples.
    const fn timer_a_reload(&self) -> u16 {
        1024 - (self.timer_a_period & 0x3FF)
    }

    /// Timer B's length in samples.
    const fn timer_b_reload(&self) -> u16 {
        (256 - self.timer_b_period as u16) * 16
    }

    /// Timer A after `samples` more samples (unchanged while stopped).
    const fn run_timer_a(&self, samples: u64) -> ym2612_timer::TimerRun {
        let samples = if self.timer_control & 0x01 != 0 {
            samples
        } else {
            0
        };
        ym2612_timer::run(self.timer_a_counter, self.timer_a_reload(), samples)
    }

    /// Timer B after `samples` more samples (unchanged while stopped).
    const fn run_timer_b(&self, samples: u64) -> ym2612_timer::TimerRun {
        let samples = if self.timer_control & 0x02 != 0 {
            samples
        } else {
            0
        };
        ym2612_timer::run(self.timer_b_counter, self.timer_b_reload(), samples)
    }

    /// Clocks both timers by `samples` samples and sets the enabled flags of
    /// those that expired. Returns whether Timer A did.
    const fn advance_timers(&mut self, samples: u64) -> bool {
        let a = self.run_timer_a(samples);
        let b = self.run_timer_b(samples);
        self.timer_a_counter = a.counter;
        self.timer_b_counter = b.counter;
        if a.expired && self.timer_control & 0x04 != 0 {
            self.status |= 0x01;
        }
        if b.expired && self.timer_control & 0x08 != 0 {
            self.status |= 0x02;
        }
        a.expired
    }

    /// One sample of CSM: Timer A expiring keys channel 3 on, and the keys are
    /// let go on the next sample unless it expires again. Operators whose key
    /// is already down are not affected.
    fn clock_csm(&mut self, timer_a_expired: bool) {
        if timer_a_expired && self.timer_control & 0xC0 == 0x80 {
            if !self.csm_key_on {
                let kc = self.key_codes(2);
                for (op, kc) in self.channels[2].operators.iter_mut().zip(kc) {
                    if !op.key_on {
                        op.start_note(kc);
                    }
                }
                self.csm_key_on = true;
            }
        } else if self.csm_key_on {
            self.release_csm_keys();
        }
    }

    fn release_csm_keys(&mut self) {
        for op in &mut self.channels[2].operators {
            if !op.key_on {
                op.start_release();
            }
        }
        self.csm_key_on = false;
    }

    /// Operators 1-3's own frequencies when `ch_idx` is channel 3 in special
    /// (or CSM) mode.
    const fn special_frequencies(&self, ch_idx: usize) -> Option<Ch3Frequencies> {
        if ch_idx == 2 && self.timer_control & 0xC0 != 0 {
            Some(Ch3Frequencies {
                fnum: self.ch3_fnum,
                block: self.ch3_block,
            })
        } else {
            None
        }
    }

    /// Key code of each operator of a channel.
    fn key_codes(&self, ch_idx: usize) -> [u8; 4] {
        self.channels[ch_idx].key_codes(self.special_frequencies(ch_idx).as_ref())
    }

    /// The LFO's tremolo attenuation: a triangle falling from 126 to 0 and
    /// back. A stopped LFO sits at 126, so operators with AM enabled play
    /// quieter (MegaDrive Venom relies on it, per ymfm).
    const fn lfo_am_level(&self) -> u8 {
        if self.lfo_phase < 64 {
            (self.lfo_phase ^ 63) << 1
        } else {
            (self.lfo_phase & 63) << 1
        }
    }

    const fn advance_lfo(&mut self) {
        if !self.lfo_enabled {
            return;
        }
        self.lfo_counter += 1;
        if self.lfo_counter >= LFO_CYCLES[self.lfo_frequency as usize] {
            self.lfo_counter = 0;
            self.lfo_phase = (self.lfo_phase + 1) & 0x7F;
        }
    }

    /// One sample of every channel after panning and the DAC ladder effect, in
    /// 14-bit units. An idle chip gives exactly 0.
    fn output_sample_raw_per_channel(&mut self) -> [(i32, i32); 6] {
        for ch_idx in 0..6 {
            if self.channels[ch_idx]
                .operators
                .iter()
                .any(Operator::ssg_enabled)
            {
                let kc = self.key_codes(ch_idx);
                for (op, kc) in self.channels[ch_idx].operators.iter_mut().zip(kc) {
                    op.clock_ssg_eg(kc);
                }
            }
        }

        let am_level = self.lfo_am_level();
        let pm_level = self.lfo_phase >> 2;
        let samples = core::array::from_fn(|ch_idx| {
            let special = self.special_frequencies(ch_idx);
            let channel = &mut self.channels[ch_idx];
            // The DAC takes channel 6's place; its operators stop meanwhile.
            let out = if ch_idx == 5 && self.dac_enabled {
                i32::from(self.dac_value) << 6
            } else {
                let out = channel.synthesize(am_level);
                channel.advance_phases(pm_level, special.as_ref());
                out
            };
            (
                pan_with_ladder(out, channel.panning_left),
                pan_with_ladder(out, channel.panning_right),
            )
        });

        self.advance_lfo();

        // The envelopes run at a third of the sample rate.
        self.eg_timer += 1;
        if self.eg_timer >= 3 {
            self.eg_timer = 0;
            // 12-bit counter that skips 0 when it wraps.
            self.eg_counter += 1;
            if self.eg_counter >= 0x1000 {
                self.eg_counter = 1;
            }
            for ch_idx in 0..6 {
                let kc = self.key_codes(ch_idx);
                for (op, kc) in self.channels[ch_idx].operators.iter_mut().zip(kc) {
                    op.clock_envelope(kc, self.eg_counter);
                }
            }
        }

        let timer_a_expired = self.advance_timers(1);
        self.clock_csm(timer_a_expired);

        samples
    }

    /// Produce one stereo audio sample per FM channel.
    ///
    /// Called at the native YM2612 sample rate (~53.267 kHz). Each channel pair
    /// is normalized to the range `[-1.0, 1.0]` using the same global scaling as
    /// the legacy stereo sum path.
    pub fn output_sample_per_channel(&mut self) -> [(f32, f32); 6] {
        let raw = self.output_sample_raw_per_channel();
        core::array::from_fn(|idx| {
            let (left, right) = raw[idx];
            (left as f32 * Self::FM_SCALE, right as f32 * Self::FM_SCALE)
        })
    }

    /// Produce one stereo audio sample.
    ///
    /// Called at the native YM2612 sample rate (~53.267 kHz). Returns `(left, right)`
    /// normalized to the range `[-1.0, 1.0]`.
    ///
    /// The envelope generator runs at `FM_RATE/3` (~17.7 kHz), gated by `eg_timer`.
    pub fn output_sample(&mut self) -> (f32, f32) {
        let raw = self.output_sample_raw_per_channel();
        let left_sum: i32 = raw.iter().map(|&(left, _)| left).sum();
        let right_sum: i32 = raw.iter().map(|&(_, right)| right).sum();

        // Scale to float using the shared FM output scale (see `FM_SCALE`).
        (
            left_sum as f32 * Self::FM_SCALE,
            right_sum as f32 * Self::FM_SCALE,
        )
    }

    /// Normalization applied to the raw summed FM output to reach `[-1.0, 1.0]`.
    ///
    /// Each channel is clamped to ±256 steps of its 9-bit multiplexed DAC (32
    /// raw units each), so with 6 channels the sum spans ±1536 steps; the naive scale is therefore `1/1536`.
    /// Measured against the ymfm reference (which normalizes its native 16-bit
    /// output ÷32768), genesoxide's FM level sat at an average `rms_ratio` of
    /// ~0.9937 across the clean carrier/algorithm/LFO-PM cases — i.e. ~0.6% low.
    /// Dividing by `1536 * 0.9937` (≈1526.3) instead centers the FM `rms_ratio`
    /// on 1.0 without altering the per-channel clamp behaviour. Both the live
    /// per-channel path (`output_sample_per_channel`) and the VGM/ymfm harness
    /// path (`output_sample`) must share this constant so they stay in lockstep.
    const FM_SCALE: f32 = 1.0 / (32.0 * 1536.0 * 0.9937);
}

impl Default for Ym2612 {
    fn default() -> Self {
        Self::new()
    }
}

// ── Diagnostics ─────────────────────────────────────────────────────────

/// Diagnostic snapshot of one operator's state.
#[derive(Debug, Clone)]
pub struct OpDiag {
    pub multiply: u8,
    pub detune: u8,
    pub total_level: u8,
    pub attack_rate: u8,
    pub decay_rate: u8,
    pub sustain_rate: u8,
    pub sustain_level: u8,
    pub release_rate: u8,
    pub key_scale: u8,
    pub am_enable: bool,
    pub ssg_eg: u8,
    pub key_on: bool,
    pub envelope: u16,
    pub env_state: EnvState,
}

/// Diagnostic snapshot of one channel's state.
#[derive(Debug, Clone)]
pub struct ChannelDiag {
    pub fnum: u16,
    pub block: u8,
    pub algorithm: u8,
    pub feedback: u8,
    pub panning_left: bool,
    pub panning_right: bool,
    pub pms: u8,
    pub ams: u8,
    pub operators: [OpDiag; 4],
}

/// Diagnostic snapshot of the entire YM2612 state.
#[derive(Debug, Clone)]
pub struct Ym2612Diag {
    pub channels: [ChannelDiag; 6],
    pub dac_enabled: bool,
    pub lfo_enabled: bool,
    pub lfo_frequency: u8,
    pub timer_control: u8,
}

impl Ym2612 {
    /// Capture a diagnostic snapshot of the entire chip state.
    ///
    /// For debugging and test assertions — exposes internal state that's
    /// normally private.
    #[must_use]
    pub fn diagnostic(&self) -> Ym2612Diag {
        let channels = core::array::from_fn(|i| {
            let ch = &self.channels[i];
            ChannelDiag {
                fnum: ch.fnum,
                block: ch.block,
                algorithm: ch.algorithm,
                feedback: ch.feedback,
                panning_left: ch.panning_left,
                panning_right: ch.panning_right,
                pms: ch.pms,
                ams: ch.ams,
                operators: core::array::from_fn(|j| {
                    let op = &ch.operators[j];
                    OpDiag {
                        multiply: op.multiply,
                        detune: op.detune,
                        total_level: op.total_level,
                        attack_rate: op.attack_rate,
                        decay_rate: op.decay_rate,
                        sustain_rate: op.sustain_rate,
                        sustain_level: op.sustain_level,
                        release_rate: op.release_rate,
                        key_scale: op.key_scale,
                        am_enable: op.am_enable,
                        ssg_eg: op.ssg_eg,
                        key_on: op.key_on,
                        envelope: op.envelope,
                        env_state: op.env_state,
                    }
                }),
            }
        });
        Ym2612Diag {
            channels,
            dac_enabled: self.dac_enabled,
            lfo_enabled: self.lfo_enabled,
            lfo_frequency: self.lfo_frequency,
            timer_control: self.timer_control,
        }
    }

    /// Return the total number of register data writes.
    #[must_use]
    pub const fn write_count(&self) -> u32 {
        self.write_count
    }

    /// Return the first N register writes captured (bank, addr, val).
    #[must_use]
    pub fn write_trace(&self) -> &[(u8, u8, u8)] {
        &self.write_trace
    }
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper: write a register via bank 0 address/data protocol.
    fn write_reg(ym: &mut Ym2612, addr: u8, val: u8) {
        ym.write_address(0, addr);
        ym.write_data(val);
    }

    /// Helper: write a register via bank 1 address/data protocol.
    fn write_reg_bank1(ym: &mut Ym2612, addr: u8, val: u8) {
        ym.write_address(1, addr);
        ym.write_data(val);
    }

    #[test]
    fn register_write_and_read() {
        let mut ym = Ym2612::new();

        // Set algorithm 4 + feedback 3 on channel 0 (register 0xB0)
        write_reg(&mut ym, 0xB0, (3 << 3) | 4);
        assert_eq!(ym.channels[0].algorithm, 4);
        assert_eq!(ym.channels[0].feedback, 3);

        // Set frequency on channel 0: fnum=0x1A0, block=4
        // High byte first: block=4 (bits 5-3), fnum high 3 bits = 1 (bit A8)
        write_reg(&mut ym, 0xA4, (4 << 3) | 0x01); // block=4, fnum_hi=1
        write_reg(&mut ym, 0xA0, 0xA0); // fnum_lo=0xA0
        assert_eq!(ym.channels[0].fnum, 0x1A0);
        assert_eq!(ym.channels[0].block, 4);

        // Set TL=50 for ch0 op1 (slot 0 in register space, op index 0)
        // Register 0x40 = TL for slot 0, ch0
        write_reg(&mut ym, 0x40, 50);
        assert_eq!(ym.channels[0].operators[0].total_level, 50);

        // Set DT1=3/MUL=5 for ch0 op1
        write_reg(&mut ym, 0x30, (3 << 4) | 5);
        assert_eq!(ym.channels[0].operators[0].multiply, 5);
        assert_eq!(ym.channels[0].operators[0].detune, 3);

        // Bank 1: set algorithm 7 on channel 3 (first channel of bank 1)
        write_reg_bank1(&mut ym, 0xB0, 7);
        assert_eq!(ym.channels[3].algorithm, 7);
        assert_eq!(ym.channels[3].feedback, 0);

        // Verify DAC enable
        write_reg(&mut ym, 0x2B, 0x80);
        assert!(ym.dac_enabled);
        write_reg(&mut ym, 0x2B, 0x00);
        assert!(!ym.dac_enabled);
    }

    #[test]
    fn key_on_starts_attack() {
        let mut ym = Ym2612::new();

        // Configure channel 0 op1 with a moderate attack rate.
        // AR=15, fnum/block=0, KS=0 → effective rate = 2*15 + 0 = 30 (normal attack).
        write_reg(&mut ym, 0x50, 15); // AR=15 for slot 0 ch0 (op1)
        write_reg(&mut ym, 0x40, 0); // TL=0 so it's audible

        // Verify initial state is Release
        assert_eq!(ym.channels[0].operators[0].env_state, EnvState::Release);

        // Key-on channel 0, op1 (bit 4 = op1)
        write_reg(&mut ym, 0x28, 0x10); // Key-on op1 for ch0
        assert_eq!(ym.channels[0].operators[0].env_state, EnvState::Attack);
        assert!(ym.channels[0].operators[0].key_on);

        // Phase should have been reset
        assert_eq!(ym.channels[0].operators[0].phase, 0);
        // Envelope is NOT reset on key-on (hardware behavior) — it starts
        // attack from whatever the current attenuation is.
    }

    #[test]
    fn key_on_instant_attack() {
        let mut ym = Ym2612::new();

        // AR=31, fnum/block=0, KS=0 → effective rate = 2*31 + 0 = 62 (instant attack).
        // Hardware skips the Attack phase entirely and goes straight to Decay
        // with attenuation=0.
        write_reg(&mut ym, 0x50, 31); // AR=31 for slot 0 ch0
        write_reg(&mut ym, 0x40, 0);
        write_reg(&mut ym, 0x80, 0x10); // SL=1, so there is a decay phase

        write_reg(&mut ym, 0x28, 0x10); // Key-on op1 for ch0
        assert_eq!(ym.channels[0].operators[0].env_state, EnvState::Decay);
        assert_eq!(ym.channels[0].operators[0].envelope, 0);
        assert!(ym.channels[0].operators[0].key_on);
    }

    #[test]
    fn key_on_register_uses_operator_order_not_slot_order() {
        let mut ym = Ym2612::new();

        // Give op2 and op3 distinct AR values so we can tell which one was keyed.
        write_reg(&mut ym, 0x58, 31); // slot 2 -> op2
        write_reg(&mut ym, 0x54, 15); // slot 1 -> op3

        // bit 5 of $28 is operator 2, not slot 1/op3.
        write_reg(&mut ym, 0x28, 0x20);
        assert!(
            ym.channels[0].operators[1].key_on,
            "op2 should be keyed by bit 5"
        );
        assert!(!ym.channels[0].operators[2].key_on, "op3 should remain off");

        write_reg(&mut ym, 0x28, 0x00);

        // bit 6 of $28 is operator 3, not slot 2/op2.
        write_reg(&mut ym, 0x28, 0x40);
        assert!(
            ym.channels[0].operators[2].key_on,
            "op3 should be keyed by bit 6"
        );
        assert!(!ym.channels[0].operators[1].key_on, "op2 should remain off");
    }

    #[test]
    fn key_off_starts_release() {
        let mut ym = Ym2612::new();

        // Set up and key-on with instant attack (AR=31 → rate 62)
        write_reg(&mut ym, 0x50, 31); // AR=31
        write_reg(&mut ym, 0x28, 0xF0); // Key-on all ops for ch0

        // Instant attack with SL=0 skips to Sustain
        assert_eq!(ym.channels[0].operators[0].env_state, EnvState::Sustain);

        // Advance a few samples so envelope progresses
        for _ in 0..100 {
            ym.output_sample();
        }

        // Key-off (write 0 to key-on bits for ch0)
        write_reg(&mut ym, 0x28, 0x00);

        // All operators should now be in Release
        for (op_idx, op) in ym.channels[0].operators.iter().enumerate() {
            assert_eq!(
                op.env_state,
                EnvState::Release,
                "operator {op_idx} should be in Release after key-off"
            );
            assert!(!op.key_on);
        }
    }

    #[test]
    fn dac_mode_replaces_channel_6() {
        let mut ym = Ym2612::new();

        // Enable DAC
        write_reg(&mut ym, 0x2B, 0x80);
        assert!(ym.dac_enabled);

        // Write DAC value (0x80 = center/zero after offset, 0xFF = max positive)
        write_reg(&mut ym, 0x2A, 0xFF);
        assert_eq!(ym.dac_value, 127); // 0xFF - 128 = 127

        // Ensure channel 6 panning is on
        write_reg_bank1(&mut ym, 0xB6, 0xC0); // Both L+R

        // Generate a sample — channel 6 should use DAC output
        let (left, right) = ym.output_sample();

        // DAC output: 127 << 1 = 254, scaled by 1/1536 ≈ 0.1654
        let expected = 127.0 * 2.0 / 1536.0;
        assert!(
            (left - expected).abs() < 0.01,
            "DAC left output {left} should be near {expected}"
        );
        assert!(
            (right - expected).abs() < 0.01,
            "DAC right output {right} should be near {expected}"
        );

        // Write a different DAC value
        write_reg(&mut ym, 0x2A, 0x00);
        assert_eq!(ym.dac_value, -128); // 0 - 128 = -128

        let (left2, _) = ym.output_sample();
        let expected2 = -128.0 * 2.0 / 1536.0;
        assert!(
            (left2 - expected2).abs() < 0.01,
            "DAC left output {left2} should be near {expected2}"
        );
    }

    #[test]
    fn algorithm_routing() {
        let mut ym = Ym2612::new();

        // Set channel 0 to algorithm 7 (all 4 ops output independently)
        write_reg(&mut ym, 0xB0, 0x07); // algo=7, feedback=0
        write_reg(&mut ym, 0xB4, 0xC0); // Both L+R panning

        // Set a frequency so operators produce non-zero phase increments
        write_reg(&mut ym, 0xA4, (3 << 3) | 0x03); // block=3, fnum_hi=3
        write_reg(&mut ym, 0xA0, 0x00); // fnum_lo=0 -> fnum=0x300

        // Set all 4 operators: TL=0, AR=31, MUL=1
        // Operator slot mapping: slot 0=op1(0x30), slot 1=op3(0x34), slot 2=op2(0x38), slot 3=op4(0x3C)
        for slot_offset in [0x00u8, 0x04, 0x08, 0x0C] {
            write_reg(&mut ym, 0x30 + slot_offset, 0x01); // MUL=1
            write_reg(&mut ym, 0x40 + slot_offset, 0); // TL=0
            write_reg(&mut ym, 0x50 + slot_offset, 31); // AR=31
            write_reg(&mut ym, 0x80 + slot_offset, 0x0F); // SL=0, RR=15
        }

        // Key-on all 4 operators for channel 0
        write_reg(&mut ym, 0x28, 0xF0);

        // Advance enough for attack to complete (envelope → 0)
        for _ in 0..500 {
            ym.output_sample();
        }

        // At this point all 4 operators should have envelopes near 0 (loud).
        // With algorithm 7, all 4 contribute to output.
        // Generate a sample and verify it's non-zero.
        let (left, right) = ym.output_sample();
        assert!(
            left.abs() > 0.001 || right.abs() > 0.001,
            "algorithm 7 should produce audible output, got L={left}, R={right}"
        );

        // Now test algorithm 0 (serial chain): only op4 goes to output.
        // Disable all ops first.
        write_reg(&mut ym, 0x28, 0x00);
        let mut ym2 = Ym2612::new();

        write_reg(&mut ym2, 0xB0, 0x00); // algo=0, feedback=0
        write_reg(&mut ym2, 0xB4, 0xC0);
        write_reg(&mut ym2, 0xA4, (3 << 3) | 0x03);
        write_reg(&mut ym2, 0xA0, 0x00);

        // Only set TL=0 for op4 (slot 3 = register offset 0x0C), others silent
        for slot_offset in [0x00u8, 0x04, 0x08, 0x0C] {
            write_reg(&mut ym2, 0x30 + slot_offset, 0x01);
            write_reg(&mut ym2, 0x50 + slot_offset, 31);
            write_reg(&mut ym2, 0x80 + slot_offset, 0x0F);
            // TL: ops 1-3 at max attenuation, op4 audible
            if slot_offset == 0x0C {
                write_reg(&mut ym2, 0x40 + slot_offset, 0); // op4 loud
            } else {
                write_reg(&mut ym2, 0x40 + slot_offset, 127); // ops 1-3 silent
            }
        }

        write_reg(&mut ym2, 0x28, 0xF0);

        // Advance for envelope to progress
        for _ in 0..500 {
            ym2.output_sample();
        }

        // Even with algo 0, op4 receives modulation from the chain.
        // Since modulators are silent (TL=127), op4 is essentially unmodulated
        // and should still produce some output.
        let (l, r) = ym2.output_sample();
        // The carrier (op4) should produce sound
        assert!(
            l.abs() > 0.0001 || r.abs() > 0.0001,
            "algorithm 0 carrier (op4) should produce output, got L={l}, R={r}"
        );
    }

    /// One operator at full volume that sustains: channel 1, algorithm 7.
    fn sustained_tone(ym: &mut Ym2612) {
        write_reg(ym, 0xB0, 0x07);
        write_reg(ym, 0x30, 0x01);
        write_reg(ym, 0x50, 0x1F);
        write_reg(ym, 0xA4, 0x22);
        write_reg(ym, 0xA0, 0x8D);
        write_reg(ym, 0x28, 0x10);
    }

    /// Highest left output of channel 1 over the next `samples` samples, in
    /// 14-bit units. (Negative samples carry the DAC offset.)
    fn raw_peak(ym: &mut Ym2612, samples: usize) -> i32 {
        (0..samples)
            .map(|_| ym.output_sample_raw_per_channel()[0].0)
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn data_writes_go_to_the_bank_of_the_last_address_write() {
        let mut ym = Ym2612::new();
        ym.write_address(0, 0xB0);
        ym.write_address(1, 0xB1);
        assert_eq!(ym.latched_register(), (1, 0xB1));
        ym.write_data(0x05);
        assert_eq!(ym.channels[4].algorithm, 5);
        assert_eq!(ym.channels[0].algorithm, 0);
    }

    #[test]
    fn one_frequency_latch_serves_every_channel() {
        let mut ym = Ym2612::new();
        write_reg(&mut ym, 0xA4, 0x22);
        write_reg_bank1(&mut ym, 0xA1, 0x34);
        assert_eq!((ym.channels[4].block, ym.channels[4].fnum), (4, 0x234));
        assert_eq!(ym.channels[0].fnum, 0);
        // Channel 3's own frequencies have a latch of their own.
        write_reg(&mut ym, 0xA9, 0x56);
        assert_eq!((ym.ch3_block[0], ym.ch3_fnum[0]), (0, 0x056));
    }

    #[test]
    fn a_stopped_lfo_still_attenuates_tremolo_operators() {
        let mut ym = Ym2612::new();
        sustained_tone(&mut ym);
        let plain = raw_peak(&mut ym, 500);
        write_reg(&mut ym, 0x60, 0x80);
        write_reg(&mut ym, 0xB4, 0xF0);
        let tremolo = raw_peak(&mut ym, 500);
        // 126 units of 6 dB / 64: 11.8 dB, a factor of 3.9.
        let ratio = f64::from(plain) / f64::from(tremolo);
        assert!((3.7..4.1).contains(&ratio), "ratio {ratio}");
    }

    #[test]
    fn modulation_reaches_operator_3_one_sample_late() {
        // Algorithm 5: operator 1 modulates 2 and 4 at once and 3 a sample later.
        let mut ym = Ym2612::new();
        let mut channel = ym.channels[0].clone();
        channel.algorithm = 5;
        for (op, silent) in channel.operators.iter_mut().zip([false, true, false, true]) {
            op.envelope = if silent { MAX_ATTENUATION } else { 0 };
            op.env_state = EnvState::Sustain;
        }
        channel.operators[0].phase = 0x100 << 10; // the peak of the sine
        ym.channels[0] = channel;
        let first = ym.channels[0].synthesize(0);
        let second = ym.channels[0].synthesize(0);
        assert_eq!(first, 0, "nothing modulates operator 3 yet");
        assert_ne!(second, 0, "operator 1's last sample arrives");
    }

    #[test]
    fn negative_samples_carry_the_dac_ladder_offset() {
        assert_eq!(pan_with_ladder(0, true), 0);
        assert_eq!(pan_with_ladder(320, true), 320);
        assert_eq!(pan_with_ladder(320, false), 0);
        assert_eq!(pan_with_ladder(-320, true), -320 - 7 * 32);
        assert_eq!(pan_with_ladder(-320, false), -8 * 32);
    }

    #[test]
    fn csm_keys_channel_3_for_one_sample_per_timer_a_expiry() {
        let mut ym = Ym2612::new();
        write_reg(&mut ym, 0x52, 0x1F);
        write_reg(&mut ym, 0x82, 0x0F);
        // Timer A: 4 samples.
        write_reg(&mut ym, 0x24, 0xFF);
        write_reg(&mut ym, 0x25, 0x00);
        write_reg(&mut ym, 0x27, 0x81);
        let mut keyed = Vec::new();
        for _ in 0..12 {
            ym.output_sample();
            keyed.push(ym.csm_key_on);
        }
        let expected: Vec<bool> = (1..=12).map(|n| n % 4 == 0).collect();
        assert_eq!(keyed, expected);
        assert!(!ym.channels[2].operators[0].key_on);
    }

    #[test]
    fn leaving_csm_mode_releases_its_keys() {
        let mut ym = Ym2612::new();
        write_reg(&mut ym, 0x52, 0x1F);
        write_reg(&mut ym, 0x24, 0xFF);
        write_reg(&mut ym, 0x25, 0x03);
        write_reg(&mut ym, 0x27, 0x81);
        ym.output_sample();
        assert_ne!(ym.channels[2].operators[0].env_state, EnvState::Release);
        write_reg(&mut ym, 0x27, 0x00);
        assert_eq!(ym.channels[2].operators[0].env_state, EnvState::Release);
    }

    #[test]
    fn status_shows_busy_and_timer_flags_at_the_time_of_the_read() {
        let mut ym = Ym2612::new();
        let sample = ym2612_timer::SAMPLE_TICKS;
        let first = ym.next_sample();
        // Timer A: 3 samples, with its flag enabled.
        for (addr, val) in [(0x24, 0xFF), (0x25, 0x01), (0x27, 0x05)] {
            ym.write_address(0, addr);
            ym.write_data_at(val, 0);
        }
        assert_eq!(ym.status_at(0, 0), 0x80);
        assert_eq!(ym.status_at(0, ym.busy_until - 1) & 0x80, 0x80);
        assert_eq!(ym.status_at(0, ym.busy_until) & 0x80, 0);
        let expiry = first + 2 * sample;
        assert_eq!(ym.status_at(0, expiry), 0);
        assert_eq!(ym.status_at(0, expiry + 1), 0x01);
        for port in 1..4 {
            assert_eq!(ym.status_at(port, expiry + 1), 0);
        }
        // Catching up changes nothing a CPU can see.
        ym.run_timers_to(expiry + 1);
        assert_eq!(ym.status_at(0, expiry + 1), 0x01);
    }

    #[test]
    fn starting_a_timer_loads_it_and_a_running_one_keeps_counting() {
        let mut ym = Ym2612::new();
        write_reg(&mut ym, 0x26, 0xFF); // Timer B: 16 samples
        write_reg(&mut ym, 0x27, 0x0A);
        ym.advance_timers(10);
        write_reg(&mut ym, 0x27, 0x0A);
        ym.advance_timers(5);
        assert_eq!(ym.read_status(), 0);
        ym.advance_timers(1);
        assert_eq!(ym.read_status(), 0x02);
    }

    #[test]
    fn reset_silences_the_chip_and_keeps_its_clock() {
        let mut ym = Ym2612::new();
        sustained_tone(&mut ym);
        ym.run_timers_to(10_000);
        let next = ym.next_sample();
        ym.reset();
        assert_eq!(raw_peak(&mut ym, 200), 0);
        assert_eq!(ym.next_sample(), next);
        assert_eq!(ym.latched_register(), (0, 0x28));
    }

    #[test]
    fn silent_on_init() {
        let mut ym = Ym2612::new();

        // All operators at max attenuation (TL=127, envelope=1023)
        let (left, right) = ym.output_sample();
        assert!(
            left.abs() < f32::EPSILON && right.abs() < f32::EPSILON,
            "new YM2612 should output silence, got L={left}, R={right}"
        );
    }

    #[test]
    fn timer_a_overflow() {
        let mut ym = Ym2612::new();

        // Set a very short Timer A period: period = 1023, so counter overflows at
        // 1024 - 1023 = 1 tick
        write_reg(&mut ym, 0x24, 0xFF); // High 8 bits = 0xFF -> period bits 9-2
        write_reg(&mut ym, 0x25, 0x03); // Low 2 bits = 3 -> total period = 0x3FF = 1023

        assert_eq!(ym.timer_a_period, 1023);

        // Enable Timer A run + Timer A overflow flag
        // Bit 0 = Timer A run, Bit 2 = Timer A enable (flag generation)
        write_reg(&mut ym, 0x27, 0x05);

        // Status should start clean
        assert_eq!(
            ym.status & 0x01,
            0,
            "timer A flag should be clear initially"
        );

        // Advance samples until the timer overflows (period 1023 means
        // overflow at 1024 - 1023 = 1 tick)
        ym.output_sample();

        // Timer A flag should now be set
        assert_ne!(
            ym.status & 0x01,
            0,
            "timer A overflow flag should be set after {} ticks",
            1
        );

        // Reading status should return the flag but NOT clear it
        let status = ym.read_status();
        assert_ne!(
            status & 0x01,
            0,
            "read_status should return the overflow flag"
        );
        assert_ne!(
            ym.status & 0x01,
            0,
            "timer A flag should persist after reading (only cleared by reg 0x27)"
        );

        // Writing register 0x27 with bit 4 set should clear Timer A flag
        write_reg(&mut ym, 0x27, 0x15); // bit4=reset A, bit2=enable A flag, bit0=run A
        assert_eq!(
            ym.status & 0x01,
            0,
            "timer A flag should be cleared after writing 0x27 with bit 4"
        );
    }

    /// Diagnostic: measure the actual output pitch of a pure sine tone.
    ///
    /// Sets up a single operator on algorithm 7, frequency A4 (440 Hz),
    /// counts zero-crossings to determine the output frequency, and
    /// verifies it matches the expected pitch.
    #[test]
    fn pitch_accuracy_a440() {
        let mut ym = Ym2612::new();

        // Algorithm 7 (all ops independent), only use op1
        write_reg(&mut ym, 0xB0, 0x07); // algo=7, fb=0
        write_reg(&mut ym, 0xB4, 0xC0); // L+R panning

        // Set op1: TL=0, AR=31 (instant attack), MUL=1, no detune
        write_reg(&mut ym, 0x30, 0x01); // DT=0, MUL=1
        write_reg(&mut ym, 0x40, 0x00); // TL=0
        write_reg(&mut ym, 0x50, 0x1F); // AR=31
        write_reg(&mut ym, 0x60, 0x00); // DR=0
        write_reg(&mut ym, 0x70, 0x00); // SR=0
        write_reg(&mut ym, 0x80, 0x0F); // SL=0, RR=15

        // Silence op2, op3, op4 (set TL=127)
        for slot_offset in [0x04u8, 0x08, 0x0C] {
            write_reg(&mut ym, 0x40 + slot_offset, 127);
        }

        // A4 = 440 Hz at YM2612 native rate 53267 Hz.
        // YMFM/Nuked OPN2 phase step for MUL=1 is effectively:
        //   phase_inc = fnum * 2^(block - 1)
        // For 440 Hz: phase_inc = 440 * 2^20 / 53267 ≈ 8665
        // Solve: fnum * 2^(block - 1) = 8665
        // block=4: fnum = 8665/8 = 1083 = 0x43B
        let fnum: u16 = 0x43B; // 1083
        let block: u8 = 4;
        write_reg(&mut ym, 0xA4, (block << 3) | ((fnum >> 8) as u8 & 0x07));
        write_reg(&mut ym, 0xA0, (fnum & 0xFF) as u8);

        // Key-on op1 only
        write_reg(&mut ym, 0x28, 0x10);

        // Let envelope settle (attack + initial transient)
        for _ in 0..1000 {
            ym.output_sample();
        }

        // Collect samples at YM2612 native rate (53267 Hz) and count
        // positive-to-negative zero crossings
        let native_rate = 53267.0_f64;
        let num_samples = 10000;
        let mut samples = Vec::with_capacity(num_samples);
        for _ in 0..num_samples {
            let (l, _) = ym.output_sample();
            samples.push(l);
        }

        // Count zero crossings (positive → negative)
        let mut crossings = 0u32;
        for i in 1..samples.len() {
            if samples[i - 1] >= 0.0 && samples[i] < 0.0 {
                crossings += 1;
            }
        }

        // Each zero crossing (pos→neg) = one full cycle
        let measured_freq = f64::from(crossings) * native_rate / num_samples as f64;
        let expected_freq = 440.0;

        eprintln!("=== PITCH DIAGNOSTIC ===");
        eprintln!("fnum={fnum:#06X}, block={block}, MUL=1");
        eprintln!("phase_inc = {}", u32::from(fnum) * (1 << (block - 1)));
        eprintln!("Expected: {expected_freq:.1} Hz");
        eprintln!("Measured: {measured_freq:.1} Hz");
        eprintln!(
            "Ratio (measured/expected): {:.4}",
            measured_freq / expected_freq
        );
        eprintln!("Zero crossings: {crossings} in {num_samples} samples");
        eprintln!("Sample[0..8]: {:?}", &samples[0..8]);

        // Also check the raw phase accumulator behavior
        let phase_inc = u32::from(fnum) * (1u32 << (block - 1));
        let cycle_in_samples_20bit = f64::from(1u32 << 20) / f64::from(phase_inc);
        let cycle_in_samples_22bit = f64::from(1u32 << 22) / f64::from(phase_inc);
        eprintln!(
            "Phase inc: {phase_inc}, 20-bit cycle: {cycle_in_samples_20bit:.1} samples, \
             22-bit cycle: {cycle_in_samples_22bit:.1} samples"
        );
        eprintln!(
            "Freq if 20-bit: {:.1} Hz, if 22-bit: {:.1} Hz",
            native_rate / cycle_in_samples_20bit,
            native_rate / cycle_in_samples_22bit
        );

        // Allow 10% tolerance (we're counting discrete zero crossings)
        let ratio = measured_freq / expected_freq;
        assert!(
            (0.80..=1.20).contains(&ratio),
            "Pitch should be within 20% of expected. Got {measured_freq:.1} Hz, \
             expected {expected_freq:.1} Hz (ratio {ratio:.3})"
        );
    }

    /// Diagnostic: check FM modulated instrument waveform for distortion artifacts.
    ///
    /// Programs algorithm 0 (serial chain, op1→op2→op3→op4) with moderate
    /// modulation depth and prints waveform statistics.
    #[test]
    fn fm_modulated_waveform_diagnostic() {
        let mut ym = Ym2612::new();

        // Algorithm 0 (serial: op1→op2→op3→op4), feedback=3 on op1
        write_reg(&mut ym, 0xB0, 3 << 3); // fb=3, algo=0
        write_reg(&mut ym, 0xB4, 0xC0); // L+R panning

        // Op1 (modulator): MUL=2, TL=40, fast envelope
        write_reg(&mut ym, 0x30, 0x02); // DT=0, MUL=2
        write_reg(&mut ym, 0x40, 40); // TL=40
        write_reg(&mut ym, 0x50, 0x1F); // AR=31
        write_reg(&mut ym, 0x60, 0x00); // DR=0
        write_reg(&mut ym, 0x70, 0x00); // SR=0
        write_reg(&mut ym, 0x80, 0x0F); // SL=0, RR=15

        // Op2 (modulator): MUL=1, TL=50 — slot 2 → op2
        write_reg(&mut ym, 0x38, 0x01); // DT=0, MUL=1
        write_reg(&mut ym, 0x48, 50);
        write_reg(&mut ym, 0x58, 0x1F);
        write_reg(&mut ym, 0x68, 0x00);
        write_reg(&mut ym, 0x78, 0x00);
        write_reg(&mut ym, 0x88, 0x0F);

        // Op3 (modulator): MUL=1, TL=60 — slot 1 → op3
        write_reg(&mut ym, 0x34, 0x01); // DT=0, MUL=1
        write_reg(&mut ym, 0x44, 60);
        write_reg(&mut ym, 0x54, 0x1F);
        write_reg(&mut ym, 0x64, 0x00);
        write_reg(&mut ym, 0x74, 0x00);
        write_reg(&mut ym, 0x84, 0x0F);

        // Op4 (carrier): MUL=1, TL=0 — slot 3 → op4
        write_reg(&mut ym, 0x3C, 0x01); // DT=0, MUL=1
        write_reg(&mut ym, 0x4C, 0); // TL=0 (loudest)
        write_reg(&mut ym, 0x5C, 0x1F);
        write_reg(&mut ym, 0x6C, 0x00);
        write_reg(&mut ym, 0x7C, 0x00);
        write_reg(&mut ym, 0x8C, 0x0F);

        // Frequency: A3 (220 Hz), block=3, fnum=541
        write_reg(&mut ym, 0xA4, (3 << 3) | ((541 >> 8) as u8 & 0x07));
        write_reg(&mut ym, 0xA0, (541 % 256) as u8);

        // Key-on all operators
        write_reg(&mut ym, 0x28, 0xF0);

        // Let attack settle
        for _ in 0..500 {
            ym.output_sample();
        }

        // Collect 5000 samples (~94ms at 53kHz, ~20 cycles of 220Hz)
        let n = 5000;
        let mut samples = Vec::with_capacity(n);
        for _ in 0..n {
            let (l, _) = ym.output_sample();
            samples.push(l);
        }

        // 1. Non-silent
        let peak = samples.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        eprintln!("=== FM MODULATION DIAGNOSTIC ===");
        eprintln!("Peak amplitude: {peak:.6}");
        assert!(peak > 0.001, "Output should be non-silent, peak={peak}");

        // 2. Check DC offset
        let mean: f32 = samples.iter().sum::<f32>() / n as f32;
        eprintln!("DC offset (mean): {mean:.6}");

        // 3. Peak amplitude range
        eprintln!("Peak range: ±{peak:.4}");

        // 4. Check for discontinuities (large sample-to-sample jumps)
        let mut max_delta: f32 = 0.0;
        let mut max_delta_idx = 0;
        for i in 1..samples.len() {
            let delta = (samples[i] - samples[i - 1]).abs();
            if delta > max_delta {
                max_delta = delta;
                max_delta_idx = i;
            }
        }
        eprintln!("Max sample-to-sample delta: {max_delta:.6} at sample {max_delta_idx}");

        // 5. Waveform statistics
        let min = samples.iter().copied().fold(f32::MAX, f32::min);
        let max_val = samples.iter().copied().fold(f32::MIN, f32::max);
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / n as f32).sqrt();
        eprintln!("Min: {min:.6}, Max: {max_val:.6}, RMS: {rms:.6}");
        eprintln!("Crest factor (peak/rms): {:.2}", peak / rms);

        // 6. Zero-crossing count for rough frequency estimate
        let mut crossings = 0u32;
        for i in 1..samples.len() {
            if samples[i - 1] >= 0.0 && samples[i] < 0.0 {
                crossings += 1;
            }
        }
        let freq = f64::from(crossings) * 53267.0 / n as f64;
        eprintln!("Estimated frequency: {freq:.1} Hz (expected ~220 Hz)");

        // 7. Print first 20 raw integer outputs to check quantization
        eprintln!("First 20 samples (f32): {:?}", &samples[0..20]);

        // 8. Check operator outputs directly (raw integer values)
        // Re-create and run one sample to inspect internal state
        let mut ym2 = Ym2612::new();
        // Same setup as above
        write_reg(&mut ym2, 0xB0, 3 << 3);
        write_reg(&mut ym2, 0xB4, 0xC0);
        write_reg(&mut ym2, 0x30, 0x02);
        write_reg(&mut ym2, 0x40, 40);
        write_reg(&mut ym2, 0x50, 0x1F);
        write_reg(&mut ym2, 0x60, 0x00);
        write_reg(&mut ym2, 0x70, 0x00);
        write_reg(&mut ym2, 0x80, 0x0F);
        write_reg(&mut ym2, 0x38, 0x01);
        write_reg(&mut ym2, 0x48, 50);
        write_reg(&mut ym2, 0x58, 0x1F);
        write_reg(&mut ym2, 0x68, 0x00);
        write_reg(&mut ym2, 0x78, 0x00);
        write_reg(&mut ym2, 0x88, 0x0F);
        write_reg(&mut ym2, 0x34, 0x01);
        write_reg(&mut ym2, 0x44, 60);
        write_reg(&mut ym2, 0x54, 0x1F);
        write_reg(&mut ym2, 0x64, 0x00);
        write_reg(&mut ym2, 0x74, 0x00);
        write_reg(&mut ym2, 0x84, 0x0F);
        write_reg(&mut ym2, 0x3C, 0x01);
        write_reg(&mut ym2, 0x4C, 0);
        write_reg(&mut ym2, 0x5C, 0x1F);
        write_reg(&mut ym2, 0x6C, 0x00);
        write_reg(&mut ym2, 0x7C, 0x00);
        write_reg(&mut ym2, 0x8C, 0x0F);
        write_reg(&mut ym2, 0xA4, (3 << 3) | ((541 >> 8) as u8 & 0x07));
        write_reg(&mut ym2, 0xA0, (541 % 256) as u8);
        write_reg(&mut ym2, 0x28, 0xF0);

        for _ in 0..500 {
            ym2.output_sample();
        }

        // Print operator envelope and output state
        let ch = &ym2.channels[0];
        for (i, op) in ch.operators.iter().enumerate() {
            eprintln!(
                "Op{}: envelope={}, state={:?}, output={}, prev_output={}, TL={}, phase=0x{:05X}",
                i + 1,
                op.envelope,
                op.env_state,
                op.output,
                op.prev_output,
                op.total_level,
                op.phase
            );
        }
    }

    #[test]
    fn per_channel_output_sums_to_legacy_stereo_output() {
        fn configure(ym: &mut Ym2612) {
            write_reg(ym, 0xB0, 0x07);
            write_reg(ym, 0xB4, 0x80); // channel 0 hard left
            write_reg_bank1(ym, 0xB5, 0x40); // channel 4 hard right

            write_reg(ym, 0xA4, (4 << 3) | 0x02);
            write_reg(ym, 0xA0, 0x8D);
            write_reg_bank1(ym, 0xA5, (4 << 3) | 0x02);
            write_reg_bank1(ym, 0xA1, 0xC5);

            for slot_offset in [0x00u8, 0x04, 0x08, 0x0C] {
                write_reg(ym, 0x30 + slot_offset, 0x01);
                write_reg(ym, 0x40 + slot_offset, 0);
                write_reg(ym, 0x50 + slot_offset, 31);
                write_reg(ym, 0x80 + slot_offset, 0x0F);

                write_reg_bank1(ym, 0x31 + slot_offset, 0x01);
                write_reg_bank1(ym, 0x41 + slot_offset, 0);
                write_reg_bank1(ym, 0x51 + slot_offset, 31);
                write_reg_bank1(ym, 0x81 + slot_offset, 0x0F);
            }

            write_reg(ym, 0x28, 0xF0);
            write_reg(ym, 0x28, 0xF4);

            for _ in 0..512 {
                ym.output_sample();
            }
        }

        let mut ym_channels = Ym2612::new();
        configure(&mut ym_channels);
        let channel_samples = ym_channels.output_sample_per_channel();
        let summed_left: f32 = channel_samples.iter().map(|&(l, _)| l).sum();
        let summed_right: f32 = channel_samples.iter().map(|&(_, r)| r).sum();

        let mut ym_sum = Ym2612::new();
        configure(&mut ym_sum);
        let (left, right) = ym_sum.output_sample();

        assert!(
            (summed_left - left).abs() < 1e-6,
            "per-channel left sum {summed_left:.6} should match stereo output {left:.6}"
        );
        assert!(
            (summed_right - right).abs() < 1e-6,
            "per-channel right sum {summed_right:.6} should match stereo output {right:.6}"
        );
    }
}
