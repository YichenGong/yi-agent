# Auto-Resume 重启误报会话已完成（小蓝点 / 灵动岛）修复 Spec

**日期**: 2027-01-02
**关联 Spec**:
- [2026-12-28-auto-resume-on-restart-design.md](2026-12-28-auto-resume-on-restart-design.md)
- [2026-12-31-auto-resume-teardown-ledger-fix-design.md](2026-12-31-auto-resume-teardown-ledger-fix-design.md)
**范围**:
- `yi-agent-app-server`（`server/turn/persist.rs`、`rpc/thread/lifecycle/resume.rs`）
- `desktop`（`src/lib/island/model.ts`、`src/lib/threadStore.ts`、`src/App.tsx`）

---

## 1. 问题背景与根因

开启 `auto_resume_on_restart` 后，通过 `scripts/rebuild.sh` 重启桌面 App 与 `app-server` 时，重启后大量此前仍在运行的会话（含普通会话与看板卡片会话）会被误报为「已跑完」：侧栏出现蓝色未读圆点（小蓝点），灵动岛同时将这些会话放进「已完成（`✓`）」列表并触发 auto-peek 弹出。

代码排查与本机运行态取证定位到三条互相叠加的根因：

### 根因 A（后端主因）：`persist_and_finish_turn` 在关停 teardown 期间无条件推进 `last_completed_at`

1. `scripts/rebuild.sh` 的 `stop_dependents` 同时向桌面壳与 `yi-agent app-server` 发送 `SIGTERM`（等待 5 秒后 `SIGKILL`）。
2. `app-server` 的 `serve()`（`server/transport/mod.rs:1748`）退出主循环后先调用 `active_ledger.freeze_for_teardown()` 冻结运行态账本，随后调用 `teardown_threads()`（`:1775`）向所有在途 turn 的 `interrupt_tx` 发送取消信号，并在 2 秒预算内等待 `TurnEvent::Finished`。
3. 在途 turn 收到取消信号后走 `AgentEvent::Cancelled` → `persist_and_finish_turn()`（`server/turn/persist.rs:223`）。该函数对 `completed_at_update` 的门控仅检查 `turn_id.is_some()`：
   ```rust
   let completed_at_update = turn_id.map(|_| completed_at);
   ```
   并未区分「进程关停 teardown 取消」与「正常运行期的回合结束」。结果每个被打断的在途会话都被 `store.record_turn_finished()` 写入了关停时刻的 `last_completed_at`（而 `last_read_at` 未动）。
4. 重启后 `auto_resume_on_restart` 根据冻结保留的账本自动续跑这些会话；桌面端通过 `thread/listAll` 拉取快照并按全系统唯一未读公式 `unread = last_completed_at > last_read_at` 计算未读。由于全新启动的桌面端 `session.lastStatus === null`，侧栏和灵动岛都将未读结果回落为 `"completed"`，展示蓝色小圆点与 `✓`。

### 根因 B（次生源头）：崩溃回放 `turn_id: "crashed"` 伪造了 `completed_at` 并被前端计入未读

1. 若 `teardown_threads` 超过 2 秒未等完或进程被 `SIGKILL` 强杀，重启后客户端调用 `thread/resume` 时，`rpc/thread/lifecycle/resume.rs:697-720` 会为未收尾的 `pending_turn` 补发一条：
   ```rust
   Notification::TurnCompleted {
       turn_id: "crashed".to_string(),
       status: TurnStatus::Interrupted,
       completed_at: Some(crate::thread_store::now_millis()),
       ...
   }
   ```
2. 前端 `ThreadStore`（`desktop/src/lib/threadStore.ts:870-890`）收到任何 `turn/completed`（包括 `turn_id === "crashed"`）都会无条件用 `n.params.completed_at ?? Date.now()` 推进 `v.lastCompletedAt` 并点亮 `v.unread`，把「进程崩溃中断」误报为「有已完成未读」。

### 根因 C（前端放大器）：灵动岛 `running` 分支缺失 `continue`，侧栏未读未排除活跃态

1. `desktop/src/lib/island/model.ts:111-129` 的 `buildIslandModel` 文档注释明确写着「三条判据互斥（awaiting / running / finished）」，但 `if (input.status === "running")` 推入 `running` 数组后**缺少 `continue`**。因此一个处于 `running` 且 `unread === true` 的会话会同时出现在 `running` 和 `finished` 两个桶里，既显示正在运行又弹出「跑完了」。
2. `desktop/src/App.tsx:3035` 推导侧栏 `unread` Map 时未排除 `v.status === "running"` 与 `v.status === "awaiting_approval"` 的活跃会话，导致被自动续跑或新任务唤醒的会话在运行期间仍挂着「已完成」小蓝点。

---

## 2. 目标与非目标

### 目标

