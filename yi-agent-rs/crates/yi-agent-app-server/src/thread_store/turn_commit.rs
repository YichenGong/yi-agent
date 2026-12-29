//! 一轮落盘记录的统一组装与 `/clear` 清理入口。
//!
//! 这两件事原本在 `app-server`（`server/turn/persist.rs`、
//! `server/turn/command.rs`）与 CLI（`yi-agent/src/turn_log.rs`、
//! `yi-agent/src/session_store.rs`）各写一份，已漂移出真实缺陷（CLI 漏
//! `repair_unpaired_tool_uses` 与 `set_last_item_id(.., None)`）。这里把
//! 组装/清理顺序收成唯一真源，且**不依赖** RPC / tokio / Broadcaster，
//! CLI 可直接调用。

use super::*;
use crate::protocol::{Attachment, ImageRef, InlineLink, Item, TextQuote};

/// 本轮开头的用户提问：由落盘方补成 `Item::UserMessage`。
///
/// 基线 server / Translator 都不产出 `UserMessage`，漏了它 resume 出来的会话
/// 只有回答没有问题。
pub struct OpeningUserPrompt<'a> {
    /// 生成的 `Item::UserMessage.id`（例如 `user-<turn_id>` 或 `user-<uuid>`）。
    pub item_id: String,
    pub text: &'a str,
    pub attachments: Vec<Attachment>,
    pub images: Vec<ImageRef>,
    pub links: Vec<InlineLink>,
    pub quotes: Vec<TextQuote>,
}

/// 组装一条 `TurnLine::Turn` 所需的全部输入。
pub struct TurnRecordInput<'a> {
    pub opening_user: Option<OpeningUserPrompt<'a>>,
    pub completed_items: Vec<Item>,
    pub messages: Vec<yi_agent_core::Message>,
    pub preserve_thinking: bool,
    pub usage: Option<TurnUsage>,
    pub usage_total: Option<TurnUsage>,
    pub turn_id: Option<String>,
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub duration_ms: Option<u64>,
}

/// `prepare_turn_record` 的产物：可直接落盘的轮次记录，以及修复计数。
pub struct PreparedTurnRecord {
    pub record: TurnLine,
    pub repaired_unpaired_tool_uses: usize,
}

/// 按统一口径组装一条轮次记录。
///
/// 行为与 `server/turn/persist.rs` 原件逐项对齐：
/// 1. 若有 `opening_user`，在队首插入 `Item::UserMessage` 再追加 `completed_items`；
/// 2. 对 `messages` 调 `repair_unpaired_tool_uses` 修复悬空 `tool_use`；
/// 3. `!preserve_thinking` 时对落盘副本 `strip_thinking`（会话本体不受影响）；
/// 4. 拼成 `TurnLine::Turn`。
pub fn prepare_turn_record(input: TurnRecordInput<'_>) -> PreparedTurnRecord {
    let TurnRecordInput {
        opening_user,
        completed_items,
        messages,
        preserve_thinking,
        usage,
        usage_total,
        turn_id,
        started_at,
        completed_at,
        duration_ms,
    } = input;

    let mut items = Vec::with_capacity(completed_items.len() + 1);
    if let Some(prompt) = opening_user {
        items.push(Item::UserMessage {
            id: prompt.item_id,
            text: prompt.text.to_string(),
            attachments: prompt.attachments,
            images: prompt.images,
            links: prompt.links,
            quotes: prompt.quotes,
        });
    }
    items.extend(completed_items);

    // 落盘副本：关闭跨轮保留（`preserve_thinking == false`）时剥离思考块，使磁盘
    // 与「已放弃跨轮保留」的会话状态一致——否则每轮追加的日志行仍携带刚产出的
    // 凭证，重开会话即「复活」（spec §4.1/§7.4）。
    let (repaired_messages, repaired_unpaired_tool_uses) =
        yi_agent_core::repair_unpaired_tool_uses(messages);
    let persisted_messages = if preserve_thinking {
        repaired_messages
    } else {
        yi_agent_core::strip_thinking(&repaired_messages)
    };

    let record = TurnLine::Turn {
        items,
        usage,
        usage_total,
        messages: persisted_messages,
        turn_id,
        started_at,
        completed_at,
        duration_ms,
    };
    PreparedTurnRecord {
        record,
        repaired_unpaired_tool_uses,
    }
}

/// `/clear` 清理结果：`truncate` 本身失败时直接返回 `Err`；
/// `truncate` 成功后，`content_epoch` 与 `last_item_id` 的元信息收尾结果分别回报，
/// 由调用方决定是记日志继续（app-server 现有容错语义）还是向上传播（CLI）。
pub struct ClearHistoryMetaReport {
    pub bump_epoch_error: Option<std::io::Error>,
    pub clear_last_item_id_error: Option<std::io::Error>,
}

