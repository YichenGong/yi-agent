# Remove Managed Runtime Phases 3 & 4 (Remaining Work) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove the remaining managed-runtime foreground/client-ownership code paths in `yi-agent-store`, fold `yi-agent-lifecycle::{scope, deadline}` into `yi-agent-store` and delete the `yi-agent-lifecycle` crate, and update CI and project-management documentation.

**Architecture:** The work splits into three sequential, independently verifiable tasks: (1) strip `yi-agent-store` of its dead foreground classification, client-ownership ledger, commit gate, and `foreground-test-support` feature while keeping SQLite schema DDL and `TaskRole::SessionContainer` recovery/watchdog semantics intact; (2) migrate `scope` and `deadline` (plus the daemon-socket contract test and probe example) from `yi-agent-lifecycle` into `yi-agent-store`, switch all five consumer crates and `Cargo.toml` / `.github/workflows/ci.yml`, and delete `crates/yi-agent-lifecycle/`; (3) update `docs/project-management/`, `yi-agent-rs/justfile`, `CLAUDE.md`, and run the full `just ci` + cross-process socket contract verification.

**Tech Stack:** Rust 2024 edition (`rust-version = 1.89`), Cargo workspace (`yi-agent-rs`), SQLite (`rusqlite`), Tokio, `sha2`, `just`, `cargo-nextest`.

## Global Constraints

- Never drop SQLite tables (`foreground_root_state`, `foreground_recovery_operations`, `foreground_freeze`, `foreground_frozen_executions`) via destructive migrations; `src/repository/helpers.rs` schema DDL stays untouched.
- Preserve `TaskRole::SessionContainer` exemptions in `watchdog.rs` and `RuntimeCoordinator::open` (`parent_is_container`), and preserve all core subagent execution, SQLite persistence, worker panic isolation, and post-restart child recovery.
- Do not add any new crate dependencies to `yi-agent-store` (`sha2`, `serde`, `serde_json`, `tempfile` are already present).
- Do not delete `yi-agent-app-server/src/server/legacy_migration_tests.rs` (it tests `legacy_compat::parse_legacy_registry`, not managed runtime).
- Zero matches for `yi_agent_lifecycle|yi-agent-lifecycle|BringUpPolicy|BringUpChoice|ManagedAuthority|ManagedSpawner|ForegroundActivation|ForegroundCommitGate|RuntimeClients|foreground-test-support` across `yi-agent-rs/crates`, `desktop/src`, and `desktop/src-tauri` (excluding build/target dirs).
- Run `cd yi-agent-rs && cargo fmt --all` before every commit, and run `cd yi-agent-rs && just ci` + the cross-process daemon socket contract before declaring completion.
- Commit messages use conventional commits without `Co-Authored-By:` lines.

---

### Task 1: Remove Foreground Classification, Client Ownership, and `foreground-test-support` from `yi-agent-store`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-store/src/foreground.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/lifecycle.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/repository/foreground.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/repository/foreground_tests.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/runtime/foreground.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/tests/runtime_client_ownership.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/tests/foreground_support/mod.rs` (and remove empty `tests/foreground_support/` dir)
- Modify: `yi-agent-rs/crates/yi-agent-store/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/watchdog.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/restart_recovery.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/Cargo.toml`

**Interfaces:**
- Consumes: Existing `RuntimeCoordinator`, `Daemon`, `RuntimeRepository`, and `TaskRole::SessionContainer` behavior on `main`.
- Produces: Simplified `RuntimeCoordinator::open(database_path, factory)`, `Daemon::start_with_factory(runtime_dir, database_path, factory)`, and `RuntimeRepository::recover_inflight_tasks(&mut self)` with no `ForegroundActivation`, `RuntimeClients`, `ForegroundCommitGate`, `foreground`, `lifecycle`, or `foreground-test-support` feature.

- [ ] **Step 1: Delete the 7 dead foreground/lifecycle files and `tests/foreground_support/`**

