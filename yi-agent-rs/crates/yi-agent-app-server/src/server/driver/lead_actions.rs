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

use tokio::sync::{Mutex, mpsc, oneshot};
use yi_agent_core::permission::Decision;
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
    ChildrenWatch, ProcessWatch, ProjectRuntimes, ThreadRoots, TraceWatch, TurnEvent, ViewFrames,
    linked_extra_roots, prepare_turn_core, start_thread_core, turn_prepare_rpc_error,
    write_notification,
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
    pub(crate) threads: &'a mut HashMap<String, ThreadSession>,
    pub(crate) pending_activation: &'a mut HashMap<String, Option<Arc<ThreadRoot>>>,
    pub(crate) process_watches: &'a mut HashMap<String, ProcessWatch>,
    pub(crate) children_watches: &'a mut HashMap<String, ChildrenWatch>,
    pub(crate) trace_watches: &'a mut HashMap<String, TraceWatch>,
    pub(crate) view_frames: &'a ViewFrames,
    pub(crate) runtimes: &'a ProjectRuntimes,
    pub(crate) thread_roots: &'a ThreadRoots,
    pub(crate) turn_rx: &'a mut mpsc::Receiver<TurnEvent>,
    pub(crate) uploads: &'a mut crate::image_upload::UploadRegistry,
    pub(crate) workspaces: &'a Arc<WorkspaceIndex>,
    pub(crate) live_side_parents: Option<&'a Arc<crate::side_conversation::LiveSideParents>>,
    pub(crate) live_sessions: Option<&'a Arc<crate::live_sessions::LiveSessions>>,
    pub(crate) side_bridge: &'a Arc<crate::side_conversation::SideAppBridge>,
    pub(crate) cfg: &'a RuntimeConfig,
    pub(crate) models_path: &'a Path,
    pub(crate) hub: &'a Arc<crate::broadcast::Broadcaster>,
    pub(crate) turn_tx: &'a mpsc::Sender<TurnEvent>,
    pub(crate) pending: &'a Arc<Mutex<HashMap<String, oneshot::Sender<Decision>>>>,
    pub(crate) permission_timeout: Duration,
    pub(crate) perm_seq: &'a Arc<AtomicU64>,
    pub(crate) theme: &'a ThemeHandle,
    pub(crate) git_diff: &'a crate::git_diff_tool::GitDiffHandle,
    pub(crate) lead_inbox: &'a LeadInbox,
    /// 组长动作信箱。`send_message` 冷启动一个普通会话时要把它交给
    /// `start_thread_core`——该会话装配后同样需要四个编排工具(若它是组长)与
    /// `ask_lead`(若它是普通会话);共享主循环那一份,自造一份会让工具投进
    /// 没人听的通道。
    pub(crate) lead_action_inbox: &'a crate::lead::LeadActionInbox,
    pub(crate) lead_gate: &'a crate::lead_gate::LeadGate,
    pub(crate) lead_exchange_guard: &'a mut LeadExchangeGuard,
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
                role: _,
            } => self.create_thread(title, initial_message).await,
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
    ) -> Result<String, String> {
        let cwd = project_root_of(&self.project_key)
            .ok_or_else(|| "项目键没有对应的目录，无法创建会话。".to_string())?;
        let thread_id = format!("thread-{}", uuid::Uuid::new_v4());
        // 与 `thread/start` 同一装配口径:普通会话,关联根取索引快照。
        let extra_roots = linked_extra_roots(self.workspaces, &cwd);
        let built = crate::server::with_session_is_lead(false, || {
            (self.build_agent)(
                None,
                Path::new(&cwd),
                crate::thread_store::ThreadMode::Normal,
            )
        })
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
            crate::thread_store::ThreadMode::Normal,
            thread_id.clone(),
            extra_roots,
            built,
            self.hub,
            &client,
            self.turn_tx,
            self.pending,
            self.permission_timeout,
            self.perm_seq,
            self.theme,
            self.git_diff,
            self.workspaces,
            model,
            None,
            None,
            None,
            self.lead_inbox,
            self.lead_action_inbox,
            Some(self.lead_gate),
            Vec::new(),
            self.live_settings,
            self.live_side_parents,
            self.live_sessions,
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
        let prepared =
            prepare_turn_core(self.threads, self.pending_activation, self.uploads, &params)
                .await
                .map_err(|error| {
                    format!("准备首轮失败：{}", turn_prepare_rpc_error(error).message)
                })?;
        // 同步向订阅端宣告本轮开始 + 运行中状态 + 首条用户气泡:
        // 与 `ServeLauncher::launch_inner`、`start_turn_core` 同一顺序。少了这三步,
        // 客户端正在看这个刚建好的会话时会先看到助手输出流, 首条 `[来自项目组长]`
        // 气泡直到整轮落盘才补到末尾, 侧栏也不会立刻点亮 Running。
        if let Err(error) = write_notification(
            self.hub,
            &Notification::TurnStarted {
                thread_id: prepared.thread_id.clone(),
                turn_id: prepared.turn_id.clone(),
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
            view_frames: self.view_frames,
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
            view_frames: self.view_frames,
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
            perm_seq: self.perm_seq,
            theme: self.theme,
            git_diff: self.git_diff,
            workspaces: self.workspaces,
            live_side_parents: self.live_side_parents,
            live_sessions: self.live_sessions,
            build_agent: self.build_agent,
            lead_inbox: self.lead_inbox,
            lead_action_inbox: self.lead_action_inbox,
            lead_target: None,
            lead_gate: self.lead_gate,
            driver_gate: None,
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
