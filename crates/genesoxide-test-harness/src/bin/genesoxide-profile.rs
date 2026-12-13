//! Runs one workload for a fixed number of frames, for profilers.
//!
//! `cargo xtask profile` runs this under callgrind (built with the
//! `profiling` cargo profile) and with the `dhat-heap` feature. Run it
//! directly for wall-clock frame times and heap allocations per frame:
//!
//! ```text
//! genesoxide-profile <blank|midline|scene|ROM> [--frames N] [--warmup N]
//! ```
//!
//! Only [`measured_frames`] is meant to be profiled: callgrind starts
//! collecting at its entry (`--toggle-collect`), and the dhat profiler is
//! created after the warm-up, so ROM building, loading and boot are left out.

use std::alloc::{GlobalAlloc, Layout, System};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use genesoxide_core::{Command, GenesisCore};
use genesoxide_test_harness::workloads::Workload;

/// Counts heap allocations (calls, not bytes) on top of the system allocator.
struct Counting;

static ALLOCS: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

// SAFETY: forwards every call to `System` unchanged; only counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        // SAFETY: same contract as the caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[cfg(not(feature = "dhat-heap"))]
#[global_allocator]
static ALLOC: Counting = Counting;

struct Args {
    workload: Workload,
    frames: u32,
    warmup: u32,
}

fn parse_args() -> Result<Args, String> {
    let mut workload = None;
    let mut frames = 120;
    let mut warmup = 60;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut number = |name: &str| -> Result<u32, String> {
            args.next()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| format!("{name} needs a number"))
        };
        match arg.as_str() {
            "--frames" => frames = number("--frames")?,
            "--warmup" => warmup = number("--warmup")?,
            "-h" | "--help" => return Err(String::new()),
            other => workload = Some(Workload::parse(other)),
        }
    }
    let workload = workload.ok_or("missing workload")?;
    Ok(Args {
        workload,
        frames,
        warmup,
    })
}

/// The profiled region: `frames` calls of `StepFrame`. Never inlined, so
/// callgrind's `--toggle-collect` can find it by name.
#[inline(never)]
fn measured_frames(core: &mut GenesisCore, frames: u32) {
    for _ in 0..frames {
        core.execute(Command::StepFrame);
    }
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(msg) => {
            eprintln!(
                "{msg}\nusage: genesoxide-profile <blank|midline|scene|ROM> [--frames N] [--warmup N]"
            );
            return ExitCode::FAILURE;
        }
    };
    let mut core = match args.workload.boot(args.warmup) {
        Ok(core) => core,
        Err(err) => {
            eprintln!("cannot load {}: {err}", args.workload.name());
            return ExitCode::FAILURE;
        }
    };

    #[cfg(feature = "dhat-heap")]
    let profiler = dhat::Profiler::builder()
        .file_name(
            std::env::var_os("DHAT_OUT")
                .map_or_else(|| "dhat-heap.json".into(), std::path::PathBuf::from),
        )
        .build();

    let allocs_before = ALLOCS.load(Ordering::Relaxed);
    let bytes_before = ALLOC_BYTES.load(Ordering::Relaxed);
    let start = Instant::now();
    measured_frames(&mut core, args.frames);
    let elapsed = start.elapsed();
    let allocs = ALLOCS.load(Ordering::Relaxed) - allocs_before;
    let bytes = ALLOC_BYTES.load(Ordering::Relaxed) - bytes_before;

    #[cfg(feature = "dhat-heap")]
    drop(profiler);

    let frames = f64::from(args.frames.max(1));
    println!(
        "{}: {} frames, {:.3} ms/frame",
        args.workload.name(),
        args.frames,
        elapsed.as_secs_f64() * 1000.0 / frames
    );
    if cfg!(not(feature = "dhat-heap")) {
        println!(
            "heap: {:.1} allocations/frame, {:.0} bytes/frame",
            allocs as f64 / frames,
            bytes as f64 / frames
        );
    }
    ExitCode::SUCCESS
}
