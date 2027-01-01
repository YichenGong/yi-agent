//! 普通会话跨项目互聊在**主循环**里的执行端。
//!
//! 与 [`super::lead_actions`] 同构：工具只把请求投入 [`crate::peer_messaging::PeerInbox`]，
//! 真正做目标解析、熔断检查与投递的是这里。它必须跑在主循环的 `select!` 分支内
//! （而不是 `tokio::spawn`）：目标解析要读主循环独占的 `threads`，投递经
//! [`ServeLauncher`] 还要 `&mut` 借同一批宿主局部量——拆成 `'static` 任务就得把
//! 「一个主循环串行拥有 threads」这条前提改成共享可变状态。
//!
//! 本模块只借用主循环的局部量，不持有 `AppState`（那是按 RPC 请求现造的）。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use tokio::sync::mpsc;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_subagent::thread_root::ThreadRoot;

use crate::feature_gates::FeatureGate;
use crate::peer_messaging::{
    PEER_MAX_AUTO_EXCHANGES, PeerExchangeGuard, PeerInbox, PeerMessageRequest, format_peer_message,
    format_peer_message_with_env,
};
use crate::server::driver::launcher::ServeLauncher;
use crate::server::{ChildrenWatch, ProcessWatch, ProjectRuntimes, ThreadRoots, TurnEvent};
use crate::session::ThreadSession;
use crate::theme_tool::ThemeHandle;
use crate::thread_store::{ThreadStore, is_lead_meta};
use crate::workspace_index::WorkspaceIndex;

/// 执行一次跨项目会话互聊请求所需的全部主循环局部量。
///
/// 字段与 [`super::lead_actions::LeadActionCtx`] 中投递路径实际用到的那部分一一
/// 对应：构造 [`ServeLauncher`] 需要整组 `&mut` 宿主局部量，故这里逐字段借用而
/// 不是共享状态。`peer_exchange_guard` 是主循环独占的熔断计数表，与 `lead` 的
/// 那张刻意分开。
pub(crate) struct PeerActionCtx<'a> {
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
    /// 桌面端中继。冷启动的目标会话要拿到它，互聊工具才能继续发反向请求
    /// （spec §4.2）；`None` = 该宿主没有中继。
    pub(crate) peer_relay: Option<&'a Arc<crate::peer_messaging::PeerRelayClient>>,
    /// 与 `rpc::BuildAgent` 同一份工厂类型（理由见 `LeadActionCtx::build_agent`）。
    pub(crate) build_agent: crate::rpc::BuildAgent<'a>,
    pub(crate) lead_inbox: &'a crate::lead::LeadInbox,
    pub(crate) lead_action_inbox: &'a crate::lead::LeadActionInbox,
    pub(crate) lead_gate: &'a crate::feature_gates::FeatureGate,
    /// 互聊开关。每请求现读：生产默认常开（`feature_gates::always_on()`），
    /// 运行期关掉后旧会话也不能再经主循环投递——工具侧的门控只是第一道；保留闭包
    /// 判定以便无头单项目宿主与防御性测试显式关闭。
    pub(crate) peer_gate: &'a FeatureGate,
    /// 主会话持久模式总开关：每请求现读（与其余实验功能开关同形）。
    pub(crate) persistent_gate: &'a crate::feature_gates::FeatureGate,
    /// 实时运行态账本：转交 `ServeLauncher` → `start_thread_core`。
    pub(crate) active_ledger: Option<&'a Arc<crate::active_session_ledger::ActiveSessionLedger>>,
    /// 双向防循环熔断计数表（主循环独占）。
    pub(crate) peer_exchange_guard: &'a mut PeerExchangeGuard,
    /// 主循环共享的互聊信箱。冷启动目标会话时要把它交给 `start_thread_core`，
    /// 使新装配的会话工具投进**本主循环**消费的同一通道。
    pub(crate) peer_inbox: &'a PeerInbox,
}

