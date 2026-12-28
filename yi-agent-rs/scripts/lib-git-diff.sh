#!/usr/bin/env bash
# 共享 git diff 路径收集库（被 ci-fast.sh / dep-gates.sh / test-tiers.sh source）。
#
# 三处脚本原本各自维护一份「相对基准收集改动路径」的逻辑，已出现行为漂移
# （test-tiers.sh 未从仓库根跑 git、且漏掉未追踪文件，导致 `just test-affected`
# 漏检刚新建还没 `git add` 的文件）。这里收口为唯一真源。
#
# 只定义函数，source 时不得有任何顶层副作用。

# 用法：
#   yi_collect_changed_paths [--ref REF] [--include-untracked] [--main-fallback-head1]
#
# 约定：
#   1. 若环境变量 FAKE_DIFF 已声明（含空串），原样输出 $FAKE_DIFF 并返回 0
#      （保持所有既有自测的注入方式不变）。
#   2. 必须在 git worktree 内运行；通过 `git rev-parse --show-toplevel` 定位
#      仓库根，后续 git 命令一律 `git -C "$toplevel"`，避免从子目录运行时
#      只看到 cwd 范围内的路径。
#   3. 基准 ref 解析顺序：
#      - 显式传入 `--ref <r>`（非空）→ 直接使用 <r>（不做 merge-base）；
#      - 否则：若传入 `--main-fallback-head1` 且当前分支为 `main` → 若 `HEAD~1`
#        存在则用 `HEAD~1`（单提交仓库则退化为无 ref）；
#      - 否则：若 `main` 分支存在 → 用 `merge-base main HEAD`；
#      - 仍为空 → 无 ref 执行 `git diff --name-only`。
#   4. 若传入 `--include-untracked`，追加 `git ls-files --others --exclude-standard`。
#   5. 过滤空行并 `sort -u` 输出。
#   读不到 git 信息（非 git 目录 / git 命令失败 / 未知参数）时返回 1。
yi_collect_changed_paths() {
  if [ "${FAKE_DIFF+x}" = "x" ]; then
    printf '%s\n' "$FAKE_DIFF"
    return 0
  fi

  local ref="" include_untracked=0 main_fallback_head1=0
  while [ $# -gt 0 ]; do
    case "$1" in
      --ref)
        shift
        if [ $# -eq 0 ]; then
          printf 'error: yi_collect_changed_paths: --ref requires a value\n' >&2
          return 1
        fi
        ref="$1"
        ;;
      --ref=*)
        ref="${1#--ref=}"
        ;;
      --include-untracked)
        include_untracked=1
        ;;
      --main-fallback-head1)
        main_fallback_head1=1
        ;;
      *)
        printf 'error: yi_collect_changed_paths: unknown option %s\n' "$1" >&2
        return 1
        ;;
    esac
    shift
  done

  if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    return 1
  fi
  local toplevel
  if ! toplevel="$(git rev-parse --show-toplevel 2>/dev/null)" || [ -z "$toplevel" ]; then
    return 1
  fi

  local base=""
  if [ -n "$ref" ]; then
    base="$ref"
  else
    local branch
    branch="$(git -C "$toplevel" rev-parse --abbrev-ref HEAD 2>/dev/null || true)"
    if [ "$main_fallback_head1" -eq 1 ] && [ "$branch" = "main" ]; then
      if git -C "$toplevel" rev-parse --verify HEAD~1 >/dev/null 2>&1; then
        base="HEAD~1"
      fi
    elif git -C "$toplevel" rev-parse --verify main >/dev/null 2>&1; then
      base="$(git -C "$toplevel" merge-base main HEAD 2>/dev/null || true)"
    fi
  fi

  local tracked untracked
  if [ -n "$base" ]; then
    tracked="$(git -C "$toplevel" diff --name-only "$base" 2>/dev/null)" || return 1
  else
    tracked="$(git -C "$toplevel" diff --name-only 2>/dev/null)" || return 1
  fi

  local out="$tracked"
  if [ "$include_untracked" -eq 1 ]; then
    untracked="$(git -C "$toplevel" ls-files --others --exclude-standard 2>/dev/null)" || return 1
    out="$(printf '%s\n%s\n' "$tracked" "$untracked")"
  fi

  printf '%s\n' "$out" | sed '/^$/d' | sort -u
}
