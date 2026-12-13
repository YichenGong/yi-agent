use std::collections::HashMap;
use std::path::Path;

use yi_agent_core::{ContentBlock, Message, Role};

use super::{ThreadMeta, ThreadMode, now_millis};

/// 组长角色的 `ThreadMeta.role` 取值。一个项目目录至多一个。
pub const LEAD_ROLE: &str = "lead";

/// 合法的颜色标签 id。顺序即 UI 菜单顺序，**不含灰色**（深色主题下与「无标签」
/// 难以区分）。
pub const TAG_IDS: [&str; 6] = ["red", "orange", "yellow", "green", "blue", "purple"];

/// 该字符串是否是合法的颜色标签 id。
pub fn is_valid_tag(id: &str) -> bool {
    TAG_IDS.contains(&id)
}

/// 头像的字节上限。ZWJ 组合（`👨‍💻` 11 字节）与国旗（8 字节）都在内；16 字节
/// 足以容纳常见「单字形簇」emoji，同时挡住滥用长串。
pub const AVATAR_MAX_BYTES: usize = 16;

/// 头像的 Unicode 标量上限。单字形簇内可能由多个码位拼成（家庭 ZWJ、肤色），
/// 8 个足够，且能挡掉未合并的长句。扩展字形簇计数才是「是不是一个 emoji」的
/// 主判据（见 [`normalize_avatar`]）。
pub const AVATAR_MAX_SCALARS: usize = 8;

/// 校验并规范化用户提交的头像。
///
/// - `None` 或 trim 后为空串 ⇒ `Ok(None)`（恢复默认头像）。
/// - 非空（取 trim 后的值）必须：无控制字符、`<= AVATAR_MAX_BYTES` 字节、
///   恰好 1 个扩展字形簇、`<= AVATAR_MAX_SCALARS` 个标量，否则返回 `Err`。
///
/// 用**扩展字形簇**而非「字符数」判定，是为了正确接受 ZWJ/肤色组合 emoji——
/// `chars().count()` 会把 `👨‍💻` 数成 3，从而误拒一个完全合法的单 emoji。
pub fn normalize_avatar(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let invalid = || "avatar must be a single emoji or character (<= 16 bytes)".to_string();
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(invalid());
    }
    if trimmed.len() > AVATAR_MAX_BYTES {
        return Err(invalid());
    }
    use unicode_segmentation::UnicodeSegmentation;
    if trimmed.graphemes(true).count() != 1 {
        return Err(invalid());
    }
    if trimmed.chars().count() > AVATAR_MAX_SCALARS {
        return Err(invalid());
    }
    Ok(Some(trimmed.to_string()))
}

/// 一条 meta 是否是**合法**组长:带组长角色,且不在插件 worktree 里。
///
/// 插件 worktree（[`crate::driver_worktree`]）不是项目,那里的 `role:"lead"` 只
/// 可能是误落盘(真机已有 9 例:卡片会话 `ask_lead` → `resolve_lead_target` 懒创建)。
/// 把它当作非法,是为了让「谁是组长」在这一个函数里只有一种答案:`find_lead`、
/// wire 上的 `role`、`is_lead_thread`、`listAll` 的分组全部引用它。
pub fn is_lead_meta(meta: &ThreadMeta) -> bool {
    meta.role.as_deref() == Some(LEAD_ROLE)
        && !crate::driver_worktree::is_driver_worktree(Path::new(&meta.cwd))
}

impl ThreadMeta {
    /// 该会话是否有未读的回合结束：完成时间晚于已读水位。
    ///
    /// 这是**全系统唯一**的未读判定，服务端与客户端同一条口径。`0/0`（旧 meta、
    /// 新建会话）恒为 `false`——不能因为缺字段就让人凭空看到蓝点。
    pub fn is_unread(&self) -> bool {
        self.last_completed_at > self.last_read_at
    }

