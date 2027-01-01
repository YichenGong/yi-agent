//! 组长编排动作在**主循环**里的执行端。
//!
//! 工具只把请求投放进 [`crate::lead::LeadActionInbox`];真正改 `threads`、改磁盘的
//! 是这里。它必须跑在主循环的 `select!` 分支内(而不是 `tokio::spawn`):`threads`
//! 是本函数所在的 `serve()` 独占的 `&mut HashMap`,投到 `'static` 任务就要把它改成
//! 共享可变状态,那会拆掉「一个主循环串行拥有 threads」这条前提——与通用会话驱动
//! 器同一约束。
//!
//! 本模块只借用主循环的局部量,不持有 `AppState`(那是按 RPC 请求现造的,这里没有)。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

/// 关闭一个会话时等待它把在途轮次落盘的上限。超时即记 warn 并继续释放运行态。
const CLOSE_THREAD_WAIT: Duration = Duration::from_secs(5);

use tokio::sync::mpsc;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_subagent::thread_root::ThreadRoot;

use crate::lead::{LeadActionKind, LeadInbox};
use crate::protocol::Notification;
use crate::rpc::thread::lifecycle::delete::{
    DeleteOutcome, ThreadLifecycleCtx, close_thread_runtime, delete_thread_core,
};
use crate::server::driver::launcher::ServeLauncher;
use crate::server::driver::lead::{
    LeadExchangeGuard, project_root_of, validate_lead_target_thread,
};
use crate::server::turn::failure::rollback_turn;
use crate::server::{
    ChildrenWatch, ProcessWatch, ProjectRuntimes, SessionAssembleContext, ThreadRoots, TraceWatch,
    TurnEvent, linked_extra_roots, prepare_turn_core, resolve_max_image_dimension,
    start_thread_core, turn_prepare_rpc_error, write_notification,
};
use crate::session::ThreadSession;
use crate::theme_tool::ThemeHandle;
use crate::workspace_index::WorkspaceIndex;

