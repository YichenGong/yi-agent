# Remove Managed Runtime Phase 3 & 4: Collapse Dual-Track Plumbing & Delete Managed Lifecycle Engine Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate all remaining Managed-mode dual-track branching, client/server brokering, guardian/supervisor lifecycle engine, `internal-runtime` subcommands, and managed-only tests across the Rust workspace, leaving a single embedded subagent runtime and a minimal `yi-agent-lifecycle` crate (`scope` + `deadline`).

**Architecture:** Phases 1 and 2 already switched every entry point to Embedded-only and deleted the desktop UI and Tauri shell control plane. This plan finishes the removal in two staged phases within a single card: Phase 3 (Tasks 1–5) collapses all client/server/store/tool dual-track plumbing so nothing outside `yi-agent-supervisors/src/lifecycle/` and `yi-agent-lifecycle/` depends on managed types; Phase 4 (Tasks 6–10) deletes the guardian/lifecycle engine, strips `yi-agent-lifecycle` to `scope` + `deadline`, removes `internal-runtime` and managed-only packaging/CI hooks, and updates project-management docs.

**Tech Stack:** Rust workspace (`yi-agent-rs`), Cargo / nextest / just (`just ci`), TypeScript bindings (`ts-rs` + `desktop/src/lib/generated/`), Bash packaging/CI scripts.

## Global Constraints

- **Spec:** `docs/superpowers/specs/2026-11-29-remove-managed-runtime-design.md` (Phase 3 & Phase 4).
- **No dual-track retention:** Do not keep `BringUpPolicy`, `BringUpChoice`, `ManagedAuthority`, `AttachAuthority::Managed`, or `internal-runtime` behind flags or env vars.
- **No in-app legacy migration:** Do not add startup detection, forced shutdown, or disk cleanup for old `guardian` processes, `~/.yi-agent/artifacts/`, `selection.json`, or `reclaim-guardian-*.json`.
- **Preserve embedded subagent & kanban core:** Keep `yi-agent-store` embedded `Daemon`, `RuntimeCoordinator`, SQLite persistence, worker panic isolation, post-restart child recovery, `yi-agent-subagent` `RuntimeBinding`/`ThreadRoot`/`DaemonAgentWorkerFactory`/delegation tools, `yi-agent-supervisors` generic plugin supervision (`supervisor.rs`, `daemon.rs`, `manifest.rs`, `watch.rs`, `watchman.rs`, `switch.rs`, `query_client.rs`, `refresh.rs`), and `DelegationWarningNotice`.
- **Preserve cross-crate socket contract:** `yi-agent-lifecycle::scope` (`runtime_directory`, `default_runtime_directory`, `daemon_socket`, `instance_home_from_env`, `instance_home_for_sockets`, `canonicalize_allowing_missing`, `MAX_SOCKET_PATH_BYTES`, `DAEMON_SOCKET_FILE`, `SocketPathTooLong`), `yi-agent-lifecycle::deadline` (`Clock`, `MonotonicClock`, `Deadline`), `yi-agent-lifecycle/tests/daemon_socket_contract.rs`, and `yi-agent-lifecycle/examples/daemon_socket_contract_probe.rs` MUST remain intact and passing.
- **Update test-count baseline cleanly:** `yi-agent-app-server/.test-count-baseline` is enforced by `just test-count-check`. After removing managed-only tests in `yi-agent-app-server`, regenerate the baseline via `bash scripts/test-count-guard.sh --update` (after verifying only managed-only tests disappeared).
- **Formatting & full CI gate:** Run `cargo fmt --all` and `just ci` in `yi-agent-rs/` before completing; keep every task commit green on its affected crates.

---

## Phase 3: Remove Dual-Track Branching & Managed Client Plumbing

