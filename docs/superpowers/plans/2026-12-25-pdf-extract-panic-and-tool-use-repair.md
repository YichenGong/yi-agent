# PDF 单页提取 panic、工具执行隔离与悬垂 `tool_use` 自愈实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复 `single_page_pdf()` 对象编号覆写导致 `pdf-extract` panic 的根因，并在工具执行层（`act_phase`）、请求前（`run_loop`）、落盘前（`persist_and_finish_turn`）与流异常关闭（`turn_driver`）建立完整的 panic 隔离与悬垂 `tool_use` 自愈防线，使新旧受损会话都能安全恢复。

**Architecture:** 分 4 个紧密衔接的层次推进：
1. `yi-agent-tools`：`single_page_pdf()` 显式设置 `out.max_id = catalog_id.0` 避免 XRef Stream 覆写 `1 0 obj`，并在 `extract_pdf()` 用 `std::panic::catch_unwind` 包裹 `pdf_extract::extract_text_from_mem`。
2. `yi-agent-core`：在 `agent.rs` 新增纯函数 `repair_unpaired_tool_uses()`（方案 A：补齐合成 `ToolResult(is_error: true)`，保留原 `Assistant` 的 `Text`/`Thinking`），在 `run_loop` 入口调用并写回 `Session`；在 `act_phase` 用 `FutureExt::catch_unwind(AssertUnwindSafe(...))` 隔离所有工具调用 panic；在 `AgentError` 新增 `Internal(String)`（同步补齐 `yi-agent-subagent` 穷尽匹配）。
3. `yi-agent-app-server`：在 `persist_and_finish_turn` 落盘前调用 `repair_unpaired_tool_uses()`；在 `turn_driver.rs` 追踪 `saw_terminal_event`，事件流无终结事件意外关闭时通过 `translator.on_event(AgentEvent::Error(AgentError::Internal(...)))` 补发 `TurnCompleted(Failed)` 再收尾落盘。
4. 全量测试、文档进度更新与 `just ci` 验证。

**Tech Stack:** Rust (`yi-agent-tools`, `yi-agent-core`, `yi-agent-subagent`, `yi-agent-app-server`), `lopdf`, `pdf-extract`, `futures::FutureExt`, `tokio`, `just ci`

**Spec:** `docs/superpowers/specs/2026-12-25-pdf-extract-panic-and-tool-use-repair-design.md`

**Global Constraints:**
- 严禁在 `main` 分支直接修改或提交；必须在独立 worktree 分支完成开发、验证与提交。
- 不修改 `fork_prefix_len` / `safe_cancel_truncate_len` 的取消回滚语义。
- 所有代码改动提交前在 `yi-agent-rs/` 下必须通过 `cargo fmt --all` 与 `just ci` 全绿，合并到 `main` 后再跑一次 `just ci`。
- 同一提交或 PR 内同步更新 `docs/project-management/` 对应模块文件与 `README.md` 计数。

---

## 文件变更清单

| 操作 | 路径 | 职责 |
|---|---|---|
| 修改 | `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs` | 修复 `single_page_pdf()` `out.max_id`、提取 `extract_pdf_page_text()` 加 `catch_unwind` 与单元测试 |
| 修改 | `yi-agent-rs/crates/yi-agent-core/src/agent.rs` | 新增 `AgentError::Internal`、`INTERRUPTED_TOOL_RESULT_TEXT`、`repair_unpaired_tool_uses()`、`run_loop` 入口自愈、`act_phase` `catch_unwind` 隔离与单元测试 |
| 修改 | `yi-agent-rs/crates/yi-agent-core/src/lib.rs` | 重新导出 `INTERRUPTED_TOOL_RESULT_TEXT`、`repair_unpaired_tool_uses` |
| 修改 | `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` | `provider_retry_failure` 穷尽匹配补充 `AgentError::Internal(_)` |
| 修改 | `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs` | `persist_and_finish_turn` 落盘前调用 `repair_unpaired_tool_uses()` |
| 修改 | `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` | 追踪 `saw_terminal_event`，流意外关闭时补发 `TurnCompleted(Failed)` |
| 修改 | `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` | 新增落盘自愈与流意外关闭补发 `TurnCompleted(Failed)` 测试 |
| 修改 | `docs/project-management/yi-agent-tools.md`、`yi-agent-core.md`、`yi-agent-app-server.md`、`README.md` | 同步登记已完成需求与计数 |

