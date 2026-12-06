# Remove Managed Runtime Architecture: Phases 3 & 4 (Remaining Work)

Date: 2026-12-06
Status: Approved (delta spec refined from `docs/remove-managed-runtime-phase34` worktree commit `2d632eac` against `main` `01fc01cf`)
Parent design: `docs/superpowers/specs/2026-11-29-remove-managed-runtime-design.md`

## 1. Context & Goal

An earlier Phase 3 & 4 pass (`ffb3c6d9`) already completed most of the managed-runtime removal on `main`:
- `yi-agent-tools` & `yi-agent-runtime` managed process spawning (`managed_process.rs`, `mcp_launcher.rs`, `ManagedProcessPolicy`, `ManagedSpawner`) are deleted.
- `yi-agent-subagent` dual-track bring-up (`BringUpPolicy`, `BringUpChoice`, `managed_binding.rs`, `managed_startup.rs`) is deleted.
- `yi-agent-app-server` managed control plane (`management_client.rs`, `local_management.rs`, `shell_authorization.rs`, `runtime_status.rs`, `rpc/runtime.rs`, `ManagedAuthority`, `ManagedSlot`, `Domain::Runtime`) and orphaned `desktop/src/lib/generated/` TS types are deleted. Note: `src/server/legacy_migration_tests.rs` tests legacy kanban registry parsing (`legacy_compat::parse_legacy_registry`), not managed runtime, and is intentionally retained.
- `yi-agent` CLI/TUI managed plumbing (`managed_runtime.rs`, `managed_startup.rs`, `frontend_lease.rs`, `Command::InternalRuntime`, `DAEMON_BUILD_ID`) is deleted.
- `yi-agent-supervisors/src/lifecycle/` and all 17 managed integration test files are deleted.
- `yi-agent-store` authority bridge (`src/ipc/authority.rs`, `src/ipc/foreground.rs`, `tests/managed_attach_authority.rs`, `AttachAuthority`, `AuthorizationLedger`, `serve_authority_bridge`) is deleted.
- `runtime-lifecycle-check` and `.test-count-baseline` / `test-count-check` are already retired from `yi-agent-rs/justfile`, and `scripts/rebuild.sh` has no guardian logic left.

Two substantial pieces from the original Phase 3 & 4 design remain unfinished on `main`:
1. **`yi-agent-store` foreground & client-ownership lifecycle machinery (~3,500 lines):** `src/foreground.rs`, `src/lifecycle.rs`, `src/repository/foreground.rs`, `src/repository/foreground_tests.rs`, `src/runtime/foreground.rs`, `tests/runtime_client_ownership.rs`, `tests/foreground_support/`, the `foreground-test-support` Cargo feature, and all `ForegroundActivation` / `RuntimeClients` / `ForegroundCommitGate` / `foreground_root_state` Rust read/write hooks in `src/lib.rs`, `src/runtime.rs`, `src/ipc/daemon.rs`, `src/repository/watchdog.rs`, and `src/repository/mod.rs`.
2. **`yi-agent-lifecycle` crate deletion & `scope` + `deadline` migration (~1,133 lines):** `yi-agent-rs/crates/yi-agent-lifecycle/` still exists as a workspace member (shrunk to `scope.rs` and `deadline.rs`), with 16 source/manifest files, `.github/workflows/ci.yml`, `yi-agent-rs/contracts/README.md`, `yi-agent-kanban-ipc/src/daemon_socket.rs` comment, and `docs/project-management/` still referencing it.

**Goal:** Finish the remaining Phase 3 & 4 items in one kanban card so that:
- `yi-agent-store` drops all managed foreground classification, client-ownership admission, and `foreground-test-support` code paths while preserving SQLite schema compatibility (`foreground_root_state` table is not dropped) and all core subagent execution / recovery / watchdog / session-container behavior.
- `yi-agent-lifecycle` is deleted from the workspace, with `scope` and `deadline` (plus `daemon_socket_contract` test and probe example) moved into `yi-agent-store`, and all imports/manifests/CI/docs updated.
- `just ci` in `yi-agent-rs/` passes all 24 gates cleanly, and the cross-process daemon socket contract between `yi-agent-store` and `yi-agent-kanban-ipc` passes.

## 2. Architecture Decisions

### 2.1 Delete `yi-agent-lifecycle` Crate and Fold `scope` + `deadline` into `yi-agent-store`
- Every remaining consumer of `yi-agent-lifecycle` (`yi-agent-store`, `yi-agent-subagent`, `yi-agent-supervisors`, `yi-agent-app-server`, `yi-agent`) already depends on `yi-agent-store`. `yi-agent-store` already depends on `sha2`, `serde`, `serde_json`, and `tempfile`, so migrating `scope` and `deadline` adds **zero** new dependencies.
- Move `yi-agent-lifecycle/src/scope.rs` (keeping `MAX_SOCKET_PATH_BYTES`, `DAEMON_SOCKET_FILE`, `runtime_project_root`, `canonicalize_allowing_missing`, `socket_directory`, `daemon_socket`, `instance_home_for_sockets`, `instance_home_from_env`, `runtime_directory`, `default_runtime_directory`, `SocketPathTooLong`, and its unit tests) and `yi-agent-lifecycle/src/deadline.rs` (`Clock`, `MonotonicClock`, `Deadline`) into `yi-agent-store::scope` and `yi-agent-store::deadline`.
- Deduplicate `yi-agent-store/src/paths.rs::instance_home_from` by delegating to `crate::scope::instance_home_from_env`, and have `yi-agent-store/src/ipc/client.rs` reuse `crate::scope::MAX_SOCKET_PATH_BYTES`.
- Move `tests/daemon_socket_contract.rs` and `examples/daemon_socket_contract_probe.rs` into `yi-agent-store` (preserving `include_str!("../../../contracts/fixtures/daemon-socket.json")`), switching imports from `yi_agent_lifecycle::scope` to `yi_agent_store::scope`.
- Delete `yi-agent-rs/crates/yi-agent-lifecycle/` and remove it from `yi-agent-rs/Cargo.toml`, all 5 consumer crate manifests, `.github/workflows/ci.yml`, `yi-agent-rs/contracts/README.md`, and `yi-agent-kanban-ipc/src/daemon_socket.rs` doc comment.

