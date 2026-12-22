//! Integration tests for 68000 ⇄ Z80 bus arbitration timing: BUSACK latency,
//! lockstep Z80 execution, reset-line timing, cross-bus wait states and
//! snapshot persistence of in-flight arbitration state.

use super::*;

/// 68000 ROM with reset vectors pointing at `prog`, placed at 0x200.
fn rom_with_program(prog: &[u8]) -> Vec<u8> {
    let mut rom = vec![0u8; 0x400];
    rom[0..4].copy_from_slice(&0x00FF_0000u32.to_be_bytes()); // initial SSP
    rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes()); // initial PC
    rom[0x200..0x200 + prog.len()].copy_from_slice(prog);
    rom
}

/// Core with `prog` loaded and the Z80 out of reset, owning its bus, running
/// `z80_prog` from address 0.
fn core_with_running_z80(prog: &[u8], z80_prog: &[u8]) -> GenesisCore {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom_with_program(prog)));
    core.z80 = z80::Z80::new();
    core.z80_ram[..z80_prog.len()].copy_from_slice(z80_prog);
    core.z80_arbiter = Z80Arbiter::from_parts(false, false, 0, false);
    core
}

/// `JR $`: a Z80 that spins forever on its own bus.
const Z80_SPIN: &[u8] = &[0x18, 0xFE];
/// `BRA.S *`: an idle 68000.
const M68K_SPIN: &[u8] = &[0x60, 0xFE];

#[test]
fn busack_latency_is_visible_to_68k_reads() {
    let mut core = GenesisCore::new();
    core.z80_arbiter = Z80Arbiter::from_parts(false, false, 0, false);
    // The Z80 is two T-states into its current instruction when the 68000
    // requests the bus at tick 1_000.
    core.z80_tick = 1_030;
    {
        let mut bus = core_bus_with_master_tick(&mut core, 1_000);
        bus.write_word(0xA1_1100, 0x0100);
        assert_eq!(
            bus.read_word(0xA1_1100) & 0x0100,
            0x0100,
            "bus must still read as Z80-owned before BUSACK"
        );
        assert_eq!(bus.read_byte(0xA1_1100) & 0x01, 0x01);
    }
    let mut bus = core_bus_with_master_tick(&mut core, 1_030);
    assert_eq!(
        bus.read_word(0xA1_1100) & 0x0100,
        0,
        "granted once BUSACK asserts"
    );
    assert_eq!(bus.read_byte(0xA1_1100) & 0x01, 0);
}

#[test]
fn byte_write_to_busreq_uses_same_latency() {
    let mut core = GenesisCore::new();
    core.z80_arbiter = Z80Arbiter::from_parts(false, false, 0, false);
    core.z80_tick = 1_000 + 40 * MASTER_PER_Z80; // far past: latency is capped
    let mut bus = core_bus_with_master_tick(&mut core, 1_000);
    bus.write_byte(0xA1_1100, 0x01);
    assert_eq!(
        bus.z80_arbiter.busack_tick(),
        1_000 + z80_arbiter::BUSACK_MAX_LATENCY_TICKS
    );
}

#[test]
fn z80_reset_write_latches_release() {
    let mut core = GenesisCore::new();
    assert!(core.z80_in_reset());
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    bus.write_word(0xA1_1200, 0x0100);
    assert!(!bus.z80_arbiter.in_reset());
    assert!(bus.z80_arbiter.reset_release_pending());
    bus.write_byte(0xA1_1200, 0x00);
    assert!(bus.z80_arbiter.in_reset());
}

#[test]
fn z80_starves_while_68k_holds_bus() {
    // MOVE.W #$0100,($A11100).L ; BRA.S *
    let prog = [0x33, 0xFC, 0x01, 0x00, 0x00, 0xA1, 0x11, 0x00, 0x60, 0xFE];
    let mut core = core_with_running_z80(&prog, Z80_SPIN);
    core.execute(Command::StepFrame);
    let held = core.z80_cycles();
    assert!(
        held < 64,
        "Z80 must stop within one instruction of BUSACK, ran {held} T-states"
    );
    assert!(core.z80_bus_granted());
}

#[test]
fn z80_runs_full_speed_when_bus_free() {
    let mut core = core_with_running_z80(M68K_SPIN, Z80_SPIN);
    core.execute(Command::StepFrame);
    let ran = core.z80_cycles();
    // 262 lines × 228 T-states, ± one instruction of overshoot.
    let expected = 262 * 228;
    assert!(
        ran.abs_diff(expected) <= 16,
        "free-running Z80 should get a full frame of T-states, got {ran}"
    );
}

