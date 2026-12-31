//! 会话索引、store 定位、线程摘要与客户端决策解析。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 3）。本组被 `rpc/thread.rs` 直接
//! 引用 11 个函数，`server.rs` 的 re-export 必须完整。

use crate::protocol::{Notification, RequestId, RpcError, ThreadStatus};
use crate::session::ThreadSession;
use crate::workspace_index::WorkspaceIndex;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};
use yi_agent_core::permission::Decision;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_subagent::thread_root::ThreadRoot;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::server::{
    BuiltAgent, ProjectRuntimes, SessionAssembleContext, ThreadRoots, attach_cwd_runtime_with,
    build_runtime_tooling, err_response, project_key, read_task_trace, wrap_for_delegation,
    write_notification, write_response,
};

/// 标签显示名的长度上限。必须与前端 `desktop/src/lib/threadTags.ts` 的
/// `TAG_NAME_MAX_LEN` 一致——超出会撑破菜单。
///
/// `pub(crate)`:校验 arm 在 `ui/settings/write` 搬进 `rpc/ui.rs` 后仍要读它
/// (测试模块经 `use super::*` 也取同一份)。
pub(crate) const TAG_NAME_MAX_LEN: usize = 24;
/// 一次 attach 的结果:可能被换过工具集的 agent,以及该 thread 首个 turn 要激活的 runtime。
pub(crate) struct Activation {
    pub(crate) built: BuiltAgent,
    pub(crate) runtime: Option<Arc<ThreadRoot>>,
    /// 降级装配的**真实原因**(`runtime: None` 时才有值;成功为 `None`)。
    ///
    /// 为什么需要它:降级会保留原 agent,而原 agent 的工具集里**没有**调用方要求
    /// 注入的那些环境变量。对 RPC 起的会话这无所谓(它从不要 env);对驱动侧的冷
    /// 装配则不行——插件注入的卡片句柄若是假的,合并 objective 里的状态命令会
    /// 打到错误的地方。所以冷装配必须能看见「我确实降级了、原因是这个」,再由它
    /// 决定是报 `RestoreFailed` 还是接受无委派(见 `server/driver_resume.rs`)。
    pub(crate) tooling_error: Option<String>,
}

/// Tell the client this conversation is open but cannot delegate *yet*.
///
/// Written immediately after `thread/started`, and only when the attach degraded:
/// the conversation is real (it is registered, persisted, and usable for chat), so
/// the honest state is "open, no delegation", never a refused request the user can
/// only retry into a daemon that will refuse again for the same reason. The cause
/// travels verbatim, because the one fact that helps ("this generation is draining;
/// wait for the next one") is only ever in `tooling_error`.
///
/// `turn_id` is empty and `ready` is `false`: this is a fact about the conversation,
/// not about a turn. A turn that later manages to prepare delegation announces its
/// own status with a real `turn_id` (see `turn_driver`).
pub(crate) async fn notify_delegation_unavailable(
    hub: &crate::broadcast::Broadcaster,
    thread_id: &str,
    reason: String,
) -> anyhow::Result<()> {
    write_notification(
        hub,
        &Notification::DelegationStatusUpdated {
            thread_id: thread_id.to_string(),
            turn_id: String::new(),
            ready: false,
            failure: Some(crate::protocol::DelegationFailurePayload {
                code: "unavailable".to_string(),
                reason,
            }),
        },
    )
    .await
}
/// The runtime a conversation's root is built on, plus the root itself, attached.
///
/// One implementation for both callers: the initial attach at `thread/start` /
/// `thread/resume` and the per-turn retry of a degraded conversation. They must
/// agree on every step -- which project runtime, which client the attach is
/// attributed to, which kind of root, which scope -- because a retry that built a
/// root differently would look healthy while presenting an identity the daemon
/// never authorized.
///
/// Returns the error *already shaped for the wire* (`subagent runtime
/// unavailable: …` / `subagent root could not attach: …`), so the caller reports
/// the failing stage rather than re-deriving it.
#[allow(clippy::too_many_arguments)]
fn attach_thread_root(
    runtimes: &ProjectRuntimes,
    runtime_dir: &Path,
    models_path: &Path,
    thread_cfg: &RuntimeConfig,
    cwd: &str,
    thread_id: &str,
    extra_roots: &[PathBuf],
    live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> Result<Arc<ThreadRoot>, String> {
    let binding = attach_cwd_runtime_with(
        runtimes,
        runtime_dir,
        thread_cfg,
        models_path,
        live_settings,
    )
    .map_err(|cause| {
        tracing::warn!(
            stage = "attach",
            %cause,
            cwd,
            "subagent delegation unavailable for this thread"
        );
        format!("subagent runtime unavailable: {cause}")
    })?;
    // The daemon is shared per project, but the root is per conversation: the
    // root is what carries the child budget, so two conversations in one
    // directory must never share it.
    // The same captured set that goes into the thread meta: a conversation's
    // delegation root must carry the same linked roots the rest of the session
    // was built with, or the two disagree with no way to notice.
    let root = ThreadRoot::new(
        Arc::clone(&binding),
        thread_id,
        PathBuf::from(cwd),
        extra_roots.to_vec(),
    );
    if let Err(cause) = root.attach() {
        tracing::warn!(
            stage = "attach_root",
            %cause,
            cwd,
            thread_id,
            "subagent delegation unavailable for this thread"
        );
        return Err(format!("subagent root could not attach: {cause}"));
    }
    Ok(root)
}

/// Everything a later turn needs to retry a failed delegation attach.
///
/// A conversation that could not attach at `thread/start` opens degraded by
/// design, but the cause is often a startup race (the desktop shell registers its
/// lease while the sidecar attaches) rather than a permanent refusal. Without a
/// retry the driver keeps `foreground_root = None` for the life of the process
/// and every turn reports the same generic sentence, even after the cause is
/// long gone.
///
/// This is the retry, captured once when the driver is spawned: the same inputs
/// the original attach was given, so a retry cannot succeed under a different
/// identity than the one the conversation would have had.
#[derive(Clone)]
pub(crate) struct DelegationReattacher {
    pub(crate) runtimes: ProjectRuntimes,
    pub(crate) thread_roots: ThreadRoots,
    pub(crate) models_path: PathBuf,
    /// This conversation's runtime config: `workdir` is its cwd and its sandbox
    /// baseline has already been applied, exactly as the initial attach did.
    pub(crate) thread_cfg: RuntimeConfig,
    pub(crate) runtime_dir: PathBuf,
    pub(crate) cwd: String,
    pub(crate) thread_id: String,
    pub(crate) extra_roots: Vec<PathBuf>,
    pub(crate) live_settings:
        Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
}

impl DelegationReattacher {
    /// Capture the retry inputs, deriving `thread_cfg` exactly as `attach_delegation`
    /// does.
    ///
    /// Deriving it here rather than at each call site is the point: a call site that
    /// forgot the sandbox baseline would retry under a different policy than the
    /// conversation was opened with, and nothing would say so.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        runtimes: &ProjectRuntimes,
        thread_roots: &ThreadRoots,
        models_path: &Path,
        cfg: &RuntimeConfig,
        cwd: &str,
        thread_id: &str,
        extra_roots: &[PathBuf],
        live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
        sandbox_baseline: Option<crate::session_sandbox::SandboxBaseline>,
    ) -> Self {
        let mut thread_cfg = cfg.clone();
        thread_cfg.workdir = PathBuf::from(cwd);
        // Overwrite the per-call copy only: `cfg` is the process-wide default shared
        // by every conversation, and writing this conversation's baseline into it
        // would leak one conversation's sandbox into the next one built.
        if let Some(baseline) = sandbox_baseline {
            thread_cfg.sandbox = baseline.mode;
            thread_cfg.sandbox_promotable = baseline.promotable;
        }
        Self {
            runtimes: Arc::clone(runtimes),
            thread_roots: Arc::clone(thread_roots),
            models_path: models_path.to_path_buf(),
            thread_cfg,
            runtime_dir: yi_agent_subagent::attach::project_runtime_directory(Path::new(cwd)),
            cwd: cwd.to_string(),
            thread_id: thread_id.to_string(),
            extra_roots: extra_roots.to_vec(),
            live_settings: live_settings.cloned(),
        }
    }

    /// Install the delegation tools for a root this retry attached.
    ///
    /// A conversation that opened degraded has no root at assembly, so its agent
    /// was built without the five tools. When a later turn heals the attach, the
    /// tools have to be added exactly once -- from the policy this conversation was
    /// opened with, never today's defaults. This is a heal-time install, not a
    /// per-turn one: after it succeeds `foreground_root` is set, so the retry block
    /// that calls it never runs again.
    pub(crate) fn register_attached_root_tools(
        &self,
        registry: &mut yi_agent_core::ToolRegistry,
        root: Arc<ThreadRoot>,
        caller: yi_agent_subagent::CallerContext,
    ) {
        let controller = yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(self.thread_cfg.yolo),
            self.thread_cfg.sandbox,
            self.thread_cfg.sandbox_promotable,
        )
        .with_windows_allow_unsandboxed(
            yi_agent_runtime::config::windows_default_allow_unsandboxed()
                && !self.thread_cfg.windows_strict_sandbox,
        );
        yi_agent_subagent::register_application_subagent_tools_in_thread(
            registry,
            root,
            controller,
            Some(self.thread_id.clone()),
            caller,
        );
    }

    /// Retry this conversation's attach and publish the root on success.
    ///
    /// The root is published only after it is attached: a root a later turn could
    /// use must be usable, and `thread_roots` is what the rest of the server (and
    /// `thread/delete`) consults. On failure nothing is published, so the
    /// conversation stays honestly degraded and the next turn can try again.
    pub(crate) fn try_attach_root(&self) -> Result<Arc<ThreadRoot>, String> {
        let root = attach_thread_root(
            &self.runtimes,
            &self.runtime_dir,
            &self.models_path,
            &self.thread_cfg,
            &self.cwd,
            &self.thread_id,
            &self.extra_roots,
            self.live_settings.as_ref(),
        )?;
        self.thread_roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(self.thread_id.clone(), Arc::clone(&root));
        Ok(root)
    }
}

