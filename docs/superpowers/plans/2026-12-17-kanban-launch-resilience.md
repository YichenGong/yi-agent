# Kanban Launch Resilience Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate kanban cards getting stuck in `Running` with `thread_id: null` by moving slow `git worktree add` off the synchronous `driver/next` path (serialized background pre-build), rolling back confirmed undelivered `Launch` replies on IPC write failure, and expiring unacknowledged `Launch` actions to `NeedsYou` after timeout.

**Architecture:** Three independent resilience layers across `yi-agent-kanban-ipc` and `yi-agent-kanban-runner`: (1) `BoardService` gains an `async_worktree` mode (enabled in production `cli::run_daemon`, default `false` to preserve existing synchronous tests) that checks `Board::next_startable()` worktree readiness before claiming and spawns at most one background `ensure_worktree` thread at a time via `Arc<Mutex<Inner>>` + RAII guard; (2) `yi_agent_kanban_ipc::server::Dispatch` adds an `on_reply_write_failed` hook invoked by `serve_connection` on `write_all`/`flush` errors, wired in `QueryDispatch` to `BoardService::rollback_undelivered_launch` for `PendingKind::Launch` only; (3) `PendingAction` timestamps `(dispatched_at_tick, dispatched_at)` and `driver_step_with_loaded` runs `reap_expired_launches` between `consume_results` and `reconcile_leases` to transition stale unacknowledged `Launch` cards to `NeedsYou` and release their leases.

**Tech Stack:** Rust (`yi-agent-kanban-ipc`, `yi-agent-kanban-runner`, `serde_json`, `std::thread`, `std::sync::Arc`/`Mutex`, `std::time::{Duration, Instant}`).

---

## Global Constraints

- **Lock discipline (`service.rs`):** NEVER hold `BoardService::lock()` (`Inner`) while performing disk I/O (`persist::with_board`, `observation::*`, `merge_attempt::*`), dropping `Lease`/`MergeLock`, or spawning/running `git` subprocesses. Always `remove`/`take` OS handles into locals, `drop(inner)`, then drop handles outside the lock.
- **Scope boundary:** Rollback (`rollback_undelivered_launch`) and timeout reaping (`reap_expired_launches`) MUST apply strictly to `PendingKind::Launch`. NEVER touch `PendingKind::LaunchForMerge` or `PendingKind::ResumeForMerge` (protected by `merge.attempt.json`).
- **Backwards compatibility:** Keep `BoardService::new` default `async_worktree = false` so the 138 existing synchronous `next_launch`/`driver_step` unit tests continue to pass unmodified; enable `.with_async_worktree(true)` in `cli::run_daemon` and test it explicitly in dedicated unit tests.
- **Verification before merge:** Run `cargo fmt --all` and `just ci` in `yi-agent-rs/` before final commit.

---

### Task 1: Add `on_reply_write_failed` hook to `yi-agent-kanban-ipc`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/server.rs`

**Interfaces:**
- Produces: `Dispatch::on_reply_write_failed(&self, _method: &str, _reply: &Value) {}` (default no-op method on existing `pub trait Dispatch`).
- Consumes: Existing `respond_line` / `serve_connection` in `yi-agent-kanban-ipc/src/server.rs`.

- [ ] **Step 1: Write failing tests in `yi-agent-kanban-ipc/src/server.rs` for reply write failure callback**

Add unit tests in `#[cfg(test)] mod tests` of `yi-agent-rs/crates/yi-agent-kanban-ipc/src/server.rs`:

```rust
    #[test]
    fn on_reply_write_failed_fires_when_peer_closes_before_reply() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        use std::sync::{Arc, Barrier, Mutex};

        struct RecordingDispatch {
            barrier: Arc<Barrier>,
            failed: Arc<Mutex<Vec<(String, Value)>>>,
        }

        impl Dispatch for RecordingDispatch {
            fn dispatch(&self, method: &str, _params: &Value) -> Result<Value, String> {
                // 等待客户端关闭连接后再返回应答，确保 write_all 命中 EPIPE。
                self.barrier.wait();
                Ok(json!({ "method": method, "action": { "kind": "launch", "action_id": "act-1" } }))
            }

            fn on_reply_write_failed(&self, method: &str, reply: &Value) {
                self.failed
                    .lock()
                    .unwrap()
                    .push((method.to_string(), reply.clone()));
            }
        }

        let (server_stream, mut client_stream) = UnixStream::pair().unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let failed = Arc::new(Mutex::new(Vec::new()));
        let dispatch = RecordingDispatch {
            barrier: Arc::clone(&barrier),
            failed: Arc::clone(&failed),
        };

        let server_thread = std::thread::spawn(move || serve_connection(&dispatch, server_stream));

        client_stream
            .write_all(br#"{"type":"plugin.query","method":"driver/next","params":{}}"#)
            .unwrap();
        client_stream.write_all(b"\n").unwrap();
        client_stream.flush().unwrap();
        // 立刻关闭客户端，让服务端在 write_all 时必然 EPIPE。
        drop(client_stream);
        barrier.wait();

        let result = server_thread.join().unwrap();
        assert!(result.is_err(), "expected broken pipe error");
        let recorded = failed.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "driver/next");
        assert_eq!(recorded[0].1["action"]["action_id"], "act-1");
    }

    #[test]
    fn on_reply_write_failed_does_not_fire_on_success_or_error_reply() {
        use std::io::{BufRead, Write};
        use std::os::unix::net::UnixStream;
        use std::sync::{Arc, Barrier, Mutex};

        struct RecordingDispatch {
            barrier: Option<Arc<Barrier>>,
            fail_dispatch: bool,
            failed: Arc<Mutex<Vec<(String, Value)>>>,
        }

        impl Dispatch for RecordingDispatch {
            fn dispatch(&self, _method: &str, _params: &Value) -> Result<Value, String> {
                if let Some(barrier) = &self.barrier {
                    barrier.wait();
                }
                if self.fail_dispatch {
                    Err("boom".into())
                } else {
                    Ok(json!({ "ok": true }))
                }
            }

            fn on_reply_write_failed(&self, method: &str, reply: &Value) {
                self.failed
                    .lock()
                    .unwrap()
                    .push((method.to_string(), reply.clone()));
            }
        }

        // Case 1: 正常写回成功，不触发回调。
        let (server_stream, mut client_stream) = UnixStream::pair().unwrap();
        let failed = Arc::new(Mutex::new(Vec::new()));
        let dispatch = RecordingDispatch {
            barrier: None,
            fail_dispatch: false,
            failed: Arc::clone(&failed),
        };
        let server_thread = std::thread::spawn(move || serve_connection(&dispatch, server_stream));
        client_stream
            .write_all(br#"{"type":"plugin.query","method":"board/list","params":{}}"#)
            .unwrap();
        client_stream.write_all(b"\n").unwrap();
        let mut reader = BufReader::new(client_stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(server_thread.join().unwrap().is_ok());
        assert!(failed.lock().unwrap().is_empty());

        // Case 2: dispatch 返回 Err，即便对端关闭也不触发回调。
        let (server_stream, mut client_stream) = UnixStream::pair().unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let dispatch = RecordingDispatch {
            barrier: Some(Arc::clone(&barrier)),
            fail_dispatch: true,
            failed: Arc::clone(&failed),
        };
        let server_thread = std::thread::spawn(move || serve_connection(&dispatch, server_stream));
        client_stream
            .write_all(br#"{"type":"plugin.query","method":"driver/next","params":{}}"#)
            .unwrap();
        client_stream.write_all(b"\n").unwrap();
        drop(client_stream);
        barrier.wait();
        assert!(server_thread.join().unwrap().is_err());
        assert!(failed.lock().unwrap().is_empty());
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-kanban-ipc --lib on_reply_write_failed
```
Expected: compile error (`method on_reply_write_failed is not a member of trait Dispatch`).

- [ ] **Step 3: Implement `on_reply_write_failed` and `evaluate_line` in `yi-agent-kanban-ipc/src/server.rs`**

