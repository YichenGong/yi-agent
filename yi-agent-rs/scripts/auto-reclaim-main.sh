#!/usr/bin/env bash
#
# 本地 main 分支 `just ci` 跑绿后的自动 target/ 回收包装脚本。
# 任何跳过条件、并发持锁或清理异常均以 exit 0 结束，绝不阻断 `just ci`。
set -uo pipefail

if [ "${YI_SKIP_AUTO_RECLAIM:-0}" = "1" ]; then
  exit 0
fi

if [ -n "${CI:-}" ] || [ -n "${GITHUB_ACTIONS:-}" ] || [ -n "${GITLAB_CI:-}" ]; then
  exit 0
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

branch="${YI_AUTO_RECLAIM_BRANCH_OVERRIDE:-}"
if [ -z "$branch" ]; then
  branch="$(git -C "$RS_DIR" symbolic-ref --short HEAD 2>/dev/null || true)"
fi

if [ "$branch" != "main" ]; then
  exit 0
fi

target_dir="${YI_AUTO_RECLAIM_TARGET_OVERRIDE:-$RS_DIR/target}"
if [ ! -d "$target_dir" ]; then
  exit 0
fi

reclaim_script="${YI_AUTO_RECLAIM_SCRIPT_OVERRIDE:-$SCRIPT_DIR/reclaim-target.sh}"
args=(--auto --target "$target_dir")
if [ -n "${YI_AUTO_RECLAIM_MIN_AGE_OVERRIDE:-}" ]; then
  args+=(--min-age "$YI_AUTO_RECLAIM_MIN_AGE_OVERRIDE")
fi

echo "==> auto-reclaim-main: 清理 main 分支过期编译缓存（>7d）与陈旧产物..."
rc=0
bash "$reclaim_script" "${args[@]}" || rc=$?
if [ "$rc" -ne 0 ]; then
  echo "auto-reclaim-main: skipped (exit $rc)" >&2
fi
exit 0
