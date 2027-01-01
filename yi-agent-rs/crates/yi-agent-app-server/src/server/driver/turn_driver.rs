//! thread driver 主循环：消费 driver 事件、把 delta 合并后投递给会话。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 7）。

use crate::protocol::{
    JSONRPC_VERSION, Notification, ReverseRequest, SubagentTotals, ThreadStatus, TurnStatus,
};
use crate::session::{CompactOutcome, InterjectionRequest, SessionCommand, TurnPrompt};
use crate::translate::Translator;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use yi_agent_core::permission::Decision;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use futures::StreamExt;

use crate::server::{
    DeltaCoalescer, PartialTurnInput, TurnEvent, apply_session_command, build_partial, checkpoint,
    finished_event, generate_title_for_first_input, persist_and_finish_turn, saturate_u32,
    update_status, write_notification, write_notification_await,
};

/// 客户端断连时对「正在等待审批」的回合怎么办（传输级配置，随 `serve()` 传入）。
///
/// - [`Self::AbortOnDisconnectWithTimeout`]：既有语义（`stdio` / `ws`）。发起回合
///   的客户端断开即把本轮判为 `Interrupted`，且等待决定有 `PERMISSION_TIMEOUT`
///   上限，超时按 `Deny` 处理。任何既有单测都落在这一支上。
/// - [`Self::PersistUntilResolved`]：远端常驻 UDS 进程。0 客户端时不中断、不设
///   超时——审批停在 `AwaitingApproval` 等有人连上来作答（见 spec §4.1）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ApprovalDisconnectPolicy {
    /// 发起客户端断开即中止本轮，并保留 5 分钟自动拒绝。
    #[default]
    AbortOnDisconnectWithTimeout,
    /// 不因断连中止、不自动超时，直到有客户端作答或本轮被显式中断。
    // 生产代码里目前只有 `AbortOnDisconnectWithTimeout` 被构造：常驻 UDS 入口
    // （`src/unix.rs` 的 `serve_unix`）是下一项任务，落地后本属性即可摘掉。
    // 单测（`server/tests/turn.rs` 的 `persist_policy_*`）已经在构造它。
    #[allow(dead_code)]
    PersistUntilResolved,
}

/// 一条未决的审批请求：回传决定的 oneshot 端，以及重放它所需的两份材料。
///
/// `thread_id` 是重放过滤键（`thread/subscribe` 只重放订阅集合内的会话）；
/// `frame` 是当初广播出去的 `item/toolCall/requestApproval` 反向请求原文，
/// 重连的客户端要看到的是**同一帧**（同一个 `perm-<seq>` id、同一份工具入参），
/// 否则它答回的 id 在 `pending` 里查不到。
pub(crate) struct PendingApproval {
    pub(crate) tx: oneshot::Sender<Decision>,
    pub(crate) thread_id: String,
    pub(crate) frame: serde_json::Value,
}

/// 进程级未决审批登记表：key 为 `perm-<seq>`，value 见 [`PendingApproval`]。
///
/// 与 `serve()` 同生命周期，跨 thread 共享（审批 id 必须跨 thread 全局唯一）。
pub(crate) type PendingApprovals = Arc<tokio::sync::Mutex<HashMap<String, PendingApproval>>>;

/// 单个 thread driver 的会话上下文：把原 25 个位置参数按「通道 / 协作服务 /
/// 可变运行态」三层收敛成一个具名结构体。
pub(crate) struct SessionDriverCtx {
    /// 本 driver 服务的 thread id。
    pub(crate) thread_id: String,
    /// 与本 thread 主循环相连的收发通道。
    pub(crate) channels: DriverChannels,
    /// 与其他子系统协作的服务句柄。
    pub(crate) services: DriverServices,
    /// 随运行演进的 agent 运行态（重建后由 driver 写回最新值）。
    pub(crate) runtime: DriverRuntime,
}

/// driver 的收发通道与在途计数。
pub(crate) struct DriverChannels {
    pub(crate) prompt_rx: mpsc::Receiver<TurnPrompt>,
    pub(crate) interrupt_rx: mpsc::Receiver<String>,
    pub(crate) interject_rx: mpsc::Receiver<InterjectionRequest>,
    /// 与 `ThreadSession.in_flight_interjections` 是同一个 `Arc`：`lead_send_message`
    /// 的热运行路径在投递前 `+1`，这里在每条受计数请求的任何终结路径上 `-1`。
    pub(crate) in_flight_interjections: Arc<AtomicUsize>,
    pub(crate) session_rx: mpsc::Receiver<SessionCommand>,
    pub(crate) turn_tx: mpsc::Sender<TurnEvent>,
    pub(crate) decision_tx: Option<mpsc::Sender<(u64, Decision)>>,
    /// subagent 用量汇总。由 `watch_children` 写入，本 driver 读出来推给客户端。
    pub(crate) subagent_rx: tokio::sync::watch::Receiver<SubagentTotals>,
}

/// driver 依赖的协作服务句柄。
pub(crate) struct DriverServices {
    pub(crate) hub: Arc<crate::broadcast::Broadcaster>,
    /// 发起本 thread 的客户端(取自某次 thread/start)。反向审批请求**广播**给
    /// 所有客户端(决策 5:谁先答谁生效),故这里不再需要它来寻址;保留它是为了
    /// 复刻「发起方断开即收尾本轮」的原判据(见下方 `is_connected` 守卫)。
    pub(crate) client: crate::broadcast::ClientId,
    pub(crate) pending: PendingApprovals,
    pub(crate) permission_timeout: Duration,
    /// 断连与超时语义（见 [`ApprovalDisconnectPolicy`]）。`serve()` 传入，
    /// 逐级透传到 driver；常驻 UDS 模式为 [`ApprovalDisconnectPolicy::PersistUntilResolved`]。
    pub(crate) approval_policy: ApprovalDisconnectPolicy,
    pub(crate) perm_seq: Arc<AtomicU64>,
    pub(crate) catalog: Option<yi_agent_runtime::bootstrap::SkillsCatalogHandle>,
    pub(crate) store: Arc<crate::thread_store::ThreadStore>,
    /// 该 thread 的共享状态句柄;driver 在各转换点更新并推送
    /// `thread/status/updated`(与写进 `ThreadSession.status` 的是同一 `Arc`)。
    pub(crate) status: Arc<std::sync::Mutex<ThreadStatus>>,
    /// MCP 管理器。driver 每轮开跑前用它检查 `.yi-agent/mcp.json` 是否被改过，
    /// `SessionCommand::ReloadMcp` 也靠它重新读盘。**非 naked 路径恒为 `Some`**：
    /// 配置缺失时是一份空快照的 manager，`mcp_reload` 与它是同一个 `Arc`，用户
    /// 在对话里第一次加 MCP 也能生效。
    pub(crate) mcp: Option<Arc<yi_agent_mcp::McpManager>>,
    /// 该 thread 的 cwd：`config.workdir` 在 driver 里被 clone 过多次，但
    /// MCP 配置固定在 thread cwd 下的 `.yi-agent/mcp.json`，故显式传入更清楚。
    pub(crate) mcp_workdir: std::path::PathBuf,
    /// This conversation as a *parent*: the source a `/side` inherits, when the
    /// host has the side capability. `None` for a host without it, and for a
    /// conversation that had nothing forkable when its driver started.
    ///
    /// Owned by the driver for its whole life: dropping it removes the entry, so
    /// every exit path (return, panic, task abort) unpublishes without a cleanup
    /// call we could forget.
    pub(crate) side_source: Option<Arc<crate::side_conversation::LiveParentSource>>,
    /// How to retry this conversation's delegation attach on a later turn.
    ///
    /// `None` means "this driver must never try": a `--naked` host, a bare test
    /// driver, and any conversation that was never meant to delegate. Those keep
    /// byte-identical behaviour and still report `this conversation has no
    /// delegation root`, which is the truth for them.
    ///
    /// `Some` is captured once when the driver is spawned, from the same inputs the
    /// initial attach was given: a conversation that opened degraded because the
    /// shell had not yet registered its lease must be able to heal on a later turn,
    /// under the identity it would have had, instead of staying rootless until the
    /// process restarts.
    pub(crate) reattacher: Option<crate::server::thread_index::DelegationReattacher>,
    /// 本会话的 `/context` 共享快照句柄。与 `ThreadSession` 上那份是同一个 `Arc`：
    /// driver 在切模型 / 重载 MCP / 改策略后同步元数据，RPC 读它出快照。
    pub(crate) context_inspector: Arc<yi_agent_core::ContextInspector>,
    /// 实时运行态账本；`None` = 不接账本（裸测试 driver）。写盘受
    /// [`crate::auto_resume_gate::AutoResumeGate`] 门控，开关关闭时全部 no-op。
    pub(crate) active_ledger: Option<Arc<crate::active_session_ledger::ActiveSessionLedger>>,
    /// 装配本会话时额外注入的环境变量（看板实现卡为其看板句柄）；
    /// 落进账本条目，重启恢复时原样带回。普通会话为空集。
    pub(crate) extra_session_env: Vec<(String, String)>,
    /// 本会话的持久模式控制器（与 `ThreadSession` 上那份是同一个 `Arc`），
    /// 账本条目据此记录 `persistent_mode`。
    pub(crate) persistent_mode: yi_agent_core::PersistentModeController,
    /// 后台标题生成解析全局默认 `subagent_model` 所需的路径与基线配置；
    /// `None` = 裸测试 driver，直接复用当前会话的 `provider` / `config`。
    pub(crate) title_model_source: Option<crate::server::turn::TitleModelSource>,
}

/// driver 随运行演进的 agent 运行态。
pub(crate) struct DriverRuntime {
    pub(crate) agent: yi_agent_core::Agent,
    /// clear / compact 需要它们：compact 要调 provider 生成摘要，两者都要重建 agent。
    /// 二者是 driver 的「权威句柄」：`apply_session_command` 成功后会把新 provider /
    /// config 写回，后续重建必须从最新值出发，不能回退到启动时的那份。
    pub(crate) provider: Arc<dyn yi_agent_core::Provider>,
    /// 权威 config 句柄，与 `provider` 一起由 `apply_session_command` 写回，
    /// 语义见 `provider` 字段上的说明。
    pub(crate) config: yi_agent_core::AgentConfig,
}

/// Driver 的循环携带状态：把跨 turn 存活的状态收进一个结构体，供各阶段方法
/// 以 `&mut self` 共享。
struct ThreadDriver {
    ctx: SessionDriverCtx,
    // The root this thread drives its activity through, captured on the turn that
    // activated it. Later turns carry `activate: None` (activation is once per thread),
    // so the driver has to remember instead of asking the prompt again.
    //
    // 本对话的委派工具在装配期就装好了（`register_application_subagent_tools_in_thread`），
    // 它们每次调用都重新解析 root 的实时句柄。驱动这里只需要知道“这一轮有没有一个
    // 已激活的 root”，用来决定通报 `ready` 以及是否显式禁用委派。
    foreground_root: Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
    // 每个 thread 一个 translator:item id 带 turn_id 前缀(`item-<turn_id>-<n>`),
    // 故即便 resume 后计数器归 1,新 item 也不会与回放的历史 id 冲突。
    translator: Translator,
    // `/clear` 之前已经烧掉的 subagent 用量。daemon 的 task 记录不会随 clear 删除，
    // 故必须靠基线把旧量扣掉，否则清零后旧数字会被下一次推送带回来。
    subagent_baseline: SubagentTotals,
    // 最近一次从 watch 收到的原始汇总（未减基线）。
    subagent_raw: SubagentTotals,
    // 只在首个 turn 尝试激活:objective 会被写进 root 任务,不能用占位串,也不能
    // 每轮重写。即使 `activate` 为 None 也置位,避免每轮重试。
    activation_attempted: bool,
    // 内层 select 期间收到的会话命令。此刻 turn 正在跑，不能改 agent，
    // 暂存到这里，等本轮收尾时执行（见 persist_and_finish_turn 之后的处理）。
    pending_session_command: Option<SessionCommand>,
    // 探测到的图片上限也走「本轮收尾后生效」，但**不占用户的槽**：
    // `pending_session_command` 只有一个位置，探测若挤进去，同一轮里用户点的
    // 切模型就会被回「另有一个会话命令待执行」——一个后台行为不该有能力拒绝
    // 用户的显式操作。同一条目重复探测只留最新的一个值。
    pending_image_limit: Option<u32>,
    // 模型热刷新（`model/upsert` 后投递）同样不占用户的槽：它是配置变更驱动的
    // 后台热生效，没有回执，也绝不该让用户同时点的操作被回「另有一个会话命令
    // 待执行」。与 `pending_image_limit` 一样后到的覆盖先到的，保留最新一次。
    pending_model_refresh: Option<(
        Box<yi_agent_runtime::config::RuntimeConfig>,
        Option<String>,
        bool,
    )>,
    // Execution completion alone is not evidence that the final snapshot was saved.
    last_persist: Result<(), String>,
    pending_persistence: crate::server::turn::persist::PendingPersistence,
}

