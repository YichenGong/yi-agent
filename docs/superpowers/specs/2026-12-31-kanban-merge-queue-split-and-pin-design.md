# 看板「进行中」列内分类排序与合并队列置顶设计

## 1. 背景与目标

当前桌面端看板保持四列结构（排队中 / 进行中 / 待处理 / 已完成），但在「进行中」列里，普通执行中的卡片（`running`）、正在合并的卡片（`merging: true`）与等待合并名额的卡片（`merge_queued`）按后端原始顺序混排在同一个列表里，用户难以一眼看清哪些任务正在开发、哪些任务在排队合并、以及合并顺序是什么。同时，合并队列目前严格按入队时间（`merge_queued_at`）FIFO 排序，没有提供调整顺序的入口，用户想让某张卡片先合并时只能退队重排其他卡片。

本设计解决两个问题：
1. **「进行中」列内按类别排序**：保持现有四列结构和纵向卡片摆放逻辑，不画横线、不加分组标签，在「进行中」列内部将卡片稳定排为「普通执行中 → 合并中 → 合并队列（按 `#1, #2, #3...` 顺序）」。
2. **合并队列置顶功能**：为合并队列中的卡片提供「置顶」能力（移到队首成为 `#1`，即下一个合并的卡片），覆盖后端持久化与调度排序、IPC、CLI 终端命令、app-server JSON-RPC 以及桌面端 / 移动端 UI。

## 2. 需求与行为约束

### 2.1 「进行中」列内分类排序
- 保持 4 列结构（`queued` / `doing` / `needDecision` / `done`），不新增列。
- 「进行中」列内**不画分割线、不加分组小标题**，直接沿用现有的 `<ul className="space-y-1.5">` 纵向堆叠样式。
- 列内卡片按以下 3 个顺序桶稳定排序：
  1. **普通执行中**：`!card.merging && card.state !== "merge_queued"`（包括普通 `running` 及未知兜底状态），保持后端返回顺序。
  2. **合并中**：`card.merging === true`（当前持有合并闸的卡片），排在合并队列正上方，与 `#1` 紧邻衔接。
  3. **合并队列**：`!card.merging && card.state === "merge_queued"`，按 `mergeQueuePosition` 升序排列（`#1, #2, #3...`）；若旧后端未提供 `mergeQueuePosition`，则排在有位置号的合并队列卡之后并保持相对顺序。
- 桌面端（`ProjectKanban`）与移动端（`MobileKanbanView`）共用 `boardColumns()`，排序规则完全一致。

### 2.2 合并队列置顶语义
- **适用范围**：仅对 `state == MergeQueued`（已在合并队列中）的卡片生效；不对 `AwaitingMerge`、`Running`、`Done` 等其他状态生效。
- **移到队首（Pin to Front）**：
  - 置顶后该卡成为合并队列 `#1`（下一个将要被 daemon 推进合并的卡片），其余排队卡片依次顺延。
  - 连续对多张卡片执行置顶时，最后被置顶的卡片成为 `#1`，此前置顶的卡片顺延为 `#2`（以此类推），无需单独的「取消置顶」状态。
  - 对当前已经是 `#1` 的卡片执行置顶为幂等操作（直接返回位置 `0`，不修改数据）。
  - 置顶**不打断**当前正在合并（`merging: true`）的卡片，只影响下一个出队合并的卡片。
  - 卡片离开合并队列（开始合并 `commit_merge_dispatch` 或取消排队 `merge_cancel`）时清空置顶优先级。
  - 若被置顶的卡片在派发时因原会话忙碌触发 `requeue_after_busy_merge` 退回队列，必须连同原 `merge_queued_at` 与原 `merge_priority` 一并恢复，避免掉队。

### 2.3 终端命令与接口
- **CLI 动词**：`yi-agent kanban merge-prioritize <card-id>`
- **插件 IPC 方法**：`merge_prioritize`，参数 `{ "card_id": "<id>" }`，返回 `{ "status": "prioritized", "position": 0 }`
- **宿主 app-server JSON-RPC**：`kanban/mergePrioritize`，参数 `{ "project": "<path>", "cardId": "<id>" }`（`Control` scope），透传给插件 `merge_prioritize`
- **契约同步**：在 `yi-agent-rs/kanban/contract/managed-v1.json` 登记 `cli["merge-prioritize"]` 与 `ipc["merge_prioritize"]`（均为 `Write`、`idempotent: true`），满足 `check-contracts.mjs` 校验。

