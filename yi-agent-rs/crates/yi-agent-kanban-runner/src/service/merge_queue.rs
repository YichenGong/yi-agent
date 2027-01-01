use super::*;

use crate::merge_journal::{
    ATTEMPT_VERSION, HolderMatch, MergeAttempt, MergeAttemptRecord, MergeJournal, MergePhase,
    StartupCheck,
};

/// 一条被受理的合并记录，此刻能不能安全地放掉（spec §8.2）。
///
/// 抽成纯函数是为了让释放与"故障矩阵"用同一个判据：这五条里少任何一条都会
/// 变成"模型写个 done 就把门放走了"，而那正是旧行为的 bug。
pub(super) fn can_release_merge(
    phase: &MergePhase,
    pending: bool,
    accepted_on_tick: Option<u64>,
    tick_seq: u64,
    card_matches_and_finished: bool,
    thread: Option<&ThreadFacts>,
) -> bool {
    *phase == MergePhase::Accepted
        // 还有在飞的续跑动作:结果都没回来,谈不上结束。
        && !pending
        // 必须**晚于**受理那一拍。同一个 `driver/next` 请求里带的 idle 快照
        // 可能发生在结果生效之前,拿它当"已经停了"就是另一个早放。
        && accepted_on_tick.is_some_and(|accepted| tick_seq > accepted)
        && card_matches_and_finished
        && thread.is_some_and(|fact| fact.alive && fact.idle)
}

/// 一张卡合并时的**来源分支**。
///
/// 独立合并卡把 source 落在 `source_ref` 上；实现卡没有这个字段——它的分支是
/// `next_launch` 建 worktree 时按 `kanban/<slug>` 起的。于是「空」不等于「没有
/// 来源」,只等于「按规则推导」:把空串拼进 objective 会让模型去合一个不存在的
/// 分支,而这正是合并回合唯一一次的输入。
fn merge_source(card: &yi_agent_kanban_core::card::Card) -> String {
    card.source_ref
        .as_deref()
        .map(str::trim)
        .filter(|source| !source.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("kanban/{}", slugify(&card.id)))
}

/// 本拍宿主上报的会话事实里有没有这一个。
pub(super) fn thread_fact<'a>(
    threads: &'a [ThreadFacts],
    thread_id: &str,
) -> Option<&'a ThreadFacts> {
    threads.iter().find(|fact| fact.thread_id == thread_id)
}

/// 这条盘上的安全记录是否**属于**本次合并派发。
///
/// `Resume` 还要求记录里的 thread 绑定与派发身份逐字一致（派发时原会话被换掉
/// 的迟到回报必须对不上）；`Standalone` 的记录在成功回报前没有 thread，只看
/// `(card_id, action_id)`。调用方另需校验 `phase`（通常在同一个 `board.lock` 内）。
fn merge_attempt_belongs_to(record: &MergeAttemptRecord, merge: &PendingMergeAction) -> bool {
    record.action_id == merge.action_id
        && record.card_id == merge.card_id
        && match &merge.mode {
            MergeMode::Resume(ledger) => {
                record.thread_id.as_deref() == Some(ledger.thread_id.as_str())
            }
            MergeMode::Standalone => true,
        }
}

/// 合并队列的先后判据：置顶优先级优先（有优先级的排在无优先级之前，数值小的
/// 更靠前）；同一优先级档位内再按入队时刻 FIFO；同一时刻（旧数据没有时间戳）
/// 按 `order` 再按 `id` 兜底，保证每次挑中的都是同一张。
///
/// 这份比较**必须只有一处**：`promote_merge_queue` 用它挑队首，`list` 用它算
/// 页面上的名次，`merge_request` 用它算回报的 `position`。各写一份，页面上写着
/// 「第 1 位」的卡和真正被推进的卡就会分家。
pub(super) fn cmp_merge_queue_order(a: &Card, b: &Card) -> std::cmp::Ordering {
    (
        a.merge_priority.is_none(),
        a.merge_priority,
        a.merge_queued_at,
        a.order,
        &a.id,
    )
        .cmp(&(
            b.merge_priority.is_none(),
            b.merge_priority,
            b.merge_queued_at,
            b.order,
            &b.id,
        ))
}

/// `target` 前面还排着多少张 `MergeQueued` 卡（严格按 `cmp_merge_queue_order`）。
///
/// 注意两种呈现：`MergeRequest::Queued { position }` 是 **0-based 的前置数量**
/// （0 = 现在就是队首），而 `list()` 里的 `merge_queue_position` 是 **1-based 的
/// 展示序号**。它们同源（都数「排在我前面的」），但不要拿一个当另一个的入参。
fn merge_queue_ahead(board: &Board, target: &Card) -> usize {
    board
        .cards()
        .iter()
        .filter(|other| other.state == CardState::MergeQueued)
        .filter(|other| cmp_merge_queue_order(other, target) == std::cmp::Ordering::Less)
        .count()
}

/// 从一张卡解析出**可以安全异步删除**的 `yi-agent-rs/target`（spec §3.4）。
///
/// 纯函数：不落盘、不删任何东西，任何一条不满足就回 `None`。判据缺一不可：
/// 1. 只有 `done` 的**实现卡**才回收（合并卡从不拥有编译产物；其余状态说明
///    会话可能还在写这棵树）；
/// 2. `workdir` 的规范路径必须**严格**落在 `<project>/.worktrees/kanban` 之下
///    （kanban 根自己与主仓库根都不算某张卡的开发树）；
/// 3. `yi-agent-rs/target` 必须是真实目录（`symlink_metadata` 检查，符号链接一律
///    拒绝——跟着符号链接删就等于删它指向的那棵树），规范路径仍须落在 worktree
///    之内（挡住中间目录 `yi-agent-rs` 被换成逃逸符号链接），且不等于主检出的
///    `yi-agent-rs/target`。
pub(super) fn resolve_safe_card_target_dir(project_root: &Path, card: &Card) -> Option<PathBuf> {
    if card.state != CardState::Done || card.kind != CardKind::Implementation {
        return None;
    }
    let workdir = card.workdir.as_ref()?;
    let kanban_root = std::fs::canonicalize(project_root.join(".worktrees").join("kanban")).ok()?;
    let project_canon = std::fs::canonicalize(project_root).ok()?;
    let workdir_canon = std::fs::canonicalize(workdir).ok()?;

    if workdir_canon == kanban_root
        || workdir_canon == project_canon
        || !workdir_canon.starts_with(&kanban_root)
    {
        return None;
    }

    let target = workdir_canon.join("yi-agent-rs").join("target");
    let meta = std::fs::symlink_metadata(&target).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }

    let target_canon = std::fs::canonicalize(&target).ok()?;
    if !target_canon.starts_with(&workdir_canon) {
        return None;
    }
    if let Ok(main_target_canon) =
        std::fs::canonicalize(project_root.join("yi-agent-rs").join("target"))
        && target_canon == main_target_canon
    {
        return None;
    }

    Some(target_canon)
}

/// 在一条**独立的后台线程**里删掉已经校验过的卡片 `target`。
///
/// 永不阻塞这一拍，也不把错误抛给调用方：spawn 失败直接忽略（最坏就是没清），
/// 删除失败只记一行日志。`NotFound` 是并发清理下的正常结局，不算失败。
/// 目标目录已由 [`resolve_safe_card_target_dir`] 钉死为 worktree 内的
/// `yi-agent-rs/target`，因此不会碰到源码或 `.yi-agent/threads/threads.db`。
pub(super) fn spawn_card_target_cleanup(target_dir: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("kanban-target-cleanup".to_string())
        .spawn(move || {
            if let Err(err) = std::fs::remove_dir_all(&target_dir)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!(
                    "kanban: async cleanup failed for {}: {err}",
                    target_dir.display()
                );
            }
        });
}

/// 一张排队合并卡这一拍该怎么处置（`promote_merge_queue` 的分派结果）。
#[derive(Debug, Clone)]
enum MergeBinding {
    /// 回到原开发会话追加一轮。动作 id 由调用方填。
    Resume(ResumeLedger),
    /// 独立合并卡（没有实现计划）:沿用 `Launch`。
    Standalone,
    /// 这一拍先不派,但保留排队与顺位（例如宿主还不支持所需动作）。
    Defer { reason: String },
    /// 这一拍明显不可用（会话正忙）,连候选地位都让出去。
    Skip,
    /// 绑定本身有问题,只能交给人工。
    NeedsBinding { reason: String },
}

impl BoardService {
    /// 合并状态机（[`MergeJournal`]）绑定本项目的 `state_dir`。
    ///
    /// 所有对 `merge.lock` / `merge.lock.holder` / `merge.attempt.json` 的读写都
    /// 经它收口：锁顺序（`plugin.lock -> lease -> merge.lock -> board.lock`）与
    /// 放门顺序由它内化为 API 契约，`service/` 不再直接调底层原语。
    pub(super) fn merge_journal(&self) -> MergeJournal {
        MergeJournal::new(&self.state_dir)
    }

