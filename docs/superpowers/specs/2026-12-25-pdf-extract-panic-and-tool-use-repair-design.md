# PDF 单页提取 panic、工具执行隔离与悬垂 `tool_use` 自愈设计文档

- **日期**：2026-12-25
- **状态**：已确认，待实现

---

## 1. 背景与根因

在会话 `thread-b6a59254-b009-43cf-86ea-78caa78dfc96`（使用 `HORIZON-GM-Neon` / Gemini OpenAI 兼容网关）中，用户上传 PDF 后触发 `read_document`，随后前端长时间停留在「执行中」，再次发送消息后会话永久报 400：

```text
provider error: invalid request: 400: {"error":{"message":"Please ensure that the number of function response parts is equal to the number of function call parts of the function call turn.","type":"upstream_error","code":"invalid_tool_call_format"}}
```

排查定位出一条由 3 个独立缺陷串联构成的故障链：

1. **直接触发点（`yi-agent-tools` `single_page_pdf`）**：
   - `yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs` 中 `single_page_pdf()` 通过 `lopdf::Document::with_version("1.5")` 创建新文档并直接 `out.objects.insert(*id, obj.clone())`，**未更新 `out.max_id`**（保持为 `0`）。
   - `out.save_to(&mut buf)` 写出 PDF 1.5 XRef Stream 时，`lopdf` 为 XRef Stream 分配对象编号 `out.max_id + 1 = 1`（`1 0 obj`），**覆写了原 PDF 的 `1 0 obj`**。
   - 当原 PDF 的 `1 0 obj` 为页面字体字典（例如 ReportLab 生成的 PDF `/Font 1 0 R`）或其他关键对象时，被覆写为 `Stream` 后，`pdf-extract` 在处理 `Tf` 操作符读取 `/Font` 字典时触发 `expect("wrong type")` panic。
