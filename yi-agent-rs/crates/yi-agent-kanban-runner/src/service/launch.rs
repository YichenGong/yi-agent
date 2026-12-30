use super::*;

impl BoardService {
    pub(super) fn locked_cards(&self) -> Vec<Card> {
        persist::read_board(&self.state_dir).cards().to_vec()
    }

    /// 卡片会话由插件注入的环境变量：卡号 + 主仓库看板状态目录。
    ///
    /// 两个都要。`SUPERPOWERS_KANBAN_CARD` 让 `state --self` 认出是哪张卡；
    /// `SUPERPOWERS_KANBAN_STATE_DIR` 让 CLI 在 worktree 的 cwd 下仍能找到主仓库
    /// 看板——没有它，`default_state_dir()` 会退回 cwd，落到一块不存在的空看板，
    /// `state --self awaiting_merge` 报 `unknown card`。键名是插件的，宿主只透传。
    pub(super) fn session_env(&self, card_id: &str) -> Vec<(String, String)> {
        vec![
            ("SUPERPOWERS_KANBAN_CARD".to_string(), card_id.to_string()),
            (
                "SUPERPOWERS_KANBAN_STATE_DIR".to_string(),
                self.state_dir.to_string_lossy().into_owned(),
            ),
        ]
    }

    /// 新动作 id。带 `action_nonce`（pid + 时间戳）才不会与上一进程遗留的
    /// 动作撞击：若 id 只是本进程内的序号，重启后旧回报会被误认成新动作。
    pub(super) fn mint_action_id(&self) -> String {
        let mut inner = self.lock();
        inner.next_action_seq += 1;
        format!("act-{}-{}", inner.action_nonce, inner.next_action_seq)
    }

    pub(super) fn remember_pending(&self, action_id: &str, card_id: &CardId, kind: PendingKind) {
        let mut inner = self.lock();
        let dispatched_at_tick = inner.driver_tick_seq;
        inner.pending_actions.insert(
            action_id.to_string(),
            PendingAction {
                card_id: card_id.clone(),
                kind,
                resume: None,
                dispatched_at_tick,
                dispatched_at: std::time::Instant::now(),
            },
        );
    }

    /// 测试用：登记一条带派发身份的待办（生产侧只有 `dispatch_resume` 会建这种）。
    #[cfg(test)]
    pub(super) fn remember_pending_with_resume(
        &self,
        action_id: &str,
        card_id: &CardId,
        kind: PendingKind,
        thread_id: &str,
    ) {
        let mut inner = self.lock();
        let dispatched_at_tick = inner.driver_tick_seq;
        inner.pending_actions.insert(
            action_id.to_string(),
            PendingAction {
                card_id: card_id.clone(),
                kind,
                resume: Some(ResumeLedger {
                    action_id: action_id.to_string(),
                    thread_id: thread_id.to_string(),
                    expected_workdir: self.project_root.clone(),
                    merge_queued_at: None,
                }),
                dispatched_at_tick,
                dispatched_at: std::time::Instant::now(),
            },
        );
    }

    /// 取出并摘除待办条目：摘除即「这条回报已生效」，重复投递自然落空。
    pub(super) fn take_pending(&self, action_id: &str) -> Option<PendingAction> {
        self.lock().pending_actions.remove(action_id)
    }

    /// 自动归档「已到终态且超过宽限期」的卡；返回被归档的 id。
    ///
    /// 宽限期取自项目自己的日历（`archive_grace_hours`，默认 24）。每次 tick 读一次，
    /// 不缓存进 `Inner`——`Inner` 只放看板与租约，多一个字段要多一处同步。
    /// **永不**归档 `awaiting_merge`/`needs_you`/`running`/`queued`（`is_terminal` 已排除）。
    pub fn archive_due(&self, now: DateTime<Local>) -> Vec<CardId> {
        let hours = yi_agent_kanban_core::calendar::ConcurrencyCalendar::load_preferring_new(
            &self.state_dir,
        )
        .archive_grace_hours;
        let grace = chrono::Duration::hours(hours.min(24 * 30) as i64);
        persist::with_board(&self.state_dir, |board| Ok(board.archive_due(now, grace)))
            .unwrap_or_default()
    }

