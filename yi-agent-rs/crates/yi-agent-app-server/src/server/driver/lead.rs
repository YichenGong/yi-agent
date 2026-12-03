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

/// 组长与本项目各普通会话「连续自动双向交互」的计数表。
///
/// **双向**联防:普通会话经 `ask_lead` 向组长发消息、组长经 `lead_send_message`
/// 向普通会话发消息,两者都计入同一张表——单向各算一半会让「组长发一句、会话
/// 回一句」的乒乓在两边都不到上限。键是 `(project_key, thread_id)`:
/// `project_key` 让「用户对组长发一轮」能一次清空整个项目(见 `reset_project`),
/// `thread_id` 让用户对某个普通会话发一轮只清它自己。
///
/// 只在主循环私有,故用普通 `HashMap` 而非 `Arc<Mutex<..>>`。
#[derive(Default)]
pub(crate) struct LeadExchangeGuard {
    counts: std::collections::HashMap<(String, String), u32>,
}

impl LeadExchangeGuard {
    /// 检查是否已触顶。触顶时返回**用户可读**的错误,文案固定(测试与提示共用)。
    pub(crate) fn check(
        &self,
        project_key: &str,
        thread_id: &str,
        limit: u32,
    ) -> Result<(), String> {
        let current = self
            .counts
            .get(&(project_key.to_string(), thread_id.to_string()))
            .copied()
            .unwrap_or(0);
        if current >= limit {
            return Err(format!(
                "已达到组长与该会话的连续自动交互上限（{limit} 次），为防止循环已暂停自动投递，请等待用户介入。"
            ));
        }
        Ok(())
    }

    /// 记一次成功投递。饱和加法:计数只是护栏,回绕成 0 会让护栏永久失效。
    pub(crate) fn increment(&mut self, project_key: &str, thread_id: &str) {
        let entry = self
            .counts
            .entry((project_key.to_string(), thread_id.to_string()))
            .or_insert(0);
        *entry = entry.saturating_add(1);
    }

    /// 用户对该普通会话发了一轮(或它被删除):清掉这一条。
    pub(crate) fn reset_thread(&mut self, project_key: &str, thread_id: &str) {
        self.counts
            .remove(&(project_key.to_string(), thread_id.to_string()));
    }

    /// 用户对组长发了一轮:清空该项目下全部计数(组长代表整个项目重新开口)。
    pub(crate) fn reset_project(&mut self, project_key: &str) {
        self.counts.retain(|(pk, _), _| pk != project_key);
    }
}

/// 一次真实用户输入应如何清理熔断计数。
///
/// 用户主动回到某个会话,就是「本轮自动交互到此为止,重新开始」的信号:
/// - **组长会话**代表整个项目 → 清空该项目下所有会话的计数(`reset_project`)。
///   只清组长自己那条是错的:组长开口正是要推进那些已触顶的普通会话。
/// - **普通会话** → 只清它自己那一条(`reset_thread`)。
///
/// 用**落盘 meta 的角色**判定,且 meta 读不到时按「不清理」处理(fail-closed):
/// 宁可少清一次,也不要在读失败时错误地清空整个项目的配额。
pub(crate) fn reset_for_user_turn(
    store: &crate::thread_store::ThreadStore,
    project_key: &str,
    thread_id: &str,
    guard: &mut LeadExchangeGuard,
) {
    match store.read_meta(thread_id) {
        Ok(Some(meta)) if crate::thread_store::is_lead_meta(&meta) => {
            guard.reset_project(project_key);
        }
        Ok(Some(_)) => guard.reset_thread(project_key, thread_id),
        Ok(None) | Err(_) => {}
    }
}

