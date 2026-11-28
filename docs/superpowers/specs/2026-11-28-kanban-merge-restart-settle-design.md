# 看板 daemon 重启后自动结算已受理合并（方案 A）

日期：2026-11-28
分支：`fix/kanban-merge-restart-settle`

## 1. 背景与问题

合并流程在 `2026-11-03-kanban-merge-original-session-design.md` 中引入了项目级在飞安全记录 `<state-dir>/merge.attempt.json`（阶段：`Pending` / `Accepted` / `Uncertain`），由 daemon 在 `driver_step` 中观察到「匹配结果已受理 + 下一拍卡片离开 `Running` + 匹配 thread `alive && idle`」后自动释放合并门（`merge.attempt.json`、`merge.lock.holder`、`merge_gate`）。

当前实现存在两处缺陷：

1. **daemon 重启误阻断已受理合并**：`merge_attempt::block_on_startup` 在启动时把所有非 `Uncertain` 的记录（包含 `Accepted`）一律改写为 `Uncertain`，并在新进程里保持 `merge_accepted_on_tick = None`、不重新接管 `merge.lock`。结果是：只要合并进行中 daemon 重启（哪怕宿主与合并会话一直活着、模型随后顺利合并并标 `done`、会话也已进入 `idle`），合并门会被永久锁死，排队的合并卡全部停滞，只能停插件后手工执行 `superpowers-kanban merge-finish --recover`。
2. **独立合并卡（`LaunchForMerge`）未落账 `Accepted`**：`consume_results` 处理 `PendingKind::LaunchForMerge` 成功回报时只写了 `board.set_thread_id`，没有将 `merge.attempt.json` 从 `Pending` 升级为 `Accepted` 并回填 `thread_id`，也没有设置 `merge_accepted_on_tick`；失败回报时调用 `merge_finish` 又因 `merge.attempt.json` 存在而只返回 `Waiting`，导致独立合并卡的合并门同样无法正常自动释放或失败回收。

## 2. 目标与非目标

### 目标

- daemon 重启时，若 `merge.attempt.json` 处于 `Accepted`（动作在重启前已由宿主确认受理），且当前没有其他活进程占用 `merge.lock`，新 daemon 保持其 `Accepted` 状态并重新接管 `merge.lock`（刷新 `merge.lock.holder` 为当前 PID），允许后续 tick 按既有的安全判据自动放门并推进下一张排队合并卡。
- 收紧自动放门的「卡片已收尾」判据，只认模型/用户明确给出的收尾状态（`Done` / `Failed` / `Cancelled` / `NeedsYou` / `AwaitingMerge`），排除 `Running` 与所有排队态（`PreQueued` / `Queued` / `MergeQueued`）。
- 补齐 `LaunchForMerge` 成功/失败回报对 `merge.attempt.json`、`merge_accepted_on_tick` 与合并门的结算。

### 非目标

- 不修改宿主与插件之间的 IPC / driver 协议，不新增 CLI 动词，不改动 `merge.attempt.json` v1 schema。
- 不放松 `Pending`、`Uncertain`、损坏文件、孤儿 holder（无 `merge.attempt.json`）或会话死亡（`alive == false`）的保守阻塞策略。
- 不让模型调用普通 `merge-finish` 绕过 `idle` 观测提前放门。

## 3. 设计方案

### 3.1 启动恢复：`Accepted` 接管 vs 其余阻塞

将 `BoardService::recover_merge_attempt_on_startup` 的恢复逻辑细分为以下分支（顺序：在取得 `plugin.lock` 之后、提供 `driver/next` 服务之前执行）：

