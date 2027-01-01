#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TARGET="$SCRIPT_DIR/run-ci.sh"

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
recipe="$1"
echo "$recipe" >> "${FAKE_JUST_LOG}"
case "$recipe" in
    fast-checks)
        if [ "${FAIL_FAST_CHECKS:-0}" != "0" ]; then
            echo "simulated fast-checks failure"
            exit "${FAIL_FAST_CHECKS}"
        fi
        echo "fast-checks: 12/12 passed in 1s"
        ;;
    lint)
        if [ "${FAIL_LINT:-0}" != "0" ]; then
            echo "simulated lint failure"
            exit "${FAIL_LINT}"
        fi
        ;;
    test)
        if [ "${FAIL_TEST:-0}" != "0" ]; then
            exit "${FAIL_TEST}"
        fi
        ;;
esac
exit 0
EOF
chmod +x "$FAKE_BIN/just"

# 1. Happy path runs fmt-check, fast-checks, lint, test, bindings-diff-check, dep-gates and NEVER runs build
: > "$CALL_LOG"
OUT="$(env PATH="$FAKE_BIN:$PATH" FAKE_JUST_LOG="$CALL_LOG" YI_SKIP_AUTO_RECLAIM=1 bash "$TARGET" 2>&1)" && RC=0 || RC=$?
if [ "$RC" -eq 0 ] \
    && grep -qx "fmt-check" "$CALL_LOG" \
    && grep -qx "fast-checks" "$CALL_LOG" \
    && grep -qx "lint" "$CALL_LOG" \
    && grep -qx "test" "$CALL_LOG" \
    && grep -qx "bindings-diff-check" "$CALL_LOG" \
    && grep -qx "dep-gates" "$CALL_LOG" \
    && ! grep -qx "build" "$CALL_LOG" \
    && echo "$OUT" | grep -q "CI passed"; then
    ok "happy path runs all required steps without build"
else
    no "happy path mismatch (rc=$RC, calls=$(tr '\n' ',' < "$CALL_LOG"))"
fi

# 2. fast-checks failure propagates non-zero even when lint/test pass
: > "$CALL_LOG"
OUT="$(env PATH="$FAKE_BIN:$PATH" FAKE_JUST_LOG="$CALL_LOG" YI_SKIP_AUTO_RECLAIM=1 FAIL_FAST_CHECKS=7 bash "$TARGET" 2>&1)" && RC=0 || RC=$?
if [ "$RC" -eq 7 ] \
    && echo "$OUT" | grep -q "simulated fast-checks failure" \
    && ! grep -qx "dep-gates" "$CALL_LOG"; then
    ok "fast-checks failure propagates exit code and blocks dep-gates"
else
    no "fast-checks failure must exit 7 and stop before dep-gates (rc=$RC, out=$OUT)"
fi

# 3. lint failure stops before test/dep-gates and still waits for fast-checks
: > "$CALL_LOG"
OUT="$(env PATH="$FAKE_BIN:$PATH" FAKE_JUST_LOG="$CALL_LOG" YI_SKIP_AUTO_RECLAIM=1 FAIL_LINT=3 bash "$TARGET" 2>&1)" && RC=0 || RC=$?
if [ "$RC" -eq 3 ] \
    && grep -qx "fast-checks" "$CALL_LOG" \
    && ! grep -qx "test" "$CALL_LOG" \
    && ! grep -qx "dep-gates" "$CALL_LOG"; then
    ok "lint failure skips test/dep-gates and propagates lint exit code"
else
    no "lint failure must exit 3 and skip test/dep-gates (rc=$RC, calls=$(tr '\n' ',' < "$CALL_LOG"))"
fi

echo "test_run_ci: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
