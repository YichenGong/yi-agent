# 看板合并派发与失联恢复弹性（Merge & Resume Dispatch Resilience）设计文档

- 日期：2026-12-31
- 状态：已确认（方案 A）
- 相关先例：[2026-12-17-kanban-launch-resilience-design.md](2026-12-17-kanban-launch-resilience-design.md)
- 涉及 crate：`yi-agent-kanban-runner`（`yi-agent-kanban-ipc` 复用既有 `Dispatch::on_reply_write_failed` 钩子，无需改协议）

---

## 1. 背景与问题根因

### 1.1 线上事故现象

2026-12-31 在高系统负载下，卡片 `2026-12-31-remote-ssh-workspace-and-dir-picker-design-2026-12-31-remote-ssh-workspace-and-dir-picker` 进入合并阶段后：

- 看板将其标为 `Running [merging]`；
- 对应的开发会话未收到任何合并回合追加；
- `merge.attempt.json` 永久停留在 `phase: "pending"`（`action_id: "act-38657-1798705626345-1"`）；
- 项目合并门（`merge.lock` / `merge.lock.holder` / `inner.merge_gate`）与并发租约永久占用，后续排队的合并卡全部无法推进，直到人工把卡片退回 `awaiting_merge` 并重启 `yi-agent kanban run` daemon 才恢复。

### 1.2 精确根因链

本次故障与 2026-12-17 的 Launch 弹性事故同源，当时在 `2026-12-17-kanban-launch-resilience-design.md` 中明确将合并路径排除在非目标之外，导致两个对称缺口留在代码中：

1. **触发条件（IPC 3s 读超时断连）**
   - 宿主 `app-server` 轮询 `driver/next` 的超时是 `DEFAULT_TIMEOUT = 3s`（`yi-agent-kanban-ipc/src/query_client.rs:39`）。
   - 插件处理合并派发时会在 `driver/next` 同步执行 `merge::default_branch` / `merge::prepare` 及 `board.json` + `merge.attempt.json` 落盘。高负载下耗时超过 3 秒后，宿主超时断开 Unix socket 连接；插件写回 `driver/next` 应答时触发 `Broken pipe (os error 32)`（事故期间日志共记录 42 次）。
2. **代码缺口 1（确定未送达：IPC 写回失败无回滚）**
   - `yi-agent-kanban-ipc/src/server.rs` 在 `write_all`/`flush` 失败后会回调 `Dispatch::on_reply_write_failed(method, reply)`。
   - 但 `yi-agent-kanban-runner/src/cli.rs` 中的 `QueryDispatch::on_reply_write_failed` 只处理 `reply.kind == "launch"`，且其调用的 `BoardService::rollback_undelivered_launch`（`service/leases.rs`）显式过滤 `pending.kind == PendingKind::Launch`。
   - 结果：`PendingKind::Merge`（无论是实现卡的 `ResumeAppend` 还是独立合并卡的 `Standalone` `Launch`）以及 `PendingKind::ResumeForStale` 在 IPC 写回失败后**完全不回滚**，导致 `board.json`、`merge.attempt.json`、`merge.lock.holder`、`inner.merge_gate`、`inner.leases` 和 `inner.pending_actions` 全部滞留。
3. **代码缺口 2（不确定是否送达：待回报超时无兜底）**
   - `BoardService::reap_expired_launches`（`service/leases.rs`）同样只扫描 `PendingKind::Launch`。
   - 若 `driver/next` 应答已写出到内核缓冲区、但宿主随后崩溃或丢弃回报，`PendingKind::Merge` 会永久停留在 `phase: "pending"`，既不会自动恢复，也不会降级为 `Uncertain` 以暴露既有的在线人工恢复（`merge_recover`）入口；`PendingKind::ResumeForStale` 也会永久占着 `pending_actions` 和全局并发租约。

---

## 2. 目标与非目标

### 目标

1. **层 1 — IPC 写回失败即时回滚（确定未送达）**：
   - 将 `on_reply_write_failed` 扩展到 `driver/next` 返回的所有动作类型（`Launch`、`Merge(Resume | Standalone)`、`ResumeForStale`），按 `action_id` 统一路由到 `BoardService::rollback_undelivered_action`。
   - `PendingKind::Merge` 写回失败时，在确认卡片与 `Pending` 安全记录仍归属本次派发的前提下，原子退回 `MergeQueued` 并**保留原 `merge_queued_at` 与 `merge_priority` 顺位**，清理 `merge.attempt.json` / `merge.lock.holder` / `merge_gate` / `lease` / `pending_actions`，下一拍无感重派。
   - `PendingKind::ResumeForStale` 写回失败时，清理 `pending_actions` 与临时租约，下一拍按常规失联恢复流程重试。