1. Extend `pub trait Dispatch`:
```rust
pub trait Dispatch: Send + Sync {
    fn dispatch(&self, method: &str, params: &Value) -> Result<Value, String>;

    /// 应答写回对端 socket 或 flush 失败时调用（仅当 `dispatch` 返回 `Ok(reply)`）。
    /// 默认空实现，供需要回滚已落账未送达动作的调用方覆写。
    fn on_reply_write_failed(&self, _method: &str, _reply: &Value) {}
}
```
2. Add internal `EvaluatedReply` and `evaluate_line`:
```rust
struct EvaluatedReply {
    frame: Vec<u8>,
    ok_outcome: Option<(String, Value)>,
}

fn evaluate_line<D: Dispatch>(dispatch: &D, line: &[u8]) -> EvaluatedReply {
    let err = |msg: &str| EvaluatedReply {
        frame: error_frame(msg),
        ok_outcome: None,
    };
    let body = line.strip_suffix(b"\n").unwrap_or(line);
    if body.len() > MAX_FRAME_BYTES {
        return err("query frame is too large");
    }
    let request: Value = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => return err(&format!("malformed query frame: {error}")),
    };
    if request.get("type").and_then(Value::as_str) != Some("plugin.query") {
        return err("expected a `plugin.query` frame");
    }
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return err("query is missing its `method`");
    };
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    match dispatch.dispatch(method, &params) {
        Ok(value) => EvaluatedReply {
            frame: frame(&json!({ "type": "plugin.result", "value": value })),
            ok_outcome: Some((method.to_string(), value)),
        },
        Err(error) => err(&error),
    }
}

/// 处理一条请求行，回一行应答。纯函数，测试不必起 socket。
pub fn respond_line<D: Dispatch>(dispatch: &D, line: &[u8]) -> Vec<u8> {
    evaluate_line(dispatch, line).frame
}
```
3. Update `serve_connection`:
```rust
    let mut stream = stream;
    let evaluated = evaluate_line(dispatch, &line);
    let write_result = stream.write_all(&evaluated.frame).and_then(|()| stream.flush());
    if let Err(error) = write_result {
        if let Some((method, reply)) = evaluated.ok_outcome {
            dispatch.on_reply_write_failed(&method, &reply);
        }
        return Err(error);
    }
    Ok(())
```

- [ ] **Step 4: Run tests to verify pass**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-kanban-ipc
```
Expected: all tests in `yi-agent-kanban-ipc` pass.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-ipc/src/server.rs
git commit -m "feat(kanban-ipc): notify Dispatch when reply write fails"
```

---

### Task 2: Roll back undelivered `Launch` actions on IPC write failure

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`

**Interfaces:**
- Produces: `BoardService::rollback_undelivered_launch(&self, action_id: &str)`
- Consumes: `yi_agent_kanban_ipc::server::Dispatch::on_reply_write_failed` (Task 1)

- [ ] **Step 1: Write failing unit tests in `service.rs`**

Add unit tests in `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` (`mod tests`):

```rust
    #[test]
    fn rollback_undelivered_launch_requeues_card_and_releases_lease() {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_git(dir.path());
        let service = service_with_card(&project);
        one_slot_only(&service);

        let action = launched(&service);
        let action_id = match action {
            DriverAction::Launch { action_id, .. } => action_id,
            other => panic!("expected Launch, got {other:?}"),
        };

        // 此时卡片处于 Running 且无 thread_id，唯一槽位被占用。
        assert_eq!(
            persist::read_board(&service.state_dir)
                .get(&CardId::new("card-1"))
                .unwrap()
                .state,
            CardState::Running
        );

        service.rollback_undelivered_launch(&action_id);

        let card = persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .clone();
        assert_eq!(card.state, CardState::Queued);
        assert!(card.thread_id.is_none());
        assert!(service.lock().pending_actions.is_empty());
        assert!(service.lock().leases.is_empty());

        // 下一拍可以重新认领同一张卡，说明租约和状态都干净恢复。
        let retry = launched(&service);
        assert!(matches!(retry, DriverAction::Launch { card_id, .. } if card_id == "card-1"));
    }

    #[test]
    fn rollback_undelivered_launch_ignores_merge_actions_and_already_bound_cards() {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_git(dir.path());
        let service = service_with_card(&project);

        // 1) Merge 类 pending action 绝不被 rollback 碰。
        service.remember_pending(
            "act-merge-1",
            &CardId::new("card-1"),
            PendingKind::LaunchForMerge,
        );
        service.rollback_undelivered_launch("act-merge-1");
        assert!(
            service.lock().pending_actions.contains_key("act-merge-1"),
            "LaunchForMerge must not be rolled back by launch IPC failure handler"
        );

        // 2) 已经绑定了 thread_id 的 Running 卡不被退回 Queued。
        let action = launched(&service);
        let action_id = match action {
            DriverAction::Launch { action_id, .. } => action_id,
            other => panic!("expected Launch, got {other:?}"),
        };
        service.mark_running("card-1", "thread-already-bound").unwrap();
        service.rollback_undelivered_launch(&action_id);
        let card = persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .clone();
        assert_eq!(card.state, CardState::Running);
        assert_eq!(card.thread_id.as_deref(), Some("thread-already-bound"));
    }
