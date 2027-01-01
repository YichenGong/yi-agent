# Phase 1: Unified Path-Aware Merge Gate & `just ci` P0 Speedup Design Spec

**Date:** 2027-01-01
**Status:** Approved for Implementation
**Scope:** Phase 1 of the 3-phase Kanban CI & Merge Efficiency roadmap (Phase 1 -> Phase 2 -> Phase 3)

---

## 1. Problem Statement & Evidence

Analysis of recent merged Kanban cards (`board.json` + preserved `threads.db` traces) and warm local `just ci` benchmarks on Apple M5 Max (18 cores / 128 GB) identified four immediate, high-leverage wastes that also hide quality blind spots:

1. **No unified path-aware merge gate**:
   - `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs:139` (`queued_merge_objective`) only says `"Run the merge and the project's verification synchronously"`, naming no command.
   - Consequently, pure frontend cards behave inconsistently (e.g. `inference-tool-call-speed-spike-fix` ran full Rust `just ci` taking 8.4m, whereas `stop-button-square-icon-10px` skipped Rust CI and finished in 1.0m).
   - Worse, `just ci` (`yi-agent-rs/justfile:279`) does **not** include `desktop-check`, `desktop-rust-check`, or `kanban-ui-check`. This blind spot caused 3 remote pipeline breaks before releases (v0.1.21, v0.1.22, v0.1.27).
2. **Redundant double full `just ci` policy**:
   - `CLAUDE.md:28` currently requires running full `just ci` both pre-merge (in the card worktree) and post-merge (on `main`). Because `main` advances while cards wait for `merge.lock`, the pre-merge worktree full `just ci` cannot replace verification on the merge tree, yet burns 3–6 minutes and 12–19 GB of target artifacts per card.
3. **Zero-value wall-clock inside warm `just ci` (~190s)**:
   - `build` (`cargo build --workspace --all-features`, `justfile:67-68`) takes **13.0s** linking `target/debug/yi-agent` with zero downstream consumers in `just ci` (`lint` already runs `clippy --all-targets --all-features` and `test` runs `nextest --all-features --workspace`).
   - `fmt-check` (`justfile:19-20`) runs serial `cargo fmt --all -- --check` taking **20.8s** across 541 `.rs` files.
   - `fast-checks` (**10.0s**, 12 read-only scripts in `scripts/run-fast-checks.sh`) runs serially *after* `lint` and `test` despite holding no Cargo locks.
4. **Unconditional `npm ci` in Node gates**:
   - `desktop-check` (`justfile:300-303`) and `kanban-ui-check` (`justfile:333-338`) unconditionally wipe and reinstall `node_modules` via `npm ci` on every invocation even when `package-lock.json` has not changed.

---

## 2. Goals & Non-Negotiable Quality Invariants

### Goals
- Introduce `just ci-merge <pre-merge-rev>` as the single authoritative, path-aware merge gate on the `main` merge tree, closing the `desktop-check` / `desktop-rust-check` / `kanban-ui-check` blind spots while accelerating pure-doc and pure-frontend merges from 8–41 minutes to 1–2 minutes.
- Wire `just ci-merge "$PRE_MERGE"` and fail-safe rollback (`git reset --hard "$PRE_MERGE"`) explicitly into `queued_merge_objective` (`tick.rs`).
- Clarify `CLAUDE.md` so development turns run `cargo fmt --all` + `just ci-fast` (+ local frontend/Tauri checks when touched) and merge turns run a single authoritative `just ci-merge "$PRE_MERGE"` on the `main` merge tree.
- Cut warm `just ci` wall-clock from ~190s to ~150s with zero weakening of any check.

### Non-Negotiable Quality Invariants (Global Constraints)
- **Merge-tree verification is mandatory**: every merge into `main` must run `just ci-merge "$PRE_MERGE"` synchronously on the resulting `--no-ff` merge tree before marking the card `done`.
- **Fail-closed routing**: `ci-merge.sh` uses a strict allowlist for lightweight paths; any unknown/unmapped path, empty diff, or missing/invalid `<pre-merge-rev>` must never silently skip verification (invalid args/rev exit `2`; empty diff or unknown path falls back to full `just ci`).
- **No check weakening**: `--all-features`, `--all-targets`, `-D warnings`, `--profile ci`, `fail-fast = false`, all existing `fast-checks`, and all three `dep-gates.sh` fallback rules remain intact.
- **Keep `just build` recipe intact**: only remove `build` from `just ci`'s automated pipeline; developers and scripts calling `just build` directly must continue to work.
- **Negative self-tests required**: every new gate script (`ci-merge.sh`, `fmt-check-parallel.sh`, `run-ci.sh`, `npm-ci-if-needed.sh`) must ship with a standalone `test_*.sh` covering both positive and negative paths, registered in `run-fast-checks.sh` (using mocked `just` where needed to avoid recursion).
- **Remote CI compatibility**: `.github/workflows/ci.yml` and `.gitlab-ci.yml` call `just ci`, `just desktop-check`, and `just kanban-ui-check`; all changes must work cleanly on macOS, Linux, and Windows Git Bash (clean checkouts without pre-existing `node_modules`).