/// Regression for the old scanline-granular `z80_bus_released_this_scanline`
/// model, which handed the Z80 a full 228 T-states on any line in which the
/// bus was released even briefly. The Z80 must only get the time the bus was
/// actually free.
#[test]
fn brief_bus_releases_grant_proportional_z80_time() {
    let prog = [
        // loop: MOVE.W #$0100,($A11100).L     ; request bus      (20 cycles)
        0x33, 0xFC, 0x01, 0x00, 0x00, 0xA1, 0x11, 0x00,
        // MOVE.W #40,D1                         ; hold for ~40 DBFs
        0x32, 0x3C, 0x00, 0x28, //
        // dly: DBF D1,dly
        0x51, 0xC9, 0xFF, 0xFE, //
        // MOVE.W #$0000,($A11100).L             ; release briefly
        0x33, 0xFC, 0x00, 0x00, 0x00, 0xA1, 0x11, 0x00, //
        // BRA.S loop
        0x60, 0xE6,
    ];
    let mut core = core_with_running_z80(&prog, Z80_SPIN);
    core.execute(Command::StepFrame);
    let ran = core.z80_cycles();
    let full = 262 * 228;
    assert!(
        ran > 0,
        "Z80 must still get the release windows (no deadlock)"
    );
    assert!(
        ran < full / 4,
        "Z80 ran {ran} of {full} T-states although the 68000 held the bus >90% of the frame"
    );
}

/// With lockstep execution the Z80 starts the moment its reset is released,
/// so a 68000 handshake that releases reset, waits, then takes the bus and
/// reads Z80 RAM sees the Z80's work within the same scanline. The old model
/// only ran the Z80 after the 68000 finished the whole line.
#[test]
fn z80_reset_release_runs_z80_within_the_same_line() {
    let prog = [
        // MOVE.W #$0100,($A11200).L   ; release Z80 reset
        0x33, 0xFC, 0x01, 0x00, 0x00, 0xA1, 0x12, 0x00, //
        // MOVE.W #10,D1 ; dly: DBF D1,dly     ; ~110 cycles ≈ 51 Z80 T-states
        0x32, 0x3C, 0x00, 0x0A, 0x51, 0xC9, 0xFF, 0xFE, //
        // MOVE.W #$0100,($A11100).L   ; request bus
        0x33, 0xFC, 0x01, 0x00, 0x00, 0xA1, 0x11, 0x00, //
        // wait: BTST #0,($A11100).L ; BNE.S wait
        0x08, 0x39, 0x00, 0x00, 0x00, 0xA1, 0x11, 0x00, 0x66, 0xF6, //
        // MOVE.B ($A01000).L,($FF0000).L
        0x13, 0xF9, 0x00, 0xA0, 0x10, 0x00, 0x00, 0xFF, 0x00, 0x00, //
        // BRA.S *
        0x60, 0xFE,
    ];
    // LD A,$5A ; LD ($1000),A ; JR $
    let z80_prog = [0x3E, 0x5A, 0x32, 0x00, 0x10, 0x18, 0xFE];
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom_with_program(&prog)));
    core.z80_ram[..z80_prog.len()].copy_from_slice(&z80_prog);
    assert!(core.z80_in_reset());

    // Run a single scanline's worth of the frame loop's body.
    core.vdp.begin_scanline(0);
    let start = core.audio_master_tick;
    let base = core.cpu.cycles;
    core.run_line_until(0, (start, base), MASTER_TICKS_PER_LINE_H40);

    assert_eq!(
        core.work_ram[0], 0x5A,
        "68000 must observe the Z80's store made after reset release in the same line"
    );
}

#[test]
fn z80_banked_access_costs_both_cpus() {
    // LD A,($8000)  — banked window into 68000 space (13 T + penalty)
    let mut core = core_with_running_z80(M68K_SPIN, &[0x3A, 0x00, 0x80]);
    core.sync_z80_to(1, 0);
    assert_eq!(
        core.z80_tick,
        (13 + z80_arbiter::Z80_BANK_ACCESS_Z80_PENALTY) * MASTER_PER_Z80
    );
    assert_eq!(
        core.m68k_bus_stall,
        z80_arbiter::Z80_BANK_ACCESS_68K_PENALTY
    );

    // LD A,($0100)  — Z80 RAM: no arbitration penalty.
    let mut core = core_with_running_z80(M68K_SPIN, &[0x3A, 0x00, 0x01]);
    core.sync_z80_to(1, 0);
    assert_eq!(core.z80_tick, 13 * MASTER_PER_Z80);
    assert_eq!(core.m68k_bus_stall, 0);
}

