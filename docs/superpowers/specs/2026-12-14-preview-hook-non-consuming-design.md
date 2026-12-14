# 实时预览钩子改为纯旁观模式（修复工具调用结果被吞与收尾误标失败）

- 日期：2026-12-14
- 状态：Draft
- 模块：`yi-agent-app-server`（`server/driver/turn_driver.rs`）

## 1. 背景与根因

当实验开关 `live_preview` 在 dev 构建下开启时，一个会话执行完成后，界面末尾会集中出现大量状态为 `failed`、且无结果文本的工具调用卡片。在实测会话「看板 · 2026-12-13-dead-code-legacy-cleanup-design」中，125 个工具调用里有 55 条被标为 `failed`，交叉核对执行 trace 后确认其中 53 条（含末尾连续 51 条）实际 `is_error = false`，仅 2 条 bash 超时为真失败。

根因位于 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` 的事件循环（commit `9e735903` 引入）：

1. **`ToolCall` 被消费（`:795-811`）**：当 `preview_active && matches!(name.as_str(), "write" | "edit")` 时，match 臂抓完预览基线并写入 `preview_pending` 后直接结束，不再落入下方的 `Some(e) => translator.on_event(e)`。结果 `write`/`edit` 工具连 `item/started` 都没有发给翻译器与客户端。
2. **所有成功的 `ToolResult` 被消费（`:816-847`）**：match 臂的守卫是 `preview_active && !result.is_error`，不检查工具名或 `preview_pending` 中是否存在该 `id`。因此只要 `preview_active` 为真，**所有**成功工具的 `ToolResult` 都会命中该臂并在执行 `preview_pending.remove(&id)`（对非 `write`/`edit` 返回 `None`）后被静默丢弃，从不进入 `translator.on_event`。
3. **兜底放大后果（`translate.rs:429-448`）**：
   - `bash` 类工具另有独立的 `ToolExit` 通道（`translate.rs:509-516`）会把卡片以 `result: None` 关掉，所以勉强显示为 `completed`（但仍然丢失了 `result` 字段与图片引用）；
   - 所有非 bash 工具（`read`、`Skill`、`spawn_agent`、`inspect_agent`、`wait_agent`、`process_read`、`process_start` 等）只能靠 `ToolResult` 关闭，因此一直留在 `translator.tool_items` 里；
   - Turn 结束时 `Translator::finish_turn` 无条件调用 `finalize_open_tools(ToolStatus::Failed)`，遍历 `HashMap::keys()` 为所有未关闭工具批量发出 `ItemCompleted { status: Failed, result: None }` 并持久化到 `thread_items` 末尾。

同时，仓库中没有任何带 `with_preview_gate(constant(true))` 的 `run_thread_driver` 端到端测试，导致这两处吞事件缺陷在合入时未被捕获。

## 2. 目标与非目标

### 目标

1. 在 `preview_active == true` 时，实时预览钩子只做**只读旁观**（`&AgentEvent`），绝不消费、改写或截断流向 `translator.on_event` 的任何 `AgentEvent`。
2. `write` / `edit` 工具在预览开启时照常发出 `ItemStarted` 与 `ItemCompleted`（带 `Completed` 状态与真实 `result`），同时预览基线捕获、步进快照录制与 `PreviewSnapshotAdded` 广播保持原有语义。
3. 非 `write` / `edit` 工具（如 `read`、`bash`、`spawn_agent` 等）在预览开启时照常收到 `ToolResult`，以真实状态和完整 `result` 关闭，不再被 `finish_turn` 误标为 `failed`。
4. 当 `write` / `edit` 执行失败（`result.is_error == true`）时，预览钩子必须清理 `preview_pending` 中残留的 `id`（避免本轮内无用条目堆积），且不调用 `record_step`，同时原事件仍照常交给 `translator` 产出 `Failed` 卡片。
5. 补齐 `preview_active == true` 的 `run_thread_driver` 回归测试，覆盖非编辑工具成功、`write` 工具成功（验证工具卡片与预览快照双双产出）、`write` 工具失败（验证不产出快照但产出失败卡片）三条路径。

### 非目标

- 不回写或修复已落盘的历史会话数据库记录。
- 不修改 `Translator::finish_turn` / `finalize_open_tools(ToolStatus::Failed)` 的兜底语义（真实取消/异常中断时未完成工具仍应收口为失败）。
- 不修改 `live_preview` 开关的默认策略或前端展示逻辑。

## 3. 设计方案

### 3.1 旁观辅助函数（推荐方案）

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` 中抽取一个独立的旁观函数 `observe_preview_event`：

