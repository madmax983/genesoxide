//! Integration tests for scanline output: `GenesisCore::step_frame_to` hands
//! every rendered row to a sink, the rows match the RGBA framebuffer, and the
//! framebuffer can be dropped without changing them.

use super::*;
use crate::vdp_color::{self, Scanline};

/// 68000 program: enable the display, then keep rewriting the backdrop
/// colour (CRAM entry 0) so it changes many times per line (the mid-line
/// span path of the renderer). The interrupt mask is lowered first: writes
/// made with it at 4 or above count as blanking-time writes and apply to the
/// whole line.
const PROGRAM: &[u8] = &[
    0x46, 0xFC, 0x20, 0x00, // move #$2000,sr
    0x33, 0xFC, 0x81, 0x44, 0x00, 0xC0, 0x00, 0x04, // move.w #$8144,$C00004
    0x33, 0xFC, 0x87, 0x00, 0x00, 0xC0, 0x00, 0x04, // move.w #$8700,$C00004
    0x52, 0x40, // loop: addq.w #1,d0
    0x23, 0xFC, 0xC0, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x04, // move.l #$C0000000,$C00004
    0x33, 0xC0, 0x00, 0xC0, 0x00, 0x00, // move.w d0,$C00000
    0x60, 0xEC, // bra.s loop
];

fn core_running_program() -> GenesisCore {
    let mut rom = vec![0u8; 0x400];
    rom[0..4].copy_from_slice(&0x00FF_0000u32.to_be_bytes());
    rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
    rom[0x200..0x200 + PROGRAM.len()].copy_from_slice(PROGRAM);
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom));
    core
}

/// One frame's rows as `(y, rgba bytes, rgb565 words)`.
fn frame_rows(core: &mut GenesisCore) -> Vec<(u16, Vec<u8>, Vec<u16>)> {
    let mut rows = Vec::new();
    core.step_frame_to(&mut |line: &Scanline<'_>| {
        let mut rgba = vec![0; line.width() * 4];
        let mut rgb565 = vec![0; line.width()];
        line.write_rgba(&mut rgba);
        line.write_rgb565(&mut rgb565);
        rows.push((line.y(), rgba, rgb565));
    });
    rows
}

#[test]
fn rows_arrive_in_order_and_match_the_framebuffer() {
    let mut core = core_running_program();
    for _ in 0..3 {
        let rows = frame_rows(&mut core);
        let (w, h) = core.framebuffer_dimensions();
        assert_eq!(rows.len(), h as usize);
        let ys: Vec<u16> = rows.iter().map(|r| r.0).collect();
        assert_eq!(ys, (0..h as u16).collect::<Vec<_>>());
        assert!(rows.iter().all(|r| r.2.len() == w as usize));
        let joined: Vec<u8> = rows.iter().flat_map(|r| r.1.iter().copied()).collect();
        assert_eq!(joined, core.framebuffer_rgba());
    }
    // The backdrop changes across each line, so the test exercised mid-line
    // spans rather than one flat colour.
    let rows = frame_rows(&mut core);
    let distinct: std::collections::BTreeSet<u16> = rows[100].2.iter().copied().collect();
    assert!(distinct.len() > 1, "expected a mid-line colour change");
}

#[test]
fn rgb565_rows_hold_the_top_bits_of_the_rgba_rows() {
    let mut core = core_running_program();
    for (_, rgba, rgb565) in frame_rows(&mut core) {
        for (px, &v) in rgba.as_chunks::<4>().0.iter().zip(&rgb565) {
            let expected = (u16::from(px[0] >> 3) << 11)
                | (u16::from(px[1] >> 2) << 5)
                | u16::from(px[2] >> 3);
            assert_eq!(v, expected);
        }
    }
}

#[test]
fn dropping_the_framebuffer_keeps_the_scanlines() {
    let mut with_fb = core_running_program();
    let mut without_fb = core_running_program();
    without_fb.execute(Command::SetRgbaFramebuffer(false));
    assert!(!without_fb.vdp.rgba_output());
    for _ in 0..3 {
        let a = frame_rows(&mut with_fb);
        let b = frame_rows(&mut without_fb);
        assert_eq!(a, b);
        assert_eq!(without_fb.framebuffer_rgba(), [0u8; 0]);
        // Plain StepFrame works without a framebuffer too.
        without_fb.execute(Command::StepFrame);
        with_fb.execute(Command::StepFrame);
    }
    // Turning it back on: the next frame fills a full-size buffer again.
    without_fb.execute(Command::SetRgbaFramebuffer(true));
    without_fb.execute(Command::StepFrame);
    with_fb.execute(Command::StepFrame);
    assert_eq!(without_fb.framebuffer_rgba(), with_fb.framebuffer_rgba());
    // Repeating a setting changes nothing.
    let before = with_fb.framebuffer_rgba().to_vec();
    with_fb.execute(Command::SetRgbaFramebuffer(true));
    assert_eq!(with_fb.framebuffer_rgba(), before);
}

#[test]
fn display_off_rows_are_the_backdrop() {
    // No ROM program enables the display: every row is the backdrop (CRAM 0).
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(vec![0u8; 0x400]));
    let rows = frame_rows(&mut core);
    assert_eq!(rows.len(), 224);
    let black = vdp_color::rgb565(0);
    assert!(rows.iter().all(|r| r.2.iter().all(|&v| v == black)));
}

#[test]
fn a_paused_core_renders_no_rows() {
    let mut core = core_running_program();
    core.execute(Command::Pause);
    assert_eq!(frame_rows(&mut core).len(), 0);
    core.execute(Command::Resume);
    assert_eq!(frame_rows(&mut core).len(), 224);
}
