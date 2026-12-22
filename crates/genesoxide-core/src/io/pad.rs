//! A single 3-button or 6-button control pad.
//!
//! A pad is a multiplexer: the console drives the TH line and the pad answers
//! with one group of buttons per level. The 6-button pad also counts TH rising
//! edges, and answers the fourth poll of a burst with X/Y/Z/Mode.
//!
//! [`phase`] and [`count_rise`] are mirrored and proved in
//! `verus/controller_io.rs`.

use serde::{Deserialize, Serialize};

use super::Button;

/// Physical pad type plugged into a controller port.
///
/// A `ThreeButton` pad only ever exposes the classic two-state (TH high/low)
/// read; a `SixButton` pad additionally emits the X/Y/Z/Mode extras through the
/// multi-step TH sequence (see [`Pad::pins`]). Some games misread a 6-button
/// pad, which is why hardware lets Mode at power-on force 3-button behaviour
/// and why the core picks the type from the ROM header by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PadType {
    /// Classic 3-button pad (Up/Down/Left/Right/A/B/C/Start).
    ThreeButton,
    /// 6-button pad (adds X/Y/Z/Mode).
    #[default]
    SixButton,
}

/// Idle timeout, in 68000 cycles, after which the 6-button pad's TH counter
/// resets. The real pad resets ~1.5 ms after the last TH rising edge;
/// 7.67 MHz × 0.0015 s ≈ 11 500 cycles.
pub const SIX_BUTTON_TIMEOUT_CYCLES: u32 = 11_500;

/// 68000 cycles a pad needs to follow a TH line the console releases from low.
///
/// The pull-up has to raise the line (measured on the MK-1650 pad). Decap
/// Attack reads inside this delay and expects the TH-low buttons.
pub const TH_RELEASE_LATENCY_CYCLES: u32 = 172;

/// TH rising edges after which a 6-button pad behaves as a 3-button one until
/// it times out. The counter stops here instead of wrapping.
pub const TH_COUNT_MAX: u8 = 4;

/// The group of buttons a pad puts on its data lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// TH high: C, B, Right, Left, Down, Up.
    High,
    /// TH low: Start, A, 0, 0, Down, Up.
    Low,
    /// Third TH low of a 6-button burst: Start, A, 0, 0, 0, 0. No 3-button pad
    /// can produce this, so games detect the 6-button pad by it.
    Signature,
    /// Fourth TH high of a 6-button burst: C, B, Mode, X, Y, Z.
    Extras,
    /// Fourth TH low of a 6-button burst: Start, A, 1, 1, 1, 1.
    ExtrasLow,
}

/// Selects the button group from the pad type, the TH rising edges counted so
/// far and the TH level the pad's multiplexer sees.
#[must_use]
pub const fn phase(six_button: bool, rises: u8, high: bool) -> Phase {
    if six_button && rises == 2 && !high {
        Phase::Signature
    } else if six_button && rises == 3 {
        if high {
            Phase::Extras
        } else {
            Phase::ExtrasLow
        }
    } else if high {
        Phase::High
    } else {
        Phase::Low
    }
}

/// The rising-edge counter after one more edge: saturates at [`TH_COUNT_MAX`],
/// so a game that polls without pause sees the extras only once.
#[must_use]
pub const fn count_rise(rises: u8) -> u8 {
    if rises < TH_COUNT_MAX {
        rises + 1
    } else {
        TH_COUNT_MAX
    }
}

/// One control pad: held buttons plus the state of its TH multiplexer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
// Save states know the fields by these names.
#[allow(clippy::struct_field_names)]
pub struct Pad {
    /// Held buttons ([`Button`] bit order), bit set = pressed.
    pub(super) buttons: u16,
    /// Level of the TH line.
    th_state: bool,
    /// TH rising edges since the last idle timeout.
    th_count: u8,
    #[serde(default)]
    pub(super) pad_type: PadType,
    /// 68000 cycles since the last TH rising edge.
    #[serde(default)]
    cycles_since_th_write: u32,
    /// 68000 cycles until the multiplexer follows a TH line released to high.
    #[serde(default)]
    th_latency: u32,
}

impl Default for Pad {
    fn default() -> Self {
        Self {
            buttons: 0,
            // TH is an input at power-on, so its pull-up holds it high (Power
            // Instinct and Samurai Shodown depend on this).
            th_state: true,
            th_count: 0,
            pad_type: PadType::default(),
            cycles_since_th_write: 0,
            th_latency: 0,
        }
    }
}

