# Kanban Delegation Banner Isolation & Self-Heal Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Isolate per-conversation notices from the project Kanban view, localize delegation failure warnings with collapsible diagnostics, and make backend delegation recover across turns from both transient authority refusals (D1) and degraded startup without a root (D2).

**Architecture:** The work splits into four clean, independently testable tasks: (1) frontend notice localization & collapsible detail component, (2) frontend App layout scoping so Kanban never inherits background conversation banners, (3) `yi-agent-subagent` authority refusal unsticking (D1), and (4) `yi-agent-app-server` per-turn root reattachment for degraded threads (D2). No wire protocol changes are needed; existing `thread/delegationStatus/updated` frames carry `{ code, reason }`.

**Tech Stack:** TypeScript / React / Vitest (`desktop/`), Rust / Tokio / `yi-agent-subagent` / `yi-agent-app-server` (`yi-agent-rs/`).

## Global Constraints

- Spec source: `docs/superpowers/specs/2026-11-28-kanban-delegation-banner-and-self-heal-design.md`.
- Do NOT modify `thread/delegationStatus/updated` wire schema (`{ thread_id, turn_id, ready, failure?: { code, reason } }`).
- Do NOT modify `kanban/board` RPC or kanban runner IPC.
- Security invariant: a refused authority MUST NEVER silently fall back to embedded resume secret.
- `--naked` / bare test drivers MUST NOT attempt reattachment or install delegation tools.
- `thread/start` and `thread/resume` remain non-fatal on attach failure; kanban merge `driver_resume` with non-empty `extra_session_env` keeps its strict failure semantics.
- Never commit directly on `main`; use a git worktree and branch (e.g. `fix/kanban-delegation-banner-and-self-heal`).
- Before final merge: `cd desktop && npm test && npm run build`, and `cd yi-agent-rs && cargo fmt --all && just ci` must all pass.
- Update `docs/project-management/` module docs and `docs/project-management/README.md` counts in the same branch/PR when completing the implementation.

---

### Task 1: Structured & Localized Delegation Warnings (`desktop/`)

**Files:**
- Modify: `desktop/src/lib/delegationStatus.ts`
- Modify: `desktop/src/lib/delegationStatus.test.ts`
- Modify: `desktop/src/lib/threadStore.ts`
- Modify: `desktop/src/lib/threadStore.test.ts`
- Modify: `desktop/src/components/DelegationWarningNotice.tsx`
- Create: `desktop/src/components/DelegationWarningNotice.test.tsx`

**Interfaces:**
- Produces:
  - `export interface DelegationWarning { code: string; message: string; detail: string }` in `desktop/src/lib/delegationStatus.ts`
  - `export function describeDelegationFailure(failure: DelegationFailurePayload): DelegationWarning`
  - `export function delegationWarningFor(ready: boolean, failure: DelegationFailurePayload | null | undefined): DelegationWarning | null`
  - `ThreadView.delegationWarning?: DelegationWarning | null` in `desktop/src/lib/threadStore.ts`
  - `DelegationWarningNoticeProps { warning: DelegationWarning | null }` in `desktop/src/components/DelegationWarningNotice.tsx`

- [ ] **Step 1: Update `desktop/src/lib/delegationStatus.test.ts` and `desktop/src/lib/threadStore.test.ts` for structured Chinese warnings**

Replace `desktop/src/lib/delegationStatus.test.ts` with:

