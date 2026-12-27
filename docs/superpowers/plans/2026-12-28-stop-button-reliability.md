# Stop Button Reliability Fixes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix all 8 P1/P2 root causes behind unresponsive or stuck Stop buttons across desktop/mobile frontend, side conversations, and `yi-agent-app-server` / `yi-agent-runtime`.

**Architecture:** Align frontend `turnActive` state with server `status` and guard against stale `turn/completed`; add explicit `stopping` UI feedback, connection checks, and 10s request timeouts for both main and side `stop()` paths; extend `side/turnInterrupt` with `alreadyIdle` self-healing; keep Stop visible on mobile when attachments are staged; handle `interrupt_tx.try_send` errors and make `mcp.reload` cancellable in `turn_driver`.

**Tech Stack:** TypeScript, React, Vitest (`desktop/`), Rust, Tokio (`yi-agent-rs/crates/yi-agent-runtime`, `yi-agent-app-server`).

## Global Constraints

- Implement in an isolated git worktree; never commit directly to `main`.
- Conventional commits (subject line <= 72 chars), no `Co-Authored-By` trailer.
- Keep `desktop/src/lib/i18n/messages/zh/shell.ts` and `en/shell.ts` keys strictly identical.
- Preserve wire backwards compatibility: `turn/interrupt` returns `{ "alreadyIdle": bool }`; `side/turnInterrupt` returns `{ "ok": true, "alreadyIdle": bool }`.
- Frontend verification: `cd desktop && npm run typecheck && npm test`.
- Rust verification (in `yi-agent-rs/`): `cargo fmt --all` and `just ci-fast` before each task commit; `just ci` before and after merging to `main`.

---

### Task 1: Align `Session.turnActive` with `ThreadStore` status and protect against stale `turn/completed` (P1-1, P2-7)

**Files:**
- Modify: `desktop/src/lib/session.ts:456-472, 1220-1237`
- Modify: `desktop/src/lib/threadStore.ts:444-455, 524-543, 758-762`
- Test: `desktop/src/lib/session.test.ts`
- Test: `desktop/src/lib/threadStore.test.ts`

**Interfaces:**
- Produces on `Session`: `syncTurnActiveFromStatus(status: ThreadStatus): void`
- Consumes in `ThreadStore`: `v.session.syncTurnActiveFromStatus(status)` inside `seed()`, `applyNotification("thread/status/updated")`, and `setStatus()`.

- [ ] **Step 1: Write failing tests in `desktop/src/lib/session.test.ts` and `desktop/src/lib/threadStore.test.ts`**

Add to `desktop/src/lib/session.test.ts`:
```ts
it("ignores stale turn/completed for an older turn when a newer turn is active", () => {
  const s = new Session();
  s.apply({
    method: "turn/started",
    params: { thread_id: "t1", turn_id: "turn-2", started_at: 2000 },
  });
  s.apply({
    method: "turn/completed",
    params: {
      thread_id: "t1",
      turn_id: "turn-1",
      status: "completed",
      completed_at: 1500,
    },
  });
  expect(s.turnActive).toBe(true);
  expect(s.activeTurnId).toBe("turn-2");
});

it("syncTurnActiveFromStatus activates turnActive for running/awaiting_approval and clears for idle", () => {
  const s = new Session();
  s.syncTurnActiveFromStatus("running");
  expect(s.turnActive).toBe(true);
  s.syncTurnActiveFromStatus("idle");
  expect(s.turnActive).toBe(false);
  s.syncTurnActiveFromStatus("awaiting_approval");
  expect(s.turnActive).toBe(true);
});
```

Add to `desktop/src/lib/threadStore.test.ts`:
```ts
it("syncs session.turnActive when seeding threads after reconnect", () => {
  const store = new ThreadStore();
  store.seed([
    { thread_id: "t-run", cwd: "/tmp", model: "m", status: "running" },
    { thread_id: "t-idle", cwd: "/tmp", model: "m", status: "idle" },
  ]);
  expect(store.getView("t-run")?.session.turnActive).toBe(true);
  expect(store.getView("t-idle")?.session.turnActive).toBe(false);

  // Re-seed idle after forgetPushStatuses clears stale turnActive.
  store.forgetPushStatuses();
  store.seed([{ thread_id: "t-run", cwd: "/tmp", model: "m", status: "idle" }]);
  expect(store.getView("t-run")?.session.turnActive).toBe(false);
});

it("activates session.turnActive on thread/status/updated running", () => {
  const store = new ThreadStore();
  store.seed([{ thread_id: "t1", cwd: "/tmp", model: "m", status: "idle" }]);
  store.applyNotification({
    method: "thread/status/updated",
    params: { thread_id: "t1", status: "running" },
  });
  expect(store.getView("t1")?.session.turnActive).toBe(true);
});
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/lib/session.test.ts src/lib/threadStore.test.ts`
Expected: FAIL (missing `syncTurnActiveFromStatus`, stale `turn/completed` flips `turnActive` to `false`, `seed()` leaves `turnActive` false).