/// `prepare_turn` 的产物：本轮已定型的输入、送给模型的 blocks 与本轮累加器。
struct PreparedTurn {
    turn_id: String,
    user_prompt: String,
    user_attachments: Vec<crate::protocol::Attachment>,
    user_image_refs: Vec<crate::protocol::ImageRef>,
    user_links: Vec<crate::protocol::InlineLink>,
    user_quotes: Vec<crate::protocol::TextQuote>,
    blocks: Vec<yi_agent_core::ContentBlock>,
    completed_items: Vec<crate::protocol::Item>,
    last_usage: Option<crate::thread_store::TurnUsage>,
    turn_usage_total: Option<crate::thread_store::TurnUsage>,
    deferred_title_fallback: Option<String>,
    turn_started_at: Option<i64>,
    turn_started_instant: Option<std::time::Instant>,
}

/// 一轮事件流结束时的收尾状态（仅供 `finish_and_drain_deferred` 消费）。
/// `_run_control` 必须活到收尾结束：dropping it cancels the run.
struct DriveOutcome {
    counted: CountedInFlight,
    pending_fallbacks: Vec<String>,
    preview_pending: PreviewPending,
    turn_completed_normally: bool,
    saw_terminal_event: bool,
    _run_control: Option<yi_agent_core::ManagedRunControl>,
}

/// `drive_turn_stream` 的三种去向：正常进入收尾、跳过本轮收尾（启动失败已落盘）、
/// 或立即退出整个 driver（写帧失败 / 客户端断连）。
enum DriveFlow {
    Finished(Box<DriveOutcome>),
    SkipTurn,
    Exit,
}
/// 单个 thread 的 driver task:串行消费 turn,驱动 `agent.run()` 的 stream,
/// 经 `Translator` 写成协议通知。
///
/// **取消安全**:`Agent::run()` 每次都会重置 cancel token,因此必须在
/// `run().await` 返回**之后**再取 `cancel_token()`,否则 `turn/interrupt` 无效。
///
/// **权限审批闭环**:遇到 `AgentEvent::PermissionRequest` 时,driver 发出反向
/// 请求 `item/toolCall/requestApproval`(id 取自进程级 `perm_seq`)并等待客户端
/// 经 `pending` 登记表回传的决定;超时或中断按 `Deny` 处理。
pub(crate) async fn run_thread_driver(ctx: SessionDriverCtx) {
    ThreadDriver::new(ctx).run().await;
}

/// 写帧失败（本地输出通道断开）时的「放弃本轮」收尾：先上报
/// `TurnEvent::Finished`（避免 `active_turn_id` 永久卡住），再清掉本轮
/// checkpoint（否则重启后会把这一轮误报为 interrupted）。调用方随后
/// `return DriveFlow::Exit`，本轮无回复可回填。
///
/// **有意不删除实时账本条目**：写帧失败只说明本地输出通道断了（桌面壳被杀
/// 或崩溃），不是用户主动取消，条目要留给重启后的自动续跑。这与其它「放弃
/// 本轮」站点（审批反向请求序列化失败 / 客户端断连）不同——那两处是用户侧
/// 明确取消语义，仍照旧 `ledger.remove`。`active_ledger` 因此只用于把这条
/// 「保持不动」的契约写进签名，并由 `write_frame_failure_preserves_ledger_entry`
/// 单测钉死（写帧失败站点目前无法经 hub 触发：`write_notification` 只在序列化
/// 失败时返回 `Err`）。
pub(crate) async fn abandon_turn_on_write_failure(
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    turn_id: &str,
    turn_tx: &mpsc::Sender<TurnEvent>,
    active_ledger: Option<&crate::active_session_ledger::ActiveSessionLedger>,
) {
    // 客户端可能已断开；先上报 Finished，避免 active_turn_id 永久卡住。
    let _ = turn_tx.send(finished_event(thread_id, turn_id)).await;
    // 本轮就此结束（写失败，不是崩溃）：清掉 checkpoint，
    // 否则重启后会把这一轮误报为 interrupted。与其它站点同款。
    if let Err(e) = store.clear_partial(thread_id) {
        eprintln!("[app-server] failed to clear turn checkpoint ({thread_id}): {e}");
    }
    // 保留账本条目：不调用 `remove`（见本函数文档）。
    let _ = active_ledger;
}

impl ThreadDriver {
    fn new(ctx: SessionDriverCtx) -> Self {
        // 累计基线：本 thread 已落盘轮次之和。读失败按 0 处理——最坏是首次打开时
        // 累计偏小，绝不能让 driver 起不来。
        let (baseline, persisted_usage) = ctx
            .services
            .store
            .load(&ctx.thread_id)
            .ok()
            .flatten()
            .map(|loaded| (loaded.totals, loaded.usage))
            .unwrap_or_default();
        // `persisted_usage` 只用于填充空闲态推送里的单轮展示字段，不参与累计。
        let translator =
            Translator::new(ctx.thread_id.clone(), baseline).with_persisted_usage(persisted_usage);
        Self {
            ctx,
            foreground_root: None,
            translator,
            subagent_baseline: SubagentTotals::default(),
            subagent_raw: SubagentTotals::default(),
            activation_attempted: false,
            pending_session_command: None,
            pending_image_limit: None,
            pending_model_refresh: None,
            last_persist: Ok(()),
            pending_persistence: crate::server::turn::persist::PendingPersistence::default(),
        }
    }

    /// 外层主循环骨架：等 prompt → 准备本轮 → 驱动事件流 → 收尾。
    async fn run(mut self) {
        loop {
            let Some(prompt) = self.wait_for_next_prompt().await else {
                break;
            };
            let Some(mut prepared) = self.prepare_turn(prompt).await else {
                continue;
            };
            match self.drive_turn_stream(&mut prepared).await {
                DriveFlow::Exit => return,
                DriveFlow::SkipTurn => continue,
                DriveFlow::Finished(outcome) => {
                    self.finish_and_drain_deferred(prepared, *outcome).await;
                }
            }
        }
    }

    /// 阶段 1：等待下一个 prompt，期间处理空闲路径的会话命令、subagent 用量与插话。
    async fn wait_for_next_prompt(&mut self) -> Option<TurnPrompt> {
        let Self {
            ctx,
            translator,
            subagent_baseline,
            subagent_raw,
            last_persist,
            pending_persistence,
            ..
        } = self;
        let SessionDriverCtx {
            thread_id,
            channels,
            services,
            runtime,
        } = ctx;
        let DriverChannels {
            prompt_rx,
            session_rx,
            interject_rx,
            in_flight_interjections,
            turn_tx,
            subagent_rx,
            ..
        } = channels;
        let DriverServices {
            hub,
            store,
            status,
            mcp,
            mcp_workdir,
            side_source,
            context_inspector,
            ..
        } = services;
        let DriverRuntime {
            agent,
            provider,
            config,
        } = runtime;
        // 空闲路径:没有 turn 在跑时收到的会话命令,立即执行——此刻改 agent 是安全的。
        // 没有这条路径,空闲 thread 永远读不到 clear / compact(命令会一直躺在 channel 里)。
        //
        // 只在 `select!` 里做 `recv`,把执行放到 `select!` 之外:`apply_session_command`
        // 按值消费并返回 agent,若写进分支体就会与另一分支的 `prompt_rx` 借用冲突。
        loop {
            let turn_prompt = tokio::select! {
                Some(command) = session_rx.recv() => {
                    if let SessionCommand::PauseWriter { reply } = command {
                        if pending_persistence.has_work() { *last_persist = pending_persistence.retry(store, thread_id); }
                        match &*last_persist {
                            Err(error) => { let _ = reply.send(Err(error.clone())); },
                            Ok(()) => {
                                let (control, resume) = tokio::sync::oneshot::channel();
                                if reply.send(Ok(control)).is_ok() && resume.await == Ok(true) { return None; }
                            }
                        }
                        continue;
                    }
                    if pending_persistence.has_work() {
                        *last_persist = pending_persistence.retry(store, thread_id);
                        if let Err(error) = &*last_persist {
                            command.refuse(format!("previous turn is unsaved: {error}"));
                            continue;
                        }
                    }
                    let clearing = matches!(&command, SessionCommand::Clear { .. });
                    let placeholder = agent.rebuild().build();
                    let owned = std::mem::replace(agent, placeholder);
                    let outcome = apply_session_command(
                        owned, command, provider, config, store, thread_id, hub, turn_tx,
                        status, mcp.as_ref(), mcp_workdir,
                        pending_persistence,
                        Some(context_inspector),
                    )
                    .await;
                    *agent = outcome.0;
                    *last_persist = std::mem::replace(last_persist, Ok(())).and(outcome.1);
                    if clearing {
                        // 顺序要紧：先把当前原始汇总钉成基线，再归零 translator。
                        // 不钉的话，下一次 children 推送仍带着 clear 前的量，数字会
                        // 立刻弹回旧值。
                        *subagent_baseline = *subagent_raw;
                        for n in translator.reset_totals() {
                            let _ = write_notification(hub, &n).await;
                        }
                    }
                    // 每个改过父会话来源的入口都要重发布：清空之后的历史为空，
                    // 重发布会让之后的 `/side` 得到明确的 parent_not_started，而不是
                    // 继承清空前的旧内容。
                    if let Some(source) = side_source.as_ref() {
                        source.refresh(agent);
                    }
                    continue;
                }
                // subagent 用量变化：`watch_children` 已把它算好送过来。空闲时也要
                // 处理，否则子任务在 turn 之外收尾时报的量要等到下一轮才显示。
                Ok(()) = subagent_rx.changed() => {
                    *subagent_raw = *subagent_rx.borrow_and_update();
                    let totals = (*subagent_raw).saturating_sub(*subagent_baseline);
                    let notification = translator.set_subagent_totals(totals);
                    let _ = write_notification(hub, &notification).await;
                    continue;
                }
                // 竞态点 A（spec §3.3）：主循环看到 `active_turn_id.is_some()` 后把请求
                // `try_send` 进 `interject_tx`，但 driver 读到它之前本轮已收尾、回到了
                // 这个空闲 `select!`。此刻兜底：
                // * 先归还计数（投递前已 `+1`）——无论后面怎么处理，这条请求到此终结；
                // * 组长投递（`fallback_to_new_turn`）绝不能静默丢：交给主循环按热空闲
                //   路径自动新开一轮；
                // * 用户手动插话仍照旧退回草稿框（`turn/interjectionsReturned`）。
                Some(request) = interject_rx.recv() => {
                    if request.counted {
                        crate::session::release_in_flight(in_flight_interjections);
                    }
                    if request.fallback_to_new_turn {
                        // `.await` 不能省：`mpsc::Sender::send` 是异步的，丢掉这个
                        // Future 就等于什么都没发（消息会静默消失）。
                        let _ = turn_tx
                            .send(TurnEvent::FallbackPrompt {
                                thread_id: thread_id.clone(),
                                text: request.text,
                            })
                            .await;
                    } else {
                        for n in translator.on_event(
                            yi_agent_core::AgentEvent::InterjectionsReturned {
                                items: vec![yi_agent_core::Interjection {
                                    seq: 0,
                                    text: request.display_text,
                                    tag: Some(request.interjection_id),
                                }],
                            },
                        ) {
                            let _ = write_notification(hub, &n).await;
                        }
                    }
                    continue;
                }
                maybe_prompt = prompt_rx.recv() => maybe_prompt,
            };
            return turn_prompt;
        }
    }