2. **工具 panic 隔离缺失（`yi-agent-tools` + `yi-agent-core`）**：
   - `extract_pdf()` 直接调用 `pdf_extract::extract_text_from_mem(&page_bytes)`，未做 `catch_unwind`。
   - `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的 `act_phase()` 在 `run_loop` 所在 tokio task 内直接 `await tool.call_stream(...)`，无 panic 隔离。
   - 任意工具（或第三方解析库）发生 panic 会直接 unwind 击穿 `run_loop` task，跳过 `observe_phase`（未写入 `ToolResult`）以及取消路径的 `abort_run`（未清理尾部悬垂 `ToolUse`）。
3. **异常收尾与历史自愈缺失（`yi-agent-app-server` + `yi-agent-core`）**：
   - `run_loop` 崩溃后 drop 事件通道 `tx`，`turn_driver.rs` 在 `None => break` 退出事件循环，**未补发 `TurnCompleted(Failed)`**（导致前端停留在执行中），随后在 `persist_and_finish_turn` 中直接把带悬垂 `Assistant(ToolUse)` 的 `session.messages()` 落盘到 `threads.db`。
   - 下一次用户发送消息时，新 `User` 消息直接追加在悬垂 `Assistant(ToolUse)` 之后。已有的 `fork_prefix_len` / `safe_cancel_truncate_len` 只裁剪末尾悬垂项，无法修复夹在历史中间的未配对 `ToolUse`，导致该会话后续所有请求永久被上游模型以 400 拒绝。

---

## 2. 目标与非目标

### 目标

1. 修复 `single_page_pdf()` 对象编号覆写缺陷，并对 `pdf_extract` 解析调用加 `catch_unwind` 防御。
2. 在 `yi-agent-core` `act_phase` 中对所有工具调用实现 panic 隔离，将 panic 转为 `ToolResult::error(...)`，保证单工具 panic 不击穿 `run_loop`、不破坏并行工具执行且完整回收 `tool_call_tokens`。
3. 新增纯函数 `repair_unpaired_tool_uses()`，在 `run_loop` 发请求前和 `persist_and_finish_turn` 落盘前自动补齐缺失的合成错误 `ToolResult`，使新会话绝不落盘悬垂 `tool_use`，且**已受损的旧会话（包括 `thread-b6a59254-b009-43cf-86ea-78caa78dfc96`）下次交互可原地自愈**。
4. 在 `turn_driver.rs` 事件流未收到终结事件就意外关闭时，通过 `translator` 补发 `TurnCompleted(Failed)` 并落盘安全历史，防止前端永久卡在执行中。

### 非目标

- 不修改 `fork_prefix_len` / `safe_cancel_truncate_len` 的取消回滚语义（用户主动取消 ACT 阶段仍按既有策略裁掉尾部未观察的 `assistant(tool_use)`）。
- 不做数据库离线迁移脚本：已受损会话在下次加载进入 `run_loop` 时自动修复并由本轮正常落盘覆盖写回。
- 不替换 `pdf-extract` 或 `lopdf` 依赖。

---

## 3. 详细设计

### 3.1 `yi-agent-tools`：修复 `single_page_pdf` 并防御 `pdf_extract` panic

位置：`yi-agent-rs/crates/yi-agent-tools/src/fs/read_document.rs`

1. **`single_page_pdf()` 修复**：
   - 插入新建的 `pages_id`（`max_id + 1`）与 `catalog_id`（`max_id + 2`）后，显式设置：
     ```rust
     out.max_id = catalog_id.0;
     ```
   - 这样 `out.save_to(&mut buf)` 在写入 PDF 1.5 XRef Stream 时会分配 `catalog_id.0 + 1`，与原 PDF 所有对象（包括 `1 0 obj`）及新建 `Pages`/`Catalog` 零冲突。
2. **`extract_pdf()` 加 `catch_unwind`**：
   - 提取辅助函数 `extract_pdf_page_text(page_bytes: &[u8], page_num: u32) -> Result<String, ToolsError>`：
     ```rust
     match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
         pdf_extract::extract_text_from_mem(page_bytes)
     })) {
         Ok(Ok(text)) => Ok(text),
         Ok(Err(e)) => Err(ToolsError::DocumentParse(format!("pdf extract failed: {e}"))),
         Err(payload) => Err(ToolsError::DocumentParse(format!(
             "pdf extract panicked on page {page_num}: {}",
             panic_payload_message(&*payload)
         ))),
     }
     ```
   - `panic_payload_message` 同时提取 `&str` 和 `String` payload，其他类型兜底为 `"unknown panic payload"`。

### 3.2 `yi-agent-core`：`act_phase` 通用工具 panic 隔离

位置：`yi-agent-rs/crates/yi-agent-core/src/agent.rs`

1. 在 `act_phase` 的单个工具执行分支中，用 `futures::FutureExt::catch_unwind` 包装 `tool.call_stream(input.clone(), event_tx)`：
   ```rust
   let result = tokio::select! {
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
       _ = call_token.cancelled() => {
           // 保持原逻辑不变
       }
   };
   ```
2. **关键不变量**：
   - 保留 `tokio::select!` 对 `call_token.cancelled()` 的竞态：用户 kill 仍会立刻 drop `call_stream` future，保持原有进程组回收语义。
   - 捕获 panic 后照常执行后续的 `ToolCallTiming` 发送、`tool_calls.lock().unwrap().remove(id.as_str())`、`AgentEvent::ToolResult` 发送，并返回 `(id.clone(), Some(result))` 进入 `observe_phase`。
   - 同一轮并行调用多个工具时，其中一个工具 panic 只影响它自身的 `ToolResult`，不影响同轮其他工具和整个 `run_loop`。

### 3.3 `yi-agent-core`：历史未配对 `tool_use` 自愈（方案 A）

位置：`yi-agent-rs/crates/yi-agent-core/src/agent.rs`（并在 `yi-agent-core/src/lib.rs` re-export）

1. **新增纯函数**：
   ```rust
   pub const INTERRUPTED_TOOL_RESULT_TEXT: &str =
       "Tool execution did not complete (interrupted before returning a result).";

   /// 扫描消息序列，为任何缺少对应 `ToolResult` 的 `Assistant(ToolUse)` 补齐合成错误结果。
   /// 返回 `(修复后的消息列表, 补齐的合成 ToolResult 数量)`。
   pub fn repair_unpaired_tool_uses(messages: Vec<Message>) -> (Vec<Message>, usize)
   ```
2. **修复规则（逐条线性扫描）**：
   - 遇到一条 `Role::Assistant` 消息，按出现顺序提取其 `content` 中全部 `ContentBlock::ToolUse { id, .. }` 的 `id` 列表 `expected_ids`。若为空，原样保留。
   - 若 `expected_ids` 非空，查看紧随其后的下一条消息 `next`：
     - **情况 1：`next` 存在且 `next.role == Role::Tool`**
       - 收集 `next.content` 中已有的 `ContentBlock::ToolResult { tool_use_id, .. }` ID 集合 `present_ids`。
       - 对 `expected_ids` 中每个不在 `present_ids` 内的 `id`，向 `next.content` 末尾追加：
         ```rust
         ContentBlock::ToolResult {
             tool_use_id: id,
             content: vec![ContentBlock::Text(INTERRUPTED_TOOL_RESULT_TEXT.to_string())],
             is_error: true,
         }
         ```
       - 消耗并输出该 `next` 消息。
     - **情况 2：`next` 不存在，或 `next.role != Role::Tool`**（如紧跟着 `Role::User` 或位于消息末尾）
       - 构造一条新的 `Message::tool_results(...)`，按 `expected_ids` 原顺序为每个 `id` 生成上述合成 `ContentBlock::ToolResult { is_error: true, .. }`，插入在当前 `Assistant` 消息与 `next` 之间（不消耗 `next`）。
   - **保留原 `Assistant` 内容**：不修改或删除 `Assistant` 消息中的 `Text` / `Thinking`（含 `ThinkingToken` 签名）块，兼容 Gemini / Anthropic `preserve_thinking`。
   - **幂等性**：对合法消息序列返回原样且 `repaired == 0`；对输出再次调用必返回 `repaired == 0`。

3. **接入点 1：`run_loop` 入口（请求前底线）**
   - 在 `yi-agent-core/src/agent.rs` `run_loop()` 初始化 `TurnState` 时：
     ```rust
     let (messages, repaired) = {
         let mut guard = session.lock().unwrap();
         let (repaired_msgs, count) = repair_unpaired_tool_uses(guard.messages().to_vec());
         if count > 0 {
             tracing::warn!(
                 repaired_tool_results = count,
                 "repaired unpaired tool_use blocks in session before provider request"
             );
             guard.replace_messages(repaired_msgs.clone());
         }
         (repaired_msgs, count)
     };
     ```
   - 效果：任何受损历史（无论是旧版本落盘、进程崩溃还是异常路径引入）在发往 provider 之前都会被自动修复，且同步写回内存 `Session`，随本轮结束落盘永久治愈。

4. **接入点 2：`persist_and_finish_turn`（落盘前保护）**
   - 在 `yi-agent-app-server/src/server/turn/persist.rs` 构造 `persisted_messages` 时，先对 `agent.session().messages().to_vec()` 执行 `yi_agent_core::repair_unpaired_tool_uses(...)`（若 `repaired > 0` 打 `eprintln!` / `tracing::warn!`），再根据 `preserve_thinking` 决定是否 `strip_thinking`。
   - 效果：保证写入 `threads.db` 的 `thread_context.messages_json` 始终满足 `tool_use` / `tool_result` 配对不变量。

### 3.4 `yi-agent-app-server`：事件流意外关闭兜底

位置：
- `yi-agent-rs/crates/yi-agent-core/src/agent.rs`：`AgentError` 新增变体：
  ```rust
  #[error("internal agent error: {0}")]
  Internal(String),
  ```
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`：
  1. 在 turn 循环中新增状态变量 `let mut saw_terminal_event = false;`，当通知循环匹配到任意状态的 `Notification::TurnCompleted { .. }` 时置 `saw_terminal_event = true`（`turn_completed_normally` 保持仅在 `TurnStatus::Completed` 时置 `true`）。
  2. 在 `None => { ... break; }` 退出事件循环后、调用 `persist_and_finish_turn` 之前，检查 `if !saw_terminal_event`：
     - 构造 `AgentEvent::Error(yi_agent_core::AgentError::Internal("agent loop ended unexpectedly without a terminal event".into()))` 喂给 `translator.on_event(...)`。
     - 将产生的通知按正常路径收集 `ItemCompleted` 到 `completed_items` 并广播给订阅客户端（包括 `TurnCompleted { status: TurnStatus::Failed, error: Some(...) }`）。
     - 随后正常进入 `persist_and_finish_turn`，把已修复的会话历史与失败终结时间落盘，并把 thread 状态切回 `Idle`。

