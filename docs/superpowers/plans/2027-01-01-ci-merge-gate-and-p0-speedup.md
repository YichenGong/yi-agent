# Phase 1: Unified Path-Aware Merge Gate & `just ci` P0 Speedup Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement the unified path-aware merge gate (`just ci-merge <pre-merge-rev>`), wire it into `yi-agent-kanban-runner`'s merge prompt and `CLAUDE.md`, and deliver zero-risk P0 speedups to `just ci` (idempotent `npm ci`, parallel edition-aware `fmt-check`, removal of unused `build`, and overlapped `fast-checks`).

**Architecture:** All new CI orchestration and routing logic lives in focused, testable Bash scripts under `yi-agent-rs/scripts/` with companion `test_*.sh` self-tests registered in `run-fast-checks.sh`. `yi-agent-rs/justfile` delegates to these scripts without altering remote CI entrypoints (`just ci`, `just desktop-check`, `just kanban-ui-check`), and `tick.rs` updates the merge-turn prompt contract with explicit `PRE_MERGE` capture, `just ci-merge "$PRE_MERGE"`, and `git reset --hard "$PRE_MERGE"` rollback.

**Tech Stack:** Bash (POSIX/macOS/Linux/Git Bash compatible), Python 3 (for `cargo metadata` JSON parsing with fallback), Just (`yi-agent-rs/justfile`), Rust (`yi-agent-kanban-runner`).

## Global Constraints

- Merge-tree verification is mandatory: every merge into `main` must run `just ci-merge "$PRE_MERGE"` synchronously on the `--no-ff` merge tree before settling the card as `done`.
- Fail-closed routing: `ci-merge.sh` uses a strict allowlist for lightweight paths; missing/invalid `<pre-merge-rev>` exits `2`; empty diff or any unknown path falls back to full `just ci`.
- No check weakening: `--all-features`, `--all-targets`, `-D warnings`, `--profile ci`, `fail-fast = false`, all existing `fast-checks`, and all three `dep-gates.sh` fallback rules must remain intact.
- Keep `just build` recipe intact at `yi-agent-rs/justfile:67-68`; only remove `build` from `just ci`.
- Every new gate script must ship with a standalone `test_*.sh` covering positive and negative cases and be registered in `run-fast-checks.sh` (using a mocked `just` on a temp `PATH` for `test_run_ci.sh` to prevent recursion).
- Remote CI compatibility: `.github/workflows/ci.yml` and `.gitlab-ci.yml` invoke `just ci`, `just desktop-check`, and `just kanban-ui-check` on macOS, Linux, and Windows Git Bash; clean checkouts without `node_modules` must run full `npm ci`.
- Commit messages follow conventional commits (first line <= 72 chars), no `Co-Authored-By: Claude ...`.

---

### Task 1: `npm ci` SHA256 Idempotency (`npm-ci-if-needed.sh` + Self-Test + `justfile`)

**Files:**
- Create: `yi-agent-rs/scripts/npm-ci-if-needed.sh`
- Create: `yi-agent-rs/scripts/test_npm_ci_if_needed.sh`
- Modify: `yi-agent-rs/justfile:300-303` (`desktop-check`), `yi-agent-rs/justfile:333-338` (`kanban-ui-check`)

**Interfaces:**
- Consumes: `<dir>/package-lock.json`, optional env `YI_FORCE_NPM_CI` (`1` forces reinstall).
- Produces: `bash scripts/npm-ci-if-needed.sh <dir>` (writes `<dir>/node_modules/.package-lock.sha256`), `just npm-ci-stamp-check`.

- [ ] **Step 1: Write the failing self-test `yi-agent-rs/scripts/test_npm_ci_if_needed.sh`**

