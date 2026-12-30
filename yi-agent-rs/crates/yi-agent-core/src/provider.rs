//! Provider trait for LLM backends.

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde::Serialize;

use crate::message::ContentBlock;
use crate::message::Message;
use crate::tool::ToolSchema;

/// Request to a provider.
#[derive(Debug, Clone)]
pub struct ProviderRequest {
    /// Model identifier (e.g. "claude-sonnet-4-5"). Interpreted by the provider.
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSchema>,
    pub params: GenParams,
    /// Optional per-attempt correlation ID used by providers that support
    /// server-side request cancellation (e.g. `X-Request-Id` + `/abort_requests`).
    pub request_id: Option<String>,
}

/// Generation parameters (all optional, provider uses its defaults if None).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GenParams {
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub top_p: Option<f32>,
    pub stop_sequences: Option<Vec<String>>,
    /// `reasoning_effort` 档位；`None` = 不发该字段（零回归默认）。
    pub reasoning_effort: Option<String>,
    /// 显式关闭思考；`None` = 不动（零回归默认），`Some(true)` = 本次调用不思考。
    ///
    /// 单独一个布尔位而非复用 `reasoning_effort`，是因为三条通道表达「不思考」
    /// 的方式互不相同：chat 用 `effort: "none"`，responses 靠不发 `reasoning`
    /// 块，Anthropic 要把 `thinking` 整个字段省掉——后者根本无法用 effort 表达
    /// （它原本是无条件自适应思考）。调用方只声明意图，翻译交给各通道。
    ///
    /// 设置它即代表「本调用不需要推理」：`reasoning_effort` 在此时应一并忽略。
    pub disable_thinking: Option<bool>,
}

/// Token usage from a provider response.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cache_creation_input_tokens: Option<u32>,
    pub cache_read_input_tokens: Option<u32>,
    /// 推理模型消耗的 reasoning token（responses 提供；chat 常为 None）。
    pub reasoning_tokens: Option<u32>,
    /// `input_tokens` 是否**不含**缓存命中。
    ///
    /// Anthropic 原生为 `true`（真实 prompt 总量 = input + cache_read +
    /// cache_creation）；OpenAI 系为 `false`（`prompt_tokens` 已含缓存）。
    /// 只用于派生上下文占用口径，不参与计费、不落盘、不上线协议。
    #[serde(skip)]
    pub input_tokens_exclude_cache: bool,
}

impl TokenUsage {
    /// 把一条后到的 usage 片段合进当前快照。
    ///
    /// provider 可能分多次报告同一次请求的用量：Anthropic 的 `message_start`
    /// 带 `input_tokens` 与 cache 字段，末端的 `message_delta` 只带
    /// `output_tokens`。若用「后到者整体覆盖」，先到的非零值会被抹成 0，
    /// 而自动压缩正是靠 `input_tokens` 判定（见 `Session::last_input_tokens`）。
    ///
    /// 合并规则：
    /// - `u32` 字段：后到的**非零**值覆盖；零值视为「本次未报告」，保留旧值。
    /// - `Option<u32>` 字段：`Some` 覆盖，`None` 保留旧值。
    ///
    /// 已知局限：无法表达「真实值为 0 且需把此前的非零值清零」。对 token 计数
    /// 该场景不存在（一次请求的 `input_tokens` 不会由非零变 0），故接受。
    pub fn merge_snapshot(&mut self, next: &TokenUsage) {
        if next.input_tokens != 0 {
            self.input_tokens = next.input_tokens;
        }
        if next.output_tokens != 0 {
            self.output_tokens = next.output_tokens;
        }
        if next.cache_creation_input_tokens.is_some() {
            self.cache_creation_input_tokens = next.cache_creation_input_tokens;
        }
        if next.cache_read_input_tokens.is_some() {
            self.cache_read_input_tokens = next.cache_read_input_tokens;
        }
        if next.reasoning_tokens.is_some() {
            self.reasoning_tokens = next.reasoning_tokens;
        }
        // 同一次调用内标记恒定；OR 保证后到的事件（如 Anthropic
        // `message_delta`，只带 output）不会把 true 冲回 false。
        self.input_tokens_exclude_cache |= next.input_tokens_exclude_cache;
    }

    /// 本次请求的**完整 prompt 总量**（上下文占用口径）。
    ///
    /// 与 `input_tokens` 的区别只在 Anthropic 原生通道：那里的 `input_tokens`
    /// 不含缓存命中部分。OpenAI 系的 `prompt_tokens` 已经包含缓存，直接返回。
    pub fn prompt_total_tokens(&self) -> u32 {
        if !self.input_tokens_exclude_cache {
            return self.input_tokens;
        }
        self.input_tokens
            .saturating_add(self.cache_read_input_tokens.unwrap_or(0))
            .saturating_add(self.cache_creation_input_tokens.unwrap_or(0))
    }

    /// 本次请求实际需要 prefill 计算的 token 数（总 prompt 长度减去缓存读取命中）。
    ///
    /// - OpenAI 系（`input_tokens_exclude_cache == false`）：
    ///   `prompt_total_tokens() == input_tokens`，减去 `cache_read_input_tokens`
    ///   得到未命中缓存的新增 prefill token 数。
    /// - Anthropic 原生（`input_tokens_exclude_cache == true`）：
    ///   `prompt_total_tokens() == input_tokens + cache_read + cache_creation`，
    ///   减去 `cache_read_input_tokens` 得到 `input_tokens + cache_creation`
    ///   （首次写入缓存的 token 同样需要本次 prefill 计算）。
    pub fn uncached_prefill_tokens(&self) -> u32 {
        self.prompt_total_tokens()
            .saturating_sub(self.cache_read_input_tokens.unwrap_or(0))
    }
}

/// Reasoning 增量的种类：完整思考正文 vs 结构化摘要。
///
/// `Serialize` 是给线协议用的：`AgentEvent::ReasoningDelta` 的序列化必须带上
/// kind，`thread/reasoningDelta` 通知的 `kind` 字段直接复用本枚举的 wire 形状。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ReasoningKind {
    /// 完整思考正文（DeepSeek 的 reasoning_text）。
    Content,
    /// 结构化摘要（GPT-6 的 reasoning_summary_text）。
    Summary,
}

/// 非致命运行期告知的严重级别。
///
/// 同上：`Serialize` 供 `AgentEvent::Notice` 与 `thread/notice` 通知使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum NoticeLevel {
    Info,
    Warn,
}

/// 非致命的运行期告知条目（回退/降级），聚合在 [`ProviderResponse`] 上。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderNotice {
    pub level: NoticeLevel,
    pub text: String,
}

/// 端点风格。解析非法值落回 `Auto`，绝不因一个手写值让条目失效。
/// 唯一定义处：runtime 的 `RuntimeConfig` 与 llm 的 provider 都引用本类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiStyle {
    Auto,
    Responses,
    Chat,
}