- [ ] **Step 3: Implement `syncTurnActiveFromStatus` and stale `turn/completed` guard in `desktop/src/lib/session.ts`**

In `desktop/src/lib/session.ts` right after `clearTurn()`:
```ts
  syncTurnActiveFromStatus(status: "idle" | "running" | "awaiting_approval"): void {
    if (status === "idle") {
      if (this.turnActive || this.activeTurnId !== null || this.retrying !== null) {
        this.clearTurn();
      }
      return;
    }
    if (!this.turnActive) {
      this.turnActive = true;
    }
  }
```

In `desktop/src/lib/session.ts` `case "turn/completed":`:
```ts
      case "turn/completed": {
        this.settleTurnTiming(
          notification.params.turn_id,
          notification.params.started_at,
          notification.params.completed_at,
          notification.params.duration_ms,
        );
        // 迟到的旧轮 `turn/completed` 不该解绑或关闭正在运行的新回合。
        const isStale =
          this.activeTurnId !== null &&
          this.activeTurnId !== notification.params.turn_id;
        if (!isStale) {
          this.turnActive = false;
          if (this.activeTurnId === notification.params.turn_id) {
            this.activeTurnId = null;
          }
          this.retrying = null;
          this.breakReasoningRun();
          this.lastStatus = notification.params.status;
          this.lastError = notification.params.error ?? null;
        }
        visible = true;
        break;
      }
```

- [ ] **Step 4: Wire `syncTurnActiveFromStatus` into `desktop/src/lib/threadStore.ts`**

In `seed()`:
```ts
        if (this.statusSource.get(t.thread_id) !== "live") {
          v.status = t.status ?? "idle";
          this.statusSource.set(t.thread_id, "snapshot");
          v.session.syncTurnActiveFromStatus(v.status);
        }
```
In `applyNotification` (`n.method === "thread/status/updated"`):
```ts
      v.status = n.params.status;
      v.session.syncTurnActiveFromStatus(v.status);
```
In `setStatus(id, status)`:
```ts
    v.status = status;
    v.session.syncTurnActiveFromStatus(status);
```

- [ ] **Step 5: Run tests and typecheck**

Run: `cd desktop && npm run typecheck && npx vitest run src/lib/session.test.ts src/lib/threadStore.test.ts`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/session.ts desktop/src/lib/threadStore.ts desktop/src/lib/session.test.ts desktop/src/lib/threadStore.test.ts
git commit -m "fix(desktop): align turnActive with thread status and ignore stale turn/completed"
```

---

### Task 2: Add `stopping` state, disconnect error, and 10s timeout to main `stopTurn` and `MessageInput` (P1-3, P2-5)

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts:378-382`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts:363-367`
- Modify: `desktop/src/hooks/useComposerActions.ts:185-195, 1165-1197`
- Modify: `desktop/src/components/MessageInput.tsx:80-120, 936-945, 1390-1444`
- Modify: `desktop/src/components/MainLayout.tsx:140-145, 350-358, 635-655`
- Modify: `desktop/src/App.tsx:2372-2385, 3400-3415`
- Test: `desktop/src/hooks/useComposerActions.test.tsx`
- Test: `desktop/src/components/MessageInput.test.tsx`

**Interfaces:**
- Produces from `useComposerActions`: `stopping: boolean` (in addition to `stopTurn: () => void`).
- Consumes in `MessageInput`: optional prop `stopping?: boolean` (default `false`).

- [ ] **Step 1: Add i18n keys to both `zh/shell.ts` and `en/shell.ts`**

In `desktop/src/lib/i18n/messages/zh/shell.ts` next to `"input.stop"`:
```ts
  "input.stopping": "停止中…",
  "input.stopUnavailable": "当前未连接到服务，无法停止",
  "input.stopTimeout": "停止请求超时，请重试",