| 启动时磁盘状态 | 动作 | 返回值 |
|---|---|---|
| `merge.attempt.json` 不存在，且无 `merge.lock.holder` | 无操作 | `Ok(None)` |
| `merge.attempt.json` 不存在，但存在 `merge.lock.holder`（旧版残留） | 不清 holder，继续阻塞 | `Ok(Some(reason))` |
| `merge.attempt.json` 或 `merge.lock.holder` 损坏 / 不可读 | 返回 `Err` 阻塞，不覆盖、不删除 | `Err(msg)` |
| `merge.attempt.json` 为 `Pending` | 改写为 `Uncertain` 并原子落盘 | `Ok(Some(reason))` |
| `merge.attempt.json` 为 `Uncertain` | 保持 `Uncertain` | `Ok(Some(reason))` |
| `merge.attempt.json` 为 `Accepted` | 验证 `thread_id` 非空后，尝试非阻塞 `merge_lock::acquire_with_holder(&state_dir, &record.card_id)`：<br>- `Granted(lock)` 或 `Reclaimed(lock)`：保持 `Accepted` 不改写；将 `lock` 存入 `inner.merge_gate`，将 `inner.merge_accepted_on_tick = Some(0)`；`merge.lock.holder` 已被刷新为当前 daemon PID。<br>- `Busy { .. }` 或锁 I/O 失败：说明另有活进程持锁或无法接管，将记录降级改写为 `Uncertain` 并返回阻塞原因。 | 接管成功：`Ok(Some(info))`（日志记录已接管，不视作阻塞错误）；降级：`Ok(Some(reason))` |

说明：
- `inner.driver_tick_seq` 在新进程内从 `0` 开始，第一次 `driver_step` 推进到 `1`。将 `merge_accepted_on_tick` 设为 `Some(0)` 满足 `tick_seq > 0`（受理发生在上一进程，任何新进程收到的宿主观测都严格晚于受理时刻），同时继续复用同一个 `can_release_merge` 纯函数，无需为重启路径增加额外分支。
- `merge.attempt.json` 仍停留在盘上期间，`promote_merge_queue` 看到 `Some(_)` 直接返回 `None`，不会在原合并尚未确认完成前派发第二张合并卡；`reconcile_leases_locked` 也会继续保护该卡租约。

### 3.2 正常结算与安全收紧

`service.rs::release_gate_when_the_merge_is_over` 沿用既有五条件 `can_release_merge`，并收紧 `finished` 判据：

```rust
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
```

释放必须同时满足：
1. `record.phase == MergePhase::Accepted`
2. 本进程无在飞合并动作（`!pending`，覆盖 `ResumeForMerge` 与 `LaunchForMerge`）
3. `accepted_on_tick.is_some_and(|accepted| tick_seq > accepted)`
4. 卡片存在、绑定未变（`card.thread_id == record.thread_id && card.workdir == Some(&record.expected_workdir)`）且 `is_merge_settled_state(card.state)`
5. 宿主本拍上报的观测中，该 `thread_id` 满足 `fact.alive && fact.idle`

释放顺序不变：
1. CAS 删除 `merge.attempt.json`（`clear_if_matches(card_id, action_id)`）；失败则不放门。
2. 清 `inner.merge_gate = None`、`inner.merge_accepted_on_tick = None`、释放该卡 lease。
3. CAS 清 `merge.lock.holder`（`clear_holder_if_matches(card_id, std::process::id())`；因启动接管已刷新 holder PID 为当前进程，能准确命中且不会误删他人 holder）。
4. 清卡片 `detail`（若卡片仍非终态则不破坏终态语义）。

异常降级不变：
- 若 `record.phase == Accepted && !pending && finished && fact.is_some_and(|f| !f.alive)`（例如 app-server 也重启了，原会话已死），则把记录改写为 `Uncertain`，要求人工核对后走 `merge-finish --recover`。
- 若 `fact == None`（尚未观测到该会话），保持 `Accepted` 等待下一拍，不误放门。

### 3.3 独立合并卡（`LaunchForMerge`）回报补齐

`dispatch_standalone` 在派发独立合并卡时已写入 `MergePhase::Pending` 的 `merge.attempt.json`（`thread_id: None`）。在 `consume_results` 中补齐其回报结算：

