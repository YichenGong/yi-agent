//! 唯一的 token 估算器。
//!
//! 为什么要有这个模块：`agent.rs`（状态栏 prefill）与 `compact.rs`（压缩预算）
//! 曾各自实现一套估算，参数还不一样——前者 `f32` 的 4.0/1.5，后者整数
//! `div_ceil(4)` 与 `div_ceil(2,3)`。同一段历史因此得到两个数，两边的阈值无法
//! 互相校验。这里合并成一份，常数按本机真实 usage 校准（n=143 未缓存 turn）。

use crate::message::{ContentBlock, Message, ThinkingToken};
use crate::provider::ProviderRequest;

/// ASCII 字符/token。实测 3.79，取 3.6 并留余量：低估 prompt 会让 compact 晚触发
/// （上下文溢出风险），高估只是早压缩。3.6 使 est/real 中位落在 0.984。
const ASCII_CHARS_PER_TOKEN_NUM: usize = 18; // 3.6 = 18/5
const ASCII_CHARS_PER_TOKEN_DEN: usize = 5;

/// CJK 字符/token。实测 1.13，取 1.3 与 ASCII 同步保守化。
const CJK_CHARS_PER_TOKEN_NUM: usize = 13; // 1.3 = 13/10
const CJK_CHARS_PER_TOKEN_DEN: usize = 10;

/// 单张图片的模型可见 token 估值。
///
/// 来源：codex `RESIZED_IMAGE_BYTES_ESTIMATE = 7373` 字节，按 4 bytes/token
/// 上取整得 1844。实测拟合是 873，但样本仅 8 张，保留偏高值 = 早压缩，安全方向。
pub const IMAGE_TOKEN_ESTIMATE: usize = 1844;

/// 整数运算，不用浮点：避免 `f32` 截断造成同一文本两个数。
pub fn estimate_text_tokens(text: &str) -> usize {
    let mut ascii = 0usize;
    let mut non_ascii = 0usize;
    for c in text.chars() {
        if c.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    (ascii * ASCII_CHARS_PER_TOKEN_DEN).div_ceil(ASCII_CHARS_PER_TOKEN_NUM)
        + (non_ascii * CJK_CHARS_PER_TOKEN_DEN).div_ceil(CJK_CHARS_PER_TOKEN_NUM)
}

/// O(chunk_len) 增量 token 计数器，使用与 [`estimate_text_tokens`] 完全相同的比率。
#[derive(Debug, Clone, Default)]
pub struct IncrementalTokenCounter {
    ascii_chars: usize,
    non_ascii_chars: usize,
}

impl IncrementalTokenCounter {
    pub fn push(&mut self, text: &str) {
        for c in text.chars() {
            if c.is_ascii() {
                self.ascii_chars += 1;
            } else {
                self.non_ascii_chars += 1;
            }
        }
    }

    pub fn tokens(&self) -> usize {
        (self.ascii_chars * ASCII_CHARS_PER_TOKEN_DEN).div_ceil(ASCII_CHARS_PER_TOKEN_NUM)
            + (self.non_ascii_chars * CJK_CHARS_PER_TOKEN_DEN).div_ceil(CJK_CHARS_PER_TOKEN_NUM)
    }
}

/// `Thinking` 块的计价。
///
/// - `Encrypted` 恒为 0：密文不按明文上行，按明文计会虚增。
/// - `Redacted` 只按 `data` 计（`text` 恒空）；`data` 才是真正回传的内容。
/// - `Signature` / `None` 按明文 `text` 计；`signature` 自身的上行开销不建模
///   （没有样本可校准，宁可保守）。
pub fn estimate_thinking_tokens(text: &str, token: &ThinkingToken) -> usize {
    match token {
        ThinkingToken::Encrypted { .. } => 0,
        ThinkingToken::Redacted(data) => estimate_text_tokens(data),
        ThinkingToken::Signature(_) => estimate_text_tokens(text),
        ThinkingToken::None => estimate_text_tokens(text),
    }
}

/// 按块分派。`ToolResult` **递归**，因此 `view_image` 的图片产出也被计入。
pub fn estimate_block_tokens(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text(text) => estimate_text_tokens(text),
        ContentBlock::ToolUse { name, input, .. } => {
            estimate_text_tokens(name) + estimate_text_tokens(&input.to_string())
        }
        ContentBlock::ToolResult { content, .. } => content.iter().map(estimate_block_tokens).sum(),
        ContentBlock::Image { .. } => IMAGE_TOKEN_ESTIMATE,
        ContentBlock::Thinking { text, token } => estimate_thinking_tokens(text, token),
    }
}

pub fn estimate_message_tokens(message: &Message) -> usize {
    message.content.iter().map(estimate_block_tokens).sum()
}

pub fn estimate_messages_tokens(messages: &[Message]) -> usize {
    messages.iter().map(estimate_message_tokens).sum()
}

