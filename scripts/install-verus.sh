#!/usr/bin/env bash
# Installs a Verus release binary and the Rust toolchain it is pinned to.
#
# Usage: scripts/install-verus.sh <install-dir> [release-tag]
#
# Leaves an executable at <install-dir>/verus. Needs the GitHub CLI (`gh`)
# with GH_TOKEN set (GitHub Actions provides both) and `rustup`.
set -euo pipefail

dest="${1:?usage: install-verus.sh <install-dir> [release-tag]}"
tag="${2:-${VERUS_RELEASE:-}}"

work="$(mktemp -d)"
if [[ -n "$tag" ]]; then
  gh release download "$tag" --repo verus-lang/verus --pattern '*x86-linux.zip' --dir "$work"
else
  gh release view --repo verus-lang/verus --json tagName --jq .tagName
  gh release download --repo verus-lang/verus --pattern '*x86-linux.zip' --dir "$work"
fi
unzip -q "$work"/*.zip -d "$work/unzipped"

bin="$(find "$work/unzipped" -type f -name verus -perm -u+x | head -n1)"
if [[ -z "$bin" ]]; then
  echo "verus binary not found in release archive" >&2
  exit 1
fi
mkdir -p "$(dirname "$dest")"
rm -rf "$dest"
mv "$(dirname "$bin")" "$dest"

# Verus is built against one exact Rust toolchain; install whatever it asks for.
if ! out="$("$dest/verus" --version 2>&1)"; then
  toolchain="$(grep -oE '[0-9]+\.[0-9]+\.[0-9]+-x86_64-unknown-linux-gnu' <<<"$out" | head -n1 || true)"
  if [[ -z "$toolchain" ]]; then
    echo "$out" >&2
    exit 1
  fi
  rustup toolchain install "$toolchain" --profile minimal
fi
"$dest/verus" --version