### Task 1: Remove Managed Process Spawning from `yi-agent-tools`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-tools/src/managed_process.rs`
- Delete: `yi-agent-rs/crates/yi-agent-tools/tests/managed_bash.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/context.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` (if it references `ManagedSpawner`/`into_managed`)
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs` (if it references `ManagedSpawner`/`into_managed`)

**Interfaces:**
- Consumes: none.
- Produces: `yi-agent-tools` with zero dependency on `yi-agent-lifecycle`, no `ManagedSpawner` / `ManagedProcessPolicy` / `ManagedChild` / `ChannelFactory` exports, and `ToolsContext` / `BashTool` / `ProcessManager` running direct local process spawning only.

- [ ] **Step 1: Audit all cross-crate callers of `yi-agent-tools` managed types**

Run:
```bash
rg -n "ManagedSpawner|ManagedProcessPolicy|ManagedChild|ChannelFactory|into_managed|managed_spawner|managed_process|resolve_program" yi-agent-rs/crates/
```
Note any helper like `resolve_program` or `into_reader` that is still used by direct spawning in `bash.rs` or `process/manager.rs`.

- [ ] **Step 2: Delete `managed_process.rs` and `tests/managed_bash.rs`, and inline any still-needed non-managed helpers**

1. If `resolve_program` or `into_reader` is still called by direct (unmanaged) spawning in `bash.rs` or `process/manager.rs`, move those tiny pure helper functions into `src/shell/mod.rs` or `src/process/manager.rs` (keeping `pub use` in `lib.rs` only if external crates call `resolve_program`).
2. Delete `yi-agent-rs/crates/yi-agent-tools/src/managed_process.rs` and `yi-agent-rs/crates/yi-agent-tools/tests/managed_bash.rs`.
3. In `src/lib.rs`: remove `mod managed_process;`, remove `pub use managed_process::{ChannelFactory, ManagedChild, ManagedExit, ManagedProcessPolicy, ManagedSpawner};`, and remove the `managed: Option<(ManagedProcessPolicy, ManagedSpawner)>` field and builder methods.
4. In `src/context.rs`: remove `ManagedSpawn`, `managed` field, `into_managed`, and `managed_spawner`.
5. In `src/shell/bash.rs` and `src/process/manager.rs`: remove the `Managed(ManagedChild)` enum variants, managed policy validation (`validate_on_exit`), and managed spawn branches so both spawn directly via `tokio::process::Command`.
6. Remove `yi-agent-lifecycle = { workspace = true }` from `yi-agent-rs/crates/yi-agent-tools/Cargo.toml` (and any `yi-agent-supervisors` dev-dependency if only used by `managed_bash.rs`).
7. Remove any leftover `into_managed` / `ManagedSpawner` call sites in `yi-agent-subagent` or `yi-agent` (if found in Step 1).

- [ ] **Step 3: Verify `yi-agent-tools` compiles and passes all tests**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-tools && cargo clippy --all-targets --all-features -p yi-agent-tools -- -D warnings
```
Expected: All unit and integration tests pass, zero warnings.

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-tools yi-agent-rs/crates/yi-agent-subagent yi-agent-rs/crates/yi-agent
git commit -m "refactor(tools): remove guardian-brokered managed process spawning"
```

---

### Task 2: Collapse `yi-agent-subagent` to Embedded-Only Bring-Up

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-subagent/src/managed_binding.rs`
- Delete: `yi-agent-rs/crates/yi-agent-subagent/src/managed_startup.rs`
- Delete: `yi-agent-rs/crates/yi-agent-subagent/tests/bringup_policy.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/binding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/Cargo.toml`

**Interfaces:**
- Consumes: `yi_agent_lifecycle::scope::runtime_directory` and `yi_agent_lifecycle::scope::daemon_socket`.
- Produces:
  - `yi_agent_subagent::attach`: embedded-only `ensure_owned_runtime` / `ensure_owned_runtime_with_binding` / `project_runtime_directory` / `ignore_project_local_runtime_state` (no `BringUpPolicy`, no `prepare_managed_runtime`, no `ensure_owned_runtime_with_policy`, no `ArtifactIdentity`).
  - `yi_agent_subagent::binding::RuntimeBinding`: no `BringUpChoice`, no `client_run_id` / `expected` / `instance_home` on `RepairPlan`; always repairs via embedded bring-up.
  - `yi_agent_subagent::thread_root::ThreadRoot`: no managed `RootAuthorityBroker` / `RootBindIntent` / `RootAuthorityEntry` path; attaches directly to the embedded daemon.

- [ ] **Step 1: Delete managed-only modules and test file in `yi-agent-subagent`**

Delete:
- `yi-agent-rs/crates/yi-agent-subagent/src/managed_binding.rs`
- `yi-agent-rs/crates/yi-agent-subagent/src/managed_startup.rs`
- `yi-agent-rs/crates/yi-agent-subagent/tests/bringup_policy.rs`

