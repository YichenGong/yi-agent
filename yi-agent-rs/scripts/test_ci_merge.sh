#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TARGET="$SCRIPT_DIR/ci-merge.sh"

pass=0
fail=0
ok() { echo "  PASS: $1"; pass=$((pass + 1)); }
no() { echo "  FAIL: $1"; fail=$((fail + 1)); }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

FAKE_BIN="$TMP/bin"
mkdir -p "$FAKE_BIN"
CALL_LOG="$TMP/just-calls.log"

cat >"$FAKE_BIN/just" <<'EOF'
#!/usr/bin/env bash
echo "$*" >> "${FAKE_JUST_LOG}"
exit "${FAKE_JUST_RC:-0}"
EOF
chmod +x "$FAKE_BIN/just"

assert_plan() {
    local name="$1"
    local diff="$2"
    local expected="$3"
    local out rc
    out="$(env PATH="$FAKE_BIN:$PATH" FAKE_DIFF="$diff" YI_SKIP_AUTO_RECLAIM=1 bash "$TARGET" HEAD --dry-run 2>&1)" && rc=0 || rc=$?
    local plan_line
    plan_line="$(echo "$out" | grep '^PLAN:' | head -1 || true)"
    if [ "$rc" -eq 0 ] && [ "$plan_line" = "PLAN: $expected" ]; then
        ok "$name"
    else
        no "$name (rc=$rc, got='$plan_line', expected='PLAN: $expected', full='$out')"
    fi
}

# Cases 1-11: routing matrix
assert_plan "1. pure docs" \
    $'docs/dev-ops.md\nCLAUDE.md\n.yi-agent/skills/reclaim-worktree/SKILL.md' \
    "model-setup-docs-check secret-check"

assert_plan "2. pure desktop web (non-tauri)" \
    $'desktop/src/App.tsx\ndesktop/package.json' \
    "secret-check desktop-check"

assert_plan "3. pure desktop tauri rust" \
    "desktop/src-tauri/src/lib.rs" \
    "secret-check desktop-rust-check"

assert_plan "4. pure rust workspace" \
    "yi-agent-rs/crates/yi-agent-core/src/lib.rs" \
    "ci"

assert_plan "5. rust + protocol.rs cross-boundary overlay" \
    "yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs" \
    "ci desktop-check"

assert_plan "6. rust + generated bindings cross-boundary overlay" \
    $'yi-agent-rs/crates/yi-agent-app-server/src/lib.rs\ndesktop/src/lib/generated/Event.ts' \
    "ci desktop-check"

assert_plan "7. rust + desktop web + tauri triple overlay" \
    $'yi-agent-rs/crates/yi-agent/src/main.rs\ndesktop/src/App.tsx\ndesktop/src-tauri/src/main.rs' \
    "ci desktop-check desktop-rust-check"

assert_plan "8. pure kanban ui" \
    "yi-agent-rs/kanban/ui/src/App.tsx" \
    "secret-check kanban-ui-check"

assert_plan "9. kanban dir with rust file falls back to full ci + kanban-ui-check" \
    "plugins/superpowers-kanban/crates/core/src/lib.rs" \
    "ci kanban-ui-check"

assert_plan "10. unknown root file conservatively falls back to full ci" \
    "unknown-root-file.txt" \
    "ci"

assert_plan "11. empty diff conservatively falls back to full ci" \
    "" \
    "ci"

# Case 12a: missing arg and invalid rev fail closed with exit 2
set +e
bash "$TARGET" >/dev/null 2>&1; rc_missing=$?
env CI_MERGE_VALIDATE_REV=1 bash "$TARGET" nonexistent-rev-deadbeef --dry-run >/dev/null 2>&1; rc_badrev=$?
set -e
if [ "$rc_missing" -eq 2 ] && [ "$rc_badrev" -eq 2 ]; then
    ok "12a. missing arg and invalid rev fail closed with exit 2"
else
    no "12a. missing/invalid rev must exit 2 (missing=$rc_missing, badrev=$rc_badrev)"
fi

# Case 12b: real execution invokes planned recipes and propagates failure exit code
: > "$CALL_LOG"
if env PATH="$FAKE_BIN:$PATH" FAKE_JUST_LOG="$CALL_LOG" FAKE_DIFF="desktop/src/App.tsx" YI_SKIP_AUTO_RECLAIM=1 bash "$TARGET" HEAD >/dev/null 2>&1 \
    && [ "$(tr '\n' ' ' < "$CALL_LOG" | sed 's/ $//')" = "secret-check desktop-check" ]; then
    ok "12b. non-dry-run executes exact planned just recipes"
else
    no "12b. expected calls 'secret-check desktop-check', got '$(tr '\n' ' ' < "$CALL_LOG")'"
fi

: > "$CALL_LOG"
set +e
env PATH="$FAKE_BIN:$PATH" FAKE_JUST_LOG="$CALL_LOG" FAKE_JUST_RC=1 FAKE_DIFF="desktop/src/App.tsx" YI_SKIP_AUTO_RECLAIM=1 bash "$TARGET" HEAD >/dev/null 2>&1
rc_fail=$?
set -e
if [ "$rc_fail" -eq 1 ]; then
    ok "12c. gate failure propagates non-zero exit code"
else
    no "12c. expected exit 1, got $rc_fail"
fi

echo "test_ci_merge: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