```ts
import { describe, expect, it } from "vitest";
import { delegationWarningFor, describeDelegationFailure } from "./delegationStatus";

describe("describeDelegationFailure", () => {
  it("maps known failure codes to concise Chinese copy while preserving raw detail", () => {
    expect(
      describeDelegationFailure({ code: "unavailable", reason: "this conversation has no delegation root" }),
    ).toEqual({
      code: "unavailable",
      message: "当前会话暂无法委派子 agent",
      detail: "unavailable: this conversation has no delegation root",
    });

    expect(
      describeDelegationFailure({ code: "authority_denied", reason: "refused by guardian" }),
    ).toEqual({
      code: "authority_denied",
      message: "运行环境拒绝了当前会话的委派权限",
      detail: "authority_denied: refused by guardian",
    });

    expect(
      describeDelegationFailure({ code: "session_identity_required", reason: "missing secret" }),
    ).toEqual({
      code: "session_identity_required",
      message: "运行环境拒绝了当前会话的委派权限",
      detail: "session_identity_required: missing secret",
    });

    for (const code of ["session_closed", "admission_closed"]) {
      expect(describeDelegationFailure({ code, reason: "closed" })).toEqual({
        code,
        message: "当前会话已关闭，无法委派子 agent",
        detail: `${code}: closed`,
      });
    }

    for (const code of ["owner_conflict", "stale_generation", "stale_binding", "stale_turn"]) {
      expect(describeDelegationFailure({ code, reason: "stale" })).toEqual({
        code,
        message: "当前会话的委派连接已失效，将在下一回合重试",
        detail: `${code}: stale`,
      });
    }

    for (const code of ["stop_unproven", "protocol_mismatch", "corrupt_attachment", "unknown_future_code"]) {
      expect(describeDelegationFailure({ code, reason: "raw daemon text" })).toEqual({
        code,
        message: "子 agent 委派状态异常",
        detail: `${code}: raw daemon text`,
      });
    }
  });

  it("falls back to bare code when reason is blank", () => {
    expect(describeDelegationFailure({ code: "unavailable", reason: "   " })).toEqual({
      code: "unavailable",
      message: "当前会话暂无法委派子 agent",
      detail: "unavailable",
    });
  });
});

describe("delegationWarningFor", () => {
  it("returns null when ready or without failure payload", () => {
    expect(delegationWarningFor(true, undefined)).toBeNull();
    expect(delegationWarningFor(false, null)).toBeNull();
  });

  it("returns structured warning when not ready with a failure", () => {
    expect(
      delegationWarningFor(false, { code: "session_closed", reason: "session is closed" }),
    ).toEqual({
      code: "session_closed",
      message: "当前会话已关闭，无法委派子 agent",
      detail: "session_closed: session is closed",
    });
  });
});
```

In `desktop/src/lib/threadStore.test.ts` (around lines 434-467), update the two expectations from bare strings to structured objects:
- `expect(s.view("t1").delegationWarning).toEqual({ code: "session_closed", message: "当前会话已关闭，无法委派子 agent", detail: "session_closed: session closed" });`
- `expect(s.view("t1").delegationWarning).toEqual({ code: "unavailable", message: "当前会话暂无法委派子 agent", detail: "unavailable: daemon offline" });`

- [ ] **Step 2: Create `desktop/src/components/DelegationWarningNotice.test.tsx`**

```tsx
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { DelegationWarningNotice } from "./DelegationWarningNotice";

afterEach(cleanup);

describe("DelegationWarningNotice", () => {
  it("renders nothing when warning is null", () => {
    const { container } = render(<DelegationWarningNotice warning={null} />);
    expect(container.firstChild).toBeNull();
  });

  it("shows concise Chinese message by default and toggles raw diagnostics", () => {
    const warning = {
      code: "unavailable",
      message: "当前会话暂无法委派子 agent",
      detail: "unavailable: this conversation has no delegation root",
    };
    render(<DelegationWarningNotice warning={warning} />);

    const status = screen.getByRole("status");
    expect(status.getAttribute("title")).toBe(warning.detail);
    expect(screen.getByText(warning.message)).toBeTruthy();
    expect(screen.queryByText(warning.detail)).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "详情" }));
    expect(screen.getByText(warning.detail)).toBeTruthy();
    expect(screen.getByRole("button", { name: "收起" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "收起" }));
    expect(screen.queryByText(warning.detail)).toBeNull();
  });

  it("collapses detail when warning changes", () => {
    const first = {
      code: "unavailable",
      message: "当前会话暂无法委派子 agent",
      detail: "unavailable: first error",
    };
    const second = {
      code: "authority_denied",
      message: "运行环境拒绝了当前会话的委派权限",
      detail: "authority_denied: second error",
    };
    const { rerender } = render(<DelegationWarningNotice warning={first} />);
    fireEvent.click(screen.getByRole("button", { name: "详情" }));
    expect(screen.getByText(first.detail)).toBeTruthy();

    rerender(<DelegationWarningNotice warning={second} />);
    expect(screen.getByText(second.message)).toBeTruthy();
    expect(screen.queryByText(second.detail)).toBeNull();
  });
});
```

