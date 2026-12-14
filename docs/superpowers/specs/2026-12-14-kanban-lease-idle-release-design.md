# Superpowers Kanban：已完成/空闲会话不再永久占用并发槽位

**日期**：2026-12-14
**状态**：待实施

## 1. 背景与线上现象

2026-12-14 线上观察到：新卡片入队排在待开发队列第 1 位（`queued`），看板守护进程运行正常且推进开关已开，但卡片始终无法启动。

核查现场数据：
- 当前为周一白天，全局日历并发上限为 `5`（`Mon-Fri 09:00-24:00`）。
- `lsof ~/.yi-agent/superpowers-kanban/leases/slot-*.lock` 显示看板 daemon 同时持有全部 10 个槽位锁（`slot-0.lock` ~ `slot-9.lock`）。
- `board.json` 中未归档卡片共 11 张：1 张 `queued`（新卡）、1 张 `running`（合并中）、2 张 `merge_queued`、**7 张 `done`**。
- `observations.json` 中上述 10 张旧卡的 `thread_id` 全部为 `alive: true, session_observation: "loaded"`，原因是桌面端/app-server 仍将这些历史会话保留在内存热表（`threads: HashMap<String, ThreadSession>`）中，即便它们早已结束回合（`idle: true`）。

结果：7 张已经 `done` 且不再运行任何回合的历史卡片，因为会话仍留在宿主内存热表里，永久锁死了全局并发槽位池，导致后续所有排队卡（甚至在并发上限调回白天 5 后）完全无法拿到空位。

## 2. 根因分析

根因在 `yi-agent-kanban-runner` 把“会话还在宿主内存热表里（loaded）”与“会话正在占用并发名额（running a turn）”混为一谈：

1. **宿主上报的是两件不同的事**：
   - `loaded_threads`（`app-server/src/session_driver.rs:301`）给出内存热表中每个会话的 `{ thread_id, idle }`。其中 `idle = matches!(status, ThreadStatus::Idle) && active_turn.is_none()`；而 `running_sessions`（`session_driver.rs:340`）只统计真正在跑回合的会话（`!idle`）。
2. **归一化时丢掉了 `idle` 的持久化**：
   - `driver_observation::normalize`（`driver_observation.rs:165-177`）只要 `thread_id` 出现在 `loaded_threads` 中，就写入 `Observation { alive: true, ... }`，但 `Observation` 结构体（`observation.rs:63`）没有持久化 `idle`。
3. **租约对账只看 `observation.alive`**：
   - `BoardService::reconcile_leases`（`service.rs:2181-2214`）读取 `observations.json`，把所有 `observation.alive == true` 的卡片都算进 `live` 集合并永久保活其全局槽位锁 `slot-N.lock`。
   - 即便卡片已经 `done` / `cancelled` / `awaiting_merge` / `merge_queued` / `needs_you` 且会话已经完全 `idle`（不再跑任何 turn、不再烧 token），只要用户没重启应用或手工卸载会话，它就会一直占着一个 `slot-N.lock`。
4. **同时，`promote_merge_queue` 之前也没有先对账租约**：
   - `driver_step_with_loaded` 在 `promote_merge_queue` 之后、进入 `next_launch` 时才调用 `reconcile_leases`。当旧卡占满槽位且合并队列有候选卡时，`promote_merge_queue` 直接去 `lease::acquire_in` 也会被旧槽位卡死；且在 `budget == 0` 或开关关闭时，已空闲旧卡的租约也没有被及时回收，导致其它项目抢不到槽位。

## 3. 设计目标与非目标

### 目标
1. **租约只为“真正在跑的会话”或“在飞启动/受保护合并”保留**：
   - 会话虽然仍加载在宿主内存热表中（`session_observation: "loaded"`），只要它已经空闲（`idle == true`）且不属于受保护的合并记录或刚认领待绑定线程的启动中卡片，就**不再占用全局并发槽位锁（`slot-N.lock`）**。
   - 会话确实仍在跑回合（`alive == true && idle == false`，含 `Running` / `AwaitingApproval`）时，无论卡片状态是什么（包括模型提前标了 `done` 或 `failed`，或卡片已被归档），都**继续占用槽位锁**，直到该回合真正停下来（变成 `idle == true` 或 `alive == false`）——完整保留“正在烧 token 的会话必须计入并发”的安全不变量。