---

## 3. Detailed Design

### 3.1 `npm ci` SHA256 Idempotency (`scripts/npm-ci-if-needed.sh`)

- **Interface**: `bash scripts/npm-ci-if-needed.sh <dir>`
- **Behavior**:
  1. Require `<dir>/package-lock.json` to exist (otherwise print error to stderr and `exit 1`).
  2. Compute lockfile SHA256 via `shasum -a 256` (macOS/Linux) or `sha256sum` (Linux/Windows Git Bash). If neither is available, fall back to running `npm ci`.
  3. Stamp file path: `<dir>/node_modules/.package-lock.sha256`.
  4. Skip `npm ci` **if and only if**:
     - `${YI_FORCE_NPM_CI:-0}` is `0` or empty; AND
     - `[ -d "$dir/node_modules" ] && [ -d "$dir/node_modules/.bin" ]`; AND
     - `[ -f "$stamp" ] && [ "$(cat "$stamp")" = "$want_sha" ]`.
  5. On skip: print `npm-ci: skip ($dir, lock sha256 matched)` and `exit 0`.
  6. On miss: `rm -f "$stamp"`, run `(cd "$dir" && npm ci)`, and write `$want_sha` to `$stamp` only after `npm ci` exits `0`. Propagate non-zero exit codes immediately.
- **`justfile` wiring**:
  - `desktop-check` (`justfile:300-303`): replace `cd ../desktop && npm ci` with `bash scripts/npm-ci-if-needed.sh ../desktop`.
  - `kanban-ui-check` (`justfile:333-338`): replace both `npm ci` calls with `bash scripts/npm-ci-if-needed.sh kanban/sdk` and `bash scripts/npm-ci-if-needed.sh kanban/ui`.
  - Add `npm-ci-stamp-check` recipe invoking `bash scripts/test_npm_ci_if_needed.sh`.

### 3.2 Parallel Edition-Aware `fmt-check` (`scripts/fmt-check-parallel.sh`)

- **Interface**: `bash scripts/fmt-check-parallel.sh` (env override: `FMT_CHECK_JOBS`, default `min(cpu_count, 8)`).
- **Behavior**:
  1. Run `cargo metadata --no-deps --format-version 1` and parse via `python3` to collect `(edition, src_path)` for every workspace member target (`packages[].targets[].src_path` with target/package edition).
     - Using `cargo metadata` target entrypoints matches `cargo fmt --all`'s exact module-tree traversal and avoids formatting stray fixture `.rs` files or `target/`.
     - If `python3` is unavailable, fall back to `cargo fmt --all -- --check`.
  2. Bucket files by `edition` (e.g. `2024`, `2021`). Within each bucket, distribute files round-robin across up to `FMT_CHECK_JOBS` shards.
  3. Launch `rustfmt --edition "$ed" --check "${shard_files[@]}" >"$log_file" 2>&1 &` for each non-empty shard.
  4. `wait` for every PID. If any shard exits non-zero, print every failed shard's log to stderr and `exit 1`; otherwise `exit 0`.
- **`justfile` wiring**:
  - Update `fmt-check:` (`justfile:19-20`) to `bash scripts/fmt-check-parallel.sh`.
  - Add `fmt-check-test:` recipe invoking `bash scripts/test_fmt_check_parallel.sh`.

### 3.3 `just ci` Orchestration (`scripts/run-ci.sh`)

- **Changes to `just ci` (`justfile:279-281`)**:
  - Remove `build` from `ci` (keep `build:` recipe intact at `justfile:67-68`).
  - Delegate `ci:` to `bash scripts/run-ci.sh`.
