# ClawBox / 长生成场景流式容错、可配置 `max_tokens` 与恢复策略 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为 Chat Completions 增加不写死默认值的可配置 `max_tokens`、为 `503 worker_recovering` 增加独立恢复等待策略，并在 CES Demo Flag 下增加失败流分通道可观测性、活跃流安全阀（事件软上限 + 重复死循环检测 + 联动 `server_abort`）以及 `invalid_model_tool_output` 短/长流分流与瞬态纠偏恢复。

**Architecture:** 通用能力（可配置 `max_tokens`、`503 worker_recovering` 结构化错误与独立退避预算）默认启用；CES Demo 保护能力由独立纯逻辑模块 `yi-agent-core/src/stream_guard.rs` 实现，通过 `AgentConfig.stream_resilience` + 可选动态回调 `stream_resilience_gate` 分层注入（`yi-agent-runtime` 绑定 `is_process_ces_demo_enabled()`），确保 `yi-agent-core`/`yi-agent-llm` 不依赖全局静态状态且支持运行期热切换。

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-llm`, `yi-agent-runtime`, `yi-agent-subagent`), `tokio`, `serde`, `futures`, `reqwest`, `tracing`, `cargo nextest`, `just`.

**Spec:** `docs/superpowers/specs/2026-12-30-clawbox-stream-resilience-design.md`

---

## Global Constraints

1. **严禁修改 `openai/stream.rs` 或 `guard_terminal`**：`ThinkingBlock` 在 `Stop` 之前发射的问题已由看板在跑卡片 `2026-12-30-openai-chat-thinking-block-before-stop` 修复，本计划不得修改 `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs` 或 `guard_terminal`。
2. **`max_tokens` 不得写死任何默认数值**：未配置、`null`、`0` 或非法值必须降级为 `None`，且 `OpenaiRequest` 序列化时完全省略 `"max_tokens"` 键。
3. **不修改对外 `RetryCause` 枚举集合**：`ProviderError::WorkerRecovering`、`ProviderError::InvalidModelToolOutput` 与 `StreamEnd::GuardTripped` 发射 `AgentEvent::ProviderRetry` 时均复用 `RetryCause::ServerError`，不触碰 JSON-RPC / TypeScript 协议枚举。
4. **瞬态纠偏消息严格不落盘、不发 UI 事件**：`ephemeral_nudge` 仅追加到发给 provider 的克隆 `ProviderRequest.messages` 末尾，绝不写入 `session`，绝不发射用户消息事件。
5. **保持现有公开签名向后兼容**：保留 `accumulate_stream` 与 `accumulate_stream_guarded` 原签名不变（内部委托给新的 `accumulate_stream_with_guard`）。

---

## File Map

| 文件 | 变更类型 | 职责 |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-runtime/src/models.rs` | Modify | `ModelEntry.max_tokens: Option<u32>` 与 `resolve_effective` 透传 |
| `yi-agent-rs/crates/yi-agent-runtime/src/config.rs` | Modify | `RuntimeConfig.max_tokens: Option<u32>` |
| `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs` | Modify | `build_agent_config` 透传 `max_tokens` 并注入 `stream_resilience` + `stream_resilience_gate` |
| `yi-agent-rs/crates/yi-agent-llm/src/openai/types.rs` | Modify (tests) | 补充 `OpenaiRequest` `max_tokens` 省略/输出序列化单测 |
| `yi-agent-rs/crates/yi-agent-core/src/stream_guard.rs` | Create | `StreamResilienceConfig`、`StreamChannelCounts`、`StreamGuardChannel`、`StreamGuardTrip`、`StreamGuard` 与完整单测 |
| `yi-agent-rs/crates/yi-agent-core/src/lib.rs` | Modify | 导出 `stream_guard` 模块及核心类型 |
| `yi-agent-rs/crates/yi-agent-core/src/provider.rs` | Modify | `ProviderError::WorkerRecovering`、`ProviderError::InvalidModelToolOutput`、`StreamEnd::GuardTripped`、`AccumulateOutcome`、`accumulate_stream_with_guard` |
| `yi-agent-rs/crates/yi-agent-llm/src/openai/error.rs` | Modify | 解析 `Retry-After` 响应头，识别 HTTP 503 `worker_recovering` |
| `yi-agent-rs/crates/yi-agent-llm/src/stream_error.rs` | Modify | 精确分类 SSE `worker_recovering` 与 `invalid_model_tool_output` |
| `yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs` | Modify | 补齐 `ProviderError` 新变体 match arm |
| `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` | Modify | 补齐 `ProviderError` 新变体 match arm |
| `yi-agent-rs/crates/yi-agent-core/src/agent.rs` | Modify | `AgentConfig` 独立恢复等待与 `stream_resilience` 配置；`consume_think_stream` 接入 `StreamGuard` + `server_abort` + 分通道日志；`think_phase` 独立 `worker_recovering` 退避预算与 `invalid_model_tool_output` 短/长流分流及瞬态纠偏恢复 |
| `docs/project-management/yi-agent-core.md` | Modify | 记录流式安全阀、独立恢复等待与瞬态纠偏恢复进度与判据 |
| `docs/project-management/yi-agent-llm.md` | Modify | 记录 `worker_recovering` / `invalid_model_tool_output` 错误分类与 `Retry-After` 解析 |
| `docs/project-management/yi-agent-runtime.md` | Modify | 记录 `ModelEntry.max_tokens` 与 CES Demo 流式韧性开关注入 |

