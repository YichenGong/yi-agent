#!/usr/bin/env bash
# 并行执行所有只读脚本门禁，逐 PID 收集退出码并完整回显失败日志。
set -uo pipefail

DEFAULT_CHECKS=(
  secret-check
  npm-version-check
  homebrew-formula-check
  ios-version-check
  release-env-check
  tag-gate-check
  build-env-check
  release-targets-check-test
  model-setup-docs-check
  desktop-target-dir-check
  tauri-sidecar-dest-check
  rebuild-install-check
  nightly-workflow-check
  audit-deps-check
  reclaim-check
  affected-check
  dep-gates-check
  ci-fast-check
  fast-checks-check
)

checks=()
if [ -n "${FAST_CHECKS_LIST:-}" ]; then
  # shellcheck disable=SC2206
  checks=(${FAST_CHECKS_LIST})
else
  checks=("${DEFAULT_CHECKS[@]}")
fi

if [ "${#checks[@]}" -eq 0 ]; then
  printf 'error: fast-checks list is empty\n' >&2
  exit 1
fi

if ! log_dir="$(mktemp -d)"; then
  printf 'error: run-fast-checks could not create a temporary log directory\n' >&2
  exit 1
fi
trap 'rm -rf "$log_dir"' EXIT

start_ts="$(date +%s)"
pids=()
for name in "${checks[@]}"; do
  just "$name" >"$log_dir/$name.log" 2>&1 &
  pids+=("$!")
done

failed_names=()
failed_rcs=()
total="${#checks[@]}"
idx=0
while [ "$idx" -lt "$total" ]; do
  name="${checks[$idx]}"
  pid="${pids[$idx]}"
  if wait "$pid"; then
    :
  else
    rc=$?
    failed_names+=("$name")
    failed_rcs+=("$rc")
  fi
  idx=$((idx + 1))
done

end_ts="$(date +%s)"
elapsed=$((end_ts - start_ts))

if [ "${#failed_names[@]}" -eq 0 ]; then
  printf 'fast-checks: %d/%d passed in %ds\n' "$total" "$total" "$elapsed"
  exit 0
fi

printf 'fast-checks: %d/%d FAILED in %ds\n' "${#failed_names[@]}" "$total" "$elapsed" >&2
idx=0
while [ "$idx" -lt "${#failed_names[@]}" ]; do
  name="${failed_names[$idx]}"
  rc="${failed_rcs[$idx]}"
  printf '\n=== FAIL: %s (exit %d) ===\n' "$name" "$rc" >&2
  cat "$log_dir/$name.log" >&2
  idx=$((idx + 1))
done
exit 1
