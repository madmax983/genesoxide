//! SingleStepTests CPU vectors: the committed subsets and the full corpora.
//!
//! - `vendored` re-creates the small COMMITTED subsets: the first
//!   [`Z80_MAX_VECTORS`] vectors of a curated Z80 opcode set, written as JSON to
//!   `tests/z80-tests-vendored/v1/v1/<op>.json`, and the first
//!   [`M68K_MAX_VECTORS`] of a curated 68000 set, truncated (format unchanged)
//!   to `tests/m68000-tests/v1/<OP>.json.bin`. Only needed to refresh them.
//! - `m68k-full` / `z80-full` / `full` fetch the whole upstream corpora into
//!   GITIGNORED directories (`tests/m68000-tests-full/v1`,
//!   `tests/z80-tests/v1/v1`) used by the `#[ignore]` full-suite tests.
//!
//! Sources (MIT): github.com/SingleStepTests/z80 and
//! github.com/SingleStepTests/m68000 (generated from MAME's microcoded 68000),
//! both pinned below so the subsets and the CI full-corpus jobs test the same
//! data.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::ser::Formatter;
use smop::prelude::*;

use crate::plan::Cmd;

/// Vectors kept per vendored 68000 file.
pub const M68K_MAX_VECTORS: u32 = 150;
/// Vectors kept per vendored Z80 file. Z80 JSON is far bulkier per vector than
/// the packed 68000 format, so it gets a smaller cap (~3-4 MB committed).
pub const Z80_MAX_VECTORS: usize = 100;

/// Pinned SingleStepTests/m68000 commit.
pub const M68K_COMMIT: &str = "64b253116a3de04aaac4346c43680960dc9b67e5";
const M68K_REPO: &str = "https://github.com/SingleStepTests/m68000";
/// Pinned SingleStepTests/z80 commit. The full corpus is fetched with git: the
/// contents API lists at most 1000 entries and v1 holds 1604 files.
pub const Z80_COMMIT: &str = "ebe1875d48f374bcfd4b505d8eb8ee751568b5f7";
const Z80_REPO: &str = "https://github.com/SingleStepTests/z80";

/// Curated vendored Z80 opcode files, without `.json` (spaces are literal).
pub const Z80_VENDORED: &[&str] = &[
    "00",
    "01",
    "3e",
    "41",
    "80",
    "90",
    "a0",
    "a8",
    "b0",
    "b8",
    "09",
    "27",
    "c3",
    "18",
    "10",
    "cd",
    "c9",
    "c5",
    "c1",
    "cb 00",
    "cb 40",
    "cb c0",
    "ed 42",
    "ed 41",
    "ed b0",
    "dd 21",
    "dd cb __ 46",
];
/// Curated vendored 68000 opcode files, without `.json.bin`. Must match
/// `VENDORED` in crates/genesoxide-test-harness/tests/m68k_suite.rs.
pub const M68K_VENDORED: &[&str] = &[
    "MOVE.b",
    "MOVE.l",
    "MOVEA.l",
    "MOVEM.l",
    "ADD.w",
    "ADDA.l",
    "SUB.w",
    "ADDX.w",
    "CMP.l",
    "AND.w",
    "OR.l",
    "EOR.w",
    "NOT.l",
    "ASL.w",
    "LSR.l",
    "ROXL.w",
    "Bcc",
    "DBcc",
    "JSR",
    "RTS",
    "PEA",
    "Scc",
    "SWAP",
    "EXG",
    "LEA",
    "TST.l",
    "CLR.w",
    "MULU",
    "ABCD",
    "BTST",
    "BSET",
    "LINK",
    "DIVU",
    "BCHG",
    "BCLR",
    "MOVEtoSR",
    "MOVEtoCCR",
    "NBCD",
    "SBCD",
];

const M68K_FILE_MAGIC: u32 = 0x1A3F_5D71;
const M68K_TEST_MAGIC: u32 = 0xABC1_2367;

