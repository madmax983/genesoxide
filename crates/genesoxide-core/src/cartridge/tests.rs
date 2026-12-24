use super::database::Port;
use super::*;
use crate::io::Button;
use proptest::prelude::*;

/// Every byte of 64 KB page K equals K.
fn paged_rom(pages: usize) -> Vec<u8> {
    (0..pages).flat_map(|p| vec![p as u8; PAGE_SIZE]).collect()
}

/// A cartridge with `board` forced, as if the database had named it.
fn board(kind: BoardKind, pages: usize) -> Cartridge {
    cart_with(Board::plain(kind), pages)
}

fn cart_with(board: Board, pages: usize) -> Cartridge {
    let mut cart = Cartridge::new(Cow::Owned(paged_rom(pages))).0;
    cart.board = board;
    cart.sram = CartSram::empty();
    cart.power_on_sram = 0;
    cart.power_cycle();
    cart
}

/// The board the database gives a header checksum and computed checksum.
fn listed(header: u16, computed: u16) -> Board {
    let info = RomInfo {
        checksum: header,
        computed,
        ..RomInfo::new(&[])
    };
    database::board_for(&info, &[])
}

struct Slot {
    cart: Cartridge,
    io: Controllers,
}

impl Slot {
    fn new(cart: Cartridge) -> Self {
        Self {
            cart,
            io: Controllers::new(),
        }
    }

    fn rb(&self, addr: u32) -> Option<u8> {
        self.cart.read_byte(addr, &self.io)
    }

    fn rw(&self, addr: u32) -> Option<u16> {
        self.cart.read_word(addr, &self.io)
    }

    fn wb(&mut self, addr: u32, val: u8) {
        self.cart.write_byte(addr, val, &mut self.io);
    }

    fn ww(&mut self, addr: u32, val: u16) {
        self.cart.write_word(addr, val, &mut self.io);
    }

    /// The ROM page each of the first `n` address pages shows.
    fn pages(&self, n: u32) -> Vec<Option<u8>> {
        (0..n).map(|p| self.rb(p << 16)).collect()
    }
}

fn some(pages: impl IntoIterator<Item = u8>) -> Vec<Option<u8>> {
    pages.into_iter().map(Some).collect()
}

#[test]
fn an_empty_slot_floats() {
    let slot = Slot::new(Cartridge::empty());
    assert_eq!(slot.rb(0), None);
    assert_eq!(slot.rw(0x3F_FFFE), None);
    assert_eq!(slot.cart.peek_time(0xA1_3000), None);
}

#[test]
fn small_roms_repeat_through_four_megabytes() {
    let slot = Slot::new(board(BoardKind::Standard, 4));
    assert_eq!(slot.pages(64), some((0..64).map(|p| p & 3)));
    assert_eq!(slot.rb(0x40_0000), None);
    // Odd sizes are padded to the next power of two with erased bytes.
    let slot = Slot::new(board(BoardKind::Standard, 3));
    assert_eq!(slot.rb(0x03_0000), Some(0xFF));
    assert_eq!(slot.rb(0x04_0000), Some(0));
    assert_eq!(slot.rw(0x02_FFFE), Some(0x0202));
}

#[test]
fn standard_bank_registers_select_512k_windows() {
    let mut slot = Slot::new(board(BoardKind::Standard, 80));
    assert_eq!(slot.rb(0x4F_FFFF), Some(0x4F), "past 4 MB");
    assert_eq!(slot.rb(0x50_0000), Some(0xFF));
    slot.cart.write_time(0xA1_30F3, 9);
    assert_eq!(slot.pages(16)[8..], some(72..80));
    slot.cart.write_time(0xA1_30FF, 1);
    assert_eq!(slot.rb(0x38_0000), Some(8));
    // Banks survive reset: nothing on the board is wired to it.
    slot.cart.soft_reset();
    assert_eq!(slot.rb(0x08_0000), Some(72));
    slot.cart.power_cycle();
    assert_eq!(slot.rb(0x08_0000), Some(8));
}