```

- [ ] **Step 2: Run tests to verify failure**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib rollback_undelivered_launch
```
Expected: compile error (`no method named rollback_undelivered_launch`).

- [ ] **Step 3: Implement `BoardService::rollback_undelivered_launch` and wire `QueryDispatch::on_reply_write_failed`**

1. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`, add method on `BoardService`:

```rust
    /// 当 `driver/next` 返回的 `Launch` 动作在 IPC 写回阶段失败（如 `Broken pipe`）
    /// 时调用：此时 100% 确定宿主没有收到该动作、没有创建会话，因此安全回滚到 `Queued`
    /// 并立即释放并发租约。
    ///
    /// 严格限定于普通实现卡的 `PendingKind::Launch`；合并动作由 `merge.attempt.json`
    /// 独立兜底，绝不在此处回滚。
    pub fn rollback_undelivered_launch(&self, action_id: &str) {
        let (card_id, lease) = {
            let mut inner = self.lock();
            let is_plain_launch = inner
                .pending_actions
                .get(action_id)
                .is_some_and(|pending| pending.kind == PendingKind::Launch);
            if !is_plain_launch {
                return;
            }
            let Some(pending) = inner.pending_actions.remove(action_id) else {
                return;
            };
            let lease = inner.leases.remove(&pending.card_id);
            (pending.card_id, lease)
        };
        // 锁外释放文件锁租约。
        drop(lease);

        let rolled_back = persist::with_board(&self.state_dir, |board| {
            let Some(card) = board.get(&card_id) else {
                return Ok(false);
            };
            let unbound = card
                .thread_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .is_none();
            if card.state != CardState::Running || !unbound {
                return Ok(false);
            }
            board
                .transition(&card_id, CardState::Queued)
                .map_err(|error| error.to_string())?;
            let _ = board.set_detail(&card_id, None);
            Ok(true)
        });
        match rolled_back {
            Ok(true) => eprintln!(
                "yi-agent kanban: rolled back undelivered launch {action_id} for {} to queued",
                card_id.0
            ),
            Ok(false) => {}
            Err(error) => eprintln!(
                "yi-agent kanban: failed to roll back undelivered launch {action_id} for {}: {error}",
                card_id.0
            ),
        }
    }
```

2. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`, implement `on_reply_write_failed` on `impl yi_agent_kanban_ipc::server::Dispatch for QueryDispatch`:

```rust
    fn on_reply_write_failed(&self, method: &str, reply: &serde_json::Value) {
        if method != "driver/next" {
            return;
        }
        let Some(action) = reply.get("action") else {
            return;
        };
        if action.get("kind").and_then(serde_json::Value::as_str) != Some("launch") {
            return;
        }
        if let Some(action_id) = action.get("action_id").and_then(serde_json::Value::as_str) {
            self.service.rollback_undelivered_launch(action_id);
        }
    }
```

- [ ] **Step 4: Run tests to verify pass**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib rollback_undelivered_launch
```
Expected: both tests pass.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs
git commit -m "feat(kanban-runner): roll back undelivered launch on IPC write failure"
```

---

