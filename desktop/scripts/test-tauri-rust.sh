#!/usr/bin/env bash
# Run desktop/src-tauri Rust tests in any checkout (including clean CI checkouts
# where gitignored `desktop/dist/` and `desktop/src-tauri/binaries/yi-agent-<triple>`
# do not exist yet).
#
# Invariants:
#   - Never overwrite or delete pre-existing `desktop/dist` or sidecar binaries.
#   - Only clean up placeholder files/directories created by this invocation.
#   - Do not hardcode any Cargo target directory (respects CARGO_TARGET_DIR).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" # desktop/
MANIFEST="$HERE/src-tauri/Cargo.toml"
CARGO_BIN="${DESKTOP_TAURI_CARGO_BIN:-cargo}"

TRIPLE="$(rustc -vV | awk '/^host:/ {print $2}')"
if [ -z "$TRIPLE" ]; then
    echo "error: failed to determine rustc host triple" >&2
    exit 1
fi

DIST_DIR="$HERE/dist"
DIST_INDEX="$DIST_DIR/index.html"
BIN_DIR="$HERE/src-tauri/binaries"
BIN_FILE="$BIN_DIR/yi-agent-$TRIPLE"

CREATED_DIST=0
CREATED_INDEX=0
CREATED_BIN_DIR=0
CREATED_BIN=0

cleanup() {
    if [ "$CREATED_BIN" -eq 1 ]; then
        rm -f "$BIN_FILE"
    fi
    if [ "$CREATED_BIN_DIR" -eq 1 ]; then
        rmdir "$BIN_DIR" 2>/dev/null || true
    fi
    if [ "$CREATED_INDEX" -eq 1 ]; then
        rm -f "$DIST_INDEX"
    fi
    if [ "$CREATED_DIST" -eq 1 ]; then
        rmdir "$DIST_DIR" 2>/dev/null || true
    fi
}
trap cleanup EXIT

if [ ! -d "$DIST_DIR" ]; then
    mkdir -p "$DIST_DIR"
    CREATED_DIST=1
fi
if [ ! -f "$DIST_INDEX" ]; then
    printf '<!doctype html><title>test</title>\n' > "$DIST_INDEX"
    CREATED_INDEX=1
fi

if [ ! -d "$BIN_DIR" ]; then
    mkdir -p "$BIN_DIR"
    CREATED_BIN_DIR=1
fi
if [ -L "$BIN_FILE" ] && [ ! -e "$BIN_FILE" ]; then
    echo "error: $BIN_FILE is a broken symlink; fix or remove it before running desktop-rust-check" >&2
    exit 1
fi
if [ ! -e "$BIN_FILE" ]; then
    printf '#!/bin/sh\nexit 0\n' > "$BIN_FILE"
    chmod +x "$BIN_FILE"
    CREATED_BIN=1
fi

"$CARGO_BIN" test --manifest-path "$MANIFEST" "$@"