```
In `desktop/src/lib/i18n/messages/en/shell.ts` next to `"input.stop"`:
```ts
  "input.stopping": "Stopping…",
  "input.stopUnavailable": "Not connected to server; unable to stop",
  "input.stopTimeout": "Stop request timed out; please retry",
```

- [ ] **Step 2: Write failing tests in `useComposerActions.test.tsx` and `MessageInput.test.tsx`**

In `desktop/src/hooks/useComposerActions.test.tsx`:
```ts
it("stopTurn reports an error when clientRef.current is null", () => {
  // setup with clientRef.current = null and currentId = "t1"
  act(() => {
    result.current.stopTurn();
  });
  expect(deps.store.getView("t1")?.session.lastError).toBeTruthy();
  expect(result.current.stopping).toBe(false);
});

it("stopTurn enters stopping while request is in flight and clears on timeout", async () => {
  vi.useFakeTimers();
  try {
    // mock request that never resolves
    act(() => {
      result.current.stopTurn();
    });
    expect(result.current.stopping).toBe(true);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000);
    });
    expect(result.current.stopping).toBe(false);
    expect(deps.store.getView("t1")?.session.lastError).toBeTruthy();
  } finally {
    vi.useRealTimers();
  }
});
```

In `desktop/src/components/MessageInput.test.tsx`:
```ts
it("renders disabled Stopping… state when stopping is true", () => {
  const onInterrupt = vi.fn();
  renderInput({ turnActive: true, stopping: true, onInterrupt });
  const btn = screen.getByRole("button", { name: /停止中|stopping/i }) as HTMLButtonElement;
  expect(btn.disabled).toBe(true);
  expect(btn.getAttribute("aria-busy")).toBe("true");
  fireEvent.click(btn);
  expect(onInterrupt).not.toHaveBeenCalled();
});
```

- [ ] **Step 3: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/hooks/useComposerActions.test.tsx src/components/MessageInput.test.tsx`
Expected: FAIL.

- [ ] **Step 4: Implement `stopping` state, disconnect handling, and 10s timeout in `useComposerActions.ts`**

In `desktop/src/hooks/useComposerActions.ts`:
- Add `const STOP_REQUEST_TIMEOUT_MS = 10_000;`
- Track `const [stoppingByThread, setStoppingByThread] = useState<Record<string, boolean>>({});`
- Add `useEffect` that clears `stoppingByThread[currentId]` whenever `current?.session.turnActive === false`.
- In `interrupt`:
  - If `!id` return.
  - If `stoppingByThread[id]` return.
  - If `!clientRef.current`, call `store.setSessionError(id, tr("input.stopUnavailable")); return;`.
  - Set `stoppingByThread[id] = true`.
  - Race `clientRef.current.request<{ alreadyIdle?: boolean }>("turn/interrupt", { threadId: id })` against a `setTimeout` rejecting with `new Error(tr("input.stopTimeout"))` after `STOP_REQUEST_TIMEOUT_MS` (always `clearTimeout` in `finally`).
  - On `resp?.alreadyIdle`: call `store.mutateSession(id, (s) => s.clearTurn())` and clear `stoppingByThread[id]`.
  - On `.catch(e)`: clear `stoppingByThread[id]` and `store.setSessionError(id, formatError(e))`.
- Return `stopping: Boolean(store.currentId && stoppingByThread[store.currentId])`.

- [ ] **Step 5: Wire `stopping` prop through `App.tsx`, `MainLayout.tsx`, and `MessageInput.tsx`**

In `MessageInput.tsx`:
- Add `stopping?: boolean` prop (default `false`).
- Compute `const stopDisabled = disabled || stopping;` and `const stopLabel = stopping ? t("input.stopping") : t("input.stop");`.
- Update both mobile and desktop Stop buttons to render spinner SVG when `stopping` is true, display `stopLabel`, and set `aria-busy={stopping || undefined}`.

In `App.tsx` & `MainLayout.tsx`:
- Destructure `stopping` from `useComposerActions` and pass `stopping` to `MainLayout` -> `MessageInput` (`conversation.kind === "side" ? conversation.view.stopping : stopping` once Task 3 adds `view.stopping`, or `conversation.kind === "main" && stopping` for now).

- [ ] **Step 6: Run tests and typecheck**

Run: `cd desktop && npm run typecheck && npx vitest run src/hooks/useComposerActions.test.tsx src/components/MessageInput.test.tsx src/lib/i18n/i18n.test.ts`
Expected: PASS.

