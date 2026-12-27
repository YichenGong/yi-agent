# Local CI Speedup Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Cut local development verification time from 5-8 minutes to 15-30 seconds (`just ci-fast`) and full merge-gate `just ci` by 3x+ without weakening any remote CI or merge-time quality gate.

**Architecture:** Introduce a three-tier gate model (`just ci-fast` for in-branch task commits, optimized `just ci` for merge/CI with deduplicated builds, parallelized bash checks, and conditional dependency gates, plus `just ci-full` to force all gates), paired with targeted Cargo profile tuning (`opt-level = 2` for image/compression deps, `line-tables-only` for `[profile.test]`) and split `nextest` spawn groups. All shell-based gating logic lives in standalone scripts under `yi-agent-rs/scripts/` with deterministic mock-driven self-tests.

**Tech Stack:** Bash (POSIX/macOS/Linux compatible), `just`, Cargo profiles, `cargo-nextest`, `git`.

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-12-27-local-ci-speedup-design.md`
- Never break existing recipe names in `yi-agent-rs/justfile` (must remain 100% compatible with `scripts/test_nightly_workflow.sh`).
- Remote CI (`CI`, `GITHUB_ACTIONS`, or `GITLAB_CI` non-empty and not `0`) MUST always execute `msrv-check` and `audit` unconditionally.
- Do NOT add `rustc-wrapper = "sccache"` into repository config files; `sccache` remains an optional host-level setting documented in `docs/dev-ops.md`.
- Do NOT modify Rust business logic, do NOT merge the 68 integration test files, do NOT alter timeout contract tests, and do NOT modify `.github/workflows/*.yml` or `.gitlab-ci.yml`.
- All new bash scripts must be `chmod +x` and pass deterministic self-tests without touching network or real `cargo` during self-tests.

---

### Task 1: Cargo Profile Tuning & Split `spawn-heavy` Test Groups

**Files:**
- Modify: `yi-agent-rs/Cargo.toml:140-143`
- Modify: `yi-agent-rs/.config/nextest.toml:63-98`

**Interfaces:**
- Consumes: Existing `[profile.dev]` in `yi-agent-rs/Cargo.toml` and `[test-groups.spawn-heavy]` in `yi-agent-rs/.config/nextest.toml`.
- Produces: Optimized `[profile.dev.package.*]` for `image`/`png`/`flate2`/`miniz_oxide`/`zune-jpeg`, `[profile.test] debug = "line-tables-only"`, and two independent `max-threads = 1` test groups (`spawn-supervisor`, `spawn-kanban-liveness`).

- [ ] **Step 1: Verify current baseline timing of `view_image` slowest test**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-tools view_image_omits_image_with_note_when_budget_unreachable
```
Expected: PASS (typically 10-31s under unoptimized dev dependencies).

- [ ] **Step 2: Update `yi-agent-rs/Cargo.toml` with targeted dep opt-level and `[profile.test]`**

Append the following right after `[profile.dev]` (`split-debuginfo = "packed"`) at the end of `yi-agent-rs/Cargo.toml`:

```toml
# 仅对测试二进制降为行号表：保留 panic backtrace 精确文件与行号，
# 同时共享 target/debug/ 不额外占用第二套 target 目录，且不降级
# [profile.dev] 的完整 DWARF（cargo build + lldb 调试体验不变）。
[profile.test]
debug = "line-tables-only"

# 图片与压缩依赖在 opt-level = 0 下会导致 view_image / image_downscale 单测
# 单条耗时 13~31s；只优化这 5 个低频变动第三方依赖，不拖慢业务 crate 增量编译。
[profile.dev.package.image]
opt-level = 2
[profile.dev.package.png]
opt-level = 2
[profile.dev.package.flate2]
opt-level = 2
[profile.dev.package.miniz_oxide]
opt-level = 2
[profile.dev.package.zune-jpeg]
opt-level = 2
```

- [ ] **Step 3: Update `yi-agent-rs/.config/nextest.toml` to split `spawn-heavy` and remove stale override**

Replace lines 63-98 in `yi-agent-rs/.config/nextest.toml` (from `[test-groups.spawn-heavy]` through the `side_second_turn_is_accepted_after_the_first_completes` override) with:

```toml
# 拆成两个独立 max-threads = 1 组：各自内部严格串行防止 fork 调度延迟假红，
# 两组之间并行执行，将串行关键路径从 47.7s 压缩到 28.5s。
[test-groups.spawn-supervisor]
max-threads = 1

[test-groups.spawn-kanban-liveness]
max-threads = 1

[[profile.default.overrides]]
filter = 'binary_id(yi-agent-supervisors::supervisor)'
test-group = 'spawn-supervisor'

# `kanban_daemon_liveness`：8 条测试各 fork 真实 CLI 子进程，在 5s 的
# `STARTUP_BUDGET` 内等它打出 `daemon probe loop starting`。组内串行防调度假红。
[[profile.default.overrides]]
filter = 'binary_id(yi-agent::kanban_daemon_liveness)'
test-group = 'spawn-kanban-liveness'
```

- [ ] **Step 4: Verify `view_image` speedup and nextest config validity**

Run:
```bash
cd yi-agent-rs && \
  cargo nextest list --all-features --profile ci -p yi-agent-supervisors >/dev/null && \
  cargo nextest run --all-features -p yi-agent-tools view_image_omits_image_with_note_when_budget_unreachable
```
Expected: No nextest config warnings; `view_image_omits_image_with_note_when_budget_unreachable` passes in `< 2s`.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/Cargo.toml yi-agent-rs/.config/nextest.toml
git commit -m "perf(ci): optimize image dev deps, test debuginfo, and split spawn-heavy groups"
```

---

### Task 2: Conditional Dependency Gates (`dep-gates.sh` + Self-Test)

**Files:**
- Create: `yi-agent-rs/scripts/dep-gates.sh`
- Create: `yi-agent-rs/scripts/test_dep_gates.sh`

**Interfaces:**
- Consumes: `just msrv-check`, `just audit` (or overridable via `DEP_GATES_CMD` in tests), `git` diff, and env vars `CI`, `GITHUB_ACTIONS`, `GITLAB_CI`, `YI_FORCE_DEP_GATES`, `FAKE_DIFF`.
- Produces: `yi-agent-rs/scripts/dep-gates.sh` (exit 0 when skipped or both gates pass; non-zero when a gate fails; conservative fallback to run gates if git diff fails) and `yi-agent-rs/scripts/test_dep_gates.sh`.

- [ ] **Step 1: Write the failing self-test `yi-agent-rs/scripts/test_dep_gates.sh`**

Create `yi-agent-rs/scripts/test_dep_gates.sh`:

```bash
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
```

Make it executable:
```bash
chmod +x yi-agent-rs/scripts/test_dep_gates.sh
```

- [ ] **Step 2: Run self-test to verify it fails**

Run: `bash yi-agent-rs/scripts/test_dep_gates.sh`
Expected: FAIL (because `yi-agent-rs/scripts/dep-gates.sh` does not exist yet).

- [ ] **Step 3: Implement `yi-agent-rs/scripts/dep-gates.sh`**

Create `yi-agent-rs/scripts/dep-gates.sh`:

```bash
#!/usr/bin/env bash
# 依赖类重门禁（msrv-check + audit）的条件触发器。
#
# 规则：
#   1. 远端 CI（CI / GITHUB_ACTIONS / GITLAB_CI）或 YI_FORCE_DEP_GATES 显式开启
#      （非空且不为 "0"）→ 无条件执行。
#   2. 本地环境检查相对基准的变更路径；若触及 Cargo.toml / Cargo.lock /
#      .cargo/audit.toml / check-msrv.sh / audit-deps.sh → 执行。
#   3. 无法读取 git diff 时保守回退为执行，绝不静默跳过门禁。
set -uo pipefail

is_truthy() {
  local v="${1:-}"
  [ -n "$v" ] && [ "$v" != "0" ]
}

run_gates() {
  just msrv-check || return $?
  just audit || return $?
}

if is_truthy "${CI:-}" || is_truthy "${GITHUB_ACTIONS:-}" || is_truthy "${GITLAB_CI:-}" || is_truthy "${YI_FORCE_DEP_GATES:-}"; then
  run_gates
  exit $?
fi

collect_changed_paths() {
  if [ "${FAKE_DIFF+x}" = "x" ]; then
    printf '%s\n' "$FAKE_DIFF"
    return 0
  fi

  if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    return 1
  fi

  local branch base="" tracked="" untracked=""
  branch="$(git rev-parse --abbrev-ref HEAD 2>/dev/null || true)"
  if [ "$branch" != "main" ] && git rev-parse --verify main >/dev/null 2>&1; then
    base="$(git merge-base main HEAD 2>/dev/null || true)"
  elif git rev-parse --verify HEAD~1 >/dev/null 2>&1; then
    base="HEAD~1"
  fi

  if [ -n "$base" ]; then
    tracked="$(git diff --name-only "$base" 2>/dev/null)" || return 1
  else
    tracked="$(git diff --name-only 2>/dev/null)" || return 1
  fi
  untracked="$(git ls-files --others --exclude-standard 2>/dev/null)" || return 1

  printf '%s\n%s\n' "$tracked" "$untracked"
}

matches_dep_file() {
  local p="$1"
  case "$p" in
    Cargo.toml | */Cargo.toml | Cargo.lock | */Cargo.lock | \
    .cargo/audit.toml | */.cargo/audit.toml | \
    yi-agent-rs/scripts/check-msrv.sh | scripts/check-msrv.sh | \
    scripts/audit-deps.sh | */scripts/audit-deps.sh)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

