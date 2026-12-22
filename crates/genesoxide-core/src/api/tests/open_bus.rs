//! Integration tests for 68000 open-bus reads (parity audit F26): undriven
//! addresses return the word the 68000 last prefetched, not 0.

use super::*;

/// 68000 ROM with reset vectors pointing at `prog`, placed at 0x200.
fn rom_with_program(prog: &[u8]) -> Vec<u8> {
    let mut rom = vec![0u8; 0x400];
    rom[0..4].copy_from_slice(&0x00FF_0000u32.to_be_bytes()); // initial SSP
    rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes()); // initial PC
    rom[0x200..0x200 + prog.len()].copy_from_slice(prog);
    rom
}

/// Runs the first instruction of `prog` and returns D0.
fn d0_after_first_instruction(prog: &[u8]) -> u32 {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom_with_program(prog)));
    core.cpu.d[0] = 0xDEAD_BEEF;
    core.step_cpu_at(0, 0, 0);
    core.cpu.d[0]
}

/// `MOVE.<size> (abs).L,D0` followed by a marker instruction word.
fn load_abs_then(opcode: u16, addr: u32, next: u16) -> Vec<u8> {
    let mut prog = opcode.to_be_bytes().to_vec();
    prog.extend_from_slice(&addr.to_be_bytes());
    prog.extend_from_slice(&next.to_be_bytes());
    prog
}

const MOVE_W_ABS_D0: u16 = 0x3039;
const MOVE_B_ABS_D0: u16 = 0x1039;
/// Marker word after the load: `MOVEQ #$71,D7`, an arbitrary distinctive word.
const NEXT: u16 = 0x7E71;

#[test]
fn unmapped_word_read_returns_prefetched_word() {
    // 0x800000 is undriven on a bare console.
    let d0 = d0_after_first_instruction(&load_abs_then(MOVE_W_ABS_D0, 0x80_0000, NEXT));
    assert_eq!(d0, 0xDEAD_0000 | u32::from(NEXT));
}

#[test]
fn unmapped_byte_reads_pick_the_lane_by_address() {
    let even = d0_after_first_instruction(&load_abs_then(MOVE_B_ABS_D0, 0x80_0000, NEXT));
    let odd = d0_after_first_instruction(&load_abs_then(MOVE_B_ABS_D0, 0x80_0001, NEXT));
    assert_eq!(even, 0xDEAD_BE7E);
    assert_eq!(odd, 0xDEAD_BE71);
}

#[test]
fn cartridge_extended_space_is_open_bus_without_a_device() {
    let d0 = d0_after_first_instruction(&load_abs_then(MOVE_W_ABS_D0, 0x40_0000, NEXT));
    assert_eq!(d0 & 0xFFFF, u32::from(NEXT));
}

#[test]
fn tmss_and_reset_registers_read_open_bus() {
    for addr in [0xA1_4000, 0xA1_1200] {
        let d0 = d0_after_first_instruction(&load_abs_then(MOVE_W_ABS_D0, addr, NEXT));
        assert_eq!(d0 & 0xFFFF, u32::from(NEXT), "read of {addr:#08X}");
    }
}

#[test]
fn busack_unused_bits_are_open_bus() {
    // At power-on the Z80 is in reset and the bus is not requested, so the
    // status bit reads 1 (Z80 owns the bus). Time Killers reads the other bits.
    let word = d0_after_first_instruction(&load_abs_then(MOVE_W_ABS_D0, 0xA1_1100, NEXT));
    assert_eq!(word & 0xFFFF, u32::from(NEXT | 0x0100));

    let even = d0_after_first_instruction(&load_abs_then(MOVE_B_ABS_D0, 0xA1_1100, NEXT));
    assert_eq!(even & 0xFF, 0x7F);

    let odd = d0_after_first_instruction(&load_abs_then(MOVE_B_ABS_D0, 0xA1_1101, NEXT));
    assert_eq!(odd & 0xFF, 0x71);
}

#[test]
fn busack_granted_clears_only_the_status_bit() {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom_with_program(&load_abs_then(
        MOVE_W_ABS_D0,
        0xA1_1100,
        0xFFFF,
    ))));
    // Bus requested and granted (the Z80 is in reset, so the grant is
    // immediate).
    core.z80_arbiter.write_busreq(true, 0, 0);
    core.step_cpu_at(0, 0, 0);
    assert_eq!(core.cpu.d[0] & 0xFFFF, 0xFEFF);
}

#[test]
fn open_bus_follows_code_running_from_work_ram() {
    // MOVE.W ($800000).L,D0 ; MOVEQ #$71,D7 placed in work RAM.
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom_with_program(&[0x60, 0xFE])));
    let prog = load_abs_then(MOVE_W_ABS_D0, 0x80_0000, NEXT);
    core.work_ram[0x100..0x100 + prog.len()].copy_from_slice(&prog);
    core.cpu.pc = 0x00FF_0100;
    core.step_cpu_at(0, 0, 0);
    assert_eq!(core.cpu.d[0] & 0xFFFF, u32::from(NEXT));
}

#[test]
fn mapped_reads_are_unchanged() {
    // Regression guard: a driven address still returns its device's value.
    // 0x000006 is the low word of the initial-PC vector.
    let d0 = d0_after_first_instruction(&load_abs_then(MOVE_W_ABS_D0, 0x00_0006, NEXT));
    assert_eq!(d0 & 0xFFFF, 0x0200);
    // Work RAM.
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom_with_program(&load_abs_then(
        MOVE_W_ABS_D0,
        0xFF_0010,
        NEXT,
    ))));
    core.work_ram[0x10] = 0x12;
    core.work_ram[0x11] = 0x34;
    core.step_cpu_at(0, 0, 0);
    assert_eq!(core.cpu.d[0] & 0xFFFF, 0x1234);
}

#[test]
fn z80_bank_window_reads_float_high() {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom_with_program(&[0x60, 0xFE])));
    core.z80_bank = 0x80_0000; // bank points at undriven 68000 space
    let mut bus = z80_bus_with_master_tick(&mut core, 0);
    assert_eq!(bus.read_byte(0x8000), 0xFF);
    assert_eq!(bus.read_byte(0x8001), 0xFF);
}

#[test]
fn work_ram_mirror_is_driven_not_open_bus() {
    // 0xE00010 mirrors 0xFF0010: a driven read, never open bus.
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom_with_program(&load_abs_then(
        MOVE_W_ABS_D0,
        0xE0_0010,
        NEXT,
    ))));
    core.work_ram[0x10] = 0xAB;
    core.work_ram[0x11] = 0xCD;
    core.step_cpu_at(0, 0, 0);
    assert_eq!(core.cpu.d[0] & 0xFFFF, 0xABCD);
}
