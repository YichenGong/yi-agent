//! 子任务终态 JSON 的公共解码。
//!
//! 终态形状由本 crate 的 `runtime` 模块写出（`text_completion_terminal_json` /
//! `budget_exhausted_terminal_json`），因此解码也归本模块所有，避免回收路径与
//! 读取路径各自再实现一遍而漂移。

/// 从终态 JSON 中取出 `text_completion` 形状的文本报告。
///
/// 返回 `None` 的四种情况：入参为 `None`、JSON 非法、`kind` 不是
/// `text_completion`、或 `report` 为空/纯空白。
///
/// 空白报告视为「无报告」：一份只有空白的报告对父级没有信息量，而 writer 侧
/// 用 `report.unwrap_or("")` 表示「没有内容」，两者语义一致。
pub fn text_completion_report(terminal_json: Option<&str>) -> Option<String> {
    let payload = serde_json::from_str::<serde_json::Value>(terminal_json?).ok()?;
    (payload.get("kind").and_then(serde_json::Value::as_str) == Some("text_completion"))
        .then(|| payload.get("report").and_then(serde_json::Value::as_str))
        .flatten()
        .filter(|report| !report.trim().is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_a_text_completion_report_from_any_payload_shape() {
        let cases = [
            (
                "plain text completion",
                Some(r#"{"kind":"text_completion","report":"I got halfway through the refactor"}"#),
                Some("I got halfway through the refactor"),
            ),
            (
                "budget exhausted payload carries the same shape",
                Some(
                    r#"{"reason":"turn_budget_exhausted","kind":"text_completion","report":"partial"}"#,
                ),
                Some("partial"),
            ),
        ];
        for (case, json, expected) in cases {
            assert_eq!(
                text_completion_report(json).as_deref(),
                expected,
                "case {case:?} must extract the report"
            );
        }
    }

    #[test]
    fn returns_none_for_every_absent_or_unusable_report() {
        // An empty or whitespace-only report deliberately reads as "no report":
        // the writer uses `report.unwrap_or("")` for "nothing to say".
        let cases = [
            (
                "non text_completion kind",
                Some(r#"{"kind":"delivery","report":"ignored"}"#),
            ),
            (
                "empty report",
                Some(r#"{"kind":"text_completion","report":""}"#),
            ),
            (
                "whitespace-only report",
                Some(r#"{"kind":"text_completion","report":"   "}"#),
            ),
            ("no terminal json", None),
            ("invalid json", Some("not json")),
        ];
        for (case, json) in cases {
            assert_eq!(
                text_completion_report(json),
                None,
                "case {case:?} must yield no report"
            );
        }
    }
}