1. **关停 teardown 不伪造完成水位**：`app-server` 处于关停收尾期（`active_ledger.is_frozen() == true`）时，`persist_and_finish_turn` 仍正常落盘已生成内容、清理 `.partial.json`、更新 `last_item_id` 与 `title_hint`、发 `Idle` / `TurnEvent::Finished`，但**绝不推进 `meta.last_completed_at`**。
2. **崩溃回放标记不污染未读水位**：`rpc/thread/lifecycle/resume.rs` 补发的 `turn_id: "crashed"` 通知携带 `completed_at: None`；前端 `ThreadStore` 对 `turn_id === "crashed"` 的 `turn/completed` 通知只收敛状态与展示崩溃横幅，不推进 `lastCompletedAt`、不置 `unread = true`。
3. **灵动岛三态严格互斥**：`buildIslandModel` 中 `running` 分支与 `awaiting` 分支一致，命中后立即 `continue`，任何正在运行的会话绝不进入 `finished` 列表或触发已完成 peek。
4. **侧栏活跃会话不亮完成蓝点**：`App.tsx` 派生侧栏 `unread` Map 时跳过 `running` 与 `awaiting_approval` 状态的会话，消除历史未读残留或旧版数据导致的运行中亮蓝点现象。
5. **正常运行期未读契约完全不变**：进程正常运行期间，后台会话的正常完成（`completed`）、失败（`failed`）以及用户主动中断（`turn/interrupt`）仍照常推进 `last_completed_at` 并在回到 `idle` 时正常显示未读标记。

### 非目标

- 不改变 `scripts/rebuild.sh` 的信号发送策略（保留 `SIGTERM` → 5s → `SIGKILL`）。
- 不改变 `active-sessions.json` 或 `.meta.json` 的磁盘 schema。
- 不改变关停期 `store.append_turn` / `clear_partial` 的落盘策略（保留中断前已生成的消息与工具输出，避免重启回放重复）。
- 不在 `turn/started` 时反向修改服务端 `last_read_at` 水位（已读水位仍严格由用户显式查看触发 `thread/markRead` 推进；活跃态在 UI 派生层自然屏蔽未读展示，且一旦本轮真正完成会写入新的 `last_completed_at`）。

---

## 3. 详细设计

### 3.1 后端：`persist_and_finish_turn` 在关停冻结期跳过 `completed_at` 推进

文件：`yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs`

在 `persist_and_finish_turn` 中计算 `completed_at_update` 时（原 L223）：

```rust
let is_teardown = active_ledger
    .is_some_and(crate::active_session_ledger::ActiveSessionLedger::is_frozen);
let completed_at_update = if is_teardown {
    None
} else {
    turn_id.map(|_| completed_at)
};
```

语义保证：
- `serve()` 退出主循环后、`teardown_threads` 发送取消前已调用 `active_ledger.freeze_for_teardown()`（`server/transport/mod.rs:1748`）。
- 当 `is_teardown == true` 时：
  - `store.append_turn`、`pending.clear_partial`、`last_item_id`、`title_hint`、`update_status(Idle)`、`turn_tx.send(Finished)` 均照常执行；
  - `TurnFinishMeta.completed_at` 为 `None`，`store.record_turn_finished` 不会修改磁盘 `.meta.json` 的 `last_completed_at`；
  - `active_ledger.remove(thread_id)` 仍因 `is_frozen()` 保持 no-op，账本条目完整保留供重启后 `auto_resume_on_restart` 续跑。
- 当 `is_teardown == false`（进程正常运行期间，含用户显式 `turn/interrupt`、正常完成、失败）：
  - `completed_at_update` 仍为 `turn_id.map(|_| completed_at)`，既有行为零变化。
- 注意：`prepare_turn_record` 里的 `TurnRecordInput.completed_at`（jsonl 里的单轮耗时记录）保持 `turn_id.map(|_| completed_at)` 不变，它仅用于 transcript 计时，不影响 `.meta.json` 的未读水位。

### 3.2 后端：`thread/resume` 崩溃回放不伪造 `completed_at`

文件：`yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`

在 `loaded.pending_turn` 分支（原 L697-720）构造 `Notification::TurnCompleted` 时：
- 将 `completed_at: Some(crate::thread_store::now_millis())` 改为 `completed_at: None`。
- 其余字段不变：`turn_id: "crashed"`、`status: TurnStatus::Interrupted`、`error: Some("Turn interrupted: server restarted before completion")`、`started_at: None`、`duration_ms: None`。
- 理由：崩溃那轮从未走到收尾，meta 中本就没有它的完成时刻；不伪造时间戳可保证协议事实一致，且不再误导客户端未读水位。

### 3.3 前端：`ThreadStore` 收到 `turn_id === "crashed"` 不推进未读水位

文件：`desktop/src/lib/threadStore.ts`