---

## 4. 风险与边界情况

1. **`AssertUnwindSafe` 正确性**：工具执行 panic 后，该工具的 `event_tx` 随 future 一起 drop，转发 task 自然退出；`tool_call_tokens` 仍会在后续显式 remove，不泄漏 token。
2. **用户主动取消 ACT 阶段**：取消路径继续走 `abort_run(tx, inbox, session)`，会按 `safe_cancel_truncate_len` 裁掉尾部未观察的 `assistant(tool_use)` 并发送 `AgentEvent::Cancelled`（`translator` 会产出 `TurnCompleted(Cancelled)`，`saw_terminal_event = true`），因此不会误触发「异常关闭兜底」也不会插入合成 `ToolResult`。
3. **Checkpoint 路径**：周期性 checkpoint 可能在 ACT 阶段落盘；若进程硬崩溃重启由 `promote_partial` 升格后，用户再次发消息进入 `run_loop` 时仍会被 `repair_unpaired_tool_uses` 自动修复，形成双保险。
4. **`AgentError::Internal` 穷尽匹配**：需检查 workspace 内所有 `match` `AgentError` 的位置，补充新变体处理。

---

## 5. 测试与验收计划

1. **`yi-agent-tools` 单元测试（`read_document.rs`）**：
   - 构造 `1 0 obj` 为页面 `/Font` 字典的 PDF（直接用 `lopdf` 构造，无需外部大文件），验证 `single_page_pdf()` 输出中 `1 0 obj` 未被覆写为 XRef Stream，且 `extract_pdf()` 成功返回期望文本。
   - 验证 `extract_pdf_page_text` / panic payload 捕获辅助函数能将 panic 转为 `ToolsError::DocumentParse` 而不向调用方传播 panic。
