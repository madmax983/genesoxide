//! The cartridge as both CPUs, the VDP and save states see it.

use super::*;

const BANK: usize = 0x8_0000;

/// A ROM of `banks` 512 KB banks, every byte of bank K equal to K.
fn marker_rom(banks: usize) -> Vec<u8> {
    (0..banks).flat_map(|b| vec![b as u8; BANK]).collect()
}

fn core_with(rom: Vec<u8>) -> GenesisCore {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom));
    core
}

#[test]
fn large_rom_banks_through_the_time_registers() {
    let mut core = core_with(marker_rom(10));
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    assert_eq!(bus.read_byte(0x08_0000), 1);
    assert_eq!(bus.read_word(0x38_0000), 0x0707);
    // Past 4 MB the ROM simply continues.
    assert_eq!(bus.read_word(0x48_0000), 0x0909);

    bus.write_byte(0xA1_30F3, 7);
    assert_eq!(bus.read_byte(0x08_0000), 7);
    assert_eq!(bus.read_word(0x0F_FFFE), 0x0707);
    assert_eq!(bus.read_byte(0x10_0000), 2, "other windows stay");
    // A word write carries the bank in its low byte.
    bus.write_word(0xA1_30F4, 0xFF09);
    assert_eq!(bus.read_byte(0x10_0000), 9);

    // The debug bus and the open-bus prefetch see the same banks.
    assert_eq!(core.read_byte(0x08_0000), 7);
    assert_eq!(core.read_word(0x10_0000), 0x0909);
}

#[test]
fn debug_bus_writes_reach_the_cartridge() {
    let mut core = core_with(marker_rom(10));
    core.write_byte_bus(0xA1_30F3, 5);
    core.write_word_bus(0xA1_30F4, 0x0006);
    assert_eq!(core.read_byte(0x08_0000), 5);
    assert_eq!(core.read_byte(0x10_0000), 6);
    let mut core = core_with(rom_with_sram(0xF8, 0x20_0001, 0x20_3FFF));
    core.write_byte_bus(0x20_0001, 0x12);
    core.write_word_bus(0x20_0002, 0xAB34);
    assert_eq!(&core.sram()[..2], &[0x12, 0x34]);
}

#[test]
fn retail_battery_header_maps_the_odd_lane() {
    // 0xF8 with an odd start is what almost every retail battery cart has.
    let mut core = core_with(rom_with_sram(0xF8, 0x20_0001, 0x20_3FFF));
    assert!(core.has_battery_sram());
    assert_eq!(core.sram().len(), 0x2000);
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    bus.write_byte(0x20_0001, 0x5A);
    bus.write_byte(0x20_0003, 0xA5);
    assert_eq!(bus.read_byte(0x20_0001), 0x5A);
    assert_eq!(bus.read_byte(0x20_0003), 0xA5);
    assert_eq!(&core.sram()[..2], &[0x5A, 0xA5]);
}

#[test]
fn z80_window_and_dma_read_the_selected_bank() {
    let mut core = core_with(marker_rom(10));
    core.write_byte_bus(0xA1_30F3, 8);
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    // The Z80 window reads through the same function as the 68000.
    assert_eq!(bus.read_byte(0x08_1234), 8);

    // DMA one word from 0x080000 to VRAM 0.
    for word in [0x8154u16, 0x8F02, 0x9301, 0x9400, 0x9500, 0x9600, 0x9704] {
        bus.write_word(0xC0_0004, word);
    }
    bus.write_word(0xC0_0004, 0x4000);
    bus.write_word(0xC0_0004, 0x0080);
    core.execute_vdp_dma(0);
    assert_eq!(&core.vdp.snapshot().vram[..2], &[8, 8]);
}

#[test]
fn unmapped_time_area_is_open_bus() {
    let mut core = core_with(marker_rom(1));
    core.cpu.pc = 0x100;
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    bus.work_ram[0x100] = 0x12;
    bus.work_ram[0x101] = 0x34;
    bus.prefetch_addr = 0xFF_0100;
    assert_eq!(bus.read_word(0xA1_3000), 0x1234);
    assert_eq!(bus.read_byte(0xA1_3001), 0x34);
    // Nothing past 4 MB on a small cartridge either.
    assert_eq!(bus.read_word(0x40_0000), 0x1234);
}

#[test]
fn banks_survive_a_snapshot() {
    let mut core = core_with(marker_rom(10));
    core.write_byte_bus(0xA1_30F3, 9);
    let snap = core.snapshot();
    let mut other = core_with(marker_rom(10));
    other.restore(&snap);
    assert_eq!(other.read_byte(0x08_0000), 9);
    assert_eq!(other.snapshot().mapper, snap.mapper);
}

#[test]
fn snapshots_from_before_the_page_table_restore_their_banks() {
    let mut core = core_with(marker_rom(10));
    let mut snap = core.snapshot();
    snap.mapper = Mapper::Ssf2 {
        banks: [0, 9, 2, 3, 4, 5, 6, 7],
    };
    core.restore(&snap);
    assert_eq!(core.read_byte(0x08_0000), 9);
    assert_eq!(core.read_byte(0x10_0000), 2);

    let mut json = serde_json::to_value(&snap).unwrap();
    json.as_object_mut().unwrap().remove("mapper");
    json.as_object_mut().unwrap().remove("io");
    let old: GenesisCoreSnapshot = serde_json::from_value(json).unwrap();
    assert_eq!(old.mapper, Mapper::Flat);
    core.restore(&old);
    assert_eq!(core.read_byte(0x08_0000), 1);
}

#[test]
fn power_cycle_restores_banks_and_soft_reset_keeps_them() {
    let mut core = core_with(marker_rom(10));
    core.write_byte_bus(0xA1_30F3, 9);
    core.execute(Command::Reset);
    assert_eq!(core.read_byte(0x08_0000), 9);
    core.execute(Command::PowerCycle);
    assert_eq!(core.read_byte(0x08_0000), 1);
}

#[test]
fn copier_dump_loads_like_the_plain_rom() {
    let mut plain = vec![0u8; 0x4000];
    for (i, byte) in plain.iter_mut().enumerate() {
        *byte = ((i * 7) >> 3) as u8;
    }
    plain[..8].copy_from_slice(&[0, 0xFF, 0xFF, 0xF0, 0, 0, 2, 0]);
    plain[0x100..0x110].copy_from_slice(b"SEGA GENESIS    ");
    // SMD: a 512-byte header, then odd bytes before even ones per 16 KB.
    let mut smd = vec![0u8; 0x200];
    smd[0] = 1;
    smd[8] = 0xAA;
    smd[9] = 0xBB;
    smd.extend(plain.iter().skip(1).step_by(2));
    smd.extend(plain.iter().step_by(2));
    let core = core_with(smd);
    assert_eq!(core.rom(), &plain[..]);
    assert_eq!(core.rom_crc(), core_with(plain).rom_crc());
}