---

## Task 1: Chat Completions 可配置 `max_tokens`（通用能力）

**Interfaces:**
- Consumes: `yi-agent-runtime/src/models.rs` 中已有的 `de_optional_u32`；`yi-agent-core::GenParams.max_tokens`；`yi-agent-llm::openai::types::OpenaiGenParams.max_tokens`。
- Produces: `ModelEntry.max_tokens: Option<u32>`、`RuntimeConfig.max_tokens: Option<u32>`，以及 `ModelEntry -> RuntimeConfig -> AgentConfig.gen_params.max_tokens -> OpenaiRequest` 完整透传链路。

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/types.rs`

- [ ] **Step 1: 为 `ModelEntry` 与 `RuntimeConfig` 添加 `max_tokens` 字段并写失败测试**

1. 在 `yi-agent-rs/crates/yi-agent-runtime/src/models.rs` 的 `ModelEntry` 结构体中（紧邻 `context_length`）新增：
```rust
    /// 可选单轮生成 token 上限（`models.json` 按模型配置）；`None` = 不向服务端发送 `max_tokens` 字段。
    #[serde(
        default,
        deserialize_with = "de_optional_u32",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_tokens: Option<u32>,
```
2. 在 `yi-agent-rs/crates/yi-agent-runtime/src/config.rs` 的 `RuntimeConfig` 结构体中（紧邻 `reasoning_effort`）新增：
```rust
    /// 可选单轮生成 token 上限；`None` = 请求体不带 `max_tokens` 字段（不写死默认值）。
    pub max_tokens: Option<u32>,
```
并在 `RuntimeConfig` 所有默认构造位置（`Default` / `load` / 测试构造器）初始化为 `max_tokens: None`。
3. 在 `yi-agent-rs/crates/yi-agent-runtime/src/models.rs` 的 `resolve_effective`（约第 1185 行附近）中增加：
```rust
            out.max_tokens = entry.max_tokens.filter(|&v| v > 0);
```
4. 在 `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs` 的 `build_agent_config`（约第 466 行）中透传：
```rust
        gen_params: yi_agent_core::GenParams {
            max_tokens: cfg.max_tokens,
            reasoning_effort: cfg.reasoning_effort.clone(),
            ..Default::default()
        },
```
5. 在 `models.rs` 的 `#[cfg(test)]` 模块新增 3 条单测：
   - `model_entry_max_tokens_omitted_or_zero_resolves_to_none`（缺失、`null`、`0`、非法字符串均解析为 `None`）；
   - `model_entry_max_tokens_positive_flows_through_resolve_effective`（`8192` 透传到 `RuntimeConfig.max_tokens == Some(8192)`）；
   - `bootstrap.rs` 中新增 `build_agent_config_forwards_optional_max_tokens`（验证 `None` 与 `Some(4096)`）。