```bash
rm -f \
  yi-agent-rs/crates/yi-agent-store/src/foreground.rs \
  yi-agent-rs/crates/yi-agent-store/src/lifecycle.rs \
  yi-agent-rs/crates/yi-agent-store/src/repository/foreground.rs \
  yi-agent-rs/crates/yi-agent-store/src/repository/foreground_tests.rs \
  yi-agent-rs/crates/yi-agent-store/src/runtime/foreground.rs \
  yi-agent-rs/crates/yi-agent-store/tests/runtime_client_ownership.rs
rm -rf yi-agent-rs/crates/yi-agent-store/tests/foreground_support
```

- [ ] **Step 2: Remove `foreground` and `lifecycle` modules from `yi-agent-store/src/lib.rs` and remove `foreground-test-support` feature from manifests**

In `yi-agent-rs/crates/yi-agent-store/src/lib.rs`, remove `pub mod foreground;` (lines 7–8) and `pub mod lifecycle;` (line 10).

In `yi-agent-rs/crates/yi-agent-store/Cargo.toml`, remove the `[features]` block (lines 36–40: `foreground-test-support = []`).

In `yi-agent-rs/crates/yi-agent-subagent/Cargo.toml`, change the `[dev-dependencies]` entry for `yi-agent-store` (lines 31–34) to drop `features = ["foreground-test-support"]` (or remove the duplicate dev-dependency if `yi-agent-store = { workspace = true }` is already in `[dependencies]`).

- [ ] **Step 3: Clean `src/repository/mod.rs` and `src/repository/watchdog.rs`**

In `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`:
- Remove `pub mod foreground;` (line 40).
- Remove `RepositoryError::Foreground(...)` and `RepositoryError::InvalidForegroundState { .. }` (lines 184–195).
- Remove `WatchdogTerminalOutcome::ClosedRoot { reason: String }` (lines 338–341) and update `WatchdogTerminalOutcome::committed_event_id` (line 349) accordingly. Keep `WatchdogTerminalOutcome::ForegroundContainer` because `TaskRole::SessionContainer` still returns it.
- Remove the four `#[cfg(any(test, feature = "foreground-test-support"))]` methods (`execute_test_statement`, `execute_test_scalar`, `execute_test_statement_params`, `execute_test_scalar_text`, lines 672–740) unless any non-foreground unit test in `src/` calls them (check with `grep` first; if any `#[cfg(test)]` unit test calls one, keep it under `#[cfg(test)]`).
- Keep `src/repository/helpers.rs` untouched (do NOT drop `foreground_root_state` or other tables).

In `yi-agent-rs/crates/yi-agent-store/src/repository/watchdog.rs`:
- In `commit_watchdog_terminal` (lines 421–466): keep the `SELECT role FROM tasks WHERE id = ?1` check returning `WatchdogTerminalOutcome::ForegroundContainer` when `role.as_deref() == Some("session_container")`; remove the `SELECT classification FROM foreground_root_state WHERE root_task_id = ?1` query and its `match classification.as_deref()` block (lines 432–465).
- Collapse `recover_inflight_tasks` + `recover_inflight_tasks_with_activation` (lines 593–761) into a single `pub fn recover_inflight_tasks(&mut self) -> Result<usize, RepositoryError>`:
  - Remove the `activation: ForegroundActivation` parameter.
  - Remove the `exclusion` correlated subquery on `foreground_root_state` (lines 625–632) and the `if activation.is_enabled()` branch in `attempt_exclusion` (lines 744–750).
  - Keep `AND tasks.role = 'execution'` (line 636) and `AND task_id NOT IN (SELECT id FROM tasks WHERE role = 'session_container')` (lines 741–743).

- [ ] **Step 4: Clean `src/runtime.rs` and `src/ipc/daemon.rs`**

