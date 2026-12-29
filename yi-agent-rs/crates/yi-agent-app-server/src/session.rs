//! thread 级状态:app-server 内存中的 thread 会话。

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::{mpsc, oneshot};

use crate::protocol::ThreadStatus;

/// 服务端发出的带背压插话（如 `lead_send_message`）在途上限，对齐
/// `yi_agent_core::Inbox::CAPACITY`。
pub(crate) const INTERJECTION_IN_FLIGHT_CAP: usize = 16;

/// 尝试为一条受背压约束的插话预占一个槽位；若已达 `cap` 则返回 `false` 不自增。
///
/// `fetch_update` 在 rustc 1.100 起被标记为 deprecated（重命名为 `try_update`），
/// 而 `try_update` 需要 1.100 才稳定，workspace 声明的 MSRV 是 1.89
/// （`just msrv-check` 会用 1.89 真编一遍）。两者无法同时满足，所以保留
/// `fetch_update` 并就地豁免——这与 `tests/common/live_settings.rs` 里的既有
/// 处理一致。本项目自己的 CI 用 1.98，看不到这条告警，macOS 的发布 runner 是
/// 1.100，`-D warnings` 会在那里把它变成错误。等 MSRV 抬到 1.100 后改
/// `try_update` 并删掉这两个 allow。
pub(crate) fn try_reserve_in_flight(counter: &AtomicUsize, cap: usize) -> bool {
    #[allow(deprecated)]
    counter
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            (cur < cap).then_some(cur + 1)
        })
        .is_ok()
}

/// 归还一个已占用的插话槽位（饱和减法，防止异常路径下溢）。
pub(crate) fn release_in_flight(counter: &AtomicUsize) {
    #[allow(deprecated)]
    let _ = counter.fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
        Some(cur.saturating_sub(1))
    });
}

/// 启动自动续跑投递 turn 时携带的恢复链路上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryContext {
    /// 本次恢复链路的根 turn_id（首次中断前的原始 turn_id）。
    pub root_turn_id: String,
    /// 本次自动续跑是该链路的**第几次**尝试（从 1 开始）。
    pub attempt: u32,
}

/// 一次 turn 的输入(由 driver task 消费)。
///
/// 不用 `Debug`:字段含 `RuntimeBinding`,其内部持有 daemon 句柄与 std `Mutex`,
/// 既不便打印也不应被打印。
pub struct TurnPrompt {
    pub turn_id: String,
    pub prompt: String,
    /// 该 thread 若已 attach 到项目 runtime,则带上它自己的 root,在**首个 turn** 激活。
    ///
    /// 激活是同步 socket 调用,放在 driver 里(而不是请求循环)才不会让一个 thread
    /// 卡住所有 thread 的请求处理;用首个 turn 的真正 prompt 作 objective,因为
    /// objective 会被写进 root 任务。带上 root 而非某个快照,这样激活前能先探活、
    /// 必要时重建 runtime 并重挂本会话的 root。
    pub activate: Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
    /// 本轮用户附加的文档；落盘时写进开启的 `userMessage` item 供回放渲染。
    pub attachments: Vec<crate::protocol::Attachment>,
    /// 本轮的图片块（已编码，含 base64），随 user 消息进模型上下文。
    ///
    /// 与 `attachments` 的区别：文档附件只是清单注入到 `prompt` 文本里，图片是
    /// 真正的内容块（`ContentBlock::Image`），由 driver 用 `run_blocks` 送出去。
    /// 两者可以同时存在。
    pub image_blocks: Vec<yi_agent_core::ContentBlock>,
    /// 本轮图片的元数据（**不含 base64**），供 driver 落盘/checkpoint 时写进
    /// 开启的 `userMessage` item 的 `images`。
    ///
    /// 与 `image_blocks` 是同一份数据的两种视图：块给模型，引用给 wire。这里
    /// 直接带上 `prepare_turn_core` 已经算好的那一份，而不是让 driver 从块里
    /// 反推——反推需要重新求 `size`（读文件 / 量载荷），一旦两处的口径不同，
    /// 实时开启项与落盘项就会对同一个图报出不同的数字。
    pub image_refs: Vec<crate::protocol::ImageRef>,
    /// 气泡与落盘项显示的文本:用户原话,**不含**注入的附件清单。
    ///
    /// `prompt` 是加了清单(送给模型)的那一份;落盘/checkpoint 必须用这一份,
    /// 否则回放里的用户气泡会带上模型才该看到的清单。
    pub display_text: String,
    /// 本轮用户附加的行内链接（UTF-8 字节偏移，相对 `display_text`）。
    ///
    /// 只用于回显与落盘；送给模型的 `prompt` 已由 `rewrite_links_for_prompt`
    /// 按位置改写成 Markdown 链接。
    pub links: Vec<crate::protocol::InlineLink>,
    /// 本轮用户附加的划词引用（含可选批注）。
    ///
    /// 回显在开启项上（`Item::UserMessage.quotes`）并随 `TurnPrompt` 落盘；
    /// 送给模型的 `prompt` 已由 `quotes::prompt_with_quotes` 拼入引用块。
    pub quotes: Vec<crate::protocol::TextQuote>,
    /// 本轮开始时刻（墙钟 epoch 毫秒），供 `turn/completed`、checkpoint 与落盘。
    ///
    /// `None` 表示调用方未提供计时（既有测试路径）；此时下游不发 `started_at` /
    /// `duration_ms`，协议保持可选语义。
    pub started_at: Option<i64>,
    /// 本轮开始的单调时钟，用于防墙钟回拨的耗时计算（spec §3.2.3）。
    pub started_instant: Option<std::time::Instant>,
    /// 启动自动续跑投递本轮时携带的恢复上下文；普通 turn 为 `None`。
    pub recovery: Option<RecoveryContext>,
}

