# 看板合并派发与失联恢复弹性（Merge & Resume Dispatch Resilience）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为看板 `PendingKind::Merge`（含实现卡 `ResumeAppend` 与独立合并卡 `Standalone`）和 `PendingKind::ResumeForStale` 补齐「IPC 写回失败即时回滚」与「待回报超时兜底」两层自愈闭环，彻底消除 3s IPC 超时断连或宿主丢弃回报导致的合并队列永久卡死与并发租约泄漏。

**Architecture:** 复用 2026-12-17 Launch 弹性已建立的 `Dispatch::on_reply_write_failed` 钩子与 `(ticks, wall-clock)` 双门槛超时回收骨架，并将其按 `PendingKind` 统一分流；所有对 `merge.attempt.json` 与 `board.json` 的状态迁移严格经 `MergeJournal::with_board` 与 `BoardTx` 完成，保证 `plugin.lock -> lease -> merge.lock -> board.lock` 锁顺序与「确定未送达才回退、不确定必保守降级 `Uncertain`」安全底线。

**Tech Stack:** Rust (`yi-agent-kanban-runner`, `yi-agent-kanban-core`, `yi-agent-kanban-ipc`), `cargo nextest`, `just ci-fast` / `just ci`

## Global Constraints

- 严格遵守锁顺序契约：`plugin.lock -> lease -> merge.lock -> board.lock`。
- 持有 `BoardService::lock()`（`Inner` 内存互斥锁）期间**严禁**执行磁盘 I/O、`FileLock` 获取、子进程调用或 drop `MergeLock` / `Lease`；所有文件锁句柄必须在 `Inner` 锁外 drop。
- 绝不在持有 `board.lock`（`with_board` 闭包内）时调用 `release_dispatch_resources`。
- 不修改 `DEFAULT_TIMEOUT = 3s`、IPC 线协议格式、`merge.attempt.json` v1 schema、`merge_recover` 命令语义与 `merge::default_branch`/`prepare` 热路径。
- 确定未送达（IPC 写回失败）且身份与 `Pending` 阶段校验全部通过时，才回退合并卡到 `MergeQueued` 并保留原 `(merge_queued_at, merge_priority)`；不确定是否送达（超期未回报）时，**绝不**自动退回重派，必须降级为 `Uncertain` 并保留安全门与租约保护。
- Commit message 使用 conventional commits（首行 <= 72 字符），不要写 `Co-Authored-By`。

---

### Task 1: `MergeJournal::mark_pending_uncertain_in_board` 仅降级 `Pending` 记录

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_journal.rs:200-230`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_journal.rs` (`mod tests`)

**Interfaces:**
- Consumes: `MergeJournal::require_tx(&self, tx: &BoardTx<'_>) -> Result<(), String>`, `crate::merge_attempt::{read, save}`
- Produces: `pub fn MergeJournal::mark_pending_uncertain_in_board(&self, tx: &BoardTx<'_>, card_id: &str, action_id: &str, reason: &str) -> Result<bool, String>`

