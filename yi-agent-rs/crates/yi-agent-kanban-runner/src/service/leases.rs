use super::*;

impl BoardService {
    /// 把本进程持有的租约与「正在跑回合的活会话」对齐。
    ///
    /// 判据只有一条：**这张卡的会话此刻是否还在跑回合**（`Observation::holds_lease`
    /// == `alive && idle != Some(true)`）。卡片的 `state` 完全不参与——一张被模型
    /// 标成 `done` 但回合还在跑的卡仍然烧 token，名额就该继续占着；反过来，会话
    /// 虽然还留在宿主内存热表里（`loaded`）却已经空闲，就不该再占全局并发位。
    /// 把这两件事混为一谈，正是「7 张 `done` 卡的僵尸会话永久锁死名额池」那次
    /// 线上事故的根因。这正是用户裁决的「并发只看是否在运行」。
    ///
    /// 两个方向都要补：
    ///
    /// - **放**：租约对应的会话已经不在观测里、已不活，或已明确空闲——名额还回去；
    /// - **领**：board.json 里有 `running` 卡、观测说它的会话还在跑，而本进程手里
    ///   没有它的租约——daemon 重启后的常态，不补领的话别的项目会把名额抢走。
    ///
    /// 三类卡**永远**保留租约：
    ///
    /// 1. 会话观测为正在跑回合或旧格式缺省（`alive && idle != Some(true)`）；
    /// 2. 会话还没被观测过（daemon 刚起、宿主还没上报）——缺证据不是死亡的证据，
    ///    凭它放名额会直接超限；
    /// 3. 刚认领、`thread_id` 还没回来的卡（它有一个在飞的 `launch` 动作）——
    ///    这是最容易漏的一类：若不保留，每拍都会先丢掉自己的名额再抢回来，
    ///    中间那一瞬足以让另一张卡启动。
    ///
    /// **锁纪律**：磁盘读取（board.json / 观测 / merge journal）全部在取 `Inner`
    /// 之前完成；`Inner` 只在两段短临界区里被持有——第一段算出「要放谁、要补
    /// 谁」，第二段把新租约入库。`flock`（`lease::acquire_in`）与 drop 租约都在
    /// 锁外，因此持 `self.lock()` 时不做任何 I/O、不碰 `FileLock`。
    ///
    /// **合并专用名额（`merge-slot.lock`）另记**：它不在 `leases` 里，所以本函数
    /// 既不补领它，也不把合并卡补领进开发池；它只在「安全记录不再保护、会话
    /// 也不活」时归还（见 `protected` 与 `missing` 两处）。
    pub(super) fn reconcile_leases(&self, limit: u16) {
        let Some(dir) = self.leases_dir.as_deref() else {
            return;
        };
        let observations = crate::observation::load(&self.state_dir);
        let cards = persist::read_board(&self.state_dir).cards().to_vec();
        // 合并安全记录保护的卡集合：这三个阶段都说明「一次合并可能还在写目标
        // 树」。它们的会话这一拍哪怕没被完整快照命中，也**不能**凭一次未加载
        // 就把 lease 提前放走——放走的一瞬间别的项目就会在同一个名额上再起一个
        // 会话。记录坏读时同样不启动新动作：宁可本拍不动，也不猜。
        let protected: std::collections::HashSet<CardId> = match self.merge_journal().read_attempt()
        {
            Ok(Some(record)) => match record.phase {
                crate::merge_journal::MergePhase::Pending
                | crate::merge_journal::MergePhase::Accepted
                | crate::merge_journal::MergePhase::Uncertain => {
                    std::collections::HashSet::from([CardId::new(record.card_id)])
                } // 未知阶段是坏记录，上面 `read` 已经会报错；这里保守不保护。
            },
            // 坏 journal：不新增动作（下面的 retain/acquire 全部跳过）。
            Err(error) => {
                eprintln!("yi-agent kanban: {error}; leaving leases untouched");
                return;
            }
            Ok(None) => std::collections::HashSet::new(),
        };

        // 短锁：计算活会话集合、抽离过期租约（留到锁外 drop）、并列出待补领卡号。
        let (stale, stale_merge, missing) = {
            let mut inner = self.lock();
            let awaiting_thread: std::collections::HashSet<CardId> = inner
                .pending_actions
                .values()
                .filter(|pending| pending.kind == PendingKind::Launch)
                .map(|pending| pending.card_id.clone())
                .collect();
            // 在飞的失联恢复（`ResumeForStale`）也是一次已交付的模型回合：宿主
            // 还没回报会话活过来之前，观测仍可能是 `stale`（`holds_lease()` 为
            // 假）。派发时已经替它拿了名额，这一拍不能因为观测没更新就把名额
            // 收回（会让整机并发位凭空多出一个），也不该再替它补领第二份。
            let resuming_stale: std::collections::HashSet<CardId> = inner
                .pending_actions
                .values()
                .filter(|pending| pending.kind == PendingKind::ResumeForStale)
                .map(|pending| pending.card_id.clone())
                .collect();
            let live: std::collections::HashSet<CardId> = cards
                .iter()
                .filter(|card| {
                    if resuming_stale.contains(&card.id) {
                        return true;
                    }
                    match card.thread_id.as_deref().filter(|id| !id.is_empty()) {
                        Some(thread) => match observations.threads.get(thread) {
                            Some(observation) => observation.holds_lease(),
                            // **没观测到**：对已交付的卡按「不活」算，其余按「活」算。
                            //
                            // 保守地把「缺证据」当「还活着」是为了不超发并发位——
                            // 一张刚认领、宿主还没上报的卡，若凭缺失就放名额，
                            // 同一拍里会凭空多出一个位子。但这个保守只对**可能
                            // 还在起跑线上**的卡成立。
                            //
                            // `done` / `cancelled` 的卡没有在飞的动作，它身上的
                            // thread_id 只是历史记录。线上出过事故：三张 `done` 卡
                            // 带着旧 thread_id，`observations.json` 恰是空的（daemon
                            // 刚重启、宿主还没上报），于是它们被永久判为「活」，全局
                            // 名额被占满，后面 `queued` 的卡一张都起不来，日志只说
                            // 「no slot could be re-adopted」——看起来像没有名额，
                            // 实际是名额被早就跑完的卡占着。
                            //
                            // 这里**不**用 `is_terminal()`：`failed` 虽也是终态，却常
                            // 是「会话还活着但报了失败」（见 `release` 的契约与用例
                            // `a_released_card_keeps_its_slot_while_its_session_is_alive`），
                            // 那种情况名额必须继续算它头上。
                            //
                            // 有记录时就只看 `holds_lease()`：`alive` 只说明「会话还
                            // 在宿主热表里」，不代表它在跑回合。仅加载但已 `idle` 的
                            // 会话（典型是旧 `done` 卡）必须靠这一条立刻还槽，否则
                            // 名额会被它永久占死——这正是本次要修的 bug。
                            None => !matches!(card.state, CardState::Done | CardState::Cancelled),
                        },
                        None => {
                            card.state == CardState::Running && awaiting_thread.contains(&card.id)
                        }
                    }
                })
                .map(|card| card.id.clone())
                .collect();

            // 放：不再对应活会话的租约一律抽出来（drop 即归还名额）。受保护的
            // 合并卡例外——见 `protected` 的注释。
            let stale_keys: Vec<CardId> = inner
                .leases
                .keys()
                .filter(|card_id| !live.contains(*card_id) && !protected.contains(*card_id))
                .cloned()
                .collect();
            let mut stale = Vec::with_capacity(stale_keys.len());
            for key in stale_keys {
                if let Some(lease) = inner.leases.remove(&key) {
                    stale.push(lease);
                }
            }

            // 合并专用名额（`merge-slot.lock`）：安全记录已经不再保护它、会话也已
            // 不活，说明这次合并无论怎么结束都不再需要这把名额，立刻归还。留着
            // 它，本项目此后再也派不出合并（名额只有一把）。
            let stale_merge = match inner.merge_lease.as_ref() {
                Some((card_id, _)) if !protected.contains(card_id) && !live.contains(card_id) => {
                    inner.merge_lease.take().map(|(_, lease)| lease)
                }
                _ => None,
            };

            // 领：只给「活着的」卡补租约。受保护但这一拍看起来不活的卡不在
            // `live` 里，所以也不会被领第二份——同卡永远只持一份 lease。在飞的
            // 失联恢复同样不在这里补领：名额在派发那一刻已拿好，这里只负责不
            // 把它放掉。
            //
            // **受合并保护的卡一律不补领**：合并回合占的是它自己的名额
            // （`merge_lease`），再往开发池里补一份就是双扣——开发名额凭空少一个，
            // 而开发满员正是这次要修的饥饿的来源。
            let missing: Vec<CardId> = cards
                .iter()
                .filter(|card| {
                    live.contains(&card.id)
                        && !protected.contains(&card.id)
                        && !resuming_stale.contains(&card.id)
                        && !inner.leases.contains_key(&card.id)
                })
                .map(|card| card.id.clone())
                .collect();
            (stale, stale_merge, missing)
        };

        // 先在锁外归还过期槽位，确保本轮补领可立即复用：`acquire_in` 扫的是
        // 文件锁，过期槽位还开着的话这一拍就补不回来（下一条卡会白等一拍）。
        drop(stale);
        drop(stale_merge);

        let mut acquired = Vec::new();
        for card_id in missing {
            match lease::acquire_in(dir, limit as usize) {
                Some(lease) => acquired.push((card_id, lease)),
                None => {
                    eprintln!(
                        "yi-agent kanban: {} has a live session but no slot could be re-adopted",
                        card_id.0
                    );
                }
            }
        }

        if !acquired.is_empty() {
            let mut excess = Vec::new();
            {
                let mut inner = self.lock();
                // 补领期间另一拍可能已经给同一张卡补过租约：多出来的那份留到
                // 锁外 drop，避免持锁做释放。
                for (card_id, lease) in acquired {
                    match inner.leases.entry(card_id) {
                        std::collections::hash_map::Entry::Occupied(_) => excess.push(lease),
                        std::collections::hash_map::Entry::Vacant(slot) => {
                            slot.insert(lease);
                        }
                    }
                }
            }
            drop(excess);
        }
    }

