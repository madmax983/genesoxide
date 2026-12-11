//! Save-state files: a versioned, ROM-checked container around
//! [`GenesisCoreSnapshot`](crate::GenesisCoreSnapshot).
//!
//! # File layout
//!
//! A save state is a fixed 20-byte header followed by the payload, the
//! encoded snapshot. Every header integer is little-endian.
//!
//! | Offset | Size | Field                                         |
//! |--------|------|-----------------------------------------------|
//! | 0      | 4    | magic, `b"GXSS"`                               |
//! | 4      | 2    | format version                                 |
//! | 6      | 2    | reserved, must be 0                            |
//! | 8      | 4    | CRC-32 of the ROM the state was taken from     |
//! | 12     | 4    | payload length in bytes                        |
//! | 16     | 4    | CRC-32 of the payload                          |
//!
//! # Versions and upgrades
//!
//! | Version | Payload                                                     |
//! |---------|-------------------------------------------------------------|
//! | 1       | `bincode` (positional), PR #36                              |
//! | 2       | CBOR with field names ([`FORMAT_VERSION`], written today)    |
//!
//! Every version from [`MIN_FORMAT_VERSION`] to [`FORMAT_VERSION`] loads.
//! Because the CBOR payload names its fields, adding a snapshot field marked
//! `#[serde(default)]`, or removing one, needs no version bump: old files
//! decode as they are. A change that old files cannot decode that way (a
//! rename, a new type, a field whose default would be wrong) bumps
//! [`FORMAT_VERSION`] and appends one step to [`MIGRATIONS`], which rewrites
//! the decoded CBOR tree of a version-`n` file into version `n + 1`'s shape.
//! A file is upgraded by running every step from its own version to the
//! current one ([`first_migration`]), then deserialized.
//!
//! Version 1 files are decoded with `bincode` into today's snapshot type and
//! then join the chain at version 2. That works only while the snapshot keeps
//! its version-1 layout; the committed fixtures under
//! `tests/fixtures/save-states/` fail the build on the first change that
//! breaks it (see `docs/adr/0012-save-state-upgrades.md`).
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
//! `parse_header`, [`encode_header`], `check_body`, `check_shape`,
//! [`payload_encoding`] and [`first_migration`] are pure,
//! so `verus/save_state.rs` mirrors them and proves their contracts: the header
//! round-trips, and each check accepts exactly the inputs its specification
//! allows. The tests below check the same properties against this code. See
//! `docs/adr/0010-save-state-files.md`.

use crate::prelude::*;
use ciborium::Value;
use serde::{Serialize, de::DeserializeOwned};

/// The four magic bytes that open every save-state file.
pub const MAGIC: [u8; 4] = *b"GXSS";

/// The save-state format this build writes.
///
/// Bump it, and append a step to [`MIGRATIONS`], when a snapshot change means
/// older files no longer decode correctly as they are (see the module docs).
pub const FORMAT_VERSION: u16 = 2;

/// The oldest save-state format this build still reads.
pub const MIN_FORMAT_VERSION: u16 = 1;

/// The oldest format whose payloads this build can decode.
///
/// That is [`MIN_FORMAT_VERSION`] with the `std` feature and
/// [`FIRST_CBOR_VERSION`] without it (format 1 needs `bincode`, which needs
/// `std`). Older supported files pass the header checks and then fail with
/// [`SaveStateError::Decode`].
pub const MIN_DECODABLE_VERSION: u16 = if cfg!(feature = "std") {
    MIN_FORMAT_VERSION
} else {
    FIRST_CBOR_VERSION
};

/// The first format whose payload is CBOR; the [`MIGRATIONS`] chain starts
/// here. Older formats are `bincode`.
pub const FIRST_CBOR_VERSION: u16 = 2;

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

