//! The core emulator API surface.
//!
//! Provides the primary interface for controlling the Genesis emulator.
//! The [`GenesisCore`] struct is the main entry point for host applications.
//! Frontends drive it via [`Command`] and poll state via [`CoreQuery`].

use alloc::borrow::Cow;

use crate::bus;
pub use crate::cart_sram::CartSram;
use crate::cart_sram::SSF_SRAM_ENABLE_ADDR;
use crate::cpu::execute::Bus;
use crate::cpu::{self, Cpu};
use crate::eeprom::Eeprom;
use crate::io::ControllerPort;
use crate::math;
use crate::open_bus::OpenBus;
use crate::prelude::*;
use crate::psg;
use crate::rewind;
use crate::rom::{self, RomHeader};
use crate::save_state::{self, SaveStateError};
use crate::scheduler::{Region, Scheduler};
use crate::timing::{
    LINES_PER_FRAME_NTSC, MASTER_CLOCK_NTSC, MASTER_PER_CPU, MASTER_PER_Z80,
    MASTER_TICKS_PER_LINE_H40,
};
use crate::vdp::Vdp;
use crate::vdp_color::{NoScanlines, ScanlineSink};
use crate::ym2612;
use crate::ym2612_timer;
use crate::z80;
use crate::z80_arbiter::{self, Z80Arbiter};
use serde::{Deserialize, Serialize};

/// Genesis visible frame width in pixels — the H40 maximum/default.
///
/// This is the widest mode (H40 = 320px) and is used for the physical
/// framebuffer allocation and initial window sizing. The RUNTIME display width
/// can be narrower (H32 = 256px); query it via
/// [`CoreQuery::FramebufferDimensions`] / [`GenesisCore::framebuffer_dimensions`].
pub const FRAME_WIDTH: usize = 320;
/// Genesis visible frame height in pixels (NTSC / V28). Constant across H32/H40.
pub const FRAME_HEIGHT: usize = 224;
/// Maximum visible frame height in pixels (PAL V30, 240 lines).
///
/// The VDP framebuffer is always allocated at this height so a V28→V30 mode
/// switch never reallocates; the active slice is sized to the current mode.
pub const MAX_FRAME_HEIGHT: usize = 240;
/// Maximum physical frame height in pixels when interlace mode 2 (LSM=0b11)
/// is latched.
///
/// Both fields are woven into one framebuffer, doubling the vertical
/// resolution (320x480 in H40 / PAL V30). This is `MAX_FRAME_HEIGHT`
/// doubled and bounds the framebuffer allocation so a mid-stream LSM change
/// never overflows the buffer.
pub const MAX_FRAME_HEIGHT_INTERLACED: usize = MAX_FRAME_HEIGHT * 2;
/// Framebuffer byte count for RGBA8 format at the nominal 320x224 (H40 / V28).
///
/// The slice returned by [`GenesisCore::framebuffer_rgba`] can be narrower (H32 =
/// 256px width) or taller (PAL V30 = 240 lines) — do not assume a fixed length;
/// query it via [`CoreQuery::FramebufferDimensions`] /
/// [`GenesisCore::framebuffer_dimensions`].
pub const FRAME_RGBA_BYTES: usize = FRAME_WIDTH * FRAME_HEIGHT * 4;
/// Framebuffer allocation byte count for RGBA8 at the maximum size
/// (H40 width × interlaced V30 height, 320×480).
///
/// Large enough that neither an
/// H32↔H40 width change, a V28↔V30 height change, nor an interlace-mode-2
/// (LSM=0b11) weave that doubles the vertical resolution ever reallocates.
pub const FRAME_RGBA_BYTES_MAX: usize = FRAME_WIDTH * MAX_FRAME_HEIGHT_INTERLACED * 4;
/// NTSC frame rate in millihertz (59.92 Hz * 1000).
pub const FPS_MILLI: u32 = 59_920;
/// NTSC frame period in nanoseconds.
/// Derived from master clock: 53,693,175 Hz / (3420 dots × 262 lines) = 59.9227 Hz.
pub const FRAME_PERIOD_NS: u64 = 16_688_155;
/// PAL frame period in nanoseconds.
/// Derived from master clock: 53,203,424 Hz / (3420 dots × 313 lines) ≈ 49.7014 Hz.
pub const FRAME_PERIOD_NS_PAL: u64 = Region::Pal.frame_period_ns();

/// Scanlines per frame (NTSC): 224 active + 38 blanking = 262 total.
pub const SCANLINES_PER_FRAME: u16 = LINES_PER_FRAME_NTSC as u16;
/// Active (visible) scanlines (NTSC / V28). Re-exported from [`crate::timing`]
/// so the `crate::api::ACTIVE_SCANLINES` path callers use keeps resolving.
/// Region-aware code should query `Vdp::active_height()` (240 in PAL V30).
pub use crate::timing::ACTIVE_SCANLINES;
/// 68000 cycles from the start of one RAM refresh delay to the next (Genesis
/// Plus GX `M68K_BUS_REFRESH_PERIOD`).
const M68K_REFRESH_PERIOD: u64 = 126;
/// 68000 cycles each RAM refresh costs.
const M68K_REFRESH_DELAY: u32 = 2;
/// YM2612 audio clock period in master-clock ticks.
const YM_AUDIO_TICKS: u64 = ym2612_timer::SAMPLE_TICKS;
/// PSG audio clock period in master-clock ticks.
const PSG_AUDIO_TICKS: u64 = 240;
/// Model 1 VA0-VA2 style 3.39 kHz first-order low-pass, applied at YM native rate.
const YM_LPF_B0: f32 = 0.168_498_34;
const YM_LPF_B1: f32 = 0.168_498_34;
const YM_LPF_A1: f32 = -0.663_003_3;
/// Same 3.39 kHz first-order low-pass, but designed for PSG native rate.
const PSG_LPF_B0: f32 = 0.045_473_456;
const PSG_LPF_B1: f32 = 0.045_473_456;
const PSG_LPF_A1: f32 = -0.909_053_1;
const LEGACY_YM_CUTOFF_HZ: f32 = 14_000.0;
const DEFAULT_PSG_MIX: f32 = 0.22;
/// Output coupling: removes the DC of the PSG's unipolar channels and the
/// YM2612's DAC. The corner of the Genesis Plus GX resampler at 44.1 kHz.
const DC_BLOCK_HZ: f32 = 13.7;
const MAX_POST_DELAY_SAMPLES: usize = 4;

/// Genesis controller button (re-exported from io module).
pub use crate::io::Button;
pub use crate::io::PadType;

/// Post-mix analog/capture profile applied after raw YM2612/PSG synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioOutputProfile {
    /// Legacy genesoxide path: 14 kHz YM Butterworth, PSG unfiltered.
    Legacy,
    /// Model 1 VA0-VA2 style low-pass on both YM and PSG paths.
    Model1Va2,
}

/// Kind of post-mix EQ stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioEqKind {
    /// Low-shelf biquad.
    LowShelf,
    /// Peaking / bell biquad.
    Peaking,
    /// High-shelf biquad.
    HighShelf,
}

/// A single post-mix EQ stage shared by the live core and replay renderer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioEqStage {
    /// Filter topology.
    pub kind: AudioEqKind,
    /// Center/corner frequency in Hz.
    pub frequency_hz: f32,
    /// Positive boosts, negative cuts.
    pub gain_db: f32,
    /// Q for peaking filters, slope for shelf filters.
    pub q: f32,
}

impl AudioEqStage {
    /// Create a low-shelf EQ stage.
    #[must_use]
    pub const fn low_shelf(frequency_hz: f32, gain_db: f32) -> Self {
        Self {
            kind: AudioEqKind::LowShelf,
            frequency_hz,
            gain_db,
            q: 1.0,
        }
    }

    /// Create a peaking EQ stage.
    #[must_use]
    pub const fn peaking(frequency_hz: f32, q: f32, gain_db: f32) -> Self {
        Self {
            kind: AudioEqKind::Peaking,
            frequency_hz,
            gain_db,
            q,
        }
    }

    /// Create a high-shelf EQ stage.
    #[must_use]
    pub const fn high_shelf(frequency_hz: f32, gain_db: f32) -> Self {
        Self {
            kind: AudioEqKind::HighShelf,
            frequency_hz,
            gain_db,
            q: 1.0,
        }
    }
}

/// Shared audio output settings for the live core and timed replay renderer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioOutputConfig {
    /// Analog/output profile selection.
    pub profile: AudioOutputProfile,
    /// Post-mix master gain applied before final clamp.
    pub master_gain: f32,
    /// YM path gain applied after YM filtering, before final mix.
    pub ym_gain: f32,
    /// PSG path gain applied after PSG filtering and baseline PSG mix.
    pub psg_gain: f32,
    /// Per-YM-channel delayed side-memory amount applied before the YM sum.
    pub ym_channel_side_memory_amounts: [f32; 6],
    /// Per-YM-channel blend between raw side feed and side-change feed.
    /// `0.0` keeps the old sustained-side feed; `1.0` only feeds side changes.
    pub ym_channel_side_transient_mixes: [f32; 6],
    /// Per-YM-channel blend between raw delayed polarity and current-polarity side lift.
    /// `0.0` replays the delayed sample as-is; `1.0` keeps only its magnitude and follows
    /// the current side polarity.
    pub ym_channel_side_sign_align_mixes: [f32; 6],
    /// Per-YM-channel side-memory decay time in milliseconds at YM native rate.
    pub ym_channel_side_decay_ms: [f32; 6],
    /// Per-YM-channel delay applied to YM key-on/key-off writes.
    pub ym_channel_key_delay_ms: [f32; 6],
    /// Per-YM-channel pan-edge persistence impulse applied on YM pan changes.
    pub ym_channel_pan_edge_amounts: [f32; 6],
    /// Per-YM-channel pan-edge persistence decay time in milliseconds.
    pub ym_channel_pan_edge_decay_ms: [f32; 6],
    /// Stereo crossfeed amount after post-mix shaping, before master gain.
    pub stereo_crossfeed: f32,
    /// Mid channel gain after left/right shaping and crossfeed.
    pub mid_gain: f32,
    /// Side channel gain after left/right shaping and crossfeed.
    pub side_gain: f32,
    /// Optional post-mix high-pass stage in Hz.
    pub post_high_pass_hz: Option<f32>,
    /// Optional post-mix low-pass stage in Hz.
    pub post_low_pass_hz: Option<f32>,
    /// Optional first post-mix EQ stage.
    pub post_eq_1: Option<AudioEqStage>,
    /// Optional second post-mix EQ stage.
    pub post_eq_2: Option<AudioEqStage>,
    /// Optional third post-mix EQ stage.
    pub post_eq_3: Option<AudioEqStage>,
    /// Optional fourth post-mix EQ stage.
    pub post_eq_4: Option<AudioEqStage>,
    /// Optional fifth post-mix EQ stage.
    pub post_eq_5: Option<AudioEqStage>,
    /// Optional first post-mix EQ stage applied only to the side channel.
    pub post_side_eq_1: Option<AudioEqStage>,
    /// Optional second post-mix EQ stage applied only to the side channel.
    pub post_side_eq_2: Option<AudioEqStage>,
    /// Optional short post-mix FIR stage shared by both channels.
    pub post_fir_taps: Option<[f32; 5]>,
    /// Optional post-mix sample delay applied to the left channel.
    pub post_left_delay_samples: u8,
    /// Optional post-mix sample delay applied to the right channel.
    pub post_right_delay_samples: u8,
}

impl AudioOutputConfig {
    /// Creates an audio output config.
    #[must_use]
    pub const fn new(profile: AudioOutputProfile, master_gain: f32) -> Self {
        Self {
            profile,
            master_gain,
            ym_gain: 1.0,
            psg_gain: 1.0,
            ym_channel_side_memory_amounts: [0.0; 6],
            ym_channel_side_transient_mixes: [0.0; 6],
            ym_channel_side_sign_align_mixes: [0.0; 6],
            ym_channel_side_decay_ms: [0.0; 6],
            ym_channel_key_delay_ms: [0.0; 6],
            ym_channel_pan_edge_amounts: [0.0; 6],
            ym_channel_pan_edge_decay_ms: [0.0; 6],
            stereo_crossfeed: 0.0,
            mid_gain: 1.0,
            side_gain: 1.0,
            post_high_pass_hz: None,
            post_low_pass_hz: None,
            post_eq_1: None,
            post_eq_2: None,
            post_eq_3: None,
            post_eq_4: None,
            post_eq_5: None,
            post_side_eq_1: None,
            post_side_eq_2: None,
            post_fir_taps: None,
            post_left_delay_samples: 0,
            post_right_delay_samples: 0,
        }
    }

    /// Legacy YM-filtered / PSG-flat output profile.
    #[must_use]
    pub const fn legacy() -> Self {
        Self::new(AudioOutputProfile::Legacy, 1.0)
    }

    /// Model 1 VA0-VA2 style output profile.
    #[must_use]
    pub const fn model1_va2() -> Self {
        Self::new(AudioOutputProfile::Model1Va2, 1.0)
    }

    /// Returns this profile with a different post-mix gain.
    #[must_use]
    pub const fn with_gain(self, master_gain: f32) -> Self {
        Self {
            master_gain,
            ..self
        }
    }

    /// Returns this config with a different YM path gain.
    #[must_use]
    pub const fn with_ym_gain(self, ym_gain: f32) -> Self {
        Self { ym_gain, ..self }
    }

    /// Returns this config with a different PSG path gain.
    #[must_use]
    pub const fn with_psg_gain(self, psg_gain: f32) -> Self {
        Self { psg_gain, ..self }
    }

    /// Returns this config with per-channel YM delayed side-memory amounts.
    #[must_use]
    pub const fn with_ym_channel_side_memory_amounts(
        self,
        ym_channel_side_memory_amounts: [f32; 6],
    ) -> Self {
        Self {
            ym_channel_side_memory_amounts,
            ..self
        }
    }

    /// Returns this config with per-channel YM side-memory transient blends.
    #[must_use]
    pub const fn with_ym_channel_side_transient_mixes(
        self,
        ym_channel_side_transient_mixes: [f32; 6],
    ) -> Self {
        Self {
            ym_channel_side_transient_mixes,
            ..self
        }
    }

    /// Returns this config with per-channel YM side-memory sign-alignment blends.
    #[must_use]
    pub const fn with_ym_channel_side_sign_align_mixes(
        self,
        ym_channel_side_sign_align_mixes: [f32; 6],
    ) -> Self {
        Self {
            ym_channel_side_sign_align_mixes,
            ..self
        }
    }

    /// Returns this config with per-channel YM side-memory decay times.
    #[must_use]
    pub const fn with_ym_channel_side_decay_ms(self, ym_channel_side_decay_ms: [f32; 6]) -> Self {
        Self {
            ym_channel_side_decay_ms,
            ..self
        }
    }

    /// Returns this config with per-channel YM key-write delays in milliseconds.
    #[must_use]
    pub const fn with_ym_channel_key_delay_ms(self, ym_channel_key_delay_ms: [f32; 6]) -> Self {
        Self {
            ym_channel_key_delay_ms,
            ..self
        }
    }

    /// Returns this config with per-channel YM pan-edge persistence impulse amounts.
    #[must_use]
    pub const fn with_ym_channel_pan_edge_amounts(
        self,
        ym_channel_pan_edge_amounts: [f32; 6],
    ) -> Self {
        Self {
            ym_channel_pan_edge_amounts,
            ..self
        }
    }

    /// Returns this config with per-channel YM pan-edge persistence decay times.
    #[must_use]
    pub const fn with_ym_channel_pan_edge_decay_ms(
        self,
        ym_channel_pan_edge_decay_ms: [f32; 6],
    ) -> Self {
        Self {
            ym_channel_pan_edge_decay_ms,
            ..self
        }
    }

    /// Returns this config with a different stereo crossfeed amount.
    #[must_use]
    pub const fn with_stereo_crossfeed(self, stereo_crossfeed: f32) -> Self {
        Self {
            stereo_crossfeed,
            ..self
        }
    }

    /// Returns this config with a different mid gain.
    #[must_use]
    pub const fn with_mid_gain(self, mid_gain: f32) -> Self {
        Self { mid_gain, ..self }
    }

    /// Returns this config with a different side gain.
    #[must_use]
    pub const fn with_side_gain(self, side_gain: f32) -> Self {
        Self { side_gain, ..self }
    }

    /// Returns this config with an optional post-mix high-pass stage.
    #[must_use]
    pub const fn with_post_high_pass_hz(self, post_high_pass_hz: f32) -> Self {
        Self {
            post_high_pass_hz: Some(post_high_pass_hz),
            ..self
        }
    }

    /// Returns this config with an optional post-mix low-pass stage.
    #[must_use]
    pub const fn with_post_low_pass_hz(self, post_low_pass_hz: f32) -> Self {
        Self {
            post_low_pass_hz: Some(post_low_pass_hz),
            ..self
        }
    }

    /// Returns this config with a first post-mix EQ stage.
    #[must_use]
    pub const fn with_post_eq_1(self, post_eq_1: AudioEqStage) -> Self {
        Self {
            post_eq_1: Some(post_eq_1),
            ..self
        }
    }

    /// Returns this config with a second post-mix EQ stage.
    #[must_use]
    pub const fn with_post_eq_2(self, post_eq_2: AudioEqStage) -> Self {
        Self {
            post_eq_2: Some(post_eq_2),
            ..self
        }
    }

    /// Returns this config with a third post-mix EQ stage.
    #[must_use]
    pub const fn with_post_eq_3(self, post_eq_3: AudioEqStage) -> Self {
        Self {
            post_eq_3: Some(post_eq_3),
            ..self
        }
    }

    /// Returns this config with a fourth post-mix EQ stage.
    #[must_use]
    pub const fn with_post_eq_4(self, post_eq_4: AudioEqStage) -> Self {
        Self {
            post_eq_4: Some(post_eq_4),
            ..self
        }
    }

    /// Returns this config with a fifth post-mix EQ stage.
    #[must_use]
    pub const fn with_post_eq_5(self, post_eq_5: AudioEqStage) -> Self {
        Self {
            post_eq_5: Some(post_eq_5),
            ..self
        }
    }

    /// Returns this config with a first side-channel EQ stage.
    #[must_use]
    pub const fn with_post_side_eq_1(self, post_side_eq_1: AudioEqStage) -> Self {
        Self {
            post_side_eq_1: Some(post_side_eq_1),
            ..self
        }
    }

    /// Returns this config with a second side-channel EQ stage.
    #[must_use]
    pub const fn with_post_side_eq_2(self, post_side_eq_2: AudioEqStage) -> Self {
        Self {
            post_side_eq_2: Some(post_side_eq_2),
            ..self
        }
    }

    /// Returns this config with an optional short post-mix FIR stage.
    #[must_use]
    pub const fn with_post_fir_taps(self, post_fir_taps: [f32; 5]) -> Self {
        Self {
            post_fir_taps: Some(post_fir_taps),
            ..self
        }
    }

    /// Returns this config with a post-mix sample delay on the left channel.
    #[must_use]
    pub const fn with_post_left_delay_samples(self, post_left_delay_samples: u8) -> Self {
        Self {
            post_left_delay_samples,
            ..self
        }
    }

    /// Returns this config with a post-mix sample delay on the right channel.
    #[must_use]
    pub const fn with_post_right_delay_samples(self, post_right_delay_samples: u8) -> Self {
        Self {
            post_right_delay_samples,
            ..self
        }
    }

    /// Describes the concrete filter/mix path for a console of `region`.
    ///
    /// Every rate-dependent stage is derived from that region's master clock:
    /// the YM native rate (`master / 1008`) sets the Legacy YM cutoff and the
    /// side/pan decay factors, the Model 1 VA2 fixed low-pass coefficients
    /// (designed at the NTSC YM and PSG rates) are re-derived so the analog
    /// cutoff stays at 3.39 kHz, and the key-on delays are converted to master
    /// ticks at that clock. For NTSC this is exactly
    /// [`AudioOutputConfig::spec_for_rates`] at the NTSC YM rate.
    #[must_use]
    pub fn spec_for_region(self, region: Region, output_rate_hz: f32) -> AudioOutputSpec {
        let master_clock = region.master_clock();
        let mut spec = self.spec_for_rates(ym_native_rate_hz(master_clock), output_rate_hz);
        if master_clock == MASTER_CLOCK_NTSC {
            return spec;
        }
        // Fixed coefficients are tuned to NTSC rates; each native rate scales
        // with the master clock, so one ratio rescales both the YM and PSG ones.
        let rate_scale = MASTER_CLOCK_NTSC as f64 / master_clock as f64;
        if self.profile == AudioOutputProfile::Model1Va2 {
            spec.ym_filter = rescale_first_order_low_pass(spec.ym_filter, rate_scale);
            spec.psg_filter = rescale_first_order_low_pass(spec.psg_filter, rate_scale);
        }
        spec.ym_channel_key_delay_ticks = core::array::from_fn(|idx| {
            key_delay_ticks_at(self.ym_channel_key_delay_ms[idx], master_clock)
        });
        spec
    }

    /// Describes the concrete filter/mix path for this config.
    ///
    /// `ym_native_rate_hz` sets the rate-dependent YM stages. The Model 1 VA2
    /// fixed coefficients and the key-on delay ticks assume the NTSC master
    /// clock; use [`AudioOutputConfig::spec_for_region`] for a PAL console.
    #[must_use]
    pub fn spec_for_rates(self, ym_native_rate_hz: f32, output_rate_hz: f32) -> AudioOutputSpec {
        let mut spec = match self.profile {
            AudioOutputProfile::Legacy => AudioOutputSpec {
                ym_filter: biquad_low_pass_filter_spec(LEGACY_YM_CUTOFF_HZ, ym_native_rate_hz),
                psg_filter: AudioFilterSpec::Flat,
                psg_mix: DEFAULT_PSG_MIX,
                master_gain: self.master_gain,
                ym_gain: self.ym_gain,
                psg_gain: self.psg_gain,
                ym_channel_side_memory_amounts: self.ym_channel_side_memory_amounts,
                ym_channel_side_transient_mixes: self.ym_channel_side_transient_mixes,
                ym_channel_side_sign_align_mixes: self.ym_channel_side_sign_align_mixes,
                ym_channel_side_decay_factors: core::array::from_fn(|idx| {
                    side_memory_decay_factor(self.ym_channel_side_decay_ms[idx], ym_native_rate_hz)
                }),
                ym_channel_key_delay_ticks: core::array::from_fn(|idx| {
                    key_delay_ticks(self.ym_channel_key_delay_ms[idx])
                }),
                ym_channel_pan_edge_amounts: self.ym_channel_pan_edge_amounts,
                ym_channel_pan_edge_decay_factors: core::array::from_fn(|idx| {
                    pan_edge_decay_factor(self.ym_channel_pan_edge_decay_ms[idx], ym_native_rate_hz)
                }),
                stereo_crossfeed: self.stereo_crossfeed,
                mid_gain: self.mid_gain,
                side_gain: self.side_gain,
                post_high_pass: AudioFilterSpec::Flat,
                post_low_pass: AudioFilterSpec::Flat,
                post_eq_1: AudioFilterSpec::Flat,
                post_eq_2: AudioFilterSpec::Flat,
                post_eq_3: AudioFilterSpec::Flat,
                post_eq_4: AudioFilterSpec::Flat,
                post_eq_5: AudioFilterSpec::Flat,
                post_side_eq_1: AudioFilterSpec::Flat,
                post_side_eq_2: AudioFilterSpec::Flat,
                post_fir: AudioFilterSpec::Flat,
                post_left_delay_samples: self
                    .post_left_delay_samples
                    .min(MAX_POST_DELAY_SAMPLES as u8),
                post_right_delay_samples: self
                    .post_right_delay_samples
                    .min(MAX_POST_DELAY_SAMPLES as u8),
            },
            AudioOutputProfile::Model1Va2 => AudioOutputSpec {
                ym_filter: AudioFilterSpec::FirstOrder {
                    b0: YM_LPF_B0,
                    b1: YM_LPF_B1,
                    a1: YM_LPF_A1,
                },
                psg_filter: AudioFilterSpec::FirstOrder {
                    b0: PSG_LPF_B0,
                    b1: PSG_LPF_B1,
                    a1: PSG_LPF_A1,
                },
                psg_mix: DEFAULT_PSG_MIX,
                master_gain: self.master_gain,
                ym_gain: self.ym_gain,
                psg_gain: self.psg_gain,
                ym_channel_side_memory_amounts: self.ym_channel_side_memory_amounts,
                ym_channel_side_transient_mixes: self.ym_channel_side_transient_mixes,
                ym_channel_side_sign_align_mixes: self.ym_channel_side_sign_align_mixes,
                ym_channel_side_decay_factors: core::array::from_fn(|idx| {
                    side_memory_decay_factor(self.ym_channel_side_decay_ms[idx], ym_native_rate_hz)
                }),
                ym_channel_key_delay_ticks: core::array::from_fn(|idx| {
                    key_delay_ticks(self.ym_channel_key_delay_ms[idx])
                }),
                ym_channel_pan_edge_amounts: self.ym_channel_pan_edge_amounts,
                ym_channel_pan_edge_decay_factors: core::array::from_fn(|idx| {
                    pan_edge_decay_factor(self.ym_channel_pan_edge_decay_ms[idx], ym_native_rate_hz)
                }),
                stereo_crossfeed: self.stereo_crossfeed,
                mid_gain: self.mid_gain,
                side_gain: self.side_gain,
                post_high_pass: AudioFilterSpec::Flat,
                post_low_pass: AudioFilterSpec::Flat,
                post_eq_1: AudioFilterSpec::Flat,
                post_eq_2: AudioFilterSpec::Flat,
                post_eq_3: AudioFilterSpec::Flat,
                post_eq_4: AudioFilterSpec::Flat,
                post_eq_5: AudioFilterSpec::Flat,
                post_side_eq_1: AudioFilterSpec::Flat,
                post_side_eq_2: AudioFilterSpec::Flat,
                post_fir: AudioFilterSpec::Flat,
                post_left_delay_samples: self
                    .post_left_delay_samples
                    .min(MAX_POST_DELAY_SAMPLES as u8),
                post_right_delay_samples: self
                    .post_right_delay_samples
                    .min(MAX_POST_DELAY_SAMPLES as u8),
            },
        };
        if let Some(cutoff_hz) = self.post_high_pass_hz {
            spec.post_high_pass = first_order_high_pass_filter_spec(cutoff_hz, output_rate_hz);
        }
        if let Some(cutoff_hz) = self.post_low_pass_hz {
            spec.post_low_pass = first_order_low_pass_filter_spec(cutoff_hz, output_rate_hz);
        }
        if let Some(stage) = self.post_eq_1 {
            spec.post_eq_1 = biquad_eq_filter_spec(stage, output_rate_hz);
        }
        if let Some(stage) = self.post_eq_2 {
            spec.post_eq_2 = biquad_eq_filter_spec(stage, output_rate_hz);
        }
        if let Some(stage) = self.post_eq_3 {
            spec.post_eq_3 = biquad_eq_filter_spec(stage, output_rate_hz);
        }
        if let Some(stage) = self.post_eq_4 {
            spec.post_eq_4 = biquad_eq_filter_spec(stage, output_rate_hz);
        }
        if let Some(stage) = self.post_eq_5 {
            spec.post_eq_5 = biquad_eq_filter_spec(stage, output_rate_hz);
        }
        if let Some(stage) = self.post_side_eq_1 {
            spec.post_side_eq_1 = biquad_eq_filter_spec(stage, output_rate_hz);
        }
        if let Some(stage) = self.post_side_eq_2 {
            spec.post_side_eq_2 = biquad_eq_filter_spec(stage, output_rate_hz);
        }
        if let Some(taps) = self.post_fir_taps {
            spec.post_fir = AudioFilterSpec::Fir { taps };
        }
        spec
    }
}

impl AudioOutputConfig {
    /// GHZ-tuned colored output profile (opt-in, **not** the shipped default).
    ///
    /// This 5-stage EQ + crossfeed + side-EQ chain was historically the shipped
    /// default. It was fit against a single Green Hill Zone hardware FLAC that the
    /// fidelity log repeatedly shows is an unreliable oracle (loop-inconsistent,
    /// phase-incoherent), so it scoops sub-bass and darkens the top in a way the
    /// reference cannot justify. It is retained here as an explicitly selectable
    /// profile for anyone who wants that particular coloration.
    #[must_use]
    pub const fn ghz_colored() -> Self {
        Self::legacy()
            .with_gain(2.2)
            .with_ym_gain(1.1)
            .with_psg_gain(0.65)
            .with_post_high_pass_hz(DC_BLOCK_HZ)
            .with_ym_channel_side_memory_amounts([0.20, 0.0, 0.0, 0.60, 0.0, 0.0])
            .with_ym_channel_side_decay_ms([0.01, 0.0, 0.0, 0.02, 0.02, 0.0])
            .with_stereo_crossfeed(0.25)
            .with_side_gain(1.05)
            .with_post_low_pass_hz(12_000.0)
            .with_post_eq_1(AudioEqStage::low_shelf(110.0, -6.0))
            .with_post_eq_2(AudioEqStage::peaking(380.0, 0.65, 4.5))
            .with_post_eq_3(AudioEqStage::high_shelf(2_600.0, -2.8))
            .with_post_eq_4(AudioEqStage::peaking(190.0, 0.90, 3.2))
            .with_post_eq_5(AudioEqStage::peaking(560.0, 1.20, -2.4))
            .with_post_side_eq_1(AudioEqStage::peaking(450.0, 1.50, -4.0))
            .with_post_side_eq_2(AudioEqStage::peaking(2_600.0, 0.90, 0.0))
    }
}

impl Default for AudioOutputConfig {
    fn default() -> Self {
        // Flat, uncolored default: only the Legacy YM anti-alias low-pass, unity
        // EQ, no crossfeed, no side coloration. `master_gain` is set for headroom:
        // a *dense* music mix (5-6 FM voices + DAC drums) has a high crest factor,
        // and at the old 1.35 gain ~8% of its samples ran past full scale into the
        // soft limiter's compression region — audibly distorting dense music while
        // sparse SFX stayed clean. 1.10 keeps that dense mix's peaks essentially at
        // the knee (deep-overshoot fraction ~0.5%, harmonic-distortion proxy cut
        // ~6x) while preserving a healthy loud RMS (~0.43) and peak < 1.0. Sparse
        // and moderate content stays fully linear. `ghz_colored()` retains the old
        // coloration for anyone who wants it.
        Self::legacy()
            .with_gain(1.10)
            .with_post_high_pass_hz(DC_BLOCK_HZ)
    }
}

/// Public filter description shared with the timed replay harness.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioFilterSpec {
    /// No filtering beyond sample hold / averaging.
    Flat,
    /// First-order IIR low-pass: `y[n] = b0*x[n] + b1*x[n-1] - a1*y[n-1]`.
    FirstOrder { b0: f32, b1: f32, a1: f32 },
    /// Biquad IIR filter in normalized direct form I.
    Biquad {
        b0: f32,
        b1: f32,
        b2: f32,
        a1: f32,
        a2: f32,
    },
    /// Five-tap FIR for short capture/phase shaping.
    Fir { taps: [f32; 5] },
}

/// Concrete output path generated from [`AudioOutputConfig`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioOutputSpec {
    pub ym_filter: AudioFilterSpec,
    pub psg_filter: AudioFilterSpec,
    pub psg_mix: f32,
    pub master_gain: f32,
    pub ym_gain: f32,
    pub psg_gain: f32,
    pub ym_channel_side_memory_amounts: [f32; 6],
    pub ym_channel_side_transient_mixes: [f32; 6],
    pub ym_channel_side_sign_align_mixes: [f32; 6],
    pub ym_channel_side_decay_factors: [f32; 6],
    pub ym_channel_key_delay_ticks: [u64; 6],
    pub ym_channel_pan_edge_amounts: [f32; 6],
    pub ym_channel_pan_edge_decay_factors: [f32; 6],
    pub stereo_crossfeed: f32,
    pub mid_gain: f32,
    pub side_gain: f32,
    pub post_high_pass: AudioFilterSpec,
    pub post_low_pass: AudioFilterSpec,
    pub post_eq_1: AudioFilterSpec,
    pub post_eq_2: AudioFilterSpec,
    pub post_eq_3: AudioFilterSpec,
    pub post_eq_4: AudioFilterSpec,
    pub post_eq_5: AudioFilterSpec,
    pub post_side_eq_1: AudioFilterSpec,
    pub post_side_eq_2: AudioFilterSpec,
    pub post_fir: AudioFilterSpec,
    pub post_left_delay_samples: u8,
    pub post_right_delay_samples: u8,
}

fn first_order_low_pass_filter_spec(cutoff_hz: f32, sample_rate_hz: f32) -> AudioFilterSpec {
    let k = math::tan(core::f32::consts::PI * cutoff_hz / sample_rate_hz);
    let b0 = k / (1.0 + k);
    let b1 = b0;
    let a1 = (k - 1.0) / (k + 1.0);
    AudioFilterSpec::FirstOrder { b0, b1, a1 }
}

fn first_order_high_pass_filter_spec(cutoff_hz: f32, sample_rate_hz: f32) -> AudioFilterSpec {
    let k = math::tan(core::f32::consts::PI * cutoff_hz / sample_rate_hz);
    let b0 = 1.0 / (1.0 + k);
    let b1 = -b0;
    let a1 = (k - 1.0) / (k + 1.0);
    AudioFilterSpec::FirstOrder { b0, b1, a1 }
}

/// Smooth soft-clip / saturator applied as the final output-stage limiter.
///
/// The signal passes through unchanged (linear) below `KNEE`; above the knee the
/// excess is compressed with a `tanh` curve that is asymptotically bounded to
/// `(-1.0, 1.0)`. The slope is continuous at the knee (`tanh'(0) == 1`), so
/// transients round off gracefully instead of squaring off into the odd-harmonic
/// buzz a brickwall `clamp(-1.0, 1.0)` produces. Stays `f32` throughout.
fn soft_limit(x: f32) -> f32 {
    const KNEE: f32 = 0.8;
    const RANGE: f32 = 1.0 - KNEE;
    let magnitude = x.abs();
    if magnitude <= KNEE {
        x
    } else {
        let over = magnitude - KNEE;
        let compressed = KNEE + RANGE * math::tanh(over / RANGE);
        x.signum() * compressed
    }
}

fn apply_stereo_crossfeed(left: f32, right: f32, amount: f32) -> (f32, f32) {
    let amount = amount.clamp(0.0, 0.5);
    let keep = 1.0 - amount;
    (left * keep + right * amount, right * keep + left * amount)
}

fn encode_mid_side(left: f32, right: f32) -> (f32, f32) {
    ((left + right) * 0.5, (left - right) * 0.5)
}

fn decode_mid_side(mid: f32, side: f32) -> (f32, f32) {
    (mid + side, mid - side)
}

fn pan_edge_decay_factor(decay_ms: f32, ym_native_rate_hz: f32) -> f32 {
    if decay_ms <= 0.0 {
        return 0.0;
    }

    let decay_samples = (ym_native_rate_hz * decay_ms / 1000.0).max(1.0);
    math::exp(-1.0 / decay_samples)
}

fn side_memory_decay_factor(decay_ms: f32, ym_native_rate_hz: f32) -> f32 {
    if decay_ms <= 0.0 {
        return 0.0;
    }

    let decay_samples = (ym_native_rate_hz * decay_ms / 1000.0).max(1.0);
    math::exp(-1.0 / decay_samples)
}

fn side_memory_feed(side: f32, previous_side: f32, transient_mix: f32) -> f32 {
    let transient_mix = transient_mix.clamp(0.0, 1.0);
    let transient_side = side - previous_side;
    side * (1.0 - transient_mix) + transient_side * transient_mix
}

fn align_side_polarity(side: f32, delayed_side: f32, sign_align_mix: f32) -> f32 {
    let sign_align_mix = sign_align_mix.clamp(0.0, 1.0);
    let aligned_delayed_side = if side == 0.0 {
        0.0
    } else {
        side.signum() * delayed_side.abs()
    };
    delayed_side * (1.0 - sign_align_mix) + aligned_delayed_side * sign_align_mix
}

fn key_delay_ticks(delay_ms: f32) -> u64 {
    key_delay_ticks_at(delay_ms, MASTER_CLOCK_NTSC)
}

/// Converts a key-on delay in milliseconds to master ticks at `master_clock` Hz.
fn key_delay_ticks_at(delay_ms: f32, master_clock: u64) -> u64 {
    if delay_ms <= 0.0 {
        return 0;
    }

    math::round((delay_ms / 1000.0) * master_clock as f32) as u64
}

/// YM2612 native sample rate (one output per 1008 master ticks) for a console
/// running at `master_clock` Hz.
fn ym_native_rate_hz(master_clock: u64) -> f32 {
    master_clock as f32 / YM_AUDIO_TICKS as f32
}

/// Re-derives a bilinear first-order low-pass designed at sample rate `fs` for
/// the rate `fs / rate_scale`, keeping its analog cutoff frequency.
///
/// The bilinear design has `k = tan(pi * fc / fs)`, `b0 = b1 = k / (1 + k)` and
/// `a1 = (k - 1) / (k + 1)`, so `k = (1 + a1) / (1 - a1)` recovers the design and
/// `pi * fc / fs` scales by `rate_scale`. Any other filter shape is returned
/// unchanged.
fn rescale_first_order_low_pass(filter: AudioFilterSpec, rate_scale: f64) -> AudioFilterSpec {
    let AudioFilterSpec::FirstOrder { a1, .. } = filter else {
        return filter;
    };
    let a1 = f64::from(a1);
    let k = (1.0 + a1) / (1.0 - a1);
    let k = math::tan_f64(math::atan_f64(k) * rate_scale);
    let b0 = (k / (1.0 + k)) as f32;
    AudioFilterSpec::FirstOrder {
        b0,
        b1: b0,
        a1: ((k - 1.0) / (k + 1.0)) as f32,
    }
}

fn ym_pan_channel_from_addr(port: u8, addr: u8) -> Option<usize> {
    if !(0xB4..=0xB6).contains(&addr) || port > 1 {
        return None;
    }

    let channel = usize::from(addr & 0x03) + usize::from(port) * 3;
    (channel < 6).then_some(channel)
}

const fn ym_key_channel_from_write(port: u8, addr: u8, value: u8) -> Option<usize> {
    if port != 0 || addr != 0x28 {
        return None;
    }

    match value & 0x07 {
        0..=2 => Some((value & 0x07) as usize),
        4..=6 => Some(((value & 0x07) - 4 + 3) as usize),
        _ => None,
    }
}

fn insert_timed_write_sorted(queue: &mut Vec<TimedYm2612Write>, write: TimedYm2612Write) {
    let insert_at = queue.partition_point(|pending| pending.master_tick <= write.master_tick);
    queue.insert(insert_at, write);
}

fn maybe_delay_ym_key_write(
    queue: &mut Vec<TimedYm2612Write>,
    key_delay_ticks: [u64; 6],
    write: TimedYm2612Write,
) -> bool {
    let Some(channel) = ym_key_channel_from_write(write.port, write.addr, write.value) else {
        return false;
    };
    let delay_ticks = key_delay_ticks[channel];
    if delay_ticks == 0 {
        return false;
    }

    insert_timed_write_sorted(
        queue,
        TimedYm2612Write {
            master_tick: write.master_tick.saturating_add(delay_ticks),
            ..write
        },
    );
    true
}