    /// 阶段 2：准备本轮（未落盘拦截、reattacher、激活、委派状态、blocks、checkpoint、
    /// 标题、MCP 重载、skills 刷新）。返回 `None` 表示跳过本轮回到外层等待。
    async fn prepare_turn(&mut self, prompt: TurnPrompt) -> Option<PreparedTurn> {
        let Self {
            ctx,
            foreground_root,
            translator,
            activation_attempted,
            last_persist,
            pending_persistence,
            ..
        } = self;
        let SessionDriverCtx {
            thread_id,
            channels,
            services,
            runtime,
        } = ctx;
        let DriverChannels {
            interrupt_rx,
            turn_tx,
            ..
        } = channels;
        let DriverServices {
            hub,
            catalog,
            store,
            status,
            mcp,
            mcp_workdir,
            side_source,
            reattacher,
            active_ledger,
            extra_session_env,
            persistent_mode,
            title_model_source,
            ..
        } = services;
        let DriverRuntime {
            agent,
            provider,
            config,
        } = runtime;
        let TurnPrompt {
            turn_id,
            prompt,
            mut activate,
            attachments: turn_attachments,
            image_blocks,
            image_refs,
            display_text,
            links: turn_links,
            quotes: turn_quotes,
            started_at: turn_started_at,
            started_instant: turn_started_instant,
            recovery,
        } = prompt;
        if pending_persistence.has_work() {
            *last_persist = pending_persistence.retry(store, thread_id);
            if let Err(error) = &*last_persist {
                let _ = write_notification(
                    hub,
                    &Notification::Error {
                        message: format!(
                            "Previous turn is unsaved: {error}; repair storage before retrying"
                        ),
                    },
                )
                .await;
                let _ = write_notification(
                    hub,
                    &Notification::TurnCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        status: crate::protocol::TurnStatus::Failed,
                        error: Some(error.clone()),
                        completed_at: None,
                        // 上一轮落盘失败的收口不属于本次计时范围。
                        started_at: None,
                        duration_ms: None,
                    },
                )
                .await;
                let _ = update_status(hub, status, thread_id, ThreadStatus::Idle).await;
                let _ = turn_tx.send(finished_event(thread_id, &turn_id)).await;
                // 本轮没能开跑就被拒：账本里若还残留此会话的条目（例如上一轮
                // 崩溃留下的），一并清掉，避免下次启动被误判为可续跑。
                if let Some(ledger) = active_ledger.as_ref() {
                    ledger.remove(thread_id);
                }
                return None;
            }
        }
        // Activation is attempted once per thread *per success*, not once per thread.
        //
        // Marking it attempted before knowing the outcome is how one startup race
        // became permanent: the desktop shell registers its lease while the sidecar
        // attaches, so the very first conversation of a fresh launch can lose that
        // race, and a driver that had recorded "tried" would then keep its `None`
        // root -- no delegation tools -- for the whole life of the process. Later
        // turns now re-arm instead, and the bring-up path already knows how to wait
        // out a peer that is still starting.
        // A conversation whose attach failed when it opened has no root for the
        // rest of the process, so every turn would report the same generic
        // sentence even after the cause (a startup lease race, a daemon still
        // coming up) is long gone. Retry before activating: the retry either
        // yields the root this turn activates through, or records the real reason
        // so the announcement below can say what actually failed.
        //
        // Guarded on both halves being absent. `foreground_root` means a previous
        // turn already attached; `activate` means this turn was handed one at
        // `thread/start`. The reattacher itself is `None` for the drivers that must
        // never do this (`--naked`, bare test drivers), so the guard below is the
        // only place that decides -- and those callers cannot reach it.
        let mut reattach_error: Option<String> = None;
        if foreground_root.is_none()
            && activate.is_none()
            && let Some(reattacher) = reattacher.as_ref()
        {
            let attempt = reattacher.clone();
            // Blocking on purpose, like activation: the attach takes a std mutex and
            // may wait on the daemon, and this is an async task.
            match tokio::task::spawn_blocking(move || attempt.try_attach_root()).await {
                Ok(Ok(root)) => {
                    tracing::info!(
                        %thread_id,
                        "reattached the delegation root of a degraded conversation"
                    );
                    // Assembly never had a root, so this registry has none of the
                    // five tools. Add them now, once, from this conversation's own
                    // policy; later turns keep `foreground_root` and never re-run
                    // this block, so the tool set is not swapped per turn.
                    let mut registry = (*agent.tools()).clone();
                    reattacher.register_attached_root_tools(
                        &mut registry,
                        Arc::clone(&root),
                        yi_agent_subagent::CallerContext::new(agent.session_handle()),
                    );
                    agent.set_tools_for_next_run(Arc::new(registry));
                    activate = Some(root);
                }
                Ok(Err(cause)) => {
                    tracing::warn!(
                        %thread_id,
                        %cause,
                        "delegation root reattach failed; a later turn will retry"
                    );
                    reattach_error = Some(cause);
                }
                Err(error) => {
                    let cause = format!("delegation root reattach task failed: {error}");
                    tracing::warn!(%thread_id, %cause);
                    reattach_error = Some(cause);
                }
            }
        }
        // Pick whichever root has not been activated yet: either the one supplied
        // on this turn (from `pending_activation` or this turn's reattach), or a
        // previously reattached `foreground_root` whose first `activate` call failed.
        // Without the fallback, a reattached thread whose first `activate` fails
        // would never retry because `pending_activation` still holds `None`.
        let activation_target =
            pending_activation_target(*activation_attempted, activate, foreground_root.as_ref());
        // 本轮激活失败的原因。它是 `ready: false` 的唯一诚实来源之一：attach 拿到了
        // root、但激活（探活并写入 objective）失败时，工具仍装着（调用时才报错），
        // 状态必须说清是哪一步没成。
        let mut activation_failure: Option<String> = None;
        if let Some(binding) = activation_target {
            // Kept so every turn after this one can still report activity: the
            // activation happens once per thread, so later prompts carry `None`.
            *foreground_root = Some(Arc::clone(&binding));
            let objective = prompt.clone();
            // 同步调用放到阻塞线程池:driver 是 async 任务,直接调用会占住 executor。
            // `activate` 先探活、必要时重建 runtime,所以即便 daemon 在这轮之前
            // 已经死掉(例如承载它的终端被关掉),这里也能自愈后再激活。
            let outcome = tokio::task::spawn_blocking(move || binding.activate(&objective)).await;
            match outcome {
                Ok(Ok(())) => *activation_attempted = true,
                Ok(Err(cause)) => {
                    tracing::warn!(
                        stage = "activation",
                        %cause,
                        %thread_id,
                        "subagent delegation unavailable for this thread; a later turn will retry"
                    );
                    activation_failure = Some(cause);
                }
                Err(error) => {
                    let cause = format!("delegation root activation task failed: {error}");
                    tracing::warn!(stage = "activation", %cause, %thread_id);
                    activation_failure = Some(cause);
                }
            }
        }
        // 本回合能否委派，只取决于这一轮是否**持有一个已 attach、已激活的 root**。
        //
        // 委派工具是装配期注册的（`register_application_subagent_tools_in_thread`），它们
        // 每次调用都重新解析 root 的实时句柄，所以这里不再有“每回合换一份工具集”
        // 这一步：没有 per-turn secret，也就没有 per-turn 的安装/摘除。
        //
        // `ready` 的判断按“这台对话现在能不能真的派出去”来定：
        //
        // * 激活成功过（`activation_attempted`）→ 有 root、daemon 活着，`ready: true`。
        // * 有 root 但本轮激活失败 → 工具仍装着（调用时才报错），状态带真实原因。
        // * 没有 root → 带本轮 reattach 的真实原因；从未有过 reattacher 的对话
        //   （`--naked`、装配期就没接上的裸 driver）用那句通用说明。
        //
        // 只有**没有 root**时才真的摘工具：那是“显式禁用委派”的形状，留着就等于
        // 给模型一个永远应答不了的 `spawn_agent`。有 root 而激活失败不摘——daemon
        // 下一轮可能就好了，工具自己会把失败原因交给模型。
        // `foreground_root` 只在上面那个激活分支里被赋值（:330），所以一个有 root
        // 的 driver 必然要么激活成功过、要么在本轮记下了激活失败——三者之外的组合
        // 是状态机的 bug，不是运行时的可选路径。debug_assert 让它在测试里立刻暴露，
        // release 构建不受影响。
        debug_assert!(
            foreground_root.is_none() || *activation_attempted || activation_failure.is_some(),
            "a foreground root implies a successful or a recorded-failed activation"
        );
        let delegation_failure = delegation_failure(
            *activation_attempted,
            activation_failure,
            foreground_root.is_some(),
            reattach_error,
        );
        if foreground_root.is_none() {
            let mut stripped = (*agent.tools()).clone();
            for tool in DELEGATION_TOOL_NAMES {
                stripped.remove(tool);
            }
            agent.set_tools_for_next_run(Arc::new(stripped));
        }
        let notification = match delegation_failure {
            None => Notification::DelegationStatusUpdated {
                thread_id: thread_id.clone(),
                turn_id: turn_id.clone(),
                ready: true,
                failure: None,
            },
            Some(reason) => {
                tracing::warn!(
                    code = %crate::server::delegation::UNAVAILABLE,
                    %reason,
                    "delegation unavailable for this turn"
                );
                Notification::DelegationStatusUpdated {
                    thread_id: thread_id.clone(),
                    turn_id: turn_id.clone(),
                    ready: false,
                    failure: Some(crate::server::delegation::unavailable(reason)),
                }
            }
        };
        let _ = write_notification(hub, &notification).await;

        // 本轮累加器:最终 item 与最近一次用量(用于落盘)。
        // `last_usage` 记录的是本轮**最后一次** provider 调用的完整快照
        // (input 来自 `message_start`、output 来自 `message_delta`,由 Translator 合并)。
        let mut completed_items: Vec<crate::protocol::Item> = Vec::new();
        let mut last_usage: Option<crate::thread_store::TurnUsage> = None;
        // 本轮**所有** provider 调用的累加值，落盘供下次启动恢复累计基线。
        let mut turn_usage_total: Option<crate::thread_store::TurnUsage> = None;
        // 气泡正文=用户原话(不含注入的清单);`prompt`(带清单)只送模型。
        let user_prompt = display_text;
        // 本轮附件暂存:落盘时写进开启的 userMessage item。
        let user_attachments = turn_attachments;
        // 本轮图片暂存:落盘时写进开启的 userMessage item 的 `images`。
        // 直接取 `TurnPrompt` 上 `prepare_turn_core` 算好的那一份引用,不再从
        // 内容块里反推元数据:反推就得重新求 `size`,而实时开启项（`start_turn_core`
        // 里的 `opening_user_item`）用的是 prepare 阶段那一份——两处各算各的,
        // 一旦口径不同,同一个图在实时气泡与回放气泡上会显示成两个大小。
        let user_image_refs = image_refs;
        // 本轮行内链接:落盘/checkpoint 时写进开启的 userMessage item 的 `links`。
        let user_links = turn_links;
        // 本轮划词引用：落盘/checkpoint 时写进开启的 userMessage item 的 `quotes`。
        let user_quotes = turn_quotes;
        // 送给模型的内容块:文本(若有)在前,图片在后。
        let mut blocks: Vec<yi_agent_core::ContentBlock> = Vec::new();
        if !prompt.is_empty() {
            blocks.push(yi_agent_core::ContentBlock::Text(prompt.clone()));
        }
        blocks.extend(image_blocks.iter().cloned());
        // 防御:空 blocks 会给模型塞一条没有任何内容的消息。正常路径够不到,
        // 但有一条例外:一条**只有图片**的消息里那张图被丢弃时(上传句柄未知 /
        // 已过期——见 `prepare_turn_core` 的丢弃分支),文本与图片就都空了。
        // 此时这里必须自己兜住,而不是把边界甩给模型。
        if blocks.is_empty() {
            blocks.push(yi_agent_core::ContentBlock::Text(String::new()));
        }
        translator.set_turn(turn_id.clone(), turn_started_at, turn_started_instant);

        // turn 开始就把提问落进 checkpoint：即使这一轮随后立刻崩溃，
        // 至少提问不会丢。本轮用户消息也要进 `messages`：首轮（或 /clear 后首轮）
        // 在首个 ItemCompleted 之前崩溃时，只带 items 的空 messages 会被
        // `restore_for_driver` 判为 InvalidData（items 非空而 messages 为空）。
        let mut initial_messages = agent.session().messages().to_vec();
        initial_messages.push(yi_agent_core::Message {
            role: yi_agent_core::Role::User,
            content: blocks.clone(),
        });
        checkpoint(
            store,
            thread_id,
            build_partial(
                PartialTurnInput {
                    turn_id: &turn_id,
                    user_prompt: &user_prompt,
                    user_attachments: &user_attachments,
                    user_image_refs: &user_image_refs,
                    user_links: &user_links,
                    user_quotes: &user_quotes,
                    started_at: turn_started_at,
                },
                &[],
                initial_messages,
                None,
                None,
            ),
        );

        // 实时运行态账本：本轮已落盘 `.partial.json`，把会话记为 Running，供
        // 进程意外重启后自动续跑。写盘受 `auto_resume_gate` 门控（关闭时 no-op）。
        if let Some(ledger) = active_ledger.as_ref() {
            let now_secs = crate::thread_store::now_millis() / 1000;
            let meta = store.read_meta(thread_id).ok().flatten();
            let (root_turn_id, recovery_attempts) = match recovery.as_ref() {
                Some(r) => (r.root_turn_id.clone(), r.attempt),
                None => (turn_id.clone(), 0),
            };
            ledger.record_running(crate::active_session_ledger::ActiveSessionEntry {
                thread_id: thread_id.clone(),
                cwd: mcp_workdir.to_string_lossy().into_owned(),
                turn_id: turn_id.clone(),
                root_turn_id,
                recovery_attempts,
                status: crate::active_session_ledger::LedgerSessionStatus::Running,
                started_at: now_secs,
                updated_at: now_secs,
                driver_project: meta.as_ref().and_then(|m| m.driver_project.clone()),
                driver_ref: meta.as_ref().and_then(|m| m.driver_ref.clone()),
                extra_session_env: extra_session_env.clone(),
                persistent_mode: persistent_mode.is_enabled(),
            });
        }