### 2.4 UI 交互
- 桌面卡片（`KanbanCardItem`）、详情抽屉（`KanbanCardDrawer`）和移动端卡片（`MobileKanbanView`）对 `card.state === "merge_queued" && !card.merging` 且非队首（`card.mergeQueuePosition !== 1`）的卡片显示「置顶」按钮。
- 已是 `#1`（`card.mergeQueuePosition === 1`）的卡片不显示「置顶」按钮，避免无效操作。
- 点击「置顶」时，按钮进入禁用态并显示「置顶中…」，同时禁用该卡的「取消排队」按钮防止并发冲突；请求完成后立即 `refresh()` 刷新看板，错误统一展示在顶部 `actionError` 提示条中。

## 3. 架构与数据流设计

### 3.1 数据模型与持久化（`yi-agent-kanban-core`）
在 `Card` 结构体中新增可选字段：

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub merge_priority: Option<i64>,
```

- `None`：未手动置顶，按原有 `(merge_queued_at, order, id)` FIFO 排序。
- `Some(p)`：已置顶，`p` 越小越靠前（每次置顶取当前队列所有 `MergeQueued` 卡的最小 `merge_priority`，若无则以 `0` 为基准，赋予 `min.saturating_sub(1)`，因此首次为 `-1`，下一次为 `-2`）。
- 兼容性：`#[serde(default, skip_serializing_if = "Option::is_none")]` 确保旧版 `board.json` 无此字段时反序列化为 `None`，未置顶卡片落盘字节形状保持不变。
- `Card` 方法更新：
  - `mark_merge_queued(&mut self, at: DateTime<Local>)`：设置 `self.merge_queued_at = Some(at); self.merge_priority = None;`（新入队绝不继承旧优先级）。
  - `clear_merge_queued(&mut self)`：同时清空 `self.merge_queued_at = None; self.merge_priority = None;`。
  - `restore_merge_queued(&mut self, at: Option<DateTime<Local>>, priority: Option<i64>)`：专供 `requeue_after_busy_merge` 恢复原 `merge_queued_at` 与 `merge_priority`。

### 3.2 合并队列排序与安全记录（`yi-agent-kanban-runner`）
1. **唯一排序判据**：`cmp_merge_queue_order(a, b)`（`service/merge_queue.rs`）升级为：
   ```rust
   (
       a.merge_priority.is_none(),
       a.merge_priority,
       a.merge_queued_at,
       a.order,
       &a.id,
   )
       .cmp(&(
           b.merge_priority.is_none(),
           b.merge_priority,
           b.merge_queued_at,
           b.order,
           &b.id,
       ))
   ```
   `promote_merge_queue`、`list()` 的 `merge_queue_position`、`merge_request` 的 `position` 以及 `merge_prioritize` 共用这一份比较函数，保证展示名次与实际调度顺序严格一致。
2. **Busy 退队保序**：
   - `MergeAttemptRecord`（`merge_attempt.rs`）新增 `#[serde(default, skip_serializing_if = "Option::is_none")] pub merge_priority: Option<i64>`（v1 向后兼容）。
   - `ResumeLedger` 与 `PendingMergeAction`（`service/mod.rs`）同步携带 `merge_priority: Option<i64>`。
   - `requeue_after_busy_merge` 调用 `live.restore_merge_queued(ledger.merge_queued_at, ledger.merge_priority)`。
3. **`BoardService::merge_prioritize(&self, card_id: &str) -> Result<usize, String>`**：
   - 在 `persist::with_board` 锁内原子校验并更新：
     - 未知卡返回 `Err("unknown card: ...")`。
     - 非 `MergeQueued` 返回 `Err("card ... is ..., not merge_queued; only queued merges can be prioritized")`。
     - 若 `merge_queue_ahead(board, &card) == 0`，幂等返回 `Ok(0)`。
     - 否则计算当前所有 `MergeQueued` 卡的最小 `merge_priority`（默认 `0`），设置 `card.merge_priority = Some(min.saturating_sub(1))`，落盘并返回 `Ok(0)`。

### 3.3 IPC / CLI / app-server RPC 链路
```
Desktop UI (KanbanCardItem / KanbanCardDrawer / MobileKanbanView)
  └─ call("kanban/mergePrioritize", { project, cardId })
       └─ app-server rpc/kanban/mod.rs -> ops::query_project_command(..., "merge_prioritize", { card_id })
            └─ kanban-runner dispatch.rs ("merge_prioritize", is_write = true)
                 └─ BoardService::merge_prioritize(card_id)

Terminal / Agent CLI
  └─ yi-agent kanban merge-prioritize <card-id>
       └─ cli.rs command_merge_prioritize -> dispatch(state_dir, "merge_prioritize", { card_id })
            └─ BoardService::merge_prioritize(card_id)
```