- [ ] **Step 1: Write the failing test in `merge_journal.rs`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_journal.rs` 的 `mod tests` 末尾追加以下测试：

```rust
    #[test]
    fn mark_pending_uncertain_in_board_only_transitions_matching_pending_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let journal = MergeJournal::new(&state_dir);

        // 1) 无记录 -> Ok(false)
        let missing = journal
            .with_board(|_, tx| {
                journal.mark_pending_uncertain_in_board(tx, "card-1", "act-1", "timed out")
            })
            .unwrap();
        assert!(!missing);

        // 2) 写入 Pending 记录，action_id 不匹配 -> Ok(false)，盘上仍是 Pending
        let record = MergeAttemptRecord {
            version: ATTEMPT_VERSION,
            card_id: "card-1".to_string(),
            action_id: "act-1".to_string(),
            thread_id: Some("thread-1".to_string()),
            expected_workdir: PathBuf::from("/tmp/wt"),
            merge_queued_at: None,
            phase: MergePhase::Pending,
            reason: None,
            started_at: chrono::Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap(),
        };
        journal
            .with_board(|_, tx| journal.record_pending_in_board(tx, &record))
            .unwrap();

        let wrong_action = journal
            .with_board(|_, tx| {
                journal.mark_pending_uncertain_in_board(tx, "card-1", "act-other", "wrong")
            })
            .unwrap();
        assert!(!wrong_action);
        assert_eq!(journal.read_attempt().unwrap().unwrap().phase, MergePhase::Pending);

        // 3) 匹配 Pending -> Ok(true)，盘上变为 Uncertain 且写入 reason
        let marked = journal
            .with_board(|_, tx| {
                journal.mark_pending_uncertain_in_board(tx, "card-1", "act-1", "ack timeout")
            })
            .unwrap();
        assert!(marked);
        let after = journal.read_attempt().unwrap().unwrap();
        assert_eq!(after.phase, MergePhase::Uncertain);
        assert_eq!(after.reason.as_deref(), Some("ack timeout"));

        // 4) 已是 Uncertain -> Ok(false)，不覆写原 reason
        let second = journal
            .with_board(|_, tx| {
                journal.mark_pending_uncertain_in_board(tx, "card-1", "act-1", "overwrite")
            })
            .unwrap();
        assert!(!second);
        assert_eq!(
            journal.read_attempt().unwrap().unwrap().reason.as_deref(),
            Some("ack timeout")
        );

        // 5) 已升 Accepted -> Ok(false)，绝不降级
        let accepted = MergeAttemptRecord {
            phase: MergePhase::Accepted,
            reason: None,
            ..record
        };
        crate::merge_attempt::save(&state_dir, &accepted).unwrap();
        let on_accepted = journal
            .with_board(|_, tx| {
                journal.mark_pending_uncertain_in_board(tx, "card-1", "act-1", "should not run")
            })
            .unwrap();
        assert!(!on_accepted);
        assert_eq!(
            journal.read_attempt().unwrap().unwrap().phase,
            MergePhase::Accepted
        );
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(mark_pending_uncertain_in_board_only_transitions_matching_pending_attempt)'
```
Expected: FAIL with compile error (`no method named mark_pending_uncertain_in_board found for struct MergeJournal`).

- [ ] **Step 3: Implement `mark_pending_uncertain_in_board` in `merge_journal.rs`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_journal.rs` 的 `mark_uncertain_in_board` 方法之后紧接着新增：

```rust
    /// 仅当盘上属于 `(card_id, action_id)` 的记录仍处于 `Pending` 阶段时，将其降级为
    /// `Uncertain` 并写下原因。
    ///
    /// 用于待回报超时兜底：已经升为 `Accepted`、已经带有明确原因的 `Uncertain`、
    /// 不存在或已换归属的记录一律返回 `Ok(false)` 且**不写盘**。
    pub fn mark_pending_uncertain_in_board(
        &self,
        tx: &BoardTx<'_>,
        card_id: &str,
        action_id: &str,
        reason: &str,
    ) -> Result<bool, String> {
        self.require_tx(tx)?;
        let Some(current) = crate::merge_attempt::read(&self.state_dir)? else {
            return Ok(false);
        };
        if current.card_id != card_id
            || current.action_id != action_id
            || current.phase != MergePhase::Pending
        {
            return Ok(false);
        }
        let uncertain = MergeAttemptRecord {
            phase: MergePhase::Uncertain,
            reason: Some(reason.to_string()),
            ..current
        };
        crate::merge_attempt::save(&self.state_dir, &uncertain)?;
        Ok(true)
    }
```

