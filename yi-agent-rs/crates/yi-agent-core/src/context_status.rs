//! 当前上下文占用快照：`/context` 的唯一口径源。
//!
//! 这个模块把「此刻这次请求会带上多少 token、都由什么组成」拆成 7 个互不重叠
//! 的桶，并把与上下文相关的策略（窗口、自动压缩阈值、图片上限、保留思考）一并
//! 汇总成 [`ContextStatus`]。桌面端与 TUI 都消费同一份快照，口径不会分叉。
//!
//! [`ContextInspector`] 是给活跃会话用的轻量只读句柄：它持有共享的
//! `Arc<Mutex<Session>>`（短持锁只读）与一份 `Arc<RwLock<ContextMetadata>>`
//! （只在会话装配 / 切模型 / 重载 MCP / 改策略时更新）。读取走本地快照，**不经过
//! `SessionCommand`/`DriverControl` 队列**，所以 turn 运行中也能零阻塞查看。

use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::agent::Session;
use crate::message::{ContentBlock, Role};
use crate::token_estimate::{IMAGE_TOKEN_ESTIMATE, estimate_text_tokens, estimate_thinking_tokens};
use crate::tool::ToolSchema;

/// 总占用的来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextUsageSource {
    /// 来自上一轮 provider 实测 `prompt_total + output`（与 `Session::compact_judge_tokens` 同源）。
    Measured,
    /// 来自各分段本地估算总和（尚无实测值、刚 `/clear`、刚 `/compact` 或冷态会话）。
    Estimated,
}

/// 一个「数量 + token」的组成桶。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBucket {
    pub tokens: u32,
    pub count: u32,
}

/// 助手消息桶：额外记录 thinking 部分的 token（它是 `tokens` 的子集，不额外叠加）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantContextBucket {
    pub tokens: u32,
    pub thinking_tokens: u32,
    pub count: u32,
}

/// 7 个互不重叠的组成桶。它们的 `tokens` 之和精确等于
/// [`ContextStatus::estimated_total_tokens`]。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBreakdown {
    pub system_prompt_tokens: u32,
    pub builtin_tools: ContextBucket,
    pub mcp_tools: ContextBucket,
    pub user_messages: ContextBucket,
    pub assistant_messages: AssistantContextBucket,
    pub tool_activity: ContextBucket,
    pub images: ContextBucket,
}

/// 构造 [`ContextStatus`] 所需的静态 / 半静态元数据。
///
/// 只在会话装配、切模型、重载 MCP、改 `preserve_thinking` / 图片上限时更新，
/// 因此无需每条消息都重算。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextMetadata {
    pub model: String,
    pub context_window: u32,
    pub context_window_is_default: bool,
    /// 模型条目声明的上下文窗口（`None` = 未声明或 `0`）。只供 `/context`
    /// 热路径重新合并用户软上限，不改变对外 wire DTO。
    #[serde(default)]
    pub model_context_length: Option<u32>,
    pub compact_threshold: Option<u32>,
    pub compact_ratio: Option<u32>,
    pub request_max_images: Option<u32>,
    pub preserve_thinking: bool,
    pub system_prompt_tokens: u32,
    pub builtin_tools: ContextBucket,
    pub mcp_tools: ContextBucket,
}

/// 一次上下文快照。UI 只读这个结构，不再自行估算。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextStatus {
    pub model: String,
    pub used_tokens: u32,
    pub used_source: ContextUsageSource,
    pub estimated_total_tokens: u32,
    pub context_window: u32,
    pub context_window_is_default: bool,
    pub compact_threshold: Option<u32>,
    pub compact_ratio: Option<u32>,
    pub remaining_to_window: u32,
    pub remaining_to_compact: Option<u32>,
    pub request_max_images: Option<u32>,
    pub preserve_thinking: bool,
    pub message_count: u32,
    pub breakdown: ContextBreakdown,
}

