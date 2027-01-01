# Phase 2: Local Test Concurrency Coordination, Dedicated Merge Slot & Worktree/Cache Hygiene Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate merge-lock CPU stampedes and dev-slot merge starvation by adding merge-aware test concurrency throttling (`test-tiers.sh`), decoupling a dedicated Kanban merge slot from dev `budget` (`yi-agent-kanban-runner`), forbidding nested compiling sub-worktrees (`tick.rs`), asynchronously reclaiming completed card `target/` directories (`merge_queue.rs`), isolating MSRV `CARGO_TARGET_DIR`, fixing 2-level Kanban worktree reclaim, and adding `kache` health diagnostics.

**Architecture:** Shell concurrency coordination lives in `yi-agent-rs/scripts/test-tiers.sh` and is consumed by `justfile` and `ci-merge.sh`. Kanban scheduler changes live in `yi-agent-kanban-runner` (`lease.rs`, `service/mod.rs`, `service/leases.rs`, `service/driver_step.rs`, `service/merge_queue.rs`, `tick.rs`). Cache and disk hygiene changes live in `scripts/check-msrv.sh`, `scripts/reclaim_target.py`, `scripts/check-kache.sh`, and `docs/dev-ops.md`.

**Tech Stack:** Bash, Python 3, Just, Rust (`yi-agent-kanban-runner`), Cargo nextest, Vitest.

## Global Constraints

- Depends on Phase 1 (`just ci-merge` already merged into `main`).
- Remote CI (`CI=true`) must never be throttled by local role detection in `test-tiers.sh`.
- Single-project single-merge-lock invariant (`merge.lock` + `merge.lock.holder` + `merge.attempt.json`) must never be violated; at most 1 merge runs at a time per project.
- `paused` board state must continue to block merge promotion.
- Async target cleanup after `done` must never delete main `yi-agent-rs/target`, any symlink target, source files, or `.yi-agent/threads/threads.db`, and must never block or return an error to `driver_step`.
- `check-kache.sh` is strictly read-only and must never mutate files under `$HOME`.
- Commit messages follow conventional commits (first line <= 72 chars), no `Co-Authored-By: Claude ...`.

---

### Task 1: Local Test Concurrency Coordination (`test-tiers.sh` + `justfile` + `ci-merge.sh`)

**Files:**
- Modify: `yi-agent-rs/scripts/test-tiers.sh:223-283`
- Modify: `yi-agent-rs/scripts/test_test_tiers.sh` (append concurrency coordination test suite)
- Modify: `yi-agent-rs/justfile` (`test`, `test-crate`, `desktop-check`, `kanban-ui-check`)
- Modify: `yi-agent-rs/scripts/ci-merge.sh` (export `YI_TEST_ROLE="${YI_TEST_ROLE:-merge}"`)

**Interfaces:**
- Consumes: `<main_repo_root>/.yi-agent/superpowers-kanban/merge.lock.holder` (`{"card_id","pid","since"}`), optional env `CI`, `YI_TEST_ROLE`, `NEXTEST_TEST_THREADS`, `YI_VITEST_MAX_WORKERS`, test hooks `YI_TEST_MAIN_ROOT`, `YI_TEST_IS_WORKTREE`, `YI_TEST_PID_ALIVE`, `YI_TEST_NPROC`.
- Produces: `bash scripts/test-tiers.sh role`, `bash scripts/test-tiers.sh nextest-threads`, `bash scripts/test-tiers.sh vitest-workers`.

- [ ] **Step 1: Add failing concurrency-coordination tests to `yi-agent-rs/scripts/test_test_tiers.sh`**