impl PeerActionCtx<'_> {
    /// 处理一条互聊投递请求，返回给工具侧的回执。
    ///
    /// 顺序即 spec §4.2：开关 → 参数/自发 → 目标定位 → 目标类型边界 → 熔断 →
    /// 拼装前缀并投递 → 成功才计数。`req` 只读借用：回执的 `reply` 仍归调用方
    /// 所有，调用方在**所有**提前返回路径上都能把 `Err` 送回去，不会让等待方
    /// 只能等到 15 秒超时。
    ///
    /// 跨环境来信（`from_environment` 非空）与同环境来信共用这条投递路径，但
    /// 自发校验与本地熔断计数只对同环境生效：跨端熔断由桌面端 `PeerRelayHub`
    /// 按 `slot:thread` 维护，而两个不同环境理论上可能撞上同名 `thread_id`。
    pub(crate) async fn handle_peer_message(
        &mut self,
        req: &PeerMessageRequest,
    ) -> Result<String, String> {
        // 1. 实时开关：与 `ask_lead` 同一判定，运行期关掉开关后旧会话也不能再投。
        if !crate::feature_gates::is_enabled(Some(self.peer_gate)) {
            return Err("会话互聊功能未开启。".to_string());
        }
        // 2. 参数与自发校验。空白消息与自投在工具侧已挡过一次；主循环再挡一次是
        //    因为工具可以被绕过（例如测试直接投信箱），且错误文案必须一致。
        let message = req.message.trim();
        if message.is_empty() {
            return Err("消息内容不能为空。".to_string());
        }
        let remote_env = remote_environment(req);
        if remote_env.is_none() && req.from_thread_id == req.to_thread_id {
            return Err("不能向当前会话自身发送消息。".to_string());
        }
        // 3. 跨项目定位目标：热会话优先（内存里有权威 cwd），否则遍历工作区索引
        //    读落盘 meta。两者都没有 → 明确报未找到，而不是猜一个目录去投。
        let (target_cwd, is_lead) = self.resolve_target(&req.to_thread_id)?;
        // 4. 目标类型边界：看板卡片（驱动 worktree）与组长都不在互聊范围内。
        //    worktree 判定在前：worktree 里的 `role:"lead"` 只可能是误落盘，按
        //    `is_lead_meta` 同一口径它本就不算组长，但错误文案应指向真正的原因。
        if crate::driver_worktree::is_driver_worktree(Path::new(&target_cwd)) {
            return Err("目标会话是看板卡片会话，禁止直接发送消息。".to_string());
        }
        if is_lead {
            return Err("目标会话是项目组长会话，请勿通过普通会话互聊通道发送。".to_string());
        }
        // 5. 熔断检查：在读标题/投递这类有副作用的动作之前先判配额。
        //    跨环境对不占本地配额（见本函数文档）。
        if remote_env.is_none() {
            self.peer_exchange_guard.check(
                &req.from_thread_id,
                &req.to_thread_id,
                PEER_MAX_AUTO_EXCHANGES,
            )?;
        }
        // 6. 拼装来源前缀：跨环境来信直接用请求携带的标题/项目，同环境来信现读
        //    发送方落盘 meta 与 cwd 末段目录名。
        let formatted = compose_peer_message(req, message);
        // 7. 复用统一投递原语：热+运行中走插话、热+空闲走宣告三件套、冷会话载入
        //    历史再起 driver。`is_lead_target = false` 保持普通会话语义。
        let mut launcher = ServeLauncher {
            threads: self.threads,
            pending_activation: self.pending_activation,
            process_watches: self.process_watches,
            children_watches: self.children_watches,
            uploads: self.uploads,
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
            lead_target: None,
            lead_gate: self.lead_gate,
            peer_inbox: self.peer_inbox,
            peer_gate: self.peer_gate,
            persistent_gate: self.persistent_gate,
            active_ledger: self.active_ledger,
            #[cfg(test)]
            before_prompt_send: None,
        };
        launcher
            .deliver_prompt_to_thread(
                self.build_agent,
                Path::new(&target_cwd),
                &req.to_thread_id,
                false,
                formatted,
            )
            .await
            .map_err(|error| format!("向会话 {} 投递失败：{error}", req.to_thread_id))?;
        // 8. 成功才计数：投递失败（队列满/装配失败等）不消耗配额。
        if remote_env.is_none() {
            self.peer_exchange_guard
                .increment(&req.from_thread_id, &req.to_thread_id);
        }
        Ok(format!("消息已异步投递至会话 {}。", req.to_thread_id))
    }

    /// 定位目标会话的 `(cwd, is_lead)`。
    ///
    /// 热会话先查 `threads`（内存里的 cwd 是权威值）；未命中再遍历
    /// `workspaces.picker_list()` 的每个项目目录读落盘 meta。`picker_list` 已滤掉
    /// 驱动/看板 worktree，故看板目标只可能从热路径命中，再由调用方的
    /// `is_driver_worktree` 边界拒绝。
    fn resolve_target(&self, to_thread_id: &str) -> Result<(String, bool), String> {
        if let Some(session) = self.threads.get(to_thread_id) {
            let cwd = session.cwd.clone();
            let is_lead = session
                .store
                .read_meta(to_thread_id)
                .ok()
                .flatten()
                .map(|meta| is_lead_meta(&meta))
                .unwrap_or(false);
            return Ok((cwd, is_lead));
        }
        for dir in self.workspaces.picker_list() {
            let store = ThreadStore::new(Path::new(&dir));
            if let Ok(Some(meta)) = store.read_meta(to_thread_id) {
                let is_lead = is_lead_meta(&meta);
                return Ok((meta.cwd, is_lead));
            }
        }
        Err(format!("未找到目标会话 {to_thread_id}。"))
    }
}

