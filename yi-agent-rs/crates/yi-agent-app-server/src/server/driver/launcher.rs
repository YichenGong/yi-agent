//! `ServeLauncher`：把插件的 `DriverAction`（`Launch` / `Append`）变成一次真实的
//! 会话准备与投递。两个 inherent/trait impl 合计 525 行，必须与本结构体同文件。

use crate::protocol::{Notification, ThreadStatus};
use crate::session::{ThreadSession, TurnPrompt};
use crate::session_driver::{DriverAction, DriverActionKind, SessionLauncher};
use crate::workspace_index::WorkspaceIndex;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use tokio::sync::mpsc;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_subagent::thread_root::ThreadRoot;

use crate::server::turn::failure::{fail_announced_turn, rollback_turn};

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::server::{
    BuiltAgent, LeadTarget, ProcessWatch, ProjectRuntimes, SessionAssembleContext, ThreadRoots,
    TurnEvent, apply_session, emit_item, opening_user_item, prepare_turn_core,
    resolve_max_image_dimension, start_thread_core, turn_prepare_rpc_error, update_status,
    write_notification,
};

/// 逐字流合并器：按 thread 攒 `(item_id, text)`。跨 item_id 不合并（顺序优先）。
#[derive(Default)]
pub(crate) struct DeltaCoalescer {
    /// thread → 当前正在累加的 (item_id, text)。
    pending: std::collections::HashMap<String, (String, String)>,
}
impl DeltaCoalescer {
    pub(crate) const FLUSH_BYTES: usize = 4096;

    /// 追加一段 delta，返回**此刻应当立即发出去的**若干条（跨 item 或超限时）。
    pub(crate) fn push(
        &mut self,
        thread: &str,
        item_id: &str,
        delta: &str,
    ) -> Vec<(String, String)> {
        let mut out = Vec::new();
        match self.pending.get_mut(thread) {
            Some((pid, text)) if pid == item_id => text.push_str(delta),
            _ => {
                if let Some(prev) = self.pending.remove(thread) {
                    out.push(prev);
                }
                self.pending
                    .insert(thread.to_string(), (item_id.to_string(), delta.to_string()));
            }
        }
        if self.pending.get(thread).map(|(_, t)| t.len()).unwrap_or(0) >= Self::FLUSH_BYTES
            && let Some(p) = self.pending.remove(thread)
        {
            out.push(p);
        }
        out
    }

    /// 取出并清空该 thread 的待发（屏障/tick 调用）。
    pub(crate) fn take(&mut self, thread: &str) -> Option<(String, String)> {
        self.pending.remove(thread)
    }

