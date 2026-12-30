# ClawBox / 长生成场景流式容错、可配置 `max_tokens` 与恢复策略设计

## 1. 背景与问题

在 `codex-ces` 端到端回归（`01 便利店 (c1)`，`yi-agent-dev 0.1.28-dev+a82586d2c`，`api_style: "chat"`，`model: "qwen3_8_flash_next_125b"`，`reasoning_effort: "low"`，`ces_demo_enabled: true`）中，单次任务总耗时 37 分 33 秒并最终失败。通过对照 trace、`threads.db` 与 `yi-agent-rs` 源码，确认根因为以下四类客户端能力缺失叠加所致：

1. **Chat Completions 缺少可配置的 `max_tokens`**：`OpenaiRequest` 已预留 `max_tokens` 字段，但 `ModelEntry` / `RuntimeConfig` / `bootstrap` 未暴露配置项，发往板端的请求完全不带 `max_tokens`，单轮生成上限完全依赖板端默认值；同时模型陷入超长思考/重复循环时，连续 4 次飙出 22,297 ~ 27,035 个 SSE events（单次 5~10 分钟），3 次触发 `invalid_model_tool_output`，第 4 次将板端 worker 撑挂断连（`worker_unavailable`）。
2. **`503 worker_recovering` 共享普通重试预算且退避过短**：板端 worker 崩溃重启需要数十秒恢复窗口，但 `yi-agent` 将 HTTP 503 `worker_recovering` 归类为普通 `ProviderError::Server`，与前序故障共享 `stall_retries`（默认仅 3 次）且使用固定 `[2, 4, 8]` 秒退避——`c1` 在 Turn 6 #3/#4 仅等待 4s + 8s（12 秒）即耗尽预算失败。
3. **缺少活跃流安全阀与失败流分通道可观测性**：`accumulate_stream_guarded` 在流持续收到 SSE 事件时永不触发 `idle_timeout`，对单轮数万事件或长文本重复死循环毫无拦截能力；同时 `ces_demo_enabled` 已开启的 `X-Request-Id` server-side abort 仅在用户主动取消时触发，无法在检测到失控流时主动通知板端释放算力；且失败日志仅打印总 `event_count`，无法区分事件集中在思考、正文还是工具参数。
4. **`invalid_model_tool_output` 原样盲重试**：`think_phase` 冻结 `operation` 快照后对可重试失败原样重发完全相同的请求。同批 `case_12` 的 `invalid_model_tool_output` 发生在 `event_count = 6`（短流偶发，原样重试即恢复），而 `c1` 发生在 22k~26k 事件之后（长流失控），原样重发只会导致再次消耗 5~10 分钟并再次失败。

> **关联修复说明（避免重复改动）**：本次排查同时发现的「`OpenaiParser` 在 `Stop` 之后发射 `ThinkingBlock` 导致被 `guard_terminal` 静默丢弃」问题，已由正在执行的看板卡片 `2026-12-30-openai-chat-thinking-block-before-stop`（Spec: `docs/superpowers/specs/2026-12-30-openai-chat-thinking-block-before-stop-design.md`）在 `openai/stream.rs` 侧彻底修复。本设计**不再重复修改** `openai/stream.rs` 或 `guard_terminal`，仅在 CES Demo Flag 下补充失败流分通道可观测性，避免与该卡产生合并冲突。

## 2. 架构原则与特性开关归属

本设计包含 **2 项通用能力** 与 **3 项 CES Demo Flag 保护能力**：

| 能力 | 归属 | 说明 |
|---|---|---|
| 1. Chat Completions 可配置 `max_tokens` | 通用 | 不写死默认值；由 `models.json` 按模型声明，未配置时不发送该字段 |
| 2. `503 worker_recovering` 独立恢复等待策略 | 通用 | 独立重试预算 + 更长退避 + jitter + `Retry-After` 解析 |
| 3. 失败流分通道事件/字节可观测性 | CES Demo Flag | 统计并日志输出 `reasoning` / `text` / `tool_delta` / `other` 事件数与字节数 |
| 4. 活跃流安全阀 + 联动 `server_abort` | CES Demo Flag | 事件数软上限 + 滑动窗口重复死循环检测，触发后主动调用 `provider.abort_request` |
| 5. `invalid_model_tool_output` 短/长流分流与瞬态纠偏恢复 | CES Demo Flag | 区分短流偶发与长流失控，注入不落盘的瞬态纠偏用户提示 |

