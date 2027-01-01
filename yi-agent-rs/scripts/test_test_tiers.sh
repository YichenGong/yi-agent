#!/usr/bin/env bash
# test-tiers.sh 的自测：判据必须只按「路径前缀」分类。
#
# 为什么值得单独测：这个分类决定了 test-affected 跑哪些 crate。分类写宽了
# 会把 desktop/ 当成 Rust crate 去跑（报错或空跑）；写窄了会静默少测——
# 后者是本设计要消除的失败模式，不会报错，只能靠这里钉住。
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/test-tiers.sh"
[ -x "$SCRIPT" ] || { echo "FAIL: $SCRIPT not executable" >&2; exit 1; }

fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }
pass() { printf 'ok: %s\n' "$*"; }
n=0

# 固定成员列表，避免测试依赖真实 workspace 内容。
export WORKSPACE_CRATES="yi-agent-core yi-agent-flags yi-agent-store"

map() { printf '%s\n' "$@" | "$SCRIPT" map; }

out="$(map 'yi-agent-rs/crates/yi-agent-core/src/a.rs')"
grep -qx 'MAPPED: yi-agent-core' <<<"$out" || { printf '%s\n' "$out" >&2; fail "core src not mapped"; }
n=$((n + 1)); pass "maps crates/<name>/src to <name>"

out="$(map 'yi-agent-rs/crates/yi-agent-flags/tests/b.rs')"
grep -qx 'MAPPED: yi-agent-flags' <<<"$out" || fail "tests/ path not mapped"
n=$((n + 1)); pass "maps crates/<name>/tests to <name>"

out="$(map 'yi-agent-rs/crates/yi-agent-store/Cargo.toml')"
grep -qx 'MAPPED: yi-agent-store' <<<"$out" || fail "manifest path not mapped"
n=$((n + 1)); pass "maps crates/<name>/Cargo.toml to <name>"

# 去重 + 保持出现顺序
out="$(map 'yi-agent-rs/crates/yi-agent-core/src/a.rs' 'yi-agent-rs/crates/yi-agent-core/src/b.rs' 'yi-agent-rs/crates/yi-agent-flags/src/c.rs')"
grep -qx 'MAPPED: yi-agent-core yi-agent-flags' <<<"$out" \
  || { printf '%s\n' "$out" >&2; fail "did not dedupe/order"; }
n=$((n + 1)); pass "dedupes while preserving first-seen order"

out="$(map 'docs/x.md' 'README.md' 'AGENTS.md' 'CLAUDE.md')"
grep -qx 'DOCS: docs/x.md README.md AGENTS.md CLAUDE.md' <<<"$out" || fail "docs not classified"
grep -qx 'MAPPED: ' <<<"$out" || fail "docs wrongly mapped to a crate"
n=$((n + 1)); pass "classifies docs as DOCS, not as crates"

out="$(map 'desktop/src/app.ts' 'plugins/foo.json' 'integrations/x.rs')"
grep -qx 'UNMAPPED: desktop/src/app.ts plugins/foo.json integrations/x.rs' <<<"$out" \
  || { printf '%s\n' "$out" >&2; fail "non-crate paths not classified as unmapped"; }
n=$((n + 1)); pass "classifies non-crate paths as UNMAPPED"

# 关键反例：crates/ 下但不是宵 workspace 成员的目录（已删除的 crate）
out="$(map 'yi-agent-rs/crates/yi-agent-gone/src/a.rs')"
grep -qx 'UNMAPPED: yi-agent-rs/crates/yi-agent-gone/src/a.rs' <<<"$out" \
  || { printf '%s\n' "$out" >&2; fail "deleted crate should be UNMAPPED, not MAPPED"; }
n=$((n + 1)); pass "treats crates/<removed>/ as UNMAPPED, not MAPPED"

