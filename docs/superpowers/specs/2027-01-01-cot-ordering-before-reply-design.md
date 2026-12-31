# CoT（思考块）排在回复之后的修复设计

- **日期**：2027-01-01
- **状态**：已确认（待看板排期实现）
- **涉及模块**：
  - `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs`（OpenAI Chat 通道流解析）
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`（后端 `completed_items` 落盘顺序）
  - `desktop/src/lib/session.ts`（桌面端实时转录渲染与本地推理块接管）

---

## 1. 问题背景与实证

在最新一批本地会话中，多个模型的 CoT（`Item::Thinking`）在界面和落盘记录里出现在助手回复（`Item::AgentMessage`）甚至工具调用（`Item::ToolCall`）之后，违背「思考在前、回答/行动在后」的阅读与协议契约。

对 `.yi-agent/threads/threads.db` 及运行中 `.partial.json` 核查，问题由两条独立通道与两处下游放大机制共同导致：

### 场景 1：OpenAI Chat 通道（如 `HORIZON-DeepSeek`，`api_style: "chat"`）
- 在 `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs` 中，`OpenaiParser::parse_frame` 收到 `reasoning_content` / `reasoning` / `reasoning_text` 时，实时发出 `ProviderEvent::ReasoningDelta` 并累积到 `self.reasoning_buffer`。
- 但当随后收到正文 `delta.content` 或 `delta.tool_calls` 时，解析器**未**先调用 `self.flush_reasoning_block(&mut events)`，而是拖到整条流结束（`finish_reason` 为 `"stop"`/`"length"`/`"tool_calls"`/`other` 或 `[DONE]`）才 flush，且 `"tool_calls"` 分支甚至先 `finish_tool_calls` 再 `flush_reasoning_block`。
- 后果：`ProviderEvent::ThinkingBlock` 永远晚于本轮正文与工具调用发出。实证会话 `thread-73f3846b` 中 `thread_context.messages_json` 出现 `[Text, ToolUse, Thinking]`、`[Text, Thinking]`，`thread_items` 中有 14 次 `thinking` 紧跟在 `agentMessage` 之后。

### 场景 2：OpenAI Responses 通道（如 `HORIZON-GM-Neon`，走 `/v1/responses`）
- 在 `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs` 中，`ResponsesParser` 在收到 `response.output_item.done`（`item.type == "reasoning"` 且 `encrypted_content` 非空）时发出 `ProviderEvent::ThinkingBlock`。
- 部分上游网关（如 Gemini 适配 `/v1/responses`）把 `reasoning` 的 `output_item.done` 延迟到 `output_text.delta` 甚至 `function_call` 的 `output_item.added` 之后才下发。
- 实证会话 `thread-65a99cb1`（`after_agent=8`）、`thread-ac7ea168`（`after_agent=13`）、`thread-a320fe2f.partial.json` 中，`thread_items` 的单调自增 `item_id` 直接证明 `ThinkingBlock` 晚于 `agentMessage` 和 `toolCall` 到达（例如 `agentMessage(id=34)` → `toolCall(id=35,36)` → `thinking(id=37)`；纯回复轮 `agentMessage(id=40)` → `thinking(id=41)`）。

### 下游放大机制（落盘 + 实时渲染）
1. **后端落盘（`turn_driver.rs` + `translate.rs`）**：
   - `Translator` 收到 `ThinkingBlock` 时立刻发出 `ItemStarted` + `ItemCompleted`；`turn_driver.rs` 按 `ItemCompleted` 到达顺序 `completed_items.push(item)`，并以此写入 `.partial.json` 与 `threads.db`。
   - 当本 step 模型先输出过渡文本再调用工具时，`ToolCallStart` 会提前调用 `finalize_agent_msg()` 发出 `ItemCompleted(agentMessage)`；晚到的 `ThinkingBlock` 随后入队，导致 DB 与 `.partial.json` 的 `seq` 永久固定为 `agentMessage -> thinking -> toolCall`。
2. **前端实时渲染（`desktop/src/lib/session.ts`）**：
   - 当 `agentMessage`（`item/started` / `item/delta`）或 `toolCall` 先于 `ThinkingBlock` 到达时，`Session.apply` 调用 `this.breakReasoningRun()` 清空 `this.openReasoning`。
   - 随后晚到的服务端 `item.type === "thinking"` 无法命中「就地接管 `openReasoning`」，落入 `this.insertAfterLastServerItem(item)`，直接插到已存在的 `agentMessage`（或运行中的 `toolCall`）之后；若前期已收到 `thread/reasoningDelta`，还会留下「回复前一个本地推理块 + 回复后一个服务端思考块」的重复项。

---

## 2. 设计目标与非目标

### 目标
1. **场景 1（源头修复）**：OpenAI Chat 流解析器在收到首段正文 `content` 或 `tool_calls` 之前即刻 flush 已累积的 `reasoning_buffer` 为 `ProviderEvent::ThinkingBlock`，使 `ThinkingBlock` 在 `TextDelta` 和 `ToolUseStart` 之前发出。
2. **场景 2（后端落盘归位）**：即使上游（如 `/v1/responses` 网关）在 `agentMessage` 之后才下发 `ThinkingBlock`，`turn_driver.rs` 写入 `completed_items`（进而落盘到 `.partial.json` 与 `threads.db`）时也将其归位到当前 LLM step 的 `AgentMessage` 之前，且**绝不跨 step 越过前一轮的 `ToolCall`、`UserMessage`、`Interjection` 或已有 `Thinking`**。
3. **场景 2（前端实时渲染归位）**：在桌面端实时流式期间（非历史回放），晚到的服务端 `thinking` 项：
   - 若当前 step 存在被 `agentMessage`/`toolCall` 打断但尚未被接管的本地 `ReasoningItem`，则**就地认领并替换**该本地块（保留其位于回复之前的位置，避免重复两块）；
   - 若当前 step 无本地 `ReasoningItem`（上游未发 `reasoningDelta`），则插在当前 step 已出现的 `agentMessage` 及状态为 `"running"` 的 `toolCall` 之前（同样不越过已完成的 `toolCall`、`userMessage`、已有 `thinking` 或 `notice`）。
4. **凭证与协议不变**：不修改 `ThinkingToken` 凭证回放逻辑，不修改 `thread_context.messages_json` 的序列化格式，不引入新 RPC 通知类型。

### 非目标
- 不对历史已落盘的 `threads.db` 旧记录做数据迁移或冷回放期盲目重排（历史回放仍以服务端落盘顺序为权威，避免破坏不可区分的多步结构）。
- 不修改上游网关协议或强行缓冲整条 `/v1/responses` 流（缓冲整条流会破坏流式首字延迟）。

---

## 3. 详细设计

### 3.1 场景 1：OpenAI Chat 通道提前 flush `reasoning_buffer`

**文件**：`yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs`

在 `OpenaiParser::parse_frame` 处理每个 `choice.delta` 时：
1. 先处理 `reasoning_content` / `reasoning` / `reasoning_text`（既有逻辑：写入 `self.reasoning_buffer` 并 push `ProviderEvent::ReasoningDelta`）。
2. 当 `delta.content` 为非空字符串时：
   - **先**调用 `self.flush_reasoning_block(&mut events)`；
   - **再** `events.push(ProviderEvent::TextDelta(content.to_string()))`。
3. 当 `delta.tool_calls` 为非空数组（`!tool_calls.is_empty()`）时：
   - **先**调用 `self.flush_reasoning_block(&mut events)`；
   - **再**遍历 `tool_calls` 调用 `self.absorb_tool_call_delta(...)`。
4. 在 `finish_reason == "tool_calls"` 分支中，将 `self.flush_reasoning_block(&mut events)` 置于 `self.finish_tool_calls(&mut events)` 之前，保持顺序一致。
5. 保留 `finish_reason`（`"stop"` / `"length"` / `"tool_calls"` / `other`）与 `[DONE]` 处的 `self.flush_reasoning_block(&mut events)` 作为纯思考截断等无正文/工具场景的兜底。

**边界行为验证**：
- 同一个 SSE chunk 同时带 `reasoning_content` 和 `content`：顺序依次为 `ReasoningDelta` → `ThinkingBlock` → `TextDelta`。
- 只有思考没有正文（例如 `finish_reason == "length"` 在思考阶段截断）：`finish_reason` 处兜底 flush，产出 `ThinkingBlock` → `Stop(MaxTokens)`。
- 思考 → 正文 → 再次思考 → 工具：每次 `flush_reasoning_block` 使用 `std::mem::take` 清空缓冲，第一段在正文前 flush，第二段在工具前 flush，互不合并也不乱序。
- 空 `content: ""` 或空 `tool_calls: []` 帧不触发提前 flush，避免把连续思考拆碎。

---

### 3.2 场景 2（后端）：`completed_items` 按当前 step 归位 `Item::Thinking`

**文件**：`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`

定义纯函数 `record_completed_item(completed_items: &mut Vec<Item>, item: Item)`，替换 `turn_driver.rs` 中所有收集 `Notification::ItemCompleted` 的 `completed_items.push(item.clone())` 调用点（共 3 处）：

```rust
/// 将已完成的 item 记入本轮落盘列表。
///
/// 若 `item` 是 `Item::Thinking`，向前跳过末尾连续的 `Item::AgentMessage`
/// （这些是当前 LLM step 中因 `ToolCallStart` 提前落盘的过渡正文），将其插入
/// 它们之前；遇到任何非 `AgentMessage` 项（如前一步已完成的 `ToolCall`、
/// `UserMessage`、`Interjection`、或已有 `Thinking`）即停下，确保绝不跨 step。
pub(crate) fn record_completed_item(
    completed_items: &mut Vec<crate::protocol::Item>,
    item: crate::protocol::Item,
) {
    if matches!(item, crate::protocol::Item::Thinking { .. }) {
        let mut insert_at = completed_items.len();
        while insert_at > 0
            && matches!(
                completed_items[insert_at - 1],
                crate::protocol::Item::AgentMessage { .. }
            )
        {
            insert_at -= 1;
        }
        completed_items.insert(insert_at, item);
    } else {
        completed_items.push(item);
    }
}
```

**为什么只向前跳过 `Item::AgentMessage` 就足够且安全**：
- 在一个 LLM step 内，工具执行一定在 LLM 流结束（即 `ThinkingBlock` 发出）**之后**才完成，因此本 step 的 `ToolCall` 在 `ThinkingBlock` 到达时尚未发出 `ItemCompleted`，不会出现在 `completed_items` 末尾；出现在 `completed_items` 里的 `ToolCall` 必然属于**前一个 step**，天然作为 step 屏障。
- `UserMessage`、`UserInterjection`、`Thinking` 同样不是 `AgentMessage`，天然作为屏障：不会把晚到 `Thinking` 挪到用户中插或已有 `Thinking` 之前，保留多个 `Thinking` 之间的相对顺序。
- 纯回复轮（无工具）中，`AgentMessage` 要到 `Done` 才 `ItemCompleted`，此时 `completed_items` 末尾不是本轮 `AgentMessage`，`Thinking` 直接落末尾，随后 `Done` 把 `AgentMessage` 追到 `Thinking` 之后，顺序同样正确。
- `.partial.json`（checkpoint）与 `threads.db`（`persist_and_finish_turn`）均直接消费 `completed_items`，一次修正同时覆盖运行中热快照与最终持久化。

---

### 3.3 场景 2（前端）：`Session` 实时接管与按 step 归位

**文件**：`desktop/src/lib/session.ts`

新增私有字段：
```ts
/**
 * 当前 step 中曾打开并接收过 `thread/reasoningDelta`、随后被 `agentMessage` 或
 * `toolCall` 打断但尚未被服务端 `thinking` 项接管的本地推理块。
 *
 * 上游（如 Responses 网关）晚发 `ThinkingBlock` 时，用它就地认领该本地块，
 * 避免「回复前一个本地块 + 回复后一个服务端块」的重复与乱序。
 */
