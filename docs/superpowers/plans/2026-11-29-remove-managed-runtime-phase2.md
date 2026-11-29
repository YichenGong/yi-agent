# Remove Managed Runtime Phase 2: Desktop UI & Tauri Shell Control Plane Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Delete the entire managed-runtime desktop control plane—frontend hooks/libs/banners in `desktop/src/` and Tauri shell lifecycle/management/manifest/foreground-root modules and commands in `desktop/src-tauri/`—leaving the desktop app cleanly on the embedded runtime model.

**Architecture:** Phase 1 (`f3ede872`) already switched all entry points to embedded-only and made `useRuntimeLease` / `RuntimeStartupNotice` / Tauri managed channel inert. Phase 2 deletes all of that dead desktop frontend and Tauri shell code, removes `yi-agent-lifecycle` from `desktop/src-tauri/Cargo.toml`, and simplifies Tauri app quit handling so exiting no longer waits on guardian lease drains. This phase touches only `desktop/` and does not conflict with the concurrent Rust-workspace protocol simplification card (`2026-11-29-simplify-subagent-protocol`).

**Tech Stack:** TypeScript / React / Vitest (`desktop/src/`), Rust / Tauri (`desktop/src-tauri/`).

**Spec:** `docs/superpowers/specs/2026-11-29-remove-managed-runtime-design.md` (Phase 2)

---

### Task 1: Delete Managed Runtime Hooks, Libs, Banners, and Tests from `desktop/src/`

