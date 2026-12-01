//! 一轮对话的落盘记录器：TUI driver 与 headless `run` 共用。
//!
//! 抽出来的唯一理由是**避免第二套映射与裁剪规则**。这条链上有三个容易写错
//! 却不显眼的地方，复制一份就等于给未来的漂移开闸：
//!
//! 1. 用户消息必须自己补。`Translator::on_event` 只翻译 agent 侧事件，从不
//!    产出 `Item::UserMessage`（`server.rs` 的 userPrompt 补齐注释同样处理）。
//!    漏了这一步，resume 出来的会话只有回答没有问题。
//! 2. 取消路径不发 `Done`。`agent.rs` 里取消是 `truncate(keep)` → 发
//!    `Cancelled` → `return`，所以落盘必须挂在 stream 结束上，不能挂在 `Done`。
//! 3. `items` 全部落盘，不再按 `messages.len()` 裁剪。`messages`（发给 provider
//!    的转录）与 `items`（用户可见条目）单位不同、绝非 1:1：带思考块的一轮是
//!    2 条 message 对 3 条 item，触发 auto-compact 后净增甚至为 0。用净增裁剪
//!    会静默吃掉最终回答、工具调用与思考块。落盘口径与 `app-server` 的
//!    `persist_and_finish_turn` 一致：补一条 `UserMessage`，再原样追加本轮
//!    `Translator` 产出的全部已完成条目。取消轮里未配对的 `tool_use` 由
//!    `agent.rs` 的 `safe_cancel_truncate_len` 从 `messages` 裁掉，以保证下一次
//!    请求对 provider 合法——那是**消息**的裁剪，与这里的 **items** 无关。

use yi_agent_app_server::protocol::{Item, Notification};
use yi_agent_app_server::thread_store::TurnUsage;
use yi_agent_app_server::translate::Translator;

/// 收集一轮的 items 与用量，结束时拼成可落盘的一轮。
pub struct TurnLog {
    translator: Option<Translator>,
    items: Vec<Item>,
    /// 本轮最后一次请求的用量。
    usage: Option<TurnUsage>,
    /// 含历史在内的累计用量。`None` 表示这轮没有出现用量事件。
    usage_total: Option<TurnUsage>,
}

impl TurnLog {
    /// `translator` 为 `None` 时整轮不落盘（会话存储不可用），
    /// 事件仍会被消费，只是不产生 items。
    pub fn new(translator: Option<Translator>) -> Self {
        Self {
            translator,
            items: Vec::new(),
            usage: None,
            usage_total: None,
        }
    }

    /// 每轮开始时调用。`turn_id` 必须是新的：`alloc_item_id` 依赖它，
    /// 空串或复用会让 item id 跨轮重复，而 `partial_is_committed` 正是靠
    /// 首个 item id 判断「这轮是否已落盘」。
    pub fn begin_turn(&mut self) {
        let Some(t) = self.translator.as_mut() else {
            return;
        };
        t.set_turn(format!("turn-{}", uuid::Uuid::new_v4()));
        self.items.clear();
        self.usage = None;
        self.usage_total = None;
    }

    /// `/clear` 后把累计归零：否则清空对话后状态栏仍显示旧总数，
    /// 用户会以为清空没生效。app-server 在同一位置调 `reset_totals`。
    pub fn reset_totals(&mut self) {
        if let Some(t) = self.translator.as_mut() {
            let _ = t.reset_totals();
        }
    }

    /// 喂一个事件。**取消轮也必须喂**：那轮的内容只是被裁剪，不是不该存在。
    pub fn feed(&mut self, event: yi_agent_core::AgentEvent) {
        let Some(t) = self.translator.as_mut() else {
            return;
        };
        for notification in t.on_event(event) {
            match notification {
                Notification::ItemCompleted { item, .. } => self.items.push(item),
                Notification::TokenUsage {
                    model,
                    input_tokens,
                    output_tokens,
                    cache_creation_input_tokens,
                    cache_read_input_tokens,
                    prompt_total_tokens,
                    ..
                } => {
                    self.usage = Some(TurnUsage {
                        model: model.clone(),
                        input_tokens,
                        output_tokens,
                        cache_creation_input_tokens,
                        cache_read_input_tokens,
                        prompt_total_tokens: Some(prompt_total_tokens),
                    });
                    let totals = t.turn_totals();
                    self.usage_total = Some(TurnUsage {
                        model,
                        input_tokens: yi_agent_app_server::server::saturate_u32(
                            totals.input_tokens,
                        ),
                        output_tokens: yi_agent_app_server::server::saturate_u32(
                            totals.output_tokens,
                        ),
                        cache_creation_input_tokens: yi_agent_app_server::server::saturate_u32(
                            totals.cache_creation_input_tokens,
                        ),
                        cache_read_input_tokens: yi_agent_app_server::server::saturate_u32(
                            totals.cache_read_input_tokens,
                        ),
                        // 累计行不是单次请求口径，不写派生值。
                        prompt_total_tokens: None,
                    });
                }
                _ => {}
            }
        }
    }