- [ ] **Step 7: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts desktop/src/hooks/useComposerActions.ts desktop/src/components/MessageInput.tsx desktop/src/components/MainLayout.tsx desktop/src/App.tsx desktop/src/hooks/useComposerActions.test.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "fix(desktop): add stopping feedback, disconnect error, and timeout to stopTurn"
```

---

### Task 3: Add `alreadyIdle` self-healing, visible errors, and `stopping` state to side conversation `stop()` (P1-2, P2-5)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/runner.rs:463-484`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/manager.rs:757-808`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/bridge.rs:155-164`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/side.rs:102-119`
- Modify: `desktop/src/hooks/useSideSession.ts:40-90, 326-340, 403-427`
- Modify: `desktop/src/components/MainLayout.tsx:635-655`
- Test: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/runner/tests.rs`
- Test: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/manager/tests.rs`
- Test: `desktop/src/hooks/useSideSession.test.tsx` (or existing side hook test file)

**Interfaces:**
- Produces in Rust:
  - `SideRunner::interrupt(&mut self, turn_id: &str) -> SideResult<bool>` (`true` = active turn matched & stopping, `false` = already idle / no matching active turn)
  - `SideManager::interrupt_turn(&self, owner: &str, side_id: &str, turn_id: Option<&str>) -> SideResult<bool>` (`true` = `already_idle`)
  - `SideBridge::interrupt(...) -> SideResult<bool>` (`true` = `already_idle`)
  - RPC `"side/turnInterrupt"` response: `{ "ok": true, "alreadyIdle": bool }`
- Produces in TS: `SideView.stopping: boolean`.

- [ ] **Step 1: Write failing Rust tests for `alreadyIdle` return value**

In `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/runner/tests.rs` and `manager/tests.rs`:
- Assert `runner.interrupt("turn-a").await.unwrap()` returns `true` when `turn-a` is active, and `false` when no turn is active or `turn_id` does not match.
- Assert `manager.interrupt_turn(OWNER, &side_id, None).await.unwrap()` returns `true` (`already_idle`) when the side is idle, and `false` when a turn is active.

- [ ] **Step 2: Run Rust tests to verify failure**

Run: `cd yi-agent-rs && just test-crate yi-agent-runtime`
Expected: FAIL (type mismatch `()` vs `bool`).

- [ ] **Step 3: Implement Rust `alreadyIdle` return path**

- `runner.rs:467`:
```rust
    pub async fn interrupt(&mut self, turn_id: &str) -> SideResult<bool> {
        let Some(active) = self.active.as_mut() else {
            return Ok(false);
        };
        if active.turn_id != turn_id {
            return Ok(false);
        }
        if active.stopping {
            return Ok(true);
        }
        active.stopping = true;
        active.io.cancel();
        active.shared.stop.cancel();
        Ok(true)
    }
```
- `manager.rs:757`: return `SideResult<bool>` where `already_idle = match target { Some(id) => { ... !delivered }, None => true }`.
- `bridge.rs:156`: return `SideResult<bool>`.
- `rpc/side.rs:112`: `.map(|already_idle| serde_json::json!({ "ok": true, "alreadyIdle": already_idle }))`.
- Update any existing callers (e.g. `yi-agent/src/side_driver.rs:730`) that expect `()` to ignore the returned `bool` (`let _ = ...`).

- [ ] **Step 4: Run Rust crate tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-runtime && just test-crate yi-agent-app-server`
Expected: PASS.

- [ ] **Step 5: Write failing frontend tests for `useSideSession.stop()`**

Add tests covering:
1. `resolveTarget() === null` sets visible `error` instead of silent return.
2. `side/turnInterrupt` returning `{ ok: true, alreadyIdle: true }` clears `running` and `stopping` immediately.
3. `side/turnInterrupt` rejecting sets `error` and clears `stopping`.
4. While `side/turnInterrupt` is in flight, `view.stopping` is `true`.

- [ ] **Step 6: Implement `useSideSession.ts` changes and pass `conversation.view.stopping` in `MainLayout.tsx`**