**Files:**
- Delete: `desktop/src/hooks/useRuntimeLease.ts`
- Delete: `desktop/src/hooks/useRuntimeLease.test.tsx`
- Delete: `desktop/src/hooks/useRuntimeLifecycle.ts`
- Delete: `desktop/src/hooks/useRuntimeScopeKey.test.tsx`
- Delete: `desktop/src/lib/runtimeLease.ts`
- Delete: `desktop/src/lib/runtimeLease.test.ts`
- Delete: `desktop/src/lib/runtimeLifecycle.ts`
- Delete: `desktop/src/lib/runtimeLifecycle.test.ts`
- Delete: `desktop/src/lib/runtimeMigration.ts`
- Delete: `desktop/src/lib/runtimeMigration.test.ts`
- Delete: `desktop/src/lib/runtimeMigrationControl.test.ts`
- Delete: `desktop/src/lib/runtimeStartupIssue.ts`
- Delete: `desktop/src/lib/runtimeStartupIssue.test.ts`
- Delete: `desktop/src/components/RuntimeVersionBanner.tsx`
- Delete: `desktop/src/components/RuntimeVersionBanner.test.tsx`
- Delete: `desktop/src/components/VersionMismatchBanner.tsx`
- Delete: `desktop/src/components/VersionMismatchBanner.test.tsx`
- Delete: `desktop/src/components/RuntimeStartupNotice.tsx`
- Delete: `desktop/src/components/RuntimeStartupNotice.test.tsx`
- Delete: `desktop/src/components/RuntimeActivationNotice.tsx`
- Delete: `desktop/src/components/RuntimeActivationNotice.test.tsx`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/App.test.tsx`

- [ ] **Step 1: Delete the managed-runtime frontend files**

Delete all 21 files listed above. Keep `runtimeSettings.ts`, `runtimeSettingsBus.ts`, `runtimeSettingsDrafts.ts` (and their tests) untouched—they belong to `SettingsRuntimeTab`, not managed guardian lifecycle.

- [ ] **Step 2: Clean up `desktop/src/App.tsx` and `desktop/src/App.test.tsx`**

In `desktop/src/App.tsx`:
- Remove imports of `useRuntimeLease`, `RuntimeStartupNotice`, `RuntimeActivationNotice`, `wantedProjects`, `ACQUIRE_FAILED_REASON`, `startupIssueReason`.
- Remove `runtimeLease`, `runtimeLeaseIssues`, `retryRuntimeProject`, `prepareRuntimeProject`, and the `<RuntimeStartupNotice>` / `<RuntimeActivationNotice>` JSX blocks.
- Remove the inert `await prepareRuntimeProject(...)` calls (previously always returning `true` in Phase 1).
- Keep `ensureRuntimeActive` intact if it still handles remote-client (`isRemoteClient()`) lazy thread resume; remove only local-lease/managed-startup coupling.
- Update `desktop/src/App.test.tsx` to drop mocks/assertions for the deleted managed-runtime hooks/banners.
- Check `desktop/src/` CSS files for any dead `.runtime-startup-notice*` / `.runtime-version-banner*` rules if safe, or leave minimal cleanup.

- [ ] **Step 3: Verify desktop frontend tests and build**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: All Vitest suites pass and `dist/` builds cleanly with zero TypeScript errors.

---

### Task 2: Delete Managed Runtime & Foreground Root Modules from `desktop/src-tauri/`

**Files:**
- Delete: `desktop/src-tauri/src/runtime_lifecycle.rs`
- Delete: `desktop/src-tauri/src/runtime_management.rs`
- Delete: `desktop/src-tauri/src/runtime_manifest.rs`
- Delete: `desktop/src-tauri/src/foreground_root.rs`
- Delete: `desktop/src-tauri/tests/quit_drains_runtime.rs`
- Modify: `desktop/src-tauri/src/lib.rs`
- Modify: `desktop/src-tauri/src/bridge.rs`
- Modify: `desktop/src-tauri/build.rs`
- Modify: `desktop/src-tauri/capabilities/default.json` (and any other capability JSON listing `allow-runtime-*` / `allow-foreground-root-*`)
- Modify: `desktop/src-tauri/Cargo.toml`

- [ ] **Step 1: Delete the 4 Tauri modules and `quit_drains_runtime.rs`**

Delete `runtime_lifecycle.rs`, `runtime_management.rs`, `runtime_manifest.rs`, `foreground_root.rs`, and `tests/quit_drains_runtime.rs`.

- [ ] **Step 2: Clean `desktop/src-tauri/src/lib.rs`, `build.rs`, and capabilities**

1. In `desktop/src-tauri/src/lib.rs`:
   - Remove `mod foreground_root;`, `pub mod runtime_lifecycle;`, `pub mod runtime_management;`, `mod runtime_manifest;`.
   - Remove all 19 `runtime_*` and `foreground_root_*` commands from `tauri::generate_handler![...]`.
   - Remove `runtime_lifecycle::install(app.handle());` and `runtime_lifecycle::handle_run_event(app, &event);`.
   - Ensure app exit/quit handling (`RunEvent::ExitRequested` or default) cleanly exits without waiting for guardian drains (preserve macOS window-close hide behavior if that was handled separately in `lib.rs`).
2. In `desktop/src-tauri/build.rs`:
   - Remove all 19 `runtime_*` and `foreground_root_*` entries from `APP_COMMANDS`.
   - Check if `build.rs` still invokes `internal-runtime identity --json` or embeds a runtime manifest; if that was only for `runtime_manifest.rs`, remove that build-time probe and `serde_json` from `[build-dependencies]` if unused.
3. In `desktop/src-tauri/capabilities/*.json` (and any capability tests in `desktop/src-tauri/`):
   - Remove `allow-runtime-*` and `allow-foreground-root-*` permission entries so ACL tests stay green.

- [ ] **Step 3: Clean `desktop/src-tauri/src/bridge.rs` and `Cargo.toml`**

1. In `desktop/src-tauri/src/bridge.rs`:
   - Remove `management` map on `Sidecar`, `LocalSessions`, `LocalTransport`, `management_session`, `set_management_session`, `clear_management_session`, `reject_reserved_method`, `AUTHORIZE_ROOT_METHOD` frame interception, `redact_frame`, and `QuitState` checks.
   - Remove the Phase 1 regression test `spawn_local_once_does_not_enable_the_managed_channel` (now obsolete because the management channel no longer exists) and any `runtime_management` unit tests in `bridge.rs`.
2. In `desktop/src-tauri/Cargo.toml`:
   - Remove `yi-agent-lifecycle` dependency (verify no other file in `desktop/src-tauri` imports `yi_agent_lifecycle`).

- [ ] **Step 4: Verify `desktop/src-tauri` tests and build**

Run:
```bash
cd desktop/src-tauri && cargo fmt --all && cargo test
```
Expected: Compiles cleanly and all Tauri Rust tests (including ACL capability checks and bridge tests) pass.

---

### Task 3: Final Verification & Commit

- [ ] **Step 1: Re-run full desktop verification**

Run:
```bash
cd desktop && npm test && npm run build && cd src-tauri && cargo test
```
Expected: All frontend tests, Vite production build, and Tauri Rust tests pass.

- [ ] **Step 2: Commit**

```bash
git add -A && git commit -m "refactor(desktop): remove managed runtime control plane and UI banners (phase 2)"
```