/// 一次 provider 请求的完整 prompt 估算：system + tools schema + 全部消息。
///
/// tools 的 `name` / `description` / `input_schema` 三段都要算——它们确实在
/// 请求体里，漏算会让状态栏在长会话里系统性低估。
pub fn estimate_request_tokens(req: &ProviderRequest) -> usize {
    let mut total = req.system.as_deref().map(estimate_text_tokens).unwrap_or(0);
    for tool in &req.tools {
        total += estimate_text_tokens(&tool.name);
        total += estimate_text_tokens(&tool.description);
        total += estimate_text_tokens(&tool.input_schema.to_string());
    }
    total + estimate_messages_tokens(&req.messages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{ContentBlock, ImageDetail, ImageSource, Message, ThinkingToken};
    use crate::provider::{GenParams, ProviderRequest};

    /// `compact.rs` 迁移前的公式，用来断言新实现「单调不降」。
    fn legacy_compact_estimate(text: &str) -> usize {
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

    /// `agent.rs` 迁移前的公式（`f32` 截断），同样用来断言单调不降。
    fn legacy_agent_estimate(text: &str) -> usize {
        let mut ascii = 0u32;
        let mut non_ascii = 0u32;
        for c in text.chars() {
            if (c as u32) < 0x80 {
                ascii += 1;
            } else {
                non_ascii += 1;
            }
        }
        (ascii as f32 / 4.0 + non_ascii as f32 / 1.5) as usize
    }

    #[test]
    fn estimate_text_tokens_ascii_and_cjk_prices() {
        // 纯 ASCII 1000 字符 → ceil(1000 * 5 / 18) = 278
        assert_eq!(estimate_text_tokens(&"a".repeat(1000)), 278);
        // 纯 CJK 1000 字符 → ceil(1000 * 10 / 13) = 770
        assert_eq!(estimate_text_tokens(&"好".repeat(1000)), 770);
        assert_eq!(estimate_text_tokens(""), 0);
        assert_eq!(estimate_text_tokens("hello!!!"), 3);
        assert_eq!(estimate_text_tokens("你好吗"), 3);
        assert_eq!(estimate_text_tokens("hi!!你好吗"), 5);
    }

    #[test]
    fn estimate_text_tokens_is_monotonic_over_both_legacy_formulas() {
        for ascii in 0..=200usize {
            for cjk in [0usize, 1, 2, 3, 7, 40, 333, 1000] {
                let text: String = "a".repeat(ascii) + &"好".repeat(cjk);
                let new = estimate_text_tokens(&text);
                assert!(
                    new >= legacy_compact_estimate(&text),
                    "new must not undercut compact's old price: ascii={ascii} cjk={cjk}"
                );
                assert!(
                    new >= legacy_agent_estimate(&text),
                    "new must not undercut agent's old price: ascii={ascii} cjk={cjk}"
                );
            }
        }
    }

    #[test]
    fn incremental_counter_matches_estimate_text_tokens_across_chunks() {
        let mut counter = IncrementalTokenCounter::default();
        let chunks = [
            r#"{"path":"src/"#,
            r#"main.rs","content":""#,
            "你好",
            "世界\\nfn main() ",
            r#"{ println!(\"ok\"); }"}"#,
        ];
        for c in chunks {
            counter.push(c);
        }
        assert_eq!(counter.tokens(), estimate_text_tokens(&chunks.concat()));
    }

    #[test]
    fn estimate_text_tokens_is_idempotent() {
        let text = "mixed 中文 text 123";
        assert_eq!(
            estimate_text_tokens(text),
            estimate_text_tokens(text),
            "same text must yield the same number"
        );
    }

    #[test]
    fn image_block_costs_the_flat_estimate() {
        let img = ContentBlock::Image {
            source: ImageSource::Base64 {
                media_type: "image/png".into(),
                data: "AAAA".into(),
            },
            detail: ImageDetail::High,
            path: None,
        };
        assert_eq!(estimate_block_tokens(&img), IMAGE_TOKEN_ESTIMATE);
    }

    #[test]
    fn tool_result_recurses_into_images() {
        // `view_image` 的实际产出形态：图片在 ToolResult 里，不在顶层消息里。
        let block = ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: vec![ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "AAAA".into(),
                },
                detail: ImageDetail::High,
                path: None,
            }],
            is_error: false,
        };
        assert_eq!(estimate_block_tokens(&block), IMAGE_TOKEN_ESTIMATE);
    }

    #[test]
    fn encrypted_thinking_costs_nothing_while_plaintext_scales() {
        let encrypted = ContentBlock::Thinking {
            text: "很长很长的摘要".repeat(100),
            token: ThinkingToken::Encrypted {
                encrypted_content: "blob".into(),
                summary: Vec::new(),
            },
        };
        assert_eq!(estimate_block_tokens(&encrypted), 0, "密文不上行，不计价");

        let none_short = ContentBlock::Thinking {
            text: "abc".into(),
            token: ThinkingToken::None,
        };
        let none_long = ContentBlock::Thinking {
            text: "abc".repeat(100),
            token: ThinkingToken::None,
        };
        assert!(estimate_block_tokens(&none_long) > estimate_block_tokens(&none_short));

        let sig = ContentBlock::Thinking {
            text: "abc".into(),
            token: ThinkingToken::Signature("sig".into()),
        };
        assert!(estimate_block_tokens(&sig) > 0);

        // Redacted 只按 data 计价，与 text 无关。
        let redacted_small = ContentBlock::Thinking {
            text: "忽略我".repeat(50),
            token: ThinkingToken::Redacted("d".repeat(100)),
        };
        let redacted_big = ContentBlock::Thinking {
            text: String::new(),
            token: ThinkingToken::Redacted("d".repeat(1000)),
        };
        assert!(estimate_block_tokens(&redacted_big) > estimate_block_tokens(&redacted_small));
    }

    #[test]
    fn request_total_includes_system_tools_and_messages() {
        let req = ProviderRequest {
            model: "test-model".into(),
            system: Some("s".repeat(360)),
            messages: vec![Message::user("a".repeat(360))],
            tools: vec![crate::tool::ToolSchema {
                name: "t".into(),
                description: "d".repeat(36),
                input_schema: serde_json::json!({"type": "object"}),
            }],
            params: GenParams::default(),
            request_id: None,
        };
        let expected = 100 // 360 ASCII = ceil(360*5/18) = 100
            + 100
            + estimate_text_tokens("t")
            + estimate_text_tokens(&"d".repeat(36))
            + estimate_text_tokens(&serde_json::json!({"type": "object"}).to_string());
        assert_eq!(estimate_request_tokens(&req), expected);
    }
}