Append these 7 test cases before the final summary line in `yi-agent-rs/scripts/test_test_tiers.sh`:
```bash
# --- Phase 2: Concurrency coordination tests ---
COORD_TMP="$(mktemp -d)"
trap 'rm -rf "$COORD_TMP"' EXIT

MAIN_REPO="$COORD_TMP/main"
mkdir -p "$MAIN_REPO"
git -C "$MAIN_REPO" init -q
git -C "$MAIN_REPO" config user.email "test@example.com"
git -C "$MAIN_REPO" config user.name "Test"
touch "$MAIN_REPO/README.md"
git -C "$MAIN_REPO" add README.md
git -C "$MAIN_REPO" commit -q -m "init"
WT_DIR="$COORD_TMP/wt"
git -C "$MAIN_REPO" worktree add -q "$WT_DIR" -b feat/wt
mkdir -p "$MAIN_REPO/.yi-agent/superpowers-kanban"

run_tt() {
    local cwd="$1"; shift
    (cd "$cwd" && env -u CI -u YI_TEST_ROLE -u NEXTEST_TEST_THREADS -u YI_VITEST_MAX_WORKERS -u YI_TEST_NPROC "$@" bash "$SCRIPT_DIR/test-tiers.sh" "${TT_CMD}")
}

# 1. CI=true bypasses local throttling even with live merge.lock.holder
printf '{"card_id":"c1","pid":%d,"since":"2027-01-01T00:00:00Z"}\n' "$$" > "$MAIN_REPO/.yi-agent/superpowers-kanban/merge.lock.holder"
r_ci="$(cd "$WT_DIR" && env CI=true YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" role)"
nt_ci="$(cd "$WT_DIR" && env CI=true YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" nextest-threads)"
vw_ci="$(cd "$WT_DIR" && env CI=true YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" vitest-workers)"
assert_eq "ci_bypasses_local_throttling" "ci||" "${r_ci}|${nt_ci}|${vw_ci}"

# 2. Explicit YI_TEST_ROLE=merge on 18 cores -> nextest=14, vitest=6
nt_m="$(cd "$WT_DIR" && env -u CI YI_TEST_ROLE=merge YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" nextest-threads)"
vw_m="$(cd "$WT_DIR" && env -u CI YI_TEST_ROLE=merge YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" vitest-workers)"
assert_eq "merge_role_via_env_on_18_cores" "14|6" "${nt_m}|${vw_m}"

# 3. Main repo with live holder auto-detects merge
r_main="$(cd "$MAIN_REPO" && env -u CI YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" role)"
nt_main="$(cd "$MAIN_REPO" && env -u CI YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" nextest-threads)"
vw_main="$(cd "$MAIN_REPO" && env -u CI YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" vitest-workers)"
assert_eq "merge_role_auto_detected_in_main_repo_with_live_holder" "merge|14|6" "${r_main}|${nt_main}|${vw_main}"

# 4. Worktree with live holder auto-detects dev-yield -> nextest=3, vitest=2
r_wt="$(cd "$WT_DIR" && env -u CI YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" role)"
nt_wt="$(cd "$WT_DIR" && env -u CI YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" nextest-threads)"
vw_wt="$(cd "$WT_DIR" && env -u CI YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" vitest-workers)"
assert_eq "dev_yield_auto_detected_in_worktree_with_live_holder" "dev-yield|3|2" "${r_wt}|${nt_wt}|${vw_wt}"

# 5. Stale PID in holder does not throttle dev -> dev-idle, nextest=6, vitest=3
printf '{"card_id":"c1","pid":999999,"since":"2027-01-01T00:00:00Z"}\n' > "$MAIN_REPO/.yi-agent/superpowers-kanban/merge.lock.holder"
r_stale="$(cd "$WT_DIR" && env -u CI YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" role)"
nt_stale="$(cd "$WT_DIR" && env -u CI YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" nextest-threads)"
vw_stale="$(cd "$WT_DIR" && env -u CI YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" vitest-workers)"
assert_eq "stale_pid_in_holder_does_not_throttle_dev" "dev-idle|6|3" "${r_stale}|${nt_stale}|${vw_stale}"

# 6. Explicit overrides win even during dev-yield
printf '{"card_id":"c1","pid":%d,"since":"2027-01-01T00:00:00Z"}\n' "$$" > "$MAIN_REPO/.yi-agent/superpowers-kanban/merge.lock.holder"
nt_ov="$(cd "$WT_DIR" && env -u CI NEXTEST_TEST_THREADS=9 YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" nextest-threads)"
vw_ov="$(cd "$WT_DIR" && env -u CI YI_VITEST_MAX_WORKERS=5 YI_TEST_NPROC=18 bash "$SCRIPT_DIR/test-tiers.sh" vitest-workers)"
assert_eq "explicit_env_overrides_win_over_role" "9|5" "${nt_ov}|${vw_ov}"

# 7. Small-core machine clamps safely (never <= 0)
nt_sm="$(cd "$MAIN_REPO" && env -u CI YI_TEST_ROLE=merge YI_TEST_NPROC=4 bash "$SCRIPT_DIR/test-tiers.sh" nextest-threads)"
assert_eq "small_core_machine_clamps_safely" "2" "${nt_sm}"
```

