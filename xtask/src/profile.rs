//! `cargo xtask profile`: callgrind and dhat runs of the emulator core.
//!
//! Builds `genesoxide-profile` (genesoxide-test-harness) with the `profiling`
//! cargo profile (release + line tables), then for every workload:
//!
//! * runs it under `valgrind --tool=callgrind`, collecting only inside
//!   `measured_frames` (boot and warm-up are excluded), and writes
//!   `target/profile/<workload>.callgrind.out` plus the annotated function
//!   list `<workload>.callgrind.txt`;
//! * rebuilds with the `dhat-heap` feature and writes
//!   `target/profile/<workload>.dhat.json` (open it in DHAT's `dh_view.html`).
//!
//! `target/profile/summary.md` gets one row per workload: instructions per
//! frame (and cache misses with `--cache-sim`), heap allocations per frame,
//! and the top functions by self cost. Instruction counts are deterministic,
//! so before/after numbers are comparable across machines, unlike wall time.
//! See docs/adr/0015-profiling-and-zero-allocation-frames.md and the
//! numbers in docs/perf/2026-12-profile.md.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use smop::prelude::*;

use crate::plan::Cmd;

/// Where every profile output goes, relative to the repository root.
pub const OUT_DIR: &str = "target/profile";
/// The profiled binary, relative to the repository root.
const BINARY: &str = "target/profiling/genesoxide-profile";
/// Functions listed per workload in the summary.
const TOP_FUNCTIONS: usize = 15;

/// Which profilers to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Tool {
    /// Instructions (and optionally cache/branch simulation) per function.
    Callgrind,
    /// Heap allocations: count, bytes and call sites.
    Dhat,
    /// Both.
    All,
}

impl Tool {
    const fn callgrind(self) -> bool {
        matches!(self, Self::Callgrind | Self::All)
    }

    const fn dhat(self) -> bool {
        matches!(self, Self::Dhat | Self::All)
    }
}

/// Options shared by every workload of one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Workloads: `blank`, `midline`, `scene`, or ROM paths.
    pub workloads: Vec<String>,
    /// Frames profiled per workload.
    pub frames: u32,
    /// Frames run before profiling starts.
    pub warmup: u32,
    /// Profilers to run.
    pub tool: Tool,
    /// Simulate caches and branch prediction (slower, adds miss counts).
    pub cache_sim: bool,
}

/// The built-in workloads, plus the CI test ROMs when their variables point
/// at files.
pub fn default_workloads() -> Result<Vec<String>> {
    let mut workloads: Vec<String> = ["blank", "midline", "scene"].map(String::from).to_vec();
    for var in ["GENESOXIDE_BCD_VERIFIER_ROM", "GENESOXIDE_240P_ROM"] {
        if let Some(path) = env::var_opt::<String>(var)?
            && Path::new(&path).is_file()
        {
            workloads.push(path);
        }
    }
    Ok(workloads)
}

/// The build of `genesoxide-profile`, with or without the dhat allocator.
pub fn build(dhat: bool) -> Cmd {
    let cmd = Cmd::cargo([
        "build",
        "--profile",
        "profiling",
        "-p",
        "genesoxide-test-harness",
        "--bin",
        "genesoxide-profile",
    ]);
    if dhat {
        cmd.args(["--features", "dhat-heap"])
    } else {
        cmd
    }
}

/// The workload's file-name stem: a ROM's file stem, else the name itself.
pub fn stem(workload: &str) -> String {
    Path::new(workload)
        .file_stem()
        .map_or_else(|| workload.to_owned(), |s| s.to_string_lossy().into_owned())
}

/// The profiled program's own arguments.
fn program_args(workload: &str, opts: &Options) -> Vec<String> {
    vec![
        BINARY.to_owned(),
        workload.to_owned(),
        "--frames".to_owned(),
        opts.frames.to_string(),
        "--warmup".to_owned(),
        opts.warmup.to_string(),
    ]
}

/// `valgrind --tool=callgrind` over the measured frames only.
pub fn callgrind(workload: &str, opts: &Options) -> Cmd {
    let out = format!("{OUT_DIR}/{}.callgrind.out", stem(workload));
    let mut cmd = Cmd::new("valgrind").args([
        "--tool=callgrind".to_owned(),
        "--collect-atstart=no".to_owned(),
        "--toggle-collect=*measured_frames*".to_owned(),
        format!("--callgrind-out-file={out}"),
    ]);
    if opts.cache_sim {
        cmd = cmd.args(["--cache-sim=yes", "--branch-sim=yes"]);
    }
    cmd.args(program_args(workload, opts))
}

