# Consolidate Subagent Runtime to Embedded-Only Architecture

Date: 2026-11-29
Status: Implemented (2026-11-29, Phase 3 & 4) — plan: docs/superpowers/plans/2026-11-29-remove-managed-runtime-phase3-4.md

## 1. Problem & Goal

The subagent runtime currently maintains two parallel bring-up and ownership models:

- **Embedded mode** (`BringUpPolicy::Embedded`): the client process starts an in-process project daemon (`Daemon`) under an exclusive `flock` on demand, shares it with any concurrent local client in the same project, and lets surviving clients re-establish a daemon if the host exits.
- **Managed mode** (`BringUpPolicy::Managed`): an external `guardian` process manages `internal-runtime daemon`, offline binary snapshots under `~/.yi-agent/artifacts/`, control-socket leases and heartbeats, cross-version restart preview and hot-switching, legacy migration flows, an 8-stage `ManagedStartStage` gate, and a dedicated Tauri shell control plane (`desktop/src-tauri/src/runtime_lifecycle.rs`, `yi-agent-supervisors/src/lifecycle/`, `yi-agent-lifecycle/`).

Maintaining both modes adds roughly 30,000 lines of lifecycle, lease, authorization, and UI machinery across Rust and TypeScript. Every runtime change has to be duplicated or guarded across both paths, desktop and TUI behaviors drift, and interactions between leases, draining, and authorization gates have been the primary source of recurring "subagent delegation unavailable / Connection refused" disruptions.

**Goal:** Eliminate the dual-track architecture by converging all entry points (desktop app-server, TUI, headless CLI, kanban runner) onto the single **Embedded** model, and completely remove the Managed runtime stack and its desktop control plane.

## 2. Decisions & Boundaries

### 2.1 Multi-Client Sharing Model (First-Open Hosts, Others Borrow)
- Within a project's canonical runtime directory (shared across git linked worktrees via `yi_agent_lifecycle::scope::runtime_directory`), the first client needing subagents starts an embedded `Daemon` and holds the instance lock.
- Subsequent local clients (e.g., TUI opened alongside the desktop app for the same project) detect the live business socket and attach to it directly.
- When the host client exits, its embedded daemon stops cleanly. Any surviving client automatically detects the closed socket on its next delegation call and starts a replacement embedded daemon (existing `RuntimeBinding::repair` + `ThreadRoot` re-attach path).
- Accepted trade-off: closing the host client interrupts in-flight subagents owned by a borrowing client until the next call re-establishes the daemon.

### 2.2 Complete Removal of Managed Mode (No Dual-Track Retention)
- Do not keep Managed mode behind a feature flag or environment toggle after migration.
- Remove all Managed-only code, IPC/control protocols, Tauri commands, frontend hooks/banners, and Managed-only tests.

### 2.3 No In-App Legacy Migration Code
- Do not add startup detection, forced shutdown, or automatic disk cleanup for old `guardian` processes, `~/.yi-agent/artifacts/`, `selection.json`, or `reclaim-guardian-*.json` files.
- Normal app restart / `scripts/rebuild.sh` stops existing processes; leftover artifact/reclaim files are harmless and ignored by Embedded mode.

## 3. Scope: What to Remove vs. What to Keep

### 3.1 Removed
1. **External guardian & supervisor lifecycle stack** (`yi-agent-supervisors/src/lifecycle/`):
   - `guardian.rs`, `bringup.rs`, `reclaim.rs`, `handover.rs`, `root_authority.rs`, `managed_channel.rs`, `switch.rs`, `switch_managed.rs`, `preview.rs`, `migration.rs`, `migration_gateway.rs`, `migration_operation.rs`, `legacy_evidence.rs`, `retirement.rs`, `admission.rs`, `claim.rs`, `daemon_ready.rs`, `foreground_executions.rs`, `processes.rs`, `roles.rs`, `scope.rs`, `selection.rs`.
   - `internal-runtime` hidden CLI subcommands (`guardian`, `daemon`, `identity`) and binary snapshot staging under `~/.yi-agent/artifacts/`.