/// Which vectors to fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Set {
    /// Re-create the committed subsets.
    Vendored,
    /// The full 68000 corpus (CI).
    M68kFull,
    /// The full Z80 corpus (CI).
    Z80Full,
    /// Both full corpora.
    Full,
}

impl Set {
    const fn name(self) -> &'static str {
        match self {
            Self::Vendored => "vendored",
            Self::M68kFull => "m68k-full",
            Self::Z80Full => "z80-full",
            Self::Full => "full",
        }
    }
}

/// Fetches `set` into the repository at `root`.
pub fn fetch(set: Set, root: &Path) -> Result<()> {
    match set {
        Set::Vendored => {
            println!(
                "== vendored subset (committed; m68k={M68K_MAX_VECTORS}, z80={Z80_MAX_VECTORS} vectors/opcode) =="
            );
            fetch_z80_vendored(root)?;
            fetch_m68k_vendored(root)?;
        }
        Set::Full => {
            println!("== FULL corpus (gitignored, opt-in) ==");
            fetch_full(Cpu::Z80, root)?;
            fetch_full(Cpu::M68k, root)?;
        }
        Set::M68kFull => fetch_full(Cpu::M68k, root)?,
        Set::Z80Full => fetch_full(Cpu::Z80, root)?,
    }
    println!("Done ({}).", set.name());
    Ok(())
}

/// The CPU whose full corpus to fetch or run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cpu {
    /// Motorola 68000.
    M68k,
    /// Zilog Z80.
    Z80,
}

impl Cpu {
    const fn repo(self) -> (&'static str, &'static str) {
        match self {
            Self::M68k => (M68K_REPO, M68K_COMMIT),
            Self::Z80 => (Z80_REPO, Z80_COMMIT),
        }
    }

    /// The gitignored directory the full corpus is copied to.
    pub fn full_dir(self, root: &Path) -> PathBuf {
        match self {
            Self::M68k => root.join("tests/m68000-tests-full/v1"),
            Self::Z80 => root.join("tests/z80-tests/v1/v1"),
        }
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::M68k => ".json.bin",
            Self::Z80 => ".json",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::M68k => "68000",
            Self::Z80 => "z80",
        }
    }

    const fn short(self) -> &'static str {
        match self {
            Self::M68k => "m68k",
            Self::Z80 => "z80 ",
        }
    }

    /// The `#[ignore]` test that gates the whole corpus, with the corpus
    /// required (a missing file fails instead of skipping).
    pub fn suite_test(self) -> Cmd {
        let (test, filter) = match self {
            Self::M68k => ("m68k_suite", "no_exception_suite"),
            Self::Z80 => ("z80_suite", "full_suite"),
        };
        Cmd::cargo([
            "test",
            "--release",
            "-p",
            "genesoxide-test-harness",
            "--test",
            test,
            filter,
        ])
        .args(["--", "--ignored", "--nocapture"])
        .env("GENESOXIDE_REQUIRE_CORPUS", "1")
    }
}

/// Fetches the full corpus of `cpu` and runs every vector the core can run.
pub fn run_full(cpu: Cpu, root: &Path) -> Result<()> {
    fetch_full(cpu, root)?;
    cpu.suite_test().run(root)
}

fn fetch_full(cpu: Cpu, root: &Path) -> Result<()> {
    let (repo, commit) = cpu.repo();
    let outdir = cpu.full_dir(root);
    let tmp = fs::temp_dir()?;
    let clone = tmp.path().join(cpu.short().trim());
    println!("Fetching full {} corpus at {commit}…", cpu.label());
    crate::pinned::fetch(repo, commit, &clone, root)?;
    fs::create_dir_all(&outdir)?;
    for file in files_with_suffix(&clone.join("v1"), cpu.suffix())? {
        let name = file.file_name().context("corpus file has no name")?;
        fs::copy(&file, outdir.join(name))?;
    }
    let count = files_with_suffix(&outdir, cpu.suffix())?.len();
    println!("{} {count} files", cpu.short());
    Ok(())
}

