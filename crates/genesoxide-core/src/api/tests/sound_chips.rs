//! The YM2612 and PSG as the CPUs reach them and as the audio renderer replays
//! them, checked against Genesis Plus GX (ADR 0022).

use super::*;
use crate::ym2612_timer::SAMPLE_TICKS;

/// A core whose 68000 holds the Z80's bus, so it can reach the YM2612.
fn core_with_z80_bus() -> GenesisCore {
    let mut core = GenesisCore::new();
    core.z80_arbiter = Z80Arbiter::from_parts(true, false, 0, false);
    core
}

/// Writes a YM2612 register from the 68000 at `tick`.
fn write_ym(core: &mut GenesisCore, tick: u64, addr: u8, val: u8) {
    let mut bus = core_bus_with_master_tick(core, tick);
    bus.write_byte(0xA0_4000, addr);
    bus.write_byte(0xA0_4001, val);
}

/// Starts timer A with a period of one sample and its flag on.
fn start_timer_a(core: &mut GenesisCore) {
    for (addr, val) in [(0x24, 0xFF), (0x25, 0x03), (0x27, 0x05)] {
        write_ym(core, 0, addr, val);
    }
}

/// A sustained tone on channel 1.
const TONE: [(u8, u8); 7] = [
    (0xB0, 0x07),
    (0xB4, 0xC0),
    (0x30, 0x01),
    (0x50, 0x1F),
    (0xA4, 0x22),
    (0xA0, 0x8D),
    (0x28, 0x10),
];

/// A PSG square wave on channel 1, about 1.4 kHz.
const SQUARE: [u8; 3] = [0x8E, 0x05, 0x90];

/// Where [`program`] puts code that drives the Z80 /RESET line low.
const RESET_ROUTINE: u32 = 0x600;

/// `MOVE.B #val,(addr).L`
fn move_byte(addr: u32, val: u8) -> [u16; 4] {
    [0x13FC, u16::from(val), (addr >> 16) as u16, addr as u16]
}

/// `MOVE.W #val,(addr).L`
const fn move_word(addr: u32, val: u16) -> [u16; 4] {
    [0x33FC, val, (addr >> 16) as u16, addr as u16]
}

/// A core whose 68000 takes the Z80's bus, makes the given sound chip writes
/// and then loops forever.
fn program(ym: &[(u8, u8)], psg: &[u8]) -> GenesisCore {
    const LOOP: u16 = 0x60FE; // BRA.S *
    let mut code = [move_word(0xA1_1100, 0x0100), move_word(0xA1_1200, 0x0100)].concat();
    for &(addr, val) in ym {
        code.extend(move_byte(0xA0_4000, addr));
        code.extend(move_byte(0xA0_4001, val));
    }
    for &val in psg {
        code.extend(move_byte(0xC0_0011, val));
    }
    code.push(LOOP);
    let mut reset = move_word(0xA1_1200, 0x0000).to_vec();
    reset.push(LOOP);

    let mut rom = vec![0u8; 0x800];
    rom[0..4].copy_from_slice(&0x00FF_FE00u32.to_be_bytes());
    rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
    for (start, words) in [(0x200, code), (RESET_ROUTINE as usize, reset)] {
        for (at, word) in rom[start..].chunks_exact_mut(2).zip(words) {
            at.copy_from_slice(&word.to_be_bytes());
        }
    }
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom));
    core
}

/// Audio of the next `frames` frames.
fn frames_of_audio(core: &mut GenesisCore, frames: usize) -> Vec<f32> {
    core.audio_buffer.clear();
    let mut audio = Vec::new();
    for _ in 0..frames {
        core.execute(Command::StepFrame);
        audio.append(&mut core.audio_buffer);
    }
    audio
}

#[test]
fn both_cpus_see_the_timer_flags() {
    // Regression: the chip on the bus never clocked its timers, so sound
    // drivers that pace themselves by them read 0 forever.
    let mut core = core_with_z80_bus();
    start_timer_a(&mut core);
    let after = 4 * SAMPLE_TICKS;
    assert_eq!(
        core_bus_with_master_tick(&mut core, after).read_byte(0xA0_4000),
        0x01
    );
    assert_eq!(
        core_bus_with_master_tick(&mut core, after).read_word(0xA0_4000),
        0x0101
    );
    assert_eq!(
        z80_bus_with_master_tick(&mut core, after).read_byte(0x4000),
        0x01
    );
}

#[test]
fn status_is_busy_after_a_data_write_and_other_ports_read_zero() {
    let mut core = core_with_z80_bus();
    write_ym(&mut core, 5_000, 0x22, 0);
    let mut bus = z80_bus_with_master_tick(&mut core, 5_100);
    assert_eq!(bus.read_byte(0x4000), 0x80);
    for addr in [0x4001, 0x4002, 0x4003] {
        assert_eq!(bus.read_byte(addr), 0);
    }
    // The chip repeats every 4 bytes through 0x5FFF.
    assert_eq!(bus.read_byte(0x5FFC), 0x80);
    assert_eq!(
        z80_bus_with_master_tick(&mut core, 8_000).read_byte(0x4000),
        0
    );
}

#[test]
fn a_68000_word_write_delivers_only_its_high_byte() {
    let mut core = core_with_z80_bus();
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    bus.write_word(0xA0_4000, 0x2B80);
    assert_eq!(core.ym2612.latched_register(), (0, 0x2B));
    assert!(core.ym2612_timed_write_trace.is_empty(), "no data write");
}