    /// 列表排序键。
    ///
    /// **全系统唯一**的列表顺序定义：`ThreadStore::list`、`ThreadMetaCache::list_dir`
    /// 与 `collect_pinned` 都必须用它，缺一处就会有一条列表路径顺序不一致。
    ///
    /// 旧 meta 没有 `last_input_at`（= 0）时回落 `updated_at`，保证升级后既有会话的
    /// 相对顺序不变——不能因为新增字段就让所有旧会话按 id 重排。
    pub fn sort_key(&self) -> i64 {
        if self.last_input_at > 0 {
            self.last_input_at
        } else {
            self.updated_at
        }
    }
}

/// 把一段文本规整为标题:压缩空白 + 截断到 30 个字符。
///
/// `pub(crate)`:LLM 标题生效后,上层需要用它复算兜底标题,以便与 `set_title_if_unchanged`
/// 的 CAS 凭据保持完全一致。
pub(crate) fn title_from(hint: &str) -> String {
    let normalized = hint.split_whitespace().collect::<Vec<_>>().join(" ");
    normalized.chars().take(30).collect()
}
/// 从 messages 里取第一条 user 文本作为标题。
pub(super) fn first_user_text(messages: &[Message]) -> Option<String> {
    for m in messages {
        if m.role != Role::User {
            continue;
        }
        for block in &m.content {
            if let ContentBlock::Text(t) = block {
                let title = title_from(t);
                if !title.is_empty() {
                    return Some(title);
                }
            }
        }
    }
    None
}
/// `.meta.json` 缺失/损坏时,从日志重建最小 meta(cwd/model 留空,由上层兜底)。
pub(super) fn rebuild_meta(id: &str, log: &Path, messages: &[Message]) -> ThreadMeta {
    let created = std::fs::metadata(log)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or_else(now_millis);
    ThreadMeta {
        thread_id: id.to_string(),
        cwd: String::new(),
        model: String::new(),
        created_at: created,
        updated_at: created,
        title: first_user_text(messages),
        permission_mode: ThreadMode::Normal,
        pin_seq: None,
        driver_project: None,
        driver_ref: None,
        model_ref: None,
        reasoning_effort: None,
        tag: None,
        avatar: None,
        // 缺 meta 时从日志重建:无从得知曾经的开关,按默认「保留」解释。
        preserve_thinking: true,
        extra_roots: Vec::new(),
        role: None,
        content_epoch: 0,
        last_item_id: None,
        anchor_sha: None,
        last_read_at: 0,
        last_completed_at: 0,
        last_input_at: 0,
        forked_from: None,
        sandbox_baseline: None,
    }
}
/// 计算重排后的 `pin_seq` 赋值。`order` 为**从顶到底**的完整有序 id 列表，
/// `current` 为这些 id 当前的 `pin_seq`。
///
/// 前提：`current` 需覆盖 `order` 中的 id（缺失按未置顶补号处理）。
///
/// 算法：取 `order` 中 id 在 `current` 里现有 `pin_seq` 的**互异**值升序得
/// `seqs`；把 `order` 从顶到底依次赋值为 `seqs` 的从大到小（`order[0]` 拿最大）。
/// 复用既有互异数值做双射，永不产生新的重复值，且与「数值越大越靠前」的排序契约一致。
/// 若互异值不够（有 `None` 或历史重复值），从 `max(seqs)+1` 起补足。
pub(crate) fn assign_pin_seqs(
    order: &[String],
    current: &HashMap<String, Option<i64>>,
) -> Vec<(String, i64)> {
    let mut seqs: Vec<i64> = order
        .iter()
        .filter_map(|id| current.get(id).copied().flatten())
        .collect();
    seqs.sort_unstable();
    seqs.dedup();
    if seqs.len() < order.len() {
        let mut next = seqs
            .last()
            .map(|m| m.saturating_add(1))
            .unwrap_or_else(now_millis);
        while seqs.len() < order.len() {
            seqs.push(next);
            next = next.saturating_add(1);
        }
    }
    order
        .iter()
        .enumerate()
        .map(|(i, id)| (id.clone(), seqs[seqs.len() - 1 - i]))
        .collect()
}