        // 用户输入一到就命名会话:不再等本轮跑完。`touch` 仍兼任「是否首次」的
        // 判据——它返回 `true` 只可能是 meta 的 title 刚由 `None` 变成兜底截断值。
        // 生成放到独立 task:driver 是本 thread 唯一的串行执行者,若在这里 await,
        // 标题模型最慢会把用户首字延迟 TITLE_TIMEOUT（30 秒）。
        // 首轮标题生成：默认在用户输入落地时立即并发发起；CES Demo 模式开启时
        // 推迟到本轮主 turn 正常完成并落盘之后再发起（方案 B），避免单并发板卡上
        // 主 turn 与标题请求互相竞争。是否延迟以此刻的开关状态为准（单轮内一旦
        // 决定不再改变），避免同一轮重复触发或漏触发。
        let mut deferred_title_fallback: Option<String> = None;
        if !user_prompt.trim().is_empty() {
            match store.touch(thread_id, Some(&user_prompt)) {
                Ok(true) => {
                    let fallback = crate::thread_store::title_from(&user_prompt);
                    if crate::feature_gates::is_process_ces_demo_enabled() {
                        deferred_title_fallback = Some(fallback);
                    } else {
                        tokio::spawn(generate_title_for_first_input(
                            thread_id.clone(),
                            user_prompt.clone(),
                            fallback,
                            Arc::clone(provider),
                            config.clone(),
                            title_model_source.clone(),
                            Arc::clone(store),
                            Arc::clone(hub),
                        ));
                    }
                }
                Ok(false) => {}
                Err(e) => eprintln!("[app-server] failed to update meta for {thread_id}: {e}"),
            }
        }

        // 每轮开跑前检查 `.yi-agent/mcp.json` 是否被改过(用户在别的窗口编辑、
        // 或 `mcp/set` 刚写过盘)。只探测变化的 server,缓存命中则秒过。
        //
        // 第二个条件是**必须**的:`mcp_reload` 工具在**本轮内**就自己调过
        // `reload()`,把 `last_seen` 指纹推进到最新值。于是下一轮这里
        // `needs_reload` 返回 false,而 agent 的 registry 仍是旧的(工具在自己
        // 执行期间加不进本轮工具表),新工具永远注册不进来。只看「磁盘变没变」
        // 是个会被自己骗过的代理指标,必须再比一次「registry 与快照是否一致」。
        if let Some(mcp) = mcp.as_ref()
            && (mcp.needs_reload(mcp_workdir, yi_agent_mcp::now_unix())
                || mcp.needs_registry_refresh(&agent.tools()))
        {
            // 只读盘重载:快照若已是最新(上面的第二种情形),`reload` 会逐条
            // 走缓存短路,不会重新探测,也不产生进程。
            //
            // 探测慢 server(首次 `npx` 拉包最坏可达 55s)期间用户点 Stop 不能干等:
            // 同时监听 `interrupt_rx`,匹配当前 turn 就放弃 reload、按 Cancelled 收尾。
            let reload = mcp.reload(mcp_workdir, yi_agent_mcp::now_unix());
            tokio::pin!(reload);
            let report = loop {
                tokio::select! {
                    report = &mut reload => break report,
                    Some(target) = interrupt_rx.recv() => {
                        if target != turn_id {
                            // 上一轮残留的信号:忽略,继续等 reload。
                            continue;
                        }
                        // 本轮尚未开跑:丢掉 reload future(子进程随 rmcp 的 Drop 回收),
                        // 直接广播 `turn/completed(interrupted)` 并正常落盘收尾,不等探测。
                        for n in translator.on_event(yi_agent_core::AgentEvent::Cancelled) {
                            if let crate::protocol::Notification::ItemCompleted { item, .. } = &n {
                                record_completed_item(&mut completed_items, item.clone());
                            }
                            let _ = write_notification(hub, &n).await;
                        }
                        let turn_completed_at = match translator.completed_at() {
                            0 => crate::thread_store::now_millis(),
                            at => at,
                        };
                        *last_persist = persist_and_finish_turn(
                            thread_id,
                            Some(&turn_id),
                            turn_completed_at,
                            turn_started_at,
                            translator.duration_ms(),
                            Some(&user_prompt),
                            &user_attachments,
                            &user_image_refs,
                            &user_links,
                            user_quotes.as_slice(),
                            agent,
                            std::mem::take(&mut completed_items),
                            last_usage.take(),
                            turn_usage_total.take(),
                            store,
                            hub,
                            turn_tx,
                            status,
                            pending_persistence,
                            active_ledger.as_deref(),
                        )
                        .await;
                        if let Some(source) = side_source.as_ref() {
                            source.refresh(agent);
                        }
                        return None;
                    }
                }
            };
            for s in &report.servers {
                if let Some(err) = &s.error {
                    tracing::warn!(server = %s.name, error = %err, "MCP reload probe failed");
                }
            }
            let mut refreshed = (*agent.tools()).clone();
            mcp.refresh_registry(&mut refreshed);
            // The inherited handles (provider, session, permission, live bindings)
            // carry over through `Agent::rebuild`; only the registry changes.
            let next_agent = agent.rebuild().tools(Arc::new(refreshed)).build();
            *agent = next_agent;
            // 每轮 MCP 刷新会重建 agent；权威 `config` 句柄必须跟上，否则之后
            // 由 `config` 出发的路径仍会看到旧配置。
            *config = agent.config().clone();
            tracing::info!("MCP registry refreshed for this turn");
            // 重建换了 provider 对象与工具集，来源必须整组替换：读侧不能看到
            // 「新 provider + 旧 config」。
            if let Some(source) = side_source.as_ref() {
                source.refresh(agent);
            }
        }

        // 每轮开跑前刷新 skills catalog:skills 热重载,让本轮看到最新的
        // system prompt(catalog 未变时输出逐字节相同,不破坏 prompt cache)。
        if let Some(handle) = catalog.as_ref()
            && let Some(new_prompt) = handle.current_system_prompt()
        {
            agent.set_system_prompt(Some(new_prompt));
            // prompt 是旁支要继承的一部分。skills 热重载改了它，就必须让之后
            // 打开的旁支看到新值，否则同一个父会话前后两个旁支会拿到不同口径
            // 的 prompt 而没有任何标记。
            if let Some(source) = side_source.as_ref() {
                source.refresh(agent);
            }
        }

