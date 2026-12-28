#!/usr/bin/env bash
# 依赖类重门禁（msrv-check + audit）的条件触发器。
#
# 规则：
#   1. 远端 CI（CI / GITHUB_ACTIONS / GITLAB_CI）或 YI_FORCE_DEP_GATES 显式开启
#      （非空且不为 "0"）→ 无条件执行。
#   2. 本地环境检查相对基准的变更路径；若触及 Cargo.toml / Cargo.lock /
#      .cargo/audit.toml / check-msrv.sh / audit-deps.sh → 执行。
#   3. 无法读取 git diff 时保守回退为执行，绝不静默跳过门禁。
set -uo pipefail

is_truthy() {
  local v="${1:-}"
  [ -n "$v" ] && [ "$v" != "0" ]
}

run_gates() {
  just msrv-check || return $?
  just audit || return $?
}

if is_truthy "${CI:-}" || is_truthy "${GITHUB_ACTIONS:-}" || is_truthy "${GITLAB_CI:-}" || is_truthy "${YI_FORCE_DEP_GATES:-}"; then
  run_gates
  exit $?
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib-git-diff.sh
source "$SCRIPT_DIR/lib-git-diff.sh"

matches_dep_file() {
  local p="$1"
  case "$p" in
    Cargo.toml | */Cargo.toml | Cargo.lock | */Cargo.lock | \
    .cargo/audit.toml | */.cargo/audit.toml | \
    yi-agent-rs/scripts/check-msrv.sh | scripts/check-msrv.sh | \
    scripts/audit-deps.sh | */scripts/audit-deps.sh)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

if ! paths="$(yi_collect_changed_paths --include-untracked --main-fallback-head1)"; then
  printf 'dep-gates: unable to read git diff; running msrv-check & audit conservatively\n' >&2
  run_gates
  exit $?
fi

matched=""
while IFS= read -r p; do
  [ -z "$p" ] && continue
  if matches_dep_file "$p"; then
    matched="$p"
    break
  fi
done <<<"$paths"

if [ -n "$matched" ]; then
  printf 'dep-gates: dependency file changed (%s); running msrv-check & audit\n' "$matched"
  run_gates
  exit $?
fi

printf "skip: msrv-check & audit (no Cargo.toml/Cargo.lock/audit changes; run 'just ci-full' to force)\n"
exit 0