In `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`:
- Remove `pub(crate) mod foreground;` (line 3) and `use crate::lifecycle::{ExitReason, RootId, RuntimeClients};` (line 43).
- Remove `RuntimeCoordinatorError::AdmissionClosed` and `RuntimeCoordinatorError::StopUnproven` (lines 115–121), plus any `match` arms mapping them in `src/ipc/daemon.rs` or `src/runtime.rs`.
- Remove struct fields `clients`, `foreground_starting`, `foreground_commit_gate`, and `generation` (lines 328–350) and their initialization in `open` (lines 671, 874–879). (Keep `generation` only if any remaining method uses it; grep `self\.generation` to verify.)
- Collapse `open` + `open_with_activation` (lines 638–665) into `pub fn open(database_path: impl AsRef<Path>, factory: Arc<dyn AgentWorkerFactory>) -> Result<Self, RuntimeCoordinatorError>`, and simplify line 741 from `if activation.is_enabled() || parent_is_container` to `if parent_is_container`.
- In `attach_application_root` (lines 1055–1213): remove `let owner = idempotency_key.to_string(); self.ensure_owner_open(&owner)?;` and both `self.bind_root(&owner, ...)?;` calls (lines 1059–1060, 1129, 1206).
- In `spawn_child_with_objective` (lines 1901–2280):
  - Remove `session_root` / `admission_owner` client-ownership lookup (lines 1905–1912).
  - Replace the `foreground_commit_gate.commit(...)` block (lines 2082–2185) with direct admission check (`self.ensure_admitting()?;`) followed by `lock_unpoisoned(&self.repository).create_child_task_with_attempt_and_objective(...)`. On repository error, keep the `supervisor.lock().await.abandon_uncommitted_task(&child)` rollback so no uncommitted ghost task remains in the supervisor.
  - Remove `self.bind_child_root(...)`, `self.foreground_starting.insert(...)`, `self.abandon_foreground_start(&child)` (line 2270), and the `#[cfg(any(test, feature = "foreground-test-support"))]` barrier holds.
- In `start_worker` (lines 2543–2566): remove `permit` / `foreground_starting` / `AdmittedWorkerFactory` wrapping, and call `supervisor.start_worker_with_provider_turn_gate(worker_factory, task, provider_turn_gate).await` directly.
- In `begin_draining` (line 3992): remove `lock_unpoisoned(&self.clients).begin_global_drain();` (keep `self.draining.store(true, Ordering::Release);`).
- Remove `generation`, `bind_root`, `bind_child_root`, `ensure_root_dispatchable`, `ensure_root_open`, `ensure_owner_open`, `session_root` (if unused), `authorize_work`, `close_client_admission`, `release_client`, `release_owner_and_stop`, `abandon_foreground_start`, `owned_roots_of`, and all 11 `#[cfg(any(test, feature = "foreground-test-support"))]` test-hook blocks (lines 4130–4547).
- In `confirm_stopped_tasks` / stop confirmation (lines 4678–4685): remove `crate::lifecycle::store::record_exit(&repository, &task.to_string(), ExitReason::Maintenance);` (check whether the `abnormal` field on `PendingStop` is still read elsewhere; if unused, remove the dead field).

In `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`:
- Collapse `start_with_factory` + `start_with_factory_and_activation` (lines 91–175) into `pub fn start_with_factory(runtime_dir: impl AsRef<Path>, database_path: impl AsRef<Path>, factory: Arc<dyn AgentWorkerFactory>) -> Result<Self, IpcError>`:
  - Remove `if activation.is_enabled() { repository.cancel_pending_foreground_roots()?; repository.close_foreground_admission()?; }` (lines 136–151).
  - Call `repository.recover_inflight_tasks()?` (line 152) and `RuntimeCoordinator::open(database_path.as_ref(), factory)?` (lines 170–174).
- Remove the `#[cfg(any(test, feature = "foreground-test-support"))]` test hook at line 411.
- Check if any `match` arm in `daemon.rs` handles `RuntimeCoordinatorError::AdmissionClosed` or `StopUnproven` and remove it.