6. 在 `yi-agent-rs/crates/yi-agent-llm/src/openai/types.rs` 的 `#[cfg(test)]` 模块新增 `openai_request_max_tokens_omitted_when_none_and_serialized_when_some`，断言 `None` 时 JSON 不含 `"max_tokens"` 键，`Some(8192)` 时包含 `"max_tokens": 8192`。

- [ ] **Step 2: 运行定向单测验证**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(max_tokens)' && cargo nextest run --all-features -p yi-agent-llm -E 'test(max_tokens)'
```
Expected: 全部新增与既有测试 PASS。

- [ ] **Step 3: 提交 Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-runtime/src/models.rs yi-agent-rs/crates/yi-agent-runtime/src/config.rs yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs yi-agent-rs/crates/yi-agent-llm/src/openai/types.rs
git commit -m "feat(runtime): support configurable optional max_tokens per model"
```

---

## Task 2: 创建独立纯逻辑模块 `yi-agent-core/src/stream_guard.rs`

**Interfaces:**
- Consumes: `yi_agent_core::ProviderEvent`。
- Produces:
  - `StreamResilienceConfig`（`disabled()`, `ces_demo_default()`, 默认值 `max_events_per_turn = 16_000`, `repeat_window_bytes = 4_096`, `repeat_check_interval_bytes = 256`, `repeat_min_period_bytes = 24`, `repeat_max_period_bytes = 512`, `repeat_min_occurrences = 6`, `repeat_min_span_bytes = 512`, `short_stream_event_threshold = 2_000`, `max_corrective_retries = 2`）
  - `StreamResilienceGate`（包装 `Arc<dyn Fn() -> bool + Send + Sync>`，实现 `Clone + Debug`）
  - `StreamChannelCounts`（`record(&mut self, event: &ProviderEvent)`）
  - `StreamGuardChannel`（`Reasoning`, `Text`, `ToolDelta`）
  - `StreamGuardTrip`（`MaxEventsExceeded { events, limit }`, `RepetitionLoop { channel, period_bytes, repeats }`）
  - `StreamGuard`（`new(config: &StreamResilienceConfig) -> Self`, `observe(&mut self, event: &ProviderEvent) -> Option<StreamGuardTrip>`）

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-core/src/stream_guard.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs`

- [ ] **Step 1: 编写 `stream_guard.rs` 实现与全面单测**

实现要点：
1. `StreamChannelCounts::record(&mut self, event: &ProviderEvent)`：
   - 递增 `total_events`；
   - `ProviderEvent::ReasoningDelta { text, .. }` → `reasoning_events += 1; reasoning_bytes += text.len();`
   - `ProviderEvent::TextDelta(text)` → `text_events += 1; text_bytes += text.len();`
   - `ProviderEvent::ToolUseDelta { partial_json, .. }` → `tool_delta_events += 1; tool_delta_bytes += partial_json.len();`
   - 其余变体 → `other_events += 1;`
2. `ChannelWindow`（每个通道一个实例）：
   - `buf: Vec<u8>`，追加切片后若 `buf.len() > window_bytes`，用 `buf.drain(..buf.len() - window_bytes)` 保留尾部；
   - `bytes_since_check: usize`，仅当 `bytes_since_check >= check_interval_bytes` 时置零并执行 `detect_tail_repetition(&self.buf, cfg)`；
   - `detect_tail_repetition(buf: &[u8], cfg: &StreamResilienceConfig) -> Option<(usize, usize)>`：
     - 计算 `max_p = cfg.repeat_max_period_bytes.min(buf.len() / cfg.repeat_min_occurrences.max(1))`；
     - 遍历 `p` 从 `cfg.repeat_min_period_bytes` 到 `max_p`：
       - 取尾块 `tail = &buf[buf.len() - p..]`；
       - 若 `tail.iter().all(|b| b.is_ascii_whitespace())` 则跳过（避免误杀合法缩进/空行）；
       - 向前统计连续与 `tail` 相等的块数 `repeats`（含尾块自身，起始为 1）；
       - 当 `repeats >= cfg.repeat_min_occurrences && repeats * p >= cfg.repeat_min_span_bytes` 时立即返回 `Some((p, repeats))`。
3. `StreamGuard::observe(&mut self, event: &ProviderEvent) -> Option<StreamGuardTrip>`：
   - 若 `!self.config.enabled` 直接返回 `None`；
   - `self.events += 1`，若 `self.events > self.config.max_events_per_turn` 返回 `Some(StreamGuardTrip::MaxEventsExceeded { events: self.events, limit: self.config.max_events_per_turn })`；
   - 根据事件类型喂给对应通道的 `ChannelWindow`，命中时返回 `Some(StreamGuardTrip::RepetitionLoop { channel, period_bytes, repeats })`。
4. 在 `yi-agent-rs/crates/yi-agent-core/src/lib.rs` 声明 `pub mod stream_guard;` 并 re-export `StreamChannelCounts`, `StreamGuard`, `StreamGuardChannel`, `StreamGuardTrip`, `StreamResilienceConfig`, `StreamResilienceGate`。
5. 在 `stream_guard.rs` 的 `#[cfg(test)]` 模块编写单测：
   - `disabled_guard_never_trips`
   - `max_events_soft_cap_trips_immediately_after_limit`
   - `detects_repetition_loop_in_reasoning_text_and_tool_delta_channels`
   - `does_not_false_positive_on_normal_long_code_or_whitespace_indentation`
   - `handles_multibyte_utf8_window_truncation_without_panic`
   - `channel_counts_tracks_events_and_bytes_accurately`