/// `callgrind_annotate` of one run: functions by self cost.
pub fn annotate(workload: &str) -> Cmd {
    Cmd::new("callgrind_annotate").args([
        "--threshold=99".to_owned(),
        format!("{OUT_DIR}/{}.callgrind.out", stem(workload)),
    ])
}

/// The dhat build of the profiled program, writing to `<stem>.dhat.json`.
pub fn dhat(workload: &str, opts: &Options) -> Cmd {
    let mut args = program_args(workload, opts);
    let program = args.remove(0);
    Cmd::new(program).args(args).env(
        "DHAT_OUT",
        format!("{OUT_DIR}/{}.dhat.json", stem(workload)),
    )
}

/// Totals parsed from `callgrind_annotate` output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Callgrind {
    /// Event names, in column order (`Ir`, then cache/branch events).
    pub events: Vec<String>,
    /// `PROGRAM TOTALS`, one per event.
    pub totals: Vec<u64>,
    /// Top functions: self `Ir` and the `file:function` label.
    pub functions: Vec<(u64, String)>,
}

fn parse_count(word: &str) -> Option<u64> {
    let digits: String = word.chars().filter(|c| *c != ',').collect();
    if digits.is_empty() {
        None
    } else if digits == "." {
        Some(0)
    } else {
        digits.parse().ok()
    }
}

/// Splits an annotate line into its leading counts and the rest. Counts may
/// be followed by `(12.34%)` columns, which are skipped.
fn split_counts(line: &str, columns: usize) -> (Vec<u64>, String) {
    let mut counts = Vec::new();
    let mut rest = line.trim_start();
    while counts.len() < columns {
        let end = rest.find(' ').unwrap_or(rest.len());
        let Some(value) = parse_count(&rest[..end]) else {
            break;
        };
        counts.push(value);
        rest = rest[end..].trim_start();
        if rest.starts_with('(')
            && let Some(close) = rest.find(')')
        {
            rest = rest[close + 1..].trim_start();
        }
    }
    (counts, rest.to_owned())
}

/// Parses `callgrind_annotate` text (default layout, one column per event).
pub fn parse_annotate(text: &str, top: usize) -> Result<Callgrind> {
    let events: Vec<String> = text
        .lines()
        .find_map(|l| l.strip_prefix("Events shown:"))
        .context("no `Events shown:` line in callgrind_annotate output")?
        .split_whitespace()
        .map(String::from)
        .collect();
    let mut result = Callgrind {
        events,
        ..Callgrind::default()
    };
    let mut in_functions = false;
    for line in text.lines() {
        if line.contains("PROGRAM TOTALS") {
            result.totals = split_counts(line, result.events.len()).0;
        } else if line.trim_end().ends_with("file:function") {
            in_functions = true;
        } else if in_functions && result.functions.len() < top {
            let (counts, label) = split_counts(line, result.events.len());
            if let Some(&ir) = counts.first()
                && !label.is_empty()
            {
                // Drop the `[binary path]` suffix.
                let label = label.split(" [").next().unwrap_or(&label).to_owned();
                result.functions.push((ir, label));
            }
        }
    }
    ensure!(
        !result.totals.is_empty(),
        "no PROGRAM TOTALS in callgrind_annotate output"
    );
    Ok(result)
}

/// Heap totals from a dhat JSON profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Heap {
    /// Allocations (blocks) during the measured frames.
    pub blocks: u64,
    /// Bytes allocated during the measured frames.
    pub bytes: u64,
}

/// Sums every program point's total blocks (`tbk`) and bytes (`tb`).
pub fn parse_dhat(json: &serde_json::Value) -> Result<Heap> {
    let points = json
        .get("pps")
        .and_then(serde_json::Value::as_array)
        .context("dhat JSON has no `pps` array")?;
    let field = |p: &serde_json::Value, key: &str| p.get(key).and_then(serde_json::Value::as_u64);
    Ok(points.iter().fold(Heap::default(), |acc, p| Heap {
        blocks: acc.blocks + field(p, "tbk").unwrap_or(0),
        bytes: acc.bytes + field(p, "tb").unwrap_or(0),
    }))
}

/// One workload's results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Workload stem.
    pub name: String,
    /// Frames measured.
    pub frames: u32,
    /// Callgrind results, if run.
    pub callgrind: Option<Callgrind>,
    /// Heap results, if run.
    pub heap: Option<Heap>,
}

fn per_frame(total: u64, frames: u32) -> u64 {
    total / u64::from(frames.max(1))
}