- [ ] **Step 5: Prune managed foreground tests in `tests/runtime_coordinator.rs`, `tests/runtime_ipc.rs`, and `tests/restart_recovery.rs`**

In `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`:
- Remove the `foreground_root_lifecycle_*` tests and `mod foreground_support;` / `use foreground_support::ForegroundFixture;` (lines ~4982–5610, all 14 `#[cfg(feature = "foreground-test-support")]` blocks and any helper only used by them). Keep all non-foreground coordinator tests intact.

In `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`:
- Remove the `#[cfg(feature = "foreground-test-support")]` test `foreground_root_lifecycle_a_refused_wire_spawn_leaves_no_child_and_no_owner` (lines 6082–6140). Keep `application_root_activate_marks_the_foreground_root_running_without_starting_a_worker` (line 1103) and all other IPC tests intact.

In `yi-agent-rs/crates/yi-agent-store/tests/restart_recovery.rs`:
- Remove `use yi_agent_store::foreground::ForegroundActivation;` (line 23).
- Replace `.recover_inflight_tasks_with_activation(ForegroundActivation::Disabled)` (line 156) with `.recover_inflight_tasks()`.

- [ ] **Step 6: Verify compilation and tests for `yi-agent-store` and `yi-agent-subagent`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo nextest run --all-features -p yi-agent-store -p yi-agent-subagent --profile ci
```
Expected: All remaining tests in `yi-agent-store` and `yi-agent-subagent` pass with zero compiler warnings.

- [ ] **Step 7: Commit Task 1**

```bash
git add -A yi-agent-rs/crates/yi-agent-store yi-agent-rs/crates/yi-agent-subagent
git commit -m "refactor(store): remove managed foreground lifecycle and client ownership"
```

---

### Task 2: Migrate `scope` and `deadline` into `yi-agent-store` and Delete `yi-agent-lifecycle`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-store/src/scope.rs` (moved from `yi-agent-lifecycle/src/scope.rs`)
- Create: `yi-agent-rs/crates/yi-agent-store/src/deadline.rs` (moved from `yi-agent-lifecycle/src/deadline.rs`)
- Create: `yi-agent-rs/crates/yi-agent-store/tests/daemon_socket_contract.rs` (moved from `yi-agent-lifecycle/tests/daemon_socket_contract.rs`)
- Create: `yi-agent-rs/crates/yi-agent-store/examples/daemon_socket_contract_probe.rs` (moved from `yi-agent-lifecycle/examples/daemon_socket_contract_probe.rs`)
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/` (entire directory)
- Modify: `yi-agent-rs/Cargo.toml`
- Modify: `yi-agent-rs/Cargo.lock` (regenerated by Cargo)
- Modify: `yi-agent-rs/crates/yi-agent-store/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/paths.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/client.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/business_status_probe.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/watch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/watchman.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/resident_watch.rs`
- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent/tests/subagent_real_e2e.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/daemon_socket.rs`
- Modify: `yi-agent-rs/contracts/README.md`
- Modify: `.github/workflows/ci.yml`

**Interfaces:**
- Consumes: Clean `yi-agent-store` from Task 1.
- Produces:
  - `yi_agent_store::scope::{MAX_SOCKET_PATH_BYTES, DAEMON_SOCKET_FILE, runtime_project_root, canonicalize_allowing_missing, socket_directory, daemon_socket, instance_home_for_sockets, instance_home_from_env, runtime_directory, default_runtime_directory, SocketPathTooLong}`
  - `yi_agent_store::deadline::{Clock, MonotonicClock, Deadline}`
  - `yi-agent-store` integration test `daemon_socket_contract` and example `daemon_socket_contract_probe`
  - Complete removal of `yi-agent-lifecycle` from workspace and CI.

- [ ] **Step 1: Move `scope.rs`, `deadline.rs`, `daemon_socket_contract.rs`, and `daemon_socket_contract_probe.rs` into `yi-agent-store`**