- [ ] **Step 4: Run test to verify it passes**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(mark_pending_uncertain_in_board_only_transitions_matching_pending_attempt)'
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_journal.rs
git commit -m "feat(kanban): add Pending-only Uncertain transition to MergeJournal"
```

---

### Task 2: 层 1 — 统一 IPC 写回失败即时回滚（`Launch` / `Merge` / `ResumeForStale`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs:410-495`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/leases.rs:274-330`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs:1757-1770` (临时将旧调用点切到 `rollback_undelivered_action`，避免中间提交编译失败；完整路由放开与测试在 Task 4 完成)
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs:6222-6305`

**Interfaces:**
- Consumes: `MergeJournal::with_board`, `MergeJournal::read_attempt`, `MergeJournal::clear_if_matches_in_board`, `BoardService::release_dispatch_resources`, `merge_attempt_belongs_to`
- Produces:
  - `pub(super) fn BoardService::rollback_undelivered_merge(&self, merge: &PendingMergeAction)`
  - `pub fn BoardService::rollback_undelivered_action(&self, action_id: &str)`

- [ ] **Step 1: Write the failing tests in `service/tests.rs`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs` 中：
1. 将既有 `rollback_undelivered_launch_requeues_card_and_releases_lease` 中的 `rollback_undelivered_launch` 改为 `rollback_undelivered_action`；
2. 将既有 `rollback_undelivered_launch_ignores_merge_actions_and_already_bound_cards` 重命名为 `rollback_undelivered_launch_ignores_already_bound_cards`（只保留已绑定普通 Launch 不被退回 `Queued` 的断言）；
3. 紧接着追加 4 个新的单元测试：
   - `rollback_undelivered_merge_resume_restores_queue_position_and_releases_gate`
   - `rollback_undelivered_merge_standalone_restores_queue_and_releases_gate`
   - `rollback_undelivered_merge_refuses_when_accepted_or_card_changed`
   - `rollback_undelivered_resume_for_stale_clears_pending_and_releases_lease`