        Some(PreparedTurn {
            turn_id,
            user_prompt,
            user_attachments,
            user_image_refs,
            user_links,
            user_quotes,
            blocks,
            completed_items,
            last_usage,
            turn_usage_total,
            deferred_title_fallback,
            turn_started_at,
            turn_started_instant,
        })
    }

    /// 阶段 3：启动本轮事件流并驱动内层 `select!`（审批、delta、checkpoint、subagent、
    /// interrupt、interject、session_rx），直到流结束或需要退出/跳过收尾。
    async fn drive_turn_stream(&mut self, prepared: &mut PreparedTurn) -> DriveFlow {
        let Self {
            ctx,
            translator,
            subagent_baseline,
            subagent_raw,
            pending_session_command,
            pending_image_limit,
            pending_model_refresh,
            last_persist,
            pending_persistence,
            ..
        } = self;
        let SessionDriverCtx {
            thread_id,
            channels,
            services,
            runtime,
        } = ctx;
        let DriverChannels {
            interrupt_rx,
            interject_rx,
            in_flight_interjections,
            session_rx,
            turn_tx,
            decision_tx,
            subagent_rx,
            ..
        } = channels;
        let DriverServices {
            hub,
            client,
            pending,
            permission_timeout,
            approval_policy,
            perm_seq,
            store,
            status,
            active_ledger,
            ..
        } = services;
        let DriverRuntime { agent, .. } = runtime;
        let PreparedTurn {
            turn_id,
            user_prompt,
            user_attachments,
            user_image_refs,
            user_links,
            user_quotes,
            blocks,
            completed_items,
            last_usage,
            turn_usage_total,
            turn_started_at,
            turn_started_instant,
            ..
        } = prepared;
        // Tracked, not plain: the plain API detaches the run's real task, so a turn
        // that ended would leave the loop unjoined and "the execution stopped" would
        // be a claim rather than an observation.
        let tracked = agent.run_tracked_blocks(std::mem::take(blocks)).await;
        // The control owns the run's task tree: dropping it cancels the run. It has
        // to live until this turn's stream is drained, so it is bound here even
        // though a turn no longer has an execution row to retire.
        let mut _run_control = None;
        let mut stream = match tracked {
            Ok(run) => {
                _run_control = Some(run.control);
                run.events
            }
            Err(e) => {
                // run() 本身失败:翻译成 Error → turn/completed(failed)。
                for n in translator.on_event(yi_agent_core::AgentEvent::Error(e)) {
                    let _ = write_notification(hub, &n).await;
                }
                // A startup failure still owns a user input. Persist it through the
                // same retryable path rather than permanently poisoning the barrier.
                let failed_at = match translator.completed_at() {
                    0 => crate::thread_store::now_millis(),
                    at => at,
                };
                *last_persist = persist_and_finish_turn(
                    thread_id,
                    Some(turn_id),
                    failed_at,
                    *turn_started_at,
                    translator.duration_ms(),
                    Some(user_prompt),
                    user_attachments,
                    user_image_refs,
                    user_links,
                    user_quotes,
                    agent,
                    std::mem::take(completed_items),
                    last_usage.take(),
                    turn_usage_total.take(),
                    store,
                    hub,
                    turn_tx,
                    status,
                    pending_persistence,
                    active_ledger.as_deref(),
                )
                .await;
                // Same for delegation. `run_tracked_blocks` failed, so there is no
                // control to join -- and that is exactly the honest evidence: the
                // execution never started, so its tools cannot be running. Reporting
                // `tools_stopped` from a real observation (the manager's list) still
                return DriveFlow::SkipTurn;
            }
        };

        // 必须在 run() 之后捕获:run() 内部会重建 cancel token。
        let cancel_token = agent.cancel_token();
        // 同一次 run 的投递句柄;run() 结束即失效,下一轮重新取。
        let inbox = agent.inbox_handle();
        let mut cancel_sent = false;
        // 逐字流合并器（仅在本轮驱动内有效）。当存在订阅者时，`item/delta`
        // 先按 thread 攒批，再由 100ms tick 或非 delta 屏障刷出；无订阅者时
        // 走原来的直发路径，字节不变。
        let mut coalescer = DeltaCoalescer::default();
        let mut delta_tick = tokio::time::interval(Duration::from_millis(100));
        delta_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // checkpoint 去抖：item finalize 只标脏，由 500ms tick 合并成一次写盘，
        // 避免长 turn 里每个 item 都同步写一次。
        let mut checkpoint_tick = tokio::time::interval(Duration::from_millis(500));
        checkpoint_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut checkpoint_dirty = false;
        // 本轮已进入 `inbox`、且要求「未消费就降级新开」的插话 tag（spec §3.3 竞态点 C）。
        // 收到 `InterjectionAccepted` 时移除；收到 `InterjectionsReturned` 时命中即降级。
        let mut fallback_tags: HashSet<String> = HashSet::new();
        // 本轮已 `+1` 且尚未归还的受计数插话 tag。任何终结路径都从这里移除并
        // `release_in_flight`：被消耗（`InterjectionAccepted`）、被退回
        // （`InterjectionsReturned`）、或流异常提前结束（收尾兜底）。
        // `CountedInFlight` 自带 Drop
        // 兜底：内层 `select!` 有几处「写帧失败 / 客户端断连」直接 `return`，
        // 不经过正常收尾 drain；离开作用域时把仍未归还的 tag 逐个 release，
        // 保证计数器永不泄漏。正常收尾会先 `drain_all()`，届时 guard 内已空，
        // 不会重复归还。
        let mut counted = CountedInFlight::new(Arc::clone(in_flight_interjections));
        // 本轮未能消费的降级插话文本，待 `persist_and_finish_turn` 发出 `Finished`
        // 之后统一以 `TurnEvent::FallbackPrompt` 交回主循环开新轮。
        let mut pending_fallbacks: Vec<String> = Vec::new();
        // 实时预览台：本轮内暂存「待记步」状态，turn 结束随作用域自然丢弃。
        //
        // 在 `ToolCall` 到达时把基线 precedes-mutation 地抓好并记下；`ToolResult`
        // 成功时再落盘。`ToolCall` 先于执行、`ToolResult` 在其后，故用同一个
        // batched 工具事件流即可确定「改前 / 改后」，无需另开通道。
        let mut preview_pending = PreviewPending::default();
        // 开关每轮现读一次；关着时整段钩子短路，零磁盘副作用。
        let preview_active = store.preview_enabled();
        let preview_storage_root = crate::server::instance_home_dir();
        // 本轮主 turn 是否以 `TurnStatus::Completed` 正常收尾。CES Demo 延迟的
        // 首轮重命名只在正常完成时触发；启动失败 / Failed / Interrupted 一律跳过。
        let mut turn_completed_normally = false;
        // 本轮是否已经发出过任何终结事件（`Done` / `Error` / `Cancelled` 对应的
        // `TurnCompleted`，状态不限）。流提前关闭但一个终结事件都没发时，收尾兜底
        // 要补发一条 Failed，避免客户端 `turnActive` 永久卡在运行态、未读口径也
        // 丢掉这次回合结束。任何状态都置位，避免对已终结的轮次重复补发。
        let mut saw_terminal_event = false;

        loop {
            tokio::select! {
                ev = stream.next() => {
                    match ev {
                        Some(yi_agent_core::AgentEvent::PermissionRequest {
                            request_id, tool_name, tool_input, prefix_suggestion, kind,
                        }) => {
                            let perm_id = format!("perm-{}", perm_seq.fetch_add(1, Ordering::SeqCst));
                            let (dtx, mut drx) = oneshot::channel::<Decision>();

                            let reverse = ReverseRequest {
                                jsonrpc: JSONRPC_VERSION,
                                id: perm_id.clone(),
                                method: "item/toolCall/requestApproval",
                                params: json!({
                                    "thread_id": thread_id.as_str(),
                                    "turn_id": turn_id.as_str(),
                                    "request_id": request_id,
                                    "tool_name": tool_name,
                                    "tool_input": tool_input,
                                    "prefix_suggestion": prefix_suggestion,
                                    "kind": kind,
                                }),
                            };
                            let frame = match serde_json::to_value(&reverse) {
                                Ok(frame) => frame,
                                Err(e) => {
                                    tracing::error!("failed to serialize reverse request: {e}");
                                    // 序列化失败即放弃本轮:无回复可回填。
                                    let _ = turn_tx.send(finished_event(thread_id, turn_id)).await;
                                    // 本轮就此结束：turn-start 写的 checkpoint 必须清掉，
                                    // 否则盘上留一条已结束 turn 的残留，重启后 resume 会
                                    // 把最后这一轮误标为 interrupted。与其它 clear 站点同款：
                                    // 尽力删，失败只记 stderr，绝不影响收尾。
                                    if let Err(e) = store.clear_partial(thread_id) {
                                        eprintln!("[app-server] failed to clear turn checkpoint ({thread_id}): {e}");
                                    }
                                    // 本轮已被放弃：账本条目一并移除，避免重启后被误续跑。
                                    if let Some(ledger) = active_ledger.as_ref() {
                                        ledger.remove(thread_id);
                                    }
                                    return DriveFlow::Exit;
                                }
                            };
                            // 反向审批请求**广播**给所有客户端(spec §4.4;Tier 1
                            // 决策 5:审批先到先得)。发起 turn 的是共享的
                            // app-server,等待决定的设备可能不止一台——每台都要
                            // 看到弹窗,谁先答谁生效,其余设备靠随后的
                            // `item/toolCall/approvalResolved` 广播关掉弹窗。
                            //
                            // 断连语义:不再用 `try_send`。这一帧既是**唯一**能让
                            // 用户看到弹窗的载体，也是本轮的阻塞点：丢了它，服务
                            // 端照样把状态推到 `AwaitingApproval`（那条走
                            // `write_notification` → `broadcast_await`，不会丢），
                            // 于是侧栏亮起黄点、而弹窗永远不会出现，只能等
                            // `PERMISSION_TIMEOUT` 超时按 Deny 自愈。桌面端是
                            // `Feed::All` 且从不订阅，逐字流能把 256 格队列瞬间灌满
                            // （bash 每 4 KiB 一帧），所以这条丢帧路径在真实使用中
                            // 一定会踩到——与 bug-list 314 号 `turn/completed` 被丢
                            // 是同一根因。
                            //
                            // 因此与状态帧同档：走带背压的 `broadcast_await`，队列
                            // 满时等出口泵抽干而不是丢掉当前帧。代价是 driver 会在这里
                            // 短暂等待，这是**正确**的——它本来就要停下来等用户决定。
                            //
                            // 只推给"订阅了该 thread"的客户端 + 全收的客户端（桌面）：
                            // 没打开这个会话的手机不该被它的审批打断。
                            //
                            // 先登记、后广播：应答可能紧随其后（重连客户端看到重放
                            // 就立刻作答），`pending` 里还没有这一条时，应答会被
                            // `route_client_response` 当成过期回复丢掉。`thread_id`
                            // 与原始 `frame` 一并存下，供重连重放（spec §4.2.2）。
                            pending.lock().await.insert(
                                perm_id.clone(),
                                PendingApproval {
                                    tx: dtx,
                                    thread_id: thread_id.clone(),
                                    frame: frame.clone(),
                                },
                            );
                            let _ = hub.broadcast_await(Some(thread_id), frame).await;
                            // 「发起客户端断开即中止」只属于既有传输（stdio / ws）。
                            // 常驻 UDS 模式（`PersistUntilResolved`）刻意跳过这一支：
                            // 0 客户端时回合必须停在 `AwaitingApproval` 等重连
                            // （spec §4.1），由重放 + 用户作答继续。
                            if *approval_policy
                                == ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout
                                && !hub.is_connected(client)
                            {
                                // 发起客户端已断开:与旧语义一致(写失败即收尾)。
                                pending.lock().await.remove(&perm_id);
                                // 断连不等于本轮可以静默消失：仍在线的其它订阅者
                                // 需要一条带原因的 interrupted `turn/completed`，
                                // 否则它们永远停在运行态、前端 `turnActive` 无人清除。
                                let completed_at = match translator.completed_at() {
                                    0 => crate::thread_store::now_millis(),
                                    at => at,
                                };
                                // 与正常收尾同源：优先单调时钟，回退饱和墙钟减法
                                //（spec §3.2.3）；本轮没走到终结算，translator
                                // 的 duration_ms 还是 None，不能直接照搬。
                                let duration_ms = translator.duration_ms().or_else(|| {
                                    (*turn_started_instant)
                                        .map(|i| i.elapsed().as_millis() as u64)
                                        .or_else(|| {
                                            (*turn_started_at).map(|s| {
                                                completed_at.saturating_sub(s).max(0) as u64
                                            })
                                        })
                                });
                                let interrupted = Notification::TurnCompleted {
                                    thread_id: thread_id.clone(),
                                    turn_id: turn_id.clone(),
                                    status: TurnStatus::Interrupted,
                                    error: Some(
                                        "Turn interrupted: client disconnected while awaiting approval"
                                            .to_string(),
                                    ),
                                    completed_at: Some(completed_at),
                                    started_at: *turn_started_at,
                                    duration_ms,
                                };
                                // 状态机帧必须可靠送达：队列满时等出口泵抽干，
                                // 不走可丢的 fire-and-forget。
                                let _ = write_notification_await(hub, &interrupted).await;
                                // 推进未读完成水位，让列表排序口径闭环；
                                // 失败只记 stderr，不阻断清理。
                                if let Err(e) = store.mark_turn_completed(thread_id, completed_at)
                                {
                                    eprintln!(
                                        "[app-server] failed to record turn completion watermark ({thread_id}): {e}"
                                    );
                                }
                                // 客户端断连即放弃本轮:无回复可回填。
                                let _ = turn_tx.send(finished_event(thread_id, turn_id)).await;
                                // 本轮就此结束（客户端断连，不是崩溃）：清掉 checkpoint，
                                // 否则重启后会把这一轮误报为 interrupted。与其它站点同款。
                                if let Err(e) = store.clear_partial(thread_id) {
                                    eprintln!("[app-server] failed to clear turn checkpoint ({thread_id}): {e}");
                                }
                                // 客户端断连即放弃本轮：账本条目一并移除，重启后不续跑。
                                if let Some(ledger) = active_ledger.as_ref() {
                                    ledger.remove(thread_id);
                                }
                                return DriveFlow::Exit;
                            }
                            // 反向请求已写出:进入等待审批状态。
                            let _ = update_status(
                                hub,
                                status,
                                thread_id,
                                ThreadStatus::AwaitingApproval,
                            )
                            .await;
                            if let Some(ledger) = active_ledger.as_ref() {
                                ledger.update_status(
                                    thread_id,
                                    crate::active_session_ledger::LedgerSessionStatus::AwaitingApproval,
                                    crate::thread_store::now_millis() / 1000,
                                );
                            }

                            // 等客户端决定;超时或中断按 Deny 处理。只接受针对当前 turn 的中断,
                            // 其它 turn 的残留信号忽略后继续等待(deadline 不重置)。
                            //
                            // 常驻 UDS 模式（`PersistUntilResolved`）不设超时：5 分钟
                            // 自动拒绝会把「用户关掉桌面、几小时后回来」的回合误杀
                            // （spec §4.1）。该策略下超时分支被 select! 守卫关闭（等价
                            // 于把它换成 `std::future::pending()`），只响应 `drx` 与
                            // `interrupt_rx`；服务端关停由 driver 的取消路径收尾。
                            let timeout = tokio::time::sleep(*permission_timeout);
                            tokio::pin!(timeout);
                            let decision = loop {
                                tokio::select! {
                                    d = &mut drx => break d.unwrap_or(Decision::Deny),
                                    _ = &mut timeout,
                                        if *approval_policy
                                            == ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout => {
                                        pending.lock().await.remove(&perm_id);
                                        break Decision::Deny;
                                    }
                                    Some(target) = interrupt_rx.recv() => {
                                        // 只接受针对当前 turn 的中断;重复/陈旧的信号依旧排空,
                                        // 避免连续点击 Stop 把容量 8 的通道填满。
                                        if target == *turn_id && !cancel_sent {
                                            cancel_sent = true;
                                            cancel_token.cancel();
                                            pending.lock().await.remove(&perm_id);
                                            break Decision::Deny;
                                        }
                                    }
                                }
                            };

                            // 决定已到(或超时/中断按 Deny):恢复为 Running,
                            // 继续消费本轮 stream。
                            let _ = update_status(hub, status, thread_id, ThreadStatus::Running)
                                .await;
                            if let Some(ledger) = active_ledger.as_ref() {
                                ledger.update_status(
                                    thread_id,
                                    crate::active_session_ledger::LedgerSessionStatus::Running,
                                    crate::thread_store::now_millis() / 1000,
                                );
                            }

                            if let Some(tx) = decision_tx.as_ref() {
                                let _ = tx.send((request_id, decision)).await;
                            }
                        }
                        Some(e) => {
                            // 实时预览台：只做旁观，绝不消费事件。顺序上必须先于
                            // translator —— `ToolCall` 时文件尚未落盘，基线仍是「改前」。
                            if preview_active {
                                observe_preview_event(
                                    &e,
                                    &mut preview_pending,
                                    store,
                                    thread_id,
                                    turn_id,
                                    &preview_storage_root,
                                    hub,
                                )
                                .await;
                            }

                            // 竞态点 C（spec §3.3）：这批插话事件既决定计数归还，
                            // 也决定未消费的组长插话要不要降级新开。必须在交给
                            // translator 之前分流，否则用户会看到本不该有的
                            // `turn/interjectionsReturned`。
                            let e = match e {
                                yi_agent_core::AgentEvent::InterjectionAccepted {
                                    seq,
                                    text,
                                    tag,
                                } => {
                                    if let Some(t) = tag.as_deref() {
                                        // 已进入本轮上下文：不再需要降级。
                                        fallback_tags.remove(t);
                                        // 受计数的那条到此终结，归还槽位（仅一次）。
                                        counted.consume(t);
                                    }
                                    Some(yi_agent_core::AgentEvent::InterjectionAccepted {
                                        seq,
                                        text,
                                        tag,
                                    })
                                }
                                yi_agent_core::AgentEvent::InterjectionsReturned { items } => {
                                    // 逐条分流：受计数的归还；组长插话降级新开；其余
                                    // （用户手动插话）照旧退回前端草稿框。
                                    let mut user_returned = Vec::new();
                                    for mut item in items {
                                        let tag = item.tag.clone();
                                        let mut display_text = None;
                                        if let Some(t) = tag.as_deref() {
                                            counted.consume(t);
                                            // 这条插话不会以 `InterjectionAccepted`
                                            // 回显，元数据随之作废；但退回客户端前要用
                                            // 它把 core 回带的重写文本恢复成用户原话，
                                            // 否则草稿框里会出现 `[@x](url)` Markdown。
                                            if let Some((display, _links)) =
                                                translator.clear_interjection_meta(t)
                                            {
                                                display_text = Some(display);
                                            }
                                        }
                                        if let Some(display) = display_text {
                                            item.text = display;
                                        }
                                        let falls_back = tag
                                            .as_deref()
                                            .is_some_and(|t| fallback_tags.remove(t));
                                        if falls_back {
                                            pending_fallbacks.push(item.text);
                                        } else {
                                            user_returned.push(item);
                                        }
                                    }
                                    // 全是组长插话时**不**转发：否则会凭空产生一条
                                    // 空的 `turn/interjectionsReturned`（spec §3.3）。
                                    (!user_returned.is_empty()).then_some(
                                        yi_agent_core::AgentEvent::InterjectionsReturned {
                                            items: user_returned,
                                        },
                                    )
                                }
                                other => Some(other),
                            };
                            let mut notifications = Vec::new();
                            if let Some(event) = e {
                                notifications.extend(translator.on_event(event));
                            }
                            for n in notifications {
                                if let crate::protocol::Notification::TurnCompleted { status, .. } = &n
                                {
                                    saw_terminal_event = true;
                                    if matches!(status, crate::protocol::TurnStatus::Completed) {
                                        turn_completed_normally = true;
                                    }
                                }
                                if let crate::protocol::Notification::ItemCompleted { item, .. } = &n {
                                    record_completed_item(completed_items, item.clone());
                                    checkpoint_dirty = true;
                                }
                                // 用量通知携带本轮累积快照(见 Translator::on_event),最后一条即落盘用的完整用量。
                                if let crate::protocol::Notification::TokenUsage {
                                    model,
                                    input_tokens,
                                    output_tokens,
                                    cache_creation_input_tokens,
                                    cache_read_input_tokens,
                                    prompt_total_tokens,
                                    ..
                                } = &n
                                {
                                    *last_usage = Some(crate::thread_store::TurnUsage {
                                        model: model.clone(),
                                        input_tokens: *input_tokens,
                                        output_tokens: *output_tokens,
                                        cache_creation_input_tokens: *cache_creation_input_tokens,
                                        cache_read_input_tokens: *cache_read_input_tokens,
                                        prompt_total_tokens: Some(*prompt_total_tokens),
                                    });
                                    // 同一条通知里带着translator 算好的累计量：本轮值随时
                                    // 刷新，turn 收尾时取最后一次（= 全部调用之和）。
                                    let totals = translator.turn_totals();
                                    *turn_usage_total = Some(crate::thread_store::TurnUsage {
                                        model: model.clone(),
                                        input_tokens: saturate_u32(totals.input_tokens),
                                        output_tokens: saturate_u32(totals.output_tokens),
                                        cache_creation_input_tokens: saturate_u32(
                                            totals.cache_creation_input_tokens,
                                        ),
                                        cache_read_input_tokens: saturate_u32(
                                            totals.cache_read_input_tokens,
                                        ),
                                        // 累计行不是单次请求口径，不写派生值。
                                        prompt_total_tokens: None,
                                    });
                                }
                                // 逐字流：仅当存在订阅者时合并；否则走原来的直发。
                                // **屏障**：任何**非 delta** 通知到达时，先刷它所属 thread
                                // 的待发 delta，保证「先吐字、再标记这项完成」的顺序不变。
                                // 缺这道屏障时，某 item 的 `item/completed` 会**越过**自己
                                // 那条尚未刷出的 delta 先发出：客户端先按 id 整条替换成
                                // 完整文本，随后迟到的 delta 又被就地追加一遍，尾部于是
                                // 重复。注释与实现必须同时成立，这里补上被漏掉的分支。
                                let mut to_send: Vec<Notification> = Vec::new();
                                match &n {
                                    Notification::ItemDelta { thread_id: t, item_id, delta }
                                        if hub.has_subscribed_clients() =>
                                    {
                                        for (pid, text) in coalescer.push(t, item_id, delta) {
                                            to_send.push(Notification::ItemDelta {
                                                thread_id: t.clone(),
                                                item_id: pid,
                                                delta: text,
                                            });
                                        }
                                    }
                                    _ => {
                                        // 非 delta 通知：先刷**它自己 thread** 的待发
                                        // delta（若有），再发这条通知。无订阅者时
                                        // 缓冲恒空，这里是 no-op、字节不变。
                                        if let Some(t) = n.thread_key()
                                        && let Some((pid, text)) = coalescer.take(t) {
                                            to_send.push(Notification::ItemDelta {
                                                thread_id: t.to_string(),
                                                item_id: pid,
                                                delta: text,
                                            });
                                        }
                                        to_send.push(n.clone());
                                    }
                                }
                                for out in to_send {
                                    if write_notification(hub, &out).await.is_err() {
                                        // 写帧失败即放弃本轮（保留账本条目，见
                                        // `abandon_turn_on_write_failure`）。
                                        abandon_turn_on_write_failure(
                                            store,
                                            thread_id,
                                            turn_id,
                                            turn_tx,
                                            active_ledger.as_deref(),
                                        )
                                        .await;
                                        return DriveFlow::Exit;
                                    }
                                }
                            }
                        }
                        None => {
                            // 流结束：把该 thread 攒下的逐字流刷出，避免丢尾
                            // （最后一个 tick 之后、流结束之前可能仍有待发 delta）。
                            if let Some((pid, text)) = coalescer.take(thread_id) {
                                let _ = write_notification(
                                    hub,
                                    &Notification::ItemDelta {
                                        thread_id: thread_id.clone(),
                                        item_id: pid,
                                        delta: text,
                                    },
                                )
                                .await;
                            }
                            break;
                        }
                    }
                }
                _ = delta_tick.tick() => {
                    // 100ms 兜底刷出：即便没有后续非 delta 通知，攒下的逐字流
                    // 也必须按时送达。
                    for (t, (pid, text)) in coalescer.take_all() {
                        let _ = write_notification(
                            hub,
                            &Notification::ItemDelta {
                                thread_id: t,
                                item_id: pid,
                                delta: text,
                            },
                        )
                        .await;
                    }
                }
                _ = checkpoint_tick.tick(), if checkpoint_dirty => {
                    checkpoint(
                        store,
                        thread_id,
                        build_partial(
                            PartialTurnInput {
                                turn_id,
                                user_prompt,
                                user_attachments,
                                user_image_refs,
                                user_links,
                                user_quotes,
                                started_at: *turn_started_at,
                            },
                            completed_items,
                            agent.session().messages().to_vec(),
                            last_usage.clone(),
                            turn_usage_total.clone(),
                        ),
                    );
                    checkpoint_dirty = false;
                }
                // subagent 用量在 turn 进行中变了：立刻推一条，让数字随子任务
                // 每次 provider 调用增长（这正是不落盘、走实时通道的理由）。
                Ok(()) = subagent_rx.changed() => {
                    *subagent_raw = *subagent_rx.borrow_and_update();
                    let totals = (*subagent_raw).saturating_sub(*subagent_baseline);
                    let notification = translator.set_subagent_totals(totals);
                    if write_notification(hub, &notification).await.is_err() {
                        // 写帧失败即放弃本轮（保留账本条目，见
                        // `abandon_turn_on_write_failure`）。
                        abandon_turn_on_write_failure(
                            store,
                            thread_id,
                            turn_id,
                            turn_tx,
                            active_ledger.as_deref(),
                        )
                        .await;
                        return DriveFlow::Exit;
                    }
                }
                Some(target) = interrupt_rx.recv() => {
                    // 只接受针对当前 turn 的中断;重复/陈旧的信号排空后忽略(不重复
                    // cancel),避免连续点击 Stop 把容量 8 的通道填满。
                    if target == *turn_id && !cancel_sent {
                        cancel_sent = true;
                        cancel_token.cancel();
                    }
                    // 继续消费 stream,直到 run loop 发 Cancelled 并结束。
                }
                Some(request) = interject_rx.recv() => {
                    // 只并入这条请求所指的 turn;上一轮的残留请求（竞态点 B，
                    // spec §3.3）不能落进错误的上下文。
                    let matches_turn = request.turn_id == *turn_id;
                    let accepted = matches_turn
                        && inbox
                            .as_ref()
                            .is_some_and(|handle| {
                                handle
                                    .interject(request.text.clone(), Some(request.interjection_id.clone()))
                                    .is_ok()
                            });
                    if accepted {
                        // 已进 `inbox`：记下 tag，等后续 `InterjectionAccepted`
                        // （被消耗）或 `InterjectionsReturned`（本轮提前结束）决定
                        // 归还计数与是否降级。core 的 `InterjectionAccepted`
                        // 只带送模型的 `text`，回显要用的原话与链接在这里登记。
                        translator.set_interjection_meta(
                            &request.interjection_id,
                            request.display_text.clone(),
                            request.links.clone(),
                        );
                        if request.fallback_to_new_turn {
                            fallback_tags.insert(request.interjection_id.clone());
                        }
                        if request.counted {
                            counted.track(request.interjection_id);
                        }
                        // 持久模式：插话已并入 inbox，立刻唤醒正在 `sleep` 的工具
                        //（spec §3.3.2）。controller 与本 driver 的 agent 同源，
                        // 没开持久模式时没有任何睡眠者，这是零开销。
                        if let Some(controller) = agent.config().persistent_mode.as_ref() {
                            controller.notify_sleep_wake();
                        }
                    } else {
                        // 未能并入(非当前 turn / 无句柄 / inbox 满):这条请求到此
                        // 终结，先归还计数。
                        if request.counted {
                            crate::session::release_in_flight(in_flight_interjections);
                        }
                        if request.fallback_to_new_turn {
                            // 组长投递：绝不退回草稿框，交给主循环开新轮。
                            pending_fallbacks.push(request.text);
                        } else {
                            // 用户手动插话：照旧还回客户端，让它恢复输入。
                            for n in translator.on_event(
                                yi_agent_core::AgentEvent::InterjectionsReturned {
                                    items: vec![yi_agent_core::Interjection {
                                        seq: 0,
                                        text: request.display_text,
                                        tag: Some(request.interjection_id),
                                    }],
                                },
                            ) {
                                let _ = write_notification(hub, &n).await;
                            }
                        }
                    }
                }
                Some(command) = session_rx.recv() => {
                    // 探测投递的上限先进自己的槽：它没有回执、也不该和用户的命令
                    // 争那唯一的暂存位置。后到的覆盖先到的，只保留最新值。
                    // 模型热刷新同理走自己的槽，绝不占用户的槽位。
                    if let SessionCommand::HotRefreshModel {
                        effective,
                        model_ref,
                        preserve_session_effort,
                    } = command
                    {
                        *pending_model_refresh = Some((effective, model_ref, preserve_session_effort));
                    } else if let SessionCommand::HotApplyImageLimit { max_images } = command {
                        *pending_image_limit = Some(max_images);
                    } else if pending_session_command.is_some() {
                        match command {
                            SessionCommand::Clear { reply } => {
                                let _ = reply.send(Err("另有一个会话命令待执行".into()));
                            }
                            SessionCommand::Compact { reply } => {
                                let _ = reply.send(CompactOutcome::Failed(
                                    "另有一个会话命令待执行".into(),
                                ));
                            }
                            SessionCommand::SetModel { reply, .. } => {
                                let _ = reply.send(Err("另有一个会话命令待执行".into()));
                            }
                            SessionCommand::SetReasoningEffort { reply, .. } => {
                                let _ = reply.send(Err("另有一个会话命令待执行".into()));
                            }
                            SessionCommand::SetPreserveThinking { reply, .. } => {
                                let _ = reply.send(Err("另有一个会话命令待执行".into()));
                            }
                            SessionCommand::PauseWriter { reply } => {
                                let _ = reply.send(Err("writer is still busy; retry later".into()));
                            }
                            SessionCommand::ReloadMcp { reply } => {
                                let _ = reply.send(Err("另有一个会话命令待执行".into()));
                            }
                            // 已在上面单独接走，进不到这里；列出来只为 match 完整。
                            SessionCommand::HotApplyImageLimit { .. } => {}
                            SessionCommand::HotRefreshModel { .. } => {}
                        }
                    } else {
                        *pending_session_command = Some(command);
                    }
                }
            }
        }

        DriveFlow::Finished(Box::new(DriveOutcome {
            counted,
            pending_fallbacks,
            preview_pending,
            turn_completed_normally,
            saw_terminal_event,
            _run_control,
        }))
    }

    /// 阶段 4：收尾（补发缺失终结事件、落盘、延迟标题、清空预览暂存、归还 in-flight、
    /// 排空延迟命令、`side_source.refresh`）。
    async fn finish_and_drain_deferred(&mut self, prepared: PreparedTurn, outcome: DriveOutcome) {
        let Self {
            ctx,
            translator,
            pending_session_command,
            pending_image_limit,
            pending_model_refresh,
            last_persist,
            pending_persistence,
            ..
        } = self;
        let SessionDriverCtx {
            thread_id,
            channels,
            services,
            runtime,
        } = ctx;
        let DriverChannels { turn_tx, .. } = channels;
        let DriverServices {
            hub,
            store,
            status,
            mcp,
            mcp_workdir,
            side_source,
            context_inspector,
            active_ledger,
            title_model_source,
            ..
        } = services;
        let DriverRuntime {
            agent,
            provider,
            config,
        } = runtime;
        let PreparedTurn {
            turn_id,
            user_prompt,
            user_attachments,
            user_image_refs,
            user_links,
            user_quotes,
            mut completed_items,
            mut last_usage,
            mut turn_usage_total,
            mut deferred_title_fallback,
            turn_started_at,
            ..
        } = prepared;
        let DriveOutcome {
            mut counted,
            mut pending_fallbacks,
            mut preview_pending,
            turn_completed_normally,
            saw_terminal_event,
            _run_control,
        } = outcome;
        // 流在本轮未发出任何终结事件的情况下关闭（例如 agent loop 任务异常
        // 终止）：补发一条 Failed 的 `TurnCompleted`，否则客户端 `turnActive`
        // 永远停在运行态，这次回合结束也不会进未读口径。`saw_terminal_event`
        // 覆盖三种状态，已正常/失败/中断收尾的轮次不会重复补发。
        if !saw_terminal_event {
            let err = yi_agent_core::AgentError::Internal(
                "agent loop ended unexpectedly without a terminal event".into(),
            );
            for n in translator.on_event(yi_agent_core::AgentEvent::Error(err)) {
                if let crate::protocol::Notification::ItemCompleted { item, .. } = &n {
                    record_completed_item(&mut completed_items, item.clone());
                }
                let _ = write_notification(hub, &n).await;
            }
        }

        // 先保存本轮结果，再执行任何暂存命令。
        // 与已广播的 `turn/completed.completed_at` 同源；若本轮没有走终结事件
        // （流意外结束时 `translator` 没来得及定时刻），在这里补一个，以免这次
        // 回合结束在未读口径里凭空消失。
        let turn_completed_at = match translator.completed_at() {
            0 => crate::thread_store::now_millis(),
            at => at,
        };
        *last_persist = persist_and_finish_turn(
            thread_id,
            Some(&turn_id),
            turn_completed_at,
            turn_started_at,
            // 与广播出去的 `turn/completed.duration_ms` 严格同源（spec §3.2.3）。
            translator.duration_ms(),
            Some(&user_prompt),
            &user_attachments,
            &user_image_refs,
            &user_links,
            user_quotes.as_slice(),
            agent,
            std::mem::take(&mut completed_items),
            last_usage.take(),
            turn_usage_total.take(),
            store,
            hub,
            turn_tx,
            status,
            pending_persistence,
            active_ledger.as_deref(),
        )
        .await;

        // CES Demo 模式：本轮已正常完成并落盘（`TurnEvent::Finished` 已发出），
        // 此刻再异步发起首轮会话重命名，主 turn 与标题请求零并发。
        if turn_completed_normally && let Some(fallback) = deferred_title_fallback.take() {
            tokio::spawn(generate_title_for_first_input(
                thread_id.clone(),
                user_prompt.clone(),
                fallback,
                Arc::clone(provider),
                config.clone(),
                title_model_source.clone(),
                Arc::clone(store),
                Arc::clone(hub),
            ));
        }

        // 本轮已落盘：预览暂存表随之清空。
        //
        // 注意表的真实作用域就是**本轮**（在本轮循环体内声明，turn 结束即随作用域
        // 丢弃），所以下面两行是防御性重置，而不是跨轮清理：取消 / 断连 / 提前
        // `return` 这几条路径不会走到各自的逐条 `remove`，若将来这张表被挪到
        // 跨轮存活，残留的 bash 前快照就会被下一轮的 diff 误用。显式清空把这一
        // 隐患钉死，成本为零。
        preview_pending.write_edit.clear();
        preview_pending.bash.clear();

        // 此刻本轮已经保存。凡未在 stream 事件里结算的受计数插话到此终结：
        // 正常路径下 `InterjectionAccepted` / `InterjectionsReturned` 已把它们
        // 移出，这里通常为空；流异常中断时它兜住剩余 tag，保证计数不泄漏。
        // `persist_and_finish_turn` 已同步发出 `Finished`，`turn_tx` 是 FIFO，
        // 因此下面的 `FallbackPrompt` 一定排在 `Finished` 之后，主循环会先
        // 回到 Idle 再被要求新开一轮。
        counted.drain_all();
        for text in pending_fallbacks.drain(..) {
            let _ = turn_tx
                .send(TurnEvent::FallbackPrompt {
                    thread_id: thread_id.clone(),
                    text,
                })
                .await;
        }

        // 暂存命令可以安全地变更上下文了。
        //
        // 顺序：先模型热刷新（配置变更驱动的后台热生效，无回执），再探测的上限，
        // 最后是用户命令。三者都是纯配置改动、不影响历史，且必须在本轮落盘之后
        // （否则正在跑的这轮会被改写语义）。用户命令若也在排队，最后执行并以它
        // 为准——用户的选择永远覆盖后台值。
        if let Some((effective, model_ref, preserve_session_effort)) = pending_model_refresh.take()
            && last_persist.is_ok()
        {
            let placeholder = agent.rebuild().build();
            let owned = std::mem::replace(agent, placeholder);
            let (next_agent, applied) = apply_session_command(
                owned,
                SessionCommand::HotRefreshModel {
                    effective,
                    model_ref,
                    preserve_session_effort,
                },
                provider,
                config,
                store,
                thread_id,
                hub,
                turn_tx,
                status,
                mcp.as_ref(),
                mcp_workdir,
                pending_persistence,
                Some(context_inspector),
            )
            .await;
            *agent = next_agent;
            *last_persist = std::mem::replace(last_persist, Ok(())).and(applied);
        }
        if let Some(max_images) = pending_image_limit.take()
            && last_persist.is_ok()
        {
            let placeholder = agent.rebuild().build();
            let owned = std::mem::replace(agent, placeholder);
            let (next_agent, applied) = apply_session_command(
                owned,
                SessionCommand::HotApplyImageLimit { max_images },
                provider,
                config,
                store,
                thread_id,
                hub,
                turn_tx,
                status,
                mcp.as_ref(),
                mcp_workdir,
                pending_persistence,
                Some(context_inspector),
            )
            .await;
            *agent = next_agent;
            *last_persist = std::mem::replace(last_persist, Ok(())).and(applied);
        }
        if let Some(command) = pending_session_command.take() {
            if let Err(error) = &*last_persist {
                command.refuse(format!("turn could not be saved: {error}"));
                return;
            }
            let clearing = matches!(&command, SessionCommand::Clear { .. });
            let placeholder = agent.rebuild().build();
            let owned = std::mem::replace(agent, placeholder);
            let outcome = apply_session_command(
                owned,
                command,
                provider,
                config,
                store,
                thread_id,
                hub,
                turn_tx,
                status,
                mcp.as_ref(),
                mcp_workdir,
                pending_persistence,
                Some(context_inspector),
            )
            .await;
            *agent = outcome.0;
            *last_persist = std::mem::replace(last_persist, Ok(())).and(outcome.1);
            if clearing {
                for n in translator.reset_totals() {
                    let _ = write_notification(hub, &n).await;
                }
            }
            // 与空闲路径同一规则：清空/压缩都换了父会话的可继承历史，来源必须
            // 整组重发布，之后打开的旁支才是当前状态。
            if let Some(source) = side_source.as_ref() {
                source.refresh(agent);
            }
            return;
        }

        // 本轮已经进了父会话的历史。下一次 `/side` 必须看到它——这不是「父变了
        // 所以作废旧旁支」，而是「父有了新内容所以新旁支要包含它」。已打开的旁支
        // 早已按快照冻结，不会因为这次发布而变。
        if let Some(source) = side_source.as_ref() {
            source.refresh(agent);
        }
    }
}

