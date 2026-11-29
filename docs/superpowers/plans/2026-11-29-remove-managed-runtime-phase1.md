# Consolidate Subagent Runtime to Embedded-Only (Phase 1: Cutover) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Switch all production entry points (desktop app-server, Tauri shell, TUI, headless CLI, kanban runner) from Managed bring-up to Embedded-only bring-up so zero `guardian` processes are spawned and all subagent sessions run on the single in-process embedded daemon path.

**Architecture:** This plan executes **Phase 1 (Behavior Cutover)** from `docs/superpowers/specs/2026-11-29-remove-managed-runtime-design.md`. Rather than deleting 30,000 lines in one shot, Phase 1 flips the single policy decision in `yi-agent-subagent` / `yi-agent`, stops the Tauri shell and frontend from acquiring guardian leases or brokering `_shell/prepare`, and unblocks embedded `resident_watch` even on instances that previously wrote a managed retirement marker. Phases 2–4 (deletion of desktop UI, dual-track branches, and `yi-agent-supervisors/src/lifecycle/`) will follow in separate cards once Phase 1 is verified green.

**Tech Stack:** Rust (`yi-agent-subagent`, `yi-agent`, `yi-agent-supervisors`, `yi-agent-app-server`, `desktop/src-tauri`), TypeScript/React (`desktop/src`), Vitest, Cargo / `just ci`.

## Global Constraints

- Spec source of truth: `docs/superpowers/specs/2026-11-29-remove-managed-runtime-design.md`
- Never commit directly to `main`; work in a dedicated git worktree/branch.
- Do not delete Managed-mode modules in Phase 1 (Phases 2–4 handle deletion); only switch behavior and update tests whose assertions specifically tested that frontends default to `BringUpPolicy::Managed`.
- Preserve: `DelegationWarningNotice`, `SettingsRuntimeTab`, `yi-agent-kanban-runner` slot leases and merge gate, canonical `.yi-agent/runtime/` resolution across git linked worktrees.
- Do not add legacy guardian auto-kill or `~/.yi-agent/artifacts/` cleanup code.
- Before finishing: run `cargo fmt --all` and `just ci` in `yi-agent-rs/`, `npm test` in `desktop/`, and `cargo test` in `desktop/src-tauri/`.

---

### Task 1: Force `BringUpPolicy` & `is_managed_frontend_entry` to Embedded

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs:1618-1761`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:92-124`
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/bringup_policy.rs`
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs` (unit tests around line 930)
- Test: `yi-agent-rs/crates/yi-agent/src/main.rs` (unit tests around line 5235)

**Interfaces:**
- Produces: `BringUpPolicy::for_managed_frontend() -> BringUpPolicy::Embedded`, `bringup_choice_from(None, _) -> BringUpPolicy::Embedded`, `is_managed_frontend_entry(_) -> false`.
- Note: Keep `YI_AGENT_BRINGUP=managed` explicit override working in `bringup_choice_from` during Phase 1 so existing managed integration tests (`managed_production_integration.rs`, `frontend_runtime_lease.rs`) that explicitly set `YI_AGENT_BRINGUP=managed` continue to pass until Phase 4 removes them.

- [ ] **Step 1: Update unit test expectations for `BringUpPolicy` and `is_managed_frontend_entry`**

In `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs` (around lines 941-946 and 980), update the default-declaration table so `(true, None, BringUpPolicy::Embedded)` and `(true, Some("invalid"), BringUpPolicy::Embedded)` assert `Embedded` while `(false, Some("managed"), BringUpPolicy::Managed)` still honors an explicit env override.

In `yi-agent-rs/crates/yi-agent-subagent/tests/bringup_policy.rs`, update tests asserting `BringUpPolicy::for_managed_frontend() == BringUpPolicy::Managed` to assert `BringUpPolicy::Embedded`.

In `yi-agent-rs/crates/yi-agent/src/main.rs` (around line 5235), update `is_managed_frontend_entry` test cases so all entry points return `false`.

- [ ] **Step 2: Run targeted tests to confirm they fail before implementation**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent --test bringup_policy && cargo test -p yi-agent-subagent --lib bringup_choice_from
```
Expected: FAIL on assertions expecting `Embedded`.

- [ ] **Step 3: Change `for_managed_frontend` and `is_managed_frontend_entry`**

In `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs`:
```rust
    pub fn for_managed_frontend() -> Self {
        Self::Embedded
    }