```bash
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
    env PATH="$FAKE_BIN:$PATH" FAKE_NPM_LOG="$CALL_LOG" "$@" bash "$TARGET" "$dir"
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
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `chmod +x yi-agent-rs/scripts/test_npm_ci_if_needed.sh && bash yi-agent-rs/scripts/test_npm_ci_if_needed.sh`
Expected: FAIL (`npm-ci-if-needed.sh: No such file or directory`).

- [ ] **Step 3: Implement `yi-agent-rs/scripts/npm-ci-if-needed.sh`**

```bash
#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
    echo "Usage: npm-ci-if-needed.sh <dir>" >&2
    exit 2
fi

DIR="$1"
LOCK="$DIR/package-lock.json"
if [ ! -f "$LOCK" ]; then
    echo "npm-ci-if-needed: missing $LOCK" >&2
    exit 1
fi

compute_sha256() {
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        return 1
    fi
}

STAMP="$DIR/node_modules/.package-lock.sha256"
WANT_SHA=""
if WANT_SHA="$(compute_sha256 "$LOCK")"; then
    if [ "${YI_FORCE_NPM_CI:-0}" = "0" ] || [ -z "${YI_FORCE_NPM_CI:-}" ]; then
        if [ -d "$DIR/node_modules" ] \
            && [ -d "$DIR/node_modules/.bin" ] \
            && [ -f "$STAMP" ] \
            && [ "$(cat "$STAMP")" = "$WANT_SHA" ]; then
            echo "npm-ci: skip ($DIR, lock sha256 matched)"
            exit 0
        fi
    fi
fi

rm -f "$STAMP"
(cd "$DIR" && npm ci)

if [ -n "$WANT_SHA" ] && [ -d "$DIR/node_modules" ]; then
    printf '%s\n' "$WANT_SHA" > "$STAMP"
fi
```

- [ ] **Step 4: Wire `npm-ci-if-needed.sh` into `yi-agent-rs/justfile`**

Update `desktop-check:` (`yi-agent-rs/justfile:300-303`) to:
```justfile
desktop-check:
    bash scripts/npm-ci-if-needed.sh ../desktop
    cd ../desktop && npx tsc --noEmit
    cd ../desktop && npx vitest run
```

Update `kanban-ui-check:` (`yi-agent-rs/justfile:333-338`) to:
```justfile
kanban-ui-check:
    bash scripts/npm-ci-if-needed.sh kanban/sdk
    cd kanban/sdk && npm run build
    bash scripts/npm-ci-if-needed.sh kanban/ui
    cd kanban/ui && npx tsc --noEmit
    cd kanban/ui && npx vitest run
```

Add recipe near `affected-check` in `yi-agent-rs/justfile`:
```justfile
npm-ci-stamp-check:
    bash scripts/test_npm_ci_if_needed.sh
```

- [ ] **Step 5: Run self-test to verify it passes**

Run: `chmod +x yi-agent-rs/scripts/npm-ci-if-needed.sh && cd yi-agent-rs && just npm-ci-stamp-check`
Expected: `test_npm_ci_if_needed: 7 passed, 0 failed` and exit `0`.

- [ ] **Step 6: Commit Task 1**

```bash
git add yi-agent-rs/scripts/npm-ci-if-needed.sh yi-agent-rs/scripts/test_npm_ci_if_needed.sh yi-agent-rs/justfile
git commit -m "chore(ci): make npm ci idempotent via package-lock sha256 stamp"
```

---

### Task 2: Parallel Edition-Aware `fmt-check` (`fmt-check-parallel.sh` + Self-Test + `justfile`)

**Files:**
- Create: `yi-agent-rs/scripts/fmt-check-parallel.sh`
- Create: `yi-agent-rs/scripts/test_fmt_check_parallel.sh`
- Modify: `yi-agent-rs/justfile:19-20` (`fmt-check`)

**Interfaces:**
- Consumes: `cargo metadata --no-deps --format-version 1`, `rustfmt`, optional env `FMT_CHECK_JOBS`.
- Produces: `bash scripts/fmt-check-parallel.sh`, `just fmt-check`, `just fmt-check-test`.

- [ ] **Step 1: Write the failing self-test `yi-agent-rs/scripts/test_fmt_check_parallel.sh`**

```bash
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
: > "$CALL_LOG"
if env PATH="$FAKE_BIN:$PATH" FAKE_METADATA_FILE="$META" FAKE_RUSTFMT_LOG="$CALL_LOG" FMT_CHECK_JOBS=2 bash "$TARGET" >/dev/null 2>&1 \
    && grep -q -- "--edition 2024 --check" "$CALL_LOG" \
    && grep -q -- "--edition 2021 --check" "$CALL_LOG" \
    && grep -q "/tmp/a/src/lib.rs" "$CALL_LOG" \
    && grep -q "/tmp/b/src/main.rs" "$CALL_LOG"; then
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
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `chmod +x yi-agent-rs/scripts/test_fmt_check_parallel.sh && bash yi-agent-rs/scripts/test_fmt_check_parallel.sh`
Expected: FAIL (`fmt-check-parallel.sh: No such file or directory`).

