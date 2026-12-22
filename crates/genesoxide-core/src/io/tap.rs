//! Multitaps: the Sega Team Player and the EA 4-Way Play.
//!
//! The Team Player is a sequencer on one port. The console lowers TH to start
//! and then toggles TR; the tap answers each edge with the next nibble and
//! copies TR to TL as its acknowledge. The 4-Way Play spans both ports: port 2
//! picks a pad and port 1 reads it as if it were plugged in directly.

use serde::{Deserialize, Serialize};

use super::pad::{Pad, PadType};

/// TH line of a port.
const TH: u8 = 0x40;
/// TR line of a port (the console's request line).
const TR: u8 = 0x20;

/// Nibbles before the button data: idle, start, two acknowledges and one pad
/// type per socket.
const HEADER_STEPS: u8 = 8;

/// Position in the Team Player's answer sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamPlayer {
    /// Levels of the lines the console drives.
    lines: u8,
    /// TH/TR edges since TH went low.
    step: u8,
}

impl Default for TeamPlayer {
    fn default() -> Self {
        Self {
            lines: TH | TR,
            step: 0,
        }
    }
}

impl TeamPlayer {
    /// Applies a port write (`ctrl` bit set = the console drives that line).
    pub(super) const fn write(&mut self, data: u8, ctrl: u8) {
        let lines = (self.lines & !ctrl) | (data & ctrl);
        if lines & TH != 0 {
            self.step = 0;
        } else if (self.lines ^ lines) & (TH | TR) != 0 {
            self.step = self.step.saturating_add(1);
        }
        self.lines = lines;
    }

    /// The pins the console reads, with `pads` in the four sockets.
    pub(super) fn pins(&self, pads: [&Pad; 4]) -> u8 {
        let acknowledge = (self.lines & TR) >> 1;
        let nibble = match self.step {
            0 => 0x03,
            1 => 0x0F,
            2 | 3 => 0x00,
            // Pad type of each socket: 0 = 3-button, 1 = 6-button.
            step @ 4..HEADER_STEPS => {
                u8::from(pads[usize::from(step - 4)].pad_type == PadType::SixButton)
            }
            step => !Self::held_nibble(pads, step - HEADER_STEPS) & 0x0F,
        };
        acknowledge | nibble
    }

    /// Held buttons in nibble `index` of the data part. Each pad in turn sends
    /// Right-Left-Down-Up, Start-A-C-B and, if it has them, Mode-X-Y-Z.
    fn held_nibble(pads: [&Pad; 4], mut index: u8) -> u8 {
        for pad in pads {
            let nibbles = match pad.pad_type {
                PadType::ThreeButton => 2,
                PadType::SixButton => 3,
            };
            if index < nibbles {
                return match index {
                    0 => (pad.buttons & 0x0F) as u8,
                    1 => pad.start_a_c_b(),
                    _ => pad.extras(),
                };
            }
            index -= nibbles;
        }
        0
    }
}

/// 4-Way Play pad selector: the TH, TR and TL levels port 2 latched last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FourWaySelect(u8);

impl FourWaySelect {
    /// A write to port 2. The adapter latches TH/TR/TL while Up and Down are
    /// both low; lines the console does not drive are pulled high.
    pub(super) const fn write(&mut self, data: u8, ctrl: u8) {
        let lines = data | !ctrl;
        let [up, down] = [lines & 0x01, lines & 0x02];
        if up == 0 && down == 0 {
            self.0 = (lines >> 4) & 0x07;
        }
    }

    /// The pad connected to port 1, or `None` when TH was latched high: port 1
    /// then reads the adapter's identification pattern.
    pub(super) const fn pad(self) -> Option<usize> {
        if self.0 & 0x04 == 0 {
            Some((self.0 & 0x03) as usize)
        } else {
            None
        }
    }

    /// The pad that sees port 1's TH line.
    pub(super) const fn driven_pad(self) -> usize {
        (self.0 & 0x03) as usize
    }
}
