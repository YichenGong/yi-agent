# CI Testing Rationalization & Desktop Rust Gate Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Wire the 227 Tauri Rust tests (`desktop/src-tauri`) into GitHub Actions and GitLab CI via `just desktop-rust-check`, remove duplicated CI execution (`runtime-lifecycle-check` on GitLab and `kanban-workspace-check` on both CIs), and retire the two single-point half-built gates (`test-count-check` and `coverage-floor`).

**Architecture:** Add a self-contained runner script `desktop/scripts/test-tauri-rust.sh` that supplies minimal placeholder `desktop/dist/` and `desktop/src-tauri/binaries/yi-agent-<host-triple>` only when missing, cleans up only what it created on `EXIT`, and runs `cargo test --manifest-path desktop/src-tauri/Cargo.toml "$@"`. Expose it as `just desktop-rust-check` and wire it into GitHub `macos` and GitLab `ci-push`. Remove redundant CI steps and half-built gate scripts/recipes, then update `CLAUDE.md` and `docs/project-management/`.

**Tech Stack:** Bash, Just (`yi-agent-rs/justfile`), Cargo / Tauri 2 (`desktop/src-tauri`), GitHub Actions (`.github/workflows/ci.yml`), GitLab CI (`.gitlab-ci.yml`).

## Global Constraints

- Never modify `main` directly; all implementation happens in a git worktree on a dedicated branch.
- `just ci` must remain runnable in a pure Linux Rust container without Node or macOS GUI dependencies (GitLab `ci-mr` uses `rust:latest`).
- `desktop/scripts/test-tauri-rust.sh` must never overwrite or delete pre-existing `desktop/dist/` or `desktop/src-tauri/binaries/yi-agent-<triple>` files, and must never hardcode `target/` paths (must pass `just desktop-target-dir-check`).
- Do not remove `kanban-workspace-check` or `kanban-check` from `yi-agent-rs/justfile` (retained for local targeted development).
- Do not touch the 8 unwired peripheral script self-tests (`test_build_rerun_paths.sh`, etc.) or wire `test:browser:*` in this plan.
- `CLAUDE.md` `just ci` dependency count must match the exact number of dependencies on `ci:` in `yi-agent-rs/justfile` (23 after removing `test-count-check`).
- `docs/project-management/` uses only `[x]`, `[ ]`, `[-]` (never `[~]`) and `docs/project-management/README.md` counts must match the module files.

---

### Task 1: Add `desktop/scripts/test-tauri-rust.sh` and `just desktop-rust-check`

**Files:**
- Create: `desktop/scripts/test-tauri-rust.sh`
- Modify: `yi-agent-rs/justfile`

