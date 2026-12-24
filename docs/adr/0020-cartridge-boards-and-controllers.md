# ADR 0020: Cartridge boards and controller ports like Genesis Plus GX

- Status: accepted
- Date: 2026-12-22

## Context

A comparison with Genesis Plus GX (GPGX, commit 6f6d34f) found these gaps
around the cartridge slot and the controller ports.

| Area | Before |
|---|---|
| Battery RAM | The header flags `0xF8` (odd lane, in almost every retail battery cartridge) were read as "even lane", so saves of those games were dropped. |
| 6-button pad | X/Y/Z/Mode appeared one step of the poll too early, so games did not see them. |
| Boards | Only a flat 4 MB ROM and the Sega bank mapper. Unlicensed games with protection chips or their own banking did not run. |
| Serial EEPROM | Word writes clocked the chip twice on boards that ignore byte strobes; titles were missing. |
| Peripherals | One pad per port. |
| ROM files | Plain dumps only. |
| Region | Only the header's region letters. |

GPGX's licence is non-commercial. The checksums, addresses and values here are
facts about the hardware; the code is our own.

## Decision

### Cartridge

`cartridge::Cartridge` owns the ROM, backup memory and board, and answers for
`0x000000..=0x9FFFFF` and the `/TIME` area `0xA13000..=0xA130FF` (new region
`BusRegion::CartridgeTime`).

- **Page table.** The lower 4 MB is 64 pages of 64 KB, one byte each. A bit
  mask marks the pages that are not plain ROM, so the common read tests one bit
  and indexes the ROM once per word. On the profiled workloads this costs fewer
  instructions than the old per-byte EEPROM, SRAM and mapper checks (see
  Consequences).
- **Boards by checksum.** `database.rs` maps (header checksum, computed
  checksum) to an enum `BoardKind` plus up to four protection registers. No
  trait objects.
- **Backup RAM** starts erased (0xFF), as games expect. RAM that overlaps ROM
  starts hidden; RAM beside it starts mapped. The buffer grows when written, so
  a game that never saves costs nothing (ADR 0017).
- **Dumps.** `rom::normalize_dump` undoes SMD interleaving and byte swapping.
  It runs on owned ROMs; `LoadStaticRom` takes a plain dump, since converting
  one would need a copy. MDX files have no marker, so the desktop goes by the
  extension.

### Controllers

`io::Controllers` owns the I/O chip and the devices. Reads take every line the
console drives from the data register and the others from the device.

- Devices: `None`, `Pad`, `TeamPlayer`, `FourWayPlay`, `Mouse`. J-Carts add two
  pads on the cartridge.
- Button commands now address a **player**: the pads on port 1 in order, then
  port 2, then the J-Cart. With one pad per port nothing changes.
- The pad type defaults to what the ROM header lists. Some older games misread
  a 6-button pad. `Command::SetPadType { pad_type: Some(_) }` overrides it.
- Time reaches the pads as one counter, applied when a pad changes state.
  Advancing ten pads after every instruction would cost far more.

### Save states

`FORMAT_VERSION` stays 2. New fields have defaults, and the old `Flat` / `Ssf2`
bank states load as the page tables they stood for. Where backup RAM sits comes
from the ROM, so an old state cannot bring the wrong lane back. Loading a state
file keeps the devices that are plugged in.

### Proofs

| File | Proves |
|---|---|
| `verus/cartridge.rs` | Bank arithmetic: banks never overlap, mirrors are the page modulo the ROM size, a bank window shows the selected 512 KB. |
| `verus/cart_sram.rs` | Every index is in bounds; a write is read back and changes no other address; a short buffer is invisible. |
| `verus/controller_io.rs` | A 6-button burst comes out in the documented order; the edge counter saturates; a read takes each bit from one side. |
| `verus/bus.rs` | The cartridge regions, disjoint from all others. |

## Consequences

- Retail battery saves work. A `.srm` file written by an earlier build for one
  of those games holds nothing useful.
- `scene` went from 14.30M to 13.62M instructions per frame and `midline` from
  13.38M to 12.25M, measured before merging ADR 0019's changes.
- No commercial or unlicensed ROM was available, so each board is tested
  against synthetic ROMs only. The values were read from GPGX, not from
  cartridges.

### Left out

- Boards: Seganet ROM-write, Super Mario World 64, the T-5740 SPI EEPROM
  (Pier Solar), flash saves (SGDK "FL", ColocoDX, Life on Mars), Kaiser
  Wave/YX5200 audio, MegaSD, lock-on beyond the combined Sonic 3 & Knuckles
  image, Game Genie, the Top Shooter arcade board, and the TMSS-bypass resets
  of the Micro Machines and Realtec boards.
- Devices: light guns (they need the VDP's HV latch and level 2 interrupt),
  Activator, XE-1AP, Master Tap, and serial transfers.
- SVP, Sega CD and 32X.