# yi-agent-rs/crates 之外的 yi-agent-rs 文件（justfile 等）也是 UNMAPPED
out="$(map 'yi-agent-rs/justfile')"
grep -qx 'UNMAPPED: yi-agent-rs/justfile' <<<"$out" || fail "justfile should be UNMAPPED"
n=$((n + 1)); pass "treats yi-agent-rs/justfile as UNMAPPED"

# 关键反例：读不到成员列表时必须失败退出，不能把全部路径判成 UNMAPPED 后返回 0。
# 这是本设计最危险的静默失败：cargo 不可用 → 一个 crate 都匹配不上 → 少测所有东西。
unset WORKSPACE_CRATES
err="$(env PATH=/usr/bin:/bin "$SCRIPT" map <<<'yi-agent-rs/crates/yi-agent-core/src/a.rs' 2>&1 >/dev/null)"
rc=$?
[ "$rc" -ne 0 ] || { fail "map must fail (not exit 0) when workspace members cannot be read"; }
grep -q 'cargo' <<<"$err" || { printf '%s\n' "$err" >&2; fail "error must mention cargo"; }
n=$((n + 1)); pass "fails loudly when workspace members cannot be read"

# 同上，但 cargo 存在而 metadata 失败（模拟损坏的 manifest）
fakebin="$(mktemp -d)"
trap 'rm -rf "$fakebin"' EXIT
cat >"$fakebin/cargo" <<'SH'
#!/bin/sh
echo "error: failed to read manifest" >&2
exit 101
SH
chmod +x "$fakebin/cargo"
err="$(env PATH="$fakebin:/usr/bin:/bin" "$SCRIPT" map <<<'yi-agent-rs/crates/yi-agent-core/src/a.rs' 2>&1 >/dev/null)"
rc=$?
[ "$rc" -ne 0 ] || { fail "map must fail when cargo metadata fails"; }
grep -q 'cargo metadata failed' <<<"$err" || { printf '%s\n' "$err" >&2; fail "error must mention cargo metadata failure"; }
n=$((n + 1)); pass "fails loudly when cargo metadata fails"

# 同上，但 metadata 成功却报告零个 package（空 workspace / 输出被截断）
cat >"$fakebin/cargo" <<'SH'
#!/bin/sh
echo '{"packages":[]}'
SH
chmod +x "$fakebin/cargo"
err="$(env PATH="$fakebin:/usr/bin:/bin" "$SCRIPT" map <<<'yi-agent-rs/crates/yi-agent-core/src/a.rs' 2>&1 >/dev/null)"
rc=$?
[ "$rc" -ne 0 ] || { fail "map must fail when workspace has no members"; }
grep -q 'no packages' <<<"$err" || { printf '%s\n' "$err" >&2; fail "error must say no packages"; }
n=$((n + 1)); pass "fails loudly when workspace reports no members"

# --- crate 子命令 ---
out="$(WORKSPACE_CRATES="yi-agent-core yi-agent-flags" "$SCRIPT" crate yi-agent-flags 2>&1)"
[ $? -eq 0 ] || fail "valid crate name rejected"
grep -q '^OK yi-agent-flags$' <<<"$out" || { printf '%s\n' "$out" >&2; fail "valid crate not acknowledged"; }
n=$((n + 1)); pass "accepts a real crate name"

WORKSPACE_CRATES="yi-agent-core yi-agent-flags" "$SCRIPT" crate yi-agent-nope >/dev/null 2>&1
[ $? -eq 1 ] || fail "unknown crate name should exit 1"
n=$((n + 1)); pass "rejects an unknown crate name with exit 1"

err="$(WORKSPACE_CRATES="yi-agent-core yi-agent-flags" "$SCRIPT" crate yi-agent-nope 2>&1)"
grep -q 'yi-agent-core' <<<"$err" || { printf '%s\n' "$err" >&2; fail "error did not list available crates"; }
n=$((n + 1)); pass "lists available crate names on rejection"

