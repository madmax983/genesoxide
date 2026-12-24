//! When the 68000 takes the VDP's interrupts, checked against Genesis Plus GX
//! (ADR 0019).

use super::*;

/// Work-RAM address where the V-int handler counts, and where the H-int does.
const VINT_COUNT: usize = 0;
const HINT_COUNT: usize = 2;

/// A ROM running `prog` at 0x200, whose level 6 and level 4 handlers count
/// themselves in work RAM.
fn counting_rom(prog: &[u8]) -> Vec<u8> {
    let mut rom = vec![0u8; 0x400];
    rom[0..4].copy_from_slice(&0x00FF_8000u32.to_be_bytes());
    rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
    rom[0x78..0x7C].copy_from_slice(&0x0000_0300u32.to_be_bytes());
    rom[0x70..0x74].copy_from_slice(&0x0000_0310u32.to_be_bytes());
    // ADDQ.W #1,($FF0000).L ; RTE  and the same at $FF0002.
    rom[0x300..0x308].copy_from_slice(&[0x52, 0x79, 0x00, 0xFF, 0x00, 0x00, 0x4E, 0x73]);
    rom[0x310..0x318].copy_from_slice(&[0x52, 0x79, 0x00, 0xFF, 0x00, 0x02, 0x4E, 0x73]);
    rom[0x200..0x200 + prog.len()].copy_from_slice(prog);
    rom
}

fn load(prog: &[u8]) -> GenesisCore {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(counting_rom(prog)));
    core
}

fn count(core: &GenesisCore, at: usize) -> u16 {
    u16::from_be_bytes([core.work_ram[at], core.work_ram[at + 1]])
}

fn set_reg(core: &mut GenesisCore, reg: u16, value: u16) {
    core.vdp.write_control(0x8000 | (reg << 8) | value, 0);
}

/// `BRA.S *`.
const SPIN: [u8; 2] = [0x60, 0xFE];

#[test]
fn vint_missed_while_disabled_is_taken_when_enabled() {
    let mut core = load(&SPIN);
    core.cpu.sr = crate::cpu::StatusRegister::new(0x2000);
    set_reg(&mut core, 0x0A, 0xFF);
    core.execute(Command::StepFrame);
    assert_eq!(count(&core, VINT_COUNT), 0);
    assert_ne!(core.vdp.status_bits(0) & 0x80, 0);

    // Enabled at the start of a frame: the old event is taken at once, and the
    // frame's own V-int later.
    set_reg(&mut core, 1, 0x20);
    core.execute(Command::StepFrame);
    assert_eq!(count(&core, VINT_COUNT), 2);
}

#[test]
fn hint_masked_by_the_cpu_waits_for_the_mask_to_drop() {
    let mut core = load(&SPIN);
    set_reg(&mut core, 0x0A, 200);
    set_reg(&mut core, 0, 0x10);
    core.vdp.clear_h_interrupt();
    core.cpu.sr = crate::cpu::StatusRegister::new(0x2700);
    core.execute(Command::StepFrame);
    core.execute(Command::StepFrame);
    assert_eq!(count(&core, HINT_COUNT), 0);
    core.cpu.sr = crate::cpu::StatusRegister::new(0x2000);
    let tick = core.audio_master_tick;
    let base = core.cpu.cycles;
    core.vdp.begin_scanline(0);
    core.run_line_until(0, (tick, base), MASTER_TICKS_PER_LINE_H40);
    assert_eq!(count(&core, HINT_COUNT), 1);
}

#[test]
fn enabling_write_lets_one_more_instruction_run() {
    // MOVE.W #$8120,($C00004).L ; ADDQ.W #1,D0 ; ADDQ.W #1,D1 ; BRA.S *
    let prog = [
        0x33, 0xFC, 0x81, 0x20, 0x00, 0xC0, 0x00, 0x04, 0x52, 0x40, 0x52, 0x41, 0x60, 0xFE,
    ];
    let mut core = load(&prog);
    core.cpu.sr = crate::cpu::StatusRegister::new(0x2000);
    core.vdp.set_vint_pending();
    core.step_cpu_at(0, 0, 0);
    assert!(core.irq_delay);
    assert_eq!(core.vdp.interrupt_level(), 6);
    let snap = core.snapshot();
    assert!(snap.irq_delay, "a save state keeps the delay");

    core.step_cpu_at(0, 0, 0);
    assert!(!core.irq_delay);
    assert!(core.take_interrupt(0, 0, 0));
    assert_eq!((core.cpu.d[0], core.cpu.d[1]), (1, 0));
    assert_eq!(core.cpu.pc, 0x300);
    assert!(!core.take_interrupt(0, 0, 0), "acknowledged");
}

