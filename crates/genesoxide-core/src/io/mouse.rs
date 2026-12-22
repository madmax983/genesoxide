//! The Sega Mega Mouse.
//!
//! Like the Team Player it answers TR edges with one nibble each once TH goes
//! low: two identification nibbles, signs, buttons, then the X and Y movement
//! since the previous report.

use serde::{Deserialize, Serialize};

/// TH line of a port.
const TH: u8 = 0x40;
/// TR line of a port (the console's request line).
const TR: u8 = 0x20;

/// Last step of a report (low nibble of Y).
const LAST_STEP: u8 = 9;

/// Largest movement one report can carry per axis.
const MAX_MOVE: i32 = 255;

/// Reads for which the mouse still shows "busy" after a request edge. Cannon
/// Fodder, Shanghai II and others wait for the busy state before the
/// acknowledge, and hang if it never appears.
const BUSY_READS: u8 = 2;

/// Mouse movement and report sequencer. Buttons live in the port's pad.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mouse {
    /// Movement not reported yet (right and up positive).
    pending: (i32, i32),
    /// Movement in the current report.
    report: (i32, i32),
    /// Levels of the lines the console drives.
    lines: u8,
    /// Nibble of the report the mouse is sending; 0 = idle.
    step: u8,
    /// Reads left before the last request is acknowledged.
    busy: u8,
}

impl Default for Mouse {
    fn default() -> Self {
        Self {
            pending: (0, 0),
            report: (0, 0),
            lines: TH | TR,
            step: 0,
            busy: 0,
        }
    }
}

impl Mouse {
    /// Adds movement (right and up positive).
    pub(super) const fn add_movement(&mut self, dx: i32, dy: i32) {
        self.pending.0 = self.pending.0.saturating_add(dx);
        self.pending.1 = self.pending.1.saturating_add(dy);
    }

    /// Applies a port write (`ctrl` bit set = the console drives that line).
    pub(super) fn write(&mut self, data: u8, ctrl: u8) {
        let lines = (self.lines & !ctrl) | (data & ctrl);
        let changed = self.lines ^ lines;
        if changed & TR != 0 {
            if (1..LAST_STEP).contains(&self.step) {
                self.step += 1;
            }
            self.busy = BUSY_READS;
        }
        if changed & TH != 0 {
            if lines & TH == 0 {
                self.step = 1;
                self.report = (
                    self.pending.0.clamp(-MAX_MOVE, MAX_MOVE),
                    self.pending.1.clamp(-MAX_MOVE, MAX_MOVE),
                );
                self.pending = (0, 0);
            } else {
                self.step = 0;
            }
        }
        self.lines = lines;
    }

    /// The pins the console reads. `buttons` is Start, A (middle), C (right),
    /// B (left) from bit 3 to bit 0, active high unlike on a pad.
    pub(super) const fn pins(&self, buttons: u8) -> u8 {
        let (x, y) = self.report;
        let nibble = match self.step {
            0 => 0x00,
            1 => 0x0B,
            2 | 3 => 0x0F,
            4 => ((x < 0) as u8) | (((y < 0) as u8) << 1),
            5 => buttons,
            6 => (x >> 4) as u8,
            7 => x as u8,
            8 => (y >> 4) as u8,
            _ => y as u8,
        } & 0x0F;
        let request = self.lines & TR;
        let acknowledge = if self.busy > 0 { request ^ TR } else { request };
        (acknowledge >> 1) | nibble
    }

    /// Accounts for a read of the pins by the console.
    pub(super) const fn after_read(&mut self) {
        self.busy = self.busy.saturating_sub(1);
    }
}