#[test]
fn multi_game_boards_bank_by_address_until_reset() {
    let mut slot = Slot::new(board(BoardKind::Standard, 64));
    slot.cart.write_time(0xA1_3010, 0);
    assert_eq!(slot.pages(2), some([0x10, 0x11]));
    slot.cart.soft_reset();
    assert_eq!(slot.pages(2), some([0, 1]));
}

#[test]
fn ssf2_keeps_window_0_and_extended_ssf_does_not() {
    let mut ssf2 = Slot::new(board(BoardKind::Ssf2, 80));
    ssf2.cart.write_time(0xA1_30F1, 3);
    assert_eq!(ssf2.rb(0), Some(0));
    ssf2.cart.write_time(0xA1_30F3, 8);
    assert_eq!(ssf2.rb(0x08_0000), Some(64));

    let mut extended = Slot::new(board(BoardKind::ExtendedSsf, 80));
    extended.cart.write_time(0xA1_30F1, 3);
    assert_eq!(extended.rb(0), Some(24));
}

fn sram_rom(size_pages: usize, title: &[u8]) -> Vec<u8> {
    let mut rom = paged_rom(size_pages);
    rom[0x150..0x150 + title.len()].copy_from_slice(title);
    rom[0x1B0..0x1B4].copy_from_slice(&[b'R', b'A', 0xF8, 0x20]);
    rom[0x1B4..0x1B8].copy_from_slice(&0x20_0001u32.to_be_bytes());
    rom[0x1B8..0x1BC].copy_from_slice(&0x20_3FFFu32.to_be_bytes());
    rom
}

#[test]
fn sram_over_rom_is_banked_in_and_can_be_protected() {
    // 3 MB ROM and SRAM at 2 MB, as in Phantasy Star IV: hidden at first.
    let mut slot = Slot::new(Cartridge::new(Cow::Owned(sram_rom(48, b""))).0);
    slot.wb(0x20_0001, 0x55);
    assert_eq!(slot.rb(0x20_0001), Some(0x20), "writes to ROM are lost");
    slot.cart.write_time(0xA1_30F1, 1);
    assert_eq!(slot.rb(0x20_0001), Some(0xFF));
    slot.wb(0x20_0001, 0x55);
    slot.ww(0x20_0002, 0x1234);
    assert_eq!(slot.rw(0x20_0000), Some(0xFF55));
    assert_eq!(slot.rb(0x20_0003), Some(0x34));
    slot.cart.write_time(0xA1_30F1, 3);
    slot.wb(0x20_0001, 0xAA);
    assert_eq!(slot.rb(0x20_0001), Some(0x55), "write-protected");
    slot.cart.write_time(0xA1_30F1, 0);
    assert_eq!(slot.rb(0x20_0001), Some(0x20));
    // A power cycle keeps the battery-backed contents.
    slot.cart.power_cycle();
    slot.cart.write_time(0xA1_30F1, 1);
    assert_eq!(slot.rb(0x20_0001), Some(0x55));
}

#[test]
fn sram_beside_the_rom_is_mapped_from_power_on() {
    let slot = Slot::new(Cartridge::new(Cow::Owned(sram_rom(32, b""))).0);
    assert_eq!(slot.rb(0x20_0001), Some(0xFF));
    // Sonic 3 first looks for its mirrored ROM there.
    let slot = Slot::new(Cartridge::new(Cow::Owned(sram_rom(32, b"SONIC THE HEDGEHOG 3"))).0);
    assert_eq!(slot.rb(0x20_0001), Some(0));
}

#[test]
fn sram_above_four_megabytes_answers_there() {
    let mut rom = paged_rom(4);
    rom[0x18E..0x190].copy_from_slice(&0x3E07u16.to_be_bytes());
    rom[0x180..0x182].copy_from_slice(b"SF");
    rom[0x182..0x185].copy_from_slice(b"001");
    let mut slot = Slot::new(Cartridge::new(Cow::Owned(rom)).0);
    assert_eq!(slot.cart.board.kind, BoardKind::Sf001);
    slot.wb(0x40_0001, 0x77);
    assert_eq!(slot.rw(0x40_0000), Some(0xFF77));
}