2. **层 2 — 待回报超时兜底（不确定是否送达）**：
   - 将 `reap_expired_launches` 泛化为 `reap_expired_pending_actions`，统一对 `Launch`、`Merge`、`ResumeForStale` 施加 `>= 3 ticks` 且 `>= ack_timeout`（默认 30s）的双重门槛。
   - `PendingKind::Merge` 超时时**绝不自动退回重派**，而是将 `Pending` 记录降级为 `Uncertain` 并同步写入可读 `detail` 到卡片，保留安全门与租约保护，交由既有的 `merge_recover` 入口显式核实处置。
   - `PendingKind::ResumeForStale` 超时时摘除 `pending_actions`、将卡片转入 `NeedsYou` 并写入原因，由随后的 `reconcile_leases` 释放租约。

### 非目标

- **不改变** `DEFAULT_TIMEOUT = 3s` 与 IPC 线协议格式（`plugin.query` / `plugin.result` / `DriverAction` JSON 形状不变）。
- **不将** `merge::default_branch` / `merge::prepare` 移出 `driver/next` 热路径（不新增异步合并准备状态机）。
- **不修改** `merge.attempt.json` v1 物理 schema、`merge_recover` 命令语义与桌面端 UI 协议。
- **不放宽** 合并安全门底线：任何「不确定宿主是否已收到并执行合并」的场景，绝不自动释放 `merge.lock` 或重派下一张合并卡。

---

## 3. 安全不变量与锁顺序契约

本设计必须严格遵守 `MergeJournal` 与 `BoardService` 既有不变量：

1. **锁顺序**：全链路严格遵循 `plugin.lock -> lease -> merge.lock -> board.lock`。
2. **`Inner` 锁纪律**：持有 `self.lock()`（`Inner` 内存互斥锁）期间**严禁**执行磁盘 I/O、`FileLock` 获取、子进程调用或 drop `MergeLock` / `Lease`。所有文件锁句柄必须在 `Inner` 锁外 drop。
3. **写回失败的确定性**：在 Unix domain socket 上，客户端 `query_client::query` 按行读至 `\n` 才解析，超时即关闭连接；服务端 `serve_connection` 单次 `write_all` 写完整帧失败（如 `Broken pipe` / `Connection reset`）后触发 `on_reply_write_failed`，确定宿主未收到该动作。即便如此，回滚仍执行完整身份与阶段校验（`card_id`、`action_id`、`phase == Pending`、卡片仍为 `Running` 且会话绑定未变），任何一项不符即放弃回滚。
4. **不确定必保守**：凡已成功写回 socket 但超期未获宿主回报的 `PendingKind::Merge`，一律视为「宿主可能已启动合并回合」，**禁止**退回 `MergeQueued` 或释放 `merge.lock`，只能降级为 `Uncertain`。
5. **不覆盖外部状态**：若卡片已离开派发时的 `Running` 或绑定已变化，或盘上 `merge.attempt.json` 已换归属 / 已离开 `Pending` 阶段，则不得覆写卡片状态，也不得删除他人的安全记录或拆掉他人的合并门。

---

## 4. 架构设计

### 4.1 层 1：IPC 写回失败即时回滚（确定未送达）

#### 4.1.1 IPC 钩子路由（`yi-agent-kanban-runner/src/cli.rs`）

修改 `QueryDispatch::on_reply_write_failed(&self, method: &str, reply: &serde_json::Value)`：

- 仅当 `method == "driver/next"` 时触发。
- 校验顶层 `kind` 为受支持的动作类型（`"launch"` 或 `"resume_append"`），且顶层存在非空字符串 `action_id`（无动作应答 `{"action": null}` 或嵌套的错误形状仍被忽略）。
- 统一调用 `self.service.rollback_undelivered_action(action_id)`。

#### 4.1.2 统一回滚入口（`yi-agent-kanban-runner/src/service/leases.rs`）

将 `BoardService::rollback_undelivered_launch` 替换为 `BoardService::rollback_undelivered_action(&self, action_id: &str)`（保留 crate 内清晰语义，更新调用方与测试）：