```rust
async fn observe_preview_event(
    event: &yi_agent_core::AgentEvent,
    preview_pending: &mut HashMap<String, std::path::PathBuf>,
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    turn_id: &str,
    preview_storage_root: &std::path::Path,
    hub: &Arc<crate::broadcast::Broadcaster>,
)
```

签名只借用 `&AgentEvent`，从类型系统层面保证它**不可能**消费或截断事件。

内部行为：

1. `AgentEvent::ToolCall { id, name, input }` 且 `matches!(name.as_str(), "write" | "edit")`：
   - 从 `input.get("path").and_then(|v| v.as_str())` 解析 `rel`；
   - 调用 `store.preview_store(thread_id, preview_storage_root).capture_baseline_if_needed(&rel)`，失败仅记 `tracing::warn!`；
   - `preview_pending.insert(id.clone(), rel)`。
2. `AgentEvent::ToolResult { id, result }`：
   - 无论 `result.is_error` 真假，先 `let Some(rel) = preview_pending.remove(id) else { return; };`（失败时也把 pending 条目清掉，避免泄漏）；
   - 若 `result.is_error` 为真，直接返回，不调用 `record_step`、不发 `PreviewSnapshotAdded`；
   - 若 `!result.is_error`，调用 `record_step(Some(turn_id.to_string()), std::slice::from_ref(&rel), preview_summary_for(&rel))`，成功时广播 `Notification::PreviewSnapshotAdded`，失败仅记 `tracing::warn!`。
3. 其它 `AgentEvent` 变体：直接返回（no-op）。

### 3.2 事件循环接线

在 `run_thread_driver` 的 `match ev` 中：

- 删除原来第 795–847 行两个吞事件的 `Some(AgentEvent::ToolCall ...)` / `Some(AgentEvent::ToolResult ...)` 分支；
- 在 `Some(e)` 分支顶部（插话分流与 `translator.on_event` 之前），加上：

```rust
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

### 3.3 顺序与不变量

- 对 `ToolCall`：旁观在 `translator.on_event` 之前执行；由于 `ToolCall` 发出时尚未落盘，基线捕获仍在工具执行前完成（保持原有的 precedes-mutation 不变量）。
- 对 `ToolResult`：旁观发出 `PreviewSnapshotAdded`，随后 `translator.on_event` 发出 `ItemCompleted` 并写入 `completed_items`。两条通知均在 `TurnCompleted` 之前到达客户端。
- 当 `preview_active == false`：整个 `if preview_active` 短路，零磁盘读写、零额外分配。

### 3.4 方案取舍

- **备选 A**：保留两个 match 臂，在每个臂末尾重新拼回 `AgentEvent` 再喂给 `translator`。缺点是把 `translator` 处理与 `completed_items` / `checkpoint_dirty` 落盘逻辑复制两份，极易漂移。
- **推荐方案（旁观函数 + `&AgentEvent`）**：事件处理入口唯一，类型层面杜绝消费事件，且 `observe_preview_event` 可独立单测。

## 4. 测试策略

1. **驱动集成回归测试**（`yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`）：
   - 使用 `ThreadStore::new(...).with_preview_gate(crate::preview_gate::constant(true))` 启动真实的 `run_thread_driver`。
   - 用一个自定义 mock provider + 真实/轻量 `ToolRegistry` 在同一个 turn 内依次调用：
     1. 非编辑工具（如 `read` 或自定义只读工具）成功返回；
     2. `write` 工具成功写入临时工作区文件；
     3. `write` 工具失败返回（`is_error = true`）。
   - 断言：
     - 客户端收到的通知流中，三次工具调用均各自产生配对的 `item/started` 与 `item/completed`；
     - 非编辑工具与成功的 `write` 工具的 `status == "completed"` 且 `result` 包含真实输出文本；
     - 失败的 `write` 工具的 `status == "failed"` 且 `result` 包含错误文本；
     - 客户端收到恰好 1 条 `preview/snapshotAdded`（对应成功的 `write`，失败的 `write` 与非编辑工具不产生快照）；
     - 持久化落盘的 `thread_items` 中恰好只有 3 条工具调用，无末尾多出的假 `failed` 条目。
2. **门禁验证**：
   - `cargo test -p yi-agent-app-server` 全部通过；
   - `cargo fmt --all`；
   - `just ci` 全绿。

## 5. 风险与回滚

- **风险**：极低。只改动单文件事件分流，且不改变任何协议字段或持久化格式。
- **回滚**：单个 commit 可直接 revert。