impl ThreadStore {
    /// `/clear` 的统一持久化清理：`truncate` → `bump_content_epoch` →
    /// `set_last_item_id(thread_id, None)`，三步顺序固定在单一真源。
    ///
    /// `set_last_item_id` 必须清：清空后游标还指着已被删除的 item id，
    /// `thread/listAll` 会继续报陈旧游标。
    pub fn clear_history(&self, thread_id: &str) -> std::io::Result<ClearHistoryMetaReport> {
        self.truncate(thread_id)?;
        let bump_epoch_error = self.bump_content_epoch(thread_id).err();
        let clear_last_item_id_error = self.set_last_item_id(thread_id, None).err();
        Ok(ClearHistoryMetaReport {
            bump_epoch_error,
            clear_last_item_id_error,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use yi_agent_core::{ContentBlock, Message, Role};

    fn meta(id: &str) -> ThreadMeta {
        ThreadMeta {
            thread_id: id.into(),
            cwd: "/tmp".into(),
            model: "m".into(),
            created_at: 1,
            updated_at: 1,
            title: None,
            permission_mode: ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        }
    }

    fn base_input(messages: Vec<Message>) -> TurnRecordInput<'static> {
        TurnRecordInput {
            opening_user: None,
            completed_items: Vec::new(),
            messages,
            preserve_thinking: true,
            usage: None,
            usage_total: None,
            turn_id: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
        }
    }

    #[test]
    fn prepare_turn_record_prepends_opening_user_and_keeps_completed_items() {
        let completed = vec![
            Item::AgentMessage {
                id: "a1".into(),
                text: "回答".into(),
            },
            Item::AgentMessage {
                id: "a2".into(),
                text: "补充".into(),
            },
        ];
        let mut input = base_input(Vec::new());
        input.opening_user = Some(OpeningUserPrompt {
            item_id: "user-t1".into(),
            text: "问题",
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        });
        input.completed_items = completed.clone();

        let prepared = prepare_turn_record(input);
        let TurnLine::Turn { items, .. } = prepared.record;
        assert_eq!(items.len(), 3, "1 UserMessage + 2 completed_items");
        assert!(matches!(
            &items[0],
            Item::UserMessage { id, text, .. } if id == "user-t1" && text == "问题"
        ));
        assert!(matches!(&items[1], Item::AgentMessage { id, .. } if id == "a1"));
        assert!(matches!(&items[2], Item::AgentMessage { id, .. } if id == "a2"));
    }

    #[test]
    fn prepare_turn_record_repairs_unpaired_tool_use_and_reports_count() {
        // 一条 assistant 的 tool_use 后没有配对的 tool_result → 修复 1 处。
        let messages = vec![
            Message::user("跑工具"),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "c1".into(),
                    name: "bash".into(),
                    input: serde_json::json!({"command": "ls"}),
                }],
            },
        ];
        let prepared = prepare_turn_record(base_input(messages));
        assert_eq!(prepared.repaired_unpaired_tool_uses, 1);
        let TurnLine::Turn { messages, .. } = prepared.record;
        let has_synthetic = messages.iter().any(|m| {
            m.role == Role::Tool
                && m.content.iter().any(|b| {
                    matches!(
                        b,
                        ContentBlock::ToolResult { tool_use_id, is_error: true, .. }
                            if tool_use_id == "c1"
                    )
                })
        });
        assert!(has_synthetic, "未配对的 tool_use 必须被补上合成结果");
    }

    #[test]
    fn prepare_turn_record_strips_thinking_only_when_not_preserving() {
        let messages = vec![
            Message::user("问"),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Thinking {
                        text: "想".into(),
                        token: yi_agent_core::ThinkingToken::None,
                    },
                    ContentBlock::Text("答".into()),
                ],
            },
        ];

        let mut stripped_input = base_input(messages.clone());
        stripped_input.preserve_thinking = false;
        let stripped = prepare_turn_record(stripped_input);
        let TurnLine::Turn { messages: out, .. } = stripped.record;
        assert!(
            out.iter().all(|m| !m
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::Thinking { .. }))),
            "preserve_thinking == false 必须剥离 thinking 块"
        );

        let mut kept_input = base_input(messages);
        kept_input.preserve_thinking = true;
        let kept = prepare_turn_record(kept_input);
        let TurnLine::Turn { messages: out, .. } = kept.record;
        assert!(
            out.iter().any(|m| m
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::Thinking { .. }))),
            "preserve_thinking == true 必须原样保留 thinking 块"
        );
    }

    #[test]
    fn clear_history_truncates_bumps_epoch_and_clears_last_item_id() {
        let dir = TempDir::new().unwrap();
        let store = ThreadStore::new(dir.path());
        store.create(&meta("thread-a")).unwrap();
        let prepared = prepare_turn_record(TurnRecordInput {
            opening_user: Some(OpeningUserPrompt {
                item_id: "user-t1".into(),
                text: "hi",
                attachments: Vec::new(),
                images: Vec::new(),
                links: Vec::new(),
                quotes: Vec::new(),
            }),
            completed_items: Vec::new(),
            messages: vec![Message::user("hi")],
            preserve_thinking: true,
            usage: None,
            usage_total: None,
            turn_id: Some("t1".into()),
            started_at: None,
            completed_at: None,
            duration_ms: None,
        });
        store.append_turn("thread-a", &prepared.record).unwrap();
        store.set_last_item_id("thread-a", Some("a1")).unwrap();

        let report = store.clear_history("thread-a").unwrap();
        assert!(report.bump_epoch_error.is_none());
        assert!(report.clear_last_item_id_error.is_none());

        let loaded = store.load("thread-a").unwrap().expect("thread must load");
        assert!(loaded.items.is_empty(), "truncate 后 items 必须为空");
        assert!(loaded.messages.is_empty(), "truncate 后 messages 必须为空");
        assert_eq!(loaded.meta.content_epoch, 1, "content_epoch 必须递增");
        assert!(
            loaded.meta.last_item_id.is_none(),
            "last_item_id 必须被清为 None"
        );
    }
}