/// The five tools a root agent delegates through. Named here so "delegation is
/// explicitly disabled" can strip exactly them instead of a guessed prefix.
const DELEGATION_TOOL_NAMES: [&str; 5] = [
    "spawn_agent",
    "send_message",
    "wait_agent",
    "inspect_agent",
    "cancel_agent",
];

/// Why this turn cannot delegate, or `None` when it can.
///
/// Pure, and separated out so the three cases that matter are asserted directly
/// instead of inferred from the driver's control flow:
///
/// * an activated root is ready, whatever a later retry reported;
/// * a root whose activation failed this turn reports *that* cause (the daemon was
///   there, the objective could not be written);
/// * no root at all reports the real reattach cause, falling back to the generic
///   sentence only for a conversation that never had a way to ask.
fn delegation_failure(
    activation_attempted: bool,
    activation_failure: Option<String>,
    has_root: bool,
    reattach_error: Option<String>,
) -> Option<String> {
    if activation_attempted {
        return None;
    }
    if let Some(cause) = activation_failure {
        return Some(cause);
    }
    if has_root {
        // A root exists and was activated on an earlier turn, so this turn has
        // nothing left to prove.
        return None;
    }
    Some(reattach_error.unwrap_or_else(|| "this conversation has no delegation root".to_string()))
}