- [ ] **Step 2: Run `test_test_tiers.sh` to verify the new tests fail**

Run: `cd yi-agent-rs && bash scripts/test_test_tiers.sh`
Expected: FAIL (unknown subcommands `role`, `nextest-threads`, `vitest-workers`).

- [ ] **Step 3: Implement role detection & quota calculation in `yi-agent-rs/scripts/test-tiers.sh`**

Add these functions before `cmd_concurrency()` in `yi-agent-rs/scripts/test-tiers.sh`:
```bash
resolve_main_repo_root() {
    if [ -n "${YI_TEST_MAIN_ROOT:-}" ]; then
        printf '%s\n' "$YI_TEST_MAIN_ROOT"
        return 0
    fi
    local common_dir common_abs
    common_dir="$(git rev-parse --git-common-dir 2>/dev/null || true)"
    if [ -z "$common_dir" ]; then
        return 1
    fi
    common_abs="$(cd "$common_dir" && pwd -P)"
    dirname "$common_abs"
}

is_in_main_repo() {
    local main_root="$1"
    if [ "${YI_TEST_IS_WORKTREE:-}" = "1" ]; then
        return 1
    elif [ "${YI_TEST_IS_WORKTREE:-}" = "0" ]; then
        return 0
    fi
    local top top_abs
    top="$(git rev-parse --show-toplevel 2>/dev/null || true)"
    [ -n "$top" ] || return 1
    top_abs="$(cd "$top" && pwd -P)"
    [ "$top_abs" = "$main_root" ]
}

is_merge_lock_active() {
    local main_root="$1"
    local holder="$main_root/.yi-agent/superpowers-kanban/merge.lock.holder"
    [ -s "$holder" ] || return 1
    local pid
    pid="$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$holder" | head -n 1)"
    [ -n "$pid" ] && [ "$pid" -gt 0 ] 2>/dev/null || return 1
    if [ "${YI_TEST_PID_ALIVE:-}" = "1" ]; then
        return 0
    fi
    kill -0 "$pid" 2>/dev/null
}

detect_nproc() {
    if [ -n "${YI_TEST_NPROC:-}" ] && [ "$YI_TEST_NPROC" -gt 0 ] 2>/dev/null; then
        printf '%s\n' "$YI_TEST_NPROC"
        return 0
    fi
    local n
    n="$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)"
    if [ "$n" -gt 0 ] 2>/dev/null; then
        printf '%s\n' "$n"
    else
        echo 4
    fi
}

clamp_int() {
    local val="$1" lo="$2" hi="$3"
    if [ "$val" -lt "$lo" ]; then
        echo "$lo"
    elif [ "$val" -gt "$hi" ]; then
        echo "$hi"
    else
        echo "$val"
    fi
}

cmd_role() {
    case "${CI:-}" in
        ""|0|false|FALSE) ;;
        *) echo "ci"; return 0 ;;
    esac

    local main_root=""
    main_root="$(resolve_main_repo_root 2>/dev/null || true)"
    local lock_active=0
    if [ -n "$main_root" ] && is_merge_lock_active "$main_root"; then
        lock_active=1
    fi

    case "${YI_TEST_ROLE:-auto}" in
        merge) echo "merge" ;;
        dev)
            if [ "$lock_active" -eq 1 ]; then echo "dev-yield"; else echo "dev-idle"; fi
            ;;
        *)
            if [ "$lock_active" -eq 1 ]; then
                if [ -n "$main_root" ] && is_in_main_repo "$main_root"; then
                    echo "merge"
                else
                    echo "dev-yield"
                fi
            else
                echo "dev-idle"
            fi
            ;;
    esac
}

cmd_nextest_threads() {
    if [ -n "${NEXTEST_TEST_THREADS:-}" ]; then
        printf '%s\n' "$NEXTEST_TEST_THREADS"
        return 0
    fi
    local role nproc_val
    role="$(cmd_role)"
    nproc_val="$(detect_nproc)"
    case "$role" in
        ci) printf '' ;;
        merge) clamp_int $((nproc_val - 4)) 2 14 ;;
        dev-idle)
            local hi=$((nproc_val - 2))
            [ "$hi" -lt 2 ] && hi=2
            clamp_int 6 2 "$hi"
            ;;
        dev-yield)
            local q=$((nproc_val / 4))
            [ "$q" -lt 1 ] && q=1
            clamp_int "$q" 1 3
            ;;
    esac
}

cmd_vitest_workers() {
    if [ -n "${YI_VITEST_MAX_WORKERS:-}" ]; then
        printf '%s\n' "$YI_VITEST_MAX_WORKERS"
        return 0
    fi
    local role nproc_val
    role="$(cmd_role)"
    nproc_val="$(detect_nproc)"
    case "$role" in
        ci) printf '' ;;
        merge) clamp_int $((nproc_val / 3)) 2 6 ;;
        dev-idle)
            local q=$((nproc_val / 4))
            [ "$q" -lt 1 ] && q=1
            clamp_int "$q" 1 3
            ;;
        dev-yield)
            if [ "$nproc_val" -le 2 ]; then echo 1; else echo 2; fi
            ;;
    esac
}
```