- [ ] **Step 3: Run frontend tests to verify they fail**

Run: `cd desktop && npx vitest run src/lib/delegationStatus.test.ts src/lib/threadStore.test.ts src/components/DelegationWarningNotice.test.tsx`
Expected: FAIL (type/assertion mismatches on `DelegationWarning`).

- [ ] **Step 4: Implement `delegationStatus.ts`, `threadStore.ts`, and `DelegationWarningNotice.tsx`**

Update `desktop/src/lib/delegationStatus.ts`:

```ts
/**
 * `thread/delegationStatus/updated` 的用户可读文案。
 * 按稳定 `code` 映射简短中文提示，保留原始 `code + reason` 供悬停与展开排查。
 */

export interface DelegationFailurePayload {
  code: string;
  reason: string;
}

export interface DelegationWarning {
  code: string;
  message: string;
  detail: string;
}

function messageForCode(code: string): string {
  switch (code) {
    case "unavailable":
      return "当前会话暂无法委派子 agent";
    case "authority_denied":
    case "session_identity_required":
      return "运行环境拒绝了当前会话的委派权限";
    case "session_closed":
    case "admission_closed":
      return "当前会话已关闭，无法委派子 agent";
    case "owner_conflict":
    case "stale_generation":
    case "stale_binding":
    case "stale_turn":
      return "当前会话的委派连接已失效，将在下一回合重试";
    default:
      return "子 agent 委派状态异常";
  }
}

export function describeDelegationFailure(failure: DelegationFailurePayload): DelegationWarning {
  const trimmed = failure.reason.trim();
  return {
    code: failure.code,
    message: messageForCode(failure.code),
    detail: trimmed ? `${failure.code}: ${trimmed}` : failure.code,
  };
}

export function delegationWarningFor(
  ready: boolean,
  failure: DelegationFailurePayload | null | undefined,
): DelegationWarning | null {
  if (ready || !failure) return null;
  return describeDelegationFailure(failure);
}
```

Update `desktop/src/lib/threadStore.ts`:
- Import `type { DelegationWarning }` alongside `delegationWarningFor` from `./delegationStatus`.
- Change `delegationWarning?: string | null;` (line 89) to `delegationWarning?: DelegationWarning | null;`.

Update `desktop/src/components/DelegationWarningNotice.tsx`:

```tsx
import { useEffect, useState } from "react";
import type { DelegationWarning } from "../lib/delegationStatus";

export interface DelegationWarningNoticeProps {
  /** 结构化委派警告；`null` 时不渲染。 */
  warning: DelegationWarning | null;
}

/** 委派不可用时的会话级横幅：主文案简短中文，原始诊断默认折叠。 */
export function DelegationWarningNotice({ warning }: DelegationWarningNoticeProps) {
  const [expanded, setExpanded] = useState(false);
  const warningKey = warning ? `${warning.code}\0${warning.detail}` : "";

  useEffect(() => {
    setExpanded(false);
  }, [warningKey]);

  if (!warning) return null;

  return (
    <div className="runtime-startup-notice" role="status" title={warning.detail}>
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <span className="runtime-startup-notice__text">{warning.message}</span>
        {expanded && warning.detail && (
          <code className="break-all font-mono text-[11px] opacity-80">{warning.detail}</code>
        )}
      </div>
      {warning.detail && (
        <button
          type="button"
          className="runtime-startup-notice__retry"
          aria-expanded={expanded}
          onClick={() => setExpanded((prev) => !prev)}
        >
          {expanded ? "收起" : "详情"}
        </button>
      )}
    </div>
  );
}
```

- [ ] **Step 5: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/delegationStatus.test.ts src/lib/threadStore.test.ts src/components/DelegationWarningNotice.test.tsx`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/delegationStatus.ts desktop/src/lib/delegationStatus.test.ts desktop/src/lib/threadStore.ts desktop/src/lib/threadStore.test.ts desktop/src/components/DelegationWarningNotice.tsx desktop/src/components/DelegationWarningNotice.test.tsx
git commit -m "feat(desktop): localize delegation warnings with collapsible diagnostics"
```

---

### Task 2: Isolate Per-Conversation Notices from Project Kanban View (`desktop/src/App.tsx`)

