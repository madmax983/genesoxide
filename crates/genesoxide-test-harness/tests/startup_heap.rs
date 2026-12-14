//! The device configuration fits an ESP32-S3 heap (ADR 0017).
//!
//! The S3 has about 320 KB of internal SRAM for the heap, and the core's
//! state must live there, not in PSRAM (ADR 0014). A core built with
//! `CoreOptions::device()`, running a ROM borrowed from flash
//! (`Command::LoadStaticRom`) and streaming scanlines, must peak under
//! [`DEVICE_HEAP_BUDGET`] bytes from construction through its first frames,
//! the core struct itself included. Before ADR 0017 this path peaked near
//! 800 KB: a 600 KB RGBA framebuffer allocated by `GenesisCore::new` and again
//! by every ROM load, a heap copy of the ROM, and a 32 KB SRAM buffer for carts
//! without SRAM.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use genesoxide_core::{Command, CoreOptions, GenesisCore, Scanline};
use genesoxide_test_harness::workloads::{Workload, scene_rom};

/// Peak heap bytes allowed for the device configuration (measured 162 KB on
/// the `scene` workload, of which 72 KB is the boxed `GenesisCore`).
const DEVICE_HEAP_BUDGET: usize = 192 * 1024;

/// Live and peak bytes of the thread that is measuring.
#[derive(Clone, Copy)]
struct Usage {
    live: usize,
    peak: usize,
}

thread_local! {
    static USAGE: Cell<Option<Usage>> = const { Cell::new(None) };
}

fn note(grow: usize, shrink: usize) {
    // `try_with`: the allocator can run while thread-locals are torn down.
    let _ = USAGE.try_with(|u| {
        if let Some(mut usage) = u.get() {
            usage.live = (usage.live + grow).saturating_sub(shrink);
            usage.peak = usage.peak.max(usage.live);
            u.set(Some(usage));
        }
    });
}

/// Tracks the measuring thread's heap use; other test threads allocate freely.
struct PeakTracker;

// SAFETY: forwards every call to `System` unchanged; only counts.
unsafe impl GlobalAlloc for PeakTracker {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size(), 0);
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note(0, layout.size());
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size, layout.size());
        // SAFETY: same contract as the caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: PeakTracker = PeakTracker;

/// Runs `f` and returns its result with the peak heap bytes it held.
fn measure<T>(f: impl FnOnce() -> T) -> (T, usize) {
    USAGE.with(|u| u.set(Some(Usage { live: 0, peak: 0 })));
    let out = f();
    let peak = USAGE.with(|u| u.replace(None)).map_or(0, |u| u.peak);
    (out, peak)
}

fn leak(rom: Vec<u8>) -> &'static [u8] {
    Box::leak(rom.into_boxed_slice())
}

/// Boots `rom` the way device firmware does and runs `frames` frames.
fn device_boot(rom: &'static [u8], frames: u32) -> Box<GenesisCore> {
    let mut core = Box::new(GenesisCore::with_options(CoreOptions::device()));
    core.execute(Command::LoadStaticRom(rom));
    let mut line_buffer = [0u16; 320];
    let mut sink = |line: &Scanline<'_>| line.write_rgb565(&mut line_buffer);
    for _ in 0..frames {
        core.step_frame_to(&mut sink);
    }
    core
}

#[test]
fn device_configuration_fits_the_heap_budget() {
    for workload in Workload::SYNTHETIC {
        let rom = leak(workload.rom().expect("synthetic ROM"));
        let (core, peak) = measure(|| device_boot(rom, 120));
        assert!(
            peak <= DEVICE_HEAP_BUDGET,
            "{}: device start-up peaked at {peak} bytes, budget {DEVICE_HEAP_BUDGET}",
            workload.name()
        );
        assert_eq!(core.framebuffer_rgba(), [0u8; 0]);
        assert!(core.rom_is_borrowed());
    }
}

#[test]
fn a_static_rom_load_does_not_copy_the_rom() {
    // A ROM bigger than everything else the load touches, so a copy shows.
    let mut rom = scene_rom();
    rom.resize(1 << 20, 0xFF);
    let rom = leak(rom);
    let mut core = Box::new(GenesisCore::with_options(CoreOptions::device()));
    let ((), peak) = measure(|| core.execute(Command::LoadStaticRom(rom)));
    assert!(
        peak < 64 * 1024,
        "loading a 1 MB static ROM held {peak} bytes"
    );
    let ((), owned_peak) = measure(|| core.execute(Command::LoadRom(rom.to_vec())));
    assert!(
        owned_peak >= rom.len(),
        "the owned path copies: {owned_peak}"
    );
}

#[test]
fn rom_loads_and_power_cycles_do_not_reallocate_the_framebuffer() {
    let rom = leak(scene_rom());
    let mut core = device_boot(rom, 1);
    let ((), peak) = measure(|| {
        core.execute(Command::LoadStaticRom(rom));
        core.execute(Command::PowerCycle);
        core.execute(Command::Reset);
    });
    assert!(peak < 64 * 1024, "reload + power cycle held {peak} bytes");
}

#[test]
fn the_tracker_sees_allocations() {
    let (v, peak) = measure(|| std::hint::black_box(vec![1u8; 4096]));
    drop(v);
    assert!(peak >= 4096);
}