Update `cmd_concurrency()` to print the role/quota summary, update `cmd_run()` to apply `NEXTEST_TEST_THREADS` when `cmd_nextest_threads` is non-empty, and register `role|nextest-threads|vitest-workers` in `main()`.

- [ ] **Step 4: Wire quotas into `yi-agent-rs/justfile` and `yi-agent-rs/scripts/ci-merge.sh`**

- In `yi-agent-rs/scripts/ci-merge.sh`, before executing planned recipes:
  ```bash
  export YI_TEST_ROLE="${YI_TEST_ROLE:-merge}"
  ```
- In `yi-agent-rs/justfile`:
  - `test`: read `threads="$(bash scripts/test-tiers.sh nextest-threads)"` and pass `NEXTEST_TEST_THREADS="$threads"` when non-empty.
  - `test-crate crate`: same `NEXTEST_TEST_THREADS` wiring.
  - `desktop-check` & `kanban-ui-check`: read `workers="$(bash scripts/test-tiers.sh vitest-workers)"` and run `npx vitest run --maxWorkers="$workers"` when non-empty, else `npx vitest run`.

- [ ] **Step 5: Run `test_test_tiers.sh` and `just affected-check`**

Run: `cd yi-agent-rs && bash scripts/test_test_tiers.sh && just affected-check`
Expected: PASS (all existing + 7 new concurrency coordination tests green).

- [ ] **Step 6: Commit Task 1**

```bash
git add yi-agent-rs/scripts/test-tiers.sh yi-agent-rs/scripts/test_test_tiers.sh yi-agent-rs/justfile yi-agent-rs/scripts/ci-merge.sh
git commit -m "feat(ci): add merge-aware local test concurrency coordination"
```

---

### Task 2: Decouple Dedicated Merge Slot from Development `budget`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/lease.rs` (add `acquire_merge_slot_in` + unit test)
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs:90-115` (`ServiceInner.merge_lease`)
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/leases.rs:42-160,344-354`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs:245-305`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs:679-760,1768-1798`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs` (update L1314 test + add 4 new tests)

**Interfaces:**
- Produces: `lease::acquire_merge_slot_in(&Path) -> Option<Lease>`, `ServiceInner.merge_lease: Option<(CardId, lease::Lease)>`, `BoardService::active_merge_busy_count(&self, threads: &[ThreadFact]) -> usize`.

- [ ] **Step 1: Add failing unit tests in `lease.rs` and `service/tests.rs`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/lease.rs` (`mod tests`):
```rust
    #[test]
    fn merge_slot_is_independent_of_dev_slot_pool() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _dev = acquire_in(dir.path(), 1).expect("dev slot 0 acquired");
        assert!(acquire_in(dir.path(), 1).is_none(), "dev pool is full");

        let merge = acquire_merge_slot_in(dir.path()).expect("merge slot acquired even when dev pool full");
        assert!(acquire_merge_slot_in(dir.path()).is_none(), "only one merge slot allowed");
        drop(merge);

        assert!(acquire_merge_slot_in(dir.path()).is_some(), "merge slot reusable after drop");
    }
```

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`:
1. Refactor `the_merge_queue_waits_when_the_whole_machine_has_no_room` -> `the_merge_queue_promotes_even_when_dev_budget_is_full` asserting `driver_step` returns `Some(DriverAction::ResumeAppend { card_id: "card-1", .. })` even when `sessions_running == Some(peak)` and all `peak` dev slots are occupied.
2. Add tests:
   - `only_one_merge_runs_at_a_time_even_with_multiple_merge_queued_cards`
   - `active_merge_card_does_not_steal_dev_launch_budget`
   - `reconcile_leases_does_not_pull_active_merge_card_into_dev_slots`
   - `paused_board_still_blocks_merge_promotion`

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(merge_slot_is_independent_of_dev_slot_pool) | test(the_merge_queue_promotes_even_when_dev_budget_is_full)'`
Expected: FAIL (compile error / assertion failure).