### 2.2 Remove Foreground / Client-Ownership Code Paths While Preserving SQLite Schema & Session-Container Semantics
- Do **not** drop `foreground_root_state`, `foreground_recovery_operations`, `foreground_freeze`, or `foreground_frozen_executions` tables from SQLite via destructive migrations (existing databases remain readable/migratable as-is; `src/repository/helpers.rs` schema DDL stays untouched).
- Remove the Rust modules and code paths that read or write managed foreground authority / client ownership:
  - Delete `src/foreground.rs`, `src/lifecycle.rs`, `src/repository/foreground.rs`, `src/repository/foreground_tests.rs`, `src/runtime/foreground.rs`, `tests/runtime_client_ownership.rs`, and `tests/foreground_support/`.
  - Remove `ForegroundActivation` from `RuntimeCoordinator::open_with_activation`, `Daemon::start_with_factory_and_activation`, and `RuntimeRepository::recover_inflight_tasks_with_activation` (collapse to `RuntimeCoordinator::open`, `Daemon::start_with_factory`, and `RuntimeRepository::recover_inflight_tasks`).
  - Remove `RuntimeClients`, `ForegroundCommitGate`, `StartingPermit`, `AdmittedWorkerFactory`, `bind_root`, `bind_child_root`, `authorize_work`, `close_client_admission`, `release_client`, `release_owner_and_stop`, `owned_roots_of`, `ensure_root_open`, `ensure_owner_open`, `ensure_root_dispatchable`, `abandon_foreground_start`, `RuntimeCoordinatorError::AdmissionClosed`, `RuntimeCoordinatorError::StopUnproven`, and `RepositoryError::Foreground` / `InvalidForegroundState`.
  - Keep `TaskRole::SessionContainer` exemption in `watchdog.rs` (`SELECT role FROM tasks WHERE id = ?1` → `WatchdogTerminalOutcome::ForegroundContainer`, and `AND tasks.role = 'execution'` / `task_id NOT IN (SELECT id FROM tasks WHERE role = 'session_container')` in `recover_inflight_tasks`) and in `RuntimeCoordinator::open` (`parent_is_container` check), while removing the `SELECT classification FROM foreground_root_state` query and `WatchdogTerminalOutcome::ClosedRoot`.
  - Remove the `foreground-test-support` feature from `yi-agent-store/Cargo.toml` and the stale dev-dependency feature flag from `yi-agent-subagent/Cargo.toml`, and update the stale comments in `yi-agent-rs/justfile` and `CLAUDE.md`.
  - Prune the `#[cfg(feature = "foreground-test-support")]` tests in `tests/runtime_coordinator.rs` and `tests/runtime_ipc.rs`, and simplify `tests/restart_recovery.rs` to call `recover_inflight_tasks()`.

### 2.3 Update Project Management Docs & CI
- Delete `docs/project-management/yi-agent-lifecycle.md` and remove its row from `docs/project-management/README.md`.
- Update stale `yi-agent-lifecycle` / `foreground.rs` references in `docs/project-management/yi-agent-store.md`, `docs/project-management/subagent-runtime.md`, `docs/project-management/superpowers-kanban.md`, and `docs/project-management/desktop.md`, and sync completion counts in `docs/project-management/README.md`.

## 3. Verification Criteria

Before merging to `main`:
1. `grep -rn --exclude-dir=target --exclude-dir=target-probe --exclude-dir=node_modules --exclude-dir=dist "yi_agent_lifecycle\|yi-agent-lifecycle\|BringUpPolicy\|BringUpChoice\|ManagedAuthority\|ManagedSpawner\|ForegroundActivation\|ForegroundCommitGate\|RuntimeClients\|foreground-test-support" yi-agent-rs/crates desktop/src desktop/src-tauri` returns zero matches.
2. `cd yi-agent-rs && cargo fmt --all && just ci` passes all 24 gates cleanly.
3. Cross-process daemon socket contract passes:
   - `cargo test -p yi-agent-store --test daemon_socket_contract`
   - `cargo test -p yi-agent-kanban-ipc --test daemon_socket_contract`
   - `cargo build -p yi-agent-store --example daemon_socket_contract_probe`
   - `KANBAN_HOST_SOCKET_PROBE=target/debug/examples/daemon_socket_contract_probe cargo test -p yi-agent-kanban-ipc --test daemon_socket_contract cross_process_daemon_socket_contract -- --ignored --exact`
4. `cd yi-agent-rs && cargo metadata --locked --format-version 1 >/dev/null` succeeds (confirming `Cargo.lock` is in sync).
