# Kanban Launch 弹性：异步预建 Worktree、IPC 写回失败回滚与待回报超时兜底

## 1. 背景与问题陈述

线上出现看板卡片进入 `Running` 状态但 `thread_id: null`（没有任何真实宿主会话绑定）且永久挂死的故障。结合 `.yi-agent/logs/superpowers-kanban.log` 现场与代码核查，完整故障链如下：

1. **宿主查询超时为 3 秒**：宿主 `yi-agent-supervisors/src/query_client.rs` 的 `DEFAULT_TIMEOUT` 为 `3s`，在驱动主循环中同步向插件 Unix socket 发送 `driver/next` 请求。
2. **插件先落盘 `Running` 再同步 `git worktree add`**：`BoardService::next_launch` 先在阶段 1 拿租约并调用 `board.claim_next_launch()` 落盘 `Running`，再在阶段 2 同步 fork 执行 `worktree::ensure_worktree`（`git worktree add`）。仓库较大或磁盘较忙时建树超过 3 秒，宿主读超时主动断开连接，从未收到 `DriverAction::Launch`，也从未创建任何会话。
3. **IPC 写回失败只记日志不回滚**：插件建树完成后把 `DriverAction::Launch` 写回 socket，在 `yi-agent-kanban-ipc/src/server.rs` 的 `serve_connection` 触发 `Broken pipe (os error 32)`。错误只打印日志，既不回滚 `board.json` 中的 `Running` 状态，也不摘除 `pending_actions` 或释放 `leases`。
4. **待回报条目永不过期，卡与租约槽永久挂死**：`reconcile_leases` 将 `card.state == Running && thread_id.is_none() && awaiting_thread.contains(card.id)` 判定为 `live` 并持续保留并发租约；`pending_actions` 没有超时回收机制，卡片和并发名额会一直挂死，直到 daemon 重启才由 `migrate_legacy_running` 翻为 `NeedsYou`。

### 多卡同时投入的放大效应

同一时间投入多张卡时，`inbox::consume` 会顺序落盘入队、没有入队竞态；但在启动阶段会触发两个连锁风险：

- 每张新卡都需要新建 worktree，若同步建树，任一张超 3 秒就会按上述路径占死一个并发槽，连续几张即可把全局并发槽耗尽；
- 若改为无限制并发建树，多条 `git worktree add` 同时修改主仓 `.git/worktrees` 与 `.git/index.lock` 会触发 git 锁冲突导致卡片误标 `Failed`。

因此异步建树必须**串行化**（每次只为队首 1 张卡在后台准备 worktree）。

---

## 2. 设计目标与边界

### 目标

1. **消除热路径阻塞**：把耗时的 `git worktree add` 移出 `driver/next` 同步响应路径，使 `driver/next` 保持毫秒级返回，避免触发宿主 3 秒超时。
2. **区分“确定未送达”与“不确定是否送达”**（不盲目重试导致重复起会话）：
   - **确定未送达**（如 IPC `write_all`/`flush` 返回 `Broken pipe`、或后台预建尚未完成）：安全保持或退回 `Queued`，释放租约，下一拍自动重派。
   - **不确定是否送达**（动作已成功写出 socket，但连续多拍且超过合理等待窗口未收到宿主 `DriverResult` 回报，如宿主崩溃重启）：转为 `NeedsYou`、写入明确 `detail` 并释放并发租约，交由人工核查，绝不自动重派以免重复起会话。
3. **保护多卡并发投入**：后台预建严格单通道串行（每次只预建队首 1 棵 worktree），避免 git 锁竞争。
4. **保持现有同步单测兼容**：`yi-agent-kanban-runner` 现有 138 处 `next_launch`/`driver_step` 测试假设同步返回，通过显式开关区分默认同步与生产异步，避免破坏存量测试。

### 非目标

- 不修改宿主 `DEFAULT_TIMEOUT`（3 秒是宿主响应性的合理护栏，问题根因在插件热路径做重 I/O）。
- 不修改合并动作（`LaunchForMerge` / `ResumeForMerge`）的崩溃恢复契约：合并路径已有 `merge.attempt.json` 安全门与 `Uncertain` 机制，本次回滚与超时兜底严格限定于普通实现卡的 `PendingKind::Launch`。
- 不改变 `driver/next` 的跨进程线协议字段（宿主与插件均可独立升级，无协议破坏）。