---

### Task 1: 修复 `yi-agent-tools` 的 `single_page_pdf` 对象编号覆写并加 `catch_unwind`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs`

- [ ] **Step 1: 编写失败回归测试（TDD Red）**

在 `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs` 的 `#[cfg(test)] mod tests` 末尾新增两个测试：
1. `single_page_pdf_preserves_object_1_font_dictionary_and_extracts_text`：
   - 用 `lopdf::Document::with_version("1.5")` 构造一个 1 页 PDF，**显式将 `1 0 obj` 设为 `/Font` 资源字典**（包含标准 Type1 `/Helvetica` 字体 `/F1`），页面内容流写入 `BT /F1 12 Tf 72 720 Td (Hello Object One) Tj ET`，页面资源 `/Font` 指向 `Object::Reference((1, 0))`，并设置正确的 `max_id` 后保存到 `Vec<u8>`。
   - 调用 `extract_pdf(&pdf_bytes, None)`，断言返回 `Ok((text, true))` 且 `text.contains("Hello Object One")`。
   - 同时调用 `single_page_pdf(&doc, 1)`，用 `lopdf::Document::load_mem` 重新加载后断言 `reloaded.get_object((1, 0))` 仍是 `Object::Dictionary(_)`（未被 XRef Stream 覆写为 `Object::Stream(_)`）。
2. `run_pdf_extract_catches_panic_as_document_parse_error`：
   - 测试 panic 捕获辅助函数（如 `catch_pdf_extract_panic(page_num, || panic!("boom"))`），断言返回 `Err(ToolsError::DocumentParse(msg))` 且 `msg` 包含页码与 `"boom"`。

- [ ] **Step 2: 运行测试确认 Red（修复前会 panic 或编译失败）**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-tools -E 'test(single_page_pdf_preserves_object_1)'
```

预期：`single_page_pdf` 保存时将 `1 0 obj` 覆写为 XRef Stream，触发 `pdf-extract` panic 或断言失败。

- [ ] **Step 3: 实现修复（TDD Green）**

在 `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs` 中：
1. 在 `single_page_pdf()` 中，插入 `catalog_id` 后、`out.trailer.set(...)` 之前加上：
   ```rust
   out.max_id = catalog_id.0;
   ```
2. 提取纯辅助函数 `panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String` 与 `catch_pdf_extract_panic<F>(page_num: u32, f: F) -> Result<String, ToolsError>`：
   ```rust
   fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
       if let Some(s) = payload.downcast_ref::<&str>() {
           (*s).to_string()
       } else if let Some(s) = payload.downcast_ref::<String>() {
           s.clone()
       } else {
           "unknown panic payload".to_string()
       }
   }

   fn catch_pdf_extract_panic<F>(page_num: u32, f: F) -> Result<String, ToolsError>
   where
       F: FnOnce() -> Result<String, pdf_extract::OutputError>,
   {
       match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
           Ok(Ok(text)) => Ok(text),
           Ok(Err(e)) => Err(ToolsError::DocumentParse(format!("pdf extract failed: {e}"))),
           Err(payload) => Err(ToolsError::DocumentParse(format!(
               "pdf extract panicked on page {page_num}: {}",
               panic_payload_message(&*payload)
           ))),
       }
   }
   ```
3. 在 `extract_pdf()` 的循环中将直接调用 `pdf_extract::extract_text_from_mem(&page_bytes)` 替换为：
   ```rust
   let text = catch_pdf_extract_panic(n, || pdf_extract::extract_text_from_mem(&page_bytes))?;
   ```

- [ ] **Step 4: 运行 `yi-agent-tools` 单测确认 Green**

```bash
cd yi-agent-rs && just test-crate yi-agent-tools
```

- [ ] **Step 5: 提交 Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs
git commit -m "fix(tools): preserve object IDs in single_page_pdf and catch pdf-extract panics"
```

---

### Task 2: 在 `yi-agent-core` 实现 `repair_unpaired_tool_uses()` 并接入 `run_loop`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs`

