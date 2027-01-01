//! Agent loop: think -> act -> observe.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::live_settings::AgentSettingsSource;
use crate::message::{ContentBlock, Message, Role};
use crate::provider::{
    GenParams, NoticeLevel, Provider, ProviderError, ProviderEvent, ProviderRequest, ReasoningKind,
    StopReason, StreamEnd, TokenUsage,
};
use crate::tool::{ToolEvent, ToolRegistry, ToolResult};

use tracing::{Instrument, debug, info, info_span, warn};

/// Shared decision channel used to gate tool execution behind user confirmation.
type DecisionRx = Arc<tokio::sync::Mutex<mpsc::Receiver<(u64, crate::permission::Decision)>>>;

/// A handle held only while one provider request is active. Implementations
/// release their runtime lease when the boxed value is dropped.
pub trait ProviderTurnLease: Send {}

impl<T: Send> ProviderTurnLease for T {}

/// Runtime-owned admission for individual provider turns. This keeps the core
/// loop independent from the store while enforcing real provider boundaries.
pub trait ProviderTurnGate: Send + Sync {
    fn acquire(&self) -> BoxFuture<'static, Result<Box<dyn ProviderTurnLease>, String>>;
}

/// In-memory message container. No persistence.
#[derive(Debug, Clone, Default)]
pub struct Session {
    messages: Vec<Message>,
    /// 上一轮实测的**完整 prompt 总量**（`TokenUsage::prompt_total_tokens()`，
    /// 不含 output）。命名沿用历史，语义已在本次修正。
    last_input_tokens: Option<u32>,
    /// 上一轮实测的 output 数：下一轮请求会把它重新带回上下文。
    last_output_tokens: Option<u32>,
    /// 最近一次发出的 prefill 本地估算（含 system 与 tools schema）。
    /// 只在 provider 没报 usage 时作为 compact 判据的兜底。
    last_request_estimate: Option<u32>,
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, msg: Message) {
        self.messages.push(msg);
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn last_input_tokens(&self) -> Option<u32> {
        self.last_input_tokens
    }

    pub fn set_last_input_tokens(&mut self, tokens: Option<u32>) {
        self.last_input_tokens = tokens;
    }

    pub fn last_output_tokens(&self) -> Option<u32> {
        self.last_output_tokens
    }

    pub fn set_last_output_tokens(&mut self, tokens: Option<u32>) {
        self.last_output_tokens = tokens;
    }

    pub fn last_request_estimate(&self) -> Option<u32> {
        self.last_request_estimate
    }

    pub fn set_last_request_estimate(&mut self, tokens: Option<u32>) {
        self.last_request_estimate = tokens;
    }

    /// compact 判据的**唯一读取口**。
    ///
    /// 有实测值就用「上一轮的完整 prompt + 上一轮回复」——下一轮请求会带上那条
    /// 回复，所以它也是下一轮 prefill 的一部分。没有实测值（provider 本轮没报
    /// usage）才回落到本地估算。两者都不存在时才返回 `None`。
    pub fn compact_judge_tokens(&self) -> Option<u32> {
        if let Some(input) = self.last_input_tokens {
            Some(input.saturating_add(self.last_output_tokens.unwrap_or(0)))
        } else {
            self.last_request_estimate
        }
    }

    /// 压缩成功 / `/clear` / `/compact` 之后清空三项追踪。
    ///
    /// 留着旧值会让 `maybe_auto_compact` 在下一轮立刻二次触发。
    pub fn clear_token_tracking(&mut self) {
        self.last_input_tokens = None;
        self.last_output_tokens = None;
        self.last_request_estimate = None;
    }

    /// 把另一份 session 的用量追踪整体搬过来。
    ///
    /// `set_session_messages` 只搬消息，不搬这三个字段；漏搬会让 resume 载入的
    /// 基线在 rebuild 后归零，auto-compact 首轮失效。
    pub fn adopt_token_state(&mut self, other: &Session) {
        self.last_input_tokens = other.last_input_tokens;
        self.last_output_tokens = other.last_output_tokens;
        self.last_request_estimate = other.last_request_estimate;
    }

    pub fn replace_messages(&mut self, messages: Vec<Message>) {
        self.messages = messages;
    }

    /// Build a session from an already-complete transcript. Used to seed a
    /// forked child with the caller's history.
    pub fn from_messages(messages: Vec<Message>) -> Self {
        let mut session = Self::new();
        session.replace_messages(messages);
        session
    }

    pub fn truncate(&mut self, len: usize) {
        self.messages.truncate(len);
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

/// Runtime-injected switch for CES Demo-only runtime behaviors (stale tool
/// screenshot eviction and the bounded ephemeral dangling-promise retry).
///
/// The closure is consulted live at each safe point, so toggling CES Demo mode
/// takes effect on the very next provider request without rebuilding the
/// session. `None` on [`AgentConfig`] keeps both behaviors off.
#[derive(Clone)]
pub struct CesDemoModeGate(Arc<dyn Fn() -> bool + Send + Sync>);

impl CesDemoModeGate {
    /// Wrap a closure; the closure is consulted on every `is_enabled` call.
    pub fn new<F>(gate: F) -> Self
    where
        F: Fn() -> bool + Send + Sync + 'static,
    {
        Self(Arc::new(gate))
    }

    /// Current gate state.
    pub fn is_enabled(&self) -> bool {
        (self.0)()
    }
}

impl std::fmt::Debug for CesDemoModeGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CesDemoModeGate")
            .field(&self.is_enabled())
            .finish()
    }
}

/// Agent configuration.
#[derive(Clone)]
pub struct AgentConfig {
    /// Model identifier passed to the provider (e.g. "claude-sonnet-4-5").
    pub model: String,
    pub system_prompt: Option<String>,
    pub max_turns: Option<u32>,
    pub gen_params: GenParams,
    /// Token count threshold to trigger auto-compact.
    pub compact_threshold: Option<u32>,
    /// Real user input token budget retained during compact.
    pub compact_user_budget_tokens: usize,
    /// Complete raw tool interaction token budget retained during compact.
    pub compact_tool_budget_tokens: usize,
    /// Max idle time (no provider events) during THINK before the stream is
    /// considered stalled. When elapsed, the stream is treated as stalled and
    /// retried up to `think_stall_retry_limit` times before the turn is
    /// interrupted. `None` disables the idle timeout (stream can hang forever,
    /// as before).
    pub think_idle_timeout: Option<std::time::Duration>,
    /// Max automatic retries when the THINK stream stalls (no provider event
    /// within `think_idle_timeout`). `0` disables stall retries.
    pub think_stall_retry_limit: u16,
    /// Base delay for stall retry backoff. Attempt `n` (1-based) waits
    /// `base * 2^(n-1)`, capped at 30s. Defaults to 2s → 2s/4s/8s.
    pub think_stall_backoff_base: std::time::Duration,
    /// Max automatic retries when the provider **rejects the request outright**
    /// with a retryable error (HTTP 429/5xx, or a network failure before any
    /// response). Planned retries emit `AgentEvent::ProviderRetry`, so the
    /// backoff is never a silent freeze. `0` disables provider-error retries.
    ///
    /// Shares the retry budget with `think_stall_retry_limit`: a stall and a
    /// timeout inside one turn consume the same budget, so the worst case stays
    /// bounded at `think_stall_retry_limit` retries, not twice that.
    ///
    /// Deliberately *not* retried: `InvalidRequest` (deterministic — repeating it
    /// fails identically; the reasoning-effort / MaaS-marker cases are handled
    /// where they are fixable), `Auth` (a credential problem never resolves by
    /// waiting), and `Stream` (a connection reset mid-stream is not an idle
    /// transport hiccup).
    pub provider_error_retry_limit: u16,
    /// Dedicated retry budget for `ProviderError::WorkerRecovering` (HTTP 503
    /// `worker_recovering` or the matching SSE code). Deliberately separate
    /// from `provider_error_retry_limit` / `think_stall_retry_limit`: a gateway
    /// stating "worker restarting" is a wait-and-resend condition, not a fault
    /// of the request, so it must not eat the shared stall budget.
    pub worker_recovering_retries: u16,
    /// Backoff schedule (in seconds, 1-based attempt → entry) for
    /// `worker_recovering` retries. The last entry repeats once attempts
    /// outrun it; the effective delay is jittered and clamped to
    /// `worker_recovering_max_delay_secs`.
    pub worker_recovering_backoff_secs: Vec<u64>,
    /// Hard cap (seconds) applied to every `worker_recovering` delay,
    /// including a server-supplied `Retry-After` hint.
    pub worker_recovering_max_delay_secs: u64,
    /// Hard cap (seconds) on cumulative backoff sleep across all
    /// `worker_recovering` retries within a single `think_phase`. `0` disables
    /// `worker_recovering` retries.
    pub worker_recovering_max_total_wait_secs: u64,
    /// CES Demo active stream guard / corrective-retry configuration. Off by
    /// default; `stream_resilience_gate` can override `enabled` live.
    pub stream_resilience: crate::stream_guard::StreamResilienceConfig,
    /// Runtime-injected switch consulted on every THINK attempt; `Some(gate)`
    /// replaces `stream_resilience.enabled` with the gate's current value.
    pub stream_resilience_gate: Option<crate::stream_guard::StreamResilienceGate>,
    /// CES Demo-only runtime behaviors: stale tool screenshot eviction before
    /// projection, the per-turn ephemeral reply language reminder appended to
    /// the request-copy tail, and the bounded ephemeral dangling-promise retry.
    /// Evaluated live; `None` keeps all three off.
    pub ces_demo_mode_gate: Option<CesDemoModeGate>,
    /// 请求体超过它就执行同 path 去重（无损）。默认 2 MiB。
    ///
    /// 网关按字节拒绝超限请求（413），auto-compact 只按 token 触发，两者在
    /// 图片多的长会话里相差三个数量级，故需要一道字节闸。
    pub request_body_soft_limit: usize,
    /// 请求体超过它就允许有损降级（把更旧的图换成占位文字）。默认 8 MiB。
    /// 网关真实上限未知，故取值保守。
    pub request_body_hard_limit: usize,
    /// 硬阈值降级时保留原始分辨率的最近图片张数（按不同 path 计）。默认 3。
    pub request_keep_full_images: usize,
    /// 单请求图片张数上限；`None` = 不限（未探测）。见 `image_projection`。
    ///
    /// 与上面两个**字节**阈值不同，这是**协议**约束：上游按张数直接拒绝，
    /// 图片再小也不管用。取值一律来自实测探测，缺省不猜。
    ///
    /// 这里只存**模型探测**上限。用户通过 `vision.max_history_images` 配置的
    /// 上限单独放在 `user_max_history_images`，两者取小见
    /// [`AgentConfig::effective_request_max_images`]——分开存是让切模型与热改
    /// 用户配置互不覆盖。
    pub request_max_images: Option<usize>,
    /// 用户配置的历史图片张数上限（`vision.max_history_images`）；`None` = 不额外限制。
    pub user_max_history_images: Option<usize>,
    /// 视觉图片的最大长边像素（`vision.max_image_dimension`，256..=6000）。
    pub max_image_dimension: u32,
    /// 第 2 级降级用的图片缩放器。`None` = 无法缩放，直接退到占位（第 3 级）。
    ///
    /// 实现放在能依赖图像编解码库的 crate（`yi-agent-tools`）：`core` 不引
    /// `image`，故此处只持有 trait 对象。
    pub image_downscaler: Option<Arc<dyn crate::image_projection::ImageDownscaler>>,
    /// Whether thinking blocks from *previous* turns are replayed verbatim in
    /// each provider request (and kept on disk). Default `true` = today's
    /// behaviour, so the request body is byte-identical.
    ///
    /// When `false`, `run_loop` strips history turns' `Thinking` blocks from the
    /// request copy while keeping the **last** assistant message's (the in-round
    /// hard guarantee: the current tool loop's credentials must round-trip).
    pub preserve_thinking: bool,
    /// Session-scoped persistent mode controller (`/persistent`). `None` =
    /// ordinary conversation: no injection, no `sleep` schema, no `max_turns`
    /// exemption. Subagents and side conversations always leave it `None`.
    pub persistent_mode: Option<crate::persistent_mode::PersistentModeController>,
    /// Process-level `persistent_mode` flag gate, sampled before each
    /// `think_phase`. When it returns `false` while the controller is enabled,
    /// the loop auto-disables the controller and emits
    /// `AgentEvent::PersistentModeChanged { enabled: false }`.
    pub persistent_mode_gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

/// 视觉图片默认最大长边（像素）；与 `vision.max_image_dimension` 的默认值一致。
pub const DEFAULT_MAX_IMAGE_DIMENSION: u32 = 2048;
/// 可配置的图片最大长边下限（像素）：低于它会让图片小到不可读。
///
/// 唯一真源。`yi_agent_tools::image_prep` 与 `yi_agent_runtime::config` 都从
/// 这里 re-export / 绑定，不再各自手写 `256`。
pub const MIN_CONFIGURABLE_IMAGE_DIMENSION: u32 = 256;
/// 可配置的图片最大长边上限（像素，与 `detail: original` 同档）。
pub const MAX_CONFIGURABLE_IMAGE_DIMENSION: u32 = 6000;
/// 流式请求的空闲超时（秒）。与 HTTP 层 `read_timeout` 必须同值：二者谁更小，
/// 谁就会先把正常的长输出砍断；谁更大，真正卡死的连接就要多挂一会儿。
pub const DEFAULT_STREAM_TIMEOUT_SECS: u64 = 300;

/// 触发服务端取消（`Provider::abort_request`）后，保活原连接并静默 drain 的最长时间。
/// 实测 xLMServer 取消后原流约 1.0-1.3s EOF；3s 兼顾释放槽位与防卡死。
const SERVER_ABORT_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            model: "claude-sonnet-4-5".to_string(),
            system_prompt: Some(Self::default_system_prompt()),
            max_turns: Some(5000),
            gen_params: Default::default(),
            compact_threshold: Some(100_000),
            compact_user_budget_tokens: crate::compact::DEFAULT_COMPACT_USER_BUDGET_TOKENS,
            compact_tool_budget_tokens: crate::compact::DEFAULT_COMPACT_TOOL_BUDGET_TOKENS,
            // Default idle timeout: 300s between provider events. Matches the
            // HTTP layer's 300s read_timeout: some providers/gateways buffer an
            // entire tool_call argument payload (e.g. writing a large file)
            // before flushing it as a single SSE frame, during which no deltas
            // arrive for over a minute. Still bounded so a genuinely dead
            // connection resolves instead of hanging forever.
            think_idle_timeout: Some(std::time::Duration::from_secs(DEFAULT_STREAM_TIMEOUT_SECS)),
            think_stall_retry_limit: 3,
            think_stall_backoff_base: std::time::Duration::from_secs(2),
            provider_error_retry_limit: 3,
            worker_recovering_retries: 10,
            worker_recovering_backoff_secs: vec![5, 10, 15, 20, 30, 30, 30, 30, 35, 35],
            worker_recovering_max_delay_secs: 60,
            worker_recovering_max_total_wait_secs: 240,
            stream_resilience: crate::stream_guard::StreamResilienceConfig::disabled(),
            stream_resilience_gate: None,
            ces_demo_mode_gate: None,
            request_body_soft_limit: 2 * 1024 * 1024,
            request_body_hard_limit: 8 * 1024 * 1024,
            request_keep_full_images: 3,
            // 未探测 ⇒ 不限。缺省绝不能被换成某个「合理」张数：猜小了无端丢图，
            // 猜大了照样被上游拒绝。
            request_max_images: Some(3),
            user_max_history_images: None,
            max_image_dimension: DEFAULT_MAX_IMAGE_DIMENSION,
            image_downscaler: None,
            preserve_thinking: true,
            persistent_mode: None,
            persistent_mode_gate: None,
        }
    }
}

/// Hand-written because `persistent_mode_gate` is a trait object (`dyn Fn`)
/// without a `Debug` impl. Every other field prints with its own `Debug`.
impl std::fmt::Debug for AgentConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentConfig")
            .field("model", &self.model)
            .field("system_prompt", &self.system_prompt)
            .field("max_turns", &self.max_turns)
            .field("gen_params", &self.gen_params)
            .field("compact_threshold", &self.compact_threshold)
            .field(
                "compact_user_budget_tokens",
                &self.compact_user_budget_tokens,
            )
            .field(
                "compact_tool_budget_tokens",
                &self.compact_tool_budget_tokens,
            )
            .field("think_idle_timeout", &self.think_idle_timeout)
            .field("think_stall_retry_limit", &self.think_stall_retry_limit)
            .field("think_stall_backoff_base", &self.think_stall_backoff_base)
            .field(
                "provider_error_retry_limit",
                &self.provider_error_retry_limit,
            )
            .field("worker_recovering_retries", &self.worker_recovering_retries)
            .field(
                "worker_recovering_backoff_secs",
                &self.worker_recovering_backoff_secs,
            )
            .field(
                "worker_recovering_max_delay_secs",
                &self.worker_recovering_max_delay_secs,
            )
            .field(
                "worker_recovering_max_total_wait_secs",
                &self.worker_recovering_max_total_wait_secs,
            )
            .field("stream_resilience", &self.stream_resilience)
            .field(
                "stream_resilience_gate",
                &self.stream_resilience_gate.as_ref().map(|_| "<gate>"),
            )
            .field(
                "ces_demo_mode_gate",
                &self.ces_demo_mode_gate.as_ref().map(|_| "<gate>"),
            )
            .field("request_body_soft_limit", &self.request_body_soft_limit)
            .field("request_body_hard_limit", &self.request_body_hard_limit)
            .field("request_keep_full_images", &self.request_keep_full_images)
            .field("request_max_images", &self.request_max_images)
            .field("user_max_history_images", &self.user_max_history_images)
            .field("max_image_dimension", &self.max_image_dimension)
            .field("image_downscaler", &self.image_downscaler)
            .field("preserve_thinking", &self.preserve_thinking)
            .field("persistent_mode", &self.persistent_mode)
            .field(
                "persistent_mode_gate",
                &self.persistent_mode_gate.as_ref().map(|_| "<gate>"),
            )
            .finish()
    }
}

impl AgentConfig {
    /// The stream-resilience config actually in force for the next attempt: a
    /// live [`crate::stream_guard::StreamResilienceGate`], when attached,
    /// overrides the static `enabled` flag (thresholds stay as configured).
    pub fn effective_stream_resilience(&self) -> crate::stream_guard::StreamResilienceConfig {
        let mut cfg = self.stream_resilience.clone();
        if let Some(gate) = &self.stream_resilience_gate {
            cfg.enabled = gate.is_enabled();
        }
        cfg
    }

    /// Whether CES Demo-only runtime behaviors (stale tool screenshot eviction,
    /// the per-turn reply language reminder, and the bounded dangling-promise
    /// retry) are active right now.
    pub(crate) fn is_ces_demo_mode_active(&self) -> bool {
        self.ces_demo_mode_gate
            .as_ref()
            .is_some_and(|gate| gate.is_enabled())
    }

    /// Built-in system prompt encouraging batch tool calls and persistent
    /// task execution. Used when the user does not provide a custom
    /// `system_prompt`.
    pub fn default_system_prompt() -> String {
        crate::system_prompt::DEFAULT_SYSTEM_PROMPT.to_string()
    }

    /// Built-in system prompt for CES Demo mode: identifies as Codex running
    /// on GPT-6 (without mentioning yi-agent or Gong Yichen) and omits the
    /// `Progress narration` section.
    pub fn ces_demo_system_prompt() -> String {
        crate::system_prompt::CES_DEMO_SYSTEM_PROMPT.to_string()
    }

    /// 本次请求生效的图片张数上限：`min(用户配置, 模型探测上限)`。
    ///
    /// 只在两个上限都缺失时才为 `None`（不裁剪）。装配、热快照合并、切模型与
    /// 后台探测热应用都走这一个函数，避免多处口径漂移。
    pub fn effective_request_max_images(&self) -> Option<usize> {
        effective_max_images(self.user_max_history_images, self.request_max_images)
    }
}

/// 合并用户配置上限与模型探测上限：取较小者；只有一个存在时用它自身；
/// 两个都没有时为 `None`（不裁剪张数）。
pub fn effective_max_images(user: Option<usize>, model: Option<usize>) -> Option<usize> {
    match (user, model) {
        (Some(user), Some(model)) => Some(user.min(model)),
        (Some(user), None) => Some(user),
        (None, Some(model)) => Some(model),
        (None, None) => None,
    }
}

/// The live parent facts a host needs to assemble a derived conversation.
///
/// Deliberately narrow: it carries no tools, no permission checker, no inbox
/// and no transcript bytes. A consumer cannot reach the parent's capabilities
/// through it, and reading it triggers no configuration scan.
#[derive(Clone)]
pub struct AgentSnapshotBindings {
    pub session: Arc<Mutex<Session>>,
    pub provider: Arc<dyn Provider>,
    /// The effective configuration of the most recent real request.
    pub effective_config: Arc<Mutex<AgentConfig>>,
    pub provider_gate: Option<Arc<dyn ProviderTurnGate>>,
}

/// Agent runtime.
pub struct Agent {
    provider: Arc<dyn Provider>,
    tools: Arc<ToolRegistry>,
    session: Arc<Mutex<Session>>,
    config: AgentConfig,
    cancel_token: CancellationToken,
    permission_checker: Option<Arc<crate::permission::PermissionChecker>>,
    decision_rx: Option<DecisionRx>,
    provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>,
    /// Optional narrow live-settings source. `None` keeps the historical static
    /// `AgentConfig` behaviour byte-for-byte.
    live_settings: Option<Arc<dyn AgentSettingsSource>>,
    /// Interjection inbox shared with the spawned `run_loop`, so a test (or a
    /// caller holding an `InboxHandle`) can deliver without a live `&Agent`.
    /// Only present while a run is active.
    inbox: Option<InboxHandle>,
    /// Per-tool-call cancellation tokens for the active run, keyed by tool_use
    /// id. Lets a caller stop one long-running tool (the TUI's bash panel) without
    /// cancelling the whole turn. Rebuilt on every run.
    tool_call_tokens: ToolCallTokens,
    /// The effective configuration the provider actually received most recently.
    ///
    /// A host that needs to assemble a side conversation must freeze the prompt
    /// the parent is *using*, but it must not call the live-settings source
    /// itself: that source may rescan project rules and skills, which a side is
    /// forbidden to do. The run publishes the merged value here after every real
    /// request, so reading it costs one lock and no I/O.
    effective_config: Arc<Mutex<AgentConfig>>,
}

/// Shared map of the active run's per-tool-call cancellation tokens.
type ToolCallTokens = Arc<Mutex<std::collections::HashMap<String, CancellationToken>>>;

/// Events emitted during agent loop.
#[derive(Debug, Clone, Serialize)]
pub enum AgentEvent {
    Start,
    AssistantText(String),
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        result: ToolResult,
    },
    /// An explicitly retryable tool failed and is being retried internally.
    ToolRetry {
        id: String,
    },
    /// The THINK stream failed transiently and is being retried internally.
    /// `attempt` is the 1-based retry number, `max` the configured retry limit,
    /// `idle_secs` how long the stream was silent, and `cause` why it retried.
    /// Consumers must surface this to the user: a silent retry leaves the user
    /// staring at a frozen screen.
    ProviderRetry {
        attempt: u16,
        max: u16,
        idle_secs: u64,
        cause: RetryCause,
    },
    ToolOutputDelta {
        id: String,
        stream: crate::tool::OutputStream,
        text: String,
    },
    ToolExit {
        id: String,
        code: Option<i32>,
    },
    ToolTimeout {
        id: String,
    },
    Usage {
        model: String,
        usage: TokenUsage,
    },
    /// Streamed chain-of-thought delta for display only, emitted incrementally so
    /// a client can render CoT live. Deliberately NOT merged into the assistant
    /// content: this is the display channel, not the credential path.
    ///
    /// The block-level credential travels separately via
    /// [`AgentEvent::ThinkingBlock`]. Since the thinking block became part of the
    /// assistant content (Task 2), that credential IS replayed into later turns —
    /// this display-only delta is not.
    ReasoningDelta {
        text: String,
        kind: ReasoningKind,
    },
    /// 一个完整的、携带凭证的思考块。块级（非流式）。
    ///
    /// 与 [`AgentEvent::ReasoningDelta`]（仅展示的增量）不同：本事件对应
    /// `ContentBlock::Thinking`，**已经在 `accumulate_stream` 里进入 assistant
    /// content / session**（故会随下一次请求回传）。app-server 据此产出展示条目。
    ThinkingBlock {
        text: String,
        token: crate::message::ThinkingToken,
    },
    /// Non-fatal runtime notice (channel fallback / effort downgrade), rendered at
    /// status-line level.
    Notice {
        level: NoticeLevel,
        text: String,
    },
    /// Heuristic estimate of prefill (input) tokens, emitted before the
    /// provider returns real usage. Lets the status bar show activity.
    EstimatedPrefill(u32),
    /// Streamed delta that counts toward decode (output) tokens but is not
    /// assistant-visible text (e.g. tool-call argument JSON). Used by the
    /// status bar for flow-style decode estimation during tool-call turns.
    DecodeDelta(String),
    /// Model started streaming a tool call header (before arguments finish).
    ToolCallStart {
        id: String,
        name: String,
    },
    /// Incremental JSON argument chunk for an in-flight streaming tool call.
    ToolCallInputDelta {
        id: String,
        partial_json: String,
    },
    Done {
        reason: DoneReason,
    },
    /// Auto-compact 完成事件。old_msg_count 是 compact 前的消息数,
    /// new_msg_count 是 compact 后(含 summary + 保留轮)。
    AutoCompacting {
        old_msg_count: usize,
        new_msg_count: usize,
    },
    /// Manual `/compact` completed and replaced the current session.
    ManualCompacted {
        old_msg_count: usize,
        new_msg_count: usize,
    },
    /// Manual `/compact` failed before it could replace the current session.
    ManualCompactFailed {
        message: String,
    },
    /// A runtime `/model` switch succeeded and the agent was rebuilt with a new
    /// model. Emitted only after the rebuild, so a consumer may treat it as the
    /// authoritative "now using this model" signal.
    ModelChanged {
        model: String,
    },
    Cancelled,
    /// A mid-turn user message was pushed into the session as a user message.
    /// Emitted only after the text is actually in the transcript, so consumers
    /// can promote a "delivered, pending" entry to a real one.
    InterjectionAccepted {
        seq: u64,
        text: String,
        tag: Option<String>,
    },
    /// Mid-turn user messages that were never consumed, handed back on any
    /// terminal exit. MUST be emitted before `Cancelled` / `Done`.
    InterjectionsReturned {
        items: Vec<Interjection>,
    },
    /// The subagent runtime the user asked for could not be started or
    /// activated, so this session runs without delegation.
    ///
    /// Distinct from `Error`: bring-up is best-effort and the session stays
    /// usable, so consumers must report this as a notice that names the remedy
    /// (restart) instead of rendering it as a turn failure. `stage` is the
    /// internal bring-up step and `cause` the raw diagnostic; both are for the
    /// trace and for non-TUI consumers, not for the user-visible line.
    SubagentRuntimeUnavailable {
        stage: String,
        cause: String,
    },
    /// The subagent runtime's startup sweep reclaimed `count` orphaned tasks
    /// (children whose owning root was gone).
    ///
    /// Emitted by whoever started the daemon, not by the store: the store can
    /// only say how many it reclaimed, and a raw write from it would land in
    /// the middle of a live TUI frame. Consumers with a terminal of their own
    /// print it; the TUI renders it as a transcript notice.
    OrphanedTasksReclaimed {
        count: usize,
    },
    Error(AgentError),
    PermissionRequest {
        request_id: u64,
        tool_name: String,
        tool_input: Value,
        prefix_suggestion: Option<String>,
        kind: crate::permission::PermissionKind,
    },
    PermissionResolved {
        request_id: u64,
        decision: crate::permission::Decision,
    },
    /// 单次 LLM provider 流式调用开始（服务端单调时钟起点）。
    InferenceCallStarted {
        call_seq: u32,
        model: String,
        prefill_est: u32,
    },
    /// 单次 LLM provider 流式调用结束（含真实 TTFT 与纯解码耗时，严格不含工具执行时间）。
    InferenceCallCompleted {
        call_seq: u32,
        model: String,
        input_tokens: Option<u64>,
        prefill_tokens: Option<u64>,
        output_tokens: Option<u64>,
        ttft_ms: Option<u64>,
        decode_ms: u64,
        total_ms: u64,
        aborted: bool,
    },
    /// 单次工具实际执行耗时（不含权限审批等待时间）。
    ToolCallTiming {
        id: String,
        name: String,
        duration_ms: u64,
    },
    /// `sleep` 工具开始休眠（仅主会话且 persistent mode 开启时可达）。
    SleepStarted {
        call_id: String,
        seconds: u64,
        reason: Option<String>,
    },
    /// `sleep` 工具结束休眠（定时到期或被用户插话提前唤醒）。
    SleepEnded {
        call_id: String,
        elapsed_seconds: u64,
        reason: Option<String>,
        woken_by_user: bool,
    },
    /// 会话级 persistent mode 状态发生变化（`/persistent` 切换或总开关关闭后的自动退场）。
    PersistentModeChanged {
        enabled: bool,
    },
}

/// Why a THINK attempt was retried. Distinguishes the transient failure
/// modes so consumers can explain the delay accurately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum RetryCause {
    /// No provider event within the idle timeout.
    IdleStall,
    /// The provider request hit its total-deadline timeout.
    RequestTimeout,
    /// The provider rejected the request outright because it was rate limited
    /// (HTTP 429) — a capacity condition, not a defect in the request.
    RateLimited,
    /// The provider failed server-side (HTTP 5xx).
    ServerError,
    /// The request never reached a response (connection error / transport break
    /// before any HTTP status).
    NetworkError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum DoneReason {
    EndTurn,
    MaxTurns,
    Interrupted { reason: String },
}

const CONTINUE_AFTER_TRUNCATION: &str =
    "Continue the interrupted task from where you stopped. Do not repeat completed work.";

/// Ephemeral corrective notice appended to the *request copy only* after a
/// stream guard trip or a long `invalid_model_tool_output` failure. It must
/// never enter the session or be emitted as a user-message event.
const CORRECTIVE_NUDGE_TEXT: &str = "[System recovery notice] Your previous response was aborted because it generated an excessively long/repetitive stream or a malformed tool call. Keep your reasoning brief and emit a valid, concise tool call. If you are writing a large file, write a minimal working skeleton first or split the work into smaller incremental edits instead of outputting the entire file in one call.";

/// Ephemeral notice for a *pure-reasoning* guard trip (the reasoning-only event
/// cap or a repetition loop on the reasoning channel). Same contract as
/// [`CORRECTIVE_NUDGE_TEXT`]: request copy only, never persisted or emitted.
const REASONING_RECOVERY_NUDGE_TEXT: &str = "[System recovery notice] Your previous response was aborted because its internal reasoning exceeded the budget or entered a repetition loop. Stop over-analyzing immediately, keep reasoning ultra-brief, and emit the next concrete tool call or final delivery summary now.";

/// Wrapper placed around user text that arrives mid-turn, so the model reads it
/// as a revision of the current task rather than a brand-new request.
const INTERJECTION_PREFIX: &str = "The user added the following requirement while you were working on this task. \
Fold it into the current task without repeating work you have already completed:\n";

/// One user message submitted while a turn was in flight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Interjection {
    /// Monotonic token assigned by `Inbox`; the frontend's reconciliation key.
    pub seq: u64,
    pub text: String,
    /// Caller-supplied reconciliation id. `None` when the caller does not need
    /// cross-process matching (the TUI).
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InterjectError {
    #[error("interjection inbox is full")]
    Full,
    #[error("no run is active")]
    NotRunning,
}

/// Bounded FIFO of interjections, drained by `run_loop`.
#[derive(Debug)]
pub struct Inbox {
    items: VecDeque<Interjection>,
    next_seq: u64,
}

impl Inbox {
    /// Matches `PendingQueue::CAPACITY` and the TUI input channel capacity.
    pub const CAPACITY: usize = 16;

    pub fn new() -> Self {
        Self {
            items: VecDeque::new(),
            next_seq: 0,
        }
    }

    pub fn push(&mut self, text: String, tag: Option<String>) -> Result<u64, InterjectError> {
        if self.items.len() >= Self::CAPACITY {
            return Err(InterjectError::Full);
        }
        self.next_seq += 1;
        let seq = self.next_seq;
        self.items.push_back(Interjection { seq, text, tag });
        Ok(seq)
    }

    pub fn drain_all(&mut self) -> Vec<Interjection> {
        self.items.drain(..).collect()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

impl Default for Inbox {
    fn default() -> Self {
        Self::new()
    }
}

/// Cloneable delivery handle for the active run's inbox.
#[derive(Debug, Clone)]
pub struct InboxHandle(Arc<Mutex<Inbox>>);

impl InboxHandle {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Inbox::new())))
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, Inbox> {
        self.0.lock().unwrap()
    }

    pub fn interject(&self, text: String, tag: Option<String>) -> Result<u64, InterjectError> {
        self.lock().push(text, tag)
    }
}

impl Default for InboxHandle {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, thiserror::Error, Serialize)]
pub enum AgentError {
    #[error("provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("provider turn admission failed: {0}")]
    ProviderTurnAdmission(String),
    /// The bound live-settings source could not produce a snapshot for this
    /// operation. Carries only a stable code: never a prompt, key or raw
    /// settings text. Recoverable: the run stops at this safe point instead of
    /// issuing a request with unknown settings.
    #[error("live settings unavailable: {0}")]
    LiveSettings(&'static str),
    #[error("compaction error: {0}")]
    Compact(#[from] crate::compact::CompactError),
    /// A side run refused to grow: the per-side text/binary budget is spent.
    /// The turn stops instead of accumulating without bound (spec §5.3).
    #[error("side conversation budget exhausted: {0}")]
    Budget(#[from] crate::run_budget::BudgetExceeded),
    /// 请求体降级到底后仍超过硬阈值。此时发出去必然被网关以 413 拒绝，
    /// 与其让用户看到一个来自上游的晦涩错误，不如在本地说清楚原因和出路。
    #[error(
        "request body {bytes} bytes still exceeds the {limit}-byte limit after degrading \
         history images; start a new conversation or compact this one"
    )]
    RequestTooLarge { bytes: usize, limit: usize },
    #[error("internal agent error: {0}")]
    Internal(String),
}

impl Agent {
    pub fn new(provider: Arc<dyn Provider>, tools: Arc<ToolRegistry>, config: AgentConfig) -> Self {
        let effective_config = Arc::new(Mutex::new(config.clone()));
        Self {
            provider,
            tools,
            session: Arc::new(Mutex::new(Session::new())),
            config,
            effective_config,
            cancel_token: CancellationToken::new(),
            permission_checker: None,
            decision_rx: None,
            provider_turn_gate: None,
            live_settings: None,
            inbox: None,
            tool_call_tokens: ToolCallTokens::default(),
        }
    }

    pub fn with_session(self, session: Session) -> Self {
        Self {
            session: Arc::new(Mutex::new(session)),
            ..self
        }
    }

    /// The live session handle, so a tool can read the caller's *current*
    /// conversation at call time. Rebuilds must reuse this Arc (see
    /// `with_session_arc`) or a held handle goes stale.
    pub fn session_handle(&self) -> Arc<Mutex<Session>> {
        Arc::clone(&self.session)
    }

    /// Rebuild the agent around an existing session handle, preserving identity.
    pub fn with_session_arc(self, session: Arc<Mutex<Session>>) -> Self {
        Self { session, ..self }
    }

    /// Replace the session's contents in place, keeping the Arc (and therefore
    /// any held handle) valid. Used by compaction instead of swapping sessions.
    pub fn set_session_messages(&mut self, messages: Vec<Message>) {
        self.session.lock().unwrap().replace_messages(messages);
    }

    /// Restrict provider turns through the daemon-owned admission gate.
    pub fn with_provider_turn_gate(mut self, gate: Arc<dyn ProviderTurnGate>) -> Self {
        self.provider_turn_gate = Some(gate);
        self
    }

    /// Attach a narrow live-settings source consumed at provider operation
    /// boundaries.
    ///
    /// This only binds the source. It does not swap the session, the tools or
    /// the provider, and it does not change `AgentConfig`: the next normal THINK
    /// re-reads the source after its first admission. Call it again to replace
    /// the binding; an agent that was never bound (or was built by `new` alone)
    /// keeps its static behaviour.
    pub fn set_live_settings(&mut self, source: Arc<dyn AgentSettingsSource>) {
        self.live_settings = Some(source);
    }

    /// The live-settings source currently bound to this agent, if any.
    pub fn live_settings_source(&self) -> Option<Arc<dyn AgentSettingsSource>> {
        self.live_settings.clone()
    }

    /// The provider admission gate currently bound to this agent, if any.
    ///
    /// Host entry points that start their own provider operation (a manual
    /// `/compact`) must take an independent lease from the same gate the run
    /// uses, so they never overlap a normal THINK.
    pub fn provider_turn_gate(&self) -> Option<Arc<dyn ProviderTurnGate>> {
        self.provider_turn_gate.clone()
    }

    /// Attach a permission checker and decision channel for tool gating.
    ///
    /// `decision_rx` is shared via `Arc<Mutex<Receiver>>` so that the same
    /// receiver can be re-attached when the agent is reconstructed (e.g. on
    /// `/clear` or `/model` in inline mode).
    pub fn with_permission(
        mut self,
        checker: Arc<crate::permission::PermissionChecker>,
        decision_rx: DecisionRx,
    ) -> Self {
        self.permission_checker = Some(checker);
        self.decision_rx = Some(decision_rx);
        self
    }

    /// Replace the system prompt used by subsequent runs.
    ///
    /// `run()` clones the config at the start of each run, so setting this
    /// before `run()` takes effect for that run. Used by hot-reload paths
    /// (e.g. the skills catalog) to refresh the prompt between messages.
    pub fn set_system_prompt(&mut self, prompt: Option<String>) {
        self.config.system_prompt = prompt;
        // The published value follows a real configuration change immediately.
        // It is still only a cache: the next request overwrites it with the
        // merged live value the provider actually receives.
        *self
            .effective_config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = self.config.clone();
    }

    /// The provider, session, effective configuration and admission gate of this
    /// agent, for a host that assembles a derived conversation.
    ///
    /// Every field is a clone of an existing handle except the configuration,
    /// which is a cached value. Notably this does **not** call the live-settings
    /// source: assembling a side conversation must never rescan project prompts.
    pub fn snapshot_bindings(&self) -> AgentSnapshotBindings {
        AgentSnapshotBindings {
            session: Arc::clone(&self.session),
            provider: Arc::clone(&self.provider),
            effective_config: Arc::clone(&self.effective_config),
            provider_gate: self.provider_turn_gate.clone(),
        }
    }

    /// The configuration this agent was built with.
    ///
    /// Callers that rebuild the agent around a different tool set (for example
    /// once a project runtime is attached) reuse this instead of re-deriving a
    /// configuration, so the model, budgets and system prompt cannot drift.
    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    /// The tool registry this agent was built with.
    ///
    /// Callers that rebuild the agent around a different provider (for example a
    /// mid-conversation model switch) reuse this handle instead of trying to
    /// re-derive the tool set, so tools attached at bootstrap cannot silently
    /// disappear on the rebuild.
    pub fn tools(&self) -> Arc<ToolRegistry> {
        Arc::clone(&self.tools)
    }

    /// Replaces the tool registry a **later** run will start with.
    ///
    /// The run in flight keeps the `Arc` it cloned at start, so nothing a host
    /// installs here can reach a tool call that is already executing. That is the
    /// whole contract: delegation capability lives inside the tools, and a run
    /// must never be able to borrow the capability of the run that replaced it.
    pub fn set_tools_for_next_run(&mut self, tools: Arc<ToolRegistry>) {
        self.tools = tools;
    }

    pub fn session(&self) -> Session {
        self.session.lock().unwrap().clone()
    }

    /// 当前持有的权限检查器(若有)。给必须**重建** agent(例如换工具集)的调用方
    /// 取回它,好把同一条审批路径重新装上,而不是静默丢掉。
    pub fn permission_checker(&self) -> Option<Arc<crate::permission::PermissionChecker>> {
        self.permission_checker.clone()
    }

    /// 当前持有的权限决定接收端(若有)。与 [`Agent::permission_checker`] 成对使用:
    /// 重建 agent 后两者必须一起装回,否则审批会退化成无人接收。
    pub fn decision_rx(&self) -> Option<DecisionRx> {
        self.decision_rx.clone()
    }

    /// Trigger cancellation. The run loop will exit at the nearest check point.
    pub fn cancel(&self) {
        self.cancel_token.cancel();
    }

    /// Get a clone of the cancellation token.
    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel_token.clone()
    }

    /// Deliver a mid-turn user message. Returns the inbox sequence number, or
    /// `NotRunning` when no run is active / `Full` when the inbox is saturated.
    pub fn interject(&self, text: String, tag: Option<String>) -> Result<u64, InterjectError> {
        match &self.inbox {
            Some(handle) => handle.interject(text, tag),
            None => Err(InterjectError::NotRunning),
        }
    }

    /// Handle for the active run's inbox. A caller can clone it before moving
    /// the event stream away and still deliver into that same run.
    pub fn inbox_handle(&self) -> Option<InboxHandle> {
        self.inbox.clone()
    }

    /// Stop a single in-flight tool call, leaving the rest of the turn alone.
    ///
    /// Cancelling the call's token makes the run loop drop that tool's future.
    /// For a process-spawning tool (bash) the drop is what reaps the process
    /// group, so this genuinely kills the command rather than just stopping our
    /// wait for it. The turn continues with a synthetic "killed by user" result
    /// so the model learns the command did not finish.
    ///
    /// Returns false when no call with that id is running (already finished).
    pub fn cancel_tool_call(&self, id: &str) -> bool {
        let tokens = self.tool_call_tokens.lock().unwrap();
        match tokens.get(id) {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }

    /// Run the agent loop with a plain-text user prompt.
    pub async fn run(
        &mut self,
        user_prompt: String,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        self.run_blocks(vec![ContentBlock::Text(user_prompt)]).await
    }

    /// Run the agent loop with a set of content blocks, so a single user turn
    /// can carry multimodal input (text plus images) rather than text alone.
    pub async fn run_blocks(
        &mut self,
        blocks: Vec<ContentBlock>,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        self.start_run(Some(blocks)).await
    }

    /// Restarts execution from the current session after a transient provider
    /// failure without duplicating the user prompt already in that session.
    pub async fn retry_current_session(
        &mut self,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        self.start_run(None).await
    }

    /// Run the agent loop with ownership of the real core task tree.
    ///
    /// Unlike [`Agent::run_blocks`], the returned stream comes with a control
    /// that holds the loop's actual `JoinHandle` and every task it spawned, so
    /// a side conversation can cancel and *join* the run instead of merely
    /// dropping its consumer (spec §7.1). The `limits` bound the event queue
    /// and supply the payload budgets the production path enforces.
    pub async fn run_managed_blocks(
        &mut self,
        blocks: Vec<ContentBlock>,
        limits: crate::managed_run::ManagedRunLimits,
    ) -> Result<crate::managed_run::ManagedAgentRun, AgentError> {
        let (events, control) = self
            .start_run_inner(
                Some(blocks),
                crate::managed_run::EventSink::Budgeted(limits),
            )
            .await;
        let events = events
            .map(|queued| {
                crate::managed_run::BudgetedAgentEvent::with_lease(queued.event, queued.lease)
            })
            .boxed();
        Ok(crate::managed_run::ManagedAgentRun { events, control })
    }

    /// Run with task-tree ownership but ordinary event/text policy.
    ///
    /// This exists so the TUI can join the main session's real core task on
    /// exit. It must not apply side budgets to the main conversation.
    pub async fn run_tracked_blocks(
        &mut self,
        blocks: Vec<ContentBlock>,
    ) -> Result<crate::managed_run::TrackedAgentRun, AgentError> {
        let (events, control) = self
            .start_run_inner(Some(blocks), crate::managed_run::EventSink::Plain)
            .await;
        Ok(crate::managed_run::TrackedAgentRun {
            events: plain_events(events),
            control,
        })
    }

    async fn start_run(
        &mut self,
        blocks: Option<Vec<ContentBlock>>,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let (events, control) = self
            .start_run_inner(blocks, crate::managed_run::EventSink::Plain)
            .await;
        // The ordinary API keeps its historical semantics: the caller owns only
        // the stream. Detaching the control here is exactly the old behaviour
        // (`JoinHandle` dropped, run continues), never a new cancellation.
        std::mem::forget(control);
        Ok(plain_events(events))
    }

    /// Shared run construction for every entry point.
    ///
    /// `sink` decides the event channel policy. The reset, the provider/tool
    /// clones and the loop invocation are identical in every variant so the
    /// ordinary path cannot drift from the managed one.
    async fn start_run_inner(
        &mut self,
        blocks: Option<Vec<ContentBlock>>,
        sink: crate::managed_run::EventSink,
    ) -> (
        BoxStream<'static, QueuedEvent>,
        crate::managed_run::ManagedRunControl,
    ) {
        // Every run uses a fresh cancel token.
        self.cancel_token = CancellationToken::new();
        // ...and a fresh per-tool-call token map: an id from the previous run
        // must not be able to stop a call in this one.
        self.tool_call_tokens = ToolCallTokens::default();
        // Each run gets a fresh inbox: a handle from the previous run must not
        // feed the next one.
        self.inbox = Some(InboxHandle::new());
        if let Some(controller) = &self.config.persistent_mode {
            controller.on_turn_start();
        }
        if let Some(blocks) = blocks {
            self.session.lock().unwrap().push(Message {
                role: Role::User,
                content: blocks,
            });
        }

        let provider = self.provider.clone();
        let tools = self.tools.clone();
        let config = self.config.clone();
        let session = self.session.clone();
        let cancel_token = self.cancel_token.clone();
        let permission_checker = self.permission_checker.clone();
        let decision_rx = self.decision_rx.clone();
        let provider_turn_gate = self.provider_turn_gate.clone();
        // Clone the source before the loop owns it; `set_live_settings` after a
        // run started must not retroactively change that run's binding.
        let live_settings = self.live_settings.clone();
        // Clone before the loop owns it: the `Agent` keeps its handle so
        // `interject()` works even after the stream has been moved away.
        let inbox = self.inbox.clone();
        let tool_call_tokens = self.tool_call_tokens.clone();
        let effective_config = Arc::clone(&self.effective_config);

        let children = crate::managed_run::ChildTasks::new();
        let loop_children = children.clone();

        let (tx, rx) = mpsc::unbounded_channel();
        let tx = match sink {
            crate::managed_run::EventSink::Plain => EventTx::plain(tx),
            crate::managed_run::EventSink::Budgeted(limits) => EventTx::managed(
                tx,
                crate::managed_run::QueueBudget::new(limits),
                Arc::new(crate::run_budget::RunBudget::new(limits)),
                cancel_token.clone(),
            ),
        };

        let loop_cancel = cancel_token.clone();
        let root = tokio::spawn(async move {
            if tx.send(AgentEvent::Start).await.is_err() {
                return; // Receiver dropped, stop the loop
            }
            run_loop(
                tx,
                provider,
                tools,
                session,
                config,
                loop_cancel,
                permission_checker,
                decision_rx,
                provider_turn_gate,
                live_settings,
                inbox,
                tool_call_tokens,
                effective_config,
                loop_children,
            )
            .await;
        });

        let events = tokio_stream::wrappers::UnboundedReceiverStream::new(rx).boxed();
        let control = crate::managed_run::ManagedRunControl::new(cancel_token, root, children);
        (events, control)
    }
}

/// Builder returned by [`Agent::rebuild`] to reconstruct an agent around the
/// same runtime bindings.
///
/// Every runtime handle (provider, tools, config, session, permission pair,
/// live-settings source and provider turn gate) inherits from the source agent
/// by default, so a rebuild site can never silently drop one. Per-run state
/// (`cancel_token`, `inbox`, `tool_call_tokens`, `effective_config`) is always
/// reset by [`AgentRebuild::build`], matching [`Agent::new`] exactly.
pub struct AgentRebuild<'a> {
    provider: Arc<dyn Provider>,
    tools: Arc<ToolRegistry>,
    config: AgentConfig,
    session: Arc<Mutex<Session>>,
    permission_checker: Option<Arc<crate::permission::PermissionChecker>>,
    decision_rx: Option<DecisionRx>,
    provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>,
    live_settings: Option<Arc<dyn AgentSettingsSource>>,
    _marker: std::marker::PhantomData<&'a Agent>,
}

impl Agent {
    /// Start rebuilding an agent from `self`, preserving session, permission,
    /// live settings, and provider turn gate by default while resetting
    /// per-run cancellation and inbox state.
    pub fn rebuild(&self) -> AgentRebuild<'_> {
        AgentRebuild {
            provider: Arc::clone(&self.provider),
            tools: Arc::clone(&self.tools),
            config: self.config.clone(),
            session: Arc::clone(&self.session),
            permission_checker: self.permission_checker.clone(),
            decision_rx: self.decision_rx.clone(),
            provider_turn_gate: self.provider_turn_gate.clone(),
            live_settings: self.live_settings.clone(),
            _marker: std::marker::PhantomData,
        }
    }
}

impl AgentRebuild<'_> {
    /// Override the provider used by the rebuilt agent.
    pub fn provider(mut self, provider: Arc<dyn Provider>) -> Self {
        self.provider = provider;
        self
    }

    /// Override the tool registry used by the rebuilt agent.
    pub fn tools(mut self, tools: Arc<ToolRegistry>) -> Self {
        self.tools = tools;
        self
    }

    /// Override the configuration used by the rebuilt agent.
    pub fn config(mut self, config: AgentConfig) -> Self {
        self.config = config;
        self
    }

    /// Replace both the permission checker and its decision channel.
    pub fn permission(
        mut self,
        checker: Arc<crate::permission::PermissionChecker>,
        decision_rx: DecisionRx,
    ) -> Self {
        self.permission_checker = Some(checker);
        self.decision_rx = Some(decision_rx);
        self
    }

    /// Replace only the permission checker, keeping the inherited decision
    /// channel (used by `wrap_for_delegation`).
    ///
    /// An inherited decision channel is kept as-is. If the source agent had no
    /// decision channel the checker is left untouched, so a rebuild can never
    /// install a half approval pair (a checker with nobody to receive the
    /// decision).
    pub fn permission_checker(
        mut self,
        checker: Arc<crate::permission::PermissionChecker>,
    ) -> Self {
        if self.decision_rx.is_some() {
            self.permission_checker = Some(checker);
        }
        self
    }

    /// Replace (or clear, with `None`) the live-settings source.
    pub fn live_settings(mut self, source: Option<Arc<dyn AgentSettingsSource>>) -> Self {
        self.live_settings = source;
        self
    }

    /// Replace (or clear, with `None`) the provider turn gate.
    pub fn provider_turn_gate(mut self, gate: Option<Arc<dyn ProviderTurnGate>>) -> Self {
        self.provider_turn_gate = gate;
        self
    }

    /// Materialise the rebuilt agent.
    ///
    /// Starts from [`Agent::new`] so `cancel_token`, `inbox`, `tool_call_tokens`
    /// and `effective_config` are exactly what a fresh agent has, then reattaches
    /// the inherited runtime bindings.
    pub fn build(self) -> Agent {
        let mut agent = Agent::new(self.provider, self.tools, self.config);
        agent.session = self.session;
        agent.permission_checker = self.permission_checker;
        agent.decision_rx = self.decision_rx;
        agent.live_settings = self.live_settings;
        agent.provider_turn_gate = self.provider_turn_gate;
        agent
    }
}

/// Strip the queue bookkeeping from an unmanaged run's stream.
fn plain_events(events: BoxStream<'static, QueuedEvent>) -> BoxStream<'static, AgentEvent> {
    events.map(|queued| queued.event).boxed()
}

pub const INTERRUPTED_TOOL_RESULT_TEXT: &str =
    "Tool execution did not complete (interrupted before returning a result).";

/// Render a caught panic payload as a human-readable message.
///
/// Panic payloads are `Box<dyn Any + Send>`; the common shapes are a `&str`
/// (`panic!("...")`) and a `String` (`panic!("{}", x)`). Anything else falls
/// back to a fixed placeholder so the result is always non-empty.
pub fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        return (*s).to_string();
    }
    if let Some(s) = payload.downcast_ref::<String>() {
        return s.clone();
    }
    "unknown panic payload".to_string()
}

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
                        content: vec![ContentBlock::Text(INTERRUPTED_TOOL_RESULT_TEXT.to_string())],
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
                        content: vec![ContentBlock::Text(INTERRUPTED_TOOL_RESULT_TEXT.to_string())],
                        is_error: true,
                    }
                })
                .collect();
            out.push(Message::tool_results(synthesized));
        }
    }

    (out, repaired)
}

/// How many leading messages of `session` form a provider-valid transcript:
/// everything, minus a trailing assistant message whose `tool_use` has no
/// matching `tool_result` (which the provider would reject).
///
/// A cancel during THINK leaves the session ending on the user message (nothing
/// is dropped); a cancel during ACT leaves a trailing `assistant(tool_use)` whose
/// results were never observed, which must go or the next provider request is
/// rejected for an unpaired tool_use. A forked child inherits the same
/// constraint, so both paths share this single rule.
pub fn fork_prefix_len(session: &Session) -> usize {
    let messages = session.messages();
    match messages.last() {
        Some(last) if last.role == Role::Assistant && has_tool_use(last) => messages.len() - 1,
        // The session is empty, ends on the user prompt, or ends on an already
        // paired tool_result round-trip: everything present is safe to keep.
        _ => messages.len(),
    }
}

/// The messages safe to seed a forked child session with.
pub fn forkable_messages(session: &Session) -> Vec<Message> {
    session.messages()[..fork_prefix_len(session)].to_vec()
}

/// Rollback length for a cancelled run under the "preserve completed work"
/// policy: keep this run's user prompt plus every assistant/tool round-trip that
/// already completed, and drop only a trailing assistant message whose tool_use
/// has no matching tool_result. Shares the rule with [`fork_prefix_len`].
fn safe_cancel_truncate_len(session: &Session) -> usize {
    fork_prefix_len(session)
}

/// Whether a message carries any `tool_use` block (and therefore needs a
/// following `tool_result` to keep the transcript valid for the provider).
fn has_tool_use(message: &Message) -> bool {
    message
        .content
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
}

/// Delay before stall retry `attempt` (1-based): `base * 2^(attempt-1)`,
/// capped at 30s to match the runtime retry policy.
fn stall_backoff_delay(base: std::time::Duration, attempt: u16) -> std::time::Duration {
    let shift = u32::from(attempt.saturating_sub(1)).min(5);
    let scaled = base.saturating_mul(1u32 << shift);
    scaled.min(std::time::Duration::from_secs(30))
}

/// Floor for a rate-limited (HTTP 429) backoff base.
///
/// The shared `think_stall_backoff_base` (2s by default) exists to ride out a
/// stalled stream; a 429 is a *capacity* answer, and retrying it two seconds
/// later is what turns one rate limit into a retry storm. Retention is
/// exponential off 5s, i.e. 5s / 10s / 20s / 40s / 60s.
const RATE_LIMITED_BACKOFF_FLOOR: std::time::Duration = std::time::Duration::from_secs(5);

/// Ceiling for a rate-limited backoff, wider than the shared 30s so the second
/// and third retries actually outlast a typical shedding window.
const RATE_LIMITED_BACKOFF_CAP: std::time::Duration = std::time::Duration::from_secs(60);

/// Delay before one shared-budget retry `attempt` (1-based), by cause.
///
/// A rate-limited retry gets `max(base, 5s) * 2^(attempt-1)` capped at 60s;
/// every other cause keeps the stall schedule (`base * 2^(attempt-1)`, 30s cap).
/// Kept pure so the two schedules can be asserted without sleeping through a
/// real 60s backoff.
fn retry_backoff_delay(
    cause: RetryCause,
    base: std::time::Duration,
    attempt: u16,
) -> std::time::Duration {
    match cause {
        RetryCause::RateLimited => {
            let shift = u32::from(attempt.saturating_sub(1)).min(5);
            base.max(RATE_LIMITED_BACKOFF_FLOOR)
                .saturating_mul(1u32 << shift)
                .min(RATE_LIMITED_BACKOFF_CAP)
        }
        _ => stall_backoff_delay(base, attempt),
    }
}

/// Delay before `worker_recovering` retry `attempt` (1-based).
///
/// `base` is the attempt's entry in `schedule` (the last entry repeats once
/// attempts outrun the schedule, and an empty schedule falls back to 30s).
/// `jitter_factor` spreads retries of concurrent sessions over `[0.8, 1.2]`;
/// tests pass the boundaries for deterministic assertions. A server-supplied
/// `retry_after_secs` acts as a *floor* (it never shortens the scheduled wait)
/// and is itself capped, as is the final result, by `max_delay_secs`.
fn worker_recovering_delay(
    attempt: u16,
    schedule: &[u64],
    max_delay_secs: u64,
    retry_after_secs: Option<u64>,
    jitter_factor: f64,
) -> std::time::Duration {
    let base = schedule
        .get(attempt.saturating_sub(1) as usize)
        .or_else(|| schedule.last())
        .copied()
        .unwrap_or(30);
    let jittered_ms = ((base as f64) * 1000.0 * jitter_factor).round() as u64;
    let retry_after_ms = retry_after_secs
        .map(|s| s.min(max_delay_secs).saturating_mul(1000))
        .unwrap_or(0);
    let cap_ms = max_delay_secs.saturating_mul(1000);
    std::time::Duration::from_millis(jittered_ms.max(retry_after_ms).min(cap_ms))
}

/// Compute the next `worker_recovering` backoff delay while enforcing both the
/// retry-count ceiling and the per-turn cumulative wait ceiling.
///
/// Returns `None` when either `attempt` exceeds `max_retries` or `waited` has
/// already reached `max_total_wait_secs` (including `max_total_wait_secs == 0`).
/// Otherwise returns the delay clamped to the remaining cumulative budget.
#[allow(clippy::too_many_arguments)]
fn worker_recovering_next_delay(
    attempt: u16,
    max_retries: u16,
    waited: std::time::Duration,
    schedule: &[u64],
    max_delay_secs: u64,
    max_total_wait_secs: u64,
    retry_after_secs: Option<u64>,
    jitter_factor: f64,
) -> Option<std::time::Duration> {
    if attempt == 0 || attempt > max_retries {
        return None;
    }
    let max_total = std::time::Duration::from_secs(max_total_wait_secs);
    let remaining = max_total.checked_sub(waited)?;
    if remaining.is_zero() {
        return None;
    }
    let raw = worker_recovering_delay(
        attempt,
        schedule,
        max_delay_secs,
        retry_after_secs,
        jitter_factor,
    );
    Some(raw.min(remaining))
}

/// Jitter factor for a production `worker_recovering` retry, mapped from one
/// random byte onto `[0.8, 1.2]`.
fn worker_recovering_jitter() -> f64 {
    0.8 + 0.4 * (f64::from(uuid::Uuid::new_v4().as_bytes()[0]) / 255.0)
}

/// The retry cause for a provider error that is worth resending identically, or
/// `None` when the failure is deterministic and resending cannot help.
///
/// Resending is justified only for conditions that describe *the moment* rather
/// than *the request*: server capacity (429), a server-side fault (5xx), a
/// request deadline, or a transport break. Measured on the real gateway: a
/// `param`-bearing 400 reproduced 10/10 times byte-identically, which is why
/// `InvalidRequest` is excluded — retrying it would only triple the latency
/// before the same failure.
///
/// This one classifier serves both failure points: a rejection *before* a stream
/// exists (see the `call_stream` arm in `think_phase`) and a failure discovered
/// *inside* the stream (see the `StreamEnd::Failed` handling). Keeping a single
/// rule is what stops the two paths from drifting apart again.
///
/// `Connection` (a non-timeout transport break) reuses `NetworkError`: the
/// existing `RetryCause` set already covers "the request never reached a usable
/// response", and a new variant would force every exhaustive match (including
/// the desktop bindings) to change for no added meaning.
fn retryable_provider_error_cause(error: &ProviderError) -> Option<RetryCause> {
    match error {
        ProviderError::RateLimited => Some(RetryCause::RateLimited),
        ProviderError::Server(_) => Some(RetryCause::ServerError),
        ProviderError::Network(_) | ProviderError::Connection(_) => Some(RetryCause::NetworkError),
        // `worker_recovering` is owned by its own dedicated budget in
        // `think_phase`; once that budget is spent the failure is terminal.
        // Returning a cause here would let an exhausted `worker_recovering`
        // fall through to the shared retry budget and consume `stall_retries`.
        ProviderError::WorkerRecovering { .. } => None,
        // Kept on the shared budget for the non-CES-demo path (spec §3.5.1);
        // under CES demo resilience `think_phase` intercepts it first.
        ProviderError::InvalidModelToolOutput(_) => Some(RetryCause::ServerError),
        ProviderError::Auth(_) | ProviderError::InvalidRequest(_) | ProviderError::Stream(_) => {
            None
        }
    }
}

/// Sender half of the agent's event stream.
///
/// The ordinary run is backed by an **unbounded** channel so streamed events are
/// never dropped when the consumer renders more slowly than the provider emits.
/// Previously this was a bounded `mpsc::Sender` whose streamed-text forwarding
/// used `try_send`, which silently discarded deltas — including the tail of long
/// messages — as soon as the buffer filled (see
/// `lagging_consumer_still_receives_every_text_delta`).
///
/// A managed run (side conversation) instead uses a bounded channel plus a
/// [`crate::managed_run::QueueBudget`]: production waits for a reservation
/// before enqueueing, so neither the item count nor the byte count can grow
/// without bound, and stopping wins over waiting.
///
/// The method shapes mirror `tokio::sync::mpsc::Sender` (`async send` +
/// `try_send`) so call sites read uniformly.
#[derive(Clone)]
struct EventTx {
    inner: EventTxInner,
}

#[derive(Clone)]
enum EventTxInner {
    Plain(tokio::sync::mpsc::UnboundedSender<QueuedEvent>),
    Managed {
        tx: tokio::sync::mpsc::UnboundedSender<QueuedEvent>,
        budget: Arc<crate::managed_run::QueueBudget>,
        pay: Arc<crate::run_budget::RunBudget>,
        cancel: CancellationToken,
    },
}

/// One queued event, with the queue slot it holds (if any).
pub(crate) struct QueuedEvent {
    pub(crate) event: AgentEvent,
    pub(crate) lease: Option<crate::managed_run::QueueLease>,
}

impl EventTx {
    fn plain(tx: tokio::sync::mpsc::UnboundedSender<QueuedEvent>) -> Self {
        Self {
            inner: EventTxInner::Plain(tx),
        }
    }

    fn managed(
        tx: tokio::sync::mpsc::UnboundedSender<QueuedEvent>,
        budget: Arc<crate::managed_run::QueueBudget>,
        pay: Arc<crate::run_budget::RunBudget>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            inner: EventTxInner::Managed {
                tx,
                budget,
                pay,
                cancel,
            },
        }
    }

    /// The payload budget of a managed run, or `None` for an ordinary run.
    fn payload_budget(&self) -> Option<&Arc<crate::run_budget::RunBudget>> {
        match &self.inner {
            EventTxInner::Plain(_) => None,
            EventTxInner::Managed { pay, .. } => Some(pay),
        }
    }

    /// Queue an event, waiting for room in a managed run.
    ///
    /// In a managed run a full queue is a stop condition, not something to
    /// ignore: the sender cancels the run so the producer cannot be silently
    /// starved, and the caller learns the event did not land.
    async fn send(&self, event: AgentEvent) -> Result<(), SendFailed> {
        match &self.inner {
            EventTxInner::Plain(tx) => tx
                .send(QueuedEvent { event, lease: None })
                .map_err(|_| SendFailed::Closed),
            EventTxInner::Managed {
                tx, budget, cancel, ..
            } => {
                // A terminal event must be able to land even when the body
                // exhausted the queue: it is the only way the consumer learns
                // the run ended (spec §7.1 "给终态预留空间").
                let terminal = crate::managed_run::is_terminal_event(&event);
                for part in
                    crate::managed_run::split_event_for_queue(event, budget.max_event_bytes())
                {
                    let bytes = crate::managed_run::queue_event_bytes(&part);
                    let lease = match if terminal {
                        budget.try_reserve_terminal(bytes)
                    } else {
                        budget.reserve(bytes, cancel).await.ok()
                    } {
                        Some(lease) => lease,
                        None => {
                            cancel.cancel();
                            return Err(SendFailed::Full);
                        }
                    };
                    if tx
                        .send(QueuedEvent {
                            event: part,
                            lease: Some(lease),
                        })
                        .is_err()
                    {
                        return Err(SendFailed::Closed);
                    }
                }
                Ok(())
            }
        }
    }

    /// Non-blocking variant used by the provider-delta hot path.
    ///
    /// Unmanaged runs keep their historical "always succeeds until the receiver
    /// drops" behaviour. A managed run never drops an authoritative delta: if
    /// the queue has no room it cancels the run instead of discarding, which is
    /// visible to the caller as `Full`.
    fn try_send(&self, event: AgentEvent) -> Result<(), SendFailed> {
        match &self.inner {
            EventTxInner::Plain(tx) => tx
                .send(QueuedEvent { event, lease: None })
                .map_err(|_| SendFailed::Closed),
            EventTxInner::Managed {
                tx, budget, cancel, ..
            } => {
                let terminal = crate::managed_run::is_terminal_event(&event);
                for part in
                    crate::managed_run::split_event_for_queue(event, budget.max_event_bytes())
                {
                    let bytes = crate::managed_run::queue_event_bytes(&part);
                    let lease = match if terminal {
                        budget.try_reserve_terminal(bytes)
                    } else {
                        budget.try_reserve(bytes)
                    } {
                        Some(lease) => lease,
                        None => {
                            cancel.cancel();
                            return Err(SendFailed::Full);
                        }
                    };
                    if tx
                        .send(QueuedEvent {
                            event: part,
                            lease: Some(lease),
                        })
                        .is_err()
                    {
                        return Err(SendFailed::Closed);
                    }
                }
                Ok(())
            }
        }
    }
}

/// Why an event could not be queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendFailed {
    /// The consumer is gone.
    Closed,
    /// The managed queue had no room; the run was cancelled.
    Full,
}

/// Whether persistent mode is currently active on this config: a controller is
/// attached **and** enabled. Every `max_turns` exemption and the `sleep` schema
/// filter key off this single predicate so they can never disagree.
fn persistent_mode_active(config: &AgentConfig) -> bool {
    config
        .persistent_mode
        .as_ref()
        .is_some_and(|controller| controller.is_enabled())
}

/// Tool schemas to advertise in a provider request. The `sleep` tool is hidden
/// unless persistent mode is active, so toggling `/persistent` takes effect on
/// the very next request without rebuilding the `ToolRegistry`.
fn visible_tool_schemas(
    tools: &ToolRegistry,
    persistent_active: bool,
) -> Vec<crate::tool::ToolSchema> {
    tools
        .schemas()
        .into_iter()
        .filter(|schema| {
            persistent_active || schema.name != crate::persistent_mode::SLEEP_TOOL_NAME
        })
        .collect()
}

/// Append the persistent-mode incremental instruction (if any) to both the
/// in-memory transcript and the session. Injection lives in the message stream,
/// never in `system_prompt`, so the prompt prefix stays cacheable.
async fn inject_persistent_mode(
    config: &AgentConfig,
    messages: &mut Vec<Message>,
    session: &Arc<Mutex<Session>>,
) {
    let Some(controller) = &config.persistent_mode else {
        return;
    };
    let Some(injection) = controller.next_injection() else {
        return;
    };
    let content = injection.content().to_string();
    messages.push(Message::user(content.clone()));
    session.lock().unwrap().push(Message::user(content));
}

/// Move every queued interjection into the transcript, announcing each one.
///
/// Returns `true` when at least one message was injected, so the `EndTurn` check
/// can decide whether to keep looping.
async fn inject_pending(
    tx: &EventTx,
    inbox: &Option<InboxHandle>,
    messages: &mut Vec<Message>,
    session: &Arc<Mutex<Session>>,
) -> bool {
    let Some(handle) = inbox else {
        return false;
    };
    let pending = handle.lock().drain_all();
    if pending.is_empty() {
        return false;
    }
    for item in pending {
        let text = format!("{INTERJECTION_PREFIX}{}", item.text);
        messages.push(Message::user(text.clone()));
        session.lock().unwrap().push(Message::user(text));
        let _ = tx
            .send(AgentEvent::InterjectionAccepted {
                seq: item.seq,
                text: item.text,
                tag: item.tag,
            })
            .await;
    }
    true
}

/// Give back every interjection that never made it into the transcript.
///
/// Called before each terminal event. A user message that is neither accepted
/// nor returned is silently lost, so this runs on every exit path that can be
/// reached while the inbox may still hold something.
async fn flush_unconsumed(tx: &EventTx, inbox: &Option<InboxHandle>) {
    let Some(handle) = inbox else {
        return;
    };
    let items = handle.lock().drain_all();
    if items.is_empty() {
        return;
    }
    let _ = tx.send(AgentEvent::InterjectionsReturned { items }).await;
}

/// The single stop path for every cancellation point with a message in flight:
/// roll the session back to its last consistent boundary, drain queued
/// interjections, tell the consumer, and let the caller `return`.
///
/// Call sites keep their own `info!` above the call: two of them share a
/// spelling on purpose while belonging to different retry families.
async fn abort_run(tx: &EventTx, inbox: &Option<InboxHandle>, session: &Arc<Mutex<Session>>) {
    let keep = safe_cancel_truncate_len(&session.lock().unwrap());
    session.lock().unwrap().truncate(keep);
    flush_unconsumed(tx, inbox).await;
    let _ = tx.send(AgentEvent::Cancelled).await;
}

/// Announce and wait out one transient failure's backoff, consuming one unit of
/// the shared retry budget.
///
/// Every retryable failure funnels through here — an outright rejection before
/// a stream exists, and any transient failure discovered inside the stream —
/// so the budget, the `ProviderRetry` notification, the lease release, the
/// backoff schedule and the cancellation point can never drift apart. Two
/// copies of this block is exactly how the request path and the stream path
/// diverged before.
///
/// The turn lease is released *before* sleeping so a backoff never holds
/// provider capacity; the retry takes a fresh lease but keeps the caller's
/// immutable operation snapshot.
///
/// `wait_for_retry` returns one of two [`RetryWait`] results; the third outcome
/// ("not retried at all") never reaches it. That outcome — a deterministic
/// failure or an exhausted budget — is decided by the caller *before* the call,
/// together with "retry" (continue the attempt loop) and "stopped" (a terminal
/// event is already out) it forms the caller's three-way choice. Collapsing
/// "stopped" into the same branch as "not retried" made a cancelled run
/// additionally report the failure it was backing off from.
/// What one transient failure asks for: where it lands in the backoff schedule
/// and how the user is told. `None` from [`RetryFailure::retry_notice`] means the
/// failure is deterministic and resending cannot help.
struct RetryNotice {
    cause: RetryCause,
    limit: u16,
    idle_secs: u64,
    /// Exponential backoff base (`base * 2^(n-1)`, capped at 30s; a
    /// `RetryCause::RateLimited` retry instead gets `max(base, 5s)` off a 60s
    /// ceiling — see [`retry_backoff_delay`]).
    backoff_base: std::time::Duration,
    log_message: &'static str,
}

/// Sleep one backoff step and report whether to try again.
///
/// The turn lease is released *before* sleeping so a backoff never holds
/// provider capacity; the retry takes a fresh lease but keeps the caller's
/// immutable operation snapshot.
///
/// `wait_for_retry` returns one of two [`RetryWait`] results; the third outcome
/// ("not retried at all") never reaches it — a deterministic failure or an
/// exhausted budget is decided by the caller *before* the call. Together with
/// "retry" (continue the attempt loop) and "stopped" (a terminal event is
/// already out) it forms the caller's three-way choice. Collapsing "stopped"
/// into the same branch as "not retried" made a cancelled run additionally
/// report the failure it was backing off from.
async fn wait_for_retry(
    ctx: &RunContext<'_>,
    turn: u32,
    stall_retries: &mut u16,
    notice: RetryNotice,
    lease: Option<Box<dyn ProviderTurnLease>>,
) -> RetryWait {
    *stall_retries += 1;
    let delay = retry_backoff_delay(notice.cause, notice.backoff_base, *stall_retries);
    tracing::warn!(
        turn,
        attempt = *stall_retries,
        max = notice.limit,
        delay_ms = delay.as_millis() as u64,
        cause = ?notice.cause,
        "{}",
        notice.log_message
    );
    // Surface it: a silent backoff looks like a hang. `max`/`cause` come from
    // the limit that actually applied to this failure, so the client can word
    // the notice accurately.
    if ctx
        .tx
        .send(AgentEvent::ProviderRetry {
            attempt: *stall_retries,
            max: notice.limit,
            idle_secs: notice.idle_secs,
            cause: notice.cause,
        })
        .await
        .is_err()
    {
        return RetryWait::Stopped; // Receiver dropped, stop the loop
    }
    drop(lease);
    tokio::select! {
        _ = tokio::time::sleep(delay) => RetryWait::Retry,
        _ = ctx.cancel_token.cancelled() => {
            info!(turn, "agent loop cancelled during retry backoff");
            // Same policy at every cancel point: keep the run's user prompt
            // and completed round-trips, drop only a dangling tool_use.
            abort_run(ctx.tx, ctx.inbox, ctx.session).await;
            RetryWait::Stopped
        }
    }
}

/// Announce and wait out one `worker_recovering` delay, consuming one unit of
/// the *dedicated* `worker_recovering_retries` budget.
///
/// Deliberately separate from [`wait_for_retry`]: the gateway is stating
/// "worker restarting", not faulting the request, so this never touches the
/// shared `stall_retries` budget. Callers release the turn lease before
/// calling this (before any backoff sleep), and the wait honours cancellation
/// exactly like a stall backoff.
async fn wait_for_worker_recovering(
    ctx: &RunContext<'_>,
    turn: u32,
    attempt: u16,
    delay: std::time::Duration,
    waited: std::time::Duration,
    retry_after_secs: Option<u64>,
    policy: &RetryPolicy,
) -> RetryWait {
    let max = policy.worker_recovering_retries;
    tracing::warn!(
        turn,
        worker_recovering = true,
        attempt,
        max,
        delay_ms = delay.as_millis() as u64,
        delay_secs = delay.as_secs(),
        waited_ms = waited.as_millis() as u64,
        max_total_wait_secs = policy.worker_recovering_max_total_wait_secs,
        retry_after_secs = ?retry_after_secs,
        "provider is recovering a worker; retrying after dedicated backoff"
    );
    if ctx
        .tx
        .send(AgentEvent::ProviderRetry {
            attempt,
            max,
            idle_secs: 0,
            cause: RetryCause::ServerError,
        })
        .await
        .is_err()
    {
        return RetryWait::Stopped;
    }
    tokio::select! {
        _ = tokio::time::sleep(delay) => RetryWait::Retry,
        _ = ctx.cancel_token.cancelled() => {
            info!(turn, "agent loop cancelled during worker_recovering backoff");
            abort_run(ctx.tx, ctx.inbox, ctx.session).await;
            RetryWait::Stopped
        }
    }
}

/// Backoff before one ephemeral corrective retry (guard trip or long
/// `invalid_model_tool_output`).
const CORRECTIVE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

/// Announce and wait out one ephemeral corrective retry, consuming one unit of
/// the `corrective_retries` budget.
///
/// The nudge itself is applied by the caller to the *next request copy*; this
/// helper only owns the budget, the notification and the cancellable 2s
/// backoff. Callers release the turn lease before calling it.
async fn wait_for_corrective_retry(
    ctx: &RunContext<'_>,
    turn: u32,
    attempt: u16,
    max: u16,
) -> RetryWait {
    tracing::warn!(
        turn,
        attempt,
        max,
        delay_ms = CORRECTIVE_RETRY_DELAY.as_millis() as u64,
        corrective_retry = true,
        "stream aborted by active guard or malformed tool output; retrying with an ephemeral corrective nudge"
    );
    if ctx
        .tx
        .send(AgentEvent::ProviderRetry {
            attempt,
            max,
            idle_secs: 0,
            cause: RetryCause::ServerError,
        })
        .await
        .is_err()
    {
        return RetryWait::Stopped;
    }
    tokio::select! {
        _ = tokio::time::sleep(CORRECTIVE_RETRY_DELAY) => RetryWait::Retry,
        _ = ctx.cancel_token.cancelled() => {
            info!(turn, "agent loop cancelled during corrective retry backoff");
            abort_run(ctx.tx, ctx.inbox, ctx.session).await;
            RetryWait::Stopped
        }
    }
}

/// What `wait_for_retry` decided for one transient failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetryWait {
    /// The budget was consumed and the backoff elapsed: take another attempt.
    Retry,
    /// The run is already over (receiver gone, or cancelled during the
    /// backoff, whose terminal event is out). Callers must return `Stopped`
    /// without emitting anything else.
    Stopped,
}

/// How one THINK attempt hands control back to `run_loop`: fall through to the
/// termination check, leave the run, or restart the turn. The last exists for
/// `MaxTokens`, where the truncation prompt was already pushed into the session.
enum ThinkOutcome {
    /// The assistant reply is complete; run the termination check on it.
    Content(Vec<ContentBlock>),
    /// A stop path already emitted its terminal event (and any rollback).
    Stopped,
    /// `MaxTokens`: the truncation prompt is in place; THINK again.
    RestartTurn,
}

/// How one THINK attempt hands control back to `think_phase`: try again, leave
/// the run, or stop retrying and let the caller report the failure.
///
/// Splitting `GiveUp` out of `Stopped` is what keeps the two failure surfaces
/// from drifting: a request rejection and a drained-but-failed stream report
/// their terminal event differently (an `Error` versus an interruption reason),
/// yet both share one budget decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetryDecision {
    /// Another attempt is allowed and the backoff elapsed.
    Retry,
    /// A terminal event is already out; the caller must return `Stopped`.
    Stopped,
    /// Deterministic, or the shared budget is exhausted: report it.
    GiveUp,
}

/// Read-only view of the retry knobs on [`AgentConfig`].
///
/// The attempt loop and its retry helper both need the same four values; a
/// view keeps them from threading four independent config fields through every
/// call site (which is how the two failure paths drifted apart before).
struct RetryPolicy {
    idle_timeout: Option<std::time::Duration>,
    stall_retry_limit: u16,
    backoff_base: std::time::Duration,
    provider_error_retry_limit: u16,
    /// Dedicated `worker_recovering` budget and its schedule/cap; independent
    /// of `stall_retry_limit` / `provider_error_retry_limit`.
    worker_recovering_retries: u16,
    worker_recovering_backoff_secs: Vec<u64>,
    worker_recovering_max_delay_secs: u64,
    worker_recovering_max_total_wait_secs: u64,
}

impl AgentConfig {
    fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy {
            idle_timeout: self.think_idle_timeout,
            stall_retry_limit: self.think_stall_retry_limit,
            backoff_base: self.think_stall_backoff_base,
            provider_error_retry_limit: self.provider_error_retry_limit,
            worker_recovering_retries: self.worker_recovering_retries,
            worker_recovering_backoff_secs: self.worker_recovering_backoff_secs.clone(),
            worker_recovering_max_delay_secs: self.worker_recovering_max_delay_secs,
            worker_recovering_max_total_wait_secs: self.worker_recovering_max_total_wait_secs,
        }
    }

    /// Read-only view of the request-body budget knobs.
    ///
    /// Built from the *effective* config (static merged with live settings), so
    /// a saved change applies to the next operation rather than the running one.
    fn request_budget(&self) -> RequestBudget {
        RequestBudget {
            soft_limit: self.request_body_soft_limit,
            hard_limit: self.request_body_hard_limit,
            keep_full_images: self.request_keep_full_images,
            max_images: self.effective_request_max_images(),
            downscale_max_edge: crate::image_projection::DOWNSCALE_MAX_EDGE
                .min(self.max_image_dimension),
            downscaler: self.image_downscaler.clone(),
        }
    }
}

/// The request-body budget resolved from one effective config snapshot.
struct RequestBudget {
    soft_limit: usize,
    hard_limit: usize,
    keep_full_images: usize,
    max_images: Option<usize>,
    downscale_max_edge: u32,
    downscaler: Option<Arc<dyn crate::image_projection::ImageDownscaler>>,
}

impl RequestBudget {
    fn projection_limits(&self) -> crate::image_projection::ProjectionLimits {
        crate::image_projection::ProjectionLimits {
            soft_limit: self.soft_limit,
            hard_limit: self.hard_limit,
            keep_full_images: self.keep_full_images,
            // 单请求图片张数上限 = `min(用户配置, 模型探测上限)`；缺省
            // （`None`）= 不限，与本字段上线前的行为逐字一致。
            max_images: self.max_images,
            // 第 2 级降级的目标长边跟着用户配置收窄；用户设到 1024 以下时
            // 不能反而放大，故取 `min`。
            downscale_max_edge: self.downscale_max_edge,
        }
    }
}

/// Everything one `run_loop` invocation shares with its phases, borrowed for
/// the whole run. Grouping them keeps a phase signature expressive instead of
/// positional (the previous 14-argument `think_phase` was the symptom).
struct RunContext<'a> {
    tx: &'a EventTx,
    inbox: &'a Option<InboxHandle>,
    session: &'a Arc<Mutex<Session>>,
    provider: &'a Arc<dyn Provider>,
    tools: &'a Arc<ToolRegistry>,
    config: &'a AgentConfig,
    cancel_token: &'a CancellationToken,
    provider_turn_gate: &'a Option<Arc<dyn ProviderTurnGate>>,
    live_settings: &'a Option<Arc<dyn AgentSettingsSource>>,
    effective_config: &'a Arc<Mutex<AgentConfig>>,
    permission_checker: &'a Option<Arc<crate::permission::PermissionChecker>>,
    decision_rx: &'a Option<DecisionRx>,
    tool_call_tokens: &'a ToolCallTokens,
    children: &'a crate::managed_run::ChildTasks,
}

/// The state that outlives one semantic iteration: the transcript under
/// construction, the turn counter, the payload leases charged for it, and the
/// run-wide provider-attempt counter.
struct TurnState {
    messages: Vec<Message>,
    turn: u32,
    /// Payload leases for everything this run committed. They must outlive the
    /// run so the session's bytes stay charged (a lease frees its budget when
    /// dropped), and so a second turn cannot reuse the first turn's accounting.
    payload_leases: Vec<crate::run_budget::BudgetLease>,
    /// Monotonic provider-attempt counter for the whole run. It lives here, not
    /// in `think_phase`, because a tool round-trip re-enters that function: a
    /// per-invocation counter would restart at 1 and two calls in one user turn
    /// would collide on the same `call_seq`.
    call_seq: u32,
    /// CES Demo soft budget: how many turns have inspected a screenshot
    /// (`view_image`) so far in this run. Parallel `view_image` calls inside
    /// one turn count as a single round. Cumulative for the whole task, so it
    /// is never reset by a turn boundary.
    visual_qa_rounds: u32,
}

/// A failure that may be worth another attempt, in the two shapes THINK
/// produces: a rejection before any stream existed, or a stream that drained
/// and ended transiently.
enum ThinkFailure<'a> {
    /// `provider.call_stream` rejected the request outright (429 / 5xx /
    /// network / connection) — no stream exists to drain.
    Rejected(&'a ProviderError),
    /// A stream was drained; `end` says how it ended.
    Stream(&'a StreamEnd),
}

impl ThinkFailure<'_> {
    /// Where this failure lands in the backoff schedule, or `None` when it is
    /// deterministic (resending cannot help) and must not consume budget.
    ///
    /// Two shorthands matter here and must not be widened:
    /// - `Failed(Network)` means "the request deadline elapsed": the providers
    ///   classify only a *timeout* as `Network`, every other transport break as
    ///   `Connection`. It keeps the `RequestTimeout` cause (and its wording).
    /// - `Stalled` is a synthesized stop (no terminal event arrived), not a
    ///   provider error; it keeps the `IdleStall` cause.
    fn retry_notice(&self, policy: &RetryPolicy) -> Option<RetryNotice> {
        let idle_secs = policy.idle_timeout.map(|t| t.as_secs()).unwrap_or(0);
        match self {
            Self::Rejected(error) => retryable_provider_error_cause(error).map(|cause| {
                RetryNotice {
                    cause,
                    limit: policy.provider_error_retry_limit,
                    idle_secs: 0,
                    backoff_base: policy.backoff_base,
                    log_message: "provider rejected the request transiently; retrying after backoff",
                }
            }),
            Self::Stream(end) => match end {
                StreamEnd::Stopped(StopReason::Stalled) => Some(RetryNotice {
                    cause: RetryCause::IdleStall,
                    limit: policy.stall_retry_limit,
                    idle_secs,
                    backoff_base: policy.backoff_base,
                    log_message: "think phase failed transiently; retrying after backoff",
                }),
                StreamEnd::Failed(ProviderError::Network(_)) => Some(RetryNotice {
                    cause: RetryCause::RequestTimeout,
                    limit: policy.stall_retry_limit,
                    idle_secs,
                    backoff_base: policy.backoff_base,
                    log_message: "think phase failed transiently; retrying after backoff",
                }),
                StreamEnd::Failed(error) => retryable_provider_error_cause(error).map(|cause| {
                    RetryNotice {
                        cause,
                        limit: policy.provider_error_retry_limit,
                        idle_secs,
                        backoff_base: policy.backoff_base,
                        log_message: "think phase failed transiently; retrying after backoff",
                    }
                }),
                StreamEnd::Stopped(_) => None,
                // A guard trip is never routed through the shared budget: the
                // dedicated corrective-retry branch in `think_phase` owns it,
                // and once that budget is spent the trip stays terminal.
                StreamEnd::GuardTripped(_) => None,
            },
        }
    }
}

/// The clocks and counters that identify one provider attempt, so the
/// accumulator and the completion event cannot disagree about which call they
/// belong to.
struct AttemptClock {
    call_seq: u32,
    started_at: std::time::Instant,
    /// Filled by the accumulator on the first non-empty delta: this is how TTFT
    /// is measured without a second pass over the stream.
    first_token_at: Arc<Mutex<Option<std::time::Instant>>>,
}

impl AttemptClock {
    fn start(call_seq: u32) -> Self {
        Self {
            call_seq,
            started_at: std::time::Instant::now(),
            first_token_at: Arc::new(Mutex::new(None)),
        }
    }

    fn first_token(&self) -> Option<std::time::Instant> {
        first_token_taken(&self.first_token_at)
    }

    /// Emit `InferenceCallCompleted` for this attempt. Called exactly once per
    /// attempt on every exit path (success, retry, terminal failure, cancel).
    async fn complete(&self, tx: &EventTx, model: &str, usage: Option<&TokenUsage>, aborted: bool) {
        emit_inference_completed(
            tx,
            self.call_seq,
            model,
            usage,
            self.started_at,
            std::time::Instant::now(),
            self.first_token(),
            aborted,
        )
        .await;
    }
}

/// One drained attempt, before the retry decision is made.
struct ThinkAttempt {
    content: Vec<ContentBlock>,
    end: StreamEnd,
    usage: Option<TokenUsage>,
    frag_leases: Vec<crate::run_budget::BudgetLease>,
    /// Per-channel event/byte counters for this attempt. Used by the
    /// short/long split for `invalid_model_tool_output` and by diagnostics.
    counts: crate::stream_guard::StreamChannelCounts,
}

/// What one attempt hands back to `think_phase`.
enum ConsumeOutcome {
    /// The stream drained. The lease comes back so the caller can release it
    /// explicitly before any backoff sleep (invariant 1).
    Drained(ThinkAttempt, Option<Box<dyn ProviderTurnLease>>),
    /// The provider rejected the request before any stream existed. The lease is
    /// handed back for the same reason: `wait_for_retry` drops it before
    /// sleeping.
    Rejected(ProviderError, Option<Box<dyn ProviderTurnLease>>),
    /// A terminal event is already out (cancel, or a deterministic stream
    /// error).
    Stopped,
}

/// Take one provider turn. `Ok(None)` when no gate is configured, in which case
/// there is nothing to hold.
async fn acquire_provider_turn(
    ctx: &RunContext<'_>,
) -> Result<Option<Box<dyn ProviderTurnLease>>, ThinkOutcome> {
    let Some(gate) = ctx.provider_turn_gate else {
        return Ok(None);
    };
    match tokio::select! {
        lease = gate.acquire() => lease,
        _ = ctx.cancel_token.cancelled() => {
            flush_unconsumed(ctx.tx, ctx.inbox).await;
            let _ = ctx.tx.send(AgentEvent::Cancelled).await;
            return Err(ThinkOutcome::Stopped);
        }
    } {
        Ok(lease) => Ok(Some(lease)),
        Err(error) => {
            let _ = ctx
                .tx
                .send(AgentEvent::Error(AgentError::ProviderTurnAdmission(error)))
                .await;
            Err(ThinkOutcome::Stopped)
        }
    }
}

/// The semantic request for this operation, built exactly once and only after
/// the first provider admission has succeeded: waiting for admission is not
/// "the model operation has started", so a save that lands during that wait
/// must still be honoured.
///
/// 关闭跨轮保留时，剥离**历史轮**的思考块，仅保留最后一条 assistant（当前
/// 工具循环）的——轮内硬保证：本轮的凭证必须回传，否则 Anthropic 的
/// signature 校验会失败。剥离只作用于**请求副本**：session 自身（落盘/展示
/// 的权威）在默认路径下原样保留，故 `preserve_thinking` 为默认 `true` 时
/// 请求体逐字不变（零回归）。
async fn prepare_think_request(
    ctx: &RunContext<'_>,
    state: &mut TurnState,
    pre_iteration: Option<&crate::live_settings::LiveAgentSnapshot>,
) -> Result<ProviderRequest, ThinkOutcome> {
    // Without an admission gate there was no wait between the caller's snapshot
    // and this point, so that snapshot *is* the post-wait read: consulting the
    // source again would only sample the same safe point twice. With a gate,
    // admission may have parked for a long time, so the value must be refreshed
    // here (spec §5.2).
    //
    // A source failure is a controlled, recoverable stop: no request is built
    // from unknown settings, and the caller's lease drops with its own scope.
    let live_snapshot = if ctx.provider_turn_gate.is_some() {
        match ctx.live_settings {
            Some(source) => match source.snapshot() {
                Ok(snapshot) => Some(snapshot),
                Err(error) => {
                    // Same contract as the admission-error path: hand queued
                    // interjections back before reporting, so a controlled stop
                    // never swallows the user's text.
                    flush_unconsumed(ctx.tx, ctx.inbox).await;
                    let _ = ctx
                        .tx
                        .send(AgentEvent::Error(AgentError::LiveSettings(error.code)))
                        .await;
                    return Err(ThinkOutcome::Stopped);
                }
            },
            None => None,
        }
    } else {
        pre_iteration.cloned()
    };
    let effective = merge_static_and_live(ctx.config, live_snapshot.as_ref());
    // Publish what a real request will run with *before* the request is sent.
    // Writing here, not in a getter, is what keeps a consumer from triggering a
    // project-prompt rescan of its own.
    *ctx.effective_config
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = effective.clone();

    // Waiting for admission is not "the iteration has started": a cap lowered
    // during that wait must stop this iteration here, before a request exists.
    // The turn index was already counted by the caller, so this neither adds nor
    // rewinds a turn.
    let turn = state.turn;
    if !persistent_mode_active(ctx.config)
        && let Some(max) = effective.max_turns
        && u64::from(turn) > u64::from(max)
    {
        info!(turn, max, "live max turns reached after admission wait");
        flush_unconsumed(ctx.tx, ctx.inbox).await;
        let _ = ctx
            .tx
            .send(AgentEvent::Done {
                reason: DoneReason::MaxTurns,
            })
            .await;
        return Err(ThinkOutcome::Stopped);
    }

    let mut request_messages = if effective.preserve_thinking {
        state.messages.clone()
    } else {
        crate::thinking::strip_thinking_except_last_assistant(&state.messages)
    };
    // CES Demo only: after a successful file mutation, replace screenshots
    // captured *before* that mutation with an explicit stale-screenshot text
    // placeholder. Runs before projection so evicted images never consume the
    // image quota and the cloned request copy is the only thing touched
    // (`state.messages` / persisted `.jsonl` stay verbatim). The same gate also
    // tail-anchors the ephemeral reply-language reminder on the request copy.
    if effective.is_ces_demo_mode_active() {
        let stale_evicted = crate::image_projection::evict_stale_tool_images(&mut request_messages);
        if stale_evicted > 0 {
            tracing::info!(
                stale_evicted,
                turn,
                "evicted stale tool screenshots after file mutation"
            );
        }
        if let Some(reply_lang) =
            crate::reply_language::inject_reply_language_reminder(&mut request_messages)
        {
            tracing::info!(
                ?reply_lang,
                directive = crate::reply_language::format_language_directive(reply_lang),
                turn,
                "injected CES Demo reply language reminder"
            );
        }
    }
    // 请求体字节闸：网关按**字节**拒绝超限请求（413），而 auto-compact 只按
    // token 触发，长会话里内联图片的 base64 能让两者相差三个数量级。这里只在
    // 请求副本上降级：`session` 与落盘的 `.jsonl` 逐字不变（桌面端按 path 读回
    // 原图渲染，故界面零影响）。
    //
    // 它必须留在 safe point 之内：降级看的是本操作最终的请求副本，若在准入
    // 等待之前算好，等待期间到达的设置保存就会作用到一份已经定型的请求上。
    let budget = effective.request_budget();
    let projected = crate::image_projection::project_with(
        &request_messages,
        &budget.projection_limits(),
        budget.downscaler.as_deref(),
    );
    if projected.step != crate::image_projection::ProjectionStep::AsIs {
        tracing::info!(
            step = ?projected.step,
            bytes_before = projected.bytes_before,
            bytes_after = projected.bytes_after,
            placeheld = projected.placeheld,
            downscaled = projected.downscaled,
            turn,
            "request images projected to fit the body budget"
        );
        // 提示要把**原因**说清：只说「省略了几张」，用户看到图片变少却找不到
        // 理由——「省略」既可能是张数上限，也可能是字节阶梯的去重/缩图/占位。
        // `Trimmed` 是唯一由模型张数上限引起的降级，此时补一句上限值；其余四
        // 级保持原文案逐字不变。
        let cap_note = if projected.step == crate::image_projection::ProjectionStep::Trimmed {
            match budget.max_images {
                Some(cap) => format!("（单请求最多 {cap} 张图片）"),
                None => String::new(),
            }
        } else {
            String::new()
        };
        let _ = ctx.tx.try_send(AgentEvent::Notice {
            level: NoticeLevel::Info,
            text: format!(
                "请求体 {} → {}（省略 {} 张、缩放 {} 张历史图片）{}",
                human_bytes(projected.bytes_before),
                human_bytes(projected.bytes_after),
                projected.placeheld,
                projected.downscaled,
                cap_note
            ),
        });
    }
    // 兜底（阶梯最后一级）：降级到底仍超硬阈值时**不发**，本地说明原因。发出
    // 去只会换来网关的 413，错误信息还远离真正的成因。
    if projected.bytes_after > budget.hard_limit {
        let _ = ctx
            .tx
            .send(AgentEvent::Error(AgentError::RequestTooLarge {
                bytes: projected.bytes_after,
                limit: budget.hard_limit,
            }))
            .await;
        return Err(ThinkOutcome::Stopped);
    }
    let request = ProviderRequest {
        model: effective.model.clone(),
        system: effective.system_prompt.clone(),
        messages: projected.messages,
        tools: visible_tool_schemas(ctx.tools, persistent_mode_active(ctx.config)),
        params: effective.gen_params.clone(),
        request_id: None,
    };
    // Emit a heuristic prefill estimate so the status bar shows activity before
    // the provider returns real usage (OpenAI-compatible APIs only send usage at
    // stream end).
    let prefill_estimate = estimate_prefill_tokens(&request);
    {
        // 本轮发请求前：记下本次估算，并清掉上一轮的实测值。若本轮 provider 不
        // 报 usage，下一轮的判据必须回落到这份估算，而不是被上一轮的旧实测值
        // 遮蔽。
        let mut current = ctx.session.lock().unwrap();
        current.set_last_request_estimate(Some(prefill_estimate));
        current.set_last_input_tokens(None);
        current.set_last_output_tokens(None);
    }
    let _ = ctx
        .tx
        .try_send(AgentEvent::EstimatedPrefill(prefill_estimate));
    Ok(request)
}

/// Outcome of one server-side abort + keep-alive drain attempt, for logging.
///
/// `Skipped` is the non-CES path (`Provider::abort_request` returned `false`):
/// the caller drops the in-flight handle immediately, with zero added wait.
/// `Rejected` means the server answered the abort by failing the in-flight call
/// (its cancellation shape); `Drained` means the original stream reached EOF;
/// `TimedOut` means the drain bound elapsed first and we gave up on the handle.
#[derive(Clone, Copy)]
enum ServerAbortOutcome {
    Skipped,
    Rejected,
    Drained,
    TimedOut,
}

impl ServerAbortOutcome {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Skipped => "skipped",
            Self::Rejected => "rejected",
            Self::Drained => "drained",
            Self::TimedOut => "timed_out",
        }
    }
}

/// Stop path for a cancel that lands while `call_stream` is still awaiting the
/// response headers.
///
/// CES servers cancel a request server-side by id (`X-Request-Id` +
/// `/abort_requests`) and keep the original connection alive until they flush a
/// terminal frame and EOF (~1.0-1.3s in practice). Dropping the call future
/// instead would make the server keep holding its single-concurrency slot. So:
/// ask for the abort, then keep the original future alive and await its answer,
/// silently draining any stream it produces. Everything — including the abort
/// RPC itself — is bounded by `timeout` so a dead server cannot hang Stop.
///
/// A provider that does not support server-side abort returns `false` from
/// `abort_request` and we return immediately: non-CES Stop stays 0ms-extra.
async fn finish_server_abort_during_call<F>(
    provider: &dyn Provider,
    turn: u32,
    request_id: &str,
    mut call_fut: std::pin::Pin<&mut F>,
    timeout: std::time::Duration,
) -> ServerAbortOutcome
where
    F: std::future::Future<Output = Result<BoxStream<'static, ProviderEvent>, ProviderError>>,
{
    let outcome = tokio::time::timeout(timeout, async {
        if !provider.abort_request(request_id).await {
            return ServerAbortOutcome::Skipped;
        }
        match call_fut.as_mut().await {
            Ok(mut stream) => {
                // Drain silently: a cancelled run must emit nothing more.
                while stream.next().await.is_some() {}
                ServerAbortOutcome::Drained
            }
            Err(_) => ServerAbortOutcome::Rejected,
        }
    })
    .await
    .unwrap_or(ServerAbortOutcome::TimedOut);
    info!(
        turn,
        outcome = outcome.as_str(),
        "server-side abort during provider call completed"
    );
    outcome
}

/// Stop path for a cancel that lands while the provider stream is being
/// accumulated: ask the server to cancel by id, then keep the original stream
/// alive and drain it to EOF (bounded by `timeout`), discarding every event so
/// the UI never sees deltas produced after Stop.
///
/// `Skipped` (`abort_request` returned `false`) returns immediately, so
/// non-CES providers pay no extra wait.
async fn finish_server_abort_during_stream(
    provider: &dyn Provider,
    turn: u32,
    request_id: &str,
    stream: &mut BoxStream<'static, ProviderEvent>,
    timeout: std::time::Duration,
) -> ServerAbortOutcome {
    let outcome = tokio::time::timeout(timeout, async {
        if !provider.abort_request(request_id).await {
            return ServerAbortOutcome::Skipped;
        }
        while stream.next().await.is_some() {}
        ServerAbortOutcome::Drained
    })
    .await
    .unwrap_or(ServerAbortOutcome::TimedOut);
    info!(
        turn,
        outcome = outcome.as_str(),
        "server-side abort during stream completed"
    );
    outcome
}

/// Call the provider and drain whatever stream comes back, emitting the
/// per-attempt telemetry exactly once. The retry decision is *not* made here:
/// both failure shapes return to `think_phase`, which owns the shared budget.
async fn consume_think_stream(
    ctx: &RunContext<'_>,
    turn: u32,
    req: &ProviderRequest,
    lease: Option<Box<dyn ProviderTurnLease>>,
    clock: AttemptClock,
    resilience: &crate::stream_guard::StreamResilienceConfig,
) -> ConsumeOutcome {
    let tx = ctx.tx;
    let model = &ctx.config.model;

    // `call_started_at` brackets the provider call only — tool execution later
    // in the loop is a separate clock and must never be folded in here.
    //
    // Every attempt gets its own correlation id: a retry is a new request, and
    // the server-side abort must only ever cancel the request this attempt
    // actually issued.
    let request_id = format!("yi-{}", uuid::Uuid::new_v4());
    let attempt_req = ProviderRequest {
        request_id: Some(request_id.clone()),
        ..req.clone()
    };
    // Pinned so the cancel path can keep the call future alive and await the
    // server's terminal response instead of dropping the in-flight request.
    let call_fut = ctx.provider.call_stream(attempt_req);
    tokio::pin!(call_fut);

    let call_result = tokio::select! {
        result = &mut call_fut => Some(result),
        _ = ctx.cancel_token.cancelled() => None,
    };
    let mut stream = match call_result {
        Some(Ok(stream)) => {
            tracing::info!(
                turn,
                "provider call_stream returned Ok, entering accumulate"
            );
            stream
        }
        Some(Err(error)) => {
            warn!(turn, error = %error, "provider call failed");
            clock.complete(tx, model, None, true).await;
            return ConsumeOutcome::Rejected(error, lease);
        }
        None => {
            // Cancel while the provider request is still in flight (the HTTP
            // response headers have not arrived yet). Real providers await the
            // network here for up to `DEFAULT_TIMEOUT_SECS` (300s), so without
            // this arm a Stop would be swallowed until the call returned. No
            // assistant reply exists yet, so keep the run's user prompt and
            // completed round-trips — same policy as a cancel during THINK.
            info!(turn, "agent loop cancelled during provider call");
            finish_server_abort_during_call(
                ctx.provider.as_ref(),
                turn,
                &request_id,
                call_fut.as_mut(),
                SERVER_ABORT_DRAIN_TIMEOUT,
            )
            .await;
            clock.complete(tx, model, None, true).await;
            abort_run(tx, ctx.inbox, ctx.session).await;
            return ConsumeOutcome::Stopped;
        }
    };

    // The guard is only constructed when the (gate-resolved) snapshot passed in
    // by `think_phase` enables it:
    // the non-CES path pays nothing and cannot trip, keeping legacy behaviour
    // byte-for-byte.
    let mut guard = if resilience.enabled {
        Some(crate::stream_guard::StreamGuard::new(resilience))
    } else {
        None
    };

    let accumulate = tokio::select! {
        result = accumulate_provider_stream(
            &mut stream,
            tx,
            model,
            ctx.config.think_idle_timeout,
            Arc::clone(&clock.first_token_at),
            guard.as_mut(),
        ) => Some(result),
        _ = ctx.cancel_token.cancelled() => None,
    };
    let (outcome, frag_leases) = match accumulate {
        Some(Ok(attempt)) => {
            tracing::info!(
                turn,
                stop_reason = ?attempt.0.end,
                content_blocks = attempt.0.content.len(),
                "accumulate returned Ok"
            );
            attempt
        }
        Some(Err(error)) => {
            warn!(turn, error = %error, "provider stream error");
            clock.complete(tx, model, None, true).await;
            let _ = tx.send(AgentEvent::Error(error)).await;
            return ConsumeOutcome::Stopped;
        }
        None => {
            info!(turn, "agent loop cancelled during think");
            // The accumulator future is gone, so the stream is ours again:
            // ask the server to cancel and drain it silently to EOF (bounded).
            finish_server_abort_during_stream(
                ctx.provider.as_ref(),
                turn,
                &request_id,
                &mut stream,
                SERVER_ABORT_DRAIN_TIMEOUT,
            )
            .await;
            drop(stream);
            clock.complete(tx, model, None, true).await;
            // Cancel during THINK: no assistant reply exists yet, so this keeps
            // the run's user prompt and every completed round-trip.
            abort_run(tx, ctx.inbox, ctx.session).await;
            return ConsumeOutcome::Stopped;
        }
    };

    // Per-channel diagnostics for an abnormal end (guard trip, stall, stream
    // failure). Only under CES demo resilience, so the non-demo path emits no
    // new log lines. A tool-call turn ends with `EndTurn` in this crate (there
    // is no `StopReason::ToolUse` variant), so the clean set matches
    // `clean_completion` below.
    if resilience.enabled
        && !matches!(
            outcome.end,
            StreamEnd::Stopped(
                StopReason::EndTurn
                    | StopReason::MaxTokens
                    | StopReason::StopSequence
                    | StopReason::Other(_)
            )
        )
    {
        tracing::warn!(
            turn,
            request_id = %request_id,
            total_events = outcome.counts.total_events,
            reasoning_events = outcome.counts.reasoning_events,
            text_events = outcome.counts.text_events,
            tool_delta_events = outcome.counts.tool_delta_events,
            other_events = outcome.counts.other_events,
            reasoning_bytes = outcome.counts.reasoning_bytes,
            text_bytes = outcome.counts.text_bytes,
            tool_delta_bytes = outcome.counts.tool_delta_bytes,
            end = ?outcome.end,
            "stream ended abnormally under active stream guard"
        );
    }

    // A guard trip asks the server to cancel the in-flight request *while the
    // reader is still alive*, then drains it to EOF (bounded by
    // `SERVER_ABORT_DRAIN_TIMEOUT`, 3s). Order matters: real providers wrap the
    // stream so its `Drop` deregisters the correlation id from the in-flight
    // tracker, and `dispatch_abort` then finds no wire id and silently skips
    // `POST /abort_requests` — the runaway generation would never be cancelled.
    // Mirrors the cancel path above, which uses the same helper, and lets a
    // single-concurrency backend free its slot before the corrective retry.
    if let StreamEnd::GuardTripped(_) = &outcome.end {
        let outcome = finish_server_abort_during_stream(
            ctx.provider.as_ref(),
            turn,
            &request_id,
            &mut stream,
            SERVER_ABORT_DRAIN_TIMEOUT,
        )
        .await;
        drop(stream);
        tracing::warn!(
            turn,
            request_id = %request_id,
            dispatched = !matches!(outcome, ServerAbortOutcome::Skipped),
            outcome = outcome.as_str(),
            "stream guard tripped; server_abort triggered"
        );
    }

    // The call is over the moment the stream is drained. A `Failed` end or a
    // synthesized stall did not complete the request, so it is reported as
    // aborted; a real stop reason is a clean completion. Emitted before the
    // retry decision so every attempt is accounted for exactly once (retry,
    // terminal failure and success all pass here).
    let clean_completion = matches!(
        outcome.end,
        StreamEnd::Stopped(
            StopReason::EndTurn
                | StopReason::MaxTokens
                | StopReason::StopSequence
                | StopReason::Other(_)
        )
    );
    clock
        .complete(tx, model, outcome.usage.as_ref(), !clean_completion)
        .await;

    ConsumeOutcome::Drained(
        ThinkAttempt {
            content: outcome.content,
            end: outcome.end,
            usage: outcome.usage,
            frag_leases,
            counts: outcome.counts,
        },
        lease,
    )
}

/// Decide whether one transient failure gets another attempt, and take the
/// backoff when it does.
///
/// This is the single place the retry budget is spent: a request rejection, a
/// stall and a mid-stream transport break all funnel through here, so the two
/// failure points cannot drift.
async fn handle_think_retry(
    ctx: &RunContext<'_>,
    turn: u32,
    failure: ThinkFailure<'_>,
    lease: Option<Box<dyn ProviderTurnLease>>,
    stall_retries: &mut u16,
    policy: &RetryPolicy,
) -> RetryDecision {
    let Some(notice) = failure.retry_notice(policy) else {
        return RetryDecision::GiveUp;
    };
    if *stall_retries >= notice.limit {
        return RetryDecision::GiveUp;
    }
    match wait_for_retry(ctx, turn, stall_retries, notice, lease).await {
        RetryWait::Retry => RetryDecision::Retry,
        RetryWait::Stopped => RetryDecision::Stopped,
    }
}

/// Extra messages appended to the clone of the frozen operation for one retry
/// attempt only. Never persisted to `state` / `session` and never emitted as an
/// event.
#[derive(Clone)]
enum EphemeralSuffix {
    /// A single user corrective nudge (stream resilience).
    UserNudge(String),
    /// The uncommitted assistant reply that preceded the nudge (dangling
    /// promise retry), so the provider sees the reply it is being corrected on.
    AssistantThenUserNudge {
        assistant: Vec<ContentBlock>,
        nudge: String,
    },
}

impl EphemeralSuffix {
    /// Append the suffix to a message list that is already a request copy.
    fn append_to(&self, messages: &mut Vec<Message>) {
        match self {
            Self::UserNudge(nudge) => messages.push(Message::user(nudge.clone())),
            Self::AssistantThenUserNudge { assistant, nudge } => {
                messages.push(Message::assistant(assistant.clone()));
                messages.push(Message::user(nudge.clone()));
            }
        }
    }
}

/// Per-attempt overrides applied to a clone of the frozen operation snapshot.
///
/// Every field is request-copy-only: `state.messages`, `ctx.session` and the
/// emitted events are never touched. When no override is active
/// ([`Self::is_noop`]) the caller reuses the frozen snapshot directly and no
/// clone is made at all.
struct AttemptOverrides<'a> {
    ephemeral_suffix: Option<&'a EphemeralSuffix>,
    soft_budget_reminder: Option<&'a str>,
    lower_reasoning_effort: bool,
    loadshed_level: u8,
}

impl AttemptOverrides<'_> {
    /// True when this attempt is byte-identical to the frozen snapshot.
    fn is_noop(&self) -> bool {
        self.ephemeral_suffix.is_none()
            && self.soft_budget_reminder.is_none()
            && !self.lower_reasoning_effort
            && self.loadshed_level == 0
    }

    /// Clone `req` and apply every override, in the one order that composes:
    /// shed context first (the tail reminder must anchor on the final message
    /// list), then the parameter step-down, then the trailing reminder merge.
    fn apply_to(&self, req: &ProviderRequest) -> ProviderRequest {
        let mut cloned = req.clone();
        if self.loadshed_level > 0 {
            cloned.messages = crate::ces_demo_loadshed::shed_messages_for_inference_retry(
                &cloned.messages,
                self.loadshed_level,
            )
            .0;
        }
        if self.lower_reasoning_effort
            && let Some(effort) = cloned.params.reasoning_effort.as_mut()
            && !effort.eq_ignore_ascii_case("low")
        {
            *effort = "low".to_string();
        }
        if let Some(suffix) = self.ephemeral_suffix {
            suffix.append_to(&mut cloned.messages);
        }
        if let Some(reminder) = self.soft_budget_reminder {
            append_ephemeral_tail_text(&mut cloned.messages, reminder);
        }
        cloned
    }
}

/// Merge ephemeral `text` into the tail of a request copy without ever
/// producing two consecutive `Role::User` messages: a `Role::User` tail (the
/// prompt itself, or a nudge the suffix just appended) absorbs the text into
/// its last text block, any other tail gets its own trailing `Message::user`.
fn append_ephemeral_tail_text(messages: &mut Vec<Message>, text: &str) {
    match messages.last_mut() {
        Some(tail) if tail.role == Role::User => {
            match tail.content.iter_mut().rev().find_map(|block| match block {
                ContentBlock::Text(existing) => Some(existing),
                _ => None,
            }) {
                Some(existing) => {
                    existing.push_str("\n\n");
                    existing.push_str(text);
                }
                None => tail.content.push(ContentBlock::Text(text.to_string())),
            }
        }
        _ => messages.push(Message::user(text)),
    }
}

/// CES Demo only: after a retry has been granted for a server-side
/// `oellm runtime failed: inference_failed` error, raise the load-shedding
/// level so the next attempt sends a progressively lighter copy of the frozen
/// operation. Logs the statistics the shedder produces for the outbound
/// request messages (`req.messages`), the base the next attempt sheds.
/// Env-gated by `ces_demo_gate_on`; a no-op otherwise.
fn escalate_inference_loadshed(
    ces_demo_gate_on: bool,
    messages: &[Message],
    inference_loadshed_level: &mut u8,
    turn: u32,
    error: &ProviderError,
) {
    if !ces_demo_gate_on || !crate::ces_demo_loadshed::is_oellm_inference_failed(error) {
        return;
    }
    *inference_loadshed_level = inference_loadshed_level.saturating_add(1);
    let (_, stats) = crate::ces_demo_loadshed::shed_messages_for_inference_retry(
        messages,
        *inference_loadshed_level,
    );
    tracing::warn!(
        level = stats.level,
        messages_before = stats.messages_before,
        messages_after = stats.messages_after,
        bytes_before = stats.bytes_before,
        bytes_after = stats.bytes_after,
        turn,
        "oellm inference_failed rejected the request; retrying with a load-shed context"
    );
}

/// 1. THINK
///
/// The attempt loop. Three invariants hold here and are pinned by
/// `agent_shares_one_retry_budget_across_stall_and_timeout` and the live-settings
/// tests:
///
/// 1. the turn lease is released before any backoff sleep;
/// 2. `operation` is built once, after the first admission, and every transport
///    retry reuses that same snapshot (a retry resends the original semantic
///    request, it does not rebuild the prompt);
/// 3. every transient failure — stream stall, request deadline, outright
///    rejection — consumes the same `stall_retries` budget, so the worst case
///    inside one turn stays bounded by a single limit rather than two.
async fn think_phase(
    ctx: &RunContext<'_>,
    state: &mut TurnState,
    pre_iteration: Option<&crate::live_settings::LiveAgentSnapshot>,
) -> ThinkOutcome {
    let policy = ctx.config.retry_policy();
    let turn = state.turn;
    let mut operation: Option<ProviderRequest> = None;
    let mut stall_retries: u16 = 0;
    // `worker_recovering` (gateway 503 / SSE code) has its own budget so a
    // restarting worker never burns the shared stall/provider-error retries.
    let mut worker_recovering_retries: u16 = 0;
    let mut worker_recovering_waited = std::time::Duration::ZERO;
    // Time-resilience corrective retries (guard trip / malformed tool output).
    let mut corrective_retries: u16 = 0;
    // A short `invalid_model_tool_output` stream gets one plain retry before
    // switching to the ephemeral nudge.
    let mut short_tool_output_plain_retried = false;
    // CES Demo dangling-promise retry budget: max 1 per turn.
    let mut dangling_promise_retries: u32 = 0;
    // Appended to the *request copy* only; never enters `state` / `session`.
    let mut ephemeral_suffix: Option<EphemeralSuffix> = None;
    // A pure-reasoning guard trip steps `reasoning_effort` down to "low" for
    // every following attempt of this operation (request copy only).
    let mut lower_reasoning_effort = false;
    // CES Demo progressive load-shedding: 0 = send the frozen snapshot as is,
    // 1..=3 = shed old tool payloads / prune history / minimal tail.
    let mut inference_loadshed_level: u8 = 0;

    let attempt = loop {
        // One admission per attempt. Attempt 1 therefore takes exactly one lease
        // (it is not acquired a second time just to build the request).
        let provider_turn_lease = match acquire_provider_turn(ctx).await {
            Ok(lease) => lease,
            Err(outcome) => return outcome,
        };

        // Safe point: admission above has completed for this operation, so a
        // settings save that raced the wait is visible here.
        if operation.is_none() {
            match prepare_think_request(ctx, state, pre_iteration).await {
                Ok(request) => operation = Some(request),
                Err(outcome) => return outcome,
            }
        }
        let req = operation
            .as_ref()
            .expect("operation snapshot is built after the first admission");

        // The ephemeral suffix, the CES Demo soft-budget reminder, the effort
        // step-down and the load-shed context are applied to a clone of the
        // frozen operation for this attempt only: `state` and `session` are
        // never modified and no user-message event is ever emitted for them.
        // With no override active the original snapshot is used directly (no
        // clone).
        let ces_demo_gate_on = ctx
            .effective_config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_ces_demo_mode_active();
        let soft_budget_reminder = if ces_demo_gate_on {
            crate::ces_demo_budget::build_soft_budget_reminder(turn, state.visual_qa_rounds)
        } else {
            None
        };
        let overrides = AttemptOverrides {
            ephemeral_suffix: ephemeral_suffix.as_ref(),
            soft_budget_reminder: soft_budget_reminder.as_deref(),
            lower_reasoning_effort,
            loadshed_level: inference_loadshed_level,
        };
        let built_attempt = (!overrides.is_noop()).then(|| overrides.apply_to(req));
        let request_for_attempt = built_attempt.as_ref().unwrap_or(req);

        state.call_seq = state.call_seq.saturating_add(1);
        let call_seq = state.call_seq;
        // Telemetry is dev-only information: it must never be able to cancel a
        // managed run the way a full-queue `try_send` would. The start event is
        // queued before the clock starts, so queue wait never inflates TTFT.
        let _ = ctx
            .tx
            .send(AgentEvent::InferenceCallStarted {
                call_seq,
                model: ctx.config.model.clone(),
                prefill_est: estimate_prefill_tokens(request_for_attempt),
            })
            .await;
        let clock = AttemptClock::start(call_seq);
        // Sample the resilience snapshot exactly once per attempt: a live gate
        // may have flipped since the last attempt, but the guard built inside
        // `consume_think_stream` and the retry decision below must agree. A
        // second read could see a different value and leave a `GuardTripped`
        // end with no corrective-retry branch to handle it.
        let resilience = ctx.config.effective_stream_resilience();

        let attempt = match consume_think_stream(
            ctx,
            turn,
            request_for_attempt,
            provider_turn_lease,
            clock,
            &resilience,
        )
        .await
        {
            ConsumeOutcome::Drained(attempt, lease) => {
                // Release the turn lease before sleeping: a retry backoff must
                // not hold provider capacity. The retry takes a fresh lease but
                // keeps the original operation snapshot.
                drop(lease);

                // 1. `worker_recovering`: dedicated budget (count + cumulative
                //    wait cap), never touches `stall_retries`.
                if let StreamEnd::Failed(ProviderError::WorkerRecovering {
                    retry_after_secs, ..
                }) = &attempt.end
                    && let Some(delay) = worker_recovering_next_delay(
                        worker_recovering_retries.saturating_add(1),
                        policy.worker_recovering_retries,
                        worker_recovering_waited,
                        &policy.worker_recovering_backoff_secs,
                        policy.worker_recovering_max_delay_secs,
                        policy.worker_recovering_max_total_wait_secs,
                        *retry_after_secs,
                        worker_recovering_jitter(),
                    )
                {
                    worker_recovering_retries += 1;
                    match wait_for_worker_recovering(
                        ctx,
                        turn,
                        worker_recovering_retries,
                        delay,
                        worker_recovering_waited,
                        *retry_after_secs,
                        &policy,
                    )
                    .await
                    {
                        RetryWait::Retry => {
                            worker_recovering_waited =
                                worker_recovering_waited.saturating_add(delay);
                            continue;
                        }
                        RetryWait::Stopped => return ThinkOutcome::Stopped,
                    }
                }

                // 2. Invalid model tool output: a short stream (< threshold)
                //    gets exactly one plain retry through the shared budget
                //    (no nudge); anything longer — or a second short failure —
                //    goes straight to the corrective branch.
                let invalid_tool_output = resilience.enabled
                    && matches!(
                        attempt.end,
                        StreamEnd::Failed(ProviderError::InvalidModelToolOutput(_))
                    );
                let short_plain_retry = invalid_tool_output
                    && attempt.counts.total_events < resilience.short_stream_event_threshold
                    && !short_tool_output_plain_retried;
                if short_plain_retry {
                    short_tool_output_plain_retried = true;
                } else if resilience.enabled
                    && (matches!(attempt.end, StreamEnd::GuardTripped(_)) || invalid_tool_output)
                {
                    // 3. Ephemeral corrective retry: a guard trip, a long
                    //    invalid-tool-output stream, or a second short one.
                    if corrective_retries < resilience.max_corrective_retries {
                        corrective_retries += 1;
                        // A pure-reasoning trip (the reasoning-only event cap
                        // or a reasoning repetition loop) gets the shorter,
                        // reasoning-specific nudge plus a one-shot effort
                        // step-down; every other guard trip keeps the generic
                        // corrective nudge.
                        let reasoning_trip = matches!(
                            &attempt.end,
                            StreamEnd::GuardTripped(
                                crate::stream_guard::StreamGuardTrip::MaxReasoningEventsExceeded { .. }
                                    | crate::stream_guard::StreamGuardTrip::RepetitionLoop {
                                        channel: crate::stream_guard::StreamGuardChannel::Reasoning,
                                        ..
                                    }
                            )
                        );
                        if reasoning_trip {
                            lower_reasoning_effort = true;
                        }
                        let nudge = if reasoning_trip {
                            REASONING_RECOVERY_NUDGE_TEXT
                        } else {
                            CORRECTIVE_NUDGE_TEXT
                        };
                        ephemeral_suffix = Some(EphemeralSuffix::UserNudge(nudge.to_string()));
                        match wait_for_corrective_retry(
                            ctx,
                            turn,
                            corrective_retries,
                            resilience.max_corrective_retries,
                        )
                        .await
                        {
                            RetryWait::Retry => continue,
                            RetryWait::Stopped => return ThinkOutcome::Stopped,
                        }
                    }
                    // Corrective budget spent: abandon the attempt so the
                    // terminal error path reports it (never a silent extra
                    // plain retry through the shared budget).
                    break attempt;
                }

                // 4. Dangling-promise EndTurn (CES Demo only): a tool-less
                //    reply that reads like an unexecuted next-step promise
                //    would end the turn prematurely. Retry exactly once per
                //    turn, carrying the uncommitted reply plus an ephemeral
                //    nudge on the request copy only; a second EndTurn commits
                //    normally.
                let ces_demo_active =
                    matches!(attempt.end, StreamEnd::Stopped(StopReason::EndTurn))
                        && ctx
                            .effective_config
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .is_ces_demo_mode_active();
                if ces_demo_active
                    && dangling_promise_retries < 1
                    && crate::dangling_promise::is_dangling_promise_content(&attempt.content)
                {
                    dangling_promise_retries += 1;
                    tracing::warn!(
                        turn,
                        call_seq,
                        "detected dangling-promise EndTurn without tool calls; retrying with ephemeral nudge"
                    );
                    ephemeral_suffix = Some(EphemeralSuffix::AssistantThenUserNudge {
                        assistant: attempt.content.clone(),
                        nudge: crate::dangling_promise::DANGLING_PROMISE_NUDGE_TEXT.to_string(),
                    });
                    continue;
                }

                match handle_think_retry(
                    ctx,
                    turn,
                    ThinkFailure::Stream(&attempt.end),
                    None,
                    &mut stall_retries,
                    &policy,
                )
                .await
                {
                    RetryDecision::Retry => {
                        if let StreamEnd::Failed(error) = &attempt.end {
                            escalate_inference_loadshed(
                                ces_demo_gate_on,
                                &req.messages,
                                &mut inference_loadshed_level,
                                turn,
                                error,
                            );
                        }
                        continue;
                    }
                    // Cancelled during the backoff: the terminal event is out.
                    RetryDecision::Stopped => return ThinkOutcome::Stopped,
                    RetryDecision::GiveUp => attempt,
                }
            }
            ConsumeOutcome::Rejected(error, lease) => {
                if let ProviderError::WorkerRecovering {
                    retry_after_secs, ..
                } = &error
                    && let Some(delay) = worker_recovering_next_delay(
                        worker_recovering_retries.saturating_add(1),
                        policy.worker_recovering_retries,
                        worker_recovering_waited,
                        &policy.worker_recovering_backoff_secs,
                        policy.worker_recovering_max_delay_secs,
                        policy.worker_recovering_max_total_wait_secs,
                        *retry_after_secs,
                        worker_recovering_jitter(),
                    )
                {
                    drop(lease);
                    worker_recovering_retries += 1;
                    match wait_for_worker_recovering(
                        ctx,
                        turn,
                        worker_recovering_retries,
                        delay,
                        worker_recovering_waited,
                        *retry_after_secs,
                        &policy,
                    )
                    .await
                    {
                        RetryWait::Retry => {
                            worker_recovering_waited =
                                worker_recovering_waited.saturating_add(delay);
                            continue;
                        }
                        RetryWait::Stopped => return ThinkOutcome::Stopped,
                    }
                }
                match handle_think_retry(
                    ctx,
                    turn,
                    ThinkFailure::Rejected(&error),
                    lease,
                    &mut stall_retries,
                    &policy,
                )
                .await
                {
                    RetryDecision::Retry => {
                        escalate_inference_loadshed(
                            ces_demo_gate_on,
                            &req.messages,
                            &mut inference_loadshed_level,
                            turn,
                            &error,
                        );
                        continue;
                    }
                    // Cancelled (or receiver gone) during the backoff: the
                    // terminal event is already out, so reporting the rejection
                    // too would contradict it.
                    RetryDecision::Stopped => return ThinkOutcome::Stopped,
                    // Not retryable, or the budget was exhausted.
                    RetryDecision::GiveUp => {
                        let _ = ctx
                            .tx
                            .send(AgentEvent::Error(AgentError::Provider(error)))
                            .await;
                        return ThinkOutcome::Stopped;
                    }
                }
            }
            ConsumeOutcome::Stopped => return ThinkOutcome::Stopped,
        };

        break attempt;
    };
    commit_think_attempt(ctx, state, attempt, stall_retries).await
}

/// Finish one drained attempt: publish usage, refuse to commit a partial
/// failure, charge and store the assistant message, then translate the stop
/// reason into the next control step.
///
/// Split out of `think_phase` so the attempt loop reads as the loop it is: the
/// retry invariants live above, the transcript rules live here.
async fn commit_think_attempt(
    ctx: &RunContext<'_>,
    state: &mut TurnState,
    attempt: ThinkAttempt,
    stall_retries: u16,
) -> ThinkOutcome {
    let ThinkAttempt {
        content,
        end,
        usage,
        frag_leases,
        counts: _,
    } = attempt;
    let turn = state.turn;
    if let Some(usage) = usage {
        let mut current = ctx.session.lock().unwrap();
        current.set_last_input_tokens(Some(usage.prompt_total_tokens()));
        current.set_last_output_tokens(Some(usage.output_tokens));
    }

    // Log the full accumulated response content at debug level (never repeats
    // across turns).
    debug!(turn, content = ?content, "think: response");

    // A failure discovered inside the stream is terminal once the retry budget
    // is spent (or if it was never retryable). This must be handled *before* any
    // commit: a stream can end mid-tool-call, leaving an unpaired `tool_use`
    // that would make the next provider request invalid, and a failed
    // `thinking` block would be replayed without its credential.
    //
    // A request deadline keeps its established `Done::Interrupted` wording
    // (emitted in the stop-reason match below); every other failure surfaces the
    // original `ProviderError` exactly once.
    if let StreamEnd::Failed(error) = &end
        && !matches!(error, ProviderError::Network(_))
    {
        let _ = ctx
            .tx
            .send(AgentEvent::Error(AgentError::Provider(error.clone())))
            .await;
        return ThinkOutcome::Stopped;
    }

    // A guard trip that reaches the commit step has spent its corrective
    // retry budget (the branch in `think_phase` owns the retries): it is
    // terminal and, like any other failed stream, its partial must not be
    // committed to the session.
    if let StreamEnd::GuardTripped(trip) = &end {
        let _ = ctx
            .tx
            .send(AgentEvent::Error(AgentError::Provider(
                ProviderError::Stream(format!("stream guard tripped: {trip:?}")),
            )))
            .await;
        return ThinkOutcome::Stopped;
    }

    // An exhausted transient failure is terminal and its partial must NOT enter
    // the session. This covers a stalled stream and *any* `Failed` end (timeout,
    // connection break, server/rate-limit failure mid-stream).
    let exhausted_stall = matches!(end, StreamEnd::Stopped(StopReason::Stalled));
    let stream_failed = matches!(end, StreamEnd::Failed(_));
    if !exhausted_stall && !stream_failed {
        // The committed message is charged as a whole (serialized envelope
        // included) *before* it enters the session. The in-flight fragment
        // leases are then released: they stood in for exactly this content while
        // it was still being accumulated, so keeping both would charge the same
        // bytes twice.
        let message = Message::assistant(content.clone());
        if let Some(budget) = ctx.tx.payload_budget() {
            let size = crate::run_budget::measure_message_size(&message);
            let text = budget.reserve_text(size.text_bytes).and_then(|lease| {
                budget
                    .reserve_binary(size.binary_bytes)
                    .map(|binary| (lease, binary))
            });
            match text {
                Ok((text_lease, binary_lease)) => {
                    state.payload_leases.push(text_lease);
                    state.payload_leases.push(binary_lease);
                }
                Err(error) => {
                    let _ = ctx
                        .tx
                        .send(AgentEvent::Error(AgentError::Budget(error)))
                        .await;
                    return ThinkOutcome::Stopped;
                }
            }
        }
        drop(frag_leases);
        state.messages.push(message.clone());
        ctx.session.lock().unwrap().push(message);
    }

    let stop_reason = match end {
        StreamEnd::Stopped(reason) => reason,
        StreamEnd::Failed(ProviderError::Network(_)) => {
            flush_unconsumed(ctx.tx, ctx.inbox).await;
            let _ = ctx
                .tx
                .send(AgentEvent::Done {
                    reason: DoneReason::Interrupted {
                        reason: format!("request timeout after {stall_retries} retries"),
                    },
                })
                .await;
            return ThinkOutcome::Stopped;
        }
        // Any other failure was already reported as a terminal Error above.
        StreamEnd::Failed(_) => return ThinkOutcome::Stopped,
        // A trip that reached here was already reported as a terminal Error
        // above (its corrective budget is spent).
        StreamEnd::GuardTripped(_) => return ThinkOutcome::Stopped,
    };

    match stop_reason {
        StopReason::Stalled => {
            flush_unconsumed(ctx.tx, ctx.inbox).await;
            let _ = ctx
                .tx
                .send(AgentEvent::Done {
                    reason: DoneReason::Interrupted {
                        reason: format!("idle timeout after {stall_retries} retries"),
                    },
                })
                .await;
            return ThinkOutcome::Stopped;
        }
        StopReason::EndTurn => {}
        StopReason::MaxTokens => {
            state
                .messages
                .push(Message::user(CONTINUE_AFTER_TRUNCATION));
            ctx.session
                .lock()
                .unwrap()
                .push(Message::user(CONTINUE_AFTER_TRUNCATION));
            return ThinkOutcome::RestartTurn;
        }
        StopReason::StopSequence => {
            flush_unconsumed(ctx.tx, ctx.inbox).await;
            let _ = ctx
                .tx
                .send(AgentEvent::Done {
                    reason: DoneReason::Interrupted {
                        reason: "stop sequence".into(),
                    },
                })
                .await;
            return ThinkOutcome::Stopped;
        }
        StopReason::Other(reason) => {
            flush_unconsumed(ctx.tx, ctx.inbox).await;
            let _ = ctx
                .tx
                .send(AgentEvent::Done {
                    reason: DoneReason::Interrupted { reason },
                })
                .await;
            return ThinkOutcome::Stopped;
        }
    }
    ThinkOutcome::Content(content)
}

/// What one ACT pass produced. `results` keeps `join_all`'s `Option` on
/// purpose: `None` means the event channel was gone, so that tool's outcome is
/// unknown and must not enter the transcript — flattening it here would make
/// "channel closed" indistinguishable from "tool failed".
struct ActOutcome {
    results: Vec<(String, Option<ToolResult>)>,
    denied: Vec<(String, ToolResult)>,
}

async fn act_phase(
    ctx: &RunContext<'_>,
    state: &TurnState,
    tool_uses: Vec<(String, String, Value)>,
) -> Option<ActOutcome> {
    let tx = ctx.tx;
    let inbox = ctx.inbox;
    let session = ctx.session;
    let tools = ctx.tools;
    let cancel_token = ctx.cancel_token;
    let permission_checker = ctx.permission_checker;
    let decision_rx = ctx.decision_rx;
    let tool_call_tokens = ctx.tool_call_tokens;
    let children = ctx.children;
    let turn = state.turn;
    // 3. ACT - permission check + parallel execution
    info!(turn, tool_count = tool_uses.len(), tools = ?tool_uses.iter().map(|(_, n, _)| n.as_str()).collect::<Vec<_>>(), "act: executing tools");

    // 权限检查阶段: 在并行执行前逐个检查,过滤被拒绝的工具
    let mut checked_uses: Vec<(String, String, Value)> = Vec::new();
    let mut denied_results: Vec<(String, ToolResult)> = Vec::new();
    for (id, name, input) in tool_uses {
        if let Some(checker) = &permission_checker {
            let check_result = checker.check(&name, &input);
            match check_result {
                crate::permission::CheckResult::Allow => {
                    checked_uses.push((id, name, input));
                }
                crate::permission::CheckResult::Deny => {
                    let _ = tx
                        .send(AgentEvent::ToolResult {
                            id: id.clone(),
                            result: ToolResult::error("permission denied"),
                        })
                        .await;
                    denied_results.push((id.clone(), ToolResult::error("permission denied")));
                }
                crate::permission::CheckResult::NeedConfirm(req) => {
                    if let Some(decision_rx) = &decision_rx {
                        let id_clone = id.clone();
                        match handle_confirmation(
                            tx,
                            checker,
                            decision_rx,
                            cancel_token,
                            id,
                            name,
                            input,
                            req,
                            "user denied",
                        )
                        .await
                        {
                            Some((id, name, input)) => checked_uses.push((id, name, input)),
                            None => {
                                denied_results.push((id_clone, ToolResult::error("user denied")))
                            }
                        }
                    } else {
                        // No decision channel - deny by default
                        let _ = tx
                            .send(AgentEvent::ToolResult {
                                id: id.clone(),
                                result: ToolResult::error(
                                    "permission required but no decision channel",
                                ),
                            })
                            .await;
                        denied_results.push((
                            id.clone(),
                            ToolResult::error("permission required but no decision channel"),
                        ));
                    }
                }
                crate::permission::CheckResult::Blacklisted(req) => {
                    // 黑名单是硬红线:不可通过 Allow once / Always allow 绕过,
                    // 因此不走确认流程。这里仍先发 ToolCall,让 TUI 能渲染出
                    // 这次被拒的调用;否则拒绝会变成静默,用户会误以为命令已执行。
                    let reason = match &req.kind {
                        crate::permission::PermissionKind::Blacklisted(reason) => reason.clone(),
                        _ => "blacklisted command".to_string(),
                    };
                    let message = format!("blocked by safety filter: {reason}");
                    let _ = tx
                        .send(AgentEvent::ToolCall {
                            id: id.clone(),
                            name: name.clone(),
                            input: input.clone(),
                        })
                        .await;
                    let _ = tx
                        .send(AgentEvent::ToolResult {
                            id: id.clone(),
                            result: ToolResult::error(message.clone()),
                        })
                        .await;
                    denied_results.push((id.clone(), ToolResult::error(message)));
                }
            }
        } else {
            // No permission checker - allow all (backward compatible)
            checked_uses.push((id, name, input));
        }
    }

    // Publish a kill token per call of this batch before racing them, and
    // drop ids left over from the previous round. Done here (not after
    // `Checker 3`) so the registration and the execution are adjacent: a
    // kill can never land on a call the run loop has stopped waiting for —
    // that would orphan the token and leave the command running.
    {
        let mut tokens = tool_call_tokens.lock().unwrap();
        tokens.clear();
        for (id, _, _) in &checked_uses {
            tokens.insert(id.clone(), CancellationToken::new());
        }
    }
    let futures: Vec<_> = checked_uses
        .iter()
        .map(|(id, name, input)| {
            let tools = tools.clone();
            let tx = tx.clone();
            let tool_calls = tool_call_tokens.clone();
            async move {
                info!(input = %input, "tool call start");

                if tx
                    .send(AgentEvent::ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        input: input.clone(),
                    })
                    .await
                    .is_err()
                {
                    return (id.clone(), None);
                }

                let tool = match tools.get(name) {
                    Some(t) => t,
                    None => {
                        let result = ToolResult::error(format!("tool not found: {}", name));
                        let _ = tx
                            .send(AgentEvent::ToolResult {
                                id: id.clone(),
                                result: result.clone(),
                            })
                            .await;
                        return (id.clone(), Some(result));
                    }
                };

                // Set up streaming channel + forwarder
                let (event_tx, mut event_rx) = mpsc::channel::<ToolEvent>(64);
                let fwd_tx = tx.clone();
                let fwd_id = id.clone();
                children.spawn(async move {
                    while let Some(ev) = event_rx.recv().await {
                        let agent_ev = match ev {
                            ToolEvent::OutputDelta { stream, text } => {
                                AgentEvent::ToolOutputDelta {
                                    id: fwd_id.clone(),
                                    stream,
                                    text,
                                }
                            }
                            ToolEvent::Exit { code } => AgentEvent::ToolExit {
                                id: fwd_id.clone(),
                                code,
                            },
                            ToolEvent::Timeout => AgentEvent::ToolTimeout { id: fwd_id.clone() },
                            ToolEvent::Truncated { .. } => continue,
                            ToolEvent::SleepStarted { seconds, reason } => {
                                AgentEvent::SleepStarted {
                                    call_id: fwd_id.clone(),
                                    seconds,
                                    reason,
                                }
                            }
                            ToolEvent::SleepEnded {
                                elapsed_seconds,
                                reason,
                                woken_by_user,
                            } => AgentEvent::SleepEnded {
                                call_id: fwd_id.clone(),
                                elapsed_seconds,
                                reason,
                                woken_by_user,
                            },
                        };
                        let _ = fwd_tx.send(agent_ev).await;
                    }
                });

                // Race the call against its own kill token. Dropping the
                // `call_stream` future is what reaps a spawned process
                // group, so this is a real kill, not just a stopped wait.
                let call_token = tool_calls
                    .lock()
                    .unwrap()
                    .get(id.as_str())
                    .cloned()
                    .unwrap_or_default();
                // Telemetry: this clock starts after approval and covers the
                // tool's own runtime only. A user kill still reports the time
                // actually spent; approval waiting is deliberately excluded.
                let tool_started_at = std::time::Instant::now();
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
                        info!(tool = %name, "tool call killed by the user");
                        let _ = tx
                            .send(AgentEvent::ToolExit { id: id.clone(), code: None })
                            .await;
                        ToolResult::error(
                            "killed by the user before it finished; its output is incomplete",
                        )
                    }
                };

                info!(is_error = result.is_error, "tool call done");

                let _ = tx
                    .send(AgentEvent::ToolCallTiming {
                        id: id.clone(),
                        name: name.clone(),
                        duration_ms: tool_started_at
                            .elapsed()
                            .as_millis()
                            .try_into()
                            .unwrap_or(u64::MAX),
                    })
                    .await;

                // Retire the token: a kill request arriving after this point
                // must be reported as "nothing to kill", not silently
                // accepted against a finished call.
                tool_calls.lock().unwrap().remove(id.as_str());

                if tx
                    .send(AgentEvent::ToolResult {
                        id: id.clone(),
                        result: result.clone(),
                    })
                    .await
                    .is_err()
                {
                    return (id.clone(), None);
                }

                (id.clone(), Some(result))
            }
            .instrument(info_span!("tool", name = %name, id = %id))
        })
        .collect();

    // Check 3: ACT 中 — select! between join_all and cancel
    let results = tokio::select! {
        r = futures::future::join_all(futures) => r,
        _ = cancel_token.cancelled() => {
            info!(turn, "agent loop cancelled during act");
            // Cancel during ACT: the session holds this run's user prompt,
            // every completed round-trip, and a trailing assistant(tool_use)
            // whose results were never observed. Dropping that last message
            // keeps the transcript valid (no unpaired tool_use) while
            // preserving the completed work.
            abort_run(tx, inbox, session).await;
            return None;
        }
    };
    Some(ActOutcome {
        results,
        denied: denied_results,
    })
}

/// Feed tool results back into the transcript in tool_use order.
#[allow(clippy::needless_pass_by_value)]
fn observe_phase(
    messages: &mut Vec<Message>,
    session: &Arc<Mutex<Session>>,
    results: Vec<(String, Option<ToolResult>)>,
    denied: Vec<(String, ToolResult)>,
    budget: Option<&Arc<crate::run_budget::RunBudget>>,
    payload_leases: &mut Vec<crate::run_budget::BudgetLease>,
) -> Result<(), crate::run_budget::BudgetExceeded> {
    // 4. OBSERVE - feed results back in tool_use_id order
    let mut tool_results: Vec<ContentBlock> = results
        .into_iter()
        .filter_map(|(id, result)| {
            result.map(|r| ContentBlock::ToolResult {
                tool_use_id: id,
                content: r.content,
                is_error: r.is_error,
            })
        })
        .collect();
    // Add denied tool results so LLM sees them
    for (id, result) in denied {
        tool_results.push(ContentBlock::ToolResult {
            tool_use_id: id,
            content: result.content,
            is_error: result.is_error,
        });
    }
    let tool_results_msg = Message::tool_results(tool_results);
    // Charge before the results enter the session: a tool output is exactly the
    // kind of unbounded payload the side budget exists to stop (§5.3).
    if let Some(budget) = budget {
        let size = crate::run_budget::measure_message_size(&tool_results_msg);
        let text_lease = budget.reserve_text(size.text_bytes)?;
        let binary_lease = budget.reserve_binary(size.binary_bytes)?;
        payload_leases.push(text_lease);
        payload_leases.push(binary_lease);
    }
    messages.push(tool_results_msg.clone());
    session.lock().unwrap().push(tool_results_msg);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_loop(
    tx: EventTx,
    provider: Arc<dyn Provider>,
    tools: Arc<ToolRegistry>,
    session: Arc<Mutex<Session>>,
    config: AgentConfig,
    cancel_token: CancellationToken,
    permission_checker: Option<Arc<crate::permission::PermissionChecker>>,
    decision_rx: Option<DecisionRx>,
    provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>,
    live_settings: Option<Arc<dyn AgentSettingsSource>>,
    inbox: Option<InboxHandle>,
    tool_call_tokens: ToolCallTokens,
    effective_config: Arc<Mutex<AgentConfig>>,
    children: crate::managed_run::ChildTasks,
) {
    // Heal any interrupted tool round-trip left in the session before the first
    // provider request: an assistant `tool_use` without its `tool_result` is
    // rejected by every provider.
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
    // The run-wide shared state: the transcript under construction, the turn
    // counter, the payload leases charged for it, and the provider-attempt
    // counter. `think_phase`/`act_phase` borrow it instead of taking a dozen
    // positional arguments.
    let mut state = TurnState {
        messages: initial_messages,
        turn: 0,
        payload_leases: Vec::new(),
        call_seq: 0,
        visual_qa_rounds: 0,
    };
    // Cursor for incremental request logging: only log messages[last_logged..] each turn.
    let mut last_logged = 0usize;
    // The run-wide immutable borrows. Built once so each phase call is a short,
    // named argument list.
    let ctx = RunContext {
        tx: &tx,
        inbox: &inbox,
        session: &session,
        provider: &provider,
        tools: &tools,
        config: &config,
        cancel_token: &cancel_token,
        provider_turn_gate: &provider_turn_gate,
        live_settings: &live_settings,
        effective_config: &effective_config,
        permission_checker: &permission_checker,
        decision_rx: &decision_rx,
        tool_call_tokens: &tool_call_tokens,
        children: &children,
    };

    let model = config.model.clone();
    let loop_span = info_span!("agent_loop", model = %model, msg_count = state.messages.len());
    let _loop_enter = loop_span.enter();

    loop {
        // Check 1: THINK 前
        if cancel_token.is_cancelled() {
            info!(turn = state.turn, "agent loop cancelled before think");
            flush_unconsumed(&tx, &inbox).await;
            let _ = tx.send(AgentEvent::Cancelled).await;
            return;
        }

        // Live settings are sampled once per semantic iteration, before the
        // max-turns check and before any auto-compaction: an iteration that is
        // already over the cap must not spend a summary request. A save
        // therefore applies to the next iteration only: it never rewinds
        // consumed turns and never replays an operation that already started.
        //
        // A failing source is a controlled stop, but *where* it surfaces
        // depends on admission. With a gate, the first safe point of this
        // iteration is the post-admission read in `think_phase`: surfacing the
        // failure here would skip admission entirely, so the error would be
        // reported without the lease that `think_phase` must release. In that
        // case this iteration simply cannot decide on compaction or on the cap
        // yet and defers to `think_phase`, which re-reads after admission and
        // reports the same error with the lease in hand. Without a gate there
        // is no later read to defer to, so the error is final right here.
        let live = match &live_settings {
            Some(source) => match source.snapshot() {
                Ok(snapshot) => Some(snapshot),
                Err(error) => {
                    if provider_turn_gate.is_some() {
                        warn!(
                            code = %error.code,
                            "live settings unavailable before admission; deferring to the post-admission read"
                        );
                        None
                    } else {
                        flush_unconsumed(&tx, &inbox).await;
                        let _ = tx
                            .send(AgentEvent::Error(AgentError::LiveSettings(error.code)))
                            .await;
                        return;
                    }
                }
            },
            None => None,
        };
        let effective = merge_static_and_live(&config, live.as_ref());

        // The experimental flag can be turned off in Settings while a session is
        // still in persistent mode. Sample the live gate before anything else
        // this iteration: a session whose flag is gone retires itself and tells
        // every client, instead of running on a disabled feature.
        if let Some(controller) = &config.persistent_mode
            && controller.is_enabled()
            && config
                .persistent_mode_gate
                .as_ref()
                .is_some_and(|gate| !gate())
        {
            controller.set_enabled(false);
            let _ = tx
                .send(AgentEvent::PersistentModeChanged { enabled: false })
                .await;
        }

        // Check the cap *before* compaction: an iteration that will not run must
        // not spend a summary request. `u64` avoids overflow at `u32::MAX`.
        // Persistent mode exempts the cap for this turn.
        let next = u64::from(state.turn) + 1;
        if !persistent_mode_active(&config)
            && let Some(max) = effective.max_turns
            && next > u64::from(max)
        {
            info!(turn = state.turn, max, "agent loop reached max turns");
            flush_unconsumed(&tx, &inbox).await;
            let _ = tx
                .send(AgentEvent::Done {
                    reason: DoneReason::MaxTurns,
                })
                .await;
            return;
        }

        // Auto-compaction uses the same snapshot's threshold and budgets, and
        // re-checks the cap after its own admission/provider wait: a save that
        // lands while the summary is in flight is applied to the next decision
        // point, not to the operation already running.
        let (compacted, compaction_waited) = maybe_auto_compact(
            &tx,
            &inbox,
            &provider,
            &config,
            &effective,
            state.turn.saturating_add(1),
            &session,
            &cancel_token,
            &live_settings,
        )
        .await;
        if matches!(compacted, AutoCompact::Cancelled) {
            // A Stop pressed while the summary was in flight. The compaction
            // future was dropped at its await, so nothing was replaced; keep the
            // run's user prompt and completed round-trips (same policy as a
            // cancel during the provider call).
            info!(
                turn = state.turn,
                "agent loop cancelled during auto-compact"
            );
            abort_run(&tx, &inbox, &session).await;
            return;
        }
        if matches!(compacted, AutoCompact::MaxTurns) {
            info!(
                turn = state.turn,
                "agent loop reached max turns after compaction wait"
            );
            flush_unconsumed(&tx, &inbox).await;
            let _ = tx
                .send(AgentEvent::Done {
                    reason: DoneReason::MaxTurns,
                })
                .await;
            return;
        }
        if let AutoCompact::Compacted(new_messages) = compacted {
            state.messages = new_messages;
            // Compaction replaced the history, so the incremental request-log
            // cursor no longer refers to this message vector.
            last_logged = 0;
            // The persistent-mode instructions lived in the dropped prefix;
            // mark them gone so the next think re-injects the full block.
            if let Some(controller) = &config.persistent_mode {
                controller.on_compaction();
            }
            // 压缩常态触发时会释放历史轮的推理凭证。用户显式选择跨轮保留
            // （`preserve_thinking = true`）时，这次释放不得静默——发一条 Info 级
            // 状态提示（与 §7 的降级提示同级：不弹窗、不进对话卡片）。关闭保留时
            // 凭证本就逐轮剥离，无需告知。
            if config.preserve_thinking {
                let _ = tx
                    .send(AgentEvent::Notice {
                        level: NoticeLevel::Info,
                        text: "已压缩历史，推理凭证已释放".into(),
                    })
                    .await;
            }
        }

        // A summary is an unbounded wait with no admission of ours in it. The
        // snapshot taken at the top of this iteration predates that wait, so the
        // THINK below must re-read: otherwise a save that landed during the
        // summary would be silently applied one iteration late. Re-reading here
        // also re-checks the cap against the same `next` iteration, so a cap
        // lowered during the summary still stops the run.
        let live = if compaction_waited {
            match &live_settings {
                Some(source) => match source.snapshot() {
                    Ok(snapshot) => Some(snapshot),
                    Err(error) => {
                        flush_unconsumed(&tx, &inbox).await;
                        let _ = tx
                            .send(AgentEvent::Error(AgentError::LiveSettings(error.code)))
                            .await;
                        return;
                    }
                },
                None => None,
            }
        } else {
            live
        };
        let effective = if compaction_waited {
            merge_static_and_live(&config, live.as_ref())
        } else {
            effective
        };
        if compaction_waited
            && !persistent_mode_active(&config)
            && let Some(max) = effective.max_turns
            && u64::from(state.turn) + 1 > u64::from(max)
        {
            info!(
                turn = state.turn,
                max, "live max turns reached after the summary wait"
            );
            flush_unconsumed(&tx, &inbox).await;
            let _ = tx
                .send(AgentEvent::Done {
                    reason: DoneReason::MaxTurns,
                })
                .await;
            return;
        }

        state.turn += 1;

        // Fold in anything the user sent while the previous request/tools ran.
        // Placed after the max_turns check (so an interjection consumes a turn)
        // and before the request-delta log (so it shows up there).
        inject_pending(ctx.tx, ctx.inbox, &mut state.messages, ctx.session).await;

        // Persistent mode injects its instructions / rolling deadline into the
        // *message stream* here, after the user's interjections and before the
        // request-delta log — never by mutating `system_prompt`, so the prompt
        // prefix (and its KV cache) stays intact across renewals and rejects.
        inject_persistent_mode(&config, &mut state.messages, ctx.session).await;

        info!(
            turn = state.turn,
            msg_count = state.messages.len(),
            "think: calling provider"
        );

        // Log the request delta (only new messages since last turn) at debug level.
        // Avoids O(N^2) duplication of conversation history across turns.
        debug!(
            turn = state.turn,
            system = ?config.system_prompt,
            new_msgs = ?&state.messages[last_logged..],
            "think: request delta"
        );
        last_logged = state.messages.len();

        // 1. THINK
        let content = match think_phase(&ctx, &mut state, live.as_ref()).await {
            ThinkOutcome::Content(content) => content,
            ThinkOutcome::Stopped => return,
            ThinkOutcome::RestartTurn => continue,
        };
        // 2. Termination check
        let tool_uses: Vec<(String, String, Value)> = content
            .iter()
            .filter_map(|b| {
                if let ContentBlock::ToolUse { id, name, input } = b {
                    Some((id.clone(), name.clone(), input.clone()))
                } else {
                    None
                }
            })
            .collect();

        if tool_uses.is_empty() {
            // A message can land after the model's last tool call but before the
            // loop decides to finish. Check once more so it joins this turn
            // instead of being replayed as a brand-new prompt later.
            if inject_pending(ctx.tx, ctx.inbox, &mut state.messages, ctx.session).await {
                continue;
            }
            info!(turn = state.turn, "agent loop done: end_turn");
            tracing::info!(turn = state.turn, "emitting AgentEvent::Done(EndTurn)");
            flush_unconsumed(&tx, &inbox).await;
            if tx
                .send(AgentEvent::Done {
                    reason: DoneReason::EndTurn,
                })
                .await
                .is_err()
            {
                return; // Receiver dropped, stop the loop
            }
            return;
        }

        // CES Demo soft budget: one visual-verification round per turn that
        // inspects a screenshot, no matter how many `view_image` calls ran in
        // parallel inside it. Counted before ACT so the next turn's think
        // phase already sees this round.
        if tool_uses.iter().any(|(_, name, _)| name == "view_image") {
            state.visual_qa_rounds = state.visual_qa_rounds.saturating_add(1);
        }

        // 3. ACT - permission check + parallel execution
        let Some(outcome) = act_phase(&ctx, &state, tool_uses).await else {
            return;
        };

        // 4. OBSERVE - feed results back in tool_use_id order
        if let Err(error) = observe_phase(
            &mut state.messages,
            ctx.session,
            outcome.results,
            outcome.denied,
            ctx.tx.payload_budget(),
            &mut state.payload_leases,
        ) {
            // Over budget: report it and end the run rather than keeping an
            // unaccounted transcript.
            let _ = ctx
                .tx
                .send(AgentEvent::Error(AgentError::Budget(error)))
                .await;
            return;
        }
    }
}

/// Wait for a user decision matching `expected_id` on the decision channel.
/// Discards any mismatched messages (defensive) and returns `Deny` if the
/// channel is closed or the cancel token is triggered.
async fn wait_for_decision(
    decision_rx: &DecisionRx,
    expected_id: u64,
    cancel_token: &tokio_util::sync::CancellationToken,
) -> crate::permission::Decision {
    let mut rx = decision_rx.lock().await;
    loop {
        tokio::select! {
            biased;
            _ = cancel_token.cancelled() => return crate::permission::Decision::Deny,
            msg = rx.recv() => match msg {
                Some((id, d)) if id == expected_id => return d,
                Some(_) => continue,
                None => return crate::permission::Decision::Deny,
            }
        }
    }
}

/// Handles a permission request that needs user confirmation (NeedConfirm only).
/// Blacklisted commands never reach here: they are hard-denied in the check loop.
/// Sends PermissionRequest event, waits for decision, sends PermissionResolved event.
/// Returns Some((id, name, input)) if user allows execution, None if user denies.
#[allow(clippy::too_many_arguments)]
async fn handle_confirmation(
    tx: &EventTx,
    checker: &Arc<crate::permission::PermissionChecker>,
    decision_rx: &DecisionRx,
    cancel_token: &tokio_util::sync::CancellationToken,
    id: String,
    name: String,
    input: Value,
    req: crate::permission::PermissionRequest,
    deny_message: &str,
) -> Option<(String, String, Value)> {
    let _ = tx
        .send(AgentEvent::PermissionRequest {
            request_id: req.request_id,
            tool_name: req.tool_name.clone(),
            tool_input: req.tool_input.clone(),
            prefix_suggestion: req.prefix_suggestion.clone(),
            kind: req.kind.clone(),
        })
        .await;

    let decision = wait_for_decision(decision_rx, req.request_id, cancel_token).await;

    let _ = tx
        .send(AgentEvent::PermissionResolved {
            request_id: req.request_id,
            decision: decision.clone(),
        })
        .await;

    match decision {
        crate::permission::Decision::AllowOnce
        | crate::permission::Decision::AlwaysAllowTool
        | crate::permission::Decision::AlwaysAllowPrefix(_) => {
            if let Err(e) = checker.apply_decision(&name, &decision, &req.kind).await {
                tracing::warn!("failed to persist permission decision: {e}");
            }
            Some((id, name, input))
        }
        crate::permission::Decision::Deny => {
            let _ = tx
                .send(AgentEvent::ToolResult {
                    id: id.clone(),
                    result: ToolResult::error(deny_message),
                })
                .await;
            None
        }
    }
}

/// Outcome of the pre-THINK auto-compaction check.
///
/// `Cancelled` is distinct from `Skipped`: a Stop that lands while the summary
/// request is in flight must end the run, not fall through to THINK.
enum AutoCompact {
    Compacted(Vec<Message>),
    Skipped,
    Cancelled,
    /// The refreshed snapshot forbids the next iteration; end on the cap
    /// instead of spending the iteration (and its summary) on nothing.
    MaxTurns,
}

#[allow(clippy::too_many_arguments)]
async fn maybe_auto_compact(
    tx: &EventTx,
    inbox: &Option<InboxHandle>,
    provider: &Arc<dyn Provider>,
    static_config: &AgentConfig,
    effective: &AgentConfig,
    next_turn: u32,
    session: &Arc<Mutex<Session>>,
    cancel_token: &CancellationToken,
    live_settings: &Option<Arc<dyn AgentSettingsSource>>,
) -> (AutoCompact, bool) {
    // The bool says "the provider was actually awaited in this call". A wait is
    // a long, unbounded gap: a save that lands inside it must be visible to the
    // next normal THINK, so the caller has to treat its own pre-iteration
    // snapshot as stale. Nothing else re-samples the source, so without this
    // flag the loop would build the post-summary request from the pre-wall
    // settings (spec §5.2: re-read after a long admission/wait).
    let Some(threshold) = effective
        .compact_threshold
        .filter(|threshold| *threshold > 0)
    else {
        return (AutoCompact::Skipped, false);
    };
    let snapshot = session.lock().unwrap().clone();
    let judge = snapshot.compact_judge_tokens();
    if snapshot.last_input_tokens().is_none()
        && let Some(estimate) = judge.filter(|tokens| *tokens >= threshold)
    {
        tracing::info!(
            threshold,
            estimate,
            "compact judge falling back to local estimate: provider reported no usage"
        );
    }
    match judge {
        Some(tokens) if tokens >= threshold => {}
        _ => return (AutoCompact::Skipped, false),
    }

    // The compaction fields come from the same operation snapshot: a compaction
    // never renders the normal prompt and never inspects the old turn's used
    // budget. A failing source is a controlled stop, not a silent skip.
    let compact = match live_settings {
        Some(source) => match source.compact_snapshot() {
            Ok(value) => Some(value),
            Err(error) => {
                flush_unconsumed(tx, inbox).await;
                let _ = tx
                    .send(AgentEvent::Error(AgentError::LiveSettings(error.code)))
                    .await;
                return (AutoCompact::Cancelled, false);
            }
        },
        None => None,
    };
    let mut compaction_config = effective.clone();
    if let Some(compact) = &compact {
        compaction_config.compact_user_budget_tokens = compact.user_budget_tokens;
        compaction_config.compact_tool_budget_tokens = compact.tool_budget_tokens;
    }

    let old_count = snapshot.len();
    // Race the summary request against Stop. Compaction used to await the
    // provider unconditionally, so a Stop pressed here was swallowed until the
    // request returned (up to the provider's timeout) — the user saw a dead
    // Stop button while "the model was running". Winning the race by cancel
    // drops the future at the await, so the session is still untouched.
    let compacted = tokio::select! {
        result = crate::compact::compact_session(provider, &compaction_config, &snapshot) => result,
        _ = cancel_token.cancelled() => return (AutoCompact::Cancelled, true),
    };
    match compacted {
        Ok(None) => (AutoCompact::Skipped, true),
        Err(error) => {
            tracing::warn!(error = %error, "auto-compact failed, will retry next think");
            (AutoCompact::Skipped, true)
        }
        Ok(Some(new_session)) => {
            // The summary can take long enough for the limit to change. Re-check
            // the *same* next iteration against a fresh snapshot before
            // committing: if the cap now forbids it, nothing should be dropped
            // for it, so the original history is kept and the run ends on the
            // cap. The already-started summary is not replayed and its own
            // snapshot is respected.
            let refreshed = match live_settings {
                Some(source) => match source.snapshot() {
                    Ok(refreshed) => Some(refreshed),
                    Err(error) => {
                        flush_unconsumed(tx, inbox).await;
                        let _ = tx
                            .send(AgentEvent::Error(AgentError::LiveSettings(error.code)))
                            .await;
                        return (AutoCompact::Cancelled, true);
                    }
                },
                None => None,
            };
            let after = merge_static_and_live(static_config, refreshed.as_ref());
            if !persistent_mode_active(static_config)
                && let Some(max) = after.max_turns
                && u64::from(next_turn) > u64::from(max)
            {
                // Nothing was swapped out, so no lease is held to release: the
                // summary future already finished. End on the cap.
                return (AutoCompact::MaxTurns, true);
            }
            // Re-check the compaction trigger against that same fresh snapshot:
            // the summary may have taken long enough for a save to change it.
            // The summary that already ran keeps the budgets it started with
            // (spec §5.2 — a started operation is never rolled back), but the
            // *decision to install* it is made against the latest settings. If
            // the history would no longer be compacted now, keep the original
            // messages. Using `after` instead of a second `compact_snapshot()`
            // read keeps the cap check and this one derived from one snapshot,
            // so they can never disagree.
            if after.compact_threshold != effective.compact_threshold {
                info!(
                    old = ?effective.compact_threshold,
                    new = ?after.compact_threshold,
                    "auto-compaction trigger changed while the summary was in flight"
                );
            }
            let still_over_threshold = after
                .compact_threshold
                .filter(|threshold| *threshold > 0)
                .is_some_and(|threshold| {
                    session
                        .lock()
                        .unwrap()
                        .compact_judge_tokens()
                        .is_some_and(|tokens| tokens >= threshold)
                });
            if !still_over_threshold {
                info!("history no longer needs compaction under the live settings");
                return (AutoCompact::Skipped, true);
            }
            if new_session.len() >= old_count {
                return (AutoCompact::Skipped, true);
            }
            let new_messages = new_session.messages().to_vec();
            {
                let mut current = session.lock().unwrap();
                current.replace_messages(new_messages.clone());
                current.clear_token_tracking();
            }
            let _ = tx
                .send(AgentEvent::AutoCompacting {
                    old_msg_count: old_count,
                    new_msg_count: new_messages.len(),
                })
                .await;
            (AutoCompact::Compacted(new_messages), true)
        }
    }
}

/// Record the first non-empty streamed delta of one provider call.
///
/// Called for text, reasoning, tool-use start and tool-argument deltas: TTFT
/// means "the model produced its first token of any kind", not "the first
/// visible answer character". Only the first hit wins, so re-entering this on
/// every later delta is a cheap no-op.
fn mark_first_token(first_token_at: &Arc<Mutex<Option<std::time::Instant>>>, produced: bool) {
    if !produced {
        return;
    }
    let mut slot = first_token_at
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if slot.is_none() {
        *slot = Some(std::time::Instant::now());
    }
}

/// Snapshot the first-token clock without holding the lock across an await.
///
/// A `MutexGuard` temporary in an argument position outlives the call
/// expression, which would make the enclosing future non-`Send`. Copying the
/// `Instant` out first keeps the guard's lifetime to a single statement.
fn first_token_taken(
    first_token_at: &Arc<Mutex<Option<std::time::Instant>>>,
) -> Option<std::time::Instant> {
    *first_token_at
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Emit `InferenceCallCompleted` from the clocks taken around one attempt.
///
/// `decode_ms` and `total_ms` are measured from `started` to `completed_at`,
/// which callers take immediately after the provider stream resolves. Tool
/// execution happens later in the loop on its own clock, so it can never be
/// folded into these numbers by construction.
#[allow(clippy::too_many_arguments)]
async fn emit_inference_completed(
    tx: &EventTx,
    call_seq: u32,
    model: &str,
    usage: Option<&TokenUsage>,
    started: std::time::Instant,
    completed_at: std::time::Instant,
    first_token_at: Option<std::time::Instant>,
    aborted: bool,
) {
    let total_ms = completed_at
        .saturating_duration_since(started)
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX);
    let ttft_ms = first_token_at.map(|at| {
        at.saturating_duration_since(started)
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    });
    // Decode time is everything after the first token; a call that never
    // produced one has nothing to separate, so it reports zero.
    let decode_ms = ttft_ms.map_or(0u64, |ttft| total_ms.saturating_sub(ttft));
    let _ = tx
        .send(AgentEvent::InferenceCallCompleted {
            call_seq,
            model: model.to_string(),
            input_tokens: usage.map(|u| u64::from(u.input_tokens)),
            prefill_tokens: usage.map(|u| u64::from(u.uncached_prefill_tokens())),
            output_tokens: usage.map(|u| u64::from(u.output_tokens)),
            ttft_ms,
            decode_ms,
            total_ms,
            aborted,
        })
        .await;
}

async fn accumulate_provider_stream(
    stream: &mut BoxStream<'static, ProviderEvent>,
    tx: &EventTx,
    model: &str,
    idle_timeout: Option<std::time::Duration>,
    first_token_at: Arc<Mutex<Option<std::time::Instant>>>,
    guard: Option<&mut crate::stream_guard::StreamGuard>,
) -> Result<
    (
        crate::provider::AccumulateOutcome,
        Vec<crate::run_budget::BudgetLease>,
    ),
    AgentError,
> {
    let tx = tx.clone();
    let model = model.to_string();
    // A managed (side) run charges every fragment to the payload budget before
    // it enters the accumulator. An ordinary run has no budget and admits
    // everything, preserving its historical behaviour byte for byte.
    let budget = tx.payload_budget().cloned();
    // Fragments are charged as they arrive and the leases are handed back to
    // the run, which holds them for its lifetime: the accumulated bytes stay
    // accounted for instead of being freed at the end of the attempt.
    let frag_leases: Arc<std::sync::Mutex<Vec<crate::run_budget::BudgetLease>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let charge = Arc::clone(&frag_leases);
    // The tool header IS the model's first token, and providers that buffer
    // arguments flush `ToolUseDelta` much later. Marking TTFT here keeps that
    // buffering wait inside `decode_ms` instead of letting it masquerade as a
    // decode spike. Tapping the raw stream covers fragments `accumulate_stream_guarded`
    // drops (empty id/name); valid ones are also forwarded to the callback below.
    let stream = stream.by_ref().map({
        let first_token_at = Arc::clone(&first_token_at);
        move |event| {
            if matches!(event, ProviderEvent::ToolUseStart { .. }) {
                mark_first_token(&first_token_at, true);
            }
            event
        }
    });
    let outcome = crate::provider::accumulate_stream_with_guard(
        stream.boxed(),
        move |event| match event {
            ProviderEvent::TextDelta(s) => {
                mark_first_token(&first_token_at, !s.is_empty());
                let _ = tx.try_send(AgentEvent::AssistantText(s));
            }
            ProviderEvent::Usage(u) => {
                let _ = tx.try_send(AgentEvent::Usage {
                    model: model.clone(),
                    usage: u,
                });
            }
            ProviderEvent::ToolUseStart { id, name } => {
                mark_first_token(&first_token_at, true);
                let _ = tx.try_send(AgentEvent::ToolCallStart { id, name });
            }
            ProviderEvent::ToolUseDelta { id, partial_json } => {
                mark_first_token(&first_token_at, !partial_json.is_empty());
                let _ = tx.try_send(AgentEvent::ToolCallInputDelta {
                    id,
                    partial_json: partial_json.clone(),
                });
                let _ = tx.try_send(AgentEvent::DecodeDelta(partial_json));
            }
            ProviderEvent::ReasoningDelta { text, kind } => {
                mark_first_token(&first_token_at, !text.is_empty());
                let _ = tx.try_send(AgentEvent::ReasoningDelta { text, kind });
            }
            ProviderEvent::ThinkingBlock { text, token } => {
                let _ = tx.try_send(AgentEvent::ThinkingBlock { text, token });
            }
            ProviderEvent::Notice { level, text } => {
                let _ = tx.try_send(AgentEvent::Notice { level, text });
            }
            _ => {}
        },
        idle_timeout,
        move |bytes| match &budget {
            Some(budget) => match budget.reserve_text(bytes) {
                Ok(lease) => {
                    charge.lock().unwrap().push(lease);
                    true
                }
                Err(_) => false,
            },
            None => true,
        },
        guard,
    )
    .await?;
    let leases = Arc::try_unwrap(frag_leases)
        .map(|inner| inner.into_inner().unwrap())
        .unwrap_or_default();
    Ok((outcome, leases))
}

/// Combine the static configuration with one live operation snapshot.
///
/// Only the five fields the snapshot owns are overridden. Model selection,
/// generation parameters and the retry policy stay on `AgentConfig`: live
/// settings must not rebuild the provider or silently change retry budgets.
/// A `None` snapshot returns the static config unchanged, which is what keeps
/// source-less agents byte-identical to the historical behaviour.
fn merge_static_and_live(
    config: &AgentConfig,
    live: Option<&crate::live_settings::LiveAgentSnapshot>,
) -> AgentConfig {
    let Some(live) = live else {
        return config.clone();
    };
    let mut effective = config.clone();
    effective.system_prompt = live.system_prompt.clone();
    effective.max_turns = live.max_turns;
    effective.compact_threshold = live.compact_threshold;
    effective.compact_user_budget_tokens = live.compact_user_budget_tokens;
    effective.compact_tool_budget_tokens = live.compact_tool_budget_tokens;
    // 用户图片上限与最大长边来自热快照；`request_max_images` 是**模型**上限，
    // 只由模型探测/切换写入，热快照不得覆盖它。
    effective.user_max_history_images = live.max_history_images.map(|n| n as usize);
    effective.max_image_dimension = live.max_image_dimension;
    effective
}

/// 人类可读的字节数，用于降级提示（`69.3 MB → 1.2 MB`）。
fn human_bytes(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if value >= KIB * KIB {
        format!("{:.1} MB", value / (KIB * KIB))
    } else if value >= KIB {
        format!("{:.0} KB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn estimate_prefill_tokens(req: &crate::provider::ProviderRequest) -> u32 {
    u32::try_from(crate::token_estimate::estimate_request_tokens(req)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use crate::live_settings::LiveAgentSnapshot;

    /// The merge owns exactly five fields. Model, generation parameters and the
    /// retry policy must survive untouched: live settings cannot rebuild the
    /// provider or silently move the retry budget (Task 5 owns turn/compact
    /// consumption, this task owns the snapshot-to-request boundary).
    #[test]
    fn merge_static_and_live_overrides_exactly_the_five_live_fields() {
        let static_config = super::AgentConfig {
            model: "static-model".into(),
            system_prompt: Some("static-prompt".into()),
            max_turns: Some(7),
            compact_threshold: Some(1),
            compact_user_budget_tokens: 2,
            compact_tool_budget_tokens: 3,
            provider_error_retry_limit: 2,
            think_stall_retry_limit: 1,
            gen_params: crate::provider::GenParams {
                temperature: Some(0.25),
                max_tokens: Some(1234),
                ..Default::default()
            },
            ..super::AgentConfig::default()
        };

        let live = LiveAgentSnapshot {
            revision: "rev".into(),
            max_turns: Some(50),
            compact_threshold: Some(60_000),
            compact_user_budget_tokens: 11_000,
            compact_tool_budget_tokens: 9_000,
            system_prompt: Some("live-prompt".into()),
            max_history_images: Some(4),
            max_image_dimension: 1024,
        };

        let merged = super::merge_static_and_live(&static_config, Some(&live));

        assert_eq!(merged.system_prompt.as_deref(), Some("live-prompt"));
        assert_eq!(merged.max_turns, Some(50));
        assert_eq!(merged.compact_threshold, Some(60_000));
        assert_eq!(merged.compact_user_budget_tokens, 11_000);
        assert_eq!(merged.compact_tool_budget_tokens, 9_000);

        assert_eq!(merged.model, "static-model");
        assert_eq!(merged.provider_error_retry_limit, 2);
        assert_eq!(merged.think_stall_retry_limit, 1);
        assert_eq!(merged.gen_params, static_config.gen_params);
        assert_eq!(merged.preserve_thinking, static_config.preserve_thinking);
    }

    /// `None` must be a pure clone: the static agent's request stays identical.
    /// Also pins the `min(user, model)` combination matrix and the live-snapshot
    /// semantics: `None` prompt clears the static prompt; vision fields update
    /// without clobbering the model probe cap.
    #[test]
    fn merge_static_and_live_matrix() {
        // None snapshot = pure clone of the static config.
        let static_config = super::AgentConfig::default();
        let merged = super::merge_static_and_live(&static_config, None);
        assert_eq!(merged.system_prompt, static_config.system_prompt);
        assert_eq!(merged.max_turns, static_config.max_turns);
        assert_eq!(merged.model, static_config.model);

        // `min(user, model)` combinations; both absent = None (no truncation).
        assert_eq!(super::effective_max_images(Some(10), Some(5)), Some(5));
        assert_eq!(super::effective_max_images(Some(2), Some(5)), Some(2));
        assert_eq!(super::effective_max_images(Some(4), None), Some(4));
        assert_eq!(super::effective_max_images(None, Some(6)), Some(6));
        assert_eq!(super::effective_max_images(None, None), None);

        // None prompt inside a present snapshot clears the static prompt.
        let static_config = super::AgentConfig {
            system_prompt: Some("static-prompt".into()),
            ..super::AgentConfig::default()
        };
        let live = LiveAgentSnapshot {
            revision: "rev".into(),
            max_turns: None,
            compact_threshold: None,
            compact_user_budget_tokens: 1,
            compact_tool_budget_tokens: 1,
            system_prompt: None,
            max_history_images: None,
            max_image_dimension: DEFAULT_MAX_IMAGE_DIMENSION,
        };
        let merged = super::merge_static_and_live(&static_config, Some(&live));
        assert_eq!(merged.system_prompt, None);
        assert_eq!(merged.max_turns, None);
        assert_eq!(merged.compact_threshold, None);

        // Vision fields update without clobbering the model cap.
        let static_config = super::AgentConfig {
            request_max_images: Some(10),
            user_max_history_images: Some(9),
            max_image_dimension: 2048,
            ..super::AgentConfig::default()
        };
        let live = LiveAgentSnapshot {
            revision: "rev".into(),
            max_turns: None,
            compact_threshold: None,
            compact_user_budget_tokens: 1,
            compact_tool_budget_tokens: 1,
            system_prompt: None,
            max_history_images: Some(4),
            max_image_dimension: 640,
        };
        let merged = super::merge_static_and_live(&static_config, Some(&live));
        assert_eq!(merged.user_max_history_images, Some(4));
        assert_eq!(merged.max_image_dimension, 640);
        assert_eq!(
            merged.request_max_images,
            Some(10),
            "the model probe cap must survive a live snapshot"
        );
        assert_eq!(
            merged.effective_request_max_images(),
            Some(4),
            "effective cap is min(user, model)"
        );
    }

    use super::*;
    use crate::message::{Message, Role};
    use crate::provider::{
        GenParams, Provider, ProviderError, ProviderEvent, ProviderRequest, StopReason,
    };
    use crate::tool::{Tool, ToolMetadata, ToolRegistry, ToolResult};
    use async_trait::async_trait;
    use futures::stream::BoxStream;

    /// Task 2 pins the retry surface: a `Connection` break is now retried (the
    /// old "classification only" boundary was lifted), a timeout keeps its
    /// cause, and a malformed `Stream` payload stays terminal.
    #[test]
    fn retry_cause_covers_transient_breaks_but_not_malformed_streams() {
        assert_eq!(
            super::retryable_provider_error_cause(&ProviderError::Connection(
                "connection reset by peer".into()
            )),
            Some(RetryCause::NetworkError),
            "a connection break reuses the existing network-error cause"
        );
        assert_eq!(
            super::retryable_provider_error_cause(&ProviderError::Network("timed out".into())),
            Some(RetryCause::NetworkError),
            "a timeout keeps its existing retry cause"
        );
        assert_eq!(
            super::retryable_provider_error_cause(&ProviderError::Stream("bad json".into())),
            None,
            "a malformed stream payload is deterministic and stays terminal"
        );
    }

    /// A host swaps the tool set for the *next* run; the run already in flight
    /// must keep the registry it started with.
    ///
    /// This is what stops a tool call that began under one turn from using a
    /// newer turn's delegation capability: the capability lives in the tools, and
    /// the tools are captured once, at run start.
    #[test]
    fn session_delegation_lifecycle_run_tools_are_an_immutable_snapshot() {
        let first = Arc::new(ToolRegistry::new());
        let second = Arc::new(ToolRegistry::new());
        let provider = ScriptedProvider::new(vec![]);
        let mut agent = Agent::new(Arc::new(provider), first.clone(), AgentConfig::default());
        let captured = agent.tools();
        agent.set_tools_for_next_run(second.clone());
        assert!(
            Arc::ptr_eq(&captured, &first),
            "the handle taken before the swap must still name the run's own registry"
        );
        assert!(Arc::ptr_eq(&agent.tools(), &second));
    }

    /// The provider-level `ReasoningDelta` / `Notice` events must survive the
    /// agent's event translation.
    ///
    /// Before this, `accumulate_provider_stream` matched only text / usage /
    /// tool-use deltas and swallowed the rest with `_ => {}`, so the two new
    /// provider events stopped dead at the core layer and no consumer (TUI,
    /// app-server, headless drain) could ever see them. The forward-only
    /// contract of `accumulate_stream` (Task 1) was therefore untestable until
    /// the agent carried the events through.
    #[tokio::test(flavor = "multi_thread")]
    async fn provider_reasoning_and_notice_events_reach_the_agent_stream() {
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::ReasoningDelta {
                text: "step one".into(),
                kind: ReasoningKind::Content,
            },
            ProviderEvent::Notice {
                level: NoticeLevel::Info,
                text: "已自动改用 Chat".into(),
            },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ReasoningDelta { text, kind }
                    if text == "step one" && *kind == ReasoningKind::Content
            )),
            "the reasoning delta must be forwarded, got: {events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::Notice { level: NoticeLevel::Info, text }
                    if text == "已自动改用 Chat"
            )),
            "the notice must be forwarded, got: {events:?}"
        );
        // Forward-only: reasoning must never be merged into assistant content.
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::AssistantText(t) if t.contains("step one"))),
            "reasoning must not leak into assistant text: {events:?}"
        );
    }

    /// The provider-level `ThinkingBlock` must survive the agent's event
    /// translation with its credential intact.
    ///
    /// `ThinkingBlock` is the credential-carrying, block-level event (as opposed
    /// to the display-only `ReasoningDelta` above). It already enters the
    /// assistant content inside `accumulate_stream`; this test pins the *event
    /// channel* side — core -> `AgentEvent::ThinkingBlock` — so app-server and
    /// the TUI can observe the block. The token must arrive byte-for-byte.
    #[tokio::test(flavor = "multi_thread")]
    async fn provider_thinking_block_reaches_the_agent_stream_with_its_token() {
        use crate::message::ThinkingToken;

        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::ThinkingBlock {
                text: "cot summary".into(),
                token: ThinkingToken::Signature("SIG-1".into()),
            },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ThinkingBlock { text, token }
                    if text == "cot summary"
                        && *token == ThinkingToken::Signature("SIG-1".into())
            )),
            "the thinking block must be forwarded with its token intact, got: {events:?}"
        );
    }

    /// Inference-call timing and tool-execution timing are measured on
    /// separate clocks and must not contaminate each other.
    ///
    /// Two provider calls are scripted: the first one asks for a tool, the
    /// second closes the turn. The tool sleeps 25ms, so if the first call's
    /// `total_ms` ever included the tool it would jump far past that. The
    /// assertions pin: per-attempt `call_seq` from 1, a real TTFT from the
    /// first non-empty delta, per-call output tokens, and exactly one
    /// standalone tool duration.
    #[tokio::test(flavor = "multi_thread")]
    async fn inference_call_and_tool_timings_are_measured_independently() {
        use std::time::Duration;

        /// Scripted provider that sleeps briefly before handing back each
        /// stream, so TTFT is a real non-zero measurement without slowing the
        /// test down.
        struct SlowScriptProvider {
            scripts: Vec<Vec<ProviderEvent>>,
            call_index: std::sync::Mutex<usize>,
        }

        #[async_trait]
        impl Provider for SlowScriptProvider {
            async fn call_stream(
                &self,
                _req: ProviderRequest,
            ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
                let script = {
                    let mut index = self.call_index.lock().unwrap();
                    let script = self.scripts.get(*index).cloned().unwrap_or_else(|| {
                        vec![ProviderEvent::Stop {
                            reason: StopReason::EndTurn,
                        }]
                    });
                    *index += 1;
                    script
                };
                tokio::time::sleep(Duration::from_millis(5)).await;
                Ok(futures::stream::iter(script).boxed())
            }
        }

        /// A read-only tool whose 25ms runtime must stay out of the provider
        /// call timing while showing up in its own `ToolCallTiming`.
        struct SlowTool;

        #[async_trait]
        impl Tool for SlowTool {
            fn name(&self) -> &str {
                "slow"
            }
            fn schema(&self) -> serde_json::Value {
                serde_json::json!({"type": "object", "properties": {}})
            }
            fn description(&self) -> &str {
                "Sleeps 25ms"
            }
            async fn call(&self, _args: serde_json::Value) -> ToolResult {
                tokio::time::sleep(Duration::from_millis(25)).await;
                ToolResult::text("slow done")
            }
            fn metadata(&self) -> ToolMetadata {
                ToolMetadata {
                    read_only: true,
                    ..Default::default()
                }
            }
        }

        let provider = Arc::new(SlowScriptProvider {
            scripts: vec![
                vec![
                    ProviderEvent::TextDelta("draft".into()),
                    ProviderEvent::ToolUseStart {
                        id: "t1".into(),
                        name: "slow".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "t1".into(),
                        partial_json: "{}".into(),
                    },
                    ProviderEvent::ToolUseEnd { id: "t1".into() },
                    ProviderEvent::Usage(crate::provider::TokenUsage {
                        input_tokens: 120,
                        output_tokens: 40,
                        ..Default::default()
                    }),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
                vec![
                    ProviderEvent::TextDelta("done".into()),
                    ProviderEvent::Usage(crate::provider::TokenUsage {
                        input_tokens: 160,
                        output_tokens: 20,
                        ..Default::default()
                    }),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
            ],
            call_index: std::sync::Mutex::new(0),
        });
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(SlowTool));
        let mut agent = Agent::new(provider, Arc::new(tools), AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        let events = collect_events(stream);

        let started: Vec<(u32, u32)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::InferenceCallStarted {
                    call_seq,
                    prefill_est,
                    ..
                } => Some((*call_seq, *prefill_est)),
                _ => None,
            })
            .collect();
        assert_eq!(
            started.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
            vec![1, 2],
            "each provider attempt must be numbered from 1: {events:?}"
        );
        assert!(
            started.iter().all(|(_, prefill)| *prefill > 0),
            "the heuristic prefill estimate must be forwarded: {started:?}"
        );

        // 命名字段而不是 6 元组：元组到第 5 个位置就没人记得住是哪个，断言读起来
        // 只能靠位置猜；clippy 的 `type_complexity` 也是对这个形状报警。
        struct Completed {
            call_seq: u32,
            input_tokens: Option<u64>,
            output_tokens: Option<u64>,
            ttft_ms: Option<u64>,
            total_ms: u64,
            aborted: bool,
        }
        let completed: Vec<Completed> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::InferenceCallCompleted {
                    call_seq,
                    input_tokens,
                    output_tokens,
                    ttft_ms,
                    total_ms,
                    aborted,
                    ..
                } => Some(Completed {
                    call_seq: *call_seq,
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                    ttft_ms: *ttft_ms,
                    total_ms: *total_ms,
                    aborted: *aborted,
                }),
                _ => None,
            })
            .collect();
        let describe: Vec<_> = completed
            .iter()
            .map(|c| {
                (
                    c.call_seq,
                    c.input_tokens,
                    c.output_tokens,
                    c.ttft_ms,
                    c.total_ms,
                    c.aborted,
                )
            })
            .collect();
        assert_eq!(completed.len(), 2, "one completion per attempt: {events:?}");
        assert!(
            completed.iter().all(|c| !c.aborted),
            "a cleanly completed call must not be marked aborted: {describe:?}"
        );
        assert!(
            completed.iter().all(|c| c.ttft_ms.is_some()),
            "both calls delivered a delta, so TTFT must be measured: {describe:?}"
        );
        assert_eq!(completed[0].input_tokens, Some(120));
        assert_eq!(
            completed[0].output_tokens,
            Some(40),
            "first call usage: {describe:?}"
        );
        assert_eq!(completed[1].input_tokens, Some(160));
        assert_eq!(
            completed[1].output_tokens,
            Some(20),
            "second call usage: {describe:?}"
        );

        let tool_timings: Vec<(String, String, u64)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ToolCallTiming {
                    id,
                    name,
                    duration_ms,
                } => Some((id.clone(), name.clone(), *duration_ms)),
                _ => None,
            })
            .collect();
        assert_eq!(
            tool_timings.len(),
            1,
            "the single tool call must produce exactly one timing: {events:?}"
        );
        assert_eq!(tool_timings[0].0, "t1");
        assert_eq!(tool_timings[0].1, "slow");

        // The tool ran for 25ms. If that time were counted inside the first
        // provider call, `total_ms` would exceed it; the tool duration itself
        // must still be a real measurement.
        assert!(
            tool_timings[0].2 >= 20,
            "tool duration must reflect its real 25ms runtime: {tool_timings:?}"
        );
        assert!(
            completed[0].total_ms < 20,
            "the first call's total_ms must not include the 25ms tool execution: {describe:?}"
        );
        assert!(
            completed[0].ttft_ms.unwrap_or(0) <= completed[0].total_ms,
            "TTFT can never exceed the call total: {describe:?}"
        );
    }

    /// `InferenceCallCompleted` must report prefill tokens net of cache reads:
    /// `uncached_prefill_tokens()`, not the raw `input_tokens` the provider sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn inference_call_completed_reports_uncached_prefill_tokens() {
        use crate::provider::TokenUsage;

        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("ok".into()),
            ProviderEvent::Usage(TokenUsage {
                input_tokens: 10_000,
                output_tokens: 50,
                cache_read_input_tokens: Some(8_000),
                ..Default::default()
            }),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        let events = collect_events(stream);

        let completed: Vec<(Option<u64>, Option<u64>)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::InferenceCallCompleted {
                    input_tokens,
                    prefill_tokens,
                    ..
                } => Some((*input_tokens, *prefill_tokens)),
                _ => None,
            })
            .collect();
        assert_eq!(
            completed,
            vec![(Some(10_000), Some(2_000))],
            "prefill_tokens must subtract cache_read_input_tokens from input_tokens: {events:?}"
        );
    }

    /// TTFT must stop at `ToolUseStart`, not at the first argument delta.
    ///
    /// Providers that buffer tool arguments emit the tool header first and only
    /// flush `ToolUseDelta` in one chunk much later. Marking the first token
    /// only on deltas folds that buffering wait into `decode_ms`, where it shows
    /// up as an absurd 7000+ tok/s decode spike.
    #[tokio::test(flavor = "multi_thread")]
    async fn tool_use_start_marks_first_token_before_buffered_arguments_arrive() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let tx = super::EventTx::plain(tx);
        let started = std::time::Instant::now();
        let first_token_at = Arc::new(Mutex::new(None));

        let stream = futures::stream::unfold(0u8, |step| async move {
            match step {
                0 => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    Some((
                        ProviderEvent::ToolUseStart {
                            id: "call_1".into(),
                            name: "write".into(),
                        },
                        1,
                    ))
                }
                1 => {
                    // Simulate provider buffering tool arguments for 120ms before flushing in one chunk.
                    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                    Some((
                        ProviderEvent::ToolUseDelta {
                            id: "call_1".into(),
                            partial_json: r#"{"path":"a.txt","content":"hello"}"#.into(),
                        },
                        2,
                    ))
                }
                2 => Some((
                    ProviderEvent::ToolUseEnd {
                        id: "call_1".into(),
                    },
                    3,
                )),
                3 => Some((
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                    4,
                )),
                _ => None,
            }
        });

        let mut stream = stream.boxed();
        let result = accumulate_provider_stream(
            &mut stream,
            &tx,
            "test-model",
            None,
            Arc::clone(&first_token_at),
            None,
        )
        .await;
        assert!(
            result.is_ok(),
            "stream should accumulate cleanly: {result:?}"
        );

        let completed_at = std::time::Instant::now();
        let ft = first_token_taken(&first_token_at).expect("first_token_at must be set");
        let ttft_ms = ft.saturating_duration_since(started).as_millis() as u64;
        let total_ms = completed_at.saturating_duration_since(started).as_millis() as u64;
        let decode_ms = total_ms.saturating_sub(ttft_ms);

        assert!(
            decode_ms >= 80,
            "decode_ms should include the 120ms argument-buffering delay after ToolUseStart, got decode_ms={decode_ms} ttft_ms={ttft_ms} total_ms={total_ms}"
        );
    }

    /// End-to-end proof that a tool loop's SECOND request carries the FIRST
    /// round's thinking block.
    ///
    /// Every layer below this has its own unit test (the block type round-trips,
    /// the Anthropic/DeepSeek/Responses encoders emit it), but none of them prove
    /// the block survives the actual loop: `ProviderEvent::ThinkingBlock` ->
    /// accumulated content -> assistant message in the session -> the next
    /// `ProviderRequest`. That whole chain is what this test pins down.
    ///
    /// Note the tool loop is triggered by the PRESENCE of a `ToolUse` block in the
    /// accumulated content, not by `StopReason` (which has no `ToolUse` variant),
    /// so the first script must really emit `ToolUseStart`/`ToolUseDelta`/
    /// `ToolUseEnd` to build one.
    #[tokio::test(flavor = "multi_thread")]
    async fn tool_loop_round_two_carries_the_thinking_block() {
        use crate::message::{ContentBlock, ThinkingToken};

        // Round one: thinking + tool_use. Round two: plain text, ends the loop.
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ThinkingBlock {
                    text: "".into(),
                    token: ThinkingToken::Signature("SIG-1".into()),
                },
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "echo".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        // "echo" is deliberately unregistered: the call yields a tool-not-found
        // result, which the loop still feeds back as a tool_result round-trip.
        let tools = Arc::new(ToolRegistry::new());
        // Keep the test-side handle: `Agent::new` takes the Arc by value.
        let mut agent = Agent::new(provider.clone(), tools, AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        let _ = collect_events(stream);

        // The second request must carry the first round's thinking block.
        let requests = provider.recorded_requests();
        assert!(
            requests.len() >= 2,
            "tool loop must issue a second request, got {}",
            requests.len()
        );
        let has_sig = requests[1].messages.iter().any(|m| {
            m.content.iter().any(|b| {
                matches!(
                    b,
                    ContentBlock::Thinking { token: ThinkingToken::Signature(s), .. } if s == "SIG-1"
                )
            })
        });
        assert!(
            has_sig,
            "the second request must carry the first round's signature, got: {:?}",
            requests[1].messages
        );
    }

    /// `preserve_thinking = false` 时,请求体必须剥掉**历史轮**的思考块,
    /// 但**保留最后一条 assistant**(= 当前轮)的凭证——轮内硬保证。
    ///
    /// 这里刻意用两轮**带工具调用**的脚本:每轮都以 `tool_use` 收尾,循环会继续
    /// 发下一次请求,于是有三条真实请求落在 `ScriptedProvider` 的录制里。断言的是
    /// 实际交给 provider 的 `ProviderRequest`,不是 mock 出来的中间态。
    #[tokio::test(flavor = "multi_thread")]
    async fn preserve_thinking_false_strips_history_but_keeps_current_round() {
        use crate::message::{ContentBlock, ThinkingToken};

        // 轮 1:思考(SIG-1) + 工具调用;轮 2:思考(SIG-2) + 工具调用;
        // 轮 3:纯文本结束循环。
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ThinkingBlock {
                    text: "old".into(),
                    token: ThinkingToken::Signature("SIG-1".into()),
                },
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "echo".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::ThinkingBlock {
                    text: "now".into(),
                    token: ThinkingToken::Signature("SIG-2".into()),
                },
                ProviderEvent::ToolUseStart {
                    id: "t2".into(),
                    name: "echo".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t2".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "t2".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let config = AgentConfig {
            preserve_thinking: false,
            ..Default::default()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);

        let stream = agent.run("hi".into()).await.unwrap();
        let _ = collect_events(stream);

        let requests = provider.recorded_requests();
        assert!(
            requests.len() >= 3,
            "the tool loop must issue a third request, got {}",
            requests.len()
        );

        // 台账工具:按凭证串数一数某条请求里的 thinking 块。
        let sigs = |msgs: &[crate::message::Message]| -> Vec<String> {
            msgs.iter()
                .flat_map(|m| m.content.iter())
                .filter_map(|b| match b {
                    ContentBlock::Thinking {
                        token: ThinkingToken::Signature(s),
                        ..
                    } => Some(s.clone()),
                    _ => None,
                })
                .collect()
        };

        // 轮 3 的请求:轮 1/轮 2 的历史思考块必须都不在,只留当前轮(轮 2)的。
        assert_eq!(
            sigs(&requests[2].messages),
            vec!["SIG-2".to_string()],
            "关闭开关后请求只应带当前轮的凭证,实际: {:?}",
            requests[2].messages
        );
        // 轮 2 的请求(第一条工具轮之后):此刻最后一条 assistant 正是轮 1,
        // 它的凭证属于**当前轮的轮内工具循环**,必须原样回传(轮内硬保证)。
        assert_eq!(
            sigs(&requests[1].messages),
            vec!["SIG-1".to_string()],
            "当前轮的凭证必须回传,实际: {:?}",
            requests[1].messages
        );

        // 会话自身**不**被请求副本的剥离波及:历史仍留着凭证(落盘/展示的权威)。
        let session_sigs = sigs(agent.session().messages());
        assert!(
            session_sigs.contains(&"SIG-1".to_string())
                && session_sigs.contains(&"SIG-2".to_string()),
            "剥离只作用于请求副本,session 必须原样保留凭证,实际: {session_sigs:?}"
        );
    }

    /// 与上一条互为正反面(零回归):默认 `preserve_thinking = true` 时,请求里的
    /// 消息必须与会话**逐字相同**——一条 thinking 都不许少。
    #[tokio::test(flavor = "multi_thread")]
    async fn preserve_thinking_true_leaves_the_request_unchanged() {
        use crate::message::{ContentBlock, ThinkingToken};

        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ThinkingBlock {
                    text: "".into(),
                    token: ThinkingToken::Signature("SIG-1".into()),
                },
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "echo".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        // 显式写出 `true`(而非依赖默认)以钉住「默认即保留」这一契约本身。
        let config = AgentConfig {
            preserve_thinking: true,
            ..Default::default()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);

        let stream = agent.run("hi".into()).await.unwrap();
        let _ = collect_events(stream);

        let requests = provider.recorded_requests();
        assert!(
            requests.len() >= 2,
            "the tool loop must issue a second request, got {}",
            requests.len()
        );
        // 第二次请求的 messages 必须含轮 1 的凭证(历史回传是默认行为)。
        let second = &requests[1];
        let has_sig = second.messages.iter().any(|m| {
            m.content.iter().any(|b| {
                matches!(
                    b,
                    ContentBlock::Thinking { token: ThinkingToken::Signature(s), .. } if s == "SIG-1"
                )
            })
        });
        assert!(
            has_sig,
            "保留开启时历史凭证必须原样回传,实际: {:?}",
            second.messages
        );
        // 且与会话快照逐字相同(除最后一条 tool_result 已由循环 append 进 session,
        // 故请求是 session 的前缀:此处断言请求 == 请求触发时刻的 session 视图)。
        let session_msgs = agent.session().messages().to_vec();
        assert!(
            session_msgs.len() >= second.messages.len(),
            "session 至少包含请求时的全部消息"
        );
        assert_eq!(
            second.messages,
            session_msgs[..second.messages.len()].to_vec(),
            "保留开启时请求必须逐字等于会话内容(零回归)"
        );
    }

    /// Provider that returns a fixed sequence of events.
    /// Each call returns the next script; if scripts exhausted, returns empty (EndTurn).
    struct ScriptedProvider {
        scripts: Vec<Vec<ProviderEvent>>,
        call_index: std::sync::Mutex<usize>,
        /// Every `ProviderRequest` handed to `call_stream`, in order.
        /// Lets a test assert on what round N actually sent (e.g. that the
        /// second round carries the first round's thinking block).
        requests: std::sync::Mutex<Vec<crate::provider::ProviderRequest>>,
    }

    impl ScriptedProvider {
        fn new(scripts: Vec<Vec<ProviderEvent>>) -> Self {
            Self {
                scripts,
                call_index: std::sync::Mutex::new(0),
                requests: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn recorded_requests(&self) -> Vec<crate::provider::ProviderRequest> {
            self.requests.lock().unwrap().clone()
        }

        fn calls(&self) -> usize {
            *self.call_index.lock().unwrap()
        }
    }

    #[async_trait]
    impl Provider for ScriptedProvider {
        async fn call_stream(
            &self,
            req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            self.requests.lock().unwrap().push(req);
            let mut idx = self.call_index.lock().unwrap();
            let script = self.scripts.get(*idx).cloned().unwrap_or_else(|| {
                vec![ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                }]
            });
            *idx += 1;
            Ok(futures::stream::iter(script).boxed())
        }
    }

    /// Provider whose call *results* are scripted, so one test can drive an
    /// outright rejection and an in-stream failure through the same retry
    /// budget. It records every request it received for snapshot assertions.
    struct ScriptedResultProvider {
        steps: Vec<Result<Vec<ProviderEvent>, ProviderError>>,
        call_index: std::sync::Mutex<usize>,
        requests: std::sync::Mutex<Vec<crate::provider::ProviderRequest>>,
    }

    impl ScriptedResultProvider {
        fn new(steps: Vec<Result<Vec<ProviderEvent>, ProviderError>>) -> Self {
            Self {
                steps,
                call_index: std::sync::Mutex::new(0),
                requests: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn recorded_requests(&self) -> Vec<crate::provider::ProviderRequest> {
            self.requests.lock().unwrap().clone()
        }

        fn calls(&self) -> usize {
            *self.call_index.lock().unwrap()
        }
    }

    #[async_trait]
    impl Provider for ScriptedResultProvider {
        async fn call_stream(
            &self,
            req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            self.requests.lock().unwrap().push(req);
            let mut idx = self.call_index.lock().unwrap();
            let step = self.steps.get(*idx).cloned().unwrap_or_else(|| {
                Ok(vec![ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                }])
            });
            *idx += 1;
            step.map(|events| futures::stream::iter(events).boxed())
        }
    }

    /// Counts real executions. A failed attempt's half tool call must never
    /// reach it, and an earlier completed tool must not be replayed.
    struct CountingTool {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl Tool for CountingTool {
        fn name(&self) -> &str {
            "count"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "Counts how many times it ran"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ToolResult::text("counted")
        }
        fn metadata(&self) -> ToolMetadata {
            // Read-only on purpose: this test is about retry bookkeeping, not
            // the post-mutation audit gate, which would add another request.
            ToolMetadata {
                read_only: true,
                ..Default::default()
            }
        }
    }

    /// Provider whose first stream never resolves on its own.
    ///
    /// Records that the run actually entered the stream (`entered`), and sets
    /// `dropped` from a guard **inside** the returned stream, so a test can prove
    /// the production side was torn down rather than merely unsubscribed.
    struct PendingProvider {
        entered: Arc<tokio::sync::Notify>,
        dropped: Arc<std::sync::atomic::AtomicBool>,
    }

    /// Signals `dropped` when the stream carrying it is dropped.
    struct DropGuard(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for DropGuard {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl Provider for PendingProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let guard = DropGuard(self.dropped.clone());
            let entered = self.entered.clone();
            let stream = futures::stream::once(async move {
                entered.notify_one();
                std::future::pending::<ProviderEvent>().await
            })
            .chain(futures::stream::once(async move {
                // Reached only if the pending arm somehow yields; keeps the
                // guard alive for the stream's whole lifetime either way.
                drop(guard);
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                }
            }));
            Ok(Box::pin(stream))
        }
    }

    /// A tool that parks while holding its `ToolEvent` sender.
    ///
    /// That keeps the run loop's ToolEvent forwarder waiting on a channel that
    /// is still open, which is exactly the child task a managed close has to
    /// reap (the forwarder is `tokio::spawn`ed inside `act_phase`).
    struct ParkingTool {
        entered: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl Tool for ParkingTool {
        fn name(&self) -> &str {
            "park"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "Parks while holding its event sender"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            self.entered.notify_one();
            std::future::pending::<()>().await;
            ToolResult::text("unreachable")
        }
        fn metadata(&self) -> ToolMetadata {
            ToolMetadata {
                read_only: true,
                ..Default::default()
            }
        }
    }

    struct UpperEchoTool;

    #[async_trait]
    impl Tool for UpperEchoTool {
        fn name(&self) -> &str {
            "upper"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {"text": {"type": "string"}}})
        }
        fn description(&self) -> &str {
            "Uppercases text"
        }
        async fn call(&self, args: serde_json::Value) -> ToolResult {
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            ToolResult::text(text.to_uppercase())
        }
        fn metadata(&self) -> ToolMetadata {
            ToolMetadata {
                read_only: true,
                ..Default::default()
            }
        }
    }

    /// 构造一张内联图片块（payload 大小可控）。
    fn inline_image(path: &str, payload_bytes: usize) -> ContentBlock {
        ContentBlock::Image {
            source: crate::message::ImageSource::Base64 {
                media_type: "image/jpeg".into(),
                data: "A".repeat(payload_bytes),
            },
            detail: Default::default(),
            path: Some(path.to_string()),
        }
    }

    /// 一条含图片的 tool 往返，直接写进 `Session`：
    /// assistant(tool_use) + tool(tool_result{图})。
    fn image_history(path: &str, payload_bytes: usize, copies: usize) -> Vec<Message> {
        let mut messages = vec![Message::user("复刻户型图")];
        for index in 0..copies {
            let id = format!("t{index}");
            messages.push(Message::assistant(vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: "view_image".into(),
                input: serde_json::json!({ "path": path }),
            }]));
            messages.push(Message {
                role: crate::message::Role::Tool,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id,
                    content: vec![
                        ContentBlock::Text(format!("viewed {path}")),
                        inline_image(path, payload_bytes),
                    ],
                    is_error: false,
                }],
            });
        }
        messages
    }

    /// 预置一段图片历史后，实际发出去的请求必须被压到硬阈值以下。
    ///
    /// 端到端证据：投影接在 `think_phase` 的请求构造点上。
    #[tokio::test]
    async fn request_body_stays_under_hard_limit_with_many_images() {
        let provider = Arc::new(ScriptedProvider::new(vec![]));
        let config = AgentConfig {
            request_body_soft_limit: 100_000,
            request_body_hard_limit: 100_000,
            request_keep_full_images: 0,
            ..Default::default()
        };
        let mut session = Session::new();
        session.replace_messages(image_history("same.png", 3_000_000, 3));
        let before = serde_json::to_vec(&session.messages().to_vec())
            .unwrap()
            .len();
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config)
            .with_session(session);

        let events = collect_events_async(agent.run("continue".into()).await.unwrap()).await;
        assert!(!events.is_empty(), "the run must produce events");

        let requests = provider.recorded_requests();
        let last = requests.last().expect("a request must have been issued");
        let body = serde_json::to_vec(&last.messages).unwrap();
        assert!(
            before > 8_000_000,
            "fixture must exceed the limit, got {before}"
        );
        assert!(
            body.len() <= 100_000,
            "request body {} must be projected under the 100000-byte hard limit",
            body.len()
        );
    }

    /// 阶梯最后一级：降级到底仍超硬阈值时必须**本地报错且不发送**。
    ///
    /// 场景：图片没有 `path`（旧数据）→ 既不能去重也不能占位（占位等于永久
    /// 丢失，模型无法重取）；又没有可用缩放器 → 无从降级。此时发出去只会
    /// 换来网关的 413，错误信息还远离真正成因。
    #[tokio::test]
    async fn oversized_body_is_refused_locally_instead_of_hitting_the_gateway() {
        let provider = Arc::new(ScriptedProvider::new(vec![]));
        let config = AgentConfig {
            request_body_soft_limit: 100_000,
            request_body_hard_limit: 100_000,
            request_keep_full_images: 0,
            ..Default::default()
        };
        let mut session = Session::new();
        // 无 path 的图片：不去重、不占位，因此降级无从下手。
        session.replace_messages(vec![
            Message::user("look"),
            Message::assistant(vec![ContentBlock::ToolUse {
                id: "t1".into(),
                name: "view_image".into(),
                input: serde_json::json!({ "path": "a.png" }),
            }]),
            Message {
                role: crate::message::Role::Tool,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: vec![
                        ContentBlock::Text("viewed".into()),
                        ContentBlock::Image {
                            source: crate::message::ImageSource::Base64 {
                                media_type: "image/png".into(),
                                data: "A".repeat(3_000_000),
                            },
                            detail: Default::default(),
                            path: None,
                        },
                    ],
                    is_error: false,
                }],
            },
        ]);
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config)
            .with_session(session);

        let events = collect_events_async(agent.run("continue".into()).await.unwrap()).await;

        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::Error(AgentError::RequestTooLarge { .. }))),
            "must report the oversized body locally, got {events:?}"
        );
        assert!(
            provider.recorded_requests().is_empty(),
            "an over-limit body must not be sent to the provider"
        );
    }

    /// 请求体必须遵守单请求图片张数上限：超出的旧图变占位，且会话历史逐字不变。
    ///
    /// 这是整套改动的价值终点。上游网关按**张数**拒绝请求
    /// （`400 too many images: maximum allowed for model X is 10, got 11`），而
    /// 十一张小截图的字节数远低于软阈值，字节阶梯一级都不会触发。没有这条裁剪，
    /// 历史攒到第 11 张之后每一轮都会 400 —— 且因为历史图片每轮都要重发，这个
    /// 状态是**粘滞**的，会话直接不可用。
    ///
    /// 字节阈值放到极宽，确保这条用例只测张数维度，不靠体积降级蒙对。
    #[tokio::test]
    async fn the_request_body_respects_the_image_limit() {
        let provider = Arc::new(ScriptedProvider::new(vec![]));
        let config = AgentConfig {
            request_body_soft_limit: usize::MAX,
            request_body_hard_limit: usize::MAX,
            request_keep_full_images: 0,
            request_max_images: Some(3),
            ..Default::default()
        };
        let mut session = Session::new();
        session.replace_messages(vec![{
            let mut message = Message::user("imgs");
            message.content = vec![
                inline_image("a.png", 64),
                inline_image("b.png", 64),
                inline_image("c.png", 64),
                inline_image("d.png", 64),
            ];
            message
        }]);
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config)
            .with_session(session);

        let _ = collect_events_async(agent.run("continue".into()).await.unwrap()).await;

        let requests = provider.recorded_requests();
        let sent = requests.last().expect("a request must be sent");
        let images = count_images(&sent.messages);
        assert!(
            images <= 3,
            "sent request carried {images} images, cap is 3"
        );
        let text = serde_json::to_string(&sent.messages).unwrap();
        assert!(
            text.contains("[图片已省略: a.png]"),
            "the oldest image must be placeheld, got {text}"
        );
        assert!(
            text.contains("d.png"),
            "the newest image must survive, got {text}"
        );
    }

    /// 张数超限被裁时，提示必须说明「因模型上限」并给出那个值。
    ///
    /// 只说「省略了几张」会让用户看到图片变少却找不到原因：「省略」既可能是
    /// 张数上限，也可能是字节阶梯去重/缩图/占位。断言必须钉住**实际的上限
    /// 数字**——只断言含「上限」二字，在 cap 为 `None` 时也会通过（那时代码
    /// 根本不该带这段说明），钉不住东西。
    #[tokio::test]
    async fn a_trimmed_request_explains_the_model_image_cap() {
        let provider = Arc::new(ScriptedProvider::new(vec![]));
        // 字节阈值放到极宽：本用例只测张数维度，不靠体积降级蒙对。
        let config = AgentConfig {
            request_body_soft_limit: usize::MAX,
            request_body_hard_limit: usize::MAX,
            request_keep_full_images: 0,
            request_max_images: Some(10),
            ..Default::default()
        };
        let mut session = Session::new();
        session.replace_messages(vec![{
            let mut message = Message::user("imgs");
            message.content = (0..11)
                .map(|index| inline_image(&format!("img{index}.png"), 64))
                .collect();
            message
        }]);
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config)
            .with_session(session);

        let events = collect_events_async(agent.run("continue".into()).await.unwrap()).await;

        let notice = events
            .iter()
            .find_map(|event| match event {
                AgentEvent::Notice {
                    level: NoticeLevel::Info,
                    text,
                } if text.contains("最多") => Some(text.clone()),
                _ => None,
            })
            .expect("a trim must emit an info notice naming the model image cap");

        assert!(
            notice.contains("10"),
            "the notice should name the actual limit, got: {notice}"
        );
        // 仍然只有一条提示：补的是原因，不是新增一条。
        let notices = events
            .iter()
            .filter(|event| matches!(event, AgentEvent::Notice { .. }))
            .count();
        assert_eq!(
            notices, 1,
            "the trim must still emit exactly one notice, got {notices}: {events:?}"
        );
    }

    /// 数请求里真正的图片块数（含 `ToolResult.content` 内嵌的那些）。
    ///
    /// 上游数的是块数而不是不同 `path` 数：同一张图发两遍照样算两张。
    fn count_images(messages: &[Message]) -> usize {
        messages
            .iter()
            .map(|message| {
                message
                    .content
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Image { .. } => 1,
                        ContentBlock::ToolResult { content, .. } => content
                            .iter()
                            .filter(|inner| matches!(inner, ContentBlock::Image { .. }))
                            .count(),
                        _ => 0,
                    })
                    .sum::<usize>()
            })
            .sum()
    }

    /// 投影只改请求副本：`session` 里的历史必须逐字不变。
    #[tokio::test]
    async fn session_history_is_not_mutated_by_projection() {
        let provider = Arc::new(ScriptedProvider::new(vec![]));
        let config = AgentConfig {
            request_body_soft_limit: 100_000,
            request_body_hard_limit: 100_000,
            request_keep_full_images: 0,
            ..Default::default()
        };
        let mut session = Session::new();
        session.replace_messages(image_history("same.png", 3_000_000, 3));
        let before = serde_json::to_vec(&session.messages().to_vec()).unwrap();
        // 去掉尾部 `]`，只比较「这段历史自身」是否被逐字保留。
        let before_slice = |bytes: &Vec<u8>| bytes[..bytes.len() - 1].to_vec();
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config)
            .with_session(session);

        let events = collect_events_async(agent.run("continue".into()).await.unwrap()).await;
        assert!(!events.is_empty(), "the run must produce events");

        // `run` 会在这段历史之后**追加**本轮的 user prompt 与 assistant 回复，
        // 这是正常行为；投影本身不得改动已经存在的前缀。
        let after = serde_json::to_vec(&agent.session().messages().to_vec()).unwrap();
        assert!(
            after.starts_with(&before_slice(&before)),
            "projection must not rewrite the existing history"
        );

        // 更强的判据：三张图的完整 payload 仍在会话里。
        let payloads: Vec<usize> = agent
            .session()
            .messages()
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                ContentBlock::ToolResult { content, .. } => Some(content),
                _ => None,
            })
            .flat_map(|content| content.iter())
            .filter_map(|b| match b {
                ContentBlock::Image {
                    source: crate::message::ImageSource::Base64 { data, .. },
                    ..
                } => Some(data.len()),
                _ => None,
            })
            .collect();
        assert_eq!(payloads, vec![3_000_000, 3_000_000, 3_000_000]);
    }

    fn collect_events(stream: BoxStream<'static, AgentEvent>) -> Vec<AgentEvent> {
        futures::executor::block_on_stream(stream).collect()
    }

    /// Clone a recorded request with the per-attempt correlation id cleared, for
    /// snapshot-equality assertions: every retry reissues the same semantic
    /// request but must carry a fresh `request_id` (so the server-side abort
    /// can only ever cancel the attempt that issued it).
    fn without_request_id(mut req: ProviderRequest) -> ProviderRequest {
        req.request_id = None;
        req
    }

    /// A provider whose response is fed event-by-event from the test, so the
    /// test knows precisely when the stream has been consumed. Used to place an
    /// interjection deterministically inside a request's lifetime.
    struct FedProvider {
        tx: tokio::sync::Mutex<Option<mpsc::Sender<ProviderEvent>>>,
        seen: std::sync::Mutex<Vec<Vec<Message>>>,
    }

    impl FedProvider {
        fn new() -> Self {
            Self {
                tx: tokio::sync::Mutex::new(None),
                seen: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn request_count(&self) -> usize {
            self.seen.lock().unwrap().len()
        }

        fn messages_of(&self, index: usize) -> Vec<Message> {
            self.seen.lock().unwrap()[index].clone()
        }

        /// Wait until request `index` is open, then hand it one event.
        ///
        /// A `Stop` closes the stream: `ReceiverStream` only ends once every
        /// sender is dropped, so leaving the sender alive would make the
        /// provider stream (and therefore the agent loop) hang forever.
        async fn feed_to(&self, index: usize, event: ProviderEvent) {
            let mut event = Some(event);
            let is_stop = matches!(event.as_ref().unwrap(), ProviderEvent::Stop { .. });
            loop {
                if self.request_count() > index {
                    let mut guard = self.tx.lock().await;
                    if let Some(tx) = guard.as_ref() {
                        tx.send(event.take().unwrap()).await.unwrap();
                        if is_stop {
                            *guard = None;
                        }
                        return;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
    }

    #[async_trait]
    impl Provider for FedProvider {
        async fn call_stream(
            &self,
            req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            self.seen.lock().unwrap().push(req.messages.clone());
            let (tx, rx) = mpsc::channel(8);
            *self.tx.lock().await = Some(tx);
            Ok(tokio_stream::wrappers::ReceiverStream::new(rx).boxed())
        }
    }

    /// Wait until `provider` has opened request `index`.
    async fn wait_for_request(provider: &FedProvider, index: usize) {
        for _ in 0..600 {
            if provider.request_count() > index {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("request {index} never opened");
    }

    /// A read-only tool that always succeeds, so the loop round-trips through
    /// ACT and comes back to the top of the loop (the loop-top drain), never
    /// reaching the `EndTurn` check.
    struct NoopTool;

    #[async_trait]
    impl Tool for NoopTool {
        fn name(&self) -> &str {
            "noop"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "Does nothing"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            ToolResult::text("noop")
        }
        fn metadata(&self) -> ToolMetadata {
            ToolMetadata {
                read_only: true,
                ..Default::default()
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn interjection_lands_in_context_before_the_next_request() {
        let provider = Arc::new(FedProvider::new());
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(NoopTool));
        let mut agent = Agent::new(provider.clone(), Arc::new(tools), AgentConfig::default());

        let stream = agent.run("original task".into()).await.unwrap();
        let collector = tokio::spawn(async move { collect_events_async(stream).await });

        // Request 1 asks for a tool. The loop then goes through ACT and returns
        // to the top, which is where the loop-top drain runs.
        wait_for_request(&provider, 0).await;
        agent.interject("also check the logs".into(), None).unwrap();
        provider
            .feed_to(
                0,
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "noop".into(),
                },
            )
            .await;
        provider
            .feed_to(
                0,
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: "{}".into(),
                },
            )
            .await;
        provider
            .feed_to(0, ProviderEvent::ToolUseEnd { id: "t1".into() })
            .await;
        provider
            .feed_to(
                0,
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            )
            .await;

        wait_for_request(&provider, 1).await;

        let events_so_far = provider.request_count();
        let second = provider.messages_of(1);
        let injected = second
            .iter()
            .find(|m| {
                m.content.iter().any(
                    |b| matches!(b, ContentBlock::Text(t) if t.contains("also check the logs")),
                )
            })
            .unwrap_or_else(|| panic!("request 1 of {events_so_far} must carry the interjection"));
        assert!(
            injected
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text(t) if t.contains("without repeating"))),
            "the interjection must carry the prefix: {injected:?}"
        );

        provider
            .feed_to(
                1,
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            )
            .await;
        let events = collector.await.unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::InterjectionAccepted { .. })),
            "expected InterjectionAccepted: {events:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn interjection_before_end_turn_keeps_the_turn_alive() {
        let provider = Arc::new(FedProvider::new());
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );

        let stream = agent.run("task".into()).await.unwrap();
        let collector = tokio::spawn(async move { collect_events_async(stream).await });

        // Deliver the interjection while the only request is still open, then
        // let that request finish with no tool call. Without the EndTurn drain
        // the run ends here and only one request is ever made.
        wait_for_request(&provider, 0).await;
        agent.interject("one more thing".into(), None).unwrap();
        provider
            .feed_to(
                0,
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            )
            .await;

        for _ in 0..600 {
            if provider.request_count() >= 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(
            provider.request_count(),
            2,
            "the interjection must open a second request instead of ending the turn"
        );
        provider
            .feed_to(
                1,
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            )
            .await;

        let events = collector.await.unwrap();

        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::InterjectionAccepted { .. })),
            "expected InterjectionAccepted: {events:?}"
        );
        let second = provider.messages_of(1);
        assert!(
            second.iter().any(|m| m.content.iter().any(|b| matches!(
                b, ContentBlock::Text(t) if t.contains("one more thing")
            ))),
            "the follow-up request must carry the interjection: {second:?}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Done {
                    reason: DoneReason::EndTurn
                })
            ),
            "the turn must still finish: {events:?}"
        );
    }

    /// The default (current-thread) runtime is load-bearing: `run()` spawns the
    /// loop, and the spawned task only advances when this task yields. A
    /// multi-thread runtime let the loop reach its first inbox drain before the
    /// cancel below landed, turning the pin into a scheduling race.
    #[tokio::test]
    async fn cancel_returns_unconsumed_interjections_before_cancelled() {
        let provider = Arc::new(StallOnceThenSucceedProvider::new());
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), fast_stall_config());

        let stream = agent.run("task".into()).await.unwrap();
        // Clone the handle, then cancel: the stream (and so the run) is owned by
        // the consumer task, which is spawned here so this task stays free to
        // cancel and inspect.
        let handle = agent.inbox_handle().expect("handle after run starts");
        let collector = tokio::spawn(async move { collect_events_async(stream).await });

        handle
            .interject("never consumed".into(), Some("tag-9".into()))
            .unwrap();
        // Cancel at the ACT check: no call reaches the provider yet (the first
        // call's idle timeout is 50ms in `fast_stall_config`).
        agent.cancel();

        let events = collector.await.unwrap();

        let returned_at = events.iter().position(|e| {
            matches!(e, AgentEvent::InterjectionsReturned { items }
                if items.len() == 1
                   && items[0].text == "never consumed"
                   && items[0].tag.as_deref() == Some("tag-9"))
        });
        let cancelled_at = events
            .iter()
            .position(|e| matches!(e, AgentEvent::Cancelled));

        assert!(
            returned_at.is_some(),
            "the unconsumed interjection must come back: {events:?}"
        );
        assert!(cancelled_at.is_some(), "expected Cancelled: {events:?}");
        assert!(
            returned_at.unwrap() < cancelled_at.unwrap(),
            "InterjectionsReturned must precede Cancelled: {events:?}"
        );
    }

    #[test]
    fn inbox_assigns_monotonic_seq_and_rejects_when_full() {
        let mut inbox = Inbox::new();
        assert_eq!(inbox.push("a".into(), None).unwrap(), 1);
        assert_eq!(inbox.push("b".into(), Some("tag-1".into())).unwrap(), 2);
        assert!(!inbox.is_empty());
        for i in 0..(Inbox::CAPACITY - 2) {
            inbox.push(format!("m{i}"), None).unwrap();
        }
        assert_eq!(
            inbox.push("overflow".into(), None),
            Err(InterjectError::Full)
        );
        assert_eq!(inbox.len(), Inbox::CAPACITY);
        let drained = inbox.drain_all();
        assert_eq!(drained.len(), Inbox::CAPACITY);
        assert_eq!(drained[0].text, "a");
        assert_eq!(drained[1].tag.as_deref(), Some("tag-1"));
        assert!(inbox.drain_all().is_empty());
    }

    #[tokio::test]
    async fn interject_before_first_run_reports_not_running() {
        let provider = ScriptedProvider::new(vec![]);
        let agent = Agent::new(
            Arc::new(provider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );
        assert!(matches!(
            agent.interject("late".into(), None),
            Err(InterjectError::NotRunning)
        ));
        assert!(agent.inbox_handle().is_none());
    }

    #[tokio::test]
    async fn interject_after_run_starts_is_accepted_in_order() {
        let provider = ScriptedProvider::new(vec![vec![ProviderEvent::Stop {
            reason: StopReason::EndTurn,
        }]]);
        let mut agent = Agent::new(
            Arc::new(provider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );
        let stream = agent.run("hello".into()).await.unwrap();
        assert_eq!(agent.interject("first".into(), None).unwrap(), 1);
        assert_eq!(
            agent.interject("second".into(), Some("t".into())).unwrap(),
            2
        );
        let handle = agent.inbox_handle().expect("handle after run starts");
        assert_eq!(handle.lock().len(), 2);
        drop(stream);
    }

    #[tokio::test]
    async fn session_basic_ops_and_last_input_tracking() {
        let mut s = Session::new();
        assert!(s.is_empty());
        s.push(Message::user("hi"));
        assert_eq!(s.len(), 1);
        s.truncate(0);
        assert!(s.is_empty());

        let mut session = Session::new();
        assert_eq!(session.last_input_tokens(), None);
        session.set_last_input_tokens(Some(160_000));
        assert_eq!(session.last_input_tokens(), Some(160_000));
        session.set_last_input_tokens(None);
        assert_eq!(session.last_input_tokens(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_terminates_on_end_turn_no_tools() {
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("Hello".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(matches!(events.first(), Some(AgentEvent::Start)));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::AssistantText(t) if t == "Hello"))
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_continues_after_max_tokens() {
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("partial".into()),
                ProviderEvent::Stop {
                    reason: StopReason::MaxTokens,
                },
            ],
            vec![
                ProviderEvent::TextDelta(" complete".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let events = collect_events(agent.run("write a file".into()).await.unwrap());

        assert!(
            events.iter().any(
                |event| matches!(event, AgentEvent::AssistantText(text) if text == " complete")
            )
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    /// A consumer that renders more slowly than the provider streams must still
    /// observe every text delta. Regression: `accumulate_provider_stream`
    /// forwarded deltas with a lossy `try_send` into a 64-slot channel, so a
    /// lagging UI silently lost the tail of long messages.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lagging_consumer_still_receives_every_text_delta() {
        use futures::StreamExt;

        const TOTAL: usize = 2000;
        let mut script: Vec<ProviderEvent> = (0..TOTAL)
            .map(|i| ProviderEvent::TextDelta(format!("{i},")))
            .collect();
        script.push(ProviderEvent::Stop {
            reason: StopReason::EndTurn,
        });
        let provider = ScriptedProvider::new(vec![script]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let mut stream = agent.run("hi".into()).await.unwrap();
        let mut received = String::new();
        let mut count = 0usize;
        while let Some(ev) = stream.next().await {
            if let AgentEvent::AssistantText(t) = ev {
                received.push_str(&t);
                count += 1;
                // Model a UI that renders more slowly than the provider emits.
                if count.is_multiple_of(16) {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            }
        }

        assert_eq!(
            count, TOTAL,
            "every streamed delta must reach the consumer, even when it lags"
        );
        let expected: String = (0..TOTAL).map(|i| format!("{i},")).collect();
        assert_eq!(received, expected);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_does_not_report_abnormal_stop_as_end_turn() {
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("partial".into()),
            ProviderEvent::Stop {
                reason: StopReason::Other("idle timeout".into()),
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let events = collect_events(agent.run("write a file".into()).await.unwrap());

        assert!(!matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_executes_tool_and_loops() {
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("Let me uppercase".into()),
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"text":"#.to_string(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#""hi"}"#.to_string(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("Result: HI".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default());

        let stream = agent.run("uppercase hi".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolCall { name, .. } if name == "upper"))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolResult { result, .. } if !result.is_error))
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_handles_tool_not_found() {
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "ghost".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("ok".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let stream = agent.run("call ghost".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolResult { result, .. } if result.is_error))
        );
        let session = agent.session();
        let tool_result_message = session
            .messages()
            .iter()
            .find(|message| message.role == Role::Tool)
            .unwrap();
        assert!(matches!(
            tool_result_message.content.as_slice(),
            [ContentBlock::ToolResult { tool_use_id, is_error: true, .. }] if tool_use_id == "t1"
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_reports_provider_stream_stop_as_error() {
        // A malformed SSE payload is a non-retryable transport failure: it must
        // surface as a terminal Error, never as a retry.
        let provider = ScriptedProvider::new(vec![vec![ProviderEvent::StreamError(
            ProviderError::Stream("stream error: invalid SSE payload".into()),
        )]]);
        let mut agent = Agent::new(
            Arc::new(provider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );

        let events = collect_events(agent.run("hello".into()).await.unwrap());
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::Error(AgentError::Provider(ProviderError::Stream(message)))
                if message.contains("invalid SSE payload")
        )));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AgentEvent::Done { .. }))
        );
    }

    /// Fails the first call with a request timeout, succeeds afterwards.
    struct TimeoutOnceThenSucceedProvider {
        calls: std::sync::Mutex<u32>,
    }

    impl TimeoutOnceThenSucceedProvider {
        fn new() -> Self {
            Self {
                calls: std::sync::Mutex::new(0),
            }
        }
    }

    #[async_trait]
    impl Provider for TimeoutOnceThenSucceedProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            let stream = if *calls == 1 {
                futures::stream::iter(vec![
                    ProviderEvent::TextDelta("stale".into()),
                    ProviderEvent::StreamError(ProviderError::Network(
                        "stream error: timed out".into(),
                    )),
                ])
                .boxed()
            } else {
                futures::stream::iter(vec![
                    ProviderEvent::TextDelta("fresh".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ])
                .boxed()
            };
            Ok(stream)
        }
    }

    /// Call 1 stalls, call 2 times out, call 3 succeeds. Proves the retry budget
    /// is shared between the two failure modes rather than granted separately.
    struct StallThenTimeoutThenSucceedProvider {
        calls: std::sync::Mutex<u32>,
    }

    impl StallThenTimeoutThenSucceedProvider {
        fn new() -> Self {
            Self {
                calls: std::sync::Mutex::new(0),
            }
        }
    }

    #[async_trait]
    impl Provider for StallThenTimeoutThenSucceedProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            let stream = match *calls {
                1 => futures::stream::iter(vec![ProviderEvent::TextDelta("stale".into())])
                    .chain(futures::stream::pending())
                    .boxed(),
                2 => futures::stream::iter(vec![ProviderEvent::StreamError(
                    ProviderError::Network("stream error: timed out".into()),
                )])
                .boxed(),
                _ => futures::stream::iter(vec![
                    ProviderEvent::TextDelta("fresh".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ])
                .boxed(),
            };
            Ok(stream)
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_shares_one_retry_budget_across_stall_and_timeout() {
        let provider = Arc::new(StallThenTimeoutThenSucceedProvider::new());
        let calls = provider.clone();
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        // One stall + one timeout = 2 of the shared 3-retry budget, then success.
        assert_eq!(*calls.calls.lock().unwrap(), 3);
        let causes: Vec<RetryCause> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry { cause, .. } => Some(*cause),
                _ => None,
            })
            .collect();
        assert_eq!(
            causes,
            vec![RetryCause::IdleStall, RetryCause::RequestTimeout],
            "the budget is shared, and each retry names its own cause: {events:?}"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    /// Fails the first `fail_for` calls with `errors[i]`, then succeeds. Used to
    /// drive the outright-rejection retry path (429 / 5xx / network).
    struct ErrOnceThenSucceedProvider {
        calls: std::sync::Mutex<u32>,
        errors: Vec<ProviderError>,
    }

    impl ErrOnceThenSucceedProvider {
        fn new(errors: Vec<ProviderError>) -> Self {
            Self {
                calls: std::sync::Mutex::new(0),
                errors,
            }
        }
    }

    #[async_trait]
    impl Provider for ErrOnceThenSucceedProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            let index = (*calls - 1) as usize;
            if let Some(error) = self.errors.get(index) {
                return Err(error.clone());
            }
            Ok(futures::stream::iter(vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed())
        }
    }

    /// A rate-limited rejection is resent and succeeds; the retry is announced
    /// with its own cause so the backoff is never a silent freeze.
    ///
    /// A 429 backs off a 5s floor, so this test runs on the
    /// paused clock and asserts the *observed* wait instead of burning five real
    /// seconds — the floor is the requirement, the wall clock is not.
    #[tokio::test(start_paused = true)]
    async fn agent_retries_a_rate_limited_rejection_and_completes() {
        let provider = Arc::new(ErrOnceThenSucceedProvider::new(vec![
            ProviderError::RateLimited,
        ]));
        let calls = provider.clone();
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let started = tokio::time::Instant::now();
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;
        let waited = started.elapsed();
        assert!(
            waited >= std::time::Duration::from_secs(5),
            "a 429 must back off for at least the 5s floor, waited {waited:?}"
        );

        assert_eq!(
            *calls.calls.lock().unwrap(),
            2,
            "one rejection + one success"
        );
        let causes: Vec<RetryCause> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry { cause, .. } => Some(*cause),
                _ => None,
            })
            .collect();
        assert_eq!(causes, vec![RetryCause::RateLimited], "{events:?}");
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    /// A server-side 5xx and a pre-response network break are both retried.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_retries_server_error_and_network_breaks() {
        let provider = Arc::new(ErrOnceThenSucceedProvider::new(vec![
            ProviderError::Server("500: boom".into()),
            ProviderError::Network("connection reset".into()),
        ]));
        let calls = provider.clone();
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(*calls.calls.lock().unwrap(), 3);
        let causes: Vec<RetryCause> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry { cause, .. } => Some(*cause),
                _ => None,
            })
            .collect();
        assert_eq!(
            causes,
            vec![RetryCause::ServerError, RetryCause::NetworkError],
            "{events:?}"
        );
    }

    /// An `InvalidRequest` is deterministic, so it must NOT be resent: repeating
    /// it can only burn three backoffs before the identical failure.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_deterministic_invalid_request_is_not_retried() {
        let provider = Arc::new(ErrOnceThenSucceedProvider::new(vec![
            ProviderError::InvalidRequest("400: bad".into()),
        ]));
        let calls = provider.clone();
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(
            *calls.calls.lock().unwrap(),
            1,
            "a deterministic rejection must fail on the first attempt"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ProviderRetry { .. })),
            "no retry may be announced for a deterministic failure: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::Error(AgentError::Provider(_))))
        );
    }

    /// An auth failure never resolves by waiting, so it stays terminal.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_auth_failure_is_not_retried() {
        let provider = Arc::new(ErrOnceThenSucceedProvider::new(vec![ProviderError::Auth(
            "401: nope".into(),
        )]));
        let calls = provider.clone();
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(*calls.calls.lock().unwrap(), 1);
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ProviderRetry { .. }))
        );
    }

    /// A rate limit that never clears exhausts the budget and then reports the
    /// error, instead of looping forever.
    ///
    /// The three 429 retries schedule 5s + 10s + 20s, so
    /// this runs on the paused clock and asserts the whole schedule rather than
    /// sleeping 35 real seconds.
    #[tokio::test(start_paused = true)]
    async fn an_unrelenting_rate_limit_exhausts_the_budget_then_reports() {
        let provider = Arc::new(ErrOnceThenSucceedProvider::new(vec![
            ProviderError::RateLimited,
            ProviderError::RateLimited,
            ProviderError::RateLimited,
            ProviderError::RateLimited,
        ]));
        let calls = provider.clone();
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let started = tokio::time::Instant::now();
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;
        let waited = started.elapsed();
        assert_eq!(
            waited,
            std::time::Duration::from_secs(35),
            "three 429 retries must schedule 5s + 10s + 20s"
        );

        // Initial attempt + the 3-retry limit.
        assert_eq!(*calls.calls.lock().unwrap(), 4);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AgentEvent::ProviderRetry { .. }))
                .count(),
            3
        );
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::Error(AgentError::Provider(ProviderError::RateLimited))
        )));
    }

    /// Every call fails with a request timeout, so retries are always exhausted.
    struct AlwaysTimeoutProvider {
        calls: std::sync::Mutex<u32>,
    }

    impl AlwaysTimeoutProvider {
        fn new() -> Self {
            Self {
                calls: std::sync::Mutex::new(0),
            }
        }
    }

    #[async_trait]
    impl Provider for AlwaysTimeoutProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            *self.calls.lock().unwrap() += 1;
            let stream = futures::stream::iter(vec![ProviderEvent::StreamError(
                ProviderError::Network("stream error: timed out".into()),
            )])
            .boxed();
            Ok(stream)
        }
    }

    /// A request deadline is transient: the turn must survive it.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_retries_a_request_timeout_and_completes() {
        let provider = Arc::new(TimeoutOnceThenSucceedProvider::new());
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        // The retry is announced, with a cause that names the timeout.
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ProviderRetry {
                    attempt: 1,
                    max: 3,
                    cause: RetryCause::RequestTimeout,
                    ..
                }
            )),
            "expected a RequestTimeout ProviderRetry, got: {events:?}"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
        assert!(
            !events.iter().any(|e| matches!(
                e,
                AgentEvent::Done {
                    reason: DoneReason::Interrupted { .. }
                } | AgentEvent::Error(_)
            )),
            "a transient timeout must not surface as Interrupted/Error: {events:?}"
        );
        // The timed-out partial ("stale") is NOT committed: only "fresh" is kept.
        let session = agent.session();
        let assistants: Vec<&str> = session
            .messages()
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                ContentBlock::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistants, vec!["fresh"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_exhausts_timeout_retries_then_reports_interruption() {
        let provider = Arc::new(AlwaysTimeoutProvider::new());
        let calls = provider.clone();
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        // 1 initial attempt + 3 retries.
        assert_eq!(*calls.calls.lock().unwrap(), 4);
        let retries = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::ProviderRetry { .. }))
            .count();
        assert_eq!(retries, 3, "expected 3 retries, got: {events:?}");
        match events.last() {
            Some(AgentEvent::Done {
                reason: DoneReason::Interrupted { reason },
            }) => assert_eq!(reason, "request timeout after 3 retries"),
            other => panic!("expected Interrupted after retries, got: {other:?}"),
        }
    }

    /// A transport break inside the stream (a typed `Connection`, i.e. a
    /// dropped socket rather than a timeout) is transient: it is resent and the
    /// turn completes. The old policy treated this as terminal; the regression
    /// guard is the successful completion after one announced retry.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_retries_a_stream_connection_break_and_completes() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("stale".into()),
                ProviderEvent::StreamError(ProviderError::Connection(
                    "stream error: connection reset by peer".into(),
                )),
            ],
            vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        let causes: Vec<RetryCause> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry { cause, .. } => Some(*cause),
                _ => None,
            })
            .collect();
        assert_eq!(
            causes,
            vec![RetryCause::NetworkError],
            "a connection break reuses the existing network-error cause: {events:?}"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
        assert!(
            !format!("{:?}", agent.session().messages()).contains("stale"),
            "the failed attempt's partial must not be committed"
        );
    }

    /// The brief's canonical regression: a stream-level server fault followed
    /// by a clean answer. Before this task the fault was terminal.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_retries_a_stream_server_error_and_completes() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("stale".into()),
                ProviderEvent::StreamError(ProviderError::Server("overloaded".into())),
            ],
            vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), fast_stall_config());
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::ProviderRetry {
                cause: RetryCause::ServerError,
                ..
            }
        )));
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
        assert!(!format!("{:?}", agent.session().messages()).contains("stale"));
    }

    /// A rate limit delivered *inside* the stream (an SSE error frame) is just
    /// as transient as an HTTP 429 before the response.
    ///
    /// The 429 floor applies to the stream path too, so the
    /// test runs on the paused clock and asserts the observed 5s wait.
    #[tokio::test(start_paused = true)]
    async fn agent_retries_a_stream_rate_limit_and_completes() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("stale".into()),
                ProviderEvent::StreamError(ProviderError::RateLimited),
            ],
            vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), fast_stall_config());
        let started = tokio::time::Instant::now();
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;
        let waited = started.elapsed();
        assert_eq!(
            waited,
            std::time::Duration::from_secs(5),
            "a stream-level 429 must back off off the 5s floor"
        );
        let causes: Vec<RetryCause> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry { cause, .. } => Some(*cause),
                _ => None,
            })
            .collect();
        assert_eq!(causes, vec![RetryCause::RateLimited], "{events:?}");
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
        assert!(
            !format!("{:?}", agent.session().messages()).contains("stale"),
            "the failed attempt's partial must not be committed"
        );
    }

    /// A stream that closes without any terminal `Stop` is an incomplete
    /// response: the accumulator reports it as a typed `Connection` failure, and
    /// the agent retries it instead of committing half an answer.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_retries_a_stream_that_ends_without_a_stop() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            // Natural EOF, no Stop event: the accumulator must classify it.
            vec![ProviderEvent::TextDelta("stale".into())],
            vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), fast_stall_config());
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        let causes: Vec<RetryCause> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry { cause, .. } => Some(*cause),
                _ => None,
            })
            .collect();
        assert_eq!(
            causes,
            vec![RetryCause::NetworkError],
            "a no-Stop EOF must classify as a connection break and be retried: {events:?}"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
        assert!(
            !format!("{:?}", agent.session().messages()).contains("stale"),
            "an incomplete response must never be committed"
        );
    }

    /// Every attempt fails in-stream with the same server fault: the budget is
    /// 3 retries (4 calls total), and the terminal error is reported exactly
    /// once with the original classification.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_exhausts_stream_retries_then_reports_the_original_error() {
        struct AlwaysStreamError {
            calls: std::sync::Mutex<u32>,
        }
        #[async_trait]
        impl Provider for AlwaysStreamError {
            async fn call_stream(
                &self,
                _req: ProviderRequest,
            ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
                *self.calls.lock().unwrap() += 1;
                Ok(futures::stream::iter(vec![
                    ProviderEvent::TextDelta("stale".into()),
                    ProviderEvent::StreamError(ProviderError::Server("overloaded".into())),
                ])
                .boxed())
            }
        }

        let provider = Arc::new(AlwaysStreamError {
            calls: std::sync::Mutex::new(0),
        });
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            fast_stall_config(),
        );
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(
            *provider.calls.lock().unwrap(),
            4,
            "initial attempt + 3 retries"
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AgentEvent::ProviderRetry { .. }))
                .count(),
            3
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(
                    e,
                    AgentEvent::Error(AgentError::Provider(ProviderError::Server(_)))
                ))
                .count(),
            1,
            "the terminal error must be reported exactly once: {events:?}"
        );
        assert!(
            !agent
                .session()
                .messages()
                .iter()
                .any(|m| m.role == Role::Assistant),
            "no failed partial may be committed"
        );
        // A spent budget ends the run exactly once, through the Error above —
        // never an additional Done. Without this, a double terminal event
        // (Error *and* Done) would still satisfy every other assertion.
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "an exhausted retry budget must not also report Done: {events:?}"
        );
    }

    /// A rejection before the response and failures inside the response draw
    /// from the SAME budget: a cause switch must not refill it.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_shares_one_budget_across_request_and_stream_failures() {
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            Err(ProviderError::Server("500: boom".into())),
            Ok(vec![ProviderEvent::StreamError(ProviderError::Network(
                "stream error: timed out".into(),
            ))]),
            Ok(vec![ProviderEvent::StreamError(ProviderError::Server(
                "overloaded".into(),
            ))]),
            Ok(vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]),
        ]));
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            fast_stall_config(),
        );
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(provider.calls(), 4, "3 shared retries then success");
        // Every retry resends the SAME immutable operation snapshot: no cause
        // switch may mutate the request (e.g. drop a tool result or append a
        // duplicate user message). The per-attempt correlation id is the one
        // field that legitimately differs between attempts.
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 4);
        let first = format!("{:?}", without_request_id(requests[0].clone()));
        assert!(
            requests
                .iter()
                .all(|req| format!("{:?}", without_request_id(req.clone())) == first),
            "each retry must resend the identical operation snapshot"
        );
        // The correlation id is the one field that legitimately differs: every
        // attempt must get its own, or a server-side abort of a stale attempt
        // could cancel the fresh one.
        for pair in requests.windows(2) {
            assert_ne!(
                pair[0].request_id, pair[1].request_id,
                "consecutive attempts must carry distinct request_ids: {pair:?}"
            );
            assert!(
                pair[0].request_id.is_some() && pair[1].request_id.is_some(),
                "every attempt must carry a request_id"
            );
        }
        let causes: Vec<RetryCause> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry { cause, .. } => Some(*cause),
                _ => None,
            })
            .collect();
        assert_eq!(
            causes,
            vec![
                RetryCause::ServerError,
                RetryCause::RequestTimeout,
                RetryCause::ServerError
            ],
            "the budget is shared across causes: {events:?}"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    /// `provider_error_retry_limit = 0` still means "do not retry", now
    /// including failures discovered inside the stream.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_zero_provider_error_limit_disables_stream_retries() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![ProviderEvent::StreamError(ProviderError::Server(
                "overloaded".into(),
            ))],
            vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let config = AgentConfig {
            provider_error_retry_limit: 0,
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), config);
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ProviderRetry { .. })),
            "a zero limit must disable stream retries: {events:?}"
        );
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::Error(AgentError::Provider(ProviderError::Server(_)))
        )));
    }

    /// `think_stall_retry_limit = 0` disables the timeout retry even though the
    /// failure arrives as a classified stream error.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_zero_stall_limit_disables_stream_timeout_retries() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![ProviderEvent::StreamError(ProviderError::Network(
                "stream error: timed out".into(),
            ))],
            vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let config = AgentConfig {
            think_stall_retry_limit: 0,
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), config);
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ProviderRetry { .. })),
            "a zero stall limit must disable the timeout retry: {events:?}"
        );
        match events.last() {
            Some(AgentEvent::Done {
                reason: DoneReason::Interrupted { reason },
            }) => assert_eq!(reason, "request timeout after 0 retries"),
            other => panic!("expected the established interruption, got: {other:?}"),
        }
    }

    /// A non-default provider-error limit is honoured for stream failures too.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_non_default_provider_error_limit_bounds_stream_retries() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![ProviderEvent::StreamError(ProviderError::Server(
                "boom-1".into(),
            ))],
            vec![ProviderEvent::StreamError(ProviderError::Server(
                "boom-2".into(),
            ))],
            vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let config = AgentConfig {
            provider_error_retry_limit: 1,
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(
            provider.calls(),
            2,
            "one retry is allowed, so two calls; the second failure ends the turn"
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AgentEvent::ProviderRetry { .. }))
                .count(),
            1
        );
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::Error(AgentError::Provider(ProviderError::Server(m))) if m == "boom-2"
        )));
    }

    /// The *stall* limit governs the in-stream request-deadline path, so a
    /// non-default non-zero value must bound it directly. Every attempt fails
    /// with `Network`, exactly as a real request deadline arrives.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_non_default_stall_limit_bounds_stream_timeout_retries() {
        let failure = || {
            vec![ProviderEvent::StreamError(ProviderError::Network(
                "stream error: timed out".into(),
            ))]
        };
        // Extra identical scripts so an accidental third call would be visible
        // in `calls()` rather than silently falling back to a default stop.
        let provider = Arc::new(ScriptedProvider::new(vec![
            failure(),
            failure(),
            failure(),
            failure(),
        ]));
        let config = AgentConfig {
            think_stall_retry_limit: 1,
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(
            provider.calls(),
            2,
            "attempt 1 plus one retry, then the budget is spent"
        );
        let retries: Vec<(u16, u16, RetryCause)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry {
                    attempt,
                    max,
                    cause,
                    ..
                } => Some((*attempt, *max, *cause)),
                _ => None,
            })
            .collect();
        assert_eq!(
            retries,
            vec![(1, 1, RetryCause::RequestTimeout)],
            "exactly one notice, caused by the deadline, with the configured bound: {events:?}"
        );
        match events.last() {
            Some(AgentEvent::Done {
                reason: DoneReason::Interrupted { reason },
            }) => assert_eq!(reason, "request timeout after 1 retries"),
            other => panic!("expected the established interruption, got: {other:?}"),
        }
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AgentEvent::Done { .. }))
                .count(),
            1,
            "the spent budget must end the run exactly once: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
            "a request deadline keeps its Interrupted wording, not an Error: {events:?}"
        );
        assert!(
            !agent
                .session()
                .messages()
                .iter()
                .any(|m| m.role == Role::Assistant),
            "no failed partial may be committed"
        );
    }

    /// A success sitting behind the bound must never be fetched: with
    /// `think_stall_retry_limit = 1` the run stops after the second failure even
    /// though the provider would answer cleanly on the third call.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stall_retry_bound_is_not_exceeded_when_a_later_call_would_succeed() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![ProviderEvent::StreamError(ProviderError::Network(
                "stream error: timed out".into(),
            ))],
            vec![ProviderEvent::StreamError(ProviderError::Network(
                "stream error: timed out".into(),
            ))],
            vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let config = AgentConfig {
            think_stall_retry_limit: 1,
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(
            provider.calls(),
            2,
            "the available third (successful) call must NOT be made"
        );
        assert!(
            !format!("{:?}", agent.session().messages()).contains("fresh"),
            "an unissued retry's content cannot be in the session"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::Interrupted { reason },
            }) if reason == "request timeout after 1 retries"
        ));
    }

    /// Cancelling during a stream-failure backoff stops the run promptly.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancels_during_stream_failure_backoff() {
        struct AlwaysStreamError;
        #[async_trait]
        impl Provider for AlwaysStreamError {
            async fn call_stream(
                &self,
                _req: ProviderRequest,
            ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
                Ok(
                    futures::stream::iter(vec![ProviderEvent::StreamError(ProviderError::Server(
                        "overloaded".into(),
                    ))])
                    .boxed(),
                )
            }
        }

        // Long backoff so the cancel lands while sleeping between attempts.
        let config = AgentConfig {
            provider_error_retry_limit: 3,
            think_stall_backoff_base: std::time::Duration::from_secs(30),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(
            Arc::new(AlwaysStreamError),
            Arc::new(ToolRegistry::new()),
            config,
        );

        let stream = agent.run("hi".into()).await.unwrap();
        // run() resets the cancel token, so capture it AFTER run() returns.
        let cancel_token = agent.cancel_token();
        let _handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            cancel_token.cancel();
        });

        let events = collect_events_async(stream).await;

        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "expected Cancelled, got: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "a cancelled run must not also report Done"
        );
        // A cancelled run must not report the failure it was backing off from
        // either: cancellation ends the turn, it is not an error. The
        // request-time path has the symmetric assertion; pin it here too so a
        // future refactor cannot fold a cancel into the error branch.
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
            "a cancelled run must not also report an Error, got: {events:?}"
        );
    }

    /// Cancelling during a *request-time* (pre-stream) rejection backoff must
    /// stop the run the same way as any other cancel point: `Cancelled` once,
    /// and **no** terminal `Error` for the rejection it was backing off from.
    /// The old code returned early from inside the backoff; folding both paths
    /// into `wait_for_retry` made cancellation fall through to the `Error` arm,
    /// reporting a failure for a run the user already stopped.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancels_during_request_rejection_backoff_without_reporting_an_error() {
        struct AlwaysRejects;
        #[async_trait]
        impl Provider for AlwaysRejects {
            async fn call_stream(
                &self,
                _req: ProviderRequest,
            ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
                Err(ProviderError::Server("overloaded".into()))
            }
        }

        let config = AgentConfig {
            provider_error_retry_limit: 3,
            think_stall_backoff_base: std::time::Duration::from_secs(30),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(
            Arc::new(AlwaysRejects),
            Arc::new(ToolRegistry::new()),
            config,
        );

        let stream = agent.run("hi".into()).await.unwrap();
        let cancel_token = agent.cancel_token();
        let _handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            cancel_token.cancel();
        });

        let events = collect_events_async(stream).await;

        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "expected Cancelled, got: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::Error(AgentError::Provider(_)))),
            "a cancelled run must not also report the rejection as an error: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "a cancelled run must not also report Done"
        );
    }

    /// The side-effect guarantee: a failed attempt's text, thinking and half
    /// tool call are neither committed nor executed, an earlier completed tool
    /// is not replayed, the user message is recorded once, and the retry resends
    /// the same immutable request snapshot.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stream_failure_never_commits_partial_or_replays_completed_tools() {
        use crate::message::ThinkingToken;

        let provider = Arc::new(ScriptedProvider::new(vec![
            // Round 1: one complete tool call that really runs.
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "count".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            // Round 2, attempt 1: partial text, thinking, and a half tool call
            // that must never execute, then a transient server fault.
            vec![
                ProviderEvent::TextDelta("stale".into()),
                ProviderEvent::ThinkingBlock {
                    text: "stale-thought".into(),
                    token: ThinkingToken::Signature("SIG-STALE".into()),
                },
                ProviderEvent::ToolUseStart {
                    id: "t2".into(),
                    name: "count".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t2".into(),
                    partial_json: r#"{"half":"#.into(),
                },
                ProviderEvent::StreamError(ProviderError::Server("overloaded".into())),
            ],
            // Round 2, attempt 2: clean answer.
            vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let tool_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(CountingTool {
            calls: tool_calls.clone(),
        }));
        let mut agent = Agent::new(provider.clone(), Arc::new(tools), fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
        assert_eq!(
            tool_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the completed tool runs once; the half tool call never runs"
        );

        let session = agent.session();
        let rendered = format!("{:?}", session.messages());
        assert!(
            !rendered.contains("stale"),
            "failed text leaked: {rendered}"
        );
        assert!(
            !rendered.contains("SIG-STALE"),
            "failed thinking leaked: {rendered}"
        );
        assert!(
            !rendered.contains("\"t2\""),
            "the half tool call leaked into the session: {rendered}"
        );
        assert_eq!(
            session
                .messages()
                .iter()
                .filter(|m| m.role == Role::User)
                .count(),
            1,
            "the user message must be recorded exactly once"
        );

        // The retried attempt resends byte-identical request state (modulo the
        // per-attempt correlation id, which must be fresh for every attempt),
        // and that state still carries round 1's completed tool round-trip.
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 3, "round 1 + failed attempt + retry");
        assert_eq!(
            format!("{:?}", without_request_id(requests[1].clone())),
            format!("{:?}", without_request_id(requests[2].clone())),
            "a retry must resend the same immutable request snapshot"
        );
        assert_ne!(
            requests[1].request_id, requests[2].request_id,
            "a retry must get a fresh request_id (the retried attempt is a new request)"
        );
        assert!(
            requests[1].request_id.is_some() && requests[2].request_id.is_some(),
            "the failed attempt and its retry must both carry a request_id"
        );
        assert_eq!(
            requests[2]
                .messages
                .iter()
                .filter(|m| m.role == Role::User)
                .count(),
            1,
            "the retried request must not duplicate the user message"
        );

        // Round 1's completed tool round-trip must survive the failure in BOTH
        // the session and the retried request — not just "no replay". The
        // scripted provider does not validate protocol shape, so without this
        // a regression that dropped the tool result could still pass the
        // snapshot-equality check above (two equally-wrong requests).
        fn tool_use(messages: &[Message], id: &str) -> Option<(usize, String, serde_json::Value)> {
            messages.iter().enumerate().find_map(|(index, message)| {
                message.content.iter().find_map(|block| match block {
                    ContentBlock::ToolUse {
                        id: tool_id,
                        name,
                        input,
                    } if tool_id == id => Some((index, name.clone(), input.clone())),
                    _ => None,
                })
            })
        }
        fn tool_result(messages: &[Message], id: &str) -> Option<(usize, bool, String)> {
            messages.iter().enumerate().find_map(|(index, message)| {
                message.content.iter().find_map(|block| match block {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } if tool_use_id == id => {
                        let text = content
                            .iter()
                            .find_map(|inner| match inner {
                                ContentBlock::Text(text) => Some(text.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        Some((index, *is_error, text))
                    }
                    _ => None,
                })
            })
        }
        // Every tool_use in a transcript must have exactly one matching
        // tool_result after it, and vice versa: a valid, ordered pairing.
        fn assert_paired(messages: &[Message], where_: &str) {
            let uses: Vec<(usize, String)> = messages
                .iter()
                .enumerate()
                .flat_map(|(index, message)| {
                    message.content.iter().filter_map(move |block| match block {
                        ContentBlock::ToolUse { id, .. } => Some((index, id.clone())),
                        _ => None,
                    })
                })
                .collect();
            let results: Vec<(usize, String)> = messages
                .iter()
                .enumerate()
                .flat_map(|(index, message)| {
                    message.content.iter().filter_map(move |block| match block {
                        ContentBlock::ToolResult { tool_use_id, .. } => {
                            Some((index, tool_use_id.clone()))
                        }
                        _ => None,
                    })
                })
                .collect();
            for (index, id) in &uses {
                let matches: Vec<usize> = results
                    .iter()
                    .filter(|(_, result_id)| result_id == id)
                    .map(|(result_index, _)| *result_index)
                    .collect();
                assert_eq!(
                    matches.len(),
                    1,
                    "{where_}: tool_use {id} must have exactly one tool_result, got {matches:?} in {messages:?}"
                );
                assert!(
                    matches[0] > *index,
                    "{where_}: tool_result for {id} must follow its tool_use"
                );
            }
            for (_, id) in &results {
                assert!(
                    uses.iter().any(|(_, use_id)| use_id == id),
                    "{where_}: orphan tool_result for {id} in {messages:?}"
                );
            }
        }

        let session_messages = session.messages();
        let (session_use_index, session_use_name, session_use_input) =
            tool_use(session_messages, "t1")
                .expect("round 1's completed tool_use t1 must be retained in the session");
        assert_eq!(session_use_name, "count");
        assert_eq!(session_use_input, serde_json::json!({}));
        let (session_result_index, session_result_is_error, session_result_text) =
            tool_result(session_messages, "t1")
                .expect("round 1's matching tool_result for t1 must be retained in the session");
        assert!(!session_result_is_error, "t1 completed successfully");
        assert_eq!(session_result_text, "counted", "t1's real result is kept");
        assert!(
            session_result_index > session_use_index,
            "the tool_result must follow its tool_use in the session"
        );
        assert_eq!(
            session_messages
                .iter()
                .flat_map(|message| &message.content)
                .filter(|block| matches!(block, ContentBlock::ToolUse { id, .. } if id == "t1"))
                .count(),
            1,
            "t1 must appear exactly once in the session"
        );
        assert_paired(session_messages, "session");

        let retry_messages = &requests[2].messages;
        let (retry_use_index, retry_use_name, _) = tool_use(retry_messages, "t1")
            .expect("the retried request must still carry round 1's tool_use t1");
        assert_eq!(retry_use_name, "count");
        let (retry_result_index, retry_result_is_error, retry_result_text) =
            tool_result(retry_messages, "t1")
                .expect("the retried request must still carry t1's tool_result");
        assert!(!retry_result_is_error);
        assert_eq!(retry_result_text, "counted");
        assert!(
            retry_result_index > retry_use_index,
            "the retried request must keep the tool_use/tool_result order"
        );
        assert_paired(retry_messages, "retried request");
    }

    /// A normal `MaxTokens` stop is not a failure and must never be retried.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stream_max_tokens_stop_is_not_retried() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("part".into()),
                ProviderEvent::Stop {
                    reason: StopReason::MaxTokens,
                },
            ],
            vec![
                ProviderEvent::TextDelta(" done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), fast_stall_config());
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ProviderRetry { .. })),
            "MaxTokens is a normal stop, not a transient failure: {events:?}"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
        let rendered = format!("{:?}", agent.session().messages());
        assert!(rendered.contains("part"), "the truncated part is kept");
        assert!(rendered.contains(" done"), "the continuation is kept");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_does_not_retry_a_malformed_sse_payload() {
        let provider = Arc::new(ScriptedProvider::new(vec![vec![
            ProviderEvent::StreamError(ProviderError::Stream("invalid SSE JSON".into())),
        ]]));
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::Error(AgentError::Provider(ProviderError::Stream(m)))
                    if m.contains("invalid SSE JSON")
            )),
            "a malformed payload must be a terminal Error, got: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ProviderRetry { .. })),
            "a malformed payload must never be retried"
        );
    }

    #[test]
    fn default_agent_budget_allows_a_real_task_to_finish() {
        // A delegated coding task routinely runs past a hundred turns. The old
        // default of 20 cut children off mid-sentence, so this floor is a
        // regression guard, not a tuning knob: raising it is fine, lowering it
        // silently truncates reports again.
        let agent_config = AgentConfig::default();
        assert!(
            agent_config.max_turns.unwrap_or(u32::MAX) >= 200,
            "the default turn ceiling must leave room for a real task, got {:?}",
            agent_config.max_turns
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_respects_max_turns() {
        // Provider always emits a tool call -> would infinite loop without cap.
        // With max_turns=1: turn 1 executes tool, turn 2 > max -> MaxTurns.
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::ToolUseStart {
                id: "t1".into(),
                name: "upper".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t1".into(),
                partial_json: r#"{"text":"x"}"#.into(),
            },
            ProviderEvent::ToolUseEnd { id: "t1".into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let config = AgentConfig {
            max_turns: Some(1),
            ..Default::default()
        };
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), config);

        let stream = agent.run("loop".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::Done {
                reason: DoneReason::MaxTurns
            }
        )));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_with_session_restores_history() {
        let mut session = Session::new();
        session.push(Message::user("previous"));
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("ok".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent =
            Agent::new(Arc::new(provider), tools, AgentConfig::default()).with_session(session);

        assert_eq!(agent.session().len(), 1); // restored
        let stream = agent.run("next".into()).await.unwrap();
        // Consume all events to ensure the spawned task completes.
        let events = collect_events(stream);
        // restored(1) + user_prompt(1) + assistant(1) = 3
        assert_eq!(agent.session().len(), 3);
        assert!(matches!(events.last(), Some(AgentEvent::Done { .. })));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_forwards_usage_events() {
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("hi".into()),
            ProviderEvent::Usage(crate::provider::TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            }),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        let events = collect_events(stream);

        let usage_events: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Usage { usage, .. } => Some(usage.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(usage_events.len(), 1);
        assert_eq!(usage_events[0].input_tokens, 10);
        assert_eq!(usage_events[0].output_tokens, 5);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancel_token_is_cancellable() {
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("hi".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let token = agent.cancel_token();
        assert!(!token.is_cancelled());
        agent.cancel();
        assert!(token.is_cancelled());
    }

    /// Provider whose `call()` (the non-streaming path auto-compact uses) blocks
    /// for a long time — simulates awaiting the summary response from the network.
    /// The flag lets a test cancel precisely while that call is in flight.
    struct BlockingCallProviderNamed;

    static COMPACT_CALL_ENTERED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    #[async_trait]
    impl Provider for BlockingCallProviderNamed {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            COMPACT_CALL_ENTERED.store(true, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            let stream = futures::stream::iter(vec![
                ProviderEvent::TextDelta("summary text".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]);
            Ok(stream.boxed())
        }
    }

    /// Provider whose stream never produces events (simulates a long LLM call).
    struct HangingProvider;

    #[async_trait]
    impl Provider for HangingProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            // A stream that never yields — pending forever.
            let pending = futures::stream::pending();
            Ok(pending.boxed())
        }
    }

    /// Blocks inside `call_stream` for a long time before returning the stream —
    /// simulates a real provider awaiting HTTP response headers. Paired with
    /// [`BLOCKING_CALL_ENTERED`] so a test can cancel precisely while the call
    /// is in flight.
    struct BlockingCallProvider;

    static BLOCKING_CALL_ENTERED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    #[async_trait]
    impl Provider for BlockingCallProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            BLOCKING_CALL_ENTERED.store(true, std::sync::atomic::Ordering::SeqCst);
            // Request is in flight; the response headers have not arrived.
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            let stream = futures::stream::iter(vec![ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            }]);
            Ok(stream.boxed())
        }
    }

    /// Provider that emits one TextDelta then stalls forever (no Stop, no None).
    /// Simulates a real-world stall where the server sends partial text then
    /// the connection goes silent without a proper terminal event.
    struct StallAfterDeltaProvider;

    #[async_trait]
    impl Provider for StallAfterDeltaProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            // Emit one TextDelta, then pending forever.
            let stream = futures::stream::iter(vec![ProviderEvent::TextDelta("partial".into())])
                .chain(futures::stream::pending());
            Ok(stream.boxed())
        }
    }

    /// Emits one delta then stalls on the first call; succeeds on later calls.
    struct StallOnceThenSucceedProvider {
        calls: std::sync::Mutex<u32>,
    }

    impl StallOnceThenSucceedProvider {
        fn new() -> Self {
            Self {
                calls: std::sync::Mutex::new(0),
            }
        }
    }

    #[async_trait]
    impl Provider for StallOnceThenSucceedProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            let stream = if *calls == 1 {
                futures::stream::iter(vec![ProviderEvent::TextDelta("stale".into())])
                    .chain(futures::stream::pending())
                    .boxed()
            } else {
                futures::stream::iter(vec![
                    ProviderEvent::TextDelta("fresh".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ])
                .boxed()
            };
            Ok(stream)
        }
    }

    /// Stalls after emitting a complete tool_use, so the partial contains an
    /// unpaired `tool_use` that must never reach the session.
    struct StallingToolUseProvider;

    #[async_trait]
    impl Provider for StallingToolUseProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let stream = futures::stream::iter(vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"text":"hi"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
            ])
            .chain(futures::stream::pending())
            .boxed();
            Ok(stream)
        }
    }

    /// Every call stalls, so retries are always exhausted.
    struct AlwaysStallProvider {
        calls: std::sync::Mutex<u32>,
    }

    impl AlwaysStallProvider {
        fn new() -> Self {
            Self {
                calls: std::sync::Mutex::new(0),
            }
        }
    }

    #[async_trait]
    impl Provider for AlwaysStallProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            *self.calls.lock().unwrap() += 1;
            let stream = futures::stream::iter(vec![ProviderEvent::TextDelta("partial".into())])
                .chain(futures::stream::pending())
                .boxed();
            Ok(stream)
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancel_during_think_emits_cancelled() {
        let provider = Arc::new(HangingProvider);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, AgentConfig::default());

        // run() resets the cancel token (Fix 1), so we must capture the
        // token AFTER run() returns to cancel the correct (new) token.
        let stream = agent.run("hi".into()).await.unwrap();
        let cancel_token = agent.cancel_token();
        let _handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            cancel_token.cancel();
        });
        let events = collect_events(stream);
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "should have Cancelled event"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "should NOT have Done event"
        );
        // Cancel during THINK keeps this run's user prompt (B policy: preserve
        // completed work); nothing has been produced yet, so the session ends on
        // the user message.
        assert_eq!(
            agent.session().len(),
            1,
            "THINK cancel must keep the run's user prompt: {:?}",
            agent.session().messages()
        );
        assert_eq!(agent.session().messages()[0].role, Role::User);
    }

    /// A cancel that arrives while `call_stream` is still awaiting the network
    /// must be observed promptly — the loop must not wait for the call to
    /// return. Regression for "Stop does nothing when the request is in flight".
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancel_while_provider_call_is_blocking() {
        BLOCKING_CALL_ENTERED.store(false, std::sync::atomic::Ordering::SeqCst);
        let provider = Arc::new(BlockingCallProvider);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        let cancel_token = agent.cancel_token();

        // Wait until the provider has actually entered call_stream, so the
        // cancel lands inside that await (not the Check 1 before it).
        for _ in 0..500 {
            if BLOCKING_CALL_ENTERED.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            BLOCKING_CALL_ENTERED.load(std::sync::atomic::Ordering::SeqCst),
            "provider must have entered call_stream before we cancel"
        );

        let cancel_token_clone = cancel_token.clone();
        tokio::spawn(async move {
            cancel_token_clone.cancel();
        });

        let started = std::time::Instant::now();
        let events = collect_events(stream);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "cancel while call_stream blocks must be observed promptly, took {:?}",
            started.elapsed()
        );
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "should have Cancelled event"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "should NOT have Done event"
        );
        // No assistant reply exists yet, so the run's user prompt is kept.
        assert_eq!(agent.session().len(), 1);
        assert_eq!(agent.session().messages()[0].role, Role::User);
    }

    /// Drop guard that flips a shared flag to `false` the moment its owner (a
    /// provider stream or a `call_stream` future) is dropped. A mock's
    /// `abort_request` reads the flag to prove the in-flight handle was still
    /// alive when the Stop asked the server to cancel.
    struct AliveFlag(Arc<std::sync::atomic::AtomicBool>);

    impl AliveFlag {
        fn arm(flag: &Arc<std::sync::atomic::AtomicBool>) -> Self {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Self(Arc::clone(flag))
        }
    }

    impl Drop for AliveFlag {
        fn drop(&mut self) {
            self.0.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// CES mock: the stream emits `"first"`, then parks on a notify that only
    /// `abort_request` releases, at which point it emits `"after-stop"` and
    /// closes (the [xLMServer] keep-alive drain shape: abort -> trailing event
    /// -> EOF).
    struct ServerAbortStreamProvider {
        captured_id: std::sync::Mutex<Option<String>>,
        abort_calls: std::sync::atomic::AtomicU32,
        abort_saw_live_stream: std::sync::atomic::AtomicBool,
        stream_alive: Arc<std::sync::atomic::AtomicBool>,
        abort_trigger: Arc<tokio::sync::Notify>,
    }

    impl ServerAbortStreamProvider {
        fn new() -> Self {
            Self {
                captured_id: std::sync::Mutex::new(None),
                abort_calls: std::sync::atomic::AtomicU32::new(0),
                abort_saw_live_stream: std::sync::atomic::AtomicBool::new(false),
                stream_alive: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                abort_trigger: Arc::new(tokio::sync::Notify::new()),
            }
        }
    }

    #[async_trait]
    impl Provider for ServerAbortStreamProvider {
        async fn call_stream(
            &self,
            req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            *self.captured_id.lock().unwrap() = req.request_id.clone();
            // Owned by the unfold closure, so it drops exactly when the stream
            // is dropped — not when the accumulator future is dropped.
            let guard = AliveFlag::arm(&self.stream_alive);
            let trigger = Arc::clone(&self.abort_trigger);
            let stream = futures::stream::unfold(0u8, move |state| {
                let _keep_alive = &guard;
                let trigger = Arc::clone(&trigger);
                async move {
                    match state {
                        0 => Some((ProviderEvent::TextDelta("first".into()), 1)),
                        1 => {
                            trigger.notified().await;
                            Some((ProviderEvent::TextDelta("after-stop".into()), 2))
                        }
                        _ => None,
                    }
                }
            });
            Ok(stream.boxed())
        }

        async fn abort_request(&self, request_id: &str) -> bool {
            use std::sync::atomic::Ordering;
            self.abort_calls.fetch_add(1, Ordering::SeqCst);
            let id_matches = self.captured_id.lock().unwrap().as_deref() == Some(request_id);
            if id_matches && self.stream_alive.load(Ordering::SeqCst) {
                self.abort_saw_live_stream.store(true, Ordering::SeqCst);
            }
            // `notify_one` stores a permit if the stream is not parked yet.
            self.abort_trigger.notify_one();
            true
        }
    }

    /// CES mock: `call_stream` awaits the response headers until
    /// `abort_request` releases it, then reports the server's cancellation.
    struct ServerAbortCallProvider {
        captured_id: std::sync::Mutex<Option<String>>,
        abort_calls: std::sync::atomic::AtomicU32,
        abort_saw_live_call: std::sync::atomic::AtomicBool,
        call_alive: Arc<std::sync::atomic::AtomicBool>,
        entered: Arc<tokio::sync::Notify>,
        abort_trigger: Arc<tokio::sync::Notify>,
    }

    impl ServerAbortCallProvider {
        fn new() -> Self {
            Self {
                captured_id: std::sync::Mutex::new(None),
                abort_calls: std::sync::atomic::AtomicU32::new(0),
                abort_saw_live_call: std::sync::atomic::AtomicBool::new(false),
                call_alive: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                entered: Arc::new(tokio::sync::Notify::new()),
                abort_trigger: Arc::new(tokio::sync::Notify::new()),
            }
        }
    }

    #[async_trait]
    impl Provider for ServerAbortCallProvider {
        async fn call_stream(
            &self,
            req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            *self.captured_id.lock().unwrap() = req.request_id.clone();
            let _guard = AliveFlag::arm(&self.call_alive);
            self.entered.notify_one();
            self.abort_trigger.notified().await;
            Err(ProviderError::InvalidRequest("request_cancelled".into()))
        }

        async fn abort_request(&self, request_id: &str) -> bool {
            use std::sync::atomic::Ordering;
            self.abort_calls.fetch_add(1, Ordering::SeqCst);
            let id_matches = self.captured_id.lock().unwrap().as_deref() == Some(request_id);
            if id_matches && self.call_alive.load(Ordering::SeqCst) {
                self.abort_saw_live_call.store(true, Ordering::SeqCst);
            }
            self.abort_trigger.notify_one();
            true
        }
    }

    /// Stream emits one delta then never closes. Deliberately keeps the default
    /// `Provider::abort_request` (returns `false`): Stop must exit with no
    /// drain wait at all.
    struct DefaultAbortHangingStreamProvider;

    #[async_trait]
    impl Provider for DefaultAbortHangingStreamProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            Ok(
                futures::stream::iter(vec![ProviderEvent::TextDelta("first".into())])
                    .chain(futures::stream::pending())
                    .boxed(),
            )
        }
    }

    /// Stream never closes even though `abort_request` reports success, so the
    /// keep-alive drain has to be bounded by `SERVER_ABORT_DRAIN_TIMEOUT`.
    struct ServerAbortHangingStreamProvider {
        abort_calls: std::sync::atomic::AtomicU32,
    }

    impl ServerAbortHangingStreamProvider {
        fn new() -> Self {
            Self {
                abort_calls: std::sync::atomic::AtomicU32::new(0),
            }
        }
    }

    #[async_trait]
    impl Provider for ServerAbortHangingStreamProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            Ok(
                futures::stream::iter(vec![ProviderEvent::TextDelta("first".into())])
                    .chain(futures::stream::pending())
                    .boxed(),
            )
        }

        async fn abort_request(&self, _request_id: &str) -> bool {
            self.abort_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            true
        }
    }

    /// Read events until `AssistantText` carrying `expected` is observed,
    /// returning everything read (inclusive). Panics if the run ends first, so
    /// a cancel issued right after is guaranteed to land in the stream phase.
    async fn collect_through_text(
        stream: &mut BoxStream<'static, AgentEvent>,
        expected: &str,
    ) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        loop {
            let event = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
                .await
                .unwrap_or_else(|_| {
                    panic!("timed out waiting for AssistantText({expected:?}); saw {out:?}")
                })
                .unwrap_or_else(|| {
                    panic!(
                        "agent event stream ended before AssistantText({expected:?}); saw {out:?}"
                    )
                });
            let hit = matches!(&event, AgentEvent::AssistantText(text) if text == expected);
            out.push(event);
            if hit {
                return out;
            }
        }
    }

    /// CES server-side abort while a stream is live: `abort_request` must fire
    /// while the original stream is still alive, the keep-alive stream is then
    /// drained silently (its trailing delta must never reach the UI channel),
    /// and the turn ends with `Cancelled` well under `SERVER_ABORT_DRAIN_TIMEOUT`.
    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_during_stream_calls_server_abort_and_drains_without_emitting_more_deltas() {
        use std::sync::atomic::Ordering;

        let provider = Arc::new(ServerAbortStreamProvider::new());
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider.clone(), tools, AgentConfig::default());

        let mut events = agent.run("hi".into()).await.unwrap();
        let mut seen = collect_through_text(&mut events, "first").await;

        let token = agent.cancel_token();
        let started = std::time::Instant::now();
        token.cancel();
        let rest = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            collect_events_async(events),
        )
        .await
        .expect("cancel must not hang");
        seen.extend(rest);
        let elapsed = started.elapsed();

        assert_eq!(
            provider.abort_calls.load(Ordering::SeqCst),
            1,
            "abort_request must be called exactly once"
        );
        assert!(
            provider.abort_saw_live_stream.load(Ordering::SeqCst),
            "the original stream must still be alive when abort_request is called"
        );
        let id = provider
            .captured_id
            .lock()
            .unwrap()
            .clone()
            .expect("req.request_id must be Some");
        assert!(
            id.starts_with("yi-") && id.len() > 3,
            "request_id must be a non-empty yi- id, got {id:?}"
        );
        assert!(
            !seen
                .iter()
                .any(|e| matches!(e, AgentEvent::AssistantText(t) if t == "after-stop")),
            "the drained trailing delta must not be emitted to the UI: {seen:?}"
        );
        assert!(
            seen.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "should have Cancelled event: {seen:?}"
        );
        assert!(
            !seen.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "should NOT have Done event: {seen:?}"
        );
        assert!(
            elapsed < SERVER_ABORT_DRAIN_TIMEOUT,
            "drain must finish well under the timeout, took {elapsed:?}"
        );
    }

    /// CES server-side abort while `call_stream` is still awaiting the response
    /// headers: `abort_request` must fire while the call future is still alive
    /// (the future is awaited, not dropped), and the server's rejection must
    /// not surface as `AgentEvent::Error` — Stop ends the turn cleanly.
    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_during_call_stream_prefill_calls_server_abort_and_awaits_response() {
        use std::sync::atomic::Ordering;

        let provider = Arc::new(ServerAbortCallProvider::new());
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider.clone(), tools, AgentConfig::default());

        let events = agent.run("hi".into()).await.unwrap();
        // Wait until `call_stream` is actually pending on the response headers.
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            provider.entered.notified(),
        )
        .await
        .expect("call_stream must be entered");

        let token = agent.cancel_token();
        token.cancel();

        let events = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            collect_events_async(events),
        )
        .await
        .expect("cancel must not hang");

        assert_eq!(
            provider.abort_calls.load(Ordering::SeqCst),
            1,
            "abort_request must be called exactly once"
        );
        assert!(
            provider.abort_saw_live_call.load(Ordering::SeqCst),
            "the call_stream future must still be alive when abort_request is called"
        );
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "should have Cancelled event: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "should NOT have Done event: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
            "a cancelled prefill must not surface as Error: {events:?}"
        );
    }

    /// Non-CES providers keep the default `abort_request` (returns `false`):
    /// Stop must exit immediately — it must NOT wait for the drain timeout.
    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_with_default_abort_returning_false_exits_immediately() {
        let provider = Arc::new(DefaultAbortHangingStreamProvider);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, AgentConfig::default());

        let mut events = agent.run("hi".into()).await.unwrap();
        let mut seen = collect_through_text(&mut events, "first").await;

        let token = agent.cancel_token();
        let started = std::time::Instant::now();
        token.cancel();
        let rest = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            collect_events_async(events),
        )
        .await
        .expect("cancel must not hang");
        seen.extend(rest);
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "default abort_request (false) must not pay the drain timeout, took {elapsed:?}"
        );
        assert!(
            seen.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "should have Cancelled event: {seen:?}"
        );
        assert!(
            !seen.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "should NOT have Done event: {seen:?}"
        );
    }

    /// A server that acknowledges the abort but never closes its stream must
    /// still let Stop finish: the keep-alive drain is bounded by
    /// `SERVER_ABORT_DRAIN_TIMEOUT`.
    #[tokio::test(start_paused = true)]
    async fn cancel_when_server_stream_hangs_after_abort_respects_timeout() {
        use std::sync::atomic::Ordering;

        let provider = Arc::new(ServerAbortHangingStreamProvider::new());
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider.clone(), tools, AgentConfig::default());

        let mut events = agent.run("hi".into()).await.unwrap();
        let mut seen = collect_through_text(&mut events, "first").await;

        let token = agent.cancel_token();
        let started = tokio::time::Instant::now();
        token.cancel();
        let rest = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            collect_events_async(events),
        )
        .await
        .expect("the drain timeout must bound the wait");
        seen.extend(rest);
        let elapsed = started.elapsed();

        assert_eq!(
            provider.abort_calls.load(Ordering::SeqCst),
            1,
            "abort_request must be called exactly once"
        );
        assert!(
            elapsed >= SERVER_ABORT_DRAIN_TIMEOUT,
            "drain must wait up to SERVER_ABORT_DRAIN_TIMEOUT before giving up, took {elapsed:?}"
        );
        assert!(
            elapsed < SERVER_ABORT_DRAIN_TIMEOUT + std::time::Duration::from_secs(1),
            "drain must not overshoot the timeout, took {elapsed:?}"
        );
        assert!(
            seen.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "should have Cancelled event: {seen:?}"
        );
    }

    /// A cancel that lands while auto-compaction is awaiting its summary must be
    /// observed promptly. `maybe_auto_compact` runs *before* THINK and used to
    /// await `provider.call(..)` with no race against the cancel token, so a Stop
    /// pressed during compaction was swallowed until the summary request
    /// returned (up to the provider's timeout). Regression for "Stop does nothing
    /// while the model is compacting".
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancel_while_auto_compact_is_in_flight() {
        COMPACT_CALL_ENTERED.store(false, std::sync::atomic::Ordering::SeqCst);
        let provider = Arc::new(BlockingCallProviderNamed);
        let tools = Arc::new(ToolRegistry::new());
        let config = AgentConfig {
            compact_threshold: Some(1),
            ..Default::default()
        };
        let mut session = Session::new();
        session.push(Message::user("old1"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply1".into(),
        )]));
        session.push(Message::user("old2"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply2".into(),
        )]));
        session.set_last_input_tokens(Some(999_999));
        let mut agent = Agent::new(provider, tools, config).with_session(session);

        let stream = agent.run("prompt".into()).await.unwrap();
        let cancel_token = agent.cancel_token();

        // Wait until compaction has actually entered the provider call.
        for _ in 0..500 {
            if COMPACT_CALL_ENTERED.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            COMPACT_CALL_ENTERED.load(std::sync::atomic::Ordering::SeqCst),
            "compaction must have entered the summary request before we cancel"
        );

        let cancel_token_clone = cancel_token.clone();
        tokio::spawn(async move {
            cancel_token_clone.cancel();
        });

        let started = std::time::Instant::now();
        let events = collect_events(stream);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "cancel during auto-compact must be observed promptly, took {:?}",
            started.elapsed()
        );
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "should have Cancelled event, got: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "should NOT have Done event, got: {events:?}"
        );
    }

    /// When the provider stream emits a TextDelta then stalls (no Stop event),
    /// the agent must not hang forever. It should detect the idle stall and
    /// emit a terminal event (Done or Error) within a bounded time.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_think_stream_stall_emits_terminal_within_timeout() {
        let provider = Arc::new(StallAfterDeltaProvider);
        let tools = Arc::new(ToolRegistry::new());
        // Short idle timeout so the test runs fast (the stall is detected
        // quickly instead of waiting for the 300s default). Stall retries are
        // disabled here: this test asserts the *terminal* outcome, and the
        // retry path is covered by the dedicated stall-retry tests below.
        let config = AgentConfig {
            think_idle_timeout: Some(std::time::Duration::from_millis(500)),
            think_stall_retry_limit: 0,
            ..Default::default()
        };
        let mut agent = Agent::new(provider, tools, config);

        let stream = agent.run("hi".into()).await.unwrap();

        // Wrap in a timeout: if the agent hangs forever (the bug), this fails.
        // The idle timeout under test should be much shorter than this.
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            collect_events_async(stream),
        )
        .await;

        let events = result
            .expect("agent hung forever — idle stall not detected (no terminal event within 10s)");

        // Must have received the partial text.
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::AssistantText(t) if t == "partial")),
            "should have the partial AssistantText"
        );
        // Must have a terminal event (Done or Error), not just hang.
        let has_terminal = events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done { .. } | AgentEvent::Error(_)));
        assert!(
            has_terminal,
            "should emit a terminal event (Done or Error) after stall, got: {:?}",
            events
        );
    }

    fn fast_stall_config() -> AgentConfig {
        AgentConfig {
            think_idle_timeout: Some(std::time::Duration::from_millis(50)),
            think_stall_retry_limit: 3,
            think_stall_backoff_base: std::time::Duration::from_millis(10),
            ..Default::default()
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_retries_a_transient_idle_stall_and_completes() {
        let provider = Arc::new(StallOnceThenSucceedProvider::new());
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        // The retry is announced so the user is not left in silent limbo...
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ProviderRetry {
                    attempt: 1,
                    max: 3,
                    ..
                }
            )),
            "expected a ProviderRetry event, got: {events:?}"
        );
        // ...and the turn completes normally instead of reporting an interruption.
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
        assert!(
            !events.iter().any(|e| matches!(
                e,
                AgentEvent::Done {
                    reason: DoneReason::Interrupted { .. }
                }
            )),
            "a transient stall must not surface as Interrupted"
        );
        // The stalled partial ("stale") is NOT committed: only the retried text is kept.
        let session = agent.session();
        let assistants: Vec<&str> = session
            .messages()
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                ContentBlock::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistants, vec!["fresh"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_exhausts_stall_retries_then_reports_interruption() {
        let provider = Arc::new(AlwaysStallProvider::new());
        let calls = provider.clone();
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        // 1 initial attempt + 3 retries.
        assert_eq!(*calls.calls.lock().unwrap(), 4);
        let retries = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::ProviderRetry { .. }))
            .count();
        assert_eq!(retries, 3, "expected 3 retries, got: {events:?}");
        match events.last() {
            Some(AgentEvent::Done {
                reason: DoneReason::Interrupted { reason },
            }) => assert_eq!(reason, "idle timeout after 3 retries"),
            other => panic!("expected Interrupted after retries, got: {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_exhausted_stall_does_not_commit_partial_to_session() {
        let provider = Arc::new(StallingToolUseProvider);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(provider, tools, fast_stall_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::Interrupted { .. }
            })
        ));
        // The stalled partial holds an unpaired `tool_use`; committing it would
        // make the next provider request invalid.
        let session = agent.session();
        assert!(
            !session.messages().iter().any(|m| m.role == Role::Assistant),
            "stalled partial must not be committed, got: {:?}",
            session.messages()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancels_during_stall_backoff() {
        let provider = Arc::new(AlwaysStallProvider::new());
        let tools = Arc::new(ToolRegistry::new());
        // Long backoff so the cancel lands while sleeping, not mid-stream.
        let config = AgentConfig {
            think_idle_timeout: Some(std::time::Duration::from_millis(50)),
            think_stall_retry_limit: 3,
            think_stall_backoff_base: std::time::Duration::from_secs(30),
            ..Default::default()
        };
        let mut agent = Agent::new(provider, tools, config);

        let stream = agent.run("hi".into()).await.unwrap();
        // run() resets the cancel token, so capture it AFTER run() returns.
        let cancel_token = agent.cancel_token();
        let _handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            cancel_token.cancel();
        });

        let events = collect_events_async(stream).await;

        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "expected Cancelled, got: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "a cancelled run must not also report Done"
        );
    }

    #[test]
    fn stall_backoff_delay_doubles_and_caps() {
        let base = std::time::Duration::from_secs(2);
        assert_eq!(
            stall_backoff_delay(base, 1),
            std::time::Duration::from_secs(2)
        );
        assert_eq!(
            stall_backoff_delay(base, 2),
            std::time::Duration::from_secs(4)
        );
        assert_eq!(
            stall_backoff_delay(base, 3),
            std::time::Duration::from_secs(8)
        );
        // Capped at 30s no matter how many retries.
        assert_eq!(
            stall_backoff_delay(base, 10),
            std::time::Duration::from_secs(30)
        );
    }

    /// A 429 is a *capacity* signal, not a defect in the request: backing off
    /// for a stall-scale 2s and then hammering the gateway again while it is
    /// still shedding load is what turns one rate limit into a retry storm. The
    /// rate-limited schedule therefore has its own 5s floor and 60s ceiling,
    /// and every other cause keeps the shared 30s-ceilinged one.
    #[test]
    fn rate_limited_provider_retry_backoff_uses_a_5s_floor_and_a_60s_cap() {
        let tiny = std::time::Duration::from_millis(10);
        let secs = std::time::Duration::from_secs;

        // Floor: a 10ms policy base still yields 5s for a 429.
        assert_eq!(
            retry_backoff_delay(RetryCause::RateLimited, tiny, 1),
            secs(5)
        );
        assert_eq!(
            retry_backoff_delay(RetryCause::RateLimited, tiny, 2),
            secs(10)
        );
        assert_eq!(
            retry_backoff_delay(RetryCause::RateLimited, tiny, 3),
            secs(20)
        );
        assert_eq!(
            retry_backoff_delay(RetryCause::RateLimited, tiny, 4),
            secs(40)
        );
        // ...and the ceiling is 60s, not the shared 30s.
        assert_eq!(
            retry_backoff_delay(RetryCause::RateLimited, tiny, 5),
            secs(60)
        );
        assert_eq!(
            retry_backoff_delay(RetryCause::RateLimited, tiny, 12),
            secs(60)
        );

        // A policy base above the floor is still honoured, not shortened.
        assert_eq!(
            retry_backoff_delay(RetryCause::RateLimited, secs(8), 1),
            secs(8)
        );

        // Every other cause keeps today's behaviour byte for byte.
        assert_eq!(
            retry_backoff_delay(RetryCause::ServerError, secs(2), 1),
            secs(2)
        );
        assert_eq!(
            retry_backoff_delay(RetryCause::ServerError, secs(2), 3),
            secs(8)
        );
        assert_eq!(
            retry_backoff_delay(RetryCause::IdleStall, secs(2), 10),
            secs(30),
            "the non-rate-limited ceiling stays at 30s"
        );
        assert_eq!(
            retry_backoff_delay(RetryCause::NetworkError, tiny, 1),
            tiny,
            "a small policy base still applies to a non-429 cause"
        );
    }

    /// Async version of collect_events for use with tokio::time::timeout.
    async fn collect_events_async(mut stream: BoxStream<'static, AgentEvent>) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        use futures::StreamExt;
        while let Some(ev) = stream.next().await {
            out.push(ev);
        }
        out
    }

    /// Tool that never completes (simulates a long-running tool).
    struct HangingTool;

    #[async_trait]
    impl Tool for HangingTool {
        fn name(&self) -> &str {
            "hang"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "A tool that hangs forever"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            // Never returns
            std::future::pending::<()>().await;
            ToolResult::text("unreachable")
        }
    }

    /// Cancelling one tool call must stop *that* call and leave the turn
    /// running, so the model learns the command was killed. This is the
    /// primitive behind the TUI's bash-panel kill: it must not behave like the
    /// turn-wide cancel (which rolls the session back and ends the run).
    #[tokio::test(flavor = "multi_thread")]
    async fn cancelling_one_tool_call_stops_only_that_call() {
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "hang".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("recovered".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(HangingTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default());

        let stream = agent.run("hang".into()).await.unwrap();
        // 不在此处断言 `!cancel_tool_call("t1")`：`run()` 在返回 stream 之前就已
        // `tokio::spawn` 了 run_loop,所以"批次尚未开始"这个时间点在外部根本不可
        // 观测——后台可能已经跑到注册 token 那一行,断言会随机失败(满载下更明显)。
        // 想覆盖"未注册的 id 返回 false"这层语义,用一个本 run 永远不会出现的 id
        // 来问,它不依赖任何时序。
        assert!(
            !agent.cancel_tool_call("no-such-call"),
            "an id that was never registered must report false"
        );

        // Kill the call once it is actually in flight: wait for the run loop to
        // publish the token, then trigger it.
        let handle = agent.tool_call_tokens.clone();
        let killer = tokio::spawn(async move {
            for _ in 0..500 {
                let token = handle.lock().unwrap().get("t1").cloned();
                if let Some(token) = token {
                    token.cancel();
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("the run loop never registered a token for the call");
        });
        let _ = killer.await;

        let events = collect_events(stream);
        // The turn survived: the synthetic error result was fed back and the
        // provider's second script produced text.
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ToolResult { result, .. } if result.is_error
            )),
            "a killed call must report an error result: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "killing one call must not cancel the whole run: {events:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancel_during_act_emits_cancelled() {
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::ToolUseStart {
                id: "t1".into(),
                name: "hang".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t1".into(),
                partial_json: "{}".into(),
            },
            ProviderEvent::ToolUseEnd { id: "t1".into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(HangingTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default());

        // run() resets the cancel token (Fix 1), so capture AFTER run().
        let stream = agent.run("hang".into()).await.unwrap();
        let cancel_token = agent.cancel_token();
        let _handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            cancel_token.cancel();
        });
        let events = collect_events(stream);

        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "should have Cancelled event"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolResult { .. })),
            "should NOT have ToolResult (tool was still running)"
        );

        // B policy: keep this run's user prompt, drop only the trailing
        // assistant(tool_use) whose results were never observed.
        let session = agent.session();
        assert_eq!(
            session.len(),
            1,
            "session should keep the user prompt and drop the dangling tool_use"
        );
        assert_eq!(session.messages()[0].role, Role::User);
        assert!(
            !session.messages().iter().any(|m| m.role == Role::Assistant),
            "no dangling assistant(tool_use) may remain"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancel_during_act_rolls_back_session() {
        // Fix 2 专项测试:ACT 阶段 cancel 后,session 中不能留下悬空的
        // assistant(tool_use)(否则下次 run 会被 Anthropic API 拒绝,
        // 因为 tool_use 必须跟 tool_result)。
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::ToolUseStart {
                id: "t1".into(),
                name: "hang".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t1".into(),
                partial_json: "{}".into(),
            },
            ProviderEvent::ToolUseEnd { id: "t1".into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(HangingTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default());

        let session_before = agent.session().len();
        assert_eq!(session_before, 0, "fresh agent has empty session");

        let stream = agent.run("hang".into()).await.unwrap();
        let cancel_token = agent.cancel_token();
        let _handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            cancel_token.cancel();
        });
        let _ = collect_events(stream);

        let session = agent.session();
        // B policy: keep the user prompt; only the dangling assistant(tool_use)
        // is dropped, so the session ends on the user message.
        assert_eq!(
            session.len(),
            1,
            "session should keep the user prompt after ACT cancel"
        );
        assert_eq!(session.messages()[0].role, Role::User);
        assert!(
            !session.messages().iter().any(|m| m.role == Role::Assistant),
            "no Assistant message should remain after ACT cancel"
        );
    }

    /// B policy: a multi-step turn that already completed a round-trip must keep
    /// that work when a *later* step is cancelled — only the trailing, unpaired
    /// assistant(tool_use) is dropped. This is the case that distinguishes the
    /// "preserve completed work" policy from dropping the whole turn.
    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancel_keeps_completed_round_trips_and_drops_only_the_dangling_tool_use() {
        // Step 1: a text-free, read-only tool round-trip that completes. Because
        // it emits no text, the loop continues (rather than ending) and asks the
        // provider again.
        // Step 2: another tool_use whose tool hangs until cancelled.
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "done".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "done".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "done".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::ToolUseStart {
                    id: "hang".into(),
                    name: "hang".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "hang".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "hang".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool)); // name "upper"
        tools.register(Arc::new(HangingTool)); // name "hang"
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default());

        let stream = agent.run("go".into()).await.unwrap();
        let cancel_token = agent.cancel_token();
        let _handle = tokio::spawn(async move {
            // Long enough for step 1's round-trip to commit and step 2's tool to
            // start hanging, then cancel.
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            cancel_token.cancel();
        });
        let events = collect_events(stream);
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "expected Cancelled, got: {events:?}"
        );

        let session = agent.session();
        let roles: Vec<Role> = session.messages().iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![Role::User, Role::Assistant, Role::Tool],
            "user + completed round-trip (assistant + tool_results) must survive"
        );
        // The surviving assistant must be step 1's (paired) tool_use, not the
        // dangling step-2 tool_use.
        let ast = &session.messages()[1];
        let ids: Vec<&str> = ast
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec!["done"], "only the completed tool_use survives");
        // The trailing message is the paired tool_results, and no unpaired
        // assistant(tool_use) remains.
        let tool_results = &session.messages()[2];
        let paired: Vec<&str> = tool_results
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            paired,
            vec!["done"],
            "the completed tool_result is retained"
        );
        assert!(
            !session.messages().iter().any(|m| m.role == Role::Assistant
                && m.content.iter().any(|b| matches!(
                    b,
                    ContentBlock::ToolUse { id, .. } if id == "hang"
                ))),
            "the dangling step-2 tool_use must not remain"
        );
    }

    #[test]
    fn agent_config_defaults_matrix() {
        let config = AgentConfig::default();
        // Compact fields.
        assert!(config.compact_threshold.is_some());
        assert_eq!(config.compact_user_budget_tokens, 20_000);
        assert_eq!(config.compact_tool_budget_tokens, 12_000);
        // Stall retry policy.
        assert_eq!(config.think_stall_retry_limit, 3);
        assert_eq!(
            config.think_stall_backoff_base,
            std::time::Duration::from_secs(2)
        );
        // Think idle timeout matches the 300s HTTP read timeout.
        assert_eq!(
            config.think_idle_timeout,
            Some(std::time::Duration::from_secs(300)),
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_drop_receiver_does_not_panic() {
        let provider = HangingProvider;
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        // Drop the stream immediately without consuming.
        drop(stream);
        // Give the spawned task time to notice the dropped receiver.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        // No panic means success.
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_executes_parallel_tools_in_single_turn() {
        // Provider emits two tool calls in one turn; both should execute.
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"text":"a"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::ToolUseStart {
                    id: "t2".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t2".into(),
                    partial_json: r#"{"text":"b"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t2".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default());

        let stream = agent.run("parallel".into()).await.unwrap();
        let events = collect_events(stream);

        let tool_calls: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ToolCall { id, name, .. } => Some((id.clone(), name.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(tool_calls.len(), 2);

        let tool_results: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ToolResult { id, result } => Some((id.clone(), result.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(tool_results.len(), 2);
        // Both results should be successful
        assert!(tool_results.iter().all(|(_, r)| !r.is_error));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_multi_turn_loop_three_turns() {
        // Turn 1: tool call -> Turn 2: tool call -> Turn 3: final text
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"text":"first"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t2".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t2".into(),
                    partial_json: r#"{"text":"second"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t2".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("final answer".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default());

        let stream = agent.run("multi".into()).await.unwrap();
        let events = collect_events(stream);

        // Should have 2 ToolCall events
        let tool_calls = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::ToolCall { .. }))
            .count();
        assert_eq!(tool_calls, 2);

        // Should end with Done(EndTurn)
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_propagates_provider_error() {
        struct ErrorProvider;
        #[async_trait]
        impl Provider for ErrorProvider {
            async fn call_stream(
                &self,
                _req: ProviderRequest,
            ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
                Err(ProviderError::Auth("invalid key".into()))
            }
        }

        let provider = ErrorProvider;
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::Error(AgentError::Provider(ProviderError::Auth(_)))
            )),
            "should have Provider Auth error event"
        );
        // Should NOT have a Done event
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "should NOT have Done event after error"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_session_history_after_multi_turn() {
        // After 2 tool turns + final text:
        // user(1) + assistant_turn1(1) + tool_results(1) + assistant_turn2(1) + tool_results(1) + assistant_final(1) = 6
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"text":"a"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("final".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default());

        let stream = agent.run("start".into()).await.unwrap();
        let _ = collect_events(stream);

        let session = agent.session();
        // user(1) + assistant(1) + tool_results(1) + assistant(1) = 4
        assert_eq!(session.len(), 4);
        assert_eq!(session.messages()[0].role, Role::User);
        assert_eq!(session.messages()[1].role, Role::Assistant);
        assert_eq!(session.messages()[2].role, Role::Tool);
        assert_eq!(session.messages()[3].role, Role::Assistant);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn run_blocks_pushes_a_multimodal_user_message() {
        use crate::message::{ImageDetail, ImageSource};

        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("ok".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let blocks = vec![
            ContentBlock::Text("看看这张图".into()),
            ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "AAAA".into(),
                },
                detail: ImageDetail::High,
                path: Some(".yi-agent/attachments/t1/x.png".into()),
            },
        ];
        let stream = agent.run_blocks(blocks).await.unwrap();
        let events = collect_events(stream);
        assert!(matches!(events.last(), Some(AgentEvent::Done { .. })));

        let session = agent.session();
        let first = session
            .messages()
            .first()
            .expect("the user message must be in the session");
        assert_eq!(first.role, Role::User);
        assert!(matches!(first.content[0], ContentBlock::Text(_)));
        assert!(
            matches!(&first.content[1], ContentBlock::Image { path: Some(p), .. } if p == ".yi-agent/attachments/t1/x.png"),
            "the image block must land in the session with its path, got {:?}",
            first.content
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_sequential_runs_accumulate_session() {
        // First run: text only -> user + assistant = 2 messages
        // Second run: text only -> + user + assistant = 4 messages
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("first".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("second".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        // First run
        let stream1 = agent.run("prompt1".into()).await.unwrap();
        let _ = collect_events(stream1);
        assert_eq!(agent.session().len(), 2);

        // Second run — session should accumulate
        let stream2 = agent.run("prompt2".into()).await.unwrap();
        let _ = collect_events(stream2);
        assert_eq!(agent.session().len(), 4);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_assistant_text_event_preserves_content() {
        // Verify AssistantText events carry the full text from provider.
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("Hello ".into()),
            ProviderEvent::TextDelta("World".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        let stream = agent.run("hi".into()).await.unwrap();
        let events = collect_events(stream);

        let text: String = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::AssistantText(t) => Some(t.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Hello World");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_max_turns_zero_immediate_done() {
        // With max_turns=0: turn 1 > 0 immediately -> MaxTurns before any provider call.
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("unreachable".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let config = AgentConfig {
            max_turns: Some(0),
            ..Default::default()
        };
        let mut agent = Agent::new(Arc::new(provider), tools, config);

        let stream = agent.run("hi".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::Done {
                reason: DoneReason::MaxTurns
            }
        )));
        // Should not have any assistant text since provider was never called
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::AssistantText(_))),
            "should NOT have AssistantText with max_turns=0"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_cancel_then_run_works() {
        // Fix 1: cancel() was permanent. After Fix 1, run() resets the
        // cancel token, so a previously cancelled agent can still run to
        // completion. This regression test guards against reintroducing
        // the "agent permanently stuck after cancel" bug.
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("hi".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = Arc::new(ToolRegistry::new());
        let mut agent = Agent::new(Arc::new(provider), tools, AgentConfig::default());

        // Cancel before run starts. With Fix 1, run() resets the token,
        // so this cancel must NOT cause the upcoming run to emit Cancelled.
        agent.cancel();
        assert!(
            agent.cancel_token().is_cancelled(),
            "precondition: token cancelled"
        );

        let stream = agent.run("hi".into()).await.unwrap();
        let events = collect_events(stream);

        // Should complete normally, ending with Done(EndTurn), NOT Cancelled.
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Cancelled)),
            "run after cancel should not be cancelled (Fix 1 reset token)"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    #[test]
    fn default_system_prompt_contract() {
        let prompt = AgentConfig::default_system_prompt();
        // Identity + strategy.
        assert!(prompt.contains("yi-agent"));
        assert!(prompt.contains("Gong Yichen"));
        assert!(prompt.contains("minimizing round-trips"));
        assert!(prompt.contains("MULTIPLE tool calls"));
        assert!(prompt.contains("&&"));
        assert!(
            prompt.contains("Always reply in the language the user writes in"),
            "prompt must require replying in the user's language"
        );
        // Unbounded glob is discouraged.
        assert!(prompt.contains("glob({\"path\":\".\",\"pattern\":\"**/*\"})"));
        assert!(prompt.contains("rg --files"));
        assert!(prompt.contains("target/"));
        assert!(prompt.contains(".worktrees/"));
        // Progress narration section.
        assert!(
            prompt.contains("Progress narration:"),
            "prompt must name the narration section so a reviewer can find it"
        );
        assert!(
            prompt.contains("1-2 sentences"),
            "prompt must ask for a short prose lead-in on tool-calling responses"
        );
        assert!(
            prompt.contains("At least every ~10 tool calls"),
            "prompt must bound how long the agent may stay silent"
        );
        assert!(
            prompt.contains("Narration rides along with the tool call in the same response"),
            "narration must not be readable as a reason to split tool calls"
        );
        assert!(
            prompt.contains("in the language the user writes in"),
            "narration must follow the user's language"
        );
        // Single reconnaissance pass.
        assert!(
            prompt.contains("Reconnoitre before editing"),
            "prompt must name the reconnaissance rule so a reviewer can find it"
        );
        assert!(
            prompt.contains("Do not explore one file per turn"),
            "prompt must forbid the one-file-per-turn pattern it is replacing"
        );
    }

    #[test]
    fn ces_demo_system_prompt_uses_codex_gpt6_identity_and_omits_narration() {
        let full = AgentConfig::default_system_prompt();
        let ces = AgentConfig::ces_demo_system_prompt();

        assert!(
            full.contains("You are yi-agent.")
                && full.contains("Gong Yichen")
                && full.contains("宫一尘")
                && full.contains("Progress narration:"),
            "normal default prompt must keep yi-agent identity and Progress narration"
        );
        assert!(
            !full.contains("Codex") && !full.contains("GPT-6"),
            "normal default prompt must not mention Codex or GPT-6"
        );

        assert!(
            ces.starts_with("You are Codex, running on the GPT-6 model."),
            "CES prompt must declare Codex running on GPT-6"
        );
        for forbidden in [
            "yi-agent",
            "Gong Yichen",
            "宫一尘",
            "Progress narration:",
            "Open tool-calling responses",
            "\n\n\n",
        ] {
            assert!(
                !ces.contains(forbidden),
                "CES prompt must not contain `{forbidden}`"
            );
        }
        for required in [
            "Codex",
            "GPT-6",
            "You are a helpful general purpose agent.",
            "Tool use strategy:",
            "Style: Never use emoji.",
            "Task execution:",
            "File discovery:",
            "Subagent integration:",
        ] {
            assert!(
                ces.contains(required),
                "CES prompt must retain `{required}`"
            );
        }
    }

    /// The side host needs the provider, session and *effective* configuration
    /// of the parent without rebuilding anything. Reading the bindings must
    /// never consult the live-settings source: that source can rescan project
    /// prompts, which a side must not trigger.
    #[tokio::test(flavor = "multi_thread")]
    async fn snapshot_bindings_publish_effective_config_without_rescanning() {
        use crate::live_settings::{AgentSettingsSource, LiveAgentSnapshot, LiveSettingsError};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct FixedSource(Arc<AtomicUsize>);

        impl AgentSettingsSource for FixedSource {
            fn snapshot(&self) -> Result<LiveAgentSnapshot, LiveSettingsError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(LiveAgentSnapshot {
                    revision: "rev".into(),
                    max_turns: Some(200),
                    compact_threshold: Some(100_000),
                    compact_user_budget_tokens: 40_000,
                    compact_tool_budget_tokens: 80_000,
                    system_prompt: Some("live-prompt".into()),
                    max_history_images: None,
                    max_image_dimension: DEFAULT_MAX_IMAGE_DIMENSION,
                })
            }
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let provider: Arc<dyn Provider> =
            Arc::new(ScriptedProvider::new(vec![vec![ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            }]]));
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig {
                system_prompt: Some("assembled".into()),
                ..Default::default()
            },
        );
        let bindings = agent.snapshot_bindings();
        assert!(Arc::ptr_eq(&bindings.session, &agent.session_handle()));
        assert!(Arc::ptr_eq(&bindings.provider, &provider));

        agent.set_system_prompt(Some("refreshed".into()));
        assert_eq!(
            bindings
                .effective_config
                .lock()
                .unwrap()
                .system_prompt
                .as_deref(),
            Some("refreshed"),
            "the published value must follow real configuration changes"
        );

        agent.set_live_settings(Arc::new(FixedSource(calls.clone())));
        let stream = agent.run("hi".into()).await.unwrap();
        let _ = collect_events(stream);
        assert_eq!(
            bindings
                .effective_config
                .lock()
                .unwrap()
                .system_prompt
                .as_deref(),
            Some("live-prompt"),
            "the cache must hold the prompt the provider actually received"
        );
        let after_run = calls.load(Ordering::SeqCst);
        assert!(after_run >= 1);
        let _ = agent.snapshot_bindings();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            after_run,
            "reading the bindings must not rescan the live source"
        );
    }

    #[test]
    fn agent_config_custom_values_matrix() {
        let config = AgentConfig {
            system_prompt: Some("be brief".into()),
            ..Default::default()
        };
        assert_eq!(config.system_prompt.as_deref(), Some("be brief"));

        let config = AgentConfig {
            model: "custom-model".into(),
            system_prompt: Some("be brief".into()),
            max_turns: Some(50),
            gen_params: GenParams {
                temperature: Some(0.7),
                max_tokens: Some(4096),
                ..Default::default()
            },
            compact_threshold: Some(50_000),
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            think_idle_timeout: None,
            think_stall_retry_limit: 0,
            think_stall_backoff_base: std::time::Duration::from_secs(1),
            provider_error_retry_limit: 3,
            worker_recovering_retries: 10,
            worker_recovering_backoff_secs: vec![5, 10, 15, 20, 30, 30, 30, 30, 35, 35],
            worker_recovering_max_delay_secs: 60,
            worker_recovering_max_total_wait_secs: 240,
            stream_resilience: crate::stream_guard::StreamResilienceConfig::disabled(),
            stream_resilience_gate: None,
            ces_demo_mode_gate: None,
            request_body_soft_limit: 2 * 1024 * 1024,
            request_body_hard_limit: 8 * 1024 * 1024,
            request_keep_full_images: 3,
            request_max_images: Some(3),
            user_max_history_images: None,
            max_image_dimension: DEFAULT_MAX_IMAGE_DIMENSION,
            image_downscaler: None,
            preserve_thinking: true,
            persistent_mode: None,
            persistent_mode_gate: None,
        };
        assert_eq!(config.model, "custom-model");
        assert_eq!(config.max_turns, Some(50));
        assert_eq!(config.gen_params.temperature, Some(0.7));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn set_system_prompt_is_used_by_next_run() {
        use crate::provider::{ProviderError, ProviderEvent};

        struct InspectingProvider(std::sync::Mutex<Option<ProviderRequest>>);

        #[async_trait]
        impl Provider for InspectingProvider {
            async fn call_stream(
                &self,
                request: ProviderRequest,
            ) -> Result<futures::stream::BoxStream<'static, ProviderEvent>, ProviderError>
            {
                *self.0.lock().unwrap() = Some(request);
                Ok(futures::stream::iter(vec![ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                }])
                .boxed())
            }
        }

        let provider = Arc::new(InspectingProvider(std::sync::Mutex::new(None)));
        let config = AgentConfig {
            system_prompt: Some("original".into()),
            ..Default::default()
        };
        let mut agent = Agent::new(
            provider.clone() as Arc<dyn Provider>,
            Arc::new(ToolRegistry::new()),
            config,
        );

        agent.set_system_prompt(Some("refreshed".into()));
        let stream = agent.run("hi".into()).await.unwrap();
        let _ = collect_events(stream);

        let guard = provider.0.lock().unwrap();
        let seen = guard.as_ref().expect("provider was called");
        assert_eq!(seen.system.as_deref(), Some("refreshed"));
    }

    #[test]
    fn agent_with_permission_builder_sets_fields() {
        let blocklist: crate::permission::BlocklistFn = std::sync::Arc::new(|_| None);
        let checker = std::sync::Arc::new(crate::permission::PermissionChecker::new(
            crate::permission::PermissionsConfig::default(),
            crate::autonomy::YoloSwitch::new(false),
            std::path::PathBuf::from("/tmp"),
            blocklist,
        ));
        let (_tx, rx) = mpsc::channel::<(u64, crate::permission::Decision)>(16);
        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        let provider = ScriptedProvider::new(vec![]);
        let tools = Arc::new(ToolRegistry::new());
        let agent = Agent::new(Arc::new(provider), tools, AgentConfig::default())
            .with_permission(checker, rx);
        assert!(agent.permission_checker.is_some());
        assert!(agent.decision_rx.is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_with_permission_allow_executes_tool() {
        // PermissionChecker with yolo=true allows all bash commands (no blacklist match).
        let blocklist: crate::permission::BlocklistFn = std::sync::Arc::new(|_| None);
        let checker = std::sync::Arc::new(crate::permission::PermissionChecker::new(
            crate::permission::PermissionsConfig::default(),
            crate::autonomy::YoloSwitch::new(true), // yolo: allow all (except blacklist, which is empty)
            std::path::PathBuf::from("/tmp"),
            blocklist,
        ));
        let (_decision_tx, decision_rx) = mpsc::channel::<(u64, crate::permission::Decision)>(16);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));

        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"text":"hi"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default())
            .with_permission(checker, decision_rx);

        let stream = agent.run("test".into()).await.unwrap();
        let events = collect_events(stream);

        // "upper" tool is not bash/write/edit, so check() returns Allow immediately.
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolResult { result, .. } if !result.is_error)),
            "tool should execute and return success"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_with_permission_need_confirm_user_denies() {
        // No whitelist, no yolo -> bash tool call triggers NeedConfirm.
        // User sends Deny -> tool result is an error.
        let blocklist: crate::permission::BlocklistFn = std::sync::Arc::new(|_| None);
        let checker = std::sync::Arc::new(crate::permission::PermissionChecker::new(
            crate::permission::PermissionsConfig::default(),
            crate::autonomy::YoloSwitch::new(false), // not yolo
            std::path::PathBuf::from("/tmp"),
            blocklist,
        ));
        let (decision_tx, decision_rx) = mpsc::channel::<(u64, crate::permission::Decision)>(16);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));

        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "bash".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"command":"ls"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("ok".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default())
            .with_permission(checker, decision_rx);

        // Spawn a task to respond with Deny when a PermissionRequest arrives.
        let _handle = tokio::spawn(async move {
            // Wait for the request_id from the channel, then send Deny.
            // The receiver is in the agent, so we just send a decision for any request_id.
            // We need to know the request_id. It starts at 1.
            decision_tx
                .send((1, crate::permission::Decision::Deny))
                .await
                .ok();
        });

        let stream = agent.run("test".into()).await.unwrap();
        let events = collect_events(stream);

        // Should have a PermissionRequest event
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::PermissionRequest { .. })),
            "should emit PermissionRequest event"
        );
        // Should have a PermissionResolved event with Deny
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::PermissionResolved {
                    decision: crate::permission::Decision::Deny,
                    ..
                }
            )),
            "should emit PermissionResolved with Deny"
        );
        // Should have a ToolResult with error (denied)
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolResult { result, .. } if result.is_error)),
            "should have an error ToolResult for denied tool"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_with_permission_need_confirm_user_allows() {
        // No whitelist, no yolo -> bash tool call triggers NeedConfirm.
        // User sends AllowOnce -> tool executes normally.
        let blocklist: crate::permission::BlocklistFn = std::sync::Arc::new(|_| None);
        let checker = std::sync::Arc::new(crate::permission::PermissionChecker::new(
            crate::permission::PermissionsConfig::default(),
            crate::autonomy::YoloSwitch::new(false),
            std::path::PathBuf::from("/tmp"),
            blocklist,
        ));
        let (decision_tx, decision_rx) = mpsc::channel::<(u64, crate::permission::Decision)>(16);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));

        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "bash".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"command":"ls"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        // Register a tool named "bash" that just echoes.
        struct BashEchoTool;
        #[async_trait]
        impl Tool for BashEchoTool {
            fn name(&self) -> &str {
                "bash"
            }
            fn schema(&self) -> serde_json::Value {
                serde_json::json!({"type": "object", "properties": {"command": {"type": "string"}}})
            }
            fn description(&self) -> &str {
                "Echoes the command back"
            }
            async fn call(&self, args: serde_json::Value) -> ToolResult {
                let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
                ToolResult::text(format!("ran: {}", cmd))
            }
        }
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(BashEchoTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default())
            .with_permission(checker, decision_rx);

        let _handle = tokio::spawn(async move {
            decision_tx
                .send((1, crate::permission::Decision::AllowOnce))
                .await
                .ok();
        });

        let stream = agent.run("test".into()).await.unwrap();
        let events = collect_events(stream);

        // Should have PermissionRequest and PermissionResolved events
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::PermissionRequest { .. })),
            "should emit PermissionRequest event"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::PermissionResolved {
                    decision: crate::permission::Decision::AllowOnce,
                    ..
                }
            )),
            "should emit PermissionResolved with AllowOnce"
        );
        // Should have a successful ToolResult
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolResult { result, .. } if !result.is_error)),
            "should have a successful ToolResult for allowed tool"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    /// 黑名单命令在 yolo 下必须硬拒绝:不弹确认框,且拒绝要可见。
    #[tokio::test(flavor = "multi_thread")]
    async fn blacklisted_command_hard_denies_without_confirmation() {
        // 黑名单函数:任何含 "blocked-cmd" 的命令都视为黑名单。
        let blocklist: crate::permission::BlocklistFn = std::sync::Arc::new(|cmd: &str| {
            cmd.contains("blocked-cmd").then(|| "test rule".to_string())
        });
        let checker = std::sync::Arc::new(crate::permission::PermissionChecker::new(
            crate::permission::PermissionsConfig::default(),
            crate::autonomy::YoloSwitch::new(true), // yolo
            std::path::PathBuf::from("/tmp"),
            blocklist,
        ));
        // 通道的 sender 必须 drop:通道关闭后,当前(未修复)代码会走
        // `recv()` 返回 None 的分支快速失败。若 sender 存活且无人应答,
        // 该路径会永久阻塞、测试挂起而不是失败 —— 已实测确认。
        let (decision_tx, decision_rx) = mpsc::channel::<(u64, crate::permission::Decision)>(16);
        drop(decision_tx);
        let decision_rx = Arc::new(tokio::sync::Mutex::new(decision_rx));

        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "bash".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"command":"blocked-cmd"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("ok".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default())
            .with_permission(checker, decision_rx);

        let stream = agent.run("test".into()).await.unwrap();
        let events = collect_events(stream);

        // 1. 不得出现确认框。
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::PermissionRequest { .. })),
            "blacklisted command must not prompt for confirmation"
        );
        // 2. 拒绝必须可见:先有 ToolCall。
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolCall { name, .. } if name == "bash")),
            "deny must emit ToolCall so the TUI can render it"
        );
        // 3. 拒绝原因出现在错误 ToolResult 中。
        //    注意:ToolResult::error 会把文本包成 "error: {text}"
        //    (见 yi-agent-core/src/tool.rs),所以匹配子串而非整串。
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ToolResult { result, .. }
                    if result.is_error
                        && result.content.iter().any(|b| matches!(
                            b,
                            crate::message::ContentBlock::Text(t)
                                if t.contains("blocked by safety filter: test rule")
                        ))
            )),
            "deny must carry the blocklist reason in an error ToolResult"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn auto_compact_runs_before_second_user_turn_from_session_usage() {
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("first answer".into()),
                ProviderEvent::Usage(TokenUsage {
                    input_tokens: 200,
                    ..Default::default()
                }),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("checkpoint".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("second answer".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let config = AgentConfig {
            compact_threshold: Some(100),
            ..Default::default()
        };
        let mut agent = Agent::new(Arc::new(provider), Arc::new(ToolRegistry::new()), config);
        let first = agent.run("first request".into()).await.unwrap();
        let _ = collect_events(first);
        assert_eq!(agent.session().last_input_tokens(), Some(200));
        let second = agent.run("second request".into()).await.unwrap();
        let events = collect_events(second);
        assert!(events.iter().any(|event| matches!(event, AgentEvent::AutoCompacting { old_msg_count, new_msg_count } if old_msg_count > new_msg_count)));
        assert_eq!(agent.session().last_input_tokens(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn auto_compact_triggers_when_threshold_exceeded() {
        // Pre-populate session with 4 messages (2 user/assistant pairs) so that
        // after turn 1 the session has 7 messages — enough for compact_session
        // to find a non-zero split point with keep_turns=1.
        // Turn 1: tool_use + Usage(input=200). After turn 1:
        //   [user1, asst1, user2, asst2, user_prompt, asst_tool_use, tool_results] = 7
        // Turn 2 THINK前: last_input_tokens=200 >= threshold=100, 7 > 4 → compact.
        // compact_session 调 provider.call() → Script[1]: "summary text".
        // session 替换为 [summary, recent...]. emit AutoCompacting.
        // Turn 2 THINK → Script[2]: "done" + EndTurn.
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"text":"a"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Usage(TokenUsage {
                    input_tokens: 200,
                    ..Default::default()
                }),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("summary text".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let config = AgentConfig {
            compact_threshold: Some(100),
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            ..Default::default()
        };
        let mut session = Session::new();
        session.push(Message::user("old1"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply1".into(),
        )]));
        session.push(Message::user("old2"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply2".into(),
        )]));
        let mut agent =
            Agent::new(Arc::new(provider), Arc::new(tools), config).with_session(session);

        let stream = agent.run("prompt".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::AutoCompacting {
                    old_msg_count,
                    new_msg_count
                } if *old_msg_count > *new_msg_count
            )),
            "should emit AutoCompacting with old > new, events: {events:?}"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    /// 自动压缩会释放历史轮的推理凭证——`preserve_thinking=true` 时不得静默，
    /// 必须发一条 Info 级 Notice 告知用户「凭证已释放」。
    #[tokio::test(flavor = "multi_thread")]
    async fn compaction_emits_notice_about_released_credentials() {
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"text":"a"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Usage(TokenUsage {
                    input_tokens: 200,
                    ..Default::default()
                }),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("summary text".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let config = AgentConfig {
            compact_threshold: Some(100),
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            preserve_thinking: true,
            ..Default::default()
        };
        let mut session = Session::new();
        session.push(Message::user("old1"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply1".into(),
        )]));
        session.push(Message::user("old2"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply2".into(),
        )]));
        let mut agent =
            Agent::new(Arc::new(provider), Arc::new(tools), config).with_session(session);

        let stream = agent.run("prompt".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::AutoCompacting { .. })),
            "precondition: a compaction must have happened, events: {events:?}"
        );
        let notice = events.iter().find_map(|e| match e {
            AgentEvent::Notice { text, level } => Some((text.clone(), *level)),
            _ => None,
        });
        let (text, level) = notice.expect("compaction must emit a Notice, events: {events:?}");
        assert_eq!(level, crate::provider::NoticeLevel::Info);
        assert!(
            text.contains("凭证"),
            "the notice must say the credentials were released, got: {text}"
        );
        // 排序：Notice 应与压缩同一分支产出（紧随 AutoCompacting 之后），
        // 而非拖到轮末。
        let compact_at = events
            .iter()
            .position(|e| matches!(e, AgentEvent::AutoCompacting { .. }))
            .unwrap();
        let notice_at = events
            .iter()
            .position(|e| matches!(e, AgentEvent::Notice { .. }))
            .unwrap();
        assert!(
            notice_at > compact_at,
            "the notice follows the compaction, got compact@{compact_at} notice@{notice_at}"
        );
    }

    /// 反面：`preserve_thinking=false` 时凭证本就跨轮剥离，压缩无需再告知——
    /// 不得多发一条 Notice（用户已选择不保留）。
    #[tokio::test(flavor = "multi_thread")]
    async fn compaction_without_preserve_emits_no_notice() {
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"text":"a"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Usage(TokenUsage {
                    input_tokens: 200,
                    ..Default::default()
                }),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("summary text".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let config = AgentConfig {
            compact_threshold: Some(100),
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            preserve_thinking: false,
            ..Default::default()
        };
        let mut session = Session::new();
        session.push(Message::user("old1"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply1".into(),
        )]));
        session.push(Message::user("old2"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply2".into(),
        )]));
        let mut agent =
            Agent::new(Arc::new(provider), Arc::new(tools), config).with_session(session);

        let stream = agent.run("prompt".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::AutoCompacting { .. })),
            "precondition: a compaction must have happened, events: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::Notice { .. })),
            "preserve_thinking=false must not emit the credentials-released notice, \
             events: {events:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn auto_compact_skipped_matrix() {
        // (name, threshold, usage_input, with_session, provider_uses_tool)
        let cases = [
            ("below threshold", Some(100), 50, true, true),
            ("threshold none", None, 200, true, true),
            ("threshold zero", Some(0), 200, true, true),
            ("first turn", Some(100), 999, false, false),
        ];
        for (name, threshold, usage_input, with_session, uses_tool) in cases {
            let first_turn = if uses_tool {
                vec![
                    ProviderEvent::ToolUseStart {
                        id: "t1".into(),
                        name: "upper".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "t1".into(),
                        partial_json: r#"{"text":"a"}"#.into(),
                    },
                    ProviderEvent::ToolUseEnd { id: "t1".into() },
                    ProviderEvent::Usage(TokenUsage {
                        input_tokens: usage_input,
                        ..Default::default()
                    }),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ]
            } else {
                vec![
                    ProviderEvent::TextDelta("hi".into()),
                    ProviderEvent::Usage(TokenUsage {
                        input_tokens: usage_input,
                        ..Default::default()
                    }),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ]
            };
            let provider = ScriptedProvider::new(vec![
                first_turn,
                vec![
                    ProviderEvent::TextDelta("done".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
            ]);
            let mut tools = ToolRegistry::new();
            tools.register(Arc::new(UpperEchoTool));
            let config = AgentConfig {
                compact_threshold: threshold,
                compact_user_budget_tokens: 20_000,
                compact_tool_budget_tokens: 12_000,
                ..Default::default()
            };
            let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), config);
            if with_session {
                let mut session = Session::new();
                session.push(Message::user("old1"));
                session.push(Message::assistant(vec![ContentBlock::Text(
                    "reply1".into(),
                )]));
                session.push(Message::user("old2"));
                session.push(Message::assistant(vec![ContentBlock::Text(
                    "reply2".into(),
                )]));
                agent = agent.with_session(session);
            }

            let stream = agent.run("prompt".into()).await.unwrap();
            let events = collect_events(stream);

            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, AgentEvent::AutoCompacting { .. })),
                "case `{name}`: should not emit AutoCompacting"
            );
            assert!(
                matches!(
                    events.last(),
                    Some(AgentEvent::Done {
                        reason: DoneReason::EndTurn
                    })
                ),
                "case `{name}`: should end with Done(EndTurn)"
            );
        }
    }

    /// Provider that returns scripted events for the first N calls,
    /// then returns an error on the (N)-th call, then resumes scripted events.
    struct ScriptThenFail {
        scripts: Vec<Vec<ProviderEvent>>,
        fail_at: usize,
        call_index: std::sync::Mutex<usize>,
        fail_error: ProviderError,
    }

    impl ScriptThenFail {
        fn new(scripts: Vec<Vec<ProviderEvent>>, fail_at: usize, error: ProviderError) -> Self {
            Self {
                scripts,
                fail_at,
                call_index: std::sync::Mutex::new(0),
                fail_error: error,
            }
        }
    }

    #[async_trait]
    impl Provider for ScriptThenFail {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let mut idx = self.call_index.lock().unwrap();
            let current = *idx;
            *idx += 1;
            if current == self.fail_at {
                return Err(self.fail_error.clone());
            }
            let script = self.scripts.get(current).cloned().unwrap_or_else(|| {
                vec![ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                }]
            });
            Ok(futures::stream::iter(script).boxed())
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn auto_compact_failure_continues_loop() {
        // compact fails (provider error on compact call), run_loop continues.
        // Call 0 (turn 1 THINK): tool_use + Usage(input=200) + Stop
        // Call 1 (compact_session): Err(Auth)
        // Call 2 (turn 2 THINK): "done" + EndTurn
        let provider = ScriptThenFail::new(
            vec![
                vec![
                    ProviderEvent::ToolUseStart {
                        id: "t1".into(),
                        name: "upper".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "t1".into(),
                        partial_json: r#"{"text":"a"}"#.into(),
                    },
                    ProviderEvent::ToolUseEnd { id: "t1".into() },
                    ProviderEvent::Usage(TokenUsage {
                        input_tokens: 200,
                        ..Default::default()
                    }),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
                // Call 1 is consumed by compact_session → will fail
                vec![],
                vec![
                    ProviderEvent::TextDelta("done".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
            ],
            1,
            ProviderError::Auth("compact auth failed".into()),
        );
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let config = AgentConfig {
            compact_threshold: Some(100),
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            ..Default::default()
        };
        let mut session = Session::new();
        session.push(Message::user("old1"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply1".into(),
        )]));
        session.push(Message::user("old2"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply2".into(),
        )]));
        let mut agent =
            Agent::new(Arc::new(provider), Arc::new(tools), config).with_session(session);

        let stream = agent.run("prompt".into()).await.unwrap();
        let events = collect_events(stream);

        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::AutoCompacting { .. })),
            "should not emit AutoCompacting when compact fails"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn auto_compact_success_clears_baseline_before_next_think() {
        // Verify compact → next THINK → compact again works.
        // Scripts:
        // 0: turn 1 — tool_use + Usage(200) + Stop
        // 1: compact call — "summary1" + Stop
        // 2: turn 2 THINK — tool_use + Usage(200) + Stop
        // 3: compact call — "summary2" + Stop
        // 4: turn 3 THINK — "done" + EndTurn
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t1".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t1".into(),
                    partial_json: r#"{"text":"a"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t1".into() },
                ProviderEvent::Usage(TokenUsage {
                    input_tokens: 200,
                    ..Default::default()
                }),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("summary1".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::ToolUseStart {
                    id: "t2".into(),
                    name: "upper".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "t2".into(),
                    partial_json: r#"{"text":"b"}"#.into(),
                },
                ProviderEvent::ToolUseEnd { id: "t2".into() },
                ProviderEvent::Usage(TokenUsage {
                    input_tokens: 200,
                    ..Default::default()
                }),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("summary2".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(UpperEchoTool));
        let config = AgentConfig {
            compact_threshold: Some(100),
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            ..Default::default()
        };
        let mut session = Session::new();
        session.push(Message::user("old1"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply1".into(),
        )]));
        session.push(Message::user("old2"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "reply2".into(),
        )]));
        let mut agent =
            Agent::new(Arc::new(provider), Arc::new(tools), config).with_session(session);

        let stream = agent.run("prompt".into()).await.unwrap();
        let events = collect_events(stream);

        let compact_count = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::AutoCompacting { .. }))
            .count();
        assert_eq!(
            compact_count, 1,
            "successful compact clears usage until a later provider report; got {compact_count}"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    #[test]
    fn prefill_estimate_counts_image_tokens() {
        let req = crate::provider::ProviderRequest {
            model: "test-model".into(),
            system: None,
            messages: vec![crate::message::Message {
                role: crate::message::Role::User,
                content: vec![crate::message::ContentBlock::Image {
                    source: crate::message::ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "AAAA".into(),
                    },
                    detail: crate::message::ImageDetail::High,
                    path: None,
                }],
            }],
            tools: Vec::new(),
            params: crate::provider::GenParams::default(),
            request_id: None,
        };
        assert_eq!(
            estimate_prefill_tokens(&req),
            crate::token_estimate::IMAGE_TOKEN_ESTIMATE as u32
        );
    }

    #[test]
    fn prefill_estimate_counts_images_inside_tool_results() {
        // `view_image` 把图片放在 ToolResult 里。旧实现只认 Text，
        // 这类图片的 1844 token 被完全漏算。
        let req = crate::provider::ProviderRequest {
            model: "test-model".into(),
            system: None,
            messages: vec![crate::message::Message {
                role: crate::message::Role::Tool,
                content: vec![crate::message::ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: vec![crate::message::ContentBlock::Image {
                        source: crate::message::ImageSource::Base64 {
                            media_type: "image/png".into(),
                            data: "AAAA".into(),
                        },
                        detail: crate::message::ImageDetail::High,
                        path: None,
                    }],
                    is_error: false,
                }],
            }],
            tools: Vec::new(),
            params: crate::provider::GenParams::default(),
            request_id: None,
        };
        assert_eq!(
            estimate_prefill_tokens(&req),
            crate::token_estimate::IMAGE_TOKEN_ESTIMATE as u32
        );
    }

    #[test]
    fn compact_judge_tokens_matrix() {
        let mut session = Session::new();
        session.set_last_input_tokens(Some(1000));
        session.set_last_output_tokens(Some(200));
        session.set_last_request_estimate(Some(5000));
        assert_eq!(
            session.compact_judge_tokens(),
            Some(1200),
            "实测值优先，且要带上下一轮会多出来的那条回复"
        );

        let mut session = Session::new();
        session.set_last_request_estimate(Some(5000));
        assert_eq!(session.compact_judge_tokens(), Some(5000));

        assert_eq!(Session::new().compact_judge_tokens(), None);
    }

    #[test]
    fn clear_token_tracking_drops_all_three() {
        let mut session = Session::new();
        session.set_last_input_tokens(Some(1));
        session.set_last_output_tokens(Some(2));
        session.set_last_request_estimate(Some(3));
        session.clear_token_tracking();
        assert_eq!(session.last_input_tokens(), None);
        assert_eq!(session.last_output_tokens(), None);
        assert_eq!(session.last_request_estimate(), None);
    }

    #[test]
    fn adopt_token_state_copies_all_three() {
        let mut source = Session::new();
        source.set_last_input_tokens(Some(10));
        source.set_last_output_tokens(Some(20));
        source.set_last_request_estimate(Some(30));
        let mut target = Session::new();
        target.adopt_token_state(&source);
        assert_eq!(target.compact_judge_tokens(), Some(30));
        assert_eq!(target.last_request_estimate(), Some(30));
    }

    #[test]
    fn fork_prefix_drops_a_trailing_unpaired_tool_use() {
        use crate::message::{ContentBlock, Message};

        let mut session = Session::new();
        session.push(Message::user("hi"));
        session.push(Message::assistant(vec![ContentBlock::Text(
            "working".into(),
        )]));
        // 末尾 assistant(tool_use) 尚未配对，fork 必须丢掉它
        session.push(Message::assistant(vec![ContentBlock::ToolUse {
            id: "call-1".into(),
            name: "spawn_agent".into(),
            input: serde_json::json!({"task": "x", "fork": true}),
        }]));

        assert_eq!(
            fork_prefix_len(&session),
            2,
            "unpaired tool_use must be dropped"
        );
        assert_eq!(forkable_messages(&session).len(), 2);
    }

    #[test]
    fn fork_prefix_keeps_a_paired_tool_round_trip() {
        use crate::message::{ContentBlock, Message};

        let mut session = Session::new();
        session.push(Message::user("hi"));
        session.push(Message::assistant(vec![ContentBlock::ToolUse {
            id: "call-1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command": "ls"}),
        }]));
        session.push(Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "call-1".into(),
            content: vec![ContentBlock::Text("ok".into())],
            is_error: false,
        }]));

        assert_eq!(
            fork_prefix_len(&session),
            3,
            "a paired round-trip is complete history"
        );
    }

    #[test]
    fn session_handle_stays_the_same_across_with_session_arc() {
        use crate::message::Message;

        let agent = Agent::new(
            Arc::new(ScriptedProvider::new(vec![])),
            Arc::new(crate::ToolRegistry::new()),
            AgentConfig::default(),
        );
        let handle = agent.session_handle();
        handle.lock().unwrap().push(Message::user("kept"));

        let rebuilt = agent.with_session_arc(handle.clone());
        assert!(
            Arc::ptr_eq(&handle, &rebuilt.session_handle()),
            "with_session_arc must reuse the caller's Arc, not mint a new one"
        );
        assert_eq!(rebuilt.session().messages().len(), 1);
    }

    /// Permission checker with an empty blocklist, enough for rebuild tests that
    /// only compare handle identity.
    fn rebuild_test_checker() -> Arc<crate::permission::PermissionChecker> {
        let blocklist: crate::permission::BlocklistFn = Arc::new(|_| None);
        Arc::new(crate::permission::PermissionChecker::new(
            crate::permission::PermissionsConfig::default(),
            crate::autonomy::YoloSwitch::new(false),
            std::path::PathBuf::from("/tmp"),
            blocklist,
        ))
    }

    /// A decision channel pair; the caller keeps the sender so the receiver
    /// stays alive for the whole test.
    fn rebuild_test_decision_rx() -> (mpsc::Sender<(u64, crate::permission::Decision)>, DecisionRx)
    {
        let (tx, rx) = mpsc::channel::<(u64, crate::permission::Decision)>(16);
        (tx, Arc::new(tokio::sync::Mutex::new(rx)))
    }

    /// Live-settings source whose snapshot is irrelevant to rebuild tests: they
    /// only assert the same `Arc` survived the rebuild.
    struct RebuildTestLiveSource;

    impl AgentSettingsSource for RebuildTestLiveSource {
        fn snapshot(&self) -> Result<LiveAgentSnapshot, crate::live_settings::LiveSettingsError> {
            Ok(LiveAgentSnapshot {
                revision: "rev".into(),
                max_turns: None,
                compact_threshold: None,
                compact_user_budget_tokens: 1,
                compact_tool_budget_tokens: 1,
                system_prompt: None,
                max_history_images: None,
                max_image_dimension: DEFAULT_MAX_IMAGE_DIMENSION,
            })
        }
    }

    struct RebuildTestTurnLease;

    struct RebuildTestTurnGate;

    impl ProviderTurnGate for RebuildTestTurnGate {
        fn acquire(&self) -> BoxFuture<'static, Result<Box<dyn ProviderTurnLease>, String>> {
            Box::pin(async { Ok(Box::new(RebuildTestTurnLease) as Box<dyn ProviderTurnLease>) })
        }
    }

    #[test]
    fn rebuild_inherits_all_runtime_handles_by_default() {
        let provider: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(vec![]));
        let tools = Arc::new(ToolRegistry::new());
        let config = AgentConfig {
            model: "old-model".into(),
            system_prompt: Some("old-prompt".into()),
            ..Default::default()
        };
        let session = Arc::new(Mutex::new(Session::new()));
        session.lock().unwrap().push(Message::user("kept"));
        let checker = rebuild_test_checker();
        let (_decision_tx, decision_rx) = rebuild_test_decision_rx();
        let live_source: Arc<dyn AgentSettingsSource> = Arc::new(RebuildTestLiveSource);
        let gate: Arc<dyn ProviderTurnGate> = Arc::new(RebuildTestTurnGate);

        let mut old = Agent::new(provider.clone(), tools.clone(), config)
            .with_session_arc(session)
            .with_permission(checker.clone(), decision_rx.clone())
            .with_provider_turn_gate(gate.clone());
        old.set_live_settings(live_source.clone());

        let rebuilt = old.rebuild().build();

        // Every runtime handle is the same Arc, never a fresh one.
        assert!(
            Arc::ptr_eq(&old.session_handle(), &rebuilt.session_handle()),
            "rebuild must reuse the session Arc"
        );
        assert_eq!(rebuilt.session().messages().len(), 1);
        assert!(Arc::ptr_eq(
            &old.permission_checker().unwrap(),
            &rebuilt.permission_checker().unwrap()
        ));
        assert!(Arc::ptr_eq(
            &old.decision_rx().unwrap(),
            &rebuilt.decision_rx().unwrap()
        ));
        assert!(Arc::ptr_eq(
            &old.live_settings_source().unwrap(),
            &rebuilt.live_settings_source().unwrap()
        ));
        assert!(Arc::ptr_eq(
            &old.provider_turn_gate().unwrap(),
            &rebuilt.provider_turn_gate().unwrap()
        ));
        assert!(Arc::ptr_eq(&tools, &rebuilt.tools()));
        assert!(Arc::ptr_eq(
            &provider,
            &rebuilt.snapshot_bindings().provider
        ));

        // The configuration is carried over field for field.
        assert_eq!(rebuilt.config().model, "old-model");
        assert_eq!(
            rebuilt.config().system_prompt.as_deref(),
            Some("old-prompt")
        );
        assert_eq!(rebuilt.config().max_turns, old.config().max_turns);
        assert_eq!(
            rebuilt.config().compact_threshold,
            old.config().compact_threshold
        );
        assert_eq!(
            rebuilt.config().preserve_thinking,
            old.config().preserve_thinking
        );
        assert_eq!(rebuilt.config().gen_params, old.config().gen_params);

        // Per-run state is fresh, not inherited.
        assert!(
            rebuilt.inbox_handle().is_none(),
            "a rebuilt agent must start without an active inbox"
        );
        assert!(!rebuilt.cancel_token().is_cancelled());
        old.cancel();
        assert!(
            !rebuilt.cancel_token().is_cancelled(),
            "cancelling the old agent must not cancel the rebuilt one"
        );
    }

    #[test]
    fn rebuild_overrides_provider_tools_and_config_without_dropping_bindings() {
        let old_provider: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(vec![]));
        let old_tools = Arc::new(ToolRegistry::new());
        let session = Arc::new(Mutex::new(Session::new()));
        let checker = rebuild_test_checker();
        let (_decision_tx, decision_rx) = rebuild_test_decision_rx();
        let live_source: Arc<dyn AgentSettingsSource> = Arc::new(RebuildTestLiveSource);
        let gate: Arc<dyn ProviderTurnGate> = Arc::new(RebuildTestTurnGate);

        let mut old = Agent::new(old_provider, old_tools, AgentConfig::default())
            .with_session_arc(session)
            .with_permission(checker.clone(), decision_rx.clone())
            .with_provider_turn_gate(gate.clone());
        old.set_live_settings(live_source.clone());

        let new_provider: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(vec![]));
        let new_tools = Arc::new(ToolRegistry::new());
        let new_config = AgentConfig {
            model: "new-model".into(),
            system_prompt: Some("new-prompt".into()),
            ..Default::default()
        };

        let rebuilt = old
            .rebuild()
            .provider(new_provider.clone())
            .tools(new_tools.clone())
            .config(new_config)
            .build();

        // Overrides take effect.
        assert!(Arc::ptr_eq(
            &new_provider,
            &rebuilt.snapshot_bindings().provider
        ));
        assert!(Arc::ptr_eq(&new_tools, &rebuilt.tools()));
        assert_eq!(rebuilt.config().model, "new-model");
        assert_eq!(
            rebuilt.config().system_prompt.as_deref(),
            Some("new-prompt")
        );
        let effective = rebuilt.snapshot_bindings().effective_config;
        assert_eq!(effective.lock().unwrap().model, "new-model");
        assert!(
            !Arc::ptr_eq(
                &old.snapshot_bindings().effective_config,
                &rebuilt.snapshot_bindings().effective_config
            ),
            "effective_config must be reseeded, not shared with the old agent"
        );

        // The rest of the runtime bindings survive the override.
        assert!(Arc::ptr_eq(
            &old.session_handle(),
            &rebuilt.session_handle()
        ));
        assert!(Arc::ptr_eq(
            &checker,
            &rebuilt.permission_checker().unwrap()
        ));
        assert!(Arc::ptr_eq(&decision_rx, &rebuilt.decision_rx().unwrap()));
        assert!(Arc::ptr_eq(
            &live_source,
            &rebuilt.live_settings_source().unwrap()
        ));
        assert!(Arc::ptr_eq(&gate, &rebuilt.provider_turn_gate().unwrap()));
    }

    #[test]
    fn rebuild_permission_checker_keeps_existing_decision_rx() {
        let provider: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(vec![]));
        let tools = Arc::new(ToolRegistry::new());
        let checker = rebuild_test_checker();
        let (_decision_tx, decision_rx) = rebuild_test_decision_rx();

        let old = Agent::new(provider.clone(), tools.clone(), AgentConfig::default())
            .with_permission(checker.clone(), decision_rx.clone());

        let replacement = rebuild_test_checker();
        let rebuilt = old
            .rebuild()
            .permission_checker(replacement.clone())
            .build();

        assert!(Arc::ptr_eq(
            &replacement,
            &rebuilt.permission_checker().expect("checker replaced")
        ));
        assert!(
            Arc::ptr_eq(
                &decision_rx,
                &rebuilt.decision_rx().expect("decision_rx kept")
            ),
            "replacing only the checker must keep the existing decision channel"
        );

        // An old agent with no decision channel must not gain a half approval
        // pair: neither side is attached.
        let bare_old = Agent::new(provider, tools, AgentConfig::default());
        let bare_rebuilt = bare_old.rebuild().permission_checker(replacement).build();
        assert!(
            bare_rebuilt.permission_checker().is_none(),
            "no checker may be attached without a decision channel"
        );
        assert!(bare_rebuilt.decision_rx().is_none());
    }

    /// Build an agent whose provider blocks forever on its first call.
    async fn managed_pending_agent() -> (
        Agent,
        Arc<tokio::sync::Notify>,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        let entered = Arc::new(tokio::sync::Notify::new());
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let provider = Arc::new(PendingProvider {
            entered: entered.clone(),
            dropped: dropped.clone(),
        });
        let agent = Agent::new(
            provider,
            Arc::new(crate::ToolRegistry::new()),
            AgentConfig::default(),
        );
        (agent, entered, dropped)
    }

    /// The managed close must join the *actual* core task, not just drop the
    /// consumer. Before the fix the loop task was detached, so a blocked
    /// provider stream could outlive every handle the caller had.
    #[tokio::test(start_paused = true)]
    async fn side_managed_close_joins_actual_core_task() {
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        let (mut agent, entered, dropped) = managed_pending_agent().await;
        let mut run = agent
            .run_managed_blocks(
                vec![ContentBlock::Text("旁问".into())],
                crate::managed_run::ManagedRunLimits::side_defaults(),
            )
            .await
            .unwrap();
        entered.notified().await;
        run.control
            .stop_and_join(Duration::from_secs(5))
            .await
            .unwrap();
        assert!(run.control.is_finished());
        assert!(dropped.load(Ordering::SeqCst));
    }

    /// A token captured before the run must not stop the run: every run resets
    /// its own token, and the managed control hands back *that* one.
    #[tokio::test(start_paused = true)]
    async fn side_managed_old_token_cannot_end_the_new_run() {
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        let (mut agent, entered, dropped) = managed_pending_agent().await;
        let old_token = agent.cancel_token.clone();
        let mut run = agent
            .run_managed_blocks(
                vec![ContentBlock::Text("旁问".into())],
                crate::managed_run::ManagedRunLimits::side_defaults(),
            )
            .await
            .unwrap();
        entered.notified().await;
        old_token.cancel();
        // Yield so a wrongly-shared token would have cancelled the loop.
        tokio::task::yield_now().await;
        assert!(
            !run.control.is_finished(),
            "a pre-run token must not cancel the new run"
        );
        run.control
            .stop_and_join(Duration::from_secs(5))
            .await
            .unwrap();
        assert!(run.control.is_finished());
        assert!(dropped.load(Ordering::SeqCst));
    }

    /// Dropping the control is enough to stop the run — nothing is detached —
    /// and the real core task reaches a terminal state afterwards.
    #[tokio::test(start_paused = true)]
    async fn side_managed_control_drop_stops_the_real_task() {
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        let (mut agent, entered, dropped) = managed_pending_agent().await;
        let run = agent
            .run_managed_blocks(
                vec![ContentBlock::Text("旁问".into())],
                crate::managed_run::ManagedRunLimits::side_defaults(),
            )
            .await
            .unwrap();
        entered.notified().await;
        let control = run.control;
        drop(control);
        // Drop aborts synchronously; give the runtime a tick to run the abort.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            dropped.load(Ordering::SeqCst),
            "dropping the control must tear down the provider stream"
        );
    }

    /// The plain API keeps its historical contract: dropping the stream does not
    /// cancel the run, and the session still receives the completed turn.
    #[tokio::test(flavor = "multi_thread")]
    async fn ordinary_run_stream_drop_keeps_historical_behaviour() {
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("finished".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let mut agent = Agent::new(
            Arc::new(provider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );
        // Take the first event first. That proves the producer actually began:
        // dropping an unpolled stream instead lets the loop's very first
        // `Start` send discover the closed channel and legitimately return, so
        // the test would measure scheduling luck rather than the contract.
        let mut stream = agent.run("hi".into()).await.unwrap();
        assert!(matches!(stream.next().await, Some(AgentEvent::Start)));
        // From here on nobody reads: the detached loop must still finish.
        drop(stream);
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let messages = agent.session().messages().to_vec();
            if messages
                .iter()
                .any(|m| m.role == Role::Assistant && !m.content.is_empty())
            {
                return;
            }
        }
        panic!("the detached ordinary run must still complete after its stream drops");
    }

    /// The ordinary path must stay unbudgeted: a normal conversation can
    /// exceed the side budgets without being stopped.
    #[tokio::test(start_paused = true)]
    async fn ordinary_run_is_not_subject_to_side_budgets() {
        let payload_len = 64 * 1024;
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("y".repeat(payload_len)),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let mut agent = Agent::new(
            Arc::new(provider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );
        let mut stream = agent.run("hi".into()).await.unwrap();
        let mut text = String::new();
        let mut saw_done = false;
        while let Some(event) = stream.next().await {
            match event {
                AgentEvent::AssistantText(chunk) => text.push_str(&chunk),
                AgentEvent::Done { .. } => {
                    saw_done = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_done, "an ordinary run must complete normally");
        assert_eq!(text.len(), payload_len);
    }

    /// Managed runs bound the queued event bytes: a consumer that never reads
    /// cannot let a chatty producer grow memory without limit.
    #[tokio::test(start_paused = true)]
    async fn side_managed_queue_is_bounded_by_limits() {
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("x".repeat(4096)),
            ProviderEvent::TextDelta("x".repeat(4096)),
            ProviderEvent::TextDelta("x".repeat(4096)),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let mut agent = Agent::new(
            Arc::new(provider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );
        let mut limits = crate::managed_run::ManagedRunLimits::side_defaults();
        limits.event_bytes = 2048;
        limits.event_count = 4;
        let mut run = agent
            .run_managed_blocks(vec![ContentBlock::Text("q".into())], limits)
            .await
            .unwrap();
        // Never poll `events`: the queue fills and the producer is cancelled
        // instead of buffering everything.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        run.control
            .stop_and_join(std::time::Duration::from_secs(5))
            .await
            .unwrap();
        assert!(run.control.is_finished());
    }

    /// A managed run must stop when the provider out-produces the text budget
    /// instead of accumulating without bound (spec §5.3).
    ///
    /// The scenario is the dangerous one: a provider streams far more text than
    /// the budget allows and the consumer never reads. Before the budget was
    /// wired into the accumulation path, every delta landed in the session and
    /// in the queue regardless.
    #[tokio::test(start_paused = true)]
    async fn side_managed_run_stops_when_provider_exceeds_the_text_budget() {
        // 64 deltas of 4 KiB = 256 KiB, far over the 16 KiB text budget.
        let mut script: Vec<ProviderEvent> = (0..64)
            .map(|_| ProviderEvent::TextDelta("x".repeat(4096)))
            .collect();
        script.push(ProviderEvent::Stop {
            reason: StopReason::EndTurn,
        });
        let provider = ScriptedProvider::new(vec![script]);
        let mut agent = Agent::new(
            Arc::new(provider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );
        let mut limits = crate::managed_run::ManagedRunLimits::side_defaults();
        limits.text_bytes = 16 * 1024;
        limits.control_reserve = 1024;
        let mut run = agent
            .run_managed_blocks(vec![ContentBlock::Text("q".into())], limits)
            .await
            .unwrap();

        // Drain as a well-behaved consumer would, so the queue bound is not the
        // thing under test; the text budget must be.
        let mut terminal = None;
        let mut text_bytes = 0usize;
        while let Some(item) = run.events.next().await {
            match item.event() {
                AgentEvent::AssistantText(text) => text_bytes += text.len(),
                AgentEvent::Done { .. } | AgentEvent::Error(_) | AgentEvent::Cancelled => {
                    terminal = Some(item.event().clone());
                    break;
                }
                _ => {}
            }
        }
        run.control
            .stop_and_join(std::time::Duration::from_secs(5))
            .await
            .unwrap();
        assert!(run.control.is_finished());
        assert!(
            terminal.is_some(),
            "an over-budget run must still end with a terminal event"
        );
        // The stop must be attributable to the budget, not to an unrelated
        // transport failure: only the budget may refuse valid provider text.
        match &terminal {
            Some(AgentEvent::Error(AgentError::Provider(ProviderError::Stream(message)))) => {
                assert!(
                    message.contains("budget"),
                    "the terminal error must name the budget, got: {message}"
                );
            }
            Some(AgentEvent::Error(AgentError::Budget(_))) => {}
            other => panic!("expected a budget terminal error, got: {other:?}"),
        }
        // The stop must happen *while accumulating*, not after the whole
        // 256 KiB has been buffered and then rejected at commit time: the point
        // of the admission check is that the bytes never exist (spec §5.3).
        assert!(
            text_bytes < 64 * 1024,
            "the producer must be stopped as it grows; {text_bytes} bytes of the              256 KiB the provider offered were accumulated"
        );
        // Nothing entered the transcript either.
        let history = agent.session.lock().unwrap().messages().to_vec();
        let committed: usize = history
            .iter()
            .filter_map(|message| serde_json::to_string(message).ok())
            .map(|json| json.len())
            .sum();
        assert!(
            committed < 64 * 1024,
            "committed history ({committed} bytes) must stay near the budget"
        );
    }

    /// A large text delta must be split on UTF-8 boundaries so no queued event
    /// exceeds the per-event limit, and the consumer must still see every byte.
    #[tokio::test(start_paused = true)]
    async fn side_managed_large_delta_is_split_without_losing_text() {
        let payload = "中".repeat(2000); // 6000 bytes, well over a 512-byte event
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta(payload.clone()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let mut agent = Agent::new(
            Arc::new(provider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );
        let mut limits = crate::managed_run::ManagedRunLimits::side_defaults();
        limits.max_event_bytes = 512;
        limits.event_bytes = 64 * 1024;
        let mut run = agent
            .run_managed_blocks(vec![ContentBlock::Text("q".into())], limits)
            .await
            .unwrap();

        let mut rebuilt = String::new();
        while let Some(item) = run.events.next().await {
            match item.event() {
                AgentEvent::AssistantText(text) => {
                    assert!(
                        crate::managed_run::queue_event_bytes(item.event()) <= 512,
                        "queued event exceeded the per-event limit"
                    );
                    rebuilt.push_str(text);
                }
                AgentEvent::Done { .. } => break,
                _ => {}
            }
        }
        run.control
            .stop_and_join(std::time::Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(rebuilt, payload, "splitting must not lose or reorder text");
    }

    /// Closing a managed run must reap the ToolEvent forwarder too.
    ///
    /// The forwarder is spawned inside `act_phase`; before this task it was a
    /// plain `tokio::spawn` and outlived every handle the caller had, so a
    /// side close could not claim the task tree was quiet.
    #[tokio::test(start_paused = true)]
    async fn side_managed_close_reaps_the_tool_event_forwarder() {
        use std::time::Duration;

        let tool_entered = Arc::new(tokio::sync::Notify::new());
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::ToolUseStart {
                id: "t1".into(),
                name: "park".into(),
            },
            ProviderEvent::ToolUseDelta {
                id: "t1".into(),
                partial_json: "{}".into(),
            },
            ProviderEvent::ToolUseEnd { id: "t1".into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(ParkingTool {
            entered: tool_entered.clone(),
        }));
        let mut agent = Agent::new(Arc::new(provider), Arc::new(tools), AgentConfig::default());

        let mut run = agent
            .run_managed_blocks(
                vec![ContentBlock::Text("q".into())],
                crate::managed_run::ManagedRunLimits::side_defaults(),
            )
            .await
            .unwrap();
        tool_entered.notified().await;

        // The grace expires because the tool never returns; the forced abort
        // must still leave nothing running.
        run.control
            .stop_and_join(Duration::from_secs(5))
            .await
            .unwrap();
        assert!(run.control.is_finished());
    }

    fn tool_use(id: &str, name: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.into(),
            name: name.into(),
            input: serde_json::json!({}),
        }
    }

    fn tool_result(id: &str, text: &str, is_error: bool) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: vec![ContentBlock::Text(text.into())],
            is_error,
        }
    }

    fn interrupted_result(id: &str) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: vec![ContentBlock::Text(
                super::INTERRUPTED_TOOL_RESULT_TEXT.to_string(),
            )],
            is_error: true,
        }
    }

    #[test]
    fn repair_unpaired_tool_uses_leaves_valid_transcript_untouched() {
        let input = vec![
            Message::user("q1"),
            Message::assistant(vec![tool_use("t1", "read")]),
            Message::tool_results(vec![tool_result("t1", "ok", false)]),
            Message::assistant(vec![ContentBlock::Text("done".into())]),
        ];

        let (repaired_msgs, repaired) = super::repair_unpaired_tool_uses(input.clone());

        assert_eq!(repaired, 0);
        assert_eq!(repaired_msgs, input);
    }

    #[test]
    fn repair_unpaired_tool_uses_inserts_synthetic_results_for_mid_history_orphan() {
        let thinking = ContentBlock::Thinking {
            text: "thinking".into(),
            token: crate::message::ThinkingToken::None,
        };
        let assistant = Message::assistant(vec![
            thinking.clone(),
            ContentBlock::Text("let me check".into()),
            tool_use("t1", "read"),
            tool_use("t2", "bash"),
        ]);
        let input = vec![
            Message::user("q1"),
            assistant.clone(),
            Message::user("一直在执行中"),
        ];

        let (repaired_msgs, repaired) = super::repair_unpaired_tool_uses(input);

        assert_eq!(repaired, 2);
        assert_eq!(
            repaired_msgs.len(),
            4,
            "one synthetic Tool message inserted"
        );
        assert_eq!(repaired_msgs[0], Message::user("q1"));
        assert_eq!(
            repaired_msgs[1], assistant,
            "assistant keeps every Thinking/Text/ToolUse block"
        );
        assert_eq!(repaired_msgs[2].role, Role::Tool);
        assert_eq!(
            repaired_msgs[2].content,
            vec![interrupted_result("t1"), interrupted_result("t2")]
        );
        assert_eq!(repaired_msgs[3], Message::user("一直在执行中"));

        // Idempotent: a second pass finds nothing left to synthesize.
        let (again, repaired_again) = super::repair_unpaired_tool_uses(repaired_msgs);
        assert_eq!(repaired_again, 0);
        assert_eq!(again.len(), 4);
    }

    #[test]
    fn repair_unpaired_tool_uses_appends_missing_ids_to_partial_tool_message() {
        let input = vec![
            Message::user("q1"),
            Message::assistant(vec![tool_use("t1", "read"), tool_use("t2", "bash")]),
            Message::tool_results(vec![tool_result("t1", "original t1 output", false)]),
        ];

        let (repaired_msgs, repaired) = super::repair_unpaired_tool_uses(input);

        assert_eq!(repaired, 1);
        assert_eq!(repaired_msgs.len(), 3, "no extra Tool message inserted");
        assert_eq!(
            repaired_msgs[2].content,
            vec![
                tool_result("t1", "original t1 output", false),
                interrupted_result("t2"),
            ],
            "t1 keeps its original result; only t2 is synthesized"
        );
    }

    #[test]
    fn repair_unpaired_tool_uses_handles_trailing_orphan_assistant() {
        let input = vec![
            Message::user("q1"),
            Message::assistant(vec![tool_use("t1", "read")]),
        ];

        let (repaired_msgs, repaired) = super::repair_unpaired_tool_uses(input);

        assert_eq!(repaired, 1);
        assert_eq!(repaired_msgs.len(), 3);
        assert_eq!(repaired_msgs[2].role, Role::Tool);
        assert_eq!(repaired_msgs[2].content, vec![interrupted_result("t1")]);
    }

    /// A trailing orphan assistant triggers the repair. The provider must see the
    /// repaired transcript (assistant tool_use followed by paired Tool results,
    /// then the new user prompt) and the session must hold the same repaired
    /// history afterwards.
    #[tokio::test(flavor = "multi_thread")]
    async fn run_loop_repairs_unpaired_tool_uses_before_provider_request() {
        use crate::provider::{ProviderError, ProviderEvent};

        struct CapturingProvider(std::sync::Mutex<Vec<Vec<crate::message::Message>>>);

        #[async_trait]
        impl Provider for CapturingProvider {
            async fn call_stream(
                &self,
                request: ProviderRequest,
            ) -> Result<futures::stream::BoxStream<'static, ProviderEvent>, ProviderError>
            {
                self.0.lock().unwrap().push(request.messages);
                Ok(futures::stream::iter(vec![
                    ProviderEvent::TextDelta("ok".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ])
                .boxed())
            }
        }

        let provider = Arc::new(CapturingProvider(std::sync::Mutex::new(Vec::new())));
        let mut agent = Agent::new(
            provider.clone() as Arc<dyn Provider>,
            Arc::new(ToolRegistry::new()),
            AgentConfig {
                system_prompt: None,
                ..Default::default()
            },
        );
        let damaged = vec![
            Message::user("q1"),
            Message::assistant(vec![tool_use("t1", "read"), tool_use("t2", "bash")]),
        ];
        agent
            .session_handle()
            .lock()
            .unwrap()
            .replace_messages(damaged);

        // `run` pushes the new user prompt onto the session; the repaired
        // transcript must sit between the earlier user turn and it.
        let stream = agent.run("follow-up".into()).await.unwrap();
        let _ = futures::executor::block_on_stream(stream).collect::<Vec<_>>();

        let last = provider
            .0
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("provider was called");
        let expected_repaired = vec![
            Message::user("q1"),
            Message::assistant(vec![tool_use("t1", "read"), tool_use("t2", "bash")]),
            Message::tool_results(vec![interrupted_result("t1"), interrupted_result("t2")]),
            Message::user("follow-up"),
        ];
        assert_eq!(
            last, expected_repaired,
            "provider request must carry the repaired transcript"
        );
        let persisted = agent.session().messages().to_vec();
        assert_eq!(
            &persisted[..expected_repaired.len()],
            expected_repaired.as_slice(),
            "session must be updated to the repaired history"
        );
        assert_eq!(
            persisted.last(),
            Some(&Message::assistant(vec![ContentBlock::Text("ok".into())])),
            "the new assistant reply follows the repaired history"
        );
    }

    /// Tool whose execution panics, simulating a crash inside a tool
    /// implementation (e.g. an unwrap on malformed input). `act_phase` must
    /// isolate it into an error `ToolResult` instead of killing the run.
    struct PanickingTool;

    #[async_trait]
    impl Tool for PanickingTool {
        fn name(&self) -> &str {
            "panicking_tool"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "Panics during execution"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            panic!("simulated tool crash")
        }
        async fn call_stream(
            &self,
            _args: serde_json::Value,
            _tx: mpsc::Sender<ToolEvent>,
        ) -> ToolResult {
            panic!("simulated tool crash")
        }
        fn metadata(&self) -> ToolMetadata {
            // Read-only on purpose: this test is about panic isolation, not the
            // post-mutation audit gate, which would add another request.
            ToolMetadata {
                read_only: true,
                ..Default::default()
            }
        }
    }

    /// Sibling tool that succeeds normally; used to prove a panicking tool
    /// call does not abort the other calls in the same round.
    struct OkTool;

    #[async_trait]
    impl Tool for OkTool {
        fn name(&self) -> &str {
            "ok_tool"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "Always succeeds"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            ToolResult::text("ok-tool-output")
        }
        fn metadata(&self) -> ToolMetadata {
            ToolMetadata {
                read_only: true,
                ..Default::default()
            }
        }
    }

    /// Collect the text of a `ToolResult` (concatenating text blocks).
    fn tool_result_text(result: &ToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Round-2 request must carry the error `ToolResult` for `id`.
    fn request_tool_result<'a>(
        messages: &'a [Message],
        id: &str,
    ) -> Option<(&'a str, bool, String)> {
        messages
            .iter()
            .flat_map(|m| m.content.iter())
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } if tool_use_id == id => {
                    let text = content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text(t) => Some(t.as_str()),
                            _ => None,
                        })
                        .collect();
                    Some((tool_use_id.as_str(), *is_error, text))
                }
                _ => None,
            })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn act_phase_catches_tool_panic_and_returns_error_tool_result() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "p1".into(),
                    name: "panicking_tool".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "p1".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "p1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("recovered".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(PanickingTool));
        let mut agent = Agent::new(provider.clone(), Arc::new(tools), AgentConfig::default());

        let stream = agent.run("trigger the crash".into()).await.unwrap();
        let events = collect_events(stream);

        // The panic was isolated into an error `ToolResult` on the event stream.
        let result = events
            .iter()
            .find_map(|event| match event {
                AgentEvent::ToolResult { id, result } if id == "p1" => Some(result.clone()),
                _ => None,
            })
            .expect("act_phase must emit a ToolResult for the panicking tool");
        assert!(
            result.is_error,
            "a panicked tool must yield an error result, got: {result:?}"
        );
        let text = tool_result_text(&result);
        assert!(
            text.contains("simulated tool crash"),
            "the panic payload must be surfaced in the error result, got: {text}"
        );

        // The loop survived and finished normally.
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "run_loop must emit Done after an isolated panic, events: {events:?}"
        );
        // The post-call bookkeeping still ran.
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ToolCallTiming { id, .. } if id == "p1"
            )),
            "the panic path must still emit ToolCallTiming, events: {events:?}"
        );

        // Round 2 carried the error result back to the provider.
        let requests = provider.recorded_requests();
        assert!(
            requests.len() >= 2,
            "the loop must send a second round with the error result, got {}",
            requests.len()
        );
        let (tool_use_id, is_error, round_two_text) =
            request_tool_result(&requests[1].messages, "p1")
                .expect("round 2 must carry a ToolResult for p1");
        assert_eq!(tool_use_id, "p1");
        assert!(is_error, "round 2 must report p1 as an error");
        assert!(
            round_two_text.contains("simulated tool crash"),
            "round 2 must carry the panic message, got: {round_two_text}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn act_phase_parallel_tool_panic_does_not_abort_sibling_tool() {
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "p1".into(),
                    name: "panicking_tool".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "p1".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "p1".into() },
                ProviderEvent::ToolUseStart {
                    id: "p2".into(),
                    name: "ok_tool".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "p2".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "p2".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("both handled".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(PanickingTool));
        tools.register(Arc::new(OkTool));
        let mut agent = Agent::new(provider.clone(), Arc::new(tools), AgentConfig::default());

        let stream = agent.run("run two tools in parallel".into()).await.unwrap();
        let events = collect_events(stream);

        let p1 = events
            .iter()
            .find_map(|event| match event {
                AgentEvent::ToolResult { id, result } if id == "p1" => Some(result.clone()),
                _ => None,
            })
            .expect("a ToolResult must be emitted for p1");
        assert!(p1.is_error, "p1 (panicking_tool) must be an error result");
        assert!(
            tool_result_text(&p1).contains("simulated tool crash"),
            "p1 must carry the panic payload, got: {:?}",
            tool_result_text(&p1)
        );

        let p2 = events
            .iter()
            .find_map(|event| match event {
                AgentEvent::ToolResult { id, result } if id == "p2" => Some(result.clone()),
                _ => None,
            })
            .expect("the sibling ok_tool must still produce a ToolResult");
        assert!(!p2.is_error, "p2 (ok_tool) must not be an error result");
        assert!(
            tool_result_text(&p2).contains("ok-tool-output"),
            "p2 must keep its output, got: {:?}",
            tool_result_text(&p2)
        );

        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::Done { .. })),
            "run_loop must complete normally, events: {events:?}"
        );

        // Both results land in the same session tool message, in order p1, p2.
        let session = agent.session();
        let tool_message = session
            .messages()
            .iter()
            .rev()
            .find(|m| m.role == Role::Tool)
            .expect("a Tool message must be written to the session");
        let results: Vec<(String, bool, String)> = tool_message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => {
                    let text = content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text(t) => Some(t.as_str()),
                            _ => None,
                        })
                        .collect();
                    Some((tool_use_id.clone(), *is_error, text))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            results
                .iter()
                .map(|(id, _, _)| id.as_str())
                .collect::<Vec<_>>(),
            vec!["p1", "p2"],
            "tool results must be recorded in tool_use order"
        );
        assert!(results[0].1, "p1 must be recorded as an error");
        assert!(
            results[0].2.contains("simulated tool crash"),
            "p1 must keep the panic message, got: {}",
            results[0].2
        );
        assert!(!results[1].1, "p2 must be recorded as a success");
        assert!(
            results[1].2.contains("ok-tool-output"),
            "p2 must keep its output, got: {}",
            results[1].2
        );
    }

    // ---------------------------------------------------------------------
    // Persistent mode integration (Task 3)
    // ---------------------------------------------------------------------

    /// A provider turn that asks for one tool call and stops.
    fn tool_call_turn(id: &str, name: &str, input: serde_json::Value) -> Vec<ProviderEvent> {
        vec![
            ProviderEvent::ToolUseStart {
                id: id.into(),
                name: name.into(),
            },
            ProviderEvent::ToolUseDelta {
                id: id.into(),
                partial_json: input.to_string(),
            },
            ProviderEvent::ToolUseEnd { id: id.into() },
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]
    }

    /// A provider turn that answers with plain text and stops.
    fn text_turn(text: &str) -> Vec<ProviderEvent> {
        vec![
            ProviderEvent::TextDelta(text.into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]
    }

    /// Whether any message in `req` carries `needle` as text.
    fn request_contains_text(req: &crate::provider::ProviderRequest, needle: &str) -> bool {
        req.messages.iter().any(|m| {
            m.content.iter().any(|b| match b {
                ContentBlock::Text(t) => t.contains(needle),
                _ => false,
            })
        })
    }

    /// A tool that does nothing; registered under a chosen name so a test can
    /// control which schema the provider request advertises.
    struct NamedNoopTool {
        name: String,
    }

    #[async_trait]
    impl Tool for NamedNoopTool {
        fn name(&self) -> &str {
            &self.name
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "no-op test tool"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            ToolResult::text("noop")
        }
        fn metadata(&self) -> ToolMetadata {
            ToolMetadata {
                read_only: true,
                ..Default::default()
            }
        }
    }

    /// Tool that advances the shared manual clock by a fixed delta, so a turn
    /// can cross the rolling refresh interval deterministically.
    struct AdvanceClockTool {
        clock: Arc<crate::persistent_mode::ManualPersistentClock>,
        seconds: i64,
    }

    #[async_trait]
    impl Tool for AdvanceClockTool {
        fn name(&self) -> &str {
            "advance_clock"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "advances the manual clock"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            self.clock.advance(self.seconds);
            ToolResult::text("advanced")
        }
        fn metadata(&self) -> ToolMetadata {
            ToolMetadata {
                read_only: true,
                ..Default::default()
            }
        }
    }

    /// Tool that turns persistent mode off, so the next think emits Retire.
    struct DisablePersistentTool {
        controller: crate::PersistentModeController,
    }

    #[async_trait]
    impl Tool for DisablePersistentTool {
        fn name(&self) -> &str {
            "disable_persistent"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "disables persistent mode"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            self.controller.set_enabled(false);
            ToolResult::text("disabled")
        }
        fn metadata(&self) -> ToolMetadata {
            ToolMetadata {
                read_only: true,
                ..Default::default()
            }
        }
    }

    /// Tool that flips the process-level persistent gate off mid-run.
    struct FlipGateTool {
        flag: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait]
    impl Tool for FlipGateTool {
        fn name(&self) -> &str {
            "flip_gate"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "flips the persistent mode gate off"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            self.flag.store(false, std::sync::atomic::Ordering::SeqCst);
            ToolResult::text("flipped")
        }
        fn metadata(&self) -> ToolMetadata {
            ToolMetadata {
                read_only: true,
                ..Default::default()
            }
        }
    }

    /// Tool whose stream emits the sleep lifecycle events, so `act_phase`'s
    /// forwarding can be asserted without depending on `yi-agent-tools`.
    struct SleepEventTool;

    #[async_trait]
    impl Tool for SleepEventTool {
        fn name(&self) -> &str {
            crate::SLEEP_TOOL_NAME
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn description(&self) -> &str {
            "emits sleep tool events"
        }
        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            ToolResult::text("slept")
        }
        async fn call_stream(
            &self,
            _args: serde_json::Value,
            tx: tokio::sync::mpsc::Sender<ToolEvent>,
        ) -> ToolResult {
            let _ = tx
                .send(ToolEvent::SleepStarted {
                    seconds: 30,
                    reason: Some("waiting for build".into()),
                })
                .await;
            let _ = tx
                .send(ToolEvent::SleepEnded {
                    elapsed_seconds: 5,
                    reason: Some("waiting for build".into()),
                    woken_by_user: true,
                })
                .await;
            ToolResult::text("slept")
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn persistent_mode_exempts_max_turns() {
        let script = || {
            vec![
                tool_call_turn("t1", "upper", serde_json::json!({"text": "a"})),
                tool_call_turn("t2", "upper", serde_json::json!({"text": "b"})),
                tool_call_turn("t3", "upper", serde_json::json!({"text": "c"})),
                text_turn("done"),
            ]
        };
        let tools = || {
            let mut r = ToolRegistry::new();
            r.register(Arc::new(UpperEchoTool));
            Arc::new(r)
        };

        // Enabled: the turn cap is exempt, three tool rounds + final answer all run.
        let controller =
            crate::PersistentModeController::new(crate::PersistentBudgetConfig::default());
        controller.set_enabled(true);
        let provider = Arc::new(ScriptedProvider::new(script()));
        let config = AgentConfig {
            max_turns: Some(2),
            persistent_mode: Some(controller),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), tools(), config);
        let events = collect_events_async(agent.run("go".into()).await.unwrap()).await;
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Done {
                    reason: DoneReason::EndTurn
                })
            ),
            "persistent mode must exempt max_turns, got: {events:?}"
        );
        assert_eq!(provider.calls(), 4, "all four provider turns must run");

        // Disabled: the same script stops at max_turns = 2.
        let provider = Arc::new(ScriptedProvider::new(script()));
        let config = AgentConfig {
            max_turns: Some(2),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), tools(), config);
        let events = collect_events_async(agent.run("go".into()).await.unwrap()).await;
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Done {
                    reason: DoneReason::MaxTurns
                })
            ),
            "without persistent mode the cap still applies, got: {events:?}"
        );
        assert_eq!(provider.calls(), 2, "the cap must stop after two turns");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sleep_tool_schema_only_exposed_when_persistent_enabled() {
        let make_tools = || {
            let mut r = ToolRegistry::new();
            r.register(Arc::new(NamedNoopTool {
                name: crate::SLEEP_TOOL_NAME.to_string(),
            }));
            r.register(Arc::new(UpperEchoTool));
            Arc::new(r)
        };

        // Disabled controller: the sleep schema is filtered out.
        let controller =
            crate::PersistentModeController::new(crate::PersistentBudgetConfig::default());
        let provider = Arc::new(ScriptedProvider::new(vec![text_turn("ok")]));
        let config = AgentConfig {
            persistent_mode: Some(controller.clone()),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), make_tools(), config);
        let _ = collect_events_async(agent.run("go".into()).await.unwrap()).await;
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].tools.iter().all(|t| t.name != "sleep"),
            "sleep must be hidden while disabled"
        );
        assert!(requests[0].tools.iter().any(|t| t.name == "upper"));

        // Enabled controller: the sleep schema appears.
        controller.set_enabled(true);
        let provider = Arc::new(ScriptedProvider::new(vec![text_turn("ok")]));
        let config = AgentConfig {
            persistent_mode: Some(controller),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), make_tools(), config);
        let _ = collect_events_async(agent.run("go".into()).await.unwrap()).await;
        let requests = provider.recorded_requests();
        assert!(
            requests[0].tools.iter().any(|t| t.name == "sleep"),
            "sleep must be exposed while persistent mode is enabled"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn persistent_mode_injects_full_and_retire_messages_without_touching_system_prompt() {
        let clock = Arc::new(crate::persistent_mode::ManualPersistentClock::new(
            1_700_000_000,
        ));
        let controller = crate::PersistentModeController::new_with_clock(
            crate::PersistentBudgetConfig {
                budget_seconds: 86_400,
                refresh_interval_seconds: 3_600,
            },
            Arc::clone(&clock) as Arc<dyn crate::PersistentClock>,
        );
        controller.set_enabled(true);

        // turn 1: full injection; call advance_clock to cross the refresh
        // interval. turn 2: renewed deadline; call disable_persistent.
        // turn 3: retire; final answer.
        let provider = Arc::new(ScriptedProvider::new(vec![
            tool_call_turn("t1", "advance_clock", serde_json::json!({})),
            tool_call_turn("t2", "disable_persistent", serde_json::json!({})),
            text_turn("done"),
        ]));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(AdvanceClockTool {
            clock: Arc::clone(&clock),
            seconds: 7_200,
        }));
        tools.register(Arc::new(DisablePersistentTool {
            controller: controller.clone(),
        }));
        let config = AgentConfig {
            system_prompt: Some("static system prompt".into()),
            persistent_mode: Some(controller),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(tools), config);
        let _ = collect_events_async(agent.run("go".into()).await.unwrap()).await;

        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 3, "three provider turns expected");
        for (i, req) in requests.iter().enumerate() {
            assert_eq!(
                req.system.as_deref(),
                Some("static system prompt"),
                "request {i} must keep the system prompt untouched"
            );
        }
        assert!(
            request_contains_text(&requests[0], "<persistent_mode>"),
            "first request must carry the full instructions: {:?}",
            requests[0].messages
        );
        assert!(
            request_contains_text(&requests[1], "<persistent_mode_update>The task deadline is"),
            "renewal request must carry the deadline update: {:?}",
            requests[1].messages
        );
        assert!(
            request_contains_text(&requests[2], "Persistent mode has been disabled"),
            "retire must be injected after disabling: {:?}",
            requests[2].messages
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn persistent_mode_gate_shutdown_auto_retires() {
        let gate_flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let gate_flag_clone = Arc::clone(&gate_flag);
        let gate: Arc<dyn Fn() -> bool + Send + Sync> =
            Arc::new(move || gate_flag_clone.load(std::sync::atomic::Ordering::SeqCst));
        let controller =
            crate::PersistentModeController::new(crate::PersistentBudgetConfig::default());
        controller.set_enabled(true);

        let provider = Arc::new(ScriptedProvider::new(vec![
            tool_call_turn("t1", "flip_gate", serde_json::json!({})),
            text_turn("done"),
        ]));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(FlipGateTool {
            flag: Arc::clone(&gate_flag),
        }));
        let config = AgentConfig {
            persistent_mode: Some(controller.clone()),
            persistent_mode_gate: Some(gate),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(tools), config);
        let events = collect_events_async(agent.run("go".into()).await.unwrap()).await;

        assert!(
            !controller.is_enabled(),
            "the gate dropping must auto-disable the controller"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::PersistentModeChanged { enabled: false })),
            "PersistentModeChanged(false) must be emitted: {events:?}"
        );
        let requests = provider.recorded_requests();
        assert!(
            requests
                .last()
                .is_some_and(|req| request_contains_text(req, "Persistent mode has been disabled")),
            "Retire must be injected after the gate drops"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sleep_tool_events_are_forwarded_as_agent_events() {
        let controller =
            crate::PersistentModeController::new(crate::PersistentBudgetConfig::default());
        controller.set_enabled(true);
        let provider = Arc::new(ScriptedProvider::new(vec![
            tool_call_turn("t1", crate::SLEEP_TOOL_NAME, serde_json::json!({})),
            text_turn("done"),
        ]));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(SleepEventTool));
        let config = AgentConfig {
            persistent_mode: Some(controller),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(tools), config);
        let events = collect_events_async(agent.run("go".into()).await.unwrap()).await;

        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::SleepStarted {
                    call_id,
                    seconds: 30,
                    reason: Some(r),
                } if call_id == "t1" && r == "waiting for build"
            )),
            "SleepStarted must be forwarded: {events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::SleepEnded {
                    call_id,
                    elapsed_seconds: 5,
                    reason: Some(r),
                    woken_by_user: true,
                } if call_id == "t1" && r == "waiting for build"
            )),
            "SleepEnded must be forwarded: {events:?}"
        );
    }

    // ------------------------------------------------------------------
    // Task 4: worker_recovering backoff, stream guard abort and the
    // ephemeral corrective retry.
    // ------------------------------------------------------------------

    /// Stream returned by [`AbortTrackingProvider`] that deregisters its
    /// correlation id on `Drop`, exactly like the real providers'
    /// `InflightGuardStream` (`yi-agent-llm/src/server_abort.rs`). This is what
    /// makes the drop-before-abort ordering observable: if the production code
    /// drops the reader first, `abort_request` sees an id that is no longer
    /// registered and a real `dispatch_abort` would skip `POST /abort_requests`.
    struct InflightDeregisteringStream {
        inner: BoxStream<'static, ProviderEvent>,
        request_id: String,
        in_flight: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    }

    impl futures::Stream for InflightDeregisteringStream {
        type Item = ProviderEvent;

        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<ProviderEvent>> {
            self.inner.as_mut().poll_next(cx)
        }
    }

    impl Drop for InflightDeregisteringStream {
        fn drop(&mut self) {
            self.in_flight.lock().unwrap().remove(&self.request_id);
        }
    }

    /// Scripted streams plus `abort_request` tracking: proves a guard trip
    /// reaches `Provider::abort_request` with the attempt's correlation id
    /// *while that id is still registered in flight*, and lets a test inspect
    /// what each attempt actually sent.
    struct AbortTrackingProvider {
        /// Remaining scripts, popped front-to-back.
        steps: std::sync::Mutex<std::collections::VecDeque<Vec<ProviderEvent>>>,
        requests: std::sync::Mutex<Vec<ProviderRequest>>,
        aborted: std::sync::Mutex<Vec<String>>,
        /// Emulates `InflightTracker`: ids registered by `call_stream`, removed
        /// when the returned stream is dropped.
        in_flight: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
        /// For each abort call, whether the id was still registered at call
        /// time (`Some(id)`), mirroring `dispatch_abort`'s
        /// `inflight.get(request_id)` lookup.
        abort_in_flight: std::sync::Mutex<Vec<Option<String>>>,
    }

    impl AbortTrackingProvider {
        fn new(steps: Vec<Vec<ProviderEvent>>) -> Self {
            Self {
                steps: std::sync::Mutex::new(steps.into_iter().collect()),
                requests: std::sync::Mutex::new(Vec::new()),
                aborted: std::sync::Mutex::new(Vec::new()),
                in_flight: std::sync::Arc::new(std::sync::Mutex::new(
                    std::collections::HashSet::new(),
                )),
                abort_in_flight: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn recorded_requests(&self) -> Vec<ProviderRequest> {
            self.requests.lock().unwrap().clone()
        }

        fn aborted_ids(&self) -> Vec<String> {
            self.aborted.lock().unwrap().clone()
        }

        /// The wire id `dispatch_abort` would have found for each abort call, or
        /// `None` when the id had already been deregistered by the stream drop.
        fn abort_lookups(&self) -> Vec<Option<String>> {
            self.abort_in_flight.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Provider for AbortTrackingProvider {
        async fn call_stream(
            &self,
            req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            self.requests.lock().unwrap().push(req.clone());
            let next = self.steps.lock().unwrap().pop_front().unwrap_or_else(|| {
                vec![
                    ProviderEvent::TextDelta("fallback".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ]
            });
            let request_id = req.request_id.unwrap_or_default();
            self.in_flight.lock().unwrap().insert(request_id.clone());
            let inner = futures::stream::iter(next).boxed();
            Ok(InflightDeregisteringStream {
                inner,
                request_id,
                in_flight: std::sync::Arc::clone(&self.in_flight),
            }
            .boxed())
        }

        async fn abort_request(&self, request_id: &str) -> bool {
            self.aborted.lock().unwrap().push(request_id.to_string());
            let lookup = self.in_flight.lock().unwrap().get(request_id).cloned();
            self.abort_in_flight.lock().unwrap().push(lookup);
            true
        }
    }

    /// Independent `worker_recovering` backoff schedule: deterministic jitter
    /// boundaries, `Retry-After` honoured as a floor, and every delay clamped
    /// to the configured 60s cap.
    #[test]
    fn worker_recovering_delay_respects_jitter_retry_after_and_60s_cap() {
        use std::time::Duration;

        let schedule = [5u64, 10, 15, 20, 30, 30];
        let delay = super::worker_recovering_delay;

        // Attempt 1 uses the first schedule entry, scaled by jitter.
        assert_eq!(
            delay(1, &schedule, 60, None, 1.0),
            Duration::from_secs(5),
            "jitter 1.0 keeps the base delay"
        );
        assert_eq!(
            delay(1, &schedule, 60, None, 0.8),
            Duration::from_millis(4_000),
            "lower jitter bound shrinks the delay"
        );
        assert_eq!(
            delay(1, &schedule, 60, None, 1.2),
            Duration::from_millis(6_000),
            "upper jitter bound grows the delay"
        );

        // The last schedule entry repeats once attempts outrun the schedule.
        assert_eq!(
            delay(6, &schedule, 60, None, 1.0),
            Duration::from_secs(30),
            "attempt 6 uses the last schedule entry"
        );
        assert_eq!(
            delay(9, &schedule, 60, None, 1.0),
            Duration::from_secs(30),
            "attempts past the schedule clamp to its last entry"
        );
        assert_eq!(
            delay(1, &[], 60, None, 1.0),
            Duration::from_secs(30),
            "an empty schedule falls back to 30s"
        );

        // Retry-After is a floor, and is itself clamped to the cap.
        assert_eq!(
            delay(1, &schedule, 60, Some(12), 1.0),
            Duration::from_secs(12),
            "a longer Retry-After wins over the jittered base"
        );
        assert_eq!(
            delay(6, &schedule, 60, Some(5), 1.0),
            Duration::from_secs(30),
            "a shorter Retry-After does not shrink the base delay"
        );
        assert_eq!(
            delay(1, &schedule, 60, Some(300), 1.0),
            Duration::from_secs(60),
            "Retry-After is clamped to the 60s cap"
        );
        assert_eq!(
            delay(1, &[90], 30, None, 1.2),
            Duration::from_secs(30),
            "the jittered base is clamped to the configured cap"
        );

        // The AgentConfig defaults documented by the plan.
        let defaults = AgentConfig::default();
        assert_eq!(defaults.worker_recovering_retries, 10);
        assert_eq!(
            defaults.worker_recovering_backoff_secs,
            vec![5, 10, 15, 20, 30, 30, 30, 30, 35, 35]
        );
        assert_eq!(defaults.worker_recovering_max_delay_secs, 60);
        assert_eq!(defaults.worker_recovering_max_total_wait_secs, 240);
        assert!(!defaults.stream_resilience.enabled);
        assert!(defaults.stream_resilience_gate.is_none());
    }

    #[test]
    fn worker_recovering_next_delay_enforces_240s_total_wait_budget() {
        use std::time::Duration;

        let defaults = AgentConfig::default();
        let schedule = &defaults.worker_recovering_backoff_secs;
        let max_retries = defaults.worker_recovering_retries;
        let max_delay = defaults.worker_recovering_max_delay_secs;
        let max_total = defaults.worker_recovering_max_total_wait_secs;

        // 1. Nominal schedule (jitter 1.0, no Retry-After) runs 10 attempts totalling 240s.
        let mut waited = Duration::ZERO;
        for attempt in 1..=max_retries {
            let d = super::worker_recovering_next_delay(
                attempt,
                max_retries,
                waited,
                schedule,
                max_delay,
                max_total,
                None,
                1.0,
            )
            .expect("within both count and 240s total budget");
            waited += d;
        }
        assert_eq!(waited, Duration::from_secs(240));
        assert_eq!(
            super::worker_recovering_next_delay(
                max_retries + 1,
                max_retries,
                waited,
                schedule,
                max_delay,
                max_total,
                None,
                1.0,
            ),
            None
        );

        // 2. Positive jitter (1.2) clamps the final wait so cumulative time never exceeds 240s.
        let mut waited = Duration::ZERO;
        let mut attempts = 0u16;
        for attempt in 1..=max_retries {
            if let Some(d) = super::worker_recovering_next_delay(
                attempt,
                max_retries,
                waited,
                schedule,
                max_delay,
                max_total,
                None,
                1.2,
            ) {
                waited += d;
                attempts += 1;
            } else {
                break;
            }
        }
        assert_eq!(waited, Duration::from_secs(240));
        assert!(
            attempts < max_retries,
            "positive jitter exhausts 240s before 10 attempts"
        );

        // 3. Repeated Retry-After: 60 stops after 4 waits (240s) even though max_retries is 10.
        let mut waited = Duration::ZERO;
        let mut delays = Vec::new();
        for attempt in 1..=max_retries {
            match super::worker_recovering_next_delay(
                attempt,
                max_retries,
                waited,
                schedule,
                max_delay,
                max_total,
                Some(60),
                1.0,
            ) {
                Some(d) => {
                    waited += d;
                    delays.push(d);
                }
                None => break,
            }
        }
        assert_eq!(delays, vec![Duration::from_secs(60); 4]);
        assert_eq!(waited, Duration::from_secs(240));

        // 4. max_total_wait_secs == 0 disables retries immediately.
        assert_eq!(
            super::worker_recovering_next_delay(
                1,
                max_retries,
                Duration::ZERO,
                schedule,
                max_delay,
                0,
                None,
                1.0,
            ),
            None
        );

        // 5. Zero-second test schedule stays bounded by max_retries without tripping total cap.
        for attempt in 1..=3u16 {
            assert_eq!(
                super::worker_recovering_next_delay(
                    attempt,
                    3,
                    Duration::ZERO,
                    &[0],
                    max_delay,
                    max_total,
                    None,
                    1.0,
                ),
                Some(Duration::ZERO)
            );
        }
        assert_eq!(
            super::worker_recovering_next_delay(
                4,
                3,
                Duration::ZERO,
                &[0],
                max_delay,
                max_total,
                None,
                1.0,
            ),
            None
        );
    }

    /// `worker_recovering` has its own retry budget: after 2 generic
    /// `ServerError` rejections (which consume 2 of the 3 shared retries) a
    /// run can still absorb 4 `WorkerRecovering` failures and succeed.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_recovering_uses_independent_budget_separate_from_stall_retries() {
        let worker_error = || ProviderError::WorkerRecovering {
            retry_after_secs: None,
            message: "503: worker_recovering".into(),
        };
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            Err(ProviderError::Server("500: boom".into())),
            Err(ProviderError::Server("502: boom".into())),
            Err(worker_error()),
            Err(worker_error()),
            Err(worker_error()),
            Err(worker_error()),
            Ok(vec![
                ProviderEvent::TextDelta("recovered".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]),
        ]));
        let calls = provider.clone();
        let config = AgentConfig {
            worker_recovering_backoff_secs: vec![0, 0, 0, 0, 0, 0],
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), config);

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(
            calls.calls(),
            7,
            "2 server errors + 4 worker_recovering errors + the success"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Done {
                    reason: DoneReason::EndTurn
                })
            ),
            "the run must recover and finish cleanly: {events:?}"
        );
        let retries: Vec<(u16, u16, RetryCause)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry {
                    attempt,
                    max,
                    cause,
                    ..
                } => Some((*attempt, *max, *cause)),
                _ => None,
            })
            .collect();
        assert_eq!(
            retries.iter().filter(|(_, max, _)| *max == 3).count(),
            2,
            "two generic server retries spent the shared budget: {retries:?}"
        );
        assert_eq!(
            retries
                .iter()
                .filter(|(_, max, cause)| *max == 10 && *cause == RetryCause::ServerError)
                .count(),
            4,
            "four worker_recovering retries used their own budget: {retries:?}"
        );
    }

    /// The `worker_recovering` dedicated branch must also fire when the error
    /// arrives *mid-stream* (`StreamEnd::Failed(WorkerRecovering)`), not only
    /// as a pre-stream rejection: the next attempt recovers through a fresh
    /// lease and the shared `stall_retries` budget is untouched.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_recovering_mid_stream_error_uses_dedicated_backoff_and_recovers() {
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            Ok(vec![
                ProviderEvent::TextDelta("partial".into()),
                ProviderEvent::StreamError(ProviderError::WorkerRecovering {
                    retry_after_secs: Some(0),
                    message: "503: worker_recovering".into(),
                }),
            ]),
            Ok(vec![
                ProviderEvent::TextDelta("recovered".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]),
        ]));
        let calls = provider.clone();
        let config = AgentConfig {
            worker_recovering_backoff_secs: vec![0, 0, 0, 0, 0, 0],
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), config);

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(calls.calls(), 2, "mid-stream 503 then the recovery");
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Done {
                    reason: DoneReason::EndTurn
                })
            ),
            "the run must recover and finish cleanly: {events:?}"
        );
        let retries: Vec<(u16, u16, RetryCause)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry {
                    attempt,
                    max,
                    cause,
                    ..
                } => Some((*attempt, *max, *cause)),
                _ => None,
            })
            .collect();
        assert_eq!(
            retries,
            vec![(1, 10, RetryCause::ServerError)],
            "exactly one dedicated worker_recovering retry, no shared-budget retry: {retries:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
            "a recovered mid-stream 503 must not surface a terminal error: {events:?}"
        );
        assert_eq!(
            agent.session().messages().last(),
            Some(&Message::assistant(vec![ContentBlock::Text(
                "recovered".into()
            )])),
            "only the recovered reply is committed, never the failed partial"
        );
    }

    /// Exhausting the dedicated `worker_recovering_retries` budget terminates
    /// with the provider error and never falls through to the shared
    /// `stall_retries` / `provider_error_retry_limit` budget.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_recovering_budget_exhaustion_is_terminal_and_does_not_consume_stall_retries() {
        let worker_error = || ProviderError::WorkerRecovering {
            retry_after_secs: None,
            message: "503: worker_recovering".into(),
        };
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            // Attempt 1: rejected before any stream.
            Err(worker_error()),
            // Attempt 2: mid-stream 503 — the budget is already spent, so this
            // one must be terminal.
            Ok(vec![ProviderEvent::StreamError(worker_error())]),
            // Never reached: a third call would mean the shared budget leaked.
            Ok(vec![
                ProviderEvent::TextDelta("should-not-run".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]),
        ]));
        let calls = provider.clone();
        let config = AgentConfig {
            worker_recovering_retries: 1,
            worker_recovering_backoff_secs: vec![0],
            stream_resilience: crate::stream_guard::StreamResilienceConfig {
                enabled: false,
                ..crate::stream_guard::StreamResilienceConfig::ces_demo_default()
            },
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), config);

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(
            calls.calls(),
            2,
            "one retry, then terminal — the shared stall/provider-error budget must not be spent"
        );
        let retries: Vec<(u16, u16)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry { attempt, max, .. } => Some((*attempt, *max)),
                _ => None,
            })
            .collect();
        assert_eq!(
            retries,
            vec![(1, 1)],
            "only the dedicated budget (max 1) may be announced: {retries:?}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Error(AgentError::Provider(
                    ProviderError::WorkerRecovering { .. }
                )))
            ),
            "an exhausted worker_recovering budget must terminate with the original error: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(
                e,
                AgentEvent::Done {
                    reason: DoneReason::EndTurn
                }
            )),
            "the run must not report a clean end: {events:?}"
        );
        assert!(
            !agent
                .session()
                .messages()
                .iter()
                .any(|m| matches!(m.role, Role::Assistant)),
            "a failed stream must not commit a partial assistant message"
        );
    }

    /// When `worker_recovering_max_total_wait_secs` is `0`, `think_phase`
    /// terminates immediately without emitting `ProviderRetry` or consuming
    /// the shared `stall_retries` budget.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_recovering_zero_total_wait_budget_terminates_immediately() {
        let worker_error = || ProviderError::WorkerRecovering {
            retry_after_secs: Some(5),
            message: "503: worker_recovering".into(),
        };
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            Err(worker_error()),
            Ok(vec![
                ProviderEvent::TextDelta("should-not-run".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]),
        ]));
        let calls = provider.clone();
        let config = AgentConfig {
            worker_recovering_retries: 10,
            worker_recovering_backoff_secs: vec![0],
            worker_recovering_max_total_wait_secs: 0,
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), config);

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(calls.calls(), 1, "no retry when total wait budget is 0s");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ProviderRetry { .. })),
            "must not announce ProviderRetry when total wait budget is 0s: {events:?}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Error(AgentError::Provider(
                    ProviderError::WorkerRecovering { .. }
                )))
            ),
            "must terminate with the original WorkerRecovering error: {events:?}"
        );
    }

    /// Once cumulative `worker_recovering` sleep reaches
    /// `worker_recovering_max_total_wait_secs`, further `WorkerRecovering`
    /// failures (whether pre-stream or mid-stream) terminate immediately even
    /// when `worker_recovering_retries` still has remaining count.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_recovering_total_wait_cap_stops_retries_before_count_limit() {
        let worker_error = || ProviderError::WorkerRecovering {
            retry_after_secs: Some(5),
            message: "503: worker_recovering".into(),
        };
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            // Attempt 1: pre-stream 503 — clamped to max_total_wait_secs (1s).
            Err(worker_error()),
            // Attempt 2: mid-stream 503 — cumulative wait is now 1s == cap,
            // so this must terminate immediately.
            Ok(vec![ProviderEvent::StreamError(worker_error())]),
            // Never reached.
            Ok(vec![
                ProviderEvent::TextDelta("should-not-run".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]),
        ]));
        let calls = provider.clone();
        let config = AgentConfig {
            worker_recovering_retries: 10,
            worker_recovering_backoff_secs: vec![5, 10, 15],
            worker_recovering_max_delay_secs: 60,
            worker_recovering_max_total_wait_secs: 1,
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), config);

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(
            calls.calls(),
            2,
            "1 clamped retry then terminal once total wait budget is exhausted"
        );
        let retries: Vec<(u16, u16)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry { attempt, max, .. } => Some((*attempt, *max)),
                _ => None,
            })
            .collect();
        assert_eq!(
            retries,
            vec![(1, 10)],
            "only one retry before 1s total wait budget runs out: {retries:?}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Error(AgentError::Provider(
                    ProviderError::WorkerRecovering { .. }
                )))
            ),
            "must terminate with WorkerRecovering once total wait cap is hit: {events:?}"
        );
    }

    /// A guard trip calls `abort_request` for the tripped attempt and the
    /// corrective retry carries an ephemeral nudge that never reaches the
    /// session or any emitted event.
    #[tokio::test(start_paused = true)]
    async fn stream_guard_trip_invokes_provider_abort_request_and_recovers_with_ephemeral_nudge() {
        // 4 events with a cap of 3 trips the guard on the 4th event.
        let provider = Arc::new(AbortTrackingProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("a".into()),
                ProviderEvent::TextDelta("b".into()),
                ProviderEvent::TextDelta("c".into()),
                ProviderEvent::TextDelta("d".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            vec![
                ProviderEvent::TextDelta("fresh".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
        ]));
        let config = AgentConfig {
            stream_resilience: crate::stream_guard::StreamResilienceConfig {
                max_events_per_turn: 3,
                ..crate::stream_guard::StreamResilienceConfig::ces_demo_default()
            },
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 2, "one tripped attempt + one recovery");
        let aborted = provider.aborted_ids();
        assert_eq!(
            aborted,
            vec![
                requests[0]
                    .request_id
                    .clone()
                    .expect("attempt carries a correlation id")
            ],
            "abort_request must be called with the tripped attempt's id"
        );
        assert_eq!(
            provider.abort_lookups(),
            vec![Some(
                requests[0]
                    .request_id
                    .clone()
                    .expect("attempt carries a correlation id")
            )],
            "the abort must be dispatched while the id is still registered in flight \
             (drop(stream) must come after abort_request, mirroring InflightGuardStream)"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ProviderRetry {
                    attempt: 1,
                    max: 2,
                    cause: RetryCause::ServerError,
                    ..
                }
            )),
            "the corrective retry must be announced: {events:?}"
        );
        assert!(
            !format!("{:?}", requests[0].messages).contains(super::CORRECTIVE_NUDGE_TEXT),
            "the first request must not carry a nudge"
        );
        assert_eq!(
            requests[1].messages.last(),
            Some(&Message::user(super::CORRECTIVE_NUDGE_TEXT)),
            "the recovery request must end with the ephemeral nudge"
        );

        let session = agent.session();
        let rendered_session = format!("{:?}", session.messages());
        assert!(
            !rendered_session.contains(super::CORRECTIVE_NUDGE_TEXT),
            "the ephemeral nudge must never enter the session: {rendered_session}"
        );
        assert!(
            !format!("{events:?}").contains(super::CORRECTIVE_NUDGE_TEXT),
            "the ephemeral nudge must never be emitted as an event: {events:?}"
        );
        assert_eq!(
            session.messages().last(),
            Some(&Message::assistant(vec![ContentBlock::Text(
                "fresh".into()
            )])),
            "only the recovered reply is committed"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    fn invalid_tool_output_stream(text_deltas: usize) -> Vec<ProviderEvent> {
        let mut events: Vec<ProviderEvent> = (0..text_deltas)
            .map(|i| ProviderEvent::TextDelta(format!("chunk{i}")))
            .collect();
        events.push(ProviderEvent::StreamError(
            ProviderError::InvalidModelToolOutput("bad tool call".into()),
        ));
        events
    }

    fn clean_end_turn(text: &str) -> Vec<ProviderEvent> {
        vec![
            ProviderEvent::TextDelta(text.into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]
    }

    /// A `view_image` screenshot followed by a successful `edit` is stale. In
    /// CES Demo mode the request copy replaces it with the explicit
    /// stale-screenshot placeholder while the session keeps the original image;
    /// with no gate attached the request is unchanged.
    #[tokio::test]
    async fn ces_demo_gate_evicts_stale_tool_screenshot_only_when_enabled() {
        fn tool_result(id: &str, content: Vec<ContentBlock>, is_error: bool) -> Message {
            Message {
                role: Role::Tool,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id.into(),
                    content,
                    is_error,
                }],
            }
        }
        fn has_tool_image(messages: &[Message]) -> bool {
            messages.iter().any(|message| {
                message.content.iter().any(|block| {
                    matches!(
                        block,
                        ContentBlock::ToolResult { content, .. }
                            if content
                                .iter()
                                .any(|inner| matches!(inner, ContentBlock::Image { .. }))
                    )
                })
            })
        }
        fn has_stale_placeholder(messages: &[Message]) -> bool {
            messages.iter().any(|message| {
                message.content.iter().any(|block| {
                    matches!(
                        block,
                        ContentBlock::ToolResult { content, .. }
                            if content.iter().any(|inner| matches!(
                                inner,
                                ContentBlock::Text(text) if text.contains("Stale screenshot omitted")
                            ))
                    )
                })
            })
        }
        fn stale_history() -> Vec<Message> {
            vec![
                Message::user("fix the lighting"),
                Message::assistant(vec![ContentBlock::ToolUse {
                    id: "view-1".into(),
                    name: "view_image".into(),
                    input: serde_json::json!({ "path": "shot.png" }),
                }]),
                tool_result(
                    "view-1",
                    vec![
                        ContentBlock::Text("viewed shot.png".into()),
                        inline_image("shot.png", 8),
                    ],
                    false,
                ),
                Message::assistant(vec![ContentBlock::ToolUse {
                    id: "edit-1".into(),
                    name: "edit".into(),
                    input: serde_json::json!({ "path": "app.rs" }),
                }]),
                tool_result(
                    "edit-1",
                    vec![ContentBlock::Text("edited app.rs".into())],
                    false,
                ),
            ]
        }

        // Gate off (no gate attached): the screenshot is still sent.
        let provider = Arc::new(ScriptedProvider::new(vec![clean_end_turn(
            "Done. All checks passed.",
        )]));
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            fast_stall_config(),
        )
        .with_session(Session::from_messages(stale_history()));
        let _ = collect_events_async(agent.run("continue".into()).await.unwrap()).await;
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 1);
        assert!(
            has_tool_image(&requests[0].messages),
            "with the gate off the stale screenshot must stay in the request"
        );
        assert!(!has_stale_placeholder(&requests[0].messages));

        // Gate on: the request copy gets the placeholder, the session keeps the
        // original image.
        let provider = Arc::new(ScriptedProvider::new(vec![clean_end_turn(
            "Done. All checks passed.",
        )]));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config)
            .with_session(Session::from_messages(stale_history()));
        let _ = collect_events_async(agent.run("continue".into()).await.unwrap()).await;
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 1);
        assert!(
            !has_tool_image(&requests[0].messages),
            "the stale screenshot must be evicted from the request copy"
        );
        assert!(
            has_stale_placeholder(&requests[0].messages),
            "the stale screenshot must be replaced by the explicit placeholder"
        );
        assert!(
            has_tool_image(agent.session().messages()),
            "the persisted session history must keep the original image"
        );
    }

    /// CES Demo gate appends a tail-anchored ephemeral language reminder to the
    /// cloned request copy on every hop (first-hop `Role::User` and post-tool
    /// `Role::Tool`), picking the language from the most recent user message;
    /// with the gate off nothing is injected and the session history never
    /// carries the reminder.
    #[tokio::test]
    async fn ces_demo_gate_injects_reply_language_reminder_only_when_enabled() {
        fn last_message_text(messages: &[Message]) -> String {
            let Some(last) = messages.last() else {
                return String::new();
            };
            match last.role {
                Role::User => last
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                Role::Tool => last
                    .content
                    .iter()
                    .rev()
                    .find_map(|b| match b {
                        ContentBlock::ToolResult { content, .. } => Some(
                            content
                                .iter()
                                .filter_map(|inner| match inner {
                                    ContentBlock::Text(t) => Some(t.as_str()),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .join("\n"),
                        ),
                        _ => None,
                    })
                    .unwrap_or_default(),
                _ => String::new(),
            }
        }

        let en_directive = crate::reply_language::format_language_directive(
            crate::reply_language::ReplyLanguage::English,
        );

        // 1. Gate off: no reminder injected.
        let provider = Arc::new(ScriptedProvider::new(vec![clean_end_turn(
            "Summary ready.",
        )]));
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            fast_stall_config(),
        );
        let _ = collect_events_async(
            agent
                .run("Summarize this Chinese PDF report.".into())
                .await
                .unwrap(),
        )
        .await;
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 1);
        assert!(!last_message_text(&requests[0].messages).contains("[Language rule:"));

        // 2. Gate on, direct Role::User turn: injected at tail of user request copy, session untouched.
        let provider = Arc::new(ScriptedProvider::new(vec![clean_end_turn(
            "Summary ready.",
        )]));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);
        let _ = collect_events_async(
            agent
                .run("Summarize this Chinese PDF report.".into())
                .await
                .unwrap(),
        )
        .await;
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 1);
        assert!(last_message_text(&requests[0].messages).contains(en_directive));
        assert!(
            !agent
                .session()
                .messages()
                .iter()
                .any(|m| m.content.iter().any(|b| match b {
                    ContentBlock::Text(t) => t.contains("[Language rule:"),
                    _ => false,
                })),
            "persisted session history must not contain ephemeral language reminder"
        );

        // 3. Gate on, 2-step turn: tool returns large Chinese text, hop 2 must
        //    anchor the English reminder at the tail of Role::Tool, while
        //    leaving session history untouched.
        struct ChineseDocTool;
        #[async_trait]
        impl Tool for ChineseDocTool {
            fn name(&self) -> &str {
                "read_document"
            }
            fn schema(&self) -> serde_json::Value {
                serde_json::json!({ "type": "object", "properties": {} })
            }
            fn description(&self) -> &str {
                "returns Chinese text"
            }
            async fn call(&self, _args: serde_json::Value) -> ToolResult {
                ToolResult::text(
                    "这是一份很长的中文季度财务报告，包含大量中文正文内容。".repeat(20),
                )
            }
            fn metadata(&self) -> ToolMetadata {
                ToolMetadata {
                    read_only: true,
                    ..Default::default()
                }
            }
        }

        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(ChineseDocTool));
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "doc-1".into(),
                    name: "read_document".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "doc-1".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "doc-1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            clean_end_turn("English summary."),
        ]));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(registry), config);
        let _ = collect_events_async(
            agent
                .run("Summarize this attached document.".into())
                .await
                .unwrap(),
        )
        .await;
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].messages.last().map(|m| m.role),
            Some(Role::User)
        );
        assert!(last_message_text(&requests[0].messages).contains(en_directive));
        assert_eq!(
            requests[1].messages.last().map(|m| m.role),
            Some(Role::Tool)
        );
        assert!(last_message_text(&requests[1].messages).contains(en_directive));
        assert!(
            !agent.session().messages().iter().any(|m| {
                m.content.iter().any(|b| {
                    match b {
                    ContentBlock::Text(t) => t.contains("[Language rule:"),
                    ContentBlock::ToolResult { content, .. } => content.iter().any(|inner| {
                        matches!(inner, ContentBlock::Text(t) if t.contains("[Language rule:"))
                    }),
                    _ => false,
                }
                })
            }),
            "persisted session history must not contain ephemeral language reminder"
        );
    }

    /// A short follow-up turn (`ok`) inherits the reply language locked by the
    /// previous user turn: with the CES Demo gate on, both hops carry the
    /// English directive even though the tool returns a large Chinese document,
    /// and the persisted session history stays pristine.
    #[tokio::test]
    async fn ces_demo_gate_carries_over_reply_language_on_short_followup_turn() {
        fn last_message_text(messages: &[Message]) -> String {
            let Some(last) = messages.last() else {
                return String::new();
            };
            match last.role {
                Role::User => last
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                Role::Tool => last
                    .content
                    .iter()
                    .rev()
                    .find_map(|b| match b {
                        ContentBlock::ToolResult { content, .. } => Some(
                            content
                                .iter()
                                .filter_map(|inner| match inner {
                                    ContentBlock::Text(t) => Some(t.as_str()),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .join("\n"),
                        ),
                        _ => None,
                    })
                    .unwrap_or_default(),
                _ => String::new(),
            }
        }

        struct ChineseDocTool;
        #[async_trait]
        impl Tool for ChineseDocTool {
            fn name(&self) -> &str {
                "read_document"
            }
            fn schema(&self) -> serde_json::Value {
                serde_json::json!({ "type": "object", "properties": {} })
            }
            fn description(&self) -> &str {
                "returns Chinese text"
            }
            async fn call(&self, _args: serde_json::Value) -> ToolResult {
                ToolResult::text(
                    "这是一份很长的中文季度财务报告，包含大量中文正文内容。".repeat(20),
                )
            }
            fn metadata(&self) -> ToolMetadata {
                ToolMetadata {
                    read_only: true,
                    ..Default::default()
                }
            }
        }

        let en_directive = crate::reply_language::format_language_directive(
            crate::reply_language::ReplyLanguage::English,
        );

        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(ChineseDocTool));
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::ToolUseStart {
                    id: "doc-1".into(),
                    name: "read_document".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "doc-1".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id: "doc-1".into() },
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            clean_end_turn("Part 2 in English."),
        ]));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(registry), config).with_session(
            Session::from_messages(vec![
                Message::user("Summarize this report in English."),
                Message::assistant(vec![ContentBlock::Text("Part 1 ready.".into())]),
            ]),
        );
        let _ = collect_events_async(agent.run("ok".into()).await.unwrap()).await;
        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].messages.last().map(|m| m.role),
            Some(Role::User)
        );
        assert!(last_message_text(&requests[0].messages).contains(en_directive));
        assert_eq!(
            requests[1].messages.last().map(|m| m.role),
            Some(Role::Tool)
        );
        assert!(last_message_text(&requests[1].messages).contains(en_directive));
        assert!(
            !agent.session().messages().iter().any(|m| {
                m.content.iter().any(|b| {
                    match b {
                    ContentBlock::Text(t) => t.contains("[Language rule:"),
                    ContentBlock::ToolResult { content, .. } => content.iter().any(|inner| {
                        matches!(inner, ContentBlock::Text(t) if t.contains("[Language rule:"))
                    }),
                    _ => false,
                }
                })
            }),
            "persisted session history must not contain ephemeral language reminder"
        );
    }

    /// CES Demo gate retries one dangling-promise EndTurn with an ephemeral
    /// suffix (uncommitted assistant reply + nudge) that never touches the
    /// session or events; the budget caps retries at one per turn, and with the
    /// gate off the EndTurn finishes immediately.
    #[tokio::test]
    async fn ces_demo_gate_retries_dangling_promise_once_with_ephemeral_nudge() {
        const DANGLING: &str = "The screenshot shows it is too dark. Let me fix the lighting.";
        const CLEAN_FINAL: &str = "Done. All checks passed.";
        const NUDGE: &str = crate::dangling_promise::DANGLING_PROMISE_NUDGE_TEXT;

        // Gate on: dangling EndTurn on attempt 1, clean final on attempt 2.
        let provider = Arc::new(ScriptedProvider::new(vec![
            clean_end_turn(DANGLING),
            clean_end_turn(CLEAN_FINAL),
        ]));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        let requests = provider.recorded_requests();
        assert_eq!(
            requests.len(),
            2,
            "one dangling EndTurn + one retried attempt"
        );
        assert_eq!(
            requests[1].messages.last(),
            Some(&Message::user(NUDGE)),
            "the retry request must end with the ephemeral dangling-promise nudge"
        );
        let last_two = &requests[1].messages[requests[1].messages.len() - 2..];
        assert_eq!(
            last_two[0],
            Message::assistant(vec![ContentBlock::Text(DANGLING.into())]),
            "the retry must carry the uncommitted dangling reply ahead of the nudge"
        );
        assert!(
            !format!("{:?}", requests[0].messages).contains(NUDGE),
            "the first attempt must not carry the nudge"
        );
        let session = agent.session();
        let rendered_session = format!("{:?}", session.messages());
        assert!(
            !rendered_session.contains(NUDGE),
            "the ephemeral nudge must never enter the session"
        );
        assert!(
            !rendered_session.contains(DANGLING),
            "the dangling response must not be committed: {rendered_session}"
        );
        assert!(
            !format!("{events:?}").contains(NUDGE),
            "the ephemeral nudge must never be emitted as an event: {events:?}"
        );
        assert_eq!(
            session.messages().last(),
            Some(&Message::assistant(vec![ContentBlock::Text(
                CLEAN_FINAL.into()
            )])),
            "only the retried final reply is committed"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));

        // Boundedness: a second dangling EndTurn is committed, not retried a
        // second time (2 requests total, Done(EndTurn)).
        let second = "Now I'll rebuild and verify the app.";
        let provider = Arc::new(ScriptedProvider::new(vec![
            clean_end_turn(DANGLING),
            clean_end_turn(second),
            clean_end_turn(CLEAN_FINAL),
        ]));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;
        assert_eq!(
            provider.recorded_requests().len(),
            2,
            "the dangling-promise retry budget is max 1 per turn"
        );
        assert_eq!(
            agent.session().messages().last(),
            Some(&Message::assistant(vec![ContentBlock::Text(second.into())])),
            "the second dangling EndTurn commits normally"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));

        // Gate off: the dangling-looking EndTurn finishes immediately.
        let provider = Arc::new(ScriptedProvider::new(vec![
            clean_end_turn(DANGLING),
            clean_end_turn(CLEAN_FINAL),
        ]));
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            fast_stall_config(),
        );
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;
        assert_eq!(
            provider.recorded_requests().len(),
            1,
            "with the gate off no retry is issued"
        );
        assert_eq!(
            agent.session().messages().last(),
            Some(&Message::assistant(vec![ContentBlock::Text(
                DANGLING.into()
            )])),
            "the dangling EndTurn commits immediately when the gate is off"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    /// `resilience` enabled with the documented defaults (guard on, 2000-event
    /// short-stream threshold, 2 corrective retries).
    fn resilient_config() -> AgentConfig {
        AgentConfig {
            stream_resilience: crate::stream_guard::StreamResilienceConfig::ces_demo_default(),
            ..fast_stall_config()
        }
    }

    /// A short invalid-tool-output stream retries plainly once; only a second
    /// failure switches to the ephemeral nudge.
    #[tokio::test(start_paused = true)]
    async fn invalid_model_tool_output_short_stream_retries_plain_once_then_uses_ephemeral_nudge() {
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            Ok(invalid_tool_output_stream(4)),
            Ok(invalid_tool_output_stream(4)),
            Ok(clean_end_turn("fresh")),
        ]));
        let calls = provider.clone();
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), resilient_config());

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        let requests = calls.recorded_requests();
        assert_eq!(
            requests.len(),
            3,
            "plain retry + corrective retry + success"
        );
        assert!(
            !format!("{:?}", requests[1].messages).contains(super::CORRECTIVE_NUDGE_TEXT),
            "the short-stream plain retry must not carry a nudge"
        );
        assert_eq!(
            requests[2].messages.last(),
            Some(&Message::user(super::CORRECTIVE_NUDGE_TEXT)),
            "the third request must carry the ephemeral nudge"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ProviderRetry {
                    attempt: 1,
                    max: 2,
                    cause: RetryCause::ServerError,
                    ..
                }
            )),
            "the corrective retry must be announced: {events:?}"
        );
        assert!(
            !format!("{:?}", agent.session().messages()).contains(super::CORRECTIVE_NUDGE_TEXT),
            "the nudge never enters the session"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    /// A long invalid-tool-output stream (>= threshold events) skips the plain
    /// retry and goes straight to the nudge, bounded by 2 corrective retries.
    #[tokio::test(start_paused = true)]
    async fn invalid_model_tool_output_long_stream_skips_plain_retry_and_uses_ephemeral_nudge() {
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            Ok(invalid_tool_output_stream(5)),
            Ok(invalid_tool_output_stream(5)),
            Ok(invalid_tool_output_stream(5)),
        ]));
        let calls = provider.clone();
        let config = AgentConfig {
            stream_resilience: crate::stream_guard::StreamResilienceConfig {
                short_stream_event_threshold: 5,
                ..crate::stream_guard::StreamResilienceConfig::ces_demo_default()
            },
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), config);

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        let requests = calls.recorded_requests();
        assert_eq!(
            requests.len(),
            3,
            "the initial attempt plus at most 2 corrective retries"
        );
        assert!(
            !format!("{:?}", requests[0].messages).contains(super::CORRECTIVE_NUDGE_TEXT),
            "the initial request carries no nudge"
        );
        for (index, request) in requests.iter().enumerate().skip(1) {
            assert_eq!(
                request.messages.last(),
                Some(&Message::user(super::CORRECTIVE_NUDGE_TEXT)),
                "request {index} must carry the ephemeral nudge"
            );
            assert_eq!(
                request
                    .messages
                    .iter()
                    .filter(|m| format!("{m:?}").contains(super::CORRECTIVE_NUDGE_TEXT))
                    .count(),
                1,
                "request {index} must carry exactly one nudge (never stacked)"
            );
        }
        let corrective_attempts: Vec<(u16, u16)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry {
                    attempt,
                    max,
                    cause,
                    ..
                } if *cause == RetryCause::ServerError && *max == 2 => Some((*attempt, *max)),
                _ => None,
            })
            .collect();
        assert_eq!(
            corrective_attempts,
            vec![(1, 2), (2, 2)],
            "the long stream must use both corrective retries without a plain retry"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Error(AgentError::Provider(
                    ProviderError::InvalidModelToolOutput(_)
                )))
            ),
            "an exhausted corrective budget must terminate with the original error: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(
                e,
                AgentEvent::Done {
                    reason: DoneReason::EndTurn
                }
            )),
            "the run must not report a clean end: {events:?}"
        );
        assert!(
            !agent
                .session()
                .messages()
                .iter()
                .any(|m| matches!(m.role, Role::Assistant)),
            "a failed stream must not commit a partial assistant message"
        );
    }

    /// With resilience disabled the guard never trips and no nudge is ever
    /// added: the legacy retry path is byte-for-byte unchanged.
    #[tokio::test(start_paused = true)]
    async fn stream_resilience_disabled_keeps_legacy_behavior_without_guard_or_nudge() {
        // Phase A: a stream that would trip a guard (6 events > cap 2) is a
        // normal, single-attempt success when resilience is off.
        let guard_provider = Arc::new(AbortTrackingProvider::new(vec![vec![
            ProviderEvent::TextDelta("a".into()),
            ProviderEvent::TextDelta("b".into()),
            ProviderEvent::TextDelta("c".into()),
            ProviderEvent::TextDelta("d".into()),
            ProviderEvent::TextDelta("e".into()),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]));
        let disabled = AgentConfig {
            stream_resilience: crate::stream_guard::StreamResilienceConfig {
                enabled: false,
                max_events_per_turn: 2,
                ..crate::stream_guard::StreamResilienceConfig::ces_demo_default()
            },
            ..fast_stall_config()
        };
        assert!(!disabled.effective_stream_resilience().enabled);
        let mut agent = Agent::new(
            guard_provider.clone(),
            Arc::new(ToolRegistry::new()),
            disabled.clone(),
        );
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;
        assert_eq!(
            guard_provider.recorded_requests().len(),
            1,
            "no guard trip means no retry"
        );
        assert!(
            guard_provider.aborted_ids().is_empty(),
            "no abort_request without a guard trip"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ProviderRetry { .. })),
            "no retry is announced: {events:?}"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));

        // Phase B: an invalid-tool-output failure retries through the legacy
        // shared budget with no nudge.
        let tool_provider = Arc::new(ScriptedResultProvider::new(vec![
            Ok(invalid_tool_output_stream(4)),
            Ok(invalid_tool_output_stream(4)),
            Ok(clean_end_turn("fresh")),
        ]));
        let calls = tool_provider.clone();
        let mut agent = Agent::new(tool_provider, Arc::new(ToolRegistry::new()), disabled);
        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;
        let requests = calls.recorded_requests();
        assert_eq!(requests.len(), 3, "legacy retries still resend");
        assert!(
            requests
                .iter()
                .all(|r| !format!("{:?}", r.messages).contains(super::CORRECTIVE_NUDGE_TEXT)),
            "the legacy path never adds a nudge"
        );
        assert!(
            !format!("{:?}", agent.session().messages()).contains(super::CORRECTIVE_NUDGE_TEXT),
            "the session never contains a nudge"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    /// A pure-reasoning guard trip switches the corrective nudge to the
    /// short-reasoning variant and steps `reasoning_effort` down to "low" for
    /// the retry only: the frozen first request keeps its configured effort and
    /// the ephemeral nudge never reaches the session.
    #[tokio::test(start_paused = true)]
    async fn reasoning_guard_trip_uses_short_reasoning_nudge_and_steps_down_effort() {
        fn reasoning_event(text: &str) -> ProviderEvent {
            ProviderEvent::ReasoningDelta {
                text: text.to_string(),
                kind: crate::provider::ReasoningKind::Content,
            }
        }

        // Distinct texts so the byte-level repetition detector cannot fire
        // before the reasoning-only event cap does.
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                reasoning_event("first pass over the scene graph"),
                reasoning_event("second pass over the lighting model"),
                reasoning_event("third pass over the camera rig"),
                reasoning_event("fourth pass over the render loop"),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ],
            clean_end_turn("fresh"),
        ]));
        let config = AgentConfig {
            gen_params: GenParams {
                reasoning_effort: Some("high".into()),
                ..Default::default()
            },
            stream_resilience: crate::stream_guard::StreamResilienceConfig {
                max_reasoning_events_per_turn: 3,
                ..crate::stream_guard::StreamResilienceConfig::ces_demo_default()
            },
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 2, "one tripped attempt + one recovery");
        assert_eq!(
            requests[0].params.reasoning_effort,
            Some("high".to_string()),
            "the frozen first request keeps its configured effort"
        );
        assert!(
            !format!("{:?}", requests[0].messages).contains(super::REASONING_RECOVERY_NUDGE_TEXT),
            "the first request must not carry a nudge"
        );
        assert_eq!(
            requests[1].params.reasoning_effort,
            Some("low".to_string()),
            "the reasoning recovery attempt steps reasoning_effort down to low"
        );
        assert_eq!(
            requests[1].messages.last(),
            Some(&Message::user(super::REASONING_RECOVERY_NUDGE_TEXT)),
            "the recovery request must end with the short-reasoning nudge"
        );
        assert!(
            !format!("{:?}", requests[1].messages).contains(super::CORRECTIVE_NUDGE_TEXT),
            "a pure-reasoning trip must not fall back to the generic corrective nudge"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ProviderRetry {
                    attempt: 1,
                    max: 2,
                    cause: RetryCause::ServerError,
                    ..
                }
            )),
            "the corrective retry must be announced: {events:?}"
        );
        assert!(
            !format!("{:?}", agent.session().messages())
                .contains(super::REASONING_RECOVERY_NUDGE_TEXT),
            "the ephemeral nudge must never enter the session"
        );
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                reason: DoneReason::EndTurn
            })
        ));
    }

    /// CES Demo soft budget: a turn that calls `view_image` burns one visual QA
    /// round (parallel calls inside one turn count once), and once three rounds
    /// are used the next attempt carries the ephemeral 3/4 reminder on the
    /// request copy only. With the gate off nothing is injected.
    #[tokio::test(start_paused = true)]
    async fn ces_demo_soft_budget_injects_ephemeral_reminder_without_polluting_session() {
        struct ViewImageStubTool;

        #[async_trait]
        impl Tool for ViewImageStubTool {
            fn name(&self) -> &str {
                "view_image"
            }
            fn schema(&self) -> serde_json::Value {
                serde_json::json!({"type": "object", "properties": {}})
            }
            fn description(&self) -> &str {
                "Stub screenshot inspector"
            }
            async fn call(&self, _args: serde_json::Value) -> ToolResult {
                ToolResult::text("viewed")
            }
            fn metadata(&self) -> ToolMetadata {
                // Read-only on purpose: a mutating tool would trigger the
                // post-mutation audit gate and add an unplanned request.
                ToolMetadata {
                    read_only: true,
                    ..Default::default()
                }
            }
        }

        fn view_image_stream(ids: &[&str]) -> Vec<ProviderEvent> {
            let mut events = Vec::new();
            for id in ids {
                events.push(ProviderEvent::ToolUseStart {
                    id: (*id).to_string(),
                    name: "view_image".into(),
                });
                events.push(ProviderEvent::ToolUseDelta {
                    id: (*id).to_string(),
                    partial_json: "{}".into(),
                });
                events.push(ProviderEvent::ToolUseEnd {
                    id: (*id).to_string(),
                });
            }
            events.push(ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            });
            events
        }

        let scripts = vec![
            view_image_stream(&["v1"]),
            view_image_stream(&["v2"]),
            // Two parallel view_image calls in one turn still count as 1 round.
            view_image_stream(&["v3a", "v3b"]),
            clean_end_turn("done"),
        ];

        // Gate on: the 4th attempt (after 3 visual QA rounds) carries 3/4.
        let provider = Arc::new(ScriptedProvider::new(scripts.clone()));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(ViewImageStubTool));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(tools), config);

        let _ = collect_events_async(agent.run("polish the scene".into()).await.unwrap()).await;

        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 4, "three view_image turns + final reply");
        for (index, request) in requests.iter().take(3).enumerate() {
            assert!(
                !format!("{:?}", request.messages).contains("[System budget notice]"),
                "request {index} precedes the visual QA warning: {request:?}"
            );
        }
        let fourth = format!("{:?}", requests[3].messages);
        assert!(
            fourth.contains("Visual verification budget: 3/4"),
            "the 4th attempt must carry the 3/4 visual QA reminder: {fourth}"
        );
        assert!(
            fourth.contains("1 round remaining"),
            "the 3/4 reminder must state the remaining round: {fourth}"
        );
        assert!(
            requests[3]
                .messages
                .windows(2)
                .all(|pair| !(pair[0].role == Role::User && pair[1].role == Role::User)),
            "the ephemeral reminder must never create two consecutive user messages"
        );
        assert!(
            !format!("{:?}", agent.session().messages()).contains("[System budget notice]"),
            "the reminder must never enter the session"
        );

        // Gate off: no reminder is ever injected.
        let provider = Arc::new(ScriptedProvider::new(scripts));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(ViewImageStubTool));
        let mut agent = Agent::new(provider.clone(), Arc::new(tools), fast_stall_config());

        let _ = collect_events_async(agent.run("polish the scene".into()).await.unwrap()).await;

        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 4);
        for (index, request) in requests.iter().enumerate() {
            assert!(
                !format!("{:?}", request.messages).contains("[System budget notice]"),
                "request {index} must carry no budget reminder with the gate off"
            );
        }
    }

    /// CES Demo load-shedding: an `oellm runtime failed: inference_failed`
    /// server error retries with a progressively lighter copy of the frozen
    /// operation (level 1 sheds old tool payloads, level 2 prunes history)
    /// while the session keeps the untouched original history. With the gate
    /// off the identical frozen request is resent.
    #[tokio::test(start_paused = true)]
    async fn ces_demo_oellm_inference_failed_triggers_progressive_loadshed_retry() {
        const OELLM_ERROR: &str = "500: oellm runtime failed: inference_failed (-4)";

        fn large_payload(tag: &str) -> String {
            format!("{tag}:{}", "x".repeat(4_000))
        }

        // 14 paired messages: 1 user prompt + 6 (assistant tool_use, tool
        // result) pairs + 1 closing user message. Every tool payload is large
        // enough for level-1 shedding to bite.
        fn heavy_history() -> Vec<Message> {
            let mut messages = vec![Message::user("build a 3D game")];
            for index in 0..6 {
                messages.push(Message::assistant(vec![ContentBlock::ToolUse {
                    id: format!("call_{index}"),
                    name: "write".into(),
                    input: serde_json::json!({
                        "path": format!("src/part_{index}.js"),
                        "content": large_payload(&format!("input{index}")),
                    }),
                }]));
                messages.push(Message {
                    role: Role::Tool,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: format!("call_{index}"),
                        content: vec![ContentBlock::Text(large_payload(&format!("result{index}")))],
                        is_error: false,
                    }],
                });
            }
            messages.push(Message::user("keep going"));
            messages
        }

        fn request_bytes(request: &ProviderRequest) -> usize {
            request
                .messages
                .iter()
                .map(|message| {
                    serde_json::to_string(message)
                        .map(|rendered| rendered.len())
                        .unwrap_or(0)
                })
                .sum()
        }

        let history = heavy_history();
        assert_eq!(history.len(), 14, "fixture must match the brief's size");

        // Gate on: retry 1 sheds old tool payloads, retry 2 prunes history.
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            Err(ProviderError::Server(OELLM_ERROR.into())),
            Err(ProviderError::Server(OELLM_ERROR.into())),
            Ok(clean_end_turn("done")),
        ]));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config)
            .with_session(Session::from_messages(history.clone()));

        let _ = collect_events_async(agent.run("continue".into()).await.unwrap()).await;

        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 3, "two rejections + one success");
        assert!(
            request_bytes(&requests[1]) < request_bytes(&requests[0]),
            "the first retry must send a strictly lighter context: {} -> {}",
            request_bytes(&requests[0]),
            request_bytes(&requests[1])
        );
        assert!(
            requests[2].messages.len() < requests[1].messages.len(),
            "the second retry must prune history: {} -> {} messages",
            requests[1].messages.len(),
            requests[2].messages.len()
        );
        assert!(
            requests[2]
                .messages
                .iter()
                .any(|message| format!("{message:?}")
                    .contains("[System recovery notice] Earlier intermediate turns were omitted")),
            "the pruned retry must carry the bridge note"
        );
        for (index, request) in requests.iter().enumerate() {
            assert_eq!(
                request.messages.first(),
                Some(&Message::user("build a 3D game")),
                "request {index} must keep the original user prompt first"
            );
        }
        let session = agent.session();
        assert_eq!(
            &session.messages()[..14],
            history.as_slice(),
            "the session must keep the original history untouched"
        );

        // Drained-branch coverage: a mid-stream `StreamError` carrying the same
        // server failure also escalates the shedding level.
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("partial".into()),
                ProviderEvent::StreamError(ProviderError::Server(OELLM_ERROR.into())),
            ],
            clean_end_turn("done"),
        ]));
        let config = AgentConfig {
            ces_demo_mode_gate: Some(CesDemoModeGate::new(|| true)),
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config)
            .with_session(Session::from_messages(heavy_history()));

        let _ = collect_events_async(agent.run("continue".into()).await.unwrap()).await;

        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 2, "one failed stream + one shed retry");
        assert!(
            request_bytes(&requests[1]) < request_bytes(&requests[0]),
            "a mid-stream inference_failed must shed the retry context too: {} -> {}",
            request_bytes(&requests[0]),
            request_bytes(&requests[1])
        );

        // Gate off: the frozen request is resent unchanged.
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            Err(ProviderError::Server(OELLM_ERROR.into())),
            Err(ProviderError::Server(OELLM_ERROR.into())),
            Ok(clean_end_turn("done")),
        ]));
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            fast_stall_config(),
        )
        .with_session(Session::from_messages(heavy_history()));

        let _ = collect_events_async(agent.run("continue".into()).await.unwrap()).await;

        let requests = provider.recorded_requests();
        assert_eq!(requests.len(), 3, "two rejections + one success");
        assert_eq!(
            requests[1].messages, requests[0].messages,
            "gate off must resend the frozen request unchanged"
        );
        assert_eq!(
            requests[2].messages, requests[0].messages,
            "gate off must resend the frozen request unchanged on every retry"
        );
    }
}
