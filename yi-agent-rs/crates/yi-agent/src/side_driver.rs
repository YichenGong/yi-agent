//! TUI 的旁支调度任务。
//!
//! 旁支不能排在主 `DriverControl` 队列后面:那条队列只在主会话的**轮间边界**
//! 被消费,而旁支的意义恰恰是「主任务跑到一半也能问」。所以这里是一个独立的
//! 任务,与主 driver 并行:
//!
//! ```text
//!   TUI ──commands──▶ side_driver ──SideManagerEvent──▶ ConversationEvent ──▶ TUI
//!   TUI ──input─────▶ main driver  (两条通道互不相交)
//! ```
//!
//! 本模块只做**搬运**,不复制任何算法:创建、转录、用量、去重、TTL、停止并
//! join 真实 core 任务全部在 `yi-agent-runtime` 的 `SideManager` 里。TUI 与
//! 桌面/手机因此共享同一套旁支语义,不会各自漂移。
//!
//! 唯一属于 TUI 的逻辑是**座位授权**:`entry_id` 是「本次进入」的进程内标识,
//! 退出后迟到的帧不能被写进下一次进入。`SideManager` 只认 `owner`,这里把进入
//! 的有效性映射成「当前 entry 是否仍然匹配」。

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use yi_agent_runtime::side_conversation::{
    CloseOutcome, CloseReason, SideError, SideErrorReason, SideEventSink, SideItem,
    SideItemContent, SideManager, SideManagerEvent, SideResult, SideSourcePublisher, SideStatus,
};

use crate::tui::side::{ConversationEvent, ConversationPayload, ConversationTarget, SideOperation};

/// 旁支事件通道容量。一个满通道只会让 sink 记录一次截断,不丢正文的正确性靠
/// `SideManager` 的转录快照(每次都是 item 的当前完整值)。
const SIDE_EVENT_CHANNEL: usize = 256;

/// 命令通道容量。命令是低频、有界的人类操作。
const SIDE_COMMAND_CHANNEL: usize = 16;

/// 本 TUI 进程对旁支的唯一 owner 标识。
///
/// 一个 TUI 进程只开一条旁支,所以 owner 是进程级的常量而不是每条连接一个:
/// `SideManager` 的 owner 仅用于「谁拥有这一槽」的鉴权与 `close_for_owner` 定向
/// 清理,单进程单 owner 恰好等价。
const SIDE_OWNER: &str = "tui";

/// 单 TUI 进程的父会话标识。
///
/// `SideManager` 按 parent 分槽;本 TUI 只有一个父会话,固定值即可,并且让
/// `close(parent_id)` 能定向关掉它(比如父变更时)。
fn parent_id() -> String {
    "tui-parent".to_string()
}

/// 本 TUI 单活旁支的固定代次。
///
/// `SideManager` 每次进入都分配新的 `side_id`,所以同一 TUI 内 `side_id` 已经
/// 唯一;`generation` 只需一个固定值,让 `ConversationTarget` 的相等比较仍能
/// 拦住调用方传入的**过期代次**(测试与防御性调用用它区分「旧视图的停止」)。
const SIDE_GENERATION: u64 = 0;

/// TUI 发往旁支调度的命令。
#[derive(Debug)]
pub enum SideDriverCommand {
    /// 进入旁支;`question` 非空时顺带作为第一轮问题。
    ///
    /// `entry_id` 是**本次进入**的进程内标识。它与 `request_id` 分工不同：
    /// `request_id` 去重一次提问，`entry_id` 决定「这条命令属于哪一次进入」。
    /// 用户退出后迟到的创建完成、迟到的问题，都要靠它被识别成过期。
    Open {
        entry_id: String,
        request_id: String,
        question: Option<String>,
    },
    /// 在已打开的旁支里提一个新问题。
    Submit {
        entry_id: String,
        request_id: String,
        text: String,
    },
    /// 退出**一次进入**并销毁环境（`/back` 与 `/side-close` 同一条路）。
    ///
    /// 与 `Exit` 的区别是它只作用于这次进入：迟到/不匹配的 entry 不做事，
    /// 也绝不结束整个 actor——否则用户在主视图里按一次返回，旁支功能就没了。
    Leave { entry_id: String },
    /// 停止某个确定轮次。
    ///
    /// 除了 `turn_id`，还带上调用方**以为**在操作的目标：UI 手里的视图可能
    /// 已经过期（用户切到了另一个旁支，或旧旁支被关掉后新开了一个），只比
    /// `turn_id` 挡不住「旧视图的停止落到新旁支上」——两个代际的轮次 id 不
    /// 会相同，但**空 id** 会让比较退化。目标不符时产生该旧目标的
    /// `SideOperationError(Interrupt)`，不作用到当前旁支。
    Interrupt {
        expected_target: ConversationTarget,
        turn_id: String,
    },
    /// 父会话即将 clear/delete:先建立逻辑屏障,主操作成功才提交作废。
    ParentBarrier {
        reason: CloseReason,
        reply: tokio::sync::oneshot::Sender<ParentChangePermit>,
    },
    /// 退出:停止一切并结束任务。
    Exit,
}

