# Auto-Resume Restart False Completion Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prevent running sessions from spuriously reporting as "finished" (sidebar blue dot + Dynamic Island finished/peek) after `scripts/rebuild.sh` restarts with `auto_resume_on_restart` enabled.

**Architecture:** Fix the root cause at the backend teardown boundary (`persist_and_finish_turn` skips advancing `.meta.json`'s `last_completed_at` when `active_ledger.is_frozen()`, and `thread/resume` crash replay emits `completed_at: None`), and add defense-in-depth on the desktop frontend (`ThreadStore` ignores `turn_id === "crashed"` for unread watermarks, `buildIslandModel` enforces strict mutual exclusion between `running` and `finished`, and `App.tsx` suppresses sidebar unread dots for active `running`/`awaiting_approval` threads).

**Tech Stack:** Rust (`yi-agent-app-server`, `tokio`, `cargo nextest`), TypeScript / React (`desktop`, `vitest`).

## Global Constraints

- Never modify `scripts/rebuild.sh` signal strategy (`SIGTERM` -> 5s -> `SIGKILL`).
- Never change `.meta.json` or `active-sessions.json` JSON schema versions.
- Keep `store.append_turn` and `clear_partial` intact during teardown so partial outputs are not lost or duplicated on resume.
- Preserve normal runtime unread semantics: normal completion (`completed`), failure (`failed`), and explicit user `turn/interrupt` during normal execution must still advance `last_completed_at` and trigger unread indicators when `idle`.
- Commit messages must use conventional commits (first line <= 72 chars) and must NOT include `Co-Authored-By: Claude ...`.

---

## File Structure

| File | Responsibility |
|---|---|
| `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs` | Skip advancing `meta.last_completed_at` in `persist_and_finish_turn` when `active_ledger` is frozen for teardown. |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs` | Emit `completed_at: None` on the synthetic `turn_id: "crashed"` replay notification. |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs` | Verify EOF teardown does not advance `last_completed_at` on disk or in `thread/listAll` while normal `turn/interrupt` still does. |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` | Verify `crashed` replay notification omits `completed_at`. |
| `desktop/src/lib/island/model.ts` | Add `continue` after pushing to `running` in `buildIslandModel` so `running` and `finished` are mutually exclusive. |
| `desktop/src/lib/island/model.test.ts` | Add regression test asserting a `running` + `unread` thread does not appear in `finished`. |
| `desktop/src/lib/threadStore.ts` | Skip advancing `lastCompletedAt` / `unread` on `turn/completed` when `turn_id === "crashed"`. |
| `desktop/src/lib/threadStore.test.ts` | Add regression test for `turn_id === "crashed"` unread handling and verify normal turns still mark unread. |
| `desktop/src/App.tsx` | Exclude `running` and `awaiting_approval` threads from the sidebar `unread` map. |
| `desktop/src/App.test.tsx` | Add regression test verifying active (`running` / `awaiting_approval`) threads do not render the sidebar unread dot. |

---

### Task 1: Skip `last_completed_at` advancement during teardown in `persist_and_finish_turn`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs:206-235`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs:1435-1530`

**Interfaces:**
- Consumes: `crate::active_session_ledger::ActiveSessionLedger::is_frozen(&self) -> bool`
- Produces: `persist_and_finish_turn` leaves `.meta.json`'s `last_completed_at` untouched when `active_ledger.is_some_and(ActiveSessionLedger::is_frozen)` is true.

- [ ] **Step 1: Write the failing test in `auto_resume.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs`, locate `eof_teardown_preserves_running_session_for_restart_resume` (around line 1509, right after `serve()` returns `Ok` and before `drop(resident_dir)`) and add assertions checking that the thread's `.meta.json` still has `last_completed_at == 0` after EOF teardown (and also verify after Server 2 boots that `thread/listAll` does not report a teardown-stamped `last_completed_at` before the resumed turn finishes). Add a dedicated test right after `eof_teardown_preserves_running_session_for_restart_resume`:

```rust
/// 关停 teardown 主动取消在途 turn 时，`persist_and_finish_turn` 绝不能推进
/// `.meta.json` 的 `last_completed_at`；否则重启后所有在跑会话都会满足
/// `last_completed_at > last_read_at`，在侧栏亮小蓝点并在灵动岛误报「跑完了」。
#[tokio::test(flavor = "multi_thread")]
async fn eof_teardown_does_not_advance_last_completed_at() {
    const USER_TEXT: &str = "turn cancelled by server teardown must not stamp completion";
    let dir = tempfile::TempDir::new().unwrap();
    let workdir = dir.path().to_path_buf();

    let blocked_gate = Arc::new(tokio::sync::Semaphore::new(0));
    let provider1 = Arc::new(AutoResumeProvider {
        hold_first_call: Some(Arc::clone(&blocked_gate)),
        ..Default::default()
    });
    let mut h1 = Harness::with_boot_auto_resume(
        auto_resume_cfg(&workdir),
        provider_factory(Arc::clone(&provider1)),
        crate::auto_resume_gate::constant(true),
        false,
        |_resident_dir, _workdir| {},
    )
    .await;
    let init = initialize_response(&mut h1).await;
    assert!(init.get("result").is_some(), "initialize must succeed: {init}");

    let start = rpc(&mut h1, 2, "thread/start", json!({})).await;
    let tid = start["result"]["thread_id"]
        .as_str()
        .unwrap_or_else(|| panic!("thread/start must return a thread_id: {start}"))
        .to_string();
    let turn = rpc(
        &mut h1,
        3,
        "turn/start",
        json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": USER_TEXT }]
        }),
    )
    .await;
    assert!(turn.get("error").is_none(), "turn/start must succeed: {turn}");

    let resident1 = h1.resident_dir.path().to_path_buf();
    wait_until(
        || {
            provider1.call_count() >= 1
                && ledger_entries(&resident1)
                    .iter()
                    .any(|e| e.thread_id == tid && e.status == LedgerSessionStatus::Running)
        },
        "the held turn to enter Running state",
    )
    .await;

    let Harness {
        client_w,
        handle,
        resident_dir: _resident_dir,
        ..
    } = h1;
    drop(client_w);
    let res = tokio::time::timeout(EVENT_WAIT, handle)
        .await
        .expect("server must shut down within timeout")
        .expect("server task must not panic");
    assert!(res.is_ok(), "serve() must return Ok on EOF: {res:?}");

    // 直接读取磁盘 `.meta.json`：teardown 取消绝不能推进 `last_completed_at`。
    let store = crate::thread_store::ThreadStore::for_workdir(&workdir);
    let meta = store
        .read_meta(&tid)
        .expect("thread meta must exist on disk after teardown");
    assert_eq!(
        meta.last_completed_at, 0,
        "teardown cancellation must not advance last_completed_at: {meta:?}"
    );
    assert!(
        !meta.is_unread(),
        "teardown-interrupted session must not be marked unread: {meta:?}"
    );
}
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(eof_teardown_does_not_advance_last_completed_at)'
```
Expected: FAIL with assertion `meta.last_completed_at == 0` failing because `persist_and_finish_turn` wrote a non-zero epoch timestamp during teardown.

- [ ] **Step 3: Implement the minimal fix in `persist.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs`, replace line 223:
```rust
    let completed_at_update = turn_id.map(|_| completed_at);