#[test]
fn m68k_bus_stall_is_charged_to_the_68000() {
    // Z80 loops on banked reads; the 68000 must lose time to it. Compare the
    // 68000's instruction throughput (D0 increments) against an idle Z80.
    // loop: ADDQ.L #1,D0 ; BRA.S loop
    let prog = [0x52, 0x80, 0x60, 0xFC];
    // loop: LD A,($8000) ; JR loop
    let banked = [0x3A, 0x00, 0x80, 0x18, 0xFB];

    let mut contended = core_with_running_z80(&prog, &banked);
    contended.execute(Command::StepFrame);
    let mut free = core_with_running_z80(&prog, Z80_SPIN);
    free.execute(Command::StepFrame);

    let (c, f) = (contended.cpu.d[0], free.cpu.d[0]);
    assert!(
        c < f,
        "Z80 banked accesses must steal 68000 time: contended {c} vs free {f}"
    );
}

#[test]
fn m68k_z80_area_access_costs_a_wait_state() {
    fn cycles_for(prog: &[u8]) -> u64 {
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom_with_program(prog)));
        core.z80_arbiter = Z80Arbiter::from_parts(true, false, 0, false);
        let before = core.cpu.cycles;
        core.step_cpu_at(0, 0, 0);
        core.cpu.cycles - before
    }
    // MOVE.B ($A00000).L,D0 vs MOVE.B ($FF0000).L,D0
    let z80_area = cycles_for(&[0x10, 0x39, 0x00, 0xA0, 0x00, 0x00]);
    let work_ram = cycles_for(&[0x10, 0x39, 0x00, 0xFF, 0x00, 0x00]);
    assert_eq!(z80_area, work_ram + z80_arbiter::M68K_Z80_AREA_WAIT);
}

#[test]
fn snapshot_preserves_in_flight_arbitration() {
    let mut core = GenesisCore::new();
    let now = core.audio_master_tick;
    core.z80_arbiter = Z80Arbiter::from_parts(false, false, 0, false);
    core.z80_tick = now + 40;
    core.z80_arbiter.write_busreq(true, now, now + 40);
    core.m68k_bus_stall = 5;

    let snap = core.snapshot();
    assert_eq!(snap.z80_busack_remaining, 40);
    assert_eq!(snap.z80_tick_lead, 40);
    assert_eq!(snap.m68k_bus_stall, 5);

    let json = serde_json::to_string(&snap).expect("serialize");
    let back: GenesisCoreSnapshot = serde_json::from_str(&json).expect("deserialize");
    let mut restored = GenesisCore::new();
    restored.restore(&back);
    let base = restored.audio_master_tick;
    assert_eq!(restored.z80_tick, base + 40);
    assert!(!restored.z80_arbiter.bus_granted(base + 39));
    assert!(restored.z80_arbiter.bus_granted(base + 40));
    assert_eq!(restored.m68k_bus_stall, 5);
    assert_eq!(restored.snapshot(), snap);
}

#[test]
fn snapshot_without_arbitration_timing_fields_still_loads() {
    let core = GenesisCore::new();
    let mut value = serde_json::to_value(core.snapshot()).expect("serialize");
    let obj = value.as_object_mut().expect("snapshot is an object");
    for key in ["z80_busack_remaining", "z80_tick_lead", "m68k_bus_stall"] {
        obj.remove(key);
    }
    let snap: GenesisCoreSnapshot = serde_json::from_value(value).expect("old snapshot loads");
    assert_eq!(snap.z80_busack_remaining, 0);
    assert_eq!(snap.z80_tick_lead, 0);
}

#[test]
fn audio_timeline_reset_keeps_z80_position() {
    let mut core = core_with_running_z80(M68K_SPIN, Z80_SPIN);
    core.execute(Command::StepFrame);
    let lead = core.z80_tick - core.audio_master_tick;
    core.reset_audio_resampler_state();
    assert_eq!(core.audio_master_tick, 0);
    assert_eq!(core.z80_tick, lead);
    // And the Z80 keeps running normally on the restarted timeline.
    let before = core.z80_cycles();
    core.execute(Command::StepFrame);
    assert!(core.z80_cycles() - before > 262 * 228 - 32);
}