- [ ] **Step 3: Implement `acquire_merge_slot_in`, `ServiceInner.merge_lease`, `reconcile_leases`, `driver_step`, and `merge_queue` updates**

1. In `lease.rs`:
```rust
/// Dedicated merge-channel lease (`merge-slot.lock`), independent of the dev
/// concurrency pool `slot-0..slot-(limit-1).lock`.
pub fn acquire_merge_slot_in(dir: &Path) -> Option<Lease> {
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join("merge-slot.lock");
    match yi_agent_paths::flock::try_lock(&path) {
        Ok(yi_agent_paths::flock::TryLockOutcome::Acquired(lock)) => {
            Some(Lease { _lock: lock, path })
        }
        Ok(yi_agent_paths::flock::TryLockOutcome::Contended) | Err(_) => None,
    }
}
```
2. In `service/mod.rs`: add `merge_lease: Option<(CardId, lease::Lease)>` to `ServiceInner` (initialized to `None`).
3. In `service/leases.rs`:
   - In `reconcile_leases`: exclude `protected` cards from `missing` dev-slot acquisition; clear `inner.merge_lease` if its card is no longer in `protected` and not `live`.
   - In `release_dispatch_resources`: clear `inner.merge_lease` if its card matches `card_id`.
4. In `service/driver_step.rs`:
   - Add `active_merge_busy_count(&self, threads: &[ThreadFact]) -> usize` checking whether `merge.attempt.json` points to a card whose thread is `busy` in `threads`.
   - Compute `dev_sessions_running = sessions_running.map(|n| n.saturating_sub(active_merge_busy))` and `budget = self.launch_budget(dev_sessions_running)`.
   - Change L274 guard from `if budget > 0 && !settled_merge` to `if !settled_merge` and call `self.promote_merge_queue(capabilities, threads)?`.
5. In `service/merge_queue.rs`:
   - Update `promote_merge_queue` signature (drop unused `limit`) and replace `lease::acquire_in(&leases_dir, limit as usize)` with `lease::acquire_merge_slot_in(&leases_dir)`, storing in `inner.merge_lease = Some((card_id.clone(), merge_lease))`.
   - Clear `inner.merge_lease` inside `release_settled_merge_gate` when releasing the gate.

- [ ] **Step 4: Run full `yi-agent-kanban-runner` crate tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-runner`
Expected: PASS (all tests green).

- [ ] **Step 5: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/lease.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/leases.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs
git commit -m "feat(kanban): decouple dedicated merge slot from dev concurrency budget"
```

---

### Task 3: Forbid Nested Compiling Sub-Worktrees in `tick.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs:71-76,311-370`

**Interfaces:**
- Produces: updated `engagement_objective_for_paths_in` prompt text.

- [ ] **Step 1: Add failing test `the_engagement_objective_forbids_nested_compiling_worktrees` in `tick.rs`**

```rust
    #[test]
    fn the_engagement_objective_forbids_nested_compiling_worktrees() {
        let msg = engagement_objective_for_paths_in(
            "docs/superpowers/specs/x.md",
            "docs/superpowers/plans/x.md",
            "card-1",
            Path::new("/p/.yi-agent/superpowers-kanban"),
        );
        assert!(msg.contains("Never create nested git worktrees"));
        assert!(msg.contains(".worktrees/sdd/*"));
        assert!(msg.contains("read-only subagents"));
        assert!(msg.contains("inside this single worktree"));
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(the_engagement_objective_forbids_nested_compiling_worktrees)'`
Expected: FAIL.

- [ ] **Step 3: Update `engagement_objective_for_paths_in` and verbatim test in `tick.rs`**