/// The files directly in `dir` whose name ends with `suffix`, sorted.
fn files_with_suffix(dir: &Path, suffix: &str) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let matches = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(suffix));
        if matches && path.is_file() {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn raw_url(cpu: Cpu, file: &str) -> String {
    let (_, commit) = cpu.repo();
    let repo = match cpu {
        Cpu::M68k => "m68000",
        Cpu::Z80 => "z80",
    };
    format!(
        "https://raw.githubusercontent.com/SingleStepTests/{repo}/{commit}/v1/{}",
        url_encode(file)
    )
}

/// Encodes the spaces in an opcode file name (the only special character in
/// these names) as `%20`.
pub fn url_encode(name: &str) -> String {
    name.replace(' ', "%20")
}

/// `curl -fsSL <url> -o <dest>`.
fn download_command(url: &str, dest: &Path) -> Cmd {
    Cmd::new("curl").args([
        "-fsSL".to_string(),
        url.to_string(),
        "-o".into(),
        dest.display().to_string(),
    ])
}

fn download(url: &str, dest: &Path, root: &Path) -> Result<()> {
    download_command(url, dest).builder(root).run()
}

fn fetch_z80_vendored(root: &Path) -> Result<()> {
    let outdir = root.join("tests/z80-tests-vendored/v1/v1");
    fs::create_dir_all(&outdir)?;
    for op in Z80_VENDORED {
        println!("z80  {op}.json");
        let dst = outdir.join(format!("{op}.json"));
        download(&raw_url(Cpu::Z80, &format!("{op}.json")), &dst, root)?;
        let text = fs::read_string(&dst)?;
        fs::write_string(&dst, truncate_json(&text, Z80_MAX_VECTORS)?)?;
    }
    Ok(())
}

fn fetch_m68k_vendored(root: &Path) -> Result<()> {
    let outdir = root.join("tests/m68000-tests/v1");
    fs::create_dir_all(&outdir)?;
    let tmp = fs::temp_dir()?;
    for op in M68K_VENDORED {
        let file = format!("{op}.json.bin");
        println!("m68k {file}");
        let raw = tmp.path().join(&file);
        download(&raw_url(Cpu::M68k, &file), &raw, root)?;
        let data = fs::read_bytes(&raw)?;
        fs::write_bytes(outdir.join(&file), truncate_m68k(&data, M68K_MAX_VECTORS)?)?;
    }
    Ok(())
}

fn read_u32(data: &[u8], pos: usize) -> Result<u32> {
    let bytes = data
        .get(pos..pos + 4)
        .with_context(|| format!("m68000 .json.bin ends inside the word at {pos}"))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Keeps the first `n` tests of a packed SingleStepTests/m68000 `.json.bin`.
///
/// The file is a magic word and a test count, then test blocks whose first
/// word is the block's total length, so blocks are copied without decoding.
pub fn truncate_m68k(data: &[u8], n: u32) -> Result<Vec<u8>> {
    ensure!(
        read_u32(data, 0)? == M68K_FILE_MAGIC,
        "not an m68000 .json.bin file"
    );
    let keep = n.min(read_u32(data, 4)?);
    let mut pos = 8usize;
    for _ in 0..keep {
        let size = read_u32(data, pos)? as usize;
        ensure!(
            read_u32(data, pos + 4)? == M68K_TEST_MAGIC,
            "bad test block"
        );
        ensure!(size >= 8, "test block at {pos} is {size} bytes");
        pos += size;
        ensure!(
            pos <= data.len(),
            "last test block runs past the end of the file"
        );
    }
    let mut out = Vec::with_capacity(pos);
    out.extend_from_slice(&M68K_FILE_MAGIC.to_le_bytes());
    out.extend_from_slice(&keep.to_le_bytes());
    out.extend_from_slice(&data[8..pos]);
    Ok(out)
}

/// Writes JSON the way Python's `json.dump` does by default: `", "` between
/// items and `": "` after keys. The committed Z80 subset is in this form.
struct PythonStyle;

impl Formatter for PythonStyle {
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }

    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
}

/// Keeps the first `n` elements of a top-level JSON array, keeping key order.
pub fn truncate_json(text: &str, n: usize) -> Result<String> {
    let value: serde_json::Value = serde_json::from_str(text).context("parsing vector JSON")?;
    let serde_json::Value::Array(mut items) = value else {
        bail!("vector file is not a JSON array");
    };
    items.truncate(n);
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, PythonStyle);
    smop::serde::Serialize::serialize(&items, &mut ser)?;
    Ok(String::from_utf8(out)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> PathBuf {
        crate::repo_root()
    }

    fn block(payload: &[u8]) -> Vec<u8> {
        let mut b = ((payload.len() + 8) as u32).to_le_bytes().to_vec();
        b.extend_from_slice(&M68K_TEST_MAGIC.to_le_bytes());
        b.extend_from_slice(payload);
        b
    }

    fn m68k_file(blocks: &[Vec<u8>]) -> Vec<u8> {
        let mut f = M68K_FILE_MAGIC.to_le_bytes().to_vec();
        f.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
        for b in blocks {
            f.extend_from_slice(b);
        }
        f
    }

    #[test]
    fn m68k_truncation_keeps_whole_leading_blocks() {
        let file = m68k_file(&[block(b"a"), block(b"bb"), block(b"ccc")]);
        let cut = truncate_m68k(&file, 2).unwrap();
        assert_eq!(cut, m68k_file(&[block(b"a"), block(b"bb")]));
        // Asking for more than the file holds keeps every block.
        assert_eq!(truncate_m68k(&file, 10).unwrap(), file);
        assert_eq!(truncate_m68k(&file, 0).unwrap(), m68k_file(&[]));
    }

    #[test]
    fn m68k_truncation_rejects_bad_input() {
        let mut file = m68k_file(&[block(b"a")]);
        file[0] ^= 1;
        assert!(
            truncate_m68k(&file, 1)
                .unwrap_err()
                .to_string()
                .contains("not an m68000")
        );

        let mut file = m68k_file(&[block(b"a")]);
        file[12] ^= 1;
        assert!(
            truncate_m68k(&file, 1)
                .unwrap_err()
                .to_string()
                .contains("bad test block")
        );

        let mut file = m68k_file(&[block(b"abcd")]);
        file.truncate(file.len() - 1);
        assert!(truncate_m68k(&file, 1).is_err());

        let mut file = m68k_file(&[block(b"a")]);
        file[8..12].copy_from_slice(&4u32.to_le_bytes());
        assert!(truncate_m68k(&file, 1).is_err());

        assert!(truncate_m68k(&[1, 2], 1).is_err());
    }

    #[test]
    fn committed_m68k_subset_is_a_fixed_point() {
        // Re-truncating a committed file at the vendored cap gives the same
        // bytes, so a regeneration only changes files upstream changed.
        let dir = repo_root().join("tests/m68000-tests/v1");
        for op in M68K_VENDORED {
            let data = fs::read_bytes(dir.join(format!("{op}.json.bin"))).unwrap();
            assert_eq!(
                truncate_m68k(&data, M68K_MAX_VECTORS).unwrap(),
                data,
                "{op}"
            );
        }
    }

    #[test]
    fn json_truncation_matches_python_json_dump() {
        let text = r#"[ {"b":1,"a":[1, 2,[3]],"s":"x y"}, {"c":null}, {"d":true} ]"#;
        assert_eq!(
            truncate_json(text, 2).unwrap(),
            r#"[{"b": 1, "a": [1, 2, [3]], "s": "x y"}, {"c": null}]"#
        );
        assert_eq!(truncate_json("[]", 5).unwrap(), "[]");
        assert!(truncate_json("{}", 1).is_err());
        assert!(truncate_json("[", 1).is_err());
    }

    #[test]
    fn committed_z80_subset_is_a_fixed_point() {
        let dir = repo_root().join("tests/z80-tests-vendored/v1/v1");
        for op in Z80_VENDORED {
            let text = fs::read_string(dir.join(format!("{op}.json"))).unwrap();
            assert_eq!(truncate_json(&text, Z80_MAX_VECTORS).unwrap(), text, "{op}");
        }
    }

    #[test]
    fn harness_vendored_list_matches() {
        // The m68k suite panics on a missing committed file; this list is what
        // regenerates them, so the two must name the same files.
        let suite =
            fs::read_string(repo_root().join("crates/genesoxide-test-harness/tests/m68k_suite.rs"))
                .unwrap();
        let start = suite.find("const VENDORED").unwrap();
        let block = &suite[start..start + suite[start..].find("];").unwrap()];
        let mut in_suite: Vec<&str> = re::find_all(r#""[^"]+\.json\.bin""#, block)
            .unwrap()
            .into_iter()
            .map(|s| s.trim_matches('"').trim_end_matches(".json.bin"))
            .collect();
        let mut here = M68K_VENDORED.to_vec();
        in_suite.sort_unstable();
        here.sort_unstable();
        assert_eq!(here, in_suite);
    }

    #[test]
    fn urls_point_at_the_pinned_commits() {
        assert_eq!(url_encode("dd cb __ 46"), "dd%20cb%20__%2046");
        assert_eq!(
            raw_url(Cpu::Z80, "cb 00.json"),
            format!(
                "https://raw.githubusercontent.com/SingleStepTests/z80/{Z80_COMMIT}/v1/cb%2000.json"
            )
        );
        assert!(raw_url(Cpu::M68k, "ABCD.json.bin").contains(M68K_COMMIT));
    }

    #[test]
    fn downloads_fail_on_http_errors() {
        assert_eq!(
            download_command("https://x/a b", Path::new("/o")).to_string(),
            "curl -fsSL https://x/a b -o /o"
        );
    }

    #[test]
    fn corpus_jobs_run_the_same_tests_as_before() {
        assert_eq!(
            Cpu::M68k.suite_test().to_string(),
            "GENESOXIDE_REQUIRE_CORPUS=1 cargo test --release -p genesoxide-test-harness \
             --test m68k_suite no_exception_suite -- --ignored --nocapture"
        );
        assert_eq!(
            Cpu::Z80.suite_test().to_string(),
            "GENESOXIDE_REQUIRE_CORPUS=1 cargo test --release -p genesoxide-test-harness \
             --test z80_suite full_suite -- --ignored --nocapture"
        );
    }

    #[test]
    fn full_corpus_directories_are_the_gitignored_ones() {
        let root = Path::new("/r");
        assert_eq!(
            Cpu::M68k.full_dir(root),
            Path::new("/r/tests/m68000-tests-full/v1")
        );
        assert_eq!(
            Cpu::Z80.full_dir(root),
            Path::new("/r/tests/z80-tests/v1/v1")
        );
        let ignore = fs::read_string(repo_root().join(".gitignore")).unwrap();
        assert!(ignore.contains("tests/m68000-tests-full/"));
        assert!(ignore.contains("tests/z80-tests/"));
    }

    #[test]
    fn suffix_filter_lists_only_matching_files_sorted() {
        let dir = fs::temp_dir().unwrap();
        for name in ["b.json", "a.json", "c.json.bin", "d.txt"] {
            fs::write_string(dir.path().join(name), "").unwrap();
        }
        fs::create_dir_all(dir.path().join("e.json")).unwrap();
        let names: Vec<String> = files_with_suffix(dir.path(), ".json")
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.json", "b.json"]);
        assert!(files_with_suffix(&dir.path().join("missing"), ".json").is_err());
    }

    #[test]
    fn set_names_match_the_cli() {
        for set in [Set::Vendored, Set::M68kFull, Set::Z80Full, Set::Full] {
            let parsed = <Set as ValueEnum>::from_str(set.name(), false).unwrap();
            assert_eq!(parsed, set);
        }
    }
}
