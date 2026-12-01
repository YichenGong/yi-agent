//! 把落盘的 `Item` 还原成 TUI 的 `HistoryCell`。
//!
//! 没有这一层，`resume` 之后上下文是对的、屏幕却是空的——用户会以为历史丢了。

use yi_agent_app_server::protocol::{Item, ToolStatus};

use crate::tui::cell::{CallState, HistoryCell};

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
                // redacted 时 text 是空串；硬映射会渲染出一条空白折叠块。
                if *redacted || text.is_empty() {
                    continue;
                }
                out.push(HistoryCell::Reasoning {
                    text: text.clone(),
                    expanded: false,
                });
            }
        }
    }
    out
}

/// 把「上一轮被中断时仍开着、因此被 `Translator` 收尾成 `Failed`」的工具卡
/// 改回 `Running` + 「中断」，让回放与实时路径一致。
///
/// 取消轮里 `Translator::finish_turn` 会把仍打开的工具一律置 `ToolStatus::Failed`
/// 且 `result: None`（`translate.rs` 的 `finalize_open_tools`）。若不修正，回放会把
/// 它们渲染成红色的「失败 + (无输出)」卡——用户会以为工具真报错了。实时路径对
/// 取消只追加一条 `Interrupted` 分隔线，工具卡停在 `Running`；回放必须同形。
///
/// 判据刻意收窄成 `Failed && result == None`：真正的工具失败也走 `Failed`，但
/// 一定带 `Some(rendered)` 结果（`ToolResult` / `ToolExit`），只有「被中断收尾」
/// 才是 `Failed` 且无结果。误判一个正在失败的工具比漏判更糟，故只在无结果时改写。
pub fn mark_interrupted_tools(items: &mut [Item]) {
    for item in items {
        if let Item::ToolCall { status, result, .. } = item
            && *status == ToolStatus::Failed
            && result.is_none()
        {
            *status = ToolStatus::Running;
        }
    }
}

/// 组装 resume / fork 的回放 cell，并按「上一轮曾中断」修正条目。
///
/// 中断有两个来源，缺一不可：
/// - `promoted_partial`：本次打开确实升格了一轮崩溃残留。升格会清掉
///   `.partial.json`，回放的 `pending_turn` 因此恒为 false——只看它标记会消失。
/// - `pending_turn`：升格失败时 `load` 仍会合流 partial，此时只能靠它。
pub fn resume_cells(
    items: &mut [Item],
    promoted_partial: bool,
    pending_turn: bool,
) -> Vec<HistoryCell> {
    let interrupted = promoted_partial || pending_turn;
    if interrupted {
        mark_interrupted_tools(items);
    }
    let mut cells = items_to_cells(items);
    if interrupted {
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
    fn redacted_thinking_produces_no_cell() {
        let item = Item::Thinking {
            id: "th".into(),
            text: String::new(),
            redacted: true,
        };
        assert!(
            items_to_cells(&[item]).is_empty(),
            "redacted 的 Thinking text 为空，硬映射会渲染出一条空白折叠块"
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

    /// 取消轮里被 `Translator` 收尾成 `Failed` 且无结果的开放工具，回放必须
    /// 改回「中断」，而不是渲染成红色的「失败 + (无输出)」——那是实时路径从没有
    /// 过的形态，用户会误以为工具真报错了。
    #[test]
    fn interrupted_open_tool_reads_as_running_not_failed() {
        let mut items = vec![tool(ToolStatus::Failed, None)];
        mark_interrupted_tools(&mut items);
        let cells = items_to_cells(&items);
        assert!(
            matches!(
                &cells[0],
                HistoryCell::ToolCall {
                    state: CallState::Running,
                    ..
                }
            ),
            "取消收尾的开放工具必须回放成 Running"
        );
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

    /// 真正的工具失败（`Failed` 且带结果）不得被误改成「中断」——判据必须
    /// 收窄在「无结果」上，否则会掩盖真实的失败。
    #[test]
    fn genuine_tool_failure_is_left_failed() {
        let mut items = vec![tool(ToolStatus::Failed, Some("command failed"))];
        mark_interrupted_tools(&mut items);
        let cells = items_to_cells(&items);
        assert!(
            matches!(
                &cells[0],
                HistoryCell::ToolCall {
                    state: CallState::Failed,
                    ..
                }
            ),
            "带结果的失败必须保持 Failed"
        );
        assert!(matches!(
            &cells[1],
            HistoryCell::ToolResult { is_error: true, .. }
        ));
    }

    #[test]
    fn promoted_partial_marks_interrupted_even_when_pending_turn_is_false() {
        // 真实 resume 形态：升格成功清掉了 partial，`pending_turn` 是 false，
        // 但那一轮确实是崩溃残留，必须留下「上一轮已中断」分隔线。
        let mut items = vec![
            user("hi"),
            tool_with_ids("t1", "c1", ToolStatus::Failed, None),
            tool_with_ids("t2", "c2", ToolStatus::Failed, Some("boom")),
        ];
        let cells = resume_cells(&mut items, true, false);

        assert!(
            matches!(
                &cells[1],
                HistoryCell::ToolCall {
                    state: CallState::Running,
                    ..
                }
            ),
            "被中断收尾的开放工具必须回放成 Running，而不是红色失败卡"
        );
        assert!(
            matches!(
                &cells[3],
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
        let mut items = vec![user("hi")];
        let cells = resume_cells(&mut items, false, false);
        assert_eq!(cells.len(), 1);
        assert!(matches!(&cells[0], HistoryCell::UserMessage { .. }));
    }

    #[test]
    fn pending_turn_alone_still_marks_interrupted() {
        // 升格失败但 `load` 合流了 partial 的兜底路径。
        let mut items = vec![user("hi")];
        let cells = resume_cells(&mut items, false, true);
        assert!(
            matches!(cells.last(), Some(HistoryCell::Separator { label: Some(l) }) if l == "上一轮已中断")
        );
    }
}