impl Pad {
    /// Returns the pad to its power-on state; type and held buttons stay.
    pub(super) fn power_cycle(&mut self) {
        *self = Self {
            buttons: self.buttons,
            pad_type: self.pad_type,
            ..Self::default()
        };
    }

    /// The seven pins as the console reads them `elapsed` 68000 cycles after
    /// the last [`advance`](Self::advance): bit 6 TH, bits 5-4 and 3-0 buttons,
    /// active low.
    ///
    /// A 6-button burst, starting with TH high:
    ///
    /// | read | TH | bits 5-0    |
    /// |------|----|-------------|
    /// | 1    | 1  | C B R L D U |
    /// | 2    | 0  | S A 0 0 D U |
    /// | 3    | 1  | C B R L D U |
    /// | 4    | 0  | S A 0 0 D U |
    /// | 5    | 1  | C B R L D U |
    /// | 6    | 0  | S A 0 0 0 0 |
    /// | 7    | 1  | C B M X Y Z |
    /// | 8    | 0  | S A 1 1 1 1 |
    ///
    /// Later reads are 3-button ones until the pad times out.
    pub(super) const fn pins(&self, elapsed: u32) -> u8 {
        let idle = self.cycles_since_th_write.saturating_add(elapsed);
        let rises = if idle >= SIX_BUTTON_TIMEOUT_CYCLES {
            0
        } else {
            self.th_count
        };
        let high = self.th_state && self.th_latency <= elapsed;
        let six_button = matches!(self.pad_type, PadType::SixButton);

        let b = self.buttons;
        let direction = (b & 0x0F) as u8;
        let c_b = ((b >> 5) & 0x03) as u8;
        let start_a = held(b, Button::A, 0) | held(b, Button::Start, 1);
        // Bits this phase pulls low.
        let low = match phase(six_button, rises, high) {
            Phase::High => (c_b << 4) | direction,
            Phase::Low => (start_a << 4) | 0x0C | (direction & 0x03),
            Phase::Signature => (start_a << 4) | 0x0F,
            Phase::Extras => (c_b << 4) | self.extras(),
            Phase::ExtrasLow => start_a << 4,
        };
        let th = if self.th_state { 0x40 } else { 0 };
        th | (0x3F & !low)
    }

    /// Held extra buttons as the nibble Mode, X, Y, Z (bit 3 to bit 0).
    pub(super) const fn extras(&self) -> u8 {
        let b = self.buttons;
        held(b, Button::Z, 0)
            | held(b, Button::Y, 1)
            | held(b, Button::X, 2)
            | held(b, Button::Mode, 3)
    }

    /// Held buttons as the nibble Start, A, C, B (bit 3 to bit 0).
    pub(super) const fn start_a_c_b(&self) -> u8 {
        let b = self.buttons;
        held(b, Button::B, 0)
            | held(b, Button::C, 1)
            | held(b, Button::A, 2)
            | held(b, Button::Start, 3)
    }

    /// The console drives TH to `level`.
    pub(super) const fn drive_th(&mut self, level: bool) {
        self.th_latency = 0;
        if level && !self.th_state {
            self.th_count = count_rise(self.th_count);
            self.cycles_since_th_write = 0;
        }
        self.th_state = level;
    }

    /// The console makes TH an input: the pull-up raises it, slowly. The pad
    /// does not count this edge.
    pub(super) const fn release_th(&mut self) {
        if !self.th_state {
            self.th_latency = TH_RELEASE_LATENCY_CYCLES;
        }
        self.th_state = true;
    }

    /// Applies a port write: TH is driven when its direction bit is set.
    pub(super) const fn write(&mut self, data: u8, ctrl: u8) {
        if ctrl & 0x40 != 0 {
            self.drive_th(data & 0x40 != 0);
        } else {
            self.release_th();
        }
    }

    /// Advances the pad's timers by `cycles` 68000 cycles.
    pub(super) const fn advance(&mut self, cycles: u32) {
        self.th_latency = self.th_latency.saturating_sub(cycles);
        self.cycles_since_th_write = self.cycles_since_th_write.saturating_add(cycles);
        if self.cycles_since_th_write >= SIX_BUTTON_TIMEOUT_CYCLES {
            // Clamped so an idle pad has one state, not a growing counter that
            // every rewind delta would have to store.
            self.cycles_since_th_write = SIX_BUTTON_TIMEOUT_CYCLES;
            self.th_count = 0;
        }
    }
}

/// `1 << bit` when `button` is held, else 0.
const fn held(buttons: u16, button: Button, bit: u8) -> u8 {
    if buttons & button.mask() != 0 {
        1 << bit
    } else {
        0
    }
}