if ! paths="$(collect_changed_paths)"; then
  printf 'dep-gates: unable to read git diff; running msrv-check & audit conservatively\n' >&2
  run_gates
  exit $?
fi

matched=""
while IFS= read -r p; do
  [ -z "$p" ] && continue
  if matches_dep_file "$p"; then
    matched="$p"
    break
  fi
done <<<"$paths"

if [ -n "$matched" ]; then
  printf 'dep-gates: dependency file changed (%s); running msrv-check & audit\n' "$matched"
  run_gates
  exit $?
fi

printf "skip: msrv-check & audit (no Cargo.toml/Cargo.lock/audit changes; run 'just ci-full' to force)\n"
exit 0
```

Make it executable:
```bash
chmod +x yi-agent-rs/scripts/dep-gates.sh
```

- [ ] **Step 4: Run self-test to verify it passes**

Run: `bash yi-agent-rs/scripts/test_dep_gates.sh`
Expected: `14 passed, 0 failed` (exit 0).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/scripts/dep-gates.sh yi-agent-rs/scripts/test_dep_gates.sh
git commit -m "feat(ci): add conditional dependency gate runner dep-gates.sh with self-test"
```

---

### Task 3: Parallel Read-Only Checks Runner (`run-fast-checks.sh` + Self-Test)

