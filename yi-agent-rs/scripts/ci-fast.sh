#!/usr/bin/env bash
# 分支内快速提交门禁（just ci-fast）：
#   1. 增量 rustfmt（仅检查本次 diff 中存在的 .rs 文件）
#   2. 增量 clippy（受影响 crate 用 -p，触及 yi-agent-rs/ 下未映射文件时回退全仓）
#   3. 增量测试（nextest rdeps()，触及 yi-agent-rs/ 下未映射文件时回退 just test）
#   4. secret-check（始终执行）
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TIERS="$SCRIPT_DIR/test-tiers.sh"
SINCE="${1:-}"

collect_paths() {
  if [ "${FAKE_DIFF+x}" = "x" ]; then
    printf '%s\n' "$FAKE_DIFF"
    return 0
  fi
  local ref="$SINCE"
  if [ -z "$ref" ] && git -C "$REPO_ROOT" rev-parse --verify main >/dev/null 2>&1; then
    ref="$(git -C "$REPO_ROOT" merge-base main HEAD 2>/dev/null || true)"
  fi
  local tracked untracked
  if [ -n "$ref" ]; then
    tracked="$(git -C "$REPO_ROOT" diff --name-only "$ref")" || return 1
  else
    tracked="$(git -C "$REPO_ROOT" diff --name-only)" || return 1
  fi
  untracked="$(git -C "$REPO_ROOT" ls-files --others --exclude-standard)" || return 1
  printf '%s\n%s\n' "$tracked" "$untracked" | sed '/^$/d' | sort -u
}

if ! paths="$(collect_paths)"; then
  printf 'error: ci-fast could not read changed paths from git\n' >&2
  exit 1
fi

if [ -z "$(printf '%s\n' "$paths" | sed '/^$/d')" ]; then
  printf 'ci-fast: empty diff; running secret-check only (pass base ref, e.g. `just ci-fast HEAD~1`)\n'
  just secret-check
  exit $?
fi

# 1. 增量 rustfmt（只查实际存在的 .rs 文件）
rs_files=()
while IFS= read -r p; do
  [ -z "$p" ] && continue
  case "$p" in
    *.rs)
      if [ -f "$REPO_ROOT/$p" ]; then
        rs_files+=("$REPO_ROOT/$p")
      fi
      ;;
  esac
done <<<"$paths"

if [ "${#rs_files[@]}" -gt 0 ]; then
  printf 'ci-fast: rustfmt --check (%d file(s))\n' "${#rs_files[@]}"
  rustfmt --edition 2024 --check "${rs_files[@]}" || exit $?
else
  printf 'ci-fast: skip rustfmt (no .rs changes)\n'
fi

# 2. 用 test-tiers.sh map 分类路径
if ! mapped_out="$(printf '%s\n' "$paths" | bash "$TIERS" map)"; then
  printf 'error: ci-fast could not classify changed paths\n' >&2
  exit 1
fi

mapped="$(printf '%s\n' "$mapped_out" | sed -n 's/^MAPPED: //p')"
unmapped="$(printf '%s\n' "$mapped_out" | sed -n 's/^UNMAPPED: //p')"
docs="$(printf '%s\n' "$mapped_out" | sed -n 's/^DOCS: //p')"

has_rust_unmapped=0
has_desktop_unmapped=0
for u in $unmapped; do
  case "$u" in
    yi-agent-rs/*) has_rust_unmapped=1 ;;
    desktop/*) has_desktop_unmapped=1 ;;
  esac
done

# 3. 决定 clippy 与测试范围
if [ "$has_rust_unmapped" -eq 1 ]; then
  printf 'ci-fast: unmapped file under yi-agent-rs/; falling back to full lint + test\n'
  cargo clippy --all-targets --all-features -- -D warnings || exit $?
  just test || exit $?
elif [ -n "$mapped" ]; then
  clippy_args=()
  expr=""
  for c in $mapped; do
    clippy_args+=(-p "$c")
    [ -n "$expr" ] && expr="$expr | "
    expr="${expr}rdeps($c)"
  done
  printf 'ci-fast: clippy (%s)\n' "$mapped"
  cargo clippy --all-targets --all-features "${clippy_args[@]}" -- -D warnings || exit $?
  printf "ci-fast: nextest -E '%s'\n" "$expr"
  bash "$TIERS" concurrency
  bash "$TIERS" run "$expr" || exit $?
elif [ -n "$docs" ] && [ -z "$unmapped" ]; then
  printf 'ci-fast: docs-only change; skipping clippy and rust tests\n'
else
  printf 'ci-fast: no Rust workspace changes; skipping clippy and rust tests\n'
fi

if [ "$has_desktop_unmapped" -eq 1 ]; then
  printf 'note: desktop/ files changed; remember to run `just desktop-check`\n'
fi

# 4. 始终跑 secret-check
just secret-check || exit $?
printf 'CI fast passed\n'
