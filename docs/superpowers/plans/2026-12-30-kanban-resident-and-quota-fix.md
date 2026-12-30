# Kanban Resident Registration & Multi-Project Quota Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix two multi-project Kanban production bugs: (1) `kanban/add` and `kanban/remove` in `app-server` must register/release projects in `resident-daemons.json` (plus boot-time self-healing for already-added projects), and (2) move machine-wide `.activity` publishing from per-project `kanban-runner` daemons to the host process (`app-server` / `single_project`) so N projects under one host no longer multiply quota usage by N.

**Architecture:** Share `QuotaDomain` / `LocalActivity` / `MachineActivity` / `observe_machine` via a new `yi_agent_store::activity` module (re-exported by `yi_agent_kanban_runner::quota` for source compatibility). Move host-scoped `Option<LocalActivity>` through `DriverPollInput` / `DriverPollOutcome` in `server/driver/tick.rs` (mirroring `driver_locks`) so both the desktop `serve()` loop and headless `single_project` host publish one `.activity` file per host process prior to polling projects, while `BoardService::driver_step_with_loaded` stops publishing per-project `.activity`. In `rpc/kanban/mod.rs` and `server/transport/mod.rs`, call `yi_agent_store::resident::{require, release}` with canonicalized paths.

**Tech Stack:** Rust workspace (`yi-agent-store`, `yi-agent-kanban-runner`, `yi-agent-app-server`), `yi-agent-paths::flock`, `sha2`, `tokio`, `cargo nextest`, `just`.

## Global Constraints

- Do not add new external dependencies to any `Cargo.toml` (MSRV and dependency graph remain unchanged).
- Keep `resident-daemons.json` schema and `<quota-domain>/activity/<owner>.activity` file layout / `flock` protocol unchanged.
- Keep `kanban/add`, `kanban/remove`, and `driver/next` JSON-RPC wire schemas unchanged.
- Never write tests that touch real `$HOME/.yi-agent`; always inject isolated `tempfile::TempDir` (`resident_dir` / `home`).
- Run tests via `just test-crate <crate>` or `cargo nextest run --all-features -p <crate> -E 'test(<name>)'` inside `yi-agent-rs/`; run `cargo fmt --all` and `just ci-fast` before commit.

---

### Task 1: Move `QuotaDomain` and `LocalActivity` into `yi-agent-store::activity`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-store/src/activity.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/quota.rs`

**Interfaces:**
- Consumes: `yi_agent_paths::flock::{FileLock, TryLockOutcome, try_lock, probe_contended}`, `sha2::{Digest, Sha256}` (already dependencies of `yi-agent-store`).
- Produces:
  - `yi_agent_store::activity::QuotaDomain` with `resolve(home: &Path) -> Option<QuotaDomain>`, `from_instance_home(instance_home: &Path) -> QuotaDomain`, `leases_dir(&self) -> PathBuf`, `activity_dir(&self) -> PathBuf`
  - `yi_agent_store::activity::{ActivityClaim, LocalActivity, MachineActivity, observe_machine}`
  - `yi_agent_kanban_runner::quota` re-exporting `yi_agent_store::activity::*`

- [ ] **Step 1: Create `yi-agent-rs/crates/yi-agent-store/src/activity.rs` with unit tests including `from_instance_home`**

Copy the full implementation and unit tests from `yi-agent-rs/crates/yi-agent-kanban-runner/src/quota.rs` into `yi-agent-rs/crates/yi-agent-store/src/activity.rs`, and add `QuotaDomain::from_instance_home`:

```rust
impl QuotaDomain {
    /// 按 `home` 定位配额域（`$HOME/.yi-agent/superpowers-kanban`）。
    pub fn resolve(home: &Path) -> Option<QuotaDomain> {
        Some(Self::from_instance_home(&home.join(".yi-agent")))
    }

    /// 按宿主实例目录（`YI_AGENT_HOME` 或 `$HOME/.yi-agent`）定位配额域。
    ///
    /// 宿主进程（`app-server` / `single_project`）已持有 `resident_dir`，直接用本入口
    /// 可与测试隔离目录对齐，同时在默认生产环境下与 `resolve(&os_home)` 指向同一目录。
    pub fn from_instance_home(instance_home: &Path) -> QuotaDomain {
        QuotaDomain {
            root: instance_home.join(DOMAIN),
        }
    }
}
```

Add a unit test in `activity.rs`:

```rust
#[test]
fn from_instance_home_matches_resolve_for_default_layout() {
    let dir = tempfile::tempdir().unwrap();
    let via_home = QuotaDomain::resolve(dir.path()).unwrap();
    let via_instance = QuotaDomain::from_instance_home(&dir.path().join(".yi-agent"));
    assert_eq!(via_home, via_instance);
}
```

- [ ] **Step 2: Export `pub mod activity;` in `yi-agent-rs/crates/yi-agent-store/src/lib.rs`**

Add `pub mod activity;` alongside `pub mod resident;` in `yi-agent-rs/crates/yi-agent-store/src/lib.rs`.

- [ ] **Step 3: Replace `yi-agent-rs/crates/yi-agent-kanban-runner/src/quota.rs` body with a re-export**

Replace the contents of `yi-agent-rs/crates/yi-agent-kanban-runner/src/quota.rs` with:

```rust
//! 整机共享配额域（重导出自 `yi_agent_store::activity`）。
//!
//! 活动表由宿主进程发布、由看板读取；实现下沉至 `yi-agent-store` 以保证读写双方
//! 共用同一套落盘路径、`flock` 探活与 owner 文件名投影。

pub use yi_agent_store::activity::*;
```

- [ ] **Step 4: Run tests for `yi-agent-store` and `yi-agent-kanban-runner`**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-store -E 'test(activity)' && just test-crate yi-agent-kanban-runner
```
Expected: All `activity` tests in `yi-agent-store` and all tests in `yi-agent-kanban-runner` PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-store/src/activity.rs yi-agent-rs/crates/yi-agent-store/src/lib.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/quota.rs
git commit -m "refactor(store): move shared quota activity table to yi-agent-store"
```

---

### Task 2: Register and release `resident-daemons.json` in `kanban/add`, `kanban/remove`, and boot-time self-heal

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs`

**Interfaces:**
- Consumes: `yi_agent_store::resident::{require, release, entries, list}`, `crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER`, `crate::kanban_install::is_added`.
- Produces:
  - `crate::rpc::kanban::resident_key(project: &Path) -> PathBuf`
  - `crate::rpc::kanban::reconcile_added_resident_registrations(projects: &[PathBuf], resident_dir: &Path) -> usize`

- [ ] **Step 1: Write failing tests for `kanban/add` registration, `kanban/remove` release, and boot-time self-heal**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs` (or a `#[cfg(test)]` block in `rpc/kanban/mod.rs` for the pure self-heal helper and `server/tests/kanban.rs` for end-to-end RPC via `Harness`), add:

1. End-to-end RPC test in `server/tests/kanban.rs`:
   - `kanban_add_registers_resident_and_kanban_remove_releases_it`:
     - Set up `Harness`, create a temp project dir, register it in `workspaces`.
     - Send `kanban/add` with `{"project": <project_str>}`.
     - Assert RPC returns `ok: true` and `yi_agent_store::resident::entries(h.resident_dir.path())` contains `resident_key(&project)` with `required_by: ["superpowers-kanban"]`.
     - Send `kanban/remove` with `{"project": <project_str>}`.
     - Assert RPC returns `ok: true` and `yi_agent_store::resident::list(h.resident_dir.path())` does NOT contain `resident_key(&project)`.
2. Unit test in `rpc/kanban/mod.rs`:
   - `reconcile_added_resident_registrations_heals_missing_added_projects_only`:
     - Create `resident_dir` and two temp projects `added_proj` (with `mark_added(&added_proj, true)`) and `plain_proj` (no `added.json`).
     - Call `reconcile_added_resident_registrations(&[added_proj.clone(), plain_proj.clone()], resident_dir.path())`.
     - Assert return count is `1`, `resident::list` contains `resident_key(&added_proj)` and does NOT contain `plain_proj`.
     - Call a second time and assert return count is `0` (idempotent, no redundant write).