### Task 3: Expire unacknowledged `Launch` actions to `NeedsYou` after timeout

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`

**Interfaces:**
- Produces:
  - `BoardService::with_launch_ack_timeout(self, timeout: std::time::Duration) -> Self`
  - `const DEFAULT_LAUNCH_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);`
  - `const LAUNCH_ACK_MIN_TICKS: u64 = 3;`
  - `PendingAction` fields `dispatched_at_tick: u64`, `dispatched_at: std::time::Instant`
  - `BoardService::reap_expired_launches(&self, tick_seq: u64, now: std::time::Instant)`

- [ ] **Step 1: Write failing unit tests in `service.rs`**

Add unit tests in `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` (`mod tests`):

```rust
    #[test]
    fn unacknowledged_launch_transitions_to_needs_you_and_releases_lease_after_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_git(dir.path());
        let service = service_with_card(&project)
            .with_launch_ack_timeout(std::time::Duration::from_millis(20));
        one_slot_only(&service);

        let action = launched(&service);
        assert!(matches!(action, DriverAction::Launch { .. }));

        // 等待超过 20ms，但前 2 拍（不足 3 拍）不应触发超时回收。
        std::thread::sleep(std::time::Duration::from_millis(30));
        service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
        assert_eq!(
            persist::read_board(&service.state_dir)
                .get(&CardId::new("card-1"))
                .unwrap()
                .state,
            CardState::Running
        );
        service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
        assert_eq!(
            persist::read_board(&service.state_dir)
                .get(&CardId::new("card-1"))
                .unwrap()
                .state,
            CardState::Running
        );

        // 第 3 拍（且已超 20ms）：转 NeedsYou、写 detail、释放租约。
        service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
        let card = persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .clone();
        assert_eq!(card.state, CardState::NeedsYou);
        assert!(
            card.detail
                .as_deref()
                .is_some_and(|d| d.contains("no acknowledgement from host")),
            "unexpected detail: {:?}",
            card.detail
        );
        assert!(service.lock().pending_actions.is_empty());
        assert!(service.lock().leases.is_empty());
    }

    #[test]
    fn launch_result_arriving_on_expiry_tick_is_consumed_instead_of_expired() {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_git(dir.path());
        let service = service_with_card(&project)
            .with_launch_ack_timeout(std::time::Duration::from_millis(10));
        one_slot_only(&service);

        let action_id = match launched(&service) {
            DriverAction::Launch { action_id, .. } => action_id,
            other => panic!("expected Launch, got {other:?}"),
        };

        std::thread::sleep(std::time::Duration::from_millis(20));
        service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
        service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();

        // 第 3 拍刚好带回成功回报：consume_results 先于 reap_expired_launches，必须正常绑定。
        let result = DriverResult {
            action_id,
            ok: true,
            thread_id: Some("thread-just-in-time".to_string()),
            error: None,
            error_code: None,
        };
        service
            .driver_step(&[], &[result], Some(1), &no_caps())
            .unwrap();
        let card = persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .clone();
        assert_eq!(card.state, CardState::Running);
        assert_eq!(card.thread_id.as_deref(), Some("thread-just-in-time"));
    }
```

- [ ] **Step 2: Run tests to verify failure**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib unacknowledged_launch_transitions_to_needs_you
```
Expected: compile error (`no method named with_launch_ack_timeout`).

- [ ] **Step 3: Implement `PendingAction` timestamps and `reap_expired_launches` in `service.rs`**

