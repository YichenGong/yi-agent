use super::*;

impl BoardService {
    /// 本拍**允许写进观测旁路**的会话 ID 集合。
    ///
    /// 只收「看板里真的有约束关系」的 ID，绝不把宿主整张热表抄进来：那样
    /// `observations.json` 会变成一份会话世界地图，谁在别的项目里聊过什么都要落
    /// 到本项目的 state-dir 里。
    ///
    /// 来源（全部要求非空 ID）：
    ///
    /// - 看板全体卡片的执行 `thread_id`（**含已归档**：归档卡的状态还要经
    ///   `list` 展示，剪掉就等于把它们的时间线抹了）；
    /// - 仍有效 merge attempt 记录里绑定的会话；
    /// - 本进程 `PendingKind::Merge`（`Resume` 模式）或 `ResumeForStale` 待办里的
    ///   派发身份；
    /// - 命中本进程待办、且成功回报带来的 `Launch` / 独立合并卡（`Standalone`）
    ///   会话。
    ///
    /// 明确排除：`origin_thread_id`（它是「用户在哪里点的」来源会话，不是执行
    /// 绑定）、陌生 `action_id` 带回来的 ID、purge 掉的孤儿记录、空/纯空白 ID。
    ///
    /// 锁顺序：先在短锁内复制待办标识，立刻释放，再去读 board/attempt。**绝不**
    /// 持 `inner` 读磁盘，也不持 board 锁等 `inner`。
    fn related_thread_ids(
        &self,
        results: &[DriverResult],
    ) -> Result<std::collections::BTreeSet<String>, String> {
        // 1) 短锁：只复制「动作 id → 种类/卡片/续跑身份」，马上放锁。
        let pending: Vec<(String, PendingKind, CardId, Option<String>)> = {
            let inner = self.lock();
            inner
                .pending_actions
                .iter()
                .map(|(action_id, action)| {
                    // 派发时绑定的会话（续跑合并 / 手动失联恢复）；独立合并卡的
                    // 会话要等成功回报才出现，故这里是 `None`。
                    let resume_thread = match &action.kind {
                        PendingKind::Merge(PendingMergeAction {
                            mode: MergeMode::Resume(ledger),
                            ..
                        }) => Some(ledger.thread_id.clone()),
                        PendingKind::ResumeForStale => action
                            .resume
                            .as_ref()
                            .map(|ledger| ledger.thread_id.clone()),
                        PendingKind::Launch
                        | PendingKind::Merge(PendingMergeAction {
                            mode: MergeMode::Standalone,
                            ..
                        }) => None,
                    };
                    (
                        action_id.clone(),
                        action.kind.clone(),
                        action.card_id.clone(),
                        resume_thread,
                    )
                })
                .collect()
        };

        let mut relevant = std::collections::BTreeSet::new();
        let mut insert = |id: &str| {
            if !id.trim().is_empty() {
                relevant.insert(id.to_string());
            }
        };

        // 2) 看板：首次运行（文件不存在）= 空看板；坏读 = Err（回报还没消费，
        //    下一拍可以重试）。
        let board = persist::load_board_strict(&self.state_dir.join("board.json"))?;
        for card in board.cards() {
            if let Some(thread_id) = card.thread_id.as_deref() {
                insert(thread_id);
            }
        }

        // 3) 合并安全记录：它绑定的会话仍是本项目的一张卡在执行。
        if let Some(record) = self.merge_journal().read_attempt()?
            && let Some(thread_id) = record.thread_id.as_deref()
        {
            insert(thread_id);
        }

        // 4) 待办的续跑身份：那是「这条指令要投给谁」的既有绑定。
        //    手动恢复（`ResumeForStale`）同样回原会话，绑定一样要保住。
        for (_, kind, _, resume_thread) in &pending {
            if matches!(
                kind,
                PendingKind::Merge(PendingMergeAction {
                    mode: MergeMode::Resume(_),
                    ..
                }) | PendingKind::ResumeForStale
            ) && let Some(thread_id) = resume_thread.as_deref()
            {
                insert(thread_id);
            }
        }

        // 5) 本拍成功回报带来的新绑定：只认命中本进程待办的动作。
        for result in results.iter().filter(|result| result.ok) {
            let Some((_, kind, _, resume_thread)) = pending
                .iter()
                .find(|(action_id, ..)| action_id == &result.action_id)
            else {
                continue;
            };
            match kind {
                // 新会话：回报带来的 ID 本身就是绑定。
                PendingKind::Launch
                | PendingKind::Merge(PendingMergeAction {
                    mode: MergeMode::Standalone,
                    ..
                }) => {
                    if let Some(thread_id) = result.thread_id.as_deref() {
                        insert(thread_id);
                    }
                }
                // 续跑（合并或手动恢复）：只认**等于**派发身份的 ID。回别的 id
                // 属于串线，结算层会把它标成 uncertain / 交人工，观测层更不能
                // 替它建立新绑定。
                PendingKind::Merge(PendingMergeAction {
                    mode: MergeMode::Resume(_),
                    ..
                })
                | PendingKind::ResumeForStale => {
                    if let (Some(reported), Some(expected)) =
                        (result.thread_id.as_deref(), resume_thread.as_deref())
                        && reported == expected
                    {
                        insert(reported);
                    }
                }
            }
        }

        Ok(relevant)
    }