/// The header fields that vary between files. The magic and reserved fields
/// are fixed, so they are not stored here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Format version the payload is encoded in.
    pub version: u16,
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
    #[error(
        "save-state format version {0} is not supported \
         (this build reads {MIN_FORMAT_VERSION} to {FORMAT_VERSION})"
    )]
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
    /// An upgrade step could not convert an older file.
    #[error("could not upgrade save state from format version {from}: {reason}")]
    Migrate {
        /// Version the failing step upgrades from.
        from: u16,
        /// What the step found wrong.
        reason: String,
    },
}

/// How a payload of a given format version is encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadEncoding {
    /// Positional `bincode` (format 1).
    Bincode,
    /// CBOR with field names (format 2 on).
    Cbor,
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

/// Encodes the 20-byte header for `h`, at the version `h` names.
#[must_use]
// Byte-by-byte pushes, as in `verus/save_state.rs`, whose proof follows them.
#[allow(clippy::vec_init_then_push)]
pub fn encode_header(h: Header) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(MAGIC[0]);
    out.push(MAGIC[1]);
    out.push(MAGIC[2]);
    out.push(MAGIC[3]);
    out.push(h.version as u8);
    out.push((h.version >> 8) as u8);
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
/// [`MAGIC`], carry a version from [`MIN_FORMAT_VERSION`] to
/// [`FORMAT_VERSION`] and have a zero reserved field.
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
    if version < MIN_FORMAT_VERSION || version > FORMAT_VERSION {
        return Err(FormatError::UnsupportedVersion(version));
    }
    if le_u16(bytes[6], bytes[7]) != 0 {
        return Err(FormatError::ReservedNonZero);
    }
    Ok(Header {
        version,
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

/// How the payload of a file at `version` is encoded. Total: callers pass
/// only versions [`parse_header`] accepted.
#[must_use]
pub const fn payload_encoding(version: u16) -> PayloadEncoding {
    if version < FIRST_CBOR_VERSION {
        PayloadEncoding::Bincode
    } else {
        PayloadEncoding::Cbor
    }
}

/// Index in [`MIGRATIONS`] of the first step a file at `version` needs.
///
/// Step `i` upgrades format `FIRST_CBOR_VERSION + i` to the next version, so a
/// file runs steps `first_migration(version)..MIGRATIONS.len()` and ends at
/// [`FORMAT_VERSION`]. Bincode files decode into version
/// [`FIRST_CBOR_VERSION`]'s shape and start at step 0.
#[must_use]
pub const fn first_migration(version: u16) -> usize {
    if version < FIRST_CBOR_VERSION {
        0
    } else {
        (version - FIRST_CBOR_VERSION) as usize
    }
}

// ---- Unverified glue ----

/// One upgrade step: rewrites the decoded CBOR tree of a file in place, from
/// one format version's snapshot shape to the next one's.
pub type Migration = fn(&mut Value) -> Result<(), String>;

/// The upgrade chain. Step `i` upgrades format `FIRST_CBOR_VERSION + i` to
/// `FIRST_CBOR_VERSION + i + 1`.
///
/// The array length is tied to [`FORMAT_VERSION`], so bumping the version
/// without adding its step does not compile. Empty today: format 2 is current.
pub const MIGRATIONS: [Migration; (FORMAT_VERSION - FIRST_CBOR_VERSION) as usize] = [];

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

/// Why format-1 files are refused without the `std` feature: `bincode` 1,
/// which reads and writes them, needs `std`. No `no_std` target ever wrote one.
#[cfg(not(feature = "std"))]
const FORMAT_1_NEEDS_STD: &str = "format 1 (bincode) save states need the std feature";

/// `bincode` options shared by encode and decode: the payload cap bounds what
/// a corrupt length prefix can make the decoder allocate.
#[cfg(feature = "std")]
fn codec() -> impl bincode::Options {
    use bincode::Options;
    bincode::DefaultOptions::new().with_limit(u64::from(MAX_PAYLOAD_LEN))
}

/// Wraps an encoded snapshot of the ROM with CRC `rom_crc` in a save-state
/// file at the current [`FORMAT_VERSION`].
///
/// # Errors
///
/// [`SaveStateError::Encode`] if the snapshot does not encode or its encoding
/// exceeds [`MAX_PAYLOAD_LEN`].
pub fn encode<T: Serialize>(snapshot: &T, rom_crc: u32) -> Result<Vec<u8>, SaveStateError> {
    encode_as(snapshot, rom_crc, FORMAT_VERSION)
}

/// Like [`encode`], but writes the payload encoding of `version`. Older
/// versions exist so tests can build the files earlier releases wrote.
///
/// # Errors
///
/// As [`encode`].
pub fn encode_as<T: Serialize>(
    snapshot: &T,
    rom_crc: u32,
    version: u16,
) -> Result<Vec<u8>, SaveStateError> {
    let payload = match payload_encoding(version) {
        #[cfg(feature = "std")]
        PayloadEncoding::Bincode => {
            use bincode::Options;
            codec()
                .serialize(snapshot)
                .map_err(|e| SaveStateError::Encode(e.to_string()))?
        }
        #[cfg(not(feature = "std"))]
        PayloadEncoding::Bincode => {
            return Err(SaveStateError::Encode(FORMAT_1_NEEDS_STD.into()));
        }
        PayloadEncoding::Cbor => {
            let mut buf = Vec::new();
            ciborium::into_writer(snapshot, &mut buf)
                .map_err(|e| SaveStateError::Encode(e.to_string()))?;
            buf
        }
    };
    let payload_len = u32::try_from(payload.len())
        .ok()
        .filter(|&n| n <= MAX_PAYLOAD_LEN)
        .ok_or_else(|| SaveStateError::Encode("snapshot exceeds the payload limit".into()))?;
    let mut out = encode_header(Header {
        version,
        rom_crc,
        payload_len,
        payload_crc: crc32(&payload),
    });
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Runs steps `first..` of `chain` on `value`, which is in the shape of format
/// `FIRST_CBOR_VERSION + first`.
///
/// # Errors
///
/// [`SaveStateError::Migrate`] naming the version whose step failed.
pub fn apply_migrations(
    value: &mut Value,
    first: usize,
    chain: &[Migration],
) -> Result<(), SaveStateError> {
    for (i, step) in chain.iter().enumerate().skip(first) {
        step(value).map_err(|reason| SaveStateError::Migrate {
            from: FIRST_CBOR_VERSION + i as u16,
            reason,
        })?;
    }
    Ok(())
}

/// Unwraps a save-state file taken from the ROM with CRC `rom_crc`, upgrades
/// it to the current format and decodes its snapshot. Runs the header and
/// body checks before decoding anything.
///
/// `T` is the current snapshot type, and also the type format-1 (`bincode`)
/// payloads are read through; that holds while [`MIGRATIONS`] is empty. Once
/// it is not, call [`decode_with`] with a frozen copy of the format-2 type.
///
/// # Errors
///
/// [`SaveStateError::Format`] if a check fails, [`SaveStateError::Decode`] if
/// the payload does not decode, [`SaveStateError::Migrate`] if an upgrade step
/// rejects it.
pub fn decode<T: Serialize + DeserializeOwned>(
    bytes: &[u8],
    rom_crc: u32,
) -> Result<T, SaveStateError> {
    decode_with::<T, T>(bytes, rom_crc, &MIGRATIONS)
}

/// [`decode`] with an explicit upgrade chain and legacy type.
///
/// `L` is the snapshot type in format [`FIRST_CBOR_VERSION`]'s shape: format-1
/// (`bincode`, positional) payloads are decoded into it, re-encoded as a CBOR
/// tree, and then run the whole chain.
///
/// # Errors
///
/// As [`decode`].
pub fn decode_with<T: DeserializeOwned, L: Serialize + DeserializeOwned>(
    bytes: &[u8],
    rom_crc: u32,
    chain: &[Migration],
) -> Result<T, SaveStateError> {
    let header = parse_header(bytes)?;
    let payload = &bytes[HEADER_LEN..];
    check_body(header, payload.len() as u64, crc32(payload), rom_crc)?;
    let decode_err = |e: &dyn core::fmt::Display| SaveStateError::Decode(e.to_string());
    let mut value: Value = match payload_encoding(header.version) {
        #[cfg(not(feature = "std"))]
        PayloadEncoding::Bincode => {
            return Err(SaveStateError::Decode(FORMAT_1_NEEDS_STD.into()));
        }
        #[cfg(feature = "std")]
        PayloadEncoding::Bincode => {
            use bincode::Options;
            // Format 1 has no field names, so it is read through the
            // format-2 type, then rejoins the chain at FIRST_CBOR_VERSION.
            let legacy: L = codec().deserialize(payload).map_err(|e| decode_err(&e))?;
            Value::serialized(&legacy).map_err(|e| decode_err(&e))?
        }
        PayloadEncoding::Cbor => {
            let mut rest = payload;
            let value = ciborium::from_reader(&mut rest).map_err(|e| decode_err(&e))?;
            if !rest.is_empty() {
                return Err(SaveStateError::Decode(format!(
                    "{} bytes follow the snapshot",
                    rest.len()
                )));
            }
            value
        }
    };
    apply_migrations(&mut value, first_migration(header.version), chain)?;
    value.deserialized().map_err(|e| decode_err(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn header_strategy() -> impl Strategy<Value = Header> {
        (
            MIN_FORMAT_VERSION..=FORMAT_VERSION,
            any::<u32>(),
            any::<u32>(),
            any::<u32>(),
        )
            .prop_map(|(version, rom_crc, payload_len, payload_crc)| Header {
                version,
                rom_crc,
                payload_len,
                payload_crc,
            })
    }

    /// A snapshot-like struct as format 2 knew it.
    #[derive(Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
    struct OldShape {
        frames: u64,
        ram: Vec<u8>,
    }

    /// The same struct after a hypothetical format 3 renamed `frames` and
    /// added a field with no usable serde default.
    #[derive(Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
    struct NewShape {
        frame_count: u64,
        ram: Vec<u8>,
        region: String,
    }

    fn field_mut<'a>(map: &'a mut Value, name: &str) -> Option<&'a mut Value> {
        map.as_map_mut()?
            .iter_mut()
            .find(|(k, _)| k.as_text() == Some(name))
            .map(|(_, v)| v)
    }

    /// Format 2 -> 3 for [`NewShape`]: rename `frames`, add `region`.
    fn rename_frames(v: &mut Value) -> Result<(), String> {
        let map = v.as_map_mut().ok_or("snapshot is not a map")?;
        let key = map
            .iter_mut()
            .find(|(k, _)| k.as_text() == Some("frames"))
            .ok_or("no `frames` field")?;
        key.0 = Value::Text("frame_count".into());
        map.push((Value::Text("region".into()), Value::Text("ntsc".into())));
        Ok(())
    }

    /// Format 3 -> 4: doubles `frame_count`, so the test can see order.
    fn double_frames(v: &mut Value) -> Result<(), String> {
        let n = field_mut(v, "frame_count").ok_or("no `frame_count` field")?;
        let x: u64 = n
            .as_integer()
            .and_then(|i| i.try_into().ok())
            .ok_or("not u64")?;
        *n = Value::Integer((x * 2).into());
        Ok(())
    }

    fn always_fails(_: &mut Value) -> Result<(), String> {
        Err("unrecognised layout".into())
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
            version: FORMAT_VERSION,
            rom_crc: 0x0403_0201,
            payload_len: 0x0807_0605,
            payload_crc: 0x0C0B_0A09,
        });
        assert_eq!(
            bytes,
            [
                b'G', b'X', b'S', b'S', 2, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12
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
    fn versions_outside_the_supported_range_are_rejected() {
        let mut bytes = encode_header(Header {
            version: FORMAT_VERSION,
            rom_crc: 0,
            payload_len: 0,
            payload_crc: 0,
        });
        for v in [0, FORMAT_VERSION + 1, 0x0100, u16::MAX] {
            bytes[4..6].copy_from_slice(&v.to_le_bytes());
            assert_eq!(
                parse_header(&bytes),
                Err(FormatError::UnsupportedVersion(v))
            );
        }
        for v in MIN_FORMAT_VERSION..=FORMAT_VERSION {
            bytes[4..6].copy_from_slice(&v.to_le_bytes());
            assert_eq!(parse_header(&bytes).map(|h| h.version), Ok(v));
        }
    }

    #[test]
    fn encoding_and_first_step_follow_the_version() {
        assert_eq!(payload_encoding(1), PayloadEncoding::Bincode);
        for v in FIRST_CBOR_VERSION..=FORMAT_VERSION {
            assert_eq!(payload_encoding(v), PayloadEncoding::Cbor);
        }
        assert_eq!(first_migration(1), 0);
        assert_eq!(first_migration(FIRST_CBOR_VERSION), 0);
        assert_eq!(first_migration(FORMAT_VERSION), MIGRATIONS.len());
    }

    #[test]
    fn every_supported_version_round_trips_a_value() {
        let value = OldShape {
            frames: 77,
            ram: (0..=255).collect(),
        };
        for v in MIN_DECODABLE_VERSION..=FORMAT_VERSION {
            let file = encode_as(&value, 9, v).expect("encodes");
            assert_eq!(parse_header(&file).map(|h| h.version), Ok(v));
            assert_eq!(
                decode::<OldShape>(&file, 9),
                Ok(OldShape {
                    frames: value.frames,
                    ram: value.ram.clone()
                })
            );
        }
    }

    /// Without `std` there is no `bincode`: format 1 neither encodes nor
    /// decodes, and says why, while its header still passes the checks.
    #[cfg(not(feature = "std"))]
    #[test]
    fn format_1_needs_std() {
        assert_eq!(MIN_DECODABLE_VERSION, FIRST_CBOR_VERSION);
        assert_eq!(
            encode_as(&1u8, 0, 1),
            Err(SaveStateError::Encode(FORMAT_1_NEEDS_STD.into()))
        );
        let payload = [0u8; 4];
        let mut file = encode_header(Header {
            version: 1,
            rom_crc: 0,
            payload_len: payload.len() as u32,
            payload_crc: crc32(&payload),
        });
        file.extend_from_slice(&payload);
        assert_eq!(
            decode::<u8>(&file, 0),
            Err(SaveStateError::Decode(FORMAT_1_NEEDS_STD.into()))
        );
    }

    #[cfg(feature = "std")]
    #[test]
    fn std_decodes_every_supported_format() {
        assert_eq!(MIN_DECODABLE_VERSION, MIN_FORMAT_VERSION);
    }

    #[test]
    fn the_chain_upgrades_old_files_in_order() {
        let old = OldShape {
            frames: 5,
            ram: vec![1, 2, 3],
        };
        let chain: [Migration; 2] = [rename_frames, double_frames];
        let expected = NewShape {
            frame_count: 10,
            ram: vec![1, 2, 3],
            region: "ntsc".into(),
        };
        // A format-2 file runs both steps; a format-1 (bincode) file joins the
        // chain at format 2 and runs both too.
        for v in MIN_DECODABLE_VERSION..=2 {
            let file = encode_as(&old, 0, v).expect("encodes");
            assert_eq!(
                decode_with::<NewShape, OldShape>(&file, 0, &chain),
                Ok(NewShape {
                    frame_count: expected.frame_count,
                    ram: expected.ram.clone(),
                    region: expected.region.clone()
                })
            );
        }
        // Without its step the old file does not decode as the new type.
        let file = encode_as(&old, 0, 2).expect("encodes");
        assert!(matches!(
            decode_with::<NewShape, OldShape>(&file, 0, &[]),
            Err(SaveStateError::Decode(_))
        ));
    }

    #[test]
    fn apply_migrations_starts_at_the_files_step() {
        let mut v = Value::serialized(&NewShape {
            frame_count: 3,
            ram: vec![],
            region: String::new(),
        })
        .expect("serializes");
        // Starting at step 1 skips the rename (which would fail: there is no
        // `frames` field) and only doubles.
        apply_migrations(&mut v, 1, &[rename_frames, double_frames]).expect("upgrades");
        let n: NewShape = v.deserialized().expect("decodes");
        assert_eq!(n.frame_count, 6);
    }

    #[test]
    fn a_failing_step_names_its_version() {
        let file = encode_as(&7u32, 0, FIRST_CBOR_VERSION).expect("encodes");
        assert_eq!(
            decode_with::<u32, u32>(&file, 0, &[always_fails]),
            Err(SaveStateError::Migrate {
                from: FIRST_CBOR_VERSION,
                reason: "unrecognised layout".into()
            })
        );
    }

    #[test]
    fn serde_defaults_fill_fields_old_files_lack() {
        #[derive(Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
        struct Grown {
            frames: u64,
            ram: Vec<u8>,
            #[serde(default)]
            added_later: u32,
        }
        let file = encode(
            &OldShape {
                frames: 4,
                ram: vec![9],
            },
            0,
        )
        .expect("encodes");
        assert_eq!(
            decode::<Grown>(&file, 0),
            Ok(Grown {
                frames: 4,
                ram: vec![9],
                added_later: 0
            })
        );
    }

    #[test]
    fn trailing_bytes_after_the_cbor_payload_are_rejected() {
        let mut payload = Vec::new();
        ciborium::into_writer(&1u8, &mut payload).expect("encodes");
        payload.push(0);
        let mut file = encode_header(Header {
            version: FORMAT_VERSION,
            rom_crc: 0,
            payload_len: payload.len() as u32,
            payload_crc: crc32(&payload),
        });
        file.extend_from_slice(&payload);
        assert!(matches!(
            decode::<u8>(&file, 0),
            Err(SaveStateError::Decode(_))
        ));
    }

    #[test]
    fn check_order_reports_length_before_checksum_before_rom() {
        let h = Header {
            version: FORMAT_VERSION,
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
            version: FORMAT_VERSION,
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
        assert!(core::error::Error::source(&e).is_some());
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
                && (MIN_FORMAT_VERSION..=FORMAT_VERSION).contains(&le_u16(bytes[4], bytes[5]))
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

        /// Arbitrary payloads behind a valid header never panic either
        /// decoder, whichever version the header names.
        #[test]
        fn arbitrary_payloads_never_panic(
            version in MIN_FORMAT_VERSION..=FORMAT_VERSION,
            payload in proptest::collection::vec(any::<u8>(), 0..256),
        ) {
            let mut file = encode_header(Header {
                version,
                rom_crc: 0,
                payload_len: payload.len() as u32,
                payload_crc: crc32(&payload),
            });
            file.extend_from_slice(&payload);
            let _ = decode::<Vec<u8>>(&file, 0);
            let _ = decode::<OldShape>(&file, 0);
        }

        /// Every supported version decodes what it encodes.
        #[test]
        fn versions_round_trip(version in MIN_DECODABLE_VERSION..=FORMAT_VERSION, frames: u64, ram in proptest::collection::vec(any::<u8>(), 0..64)) {
            let file = encode_as(&OldShape { frames, ram: ram.clone() }, 1, version).expect("encodes");
            prop_assert_eq!(decode::<OldShape>(&file, 1), Ok(OldShape { frames, ram }));
        }
    }
}