```rust
#[test]
fn rollback_undelivered_merge_resume_restores_queue_position_and_releases_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    one_slot_only(&service);

    // 把 card-1 推进到 AwaitingMerge 并绑定会话与 workdir。
    let launch = launched(&service);
    let launch_id = match launch {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch, got {other:?}"),
    };
    service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[DriverResult {
                action_id: launch_id,
                ok: true,
                thread_id: Some("thread-1".to_string()),
                error: None,
                error_code: None,
            }],
            Some(0),
            &no_caps(),
        )
        .unwrap();
    service
        .mark_terminal("card-1", "awaiting_merge", None)
        .unwrap();
    service.merge_request("card-1").unwrap();
    service.merge_prioritize("card-1").unwrap();
    let before = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(before.state, CardState::MergeQueued);
    assert!(before.merge_queued_at.is_some());
    assert!(before.merge_priority.is_some());

    // 派发合并动作（ResumeAppend）。
    let action = resume_action(&service, &[facts("thread-1", true, true)])
        .expect("head card-1 should dispatch merge");
    let action_id = match action {
        DriverAction::ResumeAppend { action_id, .. } => action_id,
        other => panic!("expected ResumeAppend, got {other:?}"),
    };
    assert_eq!(
        service.merge_journal().read_attempt().unwrap().unwrap().phase,
        crate::merge_journal::MergePhase::Pending
    );

    // 模拟 IPC 写回失败（Broken pipe）。
    service.rollback_undelivered_action(&action_id);

    let after = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(after.state, CardState::MergeQueued);
    assert_eq!(after.merge_queued_at, before.merge_queued_at);
    assert_eq!(after.merge_priority, before.merge_priority);
    assert!(service.merge_journal().read_attempt().unwrap().is_none());
    assert!(service.lock().merge_gate.is_none());
    assert!(service.lock().pending_actions.is_empty());
    assert!(service.lock().leases.is_empty());

    // 下一拍能够无感重新派发同一张卡的合并。
    let retry = resume_action(&service, &[facts("thread-1", true, true)])
        .expect("rolled-back merge must re-dispatch on the next tick");
    assert!(matches!(
        retry,
        DriverAction::ResumeAppend { ref card_id, .. } if card_id == "card-1"
    ));
}

#[test]
fn rollback_undelivered_merge_standalone_restores_queue_and_releases_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = BoardService::new(&project).with_leases_dir(dir.path().join("leases"));
    one_slot_only(&service);

    // 准备一个可合并的独立分支并投递独立合并卡。
    assert!(
        std::process::Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["branch", "feat/standalone-rollback"])
            .status()
            .unwrap()
            .success()
    );
    let card_id = "merge-standalone-1".to_string();
    persist::with_board(&service.state_dir, |board| {
        board.enqueue_merge(
            CardId::new(card_id.clone()),
            "feat/standalone-rollback".to_string(),
            "main".to_string(),
            None,
            chrono::Local::now(),
        );
        Ok(())
    })
    .unwrap();
    let before = persist::read_board(&service.state_dir)
        .get(&CardId::new(card_id.clone()))
        .unwrap()
        .clone();
    assert_eq!(before.state, CardState::MergeQueued);

    let action = service
        .driver_step(&[], &[], Some(0), &no_caps())
        .unwrap()
        .expect("standalone merge card should launch");
    let action_id = match action {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch for standalone merge, got {other:?}"),
    };

    service.rollback_undelivered_action(&action_id);

    let after = persist::read_board(&service.state_dir)
        .get(&CardId::new(card_id.clone()))
        .unwrap()
        .clone();
    assert_eq!(after.state, CardState::MergeQueued);
    assert_eq!(after.merge_queued_at, before.merge_queued_at);
    assert_eq!(after.merge_priority, before.merge_priority);
    assert!(service.merge_journal().read_attempt().unwrap().is_none());
    assert!(service.lock().merge_gate.is_none());
    assert!(service.lock().pending_actions.is_empty());
    assert!(service.lock().leases.is_empty());

    let retry = service
        .driver_step(&[], &[], Some(0), &no_caps())
        .unwrap()
        .expect("rolled-back standalone merge must re-dispatch");
    assert!(matches!(
        retry,
        DriverAction::Launch { card_id: ref id, .. } if id == &card_id
    ));
}

#[test]
fn rollback_undelivered_merge_refuses_when_accepted_or_card_changed() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    one_slot_only(&service);

    let launch = launched(&service);
    let launch_id = match launch {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch, got {other:?}"),
    };
    service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[DriverResult {
                action_id: launch_id,
                ok: true,
                thread_id: Some("thread-1".to_string()),
                error: None,
                error_code: None,
            }],
            Some(0),
            &no_caps(),
        )
        .unwrap();
    service
        .mark_terminal("card-1", "awaiting_merge", None)
        .unwrap();
    service.merge_request("card-1").unwrap();

    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let action_id = match action {
        DriverAction::ResumeAppend { action_id, .. } => action_id,
        other => panic!("expected ResumeAppend, got {other:?}"),
    };

    // 手动把 attempt 升为 Accepted，模拟写回失败回调到达前已被受理的极端竞态。
    let journal = service.merge_journal();
    journal
        .with_board(|_, tx| {
            journal.promote_to_accepted_in_board(tx, "card-1", &action_id, None)
        })
        .unwrap();

    service.rollback_undelivered_action(&action_id);

    // 卡片仍保持 Running，安全记录仍为 Accepted，合并门未被拆掉。
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Running);
    assert_eq!(
        journal.read_attempt().unwrap().unwrap().phase,
        crate::merge_journal::MergePhase::Accepted
    );
    assert!(service.lock().merge_gate.is_some());
}

#[test]
fn rollback_undelivered_resume_for_stale_clears_pending_and_releases_lease() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service = service_with_card(&project);
    one_slot_only(&service);

    // 构造 Running 且持有租约与 ResumeForStale pending action 的现场。
    let launch = launched(&service);
    let launch_id = match launch {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch, got {other:?}"),
    };
    service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[DriverResult {
                action_id: launch_id,
                ok: true,
                thread_id: Some("thread-1".to_string()),
                error: None,
                error_code: None,
            }],
            Some(0),
            &no_caps(),
        )
        .unwrap();
    service.remember_pending_with_resume(
        "act-stale-1",
        &CardId::new("card-1"),
        PendingKind::ResumeForStale,
        "thread-1",
    );

    service.rollback_undelivered_action("act-stale-1");

    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Running);
    assert!(!service.lock().pending_actions.contains_key("act-stale-1"));
    assert!(!service.lock().leases.contains_key(&CardId::new("card-1")));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(rollback_undelivered_)'
```
Expected: FAIL with compile error (`no method named rollback_undelivered_action`).