/// `usize` token 估算收敛到 `u32`（饱和，不 panic）。
fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// 把工具定义按 `mcp__` 前缀拆成「内置」与「MCP」两组。
///
/// 每组的 `tokens` = 各工具 `name + description + input_schema` 估算之和——
/// 三段都确实在请求体里，漏算会让长会话系统性低估。
pub fn summarize_tools(schemas: &[ToolSchema]) -> (ContextBucket, ContextBucket) {
    let mut builtin = ContextBucket::default();
    let mut mcp = ContextBucket::default();
    for schema in schemas {
        let mut tokens = estimate_text_tokens(&schema.name);
        tokens += estimate_text_tokens(&schema.description);
        tokens += estimate_text_tokens(&schema.input_schema.to_string());
        let tokens = to_u32(tokens);
        if schema.name.starts_with("mcp__") {
            mcp.tokens = mcp.tokens.saturating_add(tokens);
            mcp.count = mcp.count.saturating_add(1);
        } else {
            builtin.tokens = builtin.tokens.saturating_add(tokens);
            builtin.count = builtin.count.saturating_add(1);
        }
    }
    (builtin, mcp)
}

/// 一个非图片块的 token 估算。`ToolResult` 递归（其嵌套图片由调用方另行计）。
fn estimate_non_image_block(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text(text) => estimate_text_tokens(text),
        ContentBlock::ToolUse { name, input, .. } => {
            estimate_text_tokens(name) + estimate_text_tokens(&input.to_string())
        }
        ContentBlock::Thinking { text, token } => estimate_thinking_tokens(text, token),
        ContentBlock::ToolResult { content, .. } => {
            content.iter().map(estimate_non_image_block).sum()
        }
        ContentBlock::Image { .. } => 0,
    }
}

/// 统计一个块里（含 `ToolResult` 内嵌）的图片张数。
fn count_images(block: &ContentBlock) -> u32 {
    match block {
        ContentBlock::Image { .. } => 1,
        ContentBlock::ToolResult { content, .. } => content.iter().map(count_images).sum(),
        _ => 0,
    }
}

/// 一个 `ToolResult` 里的非图片块计入 `tool_activity`。
fn accumulate_tool_result(b: &mut ContextBreakdown, content: &[ContentBlock]) {
    for sub in content {
        match sub {
            ContentBlock::Image { .. } => add_images(b, count_images(sub)),
            other => {
                b.tool_activity.tokens = b
                    .tool_activity
                    .tokens
                    .saturating_add(to_u32(estimate_non_image_block(other)));
            }
        }
    }
}

/// 把图片张数折进 `images` 桶。图片只在此处计，绝不进消息桶或工具桶。
fn add_images(b: &mut ContextBreakdown, count: u32) {
    b.images.tokens = b
        .images
        .tokens
        .saturating_add(count.saturating_mul(to_u32(IMAGE_TOKEN_ESTIMATE)));
    b.images.count = b.images.count.saturating_add(count);
}

/// 按块所属消息的 role 分派到对应桶。
fn accumulate_block(b: &mut ContextBreakdown, role: Role, block: &ContentBlock) {
    match block {
        ContentBlock::Image { .. } => add_images(b, 1),
        ContentBlock::ToolUse { name, input, .. } => {
            // 工具调用一律进 `tool_activity`，`count` 按 ToolUse 块计。
            let t = estimate_text_tokens(name) + estimate_text_tokens(&input.to_string());
            b.tool_activity.tokens = b.tool_activity.tokens.saturating_add(to_u32(t));
            b.tool_activity.count = b.tool_activity.count.saturating_add(1);
        }
        ContentBlock::ToolResult { content, .. } => accumulate_tool_result(b, content),
        ContentBlock::Text(text) => {
            let t = to_u32(estimate_text_tokens(text));
            route_text(b, role, t);
        }
        ContentBlock::Thinking { text, token } => {
            let t = to_u32(estimate_thinking_tokens(text, token));
            match role {
                Role::Assistant => {
                    // thinking 是 assistant 桶的子集：只单独记录，不额外叠加。
                    b.assistant_messages.tokens = b.assistant_messages.tokens.saturating_add(t);
                    b.assistant_messages.thinking_tokens =
                        b.assistant_messages.thinking_tokens.saturating_add(t);
                }
                Role::User | Role::System => {
                    b.user_messages.tokens = b.user_messages.tokens.saturating_add(t);
                }
                Role::Tool => {
                    b.tool_activity.tokens = b.tool_activity.tokens.saturating_add(t);
                }
            }
        }
    }
}

/// 非工具文本按 role 落桶：assistant → 助手桶，user/system → 用户桶，
/// tool → 工具活动桶（防御性：`Tool` 消息正常只含 `ToolResult`）。
fn route_text(b: &mut ContextBreakdown, role: Role, tokens: u32) {
    match role {
        Role::Assistant => {
            b.assistant_messages.tokens = b.assistant_messages.tokens.saturating_add(tokens);
        }
        Role::User | Role::System => {
            b.user_messages.tokens = b.user_messages.tokens.saturating_add(tokens);
        }
        Role::Tool => {
            b.tool_activity.tokens = b.tool_activity.tokens.saturating_add(tokens);
        }
    }
}