    /// 把本轮拼成可落盘的一轮：`(items, usage, usage_total)`。
    ///
    /// 与 `app-server` 的 `persist_and_finish_turn` 同口径：补一条 `UserMessage`，
    /// 再原样追加本轮 `Translator` 产出的**全部**已完成条目。**不按
    /// `messages.len()` 裁剪**——两者单位不同（思考块、多工具调用、auto-compact
    /// 都会让条目数远多于消息净增），裁剪只会静默丢掉用户已经看到的内容。
    ///
    /// 返回 `None` 表示没有会话存储，调用方不必落盘。
    pub fn finish(
        &self,
        prompt: &str,
        has_store: bool,
    ) -> Option<(Vec<Item>, Option<TurnUsage>, Option<TurnUsage>)> {
        if !has_store {
            return None;
        }

        // 用户消息自己补：translator 不产出它。
        let mut items: Vec<Item> = Vec::with_capacity(self.items.len() + 1);
        items.push(Item::UserMessage {
            id: format!("user-{}", uuid::Uuid::new_v4()),
            text: prompt.to_string(),
            attachments: Vec::new(),
            images: Vec::new(),
        });
        items.extend(self.items.iter().cloned());

        Some((items, self.usage.clone(), self.usage_total.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yi_agent_app_server::thread_store::UsageTotals;

    fn log_with_translator() -> TurnLog {
        TurnLog::new(Some(Translator::new(
            "thread-t".into(),
            UsageTotals::default(),
        )))
    }

    #[test]
    fn finish_always_writes_the_user_message() {
        let mut log = log_with_translator();
        log.begin_turn();
        let out = log.finish("你好", true).expect("有 store 就该落盘");
        assert_eq!(out.0.len(), 1);
        assert!(matches!(
            &out.0[0],
            Item::UserMessage { text, .. } if text == "你好"
        ));
    }

    #[test]
    fn finish_keeps_thinking_and_final_answer_without_message_count_trimming() {
        let mut log = log_with_translator();
        log.begin_turn();
        // `Item::Thinking` 由块级 `ThinkingBlock` 产出（`ReasoningDelta` 只走
        // 展示通道，不落 item）；这里喂真实事件链而不是手搓 `log.items`，
        // 才能钉住「thinking + 回答恰好 2 条消息但 3 条 item」这个原缺陷。
        log.feed(yi_agent_core::AgentEvent::ThinkingBlock {
            text: "先想一步".into(),
            token: yi_agent_core::ThinkingToken::None,
        });
        log.feed(yi_agent_core::AgentEvent::AssistantText("最终回答".into()));
        log.feed(yi_agent_core::AgentEvent::Done {
            reason: yi_agent_core::DoneReason::EndTurn,
        });

        let (items, _, _) = log.finish("问题", true).expect("有 store 必须落盘");
        assert_eq!(
            items.len(),
            3,
            "UserMessage + Thinking + AgentMessage 必须全部保留"
        );
        assert!(matches!(&items[0], Item::UserMessage { text, .. } if text == "问题"));
        assert!(matches!(&items[1], Item::Thinking { text, .. } if text == "先想一步"));
        assert!(matches!(&items[2], Item::AgentMessage { text, .. } if text == "最终回答"));
    }

    #[test]
    fn finish_keeps_all_tool_calls_and_answer_in_multi_tool_turn() {
        let mut log = log_with_translator();
        log.begin_turn();
        for idx in 1..=3 {
            let call_id = format!("call-{idx}");
            log.feed(yi_agent_core::AgentEvent::ToolCall {
                id: call_id.clone(),
                name: "read".into(),
                input: serde_json::json!({"path": format!("f{idx}.rs")}),
            });
            log.feed(yi_agent_core::AgentEvent::ToolResult {
                id: call_id,
                result: yi_agent_core::ToolResult {
                    content: vec![yi_agent_core::ContentBlock::Text(format!("ok-{idx}"))],
                    is_error: false,
                },
            });
        }
        log.feed(yi_agent_core::AgentEvent::AssistantText("汇总完成".into()));
        log.feed(yi_agent_core::AgentEvent::Done {
            reason: yi_agent_core::DoneReason::EndTurn,
        });

        let (items, _, _) = log.finish("读三个文件", true).unwrap();
        // 1 UserMessage + 3 ToolCall + 1 AgentMessage = 5
        assert_eq!(items.len(), 5);
        assert!(matches!(&items[4], Item::AgentMessage { text, .. } if text == "汇总完成"));
    }

    #[test]
    fn finish_keeps_closed_items_on_cancelled_turn() {
        let mut log = log_with_translator();
        log.begin_turn();
        log.feed(yi_agent_core::AgentEvent::AssistantText(
            "已输出一半".into(),
        ));
        log.feed(yi_agent_core::AgentEvent::ToolCall {
            id: "call-1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command": "sleep 10"}),
        });
        log.feed(yi_agent_core::AgentEvent::Cancelled);

        let (items, _, _) = log.finish("跑命令", true).unwrap();
        assert_eq!(
            items.len(),
            3,
            "UserMessage + AgentMessage + 已关闭的 ToolCall"
        );
        assert!(matches!(&items[1], Item::AgentMessage { text, .. } if text == "已输出一半"));
        assert!(matches!(
            &items[2],
            Item::ToolCall {
                status: yi_agent_app_server::protocol::ToolStatus::Failed,
                ..
            }
        ));
    }

    #[test]
    fn finish_without_a_store_returns_none() {
        let mut log = log_with_translator();
        log.begin_turn();
        assert!(log.finish("x", false).is_none());
    }

    /// auto-compact 塌缩了上下文（`messages` 净增为 0）时，本轮 items 仍必须
    /// 完整落盘——这正是「按 `messages.len()` 裁剪」会整轮丢内容的场景。
    #[test]
    fn finish_keeps_items_when_messages_did_not_grow() {
        let mut log = log_with_translator();
        log.begin_turn();
        log.items = vec![Item::AgentMessage {
            id: "a1".into(),
            text: "压缩后仍然说过的回答".into(),
        }];
        let out = log.finish("问", true).unwrap();
        assert_eq!(out.0.len(), 2, "1 UserMessage + 1 AgentMessage 全部保留");
    }
}
