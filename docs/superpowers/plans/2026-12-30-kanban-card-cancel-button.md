# Kanban 卡片详情页「取消任务」按钮 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在看板卡片详情抽屉中为所有非终态卡片新增带统一内联二次确认的「取消任务」按钮，后端原子置为 `cancelled` 并由宿主尽力中止关联活跃会话（不删除 worktree/分支，保持合并安全门自结算）。

**Architecture:** `yi-agent-kanban-runner` 新增写命令 `cancel_card`，在 `persist::with_board` 文件锁内原子将任意非终态卡片迁移至 `CardState::Cancelled`、清理挂起队列并返回原 `thread_id`；`yi-agent-app-server` 新增 `kanban/cancelCard` RPC，转发成功后若返回非空 `thread_id` 则尽力取消子 agent 并中断该线程活跃 turn；桌面端 `KanbanCardDrawer` 与 `ProjectKanban` 接入该 RPC 并渲染统一内联确认面板与动态风险提示。

**Tech Stack:** Rust (`yi-agent-kanban-runner`, `yi-agent-app-server`, `tokio`, `serde_json`), React 19, TypeScript, Tailwind CSS, Vitest, Testing Library.

## Global Constraints

- 所有 Rust 改动须遵循现有 crate 边界：状态机与落盘规则归 `yi-agent-kanban-runner`，宿主 RPC 与会话中断归 `yi-agent-app-server`，前端不做业务状态机猜测。
- 不新增任何第三方依赖，不修改 `Cargo.toml` 依赖项或 `rust-version`。
- 桌面端颜色全部使用现有语义工具类（如 `border-trace-danger/40`、`text-trace-danger`、`bg-trace-danger/10`、`bg-raised`、`text-fg-muted`），禁止硬编码色值。
- 严格区分既有 `mergeCancel`（「取消排队」，退回 `awaiting_merge`）与新增 `cancelCard`（「取消任务」，置为终态 `cancelled`），不得破坏任何现有测试。
- 不删除 worktree 或 git 分支；`cancel_card` 绝不硬清 `merge_journal` / `merge.lock`，交由既有 `is_merge_settled_state(Cancelled)` 机制安全结算。
- 每次提交遵循 conventional commits（首行 <= 72 字符），不写 `Co-Authored-By`。

---

### Task 1: `yi-agent-kanban-runner` — 实现 `BoardService::cancel_card` 与 `dispatch` 分派

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs` (inline `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `persist::with_board`, `Board::transition`, `Board::set_detail`, `Card::clear_merge_queued`, `BoardService::lock` (`pending_stale_resumes`)
- Produces:
  - `pub enum CancelCardOutcome { Cancelled { thread_id: Option<String> }, Denied(String) }`（导出于 `crate::service`）
  - `BoardService::cancel_card(&self, card_id: &str) -> Result<CancelCardOutcome, String>`
  - `dispatch_in` 方法 `"cancel_card"`（已加入 `is_write`）：入参 `{ "card_id": "<id>" }`，出参 `{ "status": "cancelled", "thread_id": "<id>" | null }` 或 `{ "status": "denied", "reason": "<msg>" }`

- [ ] **Step 1: 在 `service/tests.rs` 编写失败单测（覆盖非终态取消、清理挂起队列、终态/未知卡拒绝、merging 卡安全门联动）**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs` 文件末尾追加测试：

```rust
#[test]
fn cancel_card_cancels_all_non_terminal_states_and_clears_pending_state() {
    use crate::service::CancelCardOutcome;
    use yi_agent_kanban_core::card::CardState;

    let temp = TempDir::new().unwrap();
    let service = BoardService::new(temp.path().join("state"), temp.path().to_path_buf(), None);

    // 1) PreQueued / Queued / Running / NeedsYou / AwaitingMerge / MergeQueued 均可取消
    let states = [
        ("c-pre", CardState::PreQueued, None),
        ("c-q", CardState::Queued, None),
        ("c-run", CardState::Running, Some("thread-run")),
        ("c-ny", CardState::NeedsYou, Some("thread-ny")),
        ("c-am", CardState::AwaitingMerge, Some("thread-am")),
        ("c-mq", CardState::MergeQueued, Some("thread-mq")),
    ];

    persist::with_board(&service.state_dir, |board| {
        let now = chrono::Local::now();
        for (id, state, thread_id) in &states {
            let cid = CardId::new(*id);
            if *state == CardState::PreQueued {
                board.enqueue_prequeued(cid.clone(), format!("title-{id}"), None, now);
            } else {
                board.enqueue(
                    cid.clone(),
                    PathBuf::from(format!("docs/{id}-spec.md")),
                    PathBuf::from(format!("docs/{id}-plan.md")),
                    now,
                );
                if *state != CardState::Queued {
                    board.transition(&cid, *state).unwrap();
                }
            }
            if let Some(tid) = thread_id {
                board.get_mut(&cid).unwrap().thread_id = Some((*tid).to_string());
            }
            board.get_mut(&cid).unwrap().detail = Some("some detail".to_string());
            if *state == CardState::MergeQueued {
                board.get_mut(&cid).unwrap().merge_queued_at = Some(now);
                board.get_mut(&cid).unwrap().auto_merge_opt_out = true;
            }
        }
        Ok(())
    })
    .unwrap();

    // 预先往 pending_stale_resumes 放一张 Running 卡，验证取消会清理它
    {
        let mut inner = service.lock();
        inner.pending_stale_resumes.push_back(CardId::new("c-run"));
    }

    for (id, _state, expected_tid) in &states {
        let outcome = service.cancel_card(id).unwrap();
        assert_eq!(
            outcome,
            CancelCardOutcome::Cancelled {
                thread_id: expected_tid.map(str::to_string),
            },
            "card {id} should cancel and return original thread_id"
        );
    }

    let board = persist::read_board(&service.state_dir);
    for (id, _, _) in &states {
        let card = board.get(&CardId::new(*id)).unwrap();
        assert_eq!(card.state, CardState::Cancelled);
        assert!(card.terminal_at.is_some());
        assert!(card.detail.is_none());
        assert!(card.merge_queued_at.is_none());
        assert!(!card.auto_merge_opt_out);
    }
    assert!(
        !service
            .lock()
            .pending_stale_resumes
            .contains(&CardId::new("c-run"))
    );
}

