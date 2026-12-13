# Subagent Token Usage Freshness & Consistency Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix all four root causes of stale, stuck-at-zero, or clobbered subagent token usage in the Desktop App session view, and reduce watcher polling latency from 500ms to 200ms with zero initial sleep on resume.

**Architecture:** Replace the stale `children_watches` entry during `thread/resume`, synchronize initial subagent totals immediately in `watch_children` with an immediate first poll when `initial` is empty, preserve persisted last-turn usage in `Translator` without double-counting into `totals()`, and attach best-effort `subagentTotals` to `thread/readItems` for read-only desktop/remote paths.

**Tech Stack:** Rust (`yi-agent-app-server`, `tokio`, `serde_json`), TypeScript / React / Vitest (`desktop/src/lib/protocol.ts`, `desktop/src/lib/session.ts`, `desktop/src/App.tsx`).

## Global Constraints

- **分支与 worktree**：所有代码修改必须在独立 git worktree 分支中进行，严禁在 `main` 上直接修改。
- **格式与门禁**：Rust 侧提交前必须运行 `cargo fmt --all` 与 `yi-agent-app-server` 测试；前端侧需运行 `cd desktop && npm test` 与 `npm run build` 验证类型与单测全绿；最终合入前需通过 `just ci`。
- **向后兼容**：`thread/readItems` 的 `subagentTotals` 必须为可选字段；缺失时前端回退全零，老服务端与老客户端均不得报错或产生 `NaN`。
- **不破坏 `/clear` 语义**：`/clear` 后 `persisted_usage`、`committed`、`turn`、`subagent` 全部归零，且 `subagent_baseline` 扣减机制继续有效。
- **不引入阻塞主循环的同步 IPC**：`thread/readItems` 读 daemon 汇总必须跑在阻塞线程池中，daemon 不可达时降级为 `None` 而非返回 RPC 错误。

---

### Task 1: Replace stale `children_watches` on `thread/resume` and fix `watch_children` initial sync & polling cadence

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs:30-161`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/mod.rs` (export `replace_children_watch` if `ensure_children_watch` is re-exported there)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs:501-521`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `crate::server::ChildrenWatch::stop(&self)`, `ensure_children_watch(...)`, `subagent_totals(&[AgentChild]) -> SubagentTotals`
- Produces:
  - `pub(crate) const CHILDREN_POLL_INTERVAL: Duration = Duration::from_millis(200);`
  - `pub(crate) async fn replace_children_watch(hub: &Arc<crate::broadcast::Broadcaster>, runtimes: &crate::server::ProjectRuntimes, threads: &std::collections::HashMap<String, crate::server::ThreadSession>, thread_id: &str, initial: Vec<crate::protocol::AgentChild>, watches: &mut std::collections::HashMap<String, crate::server::ChildrenWatch>)`

- [ ] **Step 1: Write failing unit tests in `watchers.rs`**

Add three unit tests inside `#[cfg(test)] mod tests` at the bottom of `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs`:

```rust
    #[tokio::test]
    async fn replace_children_watch_stops_old_task_and_binds_new_sender() {
        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("fake-daemon.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

        let (hub, _rx) = crate::broadcast::Broadcaster::new();
        let hub = Arc::new(hub);
        let runtimes = runtimes_with_socket(dir.path(), &socket);

        let (old_tx, _old_rx) = tokio::sync::watch::channel(SubagentTotals::default());
        let (new_tx, mut new_rx) = tokio::sync::watch::channel(SubagentTotals::default());
        let mut threads = HashMap::new();
        let mut session = test_thread_session(dir.path());
        session.subagent_tx = new_tx;
        threads.insert("thread-a".to_string(), session);

        let old_task = tokio::spawn(std::future::pending::<()>());
        let old_abort = old_task.abort_handle();
        let mut watches = HashMap::new();
        watches.insert(
            "thread-a".to_string(),
            crate::server::ChildrenWatch { task: old_task },
        );

        let seeded = vec![AgentChild {
            task_id: "t-1".to_string(),
            parent_task_id: Some("root".to_string()),
            objective: "child".to_string(),
            state: "completed".to_string(),
            role: None,
            usage: crate::protocol::AgentChildUsage {
                input_tokens: 120,
                output_tokens: 30,
                cache_read_tokens: 50,
            },
        }];

        replace_children_watch(&hub, &runtimes, &threads, "thread-a", seeded, &mut watches).await;
        assert!(old_abort.is_finished(), "old children watch must be aborted on replace");

        tokio::time::timeout(Duration::from_millis(200), new_rx.changed())
            .await
            .expect("new driver's subagent_rx must receive initial totals")
            .unwrap();
        assert_eq!(
            *new_rx.borrow(),
            SubagentTotals {
                input: 120,
                output: 30,
                cache_read: 50,
            }
        );
        drop(old_tx);
        if let Some(w) = watches.remove("thread-a") {
            w.stop().await;
        }
    }

    #[tokio::test]
    async fn watch_children_emits_initial_nonzero_totals_even_without_poll_diff() {
        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("no-poll.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

        let (hub, _rx) = crate::broadcast::Broadcaster::new();
        let (tx, mut rx) = tokio::sync::watch::channel(SubagentTotals::default());
        let initial = vec![AgentChild {
            task_id: "leaf-1".to_string(),
            parent_task_id: Some("child-1".to_string()),
            objective: "grandchild".to_string(),
            state: "completed".to_string(),
            role: None,
            usage: crate::protocol::AgentChildUsage {
                input_tokens: 400,
                output_tokens: 80,
                cache_read_tokens: 10,
            },
        }];

        let task = tokio::spawn(watch_children(
            Arc::new(hub),
            "thread-init".to_string(),
            socket,
            initial,
            tx,
        ));

        tokio::time::timeout(Duration::from_millis(100), rx.changed())
            .await
            .expect("initial non-zero totals must be published immediately")
            .unwrap();
        assert_eq!(
            *rx.borrow(),
            SubagentTotals {
                input: 400,
                output: 80,
                cache_read: 10,
            }
        );
        task.abort();
    }
```

Note: Inspect existing helper names in `watchers.rs`'s `mod tests` (e.g. `test_thread_session`, `runtimes_with_socket`, `AgentChild` fields) and align field names exactly with the existing test helpers in that module.

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib watchers::tests`
Expected: FAIL (missing `replace_children_watch` and `watch_children_emits_initial_nonzero_totals_even_without_poll_diff` times out).

- [ ] **Step 3: Implement `replace_children_watch`, initial sync, and 200ms cadence**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs`:

1. Add constant and `replace_children_watch`:
```rust
/// 子任务列表与 subagent 用量的轮询周期。
pub(crate) const CHILDREN_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// 替换式重建某 thread 的子任务守望者。
///
/// `thread/resume` 会重建 `turn_driver` 与 `(subagent_tx, subagent_rx)`；
/// 若继续沿用旧守望者，它会向已失效的旧 `subagent_tx` 发送汇总，新 driver
/// 永远收不到更新。因此 resume 路径必须先停旧守望者再绑定新的 `subagent_tx`。
pub(crate) async fn replace_children_watch(
    hub: &Arc<crate::broadcast::Broadcaster>,
    runtimes: &crate::server::ProjectRuntimes,
    threads: &std::collections::HashMap<String, crate::server::ThreadSession>,
    thread_id: &str,
    initial: Vec<crate::protocol::AgentChild>,
    watches: &mut std::collections::HashMap<String, crate::server::ChildrenWatch>,
) {
    if let Some(previous) = watches.remove(thread_id) {
        previous.stop().await;
    }
    ensure_children_watch(hub, runtimes, threads, thread_id, initial, watches);
}
```

2. Update `watch_children` loop preamble:
```rust
    let mut last = initial;
    let initial_totals = subagent_totals(&last);
    if initial_totals != SubagentTotals::default() {
        subagent_tx.send_replace(initial_totals);
    }
    // `initial` 为空时（resume / start），调用方尚未同步查过 daemon，
    // 首轮直接拉取一次以消除首屏等待；非空时（agent/children/list 刚查过）
    // 先等一拍再轮询，避免紧邻重复 IPC。
    let mut sleep_first = !last.is_empty();
    loop {
        if sleep_first {
            tokio::time::sleep(CHILDREN_POLL_INTERVAL).await;
        } else {
            sleep_first = true;
        }
```