fn trigger_ym_channel_pan_edge_persistence(
    side_memory: &[f32; 6],
    pan_edge_carry: &mut [f32; 6],
    pan_masks: &mut [u8; 6],
    amounts: [f32; 6],
    port: u8,
    addr: u8,
    value: u8,
) {
    let Some(channel) = ym_pan_channel_from_addr(port, addr) else {
        return;
    };

    let next_mask = value & 0xC0;
    if next_mask != 0xC0 {
        pan_edge_carry[channel] += side_memory[channel] * amounts[channel];
    }
    pan_masks[channel] = next_mask;
}

#[allow(clippy::too_many_arguments)]
fn mix_ym_channel_outputs_with_side_memory(
    channel_samples: [(f32, f32); 6],
    side_memory: &mut [f32; 6],
    amounts: [f32; 6],
    transient_mixes: [f32; 6],
    sign_align_mixes: [f32; 6],
    side_decay_factors: [f32; 6],
    previous_side: &mut [f32; 6],
    pan_edge_carry: &mut [f32; 6],
    pan_edge_decay_factors: [f32; 6],
) -> (f32, f32) {
    let mut left_sum = 0.0f32;
    let mut right_sum = 0.0f32;

    for (idx, &(left, right)) in channel_samples.iter().enumerate() {
        let (mid, side) = encode_mid_side(left, right);
        let persisted_side = side_memory[idx];
        let shaped_memory = align_side_polarity(side, persisted_side, sign_align_mixes[idx]);
        let shaped_side = side + shaped_memory * amounts[idx] + pan_edge_carry[idx];
        pan_edge_carry[idx] *= pan_edge_decay_factors[idx];
        side_memory[idx] = side_memory_feed(side, previous_side[idx], transient_mixes[idx])
            + persisted_side * side_decay_factors[idx];
        previous_side[idx] = side;
        let (shaped_left, shaped_right) = decode_mid_side(mid, shaped_side);
        left_sum += shaped_left;
        right_sum += shaped_right;
    }

    (left_sum, right_sum)
}

fn biquad_eq_filter_spec(stage: AudioEqStage, sample_rate_hz: f32) -> AudioFilterSpec {
    match stage.kind {
        AudioEqKind::LowShelf => {
            biquad_low_shelf_filter_spec(stage.frequency_hz, stage.gain_db, stage.q, sample_rate_hz)
        }
        AudioEqKind::Peaking => {
            biquad_peaking_filter_spec(stage.frequency_hz, stage.gain_db, stage.q, sample_rate_hz)
        }
        AudioEqKind::HighShelf => biquad_high_shelf_filter_spec(
            stage.frequency_hz,
            stage.gain_db,
            stage.q,
            sample_rate_hz,
        ),
    }
}

fn biquad_low_pass_filter_spec(cutoff_hz: f32, sample_rate_hz: f32) -> AudioFilterSpec {
    let omega = 2.0 * core::f32::consts::PI * cutoff_hz / sample_rate_hz;
    let alpha = math::sin(omega) * core::f32::consts::FRAC_1_SQRT_2;
    let cos_omega = math::cos(omega);
    let b0 = (1.0 - cos_omega) * 0.5;
    let b1 = 1.0 - cos_omega;
    let b2 = b0;
    let a0 = 1.0 + alpha;
    let a1 = -2.0 * cos_omega;
    let a2 = 1.0 - alpha;

    AudioFilterSpec::Biquad {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    }
}

fn biquad_peaking_filter_spec(
    frequency_hz: f32,
    gain_db: f32,
    q: f32,
    sample_rate_hz: f32,
) -> AudioFilterSpec {
    let frequency_hz = frequency_hz.clamp(10.0, sample_rate_hz * 0.5 - 10.0);
    let q = q.max(0.05);
    let a = math::powf(10.0, gain_db / 40.0);
    let omega = 2.0 * core::f32::consts::PI * frequency_hz / sample_rate_hz;
    let alpha = math::sin(omega) / (2.0 * q);
    let cos_omega = math::cos(omega);
    let b0 = 1.0 + alpha * a;
    let b1 = -2.0 * cos_omega;
    let b2 = 1.0 - alpha * a;
    let a0 = 1.0 + alpha / a;
    let a1 = -2.0 * cos_omega;
    let a2 = 1.0 - alpha / a;
    AudioFilterSpec::Biquad {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    }
}

fn biquad_low_shelf_filter_spec(
    frequency_hz: f32,
    gain_db: f32,
    slope: f32,
    sample_rate_hz: f32,
) -> AudioFilterSpec {
    let frequency_hz = frequency_hz.clamp(10.0, sample_rate_hz * 0.5 - 10.0);
    let slope = slope.max(0.05);
    let a = math::powf(10.0, gain_db / 40.0);
    let omega = 2.0 * core::f32::consts::PI * frequency_hz / sample_rate_hz;
    let sin_omega = math::sin(omega);
    let cos_omega = math::cos(omega);
    let alpha = sin_omega * math::sqrt((a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0) * 0.5;
    let two_sqrt_a_alpha = 2.0 * math::sqrt(a) * alpha;
    let b0 = a * ((a + 1.0) - (a - 1.0) * cos_omega + two_sqrt_a_alpha);
    let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_omega);
    let b2 = a * ((a + 1.0) - (a - 1.0) * cos_omega - two_sqrt_a_alpha);
    let a0 = (a + 1.0) + (a - 1.0) * cos_omega + two_sqrt_a_alpha;
    let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_omega);
    let a2 = (a + 1.0) + (a - 1.0) * cos_omega - two_sqrt_a_alpha;
    AudioFilterSpec::Biquad {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    }
}

fn biquad_high_shelf_filter_spec(
    frequency_hz: f32,
    gain_db: f32,
    slope: f32,
    sample_rate_hz: f32,
) -> AudioFilterSpec {
    let frequency_hz = frequency_hz.clamp(10.0, sample_rate_hz * 0.5 - 10.0);
    let slope = slope.max(0.05);
    let a = math::powf(10.0, gain_db / 40.0);
    let omega = 2.0 * core::f32::consts::PI * frequency_hz / sample_rate_hz;
    let sin_omega = math::sin(omega);
    let cos_omega = math::cos(omega);
    let alpha = sin_omega * math::sqrt((a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0) * 0.5;
    let two_sqrt_a_alpha = 2.0 * math::sqrt(a) * alpha;
    let b0 = a * ((a + 1.0) + (a - 1.0) * cos_omega + two_sqrt_a_alpha);
    let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_omega);
    let b2 = a * ((a + 1.0) + (a - 1.0) * cos_omega - two_sqrt_a_alpha);
    let a0 = (a + 1.0) - (a - 1.0) * cos_omega + two_sqrt_a_alpha;
    let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_omega);
    let a2 = (a + 1.0) - (a - 1.0) * cos_omega - two_sqrt_a_alpha;
    AudioFilterSpec::Biquad {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    }
}

/// Commands that frontends send to drive the emulator.
#[derive(Debug, Clone)]
pub enum Command {
    /// Load a ROM from raw bytes. The core owns the copy.
    LoadRom(Vec<u8>),
    /// Load a ROM the core borrows for good, such as a cartridge image mapped
    /// from flash on the ESP32-S3: it is read in place, never copied to the
    /// heap. Runs exactly like [`Command::LoadRom`] with the same bytes.
    LoadStaticRom(&'static [u8]),
    /// Hard reset (as if power cycled).
    PowerCycle,
    /// Soft reset (reset button).
    Reset,
    /// Execute one CPU instruction.
    StepCpu,
    /// Execute until end of current scanline.
    StepScanline,
    /// Execute one full frame.
    StepFrame,
    /// Set controller state from raw bitmask.
    SetControllerState { port: u8, buttons: u16 },
    /// Press a single button.
    PressButton { port: u8, button: Button },
    /// Release a single button.
    ReleaseButton { port: u8, button: Button },
    /// Select the physical pad type on a port (`true` = 6-button, `false` =
    /// 3-button).
    SetPadType { port: u8, six_button: bool },
    /// Override the console region (`None` = auto-detect from the ROM header).
    /// Applied immediately: the effective region and version register update to
    /// reflect the override (or fall back to the loaded header when cleared).
    SetRegionOverride(Option<Region>),
    /// Set emulation speed in permille (1000 = normal).
    SetSpeed(u16),
    /// Set audio output sample rate in Hz (e.g. 44100, 48000).
    SetAudioSampleRate(u32),
    /// Set post-mix analog/output profile and master gain.
    ///
    /// Boxed because `AudioOutputConfig` (filter coefficients for every stage)
    /// is far larger than every other variant; inline it would bloat every
    /// `Command` to ~350 bytes.
    SetAudioOutputConfig(Box<AudioOutputConfig>),
    /// Pause emulation.
    Pause,
    /// Resume emulation.
    Resume,
    /// Rewind emulation by the given number of frames (time-travel).
    Rewind { frames: u32 },
    /// Step exactly one frame backward (equivalent to `Rewind { frames: 1 }`).
    StepBack,
    /// Reconfigure the rewind timeline (history window, keyframe policy, enable).
    SetRewindConfig(rewind::RewindConfig),
    /// Keep (`true`, the default) or drop the RGBA framebuffer. Dropping it
    /// frees its 600 KB and skips the RGBA conversion; frames then reach the
    /// frontend only through [`GenesisCore::step_frame_to`]'s scanline sink,
    /// and [`GenesisCore::framebuffer_rgba`] is empty. For devices such as
    /// the ESP32-S3 that stream RGB565 lines to a display.
    SetRgbaFramebuffer(bool),
}

/// Queries for reading emulator state without mutation.
#[derive(Debug, Clone)]
pub enum CoreQuery {
    /// Overall emulator state.
    EmulatorState,
    /// CPU register values.
    Registers,
    /// Read memory at address for given length.
    Memory { addr: u32, len: u16 },
    /// VDP register values.
    VdpRegisters,
    /// Current FPS in millihertz.
    FpsMilli,
    /// Frame counter.
    FrameCounter,
    /// Rewind buffer status (frames available, memory used, window bounds).
    RewindStatus,
    /// Current framebuffer dimensions `(width, height)` in pixels. Width tracks
    /// the horizontal mode (320 in H40, 256 in H32); height is always 224.
    FramebufferDimensions,
}

/// Base address of the SSF2 (Sega) bank-register block. The odd bytes
/// 0xA130F3, F5, F7, F9, FB, FD, FF select the physical bank mapped into
/// windows 1..=7 of the 4MB cartridge window. (0xA130F1 is the SRAM-enable
/// register handled separately.)
const SSF2_BANK_BASE: u32 = 0x00A1_30F1;
/// Size of one SSF2 window / physical bank (512KB).
const SSF2_BANK_SIZE: usize = 0x8_0000;

/// Cartridge address mapper. Decides how a 68000 cartridge-window address
/// (0x000000–0x3FFFFF) maps onto the flat ROM backing store.
///
/// - `Flat`: plain 4MB-masked pass-through (all ROMs ≤4MB).
/// - `Ssf2`: the Sega/SSF2 >4MB banking scheme. The 4MB window is divided
///   into eight 512KB windows; window 0 is fixed to physical bank 0, windows
///   1..=7 are steered by the odd 0xA130F3..0xA130FF byte registers, letting an
///   up-to-8MB ROM be paged into 0x080000–0x3FFFFF.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Mapper {
    /// Flat 4MB-masked ROM (no banking).
    #[default]
    Flat,
    /// SSF2 (Sega) bank mapper; `banks[w]` is the physical bank in window `w`.
    Ssf2 {
        /// Physical 512KB bank selected for each of the 8 windows.
        banks: [u8; 8],
    },
}

impl Mapper {
    /// Default identity bank table for a freshly powered SSF2 cartridge.
    const SSF2_DEFAULT_BANKS: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

    /// Chooses a mapper for a ROM of the given length. ROMs larger than 4MB
    /// use the SSF2 banker; everything else stays flat.
    #[must_use]
    const fn for_rom(rom_len: usize) -> Self {
        if rom_len > 0x40_0000 {
            Self::Ssf2 {
                banks: Self::SSF2_DEFAULT_BANKS,
            }
        } else {
            Self::Flat
        }
    }

    /// Translates a 68000 cartridge-window address into a physical offset into
    /// the flat ROM backing store.
    #[must_use]
    const fn rom_offset(&self, addr: u32) -> usize {
        match self {
            Self::Flat => (addr & 0x3F_FFFF) as usize,
            Self::Ssf2 { banks } => {
                let window = ((addr >> 19) & 0x7) as usize;
                let bank = banks[window] as usize;
                bank * SSF2_BANK_SIZE + (addr & 0x7_FFFF) as usize
            }
        }
    }

    /// Handles a byte write to a bank-select register (0xA130F3..0xA130FF, odd
    /// addresses). Returns `true` if `addr` was a bank register (and was
    /// consumed), `false` otherwise. A no-op on a `Flat` mapper.
    const fn write_bank_register(&mut self, addr: u32, val: u8) -> bool {
        // Windows 1..=7 live at 0xA130F3, F5, F7, F9, FB, FD, FF.
        if addr <= SSF2_BANK_BASE || addr > SSF2_BANK_BASE + 14 || (addr & 1) == 0 {
            return false;
        }
        let window = ((addr - SSF2_BANK_BASE) / 2) as usize; // 1..=7
        if let Self::Ssf2 { banks } = self {
            banks[window] = val;
        }
        true
    }

    /// Restores default (power-on) bank assignments.
    const fn reset(&mut self) {
        if let Self::Ssf2 { banks } = self {
            *banks = Self::SSF2_DEFAULT_BANKS;
        }
    }
}

/// Reads a single ROM byte through the active mapper, matching the flat path's
/// out-of-range behavior (reads past the end of ROM return 0).
fn rom_read_byte(rom: &[u8], mapper: &Mapper, addr: u32) -> u8 {
    rom.get(mapper.rom_offset(addr)).copied().unwrap_or(0)
}

/// A complete, serializable snapshot of the deterministic emulation state.
///
/// This captures everything required to reproduce bit-identical subsequent
/// emulation: the CPU/VDP/scheduler/Z80 register state, the large RAM/VRAM
/// buffers, the sound-chip state, and the controller ports. It intentionally
/// EXCLUDES:
///
/// * `rom` / `rom_header` — immutable for the lifetime of a loaded cartridge,
///   so it lives only in the running core and is never touched by `restore`.
/// * the RGBA framebuffer — re-derived by rendering subsequent scanlines.
/// * the ~60 audio-DSP resampler/filter fields and debug trace buffers — these
///   do not affect CPU/VDP/frame determinism and are rebuilt on `restore`.
///
/// Used both for save states and for the time-travel rewind timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenesisCoreSnapshot {
    /// 68000 CPU register state.
    pub cpu: crate::cpu::CpuSnapshot,
    /// Full VDP state (minus framebuffer).
    pub vdp: crate::vdp::VdpSnapshot,
    /// Cycle scheduler counters.
    pub scheduler: crate::scheduler::SchedulerSnapshot,
    /// Z80 CPU register state.
    pub z80: z80::Z80Snapshot,
    /// 64KB work RAM (stored as bytes for native serde support).
    pub work_ram: Vec<u8>,
    /// 8KB Z80 RAM.
    pub z80_ram: Vec<u8>,
    /// Cartridge backup RAM (battery save) state.
    pub sram: CartSram,
    /// Serial EEPROM (I2C 24Cxx) save state. Defaults to absent for save states
    /// written before EEPROM support existed.
    #[serde(default)]
    pub eeprom: Eeprom,
    /// 68K ROM bank register.
    pub z80_bank: u32,
    /// 68K has requested the Z80 bus.
    pub z80_bus_requested: bool,
    /// Z80 in reset state.
    pub z80_reset: bool,
    /// Z80 reset transition pending.
    pub z80_reset_pending: bool,
    /// Master ticks still to wait, from the snapshot point, before an
    /// outstanding bus request is acknowledged.
    #[serde(default)]
    pub z80_busack_remaining: u64,
    /// Master ticks the Z80 has already run past the snapshot point (the tail
    /// of its last instruction).
    #[serde(default)]
    pub z80_tick_lead: u64,
    /// 68000 cycles owed to Z80 banked-window accesses.
    #[serde(default)]
    pub m68k_bus_stall: u64,
    /// 68000 cycle count at which its next bus refresh delay is due.
    #[serde(default)]
    pub m68k_refresh_at: u64,
    /// The 68000 owes one instruction before it may take an interrupt.
    #[serde(default)]
    pub irq_delay: bool,
    /// SN76489 PSG state.
    pub psg: psg::Psg,
    /// YM2612 FM synthesis state.
    pub ym2612: ym2612::Ym2612,
    /// Controller port 1.
    pub port1: ControllerPort,
    /// Controller port 2.
    pub port2: ControllerPort,
    /// Frame counter.
    pub frame_count: u64,
    /// Emulation speed in permille.
    pub speed_permille: u16,
    /// Whether emulation is paused.
    pub paused: bool,
    /// Cartridge address mapper (bank state). Defaults to `Flat` for old save
    /// states written before the mapper field existed.
    #[serde(default)]
    pub mapper: Mapper,
    /// Effective console region. Defaults to NTSC for save states written
    /// before region support.
    #[serde(default)]
    pub region: Region,
    /// Overseas (non-Japan) machine flag for the version register. Defaults to
    /// overseas (true) to match the legacy 0xA0 version byte.
    #[serde(default = "default_overseas")]
    pub overseas: bool,
    /// Configured region override (`None` = auto-detect from header).
    #[serde(default)]
    pub region_override: Option<Region>,
}

impl GenesisCoreSnapshot {
    /// Lengths of the buffers [`GenesisCore::restore`] copies into fixed-size
    /// arrays; [`save_state::check_shape`] checks them before a load.
    #[must_use]
    pub const fn shape(&self) -> save_state::Shape {
        save_state::Shape {
            work_ram: self.work_ram.len() as u64,
            z80_ram: self.z80_ram.len() as u64,
            vram: self.vdp.vram.len() as u64,
            cram: self.vdp.cram.len() as u64,
            vsram: self.vdp.vsram.len() as u64,
            vdp_registers: self.vdp.registers.len() as u64,
        }
    }
}

/// Serde default for the snapshot's `overseas` flag (legacy = overseas NTSC).
const fn default_overseas() -> bool {
    true
}

/// A YM2612 register write observed on the live machine timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedYm2612Write {
    /// Absolute NTSC master-clock tick when the write reached the YM bus.
    pub master_tick: u64,
    /// Frame index when the write occurred.
    pub frame: u64,
    /// Scanline within the frame when the write occurred.
    pub scanline: u16,
    /// YM2612 register bank: 0 for channels 1-3/global, 1 for channels 4-6, or
    /// [`Self::RESET_PORT`].
    pub port: u8,
    /// YM2612 register address latched for the write.
    pub addr: u8,
    /// Register value written on the data port.
    pub value: u8,
}

impl TimedYm2612Write {
    /// `port` value of an entry that resets the chip instead of writing it.
    pub const RESET_PORT: u8 = 0xFF;

    /// A chip reset: the 68000 drove the /RESET line the YM2612 shares with
    /// the Z80 (`0xA11200`).
    #[must_use]
    pub const fn reset(master_tick: u64, frame: u64, scanline: u16) -> Self {
        Self {
            master_tick,
            frame,
            scanline,
            port: Self::RESET_PORT,
            addr: 0,
            value: 0,
        }
    }

    /// Whether this entry is a chip [`reset`](Self::reset).
    #[must_use]
    pub const fn is_reset(&self) -> bool {
        self.port == Self::RESET_PORT
    }

    /// Replays this entry on `ym`.
    pub fn apply(&self, ym: &mut ym2612::Ym2612) {
        if self.is_reset() {
            ym.reset();
        } else {
            ym.write_address(self.port, self.addr);
            ym.write_data(self.value);
        }
    }
}

/// A PSG register write observed on the live machine timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedPsgWrite {
    /// Absolute NTSC master-clock tick when the write reached the PSG bus.
    pub master_tick: u64,
    /// Frame index when the write occurred.
    pub frame: u64,
    /// Scanline within the frame when the write occurred.
    pub scanline: u16,
    /// PSG data byte written.
    pub value: u8,
}

#[derive(Debug, Clone, Copy)]
struct FirstOrderLowPassFilter {
    b0: f32,
    b1: f32,
    a1: f32,
    prev_sample: f32,
    prev_output: f32,
}

impl FirstOrderLowPassFilter {
    const fn new(b0: f32, b1: f32, a1: f32) -> Self {
        Self {
            b0,
            b1,
            a1,
            prev_sample: 0.0,
            prev_output: 0.0,
        }
    }

    const fn reset(&mut self) {
        self.prev_sample = 0.0;
        self.prev_output = 0.0;
    }

    fn filter(&mut self, sample: f32) -> f32 {
        let output = self.b0 * sample + self.b1 * self.prev_sample - self.a1 * self.prev_output;
        self.prev_sample = sample;
        self.prev_output = output;
        output
    }

    const fn last_output(&self) -> f32 {
        self.prev_output
    }
}

#[derive(Debug, Clone, Copy)]
struct BiquadFilter {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    prev_sample_1: f32,
    prev_sample_2: f32,
    prev_output_1: f32,
    prev_output_2: f32,
}

impl BiquadFilter {
    const fn new(b0: f32, b1: f32, b2: f32, a1: f32, a2: f32) -> Self {
        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            prev_sample_1: 0.0,
            prev_sample_2: 0.0,
            prev_output_1: 0.0,
            prev_output_2: 0.0,
        }
    }

    const fn reset(&mut self) {
        self.prev_sample_1 = 0.0;
        self.prev_sample_2 = 0.0;
        self.prev_output_1 = 0.0;
        self.prev_output_2 = 0.0;
    }

    fn filter(&mut self, sample: f32) -> f32 {
        let output = self.b0 * sample + self.b1 * self.prev_sample_1 + self.b2 * self.prev_sample_2
            - self.a1 * self.prev_output_1
            - self.a2 * self.prev_output_2;
        self.prev_sample_2 = self.prev_sample_1;
        self.prev_sample_1 = sample;
        self.prev_output_2 = self.prev_output_1;
        self.prev_output_1 = output;
        output
    }

    const fn last_output(&self) -> f32 {
        self.prev_output_1
    }
}

#[derive(Debug, Clone, Copy)]
struct FirFilter {
    taps: [f32; 5],
    history: [f32; 5],
    last_output: f32,
}

impl FirFilter {
    const fn new(taps: [f32; 5]) -> Self {
        Self {
            taps,
            history: [0.0; 5],
            last_output: 0.0,
        }
    }

    const fn reset(&mut self) {
        self.history = [0.0; 5];
        self.last_output = 0.0;
    }

    fn filter(&mut self, sample: f32) -> f32 {
        self.history.copy_within(0..4, 1);
        self.history[0] = sample;
        let output = self
            .taps
            .iter()
            .zip(self.history.iter())
            .map(|(tap, sample)| tap * sample)
            .sum();
        self.last_output = output;
        output
    }

    const fn last_output(&self) -> f32 {
        self.last_output
    }
}

#[derive(Debug, Clone, Copy)]
struct SampleDelay {
    delay_samples: usize,
    history: [f32; MAX_POST_DELAY_SAMPLES],
    last_output: f32,
}

impl SampleDelay {
    const fn new(delay_samples: u8) -> Self {
        let delay_samples = if (delay_samples as usize) > MAX_POST_DELAY_SAMPLES {
            MAX_POST_DELAY_SAMPLES
        } else {
            delay_samples as usize
        };
        Self {
            delay_samples,
            history: [0.0; MAX_POST_DELAY_SAMPLES],
            last_output: 0.0,
        }
    }

    const fn reset(&mut self) {
        self.history = [0.0; MAX_POST_DELAY_SAMPLES];
        self.last_output = 0.0;
    }

    fn filter(&mut self, sample: f32) -> f32 {
        if self.delay_samples == 0 {
            self.last_output = sample;
            return sample;
        }

        let output = self.history[self.delay_samples - 1];
        if self.delay_samples > 1 {
            self.history.copy_within(0..self.delay_samples - 1, 1);
        }
        self.history[0] = sample;
        self.last_output = output;
        output
    }
}

#[derive(Debug, Clone, Copy)]
enum AudioFilterState {
    Flat { last_output: f32 },
    FirstOrder(FirstOrderLowPassFilter),
    Biquad(BiquadFilter),
    Fir(FirFilter),
}

impl AudioFilterState {
    const fn flat() -> Self {
        Self::Flat { last_output: 0.0 }
    }

    const fn from_spec(spec: AudioFilterSpec) -> Self {
        match spec {
            AudioFilterSpec::Flat => Self::flat(),
            AudioFilterSpec::FirstOrder { b0, b1, a1 } => {
                Self::FirstOrder(FirstOrderLowPassFilter::new(b0, b1, a1))
            }
            AudioFilterSpec::Biquad { b0, b1, b2, a1, a2 } => {
                Self::Biquad(BiquadFilter::new(b0, b1, b2, a1, a2))
            }
            AudioFilterSpec::Fir { taps } => Self::Fir(FirFilter::new(taps)),
        }
    }

    const fn reset(&mut self) {
        match self {
            Self::Flat { last_output } => *last_output = 0.0,
            Self::FirstOrder(filter) => filter.reset(),
            Self::Biquad(filter) => filter.reset(),
            Self::Fir(filter) => filter.reset(),
        }
    }

    fn filter(&mut self, sample: f32) -> f32 {
        match self {
            Self::Flat { last_output } => {
                *last_output = sample;
                sample
            }
            Self::FirstOrder(filter) => filter.filter(sample),
            Self::Biquad(filter) => filter.filter(sample),
            Self::Fir(filter) => filter.filter(sample),
        }
    }

    const fn last_output(&self) -> f32 {
        match self {
            Self::Flat { last_output } => *last_output,
            Self::FirstOrder(filter) => filter.last_output(),
            Self::Biquad(filter) => filter.last_output(),
            Self::Fir(filter) => filter.last_output(),
        }
    }
}

/// Allocates a zeroed `N`-byte array straight on the heap. `Box::new([0; N])`
/// builds it on the stack first, which overflows a small device task stack.
fn zeroed_box<const N: usize>() -> Box<[u8; N]> {
    vec![0u8; N]
        .into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| unreachable!("vec![0; N] has length N"))
}

/// Start-up options for [`GenesisCore::with_options`].
///
/// They cover the heap-heavy features a frontend may not want. Both can still
/// be changed later ([`Command::SetRgbaFramebuffer`],
/// [`Command::SetRewindConfig`]); a ROM load, power cycle or reset keeps
/// whatever is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreOptions {
    /// Keep the RGBA framebuffer ([`GenesisCore::framebuffer_rgba`], 600 KB).
    pub rgba_framebuffer: bool,
    /// Rewind timeline configuration.
    pub rewind: rewind::RewindConfig,
}

impl CoreOptions {
    /// The desktop: RGBA framebuffer and rewind on.
    #[must_use]
    pub fn desktop() -> Self {
        Self {
            rgba_framebuffer: true,
            rewind: rewind::RewindConfig {
                enabled: true,
                ..rewind::RewindConfig::default()
            },
        }
    }

    /// A device that streams scanlines ([`GenesisCore::step_frame_to`]) to
    /// its display: no RGBA framebuffer and no rewind (ADR 0017).
    #[must_use]
    pub fn device() -> Self {
        Self {
            rgba_framebuffer: false,
            rewind: rewind::RewindConfig {
                enabled: false,
                ..rewind::RewindConfig::default()
            },
        }
    }
}

impl Default for CoreOptions {
    /// RGBA framebuffer on; rewind on with `std` and off without it
    /// ([`rewind::RewindConfig::default`]).
    fn default() -> Self {
        Self {
            rgba_framebuffer: true,
            rewind: rewind::RewindConfig::default(),
        }
    }
}

/// The Genesis emulator core.
pub struct GenesisCore {
    /// Motorola 68000 CPU.
    cpu: Cpu,
    /// Video Display Processor.
    vdp: Vdp,
    /// Cycle scheduler.
    scheduler: Scheduler,
    /// Controller port 1.
    port1: ControllerPort,
    /// Controller port 2.
    port2: ControllerPort,
    /// Cartridge ROM data: an owned copy ([`Command::LoadRom`]) or a borrowed
    /// image ([`Command::LoadStaticRom`]). Read-only either way.
    rom: Cow<'static, [u8]>,
    /// CRC-32 of `rom`, computed at load. Save states record it so a state is
    /// only ever loaded into the game it was taken from.
    rom_crc: u32,
    /// Cartridge address mapper (flat or SSF2 >4MB banker).
    mapper: Mapper,
    /// Parsed ROM header (if loaded).
    rom_header: Option<RomHeader>,
    /// Cartridge backup RAM (battery save) state.
    sram: CartSram,
    /// Serial EEPROM (I2C 24Cxx) save state, if the cart uses one.
    eeprom: Eeprom,
    /// 64KB work RAM.
    work_ram: Box<[u8; 0x10000]>,
    /// Z80 CPU.
    z80: z80::Z80,
    /// 8KB Z80 RAM.
    z80_ram: Box<[u8; 0x2000]>,
    /// 68K ROM bank register (9 bits, shifted left 15).
    z80_bank: u32,
    /// 68000 ⇄ Z80 bus arbitration (BUSREQ/BUSACK and the Z80 /RESET line).
    z80_arbiter: Z80Arbiter,
    /// Master tick (on the `audio_master_tick` timeline) the Z80 has been run
    /// up to: its next instruction boundary. The Z80 is kept in lockstep with
    /// the 68000 by [`GenesisCore::sync_z80_to`].
    z80_tick: u64,
    /// 68000 cycles still owed to Z80 accesses of the 68000 bus through the
    /// banked window; charged before the 68000's next instruction.
    m68k_bus_stall: u64,
    /// 68000 cycle count at which its next bus refresh delay is due.
    m68k_refresh_at: u64,
    /// A VDP register write just raised the interrupt level: the 68000 executes
    /// one more instruction before taking it.
    irq_delay: bool,
    /// Master tick at which the last DMA holding the 68000 bus ends; the Z80's
    /// bank window waits for it.
    bus_dma_end_tick: u64,
    /// SN76489 PSG sound chip.
    psg: psg::Psg,
    /// YM2612 FM synthesis chip.
    ym2612: ym2612::Ym2612,
    /// Audio-path PSG state used for timed replay across scanlines.
    audio_psg: psg::Psg,
    /// Audio-path YM2612 state used for timed replay across scanlines.
    audio_ym2612: ym2612::Ym2612,
    /// Accumulated audio samples for the current frame (stereo interleaved f32).
    audio_buffer: Vec<f32>,
    /// Fractional audio sample accumulator for sub-scanline sample timing.
    audio_sample_phase: f64,
    /// Output audio sample rate in Hz (default 44100).
    audio_sample_rate: f64,
    /// YM2612 native sample phase accumulator for proper FM clocking.
    ym_sample_phase: f64,
    /// PSG native sample phase accumulator for proper PSG clocking.
    psg_sample_phase: f64,
    /// Post-mix analog/output settings shared with the timed replay harness.
    audio_output_config: AudioOutputConfig,
    /// YM output filters at the YM native rate.
    ym_filter_left: AudioFilterState,
    ym_filter_right: AudioFilterState,
    /// PSG output filter at the PSG native rate.
    psg_filter: AudioFilterState,
    /// Optional post-mix high-pass stage for left channel.
    post_high_pass_left: AudioFilterState,
    /// Optional post-mix high-pass stage for right channel.
    post_high_pass_right: AudioFilterState,
    /// Optional post-mix low-pass stage for left channel.
    post_low_pass_left: AudioFilterState,
    /// Optional post-mix low-pass stage for right channel.
    post_low_pass_right: AudioFilterState,
    /// Optional first post-mix EQ stage for left channel.
    post_eq_1_left: AudioFilterState,
    /// Optional first post-mix EQ stage for right channel.
    post_eq_1_right: AudioFilterState,
    /// Optional second post-mix EQ stage for left channel.
    post_eq_2_left: AudioFilterState,
    /// Optional second post-mix EQ stage for right channel.
    post_eq_2_right: AudioFilterState,
    /// Optional third post-mix EQ stage for left channel.
    post_eq_3_left: AudioFilterState,
    /// Optional third post-mix EQ stage for right channel.
    post_eq_3_right: AudioFilterState,
    /// Optional fourth post-mix EQ stage for left channel.
    post_eq_4_left: AudioFilterState,
    /// Optional fourth post-mix EQ stage for right channel.
    post_eq_4_right: AudioFilterState,
    /// Optional fifth post-mix EQ stage for left channel.
    post_eq_5_left: AudioFilterState,
    /// Optional fifth post-mix EQ stage for right channel.
    post_eq_5_right: AudioFilterState,
    /// Optional first side-only EQ stage in mid/side space.
    post_side_eq_1: AudioFilterState,
    /// Optional second side-only EQ stage in mid/side space.
    post_side_eq_2: AudioFilterState,
    /// Optional short post-mix FIR stage for left channel.
    post_fir_left: AudioFilterState,
    /// Optional short post-mix FIR stage for right channel.
    post_fir_right: AudioFilterState,
    /// Optional post-mix sample delay for the left channel.
    post_delay_left: SampleDelay,
    /// Optional post-mix sample delay for the right channel.
    post_delay_right: SampleDelay,
    /// PSG mono mix contribution relative to YM.
    audio_psg_mix: f32,
    /// YM path gain applied after YM filtering, before final mix.
    audio_ym_gain: f32,
    /// PSG path gain applied after PSG filtering and baseline PSG mix.
    audio_psg_gain: f32,
    /// Per-YM-channel delayed side-memory amount applied before YM summing.
    audio_ym_channel_side_memory_amounts: [f32; 6],
    /// Per-YM-channel blend between sustained-side and transient-side memory feed.
    audio_ym_channel_side_transient_mixes: [f32; 6],
    /// Per-YM-channel blend between delayed polarity replay and current-polarity side lift.
    audio_ym_channel_side_sign_align_mixes: [f32; 6],
    /// Per-YM-channel side-memory decay coefficient at YM native rate.
    audio_ym_channel_side_decay_factors: [f32; 6],
    /// Per-YM-channel delay applied to YM key writes on the audio path.
    audio_ym_channel_key_delay_ticks: [u64; 6],
    /// Per-YM-channel pan-edge persistence impulse.
    audio_ym_channel_pan_edge_amounts: [f32; 6],
    /// Per-YM-channel pan-edge persistence decay coefficient at YM native rate.
    audio_ym_channel_pan_edge_decay_factors: [f32; 6],
    /// Stereo crossfeed amount after post-mix shaping, before master gain.
    audio_stereo_crossfeed: f32,
    /// Mid gain after crossfeed.
    audio_mid_gain: f32,
    /// Side gain after crossfeed.
    audio_side_gain: f32,
    /// Post-mix master gain before clamping.
    audio_master_gain: f32,
    /// Global wall-clock tick that audio has been synthesized through.
    audio_master_tick: u64,
    /// Total output samples emitted since the audio pipeline was reset.
    audio_output_sample_count: u64,
    /// Next output-sample boundary in master-clock ticks.
    next_audio_output_tick: u64,
    /// Next YM2612 native sample tick in master-clock ticks.
    next_ym_tick: u64,
    /// Next PSG native sample tick in master-clock ticks.
    next_psg_tick: u64,
    /// Partial YM accumulation for the current output-sample window.
    ym_window_left_acc: f64,
    ym_window_right_acc: f64,
    ym_window_count: u32,
    ym_channel_side_memory: [f32; 6],
    ym_channel_previous_side: [f32; 6],
    ym_channel_pan_edge_carry: [f32; 6],
    ym_channel_pan_masks: [u8; 6],
    audio_pending_ym_key_writes: Vec<TimedYm2612Write>,
    /// Partial PSG accumulation for the current output-sample window.
    psg_window_acc: f64,
    psg_window_count: u32,
    /// Debug: trace 68K writes to Z80 sound command byte (RAM[$1FFF]).
    z80_cmd_trace: Vec<(u64, u8)>,
    /// Debug: count 68K writes to Z80 driver area (RAM[0x0000-0x00FF]).
    z80_driver_write_count: u32,
    /// Debug: last frame a 68K write touched the Z80 driver area.
    z80_driver_last_write_frame: u64,
    /// YM2612 writes with absolute master-clock timestamps: the current
    /// frame's (the audio renderer replays them line by line), or every write
    /// since the last clear while [`Self::set_audio_trace_capture`] is on.
    ym2612_timed_write_trace: Vec<TimedYm2612Write>,
    /// PSG writes with absolute master-clock timestamps; kept like
    /// `ym2612_timed_write_trace`.
    psg_timed_write_trace: Vec<TimedPsgWrite>,
    /// Keep the timed write traces across frames instead of clearing them at
    /// each frame start. Off by default so the traces stay one frame long and
    /// a long session neither grows memory nor reallocates.
    audio_trace_capture: bool,
    /// Frame counter.
    frame_count: u64,
    /// Emulation speed in permille.
    speed_permille: u16,
    /// Whether emulation is paused.
    paused: bool,
    /// Time-travel rewind buffer (anchor + delta compressed timeline).
    rewind: rewind::RewindBuffer,
    /// Effective console region (NTSC/PAL). Derived from the ROM header at load
    /// time unless overridden via [`Command::SetRegionOverride`].
    region: Region,
    /// True when the machine reports as an overseas (non-Japan) unit in the
    /// 0xA10001 version register. PAL machines are always overseas.
    overseas: bool,
    /// Region override from configuration. When `Some`, it wins over the ROM
    /// header's region field.
    region_override: Option<Region>,
}

impl GenesisCore {
    fn output_tick_for_sample(&self, sample_index: u64) -> u64 {
        let rate = math::round_f64(self.audio_sample_rate).max(1.0) as u64;
        // Convert an output-sample index to an absolute master-clock tick using
        // the region's master clock. A PAL frame (313 lines × 3420 ticks at the
        // slower PAL clock) then yields ~50 Hz worth of samples with no drift.
        ((u128::from(sample_index) * u128::from(self.region.master_clock()) + u128::from(rate / 2))
            / u128::from(rate)) as u64
    }

