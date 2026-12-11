//! Save-state files: a versioned, ROM-checked container around
//! [`GenesisCoreSnapshot`](crate::GenesisCoreSnapshot).
//!
//! # File layout
//!
//! A save state is a fixed 20-byte header followed by the payload, the
//! `bincode` encoding of the snapshot. Every header integer is little-endian.
//!
//! | Offset | Size | Field                                         |
//! |--------|------|-----------------------------------------------|
//! | 0      | 4    | magic, `b"GXSS"`                               |
//! | 4      | 2    | format version ([`FORMAT_VERSION`])            |
//! | 6      | 2    | reserved, must be 0                            |
//! | 8      | 4    | CRC-32 of the ROM the state was taken from     |
//! | 12     | 4    | payload length in bytes                        |
//! | 16     | 4    | CRC-32 of the payload                          |
//!
//! # Load contract
//!
//! [`GenesisCore::load_state`](crate::GenesisCore::load_state) changes nothing
//! unless every check passes: the header parses ([`parse_header`]), the
//! payload matches the header and the running ROM ([`check_body`]), the
//! payload decodes, and the decoded snapshot has the exact buffer sizes the
//! core restores into ([`check_shape`]). Those sizes are the precondition of
//! `GenesisCore::restore`, which copies the buffers with `copy_from_slice`.
//!
//! `parse_header`, [`encode_header`], `check_body` and `check_shape` are pure,
//! so `verus/save_state.rs` mirrors them and proves their contracts: the header
//! round-trips, and each check accepts exactly the inputs its specification
//! allows. The tests below check the same properties against this code. See
//! `docs/adr/0010-save-state-files.md`.

use serde::{Serialize, de::DeserializeOwned};

/// The four magic bytes that open every save-state file.
pub const MAGIC: [u8; 4] = *b"GXSS";

/// The save-state format this build writes and reads.
///
/// Bump it whenever the snapshot's serialized shape changes: `bincode` is
/// positional, so a state from another version cannot be decoded safely.
pub const FORMAT_VERSION: u16 = 1;

/// Size in bytes of the fixed header.
pub const HEADER_LEN: usize = 20;

/// Largest payload a file may declare (16 MiB). A real snapshot is a few
/// hundred KiB; the cap bounds what a corrupt length can make the decoder
/// allocate.
pub const MAX_PAYLOAD_LEN: u32 = 16 << 20;

/// Size of 68000 work RAM in a snapshot.
pub const WORK_RAM_LEN: u64 = 0x1_0000;
/// Size of Z80 RAM in a snapshot.
pub const Z80_RAM_LEN: u64 = 0x2000;
/// Size of VRAM in a snapshot.
pub const VRAM_LEN: u64 = 0x1_0000;
/// Number of CRAM entries in a snapshot.
pub const CRAM_LEN: u64 = 64;
/// Number of VSRAM entries in a snapshot.
pub const VSRAM_LEN: u64 = 40;
/// Number of VDP registers in a snapshot.
pub const VDP_REGISTERS_LEN: u64 = 24;

/// The header fields that vary between files. The magic, version and reserved
/// fields are fixed, so they are not stored here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// CRC-32 of the ROM the state was taken from.
    pub rom_crc: u32,
    /// Length of the payload in bytes.
    pub payload_len: u32,
    /// CRC-32 of the payload.
    pub payload_crc: u32,
}

/// A snapshot buffer whose length [`check_shape`] checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeField {
    /// 68000 work RAM.
    WorkRam,
    /// Z80 RAM.
    Z80Ram,
    /// VDP video RAM.
    Vram,
    /// VDP color RAM.
    Cram,
    /// VDP vertical-scroll RAM.
    Vsram,
    /// VDP register file.
    VdpRegisters,
}

/// The lengths of the snapshot buffers `GenesisCore::restore` copies into
/// fixed-size arrays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// Work RAM bytes.
    pub work_ram: u64,
    /// Z80 RAM bytes.
    pub z80_ram: u64,
    /// VRAM bytes.
    pub vram: u64,
    /// CRAM entries.
    pub cram: u64,
    /// VSRAM entries.
    pub vsram: u64,
    /// VDP registers.
    pub vdp_registers: u64,
}