- **Execution flow in `scripts/run-ci.sh`**:
  1. Run `just fmt-check` synchronously (fast fail in ~3–4s).
  2. Create a temp log file `$fast_log` with `trap` cleanup (killing any lingering background child on abnormal exit).
  3. Start `just fast-checks >"$fast_log" 2>&1 & fast_pid=$!` in background.
  4. Run foreground Cargo steps sequentially with live streaming output:
     - `just lint` -> `fg_rc`
     - if `fg_rc == 0`: `just test` -> `fg_rc`
     - if `fg_rc == 0`: `just bindings-diff-check` -> `fg_rc`
  5. Always `wait "$fast_pid"` -> `fast_rc` (no orphan processes):
     - If `fast_rc != 0`: print `=== fast-checks FAILED (exit $fast_rc) ===` and dump `$fast_log` to stderr.
     - Else: print `$fast_log` summary line.
  6. If `fg_rc != 0`, `exit "$fg_rc"`. If `fast_rc != 0`, `exit "$fast_rc"`.
  7. Run `just dep-gates || exit $?`.
  8. Print `CI passed` and run `bash "$SCRIPT_DIR/auto-reclaim-main.sh"`.
- Add `run-ci-check:` recipe invoking `bash scripts/test_run_ci.sh` (which uses a mocked `just` on a temp `PATH` so it never recurses).

### 3.4 Unified Path-Aware Merge Gate (`scripts/ci-merge.sh`)

- **Interface**: `just ci-merge <pre-merge-rev> [--dry-run]` -> `bash scripts/ci-merge.sh "{{pre_merge_rev}}" {{flags}}`
- **Argument & rev validation (fail-closed)**:
  - Missing `$1`, empty `$1`, `$1` starting with `-`, or unknown flag -> error to stderr + `exit 2`.
  - When `FAKE_DIFF` is unset (or `CI_MERGE_VALIDATE_REV=1`), verify `git -C "$toplevel" rev-parse --verify --quiet "${pre_merge_rev}^{commit}" >/dev/null`; failure -> error to stderr + `exit 2`.
- **Diff collection**:
  - Normal: `git -C "$toplevel" diff --name-only "${pre_merge_rev}..HEAD"` (sorted, deduplicated, blank lines stripped).
  - Test hook: if `${FAKE_DIFF+x}` is set, read lines from `$FAKE_DIFF`.
  - Empty diff: log warning and set `need_full_ci=1` (never silently pass).