```bash
cp yi-agent-rs/crates/yi-agent-lifecycle/src/scope.rs yi-agent-rs/crates/yi-agent-store/src/scope.rs
cp yi-agent-rs/crates/yi-agent-lifecycle/src/deadline.rs yi-agent-rs/crates/yi-agent-store/src/deadline.rs
cp yi-agent-rs/crates/yi-agent-lifecycle/tests/daemon_socket_contract.rs yi-agent-rs/crates/yi-agent-store/tests/daemon_socket_contract.rs
mkdir -p yi-agent-rs/crates/yi-agent-store/examples
cp yi-agent-rs/crates/yi-agent-lifecycle/examples/daemon_socket_contract_probe.rs yi-agent-rs/crates/yi-agent-store/examples/daemon_socket_contract_probe.rs
```

Update the moved files:
- In `yi-agent-rs/crates/yi-agent-store/src/lib.rs`: add `pub mod deadline;` and `pub mod scope;`.
- In `yi-agent-rs/crates/yi-agent-store/src/scope.rs`: update the stale doc comments mentioning `yi-agent-lifecycle` (line 13) and the comment on `instance_home_from_env` saying it is duplicated because lifecycle cannot depend on store (lines 236–239). Keep all public items (`MAX_SOCKET_PATH_BYTES`, `DAEMON_SOCKET_FILE`, `runtime_project_root`, `canonicalize_allowing_missing`, `socket_directory`, `daemon_socket`, `instance_home_for_sockets`, `instance_home_from_env`, `runtime_directory`, `default_runtime_directory`, `SocketPathTooLong`) and unit tests.
- In `yi-agent-rs/crates/yi-agent-store/tests/daemon_socket_contract.rs`: change `use yi_agent_lifecycle::scope;` (line 9) to `use yi_agent_store::scope;`. (`include_str!("../../../contracts/fixtures/daemon-socket.json")` stays identical because `yi-agent-store` is a sibling directory.)
- In `yi-agent-rs/crates/yi-agent-store/examples/daemon_socket_contract_probe.rs`: change `use yi_agent_lifecycle::scope;` (line 23) to `use yi_agent_store::scope;`.

- [ ] **Step 2: Deduplicate `paths.rs` and `ipc/client.rs` inside `yi-agent-store`**

In `yi-agent-rs/crates/yi-agent-store/src/paths.rs`:
- Have `instance_home_from` delegate directly to `crate::scope::instance_home_from_env(override_value, home)`.
- Remove the now-redundant cross-crate parity test `the_lifecycle_copy_of_the_instance_home_rule_agrees_with_this_one` (lines 80–101), keeping all behavioral unit tests (`defaults_to_dot_yi_agent_under_home`, `a_bare_override_gains_the_dot_yi_agent_suffix`, etc.).

In `yi-agent-rs/crates/yi-agent-store/src/ipc/client.rs`:
- Replace `pub const MAX_SOCKET_PATH_BYTES: usize = 103;` (line 63) with `pub use crate::scope::MAX_SOCKET_PATH_BYTES;`.
- Replace `yi_agent_lifecycle::scope::instance_home_for_sockets` and `yi_agent_lifecycle::scope::daemon_socket` (lines 74–78) with `crate::scope::instance_home_for_sockets` and `crate::scope::daemon_socket`, and update the doc comment at line 74.
- Replace all `yi_agent_lifecycle::deadline::Deadline` references (lines 213, 252, 336, 363, 407) with `crate::deadline::Deadline`.

In `yi-agent-rs/crates/yi-agent-store/tests/business_status_probe.rs`:
- Replace `use yi_agent_lifecycle::deadline::Deadline;` (line 16) with `use yi_agent_store::deadline::Deadline;`.

- [ ] **Step 3: Switch all consumer crates from `yi_agent_lifecycle` to `yi_agent_store` and update comments**