#[test]
fn cancel_card_denies_unknown_and_terminal_cards() {
    use crate::service::CancelCardOutcome;
    use yi_agent_kanban_core::card::CardState;

    let temp = TempDir::new().unwrap();
    let service = BoardService::new(temp.path().join("state"), temp.path().to_path_buf(), None);

    persist::with_board(&service.state_dir, |board| {
        let now = chrono::Local::now();
        for (id, state) in [
            ("c-done", CardState::Done),
            ("c-fail", CardState::Failed),
            ("c-cancel", CardState::Cancelled),
        ] {
            let cid = CardId::new(id);
            board.enqueue(
                cid.clone(),
                PathBuf::from(format!("docs/{id}-spec.md")),
                PathBuf::from(format!("docs/{id}-plan.md")),
                now,
            );
            board.transition(&cid, state).unwrap();
        }
        Ok(())
    })
    .unwrap();

    assert!(matches!(
        service.cancel_card("no-such-card").unwrap(),
        CancelCardOutcome::Denied(reason) if reason.contains("unknown card")
    ));
    for id in ["c-done", "c-fail", "c-cancel"] {
        assert!(matches!(
            service.cancel_card(id).unwrap(),
            CancelCardOutcome::Denied(reason) if reason.contains("cannot be cancelled")
        ));
    }
}
```

- [ ] **Step 2: 在 `dispatch.rs` 测试模块追加 `cancel_card` 分派单测**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs` 的 `#[cfg(test)] mod tests` 末尾追加：

```rust
#[test]
fn dispatch_cancel_card_is_write_and_returns_cancelled_or_denied() {
    assert!(is_write("cancel_card"));

    let temp = TempDir::new().unwrap();
    let state = temp.path().join("state");
    // 缺少 card_id 返回错误
    assert!(dispatch_with_global(&state, None, "cancel_card", &json!({})).is_err());
    assert!(
        dispatch_with_global(&state, None, "cancel_card", &json!({ "card_id": "   " })).is_err()
    );

    // 未知卡返回 denied
    let denied =
        dispatch_with_global(&state, None, "cancel_card", &json!({ "card_id": "missing" }))
            .unwrap();
    assert_eq!(denied["status"], "denied");
    assert!(denied["reason"].as_str().unwrap().contains("unknown card"));

    // 正常排队卡取消返回 cancelled + thread_id
    crate::persist::with_board(&state, |board| {
        let now = chrono::Local::now();
        let cid = yi_agent_kanban_core::card::CardId::new("card-cancel-1");
        board.enqueue(
            cid.clone(),
            PathBuf::from("docs/a.md"),
            PathBuf::from("docs/b.md"),
            now,
        );
        board.get_mut(&cid).unwrap().thread_id = Some("thr-123".to_string());
        Ok(())
    })
    .unwrap();

    let cancelled = dispatch_with_global(
        &state,
        None,
        "cancel_card",
        &json!({ "card_id": "card-cancel-1" }),
    )
    .unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["thread_id"], "thr-123");
}
```

- [ ] **Step 3: 运行测试确认编译失败（RED）**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(cancel_card)'`
Expected: 编译失败，提示 `CancelCardOutcome` / `cancel_card` 未定义。

