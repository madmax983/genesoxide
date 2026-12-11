//! Regenerates the mirrored half of `verus/decode.rs` from `cpu/decode.rs`.
//!
//! `verus/decode.rs` has two parts. Above [`MARKER`]: the hand-written specs
//! (EA index tables, group table, the properties). Below it: the runtime
//! decoder, copied verbatim except for the changes Verus needs (no doc
//! comments or attributes, no `const fn`, `u16`-typed shift amounts,
//! contracts on each function, and a few bit-vector facts). Run after any
//! change to `cpu/decode.rs`; CI fails if the committed mirror is stale.
//! See docs/adr/0003-decoder-ea-validation.md.

use std::path::Path;

use smop::prelude::*;

/// The runtime decoder, relative to the repository root.
pub const RUNTIME: &str = "crates/genesoxide-core/src/cpu/decode.rs";
/// The Verus mirror, relative to the repository root.
pub const TARGET: &str = "verus/decode.rs";
/// The line that separates the hand-written specs from the mirrored code.
pub const MARKER: &str =
    "// ── Mirrored from cpu/decode.rs by `cargo xtask decode-mirror`; do not edit below. ──\n";

/// Groups whose decoder gets an `in_group` postcondition, with the group.
const GROUPS: [(&str, &str); 10] = [
    ("decode_group0", "0"),
    ("decode_group4", "4"),
    ("decode_group5", "5"),
    ("decode_group6", "6"),
    ("decode_group8", "8"),
    ("decode_group9", "9"),
    ("decode_group_b", "0xB"),
    ("decode_group_c", "0xC"),
    ("decode_group_d", "0xD"),
    ("decode_group_e", "0xE"),
];

fn find_from(haystack: &str, needle: &str, from: usize) -> Result<usize> {
    haystack[from..]
        .find(needle)
        .map(|i| i + from)
        .with_context(|| format!("`{}` not found in {RUNTIME}", needle.trim_end()))
}

/// Removes `[start of needle .. end of terminator]` (terminator searched from
/// the needle; the cut ends `end_skip` bytes past the terminator's start).
fn cut(code: &str, needle: &str, terminator: &str, end_skip: usize) -> Result<String> {
    let a = find_from(code, needle, 0)?;
    let b = find_from(code, terminator, a)? + end_skip;
    Ok(format!("{}{}", &code[..a], &code[b..]))
}

/// Adds a contract to the function whose signature line is `signature`
/// (ending ` {`): the contract goes between the signature and its brace.
fn add_contract(code: &str, signature: &str, contract: &str) -> Result<String> {
    ensure!(code.contains(signature), "signature not found: {signature}");
    let head = signature.trim_end_matches([' ', '{']);
    Ok(code.replacen(signature, &format!("{head}\n{contract}\n{{"), 1))
}

/// Strips everything Verus can't take or doesn't need from the runtime
/// decoder: the tests, doc comments and attributes, `const fn`, and the
/// `AddressingMode` / `decode_ea` code the proof leaves out.
fn strip_runtime(src: &str) -> Result<String> {
    let end = find_from(src, "#[cfg(test)]", 0)?;
    let code = src[..end]
        .split('\n')
        .filter(|l| {
            !["//!", "///", "#[", "#!["]
                .iter()
                .any(|p| l.trim().starts_with(p))
        })
        .collect::<Vec<_>>()
        .join("\n");
    // Before the cuts below, which search for `pub fn decode_ea(`.
    let code = code.replace("const fn", "fn");
    let code = cut(&code, "pub enum AddressingMode", "}\n", 2)?;
    let code = cut(&code, "pub fn decode_ea(", "\n}\n", 3)?;
    Ok(re::compile(r">> (\d+)\b")?
        .replace_all(&code, ">> ${1}u16")
        .into_owned())
}

