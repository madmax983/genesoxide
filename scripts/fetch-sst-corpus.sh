#!/usr/bin/env bash
#
# fetch-sst-corpus.sh — download SingleStepTests CPU vectors for genesoxide.
#
# This script is DOCUMENTATION / TOOLING. It is NOT run automatically by the
# build or the test suite. It exists so the vendored subset can be regenerated
# and so the opt-in full corpus can be fetched on demand.
#
# Two modes:
#
#   (default, "vendored")   Re-create the small COMMITTED subset:
#                             - z80: first 100 vectors of a curated opcode set,
#                               written as plain JSON to
#                               tests/z80-tests-vendored/v1/v1/<op>.json
#                             - m68k: first 150 vectors of a curated opcode set,
#                               truncated (format unchanged) to
#                               tests/m68000-tests/v1/<OP>.json.bin
#                           These directories ARE committed; this mode only needs
#                           to be run to refresh/extend them.
#
#   --m68k-full             Fetch only the full 68000 corpus (used by CI).
#
#   --z80-full              Fetch only the full Z80 corpus (used by CI).
#
#   --full                  Fetch the ENTIRE upstream corpora (all opcodes, all
#                           vectors) into GITIGNORED directories used by the
#                           #[ignore] full_suite tests:
#                             - z80:  tests/z80-tests/v1/v1/<op>.json
#                             - m68k: tests/m68000-tests-full/v1/<OP>.json.bin
#                           These are large (z80 ~1.6M vectors, 68000 ~300k) and
#                           are never committed. Run, then:
#                             cargo test -p genesoxide-test-harness --test z80_suite  full_suite -- --ignored --nocapture
#                             cargo test -p genesoxide-test-harness --test m68k_suite full_suite -- --ignored --nocapture
#
# Sources:
#   z80    github.com/SingleStepTests/z80        (v1/<name>.json, uncompressed, MIT)
#   m68000 github.com/SingleStepTests/m68000     (v1/<name>.json.bin, MIT, generated
#                                                  from MAME's microcoded 68000; pinned
#                                                  to M68K_COMMIT below)
#
# Requirements: bash, curl, git, python3.
#
set -euo pipefail

# ── Locate repo root (this script lives in <root>/scripts) ────────────────
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

MODE="vendored"
case "${1:-}" in
    --full) MODE="full" ;;
    --m68k-full) MODE="m68k-full" ;;
    --z80-full) MODE="z80-full" ;;
esac

# Vendored truncation (ignored in --full mode). z80 JSON is far bulkier per
# vector than the packed m68k .json.bin, so it gets a smaller cap to keep the
# committed footprint in the ~3-4 MB budget while still running 100+ vectors/op.
M68K_MAX_VECTORS=150
Z80_MAX_VECTORS=100

# Pinned: the vendored subset and the CI full-corpus job must test the same data.
M68K_COMMIT="64b253116a3de04aaac4346c43680960dc9b67e5"
M68K_REPO="https://github.com/SingleStepTests/m68000"
M68K_RAW="https://raw.githubusercontent.com/SingleStepTests/m68000/$M68K_COMMIT/v1"
# Pinned like the 68000 corpus. The full corpus is fetched with git: the
# contents API lists at most 1000 entries and v1 holds 1604 files.
Z80_COMMIT="ebe1875d48f374bcfd4b505d8eb8ee751568b5f7"
Z80_REPO="https://github.com/SingleStepTests/z80"
Z80_RAW="https://raw.githubusercontent.com/SingleStepTests/z80/$Z80_COMMIT/v1"

# ── Curated vendored opcode sets (representative coverage) ────────────────
# z80: bare filenames WITHOUT the .json extension (spaces are literal here;
# they are %20-encoded for the raw URL below).
Z80_VENDORED=(
    "00" "01" "3e" "41" "80" "90" "a0" "a8" "b0" "b8"
    "09" "27" "c3" "18" "10" "cd" "c9" "c5" "c1"
    "cb 00" "cb 40" "cb c0" "ed 42" "ed 41" "ed b0"
    "dd 21" "dd cb __ 46"
)
# m68k: upstream opcode base names (.json.bin is appended). Must match the
# VENDORED list in crates/genesoxide-test-harness/tests/m68k_suite.rs.
M68K_VENDORED=(
    "MOVE.b" "MOVE.l" "MOVEA.l" "MOVEM.l" "ADD.w" "ADDA.l" "SUB.w" "ADDX.w"
    "CMP.l" "AND.w" "OR.l" "EOR.w" "NOT.l" "ASL.w" "LSR.l" "ROXL.w"
    "Bcc" "DBcc" "JSR" "RTS" "PEA" "Scc" "SWAP"
    "EXG" "LEA" "TST.l" "CLR.w" "MULU" "ABCD"
    "BTST" "BSET" "LINK" "DIVU"
    "BCHG" "BCLR" "MOVEtoSR" "MOVEtoCCR" "NBCD" "SBCD"
)