**Files:**
- Modify: `desktop/src/App.tsx:4550-4595`
- Test: `desktop/src/App.test.tsx` (in `describe("App 项目看板入口", ...)`)

**Interfaces:**
- Consumes: `DelegationWarningNotice` (`warning: DelegationWarning | null`), `RuntimeActivationNotice`, `RuntimeStartupNotice`
- Produces: Kanban branch hides `DelegationWarningNotice` and `RuntimeActivationNotice`, and scopes `RuntimeStartupNotice.project` to `kanbanProject !== null ? blockedStartupProject : (blockedStartupProject ?? leaseActiveProject)`.

- [ ] **Step 1: Write failing regression tests in `desktop/src/App.test.tsx`**

Append inside `describe("App 项目看板入口", ...)` in `desktop/src/App.test.tsx`:

```tsx
  it("打开项目看板时隐藏后台会话的委派警告与激活失败提示，切回会话后恢复", async () => {
    state.kanbanFlagEnabled = true;
    state.groupWorkspaces = ["/proj"];
    state.threads = [
      {
        thread_id: "t-degraded",
        cwd: "/proj",
        model: "m",
        title: "降级会话",
        created_at: 1,
        updated_at: 2,
        status: "idle",
      },
    ];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: { columns: [] },
    });

    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
    );

    // 选中会话并注入委派降级通知。
    fireEvent.click(screen.getByText("降级会话"));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    act(() => {
      clients[0].emit({
        method: "thread/delegationStatus/updated",
        params: {
          thread_id: "t-degraded",
          turn_id: "",
          ready: false,
          failure: {
            code: "unavailable",
            reason: "this conversation has no delegation root",
          },
        },
      });
    });

    await waitFor(() =>
      expect(screen.getByText("当前会话暂无法委派子 agent")).toBeTruthy(),
    );

    // 切到项目看板：会话级委派警告不应渲染。
    fireEvent.click(document.querySelector<HTMLElement>('[data-kanban-row="/proj"]')!);
    await waitFor(() =>
      expect(screen.queryByText("当前会话暂无法委派子 agent")).toBeNull(),
    );

    // 切回该会话：委派警告恢复可见。
    fireEvent.click(screen.getByText("降级会话"));
    await waitFor(() =>
      expect(screen.getByText("当前会话暂无法委派子 agent")).toBeTruthy(),
    );
  });
```

- [ ] **Step 2: Run the new test to verify it fails**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "打开项目看板时隐藏后台会话的委派警告"`
Expected: FAIL — `当前会话暂无法委派子 agent` is still in DOM on the Kanban screen.

- [ ] **Step 3: Move session-scoped notices into the conversation branch in `desktop/src/App.tsx`**

In `desktop/src/App.tsx` around lines 4555-4586:
1. Move `<RuntimeActivationNotice ... />` and `<DelegationWarningNotice warning={current?.delegationWarning ?? null} />` **inside** the conversation branch (just before `</>` at line 4556).
2. Keep `<RuntimeStartupNotice ... />` outside the ternary (so `blockedStartupProject` still surfaces if creating a thread fails while on Kanban), and change its `project` prop from:
   ```tsx
   project={blockedStartupProject ?? leaseActiveProject}
   ```
   to:
   ```tsx
   project={kanbanProject !== null ? blockedStartupProject : (blockedStartupProject ?? leaseActiveProject)}
   ```
3. Leave `<RuntimeVersionBanner />`, `<ApprovalBanner />`, and `<StatusBar />` untouched outside the ternary.

- [ ] **Step 4: Run `App.test.tsx` and full frontend test + build**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "项目看板"`
Expected: PASS.

Run: `cd desktop && npm test && npm run build`
Expected: PASS, 0 TypeScript/Vite errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "fix(desktop): isolate conversation notices from project kanban view"
```

---

### Task 3: Backend D1 — Unstick Authority Refusal in `yi-agent-subagent` & `turn_driver`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/foreground.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:409-434`
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs` (unit tests)
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`