**分层注入原则（严禁 core/llm 依赖全局静态状态）**：
- `yi-agent-core` 与 `yi-agent-llm` 不读取任何进程级全局 `AtomicBool`。
- 由 `yi-agent-runtime` 在 `bootstrap::build_agent_config` 及 `live_settings::binding` 处读取 `crate::ces_demo_gate::is_process_ces_demo_enabled()`，显式注入到 `AgentConfig` 的配置字段（例如 `stream_resilience: StreamResilienceConfig`）及热更新快照中。
- 未开启 CES Demo Flag 时，`stream_resilience.enabled == false`，3 项 CES Demo 能力完全关闭，保持现有行为零回归；单测可直接构造 `StreamResilienceConfig` 并发运行，无全局锁冲突。

---

## 3. 详细设计

### 3.1 通用能力一：Chat Completions 可配置 `max_tokens`

1. **配置模型（不写死任何默认数值）**：
   - 在 `yi-agent-rs/crates/yi-agent-runtime/src/models.rs` 的 `ModelEntry` 中新增字段：
     ```rust
     #[serde(default, deserialize_with = "de_optional_u32", skip_serializing_if = "Option::is_none")]
     pub max_tokens: Option<u32>,
     ```
   - 与 `context_length` 保持一致的宽容反序列化语义：缺失、`null`、`0`、负数或非法类型均降级为 `None`（不发 `max_tokens` 字段）；仅正整数（`>= 1`）生效。
2. **配置透传链路**：
   - `yi-agent-runtime/src/config.rs`：`RuntimeConfig` 新增 `pub max_tokens: Option<u32>`（默认 `None`）。
   - `yi-agent-runtime/src/models.rs`：`resolve_effective` 将选中 `ModelEntry.max_tokens`（经 `.filter(|&v| v > 0)` 归一化）写入 `RuntimeConfig.max_tokens`；在无对应条目或条目未配置时保持 `None`。
   - `yi-agent-runtime/src/bootstrap.rs`：`build_agent_config` 将 `cfg.max_tokens` 透传至 `AgentConfig.gen_params.max_tokens`。
   - `yi-agent-llm/src/openai/types.rs`：`OpenaiGenParams.max_tokens` 已有 `#[serde(skip_serializing_if = "Option::is_none")]` 且 `From<ProviderRequest>` 已透传 `req.params.max_tokens`，补充序列化单测覆盖 `None`（省略字段）与 `Some(8192)`（精确输出 `"max_tokens": 8192`）两种情况。

### 3.2 通用能力二：`503 worker_recovering` 独立恢复等待策略

1. **结构化错误识别**：
   - 在 `yi-agent-core/src/provider.rs` 的 `ProviderError` 中新增变体：
     ```rust
     #[error("worker recovering: {message}")]
     WorkerRecovering {
         retry_after_secs: Option<u64>,
         message: String,
     },
     ```
   - 在 `yi-agent-llm/src/openai/error.rs`：
     - `map_status_error(resp: reqwest::Response)` 在消费响应体之前先读取 HTTP `Retry-After` 响应头，解析为 `Option<u64>`（支持标准整数秒格式，如 `Retry-After: 15`；非法或非正整数值忽略返回 `None`）。
     - 新增 `map_status_error_with_retry_after(status: u16, body: &str, retry_after_secs: Option<u64>) -> ProviderError`（保留原有 `map_status_error_from(status, body)` 作为包装器调用前者并传 `None`）。
     - 当 `status == 503` 且响应体 JSON 满足 `error.code` 大小写不敏感等于 `"worker_recovering"`（或退化检查结构化字段）时，返回 `ProviderError::WorkerRecovering { retry_after_secs, message: format!("{status}: {body}") }`。
   - 在 `yi-agent-llm/src/stream_error.rs`：
     - 在 `Class` 中新增 `Class::WorkerRecovering`（在 `classify_label` 中精确匹配 `"worker_recovering"`），优先级高于普通 `Class::Server`，映射为 `ProviderError::WorkerRecovering { retry_after_secs: None, message: diagnostics }`。
   - 在 `yi-agent-runtime/src/onboarding.rs` 与 `yi-agent-subagent/src/lib.rs` 补齐 `ProviderError::WorkerRecovering { .. }` 的 match arm（归类为可重试服务端错误）。
