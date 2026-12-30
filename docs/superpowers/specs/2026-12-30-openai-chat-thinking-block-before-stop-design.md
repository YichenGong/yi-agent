# OpenAI Chat 流解析中 `ThinkingBlock` 必须在 `Stop` 之前发射修复设计

## 1. 背景与问题

在排查 `api_style: "chat"` 模式下的多轮会话时，发现服务端明确返回了大量 `delta.reasoning_content`（例如单轮 SSE 流共 403 个事件、其中约 370 个为 `ReasoningDelta`），但：

1. `accumulate_stream` 收到的 `content_blocks` 中**完全没有 `ContentBlock::Thinking`**，落盘到 `threads.db` 的 `messages_json` 里全程 `think = 0`；
2. 同一条流的 `accumulate_stream: received Stop event` 与 `accumulate_stream: stream ended (returned None)` 的 `event_count` 完全相同，且 `has_usage: false`——即使网关在 `finish_reason` 之后发送了独立的 `usage` 尾帧（OpenAI `stream_options.include_usage: true` 标准行为）也会被一并丢失。

### 根因

`OpenaiParser::parse_frame` 与 `guard_terminal` 之间存在事件顺序契约冲突：

1. `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs`：
   - 在 `finish_reason` 分支（第 281–307 行）先 `events.push(ProviderEvent::Stop { .. })`，直到循环结束后（第 314–319 行）才 `events.push(ProviderEvent::ThinkingBlock { text: mem::take(&mut self.reasoning_buffer), token: ThinkingToken::None })`；
   - 在 `[DONE]` 分支（第 151–160 行）同样先推 `Stop`，后推 `ThinkingBlock`。
2. `yi-agent-rs/crates/yi-agent-llm/src/openai/client.rs:255, 360-378`：
   - `OpenaiProvider::post_channel` 用 `guard_terminal` 包装 `OpenaiStream`；
   - `guard_terminal` 使用 `stream.scan(Some(()), ...)`，在看到 `ProviderEvent::Stop` 后立刻将状态置为 `None`，之后**只放行 `ProviderEvent::Usage(_)`**；
   - 紧随 `Stop` 到来的 `ProviderEvent::ThinkingBlock` 既不在 `state.is_some()` 状态，也不是 `Usage`，导致 `scan` 返回 `None`——不仅静默丢弃了 `ThinkingBlock`，而且因 `futures::stream::Scan` 返回 `None` 而**直接终止整条流**，导致后续到达的独立 `Usage` 帧也无法被消费。
3. 现有单测 `stream.rs:794`（`reasoning_content_is_parsed_as_thinking_block`）直接测 `OpenaiStream`，绕过了 `guard_terminal`，因此未发现该缺陷。

### 实际影响

- 依赖多轮 `reasoning_content` 回传的 Chat 模型（如 DeepSeek Reasoner，`types.rs:287` 专门在含 `tool_calls` 的 assistant 消息上回传 `reasoning_content`）在生产路径中完全拿不到 `ContentBlock::Thinking`；
- `threads.db` 的 `messages_json` 在 Chat 模式下永远丢失思考块；
- 只要一次 Chat 响应包含 `reasoning_content`，任何在 `finish_reason` 之后单独成帧发送的 `Usage` 统计都会被 `guard_terminal` 提前截断丢失。

## 2. 设计方案

### 2.1 在 `OpenaiParser` 中保证 `ThinkingBlock` 恒在 `Stop` 之前发射

在 `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs`：

1. 在 `OpenaiParser` 上抽出私有辅助方法 `flush_reasoning_block(&mut self, events: &mut Vec<ProviderEvent>)`：
   ```rust
   fn flush_reasoning_block(&mut self, events: &mut Vec<ProviderEvent>) {
       if !self.reasoning_buffer.is_empty() {
           events.push(ProviderEvent::ThinkingBlock {
               text: std::mem::take(&mut self.reasoning_buffer),
               token: yi_agent_core::ThinkingToken::None,
           });
       }
   }
   ```
2. `[DONE]` 兜底分支（第 150–161 行）：先调用 `self.flush_reasoning_block(&mut events)`，再 `events.push(ProviderEvent::Stop { reason: StopReason::EndTurn })`。
3. `finish_reason` 分支（第 281–307 行）：
   - `"tool_calls"` 分支：先 `self.finish_tool_calls(&mut events)`，再 `self.flush_reasoning_block(&mut events)`，最后 `events.push(ProviderEvent::Stop { reason: StopReason::EndTurn })`；
   - `"stop"` / `"length"` / `other` 分支：先 `self.flush_reasoning_block(&mut events)`，再 `events.push(ProviderEvent::Stop { .. })`；
   - 删除循环末尾原有的 `if self.stopped && !self.reasoning_buffer.is_empty()` 块（第 314–319 行）。
4. 语义不变量：`Stop` 严格作为消息内容的终结信号（与 Anthropic / Responses 解析器保持一致），不再有任何内容块事件排在 `Stop` 之后；`guard_terminal` 无需放松守卫语义即可自然放行 `ThinkingBlock` 与尾部 `Usage`。

### 2.2 补齐顺序契约与 `guard_terminal` 集成单测

1. 在 `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs` 中增强 `reasoning_content_is_parsed_as_thinking_block`，显式断言 `ThinkingBlock` 索引严格小于 `Stop` 索引。
2. 在 `yi-agent-rs/crates/yi-agent-llm/src/openai/client.rs` 的 `mod tests` 中新增 3 条覆盖 `OpenaiStream` → `guard_terminal` 完整链路的单测：
   - 含 `reasoning_content` + `content` + `finish_reason: "stop"` + 独立尾部 `usage` 帧 + `[DONE]`：`ThinkingBlock`、`Stop`、以及尾部 `Usage` 三者全部到达；
   - 含 `reasoning_content` + `tool_calls` + `finish_reason: "tool_calls"` + 独立尾部 `usage` 帧 + `[DONE]`：`ToolUseEnd`、`ThinkingBlock`、`Stop`、尾部 `Usage` 全部到达；
   - 无 `finish_reason`、仅 `[DONE]` 结束且带 `reasoning_content`：`ThinkingBlock` 在 `Stop` 之前到达且不被截断。

## 3. 非目标

- 不修改 `guard_terminal` 的终端截断语义（`Stop`/`StreamError` 之后仅放行 `Usage` 仍是正确设计）。
- 不修改 `OpenaiRequest::from` 的 `reasoning_content` 回传规则（`types.rs:287` 仅在含 `tool_calls` 时回传）或 `preserve_thinking` 默认值。
- 不改动 Anthropic 或 OpenAI Responses 流解析器。

## 4. 验收标准

1. `OpenaiParser` 在所有终结路径（`stop` / `length` / `tool_calls` / `other` / `[DONE]`）均在 `ProviderEvent::Stop` **之前**产出 `ProviderEvent::ThinkingBlock`，且最多产出一次（`mem::take` 幂等）。
2. 通过 `guard_terminal` 后，`ThinkingBlock` 与 `finish_reason` 之后单独到达的 `Usage` 均完整保留，不再被静默丢弃。
3. `yi-agent-llm` 全部现有测试与新增 3 条 `guard_terminal` 集成单测全绿，分支内 `just ci-fast` 与合并前后 `just ci` 全绿。
4. 同步更新 `docs/project-management/yi-agent-llm.md` 记录该修复与可验证判据。