**Interfaces:**
- Produces:
  - `ThreadDelegation::needs_authority_resolution(&self) -> bool` in `yi-agent-subagent/src/delegation.rs`
  - Updated `ThreadDelegation::set_authority(&mut self, authority: ForegroundAuthority)` that allows overwriting `None` or `Refused(_)`, clears `self.refused` on `Managed(_)` / `Embedded`, and stays idempotent once `Managed(_)` or `Embedded` is recorded.
  - `ForegroundDispatch::authority(...)` no longer permanently caches `Refused` in `self.refused`.

- [ ] **Step 1: Write failing unit tests in `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`**

Add tests inside `#[cfg(test)] mod tests` in `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`:

```rust
#[test]
fn refused_authority_can_recover_when_guardian_later_allows() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = make_dummy_thread_root(dir.path());
    let mut driver = ThreadDelegation::for_thread(root, &dir.path().join(".session-identities"));

    assert!(driver.needs_authority_resolution());
    driver.set_authority(ForegroundAuthority::Refused("startup race".into()));
    assert!(
        driver.needs_authority_resolution(),
        "a refusal must allow re-asking on the next turn"
    );

    // While refused, prepare_turn must report AuthorityDenied and never fall back to embedded.
    match driver.prepare_turn("turn-refused") {
        PreparedTurn::NotReady(DelegationFailure::Refused(failure)) => {
            assert_eq!(
                failure.code,
                yi_agent_lifecycle::session_delegation::SessionFailureCode::AuthorityDenied
            );
        }
        other => panic!("expected AuthorityDenied while refused, got {other:?}"),
    }

    // Once resolved to Embedded (or Managed), the refusal clears and locks idempotently.
    driver.set_authority(ForegroundAuthority::Embedded);
    assert!(
        !driver.needs_authority_resolution(),
        "an accepted authority is locked for this driver"
    );

    // Subsequent refusal must not overwrite an already-accepted authority.
    driver.set_authority(ForegroundAuthority::Refused("late refusal".into()));
    assert!(!driver.needs_authority_resolution());
    assert_eq!(driver.authority(), Some(&ForegroundAuthority::Embedded));
}
```

(Check existing helper in `delegation.rs` tests to construct a `ThreadRoot` or use `RuntimeBinding::new` + `ThreadRoot::new` with a dummy path, since `set_authority` / `needs_authority_resolution` / refused `prepare_turn` do not touch IPC.)

- [ ] **Step 2: Run the unit test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-subagent --lib refused_authority_can_recover`
Expected: FAIL (`no method named needs_authority_resolution`).

- [ ] **Step 3: Implement D1 changes in `foreground.rs`, `delegation.rs`, and `turn_driver.rs`**

1. In `yi-agent-rs/crates/yi-agent-subagent/src/foreground.rs`:
   - Remove the `refused: std::sync::Mutex<std::collections::HashMap<String, String>>` field from `ForegroundDispatch` (and its initialization in `from_lease`).
   - In `ForegroundDispatch::authority`, delete the early-return lookup on `self.refused` and delete the `self.refused.lock()...insert(...)` write in the `ForegroundAuthority::Refused(reason)` arm — simply return `Ok(crate::thread_root::ForegroundAuthority::Refused(reason))`. Keep `self.authorized` caching intact.
   - Check if any other method in `foreground.rs` references `self.refused` and remove those references cleanly.

2. In `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`:
   - Add `needs_authority_resolution(&self) -> bool`:
     ```rust
     /// Whether the caller should (re-)ask the authority source before preparing a turn.
     ///
     /// Returns `true` before any authority is recorded, or when the previous attempt was
     /// refused (e.g. a startup lease race). Once an accepted authority (`Managed` or
     /// `Embedded`) is recorded, this returns `false` for the life of the driver.
     pub fn needs_authority_resolution(&self) -> bool {
         matches!(
             self.authority,
             None | Some(ForegroundAuthority::Refused(_))
         )
     }
     ```
   - Update `set_authority`:
     ```rust
     pub fn set_authority(&mut self, authority: ForegroundAuthority) {
         if !self.needs_authority_resolution() {
             return;
         }
         match &authority {
             ForegroundAuthority::Managed(authorization) => {
                 self.managed_run_id = Some(authorization.client_run_id.clone());
                 self.refused = None;
             }
             ForegroundAuthority::Refused(reason) => {
                 self.refused = Some(reason.clone());
             }
             ForegroundAuthority::Embedded => {
                 self.refused = None;
             }
         }
         self.authority = Some(authority);
     }
     ```

3. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` (line 410):
   - Change `Some(driver) if driver.authority().is_none() => {` to `Some(driver) if driver.needs_authority_resolution() => {`.