- [ ] **Step 3: Implement `yi-agent-rs/scripts/fmt-check-parallel.sh`**

```bash
#!/usr/bin/env bash
set -euo pipefail

if ! command -v python3 >/dev/null 2>&1; then
    exec cargo fmt --all -- --check
fi

detect_jobs() {
    if [ -n "${FMT_CHECK_JOBS:-}" ]; then
        echo "$FMT_CHECK_JOBS"
        return
    fi
    local cpus
    cpus="$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)"
    if [ "$cpus" -gt 8 ]; then
        echo 8
    elif [ "$cpus" -lt 1 ]; then
        echo 1
    else
        echo "$cpus"
    fi
}

JOBS="$(detect_jobs)"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

cargo metadata --no-deps --format-version 1 > "$TMP_DIR/metadata.json"

python3 - "$TMP_DIR/metadata.json" "$TMP_DIR" "$JOBS" <<'PY'
import json, os, sys

meta_path, out_dir, jobs = sys.argv[1], sys.argv[2], max(1, int(sys.argv[3]))
with open(meta_path, "r", encoding="utf-8") as f:
    meta = json.load(f)

buckets = {}
seen = set()
for pkg in meta.get("packages", []):
    pkg_ed = pkg.get("edition", "2021")
    for tgt in pkg.get("targets", []):
        src = tgt.get("src_path")
        if not src or src in seen:
            continue
        seen.add(src)
        ed = tgt.get("edition") or pkg_ed
        buckets.setdefault(ed, []).append(src)

manifest_lines = []
for ed, files in sorted(buckets.items()):
    files.sort()
    shard_count = min(jobs, len(files))
    shards = [[] for _ in range(shard_count)]
    for idx, path in enumerate(files):
        shards[idx % shard_count].append(path)
    for s_idx, shard in enumerate(shards):
        if not shard:
            continue
        shard_file = os.path.join(out_dir, f"shard-{ed}-{s_idx}.list")
        with open(shard_file, "w", encoding="utf-8") as sf:
            for p in shard:
                sf.write(p + "\n")
        manifest_lines.append(f"{ed}\t{shard_file}\n")

with open(os.path.join(out_dir, "shards.tsv"), "w", encoding="utf-8") as mf:
    mf.writelines(manifest_lines)
PY

if [ ! -s "$TMP_DIR/shards.tsv" ]; then
    exit 0
fi

pids=()
labels=()
logs=()
idx=0
while IFS=$'\t' read -r ed shard_file; do
    [ -z "$ed" ] && continue
    files=()
    while IFS= read -r f; do
        [ -n "$f" ] && files+=("$f")
    done < "$shard_file"
    [ "${#files[@]}" -eq 0 ] && continue
    log="$TMP_DIR/log-$idx.txt"
    rustfmt --edition "$ed" --check "${files[@]}" >"$log" 2>&1 &
    pids+=("$!")
    labels+=("edition=$ed shard=$idx")
    logs+=("$log")
    idx=$((idx + 1))
done < "$TMP_DIR/shards.tsv"

failed=0
for i in "${!pids[@]}"; do
    if ! wait "${pids[$i]}"; then
        echo "=== fmt-check FAILED (${labels[$i]}) ===" >&2
        cat "${logs[$i]}" >&2
        failed=1
    fi
done

exit "$failed"
```