/// Renders `summary.md`.
pub fn summary(reports: &[Report]) -> String {
    let mut out = String::from("# Profile summary\n\nCounts are per emulated frame.\n\n");
    let events: Vec<String> = reports
        .iter()
        .find_map(|r| r.callgrind.as_ref())
        .map_or_default(|c| c.events.clone());
    out.push_str("| Workload |");
    for event in &events {
        let _ = write!(out, " {event} |");
    }
    out.push_str(" Heap allocs | Heap bytes |\n|---|");
    out.push_str(&"---:|".repeat(events.len() + 2));
    out.push('\n');
    for r in reports {
        let _ = write!(out, "| {} |", r.name);
        for i in 0..events.len() {
            match r.callgrind.as_ref().and_then(|c| c.totals.get(i)) {
                Some(&v) => {
                    let _ = write!(out, " {} |", per_frame(v, r.frames));
                }
                None => out.push_str(" - |"),
            }
        }
        match r.heap {
            Some(h) => {
                let _ = write!(
                    out,
                    " {} | {} |",
                    per_frame(h.blocks, r.frames),
                    per_frame(h.bytes, r.frames)
                );
            }
            None => out.push_str(" - | - |"),
        }
        out.push('\n');
    }
    for r in reports {
        let Some(cg) = &r.callgrind else { continue };
        let total = cg.totals.first().copied().unwrap_or(0).max(1);
        let _ = write!(
            out,
            "\n## {}: top functions by self instructions\n\n| Ir/frame | % | Function |\n|---:|---:|---|\n",
            r.name
        );
        for (ir, label) in &cg.functions {
            let _ = writeln!(
                out,
                "| {} | {:.1} | `{label}` |",
                per_frame(*ir, r.frames),
                *ir as f64 * 100.0 / total as f64
            );
        }
    }
    out
}