2. **不破坏展示态与向后兼容**：
   - `observations.json` 的 `session_observation`（`loaded` / `not_loaded` / `unknown`）、`alive`、`last_seen_alive_at`、`observed_at` 的含义和前端展示逻辑保持不变。
   - 新增可选字段 `idle: Option<bool>`（`#[serde(default)]`）：
     - 宿主给出完整快照或旧 `threads[]` 且 `alive == true` 时写入 `Some(fact.idle)`；
     - 会话未加载（`alive == false`）时写入 `None`（未加载不谈 idle，且 `alive == false` 本身就不占槽）；
     - 读取旧格式 `observations.json`（没有 `idle` 字段）时反序列化为 `None`，对 `alive == true && idle == None` 采用保守策略（按“可能还在跑”处理），避免升级瞬间超发并发。
3. **在 `driver_step_with_loaded` 的调度前统一对账租约**：
   - 在 `driver_step_with_loaded` 中，在 `publish_activity` / `promote_merge_queue` / `next_launch` 之前调用一次 `reconcile_leases(limit)`（即便 `budget == 0` 或 `!enabled` 也照常对账，把已经空闲或退出会话的槽位及时还给全机池；重启后 `budget == 0` 也能补领正在跑的会话槽位）。

### 非目标
- 不改变 `app-server` 的热表驱逐策略或 `driver/next` 线协议（`loaded_threads[].idle` 和 `threads[].idle` 早已存在且语义精确）。
- 不改变 `board.json` 的卡片状态机、归档策略或 `session_observation` 展示文案。
- 不改动 `merge_attempt` 的三阶段保护逻辑（`Pending` / `Accepted` / `Uncertain` 在合并结算前继续保留租约）。

## 4. 精确判定规则

在 `reconcile_leases(limit)` 中，一张卡是否计入 `live`（应当持有全局槽位锁）：

```
match card.thread_id (非空):
  Some(thread_id) =>
    match observations.threads.get(thread_id):
      Some(obs) => obs.holds_lease()
        // 其中 obs.holds_lease() == obs.alive && obs.idle != Some(true)
      None => !matches!(card.state, CardState::Done | CardState::Cancelled)
  None =>
    card.state == CardState::Running && awaiting_thread.contains(&card.id)
```

逐场景核对：
| 场景 | `card.state` | `obs.alive` | `obs.idle` | `protected` | 是否占槽 | 说明 |
|---|---|---|---|---|---|---|
| 已完成卡，会话留在内存已空闲 | `Done` | `true` | `Some(true)` | 否 | **否（释放）** | 本次要修的核心 bug |
| 等待合并 / 排队合并 / 待人工卡，会话空闲 | `AwaitingMerge` / `MergeQueued` / `NeedsYou` | `true` | `Some(true)` | 否 | **否（释放）** | 会话没在跑 turn，不该占并发位；真正续跑合并时会重新占槽 |
| 模型提前标 `Done` / `Failed`（含已归档），但回合还在跑 | `Done` / `Failed` | `true` | `Some(false)` | 否 | **是（保留）** | 仍在烧 token，必须继续占槽直到回合空闲或退出 |
| 正在开发中，回合在跑或等审批 | `Running` | `true` | `Some(false)` | 否 | **是（保留）** | 正常执行中 |
| 正在开发中，回合意外停下变空闲 | `Running` | `true` | `Some(true)` | 否 | **否（释放）** | 宿主已不再执行该会话（与 `sessions.running` 口径一致） |
| 合并进行中（`Pending`/`Accepted`/`Uncertain`） | 任意 | 任意 | 任意 | **是** | **是（保留现有租约）** | 受 `protected` 保护，防止合并期间提前放锁 |
| 刚认领启动，`thread_id` 尚未回写 | `Running` | — | — | 否 | **是（`awaiting_thread`）** | 防止在飞 `launch` 丢槽 |
| 旧版 `observations.json` 缺 `idle` 字段 | 任意 | `true` | `None` | 否 | **是（保守保留）** | 升级平滑过渡，下一拍观测落盘后自动切到精确值 |
| 尚未观测到（`observations` 无记录） | `Done` / `Cancelled` | — | — | 否 | **否** | 沿用既有回归 `a_finished_card_never_holds_a_slot` |
| 尚未观测到（`observations` 无记录） | 其它（如 `Running` / `Failed`） | — | — | 否 | **是（保守保留）** | 沿用既有 `a_released_card_keeps_its_slot_while_its_session_is_alive` |