#[test]
fn ym_writes_reach_the_chip_at_its_mirrors() {
    let mut core = core_with_z80_bus();
    let mut bus = z80_bus_with_master_tick(&mut core, 0);
    bus.write_byte(0x5FFE, 0xB0);
    bus.write_byte(0x4005, 0x07);
    let write = core.ym2612_timed_write_trace[0];
    assert_eq!((write.port, write.addr, write.value), (1, 0xB0, 0x07));
}

#[test]
fn a_z80_reset_edge_resets_the_ym2612() {
    let mut core = core_with_z80_bus();
    write_ym(&mut core, 0, 0x28, 0x10);
    let writes = core.ym2612_timed_write_trace.len();
    let resets = |core: &GenesisCore| {
        core.ym2612_timed_write_trace[writes..]
            .iter()
            .filter(|w| w.is_reset())
            .count()
    };
    core_bus_with_master_tick(&mut core, 100).write_word(0xA1_1200, 0x0000);
    assert_eq!(resets(&core), 1);
    core_bus_with_master_tick(&mut core, 110).write_word(0xA1_1200, 0x0000);
    assert_eq!(resets(&core), 1, "the line did not move");
    core_bus_with_master_tick(&mut core, 120).write_byte(0xA1_1200, 0x01);
    assert_eq!(resets(&core), 2);
    core_bus_with_master_tick(&mut core, 130).write_byte(0xA1_1201, 0x00);
    assert_eq!(resets(&core), 2, "an odd byte does not reach the line");
}

#[test]
fn a_z80_reset_silences_the_notes_being_played() {
    // Regression: notes held at a driver restart kept sounding.
    let mut core = program(&TONE, &[]);
    assert!(rms(&frames_of_audio(&mut core, 4)) > 0.01);
    core.cpu.pc = RESET_ROUTINE;
    frames_of_audio(&mut core, 12);
    let after = rms(&frames_of_audio(&mut core, 2));
    assert!(after < 1.0e-3, "rms {after}");
}

#[test]
fn the_reset_button_silences_the_ym2612() {
    let mut core = program(&TONE, &[]);
    frames_of_audio(&mut core, 4);
    core.execute(Command::Reset);
    core.cpu.pc = RESET_ROUTINE + 8; // idle instead of playing the tone again
    frames_of_audio(&mut core, 12);
    let after = rms(&frames_of_audio(&mut core, 2));
    assert!(after < 1.0e-3, "rms {after}");
}

#[test]
fn a_restored_snapshot_continues_the_notes_in_progress() {
    // Regression: the snapshot held the chip on the bus, which never makes
    // sound, so held notes restarted from silence.
    let mut core = program(&TONE, &SQUARE);
    frames_of_audio(&mut core, 5);
    let snapshot = core.snapshot();
    assert_eq!(snapshot.ym2612.next_sample(), {
        core.next_ym_tick - core.audio_master_tick
    });
    let mut restored = program(&[], &[]);
    restored.restore(&snapshot);
    let (mut a, mut b) = (core.audio_ym2612.clone(), restored.audio_ym2612.clone());
    let ours: Vec<_> = (0..500).map(|_| a.output_sample()).collect();
    let theirs: Vec<_> = (0..500).map(|_| b.output_sample()).collect();
    assert!(ours.iter().any(|&(l, _)| l.abs() > 0.01));
    assert_eq!(ours, theirs);
    let (mut a, mut b) = (core.audio_psg.clone(), restored.audio_psg.clone());
    for _ in 0..500 {
        a.clock_tick();
        b.clock_tick();
        assert!((a.sample() - b.sample()).abs() < f32::EPSILON);
    }
}

#[test]
fn a_stepped_polling_loop_sees_the_busy_flag_clear() {
    // `wait: tst.b $A04000 / bmi.s wait / bra.s *`, one instruction at a time.
    let mut rom = vec![0u8; 0x400];
    rom[0..4].copy_from_slice(&0x00FF_FE00u32.to_be_bytes());
    rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
    let code: [u16; 5] = [0x4A39, 0x00A0, 0x4000, 0x6BF8, 0x60FE];
    for (at, word) in rom[0x200..].chunks_exact_mut(2).zip(code) {
        at.copy_from_slice(&word.to_be_bytes());
    }
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom));
    core.z80_arbiter = Z80Arbiter::from_parts(true, false, 0, false);
    let tick = core.audio_master_tick;
    write_ym(&mut core, tick, 0x22, 0);
    core.execute(Command::StepCpu);
    core.execute(Command::StepCpu);
    assert_eq!(core.cpu.pc, 0x200, "busy: the loop repeats");
    for _ in 0..40 {
        core.execute(Command::StepCpu);
    }
    assert_eq!(core.cpu.pc, 0x208);
}

#[test]
fn the_output_has_no_dc() {
    // A PSG channel is unipolar: on its own it would shift the output.
    let mut core = program(&[], &SQUARE);
    frames_of_audio(&mut core, 20);
    let audio = frames_of_audio(&mut core, 10);
    let mean = audio.iter().sum::<f32>() / audio.len() as f32;
    assert!(rms(&audio) > 0.01);
    assert!(mean.abs() < 0.01 * rms(&audio), "mean {mean}");
}
