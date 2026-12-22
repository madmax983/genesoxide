//! What each CPU reaches over the other's bus and the VDP ports, checked
//! against Genesis Plus GX (ADR 0019).

use super::*;

/// VDP registers for a CRAM write at address 0 with auto-increment 2.
fn point_vdp_at_cram(vdp: &mut Vdp) {
    vdp.write_control(0x8F02, None);
    vdp.write_control(0xC000, None);
    vdp.write_control(0x0000, None);
}

#[test]
fn byte_reads_reach_the_vdp_status_and_hv_counter() {
    // Regression: `BTST #3,$C00005` and `MOVE.B $C00008,D0` read 0.
    let mut core = GenesisCore::new();
    core.vdp.begin_scanline(100);
    core.vdp.set_vblank(true);
    let tick = 1_000;
    let hv = core.vdp.read_hv_counter(tick);
    assert_ne!(hv & 0xFF, 0);
    let mut bus = core_bus_with_master_tick(&mut core, tick);
    assert_eq!(bus.read_byte(0xC0_0005) & 0x08, 0x08);
    assert_eq!(bus.read_byte(0xC0_0007) & 0x08, 0x08);
    assert_eq!(bus.read_byte(0xC0_0008), (hv >> 8) as u8);
    assert_eq!(bus.read_byte(0xC0_0009), hv as u8);
}

#[test]
fn byte_writes_reach_the_vdp_on_both_halves() {
    let mut core = GenesisCore::new();
    point_vdp_at_cram(&mut core.vdp);
    core_bus_with_master_tick(&mut core, 0).write_byte(0xC0_0001, 0x0E);
    assert_eq!(core.vdp.snapshot().cram[0], 0x0E0E);

    // The control port too: 0x8A8A sets register 0x0A to 0x8A.
    core_bus_with_master_tick(&mut core, 0).write_byte(0xC0_0004, 0x8A);
    assert_eq!(core.vdp.read_register(0x0A), 0x8A);
}

#[test]
fn vdp_ports_answer_at_their_mirrors() {
    let mut core = GenesisCore::new();
    core.vdp.set_vblank(true);
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    bus.write_word(0xD8_1204, 0x8A55);
    assert_eq!(bus.read_word(0xC8_0004) & 0x08, 0x08);
    assert_eq!(core.vdp.read_register(0x0A), 0x55);
}

#[test]
fn status_register_leaves_its_top_six_bits_floating() {
    let mut core = GenesisCore::new();
    core.work_ram[0..2].copy_from_slice(&[0xAB, 0xCD]);
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    bus.prefetch_addr = 0xFF_0000;
    assert_eq!(bus.read_word(0xC0_0004) & 0xFC00, 0xA800);
    assert_eq!(bus.read_byte(0xC0_0004) & 0xFC, 0xA8);
}

#[test]
fn m68k_needs_the_z80_bus_to_reach_z80_space() {
    for (busreq, reset) in [(false, false), (false, true), (true, true)] {
        let mut core = GenesisCore::new();
        core.z80_arbiter = Z80Arbiter::from_parts(busreq, reset, 0, false);
        core.z80_ram[0] = 0x11;
        core.work_ram[0..2].copy_from_slice(&[0xAB, 0xCD]);
        let mut bus = core_bus_with_master_tick(&mut core, 0);
        bus.prefetch_addr = 0xFF_0000;
        assert_eq!(bus.read_byte(0xA0_0000), 0xAB);
        assert_eq!(bus.read_word(0xA0_0000), 0xABCD);
        bus.write_byte(0xA0_0000, 0x22);
        bus.write_word(0xA0_0000, 0x3344);
        bus.write_byte(0xA0_6000, 1);
        assert_eq!(bus.arbitration_waits, 0);
        assert_eq!(core.z80_ram[0], 0x11);
        assert_eq!(core.z80_bank, 0);
    }
}

#[test]
fn z80_ram_is_open_as_soon_as_the_bus_is_requested() {
    // A game that does not poll BUSACK still gets its write through.
    let mut core = GenesisCore::new();
    core.z80_arbiter = Z80Arbiter::from_parts(false, false, 0, false);
    core.z80_tick = 1_060;
    let mut bus = core_bus_with_master_tick(&mut core, 1_000);
    bus.write_word(0xA1_1100, 0x0100);
    assert_eq!(bus.read_word(0xA1_1100) & 0x0100, 0x0100);
    bus.write_byte(0xA0_0000, 0x42);
    assert_eq!(core.z80_ram[0], 0x42);
}

#[test]
fn z80_ram_word_access_uses_the_even_byte() {
    let mut core = core_holding_z80_bus();
    core.z80_ram[0..2].copy_from_slice(&[0x11, 0x22]);
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    assert_eq!(bus.read_word(0xA0_0000), 0x1111);
    bus.write_word(0xA0_0000, 0x3344);
    assert_eq!(core.z80_ram[0..2], [0x33, 0x22]);
}