private unclaimedReasoning: ReasoningItem | null = null;
```

#### 规则 A：`unclaimedReasoning` 的暂存与清空
- 新增辅助方法 `private stashReasoningRun(): void`：
  - 若 `this.openReasoning !== null`，令 `this.unclaimedReasoning = this.openReasoning`，再 `this.openReasoning = null`。
  - 在「当前 step 的助手输出打断推理块」的位置调用 `this.stashReasoningRun()`，包括：
    - `item/started` / `item/completed` 且 `item.type === "agentMessage"` 或 `item.type === "toolCall"`（且非终态，即 `status === "running"`）；
    - `item/delta`。
- 既有 `breakReasoningRun()` 改为同时清空 `this.openReasoning = null; this.unclaimedReasoning = null;`：
  - 在所有**跨 step / 跨 turn / 非助手输出**边界保持调用 `breakReasoningRun()`：
    - `turn/started`、`turn/completed`、`clearTurn()`、`adoptEpoch()`；
    - `thread/notice`；
    - `item/started` / `item/completed` 中的 `userMessage`、`interjection`、`subagent` 等其他项，以及 `item.type === "toolCall"` 且 `item.status !== "running"`（工具完成标志着本 step 结束、下一 step 即将开始）；
    - `thread/reasoningDelta` 新建本地 `ReasoningItem` 时（先清空旧的 `unclaimedReasoning = null`，确保只追踪当前 step 的最新未认领块）。

#### 规则 B：晚到服务端 `item.type === "thinking"` 的插入策略（仅当该服务端 `id` 尚未存在于 `this.items`）
1. **优先就地接管 `this.openReasoning`**（既有逻辑不变）：替换 `openReasoning` 所在槽位，合并文本，`structuralVersion += 1`，`noteReplayed([item.id])`，`lastServerItemId = item.id`，`breakReasoningRun()`。
2. **其次在非回放期（`this.replayIds === null`）认领 `this.unclaimedReasoning`**：
   - 若 `this.unclaimedReasoning !== null`，在 `this.items` 查找 `this.unclaimedReasoning.id`；
   - 找到则就地替换为 `Session.mergeThinkingText(this.items[held], item)`，`this.structuralVersion += 1`，`this.unclaimedReasoning = null`，`this.lastServerItemId = item.id`，结束。
   - 未找到则清空 `this.unclaimedReasoning = null` 并继续走步骤 3。
3. **无本地块可认领时（如上游未发 `reasoningDelta`）**：
   - 若处于**历史回放期**（`this.replayIds !== null`）：保持既有逻辑 `this.insertAfterLastServerItem(item)` + `this.noteReplayed([item.id])`，完全尊重服务端落盘权威顺序。
   - 若处于**实时流式期**（`this.replayIds === null`）：调用 `this.insertLateThinkingBeforeCurrentStep(item)`：
     - 从 `this.items.length - 1` 向前扫描，跳过末尾连续属于当前 step 的助手输出项：
       - `entry.type === "agentMessage"`；
       - `entry.type === "toolCall" && entry.status === "running"`。
     - 若扫描得到的 `insertAt < this.items.length`：执行 `this.items.splice(insertAt, 0, item)` 并 `this.structuralVersion += 1`。
     - 否则（末尾没有先到的本 step 输出项）：退回 `this.insertAfterLastServerItem(item)`。
   - 更新 `this.lastServerItemId = item.id`。

**前端边界行为验证**：
- `item/started(thinking)` 后紧跟配对的 `item/completed(thinking)`：第二次到达时 `this.items.findIndex(i => i.id === item.id) >= 0`，命中既有按 id 就地替换分支，不会重复插入也不会再次挪位。
- 实时流式：`[userMsg, agentMsg(streaming)]` + 晚到 `thinking` → `[userMsg, thinking, agentMsg(streaming)]`，后续 `item/delta` 仍在尾部追加，不破坏流式渲染。
- 实时多步：`[userMsg, thinking1, agentMsg1, toolCall1(completed), agentMsg2, toolCall2(running)]` + 晚到 `thinking2` → 停在 `toolCall1(completed)` 之后 → `[..., toolCall1(completed), thinking2, agentMsg2, toolCall2(running)]`。
- 实时有 delta + 晚到服务端块：`[userMsg, localReasoning, agentMsg, toolCall(running)]` + 晚到 `thinking` → 就地替换 `localReasoning` → `[userMsg, thinking, agentMsg, toolCall(running)]`，无重复块。

---

## 4. 约束与验收标准

### 全局约束
- 保持 Rust MSRV、依赖与协议兼容（零新增依赖、零协议字段变更）。
- 遵循仓库分支与 CI 规范：在独立 worktree 开发，提交前跑 `cargo fmt --all`、`just ci-fast` 与 `desktop` 前端单测。

### 验收测试清单
1. **`yi-agent-llm`（`openai/stream.rs`）**：
   - `reasoning_content` + `content`：断言 `ThinkingBlock` 严格在 `TextDelta` 之前。
   - `reasoning_content` + `tool_calls`：断言 `ThinkingBlock` 严格在 `ToolUseStart` 之前。
   - 单 chunk 同时含 `reasoning_content` 和 `content`：断言顺序为 `ReasoningDelta` → `ThinkingBlock` → `TextDelta`。
   - 纯思考无正文（`finish_reason: "length"`）：断言仍产出 `ThinkingBlock` → `Stop(MaxTokens)`。
2. **`yi-agent-app-server`（`turn_driver.rs`）**：
   - `record_completed_item`：
     - `[AgentMessage]` 后插入 `Thinking` → `[Thinking, AgentMessage]`；
     - 多步 `[Thinking1, AgentMessage1, ToolCall1, AgentMessage2]` 后插入 `Thinking2` → 停在 `ToolCall1` 之后，不跨 step；
     - `[Thinking1a, AgentMessage1]` 后插入 `Thinking1b` → `[Thinking1a, Thinking1b, AgentMessage1]`；
     - `[Interjection, AgentMessage]` 后插入 `Thinking` → 停在 `Interjection` 之后。
3. **`desktop`（`desktop/src/lib/session.test.ts`）**：
   - 实时流式（有 `reasoningDelta`）：`reasoningDelta` → `item/started(agentMessage)` → `item/delta` → 晚到 `item/started(thinking)` + `item/completed(thinking)` → 仅 1 个 `thinking` 项且位于 `agentMessage` 之前。
   - 实时流式（无 `reasoningDelta`）：`userMessage` → `agentMessage` → `toolCall(running)` → 晚到 `thinking` → 最终顺序 `[userMessage, thinking, agentMessage, toolCall]`。
   - 实时多步：Step 1 的 `toolCall(completed)` 之后有 Step 2 的 `agentMessage` + `toolCall(running)`，晚到 `thinking2` 插在 `toolCall1(completed)` 之后、`agentMessage2` 之前。
   - 历史回放（`beginReplay()` 期间）：服务端发来的任意顺序不被前端重排。
