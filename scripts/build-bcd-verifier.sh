#!/usr/bin/env bash
#
# build-bcd-verifier.sh — build Flamewing's 68000 BCD verifier ROM.
#
# Usage: scripts/build-bcd-verifier.sh <work-dir>
# Prints nothing on success but the ROM path on the last line:
#   <work-dir>/68k-bcd-verifier/bcd-verifier.bin
#
# The ROM (GPL-3) and the assembler it needs (Macroassembler AS, GPL-2) are
# built from pinned commits and never committed to this repository. CI runs
# this in the `test-roms` job; see docs/adr/0009-test-rom-corpora.md.
#
# Requirements: bash, git, make, gcc, g++.
set -euo pipefail

WORK="${1:?usage: $0 <work-dir>}"
mkdir -p "$WORK"
WORK="$(cd "$WORK" && pwd)"

# Pinned upstream commits. Bump deliberately; the test expects zero failures.
ASL_REPO="https://github.com/Macroassembler-AS/asl-releases"
ASL_COMMIT="c7155b4fd3d33110f0eb098dede4295a8c008772"   # `upstream` branch, AS 1.42 Bld 306
BCD_REPO="https://github.com/flamewing/68k-bcd-verifier"
BCD_COMMIT="39a01be528b0744302bf1dc9b3463fc22a3fc45f"

fetch_pinned() { # <repo> <commit> <dir>
    local repo="$1" commit="$2" dir="$3"
    if [[ ! -d "$dir/.git" ]]; then
        git init -q "$dir"
    fi
    git -C "$dir" fetch -q --depth 1 "$repo" "$commit"
    git -C "$dir" checkout -q --force FETCH_HEAD
}

ASL_DIR="$WORK/asl"
BCD_DIR="$WORK/68k-bcd-verifier"

fetch_pinned "$ASL_REPO" "$ASL_COMMIT" "$ASL_DIR"
cp "$ASL_DIR/Makefile.def-samples/Makefile.def-x86_64-unknown-linux" "$ASL_DIR/Makefile.def"
make -C "$ASL_DIR" -j"$(nproc)" binaries >"$WORK/asl-build.log" 2>&1 || {
    tail -50 "$WORK/asl-build.log" >&2
    exit 1
}

fetch_pinned "$BCD_REPO" "$BCD_COMMIT" "$BCD_DIR"
# asl finds its message catalogs through AS_MSGPATH.
PATH="$ASL_DIR:$PATH" AS_MSGPATH="$ASL_DIR" make -C "$BCD_DIR" >"$WORK/bcd-build.log" 2>&1 || {
    tail -50 "$WORK/bcd-build.log" >&2
    exit 1
}

test -s "$BCD_DIR/bcd-verifier.bin"
echo "$BCD_DIR/bcd-verifier.bin"