#[test]
fn fixed_registers_answer_with_their_values() {
    // Rockman X3 bootleg family: four bytes at 0x400000.
    let mut slot = Slot::new(cart_with(listed(0xFFFF, 0x6FDD), 4));
    let quad = |slot: &Slot| [0, 2, 4, 6].map(|a| slot.rw(0x40_0000 + a));
    assert_eq!(quad(&slot), [0x63, 0x98, 0xC9, 0xF0].map(Some));
    slot.wb(0x40_0000, 1);
    assert_eq!(quad(&slot)[0], Some(0x63), "read-only");
    assert_eq!(slot.rw(0x40_0008), None);

    // The same idea on the upper data lines.
    let slot = Slot::new(cart_with(listed(0x0000, 0x2D5C), 4));
    assert_eq!(slot.rw(0x40_0002), Some(0xD300));

    // And in the /TIME area (Super Mario World).
    let slot = Slot::new(cart_with(listed(0x2020, 0xB4EB), 4));
    assert_eq!(slot.cart.peek_time(0xA1_3000), Some(0x1C));
    assert_eq!(slot.cart.peek_time(0xA1_3002), None);
}

#[test]
fn latches_hold_what_was_written() {
    let mut slot = Slot::new(cart_with(listed(0x0000, 0x8EC8), 4));
    slot.wb(0x40_0000, 0x5A);
    slot.wb(0x40_0006, 0xA5);
    assert_eq!(slot.rw(0x40_0002), Some(0x5A));
    assert_eq!(slot.rw(0x40_0004), Some(0xA5));

    // King of Fighters 99 answers with half of it.
    let mut slot = Slot::new(cart_with(listed(0x0000, 0x021E), 4));
    slot.cart.write_time(0xA1_3000, 0x42);
    assert_eq!(slot.cart.read_time(0xA1_3000), Some(0x21));
    assert_eq!(slot.cart.read_time(0xA1_303E), Some(0x0F));
}

#[test]
fn scrambler_rearranges_and_banks_32k() {
    let mut slot = Slot::new(cart_with(listed(0x0000, 0x507C), 32));
    for (mode, expected) in [(0, 0x46), (1, 0x51), (2, 0x3A), (3, 0xC5)] {
        slot.wb(0x60_0001, 0xA3);
        slot.wb(0x60_0003, mode);
        assert_eq!(slot.rb(0x60_0005), Some(expected), "mode {mode}");
    }
    slot.wb(0x70_0001, 6); // 32 KB bank 6 = page 3
    assert_eq!(slot.rb(0x00_0000), Some(3));
    slot.wb(0x70_0001, 0);
    assert_eq!(slot.pages(16), some(0..16));
}

#[test]
fn chinese_fighter_has_latches_and_a_64k_bank() {
    let mut slot = Slot::new(cart_with(listed(0x9490, 0x8180), 32));
    slot.wb(0x40_0004, 0x11);
    assert_eq!(slot.rb(0x40_0004), Some(0x11));
    slot.wb(0x60_0000, 5);
    assert_eq!(slot.pages(17)[15..], some([5, 16]));
    slot.wb(0x60_0000, 0);
    assert_eq!(slot.pages(16), some(0..16));
}

#[test]
fn tekken_counts_set_bits() {
    let mut slot = Slot::new(cart_with(listed(0x0000, 0xC2F0), 32));
    slot.wb(0x40_0001, 1);
    slot.wb(0x40_0005, 1);
    slot.wb(0x40_0007, 0);
    slot.wb(0x40_0009, 1);
    assert_eq!(slot.rb(0x40_0003), Some(0b101 - 1));
    slot.wb(0x40_0001, 0);
    assert_eq!(slot.rb(0x40_0003), Some(0xFF));
}