/// 一次父变更的许可。
///
/// 拿到它之后执行真正的主操作:成功则 [`ParentChangePermit::commit`]（旁支作废）,
/// 失败则 `drop`（屏障回滚,旧旁支继续可用）。**不能**把「放行」做成无条件通知:
/// 那样主操作失败后旁支已经被作废,用户会莫名少一个能用的旁支。
#[derive(Debug)]
pub struct ParentChangePermit {
    /// `None` 表示已 commit 或已回滚,`Drop` 不再重复发送。
    outcome: Option<tokio::sync::oneshot::Sender<ParentChangeOutcome>>,
}

/// 父变更许可的最终结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParentChangeOutcome {
    Commit,
    Rollback,
}

impl ParentChangePermit {
    /// 主操作成功:旁支作废。
    ///
    /// 取走发送端,于是 `Drop` 看到 `None` 就不会再发一次 `Rollback`。
    pub fn commit(mut self) {
        if let Some(outcome) = self.outcome.take() {
            let _ = outcome.send(ParentChangeOutcome::Commit);
        }
    }
}

impl Drop for ParentChangePermit {
    fn drop(&mut self) {
        // 没 commit 就是失败路径:回滚屏障,旧旁支继续可用。
        if let Some(outcome) = self.outcome.take() {
            let _ = outcome.send(ParentChangeOutcome::Rollback);
        }
    }
}

/// TUI 侧的当前进入状态。
///
/// 这是**唯一**需要 TUI 自己维护的旁支状态:座位授权与背压标记。其余一切
/// (打开、提问、停止、关闭、转录、用量)都以 `SideManager` 为准。
#[derive(Debug, Default)]
struct EntryState {
    /// 当前这次进入的标识;`None` 表示当前没有进入(或已退出)。
    entry_id: Option<String>,
    /// 当前旁支的 `side_id`;由 open 成功后记录,离开/关闭时清掉。
    side_id: Option<String>,
    /// 背压:上一次推帧时通道满了(`TrySendError::Full`)。下一次能把帧送达,
    /// 或收到 `TurnCompleted` 时补发一条明确的截断提示。
    dropped: bool,
}

/// 事件出口:把 `SideManagerEvent` 映射成 TUI 的 `ConversationEvent`。
///
/// `SideEventSink::emit` 必须**不阻塞**:这里只做 `try_send`,通道满时记录
/// `dropped` 而不是等待。正文的正确性不依赖每条帧都到达——每个 item 都是它的
/// 完整当前值,丢一帧只会让界面晚一帧追上;截断提示会把「中间可能漏了部分
/// 流式过程」明确告诉用户。
struct TuiSideSink {
    events: mpsc::Sender<ConversationEvent>,
    state: Arc<Mutex<EntryState>>,
}

impl TuiSideSink {
    fn push(&self, event: ConversationEvent) {
        match self.events.try_send(event) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                state.dropped = true;
            }
            // TUI 已退出(grab 端 drop):无事可做。
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }

    /// 只接受当前旁支的帧;返回记录下来的 entry(用于给帧盖章)。
    ///
    /// `side_id` 不符说明这是别的旁支(或已关闭那一代)的迟到帧:返回 `None`,
    /// 调用方丢弃。
    fn entry_for(&self, side_id: &str) -> Option<Option<String>> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        (state.side_id.as_deref() == Some(side_id)).then(|| state.entry_id.clone())
    }

    fn side_target(side_id: &str) -> ConversationTarget {
        ConversationTarget::Side {
            side_id: side_id.to_string(),
            generation: SIDE_GENERATION,
        }
    }
}