impl ApiStyle {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "responses" => Self::Responses,
            "chat" => Self::Chat,
            _ => Self::Auto,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Responses => "responses",
            Self::Chat => "chat",
        }
    }
}

/// Streaming event from a provider.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderEvent {
    TextDelta(String),
    ToolUseStart {
        id: String,
        name: String,
    },
    ToolUseDelta {
        id: String,
        partial_json: String,
    },
    ToolUseEnd {
        id: String,
    },
    Stop {
        reason: StopReason,
    },
    /// A mid-stream transport failure. Carries the classified error so the
    /// agent loop can decide retryability without string matching.
    StreamError(ProviderError),
    Usage(TokenUsage),
    /// 归一化的思维链增量；两个端点都映射到它。
    ReasoningDelta {
        text: String,
        kind: ReasoningKind,
    },
    /// 一个完整的、携带凭证的思考块。块级（非流式）。
    ///
    /// 与 [`ProviderEvent::ReasoningDelta`]（展示通道）严格分离：本事件是**协议数据**，
    /// 用于构造 [`crate::message::ContentBlock::Thinking`] 并参与上下文回传。
    /// 两者互不替代——`display:"omitted"` 时只有本事件、没有 `ReasoningDelta`。
    ThinkingBlock {
        /// 明文摘要（可为空串）。
        text: String,
        /// 凭证形态。
        token: crate::message::ThinkingToken,
    },
    /// 非致命的运行期告知（回退/降级），展示在状态栏级。
    Notice {
        level: NoticeLevel,
        text: String,
    },
}

/// Why generation stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    StopSequence,
    /// No provider event arrived within the configured idle timeout. This is
    /// synthesized by `accumulate_stream`, never reported by a provider, and is
    /// the only stop reason the agent loop retries.
    Stalled,
    Other(String),
}

/// Accumulated provider response.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderResponse {
    pub content: Vec<ContentBlock>,
    pub stop_reason: StopReason,
    /// 流中收到的非致命告知（如 auto 回退到 chat）；默认空。
    pub notices: Vec<ProviderNotice>,
}

/// Errors from a provider.
#[derive(Debug, Clone, PartialEq, thiserror::Error, Serialize)]
pub enum ProviderError {
    #[error("network error: {0}")]
    Network(String),
    /// A non-timeout connection break: the peer reset, a transport error that
    /// arrived before the protocol produced a terminal event, or a stream that
    /// closed cleanly without ever delivering a stop event. Kept apart from
    /// [`ProviderError::Network`], which the agent loop treats as a request
    /// deadline; conflating them would misreport a reset as a timeout.
    ///
    /// [`accumulate_stream`] reports both cases as `Connection`: a transport
    /// error surfaces through the stream itself, and a stop-less EOF is
    /// synthesised into
    /// `Failed(Connection("stream ended without a terminal stop"))` because a
    /// response that never terminated is transport-incomplete, not a benign
    /// end. The agent loop retries both like any other transient break.
    #[error("connection error: {0}")]
    Connection(String),
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("rate limited")]
    RateLimited,
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("server error: {0}")]
    Server(String),
    #[error("stream error: {0}")]
    Stream(String),
    /// 网关声明后台 worker 正在恢复（HTTP 503 `worker_recovering` 或 SSE 同码）：
    /// 请求本身没有问题，等待后可原样重投；`retry_after_secs` 来自 HTTP
    /// `Retry-After` 头（非正/非法/缺失时为 `None`）。
    #[error("worker recovering: {message}")]
    WorkerRecovering {
        retry_after_secs: Option<u64>,
        message: String,
    },
    /// 模型在工具调用通道上产出了无法使用的内容（板端 `invalid_model_tool_output`）。
    #[error("invalid model tool output: {0}")]
    InvalidModelToolOutput(String),
}

/// How a provider stream ended. A transport failure keeps its classified error
/// so the caller can decide retryability and still keep partial content.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEnd {
    /// A terminal stop reason, whether provider-reported or synthesized.
    Stopped(StopReason),
    /// A mid-stream transport failure (e.g. a request deadline).
    Failed(ProviderError),
    /// Active stream guard aborted the stream due to event cap or repetition loop.
    GuardTripped(crate::stream_guard::StreamGuardTrip),
}

/// Accumulate a provider stream into content blocks, stop reason, and last usage.
/// `on_event` is called for each provider event (text delta, usage, etc.).
/// Returns `None` for usage if the stream emitted no `ProviderEvent::Usage`.
///
/// If `idle_timeout` is set and no event arrives within that duration, the
/// stream is considered stalled: the loop breaks and whatever was accumulated
/// so far is returned with `StopReason::Stalled`. This prevents the agent from
/// hanging forever when the provider connection goes silent without a proper
/// terminal event.
pub async fn accumulate_stream<F>(
    stream: BoxStream<'static, ProviderEvent>,
    on_event: F,
    idle_timeout: Option<std::time::Duration>,
) -> Result<(Vec<ContentBlock>, StreamEnd, Option<TokenUsage>), ProviderError>
where
    F: FnMut(ProviderEvent),
{
    accumulate_stream_guarded(stream, on_event, idle_timeout, |_| true).await
}

/// The reason a guarded accumulation stopped early.
pub const BUDGET_EXHAUSTED: &str = "side production budget exhausted";

/// One accumulated stream: content, how it ended, usage and per-channel counters.
#[derive(Debug, Clone, PartialEq)]
pub struct AccumulateOutcome {
    pub content: Vec<ContentBlock>,
    pub end: StreamEnd,
    pub usage: Option<TokenUsage>,
    pub counts: crate::stream_guard::StreamChannelCounts,
}