### 3.4 前端排序与交互（`desktop/`）
- `desktop/src/lib/kanbanColumns.ts`：在 `boardColumns()` 中，将 `doing` 列卡片按 `doingSortBucket(card)`（0 = 普通执行中、1 = 合并中、2 = 合并队列）及合并队列的 `mergeQueuePosition` 稳定排序。
- `desktop/src/components/ProjectKanban.tsx`：`PendingAction` / `MergePendingAction` 增加 `"prioritize"`；`runAction` 支持 `"kanban/mergePrioritize"`；新增 `handleMergePrioritize` 下传至桌面卡片、详情抽屉和移动端视图。
- `KanbanCardItem.tsx`、`KanbanCardDrawer.tsx`、`MobileKanbanView.tsx`：在 `merge_queued && !merging && mergeQueuePosition !== 1` 时渲染「置顶」按钮。
- `desktop/src/lib/i18n/messages/{zh,en}/kanban.ts`：新增 `kanban.merge.prioritize`、`kanban.merge.prioritizing`、`kanban.merge.prioritizeFailed`。

## 4. 错误处理与边界情况

- **并发竞态**：用户点击「置顶」时，daemon 可能恰好在同一瞬间将该卡推进到 `Running`（开始合并）。后端 `with_board` 锁内检测到状态不再是 `MergeQueued` 会拒绝并返回明确错误；前端 `runAction` 捕获拒绝/异常后立即 `refresh()`，界面立刻切换为「合并中」状态。
- **已是队首的幂等性**：CLI 或并发双击对 `#1` 卡片调用 `merge_prioritize` 时，直接返回成功且位置为 `0`，不浪费 `i64` 递减。
- **旧版 `board.json` / `merge.attempt.json`**：缺失 `merge_priority` 字段时默认反序列化为 `None`，不影响任何既有数据与测试。
- **未带 `mergeQueuePosition` 的旧后端 payload**：前端在 `doing` 列排序时将其视为合并队列末尾，且 `mergeQueuePosition !== 1` 为 `true` 仍允许触发置顶（若后端不支持则优雅报错并提示）。

## 5. 测试与验收标准

1. **Rust 核心与 Runner 单测**：
   - `yi-agent-kanban-core`：旧 `board.json` 缺 `merge_priority` 安全反序列化；`merge_priority` 序列化往返；`None` 不落盘；`clear_merge_queued` 与 `mark_merge_queued` 清空 `merge_priority`；`restore_merge_queued` 恢复两者。
   - `yi-agent-kanban-runner`：
     - `merge_prioritize` 将队尾/队中卡置为 `#1`，`list()` 返回新名次且 `promote_merge_queue` 优先推进它；
     - 连续置顶 B、C 后顺序为 `C(#1) → B(#2) → A(#3)`，且 `merge_queued_at` 保持原入队时间不变；
     - 对 `#1` 幂等；对非 `MergeQueued` 或未知卡拒绝；
     - `merge_cancel` 后重新 `merge_request` 不继承旧置顶优先级；
     - `requeue_after_busy_merge` 保留置顶卡片的 `merge_priority` 与 `merge_queued_at`；
     - `dispatch_in` 的 `merge_prioritize` 路由及 `cli` 的 `merge-prioritize` 参数解析与输出；
     - `check-contracts.mjs` 契约检查通过。
2. **app-server RPC 单测**：
   - `kanban/mergePrioritize` 正确转发到插件 `merge_prioritize` 并返回结果。
3. **前端单测（Vitest）与截图验证**：
   - `kanbanColumns.test.ts`：`boardColumns()` 对 `doing` 列按「普通执行中 → 合并中 → 合并队列 `#1, #2...`」稳定排序。
   - `KanbanCardItem.test.tsx`、`KanbanCardDrawer.test.tsx`、`MobileKanbanView.test.tsx`、`ProjectKanban.test.tsx`：`#1` 不显示置顶按钮、`#2` 显示并触发 `kanban/mergePrioritize`、pending 态禁用与错误刷新。
   - 使用 `npm run shot -- --page kanban` 截图验证桌面与移动端「进行中」列排序及置顶按钮渲染效果。
