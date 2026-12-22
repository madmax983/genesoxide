//! Boards that a ROM's header does not describe, recognised by checksum.
//!
//! Almost all are unlicensed games with a copy-protection chip: they read a few
//! addresses and refuse to run (or misbehave later) unless the expected values
//! come back. Entries are keyed by the checksum in the header and the one
//! computed over the ROM. The values are hardware facts, cross-checked with
//! Genesis Plus GX.

use super::info::RomInfo;

/// How an unlicensed board behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardKind {
    /// Sega's own bank and SRAM registers at `0xA130xx`, plus the bank select
    /// by address that 64 KB-bank multi-game carts use there.
    Standard,
    /// Super Street Fighter II: 512 KB banks, the first window fixed.
    Ssf2,
    /// Everdrive "extended SSF": 512 KB banks in all eight windows.
    ExtendedSsf,
    /// Registers with fixed values.
    Fixed,
    /// Fixed-value registers on D8-D15 instead of D0-D7.
    FixedHigh,
    /// Registers that hold what was written.
    Latch,
    /// Registers in the `0xA130xx` area that return half of what was written.
    HalfLatch,
    /// Two latches and one that returns the first with its bits rearranged,
    /// plus 32 KB ROM banks selected at `0x700000`.
    Scrambler,
    /// Latches, plus one 64 KB ROM bank selected at `0x600000`.
    LatchBank64,
    /// Tekken 3 Special's four-bit counter.
    Tekken,
    /// Realtec boards: a boot ROM until the game enables the main ROM.
    Realtec,
    /// Radica plug-and-play units: a read of `0xA130xx` selects 64 KB banks.
    Radica,
    /// Radica unit with 128 KB banks and SRAM in the upper half.
    RadicaSram,
    /// 1800-in-1: a read of `0xA130xx` selects 128 KB banks.
    Multi128,
    /// Golden Mega 250-in-1: a write to `0x080000` selects 256 KB banks.
    Multi256,
    /// SF-001 boards.
    Sf001,
    /// SF-002 boards.
    Sf002,
    /// SF-004 boards.
    Sf004,
    /// Canon - Legend of the New Gods.
    Canon,
}

/// One protection register: it answers where `address & mask == match_addr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Port {
    mask: u32,
    match_addr: u32,
    /// Value at power-on.
    pub initial: u8,
}

impl Port {
    const NONE: Self = Self {
        mask: 0,
        match_addr: 1, // `x & 0` is never 1
        initial: 0,
    };

    /// True if `addr` selects this register.
    #[must_use]
    pub const fn decodes(&self, addr: u32) -> bool {
        addr & self.mask == self.match_addr
    }
}

/// A recognised board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Board {
    /// Behaviour of the board.
    pub kind: BoardKind,
    /// Its protection registers, if it has any.
    pub ports: [Port; 4],
}

impl Board {
    /// A board without protection registers.
    #[must_use]
    pub const fn plain(kind: BoardKind) -> Self {
        Self {
            kind,
            ports: [Port::NONE; 4],
        }
    }

    /// Registers that each answer at exactly one address.
    const fn at(kind: BoardKind, regs: &[(u32, u8)]) -> Self {
        Self::masked(kind, 0xFF_FFFF, regs)
    }

    const fn masked(kind: BoardKind, mask: u32, regs: &[(u32, u8)]) -> Self {
        let mut ports = [Port::NONE; 4];
        let mut i = 0;
        while i < regs.len() {
            ports[i] = Port {
                mask,
                match_addr: regs[i].0,
                initial: regs[i].1,
            };
            i += 1;
        }
        Self { kind, ports }
    }

    /// The common protection chip: four fixed values at `0x400000..=0x400006`.
    const fn quad(values: [u8; 4]) -> Self {
        Self::at(
            BoardKind::Fixed,
            &[
                (0x40_0000, values[0]),
                (0x40_0002, values[1]),
                (0x40_0004, values[2]),
                (0x40_0006, values[3]),
            ],
        )
    }
}

const SCRAMBLER: Board = Board::masked(
    BoardKind::Scrambler,
    0xF0_0007,
    &[(0x60_0001, 0), (0x60_0003, 0), (0x60_0005, 0)],
);
/// Two read/write bytes, each also visible at its address plus 2.
const TWO_LATCHES: Board = Board::masked(
    BoardKind::Latch,
    0xFF_FFFD,
    &[(0x40_0000, 0), (0x40_0004, 0)],
);
/// Mahjong/poker games by Creaton and others.
const CREATON: Board = Board::at(BoardKind::Fixed, &[(0x40_0000, 0x90), (0x40_1000, 0xD3)]);
const HALF_LATCH: Board = Board::at(
    BoardKind::HalfLatch,
    &[(0xA1_3000, 0), (0xA1_3002, 1), (0xA1_303E, 0x1F)],
);