Remove `pub mod managed_binding;` and `pub mod managed_startup;` from `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`.

- [ ] **Step 2: Strip managed bring-up branches from `attach.rs`, `binding.rs`, and `thread_root.rs`**

1. In `attach.rs`:
   - Delete `BringUpPolicy`, `process_bringup_choice`, `prepare_managed_runtime`, `ensure_owned_runtime_with_policy`, `MANAGED_START_BUDGET`, and all `ArtifactIdentity` / guardian-probe helpers.
   - Keep `project_runtime_directory`, `ignore_project_local_runtime_state`, `ensure_owned_runtime`, `ensure_owned_runtime_with_binding`, `AttachedProjectRuntime`, `AttachFailure`, and all embedded-daemon attach/detach/worker-factory functions.
2. In `binding.rs`:
   - Delete `BringUpChoice` struct and its `Default` impl.
   - Remove `bringup` and `client_run_id` fields from `RepairPlan` and from `RuntimeBinding` constructors (`managed`, `managed_with_binding`, etc. — keep clean embedded-only signatures).
   - Simplify `repair()` to call `attach::ensure_owned_runtime_with_binding(...)` directly.
3. In `thread_root.rs`:
   - Remove `RootBindIntent`, `RootAuthorityBroker` (or managed-broker fields/methods), and managed-authority tests (`RootAuthorityEntry` / `RootIntentRequest`). Keep `ThreadRoot`'s embedded attach, repair-on-generation-bump, and delegation tool wiring intact.
4. In `yi-agent-rs/crates/yi-agent-subagent/Cargo.toml`: remove `yi-agent-supervisors` dependency if no longer referenced by `yi-agent-subagent` (keep `yi-agent-lifecycle` for `scope::runtime_directory`).

- [ ] **Step 3: Verify `yi-agent-subagent` compiles and passes all tests**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-subagent && cargo clippy --all-targets --all-features -p yi-agent-subagent -- -D warnings
```
Expected: All `yi-agent-subagent` tests pass, zero warnings.

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-subagent
git commit -m "refactor(subagent): collapse runtime bring-up and thread_root to embedded-only"
```

---

