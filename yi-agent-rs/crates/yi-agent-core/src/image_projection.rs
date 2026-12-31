//! 请求体图片投影：把超限的历史图片按无损失→有损失的顺序降级。
//!
//! 为什么需要它：网关按**字节**拒绝请求（413 `upstream_error`），而 auto-compact
//! 按 **token** 触发（`compact_threshold`）。长会话里内联图片的 base64 可达几十
//! MB，token 估算却按每张 1844 计（`token_estimate::IMAGE_TOKEN_ESTIMATE`），两个口径
//! 相差约三个数量级，于是压缩永不触发、请求直接超限。
//!
//! 本模块只在**发送副本**上做投影：`Session` 持有的历史与落盘的 `.jsonl` 逐字
//! 不变。桌面端按 `path` 走 `image/read` 读回原图渲染，所以缩小或替换模型侧的
//! base64 对界面零影响。

use crate::message::{ContentBlock, ImageSource, Message, Role};

/// 投影阈值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectionLimits {
    /// 超过它就开始去重（无损）。
    pub soft_limit: usize,
    /// 超过它才允许有损降级（缩放、占位）。
    pub hard_limit: usize,
    /// 保留原始分辨率的最近图片张数（按不同 `path` 计）。
    pub keep_full_images: usize,
    /// 单请求图片张数上限；`None` = 不限（未探测）。超过它时按「最新优先」
    /// 把更旧的图换成占位文字。
    ///
    /// 这是**协议**约束而非体积优化：上游网关按张数直接 400，超了请求发不
    /// 出去，与字节多少无关。
    pub max_images: Option<usize>,
    /// 第 2 级缩放的目标长边。默认 `DOWNSCALE_MAX_EDGE`；调用方按用户的
    /// `vision.max_image_dimension` 传 `DOWNSCALE_MAX_EDGE.min(用户上限)`，
    /// 这样用户把上限设到 1024 以下时二次降级不会反向放大。
    pub downscale_max_edge: u32,
}

impl Default for ProjectionLimits {
    fn default() -> Self {
        Self {
            soft_limit: 2 * 1024 * 1024,
            hard_limit: 8 * 1024 * 1024,
            keep_full_images: 3,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        }
    }
}

/// 一次投影实际执行到哪一级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionStep {
    /// 未超软阈值，原样发送。
    AsIs,
    /// 只做了同 `path` 去重。
    Deduped,
    /// 去重后仍超硬阈值，把更旧的图缩小。
    Downscaled,
    /// 因张数超限而裁剪（执行于字节阶梯之前）。
    ///
    /// 排在 `Downscaled` 之后：裁剪是整张图消失，比缩图更重。
    Trimmed,
    /// 缩小后仍超硬阈值（或无法缩小），把更旧的图换成占位文字。
    Placeheld,
}

impl ProjectionStep {
    /// 损失程度排序。多个阶段都可能触发，最终只留最重的那一级。
    fn severity(self) -> u8 {
        match self {
            ProjectionStep::AsIs => 0,
            ProjectionStep::Deduped => 1,
            ProjectionStep::Downscaled => 2,
            ProjectionStep::Trimmed => 3,
            ProjectionStep::Placeheld => 4,
        }
    }

    /// 只在更重时替换。后发生的轻量阶段（如某张图缩得动）不得覆盖先前
    /// 更重的结论（如另一张图已经被整张拿掉）。
    fn raise(&mut self, candidate: ProjectionStep) {
        if candidate.severity() > self.severity() {
            *self = candidate;
        }
    }
}

/// 把一张内联图片缩小到指定长边。
///
/// 实现放在能依赖图像编解码库的 crate（`yi-agent-tools`）里；`core` 只声明
/// 接口，未注入时第 2 级自动退化为第 3 级（占位）。
pub trait ImageDownscaler: Send + Sync {
    /// 返回 `(新 base64, 新 media_type)`；`None` 表示这张图无法缩放。
    fn downscale(&self, data: &str, media_type: &str, max_edge: u32) -> Option<(String, String)>;
}

impl std::fmt::Debug for dyn ImageDownscaler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 具体实现可能在 tools 侧、且持有缓存，打印类型名意义不大。
        f.write_str("<dyn ImageDownscaler>")
    }
}

/// 第 2 级缩放的目标长边。
pub const DOWNSCALE_MAX_EDGE: u32 = 1024;

/// 投影判定结果。`messages` 是可直接拿去序列化的副本。
#[derive(Debug, Clone)]
pub struct Projection {
    pub messages: Vec<Message>,
    pub step: ProjectionStep,
    /// 投影前的序列化字节数。
    pub bytes_before: usize,
    /// 投影后的序列化字节数。
    pub bytes_after: usize,
    /// 被替换为占位的图片数。
    pub placeheld: usize,
    /// 被要求缩小（但未在此处执行）的图片数。
    pub downscaled: usize,
}

/// 一处内联图片在消息树中的位置。
#[derive(Debug, Clone, Copy)]
struct ImageOccurrence {
    message: usize,
    /// 顶层 `content` 里的下标。
    block: usize,
    /// `ToolResult` 内层下标；顶层图片为 `None`。
    inner: Option<usize>,
    payload_len: usize,
}