- [ ] **Step 4: Wire `fmt-check-parallel.sh` into `yi-agent-rs/justfile`**

Update `fmt-check:` (`yi-agent-rs/justfile:19-20`) to:
```justfile
fmt-check:
    bash scripts/fmt-check-parallel.sh
```

Add recipe:
```justfile
fmt-check-test:
    bash scripts/test_fmt_check_parallel.sh
```

- [ ] **Step 5: Run self-test and real workspace `just fmt-check`**

Run: `chmod +x yi-agent-rs/scripts/fmt-check-parallel.sh && cd yi-agent-rs && just fmt-check-test && just fmt-check`
Expected: `test_fmt_check_parallel: 3 passed, 0 failed` and `just fmt-check` exits `0`.

- [ ] **Step 6: Commit Task 2**

```bash
git add yi-agent-rs/scripts/fmt-check-parallel.sh yi-agent-rs/scripts/test_fmt_check_parallel.sh yi-agent-rs/justfile
git commit -m "perf(ci): parallelize fmt-check by edition shards"
```

---

### Task 3: `just ci` P0 Orchestration (`run-ci.sh` — Drop `build`, Overlap `fast-checks`)

**Files:**
- Create: `yi-agent-rs/scripts/run-ci.sh`
- Create: `yi-agent-rs/scripts/test_run_ci.sh`
- Modify: `yi-agent-rs/justfile:279-281` (`ci`)

**Interfaces:**
- Consumes: `just fmt-check`, `just fast-checks`, `just lint`, `just test`, `just bindings-diff-check`, `just dep-gates`, `scripts/auto-reclaim-main.sh`.
- Produces: `bash scripts/run-ci.sh`, `just ci`, `just run-ci-check`.

- [ ] **Step 1: Write the failing self-test `yi-agent-rs/scripts/test_run_ci.sh`**

```bash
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
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `chmod +x yi-agent-rs/scripts/test_run_ci.sh && bash yi-agent-rs/scripts/test_run_ci.sh`
Expected: FAIL (`run-ci.sh: No such file or directory`).

- [ ] **Step 3: Implement `yi-agent-rs/scripts/run-ci.sh`**

```bash
#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"

# 1. Fast fail on formatting first
just fmt-check

# 2. Overlap read-only fast-checks with foreground Cargo lint -> test -> bindings-diff-check
FAST_LOG="$(mktemp)"
FAST_PID=""
cleanup() {
    if [ -n "$FAST_PID" ] && kill -0 "$FAST_PID" 2>/dev/null; then
        kill "$FAST_PID" 2>/dev/null || true
        wait "$FAST_PID" 2>/dev/null || true
    fi
    rm -f "$FAST_LOG"
}
trap cleanup EXIT

just fast-checks >"$FAST_LOG" 2>&1 &
FAST_PID=$!

FG_RC=0
if ! just lint; then
    FG_RC=$?
elif ! just test; then
    FG_RC=$?
elif ! just bindings-diff-check; then
    FG_RC=$?
fi

FAST_RC=0
if ! wait "$FAST_PID"; then
    FAST_RC=$?
fi
FAST_PID=""

if [ "$FAST_RC" -ne 0 ]; then
    echo "=== fast-checks FAILED (exit $FAST_RC) ===" >&2
    cat "$FAST_LOG" >&2
else
    cat "$FAST_LOG"
fi

if [ "$FG_RC" -ne 0 ]; then
    exit "$FG_RC"
fi
if [ "$FAST_RC" -ne 0 ]; then
    exit "$FAST_RC"
fi

# 3. Conditional dependency gates (msrv-check + audit)
just dep-gates

echo "CI passed"
if [ "${YI_SKIP_AUTO_RECLAIM:-0}" != "1" ]; then
    bash "$SCRIPT_DIR/auto-reclaim-main.sh"
