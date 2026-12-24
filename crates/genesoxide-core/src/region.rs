//! Console region from a ROM's header.

use crate::rom::RomHeader;
use crate::scheduler::Region;

const JAPAN: u8 = 1;
/// No such console was sold; treated as Europe.
const JAPAN_PAL: u8 = 2;
const AMERICAS: u8 = 4;
const EUROPE: u8 = 8;

/// Titles whose header names the wrong region, by product code.
const PAL_ONLY: [&str; 5] = [
    "T-69046-50",  // Back to the Future III
    "T-120106-00", // Brian Lara Cricket
    "T-97126 -50", // Williams Arcade's Greatest Hits
    "T-113026-50", // Wiz'n'Liz
    "T-70096 -00", // Muhammad Ali Heavyweight Boxing
];

/// Regions the header's country field allows, as `JAPAN`..`EUROPE` bits.
///
/// Older games list letters (`J`, `U`, `E`, also `K` for Korea), later ones use
/// one hex digit with a bit per region, and some spell the country out.
fn country_bits(country: &[u8; 16]) -> u8 {
    for (name, bit) in [(&b"EUR"[..], EUROPE), (b"JAP", JAPAN), (b"USA", AMERICAS)] {
        if country[..3].eq_ignore_ascii_case(name) {
            return bit;
        }
    }
    country[..4].iter().fold(0, |bits, &c| {
        bits | match c.to_ascii_uppercase() {
            b'U' => AMERICAS,
            b'J' | b'K' => JAPAN,
            b'E' => EUROPE,
            c @ 0..=15 => c,
            c @ b'0'..=b'9' => c - b'0',
            c @ b'A'..=b'F' => c - b'A' + 10,
            _ => 0,
        }
    })
}

/// The console a game runs on: its video region and whether it is an overseas
/// (not Japanese) unit. `computed` is the checksum over the ROM.
///
/// A game for several regions gets the first of Americas, Japan, Europe. One
/// without a usable header gets an overseas NTSC console.
#[must_use]
pub fn for_header(header: Option<&RomHeader>, computed: u16) -> (Region, bool) {
    const USA: (Region, bool) = (Region::Ntsc, true);
    let Some(header) = header else {
        return USA;
    };
    let product = |code: &str| header.serial.contains(code);
    if PAL_ONLY.iter().any(|code| product(code))
        || (product("T-45033") && header.checksum == 0x0F81) // Alisia Dragon
        || (header.checksum == 0 && computed == 0x1F7F)
    // Radica Sensible Soccer Plus
    {
        return (Region::Pal, true);
    }
    if product("1011-00") && computed == 0x532E {
        // On Dal Jang Goon (Korea) wants a Japanese console.
        return (Region::Ntsc, false);
    }
    let bits = country_bits(&header.country);
    if bits & AMERICAS != 0 {
        USA
    } else if bits & JAPAN != 0 {
        (Region::Ntsc, false)
    } else if bits & (EUROPE | JAPAN_PAL) != 0 {
        (Region::Pal, true)
    } else {
        USA
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rom::parse_header;

    fn region(country: &[u8], serial: &str) -> (Region, bool) {
        let mut rom = vec![0u8; 512];
        rom[0x100..0x104].copy_from_slice(b"SEGA");
        rom[0x180..0x180 + serial.len()].copy_from_slice(serial.as_bytes());
        rom[0x1F0..0x1F0 + country.len()].copy_from_slice(country);
        for_header(parse_header(&rom).ok().as_ref(), 0)
    }

    const USA: (Region, bool) = (Region::Ntsc, true);
    const JAPAN: (Region, bool) = (Region::Ntsc, false);
    const EUROPE: (Region, bool) = (Region::Pal, true);

    #[test]
    fn letters_prefer_americas_then_japan() {
        assert_eq!(region(b"JUE ", ""), USA);
        assert_eq!(region(b"J   ", ""), JAPAN);
        assert_eq!(region(b"JE  ", ""), JAPAN);
        assert_eq!(region(b"K   ", ""), JAPAN);
        assert_eq!(region(b"   E", ""), EUROPE);
    }

    #[test]
    fn hex_digits_and_raw_bits() {
        assert_eq!(region(b"F   ", ""), USA);
        assert_eq!(region(b"4   ", ""), USA);
        assert_eq!(region(b"8   ", ""), EUROPE);
        assert_eq!(region(b"A   ", ""), EUROPE);
        assert_eq!(region(b"1   ", ""), JAPAN);
        assert_eq!(region(&[8, 0, 0, 0], ""), EUROPE);
        assert_eq!(region(b"2   ", ""), EUROPE);
    }

    #[test]
    fn spelled_out_countries() {
        assert_eq!(region(b"EUROPE", ""), EUROPE);
        assert_eq!(region(b"usa", ""), USA);
        assert_eq!(region(b"Japan", ""), JAPAN);
    }

    #[test]
    fn wrong_headers_are_overridden() {
        assert_eq!(region(b"JUE ", "GM T-113026-50"), EUROPE);
        assert_eq!(region(b"    ", ""), USA);
        assert_eq!(for_header(None, 0), USA);
    }
}