# 无参数
"$SCRIPT" crate >/dev/null 2>&1
[ $? -eq 2 ] || fail "missing arg should exit 2"
n=$((n + 1)); pass "missing crate arg exits 2"

# --- affected 子命令 ---
# 用假 git 输出来驱动：通过 FAKE_DIFF 环境变量注入改动文件列表。
out="$(FAKE_DIFF='yi-agent-rs/crates/yi-agent-core/src/a.rs' "$SCRIPT" affected ref 2>&1)"
[ $? -eq 0 ] || fail "affected with mapped crate should exit 0"
grep -qx 'rdeps(yi-agent-core)' <<<"$out" || { printf '%s\n' "$out" >&2; fail "wrong expression"; }
n=$((n + 1)); pass "emits rdeps() for a single mapped crate"

out="$(FAKE_DIFF='yi-agent-rs/crates/yi-agent-core/src/a.rs
yi-agent-rs/crates/yi-agent-flags/src/b.rs' "$SCRIPT" affected ref 2>&1)"
grep -qx 'rdeps(yi-agent-core) | rdeps(yi-agent-flags)' <<<"$out" \
  || { printf '%s\n' "$out" >&2; fail "multi-crate expression wrong"; }
n=$((n + 1)); pass "joins multiple crates with ' | '"

# 全 docs -> exit 0 且说「无需测试」（文档优先于错误分支）
FAKE_DIFF='docs/x.md' "$SCRIPT" affected ref >/dev/null 2>&1
[ $? -eq 0 ] || fail "docs-only diff should exit 0"
n=$((n + 1)); pass "docs-only diff exits 0"

msg="$(FAKE_DIFF='docs/x.md' "$SCRIPT" affected ref 2>&1)"
grep -q 'no tests needed' <<<"$msg" || { printf '%s\n' "$msg" >&2; fail "docs case did not explain itself"; }
n=$((n + 1)); pass "docs-only diff prints 'no tests needed'"

# 全 unmapped -> exit 1
FAKE_DIFF='desktop/src/app.ts' "$SCRIPT" affected ref >/dev/null 2>&1
[ $? -eq 1 ] || fail "all-unmapped diff should exit 1"
n=$((n + 1)); pass "all-unmapped diff exits 1"

# 部分映射 -> exit 0，表达式只含映射项，且 stderr 报未映射路径
errf="$(mktemp)"
out="$(FAKE_DIFF='yi-agent-rs/crates/yi-agent-core/src/a.rs
desktop/src/app.ts' "$SCRIPT" affected ref 2>"$errf")"
grep -qx 'rdeps(yi-agent-core)' <<<"$out" || { printf '%s\n' "$out" >&2; fail "partial: expression wrong"; }
grep -q 'desktop/src/app.ts' "$errf" || { cat "$errf" >&2; fail "partial: unmapped path not reported"; }
n=$((n + 1)); pass "partial mapping runs crates and reports the rest"

# 未映射路径含空格时也不能丢信息（cmd_map 的 UNMAPPED 是空格拼接的单行）
errf2="$(mktemp)"
FAKE_DIFF='yi-agent-rs/crates/yi-agent-core/src/a.rs
desktop/my app/main.ts' "$SCRIPT" affected ref >/dev/null 2>"$errf2"
grep -q 'desktop/my app/main.ts' "$errf2" \
  || { cat "$errf2" >&2; fail "unmapped path with spaces was dropped"; }
n=$((n + 1)); pass "still reports unmapped paths that contain spaces"
rm -f "$errf2"

# 空 diff -> exit 1
FAKE_DIFF='' "$SCRIPT" affected ref >/dev/null 2>&1
[ $? -eq 1 ] || fail "empty diff should exit 1"
n=$((n + 1)); pass "empty diff exits 1"