---

## 3. 总体方案（三层防护）

### 第一层：后台串行预建 Worktree（治本）

在 `BoardService` 上增加运行期开关 `async_worktree: bool`（默认 `false`，生产入口 `cli::run_daemon` 通过 `.with_async_worktree(true)` 打开）以及 `Inner.worktree_prep: Option<WorktreePrep>`：

```rust
struct WorktreePrep {
    card_id: CardId,
}
```

当 `self.async_worktree == true` 时，`next_launch` 在进入认领前（通过预算、闸门、租约检查且确认队列里有待启动卡片之后，或更早地在不占租约前）执行预建检查：

1. **查看队首待启动卡（只读，不改状态、不占租约）**：
   - 在 `board.lock` 内只读找出 `board.next_startable()`（`claim_next_launch` 内部直接复用的只读选卡方法；若是 `CardKind::Merge` 独立合并卡则走原路径，不归本预建管）。
   - 计算目标 worktree 路径：`worktree::worktree_path(&self.project_root, &card_id)`。
2. **已就绪则直走原认领路径**：
   - 若 `target_path.join(".git").exists()` 为 `true`，说明 worktree 已存在（预建完成或复跑卡），直接继续执行原两阶段认领（`ensure_worktree` 对已存在目录是毫秒级幂等返回）。
3. **未就绪则触发或等待后台单通道预建**：
   - 短锁检查 `inner.worktree_prep`：
     - 若已有后台任务在跑（无论是当前卡还是上一张刚被取消/换序的卡），**直接返回 `Ok(None)`**，绝不并发起第二个 `git worktree add`。
     - 若空闲，置 `inner.worktree_prep = Some(WorktreePrep { card_id })`，释放锁后 `std::thread::spawn` 执行 `ensure_worktree(&project_root, &card_id, &branch)`，本次 `next_launch` 立即返回 `Ok(None)`。
   - **关键不变量**：预建期间卡片保持 `Queued`、不落 `Running`、不占任何 `Lease`、不写入 `pending_actions`。
4. **后台线程收尾**：
   - 无论成功或失败，后台线程结束前必须先清理 `inner.worktree_prep = None`（用 RAII guard 防止 panic 导致槽位永久卡死）。
   - 若 `ensure_worktree` 成功：不修改卡片状态；下一拍 `driver/next` 看到 `target_path.join(".git").exists()` 即毫秒级认领并派发 `Launch`。
   - 若 `ensure_worktree` 失败：在 `board.lock` 内检查该卡当前状态，**仅当卡片仍为 `Queued`** 时将其转为 `Failed` 并写入 `detail = format!("worktree for {} failed: {error}", card_id)`（若期间用户已取消或手动改状态，不覆盖用户操作）。

> **为什么需要 `Arc<BoardService>` 或共享句柄给后台线程？**
> `BoardService::next_launch` 接收的是 `&self`，后台线程只需 `state_dir: PathBuf`、`project_root: PathBuf`、`card_id: CardId` 与共享的 `Arc<Mutex<Inner>>`（将 `BoardService.inner` 从 `Mutex<Inner>` 改为 `Arc<Mutex<Inner>>`），无需改变 `BoardService` 对外 API 签名。

### 第二层：IPC 写回失败即时回滚（确定未送达）

即使 worktree 已就绪，仍可能因磁盘瞬时抖动或宿主刚好断开导致 `serve_connection` 写回响应失败（`Broken pipe` / `Connection reset`）。此时插件可以**100% 确定**宿主没有收到该条应答。

