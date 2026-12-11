#!/usr/bin/env bash
# Cross-build the `bpic` station CLI for the platforms a test station actually
# runs on, and package each one with a checksum.
#
# Why a script and not just a Makefile: the three targets need three different
# toolchains (mingw-w64 for Windows, zig for macOS, the host cc for Linux), and
# the macOS cross-build silently depends on a linker that is not in the Rust
# toolchain. A reviewer must be able to read the whole procedure in one file and
# see what was installed and what was assumed.
#
# Usage:
#   ./build-release.sh              # host + windows-x86_64 + macos (x86_64, arm64)
#   ./build-release.sh --targets x86_64-pc-windows-gnu
#   SKIP_MACOS=1 ./build-release.sh
set -euo pipefail

cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$PATH"

VERSION="$(cargo metadata --no-deps --format-version 1 \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["version"])')"
OUT="dist"
TARGETS=("$@")

log() { printf '\n=== %s ===\n' "$*"; }

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "missing tool: $1" >&2
    echo "  sudo apt-get install -y $2" >&2
    exit 1
  }
}

build() { # build <cargo subcommand> [args...]
  local sub="$1"
  shift
  log "building: cargo $sub $*"
  cargo "$sub" "$@" --release -p bpic
}

package() { # package <binary path> <archive name> [extra files...]
  local bin="$1" name="$2"
  shift 2
  mkdir -p "$OUT/$name"
  cp "$bin" "$OUT/$name/"
  # The examples travel with the binary: `bpic run` needs a recipe, and a
  # station operator should not have to hunt for one.
  mkdir -p "$OUT/$name/examples/recipes"
  cp examples/recipes/*.yaml "$OUT/$name/examples/recipes/" 2>/dev/null || true
  cp examples/*.toml "$OUT/$name/examples/" 2>/dev/null || true
  cp schemas/event.schema.json "$OUT/$name/" 2>/dev/null || true
  cp README.md "$OUT/$name/"

  ( cd "$OUT" && rm -f "$name.tar.gz"
    if [[ "$name" == *windows* ]]; then
      zip -qr "$name.zip" "$name"
      echo "$name.zip"
    else
      tar czf "$name.tar.gz" "$name"
      echo "$name.tar.gz"
    fi ) >"$OUT/.last"
  local archive; archive="$(cat "$OUT/.last")"
  ( cd "$OUT" && sha256sum "$archive" ) >>"$OUT/SHA256SUMS.txt"
  log "packaged $archive"
}

rm -f "$OUT/SHA256SUMS.txt"

# --- Linux (host): the reference build, and the only one we can run here. ----
log "host build"
cargo build --offline --release -p bpic
package target/release/bpic "bpic-$VERSION-linux-x86_64"

# --- Windows x86_64: mingw-w64. ---------------------------------------------
if command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
  rustup target add x86_64-pc-windows-gnu >/dev/null
  build build --offline --target x86_64-pc-windows-gnu
  package target/x86_64-pc-windows-gnu/release/bpic.exe \
    "bpic-$VERSION-windows-x86_64"
else
  log "SKIPPED windows-x86_64 (no x86_64-w64-mingw32-gcc)"
fi

# --- macOS: cross-linked with zig, no Xcode required. -----------------------
# Honest caveat: zig supplies its own macOS libc stubs, so these binaries are
# linked against a stub, not against Apple's SDK. They run, but they are not
# code-signed and not notarized: Gatekeeper will refuse them until the operator
# clears the quarantine attribute (documented in the package README).
if [[ -z "${SKIP_MACOS:-}" ]] && command -v zig >/dev/null 2>&1 \
  && command -v cargo-zigbuild >/dev/null 2>&1; then
  for mac_target in x86_64-apple-darwin aarch64-apple-darwin; do
    rustup target add "$mac_target" >/dev/null
    # zigbuild prints an "xcrun ... MacOSX.sdk not found" warning on a machine
    # without Xcode; that is expected here and is why these binaries are not
    # signed. It is left visible rather than silenced: a silent linker warning
    # is how a wrong artifact ships.
    build zigbuild --target "$mac_target"
    case "$mac_target" in
      x86_64-apple-darwin) arch=x86_64 ;;
      aarch64-apple-darwin) arch=arm64 ;;
    esac
    package "target/$mac_target/release/bpic" "bpic-$VERSION-macos-$arch"
  done
else
  log "SKIPPED macos (needs zig + cargo-zigbuild)"
fi

log "artifacts"
ls -lh "$OUT"/*.zip "$OUT"/*.tar.gz 2>/dev/null || true
cat "$OUT/SHA256SUMS.txt" 2>/dev/null || true