/// [`accumulate_stream_guarded`] plus optional active stream-guard protection
/// and per-channel event/byte counters.
///
/// `guard` is consulted after each event is counted: a trip ends the stream with
/// [`StreamEnd::GuardTripped`] before that event is forwarded or accumulated.
pub async fn accumulate_stream_with_guard<'a, F, G>(
    mut stream: BoxStream<'a, ProviderEvent>,
    mut on_event: F,
    idle_timeout: Option<std::time::Duration>,
    mut admit: G,
    mut guard: Option<&mut crate::stream_guard::StreamGuard>,
) -> Result<AccumulateOutcome, ProviderError>
where
    F: FnMut(ProviderEvent),
    G: FnMut(usize) -> bool,
{
    let mut counts = crate::stream_guard::StreamChannelCounts::default();
    let mut content = Vec::new();
    let mut current_text = String::new();
    let mut tool_uses: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    let mut end = StreamEnd::Stopped(StopReason::EndTurn);
    let mut received_stop = false;
    // A transport failure ends the loop early; it must not be mistaken for an
    // EOF-without-stop below, which would overwrite the classified error.
    let mut saw_terminal = false;
    let mut last_usage: Option<TokenUsage> = None;

    tracing::debug!(
        ?idle_timeout,
        "accumulate_stream: start consuming provider stream"
    );
    let mut event_count: usize = 0;
    let stalled = loop {
        let next = if let Some(to) = idle_timeout {
            match tokio::time::timeout(to, stream.next()).await {
                Ok(item) => item,
                Err(_) => {
                    tracing::warn!(
                        event_count,
                        idle_timeout_secs = to.as_secs(),
                        "accumulate_stream: idle timeout — no event within timeout, treating as stalled"
                    );
                    break true;
                }
            }
        } else {
            stream.next().await
        };

        let Some(event) = next else { break false };
        event_count += 1;
        counts.record(&event);
        let trip = guard
            .as_deref_mut()
            .and_then(|active_guard| active_guard.observe(&event));
        if let Some(trip) = trip {
            end = StreamEnd::GuardTripped(trip);
            saw_terminal = true;
            break false;
        }
        match event {
            ProviderEvent::TextDelta(s) => {
                // Reserve before appending: the budget must refuse the bytes
                // before they exist in the accumulator, not after.
                if !admit(s.len()) {
                    end = StreamEnd::Failed(ProviderError::Stream(BUDGET_EXHAUSTED.into()));
                    saw_terminal = true;
                    break false;
                }
                current_text.push_str(&s);
                on_event(ProviderEvent::TextDelta(s));
            }
            ProviderEvent::ToolUseStart { id, name } => {
                // Flush any buffered text either way, preserving prior behavior.
                if !current_text.is_empty() {
                    content.push(ContentBlock::Text(std::mem::take(&mut current_text)));
                }
                // A provider may stream an id-less / name-less tool-call
                // fragment (and never complete it). Such a fragment must never
                // become a tool call: an empty name resolves to no tool and
                // would surface as `tool not found: ` with a blank card.
                if id.is_empty() || name.is_empty() {
                    tracing::warn!(
                        ?id,
                        ?name,
                        "accumulate_stream: ignoring tool use with empty id or name"
                    );
                    continue;
                }
                tool_uses.insert(id.clone(), (name.clone(), String::new()));
                on_event(ProviderEvent::ToolUseStart { id, name });
            }
            ProviderEvent::ToolUseDelta { id, partial_json } => {
                if tool_uses.contains_key(&id) {
                    if !admit(partial_json.len()) {
                        end = StreamEnd::Failed(ProviderError::Stream(BUDGET_EXHAUSTED.into()));
                        saw_terminal = true;
                        break false;
                    }
                    if let Some((_, json)) = tool_uses.get_mut(&id) {
                        json.push_str(&partial_json);
                    }
                }
                on_event(ProviderEvent::ToolUseDelta { id, partial_json });
            }
            ProviderEvent::ToolUseEnd { id } => {
                if let Some((name, json)) = tool_uses.remove(&id) {
                    // 无参数工具可以完全不发参数增量：Anthropic 只发
                    // `content_block_start` + `content_block_stop`，累积的 JSON
                    // 就是空串。空串不是畸形数据，按空对象处理；非空但被截断的
                    // JSON 仍然报错——那确实意味着数据损坏。
                    let json = if json.trim().is_empty() {
                        "{}".to_string()
                    } else {
                        json
                    };
                    let input: serde_json::Value = serde_json::from_str(&json).map_err(|e| {
                        ProviderError::Stream(format!("malformed tool use JSON for id {id}: {e}"))
                    })?;
                    content.push(ContentBlock::ToolUse { id, name, input });
                }
            }
            ProviderEvent::Stop { reason } => {
                tracing::info!(
                    event_count,
                    stop_reason = ?reason,
                    "accumulate_stream: received Stop event"
                );
                end = StreamEnd::Stopped(reason);
                received_stop = true;
            }
            ProviderEvent::StreamError(error) => {
                // A transport failure is terminal, but any content accumulated
                // so far is still returned so consumers keep showing it.
                tracing::warn!(event_count, error = %error, "accumulate_stream: transport failure");
                end = StreamEnd::Failed(error);
                saw_terminal = true;
                break false;
            }
            ProviderEvent::Usage(u) => {
                // 一次请求的 usage 可能分多次到达（Anthropic 的 message_start
                // 给 input/cache，末尾 message_delta 只给 output_tokens）。整体
                // 覆盖会把先到的 input_tokens 抹成 0，而自动压缩正是靠它判定。
                match &mut last_usage {
                    Some(acc) => acc.merge_snapshot(&u),
                    None => last_usage = Some(u.clone()),
                }
                on_event(ProviderEvent::Usage(u));
            }
            ProviderEvent::ReasoningDelta { text, kind } => {
                // Reasoning is a separate channel: it is forwarded to the
                // caller for display but never merged into assistant content.
                on_event(ProviderEvent::ReasoningDelta { text, kind });
            }
            ProviderEvent::ThinkingBlock { text, token } => {
                if !admit(text.len()) {
                    end = StreamEnd::Failed(ProviderError::Stream(BUDGET_EXHAUSTED.into()));
                    saw_terminal = true;
                    break false;
                }
                // Flush any buffered text first, mirroring the ToolUseStart
                // drain: a block-level event must not jump ahead of text that
                // arrived before it, or wire order within `content` differs
                // from the stream order (e.g. Text("a") -> Thinking -> Text("b")
                // must yield [Text("a"), Thinking, Text("b")]).
                if !current_text.is_empty() {
                    content.push(ContentBlock::Text(std::mem::take(&mut current_text)));
                }
                // 块级协议数据：原子地进入 assistant content，同时转发。
                // 与 ReasoningDelta 不同，本事件**参与**上下文回传。
                content.push(crate::message::ContentBlock::Thinking {
                    text: text.clone(),
                    token: token.clone(),
                });
                on_event(ProviderEvent::ThinkingBlock { text, token });
            }
            ProviderEvent::Notice { level, text } => {
                // A non-fatal runtime notice is purely informational.
                on_event(ProviderEvent::Notice { level, text });
            }
        }
    };

    if saw_terminal {
        // `end` already holds the classified failure or the guard trip; keep it.
    } else if stalled {
        tracing::info!(
            event_count,
            pending_text_len = current_text.len(),
            "accumulate_stream: returning due to idle stall"
        );
        // Synthesize a stop reason so callers see a terminal signal.
        end = StreamEnd::Stopped(StopReason::Stalled);
    } else if !received_stop {
        // A stream that closes without a terminal `Stop` is an *incomplete*
        // response, not a benign end: the provider broke mid-answer, or a
        // gateway truncated the body. Reporting it as `Other(..)` would let the
        // agent commit half an answer (possibly a dangling tool call) and lose
        // the cause. A typed `Connection` says "transport-wise the response
        // never finished", which the agent loop retries like any other break.
        end = StreamEnd::Failed(ProviderError::Connection(
            "stream ended without a terminal stop".to_string(),
        ));
        tracing::warn!(
            event_count,
            "accumulate_stream: stream ended without Stop event"
        );
    } else {
        tracing::info!(
            event_count,
            end = ?end,
            has_usage = last_usage.is_some(),
            "accumulate_stream: stream ended (returned None)"
        );
    }
    if !current_text.is_empty() {
        content.push(ContentBlock::Text(current_text));
    }
    Ok(AccumulateOutcome {
        content,
        end,
        usage: last_usage,
        counts,
    })
}