3. Re-export `replace_children_watch` alongside `ensure_children_watch` in `yi-agent-rs/crates/yi-agent-app-server/src/server/mod.rs` (or `server.rs` wherever `ensure_children_watch` is re-exported).

4. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs:513-520`, replace:
```rust
            replace_children_watch(
                state.hub,
                state.runtimes,
                state.threads,
                &thread_id,
                Vec::new(),
                state.children_watches,
            )
            .await;
```
(Update the `use crate::server::{...}` import in `resume.rs` to import `replace_children_watch`.)

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib watchers::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/ \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs
git commit -m "fix(app-server): replace children watch on resume and sync initial subagent totals"
```

---

### Task 2: Preserve persisted `last_usage` in `Translator` without double-counting into `totals()`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs:110-266`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:108-120`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `crate::thread_store::TurnUsage`, `LoadedThread { usage, totals, .. }`
- Produces: `pub fn Translator::with_persisted_usage(mut self, usage: Option<crate::thread_store::TurnUsage>) -> Self`

- [ ] **Step 1: Write failing unit tests in `translate.rs`**

Add unit tests in `#[cfg(test)] mod tests` in `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`:

```rust
    #[test]
    fn set_subagent_totals_preserves_persisted_usage_without_double_counting() {
        let baseline = UsageTotals {
            input_tokens: 1000,
            output_tokens: 200,
            cache_creation_input_tokens: 50,
            cache_read_input_tokens: 300,
        };
        let persisted = crate::thread_store::TurnUsage {
            model: "claude-sonnet-4".to_string(),
            input_tokens: 400,
            output_tokens: 80,
            cache_creation_input_tokens: 10,
            cache_read_input_tokens: 100,
            prompt_total_tokens: Some(510),
        };
        let mut t = Translator::new("t1".to_string(), baseline)
            .with_persisted_usage(Some(persisted));

        let n = t.set_subagent_totals(crate::protocol::SubagentTotals {
            input: 600,
            output: 90,
            cache_read: 40,
        });
        match n {
            Notification::TokenUsage {
                model,
                input_tokens,
                output_tokens,
                prompt_total_tokens,
                total_input_tokens,
                total_output_tokens,
                subagent_input_tokens,
                subagent_output_tokens,
                subagent_cache_read_tokens,
                ..
            } => {
                assert_eq!(model, "claude-sonnet-4");
                assert_eq!(input_tokens, 400);
                assert_eq!(output_tokens, 80);
                assert_eq!(prompt_total_tokens, 510);
                assert_eq!(total_input_tokens, 1000, "must not double-count persisted usage");
                assert_eq!(total_output_tokens, 200);
                assert_eq!(subagent_input_tokens, 600);
                assert_eq!(subagent_output_tokens, 90);
                assert_eq!(subagent_cache_read_tokens, 40);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }

        // Starting a new turn and receiving a live usage event must not settle persisted_usage.
        t.set_turn("turn-2".to_string());
        let events = t.on_event(AgentEvent::Usage {
            model: "claude-sonnet-4".to_string(),
            usage: TokenUsage {
                input_tokens: 50,
                output_tokens: 10,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                input_tokens_exclude_cache: false,
            },
        });
        let last = events.last().expect("must emit TokenUsage");
        match last {
            Notification::TokenUsage {
                total_input_tokens,
                total_output_tokens,
                ..
            } => {
                assert_eq!(*total_input_tokens, 1050);
                assert_eq!(*total_output_tokens, 210);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }

        // `/clear` must drop persisted_usage as well.
        let mut t2 = Translator::new("t1".to_string(), baseline).with_persisted_usage(Some(
            crate::thread_store::TurnUsage {
                model: "claude-sonnet-4".to_string(),
                input_tokens: 400,
                output_tokens: 80,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                prompt_total_tokens: Some(400),
            },
        ));
        let cleared = t2.reset_totals();
        match &cleared[0] {
            Notification::TokenUsage {
                model,
                input_tokens,
                total_input_tokens,
                ..
            } => {
                assert_eq!(model, "");
                assert_eq!(*input_tokens, 0);
                assert_eq!(*total_input_tokens, 0);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib set_subagent_totals_preserves_persisted_usage`
Expected: FAIL (`with_persisted_usage` not found).