- [ ] **Step 2: Run the new tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(kanban_add_registers_resident) | test(reconcile_added_resident_registrations)'
```
Expected: FAIL (missing `reconcile_added_resident_registrations` / `resident::entries` empty after `kanban/add`).

- [ ] **Step 3: Implement `resident_key`, `reconcile_added_resident_registrations`, and wire `kanban/add`, `kanban/remove`, and `transport/mod.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`:
   - Add `pub(crate) fn resident_key(project: &Path) -> PathBuf`:
     ```rust
     pub(crate) fn resident_key(project: &Path) -> PathBuf {
         project
             .canonicalize()
             .unwrap_or_else(|_| project.to_path_buf())
     }
     ```
   - Add `pub(crate) fn reconcile_added_resident_registrations(projects: &[PathBuf], resident_dir: &Path) -> usize`:
     ```rust
     pub(crate) fn reconcile_added_resident_registrations(
         projects: &[PathBuf],
         resident_dir: &Path,
     ) -> usize {
         let existing = yi_agent_store::resident::entries(resident_dir);
         let mut repaired = 0;
         for project in projects {
             if !crate::kanban_install::is_added(project) {
                 continue;
             }
             let key = resident_key(project);
             let already_registered = existing.iter().any(|entry| {
                 (entry.project == key || entry.project == *project)
                     && entry
                         .required_by
                         .iter()
                         .any(|req| req == crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER)
             });
             if already_registered {
                 continue;
             }
             match yi_agent_store::resident::require(
                 resident_dir,
                 &key,
                 crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER,
             ) {
                 Ok(()) => repaired += 1,
                 Err(error) => tracing::warn!(
                     project = %project.display(),
                     error = %error,
                     "failed to backfill resident registration for added kanban project"
                 ),
             }
         }
         repaired
     }
     ```
   - In `"kanban/add"` arm (`rpc/kanban/mod.rs`), right after `install_project(Path::new(project), &bin)` returns `Ok(())`:
     ```rust
     let key = resident_key(Path::new(project));
     if let Err(error) = yi_agent_store::resident::require(
         state.resident_dir,
         &key,
         crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER,
     ) {
         tracing::warn!(
             project,
             error = %error,
             "failed to register resident project after kanban/add"
         );
         state
             .err(
                 id,
                 crate::protocol::RpcError::internal(format!(
                     "看板已装配但常驻登记失败：{error}"
                 )),
             )
             .await?;
         return Ok(Flow::Continue);
     }
     ```
   - In `"kanban/remove"` arm (`rpc/kanban/mod.rs`), when `uninstall_project(Path::new(project), board.as_ref())` returns `Ok(())`:
     ```rust
     let raw = Path::new(project);
     let key = resident_key(raw);
     for target in std::iter::once(key.as_path()).chain((key != raw).then_some(raw)) {
         if let Err(error) = yi_agent_store::resident::release(
             state.resident_dir,
             target,
             crate::legacy_compat::SUPERPOWERS_KANBAN_REQUESTER,
         ) {
             tracing::warn!(
                 project = %target.display(),
                 error = %error,
                 "failed to release resident project after kanban/remove"
             );
         }
     }
     state.ok(id, serde_json::json!({ "ok": true })).await?
     ```
2. In `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`, right after `upgrade_added_manifests` (around line 544):
   ```rust
   let repaired = crate::rpc::kanban::reconcile_added_resident_registrations(
       &orphan_projects,
       &resident_dir,
   );
   if repaired > 0 {
       tracing::info!(
           count = repaired,
           "backfilled missing resident registrations for added kanban projects"
       );
   }
   ```

- [ ] **Step 4: Run tests to verify they pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(kanban_add_registers_resident) | test(reconcile_added_resident_registrations)' && just test-crate yi-agent-app-server
```
Expected: All tests in `yi-agent-app-server` PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs
git commit -m "fix(app-server): register and release resident projects on kanban add/remove"
```

---

### Task 3: Stop publishing per-project `.activity` in `yi-agent-kanban-runner`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/quota.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`

**Interfaces:**
- Consumes: `yi_agent_store::activity::{QuotaDomain, LocalActivity, observe_machine}` (via `crate::quota`).
- Produces: `BoardService::driver_step_with_loaded` that reads `observe_machine` without writing per-project `.activity` files.

