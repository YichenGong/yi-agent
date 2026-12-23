# Decode Speed Exclude Tool Output Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prevent non-LLM tool output logs (`ToolOutputDelta`, sent via `item/delta` for `toolCall` items) from polluting desktop inference decode speed, waveform samples, waterfall lines, and phase state.

**Architecture:** Pure frontend fix with two layers of defense: (1) track active `agentMessage` item IDs per thread in `useNotificationRouter.ts` and forward `item/delta` to `InferenceTelemetryStore.onDelta` only when `item_id` belongs to an `agentMessage`; (2) guard `InferenceTelemetryStore.onDelta` with a `callCompleted` flag so deltas arriving after `onCallCompleted` and before the next `onCallStarted` are ignored.

**Tech Stack:** TypeScript, React hooks, Vitest (`desktop/`).

## Global Constraints

- Follow worktree workflow and never commit directly on `main`.
- Commit messages must use conventional commits (first line <= 72 chars) without `Co-Authored-By: Claude ...`.
- Do not modify backend protocol (`yi-agent-rs/`).
- Do not break transcript rendering of `toolCall` `item/delta` events (`store.applyNotification` must still receive all `item/delta` frames).
- Before completing: run `cd desktop && npm test -- --run && npx tsc --noEmit`.

---

### Task 1: Guard `InferenceTelemetryStore.onDelta` against post-completion deltas

**Files:**
- Modify: `desktop/src/lib/inferenceTelemetry.ts:215-267`
- Modify: `desktop/src/lib/inferenceTelemetry.ts:310-360`
- Modify: `desktop/src/lib/inferenceTelemetry.ts:470-484`
- Test: `desktop/src/lib/inferenceTelemetry.test.ts`

**Interfaces:**
- Consumes: `InferenceTelemetryStore` lifecycle methods (`onTurnStarted`, `onTurnCompleted`, `onCallStarted`, `onDelta`, `onCallCompleted`).
- Produces: `InferenceTelemetryStore.onDelta` ignores deltas received after `onCallCompleted` until the next `onCallStarted` (or new turn).

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/inferenceTelemetry.test.ts`**

Add a test case in `desktop/src/lib/inferenceTelemetry.test.ts`:

```ts
  it("ignores stray onDelta calls after onCallCompleted until the next onCallStarted", () => {
    const clock = { now: 0 };
    const { store } = makeStore(clock);

    store.onTurnStarted("t1");
    store.onCallStarted("t1", { model: "claude-x", prefillEst: 400 });
    clock.now = 100;
    store.onDelta("t1", "text", "hello");
    clock.now = 600;
    store.onCallCompleted("t1", {
      inputTokens: 400,
      outputTokens: 100,
      ttftMs: 100,
      decodeMs: 500,
      totalMs: 600,
      aborted: false,
    });
    const afterComplete = store.snapshot("t1");
    const samplesBefore = afterComplete.samples.length;
    const waterfallBefore = afterComplete.waterfall.length;

    // Simulate tool output or stray delta arriving during tool phase before next LLM call.
    clock.now = 800;
    store.onDelta("t1", "text", "cargo build output line\n".repeat(20));
    const duringTool = store.snapshot("t1");
    expect(duringTool.liveTokPerSec).toBeNull();
    expect(duringTool.samples.length).toBe(samplesBefore);
    expect(duringTool.waterfall.length).toBe(waterfallBefore);

    // Next LLM call resumes accepting deltas normally.
    clock.now = 1000;
    store.onCallStarted("t1", { model: "claude-x", prefillEst: 500 });
    clock.now = 1100;
    store.onDelta("t1", "text", "next reply");
    const nextCall = store.snapshot("t1");
    expect(nextCall.phase).toBe("decode");
    expect(nextCall.waterfall.length).toBeGreaterThan(waterfallBefore);
  });
```

- [ ] **Step 2: Run Vitest to verify the test fails**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: FAIL because `duringTool.liveTokPerSec` is non-null and `waterfall.length` grew during the post-completion delta.

- [ ] **Step 3: Implement `callCompleted` guard in `desktop/src/lib/inferenceTelemetry.ts`**

1. In `ThreadState` (`lines 215-234`), add:
   ```ts
   /** 本次 LLM 调用是否已结算；为 true 时丢弃后续游离/工具期 delta，直到下一次 `onCallStarted` 或新回合。 */
   callCompleted: boolean;
   ```
2. In `createThreadState` (`lines 236-267`), initialize `callCompleted: false`.
3. In `onTurnStarted`, `onTurnCompleted`, and `onCallStarted`, set `state.callCompleted = false;`.
4. In `onCallCompleted` (before `this.notify()`), set `state.callCompleted = true;`.
5. In `onDelta` (right after `const state = this.ensure(threadId);`), add:
   ```ts
   if (state.callCompleted) return;
   ```

- [ ] **Step 4: Run `inferenceTelemetry.test.ts` to verify all tests pass**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: PASS (0 failures).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts
git commit -m "fix(desktop): ignore stray inference deltas after call completion"
```