/// 计算一次快照。纯函数，不持锁、不 IO。
pub fn compute_context_status(session: &Session, metadata: &ContextMetadata) -> ContextStatus {
    let mut breakdown = ContextBreakdown {
        system_prompt_tokens: metadata.system_prompt_tokens,
        builtin_tools: metadata.builtin_tools.clone(),
        mcp_tools: metadata.mcp_tools.clone(),
        ..Default::default()
    };

    let mut message_count: u32 = 0;
    for message in session.messages() {
        message_count = message_count.saturating_add(1);
        match message.role {
            Role::Assistant => {
                breakdown.assistant_messages.count =
                    breakdown.assistant_messages.count.saturating_add(1);
            }
            // 系统提示本身走 `ProviderRequest::system`，不是会话消息；这里的
            // `System` 只是防御性兜底，归入用户侧输入。
            Role::User | Role::System => {
                breakdown.user_messages.count = breakdown.user_messages.count.saturating_add(1);
            }
            Role::Tool => {}
        }
        for block in &message.content {
            accumulate_block(&mut breakdown, message.role, block);
        }
    }

    // 7 桶饱和求和 = 估算总量。这个等式按构造成立，测试把它钉死。
    let estimated_total_tokens = breakdown
        .system_prompt_tokens
        .saturating_add(breakdown.builtin_tools.tokens)
        .saturating_add(breakdown.mcp_tools.tokens)
        .saturating_add(breakdown.user_messages.tokens)
        .saturating_add(breakdown.assistant_messages.tokens)
        .saturating_add(breakdown.tool_activity.tokens)
        .saturating_add(breakdown.images.tokens);

    let (used_tokens, used_source) = match session.last_input_tokens() {
        Some(input) => (
            input.saturating_add(session.last_output_tokens().unwrap_or(0)),
            ContextUsageSource::Measured,
        ),
        None => (estimated_total_tokens, ContextUsageSource::Estimated),
    };

    // `Some(0)` 与 `None` 一律视为「自动压缩关闭」。
    let compact_threshold = metadata.compact_threshold.filter(|&t| t > 0);
    let remaining_to_window = metadata.context_window.saturating_sub(used_tokens);
    let remaining_to_compact = compact_threshold.map(|t| t.saturating_sub(used_tokens));

    ContextStatus {
        model: metadata.model.clone(),
        used_tokens,
        used_source,
        estimated_total_tokens,
        context_window: metadata.context_window,
        context_window_is_default: metadata.context_window_is_default,
        compact_threshold,
        compact_ratio: metadata.compact_ratio,
        remaining_to_window,
        remaining_to_compact,
        request_max_images: metadata.request_max_images,
        preserve_thinking: metadata.preserve_thinking,
        message_count,
        breakdown,
    }
}

/// 活跃会话的只读快照句柄。
///
/// 锁纪律：`snapshot()` 先短持锁 `metadata` clone 后**立即释放**，再短持锁
/// `session` 读；两把锁绝不嵌套，也不跨 `.await`（本类型所有方法都是同步的）。
pub struct ContextInspector {
    session: Arc<Mutex<Session>>,
    metadata: Arc<RwLock<ContextMetadata>>,
}

impl ContextInspector {
    pub fn new(session: Arc<Mutex<Session>>, metadata: ContextMetadata) -> Self {
        Self {
            session,
            metadata: Arc::new(RwLock::new(metadata)),
        }
    }

    /// 取一次实时快照。
    pub fn snapshot(&self) -> ContextStatus {
        let metadata = self.metadata.read().unwrap().clone();
        let session = self.session.lock().unwrap();
        compute_context_status(&session, &metadata)
    }