Update lines 71–76 of `tick.rs`:
```rust
         "Work only in this worktree. When you need changes in another crate or file, edit them \
          here rather than touching the main checkout. Follow the plan strictly, verify before \
          reporting done, and never merge to main yourself — the board owns the merge gate. \
          Never create nested git worktrees with separate build directories (such as `.worktrees/sdd/*` \
          or any nested worktree that triggers an independent `cargo` build) inside this card's worktree. \
          Prefer parallelism for read-only research and exploration via read-only subagents; for code \
          changes, work inside this single worktree sequentially or across conflict-free modules unless \
          a real dependency or shared mutable state forces serial order.\n"
```
Update `the_engagement_objective_is_verbatim` (`tick.rs:311`) to match the exact new wording.

- [ ] **Step 4: Run `tick` tests**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(tick::)'`
Expected: PASS.

- [ ] **Step 5: Commit Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs
git commit -m "chore(kanban): forbid nested compiling sub-worktrees in card dev prompt"
```

---

### Task 4: Async Cleanup of `<card.workdir>/yi-agent-rs/target` After `done` Gate Release

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`

**Interfaces:**
- Produces: `pub(super) fn resolve_safe_card_target_dir(project_root: &Path, card: &Card) -> Option<PathBuf>`, `pub(super) fn spawn_card_target_cleanup(target_dir: PathBuf)`.

- [ ] **Step 1: Add failing unit & integration tests in `service/tests.rs`**

Add the 6 tests specified in Spec §3.4:
1. `resolve_safe_card_target_dir_accepts_done_implementation_card_in_kanban_worktree`
2. `resolve_safe_card_target_dir_rejects_non_done_card`
3. `resolve_safe_card_target_dir_rejects_main_repo_and_merge_kind_card`
4. `resolve_safe_card_target_dir_rejects_outside_kanban_worktrees`
5. `resolve_safe_card_target_dir_rejects_symlink_target_or_symlink_escape`
6. `release_settled_merge_gate_triggers_async_target_cleanup_on_done` (verifies `<workdir>/yi-agent-rs/target` is deleted asynchronously within 2s while `<workdir>/README.md` and `.yi-agent/threads/threads.db` remain intact).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(resolve_safe_card_target_dir) | test(triggers_async_target_cleanup)'`
Expected: FAIL (functions not defined).

- [ ] **Step 3: Implement `resolve_safe_card_target_dir`, `spawn_card_target_cleanup`, and hooks in `merge_queue.rs`**

```rust
pub(super) fn resolve_safe_card_target_dir(
    project_root: &Path,
    card: &Card,
) -> Option<PathBuf> {
    if card.state != CardState::Done || card.kind != CardKind::Implementation {
        return None;
    }
    let workdir = card.workdir.as_ref()?;
    let kanban_root = std::fs::canonicalize(project_root.join(".worktrees").join("kanban")).ok()?;
    let project_canon = std::fs::canonicalize(project_root).ok()?;
    let workdir_canon = std::fs::canonicalize(workdir).ok()?;

    if workdir_canon == kanban_root
        || workdir_canon == project_canon
        || !workdir_canon.starts_with(&kanban_root)
    {
        return None;
    }

    let target = workdir_canon.join("yi-agent-rs").join("target");
    let meta = std::fs::symlink_metadata(&target).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }

    let target_canon = std::fs::canonicalize(&target).ok()?;
    if !target_canon.starts_with(&workdir_canon) {
        return None;
    }
    if let Ok(main_target_canon) =
        std::fs::canonicalize(project_root.join("yi-agent-rs").join("target"))
        && target_canon == main_target_canon
    {
        return None;
    }

    Some(target_canon)
}

pub(super) fn spawn_card_target_cleanup(target_dir: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("kanban-target-cleanup".to_string())
        .spawn(move || {
            if let Err(err) = std::fs::remove_dir_all(&target_dir)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!(
                    "kanban: async cleanup failed for {}: {err}",
                    target_dir.display()
                );
            }
        });
}
```

Hook both `release_settled_merge_gate` (after `journal.release_attempt_and_lock` returns `Ok(true)`) and `merge_recover` (when `final_state == Some(CardState::Done)` after lock release) to resolve and spawn cleanup.

- [ ] **Step 4: Run `yi-agent-kanban-runner` crate tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-runner`
Expected: PASS.

- [ ] **Step 5: Commit Task 4**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs
git commit -m "feat(kanban): async-clean card yi-agent-rs/target after done merge release"
```

---

### Task 5: MSRV `CARGO_TARGET_DIR` Isolation & `reclaim_target.py` Coverage

**Files:**
- Modify: `yi-agent-rs/scripts/check-msrv.sh:50-55`
- Modify: `yi-agent-rs/scripts/test_check_msrv.sh`
- Modify: `yi-agent-rs/scripts/reclaim_target.py:896-910`
- Modify: `yi-agent-rs/scripts/test_reclaim_target.sh`

**Interfaces:**
- Produces: default `CARGO_TARGET_DIR=<manifest_dir_abs>/target/msrv-check` in `check-msrv.sh`; automatic `<target>/msrv-check` + `.worktrees/kanban/*/yi-agent-rs/target` discovery in `reclaim_target.py`.

- [ ] **Step 1: Add failing tests to `test_check_msrv.sh` and `test_reclaim_target.sh`**

- In `test_check_msrv.sh`: assert default invocation passes `CARGO_TARGET_DIR=<manifest_dir_abs>/target/msrv-check` to mocked `cargo`, and explicit `CARGO_TARGET_DIR=/custom/msrv` is preserved verbatim.
- In `test_reclaim_target.sh`:
  - `msrv_check_subtarget_is_reclaimed_with_main_target`: stale artifacts in `<tmp>/target/msrv-check/debug/{incremental,deps}` are reclaimed when running `reclaim-target.sh --target <tmp>/target --apply`.
  - `include_worktrees_discovers_nested_kanban_worktrees`: stale artifacts in `<tmp>/.worktrees/kanban/card-x/yi-agent-rs/target/debug/deps` are reclaimed under `--include-worktrees`.

- [ ] **Step 2: Run both test scripts to verify failure**

Run: `cd yi-agent-rs && bash scripts/test_check_msrv.sh && bash scripts/test_reclaim_target.sh`
Expected: FAIL on the new cases.

- [ ] **Step 3: Implement `check-msrv.sh` isolation and `reclaim_target.py` target discovery**

In `yi-agent-rs/scripts/check-msrv.sh` before invoking `cargo "+${msrv}" check`:
```bash
manifest_dir_abs="$(cd "$manifest_dir" && pwd)"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$manifest_dir_abs/target/msrv-check}"
```

In `yi-agent-rs/scripts/reclaim_target.py` (`_resolve_targets`):
```python
def _append_target_with_msrv(targets: list[Path], seen: set[Path], target: Path) -> None:
    resolved = target.resolve() if target.exists() else target
    if resolved not in seen:
        seen.add(resolved)
        targets.append(target)
    msrv = target / "msrv-check"
    if msrv.exists() and not msrv.is_symlink() and msrv.is_dir():
        msrv_resolved = msrv.resolve()
        if msrv_resolved not in seen:
            seen.add(msrv_resolved)
            targets.append(msrv)