# 成员读失败时必须失败，不能退化成「无改动」或「全 unmapped」
FAKE_DIFF='yi-agent-rs/crates/yi-agent-core/src/a.rs' env PATH=/usr/bin:/bin "$SCRIPT" affected ref >/dev/null 2>&1
rc=$?
[ "$rc" -ne 0 ] || fail "affected must fail when crate mapping is unavailable"
n=$((n + 1)); pass "affected fails when the crate mapping is unavailable"

rm -f "$errf"

# --- concurrency 子命令 ---
# 注入一个假的 pgrep，避免依赖本机真实进程状态。
fakebin="$(mktemp -d)"
trap 'rm -rf "$fakebin"' EXIT
cat >"$fakebin/pgrep" <<'FAKE'
#!/usr/bin/env bash
# 只对 cargo 返回两个 pid
[ "$2" = "cargo" ] && { printf '111\n222\n'; exit 0; }
exit 1
FAKE
chmod +x "$fakebin/pgrep"

out="$(PATH="$fakebin:$PATH" "$SCRIPT" concurrency 2>&1)"
[ $? -eq 0 ] || fail "concurrency must always exit 0"
grep -q 'WARN' <<<"$out" || { printf '%s\n' "$out" >&2; fail "no warning when processes present"; }
grep -q '111' <<<"$out" || fail "warning did not list pids"
grep -q '222' <<<"$out" || fail "warning did not list all pids"
n=$((n + 1)); pass "warns and lists pids when cargo processes exist"

grep -q '独占' <<<"$out" || { printf '%s\n' "$out" >&2; fail "warning lacks the 'rerun alone' guidance"; }
n=$((n + 1)); pass "warning tells the user to rerun alone before judging"

# 没有进程时静默通过
cat >"$fakebin/pgrep" <<'FAKE'
#!/usr/bin/env bash
exit 1
FAKE
chmod +x "$fakebin/pgrep"
out="$(PATH="$fakebin:$PATH" "$SCRIPT" concurrency 2>&1)"
[ $? -eq 0 ] || fail "concurrency should exit 0 when quiet"
grep -q 'WARN' <<<"$out" && { printf '%s\n' "$out" >&2; fail "warned with no processes"; }
n=$((n + 1)); pass "stays quiet and exits 0 when no cargo processes"

# --- run 子命令：rc=4 必须透传并给出说明 ---
cat >"$fakebin/cargo" <<'FAKE'
#!/usr/bin/env bash
exit 4
FAKE
chmod +x "$fakebin/cargo"
runerr="$(mktemp)"
PATH="$fakebin:$PATH" "$SCRIPT" run 'rdeps(x)' >/dev/null 2>"$runerr"
rc=$?
[ "$rc" -eq 4 ] || { cat "$runerr" >&2; fail "run must propagate rc=4, not swallow it"; }
grep -q 'no tests matched' "$runerr" || { cat "$runerr" >&2; fail "run did not explain rc=4"; }
n=$((n + 1)); pass "propagates rc=4 with an explanatory note"

# rc=0 时不得输出 rc=4 的说明
cat >"$fakebin/cargo" <<'FAKE'
#!/usr/bin/env bash
exit 0
FAKE
chmod +x "$fakebin/cargo"
PATH="$fakebin:$PATH" "$SCRIPT" run 'rdeps(x)' >/dev/null 2>"$runerr"
rc=$?
[ "$rc" -eq 0 ] || fail "run must propagate rc=0"
grep -q 'no tests matched' "$runerr" && fail "explained rc=4 on a successful run"
n=$((n + 1)); pass "stays silent on rc=0"
rm -f "$runerr"

# --- affected 子命令：真实 git 仓库下的未追踪文件必须被识别 ---
# 背景：旧 diff_paths 只跑 `git diff --name-only`，漏掉了 `git ls-files --others`。
# 开发者新建一个 crate 源文件还没 `git add` 时，`just test-affected` 会报「空 diff」
# 或漏掉该 crate —— 静默少测。这里在临时 git 仓库里钉住 untracked 场景。
UGIT="$(mktemp -d)"
trap 'rm -rf "$fakebin" "$UGIT"' EXIT
mkdir -p "$UGIT/yi-agent-rs/crates/yi-agent-flags/src"
printf 'tracked\n' >"$UGIT/yi-agent-rs/keep.txt"
git -C "$UGIT" init -q
git -C "$UGIT" add -A
git -C "$UGIT" -c user.email=affected@example.com -c user.name=affected \
  -c commit.gpgsign=false commit -q -m init
