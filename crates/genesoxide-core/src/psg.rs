//! SN76489 PSG (Programmable Sound Generator) emulation.
//!
//! The SN76489 provides 3 square-wave tone channels and 1 LFSR noise channel.
//! Each channel has a 4-bit attenuation register (0 = loudest, 15 = silent).
//! Tone channels use a 10-bit period divider, and the noise channel uses a
//! 16-bit linear-feedback shift register (LFSR) in either periodic or white
//! noise mode.
//!
//! In the Genesis, the PSG is written by the 68000 at 0xC00011 and by the Z80
//! at 0x7F11. Both route to [`Psg::write`].

use serde::{Deserialize, Serialize};

// ── Volume table ──────────────────────────────────────────────────────────

/// 2 dB attenuation steps. Index 0 is maximum volume, index 15 is silent.
const VOLUME_TABLE: [f32; 16] = [
    1.0,   // 0:  0 dB (max)
    0.794, // 1: -2 dB
    0.631, // 2: -4 dB
    0.501, // 3: -6 dB
    0.398, // 4: -8 dB
    0.316, // 5: -10 dB
    0.251, // 6: -12 dB
    0.200, // 7: -14 dB
    0.158, // 8: -16 dB
    0.126, // 9: -18 dB
    0.100, // 10: -20 dB
    0.079, // 11: -22 dB
    0.063, // 12: -24 dB
    0.050, // 13: -26 dB
    0.040, // 14: -28 dB
    0.0,   // 15: silent
];

/// Fixed reload values for noise rates 0, 1, 2.
const NOISE_PERIOD_TABLE: [u16; 3] = [0x10, 0x20, 0x40];

// ── PSG state ─────────────────────────────────────────────────────────────

/// SN76489 Programmable Sound Generator.
///
/// Contains all registers and internal counters needed to produce audio.
/// Call [`Psg::write`] to send a register byte and [`Psg::clock_tick`] each
/// PSG clock cycle (master / 16, ~223 kHz). Read the current output with
/// [`Psg::sample`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Psg {
    /// 10-bit period registers for tone channels 0-2.
    tone_period: [u16; 3],
    /// Current countdown counters for tone channels.
    tone_counter: [u16; 3],
    /// Current output polarity for tone channels (true = +1, false = -1).
    tone_polarity: [bool; 3],
    /// 4-bit attenuation per channel (0 = loud, 15 = silent). Index 3 is noise.
    volume: [u8; 4],
    /// 16-bit LFSR (noise shift register).
    noise_shift: u16,
    /// Noise mode: `false` = periodic, `true` = white noise.
    noise_mode: bool,
    /// Noise rate selector (0-3). Rate 3 uses tone channel 2's period.
    noise_rate: u8,
    /// Current countdown counter for the noise channel.
    noise_counter: u16,
    /// Current output polarity for the noise channel.
    noise_polarity: bool,
    /// Last latched channel (0-3, where 3 = noise).
    latch_channel: u8,
    /// Whether the latched register is volume (`true`) or tone/noise (`false`).
    latch_is_volume: bool,
    /// Master ticks until the next PSG clock, at the time of a snapshot. `None`
    /// in the running chip (the core keeps the clock itself) and in states
    /// saved before this was recorded.
    #[serde(default)]
    clock_due: Option<u64>,
}