### Task 3: Remove Managed Authority, Local Management, and `runtime/status` from `yi-agent-app-server`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/server/local_management.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/server/management_client.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/runtime_status.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/runtime.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/shell_authorization.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/management.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/runtime_status.rs`
- Delete: `desktop/src/lib/generated/ClientKindDto.ts`, `ClientSummaryView.ts`, `Compatibility.ts`, `ImpactCountsView.ts`, `ImpactEntryView.ts`, `ImpactRevisionView.ts`, `LeaseModeDto.ts`, `OperationStatus.ts`, `RestartPreview.ts`, `RuntimeIdentityView.ts`, `RuntimeModeDto.ts`, `RuntimeStatusView.ts` (if `ts-rs` exports them from `runtime_status.rs` and nothing in `desktop/src/` imports them)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/resident_watch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/stdio.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/*.rs`, `session_driver_tests.rs`, `legacy_migration_tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/.test-count-baseline`

**Interfaces:**
- Consumes: simplified `yi_agent_subagent::attach` and `yi_agent_subagent::binding::RuntimeBinding` from Task 2.
- Produces: `yi-agent-app-server` with no `ManagedAuthority`, `ManagedSlot`, `BringUpChoice`, `ShellAuthorization`, `_shell/*` local management corridor, or `runtime/status` RPC; `resident_watch`, `driver/tick.rs`, `rpc/kanban.rs`, and `server/assembly.rs` always use embedded bring-up.

- [ ] **Step 1: Delete managed-only modules and tests in `yi-agent-app-server`**

Delete:
- `src/server/local_management.rs`
- `src/server/management_client.rs`
- `src/runtime_status.rs`
- `src/rpc/runtime.rs`
- `src/shell_authorization.rs`
- `src/server/tests/management.rs`
- `src/server/tests/runtime_status.rs`

Remove their `mod` / `pub mod` declarations in `src/lib.rs`, `src/server.rs`, `src/rpc/mod.rs`, and `src/server/tests/mod.rs`.

- [ ] **Step 2: Remove `ManagedAuthority`, `ManagedSlot`, `BringUpChoice`, `ShellAuthorization`, and `_shell/*` plumbing**

1. `src/server.rs`: remove `ManagedAuthority`, `ManagedSlot`, `managed_snapshot`, `ClientShellAuthorizations`, and the `bringup` / `managed` fields on server context structs.
2. `src/rpc/mod.rs`: remove `Domain::Runtime`, `shell_authorization`, `managed`, `bringup` fields from `AppState` and dispatcher routing.
3. `src/server/transport/{mod.rs,scoped.rs,stdio.rs}`: remove `handle_local_management`, `managed_prepare_handle`, `management_surface`, `install_managed_identity`, `client_shell_authorizations`, and `management` parameters.
4. `src/server/assembly.rs`: remove `BringUpChoice` parameter and `BringUpPolicy::Managed` arm; always call `ensure_owned_runtime_with_binding`.
5. `src/server/resident_watch.rs` & `src/server/driver/tick.rs`: remove `BringUpChoice` / `BringUpPolicy` parameters and `may_run_driver_tick` managed-mode checks; always run embedded supervision/tick.
6. `src/rpc/kanban.rs`: remove `BringUpChoice` / `MANAGED_START_BUDGET` / `BringUpPolicy::Managed` arm from `wake_project_daemon` and remove the two managed-only unit tests at the bottom (`missing_home` / `missing_expected`).
7. `src/server/thread_index.rs`, `src/server/driver/launcher.rs`, `src/server/turn/start.rs`, `src/ws.rs`: drop `managed` and `bringup` parameters and fields.
8. Update remaining tests in `src/server/tests/*.rs`, `src/server/session_driver_tests.rs`, and `src/server/legacy_migration_tests.rs` to match the simplified signatures (delete tests that exclusively tested `ManagedAuthority`, `ShellAuthorization`, or `BringUpPolicy::Managed`).

- [ ] **Step 3: Check generated TypeScript DTOs and `bindings-check`**

Check whether anything in `desktop/src/` still references the 12 `runtime_status` generated `.ts` files:
```bash
rg -n "ClientKindDto|ClientSummaryView|Compatibility|ImpactCountsView|ImpactEntryView|ImpactRevisionView|LeaseModeDto|OperationStatus|RestartPreview|RuntimeIdentityView|RuntimeModeDto|RuntimeStatusView" desktop/src/ --glob '!desktop/src/lib/generated/**'
```
If zero matches, delete those 12 files from `desktop/src/lib/generated/` and run `cd yi-agent-rs && just bindings-check`.

- [ ] **Step 4: Regenerate `.test-count-baseline` and verify `yi-agent-app-server`**

Run:
```bash
cd yi-agent-rs && bash scripts/test-count-guard.sh --update
git diff --stat crates/yi-agent-app-server/.test-count-baseline
cargo nextest run --all-features -p yi-agent-app-server && cargo clippy --all-targets --all-features -p yi-agent-app-server -- -D warnings
```
Verify in `git diff crates/yi-agent-app-server/.test-count-baseline` that every removed line belongs to `local_management`, `management_client`, `runtime_status`, `shell_authorization`, or managed-only tests.

- [ ] **Step 5: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/generated
git commit -m "refactor(app-server): remove managed authority, local management, and runtime/status"
```

---

### Task 4: Remove Managed Runtime, Startup, Frontend Lease, and `internal-runtime` from `yi-agent`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent/src/managed_runtime.rs`
- Delete: `yi-agent-rs/crates/yi-agent/src/managed_startup.rs`
- Delete: `yi-agent-rs/crates/yi-agent/src/frontend_lease.rs`
- Delete: `yi-agent-rs/crates/yi-agent/tests/managed_production_integration.rs`
- Delete: `yi-agent-rs/crates/yi-agent/tests/managed_runtime_lifecycle.rs`
- Delete: `yi-agent-rs/crates/yi-agent/tests/managed_roles.rs`
- Delete: `yi-agent-rs/crates/yi-agent/tests/frontend_runtime_lease.rs`
- Delete: `yi-agent-rs/crates/yi-agent/tests/managed_sidecar_harness/` (directory)
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/build_info.rs`
- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml`

**Interfaces:**
- Consumes: simplified `yi-agent-subagent` (Task 2) and `yi-agent-app-server` (Task 3).
- Produces: `yi-agent` CLI/TUI binary with no `internal-runtime` subcommand, no `frontend_lease`, no `managed_runtime` / `managed_startup`, and all CLI/TUI/app-server entry points running embedded directly.

- [ ] **Step 1: Delete managed-only source modules and integration tests in `yi-agent`**

Delete:
- `src/managed_runtime.rs`
- `src/managed_startup.rs`
- `src/frontend_lease.rs`
- `tests/managed_production_integration.rs`
- `tests/managed_runtime_lifecycle.rs`
- `tests/managed_roles.rs`
- `tests/frontend_runtime_lease.rs`
- `tests/managed_sidecar_harness/`

- [ ] **Step 2: Clean up `config.rs`, `main.rs`, and `build_info.rs`**

1. In `src/config.rs`: remove `Command::InternalRuntime` and `InternalRuntimeAction`.
2. In `src/main.rs`:
   - Remove `mod frontend_lease;`, `mod managed_runtime;`, `mod managed_startup;`.
   - Remove `Command::InternalRuntime` dispatch, `run_internal_identity`, `run_internal_guardian`, `run_internal_daemon`.
   - Remove `frontend_lease` fields/registration/release/lost-client checks in both headless `run` and TUI driver paths.
   - Remove `BringUpPolicy` / `process_bringup_choice` / `start_managed_run` / `begin_managed_frontend` helpers and their unit tests.
   - Update `app-server` / `ws` calls to match Task 3's simplified signatures (no `BringUpChoice`).
3. In `src/build_info.rs`: remove `ArtifactIdentity` builder and `FOREGROUND_ROOT_CAPABILITY` reference (keep `build_id` / `display_version` helpers if still used by `--version` or `build_identity.rs`; check `tests/runtime_build_identity.rs` and delete it if `build_identity.rs` is only used for `internal-runtime identity`).
4. In `yi-agent-rs/crates/yi-agent/Cargo.toml`: remove `yi-agent-lifecycle` if no longer referenced directly.

- [ ] **Step 3: Verify `yi-agent` compiles and passes all tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent && cargo clippy --all-targets --all-features -p yi-agent -- -D warnings
```
Expected: All remaining `yi-agent` tests pass, zero warnings.

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent
git commit -m "refactor(cli): remove internal-runtime subcommand, frontend lease, and managed startup"
```

---

### Task 5: Remove `serve_authority_bridge`, `AttachAuthority::Managed`, and `ForegroundBridge` from `yi-agent-store`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-store/src/ipc/authority.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/tests/managed_attach_authority.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/foreground.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/Cargo.toml`

**Interfaces:**
- Consumes: `yi_agent_lifecycle::scope` (`daemon_socket`, `instance_home_from_env`, `instance_home_for_sockets`) and `yi_agent_lifecycle::deadline::Deadline`.
- Produces: `yi-agent-store` with zero references to `yi_agent_lifecycle::authorization`, `yi_agent_lifecycle::codec`, `yi_agent_lifecycle::foreground`, or `yi_agent_lifecycle::types`. `ForegroundErrorCode` (if still needed by `yi-agent-store/src/foreground.rs`) is defined locally inside `yi-agent-store/src/foreground.rs`.

- [ ] **Step 1: Delete authority-bridge modules and managed attach authority test**

Delete:
- `src/ipc/authority.rs`
- `src/ipc/foreground.rs`
- `tests/managed_attach_authority.rs`

Remove `pub mod authority;`, `mod foreground;`, and `pub use foreground::ForegroundBridge;` from `src/ipc/mod.rs`.

- [ ] **Step 2: Strip managed authority plumbing from `daemon.rs`, `runtime.rs`, and `foreground.rs`**

1. In `src/ipc/daemon.rs`:
   - Delete `serve_authority_bridge` and the `managed: Option<AuthorizationLedger>` / authority-bridge `UnixStream` parameters from `Daemon::start*` constructors.
   - Keep `Daemon::start` / `Daemon::start_with_worker_factory` for embedded mode intact.
2. In `src/runtime.rs`:
   - Remove `foreground_bridge`, `attach_authority`, `managed_authorizations`, `adopt_managed_authority`, `apply_authorization_update`, `install_root_authority`, and `handle_bridge_frame`.
   - Simplify attach/bind checks that consulted `attach_authority` or `foreground_bridge` so embedded mode proceeds directly without a guardian ledger.
3. In `src/foreground.rs`:
   - Replace `use yi_agent_lifecycle::foreground::ForegroundErrorCode;` with a local `ForegroundErrorCode` enum (or remove `code()` if nothing outside `ipc/foreground.rs` calls it; verify with `rg ForegroundErrorCode yi-agent-rs/crates/`).
4. In `tests/runtime_ipc.rs`:
   - Remove the managed `AuthorizationLedger` / `RootBindIntent` test block (around lines 6090–6400).
   - Keep all embedded IPC, fork, schedule, and recovery tests intact.

- [ ] **Step 3: Verify `yi-agent-store` has zero references to non-scope/deadline `yi-agent-lifecycle` modules and passes all tests**

Run:
```bash
rg "yi_agent_lifecycle::(authorization|codec|foreground|types|client|leases|managed|preview|production)" yi-agent-rs/crates/yi-agent-store/
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store && cargo clippy --all-targets --all-features -p yi-agent-store -- -D warnings
```
Expected: `rg` returns 0 matches; all `yi-agent-store` tests pass, zero warnings.

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-store
git commit -m "refactor(store): remove authority bridge and managed attach authorization"
```

---

## Phase 4: Delete Managed Lifecycle Engine, Strip `yi-agent-lifecycle`, Clean Scripts/CI & Docs

### Task 6: Delete `yi-agent-supervisors/src/lifecycle/` and Managed Integration Tests

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/` (entire directory: all 22 files)
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/client_reclamation.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/daemon_ready_authority.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/execution_admission.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/guardian_control.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/guardian_handover.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/guardian_status.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/managed_bringup.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/managed_channel.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/managed_channel_authority.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/managed_process_groups.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/migration_gateway.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/runtime_migration.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/runtime_restart_preview.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/runtime_scope.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/runtime_switch.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/socket_agreement.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/support/` (only if `tests/supervisor.rs` does not use it — check first!)
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/watch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/Cargo.toml`

**Interfaces:**
- Consumes: `yi_agent_lifecycle::scope::default_runtime_directory` and `yi_agent_lifecycle::deadline::Deadline`.
- Produces: `yi-agent-supervisors` containing only generic plugin supervision (`daemon`, `manifest`, `query_client`, `refresh`, `supervisor`, `switch`, `watch`, `watchman`) and its `tests/supervisor.rs` suite.

- [ ] **Step 1: Check `tests/support/` usage and delete `src/lifecycle/` plus the 16 managed test files**

Run:
```bash
rg -n "support" yi-agent-rs/crates/yi-agent-supervisors/tests/supervisor.rs
```
Delete `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/` and all 16 managed test files listed above (keep `tests/supervisor.rs`; delete `tests/support/` only if `supervisor.rs` does not reference it).

- [ ] **Step 2: Clean up `src/lib.rs`, `src/watch.rs`, and `Cargo.toml`**

1. In `src/lib.rs`: remove `pub mod lifecycle;`.
2. In `src/watch.rs`: remove `may_start_unattended` and any `crate::lifecycle::retirement` / `instance_gate` managed-migration references; keep `ensure_daemons`, `ensure_daemons_until`, `ensure_daemons_with`, and the embedded unattended loop.
3. In `Cargo.toml`: remove any dev-dependencies that were only used by deleted lifecycle tests (e.g., `rusqlite`, `tar`, `flate2`, `ed25519-dalek`, `base64` — verify with `rg` in `src/` and `tests/supervisor.rs` before removing each).

- [ ] **Step 3: Verify `yi-agent-supervisors` compiles and passes all tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-supervisors && cargo clippy --all-targets --all-features -p yi-agent-supervisors -- -D warnings
```
Expected: All unit tests and `tests/supervisor.rs` pass, zero warnings.

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-supervisors
git commit -m "refactor(supervisors): delete managed guardian lifecycle engine and tests"
```

---

### Task 7: Strip `yi-agent-lifecycle` Down to Minimal `scope` + `deadline`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/src/authorization.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/src/client.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/src/codec.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/src/foreground.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/src/leases.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/src/managed/` (directory)
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/src/preview.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/src/production.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/src/types.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/tests/bundled_manifest.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/tests/client_leases.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/tests/control_client.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/tests/control_codec.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/tests/managed_fdpass.rs`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/scope.rs`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/Cargo.toml`

**Interfaces:**
- Consumes: none.
- Produces: minimal `yi-agent-lifecycle` exporting only `pub mod deadline;` and `pub mod scope;`, keeping `examples/daemon_socket_contract_probe.rs` and `tests/daemon_socket_contract.rs` passing.

- [ ] **Step 1: Verify no workspace crate still references any module being deleted**

Run:
```bash
rg "yi_agent_lifecycle::(authorization|client|codec|foreground|leases|managed|preview|production|types|CONTROL_VERSION|GUARDIAN_SOCKET_FILE|MAX_CONTROL_FRAME|CONTROL_REQUEST_TIMEOUT|AUTHORIZE_BUDGET|MANAGED_CHANNEL_BUDGET)" yi-agent-rs/crates/ --glob '!yi-agent-rs/crates/yi-agent-lifecycle/**'
```
Expected: 0 matches. If any stray reference exists, clean it up before deleting.

- [ ] **Step 2: Delete unused modules/tests and trim `lib.rs`, `scope.rs`, and `Cargo.toml`**

1. Delete the 9 source files/dirs and 5 test files listed above.
2. In `src/lib.rs`: keep only `pub mod deadline;` and `pub mod scope;`; remove all control-protocol constants (`CONTROL_VERSION`, `GUARDIAN_SOCKET_FILE`, `MAX_CONTROL_FRAME`, `CONTROL_REQUEST_TIMEOUT`, `AUTHORIZE_BUDGET`, `MANAGED_CHANNEL_BUDGET`).
3. In `src/scope.rs`: remove `resolve`, `ScopeExt`, `guardian_socket`, `control_path`, `control_socket` (which referenced `RuntimeScope` / `GUARDIAN_SOCKET_FILE`). Keep `MAX_SOCKET_PATH_BYTES`, `DAEMON_SOCKET_FILE`, `runtime_project_root`, `canonicalize_allowing_missing`, `socket_directory`, `daemon_socket`, `instance_home_for_sockets`, `instance_home_from_env`, `runtime_directory`, `default_runtime_directory`, `SocketPathTooLong`, and their unit tests.
4. In `Cargo.toml`: remove `serde`, `getrandom`, `libc` if no longer used by `scope.rs` or `deadline.rs` (note: keep `serde_json` only as a `[dev-dependencies]` if `examples/daemon_socket_contract_probe.rs` or `tests/daemon_socket_contract.rs` uses it; keep `sha2` for socket directory hashing).

- [ ] **Step 3: Verify `yi-agent-lifecycle` and cross-crate socket contract tests**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-lifecycle --tests --examples && cargo clippy --all-targets --all-features -p yi-agent-lifecycle -- -D warnings
cargo test -p yi-agent-kanban-ipc --test daemon_socket_contract
```
Expected: All tests pass, `daemon_socket_contract_probe` builds cleanly, zero warnings.

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-lifecycle
git commit -m "refactor(lifecycle): strip crate down to scope and deadline"
```

---

### Task 8: Clean Up Packaging Scripts, `rebuild.sh`, `nextest.toml`, `justfile`, and CI Config

**Files:**
- Delete: `desktop/scripts/finalize-runtime-bundle.sh`
- Delete: `desktop/scripts/test_runtime_build_identity.sh`
- Modify: `desktop/scripts/package-npm-app.sh`
- Modify: `desktop/scripts/release-dmg.sh`
- Modify: `scripts/rebuild.sh`
- Modify: `yi-agent-rs/.config/nextest.toml`
- Modify: `yi-agent-rs/justfile`
- Modify: `.gitlab-ci.yml`
- Modify: `.github/workflows/ci.yml` (check for any stale references)

**Interfaces:**
- Consumes: removal of `internal-runtime` (Task 4) and managed tests (Tasks 1–7).
- Produces: packaging scripts sign sidecar → desktop → app directly without `internal-runtime identity` or `runtime-sidecar.json`; CI and `justfile` no longer invoke deleted `runtime-lifecycle-check` or reference deleted test binaries in `nextest.toml`.

- [ ] **Step 1: Update desktop packaging scripts to sign directly without `finalize-runtime-bundle.sh`**

1. In `desktop/scripts/package-npm-app.sh` and `desktop/scripts/release-dmg.sh`: replace the `bash "$HERE/scripts/finalize-runtime-bundle.sh" ...` call with direct ad-hoc signing of the sidecar and outer `.app` bundle (`codesign --force --sign - "$APP/Contents/MacOS/yi-agent"`, `codesign --force --sign - "$APP/Contents/MacOS/desktop"` if present, `codesign --force --sign - "$APP"`, `codesign --verify --strict "$APP"`), matching the signing order in `CLAUDE.md` without calling `internal-runtime identity` or writing `runtime-sidecar.json`.
2. Delete `desktop/scripts/finalize-runtime-bundle.sh` and `desktop/scripts/test_runtime_build_identity.sh`.

- [ ] **Step 2: Clean up `scripts/rebuild.sh`, `nextest.toml`, `justfile`, and `.gitlab-ci.yml`**

1. In `scripts/rebuild.sh`: remove `guardian_pid_records`, `is_recorded_guardian`, `stop_recorded_guardians`, and its call in the stop sequence (keep normal daemon stop and process cleanup).
2. In `yi-agent-rs/.config/nextest.toml`:
   - Remove `binary_id(yi-agent::managed_production_integration)` and `binary_id(yi-agent::frontend_runtime_lease)` from the serialized test-group filter (keep `binary_id(yi-agent-supervisors::supervisor)`).
   - Remove the `binary_id(yi-agent-lifecycle) and test(client::tests::a_refused_heartbeat_marks_the_lease_lost_without_retrying)` override block.
   - Clean up stale comments referencing deleted test binaries.
3. In `yi-agent-rs/justfile`: delete the `runtime-lifecycle-check` recipe (all 9 of its targets are now deleted).
4. In `.gitlab-ci.yml`: remove `- just runtime-lifecycle-check` and its comment block from `ci-push`.

- [ ] **Step 3: Check shell script syntax and nextest config validity**

Run:
```bash
bash -n scripts/rebuild.sh desktop/scripts/package-npm-app.sh desktop/scripts/release-dmg.sh
cd yi-agent-rs && cargo nextest list --all-features --profile ci >/dev/null
```
Expected: All shell syntax checks pass and `nextest list` loads `.config/nextest.toml` with zero errors or unknown-filter warnings.

- [ ] **Step 4: Commit**

```bash
git add -A desktop/scripts scripts/rebuild.sh yi-agent-rs/.config/nextest.toml yi-agent-rs/justfile .gitlab-ci.yml
git commit -m "chore(ci): remove managed runtime packaging, rebuild guardian steps, and lifecycle CI job"
```

---

### Task 9: Update Project Management Docs & Run Full Verification Gate

**Files:**
- Modify: `docs/project-management/yi-agent-tui.md` (mark deleted `frontend_lease` item as `[-]` with explanation)
- Modify: `docs/project-management/desktop.md` (mark deleted managed-runtime production-integration item as `[-]` and add `[x]` entry for Phase 3 & 4 completion with verifiable evidence)
- Modify: `docs/project-management/README.md` (sync completed/total counts for modified module docs)
- Modify: `docs/superpowers/specs/2026-11-29-remove-managed-runtime-design.md` (update status from Draft to Implemented)

**Interfaces:**
- Consumes: all changes from Tasks 1–8.
- Produces: accurate project-management records and full green verification across Rust workspace and desktop frontend.

- [ ] **Step 1: Run `cargo fmt --all` and full `just ci` in `yi-agent-rs/`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: All 24 gates in `just ci` pass green (including `fmt-check`, `lint`, `test-count-check`, `test`, `build`, `bindings-check`, `msrv-check`, `affected-check`, `audit`).

- [ ] **Step 2: Run desktop frontend verification**

Run:
```bash
cd desktop && npx tsc --noEmit && npm test && npm run build
```
Expected: 0 TypeScript errors, all Vitest suites pass, `dist/` builds cleanly.

- [ ] **Step 3: Update `docs/project-management/` and spec status**

Update `docs/project-management/desktop.md`, `docs/project-management/yi-agent-tui.md`, and `docs/project-management/README.md` with the exact verifiable evidence from Steps 1–2 (test counts, deleted modules, `just ci` pass), strictly using `[x]` / `[ ]` / `[-]` (never `[~]`). Update `docs/superpowers/specs/2026-11-29-remove-managed-runtime-design.md` status to Implemented.

- [ ] **Step 4: Final commit**

```bash
git add docs/project-management docs/superpowers/specs/2026-11-29-remove-managed-runtime-design.md
git commit -m "docs: record removal of managed runtime phase 3 and 4"
```