    /// 就地更新元数据。用于会话装配、切模型、重载 MCP、改策略等同步点。
    pub fn update_metadata(&self, f: impl FnOnce(&mut ContextMetadata)) {
        f(&mut self.metadata.write().unwrap());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{ImageDetail, ImageSource, Message, ThinkingToken};
    use serde_json::json;

    fn image() -> ContentBlock {
        ContentBlock::Image {
            source: ImageSource::Url("https://example.test/a.png".into()),
            detail: ImageDetail::default(),
            path: None,
        }
    }

    fn metadata() -> ContextMetadata {
        ContextMetadata {
            model: "test-model".into(),
            context_window: 200_000,
            context_window_is_default: true,
            model_context_length: None,
            compact_threshold: Some(160_000),
            compact_ratio: Some(80),
            request_max_images: Some(5),
            preserve_thinking: true,
            system_prompt_tokens: 100,
            builtin_tools: ContextBucket {
                tokens: 50,
                count: 2,
            },
            mcp_tools: ContextBucket {
                tokens: 30,
                count: 1,
            },
        }
    }

    fn sum_buckets(b: &ContextBreakdown) -> u32 {
        b.system_prompt_tokens
            .saturating_add(b.builtin_tools.tokens)
            .saturating_add(b.mcp_tools.tokens)
            .saturating_add(b.user_messages.tokens)
            .saturating_add(b.assistant_messages.tokens)
            .saturating_add(b.tool_activity.tokens)
            .saturating_add(b.images.tokens)
    }

    // ---- 1. 空会话静态基线 ------------------------------------------------

    #[test]
    fn empty_session_reports_static_baseline_as_estimated() {
        let session = Session::new();
        let status = compute_context_status(&session, &metadata());

        assert_eq!(status.message_count, 0);
        assert_eq!(status.used_source, ContextUsageSource::Estimated);
        // 空会话的估算总量 = system + builtin + mcp。
        assert_eq!(status.estimated_total_tokens, 100 + 50 + 30);
        assert_eq!(status.used_tokens, status.estimated_total_tokens);
        assert_eq!(status.breakdown.user_messages.tokens, 0);
        assert_eq!(status.breakdown.assistant_messages.tokens, 0);
        assert_eq!(status.breakdown.images.tokens, 0);
    }

    // ---- 2. 实测优先 ------------------------------------------------------

    #[test]
    fn measured_precedence_overrides_estimate_but_breakdown_stays_exact() {
        let mut session = Session::new();
        session.push(Message::user("hello"));
        session.set_last_input_tokens(Some(10_000));
        session.set_last_output_tokens(Some(500));

        let status = compute_context_status(&session, &metadata());

        assert_eq!(status.used_tokens, 10_500);
        assert_eq!(status.used_source, ContextUsageSource::Measured);
        // estimated_total 仍是 7 桶精确和，与实测值独立。
        assert_eq!(
            status.estimated_total_tokens,
            sum_buckets(&status.breakdown)
        );
        assert_ne!(status.estimated_total_tokens, status.used_tokens);
    }

    // ---- 3. 7 桶互斥 ------------------------------------------------------

    #[test]
    fn user_image_counts_only_in_images_bucket() {
        let mut session = Session::new();
        session.push(Message {
            role: Role::User,
            content: vec![ContentBlock::Text("see this".into()), image()],
        });

        let status = compute_context_status(&session, &metadata());
        let user_text = estimate_text_tokens("see this") as u32;

        assert_eq!(status.breakdown.user_messages.tokens, user_text);
        assert_eq!(status.breakdown.user_messages.count, 1);
        // 图片只计入 images，且不计入 user_messages。
        assert_eq!(status.breakdown.images.count, 1);
        assert_eq!(status.breakdown.images.tokens, IMAGE_TOKEN_ESTIMATE as u32);
        assert_eq!(
            status.estimated_total_tokens,
            sum_buckets(&status.breakdown)
        );
    }

    #[test]
    fn assistant_text_thinking_and_tooluse_land_in_distinct_buckets() {
        let mut session = Session::new();
        let thinking_text = "reasoning about the task";
        session.push(Message::assistant(vec![
            ContentBlock::Text("answer".into()),
            ContentBlock::Thinking {
                text: thinking_text.into(),
                token: ThinkingToken::None,
            },
            ContentBlock::ToolUse {
                id: "t1".into(),
                name: "bash".into(),
                input: json!({ "command": "ls" }),
            },
        ]));

        let status = compute_context_status(&session, &metadata());
        let text_tokens = estimate_text_tokens("answer") as u32;
        let thinking_tokens = estimate_thinking_tokens(thinking_text, &ThinkingToken::None) as u32;
        let tool_use_tokens = (estimate_text_tokens("bash")
            + estimate_text_tokens(&json!({ "command": "ls" }).to_string()))
            as u32;

        // assistant 桶 = text + thinking，thinking 单独记录为子集。
        assert_eq!(
            status.breakdown.assistant_messages.tokens,
            text_tokens + thinking_tokens
        );
        assert_eq!(
            status.breakdown.assistant_messages.thinking_tokens,
            thinking_tokens
        );
        assert_eq!(status.breakdown.assistant_messages.count, 1);
        // ToolUse 只进 tool_activity，不进 assistant 桶。
        assert_eq!(status.breakdown.tool_activity.tokens, tool_use_tokens);
        assert_eq!(status.breakdown.tool_activity.count, 1);
        assert_eq!(
            status.estimated_total_tokens,
            sum_buckets(&status.breakdown)
        );
    }

    #[test]
    fn tool_result_text_and_nested_image_split_into_tool_activity_and_images() {
        let mut session = Session::new();
        session.push(Message {
            role: Role::Tool,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: vec![ContentBlock::Text("result body".into()), image()],
                is_error: false,
            }],
        });

