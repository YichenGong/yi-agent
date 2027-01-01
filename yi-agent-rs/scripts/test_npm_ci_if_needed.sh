#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TARGET="$SCRIPT_DIR/npm-ci-if-needed.sh"

pass=0
fail=0
ok() { echo "  PASS: $1"; pass=$((pass + 1)); }
no() { echo "  FAIL: $1"; fail=$((fail + 1)); }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

FAKE_BIN="$TMP/bin"
mkdir -p "$FAKE_BIN"
CALL_LOG="$TMP/npm-calls.log"
cat >"$FAKE_BIN/npm" <<'EOF'
#!/usr/bin/env bash
echo "$PWD|$*" >> "${FAKE_NPM_LOG}"
if [ "${FAKE_NPM_RC:-0}" != "0" ]; then
    exit "${FAKE_NPM_RC}"
fi
mkdir -p node_modules/.bin
exit 0
EOF
chmod +x "$FAKE_BIN/npm"

run_case() {
    local dir="$1"
    shift
    env PATH="$FAKE_BIN:$PATH" FAKE_NPM_LOG="$CALL_LOG" YI_FORCE_NPM_CI="" "$@" bash "$TARGET" "$dir"
}

# 1. Cold install runs npm ci and writes stamp
PKG="$TMP/pkg1"
mkdir -p "$PKG"
echo '{"lockfileVersion":3,"a":1}' > "$PKG/package-lock.json"
: > "$CALL_LOG"
if run_case "$PKG" >/dev/null 2>&1 \
    && [ "$(wc -l < "$CALL_LOG" | tr -d ' ')" = "1" ] \
    && [ -f "$PKG/node_modules/.package-lock.sha256" ]; then
    ok "cold install executes npm ci and writes sha256 stamp"
else
    no "cold install should execute npm ci and write stamp"
fi

# 2. Second run with unchanged lockfile skips npm ci
: > "$CALL_LOG"
OUT="$(run_case "$PKG" 2>&1)" || true
if [ "$(wc -l < "$CALL_LOG" | tr -d ' ')" = "0" ] && echo "$OUT" | grep -q "skip"; then
    ok "warm run with matching lockfile skips npm ci"
else
    no "warm run should skip npm ci (calls=$(wc -l < "$CALL_LOG"), out=$OUT)"
fi

# 3. Lockfile change triggers reinstall
echo '{"lockfileVersion":3,"a":2}' > "$PKG/package-lock.json"
: > "$CALL_LOG"
if run_case "$PKG" >/dev/null 2>&1 && [ "$(wc -l < "$CALL_LOG" | tr -d ' ')" = "1" ]; then
    ok "lockfile change triggers npm ci reinstall"
else
    no "lockfile change should trigger npm ci"
fi

# 4. Missing node_modules/.bin triggers reinstall even when stamp exists
rm -rf "$PKG/node_modules/.bin"
: > "$CALL_LOG"
if run_case "$PKG" >/dev/null 2>&1 && [ "$(wc -l < "$CALL_LOG" | tr -d ' ')" = "1" ]; then
    ok "missing node_modules/.bin triggers npm ci reinstall"
else
    no "missing node_modules/.bin should trigger npm ci"
fi

# 5. YI_FORCE_NPM_CI=1 forces reinstall even when stamp matches
: > "$CALL_LOG"
if run_case "$PKG" YI_FORCE_NPM_CI=1 >/dev/null 2>&1 && [ "$(wc -l < "$CALL_LOG" | tr -d ' ')" = "1" ]; then
    ok "YI_FORCE_NPM_CI=1 forces reinstall"
else
    no "YI_FORCE_NPM_CI=1 should force reinstall"
fi

# 6. Failed npm ci propagates non-zero exit and removes stale stamp
echo '{"lockfileVersion":3,"a":3}' > "$PKG/package-lock.json"
if ! run_case "$PKG" FAKE_NPM_RC=42 >/dev/null 2>&1 \
    && [ ! -f "$PKG/node_modules/.package-lock.sha256" ]; then
    ok "failed npm ci exits non-zero and clears stale stamp"
else
    no "failed npm ci must exit non-zero and clear stale stamp"
fi

# 7. Missing package-lock.json exits non-zero
EMPTY="$TMP/empty"
mkdir -p "$EMPTY"
if ! run_case "$EMPTY" >/dev/null 2>&1; then
    ok "missing package-lock.json fails closed"
else
    no "missing package-lock.json must fail"
fi

echo "test_npm_ci_if_needed: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