```

In `yi-agent-rs/crates/yi-agent/src/main.rs`:
```rust
fn is_managed_frontend_entry(_command: Option<&Command>) -> bool {
    false
}
```

- [ ] **Step 4: Run targeted tests to verify pass**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent --test bringup_policy && cargo test -p yi-agent-subagent --lib bringup_choice_from && cargo test -p yi-agent --bin yi-agent is_managed_frontend
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/src/attach.rs yi-agent-rs/crates/yi-agent-subagent/tests/bringup_policy.rs yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "refactor(subagent): default all entry points to embedded bring-up"
```

---

### Task 2: Unblock Embedded `resident_watch` on Instances with Legacy Retirement Markers

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/watch.rs:55-150`
- Test: `yi-agent-rs/crates/yi-agent-supervisors/src/watch.rs` (unit tests around lines 200-330)

**Interfaces:**
- Consumes: `yi_agent_supervisors::watch::once_unattended_within(instance_home, resident_dir, embedded, budget, ensure)`.
- Produces: When `embedded == true`, `once_unattended_within` runs `ensure` regardless of any leftover managed `retirement` marker on disk (so machines upgrading from Managed mode without deleting `~/.yi-agent/` immediately resume embedded kanban/resident supervision).

- [ ] **Step 1: Add/update unit test in `yi-agent-supervisors/src/watch.rs`**

Add a test proving that even when a legacy `retirement` marker exists in `instance_home`, calling `once_unattended_within(..., embedded = true, ...)` still invokes `ensure` (while `embedded = false` still skips). Update any existing test that asserted `embedded = true` is blocked by `retirement::retire(...)`.

- [ ] **Step 2: Run the watch tests to confirm failure**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-supervisors --lib watch::tests
```
Expected: FAIL on the new embedded-with-retirement-marker test.

- [ ] **Step 3: Ignore legacy retirement marker when `embedded == true`**

In `yi-agent-rs/crates/yi-agent-supervisors/src/watch.rs`, update `once_unattended_within` so that `embedded == true` proceeds directly to reading resident registrations and calling `ensure`, without short-circuiting on `retirement::is_retired` / `retirement::is_frozen`. Keep `if !embedded { return ...; }` intact.

- [ ] **Step 4: Run watch tests to verify pass**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-supervisors --lib watch::tests
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-supervisors/src/watch.rs
git commit -m "fix(supervisors): allow embedded resident watch to ignore legacy retirement markers"
```

---

### Task 3: Disable Guardian Lease Acquisition & Lifecycle Polling in Desktop Frontend

**Files:**
- Modify: `desktop/src/hooks/useRuntimeLease.ts:78-160`
- Modify: `desktop/src/App.tsx:990-1048`
- Test: `desktop/src/hooks/useRuntimeLease.test.tsx`
- Test: `desktop/src/App.test.tsx` (runtime lease / version banner assertions)

**Interfaces:**
- Consumes: `App.tsx` calls `useRuntimeLease(...)` and `runtimeLease.prepareProject(project)`.
- Produces: `useRuntimeLease` returns a no-op feedback object (`issues: empty Map`, `retryProject: () => {}`, `prepareProject: async () => null`) without calling `invoke("runtime_acquire_project")` or `invoke("runtime_scope_for_project")`. `App.tsx` passes `null` for `runtimeControl` so `RuntimeVersionBanner` and `useRuntimeScopeKey` never poll the guardian.

- [ ] **Step 1: Update `useRuntimeLease.test.tsx` to verify zero Tauri guardian invokes**

Update `desktop/src/hooks/useRuntimeLease.test.tsx` to assert that mounting and switching projects in `useRuntimeLease` makes zero `invoke` calls (`runtime_acquire_project`, `runtime_release_project`, `runtime_scope_for_project`), returns an empty `issues` map, and `prepareProject` resolves to `null`.

- [ ] **Step 2: Run frontend hook test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/hooks/useRuntimeLease.test.tsx
```
Expected: FAIL because `useRuntimeLease` currently invokes `runtime_acquire_project`.

- [ ] **Step 3: Short-circuit `useRuntimeLease` and disable `runtimeControl` in `App.tsx`**