1. **短 `Inner` 锁分流**：
   - 检查 `inner.pending_actions.get(action_id)`；不存在则直接返回。
   - **对于 `PendingKind::Launch`**：在同一次短锁内 `remove(action_id)` 并 `inner.leases.remove(&card_id)`，锁外 `drop(lease)`，随后走既有 `Launch` 回滚逻辑（`Running` + 未绑定 `thread_id` → 退回 `Queued` 并清空 `detail`）。
   - **对于 `PendingKind::ResumeForStale`**：在同一次短锁内 `remove(action_id)` 并 `inner.leases.remove(&card_id)`，锁外 `drop(lease)`。不修改 `board.json`（卡片原本即处于 `Running`，下一拍若观测仍为 `stale` 会由 `promote_stale_resume_queue` 自然重派），打印结构化诊断日志。
   - **对于 `PendingKind::Merge(merge)`**：先**克隆** `PendingMergeAction` 并在短锁内 `remove(action_id)`（暂不取 `merge_gate` 与 `lease`，留给 `rollback_undelivered_merge` 在原子检验通过后经 `release_dispatch_resources` 按锁顺序统一释放），放锁后调用 `self.rollback_undelivered_merge(&merge)`。

#### 4.1.3 合并动作原子回滚（`yi-agent-kanban-runner/src/service/merge_queue.rs`）

新增 `pub(super) fn rollback_undelivered_merge(&self, merge: &PendingMergeAction)`：

1. 在 `journal.with_board(|board, tx| ...)`（单次 `board.lock`）内完成全部校验与磁盘变更：
   - 读盘上 `merge.attempt.json`（经 `journal.read_attempt()`）：
     - 若为 `Err`：向上返回 `Err`，什么都不碰（保守保门）。
     - 若为 `Ok(None)`，或 `!merge_attempt_belongs_to(&record, merge)`，或 `record.phase != MergePhase::Pending`：返回 `Ok(false)`（不碰卡片、不删记录、不释门）。
   - 读卡片 `board.get(&card_id)`：
     - 必须存在且 `live.state == CardState::Running`；
     - 绑定校验：
       - `MergeMode::Resume(ledger)`：`live.thread_id.as_deref() == Some(ledger.thread_id.as_str())` 且 `live.workdir.as_ref() == Some(&ledger.expected_workdir)`；
       - `MergeMode::Standalone`：`live.thread_id == merge.thread_id`（独立合并卡派发前尚未绑新会话；若已绑了新会话则绝不回退）。
     - 任意校验不通过：返回 `Ok(false)`（不碰卡片、不删记录、不释门）。
   - 校验全部通过后，在同一把 `board.lock` 内：
     - `board.transition(&id, CardState::MergeQueued)`；
     - `live.restore_merge_queued(merge.merge_queued_at, merge.merge_priority)`（原样保留入队时刻与置顶优先级）；
     - `let _ = board.set_detail(&id, None);`；
     - `journal.clear_if_matches_in_board(tx, &merge.card_id, &merge.action_id)?`（CAS 删除 `Pending` 记录）。
     - 返回 `Ok(true)`（`with_board` 原子落盘 `board.json` 并释放 `board.lock`）。
2. `with_board` 返回 `Ok(true)` 后，在 `board.lock` 之外调用 `self.release_dispatch_resources(&merge.card_id, &merge.action_id)`：
   - 此时盘上 attempt 已不存在，`MergeJournal::release_dispatch_resources` 会走 `None => (true, false)` 分支，在短 `Inner` 锁内清空 `merge_accepted_on_tick`、取出 `merge_gate` 与 `lease`，清 `(card_id, 本进程 pid)` 的 `merge.lock.holder`，并在锁外 drop `gate` 与 `lease`。
   - 打印日志：`yi-agent kanban: rolled back undelivered merge {action_id} for {card_id} to merge_queued`。
3. `with_board` 返回 `Ok(false)` 或 `Err(e)` 时：**不调用** `release_dispatch_resources`，保留安全门并记录错误日志（若为 `Err`）。

### 4.2 层 2：待回报超时兜底（不确定是否送达）

#### 4.2.1 统一回收入口（`yi-agent-kanban-runner/src/service/leases.rs` 与 `service/driver_step.rs`）

将 `reap_expired_launches` 重命名为 `reap_expired_pending_actions(&self, tick_seq: u64, now: std::time::Instant)`（仍在 `driver_step_with_loaded` 中位于 `consume_results` 之后、`reconcile_leases` 之前）：

