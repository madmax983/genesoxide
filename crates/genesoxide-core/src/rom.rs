//! Genesis ROM header parsing.
//!
//! Genesis cartridge ROMs have a header at offset 0x100-0x1FF containing
//! metadata: system type, copyright, game title, ROM/RAM addresses, region.

use crate::prelude::*;
use core::fmt;
use serde::{Deserialize, Serialize};

/// Byte-lane layout of cartridge backup RAM (SRAM).
///
/// Genesis 8-bit backup RAM is wired to only one half of the 16-bit data bus.
/// `Even` maps SRAM bytes onto even 68000 addresses (the high byte of a word),
/// `Odd` onto odd addresses (the low byte). `Both` is used for word-wide backup
/// RAM (and for the header-less default) where every byte address is backing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SramLayout {
    /// SRAM backs every byte address in the window (word-wide / 16-bit).
    Both,
    /// SRAM only responds on even addresses (high byte of each word).
    EvenOnly,
    /// SRAM only responds on odd addresses (low byte of each word).
    OddOnly,
}

impl SramLayout {
    /// Decodes the flags byte of the header's `RA` descriptor (`%1x1yz000`):
    /// `yz` = `11` means odd addresses only, `10` even only, anything else both.
    /// An odd `start` always means the odd lane, whatever the flags say.
    #[must_use]
    pub const fn from_header(flags: u8, start: u32) -> Self {
        if start & 1 == 1 || flags & 0x18 == 0x18 {
            Self::OddOnly
        } else if flags & 0x18 == 0x10 {
            Self::EvenOnly
        } else {
            Self::Both
        }
    }
}

/// Parsed Genesis ROM header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RomHeader {
    /// System type (e.g., "SEGA GENESIS" or "SEGA MEGA DRIVE").
    pub system_type: String,
    /// Copyright / release date.
    pub copyright: String,
    /// Domestic (Japanese) game title.
    pub title_domestic: String,
    /// Overseas game title.
    pub title_overseas: String,
    /// Serial number.
    pub serial: String,
    /// ROM start address.
    pub rom_start: u32,
    /// ROM end address.
    pub rom_end: u32,
    /// RAM start address.
    pub ram_start: u32,
    /// RAM end address.
    pub ram_end: u32,
    /// Checksum from header.
    pub checksum: u16,
    /// Region codes string (e.g., "JUE").
    pub region: String,
    /// Raw region field (`0x1F0`), as [`crate::region`] reads it.
    pub country: [u8; 16],
    /// Device codes the game supports (`0x190`): `J` 3-button pad, `6`
    /// 6-button pad, `M` mouse, `4` Team Player, ...
    pub devices: String,
    /// True if the header declares battery-backed cartridge SRAM
    /// (the 'RA' marker at 0x1B0 with the backup-RAM type pattern at 0x1B2).
    pub has_sram: bool,
    /// SRAM window start address (68000 address space), from 0x1B4.
    pub sram_start: u32,
    /// SRAM window end address (68000 address space), from 0x1B8.
    pub sram_end: u32,
    /// Raw SRAM type/flags byte at 0x1B2 (odd/even/word layout selection).
    pub sram_type: u8,
    /// Decoded byte-lane layout of the backup RAM.
    pub sram_layout: SramLayout,
}

/// Errors that can occur when parsing a ROM.
#[derive(Debug)]
pub enum RomError {
    /// ROM is too small to contain a valid header.
    TooSmall { size: usize },
    /// ROM header has an invalid system type.
    InvalidSystemType(String),
}

impl fmt::Display for RomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooSmall { size } => {
                write!(f, "ROM too small ({size} bytes, need at least 512)")
            }
            Self::InvalidSystemType(s) => write!(f, "invalid system type: {s:?}"),
        }
    }
}

impl core::error::Error for RomError {}