/// `(header checksum, computed checksum, board)`.
#[rustfmt::skip]
pub(super) const BOARDS: &[(u16, u16, Board)] = &[
    (0x0000, 0x06AB, Board::plain(BoardKind::Realtec)), // Funny World & Balloon Boy
    (0xFFFF, 0xF863, Board::plain(BoardKind::Realtec)), // Whac-a-Critter
    (0xFFFF, 0x44FB, Board::plain(BoardKind::Realtec)), // Earth Defense
    (0x0000, 0xC0CD, Board::plain(BoardKind::Realtec)), // Tom Clown
    (0x3296, 0x2370, Board::plain(BoardKind::Multi128)), // 1800-in-1
    (0xE43C, 0x886F, Board::plain(BoardKind::Multi256)), // Golden Mega 250-in-1
    (0x0000, 0x2326, Board::plain(BoardKind::Radica)), // Radica Volume 1 (other dump)
    (0x24F4, 0xFC84, Board::plain(BoardKind::Radica)), // Radica Volume 1
    (0xD951, 0x78D0, Board::plain(BoardKind::Radica)), // Radica Volume 2
    (0x0000, 0x1F25, Board::plain(BoardKind::Radica)), // Radica Super Sonic Gold
    (0x1ADD, 0xA838, Board::plain(BoardKind::Radica)), // Radica Street Fighter II
    (0x104F, 0x32E9, Board::plain(BoardKind::Radica)), // Radica Street Fighter II (PAL)
    (0x0000, 0x1F7F, Board::plain(BoardKind::RadicaSram)), // Radica Sensible Soccer Plus
    (0x9490, 0x8180, Board::masked(BoardKind::LatchBank64, 0xF0_000C,
        &[(0x40_0000, 0), (0x40_0004, 0), (0x40_0008, 0), (0x40_000C, 0)])), // Chinese Fighter III
    (0x4EB9, 0x5D8B, SCRAMBLER), // Top Fighter
    (0x00FF, 0x5D34, SCRAMBLER), // Soul Edge vs Samurai Spirits
    (0x0404, 0x1B40, SCRAMBLER), // Mulan
    (0x47F9, 0x17E5, SCRAMBLER), // Pocket Monsters II
    (0x0000, 0x507C, SCRAMBLER), // Lion King 3
    (0x0000, 0x7D6E, SCRAMBLER), // Super King Kong 99
    (0x0000, 0x16DC, SCRAMBLER), // Super Donkey Kong 99
    (0x0000, 0x6FF8, SCRAMBLER), // Gunfight 3-in-1
    (0x0000, 0x843C, Board::plain(BoardKind::Scrambler)), // Pokemon Stadium
    (0x0000, 0xC2F0, Board::plain(BoardKind::Tekken)), // Tekken 3 Special
    (0xFFFF, 0x1D9B, TWO_LATCHES), // Lion King 2
    (0x0000, 0x8EC8, TWO_LATCHES), // Squirrel King
    (0x2020, 0xED9C, TWO_LATCHES), // Tiny Toon Adventures 3
    (0x30B9, 0x1C2A, TWO_LATCHES), // Barver Battle Saga
    (0x6001, 0x0211, TWO_LATCHES), // Shui Hu Zhuan
    (0xFFFF, 0x5D98, TWO_LATCHES), // Feng Shen Ying Jie Chuan
    (0x3332, 0x872B, TWO_LATCHES), // Shui Hu: Feng Yun Zhuan
    (0x0000, 0x9C5E, Board::at(BoardKind::Fixed, &[(0x40_0046, 0xAB)])), // Tun Shi Tian Di III
    (0x0000, 0x2D5C, Board::at(BoardKind::FixedHigh, &[(0x40_0000, 0x90), (0x40_0002, 0xD3)])), // Chao Ji Mahjong Club
    (0x0000, 0x7037, CREATON), // Ma Jiang Qing Ren
    (0x0000, 0x3B95, CREATON), // Du Shen Zhi Meng Huan Poker
    (0x0000, 0x9DC4, CREATON), // Feng Kuang Tao Hua Yuan
    (0x0000, 0x4704, CREATON), // Zhan Qi - Chinese Battle Chess
    (0x0C44, 0xBA81, Board::at(BoardKind::FixedHigh, &[(0x40_0006, 0x00)])), // Jiu Ji Ma Jiang II
    (0xFB40, 0x4BED, Board::at(BoardKind::FixedHigh, &[(0x40_0002, 0xAA), (0x40_0006, 0xF0)])), // 16 Tiles Mahjong
    (0xFFFF, 0x0903, Board::at(BoardKind::FixedHigh, &[(0x40_0004, 0xC9)])), // 16 Tiles Mahjong II
    (0x0000, 0x1585, Board::at(BoardKind::FixedHigh,
        &[(0x40_0000, 0x55), (0x40_0002, 0x0F), (0x40_0004, 0xAA), (0x40_0006, 0xF0)])), // Thunderbolt II
    (0xFFFF, 0xD7B0, Board::quad([0x55, 0x0F, 0xAA, 0xF0])), // Chao Ji Poker
    (0x0000, 0x16CD, Board::at(BoardKind::Fixed, &[(0x40_0000, 0x55), (0x40_0002, 0x0F)])), // Super Bubble Bobble
    (0x0000, 0xED61, Board::quad([0x55, 0x0F, 0xAA, 0xF0])), // The Battle of Red Cliffs
    (0x0000, 0x1A28, Board::quad([0x55, 0x0F, 0xAA, 0xF0])), // Smart Mouse
    (0x0000, 0x71E1, Board::quad([0x55, 0x0F, 0xAA, 0xF0])), // Sichuan Style Mahjong
    (0x0000, 0x5843, Board::quad([0x55, 0x0F, 0xAA, 0xF0])), // Super Big 2
    (0x0000, 0x2288, Board::quad([0x55, 0x0F, 0xC9, 0x18])), // Power Rangers - The Fighting Edition
    (0x0080, 0x3DBA, Board::quad([0x55, 0x0F, 0xC9, 0x18])), // Super Magician
    (0xFFFF, 0xD472, Board::quad([0x63, 0x98, 0xC9, 0x18])), // Ya-Se Chuanshuo
    (0x0000, 0xF8D9, Board::quad([0x63, 0x98, 0xC9, 0x18])), // 777 Casino
    (0x0000, 0x19FF, Board::quad([0x63, 0x98, 0xC9, 0x18])), // Wu Kong Wai Zhuan
    (0x0000, 0x0C5B, Board::quad([0x63, 0x98, 0xC9, 0xF0])), // Soul Blade
    (0xFFFF, 0xD41D, Board::quad([0x63, 0x98, 0xC9, 0xF0])), // Shi San Zhang Ma Jiang
    (0xFFFF, 0x6FDD, Board::quad([0x63, 0x98, 0xC9, 0xF0])), // Rockman X3
    (0x0000, 0xD0A0, Board::masked(BoardKind::Fixed, 0xFC_0000, &[(0x48_0000, 0xAA), (0x4C_0000, 0xF0)])), // King of Fighters 98
    (0x6CCA, 0x2395, Board::at(BoardKind::Fixed, &[(0x50_0008, 0x50)])), // Rock Heaven
    (0x3547, 0xA3DA, Board::at(BoardKind::Fixed, &[(0x50_0008, 0x50), (0x50_0208, 0xA0)])), // Rock World
    (0x0000, 0x9D0E, Board::at(BoardKind::Fixed, &[(0xA1_3000, 0x0C), (0x40_0004, 0xC9), (0x40_0006, 0xF0)])), // Rockman X3 (bootleg)
    (0xC65A, 0xC65A, Board::at(BoardKind::Fixed, &[(0xA1_3000, 0x00)])), // Dragon Ball Final Bout
    (0x0000, 0x96B0, Board::at(BoardKind::Fixed, &[(0xA1_3000, 0x00)])), // Yang Warrior Family
    (0xFFFF, 0x0474, Board::at(BoardKind::Fixed, &[(0xA1_3000, 0x0A)])), // Super Mario 2 1998
    (0x2020, 0xB4EB, Board::at(BoardKind::Fixed, &[(0xA1_3000, 0x1C)])), // Super Mario World
    (0x0000, 0x021E, HALF_LATCH), // King of Fighters 99
    (0xD6FC, 0x1EB1, HALF_LATCH), // Pocket Monster
    (0xD6FC, 0x6319, Board::at(BoardKind::Fixed, &[(0xA1_3000, 0x14), (0xA1_3002, 0x01), (0xA1_303E, 0x1F)])), // Pocket Monster (bootleg)
    (0x7F7F, 0x2AAD, Board::at(BoardKind::Fixed, &[(0xA1_3000, 0x28), (0xA1_3002, 0x01), (0xA1_303E, 0x1F)])), // A Bug's Life
];

