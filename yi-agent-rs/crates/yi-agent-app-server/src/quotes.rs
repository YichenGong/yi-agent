//! 划词引用（`TextQuote`）的输入解析、校验与 Prompt 拼装。
//!
//! `turn/start` 的 `input` 数组接受 `{ "type": "quote", "id"?, "itemId",
//! "text", "comment"?, "prefix"?, "suffix"? }` 块（spec §3.2）。本模块负责：
//!
//! - 解析并校验这些块（[`parse_quote_inputs`]）：跳过空白 `text`、归一化空
//!   `comment`、按 UTF-8 字符边界截断 `prefix`/`suffix`、强制条数与体积上限；
//! - 把引用拼成确定性的模型 Prompt 文本块（[`prompt_with_quotes`]）。
//!
//! 解析与拼装都是纯函数，不认识任何线程状态。

use crate::protocol::TextQuote;

/// 单条引用原文的上限（字节）。
pub const MAX_QUOTE_TEXT_BYTES: usize = 16 * 1024;
/// 单条引用批注的上限（字节）。
pub const MAX_QUOTE_COMMENT_BYTES: usize = 8 * 1024;
/// 单次 `turn/start` 允许的引用条数上限。
pub const MAX_QUOTES_PER_TURN: usize = 20;
/// `prefix` / `suffix` 上下文指纹保留的字节上限。
pub const MAX_CONTEXT_HINT_BYTES: usize = 128;

/// `parse_quote_inputs` 的失败，映射为 `invalid_params`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuoteError {
    TooMany {
        count: usize,
        max: usize,
    },
    TextTooLarge {
        index: usize,
        size: usize,
        max: usize,
    },
    CommentTooLarge {
        index: usize,
        size: usize,
        max: usize,
    },
}

impl std::fmt::Display for QuoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QuoteError::TooMany { count, max } => {
                write!(f, "too many quotes: {count} exceeds the limit of {max}")
            }
            QuoteError::TextTooLarge { index, size, max } => {
                write!(
                    f,
                    "quote {index} text is {size} bytes, over the {max} byte limit"
                )
            }
            QuoteError::CommentTooLarge { index, size, max } => write!(
                f,
                "quote {index} comment is {size} bytes, over the {max} byte limit"
            ),
        }
    }
}

impl std::error::Error for QuoteError {}

/// 从 `turn/start` 的 params 里拆出引用块。
///
/// 只认 `"type": "quote"` 的 block，其余类型原样忽略：
/// - `text` 必填字符串，`trim()` 后为空则整条跳过；超过 [`MAX_QUOTE_TEXT_BYTES`]
///   返回 [`QuoteError::TextTooLarge`]；
/// - `itemId` 缺省为空串；`id` 缺省按**保留列表内**的 0 基下标兜底
///   `quote-<index>`；
/// - `comment` 可选，`trim()` 后为空归一化为 `None`；超过
///   [`MAX_QUOTE_COMMENT_BYTES`] 返回 [`QuoteError::CommentTooLarge`]；
/// - `prefix` / `suffix` 可选，超过 [`MAX_CONTEXT_HINT_BYTES`] 时按 UTF-8 字符
///   边界安全截断（`prefix` 保留靠近选区的尾部，`suffix` 保留靠近选区的头部）；
/// - 保留条数超过 [`MAX_QUOTES_PER_TURN`] 返回 [`QuoteError::TooMany`]。
pub fn parse_quote_inputs(params: &serde_json::Value) -> Result<Vec<TextQuote>, QuoteError> {
    let Some(input) = params.get("input").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };
    let mut quotes: Vec<TextQuote> = Vec::new();
    for block in input {
        if block.get("type").and_then(|t| t.as_str()) != Some("quote") {
            continue;
        }
        let text = block
            .get("text")
            .and_then(|t| t.as_str())
            .map(str::trim)
            .unwrap_or("");
        if text.is_empty() {
            continue;
        }
        let index = quotes.len();
        if text.len() > MAX_QUOTE_TEXT_BYTES {
            return Err(QuoteError::TextTooLarge {
                index,
                size: text.len(),
                max: MAX_QUOTE_TEXT_BYTES,
            });
        }
        let comment = match block
            .get("comment")
            .and_then(|c| c.as_str())
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            Some(comment) => {
                if comment.len() > MAX_QUOTE_COMMENT_BYTES {
                    return Err(QuoteError::CommentTooLarge {
                        index,
                        size: comment.len(),
                        max: MAX_QUOTE_COMMENT_BYTES,
                    });
                }
                Some(comment.to_string())
            }
            None => None,
        };
        if quotes.len() >= MAX_QUOTES_PER_TURN {
            return Err(QuoteError::TooMany {
                count: quotes.len() + 1,
                max: MAX_QUOTES_PER_TURN,
            });
        }
        let id = block
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("quote-{index}"));
        let item_id = block
            .get("itemId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let prefix = block
            .get("prefix")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(truncate_utf8_prefix);
        let suffix = block
            .get("suffix")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(truncate_utf8_suffix);
        quotes.push(TextQuote {
            id,
            item_id,
            text: text.to_string(),
            comment,
            prefix,
            suffix,
        });
    }
    Ok(quotes)
}