#[test]
fn m68k_ignores_a15_of_the_z80_window() {
    let mut core = core_holding_z80_bus();
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    bus.write_byte(0xA0_8010, 0x12);
    assert_eq!(bus.read_byte(0xA0_0010), 0x12);
    assert_eq!(core.z80_ram[0x10], 0x12);
}

#[test]
fn bus_control_registers_decode_only_even_bytes() {
    let mut core = GenesisCore::new();
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    bus.write_byte(0xA1_1101, 1);
    bus.write_byte(0xA1_1201, 1);
    assert!(!bus.z80_arbiter.bus_requested());
    assert!(bus.z80_arbiter.in_reset());
    // A1-A7 are not decoded.
    bus.write_byte(0xA1_1180, 1);
    bus.write_word(0xA1_1240, 0x0100);
    assert!(bus.z80_arbiter.bus_requested());
    assert!(!bus.z80_arbiter.in_reset());
}

#[test]
fn z80_reaches_the_vdp_ports() {
    let mut core = GenesisCore::new();
    core.vdp.set_vblank(true);
    for bank in [None, Some(0xC0_0000)] {
        point_vdp_at_cram(&mut core.vdp);
        let base = bank.map_or(0x7F00, |b| {
            core.z80_bank = b;
            0x8000
        });
        let mut bus = z80_bus_with_master_tick(&mut core, 0);
        assert_eq!(bus.read_byte(base + 5) & 0x08, 0x08);
        assert_eq!(bus.read_byte(base + 4) & 0xFC, 0xFC);
        bus.write_byte(base, 0x04);
        // The even PSG address reaches nothing, the odd one the PSG.
        bus.write_byte(base + 0x10, 0x9F);
        assert_eq!(bus.psg_timed_write_trace.len(), 0);
        bus.write_byte(base + 0x11, 0x9F);
        assert_eq!(bus.psg_timed_write_trace.len(), 1);
        assert_eq!(bus.arbitration_waits, 5);
        core.psg_timed_write_trace.clear();
        assert_eq!(core.vdp.snapshot().cram[0], 0x0404);
        core.vdp.power_cycle();
        core.vdp.set_vblank(true);
    }
}

#[test]
fn z80_bank_window_cannot_loop_back_into_z80_space() {
    let mut core = core_holding_z80_bus();
    core.z80_ram[0] = 0x11;
    core.z80_bank = 0xA0_0000;
    let mut bus = z80_bus_with_master_tick(&mut core, 0);
    assert_eq!(bus.read_byte(0x8000), 0xFF);
    bus.write_byte(0x8000, 0x22);
    assert_eq!(core.z80_ram[0], 0x11);
}

#[test]
fn z80_bank_access_waits_for_dma() {
    // LD A,($8000) while a DMA holds the 68000 bus until tick 9_000.
    let z80 = [0x3A, 0x00, 0x80];
    let mut core = GenesisCore::new();
    core.z80_ram[..3].copy_from_slice(&z80);
    core.z80_arbiter = Z80Arbiter::from_parts(false, false, 0, false);
    core.bus_dma_end_tick = 9_000;
    core.sync_z80_to(1, 0);
    let own = (13 + z80_arbiter::Z80_BANK_ACCESS_Z80_PENALTY) * MASTER_PER_Z80;
    assert_eq!(core.z80_tick, 9_000 + own);
    // Its own RAM needs no wait.
    core.z80_ram[2] = 0x00;
    core.z80.pc = 0;
    core.bus_dma_end_tick = 90_000;
    let before = core.z80_tick;
    core.sync_z80_to(before + 1, 0);
    assert_eq!(core.z80_tick, before + 13 * MASTER_PER_Z80);
}

#[test]
fn tas_does_not_write_memory_back() {
    // Gargoyles and Ex-Mutants: TAS ($FF0000).L sets the flags only.
    let mut rom = vec![0u8; 0x400];
    rom[0..4].copy_from_slice(&0x00FF_8000u32.to_be_bytes());
    rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
    rom[0x200..0x208].copy_from_slice(&[0x4A, 0xF9, 0x00, 0xFF, 0x00, 0x00, 0x4A, 0xC0]);
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom));
    core.step_cpu_at(0, 0);
    assert_eq!(core.work_ram[0], 0);
    assert!(core.cpu.sr.flag(crate::cpu::StatusRegister::Z));
    // TAS D0 is not a bus cycle and still sets bit 7.
    core.step_cpu_at(0, 0);
    assert_eq!(core.cpu.d[0], 0x80);
}

#[test]
fn soft_reset_stops_the_z80_and_releases_its_bus() {
    let mut core = core_holding_z80_bus();
    core.z80_bank = 0xFF_0000;
    core.z80.pc = 0x1234;
    core.z80_ram[7] = 0x77;
    core.execute(Command::Reset);
    assert!(core.z80_in_reset());
    assert!(!core.z80_arbiter.bus_requested());
    assert_eq!((core.z80.pc, core.z80_bank), (0, 0));
    assert_eq!(core.z80_ram[7], 0x77, "RAM survives the reset button");
}
