//! Device memory: a ROM borrowed from flash is never copied, and the RGBA
//! framebuffer and rewind stay off once a device configuration turns them
//! off (ADR 0017).

use super::*;
use crate::vdp_color::Scanline;

/// A small ROM whose program enables the display and keeps changing the
/// backdrop colour, so frames, CRAM and CPU state all move.
fn program_rom() -> Vec<u8> {
    const PROGRAM: &[u8] = &[
        0x46, 0xFC, 0x20, 0x00, // move #$2000,sr
        0x33, 0xFC, 0x81, 0x44, 0x00, 0xC0, 0x00, 0x04, // move.w #$8144,$C00004
        0x52, 0x40, // loop: addq.w #1,d0
        0x23, 0xFC, 0xC0, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00,
        0x04, // move.l #$C0000000,$C00004
        0x33, 0xC0, 0x00, 0xC0, 0x00, 0x00, // move.w d0,$C00000
        0x60, 0xEC, // bra.s loop
    ];
    let mut rom = vec![0u8; 0x400];
    rom[0..4].copy_from_slice(&0x00FF_0000u32.to_be_bytes());
    rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
    rom[0x100..0x104].copy_from_slice(b"SEGA");
    rom[0x200..0x200 + PROGRAM.len()].copy_from_slice(PROGRAM);
    rom
}

fn leak(rom: Vec<u8>) -> &'static [u8] {
    Box::leak(rom.into_boxed_slice())
}

/// Every row of one frame as RGB565 words.
fn frame_rgb565(core: &mut GenesisCore) -> Vec<u16> {
    let mut out = Vec::new();
    core.step_frame_to(&mut |line: &Scanline<'_>| {
        let mut row = vec![0; line.width()];
        line.write_rgb565(&mut row);
        out.extend_from_slice(&row);
    });
    out
}

#[test]
fn a_static_rom_is_borrowed_not_copied() {
    let rom = leak(program_rom());
    let mut core = GenesisCore::new();
    core.execute(Command::LoadStaticRom(rom));
    assert!(
        core.rom_is_borrowed(),
        "a static ROM must not be copied to the heap"
    );
    assert_eq!(core.rom().as_ptr(), rom.as_ptr());
    assert_eq!(core.rom().len(), rom.len());

    core.execute(Command::LoadRom(program_rom()));
    assert!(!core.rom_is_borrowed());
}

#[test]
fn a_static_rom_runs_exactly_like_an_owned_copy() {
    let owned_rom = program_rom();
    let mut owned = GenesisCore::new();
    owned.execute(Command::LoadRom(owned_rom.clone()));
    let mut borrowed = GenesisCore::new();
    borrowed.execute(Command::LoadStaticRom(leak(owned_rom)));

    assert_eq!(owned.rom_crc(), borrowed.rom_crc());
    assert_eq!(owned.rom_header(), borrowed.rom_header());
    for _ in 0..4 {
        assert_eq!(frame_rgb565(&mut owned), frame_rgb565(&mut borrowed));
    }
    assert_eq!(owned.framebuffer_rgba(), borrowed.framebuffer_rgba());
    assert_eq!(owned.snapshot(), borrowed.snapshot());
    // A state saved from one loads into the other: same game, same CRC.
    let state = owned.save_state().expect("saves");
    borrowed.load_state(&state).expect("loads");
}

#[test]
fn rgba_off_survives_rom_load_power_cycle_and_reset() {
    let mut core = GenesisCore::new();
    core.execute(Command::SetRgbaFramebuffer(false));
    core.execute(Command::LoadStaticRom(leak(program_rom())));
    assert_eq!(core.framebuffer_rgba(), [0u8; 0], "after LoadStaticRom");
    core.execute(Command::LoadRom(program_rom()));
    assert_eq!(core.framebuffer_rgba(), [0u8; 0], "after LoadRom");
    core.execute(Command::PowerCycle);
    assert_eq!(core.framebuffer_rgba(), [0u8; 0], "after PowerCycle");
    core.execute(Command::Reset);
    core.execute(Command::StepFrame);
    assert_eq!(core.framebuffer_rgba(), [0u8; 0], "after Reset");
}

