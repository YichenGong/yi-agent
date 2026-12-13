# App-Server Local Backpressure and Bounded Shutdown Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate false-positive `local` stdio disconnects under transient outbound queue saturation and guarantee bounded `app-server` process exit when stdin/stdout is stalled.

**Architecture:** Convert `Broadcaster::broadcast_required` from nonblocking `try_send` to concurrent bounded-timeout async admission (`REQUIRED_SEND_TIMEOUT = 10s`, with a testable `_with_timeout` helper) so transient queue spikes drain instead of killing all live sessions while truly stalled consumers still disconnect for recovery. Pair this with a bounded 2-second stdout pump drain in `scoped.rs` and an explicit 2-second `Runtime::shutdown_timeout` in `run_app_server` (`main.rs`) so blocked `tokio::io::stdin()` threads cannot stall process exit.

**Tech Stack:** Rust, Tokio (`mpsc`, `time::timeout`, `runtime::Runtime::shutdown_timeout`), `futures::future::join_all`, `tracing`, `just` / `cargo nextest`.

## Global Constraints

- Follow the worktree workflow: never modify or commit directly on `main`.
- Keep `CLIENT_QUEUE = 256` unchanged; do not split outbound queues into dual channels; keep `broadcast_for` (deltas) nonblocking and `Feed` subscription filtering unchanged.
- No real LLM calls in any test.
- Do not deploy or restart the currently running desktop App.
- Run `cargo fmt --all` and `just ci` in `yi-agent-rs/` before final commit and after merge.
- Update `docs/project-management/yi-agent-app-server.md` and `docs/project-management/README.md` with verifiable completion criteria in the same PR/commit set.

---

