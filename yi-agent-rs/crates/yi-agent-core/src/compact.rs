//! 会话压缩：用 LLM 摘要旧消息，保留最近 N 轮。

use std::{collections::HashSet, sync::Arc};

use crate::{
    agent::{AgentConfig, AgentError, Session},
    message::{ContentBlock, Message, Role},
    provider::{Provider, ProviderRequest},
};

use crate::token_estimate::estimate_message_tokens;

/// Handoff-oriented structured summary prompt.
const SUMMARY_PROMPT_TEMPLATE: &str = "\
你正在执行 CONTEXT CHECKPOINT COMPACTION，为下一位继续任务的 LLM 写交接摘要。
摘要不是给用户的最终回答；请使用结构化、简洁的格式，目标最多 8,000 tokens。

必须包含：
1. 当前目标、用户约束与偏好
2. 当前状态、已完成工作、关键决策
3. 读取或修改的文件、执行的命令和重要测试结果
4. 失败、风险、未完成工作与下一步
5. 将被丢弃的工具记录中，继续任务必须知道的信息

最近部分完整工具记录会原样保留，不要复述其大段输出。

对话历史：
{conversation}";

/// Default amount of real user context retained by compaction.
pub const DEFAULT_COMPACT_USER_BUDGET_TOKENS: usize = 20_000;
/// Default amount of complete raw tool context retained by compaction.
pub const DEFAULT_COMPACT_TOOL_BUDGET_TOKENS: usize = 12_000;

#[derive(Debug, Clone)]
struct ToolInteractionUnit {
    messages: Vec<Message>,
    token_estimate: usize,
}

/// A provider-independent compaction decision.
#[derive(Debug, Clone)]
pub struct CompactionPlan {
    retained_user: Message,
    retained_tool_suffix: Vec<Message>,
    retained_user_tokens: usize,
    retained_tool_tokens: usize,
}

impl CompactionPlan {
    pub fn retained_user_tokens(&self) -> usize {
        self.retained_user_tokens
    }

    pub fn retained_tool_tokens(&self) -> usize {
        self.retained_tool_tokens
    }
}

#[derive(Debug, Clone, serde::Serialize, thiserror::Error)]
pub enum CompactError {
    #[error("compaction would not reduce history")]
    NoReduction,
    #[error("compacted history is invalid: {0}")]
    InvalidHistory(String),
}

fn is_summary_message(message: &Message) -> bool {
    message.role == Role::Assistant
        && matches!(message.content.first(), Some(ContentBlock::Text(text)) if text.starts_with("[对话摘要]\n"))
}

