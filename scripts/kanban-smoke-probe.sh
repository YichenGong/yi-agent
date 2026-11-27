#!/usr/bin/env bash
# 看板冒烟探针：只读自检，不修改任何文件。
# 退出码 0 表示全部断言通过。
set -u

fail=0

check_dir() {
  if [ -d "$1" ]; then
    printf 'ok   dir  %s\n' "$1"
  else
    printf 'FAIL dir  %s\n' "$1"
    fail=1
  fi
}

check_file() {
  if [ -f "$1" ]; then
    printf 'ok   file %s\n' "$1"
  else
    printf 'FAIL file %s\n' "$1"
    fail=1
  fi
}

check_dir "docs/superpowers/specs"
check_dir "docs/superpowers/plans"
check_file "docs/experimental/kanban-smoke-probe.md"
check_file "scripts/kanban-smoke-probe.sh"

printf 'branch %s\n' "$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo unknown)"
printf 'head   %s\n' "$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"

if [ "$fail" -ne 0 ]; then
  printf 'probe: FAILED\n'
  exit 1
fi

printf 'probe: ok\n'
exit 0