Update imports and doc comments in:
- `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs` (lines 106, 110, 1123, 1127, 1135, 1139): `yi_agent_lifecycle::scope::*` → `yi_agent_store::scope::*`, and update doc comment at line 106 (`yi-agent-store`).
- `yi-agent-rs/crates/yi-agent-supervisors/src/daemon.rs` (lines 35, 53, 79, 85, 91, 142, 148, 152, 158, 162): `yi_agent_lifecycle::{scope, deadline}` → `yi_agent_store::{scope, deadline}`, and update doc comment at line 35.
- `yi-agent-rs/crates/yi-agent-supervisors/src/watch.rs` (lines 24, 66, 77, 112, 137): `yi_agent_lifecycle::deadline::*` → `yi_agent_store::deadline::*`.
- `yi-agent-rs/crates/yi-agent-supervisors/src/watchman.rs` (line 17): `use yi_agent_lifecycle::deadline::Deadline;` → `use yi_agent_store::deadline::Deadline;`.
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs` (line 548): `yi_agent_lifecycle::scope::*` → `yi_agent_store::scope::*`.
- `yi-agent-rs/crates/yi-agent-app-server/src/server/resident_watch.rs` (line 33): `yi_agent_lifecycle::deadline::Deadline` → `yi_agent_store::deadline::Deadline`.
- `yi-agent-rs/crates/yi-agent/src/main.rs` (line 7253): `yi_agent_lifecycle::scope::*` → `yi_agent_store::scope::*`.
- `yi-agent-rs/crates/yi-agent/tests/subagent_real_e2e.rs` (line 93): `yi_agent_lifecycle::scope::*` → `yi_agent_store::scope::*`.
- `yi-agent-rs/crates/yi-agent-kanban-ipc/src/daemon_socket.rs` (line 9): update doc comment from `` `yi-agent-lifecycle::scope` `` to `` `yi-agent-store::scope` ``.

- [ ] **Step 4: Delete `crates/yi-agent-lifecycle/` and remove it from workspace manifests, contracts README, and GitHub CI**

```bash
rm -rf yi-agent-rs/crates/yi-agent-lifecycle
```

Remove `yi-agent-lifecycle` from:
- `yi-agent-rs/Cargo.toml`: line 17 (`"crates/yi-agent-lifecycle",`) and line 47 (`yi-agent-lifecycle = { path = "crates/yi-agent-lifecycle" }`).
- `yi-agent-rs/crates/yi-agent-store/Cargo.toml`: lines 13–14.
- `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`: line 39 (`yi-agent-lifecycle = { path = "../yi-agent-lifecycle" }`).
- `yi-agent-rs/crates/yi-agent-subagent/Cargo.toml`: line 17 (`[dependencies]`) and line 36 (`[dev-dependencies]`).
- `yi-agent-rs/crates/yi-agent-supervisors/Cargo.toml`: line 25.
- `yi-agent-rs/crates/yi-agent/Cargo.toml`: lines 66–69 (`[dev-dependencies]` + comment).
- `yi-agent-rs/contracts/README.md`: line 11 (`yi-agent-lifecycle` → `yi-agent-store`).
- `.github/workflows/ci.yml`: line 137 comment (`-p yi-agent-lifecycle` → `-p yi-agent-store`) and line 145 (remove `-p yi-agent-lifecycle`; `-p yi-agent-store` is already on line 144).

- [ ] **Step 5: Run Cargo check, socket contract tests, and cross-process probe**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && \
  cargo test -p yi-agent-store --test daemon_socket_contract && \
  cargo test -p yi-agent-kanban-ipc --test daemon_socket_contract && \
  cargo build -p yi-agent-store --example daemon_socket_contract_probe && \
  KANBAN_HOST_SOCKET_PROBE="$PWD/target/debug/examples/daemon_socket_contract_probe" \
    cargo test -p yi-agent-kanban-ipc --test daemon_socket_contract \
    cross_process_daemon_socket_contract -- --ignored --exact && \
  cargo metadata --locked --format-version 1 >/dev/null
```
Expected: All contract tests and the cross-process probe pass, and `Cargo.lock` is in sync (if `cargo metadata --locked` reports `Cargo.lock` needs update, run `cargo metadata --format-version 1 >/dev/null` once to refresh `Cargo.lock` and re-verify with `--locked`).