2. **独立重试预算与退避算法**：
   - 在 `yi-agent-core/src/agent.rs` 的 `AgentConfig` / `RetryPolicy` 中新增独立配置：
     - `worker_recovering_retries: u16`（默认 `6`）
     - `worker_recovering_backoff_secs: Vec<u64>`（默认 `vec![5, 10, 15, 20, 30, 30]`）
     - `worker_recovering_max_delay_secs: u64`（默认 `60`）
   - `think_phase` 维护独立的 `worker_recovering_retries: u16 = 0` 计数器，**不消耗 `stall_retries`**。
   - 退避计算（第 `attempt` 次，1-based）：
     - 基础延迟 `base = schedule.get(attempt - 1).or(schedule.last()).copied().unwrap_or(30)`；
     - 叠加 `±20%` 确定性或随机抖动（范围 `[base * 0.8, base * 1.2]`）；
     - 若 `retry_after_secs` 存在，先钳位到 `min(retry_after_secs, max_delay_secs)`，最终等待取 `max(jittered_base, clamped_retry_after)`，总上限钳位到 `max_delay_secs`（60s）。
   - 复用现有 `RetryCause::ServerError` 发射 `AgentEvent::ProviderRetry`（不改动前端/RPC 协议枚举），并在 `tracing::warn!` 中记录 `worker_recovering = true`、`attempt`、`max`、`delay_secs`、`retry_after_secs`。
   - 等待期间同样支持 `cancel_token` 即时取消，且在 sleep 之前已释放 `ProviderTurnLease`。

### 3.3 CES Demo Flag 能力一：失败流分通道可观测性

1. 在 `yi-agent-core/src/provider.rs` 定义 `StreamChannelCounts`：
   ```rust
   #[derive(Debug, Clone, Default, PartialEq, Eq)]
   pub struct StreamChannelCounts {
       pub total_events: u64,
       pub reasoning_events: u64,
       pub text_events: u64,
       pub tool_delta_events: u64,
       pub other_events: u64,
       pub reasoning_bytes: usize,
       pub text_bytes: usize,
       pub tool_delta_bytes: usize,
   }
   ```
2. 在流累加循环中统计每个到达事件所属通道及字节增量：
   - `ProviderEvent::ReasoningDelta { text, .. }` → `reasoning_events += 1`, `reasoning_bytes += text.len()`
   - `ProviderEvent::TextDelta(text)` → `text_events += 1`, `text_bytes += text.len()`
   - `ProviderEvent::ToolUseDelta { partial_json, .. }` → `tool_delta_events += 1`, `tool_delta_bytes += partial_json.len()`
   - 其余事件 → `other_events += 1`
   - 无论哪种事件均 `total_events += 1`。
3. 当 `stream_resilience.enabled == true` 且流以失败 / stall / 安全阀熔断结束时，在 `tracing::warn!` 中结构化输出 `StreamChannelCounts` 的全部字段（`total_events`, `reasoning_events`, `text_events`, `tool_delta_events`, `other_events`, `reasoning_bytes`, `text_bytes`, `tool_delta_bytes`），用于定位失控流发生在哪个通道。

### 3.4 CES Demo Flag 能力二：活跃流安全阀 + 联动 `server_abort`

