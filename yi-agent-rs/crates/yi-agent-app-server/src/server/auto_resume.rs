//! 启动自动续跑调度器（Boot Auto-Resume）。
//!
//! 进程意外重启后，[`ActiveSessionLedger`] 里仍记录着上次处于 `Running` 的会话。
//! `serve()` 在所有共享状态就绪、进入 `select!` 主循环与首次 `driver_tick` 之前
//! 调用 [`run_boot_auto_resume`]，把可续跑的会话冷装配回 `threads` 并投递一条
//! 恢复提示词。启动阶段因 `thread.lock` 被占用而 `Busy` 的条目不删账本，延后到
//! 主循环 [`retry_deferred_auto_resume`] 定时重试。重启自动续跑已转正为默认功能
//! （正式版与开发版都默认常开），门控仍保留 [`FeatureGate`] 闭包形态只为测试隔离：
//! 注入关闭态闭包时不读盘、不删账本、不产生任何副作用。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use tokio::sync::mpsc;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_subagent::thread_root::ThreadRoot;

use crate::active_session_ledger::{
    ActiveSessionEntry, ActiveSessionLedger, resolve_stale_ttl_secs, select_resumable_entries,
};
use crate::feature_gates::FeatureGate;
use crate::server::{
    BuiltAgent, ChildrenWatch, ProcessWatch, ProjectRuntimes, ServeLauncher,
    SessionAssembleContext, ThreadRoots, TurnEvent,
};
use crate::session::{RecoveryContext, ThreadSession};
use crate::theme_tool::ThemeHandle;
use crate::workspace_index::WorkspaceIndex;

/// 普通会话 / 组长会话的续跑提示词（Spec §3.3.3 逐字一致）。
const NORMAL_RECOVERY_PROMPT: &str = "[系统自动恢复] 上一轮执行因进程意外重启而中断。请先查看当前对话历史与工作区文件状态，核对中断前已完成的步骤（避免重复已生效的修改或副作用），然后直接继续完成未完成的任务。";

/// 看板实现卡的续跑提示词（Spec §3.3.3 逐字一致）。
const KANBAN_RECOVERY_PROMPT: &str = "[系统自动恢复] 上一轮看板卡片执行因进程意外重启而中断。请先查看对话历史、当前 git/工作区状态以及原任务要求，核对中断前已完成的步骤，继续完成实现与验证，并按原看板契约汇报最终结果。";

/// 启动续跑遇到跨进程 `thread.lock` 瞬时竞争（例如旧 sidecar 尚未完全退出）时的
/// 有界退避重试序列：最多重试 4 次、总等待上限 1.5s，避免正常启动被长时间阻塞。
/// 退避耗尽仍为 `Busy` 的条目不删账本，转入 [`DeferredAutoResume`] 交主循环重试。
const BOOT_LOCK_RETRY_DELAYS_MS: &[u64] = &[100, 200, 400, 800];

/// 主循环延迟重试间隔与最大次数：2s × 6 = 12s，覆盖无头 `kanban-host`
/// 最多 1s lifecycle tick + 10s `DRAIN_BUDGET` 的让位排空窗口。
pub(crate) const DEFERRED_RESUME_INTERVAL: Duration = Duration::from_secs(2);
pub(crate) const DEFERRED_RESUME_MAX_ATTEMPTS: u32 = 6;

/// 因 `thread.lock` 瞬时占用而延后到主循环重试的账本条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeferredAutoResume {
    pub(crate) entry: ActiveSessionEntry,
    pub(crate) attempts: u32,
}

/// 该错误是不是「会话正被另一个 writer 占着」这类可重试的瞬时竞争？
fn is_busy_driver_error(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::session_driver::DriverActionFailure>()
        .is_some_and(|failure| failure.code == crate::session_driver::DriverErrorCode::Busy)
}

/// 依账本条目构造续跑提示词：看板实现卡与普通/组长会话分别使用各自的契约文本。
pub(crate) fn build_recovery_prompt(entry: &ActiveSessionEntry) -> String {
    if entry.driver_project.is_some() || entry.driver_ref.is_some() {
        KANBAN_RECOVERY_PROMPT.to_string()
    } else {
        NORMAL_RECOVERY_PROMPT.to_string()
    }
}

/// 当前墙钟 epoch 秒（与账本 `updated_at` 同单位）。
fn epoch_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// [`run_boot_auto_resume`] / [`retry_deferred_auto_resume`] 的汇总结果：
/// 便于日志打印与集成测试断言。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct BootAutoResumeReport {
    pub(crate) resumed: usize,
    pub(crate) skipped: usize,
    pub(crate) failed: usize,
    pub(crate) deferred: Vec<DeferredAutoResume>,
}