- [ ] **Step 2: 运行 `stream_guard` 单测**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(stream_guard)'
```
Expected: 全部单测 PASS。

- [ ] **Step 3: 提交 Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/stream_guard.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs
git commit -m "feat(core): add active stream guard and channel counters"
```

---

## Task 3: 结构化错误变体与 `Retry-After` / SSE 分类（`core` + `llm` + 下游 exhaustive match）

**Interfaces:**
- Consumes: Task 2 的 `StreamChannelCounts`、`StreamGuard`、`StreamGuardTrip`。
- Produces:
  - `ProviderError::WorkerRecovering { retry_after_secs: Option<u64>, message: String }`
  - `ProviderError::InvalidModelToolOutput(String)`
  - `StreamEnd::GuardTripped(StreamGuardTrip)`
  - `AccumulateOutcome { content: Vec<ContentBlock>, end: StreamEnd, usage: Option<TokenUsage>, counts: StreamChannelCounts }`
  - `accumulate_stream_with_guard(...) -> Result<AccumulateOutcome, ProviderError>`
  - `openai::error::map_status_error_with_retry_after(status: u16, body: &str, retry_after_secs: Option<u64>) -> ProviderError`
  - `stream_error::classify_stream_error` 对 `worker_recovering` 与 `invalid_model_tool_output` 的精确分类。

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/provider.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/error.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/stream_error.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`（先补齐 `ProviderError` / `StreamEnd` exhaustive match 保证编译通过，完整重试状态机在 Task 4 实现）

- [ ] **Step 1: 扩展 `ProviderError`、`StreamEnd` 与 `accumulate_stream_with_guard`**

1. 在 `yi-agent-rs/crates/yi-agent-core/src/provider.rs` 的 `ProviderError` 中新增：
```rust
    #[error("worker recovering: {message}")]
    WorkerRecovering {
        retry_after_secs: Option<u64>,
        message: String,
    },
    #[error("invalid model tool output: {0}")]
    InvalidModelToolOutput(String),
```
2. 在 `StreamEnd` 中新增：
```rust
    /// Active stream guard aborted the stream due to event cap or repetition loop.
    GuardTripped(crate::stream_guard::StreamGuardTrip),