- [ ] **Step 1: 编写 `repair_unpaired_tool_uses` 与 `run_loop` 自愈的失败测试（TDD Red）**

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的测试模块新增以下单测：
1. `repair_unpaired_tool_uses_leaves_valid_transcript_untouched`：合法 `[User, Assistant(ToolUse("t1")), Tool(ToolResult("t1")), Assistant(Text)]` 返回 `repaired == 0` 且消息逐项相等。
2. `repair_unpaired_tool_uses_inserts_synthetic_results_for_mid_history_orphan`：模拟受损会话 `[User("q1"), Assistant([Thinking, Text, ToolUse("t1"), ToolUse("t2")]), User("一直在执行中")]`，断言：
   - 返回 `repaired == 2`。
   - 结果长度为 4：原 `Assistant` 保留全部 `Thinking` / `Text` / `ToolUse` 块；其后紧跟 `Role::Tool` 消息含 `t1`、`t2` 两条 `is_error: true` 的 `ToolResult`（内容为 `INTERRUPTED_TOOL_RESULT_TEXT`）；第 4 条仍为 `User("一直在执行中")`。
   - 再次调用 `repair_unpaired_tool_uses` 返回 `repaired == 0`（幂等）。
3. `repair_unpaired_tool_uses_appends_missing_ids_to_partial_tool_message`：`Assistant(ToolUse("t1"), ToolUse("t2"))` 后跟 `Tool(ToolResult("t1"))`，断言仅补齐 `t2`（`repaired == 1`），不重复插入 `t1`，且保留 `t1` 原内容。
4. `repair_unpaired_tool_uses_handles_trailing_orphan_assistant`：末尾为 `Assistant(ToolUse("t1"))` 时追加 `Role::Tool` 消息（`repaired == 1`）。
5. `run_loop_repairs_unpaired_tool_uses_before_provider_request`：向 `Agent` 的 `Session` 预置 `[User("q1"), Assistant(ToolUse("t1"), ToolUse("t2")), User("follow-up")]`，用 mock provider 捕获收到的 `ProviderRequest.messages`，断言 provider 收到的消息已配对合法，且结束后 `agent.session().messages()` 也已更新为修复后的历史。

- [ ] **Step 2: 实现 `repair_unpaired_tool_uses` 并在 `lib.rs` 重新导出**

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs`（`fork_prefix_len` 附近）新增：
```rust
pub const INTERRUPTED_TOOL_RESULT_TEXT: &str =
    "Tool execution did not complete (interrupted before returning a result).";

/// Repair any `Assistant` message containing `ToolUse` blocks that lack matching
/// `ToolResult` blocks in an immediately following `Role::Tool` message.
///
/// Missing results are synthesized with `is_error: true` while preserving all
/// original `Assistant` blocks (including `Thinking` tokens/signatures).
/// Returns `(repaired_messages, synthetic_result_count)`.
pub fn repair_unpaired_tool_uses(messages: Vec<Message>) -> (Vec<Message>, usize) {
    let mut out = Vec::with_capacity(messages.len());
    let mut repaired = 0usize;
    let mut iter = messages.into_iter().peekable();

    while let Some(msg) = iter.next() {
        let expected_ids: Vec<String> = if msg.role == Role::Assistant {
            msg.content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };

        out.push(msg);
        if expected_ids.is_empty() {
            continue;
        }

        let next_is_tool = iter.peek().is_some_and(|next| next.role == Role::Tool);
        if next_is_tool {
            let mut tool_msg = iter.next().expect("peeked Some");
            let present: std::collections::HashSet<String> = tool_msg
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
                    _ => None,
                })
                .collect();
            for id in expected_ids {
                if !present.contains(&id) {
                    tool_msg.content.push(ContentBlock::ToolResult {
                        tool_use_id: id,
                        content: vec![ContentBlock::Text(
                            INTERRUPTED_TOOL_RESULT_TEXT.to_string(),
                        )],
                        is_error: true,
                    });
                    repaired += 1;
                }
            }
            out.push(tool_msg);
        } else {
            let synthesized: Vec<ContentBlock> = expected_ids
                .into_iter()
                .map(|id| {
                    repaired += 1;
                    ContentBlock::ToolResult {
                        tool_use_id: id,
                        content: vec![ContentBlock::Text(
                            INTERRUPTED_TOOL_RESULT_TEXT.to_string(),
                        )],
                        is_error: true,
                    }
                })
                .collect();
            out.push(Message::tool_results(synthesized));
        }
    }

    (out, repaired)
}
```

在 `run_loop()`（`agent.rs` 初始化 `TurnState` 处）接入：
```rust
let initial_messages = {
    let mut guard = session.lock().unwrap();
    let (repaired_msgs, repaired) = repair_unpaired_tool_uses(guard.messages().to_vec());
    if repaired > 0 {
        tracing::warn!(
            repaired_tool_results = repaired,
            "repaired unpaired tool_use blocks in session before provider request"
        );
        guard.replace_messages(repaired_msgs.clone());
    }
    repaired_msgs
};
let mut state = TurnState {
    messages: initial_messages,
    turn: 0,
    payload_leases: Vec::new(),
    call_seq: 0,
};
```

在 `yi-agent-rs/crates/yi-agent-core/src/lib.rs` 的 `pub use agent::{ ... };` 中导出 `INTERRUPTED_TOOL_RESULT_TEXT` 与 `repair_unpaired_tool_uses`。

- [ ] **Step 3: 运行新增测试确认 Green**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(repair_unpaired_tool_uses)'
```