fi
```

- [ ] **Step 4: Wire `run-ci.sh` into `yi-agent-rs/justfile`**

Update `ci:` (`yi-agent-rs/justfile:279-281`) to:
```justfile
ci:
    bash scripts/run-ci.sh
```

Add recipe:
```justfile
run-ci-check:
    bash scripts/test_run_ci.sh
```

(Verify `build:` at `yi-agent-rs/justfile:67-68` remains untouched.)

- [ ] **Step 5: Run self-test to verify it passes**

Run: `chmod +x yi-agent-rs/scripts/run-ci.sh && cd yi-agent-rs && just run-ci-check`
Expected: `test_run_ci: 3 passed, 0 failed`.

- [ ] **Step 6: Commit Task 3**

```bash
git add yi-agent-rs/scripts/run-ci.sh yi-agent-rs/scripts/test_run_ci.sh yi-agent-rs/justfile
git commit -m "perf(ci): drop unused build step and overlap fast-checks in just ci"
```

---

### Task 4: Unified Path-Aware Merge Gate (`ci-merge.sh` + 12-Case Negative Self-Test + `run-fast-checks.sh`)

**Files:**
- Create: `yi-agent-rs/scripts/ci-merge.sh`
- Create: `yi-agent-rs/scripts/test_ci_merge.sh`
- Modify: `yi-agent-rs/justfile` (add `ci-merge` and `ci-merge-check` recipes)
- Modify: `yi-agent-rs/scripts/run-fast-checks.sh:5-18` (`DEFAULT_CHECKS`)

**Interfaces:**
- Consumes: `<pre-merge-rev>`, optional `--dry-run`, optional test hooks `FAKE_DIFF` and `CI_MERGE_VALIDATE_REV=1`.
- Produces: `just ci-merge <pre-merge-rev> [--dry-run]`, `just ci-merge-check`, and registers `ci-merge-check`, `fmt-check-test`, `npm-ci-stamp-check`, `run-ci-check` in `DEFAULT_CHECKS`.

- [ ] **Step 1: Write the failing 12-case self-test `yi-agent-rs/scripts/test_ci_merge.sh`**

```bash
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
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `chmod +x yi-agent-rs/scripts/test_ci_merge.sh && bash yi-agent-rs/scripts/test_ci_merge.sh`
Expected: FAIL (`ci-merge.sh: No such file or directory`).

- [ ] **Step 3: Implement `yi-agent-rs/scripts/ci-merge.sh`**

