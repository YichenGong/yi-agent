# App-Server `ToolExit`/`ToolTimeout` 与 `ToolResult` 合并时序修复设计

- **日期**：2026-12-30
- **范围**：`yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`
- **背景来源**：`codex-ces` E2E 回归（批次 `20261230_180015`）Case 12 `call_37` 排查——成功执行的 `bash` 命令在 `item/completed` 中丢失了 `result` 文本与 `exit: 0` 头，导致下游解析为 `exitCode=null`。

---

## 1. 问题根因

在工具流式执行链路中，`ToolExit` / `ToolTimeout` 几乎总是**先于** `ToolResult` 到达 `yi-agent-app-server::translate::Translator`：

1. `yi-agent-tools/src/shell/bash.rs`：
   - 正常结束：第 682 行先 `tx.send(ToolEvent::Exit { code: exit_code }).await`，之后第 729–735 行才返回 `ToolResult::text("cwd: ...\nexit: <n>\nstdout:\n...\nstderr:\n...")`（注意：非零退出码时 `ToolResult::text` 的 `is_error` 仍为 `false`）。
   - 超时结束：第 536/546 行先 `tx.send(ToolEvent::Timeout).await`，第 682 行再 `tx.send(ToolEvent::Exit { code: exit_code }).await`，第 695–701 行才返回 `ToolResult::error("cwd: ...\ncommand timeout after ...")`。
2. `yi-agent-core/src/agent.rs`：
   - 第 2976–3012 行将 `ToolEvent::Exit` / `ToolEvent::Timeout` 实时转发为 `AgentEvent::ToolExit` / `AgentEvent::ToolTimeout`；
   - 第 3038–3046 行用户手动 kill 工具时，也先发 `AgentEvent::ToolExit { id, code: None }`，随后第 3068–3073 行才发送 `AgentEvent::ToolResult`。
3. `yi-agent-app-server/src/translate.rs`（缺陷所在）：
   - `AgentEvent::ToolExit`（第 693–700 行）和 `AgentEvent::ToolTimeout`（第 701–703 行）直接调用 `self.complete_tool(&id, status, None, Vec::new(), &mut out)`；
   - `complete_tool`（第 485–510 行）立即发出 `result: None` 的 `Notification::ItemCompleted` 并 `self.tool_items.remove(call_id)`；
   - 随后到达的 `AgentEvent::ToolResult`（第 683–692 行）查不到 `call_id`，在 `complete_tool` 入口直接 `return`（no-op），**整段结果文本（含 `cwd:`、`exit: <n>`、`stdout:`、`stderr:`、超时/kill 报错信息）及图片引用全部被静默丢弃**。
   - 现有单测 `tool_result_then_exit_does_not_double_complete`（第 2174 行）只验证了 `ToolResult → ToolExit` 顺序，未覆盖运行时真实的 `ToolExit → ToolResult` 与 `ToolTimeout → ToolResult` 顺序。

---

## 2. 设计目标与非目标

### 目标
1. 当 `ToolExit` 或 `ToolTimeout` 先于 `ToolResult` 到达时，保留其状态语义，**等待 `ToolResult` 到达后再合并发出唯一一次 `Notification::ItemCompleted`**，完整携带 `result: Some(rendered)` 与 `images`。
2. 保留非零退出码与超时的失败语义：即使 `bash` 对非零退出码返回 `ToolResult::text`（`is_error == false`），合并后的 `Item::ToolCall.status` 仍必须为 `ToolStatus::Failed`。
3. 保留多事件单调失败语义：若先收到 `ToolTimeout`（或非零 `ToolExit`）将状态标为 `Failed`，后到的 `ToolExit` 不得将其覆盖回 `Completed`。
4. 保持幂等与反向顺序兼容：若因异步调度 `ToolResult` 先于 `ToolExit`/`ToolTimeout` 到达，仍然只发出一次 `Notification::ItemCompleted`，后到的 `ToolExit`/`ToolTimeout` 保持 no-op。
5. 保持 turn 终结兜底不卡死：若某个工具在收到 `ToolExit`/`ToolTimeout` 后、尚未等到 `ToolResult` 时 turn 就收到 `Done` / `Cancelled` / `Error`，`finalize_open_tools` 仍会将其关闭并移出 `tool_items`，且优先采用已记录的 `pending_status`（如 `ToolExit { code: Some(0) }` → `Completed`，否则回退到 `fallback_status`）。

### 非目标
- 不修改线协议（`Notification::ItemCompleted` / `Item::ToolCall` JSON 结构不变）。
- 不修改 `yi-agent-core`、`yi-agent-tools` 或 `codex-ces` bridge。
- 不改变非流式工具（仅发 `ToolResult`、不发 `ToolExit`）的既有行为。

---

## 3. 详细设计

### 3.1 `ToolItem` 状态扩展

在 `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` 的 `ToolItem` 中新增 `pending_status: Option<ToolStatus>`：