/// 一条中途追加的用户消息,投递给该 thread 的 driver。
#[derive(Debug)]
pub struct InterjectionRequest {
    /// 这条消息要并入的 turn。driver 只接受与当前 turn 匹配的请求。
    pub turn_id: String,
    /// 协议层 item id,在 RPC 入口或服务端投递入口铸好,便于客户端精确对账。
    pub interjection_id: String,
    /// 送进模型的文本（行内链接已按位置重写为 Markdown 链接）。
    pub text: String,
    /// 气泡回显与落盘用的用户原话（不含重写后的 Markdown）。
    pub display_text: String,
    /// 这条插话携带的行内链接（UTF-8 字节偏移，相对 `display_text`）。
    pub links: Vec<crate::protocol::InlineLink>,
    /// 为 `true` 时，若未能并入当前轮（空闲到达 / turn_id 不匹配 / inbox 满 / 本轮
    /// 结束或被取消前未被消耗），不发 `turn/interjectionsReturned`，而是通过
    /// `TurnEvent::FallbackPrompt` 交给主循环自动新开一轮。
    pub fallback_to_new_turn: bool,
    /// 为 `true` 时，调用方在投递前已对 `ThreadSession.in_flight_interjections` 执行
    /// `+1`，driver 在任何终结路径（被消耗 / 未命中 / 退回 / 空闲收到）必须归还 `-1`。
    pub counted: bool,
}

