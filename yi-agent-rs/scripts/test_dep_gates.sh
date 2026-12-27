#!/usr/bin/env bash
# dep-gates.sh 的行为自测（不调用真实 cargo / 网络）。
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET="$SCRIPT_DIR/dep-gates.sh"

pass=0
fail=0
ok() { printf 'ok   - %s\n' "$1"; pass=$((pass + 1)); }
no() { printf 'FAIL - %s\n' "$1" >&2; fail=$((fail + 1)); }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# 假 just：把收到的参数记录到 LOG，默认返回 FAKE_JUST_RC（0）
cat >"$TMP/just" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"${FAKE_JUST_LOG}"
exit "${FAKE_JUST_RC:-0}"
EOF
chmod +x "$TMP/just"

run_case() {
  local name="$1" expect_rc="$2" expect_runs="$3"
  shift 3
  local log="$TMP/log-$pass-$fail.txt"
  : >"$log"
  local out rc
  out="$(env -u CI -u GITHUB_ACTIONS -u GITLAB_CI -u YI_FORCE_DEP_GATES \
    PATH="$TMP:$PATH" FAKE_JUST_LOG="$log" "$@" bash "$TARGET" 2>&1)"
  rc=$?
  local ran
  ran="$(tr '\n' ',' <"$log" | sed 's/,$//')"
  if [ "$rc" -eq "$expect_rc" ] && [ "$ran" = "$expect_runs" ]; then
    ok "$name"
  else
    no "$name (rc=$rc expect=$expect_rc; ran='$ran' expect='$expect_runs'; out=$out)"
  fi
}

# 1. 纯业务代码改动 → 跳过 msrv-check 与 audit
run_case "skips on rust source-only diff" 0 "" \
  FAKE_DIFF=$'yi-agent-rs/crates/yi-agent-core/src/lib.rs\ndocs/README.md'

# 2. 改动根 Cargo.toml → 必须执行
run_case "runs on root Cargo.toml change" 0 "msrv-check,audit" \
  FAKE_DIFF=$'yi-agent-rs/Cargo.toml'

# 3. 改动子 crate Cargo.toml → 必须执行
run_case "runs on member Cargo.toml change" 0 "msrv-check,audit" \
  FAKE_DIFF=$'yi-agent-rs/crates/yi-agent-tools/Cargo.toml'

# 4. 改动 Cargo.lock → 必须执行
run_case "runs on Cargo.lock change" 0 "msrv-check,audit" \
  FAKE_DIFF=$'yi-agent-rs/Cargo.lock'

# 5. 改动 audit.toml → 必须执行
run_case "runs on .cargo/audit.toml change" 0 "msrv-check,audit" \
  FAKE_DIFF=$'yi-agent-rs/.cargo/audit.toml'

# 6. 改动 check-msrv.sh 或 audit-deps.sh → 必须执行
run_case "runs on check-msrv.sh change" 0 "msrv-check,audit" \
  FAKE_DIFF=$'yi-agent-rs/scripts/check-msrv.sh'
run_case "runs on audit-deps.sh change" 0 "msrv-check,audit" \
  FAKE_DIFF=$'scripts/audit-deps.sh'

# 7. CI=1 时即使无依赖改动也强制执行
run_case "CI=1 forces gates on source-only diff" 0 "msrv-check,audit" \
  CI=1 FAKE_DIFF=$'yi-agent-rs/crates/yi-agent-core/src/lib.rs'

# 8. GITHUB_ACTIONS=true / GITLAB_CI=true 同样强制执行
run_case "GITHUB_ACTIONS=true forces gates" 0 "msrv-check,audit" \
  GITHUB_ACTIONS=true FAKE_DIFF=$'docs/README.md'
run_case "GITLAB_CI=true forces gates" 0 "msrv-check,audit" \
  GITLAB_CI=true FAKE_DIFF=$'docs/README.md'

# 9. YI_FORCE_DEP_GATES=1 强制执行；YI_FORCE_DEP_GATES=0 不强制
run_case "YI_FORCE_DEP_GATES=1 forces gates" 0 "msrv-check,audit" \
  YI_FORCE_DEP_GATES=1 FAKE_DIFF=$'docs/README.md'
run_case "YI_FORCE_DEP_GATES=0 does not force" 0 "" \
  YI_FORCE_DEP_GATES=0 FAKE_DIFF=$'docs/README.md'

# 10. 门禁本身失败必须透传非零退出码
run_case "propagates failure exit code" 1 "msrv-check" \
  FAKE_JUST_RC=1 FAKE_DIFF=$'yi-agent-rs/Cargo.lock'

# 11. 无法读取 git diff（非 git 目录且无 FAKE_DIFF）→ 保守回退为必须执行
NON_GIT="$TMP/non-git"
mkdir -p "$NON_GIT"
log_ng="$TMP/log-nongit.txt"
: >"$log_ng"
out_ng="$(cd "$NON_GIT" && env -u CI -u GITHUB_ACTIONS -u GITLAB_CI -u YI_FORCE_DEP_GATES \
  PATH="$TMP:$PATH" FAKE_JUST_LOG="$log_ng" bash "$TARGET" 2>&1)"
rc_ng=$?
ran_ng="$(tr '\n' ',' <"$log_ng" | sed 's/,$//')"
if [ "$rc_ng" -eq 0 ] && [ "$ran_ng" = "msrv-check,audit" ]; then
  ok "falls back to running gates outside git repo"
else
  no "falls back to running gates outside git repo (rc=$rc_ng ran='$ran_ng' out=$out_ng)"
fi

printf '\n%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