    fn rebuild_audio_output_pipeline(&mut self) {
        // REG-3: every rate-dependent stage follows the console's own master
        // clock, so a PAL console keeps the same analog cutoffs as NTSC.
        let spec = self
            .audio_output_config
            .spec_for_region(self.region, self.audio_sample_rate as f32);
        self.ym_filter_left = AudioFilterState::from_spec(spec.ym_filter);
        self.ym_filter_right = AudioFilterState::from_spec(spec.ym_filter);
        self.psg_filter = AudioFilterState::from_spec(spec.psg_filter);
        self.post_high_pass_left = AudioFilterState::from_spec(spec.post_high_pass);
        self.post_high_pass_right = AudioFilterState::from_spec(spec.post_high_pass);
        self.post_low_pass_left = AudioFilterState::from_spec(spec.post_low_pass);
        self.post_low_pass_right = AudioFilterState::from_spec(spec.post_low_pass);
        self.post_eq_1_left = AudioFilterState::from_spec(spec.post_eq_1);
        self.post_eq_1_right = AudioFilterState::from_spec(spec.post_eq_1);
        self.post_eq_2_left = AudioFilterState::from_spec(spec.post_eq_2);
        self.post_eq_2_right = AudioFilterState::from_spec(spec.post_eq_2);
        self.post_eq_3_left = AudioFilterState::from_spec(spec.post_eq_3);
        self.post_eq_3_right = AudioFilterState::from_spec(spec.post_eq_3);
        self.post_eq_4_left = AudioFilterState::from_spec(spec.post_eq_4);
        self.post_eq_4_right = AudioFilterState::from_spec(spec.post_eq_4);
        self.post_eq_5_left = AudioFilterState::from_spec(spec.post_eq_5);
        self.post_eq_5_right = AudioFilterState::from_spec(spec.post_eq_5);
        self.post_side_eq_1 = AudioFilterState::from_spec(spec.post_side_eq_1);
        self.post_side_eq_2 = AudioFilterState::from_spec(spec.post_side_eq_2);
        self.post_fir_left = AudioFilterState::from_spec(spec.post_fir);
        self.post_fir_right = AudioFilterState::from_spec(spec.post_fir);
        self.post_delay_left = SampleDelay::new(spec.post_left_delay_samples);
        self.post_delay_right = SampleDelay::new(spec.post_right_delay_samples);
        self.audio_psg_mix = spec.psg_mix;
        self.audio_ym_gain = spec.ym_gain;
        self.audio_psg_gain = spec.psg_gain;
        self.audio_ym_channel_side_memory_amounts = spec.ym_channel_side_memory_amounts;
        self.audio_ym_channel_side_transient_mixes = spec.ym_channel_side_transient_mixes;
        self.audio_ym_channel_side_sign_align_mixes = spec.ym_channel_side_sign_align_mixes;
        self.audio_ym_channel_side_decay_factors = spec.ym_channel_side_decay_factors;
        self.audio_ym_channel_key_delay_ticks = spec.ym_channel_key_delay_ticks;
        self.audio_ym_channel_pan_edge_amounts = spec.ym_channel_pan_edge_amounts;
        self.audio_ym_channel_pan_edge_decay_factors = spec.ym_channel_pan_edge_decay_factors;
        self.audio_stereo_crossfeed = spec.stereo_crossfeed;
        self.audio_mid_gain = spec.mid_gain;
        self.audio_side_gain = spec.side_gain;
        self.audio_master_gain = spec.master_gain;
    }

    /// Brings the bus-side sound chips' generators up to date with the copies
    /// making sound, so that rebuilding the audio pipeline from the former does
    /// not cut the notes in progress.
    fn adopt_sounding_generators(&mut self) {
        self.ym2612.copy_generators_from(&self.audio_ym2612);
        self.psg = self.sounding_psg();
    }

    /// The bus-side PSG's registers with the sounding copy's generators.
    const fn sounding_psg(&self) -> psg::Psg {
        self.psg.with_generators_of(
            &self.audio_psg,
            self.next_psg_tick.saturating_sub(self.audio_master_tick),
        )
    }

    fn reset_audio_resampler_state(&mut self) {
        // The master timeline restarts at 0 below; carry the Z80's position
        // and any pending BUSACK across so arbitration timing is unaffected.
        let z80_lead = self.z80_tick.saturating_sub(self.audio_master_tick);
        let busack_remaining = self.z80_arbiter.busack_remaining(self.audio_master_tick);
        self.z80_tick = z80_lead;
        self.z80_arbiter.rebase_busack(0, busack_remaining);
        // Same for the YM2612's sample clock and busy window, which software
        // can observe through the timer flags.
        self.ym2612.run_timers_to(self.audio_master_tick);
        self.ym2612.rebase(self.audio_master_tick, 0);
        self.audio_buffer.clear();
        self.audio_sample_phase = 0.0;
        self.ym_sample_phase = 0.0;
        self.psg_sample_phase = 0.0;
        self.rebuild_audio_output_pipeline();
        self.ym_filter_left.reset();
        self.ym_filter_right.reset();
        self.psg_filter.reset();
        self.post_high_pass_left.reset();
        self.post_high_pass_right.reset();
        self.post_low_pass_left.reset();
        self.post_low_pass_right.reset();
        self.post_eq_1_left.reset();
        self.post_eq_1_right.reset();
        self.post_eq_2_left.reset();
        self.post_eq_2_right.reset();
        self.post_eq_3_left.reset();
        self.post_eq_3_right.reset();
        self.post_eq_4_left.reset();
        self.post_eq_4_right.reset();
        self.post_eq_5_left.reset();
        self.post_eq_5_right.reset();
        self.post_side_eq_1.reset();
        self.post_side_eq_2.reset();
        self.post_fir_left.reset();
        self.post_fir_right.reset();
        self.post_delay_left.reset();
        self.post_delay_right.reset();
        self.audio_master_tick = 0;
        self.bus_dma_end_tick = 0;
        self.audio_output_sample_count = 0;
        self.next_audio_output_tick = self.output_tick_for_sample(1);
        self.next_ym_tick = self.ym2612.next_sample();
        self.next_psg_tick = self.psg.take_clock_due().unwrap_or(PSG_AUDIO_TICKS);
        self.audio_ym2612 = self.ym2612.clone();
        self.audio_psg = self.psg.clone();
        self.ym_window_left_acc = 0.0;
        self.ym_window_right_acc = 0.0;
        self.ym_window_count = 0;
        self.ym_channel_side_memory = [0.0; 6];
        self.ym_channel_previous_side = [0.0; 6];
        self.ym_channel_pan_edge_carry = [0.0; 6];
        self.ym_channel_pan_masks = [0xC0; 6];
        self.audio_pending_ym_key_writes.clear();
        self.psg_window_acc = 0.0;
        self.psg_window_count = 0;
    }

    /// Creates a new Genesis core with no ROM loaded.
    #[must_use]
    pub fn new() -> Self {
        Self::with_options(CoreOptions::default())
    }

    /// Creates a core with the given start-up options. With
    /// [`CoreOptions::device`] the 600 KB RGBA framebuffer is never allocated,
    /// so the start-up heap peak stays within an ESP32-S3's internal SRAM.
    #[must_use]
    pub fn with_options(options: CoreOptions) -> Self {
        let mut core = Self {
            cpu: Cpu::new(),
            vdp: Vdp::with_rgba_output(options.rgba_framebuffer),
            scheduler: Scheduler::new(),
            port1: ControllerPort::new(),
            port2: ControllerPort::new(),
            rom: Cow::Borrowed(&[]),
            rom_crc: 0,
            mapper: Mapper::Flat,
            rom_header: None,
            sram: CartSram::empty(),
            eeprom: Eeprom::empty(),
            work_ram: zeroed_box(),
            z80: z80::Z80::new(),
            z80_ram: zeroed_box(),
            z80_bank: 0,
            z80_arbiter: Z80Arbiter::power_on(), // Z80 starts in reset
            z80_tick: 0,
            m68k_bus_stall: 0,
            m68k_refresh_at: 0,
            irq_delay: false,
            bus_dma_end_tick: 0,
            z80_cmd_trace: Vec::new(),
            z80_driver_write_count: 0,
            z80_driver_last_write_frame: 0,
            ym2612_timed_write_trace: Vec::new(),
            psg_timed_write_trace: Vec::new(),
            audio_trace_capture: false,
            psg: psg::Psg::new(),
            ym2612: ym2612::Ym2612::new(),
            audio_psg: psg::Psg::new(),
            audio_ym2612: ym2612::Ym2612::new(),
            audio_buffer: Vec::with_capacity(1600),
            audio_sample_phase: 0.0,
            audio_sample_rate: 44100.0,
            ym_sample_phase: 0.0,
            psg_sample_phase: 0.0,
            audio_output_config: AudioOutputConfig::default(),
            ym_filter_left: AudioFilterState::flat(),
            ym_filter_right: AudioFilterState::flat(),
            psg_filter: AudioFilterState::flat(),
            post_high_pass_left: AudioFilterState::flat(),
            post_high_pass_right: AudioFilterState::flat(),
            post_low_pass_left: AudioFilterState::flat(),
            post_low_pass_right: AudioFilterState::flat(),
            post_eq_1_left: AudioFilterState::flat(),
            post_eq_1_right: AudioFilterState::flat(),
            post_eq_2_left: AudioFilterState::flat(),
            post_eq_2_right: AudioFilterState::flat(),
            post_eq_3_left: AudioFilterState::flat(),
            post_eq_3_right: AudioFilterState::flat(),
            post_eq_4_left: AudioFilterState::flat(),
            post_eq_4_right: AudioFilterState::flat(),
            post_eq_5_left: AudioFilterState::flat(),
            post_eq_5_right: AudioFilterState::flat(),
            post_side_eq_1: AudioFilterState::flat(),
            post_side_eq_2: AudioFilterState::flat(),
            post_fir_left: AudioFilterState::flat(),
            post_fir_right: AudioFilterState::flat(),
            post_delay_left: SampleDelay::new(0),
            post_delay_right: SampleDelay::new(0),
            audio_psg_mix: DEFAULT_PSG_MIX,
            audio_ym_gain: 1.0,
            audio_psg_gain: 1.0,
            audio_ym_channel_side_memory_amounts: [0.0; 6],
            audio_ym_channel_side_transient_mixes: [0.0; 6],
            audio_ym_channel_side_sign_align_mixes: [0.0; 6],
            audio_ym_channel_side_decay_factors: [0.0; 6],
            audio_ym_channel_key_delay_ticks: [0; 6],
            audio_ym_channel_pan_edge_amounts: [0.0; 6],
            audio_ym_channel_pan_edge_decay_factors: [0.0; 6],
            audio_stereo_crossfeed: 0.0,
            audio_mid_gain: 1.0,
            audio_side_gain: 1.0,
            audio_master_gain: 1.0,
            audio_master_tick: 0,
            audio_output_sample_count: 0,
            next_audio_output_tick: 0,
            next_ym_tick: YM_AUDIO_TICKS,
            next_psg_tick: PSG_AUDIO_TICKS,
            ym_window_left_acc: 0.0,
            ym_window_right_acc: 0.0,
            ym_window_count: 0,
            ym_channel_side_memory: [0.0; 6],
            ym_channel_previous_side: [0.0; 6],
            ym_channel_pan_edge_carry: [0.0; 6],
            ym_channel_pan_masks: [0xC0; 6],
            audio_pending_ym_key_writes: Vec::new(),
            psg_window_acc: 0.0,
            psg_window_count: 0,
            frame_count: 0,
            speed_permille: 1000,
            paused: false,
            rewind: rewind::RewindBuffer::new(options.rewind),
            region: Region::Ntsc,
            overseas: true,
            region_override: None,
        };
        core.reset_audio_resampler_state();
        core
    }

    /// Executes a command.
    pub fn execute(&mut self, cmd: Command) {
        match cmd {
            Command::LoadRom(data) => self.load_rom(Cow::Owned(data)),
            Command::LoadStaticRom(data) => self.load_rom(Cow::Borrowed(data)),
            Command::PowerCycle => self.power_cycle(),
            Command::Reset => self.reset(),
            Command::StepCpu => self.step_cpu(),
            Command::StepScanline => self.step_scanline(),
            Command::StepFrame => self.step_frame(),
            Command::SetControllerState { port, buttons } => {
                self.controller_port_mut(port).set_buttons(buttons);
            }
            Command::PressButton { port, button } => {
                self.controller_port_mut(port).press(button);
            }
            Command::ReleaseButton { port, button } => {
                self.controller_port_mut(port).release(button);
            }
            Command::SetPadType { port, six_button } => {
                let pad_type = if six_button {
                    PadType::SixButton
                } else {
                    PadType::ThreeButton
                };
                self.controller_port_mut(port).set_pad_type(pad_type);
            }
            Command::SetRegionOverride(region) => {
                self.region_override = region;
                self.apply_region();
            }
            Command::SetSpeed(s) => self.speed_permille = s,
            Command::SetAudioSampleRate(rate) => {
                self.audio_sample_rate = f64::from(rate);
                self.adopt_sounding_generators();
                self.reset_audio_resampler_state();
            }
            Command::SetAudioOutputConfig(config) => {
                self.audio_output_config = *config;
                self.adopt_sounding_generators();
                self.reset_audio_resampler_state();
            }
            Command::Pause => self.paused = true,
            Command::Resume => self.paused = false,
            Command::Rewind { frames } => self.rewind_frames(frames),
            Command::StepBack => self.rewind_frames(1),
            Command::SetRewindConfig(cfg) => self.rewind.set_config(cfg),
            Command::SetRgbaFramebuffer(on) => self.vdp.set_rgba_output(on),
        }
    }

    /// Rewinds by `frames`, reconstructing the older state, restoring it, and
    /// truncating the abandoned forward history so subsequent stepping records
    /// over it.
    fn rewind_frames(&mut self, frames: u32) {
        let target = self.frame_count.saturating_sub(u64::from(frames));
        if let Some(snap) = self.rewind.reconstruct(target) {
            self.restore(&snap);
            self.rewind.truncate_after(target);
        }
    }

    /// Returns a reference to the RGBA framebuffer.
    ///
    /// The slice is the native display width for the current mode: 320x224 in
    /// H40, 256x224 in H32 (packed with a row stride equal to the active width).
    /// Frontends should query [`GenesisCore::framebuffer_dimensions`] to learn
    /// the current dimensions rather than assuming a fixed width.
    ///
    /// Empty while [`Command::SetRgbaFramebuffer`] has the framebuffer off.
    #[must_use]
    pub fn framebuffer_rgba(&self) -> &[u8] {
        self.vdp.framebuffer()
    }

    /// Returns the current framebuffer dimensions `(width, height)` in pixels.
    ///
    /// Width follows the VDP horizontal mode (320 in H40, 256 in H32); height
    /// follows the region/vertical mode (224 in V28, 240 in PAL V30). Answers
    /// [`CoreQuery::FramebufferDimensions`].
    #[must_use]
    pub fn framebuffer_dimensions(&self) -> (u32, u32) {
        (
            u32::from(self.vdp.display_width()),
            self.vdp.framebuffer_height() as u32,
        )
    }

    /// Returns the frame counter.
    #[must_use]
    pub const fn frame_count(&self) -> u64 {
        self.frame_count
    }

    /// Returns the current NTSC master-clock tick count.
    #[must_use]
    pub const fn master_ticks(&self) -> u64 {
        self.scheduler.master_ticks()
    }

    /// Returns the wall-clock tick that audio has been synthesized through.
    #[must_use]
    pub const fn audio_master_ticks(&self) -> u64 {
        self.audio_master_tick
    }

    /// Returns the total number of output samples emitted by the audio pipeline.
    #[must_use]
    pub const fn audio_output_sample_count(&self) -> u64 {
        self.audio_output_sample_count
    }

    /// Returns the current post-mix output profile/gain settings.
    #[must_use]
    pub const fn audio_output_config(&self) -> AudioOutputConfig {
        self.audio_output_config
    }

    /// Returns the parsed ROM header, if a ROM is loaded.
    #[must_use]
    pub const fn rom_header(&self) -> Option<&RomHeader> {
        self.rom_header.as_ref()
    }

    /// Returns whether emulation is paused.
    #[must_use]
    pub const fn paused(&self) -> bool {
        self.paused
    }

    /// Returns the cartridge SRAM (battery save) contents. Empty for a
    /// header-less cart until the game enables or writes its SRAM window.
    #[must_use]
    pub fn sram(&self) -> &[u8] {
        &self.sram.data
    }

    /// Returns true if the loaded ROM declares battery-backed SRAM.
    #[must_use]
    pub const fn has_battery_sram(&self) -> bool {
        self.sram.has_battery
    }

    /// Returns true if the SRAM should be persisted to disk (battery-backed,
    /// or a header-less buffer that has actually been written).
    #[must_use]
    pub const fn sram_worth_saving(&self) -> bool {
        self.sram.worth_saving()
    }

    /// Returns true if SRAM has been written since the last `clear_sram_dirty`.
    #[must_use]
    pub const fn sram_is_dirty(&self) -> bool {
        self.sram.dirty
    }

    /// Clears the SRAM dirty flag (call after flushing the save to disk).
    pub const fn clear_sram_dirty(&mut self) {
        self.sram.dirty = false;
    }

    /// Loads persisted SRAM bytes into the cartridge backup RAM.
    ///
    /// Copies up to the allocated SRAM length; extra bytes are ignored and a
    /// short buffer leaves the remaining bytes zeroed. Does not mark the SRAM
    /// dirty (the on-disk copy is already current).
    pub fn load_sram(&mut self, bytes: &[u8]) {
        self.sram.load(bytes);
    }

    /// Returns the serial-EEPROM contents (empty when the cart has no EEPROM).
    #[must_use]
    pub fn eeprom_data(&self) -> &[u8] {
        self.eeprom.data()
    }

    /// Returns true if the loaded ROM uses a serial EEPROM.
    #[must_use]
    pub const fn has_eeprom(&self) -> bool {
        self.eeprom.is_present()
    }

    /// Returns true if the EEPROM should be persisted to disk.
    #[must_use]
    pub const fn eeprom_worth_saving(&self) -> bool {
        self.eeprom.worth_saving()
    }

    /// Returns true if the EEPROM has been written since the last clear.
    #[must_use]
    pub const fn eeprom_is_dirty(&self) -> bool {
        self.eeprom.is_dirty()
    }

    /// Clears the EEPROM dirty flag (call after flushing the save to disk).
    pub const fn clear_eeprom_dirty(&mut self) {
        self.eeprom.clear_dirty();
    }

    /// Loads persisted EEPROM bytes into the cartridge. Does not mark dirty.
    pub fn load_eeprom(&mut self, bytes: &[u8]) {
        self.eeprom.load(bytes);
    }

    /// Returns the CPU program counter (debug).
    #[must_use]
    pub const fn cpu_pc(&self) -> u32 {
        self.cpu.pc
    }

    /// Returns the CPU supervisor stack pointer (debug).
    #[must_use]
    pub const fn cpu_ssp(&self) -> u32 {
        self.cpu.ssp
    }

    /// Returns true if the 68K CPU is stopped (STOP instruction).
    #[must_use]
    pub const fn cpu_stopped(&self) -> bool {
        self.cpu.stopped
    }

    /// Returns true if the 68K CPU is halted (double bus fault).
    #[must_use]
    pub const fn cpu_halted(&self) -> bool {
        self.cpu.halted
    }

    /// Returns the 68K status register value (debug).
    #[must_use]
    pub const fn cpu_sr(&self) -> u16 {
        self.cpu.sr.0
    }

    /// Returns the 68K interrupt priority mask (0-7, from SR bits 8-10).
    #[must_use]
    pub const fn cpu_interrupt_mask(&self) -> u8 {
        self.cpu.sr.interrupt_mask()
    }

    /// Returns VDP register value (debug).
    #[must_use]
    pub const fn vdp_register(&self, reg: u8) -> u8 {
        self.vdp.read_register(reg as usize)
    }

    /// Z80 debug accessors.
    #[must_use]
    pub const fn z80_pc(&self) -> u16 {
        self.z80.pc
    }
    #[must_use]
    pub const fn z80_cycles(&self) -> u64 {
        self.z80.cycles
    }
    #[must_use]
    pub const fn z80_bus_requested(&self) -> bool {
        self.z80_arbiter.bus_requested()
    }
    #[must_use]
    pub const fn z80_in_reset(&self) -> bool {
        self.z80_arbiter.in_reset()
    }
    /// The 68000 currently holds the Z80 bus (BUSACK asserted at the Z80's
    /// current position).
    #[must_use]
    pub const fn z80_bus_granted(&self) -> bool {
        self.z80_arbiter.bus_granted(self.z80_tick)
    }

    /// Returns a YM2612 diagnostic snapshot for debugging.
    #[must_use]
    pub fn ym2612_diagnostic(&self) -> ym2612::Ym2612Diag {
        self.ym2612.diagnostic()
    }

    /// Returns the total number of YM2612 register writes.
    #[must_use]
    pub const fn ym2612_write_count(&self) -> u32 {
        self.ym2612.write_count()
    }

    /// Returns the first N captured YM2612 register writes.
    #[must_use]
    pub fn ym2612_write_trace(&self) -> &[(u8, u8, u8)] {
        self.ym2612.write_trace()
    }

    /// Keeps the timed YM2612 / PSG write traces across frames (`true`) or
    /// trims them to the current frame at each frame start (`false`, the
    /// default). Turn capture on, clear both traces, run some frames, then
    /// read [`Self::ym2612_timed_write_trace`] to record a session's writes.
    pub const fn set_audio_trace_capture(&mut self, capture: bool) {
        self.audio_trace_capture = capture;
    }

    /// Returns timed YM2612 writes captured from the live bus: the last
    /// frame's, or everything since the last clear with capture on (see
    /// [`Self::set_audio_trace_capture`]).
    #[must_use]
    pub fn ym2612_timed_write_trace(&self) -> &[TimedYm2612Write] {
        &self.ym2612_timed_write_trace
    }

    /// Clears the timed YM2612 write trace.
    pub fn clear_ym2612_timed_write_trace(&mut self) {
        self.ym2612_timed_write_trace.clear();
    }

    /// Returns timed PSG writes captured from the live bus.
    #[must_use]
    pub fn psg_timed_write_trace(&self) -> &[TimedPsgWrite] {
        &self.psg_timed_write_trace
    }

    /// Clears the timed PSG write trace.
    pub fn clear_psg_timed_write_trace(&mut self) {
        self.psg_timed_write_trace.clear();
    }

    /// Returns a VDP snapshot for debugging.
    #[must_use]
    pub fn vdp_snapshot(&self) -> crate::vdp::VdpSnapshot {
        self.vdp.snapshot()
    }

    /// Returns a Z80 snapshot for save states and debugging.
    #[must_use]
    pub const fn z80_snapshot(&self) -> z80::Z80Snapshot {
        self.z80.snapshot()
    }

    /// Captures a complete snapshot of the deterministic emulation state.
    ///
    /// The result excludes the immutable ROM, the RGBA framebuffer, and the
    /// audio-DSP/debug scratch state (see [`GenesisCoreSnapshot`]).
    #[must_use]
    pub fn snapshot(&self) -> GenesisCoreSnapshot {
        // Registers and timers from the chip on the bus, notes in progress from
        // the one making sound, on a timeline that starts at the snapshot.
        let mut ym2612 = self.ym2612.clone();
        ym2612.run_timers_to(self.audio_master_tick);
        ym2612.rebase(self.audio_master_tick, 0);
        ym2612.copy_generators_from(&self.audio_ym2612);
        GenesisCoreSnapshot {
            cpu: self.cpu.snapshot(),
            vdp: self.vdp.snapshot(),
            scheduler: self.scheduler.snapshot(),
            z80: self.z80.snapshot(),
            work_ram: self.work_ram.to_vec(),
            z80_ram: self.z80_ram.to_vec(),
            sram: self.sram.clone(),
            eeprom: self.eeprom.clone(),
            z80_bank: self.z80_bank,
            z80_bus_requested: self.z80_arbiter.bus_requested(),
            z80_reset: self.z80_arbiter.in_reset(),
            z80_reset_pending: self.z80_arbiter.reset_release_pending(),
            z80_busack_remaining: self.z80_arbiter.busack_remaining(self.audio_master_tick),
            z80_tick_lead: self.z80_tick.saturating_sub(self.audio_master_tick),
            m68k_bus_stall: self.m68k_bus_stall,
            m68k_refresh_at: self.m68k_refresh_at,
            irq_delay: self.irq_delay,
            psg: self.sounding_psg(),
            ym2612,
            port1: self.port1.clone(),
            port2: self.port2.clone(),
            frame_count: self.frame_count,
            speed_permille: self.speed_permille,
            paused: self.paused,
            mapper: self.mapper.clone(),
            region: self.region,
            overseas: self.overseas,
            region_override: self.region_override,
        }
    }

    /// Restores the deterministic emulation state from a snapshot.
    ///
    /// The immutable ROM and header are left untouched. The RGBA framebuffer is
    /// re-derived by subsequent rendering. The audio-DSP resampler/filter state
    /// is rebuilt so the core is left internally consistent for audio output.
    ///
    /// # Panics
    ///
    /// If a buffer in `snap` has the wrong length, i.e. `snap.shape()` fails
    /// [`save_state::check_shape`]. Snapshots from [`snapshot`](Self::snapshot)
    /// always pass; [`load_state`](Self::load_state) checks untrusted ones
    /// before calling this.
    pub fn restore(&mut self, snap: &GenesisCoreSnapshot) {
        self.cpu.restore(&snap.cpu);
        self.vdp.restore(&snap.vdp);
        self.scheduler.restore(&snap.scheduler);
        self.z80.restore(&snap.z80);
        self.work_ram.copy_from_slice(&snap.work_ram);
        self.z80_ram.copy_from_slice(&snap.z80_ram);
        self.sram = snap.sram.clone();
        self.eeprom = snap.eeprom.clone();
        self.z80_bank = snap.z80_bank;
        self.z80_arbiter = Z80Arbiter::from_parts(
            snap.z80_bus_requested,
            snap.z80_reset,
            0,
            snap.z80_reset_pending,
        );
        self.m68k_bus_stall = snap.m68k_bus_stall;
        self.m68k_refresh_at = snap.m68k_refresh_at;
        self.irq_delay = snap.irq_delay;
        self.psg = snap.psg.clone();
        // The snapshot's timeline starts at 0; `reset_audio_resampler_state`
        // below moves the running one there.
        self.ym2612 = snap.ym2612.clone();
        self.ym2612.rebase(0, self.audio_master_tick);
        self.port1 = snap.port1.clone();
        self.port2 = snap.port2.clone();
        self.frame_count = snap.frame_count;
        self.speed_permille = snap.speed_permille;
        self.paused = snap.paused;
        self.mapper = snap.mapper.clone();
        self.region = snap.region;
        self.overseas = snap.overseas;
        self.region_override = snap.region_override;
        // Keep the VDP's region field consistent with the restored region so
        // its V-counter wrap and active-height derivation match.
        self.vdp.set_region(self.region);
        // Rebuild the audio resampler/filter pipeline so the (excluded) DSP
        // scratch state is consistent with the restored chip state.
        self.reset_audio_resampler_state();
        // Re-anchor the Z80's position and any in-flight BUSACK latency on the
        // (now restarted) master timeline.
        self.z80_tick = self.audio_master_tick + snap.z80_tick_lead;
        self.z80_arbiter
            .rebase_busack(self.audio_master_tick, snap.z80_busack_remaining);
    }

    /// Serializes the deterministic emulation state to a save-state file.
    ///
    /// The file is a versioned container (see [`save_state`]) holding the
    /// [`snapshot`](Self::snapshot) and the CRC-32 of the loaded ROM, so it can
    /// only be loaded back into the same game.
    ///
    /// # Errors
    ///
    /// [`SaveStateError::NoRom`] if no ROM is loaded;
    /// [`SaveStateError::Encode`] if the snapshot does not encode.
    pub fn save_state(&self) -> Result<Vec<u8>, SaveStateError> {
        if self.rom.is_empty() {
            return Err(SaveStateError::NoRom);
        }
        save_state::encode(&self.snapshot(), self.rom_crc)
    }