/// 跟踪「已 `+1` 但尚未归还」的插话 tag，并在 drop 时兜底归还。
///
/// driver 的内层事件循环有几处「写帧失败 / 客户端断连」直接 `return`，正常收尾
/// 的 `drain_all()` 到不了。guard 让这些早退也安全：离开作用域时把残留 tag 逐个
/// `release_in_flight`。正常收尾先 `drain_all()` 清空，drop 时无残留，不会重复归还。
struct CountedInFlight {
    tags: HashSet<String>,
    counter: Arc<AtomicUsize>,
}

impl CountedInFlight {
    fn new(counter: Arc<AtomicUsize>) -> Self {
        Self {
            tags: HashSet::new(),
            counter,
        }
    }

    /// 记下一条尚未终结的受计数插话。
    fn track(&mut self, tag: String) {
        self.tags.insert(tag);
    }

    /// 该 tag 已终结：归还槽位。重复调用是幂等的（第二次 `remove` 为 `false`）。
    fn consume(&mut self, tag: &str) {
        if self.tags.remove(tag) {
            crate::session::release_in_flight(&self.counter);
        }
    }

    /// 归还所有残留并清空（正常收尾用）。
    fn drain_all(&mut self) {
        for _ in self.tags.drain() {
            crate::session::release_in_flight(&self.counter);
        }
    }
}

impl Drop for CountedInFlight {
    fn drop(&mut self) {
        self.drain_all();
    }
}

/// Decides which root (if any) needs `activate()` on this turn.
///
/// A thread that opened normally keeps its root in `pending_activation`, so every
/// turn passes `Some(root)` until `activation_attempted` turns `true`. A degraded
/// thread that recovered via `DelegationReattacher` has `None` in
/// `pending_activation`, so after the first turn stores the reattached root in
/// `foreground_root`, later turns receive `activate = None`. Falling back to
/// `foreground_root` keeps activation retries working for both paths alike.
fn pending_activation_target(
    activation_attempted: bool,
    activate: Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
    foreground_root: Option<&Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
) -> Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>> {
    if activation_attempted {
        return None;
    }
    activate.or_else(|| foreground_root.cloned())
}

/// 实时预览台：为一次落盘生成一句人读摘要（`更新 src/scene/Stadium.ts`）。
fn preview_summary_for(rel: &std::path::Path) -> String {
    format!("更新 {}", rel.to_string_lossy().replace('\\', "/"))
}

/// 将已完成的 item 记入本轮落盘列表。
///
/// 若 `item` 是 `Item::Thinking`，向前跳过末尾连续的 `Item::AgentMessage`
/// （这些是当前 LLM step 中因 `ToolCallStart` 提前落盘的过渡正文），将其插入
/// 它们之前；遇到任何非 `AgentMessage` 项（如前一步已完成的 `ToolCall`、
/// `UserMessage`、`Interjection` 或已有 `Thinking`）即停下，确保绝不跨 step。
pub(crate) fn record_completed_item(
    completed_items: &mut Vec<crate::protocol::Item>,
    item: crate::protocol::Item,
) {
    if matches!(item, crate::protocol::Item::Thinking { .. }) {
        let mut insert_at = completed_items.len();
        while insert_at > 0
            && matches!(
                completed_items[insert_at - 1],
                crate::protocol::Item::AgentMessage { .. }
            )
        {
            insert_at -= 1;
        }
        completed_items.insert(insert_at, item);
    } else {
        completed_items.push(item);
    }
}

/// 本轮内待记步的预览状态。
///
/// `write`/`edit` 在 `ToolCall` 时就知道自己要改哪个文件，所以只存一个路径；
/// `bash` 事先不知道会改什么，只能在执行前扫一遍工作区元数据（外加预算内的
/// 基线内容预缓存），执行后再扫一遍做 diff。两张表都以 tool-call id 为键，
/// 在对应 `ToolResult` 到达时取出。
#[derive(Default)]
struct PreviewPending {
    /// `write`/`edit`：`ToolCall` 时登记的工作区相对路径。
    write_edit: HashMap<String, std::path::PathBuf>,
    /// `bash`：`ToolCall` 时抓的「执行前」工作区快照。
    bash: HashMap<String, crate::preview_snapshot::BashScanBefore>,
}