#[test]
fn rgba_on_is_cleared_by_power_cycle_without_reallocating() {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(program_rom()));
    core.execute(Command::StepFrame);
    assert!(core.framebuffer_rgba().iter().any(|&b| b != 0));
    let before = core.framebuffer_rgba().as_ptr();
    core.execute(Command::PowerCycle);
    assert_eq!(core.framebuffer_rgba().as_ptr(), before, "reused buffer");
    assert!(core.framebuffer_rgba().iter().all(|&b| b == 0), "cleared");
}

#[test]
fn device_options_never_allocate_the_rgba_framebuffer() {
    let core = GenesisCore::with_options(CoreOptions::device());
    assert_eq!(core.framebuffer_rgba(), [0u8; 0]);
    assert!(!core.rewind_status().enabled);

    let desktop = GenesisCore::with_options(CoreOptions::desktop());
    assert_eq!(desktop.framebuffer_rgba().len(), FRAME_RGBA_BYTES);
    assert!(desktop.rewind_status().enabled);
}

#[test]
fn default_options_keep_rewind_only_with_std() {
    let options = CoreOptions::default();
    assert!(options.rgba_framebuffer);
    assert_eq!(options.rewind.enabled, cfg!(feature = "std"));
    assert_eq!(
        GenesisCore::new().rewind_status().enabled,
        cfg!(feature = "std")
    );
    assert_eq!(
        rewind::RewindConfig::default().enabled,
        cfg!(feature = "std")
    );
}

#[test]
fn device_core_matches_the_desktop_core_frame_for_frame() {
    let rom = program_rom();
    let mut desktop = GenesisCore::with_options(CoreOptions::desktop());
    desktop.execute(Command::LoadRom(rom.clone()));
    let mut device = GenesisCore::with_options(CoreOptions::device());
    device.execute(Command::LoadStaticRom(leak(rom)));
    for _ in 0..4 {
        assert_eq!(frame_rgb565(&mut desktop), frame_rgb565(&mut device));
    }
    assert_eq!(desktop.snapshot(), device.snapshot());
}

#[test]
fn header_less_sram_is_allocated_only_when_the_game_uses_it() {
    let mut core = GenesisCore::with_options(CoreOptions::device());
    core.execute(Command::LoadStaticRom(leak(program_rom())));
    assert!(
        core.sram().is_empty(),
        "no SRAM buffer before the game asks"
    );
    assert!(!core.sram_worth_saving());
    core.execute(Command::StepFrame);
    assert_eq!(core.sram(), [0u8; 0], "a game that never enables it");

    // Mapping it through 0xA130F1 shows erased RAM but needs no buffer yet.
    core.write_byte_bus(0x00A1_30F1, 1);
    assert_eq!(core.sram(), [0u8; 0]);
    assert_eq!(core.read_byte(0x20_0001), 0xFF);
}

#[test]
fn header_less_sram_is_allocated_by_a_first_write() {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(program_rom()));
    core.write_byte_bus(0x20_0010, 0x5A);
    assert_eq!(core.sram().len(), 0x2000);
    assert_eq!(core.read_byte(0x20_0010), 0x5A);
    assert!(core.sram_worth_saving());
}

#[test]
fn loading_a_save_file_allocates_header_less_sram() {
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(program_rom()));
    core.load_sram(&[1, 2, 3]);
    assert_eq!(core.sram(), [1, 2, 3]);
    core.write_byte_bus(0x20_0010, 0x5A);
    assert_eq!(&core.sram()[..4], &[1, 2, 3, 0xFF]);
    // An empty save file leaves a fresh cart unallocated.
    let mut fresh = GenesisCore::new();
    fresh.execute(Command::LoadRom(program_rom()));
    fresh.load_sram(&[]);
    assert_eq!(fresh.sram(), [0u8; 0]);
}