    /// 本拍宿主上报的全机运行数里，属于**合并回合**的那一份（0 或 1）。
    ///
    /// 合并有自己的名额（`merge-slot.lock`），不再占开发池的 `slot-*.lock`；但宿主
    /// 上报的 `sessions_running` 是**全机真实的模型回合数**，里面照样算着这一次
    /// 合并。不减掉它，一次正在跑的合并就会顶掉一张本该能起的新卡——那是旧 bug
    /// （开发满员时合并排不上）的镜像。
    ///
    /// 判据只有一条：安全记录指向的那个会话本拍是否**活着且正忙**（`alive && !idle`）。
    /// 记录读不懂、没有记录、记录还没有 thread（独立合并卡的首次回报尚未回来）、
    /// 或者本拍没有它的观测：一律算 0——宁可少减一个开发名额，也绝不凭猜测
    /// 多放一个（超发并发位是更贵的那种错）。
    pub(super) fn active_merge_busy_count(&self, threads: &[ThreadFacts]) -> usize {
        let Ok(Some(record)) = self.merge_journal().read_attempt() else {
            return 0;
        };
        let Some(thread_id) = record.thread_id.as_deref() else {
            return 0;
        };
        match super::merge_queue::thread_fact(threads, thread_id) {
            Some(fact) if fact.alive && !fact.idle => 1,
            _ => 0,
        }
    }

    /// 本插件**唯一**的推进入口（spec D1 / §4.6）。
    ///
    /// 宿主每 tick 调一次。这里只做三件事：
    ///
    /// 1. **回报落账**（`card_id → thread_id` 只有这一个来源）；
    /// 2. **写观测旁路**（哪张卡还会话还活着——只写 `observations.json`）；
    /// 3. **启动下一张排队卡**（名额由全局租约按活会话计）。
    ///
    /// 它**不**判断任何卡片的意图：会话空闲不等于跑完了，git 有新提交也不等于
    /// 该验收，宿主重启更不等于卡死了。这些判断只有模型做得了，所以它们全部走
    /// `set_state`（CLI 的 `state` 动词）。
    /// 兼容入口：旧的 typed `threads` 调用面保留，内部委托给新入口。
    ///
    /// 显式 typed `ThreadFacts.alive` 是宿主**已提供**的证据（缺字段的保守默认
    /// 在 `dispatch` 解析时就已经分开了），所以这里把每个条目都算作
    /// `reported_alive`，`loaded` 为 `None`（没有完整快照能力）。
    ///
    /// 这不是「另一套流程」：归一化、保存、回报消费、gate、出租约全在
    /// [`Self::driver_step_with_loaded`] 里，只有一处顺序。
    pub fn driver_step(
        &self,
        threads: &[ThreadFacts],
        results: &[DriverResult],
        sessions_running: Option<u32>,
        // 宿主声明的能力。缺省（旧宿主）=> 一个都不支持：保留排队并说明原因，
        // 绝不猜、也绝不退化成本地能执行的动作。
        capabilities: &DriverCapabilities,
    ) -> Result<Option<DriverAction>, String> {
        let input = crate::driver_observation::ObservationInput {
            legacy: threads.to_vec(),
            reported_alive: threads
                .iter()
                .map(|thread| (thread.thread_id.clone(), thread.alive))
                .collect(),
            loaded: None,
        };
        self.driver_step_with_loaded(&input, results, sessions_running, capabilities)
    }