/// Adds the contracts and bit-vector facts to the stripped decoder.
fn add_contracts(code: &str) -> Result<String> {
    let mut code = add_contract(
        code,
        "pub fn ea_allowed(class: EaClass, mode: u8, reg: u8) -> bool {",
        "    requires
        mode < 8,
        reg < 8,
    ensures
        r == class_admits(class, ea_index(mode, reg)),",
    )?;
    code = code.replace(
        "pub fn ea_allowed(class: EaClass, mode: u8, reg: u8) -> bool\n",
        "pub fn ea_allowed(class: EaClass, mode: u8, reg: u8) -> (r: bool)\n",
    );
    code = add_contract(
        &code,
        "pub fn ea_class(instr: &Instruction, opcode: u16) -> Option<EaClass> {",
        "    ensures
        r == ea_class_spec(*instr, opcode),",
    )?;
    code = code.replace(
        "pub fn ea_class(instr: &Instruction, opcode: u16) -> Option<EaClass>\n",
        "pub fn ea_class(instr: &Instruction, opcode: u16) -> (r: Option<EaClass>)\n",
    );
    code = add_contract(
        &code,
        "pub fn decode(opcode: u16) -> Instruction {",
        "    ensures
        (r == Instruction::LineA) <==> opcode >> 12u16 == 0xA,
        (r == Instruction::LineF) <==> opcode >> 12u16 == 0xF,
        in_group(r, opcode >> 12u16),
        ea_ok(r, opcode),
        move_dst_ok(r, opcode),",
    )?;
    code = code.replace(
        "pub fn decode(opcode: u16) -> Instruction\n",
        "pub fn decode(opcode: u16) -> (r: Instruction)\n",
    );
    code = code.replace(
        "    let reg = (opcode & 7) as u8;
    match ea_class(&instr, opcode) {",
        "    let reg = (opcode & 7) as u8;
    assert((opcode >> 3u16) & 7u16 <= 7u16) by (bit_vector);
    assert(opcode & 7u16 <= 7u16) by (bit_vector);
    match ea_class(&instr, opcode) {",
    );
    code = add_contract(
        &code,
        "fn decode_fields(opcode: u16) -> Instruction {",
        "    ensures
        (r == Instruction::LineA) <==> opcode >> 12u16 == 0xA,
        (r == Instruction::LineF) <==> opcode >> 12u16 == 0xF,
        in_group(r, opcode >> 12u16),
        move_dst_ok(r, opcode),",
    )?;
    code = code.replace(
        "fn decode_fields(opcode: u16) -> Instruction\n",
        "fn decode_fields(opcode: u16) -> (r: Instruction)\n",
    );
    code = code.replace(
        "    let group = opcode >> 12u16;\n",
        "    let group = opcode >> 12u16;\n    assert(opcode >> 12u16 <= 15u16) by (bit_vector);\n",
    );
    for (name, group) in GROUPS {
        code = add_contract(
            &code,
            &format!("fn {name}(opcode: u16) -> Instruction {{"),
            &format!("    ensures\n        in_group(r, {group}),"),
        )?;
        code = code.replace(
            &format!("fn {name}(opcode: u16) -> Instruction\n"),
            &format!("fn {name}(opcode: u16) -> (r: Instruction)\n"),
        );
    }
    code = add_contract(
        &code,
        "fn decode_move(opcode: u16) -> Instruction {",
        "    requires
        1 <= opcode >> 12u16 <= 3,
    ensures
        in_group(r, opcode >> 12u16),
        move_dst_ok(r, opcode),",
    )?;
    code = code.replace(
        "fn decode_move(opcode: u16) -> Instruction\n",
        "fn decode_move(opcode: u16) -> (r: Instruction)\n",
    );
    Ok(code.replace(
        "    let dst_reg = ((opcode >> 9u16) & 7) as u8;\n",
        "    let dst_reg = ((opcode >> 9u16) & 7) as u8;
    assert((opcode >> 6u16) & 7u16 <= 7u16) by (bit_vector);
    assert((opcode >> 9u16) & 7u16 <= 7u16) by (bit_vector);\n",
    ))
}

/// `ea_class_spec`: the body of `ea_class` again, as a spec fn, so the
/// executable function can be proved equal to it.
fn ea_class_spec(code: &str) -> Result<String> {
    let a = find_from(code, "pub fn ea_class(", 0)?;
    let body_start = find_from(code, "{\n", find_from(code, "ensures", a)?)? + 2;
    let b = find_from(code, "\n}\n", body_start)?;
    Ok(format!(
        "pub open spec fn ea_class_spec(instr: Instruction, opcode: u16) -> Option<EaClass> {{\n{}\n}}\n\n",
        &code[body_start..b]
    ))
}

/// The mirror file for runtime decoder `runtime`, keeping the hand-written
/// part of `existing` (everything up to and including [`MARKER`]).
pub fn render(runtime: &str, existing: &str) -> Result<String> {
    let code = add_contracts(&strip_runtime(runtime)?)?;
    let spec = ea_class_spec(&code)?;
    let marker = existing
        .find(MARKER)
        .with_context(|| format!("{TARGET} has no mirror marker line"))?;
    let header = &existing[..marker + MARKER.len()];
    let out = format!(
        "{header}\n{spec}{}\n\nfn main() {{\n}}\n\n}} // verus!\n",
        code.trim()
    );
    Ok(re::compile(r"\n{3,}")?
        .replace_all(&out, "\n\n")
        .into_owned())
}

/// Rewrites `verus/decode.rs`, or with `check` fails if it is stale.
pub fn run(root: &Path, check: bool) -> Result<()> {
    let target = root.join(TARGET);
    let existing = fs::read_string(&target)?;
    let out = render(&fs::read_string(root.join(RUNTIME))?, &existing)?;
    if check {
        ensure!(
            out == existing,
            "{TARGET} is stale: run `cargo xtask decode-mirror`"
        );
    } else if out != existing {
        fs::write_string(&target, out)?;
        println!("updated {TARGET}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn committed() -> (String, String) {
        let root = crate::repo_root();
        (
            fs::read_string(root.join(RUNTIME)).unwrap(),
            fs::read_string(root.join(TARGET)).unwrap(),
        )
    }

    #[test]
    fn committed_mirror_is_current() {
        let (runtime, target) = committed();
        assert_eq!(render(&runtime, &target).unwrap(), target);
        run(&crate::repo_root(), true).unwrap();
    }

    #[test]
    fn decoder_change_shows_up_in_the_mirror() {
        let (runtime, target) = committed();
        let changed = runtime.replacen(
            "let group = opcode >> 12;",
            "let group = opcode >> 12; // x",
            1,
        );
        assert_ne!(
            changed, runtime,
            "decoder no longer has the line this test edits"
        );
        let out = render(&changed, &target).unwrap();
        assert_ne!(out, target);
        assert!(out.contains("let group = opcode >> 12u16; // x"));
    }

    #[test]
    fn stale_mirror_fails_check_and_is_rewritten() {
        let (runtime, target) = committed();
        let root = fs::temp_dir().unwrap();
        fs::write_with_parents(root.path().join(RUNTIME), &runtime).unwrap();
        let stale = target.replace("fn main() {\n}", "fn main() {\n    // stale\n}");
        fs::write_with_parents(root.path().join(TARGET), &stale).unwrap();
        let err = run(root.path(), true).unwrap_err();
        assert!(err.to_string().contains("is stale"));
        run(root.path(), false).unwrap();
        assert_eq!(fs::read_string(root.path().join(TARGET)).unwrap(), target);
        run(root.path(), true).unwrap();
    }

    #[test]
    fn transforms_doc_comments_const_fn_and_shifts() {
        let src = "//! module\n/// doc\n#[inline]\npub const fn f(x: u16) -> u16 { x >> 3 }\n\
                   pub enum AddressingMode {\n    A,\n}\n\
                   pub fn decode_ea(m: u8) -> u8 {\n    m\n}\n\
                   fn g(x: u16) -> u16 { x >> 12 }\n#[cfg(test)]\nmod tests {}\n";
        let out = strip_runtime(src).unwrap();
        assert_eq!(
            out,
            "pub fn f(x: u16) -> u16 { x >> 3u16 }\nfn g(x: u16) -> u16 { x >> 12u16 }\n"
        );
    }

    #[test]
    fn missing_pieces_are_errors() {
        assert!(strip_runtime("no tests module").is_err());
        assert!(render("x", "y").is_err());
        let (runtime, _) = committed();
        assert!(
            render(&runtime, "no marker here")
                .unwrap_err()
                .to_string()
                .contains("marker")
        );
        assert!(add_contract("fn a() {", "fn b() {", "").is_err());
    }

    #[test]
    fn contract_goes_between_signature_and_brace() {
        assert_eq!(
            add_contract(
                "fn a() -> u8 {\n    1\n}",
                "fn a() -> u8 {",
                "    ensures\n        true,"
            )
            .unwrap(),
            "fn a() -> u8\n    ensures\n        true,\n{\n    1\n}"
        );
    }
}