/// 为该 cwd 的 agent 接上委派能力。失败即降级:保留原 agent,只记 trace。
///
/// 调用方必须已拿到 `build_agent` 的产物,且**不得**在 `threads` 的可变借用内调用:
/// 本函数只经 `runtimes` 的 `Mutex` 访问,不触碰 `threads`,所以先调用、再
/// `threads.insert(..)` 是安全的。
///
/// 阻塞部分(`attach_thread_root` 的 daemon 探活/拉起与 `build_runtime_tooling`
/// 的工具/权限装配)整体移入 `tokio::task::spawn_blocking`,主循环只在 await
/// 返回后做纯内存操作(`thread_roots` 登记 + `wrap_for_delegation`)。
///
/// `defer_tool_setup` 声明本 agent 是否由生产工厂按延迟工具装配建出(空注册表 +
/// 占位权限检查器)。开启时若委派装配降级,这里立刻走兜底重建
/// ([`ensure_fallback_tools_attached`])补回完整内置工具与真实权限检查器,再返回;
/// 兜底本身失败则返回 `Err`——调用方不得把占位工具集的 agent 登记进 `threads`。
///
/// `spawn_blocking` 任务 panic(`JoinError`)时按降级处理并返回兜底结果:若 panic
/// 发生在 root 已 attach 之后,该 root 未登记进 `thread_roots`、这里也无法拿到它
/// 去 detach(daemon 侧由自身的空闲回收兜底);发生在 attach 之前的 panic 不留
/// 任何残留。日志会记录 `JoinError` 便于排查。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn attach_delegation_async(
    runtimes: &ProjectRuntimes,
    thread_roots: &ThreadRoots,
    runtime_dir: &Path,
    models_path: &Path,
    cfg: &RuntimeConfig,
    cwd: &str,
    thread_id: &str,
    theme: &crate::theme_tool::ThemeHandle,
    // 本次会话的关联根（主根之外），由调用方捕获后传入——**不在此处读线程局部
    // 槽位**（已删除），否则调用点一旦漏传就会静默拿到空集。
    extra_roots: Vec<PathBuf>,
    lead_inbox: &crate::lead::LeadInbox,
    // 组长动作信箱。转交 `build_runtime_tooling`,使组长会话拿到四个编排工具。
    lead_action_inbox: &crate::lead::LeadActionInbox,
    // 组长开关的判定函数。逐调用传入；`build_runtime_tooling` 在**装配这一刻**
    // 调一次，于是新会话与 `thread/resume` 立即按当前值生效（spec §4.5）。
    // `None` = 装配方漏传，按关处理（fail closed）。
    lead_gate: Option<&crate::feature_gates::FeatureGate>,
    // 调用方额外注入给本会话 shell 的环境变量（见 `build_runtime_tooling`）。
    extra_session_env: Vec<(String, String)>,
    // 全局工作区索引，只给组长的只读视野工具用（见 `build_runtime_tooling`）。
    // 由调用方传入而不是在这里现造：装配期造一份空的索引，组长就永远看不到
    // 本项目的看板卡片，而且这种缺失是完全静默的。
    workspaces: &Arc<WorkspaceIndex>,
    // 进程级运行期设置绑定。只有本进程自己起的 daemon 用得上（见
    // `attach_cwd_runtime`）；`None` 与历史行为逐字一致。
    live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    // The sandbox this conversation runs under. Passed in, never read from `cfg`
    // here: `cfg.sandbox` is today's default for *new* conversations, and using
    // it while re-opening an old one is the retroactive widening this whole
    // module is about. Callers resolve it from the conversation's own record.
    sandbox_baseline: Option<crate::session_sandbox::SandboxBaseline>,
    // 普通会话跨项目互聊的信箱与开关：转交 `build_runtime_tooling`,使普通会话
    // 在开关开启时拿到 `list_sessions` / `send_to_session`。
    peer_inbox: &crate::peer_messaging::PeerInbox,
    peer_gate: &crate::feature_gates::FeatureGate,
    live_sessions: Option<&Arc<crate::live_sessions::LiveSessions>>,
    // 桌面端中继。转交 `build_runtime_tooling`，使普通会话的互聊工具能发反向请求
    // （spec §4.2）；`None` = 该宿主没有中继，工具只看得见本环境。
    peer_relay: Option<&Arc<crate::peer_messaging::PeerRelayClient>>,
    // 本 agent 是否由 `defer_tool_setup` 建出（工厂跳过了工具/权限装配）。
    defer_tool_setup: bool,
    built: BuiltAgent,
) -> Result<Activation, String> {
    // Do not publish a root until its tooling is ready. A failed reassembly must
    // leave the previous conversation's root registered and usable. Probed
    // before the offload so the closure can roll back a root it created without
    // touching `thread_roots` from a blocking thread.
    let had_root = thread_roots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(thread_id);

    // The fallback inputs stay on this side: only built when the factory
    // actually deferred, and only consumed if the attach degrades.
    let fallback_input = defer_tool_setup.then(|| crate::server::FallbackToolingInput {
        cfg: cfg.clone(),
        cwd: cwd.to_string(),
        thread_id: thread_id.to_string(),
        extra_roots: extra_roots.clone(),
        theme: theme.clone(),
        sandbox_baseline,
        live_settings: live_settings.cloned(),
    });

    // Every argument crossing into the blocking task is owned Send + 'static.
    let runtimes_for_task = Arc::clone(runtimes);
    let runtime_dir_for_task = runtime_dir.to_path_buf();
    let models_path_for_task = models_path.to_path_buf();
    let cfg_for_task = cfg.clone();
    let cwd_for_task = cwd.to_string();
    let thread_id_for_task = thread_id.to_string();
    let theme_for_task = theme.clone();
    let extra_roots_for_task = extra_roots;
    let lead_inbox_for_task = lead_inbox.clone();
    let lead_action_inbox_for_task = lead_action_inbox.clone();
    let lead_gate_for_task = lead_gate.cloned();
    let workspaces_for_task = Arc::clone(workspaces);
    let live_settings_for_task = live_settings.cloned();
    let peer_inbox_for_task = peer_inbox.clone();
    let peer_gate_for_task = Arc::clone(peer_gate);
    let live_sessions_for_task = live_sessions.cloned();
    let peer_relay_for_task = peer_relay.cloned();
    let yolo_for_task = built.yolo.clone();

    let outcome = tokio::task::spawn_blocking(
        move || -> Result<(Arc<ThreadRoot>, crate::server::RuntimeTooling), String> {
            let mut thread_cfg = cfg_for_task;
            thread_cfg.workdir = PathBuf::from(&cwd_for_task);
            // Overwrite the per-call copy only. `cfg` is the process-wide default
            // shared by every conversation, so writing this conversation's
            // baseline into it would leak one conversation's sandbox into the
            // next one built.
            if let Some(baseline) = sandbox_baseline {
                thread_cfg.sandbox = baseline.mode;
                thread_cfg.sandbox_promotable = baseline.promotable;
            }
            // The runtime and the root in one step, shared with the per-turn
            // retry of a degraded conversation: a retry that built the root
            // differently would look healthy while presenting an identity the
            // daemon never authorized. The error is already shaped for the
            // wire, so a degraded activation carries the failing stage rather
            // than re-deriving it here.
            let root = attach_thread_root(
                &runtimes_for_task,
                &runtime_dir_for_task,
                &models_path_for_task,
                &thread_cfg,
                &cwd_for_task,
                &thread_id_for_task,
                &extra_roots_for_task,
                live_settings_for_task.as_ref(),
            )?;
            // `build_runtime_tooling` 会换掉工具集，`view_image` 的长边解析器
            // 要跟着本次会话的绑定走；关联根与运行期设置绑定都经显式装配上下文
            // 传入。
            let tooling_ctx = SessionAssembleContext::default()
                .with_extra_roots(extra_roots_for_task.clone())
                .with_live_settings(live_settings_for_task.clone());
            match build_runtime_tooling(
                &thread_cfg,
                &root,
                &thread_id_for_task,
                yolo_for_task,
                theme_for_task,
                &tooling_ctx,
                // 项目键从本次会话的 cwd 求得(与 `ask_lead` 的投递路由同一来源):
                // 会话给组长留言时,消息必须落到「本目录」的组长信箱。
                crate::thread_store::ThreadStore::new(Path::new(&cwd_for_task)).project_key(),
                lead_inbox_for_task,
                lead_action_inbox_for_task,
                &workspaces_for_task,
                lead_gate_for_task.as_ref(),
                extra_session_env,
                peer_inbox_for_task,
                Some(&peer_gate_for_task),
                live_sessions_for_task,
                peer_relay_for_task,
            ) {
                Ok(tooling) => Ok((root, tooling)),
                Err(cause) => {
                    // A stable root may already belong to the previous session.
                    // Only detach a root created solely for this failed assembly.
                    if !had_root {
                        root.detach();
                    }
                    tracing::warn!(
                        stage = "tooling",
                        %cause,
                        cwd = %cwd_for_task,
                        "subagent delegation unavailable for this thread"
                    );
                    Err(format!("runtime tooling could not be built: {cause}"))
                }
            }
        },
    )
    .await;

    let reason = match outcome {
        Ok(Ok((root, tooling))) => {
            thread_roots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(thread_id.to_string(), Arc::clone(&root));
            return Ok(Activation {
                built: wrap_for_delegation(built, tooling),
                runtime: Some(root),
                tooling_error: None,
            });
        }
        Ok(Err(reason)) => reason,
        Err(join) => {
            tracing::warn!(
                %join,
                cwd,
                thread_id,
                "delegation attach task aborted; degrading without delegation"
            );
            format!("subagent runtime unavailable: {join}")
        }
    };

    // Safety invariant: a deferred agent carries an empty/placeholder tool
    // registry and placeholder permission checker. It must never be handed back
    // for registration; rebuild the real tooling off the main loop first.
    let built = match fallback_input {
        Some(input) => {
            let reason_for_error = reason.clone();
            tokio::task::spawn_blocking(move || {
                crate::server::ensure_fallback_tools_attached(built, &input)
            })
            .await
            .map_err(|join| {
                format!("fallback tooling task failed after delegation degraded: {join}")
            })?
            .map_err(|cause| {
                format!(
                    "fallback tooling assembly failed after delegation degraded \
                         ({reason_for_error}): {cause}"
                )
            })?
        }
        None => built,
    };
    Ok(Activation {
        built,
        runtime: None,
        tooling_error: Some(reason),
    })
}
/// Reject an `agent/*` request for a conversation the server does not host.
///
/// Distinct from an unattached conversation, which exists and answers with an
/// empty result: a thread id that was never started is a caller error.
pub(crate) async fn require_known_thread(
    hub: &crate::broadcast::Broadcaster,
    client: &crate::broadcast::ClientId,
    threads: &HashMap<String, ThreadSession>,
    thread_id: &str,
    id: RequestId,
) -> anyhow::Result<bool> {
    if threads.contains_key(thread_id) {
        return Ok(true);
    }
    write_response(
        hub,
        client,
        err_response(id, RpcError::unknown_thread(thread_id)),
    )
    .await?;
    Ok(false)
}
/// The runtime socket a conversation's children live on.
///
/// The socket belongs to the attached project root, which is keyed by the
/// thread's own directory. A thread that never attached has no socket, and every
/// `agent/*` answer for it is empty rather than an error.
pub(crate) fn socket_for_thread(
    runtimes: &ProjectRuntimes,
    threads: &HashMap<String, ThreadSession>,
    thread_id: &str,
) -> Option<PathBuf> {
    let cwd = threads.get(thread_id)?.cwd.clone();
    let key = project_key(Path::new(&cwd));
    let entry = runtimes
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&key)?
        .clone();
    entry
        .ok()
        .and_then(|binding| binding.current().ok())
        .map(|handle| handle.socket_path)
}
/// The watch's opening frame carries the backlog the client would otherwise miss.
pub(crate) async fn snapshot_for_watch(
    runtimes: &ProjectRuntimes,
    threads: &HashMap<String, ThreadSession>,
    thread_id: &str,
    task_id: &str,
) -> Result<(Vec<crate::protocol::AgentTraceRow>, i64), RpcError> {
    read_task_trace(runtimes, threads, thread_id, task_id).await
}
/// 该投递层是否属于「丢了就修不回来」的状态机帧。
///
/// `List`：回合结束与 thread 状态，是前端 `turnActive` / 未读蓝点 / 审批框的
/// 唯一驱动。`Global`：审批已处理、错误、主题等跨会话信号，丢一帧会留下关不掉
/// 的弹窗。两者都只有少量帧，适合承担背压。
pub(crate) fn is_load_bearing(delivery: crate::protocol::Delivery) -> bool {
    matches!(
        delivery,
        crate::protocol::Delivery::List | crate::protocol::Delivery::Global
    )
}
/// 更新共享状态句柄并推送 `thread/status/updated`。
///
/// 加锁是同步的、不跨 `.await`；锁在写通知前即释放。锁中毒时沿用
/// `workspace_index.rs` 的恢复约定：取回内部值而非 panic(状态只是 UI 提示,
/// 不应因一次 panic 永久失效)。
pub(crate) async fn update_status(
    hub: &crate::broadcast::Broadcaster,
    handle: &std::sync::Mutex<ThreadStatus>,
    thread_id: &str,
    next: ThreadStatus,
) -> anyhow::Result<()> {
    *handle.lock().unwrap_or_else(|p| p.into_inner()) = next;
    write_notification(
        hub,
        &Notification::ThreadStatusUpdated {
            thread_id: thread_id.to_string(),
            status: next,
        },
    )
    .await
}
/// 读某 thread 的当前状态;不在内存(cold thread)一律 `Idle`。
pub(crate) fn thread_status(
    threads: &HashMap<String, ThreadSession>,
    thread_id: &str,
) -> ThreadStatus {
    threads
        .get(thread_id)
        .map(|s| *s.status.lock().unwrap_or_else(|p| p.into_inner()))
        .unwrap_or(ThreadStatus::Idle)
}
/// 跨工作目录收集已置顶的 thread meta，按置顶分区契约排序：
/// `pin_seq` 降序（越大越靠前），[`ThreadMeta::sort_key`] 降序，`thread_id` 升序。
///
/// 走进程级 `ThreadMetaCache` 而不是 `ThreadStore::list()`：`thread/listAll` 在
/// 同一个请求里先 `scan_workspace_metas` 再调这里，扫的是同一批 `.meta.json`。
/// 直接 `list()` 会把每个文件在本请求内完整读盘 + 反序列化**第二遍**，会话一多
/// 就是手机端每次刷新列表白等的一遍全盘扫描。语义（只认 `*.meta.json`、损坏文件
/// 记一行 stderr 后跳过、排序契约）与 `ThreadStore::list()` 逐字一致。
pub(crate) fn collect_pinned(workspaces: &WorkspaceIndex) -> Vec<crate::thread_store::ThreadMeta> {
    let mut out = Vec::new();
    for dir in workspaces.list() {
        let path = Path::new(&dir);
        let store = crate::thread_store::ThreadStore::new(path);
        if !path.is_dir() {
            // 目录已删：把它的缓存条目一并清掉，否则同名目录重建后可能拿到旧 meta。
            crate::rpc::thread::content::meta_cache::global_meta_cache().evict_dir(store.root());
            continue;
        }
        match crate::rpc::thread::content::meta_cache::global_meta_cache().list_dir(store.root()) {
            Ok(metas) => out.extend(metas.into_iter().filter(|m| m.pin_seq.is_some())),
            Err(e) => eprintln!("[app-server] collect_pinned failed to list {dir}: {e}"),
        }
    }
    out.sort_by(|a, b| {
        b.pin_seq
            .cmp(&a.pin_seq)
            .then_with(|| b.sort_key().cmp(&a.sort_key()))
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });
    out
}
/// 把 worktree 判定渲染成 `thread/delete` 的 `needs_confirmation.worktree` 字段。
///
/// `None` 表示"不适用/无需呈现"（普通会话、或不回收）——此时响应不带该字段，
/// 普通会话的既有响应因此零变化。
pub(crate) fn worktree_json(
    reclaim: &crate::worktree_reclaim::WorktreeReclaim,
) -> Option<serde_json::Value> {
    use crate::worktree_reclaim::WorktreeReclaim;
    match reclaim {
        WorktreeReclaim::None => None,
        WorktreeReclaim::Delete { path } => Some(json!({
            "path": path.to_string_lossy(),
            "action": "remove",
            "reason": "干净且源分支已并入，删除不会丢失工作",
        })),
        WorktreeReclaim::DestructiveDelete { path, reason } => Some(json!({
            "path": path.to_string_lossy(),
            "action": "remove",
            "reason": reason,
        })),
        WorktreeReclaim::Keep { path, reason } => Some(json!({
            "path": path.to_string_lossy(),
            "action": "keep",
            "reason": reason,
        })),
    }
}
/// 客户端在握手第一帧声明的、某会话的缓存状态。
///
/// 生产调用点：`initialize` 分支读 `params.resumeHints` → `parse_resume_hints`
/// → `plan_sync`（Task 6 落地）。
#[derive(Debug, Clone)]
pub(crate) struct SyncHint {
    pub(crate) thread_id: String,
    pub(crate) content_epoch: u64,
    pub(crate) last_item_id: Option<String>,
}
/// 服务端对该 hint 的裁决。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncAction {
    /// 缓存内容必须整段作废，客户端须走全量 `thread/resume`。
    Full,
    /// 缓存内容**仍然有效**。注意这不是"客户端已是最新"——落后是正常的并存
    /// 形状，补齐由常规的 resume / readItems / 订阅流承担（spec §4.2）。
    None,
    /// 该会话已不存在，客户端须丢弃本地条目与视图。
    Drop,
}
/// 把 hints 与服务端现状裁成一份 `syncPlan`。纯函数：`server(id)` 由调用方
/// 提供该会话的 `(content_epoch, 锚点是否仍在日志中)`，`None` 表示不存在。
///
/// 判定按优先级短路（spec §4.2）：不存在 → drop；epoch 不符 → full；
/// 锚点缺失 → full；否则 none。返回的末位是服务端 epoch（`drop` 时 0），
/// 免得调用方为写 `syncPlan` 的 `epoch` 字段再查一次库。
///
/// 生产路径已改走 [`plan_sync_lazy`]（epoch 不符时不该再去读 `.jsonl`），本函数
/// 保留为「一次性算好两个值」的等价形状及其既有单测——那些测试钉的是**判定
/// 优先级**本身，与查询时机无关，仍然有价值。
#[allow(dead_code)]
pub(crate) fn plan_sync(
    hints: &[SyncHint],
    server: &dyn Fn(&str) -> Option<(u64, bool)>,
) -> Vec<(String, SyncAction, &'static str, u64)> {
    let mut out = Vec::with_capacity(hints.len());
    for h in hints {
        let (action, reason, epoch) = match server(&h.thread_id) {
            None => (SyncAction::Drop, "deleted", 0),
            Some((epoch, anchor_present)) => {
                if epoch != h.content_epoch {
                    (SyncAction::Full, "epoch_changed", epoch)
                } else if h.last_item_id.is_some() && !anchor_present {
                    (SyncAction::Full, "anchor_missing", epoch)
                } else {
                    (SyncAction::None, "match", epoch)
                }
            }
        };
        out.push((h.thread_id.clone(), action, reason, epoch));
    }
    out
}
/// 与 [`plan_sync`] 同义，但把「服务端 epoch」与「锚点是否仍在」拆成两次惰性
/// 查询，`has_anchor` **只在 epoch 一致时**才被调用。
///
/// 为什么要拆：`epoch` 不一致时客户端本来就要做全量，锚点是否还在无关紧要。
/// 而在 `initialize` 的握手路径上，`has_anchor` 意味着打开并扫描该会话的
/// `.jsonl`——一个已经确定要全量的会话完全不该付这笔 IO。`plan_sync` 做不到
/// 这点，它的 `server` 闭包必须一次性算出 `(epoch, anchor_present)`。
pub(crate) fn plan_sync_lazy(
    hints: &[SyncHint],
    server_epoch: &dyn Fn(&str) -> Option<u64>,
    has_anchor: &dyn Fn(&str, &str) -> bool,
) -> Vec<(String, SyncAction, &'static str, u64)> {
    let mut out = Vec::with_capacity(hints.len());
    for h in hints {
        let (action, reason, epoch) = match server_epoch(&h.thread_id) {
            None => (SyncAction::Drop, "deleted", 0),
            Some(epoch) if epoch != h.content_epoch => (SyncAction::Full, "epoch_changed", epoch),
            Some(epoch) => match h.last_item_id.as_deref() {
                Some(anchor) if !has_anchor(&h.thread_id, anchor) => {
                    (SyncAction::Full, "anchor_missing", epoch)
                }
                _ => (SyncAction::None, "match", epoch),
            },
        };
        out.push((h.thread_id.clone(), action, reason, epoch));
    }
    out
}

