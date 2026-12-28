#!/usr/bin/env bash
#
# 回收 cargo target 目录里的**可证明无用**的垃圾（薄入口）。
#
# 判据 D1–D6、CLI 选项与人类可读报告全部在 `reclaim_target.py`（仅标准库，
# 单进程完成），本脚本只做 `python3` 可用性检查并 exec 过去，保证
# `just reclaim`、`auto-reclaim-main.sh`、`test_reclaim_target.sh` 与
# docs/dev-ops.md 的调用路径不变。
#
# 用法：
#   bash scripts/reclaim-target.sh                 # 预演（默认，只报告不删）
#   bash scripts/reclaim-target.sh --apply         # 真的删
#   bash scripts/reclaim-target.sh --help          # 全部选项与六项判据说明
#
# 退出码：0 = 正常（预演或清理成功）；1 = 有参数错误或被并发护栏拦下。
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if ! command -v python3 >/dev/null 2>&1; then
  echo "reclaim-target: 需要 python3（未在 PATH 中找到），无法执行回收逻辑" >&2
  exit 1
fi

exec python3 "$SCRIPT_DIR/reclaim_target.py" "$@"