- [ ] **Step 1: Write a failing regression test proving two `BoardService` instances sharing one host do not multiply machine usage**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`, add test `two_projects_under_one_host_do_not_multiply_quota_usage`:

```rust
#[test]
fn two_projects_under_one_host_do_not_multiply_quota_usage() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        default_max_tasks: 5,
        ..Default::default()
    }
    .save_global_in(&home)
    .unwrap();

    let proj_a = project_with_worktree(&dir.path().join("a"));
    let proj_b = project_with_worktree(&dir.path().join("b"));
    let state_a = state_dir(&proj_a);
    let state_b = state_dir(&proj_b);

    // Enqueue one card in project B so we can observe whether it launches.
    let service_a = crate::service::BoardService::new(state_a.clone(), proj_a.clone(), Some(home.clone()));
    let service_b = service_with_one_card_in(&proj_b, Some(home.clone()));

    // Host publishes a single host-level activity row with 3 running sessions.
    let domain = crate::quota::QuotaDomain::resolve(&home).unwrap();
    let mut host_activity = crate::quota::LocalActivity::new(domain.clone(), "host-test-1");
    host_activity.publish(3).unwrap();

    // Host polls both projects with the same machine-wide `sessions.running = 3`.
    let _ = dispatch_with_service(
        &service_a,
        &state_a,
        None,
        "driver/next",
        &json!({ "threads": [], "results": [], "sessions": { "running": 3 } }),
    )
    .unwrap();
    let answer_b = dispatch_with_service(
        &service_b,
        &state_b,
        None,
        "driver/next",
        &json!({ "threads": [], "results": [], "sessions": { "running": 3 } }),
    )
    .unwrap();

    // Total observed activity must stay 3 (only the host row), NOT 3 + 3 + 3 = 9.
    assert_eq!(crate::quota::observe_machine(&domain).unwrap().total(), 3);
    assert_eq!(
        answer_b["kind"].as_str(),
        Some("launch"),
        "with 3/5 used across 2 projects under one host, budget must be 2 and allow launch: {answer_b}"
    );
}
```
(If `service_with_one_card_in` does not yet exist in `dispatch.rs`, construct `BoardService::new(state_b.clone(), proj_b.clone(), Some(home.clone()))` and add a queued card using the same helper pattern `service_with_one_card` uses.)

- [ ] **Step 2: Run the new test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(two_projects_under_one_host_do_not_multiply_quota_usage)'
```
Expected: FAIL (`observe_machine().total()` is `9` instead of `3`, and `answer_b["kind"]` is `None`).

- [ ] **Step 3: Remove per-project `publish_activity` from `BoardService` and update affected tests**

1. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs`:
   - Remove `self.publish_activity(sessions_running.unwrap_or(0));` (line 253) and update the nearby comment to state that host processes publish machine-wide activity rows while the plugin only observes them via `launch_budget`.
2. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/quota.rs`:
   - Remove `publish_activity` and `instance_owner_prefix`.
3. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`:
   - Remove `activity: Mutex<Option<crate::quota::LocalActivity>>` field, its initialization (`activity: Mutex::new(None)`), `lock_activity`, and stale comments referencing `activity` lock.
4. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`:
   - Update the test around line 5879 to remove `service.publish_activity(1);` (keep the `Inner` non-blocking assertion while `next_launch` waits on `board.lock`).
   - Remove `publish_activity_and_inner_operations_run_concurrently_without_deadlock` (lines 5893-5915), since `BoardService` no longer holds an `activity` mutex.
5. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`:
   - Update `a_closed_instance_leaves_no_phantom_activity` (lines 2275-2323) so the simulated closing instance publishes via `crate::quota::LocalActivity::new(domain.clone(), "host-closing-test")` (the real host publisher) and drops it, then asserts `observe_machine(&domain).total()` converges to `0` and `fresh` can launch.

- [ ] **Step 4: Run `yi-agent-kanban-runner` tests**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-kanban-runner
```
Expected: All tests in `yi-agent-kanban-runner` PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/service/quota.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs
git commit -m "fix(kanban-runner): stop publishing host-wide sessions as per-project activity"
```

---

### Task 4: Publish host-scoped `LocalActivity` from `app-server` and `single_project` driver loops

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`

**Interfaces:**
- Consumes: `yi_agent_store::activity::{QuotaDomain, LocalActivity, observe_machine}`.
- Produces:
  - `DriverPollInput` / `DriverPollOutcome` carrying `host_activity: Option<yi_agent_store::activity::LocalActivity>`
  - `prepare_driver_poll` accepting `host_activity: &mut Option<yi_agent_store::activity::LocalActivity>`
  - `driver_tick_for_projects` accepting `host_activity: &mut Option<yi_agent_store::activity::LocalActivity>`
  - `publish_host_activity(resident_dir: &Path, projects_empty: bool, sessions_running: u32, host_activity: &mut Option<LocalActivity>)`

- [ ] **Step 1: Write failing unit tests in `server/driver/tick.rs` for host-level activity publishing**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs` `#[cfg(test)] mod tests`, add:

1. `host_publishes_single_activity_row_regardless_of_project_count`:
   - Create `resident_dir = tempdir()`, two projects `proj_a` and `proj_b`, register both in `resident_dir`.
   - Call `poll_driver_projects_blocking` with `sessions_running = 3` and `host_activity = &mut None`.
   - Assert `yi_agent_store::activity::observe_machine(&QuotaDomain::from_instance_home(resident_dir.path())).unwrap().total() == 3` and `per_owner.len() == 1`.
   - Call a second time with `sessions_running = 4` reusing the same `host_activity`; assert `total() == 4` and `per_owner.len() == 1`.
   - Drop `host_activity` and wait (bounded convergence, 5s) for `observe_machine().total() == 0`.
