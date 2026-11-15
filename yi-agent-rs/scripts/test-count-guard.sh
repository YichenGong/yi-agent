#!/usr/bin/env bash
# 测试计数门禁：证明「测试确实被调度了」，而不只是「存在」。
#
# 为什么需要这道门禁
# ---------------------------------------------------------------
# bug-list 记过一次真实事故：两个单元测试**从未真正运行过**，另有两个测试各挂了
# 两个 `#[test]`。这类故障没有任何信号——`cargo test` 显示全绿，覆盖率不会掉
# （那些行本来就没被算进分母），clippy 也不会说话。它只在有人重写那块代码、发现
# 改坏了却没有任何用例变红时才暴露。
#
# 判据不是退出码，也不是数量绝对值，而是**比对基线**：出现基线里没有的
# MISSING（基线有、现在跑不到）就失败。这与 `just mutants` 对待
# `mutants-baseline/*.txt` 的方式一致——数量本身会随正常开发增长，写死一个
# 数字等于每次加测试都要改门禁，那种门禁会被 --no-verify 绕过。
#
# 为什么是「缺失」而不是「总数」
# ---------------------------------------------------------------
# 新增测试是好事，不该要求同步基线；只有**消失**才是信号。基线因此允许
# 只增不减，但每一条都必须仍然可被调度。
#
# 用法
#   bash scripts/test-count-guard.sh            # 校验
#   bash scripts/test-count-guard.sh --update   # 重写基线（人工确认后）
#
# 基线文件：crates/<crate>/.test-count-baseline，一行一个测试全名。
set -uo pipefail

CRATE="${TEST_COUNT_CRATE:-yi-agent-app-server}"
BASELINE="crates/$CRATE/.test-count-baseline"
UPDATE=0
[ "${1:-}" = "--update" ] && UPDATE=1

if ! command -v cargo-nextest >/dev/null 2>&1; then
    echo "test-count-guard: cargo-nextest 不可用，跳过（CI 里必须可用）" >&2
    exit 0
fi

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT

# `--profile ci` 会被 default-filter 影响，这一点正是门禁要测的：若某条测试
# 被 filter 吞掉，它就不会出现在这份清单里。
if ! cargo nextest list -p "$CRATE" --all-features --profile ci 2>/dev/null \
    | awk -v c="$CRATE" '$1 == c { print $2 }' | sort -u > "$tmp"; then
    echo "test-count-guard: nextest list 失败（编译不过？）" >&2
    exit 1
fi

actual_count="$(wc -l < "$tmp" | tr -d ' ')"

if [ "$UPDATE" = "1" ]; then
    cp "$tmp" "$BASELINE"
    echo "test-count-guard: 基线已更新为 $actual_count 条（$BASELINE）"
    exit 0
fi

if [ ! -f "$BASELINE" ]; then
    echo "test-count-guard: 缺少基线 $BASELINE" >&2
    echo "  首次启用请运行：bash scripts/test-count-guard.sh --update" >&2
    exit 1
fi

missing="$(comm -23 "$BASELINE" "$tmp")"
status=0

if [ -n "$missing" ]; then
    count="$(printf '%s\n' "$missing" | wc -l | tr -d ' ')"
    echo "!! $count 条基线中的测试已无法被调度（$CRATE）：" >&2
    printf '%s\n' "$missing" | sed 's/^/   MISSING  /' >&2
    echo "" >&2
    echo "  这通常是以下之一：" >&2
    echo "    1. 测试被删/改名 —— 若是本意，用 --update 更新基线" >&2
    echo "    2. 被 #[ignore] 或 default-filter 吞掉 —— 这才是门禁要抓的" >&2
    echo "    3. #[cfg(...)] 条件变了，该平台下不再编译" >&2
    status=1
fi

baseline_count="$(wc -l < "$BASELINE" | tr -d ' ')"
if [ "$actual_count" -ge "$baseline_count" ]; then
    echo "test-count-guard: $CRATE 基线 $baseline_count，实际 $actual_count（多出 $((actual_count - baseline_count)) 条未入基线）"
else
    echo "test-count-guard: $CRATE 基线 $baseline_count，实际 $actual_count（少 $((baseline_count - actual_count)) 条）"
fi
[ "$status" = "0" ] && echo "  OK: 基线中的测试全部可被调度"
exit "$status"
