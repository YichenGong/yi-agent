//! 把落盘的 `Item` 还原成 TUI 的 `HistoryCell`。
//!
//! 没有这一层，`resume` 之后上下文是对的、屏幕却是空的——用户会以为历史丢了。

use yi_agent_app_server::protocol::{Item, ToolStatus};

use crate::tui::cell::{CallState, HistoryCell};
use crate::tui::history::REDACTED_THINKING_PLACEHOLDER;

/// 按顺序把 items 摊平成可渲染的 cells。
///
/// 一个 `ToolCall` 会产出两个 cell（调用 + 结果），与实时渲染的形态一致。
/// 不插 `Separator`：分隔线只在 turn 边界由实时路径插入，这里再插会让重开
/// 一次会话就多出一堆横线。**例外**是中途追加：实时路径
/// （`history.rs` 的 `InterjectionAccepted`）本来就把它渲染成
/// `Separator { label: "追加: ..." }`，回放必须逐字一致，否则同一个会话
/// 重开后换了个形态。
pub fn items_to_cells(items: &[Item]) -> Vec<HistoryCell> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Item::UserMessage { text, .. } => {
                out.push(HistoryCell::UserMessage { text: text.clone() });
            }
            Item::UserInterjection { text, .. } => {
                // 与 `history.rs` 的 `InterjectionAccepted` 分支逐字一致。
                out.push(HistoryCell::Separator {
                    label: Some(format!("追加: {text}")),
                });
            }
            Item::AgentMessage { text, .. } => {
                out.push(HistoryCell::AssistantMessage {
                    markdown: text.clone(),
                });
            }
            Item::ToolCall {
                id,
                call_id,
                name,
                input,
                status,
                result,
                ..
            } => {
                // `ToolStatus` 与 `CallState` 不同名：Completed -> Success。
                // 写成 Completed -> Failed 会让所有历史工具调用变红。
                let state = match status {
                    ToolStatus::Running => CallState::Running,
                    ToolStatus::Completed => CallState::Success,
                    ToolStatus::Failed => CallState::Failed,
                };
                // 实时路径按 provider 的 `call_id` 建卡片、按它匹配结果行
                // （`history.rs` 的 `ToolCall` / `ToolResult`）。回放用 `id`
                // 会得到一套对不上的 key；老日志没有 `call_id`（空串）时才回退。
                let cell_id = if call_id.is_empty() {
                    id.clone()
                } else {
                    call_id.clone()
                };
                out.push(HistoryCell::ToolCall {
                    id: cell_id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                    state,
                    expanded: false,
                });
                let (result_text, is_error) = match status {
                    ToolStatus::Completed => (result.clone().unwrap_or_default(), false),
                    ToolStatus::Failed => (
                        result.clone().unwrap_or_else(|| "(无输出)".to_string()),
                        true,
                    ),
                    // 崩溃残留：永远停在 Running，不给说明会像卡死。
                    ToolStatus::Running => ("中断".to_string(), false),
                };
                out.push(HistoryCell::ToolResult {
                    id: cell_id,
                    result_text,
                    is_error,
                    expanded: false,
                });
            }
            Item::Thinking { text, redacted, .. } => {
                // redacted / omitted 时 text 是空串：与实时路径
                // （`history.rs` 的 `ThinkingBlock`）一致地落一块折叠态占位，
                // 而不是让思考块整块消失。
                let body = if *redacted || text.is_empty() {
                    REDACTED_THINKING_PLACEHOLDER.to_string()
                } else {
                    text.clone()
                };
                out.push(HistoryCell::Reasoning {
                    text: body,
                    expanded: false,
                });
            }
        }
    }
    out
}