#[test]
fn realtec_boots_from_its_last_8k_then_unlocks_the_rom() {
    let mut rom = paged_rom(8);
    rom[BOOT_ROM..].fill(0xB0);
    let mut cart = Cartridge::new(Cow::Owned(rom)).0;
    cart.board = Board::plain(BoardKind::Realtec);
    cart.power_cycle();
    let mut slot = Slot::new(cart);
    assert_eq!(slot.rb(0x00_0000), Some(0xB0));
    assert_eq!(slot.rb(0x3F_FFFF), Some(0xB0));
    slot.wb(0x40_2000, 1);
    slot.wb(0x40_4000, 1);
    slot.wb(0x40_0000, 1);
    // Bank bit 1 is forced to one.
    assert_eq!(slot.pages(8), some([2, 3, 2, 3, 6, 7, 6, 7]));
    slot.wb(0x40_4000, 0);
    slot.wb(0x40_0000, 1);
    assert_eq!(slot.rb(0), Some(2), "only once");
    slot.cart.soft_reset();
    assert_eq!(slot.rb(0), Some(0xB0));
}

#[test]
fn radica_boards_bank_on_a_read() {
    let mut slot = Slot::new(board(BoardKind::Radica, 64));
    slot.cart.read_time(0xA1_3020);
    assert_eq!(slot.pages(2), some([0x10, 0x11]));
    // A look from a debugger must not switch anything.
    assert_eq!(slot.cart.peek_time(0xA1_3000), None);
    assert_eq!(slot.rb(0), Some(0x10));
    slot.cart.soft_reset();
    assert_eq!(slot.rb(0), Some(0x10));

    let mut cart = board(BoardKind::RadicaSram, 64);
    cart.sram
        .declare(0x20_0001, 0x20_3FFF, crate::rom::SramLayout::OddOnly);
    let mut slot = Slot::new(cart);
    slot.cart.read_time(0xA1_3006);
    assert_eq!(slot.rb(0), Some(2));
    assert_eq!(slot.rb(0x20_0001), Some(0xFF));
}

#[test]
fn multi_game_menus_select_their_games() {
    let mut slot = Slot::new(board(BoardKind::Multi128, 64));
    assert_eq!(slot.cart.read_time(0xA1_3004), Some(3));
    assert_eq!(slot.pages(2), some([8, 9]));

    let mut slot = Slot::new(board(BoardKind::Multi256, 64));
    slot.wb(0x08_0000, 0x41); // bank 0b101
    assert_eq!(slot.pages(4), some(20..24));
}

#[test]
fn sf001_swaps_its_first_banks_and_locks() {
    let mut cart = board(BoardKind::Sf001, 64);
    cart.sram
        .declare(0x3C_0001, 0x3C_FFFF, crate::rom::SramLayout::OddOnly);
    let mut slot = Slot::new(cart);
    slot.wb(0x0E01, 0x80);
    assert_eq!(slot.pages(5), some([0x38, 0x39, 0x3A, 0x3B, 4]));
    assert_eq!(slot.rb(0x3C_0001), Some(0xFF), "SRAM is in");
    slot.wb(0x0E01, 0x40);
    assert_eq!(slot.rb(0), None, "ROM off");
    slot.wb(0x0E01, 0x20);
    slot.wb(0x0E01, 0x80);
    assert_eq!(slot.rb(0), Some(0), "locked");
}

#[test]
fn sf002_mirrors_its_low_half() {
    let mut slot = Slot::new(board(BoardKind::Sf002, 64));
    slot.wb(0, 0x80);
    assert_eq!(slot.rb(0x20_0000), Some(0));
    assert_eq!(slot.rb(0x3C_0000), Some(0x3C));
    slot.wb(0, 0);
    assert_eq!(slot.rb(0x20_0000), Some(0x20));
}

#[test]
fn sf004_maps_its_menu_then_a_game() {
    let mut cart = board(BoardKind::Sf004, 32);
    cart.sram
        .declare(0x20_0001, 0x20_3FFF, crate::rom::SramLayout::OddOnly);
    let mut slot = Slot::new(cart);
    assert_eq!(slot.pages(5), some([0, 1, 2, 3, 0]));
    assert_eq!(slot.rb(0x20_0001), None);
    slot.wb(0x0D00, 0x80);
    assert_eq!(slot.rb(0x20_0001), Some(0xFF));
    slot.wb(0x0F00, 0x30); // first bank 3 = page 12
    slot.wb(0x0E00, 0xC0); // linear
    assert_eq!(slot.pages(20), some(12..32));
    assert_eq!(slot.rb(0x14_0000), None);
    assert_eq!(slot.cart.read_time(0xA1_3000), Some(0x30));
    slot.wb(0x0E00, 0x20); // ROM off and locked
    assert_eq!(slot.rb(0), None);
    slot.wb(0x0E00, 0x80);
    assert_eq!(slot.rb(0), None);
}