/// Why a save-state file was rejected by one of the pure checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    /// The file is shorter than the header.
    #[error("file is shorter than the {HEADER_LEN}-byte header")]
    TooShort,
    /// The file does not start with [`MAGIC`].
    #[error("not a genesoxide save state (bad magic)")]
    BadMagic,
    /// The file was written by another format version.
    #[error("save-state format version {0} is not supported (this build reads {FORMAT_VERSION})")]
    UnsupportedVersion(u16),
    /// A reserved header field is not zero.
    #[error("reserved header field is not zero")]
    ReservedNonZero,
    /// The header's payload length is not the number of bytes that follow it.
    #[error("header declares a {declared}-byte payload but {actual} bytes follow it")]
    LengthMismatch {
        /// Length the header declares.
        declared: u32,
        /// Bytes actually present after the header.
        actual: u64,
    },
    /// The header declares a payload over [`MAX_PAYLOAD_LEN`].
    #[error("payload of {0} bytes exceeds the {MAX_PAYLOAD_LEN}-byte limit")]
    PayloadTooLarge(u32),
    /// The payload's CRC-32 is not the one in the header.
    #[error("payload checksum {found:#010x} does not match header {expected:#010x}")]
    ChecksumMismatch {
        /// CRC the header declares.
        expected: u32,
        /// CRC of the bytes present.
        found: u32,
    },
    /// The state was taken from a different ROM.
    #[error("state was saved from ROM {found:#010x}, but ROM {expected:#010x} is loaded")]
    WrongRom {
        /// CRC of the ROM running now.
        expected: u32,
        /// CRC of the ROM the state was taken from.
        found: u32,
    },
    /// A snapshot buffer has the wrong length.
    #[error("snapshot {0:?} has the wrong length")]
    BadShape(ShapeField),
}

/// Why saving or loading a state failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SaveStateError {
    /// No ROM is loaded, so there is nothing to save or to load into.
    #[error("no ROM is loaded")]
    NoRom,
    /// The file failed a header, payload or shape check.
    #[error("invalid save state: {0}")]
    Format(#[from] FormatError),
    /// The payload passed its checksum but did not decode as a snapshot.
    #[error("save-state payload did not decode: {0}")]
    Decode(String),
    /// The snapshot could not be encoded.
    #[error("could not encode save state: {0}")]
    Encode(String),
}

// ---- Pure, Verus-mirrored part (keep in step with verus/save_state.rs) ----

/// Assembles a little-endian `u16`.
#[must_use]
pub const fn le_u16(b0: u8, b1: u8) -> u16 {
    (b0 as u16) | ((b1 as u16) << 8)
}

/// Assembles a little-endian `u32`.
#[must_use]
pub const fn le_u32(b0: u8, b1: u8, b2: u8, b3: u8) -> u32 {
    (b0 as u32) | ((b1 as u32) << 8) | ((b2 as u32) << 16) | ((b3 as u32) << 24)
}

/// Encodes the 20-byte header for `h` at the current [`FORMAT_VERSION`].
#[must_use]
// Byte-by-byte pushes, as in `verus/save_state.rs`, whose proof follows them.
#[allow(clippy::vec_init_then_push)]
pub fn encode_header(h: Header) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(MAGIC[0]);
    out.push(MAGIC[1]);
    out.push(MAGIC[2]);
    out.push(MAGIC[3]);
    out.push(FORMAT_VERSION as u8);
    out.push((FORMAT_VERSION >> 8) as u8);
    out.push(0);
    out.push(0);
    out.push(h.rom_crc as u8);
    out.push((h.rom_crc >> 8) as u8);
    out.push((h.rom_crc >> 16) as u8);
    out.push((h.rom_crc >> 24) as u8);
    out.push(h.payload_len as u8);
    out.push((h.payload_len >> 8) as u8);
    out.push((h.payload_len >> 16) as u8);
    out.push((h.payload_len >> 24) as u8);
    out.push(h.payload_crc as u8);
    out.push((h.payload_crc >> 8) as u8);
    out.push((h.payload_crc >> 16) as u8);
    out.push((h.payload_crc >> 24) as u8);
    out
}