/// 发给 driver 的会话级命令（清空 / 压缩 / 切模型）。
///
/// 必须走 driver 而不是主循环：`Agent::session()` 只返回 `Session` 的 clone，
/// 修改 session 的可变访问权只存在于持有 agent 的 driver 内部。
pub enum SessionCommand {
    /// Pause at the idle boundary. The receiver chooses stop (true) or resume (false).
    /// A dropped acknowledgement or control receiver resumes; it never destroys data.
    PauseWriter {
        reply: oneshot::Sender<Result<oneshot::Sender<bool>, String>>,
    },
    /// 清空该 thread 的上下文，并截断其持久化对话日志。
    Clear {
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// 压缩该 thread 的上下文。
    Compact {
        reply: oneshot::Sender<CompactOutcome>,
    },
    /// 切换该 thread 的会话模型：写路径已完成 meta 更新，这里只负责重建 agent。
    ///
    /// 携带**该会话解析出的完整 cfg**，而不只是 model 串：换模型可能同时换
    /// provider / api_url / api_key，driver 需要它才能构造新 provider。
    SetModel {
        /// 新解析出的 cfg（含 provider/api_url/api_key/model）。
        effective: Box<yi_agent_runtime::config::RuntimeConfig>,
        /// 新选中的显示名（仅用于日志与回执）。
        model_ref: Option<String>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// 切换该 thread 的会话 reasoning effort 覆盖：写路径已完成 meta 更新，
    /// 这里只负责把新档位写进 `AgentConfig.gen_params.reasoning_effort` 并重建 agent。
    ///
    /// 与 [`SessionCommand::SetModel`] 的区别：effort **不**烤进 provider（URL/key
    /// 未变），故复用当前 provider，无需重建。
    SetReasoningEffort {
        /// 新档位；`None` = 清除覆盖（回落条目默认）。
        effort: Option<String>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// 切换该会话的跨轮 CoT 保留。`true` = 保留（默认）。
    ///
    /// 与 `SetReasoningEffort` 同构：provider 不变，只换 `AgentConfig` 后重建
    /// agent。但**多一步**：切到 `false` 时必须先对 session 的消息执行
    /// `strip_thinking`（全剥）并写回，否则已被剥离的凭证会在落盘的 transcript
    /// 里「复活」，与开关语义直接矛盾（spec §4.1 的裁定）。
    SetPreserveThinking {
        preserve: bool,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// 重新从磁盘读取 `.yi-agent/mcp.json`，只探测新增或变化的 server，
    /// 然后用刷新后的工具集重建 agent。
    ///
    /// 由 `mcp/set` 在写盘之后发出：配置已落盘，但正在跑的 thread 手上还是
    /// 旧工具集，不重载就要等下一次进程重启才生效。
    ReloadMcp {
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// 后台探测出新图片张数上限后，让本会话在下一个轮次边界采用它。
    ///
    /// **没有 `reply`**：这条命令由探测任务投递，没有调用方在等结果，也不该
    /// 因为会话正忙而让谁拿到一个永远不会被读取的回执。
    ///
    /// 与 [`SessionCommand::SetReasoningEffort`] 同构：上限不烤进 provider
    /// （URL / key / model 都未变），故复用当前 provider 重建 agent。
    HotApplyImageLimit {
        /// 上游允许的单请求图片张数。
        max_images: u32,
    },
    /// 模型条目在设置里被修改后，让本会话在下一个轮次边界用新条目重建
    /// provider 与 `Agent`。
    ///
    /// **没有 `reply`**：与 [`SessionCommand::HotApplyImageLimit`] 同类，是配置
    /// 变更驱动的尽力而为热生效，不阻塞 `model/upsert` 的响应，也不占
    /// driver 里用户的 `pending_session_command` 单槽位。
    ///
    /// `preserve_session_effort` 为真时保留会话当前的
    /// `gen_params.reasoning_effort`（会话有显式 effort 覆盖）；为假时采用
    /// `effective.reasoning_effort`（跟随条目默认）。
    HotRefreshModel {
        /// 该会话解析出的完整 cfg（含 provider/api_url/api_key/model）。
        effective: Box<yi_agent_runtime::config::RuntimeConfig>,
        /// 生效条目的显示名（仅用于日志）。
        model_ref: Option<String>,
        /// 是否保留会话当前的 reasoning effort 覆盖。
        preserve_session_effort: bool,
    },
}

impl SessionCommand {
    pub(crate) fn refuse(self, error: String) {
        match self {
            Self::Compact { reply } => {
                let _ = reply.send(CompactOutcome::Failed(error));
            }
            Self::PauseWriter { reply } => {
                let _ = reply.send(Err(error));
            }
            Self::Clear { reply }
            | Self::SetModel { reply, .. }
            | Self::SetReasoningEffort { reply, .. }
            | Self::SetPreserveThinking { reply, .. }
            | Self::ReloadMcp { reply } => {
                let _ = reply.send(Err(error));
            }
            // 没有回执可送：静默丢弃。图片上限是尽力而为的改进，落盘失败或
            // 已有命令排队时跳过它，比让探测任务拿一个不存在的回执要好。
            // 模型热刷新同属后台投递，同此语义。
            Self::HotApplyImageLimit { .. } | Self::HotRefreshModel { .. } => {}
        }
    }
}

/// 一次成功压缩前后的消息数与估算 token 数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactStats {
    pub before_messages: usize,
    pub after_messages: usize,
    pub before_tokens: usize,
    pub after_tokens: usize,
}

/// `/compact` 的三种结果。`NotReduced` 是"历史太短、无需压缩"，**不是错误**。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactOutcome {
    Compacted(CompactStats),
    NotReduced,
    Failed(String),
}

/// 每会话的 dev server URL 缓存：`process_id` → 曾探测到的本机地址（最新在前）。
///
/// 写成别名是为了让 `ThreadSession` 的字段类型、`watch_processes` 的参数与各
/// 构造点说的是同一件事：三处共享同一份 `Arc`，不是各自一份 `HashMap`。
pub type DetectedUrls = Arc<Mutex<std::collections::HashMap<String, Vec<String>>>>;

/// app-server 侧的一个 thread。
pub struct ThreadSession {
    pub thread_id: String,
    pub cwd: String,
    pub model: String,
    /// 当前活跃 turn 的 id;无活跃 turn 时为 None。
    pub active_turn_id: Option<String>,
    /// 该线程的运行时自主权开关(与沙箱、权限层共享同一 `Arc`)。
    pub yolo: yi_agent_core::autonomy::YoloSwitch,
    /// 该根会话的持久模式控制器。仅内存态：新会话初始关闭，不随 fork/resume
    /// 继承，也不写 `ThreadStore`；RPC `thread/setPersistentMode` 翻转它。
    pub persistent_mode: yi_agent_core::PersistentModeController,
    /// 该 thread 生效的进程管理器(与它的工具集同行),供 `process/*` 查询。
    pub process_manager: Arc<yi_agent_tools::ProcessManager>,
    /// 该 thread 生效的 MCP 管理器（与 `BuiltAgent.mcp`、driver 共用同一份 `Arc`）。
    ///
    /// `None` = 该会话没有 MCP 管理器（degraded / naked 装配）。
    /// 挂在会话上是为了让会话拆除（退出 / 删除 / 替换）能明确调用
    /// `McpManager::shutdown()`：`McpManager` 没有 `Drop` 清理，单靠释放 `Arc`
    /// 不会关闭已连上的 stdio MCP 子进程。
    pub mcp: Option<Arc<yi_agent_mcp::McpManager>>,
    /// 每个后台进程已探测到的本机 dev server URL（`process_id` → URL 列表，最新在前）。
    ///
    /// 两处共享同一份 `Arc`：`watch_processes` 增量读输出、发现新地址时写入，
    /// `process/list` 读出并合并到响应里。挂在会话上而不是 `ProcessManager` 上，
    /// 是为了让 `yi-agent-tools` 保持与 preview 无关（URL 规则只属于 app-server）。
    ///
    /// 存在的理由是启动横幅会被刷走：`process/list` 只读尾部 64KB，日志一多，
    /// 那次启动打印的 URL 就再也读不出来了。缓存一旦写入不会被后续输出顶掉。
    ///
    /// 进程退出时条目保留（地址仍是该进程曾监听的端口，重新 `process/list` 时
    /// 用户还能看到），只有 `watch_processes` 的增量游标会清掉。
    pub detected_urls: DetectedUrls,
    /// 向该 thread 的 driver task 投递 turn。
    pub(crate) prompt_tx: mpsc::Sender<TurnPrompt>,
    /// 请求中断当前 turn(携带目标 turn id,driver 据此丢弃残留信号)。
    pub(crate) interrupt_tx: mpsc::Sender<String>,
    /// 向该 thread 的 driver 投递中途追加消息(与 prompt_tx/interrupt_tx 同类)。
    pub(crate) interject_tx: mpsc::Sender<InterjectionRequest>,
    /// `lead_send_message` 等服务端受背压插话的在途计数（含 `interject_tx` 缓冲与
    /// `core::Inbox` 未消费项）。达到 `INTERJECTION_IN_FLIGHT_CAP` 时同步拒绝新投递。
    pub in_flight_interjections: Arc<AtomicUsize>,
    /// 会话级命令（清空 / 压缩）的投递端；与 prompt_tx/interrupt_tx 同类。
    pub(crate) session_tx: mpsc::Sender<SessionCommand>,
    /// 该 thread 的 store;driver 与主循环的 rename/delete 共用同一实例,
    /// 以共享 `ThreadStore.meta_lock`(否则并发 touch/rename 会丢更新)。
    pub store: Arc<crate::thread_store::ThreadStore>,
    /// 该 thread 的实时状态。driver 与主循环共享同一句柄：driver 更新并推送
    /// `thread/status/updated`，主循环在 `thread/list(:All)` 里读取。用共享句柄
    /// 而非 `TurnEvent`，避免扰动 `interrupt_and_wait_for_persist` 的收事件循环。
    pub status: Arc<Mutex<ThreadStatus>>,
    /// 该会话 subagent 用量的最新汇总。`watch_children` 写，driver 读。
    ///
    /// 用 `watch` 而非 `mpsc`：只关心最新值，且写端在独立 task 里，
    /// `send_replace` 既不阻塞也不积压。
    pub(crate) subagent_tx: tokio::sync::watch::Sender<crate::protocol::SubagentTotals>,
    /// 本进程作为该 thread writer 的凭据。`Some` 即表示「我在写它」。
    ///
    /// **只在启动 driver 时取**，不覆盖多客户端订阅：同一个 app-server 里桌面
    /// 和手机共享同一 driver，本来就不存在双写。thread 从 `threads` 表移除时
    /// 随 `Arc` drop 自然释放，不额外写清理代码。
    // 字段只为 RAII 持有：值一旦 drop，flock 就释放。没有读取方是设计如此。
    #[allow(dead_code)]
    pub(crate) writer_lock: Option<Arc<crate::thread_store::ThreadWriterLock>>,
    /// 本会话作为**父**会话对外发布的旁问来源。
    ///
    /// 纯 RAII 字段，与 `writer_lock` 同理：它必须活到 driver 退出为止，drop
    /// 时按指针比较把自己从宿主表里摘掉。没有读取方——读它的是
    /// `LiveSideParents`，不是这里的任何代码。旁问开关关闭的宿主恒 `None`，
    /// 于是不会有「开关关了但表里还有条目」这种状态。
    #[allow(dead_code)]
    pub(crate) side_source: Option<Arc<crate::side_conversation::LiveParentSource>>,
    /// 本会话在宿主活会话表里的登记，供后台探测投递「图片上限热生效」。
    ///
    /// 与 `side_source` 同为纯 RAII 字段：它必须活到会话退出为止，drop 时按
    /// 指针比较把自己摘掉（不会误删后来重建者装上的那份）。没有读取方——读它
    /// 的是 `LiveSessions`。宿主不支持热生效时恒 `None`。
    #[allow(dead_code)]
    pub(crate) live_session: Option<Arc<crate::live_sessions::LiveSessionRegistration>>,
    /// 本会话的上下文快照只读句柄（`/context`）。
    ///
    /// 与 driver 共享同一份 `Arc`：`thread/context/read` 读它（短持锁，不排队），
    /// driver 在 `SetModel` / `ReloadMcp` / `SetPreserveThinking` /
    /// `HotApplyImageLimit` 成功后同步它的元数据。持有的是 `Arc<Mutex<Session>>`，
    /// 因此与 agent 的活会话句柄同源，turn 运行中也能零阻塞读取。
    pub context_inspector: Arc<yi_agent_core::ContextInspector>,
}

impl ThreadSession {
    /// Release only the matching turn's occupancy and admission permit.
    pub(crate) fn finish_turn(&mut self, turn_id: &str) -> bool {
        if self.active_turn_id.as_deref() != Some(turn_id) {
            return false;
        }
        self.active_turn_id = None;
        true
    }

    /// 新建一个共享状态句柄（初值 `Idle`）。
    pub fn new_status() -> Arc<Mutex<ThreadStatus>> {
        Arc::new(Mutex::new(ThreadStatus::Idle))
    }

    /// 请求该 thread 的 driver 取消在途 turn（如有）。
    ///
    /// `ThreadSession` 不持有 `Agent` 句柄:agent 活在 driver task 里,服务端
    /// 主循环可用的取消途径就是 `turn/interrupt` RPC 走的同一条 `interrupt_tx`
    /// 通道。driver 把目标 id 与当前 turn 比对后取消 agent 的 cancel_token
    /// （见 `turn_driver.rs`）。用它让在途 `bash` future 被 drop,其
    /// `ProcessGroupGuard::drop` 才能收掉进程组。
    pub(crate) fn request_cancel_active_turn(&self) {
        if let Some(turn_id) = &self.active_turn_id {
            let _ = self.interrupt_tx.try_send(turn_id.clone());
        }
    }
}

/// 单次 teardown 关闭 process / MCP manager 的总时间上限。
///
/// 卡死的子进程绝不能拖住 app-server 退出:各 manager 自带单次关闭上限
/// （ProcessManager: kill grace + reap wait；MCP: `REAP_TIMEOUT`），这里是
/// 包在所有 manager 之上的外层上限。
pub(crate) const TEARDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// 关闭给定的 process / MCP manager（按指针去重），总耗时受
/// [`TEARDOWN_TIMEOUT`] 约束。
///
/// `OnExitPolicy::Keep` 进程保留:`ProcessManager::shutdown()` 只杀 `Kill`。
/// manager 没有 `Drop` 清理（工具注册表与 driver task 仍持有 `Arc` clone），
/// 故必须在此显式调用,不能只依赖释放 `Arc`。
pub(crate) async fn close_managers(
    process_managers: Vec<Arc<yi_agent_tools::ProcessManager>>,
    mcp_managers: Vec<Arc<yi_agent_mcp::McpManager>>,
) {
    if process_managers.is_empty() && mcp_managers.is_empty() {
        return;
    }
    let mut seen_pm: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut unique_pm: Vec<Arc<yi_agent_tools::ProcessManager>> = Vec::new();
    for pm in process_managers {
        if seen_pm.insert(Arc::as_ptr(&pm) as usize) {
            unique_pm.push(pm);
        }
    }
    let mut seen_mcp: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut unique_mcp: Vec<Arc<yi_agent_mcp::McpManager>> = Vec::new();
    for mcp in mcp_managers {
        if seen_mcp.insert(Arc::as_ptr(&mcp) as usize) {
            unique_mcp.push(mcp);
        }
    }

    let work = async move {
        let pm_jobs = unique_pm.into_iter().map(|pm| async move {
            if let Err(error) = pm.shutdown().await {
                tracing::warn!(error = %error, "ProcessManager shutdown failed during teardown");
            }
        });
        let mcp_jobs = unique_mcp.into_iter().map(|mcp| async move {
            mcp.shutdown().await;
        });
        futures::future::join_all(pm_jobs).await;
        futures::future::join_all(mcp_jobs).await;
    };
    if tokio::time::timeout(TEARDOWN_TIMEOUT, work).await.is_err() {
        tracing::warn!(
            "timed out after {:?} closing session process/MCP managers",
            TEARDOWN_TIMEOUT
        );
    }
}

/// app-server 退出时拆除活会话表。
///
/// drain `threads`,请求每个会话的 driver 取消在途 turn（使在途 `bash` future
/// 被 drop、其进程组随 `ProcessGroupGuard::drop` 收掉），再对会话持有的每个
/// 去重后的 `ProcessManager` / `McpManager` 显式 close。`OnExitPolicy::Keep`
/// 进程与 detached daemon 按设计保留。
pub(crate) async fn teardown_threads(
    threads: &mut std::collections::HashMap<String, ThreadSession>,
) {
    let drained: Vec<(String, ThreadSession)> = threads.drain().collect();
    let mut process_managers = Vec::new();
    let mut mcp_managers = Vec::new();
    for (_, session) in &drained {
        session.request_cancel_active_turn();
        process_managers.push(Arc::clone(&session.process_manager));
        if let Some(mcp) = &session.mcp {
            mcp_managers.push(Arc::clone(mcp));
        }
    }
    close_managers(process_managers, mcp_managers).await;
    // 让 `drained` 活到 close 完成:中断发送端保持打开,driver 才看得到取消
    // 信号,而不是与关闭的通道赛跑。
    drop(drained);
}

/// 释放一个刚从活 `threads` 表移除的会话持有的 manager（若没有其它活会话共享）。
///
/// 服务于 `thread/delete`、`lead_close_thread` 与 `thread/resume` 覆盖。
/// 通过 `Arc::as_ptr` 与剩余会话比对,共享的 manager 留给其它 thread 继续用。
pub(crate) async fn close_removed_session(
    removed: &ThreadSession,
    remaining: &std::collections::HashMap<String, ThreadSession>,
) {
    let pm_shared = remaining
        .values()
        .any(|s| Arc::ptr_eq(&s.process_manager, &removed.process_manager));
    let mcp_shared = removed.mcp.as_ref().is_some_and(|mcp| {
        remaining
            .values()
            .any(|s| s.mcp.as_ref().is_some_and(|other| Arc::ptr_eq(other, mcp)))
    });
    let pms = if pm_shared {
        Vec::new()
    } else {
        vec![Arc::clone(&removed.process_manager)]
    };
    let mcps = if mcp_shared {
        Vec::new()
    } else {
        removed.mcp.iter().cloned().collect()
    };
    close_managers(pms, mcps).await;
}

/// 测试专用：初始关闭的 persistent mode 控制器。
#[cfg(test)]
pub(crate) fn empty_persistent_mode_controller() -> yi_agent_core::PersistentModeController {
    yi_agent_core::PersistentModeController::new(yi_agent_core::PersistentBudgetConfig::default())
}

/// 测试专用：一个「什么都没有」的 `ContextInspector`。
///
/// 绝大多数构造 `ThreadSession` 的测试从不读上下文快照，只需要这个字段存在。
/// 用一个空 `Session` + 默认元数据即可——`snapshot()` 在这种配置下给出 0 token 的
/// 合法结果，不会 panic。生产路径（`thread/start`、`resume`、冷恢复）各自用真实
/// agent 的 `session_handle()` 与 `build_context_metadata` 构造，不用这个。
#[cfg(test)]
pub(crate) fn empty_context_inspector() -> Arc<yi_agent_core::ContextInspector> {
    Arc::new(yi_agent_core::ContextInspector::new(
        Arc::new(Mutex::new(yi_agent_core::Session::new())),
        yi_agent_core::context_status::ContextMetadata::default(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_flight_counter_caps_at_limit_and_saturates_at_zero() {
        let c = AtomicUsize::new(0);
        for _ in 0..INTERJECTION_IN_FLIGHT_CAP {
            assert!(try_reserve_in_flight(&c, INTERJECTION_IN_FLIGHT_CAP));
        }
        assert!(!try_reserve_in_flight(&c, INTERJECTION_IN_FLIGHT_CAP));
        assert_eq!(c.load(Ordering::Acquire), INTERJECTION_IN_FLIGHT_CAP);

        for _ in 0..(INTERJECTION_IN_FLIGHT_CAP + 3) {
            release_in_flight(&c);
        }
        assert_eq!(c.load(Ordering::Acquire), 0);
    }

    /// `SessionCommand` 是 driver 与主循环之间的请求/应答桥：reply 通道必须
    /// 能原样把结果带回调用方（clear 的结果、compact 的三态）。
    #[tokio::test]
    async fn session_command_replies_round_trip() {
        let (tx, mut rx) = mpsc::channel::<SessionCommand>(1);
        let (reply, answer) = oneshot::channel();
        tx.send(SessionCommand::Clear { reply }).await.unwrap();
        let command = rx.recv().await.expect("command must arrive");
        match command {
            SessionCommand::Clear { reply } => reply.send(Ok(())).unwrap(),
            SessionCommand::Compact { .. } => panic!("expected Clear"),
            SessionCommand::SetModel { .. } => panic!("expected Clear"),
            SessionCommand::SetReasoningEffort { .. } => panic!("expected Clear"),
            SessionCommand::SetPreserveThinking { .. } => panic!("expected Clear"),
            SessionCommand::ReloadMcp { .. } | SessionCommand::PauseWriter { .. } => {
                panic!("expected Clear")
            }
            SessionCommand::HotApplyImageLimit { .. } => panic!("expected Clear"),
            SessionCommand::HotRefreshModel { .. } => panic!("expected Clear"),
        }
        assert_eq!(answer.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn compact_outcome_distinguishes_the_three_states() {
        let (tx, mut rx) = mpsc::channel::<SessionCommand>(1);
        let (reply, answer) = oneshot::channel();
        tx.send(SessionCommand::Compact { reply }).await.unwrap();
        let SessionCommand::Compact { reply } = rx.recv().await.unwrap() else {
            panic!("expected Compact");
        };
        reply.send(CompactOutcome::NotReduced).unwrap();
        assert_eq!(answer.await.unwrap(), CompactOutcome::NotReduced);
        assert_ne!(
            CompactOutcome::Compacted(CompactStats {
                before_messages: 6,
                after_messages: 2,
                before_tokens: 1200,
                after_tokens: 300,
            }),
            CompactOutcome::NotReduced
        );
    }
}