/// 执行一次组长动作所需的全部主循环局部量。
///
/// 逐字段 `&mut` 借用而不是共享状态:动作与 RPC 分支一样串行跑在主循环上,不需要
/// 锁;字段与主循环里的同名局部量一一对应,避免再造第二份影子状态。
///
/// `build_agent` 用 `&dyn Fn` 而非泛型参数:动作处理体不关心工厂类型,把它摊成
/// trait object 后本结构体与 `serve()` 的泛型参数解耦,调用点只需一次强转。
pub(crate) struct LeadActionCtx<'a> {
    /// 本次动作所属项目的键(`<项目根>/.yi-agent` 的 canonical 串)。请求里带来,
    /// 主循环按它定位项目根与组长,不再从 thread id 反推。
    pub(crate) project_key: String,
    /// 发起本次动作的组长会话 id(`LeadActionRequest.from_lead_thread_id`)。
    ///
    /// 创建普通会话时据此快照继承组长当前生效的权限与模型;此前主循环只拿到
    /// `project_key`,无法反推出「是哪个组长在动手」。
    pub(crate) from_lead_thread_id: String,
    pub(crate) threads: &'a mut HashMap<String, ThreadSession>,
    pub(crate) pending_activation: &'a mut HashMap<String, Option<Arc<ThreadRoot>>>,
    pub(crate) process_watches: &'a mut HashMap<String, ProcessWatch>,
    pub(crate) children_watches: &'a mut HashMap<String, ChildrenWatch>,
    pub(crate) trace_watches: &'a mut HashMap<String, TraceWatch>,
    pub(crate) runtimes: &'a ProjectRuntimes,
    pub(crate) thread_roots: &'a ThreadRoots,
    pub(crate) turn_rx: &'a mut mpsc::Receiver<TurnEvent>,
    pub(crate) uploads: &'a mut crate::image_upload::UploadRegistry,
    pub(crate) workspaces: &'a Arc<WorkspaceIndex>,
    pub(crate) live_side_parents: Option<&'a Arc<crate::side_conversation::LiveSideParents>>,
    pub(crate) live_sessions: Option<&'a Arc<crate::live_sessions::LiveSessions>>,
    /// 桌面端中继。冷启动的普通会话要让互聊工具发反向请求（spec §4.2），故随
    /// `start_thread_core` / [`ServeLauncher`] 同路转交。
    pub(crate) peer_relay: Option<&'a Arc<crate::peer_messaging::PeerRelayClient>>,
    pub(crate) side_bridge: &'a Arc<crate::side_conversation::SideAppBridge>,
    pub(crate) cfg: &'a RuntimeConfig,
    pub(crate) models_path: &'a Path,
    pub(crate) hub: &'a Arc<crate::broadcast::Broadcaster>,
    pub(crate) turn_tx: &'a mpsc::Sender<TurnEvent>,
    pub(crate) pending: &'a crate::server::PendingApprovals,
    pub(crate) permission_timeout: Duration,
    /// 审批断连 / 超时语义，原样转交（见 [`crate::server::ApprovalDisconnectPolicy`]）。
    pub(crate) approval_policy: crate::server::ApprovalDisconnectPolicy,
    pub(crate) perm_seq: &'a Arc<AtomicU64>,
    pub(crate) theme: &'a ThemeHandle,
    pub(crate) lead_inbox: &'a LeadInbox,
    /// 组长动作信箱。`send_message` 冷启动一个普通会话时要把它交给
    /// `start_thread_core`——该会话装配后同样需要四个编排工具(若它是组长)与
    /// `ask_lead`(若它是普通会话);共享主循环那一份,自造一份会让工具投进
    /// 没人听的通道。
    pub(crate) lead_action_inbox: &'a crate::lead::LeadActionInbox,
    pub(crate) lead_gate: &'a crate::feature_gates::FeatureGate,
    pub(crate) lead_exchange_guard: &'a mut LeadExchangeGuard,
    /// 互聊信箱/开关/熔断计数。这里只做**转交**:建会话与冷投递要经
    /// `start_thread_core` / `ServeLauncher` 把同一份主循环实例传下去,删除会话
    /// 成功后要清互聊熔断里含该会话的计数(与组长表同口径)。
    pub(crate) peer_inbox: &'a crate::peer_messaging::PeerInbox,
    pub(crate) peer_gate: &'a crate::feature_gates::FeatureGate,
    /// 主会话持久模式总开关：每请求现读（与其余实验功能开关同形）。
    pub(crate) persistent_gate: &'a crate::feature_gates::FeatureGate,
    /// 实时运行态账本：转交 `start_thread_core` / `ServeLauncher`，使本动作
    /// 起/续的会话同样进入 driver 生命周期钩子。
    pub(crate) active_ledger: Option<&'a Arc<crate::active_session_ledger::ActiveSessionLedger>>,
    pub(crate) peer_exchange_guard: &'a mut crate::peer_messaging::PeerExchangeGuard,
    pub(crate) live_settings:
        Option<&'a yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    /// 与 `rpc::BuildAgent` 同一份工厂类型。复用别名而不是就地展开:展开的那份
    /// 会被 clippy 判为 `type_complexity`,而别名本就是「这里就是那个工厂」的
    /// 唯一声明处。
    pub(crate) build_agent: crate::rpc::BuildAgent<'a>,
}