    /// 启动时补领本进程既有活会话的全局名额（`next_launch` 每拍也会做一次）。
    pub fn adopt_running_leases(&self, limit: u16) {
        self.reconcile_leases(limit);
    }

    /// 回收长时间未收到宿主回报的在飞动作（`Launch` / `Merge` / `ResumeForStale`）。
    ///
    /// 必须在 `consume_results` 之后、`reconcile_leases` 之前调用：
    /// - 恰好在本拍到达的合法回报已被正常消费，不会误杀；
    /// - `Launch` 与 `ResumeForStale` 摘除 `pending_actions` 并转 `NeedsYou` 后，
    ///   随后的 `reconcile_leases` 会自动释放其并发租约；
    /// - `Merge` 仅把 `Pending` 降级为 `Uncertain` 并保留安全门，随后的
    ///   `reconcile_leases` 继续保护其租约，直到用户运行 `merge_recover`。
    pub(super) fn reap_expired_pending_actions(&self, tick_seq: u64, now: std::time::Instant) {
        let expired: Vec<(String, PendingAction, u64, u64)> = {
            let mut inner = self.lock();
            let keys: Vec<String> = inner
                .pending_actions
                .iter()
                .filter_map(|(action_id, pending)| {
                    let elapsed_ticks = tick_seq.saturating_sub(pending.dispatched_at_tick);
                    let elapsed_time = now.saturating_duration_since(pending.dispatched_at);
                    if elapsed_ticks >= LAUNCH_ACK_MIN_TICKS
                        && elapsed_time >= self.launch_ack_timeout
                    {
                        Some(action_id.clone())
                    } else {
                        None
                    }
                })
                .collect();
            keys.into_iter()
                .filter_map(|action_id| {
                    inner.pending_actions.remove(&action_id).map(|pending| {
                        let ticks = tick_seq.saturating_sub(pending.dispatched_at_tick);
                        let secs = now
                            .saturating_duration_since(pending.dispatched_at)
                            .as_secs();
                        (action_id, pending, ticks, secs)
                    })
                })
                .collect()
        };

        for (action_id, pending, ticks, secs) in expired {
            match pending.kind {
                PendingKind::Launch => {
                    let card_id = pending.card_id;
                    let reason = format!(
                        "launch action {action_id} received no acknowledgement from host after \
                         {ticks} ticks ({secs}s); cannot confirm whether a session was started — \
                         inspect and re-queue manually"
                    );
                    let transitioned = persist::with_board(&self.state_dir, |board| {
                        let Some(card) = board.get(&card_id) else {
                            return Ok(false);
                        };
                        let unbound = card
                            .thread_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                            .is_none();
                        if card.state != CardState::Running || !unbound {
                            return Ok(false);
                        }
                        board
                            .transition(&card_id, CardState::NeedsYou)
                            .map_err(|error| error.to_string())?;
                        board
                            .set_detail(&card_id, Some(reason.clone()))
                            .map_err(|error| error.to_string())?;
                        Ok(true)
                    });
                    match transitioned {
                        Ok(true) => eprintln!(
                            "yi-agent kanban: expired unacknowledged launch {action_id} for {} -> needs_you",
                            card_id.0
                        ),
                        Ok(false) => {}
                        Err(error) => eprintln!(
                            "yi-agent kanban: failed to expire launch {action_id} for {}: {error}",
                            card_id.0
                        ),
                    }
                }
                PendingKind::Merge(merge) => {
                    self.expire_unacknowledged_merge(&merge, ticks, secs);
                }
                PendingKind::ResumeForStale => {
                    let card_id = pending.card_id;
                    let expected_thread = pending.resume.as_ref().map(|r| r.thread_id.clone());
                    let reason = format!(
                        "stale-resume action {action_id} received no acknowledgement from host after \
                         {ticks} ticks ({secs}s); cannot confirm whether the session resumed — \
                         inspect and continue manually"
                    );
                    let transitioned = persist::with_board(&self.state_dir, |board| {
                        let Some(card) = board.get(&card_id) else {
                            return Ok(false);
                        };
                        if card.state != CardState::Running {
                            return Ok(false);
                        }
                        if let Some(ref tid) = expected_thread
                            && card.thread_id.as_deref() != Some(tid.as_str())
                        {
                            return Ok(false);
                        }
                        board
                            .transition(&card_id, CardState::NeedsYou)
                            .map_err(|error| error.to_string())?;
                        board
                            .set_detail(&card_id, Some(reason.clone()))
                            .map_err(|error| error.to_string())?;
                        Ok(true)
                    });
                    match transitioned {
                        Ok(true) => eprintln!(
                            "yi-agent kanban: expired unacknowledged stale-resume {action_id} for {} -> needs_you",
                            card_id.0
                        ),
                        Ok(false) => {}
                        Err(error) => eprintln!(
                            "yi-agent kanban: failed to expire stale-resume {action_id} for {}: {error}",
                            card_id.0
                        ),
                    }
                }
            }
        }
    }