/// 启动自动续跑所需的全部主循环局部量。
///
/// 字段与 [`ServeLauncher`] 一一对应，这样恢复路径构造的 launcher 与 `serve()`
/// 主循环里的 `driver_tick` / 组长 / 互聊路径完全同源（同一份 `threads`、
/// `pending_activation`、`hub`、`turn_tx` 等）。
pub(crate) struct BootAutoResumeCtx<'a, F: ?Sized> {
    pub(crate) threads: &'a mut HashMap<String, ThreadSession>,
    pub(crate) pending_activation: &'a mut HashMap<String, Option<Arc<ThreadRoot>>>,
    pub(crate) process_watches: &'a mut HashMap<String, ProcessWatch>,
    pub(crate) children_watches: &'a mut HashMap<String, ChildrenWatch>,
    pub(crate) uploads: &'a mut crate::image_upload::UploadRegistry,
    pub(crate) runtimes: &'a ProjectRuntimes,
    pub(crate) thread_roots: &'a ThreadRoots,
    pub(crate) models_path: &'a Path,
    pub(crate) live_settings:
        Option<&'a yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    pub(crate) cfg: &'a RuntimeConfig,
    pub(crate) hub: &'a Arc<crate::broadcast::Broadcaster>,
    pub(crate) turn_tx: &'a mpsc::Sender<TurnEvent>,
    pub(crate) pending: &'a crate::server::PendingApprovals,
    pub(crate) permission_timeout: Duration,
    /// 审批断连 / 超时语义，原样转交（见 [`crate::server::ApprovalDisconnectPolicy`]）。
    pub(crate) approval_policy: crate::server::ApprovalDisconnectPolicy,
    pub(crate) perm_seq: &'a Arc<AtomicU64>,
    pub(crate) theme: &'a ThemeHandle,
    pub(crate) workspaces: &'a Arc<WorkspaceIndex>,
    pub(crate) live_side_parents: Option<&'a Arc<crate::side_conversation::LiveSideParents>>,
    pub(crate) live_sessions: Option<&'a Arc<crate::live_sessions::LiveSessions>>,
    /// 桌面端中继：交给 `ServeLauncher` → `start_thread_core`，使冷启动续跑的
    /// 会话同样能发互聊反向请求（spec §4.2）。
    pub(crate) peer_relay: Option<&'a Arc<crate::peer_messaging::PeerRelayClient>>,
    pub(crate) build_agent: &'a F,
    pub(crate) lead_inbox: &'a crate::lead::LeadInbox,
    pub(crate) lead_action_inbox: &'a crate::lead::LeadActionInbox,
    pub(crate) lead_gate: &'a crate::feature_gates::FeatureGate,
    pub(crate) peer_inbox: &'a crate::peer_messaging::PeerInbox,
    pub(crate) peer_gate: &'a crate::feature_gates::FeatureGate,
    pub(crate) persistent_gate: &'a crate::feature_gates::FeatureGate,
    pub(crate) active_ledger: &'a Arc<ActiveSessionLedger>,
    pub(crate) auto_resume_gate: &'a FeatureGate,
}

impl<'a, F: ?Sized> BootAutoResumeCtx<'a, F> {
    /// 按主循环同款参数构造一条 launcher（reborrow 全部 `&mut` 局部量）。
    fn launcher(&mut self) -> ServeLauncher<'_, F> {
        ServeLauncher {
            threads: &mut *self.threads,
            pending_activation: &mut *self.pending_activation,
            process_watches: &mut *self.process_watches,
            children_watches: &mut *self.children_watches,
            uploads: &mut *self.uploads,
            runtimes: self.runtimes,
            thread_roots: self.thread_roots,
            models_path: self.models_path,
            live_settings: self.live_settings,
            cfg: self.cfg,
            hub: self.hub,
            turn_tx: self.turn_tx,
            pending: self.pending,
            permission_timeout: self.permission_timeout,
            approval_policy: self.approval_policy,
            perm_seq: self.perm_seq,
            theme: self.theme,
            workspaces: self.workspaces,
            live_side_parents: self.live_side_parents,
            live_sessions: self.live_sessions,
            peer_relay: self.peer_relay,
            build_agent: self.build_agent,
            lead_inbox: self.lead_inbox,
            lead_action_inbox: self.lead_action_inbox,
            lead_gate: self.lead_gate,
            peer_inbox: self.peer_inbox,
            peer_gate: self.peer_gate,
            persistent_gate: self.persistent_gate,
            active_ledger: Some(self.active_ledger),
            lead_target: None,
            #[cfg(test)]
            before_prompt_send: None,
        }
    }
}

