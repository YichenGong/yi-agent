#!/usr/bin/env bash
# 兼容包装器：真正实现已迁到跨平台的 build-sidecar.mjs（Node 22 原生，
# 不依赖 bash/awk），保留本脚本转发旧调用方（npm run sidecar / 外部脚本）。
set -euo pipefail

HERE="$(cd "$(dirname "$0")/.." && pwd)"     # desktop/
exec node "$HERE/scripts/build-sidecar.mjs" "$@"