    /// 当 `driver/next` 返回的动作在 IPC 写回阶段失败（如 `Broken pipe`）时调用：
    /// 此时 100% 确定宿主没有收到该动作，按 `PendingKind` 执行对应的即时回滚。
    pub fn rollback_undelivered_action(&self, action_id: &str) {
        enum RollbackPlan {
            Launch {
                card_id: CardId,
                lease: Option<Lease>,
            },
            Merge(PendingMergeAction),
            ResumeForStale {
                card_id: CardId,
                lease: Option<Lease>,
            },
        }

        let plan = {
            let mut inner = self.lock();
            let Some(pending) = inner.pending_actions.remove(action_id) else {
                return;
            };
            match pending.kind {
                PendingKind::Launch => {
                    let lease = inner.leases.remove(&pending.card_id);
                    RollbackPlan::Launch {
                        card_id: pending.card_id,
                        lease,
                    }
                }
                PendingKind::Merge(merge) => RollbackPlan::Merge(merge),
                PendingKind::ResumeForStale => {
                    let lease = inner.leases.remove(&pending.card_id);
                    // `pending_stale_resumes` 是唯一的失联恢复准入队列（派发时已被
                    // `pop_front` 摘走），且插件不会自动扫描失联卡：请求写回失败时
                    // 必须放回队首，下一拍才会重派。
                    if !inner.pending_stale_resumes.contains(&pending.card_id) {
                        inner
                            .pending_stale_resumes
                            .push_front(pending.card_id.clone());
                    }
                    RollbackPlan::ResumeForStale {
                        card_id: pending.card_id,
                        lease,
                    }
                }
            }
        };

        match plan {
            RollbackPlan::Launch { card_id, lease } => {
                // 锁外释放文件锁租约。
                drop(lease);
                let rolled_back = persist::with_board(&self.state_dir, |board| {
                    let Some(card) = board.get(&card_id) else {
                        return Ok(false);
                    };
                    let unbound = card
                        .thread_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .is_none();
                    if card.state != CardState::Running || !unbound {
                        return Ok(false);
                    }
                    board
                        .transition(&card_id, CardState::Queued)
                        .map_err(|error| error.to_string())?;
                    let _ = board.set_detail(&card_id, None);
                    Ok(true)
                });
                match rolled_back {
                    Ok(true) => eprintln!(
                        "yi-agent kanban: rolled back undelivered launch {action_id} for {} to queued",
                        card_id.0
                    ),
                    Ok(false) => {}
                    Err(error) => eprintln!(
                        "yi-agent kanban: failed to roll back undelivered launch {action_id} for {}: {error}",
                        card_id.0
                    ),
                }
            }
            RollbackPlan::Merge(merge) => {
                self.rollback_undelivered_merge(&merge);
            }
            RollbackPlan::ResumeForStale { card_id, lease } => {
                // 锁外释放文件锁租约；卡片保持 Running，请求已放回队首由下一拍重派。
                drop(lease);
                eprintln!(
                    "yi-agent kanban: rolled back undelivered stale-resume {action_id} for {}",
                    card_id.0
                );
            }
        }
    }