impl LeadActionCtx<'_> {
    /// 执行一条动作,返回给工具侧的回执。
    ///
    /// 回执是 `Result<String, String>`:成功值是工具要回给模型的一段文本(创建类
    /// 动作带 `{"thread_id":…}` 这样的 JSON),失败值是可读原因。**每个分支都必须
    /// 回包**——调用侧正等在这条回执上,漏回只能等到 15 秒超时。
    pub(crate) async fn dispatch(&mut self, kind: LeadActionKind) -> Result<String, String> {
        match kind {
            LeadActionKind::CreateThread {
                title,
                initial_message,
                role,
            } => self.create_thread(title, initial_message, role).await,
            LeadActionKind::CloseThread { thread_id } => self.close_thread(thread_id).await,
            LeadActionKind::DeleteThread { thread_id } => self.delete_thread(thread_id).await,
            LeadActionKind::SendMessage { thread_id, message } => {
                self.send_message(thread_id, message).await
            }
        }
    }

    /// `lead_create_thread`:在本项目里建一个**普通**会话(不是组长、不是看板卡片)。
    async fn create_thread(
        &mut self,
        title: Option<String>,
        initial_message: Option<String>,
        role: Option<yi_agent_core::subagent::task::SubagentRole>,
    ) -> Result<String, String> {
        let cwd = project_root_of(&self.project_key)
            .ok_or_else(|| "项目键没有对应的目录，无法创建会话。".to_string())?;
        let thread_id = format!("thread-{}", uuid::Uuid::new_v4());
        // 组长当前状态:权限取内存活会话(优先)或盘上 meta,模型取自盘上 meta。
        // 全部在**创建瞬间**读一次——此后改组长与本会话互不影响(快照语义)。
        let store = crate::thread_store::ThreadStore::new(Path::new(&cwd));
        let lead_meta = store.read_meta(&self.from_lead_thread_id).ok().flatten();
        // 严格继承权限,不暴露覆盖参数:内存里的运行期开关最权威(组长可能刚切到
        // Yolo 还没落盘),不在内存时回退盘上 meta,均不可得回退 Normal。
        let mode = self
            .threads
            .get(&self.from_lead_thread_id)
            .map(|s| {
                if s.yolo.get() {
                    crate::thread_store::ThreadMode::Yolo
                } else {
                    crate::thread_store::ThreadMode::Normal
                }
            })
            .or_else(|| lead_meta.as_ref().map(|m| m.permission_mode))
            .unwrap_or(crate::thread_store::ThreadMode::Normal);
        // 模型与推理参数:先按 role 路由(`subagent_role_models` 命中且条目有效),
        // 否则继承组长。**跳过** `subagent_model`——那是给短生命周期子代理的廉价
        // 模型,不该让未配置角色的主会话悄悄降级。
        let catalog = yi_agent_runtime::models::load_catalog_from(self.models_path);
        let resolved = resolve_lead_thread_model(&catalog, lead_meta.as_ref(), role);
        // 与 `thread/start` 同一装配口径:普通会话 (`is_lead = false`),关联根取
        // 索引快照。
        let extra_roots = linked_extra_roots(self.workspaces, &cwd);
        let ctx = SessionAssembleContext::default()
            .with_model_ref(resolved.model_ref.clone())
            .with_extra_roots(extra_roots.clone())
            .with_reasoning_effort(resolved.reasoning_effort.clone())
            .with_preserve_thinking(Some(resolved.preserve_thinking))
            .with_is_lead(false)
            .with_defer_tool_setup(self.live_settings.is_some());
        let built = (self.build_agent)(None, Path::new(&cwd), mode, &ctx)
            .map_err(|error| format!("创建会话失败：{error}"))?;
        let model = built.agent.config().model.clone();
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
            &cwd,
            mode,
            thread_id.clone(),
            extra_roots,
            built,
            self.hub,
            &client,
            self.turn_tx,
            self.pending,
            self.permission_timeout,
            self.approval_policy,
            self.perm_seq,
            self.theme,
            self.workspaces,
            model.clone(),
            resolved.model_ref.clone(),
            resolved.reasoning_effort.clone(),
            None,
            None,
            self.lead_inbox,
            self.lead_action_inbox,
            Some(self.lead_gate),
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
        .await
        .map_err(|error| format!("创建会话失败：{error}"))?;
        if let Some(reason) = delegation_error {
            // 装配降级不阻止会话打开,但必须在线上说出来(与 `thread/start` 同款)。
            if let Err(error) =
                crate::server::notify_delegation_unavailable(self.hub, &thread_id, reason).await
            {
                tracing::warn!(%thread_id, %error, "could not announce degraded delegation");
            }
        }

        // `start_thread_core` 写 meta 时已带上 `resolved.reasoning_effort` 并固定
        // `preserve_thinking: true`。这里仍按需补写 `preserve_thinking`:继承路径若
        // 与之不同必须落盘,否则重启后 `thread/resume` 读回的值与创建时不一致。
        // 仅在确有差异时写(默认值不重复落盘);失败只记日志,不阻断——会话已经
        // 建好,展示层参数不该让它失败。
        if let Some(session) = self.threads.get(&thread_id)
            && !resolved.preserve_thinking
            && let Err(error) = session
                .store
                .set_preserve_thinking(&thread_id, resolved.preserve_thinking)
        {
            tracing::warn!(
                %thread_id,
                %error,
                "could not persist inherited preserve_thinking"
            );
        }

        // 标题:只在给定非空值时改;`rename` 对组长 meta 是空操作,而这里本就是普通会话。
        let title = title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        if let Some(title) = &title
            && let Some(session) = self.threads.get(&thread_id)
            && let Err(error) = session.store.rename(&thread_id, title)
        {
            // 标题是展示层信息,不该让会话创建失败。
            eprintln!("[app-server] could not title lead-created thread {thread_id}: {error}");
        }
        // 新会话无论有没有首条消息都要让侧栏看见。
        let _ = write_notification(self.hub, &Notification::ListChanged {}).await;

        // 广播新会话到侧栏后, 若给了首条消息再起第一轮。
        // 与 `lead_send_message` 同口径: 首条消息也要走一次熔断检查(例如用户将
        // `lead_max_auto_exchanges` 设为 0 或更低时同样生效), 投递成功后再记一次。
        // 注意: 会话本身已经建好并落盘; 若首条消息被熔断或投递失败, 返回错误但
        // 不把已建好的空会话删掉, 与 `lead_send_message` 的语义一致。
        let message = initial_message
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        if let Some(message) = message {
            let limit = crate::settings_store::load_lead_max_auto_exchanges(self.theme.workdir());
            self.lead_exchange_guard
                .check(&self.project_key, &thread_id, limit)?;
            self.start_first_lead_turn(&thread_id, &message).await?;
            self.lead_exchange_guard
                .increment(&self.project_key, &thread_id);
        }

        Ok(serde_json::json!({
            "thread_id": thread_id,
            "title": title.unwrap_or_default(),
            "permission_mode": match mode {
                crate::thread_store::ThreadMode::Yolo => "yolo",
                crate::thread_store::ThreadMode::Normal => "normal",
            },
            "model": model,
            "model_ref": resolved.model_ref,
        })
        .to_string())
    }

    /// 给刚建好的普通会话投第一条 `[来自项目组长]` 消息。
    ///
    /// 与 `deliver_prompt_to_thread` 的热路径不同,这里必须走 `prepare_turn_core`:
    /// 会话刚登记、`active_turn_id` 还是空的,不占位就投递会让「运行中」判据失真。
    async fn start_first_lead_turn(
        &mut self,
        thread_id: &str,
        message: &str,
    ) -> Result<(), String> {
        let text = format!("[来自项目组长] {message}");
        let params = serde_json::json!({
            "threadId": thread_id,
            "input": [{ "type": "text", "text": text }],
        });
        let prepared = prepare_turn_core(
            self.threads,
            self.pending_activation,
            self.uploads,
            &params,
            resolve_max_image_dimension(self.live_settings, self.cfg),
        )
        .await
        .map_err(|error| format!("准备首轮失败：{}", turn_prepare_rpc_error(error).message))?;
        // 同步向订阅端宣告本轮开始 + 运行中状态 + 首条用户气泡:
        // 与 `ServeLauncher::launch_inner`、`start_turn_core` 同一顺序。少了这三步,
        // 客户端正在看这个刚建好的会话时会先看到助手输出流, 首条 `[来自项目组长]`
        // 气泡直到整轮落盘才补到末尾, 侧栏也不会立刻点亮 Running。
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
            return Err(format!("宣告首轮开始失败：{error}"));
        }
        let _ = crate::server::update_status(
            self.hub,
            &prepared.status_handle,
            &prepared.thread_id,
            crate::protocol::ThreadStatus::Running,
        )
        .await;
        if let Err(error) = crate::server::emit_item(
            self.hub,
            &prepared.thread_id,
            crate::server::opening_user_item(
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
            crate::server::turn::failure::fail_announced_turn(
                self.threads,
                self.hub,
                &prepared.thread_id,
                &prepared.turn_id,
                &error.to_string(),
            )
            .await;
            return Err(format!("广播首条消息失败：{error}"));
        }
        // 主循环内**绝不** `await` 满队列:队列满就明确失败并撤回占位。
        match prepared.prompt_tx.try_send(crate::session::TurnPrompt {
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
        }) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                crate::server::turn::failure::fail_announced_turn(
                    self.threads,
                    self.hub,
                    &prepared.thread_id,
                    &prepared.turn_id,
                    "目标会话消息队列已满，投递失败，请稍后重试。",
                )
                .await;
                return Err("目标会话消息队列已满，投递失败，请稍后重试。".to_string());
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                crate::server::turn::failure::fail_announced_turn(
                    self.threads,
                    self.hub,
                    &prepared.thread_id,
                    &prepared.turn_id,
                    "目标会话的驱动器已退出，投递失败。",
                )
                .await;
                return Err("目标会话的驱动器已退出，投递失败。".to_string());
            }
        }
        // 与热路径同款:按方案 B 补记排序键。失败只记日志。
        if let Some(session) = self.threads.get(thread_id)
            && let Err(error) = session.store.mark_input(thread_id)
        {
            eprintln!("[app-server] failed to record last_input_at for {thread_id}: {error}");
        }
        Ok(())
    }

    /// `lead_close_thread`:释放运行态、保留磁盘历史。冷会话幂等成功。
    async fn close_thread(&mut self, thread_id: String) -> Result<String, String> {
        let store = crate::thread_store::ThreadStore::new(Path::new(&self.project_root()?));
        validated_target(&store, &self.project_key, &thread_id)?;
        let mut lifecycle = ThreadLifecycleCtx {
            threads: self.threads,
            pending_activation: self.pending_activation,
            process_watches: self.process_watches,
            children_watches: self.children_watches,
            trace_watches: self.trace_watches,
            runtimes: self.runtimes,
            thread_roots: self.thread_roots,
            turn_rx: self.turn_rx,
            uploads: self.uploads,
            workspaces: self.workspaces,
            live_side_parents: self.live_side_parents,
            side_bridge: self.side_bridge,
            cfg: self.cfg,
        };
        // 关闭跑在主循环的 `select!` 分支里:超过 5 秒还没落盘就记 warn 继续释放,
        // 绝不在这里无限等待(那会把整个宿主钉住)。判据与 `thread/delete` 的
        // 等待语义同源,只是多了一层超时保护。
        let was_busy = close_thread_runtime(&mut lifecycle, &thread_id, CLOSE_THREAD_WAIT).await?;
        // 只有原本真在跑才广播 Idle:冷会话本来就没在跑,多发一帧只会误导客户端。
        if was_busy
            && let Err(error) = write_notification(
                self.hub,
                &Notification::ThreadStatusUpdated {
                    thread_id: thread_id.clone(),
                    status: crate::protocol::ThreadStatus::Idle,
                },
            )
            .await
        {
            tracing::warn!(%thread_id, %error, "could not broadcast Idle after closing a thread");
        }
        Ok(serde_json::json!({ "thread_id": thread_id, "closed": true }).to_string())
    }

    /// `lead_delete_thread`:删除本项目的普通会话及其磁盘历史。
    ///
    /// 与 `lead_close_thread` 的差别在**磁盘**:close 只释放运行态,delete 连
    /// meta 与历史一起摘除。四道校验与 close 同源(`validated_target`),故组长
    /// 自身、看板卡片、跨项目会话都在这里被拒;校验在动手之前,被拒的目标分毫
    /// 未动。
    ///
    /// `force = true`:组长动作没有「用户确认」这一步可走,子代理与破坏性 worktree
    /// 都按用户已授权处理(组长本来就只能在本项目的普通会话上动手)。
    ///
    /// 删除成功后清理该会话的熔断计数——会话已不存在,残留的计数只会在 id 复用时
    /// 变成幽灵配额。`thread/listChanged` 的广播在本函数完成:`delete_thread_core`
    /// 只负责拆,不发帧(RPC 臂自己发的是响应后的通知)。
    async fn delete_thread(&mut self, thread_id: String) -> Result<String, String> {
        let store = crate::thread_store::ThreadStore::new(Path::new(&self.project_root()?));
        validated_target(&store, &self.project_key, &thread_id)?;
        let mut lifecycle = ThreadLifecycleCtx {
            threads: self.threads,
            pending_activation: self.pending_activation,
            process_watches: self.process_watches,
            children_watches: self.children_watches,
            trace_watches: self.trace_watches,
            runtimes: self.runtimes,
            thread_roots: self.thread_roots,
            turn_rx: self.turn_rx,
            uploads: self.uploads,
            workspaces: self.workspaces,
            live_side_parents: self.live_side_parents,
            side_bridge: self.side_bridge,
            cfg: self.cfg,
        };
        match delete_thread_core(&mut lifecycle, &thread_id, true).await {
            // force=true 时不该出现「需确认」;真出现了说明调用侧与内核的假设分叉,
            // 如实报错而不是假装删成功。
            Ok(DeleteOutcome::NeedsConfirmation { .. }) => {
                return Err(format!("删除会话 {thread_id} 需要确认，组长动作已拒绝。"));
            }
            Ok(DeleteOutcome::Deleted { worktree_failure }) => {
                if let Some(failure) = worktree_failure {
                    // 会话本身已删,worktree 处置失败只是附带回执:不改变成功语义,
                    // 但必须说出来,否则用户以为 worktree 也没了。
                    tracing::warn!(%thread_id, %failure, "lead delete could not reclaim the worktree");
                }
            }
            Err(error) => return Err(format!("删除会话失败：{}", error.message)),
        }
        self.lead_exchange_guard
            .reset_thread(&self.project_key, &thread_id);
        // 会话已不存在:互聊熔断里含该会话的计数一并清掉(与 RPC 删除同口径)。
        self.peer_exchange_guard.reset_thread(&thread_id);
        let _ = write_notification(self.hub, &Notification::ListChanged {}).await;
        Ok(serde_json::json!({ "thread_id": thread_id, "deleted": true }).to_string())
    }

    /// `lead_send_message`:向本项目的普通会话投一条 `[来自项目组长]` 消息。
    ///
    /// 四步顺序是硬约束:校验目标(组长自身 / 看板卡片 / 跨项目都在这一步被拒)
    /// → 读配置上限 → 熔断检查 → 投递 → **成功才**记一次。先记再投会把「队列满
    /// 而根本没送达」也算进配额,违背熔断的本意。
    async fn send_message(&mut self, thread_id: String, message: String) -> Result<String, String> {
        let root = self.project_root()?;
        let store = crate::thread_store::ThreadStore::new(Path::new(&root));
        validated_target(&store, &self.project_key, &thread_id)?;
        // 上限必须从**宿主 workdir** 读:`ui/settings/write` 写在那儿,`ask_lead`
        // 也读那儿。此前这里误用项目根,两者只在「项目根 == 宿主 workdir」的测试
        // 里重合;真机上宿主是实例家目录、项目根是任意 repo,于是组长→会话方向
        // 永远停在默认 6,双向熔断退化成单向。
        let limit = crate::settings_store::load_lead_max_auto_exchanges(self.theme.workdir());
        self.lead_exchange_guard
            .check(&self.project_key, &thread_id, limit)?;
        let text = format!("[来自项目组长] {message}");
        // 投递借用整组 `&mut` 宿主局部量;它们全在 `self` 里,故借 `self` 的字段
        // 构造一个 launcher。`lead_target: None`——本动作是「主动投递」而非
        // 「由 `ask_lead` 触发的组长唤醒」,目标由参数给定,不需要解析。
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
            peer_inbox: self.peer_inbox,
            peer_gate: self.peer_gate,
            persistent_gate: self.persistent_gate,
            active_ledger: self.active_ledger,
            lead_target: None,
            lead_gate: self.lead_gate,
            #[cfg(test)]
            before_prompt_send: None,
        };
        launcher
            .deliver_prompt_to_thread(self.build_agent, Path::new(&root), &thread_id, false, text)
            .await
            .map_err(|error| format!("向会话 {thread_id} 投递失败：{error}"))?;
        self.lead_exchange_guard
            .increment(&self.project_key, &thread_id);
        Ok(serde_json::json!({ "thread_id": thread_id, "delivered": true }).to_string())
    }
}

