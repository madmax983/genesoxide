//! Verus specification and proof of the save-state file checks.
//!
//! This file mirrors the pure part of `crates/genesoxide-core/src/save_state.rs`
//! (same types, same code) so its executable functions are checked against the
//! specs below. It proves:
//!
//! * the header round-trips: `encode_header(h)` is exactly the documented
//!   20-byte little-endian layout, and parsing it (followed by any payload)
//!   gives back `h` whenever `h.version` is a supported format;
//! * `parse_header` accepts exactly the inputs at least 20 bytes long that
//!   carry the magic, a format version from `MIN_FORMAT_VERSION` to
//!   `FORMAT_VERSION` and a zero reserved field, and reports the first failing
//!   check;
//! * the upgrade plan is sound: `payload_encoding` picks bincode exactly for
//!   the pre-CBOR formats, and `first_migration` of every supported version is
//!   a valid start in the migration chain, at the step that upgrades that very
//!   version, so running the chain from there ends at `FORMAT_VERSION`;
//! * `check_body` accepts exactly when the declared payload length equals the
//!   bytes present and is within the cap, the payload CRC matches and the
//!   state's ROM is the running ROM; a `WrongRom` error names both ROMs;
//! * `check_shape` accepts exactly the snapshots whose buffers have the
//!   lengths `GenesisCore::restore` copies into (its precondition), so a load
//!   never reaches `restore` with a buffer that would panic `copy_from_slice`.
//!
//! CRC-32 itself, the bincode/CBOR payloads and the migration steps are
//! unverified glue: the runtime
//! module's property tests cover them (any single-byte corruption is rejected,
//! arbitrary bytes never panic). Keep the two files in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/save_state.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

pub const FORMAT_VERSION: u16 = 2;

pub const MIN_FORMAT_VERSION: u16 = 1;

pub const FIRST_CBOR_VERSION: u16 = 2;

/// `MIGRATIONS.len()` in the runtime module (its array length is
/// `FORMAT_VERSION - FIRST_CBOR_VERSION`).
pub const MIGRATION_COUNT: usize = 0;

pub const HEADER_LEN: usize = 20;

/// 16 MiB (`16 << 20` in the runtime module).
pub const MAX_PAYLOAD_LEN: u32 = 0x0100_0000;

pub const WORK_RAM_LEN: u64 = 0x1_0000;

pub const Z80_RAM_LEN: u64 = 0x2000;

pub const VRAM_LEN: u64 = 0x1_0000;

pub const CRAM_LEN: u64 = 64;

pub const VSRAM_LEN: u64 = 40;

pub const VDP_REGISTERS_LEN: u64 = 24;

#[derive(Clone, Copy)]
pub struct Header {
    pub version: u16,
    pub rom_crc: u32,
    pub payload_len: u32,
    pub payload_crc: u32,
}

#[derive(Clone, Copy)]
pub enum ShapeField {
    WorkRam,
    Z80Ram,
    Vram,
    Cram,
    Vsram,
    VdpRegisters,
}