- [ ] **Step 4: 提交 Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs
git commit -m "fix(core): repair unpaired tool_use blocks before provider requests"
```

---

### Task 3: 在 `yi-agent-core` `act_phase` 隔离所有工具 panic 并新增 `AgentError::Internal`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`

- [ ] **Step 1: 编写工具 panic 隔离失败测试（TDD Red）**

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的测试模块新增：
1. `act_phase_catches_tool_panic_and_returns_error_tool_result`：注册一个在 `call_stream` 内 `panic!("simulated tool crash")` 的 mock `Tool`；mock provider 第一轮返回 `ToolUse("p1", "panicking_tool")`、第二轮校验收到的 `ToolResult` 为 `is_error: true` 且文本包含 `"simulated tool crash"` 并返回正常文本结束。断言事件流收到 `AgentEvent::ToolResult { id: "p1", result }`（`result.is_error == true`）以及 `AgentEvent::Done`，`run_loop` 不崩溃。
2. `act_phase_parallel_tool_panic_does_not_abort_sibling_tool`：同一轮并行调用 `panicking_tool`（`id: "p1"`）和正常工具 `ok_tool`（`id: "p2"`），断言两个工具的 `ToolResult` 均按序写入 session（`p1` 为 `is_error: true`，`p2` 为 `is_error: false` 且保留输出），`run_loop` 正常完成。

- [ ] **Step 2: 运行测试确认 Red（修复前 `run_loop` task 会 panic）**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(act_phase_catches_tool_panic) | test(act_phase_parallel_tool_panic)'
```

- [ ] **Step 3: 实现 `act_phase` panic 隔离与 `AgentError::Internal`**

1. 在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的 `AgentError` 新增变体：
   ```rust
   #[error("internal agent error: {0}")]
   Internal(String),
   ```
2. 在 `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` 的 `provider_retry_failure` 穷尽匹配中补充 `| AgentError::Internal(_)`（返回 `None`）。
3. 在 `agent.rs` 新增辅助函数 `panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String`，并在 `act_phase`（`tokio::select!` 内）将：
   ```rust
   r = tool.call_stream(input.clone(), event_tx) => r,
   ```
   替换为：
   ```rust
   r = std::panic::AssertUnwindSafe(tool.call_stream(input.clone(), event_tx)).catch_unwind() => {
       match r {
           Ok(res) => res,
           Err(payload) => {
               let msg = panic_payload_message(&*payload);
               tracing::error!(tool = %name, id = %id, panic = %msg, "tool call panicked");
               ToolResult::error(format!("tool `{name}` panicked: {msg}"))
           }
       }
   }
   ```
   注意确认 `futures::FutureExt` 已在 `agent.rs` 导入。

- [ ] **Step 4: 运行 `yi-agent-core` 与 `yi-agent-subagent` 测试确认 Green**

```bash
cd yi-agent-rs && just test-crate yi-agent-core && just test-crate yi-agent-subagent
```

- [ ] **Step 5: 提交 Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-subagent/src/lib.rs
git commit -m "fix(core): isolate tool call panics in act_phase and add AgentError::Internal"
```

---

