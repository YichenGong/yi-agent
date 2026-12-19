#!/usr/bin/env bash
# 自测：clear-stale-sidecar-dest.sh 必须清掉 tauri-build 的 sidecar 落点。
#
# 这不是形式化测试，它锁住的是一个会让 `cargo test` 直接 panic 的事实：
#   tauri-build 的 dest = <target>/<profile>/build/yi-agent
# 与 workspace 里 `yi-agent` crate 的 build-script 目录同名（详见脚本头注释）。
#
# 场景覆盖：
#   1. dest 是目录（事故现场：`fs::remove_file` 对目录 EPERM 而 panic）
#   2. dest 是文件（tauri-build 写出的形态：会让后续 cargo 报 Not a directory）
#   3. 中间态 dest 是指向已删除目标的坏软链
#   4. dest 不存在：幂等，exit 0
#   5. 不误删同层其它构建产物
#   6. profile 分离：清 debug 不能动 release
#   7. Windows 的 yi-agent.exe 落点同样会被清掉（与 yi-agent 并存时都清）
#   8. 参数个数不对退 2
#
# 退出码：0 = 全通过；1 = 有断言失败。
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/clear-stale-sidecar-dest.sh"
[ -f "$SCRIPT" ] || { echo "FAIL: missing $SCRIPT" >&2; exit 1; }

fails=0
ok()  { printf 'ok   - %s\n' "$*"; }
bad() { printf 'FAIL - %s\n' "$*" >&2; fails=$((fails + 1)); }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# --- 1. dest 是目录 -------------------------------------------------------
mkdir -p "$TMP/t1/debug/build/yi-agent/14e8ad4d/out"
: > "$TMP/t1/debug/build/yi-agent/14e8ad4d/out/keep"
if bash "$SCRIPT" "$TMP/t1" debug >/dev/null; then
  [ ! -e "$TMP/t1/debug/build/yi-agent" ] \
    && ok "removes a directory-shaped dest" \
    || bad "directory dest survived"
else
  bad "exited non-zero for a directory dest"
fi

# --- 2. dest 是文件 -------------------------------------------------------
mkdir -p "$TMP/t2/debug/build"
printf 'sidecar\n' > "$TMP/t2/debug/build/yi-agent"
if bash "$SCRIPT" "$TMP/t2" debug >/dev/null; then
  [ ! -e "$TMP/t2/debug/build/yi-agent" ] \
    && ok "removes a file-shaped dest" \
    || bad "file dest survived"
else
  bad "exited non-zero for a file dest"
fi

# --- 3. dest 是坏软链 -----------------------------------------------------
mkdir -p "$TMP/t3/debug/build"
ln -s "$TMP/t3/does-not-exist" "$TMP/t3/debug/build/yi-agent"
if bash "$SCRIPT" "$TMP/t3" debug >/dev/null; then
  [ ! -L "$TMP/t3/debug/build/yi-agent" ] \
    && ok "removes a dangling symlink dest" \
    || bad "dangling symlink dest survived"
else
  bad "exited non-zero for a dangling symlink dest"
fi

# --- 4. 不存在时幂等 ------------------------------------------------------
mkdir -p "$TMP/t4/debug/build"
if bash "$SCRIPT" "$TMP/t4" debug >/dev/null; then
  ok "is a no-op when the dest does not exist"
else
  bad "exited non-zero when there was nothing to do"
fi

# --- 5. 不碰同层其它产物 -------------------------------------------------
mkdir -p "$TMP/t5/debug/build/yi-agent/abc/out" "$TMP/t5/debug/build/desktop/xyz/out"
: > "$TMP/t5/debug/build/desktop/xyz/out/marker"
bash "$SCRIPT" "$TMP/t5" debug >/dev/null
if [ -f "$TMP/t5/debug/build/desktop/xyz/out/marker" ]; then
  ok "leaves unrelated build output untouched"
else
  bad "deleted unrelated build output"
fi

# --- 6. profile 分离：清 debug 不能动 release ----------------------------
mkdir -p "$TMP/t6/debug/build/yi-agent/abc/out" "$TMP/t6/release/build/yi-agent/abc/out"
bash "$SCRIPT" "$TMP/t6" debug >/dev/null
if [ ! -e "$TMP/t6/debug/build/yi-agent" ] && [ -d "$TMP/t6/release/build/yi-agent" ]; then
  ok "touches only the requested profile"
else
  bad "cleared the wrong profile directory"
fi

# --- 6b. Windows `.exe` 落点（与 Unix 落点并存时都要清掉） ----------------
mkdir -p "$TMP/t6b/debug/build/yi-agent/abc/out"
printf 'sidecar\n' > "$TMP/t6b/debug/build/yi-agent.exe"
if bash "$SCRIPT" "$TMP/t6b" debug >/dev/null; then
  if [ ! -e "$TMP/t6b/debug/build/yi-agent" ] && [ ! -e "$TMP/t6b/debug/build/yi-agent.exe" ]; then
    ok "removes both yi-agent and yi-agent.exe dests"
  else
    bad "Windows .exe dest (or its Unix sibling) survived"
  fi
else
  bad "exited non-zero for a .exe dest"
fi

# 只有 .exe 时也要清掉（Windows-only 产物残留场景）。
mkdir -p "$TMP/t6c/debug/build"
printf 'sidecar\n' > "$TMP/t6c/debug/build/yi-agent.exe"
if bash "$SCRIPT" "$TMP/t6c" debug >/dev/null && [ ! -e "$TMP/t6c/debug/build/yi-agent.exe" ]; then
  ok "removes a Windows .exe dest on its own"
else
  bad "Windows .exe dest survived on its own"
fi

# --- 7. 参数校验 ----------------------------------------------------------
rc=0
bash "$SCRIPT" "$TMP/t7" >/dev/null 2>&1 || rc=$?
[ "$rc" -eq 2 ] && ok "rejects wrong arity with exit 2" || bad "wrong arity returned $rc, expected 2"

if [ "$fails" != 0 ]; then
  printf '\n%d check(s) failed\n' "$fails" >&2
  exit 1
fi
echo "all clear-stale-sidecar-dest checks passed"