- **Path classification matrix** (evaluate every path `$p`):
  - **Protocol / bindings overlay** (can co-occur with Rust):
    - `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
    - `yi-agent-rs/crates/yi-agent-app-server/src/protocol/*`
    - `desktop/src/lib/generated/*`
    -> sets `has_protocol_or_bindings=1`.
  - **Strict lightweight allowlists**:
    - Docs allowlist (`has_docs=1`): `docs/*`, `CLAUDE.md`, `AGENTS.md`, `README.md`, `README.en.md`, `LICENSE`, `.yi-agent/*.md`, `.yi-agent/skills/*.md`, `.yi-agent/skills/*/*.md`, `.yi-agent/skills/*/*/*.md`.
    - Desktop web allowlist (`has_desktop_web=1`): `desktop/*` EXCEPT `desktop/src-tauri/*` and `desktop/scripts/*`.
    - Desktop Tauri allowlist (`has_desktop_tauri=1`): `desktop/src-tauri/*`.
    - Kanban UI allowlist (`has_kanban_ui=1`): `yi-agent-rs/kanban/*` or `plugins/superpowers-kanban/*` EXCEPT `*.rs`, `*/Cargo.toml`, `*/Cargo.lock` (if Rust files exist under `plugins/superpowers-kanban/` or `yi-agent-rs/kanban/`, set both `has_kanban_ui=1` and `need_full_ci=1`).
  - **Fallback**: Any path not matched by the lightweight allowlists above (including all `yi-agent-rs/crates/*`, `yi-agent-rs/Cargo.*`, `yi-agent-rs/justfile`, `yi-agent-rs/scripts/*`, `desktop/scripts/*`, `.github/*`, `.gitlab-ci.yml`, `scripts/*`, unknown root files) sets `need_full_ci=1`.
- **Execution plan construction** (deterministic order, deduplicated):
  1. Backbone:
     - If `need_full_ci == 1`: plan += `ci`
     - Else if `has_docs == 1` and `has_desktop_web == 0` and `has_desktop_tauri == 0` and `has_kanban_ui == 0`:
       plan += `model-setup-docs-check`, `secret-check`
     - Else:
       if `has_docs == 1`: plan += `model-setup-docs-check`
       plan += `secret-check`
  2. Cross-boundary overlays (always appended regardless of backbone):
     - If `has_desktop_web == 1` or `has_protocol_or_bindings == 1`: plan += `desktop-check`
     - If `has_desktop_tauri == 1`: plan += `desktop-rust-check`
     - If `has_kanban_ui == 1`: plan += `kanban-ui-check`
- **Execution**:
  - `--dry-run`: print `PLAN: <space-separated recipes>` and `exit 0` (do not run `just` or `auto-reclaim-main.sh`).
  - Normal: run each planned recipe via `just "$recipe"` from `yi-agent-rs/`, stopping immediately on non-zero exit and propagating the exit code. If `ci` was NOT in the plan, print `CI merge passed` and run `bash "$SCRIPT_DIR/auto-reclaim-main.sh"` at the end so `main` reclaim behavior stays consistent.
- **Fast-checks registration**:
  - Append `ci-merge-check`, `fmt-check-test`, `npm-ci-stamp-check`, and `run-ci-check` to `DEFAULT_CHECKS` in `yi-agent-rs/scripts/run-fast-checks.sh`.

### 3.5 Kanban Merge Prompt Update (`tick.rs`)

- Modify `queued_merge_objective` in `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs:114-154`:
  - Retain all existing authorization, sandbox, location-safety, and settlement phrases tested by `merge_authorization_is_explicit_and_location_safe`.
  - Instruct the merge turn explicitly:
    1. In target worktree `{target}`, record `PRE_MERGE=$(git rev-parse HEAD)`.
    2. Run `git merge --no-ff {source}` (resolve conflicts in place and commit the merge commit).
    3. Run `cd yi-agent-rs && just ci-merge "$PRE_MERGE"` synchronously and wait for it to finish.
    4. If verification fails and cannot be safely fixed in this turn, roll back `{base}` in `{target}` with `git reset --hard "$PRE_MERGE"` and report `yi-agent kanban state {card} needs_you --detail '<reason>' --state-dir {state}`.
    5. When verification passes and `git merge-base --is-ancestor {source} {base}` succeeds, report `yi-agent kanban state {card} done --state-dir {state}`.
- Update unit test `merge_authorization_is_explicit_and_location_safe` (`tick.rs:411-450`) to assert all new instructions while keeping all existing assertions.

### 3.6 `CLAUDE.md` Gate Policy Convergence

- Update `CLAUDE.md:24-44`:
  - Development turn (in worktree before commit): `cargo fmt --all` + `just ci-fast` (+ local `desktop-check` / `desktop-rust-check` / `kanban-ui-check` when those domains are touched). Remove the requirement to run full `just ci` outside the merge lock.
  - Merge turn (on `main` merge tree): record `PRE_MERGE=$(git rev-parse HEAD)`, `git merge --no-ff <branch>`, then run `just ci-merge "$PRE_MERGE"` as the single authoritative merge gate (with `git reset --hard "$PRE_MERGE"` rollback if unfixable).
  - Pure docs changes still use worktree + `git merge --no-ff` and automatically route to lightweight doc checks under `just ci-merge "$PRE_MERGE"`.
  - Add `just ci-merge <pre-merge-rev>` row to the quick-reference table.

---

## 4. Expected Impact & Verification

| Metric | Baseline | After Phase 1 |
|---|---|---|
| Pure docs merge verification | Ad-hoc / up to 3m | ~5s (`model-setup-docs-check` + `secret-check`) |
| Pure `desktop/` merge verification | 1–41m (often ran full Rust CI) | ~25–35s (`secret-check` + `desktop-check` with idempotent `npm ci`) |
| Warm Rust `just ci` | ~190s | ~150s (`-13s` build, `-17s` parallel fmt, `-10s` overlapped fast-checks) |
| Development-turn redundant full `just ci` | 1x per card | 0x (unified on `just ci-fast`) |
| `desktop-check` / `desktop-rust-check` / `kanban-ui-check` coverage on merge | Missing from `just ci` | Enforced automatically by path & cross-boundary overlays |

Verification checklist before merging Phase 1:
- All 4 new script self-test suites pass (`test_npm_ci_if_needed.sh`, `test_fmt_check_parallel.sh`, `test_run_ci.sh`, `test_ci_merge.sh`).
- `just fast-checks` and `bash scripts/test_run_fast_checks.sh` pass.
- `cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(tick::)'` passes.
- `just ci-merge "$PRE_MERGE"` passes on the `main` merge tree after `git merge --no-ff`.