2. `host_releases_activity_when_no_resident_projects_remain`:
   - Publish once with 1 project (`total() == 2`), then call with empty `projects` slice; assert `host_activity.is_none()` and `observe_machine().total()` converges to `0`.

- [ ] **Step 2: Run the new tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(host_publishes_single_activity_row) | test(host_releases_activity_when_no_resident_projects_remain)'
```
Expected: FAIL (compile error / missing `host_activity` plumbing).

- [ ] **Step 3: Wire `host_activity` into `tick.rs`, `transport/mod.rs`, and `single_project.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs`:
   - Add a process-wide atomic counter for unique owner names across concurrent in-process test harnesses:
     ```rust
     static HOST_ACTIVITY_SEQ: std::sync::atomic::AtomicU64 =
         std::sync::atomic::AtomicU64::new(1);

     fn next_host_activity_owner() -> String {
         let seq = HOST_ACTIVITY_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
         format!("host-{}-{seq}", std::process::id())
     }

     fn sync_host_activity(
         resident_dir: &Path,
         has_projects: bool,
         sessions_running: u32,
         host_activity: &mut Option<yi_agent_store::activity::LocalActivity>,
     ) {
         if !has_projects {
             *host_activity = None;
             return;
         }
         let activity = host_activity.get_or_insert_with(|| {
             let domain = yi_agent_store::activity::QuotaDomain::from_instance_home(resident_dir);
             yi_agent_store::activity::LocalActivity::new(domain, next_host_activity_owner())
         });
         if let Err(error) = activity.publish(sessions_running) {
             tracing::warn!(error = %error, "failed to publish host session activity");
         }
     }
     ```
   - Add `pub host_activity: Option<yi_agent_store::activity::LocalActivity>` to `DriverPollInput` and `DriverPollOutcome`.
   - Update `prepare_driver_poll` to take `host_activity: &mut Option<yi_agent_store::activity::LocalActivity>` and move `host_activity.take()` into `DriverPollInput`.
   - In `poll_driver_projects_blocking`, call `sync_host_activity(resident_dir, !projects.is_empty(), sessions_running, host_activity)` right after resolving `projects` and **before** the `for project in projects` loop.
   - Return `host_activity` in `DriverPollOutcome` (and `None` on join error).
   - Update `driver_tick` and `driver_tick_for_projects` signatures to accept and restore `host_activity: &mut Option<yi_agent_store::activity::LocalActivity>` (or create a local `let mut host_activity = None` only in dead/legacy `driver_tick` if unused; pass it explicitly in `driver_tick_for_projects`).
2. In `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`:
   - Declare `let mut host_activity: Option<yi_agent_store::activity::LocalActivity> = None;` alongside `let mut driver_locks = HashMap::new();`.
   - Pass `&mut host_activity` into `prepare_driver_poll`.
   - In the `Some(outcome) = driver_poll_rx.recv()` arm, restore `host_activity = outcome.host_activity;` right next to `driver_locks = outcome.driver_locks;`.
3. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`:
   - Declare `let mut host_activity: Option<yi_agent_store::activity::LocalActivity> = None;` alongside `let mut driver_locks = HashMap::new();`.
   - Pass `&mut host_activity` into `driver_tick_for_projects`.
   - On `LifecycleDecision::DrainForDesktop` and `LifecycleDecision::Exit(_)`, set `host_activity = None;` so the yielding headless host immediately releases its `flock` and does not double-count with the desktop host taking over.

- [ ] **Step 4: Run tests for `yi-agent-app-server` and `yi-agent` (TUI integration)**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-app-server && cargo nextest run --all-features -p yi-agent --test tui_kanban_start
```
Expected: All tests PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs
git commit -m "fix(app-server): publish host-scoped session activity in driver tick"
```

---

### Task 5: Final verification and CI gates

**Files:**
- Modify: `docs/project-management/bug-list.md` (if tracked; otherwise skip if no bug entry exists)

- [ ] **Step 1: Format and run fast CI gate**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Expected: All formatting, clippy, affected tests, and secret-check PASS with zero warnings.

- [ ] **Step 2: Run full CI gate before merging**

Run (from `yi-agent-rs/`):
```bash
just ci
```
Expected: Full CI green.
