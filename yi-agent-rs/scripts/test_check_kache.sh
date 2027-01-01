#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TARGET="$SCRIPT_DIR/check-kache.sh"

pass=0
fail=0
ok() { echo "  PASS: $1"; pass=$((pass + 1)); }
no() { echo "  FAIL: $1"; fail=$((fail + 1)); }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# 1. kache not installed -> exit 0 with INFO
OUT="$(env PATH="/usr/bin:/bin" KACHE_BIN="nonexistent-kache-bin" bash "$TARGET" 2>&1)" && RC=0 || RC=$?
if [ "$RC" -eq 0 ] && echo "$OUT" | grep -qi "not installed"; then
    ok "missing kache exits 0 with optional info"
else
    no "missing kache should exit 0 (rc=$RC, out=$OUT)"
fi

FAKE_BIN="$TMP/bin"
mkdir -p "$FAKE_BIN"
cat >"$FAKE_BIN/kache" <<'EOF'
#!/usr/bin/env bash
if [ "$1" = "doctor" ]; then
    printf '%b' "${MOCK_DOCTOR_OUT:-All checks passed\n}"
    exit "${MOCK_DOCTOR_RC:-0}"
elif [ "$1" = "stats" ]; then
    printf '%b' "${MOCK_STATS_OUT:-Daemon: online\n}"
    exit 0
fi
exit 0
EOF
chmod +x "$FAKE_BIN/kache"

# 2. Sandbox EPERM classified as [SANDBOX] advisory (exit 0 even in --strict)
RO_CACHE="$TMP/ro-cache"
mkdir -p "$RO_CACHE"
chmod 500 "$RO_CACHE"
OUT="$(env PATH="$FAKE_BIN:$PATH" KACHE_CACHE_DIR="$RO_CACHE" \
    MOCK_DOCTOR_OUT="Link layout ✗ — EPERM: hardlink refused\nOperation not permitted (os error 1)\n" \
    MOCK_DOCTOR_RC=1 bash "$TARGET" --strict 2>&1)" && RC=0 || RC=$?
chmod 700 "$RO_CACHE"
if [ "$RC" -eq 0 ] && echo "$OUT" | grep -q "\[SANDBOX\]"; then
    ok "sandbox EPERM classified as [SANDBOX] advisory"
else
    no "sandbox EPERM should be [SANDBOX] exit 0 (rc=$RC, out=$OUT)"
fi

# 3. Host real Link layout failure in --strict mode exits non-zero with remediation
RW_CACHE="$TMP/rw-cache"
mkdir -p "$RW_CACHE"
OUT="$(env PATH="$FAKE_BIN:$PATH" KACHE_CACHE_DIR="$RW_CACHE" \
    MOCK_DOCTOR_OUT="Link layout ✗ — cross-device link\nUnit pruning ✗\n" \
    MOCK_DOCTOR_RC=1 bash "$TARGET" --strict 2>&1)" && RC=0 || RC=$?
if [ "$RC" -ne 0 ] && echo "$OUT" | grep -q "Link layout" && echo "$OUT" | grep -q "kache clean"; then
    ok "host real doctor failure exits non-zero in --strict mode with guidance"
else
    no "host real failure must exit non-zero in --strict mode (rc=$RC, out=$OUT)"
fi

# 4. Offline daemon + over-limit cache emits actionable hints
OUT="$(env PATH="$FAKE_BIN:$PATH" KACHE_CACHE_DIR="$RW_CACHE" \
    MOCK_DOCTOR_OUT="All checks passed\n" MOCK_DOCTOR_RC=0 \
    MOCK_STATS_OUT="Daemon: offline\nCache: 73.0 GiB / Limit: 50.0 GiB\nAPFS snapshots: 41.9 GiB\n" \
    bash "$TARGET" 2>&1)" && RC=0 || RC=$?
if [ "$RC" -eq 0 ] \
    && echo "$OUT" | grep -q "kache daemon start" \
    && echo "$OUT" | grep -q "tmutil listlocalsnapshots"; then
    ok "offline daemon and APFS snapshot hints printed"
else
    no "expected daemon/snapshot hints (rc=$RC, out=$OUT)"
fi

echo "test_check_kache: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