impl SideEventSink for TuiSideSink {
    fn emit(&self, _owner: &str, event: SideManagerEvent) {
        match event {
            SideManagerEvent::ItemUpdated { side_id, seq, item } => {
                let _ = seq; // TUI 的 upsert 幂等,不靠 seq 排序
                let Some(entry) = self.entry_for(&side_id) else {
                    return;
                };
                let target = Self::side_target(&side_id);
                let turn_id = Some(item.turn_id.clone());
                self.push(ConversationEvent {
                    entry_id: entry,
                    target,
                    turn_id,
                    event: ConversationPayload::SideItems(vec![Arc::new(item)]),
                });
            }
            SideManagerEvent::TurnCompleted {
                side_id,
                seq,
                turn_id,
                status,
                usage,
                error,
            } => {
                let _ = seq;
                let Some(entry) = self.entry_for(&side_id) else {
                    return;
                };
                let target = Self::side_target(&side_id);
                // 先补发截断提示(若之前丢过),再发错误/用量/终态。
                let dropped = {
                    let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                    state.dropped
                };
                if dropped {
                    self.push(ConversationEvent {
                        entry_id: entry.clone(),
                        target: target.clone(),
                        turn_id: Some(turn_id.clone()),
                        event: ConversationPayload::SideItems(vec![Arc::new(backpressure_item(
                            &turn_id, &side_id,
                        ))]),
                    });
                    let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                    state.dropped = false;
                }
                if let Some(message) = error {
                    self.push(ConversationEvent {
                        entry_id: None,
                        target: target.clone(),
                        turn_id: Some(turn_id.clone()),
                        event: ConversationPayload::SideOperationError {
                            operation: SideOperation::Submit,
                            message,
                        },
                    });
                }
                self.push(ConversationEvent {
                    entry_id: entry.clone(),
                    target: target.clone(),
                    turn_id: Some(turn_id.clone()),
                    event: ConversationPayload::SideUsage(usage),
                });
                self.push(ConversationEvent {
                    entry_id: entry,
                    target,
                    turn_id: Some(turn_id),
                    event: ConversationPayload::SideStatus(status),
                });
            }
            SideManagerEvent::Closed {
                side_id,
                parent_id: _,
                reason,
            } => {
                let entry = {
                    let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                    if state.side_id.as_deref() != Some(side_id.as_str()) {
                        return;
                    }
                    // 关闭成功后这一槽彻底结束:清掉 side_id,后续任何帧都进不来。
                    state.side_id = None;
                    state.entry_id.clone()
                };
                self.push(ConversationEvent {
                    entry_id: entry,
                    target: Self::side_target(&side_id),
                    turn_id: None,
                    event: ConversationPayload::SideClosed(reason),
                });
            }
        }
    }
}

/// 背压截断提示:一条本地 `Notice` item,明确告诉用户流式输出被截断过。
fn backpressure_item(turn_id: &str, side_id: &str) -> SideItem {
    SideItem {
        id: format!("{turn_id}/notice/backpressure"),
        turn_id: turn_id.to_string(),
        // ordinal 取一个远大于任何真实 item 的值,保证它排在末尾。
        ordinal: u64::MAX,
        content: SideItemContent::Notice {
            text: format!("（旁支输出过快，部分流式内容被丢弃；旁支 {side_id} 仍在继续）"),
        },
    }
}

/// 调度任务与 `open` 子任务共享的句柄。
///
/// 全部是 `Arc`/`Clone`,可以安全地克隆进 `tokio::spawn`,于是创建慢时命令
/// 循环仍能受理退出(spec §8「side_driver 的命令循环不能 await 完整个 open
/// 后才看到退出」)。
#[derive(Clone)]
struct Shared {
    manager: Arc<SideManager>,
    state: Arc<Mutex<EntryState>>,
    events: mpsc::Sender<ConversationEvent>,
    publisher: Arc<SideSourcePublisher>,
}

impl Shared {
    fn entry_matches(&self, entry_id: &str) -> bool {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.entry_id.as_deref() == Some(entry_id)
    }