/// 解析 `initialize` 的 `resumeHints`。上限 20 条（按 `cachedAt` 降序取，缺
/// `cachedAt` 视为 0），超出截断——声明必须是"非常小的数据量"（spec §4.1）。
/// 任何畸形条目静默跳过：声明是优化，不该让握手失败。
pub(crate) fn parse_resume_hints(raw: Option<&serde_json::Value>) -> Vec<SyncHint> {
    const MAX_HINTS: usize = 20;
    let Some(items) = raw.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut hints: Vec<(i64, SyncHint)> = items
        .iter()
        .filter_map(|it| {
            let thread_id = it.get("threadId")?.as_str()?.to_string();
            let content_epoch = it.get("contentEpoch").and_then(|v| v.as_u64()).unwrap_or(0);
            let last_item_id = it
                .get("lastItemId")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let cached_at = it.get("cachedAt").and_then(|v| v.as_i64()).unwrap_or(0);
            Some((
                cached_at,
                SyncHint {
                    thread_id,
                    content_epoch,
                    last_item_id,
                },
            ))
        })
        .collect();
    // 降序：cachedAt 越大越新，优先保留。
    hints.sort_by_key(|a| std::cmp::Reverse(a.0));
    hints.truncate(MAX_HINTS);
    hints.into_iter().map(|(_, h)| h).collect()
}
/// 一条落盘记录里的最后一条 item id（`items` 的末项）。
pub(crate) fn record_last_item_id(record: &crate::thread_store::TurnLine) -> Option<String> {
    match record {
        crate::thread_store::TurnLine::Turn { items, .. } => {
            items.last().and_then(item_id).map(str::to_string)
        }
    }
}
/// 把 thread meta 渲染成 wire 上的 ThreadSummary（含 `pinned` / `has_interrupted_turn`）。
///
/// 状态由调用方给：`thread/listAll` 用主循环快照，`thread/list` 直接用实时状态表
/// 构造 `ThreadSummary::from_meta`（不再经过本函数）。
///
/// `has_pending_turn` 是调用方从 `ThreadStore::has_pending_turn` 读到的磁盘事实；
/// 只有状态为 `Idle` 时它才成为 `has_interrupted_turn: true`（运行中的
/// `.partial.json` 是正常 checkpoint，不能误报为中断）。
///
/// `thread/listAll` 把目录扫描搬出了主循环（否则一次长扫描会把
/// `turn/interrupt` 一起堵住）。扫描任务拿不到 `&mut threads`，所以主循环先
/// 把「每个 thread 此刻的状态」快照下来，任务按快照构造 JSON——除此之外两者
/// 逐字相同。
pub(crate) fn thread_summary_json_with_status(
    m: &crate::thread_store::ThreadMeta,
    status: ThreadStatus,
    has_pending_turn: bool,
) -> serde_json::Value {
    // 形状的唯一源头是 `crate::protocol::ThreadSummary`（含 `role` / `avatar`
    // 的「有才发」语义与全部常发键、以及仅在 Idle 且有 `.partial.json` 时才发的
    // `has_interrupted_turn`）。`serde_json::Value::Object` 是 BTreeMap，
    // 与旧 `json!` 的键序一致，故 ETag 与快照测试均不受影响。
    let has_interrupted_turn = matches!(status, ThreadStatus::Idle) && has_pending_turn;
    serde_json::to_value(
        crate::protocol::ThreadSummary::from_meta(m, status)
            .with_interrupted_turn(has_interrupted_turn),
    )
    .unwrap_or(serde_json::Value::Null)
}
/// wire 上的决定标签,与 `parse_client_decision` 接受的取值互逆。
///
/// `AlwaysAllowPrefix` 丢掉前缀:本标签只回答"是谁、做了什么类型的决定",
/// 不含策略细节;需要前缀的客户端可保留自己的弹窗上下文。
pub(crate) fn decision_label(decision: &Decision) -> String {
    match decision {
        Decision::AllowOnce => "allow_once",
        Decision::AlwaysAllowTool => "always_allow_tool",
        Decision::AlwaysAllowPrefix(_) => "always_allow_prefix",
        Decision::Deny => "deny",
    }
    .to_string()
}
/// 解析客户端的权限决定;任何未知/畸形取值一律按 Deny 处理(fail-safe)。
pub(crate) fn parse_client_decision(result: Option<&serde_json::Value>) -> Decision {
    let Some(result) = result else {
        return Decision::Deny;
    };
    match result.get("decision").and_then(|d| d.as_str()) {
        Some("allow_once") => Decision::AllowOnce,
        Some("always_allow_tool") => Decision::AlwaysAllowTool,
        Some("always_allow_prefix") => match result.get("prefix").and_then(|p| p.as_str()) {
            Some(p) => Decision::AlwaysAllowPrefix(p.to_string()),
            None => Decision::Deny,
        },
        _ => Decision::Deny,
    }
}
/// `u64` 累计值落到既有 `TurnUsage`（`u32`）时的饱和转换。
///
/// 单个 turn 的累加值几乎不可能超过 `u32::MAX`（4.29e9），但溢出的后果是数字
/// 突然变小，比封顶更难解释，所以封顶而不是截断。
pub fn saturate_u32(value: u64) -> u32 {
    value.min(u32::MAX as u64) as u32
}
/// 进程级冷会话反向索引：`thread_id -> 会话所属工作区目录`。
///
/// `thread/start` 建会话、`thread/listAll` 扫到会话、`thread/resume` 成功加载时
/// 登记；`thread/delete` 成功后摘除。`find_thread_dir` 先查它（O(1)），未命中才
/// 回落到遍历 `WorkspaceIndex` 的慢路径——重启后打开任意旧会话原先每次都要
/// O(workspaces) 逐个探测。
///
/// 命中时用一次 `stat` 校验条目仍有效（会话文件还在），失效条目会被顺手摘除，
/// 所以进程级状态不会因为 `TempDir` 测试或外部删除而残留错误映射。
///
/// 容量上限 [`THREAD_DIR_INDEX_CAP`]：到顶后整表 `clear()`。会话数超过五万才
/// 会触发；清零只损失热身成本（下一次定位重新扫一遍），正确性不依赖缓存。
static THREAD_DIR_INDEX: LazyLock<RwLock<HashMap<String, PathBuf>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// `THREAD_DIR_INDEX` 的条目上限；超限时整表 `clear()`。
const THREAD_DIR_INDEX_CAP: usize = 50_000;