1. Add constants near `PendingAction`:
```rust
/// 派发普通 `Launch` 后等待宿主回报的最短墙钟窗口。
const DEFAULT_LAUNCH_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// 派发普通 `Launch` 后至少经过多少个 driver tick 才允许判超时，避免单拍阻塞误杀。
const LAUNCH_ACK_MIN_TICKS: u64 = 3;
```
2. Extend `PendingAction`:
```rust
struct PendingAction {
    card_id: CardId,
    kind: PendingKind,
    resume: Option<ResumeLedger>,
    dispatched_at_tick: u64,
    dispatched_at: std::time::Instant,
}
```
3. Add `launch_ack_timeout: std::time::Duration` to `BoardService` (initialized to `DEFAULT_LAUNCH_ACK_TIMEOUT` in `BoardService::new`), plus builder:
```rust
    pub fn with_launch_ack_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.launch_ack_timeout = timeout;
        self
    }
```
4. Update `remember_pending` and all `PendingAction { ... }` initializers (`remember_pending_with_resume`, `dispatch_resume`, etc.) to record `dispatched_at_tick: inner.driver_tick_seq` and `dispatched_at: std::time::Instant::now()`.
5. Add `reap_expired_launches`:
```rust
    /// 回收长时间未收到宿主回报的普通 `Launch` 动作（不确定宿主是否已创建会话）。
    ///
    /// 必须在 `consume_results` 之后、`reconcile_leases` 之前调用：
    /// - 恰好在本拍到达的合法回报已被正常消费，不会误杀；
    /// - 摘除 `pending_actions` 并把卡片转入 `NeedsYou` 后，随后的 `reconcile_leases`
    ///   会自动释放该卡占用的全局并发租约。
    fn reap_expired_launches(&self, tick_seq: u64, now: std::time::Instant) {
        let expired: Vec<(String, CardId, u64, u64)> = {
            let mut inner = self.lock();
            let keys: Vec<String> = inner
                .pending_actions
                .iter()
                .filter_map(|(action_id, pending)| {
                    if pending.kind != PendingKind::Launch {
                        return None;
                    }
                    let elapsed_ticks = tick_seq.saturating_sub(pending.dispatched_at_tick);
                    let elapsed_time = now.saturating_duration_since(pending.dispatched_at);
                    if elapsed_ticks >= LAUNCH_ACK_MIN_TICKS
                        && elapsed_time >= self.launch_ack_timeout
                    {
                        Some(action_id.clone())
                    } else {
                        None
                    }
                })
                .collect();
            keys.into_iter()
                .filter_map(|action_id| {
                    inner.pending_actions.remove(&action_id).map(|pending| {
                        let ticks = tick_seq.saturating_sub(pending.dispatched_at_tick);
                        let secs = now.saturating_duration_since(pending.dispatched_at).as_secs();
                        (action_id, pending.card_id, ticks, secs)
                    })
                })
                .collect()
        };

        for (action_id, card_id, ticks, secs) in expired {
            let reason = format!(
                "launch action {action_id} received no acknowledgement from host after \
                 {ticks} ticks ({secs}s); cannot confirm whether a session was started — \
                 inspect and re-queue manually"
            );
            let transitioned = persist::with_board(&self.state_dir, |board| {
                let Some(card) = board.get(&card_id) else {
                    return Ok(false);
                };
                let unbound = card
                    .thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .is_none();
                if card.state != CardState::Running || !unbound {
                    return Ok(false);
                }
                board
                    .transition(&card_id, CardState::NeedsYou)
                    .map_err(|error| error.to_string())?;
                board
                    .set_detail(&card_id, Some(reason.clone()))
                    .map_err(|error| error.to_string())?;
                Ok(true)
            });
            match transitioned {
                Ok(true) => eprintln!(
                    "yi-agent kanban: expired unacknowledged launch {action_id} for {} -> needs_you",
                    card_id.0
                ),
                Ok(false) => {}
                Err(error) => eprintln!(
                    "yi-agent kanban: failed to expire launch {action_id} for {}: {error}",
                    card_id.0
                ),
            }
        }
    }
```
6. Call `self.reap_expired_launches(tick_seq, std::time::Instant::now());` in `driver_step_with_loaded` right after `let settled_merge = self.consume_results(results);` and before `self.reconcile_leases(limit);`.

- [ ] **Step 4: Run tests to verify pass**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib unacknowledged_launch_transitions_to_needs_you && cargo test -p yi-agent-kanban-runner --lib launch_result_arriving_on_expiry_tick
```
Expected: both tests pass.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "feat(kanban-runner): expire unacknowledged launch actions to needs_you"
```

---

### Task 4: Serialized background worktree pre-build in `BoardService::next_launch`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`

**Interfaces:**
- Produces:
  - `BoardService::with_async_worktree(self, enabled: bool) -> Self`
  - `Inner.worktree_prep: Option<WorktreePrep>` protected by `Arc<Mutex<Inner>>`
- Consumes: `yi_agent_kanban_core::board::Board::next_startable`, `crate::worktree::{worktree_path, ensure_worktree, slugify}`

- [ ] **Step 1: Write failing unit tests in `service.rs`**

Add unit tests in `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` (`mod tests`):

