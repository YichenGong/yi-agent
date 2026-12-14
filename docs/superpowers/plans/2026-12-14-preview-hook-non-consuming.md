# 实时预览钩子改为纯旁观模式 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复 `live_preview` 开启时 `run_thread_driver` 吞掉 `write`/`edit` 的 `ToolCall` 以及所有成功 `ToolResult` 事件的缺陷，保证所有工具调用在预览开启时照常完成并落盘，同时保持预览基线捕获与步进快照录制不变。

**Architecture:** 在 `turn_driver.rs` 中抽取只借用 `&AgentEvent` 的旁观函数 `observe_preview_event`，删除事件循环中两个消费事件的 preview match 臂，改为在 `Some(e)` 分支顶部（`translator.on_event` 之前）以只读引用调用该旁观函数。配套在 `server/tests/turn.rs` 新增 `with_preview_gate(constant(true))` 的真实 `run_thread_driver` 端到端回归测试。

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-core`, `tokio`, `serde_json`, `tempfile`), `cargo nextest` / `cargo test`, `just ci`.

## Global Constraints

- 严禁在 `main` 分支上直接修改或提交代码；所有变更必须在独立 worktree 分支上完成并验证后再 `--no-ff` 合并回 `main`。
- 不回写历史已落盘会话数据；不改变 `Translator::finish_turn` / `finalize_open_tools(ToolStatus::Failed)` 的兜底语义。
- 不改变任何协议字段或持久化格式。
- `preview_active == false` 时整段预览旁观逻辑短路，零磁盘副作用。
- 提交前必须执行 `cargo fmt --all` 与 `just ci`（在 `yi-agent-rs/` 下）且全部通过。
- Commit message 使用 conventional commits 风格，首行 `<= 72` 字符，不写 `Co-Authored-By` 行。

---

### Task 1: 编写 `live_preview` 开启时的 `run_thread_driver` 失败回归测试（TDD Red）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`（文件末尾新增回归测试与最小 mock provider/tools）

**Interfaces:**
- Consumes: `run_thread_driver`, `ThreadStore::with_preview_gate`, `crate::preview_gate::constant`, `test_hub`, `ThreadSession::new_status`
- Produces: 集成测试 `driver_preserves_tool_events_and_records_preview_when_live_preview_enabled`