    /// 会话已起来：记下 thread id。
    ///
    /// **不碰卡片状态**：会话起来这件事只说明「插件交出去的动作成功了」，卡的
    /// 状态由模型声明。`Running` 是模型通常会写的第一个状态，但那是它的选择，
    /// 不是 daemon 的推断。
    pub fn mark_running(&self, card_id: &str, thread_id: &str) -> Result<(), String> {
        let id = CardId::new(card_id);
        let thread_id = thread_id.to_string();
        persist::with_board(&self.state_dir, |board| {
            board
                .set_thread_id(&id, thread_id)
                .map_err(|error| error.to_string())?;
            let _ = board.set_detail(&id, None);
            Ok(())
        })
    }

    /// 会话收尾：迁移到某个非终态结果并释放槽位。
    ///
    /// `detail` 是这张卡的判词（失败时就是原因）；它落盘并经 `list` 暴露，
    /// 否则 spec §4.6 要求的「原因取 `error`」在对账通路上就悄悄丢了
    /// （`running + idle → needs_you` 这一步也用它说明「为什么没人合」）。
    pub fn mark_terminal(
        &self,
        card_id: &str,
        outcome: &str,
        detail: Option<&str>,
    ) -> Result<(), String> {
        let next = match outcome {
            "awaiting_merge" => CardState::AwaitingMerge,
            "needs_you" => CardState::NeedsYou,
            "failed" => CardState::Failed,
            other => return Err(format!("unknown outcome: {other}")),
        };
        let id = CardId::new(card_id);
        persist::with_board(&self.state_dir, |board| {
            board
                .transition(&id, next)
                .map_err(|error| error.to_string())?;
            // 判词落盘（spec §4.6）：人问「这张卡为什么停在这」只有这里答得出。
            board
                .set_detail(&id, detail.map(str::to_string))
                .map_err(|error| error.to_string())
        })?;
        // 名额不在这里放：会话可能还活着（模型只是提前声明了状态）。租约由
        // `reconcile_leases` 按观测统一收放。
        Ok(())
    }