printf 'pub fn new_flag() {}\n' >"$UGIT/yi-agent-rs/crates/yi-agent-flags/src/untracked.rs"

uout="$(cd "$UGIT" && env -u FAKE_DIFF WORKSPACE_CRATES="yi-agent-core yi-agent-flags" \
  bash "$SCRIPT" affected 2>&1)"
urc=$?
if [ "$urc" -eq 0 ] && grep -qx 'rdeps(yi-agent-flags)' <<<"$uout"; then
  pass "recognizes an untracked new source file as an affected crate"
else
  printf '%s\n' "$uout" >&2
  fail "untracked file not recognized (rc=$urc)"
fi
n=$((n + 1))

# --- Phase 2: Concurrency coordination tests ---
# 角色/配额的判据写错不会报错，只会让合并与开发互相抢 CPU，或反过来在远端 CI
# 里把并行度压成 1（假红 → 训练人绕过门禁）。这里用真实 git 仓库 + worktree 钉住
# CLI 契约，核数与进程存活用测试钩子注入，结果不随宿主机器与当前进程表变化。
assert_eq() {
    local label="$1" expected="$2" actual="$3"
    if [ "$expected" = "$actual" ]; then
        n=$((n + 1))
        pass "$label"
    else
        printf '  expected: %s\n  actual:   %s\n' "$expected" "$actual" >&2
        fail "$label"
    fi
}

COORD_TMP="$(mktemp -d)"
# 追加而不是覆盖已有的 EXIT trap：前面还留着 fakebin 与 UGIT 两个临时目录要清，
# 直接 trap ... EXIT 会把它们泄漏在 /tmp 里。
trap 'rm -rf "$COORD_TMP" "$fakebin" "$UGIT"' EXIT

MAIN_REPO="$COORD_TMP/main"
mkdir -p "$MAIN_REPO"
git -C "$MAIN_REPO" init -q
git -C "$MAIN_REPO" config user.email "test@example.com"
git -C "$MAIN_REPO" config user.name "Test"
# 与上面 UGIT 场景同理：宿主机开了 commit.gpgsign 时这里会失败，
# 后面的 worktree add 随之炸掉，本段所有并发协调断言全变成无意义的红。
git -C "$MAIN_REPO" config commit.gpgsign false
touch "$MAIN_REPO/README.md"
git -C "$MAIN_REPO" add README.md
git -C "$MAIN_REPO" commit -q -m "init"
WT_DIR="$COORD_TMP/wt"
git -C "$MAIN_REPO" worktree add -q "$WT_DIR" -b feat/wt
mkdir -p "$MAIN_REPO/.yi-agent/superpowers-kanban"

