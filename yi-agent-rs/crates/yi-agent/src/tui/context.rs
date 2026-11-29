//! Rendering for `/context`: a Markdown view of the current context snapshot.
//!
//! All numbers and buckets come from `yi_agent_core::ContextStatus`; this module
//! only formats them. Keeping it free of session/lock access is deliberate —
//! `/context` must stay readable while a turn is running, so the snapshot is
//! taken by the caller and rendering is pure.

use yi_agent_core::{ContextStatus, ContextUsageSource};

use super::statusbar::format_thousands;

/// Cells in the ASCII progress bar. Fixed so the bar never widens the card.
const BAR_CELLS: usize = 20;

/// 百分比，保留一位小数。分母为 0 时返回 0（不 panic，也不臆造百分比）。
///
/// 返回的是「千分比」，整数运算避免浮点误差：`45.0%` → `450`。
fn percent_tenths(part: u32, whole: u32) -> u64 {
    if whole == 0 {
        return 0;
    }
    u64::from(part) * 1000 / u64::from(whole)
}

/// `450` → `45.0%`。
fn format_percent(part: u32, whole: u32) -> String {
    let tenths = percent_tenths(part, whole);
    format!("{}.{}%", tenths / 10, tenths % 10)
}

/// 20 格进度条。超过 100% 时封顶在 20 格，真实百分比由调用方另行展示。
fn progress_bar(used: u32, window: u32) -> String {
    let filled = if window == 0 {
        0
    } else {
        // 四舍五入到最近的格子；饱和乘法挡住 `used` 极大时的溢出。
        let numerator = u64::from(used) * BAR_CELLS as u64 + u64::from(window) / 2;
        (numerator / u64::from(window)) as usize
    };
    let filled = filled.min(BAR_CELLS);
    format!("[{}{}]", "█".repeat(filled), "░".repeat(BAR_CELLS - filled))
}

/// 标题行：`上下文状态（实测 · 默认窗口）`。默认窗口标签只在真的用了兜底值时出现。
fn title_line(status: &ContextStatus) -> String {
    let source = match status.used_source {
        ContextUsageSource::Measured => "实测",
        ContextUsageSource::Estimated => "估算",
    };
    if status.context_window_is_default {
        format!("上下文状态（{source} · 默认窗口）")
    } else {
        format!("上下文状态（{source}）")
    }
}

/// 概览：条 + 真实百分比 + `used / window`。
fn overview_line(status: &ContextStatus) -> String {
    format!(
        "{} {}  {} / {}",
        progress_bar(status.used_tokens, status.context_window),
        format_percent(status.used_tokens, status.context_window),
        format_thousands(u64::from(status.used_tokens)),
        format_thousands(u64::from(status.context_window)),
    )
}

/// 自动压缩余量行。三种状态互斥：已关闭 / 已达阈值 / 尚有余量。
fn compact_line(status: &ContextStatus) -> String {
    let window_remaining = format_thousands(u64::from(status.remaining_to_window));
    match status.compact_threshold {
        None => format!("自动压缩已关闭 · 距窗口上限余量 {window_remaining} tokens"),
        Some(threshold) => match status.remaining_to_compact {
            // 已达或超过阈值：`remaining_to_compact` 饱和为 0，不能再报「余量 0」。
            Some(0) => format!(
                "已超过自动压缩阈值（{}），将在下一轮前自动压缩 · 距窗口上限余量 {window_remaining} tokens",
                format_thousands(u64::from(threshold))
            ),
            Some(remaining) => format!(
                "距自动压缩余量 {} tokens · 距窗口上限余量 {window_remaining} tokens",
                format_thousands(u64::from(remaining))
            ),
            // 阈值存在时剩余量必然存在（core 保证同生同灭）；防御性兜底。
            None => format!("距窗口上限余量 {window_remaining} tokens"),
        },
    }
}

/// 策略摘要：模型、自动压缩阈值（含比例）、图片上限、保留思考、消息总数。
fn policy_line(status: &ContextStatus) -> String {
    let threshold = match (status.compact_threshold, status.compact_ratio) {
        (None, _) => "已关闭".to_string(),
        (Some(t), Some(ratio)) => format!("{}（{}%）", format_thousands(u64::from(t)), ratio),
        (Some(t), None) => format_thousands(u64::from(t)),
    };
    let images = match status.request_max_images {
        Some(limit) => format!("当前 {} / 上限 {} 张", status.breakdown.images.count, limit),
        None => format!("当前 {} 张", status.breakdown.images.count),
    };
    let thinking = if status.preserve_thinking {
        "开"
    } else {
        "关"
    };
    format!(
        "模型: {} · 自动压缩阈值: {threshold} · 图片上限: {images} · 保留思考: {thinking} · 消息总数: {}",
        status.model, status.message_count
    )
}