- [ ] **Step 3: Implement `rollback_undelivered_merge` and `rollback_undelivered_action`**

1. 在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs` 的 `requeue_after_busy_merge` 之后新增 `rollback_undelivered_merge`：

```rust
    /// IPC 写回失败（确定宿主未收到 `driver/next` 动作）时的合并派发原子回滚。
    ///
    /// 在单次 `board.lock`（`MergeJournal::with_board`）内校验：
    /// 1. 盘上 `merge.attempt.json` 仍属于本次 `(card_id, action_id)`（含 `Resume`
    ///    的 `thread_id` 一致性）且处于 `MergePhase::Pending`；
    /// 2. 卡片仍处于派发留下的 `Running` 且会话/工作树绑定未变；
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
            Ok(cleared)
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
```

2. 在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/leases.rs` 中将 `rollback_undelivered_launch` 替换为 `rollback_undelivered_action`：

```rust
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
                // 锁外释放文件锁租约；卡片保持 Running，下一拍按正常失联恢复重派。
                drop(lease);
                eprintln!(
                    "yi-agent kanban: rolled back undelivered stale-resume {action_id} for {}",
                    card_id.0
                );
            }
        }
    }
```

3. 在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs:1767` 将 `self.service.rollback_undelivered_launch(action_id);` 临时更新为 `self.service.rollback_undelivered_action(action_id);`。

- [ ] **Step 4: Run tests to verify they pass**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(rollback_undelivered_)'
```
Expected: ALL PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/leases.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs
git commit -m "feat(kanban): roll back undelivered merge and stale-resume actions on IPC write failure"
```

---

### Task 3: 层 2 — 统一待回报超时兜底（`reap_expired_pending_actions`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/leases.rs:193-273`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs:254-258`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`

**Interfaces:**
- Consumes: `MergeJournal::mark_pending_uncertain_in_board` (Task 1)
- Produces:
  - `pub(super) fn BoardService::expire_unacknowledged_merge(&self, merge: &PendingMergeAction, ticks: u64, secs: u64)`
  - `pub(super) fn BoardService::reap_expired_pending_actions(&self, tick_seq: u64, now: std::time::Instant)`