/// Parses the header at the start of `bytes`.
///
/// Accepts exactly the inputs at least [`HEADER_LEN`] long that start with
/// [`MAGIC`], carry [`FORMAT_VERSION`] and have a zero reserved field.
///
/// # Errors
///
/// The first failing check, in this order: [`FormatError::TooShort`],
/// [`FormatError::BadMagic`], [`FormatError::UnsupportedVersion`],
/// [`FormatError::ReservedNonZero`].
pub const fn parse_header(bytes: &[u8]) -> Result<Header, FormatError> {
    if bytes.len() < HEADER_LEN {
        return Err(FormatError::TooShort);
    }
    if bytes[0] != MAGIC[0] || bytes[1] != MAGIC[1] || bytes[2] != MAGIC[2] || bytes[3] != MAGIC[3]
    {
        return Err(FormatError::BadMagic);
    }
    let version = le_u16(bytes[4], bytes[5]);
    if version != FORMAT_VERSION {
        return Err(FormatError::UnsupportedVersion(version));
    }
    if le_u16(bytes[6], bytes[7]) != 0 {
        return Err(FormatError::ReservedNonZero);
    }
    Ok(Header {
        rom_crc: le_u32(bytes[8], bytes[9], bytes[10], bytes[11]),
        payload_len: le_u32(bytes[12], bytes[13], bytes[14], bytes[15]),
        payload_crc: le_u32(bytes[16], bytes[17], bytes[18], bytes[19]),
    })
}

/// Checks a parsed header against the payload that follows it and the ROM
/// running now.
///
/// Accepts exactly when the declared length equals `actual_len`, is at most
/// [`MAX_PAYLOAD_LEN`], the declared CRC equals `actual_crc`, and the state's
/// ROM CRC equals `rom_crc`.
///
/// # Errors
///
/// The first failing check, in this order: [`FormatError::LengthMismatch`],
/// [`FormatError::PayloadTooLarge`], [`FormatError::ChecksumMismatch`],
/// [`FormatError::WrongRom`].
pub const fn check_body(
    h: Header,
    actual_len: u64,
    actual_crc: u32,
    rom_crc: u32,
) -> Result<(), FormatError> {
    if h.payload_len as u64 != actual_len {
        return Err(FormatError::LengthMismatch {
            declared: h.payload_len,
            actual: actual_len,
        });
    }
    if h.payload_len > MAX_PAYLOAD_LEN {
        return Err(FormatError::PayloadTooLarge(h.payload_len));
    }
    if h.payload_crc != actual_crc {
        return Err(FormatError::ChecksumMismatch {
            expected: h.payload_crc,
            found: actual_crc,
        });
    }
    if h.rom_crc != rom_crc {
        return Err(FormatError::WrongRom {
            expected: rom_crc,
            found: h.rom_crc,
        });
    }
    Ok(())
}

/// Checks that every buffer `GenesisCore::restore` copies has the exact
/// length of the array it copies into.
///
/// # Errors
///
/// [`FormatError::BadShape`] naming the first buffer with the wrong length.
pub const fn check_shape(s: Shape) -> Result<(), FormatError> {
    if s.work_ram != WORK_RAM_LEN {
        return Err(FormatError::BadShape(ShapeField::WorkRam));
    }
    if s.z80_ram != Z80_RAM_LEN {
        return Err(FormatError::BadShape(ShapeField::Z80Ram));
    }
    if s.vram != VRAM_LEN {
        return Err(FormatError::BadShape(ShapeField::Vram));
    }
    if s.cram != CRAM_LEN {
        return Err(FormatError::BadShape(ShapeField::Cram));
    }
    if s.vsram != VSRAM_LEN {
        return Err(FormatError::BadShape(ShapeField::Vsram));
    }
    if s.vdp_registers != VDP_REGISTERS_LEN {
        return Err(FormatError::BadShape(ShapeField::VdpRegisters));
    }
    Ok(())
}

// ---- Unverified glue ----

/// CRC-32 (IEEE 802.3, reflected, polynomial 0xEDB88320) lookup table.
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// CRC-32 (IEEE, as used by zip and PNG) of `data`.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// `bincode` options shared by encode and decode: the payload cap bounds what
/// a corrupt length prefix can make the decoder allocate.
fn codec() -> impl bincode::Options {
    use bincode::Options;
    bincode::DefaultOptions::new().with_limit(u64::from(MAX_PAYLOAD_LEN))
}