#[test]
fn vint_comes_first_and_the_hint_follows() {
    let mut core = load(&SPIN);
    core.cpu.sr = crate::cpu::StatusRegister::new(0x2000);
    set_reg(&mut core, 0, 0x10);
    set_reg(&mut core, 1, 0x20);
    core.vdp.begin_scanline(0);
    core.vdp.clock_h_interrupt(0);
    core.vdp.set_vint_pending();
    assert!(core.take_interrupt(0, 0, 0));
    assert_eq!(core.cpu.pc, 0x300);
    assert!(
        !core.take_interrupt(0, 0, 0),
        "level 4 is masked by the V-int"
    );
    assert_eq!(core.vdp.interrupt_level(), 4);
}

#[test]
fn vblank_flag_is_visible_before_the_vint() {
    // loop: MOVE.W ($C00004).L,D0 ; BTST #3,D0 ; BEQ.S loop
    //       ADDQ.W #1,D7 ; BRA.S *
    let prog = [
        0x30, 0x39, 0x00, 0xC0, 0x00, 0x04, 0x08, 0x00, 0x00, 0x03, 0x67, 0xF4, 0x52, 0x47, 0x60,
        0xFE,
    ];
    let mut core = load(&prog);
    // The V-int handler records D7 instead: MOVE.W D7,($FF0004).L ; RTE
    let mut rom = counting_rom(&prog);
    rom[0x300..0x308].copy_from_slice(&[0x33, 0xC7, 0x00, 0xFF, 0x00, 0x04, 0x4E, 0x73]);
    core.execute(Command::LoadRom(rom));
    core.cpu.sr = crate::cpu::StatusRegister::new(0x2000);
    set_reg(&mut core, 1, 0x20);
    core.execute(Command::StepFrame);
    assert_eq!(
        count(&core, 4),
        1,
        "the poll loop saw V-blank before the handler ran"
    );
}

#[test]
fn hint_handler_changes_the_programmed_line_from_its_h_blank() {
    // The interrupt comes as the line's H-blank starts, before the beam draws
    // it, so a short handler still changes all of the programmed line.
    //
    // The handler turns the backdrop from colour 0 to colour 1:
    // MOVE.W #$8701,($C00004).L ; RTE
    let mut rom = counting_rom(&SPIN);
    rom[0x310..0x31A]
        .copy_from_slice(&[0x33, 0xFC, 0x87, 0x01, 0x00, 0xC0, 0x00, 0x04, 0x4E, 0x73]);
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom));
    core.cpu.sr = crate::cpu::StatusRegister::new(0x2700);
    set_reg(&mut core, 0x0A, 100);
    set_reg(&mut core, 0, 0x14);
    core.vdp.write_control(0xC002, 0);
    core.vdp.write_control(0x0000, 0);
    core.vdp.write_data(0x000E, 0);
    // Let one frame go by so the counter is armed, then drop its stale H-int.
    core.execute(Command::StepFrame);
    core.vdp.clear_h_interrupt();
    core.cpu.sr = crate::cpu::StatusRegister::new(0x2000);
    core.execute(Command::StepFrame);
    let width = core.framebuffer_dimensions().0 as usize;
    let red = |line: usize| core.framebuffer_rgba()[line * width * 4];
    let first = (0..224).find(|&l| red(l) != 0);
    assert_eq!(first, Some(100));
}

#[test]
fn stop_wakes_for_a_vint_and_resumes_after_it() {
    // STOP #$2000 ; ADDQ.W #1,D0 ; BRA.S *
    let mut core = load(&[0x4E, 0x72, 0x20, 0x00, 0x52, 0x40, 0x60, 0xFE]);
    set_reg(&mut core, 1, 0x20);
    core.execute(Command::StepFrame);
    assert_eq!(count(&core, VINT_COUNT), 1);
    assert_eq!(core.cpu.d[0], 1);
}

#[test]
fn refresh_costs_two_cycles_in_every_126() {
    // NOPs only: 4 cycles each.
    let mut rom = vec![0u8; 0x2_0000];
    rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
    for word in rom[0x200..].as_chunks_mut::<2>().0 {
        word.copy_from_slice(&[0x4E, 0x71]);
    }
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom));
    for _ in 0..3_200 {
        core.step_cpu_at(0, 0, 0);
    }
    // One period is the 2-cycle delay and 31 NOPs.
    let refreshes = 3_200u64.div_ceil(31);
    assert_eq!(core.cpu.cycles, 3_200 * 4 + 2 * refreshes);
}
