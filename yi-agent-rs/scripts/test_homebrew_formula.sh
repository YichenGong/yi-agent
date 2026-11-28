#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
TAP_SCRIPT="$ROOT_DIR/.github/scripts/update-homebrew-tap.sh"

pass=0
fail=0

assert_contains() {
  local label="$1"
  local haystack="$2"
  local needle="$3"
  if printf '%s' "$haystack" | grep -Fq -- "$needle"; then
    pass=$((pass + 1))
  else
    echo "FAIL: $label (expected to contain: $needle)" >&2
    fail=$((fail + 1))
  fi
}

# Sourcing the script must not require TAP_REPO_TOKEN or run main.
# shellcheck source=/dev/null
source "$TAP_SCRIPT"

out="$(render_formula \
  "0.1.18" \
  "YichenGong/yi-agent" \
  "https://github.com/YichenGong/yi-agent/releases/download/v0.1.18" \
  "sha_intel_111" \
  "sha_arm_222" \
  "sha_linux_333")"

assert_contains "formula class header" "$out" 'class YiAgent < Formula'
assert_contains "formula version" "$out" 'version "0.1.18"'
assert_contains "intel sha256" "$out" 'sha256 "sha_intel_111"'
assert_contains "arm sha256" "$out" 'sha256 "sha_arm_222"'
assert_contains "linux sha256" "$out" 'sha256 "sha_linux_333"'
assert_contains "def caveats block" "$out" 'def caveats'
assert_contains "shellenv instruction preserved literally" "$out" 'eval "$(#{HOMEBREW_PREFIX}/bin/brew shellenv)"'
assert_contains "brew link overwrite instruction" "$out" 'brew link --overwrite yi-agent'

if command -v ruby >/dev/null 2>&1; then
  tmp_rb="$(mktemp /tmp/yi-agent-formula-test.XXXXXX.rb)"
  trap 'rm -f "$tmp_rb"' EXIT
  printf '%s\n' "$out" > "$tmp_rb"
  if ruby -c "$tmp_rb" >/dev/null 2>&1; then
    pass=$((pass + 1))
  else
    echo "FAIL: ruby -c syntax check failed" >&2
    fail=$((fail + 1))
  fi
fi

echo "homebrew-formula-check: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