2. **`yi-agent-core` 单元测试（`agent.rs`）**：
   - `repair_unpaired_tool_uses`：覆盖合法历史零改动、末尾单个/多个悬垂 `ToolUse`、历史中间悬垂 `ToolUse`（后紧跟 `User`）、部分缺失（已有 1 个 `ToolResult` 补齐第 2 个）、保留 `Assistant` 中的 `Text` + `Thinking` 块、重复调用幂等。
   - `act_phase` panic 隔离：
     - 单工具 panic：不崩 `run_loop`，发出 `AgentEvent::ToolResult { is_error: true, .. }`，后续 provider 收到对应错误 `ToolResult` 并正常 `Done`。
     - 并行双工具（一个 panic、一个成功）：两个 `ToolResult` 均按序写入，成功工具结果保留，panic 工具转为错误结果。
   - `run_loop` 受损历史自愈：预先向 `Session` 灌入 `[User, Assistant(ToolUse×2), User("一直在执行中")]`，启动 `run_loop`，断言发给 mock provider 的请求已补齐 2 个 `ToolResult(is_error: true)` 且位于 `Assistant` 与第二个 `User` 之间，同时 `Session` 已被修复。
3. **`yi-agent-app-server` 单元测试**：
   - 验证 `persist_and_finish_turn` 在 session 存在悬垂 `ToolUse` 时落盘的 `messages_json` 已自动配对补齐。
   - 验证 `turn_driver` 在事件流未发出终结事件直接关闭时，广播 `TurnCompleted { status: TurnStatus::Failed, .. }` 并正常回到 `Idle`。
4. **全量验证**：执行 `cargo fmt --all` 与 `just ci` 全绿。