- [ ] **Step 1: 在 `server/tests/turn.rs` 末尾添加回归测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` 末尾追加以下测试。它构造一个启用 `preview_gate = constant(true)` 的 `ThreadStore`，在单个 turn 中让 mock provider 依次触发 3 次工具调用：
1. `read`（非编辑工具，返回成功文本 `"file contents"`）
2. `write`（编辑工具，向临时工作区写入 `hello.txt` 并返回成功文本 `"wrote hello.txt"`）
3. `write`（编辑工具，返回 `ToolResult::error("permission denied")`）

然后断言客户端收到的通知流中：
- 3 次调用均收到配对的 `item/started` 和 `item/completed`；
- `read` 与成功的 `write` 状态为 `"completed"` 且 `result` 包含真实输出；
- 失败的 `write` 状态为 `"failed"` 且 `result` 包含 `"permission denied"`；
- 恰好收到 1 条 `preview/snapshotAdded`（对应成功的 `write`）；
- `turn/completed` 状态为 `"completed"`，且落盘后的 `thread_items` 中恰好只有 3 条 `toolCall`，无任何额外的假 `failed` 条目。

```rust
#[tokio::test(flavor = "multi_thread")]
async fn driver_preserves_tool_events_and_records_preview_when_live_preview_enabled() {
    use yi_agent_core::provider::{ProviderEvent, StopReason};

    struct PreviewToolTestProvider {
        step: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl yi_agent_core::Provider for PreviewToolTestProvider {
        async fn call_stream(
            &self,
            _req: yi_agent_core::provider::ProviderRequest,
        ) -> Result<
            futures::stream::BoxStream<'static, ProviderEvent>,
            yi_agent_core::provider::ProviderError,
        > {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let events = match n {
                0 => vec![
                    ProviderEvent::ToolUseStart {
                        id: "call-read-1".into(),
                        name: "read".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "call-read-1".into(),
                        partial_json: serde_json::json!({ "path": "notes.txt" }).to_string(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "call-read-1".into(),
                    },
                    ProviderEvent::ToolUseStart {
                        id: "call-write-ok".into(),
                        name: "write".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "call-write-ok".into(),
                        partial_json: serde_json::json!({
                            "path": "hello.txt",
                            "content": "after"
                        })
                        .to_string(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "call-write-ok".into(),
                    },
                    ProviderEvent::ToolUseStart {
                        id: "call-write-err".into(),
                        name: "write".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "call-write-err".into(),
                        partial_json: serde_json::json!({
                            "path": "denied.txt",
                            "content": "nope"
                        })
                        .to_string(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "call-write-err".into(),
                    },
                    ProviderEvent::Stop {
                        reason: StopReason::ToolUse,
                    },
                ],
                _ => vec![
                    ProviderEvent::TextDelta("all done".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
            };
            Ok(futures::stream::iter(events).boxed())
        }
    }

    struct FakeReadTool;

    #[async_trait]
    impl yi_agent_core::Tool for FakeReadTool {
        fn name(&self) -> &str {
            "read"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        fn description(&self) -> &str {
            "fake read"
        }
        async fn call(&self, _args: serde_json::Value) -> yi_agent_core::ToolResult {
            yi_agent_core::ToolResult::text("file contents")
        }
    }

    struct FakeWriteTool {
        workspace: std::path::PathBuf,
    }

    #[async_trait]
    impl yi_agent_core::Tool for FakeWriteTool {
        fn name(&self) -> &str {
            "write"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object" })
        }
        fn description(&self) -> &str {
            "fake write"
        }
        async fn call(&self, args: serde_json::Value) -> yi_agent_core::ToolResult {
            let path = args["path"].as_str().unwrap_or_default();
            if path == "denied.txt" {
                return yi_agent_core::ToolResult::error("permission denied");
            }
            let content = args["content"].as_str().unwrap_or_default();
            std::fs::write(self.workspace.join(path), content).unwrap();
            yi_agent_core::ToolResult::text(format!("wrote {path}"))
        }
    }

    let workspace = tempfile::TempDir::new().unwrap();
    std::fs::write(workspace.path().join("hello.txt"), "before").unwrap();

    let store_dir = tempfile::TempDir::new().unwrap();
    let store = Arc::new(
        crate::thread_store::ThreadStore::new(store_dir.path())
            .with_preview_gate(crate::preview_gate::constant(true)),
    );
    let thread_id = "thread-preview-non-consuming".to_string();
    let now = crate::thread_store::now_millis();
    store
        .create(&crate::thread_store::ThreadMeta {
            thread_id: thread_id.clone(),
            created_at: now,
            updated_at: now,
            cwd: workspace.path().to_path_buf(),
            title: None,
            pinned: false,
            mode: crate::thread_store::ThreadMode::Normal,
            group_id: None,
            avatar: None,
            kanban_card_id: None,
        })
        .unwrap();

    let mut registry = yi_agent_core::ToolRegistry::new();
    registry.register(FakeReadTool);
    registry.register(FakeWriteTool {
        workspace: workspace.path().to_path_buf(),
    });
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(PreviewToolTestProvider {
        step: std::sync::atomic::AtomicUsize::new(0),
    });
    let config = yi_agent_core::AgentConfig {
        model: crate::test_support::TEST_MODEL.to_string(),
        ..yi_agent_core::AgentConfig::default()
    };
    let agent = yi_agent_core::Agent::new(provider.clone(), Arc::new(registry), config.clone());

    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (_interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (_interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
    let (_session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let (hub, client) = test_hub(server_w);

    let handle = tokio::spawn(run_thread_driver(
        thread_id.clone(),
        agent,
        prompt_rx,
        interrupt_rx,
        interject_rx,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        session_rx,
        hub,
        client,
        turn_tx,
        None,
        Arc::new(Mutex::new(HashMap::new())),
        Duration::from_secs(60),
        Arc::new(AtomicU64::new(1)),
        None,
        store.clone(),
        ThreadSession::new_status(),
        provider,
        config,
        tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).1,
        None,
        workspace.path().to_path_buf(),
        None,
        None,
        crate::session::empty_context_inspector(),
    ));

    prompt_tx
        .send(TurnPrompt {
            turn_id: "turn-1".into(),
            prompt: "run tools".into(),
            activate: None,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: "run tools".into(),
        })
        .await
        .unwrap();

    let mut client_r = BufReader::new(client_r);
    let mut started_calls: Vec<String> = Vec::new();
    let mut completed_calls: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut preview_snapshots = 0usize;
    let mut turn_status = None;

    for _ in 0..64 {
        let mut buf = String::new();
        let n = tokio::time::timeout(EVENT_WAIT, client_r.read_line(&mut buf))
            .await
            .expect("timed out waiting for notification")
            .unwrap();
        if n == 0 {
            break;
        }
        let v: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
        match v["method"].as_str() {
            Some("item/started") if v["params"]["item"]["type"] == "toolCall" => {
                started_calls.push(
                    v["params"]["item"]["call_id"]
                        .as_str()
                        .unwrap()
                        .to_string(),
                );
            }
            Some("item/completed") if v["params"]["item"]["type"] == "toolCall" => {
                let item = &v["params"]["item"];
                completed_calls.insert(
                    item["call_id"].as_str().unwrap().to_string(),
                    (
                        item["status"].as_str().unwrap().to_string(),
                        item["result"].as_str().map(str::to_string),
                    ),
                );
            }
            Some("preview/snapshotAdded") => {
                preview_snapshots += 1;
            }
            Some("turn/completed") => {
                turn_status = v["params"]["status"].as_str().map(str::to_string);
                break;
            }
            _ => {}
        }
    }

    // 等驱动把 turn 持久化收尾。
    let _ = tokio::time::timeout(EVENT_WAIT, turn_rx.recv())
        .await
        .expect("timed out waiting for TurnEvent::Finished");
    drop(prompt_tx);
    let _ = handle.await;

    assert_eq!(turn_status.as_deref(), Some("completed"));
    assert_eq!(
        started_calls,
        vec!["call-read-1", "call-write-ok", "call-write-err"],
        "live_preview must not swallow ToolCall for write/edit"
    );
    assert_eq!(completed_calls.len(), 3);
    assert_eq!(
        completed_calls.get("call-read-1"),
        Some(&("completed".to_string(), Some("file contents".to_string()))),
        "live_preview must not swallow successful non-edit ToolResult"
    );
    assert_eq!(
        completed_calls.get("call-write-ok"),
        Some(&("completed".to_string(), Some("wrote hello.txt".to_string()))),
        "live_preview must preserve successful write ToolResult"
    );
    assert_eq!(
        completed_calls.get("call-write-err"),
        Some(&("failed".to_string(), Some("permission denied".to_string()))),
        "failed write must still surface its real error result"
    );
    assert_eq!(
        preview_snapshots, 1,
        "only the successful write should record a preview snapshot"
    );

    let page = store
        .read_items_page(&thread_id, &crate::thread_store::ReadItemsQuery::default())
        .unwrap()
        .expect("thread must exist");
    let persisted_tools: Vec<_> = page
        .items
        .iter()
        .filter_map(|item| match item {
            crate::protocol::Item::ToolCall {
                call_id,
                status,
                result,
                ..
            } => Some((call_id.as_str(), status.clone(), result.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(persisted_tools.len(), 3);
    assert!(persisted_tools.iter().any(|(id, st, res)| {
        *id == "call-read-1"
            && *st == crate::protocol::ToolStatus::Completed
            && res.as_deref() == Some("file contents")
    }));
    assert!(persisted_tools.iter().any(|(id, st, res)| {
        *id == "call-write-ok"
            && *st == crate::protocol::ToolStatus::Completed
            && res.as_deref() == Some("wrote hello.txt")
    }));
    assert!(persisted_tools.iter().any(|(id, st, res)| {
        *id == "call-write-err"
            && *st == crate::protocol::ToolStatus::Failed
            && res.as_deref() == Some("permission denied")
    }));
}
```

- [ ] **Step 2: 运行测试确认它因当前 bug 失败**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(driver_preserves_tool_events_and_records_preview_when_live_preview_enabled)'
```
Expected: FAIL — `started_calls` 缺少 `call-write-ok` / `call-write-err`，且 `call-read-1` 在 `completed_calls` 中为 `("failed", None)`。

---

### Task 2: 将实时预览钩子重构为纯旁观函数 `observe_preview_event`（TDD Green）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:790-860` 与 `:1365-1375`

**Interfaces:**
- Consumes: `store.preview_store`, `preview_summary_for`, `write_notification`, `Notification::PreviewSnapshotAdded`
- Produces: 模块私有辅助函数 `async fn observe_preview_event(event: &yi_agent_core::AgentEvent, preview_pending: &mut HashMap<String, std::path::PathBuf>, store: &crate::thread_store::ThreadStore, thread_id: &str, turn_id: &str, preview_storage_root: &std::path::Path, hub: &Arc<crate::broadcast::Broadcaster>)`

- [ ] **Step 1: 在 `turn_driver.rs` 中新增 `observe_preview_event` 旁观函数**

放在 `preview_summary_for` 旁边（`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:1366` 附近）：

```rust
/// 实时预览台旁观钩子：只借用 `&AgentEvent`，绝不消费或截断事件流。
///
/// - `ToolCall`（`write`/`edit`）：在落盘前抓「改前」基线并登记 `preview_pending`；
/// - `ToolResult`：无论成功还是失败都先移除 `preview_pending` 中的 `id`；
///   仅在 `!result.is_error` 时调用 `record_step` 并广播 `PreviewSnapshotAdded`。
async fn observe_preview_event(
    event: &yi_agent_core::AgentEvent,
    preview_pending: &mut HashMap<String, std::path::PathBuf>,
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    turn_id: &str,
    preview_storage_root: &std::path::Path,
    hub: &Arc<crate::broadcast::Broadcaster>,
) {
    match event {
        yi_agent_core::AgentEvent::ToolCall { id, name, input }
            if matches!(name.as_str(), "write" | "edit") =>
        {
            if let Some(path) = input.get("path").and_then(|v| v.as_str()) {
                let rel = std::path::PathBuf::from(path);
                let store_handle = store.preview_store(thread_id, preview_storage_root);
                if let Err(err) = store_handle.capture_baseline_if_needed(&rel) {
                    tracing::warn!(%thread_id, %err, "preview baseline capture failed");
                }
                preview_pending.insert(id.clone(), rel);
            }
        }
        yi_agent_core::AgentEvent::ToolResult { id, result } => {
            let Some(rel) = preview_pending.remove(id) else {
                return;
            };
            if result.is_error {
                return;
            }
            let store_handle = store.preview_store(thread_id, preview_storage_root);
            let summary = preview_summary_for(&rel);
            match store_handle.record_step(
                Some(turn_id.to_string()),
                std::slice::from_ref(&rel),
                summary,
            ) {
                Ok(record) => {
                    let _ = write_notification(
                        hub,
                        &Notification::PreviewSnapshotAdded {
                            thread_id: thread_id.to_string(),
                            step: record.into(),
                        },
                    )
                    .await;
                }
                Err(err) => {
                    tracing::warn!(%thread_id, %err, "preview record_step failed");
                }
            }
        }
        _ => {}
    }
}
```

- [ ] **Step 2: 删除两个吞事件的 match 臂，并在 `Some(e)` 分支顶部调用 `observe_preview_event`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:790-852`：
- 删除原来的 `Some(yi_agent_core::AgentEvent::ToolCall { .. }) if preview_active ...` 和 `Some(yi_agent_core::AgentEvent::ToolResult { .. }) if preview_active ...` 两个 match 臂；
- 在 `Some(e) => {` 内部最前面加入：

```rust
                        Some(e) => {
                            if preview_active {
                                observe_preview_event(
                                    &e,
                                    &mut preview_pending,
                                    &store,
                                    &thread_id,
                                    &turn_id,
                                    &preview_storage_root,
                                    &hub,
                                )
                                .await;
                            }
```

- [ ] **Step 3: 运行回归测试确认转绿**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(driver_preserves_tool_events_and_records_preview_when_live_preview_enabled)'
```
Expected: PASS

- [ ] **Step 4: 运行整个 `yi-agent-app-server` crate 测试与格式化**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-app-server
```
Expected: 全部 PASS，无 clippy/fmt 告警。

- [ ] **Step 5: 跑完整门禁 `just ci` 并提交**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: 全部 24 道门禁绿灯。

随后提交：
```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs
git commit -m "fix(app-server): observe preview tool events without swallowing them"
```