```
with:
```rust
    // 进程关停 teardown 期间账本已冻结：此刻对在途 turn 的取消是为了优雅退出与
    // 重启续跑，绝不是「回合自然跑完」。不推进 `last_completed_at`，避免重启后
    // 侧栏小蓝点与灵动岛把未完成的会话误报为「已完成」。
    let is_teardown = active_ledger
        .is_some_and(crate::active_session_ledger::ActiveSessionLedger::is_frozen);
    let completed_at_update = if is_teardown {
        None
    } else {
        turn_id.map(|_| completed_at)
    };
```

- [ ] **Step 4: Run tests to verify pass and no regressions**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(eof_teardown_does_not_advance_last_completed_at) | test(eof_teardown_preserves_running_session_for_restart_resume) | test(explicit_turn_interrupt_still_removes_ledger_entry)'
```
Expected: PASS (3 tests pass).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs
git commit -m "fix(app-server): skip advancing last_completed_at during teardown cancel"
```

---

### Task 2: Omit synthetic `completed_at` on `thread/resume` crash replay

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs:695-720`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs:2625-2645`

**Interfaces:**
- Produces: `Notification::TurnCompleted` emitted for `loaded.pending_turn` (`turn_id == "crashed"`) has `completed_at: None` (omitted from JSON via `skip_serializing_if = "Option::is_none"`).

- [ ] **Step 1: Add the failing assertion in `turn.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`, right after line 2637 (`assert_eq!(completed["params"]["status"], "interrupted", ...)`), add:

```rust
    assert!(
        completed["params"].get("completed_at").is_none(),
        "crash-recovery marker must not fabricate completed_at (would trigger false unread): {completed}"
    );
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(crashed)'
```
Expected: FAIL on the new `completed_at` assertion because `resume.rs:710` currently sets `completed_at: Some(crate::thread_store::now_millis())`.

- [ ] **Step 3: Implement the minimal fix in `resume.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs` around lines 708-711, change:
```rust
                // 崩溃那轮从未走到收尾，meta 里没有它的完成时间；
                // 回放这一刻即客户端「得知它结束」的时刻。
                completed_at: Some(crate::thread_store::now_millis()),