/// 实时预览台旁观钩子：只借用 `&AgentEvent`，绝不消费或截断事件流。
///
/// - `ToolCall`（`write`/`edit`）：在落盘前抓「改前」基线并登记 `preview_pending`；
/// - `ToolCall`（`bash`）：执行前扫一遍工作区，登记为 `preview_pending.bash`；
/// - `ToolResult`：两条路径各自结算——`write`/`edit` 无论成败都先移除待记项，
///   仅在 `!result.is_error` 时 `record_step`；`bash` 同样先移除快照，失败则
///   不录制，成功则 diff 后补录一步。两段互不影响，任一方未命中都不早退；
/// - 其它事件：no-op。
async fn observe_preview_event(
    event: &yi_agent_core::AgentEvent,
    preview_pending: &mut PreviewPending,
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    turn_id: &str,
    preview_storage_root: &std::path::Path,
    hub: &Arc<crate::broadcast::Broadcaster>,
) {
    match event {
        yi_agent_core::AgentEvent::ToolCall { id, name, input }
            if matches!(name.as_str(), "write" | "edit") =>
        {
            if let Some(path) = input.get("path").and_then(|v| v.as_str()) {
                let rel = std::path::PathBuf::from(path);
                let store_handle = store.preview_store(thread_id, preview_storage_root);
                // 抓基线要读原文件并原子写 manifest，是同步磁盘 I/O；放在 async
                // worker 上会卡住整轮事件流（spec §3.7）。
                let rel_for_capture = rel.clone();
                match tokio::task::spawn_blocking(move || {
                    store_handle.capture_baseline_if_needed(&rel_for_capture)
                })
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        tracing::warn!(%thread_id, %err, "preview baseline capture failed");
                    }
                    Err(err) => {
                        tracing::warn!(%thread_id, %err, "preview baseline capture task failed");
                    }
                }
                preview_pending.write_edit.insert(id.clone(), rel);
            }
        }
        yi_agent_core::AgentEvent::ToolCall { id, name, .. } if name == "bash" => {
            let store_handle = store.preview_store(thread_id, preview_storage_root);
            // 读 manifest 同样走互斥锁 + 磁盘，必须和扫描一起留在阻塞线程里：
            // `workspace_root()` 只是取字段，但 `tracked_files()` 会加载
            // `manifest.json`，在 async worker 上同步做就是又一次卡线程。
            match tokio::task::spawn_blocking(move || {
                let workspace_root = store_handle.workspace_root().to_path_buf();
                // 已入账的文件已有基线，扫描器不必再预缓存它们的内容。
                let tracked = store_handle.tracked_files().unwrap_or_default();
                crate::preview_snapshot::scan_workspace_before(&workspace_root, &tracked)
            })
            .await
            {
                Ok(crate::preview_snapshot::ScanOutcome::Ready(before)) => {
                    preview_pending.bash.insert(id.clone(), before);
                }
                Ok(crate::preview_snapshot::ScanOutcome::Truncated) => {
                    tracing::debug!(
                        %thread_id,
                        "preview bash scan skipped: workspace exceeds file limit"
                    );
                }
                Err(err) => {
                    tracing::warn!(%thread_id, %err, "preview bash before-scan task failed");
                }
            }
        }
        yi_agent_core::AgentEvent::ToolResult { id, result } => {
            // write/edit 与 bash 各自独立结算：一边没命中不能挡住另一边。
            // 失败也要清掉待记项，避免本轮内无用条目堆积。
            if let Some(rel) = preview_pending.write_edit.remove(id)
                && !result.is_error
            {
                let store_handle = store.preview_store(thread_id, preview_storage_root);
                // 摘要统一用工作区相对路径：工具入参常是绝对路径，直接落进
                // `更新 /abs/path/...` 会与 bash 摘要风格割裂（spec §3.9）。
                // 相对化与落盘都要读/写 manifest，故连同摘要一起在阻塞线程里算。
                let turn_id_owned = turn_id.to_string();
                let outcome = tokio::task::spawn_blocking(move || {
                    let display = store_handle.display_rel_path(&rel);
                    let summary = preview_summary_for(std::path::Path::new(&display));
                    store_handle.record_step(
                        Some(turn_id_owned),
                        std::slice::from_ref(&rel),
                        summary,
                    )
                })
                .await;
                match outcome {
                    Ok(Ok(record)) => {
                        // 通知必须在 await 之后发：闭包里没有 `hub` 的所有权，
                        // 也不该在阻塞线程里做 async 写。
                        let _ = write_notification(
                            hub,
                            &Notification::PreviewSnapshotAdded {
                                thread_id: thread_id.to_string(),
                                step: record.into(),
                            },
                        )
                        .await;
                    }
                    Ok(Err(err)) => {
                        tracing::warn!(%thread_id, %err, "preview record_step failed");
                    }
                    Err(err) => {
                        tracing::warn!(%thread_id, %err, "preview record_step task failed");
                    }
                }
            }

            if let Some(before) = preview_pending.bash.remove(id) {
                // 命令失败时磁盘可能已被改了一半；既然结果不可信，就不进时间轴。
                if !result.is_error {
                    record_bash_step(store, thread_id, turn_id, preview_storage_root, before, hub)
                        .await;
                } else {
                    tracing::debug!(
                        %thread_id,
                        call_id = %id,
                        "preview bash step skipped: command failed"
                    );
                }
            }
        }
        _ => {}
    }
}

/// 把一次成功的 `bash` 调用前后差异记成一步。
///
/// 所有跳过条件都只 `debug!` 并安静返回：预览是旁观功能，永远不该让 turn 失败。
async fn record_bash_step(
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    turn_id: &str,
    preview_storage_root: &std::path::Path,
    before: crate::preview_snapshot::BashScanBefore,
    hub: &Arc<crate::broadcast::Broadcaster>,
) {
    let store_handle = store.preview_store(thread_id, preview_storage_root);
    let workspace_root = store_handle.workspace_root().to_path_buf();
    let diff = match tokio::task::spawn_blocking(move || {
        crate::preview_snapshot::diff_workspace_after(&workspace_root, &before)
    })
    .await
    {
        Ok(crate::preview_snapshot::ScanOutcome::Ready(diff)) => diff,
        Ok(crate::preview_snapshot::ScanOutcome::Truncated) => {
            tracing::debug!(
                %thread_id,
                "preview bash step skipped: after-scan exceeds file limit"
            );
            return;
        }
        Err(err) => {
            tracing::warn!(%thread_id, %err, "preview bash after-scan task failed");
            return;
        }
    };
    if diff.changed.is_empty() {
        tracing::debug!(%thread_id, "preview bash step skipped: no workspace change");
        return;
    }
    if diff.changed.len() > crate::preview_snapshot::MAX_BASH_STEP_FILES {
        tracing::debug!(
            %thread_id,
            changed = diff.changed.len(),
            "preview bash step skipped: too many changed files"
        );
        return;
    }
    let summary = crate::preview_snapshot::summarize_bash_changes(&diff.changed);
    // 录制本身就是一串同步磁盘 I/O：抢互斥锁、读写 `manifest.json`、落基线文件、
    // 清空 `steps/<n>/`，再读入最多 `MAX_BASH_STEP_FILES` 个文件（单个上限
    // 2 MiB）。和上面的 diff 一样必须离开 async worker，否则会连带拖住共享
    // 同一个 runtime 的其它任务。
    let record_store = Arc::clone(&store_handle);
    let record_turn_id = turn_id.to_string();
    let changed = diff.changed;
    let hints = diff.hints;
    let unavailable = diff.unprecached_modified;
    let recorded = tokio::task::spawn_blocking(move || {
        record_store.record_step_with_hints(
            Some(record_turn_id),
            &changed,
            &hints,
            &unavailable,
            summary,
        )
    })
    .await;
    let record = match recorded {
        Ok(Ok(record)) => record,
        Ok(Err(err)) => {
            tracing::warn!(%thread_id, %err, "preview bash record_step failed");
            return;
        }
        Err(err) => {
            tracing::warn!(%thread_id, %err, "preview bash record_step task failed");
            return;
        }
    };
    let _ = write_notification(
        hub,
        &Notification::PreviewSnapshotAdded {
            thread_id: thread_id.to_string(),
            step: record.into(),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A turn whose root is attached and activated announces `ready: true`.
    ///
    /// This is the contract the desktop client branches on, and it is now a fact
    /// about the root rather than about a per-turn secret: there is no turn to
    /// prepare, so "can this conversation delegate" is answered by the root alone.
    #[test]
    fn an_activated_root_is_ready() {
        assert_eq!(delegation_failure(true, None, true, None), None);
        // A later retry that failed must not downgrade a conversation that already
        // activated: the root it holds is the same one.
        assert_eq!(
            delegation_failure(true, Some("stale retry".into()), true, None),
            None
        );
    }

    /// No root is not ready, and the reason is the real one rather than a filler.
    ///
    /// `"this conversation has no delegation root"` is only the truth for a driver
    /// that has no root *and no way to ask for one* (`--naked`, a bare test
    /// driver). A conversation whose reattach just failed must say what failed.
    #[test]
    fn a_missing_root_reports_the_real_cause() {
        assert_eq!(
            delegation_failure(
                false,
                None,
                false,
                Some("subagent runtime unavailable: gone".into())
            ),
            Some("subagent runtime unavailable: gone".to_string())
        );
        assert_eq!(
            delegation_failure(false, None, false, None),
            Some("this conversation has no delegation root".to_string())
        );
    }

    /// A root that could not be activated this turn is not ready, and says which
    /// stage failed -- the daemon was reachable, the objective was not written.
    #[test]
    fn a_root_that_failed_to_activate_reports_the_activation_cause() {
        assert_eq!(
            delegation_failure(
                false,
                Some("daemon rejected the conversation activation".into()),
                true,
                None
            ),
            Some("daemon rejected the conversation activation".to_string())
        );
    }

    /// A root that was activated on an earlier turn stays ready on later turns,
    /// where `activate` is `None` because activation is once per thread.
    #[test]
    fn an_already_activated_root_is_ready_on_later_turns() {
        assert_eq!(delegation_failure(false, None, true, None), None);
    }

    #[test]
    fn pending_activation_target_retries_reattached_root_when_first_activate_failed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = yi_agent_subagent::thread_root::ThreadRoot::new(
            yi_agent_subagent::binding::RuntimeBinding::fixed(
                yi_agent_subagent::binding::RuntimeHandle {
                    socket_path: dir.path().join("daemon.sock"),
                    workspace_root: dir.path().to_path_buf(),
                    session_id: "sess".to_string(),
                    task_id: "task".to_string(),
                    capability: "cap".to_string(),
                },
            ),
            "thread-1",
            dir.path().to_path_buf(),
            Vec::new(),
        );

        // Turn 1 (reattached): `activate` is Some, `foreground_root` is None.
        let turn1 = pending_activation_target(false, Some(Arc::clone(&root)), None);
        assert!(turn1.is_some(), "reattached turn must activate its root");

        // Turn 2 after turn 1's `activate()` failed: `pending_activation` still
        // holds None so `activate` is None, while `foreground_root` holds the
        // reattached root and `activation_attempted` is still false.
        let turn2 = pending_activation_target(false, None, Some(&root));
        assert!(
            turn2.is_some(),
            "a reattached root whose first activate failed must retry on the next turn"
        );

        // Once activation succeeds, neither `activate` nor `foreground_root` re-runs it.
        let turn3 = pending_activation_target(true, Some(Arc::clone(&root)), Some(&root));
        assert!(
            turn3.is_none(),
            "an already-activated thread must not re-run activate"
        );
    }
}

#[cfg(test)]
mod thinking_order_tests {
    use super::record_completed_item;
    use crate::protocol::{Item, ToolStatus};

    fn agent_msg(id: &str, text: &str) -> Item {
        Item::AgentMessage {
            id: id.into(),
            text: text.into(),
        }
    }

    fn thinking(id: &str, text: &str) -> Item {
        Item::Thinking {
            id: id.into(),
            text: text.into(),
            redacted: false,
        }
    }

    fn tool_call(id: &str) -> Item {
        Item::ToolCall {
            id: id.into(),
            call_id: format!("call-{id}"),
            name: "read".into(),
            input: serde_json::json!({}),
            status: ToolStatus::Completed,
            result: Some("ok".into()),
            images: Vec::new(),
            truncated: false,
            generating_tokens: None,
        }
    }

    fn ids(items: &[Item]) -> Vec<&str> {
        items
            .iter()
            .map(|it| match it {
                Item::AgentMessage { id, .. }
                | Item::Thinking { id, .. }
                | Item::ToolCall { id, .. }
                | Item::UserInterjection { id, .. }
                | Item::UserMessage { id, .. } => id.as_str(),
            })
            .collect()
    }

    #[test]
    fn late_thinking_moves_before_current_step_agent_message() {
        let mut items = Vec::new();
        record_completed_item(&mut items, agent_msg("a1", "reading files"));
        record_completed_item(&mut items, thinking("th1", "plan"));
        record_completed_item(&mut items, tool_call("t1"));
        assert_eq!(ids(&items), vec!["th1", "a1", "t1"]);
    }

    #[test]
    fn late_thinking_does_not_cross_previous_step_tool_call() {
        let mut items = Vec::new();
        record_completed_item(&mut items, thinking("th1", "step 1"));
        record_completed_item(&mut items, agent_msg("a1", "calling read"));
        record_completed_item(&mut items, tool_call("t1"));
        record_completed_item(&mut items, agent_msg("a2", "calling grep"));
        record_completed_item(&mut items, thinking("th2", "step 2"));
        record_completed_item(&mut items, tool_call("t2"));
        assert_eq!(ids(&items), vec!["th1", "a1", "t1", "th2", "a2", "t2"]);
    }

    #[test]
    fn multiple_late_thinking_blocks_preserve_relative_order() {
        let mut items = Vec::new();
        record_completed_item(&mut items, thinking("th1a", "first"));
        record_completed_item(&mut items, agent_msg("a1", "reply"));
        record_completed_item(&mut items, thinking("th1b", "second"));
        assert_eq!(ids(&items), vec!["th1a", "th1b", "a1"]);
    }

    #[test]
    fn late_thinking_does_not_cross_interjection() {
        let mut items = Vec::new();
        record_completed_item(
            &mut items,
            Item::UserInterjection {
                id: "ij1".into(),
                text: "wait".into(),
                attachments: Vec::new(),
                images: Vec::new(),
                links: Vec::new(),
                quotes: Vec::new(),
            },
        );
        record_completed_item(&mut items, agent_msg("a1", "sure"));
        record_completed_item(&mut items, thinking("th1", "adjusting"));
        assert_eq!(ids(&items), vec!["ij1", "th1", "a1"]);
    }
}
