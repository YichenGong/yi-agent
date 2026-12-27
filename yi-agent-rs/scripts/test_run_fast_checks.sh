#!/usr/bin/env bash
# run-fast-checks.sh 的行为自测（验证全绿、单项失败、多项失败退出码与日志回显）。
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET="$SCRIPT_DIR/run-fast-checks.sh"

pass=0
fail=0
ok() { printf 'ok   - %s\n' "$1"; pass=$((pass + 1)); }
no() { printf 'FAIL - %s\n' "$1" >&2; fail=$((fail + 1)); }

if ! TMP="$(mktemp -d)"; then printf 'error: mktemp -d failed\n' >&2; exit 1; fi
trap 'rm -rf "$TMP"' EXIT

# 假 just：根据 recipe 名决定成功/失败及输出
cat >"$TMP/just" <<'EOF'
#!/usr/bin/env bash
case "$1" in
  ok-*)
    echo "passed $1"
    exit 0
    ;;
  fail-a)
    echo "boom from fail-a" >&2
    exit 2
    ;;
  fail-b)
    echo "boom from fail-b" >&2
    exit 3
    ;;
  *)
    echo "unexpected recipe $1" >&2
    exit 99
    ;;
esac
EOF
chmod +x "$TMP/just"

# 1. 全绿
out="$(PATH="$TMP:$PATH" FAST_CHECKS_LIST="ok-1 ok-2 ok-3" bash "$TARGET" 2>&1)"
rc=$?
if [ "$rc" -eq 0 ] && printf '%s' "$out" | grep -q "3/3 passed"; then
  ok "all passing checks return 0 with summary"
else
  no "all passing checks (rc=$rc out=$out)"
fi

# 2. 单项失败必须非零并回显失败日志
out="$(PATH="$TMP:$PATH" FAST_CHECKS_LIST="ok-1 fail-a ok-2" bash "$TARGET" 2>&1)"
rc=$?
if [ "$rc" -ne 0 ] && printf '%s' "$out" | grep -q "fail-a" && printf '%s' "$out" | grep -q "boom from fail-a"; then
  ok "single failing check exits non-zero and prints log"
else
  no "single failing check (rc=$rc out=$out)"
fi

# 3. 多项失败必须同时报告全部失败项（不吞错）
out="$(PATH="$TMP:$PATH" FAST_CHECKS_LIST="ok-1 fail-a fail-b ok-2" bash "$TARGET" 2>&1)"
rc=$?
if [ "$rc" -ne 0 ] \
  && printf '%s' "$out" | grep -q "boom from fail-a" \
  && printf '%s' "$out" | grep -q "boom from fail-b"; then
  ok "multiple failing checks report all failures"
else
  no "multiple failing checks (rc=$rc out=$out)"
fi

printf '\n%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