/// 冷装配一条账本条目并投递恢复提示词（启动阶段与主循环延迟重试共用）。
///
/// `retry_delays_ms` 仅在启动阶段传入 [`BOOT_LOCK_RETRY_DELAYS_MS`]；主循环重试
/// 传空切片表示「本拍只试一次、不 sleep」，避免阻塞主循环。
async fn restore_and_deliver_once<F>(
    ctx: &mut BootAutoResumeCtx<'_, F>,
    entry: &ActiveSessionEntry,
    retry_delays_ms: &[u64],
) -> anyhow::Result<()>
where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    let persistent_gate = ctx.persistent_gate;
    let mut launcher = ctx.launcher();
    let mut attempt_idx = 0usize;
    let restore_res = loop {
        match launcher
            .restore_driver_thread(
                &entry.thread_id,
                &entry.cwd,
                entry.extra_session_env.clone(),
            )
            .await
        {
            Ok(()) => break Ok(()),
            Err(error) if is_busy_driver_error(&error) && attempt_idx < retry_delays_ms.len() => {
                let delay_ms = retry_delays_ms[attempt_idx];
                attempt_idx += 1;
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            Err(error) => break Err(error),
        }
    };
    restore_res?;
    if entry.persistent_mode
        && (persistent_gate)()
        && let Some(session) = launcher.threads.get(&entry.thread_id)
    {
        session.persistent_mode.set_enabled(true);
    }
    let prompt = build_recovery_prompt(entry);
    let recovery = RecoveryContext {
        root_turn_id: entry.root_turn_id.clone(),
        attempt: entry.recovery_attempts.saturating_add(1),
    };
    launcher
        .prepare_and_deliver_with_recovery(&entry.thread_id, &prompt, Some(recovery))
        .await
        .map(|_| ())
}

/// 启动自动续跑调度器（Spec §3.3）。
///
/// 门控检查在最前：开关关闭时直接返回空报告（不读盘、不删账本、不建 launcher）。
pub(crate) async fn run_boot_auto_resume<F>(
    mut ctx: BootAutoResumeCtx<'_, F>,
) -> BootAutoResumeReport
where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    if !(ctx.auto_resume_gate)() {
        return BootAutoResumeReport::default();
    }
    let entries = ctx.active_ledger.load_from_disk();
    if entries.is_empty() {
        return BootAutoResumeReport::default();
    }
    let selection = select_resumable_entries(entries, epoch_secs(), resolve_stale_ttl_secs());

    let mut report = BootAutoResumeReport::default();
    let mut to_remove: Vec<String> = Vec::new();
    // 提前取出 Copy 引用，避免在 launcher 的 `&mut ctx` 借用期间再读 ctx 字段。
    let active_ledger = ctx.active_ledger;

    for (entry, reason) in selection.dropped {
        eprintln!(
            "[app-server] auto-resume dropped {}: {:?}",
            entry.thread_id, reason
        );
        to_remove.push(entry.thread_id);
        report.skipped += 1;
    }

    for entry in selection.resumable {
        if ctx.threads.contains_key(&entry.thread_id) {
            report.skipped += 1;
            continue;
        }
        if !crate::thread_store::is_valid_thread_id(&entry.thread_id) {
            eprintln!(
                "[app-server] auto-resume skipped for {}: invalid thread id",
                entry.thread_id
            );
            to_remove.push(entry.thread_id);
            report.skipped += 1;
            continue;
        }

        // 旧 sidecar 排空期间 `thread.lock` 可能仍被占用：先做有界退避重试；
        // 退避耗尽仍 `Busy` 的条目绝不删账本，延后到主循环 `retry_deferred_auto_resume`。
        match restore_and_deliver_once(&mut ctx, &entry, BOOT_LOCK_RETRY_DELAYS_MS).await {
            Ok(()) => report.resumed += 1,
            Err(error) if is_busy_driver_error(&error) => {
                eprintln!(
                    "[app-server] auto-resume deferred for {}: thread lock busy, will retry in main loop",
                    entry.thread_id
                );
                report
                    .deferred
                    .push(DeferredAutoResume { entry, attempts: 0 });
            }
            Err(error) => {
                eprintln!(
                    "[app-server] auto-resume skipped for {}: {error}",
                    entry.thread_id
                );
                to_remove.push(entry.thread_id);
                report.failed += 1;
            }
        }
    }

    active_ledger.remove_many(&to_remove);
    report
}