    /// 检查队首实现卡的 worktree 是否已就绪；若未就绪则触发单通道后台预建并返回 `Ok(false)`。
    ///
    /// 返回 `Ok(true)` 表示可以进入同步认领（队空或目标 worktree 已存在）。
    /// 整个过程**不修改卡片状态、不占租约**，避免把耗时的 `git worktree add` 放在
    /// `driver/next` 的 3 秒超时路径里。
    fn ensure_head_worktree_ready_async(&self) -> Result<bool, String> {
        // 后台预建仍在途时，本拍必须等：`git worktree add` 会先建出
        // `<target>/.git` 再检出工作树，若只看 `.git` 是否存在就会把半成品
        // worktree 当成就绪。槽位只在 `WorktreePrepGuard::drop`（即
        // `ensure_worktree` 返回）后清空，所以 `worktree_prep.is_none()` 时
        // 看到的 `.git` 一定来自已完成预建或既有 worktree。
        if self.lock().worktree_prep.is_some() {
            return Ok(false);
        }

        let candidate: Option<(CardId, PathBuf, PathBuf)> =
            persist::with_board(&self.state_dir, |board| {
                Ok(board.next_startable().and_then(|card_id| {
                    board
                        .get(&card_id)
                        .map(|card| (card_id, card.spec_path.clone(), card.plan_path.clone()))
                }))
            })?;
        let Some((card_id, spec_path, plan_path)) = candidate else {
            return Ok(true);
        };

        let target = crate::worktree::worktree_path(&self.project_root, &card_id);
        if target.join(".git").exists() {
            // `.git` 存在不够：可能在第一步检查之后有预建刚启动，其 git 已建出
            // `.git` 而仍在检出。再短锁复核一次槽位。
            if self.lock().worktree_prep.is_some() {
                return Ok(false);
            }
            return Ok(true);
        }

        // 严格单通道串行：已有任意后台建树在跑，本拍直接等下一拍，避免多条
        // `git worktree add` 并发抢 `.git/index.lock`。
        {
            let mut inner = self.lock();
            if inner.worktree_prep.is_some() {
                return Ok(false);
            }
            inner.worktree_prep = Some(WorktreePrep {
                card_id: card_id.clone(),
            });
        }

        let inner = Arc::clone(&self.inner);
        let project_root = self.project_root.clone();
        let state_dir = self.state_dir.clone();
        let branch = format!("kanban/{}", slugify(&card_id));
        let worker_card_id = card_id.clone();
        let spawn_result = std::thread::Builder::new()
            .name(format!("kanban-wt-{}", slugify(&card_id)))
            .spawn(move || {
                let _guard = WorktreePrepGuard {
                    inner,
                    card_id: worker_card_id.clone(),
                };
                let built =
                    ensure_worktree(&project_root, &worker_card_id, &branch).and_then(|path| {
                        crate::worktree::sync_card_docs_into_worktree(
                            &project_root,
                            &path,
                            &spec_path,
                            &plan_path,
                        )?;
                        Ok(path)
                    });
                if let Err(error) = built {
                    let reason = format!("worktree for {} failed: {error}", worker_card_id);
                    let _ = persist::with_board(&state_dir, |board| {
                        // 仅当卡片仍处于 Queued 时标 Failed，避免覆盖期间人工操作。
                        if board
                            .get(&worker_card_id)
                            .is_some_and(|card| card.state == CardState::Queued)
                        {
                            let _ = board.transition(&worker_card_id, CardState::Failed);
                            let _ = board.set_detail(&worker_card_id, Some(reason.clone()));
                        }
                        Ok(())
                    });
                    eprintln!("yi-agent kanban: background {reason}");
                }
            });

        if let Err(error) = spawn_result {
            let mut inner = self.lock();
            if inner
                .worktree_prep
                .as_ref()
                .is_some_and(|prep| prep.card_id == card_id)
            {
                inner.worktree_prep = None;
            }
            return Err(format!(
                "could not spawn background worktree builder for {}: {error}",
                card_id.0
            ));
        }

        Ok(false)
    }

