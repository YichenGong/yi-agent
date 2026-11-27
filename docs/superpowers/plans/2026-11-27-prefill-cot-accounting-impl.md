# Prefill 估算与 compact 判据的 CoT 口径修正 — 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把仓库里两套互相打架的 token 估算器合并成一份校准过的实现，让 TUI 的 `prefill` 与 auto-compact 的判据都按「完整 prompt 总量」口径工作，并让 `prefill` 的误差从 0.881 收敛到 0.90–1.15。

**Architecture:** 新增 `yi-agent-core/src/token_estimate.rs` 作为唯一估算器（整数 `div_ceil` 常数 3.6 ASCII / 1.3 CJK），`compact.rs` 与 `agent.rs` 都改为调用它。`TokenUsage` 增加一个进程内标记 `input_tokens_exclude_cache` 与派生访问器 `prompt_total_tokens()`，把「Anthropic 原生 input 不含缓存」这一事实收敛到一处。`Session` 把「上一轮实测 prompt 总量」「上一轮 output」「本轮本地估算」拆成三个字段，用 `compact_judge_tokens()` 作为唯一判据读取口。最后把派生值经 `thread/tokenUsage/updated` 与 `TurnUsage` 落盘传到 TUI 与桌面端。

**Tech Stack:** Rust（`yi-agent-core` / `yi-agent-llm` / `yi-agent-app-server` / `yi-agent`）、ts-rs 生成 TS 绑定、React + TypeScript（`desktop/`）、`cargo nextest` + `vitest`。

## Global Constraints

- 估算常数只有一处定义，位于 `yi-agent-core/src/token_estimate.rs`：`ASCII_CHARS_PER_TOKEN = 18/5`（3.6）、`CJK_CHARS_PER_TOKEN = 13/10`（1.3）、`IMAGE_TOKEN_ESTIMATE = 1844`。任何其它文件不得再写死字符/token 除数。
- 估算一律用整数 `div_ceil`，禁止 `f32`/`f64` 参与（旧 `agent.rs` 的 `(ascii as f32 / 4.0 + ...) as u32` 是本次要删掉的形态）。
- `input_tokens_exclude_cache` **只**用于派生上下文口径：不参与计费、不落盘（`#[serde(skip)]`）、不上线协议。
- `TokenUsage` 的累计口径（`total_*`）与计费口径（`input_tokens`）**保持不变**；只新增派生字段 `prompt_total_tokens`。
- 提交前必须 `cd yi-agent-rs && cargo fmt --all`；commit message 用 conventional commits，**不写** `Co-Authored-By`。
- 全部改动完成后必须 `cd yi-agent-rs && just ci` 全绿；`desktop/` 侧改动必须 `cd desktop && npm test` 通过。
- 工作必须在 worktree `.worktrees/prefill-cot-accounting`、分支 `docs/prefill-cot-accounting` 上进行，禁止直接在 `main` 上改。

---

## 文件结构