#[test]
fn canon_switches_to_its_second_half() {
    let mut rom = paged_rom(64);
    rom[0x20_0150..0x20_0155].copy_from_slice(b"CANON");
    let mut slot = Slot::new(Cartridge::new(Cow::Owned(rom)).0);
    assert_eq!(slot.cart.board.kind, BoardKind::Canon);
    assert_eq!(slot.rb(0), Some(0));
    slot.cart.write_time(0xA1_3003, 0);
    assert_eq!(slot.rb(0), Some(0x20));
    slot.wb(0x20_0000, 0x12);
    assert_eq!(slot.rb(0x20_0000), Some(0x12));
}

#[test]
fn quackshot_and_triple_play_have_their_own_layouts() {
    let mut rom = paged_rom(8);
    rom[0x182..0x18D].copy_from_slice(b"00004054-01");
    rom[0x18E..0x190].copy_from_slice(&0xA4B3u16.to_be_bytes());
    let slot = Slot::new(Cartridge::new(Cow::Owned(rom)).0);
    assert_eq!(
        [0x00, 0x04, 0x0C, 0x10, 0x14].map(|p| slot.rb(p << 16 | 0x8000)),
        [0, 0, 0, 4, 4].map(Some)
    );

    let mut rom = sram_rom(48, b"");
    rom[0x183..0x18B].copy_from_slice(b"T-172026");
    let mut slot = Slot::new(Cartridge::new(Cow::Owned(rom)).0);
    assert_eq!(slot.rb(0x30_0000), Some(0x20));
    slot.wb(0x2F_0001, 9);
    assert_eq!(slot.rb(0x20_0001), Some(9), "RAM repeats up to 3 MB");
}

#[test]
fn jcart_reads_its_pads_beside_the_eeprom() {
    // Micro Machines 2.
    let mut rom = paged_rom(16);
    rom[0x182..0x190].copy_from_slice(b" T-120096-50\0\0");
    let mut slot = Slot::new(Cartridge::new(Cow::Owned(rom)).0);
    assert!(slot.cart.has_jcart());
    assert!(slot.cart.eeprom.is_present());
    slot.io.set_button(2, true, Button::Up, true);
    slot.ww(0x38_FFFE, 1);
    let word = slot.rw(0x38_FFFE).unwrap();
    assert_eq!(word & 0x7F7F, 0x3F7E);
    slot.ww(0x38_FFFE, 0);
    assert_eq!(slot.rw(0x38_FFFE).unwrap() & 0x7F7F, 0x3332);
}

#[test]
fn board_detection_reads_the_header() {
    let kind = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut rom = paged_rom(4);
        edit(&mut rom);
        Cartridge::new(Cow::Owned(rom)).0.board.kind
    };
    assert_eq!(kind(&|_| {}), BoardKind::Standard);
    assert_eq!(
        kind(&|r| r[0x100..0x108].copy_from_slice(b"SEGA SSF")),
        BoardKind::ExtendedSsf
    );
    assert_eq!(
        kind(&|r| {
            r[0x100..0x108].copy_from_slice(b"SEGA SSF");
            r[0x150..0x162].copy_from_slice(b"DEMONS OF ASTEBORG");
        }),
        BoardKind::Standard
    );
    assert_eq!(
        kind(&|r| r[0x120..0x135].copy_from_slice(b"SUPER STREET FIGHTER2")),
        BoardKind::Ssf2
    );
    for (number, expected) in [(b"002", BoardKind::Sf002), (b"004", BoardKind::Sf004)] {
        assert_eq!(
            kind(&|r| {
                r[0x180..0x182].copy_from_slice(b"SF");
                r[0x182..0x185].copy_from_slice(number);
            }),
            expected
        );
    }
}

#[test]
fn no_two_listed_boards_share_a_key() {
    let mut keys: Vec<_> = database::BOARDS.iter().map(|b| (b.0, b.1)).collect();
    let count = keys.len();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), count);
}

