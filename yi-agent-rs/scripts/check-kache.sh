#!/usr/bin/env bash
# kache（本机可选编译缓存）健康巡检：严格只读。
#
# 线上症状：在沙箱化 agent 会话里跑 `kache doctor` 会以 EPERM 失败，无法区分
# 「沙箱限制」与「宿主机真的配错了」（daemon 掉线、缓存超限、APFS 快照占盘）。
# 本脚本把两者分开：[SANDBOX] 只作提示（默认与 --strict 都 exit 0），
# [HOST] 才是真故障（仅 --strict 下 exit 1）。
#
# 只读保证：只调用 `kache doctor` / `kache stats` 与 `[ ! -w ... ]` 判断，
# 不写任何文件（包括 $HOME），也不启动/停止 daemon。
set -euo pipefail

STRICT=0
for arg in "$@"; do
    case "$arg" in
        --strict) STRICT=1 ;;
        *) echo "Usage: check-kache.sh [--strict]" >&2; exit 2 ;;
    esac
done

KACHE="${KACHE_BIN:-kache}"
if ! command -v "$KACHE" >/dev/null 2>&1; then
    echo "INFO: kache not installed (optional local compiler cache)."
    exit 0
fi

CACHE_DIR="${KACHE_CACHE_DIR:-$HOME/Library/Caches/kache}"

set +e
DOCTOR_OUT="$("$KACHE" doctor 2>&1)"
DOCTOR_RC=$?
STATS_OUT="$("$KACHE" stats 2>&1)"
set -e

REAL_ERROR=0
if [ "$DOCTOR_RC" -ne 0 ]; then
    if echo "$DOCTOR_OUT" | grep -Eq "Operation not permitted|EPERM" && [ ! -w "$CACHE_DIR" ]; then
        echo "[SANDBOX] kache doctor blocked by sandbox EPERM on $CACHE_DIR."
        echo "          Run 'just kache-doctor' in an unsandboxed host terminal to verify real host health."
    else
        REAL_ERROR=1
        echo "[HOST] kache doctor reported issues:"
        printf '%s\n' "$DOCTOR_OUT"
        if echo "$DOCTOR_OUT" | grep -q "Link layout"; then
            echo "  Hint (Link layout): ensure CARGO_TARGET_DIR and $CACHE_DIR are on the same APFS volume with matching uid (check via 'df -P' and 'stat')."
        fi
        if echo "$DOCTOR_OUT" | grep -q "Unit pruning"; then
            echo "  Hint (Unit pruning): macOS APFS does not update atime eagerly; use 'kache clean' and local_max_size in ~/.config/kache/config.toml."
        fi
    fi
else
    echo "OK: kache doctor passed."
fi

if echo "$STATS_OUT" | grep -qi "Daemon:.*offline"; then
    echo "HINT: kache daemon is offline -> run 'kache daemon start' in a host terminal."
fi
if echo "$STATS_OUT" | grep -qi "snapshot"; then
    echo "HINT: APFS local snapshots detected -> inspect with 'tmutil listlocalsnapshots /' and run 'kache clean' if disk is tight."
fi

if [ "$STRICT" -eq 1 ] && [ "$REAL_ERROR" -ne 0 ]; then
    exit 1
fi
exit 0