In `desktop/src/hooks/useRuntimeLease.ts`:
```ts
const EMPTY_ISSUES: ReadonlyMap<string, RuntimeStartupIssue> = new Map();

export function useRuntimeLease(_deps: LeaseDeps): RuntimeLeaseFeedback {
  const retryProject = useCallback((_project: string) => {}, []);
  const prepareProject = useCallback(async (_project: string): Promise<AcquireView | null> => null, []);
  return {
    issues: EMPTY_ISSUES,
    retryProject,
    prepareProject,
  };
}
```

In `desktop/src/App.tsx` (around line 1028), set `const runtimeControl = null;` so `useRuntimeScopeKey` and `RuntimeVersionBanner` stay inactive and make zero `runtime_*` shell calls. Also check `prepareRuntimeProject` call sites in `App.tsx` to ensure `null` continues directly to `thread/start` (already the documented fallback for remote/embedded clients — verify no gate blocks on `null`).

- [ ] **Step 4: Run desktop unit tests and fix any stale managed-only assertions in `App.test.tsx`**

Run:
```bash
cd desktop && npm test
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useRuntimeLease.ts desktop/src/hooks/useRuntimeLease.test.tsx desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "refactor(desktop): disable guardian lease acquisition and lifecycle polling"
```

---

### Task 4: Stop Tauri Shell from Enabling Managed Management Channel on Sidecar

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs:1257-1308`
- Test: `desktop/src-tauri/src/bridge.rs` (unit tests for sidecar spawn/env)

**Interfaces:**
- Consumes: `bridge::spawn` launches `yi-agent app-server --listen stdio://`.
- Produces: Sidecar is spawned **without** `YI_AGENT_MANAGEMENT=1` and without sending a `_shell/bootstrap` frame, so `yi-agent-app-server` starts directly in plain embedded stdio mode with zero `ManagedAuthority` slot.

- [ ] **Step 1: Check `bridge.rs` and `yi-agent-app-server` bootstrap tests**

Inspect `desktop/src-tauri/src/bridge.rs` around lines 1255-1308 and its unit tests (`cargo test` in `desktop/src-tauri`) to identify any test asserting `MANAGEMENT_ENV` is injected.

- [ ] **Step 2: Remove `MANAGEMENT_ENV` injection and bootstrap frame write in `bridge::spawn`**

In `desktop/src-tauri/src/bridge.rs`, remove:
- `cmd = cmd.env(crate::runtime_management::MANAGEMENT_ENV, "1");`
- the `ManagementSession` creation, `bootstrap_frame()` write to `child`, and `set_management_session(...)` call in `spawn`.

- [ ] **Step 3: Run Tauri Rust tests and frontend build**

Run:
```bash
cd desktop/src-tauri && cargo test && cd .. && npm run build
```
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add desktop/src-tauri/src/bridge.rs
git commit -m "refactor(desktop): launch app-server sidecar in embedded mode without managed bootstrap"
```

---

### Task 5: Update Managed Integration Tests & Run Full CI Gate

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/tests/managed_production_integration.rs` (only tests that expect default CLI/TUI without `YI_AGENT_BRINGUP=managed` to spawn a guardian)
- Modify: `yi-agent-rs/crates/yi-agent/tests/frontend_runtime_lease.rs` (same)
- Modify: `docs/project-management/` (record Phase 1 cutover status if applicable)

**Interfaces:**
- Verifies: Every crate in `yi-agent-rs/` and `desktop/` compiles and passes all CI gates cleanly after the cutover.

- [ ] **Step 1: Run affected integration tests to find any default-managed expectations**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent --test managed_production_integration --test frontend_runtime_lease
```
For tests that specifically assert the *old* default behavior (e.g. `the_headless_entry_point_is_a_managed_frontend`, `the_tui_entry_point_is_a_managed_frontend`), either pass `YI_AGENT_BRINGUP=managed` explicitly if testing the managed path until Phase 4, or update them to assert the new embedded default.

- [ ] **Step 2: Format and run full CI gate**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: All 24 CI gates green.

- [ ] **Step 3: Run desktop test suite**

Run:
```bash
cd desktop && npm test
```
Expected: All tests green.

- [ ] **Step 4: Commit**

```bash
git add -A
git commit -m "test: align integration tests with embedded-only bring-up default"
```