impl Psg {
    /// Create a new PSG in its power-on state.
    ///
    /// All channels are silenced (volume = 15), the LFSR is seeded to 0x8000,
    /// all counters/periods are zeroed, and channel 1's volume is latched.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            tone_period: [0; 3],
            tone_counter: [0; 3],
            tone_polarity: [false; 3],
            volume: [15; 4],
            noise_shift: 0x8000,
            noise_mode: false,
            noise_rate: 0,
            noise_counter: 0,
            noise_polarity: false,
            latch_channel: 1,
            latch_is_volume: true,
            clock_due: None,
        }
    }

    /// This chip's registers with the running generators (counters, polarity,
    /// LFSR) of `sounding`, for a snapshot: the core's bus-side copy takes the
    /// writes and the other one makes the sound. `clock_due` is the time to
    /// that one's next clock.
    #[must_use]
    pub const fn with_generators_of(&self, sounding: &Self, clock_due: u64) -> Self {
        Self {
            tone_period: self.tone_period,
            volume: self.volume,
            noise_mode: self.noise_mode,
            noise_rate: self.noise_rate,
            latch_channel: self.latch_channel,
            latch_is_volume: self.latch_is_volume,
            tone_counter: sounding.tone_counter,
            tone_polarity: sounding.tone_polarity,
            noise_shift: sounding.noise_shift,
            noise_counter: sounding.noise_counter,
            noise_polarity: sounding.noise_polarity,
            clock_due: Some(clock_due),
        }
    }

    /// Takes the master ticks from the snapshot to the next PSG clock out of a
    /// restored chip.
    pub const fn take_clock_due(&mut self) -> Option<u64> {
        self.clock_due.take()
    }

    /// Write a register byte to the PSG.
    ///
    /// The SN76489 uses a latch/data protocol:
    ///
    /// - **Latch byte** (bit 7 set): selects a channel and register, writes
    ///   low-order data.
    /// - **Data byte** (bit 7 clear): writes high-order data to the previously
    ///   latched register.
    pub fn write(&mut self, val: u8) {
        if val & 0x80 != 0 {
            // Latch byte
            self.latch_channel = (val >> 5) & 0x03;
            self.latch_is_volume = val & 0x10 != 0;
            let data = val & 0x0F;

            if self.latch_is_volume {
                self.volume[self.latch_channel as usize] = data;
            } else if self.latch_channel == 3 {
                self.write_noise_control(data);
            } else {
                // Tone: write low 4 bits of period
                let ch = self.latch_channel as usize;
                self.tone_period[ch] = (self.tone_period[ch] & 0x3F0) | u16::from(data);
            }
        } else {
            // Data byte
            let data = val & 0x3F;

            if self.latch_is_volume {
                self.volume[self.latch_channel as usize] = data & 0x0F;
            } else if self.latch_channel == 3 {
                self.write_noise_control(data);
            } else {
                // Tone: write high 6 bits of period (bits 9-4)
                let ch = self.latch_channel as usize;
                self.tone_period[ch] = (self.tone_period[ch] & 0x00F) | (u16::from(data) << 4);
            }
        }
    }

    /// The period the noise counter reloads: a fixed rate, or tone channel 2's.
    const fn noise_period(&self) -> u16 {
        if self.noise_rate < 3 {
            NOISE_PERIOD_TABLE[self.noise_rate as usize]
        } else {
            effective_period(self.tone_period[2])
        }
    }

    /// Noise control register: rate and mode. Any write reseeds the LFSR, and
    /// rate 3 takes up tone channel 2's place in its period.
    const fn write_noise_control(&mut self, data: u8) {
        self.noise_rate = data & 0x03;
        self.noise_mode = data & 0x04 != 0;
        self.noise_shift = 0x8000;
        if self.noise_rate == 3 {
            self.noise_counter = self.tone_counter[2];
        }
    }

    /// Advance the PSG by one clock cycle.
    ///
    /// Should be called at the PSG clock rate (master / 240, ~223 kHz). Every
    /// generator toggles once per period; the LFSR shifts on the noise
    /// generator's rising edges only, so once per two periods.
    pub const fn clock_tick(&mut self) {
        let mut ch = 0;
        while ch < 3 {
            if self.tone_counter[ch] == 0 {
                self.tone_counter[ch] = effective_period(self.tone_period[ch]);
                self.tone_polarity[ch] = !self.tone_polarity[ch];
            }
            self.tone_counter[ch] -= 1;
            ch += 1;
        }

        if self.noise_counter == 0 {
            self.noise_counter = self.noise_period();
            self.noise_polarity = !self.noise_polarity;
            if self.noise_polarity {
                let feedback = if self.noise_mode {
                    // White noise: bit 0 XOR bit 3.
                    (self.noise_shift ^ (self.noise_shift >> 3)) & 1
                } else {
                    self.noise_shift & 1
                };
                self.noise_shift = (self.noise_shift >> 1) | (feedback << 15);
            }
        }
        self.noise_counter -= 1;
    }

    /// Return the current mixed audio sample.
    ///
    /// Each channel is either off (0) or at its volume, as on the chip, so the
    /// output is never negative and a silent PSG gives 0. A channel at full
    /// volume swings by 0.5, and all four together by 2.0; the output stage
    /// removes the DC. Being unipolar is what makes sample playback work: a
    /// tone too fast to hear leaves its volume register as the waveform.
    #[must_use]
    pub fn sample(&self) -> f32 {
        let mut output = 0.0_f32;
        for ch in 0..3 {
            if self.tone_polarity[ch] {
                output += VOLUME_TABLE[self.volume[ch] as usize];
            }
        }
        if self.noise_shift & 1 != 0 {
            output += VOLUME_TABLE[self.volume[3] as usize];
        }
        output / 2.0
    }
}