- Add `stopping: boolean` to `SideView` (default `false`; reset to `false` on `side/turnStart`, `side/turnCompleted`, `reset()`).
- In `stop()`:
  - Guard `if (current === null || !current.running || current.stopping) return;`
  - If `target === null`: `patch((prev) => ({ ...prev, error: { message: t("input.stopUnavailable"), reason: null } })); return;`
  - Set `stopping: true` via `patch`.
  - Race `target.client.request<{ ok?: boolean; alreadyIdle?: boolean }>("side/turnInterrupt", ...)` with 10_000 ms timeout.
  - If `resp?.alreadyIdle`: clear `turnId.current = null` and `patch((prev) => ({ ...prev, running: false, stopping: false }))`.
  - In `catch (e)`: `patch((prev) => ({ ...prev, stopping: false, error: { message: formatError(e), reason: null } }))`.
- In `MainLayout.tsx`, pass `stopping={conversation.kind === "side" ? conversation.view.stopping : stopping}` to `<MessageInput />`.

- [ ] **Step 7: Run frontend tests & Rust `ci-fast`**

Run: `cd desktop && npm run typecheck && npm test`
Run: `cd yi-agent-rs && cargo fmt --all && just ci-fast`
Expected: PASS.

- [ ] **Step 8: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/ yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/bridge.rs yi-agent-rs/crates/yi-agent-app-server/src/rpc/side.rs yi-agent-rs/crates/yi-agent/src/side_driver.rs desktop/src/hooks/useSideSession.ts desktop/src/components/MainLayout.tsx
git commit -m "fix(side): return alreadyIdle on side/turnInterrupt and surface stop errors"
```

---

### Task 4: Fix mobile Stop visibility with staged attachments and add `visualViewport` keyboard adaptation (P1-4, P2-8)

**Files:**
- Modify: `desktop/src/lib/sideCommands.ts:153-161`
- Create: `desktop/src/hooks/useMobileViewport.ts`
- Modify: `desktop/src/App.tsx` (invoke `useMobileViewport(isMobile)`)
- Modify: `desktop/src/index.css:416-425`
- Test: `desktop/src/lib/sideCommands.test.ts`
- Test: `desktop/src/hooks/useMobileViewport.test.ts`

**Interfaces:**
- Produces: `useMobileViewport(enabled: boolean): void` writing `--mobile-vvh` on `document.documentElement`.

- [ ] **Step 1: Write failing tests for mobile policy with attachments and `useMobileViewport`**

In `desktop/src/lib/sideCommands.test.ts`:
```ts
it("keeps stop action on mobile main view while running when attachments are present", () => {
  const decision = decideSideInput({
    view: "main",
    platform: "mobile",
    running: true,
    text: "",
    attachmentCount: 1,
    canControl: true,
    sideSupported: true,
  });
  expect(decision).toEqual({ action: "stop" });

  const withTextAndAttachment = decideSideInput({
    view: "main",
    platform: "mobile",
    running: true,
    text: "hello",
    attachmentCount: 1,
    canControl: true,
    sideSupported: true,
  });
  expect(withTextAndAttachment).toEqual({ action: "stop" });
});
```

Create `desktop/src/hooks/useMobileViewport.test.ts` testing that `--mobile-vvh` updates on mocked `window.visualViewport` resize events and cleans up on unmount.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/lib/sideCommands.test.ts src/hooks/useMobileViewport.test.ts`
Expected: FAIL.

- [ ] **Step 3: Implement mobile policy fix in `desktop/src/lib/sideCommands.ts`**

```ts
  if (input.platform === "mobile" && input.running) {
    // 手机主视图运行中：无文字或存在待发附件（运行中不允许带附件插话）时
    // 保留 Stop，避免把唯一的 Stop 替换成必然报错的 Send。
    if (input.attachmentCount > 0 || input.text.trim() === "") {
      return { action: "stop" };
    }
  }
```

- [ ] **Step 4: Implement `useMobileViewport.ts`, call it in `App.tsx`, and update `index.css`**

Create `desktop/src/hooks/useMobileViewport.ts`:
```ts
import { useEffect } from "react";

export function useMobileViewport(enabled: boolean): void {
  useEffect(() => {
    if (!enabled || typeof window === "undefined") return;
    const vv = window.visualViewport;
    if (!vv) return;
    const root = document.documentElement;
    const sync = () => {
      root.style.setProperty("--mobile-vvh", `${Math.round(vv.height)}px`);
    };
    sync();
    vv.addEventListener("resize", sync);
    vv.addEventListener("scroll", sync);
    return () => {
      vv.removeEventListener("resize", sync);
      vv.removeEventListener("scroll", sync);
      root.style.removeProperty("--mobile-vvh");
    };
  }, [enabled]);
}
```
In `desktop/src/index.css`:
```css
[data-mobile="true"] body {
  height: 100vh;
  height: 100dvh;
  height: var(--mobile-vvh, 100dvh);
  overflow: hidden;
}
```
Call `useMobileViewport(isMobile);` in `desktop/src/App.tsx`.