/// 写锁下插入一条 `thread_id -> dir` 映射：超限时先整表 `clear()`。
///
/// 单条与批量写入共用这个函数，**每插一条**都检查上限，所以批量插入也不会
/// 突破 [`THREAD_DIR_INDEX_CAP`]（一批大于上限时中途 `clear()` 后继续插入，
/// 循环结束时条目数仍不超过上限）。已登记且路径相同的条目直接跳过。
fn insert_locked(index: &mut HashMap<String, PathBuf>, thread_id: &str, dir: &Path) {
    if index.get(thread_id).map(PathBuf::as_path) == Some(dir) {
        return;
    }
    if index.len() >= THREAD_DIR_INDEX_CAP {
        index.clear();
    }
    index.insert(thread_id.to_string(), dir.to_path_buf());
}

/// 写锁下摘除 `thread_id` 的条目。
///
/// 给 `expected` 时只在当前条目仍指向它时移除（`find_thread_dir` 校验失效走这里，
/// 避免误删并发刚登记的新位置）；`expected` 为 `None` 时只在键存在时移除
/// （删除路径 `unregister_thread_dir`）。
fn remove_locked(index: &mut HashMap<String, PathBuf>, thread_id: &str, expected: Option<&Path>) {
    let still_expected = match expected {
        Some(dir) => index.get(thread_id).map(PathBuf::as_path) == Some(dir),
        None => true,
    };
    if still_expected {
        index.remove(thread_id);
    }
}