/// A tone period of 0 behaves as 1 on the Genesis's integrated PSG.
const fn effective_period(period: u16) -> u16 {
    if period == 0 { 1 } else { period }
}

impl Default for Psg {
    fn default() -> Self {
        Self::new()
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::*;
    use proptest::prelude::*;

    #[test]
    fn volume_table_endpoints() {
        assert!((VOLUME_TABLE[0] - 1.0).abs() < f32::EPSILON);
        assert!((VOLUME_TABLE[15] - 0.0).abs() < f32::EPSILON);
    }

    #[test]
    fn latch_byte_selects_channel() {
        let mut psg = Psg::new();

        // 0x80 = latch ch0 tone (channel bits = 00, type bit = 0)
        psg.write(0x80);
        assert_eq!(psg.latch_channel, 0);
        assert!(!psg.latch_is_volume);

        // 0xA0 = latch ch1 tone (channel bits = 01, type bit = 0)
        psg.write(0xA0);
        assert_eq!(psg.latch_channel, 1);
        assert!(!psg.latch_is_volume);

        // 0xC0 = latch ch2 tone
        psg.write(0xC0);
        assert_eq!(psg.latch_channel, 2);

        // 0xE0 = latch noise channel tone/noise register
        psg.write(0xE0);
        assert_eq!(psg.latch_channel, 3);
    }

    #[test]
    fn tone_period_write() {
        let mut psg = Psg::new();

        // Latch ch0 tone with low nibble = 0x05 -> bits 3-0 = 5
        psg.write(0x85); // 1_00_0_0101
        assert_eq!(psg.tone_period[0] & 0x00F, 5);

        // Data byte with high bits = 0x1A (binary 011010) -> bits 9-4
        psg.write(0x1A); // 0_011010
        // Period = (0x1A << 4) | 5 = (26 << 4) | 5 = 416 | 5 = 421
        assert_eq!(psg.tone_period[0], (0x1A << 4) | 5);
        assert_eq!(psg.tone_period[0], 421);
    }

    #[test]
    fn volume_write() {
        let mut psg = Psg::new();

        // Latch ch0 volume with value 7: 1_00_1_0111 = 0x97
        psg.write(0x97);
        assert_eq!(psg.volume[0], 7);

        // Latch ch1 volume with value 0 (max): 1_01_1_0000 = 0xB0
        psg.write(0xB0);
        assert_eq!(psg.volume[1], 0);
    }

    #[test]
    fn noise_lfsr_white() {
        let mut psg = Psg::new();

        // Set white noise, rate 0 (period = 0x10).
        // 0xE4 = 1_11_0_0100 => ch3, type=tone/noise, data = 0b0100 => rate=0, mode=white
        psg.write(0xE4);
        assert!(psg.noise_mode);
        assert_eq!(psg.noise_rate, 0);
        assert_eq!(psg.noise_shift, 0x8000);

        // Set noise volume to 0 (audible) so we can verify
        psg.write(0xF0); // 1_11_1_0000 => ch3 volume = 0

        // Collect LFSR state snapshots after falling edges.
        // We need to clock until counter expires and we get a falling edge.
        // Rate 0 -> period 0x10 = 16 ticks per half-cycle.
        // Clock enough to capture several LFSR shifts.
        // Each shift happens on a falling edge (polarity: true -> false),
        // which means we need 2 full half-cycles = 2 * 16 = 32 ticks for
        // the first falling edge, then 32 more for the second, etc.
        for _ in 0..256 {
            psg.clock_tick();
        }

        // The LFSR should have shifted from its initial 0x8000 state.
        assert_ne!(psg.noise_shift, 0x8000, "LFSR should have shifted");

        // White noise uses feedback = bit0 XOR bit3, so the sequence is
        // deterministic. Verify the LFSR didn't degenerate to 0.
        assert_ne!(psg.noise_shift, 0, "LFSR should not be zero");
    }

    /// Clocks between the first `edges` changes of `level`.
    fn change_intervals(psg: &mut Psg, edges: usize, level: impl Fn(&Psg) -> u16) -> Vec<u32> {
        let mut intervals = Vec::new();
        let mut last = level(psg);
        let mut since = 0;
        while intervals.len() < edges {
            psg.clock_tick();
            since += 1;
            let now = level(psg);
            if now != last {
                intervals.push(since);
                last = now;
                since = 0;
            }
        }
        // The first interval starts mid-period.
        intervals.split_off(1)
    }

    fn write_tone(psg: &mut Psg, ch: u8, period: u16) {
        psg.write(0x80 | (ch << 5) | (period & 0x0F) as u8);
        psg.write((period >> 4) as u8);
    }

    /// The pitch is clock / (2 * period) exactly: one extra clock per
    /// half-period would put high notes audibly flat (10% at period 10).
    #[test]
    fn tone_toggles_once_per_period() {
        for period in [1u16, 2, 10, 254, 1023] {
            let mut psg = Psg::new();
            write_tone(&mut psg, 0, period);
            let got = change_intervals(&mut psg, 6, |p| u16::from(p.tone_polarity[0]));
            assert_eq!(got, vec![u32::from(period); 5], "period {period}");
        }
    }

    #[test]
    fn period_zero_acts_as_one() {
        let mut psg = Psg::new();
        write_tone(&mut psg, 0, 0);
        let got = change_intervals(&mut psg, 6, |p| u16::from(p.tone_polarity[0]));
        assert_eq!(got, vec![1; 5]);
    }

    /// Datasheet: the noise shift rates are N/512, N/1024 and N/2048 of the
    /// input clock, i.e. every 32, 64 and 128 of these (N/16) clocks.
    #[test]
    fn noise_lfsr_shift_rates_match_the_datasheet() {
        for (rate, clocks) in [(0u8, 32u32), (1, 64), (2, 128)] {
            let mut psg = Psg::new();
            psg.write(0xE0 | rate); // periodic: every shift changes the LFSR
            let got = change_intervals(&mut psg, 6, |p| p.noise_shift);
            assert_eq!(got, vec![clocks; 5], "rate {rate}");
        }
        // Rate 3 follows tone channel 2.
        let mut psg = Psg::new();
        write_tone(&mut psg, 2, 50);
        psg.write(0xE3);
        let got = change_intervals(&mut psg, 6, |p| p.noise_shift);
        assert_eq!(got, vec![100; 5]);
    }

    /// Drivers play samples by writing volumes to a channel whose tone is far
    /// above hearing. A symmetric square wave would average to silence.
    #[test]
    fn inaudible_tone_plays_its_volume_register() {
        let average = |volume: u8| {
            let mut psg = Psg::new();
            write_tone(&mut psg, 0, 0);
            psg.write(0x90 | volume);
            (0..100)
                .map(|_| {
                    psg.clock_tick();
                    psg.sample()
                })
                .sum::<f32>()
                / 100.0
        };
        assert!((average(0) - 0.25).abs() < 1e-5);
        assert!((average(3) - 0.25 * VOLUME_TABLE[3]).abs() < 1e-5);
        assert!(average(15).abs() < f32::EPSILON);
    }

    proptest! {
        /// No sequence of writes and clocks leaves a generator stuck: each
        /// counter stays below the longest period and the output in range.
        #[test]
        fn counters_and_output_stay_in_range(ops in prop::collection::vec((any::<u8>(), 0u8..40), 1..200)) {
            let mut psg = Psg::new();
            for (byte, clocks) in ops {
                psg.write(byte);
                for _ in 0..clocks {
                    psg.clock_tick();
                    prop_assert!(psg.tone_counter.iter().all(|&c| c < 1024));
                    prop_assert!(psg.noise_counter < 1024);
                    prop_assert!((0.0..=2.0).contains(&psg.sample()));
                }
            }
        }
    }

    #[test]
    fn silent_on_init() {
        let psg = Psg::new();
        assert!(
            psg.sample().abs() < f32::EPSILON,
            "new PSG should output silence, got {}",
            psg.sample()
        );
    }
}
