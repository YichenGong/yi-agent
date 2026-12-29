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

printf '\n%d passed\n' "$n"
