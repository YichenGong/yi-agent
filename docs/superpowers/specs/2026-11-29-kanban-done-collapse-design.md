# 桌面看板「已完成」列默认折叠为最新 10 张并支持展开

- 日期：2026-11-29
- 范围：`yi-agent-kanban-runner`（`BoardService::list` 输出契约）+ `desktop`（`kanbanColumns.ts` / `ProjectKanban.tsx`）

## 1. 背景与目标

桌面端项目级看板（`ProjectKanban`）的四列中，「已完成」列会随项目推进不断累积终态卡片（`done` / `failed` / `cancelled`）。当前实现直接按后端返回顺序全量渲染，带来两个问题：

1. 卡片过多时「已完成」列把整块看板拉得很长；
2. 后端 `list()` 按入队顺序返回且未透出时间字段，前端无法把最新完成的卡片排在最上面。

目标：

1. 「已完成」列按**最新完成在前**排序；
2. 默认只展示最新的 **10 张**已完成卡片；
3. 超过 10 张时提供展开 / 收起交互，一次展开全部、再点收起回到 10 张。

## 2. 后端契约变更（`yi-agent-kanban-runner`）

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` 的 `BoardService::list()` 中，给 `cards[]` 每张卡片新增两个只读 RFC3339 时间字段（与现有 `merge_queued_at` 同一序列化口径）：

- `"enqueued_at": card.enqueued_at.to_rfc3339()`（字符串，始终非空）
- `"terminal_at": card.terminal_at.map(|at| at.to_rfc3339())`（终态卡为 RFC3339 字符串，非终态或旧盘面缺字段时为 `null`）

兼容性：

- 纯增量字段，不修改或删除任何现有字段，旧客户端可直接忽略。
- `Card` 结构体本身已落盘 `enqueued_at` 和 `terminal_at`（`Board::transition` 进入终态时自动写入 `terminal_at`），无需改动存储格式或 `yi-agent-kanban-core`。

## 3. 前端数据模型与排序 / 折叠（`desktop/src/lib/kanbanColumns.ts`）

### 3.1 卡片类型与解析

- `KanbanCard` 新增可选字段：
  - `enqueuedAt?: string`
  - `terminalAt?: string`
- `toCards()` 从 `record.enqueued_at` 与 `record.terminal_at` 读取非空字符串（非字符串或全空白视作 `undefined`）。

### 3.2 「已完成」列排序

新增常量：

```ts
export const DONE_COLLAPSED_LIMIT = 10;
```

`boardColumns(cards)` 保持 `queued`、`doing`、`needDecision` 三列为传入顺序不变，**仅对 `done` 列排序**：

1. 每张卡的有效排序键为 `timestampMs(card) = parseTimestampMs(card.terminalAt) ?? parseTimestampMs(card.enqueuedAt)`，其中 `parseTimestampMs(raw)` 在 `raw` 存在且 `Date.parse(raw)` 返回有限数值（`Number.isFinite`）时返回该毫秒数，否则返回 `null`。
2. 比较规则（降序，最新在前）：
   - 两张卡都有有效毫秒数且不相等：毫秒数大的排前面（`rightMs - leftMs`）；
   - 一张有有效毫秒数、一张没有：有时间戳的排在无时间戳的前面；
   - 两张卡都没有有效毫秒数，或毫秒数相等：按在 `cards` 里的原始下标**倒序**（`rightIndex - leftIndex`）。
     - 这一兜底保证了在连接尚未升级的旧版 daemon（不返回 `terminal_at` / `enqueued_at`）时，后入队的卡依然排在最前面。

### 3.3 折叠纯函数

新增导出纯函数：

```ts
export function visibleDoneCards(
  done: KanbanCard[],
  expanded: boolean,
): KanbanCard[] {
  return expanded ? done : done.slice(0, DONE_COLLAPSED_LIMIT);
}
```

## 4. 桌面端 UI 交互（`desktop/src/components/ProjectKanban.tsx`）

- 新增组件内状态：`const [doneExpanded, setDoneExpanded] = useState(false);`。
- 状态重置：切换 `project` 或 `enabled` 变为 `false` 时，将 `doneExpanded` 重置为 `false`（复用已有的两个重置 `useEffect`）。
- 渲染规则：
  - 顶部总计数 `{cards.length} 张卡` 保持不变；
  - 「已完成」列头计数 `{COLUMN_TITLES[column]} ({columns[column].length})` 始终显示**总数**（不受折叠影响）；
  - 卡片列表：`column === "done"` 时渲染 `visibleDoneCards(columns.done, doneExpanded)`，其余三列渲染 `columns[column]`；
  - 当 `column === "done" && columns.done.length > DONE_COLLAPSED_LIMIT` 时，在 `<ul>` 下方渲染切换按钮（`type="button"`）：
    - `doneExpanded === false`：文案为 `展开其余 ${columns.done.length - DONE_COLLAPSED_LIMIT} 张`
    - `doneExpanded === true`：文案为 `收起`
    - 点击切换 `doneExpanded` 状态；
  - 当 `columns.done.length <= DONE_COLLAPSED_LIMIT` 时不渲染该按钮。

## 5. 非目标

- 不改变 `queued` / `doing` / `needDecision` 三列的排序或折叠行为。
- 不持久化展开态到本地存储或配置文件（切项目或重开看板默认回到折叠态）。
- 不修改 `yi-agent-rs/kanban/ui/`（独立插件旧 UI，已有自己的 `DONE_COLLAPSED_LIMIT`）。

## 6. 验收与测试

1. Rust 单测（`yi-agent-kanban-runner`）：
   - `BoardService::list()` 返回的卡片包含非空 RFC3339 `enqueued_at`；
   - 终态卡（`done` / `failed` / `cancelled`）的 `terminal_at` 为有效 RFC3339 字符串；
   - 非终态卡的 `terminal_at` 为 `null`。
2. 前端纯函数单测（`desktop/src/lib/kanbanColumns.test.ts`）：
   - `toCards` 正确解析 `enqueued_at` / `terminal_at`，缺失、空白或非字符串归为 `undefined`；
   - `boardColumns` 对 `done` 列按 `terminal_at` 倒序（跨时区偏移也能正确按绝对时刻排）；
   - `terminal_at` 缺失时回退到 `enqueued_at`；
   - 两者均缺失时按传入顺序倒序兜底，且有时间的卡排在无时间的卡之前；
   - `queued` / `doing` / `needDecision` 保持传入顺序；
   - `visibleDoneCards` 在 0、10、11 张卡片及 `expanded = false / true` 下的行为。
3. 前端组件单测（`desktop/src/components/ProjectKanban.test.tsx`）：
   - 12 张已完成卡（乱序时间戳）默认只渲染最新的 10 张，列头仍显示 `已完成 (12)`，顶部显示 `12 张卡`；
   - 折叠态显示按钮「展开其余 2 张」，点击后渲染全部 12 张且按钮文案变为「收起」；
   - 再次点击「收起」回到最新 10 张；
   - 恰好 10 张已完成卡时不渲染展开/收起按钮；
   - 展开状态下切换 `project`，新项目的已完成列重置为折叠态。
4. 构建与门禁：
   - `cd desktop && npm test && npm run build` 全绿；
   - `cd yi-agent-rs && cargo fmt --all && just ci` 全绿。