# 在指定 cwd 下跑 `test-tiers.sh <子命令>`：先把所有测试钩子与配额变量清干净，
# 再叠上用例自己注入的那几个（剩余参数原样作为 VAR=VAL 传给 env）。
#
# 为什么必须净化：`scripts/ci-merge.sh` 会在跑 `just ci` 之前 `export YI_TEST_ROLE=merge`，
# 这个变量沿 ci → run-ci.sh → run-fast-checks.sh → affected-check 一路继承进本脚本。
# 不净化时用例 4/5 会拿到 merge 的配额（14|6 而不是 3|2 / 6|3），合并门禁被自己
# 的自测判红。同理：外层残留的 NEXTEST_TEST_THREADS / YI_VITEST_MAX_WORKERS 会直接
# 覆盖角色推导的结果，而 YI_TEST_* 钩子会让角色判定与用例搭好的真实 git 仓库脱钩
# （人手动跑过 `YI_TEST_IS_WORKTREE=1 just test` 也会污染下一次自测）。
# 只有 CI 相关的环境是「用例故意设」的，所以它也在净化名单里，由用例显式传 CI=true。
tt() {
    local cwd="$1" cmd="$2"
    shift 2
    (cd "$cwd" && env \
        -u CI -u YI_TEST_ROLE -u NEXTEST_TEST_THREADS -u YI_VITEST_MAX_WORKERS \
        -u YI_TEST_MAIN_ROOT -u YI_TEST_IS_WORKTREE -u YI_TEST_PID_ALIVE -u YI_TEST_NPROC \
        ${@+"$@"} bash "$SCRIPT" "$cmd")
}

# 1. CI=true bypasses local throttling even with live merge.lock.holder
printf '{"card_id":"c1","pid":%d,"since":"2027-01-01T00:00:00Z"}\n' "$$" > "$MAIN_REPO/.yi-agent/superpowers-kanban/merge.lock.holder"
r_ci="$(tt "$WT_DIR" role CI=true YI_TEST_NPROC=18)"
nt_ci="$(tt "$WT_DIR" nextest-threads CI=true YI_TEST_NPROC=18)"
vw_ci="$(tt "$WT_DIR" vitest-workers CI=true YI_TEST_NPROC=18)"
assert_eq "ci_bypasses_local_throttling" "ci||" "${r_ci}|${nt_ci}|${vw_ci}"

# 2. Explicit YI_TEST_ROLE=merge on 18 cores -> nextest=14, vitest=6
nt_m="$(tt "$WT_DIR" nextest-threads YI_TEST_ROLE=merge YI_TEST_NPROC=18)"
vw_m="$(tt "$WT_DIR" vitest-workers YI_TEST_ROLE=merge YI_TEST_NPROC=18)"
assert_eq "merge_role_via_env_on_18_cores" "14|6" "${nt_m}|${vw_m}"

# 3. Main repo with live holder auto-detects merge
r_main="$(tt "$MAIN_REPO" role YI_TEST_NPROC=18)"
nt_main="$(tt "$MAIN_REPO" nextest-threads YI_TEST_NPROC=18)"
vw_main="$(tt "$MAIN_REPO" vitest-workers YI_TEST_NPROC=18)"
assert_eq "merge_role_auto_detected_in_main_repo_with_live_holder" "merge|14|6" "${r_main}|${nt_main}|${vw_main}"

# 4. Worktree with live holder auto-detects dev-yield -> nextest=3, vitest=2
r_wt="$(tt "$WT_DIR" role YI_TEST_NPROC=18)"
nt_wt="$(tt "$WT_DIR" nextest-threads YI_TEST_NPROC=18)"
vw_wt="$(tt "$WT_DIR" vitest-workers YI_TEST_NPROC=18)"
assert_eq "dev_yield_auto_detected_in_worktree_with_live_holder" "dev-yield|3|2" "${r_wt}|${nt_wt}|${vw_wt}"

# 5. Stale PID in holder does not throttle dev -> dev-idle, nextest=6, vitest=3
printf '{"card_id":"c1","pid":999999,"since":"2027-01-01T00:00:00Z"}\n' > "$MAIN_REPO/.yi-agent/superpowers-kanban/merge.lock.holder"
r_stale="$(tt "$WT_DIR" role YI_TEST_NPROC=18)"
nt_stale="$(tt "$WT_DIR" nextest-threads YI_TEST_NPROC=18)"
vw_stale="$(tt "$WT_DIR" vitest-workers YI_TEST_NPROC=18)"
assert_eq "stale_pid_in_holder_does_not_throttle_dev" "dev-idle|6|3" "${r_stale}|${nt_stale}|${vw_stale}"