/// 主循环延迟重试（Spec §3.3.3）：对启动阶段因 `Busy` 延后的条目每拍尝试一次
/// 单发恢复（不 sleep，避免堵住主循环）。
///
/// - 会话已进入 `threads`（被其它路径加载）→ 移出 `deferred`，计入 `skipped`；
/// - 恢复并投递成功 → 移出 `deferred`，计入 `resumed`；
/// - 再次 `Busy` → `attempts += 1`；未达 [`DEFERRED_RESUME_MAX_ATTEMPTS`] 留待
///   下一拍，耗尽则移出并计入 `failed`，但**绝不删除账本条目**（另一个进程仍
///   持有该会话的锁，应由它负责清理）；
/// - 非 `Busy` 终态错误 → 移出并计入 `failed`，同时清理账本条目。
pub(crate) async fn retry_deferred_auto_resume<F>(
    ctx: &mut BootAutoResumeCtx<'_, F>,
    deferred: &mut Vec<DeferredAutoResume>,
) -> BootAutoResumeReport
where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    if deferred.is_empty() {
        return BootAutoResumeReport::default();
    }
    let mut report = BootAutoResumeReport::default();
    let mut remaining = Vec::new();
    let mut to_remove = Vec::new();

    for mut item in std::mem::take(deferred) {
        if ctx.threads.contains_key(&item.entry.thread_id) {
            report.skipped += 1;
            continue;
        }
        match restore_and_deliver_once(ctx, &item.entry, &[]).await {
            Ok(()) => {
                report.resumed += 1;
            }
            Err(error) if is_busy_driver_error(&error) => {
                item.attempts = item.attempts.saturating_add(1);
                if item.attempts < DEFERRED_RESUME_MAX_ATTEMPTS {
                    remaining.push(item);
                } else {
                    eprintln!(
                        "[app-server] auto-resume gave up waiting for busy thread {} after {} retries (ledger entry preserved)",
                        item.entry.thread_id, item.attempts
                    );
                    report.failed += 1;
                }
            }
            Err(error) => {
                eprintln!(
                    "[app-server] auto-resume skipped for {}: {error}",
                    item.entry.thread_id
                );
                to_remove.push(item.entry.thread_id);
                report.failed += 1;
            }
        }
    }

    ctx.active_ledger.remove_many(&to_remove);
    *deferred = remaining;
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::active_session_ledger::LedgerSessionStatus;

    fn sample_entry(driver_project: Option<&str>, driver_ref: Option<&str>) -> ActiveSessionEntry {
        ActiveSessionEntry {
            thread_id: "thread-1".to_string(),
            cwd: "/tmp/work".to_string(),
            turn_id: "turn-1".to_string(),
            root_turn_id: "turn-1".to_string(),
            recovery_attempts: 0,
            status: LedgerSessionStatus::Running,
            started_at: 1_000,
            updated_at: 1_000,
            driver_project: driver_project.map(str::to_string),
            driver_ref: driver_ref.map(str::to_string),
            extra_session_env: Vec::new(),
            persistent_mode: false,
        }
    }

    fn driver_failure(code: crate::session_driver::DriverErrorCode) -> anyhow::Error {
        anyhow::Error::new(crate::session_driver::DriverActionFailure {
            code,
            message: "boom".to_string(),
        })
    }

    #[test]
    fn busy_retry_delays_are_bounded_backoff() {
        assert_eq!(BOOT_LOCK_RETRY_DELAYS_MS, &[100, 200, 400, 800]);
    }

    #[test]
    fn is_busy_driver_error_matches_only_busy() {
        use crate::session_driver::DriverErrorCode;
        assert!(is_busy_driver_error(&driver_failure(DriverErrorCode::Busy)));
        assert!(!is_busy_driver_error(&driver_failure(
            DriverErrorCode::RestoreFailed
        )));
        assert!(!is_busy_driver_error(&driver_failure(
            DriverErrorCode::ThreadNotFound
        )));
        assert!(!is_busy_driver_error(&driver_failure(
            DriverErrorCode::DeliveryFailed
        )));
        assert!(!is_busy_driver_error(&driver_failure(
            DriverErrorCode::WorkdirMissing
        )));
        assert!(!is_busy_driver_error(&anyhow::anyhow!("plain error")));
    }

    #[test]
    fn recovery_prompt_is_normal_for_plain_session() {
        assert_eq!(
            build_recovery_prompt(&sample_entry(None, None)),
            NORMAL_RECOVERY_PROMPT
        );
    }

    #[test]
    fn recovery_prompt_is_kanban_when_driver_project_or_ref_present() {
        assert_eq!(
            build_recovery_prompt(&sample_entry(Some("proj"), None)),
            KANBAN_RECOVERY_PROMPT
        );
        assert_eq!(
            build_recovery_prompt(&sample_entry(None, Some("card-7"))),
            KANBAN_RECOVERY_PROMPT
        );
        assert_eq!(
            build_recovery_prompt(&sample_entry(Some("proj"), Some("card-7"))),
            KANBAN_RECOVERY_PROMPT
        );
    }
}