- **`(PendingKind::LaunchForMerge, true)`**：
  - 读当前 `merge.attempt.json` 并校验 `action_id` 与 `card_id` 匹配（不匹配则忽略）。
  - 若回报带有非空 `thread_id`：
    1. 写 `board.set_thread_id(&pending.card_id, thread_id)`；
    2. 将 `merge.attempt.json` 更新为 `phase: Accepted, thread_id: Some(thread_id)`；
    3. 设 `inner.merge_accepted_on_tick = Some(tick_seq)`。
  - 若回报 `ok == true` 但缺少 `thread_id`：标记 `Uncertain`，避免记录永久停在 `Pending`。
- **`(PendingKind::LaunchForMerge, false)`**：
  - 校验当前 `merge.attempt.json` 匹配本次 `(card_id, action_id)` 后，调用 `release_dispatch_resources(&card_id, &action_id)` 释放 attempt、holder、`merge_gate` 与租约（与 `ResumeForMerge` 确定未投递失败一致），不再仅调用会被 `Waiting` 拦住的 `merge_finish`。

同时，`release_gate_when_the_merge_is_over` 中 `pending` 的判定从只检查 `PendingKind::ResumeForMerge` 扩展为 `matches!(p.kind, PendingKind::ResumeForMerge | PendingKind::LaunchForMerge)`。

## 4. 变更文件清单

- `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`：
  - 将 `block_on_startup` 调整为返回结构化结果（区分 `Clear` / `Adopted(MergeAttemptRecord)` / `Blocked(String)`），保持 `Accepted` 不改写，`Pending` 仍改写 `Uncertain`，其余阻塞语义不变。
- `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`：
  - `recover_merge_attempt_on_startup` 在 `Adopted(record)` 分支尝试非阻塞接管 `merge.lock`、写入 `inner.merge_gate` 与 `inner.merge_accepted_on_tick = Some(0)`；接管失败时回退标记 `Uncertain`。
  - `release_gate_when_the_merge_is_over` 收紧 `is_merge_settled_state`，并将 `pending` 覆盖 `LaunchForMerge`。
  - `consume_results` 补齐 `LaunchForMerge` 的 `Accepted` 升格与失败资源释放。
  - 补充和更新对应单元测试。

## 5. 验收与测试矩阵

1. **重启接管 + 自动放门**：重启前 `Accepted`，重启后 `recover_merge_attempt_on_startup` 保留 `Accepted`、接管 `merge.lock` 并刷新 holder PID；
   - 卡仍 `Running` 或会话 `idle=false` → 不释放，不派发第二张合并卡。
   - 卡已 `Done` 且宿主上报 `alive=true && idle=true` → 自动清理 `merge.attempt.json`、`merge.lock.holder` 与 `merge_gate`，并在同一/下一拍推进排队中的下一张合并卡。
2. **重启接管 + 会话已死**：重启后 `Accepted`，卡已 `Done` 但宿主上报 `alive=false` → 转为 `Uncertain` 阻塞，不放门。
3. **重启接管 + 锁被他进程占用**：重启后 `Accepted`，但 `merge.lock` 已被其他活进程持有 → 降级为 `Uncertain` 阻塞。
4. **重启接管 + 卡仍在排队态**：重启后 `Accepted`，卡为 `MergeQueued` → 不视为已收尾，不放门、不重派。
5. **重启保守路径不变**：`Pending` 仍转 `Uncertain`；孤儿 holder（无 attempt）仍阻塞；损坏 `merge.attempt.json` 仍报错阻塞。
6. **独立合并卡 `LaunchForMerge`**：成功回报升级为 `Accepted` 并随 `done + alive + idle` 自动释放；失败回报释放 attempt、holder 与 `merge_gate`。
7. **门禁**：worktree 内 `cargo fmt --all`、`just test-crate yi-agent-kanban-runner` 与完整 `just ci` 全绿；合并到 `main` 后再跑一次 `just ci`。
