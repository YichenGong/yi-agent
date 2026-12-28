#!/usr/bin/env bash
# dep-gates.sh 的行为自测（不调用真实 cargo / 网络）。
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET="$SCRIPT_DIR/dep-gates.sh"

pass=0
fail=0
ok() { printf 'ok   - %s\n' "$1"; pass=$((pass + 1)); }
no() { printf 'FAIL - %s\n' "$1" >&2; fail=$((fail + 1)); }

if ! TMP="$(mktemp -d)"; then printf 'error: mktemp -d failed\n' >&2; exit 1; fi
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

# 12. 真实 git 仓库（从 yi-agent-rs 子目录运行）：仓库根下的 tracked 改动必须可见。
#     背景：旧实现所有 git 命令都按 cwd 作用域，从 yi-agent-rs/ 里看不到 scripts/audit-deps.sh。
DG_GIT1="$TMP/dg-git1"
mkdir -p "$DG_GIT1/yi-agent-rs/scripts" "$DG_GIT1/scripts"
cp "$TARGET" "$SCRIPT_DIR/lib-git-diff.sh" "$DG_GIT1/yi-agent-rs/scripts/"
printf 'tracked\n' >"$DG_GIT1/yi-agent-rs/keep.txt"
printf '#!/usr/bin/env bash\nexit 0\n' >"$DG_GIT1/scripts/audit-deps.sh"
git -C "$DG_GIT1" init -q
git -C "$DG_GIT1" add -A
git -C "$DG_GIT1" -c user.email=dep-gates@example.com -c user.name=dep-gates \
  -c commit.gpgsign=false commit -q -m init
printf '#!/usr/bin/env bash\nexit 1\n' >"$DG_GIT1/scripts/audit-deps.sh"
log_dg1="$TMP/log-dg-git1.txt"
: >"$log_dg1"
out_dg1="$(cd "$DG_GIT1/yi-agent-rs" && env -u CI -u GITHUB_ACTIONS -u GITLAB_CI -u YI_FORCE_DEP_GATES \
  PATH="$TMP:$PATH" FAKE_JUST_LOG="$log_dg1" bash "$DG_GIT1/yi-agent-rs/scripts/dep-gates.sh" 2>&1)"
rc_dg1=$?
ran_dg1="$(tr '\n' ',' <"$log_dg1" | sed 's/,$//')"
if [ "$rc_dg1" -eq 0 ] && [ "$ran_dg1" = "msrv-check,audit" ]; then
  ok "real git: tracked repo-root scripts/audit-deps.sh visible from yi-agent-rs cwd"
else
  no "real git: tracked repo-root scripts/audit-deps.sh (rc=$rc_dg1 ran='$ran_dg1' out=$out_dg1)"
fi

# 13. 真实 git 仓库（从 yi-agent-rs 子目录运行）：仓库根下的 untracked 文件必须可见。
DG_GIT2="$TMP/dg-git2"
mkdir -p "$DG_GIT2/yi-agent-rs/scripts" "$DG_GIT2/.cargo"
cp "$TARGET" "$SCRIPT_DIR/lib-git-diff.sh" "$DG_GIT2/yi-agent-rs/scripts/"
printf 'tracked\n' >"$DG_GIT2/yi-agent-rs/keep.txt"
git -C "$DG_GIT2" init -q
git -C "$DG_GIT2" add -A
git -C "$DG_GIT2" -c user.email=dep-gates@example.com -c user.name=dep-gates \
  -c commit.gpgsign=false commit -q -m init
printf '[advisories]\n' >"$DG_GIT2/.cargo/audit.toml"
log_dg2="$TMP/log-dg-git2.txt"
: >"$log_dg2"
out_dg2="$(cd "$DG_GIT2/yi-agent-rs" && env -u CI -u GITHUB_ACTIONS -u GITLAB_CI -u YI_FORCE_DEP_GATES \
  PATH="$TMP:$PATH" FAKE_JUST_LOG="$log_dg2" bash "$DG_GIT2/yi-agent-rs/scripts/dep-gates.sh" 2>&1)"
rc_dg2=$?
ran_dg2="$(tr '\n' ',' <"$log_dg2" | sed 's/,$//')"
if [ "$rc_dg2" -eq 0 ] && [ "$ran_dg2" = "msrv-check,audit" ]; then
  ok "real git: untracked repo-root .cargo/audit.toml visible from yi-agent-rs cwd"
else
  no "real git: untracked repo-root .cargo/audit.toml (rc=$rc_dg2 ran='$ran_dg2' out=$out_dg2)"
fi

printf '\n%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
