//! thread 级状态:app-server 内存中的 thread 会话。

use std::sync::Arc;
use std::sync::Mutex;

use tokio::sync::{mpsc, oneshot};

use crate::protocol::ThreadStatus;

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
    /// 本轮是替哪条阻塞式 `ask_lead` 跑的(`LeadEnvelope::request_id`)。
    ///
    /// `Some` = 本轮由一次阻塞投递产生,收尾时**只**用它回填那一个等待方;
    /// `None` = 普通用户 turn、看板卡、单向投递等,与任何等待方无关,收尾时谁都
    /// 不回填(详见 `settle_pending_lead_replies`)。
    ///
    /// 为什么要随 turn 携带而非「按组长 thread 记一个队列、收尾时取队首」:组长可能
    /// 同时被多个会话阻塞等待,而用户也可能自己往组长会话里打字。只按 thread 记账时,
    /// 用户那一轮会把队首的 request_id 顶掉——等待方于是收到一条与它的问题无关的
    /// 回复,比拿不到回复更难排查。把身份钉在产生这一轮的投递上,谁问的谁收,
    /// 两种错配都不再可能。
    pub lead_request_id: Option<String>,
}

/// 一条中途追加的用户消息,投递给该 thread 的 driver。
#[derive(Debug)]
pub struct InterjectionRequest {
    /// 这条消息要并入的 turn。driver 只接受与当前 turn 匹配的请求。
    pub turn_id: String,
    /// 协议层 item id,在 RPC 入口铸好,便于客户端精确对账。
    pub interjection_id: String,
    pub text: String,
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
            Self::HotApplyImageLimit { .. } => {}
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

/// app-server 侧的一个 thread。
pub struct ThreadSession {
    pub thread_id: String,
    pub cwd: String,
    pub model: String,
    /// 当前活跃 turn 的 id;无活跃 turn 时为 None。
    pub active_turn_id: Option<String>,
    /// 该线程的运行时自主权开关(与沙箱、权限层共享同一 `Arc`)。
    pub yolo: yi_agent_core::autonomy::YoloSwitch,
    /// 该 thread 生效的进程管理器(与它的工具集同行),供 `process/*` 查询。
    pub process_manager: Arc<yi_agent_tools::ProcessManager>,
    /// 向该 thread 的 driver task 投递 turn。
    pub(crate) prompt_tx: mpsc::Sender<TurnPrompt>,
    /// 请求中断当前 turn(携带目标 turn id,driver 据此丢弃残留信号)。
    pub(crate) interrupt_tx: mpsc::Sender<String>,
    /// 向该 thread 的 driver 投递中途追加消息(与 prompt_tx/interrupt_tx 同类)。
    pub(crate) interject_tx: mpsc::Sender<InterjectionRequest>,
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
        }
        assert_eq!(answer.await.unwrap(), Ok(()));
    }

    /// 后台投递的热生效命令没有回执通道，`refuse` 必须能安全吞掉它。
    #[test]
    fn refusing_a_hot_apply_command_is_silent_and_does_not_panic() {
        // 没有 reply 可回，只能断言「不 panic」——这正是它的语义。
        SessionCommand::HotApplyImageLimit { max_images: 10 }
            .refuse("turn could not be saved".into());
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