- [ ] **Step 4: Run `yi-agent-subagent` tests (including `attach_delegation.rs`)**

Run: `cd yi-agent-rs && cargo test -p yi-agent-subagent --lib refused_authority_can_recover && cargo test -p yi-agent-subagent --test attach_delegation session_spawn_always_available_refused`
Expected: PASS (note: existing `attach_delegation` test verifies `confirm_previous_close` does not clear refusal, which still holds because only a new `set_authority(Managed|Embedded)` clears it).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/src/foreground.rs yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs
git commit -m "fix(subagent): allow re-resolving delegation authority after refusal"
```

---

### Task 4: Backend D2 — Per-Turn Root Reattachment for Degraded Threads (`yi-agent-app-server`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
- Modify: call sites of `run_thread_driver` in tests (`server/tests/transport.rs`, `server/tests/turn.rs`, `server/tests/model_settings.rs` — pass `None` for `reattacher`)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` (or `thread_lifecycle.rs`)

**Interfaces:**
- Produces:
  - `pub(crate) struct DelegationReattacher` with `pub(crate) fn try_attach_root(&self) -> Result<Arc<ThreadRoot>, String>` in `server/thread_index.rs`
  - Shared helper `fn attach_thread_root(...) -> Result<Arc<ThreadRoot>, String>` used by both `attach_delegation` and `DelegationReattacher::try_attach_root`
  - `reattacher: Option<crate::server::thread_index::DelegationReattacher>` parameter on `run_thread_driver`

- [ ] **Step 1: Write failing integration tests for degraded-start reattachment**

Add two tests in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs` (alongside existing `thread_start_succeeds_and_emits_delegation_warning`):

1. `degraded_thread_reattaches_delegation_root_on_next_turn_when_runtime_recovers`:
   - Start a thread with a `ManagedSlot` whose authority initially causes attach to fail (or a `BringUpChoice` / unavailable runtime that initially fails attach), asserting `thread/start` succeeds and emits `thread/delegationStatus/updated` with `ready: false`.
   - Fix the `ManagedSlot` / runtime availability so subsequent attach succeeds.
   - Run a turn on that same thread.
   - Assert the turn emits `thread/delegationStatus/updated` with `ready: true, failure: None`, `thread_roots` now contains the thread's root, and `spawn_agent` is present in the turn's tool registry.

2. `degraded_thread_reports_real_reattach_cause_when_runtime_still_unavailable`:
   - Start a thread in degraded mode, keep runtime unavailable, run a turn.
   - Assert the turn still completes and emits `thread/delegationStatus/updated` with `ready: false` whose `failure.reason` contains the real attach error (`subagent runtime unavailable:` or `subagent root could not attach:`), NOT the generic `"this conversation has no delegation root"`.

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib degraded_thread_`
Expected: FAIL (compile error or assertion failure because `DelegationReattacher` does not exist yet).

- [ ] **Step 3: Extract shared root-attach helper and define `DelegationReattacher` in `server/thread_index.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`:

1. Extract lines 161-237 of `attach_delegation` into a private helper:
   ```rust
   #[allow(clippy::too_many_arguments)]
   fn attach_thread_root(
       runtimes: &ProjectRuntimes,
       runtime_dir: &Path,
       managed: Option<&Arc<crate::server::ManagedAuthority>>,
       models_path: &Path,
       bringup: &yi_agent_subagent::binding::BringUpChoice,
       thread_cfg: &RuntimeConfig,
       cwd: &str,
       thread_id: &str,
       extra_roots: &[PathBuf],
       live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
   ) -> Result<Arc<ThreadRoot>, String>
   ```
   which runs `attach_cwd_runtime_with`, constructs `ThreadRoot::managed` or `ThreadRoot::new`, calls `root.attach()`, and returns `Ok(Arc::new(root))` or `Err("subagent runtime unavailable: ...")` / `Err("subagent root could not attach: ...")`.