**Interfaces:**
- Produces: executable `desktop/scripts/test-tauri-rust.sh` (accepts arbitrary `cargo test` args via `"$@"`, exits with `cargo test`'s exit code; supports `DESKTOP_TAURI_CARGO_BIN` env override for unit/smoke verification if needed, defaulting to `cargo`).
- Produces: `just desktop-rust-check *ARGS` recipe in `yi-agent-rs/justfile`.

- [ ] **Step 1: Write `desktop/scripts/test-tauri-rust.sh`**

Create `desktop/scripts/test-tauri-rust.sh` with the following content and `chmod +x`:

```bash
#!/usr/bin/env bash
# Run desktop/src-tauri Rust tests in any checkout (including clean CI checkouts
# where gitignored `desktop/dist/` and `desktop/src-tauri/binaries/yi-agent-<triple>`
# do not exist yet).
#
# Invariants:
#   - Never overwrite or delete pre-existing `desktop/dist` or sidecar binaries.
#   - Only clean up placeholder files/directories created by this invocation.
#   - Do not hardcode any Cargo target directory (respects CARGO_TARGET_DIR).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" # desktop/
MANIFEST="$HERE/src-tauri/Cargo.toml"
CARGO_BIN="${DESKTOP_TAURI_CARGO_BIN:-cargo}"

TRIPLE="$(rustc -vV | awk '/^host:/ {print $2}')"
if [ -z "$TRIPLE" ]; then
    echo "error: failed to determine rustc host triple" >&2
    exit 1
fi

DIST_DIR="$HERE/dist"
DIST_INDEX="$DIST_DIR/index.html"
BIN_DIR="$HERE/src-tauri/binaries"
BIN_FILE="$BIN_DIR/yi-agent-$TRIPLE"

CREATED_DIST=0
CREATED_INDEX=0
CREATED_BIN_DIR=0
CREATED_BIN=0

cleanup() {
    if [ "$CREATED_BIN" -eq 1 ]; then
        rm -f "$BIN_FILE"
    fi
    if [ "$CREATED_BIN_DIR" -eq 1 ]; then
        rmdir "$BIN_DIR" 2>/dev/null || true
    fi
    if [ "$CREATED_INDEX" -eq 1 ]; then
        rm -f "$DIST_INDEX"
    fi
    if [ "$CREATED_DIST" -eq 1 ]; then
        rmdir "$DIST_DIR" 2>/dev/null || true
    fi
}
trap cleanup EXIT

if [ ! -d "$DIST_DIR" ]; then
    mkdir -p "$DIST_DIR"
    CREATED_DIST=1
fi
if [ ! -f "$DIST_INDEX" ]; then
    printf '<!doctype html><title>test</title>\n' > "$DIST_INDEX"
    CREATED_INDEX=1
fi

if [ ! -d "$BIN_DIR" ]; then
    mkdir -p "$BIN_DIR"
    CREATED_BIN_DIR=1
fi
if [ ! -e "$BIN_FILE" ]; then
    printf '#!/bin/sh\nexit 0\n' > "$BIN_FILE"
    chmod +x "$BIN_FILE"
    CREATED_BIN=1
fi

"$CARGO_BIN" test --manifest-path "$MANIFEST" "$@"
```

Run: `chmod +x desktop/scripts/test-tauri-rust.sh`

- [ ] **Step 2: Add `desktop-rust-check` recipe to `yi-agent-rs/justfile`**

Right after `desktop-check:` in `yi-agent-rs/justfile` (around line 297), add:

```just
# 桌面端原生壳层（Tauri Rust）测试。
# 独立于 `yi-agent-rs` workspace，依赖 macOS AppKit / Tauri 编译条件，故不进 `ci`。
# 干净 checkout 缺失 dist/ 与 externalBin 时由脚本自动补最小占位并在退出后清理，
# 不覆盖本地已有的真实构建产物。
desktop-rust-check *ARGS:
    bash ../desktop/scripts/test-tauri-rust.sh {{ARGS}}
```

- [ ] **Step 3: Verify clean-checkout behavior and non-destructive behavior**

1. Verify `desktop-target-dir-check` still passes:
   Run: `cd yi-agent-rs && just desktop-target-dir-check`
   Expected: PASS (exit 0).

2. In this clean worktree (where `desktop/dist` and `desktop/src-tauri/binaries` do not exist), run the full Tauri Rust test suite and confirm cleanup:
   Run: `cd yi-agent-rs && just desktop-rust-check && test ! -e ../desktop/dist && test ! -e ../desktop/src-tauri/binaries`
   Expected: All 227 tests pass (exit 0), and neither `desktop/dist` nor `desktop/src-tauri/binaries` remains afterwards.

3. Verify pre-existing files are never overwritten or deleted (using `DESKTOP_TAURI_CARGO_BIN=true` for fast check, then remove the temp fixtures):
   Run:
   ```bash
   TRIPLE="$(rustc -vV | awk '/^host:/ {print $2}')"
   mkdir -p desktop/dist desktop/src-tauri/binaries
   printf 'REAL_INDEX\n' > desktop/dist/index.html
   printf 'REAL_BIN\n' > "desktop/src-tauri/binaries/yi-agent-$TRIPLE"
   DESKTOP_TAURI_CARGO_BIN=true bash desktop/scripts/test-tauri-rust.sh
   grep -qx 'REAL_INDEX' desktop/dist/index.html
   grep -qx 'REAL_BIN' "desktop/src-tauri/binaries/yi-agent-$TRIPLE"
   rm -rf desktop/dist desktop/src-tauri/binaries
   ```
   Expected: Both `grep` assertions pass (exit 0), proving pre-existing files are untouched.

- [ ] **Step 4: Commit Task 1**

```bash
git add desktop/scripts/test-tauri-rust.sh yi-agent-rs/justfile
git commit -m "feat(ci): add desktop-rust-check for Tauri Rust tests"
```

---

### Task 2: Retire `test-count-check`, `coverage-floor`, and `runtime-lifecycle-check` from `yi-agent-rs/`

**Files:**
- Modify: `yi-agent-rs/justfile`
- Delete: `yi-agent-rs/scripts/test-count-guard.sh`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/.test-count-baseline`
- Delete: `yi-agent-rs/scripts/coverage-floor.sh`

**Interfaces:**
- Consumes: `yi-agent-rs/justfile` from Task 1.
- Produces: `yi-agent-rs/justfile` with `ci:` having 23 dependencies (no `test-count-check`), no `coverage-floor` recipe, and no `runtime-lifecycle-check` recipe.

- [ ] **Step 1: Delete the retired scripts and baseline file**

```bash
git rm yi-agent-rs/scripts/test-count-guard.sh \
       yi-agent-rs/crates/yi-agent-app-server/.test-count-baseline \
       yi-agent-rs/scripts/coverage-floor.sh
```

- [ ] **Step 2: Remove the three recipes and update `ci:` in `yi-agent-rs/justfile`**

In `yi-agent-rs/justfile`:
1. Delete the `test-count-check:` block (comment + recipe).
2. Delete the `coverage-floor` block (comment + recipe).
3. Update `ci:` line to remove `test-count-check`:
   ```just
   ci: fmt-check lint test build bindings-check secret-check npm-version-check homebrew-formula-check ios-version-check release-env-check tag-gate-check build-env-check release-targets-check-test model-setup-docs-check desktop-target-dir-check rebuild-install-check msrv-check eval-baseline-check nightly-workflow-check audit-deps-check reclaim-check affected-check audit
   ```
4. Delete the `runtime-lifecycle-check:` block (comment + recipe).
5. Update the comment above `kanban-workspace-check:` to note that CI covers the three kanban Rust crates via `just ci` (`--workspace`), and this recipe is retained for local targeted runs.

- [ ] **Step 3: Verify `justfile` syntax, dependency count, and `nightly-workflow-check`**

Run:
```bash
cd yi-agent-rs
just --list >/dev/null
awk '/^ci:/ { print NF - 1 }' justfile
just nightly-workflow-check
```
Expected:
- `just --list` exits 0
- `awk` prints `23`
- `just nightly-workflow-check` exits 0

- [ ] **Step 4: Commit Task 2**

```bash
git add -A yi-agent-rs/
git commit -m "chore(ci): retire test-count-check, coverage-floor, and runtime-lifecycle-check"
```

---

### Task 3: Wire `desktop-rust-check` and Remove Duplicated Jobs in GitHub Actions and GitLab CI

**Files:**
- Modify: `.github/workflows/ci.yml`
- Modify: `.gitlab-ci.yml`

**Interfaces:**
- Consumes: `just desktop-rust-check` (Task 1) and removal of `runtime-lifecycle-check` (Task 2).
- Produces: updated `.github/workflows/ci.yml` and `.gitlab-ci.yml` with zero duplicated Rust test jobs and full `desktop-rust-check` coverage on both macOS pipelines.

- [ ] **Step 1: Update `.github/workflows/ci.yml`**

1. In the `kanban` job:
   - Remove the `Install Rust toolchain` step, the `Cache cargo` step, and the `Kanban Rust workspace` (`just kanban-workspace-check`) step.
   - Keep `actions/checkout@v4`, `Setup Node.js` (22), `Install just`, and `Kanban UI` (`just kanban-ui-check`).
   - Update the comment above `kanban:` to explain that the three kanban Rust crates are already tested in the `ci` job (`just test` covers the full workspace), so this job only runs the Node-dependent kanban SDK/UI check (`just kanban-ui-check`) on an untrusted cloud ubuntu runner.
2. In the `macos` job:
   - Update `Swatinem/rust-cache@v2` `workspaces:` to cover both workspaces:
     ```yaml
     - name: Cache cargo
       uses: Swatinem/rust-cache@v2
       with:
         workspaces: |
           yi-agent-rs
           desktop/src-tauri
     ```
   - After `Run macOS-gated tests`, add:
     ```yaml
     - name: Run desktop Rust (Tauri) tests
       working-directory: yi-agent-rs
       run: just desktop-rust-check
     ```
   - Update the trailing comment in `macos` job: remove the stale reference to the non-existent `desktop-rust` job, noting that Tauri Rust shell tests are now executed in this job, vitest runs in `desktop`, and real Cmd+Q smoke remains a local isolated-App manual gate.

- [ ] **Step 2: Update `.gitlab-ci.yml`**

1. In `ci-push`:
   - Replace the `- just runtime-lifecycle-check` step (and its stale comment) with:
     ```yaml
     # 桌面端原生壳层（Tauri Rust）测试：独立于 yi-agent-rs workspace，
     # 依赖 macOS AppKit / Tauri 编译条件，故由 Mac mini 的 push 路径覆盖。
     - just desktop-rust-check
     ```
2. In `ci-kanban`:
   - Remove `- just kanban-workspace-check` (already covered by `ci-push` → `just ci`).
   - Keep `- just kanban-ui-check`.
   - Update the comment above `ci-kanban:` to note that the three kanban Rust crates are covered by `ci-push`, so this job only runs the Node-dependent UI check on `mac-mini` with Node 22.

- [ ] **Step 3: Validate YAML syntax and confirm zero stale references**

Run:
```bash
ruby -ryaml -e 'YAML.load_file(".github/workflows/ci.yml"); YAML.load_file(".gitlab-ci.yml"); puts "YAML OK"'
! grep -rn "runtime-lifecycle-check\|test-count-check\|coverage-floor\|desktop-rust job" .github/workflows/ .gitlab-ci.yml yi-agent-rs/justfile
! grep -rn "kanban-workspace-check" .github/workflows/ .gitlab-ci.yml
grep -n "desktop-rust-check" .github/workflows/ci.yml .gitlab-ci.yml yi-agent-rs/justfile
```
Expected:
- `YAML OK`
- Both `! grep` commands exit 0 (no stale references)
- `desktop-rust-check` appears in all three files

- [ ] **Step 4: Commit Task 3**

```bash
git add .github/workflows/ci.yml .gitlab-ci.yml
git commit -m "ci: wire desktop-rust-check and drop duplicate kanban/lifecycle steps"
```

---

### Task 4: Sync `CLAUDE.md`, `docs/project-management/`, and Run Full Verification

**Files:**
- Modify: `CLAUDE.md`
- Modify: `docs/project-management/tooling.md`
- Modify: `docs/project-management/ci-cd.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: exact `ci:` dependency count (23) from Task 2 and final CI topology from Task 3.
- Produces: synchronized project docs and green full CI verification.

- [ ] **Step 1: Update `CLAUDE.md`**

In `CLAUDE.md` under `Commit 规范`:
- Change `涵盖 24 道门禁:` to `涵盖 23 道门禁:`
- Change `(共 24 项依赖,**改了 \`ci:\` 的依赖务必同步这一行**)` to `(共 23 项依赖,**改了 \`ci:\` 的依赖务必同步这一行**)`

- [ ] **Step 2: Update `docs/project-management/tooling.md`, `ci-cd.md`, and `README.md`**

1. In `docs/project-management/tooling.md`:
   - Change the two `[x]` entries for `测试计数门禁（证明测试真的被调度）` and `单模块覆盖率下限（scripts/coverage-floor.sh）` to `[-]` and append a concise note explaining why they were retired (single-crate / single-file coverage with high maintenance or 40-min rebuild cost; see `docs/superpowers/specs/2026-11-29-ci-testing-rationalization-design.md`).
2. In `docs/project-management/ci-cd.md`:
   - Append one `[x]` entry documenting:
     - `just desktop-rust-check` (`desktop/scripts/test-tauri-rust.sh`) wired into GitHub `macos` and GitLab `ci-push` (227 Tauri Rust tests, safe placeholder creation/cleanup on clean checkout)
     - Removed duplicate `just runtime-lifecycle-check` from GitLab `ci-push` and `justfile`
     - Removed duplicate `just kanban-workspace-check` from GitHub `kanban` and GitLab `ci-kanban` (UI-only jobs; recipe retained for local use)
     - Retired `test-count-check` and `coverage-floor` (`just ci` 24 → 23)
     - Verifiable evidence commands and link to spec/plan.
3. Recount `[x]` and total (excluding `[-]`, or following the existing convention in `docs/project-management/README.md` — check the exact counting rule at the bottom of `docs/project-management/README.md` first!) and update the `ci-cd` and `tooling` rows in `docs/project-management/README.md`.

- [ ] **Step 3: Run full local verification (`just desktop-rust-check` + `just ci`)**

Run:
```bash
cd yi-agent-rs
just desktop-rust-check
just ci
```
Expected:
- `just desktop-rust-check`: 227 passed, 0 failed; `desktop/dist` and `desktop/src-tauri/binaries` do not remain in clean worktree.
- `just ci`: `CI passed` (all 23 gates green).

- [ ] **Step 4: Commit Task 4**

```bash
git add CLAUDE.md docs/project-management/tooling.md docs/project-management/ci-cd.md docs/project-management/README.md
git commit -m "docs: sync CI gate count and project-management status"
```