// `mark_interrupted_tools` 不再使用：`ToolStatus::Failed && result == None`
// 也会由正常失败的 `ToolTimeout` / `ToolExit` 产出，整表改写会误伤早期轮次；
// 且 Ctrl+C 取消轮的开放工具由 `TurnLog::feed` 在 `AgentEvent::Cancelled`
// 分支直接记为 `ToolStatus::Running`（只动本轮被取消关掉的条目），从而
// 正常回放 `items_to_cells` 就能把它们准确渲染成「中断」。
/// 组装 resume / fork 的回放 cell，并在上一轮是崩溃残留时追加中断分隔线。
///
/// 崩溃残留有两个来源，缺一不可：
/// - `promoted_partial`：本次打开确实升格了一轮崩溃残留。升格会清掉
///   `.partial.json`，回放的 `pending_turn` 因此恒为 false——只看它标记会消失。
/// - `pending_turn`：升格失败时 `load` 仍会合流 partial，此时只能靠它。
pub fn resume_cells(
    items: &[Item],
    promoted_partial: bool,
    pending_turn: bool,
) -> Vec<HistoryCell> {
    let mut cells = items_to_cells(items);
    if promoted_partial || pending_turn {
        cells.push(HistoryCell::Separator {
            label: Some("上一轮已中断".into()),
        });
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::cell::{CallState, HistoryCell};
    use yi_agent_app_server::protocol::ToolStatus;

    fn user(text: &str) -> Item {
        Item::UserMessage {
            id: "u".into(),
            text: text.into(),
            attachments: Vec::new(),
            images: Vec::new(),
            links: Vec::new(),
            quotes: Vec::new(),
        }
    }

    fn tool(status: ToolStatus, result: Option<&str>) -> Item {
        tool_with_ids("t", "c", status, result)
    }

    fn tool_with_ids(id: &str, call_id: &str, status: ToolStatus, result: Option<&str>) -> Item {
        Item::ToolCall {
            id: id.into(),
            call_id: call_id.into(),
            name: "bash".into(),
            input: serde_json::json!({ "cmd": "ls" }),
            status,
            result: result.map(str::to_string),
            images: Vec::new(),
            truncated: false,
            generating_tokens: None,
        }
    }

    #[test]
    fn user_message_maps_to_user_cell() {
        let cells = items_to_cells(&[user("hi")]);
        assert_eq!(cells.len(), 1);
        assert!(matches!(&cells[0], HistoryCell::UserMessage { text } if text == "hi"));
    }

    #[test]
    fn completed_tool_call_maps_to_success_not_failed() {
        let cells = items_to_cells(&[tool(ToolStatus::Completed, Some("ok"))]);
        // ToolCall + ToolResult
        assert_eq!(cells.len(), 2);
        assert!(
            matches!(
                &cells[0],
                HistoryCell::ToolCall {
                    state: CallState::Success,
                    ..
                }
            ),
            "Completed 必须映射成 Success；写成 Failed 会让所有历史工具调用变红"
        );
        assert!(matches!(
            &cells[1],
            HistoryCell::ToolResult {
                is_error: false,
                ..
            }
        ));
    }

    #[test]
    fn running_tool_call_reads_as_interrupted() {
        let cells = items_to_cells(&[tool(ToolStatus::Running, None)]);
        assert!(matches!(
            &cells[0],
            HistoryCell::ToolCall {
                state: CallState::Running,
                ..
            }
        ));
        match &cells[1] {
            HistoryCell::ToolResult {
                result_text,
                is_error,
                ..
            } => {
                assert_eq!(result_text, "中断");
                assert!(!is_error, "中断不是错误");
            }
            other => panic!("期望 ToolResult，实际 {other:?}"),
        }
    }

    #[test]
    fn failed_tool_call_without_output_is_marked() {
        let cells = items_to_cells(&[tool(ToolStatus::Failed, None)]);
        assert!(matches!(
            &cells[0],
            HistoryCell::ToolCall {
                state: CallState::Failed,
                ..
            }
        ));
        match &cells[1] {
            HistoryCell::ToolResult {
                result_text,
                is_error,
                ..
            } => {
                assert_eq!(result_text, "(无输出)");
                assert!(is_error);
            }
            other => panic!("期望 ToolResult，实际 {other:?}"),
        }
    }

    #[test]
    fn redacted_thinking_replay_matches_live_history_cell_verbatim() {
        // 同一条加密思考块：实时路径与回放路径必须产出逐字相同的折叠态占位 cell，
        // 否则同一个会话重开后换了个形态。
        let mut live = crate::tui::history::HistoryState::new();
        live.push_event(
            yi_agent_core::AgentEvent::ThinkingBlock {
                text: String::new(),
                token: yi_agent_core::ThinkingToken::Redacted("enc".into()),
            },
            80,
        );
        let replayed = items_to_cells(&[Item::Thinking {
            id: "t1".into(),
            text: String::new(),
            redacted: true,
        }]);
        assert_eq!(live.cells.len(), 1, "实时路径必须先产出占位块");
        assert_eq!(replayed.len(), 1, "回放路径必须先产出占位块");
        let (
            HistoryCell::Reasoning {
                text: live_text,
                expanded: live_expanded,
            },
            HistoryCell::Reasoning {
                text: replay_text,
                expanded: replay_expanded,
            },
        ) = (&live.cells[0], &replayed[0])
        else {
            panic!(
                "两条路径都必须产出 Reasoning，实际 live={:?} replay={:?}",
                live.cells[0], replayed[0]
            );
        };
        assert_eq!(live_text, replay_text, "占位文案必须逐字相同");
        assert_eq!(live_expanded, replay_expanded, "折叠态必须相同");
        assert!(!*live_expanded, "占位块默认折叠");
    }

    #[test]
    fn redacted_thinking_pushes_collapsed_placeholder() {
        let item = Item::Thinking {
            id: "th".into(),
            text: String::new(),
            redacted: true,
        };
        let cells = items_to_cells(&[item]);
        assert_eq!(
            cells.len(),
            1,
            "redacted 思考块必须有占位块，而不是整块消失"
        );
        match &cells[0] {
            HistoryCell::Reasoning { text, expanded } => {
                assert_eq!(text, "（思考内容已加密或省略）");
                assert!(!*expanded, "占位块默认折叠");
            }
            other => panic!("期望 Reasoning 占位块，实际 {other:?}"),
        }
    }

    #[test]
    fn empty_non_redacted_thinking_also_pushes_placeholder() {
        // `display: "omitted"` 的块 text 为空但 redacted=false，同样要占位。
        let item = Item::Thinking {
            id: "th".into(),
            text: String::new(),
            redacted: false,
        };
        let cells = items_to_cells(&[item]);
        assert!(
            matches!(
                &cells[0],
                HistoryCell::Reasoning { text, expanded: false }
                    if text == "（思考内容已加密或省略）"
            ),
            "空文本 Thinking 也必须回放成占位块，实际 {cells:?}"
        );
    }

    #[test]
    fn agent_message_and_interjection_are_distinguished_from_plain_user() {
        let cells = items_to_cells(&[
            Item::AgentMessage {
                id: "a".into(),
                text: "answer".into(),
            },
            Item::UserInterjection {
                id: "i".into(),
                text: "mid-turn".into(),
                attachments: Vec::new(),
                images: Vec::new(),
                links: Vec::new(),
                quotes: Vec::new(),
            },
        ]);
        assert_eq!(cells.len(), 2);
        assert!(
            matches!(&cells[0], HistoryCell::AssistantMessage { markdown } if markdown == "answer")
        );
        // 中途插话在实时路径里是 Separator("追加: ...")，回放必须逐字一致；
        // 渲染成用户气泡会让重开一次会话就换了个形态。
        match &cells[1] {
            HistoryCell::Separator { label } => {
                assert_eq!(
                    label.as_deref(),
                    Some("追加: mid-turn"),
                    "回放必须与实时路径 `InterjectionAccepted` 的标签逐字一致"
                );
            }
            other => panic!("中途追加必须回放成 Separator，实际 {other:?}"),
        }
    }

    #[test]
    fn tool_call_replay_prefers_call_id_and_falls_back_to_item_id() {
        // provider 的 call_id 非空：ToolCall / ToolResult 的 id 都必须用它，
        // 否则回放出的卡片与实时路径按 call_id 匹配的结果行对不上。
        let cells = items_to_cells(&[tool_with_ids(
            "item-1",
            "call-xyz",
            ToolStatus::Completed,
            Some("ok"),
        )]);
        assert_eq!(cells.len(), 2);
        assert!(
            matches!(&cells[0], HistoryCell::ToolCall { id, .. } if id == "call-xyz"),
            "ToolCall.id 必须优先使用 call_id"
        );
        assert!(
            matches!(&cells[1], HistoryCell::ToolResult { id, .. } if id == "call-xyz"),
            "ToolResult.id 必须优先使用 call_id，且与 ToolCall.id 相同"
        );

        // 老日志没有 call_id（空串）：回退到 item id。
        let cells = items_to_cells(&[tool_with_ids(
            "item-2",
            "",
            ToolStatus::Completed,
            Some("ok"),
        )]);
        assert_eq!(cells.len(), 2);
        assert!(
            matches!(&cells[0], HistoryCell::ToolCall { id, .. } if id == "item-2"),
            "call_id 为空时必须回退到 item id"
        );
        assert!(
            matches!(&cells[1], HistoryCell::ToolResult { id, .. } if id == "item-2"),
            "ToolResult.id 的回退规则必须与 ToolCall.id 一致"
        );
    }

    #[test]
    fn completed_tool_call_without_result_yields_empty_text_not_error() {
        let cells = items_to_cells(&[tool(ToolStatus::Completed, None)]);
        match &cells[1] {
            HistoryCell::ToolResult {
                result_text,
                is_error,
                ..
            } => {
                assert_eq!(result_text, "");
                assert!(!is_error, "Completed 没有 result 不等于失败");
            }
            other => panic!("期望 ToolResult，实际 {other:?}"),
        }
    }

    #[test]
    fn empty_items_yield_no_cells() {
        assert!(items_to_cells(&[]).is_empty());
    }

    #[test]
    fn thinking_is_folded_by_default() {
        let item = Item::Thinking {
            id: "th".into(),
            text: "reasoning".into(),
            redacted: false,
        };
        let cells = items_to_cells(&[item]);
        assert!(matches!(
            &cells[0],
            HistoryCell::Reasoning {
                expanded: false,
                ..
            }
        ));
    }

    #[test]
    fn promoted_partial_marks_interrupted_even_when_pending_turn_is_false() {
        // 真实 resume 形态：升格成功清掉了 partial，`pending_turn` 是 false，
        // 但那一轮确实是崩溃残留，必须留下「上一轮已中断」分隔线；
        // 且早期轮次里无输出的真失败（例如 ToolTimeout / ToolExit）不得被误改成中断。
        let items = vec![
            user("hi"),
            tool_with_ids("t1", "c1", ToolStatus::Running, None),
            tool_with_ids("t2", "c2", ToolStatus::Failed, None),
            tool_with_ids("t3", "c3", ToolStatus::Failed, Some("boom")),
        ];
        let cells = resume_cells(&items, true, false);

        assert!(
            matches!(
                &cells[1],
                HistoryCell::ToolCall {
                    state: CallState::Running,
                    ..
                }
            ),
            "以 Running 落盘的中断工具必须回放成 Running"
        );
        assert!(
            matches!(
                &cells[3],
                HistoryCell::ToolCall {
                    state: CallState::Failed,
                    ..
                }
            ),
            "历史轮里无输出的 Failed 不得因后续轮次崩溃而被误改成 Running"
        );
        assert!(
            matches!(
                &cells[5],
                HistoryCell::ToolCall {
                    state: CallState::Failed,
                    ..
                }
            ),
            "带结果的真失败必须保持 Failed"
        );
        assert!(
            matches!(cells.last(), Some(HistoryCell::Separator { label: Some(l) }) if l == "上一轮已中断"),
            "升格过崩溃残留就必须有中断分隔线"
        );
    }

    #[test]
    fn no_interruption_leaves_cells_untouched() {
        let items = vec![user("hi")];
        let cells = resume_cells(&items, false, false);
        assert_eq!(cells.len(), 1);
        assert!(matches!(&cells[0], HistoryCell::UserMessage { .. }));
    }

    #[test]
    fn pending_turn_alone_still_marks_interrupted() {
        // 升格失败但 `load` 合流了 partial 的兜底路径。
        let items = vec![user("hi")];
        let cells = resume_cells(&items, false, true);
        assert!(
            matches!(cells.last(), Some(HistoryCell::Separator { label: Some(l) }) if l == "上一轮已中断")
        );
    }
}