```rust
struct ToolItem {
    item_id: String,
    name: String,
    input: Value,
    /// 入参仍在流式生成时的累积状态；`ToolCall`（完整入参到达）之后清空。
    streaming: Option<crate::streaming_tool::StreamingToolState>,
    /// 已收到的提前终结状态（来自 `ToolExit` / `ToolTimeout`），等待后续
    /// `ToolResult` 到达时一起合并发出 `item/completed`。
    /// 一旦被置为 `ToolStatus::Failed`，后续 `ToolExit` 不得将其改回 `Completed`。
    pending_status: Option<ToolStatus>,
}
```

`ToolCall` 与 `ToolCallStart` 两处构造 `ToolItem` 时均初始化 `pending_status: None`。

### 3.2 `record_tool_end_status` 辅助方法

在 `Translator` 上新增私有方法：

```rust
/// 记录 `ToolExit` / `ToolTimeout` 带来的提前终结状态，不立即关闭条目。
///
/// 若 `call_id` 已被先到的 `ToolResult` 消费并移出 `tool_items`，此处自然为 no-op。
/// 状态单调性：已记录 `Failed` 时（例如先 `ToolTimeout` 后 `ToolExit`），不得被后到的
/// `Completed` 覆盖。
fn record_tool_end_status(&mut self, call_id: &str, status: ToolStatus) {
    let Some(tool) = self.tool_items.get_mut(call_id) else {
        return;
    };
    match (&tool.pending_status, &status) {
        (Some(ToolStatus::Failed), ToolStatus::Completed) => {}
        _ => tool.pending_status = Some(status),
    }
}
```

### 3.3 事件分支调整

1. **`AgentEvent::ToolExit { id, code }`**：
   - 将 `code == Some(0)` 映射为 `ToolStatus::Completed`，其余（`Some(n)` / `None`）映射为 `ToolStatus::Failed`；
   - 调用 `self.record_tool_end_status(&id, status);`，**不再**立即调用 `complete_tool`。
2. **`AgentEvent::ToolTimeout { id }`**：
   - 调用 `self.record_tool_end_status(&id, ToolStatus::Failed);`，**不再**立即调用 `complete_tool`。
3. **`AgentEvent::ToolResult { id, result }`**：
   - 读取 `pending_status` 并与 `result.is_error` 合并：
     ```rust
     let pending = self
         .tool_items
         .get(&id)
         .and_then(|tool| tool.pending_status.clone());
     let status = if result.is_error || matches!(pending, Some(ToolStatus::Failed)) {
         ToolStatus::Failed
     } else {
         pending.unwrap_or(ToolStatus::Completed)
     };
     let rendered = render_content(&result.content);
     let images = image_refs_from(&result.content);
     self.complete_tool(&id, status, Some(rendered), images, &mut out);
     ```
4. **`finalize_open_tools(&mut self, fallback_status: ToolStatus, out: &mut Vec<Notification>)`**：
   - 遍历 `self.tool_items` 时，每个未关闭工具取 `tool.pending_status.clone().unwrap_or_else(|| fallback_status.clone())` 作为最终状态并调用 `complete_tool(&call_id, status, None, Vec::new(), out)`。
5. **同步更新 `Translator` 顶部文档注释**（第 121–122 行）：说明条目在收到 `ToolResult` 或 turn 终结事件时被移除（`ToolExit`/`ToolTimeout` 仅暂存状态等待 `ToolResult` 合并）。

---

## 4. 状态转换矩阵

| 事件序列 | 发出 `ItemCompleted` 时机 | 最终 `status` | 最终 `result` |
|---|---|---|---|
| `ToolCall` → `ToolExit(0)` → `ToolResult(is_error=false, text)` | `ToolResult` | `Completed` | `Some(text)` |
| `ToolCall` → `ToolExit(2)` → `ToolResult(is_error=false, text)` | `ToolResult` | `Failed` | `Some(text)` |
| `ToolCall` → `ToolExit(None)` → `ToolResult(is_error=true, text)` | `ToolResult` | `Failed` | `Some(text)` |
| `ToolCall` → `ToolTimeout` → `ToolExit(None)` → `ToolResult(is_error=true, text)` | `ToolResult` | `Failed` | `Some(text)` |
| `ToolCall` → `ToolTimeout` → `ToolExit(0)` → `ToolResult(is_error=false, text)` | `ToolResult` | `Failed` | `Some(text)` |
| `ToolCall` → `ToolResult(is_error=false, text)` → `ToolExit(0)` | `ToolResult`（`ToolExit` no-op） | `Completed` | `Some(text)` |
| `ToolCall` → `ToolExit(0)` → `Done`（无 `ToolResult`） | `Done` (`finalize_open_tools`) | `Completed` | `None` |
| `ToolCall` → `ToolExit(2)` / `ToolTimeout` → `Done`（无 `ToolResult`） | `Done` (`finalize_open_tools`) | `Failed` | `None` |
| `ToolCall` → `Cancelled`（无 `ToolExit`/`ToolResult`） | `Cancelled` (`finalize_open_tools`) | `Failed` | `None` |

---

## 5. 验证标准

- `yi-agent-app-server` 单元测试全绿，包含上表全部状态转换场景。
- 在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci-fast` / `just ci` 全绿。