    /// Loads a save-state file written by [`save_state`](Self::save_state),
    /// by this build or an earlier one: files of every format from
    /// [`save_state::MIN_FORMAT_VERSION`] on are upgraded as they load.
    ///
    /// All-or-nothing: the file is fully checked and decoded before any state
    /// changes, so on error the running game is untouched. On success the
    /// emulation continues from the saved point and the rewind history, which
    /// belongs to the abandoned timeline, starts afresh. The framebuffer keeps
    /// its old contents until the next frame renders.
    ///
    /// # Errors
    ///
    /// [`SaveStateError::NoRom`] if no ROM is loaded,
    /// [`SaveStateError::Format`] if the file is not a valid state for this
    /// ROM, [`SaveStateError::Decode`] if its payload does not decode.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), SaveStateError> {
        if self.rom.is_empty() {
            return Err(SaveStateError::NoRom);
        }
        let snap: GenesisCoreSnapshot = save_state::decode(bytes, self.rom_crc)?;
        save_state::check_shape(snap.shape())?;
        self.restore(&snap);
        self.rewind = rewind::RewindBuffer::new(self.rewind.config.clone());
        Ok(())
    }

    /// CRC-32 of the loaded ROM (0 when none is loaded). Save states carry it
    /// to identify the game they belong to.
    #[must_use]
    pub const fn rom_crc(&self) -> u32 {
        self.rom_crc
    }

    /// Returns the current rewind buffer status.
    #[must_use]
    pub fn rewind_status(&self) -> rewind::RewindStatus {
        self.rewind.status()
    }

    /// Returns the number of frames currently available to rewind through.
    #[must_use]
    pub fn rewind_frames_available(&self) -> u64 {
        self.rewind.frames_available()
    }

    /// Returns the estimated memory (bytes) used by the rewind timeline.
    #[must_use]
    pub fn rewind_memory_used(&self) -> usize {
        self.rewind.memory_used()
    }

    /// Returns the Z80 RAM (8KB) for debugging.
    #[must_use]
    pub fn z80_ram(&self) -> &[u8] {
        &*self.z80_ram
    }

    /// Returns the Z80 bank register value (bits 15-23 of banked ROM offset).
    #[must_use]
    pub const fn z80_bank(&self) -> u32 {
        self.z80_bank
    }

    /// The loaded ROM image (empty when none is loaded).
    #[must_use]
    pub fn rom(&self) -> &[u8] {
        &self.rom
    }

    /// Whether the ROM is borrowed ([`Command::LoadStaticRom`]) rather than
    /// an owned heap copy ([`Command::LoadRom`]).
    #[must_use]
    pub const fn rom_is_borrowed(&self) -> bool {
        matches!(self.rom, Cow::Borrowed(_))
    }

    /// Read a byte from the ROM at an absolute offset (for debugging).
    #[must_use]
    pub fn rom_byte(&self, offset: usize) -> u8 {
        self.rom.get(offset).copied().unwrap_or(0xFF)
    }

    /// Returns 68K writes to Z80 RAM[$1FFF] (sound command byte): (frame, value).
    #[must_use]
    pub fn z80_cmd_trace(&self) -> &[(u64, u8)] {
        &self.z80_cmd_trace
    }

    /// Returns debug info: (total 68K writes to Z80 driver area, last frame written).
    #[must_use]
    pub const fn z80_driver_write_info(&self) -> (u32, u64) {
        (
            self.z80_driver_write_count,
            self.z80_driver_last_write_frame,
        )
    }

    // --- Internal ---

    const fn controller_port_mut(&mut self, port: u8) -> &mut ControllerPort {
        if port == 0 {
            &mut self.port1
        } else {
            &mut self.port2
        }
    }

    fn load_rom(&mut self, data: Cow<'static, [u8]>) {
        self.rom_header = rom::parse_header(&data).ok();
        // Allocate/size cartridge SRAM from the header (or a header-less
        // default). A newly loaded ROM starts with a fresh, empty save; the
        // host may repopulate it afterwards via `load_sram`.
        self.sram = CartSram::from_header(self.rom_header.as_ref());
        // Serial EEPROM is matched from the ROM serial (mutually exclusive with
        // SRAM per cart, but harmless if both are constructed — absent ones
        // never claim a bus access).
        self.eeprom = self
            .rom_header
            .as_ref()
            .map_or_else(Eeprom::empty, Eeprom::for_rom);
        self.mapper = Mapper::for_rom(data.len());
        self.rom_crc = save_state::crc32(&data);
        self.rom = data;
        // Derive the effective region (header, unless overridden) before the
        // power cycle so the VDP starts the first frame in the right mode.
        self.apply_region();
        self.power_cycle();
    }

    /// Recomputes the effective region and overseas flag from the ROM header and
    /// any configured override, then propagates the region to the VDP.
    ///
    /// Effective region = `region_override` if set, otherwise the header-derived
    /// region. The overseas flag (version-register bit 7) is header-derived but
    /// forced true for PAL, since PAL hardware is always an overseas unit.
    fn apply_region(&mut self) {
        let (header_region, header_overseas) =
            region_and_overseas_from_header(self.rom_header.as_ref());
        self.region = self.region_override.unwrap_or(header_region);
        self.overseas = header_overseas || self.region.is_pal();
        self.vdp.set_region(self.region);
    }

    /// The byte returned by the 0xA10001 hardware version register.
    ///
    /// Layout: bit 7 = overseas (1) / domestic Japan (0), bit 6 = PAL (1) /
    /// NTSC (0), bit 5 = no expansion connected (1), bits 3-0 = VDP revision (0).
    /// So overseas NTSC = 0xA0, PAL = 0xE0, domestic (Japan) NTSC = 0x20.
    #[must_use]
    pub const fn version_register_byte(&self) -> u8 {
        let mut v = 0x20; // bit 5: no expansion unit connected
        if self.overseas {
            v |= 0x80;
        }
        if self.region.is_pal() {
            v |= 0x40;
        }
        v
    }

    /// The effective console region (NTSC/PAL).
    #[must_use]
    pub const fn region(&self) -> Region {
        self.region
    }

    /// True when the effective region is 50 Hz PAL.
    #[must_use]
    pub const fn is_pal(&self) -> bool {
        self.region.is_pal()
    }

    /// Active framebuffer dimensions `(width, height)` for the current mode.
    ///
    /// Width follows the VDP horizontal mode (320 in H40, 256 in H32); height
    /// follows the region/vertical mode (224 in V28, 240 in PAL V30). Frontends
    /// should size their output surface from this and re-check it each frame for
    /// mode switches.
    #[must_use]
    pub const fn frame_dimensions(&self) -> (usize, usize) {
        (
            self.vdp.display_width() as usize,
            self.vdp.framebuffer_height(),
        )
    }

    /// Nominal frame period in nanoseconds for the effective region (NTSC
    /// 16,688,155 ns, PAL 20,120,134 ns). Used by frontends to pace output.
    #[must_use]
    pub const fn frame_period_ns(&self) -> u64 {
        self.region.frame_period_ns()
    }

    fn power_cycle(&mut self) {
        self.cpu = Cpu::new();
        // In place: keeps the RGBA framebuffer choice and reuses its buffer.
        self.vdp.power_cycle();
        // The fresh VDP defaults to NTSC; restore the effective region so the
        // V-counter wrap and V30 availability survive a power cycle.
        self.vdp.set_region(self.region);
        self.scheduler = Scheduler::new();
        self.work_ram.fill(0);
        self.z80 = z80::Z80::new();
        self.z80_ram.fill(0);
        self.mapper.reset();
        self.z80_bank = 0;
        self.z80_arbiter = Z80Arbiter::power_on();
        self.z80_tick = 0;
        self.m68k_bus_stall = 0;
        self.m68k_refresh_at = 0;
        self.irq_delay = false;
        self.z80_cmd_trace.clear();
        self.z80_driver_write_count = 0;
        self.z80_driver_last_write_frame = 0;
        self.ym2612_timed_write_trace.clear();
        self.psg_timed_write_trace.clear();
        self.psg = psg::Psg::new();
        self.ym2612 = ym2612::Ym2612::new();
        self.reset_audio_resampler_state();
        self.frame_count = 0;

        // A new power cycle invalidates any recorded rewind history; keep the
        // active configuration but start the timeline fresh.
        self.rewind = rewind::RewindBuffer::new(self.rewind.config.clone());

        // 68000 boot: read SSP from 0x000000, PC from 0x000004
        if self.rom.len() >= 8 {
            self.cpu.ssp = self.read_long(0x000000);
            self.cpu.pc = self.read_long(0x000004);
        }
    }

    fn reset(&mut self) {
        // Soft reset: re-read vectors, keep RAM
        if self.rom.len() >= 8 {
            self.cpu.ssp = self.read_long(0x000000);
            self.cpu.pc = self.read_long(0x000004);
        }
        // Reset exception (M68000UM §6.2.2): S=1, interrupt mask=7, T=0 →
        // SR = 0x2700. Forcing the mask to 7 stops a spurious early interrupt
        // before the boot code raises it.
        self.cpu.sr = super::cpu::StatusRegister::new(
            super::cpu::StatusRegister::S | super::cpu::StatusRegister::IPM_MASK,
        );
        self.cpu.halted = false;
        self.cpu.stopped = false;
        self.irq_delay = false;
        // The reset button also resets the bus controller: the Z80 is held in
        // reset with its bus released, and its ROM bank returns to 0. The sound
        // driver stops until the game starts it again.
        self.z80_arbiter = Z80Arbiter::power_on();
        self.z80.reset();
        self.z80_bank = 0;
        self.m68k_bus_stall = 0;
        // The console's reset line also reaches the YM2612.
        self.ym2612.reset();
        self.audio_ym2612.reset();
        self.audio_pending_ym_key_writes.clear();
    }

    fn step_cpu_at(&mut self, scanline: u16, master_tick: u64) {
        if self.cpu.halted || self.cpu.stopped {
            return;
        }

        // Fetch the opcode word from the instruction stream.
        let opcode = self.read_word(self.cpu.pc);
        self.cpu.pc = self.cpu.pc.wrapping_add(2);

        // Build a bus wrapper that borrows the non-CPU fields.
        let irq_level = self.vdp.interrupt_level();
        let version_reg = self.version_register_byte();
        let interrupt_mask = self.cpu.sr.interrupt_mask();
        let mut bus = CoreBus {
            rom: &self.rom,
            mapper: &mut self.mapper,
            sram: &mut self.sram,
            eeprom: &mut self.eeprom,
            work_ram: &mut self.work_ram,
            vdp: &mut self.vdp,
            port1: &mut self.port1,
            port2: &mut self.port2,
            z80_ram: &mut self.z80_ram,
            z80_bank: &mut self.z80_bank,
            z80_arbiter: &mut self.z80_arbiter,
            z80_tick: self.z80_tick,
            arbitration_waits: 0,
            ym2612: &mut self.ym2612,
            psg: &mut self.psg,
            z80_cmd_trace: &mut self.z80_cmd_trace,
            z80_driver_write_count: &mut self.z80_driver_write_count,
            z80_driver_last_write_frame: &mut self.z80_driver_last_write_frame,
            ym2612_timed_write_trace: &mut self.ym2612_timed_write_trace,
            psg_timed_write_trace: &mut self.psg_timed_write_trace,
            frame_count: self.frame_count,
            scanline,
            master_tick,
            version_reg,
            prefetch_addr: self.cpu.pc,
            interrupt_mask,
        };

        let cycles = cpu::execute_instruction(&mut self.cpu, opcode, &mut bus);
        // Each 68000 access to the Z80 address space costs a wait state.
        let z80_area_waits = bus.arbitration_waits;
        let cycles = cycles + z80_area_waits * z80_arbiter::M68K_Z80_AREA_WAIT as u32;
        let cycles = cycles + self.refresh_delay();
        // An interrupt enabled by this instruction's VDP register write is
        // taken one instruction later (Fatal Rewind, Sesame Street Counting
        // Cafe). As in GPGX, a MOVE.L gets no delay: the write may have been
        // its first half.
        self.irq_delay = self.vdp.interrupt_level() > irq_level && opcode & 0xF000 != 0x2000;
        let cycles_u64 = u64::from(cycles);
        self.cpu.cycles += cycles_u64;
        self.scheduler.advance_cpu(cycles_u64);
        // Drain the VDP write FIFO by the cycles this instruction consumed.
        let blanking = self.vdp.in_blanking();
        self.vdp.advance_fifo(cycles, blanking);
        // Charge any FIFO-full write stall this instruction incurred: the data
        // write was held off the bus, so add those dead cycles to the 68000 /
        // scheduler (mirrors the DMA-busy stall accounting) and let the FIFO
        // drain across them.
        let stall = self.vdp.take_pending_write_stall();
        if stall > 0 {
            self.cpu.cycles += u64::from(stall);
            self.scheduler.advance_cpu(u64::from(stall));
            self.vdp.advance_fifo(stall, blanking);
        }
        // Advance the controllers' 6-button idle timers so a stalled TH poll
        // resets its phase counter after ~1.5 ms of no TH activity.
        self.port1.advance_cycles(cycles);
        self.port2.advance_cycles(cycles);
    }

    /// The 68000 cycles lost to a RAM refresh at this instruction: 2 every
    /// [`M68K_REFRESH_PERIOD`] cycles, as in Genesis Plus GX.
    const fn refresh_delay(&mut self) -> u32 {
        if self.cpu.cycles < self.m68k_refresh_at {
            return 0;
        }
        self.m68k_refresh_at = self.cpu.cycles + M68K_REFRESH_PERIOD;
        M68K_REFRESH_DELAY
    }

    /// Takes the interrupt the VDP is driving, if the 68000's mask allows it.
    ///
    /// Called between instructions at master tick `tick`. Returns whether an
    /// interrupt was taken.
    fn take_interrupt(&mut self, scanline: u16, tick: u64) -> bool {
        let level = self.vdp.interrupt_level();
        if level <= self.cpu.sr.interrupt_mask() || self.cpu.halted {
            return false;
        }
        let version_reg = self.version_register_byte();
        let mut bus = CoreBus {
            rom: &self.rom,
            mapper: &mut self.mapper,
            sram: &mut self.sram,
            eeprom: &mut self.eeprom,
            work_ram: &mut self.work_ram,
            vdp: &mut self.vdp,
            port1: &mut self.port1,
            port2: &mut self.port2,
            z80_ram: &mut self.z80_ram,
            z80_bank: &mut self.z80_bank,
            z80_arbiter: &mut self.z80_arbiter,
            z80_tick: self.z80_tick,
            arbitration_waits: 0,
            ym2612: &mut self.ym2612,
            psg: &mut self.psg,
            z80_cmd_trace: &mut self.z80_cmd_trace,
            z80_driver_write_count: &mut self.z80_driver_write_count,
            z80_driver_last_write_frame: &mut self.z80_driver_last_write_frame,
            ym2612_timed_write_trace: &mut self.ym2612_timed_write_trace,
            psg_timed_write_trace: &mut self.psg_timed_write_trace,
            frame_count: self.frame_count,
            scanline,
            master_tick: tick,
            version_reg,
            prefetch_addr: self.cpu.pc,
            // Delivery stacks the PC and SR and reads the vector. It issues no
            // VDP writes, so mid-line recording never looks at this.
            interrupt_mask: level,
        };
        let cycles = cpu::deliver_interrupt(&mut self.cpu, &mut bus, level);
        self.vdp.acknowledge_interrupt();
        self.cpu.cycles += u64::from(cycles);
        self.scheduler.advance_cpu(u64::from(cycles));
        true
    }

    fn step_cpu(&mut self) {
        let tick = self.scheduler.master_ticks();
        // Put the YM2612's clock on this timeline for the instruction, so its
        // timers and busy flag advance under a stepped polling loop.
        self.ym2612.rebase(self.audio_master_tick, tick);
        self.step_cpu_at(self.vdp.scanline(), tick);
        let after = self.scheduler.master_ticks();
        self.ym2612.run_timers_to(after);
        self.ym2612.rebase(after, self.audio_master_tick);
        // Debug stepping does not run the Z80, and the scheduler's timeline can
        // differ from the Z80's: re-express any in-flight BUSACK latency
        // relative to the Z80's position so a later frame step sees it.
        let remaining = self.z80_arbiter.busack_remaining(tick);
        self.z80_arbiter.rebase_busack(self.z80_tick, remaining);
    }

    fn step_scanline(&mut self) {
        // Debug single-scanline step. Run the 68000 until the shared master
        // clock has advanced exactly one H40 scanline from where it is now,
        // using the same master-tick boundary discipline as the frame loop
        // (see `step_scanline_with_timing`).
        let line_boundary = self.scheduler.master_ticks() + MASTER_TICKS_PER_LINE_H40;
        while self.scheduler.master_ticks() < line_boundary {
            // Stall the 68000 while the VDP holds the bus (DMA in flight):
            // burn the remaining DMA-busy budget as CPU cycles rather than
            // running an instruction. This matches hardware where a 68K→VRAM
            // DMA / VRAM fill / VRAM copy freezes the CPU off the bus for the
            // transfer's duration. The DMA budget is charged in CPU cycles, so
            // convert the remaining master-tick budget to CPU cycles (rounded
            // up to guarantee forward progress off the sub-cycle remainder).
            let busy = self.vdp.dma_busy_cpu_cycles();
            if busy > 0 {
                let remaining_cpu =
                    (line_boundary - self.scheduler.master_ticks()).div_ceil(MASTER_PER_CPU);
                let stall = u64::from(busy).min(remaining_cpu);
                self.cpu.cycles += stall;
                self.scheduler.advance_cpu(stall);
                self.vdp.advance_dma_busy(stall as u32);
                // The write FIFO also drains while the CPU is stalled off the bus.
                let blanking = self.vdp.in_blanking();
                self.vdp.advance_fifo(stall as u32, blanking);
                continue;
            }
            self.step_cpu();
            // After each instruction, check if DMA is pending
            if self.vdp.dma_pending() {
                self.execute_vdp_dma();
            }
            if self.cpu.halted || self.cpu.stopped {
                // The 68000 is idle (HALT / STOP) but the master clock keeps
                // running: fast-forward to the line boundary so the scanline
                // still advances a full line of master time.
                let idle_cpu = (line_boundary - self.scheduler.master_ticks()) / MASTER_PER_CPU;
                self.cpu.cycles += idle_cpu;
                self.scheduler.advance_cpu(idle_cpu);
                break;
            }
        }
    }

    /// Runs the 68000 (and the Z80 in lockstep) from where it is to
    /// `end_offset` master ticks into `scanline`, taking interrupts between
    /// instructions.
    ///
    /// `line_start` ties the 68000 to the audio timeline: the master tick at
    /// which this line starts and the 68000 cycle count there.
    fn run_line_until(&mut self, scanline: u16, line_start: (u64, u64), end_offset: u64) {
        let (scanline_start_tick, cpu_cycle_base) = line_start;
        // Absolute master-tick boundary for the END of this scanline, derived
        // from the continuous line count so it is monotonic across frames.
        // Because the boundary is carried (not recomputed from a per-frame
        // base), any per-line overshoot from the final instruction rolls
        // forward and the long-run average is exactly MASTER_TICKS_PER_LINE_H40
        // per line — i.e. total_scanlines(region) * MASTER_TICKS_PER_LINE_H40
        // master ticks per frame: 262 * 3420 = 896_040 (NTSC, 59.9227 Hz) or
        // 313 * 3420 = 1_070_460 (PAL, ~49.70 Hz). This is the same absolute
        // timeline the audio-synthesis path advances, keeping the CPU and audio
        // clocks locked together. Interrupt-delivery cycles (added in
        // `take_interrupt` via `scheduler.advance_cpu`) share this master-tick
        // timeline, so they count toward the budget: the next scanline's run is
        // automatically shortened by whatever the H/V interrupt consumed.
        //
        // The lines-per-frame factor comes from the region accessor (single
        // source of truth in `scheduler::Region`), so the loop is region-generic
        // yet keeps NTSC exact. The absolute `frame_count * lines_per_frame` form
        // assumes a constant region across the run, which holds except across an
        // explicit region reconfigure (ROM load / override) — a boundary that is
        // inherently a discontinuity anyway.
        let lines_per_frame = u64::from(self.region.total_scanlines());
        let line_boundary = (self.frame_count * lines_per_frame + u64::from(scanline))
            * MASTER_TICKS_PER_LINE_H40
            + end_offset;
        while self.scheduler.master_ticks() < line_boundary {
            let instruction_tick =
                scanline_start_tick + (self.cpu.cycles - cpu_cycle_base) * MASTER_PER_CPU;
            // See comment in `step_scanline` — stall the 68000 during DMA,
            // charged in CPU cycles converted from the remaining master budget.
            let busy = self.vdp.dma_busy_cpu_cycles();
            if busy > 0 {
                // The Z80's bank window waits for the same transfer.
                self.bus_dma_end_tick = instruction_tick + u64::from(busy) * MASTER_PER_CPU;
                let remaining_cpu =
                    (line_boundary - self.scheduler.master_ticks()).div_ceil(MASTER_PER_CPU);
                let stall = u64::from(busy).min(remaining_cpu);
                self.cpu.cycles += stall;
                self.scheduler.advance_cpu(stall);
                self.vdp.advance_dma_busy(stall as u32);
                // The write FIFO also drains while the CPU is stalled off the bus.
                let blanking = self.vdp.in_blanking();
                self.vdp.advance_fifo(stall as u32, blanking);
                continue;
            }
            // Catch the Z80 up to this instruction so any arbitration or
            // shared-bus access the instruction makes sees the Z80 where it is.
            self.sync_z80_to(instruction_tick, scanline);
            // The Z80 may have taken the 68000 bus through its banked window:
            // the 68000 waits those cycles out before its next instruction.
            if self.m68k_bus_stall > 0 {
                let remaining_cpu =
                    (line_boundary - self.scheduler.master_ticks()).div_ceil(MASTER_PER_CPU);
                let stall = self.m68k_bus_stall.min(remaining_cpu);
                self.m68k_bus_stall -= stall;
                self.cpu.cycles += stall;
                self.scheduler.advance_cpu(stall);
                let blanking = self.vdp.in_blanking();
                self.vdp.advance_fifo(stall as u32, blanking);
                continue;
            }
            // A register write that enabled this interrupt lets one more
            // instruction run first.
            if !self.irq_delay && self.take_interrupt(scanline, instruction_tick) {
                continue;
            }
            if self.cpu.halted || self.cpu.stopped {
                // The 68000 is idle (HALT / STOP) but the master clock keeps
                // running: fast-forward to the line boundary so frame length
                // stays exact. An interrupt raised at the boundary in
                // `step_frame_to` can then wake it in the next run.
                let idle_cpu = (line_boundary - self.scheduler.master_ticks()) / MASTER_PER_CPU;
                self.cpu.cycles += idle_cpu;
                self.scheduler.advance_cpu(idle_cpu);
                break;
            }
            self.step_cpu_at(scanline, instruction_tick);
            if self.vdp.dma_pending() {
                self.execute_vdp_dma();
            }
        }
    }

    fn step_frame(&mut self) {
        self.step_frame_to(&mut NoScanlines);
    }

    /// Runs one frame like [`Command::StepFrame`] and hands every rendered
    /// output row to `sink` as it is drawn, top to bottom: `frame_height`
    /// rows, or twice that in interlace mode 2. Each [`crate::Scanline`] converts
    /// itself to RGB565 or RGBA, so a device can fill its display's line
    /// buffers directly. The RGBA framebuffer is still written unless
    /// [`Command::SetRgbaFramebuffer`] turned it off. Does nothing while
    /// paused.
    // One out-of-line copy per sink type keeps the frame loop's own inlining
    // (`sync_z80_to`, the audio clocks) the same as before it was generic.
    #[inline(never)]
    pub fn step_frame_to<S: ScanlineSink>(&mut self, sink: &mut S) {
        if self.paused {
            return;
        }

        // Clear audio buffer at frame start
        self.audio_buffer.clear();
        // The timed write traces hold one frame unless a capture is running;
        // clearing keeps their capacity, so steady state never reallocates.
        if !self.audio_trace_capture {
            self.ym2612_timed_write_trace.clear();
            self.psg_timed_write_trace.clear();
        }

        // Region-aware frame geometry: total lines come from the region (262
        // NTSC / 313 PAL); the active (visible) count is the VDP's vertical mode
        // (224 V28 / 240 PAL V30), which `begin_scanline(0)` latches into
        // `frame_height` so a mid-frame register write cannot change the frame's
        // shape (REG-2). Reading the latch keeps the core's VBlank line and the
        // VDP's render/H-interrupt/framebuffer view of the frame identical.
        let total_scanlines = self.region.total_scanlines();
        let mut active_scanlines = self.vdp.frame_height();

        for scanline in 0..total_scanlines {
            let scanline_start_tick = self.audio_master_tick;
            let ym_trace_start = self.ym2612_timed_write_trace.len();
            let psg_trace_start = self.psg_timed_write_trace.len();

            // Begin scanline timing
            self.vdp.begin_scanline(scanline);
            if scanline == 0 {
                active_scanlines = self.vdp.frame_height();
            }

            // The V-blank flag rises with the first blanking line and falls with
            // the frame's last line.
            if scanline == active_scanlines {
                self.vdp.set_vblank(true);
            } else if scanline + 1 == total_scanlines {
                self.vdp.set_vblank(false);
            }
            // Blanking lines clock the H-interrupt counter before the 68000
            // runs, so an H-int left over from the last active line is taken
            // before the V-int.
            if scanline >= active_scanlines {
                self.vdp.clock_h_interrupt(scanline);
            }

            // Run the 68000 for this scanline. The Z80 runs in lockstep with it:
            // before every 68000 instruction the Z80 is caught up to that
            // instruction's master tick (see `sync_z80_to`), so BUSREQ/BUSACK,
            // the reset line and shared Z80-RAM/YM2612 accesses are ordered at
            // 68000-instruction granularity rather than once per scanline.
            let line_start = (scanline_start_tick, self.cpu.cycles);
            if scanline == active_scanlines {
                // The V-interrupt comes a little after the V-blank flag. It is
                // latched even while disabled or masked: the 68000 takes it as
                // soon as both allow it (SGDK keeps interrupts off for several
                // frames during boot and still expects its V-int).
                let delay = self.vdp.vint_delay_ticks();
                self.run_line_until(scanline, line_start, delay);
                self.sync_z80_to(scanline_start_tick + delay, scanline);
                self.vdp.set_vint_pending();
                // The same event drives the Z80's /INT, until the line ends. The
                // line is level-triggered: held longer, a sound driver that
                // re-enables interrupts would take it again and play too fast.
                self.z80.int_line = true;
            }
            self.run_line_until(scanline, line_start, MASTER_TICKS_PER_LINE_H40);

            // Finish the Z80's share of this scanline. It only executes while
            // it owns its bus (not in reset, BUSACK not asserted).
            self.sync_z80_to(scanline_start_tick + MASTER_TICKS_PER_LINE_H40, scanline);
            self.z80.int_line = false;

            // H-interrupt N belongs to the horizontal blank that ends active
            // line N, so its handler runs before line N + 1 is drawn. The line
            // itself is drawn below, untouched by the handler.
            if scanline < active_scanlines {
                self.vdp.clock_h_interrupt(scanline);
                self.vdp.render_scanline_to(scanline, sink);
            }

            // Lend the traces out instead of copying this line's writes:
            // synthesis needs `&mut self` but never touches the traces.
            let ym_trace = core::mem::take(&mut self.ym2612_timed_write_trace);
            let psg_trace = core::mem::take(&mut self.psg_timed_write_trace);
            self.synthesize_audio_interval(
                &ym_trace[ym_trace_start..],
                &psg_trace[psg_trace_start..],
                scanline_start_tick,
                scanline_start_tick + MASTER_TICKS_PER_LINE_H40,
            );
            self.ym2612_timed_write_trace = ym_trace;
            self.psg_timed_write_trace = psg_trace;
        }

        self.vdp.end_frame();
        self.port1.reset_th_counter();
        self.port2.reset_th_counter();
        self.frame_count += 1;

        // Record this frame into the rewind timeline. record() is a no-op when
        // rewind is disabled; when enabled it captures a snapshot plus the input
        // that produced this frame so the state can later be rewound and the
        // input stream deterministically replayed.
        if self.rewind.config.enabled {
            let snapshot = self.snapshot();
            let input = rewind::FrameInput {
                port1_buttons: self.port1.buttons(),
                port2_buttons: self.port2.buttons(),
            };
            self.rewind.record(self.frame_count, snapshot, input);
        }
    }

    /// Returns the current frame's audio samples (stereo interleaved f32).
    #[must_use]
    pub fn audio_samples(&self) -> &[f32] {
        &self.audio_buffer
    }

    /// Clears the audio buffer (call after pushing to ring buffer).
    pub fn clear_audio_buffer(&mut self) {
        self.audio_buffer.clear();
    }

    /// Runs the Z80 from its current position up to master tick `target`.
    ///
    /// This is the catch-up half of the 68000 ⇄ Z80 lockstep: it is called
    /// before every 68000 instruction (with that instruction's start tick) and
    /// at the end of each scanline. The Z80 executes whole instructions while
    /// [`Z80Arbiter::z80_may_run`] allows it, so it stops at the instruction
    /// boundary after BUSACK asserts and does nothing while held in reset; the
    /// time it spends off the bus simply elapses. A latched reset release is
    /// applied (PC = 0) before the Z80 next runs. Z80 accesses to the 68000 bus
    /// through the banked window cost the Z80
    /// [`z80_arbiter::Z80_BANK_ACCESS_Z80_PENALTY`] T-states and the 68000
    /// [`z80_arbiter::Z80_BANK_ACCESS_68K_PENALTY`] cycles each.
    // Inlined into its two hot callers (per instruction and per line): as a
    // call it costs about 1% of a busy frame (`cargo xtask profile scene`).
    #[allow(clippy::inline_always)] // measured, see the comment above
    #[inline(always)]
    fn sync_z80_to(&mut self, target: u64, scanline: u16) {
        if self.z80_arbiter.take_reset_release() {
            self.z80.reset();
        }
        let version_reg = self.version_register_byte();
        while self.z80_tick < target {
            if !self.z80_arbiter.z80_may_run(self.z80_tick) {
                // Off the bus (BUSACK asserted) or in reset: Z80 time passes
                // without execution.
                self.z80_tick = target;
                break;
            }
            let mut bus = Z80Bus {
                z80_ram: &mut self.z80_ram,
                rom: &self.rom,
                mapper: &mut self.mapper,
                sram: &mut self.sram,
                eeprom: &mut self.eeprom,
                work_ram: &mut self.work_ram,
                vdp: &mut self.vdp,
                port1: &mut self.port1,
                port2: &mut self.port2,
                z80_bank: &mut self.z80_bank,
                z80_arbiter: &mut self.z80_arbiter,
                arbitration_waits: 0,
                ym2612: &mut self.ym2612,
                psg: &mut self.psg,
                z80_cmd_trace: &mut self.z80_cmd_trace,
                z80_driver_write_count: &mut self.z80_driver_write_count,
                z80_driver_last_write_frame: &mut self.z80_driver_last_write_frame,
                ym2612_timed_write_trace: &mut self.ym2612_timed_write_trace,
                psg_timed_write_trace: &mut self.psg_timed_write_trace,
                frame_count: self.frame_count,
                scanline,
                master_tick: self.z80_tick,
                version_reg,
            };
            let mut cycles = u64::from(z80::execute::accept_interrupt(&mut self.z80, &mut bus));
            if cycles == 0 {
                if self.z80.halted {
                    // HALT keeps the Z80 on its bus executing NOPs; only an
                    // interrupt can wake it, and that is re-checked on the next
                    // sync, so skip straight to the target.
                    let idle = (target - self.z80_tick).div_ceil(MASTER_PER_Z80);
                    self.z80.cycles += idle;
                    self.z80_tick += idle * MASTER_PER_Z80;
                    break;
                }
                cycles = u64::from(z80::execute_instruction(&mut self.z80, &mut bus));
            }
            let waits = u64::from(bus.arbitration_waits);
            if waits > 0 && self.z80_tick < self.bus_dma_end_tick {
                // A DMA holds the 68000 bus: the Z80 waits for it to finish.
                let wait = (self.bus_dma_end_tick - self.z80_tick).div_ceil(MASTER_PER_Z80);
                self.z80.cycles += wait;
                self.z80_tick += wait * MASTER_PER_Z80;
            }
            cycles += waits * z80_arbiter::Z80_BANK_ACCESS_Z80_PENALTY;
            self.m68k_bus_stall += waits * z80_arbiter::Z80_BANK_ACCESS_68K_PENALTY;
            self.z80.cycles += cycles;
            self.z80_tick += cycles * MASTER_PER_Z80;
        }
    }

    fn clock_ym_audio_sample(&mut self, ym: &mut ym2612::Ym2612) {
        let channel_samples = ym.output_sample_per_channel();
        let (left, right) = mix_ym_channel_outputs_with_side_memory(
            channel_samples,
            &mut self.ym_channel_side_memory,
            self.audio_ym_channel_side_memory_amounts,
            self.audio_ym_channel_side_transient_mixes,
            self.audio_ym_channel_side_sign_align_mixes,
            self.audio_ym_channel_side_decay_factors,
            &mut self.ym_channel_previous_side,
            &mut self.ym_channel_pan_edge_carry,
            self.audio_ym_channel_pan_edge_decay_factors,
        );
        let filtered_left = self.ym_filter_left.filter(left);
        let filtered_right = self.ym_filter_right.filter(right);

        self.ym_window_left_acc += f64::from(filtered_left);
        self.ym_window_right_acc += f64::from(filtered_right);
        self.ym_window_count += 1;
        self.next_ym_tick += YM_AUDIO_TICKS;
    }

    fn clock_psg_audio_sample(&mut self, psg: &mut psg::Psg) {
        psg.clock_tick();
        self.psg_window_acc += f64::from(self.psg_filter.filter(psg.sample()));
        self.psg_window_count += 1;
        self.next_psg_tick += PSG_AUDIO_TICKS;
    }

    fn push_audio_output_sample(&mut self, _psg: &psg::Psg) {
        let filtered_left = if self.ym_window_count > 0 {
            (self.ym_window_left_acc / f64::from(self.ym_window_count)) as f32
        } else {
            self.ym_filter_left.last_output()
        };
        let filtered_right = if self.ym_window_count > 0 {
            (self.ym_window_right_acc / f64::from(self.ym_window_count)) as f32
        } else {
            self.ym_filter_right.last_output()
        };
        let psg_out = if self.psg_window_count > 0 {
            (self.psg_window_acc / f64::from(self.psg_window_count)) as f32
        } else {
            self.psg_filter.last_output()
        };

        let ym_left = filtered_left * self.audio_ym_gain;
        let ym_right = filtered_right * self.audio_ym_gain;
        let psg_mixed = psg_out * self.audio_psg_mix * self.audio_psg_gain;
        let mixed_left = ym_left + psg_mixed;
        let mixed_right = ym_right + psg_mixed;
        let shaped_left = self.post_eq_5_left.filter(
            self.post_eq_4_left.filter(
                self.post_eq_3_left.filter(
                    self.post_eq_2_left.filter(
                        self.post_eq_1_left.filter(
                            self.post_low_pass_left
                                .filter(self.post_high_pass_left.filter(mixed_left)),
                        ),
                    ),
                ),
            ),
        );
        let shaped_right = self.post_eq_5_right.filter(
            self.post_eq_4_right.filter(
                self.post_eq_3_right.filter(
                    self.post_eq_2_right.filter(
                        self.post_eq_1_right.filter(
                            self.post_low_pass_right
                                .filter(self.post_high_pass_right.filter(mixed_right)),
                        ),
                    ),
                ),
            ),
        );
        let (crossfed_left, crossfed_right) =
            apply_stereo_crossfeed(shaped_left, shaped_right, self.audio_stereo_crossfeed);
        let (mid, side) = encode_mid_side(crossfed_left, crossfed_right);
        let shaped_mid = mid * self.audio_mid_gain;
        let shaped_side = self
            .post_side_eq_2
            .filter(self.post_side_eq_1.filter(side * self.audio_side_gain));
        let (ms_left, ms_right) = decode_mid_side(shaped_mid, shaped_side);
        let fir_left = self.post_fir_left.filter(ms_left);
        let fir_right = self.post_fir_right.filter(ms_right);
        let delayed_left = self.post_delay_left.filter(fir_left);
        let delayed_right = self.post_delay_right.filter(fir_right);
        let left = delayed_left * self.audio_master_gain;
        let right = delayed_right * self.audio_master_gain;
        self.audio_buffer.push(soft_limit(left));
        self.audio_buffer.push(soft_limit(right));

        self.ym_window_left_acc = 0.0;
        self.ym_window_right_acc = 0.0;
        self.ym_window_count = 0;
        self.psg_window_acc = 0.0;
        self.psg_window_count = 0;
        self.audio_output_sample_count += 1;
        self.next_audio_output_tick =
            self.output_tick_for_sample(self.audio_output_sample_count + 1);
    }

    fn synthesize_audio_interval(
        &mut self,
        ym_writes: &[TimedYm2612Write],
        psg_writes: &[TimedPsgWrite],
        start_tick: u64,
        end_tick: u64,
    ) {
        debug_assert_eq!(self.audio_master_tick, start_tick);

        // Moved out and back (not cloned): nothing below reads the fields, and
        // a clone copied the whole chip and its debug trace every scanline.
        let mut ym = core::mem::take(&mut self.audio_ym2612);
        let mut psg = core::mem::take(&mut self.audio_psg);
        let mut ym_idx = 0usize;
        let mut psg_idx = 0usize;

        loop {
            let next_write_is_ym = match (ym_writes.get(ym_idx), psg_writes.get(psg_idx)) {
                (Some(ym), Some(psg)) => ym.master_tick <= psg.master_tick,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => true,
            };
            let next_write_tick = if next_write_is_ym {
                ym_writes.get(ym_idx).map(|write| write.master_tick)
            } else {
                psg_writes.get(psg_idx).map(|write| write.master_tick)
            };
            let next_delayed_key_tick = self
                .audio_pending_ym_key_writes
                .first()
                .map(|write| write.master_tick);

            if self.next_audio_output_tick <= end_tick
                && next_write_tick.is_none_or(|tick| self.next_audio_output_tick <= tick)
                && next_delayed_key_tick.is_none_or(|tick| self.next_audio_output_tick <= tick)
                && self.next_audio_output_tick <= self.next_ym_tick
                && self.next_audio_output_tick <= self.next_psg_tick
            {
                self.push_audio_output_sample(&psg);
                continue;
            }

            if let Some(write_tick) = next_delayed_key_tick
                && write_tick < end_tick
                && write_tick < self.next_audio_output_tick
                && write_tick <= self.next_ym_tick
                && write_tick <= self.next_psg_tick
                && next_write_tick.is_none_or(|tick| write_tick <= tick)
            {
                self.audio_pending_ym_key_writes.remove(0).apply(&mut ym);
                continue;
            }

            if let Some(write_tick) = next_write_tick
                && write_tick < end_tick
                && write_tick < self.next_audio_output_tick
                && write_tick <= self.next_ym_tick
                && write_tick <= self.next_psg_tick
            {
                if next_write_is_ym {
                    let write = ym_writes[ym_idx];
                    if write.is_reset() {
                        self.audio_pending_ym_key_writes.clear();
                    }
                    if !maybe_delay_ym_key_write(
                        &mut self.audio_pending_ym_key_writes,
                        self.audio_ym_channel_key_delay_ticks,
                        write,
                    ) {
                        trigger_ym_channel_pan_edge_persistence(
                            &self.ym_channel_side_memory,
                            &mut self.ym_channel_pan_edge_carry,
                            &mut self.ym_channel_pan_masks,
                            self.audio_ym_channel_pan_edge_amounts,
                            write.port,
                            write.addr,
                            write.value,
                        );
                        write.apply(&mut ym);
                    }
                    ym_idx += 1;
                } else {
                    psg.write(psg_writes[psg_idx].value);
                    psg_idx += 1;
                }
                continue;
            }

            if self.next_ym_tick < end_tick
                && self.next_ym_tick < self.next_audio_output_tick
                && next_write_tick.is_none_or(|tick| self.next_ym_tick < tick)
                && next_delayed_key_tick.is_none_or(|tick| self.next_ym_tick < tick)
                && self.next_ym_tick <= self.next_psg_tick
            {
                self.clock_ym_audio_sample(&mut ym);
                continue;
            }

            if self.next_psg_tick < end_tick
                && self.next_psg_tick < self.next_audio_output_tick
                && next_write_tick.is_none_or(|tick| self.next_psg_tick < tick)
                && next_delayed_key_tick.is_none_or(|tick| self.next_psg_tick < tick)
            {
                self.clock_psg_audio_sample(&mut psg);
                continue;
            }

            break;
        }

        self.audio_ym2612 = ym;
        self.audio_psg = psg;
        self.audio_master_tick = end_tick;
    }

    /// Collects audio samples for one scanline.
    #[cfg(test)]
    fn collect_audio_samples(&mut self) {
        let start_tick = self.audio_master_tick;
        let end_tick = start_tick + MASTER_TICKS_PER_LINE_H40;
        self.synthesize_audio_interval(&[], &[], start_tick, end_tick);
    }

    /// Executes a pending VDP DMA transfer by providing a bus read callback.
    fn execute_vdp_dma(&mut self) {
        // We need to read from the 68K bus, so we build a closure that
        // accesses ROM and work RAM.
        let rom = &self.rom;
        let mapper = &self.mapper;
        let work_ram = &self.work_ram;
        let mut read_word = |addr: u32| -> u16 {
            match bus::map_region(addr) {
                bus::BusRegion::CartridgeRom => {
                    // Compose per byte so window boundaries map correctly.
                    let hi = u16::from(rom_read_byte(rom, mapper, addr));
                    let lo = u16::from(rom_read_byte(rom, mapper, addr.wrapping_add(1)));
                    (hi << 8) | lo
                }
                bus::BusRegion::WorkRam => {
                    let offset = bus::work_ram_offset(addr);
                    let hi = u16::from(work_ram[offset]);
                    let lo = u16::from(work_ram[offset | 1]);
                    (hi << 8) | lo
                }
                _ => 0,
            }
        };
        self.vdp.run_dma(&mut read_word);
    }

    /// Reads a big-endian u32 from the bus.
    fn read_long(&self, addr: u32) -> u32 {
        let hi = u32::from(self.read_word(addr));
        let lo = u32::from(self.read_word(addr.wrapping_add(2)));
        (hi << 16) | lo
    }

    /// Reads a big-endian u16 from the bus.
    fn read_word(&self, addr: u32) -> u16 {
        let hi = u16::from(self.read_byte(addr));
        let lo = u16::from(self.read_byte(addr.wrapping_add(1)));
        (hi << 8) | lo
    }

    /// Reads a byte from the bus.
    fn read_byte(&self, addr: u32) -> u8 {
        match bus::map_region(addr) {
            bus::BusRegion::CartridgeRom => {
                if let Some(b) = self.eeprom.read(addr) {
                    return b;
                }
                if let Some(b) = self.sram.read(addr) {
                    return b;
                }
                rom_read_byte(&self.rom, &self.mapper, addr)
            }
            bus::BusRegion::WorkRam => {
                let offset = bus::work_ram_offset(addr);
                self.work_ram[offset]
            }
            bus::BusRegion::IoRegisters => {
                let reg = (addr & 0x1F) as u8;
                match reg {
                    0x00 | 0x01 => self.version_register_byte(), // Version (region-aware)
                    0x02 | 0x03 => self.port1.read_data(),
                    0x04 | 0x05 => self.port2.read_data(),
                    0x08 | 0x09 => self.port1.read_ctrl(),
                    0x0A | 0x0B => self.port2.read_ctrl(),
                    _ => 0,
                }
            }
            bus::BusRegion::ControlRegisters => {
                // Z80 BUSREQ status at 0xA11100/0xA11101: bit 0 = 0 means the bus
                // has been granted to the 68000, bit 0 = 1 means the Z80 still owns
                // it. Mirror the live CoreBus read path (mask `& 0xFFFF`, register
                // 0x1100..=0x1101) so this debug bus reports the real arbitration
                // state instead of a fixed value, sampled at the Z80's position.
                let reg = addr & 0xFFFF;
                let status = self.z80_arbiter.busreq_status_bit(self.z80_tick);
                match reg {
                    0x1100..=0x11FF => self.open_bus().busack_byte(addr, status),
                    _ => self.open_bus().byte(addr),
                }
            }
            bus::BusRegion::Vdp => {
                // VDP byte reads: return high or low byte of word read
                let vdp_addr = addr & 0x1F;
                match vdp_addr {
                    0x04 | 0x06 => {
                        // Status register. This is the read-only DEBUG bus
                        // (`&self`), so it uses the non-mutating peek and does
                        // NOT apply the read-to-clear side effect of a real read.
                        let status = self.vdp.status_bits();
                        if vdp_addr & 1 == 0 {
                            (status >> 8) as u8
                        } else {
                            status as u8
                        }
                    }
                    _ => 0,
                }
            }
            bus::BusRegion::CartridgeExtended | bus::BusRegion::Unmapped => {
                self.open_bus().byte(addr)
            }
            bus::BusRegion::Z80Area => 0,
        }
    }

    /// The value floating on an undriven data bus: the word the 68000
    /// prefetched from its current program counter.
    fn open_bus(&self) -> OpenBus {
        prefetched_word(
            self.cpu.pc,
            &self.rom,
            &self.mapper,
            &self.sram,
            &self.eeprom,
            &self.work_ram,
        )
    }

    /// Writes a byte to the bus.
    #[allow(dead_code)]
    fn write_byte_bus(&mut self, addr: u32, val: u8) {
        if addr == SSF_SRAM_ENABLE_ADDR {
            self.sram.set_enabled(val & 0x01 != 0);
            return;
        }
        match bus::map_region(addr) {
            bus::BusRegion::CartridgeRom => {
                if !self.eeprom.write(addr, val) {
                    let _ = self.sram.write(addr, val);
                }
            }
            bus::BusRegion::WorkRam => {
                let offset = bus::work_ram_offset(addr);
                self.work_ram[offset] = val;
            }
            bus::BusRegion::IoRegisters => {
                let reg = (addr & 0x1F) as u8;
                match reg {
                    0x02 | 0x03 => self.port1.write_data(val),
                    0x04 | 0x05 => self.port2.write_data(val),
                    0x08 | 0x09 => self.port1.write_ctrl(val),
                    0x0A | 0x0B => self.port2.write_ctrl(val),
                    _ => {}
                }
            }
            bus::BusRegion::ControlRegisters => match addr & 0xFFFF {
                // Debug bus writes happen outside the lockstep loop: treat "now"
                // as the Z80's position, so a request is acknowledged at once.
                0x1100..=0x1101 => {
                    self.z80_arbiter
                        .write_busreq(val & 0x01 != 0, self.z80_tick, self.z80_tick);
                }
                0x1200..=0x1201 => self.z80_arbiter.write_reset(val & 0x01 == 0),
                _ => {}
            },
            _ => {}
        }
    }

    /// Writes a big-endian u16 to the bus.
    #[allow(dead_code)]
    fn write_word_bus(&mut self, addr: u32, val: u16) {
        if addr == SSF_SRAM_ENABLE_ADDR & !1 || addr == SSF_SRAM_ENABLE_ADDR {
            self.sram.set_enabled((val as u8) & 0x01 != 0);
            return;
        }
        if self.mapper.write_bank_register(addr | 1, val as u8) {
            return;
        }
        match bus::map_region(addr) {
            bus::BusRegion::CartridgeRom => {
                if !self.eeprom.write(addr, (val >> 8) as u8) {
                    let _ = self.sram.write(addr, (val >> 8) as u8);
                }
                if !self.eeprom.write(addr.wrapping_add(1), val as u8) {
                    let _ = self.sram.write(addr.wrapping_add(1), val as u8);
                }
            }
            bus::BusRegion::WorkRam => {
                let offset = bus::work_ram_offset(addr);
                self.work_ram[offset] = (val >> 8) as u8;
                self.work_ram[offset | 1] = val as u8;
            }
            bus::BusRegion::IoRegisters => {
                let reg = (addr & 0x1F) as u8;
                let lo = val as u8;
                match reg {
                    0x02 | 0x03 => self.port1.write_data(lo),
                    0x04 | 0x05 => self.port2.write_data(lo),
                    0x08 | 0x09 => self.port1.write_ctrl(lo),
                    0x0A | 0x0B => self.port2.write_ctrl(lo),
                    _ => {}
                }
            }
            bus::BusRegion::ControlRegisters => match addr & 0xFFFF {
                // Word writes carry the control bit in the high byte (bit 8).
                0x1100..=0x1101 => self.z80_arbiter.write_busreq(
                    (val >> 8) & 0x01 != 0,
                    self.z80_tick,
                    self.z80_tick,
                ),
                0x1200..=0x1201 => self.z80_arbiter.write_reset((val >> 8) & 0x01 == 0),
                _ => {}
            },
            bus::BusRegion::Vdp => {
                let vdp_addr = addr & 0x1F;
                // Debug/untimed bus: apply globally, never record a mid-line event.
                match vdp_addr {
                    // Debug/untimed bus: discard the FIFO stall (this path does
                    // not drive CPU timing).
                    0x00 | 0x02 => {
                        self.vdp.write_data(val, None);
                    }
                    0x04 | 0x06 => self.vdp.write_control(val, None),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Timing context needed to record FM/PSG writes into the audio write trace.
///
/// Bundled so the shared [`write_68k_byte`] helper can push accurately-timed
/// YM2612/PSG writes regardless of whether the write came from the 68000 or
/// the Z80's banked window.
struct AudioTraceCtx<'a> {
    ym2612_timed_write_trace: &'a mut Vec<TimedYm2612Write>,
    psg_timed_write_trace: &'a mut Vec<TimedPsgWrite>,
    frame_count: u64,
    scanline: u16,
    master_tick: u64,
}

impl AudioTraceCtx<'_> {
    fn record_ym2612(&mut self, ym2612: &mut ym2612::Ym2612, value: u8) {
        let (port, addr) = ym2612.latched_register();
        self.ym2612_timed_write_trace.push(TimedYm2612Write {
            master_tick: self.master_tick,
            frame: self.frame_count,
            scanline: self.scanline,
            port,
            addr,
            value,
        });
        ym2612.write_data_at(value, self.master_tick);
    }

    /// Resets the YM2612 if a Z80 /RESET write moves the line, which the two
    /// chips share. It is reset on both edges, as in Genesis Plus GX.
    fn drive_reset_line(
        &mut self,
        ym2612: &mut ym2612::Ym2612,
        arbiter: &Z80Arbiter,
        assert: bool,
    ) {
        if arbiter.in_reset() == assert {
            return;
        }
        self.ym2612_timed_write_trace.push(TimedYm2612Write::reset(
            self.master_tick,
            self.frame_count,
            self.scanline,
        ));
        ym2612.run_timers_to(self.master_tick);
        ym2612.reset();
    }

    fn record_psg(&mut self, psg: &mut psg::Psg, value: u8) {
        self.psg_timed_write_trace.push(TimedPsgWrite {
            master_tick: self.master_tick,
            frame: self.frame_count,
            scanline: self.scanline,
            value,
        });
        psg.write(value);
    }
}

/// Derives `(region, overseas)` from a parsed ROM header's region field.
///
/// The Genesis header stores the region at offset 0x1F0 in one of two forms:
///
/// * The classic 3-letter ASCII set — any combination of `J` (Japan), `U`
///   (USA / Americas) and `E` (Europe), e.g. `"JUE"`, `"E"`, `"U"`.
/// * The modern single hex-digit bitfield, where bit 0 = Japan (NTSC),
///   bit 2 = Americas (NTSC) and bit 3 = Europe (PAL), e.g. `"F"` = all regions,
///   `"8"` = Europe only, `"4"` = Americas only.
///
/// Rule: a machine that can run NTSC (Japan or Americas present) is treated as
/// NTSC; a Europe-only cartridge is treated as PAL. `overseas` is true for any
/// non-Japan machine (it drives the version register's bit 7). A headerless or
/// unrecognized ROM defaults to overseas NTSC, matching the legacy 0xA0 value.
fn region_and_overseas_from_header(header: Option<&RomHeader>) -> (Region, bool) {
    let Some(h) = header else {
        return (Region::Ntsc, true);
    };
    let code = h.region.trim().to_ascii_uppercase();
    if code.is_empty() {
        return (Region::Ntsc, true);
    }

    // Shared rule: a machine that can run NTSC (Japan or Americas present) is
    // NTSC and overseas unless Japan-only; a Europe-only cart is PAL; anything
    // else defaults to overseas NTSC.
    let classify = |japan: bool, americas: bool, europe: bool| -> (Region, bool) {
        if japan || americas {
            (Region::Ntsc, !(japan && !americas && !europe))
        } else if europe {
            (Region::Pal, true)
        } else {
            (Region::Ntsc, true)
        }
    };

    // A lone hex digit that is not one of the J/U/E region letters is the modern
    // bitfield form.
    if code.len() == 1 {
        let c = code.as_bytes()[0] as char;
        if !matches!(c, 'J' | 'U' | 'E')
            && let Some(bits) = c.to_digit(16)
        {
            return classify(bits & 0b0001 != 0, bits & 0b0100 != 0, bits & 0b1000 != 0);
        }
    }

    // Letter-set form (possibly combined).
    classify(
        code.contains('J'),
        code.contains('U') || code.contains('A'),
        code.contains('E'),
    )
}

/// Reads one byte of the 68000's 24-bit address space.
///
/// This is the single source of truth for 68000 byte-level memory mapping.
/// It is shared by the 68000 CPU bus ([`CoreBus::read_byte`]) and the Z80's
/// banked `0x8000-0xFFFF` window, so both observe an identical view of ROM,
/// work RAM, the VDP, I/O and the sound chips. All references are read-only;
/// the mapping performs no CPU re-entry, so routing the Z80 window here can
/// never recurse into either CPU.
#[allow(clippy::too_many_arguments)]
fn read_68k_byte(
    addr: u32,
    rom: &[u8],
    mapper: &Mapper,
    sram: &CartSram,
    eeprom: &Eeprom,
    work_ram: &[u8; 0x10000],
    vdp: &mut Vdp,
    port1: &ControllerPort,
    port2: &ControllerPort,
    z80_ram: &[u8; 0x2000],
    ym2612: &ym2612::Ym2612,
    z80_busreq_status: u8,
    master_tick: u64,
    version_reg: u8,
    prefetch_addr: Option<u32>,
) -> u8 {
    // Undriven data lines float to the 68000's last prefetched word (see
    // `open_bus`). The Z80's banked window has no prefetch to see, so its
    // undriven reads float high (0xFF), as on hardware.
    let open_bus = || {
        prefetch_addr.map_or_else(
            || OpenBus::new(0xFFFF),
            |pc| prefetched_word(pc, rom, mapper, sram, eeprom, work_ram),
        )
    };
    match bus::map_region(addr) {
        bus::BusRegion::CartridgeRom => {
            // A serial EEPROM's SDA-out line overlaps the cartridge-ROM region;
            // when the address decodes to it, the EEPROM wins.
            if let Some(b) = eeprom.read(addr) {
                return b;
            }
            // SRAM overlaps the cartridge-ROM region; when mapped in, it wins.
            if let Some(b) = sram.read(addr) {
                return b;
            }
            rom_read_byte(rom, mapper, addr)
        }
        bus::BusRegion::WorkRam => {
            let offset = bus::work_ram_offset(addr);
            work_ram[offset]
        }
        bus::BusRegion::IoRegisters => {
            let reg = (addr & 0x1F) as u8;
            match reg {
                0x00 | 0x01 => version_reg, // Version register (region-aware)
                0x02 | 0x03 => port1.read_data(),
                0x04 | 0x05 => port2.read_data(),
                0x08 | 0x09 => port1.read_ctrl(),
                0x0A | 0x0B => port2.read_ctrl(),
                _ => 0,
            }
        }
        bus::BusRegion::Z80Area => {
            let z80_addr = bus::m68k_z80_addr(addr);
            match z80_addr {
                0x0000..=0x3FFF => z80_ram[usize::from(z80_addr & 0x1FFF)],
                0x4000..=0x5FFF => ym2612.status_at((z80_addr & 3) as u8, master_tick),
                _ => 0xFF,
            }
        }
        bus::BusRegion::ControlRegisters => {
            // Mask to the 0xA1xxxx register offset, matching the write path's
            // `addr & 0xFFFF` convention. The Z80 BUSREQ register lives at
            // 0xA11100/0xA11101, so a `& 0x01FF` mask (offset 0x100) does NOT
            // land in 0x0000..=0x0001 — using it silently dropped every BUSREQ
            // read to the fallback, so `Z80_isBusTaken()` always saw "taken" and
            // SGDK's bus-release wait spun forever (black screen).
            let reg = addr & 0xFFFF;
            match reg {
                // BUSREQ status (bit 0): 0 = bus granted to the 68000, 1 = Z80
                // still owns the bus (including the BUSACK latency window).
                // Only that bit is driven; the rest is open bus (Time Killers).
                0x1100..=0x11FF => open_bus().busack_byte(addr, z80_busreq_status),
                _ => open_bus().byte(addr),
            }
        }
        bus::BusRegion::Vdp => read_vdp_byte(
            vdp,
            addr,
            master_tick % MASTER_TICKS_PER_LINE_H40,
            open_bus(),
        ),
        bus::BusRegion::CartridgeExtended | bus::BusRegion::Unmapped => open_bus().byte(addr),
    }
}

/// Reads one byte of the VDP ports. `floating` fills the data lines the VDP
/// leaves undriven (six bits of the status register, and unused ports).
///
/// The VDP has a 16-bit bus: a byte read performs the whole port read, side
/// effects included, and keeps one half of it.
fn read_vdp_byte(vdp: &mut Vdp, addr: u32, line_offset: u64, floating: OpenBus) -> u8 {
    let word = match addr & 0x1C {
        0x00 => vdp.read_data(),
        0x04 => vdp_status_word(vdp, floating),
        0x08 | 0x0C => vdp.read_hv_counter(line_offset),
        _ => floating.word(),
    };
    word.to_be_bytes()[(addr & 1) as usize]
}

/// Reads the VDP status register. The VDP drives only bits 0-9.
const fn vdp_status_word(vdp: &mut Vdp, floating: OpenBus) -> u16 {
    (vdp.read_status() & 0x03FF) | (floating.word() & 0xFC00)
}

/// The word the 68000 prefetched from `pc`: the value floating on an undriven
/// data bus (see [`OpenBus`]).
///
/// Reads without side effects. Code only runs from cartridge space or work
/// RAM; any other `pc` yields `0`, the core's value before open bus was
/// modelled.
fn prefetched_word(
    pc: u32,
    rom: &[u8],
    mapper: &Mapper,
    sram: &CartSram,
    eeprom: &Eeprom,
    work_ram: &[u8; 0x10000],
) -> OpenBus {
    let pc = pc & 0x00FF_FFFE;
    let cart_byte = |a: u32| {
        eeprom
            .read(a)
            .or_else(|| sram.read(a))
            .unwrap_or_else(|| rom_read_byte(rom, mapper, a))
    };
    let word = match bus::map_region(pc) {
        bus::BusRegion::CartridgeRom => u16::from_be_bytes([cart_byte(pc), cart_byte(pc | 1)]),
        bus::BusRegion::WorkRam => {
            let offset = bus::work_ram_offset(pc);
            u16::from_be_bytes([work_ram[offset], work_ram[offset | 1]])
        }
        _ => 0,
    };
    OpenBus::new(word)
}

/// Writes one byte to the 68000's 24-bit address space.
///
/// The write-side counterpart to [`read_68k_byte`] and the single source of
/// truth for 68000 byte-level write mapping, shared by [`CoreBus::write_byte`]
/// and the Z80's banked window. Like the read path it performs only flat field
/// access (never re-enters a CPU), so the Z80 banking to its own area
/// (`0xA00000`) or its control ports resolves sanely without recursion.
#[allow(clippy::too_many_arguments)]
fn write_68k_byte(
    addr: u32,
    val: u8,
    mapper: &mut Mapper,
    sram: &mut CartSram,
    eeprom: &mut Eeprom,
    work_ram: &mut [u8; 0x10000],
    port1: &mut ControllerPort,
    port2: &mut ControllerPort,
    z80_ram: &mut [u8; 0x2000],
    ym2612: &mut ym2612::Ym2612,
    psg: &mut psg::Psg,
    z80_bank: &mut u32,
    z80_arbiter: &mut Z80Arbiter,
    arb_tick: u64,
    z80_tick: u64,
    z80_cmd_trace: &mut Vec<(u64, u8)>,
    z80_driver_write_count: &mut u32,
    z80_driver_last_write_frame: &mut u64,
    trace: &mut AudioTraceCtx,
) {
    // SSF SRAM-enable register at 0xA130F1 (bit 0). Maps to `Unmapped` in
    // `bus::map_region`, so special-case it before the region match.
    if addr == SSF_SRAM_ENABLE_ADDR {
        sram.set_enabled(val & 0x01 != 0);
        return;
    }
    // SSF2 (Sega) bank-select registers at 0xA130F3..0xA130FF (odd). Also
    // `Unmapped`, so handle before the region match, exactly like the SRAM
    // toggle above.
    if mapper.write_bank_register(addr, val) {
        return;
    }
    match bus::map_region(addr) {
        bus::BusRegion::CartridgeRom => {
            // A serial-EEPROM write (I2C bit-bang) takes priority when the
            // address decodes to an EEPROM line; otherwise route into SRAM.
            // Anything else in the cartridge-ROM region is a dropped ROM write.
            if eeprom.write(addr, val) {
                return;
            }
            let _ = sram.write(addr, val);
        }
        bus::BusRegion::WorkRam => {
            let offset = bus::work_ram_offset(addr);
            work_ram[offset] = val;
        }
        bus::BusRegion::IoRegisters => {
            let reg = (addr & 0x1F) as u8;
            match reg {
                0x02 | 0x03 => port1.write_data(val),
                0x04 | 0x05 => port2.write_data(val),
                0x08 | 0x09 => port1.write_ctrl(val),
                0x0A | 0x0B => port2.write_ctrl(val),
                _ => {}
            }
        }
        bus::BusRegion::Z80Area => {
            let z80_addr = bus::m68k_z80_addr(addr);
            // Decoded exactly as the Z80's own bus decodes it, so a 68000 poking
            // 0xA06000 (bank) or 0xA07F11 (PSG) has the same effect as the Z80
            // writing 0x6000 / 0x7F11. Some games poke the PSG through this
            // window before the Z80 driver is running.
            match bus::z80_window_target(z80_addr) {
                bus::Z80WindowTarget::Ram(offset) => {
                    if z80_addr == 0x1FFF && z80_cmd_trace.len() < 100 {
                        z80_cmd_trace.push((trace.frame_count, val));
                    }
                    if z80_addr <= 0x00FF {
                        *z80_driver_write_count += 1;
                        *z80_driver_last_write_frame = trace.frame_count;
                    }
                    z80_ram[usize::from(offset)] = val;
                }
                bus::Z80WindowTarget::YmAddress(port) => ym2612.write_address(port, val),
                bus::Z80WindowTarget::YmData => trace.record_ym2612(ym2612, val),
                bus::Z80WindowTarget::BankRegister => {
                    *z80_bank = bus::shift_z80_bank_bit(*z80_bank, val);
                }
                bus::Z80WindowTarget::Psg => trace.record_psg(psg, val),
                bus::Z80WindowTarget::BankedWindow | bus::Z80WindowTarget::Unused => {}
            }
        }
        bus::BusRegion::ControlRegisters => {
            let reg = addr & 0xFFFF;
            match reg {
                // Both registers sit on D8, the even byte's bit 0; an odd byte
                // write does not reach them.
                _ if addr & 1 != 0 => {}
                0x1100..=0x11FF => z80_arbiter.write_busreq(val & 0x01 != 0, arb_tick, z80_tick),
                0x1200..=0x12FF => {
                    let assert = val & 0x01 == 0;
                    trace.drive_reset_line(ym2612, z80_arbiter, assert);
                    z80_arbiter.write_reset(assert);
                }
                _ => {}
            }
        }
        bus::BusRegion::Vdp => {
            let vdp_addr = addr & 0x1F;
            match vdp_addr {
                0x11 | 0x13 | 0x15 | 0x17 => trace.record_psg(psg, val),
                _ => {}
            }
        }
        _ => {}
    }
}

/// Bus wrapper that borrows non-CPU fields from [`GenesisCore`],
/// allowing the CPU executor to access memory without conflicting
/// with the mutable borrow of the CPU.
struct CoreBus<'a> {
    rom: &'a [u8],
    mapper: &'a mut Mapper,
    sram: &'a mut CartSram,
    eeprom: &'a mut Eeprom,
    work_ram: &'a mut Box<[u8; 0x10000]>,
    vdp: &'a mut Vdp,
    port1: &'a mut ControllerPort,
    port2: &'a mut ControllerPort,
    z80_ram: &'a mut Box<[u8; 0x2000]>,
    z80_bank: &'a mut u32,
    /// 68000 ⇄ Z80 bus arbitration state.
    z80_arbiter: &'a mut Z80Arbiter,
    /// Master tick the Z80 has been synchronised to (its next instruction
    /// boundary); sets the BUSACK latency of a BUSREQ written by this access.
    z80_tick: u64,
    /// 68000 accesses to the Z80 address space during this instruction; each
    /// costs a [`z80_arbiter::M68K_Z80_AREA_WAIT`] wait state.
    arbitration_waits: u32,
    ym2612: &'a mut ym2612::Ym2612,
    psg: &'a mut psg::Psg,
    z80_cmd_trace: &'a mut Vec<(u64, u8)>,
    z80_driver_write_count: &'a mut u32,
    z80_driver_last_write_frame: &'a mut u64,
    ym2612_timed_write_trace: &'a mut Vec<TimedYm2612Write>,
    psg_timed_write_trace: &'a mut Vec<TimedPsgWrite>,
    frame_count: u64,
    scanline: u16,
    master_tick: u64,
    /// Region-aware value returned by the 0xA10001 version register.
    version_reg: u8,
    /// Address of the 68000's next prefetch: the program counter after the
    /// instruction words fetched so far. Undriven reads return the word there
    /// (see [`OpenBus`]).
    prefetch_addr: u32,
    /// 68000 interrupt mask (SR bits 8-10) at the time this bus was built.
    ///
    /// Used to gate mid-line VDP raster recording: a VDP write issued while the
    /// CPU is inside a video-interrupt handler (level 4 HINT / level 6 VINT)
    /// executes during the blanking interval and applies to the whole line, so
    /// it is passed to the VDP as an untimed (`dot: None`) write. Only a
    /// mainline write (mask below 4) carries a real intra-line beam dot. In this
    /// emulator the HINT handler runs at the top of the next line's CPU budget
    /// via the ordinary per-instruction path (not the interrupt-delivery bus),
    /// so the interrupt mask — not the construction site — is the reliable
    /// discriminator that keeps per-line HINT raster effects line-granular.
    interrupt_mask: u8,
}

impl CoreBus<'_> {
    /// The value floating on the data bus for a read no device drives: the
    /// word the 68000 prefetched from [`CoreBus::prefetch_addr`].
    fn open_bus(&self) -> OpenBus {
        prefetched_word(
            self.prefetch_addr,
            self.rom,
            self.mapper,
            self.sram,
            self.eeprom,
            self.work_ram,
        )
    }

    /// Starts an access that may fall in Z80 space (`0xA00000..=0xA0FFFF`).
    ///
    /// Returns `false` if it does and the 68000 does not hold the Z80's bus:
    /// no device answers, so reads see open bus and writes are lost.
    /// Otherwise a Z80-space access costs a
    /// [`z80_arbiter::M68K_Z80_AREA_WAIT`] wait state.
    fn begin_z80_area_access(&mut self, addr: u32) -> bool {
        if bus::map_region(addr) != bus::BusRegion::Z80Area {
            return true;
        }
        let open = self.z80_arbiter.m68k_access_open();
        self.arbitration_waits += u32::from(open);
        open
    }

    fn write_ym2612_data(&mut self, value: u8) {
        let (port, addr) = self.ym2612.latched_register();
        self.ym2612_timed_write_trace.push(TimedYm2612Write {
            master_tick: self.master_tick,
            frame: self.frame_count,
            scanline: self.scanline,
            port,
            addr,
            value,
        });
        self.ym2612.write_data_at(value, self.master_tick);
    }

    /// Writes the PSG and records it in the timed trace the audio renderer
    /// replays (an untraced write changes the PSG state but is never heard).
    fn write_psg(&mut self, value: u8) {
        self.psg_timed_write_trace.push(TimedPsgWrite {
            master_tick: self.master_tick,
            frame: self.frame_count,
            scanline: self.scanline,
            value,
        });
        self.psg.write(value);
    }
}