2. **Lifecycle control protocol** (`yi-agent-lifecycle`):
   - Guardian control socket client/codec (`client.rs`, `codec.rs`), frontend lease state machine (`leases.rs`), managed fd-passing spawn channels (`managed/`), restart preview (`preview.rs`), production brokering DTOs (`production.rs`), and guardian-based `AttachAuthority::Managed` / `AuthorizationLedger` (`authorization.rs`).
3. **Desktop shell & UI control plane**:
   - Tauri modules: `desktop/src-tauri/src/runtime_lifecycle.rs`, `runtime_management.rs`, `runtime_manifest.rs`, `foreground_root.rs`, and all `runtime_*` Tauri commands/permissions/quit-drain waiting.
   - Frontend hooks/libs/components: `useRuntimeLease.ts`, `useRuntimeLifecycle.ts`, `runtimeLease.ts`, `runtimeLifecycle.ts`, `runtimeMigration.ts`, `runtimeStartupIssue.ts`, `RuntimeVersionBanner.tsx`, `VersionMismatchBanner.tsx`, `RuntimeStartupNotice.tsx`, `RuntimeActivationNotice.tsx`, and associated tests.
   - `desktop/scripts/finalize-runtime-bundle.sh` and `desktop/scripts/test_runtime_build_identity.sh` (if only used for managed artifact identity).
4. **Client/server dual-track plumbing**:
   - `BringUpPolicy` enum and `BringUpChoice` managed fields (`expected`, `instance_home`).
   - `ManagedAuthority`, `ManagedSlot`, `management_client.rs`, `local_management.rs`, `runtime_status.rs` in `yi-agent-app-server`.
   - `managed_runtime.rs`, `managed_startup.rs`, `frontend_lease.rs` in `yi-agent` (CLI/TUI) and `managed_binding.rs`, `managed_startup.rs` in `yi-agent-subagent`.
   - `managed_process.rs` (guardian-brokered bash spawn channel) in `yi-agent-tools` if it only exists for Managed mode.
   - `serve_authority_bridge` and `AttachAuthority::Managed` plumbing in `yi-agent-store`.

### 3.2 Preserved
1. **Subagent execution & recovery core**:
   - `yi-agent-store` embedded `Daemon`, `RuntimeCoordinator`, SQLite persistence, worker panic isolation, and post-restart child recovery.
   - `yi-agent-subagent` `RuntimeBinding`, `ThreadRoot`, `TurnSlot`, `DaemonAgentWorkerFactory`, and delegation tools (`spawn_agent`, `wait_agent`, `inspect_agent`, `send_message`, `cancel_agent`).
   - Session delegation & foreground turn wire types (`yi_agent_lifecycle::session_delegation`, `foreground` types still used by `yi-agent-store` / `yi-agent-subagent`, plus `scope::runtime_directory` and `deadline::Deadline`). If `yi-agent-lifecycle` shrinks to only `scope`, `deadline`, `session_delegation`, and minimal `foreground` types, either keep it as a tiny pure-DTO crate or fold its remaining modules into `yi-agent-store` / `yi-agent-core` in Phase 4.
2. **Project runtime directory resolution**:
   - Canonical project-local `.yi-agent/runtime/` resolution shared across git linked worktrees (`scope::runtime_directory`).
3. **Kanban runner & resident watch**:
   - `yi-agent-kanban-runner` concurrency slot leases (`~/.yi-agent/superpowers-kanban/leases`), merge gate, and `resident_watch` loop (which now always runs embedded without checking `BringUpPolicy::Embedded` or managed migration markers).
   - `yi-agent-supervisors` generic plugin supervision (`supervisor.rs`, `daemon.rs`, `manifest.rs`, `watch.rs`, `switch.rs`, `query_client.rs`, `refresh.rs`).
4. **Per-thread delegation status notice**:
   - `DelegationWarningNotice` and `Notification::DelegationStatusUpdated` remain so genuine local failures (e.g., unwritable directory, broken catalog) are still surfaced honestly per thread.