1. **扩展 `yi-agent-kanban-ipc::server::Dispatch`**：
   - 新增带默认空实现的方法（不破坏任何现有实现方）：
     ```rust
     pub trait Dispatch: Send + Sync {
         fn dispatch(&self, method: &str, params: &Value) -> Result<Value, String>;

         /// 应答帧写回对端 socket 或 flush 失败时触发。
         /// 仅当本次 `dispatch` 返回 `Ok(reply)` 且写回/flush 返回 I/O 错误时调用。
         fn on_reply_write_failed(&self, _method: &str, _reply: &Value) {}
     }
     ```
   - 将 `respond_line` 的核心逻辑抽为内部辅助 `evaluate_line` 返回：
     ```rust
     struct EvaluatedReply {
         frame: Vec<u8>,
         ok_outcome: Option<(String, Value)>,
     }
     ```
     `respond_line` 保持原签名不变（`evaluate_line(dispatch, line).frame`）。
   - `serve_connection` 在 `stream.write_all(&evaluated.frame)` 或 `stream.flush()` 返回 `Err(err)` 时，若 `evaluated.ok_outcome` 为 `Some((method, reply))`，调用 `dispatch.on_reply_write_failed(&method, &reply)`，然后照旧返回 `Err(err)` 供日志记录。
2. **`QueryDispatch` 接入回滚**：
   - 在 `yi-agent-kanban-runner/src/cli.rs` 的 `impl Dispatch for QueryDispatch` 中实现 `on_reply_write_failed`：
     - 仅当 `method == "driver/next"`，且 `reply.pointer("/action/kind").and_then(Value::as_str) == Some("launch")`，且能取到 `action_id = reply.pointer("/action/action_id").and_then(Value::as_str)` 时，调用 `self.service.rollback_undelivered_launch(action_id)`。
3. **`BoardService::rollback_undelivered_launch(&self, action_id: &str)`**：
   - 短锁 `inner`：检查 `pending_actions.get(action_id)`；仅当存在且 `kind == PendingKind::Launch` 时将其 `remove` 出来，并顺手 `remove` 对应的 `leases` 条目（锁外 drop）。
   - 若不是 `PendingKind::Launch`（如 `LaunchForMerge` / `ResumeForMerge` 或已被消费），直接返回不做任何修改。
   - 在 `board.lock` 内检查该卡：仅当 `card.state == CardState::Running && card.thread_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()` 时，执行 `board.transition(&card_id, CardState::Queued)` 并清空 `detail`，打印一行诊断日志 `yi-agent kanban: rolled back undelivered launch {action_id} for {card_id} to queued`。
   - 确认 `Board::transition` 允许 `Running -> Queued`（若 core 状态机已允许则直接复用；若未允许需同步检查并支持）。

### 第三层：`Launch` 待回报超时兜底（不确定是否送达）

当应答已成功写入内核 socket 缓冲区，但宿主进程随后崩溃、重启或丢失该动作的回报时，插件**无法确认**宿主是否已创建会话。此时绝不能自动退回 `Queued`（可能造成同一张卡起两个会话），必须转为 `NeedsYou` 并释放租约槽。

1. **记录派发时刻与拍号**：
   - `PendingAction` 增加字段：
     ```rust
     struct PendingAction {
         card_id: CardId,
         kind: PendingKind,
         resume: Option<ResumeLedger>,
         dispatched_at_tick: u64,
         dispatched_at: std::time::Instant,
     }
     ```
   - `BoardService` 增加配置字段 `launch_ack_timeout: std::time::Duration`（默认 `Duration::from_secs(30)`，提供 `with_launch_ack_timeout(Duration)` 供测试注入短超时）。
   - 最少经过拍数常量：`const LAUNCH_ACK_MIN_TICKS: u64 = 3;`。
2. **每拍回收超时待回报 `Launch`**：
   - 在 `driver_step_with_loaded` 中，**位于 `consume_results(results)` 之后、`reconcile_leases(limit)` 之前**，调用 `self.reap_expired_launches(tick_seq, std::time::Instant::now())`。
   - 判定条件（双条件同时满足，避免单次瞬时抖动或快速测试拍误杀）：
     - `pending.kind == PendingKind::Launch`
     - `tick_seq.saturating_sub(pending.dispatched_at_tick) >= LAUNCH_ACK_MIN_TICKS`
     - `now.saturating_duration_since(pending.dispatched_at) >= self.launch_ack_timeout`
   - 处置动作：
     - 短锁从 `inner.pending_actions` 中摘除所有满足条件的条目。
     - 锁外逐条在 `board.lock` 内检查卡片：仅当 `card.state == CardState::Running && card.thread_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()` 时，将卡片迁移为 `CardState::NeedsYou`，写入 `detail`：
       `"launch action {action_id} received no acknowledgement from host after {ticks} ticks ({secs}s); cannot confirm whether a session was started — inspect and re-queue manually"`。
     - 随后的 `reconcile_leases(limit)` 因为该卡已不在 `awaiting_thread` 且无 `thread_id`，自动释放其并发租约槽。
   - **时序安全**：因位于 `consume_results` 之后，如果宿主恰好在这一拍带回了该 `action_id` 的回报，会先被正常消费、从 `pending_actions` 摘除，不会被误判超时。