```
3. 新增 `AccumulateOutcome` 与 `accumulate_stream_with_guard`：
   - 签名：
     ```rust
     #[derive(Debug, Clone, PartialEq)]
     pub struct AccumulateOutcome {
         pub content: Vec<ContentBlock>,
         pub end: StreamEnd,
         pub usage: Option<TokenUsage>,
         pub counts: crate::stream_guard::StreamChannelCounts,
     }

     pub async fn accumulate_stream_with_guard<'a, F, G>(
         stream: BoxStream<'static, ProviderEvent>,
         on_event: F,
         idle_timeout: Option<std::time::Duration>,
         admit: G,
         guard: Option<&mut crate::stream_guard::StreamGuard>,
     ) -> Result<AccumulateOutcome, ProviderError>
     where
         F: FnMut(ProviderEvent),
         G: FnMut(usize) -> bool + 'a,
     ```
   - 在事件循环中对每个到达的 `event`：
     - 先调用 `counts.record(&event)`；
     - 若 `let Some(g) = guard.as_deref_mut()` 且 `let Some(trip) = g.observe(&event)`，立即设置 `end = StreamEnd::GuardTripped(trip); saw_terminal = true; break;`；
   - 让原有 `accumulate_stream_guarded` 委托调用 `accumulate_stream_with_guard(stream, on_event, idle_timeout, admit, None)` 并解包返回 `(outcome.content, outcome.end, outcome.usage)`，保持原签名 100% 兼容。
   - 在 `lib.rs` re-export `AccumulateOutcome` 与 `accumulate_stream_with_guard`。
4. 在 `yi-agent-rs/crates/yi-agent-core/src/provider.rs` 的 `#[cfg(test)]` 模块新增 `accumulate_stream_with_guard_trips_and_records_channel_counts`。

- [ ] **Step 2: 更新 `openai/error.rs` 与 `stream_error.rs`**

1. 在 `yi-agent-rs/crates/yi-agent-llm/src/openai/error.rs`：
   - 实现 `parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64>`：读取 `reqwest::header::RETRY_AFTER`，按十进制 `u64` 解析并过滤 `> 0`。
   - 实现 `is_worker_recovering_body(body: &str) -> bool`：尝试 `serde_json::from_str::<serde_json::Value>(body)`，检查 `value.get("error").and_then(|e| e.get("code")).and_then(|c| c.as_str()).is_some_and(|c| c.eq_ignore_ascii_case("worker_recovering"))`。
   - `map_status_error(resp: reqwest::Response)` 先提取 `retry_after_secs = parse_retry_after_secs(resp.headers())`，再读 `body` 并调用 `map_status_error_with_retry_after(status, &body, retry_after_secs)`。
   - `map_status_error_with_retry_after` 在 `status == 503 && is_worker_recovering_body(body)` 时返回 `ProviderError::WorkerRecovering { retry_after_secs, message: format!("{status}: {body}") }`；其余分支与原 `map_status_error_from` 保持一致。
   - `map_status_error_from(status, body)` 委托给 `map_status_error_with_retry_after(status, body, None)`。
2. 在 `yi-agent-rs/crates/yi-agent-llm/src/stream_error.rs`：
   - `Class` 枚举新增 `WorkerRecovering`、`InvalidModelToolOutput`。
   - `classify_label` 中精确匹配 `"worker_recovering" => Class::WorkerRecovering` 与 `"invalid_model_tool_output" => Class::InvalidModelToolOutput`。
   - `combine` 优先级：在 `QuotaExhausted` / `Auth` / `InvalidRequest` 之后、普通 `Class::Server` 之前优先检查 `[Class::WorkerRecovering, Class::InvalidModelToolOutput]`（因为板端这类事件同时带 `type: "server_error"`，必须让精确 `code` 胜过泛化的 `type`）。
   - `classify_stream_error` 分别映射到 `ProviderError::WorkerRecovering { retry_after_secs: None, message: diagnostics }` 与 `ProviderError::InvalidModelToolOutput(diagnostics)`。
3. 在 `openai/error.rs` 与 `stream_error.rs` 的 `#[cfg(test)]` 模块新增单测：
   - `status_503_worker_recovering_with_retry_after_header_maps_to_worker_recovering`
   - `status_503_generic_body_stays_server_error`
   - `stream_error_classifies_worker_recovering_over_server_error_type`
   - `stream_error_classifies_invalid_model_tool_output_over_server_error_type`

- [ ] **Step 3: 补齐下游 exhaustive match arm 并跑编译与测试**

1. `yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs:333`：将 `ProviderError::WorkerRecovering { message, .. } | ProviderError::InvalidModelToolOutput(message)` 纳入服务端错误提示分支。
2. `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:869`：将 `AgentError::Provider(ProviderError::WorkerRecovering { .. } | ProviderError::InvalidModelToolOutput(_))` 映射到 `Some(RetryFailure::ProviderServer)`。
3. `yi-agent-rs/crates/yi-agent-core/src/agent.rs`：先在 `retryable_provider_error_cause` 与 `StreamEnd` match 处补齐新变体占位映射，确保全 workspace 可编译。