fn collect_images(messages: &[Message]) -> Vec<ImageOccurrence> {
    let mut found = Vec::new();
    for (message_index, message) in messages.iter().enumerate() {
        for (block_index, block) in message.content.iter().enumerate() {
            match block {
                ContentBlock::Image {
                    source: ImageSource::Base64 { data, .. },
                    ..
                } => found.push(ImageOccurrence {
                    message: message_index,
                    block: block_index,
                    inner: None,
                    payload_len: data.len(),
                }),
                ContentBlock::ToolResult { content, .. } => {
                    for (inner_index, inner) in content.iter().enumerate() {
                        if let ContentBlock::Image {
                            source: ImageSource::Base64 { data, .. },
                            ..
                        } = inner
                        {
                            found.push(ImageOccurrence {
                                message: message_index,
                                block: block_index,
                                inner: Some(inner_index),
                                payload_len: data.len(),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }
    found
}

impl Message {
    /// 借用某一处图片块（按 `ImageOccurrence` 定位）。
    fn image_at(&self, occurrence: &ImageOccurrence) -> Option<&ContentBlock> {
        let outer = self.content.get(occurrence.block)?;
        match occurrence.inner {
            None => Some(outer),
            Some(inner) => match outer {
                ContentBlock::ToolResult { content, .. } => content.get(inner),
                _ => None,
            },
        }
    }
}

/// 把某一处图片替换成占位文字块，返回被释放的字节数。
fn placeholder_at(
    messages: &mut [Message],
    occurrence: &ImageOccurrence,
    label: &str,
) -> Option<usize> {
    let replacement_len = label.len() + 16; // JSON 引号与字段开销的保守估计
    let message = messages.get_mut(occurrence.message)?;
    let outer = message.content.get_mut(occurrence.block)?;
    let slot = match occurrence.inner {
        None => outer,
        Some(inner) => match outer {
            ContentBlock::ToolResult { content, .. } => content.get_mut(inner)?,
            _ => return None,
        },
    };
    *slot = ContentBlock::Text(label.to_string());
    Some(occurrence.payload_len.saturating_sub(replacement_len))
}

/// 把历史投影成一份更小的请求副本。
///
/// 顺序严格按「无损失 → 有损失」：
///
/// 1. 未超 `soft_limit`：一个字节都不动（`AsIs`）。
/// 2. 超软阈值：同 `path` 只保留**最新**一份完整图，更早的换成占位
///    （`Deduped`）。模型看过同一张图，重复副本没有任何信息增益。
/// 3. 仍超 `hard_limit`：最近 `keep_full_images` 张之外的图换成占位
///    （`Placeheld`）。没有 `path` 的图**永不替换**——模型无法按需重取，
///    换掉就是永久丢失，宁可让它超限交上层决定。
///
/// 传入的 `messages` 不会被修改。
pub fn project(messages: &[Message], limits: &ProjectionLimits) -> Projection {
    project_with(messages, limits, None)
}

/// 带缩放实现的投影。`downscaler` 为 `None` 时跳过第 2 级直接走占位。
pub fn project_with(
    messages: &[Message],
    limits: &ProjectionLimits,
    downscaler: Option<&dyn ImageDownscaler>,
) -> Projection {
    let mut projected = messages.to_vec();
    let bytes_before = serde_json::to_vec(&projected).map(|v| v.len()).unwrap_or(0);

    let mut placeheld = 0usize;
    let mut freed = 0usize;
    let mut step = ProjectionStep::AsIs;

    // 级别 0：张数裁剪。硬协议约束，先于字节阶梯执行——一张图有多小都不影响
    // 上游的数数，超了就是 400。
    //
    // 名额分配（从**最新**往旧数，用满即止）：
    // - 有 `path` 的图按 path 计名额，同一张图的旧副本与正本共享一个名额；
    // - 无 `path` 的图**每张各占一个名额**：它们无法按需重取，不能互相顶替。
    //
    // 名额用满后**按块数**继续裁到上限为止：上游数的是请求体里实际有几个图片
    // 块，不是有几个不同 path。同一张图发两遍照样算两张，所以「只裁不同 path」
    // 治不了这个错误——必须把块数真正压到上限内。
    //
    // 后裁掉的是较旧的副本：先保证「每个不同的图至少留最新的那份」，再用剩余
    // 名额保留冗余副本。信息损失只有一种：同一张图的旧副本。
    //
    // 这条路径**可以**替换无 path 的图，与字节阶梯「无 path 永不替换」并不矛盾：
    // 那条挡的是「为了省字节丢掉不可重取的信息」；张数超限时请求根本发不出去，
    // 留个占位至少还告诉模型「这里原本有图」。
    if let Some(max_images) = limits.max_images {
        let occurrences = collect_images(&projected);

        // 第一遍：每个不同 path 只保留最新的那份。
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut survivors: Vec<ImageOccurrence> = Vec::new();
        for occurrence in occurrences.iter().rev() {
            match image_path_at(&projected, occurrence) {
                Some(path) => {
                    if seen.insert(path) {
                        survivors.push(*occurrence);
                    }
                }
                // 无 path：没有「同一张图」的概念，每张都算独立幸存者。
                None => survivors.push(*occurrence),
            }
        }

        // 第二遍：从最新的幸存者往下数名额，数满为止。幸存者已按时间倒序。
        let keep: std::collections::HashSet<(usize, usize, Option<usize>)> = survivors
            .iter()
            .take(max_images)
            .map(|o| (o.message, o.block, o.inner))
            .collect();

        for occurrence in &occurrences {
            let key = (occurrence.message, occurrence.block, occurrence.inner);
            if keep.contains(&key) {
                continue;
            }
            let label = image_path_at(&projected, occurrence)
                .map(|path| placeholder(&path))
                .unwrap_or_else(|| "[图片已省略]".to_string());
            if let Some(bytes) = placeholder_at(&mut projected, occurrence, &label) {
                freed += bytes;
                placeheld += 1;
                step.raise(ProjectionStep::Trimmed);
            }
        }
    }

    // 级别 1：同 path 去重，保留最新一份。
    if bytes_before > limits.soft_limit {
        let mut seen = std::collections::HashSet::new();
        let occurrences = collect_images(&projected);
        for occurrence in occurrences.iter().rev() {
            let Some(path) = image_path_at(&projected, occurrence) else {
                continue;
            };
            if seen.insert(path.clone()) {
                continue; // 最新一份，保留
            }
            if let Some(bytes) = placeholder_at(&mut projected, occurrence, &placeholder(&path)) {
                freed += bytes;
                placeheld += 1;
            }
        }
    }

    // 超软阈值即记 Deduped：即使没有可去重的副本，这一步也是「按去重口径处理过」
    // 的证据（与阶梯上线前的语义一致）。
    if bytes_before > limits.soft_limit {
        step.raise(ProjectionStep::Deduped);
    }

    // 级别 2/3：仍超硬阈值时，从**最旧**的图开始逐张降级，每降一张就检查
    // 是否已回到硬阈值内，收敛即停 —— 降级是有损的，能少降一张就少降一张。
    //
    // 先缩小、缩不动才占位（占位等于让模型彻底看不见这张图）。`keep_full_images`
    // 只用于**第一轮**：最近 N 张不同 path 的图优先保住原分辨率，但若缩小其余
    // 图片仍不收敛，这些「受保护」的图也按同一顺序降级——否则在「每张图都
    // 3.9 MB、硬阈值 8 MB」的形状下，保住 3 张原图就已 11.7 MB，阶梯不收敛，
    // 413 照旧发生。
    let mut downscaled = 0usize;
    let mut remaining = bytes_before.saturating_sub(freed);
    if remaining > limits.hard_limit {
        let mut protected: std::collections::HashSet<String> = std::collections::HashSet::new();
        // 从最新往旧数出受保护的 path（第一轮跳过它们）。
        for occurrence in collect_images(&projected).iter().rev() {
            if protected.len() >= limits.keep_full_images {
                break;
            }
            if let Some(path) = image_path_at(&projected, occurrence) {
                protected.insert(path);
            }
        }

        // 两轮：第一轮跳过受保护的原图，第二轮连它们一起降级。
        for allow_protected in [false, true] {
            if remaining <= limits.hard_limit {
                break;
            }
            for occurrence in collect_images(&projected) {
                if remaining <= limits.hard_limit {
                    break;
                }
                if !allow_protected
                    && let Some(path) = image_path_at(&projected, &occurrence)
                    && protected.contains(&path)
                {
                    continue;
                }
                if let Some(downscaler) = downscaler
                    && let Some(saved) = downscale_at(
                        &mut projected,
                        &occurrence,
                        downscaler,
                        limits.downscale_max_edge,
                    )
                {
                    remaining = remaining.saturating_sub(saved);
                    downscaled += 1;
                    step.raise(ProjectionStep::Downscaled);
                    continue;
                }
                // 缩不了（无实现 / 解码失败 / 缩了不省字节）才占位。
                if let Some(path) = image_path_at(&projected, &occurrence)
                    && let Some(bytes) =
                        placeholder_at(&mut projected, &occurrence, &placeholder(&path))
                {
                    remaining = remaining.saturating_sub(bytes);
                    placeheld += 1;
                    step.raise(ProjectionStep::Placeheld);
                }
            }
        }
    }

    let bytes_after = remaining;
    Projection {
        messages: projected,
        step,
        bytes_before,
        bytes_after,
        placeheld,
        downscaled,
    }
}
/// 就地缩小一处图片块，返回释放的字节数。
fn downscale_at(
    messages: &mut [Message],
    occurrence: &ImageOccurrence,
    downscaler: &dyn ImageDownscaler,
    max_edge: u32,
) -> Option<usize> {
    let message = messages.get_mut(occurrence.message)?;
    let outer = message.content.get_mut(occurrence.block)?;
    let slot = match occurrence.inner {
        None => outer,
        Some(inner) => match outer {
            ContentBlock::ToolResult { content, .. } => content.get_mut(inner)?,
            _ => return None,
        },
    };
    let ContentBlock::Image {
        source: ImageSource::Base64 { media_type, data },
        ..
    } = slot
    else {
        return None;
    };
    let before = data.len();
    let (new_data, new_media_type) = downscaler.downscale(data, media_type, max_edge)?;
    if new_data.len() >= before {
        return None; // 缩小反而没省字节，不值得降质
    }
    let saved = before - new_data.len();
    *data = new_data;
    *media_type = new_media_type;
    Some(saved)
}

fn placeholder(path: &str) -> String {
    format!("[图片已省略: {path}]")
}

fn image_path_at(messages: &[Message], occurrence: &ImageOccurrence) -> Option<String> {
    match messages.get(occurrence.message)?.image_at(occurrence)? {
        ContentBlock::Image { path, .. } => path.clone(),
        _ => None,
    }
}

/// 过期截图占位文字的后半句（带 path 与不带 path 共用）。
const STALE_SCREENSHOT_REASON: &str = "files were modified after this image was captured. Do not critique or infer the current visual state from it; re-run build/verification and call view_image on a freshly captured screenshot first.";

/// 过期工具截图的占位文字。带 `path` 时点名文件，便于模型重新截图。
fn stale_screenshot_placeholder(path: Option<&str>) -> String {
    match path {
        Some(path) => format!("[Stale screenshot omitted: {path} — {STALE_SCREENSHOT_REASON}]"),
        None => format!("[Stale screenshot omitted — {STALE_SCREENSHOT_REASON}]"),
    }
}

/// 会改动文件的工具。只有它们的成功返回才让先前截的图「过期」。
fn is_file_mutating_tool(name: &str) -> bool {
    matches!(name, "write" | "edit")
}

/// 把最新一次成功文件改动（`write`/`edit`）之前的 `Role::Tool` 截图换成
/// 明确的「过期截图」占位文字。
///
/// 为什么需要它：模型看完截图后用 `edit` 改文件，旧截图仍作为工具返回留在
/// 历史里（OpenAI 线格式会把它发成裸的 `role: "user"` 图片消息），模型于是
/// 反复对着**改动前**的画面做判断，陷入盲改超时循环。换掉旧图等于强制它在
/// 评论视觉状态前先重新截图。
///
/// 边界（与 spec §3.2 一致）：
/// - 只看 `Role::Tool` 的 `ToolResult` 里的图片；`Role::User` 上传的参考图
///   **永不**替换。
/// - 只有 `is_error == false` 的 `write`/`edit` 结果才算改动；失败的编辑没有
///   改到文件，截图并未过期。
/// - 改动**之后**拍的截图不受影响。
///
/// 返回被替换的图片数。就地修改（调用方传的应是待发送的副本）。
pub fn evict_stale_tool_images(messages: &mut [Message]) -> usize {
    // tool_use_id -> 发起该调用的 assistant 消息下标。下标用于确认结果确实
    // 发生在其后（历史被裁剪时可能出现孤立 result）。
    let mut mutating_uses: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    for (index, message) in messages.iter().enumerate() {
        if message.role != Role::Assistant {
            continue;
        }
        for block in &message.content {
            if let ContentBlock::ToolUse { id, name, .. } = block
                && is_file_mutating_tool(name)
            {
                mutating_uses.insert(id.as_str(), index);
            }
        }
    }
    if mutating_uses.is_empty() {
        return 0;
    }

    // 最新一次**成功**改动的 tool_result 所在消息下标。
    let mut last_mutation_idx: Option<usize> = None;
    for (index, message) in messages.iter().enumerate() {
        if message.role != Role::Tool {
            continue;
        }
        for block in &message.content {
            if let ContentBlock::ToolResult {
                tool_use_id,
                is_error: false,
                ..
            } = block
                && let Some(use_index) = mutating_uses.get(tool_use_id.as_str())
                && index > *use_index
            {
                last_mutation_idx = Some(index);
            }
        }
    }
    let Some(last_mutation_idx) = last_mutation_idx else {
        return 0;
    };

    let mut evicted = 0usize;
    for message in &mut messages[..last_mutation_idx] {
        if message.role != Role::Tool {
            continue;
        }
        for block in &mut message.content {
            let ContentBlock::ToolResult { content, .. } = block else {
                continue;
            };
            for inner in content.iter_mut() {
                let label = match inner {
                    ContentBlock::Image { path, .. } => {
                        stale_screenshot_placeholder(path.as_deref())
                    }
                    _ => continue,
                };
                *inner = ContentBlock::Text(label);
                evicted += 1;
            }
        }
    }
    evicted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(path: &str, payload_bytes: usize) -> ContentBlock {
        ContentBlock::Image {
            source: ImageSource::Base64 {
                media_type: "image/jpeg".into(),
                data: "A".repeat(payload_bytes),
            },
            detail: Default::default(),
            path: Some(path.to_string()),
        }
    }

    /// 一个 tool 往返：assistant 发 tool_use，紧随其后的是 tool_result。
    fn tool_round_trip(id: &str, path: &str, payload_bytes: usize) -> Vec<Message> {
        vec![
            Message::assistant(vec![ContentBlock::ToolUse {
                id: id.to_string(),
                name: "view_image".into(),
                input: serde_json::json!({ "path": path }),
            }]),
            Message {
                role: crate::message::Role::Tool,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id.to_string(),
                    content: vec![
                        ContentBlock::Text(format!("viewed {path}")),
                        image(path, payload_bytes),
                    ],
                    is_error: false,
                }],
            },
        ]
    }

    #[test]
    fn under_soft_limit_returns_as_is() {
        let mut messages = vec![Message::user("hello")];
        messages.extend(tool_round_trip("t1", "a.png", 1_000));

        let projection = project(&messages, &ProjectionLimits::default());

        assert_eq!(projection.step, ProjectionStep::AsIs);
        assert_eq!(projection.placeheld, 0);
        assert_eq!(projection.downscaled, 0);
        assert_eq!(
            serde_json::to_vec(&projection.messages).unwrap(),
            serde_json::to_vec(&messages).unwrap(),
            "under the soft limit not one byte may change"
        );
    }

    #[test]
    fn dedup_keeps_newest_copy_per_path() {
        let limits = ProjectionLimits {
            soft_limit: 100_000,
            hard_limit: 100_000,
            keep_full_images: 10,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };

        let mut messages = vec![Message::user("look")];
        for index in 0..5 {
            messages.extend(tool_round_trip(&format!("t{index}"), "same.png", 60_000));
        }

        let projection = project(&messages, &limits);

        assert_eq!(projection.step, ProjectionStep::Deduped);
        assert_eq!(projection.placeheld, 4, "four older copies replaced");
        assert_eq!(projection.downscaled, 0, "dedup alone sufficed");
        assert!(
            projection.bytes_after < projection.bytes_before,
            "dedup must shrink the body"
        );
    }

    #[test]
    fn dedup_is_lossless_when_soft_threshold_is_the_only_trigger() {
        // 软阈值只触发去重：只要去重后已低于硬阈值，就绝不缩图。
        let limits = ProjectionLimits {
            soft_limit: 50_000,
            hard_limit: 10 * 1024 * 1024,
            keep_full_images: 3,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };
        let mut messages = vec![Message::user("look")];
        for index in 0..4 {
            messages.extend(tool_round_trip(&format!("t{index}"), "same.png", 60_000));
        }

        let projection = project(&messages, &limits);

        assert_eq!(projection.step, ProjectionStep::Deduped);
        assert_eq!(projection.downscaled, 0, "no lossy step without need");
        assert_eq!(projection.placeheld, 3);
    }

    #[test]
    fn keeps_newest_three_images_at_full_resolution() {
        let limits = ProjectionLimits {
            soft_limit: 10,
            hard_limit: 100_000,
            keep_full_images: 3,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };
        let mut messages = vec![Message::user("look")];
        for index in 0..6 {
            messages.extend(tool_round_trip(
                &format!("t{index}"),
                &format!("img{index}.png"),
                30_000,
            ));
        }

        let projection = project(&messages, &limits);

        // 6 张不同图，保留最近 3 张，另外 3 张需要降级。
        assert_eq!(projection.downscaled + projection.placeheld, 3);
        assert!(
            projection.bytes_after <= limits.hard_limit,
            "body ({}) must fit the hard limit ({})",
            projection.bytes_after,
            limits.hard_limit
        );
    }

    #[test]
    fn images_without_path_are_counted_but_never_placeheld() {
        let limits = ProjectionLimits {
            soft_limit: 10,
            hard_limit: 1,
            keep_full_images: 0,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };
        let mut image_block = image("ignored.png", 50_000);
        if let ContentBlock::Image { path, .. } = &mut image_block {
            *path = None;
        }
        let messages = vec![
            Message::user("see"),
            Message::tool_results(vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: vec![image_block],
                is_error: false,
            }]),
        ];

        let projection = project(&messages, &limits);

        // 无 path 的图片无法让模型按需重取，替换成占位就是永久丢失；
        // 因此宁可超限也不 drop 它。
        assert_eq!(projection.placeheld, 0);
        assert!(
            matches!(
                projection.messages[1].content[0],
                ContentBlock::ToolResult { .. }
            ),
            "message shape preserved"
        );
    }

    #[test]
    fn plan_matches_measured_failure_shape() {
        // 复刻真实失败轮：6 个不同 path、25 个图片块、合计 69 MB。
        // 去重后约 14.5 MB，仍超 8 MB 硬阈值 → 必须继续降级。
        let limits = ProjectionLimits::default();
        let shapes = [
            ("furnished_plan.png", 3_910_000usize, 9usize),
            ("detail_baths.png", 1_960_000, 6),
            ("detail_entry.png", 1_920_000, 5),
            ("furnished_axon.png", 2_900_000, 2),
            ("detail_master.png", 2_130_000, 2),
            ("view_entry.png", 1_740_000, 1),
        ];
        let mut messages = vec![Message::user("复刻户型图")];
        let mut id = 0usize;
        for (path, payload, copies) in shapes {
            for _ in 0..copies {
                messages.extend(tool_round_trip(&format!("t{id}"), path, payload));
                id += 1;
            }
        }

        let projection = project(&messages, &limits);

        assert!(
            projection.bytes_before > 60_000_000,
            "fixture must reproduce the ~69 MB body, got {}",
            projection.bytes_before
        );
        assert!(
            projection.bytes_after <= limits.hard_limit,
            "projected body ({}) must fit the hard limit ({})",
            projection.bytes_after,
            limits.hard_limit
        );
        assert!(projection.placeheld > 0, "19 duplicate copies must go");
        assert_eq!(projection.step, ProjectionStep::Placeheld);
    }

    #[test]
    fn projection_never_mutates_the_source_messages() {
        let limits = ProjectionLimits {
            soft_limit: 10,
            hard_limit: 10,
            keep_full_images: 0,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };
        let mut messages = vec![Message::user("look")];
        for index in 0..3 {
            messages.extend(tool_round_trip(&format!("t{index}"), "same.png", 40_000));
        }
        let before = serde_json::to_vec(&messages).unwrap();

        let _ = project(&messages, &limits);

        assert_eq!(
            before,
            serde_json::to_vec(&messages).unwrap(),
            "the on-disk authority must stay byte-identical"
        );
    }

    /// 假降级器：把 payload 截到 1/100，用来验证「缩得动就不占位」。
    struct HalvingDownscaler;

    impl ImageDownscaler for HalvingDownscaler {
        fn downscale(
            &self,
            data: &str,
            media_type: &str,
            max_edge: u32,
        ) -> Option<(String, String)> {
            assert_eq!(max_edge, DOWNSCALE_MAX_EDGE, "level 2 must use 1024");
            Some((data[..data.len() / 100].to_string(), media_type.to_string()))
        }
    }

    /// 记录收到的目标长边，供「按 limits 传参」的断言使用。
    struct RecordingDownscaler {
        seen_max_edge: std::sync::Mutex<Vec<u32>>,
    }

    impl RecordingDownscaler {
        fn new() -> Self {
            Self {
                seen_max_edge: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<u32> {
            self.seen_max_edge.lock().unwrap().clone()
        }
    }

    impl ImageDownscaler for RecordingDownscaler {
        fn downscale(
            &self,
            data: &str,
            media_type: &str,
            max_edge: u32,
        ) -> Option<(String, String)> {
            self.seen_max_edge.lock().unwrap().push(max_edge);
            Some((data[..data.len() / 100].to_string(), media_type.to_string()))
        }
    }

    /// 第 2 级降级的目标长边来自 `limits.downscale_max_edge`，而不是硬编码的
    /// `DOWNSCALE_MAX_EDGE`：用户把 `vision.max_image_dimension` 设到 1024 以下
    /// 时，二次降级必须跟着收窄，否则会反向放大。
    #[test]
    fn level_two_downscale_uses_the_limits_cap() {
        let limits = ProjectionLimits {
            soft_limit: 10,
            hard_limit: 100_000,
            keep_full_images: 0,
            max_images: None,
            downscale_max_edge: 512,
        };
        let mut messages = vec![Message::user("look")];
        messages.extend(tool_round_trip("t1", "a.png", 300_000));
        let downscaler = RecordingDownscaler::new();

        let projection = project_with(&messages, &limits, Some(&downscaler));

        assert_eq!(projection.step, ProjectionStep::Downscaled);
        assert_eq!(
            downscaler.seen(),
            vec![512],
            "level 2 must use limits.downscale_max_edge, not 1024"
        );
    }

    /// 缩不动的降级器：用来验证「缩不动就退到占位」。
    struct UnsupportedDownscaler;

    impl ImageDownscaler for UnsupportedDownscaler {
        fn downscale(&self, _: &str, _: &str, _: u32) -> Option<(String, String)> {
            None
        }
    }

    #[test]
    fn downscales_instead_of_placeholder_when_an_implementation_is_injected() {
        let limits = ProjectionLimits {
            soft_limit: 10,
            hard_limit: 100_000,
            keep_full_images: 0,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };
        let mut messages = vec![Message::user("look")];
        messages.extend(tool_round_trip("t1", "a.png", 300_000));

        let projection = project_with(&messages, &limits, Some(&HalvingDownscaler));

        assert_eq!(projection.step, ProjectionStep::Downscaled);
        assert_eq!(
            projection.downscaled, 1,
            "the image must be shrunk, not dropped"
        );
        assert_eq!(projection.placeheld, 0);
        assert!(
            projection.bytes_after <= limits.hard_limit,
            "body {} must fit {}",
            projection.bytes_after,
            limits.hard_limit
        );
    }

    #[test]
    fn downscaler_absent_falls_back_to_placeholder() {
        let limits = ProjectionLimits {
            soft_limit: 10,
            hard_limit: 1000,
            keep_full_images: 0,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };
        let mut messages = vec![Message::user("look")];
        messages.extend(tool_round_trip("t1", "a.png", 300_000));

        let projection = project_with(&messages, &limits, None);

        assert_eq!(projection.step, ProjectionStep::Placeheld);
        assert_eq!(projection.placeheld, 1);
        assert_eq!(projection.downscaled, 0);
    }

    #[test]
    fn unsupported_downscaler_falls_back_to_placeholder() {
        let limits = ProjectionLimits {
            soft_limit: 10,
            hard_limit: 1000,
            keep_full_images: 0,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };
        let mut messages = vec![Message::user("look")];
        messages.extend(tool_round_trip("t1", "a.png", 300_000));

        let projection = project_with(&messages, &limits, Some(&UnsupportedDownscaler));

        assert_eq!(projection.step, ProjectionStep::Placeheld);
        assert_eq!(projection.placeheld, 1, "an unscalable image is placeheld");
    }

    /// 缩后每张图都变成 1/100。
    fn payload_sizes(projection: &Projection) -> Vec<(Option<String>, usize)> {
        projection
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                ContentBlock::ToolResult { content, .. } => Some(content),
                _ => None,
            })
            .flat_map(|c| c.iter())
            .filter_map(|b| match b {
                ContentBlock::Image {
                    source: ImageSource::Base64 { data, .. },
                    path,
                    ..
                } => Some((path.clone(), data.len())),
                _ => None,
            })
            .collect()
    }

    /// 一张没有 `path` 的图片：模型无法按需重取，字节阶梯永不替换它。
    fn pathless_image(payload_bytes: usize) -> ContentBlock {
        ContentBlock::Image {
            source: ImageSource::Base64 {
                media_type: "image/png".into(),
                data: "A".repeat(payload_bytes),
            },
            detail: Default::default(),
            path: None,
        }
    }

    /// 投影后请求体里还剩多少个图片块——上游按**块**计数，不是按不同 `path`。
    fn wire_image_count(projection: &Projection) -> usize {
        fn in_block(block: &ContentBlock) -> usize {
            match block {
                ContentBlock::Image { .. } => 1,
                ContentBlock::ToolResult { content, .. } => content
                    .iter()
                    .filter(|b| matches!(b, ContentBlock::Image { .. }))
                    .count(),
                _ => 0,
            }
        }
        projection
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .map(in_block)
            .sum()
    }

    /// 图片块在文档里的顺序（= 时间顺序），用来断言「旧的先走」。
    fn image_payload_lens(projection: &Projection) -> Vec<usize> {
        fn in_block(block: &ContentBlock, out: &mut Vec<usize>) {
            match block {
                ContentBlock::Image {
                    source: ImageSource::Base64 { data, .. },
                    ..
                } => out.push(data.len()),
                ContentBlock::ToolResult { content, .. } => {
                    for inner in content {
                        if let ContentBlock::Image {
                            source: ImageSource::Base64 { data, .. },
                            ..
                        } = inner
                        {
                            out.push(data.len());
                        }
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for message in &projection.messages {
            for block in &message.content {
                in_block(block, &mut out);
            }
        }
        out
    }

    #[test]
    fn a_count_limit_placeholds_the_oldest_images() {
        let mut with_images = Message::user("imgs");
        with_images.content = vec![
            image("a.png", 100),
            image("b.png", 100),
            image("c.png", 100),
            image("d.png", 100),
        ];
        let messages = vec![Message::user("look"), with_images];
        let limits = ProjectionLimits {
            soft_limit: usize::MAX,
            hard_limit: usize::MAX,
            keep_full_images: 0,
            max_images: Some(3),
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };

        let projection = project_with(&messages, &limits, None);

        assert_eq!(projection.step, ProjectionStep::Trimmed);
        assert_eq!(projection.placeheld, 1);
        assert_eq!(
            wire_image_count(&projection),
            3,
            "the body must carry exactly the allowed number of image blocks"
        );
        let text = serde_json::to_string(&projection.messages).unwrap();
        assert!(
            text.contains("[图片已省略: a.png]"),
            "the oldest image must be placeheld, got {text}"
        );
        assert!(text.contains("d.png"), "the newest image must survive");
    }

    #[test]
    fn no_count_limit_is_byte_identical_to_before() {
        let mut with_images = Message::user("imgs");
        with_images.content = vec![image("a.png", 100), image("b.png", 100)];
        let messages = vec![with_images];
        let limits = ProjectionLimits {
            soft_limit: usize::MAX,
            hard_limit: usize::MAX,
            keep_full_images: 0,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };

        let projection = project_with(&messages, &limits, None);

        assert_eq!(projection.step, ProjectionStep::AsIs);
        assert_eq!(projection.messages, messages);
    }

    /// 无 `path` 的图不能互相顶替：它们无法按需重取，每张都得单独占一个名额。
    ///
    /// 这与字节阶梯的「无 path 永不替换」不矛盾——那条挡的是「为了省字节丢掉
    /// 不可重取的信息」，而张数上限是硬协议约束，超了请求根本发不出去。
    #[test]
    fn pathless_images_each_consume_one_slot() {
        let mut with_images = Message::user("imgs");
        with_images.content = vec![
            pathless_image(1_000),
            pathless_image(2_000),
            pathless_image(3_000),
        ];
        let messages = vec![with_images];
        let limits = ProjectionLimits {
            soft_limit: usize::MAX,
            hard_limit: usize::MAX,
            keep_full_images: 0,
            max_images: Some(2),
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };

        let projection = project_with(&messages, &limits, None);

        assert_eq!(projection.placeheld, 1, "only the oldest may be dropped");
        assert_eq!(
            image_payload_lens(&projection),
            vec![2_000, 3_000],
            "the two newest pathless images must survive"
        );
    }

    /// 同一 `path` 的多份副本只按一个名额参与「留谁」的排序，所以被挤掉的
    /// 是较旧的那份副本——没有任何一张不同的图因此消失。
    ///
    /// 注意名额上限约束的是请求体里的**块数**：`{a, a, b}` 上限 2 时最后仍只
    /// 能留 2 块，否则上游照旧按块数拒绝，等于没修。丢掉的是冗余副本，不是
    /// 信息。
    #[test]
    fn a_duplicate_copy_does_not_cost_a_distinct_image() {
        let mut with_images = Message::user("imgs");
        with_images.content = vec![
            image("a.png", 100),
            image("a.png", 100),
            image("b.png", 100),
        ];
        let messages = vec![with_images];
        let limits = ProjectionLimits {
            soft_limit: usize::MAX,
            hard_limit: usize::MAX,
            keep_full_images: 0,
            max_images: Some(2),
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };

        let projection = project_with(&messages, &limits, None);

        assert_eq!(
            wire_image_count(&projection),
            2,
            "the wire count is what the gateway checks"
        );
        let text = serde_json::to_string(&projection.messages).unwrap();
        assert!(
            text.contains("a.png") && text.contains("b.png"),
            "both distinct images must still be present, got {text}"
        );
        assert_eq!(
            projection.placeheld, 1,
            "only the redundant older copy is replaced"
        );
    }

    /// 「按 path 计名额」的价值：让**不同的图**优先于**同一张图的旧副本**。
    ///
    /// `{b, a, a}` 上限 2。若纯按时间倒序数前 2 块，留下的是 `a, a`，旧的
    /// `b` 被挤掉——模型永久失去一张它从没看过的图，换来的是一份重复。按 path
    /// 计名额后，`b` 与最新的 `a` 各占一个，被替换的是 `a` 的多余旧副本。
    #[test]
    fn a_distinct_image_outranks_a_duplicate_copy_of_a_newer_one() {
        let mut with_images = Message::user("imgs");
        with_images.content = vec![
            image("b.png", 100),
            image("a.png", 100),
            image("a.png", 100),
        ];
        let messages = vec![with_images];
        let limits = ProjectionLimits {
            soft_limit: usize::MAX,
            hard_limit: usize::MAX,
            keep_full_images: 0,
            max_images: Some(2),
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };

        let projection = project_with(&messages, &limits, None);

        assert_eq!(wire_image_count(&projection), 2);
        let text = serde_json::to_string(&projection.messages).unwrap();
        assert!(
            text.contains("b.png"),
            "the only copy of a distinct image must not be traded for a duplicate, got {text}"
        );
        assert_eq!(projection.placeheld, 1);
    }

    /// 张数裁剪与字节阶梯可以同时发生：前者腾块数，后者缩/占位到字节预算内。
    #[test]
    fn a_count_trim_and_the_byte_ladder_can_both_apply() {
        let mut with_images = Message::user("imgs");
        with_images.content = vec![
            image("a.png", 300_000),
            image("b.png", 300_000),
            image("c.png", 300_000),
        ];
        let messages = vec![with_images];
        let limits = ProjectionLimits {
            soft_limit: usize::MAX,
            hard_limit: 100_000,
            keep_full_images: 0,
            max_images: Some(2),
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };

        let projection = project_with(&messages, &limits, Some(&HalvingDownscaler));

        assert!(
            projection.placeheld > 0,
            "the count trim must have dropped one"
        );
        assert!(
            projection.downscaled > 0,
            "the byte ladder must have shrunk some"
        );
        assert_eq!(
            projection.step,
            ProjectionStep::Trimmed,
            "a lossy trim outranks a mere downscale in severity"
        );
        assert!(projection.bytes_after <= limits.hard_limit);
    }

    /// 更严重的阶段绝不会被更轻的覆盖：字节阶梯走到占位时，`Placeheld` 必须
    /// 盖过先发生的 `Trimmed`。
    #[test]
    fn placeheld_outranks_an_earlier_trim() {
        let mut with_images = Message::user("imgs");
        with_images.content = vec![image("a.png", 300_000), image("b.png", 300_000)];
        let messages = vec![with_images];
        let limits = ProjectionLimits {
            soft_limit: usize::MAX,
            hard_limit: 1,
            keep_full_images: 0,
            max_images: Some(1),
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };

        let projection = project_with(&messages, &limits, Some(&UnsupportedDownscaler));

        assert_eq!(projection.step, ProjectionStep::Placeheld);
        assert_eq!(
            projection.placeheld, 2,
            "one from the trim, one from the ladder"
        );
    }

    /// 上限比实际张数宽松时，一个字节都不该动。
    #[test]
    fn a_generous_count_limit_changes_nothing() {
        let mut with_images = Message::user("imgs");
        with_images.content = vec![image("a.png", 100), image("b.png", 100)];
        let messages = vec![with_images.clone()];
        let limits = ProjectionLimits {
            soft_limit: usize::MAX,
            hard_limit: usize::MAX,
            keep_full_images: 0,
            max_images: Some(10),
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };

        let projection = project_with(&messages, &limits, None);

        assert_eq!(projection.step, ProjectionStep::AsIs);
        assert_eq!(projection.placeheld, 0);
        assert_eq!(projection.messages, vec![with_images]);
    }

    /// 第一轮只降旧图；若这样就能收敛，最新 N 张必须逐字保留原分辨率。
    #[test]
    fn newest_images_keep_full_resolution_while_it_suffices() {
        let limits = ProjectionLimits {
            soft_limit: 10,
            hard_limit: 320_000, // 缩掉一张（省 297k）即可收敛
            keep_full_images: 1,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };
        let mut messages = vec![Message::user("look")];
        messages.extend(tool_round_trip("t1", "old.png", 300_000));
        messages.extend(tool_round_trip("t2", "new.png", 300_000));

        let projection = project_with(&messages, &limits, Some(&HalvingDownscaler));

        let sizes = payload_sizes(&projection);
        let newest = sizes
            .iter()
            .find(|(path, _)| path.as_deref() == Some("new.png"))
            .expect("newest image present");
        assert_eq!(newest.1, 300_000, "newest image stays full size");
        assert!(
            projection.bytes_after <= limits.hard_limit,
            "body {} must converge to {}",
            projection.bytes_after,
            limits.hard_limit
        );
    }

    /// 保护最近 N 张是**优先**而非**绝对**：只降旧图不收敛时，受保护的图也要降，
    /// 否则阶梯停在一个仍超硬阈值的请求体上，413 照旧发生。
    ///
    /// 这正对应实测故障形状：每张 3.9 MB、硬阈值 8 MB，保住 3 张原图就是
    /// 11.7 MB —— 不放弃保护就永远收敛不了。
    #[test]
    fn protection_yields_when_downscaling_the_rest_does_not_converge() {
        let limits = ProjectionLimits {
            soft_limit: 10,
            hard_limit: 100_000,
            keep_full_images: 1,
            max_images: None,
            downscale_max_edge: DOWNSCALE_MAX_EDGE,
        };
        let mut messages = vec![Message::user("look")];
        messages.extend(tool_round_trip("t1", "old.png", 300_000));
        messages.extend(tool_round_trip("t2", "new.png", 300_000));

        let projection = project_with(&messages, &limits, Some(&HalvingDownscaler));

        let sizes = payload_sizes(&projection);
        let newest = sizes
            .iter()
            .find(|(path, _)| path.as_deref() == Some("new.png"))
            .expect("newest image present");
        assert_eq!(
            newest.1, 3_000,
            "the newest image must also be downscaled to converge"
        );
        assert!(
            projection.bytes_after <= limits.hard_limit,
            "body {} must converge to {}",
            projection.bytes_after,
            limits.hard_limit
        );
    }

    // ---- 过期工具截图驱逐（evict_stale_tool_images）----

    fn assistant_tool_use(id: &str, name: &str) -> Message {
        Message::assistant(vec![ContentBlock::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input: serde_json::json!({}),
        }])
    }

    fn tool_result_message(id: &str, is_error: bool, content: Vec<ContentBlock>) -> Message {
        Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: id.to_string(),
            content,
            is_error,
        }])
    }

    /// 一条 `view_image` 往返：assistant 调用 + tool 返回（文字 + 图片）。
    fn view_image_round_trip(id: &str, image_block: ContentBlock) -> Vec<Message> {
        vec![
            assistant_tool_use(id, "view_image"),
            tool_result_message(
                id,
                false,
                vec![ContentBlock::Text("viewed".to_string()), image_block],
            ),
        ]
    }

    /// 一条文件写入/编辑往返，`is_error` 控制成功与否。
    fn mutation_round_trip(id: &str, name: &str, is_error: bool) -> Vec<Message> {
        vec![
            assistant_tool_use(id, name),
            tool_result_message(
                id,
                is_error,
                vec![ContentBlock::Text(format!("{name} done"))],
            ),
        ]
    }

    /// 消息树里还剩多少张 Base64 图片（顶层与 ToolResult 内层都计）。
    fn image_total(messages: &[Message]) -> usize {
        collect_images(messages).len()
    }

    #[test]
    fn evict_stale_tool_images_noop_without_mutations() {
        let mut messages = vec![Message::user("look")];
        messages.extend(view_image_round_trip("v1", image("shot.png", 1_000)));
        let before = messages.clone();

        let evicted = evict_stale_tool_images(&mut messages);

        assert_eq!(evicted, 0, "no write/edit → nothing is stale");
        assert_eq!(messages, before, "the image must stay intact");
        assert_eq!(image_total(&messages), 1);
    }

    #[test]
    fn evict_stale_tool_images_evicts_after_write_and_edit() {
        for name in ["write", "edit"] {
            for path in [Some("shot.png"), None] {
                let image_block = match path {
                    Some(p) => image(p, 1_000),
                    None => pathless_image(1_000),
                };
                let mut messages = vec![Message::user("look")];
                messages.extend(view_image_round_trip("v1", image_block));
                messages.extend(mutation_round_trip("m1", name, false));

                let evicted = evict_stale_tool_images(&mut messages);

                assert_eq!(evicted, 1, "{name} with path {path:?} must evict one image");
                assert_eq!(image_total(&messages), 0, "the image block is gone");
                let text = serde_json::to_string(&messages).unwrap();
                assert!(
                    text.contains("Stale screenshot omitted"),
                    "placeholder wording missing: {text}"
                );
                if let Some(p) = path {
                    assert!(
                        text.contains(p),
                        "placeholder must name the path {p}: {text}"
                    );
                }
                assert!(
                    matches!(messages[2].content[0], ContentBlock::ToolResult { .. }),
                    "message shape preserved"
                );
            }
        }
    }

    #[test]
    fn evict_stale_tool_images_ignores_failed_mutation() {
        let mut messages = vec![Message::user("look")];
        messages.extend(view_image_round_trip("v1", image("shot.png", 1_000)));
        messages.extend(mutation_round_trip("m1", "edit", true));

        let evicted = evict_stale_tool_images(&mut messages);

        assert_eq!(evicted, 0, "a failed edit did not change files");
        assert_eq!(image_total(&messages), 1, "the image must stay");
    }

    #[test]
    fn evict_stale_tool_images_keeps_fresh_screenshot_after_mutation() {
        let mut messages = vec![Message::user("look")];
        messages.extend(view_image_round_trip("v1", image("old.png", 1_000)));
        messages.extend(mutation_round_trip("m1", "edit", false));
        messages.extend(view_image_round_trip("v2", image("new.png", 2_000)));

        let evicted = evict_stale_tool_images(&mut messages);

        assert_eq!(evicted, 1, "only the pre-mutation screenshot is stale");
        let sizes = collect_images(&messages)
            .into_iter()
            .map(|o| o.payload_len)
            .collect::<Vec<_>>();
        assert_eq!(sizes, vec![2_000], "the fresh screenshot survives");
        let text = serde_json::to_string(&messages).unwrap();
        assert!(text.contains("new.png"), "fresh path preserved: {text}");
        assert!(
            text.contains("Stale screenshot omitted"),
            "old image replaced by placeholder: {text}"
        );
    }

    #[test]
    fn evict_stale_tool_images_never_evicts_user_uploaded_images() {
        let mut user_message = Message::user("here is a reference");
        user_message.content = vec![
            ContentBlock::Text("here is a reference".to_string()),
            image("reference.png", 1_000),
        ];
        let mut messages = vec![user_message];
        messages.extend(mutation_round_trip("m1", "write", false));

        let evicted = evict_stale_tool_images(&mut messages);

        assert_eq!(evicted, 0, "user uploads are never stale tool output");
        assert_eq!(image_total(&messages), 1, "the user image survives");
        let text = serde_json::to_string(&messages).unwrap();
        assert!(text.contains("reference.png"));
        assert!(!text.contains("Stale screenshot omitted"));
    }

    #[test]
    fn evict_stale_tool_images_frees_max_images_quota_for_user_image() {
        let mut user_message = Message::user("reference");
        user_message.content = vec![image("reference.png", 1_000)];
        let mut messages = vec![user_message];
        messages.extend(view_image_round_trip("v1", image("old.png", 2_000)));
        messages.extend(mutation_round_trip("m1", "edit", false));

        let evicted = evict_stale_tool_images(&mut messages);
        assert_eq!(evicted, 1);

        let limits = ProjectionLimits {
            max_images: Some(1),
            ..Default::default()
        };
        let projection = project_with(&messages, &limits, None);

        assert_eq!(
            projection.placeheld, 0,
            "the only remaining image fits the quota"
        );
        assert_eq!(image_total(&projection.messages), 1);
        let text = serde_json::to_string(&projection.messages).unwrap();
        assert!(
            text.contains("reference.png"),
            "the user image must survive the count trim: {text}"
        );
        assert!(
            matches!(
                projection.messages[0].content[0],
                ContentBlock::Image { .. }
            ),
            "user image kept as an image block"
        );
    }
}