    /// 结算一次合并派发（[`PendingKind::Merge`]）的回报。
    ///
    /// 独立合并卡（[`MergeMode::Standalone`]）与实现卡续跑（[`MergeMode::Resume`]）
    /// 共用同一条骨架：
    ///
    /// - 先统一校验 `action_id`/`card_id`（`Resume` 还要求记录里的 thread 绑定与
    ///   派发身份逐字一致）。迟到的旧回报、串了线的回报一律整条忽略。
    /// - **成功**：盘上那条 `Pending` 记录经
    ///   [`MergeJournal::promote_to_accepted_in_board`] 在 `board.lock` 内升为
    ///   `Accepted`——与并发 `merge_recover` 串行化；`Standalone` 还要求回报带回
    ///   非空 thread id（并在同一次 `with_board` 里落 `card → thread` 映射），
    ///   `Resume` 要求回报的 thread id 等于原会话，否则转 `Uncertain`。升档成功后
    ///   才把 `merge_accepted_on_tick` 记成本拍（`can_release_merge` 靠它放门）。
    /// - **失败**：按 `MergeMode` 显式分流——`Standalone` 直接释放本次资源（记录
    ///   已不在时让 `merge_finish` 兜底）；`Resume` 的 `busy` 安全退回
    ///   `MergeQueued` 并保留原 `merge_queued_at`，绑定/投递错误交 `NeedsYou`，
    ///   未知错误转 `Uncertain` 保住安全门。
    pub(super) fn settle_merge_dispatch(
        &self,
        merge: &PendingMergeAction,
        result: &DriverResult,
        ok: bool,
    ) -> Result<(), String> {
        debug_assert_eq!(merge.action_id, result.action_id);
        let journal = self.merge_journal();
        let current = journal.read_attempt()?;
        // 安全记录必须仍是**我这一条**。别人的记录说明世界已经变了，这时唯一
        // 正确的动作是什么都不做（既不结算也不清门）。
        let matching = current
            .as_ref()
            .filter(|record| merge_attempt_belongs_to(record, merge));
        if ok {
            let Some(current) = matching else {
                eprintln!(
                    "yi-agent kanban: ignoring a result for {} that does not match the \
                     merge attempt on record",
                    merge.action_id
                );
                return Ok(());
            };
            // 成功后按模式校验回报带回的 thread id。
            let thread_id = match &merge.mode {
                MergeMode::Standalone => {
                    let thread_id = result
                        .thread_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty());
                    match thread_id {
                        Some(thread_id) => thread_id.to_string(),
                        None => {
                            // 会话确实起了，但它不在宿主的 `threads` 里，谁也对不上。
                            // 留一条 `Pending` 会让放门判据永远等不到，只能交人工。
                            eprintln!(
                                "yi-agent kanban: merge launch of {} reported ok without a \
                                 thread_id",
                                merge.card_id
                            );
                            return self.mark_merge_uncertain(
                                current,
                                "standalone merge launch reported ok without a thread_id",
                            );
                        }
                    }
                }
                MergeMode::Resume(ledger) => {
                    // 成功后必须回**原** thread id。回别的 id 等于把绑定写坏，按不安全处理。
                    if result.thread_id.as_deref() != Some(ledger.thread_id.as_str()) {
                        return self.mark_merge_uncertain(
                            current,
                            "the resume reported a different thread id than the card's own \
                             session",
                        );
                    }
                    ledger.thread_id.clone()
                }
            };
            let standalone = matches!(merge.mode, MergeMode::Standalone);
            let card_id = merge.card_id.clone();
            let action_id = merge.action_id.clone();
            let thread_id_for_record = thread_id.clone();
            // 升档必须在 `board.lock` 内完成：并发的 `merge_recover` 整段在
            // `with_board` 里，只有同一把锁才能保证它读不到一条它无权观察的中途状态。
            //
            // `with_board` 在闭包返回 `Ok(false)` 时**仍会落盘看板**，所以闭包内
            // 必须先取锁复验归属，再改 `board`：读到盘上那条（`~read_attempt()`）
            // 之后到拿到 `board.lock` 之间，记录可能已被 `merge_recover` 清掉、
            // 降级成 `Uncertain`，或换成了另一次动作。归属不符时立刻返回
            // `Ok(false)`，看板一字未改——绝不能在确认之前写 `card.thread_id`。
            let promoted = journal.with_board(|board, tx| {
                let owned = journal.read_attempt()?.is_some_and(|record| {
                    record.phase == MergePhase::Pending && merge_attempt_belongs_to(&record, merge)
                });
                if !owned {
                    return Ok(false);
                }
                // 独立合并卡先落 `card → thread` 映射（与旧路径同一顺序：映射在
                // 记录升档之前），再在同一把 `board.lock` 内升格安全记录。
                // 归属已在同一把锁内确认，`promote_to_accepted_in_board` 的
                // 身份/阶段校验不可能再失败（除 I/O 错误 → `?` 让闭包失败、不落盘）。
                if standalone {
                    board
                        .set_thread_id(&CardId::new(&card_id), thread_id)
                        .map_err(|error| error.to_string())?;
                }
                journal.promote_to_accepted_in_board(
                    tx,
                    &card_id,
                    &action_id,
                    Some(thread_id_for_record),
                )
            })?;
            if !promoted {
                // 盘上记录在读到之后换了归属（或已降级）：不认领这次成功，也不记受理拍。
                eprintln!(
                    "yi-agent kanban: merge attempt {action_id} changed before it could be accepted"
                );
                return Ok(());
            }
            let mut inner = self.lock();
            let tick = inner.driver_tick_seq;
            inner.merge_accepted_on_tick = Some(tick);
            return Ok(());
        }
        // 失败：按模式显式分流。
        match &merge.mode {
            MergeMode::Standalone => {
                if let Some(current) = matching {
                    // 会话没起来。记录还在时按 (card, action) 精确回收本次那条。
                    self.release_dispatch_resources(&current.card_id, &current.action_id);
                    return Ok(());
                }
                // 记录已经不在了（迟到的旧回报、或人工恢复过）。卡片状态不动——模型
                // 什么都没做，看板不该替它编一个。但名额可能仍在本进程手里（记录被
                // 外部清掉的情况），所以这里必须让 `merge_finish` 兜一次底：记录不
                // 存在时它会真的放门，否则本项目的合并门就永久卡死了。
                let _ = self.merge_finish(&merge.card_id);
                Ok(())
            }
            MergeMode::Resume(ledger) => {
                let Some(current) = matching else {
                    eprintln!(
                        "yi-agent kanban: ignoring a result for {} that does not match the \
                         merge attempt on record",
                        ledger.action_id
                    );
                    return Ok(());
                };
                match result.error_code.as_deref() {
                    // busy 证明指令**没进** prompt 通道：可以安全地把卡退回队列，
                    // 保留原入队时刻（与顺位），并清掉本次的门与安全记录。
                    Some("busy") => self.requeue_after_busy_merge(merge, ledger, current),
                    // 绑定不可用：再试也不会成功，交给人工。
                    Some("thread_not_found") | Some("workdir_missing") | Some("restore_failed") => {
                        self.hand_merge_to_human(
                            merge,
                            current,
                            &format!(
                                "the card's own session could not be resumed ({})",
                                result.error_code.as_deref().unwrap_or_default()
                            ),
                        )
                    }
                    // 明确没投递，但原因不是绑定：同样确定可以重试，交人工是为了一次
                    // 只说清一次，而不是让队列反复抖。
                    Some("delivery_failed") => self.hand_merge_to_human(
                        merge,
                        current,
                        "the merge instruction never reached the card's session",
                    ),
                    // 未知码 / 没有码：不知道有没有投递，只能保守阻塞。
                    other => self.mark_merge_uncertain(
                        current,
                        &format!(
                            "the resume failed without a recognised error code ({})",
                            other.unwrap_or("none reported")
                        ),
                    ),
                }
            }
        }
    }

    /// 结算一次 `ResumeForStale` 的回报。
    ///
    /// 成功**不**改卡片状态：卡片仍是 `Running`，宿主热表下一拍会把该会话观测为
    /// `loaded`，`stale` 随之消失。失败按错误码分流：`busy` 只说明原会话此刻已在
    /// 跑回合，取消本次待办但不覆盖正在跑的回合；其余失败（或 `thread_id` 不匹配）
    /// 交给人工，只写 `NeedsYou` + `detail`，不无限重试。
    pub(super) fn settle_resume_stale(
        &self,
        pending: &PendingAction,
        result: &DriverResult,
        ok: bool,
    ) -> Result<(), String> {
        let Some(ledger) = pending.resume.as_ref() else {
            return Err("a stale resume result arrived with no dispatch record".to_string());
        };
        if ok {
            if result.thread_id.as_deref() == Some(ledger.thread_id.as_str()) {
                return Ok(());
            }
            return self.hand_stale_resume_to_human(
                &pending.card_id,
                "the stale resume reported a different thread id than the card's own session",
            );
        }
        if result.error_code.as_deref() == Some("busy") {
            eprintln!(
                "yi-agent kanban: stale resume for {} was busy; the session is already running",
                pending.card_id
            );
            return Ok(());
        }
        let code = result.error_code.as_deref().unwrap_or("none reported");
        let error = result.error.as_deref().unwrap_or("no error message");
        self.hand_stale_resume_to_human(
            &pending.card_id,
            &format!(
                "could not resume the stale session for this card ({code}): {error}; \
                 open the session manually to continue"
            ),
        )
    }

    /// 失联恢复失败后交给人工：只在卡片仍 `Running` 时转为 `NeedsYou` 并写
    /// `detail`，不覆盖模型或用户已经写下的其他状态。
    fn hand_stale_resume_to_human(&self, card_id: &CardId, reason: &str) -> Result<(), String> {
        persist::with_board(&self.state_dir, |board| {
            let Some(live) = board.get(card_id) else {
                return Ok(());
            };
            if live.state != CardState::Running {
                return Ok(());
            }
            board
                .transition(card_id, CardState::NeedsYou)
                .map_err(|error| error.to_string())?;
            board
                .set_detail(card_id, Some(reason.to_string()))
                .map_err(|error| error.to_string())
        })
    }

    /// busy:退回 `MergeQueued`，**保留**原入队时刻与顺位。
    ///
    /// 只在卡确实还是本次派发推进去的 `Running` 且绑定没变时退。模型或用户
    /// 这一拍已经写了别的状态，就不覆盖他们的判断。
    fn requeue_after_busy_merge(
        &self,
        merge: &PendingMergeAction,
        ledger: &ResumeLedger,
        current: &MergeAttemptRecord,
    ) -> Result<(), String> {
        let id = CardId::new(merge.card_id.clone());
        let restored = persist::with_board(&self.state_dir, |board| {
            let Some(live) = board.get(&id).cloned() else {
                return Ok(false);
            };
            if live.state != CardState::Running
                || live.thread_id.as_deref() != Some(ledger.thread_id.as_str())
                || live.workdir.as_ref() != Some(&ledger.expected_workdir)
            {
                // 卡已经不在我留下的那个状态上了：不覆盖。
                return Ok(false);
            }
            board
                .transition(&id, CardState::MergeQueued)
                .map_err(|error| error.to_string())?;
            if let Some(live) = board.get_mut(&id) {
                // 原时刻与原置顶优先级：重排的卡不该因为等过一次就掉到队尾。
                live.restore_merge_queued(ledger.merge_queued_at, ledger.merge_priority);
            }
            Ok(true)
        })?;
        // 卡已不归本次处置：记录也必须留着，因为它可能已经投递给别的 attempt。
        if !restored {
            return self.mark_merge_uncertain(
                current,
                "a busy result arrived after the card left the dispatching state",
            );
        }
        self.release_dispatch_resources(&current.card_id, &current.action_id);
        Ok(())
    }

    /// IPC 写回失败（确定宿主未收到 `driver/next` 动作）时的合并派发原子回滚。
    ///
    /// 在单次 `board.lock`（`MergeJournal::with_board`）内校验：
    /// 1. 盘上 `merge.attempt.json` 仍属于本次 `(card_id, action_id)`（含 `Resume`
    ///    的 `thread_id` 一致性）且处于 `MergePhase::Pending`；
    /// 2. 卡片仍处于派发留下的 `Running` 且会话/工作树绑定未变；
    ///
    /// 满足后原子将卡片退回 `MergeQueued`（原样保留 `merge_queued_at` 与
    /// `merge_priority`）、清空 `detail` 并 CAS 删除 `Pending` 记录；随后在
    /// `board.lock` 外调用 `release_dispatch_resources` 清 holder 并释放 `merge_gate`
    /// 与并发租约。任意校验不通过或读盘失败时，保守不动、绝不拆门。
    pub(super) fn rollback_undelivered_merge(&self, merge: &PendingMergeAction) {
        let journal = self.merge_journal();
        let id = CardId::new(merge.card_id.clone());
        let rolled_back = journal.with_board(|board, tx| {
            let Some(current) = journal.read_attempt()? else {
                return Ok(false);
            };
            if current.phase != MergePhase::Pending || !merge_attempt_belongs_to(&current, merge) {
                return Ok(false);
            }
            let Some(live) = board.get(&id).cloned() else {
                return Ok(false);
            };
            let binding_matches = match &merge.mode {
                MergeMode::Resume(ledger) => {
                    live.thread_id.as_deref() == Some(ledger.thread_id.as_str())
                        && live.workdir.as_ref() == Some(&ledger.expected_workdir)
                }
                MergeMode::Standalone => live.thread_id == merge.thread_id,
            };
            if live.state != CardState::Running || !binding_matches {
                return Ok(false);
            }
            board
                .transition(&id, CardState::MergeQueued)
                .map_err(|error| error.to_string())?;
            if let Some(live) = board.get_mut(&id) {
                live.restore_merge_queued(merge.merge_queued_at, merge.merge_priority);
            }
            let _ = board.set_detail(&id, None);
            let cleared =
                journal.clear_if_matches_in_board(tx, &merge.card_id, &merge.action_id)?;
            if !cleared {
                // 校验与删除同在一把 `board.lock` 内，正常不可达；真发生时宁可
                // 中止整笔提交（`with_board` 不落盘看板），也不留半回滚的看板。
                return Err(format!(
                    "merge attempt changed concurrently while rolling back {}",
                    merge.action_id
                ));
            }
            Ok(true)
        });
        match rolled_back {
            Ok(true) => {
                self.release_dispatch_resources(&merge.card_id, &merge.action_id);
                eprintln!(
                    "yi-agent kanban: rolled back undelivered merge {} for {} to merge_queued",
                    merge.action_id, merge.card_id
                );
            }
            Ok(false) => {}
            Err(error) => eprintln!(
                "yi-agent kanban: failed to roll back undelivered merge {} for {}: {error}",
                merge.action_id, merge.card_id
            ),
        }
    }

    /// 合并派发超过最短拍数与墙钟窗口仍未收到宿主回报（不确定宿主是否已启动合并）：
    /// 绝不自动退回重派，只将仍处于 `Pending` 的记录降级为 `Uncertain` 并同步写入卡片
    /// `detail`，保留安全门与租约保护，交由既有的 `merge_recover` 人工核实恢复。
    pub(super) fn expire_unacknowledged_merge(
        &self,
        merge: &PendingMergeAction,
        ticks: u64,
        secs: u64,
    ) {
        let reason = format!(
            "merge action {} received no acknowledgement from host after {ticks} ticks ({secs}s); \
             cannot confirm whether the merge turn started — inspect repository state and run merge_recover",
            merge.action_id
        );
        let journal = self.merge_journal();
        let card_id = CardId::new(merge.card_id.clone());
        let marked = journal.with_board(|board, tx| {
            let transitioned = journal.mark_pending_uncertain_in_board(
                tx,
                &merge.card_id,
                &merge.action_id,
                &reason,
            )?;
            if transitioned && board.get(&card_id).is_some() {
                board
                    .set_detail(&card_id, Some(reason.clone()))
                    .map_err(|error| error.to_string())?;
            }
            Ok(transitioned)
        });
        match marked {
            Ok(true) => eprintln!(
                "yi-agent kanban: expired unacknowledged merge {} for {} -> uncertain",
                merge.action_id, merge.card_id
            ),
            Ok(false) => {}
            Err(error) => eprintln!(
                "yi-agent kanban: failed to expire unacknowledged merge {} for {}: {error}",
                merge.action_id, merge.card_id
            ),
        }
    }

    /// 确定不重试：交给人工，并清掉本次的资源与安全记录。
    fn hand_merge_to_human(
        &self,
        merge: &PendingMergeAction,
        current: &MergeAttemptRecord,
        reason: &str,
    ) -> Result<(), String> {
        let card_id = CardId::new(merge.card_id.clone());
        let _ = persist::with_board(&self.state_dir, |board| {
            if board
                .get(&card_id)
                .is_some_and(|live| live.state == CardState::Running)
            {
                board
                    .transition(&card_id, CardState::NeedsYou)
                    .map_err(|error| error.to_string())?;
            }
            board
                .set_detail(&card_id, Some(reason.to_string()))
                .map_err(|error| error.to_string())
        });
        let _ = self.mark_terminal(&merge.card_id, "needs_you", Some(reason));
        self.release_dispatch_resources(&current.card_id, &current.action_id);
        Ok(())
    }

    /// 标成不确定：**保留**安全门，只把原因说出来。
    ///
    /// 经 [`MergeJournal::mark_uncertain_in_board`] 在 `board.lock` 内做身份校验：
    /// 盘上那条记录若已换了归属（状态与 `(card, action)` 对不上），绝不覆盖别人的
    /// 安全门。
    fn mark_merge_uncertain(
        &self,
        current: &MergeAttemptRecord,
        reason: &str,
    ) -> Result<(), String> {
        let journal = self.merge_journal();
        let marked = journal.with_board(|_, tx| {
            journal.mark_uncertain_in_board(tx, &current.card_id, &current.action_id, reason)
        })?;
        if marked {
            eprintln!(
                "yi-agent kanban: merge attempt {} is uncertain: {reason}",
                current.action_id
            );
        } else {
            eprintln!(
                "yi-agent kanban: not marking merge attempt {} uncertain: \
                 the record on disk no longer belongs to this action",
                current.action_id
            );
        }
        Ok(())
    }

    /// 收回本次派发占的进程内资源（gate、租约）与磁盘上的安全记录。
    ///
    /// 全部经 [`MergeJournal::release_dispatch_resources`]：attempt 的「读-比-删」
    /// 在同一把 `board.lock` 内完成，只有确实属于本次的 `(card, action)` 才删；
    /// 盘上没有记录时仍会取出并释放本进程的 gate/lease（否则句柄永远留在
    /// `Inner` 里），属于别的 card/action 时什么都不碰。
    ///
    /// **绝不能在持有 `board.lock`（`with_board` 闭包内）时调用**——journal 自己会
    /// 取那把锁。当前所有调用点都在 `with_board` 已经返回之后。
    pub(super) fn release_dispatch_resources(&self, card_id: &str, action_id: &str) {
        let journal = self.merge_journal();
        // journal 只收一对 `(gate, lease)`，而本进程可能同时握着「合并专用名额」与
        // 这张卡早先的开发名额两份：多出来的那一份收进 `excess`，等 `take()` 返回
        // （已在 `Inner` 锁外）再 drop，绝不在持锁时放 OS 锁。
        let mut excess: Vec<Lease> = Vec::new();
        let released = journal.release_dispatch_resources(card_id, action_id, || {
            // 短 `Inner` 锁：只摘内存态句柄与受理拍；drop 由 journal 在锁外做。
            let mut inner = self.lock();
            inner.merge_accepted_on_tick = None;
            let gate = inner.merge_gate.take();
            let dev = inner.leases.remove(&CardId::new(card_id));
            let lease = match Self::take_merge_lease(&mut inner, card_id) {
                Some(merge_lease) => {
                    excess.extend(dev);
                    Some(merge_lease)
                }
                None => dev,
            };
            (gate, lease)
        });
        drop(excess);
        if let Err(error) = released {
            // 清不掉：安全门仍在，这是**正确**的保守结局，但必须让人看见。
            eprintln!("yi-agent kanban: {error}");
        }
    }

    /// 从 `Inner` 里摘出**属于 `card_id`** 的合并专用名额（`merge-slot.lock`）。
    ///
    /// 只清写着这张卡的那一把：`merge_lease` 若指向别的卡，一次迟到的清理绝不能
    /// 拆掉别人的名额（同 `release_dispatch_resources` 的归属纪律）。返回的
    /// `Lease` 必须由调用方在 `Inner` 锁外 drop——`flock` 释放是慢操作。
    fn take_merge_lease(inner: &mut Inner, card_id: &str) -> Option<Lease> {
        match inner.merge_lease.as_ref() {
            Some((held, _)) if held.0 == card_id => {
                inner.merge_lease.take().map(|(_, lease)| lease)
            }
            _ => None,
        }
    }

    /// 自动合并开启时，把所有未手动退队的 `AwaitingMerge` 卡片按 `(order, id)` 顺序排进合并队列。
    ///
    /// 先用只读严格读检查是否有候选卡，没有就直接返回，避免每拍空转写盘。
    pub(super) fn enqueue_auto_merges(&self) {
        let board = match persist::load_board_strict(&self.state_dir.join("board.json")) {
            Ok(board) => board,
            Err(error) => {
                eprintln!("yi-agent kanban: {error}");
                return;
            }
        };
        let has_candidate = board
            .cards()
            .iter()
            .any(|card| card.state == CardState::AwaitingMerge && !card.auto_merge_opt_out);
        if !has_candidate {
            return;
        }
        let now = chrono::Local::now();
        if let Err(error) = persist::with_board(&self.state_dir, |board| {
            let mut ids: Vec<(i64, CardId)> = board
                .cards()
                .iter()
                .filter(|card| card.state == CardState::AwaitingMerge && !card.auto_merge_opt_out)
                .map(|card| (card.order, card.id.clone()))
                .collect();
            ids.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for (_, id) in ids {
                board
                    .transition(&id, CardState::MergeQueued)
                    .map_err(|error| error.to_string())?;
                if let Some(card) = board.get_mut(&id) {
                    card.mark_merge_queued(now);
                }
            }
            Ok(())
        }) {
            eprintln!("yi-agent kanban: auto-merge enqueue failed: {error}");
        }
    }

    /// 看板快照（克隆）：一次决策取一份，避免边决策边读到漂移的状态。
    ///
    /// 直接读盘（`persist::read_board`）而不是读内存：board.json 是唯一真相
    /// （单源点），别的进程（CLI、另一个 daemon）可能刚刚改过它。
    /// 队列推进：把队首那张可用的合并卡交出去。
    ///
    /// 这里有两类卡,处置**必须不同**（spec §6.8）:
    ///
    /// - **实现卡**:回到它自己的开发会话(`ResumeAppend`)。合并是那张卡的最后一步,
    ///   上下文全在原会话里;另起一个会话去合并,等于让一个没有上下文的陌生人替
    ///   它收尾——这正是本需求要修的 bug。
    /// - **独立合并卡**(`kind == Merge`,没有实现计划):沿用 `Launch`。它的会话
    ///   只做合并,本来就没有"原会话"可回。
    ///
    /// **顺序**是"先名额、后 merge.lock"（spec §6.4）。反过来会占着合并锁
    /// 等额度,期间本项目所有合并都被堵住,而它们本可以排在后面等着。
    ///
    /// 这里拿的是**合并专用**名额（`merge-slot.lock`），不是开发池的
    /// `slot-*.lock`：两者互相独立，所以开发名额被占满时已经 `merge_queued` 的卡
    /// 照样能开跑（`driver_step` 也因此不再用 `budget > 0` 挡合并队列）。
    pub(super) fn promote_merge_queue(
        &self,
        capabilities: &DriverCapabilities,
        threads: &[ThreadFacts],
    ) -> Option<DriverAction> {
        // 严格读:一份读不懂的看板不能让本拍凭"看起来是空的"就什么都不做,
        // 更不能让后续写入覆盖它。直接报出来。
        let board = match persist::load_board_strict(&self.state_dir.join("board.json")) {
            Ok(board) => board,
            Err(error) => {
                eprintln!("yi-agent kanban: {error}");
                return None;
            }
        };
        let journal = self.merge_journal();
        // 已经有人在合并:holder 指向任何卡,本拍就不动。锁本身是判定依据,
        // 不另设 `Merging` 状态（spec §8）。
        match journal.read_holder_strict() {
            Ok(Some(_)) => return None,
            Ok(None) => {}
            Err(error) => {
                // 记录写坏了:门的归属不可知,不能当成"没人合并"。
                eprintln!("yi-agent kanban: {error}");
                return None;
            }
        }
        // 在飞的安全记录(含上一条还没结算的):本拍不派任何合并动作。
        // 它独立于卡片,所以卡被归档/清掉了也照样拦（spec §8.1）。
        match journal.read_attempt() {
            Ok(None) => {}
            Ok(Some(_)) => return None,
            Err(error) => {
                eprintln!("yi-agent kanban: {error}");
                return None;
            }
        }
        let mut candidates: Vec<Card> = board
            .cards()
            .iter()
            .filter(|card| card.state == CardState::MergeQueued)
            .cloned()
            .collect();
        if candidates.is_empty() {
            return None;
        }
        // FIFO 只看入队时刻;同一时刻（旧数据没有时间戳）按 order 再按 id 兜底,
        // 保证每拍挑中的是同一张。判据与 `list` 报出的名次共用一份。
        candidates.sort_by(cmp_merge_queue_order);
        let leases_dir = self.leases_dir.clone()?;
        for card in candidates {
            // 实现卡要先确认能回到原会话,否则连名额都不该拿:一张缺绑定的卡
            // 交给人工,而不是占着额度反复重试。
            let resume = match self.merge_binding(&card, capabilities, threads) {
                MergeBinding::Resume(ledger) => Some(ledger),
                MergeBinding::Standalone => None,
                MergeBinding::Defer { reason } => {
                    let _ = self.defer_merge(&card.id, &reason);
                    continue;
                }
                MergeBinding::Skip => {
                    // 这一拍明显不可用（会话正忙）:不占锁、不改时间,继续看后面的。
                    continue;
                }
                MergeBinding::NeedsBinding { reason } => {
                    let _ = self.mark_terminal(&card.id.0, "needs_you", Some(&reason));
                    // 退队时刻一并清掉,免得它下次又被当成"排了很久"的候选。
                    let _ = persist::with_board(&self.state_dir, |board| {
                        if let Some(live) = board.get_mut(&card.id) {
                            live.clear_merge_queued();
                        }
                        Ok(())
                    });
                    continue;
                }
            };
            // a) 合并名额。与开发池（`slot-*.lock`）分开：一张卡早先握着开发名额
            //    也不妨碍它这次拿合并名额，反之亦然。拿不到就整拍不推进——名额只有
            //    一把，换一张卡也一样拿不到，继续试只是白烧 CPU。
            let lease = lease::acquire_merge_slot_in(&leases_dir)?;
            // b) 合并锁。拿不到说明别的进程刚抢到:把本次新领的名额放回,换下一张。
            let gate = match journal.acquire_gate(&card.id.0) {
                Ok(MergeAttempt::Granted(lock)) | Ok(MergeAttempt::Reclaimed(lock)) => lock,
                Ok(MergeAttempt::Busy { .. }) => {
                    drop(lease);
                    continue;
                }
                Err(error) => {
                    // 记录读不懂 / 写不下:门的归属不可知,这一拍不能派合并。
                    // 只还本次名额,不动别人的记录。
                    eprintln!("yi-agent kanban: {error}");
                    drop(lease);
                    return None;
                }
            };
            // c) 目标树与 objective。
            let action_id = self.mint_action_id();
            let mode = match resume {
                Some(mut ledger) => {
                    ledger.action_id = action_id.clone();
                    MergeMode::Resume(ledger)
                }
                None => MergeMode::Standalone,
            };
            // 两条合并路径共用同一次提交/回滚骨架；落盘失败时安全门与名额都
            // 留着，本拍不再派别的，下一拍重来。
            return self.commit_merge_dispatch(&card, &action_id, mode, gate, lease);
        }
        None
    }

    /// 派发队首的手动「恢复失联实现卡」请求（至多一个动作）。
    ///
    /// 每份请求都做一次**二次重验**（严格 board + 观测 + 合并判定 + workdir 存在）：
    /// 用户可能刚打开会话让它回到热表、或卡片已转状态——那些情况安静跳过，不派
    /// 过期动作。宿主声明不支持 `resume_append` 时把卡转 `NeedsYou` 并说明原因，
    /// 继续看下一张，绝不退化成 `Launch`（那会新起替换会话）。
    ///
    /// 与 `promote_merge_queue` 一样，派发前必须先在全局租约池里拿到一个**机器
    /// 名额**：恢复后的续跑是一次真实的模型回合，吃的是同一份额度。没有名额
    /// 就整拍不推进、把请求放回队首；绝不无账号地交出去（跨实例配额会被超发）。
    pub(super) fn promote_stale_resume_queue(
        &self,
        limit: u16,
        capabilities: &DriverCapabilities,
    ) -> Option<DriverAction> {
        // 拿不到全局租约目录就不能派发（与 `promote_merge_queue` 同一条底线）：
        // 请求留在队里，下一拍再试，绝不做无账的派发。
        let leases_dir = self.leases_dir.clone()?;
        loop {
            // 短锁弹出队首，随即放锁再读盘。
            let card_id = {
                let mut inner = self.lock();
                inner.pending_stale_resumes.pop_front()?
            };
            let board = match persist::load_board_strict(&self.state_dir.join("board.json")) {
                Ok(board) => board,
                Err(error) => {
                    eprintln!("yi-agent kanban: {error}");
                    // 读不懂看板是暂时性故障：把请求放回队首，下一拍再试。
                    self.lock().pending_stale_resumes.push_front(card_id);
                    return None;
                }
            };
            let Some(card) = board.get(&card_id).cloned() else {
                continue;
            };
            if card.kind != CardKind::Implementation || card.state != CardState::Running {
                continue;
            }
            match self.card_is_merging(&card.id.0) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    eprintln!("yi-agent kanban: {error}");
                    self.lock().pending_stale_resumes.push_front(card_id);
                    return None;
                }
            }
            let observations = crate::observation::load(&self.state_dir);
            if crate::observation::stale(&card, &observations).is_none() {
                continue;
            }
            let thread_id = card
                .thread_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string);
            let workdir = card
                .workdir
                .clone()
                .filter(|workdir| !workdir.as_os_str().is_empty());
            let (Some(thread_id), Some(workdir)) = (thread_id, workdir) else {
                continue;
            };
            if !workdir.is_dir() {
                continue;
            }
            if !capabilities.supports("resume_append") {
                if let Err(error) = self.hand_stale_resume_to_human(
                    &card.id,
                    "the host does not declare the resume_append action; \
                     open the session manually to continue",
                ) {
                    eprintln!(
                        "yi-agent kanban: could not hand stale resume of {} to human: {error}",
                        card.id
                    );
                }
                continue;
            }
            let action_id = self.mint_action_id();
            let ledger = ResumeLedger {
                action_id: action_id.clone(),
                thread_id: thread_id.clone(),
                expected_workdir: workdir.clone(),
                merge_queued_at: None,
                merge_priority: None,
            };
            // a) 会话名额。已在飞的重复请求不领第二份；已经在跑的卡（观测仍说它
            //    占着槽）`reconcile_leases` 已经给它记过一份。拿不到名额就整拍
            //    不推进：池子满时换一张卡也一样拿不到，把请求放回队首，下一拍再试。
            let (already_in_flight, already_leased) = {
                let inner = self.lock();
                let already_in_flight = inner.pending_actions.values().any(|pending| {
                    pending.kind == PendingKind::ResumeForStale && pending.card_id == card.id
                });
                (already_in_flight, inner.leases.contains_key(&card.id))
            };
            if already_in_flight {
                continue;
            }
            let lease = if already_leased {
                None
            } else {
                match lease::acquire_in(&leases_dir, limit as usize) {
                    Some(lease) => Some(lease),
                    None => {
                        self.lock().pending_stale_resumes.push_front(card_id);
                        return None;
                    }
                }
            };
            // 名额与待办必须在**同一个短锁**里提交，且提交前重验在飞判重：另一拍
            // 可能刚插入同一张卡的 `ResumeForStale`，此时本次刚领的租约留到锁外
            // drop 并跳过，绝不覆盖既有动作，也不覆盖既有租约。
            let committed = {
                let mut inner = self.lock();
                let already_in_flight = inner.pending_actions.values().any(|pending| {
                    pending.kind == PendingKind::ResumeForStale && pending.card_id == card.id
                });
                if already_in_flight {
                    Err(lease)
                } else {
                    let excess = match lease {
                        Some(lease) => match inner.leases.entry(card.id.clone()) {
                            std::collections::hash_map::Entry::Occupied(_) => Some(lease),
                            std::collections::hash_map::Entry::Vacant(slot) => {
                                slot.insert(lease);
                                None
                            }
                        },
                        None => None,
                    };
                    let dispatched_at_tick = inner.driver_tick_seq;
                    inner.pending_actions.insert(
                        action_id.clone(),
                        PendingAction {
                            card_id: card.id.clone(),
                            kind: PendingKind::ResumeForStale,
                            resume: Some(ledger),
                            dispatched_at_tick,
                            dispatched_at: std::time::Instant::now(),
                        },
                    );
                    Ok(excess)
                }
            };
            match committed {
                Ok(excess) => drop(excess),
                Err(lease) => {
                    drop(lease);
                    continue;
                }
            }
            let plan_path = card.plan_path.display().to_string();
            let spec_path = card.spec_path.display().to_string();
            return Some(DriverAction::ResumeAppend {
                action_id,
                card_id: card.id.0.clone(),
                thread_id,
                workdir,
                objective: crate::tick::stale_resume_objective(
                    &card.id.0,
                    &plan_path,
                    &spec_path,
                    &self.state_dir,
                ),
                env: self.session_env(&card.id.0),
            });
        }
    }

    /// 这张合并卡该走哪条路。
    ///
    /// 返回值刻意把"跳过"与"交给人工"分开:前者是这一拍的临时状态（会话正忙）,
    /// 后者是已确定不可自动处理的绑定问题。把两者混在一起会让一张忙卡被错误地
    /// 标成 `needs_you`。
    fn merge_binding(
        &self,
        card: &Card,
        capabilities: &DriverCapabilities,
        threads: &[ThreadFacts],
    ) -> MergeBinding {
        if card.kind == CardKind::Merge {
            return MergeBinding::Standalone;
        }
        // 能力先于预算:旧宿主不声明 `resume_append` 时,这一拍就算有余量也不能
        // 交出它执行不了的动作,更不能退化成 `Launch`（那会切断上下文）。
        if !capabilities.supports("resume_append") {
            return MergeBinding::Defer {
                reason: "the host does not declare the `resume_append` action; \
                         upgrade the host (and restart the old daemon) so an authorized \
                         merge can continue in this card's own session"
                    .to_string(),
            };
        }
        let thread_id = card
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let workdir = card.workdir.clone();
        let (thread_id, workdir) = match (thread_id, workdir) {
            (Some(thread_id), Some(workdir)) => (thread_id.to_string(), workdir),
            _ => {
                // 不猜、不去别的目录找一个"看着像"的会话。缺绑定就只能人工处理。
                return MergeBinding::NeedsBinding {
                    reason: "this card has no bound development session (thread id or \
                             workdir is missing), so its authorized merge cannot continue \
                             in the original conversation; resume it by hand"
                        .to_string(),
                };
            }
        };
        // 观测说它活着且不空闲:很可能还在跑,这一拍不打断它。缺观测是允许的——
        // 最终由宿主的 busy 判断兜底（spec §6.2）。
        if let Some(fact) = thread_fact(threads, &thread_id)
            && fact.alive
            && !fact.idle
        {
            return MergeBinding::Skip;
        }
        MergeBinding::Resume(ResumeLedger {
            action_id: String::new(),
            thread_id,
            expected_workdir: workdir,
            merge_queued_at: card.merge_queued_at,
            merge_priority: card.merge_priority,
        })
    }

    /// 合并派发的最后一次重验与落盘（两条合并路径的公共骨架）。
    ///
    /// 模式差异只有两处：
    ///
    /// - 目标树：`Standalone` 把目标树写进卡片 `workdir`（新会话在目标树里起），
    ///   安全记录的 `expected_workdir` 也是目标树；`Resume` 的 `workdir` 是原开发
    ///   树（回原会话用），目标树只进 objective 与记录里的 `expected_workdir`。
    /// - 前置校验：`Resume` 保留强 CAS（卡仍是 `MergeQueued`、`thread_id` /
    ///   `workdir` / `merge_queued_at` 逐字未变）；`Standalone` 只要求卡仍是
    ///   `MergeQueued`。
    ///
    /// **全部在 `board.lock` 内**（[`MergeJournal::with_board`]）：先做前置校验、
    /// 再经 [`MergeJournal::record_pending_in_board`] 落 `Pending` 安全记录、最后
    /// 才在内存里把卡迁到 `Running` 并清 `merge_queued_at`。`with_board` 只在闭包
    /// 返回 `Ok` 后落盘看板，于是「安全记录先落 → 看板 `Running` 后落」是同一次
    /// 提交：中途崩溃留下「有记录 + 卡未 `Running`」，重启保守阻塞而不是重派。
    /// 任一失败都按 CAS 清掉可能已写下的记录并放回 gate/lease。
    fn commit_merge_dispatch(
        &self,
        card: &Card,
        action_id: &str,
        mode: MergeMode,
        gate: MergeLock,
        lease: Lease,
    ) -> Option<DriverAction> {
        let journal = self.merge_journal();
        // 目标树要在写记录**之前**准备好：准备失败就不该留下任何安全记录。
        // 合并在这棵树里做；`Resume` 的开发树只用来定位原会话。
        //
        // `base` 只算一次：派发失败时要 CAS 清掉安全记录，而 objective 也要用它。
        let base = card
            .base_ref
            .clone()
            .unwrap_or_else(|| crate::merge::default_branch(&self.project_root));
        let target = match merge::prepare(&self.project_root, &base) {
            Ok(tree) => tree.path,
            Err(error) => {
                eprintln!(
                    "yi-agent kanban: cannot prepare a tree for {}: {error}",
                    card.id.0
                );
                // 门刚拿到、记录还没写；按 CAS 清理并只清本进程自己的 holder
                // （`release_dispatch_resources` 在无记录时用 `(card, 本进程 pid)`
                // 判据，与旧路径逐字一致）。
                self.clear_failed_merge_commit(&journal, &card.id.0, action_id);
                drop(gate);
                drop(lease);
                return None;
            }
        };
        let merge = match &mode {
            MergeMode::Resume(ledger) => PendingMergeAction {
                action_id: action_id.to_string(),
                card_id: card.id.0.clone(),
                merge_queued_at: ledger.merge_queued_at,
                merge_priority: ledger.merge_priority,
                // 实现卡安全记录的 workdir 快照是**原开发树**（`ResumeAppend` 的
                // 定位目录）；目标树只进 objective。放门判据拿它比对卡片绑定。
                expected_workdir: ledger.expected_workdir.clone(),
                thread_id: Some(ledger.thread_id.clone()),
                mode: mode.clone(),
            },
            MergeMode::Standalone => PendingMergeAction {
                action_id: action_id.to_string(),
                card_id: card.id.0.clone(),
                merge_queued_at: card.merge_queued_at,
                merge_priority: card.merge_priority,
                expected_workdir: target.clone(),
                thread_id: card.thread_id.clone(),
                mode: mode.clone(),
            },
        };
        let record = MergeAttemptRecord {
            version: ATTEMPT_VERSION,
            action_id: action_id.to_string(),
            card_id: card.id.0.clone(),
            thread_id: merge.thread_id.clone(),
            expected_workdir: merge.expected_workdir.clone(),
            phase: MergePhase::Pending,
            merge_queued_at: merge.merge_queued_at,
            merge_priority: merge.merge_priority,
            reason: None,
        };
        let card_id = card.id.clone();
        let staged = journal.with_board(|board, tx| {
            // 前置校验（CAS）：卡仍是 MergeQueued；`Resume` 还要求绑定与原入队
            // 时间都没被换过——迟到的旧派发绝不能把别的动作写进记录。
            let live = board
                .get(&card_id)
                .cloned()
                .ok_or_else(|| "the card disappeared while dispatching".to_string())?;
            if live.state != CardState::MergeQueued {
                return Err(format!("the card is {:?}, not merge_queued", live.state));
            }
            if let MergeMode::Resume(ledger) = &mode {
                if live.thread_id.as_deref() != Some(ledger.thread_id.as_str()) {
                    return Err("the card's session binding changed while dispatching".to_string());
                }
                if live.workdir.as_ref() != Some(&ledger.expected_workdir) {
                    return Err("the card's workdir changed while dispatching".to_string());
                }
                if live.merge_queued_at != ledger.merge_queued_at {
                    return Err("the card's queue position changed while dispatching".to_string());
                }
            }
            // 安全记录必须**先**写：先只在内存里迁移，`with_board` 只在闭包返回
            // `Ok` 时才把看板落盘，于是「安全记录先落 → 看板 Running 后落」是同一
            // 次提交。反过来（先写 Running）会留下一个没有记录、却已经在跑的合并。
            journal
                .record_pending_in_board(tx, &record)
                .map_err(|error| format!("could not record the merge attempt: {error}"))?;
            board
                .transition(&card_id, CardState::Running)
                .map_err(|error| error.to_string())?;
            // 退队标记与 `Running` 在**同一次提交**里落地：两次 `with_board` 会留下
            // 一个「已 Running、还带着 merge_queued_at」的中间窗口。
            if let Some(live) = board.get_mut(&card_id) {
                live.clear_merge_queued();
            }
            // 独立合并卡：新会话在目标树里起，卡片本身也要记住这棵树。
            if matches!(mode, MergeMode::Standalone) {
                board
                    .set_workdir(&card_id, target.clone())
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        });
        if let Err(error) = staged {
            // 看板没提交 = `Running` 没落盘；动作也没交出去，名额与 holder 都不留。
            // 记录可能已经写进去了（失败发生在写记录之后），这里**能确认**动作没交
            // 出去，所以按 spec §8.1 的允许做一次 CAS 清理（只删自己那条）。
            self.clear_failed_merge_commit(&journal, &card.id.0, action_id);
            eprintln!(
                "yi-agent kanban: could not start the merge for {}: {error}",
                card.id
            );
            drop(gate);
            drop(lease);
            return None;
        }
        // 记录与 `Running` 都已落盘，现在才把动作交出去。
        //
        // 防御：提交内存态前重验合并门仍空着。`promote_merge_queue` 全程不持锁，
        // 同一进程的另一拍理论上可能已经拿到门；此时**不能**覆盖它。按 CAS 清掉
        // 本次刚写的记录与 holder，把门和名额丢在锁外，返回 `None`。
        let committed = {
            let mut inner = self.lock();
            if inner.merge_gate.is_some() {
                Err((gate, lease))
            } else {
                inner.merge_gate = Some(gate);
                // 合并名额进 `merge_lease`（**不是** `leases`）：`leases` 是开发池的
                // 账，`reconcile_leases` 按它收放。被替换的旧名额留到锁外 drop——
                // `Lease` 的 drop 会走 `flock` 释放，持 `Inner` 做这件事正是本分支
                // 要消灭的违约。
                let replaced = inner.merge_lease.replace((card_id.clone(), lease));
                let dispatched_at_tick = inner.driver_tick_seq;
                inner.pending_actions.insert(
                    action_id.to_string(),
                    PendingAction {
                        card_id: card_id.clone(),
                        kind: PendingKind::Merge(merge.clone()),
                        // 合并身份全在 `PendingMergeAction` 里。
                        resume: None,
                        dispatched_at_tick,
                        dispatched_at: std::time::Instant::now(),
                    },
                );
                Ok(replaced)
            }
        };
        let replaced = match committed {
            Ok(replaced) => replaced,
            Err((gate, lease)) => {
                eprintln!(
                    "yi-agent kanban: merge gate already occupied while committing {}",
                    card.id
                );
                self.clear_failed_merge_commit(&journal, &card.id.0, action_id);
                drop(gate);
                drop(lease);
                return None;
            }
        };
        drop(replaced);
        Some(self.merge_dispatch_action(card, &merge, &base, &target, action_id))
    }

    /// 派发提交失败后的回滚：只 CAS 清掉本次刚写下的安全记录并释放自己的 holder。
    ///
    /// 动作**没有**交出去（动作在提交成功后才交），所以按 spec §8.1 的允许做一次
    /// CAS 清理；`gate` / `lease` 由调用方在锁外 drop。走
    /// [`MergeJournal::release_dispatch_resources`]：只有记录确实属于本次
    /// `(card, action)`（或根本没写下去）才动它，绝不拆别人的安全门。
    fn clear_failed_merge_commit(&self, journal: &MergeJournal, card_id: &str, action_id: &str) {
        if let Err(error) = journal.release_dispatch_resources(card_id, action_id, || (None, None))
        {
            eprintln!("yi-agent kanban: {error}");
        }
    }

    /// 把一次已提交的合并派发翻译成宿主动作。
    ///
    /// `Resume` → `ResumeAppend`（回原会话，`workdir` 是原开发树）；
    /// `Standalone` → `Launch`（新会话在目标树里起）。
    fn merge_dispatch_action(
        &self,
        card: &Card,
        merge: &PendingMergeAction,
        base: &str,
        target: &Path,
        action_id: &str,
    ) -> DriverAction {
        let source = merge_source(card);
        match &merge.mode {
            MergeMode::Resume(ledger) => DriverAction::ResumeAppend {
                action_id: ledger.action_id.clone(),
                card_id: card.id.0.clone(),
                thread_id: ledger.thread_id.clone(),
                workdir: ledger.expected_workdir.clone(),
                objective: crate::tick::queued_merge_objective(
                    &card.id.0,
                    &source,
                    base,
                    &ledger.expected_workdir,
                    target,
                    &self.state_dir,
                ),
                env: self.session_env(&card.id.0),
            },
            MergeMode::Standalone => DriverAction::Launch {
                action_id: action_id.to_string(),
                driver_project: self.project_root.to_string_lossy().into_owned(),
                driver_ref: card.id.0.clone(),
                card_id: card.id.0.clone(),
                objective: crate::tick::queued_merge_objective(
                    &card.id.0,
                    card.source_ref.as_deref().unwrap_or_default(),
                    base,
                    &card.workdir.clone().unwrap_or_default(),
                    target,
                    &self.state_dir,
                ),
                workdir: target.to_path_buf(),
                title: String::new(),
                env: self.session_env(&card.id.0),
            },
        }
    }

    /// 记下"这张卡这一拍先不动"的原因,但不反复刷盘/刷日志（spec §5.2）。
    fn defer_merge(&self, card_id: &CardId, reason: &str) -> Result<(), String> {
        persist::with_board(&self.state_dir, |board| {
            let current = board
                .get(card_id)
                .and_then(|card| card.detail.clone())
                .unwrap_or_default();
            if current == reason {
                return Ok(());
            }
            board
                .set_detail(card_id, Some(reason.to_string()))
                .map_err(|error| error.to_string())
        })
    }

    /// 申请一次合并名额。
    ///
    /// 名额由 `<state_dir>/merge.lock`（`flock`）承载，**持有者记录**另落一个小
    /// 文件说明「谁在合」。合并跨会话、持续数分钟，所以锁的 fd 必须存进 `Inner`
    /// 一直活着，直到 `merge_finish` 放掉——随函数返回就等于没锁。
    ///
    /// 上一位持有者崩在两次写之间时，`flock` 已经由内核释放，而 holder 记录里的
    /// pid 也查无此人：视为残留，直接接管。
    ///
    /// 不做 git 校验：分支存不存在、能不能合，是模型的判断，不是插件的。
    /// 把卡放进本项目的合并队列。**只改状态，不拿 `merge.lock`**——抢锁是 daemon
    /// 在开跑那一拍的事（`promote_merge_queue`）。申请与执行分开，「排队」才有
    /// 地方存在：名额忙时卡就一直在队列里，且能被人看见排在第几。
    pub fn merge_request(&self, card_id: &str) -> Result<MergeRequest, String> {
        let id = CardId::new(card_id);
        persist::with_board(&self.state_dir, |board| {
            let Some(card) = board.get(&id).cloned() else {
                return Ok(MergeRequest::Denied(format!("unknown card: {card_id}")));
            };
            // 已在队列里：幂等，报告当前名次。绝不能重写时间戳——那等于让重复
            // 申请把自己排到队尾。名次判据与 `promote_merge_queue` / `list` 共用
            // `cmp_merge_queue_order`：时间戳相同（或同为 `None` 的旧数据）时按
            // `order` 再按 `id` 兜底，否则「回报的名次」会和「真被推进的那张」分家。
            if card.state == CardState::MergeQueued {
                return Ok(MergeRequest::Queued {
                    position: merge_queue_ahead(board, &card),
                });
            }
            // 授权的唯一入口：用户发话 → 模型跑这个动词。所以卡必须已经
            // 「活儿干完了」(`awaiting_merge`)。别的状态说明调用方走错了路，
            // 报清当前状态让它自己纠正——尤其是排队中的实现卡，它必须先在
            // 会话里干活。
            if card.state != CardState::AwaitingMerge {
                return Ok(MergeRequest::Denied(format!(
                    "card {card_id} is {:?}, not awaiting_merge",
                    card.state
                )));
            }
            board
                .transition(&id, CardState::MergeQueued)
                .map_err(|error| error.to_string())?;
            if let Some(card) = board.get_mut(&id) {
                card.mark_merge_queued(chrono::Local::now());
                card.auto_merge_opt_out = false;
            }
            // 名次落在**写入之后**再数：入队时刻就是名次的第一个排序键，写之前
            // 只能猜。判据与幂等分支、`promote_merge_queue`、`list` 共用同一份。
            let queued = board
                .get(&id)
                .cloned()
                .ok_or_else(|| format!("card {card_id} vanished right after being queued"))?;
            Ok(MergeRequest::Queued {
                position: merge_queue_ahead(board, &queued),
            })
        })
    }

    /// 退队。**只在 `MergeQueued` 上生效**——这个前置条件是它与 `set_state` 的
    /// 全部区别。队列由 daemon 每拍自动推进，若退队走无条件写，就会在「用户反悔」
    /// 与「daemon 跑了下一拍」之间留下竞态：卡可能已被推进到 `Running`，那时再改
    /// 回去会与一个正在跑的合并回合打架。两边对同一张卡的判定互斥，就没有这个窗口。
    pub fn merge_cancel(&self, card_id: &str) -> Result<(), String> {
        let id = CardId::new(card_id);
        persist::with_board(&self.state_dir, |board| {
            let Some(card) = board.get(&id).cloned() else {
                return Err(format!("unknown card: {card_id}"));
            };
            if card.state != CardState::MergeQueued {
                return Err(format!(
                    "card {card_id} is {:?}, not merge_queued; there is nothing to cancel",
                    card.state
                ));
            }
            board
                .transition(&id, CardState::AwaitingMerge)
                .map_err(|error| error.to_string())?;
            if let Some(card) = board.get_mut(&id) {
                card.clear_merge_queued();
                card.auto_merge_opt_out = true;
            }
            Ok(())
        })
    }

    /// 将一张处于 `MergeQueued` 的卡片置顶到合并队列首位（成为下一个合并的卡片）。
    ///
    /// 只修改 `merge_priority`，不篡改真实入队时间 `merge_queued_at`。
    /// 已是队首时幂等返回 `Ok(0)`。
    pub fn merge_prioritize(&self, card_id: &str) -> Result<usize, String> {
        let id = CardId::new(card_id);
        persist::with_board(&self.state_dir, |board| {
            let Some(card) = board.get(&id).cloned() else {
                return Err(format!("unknown card: {card_id}"));
            };
            if card.state != CardState::MergeQueued {
                return Err(format!(
                    "card {card_id} is {:?}, not merge_queued; only queued merges can be prioritized",
                    card.state
                ));
            }
            if merge_queue_ahead(board, &card) == 0 {
                return Ok(0);
            }
            let min_priority = board
                .cards()
                .iter()
                .filter(|other| other.state == CardState::MergeQueued)
                .filter_map(|other| other.merge_priority)
                .min()
                .unwrap_or(0);
            if let Some(target) = board.get_mut(&id) {
                target.merge_priority = Some(min_priority.saturating_sub(1));
            }
            Ok(0)
        })
    }

    /// 用户手动请求「恢复并继续」一张失联（`stale`）的实现卡。
    ///
    /// 这是**唯一**的准入入口：插件永不自动触发失联恢复。校验按固定顺序进行，
    /// 返回 `Ok(Denied(reason))` 说明请求被规则拒绝（不是 I/O 失败）；读取
    /// `board.json` / 合并安全记录失败时返回 `Err`，绝不把坏记录猜成「没在合并」。
    ///
    /// 通过校验后只登记到进程内 `pending_stale_resumes`（幂等），真正的派发在
    /// 下一次 `driver_step` 的 `promote_stale_resume_queue` 里。
    pub fn resume_stale(&self, card_id: &str) -> Result<ResumeStaleRequest, String> {
        let board = persist::load_board_strict(&self.state_dir.join("board.json"))?;
        let observations = crate::observation::load(&self.state_dir);
        let id = CardId::new(card_id);
        let Some(card) = board.get(&id) else {
            return Ok(ResumeStaleRequest::Denied(format!(
                "unknown card: {card_id}"
            )));
        };
        if card.kind != CardKind::Implementation {
            return Ok(ResumeStaleRequest::Denied(
                "only implementation cards can be resumed from stale".to_string(),
            ));
        }
        if card.state != CardState::Running {
            return Ok(ResumeStaleRequest::Denied(
                "card is not running".to_string(),
            ));
        }
        if self.card_is_merging(card_id)? {
            return Ok(ResumeStaleRequest::Denied(
                "card is currently merging".to_string(),
            ));
        }
        if crate::observation::stale(card, &observations).is_none() {
            return Ok(ResumeStaleRequest::Denied(
                "card session is not stale".to_string(),
            ));
        }
        let thread_id = card
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let workdir = card
            .workdir
            .as_ref()
            .filter(|workdir| !workdir.as_os_str().is_empty());
        let (Some(_thread_id), Some(workdir)) = (thread_id, workdir) else {
            return Ok(ResumeStaleRequest::Denied(
                "card is missing thread_id or workdir".to_string(),
            ));
        };
        if !workdir.is_dir() {
            return Ok(ResumeStaleRequest::Denied(
                "card workdir does not exist".to_string(),
            ));
        }
        // 短锁：只碰内存态，不在这里做任何磁盘 I/O。
        let mut inner = self.lock();
        let already_queued = inner.pending_stale_resumes.contains(&id)
            || inner.pending_actions.values().any(|pending| {
                pending.kind == PendingKind::ResumeForStale && pending.card_id == id
            });
        if !already_queued {
            inner.pending_stale_resumes.push_back(id);
        }
        drop(inner);
        Ok(ResumeStaleRequest::Queued)
    }

    /// 这张卡此刻是否正在合并（严格版，与 `list()` 的 `merging` 派生同口径）。
    ///
    /// - 有安全记录：只有 `Pending` / `Accepted` 且 `card_id` 匹配才算正在合并；
    ///   `Uncertain` 不是一轮正在跑的合并。
    /// - 没有安全记录：holder 指向这张卡仍按正在合并算（旧版留下的唯一凭据）。
    /// - 任一记录写坏：返回 `Err`，绝不猜成「没在合并」。
    fn card_is_merging(&self, card_id: &str) -> Result<bool, String> {
        let journal = self.merge_journal();
        match journal.read_attempt()? {
            Some(record) => Ok(
                matches!(record.phase, MergePhase::Pending | MergePhase::Accepted)
                    && record.card_id == card_id,
            ),
            None => {
                let holder = journal.read_holder_strict()?;
                Ok(holder.is_some_and(|holder| holder.card_id == card_id))
            }
        }
    }

    /// 卡片是否已经**明确收尾**，这是自动放门的前提之一。
    ///
    /// 只认模型/用户明确写下的收尾状态。`Running` 与所有排队态（`PreQueued` /
    /// `Queued` / `MergeQueued`）都不算：它们要么说明活儿还没干完，要么说明还有
    /// 一次合并排在前面。旧判据是「只要不再是 `Running`」，于是模型早写一个
    /// `done`、或卡片退回合队列，都能把还在写目标树的合并放走（spec §3.2）。
    fn is_merge_settled_state(state: CardState) -> bool {
        matches!(
            state,
            CardState::Done
                | CardState::Failed
                | CardState::Cancelled
                | CardState::NeedsYou
                | CardState::AwaitingMerge
        )
    }

    /// 在线恢复一条 `Uncertain` 的合并记录（spec §3.3 A）。
    ///
    /// 与离线 [`MergeJournal::recover_offline`] 的区别只在**谁来执行**：
    /// 这里由运行中的 daemon 在自己的 `plugin.lock` 下完成，因此不必先停进程——
    /// 而桌面端的监督器会在几百毫秒内把停掉的 daemon 拉起来，离线路径在那种
    /// 环境下几乎必然撞上「插件还在运行」。
    ///
    /// 四条拒绝理由都不能省：
    /// 1. 目标状态只能是 `done` / `needs_you`（其余状态等于让界面替模型编结论）；
    /// 2. 主仓库不能有进行中的 git 事务（那说明目标树可能正被写坏）；
    /// 3. 记录必须存在、且已经是 `Uncertain`（不许打断 `Pending` / `Accepted`）；
    /// 4. `card_id` 与 `action_id` 必须双双对上（否则清的是别人的账）。
    ///
    /// 卡片仍 `Running` 时必须由调用方明确二选一：恢复一张还在跑的卡，等于替模型
    /// 决定这次合并的结局。
    pub fn merge_recover(
        &self,
        card_id: &str,
        action_id: &str,
        target_state: Option<CardState>,
    ) -> Result<MergeRecoverOutcome, String> {
        if let Some(state) = target_state
            && !matches!(state, CardState::Done | CardState::NeedsYou)
        {
            return Err(format!(
                "merge_recover only allows target_state `done` or `needs_you`, got {state:?}"
            ));
        }
        match crate::merge::check_target_git_clean(&self.project_root)? {
            crate::merge::TargetGitState::Clean => {}
            crate::merge::TargetGitState::InProgress(markers) => {
                return Err(format!(
                    "main repository still has in-progress git state ({}); finish or abort \
                     that git operation first",
                    markers.join(", ")
                ));
            }
        }
        let id = CardId::new(card_id);
        let journal = self.merge_journal();
        // 整段在 `board.lock` 内（`with_board`）：并发的合并结算也必须经同一把锁
        // 做阶段迁移，二者因此串行化，不会互相读到中途状态。
        let final_state = journal.with_board(|board, tx| {
            // 4) 记录必须存在、已是 `Uncertain`、且 `card_id`/`action_id` 双双对上。
            journal.require_uncertain(card_id, action_id)?;
            let next_state = match board.get(&id).map(|card| card.state) {
                Some(CardState::Running) => {
                    let target = target_state.ok_or_else(|| {
                        format!(
                            "{card_id} is still running; choose `done` or `needs_you` to recover"
                        )
                    })?;
                    board
                        .transition(&id, target)
                        .map_err(|error| error.to_string())?;
                    if target.is_terminal() {
                        board
                            .set_detail(&id, None)
                            .map_err(|error| error.to_string())?;
                    }
                    Some(target)
                }
                Some(existing) => {
                    // 已收尾的卡：可以与终态冲突的选择必须拒绝（终态不可复活那条
                    // 规则的 CLI 说法），一致的重复选择则无所谓。
                    if let Some(target) = target_state
                        && existing.is_terminal()
                        && existing != target
                    {
                        return Err(format!(
                            "card {card_id} is already terminal ({existing:?}) and cannot change \
                             to {target:?}"
                        ));
                    }
                    Some(existing)
                }
                // 卡已被归档/清掉：人已经核对过，允许清记录（与离线恢复同一条底线）。
                None => None,
            };
            if !journal.clear_if_matches_in_board(tx, card_id, action_id)? {
                return Err(format!(
                    "merge attempt {action_id} for {card_id} changed before it could be cleared"
                ));
            }
            Ok(next_state)
        })?;
        // 短锁只摘内存态：`MergeLock` / `Lease` 是 OS 锁句柄，drop 即 `flock`
        // 释放，必须留到锁外。合并专用名额与这张卡早先的开发名额一并归还：
        // 只还其中一个，另一个就永远留在本进程手里。
        let (gate, leases) = {
            let mut inner = self.lock();
            inner.merge_accepted_on_tick = None;
            let gate = inner.merge_gate.take();
            let dev = inner.leases.remove(&id);
            let merge = Self::take_merge_lease(&mut inner, card_id);
            (gate, [merge, dev])
        };
        // 记录已经清了，holder 才能清；只清写着这张卡的那条（别人的门不碰）。
        journal.clear_holder_if_card_matches(card_id);
        drop(gate);
        drop(leases);
        // 锁全部放掉之后才回收编译产物：一张 `done` 卡的合并树这时才算真正收尾。
        if final_state == Some(CardState::Done) {
            self.cleanup_done_card_target(card_id);
        }
        Ok(MergeRecoverOutcome {
            card_id: card_id.to_string(),
            action_id: action_id.to_string(),
            card_state: final_state,
        })
    }

    /// 释放合并名额。**不碰 git、不改卡片状态**。
    ///
    /// 合并成没成由模型自己看 git 判断并 `state <card> done`；这里只回答「名额
    /// 还在不在我手上」。`Cleared` 表示本进程根本没持有名额（别人的合并、或
    /// 已经释放过一次），不是错误。
    pub fn merge_finish(&self, card_id: &str) -> Result<MergeFinish, String> {
        // 安全记录还在:这一轮有没有结束不是调用方说了算。daemon 会在
        // 「匹配结果之后的一拍、匹配会话明确 idle」时自己放门。
        //
        // 读盘在锁外：安全记录不属于 `Inner`，也不该让整拍陪着等一次文件 I/O。
        let journal = self.merge_journal();
        let attempt = journal.read_attempt()?;
        if attempt.is_some() {
            // 在飞（无论是不是这张卡的账）：零副作用，不碰 holder、不碰 gate。
            return Ok(MergeFinish::Waiting);
        }
        // 短锁：只把 gate 与合并专用名额交出来，随即放锁。
        let (gate, lease) = {
            let mut inner = self.lock();
            let gate = inner.merge_gate.take();
            let lease = Self::take_merge_lease(&mut inner, card_id);
            (gate, lease)
        };
        let Some(gate) = gate else {
            // 本进程没有名额。但记录的持有者可能已经死了（崩溃、或被换掉了）：
            // 那是条无从释放的残留，留着只会让 `list` 永远显示 `[merging]`、
            // 让用户以为还有人在合。`flock` 本身由内核释放，清记录是安全的。
            drop(lease);
            journal.clear_stale_holder(card_id);
            return Ok(MergeFinish::Cleared);
        };
        // 只清自己那份记录：holder 若已指向别人，别把别人的账抹了。
        journal.clear_holder_if_card_matches(card_id);
        // 锁外放 OS 锁：`drop` 会走 `flock` 释放，不能让 `inner` 等它。
        drop(gate);
        drop(lease);
        Ok(MergeFinish::Released)
    }

    /// 合并回合结束后放掉本进程持有的名额。
    ///
    /// **必须由 daemon 自己做。** 名额是 `flock` 的 fd，只能被持有它的进程释放；
    /// 合并回合一跑完，会话里那句 `merge-finish` 落在**另一个进程**里，只会拿到
    /// `cleared`，锁还在 daemon 手里。若这里不回收，本项目此后再也合并不了，
    /// 而界面上只会看到一张「没在合并」的卡和一个永远被占的名额。
    ///
    /// 判定只看卡片自己写下的状态：模型把合并收尾成 `done` / `failed` /
    /// `needs_you`（或退回 `awaiting_merge`）就说明这一轮结束了。
    pub(super) fn release_gate_when_the_merge_is_over(
        &self,
        threads: &[ThreadFacts],
        tick_seq: u64,
    ) {
        // 先看盘上的安全记录:它才是"这一轮到底结束没有"的真相。旧版只凭
        // "卡不再是 Running"就放门,模型早写一个 `done` 就能把还在写目标树的
        // 合并回合放走（spec §8.2）。
        let journal = self.merge_journal();
        let record = match journal.read_attempt() {
            Ok(Some(record)) => record,
            Ok(None) => {
                // 没有安全记录:那是旧版抛下的 holder。只做"死了就清"的回收,
                // 不凭它推断任何合并已经结束。
                return;
            }
            Err(error) => {
                eprintln!("yi-agent kanban: {error}");
                return;
            }
        };
        let card_id = CardId::new(record.card_id.clone());
        let board = match persist::load_board_strict(&self.state_dir.join("board.json")) {
            Ok(board) => board,
            Err(error) => {
                eprintln!("yi-agent kanban: {error}");
                return;
            }
        };
        // 卡不存在:无从证明 git 子进程已经停。保留记录,等人工核对。
        let Some(card) = board.get(&card_id) else {
            return;
        };
        // "卡确实收尾了"= 存在、绑定的 thread/workdir 都没被换过、且已进入一个
        // **明确的收尾状态**。绑定变了说明这张卡已经在过另一种生活,本次记录不再
        // 是它的；排队态（含 `MergeQueued`）不是收尾,`Running` 更不是。
        let binding_holds = card.thread_id.as_deref() == record.thread_id.as_deref()
            && card.workdir.as_ref() == Some(&record.expected_workdir);
        let finished = binding_holds && Self::is_merge_settled_state(card.state);
        // 只认**这个** thread 的观测:别的会话 idle 不能证明它在写的那棵树停了。
        let fact = record
            .thread_id
            .as_deref()
            .and_then(|thread_id| thread_fact(threads, thread_id));
        // 本进程还有合并动作在飞（`PendingKind::Merge`：实现卡续跑，或独立合并
        // 卡的首次 Launch）: 结果都没回来,谈不上结束。
        //
        // 手动恢复失联卡（`ResumeForStale`）**不是**合并回合:它在合并门之外
        // 走，不该让一个已经跑完的合并门一直等它。
        let pending = self
            .lock()
            .pending_actions
            .values()
            .any(|pending| matches!(pending.kind, PendingKind::Merge(_)));
        let accepted_on_tick = self.lock().merge_accepted_on_tick;
        if can_release_merge(
            &record.phase,
            pending,
            accepted_on_tick,
            tick_seq,
            finished,
            fact,
        ) {
            self.release_settled_merge_gate(&record);
            return;
        }
        // 重启后原会话已经卸载:它在宿主账上再也不会变成 idle，等下去只会永远卡住。
        // 这一轮到底结束了没有，只能由**主仓库的 git 状态**回答——卡片收尾 + 没有
        // 进行中的 git 事务，就是同一件事的客观证据（spec §3.2 A）。
        //
        // 注意这里**不**把 `fact == None`（还没收到该会话的观测）当成卸载：
        // 「没观测到」不等于「确认没了」，那会把一个可能还在写的合并放走。
        if record.phase == MergePhase::Accepted
            && !pending
            && accepted_on_tick.is_some_and(|accepted| tick_seq > accepted)
            && finished
            && fact.is_some_and(|fact| !fact.alive)
        {
            match crate::merge::check_target_git_clean(&self.project_root) {
                Ok(crate::merge::TargetGitState::Clean) => {
                    self.release_settled_merge_gate(&record);
                }
                Ok(crate::merge::TargetGitState::InProgress(markers)) => {
                    self.mark_merge_uncertain(
                        &record,
                        &format!(
                            "merge session unloaded while main repo still has in-progress git \
                             state: {}",
                            markers.join(", ")
                        ),
                    )
                    .ok();
                }
                Err(error) => {
                    self.mark_merge_uncertain(
                        &record,
                        &format!("merge session unloaded and git state check failed: {error}"),
                    )
                    .ok();
                }
            }
        }
        // 该收尾了却没有足够证据（卡片还 `Running`、绑定变了、或还没收到观测）:
        // 不能放门，也不必急着降级——真正的降级由上面那条「会话已卸载」分支做。
    }

    /// 「这一轮结束了」的唯一放门序列：CAS 删记录 → 清内存 gate/序号/租约 →
    /// CAS 清 holder → 清卡片判词。
    ///
    /// 抽出来是因为有两条入口（`alive && idle` 与「会话卸载 + 仓库干净」）必须
    /// **逐字一致**：任何一处少清一样，下一次合并就会带着别人的残留往下走。
    /// 先清记录是关键顺序——清不掉说明记录已经换了归属，绝不能继续清后面的东西。
    ///
    /// 合并专用名额（`merge_lease`）与这张卡早先的开发名额一并在锁外归还：合并不
    /// 再从 `leases` 里取名额，漏清 `merge_lease` 就等于把合并通道永久堵死。
    fn release_settled_merge_gate(&self, record: &MergeAttemptRecord) {
        let journal = self.merge_journal();
        // 交给 journal 的只有一对 `(gate, lease)`；这张卡若同时握着开发名额，
        // 多出来的那份收进 `excess`，等 `take()` 返回（`Inner` 锁外）再 drop。
        let mut excess: Vec<Lease> = Vec::new();
        // `release_if_matches` 内化全部放门顺序：`board.lock` 内 CAS 删记录 →
        // 仅当确实删掉自己的记录才在短 `Inner` 锁里取出 gate/lease → 仍持 gate 时
        // 按 `(card, 本进程 pid)` CAS 清 holder → 锁外 drop。CAS 未命中时什么都不碰。
        let released = journal.release_if_matches(
            &record.card_id,
            &record.action_id,
            HolderMatch::OwnPid,
            || {
                let mut inner = self.lock();
                let gate = inner.merge_gate.take();
                inner.merge_accepted_on_tick = None;
                let dev = inner.leases.remove(&CardId::new(record.card_id.clone()));
                let lease = match Self::take_merge_lease(&mut inner, &record.card_id) {
                    Some(merge_lease) => {
                        excess.extend(dev);
                        Some(merge_lease)
                    }
                    None => dev,
                };
                (gate, lease)
            },
        );
        drop(excess);
        match released {
            Ok(true) => {
                if let Err(error) = persist::with_board(&self.state_dir, |board| {
                    board
                        .set_detail(&CardId::new(record.card_id.clone()), None)
                        .map_err(|error| error.to_string())
                }) {
                    eprintln!("yi-agent kanban: {error}");
                }
                // 门已经放掉（`release_if_matches` 在锁外 drop 了 gate/lease）：
                // 这才轮到回收这张卡的编译产物，绝不能在放门之前动手。
                self.cleanup_done_card_target(&record.card_id);
            }
            Ok(false) => {}
            Err(error) => eprintln!("yi-agent kanban: {error}"),
        }
    }

    /// 放门之后，回收一张 `done` 卡开发树里的 `yi-agent-rs/target`（spec §3.4）。
    ///
    /// 只负责「读卡 → 校验 → 起后台线程」：安全判据全在
    /// [`resolve_safe_card_target_dir`] 里，读盘或校验失败一律只是不清——
    /// 回收是尽力而为的卫生工作，绝不能反过来让放门/恢复失败。
    fn cleanup_done_card_target(&self, card_id: &str) {
        let board = match persist::load_board_strict(&self.state_dir.join("board.json")) {
            Ok(board) => board,
            Err(error) => {
                eprintln!("yi-agent kanban: {error}");
                return;
            }
        };
        let Some(card) = board.get(&CardId::new(card_id)) else {
            return;
        };
        if let Some(target) = resolve_safe_card_target_dir(&self.project_root, card) {
            spawn_card_target_cleanup(target);
        }
    }

    /// 启动时遇到 `Pending` 残留：要么自动收敛，要么降级为带原因的 `Uncertain`。
    ///
    /// 自动收敛的判据是三条同时成立，缺一条都必须阻塞：
    /// 1. `board.json` 严格可读（读不懂就不能假定卡片状态）；
    /// 2. 卡片存在且已进入明确收尾状态（`Running` / 排队态都不算）；
    /// 3. 主仓库没有任何进行中的 git 事务（探测失败也算不安全）。
    ///
    /// 为什么先清记录再清 holder：记录是「安全门」本身，holder 只是显示与旧版
    /// 恢复凭据。记录清不掉（CAS 对不上）说明它已经换了归属，此时更不能动 holder。
    fn settle_pending_attempt_on_startup(
        &self,
        record: &MergeAttemptRecord,
    ) -> Result<Option<String>, String> {
        let pending_label = format!(
            "a merge attempt for {} was still pending when the plugin restarted \
             (action {})",
            record.card_id, record.action_id
        );
        // 1) 卡片状态。读不懂看板就不能假定「它已经收尾」。
        let board = match persist::load_board_strict(&self.state_dir.join("board.json")) {
            Ok(board) => board,
            Err(error) => {
                return self.demote_pending_attempt(
                    record,
                    &format!("{pending_label}; the board could not be read: {error}"),
                );
            }
        };
        // 2) 只有明确收尾的卡才算「那一轮结束了」。
        let Some(card) = board.get(&CardId::new(record.card_id.clone())) else {
            return self.demote_pending_attempt(
                record,
                &format!("{pending_label}; its card is no longer on the board"),
            );
        };
        if !Self::is_merge_settled_state(card.state) {
            return self.demote_pending_attempt(
                record,
                &format!("{pending_label}; its card is still {:?}", card.state),
            );
        }
        // 3) 主仓库必须干净。
        match crate::merge::check_target_git_clean(&self.project_root) {
            Ok(crate::merge::TargetGitState::Clean) => {
                // 启动结算走 `release_if_matches`：只有 CAS **确实删掉了自己那条**
                // 记录才清 holder。记录已经换了归属时绝不动别人的安全门（spec §1 隐患 #1）。
                let journal = self.merge_journal();
                let cleared = journal.release_if_matches(
                    &record.card_id,
                    &record.action_id,
                    HolderMatch::AnyCardMatch,
                    || (None, None),
                )?;
                if !cleared {
                    let reason = format!(
                        "a merge attempt for {} was still pending when the plugin restarted \
                         (action {}), but the record changed before it could be settled; \
                         merges stay blocked until the new owner settles it",
                        record.card_id, record.action_id
                    );
                    eprintln!("yi-agent kanban: {reason}");
                    return Ok(Some(reason));
                }
                eprintln!(
                    "yi-agent kanban: settled a leftover pending merge attempt for {} \
                     (action {}): the card is {:?} and the main repo is clean",
                    record.card_id, record.action_id, card.state
                );
                Ok(None)
            }
            Ok(crate::merge::TargetGitState::InProgress(markers)) => self.demote_pending_attempt(
                record,
                &format!(
                    "{pending_label}; the main repo still has in-progress git state: {}",
                    markers.join(", ")
                ),
            ),
            Err(error) => self.demote_pending_attempt(
                record,
                &format!("{pending_label}; the git state check failed: {error}"),
            ),
        }
    }

    /// 把一条 `Pending` 残留降级为带原因的 `Uncertain`，并返回**同一句**原因。
    ///
    /// 落盘与返回值逐字相同是刻意的：操作者看到的那句话就是记录里的那句话，
    /// 排障时不必在两个措辞之间对照。
    fn demote_pending_attempt(
        &self,
        record: &MergeAttemptRecord,
        reason: &str,
    ) -> Result<Option<String>, String> {
        let reason = format!("{reason}; merges are blocked until it is confirmed by hand");
        self.mark_merge_uncertain(record, &reason)?;
        Ok(Some(reason))
    }

    /// daemon 启动时的合并安全检查与**接管**（spec §8.3 / 本需求 §3.1）。
    ///
    /// **只能由 daemon 在取得 `plugin.lock` 之后、开始回答查询之前调用。**
    /// 不能放进 `BoardService::new`：CLI 也会构造 service，那样一次 `list` 就会
    /// 把一个活跃 attempt 标成 uncertain、误伤正在合并的项目。
    ///
    /// 三种结局：
    ///
    /// - 没有残留 → `Ok(None)`；
    /// - 无法自动结算（`Pending` 已降级 / `Uncertain` / 孤儿 holder）→
    ///   `Ok(Some(reason))`，本项目所有合并继续阻塞，等人工核对；
    /// - 上一进程已经受理（`Accepted`）→ **接管**：非阻塞地重新取得
    ///   `merge.lock`（holder 刷新为本进程 pid），并把 `merge_accepted_on_tick`
    ///   记为 `Some(0)`。
    ///
    /// 为什么 `Some(0)` 是安全的：`driver_tick_seq` 在新进程里从 `0` 开始，第一次
    /// `driver_step` 推进到 `1`，于是 `can_release_merge` 的 `tick_seq > accepted`
    /// 依然成立——受理发生在上一进程，任何新进程收到的宿主观测都严格晚于它。
    /// 这样重启路径复用同一个纯判据，不必为它单开一条分支。
    ///
    /// 接管失败（锁被别的活进程持有 / 锁 I/O 出错）时降级为 `Uncertain`：不能
    /// 假装拿到了名额，而那条记录的归属又确实不明。
    pub fn recover_merge_attempt_on_startup(&self) -> Result<Option<String>, String> {
        let journal = self.merge_journal();
        match journal.recover_on_startup()? {
            StartupCheck::Clear => Ok(None),
            StartupCheck::Blocked(reason) => Ok(Some(reason)),
            // 派发写到一半就重启：动作可能已交出、也可能没有。能不能自动收敛，
            // 取决于「卡片是否已明确收尾」与「主仓库是否干净」——这两份上下文只有
            // 本层有，所以 `inspect_on_startup` 原样把记录交上来（spec §3.2 B）。
            StartupCheck::Pending(record) => self.settle_pending_attempt_on_startup(&record),
            StartupCheck::Adopted(record) => {
                match journal.acquire_gate(&record.card_id) {
                    Ok(MergeAttempt::Granted(lock)) | Ok(MergeAttempt::Reclaimed(lock)) => {
                        // 被替换的 gate 留到锁外 drop：它的 drop 会走 `flock`
                        // 释放，持 `Inner` 做这件事是违约。
                        let replaced = {
                            let mut inner = self.lock();
                            let replaced = inner.merge_gate.replace(lock);
                            // 见函数注释：新进程的第一拍是 1，严格晚于它。
                            inner.merge_accepted_on_tick = Some(0);
                            replaced
                        };
                        drop(replaced);
                        Ok(Some(format!(
                            "adopted in-flight accepted merge attempt for {} (action {}); \
                             waiting for the session to finish and become idle",
                            record.card_id, record.action_id
                        )))
                    }
                    Ok(MergeAttempt::Busy { card_id, pid }) => {
                        let reason = format!(
                            "a merge attempt for {} was accepted before restart (action {}), \
                             but the merge gate is held by pid {pid} ({card_id}); marked uncertain",
                            record.card_id, record.action_id
                        );
                        self.mark_merge_uncertain(&record, &reason)?;
                        Ok(Some(reason))
                    }
                    Err(error) => {
                        let reason = format!(
                            "could not adopt merge gate for {} (action {}): {error}; \
                             marked uncertain",
                            record.card_id, record.action_id
                        );
                        self.mark_merge_uncertain(&record, &reason)?;
                        Ok(Some(reason))
                    }
                }
            }
        }
    }

    /// 看板上未被占用的合并卡 id（供 dispatch / CLI 共用）。
    pub fn next_free_merge_id(&self, source: &str, base: &str) -> String {
        persist::read_board(&self.state_dir)
            .next_free_merge_id(source, base)
            .0
    }

    /// 未被占用的预排队卡 id（供 dispatch / CLI 共用）。
    ///
    /// 走 core 的合体分配器：它既看看板、也看 `inbox/` 里尚未消费的投递
    /// （见 `inbox::next_free_prequeued_id` 的注释）。
    pub fn next_free_prequeued_id(&self, title: &str, now: DateTime<Local>) -> String {
        yi_agent_kanban_core::inbox::next_free_prequeued_id(
            &persist::read_board(&self.state_dir),
            &self.state_dir,
            title,
            now,
        )
        .0
    }
}