```bash
#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
RS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

usage() {
    echo "Usage: ci-merge.sh <pre-merge-rev> [--dry-run]" >&2
}

if [ "$#" -lt 1 ] || [ -z "$1" ] || [[ "$1" == -* ]]; then
    usage
    exit 2
fi

PRE_MERGE_REV="$1"
shift

DRY_RUN=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --dry-run) DRY_RUN=1 ;;
        *)
            echo "ci-merge: unknown argument: $1" >&2
            usage
            exit 2
            ;;
    esac
    shift
done

TOPLEVEL="$(git -C "$RS_DIR" rev-parse --show-toplevel 2>/dev/null || true)"
if [ -z "${FAKE_DIFF+x}" ] || [ "${CI_MERGE_VALIDATE_REV:-0}" = "1" ]; then
    if [ -z "$TOPLEVEL" ]; then
        echo "ci-merge: not inside a git worktree" >&2
        exit 2
    fi
    if ! git -C "$TOPLEVEL" rev-parse --verify --quiet "${PRE_MERGE_REV}^{commit}" >/dev/null; then
        echo "ci-merge: invalid pre-merge commit rev: $PRE_MERGE_REV" >&2
        exit 2
    fi
fi

DIFF_FILES=""
if [ -n "${FAKE_DIFF+x}" ]; then
    DIFF_FILES="$(printf '%s\n' "$FAKE_DIFF" | sed '/^$/d' | sort -u)"
else
    DIFF_FILES="$(git -C "$TOPLEVEL" diff --name-only "${PRE_MERGE_REV}..HEAD" | sed '/^$/d' | sort -u)"
fi

need_full_ci=0
has_docs=0
has_desktop_web=0
has_desktop_tauri=0
has_protocol_or_bindings=0
has_kanban_ui=0

if [ -z "$DIFF_FILES" ]; then
    echo "ci-merge: empty diff for ${PRE_MERGE_REV}..HEAD; falling back to full just ci" >&2
    need_full_ci=1
else
    while IFS= read -r p; do
        [ -z "$p" ] && continue

        # Cross-boundary protocol / generated bindings detection
        case "$p" in
            yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs|\
            yi-agent-rs/crates/yi-agent-app-server/src/protocol/*|\
            desktop/src/lib/generated/*)
                has_protocol_or_bindings=1
                ;;
        esac

        # Strict lightweight allowlists; everything else conservatively falls back to full ci
        case "$p" in
            docs/*|CLAUDE.md|AGENTS.md|README.md|README.en.md|LICENSE|\
            .yi-agent/*.md|.yi-agent/skills/*.md|.yi-agent/skills/*/*.md|.yi-agent/skills/*/*/*.md)
                has_docs=1
                ;;
            desktop/src-tauri/*)
                has_desktop_tauri=1
                ;;
            desktop/scripts/*)
                need_full_ci=1
                has_desktop_web=1
                ;;
            desktop/*)
                has_desktop_web=1
                ;;
            yi-agent-rs/kanban/*|plugins/superpowers-kanban/*)
                has_kanban_ui=1
                case "$p" in
                    *.rs|*/Cargo.toml|*/Cargo.lock)
                        need_full_ci=1
                        ;;
                esac
                ;;
            *)
                need_full_ci=1
                ;;
        esac
    done <<< "$DIFF_FILES"
fi

PLAN=()
add_step() {
    local step="$1"
    local existing
    for existing in "${PLAN[@]+"${PLAN[@]}"}"; do
        if [ "$existing" = "$step" ]; then
            return
        fi
    done
    PLAN+=("$step")
}

if [ "$need_full_ci" -eq 1 ]; then
    add_step "ci"
elif [ "$has_docs" -eq 1 ] && [ "$has_desktop_web" -eq 0 ] && [ "$has_desktop_tauri" -eq 0 ] && [ "$has_kanban_ui" -eq 0 ]; then
    add_step "model-setup-docs-check"
    add_step "secret-check"
else
    if [ "$has_docs" -eq 1 ]; then
        add_step "model-setup-docs-check"
    fi
    add_step "secret-check"
fi

if [ "$has_desktop_web" -eq 1 ] || [ "$has_protocol_or_bindings" -eq 1 ]; then
    add_step "desktop-check"
fi
if [ "$has_desktop_tauri" -eq 1 ]; then
    add_step "desktop-rust-check"
fi
if [ "$has_kanban_ui" -eq 1 ]; then
    add_step "kanban-ui-check"
fi

echo "PLAN: ${PLAN[*]}"
if [ "$DRY_RUN" -eq 1 ]; then
    exit 0
fi

ran_ci=0
for step in "${PLAN[@]}"; do
    echo "=== ci-merge: running 'just $step' ==="
    (cd "$RS_DIR" && just "$step")
    if [ "$step" = "ci" ]; then
        ran_ci=1
    fi
done

if [ "$ran_ci" -eq 0 ]; then
    echo "CI merge passed"
    if [ "${YI_SKIP_AUTO_RECLAIM:-0}" != "1" ]; then
        bash "$SCRIPT_DIR/auto-reclaim-main.sh"
    fi
fi
```

- [ ] **Step 4: Register `ci-merge` / `ci-merge-check` in `yi-agent-rs/justfile` and append all 4 self-tests to `yi-agent-rs/scripts/run-fast-checks.sh`**