1. **独立纯逻辑检测模块 `yi-agent-core/src/stream_guard.rs`**：
   - 定义配置结构体 `StreamResilienceConfig`（默认关闭，`enabled: false`）：
     ```rust
     #[derive(Debug, Clone, PartialEq, Eq)]
     pub struct StreamResilienceConfig {
         pub enabled: bool,
         pub max_events_per_turn: u64,             // 默认 16_000
         pub repeat_window_bytes: usize,           // 默认 4_096
         pub repeat_check_interval_bytes: usize,   // 默认 256
         pub repeat_min_period_bytes: usize,       // 默认 24
         pub repeat_max_period_bytes: usize,       // 默认 512
         pub repeat_min_occurrences: usize,        // 默认 6
         pub repeat_min_span_bytes: usize,         // 默认 512
         pub short_stream_event_threshold: u64,    // 默认 2_000
         pub max_corrective_retries: u16,          // 默认 2
     }
     ```
   - 定义熔断原因枚举 `StreamGuardTrip`：
     - `MaxEventsExceeded { events: u64, limit: u64 }`
     - `RepetitionLoop { channel: StreamGuardChannel, period_bytes: usize, repeats: usize }`
   - **事件数软上限**：每次收到事件递增计数，当 `events > max_events_per_turn` 时返回 `Some(StreamGuardTrip::MaxEventsExceeded { .. })`。
   - **重复死循环检测**：
     - 分别为 `Reasoning`、`Text`、`ToolDelta` 三个通道各自维护独立的尾部滑动窗口（`Vec<u8>`，截断保留最近 `repeat_window_bytes` 字节，按字节操作避免 UTF-8 切片 panic）。
     - 仅在某通道自上次检查以来新增字节数 `>= repeat_check_interval_bytes`（256 B）时触发一次周期扫描，保证 CPU 开销可忽略。
     - 周期扫描算法：在尾部窗口 `buf`（长度 `L`）中，枚举周期 `p ∈ [repeat_min_period_bytes, min(repeat_max_period_bytes, L / repeat_min_occurrences)]`：
       - 从末尾向前比对 `buf[L - p .. L]` 与相邻前段 `buf[L - (k+1)*p .. L - k*p]`，统计连续完全相等的重复次数 `repeats`；
       - 若 `repeats >= repeat_min_occurrences`（6）且覆盖总字节 `repeats * p >= repeat_min_span_bytes`（512），且周期片段不全是纯空白字符（避免误杀合法缩进/空行），则立即返回 `Some(StreamGuardTrip::RepetitionLoop { channel, period_bytes: p, repeats })`。
2. **接入 `accumulate_stream` 与联动 `server_abort`**：
   - 在 `yi-agent-core/src/provider.rs` 新增 `StreamEnd::GuardTripped(StreamGuardTrip)` 及 `AccumulateOutcome { content, end, usage, counts }`，并新增 `accumulate_stream_with_guard(...) -> Result<AccumulateOutcome, ProviderError>`（保留 `accumulate_stream` 与 `accumulate_stream_guarded` 原签名不变，内部委托）。
   - 在 `yi-agent-core/src/agent.rs` 的 `consume_think_stream` 中：
     - 根据 `ctx.config.stream_resilience`（当 `enabled == true`）构造 `StreamGuard` 传入 `accumulate_stream_with_guard`。
     - 当返回 `StreamEnd::GuardTripped(trip)` 时：
       - 记录 `tracing::warn!`（含 `trip`、`request_id` 与 `StreamChannelCounts`）；
       - 立即 `drop(stream)` 断开本地读取，并异步调用 `ctx.provider.abort_request(&request_id).await`（与用户取消路径一致，设短超时如 3 秒防止 abort 请求本身卡死，不阻塞恢复流程）；
       - 将本次 `StreamEnd::GuardTripped(trip)` 与 `counts` 返回给 `think_phase` 进入带纠偏提示的恢复分支。

### 3.5 CES Demo Flag 能力三：`invalid_model_tool_output` 短/长流分流与瞬态纠偏恢复