    fn current_side_id(&self) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.side_id.clone()
    }

    fn current_entry(&self) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.entry_id.clone()
    }

    /// 只改 entry,不动 side_id。
    fn set_entry(&self, entry_id: Option<String>) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.entry_id != entry_id {
            state.dropped = false;
        }
        state.entry_id = entry_id;
    }

    /// 若当前仍是这次进入(且尚未落定 side_id),清掉 entry 授权(用于 open 失败)。
    fn clear_entry_if_matches(&self, entry_id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.entry_id.as_deref() == Some(entry_id) && state.side_id.is_none() {
            state.entry_id = None;
            state.dropped = false;
        }
    }

    /// 离开本次进入:**只**撤掉 entry 授权,保留 side_id。
    ///
    /// 保留 side_id 是为了让 `SideManager` 随后发出的 `Closed` 仍然通过 sink 的
    /// `side_id` 校验,从而被投递给 TUI(它会把视图标成已关闭)。`Closed` 到达时
    /// sink 才清掉 side_id。如果这里就清掉,关闭成功的终态会被静默丢弃。
    fn revoke_entry(&self) -> Option<String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.entry_id = None;
        state.dropped = false;
        state.side_id.clone()
    }

    /// 完全清空当前旁支(entry + side_id),用于宿主退出 / 父变更这类不会再发
    /// 有用终态的场景。
    fn take_side(&self) -> Option<String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.entry_id = None;
        state.dropped = false;
        state.side_id.take()
    }

    /// 原子地「若本次进入仍然有效才记录 side_id」。
    ///
    /// 这是 open 子任务与 Leave 竞态的关键:`Leave` 在同一把锁里把 entry 置
    /// `None`,所以只要这里重新核对 entry,就不会把一次已离开的进入「复活」。
    /// 返回 `false` 表示这次进入已经失效,调用方必须把刚建出来的旁支关掉。
    fn claim_side(&self, entry_id: &str, side_id: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.entry_id.as_deref() != Some(entry_id) {
            return false;
        }
        state.side_id = Some(side_id.to_string());
        true
    }

    fn push(&self, frame: ConversationEvent) {
        match self.events.try_send(frame) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                state.dropped = true;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }

    /// 发一帧当前状态给 TUI,让视图建立/刷新。
    fn announce(&self, entry_id: &str, side_id: &str) {
        self.push(ConversationEvent {
            entry_id: Some(entry_id.to_string()),
            target: ConversationTarget::Side {
                side_id: side_id.to_string(),
                generation: SIDE_GENERATION,
            },
            turn_id: None,
            event: ConversationPayload::SideStatus(SideStatus::Idle),
        });
    }

    /// 报告一次操作失败:推一条 `SideOperationError`(不带 entry,永远可见)。
    fn report_error(&self, target: ConversationTarget, operation: SideOperation, error: SideError) {
        tracing::warn!(
            reason = error.reason.as_str(),
            message = %error.message,
            operation = ?operation,
            "side driver error"
        );
        self.push(ConversationEvent {
            entry_id: None,
            target,
            turn_id: None,
            event: ConversationPayload::SideOperationError {
                operation,
                message: error.message,
            },
        });
    }

    /// 把 `start_turn` 的结果回给 TUI:成功发一条带 turn_id 的状态帧。
    fn report_turn_start(&self, side_id: &str, outcome: SideResult<String>) {
        match outcome {
            Ok(turn_id) => {
                self.push(ConversationEvent {
                    entry_id: self.current_entry(),
                    target: ConversationTarget::Side {
                        side_id: side_id.to_string(),
                        generation: SIDE_GENERATION,
                    },
                    turn_id: Some(turn_id),
                    event: ConversationPayload::SideStatus(SideStatus::Running),
                });
            }
            Err(error) => {
                self.report_error(
                    ConversationTarget::Side {
                        side_id: side_id.to_string(),
                        generation: SIDE_GENERATION,
                    },
                    SideOperation::Submit,
                    error,
                );
            }
        }
    }

    /// 完整的「进入」流程。跑在独立任务里,命令循环不在这里阻塞。
    ///
    /// 三种情形：
    /// - 已经有一个旁支(本次进入遗留):补一帧,首问若有则作为新一轮提交;
    /// - 否则调用 `manager.open`,成功后记录 side_id、发状态帧、发首问。
    async fn open(
        &self,
        entry_id: String,
        request_id: String,
        question: Option<String>,
    ) -> SideResult<()> {
        // 已经有旁支:复用同一代,不重建快照。
        if let Some(side_id) = self.current_side_id() {
            // 记录这次进入的 entry(可能是重复 `/side` 定位到同一环境)。
            if !self.claim_side(&entry_id, &side_id) {
                return Ok(());
            }
            self.announce(&entry_id, &side_id);
            if let Some(question) = question {
                let outcome = self
                    .manager
                    .start_turn(SIDE_OWNER, &side_id, request_id, question)
                    .await;
                self.report_turn_start(&side_id, outcome);
            }
            return Ok(());
        }

        let publisher = Arc::clone(&self.publisher);
        let summary = self
            .manager
            .open(
                SIDE_OWNER.to_string(),
                parent_id(),
                request_id.clone(),
                async move { publisher.snapshot().await },
            )
            .await?;

        // 若用户在 open 期间已经离开,这次进入已失效:把刚建出来的旁支关掉。
        if !self.claim_side(&entry_id, &summary.side_id) {
            let _ = self
                .manager
                .close(
                    SIDE_OWNER,
                    Some(&summary.side_id),
                    None,
                    CloseReason::UserClosed,
                )
                .await;
            return Ok(());
        }

        self.announce(&entry_id, &summary.side_id);
        if let Some(question) = question {
            let outcome = self
                .manager
                .start_turn(SIDE_OWNER, &summary.side_id, request_id, question)
                .await;
            self.report_turn_start(&summary.side_id, outcome);
        }
        Ok(())
    }
}