impl Bus for CoreBus<'_> {
    fn tas_writes_back(&self) -> bool {
        false
    }

    fn read_byte(&mut self, addr: u32) -> u8 {
        if !self.begin_z80_area_access(addr) {
            return self.open_bus().byte(addr);
        }
        read_68k_byte(
            addr,
            self.rom,
            self.mapper,
            self.sram,
            self.eeprom,
            self.work_ram,
            self.vdp,
            self.port1,
            self.port2,
            self.z80_ram,
            self.ym2612,
            self.z80_arbiter.busreq_status_bit(self.master_tick),
            self.master_tick,
            self.version_reg,
            Some(self.prefetch_addr),
        )
    }

    fn fetch_word(&mut self, addr: u32) -> u16 {
        let word = self.read_word(addr);
        self.prefetch_addr = addr.wrapping_add(2);
        word
    }

    fn read_word(&mut self, addr: u32) -> u16 {
        if !self.begin_z80_area_access(addr) {
            return self.open_bus().word();
        }
        match bus::map_region(addr) {
            bus::BusRegion::CartridgeRom => {
                // Each byte lane may be backed by the EEPROM SDA-out line, SRAM
                // (when mapped in), or ROM.
                let hi = self
                    .eeprom
                    .read(addr)
                    .or_else(|| self.sram.read(addr))
                    .unwrap_or_else(|| rom_read_byte(self.rom, self.mapper, addr));
                let lo = self
                    .eeprom
                    .read(addr.wrapping_add(1))
                    .or_else(|| self.sram.read(addr.wrapping_add(1)))
                    .unwrap_or_else(|| rom_read_byte(self.rom, self.mapper, addr.wrapping_add(1)));
                (u16::from(hi) << 8) | u16::from(lo)
            }
            bus::BusRegion::WorkRam => {
                let offset = bus::work_ram_offset(addr);
                let hi = u16::from(self.work_ram[offset]);
                let lo = u16::from(self.work_ram[offset | 1]);
                (hi << 8) | lo
            }
            bus::BusRegion::IoRegisters => {
                let reg = (addr & 0x1F) as u8;
                let val = match reg {
                    0x00 | 0x01 => self.version_reg, // Version register (region-aware)
                    0x02 | 0x03 => self.port1.read_data(),
                    0x04 | 0x05 => self.port2.read_data(),
                    0x08 | 0x09 => self.port1.read_ctrl(),
                    0x0A | 0x0B => self.port2.read_ctrl(),
                    _ => 0,
                };
                u16::from(val)
            }
            bus::BusRegion::Z80Area => {
                let z80_addr = bus::m68k_z80_addr(addr);
                match z80_addr {
                    // The Z80 bus is 8 bits wide: a word read sees the even
                    // byte on both halves.
                    0x0000..=0x3FFF => {
                        let byte = self.z80_ram[usize::from(z80_addr & 0x1FFF)];
                        u16::from_be_bytes([byte, byte])
                    }
                    // One 8-bit access: both halves carry the byte read.
                    0x4000..=0x5FFF => {
                        u16::from(
                            self.ym2612
                                .status_at((z80_addr & 3) as u8, self.master_tick),
                        ) * 0x0101
                    }
                    _ => 0xFFFF,
                }
            }
            bus::BusRegion::ControlRegisters => {
                // Z80 BUSREQ status word for 0xA11100. The status bit is the
                // high byte's bit 0 (word bit 8, 0x0100): 0 = bus granted to the
                // 68000, 1 = Z80 still owns the bus. Mask with `& 0xFFFF` to match
                // the write path — a `& 0x01FF` mask maps 0xA11100 to offset 0x100
                // (never 0x00), which used to drop the read to the fallback so the
                // status always read "granted/taken" and SGDK hung on release.
                let reg = addr & 0xFFFF;
                match reg {
                    0x1100..=0x11FF => self
                        .open_bus()
                        .busack_word(self.z80_arbiter.busreq_status_bit(self.master_tick)),
                    _ => self.open_bus().word(),
                }
            }
            bus::BusRegion::Vdp => {
                let vdp_addr = addr & 0x1F;
                match vdp_addr {
                    0x00 | 0x02 => self.vdp.read_data(),
                    0x04 | 0x06 => {
                        let floating = self.open_bus();
                        vdp_status_word(self.vdp, floating)
                    }
                    0x08 | 0x0A | 0x0C | 0x0E => {
                        // Beam position within the current scanline, in master
                        // ticks. `master_tick` runs on the audio/master-tick
                        // timeline whose per-line start (`scanline_start_tick =
                        // audio_master_tick`) is always an exact multiple of
                        // MASTER_TICKS_PER_LINE_H40, so `master_tick % line`
                        // yields the intra-line offset (0..line-1). HV reads
                        // happen at 68000 instruction boundaries while the
                        // scheduler is still below the line boundary, so the
                        // offset is always in range — no clamp is needed here
                        // (read_hv_counter clamps defensively regardless).
                        // Granularity is therefore per-instruction, which is
                        // acceptable for HV-based RNG / raster timing.
                        let line_offset = self.master_tick % MASTER_TICKS_PER_LINE_H40;
                        self.vdp.read_hv_counter(line_offset)
                    }
                    _ => self.open_bus().word(),
                }
            }
            bus::BusRegion::CartridgeExtended | bus::BusRegion::Unmapped => self.open_bus().word(),
        }
    }

    fn write_byte(&mut self, addr: u32, val: u8) {
        if !self.begin_z80_area_access(addr) {
            return;
        }
        // The VDP's 16-bit data and control ports see a byte write on both
        // halves of the bus.
        if bus::map_region(addr) == bus::BusRegion::Vdp && addr & 0x1C <= 0x04 {
            self.write_word(addr & !1, u16::from_be_bytes([val, val]));
            return;
        }
        let mut trace = AudioTraceCtx {
            ym2612_timed_write_trace: &mut *self.ym2612_timed_write_trace,
            psg_timed_write_trace: &mut *self.psg_timed_write_trace,
            frame_count: self.frame_count,
            scanline: self.scanline,
            master_tick: self.master_tick,
        };
        write_68k_byte(
            addr,
            val,
            self.mapper,
            self.sram,
            self.eeprom,
            self.work_ram,
            self.port1,
            self.port2,
            self.z80_ram,
            self.ym2612,
            self.psg,
            self.z80_bank,
            self.z80_arbiter,
            self.master_tick,
            self.z80_tick,
            self.z80_cmd_trace,
            self.z80_driver_write_count,
            self.z80_driver_last_write_frame,
            &mut trace,
        );
    }

    fn write_word(&mut self, addr: u32, val: u16) {
        if !self.begin_z80_area_access(addr) {
            return;
        }
        // SSF SRAM-enable register: a word write to 0xA130F0 delivers the
        // control bit in its low byte (0xA130F1). Handle before the region match.
        if addr == SSF_SRAM_ENABLE_ADDR & !1 || addr == SSF_SRAM_ENABLE_ADDR {
            self.sram.set_enabled((val as u8) & 0x01 != 0);
            return;
        }
        // SSF2 bank-select word write: a word to the even base 0xA130F2/F4/...
        // (or the odd register itself) carries the bank index in its low byte,
        // targeting the odd register. Handle before the region match.
        if self.mapper.write_bank_register(addr | 1, val as u8) {
            return;
        }
        match bus::map_region(addr) {
            bus::BusRegion::CartridgeRom => {
                // Route word writes to the EEPROM (I2C bit-bang) when the lane
                // decodes to it, else into SRAM (per byte lane).
                let hi = (val >> 8) as u8;
                let lo = val as u8;
                if !self.eeprom.write(addr, hi) {
                    let _ = self.sram.write(addr, hi);
                }
                if !self.eeprom.write(addr.wrapping_add(1), lo) {
                    let _ = self.sram.write(addr.wrapping_add(1), lo);
                }
            }
            bus::BusRegion::WorkRam => {
                let offset = bus::work_ram_offset(addr);
                self.work_ram[offset] = (val >> 8) as u8;
                self.work_ram[offset | 1] = val as u8;
            }
            bus::BusRegion::Vdp => {
                let vdp_addr = addr & 0x1F;
                // Intra-line beam dot for mid-line raster recording. A write
                // issued from inside a video-interrupt handler (level 4 HINT /
                // level 6 VINT) runs during blanking and applies to the whole
                // line, so it is recorded as untimed (`None`, line-granular);
                // only a mainline active-display write carries a real beam dot.
                // The linear offset→dot map ignores the hblank porch; the
                // accurate dot-with-jump model is `read_hv_counter` (see
                // `dot_from_line_offset`).
                let dot = if self.interrupt_mask >= 4 {
                    None
                } else {
                    let offset = self.master_tick % MASTER_TICKS_PER_LINE_H40;
                    Some(self.vdp.dot_from_line_offset(offset))
                };
                match vdp_addr {
                    // The FIFO-full stall this write may incur is accumulated
                    // inside the VDP (`pending_write_stall`) and charged to the
                    // 68000 by the core after the instruction (see `step_cpu_at`).
                    0x00 | 0x02 => {
                        self.vdp.write_data(val, dot);
                    }
                    0x04 | 0x06 => self.vdp.write_control(val, dot),
                    0x10 | 0x12 | 0x14 | 0x16 => {
                        // PSG port (write low byte). Recorded in the timed trace
                        // like a byte write, or the audio renderer never hears it.
                        self.write_psg(val as u8);
                    }
                    _ => {}
                }
            }
            bus::BusRegion::IoRegisters => {
                let reg = (addr & 0x1F) as u8;
                let lo = val as u8;
                match reg {
                    0x02 | 0x03 => self.port1.write_data(lo),
                    0x04 | 0x05 => self.port2.write_data(lo),
                    0x08 | 0x09 => self.port1.write_ctrl(lo),
                    0x0A | 0x0B => self.port2.write_ctrl(lo),
                    _ => {}
                }
            }
            bus::BusRegion::Z80Area => {
                let z80_addr = bus::m68k_z80_addr(addr);
                match bus::z80_window_target(z80_addr) {
                    bus::Z80WindowTarget::Ram(offset) => {
                        if z80_addr <= 0x00FF {
                            *self.z80_driver_write_count += 1;
                            *self.z80_driver_last_write_frame = self.frame_count;
                        }
                        // The low byte never reaches the 8-bit Z80 bus.
                        self.z80_ram[usize::from(offset)] = bus::z80_window_word_byte(val);
                    }
                    // The YM2612, bank register and PSG take one byte per
                    // access: the even (high) byte that the 8-bit Z80 bus
                    // carries (F27). An even address is always an address port.
                    bus::Z80WindowTarget::YmAddress(port) => {
                        self.ym2612
                            .write_address(port, bus::z80_window_word_byte(val));
                    }
                    bus::Z80WindowTarget::YmData => {
                        self.write_ym2612_data(bus::z80_window_word_byte(val));
                    }
                    bus::Z80WindowTarget::BankRegister => {
                        *self.z80_bank =
                            bus::shift_z80_bank_bit(*self.z80_bank, bus::z80_window_word_byte(val));
                    }
                    bus::Z80WindowTarget::Psg => self.write_psg(bus::z80_window_word_byte(val)),
                    bus::Z80WindowTarget::BankedWindow | bus::Z80WindowTarget::Unused => {}
                }
            }
            bus::BusRegion::ControlRegisters => {
                // 0xA11100 = Z80 bus request, 0xA11200 = Z80 reset
                let reg = addr & 0xFFFF;
                match reg {
                    0x1100..=0x11FF => self.z80_arbiter.write_busreq(
                        (val >> 8) & 0x01 != 0,
                        self.master_tick,
                        self.z80_tick,
                    ),
                    0x1200..=0x12FF => {
                        let assert = (val >> 8) & 0x01 == 0;
                        AudioTraceCtx {
                            ym2612_timed_write_trace: &mut *self.ym2612_timed_write_trace,
                            psg_timed_write_trace: &mut *self.psg_timed_write_trace,
                            frame_count: self.frame_count,
                            scanline: self.scanline,
                            master_tick: self.master_tick,
                        }
                        .drive_reset_line(
                            self.ym2612,
                            self.z80_arbiter,
                            assert,
                        );
                        self.z80_arbiter.write_reset(assert);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Bus wrapper for Z80 access to the Genesis sound subsystem.
///
/// Used in [`GenesisCore::sync_z80_to`] to give the Z80 access
/// to its RAM, banked 68K ROM, YM2612, and PSG.
struct Z80Bus<'a> {
    z80_ram: &'a mut Box<[u8; 0x2000]>,
    rom: &'a [u8],
    mapper: &'a mut Mapper,
    sram: &'a mut CartSram,
    eeprom: &'a mut Eeprom,
    // Fields backing the banked 0x8000-0xFFFF window's view of full 68000 space.
    work_ram: &'a mut Box<[u8; 0x10000]>,
    // `&mut` so a status read through the banked window applies the hardware
    // read-to-clear side effect (sprite overflow/collision flags).
    vdp: &'a mut Vdp,
    port1: &'a mut ControllerPort,
    port2: &'a mut ControllerPort,
    z80_bank: &'a mut u32,
    /// 68000 ⇄ Z80 bus arbitration state.
    z80_arbiter: &'a mut Z80Arbiter,
    /// Z80 accesses to the 68000 bus through the banked window during this
    /// instruction; each stalls both CPUs (see [`z80_arbiter`] penalties).
    arbitration_waits: u32,
    ym2612: &'a mut ym2612::Ym2612,
    psg: &'a mut psg::Psg,
    z80_cmd_trace: &'a mut Vec<(u64, u8)>,
    z80_driver_write_count: &'a mut u32,
    z80_driver_last_write_frame: &'a mut u64,
    ym2612_timed_write_trace: &'a mut Vec<TimedYm2612Write>,
    psg_timed_write_trace: &'a mut Vec<TimedPsgWrite>,
    frame_count: u64,
    scanline: u16,
    master_tick: u64,
    /// Region-aware value returned by the 0xA10001 version register.
    version_reg: u8,
}

impl Z80Bus<'_> {
    /// Reads the VDP ports (Z80 `0x7F00..=0x7F1F`, or through the bank window).
    /// Lines the VDP does not drive read as 1.
    fn read_vdp(&mut self, addr: u32) -> u8 {
        let line_offset = self.master_tick % MASTER_TICKS_PER_LINE_H40;
        read_vdp_byte(self.vdp, addr, line_offset, OpenBus::new(0xFFFF))
    }

    /// Writes the VDP ports. The data and control ports are 16 bits wide and
    /// see the byte on both halves; the PSG answers at odd addresses.
    fn write_vdp(&mut self, addr: u32, val: u8) {
        let word = u16::from_be_bytes([val, val]);
        match addr & 0x1C {
            0x00 => {
                self.vdp.write_data(word, None);
            }
            0x04 => self.vdp.write_control(word, None),
            0x10 | 0x14 if addr & 1 != 0 => self.write_psg(val),
            _ => {}
        }
    }

    /// The 68000 address the bank register and a `0x8000..=0xFFFF` Z80 address
    /// select: the register holds A15-A23.
    const fn banked_addr(&self, addr: u16) -> u32 {
        (*self.z80_bank | (addr & 0x7FFF) as u32) & bus::ADDRESS_MASK
    }

    fn write_ym2612_data(&mut self, value: u8) {
        let (port, addr) = self.ym2612.latched_register();
        self.ym2612_timed_write_trace.push(TimedYm2612Write {
            master_tick: self.master_tick,
            frame: self.frame_count,
            scanline: self.scanline,
            port,
            addr,
            value,
        });
        self.ym2612.write_data_at(value, self.master_tick);
    }

    fn write_psg(&mut self, value: u8) {
        self.psg_timed_write_trace.push(TimedPsgWrite {
            master_tick: self.master_tick,
            frame: self.frame_count,
            scanline: self.scanline,
            value,
        });
        self.psg.write(value);
    }
}

impl z80::execute::Bus for Z80Bus<'_> {
    fn read_byte(&mut self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x1FFF => self.z80_ram[addr as usize],
            0x2000..=0x3FFF => self.z80_ram[(addr & 0x1FFF) as usize],
            0x4000..=0x5FFF => self.ym2612.status_at((addr & 3) as u8, self.master_tick),
            0x7F00..=0x7F1F => {
                self.arbitration_waits += 1;
                self.read_vdp(u32::from(addr))
            }
            0x8000..=0xFFFF => {
                self.arbitration_waits += 1;
                // Banked window into the full 68000 24-bit address space.
                // The bank register supplies bits 15-23; addr supplies bits 0-14.
                // Real hardware routes this through the 68000 bus (ROM, VDP,
                // I/O, ...), not just cartridge ROM.
                let bus_addr = self.banked_addr(addr);
                match bus::map_region(bus_addr) {
                    bus::BusRegion::Vdp => return self.read_vdp(bus_addr),
                    // The Z80 can write work RAM but not read it, and it cannot
                    // reach its own space or the bus controller from here.
                    bus::BusRegion::WorkRam
                    | bus::BusRegion::Z80Area
                    | bus::BusRegion::ControlRegisters => return 0xFF,
                    _ => {}
                }
                read_68k_byte(
                    bus_addr,
                    self.rom,
                    self.mapper,
                    self.sram,
                    self.eeprom,
                    self.work_ram,
                    self.vdp,
                    self.port1,
                    self.port2,
                    self.z80_ram,
                    self.ym2612,
                    self.z80_arbiter.busreq_status_bit(self.master_tick),
                    self.master_tick,
                    self.version_reg,
                    None,
                )
            }
            _ => 0xFF,
        }
    }

    fn write_byte(&mut self, addr: u16, val: u8) {
        match bus::z80_window_target(addr) {
            bus::Z80WindowTarget::Ram(offset) => self.z80_ram[usize::from(offset)] = val,
            bus::Z80WindowTarget::YmAddress(port) => self.ym2612.write_address(port, val),
            bus::Z80WindowTarget::YmData => self.write_ym2612_data(val),
            bus::Z80WindowTarget::BankRegister => {
                // Bank register: shift in one bit at a time (bit 0 of val),
                // 9 bits forming bits 15-23 of the ROM address.
                *self.z80_bank = bus::shift_z80_bank_bit(*self.z80_bank, val);
            }
            bus::Z80WindowTarget::Psg => {
                self.arbitration_waits += 1;
                if addr <= 0x7F1F {
                    self.write_vdp(u32::from(addr), val);
                }
            }
            bus::Z80WindowTarget::BankedWindow => {
                self.arbitration_waits += 1;
                // Banked window into the full 68000 24-bit address space. Writes
                // reach work RAM, VDP/PSG, I/O and Z80 control regs just like a
                // 68000 access (drivers that bank to work RAM were previously
                // dropped). write_68k_byte only touches flat state, so banking to
                // the Z80 area or control ports cannot recurse.
                let bus_addr = self.banked_addr(addr);
                match bus::map_region(bus_addr) {
                    bus::BusRegion::Vdp => return self.write_vdp(bus_addr, val),
                    // The Z80 cannot reach its own space from here.
                    bus::BusRegion::Z80Area => return,
                    _ => {}
                }
                let mut trace = AudioTraceCtx {
                    ym2612_timed_write_trace: &mut *self.ym2612_timed_write_trace,
                    psg_timed_write_trace: &mut *self.psg_timed_write_trace,
                    frame_count: self.frame_count,
                    scanline: self.scanline,
                    master_tick: self.master_tick,
                };
                write_68k_byte(
                    bus_addr,
                    val,
                    self.mapper,
                    self.sram,
                    self.eeprom,
                    self.work_ram,
                    self.port1,
                    self.port2,
                    self.z80_ram,
                    self.ym2612,
                    self.psg,
                    self.z80_bank,
                    self.z80_arbiter,
                    self.master_tick,
                    self.master_tick,
                    self.z80_cmd_trace,
                    self.z80_driver_write_count,
                    self.z80_driver_last_write_frame,
                    &mut trace,
                );
            }
            bus::Z80WindowTarget::Unused => {}
        }
    }

    fn read_port(&mut self, _port: u16) -> u8 {
        0xFF
    }

    fn write_port(&mut self, _port: u16, _val: u8) {}
}

impl Default for GenesisCore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
// Audio tests assert bit-exact float output, and their render helpers take an
// `AudioOutputConfig` by value the same way the public API does.
#[allow(clippy::float_cmp, clippy::large_types_passed_by_value)]
mod tests {
    mod arbitration;
    mod bus_access;
    mod device_memory;
    mod interrupts;
    mod open_bus;
    mod save_state;
    mod scanlines;
    mod sound_chips;
    use super::*;
    use crate::scheduler::MASTER_CLOCK_PAL;
    use crate::z80::execute::Bus as _;

    /// A core whose 68000 holds the Z80's bus, with the Z80 out of reset.
    fn core_holding_z80_bus() -> GenesisCore {
        let mut core = GenesisCore::new();
        core.z80_arbiter = Z80Arbiter::from_parts(true, false, 0, false);
        core
    }

    fn core_bus_with_master_tick(core: &mut GenesisCore, master_tick: u64) -> CoreBus<'_> {
        let scanline = core.vdp.scanline();
        let version_reg = core.version_register_byte();
        CoreBus {
            rom: &core.rom,
            mapper: &mut core.mapper,
            sram: &mut core.sram,
            eeprom: &mut core.eeprom,
            work_ram: &mut core.work_ram,
            vdp: &mut core.vdp,
            port1: &mut core.port1,
            port2: &mut core.port2,
            z80_ram: &mut core.z80_ram,
            z80_bank: &mut core.z80_bank,
            z80_arbiter: &mut core.z80_arbiter,
            z80_tick: core.z80_tick,
            arbitration_waits: 0,
            ym2612: &mut core.ym2612,
            psg: &mut core.psg,
            z80_cmd_trace: &mut core.z80_cmd_trace,
            z80_driver_write_count: &mut core.z80_driver_write_count,
            z80_driver_last_write_frame: &mut core.z80_driver_last_write_frame,
            ym2612_timed_write_trace: &mut core.ym2612_timed_write_trace,
            psg_timed_write_trace: &mut core.psg_timed_write_trace,
            frame_count: core.frame_count,
            scanline,
            master_tick,
            version_reg,
            prefetch_addr: core.cpu.pc,
            interrupt_mask: core.cpu.sr.interrupt_mask(),
        }
    }

    fn z80_bus_with_master_tick(core: &mut GenesisCore, master_tick: u64) -> Z80Bus<'_> {
        let scanline = core.vdp.scanline();
        let version_reg = core.version_register_byte();
        Z80Bus {
            z80_ram: &mut core.z80_ram,
            rom: &core.rom,
            mapper: &mut core.mapper,
            sram: &mut core.sram,
            eeprom: &mut core.eeprom,
            work_ram: &mut core.work_ram,
            vdp: &mut core.vdp,
            port1: &mut core.port1,
            port2: &mut core.port2,
            z80_bank: &mut core.z80_bank,
            z80_arbiter: &mut core.z80_arbiter,
            arbitration_waits: 0,
            ym2612: &mut core.ym2612,
            psg: &mut core.psg,
            z80_cmd_trace: &mut core.z80_cmd_trace,
            z80_driver_write_count: &mut core.z80_driver_write_count,
            z80_driver_last_write_frame: &mut core.z80_driver_last_write_frame,
            ym2612_timed_write_trace: &mut core.ym2612_timed_write_trace,
            psg_timed_write_trace: &mut core.psg_timed_write_trace,
            frame_count: core.frame_count,
            scanline,
            master_tick,
            version_reg,
        }
    }

    fn write_ym_reg(ym: &mut ym2612::Ym2612, bank: u8, addr: u8, val: u8) {
        ym.write_address(bank, addr);
        ym.write_data(val);
    }

    fn configure_two_op_fm_tone(ym: &mut ym2612::Ym2612) {
        // Match the test-harness two-op FM probe: algorithm 4, op1->op2 pair active.
        write_ym_reg(ym, 0, 0xB0, 0x04);
        write_ym_reg(ym, 0, 0xB4, 0xC0);

        write_ym_reg(ym, 0, 0x40, 127);
        write_ym_reg(ym, 0, 0x44, 127);
        write_ym_reg(ym, 0, 0x48, 127);
        write_ym_reg(ym, 0, 0x4C, 127);

        write_ym_reg(ym, 0, 0x30, 0x01);
        write_ym_reg(ym, 0, 0x40, 0x00);
        write_ym_reg(ym, 0, 0x50, 31);
        write_ym_reg(ym, 0, 0x60, 0x00);
        write_ym_reg(ym, 0, 0x70, 0x00);
        write_ym_reg(ym, 0, 0x80, 0x0F);

        write_ym_reg(ym, 0, 0x38, 0x01);
        write_ym_reg(ym, 0, 0x48, 0x00);
        write_ym_reg(ym, 0, 0x58, 31);
        write_ym_reg(ym, 0, 0x68, 0x00);
        write_ym_reg(ym, 0, 0x78, 0x00);
        write_ym_reg(ym, 0, 0x88, 0x0F);

        write_ym_reg(ym, 0, 0xA4, (4 << 3) | ((653 >> 8) as u8 & 0x07));
        write_ym_reg(ym, 0, 0xA0, (653 % 256) as u8);
        write_ym_reg(ym, 0, 0x28, 0x30);
    }

    fn cross_correlation(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        if n == 0 {
            return 0.0;
        }

        let mean_a: f64 = a[..n].iter().map(|&x| f64::from(x)).sum::<f64>() / n as f64;
        let mean_b: f64 = b[..n].iter().map(|&x| f64::from(x)).sum::<f64>() / n as f64;

        let mut cov = 0.0f64;
        let mut var_a = 0.0f64;
        let mut var_b = 0.0f64;

        for i in 0..n {
            let da = f64::from(a[i]) - mean_a;
            let db = f64::from(b[i]) - mean_b;
            cov += da * db;
            var_a += da * da;
            var_b += db * db;
        }

        if var_a < 1e-12 || var_b < 1e-12 {
            return 0.0;
        }

        (cov / (var_a * var_b).sqrt()) as f32
    }

    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }

        let sum_sq: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
        (sum_sq / samples.len() as f64).sqrt() as f32
    }

    fn render_reference_fm_audio(sample_count: usize) -> Vec<f32> {
        const YM_NATIVE_RATE: f64 = 7_670_454.0 / 144.0;
        const OUTPUT_RATE: f64 = 44_100.0;

        let mut ym = ym2612::Ym2612::new();
        configure_two_op_fm_tone(&mut ym);

        let ym_ratio = YM_NATIVE_RATE / OUTPUT_RATE;
        let mut ym_phase = 0.0f64;
        let mut left_lpf = FirstOrderLowPassFilter::new(YM_LPF_B0, YM_LPF_B1, YM_LPF_A1);
        let mut right_lpf = FirstOrderLowPassFilter::new(YM_LPF_B0, YM_LPF_B1, YM_LPF_A1);
        let mut output = Vec::with_capacity(sample_count * 2);

        for _ in 0..sample_count {
            ym_phase += ym_ratio;
            let mut left_acc = 0.0f64;
            let mut right_acc = 0.0f64;
            let mut ym_count = 0u32;

            while ym_phase >= 1.0 {
                ym_phase -= 1.0;
                let (l, r) = ym.output_sample();
                left_acc += f64::from(left_lpf.filter(l));
                right_acc += f64::from(right_lpf.filter(r));
                ym_count += 1;
            }

            let (left, right) = if ym_count > 0 {
                (
                    (left_acc / f64::from(ym_count)) as f32,
                    (right_acc / f64::from(ym_count)) as f32,
                )
            } else {
                (left_lpf.last_output(), right_lpf.last_output())
            };

            output.push(left);
            output.push(right);
        }

        output
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()))
    }

    /// Fraction of samples at or above a near-full-scale magnitude threshold.
    fn clipped_fraction(samples: &[f32], threshold: f32) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let clipped = samples.iter().filter(|&&s| s.abs() >= threshold).count();
        clipped as f32 / samples.len() as f32
    }

    /// Configures one YM channel as a loud sustained tone: algorithm 7 (all four
    /// operators are carriers), max volume (TL 0), fast attack, no decay, hard-panned
    /// to both outputs.
    fn configure_loud_channel(ym: &mut ym2612::Ym2612, bank: u8, ch: u8, fnum: u16, block: u8) {
        write_ym_reg(ym, bank, 0xB0 + ch, 0x07); // algorithm 7, feedback 0
        write_ym_reg(ym, bank, 0xB4 + ch, 0xC0); // left + right enabled
        for op in [0x00u8, 0x04, 0x08, 0x0C] {
            let reg = ch + op;
            write_ym_reg(ym, bank, 0x30 + reg, 0x01); // detune 0, multiple 1
            write_ym_reg(ym, bank, 0x40 + reg, 0x00); // total level 0 (loudest)
            write_ym_reg(ym, bank, 0x50 + reg, 0x1F); // attack rate 31
            write_ym_reg(ym, bank, 0x60 + reg, 0x00); // decay rate 0
            write_ym_reg(ym, bank, 0x70 + reg, 0x00); // sustain rate 0
            write_ym_reg(ym, bank, 0x80 + reg, 0x00); // sustain level 0, release 0
        }
        write_ym_reg(
            ym,
            bank,
            0xA4 + ch,
            (block << 3) | ((fnum >> 8) as u8 & 0x07),
        );
        write_ym_reg(ym, bank, 0xA0 + ch, (fnum & 0xFF) as u8);
    }

    /// Loud, dense representative patch: four simultaneous algorithm-7 channels at
    /// distinct pitches (16 carriers summed), all keyed on and hard-panned centre.
    fn configure_loud_patch(ym: &mut ym2612::Ym2612) {
        configure_loud_channel(ym, 0, 0, 617, 4);
        configure_loud_channel(ym, 0, 1, 800, 4);
        configure_loud_channel(ym, 0, 2, 1000, 4);
        configure_loud_channel(ym, 1, 0, 1083, 4);
        // Key on all four operators of channels 1, 2, 3 (bank 0) and 4 (bank 1).
        for code in [0x00u8, 0x01, 0x02, 0x04] {
            write_ym_reg(ym, 0, 0x28, 0xF0 | code);
        }
    }

    /// Renders the loud patch through the full live output chain under `config`,
    /// returning the interleaved stereo output buffer (post soft limiter).
    fn render_loud_patch(config: AudioOutputConfig, stereo_pairs: usize) -> Vec<f32> {
        let mut core = GenesisCore::new();
        core.audio_output_config = config;
        core.rebuild_audio_output_pipeline();
        configure_loud_patch(&mut core.audio_ym2612);
        while core.audio_buffer.len() < stereo_pairs * 2 {
            core.collect_audio_samples();
        }
        core.audio_buffer.clone()
    }

    /// Configures one YM channel as a sustained algorithm-7 tone (four carriers)
    /// at a given total-level attenuation, keyed on and panned centre. Unlike
    /// `configure_loud_channel` (which hard-codes TL 0), this takes a realistic
    /// music-level TL so a dense multi-channel mix can be modelled.
    fn configure_music_channel(
        ym: &mut ym2612::Ym2612,
        bank: u8,
        ch: u8,
        fnum: u16,
        block: u8,
        tl: u8,
    ) {
        write_ym_reg(ym, bank, 0xB0 + ch, 0x07); // algorithm 7, feedback 0
        write_ym_reg(ym, bank, 0xB4 + ch, 0xC0); // left + right enabled
        for op in [0x00u8, 0x04, 0x08, 0x0C] {
            let reg = ch + op;
            write_ym_reg(ym, bank, 0x30 + reg, 0x01); // detune 0, multiple 1
            write_ym_reg(ym, bank, 0x40 + reg, tl); // total level
            write_ym_reg(ym, bank, 0x50 + reg, 0x1F); // attack rate 31
            write_ym_reg(ym, bank, 0x60 + reg, 0x00); // decay rate 0
            write_ym_reg(ym, bank, 0x70 + reg, 0x00); // sustain rate 0
            write_ym_reg(ym, bank, 0x80 + reg, 0x00); // sustain level 0, release 0
        }
        write_ym_reg(
            ym,
            bank,
            0xA4 + ch,
            (block << 3) | ((fnum >> 8) as u8 & 0x07),
        );
        write_ym_reg(ym, bank, 0xA0 + ch, (fnum & 0xFF) as u8);
    }

    /// Dense representative music patch: five simultaneous FM channels (channels
    /// 1-5) at a realistic loud-music total level, plus channel 6 running the DAC
    /// for drums. Returns nothing; the caller drives the DAC drum pattern.
    fn configure_dense_music_patch(ym: &mut ym2612::Ym2612, tl: u8) {
        // Channels 1-3 (bank 0) and 4-5 (bank 1) as FM voices at distinct pitches.
        configure_music_channel(ym, 0, 0, 617, 4, tl);
        configure_music_channel(ym, 0, 1, 733, 4, tl);
        configure_music_channel(ym, 0, 2, 872, 4, tl);
        configure_music_channel(ym, 1, 0, 1036, 4, tl);
        configure_music_channel(ym, 1, 1, 1232, 3, tl);
        // Key on the five FM channels (codes 0/1/2 = bank 0, 4/5 = bank 1).
        for code in [0x00u8, 0x01, 0x02, 0x04, 0x05] {
            write_ym_reg(ym, 0, 0x28, 0xF0 | code);
        }
        // Channel 6 (bank 1 ch 2): DAC drums, panned centre.
        write_ym_reg(ym, 1, 0xB6, 0xC0); // ch6 L+R
        write_ym_reg(ym, 0, 0x2B, 0x80); // DAC enable
        write_ym_reg(ym, 0, 0x2A, 0x80); // DAC mid (0x80 -> value 0)
    }

    /// Sparse SFX-like patch: a single FM channel (channel 1), keyed on centre.
    fn configure_sparse_sfx_patch(ym: &mut ym2612::Ym2612, tl: u8) {
        configure_music_channel(ym, 0, 0, 872, 4, tl);
        write_ym_reg(ym, 0, 0x28, 0xF0);
    }

    /// Renders `pairs` stereo output pairs of the dense music patch through the
    /// full live output chain under `config`, injecting a drum-like DAC pattern on
    /// channel 6 between scanline batches. Returns the interleaved output buffer.
    fn render_dense_music(config: AudioOutputConfig, pairs: usize, tl: u8) -> Vec<f32> {
        let mut core = GenesisCore::new();
        core.audio_output_config = config;
        core.rebuild_audio_output_pipeline();
        configure_dense_music_patch(&mut core.audio_ym2612, tl);

        // Drum: a decaying square burst re-triggered every `beat` scanline batches.
        let beat = 64usize;
        let mut batch = 0usize;
        while core.audio_buffer.len() < pairs * 2 {
            let pos = batch % beat;
            let env = 120.0 * (-4.0 * pos as f32 / beat as f32).exp();
            let sign = if batch.is_multiple_of(2) { 1.0 } else { -1.0 };
            let dac = (0x80i32 + (sign * env) as i32).clamp(0, 255) as u8;
            write_ym_reg(&mut core.audio_ym2612, 0, 0x2A, dac);
            core.collect_audio_samples();
            batch += 1;
        }
        core.audio_buffer.clone()
    }

    /// Renders `pairs` stereo output pairs of the sparse SFX patch.
    fn render_sparse_sfx(config: AudioOutputConfig, pairs: usize, tl: u8) -> Vec<f32> {
        let mut core = GenesisCore::new();
        core.audio_output_config = config;
        core.rebuild_audio_output_pipeline();
        configure_sparse_sfx_patch(&mut core.audio_ym2612, tl);
        while core.audio_buffer.len() < pairs * 2 {
            core.collect_audio_samples();
        }
        core.audio_buffer.clone()
    }

    /// Fraction of samples whose *pre-limiter* magnitude exceeds `threshold`. The
    /// pre-limiter chain is linear in `master_gain`, so render at a tiny gain (well
    /// below the knee, where `soft_limit` is the identity) and scale the recorded
    /// output back up to the real gain to recover the pre-limiter signal.
    fn prelimiter_over_fraction(
        render: &dyn Fn(AudioOutputConfig, usize, u8) -> Vec<f32>,
        config: AudioOutputConfig,
        pairs: usize,
        tl: u8,
        skip_pairs: usize,
        threshold: f32,
    ) -> f32 {
        const PROBE_GAIN: f32 = 0.001;
        let scale = config.master_gain / PROBE_GAIN;
        let probe = render(config.with_gain(PROBE_GAIN), pairs, tl);
        let probe = &probe[skip_pairs * 2..];
        let over = probe
            .iter()
            .filter(|&&s| (s * scale).abs() > threshold)
            .count();
        over as f32 / probe.len() as f32
    }

    /// A dense 5-FM-voice + DAC-drum music mix has a high crest factor. Through the
    /// shipped flat default it must (a) never hard-clip, (b) keep only a small
    /// fraction of samples in the limiter's *gentle* knee region and essentially
    /// none *deep* past full scale (the audible-distortion band), and (c) still be
    /// loud (healthy RMS, peak filling most of full scale). A *sparse* SFX-like
    /// patch, by contrast, must stay perfectly linear (0% into the limiter).
    ///
    /// This guards Issue 1: dense music distorting while SFX stayed clean, caused
    /// by the pre-fix `master_gain = 1.35` pushing ~8% of dense samples deep into
    /// the tanh compression region.
    #[test]
    fn dense_music_stays_out_of_deep_compression() {
        const PAIRS: usize = 8_000;
        const SKIP: usize = 2_000;
        // Loud but realistic music level (carriers attenuated a little from TL 0).
        const TL: u8 = 8;
        let cfg = AudioOutputConfig::default();

        let dense = render_dense_music(cfg, PAIRS, TL);
        let dense = &dense[SKIP * 2..];
        let dense_clip = clipped_fraction(dense, 0.999);
        let dense_peak = peak(dense);
        let dense_rms = rms(dense);
        // Pre-limiter overshoot fractions: gentle knee region (>0.8) vs deep (>1.0).
        let knee_frac = prelimiter_over_fraction(&render_dense_music, cfg, PAIRS, TL, SKIP, 0.8);
        let deep_frac = prelimiter_over_fraction(&render_dense_music, cfg, PAIRS, TL, SKIP, 1.0);

        let sparse_knee = prelimiter_over_fraction(&render_sparse_sfx, cfg, PAIRS, TL, SKIP, 0.8);

        eprintln!(
            "[dense] peak={dense_peak:.4} rms={dense_rms:.4} clip%={:.3} \
             knee%={:.3} deep%={:.3}  sparse knee%={:.3}",
            dense_clip * 100.0,
            knee_frac * 100.0,
            deep_frac * 100.0,
            sparse_knee * 100.0,
        );

        // (a) No hard clipping.
        assert!(
            dense_clip < 1e-3,
            "dense clip fraction too high: {dense_clip}"
        );
        assert!(dense_peak < 0.999, "dense peak at full scale: {dense_peak}");
        // (b) Essentially nothing deep in compression; only a small gentle-knee tail.
        assert!(
            deep_frac < 0.02,
            "too many dense samples deep past full scale: {deep_frac}"
        );
        assert!(
            knee_frac < 0.12,
            "too many dense samples in the limiter knee: {knee_frac}"
        );
        // (c) Still loud.
        assert!(
            (0.35..=0.52).contains(&dense_rms),
            "dense RMS outside healthy band: {dense_rms}"
        );
        assert!(
            dense_peak > 0.5,
            "dense output too quiet: peak={dense_peak}"
        );
        // Sparse SFX must stay fully linear (no limiter engagement at all).
        assert_eq!(
            sparse_knee, 0.0,
            "sparse SFX entered the limiter: {sparse_knee}"
        );
    }

    /// Trimming `master_gain` for headroom must dramatically reduce how many dense
    /// samples reach the audible (deep) compression band versus the old 1.35 gain,
    /// without reintroducing hard clipping. Locks the headroom fix in place.
    #[test]
    fn headroom_trim_reduces_deep_compression() {
        const PAIRS: usize = 8_000;
        const SKIP: usize = 2_000;
        const TL: u8 = 8;

        let new_deep = prelimiter_over_fraction(
            &render_dense_music,
            AudioOutputConfig::default(),
            PAIRS,
            TL,
            SKIP,
            1.0,
        );
        let old_deep = prelimiter_over_fraction(
            &render_dense_music,
            AudioOutputConfig::default().with_gain(1.35),
            PAIRS,
            TL,
            SKIP,
            1.0,
        );
        eprintln!(
            "[headroom] deep%% old(1.35)={:.3} new={:.3}",
            old_deep * 100.0,
            new_deep * 100.0
        );
        assert!(
            new_deep < old_deep * 0.25,
            "headroom trim did not meaningfully cut deep compression: old={old_deep} new={new_deep}"
        );
        // The default must not have crept back up toward the distorting gain.
        assert!(AudioOutputConfig::default().master_gain <= 1.15);
    }

    /// The DAC (channel 6 drums) must sit at the same level as one loud FM voice,
    /// not disproportionately hot or quiet — otherwise drum-heavy music would clip
    /// or vanish. The DAC path is `dac_value<<1` (±256); an FM channel clamps to
    /// ±256, so a full DAC hit should be ~one loud FM channel.
    #[test]
    fn dac_level_matches_one_fm_voice() {
        let mut fm = ym2612::Ym2612::new();
        configure_music_channel(&mut fm, 0, 0, 872, 4, 0);
        write_ym_reg(&mut fm, 0, 0x28, 0xF0);
        let mut fm_peak = 0i32;
        for _ in 0..4_000 {
            let (l, _) = fm.output_sample_per_channel()[0];
            fm_peak = fm_peak.max((l * 1536.0).round().abs() as i32);
        }

        let mut dac = ym2612::Ym2612::new();
        write_ym_reg(&mut dac, 1, 0xB6, 0xC0);
        write_ym_reg(&mut dac, 0, 0x2B, 0x80); // DAC enable
        write_ym_reg(&mut dac, 0, 0x2A, 0xFF); // full positive (value +127)
        let (dl, _) = dac.output_sample_per_channel()[5];
        let dac_peak = (dl * 1536.0).round().abs() as i32;

        let ratio = dac_peak as f32 / fm_peak as f32;
        eprintln!("[dac-vs-fm] fm_peak={fm_peak} dac_peak={dac_peak} ratio={ratio:.3}");
        assert!(
            (0.9..=1.1).contains(&ratio),
            "DAC level disproportionate to one FM voice: ratio={ratio}"
        );
    }

    #[test]
    fn default_audio_config_is_flat() {
        let cfg = AudioOutputConfig::default();
        // No baked EQ coloration.
        assert!(cfg.post_eq_1.is_none());
        assert!(cfg.post_eq_2.is_none());
        assert!(cfg.post_eq_3.is_none());
        assert!(cfg.post_eq_4.is_none());
        assert!(cfg.post_eq_5.is_none());
        assert!(cfg.post_side_eq_1.is_none());
        assert!(cfg.post_side_eq_2.is_none());
        // No crossfeed / side coloration / side memory.
        assert_eq!(cfg.stereo_crossfeed, 0.0);
        assert_eq!(cfg.mid_gain, 1.0);
        assert_eq!(cfg.side_gain, 1.0);
        assert_eq!(cfg.ym_channel_side_memory_amounts, [0.0; 6]);
        // Unity per-chip gains, only the Legacy YM anti-alias low-pass profile.
        assert_eq!(cfg.ym_gain, 1.0);
        assert_eq!(cfg.psg_gain, 1.0);
        assert_eq!(cfg.profile, AudioOutputProfile::Legacy);
        // The former colored chain is still reachable, but is not the default.
        assert_ne!(cfg, AudioOutputConfig::ghz_colored());
    }

    #[test]
    fn soft_limit_is_smooth_and_bounded() {
        // Linear (identity) below the knee.
        assert!((soft_limit(0.5) - 0.5).abs() < 1e-6);
        assert!((soft_limit(-0.79) - (-0.79)).abs() < 1e-6);
        // Never exceeds full scale, and stays strictly inside it for moderate overshoot.
        assert!(soft_limit(100.0) <= 1.0);
        assert!(soft_limit(-100.0) >= -1.0);
        assert!(soft_limit(2.0) < 1.0);
        assert!(soft_limit(-2.0) > -1.0);
        // Monotonic and continuous around the knee.
        assert!(soft_limit(0.85) > soft_limit(0.8));
        assert!(soft_limit(0.85) < 0.85);
    }

    #[test]
    fn soft_limiter_keeps_loud_patch_unclipped() {
        const PAIRS: usize = 8_000;
        // Skip the attack transient at the very start of the render.
        const SKIP: usize = 2_000;

        // AFTER: new flat default (soft limiter, gain tuned for loudness).
        let after = render_loud_patch(AudioOutputConfig::default(), PAIRS);
        let after = &after[SKIP..];
        let after_clip = clipped_fraction(after, 0.999);
        let after_peak = peak(after);
        let after_rms = rms(after);

        // BEFORE (reference numbers): the old shipped default (`ghz_colored`,
        // master_gain 2.2, colored EQ) fed a brickwall `clamp(-1.0, 1.0)`. The
        // pre-limiter chain is linear in master_gain, so render it at a tiny gain,
        // scale back up to the old 2.2 gain, and hard-clamp to reproduce the old
        // behavior on the identical patch.
        let unity = render_loud_patch(AudioOutputConfig::ghz_colored().with_gain(0.01), PAIRS);
        let before_hard: Vec<f32> = unity[SKIP..]
            .iter()
            .map(|&s| (s * 100.0 * 2.2).clamp(-1.0, 1.0))
            .collect();
        let before_clip = clipped_fraction(&before_hard, 0.999);
        let before_peak = peak(&before_hard);
        let before_rms = rms(&before_hard);

        eprintln!(
            "[soft-limiter] BEFORE (old default, hard clamp): clip%={:.2} peak={:.4} rms={:.4}",
            before_clip * 100.0,
            before_peak,
            before_rms
        );
        eprintln!(
            "[soft-limiter] AFTER  (new flat default, soft):   clip%={:.2} peak={:.4} rms={:.4}",
            after_clip * 100.0,
            after_peak,
            after_rms
        );

        // The soft limiter must virtually eliminate clipping...
        assert!(after_clip < 0.01, "clipped fraction too high: {after_clip}");
        // ...while keeping a healthy, loud level well inside full scale.
        assert!(
            (0.5..=0.99).contains(&after_peak),
            "peak outside healthy loud range: {after_peak}"
        );
        assert!(after_rms > 0.1, "output too quiet: rms={after_rms}");
    }

    #[test]
    fn new_core_is_not_paused() {
        let core = GenesisCore::new();
        assert!(!core.paused());
    }

    #[test]
    fn set_audio_output_config_rebuilds_audio_pipeline() {
        let mut core = GenesisCore::new();
        core.audio_buffer.extend_from_slice(&[0.25, -0.25]);
        core.audio_output_sample_count = 99;
        core.ym_filter_left.filter(1.0);
        core.psg_filter.filter(0.5);

        let config = AudioOutputConfig::new(AudioOutputProfile::Legacy, 2.5)
            .with_ym_gain(1.75)
            .with_psg_gain(0.5)
            .with_ym_channel_side_memory_amounts([0.20, 0.0, 0.0, 0.15, 0.0, 0.0])
            .with_ym_channel_side_decay_ms([0.0, 0.0, 0.0, 12.0, 25.0, 0.0])
            .with_ym_channel_key_delay_ms([5.0, 0.0, 0.0, 5.0, 5.0, 0.0])
            .with_ym_channel_pan_edge_amounts([0.0, 0.0, 0.0, 0.08, 0.12, 0.0])
            .with_ym_channel_pan_edge_decay_ms([0.0, 0.0, 0.0, 12.0, 25.0, 0.0])
            .with_stereo_crossfeed(0.12)
            .with_mid_gain(1.02)
            .with_side_gain(0.96)
            .with_post_high_pass_hz(60.0)
            .with_post_low_pass_hz(12_000.0)
            .with_post_eq_1(AudioEqStage::low_shelf(110.0, -8.0))
            .with_post_eq_2(AudioEqStage::peaking(420.0, 0.75, 6.0))
            .with_post_eq_3(AudioEqStage::high_shelf(2_600.0, -3.5))
            .with_post_eq_4(AudioEqStage::peaking(190.0, 0.90, 3.0))
            .with_post_eq_5(AudioEqStage::peaking(760.0, 1.10, 1.5))
            .with_post_side_eq_1(AudioEqStage::peaking(420.0, 0.90, -1.5))
            .with_post_side_eq_2(AudioEqStage::peaking(900.0, 1.00, 1.2))
            .with_post_fir_taps([0.88, 0.10, 0.02, 0.0, 0.0])
            .with_post_left_delay_samples(1)
            .with_post_right_delay_samples(2);
        core.execute(Command::SetAudioOutputConfig(Box::new(config)));

        assert_eq!(core.audio_output_config(), config);
        assert_eq!(core.audio_buffer, [] as [f32; 0]);
        assert_eq!(core.audio_output_sample_count(), 0);
        assert_eq!(core.audio_master_ticks(), 0);
        assert_eq!(core.audio_master_gain, 2.5);
        assert_eq!(core.audio_ym_gain, 1.75);
        assert_eq!(core.audio_psg_gain, 0.5);
        assert_eq!(
            core.audio_ym_channel_side_memory_amounts,
            [0.20, 0.0, 0.0, 0.15, 0.0, 0.0]
        );
        assert_eq!(
            core.audio_ym_channel_side_decay_factors,
            [
                0.0,
                0.0,
                0.0,
                pan_edge_decay_factor(12.0, MASTER_CLOCK_NTSC as f32 / YM_AUDIO_TICKS as f32),
                pan_edge_decay_factor(25.0, MASTER_CLOCK_NTSC as f32 / YM_AUDIO_TICKS as f32),
                0.0,
            ]
        );
        assert_eq!(
            core.audio_ym_channel_key_delay_ticks,
            [
                ((5.0 / 1000.0) * MASTER_CLOCK_NTSC as f32).round() as u64,
                0,
                0,
                ((5.0 / 1000.0) * MASTER_CLOCK_NTSC as f32).round() as u64,
                ((5.0 / 1000.0) * MASTER_CLOCK_NTSC as f32).round() as u64,
                0,
            ]
        );
        assert_eq!(
            core.audio_ym_channel_pan_edge_amounts,
            [0.0, 0.0, 0.0, 0.08, 0.12, 0.0]
        );
        assert_eq!(
            core.audio_ym_channel_pan_edge_decay_factors,
            [
                0.0,
                0.0,
                0.0,
                pan_edge_decay_factor(12.0, MASTER_CLOCK_NTSC as f32 / YM_AUDIO_TICKS as f32),
                pan_edge_decay_factor(25.0, MASTER_CLOCK_NTSC as f32 / YM_AUDIO_TICKS as f32),
                0.0,
            ]
        );
        assert_eq!(core.audio_stereo_crossfeed, 0.12);
        assert_eq!(core.audio_mid_gain, 1.02);
        assert_eq!(core.audio_side_gain, 0.96);
        assert_eq!(core.audio_psg_mix, DEFAULT_PSG_MIX);
        assert!(matches!(core.ym_filter_left, AudioFilterState::Biquad(_)));
        assert!(matches!(core.ym_filter_right, AudioFilterState::Biquad(_)));
        assert!(matches!(core.psg_filter, AudioFilterState::Flat { .. }));
        assert!(matches!(
            core.post_high_pass_left,
            AudioFilterState::FirstOrder(_)
        ));
        assert!(matches!(
            core.post_high_pass_right,
            AudioFilterState::FirstOrder(_)
        ));
        assert!(matches!(
            core.post_low_pass_left,
            AudioFilterState::FirstOrder(_)
        ));
        assert!(matches!(
            core.post_low_pass_right,
            AudioFilterState::FirstOrder(_)
        ));
        assert!(matches!(core.post_eq_1_left, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_eq_1_right, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_eq_2_left, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_eq_2_right, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_eq_3_left, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_eq_3_right, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_eq_4_left, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_eq_4_right, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_eq_5_left, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_eq_5_right, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_side_eq_1, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_side_eq_2, AudioFilterState::Biquad(_)));
        assert!(matches!(core.post_fir_left, AudioFilterState::Fir(_)));
        assert!(matches!(core.post_fir_right, AudioFilterState::Fir(_)));
        assert_eq!(core.post_delay_left.delay_samples, 1);
        assert_eq!(core.post_delay_right.delay_samples, 2);
    }

    #[test]
    fn stereo_crossfeed_blends_channels_symmetrically() {
        let (left, right) = apply_stereo_crossfeed(1.0, 0.0, 0.25);
        assert!((left - 0.75).abs() < 1e-6);
        assert!((right - 0.25).abs() < 1e-6);

        let (left, right) = apply_stereo_crossfeed(1.0, -1.0, 0.10);
        assert!((left - 0.8).abs() < 1e-6);
        assert!((right + 0.8).abs() < 1e-6);
    }

    #[test]
    fn ym_channel_side_memory_zero_amount_is_identity() {
        let channel_samples = [
            (0.5, -0.5),
            (0.0, 0.0),
            (0.0, 0.0),
            (0.25, 0.25),
            (0.0, 0.0),
            (0.0, 0.0),
        ];
        let mut side_memory = [0.0f32; 6];
        let mut previous_side = [0.0f32; 6];
        let mixed = mix_ym_channel_outputs_with_side_memory(
            channel_samples,
            &mut side_memory,
            [0.0; 6],
            [0.0; 6],
            [0.0; 6],
            [0.0; 6],
            &mut previous_side,
            &mut [0.0; 6],
            [0.0; 6],
        );
        assert!((mixed.0 - 0.75).abs() < 1e-6);
        assert!((mixed.1 + 0.25).abs() < 1e-6);
        assert_eq!(side_memory, [0.5, 0.0, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn ym_channel_side_memory_adds_delayed_side_without_touching_centered_channel() {
        let mut side_memory = [0.0f32; 6];
        let mut previous_side = [0.0f32; 6];
        let mut pan_edge_carry = [0.0f32; 6];
        let amounts = [0.20, 0.0, 0.0, 0.0, 0.0, 0.0];
        let transient_mixes = [0.0f32; 6];
        let sign_align_mixes = [0.0f32; 6];
        let side_decay = [0.0f32; 6];
        let decay = [0.0f32; 6];

        let first = mix_ym_channel_outputs_with_side_memory(
            [
                (0.5, -0.5),
                (0.25, 0.25),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
            ],
            &mut side_memory,
            amounts,
            transient_mixes,
            sign_align_mixes,
            side_decay,
            &mut previous_side,
            &mut pan_edge_carry,
            decay,
        );
        let second = mix_ym_channel_outputs_with_side_memory(
            [
                (0.0, 0.0),
                (0.25, 0.25),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
            ],
            &mut side_memory,
            amounts,
            transient_mixes,
            sign_align_mixes,
            side_decay,
            &mut previous_side,
            &mut pan_edge_carry,
            decay,
        );

        assert!((first.0 - 0.75).abs() < 1e-6);
        assert!((first.1 + 0.25).abs() < 1e-6);
        assert!(
            (second.0 - 0.10 - 0.25).abs() < 1e-6,
            "expected delayed side memory on left output, got {second:?}"
        );
        assert!(
            (second.1 + 0.10 - 0.25).abs() < 1e-6,
            "expected delayed side memory on right output, got {second:?}"
        );
    }

    #[test]
    fn ym_channel_side_memory_decay_extends_persistence_across_extra_sample() {
        let mut side_memory = [0.0f32; 6];
        let mut previous_side = [0.0f32; 6];
        let mut pan_edge_carry = [0.0f32; 6];
        let amounts = [0.20, 0.0, 0.0, 0.0, 0.0, 0.0];
        let transient_mixes = [0.0f32; 6];
        let sign_align_mixes = [0.0f32; 6];
        let side_decay = [0.50f32, 0.0, 0.0, 0.0, 0.0, 0.0];
        let pan_decay = [0.0f32; 6];

        let _ = mix_ym_channel_outputs_with_side_memory(
            [
                (0.5, -0.5),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
            ],
            &mut side_memory,
            amounts,
            transient_mixes,
            sign_align_mixes,
            side_decay,
            &mut previous_side,
            &mut pan_edge_carry,
            pan_decay,
        );
        let second = mix_ym_channel_outputs_with_side_memory(
            [(0.0, 0.0); 6],
            &mut side_memory,
            amounts,
            transient_mixes,
            sign_align_mixes,
            side_decay,
            &mut previous_side,
            &mut pan_edge_carry,
            pan_decay,
        );
        let third = mix_ym_channel_outputs_with_side_memory(
            [(0.0, 0.0); 6],
            &mut side_memory,
            amounts,
            transient_mixes,
            sign_align_mixes,
            side_decay,
            &mut previous_side,
            &mut pan_edge_carry,
            pan_decay,
        );

        assert!((second.0 - 0.10).abs() < 1e-6);
        assert!((second.1 + 0.10).abs() < 1e-6);
        assert!(
            (third.0 - 0.05).abs() < 1e-6,
            "expected decayed side memory to persist into third sample, got {third:?}"
        );
        assert!(
            (third.1 + 0.05).abs() < 1e-6,
            "expected decayed side memory to persist into third sample, got {third:?}"
        );
    }

    #[test]
    fn ym_channel_pan_edge_persistence_triggers_on_pan_change_and_decays_after_mix() {
        let side_memory = [0.5f32, 0.0, 0.0, 0.0, 0.0, 0.0];
        let mut pan_edge_carry = [0.0f32; 6];
        let mut pan_masks = [0xC0u8; 6];
        trigger_ym_channel_pan_edge_persistence(
            &side_memory,
            &mut pan_edge_carry,
            &mut pan_masks,
            [0.20, 0.0, 0.0, 0.0, 0.0, 0.0],
            0,
            0xB4,
            0x80,
        );

        assert!((pan_edge_carry[0] - 0.10).abs() < 1e-6);
        assert_eq!(pan_masks[0], 0x80);

        let mixed = mix_ym_channel_outputs_with_side_memory(
            [(0.0, 0.0); 6],
            &mut [0.0; 6],
            [0.0; 6],
            [0.0; 6],
            [0.0; 6],
            [0.0; 6],
            &mut [0.0; 6],
            &mut pan_edge_carry,
            [0.5, 0.0, 0.0, 0.0, 0.0, 0.0],
        );

        assert!((mixed.0 - 0.10).abs() < 1e-6);
        assert!((mixed.1 + 0.10).abs() < 1e-6);
        assert!((pan_edge_carry[0] - 0.05).abs() < 1e-6);
    }

    #[test]
    fn ym_channel_pan_edge_persistence_ignores_repeat_centered_pan_state() {
        let side_memory = [0.5f32, 0.0, 0.0, 0.0, 0.0, 0.0];
        let mut pan_edge_carry = [0.0f32; 6];
        let mut pan_masks = [0xC0u8; 6];
        trigger_ym_channel_pan_edge_persistence(
            &side_memory,
            &mut pan_edge_carry,
            &mut pan_masks,
            [0.20, 0.0, 0.0, 0.0, 0.0, 0.0],
            0,
            0xB4,
            0xC0,
        );

        assert_eq!(pan_edge_carry, [0.0; 6]);
        assert_eq!(pan_masks[0], 0xC0);
    }

    #[test]
    fn ym_channel_pan_edge_persistence_refreshes_on_repeated_hard_pan_writes() {
        let side_memory = [0.5f32, 0.0, 0.0, 0.0, 0.0, 0.0];
        let mut pan_edge_carry = [0.0f32; 6];
        let mut pan_masks = [0x80u8, 0xC0, 0xC0, 0xC0, 0xC0, 0xC0];
        trigger_ym_channel_pan_edge_persistence(
            &side_memory,
            &mut pan_edge_carry,
            &mut pan_masks,
            [0.20, 0.0, 0.0, 0.0, 0.0, 0.0],
            0,
            0xB4,
            0x80,
        );

        assert!((pan_edge_carry[0] - 0.10).abs() < 1e-6);
        assert_eq!(pan_masks[0], 0x80);
    }

    #[test]
    fn ym_channel_side_transient_mix_limits_delayed_side_on_steady_tone() {
        let mut side_memory = [0.0f32; 6];
        let mut previous_side = [0.0f32; 6];
        let mut pan_edge_carry = [0.0f32; 6];
        let amounts = [0.20, 0.0, 0.0, 0.0, 0.0, 0.0];
        let transient_mixes = [1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0];
        let sign_align_mixes = [0.0f32, 0.0, 0.0, 0.0, 0.0, 0.0];
        let side_decay = [0.0f32; 6];
        let pan_decay = [0.0f32; 6];

        let first = mix_ym_channel_outputs_with_side_memory(
            [
                (0.5, -0.5),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
            ],
            &mut side_memory,
            amounts,
            transient_mixes,
            sign_align_mixes,
            side_decay,
            &mut previous_side,
            &mut pan_edge_carry,
            pan_decay,
        );
        let second = mix_ym_channel_outputs_with_side_memory(
            [
                (0.5, -0.5),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
            ],
            &mut side_memory,
            amounts,
            transient_mixes,
            sign_align_mixes,
            side_decay,
            &mut previous_side,
            &mut pan_edge_carry,
            pan_decay,
        );
        let third = mix_ym_channel_outputs_with_side_memory(
            [
                (0.5, -0.5),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
            ],
            &mut side_memory,
            amounts,
            transient_mixes,
            sign_align_mixes,
            side_decay,
            &mut previous_side,
            &mut pan_edge_carry,
            pan_decay,
        );

        assert!((first.0 - 0.5).abs() < 1e-6);
        assert!((first.1 + 0.5).abs() < 1e-6);
        assert!((second.0 - 0.6).abs() < 1e-6);
        assert!((second.1 + 0.6).abs() < 1e-6);
        assert!(
            (third.0 - 0.5).abs() < 1e-6 && (third.1 + 0.5).abs() < 1e-6,
            "expected transient-fed side memory to stop reinforcing a steady tone, got {third:?}"
        );
    }

    /// The core must produce audio samples at the configured device rate,
    /// frame-locked, so the desktop producer keeps up with the device clock. This
    /// also guards that the PR #9 DMA cycle-cost change to 68000 timing did not
    /// alter the per-frame audio sample budget: stepping N frames at 48 kHz must
    /// yield ~= N * 48000 / 59.92 stereo pairs (drift-free, tick-based).
    #[test]
    fn audio_samples_per_frame_track_configured_rate() {
        const RATE: u32 = 48_000;
        const FRAMES: u32 = 600;
        let mut core = GenesisCore::new();
        core.execute(Command::SetAudioSampleRate(RATE));

        let mut total_pairs = 0u64;
        for _ in 0..FRAMES {
            core.execute(Command::StepFrame);
            total_pairs += (core.audio_samples().len() / 2) as u64;
            core.clear_audio_buffer();
        }

        // Expected pairs = frames * rate * frame_period. The frame period is
        // MASTER_TICKS_PER_LINE_H40 * SCANLINES_PER_FRAME / MASTER_CLOCK_NTSC.
        let frame_ticks = MASTER_TICKS_PER_LINE_H40 * u64::from(SCANLINES_PER_FRAME);
        let expected =
            f64::from(FRAMES) * f64::from(RATE) * frame_ticks as f64 / MASTER_CLOCK_NTSC as f64;
        let actual = total_pairs as f64;
        let per_frame = actual / f64::from(FRAMES);
        eprintln!(
            "[keep-up] {FRAMES} frames @ {RATE} Hz -> {total_pairs} pairs \
             ({per_frame:.2}/frame, expected {:.2}/frame)",
            expected / f64::from(FRAMES),
        );
        // Frame-quantized generation drifts by at most ~1 pair per frame, so allow
        // a small relative tolerance around the drift-free expectation.
        let rel_err = (actual - expected).abs() / expected;
        assert!(
            rel_err < 0.005,
            "audio sample count off: actual={actual} expected={expected} rel_err={rel_err}"
        );
        // Sanity: ~801 pairs/frame at 48 kHz / 59.92 Hz.
        assert!(
            (799.0..=803.0).contains(&per_frame),
            "per-frame pair count {per_frame} not ~801"
        );
    }

    #[test]
    fn ym_channel_side_sign_align_follows_current_polarity_instead_of_replaying_old_phase() {
        let mut side_memory = [0.5f32, 0.0, 0.0, 0.0, 0.0, 0.0];
        let mut previous_side = [0.0f32; 6];
        let mut pan_edge_carry = [0.0f32; 6];
        let mixed = mix_ym_channel_outputs_with_side_memory(
            [
                (-0.5, 0.5),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
                (0.0, 0.0),
            ],
            &mut side_memory,
            [0.20, 0.0, 0.0, 0.0, 0.0, 0.0],
            [0.0; 6],
            [1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            [0.0; 6],
            &mut previous_side,
            &mut pan_edge_carry,
            [0.0; 6],
        );

        assert!(
            (mixed.0 + 0.6).abs() < 1e-6 && (mixed.1 - 0.6).abs() < 1e-6,
            "expected sign-aligned side memory to widen the current polarity instead of canceling it, got {mixed:?}"
        );
    }

    #[test]
    fn load_rom_reads_vectors() {
        let mut rom = vec![0u8; 1024];
        // SSP = 0x00FF_FFF0 at address 0
        rom[0..4].copy_from_slice(&0x00FF_FFF0u32.to_be_bytes());
        // PC = 0x0000_0200 at address 4
        rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
        // System type for header validation
        rom[0x100..0x110].copy_from_slice(b"SEGA GENESIS    ");

        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom));

        assert_eq!(core.cpu.ssp, 0x00FF_FFF0);
        assert_eq!(core.cpu.pc, 0x0000_0200);
    }

    /// Builds a valid 68000-bootable ROM whose header declares battery SRAM.
    fn rom_with_sram(type_byte: u8, start: u32, end: u32) -> Vec<u8> {
        let mut rom = vec![0u8; 1024];
        rom[0..4].copy_from_slice(&0x00FF_FFF0u32.to_be_bytes());
        rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
        rom[0x100..0x110].copy_from_slice(b"SEGA GENESIS    ");
        rom[0x1B0..0x1B2].copy_from_slice(&0x5241u16.to_be_bytes()); // 'RA'
        rom[0x1B2] = type_byte;
        rom[0x1B4..0x1B8].copy_from_slice(&start.to_be_bytes());
        rom[0x1B8..0x1BC].copy_from_slice(&end.to_be_bytes());
        rom
    }

    #[test]
    fn sram_mapping_round_trip() {
        use crate::cpu::execute::Bus as _;
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom_with_sram(0xA0, 0x200000, 0x20FFFF)));
        assert!(core.has_battery_sram());
        let mut bus = core_bus_with_master_tick(&mut core, 0);
        // Byte path
        bus.write_byte(0x200001, 0xAB);
        bus.write_byte(0x200003, 0xCD);
        assert_eq!(bus.read_byte(0x200001), 0xAB);
        assert_eq!(bus.read_byte(0x200003), 0xCD);
        // Word path
        bus.write_word(0x200010, 0x1234);
        assert_eq!(bus.read_word(0x200010), 0x1234);
        assert_eq!(bus.read_byte(0x200010), 0x12);
        assert_eq!(bus.read_byte(0x200011), 0x34);
    }

    #[test]
    fn sram_odd_only_layout_masks_even_lane() {
        use crate::cpu::execute::Bus as _;
        let mut core = GenesisCore::new();
        // 0xB0 = backup-RAM pattern + bit4 (odd-only).
        core.execute(Command::LoadRom(rom_with_sram(0xB0, 0x200000, 0x20FFFF)));
        let mut bus = core_bus_with_master_tick(&mut core, 0);
        bus.write_byte(0x200001, 0xAB); // odd address → backed by SRAM
        bus.write_byte(0x200000, 0xCD); // even address → not backed (dropped)
        assert_eq!(bus.read_byte(0x200001), 0xAB);
        assert_eq!(bus.read_byte(0x200000), 0x00); // even lane reads ROM (0)
    }

    #[test]
    fn sram_a130f1_banking_toggle() {
        use crate::cpu::execute::Bus as _;
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom_with_sram(0xA0, 0x200000, 0x20FFFF)));
        let mut bus = core_bus_with_master_tick(&mut core, 0);
        bus.write_byte(0x200001, 0xAB);
        assert_eq!(bus.read_byte(0x200001), 0xAB); // enabled by default (header)
        bus.write_byte(0xA130F1, 0x00); // disable SRAM banking
        assert_eq!(bus.read_byte(0x200001), 0x00); // now sees ROM (zeros)
        bus.write_byte(0xA130F1, 0x01); // re-enable
        assert_eq!(bus.read_byte(0x200001), 0xAB); // SRAM contents preserved
    }

    #[test]
    fn sram_included_in_snapshot() {
        use crate::cpu::execute::Bus as _;
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom_with_sram(0xA0, 0x200000, 0x20FFFF)));
        {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            bus.write_byte(0x200001, 0x42);
        }
        let snap = core.snapshot();
        {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            bus.write_byte(0x200001, 0x99);
        }
        assert_eq!(core.sram()[1], 0x99);
        core.restore(&snap);
        assert_eq!(core.sram()[1], 0x42);
    }

    #[test]
    fn headerless_sram_enables_on_first_write() {
        use crate::cpu::execute::Bus as _;
        let mut core = GenesisCore::new();
        let mut rom = vec![0u8; 1024];
        rom[0x100..0x110].copy_from_slice(b"SEGA GENESIS    ");
        core.execute(Command::LoadRom(rom));
        assert!(!core.has_battery_sram());
        assert!(!core.sram_worth_saving());
        {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            bus.write_byte(0x200000, 0x77);
            assert_eq!(bus.read_byte(0x200000), 0x77); // enabled on first write
        }
        assert!(core.sram_worth_saving());
        assert!(core.sram_is_dirty());
        core.clear_sram_dirty();
        assert!(!core.sram_is_dirty());
    }

    #[test]
    fn load_sram_restores_saved_bytes() {
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom_with_sram(0xA0, 0x200000, 0x20FFFF)));
        let saved: Vec<u8> = (0..core.sram().len()).map(|i| (i & 0xFF) as u8).collect();
        core.load_sram(&saved);
        assert_eq!(core.sram(), &saved[..]);
        assert!(!core.sram_is_dirty()); // loading is not a dirtying write
    }

    /// Builds a minimal SEGA-header ROM whose serial matches a database EEPROM
    /// title (Wonder Boy in Monster World, "G-4060", SEGA mapper / X24C01).
    fn rom_with_eeprom_serial() -> Vec<u8> {
        let mut rom = vec![0u8; 1024];
        rom[0..4].copy_from_slice(&0x00FF_FFF0u32.to_be_bytes());
        rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
        rom[0x100..0x110].copy_from_slice(b"SEGA GENESIS    ");
        rom[0x180..0x188].copy_from_slice(b"GM G-406"); // serial fragment "G-4060"
        rom[0x188..0x18E].copy_from_slice(b"0 -00 ");
        rom
    }

    // --- SEGA-mapper (mode-1 X24C01) I2C bit-bang helpers, driven through the
    // real 68000 CoreBus at odd address 0x200001 (SCL=D1, SDA=D0). ---
    const EE_ADDR: u32 = 0x20_0001;

    fn ee_wr(bus: &mut CoreBus, scl: u8, sda: u8) {
        use crate::cpu::execute::Bus as _;
        bus.write_byte(EE_ADDR, (scl << 1) | sda);
    }
    fn ee_start(bus: &mut CoreBus) {
        ee_wr(bus, 1, 1);
        ee_wr(bus, 1, 0);
        ee_wr(bus, 0, 0);
    }
    fn ee_stop(bus: &mut CoreBus) {
        ee_wr(bus, 0, 0);
        ee_wr(bus, 1, 0);
        ee_wr(bus, 1, 1);
    }
    fn ee_bit(bus: &mut CoreBus, b: u8) {
        ee_wr(bus, 0, b);
        ee_wr(bus, 1, b);
        ee_wr(bus, 0, b);
    }
    fn ee_addr7(bus: &mut CoreBus, addr: u8, rw: u8) {
        for i in 0..7 {
            ee_bit(bus, (addr >> (6 - i)) & 1);
        }
        ee_bit(bus, rw);
        ee_bit(bus, 1);
    }
    fn ee_send(bus: &mut CoreBus, d: u8) {
        for i in 0..8 {
            ee_bit(bus, (d >> (7 - i)) & 1);
        }
        ee_bit(bus, 1);
    }
    fn ee_read1(bus: &mut CoreBus, addr: u8) -> u8 {
        use crate::cpu::execute::Bus as _;
        ee_start(bus);
        ee_addr7(bus, addr, 1);
        let mut v = 0u8;
        for _ in 0..8 {
            let bit = bus.read_byte(EE_ADDR) & 1;
            v = (v << 1) | bit;
            ee_wr(bus, 1, 1);
            ee_wr(bus, 0, 1);
        }
        // NACK to end the read.
        ee_wr(bus, 0, 1);
        ee_wr(bus, 1, 1);
        ee_wr(bus, 0, 1);
        ee_stop(bus);
        v
    }

    #[test]
    fn eeprom_detected_from_rom_serial() {
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom_with_eeprom_serial()));
        assert!(core.has_eeprom());
        assert!(!core.has_battery_sram());
        assert_eq!(core.eeprom_data().len(), 128); // X24C01
    }

    #[test]
    fn eeprom_round_trip_through_68000_bus() {
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom_with_eeprom_serial()));
        {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            // Write 0x5A to word address 0x10 via the I2C protocol.
            ee_start(&mut bus);
            ee_addr7(&mut bus, 0x10, 0);
            ee_send(&mut bus, 0x5A);
            ee_stop(&mut bus);
            // Read it back over the same bus.
            assert_eq!(ee_read1(&mut bus, 0x10), 0x5A);
        }
        assert!(core.eeprom_is_dirty());
        assert_eq!(core.eeprom_data()[0x10], 0x5A);
    }

    #[test]
    fn eeprom_included_in_snapshot() {
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom_with_eeprom_serial()));
        {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            ee_start(&mut bus);
            ee_addr7(&mut bus, 0x05, 0);
            ee_send(&mut bus, 0x42);
            ee_stop(&mut bus);
        }
        let snap = core.snapshot();
        {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            ee_start(&mut bus);
            ee_addr7(&mut bus, 0x05, 0);
            ee_send(&mut bus, 0x99);
            ee_stop(&mut bus);
        }
        assert_eq!(core.eeprom_data()[0x05], 0x99);
        core.restore(&snap);
        assert_eq!(
            core.eeprom_data()[0x05],
            0x42,
            "EEPROM state restored from snapshot"
        );
    }

    #[test]
    fn eeprom_snapshot_default_for_old_saves() {
        // A snapshot deserialized without the `eeprom` field must default to an
        // absent EEPROM (serde default), so pre-EEPROM save states still load.
        let core = GenesisCore::new();
        let snap = core.snapshot();
        let mut json = serde_json::to_value(&snap).unwrap();
        json.as_object_mut().unwrap().remove("eeprom");
        let restored: GenesisCoreSnapshot = serde_json::from_value(json).unwrap();
        assert!(!restored.eeprom.is_present());
    }

    #[test]
    fn step_frame_increments_counter() {
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(vec![0; 1024]));
        core.execute(Command::StepFrame);
        assert_eq!(core.frame_count(), 1);
    }

    #[test]
    fn pause_prevents_frame_execution() {
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(vec![0; 1024]));
        core.execute(Command::Pause);
        core.execute(Command::StepFrame);
        assert_eq!(core.frame_count(), 0);
    }

    #[test]
    fn work_ram_read_write() {
        let mut core = GenesisCore::new();
        core.work_ram[0x1234] = 0xAB;
        assert_eq!(core.read_byte(0xFF1234), 0xAB);
    }

    /// Builds a valid 68000-bootable ROM with the given 3-char region code.
    fn rom_with_region(region: &str) -> Vec<u8> {
        let mut rom = vec![0u8; 1024];
        rom[0..4].copy_from_slice(&0x00FF_FFF0u32.to_be_bytes());
        rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
        rom[0x100..0x110].copy_from_slice(b"SEGA GENESIS    ");
        let bytes = region.as_bytes();
        for (i, &b) in bytes.iter().take(3).enumerate() {
            rom[0x1F0 + i] = b;
        }
        rom
    }

    #[test]
    fn io_version_register_returns_region() {
        // Fresh core (no ROM): default overseas NTSC → 0xA0.
        let core = GenesisCore::new();
        let val = core.read_byte(0xA10001);
        // Should be 0xA0 (overseas NTSC), not controller data (0x7F)
        assert_eq!(val, 0xA0);

        // USA cartridge → overseas NTSC → 0xA0.
        let mut usa = GenesisCore::new();
        usa.execute(Command::LoadRom(rom_with_region("U")));
        assert_eq!(usa.version_register_byte(), 0xA0);
        assert_eq!(usa.read_byte(0xA10001), 0xA0);

        // European cartridge → PAL overseas → 0xE0 (0x80|0x40|0x20).
        let mut eur = GenesisCore::new();
        eur.execute(Command::LoadRom(rom_with_region("E")));
        assert_eq!(eur.version_register_byte(), 0xE0);
        assert_eq!(eur.read_byte(0xA10001), 0xE0);

        // Japanese cartridge → domestic NTSC → 0x20 (only bit5 set).
        let mut jpn = GenesisCore::new();
        jpn.execute(Command::LoadRom(rom_with_region("J")));
        assert_eq!(jpn.version_register_byte(), 0x20);
        assert_eq!(jpn.read_byte(0xA10001), 0x20);
    }

    #[test]
    fn region_derived_from_header_and_override() {
        // Europe → PAL, USA/Japan → NTSC.
        let mut eur = GenesisCore::new();
        eur.execute(Command::LoadRom(rom_with_region("E")));
        assert!(eur.is_pal());
        assert_eq!(eur.region(), Region::Pal);

        let mut usa = GenesisCore::new();
        usa.execute(Command::LoadRom(rom_with_region("U")));
        assert_eq!(usa.region(), Region::Ntsc);

        let mut jpn = GenesisCore::new();
        jpn.execute(Command::LoadRom(rom_with_region("J")));
        assert_eq!(jpn.region(), Region::Ntsc);

        // A multi-region "JUE" cart is NTSC-capable → NTSC.
        let mut jue = GenesisCore::new();
        jue.execute(Command::LoadRom(rom_with_region("JUE")));
        assert_eq!(jue.region(), Region::Ntsc);

        // Override forces the chosen region regardless of the header.
        let mut forced = GenesisCore::new();
        forced.execute(Command::SetRegionOverride(Some(Region::Pal)));
        forced.execute(Command::LoadRom(rom_with_region("U"))); // header says USA/NTSC
        assert_eq!(forced.region(), Region::Pal);
        // Overriding a Japanese NTSC cart to PAL makes it overseas → 0xE0.
        assert_eq!(forced.version_register_byte(), 0xE0);

        // Clearing the override falls back to the header region.
        forced.execute(Command::SetRegionOverride(None));
        assert_eq!(forced.region(), Region::Ntsc);
    }

    #[test]
    fn region_timing_accessors() {
        assert_eq!(Region::Pal.total_scanlines(), 313);
        assert_eq!(Region::Ntsc.total_scanlines(), 262);
        assert_eq!(Region::Ntsc.frame_period_ns(), FRAME_PERIOD_NS);
        assert_eq!(Region::Pal.frame_period_ns(), FRAME_PERIOD_NS_PAL);
        // PAL ≈ 20.12 ms.
        assert_eq!(FRAME_PERIOD_NS_PAL, 20_120_134);

        let mut core = GenesisCore::new();
        core.execute(Command::SetRegionOverride(Some(Region::Pal)));
        core.execute(Command::LoadRom(rom_with_region("E")));
        assert_eq!(core.frame_period_ns(), FRAME_PERIOD_NS_PAL);
    }

    // ---- REG-3: audio filter cutoffs follow the region's master clock ----

    /// Analog cutoff (Hz) of a bilinear first-order low-pass run at `rate_hz`.
    fn first_order_cutoff_hz(filter: AudioFilterSpec, rate_hz: f64) -> f64 {
        let AudioFilterSpec::FirstOrder { a1, .. } = filter else {
            panic!("expected a first-order filter, got {filter:?}");
        };
        let a1 = f64::from(a1);
        ((1.0 + a1) / (1.0 - a1)).atan() * rate_hz / core::f64::consts::PI
    }

    #[test]
    fn ntsc_region_spec_is_unchanged() {
        let ntsc_rate = MASTER_CLOCK_NTSC as f32 / YM_AUDIO_TICKS as f32;
        for config in [
            AudioOutputConfig::default(),
            AudioOutputConfig::model1_va2()
                .with_ym_channel_key_delay_ms([1.0, 0.0, 2.5, 0.0, 0.0, 5.0]),
            AudioOutputConfig::ghz_colored(),
        ] {
            assert_eq!(
                config.spec_for_region(Region::Ntsc, 44_100.0),
                config.spec_for_rates(ntsc_rate, 44_100.0)
            );
        }
    }

    #[test]
    fn pal_model1_filters_keep_the_ntsc_analog_cutoff() {
        let config = AudioOutputConfig::model1_va2();
        let ntsc = config.spec_for_region(Region::Ntsc, 44_100.0);
        let pal = config.spec_for_region(Region::Pal, 44_100.0);
        assert_ne!(
            pal.ym_filter, ntsc.ym_filter,
            "PAL needs its own coefficients"
        );
        assert_ne!(pal.psg_filter, ntsc.psg_filter);
        let master = |r: Region| r.master_clock() as f64;
        for (ticks, ntsc_f, pal_f) in [
            (YM_AUDIO_TICKS, ntsc.ym_filter, pal.ym_filter),
            (PSG_AUDIO_TICKS, ntsc.psg_filter, pal.psg_filter),
        ] {
            let ntsc_hz = first_order_cutoff_hz(ntsc_f, master(Region::Ntsc) / ticks as f64);
            let pal_hz = first_order_cutoff_hz(pal_f, master(Region::Pal) / ticks as f64);
            assert!((ntsc_hz - 3_390.0).abs() < 5.0, "NTSC cutoff {ntsc_hz}");
            assert!(
                (pal_hz - ntsc_hz).abs() < 0.05,
                "PAL {pal_hz} vs NTSC {ntsc_hz}"
            );
            // Regression: the NTSC coefficients run at the PAL rate put the
            // cutoff ~0.9% low.
            let stale_hz = first_order_cutoff_hz(ntsc_f, master(Region::Pal) / ticks as f64);
            assert!((stale_hz - ntsc_hz).abs() > 25.0, "stale {stale_hz}");
        }
    }

    #[test]
    fn pal_legacy_ym_filter_uses_pal_native_rate() {
        let config = AudioOutputConfig::default();
        let pal_rate = MASTER_CLOCK_PAL as f32 / YM_AUDIO_TICKS as f32;
        let pal = config.spec_for_region(Region::Pal, 48_000.0);
        assert_eq!(
            pal.ym_filter,
            biquad_low_pass_filter_spec(LEGACY_YM_CUTOFF_HZ, pal_rate)
        );
        assert_ne!(
            pal.ym_filter,
            config.spec_for_region(Region::Ntsc, 48_000.0).ym_filter
        );
    }

    #[test]
    fn pal_key_delays_and_decays_use_pal_clock() {
        let config = AudioOutputConfig::model1_va2()
            .with_ym_channel_key_delay_ms([5.0, 0.0, 0.0, 0.0, 0.0, 0.0])
            .with_ym_channel_pan_edge_decay_ms([12.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let pal = config.spec_for_region(Region::Pal, 44_100.0);
        assert_eq!(
            pal.ym_channel_key_delay_ticks[0],
            (0.005 * MASTER_CLOCK_PAL as f32).round() as u64
        );
        assert_eq!(pal.ym_channel_key_delay_ticks[1], 0);
        assert_eq!(
            pal.ym_channel_pan_edge_decay_factors[0],
            pan_edge_decay_factor(12.0, MASTER_CLOCK_PAL as f32 / YM_AUDIO_TICKS as f32)
        );
    }

    #[test]
    fn pal_core_builds_pal_audio_pipeline() {
        let config = AudioOutputConfig::model1_va2()
            .with_ym_channel_key_delay_ms([5.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let mut core = GenesisCore::new();
        core.execute(Command::SetAudioOutputConfig(Box::new(config)));
        core.execute(Command::SetRegionOverride(Some(Region::Pal)));
        core.execute(Command::LoadRom(rom_with_region("E")));
        let rate = core.audio_sample_rate as f32;
        let expected = config.spec_for_region(Region::Pal, rate);
        assert_eq!(
            core.audio_ym_channel_key_delay_ticks,
            expected.ym_channel_key_delay_ticks
        );

        // A restored NTSC snapshot rebuilds the pipeline for NTSC again.
        let mut ntsc = GenesisCore::new();
        ntsc.execute(Command::SetAudioOutputConfig(Box::new(config)));
        ntsc.execute(Command::LoadRom(rom_with_region("U")));
        core.restore(&ntsc.snapshot());
        assert_eq!(
            core.audio_ym_channel_key_delay_ticks,
            config
                .spec_for_region(Region::Ntsc, rate)
                .ym_channel_key_delay_ticks
        );
    }

    proptest::proptest! {
        /// Rescaling keeps the analog cutoff, stays stable, and round-trips.
        #[test]
        fn rescaled_low_pass_keeps_cutoff(
            cutoff_hz in 20.0f64..20_000.0,
            rate_hz in 44_100.0f64..250_000.0,
            scale in 0.9f64..1.1,
        ) {
            let filter = first_order_low_pass_filter_spec(cutoff_hz as f32, rate_hz as f32);
            let scaled = rescale_first_order_low_pass(filter, scale);
            let AudioFilterSpec::FirstOrder { b0, b1, a1 } = scaled else {
                panic!("rescaled filter changed shape");
            };
            proptest::prop_assert_eq!(b0, b1);
            proptest::prop_assert!(a1.abs() < 1.0 && b0 > 0.0 && b0 < 1.0);
            // DC gain of a low-pass stays 1.
            let dc = f64::from(b0 + b1) / (1.0 + f64::from(a1));
            proptest::prop_assert!((dc - 1.0).abs() < 1e-4);
            let before = first_order_cutoff_hz(filter, rate_hz);
            let after = first_order_cutoff_hz(scaled, rate_hz / scale);
            proptest::prop_assert!((after - before).abs() <= before * 1e-4 + 1e-3);
            let back = rescale_first_order_low_pass(scaled, 1.0 / scale);
            let again = first_order_cutoff_hz(back, rate_hz);
            proptest::prop_assert!((again - before).abs() <= before * 1e-4 + 1e-3);
        }
    }

    #[test]
    fn v30_active_height_only_on_pal() {
        // PAL + reg 0x01 bit 3 set → 240 lines; framebuffer is 320*240*4 bytes.
        let mut pal = GenesisCore::new();
        pal.execute(Command::SetRegionOverride(Some(Region::Pal)));
        pal.execute(Command::LoadRom(rom_with_region("E")));
        pal.vdp.write_control(0x8100 | 0x48, None); // reg 0x01 = display on (0x40) + V30 (0x08)
        pal.vdp.write_control(0x8C00 | 0x81, None); // H40, so the width stays 320
        // REG-2: the new height is latched at the next frame start.
        assert_eq!(pal.frame_dimensions(), (320, 224));
        pal.execute(Command::StepFrame);
        assert_eq!(pal.frame_dimensions(), (320, 240));
        assert_eq!(pal.framebuffer_rgba().len(), 320 * 240 * 4);

        // Same register bit on NTSC is ignored → 224 lines.
        let mut ntsc = GenesisCore::new();
        ntsc.execute(Command::LoadRom(rom_with_region("U")));
        ntsc.vdp.write_control(0x8100 | 0x48, None);
        ntsc.vdp.write_control(0x8C00 | 0x81, None); // H40, so the width stays 320
        ntsc.execute(Command::StepFrame);
        assert_eq!(ntsc.frame_dimensions(), (320, 224));
        assert_eq!(ntsc.framebuffer_rgba().len(), 320 * 224 * 4);

        // PAL with the bit clear → 224 lines.
        let mut pal_v28 = GenesisCore::new();
        pal_v28.execute(Command::SetRegionOverride(Some(Region::Pal)));
        pal_v28.execute(Command::LoadRom(rom_with_region("E")));
        pal_v28.vdp.write_control(0x8100 | 0x40, None); // display on, V28
        pal_v28.vdp.write_control(0x8C00 | 0x81, None); // H40, so the width stays 320
        pal_v28.execute(Command::StepFrame);
        assert_eq!(pal_v28.frame_dimensions(), (320, 224));
        assert_eq!(pal_v28.framebuffer_rgba().len(), 320 * 224 * 4);
    }

    #[test]
    fn snapshot_preserves_region_and_version() {
        let mut core = GenesisCore::new();
        core.execute(Command::SetRegionOverride(Some(Region::Pal)));
        core.execute(Command::LoadRom(rom_with_region("E")));
        core.vdp.write_control(0x8100 | 0x48, None); // V30
        // Force H40 (RS0|RS1) so the native display width is a deterministic 320
        // that survives the snapshot/restore of the horizontal-mode register
        // (reg 0x0C); the V30 assertion below is about the 240-line height.
        core.vdp.write_control(0x8C00 | 0x81, None); // reg 0x0C = H40
        core.execute(Command::StepFrame); // REG-2: V30 takes effect at frame start
        assert_eq!(core.frame_dimensions(), (320, 240));

        let snap = core.snapshot();
        let mut fresh = GenesisCore::new();
        // The fresh core still needs the immutable ROM/header for a like-for-like
        // machine; load the same ROM, then restore the deterministic state.
        fresh.execute(Command::LoadRom(rom_with_region("E")));
        fresh.restore(&snap);
        assert_eq!(fresh.region(), Region::Pal);
        assert!(fresh.is_pal());
        assert_eq!(fresh.version_register_byte(), 0xE0);
        assert_eq!(fresh.frame_dimensions(), (320, 240));
        assert_eq!(
            fresh.vdp.read_hv_counter(0) & 0xFF00,
            core.vdp.read_hv_counter(0) & 0xFF00
        );
    }

    #[test]
    fn old_snapshot_without_region_defaults_ntsc() {
        // A save-state JSON missing the new keys must still deserialize, with the
        // region defaulting to NTSC and overseas to true (legacy 0xA0 behavior).
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom_with_region("U")));
        let snap = core.snapshot();
        let json = serde_json::to_value(&snap).unwrap();
        let mut obj = json.as_object().unwrap().clone();
        obj.remove("region");
        obj.remove("overseas");
        obj.remove("region_override");
        obj.get_mut("vdp")
            .and_then(|v| v.as_object_mut())
            .map(|v| v.remove("region"));
        let trimmed = serde_json::Value::Object(obj);
        let restored: GenesisCoreSnapshot = serde_json::from_value(trimmed).unwrap();
        assert_eq!(restored.region, Region::Ntsc);
        assert!(restored.overseas);
        assert_eq!(restored.region_override, None);
    }

    #[test]
    fn z80_busreq_read_reflects_grant_state() {
        // The Z80 BUSREQ status register at 0xA11100 must reflect the actual
        // arbitration state (bit 0: 0 = bus granted to the 68000, 1 = Z80 owns
        // the bus). Regression guard for a mask bug where the read path used
        // `addr & 0x01FF` (→ offset 0x100 for 0xA11100, never matching the
        // 0x0000..=0x0001 arm) so BUSREQ reads always returned the 0 fallback.
        // SGDK's `Z80_isBusTaken()` release-wait loop then spun forever and the
        // screen stayed black.
        let mut core = GenesisCore::new();

        // Power-on: the 68000 has not requested the bus, so the Z80 owns it and
        // bit 0 reads as 1.
        assert_eq!(
            core.read_byte(0xA11100) & 0x01,
            0x01,
            "at power-on the Z80 owns the bus (bit 0 = 1)"
        );

        // A Z80 held in reset does not acknowledge the request; once reset is
        // released the read reports "granted" (bit 0 = 0).
        core.z80_arbiter.write_busreq(true, 0, 0);
        assert_eq!(core.read_byte(0xA11100) & 0x01, 0x01);
        core.z80_arbiter.write_reset(false);
        assert_eq!(
            core.read_byte(0xA11100) & 0x01,
            0x00,
            "after BUSREQ the bus is granted to the 68000 (bit 0 = 0)"
        );

        // After release, the status returns to Z80-owned (bit 0 = 1).
        core.z80_arbiter.write_busreq(false, 0, 0);
        assert_eq!(
            core.read_byte(0xA11100) & 0x01,
            0x01,
            "after release the Z80 owns the bus again (bit 0 = 1)"
        );
    }

    /// End-to-end regression guard for the BUSREQ-read mask bug via the live
    /// `CoreBus` path. A crafted 68000 program requests the Z80 bus, releases it,
    /// then runs SGDK's `Z80_isBusTaken()` idiom
    /// (`MOVE.W $A11100,D0; LSR.W #8; EORI #1; ANDI #1`) in a wait-for-release
    /// loop. With the mask bug the read always reported "taken", the loop never
    /// exited, and the sentinel store after the loop never ran. With the fix the
    /// released bus reads as not-taken, the loop falls through and writes a
    /// sentinel to work RAM within a single frame.
    #[test]
    fn busreq_release_wait_loop_terminates() {
        let mut rom = vec![0u8; 0x400];
        rom[0..4].copy_from_slice(&0x00FF_0000u32.to_be_bytes()); // initial SSP
        rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes()); // initial PC

        // Program at 0x0200:
        let prog: &[u8] = &[
            // MOVE.W #$0100,($00A11100).L   ; request the Z80 bus
            0x33, 0xFC, 0x01, 0x00, 0x00, 0xA1, 0x11, 0x00,
            // MOVE.W #$0000,($00A11100).L   ; release the Z80 bus
            0x33, 0xFC, 0x00, 0x00, 0x00, 0xA1, 0x11, 0x00,
            // loop: MOVE.W ($00A11100).L,D0 ; read BUSREQ status  (0x0210)
            0x30, 0x39, 0x00, 0xA1, 0x11, 0x00, //
            0xE0, 0x48, // LSR.W  #8,D0
            0x0A, 0x40, 0x00, 0x01, // EORI.W #$0001,D0
            0x02, 0x40, 0x00, 0x01, // ANDI.W #$0001,D0
            0x66, 0xEE, // BNE.S  loop (-18 → back to 0x0210)
            // MOVE.W #$BEEF,($00FF0000).L   ; sentinel proving the loop exited
            0x33, 0xFC, 0xBE, 0xEF, 0x00, 0xFF, 0x00, 0x00, // self: BRA.S self
            0x60, 0xFE,
        ];
        rom[0x200..0x200 + prog.len()].copy_from_slice(prog);

        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom));
        core.execute(Command::StepFrame);

        let sentinel = (u16::from(core.work_ram[0x0000]) << 8) | u16::from(core.work_ram[0x0001]);
        assert_eq!(
            sentinel, 0xBEEF,
            "BUSREQ release-wait loop must terminate and write the sentinel; \
             got 0x{sentinel:04X} (loop hung on a stuck 'bus taken' read)"
        );
    }

    #[test]
    fn power_cycle_resets_z80() {
        let mut core = GenesisCore::new();
        core.z80.pc = 0x1234;
        core.z80_ram[0] = 0xFF;
        core.execute(Command::PowerCycle);
        assert_eq!(core.z80.pc, 0);
        assert_eq!(core.z80_ram[0], 0);
    }

    /// Regression test for the Z80 `VBlank` interrupt cadence.
    ///
    /// The VDP holds the Z80 /INT asserted for a single scanline per frame.
    /// A previous bug held it for ~38 scanlines, so a sound driver that
    /// re-enables interrupts inside its handler re-took the `VBlank` interrupt
    /// dozens of times per frame (making music tempo run wildly too fast).
    /// This drives a tiny Z80 program with a `VInt` handler that increments a
    /// counter and asserts it runs EXACTLY ONCE per frame.
    #[test]
    fn z80_vblank_interrupt_fires_once_per_frame() {
        // Inert 68000 ROM: reset vectors + a branch-to-self so the 68000 spins
        // harmlessly and never touches Z80 control ports or Z80 RAM.
        let mut rom = vec![0u8; 512];
        rom[0..4].copy_from_slice(&0x00FF_0000u32.to_be_bytes()); // initial SSP
        rom[4..8].copy_from_slice(&0x0000_0008u32.to_be_bytes()); // initial PC
        rom[8] = 0x60; // BRA.S
        rom[9] = 0xFE; // -2  → branch to self (infinite, no memory writes)

        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom));

        // Z80 program in sound RAM:
        //   0x0000: LD SP,0x1FF0   ; valid stack in Z80 RAM for INT push/RET
        //   0x0003: EI
        //   0x0004: HALT           ; wait for the VBlank interrupt
        //   0x0005..0x0037: HALT   ; RET from the handler lands here → re-HALT
        // Interrupt vector (IM 0/1 → 0x0038):
        //   0x0038: LD HL,0x1F00   ; counter address
        //   0x003B: INC (HL)       ; count this interrupt
        //   0x003C: LD B,0x40
        //   0x003E: DJNZ $         ; ~800 T-state delay so the handler spans
        //                          ; more than one scanline (like a real driver)
        //   0x0040: EI             ; re-enable interrupts before returning
        //   0x0041: RET
        core.z80_ram.fill(0x76); // HALT everywhere by default
        let boot = [0x31u8, 0xF0, 0x1F, 0xFB, 0x76]; // LD SP,1FF0 ; EI ; HALT
        core.z80_ram[..boot.len()].copy_from_slice(&boot);
        let handler = [
            0x21u8, 0x00, 0x1F, // LD HL,0x1F00
            0x34, // INC (HL)
            0x06, 0x40, // LD B,0x40
            0x10, 0xFE, // DJNZ $-0
            0xFB, // EI
            0xC9, // RET
        ];
        core.z80_ram[0x0038..0x0038 + handler.len()].copy_from_slice(&handler);
        core.z80_ram[0x1F00] = 0; // counter

        // Bring the Z80 out of reset with the bus granted to it.
        core.z80 = z80::Z80::new();
        core.z80_arbiter = Z80Arbiter::from_parts(false, false, 0, false);

        core.execute(Command::StepFrame);

        assert_eq!(
            core.z80_ram[0x1F00], 1,
            "VBlank handler must run exactly once per frame, got {} times",
            core.z80_ram[0x1F00]
        );
    }

    /// NTSC frame length must be exactly 896,040 master ticks (59.9227 Hz).
    ///
    /// The CPU/scheduler master clock is advanced to per-scanline master-tick
    /// boundaries (not a fixed 488-CPU-cycle budget), so the long-run average
    /// frame length converges to `LINES_PER_FRAME_NTSC *
    /// MASTER_TICKS_PER_LINE_H40 = 896_040`.
    #[test]
    fn ntsc_frame_advances_master_clock_by_896040() {
        const FRAMES: u64 = 10;
        use crate::timing::MASTER_TICKS_PER_FRAME_NTSC;

        // The derived constant is the exact hardware value.
        assert_eq!(MASTER_TICKS_PER_FRAME_NTSC, 896_040);

        // Inert 68000 ROM: reset vectors + branch-to-self, so the CPU spins
        // harmlessly consuming cycles for the whole frame (no DMA, no halt).
        let mut rom = vec![0u8; 512];
        rom[0..4].copy_from_slice(&0x00FF_0000u32.to_be_bytes()); // initial SSP
        rom[4..8].copy_from_slice(&0x0000_0008u32.to_be_bytes()); // initial PC
        rom[8] = 0x60; // BRA.S
        rom[9] = 0xFE; // -2  → branch to self

        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom));

        // Measure the running average over several frames. A single frame can
        // overshoot the ideal boundary by at most one instruction's worth of
        // master ticks (the last scanline's final instruction steps past the
        // boundary); because boundaries are carried forward absolutely, that
        // overshoot rolls into the next frame, so the AVERAGE converges to the
        // exact 896_040.
        let start = core.master_ticks();
        for _ in 0..FRAMES {
            core.execute(Command::StepFrame);
        }
        let total = core.master_ticks() - start;
        let avg = total as f64 / FRAMES as f64;

        // Tolerance = at most one 68000 instruction's master ticks (worst case
        // DIVS ≈ 158 CPU cycles ≈ 1106 master ticks) amortized over the run.
        let tolerance = 1106.0 / FRAMES as f64 + 1.0;
        assert!(
            (avg - MASTER_TICKS_PER_FRAME_NTSC as f64).abs() <= tolerance,
            "running average {avg} mclk/frame must be within {tolerance} of \
             {MASTER_TICKS_PER_FRAME_NTSC} (total {total} over {FRAMES} frames)"
        );

        // Implied refresh derived from the achieved frame length.
        let hz = MASTER_CLOCK_NTSC as f64 / avg;
        assert!(
            (hz - 59.92).abs() < 0.05,
            "implied NTSC refresh {hz} Hz must be ~59.92 Hz"
        );
    }

    /// Regression test for the Z80 banked `0x8000-0xFFFF` window reaching the
    /// full 68000 address space (not just cartridge ROM).
    ///
    /// A byte the 68000 writes into work RAM must be visible when the Z80 banks
    /// its window to that 68000 address, and a byte the Z80 writes through the
    /// banked window must be visible to the 68000. Previously the window indexed
    /// straight into `self.rom`, so work-RAM banking read 0 and writes were
    /// dropped.
    #[test]
    fn z80_bank_window_reaches_full_68k_address_space() {
        let mut core = GenesisCore::new();

        // Bank the window to work RAM. The Z80 can write it but not read it:
        // reads float high, as in GPGX.
        core.work_ram[0] = 0x5A;
        core.z80_bank = 0xFF_0000;
        assert_eq!(
            z80_bus_with_master_tick(&mut core, 0).read_byte(0x8000),
            0xFF
        );

        // It writes into work RAM through the banked window...
        {
            let mut bus = z80_bus_with_master_tick(&mut core, 0);
            bus.write_byte(0x8020, 0x77);
        }
        // ...and the 68000 observes it.
        {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            assert_eq!(
                bus.read_byte(0xFF_0020),
                0x77,
                "68000 must observe a byte the Z80 banked-wrote into work RAM",
            );
        }
        assert_eq!(core.work_ram[0x0020], 0x77);
    }

    #[test]
    fn timed_ym2612_trace_records_68k_bus_writes() {
        let mut core = core_holding_z80_bus();
        {
            let mut bus = core_bus_with_master_tick(&mut core, 1_234);
            bus.write_byte(0xA04000, 0x28);
            bus.write_byte(0xA04001, 0x30);
            bus.write_byte(0xA04002, 0x2A);
            bus.write_byte(0xA04003, 0x7F);
        }

        assert_eq!(
            core.ym2612_timed_write_trace(),
            &[
                TimedYm2612Write {
                    master_tick: 1_234,
                    frame: 0,
                    scanline: 0,
                    port: 0,
                    addr: 0x28,
                    value: 0x30,
                },
                TimedYm2612Write {
                    master_tick: 1_234,
                    frame: 0,
                    scanline: 0,
                    port: 1,
                    addr: 0x2A,
                    value: 0x7F,
                },
            ]
        );
    }

    #[test]
    fn timed_ym2612_trace_records_z80_bus_writes_and_can_clear() {
        let mut core = GenesisCore::new();
        {
            let mut bus = z80_bus_with_master_tick(&mut core, 9_876);
            bus.write_byte(0x4000, 0x2B);
            bus.write_byte(0x4001, 0x80);
        }

        assert_eq!(
            core.ym2612_timed_write_trace(),
            &[TimedYm2612Write {
                master_tick: 9_876,
                frame: 0,
                scanline: 0,
                port: 0,
                addr: 0x2B,
                value: 0x80,
            }]
        );

        core.clear_ym2612_timed_write_trace();
        assert_eq!(core.ym2612_timed_write_trace(), []);
    }

    #[test]
    fn timed_psg_trace_records_68k_and_z80_writes() {
        let mut core = GenesisCore::new();
        {
            let mut bus = core_bus_with_master_tick(&mut core, 2_468);
            bus.write_byte(0xC00011, 0x9F);
        }
        {
            let mut bus = z80_bus_with_master_tick(&mut core, 8_642);
            bus.write_byte(0x7F11, 0xE4);
        }

        assert_eq!(
            core.psg_timed_write_trace(),
            &[
                TimedPsgWrite {
                    master_tick: 2_468,
                    frame: 0,
                    scanline: 0,
                    value: 0x9F,
                },
                TimedPsgWrite {
                    master_tick: 8_642,
                    frame: 0,
                    scanline: 0,
                    value: 0xE4,
                },
            ]
        );

        core.clear_psg_timed_write_trace();
        assert_eq!(core.psg_timed_write_trace(), []);
    }

    #[test]
    fn psg_write_through_68k_z80_window_matches_direct_z80_write() {
        // 68000 poking the PSG through its 0xA00000-0xA0FFFF Z80-area window
        // (Z80-side address 0x7F11).
        let mut via_window = core_holding_z80_bus();
        {
            let mut bus = core_bus_with_master_tick(&mut via_window, 0);
            bus.write_byte(0xA0_7F11, 0x9F);
        }
        // The identical byte issued by the Z80 on its own bus at 0x7F11.
        let mut via_z80 = GenesisCore::new();
        {
            let mut bus = z80_bus_with_master_tick(&mut via_z80, 0);
            bus.write_byte(0x7F11, 0x9F);
        }
        // Chip state must be byte-identical between the two paths...
        assert_eq!(via_window.psg, via_z80.psg);
        // ...and the window write must actually reach the chip (regression guard
        // against the old silent no-op).
        assert_ne!(via_window.psg, GenesisCore::new().psg);
    }

    #[test]
    fn bank_register_write_through_68k_z80_window_matches_direct_z80_write() {
        // A recognizable 9-bit pattern shifted in one bit per write.
        let bits = [1u8, 0, 1, 1, 0, 0, 1, 0, 1];

        let mut via_window = core_holding_z80_bus();
        {
            let mut bus = core_bus_with_master_tick(&mut via_window, 0);
            for &b in &bits {
                bus.write_byte(0xA0_6000, b);
            }
        }
        let mut via_z80 = GenesisCore::new();
        {
            let mut bus = z80_bus_with_master_tick(&mut via_z80, 0);
            for &b in &bits {
                bus.write_byte(0x6000, b);
            }
        }
        assert_eq!(via_window.z80_bank, via_z80.z80_bank);
        assert_ne!(
            via_window.z80_bank, 0,
            "window bank write must reach the bank register"
        );
    }

    #[test]
    fn psg_word_write_through_68k_z80_window_matches_direct_z80_write() {
        // F27 (word path): `move.w #$9F00,$A07F10`. The Z80 bus is 8 bits wide,
        // so the PSG receives the even (high) byte, as from a Z80 byte write.
        let mut via_window = core_holding_z80_bus();
        {
            let mut bus = core_bus_with_master_tick(&mut via_window, 0);
            bus.write_word(0xA0_7F10, 0x9F00);
        }
        let mut via_z80 = GenesisCore::new();
        {
            let mut bus = z80_bus_with_master_tick(&mut via_z80, 0);
            bus.write_byte(0x7F11, 0x9F);
        }
        assert_ne!(via_window.psg, GenesisCore::new().psg);
        assert_eq!(via_window.psg, via_z80.psg);
        // The audio renderer replays the timed trace, so the write must be in it.
        let values: Vec<u8> = via_window
            .psg_timed_write_trace
            .iter()
            .map(|w| w.value)
            .collect();
        assert_eq!(values, [0x9F]);
    }

    #[test]
    fn bank_register_word_write_through_68k_z80_window_matches_direct_z80_write() {
        // F27 (word path): each `move.w` to 0xA06000 shifts in bit 0 of the
        // high byte (the byte on the 8-bit Z80 bus); the low byte is ignored.
        let bits = [1u8, 0, 1, 1, 0, 0, 1, 0, 1];

        let mut via_window = core_holding_z80_bus();
        {
            let mut bus = core_bus_with_master_tick(&mut via_window, 0);
            for &b in &bits {
                // Low byte deliberately has the opposite bit 0.
                bus.write_word(0xA0_6000, (u16::from(b) << 8) | u16::from(b ^ 1));
            }
        }
        let mut via_z80 = GenesisCore::new();
        {
            let mut bus = z80_bus_with_master_tick(&mut via_z80, 0);
            for &b in &bits {
                bus.write_byte(0x6000, b);
            }
        }
        assert_ne!(via_window.z80_bank, 0);
        assert_eq!(via_window.z80_bank, via_z80.z80_bank);
    }

    #[test]
    fn vdp_port_psg_word_write_is_audible() {
        // Regression: a word write to the PSG port (0xC00010) changed the PSG
        // but skipped the timed trace the audio renderer replays, so it was
        // never heard. It must match a byte write to 0xC00011.
        let mut by_word = GenesisCore::new();
        {
            let mut bus = core_bus_with_master_tick(&mut by_word, 0);
            bus.write_word(0xC0_0010, 0x009F);
        }
        let mut by_byte = GenesisCore::new();
        {
            let mut bus = core_bus_with_master_tick(&mut by_byte, 0);
            bus.write_byte(0xC0_0011, 0x9F);
        }
        assert_eq!(by_word.psg, by_byte.psg);
        let word_trace: Vec<u8> = by_word
            .psg_timed_write_trace
            .iter()
            .map(|w| w.value)
            .collect();
        let byte_trace: Vec<u8> = by_byte
            .psg_timed_write_trace
            .iter()
            .map(|w| w.value)
            .collect();
        assert_eq!(word_trace, [0x9F]);
        assert_eq!(word_trace, byte_trace);
    }

    #[test]
    fn z80_window_write_only_regs_read_back_as_open_bus() {
        // Reverse direction: the bank register (0x6000) and PSG (0x7F11) are
        // write-only on hardware, so reads through the 68000 window return the
        // Z80-area open-bus value (0xFF) — the existing behavior, unaffected by
        // routing the writes. BUSREQ (0xA11100, a different region) still works.
        let mut core = core_holding_z80_bus();
        let (bank_byte, psg_byte, ym_status) = {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            (
                bus.read_byte(0xA0_6000),
                bus.read_byte(0xA0_7F11),
                bus.read_byte(0xA0_4000),
            )
        };
        assert_eq!(bank_byte, 0xFF);
        assert_eq!(psg_byte, 0xFF);
        // The YM2612 status port at 0xA04000 keeps returning real status.
        assert_eq!(ym_status, core.ym2612.read_status());
    }

    #[test]
    fn z80_window_psg_and_bank_writes_survive_snapshot_roundtrip() {
        // Both routed targets (psg, z80_bank) are already part of the serde
        // snapshot; confirm a window write round-trips through snapshot/restore.
        let mut core = core_holding_z80_bus();
        {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            bus.write_byte(0xA0_7F11, 0x9F);
            for &b in &[1u8, 0, 1, 1] {
                bus.write_byte(0xA0_6000, b);
            }
        }
        let snap = core.snapshot();
        let json = serde_json::to_value(&snap).unwrap();
        let restored: GenesisCoreSnapshot = serde_json::from_value(json).unwrap();
        let mut fresh = GenesisCore::new();
        fresh.restore(&restored);
        assert_eq!(fresh.psg, core.psg);
        assert_eq!(fresh.z80_bank, core.z80_bank);
    }

    #[test]
    fn soft_reset_sets_status_register_to_0x2700() {
        use crate::cpu::StatusRegister;
        let mut core = GenesisCore::new();
        // Dirty the SR the way running game code would (mask lowered, T set).
        core.cpu.sr = StatusRegister::new(0x8000);
        core.reset();
        assert_eq!(core.cpu.sr.0, 0x2700);
        assert!(core.cpu.sr.supervisor());
        assert_eq!(core.cpu.sr.interrupt_mask(), 7);
        assert!(!core.cpu.sr.flag(StatusRegister::T));
    }

    #[test]
    fn live_audio_resampler_matches_accumulated_reference() {
        let mut core = GenesisCore::new();
        core.audio_sample_rate = 44_100.0;
        core.execute(Command::SetAudioOutputConfig(Box::new(
            AudioOutputConfig::model1_va2(),
        )));
        configure_two_op_fm_tone(&mut core.ym2612);
        core.audio_ym2612 = core.ym2612.clone();

        while core.audio_buffer.len() < 4096 * 2 {
            core.collect_audio_samples();
        }

        let actual = core.audio_buffer[..4096 * 2].to_vec();
        let expected = render_reference_fm_audio(4096);

        let corr = cross_correlation(&actual, &expected);
        let rms_ratio = rms(&actual) / rms(&expected).max(1e-9);

        assert!(
            corr > 0.995,
            "live resampler correlation too low: {corr:.6}"
        );
        assert!(
            (0.98..=1.02).contains(&rms_ratio),
            "live resampler RMS ratio out of range: {rms_ratio:.6}"
        );
    }

    #[test]
    fn first_order_low_pass_heavily_attenuates_ultrasonic_input() {
        let mut filter = FirstOrderLowPassFilter::new(PSG_LPF_B0, PSG_LPF_B1, PSG_LPF_A1);
        let mut input = Vec::with_capacity(4096);
        let mut output = Vec::with_capacity(4096);

        for idx in 0..4096 {
            let sample = if idx % 2 == 0 { 1.0 } else { -1.0 };
            input.push(sample);
            output.push(filter.filter(sample));
        }

        let input_rms = rms(&input[512..]);
        let output_rms = rms(&output[512..]);

        assert!(
            output_rms < input_rms * 0.02,
            "expected native low-pass to crush Nyquist-ish energy, got ratio {:.4}",
            output_rms / input_rms.max(1e-9)
        );
    }

    #[test]
    fn fir_filter_matches_impulse_response() {
        let mut filter = AudioFilterState::from_spec(AudioFilterSpec::Fir {
            taps: [0.84, 0.12, 0.04, 0.0, 0.0],
        });
        let impulse = [1.0, 0.0, 0.0, 0.0, 0.0];
        let output: Vec<f32> = impulse
            .iter()
            .map(|&sample| filter.filter(sample))
            .collect();

        assert!((output[0] - 0.84).abs() < 1e-6);
        assert!((output[1] - 0.12).abs() < 1e-6);
        assert!((output[2] - 0.04).abs() < 1e-6);
        assert!(output[3].abs() < 1e-6);
        assert!(output[4].abs() < 1e-6);
    }

    #[test]
    fn sample_delay_outputs_prior_samples() {
        let mut delay = SampleDelay::new(2);
        let input = [1.0, 0.5, -0.25, 0.75];
        let output: Vec<f32> = input.iter().map(|&sample| delay.filter(sample)).collect();

        assert!(output[0].abs() < 1e-6);
        assert!(output[1].abs() < 1e-6);
        assert!((output[2] - 1.0).abs() < 1e-6);
        assert!((output[3] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn mid_side_gain_reduces_stereo_width() {
        let (mid, side) = encode_mid_side(1.0, -1.0);
        let (left, right) = decode_mid_side(mid, side * 0.5);

        assert!((left - 0.5).abs() < 1e-6);
        assert!((right + 0.5).abs() < 1e-6);
    }

    fn filtered_sine_rms(spec: AudioFilterSpec, frequency_hz: f32, sample_rate_hz: f32) -> f32 {
        let mut filter = AudioFilterState::from_spec(spec);
        let mut output = Vec::with_capacity(8192);
        for idx in 0..8192 {
            let phase = 2.0 * core::f32::consts::PI * frequency_hz * idx as f32 / sample_rate_hz;
            output.push(filter.filter(phase.sin()));
        }
        rms(&output[2048..])
    }

    #[test]
    fn eq_stages_shape_frequency_response() {
        let sample_rate_hz = 44_100.0;

        let low_shelf = biquad_eq_filter_spec(AudioEqStage::low_shelf(110.0, -8.0), sample_rate_hz);
        let low_shelf_80 = filtered_sine_rms(low_shelf, 80.0, sample_rate_hz);
        let low_shelf_500 = filtered_sine_rms(low_shelf, 500.0, sample_rate_hz);
        assert!(
            low_shelf_80 < low_shelf_500 * 0.7,
            "expected low shelf to cut bass more than mids, got 80Hz {low_shelf_80:.4} vs 500Hz {low_shelf_500:.4}"
        );

        let peaking =
            biquad_eq_filter_spec(AudioEqStage::peaking(420.0, 0.75, 6.0), sample_rate_hz);
        let peaking_420 = filtered_sine_rms(peaking, 420.0, sample_rate_hz);
        let peaking_1400 = filtered_sine_rms(peaking, 1_400.0, sample_rate_hz);
        assert!(
            peaking_420 > peaking_1400 * 1.5,
            "expected peaking EQ to favor center band, got 420Hz {peaking_420:.4} vs 1400Hz {peaking_1400:.4}"
        );

        let high_shelf =
            biquad_eq_filter_spec(AudioEqStage::high_shelf(2_600.0, -3.5), sample_rate_hz);
        let high_shelf_700 = filtered_sine_rms(high_shelf, 700.0, sample_rate_hz);
        let high_shelf_6000 = filtered_sine_rms(high_shelf, 6_000.0, sample_rate_hz);
        assert!(
            high_shelf_6000 < high_shelf_700 * 0.85,
            "expected high shelf to cut treble more than mids, got 700Hz {high_shelf_700:.4} vs 6kHz {high_shelf_6000:.4}"
        );
    }

    #[test]
    fn snapshot_restore_roundtrip() {
        let rom = vec![0u8; 0x8000];
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom));

        // Advance to a non-trivial state.
        for _ in 0..10 {
            core.execute(Command::StepFrame);
        }
        let snap = core.snapshot();

        // Run forward and capture the reference framebuffer.
        for _ in 0..10 {
            core.execute(Command::StepFrame);
        }
        let fb_forward = core.framebuffer_rgba().to_vec();
        let snap_forward = core.snapshot();

        // Restore and replay the same frames — must reproduce exactly.
        core.restore(&snap);
        assert_eq!(core.frame_count(), snap.frame_count);
        for _ in 0..10 {
            core.execute(Command::StepFrame);
        }
        let fb_replay = core.framebuffer_rgba().to_vec();

        assert_eq!(fb_forward, fb_replay, "framebuffers diverged after restore");
        assert!(
            core.snapshot() == snap_forward,
            "snapshot state diverged after restore+replay"
        );
    }

    /// Deterministic scripted controller input for frame `frame`.
    fn scripted_buttons(frame: u64) -> u16 {
        // A fixed, frame-dependent bit pattern. The exact semantics are
        // irrelevant — both runs receive the identical stream, so the emulator
        // must reach identical state.
        let mut b = 0u16;
        if frame.is_multiple_of(2) {
            b |= 0x0001;
        }
        if frame.is_multiple_of(3) {
            b |= 0x0010;
        }
        if frame.is_multiple_of(5) {
            b |= 0x0020;
        }
        if frame.is_multiple_of(7) {
            b |= 0x0008;
        }
        b
    }

    #[test]
    fn determinism_frame_to_frame() {
        let rom = vec![0u8; 0x8000];
        let mut a = GenesisCore::new();
        let mut b = GenesisCore::new();
        a.execute(Command::LoadRom(rom.clone()));
        b.execute(Command::LoadRom(rom));

        for frame in 0..120u64 {
            let buttons = scripted_buttons(frame);
            a.execute(Command::SetControllerState { port: 0, buttons });
            b.execute(Command::SetControllerState { port: 0, buttons });
            a.execute(Command::StepFrame);
            b.execute(Command::StepFrame);
        }

        let sa = a.snapshot();
        let sb = b.snapshot();
        assert!(sa == sb, "snapshot state diverged between identical runs");
        // Byte-equal serialized snapshots.
        let ja = serde_json::to_vec(&sa).unwrap();
        let jb = serde_json::to_vec(&sb).unwrap();
        assert_eq!(ja, jb, "serialized snapshots are not byte-equal");
        // Framebuffers identical.
        assert_eq!(
            a.framebuffer_rgba(),
            b.framebuffer_rgba(),
            "framebuffers diverged between identical runs"
        );
    }

    #[test]
    fn rewind_roundtrip() {
        const F: u64 = 120;
        const R: u32 = 30;
        let rom = vec![0u8; 0x8000];

        // Core under test, rewind on (the default only with `std`).
        let mut core = GenesisCore::with_options(CoreOptions::desktop());
        core.execute(Command::LoadRom(rom.clone()));
        // Reference core that never rewinds.
        let mut reference = GenesisCore::new();
        reference.execute(Command::LoadRom(rom));

        for frame in 0..F {
            let buttons = scripted_buttons(frame);
            core.execute(Command::SetControllerState { port: 0, buttons });
            reference.execute(Command::SetControllerState { port: 0, buttons });
            core.execute(Command::StepFrame);
            reference.execute(Command::StepFrame);
        }

        let ref_snap = reference.snapshot();
        let ref_fb = reference.framebuffer_rgba().to_vec();
        assert_eq!(core.frame_count(), F);

        // Rewind, then replay the same input stream for the abandoned frames.
        core.execute(Command::Rewind { frames: R });
        assert_eq!(core.frame_count(), F - u64::from(R));
        for frame in (F - u64::from(R))..F {
            let buttons = scripted_buttons(frame);
            core.execute(Command::SetControllerState { port: 0, buttons });
            core.execute(Command::StepFrame);
        }
        assert_eq!(core.frame_count(), F);

        assert!(
            core.snapshot() == ref_snap,
            "state after rewind+replay differs from the never-rewound reference"
        );
        assert_eq!(
            serde_json::to_vec(&core.snapshot()).unwrap(),
            serde_json::to_vec(&ref_snap).unwrap(),
            "serialized state after rewind+replay is not byte-equal to reference"
        );
        assert_eq!(
            core.framebuffer_rgba(),
            ref_fb.as_slice(),
            "framebuffer after rewind+replay differs from reference"
        );
    }

    /// Reports snapshot size, capture cost, and naive-vs-delta memory.
    /// Run with `cargo test -p genesoxide-core rewind_measurements -- --nocapture`.
    #[test]
    fn rewind_measurements() {
        const WINDOW_FRAMES: u64 = 1800;
        let rom = vec![0u8; 0x8000];
        let mut core = GenesisCore::new();
        // Rewind is off by default without the `std` feature.
        core.execute(Command::SetRewindConfig(CoreOptions::desktop().rewind));
        core.execute(Command::LoadRom(rom));

        // Warm up to a representative state.
        for _ in 0..120 {
            core.execute(Command::StepFrame);
        }

        let snap = core.snapshot();
        let json_bytes = serde_json::to_vec(&snap).unwrap().len();
        let bin_bytes = core.save_state().unwrap().len();

        // Time snapshot capture.
        let iters = 200;
        let start = std::time::Instant::now();
        for _ in 0..iters {
            let s = core.snapshot();
            std::hint::black_box(&s);
        }
        let per_capture = start.elapsed() / iters;

        // Fill a full 30s window (default config = 1800 frames) and measure the
        // compressed timeline against a naive full-snapshot ring buffer.
        for _ in 0..WINDOW_FRAMES {
            core.execute(Command::StepFrame);
        }
        let delta_bytes = core.rewind_memory_used();
        let naive_bytes = (bin_bytes as u64) * WINDOW_FRAMES;

        eprintln!("=== rewind measurements (synthetic 0x8000 ROM) ===");
        eprintln!(
            "snapshot serialized size: {bin_bytes} bytes (save state), {json_bytes} bytes (serde_json)"
        );
        eprintln!("snapshot capture time: {per_capture:?} per snapshot");
        eprintln!(
            "naive ring buffer (30s @ 60fps = {} frames x {} B): {} bytes ({:.2} MB)",
            WINDOW_FRAMES,
            bin_bytes,
            naive_bytes,
            naive_bytes as f64 / (1024.0 * 1024.0)
        );
        eprintln!(
            "anchor+delta timeline actual: {} bytes ({:.2} MB), frames_available={}",
            delta_bytes,
            delta_bytes as f64 / (1024.0 * 1024.0),
            core.rewind_frames_available()
        );
        eprintln!(
            "compression ratio: {:.1}x",
            naive_bytes as f64 / delta_bytes.max(1) as f64
        );

        assert!(delta_bytes > 0);
        assert!((delta_bytes as u64) < naive_bytes);
    }

    // ---- VInt-latch + CPU-stall-on-DMA integration tests (regression coverage
    //      for the SGDK-black-screen fix). These drive the real step_frame /
    //      step_scanline paths, not the individual VDP helpers. ----

    /// A V-interrupt raised while the 68000 is masked (SR I-mask = 7) is not
    /// dropped: the VDP latches the pending flag and delivery is attempted on
    /// every subsequent scanline. Status bit 7 (VIP) reflects the latch.
    #[test]
    fn vint_pending_latches_across_masked_frames() {
        let mut core = GenesisCore::new();
        // Small ROM whose CPU code doesn't matter: we drive the VDP directly and
        // step frames. `LoadRom` resets the CPU and installs the reset SR
        // (currently mask 0), so raise the mask to 7 up front to simulate the
        // real SGDK boot behaviour (interrupts disabled during setup).
        core.execute(Command::LoadRom(vec![0u8; 0x8000]));
        core.cpu.sr.set_interrupt_mask(7);
        // Enable V-interrupts on the VDP (reg 1 bit 5).
        core.vdp.write_control(0x8120, None);

        // Advance a single frame — VBlank hits and the VIP flag must latch.
        core.execute(Command::StepFrame);
        let vdp_after_frame = core.vdp_snapshot();
        assert!(
            vdp_after_frame.vint_pending,
            "V-interrupt raised while the CPU mask=7 must be latched, not dropped"
        );
        assert_ne!(
            core.vdp.read_status() & 0x0080,
            0,
            "status bit 7 (VIP) is set while the interrupt is latched"
        );
    }

    /// Dropping the CPU mask below 6 lets the previously-latched V-interrupt
    /// fire: after delivery the CPU is at the V-blank handler's vector target
    /// (auto-vector 0x78) and the VIP latch is cleared. Without the latch, a
    /// `VInt` raised while mask = 7 would be lost forever — this is the exact
    /// hardware behavior SGDK's V-blank-driven tilemap flush relies on.
    #[test]
    fn latched_vint_fires_when_cpu_mask_drops() {
        // A minimal hand-assembled ROM whose reset vector points at a NOP and
        // whose level-6 auto-vector points at a known "handler" PC.  The
        // handler body is one NOP followed by `bra.s *` so the CPU parks there
        // once the interrupt is taken and we can identify delivery by checking
        // core.cpu.pc.
        const HANDLER_PC: u32 = 0x00_0400;
        let mut rom = vec![0u8; 0x8000];
        // Reset vectors: SSP = 0x00FF0000, PC = 0x00000200.
        rom[0x0000..0x0004].copy_from_slice(&[0x00, 0xFF, 0x00, 0x00]);
        rom[0x0004..0x0008].copy_from_slice(&[0x00, 0x00, 0x02, 0x00]);
        // Level-6 (V-blank) auto-vector at byte offset 0x60 + 6*4 = 0x78.
        rom[0x0078..0x007C].copy_from_slice(&HANDLER_PC.to_be_bytes());
        // Handler @ HANDLER_PC: NOP; BRA.S *  → the CPU sits at HANDLER_PC + 2.
        rom[HANDLER_PC as usize..HANDLER_PC as usize + 4].copy_from_slice(&[
            0x4E, 0x71, // NOP
            0x60, 0xFE, // BRA.S *
        ]);
        // Reset entry @ 0x200: BRA.S *  → CPU sits at 0x200 while ints are
        // masked (executes an infinite branch to self, one instruction per
        // scanline, never touches memory).
        rom[0x0200..0x0204].copy_from_slice(&[0x60, 0xFE, 0x4E, 0x71]);

        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom));

        // Force the CPU into mask-7 state and enable V-interrupts on the VDP
        // (reg 1 bit 5 = 0x20). Setting the mask BEFORE StepFrame is
        // load-bearing: the SGDK boot path holds mask 7 through V-blank and
        // the fix must latch the VInt across that window rather than dropping
        // it.
        core.cpu.sr.set_interrupt_mask(7);
        core.vdp.write_control(0x8120, None);

        // Step one frame at mask 7: the VInt is raised at V-blank, cannot be
        // taken, and must be latched. Neither PC nor the VIP latch may change
        // as a result of the CPU executing masked code.
        core.execute(Command::StepFrame);
        assert!(
            core.vdp_snapshot().vint_pending,
            "V-int raised at mask 7 must be latched (VIP flag set), not dropped"
        );
        assert_ne!(
            core.cpu.pc,
            HANDLER_PC + 2,
            "handler must NOT have been entered while the CPU mask is 7"
        );

        // Drop the mask so the latched VInt becomes deliverable, then step
        // another frame.  Delivery fires within the first few scanlines: once
        // taken, deliver_interrupt raises the mask to 6, the handler runs its
        // NOP, and the CPU parks at HANDLER_PC + 2 for the rest of the frame.
        // The observable end state is `PC = HANDLER_PC + 2` (the BRA.S self
        // loop).  Note that this same frame will *also* re-latch VIP at its
        // own V-blank; that later latch is a separate event and is not what
        // this test observes.
        core.cpu.sr.set_interrupt_mask(0);
        core.execute(Command::StepFrame);
        assert_eq!(
            core.cpu.pc,
            HANDLER_PC + 2,
            "CPU should now be parked at the V-blank handler's BRA.S self-loop"
        );
    }

    /// While the VDP holds the bus for a DMA transfer the 68000 must be
    /// stalled — it advances scheduler cycles but does not execute any
    /// instructions until the DMA-busy countdown drains.
    #[test]
    fn cpu_stalls_while_dma_holds_the_bus() {
        let mut core = GenesisCore::new();
        // Ordinary short ROM; the reset vector's stop word makes the CPU sit
        // at CODE_START so it isn't wandering during the stall.
        let mut rom = vec![0u8; 0x8000];
        rom[0x0000] = 0x00;
        rom[0x0001] = 0xFF;
        rom[0x0002] = 0x00;
        rom[0x0003] = 0x00;
        rom[0x0004] = 0x00;
        rom[0x0005] = 0x00;
        rom[0x0006] = 0x02;
        rom[0x0007] = 0x00;
        rom[0x0200] = 0x4E; // NOP
        rom[0x0201] = 0x71;
        rom[0x0202] = 0x60; // bra.s *
        rom[0x0203] = 0xFC;
        core.execute(Command::LoadRom(rom));

        // Program a large 68K→VRAM DMA via the VDP's public control interface
        // and execute it, so the DMA-busy cycle countdown is charged. The
        // transfer is bigger than any single scanline could burn, so the stall
        // remains asserted across a StepScanline call.
        core.vdp.write_control(0x8F02, None); // autoinc = 2
        core.vdp.write_control(0x9300, None); // DMA length low  = 0x00
        core.vdp.write_control(0x9440, None); // DMA length high = 0x40  → length = 0x4000 words
        core.vdp.write_control(0x9500, None); // DMA src low  = 0x00
        core.vdp.write_control(0x9600, None); // DMA src mid  = 0x00
        core.vdp.write_control(0x9700, None); // DMA src high = 0x00 (mode 68K→VRAM)
        core.vdp.write_control(0x8154, None); // reg 1 = 0x54: DMA enable + VInt (display off)
        // Command word pair: VRAM write + DMA at address 0xE000.
        core.vdp.write_control(0x4000, None); // hi word: CD1..0 = 01 (VRAM), addr[13..0] = 0x0000
        core.vdp.write_control(0x0083, None); // lo word: CD5 = 1 (DMA), addr[15..14] = 3 → 0xE000
        // The DMA runs synchronously via the core's execute path; step a couple
        // of instructions to trigger it (LoadRom placed a NOP/bra.s at 0x200).
        let cpu_cycles_before_trigger = core.cpu.cycles;
        // Manually drive the DMA (the core normally does this from step_cpu when
        // dma_pending is observed after an instruction; here we short-circuit).
        core.execute_vdp_dma();
        let cycles_charged = core.vdp.dma_busy_cpu_cycles();
        assert!(
            cycles_charged > 0,
            "run_dma must have charged the DMA-busy cycle budget"
        );
        let _ = cpu_cycles_before_trigger;

        let pc_before = core.cpu.pc;
        let cpu_cycles_before = core.cpu.cycles;
        // Step one scanline's worth of frame progression.
        core.execute(Command::StepScanline);
        // The CPU is stalled: PC unchanged, but CPU cycles advanced.
        assert_eq!(
            core.cpu.pc, pc_before,
            "68000 must not advance PC while DMA holds the bus"
        );
        assert!(
            core.cpu.cycles > cpu_cycles_before,
            "the scheduler still advances by the stall's cycle budget"
        );
        // DMA-busy drains as those cycles are burned.
        assert!(
            core.vdp.dma_busy_cpu_cycles() < cycles_charged,
            "advance_dma_busy must decrement the countdown as the stall consumes cycles"
        );
    }

    // ---- SSF2 (Sega) >4MB bank mapper ----

    /// Builds a synthetic ROM of `banks` physical 512KB banks, where every byte
    /// of bank K equals K. Reading any address therefore reveals which physical
    /// bank the mapper resolved it to.
    fn ssf2_marker_rom(banks: usize) -> Vec<u8> {
        let mut rom = vec![0u8; banks * SSF2_BANK_SIZE];
        for b in 0..banks {
            let start = b * SSF2_BANK_SIZE;
            rom[start..start + SSF2_BANK_SIZE].fill(b as u8);
        }
        rom
    }

    #[test]
    fn mapper_for_rom_selects_by_size() {
        assert_eq!(Mapper::for_rom(1024), Mapper::Flat);
        assert_eq!(Mapper::for_rom(0x40_0000), Mapper::Flat); // exactly 4MB
        assert_eq!(
            Mapper::for_rom(0x40_0001),
            Mapper::Ssf2 {
                banks: [0, 1, 2, 3, 4, 5, 6, 7]
            }
        );
        assert_eq!(
            Mapper::for_rom(0x80_0000), // 8MB
            Mapper::Ssf2 {
                banks: [0, 1, 2, 3, 4, 5, 6, 7]
            }
        );
    }

    #[test]
    fn mapper_ssf2_rom_offset_identity_and_switch() {
        let mut m = Mapper::Ssf2 {
            banks: [0, 1, 2, 3, 4, 5, 6, 7],
        };
        // Default banks map address 1:1 to offset.
        assert_eq!(m.rom_offset(0x00_0000), 0);
        assert_eq!(m.rom_offset(0x08_00AB), 0x08_00AB);
        assert_eq!(m.rom_offset(0x38_0000), 0x38_0000);
        // Switch window 1 (0x080000-0x0FFFFF) to physical bank N.
        assert!(m.write_bank_register(0xA1_30F3, 5));
        assert_eq!(m.rom_offset(0x08_0000), 5 * SSF2_BANK_SIZE);
        assert_eq!(m.rom_offset(0x08_00AB), 5 * SSF2_BANK_SIZE + 0xAB);
        // Window 0 stays fixed to bank 0 regardless.
        assert_eq!(m.rom_offset(0x00_0010), 0x10);
    }

    #[test]
    fn mapper_bank_register_address_decoding() {
        let mut m = Mapper::Ssf2 {
            banks: [0, 1, 2, 3, 4, 5, 6, 7],
        };
        // 0xA130F1 is the SRAM-enable register, NOT a bank register.
        assert!(!m.write_bank_register(0xA1_30F1, 3));
        assert_eq!(
            m,
            Mapper::Ssf2 {
                banks: [0, 1, 2, 3, 4, 5, 6, 7]
            }
        );
        // Even addresses in the block are not bank registers either.
        assert!(!m.write_bank_register(0xA1_30F4, 3));
        // The seven odd registers 0xA130F3..0xA130FF steer windows 1..=7.
        let regs = [
            0xA1_30F3u32,
            0xA1_30F5,
            0xA1_30F7,
            0xA1_30F9,
            0xA1_30FB,
            0xA1_30FD,
            0xA1_30FF,
        ];
        for (i, &addr) in regs.iter().enumerate() {
            assert!(m.write_bank_register(addr, 0x20 + i as u8));
        }
        if let Mapper::Ssf2 { banks } = m {
            assert_eq!(banks, [0, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26]);
        } else {
            panic!("expected Ssf2");
        }
        // Just past the last register is out of range.
        assert!(!m.write_bank_register(0xA1_3101, 3));
    }

    #[test]
    fn mapper_ssf2_bank_switch_read_through() {
        use crate::cpu::execute::Bus as _;
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(ssf2_marker_rom(10))); // 5MB, banks 0..9
        assert!(matches!(core.mapper, Mapper::Ssf2 { .. }));
        let mut bus = core_bus_with_master_tick(&mut core, 0);
        // Default (identity) mapping: each window reads its like-numbered bank.
        assert_eq!(bus.read_byte(0x00_0000), 0); // window 0 -> bank 0
        assert_eq!(bus.read_byte(0x08_0000), 1); // window 1 -> bank 1
        assert_eq!(bus.read_byte(0x10_0000), 2); // window 2 -> bank 2
        // Switch window 1 to physical bank 7 via the 68k write path.
        bus.write_byte(0xA1_30F3, 7);
        assert_eq!(bus.read_byte(0x08_0000), 7);
        assert_eq!(bus.read_byte(0x0F_FFFF), 7); // still within window 1
        // Window 0 is always fixed to bank 0, regardless of switches.
        assert_eq!(bus.read_byte(0x00_0000), 0);
        // Other windows are unaffected by the window-1 switch.
        assert_eq!(bus.read_byte(0x10_0000), 2);
    }

    #[test]
    fn mapper_ssf2_upper_banks_reachable() {
        use crate::cpu::execute::Bus as _;
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(ssf2_marker_rom(10))); // banks 0..9
        // Window 7 near the top of the 4MB window resolves to bank 7's region,
        // i.e. ROM offset >= 0x380000 -- NOT masked down below 4MB.
        assert_eq!(core.mapper.rom_offset(0x38_0000), 0x38_0000);
        assert_eq!(core.mapper.rom_offset(0x3F_FFFF), 0x3F_FFFF);
        let mut bus = core_bus_with_master_tick(&mut core, 0);
        assert_eq!(bus.read_byte(0x38_0000), 7);
        assert_eq!(bus.read_byte(0x3F_FFFF), 7);
    }

    #[test]
    fn mapper_snapshot_round_trip() {
        use crate::cpu::execute::Bus as _;
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(ssf2_marker_rom(10)));
        {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            bus.write_byte(0xA1_30F3, 9); // window 1 -> bank 9
            assert_eq!(bus.read_byte(0x08_0000), 9);
        }
        let snap = core.snapshot();
        // Restore into a fresh core (ROM is not serialized, so reload it).
        let mut core2 = GenesisCore::new();
        core2.execute(Command::LoadRom(ssf2_marker_rom(10)));
        core2.restore(&snap);
        assert_eq!(
            core2.mapper,
            Mapper::Ssf2 {
                banks: [0, 9, 2, 3, 4, 5, 6, 7]
            }
        );
        let mut bus = core_bus_with_master_tick(&mut core2, 0);
        assert_eq!(bus.read_byte(0x08_0000), 9); // switched bank survived snapshot
    }

    #[test]
    fn mapper_snapshot_default_for_old_saves() {
        // A snapshot deserialized without the `mapper` field must default to Flat
        // (serde default), so pre-mapper save states still load.
        let core = GenesisCore::new();
        let snap = core.snapshot();
        let mut json = serde_json::to_value(&snap).unwrap();
        json.as_object_mut().unwrap().remove("mapper");
        let restored: GenesisCoreSnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(restored.mapper, Mapper::Flat);
    }

    #[test]
    fn mapper_flat_rom_ignores_bank_writes() {
        use crate::cpu::execute::Bus as _;
        let mut core = GenesisCore::new();
        // A small (<=4MB) ROM stays flat.
        core.execute(Command::LoadRom(rom_with_sram(0x00, 0x20_0000, 0x20_FFFF)));
        assert_eq!(core.mapper, Mapper::Flat);
        {
            let mut bus = core_bus_with_master_tick(&mut core, 0);
            bus.write_byte(0xA1_30F3, 7); // no-op on a flat mapper
        }
        assert_eq!(core.mapper, Mapper::Flat); // unchanged
        // Flat mapping masks addresses down to the 4MB window (identity below it).
        assert_eq!(core.mapper.rom_offset(0x00_00AB), 0xAB);
        assert_eq!(core.mapper.rom_offset(0x48_0000), 0x08_0000);
    }
}