# 6. Explicit overrides win even during dev-yield
printf '{"card_id":"c1","pid":%d,"since":"2027-01-01T00:00:00Z"}\n' "$$" > "$MAIN_REPO/.yi-agent/superpowers-kanban/merge.lock.holder"
nt_ov="$(tt "$WT_DIR" nextest-threads NEXTEST_TEST_THREADS=9 YI_TEST_NPROC=18)"
vw_ov="$(tt "$WT_DIR" vitest-workers YI_VITEST_MAX_WORKERS=5 YI_TEST_NPROC=18)"
assert_eq "explicit_env_overrides_win_over_role" "9|5" "${nt_ov}|${vw_ov}"

# 7. Small-core machine clamps safely (never <= 0)
nt_sm="$(tt "$MAIN_REPO" nextest-threads YI_TEST_ROLE=merge YI_TEST_NPROC=4)"
assert_eq "small_core_machine_clamps_safely" "2" "${nt_sm}"

# 8-10. 三个测试钩子（YI_TEST_MAIN_ROOT / YI_TEST_IS_WORKTREE / YI_TEST_PID_ALIVE）
# 与 dev-yield 的 vitest 下限。钩子是接口的一部分，写坏了不会有人报错——只会让
# 角色判定悄悄读错来源，所以每个钩子都要有一条自己的断言。
# 这里 cwd 用 $COORD_TMP（不是 git 仓库）：不加 YI_TEST_MAIN_ROOT 时
# resolve_main_repo_root 拿不到 common-dir，角色会落成 dev-idle，
# 因此下面的 merge / dev-yield 只可能来自这个钩子。
HOOK_ROOT="$COORD_TMP/hookroot"
mkdir -p "$HOOK_ROOT/.yi-agent/superpowers-kanban"
printf '{"card_id":"c9","pid":%d,"since":"2027-01-01T00:00:00Z"}\n' "$$" > "$HOOK_ROOT/.yi-agent/superpowers-kanban/merge.lock.holder"
r_hook_main="$(tt "$COORD_TMP" role YI_TEST_MAIN_ROOT="$HOOK_ROOT" YI_TEST_IS_WORKTREE=0 YI_TEST_NPROC=18)"
assert_eq "main_root_hook_with_live_holder_reads_as_merge" "merge" "${r_hook_main}"
r_hook_wt="$(tt "$COORD_TMP" role YI_TEST_MAIN_ROOT="$HOOK_ROOT" YI_TEST_IS_WORKTREE=1 YI_TEST_NPROC=18)"
assert_eq "is_worktree_hook_one_yields_to_the_holder" "dev-yield" "${r_hook_wt}"

# holder 里的 pid 就是本进程（真的活着），所以 dev-idle 只可能来自 YI_TEST_PID_ALIVE=0。
# 钩子只认 "1" 而落到 kill -0 时这里会返回 dev-yield —— 钩子语义不完整会被这条钉住。
r_hook_dead="$(tt "$COORD_TMP" role YI_TEST_MAIN_ROOT="$HOOK_ROOT" YI_TEST_IS_WORKTREE=1 YI_TEST_PID_ALIVE=0 YI_TEST_NPROC=18)"
assert_eq "pid_alive_hook_zero_forces_lock_inactive" "dev-idle" "${r_hook_dead}"

# dev-yield 在 <=2 核机器上必须把 vitest 压到 1 个 worker
# （2 线程的 nextest + 2 个 vitest worker 会把这种机器直接压死）。
printf '{"card_id":"c1","pid":%d,"since":"2027-01-01T00:00:00Z"}\n' "$$" > "$MAIN_REPO/.yi-agent/superpowers-kanban/merge.lock.holder"
vw_tiny="$(tt "$WT_DIR" vitest-workers YI_TEST_NPROC=2)"
assert_eq "dev_yield_vitest_workers_clamp_to_one_on_two_cores" "1" "${vw_tiny}"

printf '\n%d passed\n' "$n"