fn select_retained_user_message(messages: &[Message], budget: usize) -> Option<(Message, usize)> {
    if budget == 0 {
        return None;
    }

    let mut selected = Vec::new();
    let mut used = 0usize;
    for message in messages.iter().rev() {
        if message.role != Role::User || is_summary_message(message) {
            continue;
        }
        let estimate = estimate_message_tokens(message);
        if used + estimate <= budget {
            used += estimate;
            selected.push(message);
        }
    }
    if selected.is_empty() {
        return None;
    }

    selected.reverse();
    let combined = selected
        .into_iter()
        .map(|message| {
            let text = message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("");
            format!("[用户消息]\n{text}")
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Some((Message::user(combined), used))
}

fn tool_use_ids(message: &Message) -> Vec<String> {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn tool_result_ids(message: &Message) -> Option<Vec<String>> {
    (message.role == Role::Tool).then(|| {
        message
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::ToolResult { tool_use_id, .. } => Ok(tool_use_id.clone()),
                _ => Err(()),
            })
            .collect::<Result<Vec<_>, _>>()
            .ok()
    })?
}

fn extract_complete_tool_units(messages: &[Message]) -> Vec<ToolInteractionUnit> {
    let mut units = Vec::new();
    let mut index = 0usize;
    while index < messages.len() {
        let assistant = &messages[index];
        let use_ids = if assistant.role == Role::Assistant {
            tool_use_ids(assistant)
        } else {
            Vec::new()
        };
        let expected: HashSet<_> = use_ids.iter().cloned().collect();
        if use_ids.is_empty() || expected.len() != use_ids.len() {
            index += 1;
            continue;
        }

        let mut next = index + 1;
        let mut unit_messages = vec![assistant.clone()];
        let mut seen = HashSet::new();
        let mut valid = true;
        while next < messages.len() && messages[next].role == Role::Tool {
            let Some(result_ids) = tool_result_ids(&messages[next]) else {
                valid = false;
                break;
            };
            for result_id in result_ids {
                if !expected.contains(&result_id) || !seen.insert(result_id) {
                    valid = false;
                    break;
                }
            }
            if !valid {
                break;
            }
            unit_messages.push(messages[next].clone());
            next += 1;
        }
        if valid && seen == expected {
            let token_estimate = unit_messages.iter().map(estimate_message_tokens).sum();
            units.push(ToolInteractionUnit {
                messages: unit_messages,
                token_estimate,
            });
            index = next;
        } else {
            index += 1;
        }
    }
    units
}

fn select_retained_tool_suffix(
    units: &[ToolInteractionUnit],
    budget: usize,
) -> (Vec<Message>, usize) {
    if budget == 0 {
        return (Vec::new(), 0);
    }

    let mut selected = Vec::new();
    let mut used = 0usize;
    for unit in units.iter().rev() {
        if selected.is_empty() && unit.token_estimate > budget {
            selected.push(unit);
            used = unit.token_estimate;
            break;
        }
        if used + unit.token_estimate > budget {
            break;
        }
        used += unit.token_estimate;
        selected.push(unit);
    }
    selected.reverse();
    (
        selected
            .into_iter()
            .flat_map(|unit| unit.messages.iter().cloned())
            .collect(),
        used,
    )
}

/// Build a compaction plan without calling a provider. `None` means a safe
/// replacement cannot make the message history shorter.
pub fn plan_compaction(
    messages: &[Message],
    user_budget: usize,
    tool_budget: usize,
) -> Option<CompactionPlan> {
    let (retained_user, retained_user_tokens) =
        select_retained_user_message(messages, user_budget)?;
    let (retained_tool_suffix_raw, retained_tool_tokens) =
        select_retained_tool_suffix(&extract_complete_tool_units(messages), tool_budget);
    // 被压缩区间的凭证已失去对应上下文，保留只会触发前缀失效——统一剥离。
    let retained_tool_suffix = crate::thinking::strip_thinking(&retained_tool_suffix_raw);
    let plan = CompactionPlan {
        retained_user,
        retained_tool_suffix,
        retained_user_tokens,
        retained_tool_tokens,
    };
    let rebuilt = build_compacted_messages(&plan, "[规划摘要]").ok()?;
    (rebuilt.len() < messages.len()).then_some(plan)
}

/// Rebuild a provider-neutral, valid history from a plan and a rolling summary.
pub fn build_compacted_messages(
    plan: &CompactionPlan,
    summary: &str,
) -> Result<Vec<Message>, CompactError> {
    let summary_block = ContentBlock::Text(format!("[对话摘要]\n{summary}"));
    let mut messages = vec![plan.retained_user.clone()];

    if plan.retained_tool_suffix.is_empty() {
        messages.push(Message::assistant(vec![summary_block]));
    } else {
        let suffix = plan.retained_tool_suffix.clone();
        let Some(first) = suffix.first() else {
            return Err(CompactError::NoReduction);
        };
        if first.role != Role::Assistant || tool_use_ids(first).is_empty() {
            return Err(CompactError::InvalidHistory(
                "tool suffix must start with assistant tool use".into(),
            ));
        }
        // 摘要作为**独立的 assistant 消息**置于保留后缀之前。
        //
        // 不能像此前那样 `first.content.insert(0, summary)`：那会改写该
        // assistant 消息的块序列，而 Anthropic 的 thinking 前缀校验要求
        // 思考块之前的内容 append-only，块序列一变即凭证失效。
        messages.push(Message::assistant(vec![summary_block]));
        messages.extend(suffix);
    }
    validate_compacted_messages(&messages)?;
    Ok(messages)
}

/// Validate the message sequence consumed by both provider adapters.
pub fn validate_compacted_messages(messages: &[Message]) -> Result<(), CompactError> {
    if messages.first().map(|message| message.role) != Some(Role::User) {
        return Err(CompactError::InvalidHistory(
            "first message must be user".into(),
        ));
    }
    for pair in messages.windows(2) {
        if pair[0].role == Role::User && pair[1].role == Role::User {
            return Err(CompactError::InvalidHistory(
                "adjacent user messages".into(),
            ));
        }
        if pair[0].role == Role::Assistant && pair[1].role == Role::Assistant {
            // 允许「摘要 assistant」紧跟「保留后缀的首个 tool_use assistant」这一特例：
            // 摘要必须独立成块（不得插进 tool_use 消息内部，否则破坏 thinking 前缀校验）。
            let summary_then_tool_use =
                is_summary_message(&pair[0]) && !tool_use_ids(&pair[1]).is_empty();
            if !summary_then_tool_use {
                return Err(CompactError::InvalidHistory(
                    "adjacent assistant messages".into(),
                ));
            }
        }
    }

    let mut outstanding: Option<HashSet<String>> = None;
    for message in messages {
        match message.role {
            Role::Assistant => {
                if outstanding.is_some() {
                    return Err(CompactError::InvalidHistory(
                        "tool use has no matching result".into(),
                    ));
                }
                let ids = tool_use_ids(message);
                if !ids.is_empty() {
                    let expected: HashSet<_> = ids.iter().cloned().collect();
                    if expected.len() != ids.len() {
                        return Err(CompactError::InvalidHistory("duplicate tool use id".into()));
                    }
                    outstanding = Some(expected);
                }
            }
            Role::Tool => {
                let Some(expected) = outstanding.as_mut() else {
                    return Err(CompactError::InvalidHistory("orphan tool result".into()));
                };
                let Some(ids) = tool_result_ids(message) else {
                    return Err(CompactError::InvalidHistory(
                        "tool message contains non-result content".into(),
                    ));
                };
                if ids.is_empty() {
                    return Err(CompactError::InvalidHistory(
                        "empty tool result message".into(),
                    ));
                }
                for id in ids {
                    if !expected.remove(&id) {
                        return Err(CompactError::InvalidHistory(
                            "unknown or duplicate tool result".into(),
                        ));
                    }
                }
                if expected.is_empty() {
                    outstanding = None;
                }
            }
            Role::User | Role::System if outstanding.is_some() => {
                return Err(CompactError::InvalidHistory(
                    "tool use has no matching result".into(),
                ));
            }
            Role::User | Role::System => {}
        }
    }
    if outstanding.is_some() {
        return Err(CompactError::InvalidHistory(
            "tool use has no matching result".into(),
        ));
    }
    Ok(())
}

/// 将消息列表格式化为纯文本对话（用于摘要请求）。
pub fn format_messages_for_summary(messages: &[Message]) -> String {
    let mut out = String::new();
    for msg in messages {
        let role = match msg.role {
            Role::User => "用户",
            Role::Assistant => "助手",
            Role::Tool => "工具结果",
            Role::System => "系统",
        };
        let text: String = msg
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::Text(t) => t.clone(),
                ContentBlock::ToolUse { name, input, .. } => {
                    format!("[调用工具 {name}: {input}]")
                }
                ContentBlock::ToolResult { content, .. } => {
                    let inner: String = content
                        .iter()
                        .map(|b| match b {
                            ContentBlock::Text(t) => t.clone(),
                            _ => "[非文本内容]".to_string(),
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    format!("[工具结果: {inner}]")
                }
                ContentBlock::Image { .. } => "[图片]".to_string(),
                // 明文不进摘要：凭证不会被摘要模型重现，摘要里出现推理内容会造成
                // 「摘要声称有、实际凭证已丢」的语义错位（spec §4.2）。
                ContentBlock::Thinking { .. } => "[思考]".to_string(),
            })
            .collect::<Vec<_>>()
            .join("");
        out.push_str(&format!("{role}: {text}\n\n"));
    }
    out
}

/// 构建摘要请求的 prompt。
pub fn build_summary_prompt(messages: &[Message]) -> String {
    let conversation = format_messages_for_summary(messages);
    SUMMARY_PROMPT_TEMPLATE.replace("{conversation}", &conversation)
}

/// Summarize the full original history and rebuild it through the safe planner.
/// `Ok(None)` means no valid replacement can shorten the session, so the
/// provider is never contacted.
///
/// The static facade: the budgets come from `config`. A live-settings caller
/// uses [`compact_session_with_live_settings`] instead.
pub async fn compact_session(
    provider: &Arc<dyn Provider>,
    config: &AgentConfig,
    session: &Session,
) -> Result<Option<Session>, AgentError> {
    compact_session_with_budgets(
        provider,
        config,
        session,
        config.compact_user_budget_tokens,
        config.compact_tool_budget_tokens,
    )
    .await
}

/// Compact a session for an external (manual) entry point with live settings.
///
/// Unlike [`compact_session`], this waits for provider admission *before*
/// reading the budgets, so a save that lands while the entry point is queued is
/// honoured. The compaction fields come from [`LiveCompactSnapshot`], never from
/// the normal system prompt, and the old turn's consumed budget is irrelevant
/// here — a manual compaction is its own operation.
///
/// The caller's control (Stop) is expected to wrap this future; every error
/// path drops the lease with the scope.
pub async fn compact_session_with_live_settings(
    provider: &Arc<dyn Provider>,
    config: &AgentConfig,
    session: &Session,
    source: Option<&dyn crate::live_settings::AgentSettingsSource>,
    gate: Option<&dyn crate::ProviderTurnGate>,
) -> Result<Option<Session>, AgentError> {
    // Independent lease: a manual compaction is a separate provider operation
    // and must not borrow (or bypass) the run's admission.
    let _lease = match gate {
        Some(gate) => Some(
            gate.acquire()
                .await
                .map_err(AgentError::ProviderTurnAdmission)?,
        ),
        None => None,
    };

    // Safe point: admission has completed, so a save that raced it is visible.
    let compact = match source {
        Some(source) => Some(
            source
                .compact_snapshot()
                .map_err(|error| AgentError::LiveSettings(error.code))?,
        ),
        None => None,
    };
    let user_budget = compact
        .as_ref()
        .map(|value| value.user_budget_tokens)
        .unwrap_or(config.compact_user_budget_tokens);
    let tool_budget = compact
        .as_ref()
        .map(|value| value.tool_budget_tokens)
        .unwrap_or(config.compact_tool_budget_tokens);

    compact_session_with_budgets(provider, config, session, user_budget, tool_budget).await
}

async fn compact_session_with_budgets(
    provider: &Arc<dyn Provider>,
    config: &AgentConfig,
    session: &Session,
    user_budget: usize,
    tool_budget: usize,
) -> Result<Option<Session>, AgentError> {
    let Some(plan) = plan_compaction(session.messages(), user_budget, tool_budget) else {
        tracing::info!(msg_count = session.len(), "compact: no safe reduction");
        return Ok(None);
    };

    tracing::info!(
        msg_count = session.len(),
        retained_user_tokens = plan.retained_user_tokens(),
        retained_tool_tokens = plan.retained_tool_tokens(),
        "compact: requesting checkpoint summary"
    );
    let mut summary_request = ProviderRequest {
        model: config.model.clone(),
        system: None,
        messages: vec![Message::user(build_summary_prompt(session.messages()))],
        tools: vec![],
        params: config.gen_params.clone(),
    };
    if let Some(budget) = config.shared_context_budget {
        let prefill_estimate = crate::agent::estimate_prefill_tokens(&summary_request);
        summary_request.params.max_tokens = Some(crate::agent::clamp_max_tokens_for_shared_budget(
            budget,
            prefill_estimate,
            summary_request.params.max_tokens,
        ));
    }
    let response = provider
        .call(summary_request)
        .await
        .map_err(AgentError::Provider)?;
    let summary = response
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("");
    let messages = build_compacted_messages(&plan, &summary).map_err(AgentError::Compact)?;
    let mut compacted = Session::new();
    for message in messages {
        compacted.push(message);
    }
    Ok(Some(compacted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token_estimate::{IMAGE_TOKEN_ESTIMATE, estimate_block_tokens};
    /// 迁移前 `compact.rs` 的单价（`div_ceil(4)` / `div_ceil(2,3)`）。
    /// 新单价更高 ⇒ 同预算下应保留得更少，绝不多留。
    fn legacy_message_tokens(message: &Message) -> usize {
        fn legacy_text(text: &str) -> usize {
            let mut ascii = 0usize;
            let mut non_ascii = 0usize;
            for c in text.chars() {
                if c.is_ascii() {
                    ascii += 1;
                } else {
                    non_ascii += 1;
                }
            }
            ascii.div_ceil(4) + (non_ascii * 2).div_ceil(3)
        }
        message
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::Text(text) => legacy_text(text),
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn stricter_prices_never_retain_more_user_messages() {
        // 与 `select_retained_user_message` 同构的贪心循环：从最新往回装，
        // 装得下就保留。两条路径的唯一差别就是单价。
        fn greedy_count_with(
            messages: &[Message],
            budget: usize,
            price: impl Fn(&Message) -> usize,
        ) -> usize {
            let mut used = 0usize;
            let mut count = 0usize;
            for message in messages.iter().rev() {
                if message.role != Role::User || is_summary_message(message) {
                    continue;
                }
                let estimate = price(message);
                if used + estimate <= budget {
                    used += estimate;
                    count += 1;
                }
            }
            count
        }

        let messages: Vec<Message> = (0..40)
            .map(|i| Message::user(format!("{}{}", "a".repeat(120), "好".repeat(i * 3))))
            .collect();
        for budget in [200usize, 500, 1000, 4000] {
            let retained = select_retained_user_message(&messages, budget)
                .map(|(_, tokens)| tokens)
                .unwrap_or(0);
            let legacy_count = greedy_count_with(&messages, budget, legacy_message_tokens);
            let new_count = greedy_count_with(&messages, budget, estimate_message_tokens);
            assert!(
                retained <= budget,
                "budget must still be respected: retained={retained} budget={budget}"
            );
            assert!(
                new_count <= legacy_count,
                "new prices must not retain more than legacy: budget={budget} \
                 new={new_count} legacy={legacy_count}"
            );
        }
    }

    /// 直接锁定「单价确实变了」：旧常数下 120 个 ASCII 字符是 30 token，新常数下是 34。
    /// 若哪一天有人把常数调回旧值，这条会红。
    #[test]
    fn a_pure_ascii_line_is_priced_higher_than_the_old_four_chars_rule() {
        let message = Message::user("a".repeat(120));
        assert_eq!(legacy_message_tokens(&message), 30, "旧公式 120/4 = 30");
        assert_eq!(
            estimate_message_tokens(&message),
            34,
            "新公式 ceil(120*5/18) = 34"
        );
    }

    #[test]
    fn format_messages_basic() {
        let messages = vec![
            Message::user("hello"),
            Message::assistant(vec![ContentBlock::Text("hi there".into())]),
        ];
        let text = format_messages_for_summary(&messages);
        assert!(text.contains("用户: hello"));
        assert!(text.contains("助手: hi there"));
    }

    #[test]
    fn build_summary_prompt_contains_template() {
        let messages = vec![Message::user("test message")];
        let prompt = build_summary_prompt(&messages);
        assert!(prompt.contains("当前目标"));
        assert!(prompt.contains("关键决策"));
        assert!(prompt.contains("下一步"));
        assert!(prompt.contains("当前状态"));
        assert!(prompt.contains("test message"));
    }

    #[test]
    fn build_summary_prompt_with_tool_use() {
        let messages = vec![
            Message::user("read the file"),
            Message::assistant(vec![ContentBlock::ToolUse {
                id: "t1".into(),
                name: "read".into(),
                input: serde_json::json!({"path": "main.rs"}),
            }]),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: vec![ContentBlock::Text("file content".into())],
                is_error: false,
            }]),
        ];
        let prompt = build_summary_prompt(&messages);
        assert!(prompt.contains("调用工具 read"));
        assert!(prompt.contains("工具结果: file content"));
    }

    fn planned_tool_use(id: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.into(),
            name: "read".into(),
            input: serde_json::json!({"path": "src/lib.rs"}),
        }
    }

    fn planned_tool_result(id: &str, text: impl Into<String>) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: vec![ContentBlock::Text(text.into())],
            is_error: false,
        }
    }

    fn tool_unit(id: &str, result: impl Into<String>) -> [Message; 2] {
        [
            Message::assistant(vec![planned_tool_use(id)]),
            Message::tool_results(vec![planned_tool_result(id, result)]),
        ]
    }

    #[test]
    fn single_user_tool_loop_plan_preserves_task_summary_and_suffix() {
        let mut messages = vec![Message::user("fix the test")];
        for (id, result) in [("t1", "first"), ("t2", "second"), ("t3", "third")] {
            messages.extend(tool_unit(id, result));
        }

        let plan = plan_compaction(&messages, 20_000, 7).expect("must compact");
        let compacted = build_compacted_messages(&plan, "checkpoint").unwrap();

        assert!(compacted.len() < messages.len());
        assert_eq!(compacted[0].role, Role::User);
        assert!(matches!(
            &compacted[0].content[0],
            ContentBlock::Text(text) if text.contains("fix the test")
        ));
        // 摘要现在是**独立的 assistant 消息**（下标 1），tool_use 紧跟其后（下标 2）。
        assert_eq!(compacted[1].role, Role::Assistant);
        assert!(matches!(
            &compacted[1].content[..],
            [ContentBlock::Text(text)] if text == "[对话摘要]\ncheckpoint"
        ));
        assert_eq!(compacted[2].role, Role::Assistant);
        assert!(
            compacted[2]
                .content
                .iter()
                .any(|block| { matches!(block, ContentBlock::ToolUse { id, .. } if id == "t3") })
        );
        assert!(validate_compacted_messages(&compacted).is_ok());
    }

    #[test]
    fn retained_tool_suffix_uses_token_budget_not_unit_count() {
        let mut messages = vec![Message::user("task")];
        messages.extend(tool_unit("old", "x".repeat(800)));
        messages.extend(tool_unit("new", "fresh result"));
        messages.extend(tool_unit("latest", "latest result"));

        // 预算按**新单价**给的：两个新单元各 12 token，合计 24 刚好装得下。
        // 旧单价下这两个单元是 10 + 11 = 21，所以历史上写的是 21；单价收紧后
        // 21 只够一个，测试意图（验证按 token 而非单元数裁剪）需要同步放大。
        let compacted = build_compacted_messages(
            &plan_compaction(&messages, 20_000, 24).expect("must compact"),
            "summary",
        )
        .unwrap();

        let retained_ids = compacted
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(retained_ids, vec!["new", "latest"]);
    }

    #[test]
    fn newest_oversized_tool_unit_is_retained_whole() {
        let mut messages = vec![Message::user("task")];
        messages.extend(tool_unit("old", "old"));
        messages.extend(tool_unit("new", "x".repeat(800)));

        let compacted = build_compacted_messages(
            &plan_compaction(&messages, 20_000, 1).expect("must compact"),
            "summary",
        )
        .unwrap();

        // [user, assistant(摘要), assistant(tool_use new), tool(result new)]
        assert_eq!(compacted.len(), 4);
        assert!(
            matches!(&compacted[2].content[0], ContentBlock::ToolUse { id, .. } if id == "new")
        );
        assert!(
            matches!(&compacted[3].content[0], ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "new")
        );
    }

    #[test]
    fn parallel_tool_uses_and_results_are_retained_as_one_unit() {
        let mut messages = vec![Message::user("task")];
        messages.extend(tool_unit("old", "old"));
        messages.push(Message::assistant(vec![
            planned_tool_use("one"),
            planned_tool_use("two"),
        ]));
        messages.push(Message::tool_results(vec![
            planned_tool_result("one", "one result"),
            planned_tool_result("two", "two result"),
        ]));

        let compacted = build_compacted_messages(
            &plan_compaction(&messages, 20_000, 21).expect("must compact"),
            "summary",
        )
        .unwrap();
        // [user, assistant(摘要), assistant(tool_use one+two), tool(results)]
        let ids = compacted[2]
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["one", "two"]);
        assert!(
            matches!(&compacted[3].content[..], [ContentBlock::ToolResult { tool_use_id, .. }, ContentBlock::ToolResult { tool_use_id: second, .. }] if tool_use_id == "one" && second == "two")
        );
    }

    #[test]
    fn retained_users_are_newest_first_and_never_truncated() {
        let messages = vec![
            Message::user("x".repeat(800)),
            Message::assistant(vec![ContentBlock::Text("acknowledged".into())]),
            Message::user("recent task"),
        ];
        let compacted = build_compacted_messages(
            &plan_compaction(&messages, 10, 0).expect("must compact"),
            "summary",
        )
        .unwrap();
        assert!(
            matches!(&compacted[0].content[0], ContentBlock::Text(text) if text.contains("recent task") && !text.contains(&"x".repeat(800)))
        );
    }

    #[test]
    fn existing_summary_is_not_retained_as_real_user_message() {
        let messages = vec![
            Message::user("task"),
            Message::assistant(vec![ContentBlock::Text(
                "[对话摘要]\nold checkpoint".into(),
            )]),
            Message::assistant(vec![ContentBlock::Text("internal note".into())]),
        ];
        let compacted = build_compacted_messages(
            &plan_compaction(&messages, 20_000, 0).expect("must compact"),
            "new checkpoint",
        )
        .unwrap();
        assert!(
            matches!(&compacted[0].content[0], ContentBlock::Text(text) if !text.contains("old checkpoint"))
        );
    }

    #[test]
    fn empty_tool_suffix_builds_user_then_summary_assistant() {
        let messages = vec![
            Message::user("first request"),
            Message::assistant(vec![ContentBlock::Text("reply".into())]),
            Message::user("second request"),
        ];
        let compacted = build_compacted_messages(
            &plan_compaction(&messages, 20_000, 0).expect("must compact"),
            "summary",
        )
        .unwrap();
        assert_eq!(compacted.len(), 2);
        assert_eq!(compacted[0].role, Role::User);
        assert_eq!(compacted[1].role, Role::Assistant);
    }

    #[test]
    fn summary_is_not_inserted_into_an_assistant_message() {
        // 保留后缀以 assistant(tool_use) 开头时，摘要必须是独立的消息/块，
        // 不得插进该 assistant 消息的 content 内部——那会改写其块序列，
        // 破坏 Anthropic 的 thinking 前缀校验。
        //
        // 数据说明（本测试必须真正走到「有保留后缀」分支，否则断言恒真）：
        // t1 单元只是把 t2 单元顶出预算之外的填充；t2 必须同时有
        // Assistant[ToolUse t2] **和** 紧随其后的 Tool 结果，才会被
        // `extract_complete_tool_units` 认成一个完整单元并进入保留后缀。
        let messages = vec![
            Message::user("old request"),
            Message::assistant(vec![ContentBlock::Text("old work".into())]),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: vec![ContentBlock::Text("old result".into())],
                is_error: false,
            }]),
            Message::user("current request"),
            Message::assistant(vec![ContentBlock::ToolUse {
                id: "t2".into(),
                name: "read".into(),
                input: serde_json::json!({}),
            }]),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "t2".into(),
                content: vec![ContentBlock::Text("current result".into())],
                is_error: false,
            }]),
        ];
        let plan = plan_compaction(&messages, 20_000, 3).expect("must plan");
        assert!(
            !plan.retained_tool_suffix.is_empty(),
            "test data is vacuous: it must exercise the non-empty suffix branch"
        );
        let built = build_compacted_messages(&plan, "summary text").unwrap();

        // 保留的 assistant（含 tool_use）消息内不得混入摘要文本。
        for m in &built {
            if m.content
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
            {
                let summary_block_indices: Vec<usize> = m
                    .content
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| matches!(b, ContentBlock::Text(t) if t.starts_with("[对话摘要]\n")))
                    .map(|(index, _)| index)
                    .collect();
                assert!(
                    summary_block_indices.is_empty(),
                    "summary must not be injected into an assistant tool_use message; \
                     found summary block(s) {summary_block_indices:?} inside {m:?}"
                );
            }
        }

        // 摘要仍必须存在，且是**独立**的 assistant 消息。
        let summary_message = built
            .iter()
            .position(is_summary_message)
            .expect("summary must still be present as its own assistant message");
        assert_eq!(built[summary_message].content.len(), 1);
        assert!(tool_use_ids(&built[summary_message]).is_empty());
    }

    #[test]
    fn compaction_strips_thinking_from_dropped_region() {
        use crate::message::ThinkingToken;
        // thinking 必须位于**被保留的工具单元**内：`plan_compaction` 只对
        // retained_tool_suffix 做剥离，落在压缩区间的 thinking 本来就丢了。
        // 同时历史必须足够长，让 `plan_compaction` 的「重建后更短」检查成立。
        let messages = vec![
            Message::user("old"),
            Message::assistant(vec![
                ContentBlock::Thinking {
                    text: "old cot".into(),
                    token: ThinkingToken::Signature("OLD".into()),
                },
                ContentBlock::ToolUse {
                    id: "t9".into(),
                    name: "read".into(),
                    input: serde_json::json!({}),
                },
            ]),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "t9".into(),
                content: vec![ContentBlock::Text("result".into())],
                is_error: false,
            }]),
            Message::assistant(vec![ContentBlock::Text("later work".into())]),
            Message::user("current request"),
        ];
        let plan = plan_compaction(&messages, 20_000, 3).expect("must plan");
        assert!(
            !plan.retained_tool_suffix.is_empty(),
            "test data is vacuous: the thinking block must sit in the retained suffix"
        );
        let built = build_compacted_messages(&plan, "s").unwrap();
        let surviving: Vec<&ContentBlock> = built
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|b| matches!(b, ContentBlock::Thinking { .. }))
            .collect();
        assert!(
            surviving.is_empty(),
            "被压缩区间的 thinking 必须剥离（凭证已失去对应上下文），仍存活: {surviving:?}"
        );
    }

    #[test]
    fn validator_accepts_summary_assistant_before_tool_use_assistant() {
        // 摘要独立成块后必然出现「assistant(仅摘要) → assistant(tool_use)」，
        // 验证器必须放行这一特例，但继续拒绝其它相邻 assistant。
        let summary_only = vec![
            Message::user("task"),
            Message::assistant(vec![ContentBlock::Text("[对话摘要]\ncheckpoint".into())]),
            Message::assistant(vec![planned_tool_use("t1")]),
            Message::tool_results(vec![planned_tool_result("t1", "result")]),
        ];
        assert!(
            validate_compacted_messages(&summary_only).is_ok(),
            "summary-only assistant followed by a tool_use assistant must be accepted"
        );

        let plain_adjacent = vec![
            Message::user("task"),
            Message::assistant(vec![ContentBlock::Text("plain".into())]),
            Message::assistant(vec![planned_tool_use("t1")]),
            Message::tool_results(vec![planned_tool_result("t1", "result")]),
        ];
        assert!(
            matches!(
                validate_compacted_messages(&plain_adjacent),
                Err(CompactError::InvalidHistory(_))
            ),
            "a non-summary assistant must not be allowed to precede another assistant"
        );
    }

    #[test]
    fn validator_rejects_orphan_results_unmatched_uses_and_adjacent_roles() {
        let orphan = vec![
            Message::user("task"),
            Message::tool_results(vec![planned_tool_result("missing", "result")]),
        ];
        assert!(matches!(
            validate_compacted_messages(&orphan),
            Err(CompactError::InvalidHistory(_))
        ));
        let unmatched = vec![
            Message::user("task"),
            Message::assistant(vec![planned_tool_use("unmatched")]),
        ];
        assert!(matches!(
            validate_compacted_messages(&unmatched),
            Err(CompactError::InvalidHistory(_))
        ));
        assert!(matches!(
            validate_compacted_messages(&[Message::user("one"), Message::user("two")]),
            Err(CompactError::InvalidHistory(_))
        ));
    }

    #[test]
    fn plan_returns_none_when_reconstruction_cannot_shrink_history() {
        assert!(plan_compaction(&[Message::user("task")], 20_000, 12_000).is_none());
    }

    #[tokio::test]
    async fn compact_session_sends_handoff_prompt_and_rebuilds_valid_history() {
        use crate::provider::{ProviderError, ProviderEvent, StopReason};
        use async_trait::async_trait;
        use futures::stream::{BoxStream, StreamExt};

        struct InspectingProvider(std::sync::Mutex<Option<ProviderRequest>>);
        #[async_trait]
        impl Provider for InspectingProvider {
            async fn call_stream(
                &self,
                request: ProviderRequest,
            ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
                *self.0.lock().unwrap() = Some(request);
                Ok(futures::stream::iter(vec![
                    ProviderEvent::TextDelta("checkpoint".into()),
                    // A well-formed response ends with a terminal stop; a
                    // stop-less stream is now an incomplete-response failure.
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ])
                .boxed())
            }
        }

        let mut session = Session::new();
        session.push(Message::user("fix it"));
        session.push(Message::assistant(vec![planned_tool_use("old")]));
        session.push(Message::tool_results(vec![planned_tool_result(
            "old",
            "x".repeat(60_000),
        )]));
        session.push(Message::assistant(vec![planned_tool_use("new")]));
        session.push(Message::tool_results(vec![planned_tool_result(
            "new",
            "new result",
        )]));
        let provider = Arc::new(InspectingProvider(std::sync::Mutex::new(None)));
        let compacted = compact_session(
            &(provider.clone() as Arc<dyn Provider>),
            &AgentConfig::default(),
            &session,
        )
        .await
        .unwrap()
        .expect("must compact");
        let request = provider.0.lock().unwrap().take().expect("summary request");
        assert!(request.system.is_none());
        assert!(request.tools.is_empty());
        assert_eq!(request.messages.len(), 1);
        let prompt = match &request.messages[0].content[0] {
            ContentBlock::Text(text) => text,
            other => panic!("expected summary prompt text, got {other:?}"),
        };
        assert!(prompt.contains("CONTEXT CHECKPOINT"));
        assert!(prompt.contains("8,000"));
        assert!(prompt.contains("当前状态"));
        assert!(prompt.contains("下一步"));
        assert!(validate_compacted_messages(compacted.messages()).is_ok());
        assert!(compacted.len() < session.len());
    }

    #[tokio::test]
    async fn compact_session_returns_none_without_calling_provider_for_no_reduction() {
        use crate::provider::{ProviderError, ProviderEvent};
        use async_trait::async_trait;
        use futures::stream::{BoxStream, StreamExt};

        struct CountingProvider(std::sync::atomic::AtomicUsize);
        #[async_trait]
        impl Provider for CountingProvider {
            async fn call_stream(
                &self,
                _request: ProviderRequest,
            ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(futures::stream::empty().boxed())
            }
        }

        let provider = Arc::new(CountingProvider(std::sync::atomic::AtomicUsize::new(0)));
        let session = Session::new();
        let result = compact_session(
            &(provider.clone() as Arc<dyn Provider>),
            &AgentConfig::default(),
            &session,
        )
        .await;
        assert!(matches!(result, Ok(None)));
        assert_eq!(provider.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn compact_session_with_few_messages_returns_clone() {
        use crate::provider::{ProviderError, ProviderEvent};
        use async_trait::async_trait;
        use futures::stream::{BoxStream, StreamExt};

        struct DummyProvider;
        #[async_trait]
        impl Provider for DummyProvider {
            async fn call_stream(
                &self,
                _req: ProviderRequest,
            ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
                Ok(futures::stream::iter(vec![]).boxed())
            }
        }

        let mut session = Session::new();
        session.push(Message::user("hi"));
        let provider: Arc<dyn Provider> = Arc::new(DummyProvider);
        let config = AgentConfig::default();

        let result = compact_session(&provider, &config, &session).await;
        assert!(matches!(result, Ok(None)));
    }

    #[test]
    fn image_block_estimates_nonzero_tokens() {
        let img = ContentBlock::Image {
            source: crate::message::ImageSource::Base64 {
                media_type: "image/png".into(),
                data: "AAAA".into(),
            },
            detail: crate::message::ImageDetail::High,
            path: None,
        };
        const { assert!(IMAGE_TOKEN_ESTIMATE > 0) };
        assert_eq!(estimate_block_tokens(&img), IMAGE_TOKEN_ESTIMATE);
    }

    #[test]
    fn older_image_unit_is_summarized_when_image_cost_counted() {
        // 最新单元总被保留；本测试锁定"较旧含图单元会在计入图片成本后被挤出"。
        let image_result = |id: &str| {
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: vec![ContentBlock::Image {
                    source: crate::message::ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "AAAA".into(),
                    },
                    detail: crate::message::ImageDetail::High,
                    path: None,
                }],
                is_error: false,
            }])
        };
        let mut messages = vec![Message::user("task")];
        // old：纯文本，约 200 tokens。
        messages.push(Message::assistant(vec![planned_tool_use("old")]));
        messages.push(Message::tool_results(vec![planned_tool_result(
            "old",
            "x".repeat(800),
        )]));
        // new：仅一张图。
        messages.push(Message::assistant(vec![planned_tool_use("new")]));
        messages.push(image_result("new"));

        // 预算 2000：new 估 1844 保留；old(≈200) 会因 1844+200 > 2000 被挤出。
        let compacted = build_compacted_messages(
            &plan_compaction(&messages, 20_000, 2_000).expect("must compact"),
            "summary",
        )
        .unwrap();

        let retained_ids = compacted
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(retained_ids, vec!["new"]);
    }

    #[tokio::test]
    async fn compact_session_clamps_max_tokens_under_shared_context_budget() {
        use crate::provider::{ProviderError, ProviderEvent, StopReason};

        let captured = Arc::new(std::sync::Mutex::new(None::<ProviderRequest>));
        struct CapturingProvider(Arc<std::sync::Mutex<Option<ProviderRequest>>>);
        #[async_trait::async_trait]
        impl Provider for CapturingProvider {
            async fn call_stream(
                &self,
                request: ProviderRequest,
            ) -> Result<futures::stream::BoxStream<'static, ProviderEvent>, ProviderError>
            {
                *self.0.lock().unwrap() = Some(request);
                Ok(Box::pin(futures::stream::iter(vec![
                    ProviderEvent::TextDelta("checkpoint summary".into()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ])))
            }
        }

        let mut session = Session::new();
        for i in 0..8 {
            session.push(Message::user(format!("turn {i}: {}", "alpha ".repeat(40))));
            session.push(Message::assistant(vec![ContentBlock::Text(format!(
                "reply {i}: {}",
                "beta ".repeat(40)
            ))]));
        }

        let provider: Arc<dyn Provider> = Arc::new(CapturingProvider(captured.clone()));
        let config = AgentConfig {
            compact_user_budget_tokens: 200,
            compact_tool_budget_tokens: 0,
            shared_context_budget: Some(4096),
            ..Default::default()
        };

        let result = compact_session(&provider, &config, &session).await.unwrap();
        assert!(result.is_some());
        let req = captured
            .lock()
            .unwrap()
            .take()
            .expect("summary request must be sent");
        let max_tokens = req
            .params
            .max_tokens
            .expect("compact summary must clamp max_tokens under shared_context_budget");
        assert!(
            max_tokens < 4096 && max_tokens >= crate::agent::SHARED_BUDGET_MIN_OUTPUT_TOKENS,
            "unexpected clamped max_tokens: {max_tokens}"
        );
    }
}