### Task 4: 在 `yi-agent-app-server` 落盘前修复悬垂 `tool_use` 并在流异常关闭时补发失败终结事件

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`

- [ ] **Step 1: 编写失败测试（TDD Red）**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` 新增两个测试：
1. `persist_and_finish_turn_repairs_unpaired_tool_use_before_writing_store`：
   - 构造一个 `Agent`，其 `Session` 末尾或中间带有未配对的 `Assistant(ToolUse("t1"))`。
   - 调用 `persist_and_finish_turn(...)` 后从 `ThreadStore` 读回 `messages`，断言 `ToolUse("t1")` 后紧跟一条 `Role::Tool` 的合成错误 `ToolResult("t1")`（`is_error: true`）。
2. `turn_driver_emits_failed_completion_when_event_stream_drops_without_terminal_event`：
   - 验证当事件流未发送 `Done`/`Error`/`Cancelled` 就提前关闭时，异常关闭收尾辅助函数（或直接驱动 `turn_driver`）通过 `translator` 产出 `Notification::TurnCompleted { status: TurnStatus::Failed, error: Some(_), .. }`，记录对应终结时刻（`translator.completed_at() > 0`），并正常落盘无悬垂 `tool_use` 的消息。

- [ ] **Step 2: 实现 `persist.rs` 落盘前修复**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs` 的 `persist_and_finish_turn` 中，将构造 `persisted_messages` 的代码改为：
```rust
let (repaired_messages, repaired) =
    yi_agent_core::repair_unpaired_tool_uses(agent.session().messages().to_vec());
if repaired > 0 {
    eprintln!(
        "[app-server] repaired {repaired} unpaired tool_use block(s) before persisting thread {thread_id}"
    );
}
let persisted_messages = if agent.config().preserve_thinking {
    repaired_messages
} else {
    yi_agent_core::strip_thinking(&repaired_messages)
};
```

- [ ] **Step 3: 实现 `turn_driver.rs` 流异常关闭兜底**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` 中：
1. 在 `let mut turn_completed_normally = false;` 旁边新增：
   ```rust
   let mut saw_terminal_event = false;
   ```
2. 在遍历 `notifications` 处理 `TurnCompleted` 时：
   ```rust
   if let crate::protocol::Notification::TurnCompleted { status, .. } = &n {
       saw_terminal_event = true;
       if matches!(status, crate::protocol::TurnStatus::Completed) {
           turn_completed_normally = true;
       }
   }
   ```
3. 在 `select!` 循环退出后、`let turn_completed_at = ...` 之前，处理 `!saw_terminal_event`：
   ```rust
   if !saw_terminal_event {
       let err = yi_agent_core::AgentError::Internal(
           "agent loop ended unexpectedly without a terminal event".into(),
       );
       for n in translator.on_event(yi_agent_core::AgentEvent::Error(err)) {
           if let crate::protocol::Notification::ItemCompleted { item, .. } = &n {
               completed_items.push(item.clone());
           }
           let _ = write_notification(&hub, &n).await;
       }
   }
   ```
   （若便于单测，可将这段收尾逻辑提炼成一个小辅助函数 `finalize_abrupt_stream_end(...)` 供 `turn_driver` 和单测共同调用。）

- [ ] **Step 4: 运行 `yi-agent-app-server` 测试确认 Green**

```bash
cd yi-agent-rs && just test-crate yi-agent-app-server
```

- [ ] **Step 5: 提交 Task 4**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs
git commit -m "fix(app-server): repair tool_use on persist and emit failure on abrupt stream close"
```

---

### Task 5: 同步项目进度文档与全量 CI 验证

**Files:**
- Modify: `docs/project-management/yi-agent-tools.md`
- Modify: `docs/project-management/yi-agent-core.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: 更新 `docs/project-management/` 模块清单与汇总计数**

在对应模块文件中以 `[x]` 登记本次完成的修复项与可验证判据（代码路径与测试命令），并同步更新 `docs/project-management/README.md` 计数（禁用 `[~]`）。

- [ ] **Step 2: 格式化并运行全量 CI**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
```

确保 `just ci` 全绿无任何 warning 或失败。

- [ ] **Step 3: 提交进度文档**

```bash
git add docs/project-management/
git commit -m "docs(pm): record PDF extract panic fix and tool_use repair"
```

- [ ] **Step 4: 合并回 `main` 并在 `main` 复跑 `just ci`**

在主仓库 `main` 执行 `git merge --no-ff <branch>`，清理分支与 worktree，最后在 `yi-agent-rs/` 下再执行一次 `just ci` 确认合并后全绿。