- [ ] **Step 1: Write the failing tests in `service/tests.rs`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs` 中既有 `unacknowledged_launch_*` 测试之后追加 3 个单元测试：
1. `unacknowledged_merge_transitions_attempt_to_uncertain_and_preserves_gate`
2. `merge_result_arriving_on_threshold_tick_is_consumed_not_expired`
3. `unacknowledged_resume_for_stale_transitions_to_needs_you_and_releases_lease`

```rust
#[test]
fn unacknowledged_merge_transitions_attempt_to_uncertain_and_preserves_gate() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service =
        service_with_card(&project).with_launch_ack_timeout(std::time::Duration::from_millis(20));
    one_slot_only(&service);

    // 推进到 MergeQueued 并派发合并动作。
    let launch = launched(&service);
    let launch_id = match launch {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch, got {other:?}"),
    };
    service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[DriverResult {
                action_id: launch_id,
                ok: true,
                thread_id: Some("thread-1".to_string()),
                error: None,
                error_code: None,
            }],
            Some(0),
            &no_caps(),
        )
        .unwrap();
    service
        .mark_terminal("card-1", "awaiting_merge", None)
        .unwrap();
    service.merge_request("card-1").unwrap();

    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let action_id = match action {
        DriverAction::ResumeAppend { action_id, .. } => action_id,
        other => panic!("expected ResumeAppend, got {other:?}"),
    };

    // 超过墙钟窗口且经过 3 拍仍无回报：降级为 Uncertain，保留安全门与租约。
    std::thread::sleep(std::time::Duration::from_millis(30));
    for _ in 0..3 {
        let next = service
            .driver_step(&[facts("thread-1", true, true)], &[], Some(0), &no_caps())
            .unwrap();
        assert!(next.is_none());
    }

    let attempt = service.merge_journal().read_attempt().unwrap().unwrap();
    assert_eq!(attempt.action_id, action_id);
    assert_eq!(attempt.phase, crate::merge_journal::MergePhase::Uncertain);
    assert!(
        attempt
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("received no acknowledgement") && r.contains("merge_recover")),
        "unexpected uncertain reason: {:?}",
        attempt.reason
    );
    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::Running);
    assert_eq!(card.detail, attempt.reason);
    assert!(service.lock().merge_gate.is_some());
    assert!(service.lock().pending_actions.is_empty());
    assert!(service.lock().leases.contains_key(&CardId::new("card-1")));
}

#[test]
fn merge_result_arriving_on_threshold_tick_is_consumed_not_expired() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service =
        service_with_card(&project).with_launch_ack_timeout(std::time::Duration::from_millis(20));
    one_slot_only(&service);

    let launch = launched(&service);
    let launch_id = match launch {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch, got {other:?}"),
    };
    service
        .driver_step(
            &[facts("thread-1", true, true)],
            &[DriverResult {
                action_id: launch_id,
                ok: true,
                thread_id: Some("thread-1".to_string()),
                error: None,
                error_code: None,
            }],
            Some(0),
            &no_caps(),
        )
        .unwrap();
    service
        .mark_terminal("card-1", "awaiting_merge", None)
        .unwrap();
    service.merge_request("card-1").unwrap();

    let action = resume_action(&service, &[facts("thread-1", true, true)]).unwrap();
    let action_id = match action {
        DriverAction::ResumeAppend { action_id, .. } => action_id,
        other => panic!("expected ResumeAppend, got {other:?}"),
    };

    std::thread::sleep(std::time::Duration::from_millis(30));
    // 前 2 拍不触发超时。
    service
        .driver_step(&[facts("thread-1", true, true)], &[], Some(0), &no_caps())
        .unwrap();
    service
        .driver_step(&[facts("thread-1", true, true)], &[], Some(0), &no_caps())
        .unwrap();
    // 第 3 拍刚好带回成功回报：先 consume_results，必须正常升 Accepted。
    service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[DriverResult {
                action_id,
                ok: true,
                thread_id: Some("thread-1".to_string()),
                error: None,
                error_code: None,
            }],
            Some(0),
            &no_caps(),
        )
        .unwrap();

    let attempt = service.merge_journal().read_attempt().unwrap().unwrap();
    assert_eq!(attempt.phase, crate::merge_journal::MergePhase::Accepted);
}