/// 组成拆解表。占比统一以 `estimated_total_tokens` 为分母，各行之和为 100%。
fn breakdown_table(status: &ContextStatus) -> String {
    let b = &status.breakdown;
    let total = status.estimated_total_tokens;
    let row = |label: String, count: String, tokens: u32| {
        format!(
            "| {label} | {count} | {} | {} |\n",
            format_thousands(u64::from(tokens)),
            format_percent(tokens, total)
        )
    };

    let mut out = String::from("| 分类 | 数量 | 估算 Token | 占比 |\n");
    out.push_str("| --- | --- | ---: | ---: |\n");
    out.push_str(&row(
        "System Prompt".to_string(),
        "—".to_string(),
        b.system_prompt_tokens,
    ));
    out.push_str(&row(
        "内置工具".to_string(),
        format!("{} 个", b.builtin_tools.count),
        b.builtin_tools.tokens,
    ));
    out.push_str(&row(
        "MCP 工具".to_string(),
        format!("{} 个", b.mcp_tools.count),
        b.mcp_tools.tokens,
    ));
    out.push_str(&row(
        "用户消息".to_string(),
        format!("{} 条", b.user_messages.count),
        b.user_messages.tokens,
    ));
    // thinking 是助手桶的子集，只在 > 0 时附注，避免常态噪音。
    let assistant_count = if b.assistant_messages.thinking_tokens > 0 {
        format!(
            "{} 条（含 thinking {}）",
            b.assistant_messages.count,
            format_thousands(u64::from(b.assistant_messages.thinking_tokens))
        )
    } else {
        format!("{} 条", b.assistant_messages.count)
    };
    out.push_str(&row(
        "助手消息".to_string(),
        assistant_count,
        b.assistant_messages.tokens,
    ));
    out.push_str(&row(
        "工具调用与结果".to_string(),
        format!("{} 次", b.tool_activity.count),
        b.tool_activity.tokens,
    ));
    out.push_str(&row(
        "图片".to_string(),
        format!("{} 张", b.images.count),
        b.images.tokens,
    ));
    // 总计行加粗：它是 7 桶的精确和，也是各分段占比的分母。
    let total_percent = if total > 0 { "100.0%" } else { "0.0%" };
    out.push_str(&format!(
        "| **估算总计** | **—** | **{}** | **{total_percent}** |\n",
        format_thousands(u64::from(total)),
    ));
    out
}