- [ ] **Step 4: 在 `service/mod.rs` 实现 `CancelCardOutcome` 与 `BoardService::cancel_card`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs` 中（靠近 `ResumeStaleRequest` / `set_state` 附近）添加：

```rust
/// 用户从界面/控制面主动取消一张卡片的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelCardOutcome {
    /// 已原子落盘为 `CardState::Cancelled`，附带原卡片绑定的执行会话 id（若有）。
    Cancelled { thread_id: Option<String> },
    /// 业务规则拒绝（未知卡或已是终态），不是 I/O 故障。
    Denied(String),
}
```

并在 `impl BoardService` 中紧挨 `set_state` 后添加：

```rust
    /// 用户主动取消一张卡片：任意非终态原子迁移到 `CardState::Cancelled`。
    ///
    /// - 未知卡或已处于终态时返回 `Ok(CancelCardOutcome::Denied(_))`，不写盘。
    /// - 清理 `detail`、`merge_queued_at`、`auto_merge_opt_out` 与进程内
    ///   `pending_stale_resumes`，但不删除 worktree/分支，也不强拆合并安全门
    ///   （由既有的 `is_merge_settled_state(Cancelled)` + 会话空闲/git 检查结算）。
    pub fn cancel_card(&self, card_id: &str) -> Result<CancelCardOutcome, String> {
        let id = CardId::new(card_id);
        let outcome = persist::with_board(&self.state_dir, |board| {
            let Some(card) = board.get(&id) else {
                return Ok(CancelCardOutcome::Denied(format!("unknown card: {card_id}")));
            };
            if card.state.is_terminal() {
                return Ok(CancelCardOutcome::Denied(format!(
                    "card {card_id} is already {:?} and cannot be cancelled",
                    card.state
                )));
            }
            let thread_id = card
                .thread_id
                .as_deref()
                .map(str::trim)
                .filter(|tid| !tid.is_empty())
                .map(str::to_string);
            board
                .transition(&id, CardState::Cancelled)
                .map_err(|error| error.to_string())?;
            board
                .set_detail(&id, None)
                .map_err(|error| error.to_string())?;
            if let Some(card) = board.get_mut(&id) {
                card.clear_merge_queued();
                card.auto_merge_opt_out = false;
            }
            Ok(CancelCardOutcome::Cancelled { thread_id })
        })?;
        if matches!(outcome, CancelCardOutcome::Cancelled { .. }) {
            let mut inner = self.lock();
            inner.pending_stale_resumes.retain(|queued| queued != &id);
        }
        Ok(outcome)
    }
```

- [ ] **Step 5: 在 `dispatch.rs` 注册 `"cancel_card"`**

1. 在 `is_write(method)` 的匹配列表中增加 `| "cancel_card"`（紧挨 `| "resume_stale"`）。
2. 在 `dispatch_in` 中紧挨 `"resume_stale" => { ... }` 后增加：

```rust
        "cancel_card" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "cancel_card needs a non-empty `card_id`".to_string())?;
            match service.cancel_card(card_id)? {
                crate::service::CancelCardOutcome::Cancelled { thread_id } => Ok(json!({
                    "status": "cancelled",
                    "thread_id": thread_id,
                })),
                crate::service::CancelCardOutcome::Denied(reason) => Ok(json!({
                    "status": "denied",
                    "reason": reason,
                })),
            }
        }
```

- [ ] **Step 6: 运行测试确认通过（GREEN）**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(cancel_card)' && just test-crate yi-agent-kanban-runner`
Expected: 全部 PASS。