/// Runs the profiles and writes `target/profile/summary.md`.
pub fn run(opts: &Options, root: &Path) -> Result<()> {
    let workloads = if opts.workloads.is_empty() {
        default_workloads()?
    } else {
        opts.workloads.clone()
    };
    fs::create_dir_all(root.join(OUT_DIR))?;
    let mut reports: Vec<Report> = workloads
        .iter()
        .map(|w| Report {
            name: stem(w),
            frames: opts.frames,
            ..Report::default()
        })
        .collect();

    if opts.tool.callgrind() {
        for tool in ["valgrind", "callgrind_annotate"] {
            path::which(tool).with_context(|| {
                format!("`{tool}` not found: install valgrind (apt-get install valgrind)")
            })?;
        }
        build(false).run(root)?;
        for (workload, report) in workloads.iter().zip(&mut reports) {
            callgrind(workload, opts).run(root)?;
            let text = annotate(workload).builder(root).output()?;
            let txt: PathBuf = root.join(format!("{OUT_DIR}/{}.callgrind.txt", stem(workload)));
            fs::write_string(&txt, &text)?;
            report.callgrind = Some(parse_annotate(&text, TOP_FUNCTIONS)?);
        }
    }
    if opts.tool.dhat() {
        build(true).run(root)?;
        for (workload, report) in workloads.iter().zip(&mut reports) {
            dhat(workload, opts).run(root)?;
            let text =
                fs::read_string(root.join(format!("{OUT_DIR}/{}.dhat.json", stem(workload))))?;
            let json: serde_json::Value =
                serde_json::from_str(&text).context("dhat wrote invalid JSON")?;
            report.heap = Some(parse_dhat(&json)?);
        }
    }

    let text = summary(&reports);
    fs::write_string(root.join(format!("{OUT_DIR}/summary.md")), &text)?;
    println!("{text}");
    if let Some(path) = env::var_opt::<String>("GITHUB_STEP_SUMMARY")? {
        fs::append(path, &text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> Options {
        Options {
            workloads: vec![],
            frames: 30,
            warmup: 10,
            tool: Tool::All,
            cache_sim: false,
        }
    }

    const ANNOTATE: &str = "\
--------------------------------------------------------------------------------
Events recorded:  Ir
Events shown:     Ir
Event sort order: Ir
--------------------------------------------------------------------------------
Ir
--------------------------------------------------------------------------------
966,396,132 (100.0%)  PROGRAM TOTALS

--------------------------------------------------------------------------------
Ir                    file:function
--------------------------------------------------------------------------------
393,808,856 (40.75%)  crates/genesoxide-core/src/vdp.rs:<genesoxide_core::vdp::Vdp>::render_plane_pixel [/x/genesoxide-profile]
141,147,944 (14.61%)  crates/genesoxide-core/src/vdp.rs:<genesoxide_core::vdp::Vdp>::render_planes_span [/x/genesoxide-profile]
 52,233,666 ( 5.40%)  crates/genesoxide-core/src/ym2612.rs:<genesoxide_core::ym2612::Ym2612>::output_sample_raw_per_channel
";

    const ANNOTATE_CACHE: &str = "\
Events shown:     Ir I1mr ILmr
--------------------------------------------------------------------------------
1,000 (100.0%) 20 (100.0%) 3 (100.0%)  PROGRAM TOTALS
--------------------------------------------------------------------------------
Ir             I1mr        ILmr         file:function
--------------------------------------------------------------------------------
  600 (60.0%)   . (0.0%)    1 (33.3%)  a.rs:f
";

    #[test]
    fn callgrind_collects_only_the_measured_frames() {
        let cmd = callgrind("scene", &opts());
        assert_eq!(
            cmd.to_string(),
            "valgrind --tool=callgrind --collect-atstart=no --toggle-collect=*measured_frames* \
             --callgrind-out-file=target/profile/scene.callgrind.out \
             target/profiling/genesoxide-profile scene --frames 30 --warmup 10"
        );
        let cache = callgrind(
            "scene",
            &Options {
                cache_sim: true,
                ..opts()
            },
        );
        assert!(cache.args.contains(&"--cache-sim=yes".to_owned()));
        assert!(cache.args.contains(&"--branch-sim=yes".to_owned()));
    }

    #[test]
    fn rom_paths_profile_under_their_stem() {
        assert_eq!(stem("/roms/240pSuite.bin"), "240pSuite");
        assert_eq!(stem("scene"), "scene");
        let cmd = dhat("/roms/bcd.bin", &opts());
        assert_eq!(
            cmd.to_string(),
            "DHAT_OUT=target/profile/bcd.dhat.json target/profiling/genesoxide-profile \
             /roms/bcd.bin --frames 30 --warmup 10"
        );
    }

    #[test]
    fn builds_use_the_profiling_profile() {
        assert_eq!(
            build(false).to_string(),
            "cargo build --profile profiling -p genesoxide-test-harness --bin genesoxide-profile"
        );
        assert!(build(true).to_string().ends_with("--features dhat-heap"));
        assert_eq!(
            annotate("scene").to_string(),
            "callgrind_annotate --threshold=99 target/profile/scene.callgrind.out"
        );
    }

    #[test]
    fn annotate_totals_and_functions_parse() {
        let cg = parse_annotate(ANNOTATE, 2).unwrap();
        assert_eq!(cg.events, ["Ir"]);
        assert_eq!(cg.totals, [966_396_132]);
        assert_eq!(cg.functions.len(), 2);
        assert_eq!(cg.functions[0].0, 393_808_856);
        assert_eq!(
            cg.functions[0].1,
            "crates/genesoxide-core/src/vdp.rs:<genesoxide_core::vdp::Vdp>::render_plane_pixel"
        );
    }

    #[test]
    fn annotate_with_cache_events_parses_every_column() {
        let cg = parse_annotate(ANNOTATE_CACHE, 5).unwrap();
        assert_eq!(cg.events, ["Ir", "I1mr", "ILmr"]);
        assert_eq!(cg.totals, [1000, 20, 3]);
        assert_eq!(cg.functions, [(600, "a.rs:f".to_owned())]);
    }

    #[test]
    fn annotate_without_totals_is_an_error() {
        assert!(parse_annotate("Events shown: Ir\n", 5).is_err());
        assert!(parse_annotate("nothing\n", 5).is_err());
    }

    #[test]
    fn dhat_totals_sum_every_program_point() {
        let json = serde_json::json!({
            "pps": [{"tb": 100, "tbk": 2}, {"tb": 28, "tbk": 1}]
        });
        assert_eq!(
            parse_dhat(&json).unwrap(),
            Heap {
                blocks: 3,
                bytes: 128
            }
        );
        assert!(parse_dhat(&serde_json::json!({})).is_err());
    }

    #[test]
    fn summary_reports_per_frame_counts() {
        let reports = [
            Report {
                name: "scene".into(),
                frames: 10,
                callgrind: Some(Callgrind {
                    events: vec!["Ir".into()],
                    totals: vec![1000],
                    functions: vec![(600, "a.rs:f".into())],
                }),
                heap: Some(Heap {
                    blocks: 0,
                    bytes: 0,
                }),
            },
            Report {
                name: "blank".into(),
                frames: 10,
                callgrind: None,
                heap: None,
            },
        ];
        let text = summary(&reports);
        assert!(
            text.contains("| Workload | Ir | Heap allocs | Heap bytes |"),
            "{text}"
        );
        assert!(text.contains("| scene | 100 | 0 | 0 |"), "{text}");
        assert!(text.contains("| blank | - | - | - |"), "{text}");
        assert!(text.contains("| 60 | 60.0 | `a.rs:f` |"), "{text}");
    }

    #[test]
    fn default_workloads_start_with_the_synthetic_ones() {
        let w = default_workloads().unwrap();
        assert_eq!(&w[..3], ["blank", "midline", "scene"]);
    }
}