Run:
```bash
cd yi-agent-rs && just check-fast && cargo nextest run --all-features -p yi-agent-llm -E 'test(worker_recovering) | test(invalid_model_tool_output)' && cargo nextest run --all-features -p yi-agent-core -E 'test(accumulate_stream_with_guard)'
```
Expected: 编译通过，新增单测全部 PASS。

- [ ] **Step 4: 提交 Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/provider.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-llm/src/openai/error.rs yi-agent-rs/crates/yi-agent-llm/src/stream_error.rs yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs yi-agent-rs/crates/yi-agent-subagent/src/lib.rs
git commit -m "feat(llm,core): classify worker_recovering and invalid_model_tool_output errors"
```

---

## Task 4: `agent.rs` 独立 `worker_recovering` 等待、活跃流安全阀联动 `server_abort`、分通道日志与瞬态纠偏恢复

**Interfaces:**
- Consumes: Task 2 的 `StreamResilienceConfig` / `StreamResilienceGate` / `StreamGuard` / `StreamChannelCounts`；Task 3 的 `ProviderError::WorkerRecovering`、`ProviderError::InvalidModelToolOutput`、`StreamEnd::GuardTripped`、`accumulate_stream_with_guard`。
- Produces:
  - `AgentConfig` 新增字段：
    - `worker_recovering_retries: u16`（默认 `6`）
    - `worker_recovering_backoff_secs: Vec<u64>`（默认 `vec![5, 10, 15, 20, 30, 30]`）
    - `worker_recovering_max_delay_secs: u64`（默认 `60`）
    - `stream_resilience: StreamResilienceConfig`（默认 `StreamResilienceConfig::disabled()`）
    - `stream_resilience_gate: Option<StreamResilienceGate>`（默认 `None`）
  - `AgentConfig::effective_stream_resilience(&self) -> StreamResilienceConfig`
  - `worker_recovering_delay(attempt: u16, schedule: &[u64], max_delay_secs: u64, retry_after_secs: Option<u64>, jitter_factor: f64) -> Duration`
  - `yi-agent-runtime/src/bootstrap.rs` 在 `build_agent_config` 中注入 `stream_resilience: StreamResilienceConfig::ces_demo_default()` + `stream_resilience_gate: Some(StreamResilienceGate::new(crate::ces_demo_gate::is_process_ces_demo_enabled))`。

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`

- [ ] **Step 1: 在 `AgentConfig` 与 `RetryPolicy` 添加独立 `worker_recovering` 与 `stream_resilience` 配置**

1. 在 `AgentConfig` 结构体及 `Default` 中新增上述 5 个字段（`worker_recovering_retries: 6`, `worker_recovering_backoff_secs: vec![5, 10, 15, 20, 30, 30]`, `worker_recovering_max_delay_secs: 60`, `stream_resilience: StreamResilienceConfig::disabled()`, `stream_resilience_gate: None`）。
2. 添加辅助方法：
```rust
impl AgentConfig {
    pub fn effective_stream_resilience(&self) -> crate::stream_guard::StreamResilienceConfig {
        let mut cfg = self.stream_resilience.clone();
        if let Some(gate) = &self.stream_resilience_gate {
            cfg.enabled = gate.is_enabled();
        }
        cfg
    }
}
```
3. 实现纯函数 `worker_recovering_delay`：
   - 取 `base = schedule.get(attempt.saturating_sub(1) as usize).or_else(|| schedule.last()).copied().unwrap_or(30)`；
   - `jitter_factor` 范围为 `[0.8, 1.2]`（生产调用时用轻量伪随机如 `uuid::Uuid::new_v4().as_bytes()[0]` 映射到 `[0.8, 1.2]`，单测可直接传入边界值 `0.8` / `1.0` / `1.2` 做确定性断言）；
   - `jittered_ms = ((base as f64) * 1000.0 * jitter_factor).round() as u64`；
   - `retry_after_ms = retry_after_secs.map(|s| s.min(max_delay_secs).saturating_mul(1000)).unwrap_or(0)`；
   - 返回 `Duration::from_millis(jittered_ms.max(retry_after_ms).min(max_delay_secs.saturating_mul(1000)))`。