| 文件 | 责任 |
| --- | --- |
| `yi-agent-rs/crates/yi-agent-core/src/token_estimate.rs` | **新增**。唯一估算器：文本 / 块 / 消息 / 完整请求，以及 `IMAGE_TOKEN_ESTIMATE` |
| `yi-agent-rs/crates/yi-agent-core/src/lib.rs` | 导出 `token_estimate` 模块 |
| `yi-agent-rs/crates/yi-agent-core/src/compact.rs` | 删私有估算三件套，改调新模块；`IMAGE_TOKEN_ESTIMATE` 迁出 |
| `yi-agent-rs/crates/yi-agent-core/src/image_projection.rs` | 更新文档里的常数引用路径 |
| `yi-agent-rs/crates/yi-agent-core/src/provider.rs` | `TokenUsage` 加标记字段 + `prompt_total_tokens()` + `merge_snapshot` 用 `\|=` |
| `yi-agent-rs/crates/yi-agent-core/src/agent.rs` | 删 `estimate_tokens`；prefill 走新估算器；`Session` 三字段 + `compact_judge_tokens()` + `clear_token_tracking()` + `adopt_token_state()`；`maybe_auto_compact` 两处读取统一 |
| `yi-agent-rs/crates/yi-agent-llm/src/anthropic/stream.rs` | 两处 `TokenUsage` 构造置 `input_tokens_exclude_cache: true` |
| `yi-agent-rs/crates/yi-agent-llm/src/openai/{stream.rs,responses/stream.rs}` | 保持 `false`（显式写出来） |
| `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` | `Notification::TokenUsage` 加 `prompt_total_tokens: u32` |
| `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` | `UsageSnapshot` 携带标记并派生；测试字面量补齐 |
| `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs` | `TurnUsage` 加 `prompt_total_tokens`；fork 构造补 `None` |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` | 快照写 `Some`、累计写 `None` |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs` | 回放时透传派生值；恢复 session 时的用量种子 |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/{driver/launcher.rs,driver_resume.rs,turn/command.rs}` | 冷恢复与清理路径对齐三字段 |
| `yi-agent-rs/crates/yi-agent/src/{session_store.rs,main.rs}` | TUI resume 种子携带完整口径 |
| `yi-agent-rs/crates/yi-agent/src/turn_log.rs` | TUI 落盘 `TurnUsage` 写 `prompt_total_tokens` |
| `yi-agent-rs/crates/yi-agent/src/tui/app.rs` | 状态栏取 `prompt_total_tokens()` |
| `desktop/src/lib/{protocol.ts,session.ts,usageCommand.ts}` | 前端映射与展示口径 |
| `desktop/src/lib/generated/*` | `export_bindings` 重新生成，不得手改 |
| `scripts/prefill_accuracy.py` | 已就绪（本次不再改），作为量化验收工具 |
| `docs/project-management/yi-agent-core.md` | 登记新模块与本次修复 |

---

### Task 1: 新增唯一估算器 `token_estimate.rs`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-core/src/token_estimate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs:3-18`

**Interfaces:**
- Consumes: `crate::message::{ContentBlock, Message, ThinkingToken}`、`crate::provider::ProviderRequest`（字段 `system: Option<String>`、`tools: Vec<ToolSchema{name, description, input_schema}>`、`messages: Vec<Message>`）。
- Produces:
  - `pub const IMAGE_TOKEN_ESTIMATE: usize = 1844;`
  - `pub fn estimate_text_tokens(text: &str) -> usize`
  - `pub fn estimate_thinking_tokens(text: &str, token: &ThinkingToken) -> usize`
  - `pub fn estimate_block_tokens(block: &ContentBlock) -> usize`
  - `pub fn estimate_message_tokens(message: &Message) -> usize`
  - `pub fn estimate_messages_tokens(messages: &[Message]) -> usize`
  - `pub fn estimate_request_tokens(req: &ProviderRequest) -> usize`

- [x] **Step 1: 写失败测试**

在 `token_estimate.rs` 末尾写（此时文件里只有 `//!` 注释和这些测试，模块尚未实现）：

```rust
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
        assert!(IMAGE_TOKEN_ESTIMATE > 0);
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
        };
        let expected = 100 // 360 ASCII = ceil(360*5/18) = 100
            + 100
            + estimate_text_tokens("t")
            + estimate_text_tokens(&"d".repeat(36))
            + estimate_text_tokens(&serde_json::json!({"type": "object"}).to_string());
        assert_eq!(estimate_request_tokens(&req), expected);
    }
}
```

- [x] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib token_estimate`
Expected: 编译失败 `error[E0433]: failed to resolve: use of undeclared crate or module`（因为 `lib.rs` 还没登记模块）。

- [x] **Step 3: 写实现**

`yi-agent-rs/crates/yi-agent-core/src/token_estimate.rs` 顶部替换为：

```rust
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
    let mut total = req
        .system
        .as_deref()
        .map(estimate_text_tokens)
        .unwrap_or(0);
    for tool in &req.tools {
        total += estimate_text_tokens(&tool.name);
        total += estimate_text_tokens(&tool.description);
        total += estimate_text_tokens(&tool.input_schema.to_string());
    }
    total + estimate_messages_tokens(&req.messages)
}
```

- [x] **Step 4: 在 `lib.rs` 登记模块**

`yi-agent-rs/crates/yi-agent-core/src/lib.rs` 把 `pub mod thinking;` 之后插入一行（保持字母序）：

```rust
pub mod token_estimate;
```

并在文件底部的 `pub use` 区加：

```rust
pub use token_estimate::{
    IMAGE_TOKEN_ESTIMATE, estimate_messages_tokens, estimate_request_tokens,
    estimate_text_tokens,
};
```

- [x] **Step 5: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib token_estimate`
Expected: 7 个测试全 PASS。

- [x] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-core/src/token_estimate.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs
git commit -m "feat(core): add a single calibrated token estimator"
```

---

### Task 2: `compact.rs` 与 `image_projection.rs` 迁到新估算器

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/compact.rs:73-103`（删三个私有函数）、`:38`（删常数）、`:95`（随函数删除）、`:1093-1094`（测试改导入）
- Modify: `yi-agent-rs/crates/yi-agent-core/src/image_projection.rs:5`（文档路径）

**Interfaces:**
- Consumes: Task 1 的 `crate::token_estimate::{estimate_message_tokens, estimate_block_tokens, IMAGE_TOKEN_ESTIMATE}`。
- Produces: `compact::plan_compaction` / `compact_session` 签名与 `CompactionPlan` 访问器**不变**；`compact::IMAGE_TOKEN_ESTIMATE` 不再存在（外部引用已在前一任务迁走）。

- [x] **Step 1: 写失败测试（保留集合不变大）**

在 `compact.rs` 的 `mod tests` 里追加：

```rust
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
        fn greedy_count_with(messages: &[Message], budget: usize, price: impl Fn(&Message) -> usize) -> usize {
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
            let legacy_count =
                greedy_count_with(&messages, budget, |m| legacy_message_tokens(m));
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
        assert_eq!(
            legacy_message_tokens(&message),
            30,
            "旧公式 120/4 = 30"
        );
        assert_eq!(
            estimate_message_tokens(&message),
            34,
            "新公式 ceil(120*5/18) = 34"
        );
    }
```

- [x] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib compact::tests::a_pure_ascii_line_is_priced_higher_than_the_old_four_chars_rule`
Expected: FAIL —— `left: 30, right: 30`（旧 `div_ceil(4)` 常数下 `estimate_message_tokens("a"*120)` 正好是 30，`new > 30` 不成立）。这条失败是本次迁移的**唯一目的**，方向明确。

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib compact::tests::stricter_prices_never_retain_more_user_messages`
Expected: PASS（旧=旧，断言自然成立）。这条是迁移后防止「保留集合变大」的回归闸，不在迁移前失败。

- [x] **Step 3: 删私有实现，改用新模块**

`compact.rs` 删除第 73-103 行的 `estimate_text_tokens` / `estimate_block_tokens` / `estimate_message_tokens` 三个函数，以及第 38 行的 `pub const IMAGE_TOKEN_ESTIMATE: usize = 1844;`（连同它上面的文档注释）。文件顶部 `use` 区加：

```rust
use crate::token_estimate::estimate_message_tokens;
```

**同时把常数改成临时重导出**，让 `agent.rs:2818` 与 `agent.rs:8641` 两处 `crate::compact::IMAGE_TOKEN_ESTIMATE` 在本任务内继续编译（Task 3 会把它们改指 `token_estimate` 并删掉这一行）：

```rust
/// 兼容重导出：`agent.rs` 的 prefill 估算还在用这个路径，Task 3 迁移后删除。
/// 新代码请直接用 `crate::token_estimate::IMAGE_TOKEN_ESTIMATE`。
pub use crate::token_estimate::IMAGE_TOKEN_ESTIMATE;
```

`mod tests` 顶部（`use super::*;` 之后）加：

```rust
    use crate::token_estimate::estimate_block_tokens;
```

（`IMAGE_TOKEN_ESTIMATE` 已由上面的 `pub use` 经 `use super::*` 进入测试作用域，无需重复导入。）

Step 1 的两条测试**原样保留，不需要改一个字**——它们只依赖 `estimate_message_tokens` 这个名字，迁移后自动指向新模块的实现。

- [x] **Step 4: 更新 `image_projection.rs` 的文档引用**

第 5 行把 ``（`compact::IMAGE_TOKEN_ESTIMATE`）`` 改为 ``（`token_estimate::IMAGE_TOKEN_ESTIMATE`）``。

- [x] **Step 5: 修既有测试 `retained_tool_suffix_uses_token_budget_not_unit_count` 的预算**

**这是本次迁移唯一一处「存量测试必须改数字」的地方**（已实测：不改则 `compact::tests` 21 通过 / 1 失败）。该测试用 `plan_compaction(&messages, 20_000, 21)` 验证「按 token 而非单元数裁剪工具后缀」，注释里的 21 是**旧单价**下两个单元（10 + 11）之和。单价收紧后这两个单元变成 12 + 12，21 只够装一个，断言从 `["new","latest"]` 退化成 `["latest"]`。

改为 24（已实测 22 与 23 都只装得下一个，24 才装得下两个）：

```rust
        // 预算按**新单价**给的：两个新单元各 12 token，合计 24 刚好装得下。
        // 旧单价下这两个单元是 10 + 11 = 21，所以历史上写的是 21；单价收紧后
        // 21 只够一个，测试意图（验证按 token 而非单元数裁剪）需要同步放大。
        let compacted = build_compacted_messages(
            &plan_compaction(&messages, 20_000, 24).expect("must compact"),
            "summary",
        )
        .unwrap();
```

**判定依据（别用「差不多就行」糊过去）：** `tool_unit("new", "fresh result")` 在新单价下是 `8 + 4 = 12`，`tool_unit("latest","latest result")` 是 `8 + 4 = 12`。24 是能同时容纳两者并排除 231 token 的 `old` 单元的最小值。若你想验证这一点，把 24 换成 23 再跑一次，应当失败。

- [x] **Step 6: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib compact::`
Expected: 全 PASS（含新增的 `stricter_prices_never_retain_more_user_messages` 与 `a_pure_ascii_line_is_priced_higher_than_the_old_four_chars_rule`）。

Run: `cd yi-agent-rs && cargo build -p yi-agent-core`
Expected: 无 `unused import` 警告（若报了，说明 `compact.rs` 顶部多导入了 `estimate_block_tokens`——它只该出现在 `mod tests` 里）。此时 `agent.rs` 仍通过临时重导出编译。

- [x] **Step 7: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-core/src/compact.rs yi-agent-rs/crates/yi-agent-core/src/image_projection.rs
git commit -m "refactor(core): make compaction use the shared token estimator"
```

---

### Task 3: `agent.rs` 的 prefill 估算迁到新模块并补上 `ToolResult` 里的图片

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:2743-2755`（删 `estimate_tokens`）
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:2794-2826`（重写 `estimate_prefill_tokens`）
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:8597-8644`（迁走 4 个旧常数测试 + 图片测试）

**Interfaces:**
- Consumes: `crate::token_estimate::estimate_request_tokens`、`crate::token_estimate::IMAGE_TOKEN_ESTIMATE`。
- Produces: `fn estimate_prefill_tokens(req: &ProviderRequest) -> u32`（私有，保持原名，`think_phase` 与测试都调用它）。

- [x] **Step 1: 写失败测试**

在 `agent.rs` 的 `mod tests` 里，把第 8596-8619 行的 4 个 `estimate_tokens_*` 测试**删除**（它们测的是旧常数，已迁到 `token_estimate` 模块）。保留并改写图片测试，追加一条 `ToolResult` 递归测试：

```rust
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
        };
        assert_eq!(
            estimate_prefill_tokens(&req),
            crate::token_estimate::IMAGE_TOKEN_ESTIMATE as u32
        );
    }
```

- [x] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib agent::tests::prefill_estimate_counts_images_inside_tool_results`
Expected: FAIL，`left: 0, right: 1844`（旧实现只累加 `ContentBlock::Text`）。

- [x] **Step 3: 写实现**

删除 `agent.rs:2743-2755` 的 `estimate_tokens` 整个函数。把 `estimate_prefill_tokens` 重写为：

```rust
/// 估算一次完整请求的 prefill：system + tools schema + 全部消息。
///
/// 口径与 `compact` 完全一致（同一个 `token_estimate` 模块），因此状态栏上的
/// `prefill` 与 auto-compact 的判据可以用同一个阈值互相校验。
fn estimate_prefill_tokens(req: &crate::provider::ProviderRequest) -> u32 {
    u32::try_from(crate::token_estimate::estimate_request_tokens(req)).unwrap_or(u32::MAX)
}
```

**删掉 Task 2 留下的兼容重导出**：`compact.rs` 里的 `pub use crate::token_estimate::IMAGE_TOKEN_ESTIMATE;` 及其注释。`agent.rs` 此时已不再引用 `crate::compact::IMAGE_TOKEN_ESTIMATE`（两处测试已改指 `crate::token_estimate`），所以可以安全删除。验证方式见 Step 4 的 `cargo build`——若报 `unused import: pub use crate::token_estimate::IMAGE_TOKEN_ESTIMATE`，说明还有引用没改干净，用 `grep -rn "compact::IMAGE_TOKEN_ESTIMATE" yi-agent-rs/crates` 找出来。

- [x] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib agent::tests::prefill_estimate`
Expected: 2 个测试 PASS。

Run: `cd yi-agent-rs && grep -rn "compact::IMAGE_TOKEN_ESTIMATE" crates`
Expected: 无输出。

Run: `cd yi-agent-rs && cargo build -p yi-agent-core`
Expected: 无警告（`estimate_tokens` 与兼容重导出都已删除，且无残留引用）。

- [x] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "fix(core): count images inside tool results in the prefill estimate"
```

---

### Task 4: `TokenUsage` 增加计费口径标记与 `prompt_total_tokens()`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/provider.rs:43-85`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/anthropic/stream.rs:230-236`、`:267-273`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs:224-230`、`openai/responses/stream.rs:291-300`
- Modify（补字段，共 21 处穷举构造）：`yi-agent-core/src/provider.rs:903,924,1309`、`yi-agent-app-server/src/server/tests/mod.rs:64`、`server/tests/side.rs:628`、`translate.rs:1453,1629,1684,1695,1762,1781`、`yi-agent-subagent/src/lib.rs:4143`、`yi-agent/src/tui/cost.rs:77,78,119,126`、`yi-agent/tests/eval/mod.rs:9`

**Interfaces:**
- Consumes: 无。
- Produces:
  - `TokenUsage { input_tokens: u32, output_tokens: u32, cache_creation_input_tokens: Option<u32>, cache_read_input_tokens: Option<u32>, reasoning_tokens: Option<u32>, input_tokens_exclude_cache: bool }`（新字段 `#[serde(skip)]`，默认 `false`）
  - `TokenUsage::prompt_total_tokens(&self) -> u32`

- [x] **Step 1: 写失败测试**

在 `provider.rs` 的 `mod tests` 里追加：

```rust
    #[test]
    fn prompt_total_equals_input_when_cache_is_already_included() {
        let u = TokenUsage {
            input_tokens: 1000,
            output_tokens: 20,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: Some(600),
            reasoning_tokens: None,
            input_tokens_exclude_cache: false,
        };
        assert_eq!(
            u.prompt_total_tokens(),
            1000,
            "OpenAI 的 prompt_tokens 已含缓存，不得再加"
        );
    }

    #[test]
    fn prompt_total_sums_cache_when_input_excludes_it() {
        let u = TokenUsage {
            input_tokens: 100,
            output_tokens: 0,
            cache_creation_input_tokens: Some(7),
            cache_read_input_tokens: Some(900),
            reasoning_tokens: None,
            input_tokens_exclude_cache: true,
        };
        assert_eq!(u.prompt_total_tokens(), 1007);
    }

    #[test]
    fn prompt_total_treats_missing_cache_as_zero() {
        let u = TokenUsage {
            input_tokens: 42,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
            reasoning_tokens: None,
            input_tokens_exclude_cache: true,
        };
        assert_eq!(u.prompt_total_tokens(), 42);
    }

    #[test]
    fn merge_snapshot_never_demotes_the_exclude_cache_marker() {
        let mut acc = TokenUsage {
            input_tokens: 100,
            cache_read_input_tokens: Some(900),
            input_tokens_exclude_cache: true,
            ..Default::default()
        };
        // Anthropic message_delta：input 为 0、标记未置（false）。
        acc.merge_snapshot(&TokenUsage {
            input_tokens: 0,
            output_tokens: 42,
            input_tokens_exclude_cache: false,
            ..Default::default()
        });
        assert!(
            acc.input_tokens_exclude_cache,
            "后到的事件不得把 true 冲回 false"
        );
        assert_eq!(acc.prompt_total_tokens(), 1000);
    }
```

- [x] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib provider::tests::prompt_total`
Expected: 编译失败 `error[E0609]: no field 'input_tokens_exclude_cache'`。

- [x] **Step 3: 加字段与访问器**

`provider.rs` 的 `TokenUsage` 结构体改为：

```rust
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cache_creation_input_tokens: Option<u32>,
    pub cache_read_input_tokens: Option<u32>,
    /// 推理模型消耗的 reasoning token（responses 提供；chat 常为 None）。
    pub reasoning_tokens: Option<u32>,
    /// `input_tokens` 是否**不含**缓存命中。
    ///
    /// Anthropic 原生为 `true`（真实 prompt 总量 = input + cache_read +
    /// cache_creation）；OpenAI 系为 `false`（`prompt_tokens` 已含缓存）。
    /// 只用于派生上下文占用口径，不参与计费、不落盘、不上线协议。
    #[serde(skip)]
    pub input_tokens_exclude_cache: bool,
}
```

在 `impl TokenUsage` 里追加：

```rust
    /// 本次请求的**完整 prompt 总量**（上下文占用口径）。
    ///
    /// 与 `input_tokens` 的区别只在 Anthropic 原生通道：那里的 `input_tokens`
    /// 不含缓存命中部分。OpenAI 系的 `prompt_tokens` 已经包含缓存，直接返回。
    pub fn prompt_total_tokens(&self) -> u32 {
        if !self.input_tokens_exclude_cache {
            return self.input_tokens;
        }
        self.input_tokens
            .saturating_add(self.cache_read_input_tokens.unwrap_or(0))
            .saturating_add(self.cache_creation_input_tokens.unwrap_or(0))
    }
```

`merge_snapshot` 末尾追加一行：

```rust
        // 同一次调用内标记恒定；OR 保证后到的事件（如 Anthropic
        // `message_delta`，只带 output）不会把 true 冲回 false。
        self.input_tokens_exclude_cache |= next.input_tokens_exclude_cache;
```

- [x] **Step 4: 更新生产代码的构造点**

`yi-agent-llm/src/anthropic/stream.rs` 两处（`message_delta` 约 `:230`、`message_start` 约 `:267`）**都**加 `input_tokens_exclude_cache: true,`：

```rust
                    return Ok(Some(ProviderEvent::Usage(TokenUsage {
                        input_tokens: 0,
                        output_tokens,
                        cache_creation_input_tokens: None,
                        cache_read_input_tokens: None,
                        reasoning_tokens: None,
                        input_tokens_exclude_cache: true,
                    })));
```

```rust
                Ok(Some(ProviderEvent::Usage(TokenUsage {
                    input_tokens,
                    output_tokens: 0,
                    cache_creation_input_tokens,
                    cache_read_input_tokens,
                    reasoning_tokens: None,
                    input_tokens_exclude_cache: true,
                })))
```

`openai/stream.rs:224` 与 `openai/responses/stream.rs:291` 的 `usage_from` 显式写 `input_tokens_exclude_cache: false`（`responses` 那处已有 `..Default::default()` 可不动，但显式写出更清楚——两者任选，本计划取显式）：

```rust
            events.push(ProviderEvent::Usage(TokenUsage {
                input_tokens: prompt_tokens,
                output_tokens: completion_tokens,
                cache_creation_input_tokens,
                cache_read_input_tokens,
                reasoning_tokens: None,
                input_tokens_exclude_cache: false,
            }));
```

- [x] **Step 5: 用编译器兜出全部遗漏构造点**

Run: `cd yi-agent-rs && cargo check --workspace --all-targets --all-features 2>&1 | grep -E "^error" | sort | uniq -c`

对报出的每个 `missing field 'input_tokens_exclude_cache'`，按下表补值（测试代码一律 `false`；`translate.rs` 里模拟 Anthropic 的用例按下一条规则）：

| 文件 | 位置 | 取值 |
| --- | --- | --- |
| `yi-agent-core/src/provider.rs` | `:903, :924, :1309` | `false` |
| `yi-agent-app-server/src/server/tests/mod.rs` | `:64` | `false` |
| `yi-agent-app-server/src/server/tests/side.rs` | `:628` | `false` |
| `yi-agent-app-server/src/translate.rs` | `:1453, :1629, :1684, :1695, :1762, :1781` | `false`，**但** `usage_merges_split_anthropic_events`（`:1684/:1695`）两处必须为 `true`（它模拟 Anthropic 两阶段事件） |
| `yi-agent-subagent/src/lib.rs` | `:4143` | `false` |
| `yi-agent/src/tui/cost.rs` | `:77, :78, :119, :126` | `false` |
| `yi-agent/tests/eval/mod.rs` | `:9` | `false` |

- [x] **Step 6: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib provider::tests`
Expected: 全 PASS，含新增的 4 条。

Run: `cd yi-agent-rs && cargo check --workspace --all-targets --all-features`
Expected: 0 error。

Run: `cd yi-agent-rs && cargo test -p yi-agent-llm --lib`
Expected: 全 PASS（Anthropic/OpenAI 用的 `..Default::default()` 不受影响）。

- [x] **Step 7: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A yi-agent-rs/crates
git commit -m "feat(core): track whether input_tokens excludes cache hits"
```

---

### Task 5: `Session` 的 compact 判据重构

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:38-64`（`Session` 字段与方法）
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:1538-1550`（发请求前写估算并清实测）
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:1712-1717`（收到 usage 时写完整口径）
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:2545-2560`（入口判据）
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:2640-2665`（复检 + 压缩后清理）

**Interfaces:**
- Consumes: Task 4 的 `TokenUsage::prompt_total_tokens()`。
- Produces:
  - `Session::compact_judge_tokens(&self) -> Option<u32>`
  - `Session::clear_token_tracking(&mut self)`
  - `Session::adopt_token_state(&mut self, other: &Session)`
  - `Session::last_output_tokens(&self) -> Option<u32>`、`Session::set_last_output_tokens(&mut self, Option<u32>)`
  - `Session::last_request_estimate(&self) -> Option<u32>`、`Session::set_last_request_estimate(&mut self, Option<u32>)`

- [x] **Step 1: 写失败测试**

在 `agent.rs` 的 `mod tests` 里追加（`Session` 是公开 API，可直接单测）：

```rust
    #[test]
    fn compact_judge_prefers_measured_prompt_plus_next_reply() {
        let mut session = Session::new();
        session.set_last_input_tokens(Some(1000));
        session.set_last_output_tokens(Some(200));
        session.set_last_request_estimate(Some(5000));
        assert_eq!(
            session.compact_judge_tokens(),
            Some(1200),
            "实测值优先，且要带上下一轮会多出来的那条回复"
        );
    }

    #[test]
    fn compact_judge_falls_back_to_the_local_estimate() {
        let mut session = Session::new();
        session.set_last_request_estimate(Some(5000));
        assert_eq!(session.compact_judge_tokens(), Some(5000));
    }

    #[test]
    fn compact_judge_is_none_without_any_measurement() {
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

    #[tokio::test(flavor = "multi_thread")]
    async fn measured_usage_replaces_the_estimate_for_the_next_judge() {
        let provider = ScriptedProvider::new(vec![vec![
            ProviderEvent::TextDelta("done".into()),
            ProviderEvent::Usage(TokenUsage {
                input_tokens: 777,
                output_tokens: 33,
                ..Default::default()
            }),
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            },
        ]]);
        let tools = ToolRegistry::new();
        let mut agent = Agent::new(
            Arc::new(provider),
            Arc::new(tools),
            AgentConfig::default(),
        );
        let events = collect_events(agent.run("hi".into()).await.unwrap());
        assert!(events.iter().any(|e| matches!(e, AgentEvent::Done { .. })));
        let session = agent.session();
        assert_eq!(session.last_input_tokens(), Some(777));
        assert_eq!(session.last_output_tokens(), Some(33));
        assert_eq!(session.compact_judge_tokens(), Some(810));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_turn_without_usage_falls_back_to_that_turn_s_own_estimate() {
        // Turn 1 有 Usage(200)。Turn 2 只发文本、不报 usage。
        // 旧实现里 Turn 2 之后 judge 仍是 200（Turn 1 的值）；新实现必须
        // 回落到 Turn 2 自己的请求估算，而不是被 Turn 1 遮蔽。
        let provider = ScriptedProvider::new(vec![
            vec![
                ProviderEvent::TextDelta("first".into()),
                ProviderEvent::Usage(TokenUsage {
                    input_tokens: 200,
                    output_tokens: 10,
                    ..Default::default()
                }),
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
        let tools = ToolRegistry::new();
        let mut agent = Agent::new(
            Arc::new(provider),
            Arc::new(tools),
            AgentConfig::default(),
        );
        let _ = collect_events(agent.run("one".into()).await.unwrap());
        let _ = collect_events(agent.run("two".into()).await.unwrap());
        let session = agent.session();
        assert_eq!(
            session.last_input_tokens(),
            None,
            "本轮没报 usage，实测值必须已被清空"
        );
        let estimate = session
            .last_request_estimate()
            .expect("每轮发请求前都会写入本地估算");
        assert!(estimate > 200, "兜底值应是 Turn 2 的真实请求体估算");
        assert_eq!(session.compact_judge_tokens(), Some(estimate));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn auto_compact_triggers_from_the_local_estimate_without_any_usage() {
        // 一个从不报 usage 的 provider：旧实现永不压缩，新实现必须压缩。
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
            compact_threshold: Some(1),
            ..Default::default()
        };
        let mut session = Session::new();
        session.push(Message::user("old1"));
        session.push(Message::assistant(vec![ContentBlock::Text("reply1".into())]));
        session.push(Message::user("old2"));
        session.push(Message::assistant(vec![ContentBlock::Text("reply2".into())]));
        let mut agent =
            Agent::new(Arc::new(provider), Arc::new(tools), config).with_session(session);

        let events = collect_events(agent.run("prompt".into()).await.unwrap());
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::AutoCompacting {
                    old_msg_count,
                    new_msg_count
                } if *old_msg_count > *new_msg_count
            )),
            "无 usage 也必须靠本地估算触发压缩，events: {events:?}"
        );
    }
```

- [x] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib agent::tests::compact_judge`
Expected: 编译失败 `no method named compact_judge_tokens`。

- [x] **Step 3: 给 `Session` 加字段与方法**

`agent.rs` 的 `Session` 改为：

```rust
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
```

`impl Session` 里新增（放在 `set_last_input_tokens` 之后）：

```rust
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
```

- [x] **Step 4: 接上 `think_phase` 的两处写入**

`agent.rs:1548` 附近改为：

```rust
            let prefill_estimate = estimate_prefill_tokens(&request);
            {
                // 本轮发请求前：记下本次估算，并清掉上一轮的实测值。
                // 若本轮 provider 不报 usage，下一轮的判据必须回落到这份估算，
                // 而不是被上一轮的旧实测值遮蔽。
                let mut current = session.lock().unwrap();
                current.set_last_request_estimate(Some(prefill_estimate));
                current.set_last_input_tokens(None);
                current.set_last_output_tokens(None);
            }
            let _ = tx.try_send(AgentEvent::EstimatedPrefill(prefill_estimate));
```

`agent.rs:1712` 附近改为：

```rust
    if let Some(usage) = last_usage {
        let mut current = session.lock().unwrap();
        current.set_last_input_tokens(Some(usage.prompt_total_tokens()));
        current.set_last_output_tokens(Some(usage.output_tokens));
    }
```

- [x] **Step 5: 统一 `maybe_auto_compact` 的两处读取**

入口（`agent.rs:2551-2555`）改为：

```rust
    let snapshot = session.lock().unwrap().clone();
    let judge = snapshot.compact_judge_tokens();
    if snapshot.last_input_tokens().is_none() {
        if let Some(estimate) = judge.filter(|tokens| *tokens >= threshold) {
            tracing::info!(
                threshold,
                estimate,
                "compact judge falling back to local estimate: provider reported no usage"
            );
        }
    }
    match judge {
        Some(tokens) if tokens >= threshold => {}
        _ => return (AutoCompact::Skipped, false),
    }
```

复检（`agent.rs:2640-2650`）改为：

```rust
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
```

- [x] **Step 6: 压缩成功后清三项**

`agent.rs:2656-2661` 的 `current.set_last_input_tokens(None);` 改为 `current.clear_token_tracking();`：

```rust
            {
                let mut current = session.lock().unwrap();
                current.replace_messages(new_messages.clone());
                current.clear_token_tracking();
            }
```

- [x] **Step 7: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib agent::tests`
Expected: 全 PASS。特别确认原有的 `auto_compact_*` 8 个测试仍绿（它们用 `Session::set_last_input_tokens(Some(...))` 直接把基线灌进去，语义未变）。

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib 'agent::tests::auto_compact_'`
Expected: 全 PASS。

- [x] **Step 8: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "fix(core): judge compaction on full prompt plus next reply, with a local fallback"
```

---

### Task 6: 冷恢复与清理路径对齐三字段

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs:24-33, :85-95, :165-175`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs:680-690`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs:190-197`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs:115-125`
- Modify: `yi-agent-rs/crates/yi-agent/src/session_store.rs:217-226`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:2170-2179, :2212, :2260, :2908, :3478, :3711, :3870, :3921, :3986, :5423`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs`（已有 `:1732` 用例，追加断言）

**Interfaces:**
- Consumes: Task 5 的 `Session::adopt_token_state`、`clear_token_tracking`、`set_last_output_tokens`；Task 8 尚未引入的 `TurnUsage.prompt_total_tokens`——**本任务先按「字段不存在」写**，Task 8 再加字段时这些调用点会一起改；为避免两次改同一行，本任务**只**改 `Session` 侧（`usage.input_tokens` → `prompt_total_tokens.unwrap_or(input_tokens)` 的部分留到 Task 8 一起做）。
- Produces: `yi-agent/src/session_store.rs` 的 `pub(crate) struct SeedUsage { pub prompt_total_tokens: u32, pub output_tokens: u32 }`；`load_seed() -> io::Result<(Vec<Message>, Option<SeedUsage>)>`。

> **执行顺序说明：** Task 8 会给 `TurnUsage` 加 `prompt_total_tokens: Option<u32>`。本任务里凡是**读** `TurnUsage` 来灌 `Session` 的地方，先写 `usage.input_tokens`，并在 Task 8 的 Step 6 统一切成 `usage.prompt_total_tokens.unwrap_or(usage.input_tokens)`。这样两个任务都能独立编译通过。

- [x] **Step 1: 写失败测试**

在 `yi-agent-app-server/src/server/tests/thread_lifecycle.rs` 的 `:1732` 附近那个已存在的用例中，追加三条断言（`loaded` 是刚 seed 好的 session）：

```rust
    #[test]
    fn restored_session_carries_the_full_compaction_baseline() {
        let mut loaded = yi_agent_core::Session::new();
        loaded.set_last_input_tokens(Some(1000));
        loaded.set_last_output_tokens(Some(250));
        loaded.set_last_request_estimate(Some(4000));

        let mut rebuilt = yi_agent_core::Session::new();
        rebuilt.adopt_token_state(&loaded);

        assert_eq!(rebuilt.compact_judge_tokens(), Some(1250));
        assert_eq!(rebuilt.last_request_estimate(), Some(4000));
    }
```

在 `yi-agent-rs/crates/yi-agent/src/session_store.rs` 的 `mod tests` 里追加：

```rust
    #[test]
    fn load_seed_reports_both_prompt_total_and_output() {
        use yi_agent_app_server::thread_store::TurnUsage;

        let dir = tempfile::TempDir::new().unwrap();
        let store = TuiSessionStore::create_new(
            dir.path(),
            "m",
            ThreadMode::Normal,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        )
        .unwrap();
        store
            .append_turn(
                &[],
                &[Message::user("hi")],
                Some(TurnUsage {
                    model: "m".into(),
                    input_tokens: 100,
                    output_tokens: 40,
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: 900,
                }),
                None,
            )
            .unwrap();

        let (_messages, usage) = store.load_seed().unwrap();
        let usage = usage.expect("seed must carry usage");
        assert_eq!(usage.prompt_total_tokens, 100, "OpenAI 口径：input 已含缓存");
        assert_eq!(usage.output_tokens, 40);
    }
```

> 该测试在 Task 8 之后会因 `TurnUsage` 多一个字段而需要补 `prompt_total_tokens: Some(100)`——Task 8 的 Step 6 一并处理。

- [x] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib restored_session_carries_the_full_compaction_baseline`
Expected: `adopt_token_state` 已存在（Task 5），此测试应立即通过；真正失败的是下面这条：
Run: `cd yi-agent-rs && cargo test -p yi-agent load_seed`
Expected: 编译失败 `expected Option<u32>, found Option<SeedUsage>`（`load_seed` 返回的第二个元素形状变了，调用方还没适配）或 `no field prompt_total_tokens`。

- [x] **Step 3: 改 `session_store.rs` 的种子形状**

```rust
/// resume 时带给新 session 的用量基线。
///
/// 两个字段都要：只带 prompt 会让恢复后的判据少算上一轮回复；只带 input 会在
/// Anthropic 原生通道上漏掉缓存命中部分。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SeedUsage {
    pub prompt_total_tokens: u32,
    pub output_tokens: u32,
}
```

`load_seed` 改为：

```rust
    pub fn load_seed(&self) -> std::io::Result<(Vec<Message>, Option<SeedUsage>)> {
        let loaded = self
            .store
            .load(&self.thread_id)?
            .ok_or_else(|| std::io::Error::other("thread disappeared"))?;
        let session = yi_agent_core::Session::from_messages(loaded.messages);
        let seed = yi_agent_core::forkable_messages(&session);
        let usage = loaded.usage.as_ref().map(|u| SeedUsage {
            // 旧日志没有派生字段时回退到 input_tokens（与今天的口径完全一致）。
            prompt_total_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
        });
        Ok((seed, usage))
    }
```

- [x] **Step 4: 改 `main.rs` 的种子透传**

`ResumeSeed`（`:2170`）字段改名：

```rust
pub(crate) struct ResumeSeed {
    /// 已按 `forkable_messages` 截断、可直接种进 `Session` 的转录。
    pub messages: Vec<yi_agent_core::Message>,
    /// 上次的完整 prompt 总量与 output，让 auto-compact 在首轮即生效。
    pub usage: Option<crate::session_store::SeedUsage>,
    /// 启动后立即发送的提示词。
    pub prompt: Option<String>,
    /// 已打开的 store（持有跨进程锁）。
    pub store: crate::session_store::TuiSessionStore,
}
```

三处构造/读取改为：

```rust
    let (messages, usage) = session.load_seed()?;
    run_agent_with_seed(
        cli,
        Some(ResumeSeed {
            messages,
            usage,
            prompt,
            store: session,
        }),
    )
```

`side_startup_source`（`:3471`）签名与实现改为：

```rust
fn side_startup_source(
    agent_config: &yi_agent_core::AgentConfig,
    provider: Arc<dyn Provider>,
    primary: std::path::PathBuf,
    initial_messages: &[yi_agent_core::Message],
    initial_usage: Option<crate::session_store::SeedUsage>,
) -> yi_agent_runtime::side_conversation::EffectiveSideSource {
    let mut seeded = yi_agent_core::Session::from_messages(initial_messages.to_vec());
    seed_session_usage(&mut seeded, initial_usage);
    side_source_snapshot_with_session(
        agent_config,
        provider,
        primary,
        Arc::new(std::sync::Mutex::new(seeded)),
    )
}

/// 把 resume 载入的用量基线灌进 session。两字段同源写入，避免一个有一个没有。
fn seed_session_usage(
    session: &mut yi_agent_core::Session,
    usage: Option<crate::session_store::SeedUsage>,
) {
    let Some(usage) = usage else { return };
    session.set_last_input_tokens(Some(usage.prompt_total_tokens));
    session.set_last_output_tokens(Some(usage.output_tokens));
}
```

`:2908`、`:3870` 两处 `session.set_last_input_tokens(seed_last_input)` / `initial.set_last_input_tokens(initial_last_input)` 改为 `seed_session_usage(&mut session, seed_usage)` / `seed_session_usage(&mut initial, initial_usage)`，相应变量改名。`:3711` 的元组元素 `seed.last_input_tokens` 改为 `seed.usage`。

`:3921`、`:3986` 两处 `/clear` 清理改为：

```rust
                            handle.lock().unwrap().replace_messages(Vec::new());
                            handle.lock().unwrap().clear_token_tracking();
```

`:5423` 的测试（`startup_side_source_carries_the_resumed_history`）把 `side_startup_source(...)` 的最后一个实参从 `session.last_input_tokens()` 改为 `None`——这条测试只验「历史能被继承」，不关心用量基线：

```rust
        let source = side_startup_source(
            &yi_agent_core::AgentConfig::default(),
            Arc::new(SideTestProvider),
            std::path::PathBuf::from("/tmp/proj"),
            session.messages(),
            None,
        );
```

- [x] **Step 5: 改 app-server 的三处恢复与两处清理**

`server/turn/command.rs:24-33`：

```rust
    if let Some(s) = session {
        agent.set_session_messages(s.messages().to_vec());
        // `set_session_messages` 只搬消息；用量基线必须一起搬，否则 resume 载入的
        // 判据在 live 句柄上归零，`maybe_auto_compact` 首轮直接短路。
        agent
            .session_handle()
            .lock()
            .unwrap()
            .adopt_token_state(&s);
    }
```

`:92` 与 `:173` 的 `set_last_input_tokens(None)` 改为 `clear_token_tracking()`（保留原有注释，把「换的是全新 Session（计数为 None）」改成「三项追踪一并清空」）。

`server/driver/launcher.rs:686`：

```rust
                        restored.set_last_input_tokens(Some(usage.input_tokens));
                        restored.set_last_output_tokens(Some(usage.output_tokens));
```

`server/driver_resume.rs:194`：

```rust
        if let Some(usage) = &loaded.usage {
            session.set_last_input_tokens(Some(usage.input_tokens));
            session.set_last_output_tokens(Some(usage.output_tokens));
        }
```

`rpc/thread/lifecycle/resume.rs:121`：

```rust
            if let Some(u) = &loaded.usage {
                session.set_last_input_tokens(Some(u.input_tokens));
                session.set_last_output_tokens(Some(u.output_tokens));
            }
```

- [x] **Step 6: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_lifecycle`
Expected: 全 PASS。

Run: `cd yi-agent-rs && cargo test -p yi-agent load_seed`
Expected: 2 个测试 PASS。

Run: `cd yi-agent-rs && cargo check --workspace --all-targets --all-features`
Expected: 0 error。

- [x] **Step 7: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A yi-agent-rs/crates
git commit -m "fix(core): carry the full compaction baseline across resume and clear"
```

---

### Task 7: app-server 派生通知字段 + ts 绑定

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs:619-644`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs:30-90, :208-226`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs:1597`（测试字面量）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs:588-610`
- Regenerate: `desktop/src/lib/generated/Notification.ts`、`NotificationEnvelope.ts`

**Interfaces:**
- Consumes: Task 4 的 `TokenUsage.input_tokens_exclude_cache`。
- Produces:
  - `Notification::TokenUsage { ..., prompt_total_tokens: u32 }`（wire 字段名 `prompt_total_tokens`）
  - `UsageSnapshot { ..., input_tokens_exclude_cache: bool }`

- [x] **Step 1: 写失败测试**

在 `translate.rs` 的 `mod tests` 里追加：

```rust
    #[test]
    fn anthropic_split_events_still_derive_a_full_prompt_total() {
        let mut t = translator();
        // message_start：input 不含缓存，标记为 true。
        let _ = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 0,
                cache_creation_input_tokens: Some(7),
                cache_read_input_tokens: Some(900),
                reasoning_tokens: None,
                input_tokens_exclude_cache: true,
            },
        });
        // message_delta：只带 output，标记为 false。
        let out = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 0,
                output_tokens: 42,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                reasoning_tokens: None,
                input_tokens_exclude_cache: false,
            },
        });
        match &out[0] {
            Notification::TokenUsage {
                input_tokens,
                prompt_total_tokens,
                output_tokens,
                ..
            } => {
                assert_eq!(*input_tokens, 100, "计费口径不变");
                assert_eq!(
                    *prompt_total_tokens, 1007,
                    "上下文口径必须是三项之和，且不被后到事件冲回 false"
                );
                assert_eq!(*output_tokens, 42);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn openai_prompt_total_equals_input_tokens() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 1234,
                output_tokens: 5,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: Some(600),
                reasoning_tokens: None,
                input_tokens_exclude_cache: false,
            },
        });
        match &out[0] {
            Notification::TokenUsage {
                prompt_total_tokens,
                input_tokens,
                ..
            } => {
                assert_eq!(*prompt_total_tokens, 1234);
                assert_eq!(*input_tokens, 1234);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }
```

- [x] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib translate::tests::anthropic_split_events_still_derive_a_full_prompt_total`
Expected: 编译失败 `no field prompt_total_tokens`。

- [x] **Step 3: 改 `UsageSnapshot` 与派生**

`translate.rs` 的 `UsageSnapshot` 加字段：

```rust
#[derive(Default)]
struct UsageSnapshot {
    model: String,
    input_tokens: u32,
    output_tokens: u32,
    cache_creation_input_tokens: u32,
    cache_read_input_tokens: u32,
    /// `input_tokens` 是否不含缓存命中（Anthropic 原生为 true）。
    input_tokens_exclude_cache: bool,
}
```

`merge` 两个分支各加一行：

```rust
    fn merge(&mut self, model: &str, usage: &TokenUsage) {
        self.model = model.to_string();
        if usage.input_tokens > 0 {
            // 新的一次调用:整体替换,防止上一调用字段残留。
            self.input_tokens = usage.input_tokens;
            self.output_tokens = usage.output_tokens;
            self.cache_creation_input_tokens = usage.cache_creation_input_tokens.unwrap_or(0);
            self.cache_read_input_tokens = usage.cache_read_input_tokens.unwrap_or(0);
            self.input_tokens_exclude_cache = usage.input_tokens_exclude_cache;
        } else {
            // 同一次调用的后续事件:只覆盖事件携带的字段。
            if usage.output_tokens > 0 {
                self.output_tokens = usage.output_tokens;
            }
            if let Some(v) = usage.cache_creation_input_tokens {
                self.cache_creation_input_tokens = v;
            }
            if let Some(v) = usage.cache_read_input_tokens {
                self.cache_read_input_tokens = v;
            }
            // 严禁直接赋值：Anthropic `message_delta` 的标记是 false，
            // 覆盖会把 `message_start` 的 true 冲掉。
            self.input_tokens_exclude_cache |= usage.input_tokens_exclude_cache;
        }
    }
```

`usage_notification()` 加派生字段：

```rust
            cache_read_input_tokens: self.usage.cache_read_input_tokens,
            prompt_total_tokens: if self.usage.input_tokens_exclude_cache {
                self.usage
                    .input_tokens
                    .saturating_add(self.usage.cache_read_input_tokens)
                    .saturating_add(self.usage.cache_creation_input_tokens)
            } else {
                self.usage.input_tokens
            },
```

- [x] **Step 4: 加协议字段**

`protocol.rs` 的 `Notification::TokenUsage` 在 `cache_read_input_tokens` 之后插入：

```rust
        /// 本轮最后一次调用的**完整 prompt 总量**（上下文占用口径）。
        ///
        /// 与 `input_tokens` 的区别只在 Anthropic 原生通道：后者不含缓存命中。
        /// 客户端用它算「上下文还剩多少」，用 `input_tokens` 算钱。
        prompt_total_tokens: u32,
```

- [x] **Step 5: 冷恢复回放透传**

`resume.rs:594` 的构造里加：

```rust
                cache_read_input_tokens: u.cache_read_input_tokens,
                prompt_total_tokens: u.prompt_total_tokens.unwrap_or(u.input_tokens),
```

（`TurnUsage.prompt_total_tokens` 在 Task 8 才加；本任务先写 `u.input_tokens`，Task 8 的 Step 6 改成上面的形式。若你按序执行到本任务时 Task 8 尚未做，这里写 `prompt_total_tokens: u.input_tokens,`。）

- [x] **Step 6: 补齐所有 `Notification::TokenUsage` 字面量**

Run: `cd yi-agent-rs && cargo check --workspace --all-targets --all-features 2>&1 | grep -E "^error" | sort | uniq -c`

对报错处补 `prompt_total_tokens: <对应值>`：`translate.rs` 的 9 处测试字面量按各自 `input_tokens`/缓存意图填（`usage_emits_token_usage` 填 `3`；`usage_carries_cache_tokens` 填 `140`；`usage_missing_cache_tokens_defaults_to_zero` 填其 input；其余同）。`protocol.rs:1597` 的序列化测试填 `300`，并在 `:1617` 附近追加断言：

```rust
        assert_eq!(v["params"]["prompt_total_tokens"], 300);
```

- [x] **Step 7: 重新生成 ts 绑定**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server export_bindings`
Expected: PASS，且 `desktop/src/lib/generated/Notification.ts`、`NotificationEnvelope.ts` 的 `thread/tokenUsage/updated` 变体里出现 `prompt_total_tokens: number`。

Run: `cd yi-agent-rs && git diff --stat -- ../desktop/src/lib/generated`
Expected: 恰好这两个文件有改动。**不要手改生成物。**

- [x] **Step 8: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib translate::tests`
Expected: 全 PASS（含新增 2 条）。

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib protocol::tests`
Expected: 全 PASS。

Run: `cd yi-agent-rs && cargo run -q --bin just -- bindings-check || just bindings-check`
Expected: exit 0（`git diff --exit-code` 无差异，因为生成物已提交在下一步）。

- [x] **Step 9: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/generated
git commit -m "feat(app-server): expose the full prompt total on the usage notification"
```

---

### Task 8: `TurnUsage` 落盘 `prompt_total_tokens` 并回填恢复口径

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs:203-215, :578-592`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:916-945`
- Modify: `yi-agent-rs/crates/yi-agent/src/turn_log.rs:69-99`
- Modify: 所有 `TurnUsage { .. }` 构造点（共 18 处，见 Step 4）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs:686`、`server/driver_resume.rs:194`、`rpc/thread/lifecycle/resume.rs:121`、`yi-agent/src/session_store.rs:224`（读口径切到派生字段）

**Interfaces:**
- Consumes: Task 7 的 `Notification::TokenUsage.prompt_total_tokens`。
- Produces: `TurnUsage { model, input_tokens, output_tokens, cache_creation_input_tokens, cache_read_input_tokens, prompt_total_tokens: Option<u32> }`。

- [x] **Step 1: 写失败测试**

在 `thread_store.rs` 的 `mod tests` 里追加（放在已有 `usage_total` 反序列化测试旁）：

```rust
    #[test]
    fn turn_usage_without_prompt_total_still_deserializes() {
        // 旧日志没有该字段：必须能读，且为 None（读侧回退 input_tokens）。
        let json = r#"{"model":"m","input_tokens":10,"output_tokens":2}"#;
        let u: TurnUsage = serde_json::from_str(json).unwrap();
        assert_eq!(u.prompt_total_tokens, None);
        assert_eq!(u.input_tokens, 10);
    }

    #[test]
    fn turn_usage_round_trips_prompt_total() {
        let u = TurnUsage {
            model: "m".into(),
            input_tokens: 10,
            output_tokens: 2,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 900,
            prompt_total_tokens: Some(910),
        };
        let json = serde_json::to_string(&u).unwrap();
        assert!(json.contains("\"prompt_total_tokens\":910"));
        let back: TurnUsage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.prompt_total_tokens, Some(910));
    }

    #[test]
    fn turn_usage_omits_prompt_total_when_absent() {
        let u = TurnUsage {
            model: "m".into(),
            input_tokens: 10,
            output_tokens: 2,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            prompt_total_tokens: None,
        };
        let json = serde_json::to_string(&u).unwrap();
        assert!(!json.contains("prompt_total_tokens"));
    }
```

- [x] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib turn_usage`
Expected: 编译失败 `no field prompt_total_tokens`。

- [x] **Step 3: 加字段**

`thread_store.rs` 的 `TurnUsage` 末尾追加：

```rust
    /// 该次调用的**完整 prompt 总量**；旧日志缺失时 `None`，读侧回退
    /// `input_tokens`（与修复前的行为一致）。累计行不写（不是单次请求口径）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_total_tokens: Option<u32>,
```

- [x] **Step 4: 补齐全部构造点**

Run: `cd yi-agent-rs && cargo check --workspace --all-targets --all-features 2>&1 | grep -E "^error" | sort | uniq -c`

按下表补（生产点必须区分快照/累计）：

| 文件 | 位置 | 取值 |
| --- | --- | --- |
| `server/driver/turn_driver.rs` | `:925`（`last_usage` 快照） | `prompt_total_tokens: Some(*prompt_total_tokens),`（在解构里加 `prompt_total_tokens,`） |
| `server/driver/turn_driver.rs` | `:935`（`turn_usage_total` 累计） | `prompt_total_tokens: None,` |
| `yi-agent/src/turn_log.rs` | `:77` 快照 | `prompt_total_tokens: Some(prompt_total_tokens),` |
| `yi-agent/src/turn_log.rs` | `:85` 累计 | `prompt_total_tokens: None,` |
| `thread_store.rs` | `:578` fork 的 `usage_total` | `prompt_total_tokens: None,` |
| `thread_store.rs` | `:2921, :2928, :2984, :3427, :3434` | `None`（测试） |
| `server/tests/thread_lifecycle.rs` | `:2701` | `None` |
| `server/session_driver_tests.rs` | `:825, :917, :1267, :1459, :1549, :1697, :1768` | `None` |
| `side_cold/tests.rs` | `:70` | `None` |

`turn_driver.rs` 的解构块需要显式取出新字段：

```rust
                                if let crate::protocol::Notification::TokenUsage {
                                    model,
                                    input_tokens,
                                    output_tokens,
                                    cache_creation_input_tokens,
                                    cache_read_input_tokens,
                                    prompt_total_tokens,
                                    ..
                                } = &n
                                {
                                    last_usage = Some(crate::thread_store::TurnUsage {
                                        model: model.clone(),
                                        input_tokens: *input_tokens,
                                        output_tokens: *output_tokens,
                                        cache_creation_input_tokens: *cache_creation_input_tokens,
                                        cache_read_input_tokens: *cache_read_input_tokens,
                                        prompt_total_tokens: Some(*prompt_total_tokens),
                                    });
```

`turn_log.rs` 同样在解构里加 `prompt_total_tokens,`，快照处写 `Some(prompt_total_tokens)`、累计处写 `None`。

- [x] **Step 5: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib turn_usage`
Expected: 3 个测试 PASS。

Run: `cd yi-agent-rs && cargo check --workspace --all-targets --all-features`
Expected: 0 error。

- [x] **Step 6: 读侧切到派生字段（回填 Task 6 与 Task 7 的占位）**

四处恢复路径与两处种子生成改为优先读派生字段：

```rust
// server/driver/launcher.rs
restored.set_last_input_tokens(Some(
    usage.prompt_total_tokens.unwrap_or(usage.input_tokens),
));
restored.set_last_output_tokens(Some(usage.output_tokens));

// server/driver_resume.rs
session.set_last_input_tokens(Some(
    usage.prompt_total_tokens.unwrap_or(usage.input_tokens),
));
session.set_last_output_tokens(Some(usage.output_tokens));

// rpc/thread/lifecycle/resume.rs
session.set_last_input_tokens(Some(
    u.prompt_total_tokens.unwrap_or(u.input_tokens),
));
session.set_last_output_tokens(Some(u.output_tokens));

// yi-agent/src/session_store.rs
prompt_total_tokens: u.prompt_total_tokens.unwrap_or(u.input_tokens),
```

`resume.rs` 通知回放处（Task 7 的占位）改为：

```rust
                prompt_total_tokens: u.prompt_total_tokens.unwrap_or(u.input_tokens),
```

并把 Task 6 的 `load_seed_reports_both_prompt_total_and_output` 测试里的 `TurnUsage` 字面量补上 `prompt_total_tokens: Some(100),`。

- [x] **Step 7: 跑全部相关测试**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib thread_lifecycle`
Run: `cd yi-agent-rs && cargo test -p yi-agent load_seed`
Run: `cd yi-agent-rs && cargo test -p yi-agent --lib turn_log`
Expected: 全 PASS。

- [x] **Step 8: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A yi-agent-rs/crates
git commit -m "feat(app-server): persist the full prompt total per turn"
```

---

### Task 9: TUI 与桌面端展示口径

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs:3213-3216`
- Modify: `desktop/src/lib/protocol.ts:173-255`
- Modify: `desktop/src/lib/session.ts:873-882`
- Modify: `desktop/src/lib/usageCommand.ts:90-97`
- Test: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`（`mod tests` 已有 `EstimatedPrefill(500)` 用例）、`desktop/src/lib/usageCommand.test.ts`、`desktop/src/lib/session.test.ts`、`desktop/src/lib/protocol.test.ts`

**Interfaces:**
- Consumes: Task 7 的 wire 字段 `prompt_total_tokens`；Task 4 的 `TokenUsage::prompt_total_tokens()`。
- Produces: `Usage { model, input, output, cacheRead, cacheWrite, promptTotal? }`；`BuildUsageReport` 的 `context.used` 取 `promptTotal ?? input`。

- [x] **Step 1: 写失败测试**

`desktop/src/lib/usageCommand.test.ts` 追加：

```ts
  it("uses the full prompt total for context occupancy when present", () => {
    const r = buildUsageReport(
      { ...base, input: 100, promptTotal: 1007 },
      totals,
      null,
      { compactThreshold: 160_000 },
    );
    // 上下文占用要含缓存命中；计费行仍用 input。
    expect(r.context).toEqual({ used: 1007, limit: 160_000 });
    expect(r.session.rows[0]).toEqual({ label: "Input", value: 1_234_567 });
  });

  it("falls back to input when the server predates the field", () => {
    const r = buildUsageReport(base, totals, null, { compactThreshold: 160_000 });
    expect(r.context).toEqual({ used: 12_345, limit: 160_000 });
  });
```

`desktop/src/lib/session.test.ts` 追加：

```ts
  it("maps prompt_total_tokens from the live usage notification", () => {
    const s = new Session();
    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t",
        model: "m",
        input_tokens: 100,
        output_tokens: 5,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 900,
        prompt_total_tokens: 1000,
        total_input_tokens: 100,
        total_output_tokens: 5,
        total_cache_creation_input_tokens: 0,
        total_cache_read_input_tokens: 900,
        subagent_input_tokens: 0,
        subagent_output_tokens: 0,
        subagent_cache_read_tokens: 0,
      },
    } as unknown as Notification);
    expect(s.usage?.promptTotal).toBe(1000);
    expect(s.usage?.input).toBe(100);
  });
```

`desktop/src/lib/protocol.test.ts` 追加：

```ts
  it("maps prompt_total_tokens on the cold-restore path", () => {
    const u = wireUsageToUsage({
      model: "m",
      input_tokens: 100,
      output_tokens: 5,
      cache_read_input_tokens: 900,
      prompt_total_tokens: 1000,
    });
    expect(u?.promptTotal).toBe(1000);
    expect(u?.input).toBe(100);
  });
```

TUI 侧在 `yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs` 的 `mod tests` 追加。`target_input` 是私有字段，测试与实现同模块，可直接读——比走 `interpolate` 的渐近渲染更确定：

```rust
    #[test]
    fn statusbar_prefill_uses_the_full_prompt_total() {
        let usage = yi_agent_core::TokenUsage {
            input_tokens: 100,
            output_tokens: 5,
            cache_creation_input_tokens: Some(7),
            cache_read_input_tokens: Some(900),
            reasoning_tokens: None,
            input_tokens_exclude_cache: true,
        };
        let mut state = StatusBarState::default();
        state.set_token_target(
            usage.prompt_total_tokens() as u64,
            usage.output_tokens as u64,
        );
        // 必须是完整 prompt 总量 1007，而不是 Anthropic 口径下的 100。
        assert_eq!(state.target_input, 1007);
    }
```

- [x] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/lib/usageCommand.test.ts`
Expected: FAIL —— `r.context.used` 是 `100`，期望 `1007`。

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib statusbar`
Expected: PASS。这条测试守的是「状态栏的输入口径」——它自己构造派生值，因此在 `app.rs` 接线之前就能通过；`app.rs` 的接线由 Step 4 的改动承担，并由 Step 5 的 `card`/`tui` 用例兜住。

- [x] **Step 3: 改 TUI**

`yi-agent-rs/crates/yi-agent/src/tui/app.rs:3213`：

```rust
        AgentEvent::Usage { model, usage } => {
            // 上下文占用口径：Anthropic 原生通道的 `input_tokens` 不含缓存命中，
            // 必须用派生值；OpenAI 系两者相等。`statusbar` 内部对 input 取 max，
            // 因此 Anthropic 后续那条 `input_tokens == 0` 的 message_delta 不会闪回 0。
            statusbar.set_token_target(
                usage.prompt_total_tokens() as u64,
                usage.output_tokens as u64,
            );
            cost.record(model, usage);
        }
```

- [x] **Step 4: 改前端三处**

`desktop/src/lib/protocol.ts`：

```ts
/** Token 用量(前端归一化后)。`cacheWrite` = 写入 cache,`cacheRead` = 命中 cache。 */
export interface Usage {
  model: string;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  /**
   * 完整 prompt 总量(上下文占用口径)。`input` 在 Anthropic 原生通道上不含缓存。
   * 老服务端不发送时为 `undefined`,展示层回退 `input`。
   */
  promptTotal?: number;
}
```

```ts
export interface WireUsage {
  model: string;
  input_tokens: number;
  output_tokens: number;
  cache_creation_input_tokens?: number;
  cache_read_input_tokens?: number;
  prompt_total_tokens?: number;
}
```

```ts
export function wireUsageToUsage(u: WireUsage | null | undefined): Usage | null {
  if (!u) return null;
  return {
    model: u.model,
    input: u.input_tokens,
    output: u.output_tokens,
    cacheRead: u.cache_read_input_tokens ?? 0,
    cacheWrite: u.cache_creation_input_tokens ?? 0,
    promptTotal: u.prompt_total_tokens,
  };
}
```

`desktop/src/lib/session.ts:874`：

```ts
      case "thread/tokenUsage/updated":
        this.usage = {
          model: notification.params.model,
          input: notification.params.input_tokens,
          output: notification.params.output_tokens,
          cacheWrite: notification.params.cache_creation_input_tokens ?? 0,
          cacheRead: notification.params.cache_read_input_tokens ?? 0,
          // 实时路径不走 `wireUsageToUsage`，必须在这里直接映射，
          // 否则活跃会话的 `promptTotal` 恒为 undefined。
          promptTotal: notification.params.prompt_total_tokens,
        };