1. 在短 `Inner` 锁内扫描 `inner.pending_actions` 中**所有**满足双重门槛的条目：
   - `elapsed_ticks >= LAUNCH_ACK_MIN_TICKS`（3 ticks）
   - `elapsed_time >= self.launch_ack_timeout`（默认 30s）
   - 不再按 `PendingKind::Launch` 过滤；把到期条目从 `inner.pending_actions` 摘除并收集 `(action_id, pending, elapsed_ticks, elapsed_secs)`。
2. 放锁后按 `pending.kind` 分流处置：
   - **`PendingKind::Launch`**：保持既有行为（若卡仍为 `Running` 且未绑定 `thread_id`，转 `NeedsYou` 并写入原因；随后的 `reconcile_leases` 释放租约）。
   - **`PendingKind::Merge(merge)`**：调用 `self.expire_unacknowledged_merge(&merge, ticks, secs)`：
     - 构造明确判词：
       ```text
       merge action {action_id} received no acknowledgement from host after {ticks} ticks ({secs}s); cannot confirm whether the merge turn started — inspect repository state and run merge_recover
       ```
     - 在单次 `journal.with_board(|board, tx| ...)` 内：
       - 调用 `journal.mark_pending_uncertain_in_board(tx, &merge.card_id, &merge.action_id, &reason)?`（见 §4.3，仅当盘上记录归属 `(card_id, action_id)` 且 `phase == Pending` 时才转 `Uncertain`）。
       - 若返回 `true`（确实从 `Pending` 降级为 `Uncertain`），在同一把 `board.lock` 内将对应卡片的 `detail` 更新为 `Some(reason.clone())`（**不修改**卡片 `state`，且若卡片已被删除则忽略）。
     - **不释放** `merge_gate`、`merge.lock.holder` 与并发租约：`reconcile_leases` 会因 `MergePhase::Uncertain` 继续保护该卡租约，直到用户经 `merge_recover` 显式恢复。
   - **`PendingKind::ResumeForStale`**：
     - 构造明确判词：
       ```text
       stale-resume action {action_id} received no acknowledgement from host after {ticks} ticks ({secs}s); cannot confirm whether the session resumed — inspect and continue manually
       ```
     - 在 `persist::with_board` 内校验卡片仍存在且 `card.state == CardState::Running`（若附带 `resume` ledger，额外校验 `card.thread_id == Some(ledger.thread_id)`）；满足时转 `CardState::NeedsYou` 并写 `detail`。
     - 随后的 `reconcile_leases` 会因 `pending_actions` 已摘除且观测仍为 `stale` 而自动释放该卡租约。

### 4.3 `MergeJournal` 契约扩展（`yi-agent-kanban-runner/src/merge_journal.rs`）

在 `MergeJournal` 中新增只针对 `Pending` 阶段的降级方法：

```rust
pub fn mark_pending_uncertain_in_board(
    &self,
    tx: &BoardTx<'_>,
    card_id: &str,
    action_id: &str,
    reason: &str,
) -> Result<bool, String>
```

语义：
- 校验 `self.require_tx(tx)?`；
- 读盘上 `merge.attempt.json`：不存在、或 `(card_id, action_id)` 不匹配、或 `current.phase != MergePhase::Pending` 时返回 `Ok(false)` 且**不写盘**；
- 仅当 `current.phase == MergePhase::Pending` 时，将其写为 `MergePhase::Uncertain` + `reason: Some(reason.to_string())`，返回 `Ok(true)`。

这样可防止任何极端情况下把已经 `Accepted` 或已经带有更精确失败原因的 `Uncertain` 记录覆写掉。

---

## 5. 边界条件与故障矩阵