- [ ] **Step 6: Commit Task 2**

```bash
git add -A yi-agent-rs .github/workflows/ci.yml
git commit -m "refactor(store): fold scope and deadline into yi-agent-store and remove yi-agent-lifecycle"
```

---

### Task 3: Update Tooling Comments, Project Management Docs, and Run Full Verification Gate

**Files:**
- Delete: `docs/project-management/yi-agent-lifecycle.md`
- Modify: `docs/project-management/README.md`
- Modify: `docs/project-management/yi-agent-store.md`
- Modify: `docs/project-management/subagent-runtime.md`
- Modify: `docs/project-management/superpowers-kanban.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `yi-agent-rs/justfile`
- Modify: `CLAUDE.md`

**Interfaces:**
- Consumes: Completed Tasks 1 and 2.
- Produces: Up-to-date project-management index/module docs, accurate `justfile` / `CLAUDE.md` comments, and a green `just ci` + zero-match verification report.

- [ ] **Step 1: Delete `docs/project-management/yi-agent-lifecycle.md` and update `docs/project-management/`**

```bash
rm -f docs/project-management/yi-agent-lifecycle.md
```

Update:
- `docs/project-management/README.md`: remove the `yi-agent-lifecycle` row (line 23) and sync completion counts for any modified module files below.
- `docs/project-management/yi-agent-store.md`: record `scope` + `deadline` migration (`yi-agent-store/src/scope.rs`, `src/deadline.rs`, `tests/daemon_socket_contract.rs`) and removal of managed foreground/client-ownership modules (`foreground.rs`, `lifecycle.rs`, `repository/foreground.rs`, `runtime/foreground.rs`, `foreground-test-support`), with concrete file/command verification criteria.
- `docs/project-management/subagent-runtime.md`: replace the stale `yi-agent-lifecycle/src/foreground.rs` reference (line 80) and mark managed-runtime Phase 3 & 4 remaining cleanup complete.
- `docs/project-management/superpowers-kanban.md`: update lines 78 and 80 from `yi-agent-lifecycle` to `yi-agent-store` (`cargo test -p yi-agent-store --test daemon_socket_contract`, `yi-agent-store/examples/daemon_socket_contract_probe.rs`).
- `docs/project-management/desktop.md`: update line 85 criterion (no longer `ls yi-agent-rs/crates/yi-agent-lifecycle/src` → `yi-agent-lifecycle` deleted, `scope.rs` and `deadline.rs` folded into `yi-agent-store`).

- [ ] **Step 2: Update stale `foreground-test-support` comments in `yi-agent-rs/justfile` and `CLAUDE.md`**

In `yi-agent-rs/justfile` (lines 40–41) and `CLAUDE.md` (line 373):
- Update the comment explaining `--all-features` so it no longer cites the deleted `yi-agent-store` `foreground-test-support` feature (note `yi-agent-app-server`'s `test-support` feature or general workspace feature coverage instead).

- [ ] **Step 3: Run the zero-match grep check and full `just ci` gate**

Run:
```bash
! grep -rn --exclude-dir=target --exclude-dir=target-probe --exclude-dir=node_modules --exclude-dir=dist \
  -E "yi_agent_lifecycle|yi-agent-lifecycle|BringUpPolicy|BringUpChoice|ManagedAuthority|ManagedSpawner|ForegroundActivation|ForegroundCommitGate|RuntimeClients|foreground-test-support" \
  yi-agent-rs/crates desktop/src desktop/src-tauri
```
Expected: Exit 0 (zero matches).

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: All 24 gates pass cleanly.

- [ ] **Step 4: Commit Task 3**

```bash
git add -A docs/project-management yi-agent-rs/justfile CLAUDE.md
git commit -m "docs: remove yi-agent-lifecycle module doc and record phase 3-4 cleanup"
```