/// 把 `prefix` 上下文指纹截到 [`MAX_CONTEXT_HINT_BYTES`] 以内，按 UTF-8 字符
/// 边界安全截断。
///
/// `prefix` 是选区**之前**的文本，语义上最贴近选区的是它的**尾部**，所以截断
/// 时保留尾部。
pub fn truncate_utf8_prefix(value: &str) -> String {
    if value.len() <= MAX_CONTEXT_HINT_BYTES {
        return value.to_string();
    }
    let mut start = value.len() - MAX_CONTEXT_HINT_BYTES;
    while !value.is_char_boundary(start) {
        start += 1;
    }
    value[start..].to_string()
}

/// 把 `suffix` 上下文指纹截到 [`MAX_CONTEXT_HINT_BYTES`] 以内，按 UTF-8 字符
/// 边界安全截断。
///
/// `suffix` 是选区**之后**的文本，语义上最贴近选区的是它的**头部**，所以截断
/// 时保留头部。
pub fn truncate_utf8_suffix(value: &str) -> String {
    if value.len() <= MAX_CONTEXT_HINT_BYTES {
        return value.to_string();
    }
    let mut end = MAX_CONTEXT_HINT_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

/// 把引用列表渲染成确定性的引用块（不含主文本）。
///
/// 形状（spec §3.3）：
///
/// ```text
/// Referenced excerpts from the conversation:
///
/// [Quote 1]
/// > <text 的每一行前加 "> ">
/// User comment: <comment>
///
/// [Quote 2]
/// > <text>
/// ```
///
/// `comment` 为 `None`（或空白）时不输出 `User comment:` 行。
pub fn format_quotes_for_prompt(quotes: &[TextQuote]) -> String {
    let mut out = String::from("Referenced excerpts from the conversation:");
    for (index, quote) in quotes.iter().enumerate() {
        out.push_str(&format!("\n\n[Quote {}]\n", index + 1));
        for (line_index, line) in quote.text.split('\n').enumerate() {
            if line_index > 0 {
                out.push('\n');
            }
            out.push_str("> ");
            out.push_str(line);
        }
        if let Some(comment) = quote.comment.as_deref().filter(|c| !c.trim().is_empty()) {
            out.push_str("\nUser comment: ");
            out.push_str(comment);
        }
    }
    out
}

/// 把引用拼进发给模型的 prompt。
///
/// - `quotes` 为空时原样返回 `base_prompt`；
/// - 否则引用块在前；`base_prompt` 非空时以 `\n\n` 分隔追加，为空时不追加
///   （纯引用轮次不留尾随空行）。
pub fn prompt_with_quotes(base_prompt: &str, quotes: &[TextQuote]) -> String {
    if quotes.is_empty() {
        return base_prompt.to_string();
    }
    let mut out = format_quotes_for_prompt(quotes);
    if !base_prompt.is_empty() {
        out.push_str("\n\n");
        out.push_str(base_prompt);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_quotes_normalizes_comment_and_truncates_hints() {
        let params = json!({
            "input": [
                { "type": "text", "text": "please revise" },
                { "type": "quote", "id": "q1", "itemId": "agent-1", "text": "  hello  ", "comment": "   " },
                { "type": "quote", "id": "q2", "itemId": "agent-1", "text": "   " },
                { "type": "quote", "itemId": "agent-2", "text": "line1\nline2", "comment": "  clarify  ", "prefix": "a".repeat(200) }
            ]
        });
        let quotes = parse_quote_inputs(&params).unwrap();
        assert_eq!(quotes.len(), 2);
        assert_eq!(quotes[0].id, "q1");
        assert_eq!(quotes[0].text, "hello");
        assert_eq!(quotes[0].comment, None);
        assert_eq!(quotes[1].id, "quote-1");
        assert_eq!(quotes[1].comment.as_deref(), Some("clarify"));
        assert!(quotes[1].prefix.as_ref().unwrap().len() <= MAX_CONTEXT_HINT_BYTES);
    }

    #[test]
    fn rejects_excessive_quote_count_and_size() {
        let too_many = json!({
            "input": (0..21).map(|i| json!({"type": "quote", "itemId": "a", "text": format!("x{i}")})).collect::<Vec<_>>()
        });
        assert!(matches!(
            parse_quote_inputs(&too_many),
            Err(QuoteError::TooMany { .. })
        ));

        let too_large = json!({
            "input": [{ "type": "quote", "itemId": "a", "text": "x".repeat(MAX_QUOTE_TEXT_BYTES + 1) }]
        });
        assert!(matches!(
            parse_quote_inputs(&too_large),
            Err(QuoteError::TextTooLarge { .. })
        ));
    }

    #[test]
    fn formats_prompt_with_quotes_deterministically() {
        let quotes = vec![
            TextQuote {
                id: "q1".into(),
                item_id: "a1".into(),
                text: "line1\nline2".into(),
                comment: Some("why?".into()),
                prefix: None,
                suffix: None,
            },
            TextQuote {
                id: "q2".into(),
                item_id: "a1".into(),
                text: "plain".into(),
                comment: None,
                prefix: None,
                suffix: None,
            },
        ];
        let out = prompt_with_quotes("Please explain", &quotes);
        assert!(out.contains("Referenced excerpts from the conversation:"));
        assert!(out.contains("[Quote 1]\n> line1\n> line2\nUser comment: why?"));
        assert!(out.contains("[Quote 2]\n> plain"));
        assert!(out.ends_with("\n\nPlease explain"));

        let quote_only = prompt_with_quotes("", &quotes);
        assert!(!quote_only.ends_with("\n\n"));
    }

    #[test]
    fn rejects_oversized_comment() {
        let too_large = json!({
            "input": [{ "type": "quote", "itemId": "a", "text": "ok", "comment": "c".repeat(MAX_QUOTE_COMMENT_BYTES + 1) }]
        });
        assert!(matches!(
            parse_quote_inputs(&too_large),
            Err(QuoteError::CommentTooLarge { .. })
        ));
    }

    #[test]
    fn truncates_multibyte_hints_on_char_boundaries() {
        // 每字 3 字节：128 字节上限下 42 字 = 126 字节（整字），第 43 字放不下。
        let prefix = "汉".repeat(60);
        let suffix = "字".repeat(60);
        let params = json!({
            "input": [{
                "type": "quote", "itemId": "a", "text": "x",
                "prefix": prefix, "suffix": suffix,
            }]
        });
        let quotes = parse_quote_inputs(&params).unwrap();
        let got_prefix = quotes[0].prefix.as_deref().unwrap();
        let got_suffix = quotes[0].suffix.as_deref().unwrap();
        assert!(got_prefix.len() <= MAX_CONTEXT_HINT_BYTES);
        assert!(got_suffix.len() <= MAX_CONTEXT_HINT_BYTES);
        // prefix 保留尾部、suffix 保留头部（最贴近选区的那一端）。
        assert!(prefix.ends_with(got_prefix));
        assert!(suffix.starts_with(got_suffix));
        assert_eq!(got_prefix.chars().count(), 42);
        assert_eq!(got_suffix.chars().count(), 42);
    }

    #[test]
    fn empty_or_missing_quotes_return_base_prompt_unchanged() {
        assert_eq!(prompt_with_quotes("hello", &[]), "hello");
        assert_eq!(prompt_with_quotes("", &[]), "");
        assert!(parse_quote_inputs(&json!({})).unwrap().is_empty());
        assert!(
            parse_quote_inputs(&json!({ "input": [{ "type": "text", "text": "hi" }] }))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn quote_blocks_do_not_leak_into_display_text() {
        let params = json!({
            "input": [
                { "type": "quote", "itemId": "a", "text": "excerpt" },
                { "type": "text", "text": "question" },
            ]
        });
        let (text, paths, links) = crate::attachments::parse_input_with_links(&params);
        assert_eq!(text, "question");
        assert!(paths.is_empty());
        assert!(links.is_empty());
    }
}
