//! A steady-state frame allocates nothing on the heap.
//!
//! The ESP32-S3 port (ADR 0014) runs the core on a small `no_std` heap, and a
//! per-frame allocation is also wasted time on the desktop, so `StepFrame`
//! must not allocate once a workload is warmed up (rewind off, as on the
//! device). The profiler (`cargo xtask profile`, dhat) shows where any
//! regression comes from.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use genesoxide_core::{Command, Scanline};
use genesoxide_test_harness::workloads::Workload;

thread_local! {
    /// Allocations made by this thread while counting; `None` when not.
    static COUNT: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Counts the allocations of the thread that is counting; other test
/// threads allocate freely.
struct PerThreadCounter;

fn note_allocation() {
    // `try_with`: the allocator can run while thread-locals are torn down.
    let _ = COUNT.try_with(|c| c.set(c.get().map(|n| n + 1)));
}

// SAFETY: forwards every call to `System` unchanged; only counts.
unsafe impl GlobalAlloc for PerThreadCounter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_allocation();
        // SAFETY: same contract as the caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: PerThreadCounter = PerThreadCounter;

/// Heap allocations made by `frames` frames of `workload` after warm-up.
fn allocations(workload: &Workload, frames: u32) -> u64 {
    let mut core = workload.boot(60).expect("workload boots");
    COUNT.with(|c| c.set(Some(0)));
    for _ in 0..frames {
        core.execute(Command::StepFrame);
    }
    COUNT.with(|c| c.replace(None)).unwrap_or(0)
}

#[test]
fn steady_state_frames_do_not_allocate() {
    for workload in Workload::SYNTHETIC {
        assert_eq!(
            allocations(&workload, 120),
            0,
            "{} allocated during steady-state frames",
            workload.name()
        );
    }
}

/// The device configuration: no RGBA framebuffer, every row converted to
/// RGB565 into one fixed line buffer as it renders.
#[test]
fn scanline_frames_without_a_framebuffer_do_not_allocate() {
    for workload in Workload::SYNTHETIC {
        let mut core = workload.boot(60).expect("workload boots");
        core.execute(Command::SetRgbaFramebuffer(false));
        let mut line_buffer = [0u16; 320];
        let mut rows = 0u32;
        let mut sink = |line: &Scanline<'_>| {
            line.write_rgb565(&mut line_buffer);
            rows += 1;
        };
        COUNT.with(|c| c.set(Some(0)));
        for _ in 0..120 {
            core.step_frame_to(&mut sink);
        }
        let allocated = COUNT.with(|c| c.replace(None)).unwrap_or(0);
        assert_eq!(
            allocated,
            0,
            "{} allocated during scanline frames",
            workload.name()
        );
        assert_eq!(
            rows,
            120 * core.framebuffer_dimensions().1,
            "{}",
            workload.name()
        );
    }
}

#[test]
fn the_counter_sees_allocations() {
    COUNT.with(|c| c.set(Some(0)));
    let v = std::hint::black_box(vec![1u8; 64]);
    drop(v);
    assert_eq!(COUNT.with(|c| c.replace(None)), Some(1));
}