#[test]
fn an_unused_port_decodes_nothing() {
    let none: [Port; 4] = Board::plain(BoardKind::Standard).ports;
    assert!(none.iter().all(|p| !p.decodes(0) && !p.decodes(0xFF_FFFF)));
}

#[test]
fn damaged_page_tables_read_as_erased_rom() {
    let mut slot = Slot::new(board(BoardKind::Standard, 4));
    slot.cart.restore(
        &Mapper::Paged {
            pages: vec![0x90, 200],
            sram_pages: u64::MAX,
            sram_protected: false,
            regs: [0; 4],
            bank: 255,
            locked: false,
        },
        &CartSram::empty(),
        &Eeprom::empty(),
    );
    assert_eq!(slot.rb(0), Some(0xFF));
    assert_eq!(slot.rb(0x01_0000), Some(0xFF));
    assert_eq!(slot.rb(0x02_0000), None);
}

const KINDS: [BoardKind; 19] = [
    BoardKind::Standard,
    BoardKind::Ssf2,
    BoardKind::ExtendedSsf,
    BoardKind::Fixed,
    BoardKind::FixedHigh,
    BoardKind::Latch,
    BoardKind::HalfLatch,
    BoardKind::Scrambler,
    BoardKind::LatchBank64,
    BoardKind::Tekken,
    BoardKind::Realtec,
    BoardKind::Radica,
    BoardKind::RadicaSram,
    BoardKind::Multi128,
    BoardKind::Multi256,
    BoardKind::Sf001,
    BoardKind::Sf002,
    BoardKind::Sf004,
    BoardKind::Canon,
];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// `rom_index`, `mirror_page` and `bank_page` against plain arithmetic.
    #[test]
    fn bank_arithmetic(bank: u8, addr: u32, page in 0usize..64, value: u8, shift in 0u32..9) {
        let pages = 1usize << shift;
        prop_assert_eq!(rom_index(bank, addr), usize::from(bank) * 0x1_0000 + addr as usize % 0x1_0000);
        prop_assert_eq!(usize::from(mirror_page(page, pages)), page % pages);
        prop_assert_eq!(
            usize::from(bank_page(page, value, pages)),
            (usize::from(value) * 8 + page % 8) % pages
        );
    }

    /// Any writes to any board: nothing panics, a word is its two bytes, and a
    /// restored save state shows the same memory.
    #[test]
    fn any_board_survives_any_traffic(
        kind in proptest::sample::select(&KINDS[..]),
        ops in proptest::collection::vec(
            (prop_oneof![0u32..0xA0_0000, 0x40_0000u32..0x40_0010, 0x0D00u32..0x1000,
                0x20_0000u32..0x20_4000], any::<u16>(), 0u8..4, any::<u8>()), 0..40),
        probe in proptest::collection::vec(0u32..0xA0_0000, 16),
    ) {
        let fresh = || {
            let mut cart = Cartridge::new(Cow::Owned(vec![0x5A; 0x2_0000])).0;
            cart.board = Board::plain(kind);
            cart.power_cycle();
            Slot::new(cart)
        };
        let mut slot = fresh();
        for (addr, val, op, time) in ops {
            match op {
                0 => slot.wb(addr, val as u8),
                1 => slot.ww(addr, val),
                2 => slot.cart.write_time(0xA1_3000 | u32::from(time), val as u8),
                _ => { slot.cart.read_time(0xA1_3000 | u32::from(time)); }
            }
        }
        let mut other = fresh();
        other.cart.restore(&slot.cart.mapper(), &slot.cart.sram, &slot.cart.eeprom);
        for addr in probe {
            prop_assert_eq!(slot.rb(addr), other.rb(addr));
            // A protection register drives the word's unused lane too.
            if slot.cart.read_port(addr & !1).is_none() {
                let word = slot.rw(addr).map(u16::to_be_bytes);
                prop_assert_eq!(word.map(|w| w[0]), slot.rb(addr & !1));
                prop_assert_eq!(word.map(|w| w[1]), slot.rb(addr | 1));
            }
        }
    }
}