在 `applyNotification` 的 `n.method === "turn/completed"` 分支（原 L870-891）：
- 对 `n.params.turn_id !== "crashed"` 保持既有水位更新逻辑：
  ```ts
  if (n.params.turn_id !== "crashed") {
    const completedAt = n.params.completed_at ?? Date.now();
    v.lastCompletedAt = Math.max(v.lastCompletedAt, completedAt);
    v.unread = id !== this.currentId && v.lastCompletedAt > v.lastReadAt;
  }
  ```
- 对 `n.params.turn_id === "crashed"`：
  - `v.session.apply(n)` 照常运行（设置 `lastInterruptedReason = "crashed"`，主视图继续正常展示本地化崩溃警告横幅）；
  - `if (!v.session.turnActive)` 照常将 `v.status` 置为 `"idle"`；
  - `v.sleeping = null` 照常清除；
  - **跳过** `v.lastCompletedAt` 推进与 `v.unread` 置位，避免即便面对旧服务端（仍带 `completed_at`）或 `completed_at` 缺省回落 `Date.now()` 时把崩溃回放标成未读完成。

### 3.4 前端：灵动岛 `buildIslandModel` 补齐 `running` 分支 `continue`

文件：`desktop/src/lib/island/model.ts`

在 `buildIslandModel`（原 L111-113）：
```ts
if (input.status === "running") {
  running.push({ slot: input.slot, threadId: input.threadId, title: input.title });
  continue;
}
```

语义保证：
- 三条判据严格互斥：`awaitingSince !== null` → `awaiting`；否则 `status === "running"` → `running`；否则 `unread && !isCurrent` → `finished`。
- 一个会话在任何时刻最多只归属一个桶。

### 3.5 前端：侧栏未读蓝点排除活跃态会话

文件：`desktop/src/App.tsx`

在派生侧栏 `statuses` 与 `unread` Map 的 `useMemo` 中（原 L3035）：
```ts
if (
  !hideUnread &&
  v.unread &&
  v.status !== "running" &&
  v.status !== "awaiting_approval" &&
  t.thread_id !== sess.currentId
)
  unread.set(t.thread_id, v.session.lastStatus ?? "completed");
```

语义保证：
- 正在运行或等待审批的会话在侧栏仅展示运行/审批状态，不同时展示「已完成」小蓝点。
- 会话回到 `idle` 后若 `v.unread` 为真，仍正常展示对应状态的未读圆点。

---

## 4. 验证方案

### 后端单测（`yi-agent-app-server`）
1. **关停 teardown 不推进 `last_completed_at`**（`server/tests/auto_resume.rs`）：
   - 复用 `eof_teardown_preserves_running_session_for_restart_resume` 同款阻塞 turn 场景：启动会话并开跑 turn，触发真实 stdio EOF 关停（冻结账本 → `teardown_threads` 取消在途 turn → `persist_and_finish_turn`）。
   - 断言关停后磁盘 `.meta.json` 的 `last_completed_at` 仍为 `0`（或与关停前一致，未推进），且重启后的 `thread/listAll` 返回 `last_completed_at == 0`。
   - 同时保留既有断言：正常运行期间用户显式 `turn/interrupt` 仍推进 `last_completed_at`（通过 `explicit_turn_interrupt_still_removes_ledger_entry` 或独立断言验证）。
2. **`thread/resume` 崩溃回放不带 `completed_at`**（`server/tests/turn.rs`）：
   - 在已有 `crashed` partial turn 回放测试中增加断言：`completed["params"].get("completed_at").is_none()`（或为 `null`）。

### 前端单测（`desktop`）
1. **灵动岛互斥测试**（`desktop/src/lib/island/model.test.ts`）：
   - 新增用例 `does not also report a running thread as finished`：输入 `{ ...running("a"), unread: true, completedAt: 500 }`，断言 `m.running` 含 `"a"` 且 `m.finished` 为空数组 `[]`。
2. **`ThreadStore` 崩溃回放不置未读测试**（`desktop/src/lib/threadStore.test.ts`）：
   - 新增用例：非当前会话收到 `turn/completed` 且 `turn_id: "crashed"`（无论 `completed_at` 是否存在），断言 `v.lastCompletedAt === 0`、`v.unread === false`、`v.status === "idle"`、`v.session.lastInterruptedReason === "crashed"`。
   - 同时验证普通 `turn/completed`（`turn_id: "turn-1"`）仍照常推进 `lastCompletedAt` 并设置 `unread === true`。
3. **侧栏未读排除活跃态测试**（`desktop/src/App.test.tsx` 或独立纯函数测试）：
   - 验证非当前会话在 `unread === true` 且 `status === "running"` / `"awaiting_approval"` 时不渲染未读小圆点；切换回 `status === "idle"` 后正常渲染。

### 门禁命令
- 后端：`cd yi-agent-rs && cargo fmt --all && just ci-fast`
- 前端：`cd yi-agent-rs && just desktop-check`
