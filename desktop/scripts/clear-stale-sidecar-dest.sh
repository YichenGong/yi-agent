#!/usr/bin/env bash
# 清掉 tauri-build 的 sidecar 落点，避免它和 workspace 的 `yi-agent` crate 撞名。
#
# 事故形态（2026-11-30，`just desktop-rust-check` 首次进 CI 就挂）：
#   thread 'main' panicked at tauri-build-2.6.3/src/lib.rs:80:30:
#     called `Result::unwrap()` on an `Err` value:
#     Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
#
# 根因（已在本机实测）：
#   tauri-build 把 externalBin（`binaries/yi-agent`）复制到
#     out_dir.parent().parent().parent() / "yi-agent"
#   而 OUT_DIR 是 `<target>/debug/build/desktop/<hash>/out`，于是
#     target_dir = <target>/debug/build        （注意：不是 <target>/debug）
#     dest       = <target>/debug/build/yi-agent
#   这个路径正好是 workspace 里 `yi-agent` crate 的 build-script 产物目录
#   （`<target>/debug/build/yi-agent/<hash>/out`）。dest 已存在且是**目录**，
#   而 tauri-build 用的是 `fs::remove_file(&dest).unwrap()`；macOS 上对目录
#   unlink 返回 EPERM（不是 EISDIR），所以直接 panic。
#
# 反向也有毒：把目录清掉后 tauri-build 会在这个位置写下**文件**，此后任何
# `cargo build`/`cargo test` 要建 `<hash>/out` 都会报
#   failed to create directory .../build/yi-agent/<hash>/out
#   Caused by: Not a directory (os error 20)
# 所以调用方必须在 cargo 之前和之后各清一次（后一次走 trap）。
#
# 用法：clear-stale-sidecar-dest.sh <target-dir> <profile>
#   <target-dir> cargo 的 target 目录（<target>），不是 <target>/debug
#   <profile>    debug | release
#
# 退出码：0 = 该路径已不存在；1 = 删不掉（调用方应当失败，而不是继续到 panic）。
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: $(basename "$0") <target-dir> <profile>" >&2
  exit 2
fi

target_dir="${1%/}"
profile="$2"
build_dir="$target_dir/$profile/build"

# Windows 上 tauri-build 的落点是 `yi-agent.exe`，Unix 上是 `yi-agent`。
# 两个名字都查，避免跨平台产物残留。
status=0
for name in yi-agent yi-agent.exe; do
  dest="$build_dir/$name"
  [ -e "$dest" ] || [ -L "$dest" ] || continue

  # 只清这个名字下的东西：它是 tauri-build 的落点，不是 cargo 的正常缓存树根。
  # 解标志再删：self-hosted runner 上残留过 uchg / 只读位（package-npm-app.sh
  # 有同一段历史教训），先尽力解开，仍删不掉才算真错误。
  chmod -Rf u+w "$dest" 2>/dev/null || true
  if command -v chflags >/dev/null 2>&1; then
    chflags -Rf nouchg noschg "$dest" 2>/dev/null || true
  fi
  rm -rf "$dest" 2>/dev/null || true

  if [ -e "$dest" ] || [ -L "$dest" ]; then
    echo "ERROR: cannot remove stale sidecar dest: $dest" >&2
    ls -ldO "$dest" >&2 || true
    status=1
  else
    echo "cleared stale sidecar dest: $dest"
  fi
done

exit "$status"