### Task 1: Convert `Broadcaster::broadcast_required` to Bounded Async Backpressure

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs:15-20`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs:155-165`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs:294-312`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs:785-845`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/rpc_io.rs:197-210`

**Interfaces:**
- Produces in `yi_agent_app_server::broadcast::Broadcaster`:
  - `pub const REQUIRED_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);` (or private constant with `pub async fn broadcast_required(&self, key: Option<&str>, frame: Value)` and `pub async fn broadcast_required_with_timeout(&self, key: Option<&str>, frame: Value, timeout: std::time::Duration)`).
- Consumes in `yi_agent_app_server::server::rpc_io::write_notification`:
  - `hub.broadcast_required(key, frame).await;`

- [ ] **Step 1: Write failing unit tests in `broadcast.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs`, inside `mod tests`, add four new tests right after `required_content_preserves_subscription_filtering`:

```rust
    #[tokio::test]
    async fn broadcast_required_waits_for_backpressure_and_delivers_when_drained() {
        for reliable in [true, false] {
            let hub = Arc::new(Broadcaster::new());
            let id = if reliable {
                ClientId::local()
            } else {
                ClientId::ws(uuid::Uuid::new_v4())
            };
            let mut rx = if reliable {
                hub.register_reliable(id.clone())
            } else {
                hub.register(id.clone())
            };
            for n in 0..CLIENT_QUEUE {
                hub.broadcast(serde_json::json!({"n": n}));
            }

            let hub_send = Arc::clone(&hub);
            let send_task = tokio::spawn(async move {
                hub_send
                    .broadcast_required_with_timeout(
                        Some("t1"),
                        serde_json::json!({"method": "item/completed", "final": true}),
                        Duration::from_secs(2),
                    )
                    .await;
            });

            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut found = false;
            for _ in 0..(CLIENT_QUEUE + 1) {
                let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                    .await
                    .expect("rx recv timed out")
                    .expect("rx closed unexpectedly");
                if frame["method"] == "item/completed" {
                    found = true;
                    break;
                }
            }
            send_task.await.unwrap();
            assert!(found, "required frame must be delivered once queue drains");
            assert!(
                hub.is_connected(&id),
                "client must remain connected after transient backpressure (reliable={reliable})"
            );
        }
    }

    #[tokio::test]
    async fn broadcast_required_disconnects_on_timeout_when_stalled() {
        for reliable in [true, false] {
            let hub = Broadcaster::new();
            let id = if reliable {
                ClientId::local()
            } else {
                ClientId::ws(uuid::Uuid::new_v4())
            };
            let _rx = if reliable {
                hub.register_reliable(id.clone())
            } else {
                hub.register(id.clone())
            };
            for n in 0..CLIENT_QUEUE {
                hub.broadcast(serde_json::json!({"n": n}));
            }

            let started = std::time::Instant::now();
            hub.broadcast_required_with_timeout(
                Some("t1"),
                serde_json::json!({"method": "item/completed"}),
                Duration::from_millis(50),
            )
            .await;

            assert!(
                started.elapsed() < Duration::from_secs(2),
                "stalled required broadcast must respect timeout budget"
            );
            assert!(
                !hub.is_connected(&id),
                "persistently stalled client must be disconnected for recovery (reliable={reliable})"
            );
        }
    }

    #[tokio::test]
    async fn broadcast_required_disconnects_immediately_when_receiver_closed() {
        let hub = Broadcaster::new();
        let id = ClientId::local();
        let rx = hub.register_reliable(id.clone());
        drop(rx);

        let started = std::time::Instant::now();
        hub.broadcast_required(Some("t1"), serde_json::json!({"method": "item/completed"}))
            .await;

        assert!(
            started.elapsed() < Duration::from_millis(500),
            "closed receiver must disconnect immediately without waiting for timeout"
        );
        assert!(!hub.is_connected(&id));
    }

    #[tokio::test]
    async fn broadcast_required_does_not_evict_reconnected_same_id() {
        let hub = Arc::new(Broadcaster::new());
        let id = ClientId::local();
        let _old_rx = hub.register_reliable(id.clone());
        for n in 0..CLIENT_QUEUE {
            hub.broadcast(serde_json::json!({"n": n}));
        }

        let hub_send = Arc::clone(&hub);
        let send_task = tokio::spawn(async move {
            hub_send
                .broadcast_required_with_timeout(
                    Some("t1"),
                    serde_json::json!({"method": "item/completed"}),
                    Duration::from_millis(100),
                )
                .await;
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        let _new_rx = hub.register_reliable(id.clone());

        send_task.await.unwrap();
        assert!(
            hub.is_connected(&id),
            "timeout on old channel must not evict a re-registered connection with the same id"
        );
    }
```

Also inspect lines 780-845 of `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs` and update `required_content_preserves_subscription_filtering` to `.await` `hub.broadcast_required(...)`, and update the existing full-queue test (lines 785-824) so it drains `rx` after a short delay (or uses `broadcast_required_with_timeout` with a short timeout when testing the stall path) so unit tests do not sleep 10 seconds.

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(broadcast_required_)'
```
Expected: FAIL to compile because `broadcast_required_with_timeout` does not exist and `broadcast_required` is not `async`.

- [ ] **Step 3: Implement bounded async `broadcast_required` and wire `rpc_io.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs`:
1. Near `WS_SEND_TIMEOUT` (line 18), add:
```rust
/// 必达内容帧（`ItemStarted` / `ItemCompleted` 等）等待出口腾出空位的上限；
/// 瞬时拥塞走背压排队，超过预算仍无法入队则断开该客户端触发重连恢复。
const REQUIRED_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
```
2. Update the doc comment on `register_reliable` (lines 156-163) to state that `broadcast_required` applies bounded backpressure before disconnecting a persistently stalled client.
3. Replace `broadcast_required` (lines 294-311) with:
```rust
    /// Final material cannot be dropped while pretending the connection is healthy.
    /// Admission waits up to [`REQUIRED_SEND_TIMEOUT`] for outbound backpressure to
    /// clear, and disconnects only clients that stay stalled past the budget or whose
    /// channel is already closed. Follows the same subscription scope as deltas.
    pub async fn broadcast_required(&self, key: Option<&str>, frame: Value) {
        self.broadcast_required_with_timeout(key, frame, REQUIRED_SEND_TIMEOUT)
            .await;
    }

    /// Testable bounded-timeout implementation of [`Self::broadcast_required`].
    pub async fn broadcast_required_with_timeout(
        &self,
        key: Option<&str>,
        frame: Value,
        timeout: std::time::Duration,
    ) {
        let targets: Vec<(ClientId, mpsc::Sender<Value>)> = {
            let guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
            guard
                .iter()
                .filter(|(_, c)| c.feed.accepts(key))
                .map(|(id, c)| (id.clone(), c.tx.clone()))
                .collect()
        };
        let results = futures::future::join_all(targets.into_iter().map(|(id, tx)| {
            let frame = frame.clone();
            async move {
                let failure = match tokio::time::timeout(timeout, tx.send(frame)).await {
                    Ok(Ok(())) => None,
                    Ok(Err(_)) => Some("closed"),
                    Err(_) => Some("timeout"),
                };
                (id, tx, failure)
            }
        }))
        .await;

        let mut guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        for (id, tx, failure) in results {
            let Some(reason) = failure else {
                continue;
            };
            if guard.get(&id).is_some_and(|c| c.tx.same_channel(&tx)) {
                guard.remove(&id);
                tracing::warn!(
                    client = id.as_str(),
                    reason,
                    timeout_ms = timeout.as_millis() as u64,
                    "final material not admitted; disconnecting for recovery"
                );
            }
        }
    }
```
4. In `yi-agent-rs/crates/yi-agent-app-server/src/server/rpc_io.rs:206`, change:
```rust
        hub.broadcast_required(key, frame);
```
to:
```rust
        hub.broadcast_required(key, frame).await;
```
5. Update the existing test around `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs:785-824` so `write_notification` on a full queue either spawns a short delayed drain to assert delivery without disconnect, or exercises `broadcast_required_with_timeout` with a 50ms timeout for the stall branch, keeping total test runtime well under 1 second.

- [ ] **Step 4: Run `broadcast` tests and full `yi-agent-app-server` test suite**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(broadcast_required) | test(required_content) | test(final_material)'
```
Expected: All matching tests PASS in < 2s.

- [ ] **Step 5: Commit Task 1**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs yi-agent-rs/crates/yi-agent-app-server/src/server/rpc_io.rs
git commit -m "fix(app-server): add bounded backpressure to broadcast_required"
```

---

### Task 2: Bound `pump_stdout` Drain on Stdio Server Shutdown (`scoped.rs`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs:475-493`

**Interfaces:**
- Produces in `yi_agent_app_server::server::transport::scoped`:
  - `const STDOUT_PUMP_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);`
  - `async fn drain_stdout_pump(mut pump: tokio::task::JoinHandle<()>, timeout: Duration) -> bool` (returns `true` if drained cleanly, `false` if aborted on timeout).

- [ ] **Step 1: Write failing unit tests in `scoped.rs`**

At the bottom of `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`, add a `#[cfg(test)] mod tests` block (or append to the existing test module if one exists):

```rust
#[cfg(test)]
mod drain_tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn drain_stdout_pump_completes_within_timeout() {
        let pump = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(10)).await;
        });
        assert!(
            drain_stdout_pump(pump, Duration::from_secs(1)).await,
            "normal stdout pump should finish cleanly within timeout"
        );
    }

    #[tokio::test]
    async fn drain_stdout_pump_aborts_stalled_pump_after_timeout() {
        let pump = tokio::spawn(async {
            std::future::pending::<()>().await;
        });
        let started = std::time::Instant::now();
        let drained = drain_stdout_pump(pump, Duration::from_millis(50)).await;
        assert!(!drained, "stalled stdout pump must time out and be aborted");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "drain_stdout_pump must return promptly after timeout"
        );
    }
}
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(drain_stdout_pump_)'
```
Expected: FAIL to compile because `drain_stdout_pump` is not defined.

- [ ] **Step 3: Implement `drain_stdout_pump` and call it in `scoped.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`:
1. Add the constant and helper:
```rust
/// 退出收尾时等待 stdout 出口泵排空已入队帧的上限。
/// 正常 EOF 下毫秒级完成；仅当对端 stdout 管道卡死时触发超时强停，防止进程挂死。
const STDOUT_PUMP_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

async fn drain_stdout_pump(
    mut pump: tokio::task::JoinHandle<()>,
    timeout: std::time::Duration,
) -> bool {
    if tokio::time::timeout(timeout, &mut pump).await.is_ok() {
        true
    } else {
        tracing::warn!(
            timeout_ms = timeout.as_millis() as u64,
            "stdout pump did not drain within shutdown budget; aborting"
        );
        pump.abort();
        false
    }
}
```
2. At lines 481-482, replace:
```rust
    hub.unregister(&local);
    let _ = pump.await;
```
with:
```rust
    hub.unregister(&local);
    let _ = drain_stdout_pump(pump, STDOUT_PUMP_DRAIN_TIMEOUT).await;
```

- [ ] **Step 4: Run `drain_stdout_pump` tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(drain_stdout_pump_)'
```
Expected: Both tests PASS.

- [ ] **Step 5: Commit Task 2**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs
git commit -m "fix(app-server): bound stdout pump drain on shutdown"
```

---

### Task 3: Bound Tokio Runtime Shutdown in `run_app_server` (`main.rs`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:390-446`

**Interfaces:**
- Produces in `yi_agent` binary crate (`main.rs`):
  - `const APP_SERVER_RUNTIME_SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);`
  - `fn shutdown_app_server_runtime(rt: tokio::runtime::Runtime, timeout: std::time::Duration)`

- [ ] **Step 1: Write a failing unit test in `main.rs`**

In `yi-agent-rs/crates/yi-agent/src/main.rs` inside its `#[cfg(test)] mod tests` block, add:

```rust
    #[test]
    fn shutdown_app_server_runtime_returns_within_timeout_with_stuck_blocking_task() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        rt.spawn_blocking(move || {
            let _ = started_tx.send(());
            std::thread::sleep(std::time::Duration::from_secs(30));
        });
        started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("blocking task should start");

        let started = std::time::Instant::now();
        shutdown_app_server_runtime(rt, std::time::Duration::from_millis(100));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "runtime shutdown must not block indefinitely on stuck stdin/blocking threads"
        );
    }
```

- [ ] **Step 2: Run the new test to verify it fails**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(shutdown_app_server_runtime_returns_within_timeout_with_stuck_blocking_task)'
```
Expected: FAIL to compile because `shutdown_app_server_runtime` is not defined.

- [ ] **Step 3: Implement `shutdown_app_server_runtime` and invoke it in `run_app_server`**

In `yi-agent-rs/crates/yi-agent/src/main.rs` around lines 390-446:
1. Add the constant and helper right above `run_app_server`:
```rust
/// `app-server` 退出时等待 Tokio runtime 阻塞池收尾的上限。
/// `tokio::io::stdin()` 内部依赖 `spawn_blocking` 阻塞在 `read(0)` 上；
/// 默认 `Runtime::drop` 会无限等待，必须用 `shutdown_timeout` 兜底，
/// 确保桌面端监督循环能在数秒内拉起新 sidecar。
const APP_SERVER_RUNTIME_SHUTDOWN_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(2);

fn shutdown_app_server_runtime(
    rt: tokio::runtime::Runtime,
    timeout: std::time::Duration,
) {
    rt.shutdown_timeout(timeout);
}
```
2. In `run_app_server`, capture the `match mode { ... }` result in `let res = match mode { ... };`, then call:
```rust
    shutdown_app_server_runtime(rt, APP_SERVER_RUNTIME_SHUTDOWN_TIMEOUT);
    res
```

- [ ] **Step 4: Run the test to verify it passes**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(shutdown_app_server_runtime_returns_within_timeout_with_stuck_blocking_task)'
```
Expected: PASS in < 1s.

- [ ] **Step 5: Commit Task 3**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "fix(app-server): bound tokio runtime shutdown to avoid stdin exit hang"
```

---

### Task 4: Update Project Management Docs and Run Full Verification

**Files:**
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: Update `docs/project-management/yi-agent-app-server.md` and `docs/project-management/README.md`**

Add a completed (`[x]`) reliability entry in `docs/project-management/yi-agent-app-server.md` with verifiable criteria pointing to:
- `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs` (`broadcast_required_with_timeout`)
- `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs` (`drain_stdout_pump`)
- `yi-agent-rs/crates/yi-agent/src/main.rs` (`shutdown_app_server_runtime`)
- Verification command: `cd yi-agent-rs && just test-crate yi-agent-app-server && just test-crate yi-agent`

Update the completed/total count for `yi-agent-app-server` in `docs/project-management/README.md`.

- [ ] **Step 2: Run crate tests, affected tests, formatting, and full `just ci`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-app-server && just test-crate yi-agent && just ci
```
Expected: All 24 CI gates pass with exit code 0.

- [ ] **Step 3: Commit progress docs**

```bash
git add docs/project-management/yi-agent-app-server.md docs/project-management/README.md
git commit -m "docs: record app-server local backpressure and bounded shutdown"
```