```

`desktop/src/lib/usageCommand.ts:93`：

```ts
    // 上下文占用要含缓存命中；计费行（session/totals）继续用 `input`。
    context: { used: snapshot.promptTotal ?? snapshot.input, limit: contextLimit },
```

- [x] **Step 5: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/lib`
Expected: 全 PASS。

Run: `cd desktop && npx tsc --noEmit`
Expected: exit 0。

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::statusbar`
Expected: 全 PASS（含新断言）。

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib tui::app`
Expected: 全 PASS（`app.rs:3213` 的接线改动不破坏既有 `AgentEvent::Usage` 用例）。

- [x] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent/src/tui/app.rs desktop/src/lib
git commit -m "feat(tui,desktop): show the full prompt total as context occupancy"
```

---

### Task 10: 文档登记与全量验收

**Files:**
- Modify: `docs/project-management/yi-agent-core.md`
- Modify: `docs/project-management/README.md`（若计数变化）

**Interfaces:**
- Consumes: 前 9 个任务的全部产出。
- Produces: 无代码产出。

- [x] **Step 1: 在 `yi-agent-core.md` 登记**

在 `## Features` 列表末尾追加一行（保持既有格式，`[x]` + 可验证判据）：

```markdown
- [x] 唯一 token 估算器 — `crates/yi-agent-core/src/token_estimate.rs` 定义 `estimate_text_tokens` / `estimate_block_tokens` / `estimate_message_tokens` / `estimate_request_tokens`，常数 3.6 ASCII / 1.3 CJK / 1844 图片；`compact.rs` 与 `agent.rs` 均改调它，同一文本只有一个结果；`ToolResult` 递归计价，`view_image` 的图片不再漏算。验证：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core --lib -E 'test(token_estimate)'` → 7 passed — [设计](../superpowers/specs/2026-11-27-prefill-cot-accounting-design.md)
- [x] compact 判据按完整 prompt 总量 — `Session::compact_judge_tokens()`（`agent.rs`）优先用「上一轮 `prompt_total_tokens` + `output_tokens`」，provider 未报 usage 时回落到本轮本地 prefill 估算；`maybe_auto_compact` 入口与复检共用该读取口，压缩/`/clear`/`/compact` 后 `clear_token_tracking()` 清三项。验证：`cargo nextest run --all-features -p yi-agent-core --lib -E 'test(prefill_estimate) or test(compact_judge)'` → 5 passed — [设计](../superpowers/specs/2026-11-27-prefill-cot-accounting-design.md)
```

- [x] **Step 2: 更新模块索引计数**（实际 +3：32/34 → 35/37）

Run: `grep -n "yi-agent-core" docs/project-management/README.md`

若该行的「完成 / 总计」数字需要 +2，按实际条数修改。

- [x] **Step 3: 跑量化回归**（已跑：exit 0，三组 PASS，全集中位 0.980）

Run: `cd . && python3 scripts/prefill_accuracy.py`
Expected: `exit 0`，三组判定（全集、含加密 CoT、无加密 CoT）全部 PASS，全集 `est/real` 中位落在 `0.95–1.05`。

- [x] **Step 4: 跑全量 CI**（23 项逐道通过。`just test` 另修掉一条既有测试缺陷：`agent_tool_stream` 的 fixture 每轮都发 `tool_use`，一路跑到 `max_turns=5000`，单跑 159s、并发下必超时；改成只第一轮请求工具后 0.008s。余下 `quitting_one_frontend_leaves_the_others_work_running` 是 bug-list 已登记的既有并发 flake：单跑 3/3、同二进制 32/32 全绿，仅 `--workspace` 全量并发时命中，与本轮改动无关）

Run: `cd yi-agent-rs && just ci`
Expected: 全绿（23 道门禁）。特别注意 `bindings-check` 与 `msrv-check`。

Run: `cd desktop && npm test`
Expected: 全绿。

- [x] **Step 5: 提交**

```bash
cd .. && git add docs/project-management
git commit -m "docs: register the unified token estimator and the compaction judge fix"
```

- [ ] **Step 6: 合并**

按 `superpowers:finishing-a-development-branch` 执行：在 worktree 内 `git status` 确认干净 → 回主仓库 `git merge --no-ff docs/prefill-cot-accounting` → 在合并结果上再跑一次 `cd yi-agent-rs && just ci` → 删除分支与 worktree。

---

## Self-Review

**1. Spec 覆盖核对**

| Spec 段落 | 落在哪个任务 |
| --- | --- |
| §3.1 新模块 + 常数 + 迁移方式 | Task 1、Task 2、Task 3 |
| §3.2 `Thinking` 定价（四变体） | Task 1（`estimate_thinking_tokens` + 三态测试） |
| §3.3 `TokenUsage` 标记 + 派生 + merge `\|=` + 21 处构造点 | Task 4 |
| §3.4 prefill 显示取值 + `max` 语义 | Task 9（`statusbar` 的 `max` 未改，测试锁定） |
| §3.5 (a)(b)(c)(d) compact 四处修正 | Task 5（a/b/c/d 全在）、Task 6（恢复与清理路径） |
| §3.6 桌面端同步（通知字段 / 生成物 / 落盘 / 回放 / 前端） | Task 7、Task 8、Task 9 |
| §4 边界（溢出、旧日志、`serde(skip)`、测试替身） | Task 4（`saturating_add`）、Task 8（`serde(default)` + 旧日志测试） |
| §5.1 单元测试清单 | Task 1/2/3/4/5/7/8/9 各自的 Step 1 |
| §5.2 量化回归 | Task 10 Step 3（脚本已就绪，含三组显式门禁） |
| §5.3 手工验证 | Task 10 Step 4 后的人工确认（CI 无法覆盖真机通道） |
| §6 影响面清单 | 文件结构表逐条对应 |

**2. Placeholder 扫描**

- 无 TBD / TODO / "类似 Task N"。
- 唯一的「按报错补齐」是 Task 4 Step 5、Task 7 Step 6、Task 8 Step 4 的 `cargo check` 兜底——每处都给了**具体文件+行号+取值**的表格，编译器只用于确认没有遗漏，不是「自己看着办」。
- Task 6 与 Task 7 里对 `TurnUsage.prompt_total_tokens` 的**前向依赖**已显式标注「先写 `input_tokens`，Task 8 Step 6 切成派生值」，并给出了两段确切的最终代码。

**3. 类型一致性**

- `prompt_total_tokens()`（`TokenUsage` 方法，返回 `u32`）与 `prompt_total_tokens: Option<u32>`（`TurnUsage` 字段）、`prompt_total_tokens: u32`（wire 字段）、`promptTotal?: number`（前端）四处命名一致，语义分工在计划里各有一句说明。
- `Session::adopt_token_state` / `clear_token_tracking` / `compact_judge_tokens` 三个方法名在 Task 5 定义、Task 6 使用，完全一致。
- `SeedUsage { prompt_total_tokens, output_tokens }` 在 Task 6 定义，`main.rs` 的 `ResumeSeed.usage` 与 `side_startup_source` 的 `initial_usage` 都用同一类型。
- 估算函数名：`estimate_text_tokens` / `estimate_thinking_tokens` / `estimate_block_tokens` / `estimate_message_tokens` / `estimate_messages_tokens` / `estimate_request_tokens`，Task 1 定义，Task 2/3 引用，无别名。

**4. 已识别的风险**

- Task 5 在 `think_phase` 里加了一次 `session.lock()`：该处位于构建 `ProviderRequest` 之后、`provider.call_stream` 之前，作用域是同步块，不跨 `await`，不会与 `tokio::select!` 的取消路径死锁。
- Task 4 的 21 处构造点来自 `cargo check` 实测，但 `--all-features` 下拉起的可选 feature 测试可能再多出几处；以 Step 5 的编译结果为准。
- Task 10 的量化回归依赖本机真实日志（`~/.yi-agent/threads/*.jsonl`），在没有日志的机器上会报样本为空——此时应以 `just ci` 与单元测试为准，并在 PR 说明中注明未做真机回归。
