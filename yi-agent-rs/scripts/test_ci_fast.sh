#!/usr/bin/env bash
# ci-fast.sh 的路径分类与回退分支自测（使用假 rustfmt/cargo/just，不真正编译）。
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET="$SCRIPT_DIR/ci-fast.sh"

pass=0
fail=0
ok() { printf 'ok   - %s\n' "$1"; pass=$((pass + 1)); }
no() { printf 'FAIL - %s\n' "$1" >&2; fail=$((fail + 1)); }

if ! TMP="$(mktemp -d)"; then printf 'error: mktemp -d failed\n' >&2; exit 1; fi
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

# 2b. nextest 必须经 test-tiers.sh run 调用（保留 -E rdeps(...) 参数，且能解释 exit 4）
log_nx="$TMP/calls-nextest.txt"
: >"$log_nx"
out_nx="$(cd "$REPO_ROOT/yi-agent-rs" && \
  PATH="$TMP/bin:$PATH" \
  FAKE_CALL_LOG="$log_nx" \
  WORKSPACE_CRATES="yi-agent-core yi-agent-tools yi-agent" \
  FAKE_DIFF=$'yi-agent-rs/crates/yi-agent-core/src/lib.rs' \
  bash "$TARGET" 2>&1)"
rc_nx=$?
calls_nx="$(cat "$log_nx")"
if [ "$rc_nx" -eq 0 ] \
  && printf '%s' "$calls_nx" | grep -qF "cargo nextest run --all-features --profile ci -E rdeps(yi-agent-core)"; then
  ok "nextest runs via test-tiers.sh run with rdeps expression"
else
  no "nextest runs via test-tiers.sh run (rc=$rc_nx; calls=[$calls_nx]; out=[$out_nx])"
fi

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

# 5b. Tauri .rs（desktop/src-tauri，edition 2021）与 workspace .rs（edition 2024）
#     必须分组做 rustfmt --check，避免用 2024 规则误报 2021 crate。
log_t2="$TMP/calls-tauri-editions.txt"
: >"$log_t2"
out_t2="$(cd "$REPO_ROOT/yi-agent-rs" && \
  PATH="$TMP/bin:$PATH" \
  FAKE_CALL_LOG="$log_t2" \
  WORKSPACE_CRATES="yi-agent-core yi-agent-tools yi-agent" \
  FAKE_DIFF=$'yi-agent-rs/crates/yi-agent-core/src/lib.rs\ndesktop/src-tauri/src/lib.rs' \
  bash "$TARGET" 2>&1)"
rc_t2=$?
calls_t2="$(cat "$log_t2")"
tauri_line="$(printf '%s\n' "$calls_t2" | grep -F "rustfmt --edition 2021 --check" || true)"
ws_line="$(printf '%s\n' "$calls_t2" | grep -F "rustfmt --edition 2024 --check" || true)"
if [ "$rc_t2" -eq 0 ] \
  && printf '%s' "$tauri_line" | grep -qF "desktop/src-tauri/src/lib.rs" \
  && ! printf '%s' "$tauri_line" | grep -qF "yi-agent-core/src/lib.rs" \
  && printf '%s' "$ws_line" | grep -qF "yi-agent-core/src/lib.rs" \
  && ! printf '%s' "$ws_line" | grep -qF "desktop/src-tauri/src/lib.rs"; then
  ok "tauri .rs checked with edition 2021, workspace .rs with edition 2024"
else
  no "tauri .rs checked with edition 2021 (rc=$rc_t2; calls=[$calls_t2]; out=[$out_t2])"
fi

