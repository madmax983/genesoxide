//! Scanline output on the game-like `scene` workload: the rows a sink
//! receives rebuild the RGBA framebuffer exactly, their RGB565 form holds
//! the top bits of each channel, and dropping the framebuffer (the ESP32-S3
//! configuration, ADR 0016) leaves them unchanged.

use genesoxide_core::{Command, GenesisCore, Scanline};
use genesoxide_test_harness::workloads::Workload;

/// One frame as RGBA bytes and RGB565 words, rebuilt from the sink's rows.
fn frame(core: &mut GenesisCore) -> (Vec<u8>, Vec<u16>) {
    let (mut rgba, mut rgb565) = (Vec::new(), Vec::new());
    let mut next_y = 0;
    core.step_frame_to(&mut |line: &Scanline<'_>| {
        assert_eq!(line.y(), next_y, "rows arrive top to bottom");
        next_y += 1;
        let start = rgba.len();
        rgba.resize(start + line.width() * 4, 0);
        line.write_rgba(&mut rgba[start..]);
        let start = rgb565.len();
        rgb565.resize(start + line.width(), 0);
        line.write_rgb565(&mut rgb565[start..]);
    });
    (rgba, rgb565)
}

#[test]
fn scene_rows_rebuild_the_framebuffer() {
    let mut core = Workload::Scene.boot(30).expect("scene boots");
    for _ in 0..30 {
        let (rgba, rgb565) = frame(&mut core);
        assert_eq!(rgba, core.framebuffer_rgba());
        for (px, &v) in rgba.as_chunks::<4>().0.iter().zip(&rgb565) {
            let top = (u16::from(px[0] >> 3) << 11)
                | (u16::from(px[1] >> 2) << 5)
                | u16::from(px[2] >> 3);
            assert_eq!(v, top);
        }
    }
}

#[test]
fn scene_rows_do_not_depend_on_the_framebuffer() {
    let mut with_fb = Workload::Scene.boot(30).expect("scene boots");
    let mut without_fb = Workload::Scene.boot(30).expect("scene boots");
    without_fb.execute(Command::SetRgbaFramebuffer(false));
    for _ in 0..30 {
        assert_eq!(frame(&mut with_fb), frame(&mut without_fb));
        assert_eq!(without_fb.framebuffer_rgba(), [0u8; 0]);
    }
}