1. **精确识别 `invalid_model_tool_output`**：
   - 在 `yi-agent-core/src/provider.rs` 的 `ProviderError` 中新增变体：
     ```rust
     #[error("invalid model tool output: {0}")]
     InvalidModelToolOutput(String),
     ```
   - 在 `yi-agent-llm/src/stream_error.rs` 中新增 `Class::InvalidModelToolOutput`，精确匹配 `code == "invalid_model_tool_output"`（优先级高于普通 `Class::Server`），映射为 `ProviderError::InvalidModelToolOutput(diagnostics)`。
   - 在 `yi-agent-core/src/agent.rs` 的 `retryable_provider_error_cause` 中：`ProviderError::InvalidModelToolOutput(_)` 在非 CES Demo 模式下保持映射到 `Some(RetryCause::ServerError)`（与当前行为兼容）；在 CES Demo 模式下由分流状态机接管。
2. **短流 / 长流分流规则（仅 `stream_resilience.enabled == true` 生效）**：
   - 在 `think_phase` 中新增独立状态：
     - `short_tool_output_plain_retried: bool = false`
     - `corrective_retries: u16 = 0`
     - `ephemeral_nudge: Option<String> = None`
   - 遇到 `StreamEnd::Failed(ProviderError::InvalidModelToolOutput(_))` 时：
     - **短流**（`counts.total_events < cfg.short_stream_event_threshold`，默认 `2_000`）且 `!short_tool_output_plain_retried`：
       - 标记 `short_tool_output_plain_retried = true`，消耗 1 次 `stall_retries`（若预算未耗尽），按默认 2s 退避原样重发同一 `operation`（不加纠偏提示）。
     - **长流**（`counts.total_events >= 2_000`）或 **短流原样重试后第 2 次再次触发**：
       - 进入**瞬态纠偏恢复**分支。
   - 遇到 `StreamEnd::GuardTripped(trip)` 时：
     - 直接进入**瞬态纠偏恢复**分支。
3. **瞬态纠偏恢复（Ephemeral Nudge）**：
   - 独立预算 `corrective_retries < cfg.max_corrective_retries`（默认最多 **2 次**）；超过 2 次则放弃并按失败终止当前 turn。
   - 每次进入纠偏恢复时：
     - `corrective_retries += 1`；
     - 退避 2 秒（支持取消、先释放 `ProviderTurnLease`），通过 `AgentEvent::ProviderRetry { attempt: corrective_retries, max: cfg.max_corrective_retries, idle_secs: 0, cause: RetryCause::ServerError }` 通知调用方（日志标注 `corrective_retry = true`）；
     - 构造下一次发送给 provider 的请求时，**基于冻结的 `operation` 克隆一份临时 `ProviderRequest`**，仅在该临时请求的 `messages` 末尾追加一条 `Message::user(CORRECTIVE_NUDGE)`（不重复叠加多条，每次纠偏覆盖更新 `ephemeral_nudge`）。
   - **严格瞬态不变量**：
     - 绝不写入 `session`（`threads.db` / `messages`）；
     - 绝不发射任何用户消息事件（前端 UI 不显示假用户气泡）；
     - 若后续重试成功，正常提交 assistant 响应后该 `ephemeral_nudge` 自动丢弃。
   - 纠偏提示词（简洁英文，适用于模型遵循）：
     ```text
     [System recovery notice] Your previous response was aborted because it generated an excessively long/repetitive stream or a malformed tool call. Keep your reasoning brief and emit a valid, concise tool call. If you are writing a large file, write a minimal working skeleton first or split the work into smaller incremental edits instead of outputting the entire file in one call.
     ```

### 3.6 `yi-agent-runtime` 热切换注入