/// 旁支调度任务持有的全部状态。
struct SideDriver {
    commands: mpsc::Receiver<SideDriverCommand>,
    shared: Shared,
    /// 父变更屏障期间拒绝创建/提问;值是被拒绝时回报的原因。
    barrier: Option<CloseReason>,
    /// 屏障的最终结果回传端(`Commit` 才真正 close)。
    barrier_outcome: Option<tokio::sync::oneshot::Receiver<ParentChangeOutcome>>,
}

impl SideDriver {
    fn spawn(
        publisher: Arc<SideSourcePublisher>,
        commands: mpsc::Receiver<SideDriverCommand>,
        events: mpsc::Sender<ConversationEvent>,
    ) -> tokio::task::JoinHandle<()> {
        let state = Arc::new(Mutex::new(EntryState::default()));
        let sink = Arc::new(TuiSideSink {
            events: events.clone(),
            state: Arc::clone(&state),
        });
        let manager = SideManager::new(sink);
        let shared = Shared {
            manager,
            state,
            events,
            publisher,
        };
        let mut driver = Self {
            commands,
            shared,
            barrier: None,
            barrier_outcome: None,
        };
        tokio::spawn(async move { driver.run().await })
    }

    async fn run(&mut self) {
        loop {
            tokio::select! {
                biased;
                command = self.commands.recv() => {
                    match command {
                        // `Exit` 与通道关闭都代表整个 TUI 结束:关掉所有旁支,
                        // 然后退出本任务。
                        Some(SideDriverCommand::Exit) | None => {
                            self.shutdown().await;
                            return;
                        }
                        Some(command) => self.handle_command(command).await,
                    }
                }
                outcome = barrier_outcome(&mut self.barrier_outcome), if self.barrier_outcome.is_some() => {
                    self.settle_parent_barrier(outcome).await;
                }
            }
        }
    }