---

## 4. 关键状态机与不变量检查

1. **`Running -> Queued` 合法性**：需核对 `yi-agent-kanban-core::card::CardState::can_transition_to` 是否允许 `Running -> Queued`（目前 `yi-agent kanban state <id> queued` 已成功将 `Running` 退回 `Queued`，说明状态机已支持）。
2. **复用 `Board::next_startable(&self) -> Option<CardId>`**：直接复用 `yi-agent-kanban-core::board::Board` 现有只读方法，与 `claim_next_launch` 天然同源，无需改动 `yi-agent-kanban-core`。
3. **锁纪律**：严格遵守 `service.rs` 的 `Inner` 锁铁律——持 `self.lock()` 期间**绝不**执行任何磁盘 I/O（`persist::with_board`）、`FileLock` 释放或 `git` 子进程；`Lease` 必须在 `drop(inner)` 之后释放；后台线程 panic 时通过 RAII `WorktreePrepGuard` 保证 `inner.worktree_prep` 清零。
4. **单卡重复进入**：
   - `rollback_undelivered_launch` 摘除 `pending_actions` 与 `leases` 后，若恰好有延迟回报到达（理论上写失败时不可能），因 `pending_actions` 已无条目会被 `consume_results` 幂等忽略。
   - `reap_expired_launches` 摘除 `pending_actions` 后，卡片进入 `NeedsYou`；即使宿主在超时后补发延迟回报，也被幂等忽略，不会悄悄覆盖人工待检状态。

---

## 5. 验证策略

1. **单元测试（`yi-agent-kanban-ipc`）**：
   - 模拟对端发送请求后立即关闭读端导致服务端 `write_all` 失败，验证 `Dispatch::on_reply_write_failed` 被调用且收到正确的 `method` 与 `reply` JSON。
   - 正常写回成功时，`on_reply_write_failed` 不被调用。
   - `dispatch` 返回 `Err`（错误帧）写回失败时，`on_reply_write_failed` 不被调用。
2. **单元测试（`yi-agent-kanban-runner`）**：
   - **层 1（异步预建）**：启用 `with_async_worktree(true)`，首次 `driver_step` 返回 `Ok(None)`、卡片仍为 `Queued`、不占租约；等待后台建树完成后下一拍 `driver_step` 返回 `Some(DriverAction::Launch)`。
   - **层 1（多卡串行）**：队列有 2 张未建树卡时连续调用多次 `driver_step`，仅对队首卡触发 1 次预建，不并发建第二棵；队首建树失败时仅在仍 `Queued` 时标 `Failed` 并落盘 `detail`，且后续可继续为下一张卡预建。
   - **层 2（IPC 回滚）**：`driver_step` 产出 `Launch` 后调用 `rollback_undelivered_launch(action_id)`，验证卡片退回 `Queued`、`pending_actions` 已空、租约已释放、下一拍可重新认领同一张卡；同时验证对 `LaunchForMerge` / `ResumeForMerge` 不生效。
   - **层 3（超时兜底）**：注入短超时（如 `Duration::from_millis(20)`），`driver_step` 产出 `Launch` 后，推进 2 拍（不足 3 拍）或时间未到不触发；推进满 3 拍且超过超时后，卡片转为 `NeedsYou`、写入预期 `detail`、`pending_actions` 清空、并发租约释放；若在第 3 拍同时带回成功 `DriverResult`，则正常绑定 `thread_id` 不误杀。
4. **全量门禁**：`just ci` 全绿（含 `fmt-check`、`lint`、`test` 等全部 24 项）。