    /// 本插件**唯一**的推进入口（新签名）。
    ///
    /// 顺序是安全性质的一部分，不要重排：
    ///
    /// 1. 前置检查（租约目录）与相关 ID 读取；
    /// 2. 归一化本拍观测；
    /// 3. **原子保存**旁路——失败就整拍返回错误，绝不消费回报；
    /// 4. 推进 tick 序号、消费回报、gate 结算、补账、调度。
    ///
    /// 为什么保存必须早于消费：消费之后的租约对账读的是**已落盘**的旁路；
    /// 若先消费再落盘而落盘失败，回报已经没了、名额却还按旧文件算，那张卡
    /// 的账就永久丢了。失败时把错误交回宿主，下一拍会重发同一批 results。
    pub fn driver_step_with_loaded(
        &self,
        input: &crate::driver_observation::ObservationInput,
        results: &[DriverResult],
        sessions_running: Option<u32>,
        capabilities: &DriverCapabilities,
    ) -> Result<Option<DriverAction>, String> {
        // 前置检查必须**早于**消费回报：拿不到全局租约目录时 `next_launch` 只会
        // 整拍报错，而错误会让宿主把这批回报当作「没送到」重发；可回报已经消费
        // 掉了，重发的那份会被当成陌生动作丢弃，那次账就永久丢了。
        if self.leases_dir.is_none() {
            return Err("no lease directory".into());
        }

        // 开关关闭时**只观察、不派发**。
        //
        // 放在这里而不是只放在 `main.rs` 的循环里，是因为开关是**运行期**可改的：
        // 宿主把 tick 推进和开关分开（`driver/next` 只问"下一步做什么"），若这条
        // 路径不看开关，用户拨关之后已经跑起来的 daemon 仍会派活——那正是"关了
        // 还在跑"的现场。
        //
        // 但**绝不**在这里跳过观测与回报的落账：那会让 `results` 永远消费不掉、
        // 宿主每拍重发同一批动作。所以只是不走到"调度"那一步，前面全部照常。
        let enabled = self.switch_is_enabled();

        // 2) 相关 ID：只持久化看板真正绑定的执行会话，别把宿主全表抄进来。
        //    坏 board / 坏 attempt 在这里就报错——回报还没消费，下一拍可重试。
        let relevant = self.related_thread_ids(results)?;
        let previous = crate::observation::load(&self.state_dir);
        let normalized =
            crate::driver_observation::normalize(input, &relevant, &previous, chrono::Local::now());
        // 3) 旁路先落盘。失败 => 不推进序号、不消费回报、不释放任何资源。
        crate::observation::save(&self.state_dir, &normalized.file)
            .map_err(|error| format!("could not save session observations: {error}"))?;
        let threads = &normalized.facts;

        // 本拍序号先进。回报、观测、释放、派发都用同一个数字,所以"这一拍"
        // 在下面所有判断里含义一致。
        let tick_seq = {
            let mut inner = self.lock();
            inner.driver_tick_seq += 1;
            inner.driver_tick_seq
        };
        // 4) 回报：宿主上一拍执行的结果在这里落账。
        //
        // 这一拍要是结算了一次续跑合并，就**不再派新的合并**：退队的卡马上又
        // 满足条件，同一个 tick 里再派一次等于把"一拍一个动作"变成自旋重试，
        // 而这一拍还没有任何新观测能证明它这次不会又忙。
        let settled_merge = self.consume_results(results);
        // 合并回合一结束就还名额：这一步只能由持有 flock 的本进程做。
        self.release_gate_when_the_merge_is_over(threads, tick_seq);
        // 本拍的**开发余量**：峰值 − 全机运行会话数，再减掉属于合并回合的那一份。
        //
        // 扣减基准是宿主下发的全机计数，不是本看板自己的卡片状态：看板内那几张卡
        // 也在全机计数里，再减一次就是双重扣减；反过来，一张标了 `done` 但会话
        // 仍在跑回合的卡在租约里照样占着一个名额——状态只描述进展，不描述流量。
        //
        // 合并回合现在走自己的名额（`merge-slot.lock`），但它在宿主账上仍是一个
        // 真实的模型回合。不减掉它，一次在跑的合并就要顶掉一张本该能起的开发卡。
        let calendar = self.calendar();
        let limit = calendar.limit_at(chrono::Local::now());
        // 整机活动行由宿主进程发布（每个宿主 1 行，内容是本宿主看到的全机会话数），
        // 插件这里只通过下面的 `launch_budget` 只读观测；绝不再以 per-project 身份
        // 重发宿主级 `sessions_running`，否则 N 个项目会把整机用量放大 N 倍。
        // 恰好在本拍到达的合法回报已在上面被消费；这里只回收既长期没有回报、
        // 又已超过最短拍数与墙钟窗口的在飞动作。
        self.reap_expired_pending_actions(tick_seq, std::time::Instant::now());
        // 先把租约池与本拍观测对齐：已空闲/已退出的旧会话立即还槽（即便开关关闭或
        // 余量为 0 也不把槽位留给僵尸记录；重启后正在跑的会话也能在 budget=0 时
        // 补领）。必须早于 `promote_merge_queue` 与 `next_launch`——否则旧卡占着
        // 名额时，下一张卡连 `acquire_in` 都拿不到刚该被释放的槽位。
        self.reconcile_leases(limit);
        let dev_sessions_running = sessions_running
            .map(|running| running.saturating_sub(self.active_merge_busy_count(threads) as u32));
        let budget = self.launch_budget(dev_sessions_running);
        // 开关关闭：观测与回报已经落完账（上面几步），到此为止——不派发、不合并。
        // 这不是"失败"，宿主会拿到 `{"action": null}`，正是契约里"正常空闲"的形状。
        if !enabled {
            return Ok(None);
        }
        if calendar.auto_merge {
            self.enqueue_auto_merges();
        }
        // 3) 合并队列：用户确认过的卡在这里排到队。放在启动之前——合并优先，
        //    且它一拍最多开一个、开完即返回，本拍不会再起新会话。
        //    合并有**自己**的名额（`merge-slot.lock`），所以这里不看开发余量：
        //    开发名额被占满正是「已经完工的卡永远排不上队」的根因。全机至多一次
        //    合并由这把名额 + 项目内 `merge.lock` 共同保证。
        if !settled_merge && let Some(action) = self.promote_merge_queue(capabilities, threads) {
            return Ok(Some(action));
        }
        // 3b) 手动恢复失联实现卡：排在合并之后、起新卡之前。同样是真实模型
        //     回合，所以也要余量；与合并共用「一拍最多一个动作」——合并刚派过
        //     的动作已经返回，本拍不会再派恢复。
        if budget > 0
            && let Some(action) = self.promote_stale_resume_queue(limit, capabilities)
        {
            return Ok(Some(action));
        }
        // 4) 启动：队首、有名额、日历放行 → 交出 `launch`。
        let cards = self.locked_cards();
        match self.next_launch(budget, chrono::Local::now()) {
            Ok(Some(claim)) => {
                let card = cards.iter().find(|card| card.id.0 == claim.card_id);
                // `next_launch` 只认领实现卡（`CardKind::Merge` 有核心层
                // `next_startable` 的硬过滤，且不被任何合并队列路径覆盖），
                // 所以这里的 objective 永远是实现卡文案；合并轮文案由
                // `promote_merge_queue` 的 `queued_merge_objective` 负责。
                let objective = card
                    .map(|card| crate::tick::engagement_objective_in(card, &self.state_dir))
                    .unwrap_or_else(|| {
                        crate::tick::engagement_objective_for_paths_in(
                            "",
                            "",
                            &claim.card_id,
                            &self.state_dir,
                        )
                    });
                let action_id = self.mint_action_id();
                let card_id = CardId::new(claim.card_id.clone());
                self.remember_pending(&action_id, &card_id, PendingKind::Launch);
                Ok(Some(DriverAction::Launch {
                    action_id,
                    driver_project: self.project_root.to_string_lossy().into_owned(),
                    driver_ref: claim.card_id.clone(),
                    card_id: claim.card_id.clone(),
                    workdir: claim.workdir,
                    title: claim.title,
                    objective,
                    // `state --self` 认卡号 + 定位主仓库看板。键名是插件的，
                    // 宿主只把它塞进 bash 的环境。
                    env: self.session_env(&claim.card_id),
                }))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                // worktree 建不出来时 `next_launch` 已经把卡记为 `failed`，所以
                // 这只是「本拍没有动作」，**不是**查询失败——回报的账已经记完，
                // 返回 Err 会诱使宿主重发那批回报。
                eprintln!("yi-agent kanban: launch failed: {error}");
                Ok(None)
            }
        }
    }