/// [`accumulate_stream`] with a production-side admission check.
///
/// `admit(bytes)` is called **before** a fragment is appended to the in-flight
/// buffers (assistant text, tool-call JSON), so a side run cannot grow its
/// accumulation area without bound (spec §5.3, §7.1). When `admit` returns
/// `false` the stream breaks immediately and the partial content is *not*
/// returned as a valid result: the caller must not commit it to the session.
pub async fn accumulate_stream_guarded<'a, F, G>(
    stream: BoxStream<'a, ProviderEvent>,
    on_event: F,
    idle_timeout: Option<std::time::Duration>,
    admit: G,
) -> Result<(Vec<ContentBlock>, StreamEnd, Option<TokenUsage>), ProviderError>
where
    F: FnMut(ProviderEvent),
    G: FnMut(usize) -> bool,
{
    let outcome = accumulate_stream_with_guard(stream, on_event, idle_timeout, admit, None).await?;
    Ok((outcome.content, outcome.end, outcome.usage))
}

/// LLM provider trait.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Main method: stream events.
    async fn call_stream(
        &self,
        req: ProviderRequest,
    ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError>;

    /// Request server-side cancellation for an in-flight call identified by `request_id`.
    ///
    /// Returns `true` only when a cancellation request was actually dispatched and
    /// acknowledged (2xx) by the server, signaling the caller to briefly keep the
    /// original stream open and drain it to EOF so single-concurrency servers can
    /// release their slot cleanly. Default implementation is a no-op returning `false`.
    async fn abort_request(&self, _request_id: &str) -> bool {
        false
    }

    /// Convenience: accumulate stream into full response.
    async fn call(&self, req: ProviderRequest) -> Result<ProviderResponse, ProviderError> {
        let stream = self.call_stream(req).await?;
        // 告知只经由 `on_event` 回传，这里聚合成 `notices`（不改 accumulate_stream 签名）。
        let mut notices: Vec<ProviderNotice> = Vec::new();
        let (content, end, _usage) = accumulate_stream(
            stream,
            |event| {
                if let ProviderEvent::Notice { level, text } = event {
                    notices.push(ProviderNotice { level, text });
                }
            },
            None,
        )
        .await?;
        let stop_reason = match end {
            StreamEnd::Stopped(reason) => reason,
            StreamEnd::Failed(error) => return Err(error),
            // `Provider::call` accumulates without a guard, so a trip cannot
            // occur here; map it to a terminal stream error if one ever does.
            StreamEnd::GuardTripped(trip) => {
                return Err(ProviderError::Stream(format!(
                    "stream guard tripped: {trip:?}"
                )));
            }
        };
        Ok(ProviderResponse {
            content,
            stop_reason,
            notices,
        })
    }

    /// Non-streaming text completion. Builds a minimal request (no tools, no
    /// system prompt) and returns the concatenated text from the response.
    ///
    /// Useful for simple prompt-response flows like prefix extraction.
    async fn complete(&self, model: &str, prompt: &str) -> Result<String, ProviderError> {
        let req = ProviderRequest {
            model: model.to_string(),
            system: None,
            messages: vec![Message::user(prompt)],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        };
        let resp = self.call(req).await?;
        let mut text = String::new();
        for block in resp.content {
            if let ContentBlock::Text(s) = block {
                text.push_str(&s);
            }
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream::StreamExt;

    /// Mock provider that emits a predefined sequence of events.
    struct MockProvider {
        events: Vec<ProviderEvent>,
    }

    #[async_trait]
    impl Provider for MockProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let events = self.events.clone();
            Ok(futures::stream::iter(events).boxed())
        }
    }

    #[test]
    fn merge_snapshot_matrix() {
        // Case 1: 0 means "not reported", keep old; non-zero wins; None keeps old.
        let mut acc = TokenUsage {
            input_tokens: 100_000,
            output_tokens: 0,
            cache_read_input_tokens: Some(90_000),
            ..Default::default()
        };
        let next = TokenUsage {
            input_tokens: 0,
            output_tokens: 42,
            ..Default::default()
        };
        acc.merge_snapshot(&next);
        assert_eq!(
            acc.input_tokens, 100_000,
            "0 means 'not reported', keep old"
        );
        assert_eq!(acc.output_tokens, 42, "non-zero wins");
        assert_eq!(acc.cache_read_input_tokens, Some(90_000), "None keeps old");

        // Case 2: a non-zero later value wins.
        let mut acc = TokenUsage {
            input_tokens: 10,
            ..Default::default()
        };
        acc.merge_snapshot(&TokenUsage {
            input_tokens: 20,
            ..Default::default()
        });
        assert_eq!(acc.input_tokens, 20);

        // Case 3: Some overrides None and vice versa.
        let mut acc = TokenUsage {
            cache_creation_input_tokens: None,
            reasoning_tokens: Some(7),
            ..Default::default()
        };
        acc.merge_snapshot(&TokenUsage {
            cache_creation_input_tokens: Some(5),
            reasoning_tokens: None,
            ..Default::default()
        });
        assert_eq!(acc.cache_creation_input_tokens, Some(5));
        assert_eq!(acc.reasoning_tokens, Some(7));

        // Case 4: never demote the exclude-cache marker.
        let mut acc = TokenUsage {
            input_tokens: 100,
            cache_read_input_tokens: Some(900),
            input_tokens_exclude_cache: true,
            ..Default::default()
        };
        // Anthropic message_delta：input 为 0、标记未置（false）。
        acc.merge_snapshot(&TokenUsage {
            input_tokens: 0,
            output_tokens: 42,
            input_tokens_exclude_cache: false,
            ..Default::default()
        });
        assert!(
            acc.input_tokens_exclude_cache,
            "后到的事件不得把 true 冲回 false"
        );
        assert_eq!(acc.prompt_total_tokens(), 1000);
    }

    #[test]
    fn prompt_total_equals_input_when_cache_is_already_included() {
        let u = TokenUsage {
            input_tokens: 1000,
            output_tokens: 20,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: Some(600),
            reasoning_tokens: None,
            input_tokens_exclude_cache: false,
        };
        assert_eq!(
            u.prompt_total_tokens(),
            1000,
            "OpenAI 的 prompt_tokens 已含缓存，不得再加"
        );
    }

    #[test]
    fn prompt_total_sums_cache_when_input_excludes_it() {
        let u = TokenUsage {
            input_tokens: 100,
            output_tokens: 0,
            cache_creation_input_tokens: Some(7),
            cache_read_input_tokens: Some(900),
            reasoning_tokens: None,
            input_tokens_exclude_cache: true,
        };
        assert_eq!(u.prompt_total_tokens(), 1007);
    }

    #[test]
    fn prompt_total_treats_missing_cache_as_zero() {
        let u = TokenUsage {
            input_tokens: 42,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
            reasoning_tokens: None,
            input_tokens_exclude_cache: true,
        };
        assert_eq!(u.prompt_total_tokens(), 42);
    }

    #[test]
    fn uncached_prefill_tokens_subtracts_cache_read_for_openai_and_anthropic() {
        // OpenAI style: input_tokens includes cache_read
        let openai_partial = TokenUsage {
            input_tokens: 10_000,
            output_tokens: 200,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: Some(8_000),
            reasoning_tokens: None,
            input_tokens_exclude_cache: false,
        };
        assert_eq!(openai_partial.uncached_prefill_tokens(), 2_000);

        // OpenAI 100% cache hit
        let openai_full_hit = TokenUsage {
            input_tokens: 10_000,
            output_tokens: 50,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: Some(10_000),
            reasoning_tokens: None,
            input_tokens_exclude_cache: false,
        };
        assert_eq!(openai_full_hit.uncached_prefill_tokens(), 0);

        // OpenAI malformed cache_read > input_tokens saturates at 0
        let openai_underflow = TokenUsage {
            input_tokens: 100,
            output_tokens: 10,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: Some(250),
            reasoning_tokens: None,
            input_tokens_exclude_cache: false,
        };
        assert_eq!(openai_underflow.uncached_prefill_tokens(), 0);

        // Anthropic native: input_tokens excludes cache_read and cache_creation;
        // cache_creation still requires prefill computation, cache_read does not.
        let anthropic_mixed = TokenUsage {
            input_tokens: 500,
            output_tokens: 100,
            cache_creation_input_tokens: Some(1_500),
            cache_read_input_tokens: Some(8_000),
            reasoning_tokens: None,
            input_tokens_exclude_cache: true,
        };
        assert_eq!(anthropic_mixed.uncached_prefill_tokens(), 2_000);

        // Anthropic 100% cache hit (input=0, cache_creation=0, cache_read=8000)
        let anthropic_full_hit = TokenUsage {
            input_tokens: 0,
            output_tokens: 50,
            cache_creation_input_tokens: Some(0),
            cache_read_input_tokens: Some(8_000),
            reasoning_tokens: None,
            input_tokens_exclude_cache: true,
        };
        assert_eq!(anthropic_full_hit.uncached_prefill_tokens(), 0);
    }

    fn text_event(s: &str) -> ProviderEvent {
        ProviderEvent::TextDelta(s.to_string())
    }

    fn empty_request() -> ProviderRequest {
        ProviderRequest {
            model: "m".into(),
            system: None,
            messages: vec![],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        }
    }

    #[tokio::test]
    async fn accumulate_merges_split_usage_instead_of_overwriting() {
        // Anthropic 真实形状：message_start 给 input/cache，message_delta 只给
        // output_tokens。后到的整体覆盖会把 input_tokens 抹成 0，自动压缩永不触发。
        let provider = MockProvider {
            events: vec![
                text_event("hi"),
                ProviderEvent::Usage(TokenUsage {
                    input_tokens: 100_000,
                    output_tokens: 0,
                    cache_read_input_tokens: Some(90_000),
                    ..Default::default()
                }),
                ProviderEvent::Usage(TokenUsage {
                    input_tokens: 0,
                    output_tokens: 42,
                    ..Default::default()
                }),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        };
        let stream = provider.call_stream(empty_request()).await.unwrap();
        let (_content, _end, usage) = accumulate_stream(stream, |_| {}, None).await.unwrap();
        let usage = usage.expect("usage must be reported");
        assert_eq!(
            usage.input_tokens, 100_000,
            "input must survive the later output-only report"
        );
        assert_eq!(usage.output_tokens, 42);
        assert_eq!(usage.cache_read_input_tokens, Some(90_000));
    }

    #[tokio::test]
    async fn a_zero_arg_tool_call_without_arguments_parses_as_empty_object() {
        // Anthropic 对无参数工具可以完全不发 input_json_delta。
        let provider = MockProvider {
            events: vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "list_files".into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        };
        let stream = provider.call_stream(empty_request()).await.unwrap();
        let (content, _end, _usage) = accumulate_stream(stream, |_| {}, None).await.unwrap();
        assert!(
            content.iter().any(
                |b| matches!(b, ContentBlock::ToolUse { input, .. } if input == &serde_json::json!({}))
            ),
            "empty arguments must become an empty object, got: {content:?}"
        );
    }

    #[tokio::test]
    async fn call_accumulates_text_only() {
        let provider = MockProvider {
            events: vec![
                text_event("Hello"),
                text_event(" world"),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        };
        let resp = provider
            .call(ProviderRequest {
                model: "claude-sonnet-4-5".to_string(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();
        assert_eq!(resp.stop_reason, StopReason::EndTurn);
        assert_eq!(resp.content, vec![ContentBlock::Text("Hello world".into())]);
    }

    #[tokio::test]
    async fn call_accumulates_text_and_tool_use() {
        let provider = MockProvider {
            events: vec![
                text_event("I'll read the file"),
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "read".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"path":"#.to_string(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#""main.rs"}"#.to_string(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        };
        let resp = provider
            .call(ProviderRequest {
                model: "claude-sonnet-4-5".to_string(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();
        assert_eq!(resp.content.len(), 2);
        match &resp.content[0] {
            ContentBlock::Text(s) => assert_eq!(s, "I'll read the file"),
            _ => panic!("expected Text"),
        }
        match &resp.content[1] {
            ContentBlock::ToolUse { id, name, input } => {
                assert_eq!(id, "t1");
                assert_eq!(name, "read");
                assert_eq!(input, &serde_json::json!({"path": "main.rs"}));
            }
            _ => panic!("expected ToolUse"),
        }
    }

    #[tokio::test]
    async fn call_handles_stop_reason() {
        let provider = MockProvider {
            events: vec![
                text_event("truncated"),
                ProviderEvent::Stop {
                    reason: StopReason::MaxTokens,
                },
            ],
        };
        let resp = provider
            .call(ProviderRequest {
                model: "claude-sonnet-4-5".to_string(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();
        assert_eq!(resp.stop_reason, StopReason::MaxTokens);
    }

    /// `complete` is the non-streaming convenience wrapper: it builds a
    /// text-only request and concatenates every textual block of the response.
    /// Moved here from the deleted `llm_prefix.rs`, which was its only caller-side
    /// test; the method itself is still used by `schedule_intent.rs`.
    #[tokio::test]
    async fn complete_collects_text_and_propagates_a_stream_failure() {
        let provider = MockProvider {
            events: vec![
                text_event("hello"),
                text_event(" world"),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        };
        let result = provider.complete("model", "prompt").await.unwrap();
        assert_eq!(result, "hello world");

        let failing = MockProvider {
            events: vec![ProviderEvent::StreamError(ProviderError::Auth(
                "bad key".into(),
            ))],
        };
        let result = failing.complete("model", "prompt").await;
        assert!(
            result.is_err(),
            "a failed stream must not look like success"
        );
    }

    /// A stream that closes without a terminal `Stop` is an *incomplete*
    /// response, not a benign one: it is reported as a typed `Connection`
    /// failure so the agent's retry loop can act on it. Committing half an
    /// answer (possibly a dangling tool call) would corrupt the next request.
    #[tokio::test]
    async fn accumulate_stream_eof_without_stop_is_a_connection_failure() {
        let stream = futures::stream::iter(vec![text_event("partial")]).boxed();

        let (content, end, _) = accumulate_stream(stream, |_| {}, None).await.unwrap();

        // The partial is still returned so a caller may choose to show it...
        assert_eq!(content, vec![ContentBlock::Text("partial".into())]);
        // ...but the end is a failure, not `Other`.
        match end {
            StreamEnd::Failed(ProviderError::Connection(message)) => {
                assert!(
                    message.contains("stop"),
                    "the diagnostic must name the missing stop, got: {message}"
                );
            }
            other => panic!("a no-Stop EOF must be a Connection failure, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn accumulate_stream_idle_stall_reports_stalled() {
        // One delta, then the stream never yields again.
        let stream = futures::stream::iter(vec![text_event("partial")])
            .chain(futures::stream::pending())
            .boxed();

        let (content, end, _) =
            accumulate_stream(stream, |_| {}, Some(std::time::Duration::from_millis(50)))
                .await
                .unwrap();

        // Partial content is still returned so the caller can decide its fate.
        assert_eq!(content, vec![ContentBlock::Text("partial".into())]);
        assert_eq!(end, StreamEnd::Stopped(StopReason::Stalled));
    }

    #[tokio::test]
    async fn accumulate_stream_surfaces_transport_failure_with_partial() {
        let stream = futures::stream::iter(vec![
            text_event("partial"),
            ProviderEvent::StreamError(ProviderError::Network("stream error: timed out".into())),
        ])
        .boxed();

        let (content, end, _) = accumulate_stream(stream, |_| {}, None).await.unwrap();

        // Partial text is preserved so consumers can keep showing it.
        assert_eq!(content, vec![ContentBlock::Text("partial".into())]);
        assert!(matches!(
            end,
            StreamEnd::Failed(ProviderError::Network(msg)) if msg.contains("timed out")
        ));
    }

    #[tokio::test]
    async fn call_stream_yields_events() {
        let provider = MockProvider {
            events: vec![
                text_event("a"),
                text_event("b"),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        };
        let mut stream = provider
            .call_stream(ProviderRequest {
                model: "claude-sonnet-4-5".to_string(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();
        let mut collected = Vec::new();
        while let Some(e) = stream.next().await {
            collected.push(e);
        }
        assert_eq!(collected.len(), 3);
    }

    #[test]
    fn gen_params_and_usage_defaults_and_event_constructors() {
        // GenParams defaults.
        let p = GenParams::default();
        assert!(p.temperature.is_none());
        assert!(p.max_tokens.is_none());
        assert_eq!(p.reasoning_effort, None, "no reasoning effort by default");

        // Event constructors.
        let a = ProviderEvent::ReasoningDelta {
            text: "thinking".into(),
            kind: ReasoningKind::Content,
        };
        let b = ProviderEvent::ReasoningDelta {
            text: "summary".into(),
            kind: ReasoningKind::Summary,
        };
        let c = ProviderEvent::Notice {
            level: NoticeLevel::Info,
            text: "fell back to chat".into(),
        };
        assert_ne!(a, b);
        assert!(matches!(c, ProviderEvent::Notice { .. }));

        // TokenUsage carries the reasoning and cache fields.
        let reasoning = TokenUsage {
            input_tokens: 1,
            output_tokens: 2,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
            reasoning_tokens: Some(7),
            input_tokens_exclude_cache: false,
        };
        assert_eq!(reasoning.reasoning_tokens, Some(7));

        let cached = TokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            cache_creation_input_tokens: Some(20),
            cache_read_input_tokens: Some(10),
            reasoning_tokens: None,
            input_tokens_exclude_cache: false,
        };
        assert_eq!(cached.cache_creation_input_tokens, Some(20));
        assert_eq!(cached.cache_read_input_tokens, Some(10));
        assert_eq!(cached.input_tokens + cached.output_tokens, 150);

        // TokenUsage::default has no cache and zeros counters.
        let u = TokenUsage::default();
        assert_eq!(u.input_tokens, 0);
        assert_eq!(u.output_tokens, 0);
        assert_eq!(u.cache_creation_input_tokens, None);
        assert_eq!(u.cache_read_input_tokens, None);

        // Usage event variant is constructible.
        let usage = TokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            cache_creation_input_tokens: Some(10),
            cache_read_input_tokens: None,
            reasoning_tokens: None,
            input_tokens_exclude_cache: false,
        };
        let e = ProviderEvent::Usage(usage.clone());
        assert!(matches!(e, ProviderEvent::Usage(_)));
    }

    #[tokio::test]
    async fn accumulate_stream_forwards_usage_via_callback() {
        let events = vec![
            text_event("hi"),
            ProviderEvent::Usage(TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            }),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ];
        let provider = MockProvider { events };
        let stream = provider
            .call_stream(ProviderRequest {
                model: "test".into(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();

        let mut received_text = Vec::new();
        let mut received_usage = Vec::new();
        let (content, end, usage) = accumulate_stream(
            stream,
            |ev| match ev {
                ProviderEvent::TextDelta(s) => received_text.push(s),
                ProviderEvent::Usage(u) => received_usage.push(u),
                _ => {}
            },
            None,
        )
        .await
        .unwrap();

        assert_eq!(content, vec![ContentBlock::Text("hi".into())]);
        assert_eq!(end, StreamEnd::Stopped(StopReason::EndTurn));
        assert_eq!(received_text, vec!["hi".to_string()]);
        assert_eq!(received_usage.len(), 1);
        assert_eq!(received_usage[0].input_tokens, 10);
        assert_eq!(
            usage,
            Some(TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            })
        );
    }

    #[tokio::test]
    async fn accumulate_stream_forwards_tool_use_delta_via_callback() {
        let events = vec![
            ProviderEvent::ToolUseStart {
                id: "t1".into(),
                name: "search".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t1".into(),
                partial_json: "{\"q\":".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t1".into(),
                partial_json: "\"weather\"}".into(),
            },
            ProviderEvent::ToolUseEnd { id: "t1".into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ];
        let provider = MockProvider { events };
        let stream = provider
            .call_stream(ProviderRequest {
                model: "test".into(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();

        let mut received_deltas = Vec::new();
        let (content, _stop, _usage) = accumulate_stream(
            stream,
            |ev| {
                if let ProviderEvent::ToolUseDelta { partial_json, .. } = ev {
                    received_deltas.push(partial_json);
                }
            },
            None,
        )
        .await
        .unwrap();

        assert_eq!(
            received_deltas,
            vec!["{\"q\":".to_string(), "\"weather\"}".to_string()]
        );
        assert_eq!(content.len(), 1);
        match &content[0] {
            ContentBlock::ToolUse { name, input, .. } => {
                assert_eq!(name, "search");
                assert_eq!(input, &serde_json::json!({"q": "weather"}));
            }
            _ => panic!("expected ToolUse"),
        }
    }

    #[tokio::test]
    async fn accumulate_stream_multiple_tool_uses_in_order() {
        let events = vec![
            ProviderEvent::ToolUseStart {
                id: "t1".into(),
                name: "read".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t1".into(),
                partial_json: r#"{"p":"a"}"#.into(),
            },
            ProviderEvent::ToolUseEnd { id: "t1".into() },
            ProviderEvent::ToolUseStart {
                id: "t2".into(),
                name: "write".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t2".into(),
                partial_json: r#"{"p":"b"}"#.into(),
            },
            ProviderEvent::ToolUseEnd { id: "t2".into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ];
        let provider = MockProvider { events };
        let stream = provider
            .call_stream(ProviderRequest {
                model: "test".into(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();
        let (content, _, _) = accumulate_stream(stream, |_| {}, None).await.unwrap();
        assert_eq!(content.len(), 2);
        match &content[0] {
            ContentBlock::ToolUse { id, name, .. } => {
                assert_eq!(id, "t1");
                assert_eq!(name, "read");
            }
            _ => panic!("expected ToolUse t1"),
        }
        match &content[1] {
            ContentBlock::ToolUse { id, name, .. } => {
                assert_eq!(id, "t2");
                assert_eq!(name, "write");
            }
            _ => panic!("expected ToolUse t2"),
        }
    }

    #[tokio::test]
    async fn accumulate_stream_malformed_json_returns_error() {
        let events = vec![
            ProviderEvent::ToolUseStart {
                id: "t1".into(),
                name: "read".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t1".into(),
                partial_json: "not valid json".into(),
            },
            ProviderEvent::ToolUseEnd { id: "t1".into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ];
        let provider = MockProvider { events };
        let stream = provider
            .call_stream(ProviderRequest {
                model: "test".into(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();
        let result = accumulate_stream(stream, |_| {}, None).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ProviderError::Stream(msg) => assert!(msg.contains("malformed tool use JSON")),
            other => panic!("expected Stream error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn accumulate_stream_text_after_tool_use() {
        let events = vec![
            ProviderEvent::ToolUseStart {
                id: "t1".into(),
                name: "read".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t1".into(),
                partial_json: "{}".into(),
            },
            ProviderEvent::ToolUseEnd { id: "t1".into() },
            ProviderEvent::TextDelta("after tool".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ];
        let provider = MockProvider { events };
        let stream = provider
            .call_stream(ProviderRequest {
                model: "test".into(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();
        let (content, _, _) = accumulate_stream(stream, |_| {}, None).await.unwrap();
        assert_eq!(content.len(), 2);
        assert!(matches!(content[0], ContentBlock::ToolUse { .. }));
        match &content[1] {
            ContentBlock::Text(s) => assert_eq!(s, "after tool"),
            _ => panic!("expected Text after tool"),
        }
    }

    #[tokio::test]
    async fn accumulate_stream_orphan_delta_no_panic() {
        // Delta without a preceding Start — should be silently ignored, no panic.
        let events = vec![
            ProviderEvent::ToolUseDelta {
                id: "ghost".into(),
                partial_json: "{}".into(),
            },
            ProviderEvent::ToolUseEnd { id: "ghost".into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ];
        let provider = MockProvider { events };
        let stream = provider
            .call_stream(ProviderRequest {
                model: "test".into(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();
        let (content, _, _) = accumulate_stream(stream, |_| {}, None).await.unwrap();
        assert!(content.is_empty());
    }

    #[tokio::test]
    async fn accumulate_stream_empty_without_stop_is_a_connection_failure() {
        let provider = MockProvider { events: vec![] };
        let stream = provider
            .call_stream(ProviderRequest {
                model: "test".into(),
                system: None,
                messages: vec![],
                tools: vec![],
                params: GenParams::default(),
                request_id: None,
            })
            .await
            .unwrap();
        let (content, end, usage) = accumulate_stream(stream, |_| {}, None).await.unwrap();
        assert!(content.is_empty());
        assert!(
            matches!(end, StreamEnd::Failed(ProviderError::Connection(_))),
            "an empty no-Stop stream is an incomplete response, got: {end:?}"
        );
        assert!(usage.is_none());
    }

    #[tokio::test]
    async fn accumulate_stream_stop_reason_matrix() {
        let cases = [
            (
                "stop sequence",
                StopReason::StopSequence,
                "stopped",
                StreamEnd::Stopped(StopReason::StopSequence),
            ),
            (
                "other reason",
                StopReason::Other("custom".into()),
                "content",
                StreamEnd::Stopped(StopReason::Other("custom".into())),
            ),
        ];
        for (name, reason, text, expected_end) in cases {
            let events = vec![text_event(text), ProviderEvent::Stop { reason }];
            let stream = futures::stream::iter(events).boxed();
            let (_, end, _) = accumulate_stream(stream, |_| {}, None).await.unwrap();
            assert_eq!(end, expected_end, "case `{name}`");
        }
    }

    #[test]
    fn provider_error_display_messages() {
        assert_eq!(
            ProviderError::Network("conn refused".into()).to_string(),
            "network error: conn refused"
        );
        assert_eq!(
            ProviderError::Connection("reset by peer".into()).to_string(),
            "connection error: reset by peer"
        );
        assert_eq!(
            ProviderError::Auth("bad key".into()).to_string(),
            "authentication failed: bad key"
        );
        assert_eq!(ProviderError::RateLimited.to_string(), "rate limited");
        assert_eq!(
            ProviderError::InvalidRequest("bad".into()).to_string(),
            "invalid request: bad"
        );
        assert_eq!(
            ProviderError::Server("500".into()).to_string(),
            "server error: 500"
        );
        assert_eq!(
            ProviderError::Stream("broken".into()).to_string(),
            "stream error: broken"
        );
    }

    #[test]
    fn stop_reason_eq_variants() {
        assert_eq!(StopReason::EndTurn, StopReason::EndTurn);
        assert_ne!(StopReason::EndTurn, StopReason::MaxTokens);
        assert_eq!(StopReason::Other("x".into()), StopReason::Other("x".into()));
        assert_ne!(StopReason::Other("x".into()), StopReason::Other("y".into()));
    }

    #[tokio::test]
    async fn ignores_tool_use_with_empty_name_or_id() {
        struct Case {
            name: &'static str,
            events: Vec<ProviderEvent>,
            label: &'static str,
        }
        let cases = [
            Case {
                name: "empty-name tool use is ignored and not forwarded",
                events: vec![
                    ProviderEvent::ToolUseStart {
                        id: String::new(),
                        name: String::new(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: String::new(),
                        partial_json: "{}".into(),
                    },
                    ProviderEvent::ToolUseEnd { id: String::new() },
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
                label: "empty-name",
            },
            Case {
                name: "empty-id tool use is ignored and not forwarded",
                events: vec![
                    ProviderEvent::ToolUseStart {
                        id: String::new(),
                        name: "read".into(),
                    },
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
                label: "empty-id",
            },
        ];
        for case in cases {
            let stream = futures::stream::iter(case.events).boxed();
            let mut seen: Vec<ProviderEvent> = Vec::new();
            let (content, _end, _usage) = accumulate_stream(stream, |ev| seen.push(ev), None)
                .await
                .unwrap();
            assert!(
                content
                    .iter()
                    .all(|b| !matches!(b, ContentBlock::ToolUse { .. })),
                "case `{}`: {} tool use must not enter content: {content:?}",
                case.name,
                case.label
            );
            assert!(
                !seen
                    .iter()
                    .any(|e| matches!(e, ProviderEvent::ToolUseStart { .. })),
                "case `{}`: {} tool use must not be forwarded: {seen:?}",
                case.name,
                case.label
            );
        }
    }

    #[tokio::test]
    async fn thinking_block_enters_content_and_is_forwarded() {
        use crate::message::{ContentBlock, ThinkingToken};
        let stream = futures::stream::iter(vec![
            ProviderEvent::ThinkingBlock {
                text: "summary".into(),
                token: ThinkingToken::Signature("sig".into()),
            },
            ProviderEvent::TextDelta("answer".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed();

        let mut forwarded = Vec::new();
        let (content, _end, _) = accumulate_stream(stream, |e| forwarded.push(e.clone()), None)
            .await
            .unwrap();

        assert_eq!(
            content,
            vec![
                ContentBlock::Thinking {
                    text: "summary".into(),
                    token: ThinkingToken::Signature("sig".into())
                },
                ContentBlock::Text("answer".into()),
            ],
            "the thinking block must be part of assistant content, in order"
        );
        assert!(
            forwarded.iter().any(|e| matches!(
                e,
                ProviderEvent::ThinkingBlock { text, .. } if text == "summary"
            )),
            "the thinking block must also be forwarded to on_event"
        );
    }

    #[tokio::test]
    async fn thinking_block_after_text_delta_preserves_wire_order() {
        use crate::message::{ContentBlock, ThinkingToken};
        // Interleaved stream: text arrives, then a block-level thinking block,
        // then more text. Because `TextDelta` buffers into `current_text`, the
        // `ThinkingBlock` arm must drain that buffer before pushing, otherwise
        // the thinking block jumps ahead of the text that preceded it on the wire.
        let stream = futures::stream::iter(vec![
            ProviderEvent::TextDelta("a".into()),
            ProviderEvent::ThinkingBlock {
                text: "t".into(),
                token: ThinkingToken::Signature("sig".into()),
            },
            ProviderEvent::TextDelta("b".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed();

        let (content, _end, _) = accumulate_stream(stream, |_| {}, None).await.unwrap();

        assert_eq!(
            content,
            vec![
                ContentBlock::Text("a".into()),
                ContentBlock::Thinking {
                    text: "t".into(),
                    token: ThinkingToken::Signature("sig".into())
                },
                ContentBlock::Text("b".into()),
            ],
            "wire order must be preserved: text buffered before the thinking block \
             must be flushed first, not coalesced after it"
        );
    }

    #[tokio::test]
    async fn accumulate_stream_with_guard_trips_and_records_channel_counts() {
        use crate::stream_guard::{
            StreamChannelCounts, StreamGuard, StreamGuardTrip, StreamResilienceConfig,
        };

        let mut config = StreamResilienceConfig::ces_demo_default();
        config.max_events_per_turn = 3;
        let mut guard = StreamGuard::new(&config);

        let stream = futures::stream::iter(vec![
            ProviderEvent::ToolUseStart {
                id: "t1".into(),
                name: "write".into(),
            },
            ProviderEvent::ReasoningDelta {
                text: "abcd".into(),
                kind: ReasoningKind::Content,
            },
            text_event("hello"),
            text_event(" world"),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed();
        let mut forwarded = Vec::new();
        let outcome = accumulate_stream_with_guard(
            stream,
            |event| forwarded.push(event),
            None,
            |_| true,
            Some(&mut guard),
        )
        .await
        .unwrap();

        assert_eq!(
            outcome.end,
            StreamEnd::GuardTripped(StreamGuardTrip::MaxEventsExceeded {
                events: 4,
                limit: 3,
            })
        );
        assert_eq!(
            outcome.counts,
            StreamChannelCounts {
                total_events: 4,
                reasoning_events: 1,
                text_events: 2,
                tool_delta_events: 0,
                other_events: 1,
                reasoning_bytes: 4,
                text_bytes: 11,
                tool_delta_bytes: 0,
            },
            "the trip event is counted before the guard aborts the stream"
        );
        assert_eq!(outcome.content, vec![ContentBlock::Text("hello".into())]);
        assert_eq!(outcome.usage, None);
        assert_eq!(
            forwarded.len(),
            3,
            "the tripping event must not be forwarded to the caller"
        );
    }

    #[tokio::test]
    async fn accumulate_stream_with_guard_records_counts_without_a_guard() {
        use crate::stream_guard::StreamChannelCounts;

        let stream = futures::stream::iter(vec![
            text_event("hello"),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ])
        .boxed();
        let outcome = accumulate_stream_with_guard(stream, |_| {}, None, |_| true, None)
            .await
            .unwrap();

        assert_eq!(outcome.end, StreamEnd::Stopped(StopReason::EndTurn));
        assert_eq!(
            outcome.counts,
            StreamChannelCounts {
                total_events: 2,
                text_events: 1,
                other_events: 1,
                text_bytes: 5,
                ..StreamChannelCounts::default()
            }
        );
    }

    #[tokio::test]
    async fn accumulate_stream_forwards_valid_tool_use_start_via_callback() {
        let events = vec![
            ProviderEvent::ToolUseStart {
                id: "t1".into(),
                name: "write".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t1".into(),
                partial_json: r#"{"path":"a.txt"}"#.into(),
            },
            ProviderEvent::ToolUseEnd { id: "t1".into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ];
        let mut seen = Vec::new();
        let (content, _, _) = accumulate_stream(
            futures::stream::iter(events).boxed(),
            |ev| seen.push(ev),
            None,
        )
        .await
        .unwrap();
        assert_eq!(content.len(), 1);
        assert!(seen.iter().any(|e| matches!(
            e,
            ProviderEvent::ToolUseStart { id, name } if id == "t1" && name == "write"
        )));
    }
}