Add to `yi-agent-rs/justfile`:
```justfile
ci-merge pre_merge_rev *flags:
    bash scripts/ci-merge.sh "{{pre_merge_rev}}" {{flags}}

ci-merge-check:
    bash scripts/test_ci_merge.sh
```

In `yi-agent-rs/scripts/run-fast-checks.sh`, append to `DEFAULT_CHECKS`:
```bash
    ci-merge-check
    fmt-check-test
    npm-ci-stamp-check
    run-ci-check
```

- [ ] **Step 5: Run all script self-tests and `just fast-checks`**

Run: `chmod +x yi-agent-rs/scripts/ci-merge.sh && cd yi-agent-rs && just ci-merge-check && just fast-checks && bash scripts/test_run_fast_checks.sh`
Expected: `test_ci_merge: 14 passed, 0 failed`, `fast-checks: 16/16 passed`, `test_run_fast_checks.sh` passes.

- [ ] **Step 6: Commit Task 4**

```bash
git add yi-agent-rs/scripts/ci-merge.sh yi-agent-rs/scripts/test_ci_merge.sh yi-agent-rs/justfile yi-agent-rs/scripts/run-fast-checks.sh
git commit -m "feat(ci): add path-aware merge gate just ci-merge with negative self-tests"
```

---

### Task 5: Update `queued_merge_objective` & Unit Tests in `tick.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs:114-154` (`queued_merge_objective`)
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs:411-450` (`merge_authorization_is_explicit_and_location_safe`)

**Interfaces:**
- Consumes: `just ci-merge <pre-merge-rev>` from Task 4.
- Produces: updated merge-turn prompt emitted by `queued_merge_objective(card_id, source_branch, base_branch, target_worktree, state_dir)`.

- [ ] **Step 1: Add failing assertions to `merge_authorization_is_explicit_and_location_safe` in `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs`**

Append these assertions to `merge_authorization_is_explicit_and_location_safe` (keeping all existing assertions intact):
```rust
        assert!(msg.contains("PRE_MERGE=$(git rev-parse HEAD)"));
        assert!(msg.contains("git merge --no-ff 'kanban/card-1'"));
        assert!(msg.contains("cd yi-agent-rs && just ci-merge \"$PRE_MERGE\""));
        assert!(msg.contains("git reset --hard \"$PRE_MERGE\""));
        assert!(msg.contains(
            "yi-agent kanban state 'card-1' needs_you --detail '<reason>' --state-dir '/p/.yi-agent/kanban'"
        ));
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(merge_authorization_is_explicit_and_location_safe)'`
Expected: FAIL on the new assertions.

- [ ] **Step 3: Update `queued_merge_objective` in `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs:114-154`**

Replace the merge & verification instruction lines inside `queued_merge_objective` while preserving all existing scope/sandbox/slot/location/settlement phrases:
```rust
        "In the target worktree {target}, record `PRE_MERGE=$(git rev-parse HEAD)`, then run \
         `git merge --no-ff {source}` into `{base_branch}` (resolving any conflicts in place and \
         committing the merge commit); do not merge inside the development worktree.\n\
         The merge slot is already held by the daemon — do **not** call \
         `yi-agent kanban merge-request`.\n\
         Run the merge and the project's verification **synchronously** in {target}: \
         `cd yi-agent-rs && just ci-merge \"$PRE_MERGE\"`. Wait for the verification command and \
         any writers to exit before proceeding; do not leave background builds, tests, or git \
         processes running when you report the outcome.\n\
         If `just ci-merge \"$PRE_MERGE\"` fails and cannot be safely fixed in this turn, roll back \
         `{base_branch}` in {target} with `git reset --hard \"$PRE_MERGE\"` and report \
         `yi-agent kanban state {card} needs_you --detail '<reason>' --state-dir {state}`.\n\
         Do not push, do not delete the source branch, and do not delete the development worktree.\n\
         When verification succeeds and `git merge-base --is-ancestor {source} {base}` succeeds, \
         report `yi-agent kanban state {card} done --state-dir {state}`.\n\
         Do not call `yi-agent kanban merge-finish` — the daemon releases the merge slot once your \
         turn ends."