        let status = compute_context_status(&session, &metadata());
        let result_text = estimate_text_tokens("result body") as u32;

        // 文本进 tool_activity；嵌套图片只进 images。
        assert_eq!(status.breakdown.tool_activity.tokens, result_text);
        // Role::Tool 不是 ToolUse，故 count 不增。
        assert_eq!(status.breakdown.tool_activity.count, 0);
        assert_eq!(status.breakdown.images.count, 1);
        assert_eq!(status.breakdown.images.tokens, IMAGE_TOKEN_ESTIMATE as u32);
        assert_eq!(status.breakdown.user_messages.tokens, 0);
        assert_eq!(
            status.estimated_total_tokens,
            sum_buckets(&status.breakdown)
        );
    }

    #[test]
    fn summarize_tools_classifies_mcp_prefix() {
        let schemas = vec![
            ToolSchema {
                name: "bash".into(),
                description: "run commands".into(),
                input_schema: json!({ "type": "object" }),
            },
            ToolSchema {
                name: "read".into(),
                description: "read files".into(),
                input_schema: json!({ "type": "object" }),
            },
            ToolSchema {
                name: "mcp__server__tool".into(),
                description: "mcp tool".into(),
                input_schema: json!({ "type": "object" }),
            },
        ];

        let (builtin, mcp) = summarize_tools(&schemas);
        assert_eq!(builtin.count, 2);
        assert_eq!(mcp.count, 1);
        assert!(builtin.tokens > 0);
        assert!(mcp.tokens > 0);
    }

    // ---- 4. 边界 ----------------------------------------------------------

    #[test]
    fn compact_threshold_zero_normalizes_to_none() {
        let mut meta = metadata();
        meta.compact_threshold = Some(0);
        let status = compute_context_status(&Session::new(), &meta);

        assert_eq!(status.compact_threshold, None);
        assert_eq!(status.remaining_to_compact, None);
    }

    #[test]
    fn over_window_saturates_remaining_values() {
        let mut session = Session::new();
        session.set_last_input_tokens(Some(250_000));
        let meta = metadata();

        let status = compute_context_status(&session, &meta);
        assert_eq!(status.used_tokens, 250_000);
        assert_eq!(status.remaining_to_window, 0);
        // compact_threshold(160_000) - used(250_000) 饱和为 0。
        assert_eq!(status.remaining_to_compact, Some(0));
    }

    // ---- 5. ContextInspector ---------------------------------------------

    #[test]
    fn inspector_reflects_live_session_and_metadata_updates() {
        let session = Arc::new(Mutex::new(Session::new()));
        let inspector = ContextInspector::new(Arc::clone(&session), metadata());

        let first = inspector.snapshot();
        assert_eq!(first.message_count, 0);
        assert_eq!(first.model, "test-model");

        // 会话可变：推入一条消息后快照立即反映。
        session.lock().unwrap().push(Message::user("hi"));
        let second = inspector.snapshot();
        assert_eq!(second.message_count, 1);
        assert!(second.breakdown.user_messages.tokens > 0);

        // 元数据可变：update_metadata 后快照反映新模型与窗口。
        inspector.update_metadata(|m| {
            m.model = "other-model".into();
            m.context_window = 100_000;
        });
        let third = inspector.snapshot();
        assert_eq!(third.model, "other-model");
        assert_eq!(third.context_window, 100_000);
    }
}