```rust
    #[test]
    fn async_worktree_returns_none_while_preparing_then_launches_once_ready() {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_git(dir.path());
        let service = service_with_card(&project).with_async_worktree(true);
        one_slot_only(&service);

        // 第一拍：worktree 尚未就绪 -> 返回 None，卡片保持 Queued，不占租约。
        let first = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
        assert!(first.is_none(), "first tick should trigger background prep and return None");
        let card = persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .clone();
        assert_eq!(card.state, CardState::Queued);
        assert!(service.lock().leases.is_empty());

        // 等待后台建树完成。
        let target = crate::worktree::worktree_path(&project, &CardId::new("card-1"));
        assert!(
            wait_until(|| target.join(".git").exists() && service.lock().worktree_prep.is_none()),
            "background worktree prep should finish"
        );

        // 下一拍：worktree 已就绪 -> 立刻认领并返回 Launch。
        let second = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
        assert!(matches!(second, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-1"));
    }

    #[test]
    fn async_worktree_prepares_one_card_at_a_time_for_multiple_queued_cards() {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_git(dir.path());
        let service = service_with_card(&project).with_async_worktree(true);
        peak_of(&service, 2);

        // 追加第二张排队卡。
        persist::with_board(&service.state_dir, |board| {
            board.enqueue(
                CardId::new("card-2"),
                PathBuf::from("b.spec.md"),
                PathBuf::from("b.plan.md"),
                at(),
            );
            Ok(())
        })
        .unwrap();

        // 连续触发两拍：第一张在准备时绝不并发为第二张建树。
        assert!(service.driver_step(&[], &[], Some(0), &no_caps()).unwrap().is_none());
        let target1 = crate::worktree::worktree_path(&project, &CardId::new("card-1"));
        let target2 = crate::worktree::worktree_path(&project, &CardId::new("card-2"));
        assert!(
            wait_until(|| target1.join(".git").exists() && service.lock().worktree_prep.is_none()),
            "card-1 worktree should finish first"
        );

        // card-1 启动成功。
        let first = service.driver_step(&[], &[], Some(0), &no_caps()).unwrap();
        assert!(matches!(first, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-1"));

        // 下一拍为 card-2 触发后台建树。
        assert!(service.driver_step(&[], &[], Some(1), &no_caps()).unwrap().is_none());
        assert!(
            wait_until(|| target2.join(".git").exists() && service.lock().worktree_prep.is_none()),
            "card-2 worktree should finish next"
        );
        let second = service.driver_step(&[], &[], Some(1), &no_caps()).unwrap();
        assert!(matches!(second, Some(DriverAction::Launch { card_id, .. }) if card_id == "card-2"));
    }

    #[test]
    fn async_worktree_failure_marks_queued_card_failed_with_detail() {
        let dir = tempfile::tempdir().unwrap();
        // 刻意不初始化 git 仓库，使 ensure_worktree 必然失败。
        let service = service_with_card(dir.path()).with_async_worktree(true);
        one_slot_only(&service);

        assert!(service.driver_step(&[], &[], Some(0), &no_caps()).unwrap().is_none());
        assert!(
            wait_until(|| {
                service.lock().worktree_prep.is_none()
                    && persist::read_board(&service.state_dir)
                        .get(&CardId::new("card-1"))
                        .is_some_and(|c| c.state == CardState::Failed)
            }),
            "failed background worktree prep should mark queued card Failed"
        );
        let card = persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .clone();
        assert!(card
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("worktree for card-1 failed")));
    }
```

- [ ] **Step 2: Run tests to verify failure**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib async_worktree_
```
Expected: compile error (`no method named with_async_worktree`).

- [ ] **Step 3: Implement background serialized worktree pre-build in `service.rs` and enable in `cli.rs`**

1. Change `BoardService.inner` from `Mutex<Inner>` to `Arc<Mutex<Inner>>` (in `service.rs`, `self.lock()` stays `self.inner.lock().unwrap_or_else(...)`).
2. Add `async_worktree: bool` to `BoardService` (default `false` in `BoardService::new`), plus:
```rust
    pub fn with_async_worktree(mut self, enabled: bool) -> Self {
        self.async_worktree = enabled;
        self
    }
```
3. Add `WorktreePrep` and `WorktreePrepGuard` + `worktree_prep: Option<WorktreePrep>` in `Inner`:
```rust
struct WorktreePrep {
    card_id: CardId,
}

/// 保证后台预建线程无论正常返回还是 panic 都能清空 `worktree_prep` 槽位。
struct WorktreePrepGuard {
    inner: std::sync::Arc<Mutex<Inner>>,
    card_id: CardId,
}

