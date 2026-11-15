#!/usr/bin/env bash
# 单模块覆盖率阈值门禁。
#
# 为什么不设全仓总阈值
# ---------------------------------------------------------------
# `justfile` 的 `ci-patch` 注释已经记录过这个结论：全仓行覆盖 87~90%，设总阈值
# 只会被存量拉平、失去信号。真正要抓的是「某块逻辑几乎没人测」的单点塌陷。
#
# 为什么只卡三个模块
# ---------------------------------------------------------------
# 2026-11-16 实测（`cargo llvm-cov -p yi-agent-app-server --lib`）：
#
#   plugin_manager/service.rs       7.31%   588 行 —— 真缺口，PluginService 实现体
#   rpc/plugin_management.rs       38.78%  1390 行 —— 真缺口，管理 RPC 全层
#   server/driver/turn_driver.rs   65.90%  1091 行 —— 真缺口，本轮修复所在地
#
# 同一份报告里 `server/transport/mod.rs` 与 `side_conversation/registry.rs` 的
# 覆盖率都不低，说明「文件长但 0 单测」不等于缺口——集成测试会真实跑到。因此
# 名单靠实测选，不靠行数猜。
#
# 阈值取「实测值向下取整到 5 的倍数」，留出正常重构的空间，但不允许继续下滑。
#
# 用法
#   bash scripts/coverage-floor.sh                    # 用本 crate 的 lcov
#   bash scripts/coverage-floor.sh path/to/lcov.info  # 指定 lcov
#
# 生成 lcov（约 40 分钟，独立 target 目录，不要塞进 ci）：
#   CARGO_TARGET_DIR=$PWD/target/llvm-cov cargo llvm-cov -p yi-agent-app-server \
#       --lib --lcov --output-path target/llvm-cov/lcov.info
#
# 为什么是手动 recipe：instrumented 全量重编每次 40 分钟起、占约 5 GB，塞进
# `ci` 必被 --no-verify 绕过，等于没有。它是发布前/季度体检用的尺子。
set -uo pipefail

LCOV="${1:-${COVERAGE_LCOV:-target/llvm-cov-driver/lcov.info}}"

if [ ! -f "$LCOV" ]; then
    echo "coverage-floor: 找不到 lcov：$LCOV" >&2
    echo "  先生成：CARGO_TARGET_DIR=\$PWD/target/llvm-cov cargo llvm-cov \\" >&2
    echo "            -p yi-agent-app-server --lib --lcov \\" >&2
    echo "            --output-path target/llvm-cov-driver/lcov.info" >&2
    exit 1
fi

# <路径后缀> <最低行覆盖百分比>
FLOORS=(
    "plugin_manager/service.rs 5"
    "rpc/plugin_management.rs 35"
    "server/driver/turn_driver.rs 60"
)

status=0
echo "coverage-floor: 单模块行覆盖下限（lcov: $LCOV）"

for entry in "${FLOORS[@]}"; do
    suffix="${entry% *}"
    floor="${entry##* }"

    # lcov 的 SF: 是绝对路径；按后缀匹配到一个文件，取该记录内 LF/LH。
    percent="$(awk -v suf="/$suffix" '
        /^SF:/ { inblock = (index($0, suf) > 0) }
        inblock && /^LF:/ { split($0, a, ":"); lf = a[2] }
        inblock && /^LH:/ { split($0, a, ":"); lh = a[2] }
        /^end_of_record/ { if (inblock && lf > 0) { print int(lh * 100 / lf); found = 1; exit } inblock = 0 }
        END { if (!found) print "MISSING" }
    ' "$LCOV")"

    if [ "$percent" = "MISSING" ]; then
        echo "  !! $suffix —— lcov 里没有这个文件（路径改了？模块被移走了？）" >&2
        status=1
        continue
    fi

    if [ "$percent" -lt "$floor" ]; then
        echo "  FAIL $suffix —— ${percent}% < 下限 ${floor}%" >&2
        status=1
    else
        echo "  OK   $suffix —— ${percent}% (下限 ${floor}%)"
    fi
done

exit "$status"