- [ ] **Step 2: 更新 `consume_think_stream` 接入 `StreamGuard`、联动 `server_abort` 与分通道日志**

1. 在 `ConsumeAttempt`（`consume_think_stream` 返回结构）中保留 `counts: StreamChannelCounts`。
2. 在 `consume_think_stream` 中：
   - 获取 `let resilience = ctx.config.effective_stream_resilience();`
   - 若 `resilience.enabled` 则构造 `let mut guard = Some(StreamGuard::new(&resilience));` 否则 `None`。
   - 调用 `accumulate_stream_with_guard(stream, ..., guard.as_mut())`。
   - 若 `resilience.enabled` 且 `!matches!(outcome.end, StreamEnd::Stopped(StopReason::EndTurn | StopReason::MaxTokens | StopReason::StopSequence | StopReason::ToolUse))`：
     - 使用 `tracing::warn!` 输出 `turn`, `request_id`, `total_events = outcome.counts.total_events`, `reasoning_events`, `text_events`, `tool_delta_events`, `other_events`, `reasoning_bytes`, `text_bytes`, `tool_delta_bytes`, `end = ?outcome.end`。
   - 若 `matches!(outcome.end, StreamEnd::GuardTripped(_))`：
     - 在返回前调用 `let _ = tokio::time::timeout(Duration::from_secs(3), ctx.provider.abort_request(&request_id)).await;`（记录 `tracing::warn!` 标明已触发 `server_abort`）。

- [ ] **Step 3: 更新 `think_phase` 状态机（独立 `worker_recovering` 预算 + 短/长流分流与瞬态纠偏恢复）**

在 `think_phase` 中：
1. 维护额外状态：
   - `let mut worker_recovering_retries: u16 = 0;`
   - `let mut corrective_retries: u16 = 0;`
   - `let mut short_tool_output_plain_retried = false;`
   - `let mut ephemeral_nudge: Option<String> = None;`
2. 构造每次发送给 `consume_think_stream` 的请求：
   - 若 `ephemeral_nudge` 为 `None`，直接传 `req`（原冻结快照）；
   - 若 `let Some(nudge) = &ephemeral_nudge`，克隆 `req` 并在 `cloned.messages.push(Message::user(nudge.clone()))` 后传入 `consume_think_stream`；**绝不修改 `state` 或 `session`，绝不发送用户消息 `AgentEvent`**。
3. 错误与恢复分流：
   - **`ProviderError::WorkerRecovering { retry_after_secs, .. }`**（无论是 `ConsumeOutcome::Rejected` 还是 `StreamEnd::Failed`）：
     - 独立检查 `worker_recovering_retries < policy.worker_recovering_retries`（不消耗 `stall_retries`）；
     - 先 `drop(lease)`，递增 `worker_recovering_retries += 1`，计算 `worker_recovering_delay(...)`，发送 `AgentEvent::ProviderRetry { attempt: worker_recovering_retries, max: policy.worker_recovering_retries, idle_secs: 0, cause: RetryCause::ServerError }`，在 `tokio::select!` 中等待延迟或 `cancel_token.cancelled()`，然后 `continue`。
   - **`StreamEnd::GuardTripped(trip)`**（仅在 `resilience.enabled` 时可能出现）：
     - 若 `corrective_retries < resilience.max_corrective_retries`：
       - `drop(lease)`，`corrective_retries += 1`，设置 `ephemeral_nudge = Some(CORRECTIVE_NUDGE_TEXT.to_string())`，等待 2s（支持取消）并发送 `AgentEvent::ProviderRetry { attempt: corrective_retries, max: resilience.max_corrective_retries, idle_secs: 0, cause: RetryCause::ServerError }`，然后 `continue`；
     - 否则放弃，按 `ThinkOutcome::Stopped` / `AgentEvent::Error(AgentError::Provider(ProviderError::Stream(...)))` 结束。
   - **`StreamEnd::Failed(ProviderError::InvalidModelToolOutput(_))`**：
     - 当 `!resilience.enabled`：走现有 `handle_think_retry`（保持非 CES Demo 行为完全不变）。
     - 当 `resilience.enabled`：
       - 若 `attempt.counts.total_events < resilience.short_stream_event_threshold && !short_tool_output_plain_retried`：
         - 标记 `short_tool_output_plain_retried = true`，不设置 `ephemeral_nudge`，走现有 `handle_think_retry` 做 1 次原样重试。
       - 否则（长流 `>= threshold` 或短流已原样重试过一次）：
         - 进入与 `GuardTripped` 相同的瞬态纠偏恢复分支（`corrective_retries < resilience.max_corrective_retries`，最多 2 次）；预算耗尽则放弃并报错终止。

