# Phase 2: Local Test Concurrency Coordination, Dedicated Merge Slot & Worktree/Cache Hygiene Design Spec

**Date:** 2027-01-01
**Status:** Approved for Implementation
**Depends On:** Phase 1 (`2027-01-01-ci-merge-gate-and-p0-speedup`)
**Scope:** Phase 2 of the 3-phase Kanban CI & Merge Efficiency roadmap (Phase 1 -> Phase 2 -> Phase 3)

---

## 1. Problem Statement & Evidence

Even after Phase 1 unifies merge verification (`just ci-merge`) and removes P0 waste from `just ci`, five systemic bottlenecks remain under multi-card Kanban concurrency (workday `max_tasks = 5`, night/weekend `max_tasks = 15`):

1. **Concurrent test stampede inside `merge.lock` (the #1 merge-queue killer)**:
   - `yi-agent-rs/scripts/test-tiers.sh:223-238` only emits a `WARN` when other cargo/nextest processes exist, with zero throttling.
   - Real traces (`file-tree-delete-and-drag-attach` 36.7m merge turn, `settings-ux-refinement` 41.5m merge turn with 264s `vitest`) show concurrent dev-card test runs starving the merge holder, causing timeout-sensitive tests to flake and triggering 2–3 full `just ci` retries while holding the global `merge.lock`.
2. **Merge queue shares `budget` and lease slots with development cards**:
   - `driver_step.rs:274` gates `promote_merge_queue` behind `budget > 0`.
   - `merge_queue.rs:746-755` acquires from the same `slot-0..slot-(limit-1).lock` pool (`lease::acquire_in`).
   - `leases.rs:140-148` pulls live merge cards back into dev slots during reconciliation, and `sessions_running` counts an active merge turn against dev capacity.
   - When all 5 workday dev slots are occupied, finished `MergeQueued` cards stall indefinitely until a dev card finishes.
3. **Nested compiling worktrees inside card worktrees**:
   - `tick.rs:74-76` (`engagement_objective_for_paths_in`) tells agents `"Prefer parallelism: when tasks can be developed by subagents independently, dispatch them in parallel"`.
   - In practice, agents spawn nested `.worktrees/sdd/t1..t5` inside a card worktree, each triggering an independent `cargo` build and multiplying disk/CPU pressure.
4. **Unreclaimed per-card `yi-agent-rs/target` directories (39 GB+)**:
   - `auto-reclaim-main.sh:21-29` only reclaims the main checkout's `yi-agent-rs/target`.
   - Completed Kanban cards leave 12–19 GB `yi-agent-rs/target` directories behind even after `done`.
   - Additionally, `reclaim_target.py:904` uses `wt_root.glob("*/yi-agent-rs/target")` (1 level deep), missing 2-level `.worktrees/kanban/*/yi-agent-rs/target`.
5. **MSRV cache thrashing & `kache` observability gaps**:
   - `scripts/check-msrv.sh:52-53` runs `cargo +1.89 check` against the shared `yi-agent-rs/target/`, invalidating the main toolchain's `.rustc_info.json` and incremental artifacts.
   - Host `kache 2.6.1` saves ~29.6h across 67,519 hits (with 208.9 GiB APFS zero-copy clonefile), but `kache doctor` inside sandboxed agents fails with `EPERM` (`Link layout ✗` / `Unit pruning ✗`), making it hard to distinguish sandbox restrictions from real host misconfiguration (such as offline daemon or over-limit 73 GiB cache).

---

## 2. Interface Handshake with Phase 1

- **Merge gate entrypoint**: Phase 1 introduced `just ci-merge <pre-merge-rev>` (`yi-agent-rs/scripts/ci-merge.sh`). Phase 2 exports `YI_TEST_ROLE=merge` inside `ci-merge.sh` before invoking planned recipes (and `test-tiers.sh` also auto-detects `merge` when running in the main repo with a live `merge.lock.holder`).
- **Prompt templates (`tick.rs`)**: Phase 1 modified `queued_merge_objective` (`tick.rs:114-154`). Phase 2 modifies only `engagement_objective_for_paths_in` (`tick.rs:53-93`) — disjoint line ranges.
- **Lock file contract**: `merge.lock.holder` JSON format `{"card_id","pid","since"}` (`merge_lock.rs:37-57`) remains backwards-compatible; `test-tiers.sh` reads `pid` read-only.

---

## 3. Detailed Design

### 3.1 Local Test Concurrency Coordination (`test-tiers.sh` + `justfile` + `ci-merge.sh`)

Add role detection and worker-quota calculation to `yi-agent-rs/scripts/test-tiers.sh` with 3 new subcommands: `role`, `nextest-threads`, `vitest-workers`.

#### Role Detection Algorithm
1. **`resolve_main_repo_root()`**:
   - If `YI_TEST_MAIN_ROOT` is set (test hook), return it.
   - Else run `common_dir="$(git rev-parse --git-common-dir 2>/dev/null)"`, canonicalize via `(cd "$common_dir" && pwd -P)`, and return `dirname "$common_dir_abs"`. This works identically in both the main checkout and `.worktrees/kanban/<slug>`.
2. **`is_in_main_repo(main_root)`**:
   - Test hook `YI_TEST_IS_WORKTREE=1` -> false, `0` -> true.
   - Else compare canonicalized `git rev-parse --show-toplevel` against `$main_root`.
3. **`is_merge_lock_active(main_root)`**:
   - Check `"$main_root/.yi-agent/superpowers-kanban/merge.lock.holder"` exists and is non-empty.
   - Parse `"pid"` with POSIX `sed` (zero `jq` dependency).
   - Verify liveness via `kill -0 "$pid" 2>/dev/null` (or test hook `YI_TEST_PID_ALIVE=1`). A stale holder file with a dead PID must return inactive so dev cards are never permanently throttled.
4. **`detect_nproc()`**:
   - `YI_TEST_NPROC` (if positive integer, test hook) -> `sysctl -n hw.ncpu` -> `nproc` -> fallback `4`.
5. **`detect_role()`**:
   - If `${CI:-}` is truthy (non-empty and not `0`/`false`/`FALSE`) -> `ci`.
   - Else if `${YI_TEST_ROLE:-}` is `merge` -> `merge`.
   - Else if `${YI_TEST_ROLE:-}` is `dev` -> `dev-yield` if `is_merge_lock_active`, else `dev-idle`.
   - Else (`auto` / unset):
     - If `is_merge_lock_active "$main_root"`: `merge` if `is_in_main_repo "$main_root"`, else `dev-yield`.
     - Else: `dev-idle`.

#### Quota Matrix

| Role / Condition | `nextest-threads` | `vitest-workers` | 18-core Host |
|---|---|---|---|
| `ci` (`CI=true`) | Empty unless `NEXTEST_TEST_THREADS` set (no local throttling) | Empty unless `YI_VITEST_MAX_WORKERS` set | CI default |
| Explicit override | `NEXTEST_TEST_THREADS` verbatim | `YI_VITEST_MAX_WORKERS` verbatim | Override value |
| `merge` | `clamp(nproc - 4, 2, 14)` | `clamp(nproc / 3, 2, 6)` | nextest `14`, vitest `6` |
| `dev-idle` | `min(6, max(2, nproc - 2))` | `min(3, max(1, nproc / 4))` | nextest `6`, vitest `3` |
| `dev-yield` (active merge holder) | `min(3, max(1, nproc / 4))` | `2` (`1` if `nproc <= 2`) | nextest `3`, vitest `2` |

#### Wiring
- `test-tiers.sh`:
  - `cmd_concurrency()` logs `info: test-tiers role=<role> nextest_threads=<n> vitest_workers=<w>` alongside existing `pgrep` warning.
  - `cmd_run()` applies `NEXTEST_TEST_THREADS="$threads"` when non-empty.
- `justfile`:
  - `test` and `test-crate` apply `NEXTEST_TEST_THREADS` from `test-tiers.sh nextest-threads` when non-empty.
  - `desktop-check` and `kanban-ui-check` pass `--maxWorkers="$workers"` to `npx vitest run` when `test-tiers.sh vitest-workers` is non-empty.
- `ci-merge.sh`:
  - Export `YI_TEST_ROLE="${YI_TEST_ROLE:-merge}"` before running planned recipes.

---

### 3.2 Dedicated Merge Slot Decoupled from Development `budget`

To prevent finished `MergeQueued` cards from starving when all dev slots (`max_tasks`) are occupied, all three coupling points in `yi-agent-kanban-runner` must be decoupled cleanly while preserving the single-project single-merge-lock invariant:

1. **Dedicated merge slot lease (`lease.rs`)**:
   - Add `pub fn acquire_merge_slot_in(dir: &Path) -> Option<Lease>` locking `<leases_dir>/merge-slot.lock` (separate from `slot-0..slot-(limit-1).lock`, never unlinked, released automatically on drop/process exit).
2. **Separate storage on `ServiceInner` (`service/mod.rs` & `leases.rs`)**:
   - Add `merge_lease: Option<(CardId, lease::Lease)>` to `ServiceInner`.
   - In `reconcile_leases`: skip `protected` (active merge) cards when acquiring missing dev slots (`slot-0..slot-(limit-1).lock`); release `inner.merge_lease` once the card is no longer `protected` and no longer `live`.
   - In `release_dispatch_resources`: clear `inner.merge_lease` if held by `card_id`.
3. **Budget & promotion decoupling (`driver_step.rs` & `merge_queue.rs`)**:
   - In `driver_step.rs`:
     - Compute `active_merge_busy = self.active_merge_busy_count(threads)` (returns `1` if `merge.attempt.json`'s card has a `busy` thread in `threads`, else `0`).
     - Compute `dev_sessions_running = sessions_running.map(|n| n.saturating_sub(active_merge_busy))` and `budget = self.launch_budget(dev_sessions_running)` so an active merge turn never steals a dev slot.
     - Remove `budget > 0` from the `promote_merge_queue` guard (keep `!settled_merge`; `paused` already returns early at L211).
     - Keep `budget > 0` strictly enforced on `resume_stale` and `next_launch`.
   - In `merge_queue.rs`:
     - Update `promote_merge_queue` to acquire `lease::acquire_merge_slot_in(&leases_dir)` and store in `inner.merge_lease` (never in `inner.leases`).
     - Keep the strict holder + attempt guard (`read_holder_strict` / `read_attempt`) at entry so at most 1 merge runs per project.
     - Clear `inner.merge_lease` inside `release_settled_merge_gate` when releasing the gate.

---

### 3.3 Forbid Nested Compiling Sub-Worktrees (`tick.rs`)

Update `engagement_objective_for_paths_in` (`yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs:71-76`):
- Explicitly forbid creating nested git worktrees with separate build directories (e.g. `.worktrees/sdd/*` or any nested worktree triggering an independent `cargo` build) inside the card's worktree.
- Direct agents to use read-only subagents for parallel exploration/research, and perform code changes inside this single worktree sequentially or across conflict-free modules unless a real dependency or shared mutable state forces serial order.
- Update verbatim & exception tests in `tick.rs` and add `the_engagement_objective_forbids_nested_compiling_worktrees`.

---

### 3.4 Async Cleanup of `<card.workdir>/yi-agent-rs/target` After `done` Gate Release (`merge_queue.rs`)

- Add pure validation helper `pub(super) fn resolve_safe_card_target_dir(project_root: &Path, card: &Card) -> Option<PathBuf>` enforcing ALL invariants (any failure returns `None`):
  1. `card.state == CardState::Done` and `card.kind == CardKind::Implementation` (never `CardKind::Merge`).
  2. `card.workdir` exists and `canonicalize(workdir)` is strictly inside `canonicalize(project_root.join(".worktrees/kanban"))` (`starts_with` and `!=` both kanban root and `project_root`).
  3. Target path `canonical_workdir.join("yi-agent-rs").join("target")`:
     - `symlink_metadata` confirms it exists, is a real directory, and is **not** a symlink;
     - `canonicalize(target)` is not equal to `canonicalize(project_root.join("yi-agent-rs/target"))`;
     - `canonicalize(target)` still strictly starts with `canonical_workdir` (prevents intermediate `yi-agent-rs` symlink escape).
- Add `pub(super) fn spawn_card_target_cleanup(target_dir: PathBuf)` spawning a detached background thread named `"kanban-target-cleanup"` that calls `std::fs::remove_dir_all(&target_dir)` (ignoring `NotFound`, logging other errors via `eprintln!`, never blocking the tick or failing state transitions, never touching source files or `.yi-agent/threads/threads.db`).
- Invoke after lock release in both:
  1. `release_settled_merge_gate` (`merge_queue.rs`, `Ok(true)` branch).
  2. `merge_recover` (`merge_queue.rs`, when `final_state == Some(CardState::Done)` and lock released).

---

### 3.5 MSRV `CARGO_TARGET_DIR` Isolation, Reclaim Coverage & `kache` Diagnostics

1. **`scripts/check-msrv.sh`**:
   - Before running `cargo "+${msrv}" check`, compute `manifest_dir_abs="$(cd "$manifest_dir" && pwd)"` and `export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$manifest_dir_abs/target/msrv-check}"`.
   - Allows explicit override via `CARGO_TARGET_DIR` while preventing MSRV checks from thrashing the main `yi-agent-rs/target/`.
2. **`scripts/reclaim_target.py`**:
   - In `_resolve_targets`: introduce `_append_target_with_msrv(targets, target)` so both explicit `--target` (including `auto-reclaim-main.sh`) and default main targets automatically include `<target>/msrv-check` when it is a real directory.
   - When `--include-worktrees` is set, scan both `wt_root.glob("*/yi-agent-rs/target")` and `wt_root.glob("kanban/*/yi-agent-rs/target")` (deduplicated) so 2-level Kanban worktrees are no longer missed.
3. **`scripts/check-kache.sh` + `just kache-doctor` + `docs/dev-ops.md`**:
   - Add read-only diagnostic script `yi-agent-rs/scripts/check-kache.sh` (default exit `0` advisory mode; `--strict` exits non-zero on real host misconfiguration).
   - Explicitly distinguish:
     - `kache` not installed (info, exit 0 — optional tool).
     - Sandboxed `EPERM` (`Operation not permitted` / unwritable cache dir) -> report `[SANDBOX]` advisory rather than false-failing as broken host config.
     - Real host issues: `Link layout ✗` (compare `df -P` mountpoint & `stat` uid), `Unit pruning ✗` (APFS `atime` semantics -> advise `kache clean`), offline daemon (`kache daemon start`), over-limit cache / APFS local snapshots (`kache clean` / `tmutil listlocalsnapshots /`), and optional `PATH` ordering for C/C++ shims.
   - Ship `scripts/test_check_kache.sh` (registered in `justfile` as `kache-check` and in `run-fast-checks.sh` `DEFAULT_CHECKS`), add `just kache-doctor *ARGS`, and update `docs/dev-ops.md` with the `kache` configuration & troubleshooting guide (clearly separating repo tools from manual host operations).

---

## 4. Non-Negotiable Quality Invariants (Global Constraints)

- Remote CI (`CI=true`) is never locally throttled by `test-tiers.sh`.
- Single-project single-merge-lock invariant (`merge.lock` + `merge.lock.holder` + `merge.attempt.json`) is strictly preserved; at most 1 merge runs at a time per project.
- `paused` board state continues to block merge promotion.
- Async target cleanup must never delete the main checkout's `target/`, any symlink target, source code, or `.yi-agent/threads/threads.db`, and must never block or fail `driver_step`.
- `check-kache.sh` is read-only and never modifies `$HOME` files automatically.
- Every new script or behavioral change is covered by automated unit/integration tests.
