//! Header facts used to recognise a cartridge's board.
//!
//! [`rom::parse_header`](crate::rom::parse_header) rejects ROMs without a
//! "SEGA" marker. Many unlicensed games have none, or garbage in half of the
//! fields, and still need their board recognised, so this reads the same bytes
//! without judging them.

use crate::prelude::*;
use crate::rom::compute_checksum;

/// Raw header fields of a ROM. Missing bytes read as spaces or zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RomInfo {
    /// Size of the ROM in bytes.
    pub size: usize,
    /// Initial stack pointer (the first vector).
    pub initial_sp: u32,
    /// Console type (`0x100`).
    pub console: String,
    /// Domestic title (`0x120`).
    pub domestic: String,
    /// Overseas title (`0x150`).
    pub overseas: String,
    /// Two-letter program type (`0x180`), "GM" for games.
    pub program_type: String,
    /// Product code (`0x182`), untrimmed: " T-12046 -00".
    pub product: String,
    /// Checksum in the header (`0x18E`).
    pub checksum: u16,
    /// Checksum computed from the ROM.
    pub computed: u16,
    /// Backup-memory descriptor (`0x1B0..0x1BC`).
    pub backup: [u8; 12],
}

impl RomInfo {
    /// Reads the fields from a ROM image.
    #[must_use]
    pub fn new(rom: &[u8]) -> Self {
        let bytes = |start: usize, len: usize| rom.get(start..start + len);
        let text = |start, len| {
            bytes(start, len).map_or_else(String::new, |b| b.iter().map(|&c| c as char).collect())
        };
        let mut backup = [0; 12];
        if let Some(b) = bytes(0x1B0, 12) {
            backup.copy_from_slice(b);
        }
        Self {
            size: rom.len(),
            initial_sp: bytes(0, 4).map_or(0, be32),
            console: text(0x100, 16),
            domestic: text(0x120, 48),
            overseas: text(0x150, 48),
            program_type: text(0x180, 2),
            product: text(0x182, 12),
            checksum: bytes(0x18E, 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]])),
            computed: compute_checksum(rom),
            backup,
        }
    }

    /// Backup-memory window in the descriptor (24-bit addresses).
    #[must_use]
    pub fn backup_window(&self) -> (u32, u32) {
        (
            be32(&self.backup[4..8]) & 0xFF_FFFF,
            be32(&self.backup[8..12]) & 0xFF_FFFF,
        )
    }

    /// True if the header says the cartridge has extra RAM.
    #[must_use]
    pub fn declares_ram(&self) -> bool {
        self.backup.starts_with(b"RA")
    }
}

/// Big-endian value of up to four bytes.
fn be32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |v, &b| (v << 8) | u32::from(b))
}