    /// 取出全部待发（tick 用）。
    pub(crate) fn take_all(&mut self) -> Vec<(String, (String, String))> {
        self.pending.drain().collect()
    }
}
/// `build_partial` 的入参分组：提问本身、已完成的 item、用量。
///
/// 拆成结构体是为了让 `build_partial` 的参数个数落在 clippy 的 7 个门槛内，
/// 同时把「这三组各自是什么」写在类型上，比一串同类型的 `&[...]` 好读。
pub(crate) struct PartialTurnInput<'a> {
    pub(crate) turn_id: &'a str,
    pub(crate) user_prompt: &'a str,
    pub(crate) user_attachments: &'a [crate::protocol::Attachment],
    pub(crate) user_image_refs: &'a [crate::protocol::ImageRef],
    pub(crate) user_links: &'a [crate::protocol::InlineLink],
    pub(crate) user_quotes: &'a [crate::protocol::TextQuote],
    /// 本轮开始时刻（墙钟 epoch 毫秒），写进 `.partial.json` 供重连恢复实时计时。
    pub(crate) started_at: Option<i64>,
}
/// 驱动器起会话的真实实现:复用无帧内核(`start_thread_core` +
/// `prepare_turn_core`),**不**调用会向客户端发帧的 `start_turn_core`。
///
/// 它借用主循环的局部量(`threads` / `pending_activation` / `process_watches`)
/// 直接登记会话,故驱动器无需另起一个并发访问它们的任务。
///
/// `build_agent` 是 `serve` 的工厂参数(按引用借入,不要求 `'static`,也不要求
/// launcher 自己拥有它)——与 `thread/start` 分支用同一个工厂,因此被驱动的会话与
/// 手工会话的 agent 构造完全同源。
pub(crate) struct ServeLauncher<'a, F: ?Sized> {
    pub(crate) threads: &'a mut HashMap<String, ThreadSession>,
    pub(crate) pending_activation: &'a mut HashMap<String, Option<Arc<ThreadRoot>>>,
    pub(crate) process_watches: &'a mut HashMap<String, ProcessWatch>,
    /// 子 agent 列表守望者，与 `process_watches` 同址：被驱动的会话同样在登记后
    /// 立刻建一次，否则它在右栏不会有任何状态更新。
    pub(crate) children_watches: &'a mut HashMap<String, crate::server::ChildrenWatch>,
    /// 上传登记表：被驱动的会话不起于 RPC，但 `prepare_turn_core` 的签名要求它
    /// （`{type:"uploaded_image"}` 只可能来自 RPC；`driver/next` 的动作不带上传句柄）。
    pub(crate) uploads: &'a mut crate::image_upload::UploadRegistry,
    pub(crate) runtimes: &'a ProjectRuntimes,
    pub(crate) thread_roots: &'a ThreadRoots,
    /// 机器级模型清单路径:被驱动的会话的委派链路与手工会话读同一份,而非各自
    /// 重读 `$HOME`。
    pub(crate) models_path: &'a Path,
    /// 进程级运行期设置绑定:交给 `start_thread_core` → `attach_delegation`，
    /// 使被驱动会话所在项目的内嵌 daemon 也跟随设置保存。`None` = 静态行为。
    pub(crate) live_settings:
        Option<&'a yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    pub(crate) cfg: &'a RuntimeConfig,
    pub(crate) hub: &'a Arc<crate::broadcast::Broadcaster>,
    pub(crate) turn_tx: &'a mpsc::Sender<TurnEvent>,
    pub(crate) pending: &'a crate::server::PendingApprovals,
    pub(crate) permission_timeout: Duration,
    /// 审批断连 / 超时语义，原样转交给被驱动的会话（见
    /// [`crate::server::ApprovalDisconnectPolicy`]）。
    pub(crate) approval_policy: crate::server::ApprovalDisconnectPolicy,
    pub(crate) perm_seq: &'a Arc<AtomicU64>,
    pub(crate) theme: &'a crate::theme_tool::ThemeHandle,
    pub(crate) workspaces: &'a Arc<WorkspaceIndex>,
    /// 本进程正在驱动的父会话表（旁问来源）。`None` = 宿主无旁问能力。
    pub(crate) live_side_parents: Option<&'a Arc<crate::side_conversation::LiveSideParents>>,
    /// 本进程活会话表（只读视图），给后台探测投递图片上限。`None` = 宿主无此能力。
    pub(crate) live_sessions: Option<&'a Arc<crate::live_sessions::LiveSessions>>,
    /// 桌面端中继：交给 `start_thread_core`，使被驱动/冷唤醒会话的互聊工具也能
    /// 发反向请求（spec §4.2）。`None` = 该宿主没有中继。
    pub(crate) peer_relay: Option<&'a Arc<crate::peer_messaging::PeerRelayClient>>,
    pub(crate) build_agent: &'a F,
    /// 组长信箱:普通会话经 `ask_lead` 投递的消息从这里被消费。与主循环共享
    /// 同一个实例(见 `serve` 的注入),自造一份会投进没人听的通道。
    pub(crate) lead_inbox: &'a crate::lead::LeadInbox,
    /// 组长动作信箱:冷启动的会话同样需要四个编排工具(若它是组长)与 `ask_lead`
    /// (若它是普通会话)。与主循环共享同一实例,自造一份会让工具投进没人听的通道。
    pub(crate) lead_action_inbox: &'a crate::lead::LeadActionInbox,
    /// 普通会话跨项目互聊的信箱与开关。冷启动/热唤醒时要经 `start_thread_core`
    /// 把同一份主循环实例交给新装配的会话,使 `send_to_session` 投进本主循环消费
    /// 的同一通道、且开关按当前值生效。
    pub(crate) peer_inbox: &'a crate::peer_messaging::PeerInbox,
    pub(crate) peer_gate: &'a crate::feature_gates::FeatureGate,
    /// 主会话持久模式总开关：交给 `start_thread_core`，每请求现读。
    pub(crate) persistent_gate: &'a crate::feature_gates::FeatureGate,
    /// 实时运行态账本：交给 `start_thread_core` → driver 生命周期钩子。
    /// `None` = 该 launcher 不接账本（裸测试）。生产路径传 `Some`。
    pub(crate) active_ledger: Option<&'a Arc<crate::active_session_ledger::ActiveSessionLedger>>,
    /// 该 launcher 对应项目的组长 thread id 与 cwd,由消费方在调用前解析。
    /// 用 owned 值而非从 `threads` 反查:组长可能尚未被打开,不在 `threads` 里。
    /// `None` = 该 launcher 不承载组长投递(目前只有 `driver_tick` 构造的
    /// launcher,见其构造点)。
    pub(crate) lead_target: Option<LeadTarget>,
    /// 组长开关的判定函数。交给 `start_thread_core`，使被驱动的会话与手工会话
    /// 用同一个判定；每请求现读（spec §4.5），不在装配时冻结。
    pub(crate) lead_gate: &'a crate::feature_gates::FeatureGate,
    /// 测试专用：在**真实** prepare 完成之后、**真实** send 之前插入一次实例级
    /// 回调。回调只替换本次 `prepared` 的发送端为「接收端已关闭」的真实 mpsc，
    /// 让 `send` 自己失败——不模拟 `send` 的结果，也不替换 prepare / launcher
    /// 的整条逻辑。生产构造永远为 `None`。
    #[cfg(test)]
    pub(crate) before_prompt_send: Option<fn(&mut crate::server::turn::PreparedTurn)>,
}
/// 通用动作的执行者:插件说「起一个会话」或「往已有会话追加一轮」,这里照做。
///
/// 这就是宿主与插件的分界:**动作由插件给出**(`DriverAction`),宿主不认识卡片、
/// 不认识队列;`Launch` 建会话、`Append` 复用会话,两者共用同一段「准备 + 通知 +
/// 投递」(`prepare_and_deliver`),差别只在 thread 是否已存在。
///
/// **一个 RPC 响应帧都不发**:动作不是客户端请求,没有可应答的 id。可发的只有
/// thread-keyed 通知(`turn/started`、开启项、`thread/status/updated` 的 Running)。
impl<F: ?Sized> SessionLauncher for ServeLauncher<'_, F>
where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &crate::server::SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    async fn launch(&mut self, plugin: &str, action: &DriverAction) -> anyhow::Result<String> {
        match &action.kind {
            DriverActionKind::Launch {
                workdir,
                title,
                objective,
                driver_project,
                driver_ref,
                env,
            } => {
                self
                    // 归属由插件在动作里给出（`driver_project` 项目根 / `driver_ref` 驱动
                    // 方句柄），宿主原样落进 meta。缺字段（旧插件）时为 `None`，退化成
                    // 「未分组」，与改动前一致——绝不让缺字段把整条动作判废。
                    .launch_inner(LaunchRequest {
                        plugin,
                        workdir,
                        title,
                        objective,
                        driver_project: driver_project.as_deref(),
                        driver_ref: driver_ref.as_deref(),
                        env: env.clone(),
                    })
                    .await
                    .inspect_err(|error| {
                        // 插件只把失败记成 `{ok:false, error}`,自己不留日志;不在这里说清
                        // 原因,「这个会话为什么没起来」就没有任何线索。
                        eprintln!("[app-server] could not launch a session in {workdir}: {error}");
                    })
            }
            DriverActionKind::Append {
                thread_id,
                objective,
            } => {
                // 会话必须已经在 `threads` 里:append 的语义就是「续跑一个**本进程
                // 看得见**的会话」,冷会话无从续起(唤醒它要读盘恢复历史,那是另一
                // 个动作)。故先探一次,把「未知 thread」在**投递之前**判掉——否则
                // `prepare_turn_core` 会回一个「turn 校验失败」,掩盖真正的病因。
                if !self.threads.contains_key(thread_id) {
                    return Err(anyhow::anyhow!("unknown thread: {thread_id}"));
                }
                let thread_id = thread_id.clone();
                self.prepare_and_deliver(&thread_id, objective)
                    .await
                    .inspect_err(|error| {
                        eprintln!("[app-server] could not append a turn to {thread_id}: {error}");
                    })
            }
            DriverActionKind::ResumeAppend {
                thread_id,
                workdir,
                objective,
                env,
            } => {
                // 合并授权必须回到**原会话**。内核负责热追加与冷装配(见
                // `server/driver_resume.rs`)；本臂只做透传。
                //
                // 这里**绝不**退化成分派 `Launch`：那会用新会话顶替原会话，静默
                // 切断上下文，正是本次要修的行为。所有失败都带分类
                // (`busy` / `thread_not_found` / `workdir_missing` /
                // `restore_failed` / `delivery_failed`)，让插件能把卡转 NeedsYou
                // 而不是盲目重派。
                let thread_id = thread_id.clone();
                self.resume_append_inner(&thread_id, workdir, objective, env.clone())
                    .await
                    .inspect_err(|error| {
                        eprintln!(
                            "[app-server] could not resume thread {thread_id} for a merge turn: \
                         {error}"
                        );
                    })
            }
        }
    }
}
impl<F: ?Sized> ServeLauncher<'_, F>
where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &crate::server::SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    /// 起一个会话并投递它的首轮。
    ///
    /// 会话与 RPC 起的 thread 完全同型:同一内核、同一 driver、同一侧栏视角。唯一的
    /// 不同是 mode(驱动会话跑 Yolo)与「不发任何 RPC 帧」。
    ///
    /// `driver_project` / `driver_ref` 是落进 meta 的两个通用归属值,由插件在
    /// `driver/next` 的 `launch` 动作里给出(spec §5.5:唯一同时知道项目根与驱动
    /// 方句柄的是插件)。宿主只做透传:`driver_project` 让 `thread/listAll` 把会话折
    /// 进项目组,`driver_ref` 让桌面侧栏把它归入「驱动会话」小节。旧插件不发时为
    /// `None`,退化成未分组(与改动前逐字一致)。
    async fn launch_inner(&mut self, request: LaunchRequest<'_>) -> anyhow::Result<String> {
        let LaunchRequest {
            plugin,
            workdir,
            title,
            objective,
            driver_project,
            driver_ref,
            env,
        } = request;
        // 驱动方句柄只用于追溯（哪条通道请求了这次启动）；插件平台已删，动作
        // 由测试或未来的内建驱动直接构造，宿主不解释它的含义。
        tracing::debug!(driver = %plugin, workdir, "launching a driven session");
        let thread_id = format!("thread-{}", uuid::Uuid::new_v4());

        // 被驱动的会话不是组长：组长只按项目懒创建，驱动会话永远带
        // `driver_project`，两者互斥。本处无模型/根集覆盖，取默认上下文。
        let built = (self.build_agent)(
            None,
            Path::new(workdir),
            crate::thread_store::ThreadMode::Yolo,
            &SessionAssembleContext::default()
                .with_is_lead(false)
                .with_defer_tool_setup(self.live_settings.is_some()),
        )?;
        // 生效串取自实际建出的 agent,与 `thread/start`/`thread/resume` 同口径,避免
        // 工厂快照与另读磁盘不一致而上报一个未真正采用的模型。
        let model = built.agent.config().model.clone();

        let hub = Arc::clone(self.hub);
        let client = crate::broadcast::ClientId::local();
        let delegation_error = start_thread_core(
            self.threads,
            self.pending_activation,
            self.process_watches,
            self.children_watches,
            self.runtimes,
            self.thread_roots,
            self.models_path,
            self.cfg,
            workdir,
            crate::thread_store::ThreadMode::Yolo,
            thread_id.clone(),
            // 看板会话起在卡片 worktree 里，那不是用户登记的「主根」，没有关联根
            // 可言；空集 = 单根会话（与改动前逐字一致，spec §7「看板项目列表行为
            // 不变」）。
            Vec::new(),
            built,
            &hub,
            &client,
            self.turn_tx,
            self.pending,
            self.permission_timeout,
            self.approval_policy,
            self.perm_seq,
            self.theme,
            self.workspaces,
            // 驱动会话不带 model_ref;生效串取自上面实际建出的 agent,与
            // `thread/start`/`thread/resume` 同口径。
            model,
            None,
            // 驱动会话没有 effort 覆盖。
            None,
            // 通用化的两个 meta 字段:项目根,以及「驱动方给的不透明句柄」。
            driver_project,
            driver_ref,
            self.lead_inbox,
            self.lead_action_inbox,
            Some(self.lead_gate),
            env,
            // 进程级运行期设置绑定:被驱动会话所在项目的内嵌 daemon 也跟随保存。
            self.live_settings,
            self.live_side_parents,
            self.live_sessions,
            self.peer_relay,
            self.peer_inbox,
            self.peer_gate,
            self.persistent_gate,
            self.active_ledger.cloned(),
        )
        .await?;

        // A degraded attach does not stop a driven session: the objective still has
        // to be carried out, just without delegation. Say so on the wire, the same
        // way `thread/start` does, so the client's sidebar is not left guessing.
        if let Some(reason) = delegation_error
            && let Err(error) =
                crate::server::notify_delegation_unavailable(&hub, &thread_id, reason).await
        {
            tracing::warn!(thread_id = %thread_id, %error, "could not announce degraded delegation");
        }

        // 侧栏显示的名片:插件给的 `看板 · <spec stem>`。不设的话,这个会话在
        // 首轮落盘前标题为空、用户只看到一串 thread id——「可见会话」就不成立了。
        // 失败只记日志:标题是展示层信息,不该让一个会话起不来。
        if !title.is_empty()
            && let Some(session) = self.threads.get(&thread_id)
            && let Err(error) = session.store.rename(&thread_id, title)
        {
            eprintln!("[app-server] could not title driven thread {thread_id}: {error}");
        }

        self.prepare_and_deliver(&thread_id, objective).await
    }

    /// 准备并投递一轮,**不发任何 RPC 响应帧**。
    ///
    /// 首轮(新建会话)与追问轮(已有会话)共用:两者只差 thread 是否已存在——
    /// 调用方负责保证它存在(首轮刚由 `start_thread_core` 登记,追问轮由调用方先探)。
    pub(crate) async fn prepare_and_deliver(
        &mut self,
        thread_id: &str,
        objective: &str,
    ) -> anyhow::Result<String> {
        self.prepare_and_deliver_with_recovery(thread_id, objective, None)
            .await
    }

    /// 与 [`Self::prepare_and_deliver`] 同一条投递路径，但允许携带恢复上下文
    /// （启动自动续跑用）。`recovery` 会原样进入 `TurnPrompt.recovery`，让 driver
    /// 在 record_running 时延续 `root_turn_id` / `recovery_attempts`。
    pub(crate) async fn prepare_and_deliver_with_recovery(
        &mut self,
        thread_id: &str,
        objective: &str,
        recovery: Option<crate::session::RecoveryContext>,
    ) -> anyhow::Result<String> {
        let hub = Arc::clone(self.hub);
        let params = json!({
            "threadId": thread_id,
            "input": [{ "type": "text", "text": objective }],
        });
        #[allow(unused_mut)]
        let mut prepared = match prepare_turn_core(
            self.threads,
            self.pending_activation,
            self.uploads,
            &params,
            resolve_max_image_dimension(self.live_settings, self.cfg),
        )
        .await
        {
            Ok(prepared) => prepared,
            Err(error) => {
                // **绝不在这里碰 `active_turn_id`**(曾有一版在此清占位,是错的)。
                //
                // `prepare_turn_core` 只在**最后一步**(复制附件成功之后)才写占位
                // (`server.rs` 的「占位(复制成功之后)」),而它所有失败返回
                // (`UnknownThread` / `TurnInProgress` / `InvalidAttachment` /
                // `InvalidImage` …)都在那之前,之后没有任何可能失败的步骤。所以
                // 走到这里意味着**本次调用从未设定过占位**:该 thread 上的
                // `active_turn_id` 只可能属于**另一个正在跑的 turn**——追问轮撞上
                // 忙会话的 TOCTOU(spec §10)。
                //
                // 清零它就是把那个活 turn 变成无主:`turn/cancel` 静默失效、
                // `interrupt_and_wait_for_persist` 立即返回(`thread/delete` 于是可能
                // 拆掉一个还在跑的会话)、`is_idle` 谎报空闲(下一拍驱动会收到假的
                // 「这轮已结束」)。spec §10 对本行的处置只有一条:干净地回报
                // `ok:false`,对既有会话零副作用。
                //
                // 把具体原因带上:调用方只把它写进 `{ok:false, error}`,
                // 「准备失败」四个字不足以定位(是 thread 不在?还是 turn 撞车?)。
                return Err(anyhow::anyhow!(
                    "could not prepare a turn for {thread_id}: {}",
                    turn_prepare_rpc_error(error).message
                ));
            }
        };
        // 照 spec §4.4 的可见性要求:两个动作(首轮与追问轮)都发 `turn/started`,
        // 且与 `turn/start` 的 RPC 路径同序——它是该轮的第一帧。这是 thread-keyed
        // 的**内容通知**,不是 RPC 响应帧(不引入任何 `write_response`):桌面
        // `desktop/src/lib/session.ts` 用它断开 reasoning run 并置 `turnActive`,
        // 少了它,被驱动会话在侧栏里「运行中」的标志就只剩余额更弱的
        // `thread/status/updated`。
        // 从这里开始,**本次调用拥有** `prepared.turn_id` 的占位。任何后续失败都
        // 只回滚这一个占位(见 `rollback_turn`),绝不碰别的 turn。
        let announced = write_notification(
            &hub,
            &Notification::TurnStarted {
                thread_id: prepared.thread_id.clone(),
                turn_id: prepared.turn_id.clone(),
                started_at: Some(prepared.started_at),
            },
        )
        .await;
        if let Err(error) = announced {
            // `turn/started` 都没发出去,界面上没有「运行中」需要收尾,但占位必须
            // 撤回,否则该会话会永远显示忙、后续每一拍驱动都拿到假 idle。
            rollback_turn(
                self.threads,
                self.hub,
                &prepared.thread_id,
                &prepared.turn_id,
            )
            .await;
            return Err(error);
        }
        // 状态走 `thread/status/updated`(通知),不是向某个 client 的响应,故可发:
        // 侧栏据此看到该会话正在跑。用 prepared 的句柄,保证与 `active_turn_id`
        // 的占位来自同一个 session。
        let _ = update_status(
            &hub,
            &prepared.status_handle,
            &prepared.thread_id,
            ThreadStatus::Running,
        )
        .await;
        // 照 $18 发本轮的开启项(用户提问=插件给的 objective),再投递 prompt。
        // 这不是「向客户端发 RPC 帧」——它是 thread-keyed 的 content 通知,与
        // RPC 客户端收到的同一条流;少了它,会话点开后 objective 会像修复前
        // 那样被迟到追到最底部(见 `opening_user_item`)。
        let opened = emit_item(
            &hub,
            &prepared.thread_id,
            opening_user_item(
                &prepared.turn_id,
                &prepared.display_text,
                prepared.attachments.clone(),
                prepared.image_refs.clone(),
                prepared.links.clone(),
                prepared.quotes.clone(),
            ),
        )
        .await;
        if let Err(error) = opened {
            // 已经宣告了这一轮,必须补一条结束通知,否则界面会永久停在「运行中」。
            fail_announced_turn(
                self.threads,
                self.hub,
                &prepared.thread_id,
                &prepared.turn_id,
                &error.to_string(),
            )
            .await;
            return Err(error);
        }
        #[cfg(test)]
        if let Some(hook) = self.before_prompt_send {
            hook(&mut prepared);
        }
        if let Err(error) = prepared
            .prompt_tx
            .send(TurnPrompt {
                // 失败收口要用身份，`turn_id` 随即被 move 进 prompt，故先 clone。
                turn_id: prepared.turn_id.clone(),
                prompt: prepared.prompt,
                activate: prepared.activate,
                attachments: prepared.attachments,
                image_blocks: prepared.image_blocks,
                image_refs: prepared.image_refs,
                display_text: prepared.display_text,
                links: prepared.links,
                quotes: prepared.quotes,
                started_at: Some(prepared.started_at),
                started_instant: Some(prepared.started_instant),

                recovery,
            })
            .await
        {
            let _ = error;
            let message = format!(
                "thread driver for {} is gone before its prompt",
                prepared.thread_id
            );
            // 已经宣告过这一轮,必须补结束通知并撤回占位(只撤回本次那一个)。
            fail_announced_turn(
                self.threads,
                self.hub,
                &prepared.thread_id,
                &prepared.turn_id,
                &message,
            )
            .await;
            return Err(anyhow::anyhow!(message));
        }
        // send 成功就是成功:此后绝不允许把这一次再回报成「未接收」。
        Ok(prepared.thread_id)
    }

    /// 把一条投递给组长的消息转成组长 thread 的一次 turn。
    ///
    /// 与 `produce_into_thread` 的三点差异,每一点都是刻意的:
    /// - 复用**已存在的**组长 thread id(不新铸 uuid),因此重复投递落在同一个会话;
    /// - `mode` 用 Normal,而非被动会话所用的 Yolo 强制值(组长会话不是被驱动的会话);
    /// - 注入组长角色提示词(`ctx.is_lead`),且不设 `driver_project` /
    ///   `driver_ref`——组长不是被驱动的会话。
    ///
    /// **不发任何 RPC 帧**:投递不是客户端请求,没有可应答的 id。唯一可发的是
    /// `thread/status/updated` 这类不带 id 的通知,这里也不发——投递方(某个普通
    /// 会话的 `ask_lead`)不需要它,而多发一帧会让「谁触发这轮」变得含糊。
    pub(crate) async fn deliver_to_lead(
        &mut self,
        envelope: &crate::lead::LeadEnvelope,
    ) -> anyhow::Result<String> {
        // 先取出目标(克隆),此后整段函数都不再借用 `self.lead_target`:
        // `start_thread_core` 要 `&mut self.threads`,未结束的 `&self.…` 借用
        // 会让它借不到。
        let target = self
            .lead_target
            .clone()
            .ok_or_else(|| anyhow::anyhow!("this launcher has no lead target"))?;
        // 目标是组长会话——与开关无关。开关只决定冷启动时是否注入角色提示词
        // (见 `deliver_prompt_to_thread` 内的 `inject_lead_prompt`)。把它和开关
        // 混为一谈会让「开关关着时投递退化成普通会话语义」。
        self.deliver_prompt_to_thread(
            self.build_agent,
            Path::new(&target.cwd),
            &target.thread_id,
            true,
            format!(
                "[来自会话 {}] {}",
                envelope.from_thread_id, envelope.message
            ),
        )
        .await
    }

    /// 把一条 prompt 投递到**已存在的** thread:在跑则走热路径,不在跑则冷启动。
    ///
    /// 组长投递(`deliver_to_lead`)与组长编排普通会话(`lead_send_message`)是同
    /// 一件事,差别只在 `is_lead_target`:它决定冷启动时是否注入组长角色提示词。
    /// 收敛到一处,是为了让「满队列要明确报错」「冷启动保留历史」这两条关键语义
    /// 只有一份实现。
    ///
    /// 热路径用 `try_send`:本函数跑在主循环的 `select!` 分支里,`await` 一个满队列
    /// 会把**整个宿主**钉住。队列满即返回明确错误(而不是静默丢弃)——调用方拿它
    /// 回给模型,模型才能知道没送达。
    ///
    /// 冷路径镜像 `thread/resume` 的三件事:载入 → `apply_session` 恢复历史与用量
    /// → 起 driver。`is_lead_target && lead_enabled` 才注入组长提示词(与
    /// `resume.rs` / `assembly.rs` 同口径)。
    pub(crate) async fn deliver_prompt_to_thread(
        &mut self,
        build_agent: &(
             impl Fn(
            Option<yi_agent_core::Session>,
            &Path,
            crate::thread_store::ThreadMode,
            &crate::server::SessionAssembleContext,
        ) -> anyhow::Result<BuiltAgent>
             + ?Sized
         ),
        cwd: &Path,
        thread_id: &str,
        is_lead_target: bool,
        text: String,
    ) -> anyhow::Result<String> {
        // 组长提示词只在开关开着且目标确实是组长时注入。
        let inject_lead_prompt =
            is_lead_target && crate::feature_gates::is_enabled(Some(self.lead_gate));
        // 冷启动需要的历史与关联根。热路径用不到,故先不读盘。
        if self.threads.contains_key(thread_id) {
            if is_lead_target {
                // `ask_lead` / 驱动投递给**组长**:维持既有排队与「无帧」契约。
                return self.enqueue_prompt_untracked(thread_id, text);
            }

            // 普通会话热运行中：像用户插话一样并入当前轮，立刻广播
            // `turn/interjectionQueued`（spec §3.2），背压由在途计数把关（§3.4）。
            let active_turn_id = self
                .threads
                .get(thread_id)
                .and_then(|s| s.active_turn_id.clone());
            if let Some(turn_id) = active_turn_id {
                return self.interject_hot_running(thread_id, turn_id, text).await;
            }

            // 普通会话热空闲：统一走 `prepare_turn_core` + 宣告开场三件套，与冷启动
            // 对齐。旧实现无帧地 `prompt_tx.try_send`，桌面端要等落盘才看到这轮已被
            // 开启（spec §3.1 要根治的既有缺口）。
            return self.dispatch_prepared_turn(thread_id, text, true).await;
        }

        // 冷启动:该会话的 driver 不在本进程(进程重启,或它因 `prompt_rx` 关闭而
        // 收尾)。`build_agent` 此刻建出的是**空会话**,而磁盘上的历史记着此前每
        // 一轮。不填回去,同一条 thread 就会有两种语义:warm 路径有记忆、cold 路径
        // 失忆。故这里镜像 `thread/resume` 的恢复三件事:载入 → `replace_messages`
        // → 恢复上次用量(使 auto-compact 在恢复后的首轮即生效)。
        //
        // 关联根是**会话属性**(建会话时快照),这里取该会话自己 meta 里的那份,
        // 而**不**现读索引——与 `thread/resume` 同源。
        let ctx = SessionAssembleContext::default()
            .with_is_lead(inject_lead_prompt)
            .with_defer_tool_setup(self.live_settings.is_some());
        let mut built = (build_agent)(None, cwd, crate::thread_store::ThreadMode::Normal, &ctx)?;
        let model = built.agent.config().model.clone();
        let store = crate::thread_store::ThreadStore::new(cwd);
        let extra_roots: Vec<PathBuf> = match store.load(thread_id) {
            Ok(Some(loaded)) => {
                let roots: Vec<PathBuf> = loaded
                    .meta
                    .extra_roots
                    .iter()
                    .map(PathBuf::from)
                    .filter(|p| p.is_dir())
                    .collect();
                let mut restored = yi_agent_core::Session::new();
                if let Some(usage) = &loaded.usage {
                    restored.set_last_input_tokens(Some(
                        usage.prompt_total_tokens.unwrap_or(usage.input_tokens),
                    ));
                    restored.set_last_output_tokens(Some(usage.output_tokens));
                }
                restored.replace_messages(loaded.messages);
                // `apply_session` 就地替换内容、保住 session 的 `Arc`,与
                // `thread/resume` 的重建路径走同一个助手。
                apply_session(&mut built.agent, Some(restored));
                roots
            }
            Ok(None) => Vec::new(),
            // 按 `thread/resume` 的口径:读不出来就明确失败,绝不静默地起一个
            // 失忆的会话。
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "could not load history for {thread_id}: {e}"
                ));
            }
        };

        let cwd_str = cwd.display().to_string();
        let hub = Arc::clone(self.hub);
        let client = crate::broadcast::ClientId::local();
        let delegation_error = start_thread_core(
            self.threads,
            self.pending_activation,
            self.process_watches,
            self.children_watches,
            self.runtimes,
            self.thread_roots,
            self.models_path,
            self.cfg,
            &cwd_str,
            crate::thread_store::ThreadMode::Normal,
            thread_id.to_string(),
            extra_roots,
            built,
            &hub,
            &client,
            self.turn_tx,
            self.pending,
            self.permission_timeout,
            self.approval_policy,
            self.perm_seq,
            self.theme,
            self.workspaces,
            model,
            None,
            // 已有会话的 meta 已存在，这里不覆盖 effort。
            None,
            None,
            None,
            self.lead_inbox,
            self.lead_action_inbox,
            Some(self.lead_gate),
            // 旁路投递不携带驱动方句柄。
            Vec::new(),
            self.live_settings,
            self.live_side_parents,
            self.live_sessions,
            self.peer_relay,
            self.peer_inbox,
            self.peer_gate,
            self.persistent_gate,
            self.active_ledger.cloned(),
        )
        .await?;

        // 与被驱动会话同一条契约:装配降级不阻止投递,但必须在线上说出来。
        if let Some(reason) = delegation_error
            && let Err(error) =
                crate::server::notify_delegation_unavailable(&hub, thread_id, reason).await
        {
            tracing::warn!(%thread_id, %error, "could not announce degraded delegation");
        }

        // 无帧地占好首个 turn,再自行投递 prompt——与 `launch_inner` 同一顺序。
        // 非组长的普通会话冷唤醒(例如 `lead_send_message`)需要把 `turn/started`、
        // `Running` 状态与首条用户气泡发到线上, 让桌面侧栏和打开的会话视图立刻看到
        // 正在运行的 `[来自项目组长]` 消息。组长冷投递(`is_lead_target == true`)
        // 维持「无帧」契约(由 `session_driver_tests` 钉住)。
        self.dispatch_prepared_turn(thread_id, text, !is_lead_target)
            .await
    }

    /// 组长目标 / `ask_lead` 驱动的热排队：`try_send` 进 `prompt_tx`，**不发任何帧**。
    ///
    /// 这与普通会话的热路径刻意不同：组长投递的既有契约是「排队、由组长自己开轮」，
    /// 且 `session_driver_tests` 用「冷投递不发 `turn/started`」把这条钉住了。把它的
    /// 行为保持逐字不变，是避免一次路由重构顺带改掉组长语义的关键。
    fn enqueue_prompt_untracked(
        &mut self,
        thread_id: &str,
        text: String,
    ) -> anyhow::Result<String> {
        let session = self
            .threads
            .get(thread_id)
            .expect("caller checked the thread is resident");
        let turn_id = format!("turn-{}", uuid::Uuid::new_v4());
        // 与 `thread/resume` 同款:激活只在本 thread 首次起 driver 时做。
        let activate = self.pending_activation.get(thread_id).cloned().flatten();
        // 这条热路径绕过 `prepare_turn_core`，计时锚点在这里现取（spec §3.2.3）。
        let started_at = crate::thread_store::now_millis();
        let started_instant = std::time::Instant::now();
        match session.prompt_tx.try_send(TurnPrompt {
            turn_id,
            prompt: text.clone(),
            activate,
            attachments: Vec::new(),
            image_blocks: Vec::new(),
            image_refs: Vec::new(),
            display_text: text,
            links: Vec::new(),
            quotes: Vec::new(),
            started_at: Some(started_at),
            started_instant: Some(started_instant),

            recovery: None,
        }) {
            Ok(()) => {
                // 热路径绕过 `prepare_turn_core`；按方案 B 补记排序键。
                if let Err(e) = session.store.mark_input(thread_id) {
                    eprintln!("[app-server] failed to record last_input_at for {thread_id}: {e}");
                }
                Ok(thread_id.to_string())
            }
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => Err(anyhow::anyhow!(
                "目标会话消息队列已满，投递失败，请稍后重试。"
            )),
            // 组长投递沿用既有错误串(既有测试钉住了它)。
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                Err(anyhow::anyhow!("lead driver is gone"))
            }
        }
    }

    /// 普通会话**热运行中**：把消息作为 mid-turn 插话并入 `turn_id` 这一轮。
    ///
    /// 四步，缺一不可（spec §3.1 / §3.4）：
    /// 1. 先在 `in_flight_interjections` 上 CAS 预占一个槽位——`try_send` 本身感知
    ///    不到 core 的 `Inbox` 已满，只有这个计数器能同步拒绝；
    /// 2. `interject_tx.try_send`；失败（`Full` / `Closed`）立刻归还槽位并报错；
    /// 3. 广播 `turn/interjectionQueued`，让桌面端立刻渲染本地乐观气泡；
    /// 4. `mark_input` 记排序键。
    ///
    /// driver 侧（Task 4）在插话被吸收 / 退回 / 本轮收尾时任一路径上归还 `-1`。
    async fn interject_hot_running(
        &mut self,
        thread_id: &str,
        turn_id: String,
        text: String,
    ) -> anyhow::Result<String> {
        let (interject_tx, counter, store) = {
            let session = self
                .threads
                .get(thread_id)
                .expect("caller checked the thread is resident");
            (
                session.interject_tx.clone(),
                Arc::clone(&session.in_flight_interjections),
                Arc::clone(&session.store),
            )
        };
        if !crate::session::try_reserve_in_flight(
            &counter,
            crate::session::INTERJECTION_IN_FLIGHT_CAP,
        ) {
            return Err(anyhow::anyhow!(
                "目标会话消息队列已满，投递失败，请稍后重试。"
            ));
        }
        let interjection_id = format!("interject-{turn_id}-{}", uuid::Uuid::new_v4());
        let request = crate::session::InterjectionRequest {
            turn_id: turn_id.clone(),
            interjection_id: interjection_id.clone(),
            text: text.clone(),
            display_text: text.clone(),
            links: Vec::new(),
            // 组长投递：未能并入当前轮时由 driver 降级为新开一轮，绝不退回输入框。
            fallback_to_new_turn: true,
            // 投递前已 +1，driver 在任一终结路径上必须 -1。
            counted: true,
        };
        match interject_tx.try_send(request) {
            Ok(()) => {
                let _ = write_notification(
                    self.hub,
                    &Notification::InterjectionQueued {
                        thread_id: thread_id.to_string(),
                        turn_id,
                        interjection_id,
                        text,
                    },
                )
                .await;
                if let Err(e) = store.mark_input(thread_id) {
                    eprintln!("[app-server] failed to record last_input_at for {thread_id}: {e}");
                }
                Ok(thread_id.to_string())
            }
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                crate::session::release_in_flight(&counter);
                Err(anyhow::anyhow!(
                    "目标会话消息队列已满，投递失败，请稍后重试。"
                ))
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                crate::session::release_in_flight(&counter);
                Err(anyhow::anyhow!("目标会话的驱动器已退出，投递失败。"))
            }
        }
    }

    /// 起一轮的「准备 + 宣告 + 投递」公共段：热空闲与冷启动共用，因此两者不会漂移。
    ///
    /// 顺序与 `start_turn_core` 一致：`prepare_turn_core` 占位 → `turn/started`
    /// → `Running` → 开启项（`item/started` + `item/completed`）→ `try_send`。
    /// `announce == false`（组长冷投递）时跳过所有帧，只占位投递，维持既有契约。
    ///
    /// 失败收口按**是否已宣告**分流：`turn/started` 之前失败只 `rollback_turn`；
    /// 之后失败走 `fail_announced_turn`（补 `turn/completed(failed)` 再回滚），
    /// 否则界面会永远停在「运行中」。
    async fn dispatch_prepared_turn(
        &mut self,
        thread_id: &str,
        text: String,
        announce: bool,
    ) -> anyhow::Result<String> {
        #[allow(unused_mut)]
        let mut prepared = prepare_turn_core(
            self.threads,
            self.pending_activation,
            self.uploads,
            &json!({
                "threadId": thread_id,
                "input": [{ "type": "text", "text": text }],
            }),
            resolve_max_image_dimension(self.live_settings, self.cfg),
        )
        .await
        .map_err(|error| {
            anyhow::anyhow!(
                "could not prepare a turn for {thread_id}: {}",
                turn_prepare_rpc_error(error).message
            )
        })?;

        if announce {
            if let Err(error) = write_notification(
                self.hub,
                &Notification::TurnStarted {
                    thread_id: prepared.thread_id.clone(),
                    turn_id: prepared.turn_id.clone(),
                    started_at: Some(prepared.started_at),
                },
            )
            .await
            {
                rollback_turn(
                    self.threads,
                    self.hub,
                    &prepared.thread_id,
                    &prepared.turn_id,
                )
                .await;
                return Err(error);
            }
            let _ = update_status(
                self.hub,
                &prepared.status_handle,
                &prepared.thread_id,
                ThreadStatus::Running,
            )
            .await;
            if let Err(error) = emit_item(
                self.hub,
                &prepared.thread_id,
                opening_user_item(
                    &prepared.turn_id,
                    &prepared.display_text,
                    prepared.attachments.clone(),
                    prepared.image_refs.clone(),
                    prepared.links.clone(),
                    prepared.quotes.clone(),
                ),
            )
            .await
            {
                fail_announced_turn(
                    self.threads,
                    self.hub,
                    &prepared.thread_id,
                    &prepared.turn_id,
                    &error.to_string(),
                )
                .await;
                return Err(error);
            }
        }

        #[cfg(test)]
        if let Some(hook) = self.before_prompt_send {
            hook(&mut prepared);
        }
        // 投递一律 `try_send`:本函数跑在主循环的 `select!` 分支里,全局约束要求绝不
        // 对 `prompt_tx` 做 `send().await`。失败文案保留组长冷启动的既有契约
        // (`lead driver is gone before its first prompt`,既有测试钉住了它)。
        let prompt = TurnPrompt {
            turn_id: prepared.turn_id.clone(),
            prompt: prepared.prompt,
            activate: prepared.activate,
            attachments: prepared.attachments,
            image_blocks: prepared.image_blocks,
            image_refs: prepared.image_refs,
            display_text: prepared.display_text,
            links: prepared.links,
            quotes: prepared.quotes,
            started_at: Some(prepared.started_at),
            started_instant: Some(prepared.started_instant),

            recovery: None,
        };
        let send_result: Result<(), String> =
            prepared
                .prompt_tx
                .try_send(prompt)
                .map_err(|error| match error {
                    tokio::sync::mpsc::error::TrySendError::Full(_) => {
                        "目标会话消息队列已满，投递失败，请稍后重试。".to_string()
                    }
                    tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                        if announce {
                            "目标会话的驱动器已退出，投递失败。".to_string()
                        } else {
                            "lead driver is gone before its first prompt".to_string()
                        }
                    }
                });
        if let Err(message) = send_result {
            if announce {
                fail_announced_turn(
                    self.threads,
                    self.hub,
                    &prepared.thread_id,
                    &prepared.turn_id,
                    &message,
                )
                .await;
            } else {
                rollback_turn(
                    self.threads,
                    self.hub,
                    &prepared.thread_id,
                    &prepared.turn_id,
                )
                .await;
            }
            return Err(anyhow::anyhow!(message));
        }
        // `prepare_turn_core` 已经把排序键记好了;这里对热空闲再补一次是无害的饱和
        // 写,但对冷启动不是(它走同一段)。为与旧冷路径逐字一致,保留这次补写。
        if let Some(session) = self.threads.get(thread_id)
            && let Err(e) = session.store.mark_input(thread_id)
        {
            eprintln!("[app-server] failed to record last_input_at for {thread_id}: {e}");
        }
        Ok(thread_id.to_string())
    }
}

/// 收成结构体而不是七个位置参数：认位置会错（`driver_project` 与 `driver_ref` 都是
/// `Option<&str>`，写反了编译器一声不响），而这两者的含义完全不同——一个决定会话
/// 折进哪个项目组，一个决定它归入哪条驱动小节。命名参数把这件事交给编译器。
struct LaunchRequest<'a> {
    plugin: &'a str,
    workdir: &'a str,
    title: &'a str,
    objective: &'a str,
    /// 落进 meta 的项目根；让 `thread/listAll` 把会话折进项目组。
    driver_project: Option<&'a str>,
    /// 落进 meta 的驱动方句柄；让桌面侧栏归入「驱动会话」。
    driver_ref: Option<&'a str>,
    /// 插件要注入本会话 shell 的环境变量。宿主不解释任何一个键：它们的含义
    /// 属于插件（「这张卡是哪张」不是宿主的通用事实）。
    env: Vec<(String, String)>,
}
