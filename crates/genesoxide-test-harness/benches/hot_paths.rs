//! Criterion benchmarks of the emulator's hot paths, on the same workloads
//! `cargo xtask profile` profiles (see `genesoxide_test_harness::workloads`).
//!
//! * `frame/<workload>`: one `StepFrame`, rewind off (the device setup).
//! * `vdp/render_frame`: the 224 active lines of the scene, rendered from a
//!   VDP restored from a scene snapshot (planes, 80 sprites, scrolling).
//! * `vdp/render_frame_rgb565`: the same lines with the RGBA framebuffer off,
//!   each row converted to RGB565 into one line buffer (the ESP32-S3 path).
//! * `vdp/render_frame_sparse`: the scene with three plane A cells in four
//!   set to the transparent tile 0, like a game's mostly empty foreground
//!   plane (the case the renderer's transparent-run skip is for).
//! * `ym2612/sample`: one YM2612 output sample with all six channels keyed.
//!
//! `cargo bench -p genesoxide-test-harness --bench hot_paths`.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use genesoxide_core::vdp::Vdp;
use genesoxide_core::ym2612::Ym2612;
use genesoxide_core::{Command, Scanline};
use genesoxide_test_harness::workloads::Workload;

fn frames(c: &mut Criterion) {
    let mut group = c.benchmark_group("frame");
    for workload in Workload::SYNTHETIC
        .into_iter()
        .chain(genesoxide_test_harness::workloads::env_roms())
    {
        let mut core = workload.boot(60).expect("workload boots");
        group.bench_function(workload.name(), |b| {
            b.iter(|| core.execute(Command::StepFrame));
        });
    }
    group.finish();
}

fn vdp_render(c: &mut Criterion) {
    let core = Workload::Scene.boot(60).expect("scene boots");
    let mut vdp = Vdp::new();
    vdp.restore(&core.vdp_snapshot());
    c.bench_function("vdp/render_frame", |b| {
        b.iter(|| {
            for line in 0..224 {
                vdp.begin_scanline(line);
                vdp.render_scanline(line);
            }
            black_box(vdp.framebuffer().len())
        });
    });
    let mut sparse = core.vdp_snapshot();
    // Plane A is 64x32 cells at 0xC000: keep every fourth cell row.
    for (cell, entry) in sparse.vram[0xC000..0xD000]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .enumerate()
    {
        if (cell / 64) % 4 != 0 {
            entry.fill(0);
        }
    }
    let mut sparse_vdp = Vdp::new();
    sparse_vdp.restore(&sparse);
    c.bench_function("vdp/render_frame_sparse", |b| {
        b.iter(|| {
            for line in 0..224 {
                sparse_vdp.begin_scanline(line);
                sparse_vdp.render_scanline(line);
            }
            black_box(sparse_vdp.framebuffer().len())
        });
    });
    vdp.set_rgba_output(false);
    let mut line_buffer = [0u16; 320];
    c.bench_function("vdp/render_frame_rgb565", |b| {
        b.iter(|| {
            for line in 0..224 {
                vdp.begin_scanline(line);
                vdp.render_scanline_to(line, &mut |row: &Scanline<'_>| {
                    row.write_rgb565(&mut line_buffer);
                });
            }
            black_box(line_buffer[0])
        });
    });
}

fn ym2612(c: &mut Criterion) {
    let mut ym = Ym2612::new();
    let mut write = |part: u8, reg: u8, value: u8| {
        ym.write_address(part * 2, reg);
        ym.write_data(part * 2, value);
    };
    for part in 0..2 {
        for ch in 0..3 {
            for op in 0..4 {
                let slot = ch + op * 4;
                for (base, value) in [(0x30, 0x71), (0x40, 0x20), (0x50, 0x1F), (0x80, 0x1F)] {
                    write(part, base + slot, value);
                }
            }
            write(part, 0xB0 + ch, 0x3F);
            write(part, 0xB4 + ch, 0xC0);
            write(part, 0xA4 + ch, 0x22);
            write(part, 0xA0 + ch, 0x69);
        }
    }
    for ch in [0, 1, 2, 4, 5, 6] {
        write(0, 0x28, 0xF0 | ch);
    }
    c.bench_function("ym2612/sample", |b| {
        b.iter(|| black_box(ym.output_sample()));
    });
}

criterion_group!(benches, frames, vdp_render, ym2612);
criterion_main!(benches);
