#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"

# 1. Fast fail on formatting first
just fmt-check

# 2. Overlap read-only fast-checks with foreground Cargo lint -> test -> bindings-diff-check
FAST_LOG="$(mktemp)"
FAST_PID=""
cleanup() {
    if [ -n "$FAST_PID" ] && kill -0 "$FAST_PID" 2>/dev/null; then
        kill "$FAST_PID" 2>/dev/null || true
        wait "$FAST_PID" 2>/dev/null || true
    fi
    rm -f "$FAST_LOG"
}
trap cleanup EXIT

just fast-checks >"$FAST_LOG" 2>&1 &
FAST_PID=$!

# 捕获退出码必须用「非取反」形式：`if ! cmd; then rc=$?` 里 $? 是被取反后的
# 状态（永远 0），会把所有失败吞成成功。
FG_RC=0
if just lint; then :; else FG_RC=$?; fi
if [ "$FG_RC" -eq 0 ]; then if just test; then :; else FG_RC=$?; fi; fi
if [ "$FG_RC" -eq 0 ]; then if just bindings-diff-check; then :; else FG_RC=$?; fi; fi

FAST_RC=0
if wait "$FAST_PID"; then :; else FAST_RC=$?; fi
FAST_PID=""

if [ "$FAST_RC" -ne 0 ]; then
    echo "=== fast-checks FAILED (exit $FAST_RC) ===" >&2
    cat "$FAST_LOG" >&2
else
    cat "$FAST_LOG"
fi

if [ "$FG_RC" -ne 0 ]; then
    exit "$FG_RC"
fi
if [ "$FAST_RC" -ne 0 ]; then
    exit "$FAST_RC"
fi

# 3. Conditional dependency gates (msrv-check + audit)
just dep-gates

echo "CI passed"
if [ "${YI_SKIP_AUTO_RECLAIM:-0}" != "1" ]; then
    bash "$SCRIPT_DIR/auto-reclaim-main.sh"
fi