5. **Runtime settings tab**:
   - `SettingsRuntimeTab` manages model/execution runtime settings (not guardian lifecycle) and is preserved unchanged.

## 4. Phased Rollout Plan

Because the removal spans ~30,000 lines across TypeScript, Tauri, and 7 Rust crates, execution is split into **4 independently shippable, CI-green phases**:

### Phase 1: Switch All Entry Points to Embedded-Only (Behavior Cutover)
- Default and force all entry points (desktop app-server, TUI, CLI, kanban) to `BringUpPolicy::Embedded`.
- Disable desktop `useRuntimeLease` / `useRuntimeLifecycle` activation and Tauri shell managed-authority brokering so no `guardian` process is ever spawned.
- Ensure `resident_watch` and kanban wake paths always use embedded bring-up.
- **Verification gate:** Full `just ci` + `desktop` `npm test`, plus real-world smoke check (multi-project switching in desktop, concurrent desktop + TUI on the same project, kanban card dispatch) before proceeding to destructive deletions.

### Phase 2: Remove Desktop UI & Tauri Shell Control Plane
- Delete managed runtime banners, hooks, and libs from `desktop/src/`.
- Delete `runtime_lifecycle.rs`, `runtime_management.rs`, `runtime_manifest.rs`, `foreground_root.rs`, and `runtime_*` commands/permissions from `desktop/src-tauri/`.
- Simplify Tauri app quit handling to exit without waiting for guardian lease drains.
- **Verification gate:** `cd desktop && npm test && npm run build`, `cargo test` in `desktop/src-tauri`, and `just ci` in `yi-agent-rs`.

### Phase 3: Remove Dual-Track Branching & Managed Client Plumbing
- Collapse `BringUpPolicy` / `BringUpChoice` to a single embedded path across `yi-agent-subagent`, `yi-agent-app-server`, `yi-agent`, and `yi-agent-tools`.
- Delete `ManagedAuthority`, `management_client.rs`, `local_management.rs`, `runtime_status.rs`, `managed_runtime.rs`, `managed_startup.rs`, `frontend_lease.rs`, `managed_binding.rs`, and guardian-channel bash spawning (`managed_process.rs`).
- Remove `serve_authority_bridge` and `AttachAuthority::Managed` from `yi-agent-store`.
- **Verification gate:** `just ci` green in `yi-agent-rs/`.

### Phase 4: Delete Managed Lifecycle Engine, Tests, & Update Docs
- Delete `yi-agent-supervisors/src/lifecycle/` and all managed-only integration tests in `yi-agent-supervisors`, `yi-agent`, `yi-agent-store`, and `yi-agent-lifecycle`.
- Strip `yi-agent-lifecycle` down to only the pure DTO/scope/deadline modules still referenced by embedded execution (or inline them if trivial).
- Remove `internal-runtime` CLI subcommands and update `scripts/rebuild.sh` (drop guardian-specific steps if no longer needed) and `docs/project-management/`.
- **Verification gate:** `cargo fmt --all`, `just ci` green in `yi-agent-rs/`, `npm test` green in `desktop/`.

## 5. Risks & Mitigations

| Risk | Mitigation |
|---|---|
| Closing the host client interrupts a borrowing client's active subagent | Accepted by design (Section 2.1); borrowing client transparently repairs and starts a fresh embedded daemon on next delegation call, and post-restart recovery handles interrupted children. |
| Large deletion breaks hidden cross-crate references | Split into 4 phases with `just ci` green at every phase boundary; Phase 1 validates embedded-only behavior in real use before any code is deleted. |
| Accidentally removing tests that cover core subagent/kanban behavior | Phase 4 audits each test file before deletion: only guardian/lease/switch/migration/authority tests are removed; core subagent execution, panic isolation, recovery, and kanban tests remain. |
| Shared `yi-agent-lifecycle` DTOs (`scope`, `deadline`, `session_delegation`, `foreground`) still needed by `yi-agent-store` | Explicitly preserved in Section 3.2; cleaned up only after callers are simplified in Phases 2–3. |