/// Recognises the board of a ROM.
#[must_use]
pub fn board_for(info: &RomInfo, rom: &[u8]) -> Board {
    if let Some((_, _, board)) = BOARDS
        .iter()
        .find(|(header, computed, _)| *header == info.checksum && *computed == info.computed)
    {
        return *board;
    }
    // Homebrew that names the Everdrive mapper but only uses Sega's registers.
    let sega_registers_only = ["DEMONS OF ASTEBORG", "ASTEBROS"]
        .iter()
        .any(|t| info.overseas.contains(t))
        || ["DAEMON CLAW", "Real Bout Fatal Fury Genesis Lite"]
            .iter()
            .any(|t| info.domestic.contains(t));
    let sf_board = |number| info.program_type == "SF" && info.product.contains(number);
    Board::plain(if sega_registers_only {
        BoardKind::Standard
    } else if info.console.contains("SEGA SSF") {
        BoardKind::ExtendedSsf
    } else if info.domestic.contains("SUPER STREET FIGHTER2") {
        BoardKind::Ssf2
    } else if sf_board("001") {
        BoardKind::Sf001
    } else if sf_board("002") {
        BoardKind::Sf002
    } else if sf_board("004") {
        BoardKind::Sf004
    } else if info.size == 0x40_0000 && rom.get(0x20_0150..0x20_0155) == Some(b"CANON") {
        BoardKind::Canon
    } else {
        BoardKind::Standard
    })
}