/// Wraps an encoded snapshot of the ROM with CRC `rom_crc` in a save-state
/// file.
///
/// # Errors
///
/// [`SaveStateError::Encode`] if the snapshot does not encode or its encoding
/// exceeds [`MAX_PAYLOAD_LEN`].
pub fn encode<T: Serialize>(snapshot: &T, rom_crc: u32) -> Result<Vec<u8>, SaveStateError> {
    use bincode::Options;
    let payload = codec()
        .serialize(snapshot)
        .map_err(|e| SaveStateError::Encode(e.to_string()))?;
    let payload_len = u32::try_from(payload.len())
        .ok()
        .filter(|&n| n <= MAX_PAYLOAD_LEN)
        .ok_or_else(|| SaveStateError::Encode("snapshot exceeds the payload limit".into()))?;
    let mut out = encode_header(Header {
        rom_crc,
        payload_len,
        payload_crc: crc32(&payload),
    });
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Unwraps a save-state file taken from the ROM with CRC `rom_crc` and decodes
/// its snapshot. Runs the header and body checks before decoding anything.
///
/// # Errors
///
/// [`SaveStateError::Format`] if a check fails, [`SaveStateError::Decode`] if
/// the payload does not decode.
pub fn decode<T: DeserializeOwned>(bytes: &[u8], rom_crc: u32) -> Result<T, SaveStateError> {
    use bincode::Options;
    let header = parse_header(bytes)?;
    let payload = &bytes[HEADER_LEN..];
    check_body(header, payload.len() as u64, crc32(payload), rom_crc)?;
    codec()
        .deserialize(payload)
        .map_err(|e| SaveStateError::Decode(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn header_strategy() -> impl Strategy<Value = Header> {
        (any::<u32>(), any::<u32>(), any::<u32>()).prop_map(
            |(rom_crc, payload_len, payload_crc)| Header {
                rom_crc,
                payload_len,
                payload_crc,
            },
        )
    }

    const fn good_shape() -> Shape {
        Shape {
            work_ram: WORK_RAM_LEN,
            z80_ram: Z80_RAM_LEN,
            vram: VRAM_LEN,
            cram: CRAM_LEN,
            vsram: VSRAM_LEN,
            vdp_registers: VDP_REGISTERS_LEN,
        }
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn header_layout_is_little_endian() {
        let bytes = encode_header(Header {
            rom_crc: 0x0403_0201,
            payload_len: 0x0807_0605,
            payload_crc: 0x0C0B_0A09,
        });
        assert_eq!(
            bytes,
            [
                b'G', b'X', b'S', b'S', 1, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12
            ]
        );
    }

    #[test]
    fn short_input_is_rejected() {
        assert_eq!(parse_header(&[]), Err(FormatError::TooShort));
        assert_eq!(
            parse_header(&[0; HEADER_LEN - 1]),
            Err(FormatError::TooShort)
        );
    }

    #[test]
    fn other_versions_are_rejected() {
        let mut bytes = encode_header(Header {
            rom_crc: 0,
            payload_len: 0,
            payload_crc: 0,
        });
        bytes[4] = 2;
        assert_eq!(
            parse_header(&bytes),
            Err(FormatError::UnsupportedVersion(2))
        );
    }

    #[test]
    fn check_order_reports_length_before_checksum_before_rom() {
        let h = Header {
            rom_crc: 1,
            payload_len: 10,
            payload_crc: 2,
        };
        assert!(matches!(
            check_body(h, 9, 0, 0),
            Err(FormatError::LengthMismatch { .. })
        ));
        assert!(matches!(
            check_body(h, 10, 0, 0),
            Err(FormatError::ChecksumMismatch { .. })
        ));
        assert_eq!(
            check_body(h, 10, 2, 0),
            Err(FormatError::WrongRom {
                expected: 0,
                found: 1
            })
        );
        assert_eq!(check_body(h, 10, 2, 1), Ok(()));
    }

    #[test]
    fn oversized_payload_is_rejected_even_when_consistent() {
        let h = Header {
            rom_crc: 0,
            payload_len: MAX_PAYLOAD_LEN + 1,
            payload_crc: 0,
        };
        assert_eq!(
            check_body(h, u64::from(MAX_PAYLOAD_LEN) + 1, 0, 0),
            Err(FormatError::PayloadTooLarge(MAX_PAYLOAD_LEN + 1))
        );
    }

    #[test]
    fn good_shape_is_accepted_and_each_field_is_checked() {
        assert_eq!(check_shape(good_shape()), Ok(()));
        let cases = [
            (
                Shape {
                    work_ram: 0,
                    ..good_shape()
                },
                ShapeField::WorkRam,
            ),
            (
                Shape {
                    z80_ram: 0,
                    ..good_shape()
                },
                ShapeField::Z80Ram,
            ),
            (
                Shape {
                    vram: 0,
                    ..good_shape()
                },
                ShapeField::Vram,
            ),
            (
                Shape {
                    cram: 0,
                    ..good_shape()
                },
                ShapeField::Cram,
            ),
            (
                Shape {
                    vsram: 0,
                    ..good_shape()
                },
                ShapeField::Vsram,
            ),
            (
                Shape {
                    vdp_registers: 0,
                    ..good_shape()
                },
                ShapeField::VdpRegisters,
            ),
        ];
        for (shape, field) in cases {
            assert_eq!(check_shape(shape), Err(FormatError::BadShape(field)));
        }
    }

    #[test]
    fn encode_decode_round_trips_a_value() {
        let value: Vec<u16> = (0..1000).collect();
        let file = encode(&value, 0xABCD).expect("encodes");
        assert_eq!(decode::<Vec<u16>>(&file, 0xABCD), Ok(value));
    }

    #[test]
    fn decode_reports_the_wrong_rom() {
        let file = encode(&7u32, 1).expect("encodes");
        assert_eq!(
            decode::<u32>(&file, 2),
            Err(SaveStateError::Format(FormatError::WrongRom {
                expected: 2,
                found: 1
            }))
        );
    }

    #[test]
    fn errors_display_their_cause() {
        let e = SaveStateError::from(FormatError::BadMagic);
        assert!(e.to_string().contains("bad magic"));
        assert!(std::error::Error::source(&e).is_some());
        assert!(SaveStateError::NoRom.to_string().contains("no ROM"));
    }

    proptest! {
        /// The header round-trips through its byte encoding, whatever follows it.
        #[test]
        fn header_round_trips(h in header_strategy(), tail in proptest::collection::vec(any::<u8>(), 0..32)) {
            let mut bytes = encode_header(h);
            prop_assert_eq!(bytes.len(), HEADER_LEN);
            bytes.extend_from_slice(&tail);
            prop_assert_eq!(parse_header(&bytes), Ok(h));
        }

        /// `parse_header` accepts exactly the specified inputs.
        #[test]
        fn parse_accepts_exactly_the_spec(bytes in proptest::collection::vec(any::<u8>(), 0..40)) {
            let spec = bytes.len() >= HEADER_LEN
                && bytes[..4] == MAGIC
                && le_u16(bytes[4], bytes[5]) == FORMAT_VERSION
                && le_u16(bytes[6], bytes[7]) == 0;
            prop_assert_eq!(parse_header(&bytes).is_ok(), spec);
        }

        /// `check_body` accepts exactly the specified inputs.
        #[test]
        fn check_body_accepts_exactly_the_spec(
            h in header_strategy(),
            actual_len: u64,
            actual_crc: u32,
            rom_crc: u32,
            agree in any::<[bool; 3]>(),
        ) {
            // Bias towards agreement so the accepting branch is exercised.
            let actual_len = if agree[0] { u64::from(h.payload_len) } else { actual_len };
            let actual_crc = if agree[1] { h.payload_crc } else { actual_crc };
            let rom_crc = if agree[2] { h.rom_crc } else { rom_crc };
            let spec = u64::from(h.payload_len) == actual_len
                && h.payload_len <= MAX_PAYLOAD_LEN
                && h.payload_crc == actual_crc
                && h.rom_crc == rom_crc;
            prop_assert_eq!(check_body(h, actual_len, actual_crc, rom_crc).is_ok(), spec);
        }

        /// Any single-byte change to an encoded file is rejected, never decoded
        /// into a different value.
        #[test]
        fn any_corruption_is_rejected(idx: prop::sample::Index, flip in 1u8..=255) {
            let value: Vec<u32> = (0..64).collect();
            let mut file = encode(&value, 0x1234).expect("encodes");
            let i = idx.index(file.len());
            file[i] ^= flip;
            prop_assert!(decode::<Vec<u32>>(&file, 0x1234).is_err());
        }

        /// Truncated files are rejected.
        #[test]
        fn truncation_is_rejected(keep: prop::sample::Index) {
            let file = encode(&[1u8, 2, 3, 4], 0).expect("encodes");
            let n = keep.index(file.len());
            prop_assert!(decode::<[u8; 4]>(&file[..n], 0).is_err());
        }

        /// Arbitrary bytes never panic the decoder.
        #[test]
        fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..64)) {
            let _ = decode::<Vec<u8>>(&bytes, 0);
        }
    }
}