/// 跨环境来信的来源环境标识；`None` 表示同环境（空白等价于未填）。
///
/// 与 [`crate::peer_messaging::format_peer_message_with_env`] 的判定口径一致，
/// 保证「要不要跳过自发校验/本地熔断」与「拼哪种前缀」不会各判一套。
fn remote_environment(req: &PeerMessageRequest) -> Option<&str> {
    req.from_environment
        .as_deref()
        .map(str::trim)
        .filter(|env| !env.is_empty())
}

/// 拼装投递给目标会话的消息正文（来源前缀 + 消息）。
///
/// - 跨环境来信：标题/项目只能取请求携带的值（对方的 `cwd` 本机不可知），前缀
///   走 `<env>:<thread_id>`。
/// - 同环境来信：与改造前完全一致，现读发送方落盘 meta 的标题、项目名取
///   `from_cwd` 末段目录名。
fn compose_peer_message(req: &PeerMessageRequest, message: &str) -> String {
    match remote_environment(req) {
        Some(environment) => format_peer_message_with_env(
            Some(environment),
            &req.from_thread_id,
            req.from_title.as_deref(),
            req.from_project.as_deref(),
            message,
        ),
        None => {
            let title = ThreadStore::new(&req.from_cwd)
                .read_meta(&req.from_thread_id)
                .ok()
                .flatten()
                .and_then(|meta| meta.title);
            format_peer_message(
                &req.from_thread_id,
                title.as_deref(),
                &req.from_cwd,
                message,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tokio::sync::oneshot;

    fn request(
        from_cwd: PathBuf,
        from_environment: Option<&str>,
        from_title: Option<&str>,
        from_project: Option<&str>,
    ) -> PeerMessageRequest {
        let (reply, _reply_rx) = oneshot::channel();
        PeerMessageRequest {
            from_thread_id: "thread-1".to_string(),
            from_cwd,
            to_thread_id: "thread-target".to_string(),
            message: "loss 已收敛".to_string(),
            from_environment: from_environment.map(str::to_string),
            from_title: from_title.map(str::to_string),
            from_project: from_project.map(str::to_string),
            reply,
        }
    }

    #[test]
    fn remote_peer_message_uses_request_metadata_instead_of_local_store() {
        // 跨环境来信的 cwd 本机不可知（空路径）：标题/项目只能取请求里携带的值。
        let req = request(
            PathBuf::new(),
            Some("prod-gpu"),
            Some("训练任务"),
            Some("trainer"),
        );
        assert_eq!(remote_environment(&req), Some("prod-gpu"));
        assert_eq!(
            compose_peer_message(&req, "loss 已收敛"),
            "[来自会话 prod-gpu:thread-1 | 训练任务 @ trainer] loss 已收敛"
        );
    }

    #[test]
    fn blank_environment_is_treated_as_same_environment() {
        let req = request(PathBuf::new(), Some("   "), Some("训练任务"), None);
        assert_eq!(remote_environment(&req), None);
    }

    #[test]
    fn local_peer_message_keeps_legacy_prefix_from_cwd() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("web");
        std::fs::create_dir_all(&project).unwrap();
        // 同环境路径不看请求里的 title/project，仍读发送方落盘 meta 与 cwd 末段
        // 目录名（此处无 meta → 省略标题段）。
        let req = request(
            project,
            None,
            Some("ignored-title"),
            Some("ignored-project"),
        );
        assert_eq!(remote_environment(&req), None);
        assert_eq!(
            compose_peer_message(&req, "hi"),
            "[来自会话 thread-1 @ web] hi"
        );
    }
}
