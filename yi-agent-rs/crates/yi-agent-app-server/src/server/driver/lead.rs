//! 组长投递的**目标解析**:哪个项目的消息该由哪个组长 thread 承载。
//!
//! 原来的后台 tick(`lead_tick_once` / `LeadGroup` / `LeadTickDelivery` /
//! `snapshot_of` / `take_changed_digests`)已随 2026-12-02 的 reshaping 移除:组长
//! 不再被 30 秒一次的机械快照唤醒,只由真实事件(`ask_lead` 投递、用户直接打开)
//! 驱动。剩下的只有「项目 → 组长」这一件事,它仍然是必需的。

use std::path::Path;

/// 一次组长投递的目标:该项目当前应承载消息的组长 thread。
///
/// `Clone`(而非借用 `self.lead_target`)是刻意的:`deliver_to_lead` 随后要把
/// `&mut self.threads` 交给内核,任何未结束的 `&self.lead_target` 借用都会与它
/// 冲突。两个 `String` 的克隆相对一次 agent 装配可以忽略。
#[derive(Clone)]
pub(crate) struct LeadTarget {
    pub(crate) cwd: String,
    pub(crate) thread_id: String,
}

/// 由项目键(状态目录 `<项目根>/.yi-agent`)反推项目根,与 `resolve_lead_target`
/// 同一口径。
pub(crate) fn project_root_of(project_key: &str) -> Option<String> {
    Path::new(project_key)
        .parent()
        .map(|root| root.display().to_string())
}

/// 由项目键反推该项目当前应承载消息的组长。
///
/// 项目键本身就是 `<cwd>/.yi-agent` 的 canonical 路径(见 `ThreadStore::project_key`),
/// 故 cwd 可由它去掉末段得到。组长 meta 不存在时当场补建——用户可能直接让某个
/// 会话给组长留言,而从未打开过组长对话。
///
/// 只经 `store` 落盘 meta,不触碰 agent / runtime / 任何 `cfg` 字段,故**不需要**
/// `RuntimeConfig`:把它列在签名里只会是一个没人读的参数(brief 的签名多带了
/// `cfg`,经核实无消费方,已去掉)。
/// `sandbox_baseline` 是懒建时写下的基线。传 `Some` 让新组长从一开始就带着
/// 可用的权限基线；传 `None` 只在调用方确实拿不到配置时（历史上没有这样的调用
/// 点，保留参数是为了让「必须提供」显式化，而不是靠一个隐式的全局读）。
pub(crate) fn resolve_lead_target(
    project_key: &str,
    sandbox_baseline: Option<crate::session_sandbox::SandboxBaseline>,
) -> anyhow::Result<LeadTarget> {
    let root = project_root_of(project_key)
        .ok_or_else(|| anyhow::anyhow!("project key has no parent: {project_key}"))?;
    let cwd = Path::new(&root);
    let store = crate::thread_store::ThreadStore::new(cwd);
    let (meta, _created) =
        crate::lead::ensure_lead_meta_with_baseline(&store, cwd, sandbox_baseline)?;
    Ok(LeadTarget {
        cwd: cwd.display().to_string(),
        thread_id: meta.thread_id,
    })
}