/// 校验组长动作的目标会话:必须存在、属于当前项目、不是组长自身、不是看板卡片。
///
/// 四道判据各自对应一条硬约束(spec 非目标):
/// - 不存在 / 跨项目 ⇒ 防越权与防误投;
/// - 组长自身 ⇒ 防自环(组长编排自己既无意义,也会把熔断计数喂给自己);
/// - 看板卡片(`driver_project.is_some()`)⇒ **禁止组长操作看板卡片**。卡片由
///   看板驱动,组长插手会与驱动的生命周期打架,因此这是明确的非目标。
///
/// 返回目标会话的 meta,供调用方(如 `lead_delete_thread` 处置 worktree)复用。
pub(crate) fn validate_lead_target_thread(
    store: &crate::thread_store::ThreadStore,
    project_key: &str,
    thread_id: &str,
) -> Result<crate::thread_store::ThreadMeta, String> {
    let Some(meta) = store
        .read_meta(thread_id)
        .map_err(|e| format!("读取目标会话元数据失败：{e}"))?
    else {
        return Err(format!("会话 {thread_id} 不存在或不属于当前项目。"));
    };
    // 比较两边**canonical** 的项目根:`project_key` 是 `<cwd>/.yi-agent` 的
    // canonical 串,而 `meta.cwd` 是落盘时的原始拼写;`.yi-agent` 目录在首次
    // 落盘前并不存在,那时 `project_key()` 会退回非 canonical 串。直接比字符串
    // 会在 macOS(`/var` → `/private/var`)上把同一项目判成两个。
    let project_root = Path::new(project_key)
        .parent()
        .unwrap_or(Path::new(project_key));
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    if canon(project_root) != canon(Path::new(&meta.cwd)) {
        return Err(format!("会话 {thread_id} 不属于当前项目，禁止跨项目操作。"));
    }
    if crate::thread_store::is_lead_meta(&meta) {
        return Err("不能对项目组长会话自身执行该操作。".to_string());
    }
    if meta.driver_project.is_some() {
        return Err(format!(
            "会话 {thread_id} 是看板卡片会话，禁止由组长直接操作。"
        ));
    }
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread_store::{LEAD_ROLE, ThreadMeta, ThreadMode, ThreadStore};

    #[test]
    fn exchange_guard_blocks_at_limit_and_resets_per_thread_and_per_project() {
        let mut guard = LeadExchangeGuard::default();
        // limit=2:两次通过,第三次触顶。
        for _ in 0..2 {
            guard
                .check("p1", "t1", 2)
                .expect("within the limit must pass");
            guard.increment("p1", "t1");
        }
        let err = guard.check("p1", "t1", 2).expect_err("the third must trip");
        assert!(
            err.contains("已达到组长与该会话的连续自动交互上限（2 次）"),
            "got {err}"
        );

        // 另一个会话不受影响。
        guard.increment("p1", "t2");
        guard
            .check("p1", "t2", 2)
            .expect("a separate thread has its own budget");

        // reset_thread 只清目标会话。
        guard.reset_thread("p1", "t1");
        guard.check("p1", "t1", 2).expect("t1 is reset");
        let t2_after = guard.check("p1", "t2", 2).is_ok();
        assert!(t2_after, "resetting t1 must not touch t2");
        // t2 仍只剩 1 次预算;再增一次就触顶,说明计数没被 reset_thread 清掉。
        guard.increment("p1", "t2");
        assert!(guard.check("p1", "t2", 2).is_err());

        // reset_project 清空 p1,不影响 p2。
        guard.increment("p2", "t3");
        guard.increment("p2", "t3");
        guard.reset_project("p1");
        guard.check("p1", "t1", 2).expect("p1 fully cleared");
        assert!(
            guard.check("p2", "t3", 2).is_err(),
            "reset_project must not touch other projects"
        );
    }

    fn plain_meta(cwd: &Path, id: &str, driver_project: Option<&str>) -> ThreadMeta {
        ThreadMeta {
            thread_id: id.to_string(),
            cwd: cwd.display().to_string(),
            model: String::new(),
            created_at: 1,
            updated_at: 1,
            title: Some("会话".into()),
            permission_mode: ThreadMode::Normal,
            pin_seq: None,
            driver_project: driver_project.map(str::to_string),
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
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

    #[test]
    fn validate_lead_target_thread_rejects_lead_kanban_and_other_project() {
        let dir = tempfile::TempDir::new().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let store = ThreadStore::new(&project);
        let project_key = store.project_key();

        // 同项目普通会话 ⇒ Ok。
        let plain = plain_meta(&project, "thread-plain", None);
        store.create(&plain).unwrap();
        let meta = validate_lead_target_thread(&store, &project_key, "thread-plain")
            .expect("a normal same-project thread is a valid target");
        assert_eq!(meta.thread_id, "thread-plain");

        // 组长自身 ⇒ Err。
        let (lead, _) = crate::lead::ensure_lead_meta(&store, &project).expect("lead meta");
        assert_eq!(lead.role.as_deref(), Some(LEAD_ROLE));
        let err = validate_lead_target_thread(&store, &project_key, &lead.thread_id)
            .expect_err("the lead itself is not a valid target");
        assert!(err.contains("组长"), "got {err}");

        // 看板卡片 ⇒ Err。
        let card_cwd = project.display().to_string();
        let card = plain_meta(&project, "thread-card", Some(&card_cwd));
        store.create(&card).unwrap();
        let err = validate_lead_target_thread(&store, &project_key, "thread-card")
            .expect_err("a kanban card is not a valid target");
        assert!(err.contains("看板卡片"), "got {err}");

        // 另一项目 ⇒ Err。
        let other = dir.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let other_store = ThreadStore::new(&other);
        let alien = plain_meta(&other, "thread-alien", None);
        other_store.create(&alien).unwrap();
        let err = validate_lead_target_thread(&store, &project_key, "thread-alien")
            .expect_err("a foreign-project thread must be rejected");
        assert!(
            err.contains("不属于当前项目") || err.contains("不存在"),
            "got {err}"
        );
    }
}