/// 把一份上下文快照渲染成 Markdown（推入 `HistoryCell::Markdown`）。
pub fn render_context_status(status: &ContextStatus) -> String {
    let mut out = String::new();
    out.push_str(&title_line(status));
    out.push_str("\n\n");
    out.push_str(&overview_line(status));
    out.push('\n');
    out.push_str(&compact_line(status));
    out.push_str("\n\n");
    out.push_str(&breakdown_table(status));
    out.push('\n');
    out.push_str(&policy_line(status));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use yi_agent_core::{AssistantContextBucket, ContextBreakdown, ContextBucket};

    fn bucket(tokens: u32, count: u32) -> ContextBucket {
        ContextBucket { tokens, count }
    }

    /// 实测态基线：7 桶之和 = estimated_total，used 取实测值。
    fn measured_status() -> ContextStatus {
        let breakdown = ContextBreakdown {
            system_prompt_tokens: 10_000,
            builtin_tools: bucket(4_000, 24),
            mcp_tools: bucket(1_000, 3),
            user_messages: bucket(2_000, 12),
            assistant_messages: AssistantContextBucket {
                tokens: 3_000,
                thinking_tokens: 1_200,
                count: 8,
            },
            tool_activity: bucket(5_000, 30),
            images: bucket(3_688, 2),
        };
        let estimated_total = 10_000 + 4_000 + 1_000 + 2_000 + 3_000 + 5_000 + 3_688;
        ContextStatus {
            model: "claude-sonnet-4-5".into(),
            used_tokens: 90_000,
            used_source: ContextUsageSource::Measured,
            estimated_total_tokens: estimated_total,
            context_window: 200_000,
            context_window_is_default: false,
            compact_threshold: Some(160_000),
            compact_ratio: Some(80),
            remaining_to_window: 110_000,
            remaining_to_compact: Some(70_000),
            request_max_images: Some(3),
            preserve_thinking: true,
            message_count: 20,
            breakdown,
        }
    }

    #[test]
    fn renders_measured_state_with_every_section() {
        let text = render_context_status(&measured_status());

        assert!(text.starts_with("上下文状态（实测）"), "{text}");
        assert!(!text.contains("默认窗口"), "explicit window: {text}");
        assert!(text.contains("90,000 / 200,000"), "{text}");
        assert!(text.contains("45.0%"), "{text}");
        assert!(
            text.contains("距自动压缩余量 70,000 tokens · 距窗口上限余量 110,000 tokens"),
            "{text}"
        );
        // 表头 + 7 个分段行 + 总计行。
        assert!(
            text.contains("| 分类 | 数量 | 估算 Token | 占比 |"),
            "{text}"
        );
        for label in [
            "System Prompt",
            "内置工具",
            "MCP 工具",
            "用户消息",
            "助手消息",
            "工具调用与结果",
            "图片",
        ] {
            assert!(text.contains(label), "missing {label}: {text}");
        }
        assert!(text.contains("**估算总计**"), "{text}");
        // 助手行带 thinking 附注（1,200 有千位分隔）。
        assert!(text.contains("8 条（含 thinking 1,200）"), "{text}");
        // 策略摘要五项齐全。
        assert!(text.contains("模型: claude-sonnet-4-5"), "{text}");
        assert!(text.contains("自动压缩阈值: 160,000（80%）"), "{text}");
        assert!(text.contains("图片上限: 当前 2 / 上限 3 张"), "{text}");
        assert!(text.contains("保留思考: 开"), "{text}");
        assert!(text.contains("消息总数: 20"), "{text}");
    }

    #[test]
    fn empty_session_renders_estimated_baseline_with_zero_percentages() {
        // 只有静态基线（system + builtin + mcp），无消息、无实测值。
        let breakdown = ContextBreakdown {
            system_prompt_tokens: 5_000,
            builtin_tools: bucket(2_000, 10),
            mcp_tools: bucket(0, 0),
            ..Default::default()
        };
        let status = ContextStatus {
            model: "m".into(),
            used_tokens: 7_000,
            used_source: ContextUsageSource::Estimated,
            estimated_total_tokens: 7_000,
            context_window: 0,
            context_window_is_default: true,
            compact_threshold: Some(160_000),
            compact_ratio: Some(80),
            remaining_to_window: 0,
            remaining_to_compact: Some(153_000),
            request_max_images: None,
            preserve_thinking: true,
            message_count: 0,
            breakdown,
        };
        let text = render_context_status(&status);

        assert!(text.starts_with("上下文状态（估算 · 默认窗口）"), "{text}");
        // window == 0：不 panic，百分比按 0 报。
        assert!(text.contains("0.0%"), "{text}");
        assert!(text.contains("0 / 0"), "{text}");
        // 用户/助手/工具/图片都是 0 token → 0.0%，总计 100%（非零总量）。
        assert!(text.contains("| 用户消息 | 0 条 | 0 | 0.0% |"), "{text}");
        assert!(text.contains("图片上限: 当前 0 张"), "{text}");
        // 空基线不出 thinking 附注。
        assert!(!text.contains("含 thinking"), "{text}");
    }

    #[test]
    fn compact_disabled_reports_closed_and_no_ratio() {
        let mut status = measured_status();
        status.compact_threshold = None;
        status.compact_ratio = Some(80);
        status.remaining_to_compact = None;

        let text = render_context_status(&status);
        assert!(
            text.contains("自动压缩已关闭 · 距窗口上限余量 110,000 tokens"),
            "{text}"
        );
        assert!(text.contains("自动压缩阈值: 已关闭"), "{text}");
        assert!(text.contains("110,000"), "{text}");
    }

    #[test]
    fn over_window_saturates_bar_and_reports_real_percentage() {
        let mut status = measured_status();
        status.used_tokens = 250_000;
        status.remaining_to_window = 0;
        status.remaining_to_compact = Some(0);

        let text = render_context_status(&status);
        // 真实百分比照实报，条封顶 20 格。
        assert!(text.contains("125.0%"), "{text}");
        assert!(
            text.contains(&format!("[{}]", "█".repeat(BAR_CELLS))),
            "{text}"
        );
        assert!(!text.contains('░'), "bar must be saturated: {text}");
        assert!(text.contains("250,000 / 200,000"), "{text}");
        assert!(
            text.contains("已超过自动压缩阈值（160,000），将在下一轮前自动压缩"),
            "{text}"
        );
    }

    #[test]
    fn thinking_annotation_is_absent_when_zero() {
        let mut status = measured_status();
        status.breakdown.assistant_messages.thinking_tokens = 0;

        let text = render_context_status(&status);
        assert!(text.contains("| 助手消息 | 8 条 |"), "{text}");
        assert!(!text.contains("含 thinking"), "{text}");
    }

    #[test]
    fn bar_and_percentages_do_not_panic_on_zero_window() {
        let mut status = measured_status();
        status.context_window = 0;
        status.used_tokens = 0;
        status.remaining_to_window = 0;

        let text = render_context_status(&status);
        assert!(text.contains("0.0%"), "{text}");
        assert!(
            text.contains(&format!("[{}]", "░".repeat(BAR_CELLS))),
            "{text}"
        );
    }
}