# URL-encode spaces (the only special char in these names) as %20.
urlenc() { printf '%s' "$1" | sed 's/ /%20/g'; }

tmpdir="$(mktemp -d)"
trap 'rm -rf "$tmpdir"' EXIT

# Keep the first N tests of a packed m68000 .json.bin file. Each test block's
# first u32 is its total length, so blocks are copied without decoding.
truncate_m68k() { # <in.json.bin> <out.json.bin> <n>
    python3 -I - "$1" "$2" "$3" <<'PY'
import struct, sys
src, dst, n = sys.argv[1], sys.argv[2], int(sys.argv[3])
data = open(src, "rb").read()
magic, total = struct.unpack_from("<II", data, 0)
assert magic == 0x1A3F5D71, "not an m68000 .json.bin file"
keep = min(n, total)
pos = 8
for _ in range(keep):
    size, test_magic = struct.unpack_from("<II", data, pos)
    assert test_magic == 0xABC12367, "bad test block"
    pos += size
with open(dst, "wb") as f:
    f.write(struct.pack("<II", magic, keep))
    f.write(data[8:pos])
PY
}

# Truncate a JSON array file to its first N elements (in place) via python3.
truncate_json() { # <file> <n>
    python3 - "$1" "$2" <<'PY'
import json, sys
path, n = sys.argv[1], int(sys.argv[2])
with open(path) as f:
    data = json.load(f)
data = data[:n]
with open(path, "w") as f:
    json.dump(data, f)
PY
}

fetch_z80_vendored() {
    local outdir="$ROOT/tests/z80-tests-vendored/v1/v1"
    mkdir -p "$outdir"
    for op in "${Z80_VENDORED[@]}"; do
        local enc; enc="$(urlenc "$op")"
        local dst="$outdir/$op.json"
        echo "z80  $op.json"
        curl -fsSL "$Z80_RAW/$enc.json" -o "$dst"
        truncate_json "$dst" "$Z80_MAX_VECTORS"
    done
}

fetch_m68k_vendored() {
    local outdir="$ROOT/tests/m68000-tests/v1"
    mkdir -p "$outdir"
    for op in "${M68K_VENDORED[@]}"; do
        local raw="$tmpdir/$op.json.bin"
        echo "m68k $op.json.bin"
        curl -fsSL "$M68K_RAW/$op.json.bin" -o "$raw"
        truncate_m68k "$raw" "$outdir/$op.json.bin" "$M68K_MAX_VECTORS"
    done
}

fetch_z80_full() {
    local outdir="$ROOT/tests/z80-tests/v1/v1"   # gitignored
    local clone="$tmpdir/z80"
    echo "Fetching full z80 corpus at $Z80_COMMIT…"
    git init -q "$clone"
    git -C "$clone" fetch -q --depth 1 "$Z80_REPO" "$Z80_COMMIT"
    git -C "$clone" checkout -q FETCH_HEAD
    mkdir -p "$outdir"
    cp "$clone"/v1/*.json "$outdir"/
    echo "z80  $(find "$outdir" -name '*.json' | wc -l) files"
}

fetch_m68k_full() {
    local outdir="$ROOT/tests/m68000-tests-full/v1"   # gitignored
    local clone="$tmpdir/m68000"
    echo "Fetching full 68000 corpus at $M68K_COMMIT…"
    git init -q "$clone"
    git -C "$clone" fetch -q --depth 1 "$M68K_REPO" "$M68K_COMMIT"
    git -C "$clone" checkout -q FETCH_HEAD
    mkdir -p "$outdir"
    cp "$clone"/v1/*.json.bin "$outdir"/
    echo "m68k $(find "$outdir" -name '*.json.bin' | wc -l) files"
}

case "$MODE" in
    vendored)
        echo "== vendored subset (committed; m68k=$M68K_MAX_VECTORS, z80=$Z80_MAX_VECTORS vectors/opcode) =="
        fetch_z80_vendored
        fetch_m68k_vendored
        ;;
    full)
        echo "== FULL corpus (gitignored, opt-in) =="
        fetch_z80_full
        fetch_m68k_full
        ;;
    m68k-full)
        fetch_m68k_full
        ;;
    z80-full)
        fetch_z80_full
        ;;
esac

echo "Done ($MODE)."