**Files:**
- Create: `yi-agent-rs/scripts/run-fast-checks.sh`
- Create: `yi-agent-rs/scripts/test_run_fast_checks.sh`

**Interfaces:**
- Consumes: Recipe list (default 17 read-only check recipes in `yi-agent-rs/justfile`, overridable via `FAST_CHECKS_LIST` for self-tests) and `just <recipe>`.
- Produces: `yi-agent-rs/scripts/run-fast-checks.sh` (runs all checks concurrently, waits on every PID individually, prints full logs for every failed check, exits non-zero if any failed) and `yi-agent-rs/scripts/test_run_fast_checks.sh`.

- [ ] **Step 1: Write the failing self-test `yi-agent-rs/scripts/test_run_fast_checks.sh`**

Create `yi-agent-rs/scripts/test_run_fast_checks.sh`:

```bash
#!/usr/bin/env bash
# run-fast-checks.sh 的行为自测（验证全绿、单项失败、多项失败退出码与日志回显）。
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET="$SCRIPT_DIR/run-fast-checks.sh"

pass=0
fail=0
ok() { printf 'ok   - %s\n' "$1"; pass=$((pass + 1)); }
no() { printf 'FAIL - %s\n' "$1" >&2; fail=$((fail + 1)); }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# 假 just：根据 recipe 名决定成功/失败及输出
cat >"$TMP/just" <<'EOF'
#!/usr/bin/env bash
case "$1" in
  ok-*)
    echo "passed $1"
    exit 0
    ;;
  fail-a)
    echo "boom from fail-a" >&2
    exit 2
    ;;
  fail-b)
    echo "boom from fail-b" >&2
    exit 3
    ;;
  *)
    echo "unexpected recipe $1" >&2
    exit 99
    ;;
esac
EOF
chmod +x "$TMP/just"

# 1. 全绿
out="$(PATH="$TMP:$PATH" FAST_CHECKS_LIST="ok-1 ok-2 ok-3" bash "$TARGET" 2>&1)"
rc=$?
if [ "$rc" -eq 0 ] && printf '%s' "$out" | grep -q "3/3 passed"; then
  ok "all passing checks return 0 with summary"
else
  no "all passing checks (rc=$rc out=$out)"
fi

# 2. 单项失败必须非零并回显失败日志
out="$(PATH="$TMP:$PATH" FAST_CHECKS_LIST="ok-1 fail-a ok-2" bash "$TARGET" 2>&1)"
rc=$?
if [ "$rc" -ne 0 ] && printf '%s' "$out" | grep -q "fail-a" && printf '%s' "$out" | grep -q "boom from fail-a"; then
  ok "single failing check exits non-zero and prints log"
else
  no "single failing check (rc=$rc out=$out)"
fi

# 3. 多项失败必须同时报告全部失败项（不吞错）
out="$(PATH="$TMP:$PATH" FAST_CHECKS_LIST="ok-1 fail-a fail-b ok-2" bash "$TARGET" 2>&1)"
rc=$?
if [ "$rc" -ne 0 ] \
  && printf '%s' "$out" | grep -q "boom from fail-a" \
  && printf '%s' "$out" | grep -q "boom from fail-b"; then
  ok "multiple failing checks report all failures"
else
  no "multiple failing checks (rc=$rc out=$out)"
fi

printf '\n%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
```

