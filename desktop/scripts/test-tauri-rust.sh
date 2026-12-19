#!/usr/bin/env bash
# Run desktop/src-tauri Rust tests in any checkout (including clean CI checkouts
# where gitignored `desktop/dist/` and `desktop/src-tauri/binaries/yi-agent-<triple>`
# do not exist yet).
#
# Invariants:
#   - Never overwrite or delete pre-existing `desktop/dist` or sidecar binaries.
#   - Only clean up placeholder files/directories created by this invocation.
#   - Do not hardcode any Cargo target directory (respects CARGO_TARGET_DIR).
#
# 为什么要在 cargo 前后各清一次 `<target>/<profile>/build/yi-agent`：
#   tauri-build 把 externalBin 复制到 `out_dir.parent().parent().parent()/yi-agent`，
#   而 OUT_DIR 是 `<target>/debug/build/desktop/<hash>/out`，所以落点是
#   `<target>/debug/build/yi-agent` —— 正是 workspace 里 `yi-agent` crate 的
#   build-script 目录名。目录已存在时 tauri-build 用 `fs::remove_file().unwrap()`
#   删除它，macOS 对目录 unlink 返回 EPERM，build script 直接 panic：
#     Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
#   2026-11-30 `just desktop-rust-check` 首次进 CI 就因此卡在两端。
#   反过来，若让它把文件写进去，下一次 cargo 建 `<hash>/out` 会报
#   `Not a directory (os error 20)`。两个方向都得清，故用 trap 收尾。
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
BIN_EXT=""
case "$TRIPLE" in
    *windows*) BIN_EXT=".exe" ;;
esac
BIN_FILE="$BIN_DIR/yi-agent-$TRIPLE$BIN_EXT"

CREATED_DIST=0
CREATED_INDEX=0
CREATED_BIN_DIR=0
CREATED_BIN=0

# cargo 的 target 目录：只从 cargo metadata / CARGO_TARGET_DIR 推导，
# 不假定是 src-tauri/target（CI 把它指到 $HOME/cargo-target/*）。
# 先用 node 解析 JSON（Windows 上 target_directory 含反斜杠，JSON 里是 `\\`，
# 直接 sed 抓出来会留下双反斜杠导致路径无效）；node 不可用时退回 sed 并反转义。
metadata_raw="$(cargo metadata --manifest-path "$MANIFEST" \
  --format-version 1 --no-deps 2>/dev/null || true)"
TARGET_DIR=""
if [ -n "$metadata_raw" ] && command -v node >/dev/null 2>&1; then
  TARGET_DIR="$(printf '%s' "$metadata_raw" \
    | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{try{const j=JSON.parse(s);if(j.target_directory)process.stdout.write(j.target_directory)}catch{}})' 2>/dev/null || true)"
fi
if [ -z "$TARGET_DIR" ]; then
  TARGET_DIR="$(printf '%s' "$metadata_raw" \
    | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p' \
    | sed 's/\\\\/\\/g')"
fi
[ -n "$TARGET_DIR" ] || TARGET_DIR="$HERE/src-tauri/target"
# 测试跑在 debug profile 下（cargo test 的默认）。
PROFILE=debug

clear_sidecar_dest() {
  bash "$HERE/scripts/clear-stale-sidecar-dest.sh" "$TARGET_DIR" "$PROFILE"
}

cleanup() {
    # tauri-build 退出时会把 sidecar 写成文件落在这里，下一次 cargo 会因
    # `Not a directory` 失败。收尾必须再清一次（失败不覆盖更重要的退出码）。
    clear_sidecar_dest >/dev/null 2>&1 || true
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

# 进入 cargo 之前先清：不存在的目录会让 tauri-build 的 remove_file 拿到 EPERM。
clear_sidecar_dest >/dev/null

"$CARGO_BIN" test --manifest-path "$MANIFEST" "$@"
