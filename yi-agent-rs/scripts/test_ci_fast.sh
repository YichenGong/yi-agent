#!/usr/bin/env bash
# ci-fast.sh 的路径分类与回退分支自测（使用假 rustfmt/cargo/just，不真正编译）。
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET="$SCRIPT_DIR/ci-fast.sh"

pass=0
fail=0
ok() { printf 'ok   - %s\n' "$1"; pass=$((pass + 1)); }
no() { printf 'FAIL - %s\n' "$1" >&2; fail=$((fail + 1)); }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# 造两个真实存在的假 .rs 文件用于验证增量 rustfmt
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
mkdir -p "$TMP/bin"

for tool in rustfmt cargo just; do
  cat >"$TMP/bin/$tool" <<EOF
#!/usr/bin/env bash
printf '%s %s\n' "$tool" "\$*" >>"\${FAKE_CALL_LOG}"
exit 0
EOF
  chmod +x "$TMP/bin/$tool"
done

run_case() {
  local name="$1" diff_val="$2" must_contain="$3" must_not_contain="$4"
  local log="$TMP/calls-$pass-$fail.txt"
  : >"$log"
  local out rc
  out="$(cd "$REPO_ROOT/yi-agent-rs" && \
    PATH="$TMP/bin:$PATH" \
    FAKE_CALL_LOG="$log" \
    WORKSPACE_CRATES="yi-agent-core yi-agent-tools yi-agent" \
    FAKE_DIFF="$diff_val" \
    bash "$TARGET" 2>&1)"
  rc=$?
  local calls
  calls="$(cat "$log")"
  local bad=0
  if [ "$rc" -ne 0 ]; then bad=1; fi
  if [ -n "$must_contain" ] && ! printf '%s' "$calls" | grep -qF -- "$must_contain"; then bad=1; fi
  if [ -n "$must_not_contain" ] && printf '%s' "$calls" | grep -qF -- "$must_not_contain"; then bad=1; fi
  if [ "$bad" -eq 0 ]; then
    ok "$name"
  else
    no "$name (rc=$rc; calls=[$calls]; out=[$out])"
  fi
}

# 1. 纯文档改动：只跑 secret-check，不跑 clippy 也不跑 nextest
run_case "docs-only skips clippy and tests, runs secret-check" \
  $'docs/dev-ops.md\nCLAUDE.md' \
  "just secret-check" \
  "cargo clippy"

# 2. 单 crate 源码改动：增量 rustfmt + 定向 clippy -p + nextest rdeps + secret-check
run_case "single crate runs scoped clippy and rdeps nextest" \
  $'yi-agent-rs/crates/yi-agent-core/src/lib.rs' \
  "cargo clippy --all-targets --all-features -p yi-agent-core -- -D warnings" \
  "just test"

# 3. 改了 yi-agent-rs/Cargo.toml（yi-agent-rs 内 UNMAPPED）：回退全仓 clippy + just test
run_case "unmapped file inside yi-agent-rs falls back to full clippy and test" \
  $'yi-agent-rs/Cargo.toml' \
  "just test" \
  "rdeps("

# 4. 改了 desktop/ 下文件（yi-agent-rs 外 UNMAPPED）且无 crate 改动：跳过 Rust 编译与测试，只跑 secret-check
run_case "non-rust unmapped file skips rust clippy/test and runs secret-check" \
  $'desktop/src/App.tsx' \
  "just secret-check" \
  "cargo clippy"

# 5. 同时改了 crate + desktop/：对 crate 跑 scoped clippy + rdeps，不回退全仓 just test
run_case "crate + desktop runs scoped rust checks without full workspace fallback" \
  $'yi-agent-rs/crates/yi-agent-tools/src/lib.rs\ndesktop/src/App.tsx' \
  "cargo clippy --all-targets --all-features -p yi-agent-tools -- -D warnings" \
  "just test"

printf '\n%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