impl LeadActionCtx<'_> {
    /// 由动作所属项目的键反推项目根(去掉末尾的 `.yi-agent` 状态目录)。
    fn project_root(&self) -> Result<String, String> {
        project_root_of(&self.project_key)
            .ok_or_else(|| "项目键没有对应的目录，无法处理该动作。".to_string())
    }
}

/// 校验目标会话,返回它的 meta。
///
/// 单独成函数是为了让「读 meta → 校验 → 再动手」这条顺序在三个写动作里一致;
/// 返回的 meta 供调用方复用(如删除时处置 worktree)。
pub(crate) fn validated_target(
    store: &crate::thread_store::ThreadStore,
    project_key: &str,
    thread_id: &str,
) -> Result<crate::thread_store::ThreadMeta, String> {
    validate_lead_target_thread(store, project_key, thread_id)
}

/// 一次组长建会话时最终生效的模型与推理参数(创建瞬间的快照)。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedLeadThreadModel {
    model_ref: Option<String>,
    reasoning_effort: Option<String>,
    preserve_thinking: bool,
}

/// 解析新会话应使用的模型与推理参数。
///
/// 优先级刻意为:`subagent_role_models[role]`(且条目确实存在于 `models`)→
/// 继承组长。**跳过** `subagent_model`:用户常把后者配成廉价小模型专供短生命
/// 周期子代理,不该让未配置角色的主会话悄悄降级。
///
/// 换模型不串用推理档位:走角色路由时目标是另一条模型条目,组长的
/// `reasoning_effort` 对它未必有效,故清空(跟随目标条目默认档)并把
/// `preserve_thinking` 复位为默认 `true`;继承路径才连推理参数一起继承。
fn resolve_lead_thread_model(
    catalog: &yi_agent_runtime::models::ModelCatalog,
    lead_meta: Option<&crate::thread_store::ThreadMeta>,
    role: Option<yi_agent_core::subagent::task::SubagentRole>,
) -> ResolvedLeadThreadModel {
    if let Some(entry_name) = role
        .and_then(|r| catalog.subagent_role_models.get(&r))
        .filter(|name| catalog.models.iter().any(|m| m.name == name.as_str()))
    {
        return ResolvedLeadThreadModel {
            model_ref: Some(entry_name.clone()),
            reasoning_effort: None,
            preserve_thinking: true,
        };
    }
    ResolvedLeadThreadModel {
        model_ref: lead_meta.and_then(|m| m.model_ref.clone()),
        reasoning_effort: lead_meta.and_then(|m| m.reasoning_effort.clone()),
        preserve_thinking: lead_meta.map(|m| m.preserve_thinking).unwrap_or(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use yi_agent_core::subagent::task::SubagentRole;
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry};

    fn entry(name: &str, model: &str) -> ModelEntry {
        ModelEntry {
            name: name.to_string(),
            provider: yi_agent_runtime::models::ModelProvider::Openai,
            api_url: "https://example.invalid/v1".to_string(),
            model: model.to_string(),
            api_key: "k".to_string(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        }
    }

    fn lead_meta(
        model_ref: Option<&str>,
        effort: Option<&str>,
        preserve: bool,
    ) -> crate::thread_store::ThreadMeta {
        crate::thread_store::ThreadMeta {
            thread_id: "thread-lead-1".to_string(),
            cwd: "/tmp/proj".to_string(),
            model: "lead-model".to_string(),
            created_at: 1,
            updated_at: 1,
            title: Some("proj 组长".to_string()),
            permission_mode: crate::thread_store::ThreadMode::Yolo,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: model_ref.map(str::to_string),
            reasoning_effort: effort.map(str::to_string),
            tag: None,
            avatar: None,
            preserve_thinking: preserve,
            extra_roots: Vec::new(),
            role: Some(crate::thread_store::LEAD_ROLE.to_string()),
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        }
    }

    #[test]
    fn resolve_lead_thread_model_inherits_lead_when_role_omitted() {
        let catalog = ModelCatalog::default();
        let meta = lead_meta(Some("LeadPro"), Some("high"), false);
        let got = resolve_lead_thread_model(&catalog, Some(&meta), None);
        assert_eq!(got.model_ref.as_deref(), Some("LeadPro"));
        assert_eq!(got.reasoning_effort.as_deref(), Some("high"));
        assert!(!got.preserve_thinking);
    }

    #[test]
    fn resolve_lead_thread_model_uses_configured_role_and_resets_reasoning_overrides() {
        let catalog = ModelCatalog {
            models: vec![entry("LeadPro", "m-lead"), entry("CoderFast", "m-code")],
            default_model: Some("LeadPro".into()),
            subagent_model: Some("LeadPro".into()),
            subagent_role_models: BTreeMap::from([(SubagentRole::Coding, "CoderFast".into())]),
        };
        let meta = lead_meta(Some("LeadPro"), Some("high"), false);
        let got = resolve_lead_thread_model(&catalog, Some(&meta), Some(SubagentRole::Coding));
        assert_eq!(got.model_ref.as_deref(), Some("CoderFast"));
        assert_eq!(got.reasoning_effort, None);
        assert!(got.preserve_thinking);
    }

    #[test]
    fn resolve_lead_thread_model_falls_back_to_lead_skipping_subagent_model() {
        let catalog = ModelCatalog {
            models: vec![entry("LeadPro", "m-lead"), entry("CheapSub", "m-cheap")],
            default_model: Some("LeadPro".into()),
            subagent_model: Some("CheapSub".into()),
            subagent_role_models: BTreeMap::from([
                // 悬空条目：不在 catalog.models 中
                (SubagentRole::Review, "DeletedModel".into()),
            ]),
        };
        let meta = lead_meta(Some("LeadPro"), Some("medium"), false);

        // 未配置的 role（Explore）不落入 subagent_model，直接回落组长模型
        let unconfigured =
            resolve_lead_thread_model(&catalog, Some(&meta), Some(SubagentRole::Explore));
        assert_eq!(unconfigured.model_ref.as_deref(), Some("LeadPro"));
        assert_eq!(unconfigured.reasoning_effort.as_deref(), Some("medium"));
        assert!(!unconfigured.preserve_thinking);

        // 悬空条目（Review）同样回落组长模型
        let dangling = resolve_lead_thread_model(&catalog, Some(&meta), Some(SubagentRole::Review));
        assert_eq!(dangling.model_ref.as_deref(), Some("LeadPro"));
        assert_eq!(dangling.reasoning_effort.as_deref(), Some("medium"));
        assert!(!dangling.preserve_thinking);
    }

    #[test]
    fn resolve_lead_thread_model_routes_chore_and_resets_reasoning_overrides() {
        let catalog = ModelCatalog {
            models: vec![entry("LeadPro", "m-lead"), entry("ChoreCheap", "m-chore")],
            default_model: Some("LeadPro".into()),
            subagent_model: Some("LeadPro".into()),
            subagent_role_models: BTreeMap::from([(SubagentRole::Chore, "ChoreCheap".into())]),
        };
        let meta = lead_meta(Some("LeadPro"), Some("high"), false);
        let got = resolve_lead_thread_model(&catalog, Some(&meta), Some(SubagentRole::Chore));
        assert_eq!(got.model_ref.as_deref(), Some("ChoreCheap"));
        assert_eq!(got.reasoning_effort, None);
        assert!(got.preserve_thinking);
    }

    #[test]
    fn resolve_lead_thread_model_chore_unset_inherits_lead_skipping_subagent_model() {
        let catalog = ModelCatalog {
            models: vec![entry("LeadPro", "m-lead"), entry("CheapSub", "m-cheap")],
            default_model: Some("LeadPro".into()),
            // subagent_model 已配，但 chore 未配置时必须跳过它。
            subagent_model: Some("CheapSub".into()),
            subagent_role_models: BTreeMap::new(),
        };
        let meta = lead_meta(Some("LeadPro"), Some("medium"), false);
        let got = resolve_lead_thread_model(&catalog, Some(&meta), Some(SubagentRole::Chore));
        assert_eq!(got.model_ref.as_deref(), Some("LeadPro"));
        assert_eq!(got.reasoning_effort.as_deref(), Some("medium"));
        assert!(!got.preserve_thinking);
    }

    #[test]
    fn resolve_lead_thread_model_defaults_when_lead_meta_missing() {
        let catalog = ModelCatalog::default();
        let got = resolve_lead_thread_model(&catalog, None, None);
        assert_eq!(got.model_ref, None);
        assert_eq!(got.reasoning_effort, None);
        assert!(got.preserve_thinking);
    }
}