```
to:
```rust
                // 崩溃那轮从未走到收尾，meta 里没有它的完成时间；不伪造
                // `completed_at`，避免客户端把崩溃回放误计为未读完成。
                completed_at: None,
```

- [ ] **Step 4: Run tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(crashed)'
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs
git commit -m "fix(app-server): omit fabricated completed_at on crashed turn replay"
```

---

### Task 3: Enforce `running` / `finished` mutual exclusion in Dynamic Island model

**Files:**
- Modify: `desktop/src/lib/island/model.ts:111-114`
- Test: `desktop/src/lib/island/model.test.ts:130-145`

**Interfaces:**
- Produces: `buildIslandModel(inputs, currentId, currentSlot)` never places a thread with `status === "running"` into `finished`, even when `input.unread === true`.

- [ ] **Step 1: Write the failing test in `model.test.ts`**

In `desktop/src/lib/island/model.test.ts`, right after `does not also report an awaiting thread as finished` (around line 139), add:

```ts
  it("does not also report a running thread as finished", () => {
    // 正在跑（含重启后 auto-resume 续跑）的会话不能同时落入 finished 桶。
    const m = buildIslandModel(
      [{ ...running("a"), unread: true, completedAt: 500 }],
      null,
    );
    expect(m.running.map((x) => x.threadId)).toEqual(["a"]);
    expect(m.finished).toEqual([]);
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `desktop/`):
```bash
npx vitest run src/lib/island/model.test.ts
```
Expected: FAIL because `m.finished` contains thread `"a"` alongside `m.running`.

- [ ] **Step 3: Implement the minimal fix in `model.ts`**

In `desktop/src/lib/island/model.ts`, update lines 111-113:
```ts
    if (input.status === "running") {
      running.push({ slot: input.slot, threadId: input.threadId, title: input.title });
      continue;
    }