2. Define `DelegationReattacher`:
   ```rust
   #[derive(Clone)]
   pub(crate) struct DelegationReattacher {
       pub(crate) runtimes: ProjectRuntimes,
       pub(crate) thread_roots: ThreadRoots,
       pub(crate) managed: crate::server::ManagedSlot,
       pub(crate) models_path: PathBuf,
       pub(crate) bringup: yi_agent_subagent::binding::BringUpChoice,
       pub(crate) thread_cfg: RuntimeConfig,
       pub(crate) runtime_dir: PathBuf,
       pub(crate) cwd: String,
       pub(crate) thread_id: String,
       pub(crate) extra_roots: Vec<PathBuf>,
       pub(crate) live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
   }

   impl DelegationReattacher {
       pub(crate) fn try_attach_root(&self) -> Result<Arc<ThreadRoot>, String> {
           let managed = crate::server::managed_snapshot(&self.managed);
           let root = attach_thread_root(
               &self.runtimes,
               &self.runtime_dir,
               managed.as_ref(),
               &self.models_path,
               &self.bringup,
               &self.thread_cfg,
               &self.cwd,
               &self.thread_id,
               &self.extra_roots,
               self.live_settings.as_ref(),
           )?;
           self.thread_roots
               .lock()
               .unwrap_or_else(|poisoned| poisoned.into_inner())
               .insert(self.thread_id.clone(), Arc::clone(&root));
           Ok(root)
       }
   }
   ```

- [ ] **Step 4: Wire `reattacher` into `run_thread_driver` and its callers**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`:
   - Add parameter `reattacher: Option<crate::server::thread_index::DelegationReattacher>` to `run_thread_driver`.
   - Before `if !activation_attempted && let Some(binding) = activate` (around line 290):
     ```rust
     let mut reattach_error: Option<String> = None;
     let mut activate = activate;
     if foreground_root.is_none()
         && activate.is_none()
         && let Some(reattacher) = reattacher.as_ref()
     {
         let reattacher = reattacher.clone();
         match tokio::task::spawn_blocking(move || reattacher.try_attach_root()).await {
             Ok(Ok(root)) => {
                 tracing::info!(%thread_id, "reattached delegation root for degraded thread");
                 activate = Some(root);
             }
             Ok(Err(cause)) => {
                 tracing::warn!(%thread_id, %cause, "delegation root reattach failed; will retry on next turn");
                 reattach_error = Some(cause);
             }
             Err(error) => {
                 let cause = format!("delegation root reattach task failed: {error}");
                 tracing::warn!(%thread_id, %cause);
                 reattach_error = Some(cause);
             }
         }
     }
     ```
   - In the `delegation_guard` fallback (lines 440-446), use `reattach_error.unwrap_or_else(|| "this conversation has no delegation root".to_string())`.

2. Pass `Some(DelegationReattacher { ... })` from:
   - `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
   - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
   - `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
   (Build `thread_cfg` with the thread's `cwd` and `sandbox_baseline`, matching `attach_delegation`.)

3. Pass `None` in direct unit-test `run_thread_driver(...)` call sites (`transport.rs`, `turn.rs`, `model_settings.rs`) so `--naked` / bare test drivers keep exact existing behavior.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib degraded_thread_`
Expected: PASS.

Run: `cd yi-agent-rs && just test-crate yi-agent-subagent && just test-crate yi-agent-app-server`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "fix(app-server): reattach delegation root on later turns for degraded threads"
```

---

### Task 5: Project Management Docs & Final Verification

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/subagent-runtime.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: Update project-management tracking**

Add verifiable completion entries with file:line and test names in:
- `docs/project-management/desktop.md` (Kanban notice isolation + localized delegation warning with collapsible diagnostics)
- `docs/project-management/subagent-runtime.md` (D1 authority refusal recovery + D2 degraded thread per-turn root reattachment)
- Sync counts in `docs/project-management/README.md` if new checklist rows were added.

- [ ] **Step 2: Run full verification gates**

Run:
```bash
cd desktop && npm test && npm run build
cd ../yi-agent-rs && cargo fmt --all && just ci
```
Expected: All frontend tests/build pass and all 23 `just ci` gates pass.

- [ ] **Step 3: Commit docs update**

```bash
git add docs/project-management/
git commit -m "docs(pm): record kanban delegation banner isolation and self-heal"
```