Make it executable:
```bash
chmod +x yi-agent-rs/scripts/test_run_fast_checks.sh
```

- [ ] **Step 2: Run self-test to verify it fails**

Run: `bash yi-agent-rs/scripts/test_run_fast_checks.sh`
Expected: FAIL (because `yi-agent-rs/scripts/run-fast-checks.sh` does not exist yet).

- [ ] **Step 3: Implement `yi-agent-rs/scripts/run-fast-checks.sh`**

Create `yi-agent-rs/scripts/run-fast-checks.sh`:

```bash
#!/usr/bin/env bash
# 并行执行所有只读脚本门禁，逐 PID 收集退出码并完整回显失败日志。
set -uo pipefail

DEFAULT_CHECKS=(
  secret-check
  npm-version-check
  homebrew-formula-check
  ios-version-check
  release-env-check
  tag-gate-check
  build-env-check
  release-targets-check-test
  model-setup-docs-check
  desktop-target-dir-check
  tauri-sidecar-dest-check
  rebuild-install-check
  nightly-workflow-check
  audit-deps-check
  reclaim-check
  affected-check
  dep-gates-check
)

checks=()
if [ -n "${FAST_CHECKS_LIST:-}" ]; then
  # shellcheck disable=SC2206
  checks=(${FAST_CHECKS_LIST})
else
  checks=("${DEFAULT_CHECKS[@]}")
fi

if [ "${#checks[@]}" -eq 0 ]; then
  printf 'error: fast-checks list is empty\n' >&2
  exit 1
fi

log_dir="$(mktemp -d)"
trap 'rm -rf "$log_dir"' EXIT

start_ts="$(date +%s)"
pids=()
for name in "${checks[@]}"; do
  just "$name" >"$log_dir/$name.log" 2>&1 &
  pids+=("$!")
done

failed_names=()
failed_rcs=()
total="${#checks[@]}"
idx=0
while [ "$idx" -lt "$total" ]; do
  name="${checks[$idx]}"
  pid="${pids[$idx]}"
  if wait "$pid"; then
    :
  else
    rc=$?
    failed_names+=("$name")
    failed_rcs+=("$rc")
  fi
  idx=$((idx + 1))
done

end_ts="$(date +%s)"
elapsed=$((end_ts - start_ts))

if [ "${#failed_names[@]}" -eq 0 ]; then
  printf 'fast-checks: %d/%d passed in %ds\n' "$total" "$total" "$elapsed"
  exit 0
fi

printf 'fast-checks: %d/%d FAILED in %ds\n' "${#failed_names[@]}" "$total" "$elapsed" >&2
idx=0
while [ "$idx" -lt "${#failed_names[@]}" ]; do
  name="${failed_names[$idx]}"
  rc="${failed_rcs[$idx]}"
  printf '\n=== FAIL: %s (exit %d) ===\n' "$name" "$rc" >&2
  cat "$log_dir/$name.log" >&2
  idx=$((idx + 1))
done
exit 1
```