```

- [ ] **Step 4: Run `yi-agent-kanban-runner` tick tests**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(tick::)'`
Expected: PASS (all tick tests green).

- [ ] **Step 5: Commit Task 5**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs
git commit -m "feat(kanban): wire just ci-merge and rollback into queued_merge_objective"
```

---

### Task 6: Converge `CLAUDE.md` Gate Policy & Sync Project Management Docs

**Files:**
- Modify: `CLAUDE.md:24-44`
- Modify: `docs/project-management/ci-cd.md` (append Phase 1 item with verifiable criteria)
- Modify: `docs/project-management/README.md` (update counts if a new requirement item is added)

- [ ] **Step 1: Update `CLAUDE.md` CI policy & quick-reference table**

Replace lines 27–30 of `CLAUDE.md` with:
```markdown
- **开发轮（worktree 内提交前）**：在 `yi-agent-rs/` 下跑 `cargo fmt --all` 和 `just ci-fast` 全绿（增量 fmt + 定向 clippy + `test-affected` + `secret-check`）；若改动了桌面前端 / Tauri Rust / 看板 UI，同步跑对应的局部检查（`just desktop-check` / `just desktop-rust-check` / `just kanban-ui-check`）。**不再要求**在合并锁外预先空跑全量 `just ci`。
- **合并轮（`main` 合并树上）**：合并前记录 `PRE_MERGE=$(git rev-parse HEAD)`，执行 `git merge --no-ff <branch>` 后，统一在 `yi-agent-rs/` 下执行 `just ci-merge "$PRE_MERGE"` 作为唯一权威门禁（按 diff 路径自动路由文档/前端/Tauri/看板 UI/全量 `just ci`，跨界改动自动叠加；若失败且无法安全修复则 `git reset --hard "$PRE_MERGE"` 回滚）。远端 CI 与手动全量仍以 `just ci` 为入口（`msrv-check` 与 `audit` 在 `Cargo.toml`/`Cargo.lock` 有改动时自动触发，远端无条件执行，强制全部门禁用 `just ci-full`）。
- 改动依赖后同步更新 `rust-version`（取非可选依赖图中的最高值，`msrv-check` 会用该工具链实编）。
- **纯文档改动**（仅 `docs/`、`CLAUDE.md`、`README.md` 等）仍走 worktree + `git merge --no-ff`，合并轮执行 `just ci-merge "$PRE_MERGE"` 会自动路由至文档类轻门禁（`model-setup-docs-check` + `secret-check`），免跑全量 Rust 编译与单测。
```

Add row to the `## 测试与构建速查` table in `CLAUDE.md`:
```markdown
| 合并权威门禁（路径感知） | `just ci-merge <pre-merge-rev>`（合并后在 `main` 上执行，自动路由并叠加跨界检查） |
```

- [ ] **Step 2: Update `docs/project-management/ci-cd.md` and `docs/project-management/README.md`**

Record Phase 1 (`just ci-merge` + `just ci` P0 speedup) as `[x]` with verifiable paths (`yi-agent-rs/scripts/ci-merge.sh`, `yi-agent-rs/scripts/run-ci.sh`, `yi-agent-rs/scripts/fmt-check-parallel.sh`, `yi-agent-rs/scripts/npm-ci-if-needed.sh`, `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs`) and keep counts in `docs/project-management/README.md` in sync.

- [ ] **Step 3: Run full development-turn verification in worktree**

Run:
```bash
cd yi-agent-rs \
  && cargo fmt --all \
  && just ci-fast \
  && just ci-merge "$(git merge-base main HEAD)" --dry-run
```
Expected: `ci-fast` passes cleanly, and `--dry-run` prints `PLAN: ci`.

- [ ] **Step 4: Commit Task 6**

```bash
git add CLAUDE.md docs/project-management/ci-cd.md docs/project-management/README.md
git commit -m "docs(ci): converge CLAUDE.md on ci-fast in dev turns and ci-merge on main"
```