# 6. 真实 git 仓库（不注入 FAKE_DIFF）：untracked 文件必须按仓库根解析。
#    背景：旧实现从 yi-agent-rs/ 里跑 `git ls-files --others`，拿到的是 cwd 相对路径，
#    于是未跟踪的 .rs 文件匹配不到 $REPO_ROOT/$p 而不进 rustfmt，
#    yi-agent-rs/ 下的未跟踪文件也匹配不到 yi-agent-rs/* 而不回退全仓 lint + test。
GITREPO="$TMP/gitrepo"
mkdir -p "$GITREPO/yi-agent-rs/scripts" "$GITREPO/yi-agent-rs/crates/yi-agent-core/src"
cp "$TARGET" "$SCRIPT_DIR/test-tiers.sh" "$SCRIPT_DIR/lib-git-diff.sh" "$GITREPO/yi-agent-rs/scripts/"
printf 'tracked\n' >"$GITREPO/yi-agent-rs/keep.txt"
git -C "$GITREPO" init -q
git -C "$GITREPO" add -A
git -C "$GITREPO" -c user.email=ci-fast@example.com -c user.name=ci-fast \
  -c commit.gpgsign=false commit -q -m init
printf 'fn main() {}\n' >"$GITREPO/yi-agent-rs/crates/yi-agent-core/src/untracked.rs"
printf 'probe\n' >"$GITREPO/yi-agent-rs/unmapped-probe.txt"

gitlog="$TMP/calls-real-git.txt"
: >"$gitlog"
gitout="$(cd "$GITREPO/yi-agent-rs" && \
  PATH="$TMP/bin:$PATH" \
  FAKE_CALL_LOG="$gitlog" \
  WORKSPACE_CRATES="yi-agent-core yi-agent-tools yi-agent" \
  bash "$GITREPO/yi-agent-rs/scripts/ci-fast.sh" 2>&1)"
gitrc=$?
gitcalls="$(cat "$gitlog")"
if [ "$gitrc" -eq 0 ] \
  && printf '%s' "$gitcalls" | grep -qF "rustfmt --edition 2024 --check" \
  && printf '%s' "$gitcalls" | grep -qF "untracked.rs" \
  && printf '%s' "$gitcalls" | grep -qF "just test"; then
  ok "real git: untracked files resolved from repo root (rustfmt + full fallback)"
else
  no "real git: untracked files resolved from repo root (rc=$gitrc; calls=[$gitcalls]; out=[$gitout])"
fi

# 7. 真实 git 仓库：仓库根下（yi-agent-rs 之外）的未跟踪文件必须可见。
#    背景：just 的 cwd 是 yi-agent-rs/，旧实现的 git 命令不带 -C 仓库根，
#    从子目录跑时 `git ls-files --others` 看不到仓库根下的文件，
#    于是 desktop/ 改动被当成空 diff 而不打印提示。
GITREPO2="$TMP/gitrepo-root"
mkdir -p "$GITREPO2/yi-agent-rs/scripts" "$GITREPO2/desktop/src"
cp "$TARGET" "$SCRIPT_DIR/test-tiers.sh" "$SCRIPT_DIR/lib-git-diff.sh" "$GITREPO2/yi-agent-rs/scripts/"
printf 'tracked\n' >"$GITREPO2/yi-agent-rs/keep.txt"
git -C "$GITREPO2" init -q
git -C "$GITREPO2" add -A
git -C "$GITREPO2" -c user.email=ci-fast@example.com -c user.name=ci-fast \
  -c commit.gpgsign=false commit -q -m init
printf 'export default function App() { return null; }\n' >"$GITREPO2/desktop/src/App.tsx"

gitlog2="$TMP/calls-real-git-root.txt"
: >"$gitlog2"
gitout2="$(cd "$GITREPO2/yi-agent-rs" && \
  PATH="$TMP/bin:$PATH" \
  FAKE_CALL_LOG="$gitlog2" \
  WORKSPACE_CRATES="yi-agent-core yi-agent-tools yi-agent" \
  bash "$GITREPO2/yi-agent-rs/scripts/ci-fast.sh" 2>&1)"
gitrc2=$?
if [ "$gitrc2" -eq 0 ] \
  && printf '%s' "$gitout2" | grep -qF "note: desktop/ files changed" \
  && ! printf '%s' "$gitout2" | grep -qF "empty diff"; then
  ok "real git: repo-root desktop file visible from yi-agent-rs cwd"
else
  no "real git: repo-root desktop file visible from yi-agent-rs cwd (rc=$gitrc2; out=[$gitout2])"
fi

printf '\n%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