Make it executable:
```bash
chmod +x yi-agent-rs/scripts/run-fast-checks.sh
```

- [ ] **Step 4: Run self-test to verify it passes**

Run: `bash yi-agent-rs/scripts/test_run_fast_checks.sh`
Expected: `3 passed, 0 failed` (exit 0).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/scripts/run-fast-checks.sh yi-agent-rs/scripts/test_run_fast_checks.sh
git commit -m "feat(ci): add parallel read-only check runner run-fast-checks.sh with self-test"
```

---

### Task 4: Incremental Fast Gate (`ci-fast.sh` + Self-Test)

**Files:**
- Create: `yi-agent-rs/scripts/ci-fast.sh`
- Create: `yi-agent-rs/scripts/test_ci_fast.sh`

**Interfaces:**
- Consumes: `yi-agent-rs/scripts/test-tiers.sh` (`map`, `run`, `concurrency`), `rustfmt`, `cargo clippy`, `just secret-check`, `just test`. Supports `FAKE_DIFF` and `WORKSPACE_CRATES` env vars for deterministic self-testing.
- Produces: `yi-agent-rs/scripts/ci-fast.sh [since]` and `yi-agent-rs/scripts/test_ci_fast.sh`.

- [ ] **Step 1: Write the failing self-test `yi-agent-rs/scripts/test_ci_fast.sh`**

Create `yi-agent-rs/scripts/test_ci_fast.sh`:

```bash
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
```

Make it executable:
```bash
chmod +x yi-agent-rs/scripts/test_ci_fast.sh
```

- [ ] **Step 2: Run self-test to verify it fails**

Run: `bash yi-agent-rs/scripts/test_ci_fast.sh`
Expected: FAIL (because `yi-agent-rs/scripts/ci-fast.sh` does not exist yet).

- [ ] **Step 3: Implement `yi-agent-rs/scripts/ci-fast.sh`**

Create `yi-agent-rs/scripts/ci-fast.sh`:

```bash
#!/usr/bin/env bash
# 分支内快速提交门禁（just ci-fast）：
#   1. 增量 rustfmt（仅检查本次 diff 中存在的 .rs 文件）
#   2. 增量 clippy（受影响 crate 用 -p，触及 yi-agent-rs/ 下未映射文件时回退全仓）
#   3. 增量测试（nextest rdeps()，触及 yi-agent-rs/ 下未映射文件时回退 just test）
#   4. secret-check（始终执行）
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TIERS="$SCRIPT_DIR/test-tiers.sh"
SINCE="${1:-}"