```

- [ ] **Step 4: Run test to verify it passes**

Run (from `desktop/`):
```bash
npx vitest run src/lib/island/model.test.ts
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/island/model.ts desktop/src/lib/island/model.test.ts
git commit -m "fix(desktop): make running and finished buckets mutually exclusive in island model"
```

---

### Task 4: Ignore `turn_id === "crashed"` for unread watermarks in `ThreadStore`

**Files:**
- Modify: `desktop/src/lib/threadStore.ts:870-891`
- Test: `desktop/src/lib/threadStore.test.ts`

**Interfaces:**
- Produces: `ThreadStore.applyNotification` on `turn/completed` skips `lastCompletedAt` and `unread` updates when `n.params.turn_id === "crashed"`, while still settling `status = "idle"`, clearing `sleeping`, and letting `Session` record `lastInterruptedReason = "crashed"`.

- [ ] **Step 1: Write the failing test in `threadStore.test.ts`**

In `desktop/src/lib/threadStore.test.ts`, append a test inside the `ThreadStore` describe block:

```ts
  it("does not mark a background thread unread on synthetic crashed turn replay", () => {
    const store = new ThreadStore();
    store.select("current-thread");
    store.setStatus("bg-thread", "running");

    // 即使旧服务端附带 completed_at，crashed 回放标记也不得推进未读水位。
    store.applyNotification({
      method: "turn/completed",
      params: {
        thread_id: "bg-thread",
        turn_id: "crashed",
        status: "interrupted",
        error: "Turn interrupted: server restarted before completion",
        completed_at: 1_700_000_000_000,
      },
    });

    const v = store.view("bg-thread");
    expect(v.status).toBe("idle");
    expect(v.lastCompletedAt).toBe(0);
    expect(v.unread).toBe(false);
    expect(v.session.lastInterruptedReason).toBe("crashed");

    // 正常回合结束仍照常推进水位并标记未读。
    store.applyNotification({
      method: "turn/completed",
      params: {
        thread_id: "bg-thread",
        turn_id: "turn-normal",
        status: "completed",
        completed_at: 1_700_000_005_000,
      },
    });
    expect(v.lastCompletedAt).toBe(1_700_000_005_000);
    expect(v.unread).toBe(true);
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `desktop/`):
```bash
npx vitest run src/lib/threadStore.test.ts -t "does not mark a background thread unread on synthetic crashed turn replay"
```
Expected: FAIL because `v.lastCompletedAt` is `1_700_000_000_000` and `v.unread` is `true`.

- [ ] **Step 3: Implement the minimal fix in `threadStore.ts`**

In `desktop/src/lib/threadStore.ts`, update lines 879-886 inside `if (n.method === "turn/completed")`:

```ts
      // 崩溃回放标记（`turn_id === "crashed"`）不是一轮「跑完了」的回合：
      // 仅用于收敛运行态与展示重启中断横幅，绝不推进未读水位。
      if (n.params.turn_id !== "crashed") {
        // 广播发生在服务端落盘**之前**，随后的 `thread/listAll` 可能还读到旧的
        // `last_completed_at`。故通知自带 `completed_at`（旧服务端没有：退回本地
        // 时钟），按 max 合入即可收敛，不必另造一套「哪个来源更权威」的机制。
        const completedAt = n.params.completed_at ?? Date.now();
        v.lastCompletedAt = Math.max(v.lastCompletedAt, completedAt);
        // 用户正看着的那个会话不算未读；后台跑完的才算。
        v.unread = id !== this.currentId && v.lastCompletedAt > v.lastReadAt;
      }
```

- [ ] **Step 4: Run test to verify it passes**

Run (from `desktop/`):
```bash
npx vitest run src/lib/threadStore.test.ts
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/threadStore.ts desktop/src/lib/threadStore.test.ts
git commit -m "fix(desktop): ignore crashed replay when advancing unread watermarks"
```

---

### Task 5: Exclude active (`running` / `awaiting_approval`) threads from sidebar unread dot

**Files:**
- Modify: `desktop/src/App.tsx:3030-3039`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Produces: Sidebar `unread` Map in `App.tsx` contains only non-current, non-running, non-awaiting threads with `v.unread === true`.

- [ ] **Step 1: Write the failing test in `App.test.tsx`**

In `desktop/src/App.test.tsx`, add a test inside `describe("App 灵动岛...", ...)` (near line 10574, where `ready()` and `notify()` are defined):

```tsx
  it("hides the sidebar unread blue dot while a background thread is running or awaiting approval", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    await ready();
    // 先把后台会话 t2 标记为有未读（模拟旧版残留水位），此时 idle 状态应可见蓝点。
    notify("turn/completed", {
      thread_id: "t2",
      turn_id: "turn-old",
      status: "completed",
      completed_at: 1000,
    });
    await waitFor(() => {
      expect(screen.getByLabelText("Unread")).toBeTruthy();
    });

    // t2 变为 running（模拟重启 auto-resume 正在续跑）后，侧栏蓝点必须隐藏。
    notify("thread/status/updated", {
      thread_id: "t2",
      status: "running",
    });
    await waitFor(() => {
      expect(screen.queryByLabelText("Unread")).toBeNull();
    });

    // awaiting_approval 状态同样不显示未读完成蓝点。
    notify("thread/status/updated", {
      thread_id: "t2",
      status: "awaiting_approval",
    });
    await waitFor(() => {
      expect(screen.queryByLabelText("Unread")).toBeNull();
    });

    // 回合真正结束回到 idle 后，未读蓝点应正常显示。
    notify("turn/completed", {
      thread_id: "t2",
      turn_id: "turn-done",
      status: "completed",
      completed_at: 2000,
    });
    await waitFor(() => {
      expect(screen.getByLabelText("Unread")).toBeTruthy();
    });
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `desktop/`):
```bash
npx vitest run src/App.test.tsx -t "hides the sidebar unread blue dot while a background thread is running or awaiting approval"
```
Expected: FAIL because the unread dot is rendered even while `t2` is `running` / `awaiting_approval`.

- [ ] **Step 3: Implement the minimal fix in `App.tsx`**

In `desktop/src/App.tsx`, update lines 3035-3036:
```ts
        if (
          !hideUnread &&
          v.unread &&
          v.status !== "running" &&
          v.status !== "awaiting_approval" &&
          t.thread_id !== sess.currentId
        )
          unread.set(t.thread_id, v.session.lastStatus ?? "completed");
```

- [ ] **Step 4: Run test to verify it passes**

Run (from `desktop/`):
```bash
npx vitest run src/App.test.tsx -t "hides the sidebar unread blue dot while a background thread is running"
```
Expected: PASS.

- [ ] **Step 5: Run full verification gates and commit**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast && just desktop-check
```
Expected: All Rust and desktop checks pass.

Commit:
```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "fix(desktop): hide sidebar unread dot for running and awaiting threads"
```
