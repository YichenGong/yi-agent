#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TARGET="$SCRIPT_DIR/fmt-check-parallel.sh"

pass=0
fail=0
ok() { echo "  PASS: $1"; pass=$((pass + 1)); }
no() { echo "  FAIL: $1"; fail=$((fail + 1)); }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

FAKE_BIN="$TMP/bin"
mkdir -p "$FAKE_BIN"
CALL_LOG="$TMP/rustfmt-calls.log"

cat >"$FAKE_BIN/cargo" <<'EOF'
#!/usr/bin/env bash
if [ "$1" = "metadata" ]; then
    cat "${FAKE_METADATA_FILE}"
    exit 0
fi
echo "unexpected cargo args: $*" >&2
exit 1
EOF

cat >"$FAKE_BIN/rustfmt" <<'EOF'
#!/usr/bin/env bash
echo "$*" >> "${FAKE_RUSTFMT_LOG}"
for arg in "$@"; do
    if [ -n "${FAIL_PATTERN:-}" ] && [[ "$arg" == *"$FAIL_PATTERN"* ]]; then
        echo "Diff in $arg"
        exit 1
    fi
done
exit 0
EOF
chmod +x "$FAKE_BIN/cargo" "$FAKE_BIN/rustfmt"

META="$TMP/meta.json"
cat >"$META" <<'EOF'
{
  "packages": [
    {
      "name": "crate-a",
      "edition": "2024",
      "targets": [
        {"src_path": "/tmp/a/src/lib.rs", "edition": "2024"},
        {"src_path": "/tmp/a/tests/t1.rs", "edition": "2024"}
      ]
    },
    {
      "name": "crate-b",
      "edition": "2021",
      "targets": [
        {"src_path": "/tmp/b/src/main.rs", "edition": "2021"}
      ]
    }
  ]
}
EOF

# 1. Mixed 2021 and 2024 editions invoke rustfmt with matching --edition flags
#    (edition flag and file must appear on the same invocation line, so a
#    cross-edition bucketing bug cannot slip through)
: > "$CALL_LOG"
if env PATH="$FAKE_BIN:$PATH" FAKE_METADATA_FILE="$META" FAKE_RUSTFMT_LOG="$CALL_LOG" FMT_CHECK_JOBS=2 bash "$TARGET" >/dev/null 2>&1 \
    && grep -q -- "--edition 2024 --check" "$CALL_LOG" \
    && grep -q -- "--edition 2021 --check" "$CALL_LOG" \
    && grep -q "/tmp/a/src/lib.rs" "$CALL_LOG" \
    && grep -q "/tmp/b/src/main.rs" "$CALL_LOG" \
    && grep -q -- "--edition 2024 --check.*/tmp/a/src/lib\.rs" "$CALL_LOG" \
    && grep -q -- "--edition 2021 --check.*/tmp/b/src/main\.rs" "$CALL_LOG"; then
    ok "groups targets by edition and invokes rustfmt --check"
else
    no "should group targets by edition and invoke rustfmt --check"
fi

# 2. Single shard failure exits non-zero and prints diff output
: > "$CALL_LOG"
OUT="$(env PATH="$FAKE_BIN:$PATH" FAKE_METADATA_FILE="$META" FAKE_RUSTFMT_LOG="$CALL_LOG" FAIL_PATTERN="t1.rs" FMT_CHECK_JOBS=2 bash "$TARGET" 2>&1)" && RC=0 || RC=$?
if [ "$RC" -ne 0 ] && echo "$OUT" | grep -q "Diff in /tmp/a/tests/t1.rs"; then
    ok "shard failure propagates non-zero exit and prints diff"
else
    no "shard failure must exit non-zero and print diff (rc=$RC, out=$OUT)"
fi

# 3. Multiple shard failures report all failed shards
: > "$CALL_LOG"
OUT="$(env PATH="$FAKE_BIN:$PATH" FAKE_METADATA_FILE="$META" FAKE_RUSTFMT_LOG="$CALL_LOG" FAIL_PATTERN="/tmp/" FMT_CHECK_JOBS=2 bash "$TARGET" 2>&1)" && RC=0 || RC=$?
if [ "$RC" -ne 0 ] \
    && echo "$OUT" | grep -q "Diff in /tmp/a/src/lib.rs" \
    && echo "$OUT" | grep -q "Diff in /tmp/b/src/main.rs"; then
    ok "multiple shard failures report all failed shards"
else
    no "multiple shard failures must report all diffs (rc=$RC, out=$OUT)"
fi

echo "test_fmt_check_parallel: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
