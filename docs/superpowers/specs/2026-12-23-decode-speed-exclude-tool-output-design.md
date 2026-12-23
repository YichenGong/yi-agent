# Decode 速度排除非 LLM 工具日志设计

## 1. 背景与问题

桌面端推理面板（`InferencePanel`）在工具（尤其是 `bash`）输出实时日志期间，会出现两个异常现象：

1. **Decode 实时速度（`liveTokPerSec` / `decodeTokPerSec`）与波形图被非 LLM 日志污染**：工具大量输出 stdout/stderr 时，实时 decode 速度会按工具日志字节数飙出虚假高 tok/s，并写入速度波形图 `samples`。
2. **推理实时瀑布流（`waterfall`）混入工具日志**：工具执行的日志输出被当成 LLM 正文（`"text"` 通道）打印在推理面板里，看起来像 LLM 在生成这些日志。

### 根因

- 后端 `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` 中，两类语义完全不同的流共用了 `Notification::ItemDelta`（`item/delta`）：
  - `AgentEvent::AssistantText`（`translate.rs:424`）→ `Item::AgentMessage`（真正的 LLM 文本输出）。
  - `AgentEvent::ToolOutputDelta`（`translate.rs:540-548`）→ `Item::ToolCall`（工具执行的实时 stdout/stderr 日志）。
- 前端 `desktop/src/hooks/useNotificationRouter.ts:332-335` 在转发给 `InferenceTelemetryStore` 时未区分 `n.params.item_id` 的归属，将所有 `item/delta` 一律当作 LLM 正文喂给了 `store.onDelta(thread_id, "text", delta)`。

（已核查其他通道无污染：`thread/reasoningDelta` 仅来自 `AgentEvent::ReasoningDelta`，`thread/inference/decodeDelta` 仅来自 `AgentEvent::DecodeDelta`，`AgentEvent::AssistantText` 全仓仅由 `agent.rs:3299` 的 LLM `TextDelta` 产生。）

## 2. 目标与边界

### 目标

- 确保进入 `InferenceTelemetryStore.onDelta` 的数据**严格限于 LLM 自身生成的输出流**（`agentMessage` 正文、`reasoningDelta` 思考流、`inference/decodeDelta` 工具调用入参流）。
- 工具执行期间的 `ToolOutputDelta`（`toolCall` 的 `item/delta`）绝不进入 `arrivals`、`liveTokPerSec`、`samples`、`waterfall`，也不得改写 `phase`。
- 无需修改后端协议（`protocol.rs` / `translate.rs` 保持不变）。

### 非目标

- 不改动工具卡片在主对话区（transcript）的流式日志渲染（`store.applyNotification` 照常接收所有 `item/delta`）。
- 不改动 `onCallCompleted` 中基于服务端 `usage.output_tokens / decode_ms` 的权威结算公式。

## 3. 详细设计

在桌面端建立两道防线：

### 3.1 第一道防线：路由层按 `item.type` 过滤 `item/delta`

位置：`desktop/src/hooks/useNotificationRouter.ts`

1. 在路由作用域内维护轻量集合 `agentMessageIdsByThread = new Map<string, Set<string>>()`，记录每个会话当前活跃的 `agentMessage` 的 `item.id`：
   - **始终维护（不受 `inferenceTelemetry.enabled()` 门控）**，确保用户在 LLM 输出中途打开遥测开关时，已打开的 `agentMessage` 仍能被正确识别。
   - `item/started` 且 `n.params.item.type === "agentMessage"`：将 `n.params.item.id` 加入对应 `thread_id` 的集合。
   - `item/completed` 且 `n.params.item.type === "agentMessage"`：从集合删除 `n.params.item.id`（集合为空时 `delete(thread_id)`，避免内存泄漏）。
   - `turn/started` / `turn/completed`：清理对应 `thread_id` 的集合。
2. 当 `inferenceTelemetry?.enabled()` 为 `true` 且收到 `item/delta` 时：
   - 仅当 `agentMessageIdsByThread.get(n.params.thread_id)?.has(n.params.item_id)` 为 `true` 时，才调用 `store.onDelta(n.params.thread_id, "text", n.params.delta)`。
   - `toolCall` 或其他非 `agentMessage` 的 `item/delta` 一律跳过遥测转发（仍照常往下走到主对话渲染逻辑）。

### 3.2 第二道防线：Store 层在调用结束后静默 `onDelta`

位置：`desktop/src/lib/inferenceTelemetry.ts`

1. 在 `ThreadState` 中新增 `callCompleted: boolean`（初始 `false`）：
   - `onCallStarted`：置 `false`（进入新一轮 LLM 调用，接受增量）。
   - `onCallCompleted`：置 `true`（本次 LLM 调用已结束，此后工具执行期间不再接受任何增量）。
   - `onTurnStarted` / `onTurnCompleted`：置 `false`（重置回合级状态，保证中途开开关或新回合首个未见 `onCallStarted` 的增量不受误伤）。
2. 在 `onDelta` 入口增加守卫：
   ```ts
   if (state.callCompleted) return;
   ```
   - 即使上游在工具执行期误发或延迟送达任何 `onDelta`，也不会再污染 `liveTokPerSec`、`samples`、`waterfall` 或把 `phase` 错误拉回 `"decode"`。

## 4. 验证策略

- **路由单元测试**（`desktop/src/hooks/useNotificationRouter.test.ts`）：
  - `item/started(agentMessage)` → `item/delta(agentMessage)` 会调用 `store.onDelta(threadId, "text", delta)`。
  - `item/started(toolCall)` → `item/delta(toolCall)` 不会调用 `store.onDelta`（无论遥测开关开着还是中途打开）。
  - `item/completed(agentMessage)` / `turn/completed` 后清理追踪集合，迟到的 delta 不会误放行。
  - 用户在 `agentMessage` 打开后、delta 到达前打开遥测开关，该 `agentMessage` 的 delta 仍能正常进入 `store.onDelta`。
- **Store 单元测试**（`desktop/src/lib/inferenceTelemetry.test.ts`）：
  - `onCallCompleted` 之后、下一次 `onCallStarted` 之前调用 `onDelta`，`liveTokPerSec`、`samples`、`waterfall`、`phase` 均不变化。
  - 下一次 `onCallStarted` 之后调用 `onDelta` 恢复正常记录。
- **前端测试与类型检查**：
  - `cd desktop && npm test -- --run && npx tsc --noEmit` 全绿。