collect_paths() {
  if [ "${FAKE_DIFF+x}" = "x" ]; then
    printf '%s\n' "$FAKE_DIFF"
    return 0
  fi
  local ref="$SINCE"
  if [ -z "$ref" ] && git rev-parse --verify main >/dev/null 2>&1; then
    ref="$(git merge-base main HEAD 2>/dev/null || true)"
  fi
  local tracked untracked
  if [ -n "$ref" ]; then
    tracked="$(git diff --name-only "$ref")" || return 1
  else
    tracked="$(git diff --name-only)" || return 1
  fi
  untracked="$(git ls-files --others --exclude-standard)" || return 1
  printf '%s\n%s\n' "$tracked" "$untracked" | sed '/^$/d' | sort -u
}

if ! paths="$(collect_paths)"; then
  printf 'error: ci-fast could not read changed paths from git\n' >&2
  exit 1
fi

if [ -z "$(printf '%s\n' "$paths" | sed '/^$/d')" ]; then
  printf 'ci-fast: empty diff; running secret-check only (pass base ref, e.g. `just ci-fast HEAD~1`)\n'
  just secret-check
  exit $?
fi

# 1. 增量 rustfmt（只查实际存在的 .rs 文件）
rs_files=()
while IFS= read -r p; do
  [ -z "$p" ] && continue
  case "$p" in
    *.rs)
      if [ -f "$REPO_ROOT/$p" ]; then
        rs_files+=("$REPO_ROOT/$p")
      fi
      ;;
  esac
done <<<"$paths"

if [ "${#rs_files[@]}" -gt 0 ]; then
  printf 'ci-fast: rustfmt --check (%d file(s))\n' "${#rs_files[@]}"
  rustfmt --edition 2024 --check "${rs_files[@]}" || exit $?
else
  printf 'ci-fast: skip rustfmt (no .rs changes)\n'
fi

# 2. 用 test-tiers.sh map 分类路径
if ! mapped_out="$(printf '%s\n' "$paths" | bash "$TIERS" map)"; then
  printf 'error: ci-fast could not classify changed paths\n' >&2
  exit 1
fi

mapped="$(printf '%s\n' "$mapped_out" | sed -n 's/^MAPPED: //p')"
unmapped="$(printf '%s\n' "$mapped_out" | sed -n 's/^UNMAPPED: //p')"
docs="$(printf '%s\n' "$mapped_out" | sed -n 's/^DOCS: //p')"