| 场景 | 层 1 / 层 2 行为 | 安全门与状态结局 |
|---|---|---|
| 实现卡合并 `ResumeAppend` 写回 socket `Broken pipe` | 层 1：`rollback_undelivered_merge` | 卡回 `MergeQueued`（保留原 `merge_queued_at` 与 `merge_priority`），清 `attempt` / `holder` / `gate` / `lease`，下一拍自动重派 |
| 独立合并卡 `Standalone` `Launch` 写回 socket `Broken pipe` | 层 1：`rollback_undelivered_merge` | 卡回 `MergeQueued`（保留原顺位），清 `attempt` / `holder` / `gate` / `lease`，下一拍自动重派 |
| `ResumeForStale` 写回 socket `Broken pipe` | 层 1：`rollback_undelivered_action` | 摘除 `pending_actions`、释放租约，卡保持 `Running`，下一拍自动重试 |
| 写回失败回调到达前，卡片已被人工改离 `Running` 或绑定已变更 | 层 1 校验返回 `Ok(false)` | 不覆写卡片、不删 `attempt`、不释门 |
| 写回失败回调到达前，`attempt` 已非 `Pending` 或已换 `action_id` | 层 1 校验返回 `Ok(false)` | 不碰卡片、不删他人记录、不拆他人的门 |
| `PendingKind::Merge` 成功写回 socket，但宿主崩溃/丢弃回报 >= 3 ticks 且 >= 30s | 层 2：`expire_unacknowledged_merge` | `attempt` 从 `Pending` 降级为 `Uncertain`，写明 `reason` 与卡片 `detail`，保留 `merge.lock` 与租约保护，用户可经 `merge_recover` 恢复 |
| `PendingKind::Merge` 在超时临界拍刚好带回合法成功回报 | `consume_results` 先于 `reap_expired_pending_actions` | 正常升 `Accepted` 并移出 `pending_actions`，绝不误杀 |
| `PendingKind::Merge` 已因超时降级 `Uncertain` 后，迟到成功回报到达 | `promote_to_accepted_in_board` 拒绝非 `Pending` 升档 | 迟到回报被忽略，安全门保持 `Uncertain` |
| `PendingKind::ResumeForStale` 超期未回报 >= 3 ticks 且 >= 30s | 层 2：`reap_expired_pending_actions` | 摘除 `pending_actions`，卡转 `NeedsYou` + 原因，随后 `reconcile_leases` 释放租约 |
| `merge.attempt.json` 磁盘损坏 | `read_attempt()` 返回 `Err` | 层 1/层 2 均不删记录、不释门、打印错误日志 |

---

## 6. 测试与验证策略

所有新行为均在 `yi-agent-kanban-runner` 的单元测试中覆盖（不依赖真实 LLM）：

1. **`merge_journal.rs` 单元测试**：
   - `mark_pending_uncertain_in_board`：验证 `Pending` → `Uncertain` 成功；验证 `Accepted` / 已是 `Uncertain` / 不同 `action_id` / 无记录均返回 `Ok(false)` 且不改盘。
2. **`service/tests.rs` 单元测试**：
   - 层 1 — `Resume` 合并写回失败：验证卡片退回 `MergeQueued`、原 `merge_queued_at` 与 `merge_priority` 完整保留、`merge.attempt.json` 与 `merge.lock.holder` 清空、`merge_gate` 与租约释放、下一拍成功重新派发合并。
   - 层 1 — `Standalone` 独立合并卡写回失败：验证卡片退回 `MergeQueued`（保留原顺位）、资源释放、下一拍成功重新派发。
   - 层 1 — 合并写回失败防御：验证 `attempt` 已升 `Accepted`、或卡片已离 `Running`、或 `Standalone` 已绑新 `thread_id` 时，回滚被拒绝且不拆安全门。
   - 层 1 — `ResumeForStale` 写回失败：验证 `pending_actions` 与租约释放、卡片仍为 `Running`。
   - 层 2 — `PendingKind::Merge` 超时未回报（>= 3 ticks 且 >= timeout）：验证 `merge.attempt.json` 降级为 `Uncertain`、写入原因、卡片 `detail` 更新、安全门与租约保留；验证临界拍刚到回报时先被 `consume_results` 消费而不误杀。
   - 层 2 — `PendingKind::ResumeForStale` 超时未回报：验证卡片转 `NeedsYou` + 原因、`pending_actions` 清空、租约由 `reconcile_leases` 释放。
   - 更新既有旧测试 `rollback_undelivered_launch_ignores_merge_actions_and_already_bound_cards`，拆分为验证「已绑定普通 Launch 不回滚」与新的合并回滚守卫用例。
3. **`cli.rs` 单元测试**：
   - 更新 `on_reply_write_failed` 测试：验证顶层 `kind == "launch"` 与 `kind == "resume_append"` 均会路由到 `rollback_undelivered_action`，而错误 `method`、`{"action": null}`、嵌套 `{"action": ...}` 仍被忽略。
4. **门禁验证**：
   - 在 `yi-agent-rs/` 下跑 `cargo fmt --all`、`just test-crate yi-agent-kanban-runner`、`just ci-fast` 与 `just ci`。