- [ ] **Step 4: 在 `yi-agent-runtime/src/bootstrap.rs` 绑定 CES Demo 动态开关**

在 `build_agent_config` 中添加：
```rust
        stream_resilience: yi_agent_core::StreamResilienceConfig::ces_demo_default(),
        stream_resilience_gate: Some(yi_agent_core::StreamResilienceGate::new(
            crate::ces_demo_gate::is_process_ces_demo_enabled,
        )),
```

- [ ] **Step 5: 在 `agent.rs` 与 `bootstrap.rs` 编写完整集成单测**

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的 `#[cfg(test)]` 模块新增 7 条单测：
1. `worker_recovering_delay_respects_jitter_retry_after_and_60s_cap`
2. `worker_recovering_uses_independent_budget_separate_from_stall_retries`（先 2 次普通 `ServerError` + 再 4 次 `WorkerRecovering` + 第 7 次成功，断言全部恢复成功且 `stall_retries` 未被 `WorkerRecovering` 耗尽）
3. `stream_guard_trip_invokes_provider_abort_request_and_recovers_with_ephemeral_nudge`（mock provider 校验 `abort_request` 被调用，校验下一次请求末尾含纠偏消息，且 `session.messages()` 与 `AgentEvent` 均不含该消息）
4. `invalid_model_tool_output_short_stream_retries_plain_once_then_uses_ephemeral_nudge`（第 1 次 5 events 失败 → 第 2 次请求无纠偏提示；若第 2 次仍失败 → 第 3 次请求带纠偏提示）
5. `invalid_model_tool_output_long_stream_skips_plain_retry_and_uses_ephemeral_nudge`（使用小阈值 `short_stream_event_threshold = 5` 测试，超过阈值直接带纠偏提示重试，且最多 2 次纠偏后放弃）
6. `stream_resilience_disabled_keeps_legacy_behavior_without_guard_or_nudge`
7. 在 `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs` 新增 `build_agent_config_wires_ces_demo_stream_resilience_gate`。

- [ ] **Step 6: 运行 `yi-agent-core` 与 `yi-agent-runtime` 测试**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(worker_recovering) | test(stream_guard) | test(invalid_model_tool_output) | test(stream_resilience)' && cargo nextest run --all-features -p yi-agent-runtime -E 'test(stream_resilience) | test(max_tokens)'
```
Expected: 全部新增测试 PASS。

- [ ] **Step 7: 提交 Task 4**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs
git commit -m "feat(core,runtime): add worker_recovering backoff, stream guard abort, and ephemeral corrective retry"
```

---

## Task 5: 同步项目进度文档与全量 CI 验证

**Files:**
- Modify: `docs/project-management/yi-agent-core.md`
- Modify: `docs/project-management/yi-agent-llm.md`
- Modify: `docs/project-management/yi-agent-runtime.md`
- Modify: `docs/project-management/README.md`（若计数变化则同步更新）

- [ ] **Step 1: 更新项目进度文档**

按 `CLAUDE.md` 规范，仅用 `[x]` 标注已完成项并附可验证判据（代码路径 + `cargo nextest` 命令）。

- [ ] **Step 2: 格式化并执行分支内快速门禁与完整本地 CI**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: `just ci-fast` 全绿。

Run (最终合入 `main` 前验证):
```bash
cd yi-agent-rs && just ci
```
Expected: `just ci` 全绿（无任何 warning/failure）。

- [ ] **Step 3: 提交进度文档**

```bash
git add docs/project-management/
git commit -m "docs(pm): record clawbox stream resilience and configurable max_tokens"
```