    /// 认领下一张排队卡：先补账本进程已占的槽位，再领新租约、建 worktree。
    ///
    /// 名额的判据只有一条：**全局租约池还有空位**。卡片状态不参与——一张标了
    /// `done` 但会话仍在跑回合的卡仍然占着它的租约；反过来，仅加载但已空闲的
    /// 会话不占槽（见 `reconcile_leases` 与 `Observation::holds_lease`）。
    pub fn next_launch(
        &self,
        budget: usize,
        now: DateTime<Local>,
    ) -> Result<Option<LaunchClaim>, String> {
        // 全机余量为 0：这一拍不起会话。合并队列与启动共用这份余量，所以闸门
        // 必须在拿租约**之前**——否则会先占一个槽才发现起不了。
        if budget == 0 {
            return Ok(None);
        }
        // 自动任务闸门：排空中或上游依赖缺失时不认领新卡。
        //
        // 放在拿租约**之前**是硬要求：先占槽再发现起不了，槽会白占一拍，
        // 而排空期间那一拍正是屏障在等的。返回 `Ok(None)` 而不是 `Err`：
        // "本拍没有动作"是正常结论，报错会诱使宿主把已经消费的回报判成没送到。
        if let Some(reason) = self.launch_blocked_reason() {
            eprintln!("yi-agent kanban: not launching: {reason}");
            return Ok(None);
        }
        let Some(dir) = self.leases_dir.as_deref() else {
            return Err("no lease directory".into());
        };
        // 租约池按**峰值**开，不用 `budget`：`acquire_in` 按 `0..limit` 编号复用
        // 槽位，拿会变小的 `budget` 去开池会让两批会话撞到同一个槽。
        let limit = self.calendar().limit_at(now) as usize;
        // 先补账，再占槽（全程不持 Inner）：内存里的租约可能已经对应到死掉的
        // 会话（或反过来说，磁盘上还有活会话但本进程是刚重启的，手里一个租约
        // 都没有）。这一步把「谁该占槽」与「实际占槽」对齐，否则重启后名额会被
        // 别的项目抢走。
        self.reconcile_leases(limit as u16);
        if self.async_worktree && !self.ensure_head_worktree_ready_async()? {
            return Ok(None);
        }
        // 再占槽：拿不到就说明名额已满（含本进程自己已持有的）。
        let Some(lease) = lease::acquire_in(dir, limit) else {
            return Ok(None);
        };

        struct ClaimedCard {
            card_id: CardId,
            title: String,
            spec_path: PathBuf,
            plan_path: PathBuf,
        }

        // 阶段 1：短 `board.lock` 认领并落盘 `Running`（无 Inner、无 git 子进程）。
        //
        // 认领即占槽：卡片一旦进了 `Running`，它就必须有租约兜着，所以租约在
        // 认领**之前**就拿到了；队空时把它原地丢掉（drop 即释放）。
        //
        // `claim_next_launch` 只认实现卡：合并卡（`CardKind::Merge`）永不经这条
        // 通路启动，只走合并队列（`MergeQueued` → `promote_merge_queue`），由
        // `merge_gate` 与 attempt 记录保护。
        let claimed = persist::with_board(&self.state_dir, |board| {
            let Some(card_id) = board.claim_next_launch() else {
                return Ok(None);
            };
            let title = title_for(board, &card_id);
            let (spec_path, plan_path) = board
                .get(&card_id)
                .map(|card| (card.spec_path.clone(), card.plan_path.clone()))
                .unwrap_or_default();
            Ok(Some(ClaimedCard {
                card_id,
                title,
                spec_path,
                plan_path,
            }))
        })?;
        let Some(claimed) = claimed else {
            drop(lease);
            return Ok(None);
        };

        // 阶段 2：双锁皆无，在锁外执行 git 子进程准备 worktree。
        //
        // 这是本函数唯一做重活的地方，也正是必须两阶段的原因：`ensure_worktree`
        // 会 fork git、可能跑几秒。若还把 `inner` 或 `board.lock` 攥在手里，
        // 整个 daemon 这一拍都被一次 git 调用拖住。
        let branch = format!("kanban/{}", slugify(&claimed.card_id));
        let workdir_result = ensure_worktree(&self.project_root, &claimed.card_id, &branch)
            .and_then(|path| {
                crate::worktree::sync_card_docs_into_worktree(
                    &self.project_root,
                    &path,
                    &claimed.spec_path,
                    &claimed.plan_path,
                )?;
                Ok(path)
            })
            .map_err(|error| error.to_string());

        // 阶段 3：短 `board.lock` 落账（写 workdir 或标 Failed），再短锁 Inner
        // 入库租约。
        let workdir = match workdir_result {
            Ok(path) => path,
            Err(error) => {
                // 认领即占槽：建 worktree 失败必须把卡片标为 Failed **并落盘**，
                // 否则它会卡在 Running 永远不再被认领。
                //
                // 判词一并落盘：这是全自动路径上最常见的启动失败，只写 stderr
                // 的话重启后无处可查。**先落盘，再返回 `Err`**——`with_board`
                // 在闭包返回 `Err` 时不会保存，所以闭包必须成功返回，错误留到
                // 这里再抛。
                let reason = format!("worktree for {} failed: {error}", claimed.card_id);
                let _ = persist::with_board(&self.state_dir, |board| {
                    if board.get(&claimed.card_id).is_some() {
                        let _ = board.transition(&claimed.card_id, CardState::Failed);
                        let _ = board.set_detail(&claimed.card_id, Some(reason.clone()));
                    }
                    Ok(())
                });
                // 卡片没启动成功，名额必须还回池子，否则这一槽白占一拍。
                drop(lease);
                return Err(reason);
            }
        };

        if let Err(error) = persist::with_board(&self.state_dir, |board| {
            board
                .set_workdir(&claimed.card_id, workdir.clone())
                .map_err(|err| err.to_string())
        }) {
            drop(lease);
            return Err(error);
        }

        // 短锁入库：同一张卡若已有一份租约（并发补账），旧的那份在锁外 drop。
        let replaced = {
            let mut inner = self.lock();
            inner.leases.insert(claimed.card_id.clone(), lease)
        };
        drop(replaced);

        Ok(Some(LaunchClaim {
            card_id: claimed.card_id.0,
            workdir,
            title: claimed.title,
        }))
    }
}

/// 宿主报的这条会话闲不闲；`None` = 宿主账上没有这台会话，判不了。
/// 会话标题：由 spec 文件名派生，如 `a.spec.md` → `看板 · a.spec`。
fn title_for(board: &Board, id: &CardId) -> String {
    let spec = board
        .get(id)
        .map(|card| card.spec_path.clone())
        .unwrap_or_default();
    let stem = spec
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| id.0.clone());
    format!("看板 · {stem}")
}