    /// 启动没成：把卡片标为 `Failed` 并释放槽位。`detail` 是失败原因，同样落盘可读。
    ///
    /// **保留（不退役）**：它只经 `board.release` 这一个 IPC 方法到达
    /// （`dispatch.rs`），而宿主的驱动器已不再调任何 `board.*` 方法——但这不构成
    /// 退役理由。spec §6 明确把 `next_launch` / `mark_running` / `mark_terminal` /
    /// `release` **保留为插件内部函数**，由 `driver/next` 的决策逻辑调用；`board.release`
    /// 是插件查询面上仍在的方法（与 `board.mark_terminal` 同一组），CLI/桌面/后续
    /// 调试都可经它把一次启动失败落成「`failed` + 可读原因」。它也不是
    /// `mark_terminal(.., "failed", ..)` 的同义词：`release` 是**专用**契约
    /// （`Detail` 必填、语义就是「启动没成」），而 `mark_terminal` 收三种结果。
    /// 退役它会连带删掉一个 spec 保留的 IPC 面，收益只是少一个函数——不值得。
    pub fn release(&self, card_id: &str, detail: &str) -> Result<(), String> {
        let id = CardId::new(card_id);
        persist::with_board(&self.state_dir, |board| {
            board
                .transition(&id, CardState::Failed)
                .map_err(|error| error.to_string())?;
            board
                .set_detail(&id, Some(detail.to_string()))
                .map_err(|error| error.to_string())
        })?;
        // 名额不在这里放：`release` 就是启动没成，本来没有会话，但只要卡片还可能
        // 带着 thread id（调用方拿它当通用失败口用），当场归还就会凭空多出一个
        // 并发位。租约统一由 `reconcile_leases` 按观测收放，只有一个释放者。
        Ok(())
    }
}
