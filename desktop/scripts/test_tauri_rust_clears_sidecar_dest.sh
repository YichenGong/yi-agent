#!/usr/bin/env bash
# 自测：test-tauri-rust.sh 必须在 cargo 前后都清掉 tauri-build 的 sidecar 落点。
#
# 事故（2026-11-30 `just desktop-rust-check` 首次进 CI 即失败，两端同时）：
#   tauri-build 把 externalBin 复制到 `<target>/<profile>/build/yi-agent`，
#   与 workspace `yi-agent` crate 的 build-script 目录同名，`fs::remove_file`
#   对目录在 macOS 上 EPERM → build script panic。
#
# 这个测试用假 cargo 模拟 tauri-build 的两种副作用，断言：
#   a. cargo 启动时落点已不存在（否则 tauri-build 会 panic）
#   b. cargo 退出后落点被再次清掉（否则下一次 cargo 会报 Not a directory）
#
# 退出码：0 = 通过；1 = 断言失败。
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/test-tauri-rust.sh"
[ -f "$SCRIPT" ] || { echo "FAIL: missing $SCRIPT" >&2; exit 1; }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
TARGET="$TMP/target"
mkdir -p "$TARGET/debug/build/yi-agent/14e8ad4d/out"   # 事故现场：目录已存在

FAKE="$TMP/fake-cargo"
cat > "$FAKE" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
dest_dir="${CARGO_TARGET_DIR:-}/debug/build"
# (a) 进入 cargo 时两个落点都必须已经被清掉，否则 tauri-build 会 panic。
for name in yi-agent yi-agent.exe; do
  d="$dest_dir/$name"
  if [ -e "$d" ] || [ -L "$d" ]; then
    echo "FAIL: sidecar dest still present when cargo started: $d" >&2
    exit 9
  fi
done
# 模拟 tauri-build 的副作用：把 sidecar 写成**文件**（Windows 上带 .exe）。
mkdir -p "$dest_dir"
for name in yi-agent yi-agent.exe; do
  printf 'sidecar' > "$dest_dir/$name"
done
EOF
chmod +x "$FAKE"

rc=0
CARGO_TARGET_DIR="$TARGET" DESKTOP_TAURI_CARGO_BIN="$FAKE" \
  bash "$SCRIPT" >/dev/null 2>"$TMP/err" || rc=$?

fails=0
ok()  { printf 'ok   - %s\n' "$*"; }
bad() { printf 'FAIL - %s\n' "$*" >&2; fails=$((fails + 1)); }

if [ "$rc" -eq 0 ]; then
  ok "test-tauri-rust.sh exits 0 with a fake cargo"
else
  bad "test-tauri-rust.sh exited $rc (see below)"
  sed -n '1,20p' "$TMP/err" >&2 || true
fi

if [ -e "$TARGET/debug/build/yi-agent" ] || [ -L "$TARGET/debug/build/yi-agent" ]; then
  bad "sidecar dest left behind after cargo exited (next cargo would fail with ENOTDIR)"
else
  ok "sidecar dest is cleared again after cargo exits"
fi

if [ -e "$TARGET/debug/build/yi-agent.exe" ] || [ -L "$TARGET/debug/build/yi-agent.exe" ]; then
  bad "Windows .exe sidecar dest left behind after cargo exited"
else
  ok "Windows .exe sidecar dest is cleared again after cargo exits"
fi

# 事故现场的目录内容也应被清掉（不能只删一部分）。
if [ -d "$TARGET/debug/build/yi-agent/14e8ad4d" ]; then
  bad "stale build/yi-agent/<hash> tree survived"
else
  ok "stale build/yi-agent/<hash> tree was removed"
fi

if [ "$fails" != 0 ]; then
  printf '\n%d check(s) failed\n' "$fails" >&2
  exit 1
fi
echo "all test-tauri-rust sidecar-dest wiring checks passed"