    /// 消费宿主回报的动作结果（spec D12）。
    ///
    /// 一律按 `action_id` 取出**待办条目**：取不到（重复投递、跨进程遗留、不认识
    /// 的 id）就整条忽略。这就是 at-least-once 的幂等实现——宿主重复投递同一
    /// `action_id` 不会二次生效，也不会重复记账名额。
    ///
    /// 摘除条目本身就是判重：第二条同 id 的回报从此查无此条。
    fn consume_results(&self, results: &[DriverResult]) -> bool {
        let mut settled_merge = false;
        for result in results {
            let Some(pending) = self.take_pending(&result.action_id) else {
                continue;
            };
            // 两种合并动作都会「结算一次合并」：实现卡的续跑，以及独立合并卡的
            // 首次 Launch。后者过去漏在这里，于是它放门之后就允许同一拍再派一张。
            if matches!(pending.kind, PendingKind::Merge(_)) {
                settled_merge = true;
            }
            // 迁移失败不再把条目放回：能失败的都是**不会再成功**的那种
            // （卡不存在、当前状态不接受该迁移），重试只是原地打转；真正还要
            // 推进的卡，下一拍的对账会重新看到它。
            if let Err(error) = self.apply_result(&pending, result) {
                eprintln!(
                    "yi-agent kanban: could not apply result for {}: {error}",
                    pending.card_id
                );
            }
        }
        settled_merge
    }