/// 登记 `thread_id` 属于工作区目录 `dir`。
///
/// 只在映射缺失或路径变化时才取写锁：`thread/listAll` 会对每个已扫到的会话
/// 调用它，绝大多数调用是「已登记且路径相同」，读锁即可跳过。
pub(crate) fn register_thread_dir(thread_id: &str, dir: &Path) {
    if !crate::thread_store::valid_id(thread_id) {
        return;
    }
    {
        let index = THREAD_DIR_INDEX.read().unwrap_or_else(|p| p.into_inner());
        if index.get(thread_id).map(PathBuf::as_path) == Some(dir) {
            return;
        }
    }
    let mut index = THREAD_DIR_INDEX.write().unwrap_or_else(|p| p.into_inner());
    insert_locked(&mut index, thread_id, dir);
}

/// 批量登记 `dir` 下的一批 `thread_id`（`thread/listAll` 扫完一个工作区后调用）。
///
/// 与逐条 `register_thread_dir` 语义相同，但整批只取一次写锁；当这批 id 全部
/// 已登记且路径一致时连写锁都不取。上限按条检查（见 [`insert_locked`]），
/// 单个工作区的会话数超过 [`THREAD_DIR_INDEX_CAP`] 也不会突破上限。
pub(crate) fn register_thread_dirs<'a>(dir: &Path, thread_ids: impl IntoIterator<Item = &'a str>) {
    let ids: Vec<&str> = thread_ids
        .into_iter()
        .filter(|id| crate::thread_store::valid_id(id))
        .collect();
    if ids.is_empty() {
        return;
    }
    {
        let index = THREAD_DIR_INDEX.read().unwrap_or_else(|p| p.into_inner());
        if ids
            .iter()
            .all(|id| index.get(*id).map(PathBuf::as_path) == Some(dir))
        {
            return;
        }
    }
    let mut index = THREAD_DIR_INDEX.write().unwrap_or_else(|p| p.into_inner());
    for id in ids {
        insert_locked(&mut index, id, dir);
    }
}