/// Reads a trimmed ASCII string from a byte slice.
fn read_ascii(data: &[u8], start: usize, len: usize) -> String {
    let end = (start + len).min(data.len());
    let bytes = &data[start..end];
    bytes
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                ' '
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Reads a big-endian u16 from a byte slice.
const fn read_u16_be(data: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([data[offset], data[offset + 1]])
}

/// Reads a big-endian u32 from a byte slice.
const fn read_u32_be(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

/// Parses a Genesis ROM header from raw bytes.
///
/// # Errors
///
/// Returns [`RomError::TooSmall`] if the data is less than 512 bytes.
/// Returns [`RomError::InvalidSystemType`] if the header doesn't contain
/// a recognized system identifier.
pub fn parse_header(data: &[u8]) -> Result<RomHeader, RomError> {
    if data.len() < 512 {
        return Err(RomError::TooSmall { size: data.len() });
    }

    let system_type = read_ascii(data, 0x100, 16);

    // Validate system type — must contain SEGA
    if !system_type.contains("SEGA") {
        return Err(RomError::InvalidSystemType(system_type));
    }

    // Cartridge backup-RAM (SRAM) descriptor at 0x1B0-0x1BB.
    //   0x1B0: 'RA' marker (0x5241 big-endian) when external RAM is present.
    //   0x1B2: type/flags byte. Bits 6-5 == 0b10 (the 0xA0 nibble pattern)
    //          indicates backup RAM is present. The lane bits are decoded by
    //          `SramLayout::from_header`.
    //   0x1B3: reserved flags byte (parsed but unused here).
    //   0x1B4: SRAM start address (u32 big-endian).
    //   0x1B8: SRAM end address (u32 big-endian).
    let sram_marker = read_u16_be(data, 0x1B0);
    let sram_type = data[0x1B2];
    // The canonical "backup RAM present" type value is 0xA0 (bits 7 and 5 set,
    // the "0xA0 nibble pattern").
    let backup_present = (sram_type & 0xA0) == 0xA0;
    let has_sram = sram_marker == 0x5241 && backup_present;
    let sram_start = read_u32_be(data, 0x1B4);
    let sram_layout = SramLayout::from_header(sram_type, sram_start);
    let sram_end = read_u32_be(data, 0x1B8);

    let mut country = [0; 16];
    country.copy_from_slice(&data[0x1F0..0x200]);

    Ok(RomHeader {
        system_type,
        copyright: read_ascii(data, 0x110, 16),
        title_domestic: read_ascii(data, 0x120, 48),
        title_overseas: read_ascii(data, 0x150, 48),
        serial: read_ascii(data, 0x180, 14),
        checksum: read_u16_be(data, 0x18E),
        rom_start: read_u32_be(data, 0x1A0),
        rom_end: read_u32_be(data, 0x1A4),
        ram_start: read_u32_be(data, 0x1A8),
        ram_end: read_u32_be(data, 0x1AC),
        region: read_ascii(data, 0x1F0, 3),
        country,
        devices: read_ascii(data, 0x190, 14),
        has_sram,
        sram_start,
        sram_end,
        sram_type,
        sram_layout,
    })
}

/// Bytes in an SMD block: 8 KB of odd bytes, then 8 KB of even ones.
const SMD_BLOCK: usize = 0x4000;
/// Header a Super Magic Drive puts before the ROM.
const SMD_HEADER: usize = 512;

/// Turns a ROM file into the image the cartridge holds.
///
/// Recognises byte-swapped dumps by their header and Super Magic Drive files
/// (`.smd`: a 512-byte header, then interleaved 16 KB blocks) by their size. A
/// plain dump is returned as it is.
///
/// # Examples
///
/// ```
/// use genesoxide_core::rom::normalize_dump;
///
/// let mut rom = vec![0u8; 1024];
/// rom[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
/// let mut swapped = rom.clone();
/// swapped.chunks_exact_mut(2).for_each(|w| w.swap(0, 1));
/// assert_eq!(normalize_dump(swapped), rom);
/// ```
#[must_use]
pub fn normalize_dump(mut data: Vec<u8>) -> Vec<u8> {
    let has_at =
        |offset: usize, marker: &[u8]| data.get(offset..).is_some_and(|d| d.starts_with(marker));
    // Some multi-game dumps carry a header only in their second half megabyte.
    let swapped = [0x100, 0x8_0100]
        .iter()
        .any(|&o| has_at(o, b"ESAGM GE ARDVI E") || has_at(o, b"ESAGG NESESI"));
    if swapped {
        for word in data.as_chunks_mut::<2>().0 {
            word.swap(0, 1);
        }
        return data;
    }
    let has_smd_header = data.len() >= SMD_HEADER + SMD_BLOCK
        && data.len() % 1024 == SMD_HEADER
        && !has_at(0x100, b"SEGA");
    if has_smd_header {
        data.drain(..SMD_HEADER);
        let mut block = vec![0; SMD_BLOCK];
        for chunk in data.as_chunks_mut::<SMD_BLOCK>().0 {
            block.copy_from_slice(chunk);
            let (odd, even) = block.split_at(SMD_BLOCK / 2);
            for (word, (&hi, &lo)) in chunk
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(even.iter().zip(odd))
            {
                word[0] = hi;
                word[1] = lo;
            }
        }
    }
    data
}

/// Decodes an MDX file: four bytes, the ROM with bit 6 of every byte flipped,
/// and a final byte. The format has no marker, so only its file extension
/// tells it apart.
#[must_use]
pub fn decode_mdx(data: &[u8]) -> Vec<u8> {
    data.get(4..data.len().saturating_sub(1))
        .unwrap_or_default()
        .iter()
        .map(|b| b ^ 0x40)
        .collect()
}

/// Computes the ROM checksum (sum of all u16 words from 0x200 onward).
#[must_use]
pub const fn compute_checksum(data: &[u8]) -> u16 {
    let mut sum: u16 = 0;
    let mut i = 0x200;
    while i + 1 < data.len() {
        sum = sum.wrapping_add(read_u16_be(data, i));
        i += 2;
    }
    sum
}

/// Verifies the ROM checksum matches the header value.
#[must_use]
pub const fn verify_checksum(data: &[u8]) -> bool {
    if data.len() < 512 {
        return false;
    }
    let header_checksum = read_u16_be(data, 0x18E);
    let computed = compute_checksum(data);
    header_checksum == computed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_minimal_rom() -> Vec<u8> {
        let mut rom = vec![0u8; 1024];
        // Write "SEGA GENESIS    " at 0x100
        let sys = b"SEGA GENESIS    ";
        rom[0x100..0x110].copy_from_slice(sys);
        // ROM end address
        let end = (rom.len() as u32 - 1).to_be_bytes();
        rom[0x1A4..0x1A8].copy_from_slice(&end);
        // Region "JUE"
        rom[0x1F0..0x1F3].copy_from_slice(b"JUE");
        rom
    }

    #[test]
    fn parse_valid_header() {
        let rom = make_minimal_rom();
        let header = parse_header(&rom).unwrap();
        assert_eq!(header.system_type, "SEGA GENESIS");
        assert_eq!(header.region, "JUE");
    }

    #[test]
    fn reject_too_small() {
        let rom = vec![0u8; 100];
        assert!(matches!(parse_header(&rom), Err(RomError::TooSmall { .. })));
    }

    #[test]
    fn reject_invalid_system_type() {
        let mut rom = vec![0u8; 512];
        rom[0x100..0x110].copy_from_slice(b"NOT A GENESIS   ");
        assert!(matches!(
            parse_header(&rom),
            Err(RomError::InvalidSystemType(_))
        ));
    }

    #[test]
    fn checksum_roundtrip() {
        let mut rom = make_minimal_rom();
        let checksum = compute_checksum(&rom);
        rom[0x18E..0x190].copy_from_slice(&checksum.to_be_bytes());
        assert!(verify_checksum(&rom));
    }

    /// Writes an SRAM descriptor into a ROM buffer at 0x1B0-0x1BB.
    fn write_sram_descriptor(rom: &mut [u8], type_byte: u8, start: u32, end: u32) {
        rom[0x1B0..0x1B2].copy_from_slice(&0x5241u16.to_be_bytes()); // 'RA'
        rom[0x1B2] = type_byte;
        rom[0x1B3] = 0x20;
        rom[0x1B4..0x1B8].copy_from_slice(&start.to_be_bytes());
        rom[0x1B8..0x1BC].copy_from_slice(&end.to_be_bytes());
    }

    #[test]
    fn smd_dump_is_deinterleaved() {
        let mut rom: Vec<u8> = (0..0x8000u32).map(|i| ((i * 7) >> 3) as u8).collect();
        rom[0x100..0x104].copy_from_slice(b"SEGA");
        let mut smd = vec![0u8; 512];
        for block in rom.chunks(0x4000) {
            smd.extend(block.iter().skip(1).step_by(2));
            smd.extend(block.iter().step_by(2));
        }
        assert_eq!(normalize_dump(smd), rom);
        assert_eq!(normalize_dump(rom.clone()), rom, "plain dump is untouched");
    }

    #[test]
    fn small_header_less_rom_is_not_mistaken_for_smd() {
        let rom = vec![0x4E; 512];
        assert_eq!(normalize_dump(rom.clone()), rom);
    }

    #[test]
    fn mdx_dump_is_decoded() {
        assert_eq!(decode_mdx(&[1, 2, 3, 4, 0x40, 0x0F, 9]), [0x00, 0x4F]);
        assert_eq!(decode_mdx(&[1, 2]), [0u8; 0]);
    }

    #[test]
    fn no_sram_marker_means_no_sram() {
        let rom = make_minimal_rom();
        let header = parse_header(&rom).unwrap();
        assert!(!header.has_sram);
    }

    #[test]
    fn sram_layout_both() {
        let mut rom = make_minimal_rom();
        // 0xA0 = bits 6,5 == 0b10, no odd/even bit => Both.
        write_sram_descriptor(&mut rom, 0xA0, 0x200000, 0x20FFFF);
        let header = parse_header(&rom).unwrap();
        assert!(header.has_sram);
        assert_eq!(header.sram_layout, SramLayout::Both);
        assert_eq!(header.sram_start, 0x200000);
        assert_eq!(header.sram_end, 0x20FFFF);
    }

    #[test]
    fn sram_layout_even_only() {
        let mut rom = make_minimal_rom();
        // 0xF0: lane bits 10.
        write_sram_descriptor(&mut rom, 0xF0, 0x200000, 0x20FFFF);
        let header = parse_header(&rom).unwrap();
        assert!(header.has_sram);
        assert_eq!(header.sram_layout, SramLayout::EvenOnly);
    }

    #[test]
    fn sram_layout_odd_only() {
        let mut rom = make_minimal_rom();
        // 0xF8: lane bits 11, as in nearly every retail header.
        write_sram_descriptor(&mut rom, 0xF8, 0x200001, 0x20FFFF);
        let header = parse_header(&rom).unwrap();
        assert!(header.has_sram);
        assert_eq!(header.sram_layout, SramLayout::OddOnly);
        assert_eq!(header.sram_start, 0x200001);
    }

    #[test]
    fn sram_marker_without_backup_pattern_ignored() {
        let mut rom = make_minimal_rom();
        // 'RA' present but type bits 6,5 not 0b10 (0x00) => not backup RAM.
        write_sram_descriptor(&mut rom, 0x00, 0x200000, 0x20FFFF);
        let header = parse_header(&rom).unwrap();
        assert!(!header.has_sram);
    }
}