- 在 `yi-agent-core/src/stream_guard.rs` 定义 `StreamResilienceGate = Arc<dyn Fn() -> bool + Send + Sync>`（通过包装类型或手动 `Debug` 实现，保持 `AgentConfig: Debug + Clone`）。
- 在 `AgentConfig` 中增加：
  - `pub stream_resilience: StreamResilienceConfig`（默认 `StreamResilienceConfig::disabled()`）；
  - `pub stream_resilience_gate: Option<StreamResilienceGate>`（默认 `None`；当为 `Some(gate)` 时，以 `gate()` 的返回值动态覆盖 `stream_resilience.enabled`）。
- 在 `yi-agent-runtime/src/bootstrap.rs` 的 `build_agent_config` 中：
  - 注入 `stream_resilience: StreamResilienceConfig::ces_demo_default()`（含全部默认阈值）与 `stream_resilience_gate: Some(Arc::new(crate::ces_demo_gate::is_process_ces_demo_enabled))`——与 `OpenaiProvider::with_server_abort_enabled` 完全同构，确保运行期切换 CES Demo Flag 无需重启会话即可立即生效，同时不破坏 `LiveAgentSnapshot` 既有结构，单测中 `stream_resilience_gate` 为 `None` 时直接受 `stream_resilience.enabled` 控制。

---

## 4. 非目标

- 不修改 `yi-agent-llm/src/openai/stream.rs` 或 `guard_terminal`（由在跑卡片 `2026-12-30-openai-chat-thinking-block-before-stop` 负责）。
- 不为 `max_tokens` 设置硬编码默认数字（未配置时严格省略该字段）。
- 不修改对外 JSON-RPC / TypeScript 协议的 `RetryCause` 枚举变体集合（复用 `RetryCause::ServerError`）。
- 不在 Anthropic 或 OpenAI Responses 通道强制启用 `max_tokens` 新默认值（仅按现有 `GenParams.max_tokens` 透传机制工作）。

---

## 5. 验收标准

1. **可配置 `max_tokens`**：
   - `models.json` 中未配置或配置 `0` / 非法值时，`OpenaiRequest` JSON 不包含 `"max_tokens"` 键；
   - 配置正整数（如 `8192`）时，`ModelEntry` → `RuntimeConfig` → `AgentConfig.gen_params.max_tokens` → `OpenaiRequest` JSON 精确输出 `"max_tokens": 8192`。
2. **`503 worker_recovering` 独立恢复**：
   - HTTP 503 + `{"error":{"code":"worker_recovering",...}}` 与 SSE 帧 `code: "worker_recovering"` 均映射为 `ProviderError::WorkerRecovering`；
   - 解析 `Retry-After` 响应头并钳位至 60s；
   - 最多重试 6 次，不消耗 `stall_retries`（例如先经历 2 次普通 `ServerError`，再经历 4 次 `WorkerRecovering`，仍能恢复成功）；支持取消。
3. **分通道可观测性与活跃流安全阀（CES Demo Flag）**：
   - `StreamGuard` 单测覆盖：事件数超过 `max_events_per_turn` 触发 `MaxEventsExceeded`；`Reasoning`/`Text`/`ToolDelta` 三通道周期重复文本触发 `RepetitionLoop`；正常非重复长代码与纯空白缩进不误杀；多字节 UTF-8 文本不 panic；
   - 触发安全阀后立即调用 `provider.abort_request(&request_id)`；
   - `stream_resilience.enabled == false` 时安全阀完全不触发。
4. **`invalid_model_tool_output` 短/长流分流与瞬态纠偏（CES Demo Flag）**：
   - 短流（`< 2000` events）首次触发先原样重试 1 次（不带纠偏提示），成功则正常结束；若第 2 次仍失败则切换瞬态纠偏；
   - 长流（`>= 2000` events）或安全阀熔断直接进入瞬态纠偏（最多 2 次）；
   - 断言发给 provider 的重试请求末尾包含临时纠偏 user 消息，但 `session.messages()` 与发射的 `AgentEvent` 序列中**绝不包含**该临时消息。
5. **CI 与进度文档**：
   - 分支内 `cargo fmt --all` 与 `just ci-fast` 全绿，合并前后 `just ci` 全绿；
   - 同步更新 `docs/project-management/` 对应模块进度文档。