/// 摘除 `thread_id` 的反向索引条目（`thread/delete` 成功后调用）。
///
/// 直接取一次写锁，在锁内只在键存在时移除（`HashMap::remove` 缺键即无操作）。
/// 不再做「读锁预检 + 无保护写锁移除」的两段式，避免预检后到写锁之间条目被
/// 并发改成新位置时误删。
pub(crate) fn unregister_thread_dir(thread_id: &str) {
    let mut index = THREAD_DIR_INDEX.write().unwrap_or_else(|p| p.into_inner());
    remove_locked(&mut index, thread_id, None);
}

/// 在全局索引的目录里定位 `thread_id` 所属目录。
///
/// 两阶段探测：
/// 1. 快路径：查 `THREAD_DIR_INDEX`，命中后用一次 `stat`（`exists_without_db`，
///    极老会话再兜底 `exists`）校验，有效即返回；失效则摘除条目继续。
/// 2. 慢路径第 1 遍：遍历 `workspaces.list()` 只做纯 `stat`（`.meta.json` /
///    `.jsonl`），零 SQLite 打开；绝大多数冷会话在这里命中。
/// 3. 慢路径第 2 遍：只有「无 meta、仅在 SQLite 里有行」的极老会话才会落到
///    这里，才走 `exists`（只读连接，目标库不存在时不创建文件）。
///
/// 命中后写入反向索引，下次 O(1)。
pub(crate) fn find_thread_dir(workspaces: &WorkspaceIndex, thread_id: &str) -> Option<PathBuf> {
    use crate::thread_store::{ThreadStore, valid_id};
    if !valid_id(thread_id) {
        return None;
    }
    let cached = THREAD_DIR_INDEX
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .get(thread_id)
        .cloned();
    if let Some(dir) = cached {
        let store = ThreadStore::new(&dir);
        if store.exists_without_db(thread_id) || store.exists(thread_id) {
            return Some(dir);
        }
        // 失效（会话被删或迁走）：只摘除仍指向这个目录的条目，避免误删并发
        // 刚登记的新位置。
        let mut index = THREAD_DIR_INDEX.write().unwrap_or_else(|p| p.into_inner());
        remove_locked(&mut index, thread_id, Some(dir.as_path()));
    }
    let candidates: Vec<PathBuf> = workspaces.list().into_iter().map(PathBuf::from).collect();
    for dir in &candidates {
        if ThreadStore::new(dir).exists_without_db(thread_id) {
            register_thread_dir(thread_id, dir);
            return Some(dir.clone());
        }
    }
    for dir in &candidates {
        if ThreadStore::new(dir).exists(thread_id) {
            register_thread_dir(thread_id, dir);
            return Some(dir.clone());
        }
    }
    None
}
/// 按 thread 定位其 store;索引找不到时回退 `cfg.workdir`。
pub(crate) fn store_for(
    workspaces: &WorkspaceIndex,
    cfg: &RuntimeConfig,
    thread_id: &str,
) -> Arc<crate::thread_store::ThreadStore> {
    let dir = find_thread_dir(workspaces, thread_id).unwrap_or_else(|| cfg.workdir.clone());
    Arc::new(crate::thread_store::ThreadStore::new(&dir))
}
/// 取 thread 的 store:内存中的 thread 用其权威实例(与 driver 共享 lock);
/// 冷 thread 按全局索引定位,索引找不到再回退 `cfg.workdir`。
pub(crate) fn store_lookup(
    threads: &HashMap<String, ThreadSession>,
    workspaces: &WorkspaceIndex,
    cfg: &RuntimeConfig,
    thread_id: &str,
) -> Arc<crate::thread_store::ThreadStore> {
    match threads.get(thread_id) {
        Some(s) => Arc::clone(&s.store),
        None => store_for(workspaces, cfg, thread_id),
    }
}
/// 解析某个 thread 的工作区 cwd(绝对路径)。
///
/// 内存中的会话最权威:直接取 `ThreadSession.cwd`(`thread/start` 已 canonicalize)。
/// 冷 thread(不在内存)回退 `store_lookup`——它按全局索引定位该 thread 的 store,
/// 或落回 `cfg.workdir`;store 的 root 恒为 `<cwd>/.yi-agent/threads`,上溯两级即得
/// 工作区(与 `thread/delete` 分支推导附件目录的写法同源)。
///
/// 找不到任何见证(索引里既没有该 thread 的目录,`cfg.workdir` 也不含它)时返回
/// `None`,由调用方按「未知 thread」拒绝。
pub(crate) fn thread_cwd(
    threads: &HashMap<String, ThreadSession>,
    workspaces: &WorkspaceIndex,
    cfg: &RuntimeConfig,
    thread_id: &str,
) -> Option<PathBuf> {
    if let Some(session) = threads.get(thread_id) {
        return Some(PathBuf::from(&session.cwd));
    }
    let store = store_lookup(threads, workspaces, cfg, thread_id);
    if store.exists(thread_id) {
        return store
            .root()
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
    }
    None
}
/// `image/read` 回传的 MIME:由 `guess_format` 猜出的格式决定。
///
/// 只认四种与 `image_prep`(`png/jpeg/gif/webp`)对齐的格式;`guess_format` 虽会
/// 认出 TIFF/BMP 等魔数,但那些解码器未启用,统一按 `application/octet-stream`
/// 报出(客户端据此可判「不是我能渲染的图」)。
pub(crate) fn image_media_type(format: image::ImageFormat) -> &'static str {
    match format {
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::Gif => "image/gif",
        image::ImageFormat::WebP => "image/webp",
        _ => "application/octet-stream",
    }
}
// 定义已下沉到 `crate::protocol`（低层存储不再反向依赖 `crate::server`）；
// 这里保留 `crate::server::item_id` 兼容路径给 `server/tests/` 与 `rpc/` 使用。
pub(crate) use crate::protocol::item_id;
/// 解析 `thread/start` 的目标目录:显式 `params.cwd` 优先,缺省用 `cfg.workdir`。
///
/// 显式 `cwd` canonicalize + 校验是目录;失败写 `-32602` 并返回 `Ok(None)`
/// (调用方 continue)。缺省时沿用 `cfg.workdir` 原样,不 canonicalize:保持旧的
/// 单目录行为,避免 macOS `/var` → `/private/var` 之类改写破坏既有路径语义。
pub(crate) async fn resolve_thread_cwd(
    params: &serde_json::Value,
    cfg: &RuntimeConfig,
    hub: &crate::broadcast::Broadcaster,
    client: &crate::broadcast::ClientId,
    id: RequestId,
) -> anyhow::Result<Option<String>> {
    match params.get("cwd").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => match std::fs::canonicalize(s) {
            Ok(p) if p.is_dir() => Ok(Some(p.to_string_lossy().to_string())),
            _ => {
                write_response(
                    hub,
                    client,
                    err_response(id, RpcError::invalid_params("cwd is not a valid directory")),
                )
                .await?;
                Ok(None)
            }
        },
        _ => Ok(Some(cfg.workdir.display().to_string())),
    }
}
/// 从 params 提取 `threadId`;缺失时写 `-32602` 并返回 `Ok(None)`。
pub(crate) async fn require_thread_id(
    hub: &crate::broadcast::Broadcaster,
    client: &crate::broadcast::ClientId,
    params: &serde_json::Value,
    id: RequestId,
) -> anyhow::Result<Option<String>> {
    match params.get("threadId").and_then(|v| v.as_str()) {
        Some(s) => Ok(Some(s.to_string())),
        None => {
            write_response(
                hub,
                client,
                err_response(id, RpcError::invalid_params("missing threadId")),
            )
            .await?;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// `plan_sync_lazy` 的核心收益：`epoch` 已经不一致时，客户端本来就要全量，
    /// 再去打开 `.jsonl` 校验锚点纯属浪费 IO。用一个计数器把「没有调用」钉死，
    /// 光断言动作是 `Full` 证明不了这一点（调用了也还是 `Full`）。
    #[test]
    fn plan_sync_lazy_skips_anchor_lookup_when_epoch_differs() {
        let hints = vec![
            SyncHint {
                thread_id: "t-stale".into(),
                content_epoch: 1,
                last_item_id: Some("anchor-not-in-log".into()),
            },
            SyncHint {
                thread_id: "t-ok".into(),
                content_epoch: 7,
                last_item_id: Some("anchor-1".into()),
            },
        ];
        let calls = AtomicUsize::new(0);
        let plan = plan_sync_lazy(
            &hints,
            &|id| match id {
                "t-stale" => Some(9),
                "t-ok" => Some(7),
                _ => None,
            },
            &|id, anchor| {
                calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(
                    id, "t-ok",
                    "anchor lookup must only happen for matching epochs"
                );
                assert_eq!(anchor, "anchor-1");
                true
            },
        );

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            plan[0],
            ("t-stale".to_string(), SyncAction::Full, "epoch_changed", 9)
        );
        assert_eq!(plan[1], ("t-ok".to_string(), SyncAction::None, "match", 7));
    }

    /// `collect_pinned` 必须复用进程级 `ThreadMetaCache`。
    ///
    /// `thread/listAll` 末尾就是「先 `scan_workspace_metas` 再 `collect_pinned`」，
    /// 二者扫的是同一批 `.meta.json`。`collect_pinned` 若自己走
    /// `ThreadStore::list()`，同一份文件在一次请求里被完整读盘 + 反序列化两遍——
    /// 会话一多，手机端每次刷新列表都白等这一遍全盘扫描。
    ///
    /// **判据不能只看 `disk_reads()` 计数**，也不能旁路读缓存来自证：那个计数器
    /// 只在缓存内部自增（绕过缓存的实现根本不碰它），而「缓存里是旧值」对绕过
    /// 缓存的实现也同样成立。故这里必须从 **`collect_pinned` 的返回值**取证：
    /// 把置顶项 `.meta.json` 的内容换掉、同时把 `(mtime, len)` 指纹原样还原，
    /// 于是「走缓存」读到旧标题、「直接读盘」读到新标题——两者在返回值上分得开。
    #[test]
    fn collect_pinned_reuses_meta_cache() {
        use crate::rpc::thread::content::meta_cache::global_meta_cache;

        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let threads = root.join(".yi-agent/threads");
        std::fs::create_dir_all(&threads).unwrap();

        let base = crate::thread_store::ThreadMeta {
            thread_id: "t-pinned".into(),
            cwd: root.to_string_lossy().into(),
            model: "m".into(),
            created_at: 1,
            updated_at: 10,
            title: Some("title-old".into()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: Some(7),
            driver_project: None,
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
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        };
        let plain = crate::thread_store::ThreadMeta {
            thread_id: "t-plain".into(),
            title: Some("plain".into()),
            pin_seq: None,
            updated_at: 20,
            ..base.clone()
        };
        for m in [&base, &plain] {
            std::fs::write(
                threads.join(format!("{}.meta.json", m.thread_id)),
                serde_json::to_vec(m).unwrap(),
            )
            .unwrap();
        }

        let store = crate::thread_store::ThreadStore::new(&root);
        // 预热：与 `thread/listAll` 的真实顺序一致（先扫目录，再收置顶）。
        let scanned = global_meta_cache()
            .list_dir(store.root())
            .expect("warm-up scan must succeed");
        assert_eq!(scanned.len(), 2, "both metas must be visible");
        let before = global_meta_cache().disk_reads();

        // 换内容、还原指纹：磁盘上是 title-new，缓存里仍是 title-old。
        let pinned_path = threads.join("t-pinned.meta.json");
        let meta_before = std::fs::metadata(&pinned_path).unwrap();
        let original_mtime = meta_before.modified().unwrap();
        let original_len = meta_before.len();
        std::fs::write(
            &pinned_path,
            serde_json::to_vec(&crate::thread_store::ThreadMeta {
                title: Some("title-new".into()),
                ..base.clone()
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            std::fs::metadata(&pinned_path).unwrap().len(),
            original_len,
            "the two titles must serialize to the same length, or the cache misses for a good reason"
        );
        {
            let f = std::fs::File::options()
                .write(true)
                .open(&pinned_path)
                .unwrap();
            f.set_times(std::fs::FileTimes::new().set_modified(original_mtime))
                .unwrap();
        }

        let workspaces = WorkspaceIndex::new(dir.path().join("index.json"));
        workspaces.add(&root).unwrap();
        let out = collect_pinned(&workspaces);
        assert_eq!(out.len(), 1, "only the pinned thread is returned: {out:?}");
        assert_eq!(out[0].thread_id, "t-pinned");
        assert_eq!(
            out[0].title.as_deref(),
            Some("title-old"),
            "collect_pinned must go through ThreadMetaCache; reading the file directly would return title-new"
        );
        assert_eq!(
            global_meta_cache().disk_reads(),
            before,
            "a warm cache must be reused: collect_pinned parsed the metas again"
        );

        // 缓存只能省读盘，不能把结果钉死在旧值上：真实写盘（指纹变了）后必须立刻
        // 看到新内容，否则取消置顶/改标题后列表会一直是旧行。
        std::fs::write(
            &pinned_path,
            serde_json::to_vec(&crate::thread_store::ThreadMeta {
                title: Some("title-brand-new-longer".into()),
                ..base.clone()
            })
            .unwrap(),
        )
        .unwrap();
        let out = collect_pinned(&workspaces);
        assert_eq!(
            out[0].title.as_deref(),
            Some("title-brand-new-longer"),
            "a real content change must invalidate the cache entry"
        );

        // 取消置顶必须立刻从结果里消失（而不是靠缓存里那份旧 pin_seq）。
        std::fs::write(
            &pinned_path,
            serde_json::to_vec(&crate::thread_store::ThreadMeta {
                pin_seq: None,
                title: Some("title-brand-new-longer".into()),
                ..base.clone()
            })
            .unwrap(),
        )
        .unwrap();
        let out = collect_pinned(&workspaces);
        assert!(
            out.is_empty(),
            "unpinning must drop it from the list: {out:?}"
        );
    }

    /// 冷会话反向索引：命中 O(1)、删除后失效，且探测不在非所属工作区新建 `threads.db`。
    ///
    /// 3 个工作区里只有 1 个持有会话。第一次 `find_thread_dir` 定位到 owner；
    /// 把它从 `workspaces.list()` 里摘掉后第二次仍能返回，证明命中的是进程级
    /// `THREAD_DIR_INDEX` 而不是重扫；删除会话并摘除索引后再查返回 `None`。
    ///
    /// 「其它工作区不得新增 `threads.db`」只断言文件没被创建，**不**证明
    /// 「全程零 SQLite 打开」：`ThreadStore::exists` 在 `threads.db` 不存在时本来
    /// 就直接返回 `None`，单遍 `exists` 的实现同样能通过这条断言。
    #[test]
    fn find_thread_dir_caches_hit_and_invalidates_after_delete() {
        let base = tempfile::TempDir::new().unwrap();
        let thread_id = "thread-reverse-index-t3";
        let mut roots = Vec::new();
        for name in ["ws-a", "ws-b", "ws-c"] {
            let root = base.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            roots.push(root.canonicalize().unwrap());
        }
        let owner = roots[1].clone();
        let store = crate::thread_store::ThreadStore::new(&owner);
        let meta = crate::thread_store::ThreadMeta {
            thread_id: thread_id.into(),
            cwd: owner.to_string_lossy().into(),
            model: "m".into(),
            created_at: 1,
            updated_at: 1,
            title: None,
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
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
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        };
        store.create(&meta).unwrap();

        let workspaces = WorkspaceIndex::new(base.path().join("workspaces.json"));
        for root in &roots {
            workspaces.add(root).unwrap();
        }

        // 首次冷定位：走慢路径命中 owner。
        assert_eq!(find_thread_dir(&workspaces, thread_id), Some(owner.clone()));

        // 探测不得在非所属工作区里新建 threads.db（只断言文件未被创建，
        // 不证明全程零 SQLite 打开）。
        for (i, root) in roots.iter().enumerate() {
            let db = root.join(".yi-agent").join("threads").join("threads.db");
            assert!(
                !db.exists(),
                "workspace {i} must not gain a threads.db: {}",
                db.display()
            );
        }

        // 反向索引命中：把 owner 从 workspaces 列表里摘掉后仍返回它——
        // 证明走的是 O(1) 内存索引，而不是重新遍历 `workspaces.list()`。
        workspaces.remove(&owner).unwrap();
        assert_eq!(
            find_thread_dir(&workspaces, thread_id),
            Some(owner.clone()),
            "second lookup must hit THREAD_DIR_INDEX instead of rescanning workspaces"
        );

        // 删除会话并摘除索引：把 owner 放回列表后再查也必须落空，
        // 且这次探测同样不得在任一工作区新建 threads.db。
        assert!(store.delete(thread_id).unwrap());
        unregister_thread_dir(thread_id);
        workspaces.add(&owner).unwrap();
        assert_eq!(find_thread_dir(&workspaces, thread_id), None);
        for (i, root) in roots.iter().enumerate() {
            let db = root.join(".yi-agent").join("threads").join("threads.db");
            assert!(
                !db.exists(),
                "workspace {i} must not gain a threads.db after delete: {}",
                db.display()
            );
        }
    }

    /// 缓存命中后会话被删（且没走 `unregister_thread_dir`，例如另一个进程删除），
    /// 快路径校验必须摘掉失效条目并回落到慢路径，返回 `None`。
    #[test]
    fn find_thread_dir_drops_stale_cache_entry_when_thread_disappears() {
        let base = tempfile::TempDir::new().unwrap();
        let thread_id = "thread-reverse-index-stale-t3";
        let owner = base.path().join("ws-owner");
        std::fs::create_dir_all(&owner).unwrap();
        let owner = owner.canonicalize().unwrap();
        let store = crate::thread_store::ThreadStore::new(&owner);
        store
            .create(&crate::thread_store::ThreadMeta {
                thread_id: thread_id.into(),
                cwd: owner.to_string_lossy().into(),
                model: "m".into(),
                created_at: 1,
                updated_at: 1,
                title: None,
                permission_mode: crate::thread_store::ThreadMode::Normal,
                pin_seq: None,
                driver_project: None,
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
                last_read_at: 0,
                last_completed_at: 0,
                last_input_at: 0,
                forked_from: None,
                sandbox_baseline: None,
            })
            .unwrap();
        let workspaces = WorkspaceIndex::new(base.path().join("workspaces.json"));
        workspaces.add(&owner).unwrap();

        assert_eq!(find_thread_dir(&workspaces, thread_id), Some(owner.clone()));

        // 绕过索引钩子直接删掉会话文件，模拟另一进程/外部删除。
        std::fs::remove_file(store.meta_path(thread_id)).unwrap();
        assert_eq!(find_thread_dir(&workspaces, thread_id), None);
        let index = THREAD_DIR_INDEX.read().unwrap_or_else(|p| p.into_inner());
        assert!(
            !index.contains_key(thread_id),
            "stale cache entry must be dropped after validation fails"
        );
    }

    /// `ThreadStore` 的纯 stat 辅助判定不得创建 `threads.db`。
    #[test]
    fn store_stat_helpers_do_not_create_threads_db() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::thread_store::ThreadStore::new(dir.path());
        let db = store.root().join("threads.db");
        assert!(!store.meta_exists("thread-stat-none"));
        assert!(!store.exists_without_db("thread-stat-none"));
        assert!(
            !db.exists(),
            "stat helpers must never create {}",
            db.display()
        );
        // 非法 id 一律 false，不碰磁盘。
        assert!(!store.meta_exists("../evil"));
        assert!(!store.exists_without_db(""));
    }
}