has_rust_unmapped=0
has_desktop_unmapped=0
for u in $unmapped; do
  case "$u" in
    yi-agent-rs/*) has_rust_unmapped=1 ;;
    desktop/*) has_desktop_unmapped=1 ;;
  esac
done

# 3. 决定 clippy 与测试范围
if [ "$has_rust_unmapped" -eq 1 ]; then
  printf 'ci-fast: unmapped file under yi-agent-rs/; falling back to full lint + test\n'
  cargo clippy --all-targets --all-features -- -D warnings || exit $?
  just test || exit $?
elif [ -n "$mapped" ]; then
  clippy_args=()
  expr=""
  for c in $mapped; do
    clippy_args+=(-p "$c")
    [ -n "$expr" ] && expr="$expr | "
    expr="${expr}rdeps($c)"
  done
  printf 'ci-fast: clippy (%s)\n' "$mapped"
  cargo clippy --all-targets --all-features "${clippy_args[@]}" -- -D warnings || exit $?
  printf "ci-fast: nextest -E '%s'\n" "$expr"
  bash "$TIERS" concurrency
  cargo nextest run --all-features --profile ci -E "$expr" || exit $?
elif [ -n "$docs" ] && [ -z "$unmapped" ]; then
  printf 'ci-fast: docs-only change; skipping clippy and rust tests\n'
else
  printf 'ci-fast: no Rust workspace changes; skipping clippy and rust tests\n'
fi

if [ "$has_desktop_unmapped" -eq 1 ]; then
  printf 'note: desktop/ files changed; remember to run `just desktop-check`\n'
fi

# 4. 始终跑 secret-check
just secret-check || exit $?
printf 'CI fast passed\n'
```

Make it executable:
```bash
chmod +x yi-agent-rs/scripts/ci-fast.sh
```

- [ ] **Step 4: Run self-test to verify it passes**

Run: `bash yi-agent-rs/scripts/test_ci_fast.sh`
Expected: `5 passed, 0 failed` (exit 0).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/scripts/ci-fast.sh yi-agent-rs/scripts/test_ci_fast.sh
git commit -m "feat(ci): add incremental ci-fast.sh gate script with self-test"
```

---

### Task 5: Wire New Gates & Deduplication into `yi-agent-rs/justfile`

**Files:**
- Modify: `yi-agent-rs/justfile:66-70`, `yi-agent-rs/justfile:255-260`, `yi-agent-rs/justfile:316-322`
- Modify: `yi-agent-rs/scripts/run-fast-checks.sh` (add `ci-fast-check` and `fast-checks-check` if not already listed)

**Interfaces:**
- Consumes: `scripts/ci-fast.sh`, `scripts/dep-gates.sh`, `scripts/run-fast-checks.sh`, `scripts/test_dep_gates.sh`, `scripts/test_run_fast_checks.sh`, `scripts/test_ci_fast.sh`.
- Produces: Updated `build` (`--all-features`), `bindings-diff-check`, `dep-gates`, `dep-gates-check`, `fast-checks`, `fast-checks-check`, `ci-fast-check`, `ci-fast`, optimized `ci`, and `ci-full`. All existing recipe names preserved.

- [ ] **Step 1: Add `ci-fast-check` and `fast-checks-check` to `DEFAULT_CHECKS` in `yi-agent-rs/scripts/run-fast-checks.sh`**

Update `DEFAULT_CHECKS` in `yi-agent-rs/scripts/run-fast-checks.sh` to include:
```bash
  dep-gates-check
  ci-fast-check
  fast-checks-check
```
so all three new self-tests run automatically inside `fast-checks`.

- [ ] **Step 2: Update `yi-agent-rs/justfile`**

Make the following exact changes in `yi-agent-rs/justfile`:

1. Update `build` (around line 67) to unify `--all-features`:
```just
# 构建（debug；统一 --all-features，与 lint/test 共享编译缓存，避免二次重编）
build:
    cargo build --workspace --all-features
```

2. Add `bindings-diff-check` right below `bindings-check` (around line 320):
```just
# 仅核对生成物无漂移（供 ci: 复用前置 `just test` 跑完 71 条 export_bindings 的结果）。
bindings-diff-check:
    git diff --exit-code -- ../desktop/src/lib/generated
```

3. Replace the `ci:` recipe (around lines 256-259) and add `dep-gates`, `dep-gates-check`, `fast-checks`, `fast-checks-check`, `ci-fast-check`, `ci-fast`, and `ci-full`:
```just
# 依赖类重门禁（msrv-check + audit）：本地仅在 Cargo.toml/Cargo.lock/audit 相关改动时触发，
# 远端 CI 或 YI_FORCE_DEP_GATES=1 时无条件执行。
dep-gates:
    bash scripts/dep-gates.sh

dep-gates-check:
    bash scripts/test_dep_gates.sh

# 并行执行全部只读脚本门禁（单跑调试仍可调用各自独立 recipe）。
fast-checks:
    bash scripts/run-fast-checks.sh

fast-checks-check:
    bash scripts/test_run_fast_checks.sh

ci-fast-check:
    bash scripts/test_ci_fast.sh

# 分支内快速提交门禁：增量 fmt + 定向 clippy + test-affected + secret-check。
ci-fast since="":
    bash scripts/ci-fast.sh "{{since}}"

# 合并前/合并后/远端 CI 统一入口（已去重 build/bindings/eval-baseline，并并行化只读脚本）。
ci: fmt-check lint test build bindings-diff-check fast-checks dep-gates
    @echo "CI passed"
    bash scripts/auto-reclaim-main.sh

# 无条件强制跑完整门禁（含 msrv-check 与 audit），供发版前或手动全检使用。
ci-full:
    YI_FORCE_DEP_GATES=1 just ci
```

- [ ] **Step 3: Verify `nightly-workflow-check`, `fast-checks`, and `dep-gates`**

Run:
```bash
cd yi-agent-rs && \
  just nightly-workflow-check && \
  just fast-checks && \
  just dep-gates
```
Expected:
- `nightly-workflow-check`: 0 failed (all recipe names preserved);
- `fast-checks`: `19/19 passed` in `<= 3s`;
- `dep-gates`: skips with clear message (or runs if `Cargo.toml` is in diff).

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/justfile yi-agent-rs/scripts/run-fast-checks.sh
git commit -m "feat(ci): wire ci-fast, ci-full, parallel fast-checks, and deduplicated ci into justfile"
```

---

### Task 6: Documentation (`CLAUDE.md` & `docs/dev-ops.md`) & End-to-End Verification

**Files:**
- Modify: `CLAUDE.md:22-45`
- Modify: `docs/dev-ops.md` (append `sccache` section)

**Interfaces:**
- Consumes: `just ci-fast`, `just ci`, `just ci-full` from Task 5.
- Produces: Updated project rules in `CLAUDE.md` and optional host `sccache` setup guide in `docs/dev-ops.md`, plus measured verification evidence.

- [ ] **Step 1: Update `CLAUDE.md` Commit & CI rules and Quick Reference table**

In `CLAUDE.md`, update the 「Commit 与 CI 规范」 bullet and 「测试与构建速查」 table:
- Branch / Task commits: run `cargo fmt --all` and `just ci-fast` (incremental fmt + scoped clippy + `test-affected` + `secret-check`).
- Before merging to `main` (final worktree check) and after merging to `main`: run `just ci` (`msrv-check` & `audit` auto-trigger when `Cargo.toml`/`Cargo.lock` changed; remote CI always runs them; force all with `just ci-full`).
- Add `just ci-fast` and `just ci-full` rows to the 「测试与构建速查」 table.

- [ ] **Step 2: Add optional `sccache` guide to `docs/dev-ops.md`**

Append a new section `## 跨 worktree 共享编译缓存（可选 sccache）` to `docs/dev-ops.md` documenting:
- Why: multiple `.worktrees/kanban/*` directories keep isolated `target/` to avoid `.cargo-lock` contention, so without `sccache` every new worktree cold-compiles third-party crates.
- Host setup (not committed to repo):
  ```bash
  brew install sccache
  ```
  In `~/.cargo/config.toml`:
  ```toml
  [build]
  rustc-wrapper = "sccache"
  ```
  Optional shell env: `export SCCACHE_CACHE_SIZE="30G"`.
- Inspection: `sccache --show-stats`.
- Trade-off note: `sccache` skips caching when `CARGO_INCREMENTAL=1` for workspace crates; set `CARGO_INCREMENTAL=0` in multi-worktree automation if higher cross-worktree cache hit rate is desired, while keeping default incremental builds for single-branch iteration.

- [ ] **Step 3: Run full end-to-end verification and record measured timings**

Run:
```bash
cd yi-agent-rs && \
  time just fast-checks && \
  time just ci-fast && \
  time just ci && \
  time just ci-full
```
Expected:
- `just fast-checks`: `19/19 passed` in `<= 3s`;
- `just ci-fast`: PASS in `<= 30s`;
- `just ci`: PASS (skips `msrv-check` & `audit` when no `Cargo.toml`/`Cargo.lock` changed, or runs them when `Cargo.toml` is modified in this branch — verify both by testing `FAKE_DIFF` in `test_dep_gates.sh` and running `just ci-full`);
- `just ci-full`: PASS with 0 test failures and `msrv-check` + `audit` executed.

- [ ] **Step 4: Commit**

```bash
git add CLAUDE.md docs/dev-ops.md
git commit -m "docs(ci): document tiered local CI gates and optional sccache setup"
```