    /// 把一条已认领的回报落到看板上。
    fn apply_result(&self, pending: &PendingAction, result: &DriverResult) -> Result<(), String> {
        match (&pending.kind, result.ok) {
            (PendingKind::Launch, true) => match result.thread_id.as_deref() {
                // 映射落地：`running` + 记下 thread id。
                Some(thread_id) => self.mark_running(&pending.card_id.0, thread_id),
                // `ok` 却没有 thread id：无从记账，只能不落状态（会话确实起了，
                // 但它不在宿主的 `threads` 里，谁也对不上）。
                None => {
                    eprintln!(
                        "yi-agent kanban: launch of {} reported ok without a thread_id",
                        pending.card_id
                    );
                    Ok(())
                }
            },
            // 启动失败：卡 `failed` 并让出名额——失败的启动是可恢复的，
            // 不是死胡同（旧宿主在 `release` 里做的是同一件事）。原因经
            // `mark_terminal` 落到卡片上，`list` 读得到（spec §4.6）。
            (PendingKind::Launch, false) => {
                let reason = result
                    .error
                    .clone()
                    .unwrap_or_else(|| "launch failed".to_string());
                self.mark_terminal(&pending.card_id.0, "failed", Some(&reason))
            }
            // 合并动作的回报（独立合并卡首次 Launch / 实现卡续跑原会话）：
            // 统一由 `settle_merge_dispatch` 按 `MergeMode` 结算。**所有分支都必须
            // 先证明这条结果属于我刚才发的那一次**:动作 id 之外再核对绑定,迟到的
            // 旧结果、串线的结果才伤不到当前的 attempt（spec §6.10）。
            (PendingKind::Merge(merge), ok) => {
                debug_assert_eq!(merge.card_id, pending.card_id.0);
                self.settle_merge_dispatch(merge, result, ok)
            }
            // 手动恢复失联实现卡的结果：成功只说明指令进了原会话，卡片状态
            // 仍归模型；busy 只取消本次待办，其余交人工（见 `settle_resume_stale`）。
            (PendingKind::ResumeForStale, ok) => self.settle_resume_stale(pending, result, ok),
        }
    }
}