#[test]
fn unacknowledged_resume_for_stale_transitions_to_needs_you_and_releases_lease() {
    let dir = tempfile::tempdir().unwrap();
    let project = project_with_worktree(dir.path());
    let service =
        service_with_card(&project).with_launch_ack_timeout(std::time::Duration::from_millis(20));
    one_slot_only(&service);

    let launch = launched(&service);
    let launch_id = match launch {
        DriverAction::Launch { action_id, .. } => action_id,
        other => panic!("expected Launch, got {other:?}"),
    };
    service
        .driver_step(
            &[facts("thread-1", true, false)],
            &[DriverResult {
                action_id: launch_id,
                ok: true,
                thread_id: Some("thread-1".to_string()),
                error: None,
                error_code: None,
            }],
            Some(0),
            &no_caps(),
        )
        .unwrap();
    service.remember_pending_with_resume(
        "act-stale-timeout",
        &CardId::new("card-1"),
        PendingKind::ResumeForStale,
        "thread-1",
    );

    std::thread::sleep(std::time::Duration::from_millis(30));
    // 宿主连续 3 拍报告 thread-1 不在热表（stale）且无回报。
    for _ in 0..3 {
        service
            .driver_step(&[], &[], Some(0), &no_caps())
            .unwrap();
    }

    let card = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(card.state, CardState::NeedsYou);
    assert!(
        card.detail
            .as_deref()
            .is_some_and(|d| d.contains("stale-resume action act-stale-timeout")),
        "unexpected detail: {:?}",
        card.detail
    );
    assert!(service.lock().pending_actions.is_empty());
    assert!(!service.lock().leases.contains_key(&CardId::new("card-1")));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(unacknowledged_merge_|merge_result_arriving_on_threshold_|unacknowledged_resume_for_stale_)'
```
Expected: FAIL (`unacknowledged_merge_*` 仍停留在 `Pending`，`unacknowledged_resume_for_stale_*` 仍停留在 `Running`).

- [ ] **Step 3: Implement `expire_unacknowledged_merge` and `reap_expired_pending_actions`**

1. 在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs` 新增 `expire_unacknowledged_merge`：

```rust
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
```

2. 在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/leases.rs` 中将 `reap_expired_launches` 重命名为 `reap_expired_pending_actions` 并扩展分流：

```rust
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
```

3. 在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs:256` 将 `self.reap_expired_launches(tick_seq, std::time::Instant::now());` 更新为 `self.reap_expired_pending_actions(tick_seq, std::time::Instant::now());`。

- [ ] **Step 4: Run tests to verify they pass**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(unacknowledged_|merge_result_arriving_on_threshold_|launch_result_arriving_)'
```
Expected: ALL PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/leases.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs
git commit -m "feat(kanban): reap expired merge and stale-resume pending actions"
```

---

### Task 4: `QueryDispatch::on_reply_write_failed` 放开路由与全量验证

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs:1757-1770`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs:4201-4320`

**Interfaces:**
- Consumes: `BoardService::rollback_undelivered_action(&self, action_id: &str)` (Task 2)
- Produces: `QueryDispatch::on_reply_write_failed` 覆盖顶层 `kind == "launch"` 与 `kind == "resume_append"`

- [ ] **Step 1: Write the failing test in `cli.rs`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs` 中既有 `on_reply_write_failed_rolls_back_only_a_top_level_driver_next_launch` 之后新增测试 `on_reply_write_failed_rolls_back_driver_next_resume_append_merge`：

```rust
    #[test]
    fn on_reply_write_failed_rolls_back_driver_next_resume_append_merge() {
        use crate::service::BoardService;
        use yi_agent_kanban_core::board::Board;
        use yi_agent_kanban_core::card::{CardId, CardState};
        use yi_agent_kanban_ipc::server::Dispatch;

        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["init", "-b", "main"])
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["config", "user.email", "test@example.com"])
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["config", "user.name", "Test"])
            .status()
            .unwrap()
            .success());
        std::fs::write(project.join("README.md"), "hello\n").unwrap();
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["add", "."])
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["commit", "-m", "init"])
            .status()
            .unwrap()
            .success());

        let state_dir = project.join(".yi-agent").join("superpowers-kanban");
        std::fs::create_dir_all(&state_dir).unwrap();
        let spec = project.join("spec.md");
        let plan = project.join("plan.md");
        std::fs::write(&spec, "spec").unwrap();
        std::fs::write(&plan, "plan").unwrap();
        let mut board = Board::default();
        board.add_card("card-1", "Card 1", spec, plan).unwrap();
        crate::persist::write_board(&state_dir, &board).unwrap();

        let service = std::sync::Arc::new(
            BoardService::new(&project).with_leases_dir(dir.path().join("leases")),
        );
        let dispatch = QueryDispatch {
            service: std::sync::Arc::clone(&service),
            state_dir: state_dir.clone(),
        };

        // 走 driver/next 启动卡片、绑定会话、转 AwaitingMerge、入合并队列。
        let launch_reply = dispatch
            .handle(
                "driver/next",
                &serde_json::json!({
                    "threads": [],
                    "results": [],
                    "sessions_running": 0,
                    "capabilities": { "actions": ["launch", "resume_append"] }
                }),
            )
            .unwrap();
        let launch_id = launch_reply["action_id"].as_str().unwrap().to_string();
        dispatch
            .handle(
                "driver/next",
                &serde_json::json!({
                    "threads": [{ "thread_id": "thread-1", "alive": true, "idle": true }],
                    "results": [{ "action_id": launch_id, "ok": true, "thread_id": "thread-1" }],
                    "sessions_running": 0,
                    "capabilities": { "actions": ["launch", "resume_append"] }
                }),
            )
            .unwrap();
        service
            .mark_terminal("card-1", "awaiting_merge", None)
            .unwrap();
        service.merge_request("card-1").unwrap();

        let merge_reply = dispatch
            .handle(
                "driver/next",
                &serde_json::json!({
                    "threads": [{ "thread_id": "thread-1", "alive": true, "idle": true }],
                    "results": [],
                    "sessions_running": 0,
                    "capabilities": { "actions": ["launch", "resume_append"] }
                }),
            )
            .unwrap();
        assert_eq!(merge_reply["kind"], "resume_append");
        assert_eq!(
            crate::persist::read_board(&state_dir)
                .get(&CardId::new("card-1"))
                .unwrap()
                .state,
            CardState::Running
        );

        // 模拟 IPC 写回失败：resume_append 合并动作必须回滚到 MergeQueued。
        dispatch.on_reply_write_failed("driver/next", &merge_reply);

        assert_eq!(
            crate::persist::read_board(&state_dir)
                .get(&CardId::new("card-1"))
                .unwrap()
                .state,
            CardState::MergeQueued
        );
        assert!(service.merge_journal().read_attempt().unwrap().is_none());
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(on_reply_write_failed_rolls_back_driver_next_resume_append_merge)'
```
Expected: FAIL (`assertion left == right failed: left: Running, right: MergeQueued`).

- [ ] **Step 3: Update `QueryDispatch::on_reply_write_failed` in `cli.rs`**

修改 `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs:1757-1770`：

```rust
    fn on_reply_write_failed(&self, method: &str, reply: &serde_json::Value) {
        if method != "driver/next" {
            return;
        }
        // `driver/next` 成功应答的顶层就是动作对象本身（`{"kind":...,"action_id":...}`，
        // 见 `DriverAction::to_json`）；无动作时是 `{"action": null}`。
        let Some(kind) = reply.get("kind").and_then(serde_json::Value::as_str) else {
            return;
        };
        if !matches!(kind, "launch" | "resume_append") {
            return;
        }
        if let Some(action_id) = reply
            .get("action_id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.trim().is_empty())
        {
            self.service.rollback_undelivered_action(action_id);
        }
    }
```

- [ ] **Step 4: Run crate tests and formatting + CI gates**

Run (in `yi-agent-rs/`):
```bash
cargo fmt --all && just test-crate yi-agent-kanban-runner && just ci-fast
```
Expected: ALL PASS with zero warnings.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs
git commit -m "feat(kanban): route all driver/next IPC write failures to rollback_undelivered_action"
```

- [ ] **Step 6: Final verification before merge**

Run (in `yi-agent-rs/`):
```bash
just ci
```
Expected: Full CI gate green.