- [ ] **Step 3: Implement `persisted_usage` in `Translator` and wire it in `turn_driver.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`:

1. Add field to `Translator`:
```rust
    /// 本次 driver 启动前已落盘的最后一轮展示快照（仅用于尚未产生新调用前填充
    /// `TokenUsage` 通知里的单轮快照字段，绝不参与 `totals()` 累加）。
    persisted_usage: Option<crate::thread_store::TurnUsage>,
```

2. Initialize `persisted_usage: None` in `Translator::new` and add builder method:
```rust
    /// 注入会话恢复时已落盘的最后一轮快照，避免空闲态推送 subagent 用量时
    /// 将客户端的 `model` / `promptTotal` 冲成空或 0。
    pub fn with_persisted_usage(
        mut self,
        usage: Option<crate::thread_store::TurnUsage>,
    ) -> Self {
        self.persisted_usage = usage;
        self
    }
```

3. Clear `self.persisted_usage = None;` in `reset_totals()` and in `on_event` when `AgentEvent::Usage { .. }` updates `self.usage`.

4. Update `usage_notification(&self)` to fall back to `self.persisted_usage` when `self.usage.is_empty()`:
```rust
    fn usage_notification(&self) -> Notification {
        let totals = self.totals();
        let (model, input_tokens, output_tokens, cache_creation, cache_read, prompt_total) =
            if !self.usage.is_empty() {
                let prompt = if self.usage.input_tokens_exclude_cache {
                    self.usage
                        .input_tokens
                        .saturating_add(self.usage.cache_read_input_tokens)
                        .saturating_add(self.usage.cache_creation_input_tokens)
                } else {
                    self.usage.input_tokens
                };
                (
                    self.usage.model.clone(),
                    self.usage.input_tokens,
                    self.usage.output_tokens,
                    self.usage.cache_creation_input_tokens,
                    self.usage.cache_read_input_tokens,
                    prompt,
                )
            } else if let Some(u) = &self.persisted_usage {
                (
                    u.model.clone(),
                    u.input_tokens,
                    u.output_tokens,
                    u.cache_creation_input_tokens,
                    u.cache_read_input_tokens,
                    u.prompt_total_tokens.unwrap_or(u.input_tokens),
                )
            } else {
                (String::new(), 0, 0, 0, 0, 0)
            };
        Notification::TokenUsage {
            thread_id: self.thread_id.clone(),
            model,
            input_tokens,
            output_tokens,
            cache_creation_input_tokens: cache_creation,
            cache_read_input_tokens: cache_read,
            prompt_total_tokens: prompt_total,
            total_input_tokens: totals.input_tokens,
            total_output_tokens: totals.output_tokens,
            total_cache_creation_input_tokens: totals.cache_creation_input_tokens,
            total_cache_read_input_tokens: totals.cache_read_input_tokens,
            subagent_input_tokens: self.subagent.input,
            subagent_output_tokens: self.subagent.output,
            subagent_cache_read_tokens: self.subagent.cache_read,
        }
    }
```

5. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:112-118`:
```rust
    let (baseline, persisted_usage) = store
        .load(&thread_id)
        .ok()
        .flatten()
        .map(|loaded| (loaded.totals, loaded.usage))
        .unwrap_or_default();
    let mut translator = Translator::new(thread_id.clone(), baseline)
        .with_persisted_usage(persisted_usage);
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib translate::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/translate.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs
git commit -m "fix(app-server): preserve persisted usage snapshot in Translator across subagent updates"
```

---

### Task 3: Attach best-effort `subagentTotals` to `thread/readItems` RPC response

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs:135-160, 478-496`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `crate::server::socket_for_thread`, `crate::server::children_for_thread`, `crate::server::subagent_totals`, `crate::protocol::SubagentTotals`
- Produces: JSON response field `"subagentTotals": { "input_tokens": u64, "output_tokens": u64, "cache_read_tokens": u64 }` (omitted when `None`) in `thread/readItems`

- [ ] **Step 1: Write failing unit tests for `read_items_result` in `rpc/thread/content/mod.rs`**

Add tests in the existing `#[cfg(test)]` block of `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`:

```rust
    #[test]
    fn read_items_result_includes_subagent_totals_when_present_and_omits_when_none() {
        let empty_page = crate::thread_store::ReadItemsPage {
            items: Vec::new(),
            usage: None,
            totals: crate::thread_store::UsageTotals::default(),
            has_older: false,
            oldest_item_id: None,
            anchor_missing: false,
        };
        let without = read_items_result(empty_page, None);
        assert!(without.get("subagentTotals").is_none());

        let page_with = crate::thread_store::ReadItemsPage {
            items: Vec::new(),
            usage: None,
            totals: crate::thread_store::UsageTotals::default(),
            has_older: false,
            oldest_item_id: None,
            anchor_missing: false,
        };
        let with = read_items_result(
            page_with,
            Some(crate::protocol::SubagentTotals {
                input: 120,
                output: 34,
                cache_read: 56,
            }),
        );
        assert_eq!(with["subagentTotals"]["input_tokens"], 120);
        assert_eq!(with["subagentTotals"]["output_tokens"], 34);
        assert_eq!(with["subagentTotals"]["cache_read_tokens"], 56);
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib read_items_result`
Expected: FAIL (arity mismatch on `read_items_result`).

- [ ] **Step 3: Implement optional `subagentTotals` in `read_items_result` and non-blocking fetch in `thread/readItems`**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`:

1. Update `read_items_result`:
```rust
fn read_items_result(
    page: crate::thread_store::ReadItemsPage,
    subagent_totals: Option<crate::protocol::SubagentTotals>,
) -> serde_json::Value {
    let mut result = json!({
        "items": page.items,
        "usage": page.usage,
        "totals": page.totals,
        "hasOlder": page.has_older,
        "oldestItemId": page.oldest_item_id,
    });
    if page.anchor_missing {
        result["anchorMissing"] = json!(true);
    }
    if let Some(st) = subagent_totals {
        result["subagentTotals"] = json!({
            "input_tokens": st.input,
            "output_tokens": st.output,
            "cache_read_tokens": st.cache_read,
        });
    }
    result
}
```

2. In the `"thread/readItems"` arm (around line 485), resolve the socket on the event loop (cheap map lookup, no I/O) and query the daemon on `spawn_blocking` if a socket exists:
```rust
            let subagent_totals = if let Some(socket) =
                crate::server::socket_for_thread(state.runtimes, state.threads, &thread_id)
            {
                let tid = thread_id.clone();
                tokio::task::spawn_blocking(move || {
                    match yi_agent_store::ipc::send_request(
                        &socket,
                        yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
                            session_id: None,
                            active_only: false,
                            thread_id: Some(tid.clone()),
                        },
                    ) {
                        Ok(yi_agent_store::ipc::IpcResponse::TaskSummaries { tasks }) => {
                            let children = crate::server::children_for_thread(&tasks, &tid);
                            Some(crate::server::subagent_totals(&children))
                        }
                        _ => None,
                    }
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            };
            let result = read_items_result(page, subagent_totals);
```

3. Update any existing call sites of `read_items_result` inside unit tests of `rpc/thread/content/mod.rs` to pass `None`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib rpc::thread::content`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs
git commit -m "feat(app-server): include best-effort subagentTotals in thread/readItems response"
```

---

### Task 4: Desktop client adoption of persisted `subagentTotals` on read-only paths

**Files:**
- Modify: `desktop/src/lib/protocol.ts`
- Modify: `desktop/src/lib/session.ts:635-655, 1095-1106`
- Modify: `desktop/src/App.tsx:1954-1958, 2305-2311, 2490-2512`
- Test: `desktop/src/lib/session.test.ts`

**Interfaces:**
- Consumes: `thread/readItems` JSON field `subagentTotals?: WireSubagentTotals | null` from Task 3
- Produces:
  - `export interface WireSubagentTotals { input_tokens: number; output_tokens: number; cache_read_tokens: number; }`
  - `export function wireSubagentTotalsToTotals(w: WireSubagentTotals | null | undefined): SubagentTotals | null`
  - `Session.prototype.adoptPersistedSubagentTotals(s: SubagentTotals | null): void`

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/session.test.ts`**

Add two test cases in `desktop/src/lib/session.test.ts`:

```ts
  it("adopts persisted subagentTotals when no live tokenUsage has arrived", () => {
    const s = new Session();
    s.adoptPersistedSubagentTotals({ input: 300, output: 50, cacheRead: 20 });
    expect(s.subagentTotals).toEqual({ input: 300, output: 50, cacheRead: 20 });
  });

  it("does not let persisted subagentTotals overwrite live tokenUsage updates", () => {
    const s = new Session();
    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t1",
        model: "claude-sonnet-4",
        input_tokens: 100,
        output_tokens: 20,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        prompt_total_tokens: 100,
        total_input_tokens: 100,
        total_output_tokens: 20,
        total_cache_creation_input_tokens: 0,
        total_cache_read_input_tokens: 0,
        subagent_input_tokens: 900,
        subagent_output_tokens: 150,
        subagent_cache_read_tokens: 60,
      },
    } as never);

    s.adoptPersistedSubagentTotals({ input: 300, output: 50, cacheRead: 20 });
    expect(s.subagentTotals).toEqual({ input: 900, output: 150, cacheRead: 60 });
  });
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/session.test.ts`
Expected: FAIL (`s.adoptPersistedSubagentTotals is not a function`).

- [ ] **Step 3: Implement `WireSubagentTotals`, `wireSubagentTotalsToTotals`, `Session.adoptPersistedSubagentTotals`, and wire `App.tsx`**

1. In `desktop/src/lib/protocol.ts` (next to `WireTotals` and `wireTotalsToTotals`):
```ts
export interface WireSubagentTotals {
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
}

export function wireSubagentTotalsToTotals(
  w: WireSubagentTotals | null | undefined,
): SubagentTotals | null {
  if (!w) return null;
  return {
    input: w.input_tokens ?? 0,
    output: w.output_tokens ?? 0,
    cacheRead: w.cache_read_tokens ?? 0,
  };
}
```
Also add `subagentTotals?: WireSubagentTotals | null;` to `ReadItemsResponse` (wherever `ReadItemsResponse` is declared in `desktop/src/App.tsx` or `desktop/src/lib/protocol.ts`).

2. In `desktop/src/lib/session.ts`:
- Add field `private hasLiveSubagentTotals = false;` alongside `subagentTotals`.
- In `apply()` under `case "thread/tokenUsage/updated"`: when `typeof subagentInput === "number"`, set `this.hasLiveSubagentTotals = true;`.
- Add method next to `adoptPersistedTotals`:
```ts
  /**
   * 用 `thread/readItems` 捎带的 subagent 汇总垫底。
   * 仅在尚未收到过 live `thread/tokenUsage/updated` 的 subagent 字段时写入，
   * 避免较旧的只读快照覆盖实时推送值。
   */
  adoptPersistedSubagentTotals(s: SubagentTotals | null): void {
    if (s === null || this.hasLiveSubagentTotals) return;
    if (
      this.subagentTotals.input === 0 &&
      this.subagentTotals.output === 0 &&
      this.subagentTotals.cacheRead === 0
    ) {
      this.subagentTotals = s;
    }
  }
```

3. In `desktop/src/App.tsx`:
- Import `wireSubagentTotalsToTotals` and `WireSubagentTotals` from `./lib/protocol`.
- At all three `thread/readItems` response handlers (`1956-1957`, `2307-2309`, `2490-2512`), add:
```ts
v.session.adoptPersistedSubagentTotals(
  wireSubagentTotalsToTotals(r.subagentTotals),
);
```

- [ ] **Step 4: Run desktop unit tests and typecheck/build**

Run: `cd desktop && npm test && npm run build`
Expected: All tests PASS and Vite/TS build succeeds with 0 errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/protocol.ts desktop/src/lib/session.ts desktop/src/lib/session.test.ts desktop/src/App.tsx
git commit -m "feat(desktop): adopt subagentTotals from thread/readItems on read-only paths"
```

---

### Task 5: End-to-End Verification

- [ ] **Step 1: Run `yi-agent-app-server` test suite**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server`
Expected: PASS.

- [ ] **Step 2: Run `desktop` tests and build**

Run: `cd desktop && npm test && npm run build`
Expected: PASS.

- [ ] **Step 3: Run full `just ci` before merging**

Run: `cd yi-agent-rs && just ci`
Expected: All 24 CI gates PASS.