```
Use `_append_target_with_msrv` for both `opts.explicit_target` and main `rs_dir / "target"`, and when `opts.include_worktrees` is set, scan both `wt_root.glob("*/yi-agent-rs/target")` and `wt_root.glob("kanban/*/yi-agent-rs/target")`.

- [ ] **Step 4: Run both test scripts to verify they pass**

Run: `cd yi-agent-rs && bash scripts/test_check_msrv.sh && bash scripts/test_reclaim_target.sh`
Expected: PASS.

- [ ] **Step 5: Commit Task 5**

```bash
git add yi-agent-rs/scripts/check-msrv.sh yi-agent-rs/scripts/test_check_msrv.sh \
        yi-agent-rs/scripts/reclaim_target.py yi-agent-rs/scripts/test_reclaim_target.sh
git commit -m "chore(ci): isolate msrv CARGO_TARGET_DIR and reclaim msrv + kanban worktree targets"
```

---

### Task 6: `kache` Health Diagnostics (`check-kache.sh` + Self-Test + `just kache-doctor` + `docs/dev-ops.md`)

**Files:**
- Create: `yi-agent-rs/scripts/check-kache.sh`
- Create: `yi-agent-rs/scripts/test_check_kache.sh`
- Modify: `yi-agent-rs/justfile` (add `kache-doctor` and `kache-check`)
- Modify: `yi-agent-rs/scripts/run-fast-checks.sh` (add `kache-check` to `DEFAULT_CHECKS`)
- Modify: `docs/dev-ops.md:137-162` (replace outdated `sccache` section with `kache` guide)
- Modify: `docs/project-management/ci-cd.md` & `docs/project-management/README.md`

**Interfaces:**
- Produces: `just kache-doctor [--strict]`, `just kache-check`.

- [ ] **Step 1: Write failing self-test `yi-agent-rs/scripts/test_check_kache.sh`**

```bash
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
```

- [ ] **Step 2: Run `test_check_kache.sh` to verify it fails**

Run: `chmod +x yi-agent-rs/scripts/test_check_kache.sh && bash yi-agent-rs/scripts/test_check_kache.sh`
Expected: FAIL (`check-kache.sh: No such file or directory`).

- [ ] **Step 3: Implement `yi-agent-rs/scripts/check-kache.sh`**

```bash
#!/usr/bin/env bash
set -euo pipefail