    async fn handle_command(&mut self, command: SideDriverCommand) {
        match command {
            SideDriverCommand::Open {
                entry_id,
                request_id,
                question,
            } => {
                if let Some(reason) = self.barrier {
                    // 父变更屏障期间拒绝创建:错误回到主视图那次 `/side`。
                    self.shared.report_error(
                        ConversationTarget::Main,
                        SideOperation::Open,
                        SideError::new(
                            SideErrorReason::SideClosing,
                            format!("父会话正在变更（{}），请稍后再开旁支", reason.as_str()),
                        ),
                    );
                    return;
                }
                // 先记录本次进入,让 open 期间到达的 Leave/Exit 能识别它。
                self.shared.set_entry(Some(entry_id.clone()));
                // 创建放到独立任务:命令循环立刻继续,退出不会被创建阻塞。
                let shared = self.shared.clone();
                tokio::spawn(async move {
                    if let Err(error) = shared.open(entry_id.clone(), request_id, question).await {
                        shared.clear_entry_if_matches(&entry_id);
                        if error.reason != SideErrorReason::Cancelled {
                            shared.report_error(
                                ConversationTarget::Main,
                                SideOperation::Open,
                                error,
                            );
                        }
                    }
                });
            }
            SideDriverCommand::Submit {
                entry_id,
                request_id,
                text,
            } => {
                // 迟到的问题属于一次已经结束的进入:不提交、不报错。
                if !self.shared.entry_matches(&entry_id) {
                    return;
                }
                let Some(side_id) = self.shared.current_side_id() else {
                    // 进入还在但旁支尚未就绪(open 尚未落定):首问随 open 走,
                    // 单独的 Submit 此时无处可去。
                    return;
                };
                let outcome = self
                    .shared
                    .manager
                    .start_turn(SIDE_OWNER, &side_id, request_id, text)
                    .await;
                self.shared.report_turn_start(&side_id, outcome);
            }
            SideDriverCommand::Leave { entry_id } => {
                self.leave(&entry_id).await;
            }
            SideDriverCommand::Interrupt {
                expected_target,
                turn_id,
            } => {
                self.interrupt(expected_target, turn_id).await;
            }
            SideDriverCommand::ParentBarrier { reason, reply } => {
                self.begin_parent_barrier(reason, reply);
            }
            SideDriverCommand::Exit => {} // 由 run 的分支处理
        }
    }

    /// 退出一次进入(`/back`、`/side-close` 都走这里)。
    ///
    /// 与旧实现的区别:关闭是**无条件**的(spec §4.3 不再二次询问),但座位授权
    /// 立刻撤掉,界面不等资源排空。关闭在这里 `await`:创建阶段的槽是瞬时取消,
    /// 开放阶段的槽是有界 join(≤ SIDE_CLOSE_WAIT),因此之后的 `/side` 一定排
    /// 在关闭之后,不会撞上 `side_busy`。
    async fn leave(&mut self, entry_id: &str) {
        if !self.shared.entry_matches(entry_id) {
            // 过期 entry:这次进入已经结束。什么都不做——尤其绝不关闭现在这一
            // 套(那是用户之后重新进入建出来的)。
            return;
        }
        // 撤掉 UI 侧的授权(entry),但**保留** side_id:关闭成功的 `Closed`
        // 帧要靠它通过 sink 校验才送得到。`Closed` 到达时 sink 自己清 side_id。
        let side_id = self.shared.revoke_entry();
        let outcome = match side_id {
            Some(side_id) => {
                self.shared
                    .manager
                    .close(SIDE_OWNER, Some(&side_id), None, CloseReason::UserClosed)
                    .await
            }
            // 创建中(side_id 尚未落定):按 parent 关,取消创建槽。`open` 子任务
            // 完成时会因 `claim_side` 失败而自行兜底关闭,这里也一并处理。
            None => {
                let parent = parent_id();
                self.shared
                    .manager
                    .close(
                        SIDE_OWNER,
                        None,
                        Some(parent.as_str()),
                        CloseReason::UserClosed,
                    )
                    .await
            }
        };
        if let Ok(CloseOutcome::Failed(message)) = outcome {
            // 关闭未证明成功:本地已返回主视图,`SideManager` 不会发 `Closed`。
            // 只记日志,TUI 的「正在退出」提示因此不会被误清。
            tracing::warn!(%message, "side leave drain failed");
        }
    }