#[derive(Clone, Copy)]
pub struct Shape {
    pub work_ram: u64,
    pub z80_ram: u64,
    pub vram: u64,
    pub cram: u64,
    pub vsram: u64,
    pub vdp_registers: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PayloadEncoding {
    Bincode,
    Cbor,
}

#[derive(Clone, Copy)]
pub enum FormatError {
    TooShort,
    BadMagic,
    UnsupportedVersion(u16),
    ReservedNonZero,
    LengthMismatch { declared: u32, actual: u64 },
    PayloadTooLarge(u32),
    ChecksumMismatch { expected: u32, found: u32 },
    WrongRom { expected: u32, found: u32 },
    BadShape(ShapeField),
}

// ── Specs: the file layout in the module docs' own terms ─────────────────────
/// `b"GXSS"`.
pub open spec fn magic() -> Seq<u8> {
    seq![0x47u8, 0x58u8, 0x53u8, 0x53u8]
}

pub open spec fn le_u16_spec(b0: u8, b1: u8) -> u16 {
    (b0 as u16) | ((b1 as u16) << 8u16)
}

pub open spec fn le_u32_spec(b0: u8, b1: u8, b2: u8, b3: u8) -> u32 {
    (b0 as u32) | ((b1 as u32) << 8u32) | ((b2 as u32) << 16u32) | ((b3 as u32) << 24u32)
}

/// The four little-endian bytes of `v`.
pub open spec fn u32_bytes(v: u32) -> Seq<u8> {
    seq![v as u8, (v >> 8u32) as u8, (v >> 16u32) as u8, (v >> 24u32) as u8]
}

/// The formats this build reads.
pub open spec fn supported(v: u16) -> bool {
    MIN_FORMAT_VERSION <= v && v <= FORMAT_VERSION
}

/// The 20-byte header of `h`: magic, version (LE), reserved 0, then the
/// ROM CRC, payload length and payload CRC (each LE).
pub open spec fn header_bytes(h: Header) -> Seq<u8> {
    magic() + seq![h.version as u8, (h.version >> 8u16) as u8, 0u8, 0u8] + u32_bytes(h.rom_crc)
        + u32_bytes(h.payload_len) + u32_bytes(h.payload_crc)
}

/// What parsing `s` must give: the first failing check, or the header.
pub open spec fn parse_spec(s: Seq<u8>) -> Result<Header, FormatError> {
    if s.len() < 20 {
        Err(FormatError::TooShort)
    } else if s[0] != 0x47u8 || s[1] != 0x58u8 || s[2] != 0x53u8 || s[3] != 0x53u8 {
        Err(FormatError::BadMagic)
    } else if !supported(le_u16_spec(s[4], s[5])) {
        Err(FormatError::UnsupportedVersion(le_u16_spec(s[4], s[5])))
    } else if le_u16_spec(s[6], s[7]) != 0 {
        Err(FormatError::ReservedNonZero)
    } else {
        Ok(
            Header {
                version: le_u16_spec(s[4], s[5]),
                rom_crc: le_u32_spec(s[8], s[9], s[10], s[11]),
                payload_len: le_u32_spec(s[12], s[13], s[14], s[15]),
                payload_crc: le_u32_spec(s[16], s[17], s[18], s[19]),
            },
        )
    }
}

/// When a parsed header may be loaded into the running ROM.
pub open spec fn body_ok(h: Header, actual_len: u64, actual_crc: u32, rom_crc: u32) -> bool {
    h.payload_len as u64 == actual_len && h.payload_len <= MAX_PAYLOAD_LEN && h.payload_crc
        == actual_crc && h.rom_crc == rom_crc
}

/// `GenesisCore::restore`'s precondition: every copied buffer has the exact
/// length of the array it is copied into.
pub open spec fn shape_ok(s: Shape) -> bool {
    s.work_ram == WORK_RAM_LEN && s.z80_ram == Z80_RAM_LEN && s.vram == VRAM_LEN && s.cram
        == CRAM_LEN && s.vsram == VSRAM_LEN && s.vdp_registers == VDP_REGISTERS_LEN
}

// ── Byte assembly ────────────────────────────────────────────────────────────
pub fn le_u16(b0: u8, b1: u8) -> (r: u16)
    ensures
        r == le_u16_spec(b0, b1),
{
    (b0 as u16) | ((b1 as u16) << 8u16)
}

pub fn le_u32(b0: u8, b1: u8, b2: u8, b3: u8) -> (r: u32)
    ensures
        r == le_u32_spec(b0, b1, b2, b3),
{
    (b0 as u32) | ((b1 as u32) << 8u32) | ((b2 as u32) << 16u32) | ((b3 as u32) << 24u32)
}

/// Splitting a word into little-endian bytes and assembling them is the
/// identity.
pub proof fn lemma_u32_round_trip(v: u32)
    ensures
        le_u32_spec(v as u8, (v >> 8u32) as u8, (v >> 16u32) as u8, (v >> 24u32) as u8) == v,
{
    assert(((v as u8) as u32) | ((((v >> 8u32) as u8) as u32) << 8u32) | ((((v >> 16u32) as u8)
        as u32) << 16u32) | ((((v >> 24u32) as u8) as u32) << 24u32) == v) by (bit_vector);
}

/// Splitting a half-word into little-endian bytes and assembling them is the
/// identity; the zero reserved field reads back as 0.
pub proof fn lemma_u16_round_trip(v: u16)
    ensures
        le_u16_spec(v as u8, (v >> 8u16) as u8) == v,
        le_u16_spec(0u8, 0u8) == 0u16,
{
    assert(((v as u8) as u16) | ((((v >> 8u16) as u8) as u16) << 8u16) == v) by (bit_vector);
    assert(((0u8 as u16) | ((0u8 as u16) << 8u16)) == 0u16) by (bit_vector);
}

// ── Header encode / parse ────────────────────────────────────────────────────
pub fn encode_header(h: Header) -> (r: Vec<u8>)
    ensures
        r@ == header_bytes(h),
        r@.len() == HEADER_LEN,
{
    let mut out: Vec<u8> = Vec::new();
    out.push(0x47u8);
    out.push(0x58u8);
    out.push(0x53u8);
    out.push(0x53u8);
    out.push(h.version as u8);
    out.push((h.version >> 8u16) as u8);
    out.push(0);
    out.push(0);
    out.push(h.rom_crc as u8);
    out.push((h.rom_crc >> 8u32) as u8);
    out.push((h.rom_crc >> 16u32) as u8);
    out.push((h.rom_crc >> 24u32) as u8);
    out.push(h.payload_len as u8);
    out.push((h.payload_len >> 8u32) as u8);
    out.push((h.payload_len >> 16u32) as u8);
    out.push((h.payload_len >> 24u32) as u8);
    out.push(h.payload_crc as u8);
    out.push((h.payload_crc >> 8u32) as u8);
    out.push((h.payload_crc >> 16u32) as u8);
    out.push((h.payload_crc >> 24u32) as u8);
    assert(out@ =~= header_bytes(h));
    out
}

pub fn parse_header(bytes: &[u8]) -> (r: Result<Header, FormatError>)
    ensures
        r == parse_spec(bytes@),
{
    if bytes.len() < HEADER_LEN {
        return Err(FormatError::TooShort);
    }
    if bytes[0] != 0x47u8 || bytes[1] != 0x58u8 || bytes[2] != 0x53u8 || bytes[3] != 0x53u8 {
        return Err(FormatError::BadMagic);
    }
    let version = le_u16(bytes[4], bytes[5]);
    if version < MIN_FORMAT_VERSION || version > FORMAT_VERSION {
        return Err(FormatError::UnsupportedVersion(version));
    }
    if le_u16(bytes[6], bytes[7]) != 0 {
        return Err(FormatError::ReservedNonZero);
    }
    Ok(
        Header {
            version,
            rom_crc: le_u32(bytes[8], bytes[9], bytes[10], bytes[11]),
            payload_len: le_u32(bytes[12], bytes[13], bytes[14], bytes[15]),
            payload_crc: le_u32(bytes[16], bytes[17], bytes[18], bytes[19]),
        },
    )
}

/// The spine: a written header of a supported format, followed by any
/// payload, parses back to the header it was written from.
pub proof fn lemma_header_round_trip(h: Header, payload: Seq<u8>)
    requires
        supported(h.version),
    ensures
        parse_spec(header_bytes(h) + payload) == Ok::<Header, FormatError>(h),
{
    lemma_u16_round_trip(h.version);
    lemma_u32_round_trip(h.rom_crc);
    lemma_u32_round_trip(h.payload_len);
    lemma_u32_round_trip(h.payload_crc);
    let s = header_bytes(h) + payload;
    assert(header_bytes(h).len() == 20);
    assert(s.len() >= 20);
    assert(s[0] == 0x47u8 && s[1] == 0x58u8 && s[2] == 0x53u8 && s[3] == 0x53u8);
    assert(s[4] == h.version as u8 && s[5] == (h.version >> 8u16) as u8 && s[6] == 0u8 && s[7]
        == 0u8);
    assert(s[8] == h.rom_crc as u8 && s[9] == (h.rom_crc >> 8u32) as u8 && s[10] == (h.rom_crc
        >> 16u32) as u8 && s[11] == (h.rom_crc >> 24u32) as u8);
    assert(s[12] == h.payload_len as u8 && s[13] == (h.payload_len >> 8u32) as u8 && s[14] == (
    h.payload_len >> 16u32) as u8 && s[15] == (h.payload_len >> 24u32) as u8);
    assert(s[16] == h.payload_crc as u8 && s[17] == (h.payload_crc >> 8u32) as u8 && s[18] == (
    h.payload_crc >> 16u32) as u8 && s[19] == (h.payload_crc >> 24u32) as u8);
}

/// The executable pair round-trips: what `encode_header` writes,
/// `parse_header` reads back.
pub fn round_trip(h: Header) -> (r: Result<Header, FormatError>)
    requires
        supported(h.version),
    ensures
        r == Ok::<Header, FormatError>(h),
{
    let bytes = encode_header(h);
    proof {
        lemma_header_round_trip(h, Seq::<u8>::empty());
        assert(header_bytes(h) + Seq::<u8>::empty() =~= header_bytes(h));
    }
    parse_header(bytes.as_slice())
}

// ── Upgrade plan ─────────────────────────────────────────────────────────────
pub fn payload_encoding(version: u16) -> (r: PayloadEncoding)
    ensures
        r == PayloadEncoding::Bincode <==> version < FIRST_CBOR_VERSION,
        r == PayloadEncoding::Cbor <==> version >= FIRST_CBOR_VERSION,
{
    if version < FIRST_CBOR_VERSION {
        PayloadEncoding::Bincode
    } else {
        PayloadEncoding::Cbor
    }
}

/// Step `i` of the chain upgrades format `FIRST_CBOR_VERSION + i`. A file
/// starts at the step for its own version (bincode files are read in
/// `FIRST_CBOR_VERSION`'s shape, so they start at step 0), the start is never
/// past the end of the chain, and the steps it runs bring it to exactly
/// `FORMAT_VERSION`.
pub fn first_migration(version: u16) -> (r: usize)
    ensures
        supported(version) ==> r <= MIGRATION_COUNT,
        supported(version) ==> FIRST_CBOR_VERSION as int + r as int + (MIGRATION_COUNT - r)
            == FORMAT_VERSION as int,
        version >= FIRST_CBOR_VERSION ==> FIRST_CBOR_VERSION as int + r as int == version as int,
        version < FIRST_CBOR_VERSION ==> r == 0,
{
    if version < FIRST_CBOR_VERSION {
        0
    } else {
        (version - FIRST_CBOR_VERSION) as usize
    }
}

// ── Body and shape checks ────────────────────────────────────────────────────
pub fn check_body(h: Header, actual_len: u64, actual_crc: u32, rom_crc: u32) -> (r: Result<
    (),
    FormatError,
>)
    ensures
        (r matches Ok(_)) <==> body_ok(h, actual_len, actual_crc, rom_crc),
        r matches Err(FormatError::LengthMismatch { declared, actual }) ==> declared
            == h.payload_len && actual == actual_len && h.payload_len as u64 != actual_len,
        r matches Err(FormatError::PayloadTooLarge(n)) ==> n == h.payload_len && n
            > MAX_PAYLOAD_LEN,
        r matches Err(FormatError::ChecksumMismatch { expected, found }) ==> expected
            == h.payload_crc && found == actual_crc && expected != found,
        r matches Err(FormatError::WrongRom { expected, found }) ==> expected == rom_crc && found
            == h.rom_crc && expected != found,
        // Only these four errors are possible.
        !(r matches Err(FormatError::TooShort)) && !(r matches Err(FormatError::BadMagic)) && !(r
            matches Err(FormatError::UnsupportedVersion(_))) && !(r matches Err(
            FormatError::ReservedNonZero,
        )) && !(r matches Err(FormatError::BadShape(_))),
{
    if h.payload_len as u64 != actual_len {
        return Err(FormatError::LengthMismatch { declared: h.payload_len, actual: actual_len });
    }
    if h.payload_len > MAX_PAYLOAD_LEN {
        return Err(FormatError::PayloadTooLarge(h.payload_len));
    }
    if h.payload_crc != actual_crc {
        return Err(FormatError::ChecksumMismatch { expected: h.payload_crc, found: actual_crc });
    }
    if h.rom_crc != rom_crc {
        return Err(FormatError::WrongRom { expected: rom_crc, found: h.rom_crc });
    }
    Ok(())
}

pub fn check_shape(s: Shape) -> (r: Result<(), FormatError>)
    ensures
        (r matches Ok(_)) <==> shape_ok(s),
        // A rejection is always a shape error, naming a buffer that is wrong.
        r matches Err(e) ==> e matches FormatError::BadShape(_),
        r matches Err(FormatError::BadShape(ShapeField::WorkRam)) ==> s.work_ram != WORK_RAM_LEN,
        r matches Err(FormatError::BadShape(ShapeField::Z80Ram)) ==> s.z80_ram != Z80_RAM_LEN,
        r matches Err(FormatError::BadShape(ShapeField::Vram)) ==> s.vram != VRAM_LEN,
        r matches Err(FormatError::BadShape(ShapeField::Cram)) ==> s.cram != CRAM_LEN,
        r matches Err(FormatError::BadShape(ShapeField::Vsram)) ==> s.vsram != VSRAM_LEN,
        r matches Err(FormatError::BadShape(ShapeField::VdpRegisters)) ==> s.vdp_registers
            != VDP_REGISTERS_LEN,
{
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

/// A file is loaded only if its header parses and its body checks pass; the
/// decoded snapshot then reaches `restore` only if its shape passes. Composed,
/// a load that reaches `restore` satisfied every spec above.
pub fn accept(bytes: &[u8], actual_crc: u32, rom_crc: u32, shape: Shape) -> (r: bool)
    requires
        bytes@.len() >= HEADER_LEN,
    ensures
        r <==> (parse_spec(bytes@) matches Ok(h) && body_ok(
            h,
            (bytes@.len() - HEADER_LEN) as u64,
            actual_crc,
            rom_crc,
        ) && shape_ok(shape)),
{
    match parse_header(bytes) {
        Err(_) => false,
        Ok(h) => {
            let len = (bytes.len() - HEADER_LEN) as u64;
            match check_body(h, len, actual_crc, rom_crc) {
                Err(_) => false,
                Ok(()) => match check_shape(shape) {
                    Err(_) => false,
                    Ok(()) => true,
                },
            }
        },
    }
}

fn main() {
}

} // verus!