STRICT=0
for arg in "$@"; do
    case "$arg" in
        --strict) STRICT=1 ;;
        *) echo "Usage: check-kache.sh [--strict]" >&2; exit 2 ;;
    esac
done

KACHE="${KACHE_BIN:-kache}"
if ! command -v "$KACHE" >/dev/null 2>&1; then
    echo "INFO: kache not installed (optional local compiler cache)."
    exit 0
fi

CACHE_DIR="${KACHE_CACHE_DIR:-$HOME/Library/Caches/kache}"

set +e
DOCTOR_OUT="$("$KACHE" doctor 2>&1)"
DOCTOR_RC=$?
STATS_OUT="$("$KACHE" stats 2>&1)"
set -e

REAL_ERROR=0
if [ "$DOCTOR_RC" -ne 0 ]; then
    if echo "$DOCTOR_OUT" | grep -Eq "Operation not permitted|EPERM" && [ ! -w "$CACHE_DIR" ]; then
        echo "[SANDBOX] kache doctor blocked by sandbox EPERM on $CACHE_DIR."
        echo "          Run 'just kache-doctor' in an unsandboxed host terminal to verify real host health."
    else
        REAL_ERROR=1
        echo "[HOST] kache doctor reported issues:"
        printf '%s\n' "$DOCTOR_OUT"
        if echo "$DOCTOR_OUT" | grep -q "Link layout"; then
            echo "  Hint (Link layout): ensure CARGO_TARGET_DIR and $CACHE_DIR are on the same APFS volume with matching uid (check via 'df -P' and 'stat')."
        fi
        if echo "$DOCTOR_OUT" | grep -q "Unit pruning"; then
            echo "  Hint (Unit pruning): macOS APFS does not update atime eagerly; use 'kache clean' and local_max_size in ~/.config/kache/config.toml."
        fi
    fi
else
    echo "OK: kache doctor passed."
fi

if echo "$STATS_OUT" | grep -qi "Daemon:.*offline"; then
    echo "HINT: kache daemon is offline -> run 'kache daemon start' in a host terminal."
fi
if echo "$STATS_OUT" | grep -qi "snapshot"; then
    echo "HINT: APFS local snapshots detected -> inspect with 'tmutil listlocalsnapshots /' and run 'kache clean' if disk is tight."
fi

if [ "$STRICT" -eq 1 ] && [ "$REAL_ERROR" -ne 0 ]; then
    exit 1
fi
exit 0
```

- [ ] **Step 4: Register recipes in `justfile`, `run-fast-checks.sh`, and update `docs/dev-ops.md` + project-management docs**

- Add `kache-doctor *ARGS:` and `kache-check:` to `yi-agent-rs/justfile`.
- Add `kache-check` to `DEFAULT_CHECKS` in `yi-agent-rs/scripts/run-fast-checks.sh`.
- Update `docs/dev-ops.md:137-162` with the `kache` diagnostic & host remediation runbook (`kache doctor`, `kache daemon start`, `kache clean`, `tmutil listlocalsnapshots /`).
- Sync `docs/project-management/ci-cd.md` and `docs/project-management/README.md`.

- [ ] **Step 5: Run self-tests and `just ci-fast`**

Run: `chmod +x yi-agent-rs/scripts/check-kache.sh && cd yi-agent-rs && cargo fmt --all && just kache-check && just fast-checks && just ci-fast`
Expected: PASS.

- [ ] **Step 6: Commit Task 6**

```bash
git add yi-agent-rs/scripts/check-kache.sh yi-agent-rs/scripts/test_check_kache.sh \
        yi-agent-rs/justfile yi-agent-rs/scripts/run-fast-checks.sh \
        docs/dev-ops.md docs/project-management/ci-cd.md docs/project-management/README.md
git commit -m "chore(ci): add kache health diagnostics and update dev-ops cache guide"
```