---

### Task 2: Filter `item/delta` by `agentMessage` item ID in `useNotificationRouter.ts`

**Files:**
- Modify: `desktop/src/hooks/useNotificationRouter.ts:270-345`
- Test: `desktop/src/hooks/useNotificationRouter.test.ts`

**Interfaces:**
- Consumes: `Notification` variants `item/started`, `item/completed`, `item/delta`, `turn/started`, `turn/completed`, and `InferenceTelemetryStore.onDelta`.
- Produces: Only `item/delta` notifications belonging to an active `agentMessage` item are forwarded to `inferenceTelemetry.store.onDelta`; `toolCall` deltas are excluded from telemetry while still reaching the transcript store.

- [ ] **Step 1: Inspect `desktop/src/hooks/useNotificationRouter.test.ts` and write failing tests**

Read `desktop/src/hooks/useNotificationRouter.test.ts` to match its existing fixture/helper conventions, then add tests covering:
1. `item/started` with `{ type: "toolCall", id: "item-1-1", ... }` followed by `item/delta` with `item_id: "item-1-1"` does NOT call `inferenceTelemetry.store.onDelta` (and `telemetry.snapshot(threadId).waterfall` stays empty, `liveTokPerSec` stays `null`), while the transcript store still receives the tool output delta.
2. `item/started` with `{ type: "agentMessage", id: "item-1-2", text: "" }` followed by `item/delta` with `item_id: "item-1-2"` DOES call `inferenceTelemetry.store.onDelta(threadId, "text", delta)`.
3. After `item/completed` for `"item-1-2"` (or `turn/completed`), any subsequent `item/delta` for `"item-1-2"` is NOT forwarded to `inferenceTelemetry.store.onDelta`.
4. Mid-stream toggle: `item/started` for `agentMessage` arrives while `inferenceTelemetry.enabled()` is `false`; then `enabled()` flips to `true`; subsequent `item/delta` for that `agentMessage` IS forwarded to `store.onDelta`, while `item/delta` for a `toolCall` started before the toggle is NOT forwarded.

- [ ] **Step 2: Run Vitest to verify new router tests fail**

Run: `cd desktop && npx vitest run src/hooks/useNotificationRouter.test.ts`
Expected: FAIL because `toolCall` `item/delta` currently forwards into `inferenceTelemetry.store.onDelta`.

- [ ] **Step 3: Track active `agentMessage` IDs per thread in `desktop/src/hooks/useNotificationRouter.ts`**

1. Inside the router hook/effect scope (alongside existing per-session tracking structures, cleared on unmount/reset if applicable), maintain:
   ```ts
   const agentMessageIdsByThread = new Map<string, Set<string>>();
   ```
2. Before the `if (inferenceTelemetry !== undefined && inferenceTelemetry.enabled())` block (so tracking works even if telemetry is toggled on mid-turn), update the set on lifecycle notifications:
   ```ts
   if (n.method === "item/started" && n.params.item.type === "agentMessage") {
     let ids = agentMessageIdsByThread.get(n.params.thread_id);
     if (!ids) {
       ids = new Set();
       agentMessageIdsByThread.set(n.params.thread_id, ids);
     }
     ids.add(n.params.item.id);
   } else if (n.method === "item/completed" && n.params.item.type === "agentMessage") {
     const ids = agentMessageIdsByThread.get(n.params.thread_id);
     if (ids) {
       ids.delete(n.params.item.id);
       if (ids.size === 0) {
         agentMessageIdsByThread.delete(n.params.thread_id);
       }
     }
   } else if (n.method === "turn/started" || n.method === "turn/completed") {
     agentMessageIdsByThread.delete(n.params.thread_id);
   }
   ```
3. In the `inferenceTelemetry` `case "item/delta":` branch (`lines 332-335`), guard with the set:
   ```ts
   case "item/delta":
     // 仅将 `agentMessage` 的正文流送入推理遥测；`toolCall` 的实时日志
     // (`ToolOutputDelta`) 也走 `item/delta`，绝不能算作 LLM decode 输出。
     if (agentMessageIdsByThread.get(n.params.thread_id)?.has(n.params.item_id)) {
       store.onDelta(n.params.thread_id, "text", n.params.delta);
     }
     break;
   ```

- [ ] **Step 4: Run full Desktop test suite and TypeScript type check**

Run: `cd desktop && npm test -- --run && npx tsc --noEmit`
Expected: PASS (0 failures, 0 type errors).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useNotificationRouter.ts desktop/src/hooks/useNotificationRouter.test.ts
git commit -m "fix(desktop): exclude toolCall item/delta logs from inference decode telemetry"
```