- [ ] **Step 5: Run frontend tests and typecheck**

Run: `cd desktop && npm run typecheck && npm test`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/sideCommands.ts desktop/src/lib/sideCommands.test.ts desktop/src/hooks/useMobileViewport.ts desktop/src/hooks/useMobileViewport.test.ts desktop/src/App.tsx desktop/src/index.css
git commit -m "fix(desktop): keep mobile Stop visible with attachments and track visualViewport"
```

---

### Task 5: Handle `interrupt_tx.try_send` errors in `rpc/turn.rs` and make `mcp.reload` cancellable in `turn_driver.rs` (P2-6)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs:139-163`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:551-598, 813-822, 1089-1096`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`

**Interfaces:**
- `"turn/interrupt"` RPC behavior:
  - `Ok(())` -> `ok { "alreadyIdle": false }`
  - `Err(TrySendError::Closed(_))` -> `ok { "alreadyIdle": true }`
  - `Err(TrySendError::Full(_))` -> JSON-RPC error `-32603` (`"interrupt queue full; retry shortly"`)

- [ ] **Step 1: Write failing Rust tests in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`**

Add two tests:
1. `turn_interrupt_reports_already_idle_when_driver_channel_closed_and_error_when_full`:
   - Verify when `interrupt_tx` is closed while `active_turn_id` is `Some`, `turn/interrupt` returns `{"alreadyIdle": true}`.
   - Verify when `interrupt_tx` is full (8 pending items), `turn/interrupt` returns a JSON-RPC error instead of `{"alreadyIdle": false}`.
2. `turn_interrupt_cancels_during_slow_mcp_reload_before_stream_starts`:
   - Verify that when `turn_driver` is awaiting a slow `mcp.reload`, sending `interrupt_tx.try_send(turn_id)` cancels the turn promptly without waiting for reload completion, emits `turn/completed(interrupted)`, and finishes the turn (`TurnEvent::Finished`).

- [ ] **Step 2: Run targeted tests to verify failure**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(turn_interrupt_)'`
Expected: FAIL.

- [ ] **Step 3: Implement `rpc/turn.rs` `try_send` handling and `turn_driver.rs` drain + cancellable `mcp.reload`**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs`:
```rust
            let already_idle = match session.active_turn_id.clone() {
                Some(turn_id) => match session.interrupt_tx.try_send(turn_id) {
                    Ok(()) => false,
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                        tracing::warn!(thread_id = %thread_id, "turn/interrupt: driver channel closed; reporting alreadyIdle");
                        true
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        state
                            .err(id, RpcError::internal("interrupt queue full; retry shortly"))
                            .await?;
                        return Ok(Flow::Continue);
                    }
                },
                None => true,
            };
            state.ok(id, json!({ "alreadyIdle": already_idle })).await?;
```

In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`:
1. In both `select!` loops (`813` and `1089`), remove `if !cancel_sent` guard on `interrupt_rx.recv()` and guard `cancel_token.cancel()` with `if target == turn_id && !cancel_sent { cancel_sent = true; cancel_token.cancel(); ... }` so duplicate Stop clicks drain cleanly instead of filling the channel.
2. Wrap `mcp.reload(&mcp_workdir, yi_agent_mcp::now_unix())` in a `tokio::select!` loop with `interrupt_rx.recv()`:
   - On `Some(target)` with `target == turn_id`: drop reload future, emit `translator.on_event(AgentEvent::Cancelled)`, call `persist_and_finish_turn(...)`, and `continue` outer loop.
   - On `Some(_other)`: ignore stale turn id and keep polling the pinned reload future.

- [ ] **Step 4: Run Rust tests and full local CI**

Run: `cd yi-agent-rs && cargo fmt --all && just ci-fast`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs
git commit -m "fix(app-server): handle interrupt queue errors and cancel during mcp reload"
```

---

### Task 6: Full verification and project tracking update

**Files:**
- Modify: `docs/project-management/` (if applicable, update bug/feature progress per `CLAUDE.md`)

- [ ] **Step 1: Run frontend full test suite and typecheck**

Run: `cd desktop && npm run typecheck && npm test`
Expected: PASS.

- [ ] **Step 2: Run Rust full local CI**

Run: `cd yi-agent-rs && just ci`
Expected: PASS.
