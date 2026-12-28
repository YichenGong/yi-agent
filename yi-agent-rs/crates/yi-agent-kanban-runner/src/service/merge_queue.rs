use super::*;

/// 一条被受理的合并记录，此刻能不能安全地放掉（spec §8.2）。
///
/// 抽成纯函数是为了让释放与"故障矩阵"用同一个判据：这五条里少任何一条都会
/// 变成"模型写个 done 就把门放走了"，而那正是旧行为的 bug。
pub(super) fn can_release_merge(
    phase: &crate::merge_attempt::MergePhase,
    pending: bool,
    accepted_on_tick: Option<u64>,
    tick_seq: u64,
    card_matches_and_finished: bool,
    thread: Option<&ThreadFacts>,
) -> bool {
    *phase == crate::merge_attempt::MergePhase::Accepted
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
fn thread_fact<'a>(threads: &'a [ThreadFacts], thread_id: &str) -> Option<&'a ThreadFacts> {
    threads.iter().find(|fact| fact.thread_id == thread_id)
}

/// 合并队列的先后判据：FIFO 只看入队时刻；同一时刻（旧数据没有时间戳）按
/// `order` 再按 `id` 兜底，保证每次挑中的都是同一张。
///
/// 这份比较**必须只有一处**：`promote_merge_queue` 用它挑队首，`list` 用它算
/// 页面上的名次，`merge_request` 用它算回报的 `position`。各写一份，页面上写着
/// 「第 1 位」的卡和真正被推进的卡就会分家。
pub(super) fn cmp_merge_queue_order(a: &Card, b: &Card) -> std::cmp::Ordering {
    (a.merge_queued_at, a.order, &a.id).cmp(&(b.merge_queued_at, b.order, &b.id))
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
    /// 结算一次独立合并卡（`LaunchForMerge`）的回报。
    ///
    /// 独立合并卡与实现卡的关键差别：`dispatch_standalone` 写安全记录时还**没有**
    /// `thread_id`（新会话要等宿主回报），所以记录是 `Pending`。这条回报就是那个
    /// 缺口：
    ///
    /// - **成功**：落 `card_id → thread_id` 映射，把记录升到 `Accepted` 并回填
    ///   `thread_id`，再把 `merge_accepted_on_tick` 记成本拍。少了任何一步，记录都
    ///   会停在 `Pending`，而 `can_release_merge` 只对 `Accepted` 放门——这个项目的
    ///   合并门就再也开不了局。
    /// - **失败**：会话从没起来，记录与名额都不该留着。这里**不能**用
    ///   `merge_finish`：记录还在时它只回 `Waiting`，名额会永久卡在本进程。
    ///
    /// 两条分支都先证明这条回报属于**盘上那一条**记录（`card` + `action` 都对得上），
    /// 迟到的旧回报对不上时什么都不做。
    pub(super) fn settle_standalone_merge(
        &self,
        pending: &PendingAction,
        result: &DriverResult,
        ok: bool,
    ) -> Result<(), String> {
        let current = crate::merge_attempt::read(&self.state_dir)?;
        let matching = current
            .as_ref()
            .filter(|rec| rec.action_id == result.action_id && rec.card_id == pending.card_id.0);
        if ok {
            let thread_id = result
                .thread_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let Some(thread_id) = thread_id else {
                // 会话确实起了，但它不在宿主的 `threads` 里，谁也对不上。留一条
                // `Pending` 会让放门判据永远等不到，只能交人工。
                eprintln!(
                    "yi-agent kanban: merge launch of {} reported ok without a thread_id",
                    pending.card_id
                );
                if let Some(current) = matching {
                    return self.mark_merge_uncertain(
                        current,
                        "standalone merge launch reported ok without a thread_id",
                    );
                }
                return Ok(());
            };
            // 盘上那条记录对不上（迟到的旧回报、或人工恢复过）：整条忽略。
            // 卡片映射也不写——写它等于把一张卡的 thread 记到另一次动作上。
            let Some(current) = matching else {
                return Ok(());
            };
            persist::with_board(&self.state_dir, |board| {
                board
                    .set_thread_id(&pending.card_id, thread_id.to_string())
                    .map_err(|error| error.to_string())
            })?;
            let accepted = crate::merge_attempt::MergeAttemptRecord {
                thread_id: Some(thread_id.to_string()),
                phase: crate::merge_attempt::MergePhase::Accepted,
                ..current.clone()
            };
            crate::merge_attempt::save(&self.state_dir, &accepted)?;
            let mut inner = self.lock();
            let tick = inner.driver_tick_seq;
            inner.merge_accepted_on_tick = Some(tick);
            return Ok(());
        }
        // 失败：会话没起来。记录还在时按 (card, action) 精确回收本次那条。
        if let Some(current) = matching {
            self.release_dispatch_resources(&current.card_id, &current.action_id);
            return Ok(());
        }
        // 记录已经不在了（迟到的旧回报、或人工恢复过）。卡片状态不动——模型什么
        // 都没做，看板不该替它编一个。但名额可能仍在本进程手里（记录被外部清掉
        // 的情况），所以这里必须让 `merge_finish` 兜一次底：记录不存在时它会真的
        // 放门，否则本项目的合并门就永久卡死了。
        let _ = self.merge_finish(&pending.card_id.0);
        Ok(())
    }

    /// 结算一次 `ResumeAppend` 的回报。
    ///
    /// 成功**不**写卡片状态:那张卡的状态是模型自己声明的（`state --self`）,
    /// 插件替它翻成 `done` 就等于篡改事实。成功只意味着"指令进到 prompt 了",
    /// 于是把安全记录从 `Pending` 升到 `Accepted`,并记下**第几拍**受理——清理
    /// 还要等一拍之后的 idle 观测（spec §8.2）。
    pub(super) fn settle_resume_merge(
        &self,
        pending: &PendingAction,
        result: &DriverResult,
        ok: bool,
    ) -> Result<(), String> {
        let Some(ledger) = pending.resume.as_ref() else {
            return Err("a resume result arrived with no dispatch record".to_string());
        };
        // 安全记录必须仍是**我这一条**。别人的记录说明世界已经变了,
        // 这时唯一正确的动作是什么都不做(既不结算也不清门)。
        let Some(current) = crate::merge_attempt::read(&self.state_dir)? else {
            return Ok(());
        };
        if current.action_id != ledger.action_id
            || current.card_id != pending.card_id.0
            || current.thread_id.as_deref() != Some(ledger.thread_id.as_str())
        {
            eprintln!(
                "yi-agent kanban: ignoring a result for {} that does not match the \
                 merge attempt on record",
                ledger.action_id
            );
            return Ok(());
        }
        if ok {
            // 成功后必须回**原** thread id。回别的 id 等于把绑定写坏,按不安全处理。
            if result.thread_id.as_deref() != Some(ledger.thread_id.as_str()) {
                return self.mark_merge_uncertain(
                    &current,
                    "the resume reported a different thread id than the card's own session",
                );
            }
            let accepted = crate::merge_attempt::MergeAttemptRecord {
                phase: crate::merge_attempt::MergePhase::Accepted,
                ..current
            };
            crate::merge_attempt::save(&self.state_dir, &accepted)?;
            let mut inner = self.lock();
            let tick = inner.driver_tick_seq;
            inner.merge_accepted_on_tick = Some(tick);
            return Ok(());
        }
        match result.error_code.as_deref() {
            // busy 证明指令**没进** prompt 通道:可以安全地把卡退回队列,
            // 保留原入队时刻(与顺位),并清掉本次的门与安全记录。
            Some("busy") => self.requeue_after_busy_merge(pending, ledger, &current),
            // 绑定不可用:再试也不会成功,交给人工。
            Some("thread_not_found") | Some("workdir_missing") | Some("restore_failed") => self
                .hand_merge_to_human(
                    pending,
                    &current,
                    &format!(
                        "the card's own session could not be resumed ({})",
                        result.error_code.as_deref().unwrap_or_default()
                    ),
                ),
            // 明确没投递,但原因不是绑定:同样确定可以重试,交人工是为了一次
            // 只说清一次,而不是让队列反复抖。
            Some("delivery_failed") => self.hand_merge_to_human(
                pending,
                &current,
                "the merge instruction never reached the card's session",
            ),
            // 未知码 / 没有码:不知道有没有投递,只能保守阻塞。
            other => self.mark_merge_uncertain(
                &current,
                &format!(
                    "the resume failed without a recognised error code ({})",
                    other.unwrap_or("none reported")
                ),
            ),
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

    /// busy:退回 `MergeQueued`,**保留**原入队时刻与顺位。
    ///
    /// 只在卡确实还是本次派发推进去的 `Running` 且绑定没变时退。模型或用户
    /// 这一拍已经写了别的状态,就不覆盖他们的判断。
    fn requeue_after_busy_merge(
        &self,
        pending: &PendingAction,
        ledger: &ResumeLedger,
        current: &crate::merge_attempt::MergeAttemptRecord,
    ) -> Result<(), String> {
        let id = pending.card_id.clone();
        let restored = persist::with_board(&self.state_dir, |board| {
            let Some(live) = board.get(&id).cloned() else {
                return Ok(false);
            };
            if live.state != CardState::Running
                || live.thread_id.as_deref() != Some(ledger.thread_id.as_str())
                || live.workdir.as_ref() != Some(&ledger.expected_workdir)
            {
                // 卡已经不在我留下的那个状态上了:不覆盖。
                return Ok(false);
            }
            board
                .transition(&id, CardState::MergeQueued)
                .map_err(|error| error.to_string())?;
            if let Some(live) = board.get_mut(&id) {
                // 原时刻:重排的卡不该因为等过一次就掉到队尾。
                match ledger.merge_queued_at {
                    Some(at) => live.mark_merge_queued(at),
                    None => live.clear_merge_queued(),
                }
            }
            Ok(true)
        })?;
        // 卡已不归本次处置:记录也必须留着,因为它可能已经投递给别的 attempt。
        if !restored {
            return self.mark_merge_uncertain(
                current,
                "a busy result arrived after the card left the dispatching state",
            );
        }
        self.release_dispatch_resources(&current.card_id, &current.action_id);
        Ok(())
    }

    /// 确定不重试:交给人工，并清掉本次的资源与安全记录。
    fn hand_merge_to_human(
        &self,
        pending: &PendingAction,
        current: &crate::merge_attempt::MergeAttemptRecord,
        reason: &str,
    ) -> Result<(), String> {
        let _ = persist::with_board(&self.state_dir, |board| {
            if board
                .get(&pending.card_id)
                .is_some_and(|live| live.state == CardState::Running)
            {
                board
                    .transition(&pending.card_id, CardState::NeedsYou)
                    .map_err(|error| error.to_string())?;
            }
            board
                .set_detail(&pending.card_id, Some(reason.to_string()))
                .map_err(|error| error.to_string())
        });
        let _ = self.mark_terminal(&pending.card_id.0, "needs_you", Some(reason));
        self.release_dispatch_resources(&current.card_id, &current.action_id);
        Ok(())
    }

    /// 标成不确定:**保留**安全门，只把原因说出来。
    fn mark_merge_uncertain(
        &self,
        current: &crate::merge_attempt::MergeAttemptRecord,
        reason: &str,
    ) -> Result<(), String> {
        let uncertain = crate::merge_attempt::MergeAttemptRecord {
            phase: crate::merge_attempt::MergePhase::Uncertain,
            reason: Some(reason.to_string()),
            ..current.clone()
        };
        crate::merge_attempt::save(&self.state_dir, &uncertain)?;
        eprintln!(
            "yi-agent kanban: merge attempt {} is uncertain: {reason}",
            current.action_id
        );
        Ok(())
    }

    /// 收回本次派发占的进程内资源（gate、租约）与磁盘上的安全记录。
    ///
    /// **只清属于本次的东西**:安全记录走 CAS（card + action 都对上才删）,
    /// holder 走 CAS（card + 本进程 pid）。别人的记录一概不碰。
    pub(super) fn release_dispatch_resources(&self, card_id: &str, action_id: &str) {
        let cleared = crate::merge_attempt::clear_if_matches(&self.state_dir, card_id, action_id);
        if let Err(error) = cleared {
            // 清不掉:安全门仍在,这是**正确**的保守结局,但必须让人看见。
            eprintln!("yi-agent kanban: {error}");
        }
        let (gate, lease) = {
            let mut inner = self.lock();
            inner.merge_accepted_on_tick = None;
            (
                inner.merge_gate.take(),
                inner.leases.remove(&CardId::new(card_id)),
            )
        };
        // 锁外清 holder 再放 OS 锁：清 holder 时仍持有 gate（若本进程拥有），
        // 防止其他进程提前抢锁后再被我们误删。
        crate::merge_lock::clear_holder_if_matches(&self.state_dir, card_id, std::process::id());
        drop(gate);
        drop(lease);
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
    /// **顺序**是"先会话名额、后 merge.lock"（spec §6.4）。反过来会占着合并锁
    /// 等额度,期间本项目所有合并都被堵住,而它们本可以排在后面等着。
    pub(super) fn promote_merge_queue(
        &self,
        limit: u16,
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
        // 已经有人在合并:holder 指向任何卡,本拍就不动。锁本身是判定依据,
        // 不另设 `Merging` 状态（spec §8）。
        match crate::merge_lock::read_holder_strict(&self.state_dir) {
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
        match crate::merge_attempt::read(&self.state_dir) {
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
            // a) 会话名额。拿不到就整拍不推进——名额是全机共享的,换一张卡也
            //    一样拿不到,继续试只是白烧 CPU。
            //
            // 已经在跑的卡（绑定变了、或模型早写了一轮）不该再领第二份:
            //    `reconcile_leases` 已经按活会话给它记过一份。
            let already_leased = {
                let inner = self.lock();
                inner.leases.contains_key(&card.id)
            };
            // 名额拿不到就整拍不推进（换一张卡也一样拿不到）。
            let lease = if already_leased {
                None
            } else {
                Some(lease::acquire_in(&leases_dir, limit as usize)?)
            };
            // b) 合并锁。拿不到说明别的进程刚抢到:把本次新领的名额放回,换下一张。
            let gate = match crate::merge_lock::acquire_with_holder(&self.state_dir, &card.id.0) {
                Ok(crate::merge_lock::MergeAttempt::Granted(lock))
                | Ok(crate::merge_lock::MergeAttempt::Reclaimed(lock)) => lock,
                Ok(crate::merge_lock::MergeAttempt::Busy { .. }) => {
                    if let Some(lease) = lease {
                        drop(lease);
                    }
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
            match resume {
                Some(mut ledger) => {
                    ledger.action_id = action_id.clone();
                    if let Some(action) = self.dispatch_resume(&card, &ledger, gate, lease) {
                        return Some(action);
                    }
                    // 落盘失败:安全门与名额都留着,本拍不再派别的。下一拍重来。
                    return None;
                }
                None => {
                    if let Some(action) = self.dispatch_standalone(&card, &action_id, gate, lease) {
                        return Some(action);
                    }
                    return None;
                }
            }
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
        })
    }

    /// 派发前的最后一次重验与落盘。**全部在 board 锁内**:先写安全记录、
    /// 再写 `Running`,两步都成功才把动作交出去。
    fn dispatch_resume(
        &self,
        card: &Card,
        ledger: &ResumeLedger,
        gate: crate::merge_lock::MergeLock,
        lease: Option<Lease>,
    ) -> Option<DriverAction> {
        // 目标树要在写记录**之前**准备好:准备失败就不该留下任何安全记录。
        // 合并在这棵树里做,而开发树只用来定位原会话。
        //
        // `base` 只算一次:派发失败时要 CAS 清掉安全记录,而 objective 也要用它。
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
                let _ = crate::merge_lock::clear_holder_if_matches(
                    &self.state_dir,
                    &card.id.0,
                    std::process::id(),
                );
                drop(gate);
                drop(lease);
                return None;
            }
        };
        let record = crate::merge_attempt::MergeAttemptRecord {
            version: crate::merge_attempt::ATTEMPT_VERSION,
            action_id: ledger.action_id.clone(),
            card_id: card.id.0.clone(),
            thread_id: Some(ledger.thread_id.clone()),
            expected_workdir: ledger.expected_workdir.clone(),
            phase: crate::merge_attempt::MergePhase::Pending,
            merge_queued_at: ledger.merge_queued_at,
            reason: None,
        };
        let staged = persist::with_board(&self.state_dir, |board| {
            // CAS:重验这一张仍是 MergeQueued、绑定与原入队时间都没被换过。
            let live = board
                .get(&card.id)
                .cloned()
                .ok_or_else(|| "the card disappeared while dispatching".to_string())?;
            if live.state != CardState::MergeQueued {
                return Err(format!("the card is {:?}, not merge_queued", live.state));
            }
            if live.thread_id.as_deref() != Some(ledger.thread_id.as_str()) {
                return Err("the card's session binding changed while dispatching".to_string());
            }
            if live.workdir.as_ref() != Some(&ledger.expected_workdir) {
                return Err("the card's workdir changed while dispatching".to_string());
            }
            if live.merge_queued_at != ledger.merge_queued_at {
                return Err("the card's queue position changed while dispatching".to_string());
            }
            // 先只在内存里迁移;`with_board` 只在闭包返回 `Ok` 时才把看板落盘。
            // 于是「安全记录落盘 → 看板落盘(Running)」是同一次提交,而**记录在
            // 前**:中途崩溃留下的是「有记录 + 卡仍 MergeQueued」,重启会阻塞而不是
            // 重派（spec §8.1）。反过来（先写 Running）会留下一个没有记录、却已
            // 经在跑的合并。
            board
                .transition(&card.id, CardState::Running)
                .map_err(|error| error.to_string())?;
            // 退队标记与 `Running` 在**同一次提交**里落地:两次 `with_board` 会留下
            // 一个「已 Running、还带着 merge_queued_at」的中间窗口,那一拍里这张
            // 卡既不该再排队、又看起来像刚排进来的。
            if let Some(live) = board.get_mut(&card.id) {
                live.clear_merge_queued();
            }
            crate::merge_attempt::save(&self.state_dir, &record)
                .map_err(|error| format!("could not record the merge attempt: {error}"))
        });
        if let Err(error) = staged {
            // 看板没提交 = `Running` 没落盘;动作也没交出去,名额与 holder 都不留。
            //
            // 记录可能已经写进去了（失败发生在写记录之后）。这里**能确认**动作没
            // 交出去,所以按 spec §8.1 的允许做一次 CAS 清理;留一条没人能自动结算的
            // 记录会把这个项目的合并永久堵死。
            let _ = crate::merge_attempt::clear_if_matches(
                &self.state_dir,
                &card.id.0,
                &ledger.action_id,
            );
            eprintln!(
                "yi-agent kanban: could not start the merge for {}: {error}",
                card.id
            );
            let _ = crate::merge_lock::clear_holder_if_matches(
                &self.state_dir,
                &card.id.0,
                std::process::id(),
            );
            drop(gate);
            drop(lease);
            return None;
        }
        // 记录与 `Running` 都已落盘,现在才把动作交出去。
        //
        // 防御:提交内存态前重验合并门仍空着。`promote_merge_queue` 全程不持锁,
        // 同一进程的另一拍理论上可能已经拿到门;此时**不能**覆盖它。按 CAS 清掉
        // 本次刚写的记录与 holder,把门和名额丢在锁外,返回 `None`。
        let committed = {
            let mut inner = self.lock();
            if inner.merge_gate.is_some() {
                Err((gate, lease))
            } else {
                inner.merge_gate = Some(gate);
                // 被替换的旧租约留到锁外 drop：`Lease` 的 drop 会走 `flock`
                // 释放，持 `Inner` 做这件事正是本分支要消灭的违约。
                let replaced = lease.and_then(|lease| inner.leases.insert(card.id.clone(), lease));
                let dispatched_at_tick = inner.driver_tick_seq;
                inner.pending_actions.insert(
                    ledger.action_id.clone(),
                    PendingAction {
                        card_id: card.id.clone(),
                        kind: PendingKind::ResumeForMerge,
                        resume: Some(ledger.clone()),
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
                let _ = crate::merge_attempt::clear_if_matches(
                    &self.state_dir,
                    &card.id.0,
                    &ledger.action_id,
                );
                let _ = crate::merge_lock::clear_holder_if_matches(
                    &self.state_dir,
                    &card.id.0,
                    std::process::id(),
                );
                drop(gate);
                drop(lease);
                return None;
            }
        };
        drop(replaced);
        let source = merge_source(card);
        Some(DriverAction::ResumeAppend {
            action_id: ledger.action_id.clone(),
            card_id: card.id.0.clone(),
            thread_id: ledger.thread_id.clone(),
            workdir: ledger.expected_workdir.clone(),
            objective: crate::tick::queued_merge_objective(
                &card.id.0,
                &source,
                &base,
                &ledger.expected_workdir,
                &target,
                &self.state_dir,
            ),
            env: self.session_env(&card.id.0),
        })
    }

    /// 独立合并卡:沿用既有 `Launch` 路径（spec §6.8）。
    fn dispatch_standalone(
        &self,
        card: &Card,
        action_id: &str,
        gate: crate::merge_lock::MergeLock,
        lease: Option<Lease>,
    ) -> Option<DriverAction> {
        let base = card
            .base_ref
            .clone()
            .unwrap_or_else(|| crate::merge::default_branch(&self.project_root));
        let workdir = match merge::prepare(&self.project_root, &base) {
            Ok(tree) => tree.path,
            Err(error) => {
                eprintln!(
                    "yi-agent kanban: cannot prepare a tree for {}: {error}",
                    card.id.0
                );
                let _ = crate::merge_lock::clear_holder_if_matches(
                    &self.state_dir,
                    &card.id.0,
                    std::process::id(),
                );
                drop(gate);
                drop(lease);
                return None;
            }
        };
        let record = crate::merge_attempt::MergeAttemptRecord {
            version: crate::merge_attempt::ATTEMPT_VERSION,
            action_id: action_id.to_string(),
            card_id: card.id.0.clone(),
            thread_id: card.thread_id.clone(),
            expected_workdir: workdir.clone(),
            phase: crate::merge_attempt::MergePhase::Pending,
            merge_queued_at: card.merge_queued_at,
            reason: None,
        };
        // 与 `dispatch_resume` 同一顺序:先在内存里迁移,再写安全记录,最后才是
        // 看板提交。记录在前意味着崩溃留下「有记录、卡未 Running」——阻塞而非重派。
        let staged = persist::with_board(&self.state_dir, |board| {
            board
                .transition(&card.id, CardState::Running)
                .map_err(|error| error.to_string())?;
            if let Some(live) = board.get_mut(&card.id) {
                live.clear_merge_queued();
            }
            board
                .set_workdir(&card.id, workdir.clone())
                .map_err(|error| error.to_string())?;
            crate::merge_attempt::save(&self.state_dir, &record)
                .map_err(|error| format!("could not record the merge attempt: {error}"))
        });
        if let Err(error) = staged {
            // 同 `dispatch_resume`:动作没交出去,记录若已写就 CAS 清掉。
            let _ = crate::merge_attempt::clear_if_matches(&self.state_dir, &card.id.0, action_id);
            eprintln!(
                "yi-agent kanban: could not start the merge for {}: {error}",
                card.id
            );
            let _ = crate::merge_lock::clear_holder_if_matches(
                &self.state_dir,
                &card.id.0,
                std::process::id(),
            );
            drop(gate);
            drop(lease);
            return None;
        }
        // 与 `dispatch_resume` 同一防御:提交内存态前重验合并门仍空着。已有门
        // 说明另一拍抢先,不能覆盖;按 CAS 清掉本次记录与 holder,锁外释放。
        let committed = {
            let mut inner = self.lock();
            if inner.merge_gate.is_some() {
                Err((gate, lease))
            } else {
                inner.merge_gate = Some(gate);
                // 同 `dispatch_resume`：被替换的旧租约留到锁外 drop。
                let replaced = lease.and_then(|lease| inner.leases.insert(card.id.clone(), lease));
                let dispatched_at_tick = inner.driver_tick_seq;
                inner.pending_actions.insert(
                    action_id.to_string(),
                    PendingAction {
                        card_id: card.id.clone(),
                        kind: PendingKind::LaunchForMerge,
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
                let _ =
                    crate::merge_attempt::clear_if_matches(&self.state_dir, &card.id.0, action_id);
                let _ = crate::merge_lock::clear_holder_if_matches(
                    &self.state_dir,
                    &card.id.0,
                    std::process::id(),
                );
                drop(gate);
                drop(lease);
                return None;
            }
        };
        drop(replaced);
        Some(DriverAction::Launch {
            action_id: action_id.to_string(),
            driver_project: self.project_root.to_string_lossy().into_owned(),
            driver_ref: card.id.0.clone(),
            card_id: card.id.0.clone(),
            objective: crate::tick::queued_merge_objective(
                &card.id.0,
                card.source_ref.as_deref().unwrap_or_default(),
                &base,
                &card.workdir.clone().unwrap_or_default(),
                &workdir,
                &self.state_dir,
            ),
            workdir,
            title: String::new(),
            env: self.session_env(&card.id.0),
        })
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
            }
            Ok(())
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
        match crate::merge_attempt::read(&self.state_dir)? {
            Some(record) => Ok(matches!(
                record.phase,
                crate::merge_attempt::MergePhase::Pending
                    | crate::merge_attempt::MergePhase::Accepted
            ) && record.card_id == card_id),
            None => {
                let holder = crate::merge_lock::read_holder_strict(&self.state_dir)?;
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
    /// 与离线 [`crate::merge_attempt::recover_offline`] 的区别只在**谁来执行**：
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
        let final_state = persist::with_board(&self.state_dir, |board| {
            let Some(current) = crate::merge_attempt::read(&self.state_dir)? else {
                return Err("there is no merge attempt record to recover".to_string());
            };
            if current.phase != crate::merge_attempt::MergePhase::Uncertain {
                return Err(format!(
                    "merge attempt {} is {:?}, not uncertain; refusing to interrupt a merge \
                     that may still be running",
                    current.action_id, current.phase
                ));
            }
            if current.card_id != card_id {
                return Err(format!(
                    "the merge attempt on record belongs to {}, not {card_id}",
                    current.card_id
                ));
            }
            if current.action_id != action_id {
                return Err(format!(
                    "the merge attempt on record is {}, not {action_id}; pass the exact action \
                     id (see `yi-agent kanban list`)",
                    current.action_id
                ));
            }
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
            if !crate::merge_attempt::clear_if_matches(&self.state_dir, card_id, action_id)? {
                return Err(format!(
                    "merge attempt {action_id} for {card_id} changed before it could be cleared"
                ));
            }
            Ok(next_state)
        })?;
        // 短锁只摘内存态：`MergeLock` / `Lease` 是 OS 锁句柄，drop 即 `flock`
        // 释放，必须留到锁外。
        let (gate, lease) = {
            let mut inner = self.lock();
            inner.merge_accepted_on_tick = None;
            (inner.merge_gate.take(), inner.leases.remove(&id))
        };
        crate::merge_lock::clear_holder(&self.state_dir);
        drop(gate);
        drop(lease);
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
        let attempt = crate::merge_attempt::read(&self.state_dir)?;
        if attempt.is_some() {
            // 在飞（无论是不是这张卡的账）：零副作用，不碰 holder、不碰 gate。
            return Ok(MergeFinish::Waiting);
        }
        // 短锁：只把 gate 交出来，随即放锁。
        let gate = {
            let mut inner = self.lock();
            inner.merge_gate.take()
        };
        let Some(gate) = gate else {
            // 本进程没有名额。但记录的持有者可能已经死了（崩溃、或被换掉了）：
            // 那是条无从释放的残留，留着只会让 `list` 永远显示 `[merging]`、
            // 让用户以为还有人在合。`flock` 本身由内核释放，清记录是安全的。
            if crate::merge_lock::read_holder(&self.state_dir).is_some_and(|holder| {
                holder.card_id == card_id && !crate::merge_lock::holder_alive(&holder)
            }) {
                crate::merge_lock::clear_holder(&self.state_dir);
            }
            return Ok(MergeFinish::Cleared);
        };
        // 只清自己那份记录：holder 若已指向别人，别把别人的账抹了。
        if crate::merge_lock::read_holder(&self.state_dir)
            .is_some_and(|holder| holder.card_id == card_id)
        {
            crate::merge_lock::clear_holder(&self.state_dir);
        }
        // 锁外放 OS 锁：`drop` 会走 `flock` 释放，不能让 `inner` 等它。
        drop(gate);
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
        let record = match crate::merge_attempt::read(&self.state_dir) {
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
        // 本进程还有合并动作在飞（实现卡续跑、或独立合并卡的首次 Launch）:
        // 结果都没回来,谈不上结束。
        //
        // 手动恢复失联卡（`ResumeForStale`）**不是**合并回合:它在合并门之外
        // 走，不该让一个已经跑完的合并门一直等它。
        let pending = self.lock().pending_actions.values().any(|pending| {
            matches!(
                pending.kind,
                PendingKind::ResumeForMerge | PendingKind::LaunchForMerge
            )
        });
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
        if record.phase == crate::merge_attempt::MergePhase::Accepted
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
    fn release_settled_merge_gate(&self, record: &crate::merge_attempt::MergeAttemptRecord) {
        match crate::merge_attempt::clear_if_matches(
            &self.state_dir,
            &record.card_id,
            &record.action_id,
        ) {
            Ok(true) => {
                // 短锁只做内存态摘除：`MergeLock` 与 `Lease` 都是 OS 锁句柄，
                // drop 即 `flock` 释放，必须在锁外做。
                let (gate, lease) = {
                    let mut inner = self.lock();
                    let gate = inner.merge_gate.take();
                    inner.merge_accepted_on_tick = None;
                    let lease = inner.leases.remove(&CardId::new(record.card_id.clone()));
                    (gate, lease)
                };
                // 仍持有 gate 时清 holder：先放 OS 锁再清记录，中间那一瞬别的
                // 进程可能已经抢到锁，我们就会把它的记录误删。
                crate::merge_lock::clear_holder_if_matches(
                    &self.state_dir,
                    &record.card_id,
                    std::process::id(),
                );
                drop(gate);
                drop(lease);
                if let Err(error) = persist::with_board(&self.state_dir, |board| {
                    board
                        .set_detail(&CardId::new(record.card_id.clone()), None)
                        .map_err(|error| error.to_string())
                }) {
                    eprintln!("yi-agent kanban: {error}");
                }
            }
            Ok(false) => {}
            Err(error) => eprintln!("yi-agent kanban: {error}"),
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
        record: &crate::merge_attempt::MergeAttemptRecord,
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
                crate::merge_attempt::clear_if_matches(
                    &self.state_dir,
                    &record.card_id,
                    &record.action_id,
                )?;
                crate::merge_lock::clear_holder(&self.state_dir);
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
        record: &crate::merge_attempt::MergeAttemptRecord,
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
        match crate::merge_attempt::inspect_on_startup(&self.state_dir)? {
            crate::merge_attempt::StartupCheck::Clear => Ok(None),
            crate::merge_attempt::StartupCheck::Blocked(reason) => Ok(Some(reason)),
            // 派发写到一半就重启：动作可能已交出、也可能没有。能不能自动收敛，
            // 取决于「卡片是否已明确收尾」与「主仓库是否干净」——这两份上下文只有
            // 本层有，所以 `inspect_on_startup` 原样把记录交上来（spec §3.2 B）。
            crate::merge_attempt::StartupCheck::Pending(record) => {
                self.settle_pending_attempt_on_startup(&record)
            }
            crate::merge_attempt::StartupCheck::Adopted(record) => {
                match crate::merge_lock::acquire_with_holder(&self.state_dir, &record.card_id) {
                    Ok(crate::merge_lock::MergeAttempt::Granted(lock))
                    | Ok(crate::merge_lock::MergeAttempt::Reclaimed(lock)) => {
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
                    Ok(crate::merge_lock::MergeAttempt::Busy { card_id, pid }) => {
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