## 5. 影响面与测试策略

### 代码改动范围（集中在 `yi-agent-kanban-runner`）
1. `yi-agent-rs/crates/yi-agent-kanban-runner/src/observation.rs`
   - `Observation` 增加 `#[serde(default, skip_serializing_if = "Option::is_none")] pub idle: Option<bool>`（对异常类型容错可沿用自定义反序列化或 `optional_bool` 避免单条坏字段毁掉整份文件）。
   - 增加 `Observation::holds_lease(&self) -> bool { self.alive && self.idle != Some(true) }`。
   - `ObservationFile::observe` 保持签名不变，写入 `idle: None`（无 idle 信息时保守）。
2. `yi-agent-rs/crates/yi-agent-kanban-runner/src/driver_observation.rs`
   - `normalize` 在 `Some(loaded)` 命中分支写入 `idle: Some(fact.idle)`；未命中分支写入 `idle: None`。
   - 在旧宿主 `None` 分支有 `legacy` 条目时写入 `idle: Some(fact.idle)`；未提到时写入 `idle: None`。
3. `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`
   - `reconcile_leases` 将 `Some(observation) => observation.alive` 改为 `Some(observation) => observation.holds_lease()`，同步更新模块与函数注释。
   - `driver_step_with_loaded` 在 `publish_activity` 之后、开关判断之前调用 `self.reconcile_leases(limit)`（开关关闭或 `budget == 0` 时同样完成租约对账，避免旧卡占死槽位、避免 `promote_merge_queue` 拿不到刚释放的槽位）。
   - 更新依赖 `loaded_input` 默认 `idle: true` 的既有单测（区分 `loaded_busy_input` 与 `loaded_idle_input`），并补齐核心回归测试。

### 必测用例
1. **核心回归**：多张 `Done`（以及 `AwaitingMerge` / `MergeQueued`）卡片的会话仍在宿主热表中（`loaded_threads` 命中，`session_observation == "loaded"`），但 `idle: true` → `reconcile_leases` 立即释放它们的全局槽位，新 `queued` 卡片得以启动，同时 `session_observation` 仍正确展示为 `"loaded"`。
2. **安全不变量回归**：卡片已被标为 `Done` 或 `Failed`（含已归档），但会话仍在跑（`loaded_threads` 中 `idle: false`）→ 依然占住槽位，直到下一拍变为 `idle: true` 后才释放并启动下一张排队卡。
3. **合并队列不卡死回归**：在 `limit == 1` 下，旧 `Done` 卡会话已 `idle: true` 但仍加载，同时有 `MergeQueued` 卡等待合并 → `driver_step_with_loaded` 先对账释放旧槽位，本拍即可推进合并，不再被旧卡挡住。
4. **旧文件向后兼容**：`observations.json` 中没有 `idle` 字段且 `alive: true` → `holds_lease()` 返回 `true`（保守不超发）；下一拍带 `idle: true` 的观测落盘后立即释放。
5. **全量门禁**：`just test-crate yi-agent-kanban-runner` 与 `just ci` 全绿。