- [ ] **Step 7: 提交 Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs
git commit -m "feat(kanban-runner): add cancel_card service method and IPC dispatch"
```

---

### Task 2: `yi-agent-app-server` — 新增 `kanban/cancelCard` RPC 与尽力中止活跃会话

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs` (inline `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes:
  - `ops::query_project_command(project, switch_on, "cancel_card", &json!({ "card_id": card_id }), BOARD_TIMEOUT)`
  - `crate::rpc::helpers::cancel_thread_children(state.runtimes, state.threads, thread_id, true)`
  - `ThreadSession::active_turn_id`, `ThreadSession::interrupt_tx`, `ThreadSession::request_cancel_active_turn()`
- Produces:
  - RPC method `"kanban/cancelCard"`（`Scope::Control`）：入参 `{ project: string, cardId: string }`，出参 `{ status: "cancelled", sessionInterrupted: boolean }` 或 `{ status: "denied", reason: string }`

- [ ] **Step 1: 在 `rpc/kanban/mod.rs` 编写失败单测（覆盖 `best_effort_interrupt_thread` 与 `kanban/cancelCard` 鉴权/转发/中断）**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs` 的 `#[cfg(test)] mod tests` 中添加测试（复用该文件已有的 RPC 测试夹具模式，如 fake socket / `RpcState` 测试辅助）：

```rust
#[tokio::test]
async fn best_effort_interrupt_thread_sends_active_turn_id_and_handles_missing_thread() {
    let mut threads: HashMap<String, crate::server::ThreadSession> = HashMap::new();
    let runtimes = crate::server::SharedRuntimes::default();

    // 1) 未加载的线程：返回 false，不报错
    assert!(
        !best_effort_interrupt_thread(&runtimes, &threads, "missing-thread").await
    );

    // 2) 已加载且有活跃 turn 的线程：向 interrupt_tx 发送 turn_id 并返回 true
    let (interrupt_tx, mut interrupt_rx) = tokio::sync::mpsc::channel::<String>(4);
    let session = test_session_with_interrupt("thr-active", Some("turn-42"), interrupt_tx);
    threads.insert("thr-active".to_string(), session);

    assert!(best_effort_interrupt_thread(&runtimes, &threads, "thr-active").await);
    assert_eq!(interrupt_rx.try_recv().ok().as_deref(), Some("turn-42"));

    // 3) 已加载但空闲（active_turn_id == None）：返回 false
    let (idle_tx, mut idle_rx) = tokio::sync::mpsc::channel::<String>(4);
    let idle_session = test_session_with_interrupt("thr-idle", None, idle_tx);
    threads.insert("thr-idle".to_string(), idle_session);

    assert!(!best_effort_interrupt_thread(&runtimes, &threads, "thr-idle").await);
    assert!(idle_rx.try_recv().is_err());
}
```

（若 `rpc/kanban/mod.rs` 测试模块中尚无构造 `ThreadSession` 的小辅助函数，请对照同 crate 的 `rpc/turn.rs` 或 `server/mod.rs` 现有测试辅助构造最小 `ThreadSession`，同时补充一条 `kanban/cancelCard` 拒绝非 `Control` scope 和未知项目的测试。）

- [ ] **Step 2: 运行测试确认失败（RED）**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(best_effort_interrupt_thread)'`
Expected: 编译失败，提示 `best_effort_interrupt_thread` 未定义。

- [ ] **Step 3: 在 `rpc/kanban/mod.rs` 实现 `best_effort_interrupt_thread` 与 `"kanban/cancelCard"` 分支**

1. 添加辅助函数 `best_effort_interrupt_thread`：

```rust
/// 卡片被取消后，尽力中止关联执行会话的子 agent 与活跃 turn。
///
/// 任何失败（会话未加载、已空闲、通道已关闭）都不应回滚已落盘的 `cancelled` 状态，
/// 仅记录日志并返回 `false`（表示没有需要/成功打断的活跃执行）。
async fn best_effort_interrupt_thread(
    runtimes: &crate::server::SharedRuntimes,
    threads: &std::collections::HashMap<String, crate::server::ThreadSession>,
    thread_id: &str,
) -> bool {
    let mut interrupted = false;
    match crate::rpc::helpers::cancel_thread_children(runtimes, threads, thread_id, true).await {
        Ok(crate::rpc::helpers::ThreadCancelOutcome::Cancelled(count)) if count > 0 => {
            interrupted = true;
        }
        Ok(_) => {}
        Err(cause) => {
            tracing::warn!(
                thread_id = %thread_id,
                error = %cause,
                "kanban/cancelCard: failed to cancel subagents; continuing"
            );
        }
    }
    if let Some(session) = threads.get(thread_id)
        && let Some(turn_id) = session.active_turn_id.clone()
    {
        match session.interrupt_tx.try_send(turn_id) {
            Ok(()) => {
                interrupted = true;
            }
            Err(error) => {
                tracing::warn!(
                    thread_id = %thread_id,
                    error = %error,
                    "kanban/cancelCard: interrupt_tx send failed; falling back to cancel token"
                );
                session.request_cancel_active_turn();
                interrupted = true;
            }
        }
    }
    interrupted
}
```

2. 在 `rpc/kanban/mod.rs` 的 `match req.method.as_str()` 中新增 `"kanban/cancelCard"` 分支（紧挨 `"kanban/mergeRequest" | "kanban/mergeCancel" | "kanban/resumeStale"` 之后）：

```rust
        "kanban/cancelCard" => {
            if !state
                .require_scope(&id, crate::protocol::Scope::Control)
                .await?
            {
                return Ok(Flow::Continue);
            }
            let (project, card_id) = match parse_card_command_params(&req.params) {
                Ok(parsed) => parsed,
                Err(error) => {
                    state
                        .err(id, crate::protocol::RpcError::invalid_params(error))
                        .await?;
                    return Ok(Flow::Continue);
                }
            };
            if !state
                .workspaces
                .list()
                .iter()
                .any(|known| known == &project)
            {
                state
                    .err(
                        id,
                        crate::protocol::RpcError::invalid_params(format!("未知项目：{project}")),
                    )
                    .await?;
                return Ok(Flow::Continue);
            }
            let forwarded = serde_json::json!({ "card_id": card_id });
            let switch_on = (state.kanban_gate)();
            let outcome = tokio::task::spawn_blocking(move || {
                ops::query_project_command(
                    Path::new(&project),
                    switch_on,
                    "cancel_card",
                    &forwarded,
                    BOARD_TIMEOUT,
                )
            })
            .await
            .unwrap_or_else(|error| Err(format!("看板操作任务失败：{error}")));

            match outcome {
                Ok(value) => {
                    if value.get("status").and_then(Value::as_str) == Some("cancelled") {
                        let thread_id = value
                            .get("thread_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|tid| !tid.is_empty());
                        let session_interrupted = match thread_id {
                            Some(tid) => {
                                best_effort_interrupt_thread(state.runtimes, state.threads, tid)
                                    .await
                            }
                            None => false,
                        };
                        state
                            .ok(
                                id,
                                serde_json::json!({
                                    "status": "cancelled",
                                    "sessionInterrupted": session_interrupted,
                                }),
                            )
                            .await?;
                    } else {
                        state.ok(id, value).await?;
                    }
                }
                Err(error) => {
                    state
                        .err(id, crate::protocol::RpcError::internal(error))
                        .await?;
                }
            }
        }
```

- [ ] **Step 4: 运行测试确认通过（GREEN）**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(kanban) | test(best_effort_interrupt_thread)'`
Expected: 全部 PASS。

- [ ] **Step 5: 提交 Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs
git commit -m "feat(app-server): add kanban/cancelCard RPC with best-effort session interrupt"
```

---

### Task 3: `desktop` — i18n 文案与 `KanbanCardDrawer` 取消按钮及统一内联二次确认面板

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/kanban.ts`
- Modify: `desktop/src/lib/i18n/messages/en/kanban.ts`
- Modify: `desktop/src/components/KanbanCardDrawer.tsx`
- Test: `desktop/src/components/KanbanCardDrawer.test.tsx`

**Interfaces:**
- Consumes: `KanbanCard` (`state`, `merging`, `dependents`), `useI18n`
- Produces:
  - `KanbanCardDrawerProps.pendingAction?: "request" | "cancel" | "resume" | "cancelCard"`
  - `KanbanCardDrawerProps.onCancelCard?: (cardId: string) => void`
  - 中英 i18n 键：`kanban.card.cancel`, `kanban.card.cancelling`, `kanban.card.cancelFailed`, `kanban.drawer.cancelConfirm.title`, `kanban.drawer.cancelConfirm.irreversible`, `kanban.drawer.cancelConfirm.warnMerging`, `kanban.drawer.cancelConfirm.warnRunning`, `kanban.drawer.cancelConfirm.warnDependents`, `kanban.drawer.cancelConfirm.confirm`, `kanban.drawer.cancelConfirm.keep`

- [ ] **Step 1: 在 `KanbanCardDrawer.test.tsx` 编写失败单测**

在 `desktop/src/components/KanbanCardDrawer.test.tsx` 中新增测试用例，覆盖：
1. 非终态（`pre_queued` / `queued` / `running` / `needs_you` / `awaiting_merge` / `merge_queued` / `merging`）均显示「取消任务」按钮；终态（`done` / `failed` / `cancelled`）不显示。
2. 点击「取消任务」展开内联确认面板，显示不可逆提示；点击「暂不取消」收起且不调用 `onCancelCard`；点击「确认取消」调用 `onCancelCard(card.id)`。
3. 动态风险提示：`running` 卡显示中止会话提示；`merging` 卡显示正在合并提示（且不重复显示普通 running 提示）；有 2 张未终态下游卡和 1 张 `done` 下游卡时仅提示「将阻塞 2 张依赖此任务的下游卡片。」。
4. 切换选中卡片（`card.id` 改变）或卡片变为终态时，确认面板自动收起。
5. `merge_queued` 卡片同时显示「取消排队」和「取消任务」，点击「取消排队」直接触发 `onMergeCancel`，不展开取消任务确认面板。

```tsx
describe("cancel card action", () => {
  it("shows cancel button for all non-terminal states and hides for terminal states", () => {
    const onCancelCard = vi.fn();
    for (const state of [
      "pre_queued",
      "queued",
      "running",
      "needs_you",
      "awaiting_merge",
      "merge_queued",
    ]) {
      const { unmount } = render(
        <KanbanCardDrawer
          card={makeCard({ id: `c-${state}`, state })}
          mergeBusy={false}
          onClose={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={vi.fn()}
          onCancelCard={onCancelCard}
        />,
      );
      expect(screen.getByRole("button", { name: "取消任务" })).toBeInTheDocument();
      unmount();
    }

    for (const state of ["done", "failed", "cancelled"]) {
      const { unmount } = render(
        <KanbanCardDrawer
          card={makeCard({ id: `c-${state}`, state })}
          mergeBusy={false}
          onClose={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={vi.fn()}
          onCancelCard={onCancelCard}
        />,
      );
      expect(screen.queryByRole("button", { name: "取消任务" })).not.toBeInTheDocument();
      unmount();
    }
  });

  it("requires inline confirmation before calling onCancelCard and resets on card switch", () => {
    const onCancelCard = vi.fn();
    const { rerender } = render(
      <KanbanCardDrawer
        card={makeCard({ id: "c-1", state: "queued" })}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={onCancelCard}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    expect(screen.getByText("取消后不可恢复，卡片将进入已取消状态。")).toBeInTheDocument();
    expect(onCancelCard).not.toHaveBeenCalled();

    // 暂不取消
    fireEvent.click(screen.getByRole("button", { name: "暂不取消" }));
    expect(screen.queryByText("取消后不可恢复，卡片将进入已取消状态。")).not.toBeInTheDocument();

    // 再次展开并切换卡片应自动收起
    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    rerender(
      <KanbanCardDrawer
        card={makeCard({ id: "c-2", state: "queued" })}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={onCancelCard}
      />,
    );
    expect(screen.queryByText("取消后不可恢复，卡片将进入已取消状态。")).not.toBeInTheDocument();

    // 展开并确认取消
    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    fireEvent.click(screen.getByRole("button", { name: "确认取消" }));
    expect(onCancelCard).toHaveBeenCalledWith("c-2");
  });

  it("renders dynamic warnings for running, merging, and active dependents", () => {
    const { rerender } = render(
      <KanbanCardDrawer
        card={makeCard({
          id: "c-run",
          state: "running",
          merging: false,
          dependents: [
            { id: "d1", title: "Dep 1", state: "queued" },
            { id: "d2", title: "Dep 2", state: "running" },
            { id: "d3", title: "Dep 3", state: "done" },
          ],
        })}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    expect(
      screen.getByText("将尝试中止当前执行中的会话（worktree 与分支会保留）。"),
    ).toBeInTheDocument();
    expect(screen.getByText("将阻塞 2 张依赖此任务的下游卡片。")).toBeInTheDocument();

    rerender(
      <KanbanCardDrawer
        card={makeCard({ id: "c-merge", state: "running", merging: true })}
        mergeBusy={true}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    expect(
      screen.getByText(
        "该任务正在合并，取消将尝试中止合并会话，并在主仓库安全后释放合并锁。",
      ),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("将尝试中止当前执行中的会话（worktree 与分支会保留）。"),
    ).not.toBeInTheDocument();
  });

  it("keeps merge queue cancel separate from task cancel on merge_queued cards", () => {
    const onMergeCancel = vi.fn();
    const onCancelCard = vi.fn();
    render(
      <KanbanCardDrawer
        card={makeCard({ id: "c-mq", state: "merge_queued" })}
        mergeBusy={true}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={onMergeCancel}
        onCancelCard={onCancelCard}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "取消排队" }));
    expect(onMergeCancel).toHaveBeenCalledWith("c-mq");
    expect(onCancelCard).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "取消任务" })).toBeInTheDocument();
  });
});
```

- [ ] **Step 2: 运行前端单测确认失败（RED）**

Run: `cd desktop && npx vitest run src/components/KanbanCardDrawer.test.tsx`
Expected: FAIL（`onCancelCard` prop 未定义 / 找不到「取消任务」按钮）。

- [ ] **Step 3: 更新中英文 i18n 文案**

在 `desktop/src/lib/i18n/messages/zh/kanban.ts` 增加：

```ts
  "kanban.card.cancel": "取消任务",
  "kanban.card.cancelling": "取消中…",
  "kanban.card.cancelFailed": "无法取消该任务",
  "kanban.drawer.cancelConfirm.title": "确认取消此任务？",
  "kanban.drawer.cancelConfirm.irreversible": "取消后不可恢复，卡片将进入已取消状态。",
  "kanban.drawer.cancelConfirm.warnMerging":
    "该任务正在合并，取消将尝试中止合并会话，并在主仓库安全后释放合并锁。",
  "kanban.drawer.cancelConfirm.warnRunning":
    "将尝试中止当前执行中的会话（worktree 与分支会保留）。",
  "kanban.drawer.cancelConfirm.warnDependents":
    "将阻塞 {count} 张依赖此任务的下游卡片。",
  "kanban.drawer.cancelConfirm.confirm": "确认取消",
  "kanban.drawer.cancelConfirm.keep": "暂不取消",
```

在 `desktop/src/lib/i18n/messages/en/kanban.ts` 对应位置增加：

```ts
  "kanban.card.cancel": "Cancel task",
  "kanban.card.cancelling": "Cancelling…",
  "kanban.card.cancelFailed": "Could not cancel this card",
  "kanban.drawer.cancelConfirm.title": "Cancel this task?",
  "kanban.drawer.cancelConfirm.irreversible":
    "This cannot be undone. The card will move to cancelled.",
  "kanban.drawer.cancelConfirm.warnMerging":
    "This task is currently merging. Cancelling will try to interrupt the merge session and release the merge lock once the main repo is safe.",
  "kanban.drawer.cancelConfirm.warnRunning":
    "This will try to interrupt the active session (worktree and branch are preserved).",
  "kanban.drawer.cancelConfirm.warnDependents":
    "This will block {count} downstream card(s) depending on this task.",
  "kanban.drawer.cancelConfirm.confirm": "Confirm cancel",
  "kanban.drawer.cancelConfirm.keep": "Keep task",
```

- [ ] **Step 4: 更新 `KanbanCardDrawer.tsx` 实现按钮与内联二次确认面板**

在 `desktop/src/components/KanbanCardDrawer.tsx` 中：
1. 扩展 `KanbanCardDrawerProps`：
   - `pendingAction?: "request" | "cancel" | "resume" | "cancelCard";`
   - `onCancelCard?: (cardId: string) => void;`
2. 新增状态与辅助函数：
   ```ts
   function isTerminalState(state: string): boolean {
     return state === "done" || state === "failed" || state === "cancelled";
   }
   ```
   组件内：
   ```ts
   const [confirmingCancel, setConfirmingCancel] = useState(false);

   // 切卡或抽屉关闭或卡片变为终态时自动收起二次确认面板
   useEffect(() => {
     setConfirmingCancel(false);
   }, [card?.id, card?.state]);
   ```
3. 计算派生变量：
   ```ts
   const canCancelCard = Boolean(onCancelCard && !isTerminalState(card.state));
   const pendingCancelCard = pendingAction === "cancelCard";
   const anyPendingAction = pendingAction !== undefined;
   const activeDependentCount = (card.dependents ?? []).filter(
     (dep) => !isTerminalState(dep.state),
   ).length;
   const dangerButton =
     "min-h-9 rounded-md border border-trace-danger/40 px-3 py-1.5 text-xs font-medium text-trace-danger hover:bg-trace-danger/10 disabled:cursor-default disabled:opacity-60";
   const dangerConfirmButton =
     "min-h-8 rounded-md border border-trace-danger/60 bg-trace-danger/15 px-2.5 py-1 text-xs font-medium text-trace-danger hover:bg-trace-danger/25 disabled:cursor-default disabled:opacity-60";
   ```
4. 主操作区显示条件加入 `|| canCancelCard`，并在按钮列表末尾渲染：
   ```tsx
   {canCancelCard && (
     <button
       type="button"
       disabled={anyPendingAction}
       onClick={() => setConfirmingCancel((prev) => !prev)}
       className={dangerButton}
     >
       {pendingCancelCard
         ? t("kanban.card.cancelling")
         : t("kanban.card.cancel")}
     </button>
   )}
   ```
5. 在主操作区 `<div className="flex flex-wrap items-center gap-2">...</div>` 下方渲染内联二次确认面板：
   ```tsx
   {confirmingCancel && canCancelCard && (
     <div
       role="region"
       aria-label={t("kanban.drawer.cancelConfirm.title")}
       className="mt-2 space-y-2 rounded-md border border-trace-danger/40 bg-trace-danger/5 p-3 text-xs"
     >
       <p className="font-medium text-fg">
         {t("kanban.drawer.cancelConfirm.title")}
       </p>
       <p className="text-fg-muted">
         {t("kanban.drawer.cancelConfirm.irreversible")}
       </p>
       {(card.merging || card.state === "running" || activeDependentCount > 0) && (
         <ul className="list-disc space-y-1 pl-4 text-[11px] text-trace-danger">
           {card.merging ? (
             <li>{t("kanban.drawer.cancelConfirm.warnMerging")}</li>
           ) : card.state === "running" ? (
             <li>{t("kanban.drawer.cancelConfirm.warnRunning")}</li>
           ) : null}
           {activeDependentCount > 0 && (
             <li>
               {t("kanban.drawer.cancelConfirm.warnDependents", {
                 count: activeDependentCount,
               })}
             </li>
           )}
         </ul>
       )}
       <div className="flex items-center justify-end gap-2 pt-1">
         <button
           type="button"
           disabled={pendingCancelCard}
           onClick={() => setConfirmingCancel(false)}
           className={secondaryButton}
         >
           {t("kanban.drawer.cancelConfirm.keep")}
         </button>
         <button
           type="button"
           disabled={anyPendingAction}
           onClick={() => onCancelCard?.(card.id)}
           className={dangerConfirmButton}
         >
           {pendingCancelCard
             ? t("kanban.card.cancelling")
             : t("kanban.drawer.cancelConfirm.confirm")}
         </button>
       </div>
     </div>
   )}
   ```

- [ ] **Step 5: 运行测试确认通过（GREEN）**

Run: `cd desktop && npx vitest run src/components/KanbanCardDrawer.test.tsx`
Expected: 全部 PASS。

- [ ] **Step 6: 提交 Task 3**

```bash
git add desktop/src/lib/i18n/messages/zh/kanban.ts \
        desktop/src/lib/i18n/messages/en/kanban.ts \
        desktop/src/components/KanbanCardDrawer.tsx \
        desktop/src/components/KanbanCardDrawer.test.tsx
git commit -m "feat(desktop): add cancel task button and inline confirmation in kanban drawer"
```

---

### Task 4: `desktop` — `ProjectKanban` 接入 `kanban/cancelCard` RPC 与全量验证

**Files:**
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Test: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Consumes:
  - App-server RPC `"kanban/cancelCard"` (`{ project, cardId }` → `{ status: "cancelled" | "denied", reason?, sessionInterrupted? }`)
  - `KanbanCardDrawerProps.onCancelCard`
- Produces:
  - `PendingAction = "request" | "cancel" | "resume" | "cancelCard"`
  - `ProjectKanban` 端到端取消卡片动作与刷新/错误展示

- [ ] **Step 1: 在 `ProjectKanban.test.tsx` 编写失败单测**

在 `desktop/src/components/ProjectKanban.test.tsx` 新增测试用例，覆盖：
1. 打开非终态卡片详情抽屉 → 点击「取消任务」→ 点击「确认取消」→ 发出 `kanban/cancelCard` RPC（带 `{ project, cardId }`）并触发 `refresh()`。
2. 当 `kanban/cancelCard` 返回 `{ status: "denied", reason: "card is already done" }` 时，在系统 banner 展示拒绝原因并触发 `refresh()`。

```tsx
it("cancels a card via kanban/cancelCard after drawer confirmation and refreshes", async () => {
  const call = vi.fn().mockResolvedValue({ status: "cancelled", sessionInterrupted: true });
  const refresh = vi.fn();
  // 按 ProjectKanban.test.tsx 现有 render helper 渲染含 queued/running 卡的看板
  renderProjectKanban({
    cards: [makeRawCard({ id: "c-cancel-1", title: "Cancel me", state: "running" })],
    call,
    refresh,
  });

  fireEvent.click(screen.getByText("Cancel me"));
  fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
  fireEvent.click(screen.getByRole("button", { name: "确认取消" }));

  await waitFor(() => {
    expect(call).toHaveBeenCalledWith("kanban/cancelCard", {
      project: "/repo",
      cardId: "c-cancel-1",
    });
  });
  expect(refresh).toHaveBeenCalled();
});

it("shows denied reason banner when kanban/cancelCard is denied", async () => {
  const call = vi.fn().mockResolvedValue({
    status: "denied",
    reason: "card c-cancel-2 is already Done and cannot be cancelled",
  });
  const refresh = vi.fn();
  renderProjectKanban({
    cards: [makeRawCard({ id: "c-cancel-2", title: "Already done", state: "queued" })],
    call,
    refresh,
  });

  fireEvent.click(screen.getByText("Already done"));
  fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
  fireEvent.click(screen.getByRole("button", { name: "确认取消" }));

  await waitFor(() => {
    expect(
      screen.getByText("card c-cancel-2 is already Done and cannot be cancelled"),
    ).toBeInTheDocument();
  });
  expect(refresh).toHaveBeenCalled();
});
```

- [ ] **Step 2: 运行测试确认失败（RED）**

Run: `cd desktop && npx vitest run src/components/ProjectKanban.test.tsx`
Expected: FAIL（未向 `KanbanCardDrawer` 传入 `onCancelCard`，按钮未渲染）。

- [ ] **Step 3: 更新 `ProjectKanban.tsx` 接入 `kanban/cancelCard`**

在 `desktop/src/components/ProjectKanban.tsx` 中：
1. 将 `PendingAction` 改为：
   ```ts
   type PendingAction = "request" | "cancel" | "resume" | "cancelCard";
   ```
2. 将 `runAction` 的 `method` 参数类型扩展为：
   ```ts
   method:
     | "kanban/mergeRequest"
     | "kanban/mergeCancel"
     | "kanban/resumeStale"
     | "kanban/cancelCard",
   ```
3. 新增 `handleCancelCard`：
   ```ts
   const handleCancelCard = useCallback(
     (cardId: string) => {
       void runAction(
         cardId,
         "cancelCard",
         "kanban/cancelCard",
         t("kanban.card.cancelFailed"),
       );
     },
     [runAction, t],
   );
   ```
4. 在渲染 `<KanbanCardDrawer ... />` 时传入 `onCancelCard={handleCancelCard}`。

- [ ] **Step 4: 运行桌面端与 Rust 门禁验证（GREEN）**

Run:
```bash
cd desktop && npm test && npm run typecheck
cd ../yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: 桌面端测试、TypeScript 类型检查、Rust `just ci-fast` 全部通过。

- [ ] **Step 5: 提交 Task 4**

```bash
git add desktop/src/components/ProjectKanban.tsx \
        desktop/src/components/ProjectKanban.test.tsx
git commit -m "feat(desktop): wire kanban/cancelCard RPC in ProjectKanban"
```