    /// 停止当前轮次。
    async fn interrupt(&mut self, expected_target: ConversationTarget, turn_id: String) {
        // 先比目标:UI 手里的视图可能已经过期。目标不符时**必须报出来**,
        // 否则用户按了停止、界面毫无反应,而真正该停的东西还在跑。
        let current = self.shared.current_side_id();
        let matches = match (&expected_target, &current) {
            (
                ConversationTarget::Side {
                    side_id,
                    generation,
                },
                Some(current),
            ) => side_id == current && *generation == SIDE_GENERATION,
            _ => false,
        };
        if !matches {
            self.shared.report_error(
                expected_target,
                SideOperation::Interrupt,
                SideError::new(
                    SideErrorReason::Cancelled,
                    "旁问已经变化（可能已关闭或被替换），停止未生效",
                ),
            );
            return;
        }
        let side_id = current.expect("matches implies Some");
        let turn = (!turn_id.is_empty()).then_some(turn_id.as_str());
        if let Err(error) = self
            .shared
            .manager
            .interrupt_turn(SIDE_OWNER, &side_id, turn)
            .await
        {
            self.shared.report_error(
                ConversationTarget::Side {
                    side_id,
                    generation: SIDE_GENERATION,
                },
                SideOperation::Interrupt,
                error,
            );
        }
    }

    /// 建立父变更屏障,并把许可交给调用方。
    fn begin_parent_barrier(
        &mut self,
        reason: CloseReason,
        reply: tokio::sync::oneshot::Sender<ParentChangePermit>,
    ) {
        let (outcome_tx, outcome_rx) = tokio::sync::oneshot::channel();
        if reply
            .send(ParentChangePermit {
                outcome: Some(outcome_tx),
            })
            .is_err()
        {
            // 调用方已经走了:不建立屏障,避免永久挂住。
            return;
        }
        self.barrier = Some(reason);
        self.barrier_outcome = Some(outcome_rx);
    }

    /// 父变更结果落定。
    ///
    /// `Commit` 时旁支作废(close);`Rollback`(含调用方丢弃许可)时解除屏障,
    /// 旧旁支原样可用。
    async fn settle_parent_barrier(&mut self, outcome: Option<ParentChangeOutcome>) {
        self.barrier_outcome = None;
        let Some(reason) = self.barrier.take() else {
            return;
        };
        // 发送端被丢弃（调用方 panic）等价于回滚:宁可保留旧旁支,也不能在主
        // 操作没成功时把它作废。
        if outcome != Some(ParentChangeOutcome::Commit) {
            return;
        }
        // 父变更:作废当前旁支(单 owner 单槽)。保留 side_id 让随后的 `Closed`
        // 帧能通过 sink 校验;`Closed` 到达时 sink 自己清 side_id。
        self.shared.revoke_entry();
        let parent = parent_id();
        let _ = self
            .shared
            .manager
            .close(SIDE_OWNER, None, Some(parent.as_str()), reason)
            .await;
    }

    async fn shutdown(&mut self) {
        self.shared.take_side();
        // 退出必须真正停掉这一路:close_all 会 join 真实 core 任务。
        self.shared
            .manager
            .close_all(CloseReason::HostShutdown)
            .await;
        self.shared.manager.shutdown().await;
    }
}

async fn barrier_outcome(
    outcome: &mut Option<tokio::sync::oneshot::Receiver<ParentChangeOutcome>>,
) -> Option<ParentChangeOutcome> {
    match outcome.as_mut() {
        Some(receiver) => receiver.await.ok(),
        None => std::future::pending().await,
    }
}

/// 旁支通道对。
pub struct SideDriverHandles {
    pub commands: mpsc::Sender<SideDriverCommand>,
    pub events: mpsc::Receiver<ConversationEvent>,
    pub join: tokio::task::JoinHandle<()>,
}

/// 建立命令/事件通道并启动调度任务。
pub fn spawn_side_driver(publisher: Arc<SideSourcePublisher>) -> SideDriverHandles {
    let (commands_tx, commands_rx) = mpsc::channel(SIDE_COMMAND_CHANNEL);
    let (events_tx, events_rx) = mpsc::channel(SIDE_EVENT_CHANNEL);
    let join = SideDriver::spawn(publisher, commands_rx, events_tx);
    SideDriverHandles {
        commands: commands_tx,
        events: events_rx,
        join,
    }
}

/// 旁支可用的工具集合,供 `/help` 展示。
///
/// 恒为空:旁支只回答进入时的对话快照,不读文件、不联网、不调 MCP。保留这个
/// 函数是让界面文案从策略取值,而不是在 UI 里另写一份"能干什么"。
pub fn allowed_side_tools() -> Vec<&'static str> {
    Vec::new()
}

#[cfg(test)]
mod tests;