impl Drop for WorktreePrepGuard {
    fn drop(&mut self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner
            .worktree_prep
            .as_ref()
            .is_some_and(|prep| prep.card_id == self.card_id)
        {
            inner.worktree_prep = None;
        }
    }
}
```
4. Add helper `BoardService::ensure_head_worktree_ready_async(&self) -> Result<bool, String>`:
```rust
    /// 检查队首实现卡的 worktree 是否已就绪；若未就绪则触发单通道后台预建并返回 `Ok(false)`。
    ///
    /// 返回 `Ok(true)` 表示可以进入同步认领（队空、独立合并卡或目标 worktree 已存在）。
    /// 整个过程**不修改卡片状态、不占租约**，避免把耗时的 `git worktree add` 放在
    /// `driver/next` 的 3 秒超时路径里。
    fn ensure_head_worktree_ready_async(&self) -> Result<bool, String> {
        let candidate: Option<CardId> = persist::with_board(&self.state_dir, |board| {
            let Some(card_id) = board.next_startable() else {
                return Ok(None);
            };
            let is_merge = board
                .get(&card_id)
                .is_some_and(|card| card.kind == CardKind::Merge);
            if is_merge {
                return Ok(None);
            }
            Ok(Some(card_id))
        })?;
        let Some(card_id) = candidate else {
            return Ok(true);
        };

        let target = crate::worktree::worktree_path(&self.project_root, &card_id);
        if target.join(".git").exists() {
            return Ok(true);
        }

        // 严格单通道串行：已有任意后台建树在跑，本拍直接等下一拍，避免多条
        // `git worktree add` 并发抢 `.git/index.lock`。
        {
            let mut inner = self.lock();
            if inner.worktree_prep.is_some() {
                return Ok(false);
            }
            inner.worktree_prep = Some(WorktreePrep {
                card_id: card_id.clone(),
            });
        }

        let inner = std::sync::Arc::clone(&self.inner);
        let project_root = self.project_root.clone();
        let state_dir = self.state_dir.clone();
        let branch = format!("kanban/{}", slugify(&card_id));
        let spawn_result = std::thread::Builder::new()
            .name(format!("kanban-wt-{}", slugify(&card_id)))
            .spawn(move || {
                let _guard = WorktreePrepGuard {
                    inner,
                    card_id: card_id.clone(),
                };
                if let Err(error) = ensure_worktree(&project_root, &card_id, &branch) {
                    let reason = format!("worktree for {} failed: {error}", card_id);
                    let _ = persist::with_board(&state_dir, |board| {
                        // 仅当卡片仍处于 Queued 时标 Failed，避免覆盖期间人工操作。
                        if board
                            .get(&card_id)
                            .is_some_and(|card| card.state == CardState::Queued)
                        {
                            let _ = board.transition(&card_id, CardState::Failed);
                            let _ = board.set_detail(&card_id, Some(reason.clone()));
                        }
                        Ok(())
                    });
                    eprintln!("yi-agent kanban: background {reason}");
                }
            });

        if let Err(error) = spawn_result {
            let mut inner = self.lock();
            if inner
                .worktree_prep
                .as_ref()
                .is_some_and(|prep| prep.card_id == card_id)
            {
                inner.worktree_prep = None;
            }
            return Err(format!(
                "could not spawn background worktree builder for {}: {error}",
                card_id.0
            ));
        }

        Ok(false)
    }
```
5. In `BoardService::next_launch`, right after `self.reconcile_leases(limit as u16);` and **before** `lease::acquire_in(dir, limit)`:
```rust
        if self.async_worktree && !self.ensure_head_worktree_ready_async()? {
            return Ok(None);
        }
```
6. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs` (`run_daemon`, around line 1885), enable async worktree on the production `BoardService`:
```rust
    let service = Arc::new(
        BoardService::new(args.state_dir.clone(), args.project_root.clone(), None)
            .with_managed(managed)
            .with_async_worktree(true),
    );
```

- [ ] **Step 4: Run tests to verify pass**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-kanban-runner
```
Expected: all existing and new tests in `yi-agent-kanban-runner` pass.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs
git commit -m "feat(kanban-runner): pre-build card worktree asynchronously off driver/next"
```

---

### Task 5: Full verification and project documentation check

**Files:**
- Verify: `yi-agent-rs/` workspace formatting, lints, and full CI gate.

- [ ] **Step 1: Format code and run full CI gate**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: all 24 CI checks pass with exit code 0.

- [ ] **Step 2: Verify git status and commit history**

Run:
```bash
git status && git log --oneline -5
```
Expected: clean working tree with clean conventional commits on the feature branch.
