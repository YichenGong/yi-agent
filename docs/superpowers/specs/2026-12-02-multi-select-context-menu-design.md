# 多选会话右键菜单批量操作设计

**日期**：2026-12-02
**范围**：桌面端前端（`desktop/src/`），不改动后端协议与 Rust 代码。

---

## 1. 背景与目标

侧栏已支持 `Cmd/Ctrl + 点击` 和 `Shift + 点击` 多选会话，但多选态下目前只能在底部操作条点击「新建组（N）」，右键任意会话行仍只操作单条会话。

本次目标是让多选后的右键菜单直接作用于整批已选会话，可操作项与单会话当前菜单保持一致（除无意义的「重命名」外）。

---

## 2. 交互与菜单项规则

### 2.1 触发与目标集合判定

- **多选态（`selected.size >= 2`）**：
  - 右键点击**已选**会话行：在被点击行锚定弹出多选菜单，操作目标为当前已选集合中仍存在的会话（按侧栏渲染顺序排列）。
  - 右键点击**未选**会话行：清空多选态（`selected` 与 `selectionAnchor`），仅针对该行弹出单会话菜单。
- **单选 / 无多选态（`selected.size <= 1`）**：
  - 若 `selected.size === 1` 且右键点击的是另一条会话：清空 `selected` 与 `selectionAnchor`，针对该行弹出单会话菜单。
  - 其余情况保持现有单会话右键菜单行为不变。
- **键盘触发**：会话行上按 `Enter` / `Space` 开关菜单沿用同一套目标集合判定规则。
- **移动端长按（`isMobile`）**：无多选交互，行为不变。
- **多选提示头**：多选菜单（`targetIds.length >= 2`）顶部渲染一行轻量提示 `已选 N 个会话`，明确操作范围。

### 2.2 各菜单项行为（单选与多选统一口径）

单选即 `targetIds.length === 1` 的特例：

| 菜单项 | 单选 | 多选（N 条） |
|---|---|---|
| **颜色标签**（6 色 + 无标签） | 高亮当前标签 | 全部目标拥有相同标签时高亮该色点；全部无标签时高亮「无标签」；混合态均不高亮。点击色点或「无标签」→ 给全部目标设置该标签。 |
| **移出分组** | 所在第一个组 →「移出分组（组名）」 | 收集所有包含至少一个目标会话的组：仅涉及 1 个组时显示 `移出分组（组名）`；涉及多个组时显示 `移出所在分组`。点击后对每个涉及的组调用 `onSetGroupMembers` 摘除其中的目标会话。 |
| **加入分组** | 同 workspace 且尚未加入的组 →「加入 组名」 | 仅当**所有目标同属同一个 workspace** 时显示；列出该 workspace 下「并非全部目标已在其中」的组，点击 `加入 组名` 将尚未在组里的目标批量加入（复用 `onSetGroupMembers`）。跨 workspace 时不显示此区段。 |
| **创建副本** | `创建副本` → fork 该条 | `创建副本（N）` → 逐条 fork，每条独立执行。 |
| **重命名** | `重命名` | **隐藏**。 |
| **置顶 / 取消置顶** | 按当前状态显示 `置顶` / `取消置顶` | 先过滤掉组长（lead）会话；若可操作目标为空则隐藏该项。剩余目标**全员已置顶**时显示 `取消置顶（M）` 并对全员取消置顶；否则显示 `置顶（M）` 且仅对其中**尚未置顶**的会话执行置顶。 |
| **删除** | `删除` | 先过滤掉组长（lead）会话；若可操作目标为空则隐藏该项。显示 `删除（M）`，点击后先弹 `window.confirm("确定删除选中的 M 个会话？")`，确认后串行逐条执行删除。若某条触发服务端 `needs_confirmation`（活跃子代理或卡片 worktree），沿用现有逐条二次确认；用户取消该条则跳过并继续下一条。 |

> 注：单选时保持既有行为（lead 过滤仅作用于多选路径，不破坏既有单选测试与交互；单选菜单文案不带数量后缀）。

### 2.3 操作完成后的多选态

通过多选右键菜单触发任意动作（打标签、移出/加入分组、创建副本、置顶/取消置顶、删除）并确认执行后，统一清空多选态（`selected` 与 `selectionAnchor`），与现有「新建组」提交后的行为一致。若用户在删除确认框点击取消，保留多选态。

---

## 3. 架构与数据流

### 3.1 新增纯函数模块 `desktop/src/lib/threadContextMenu.ts`

负责菜单目标解析与菜单项状态派生，不依赖 React 或 RPC，便于单测全覆盖：

1. `resolveContextMenuTargets(clickedId: string, selected: ReadonlySet<string>, visibleThreadIds: readonly string[]): { targetIds: string[]; clearSelection: boolean }`
   - `selected.size >= 2 && selected.has(clickedId)`：返回按 `visibleThreadIds` 渲染顺序排列且去重的目标列表（若某个已选 id 不在 `visibleThreadIds` 中，按 `selected` 迭代顺序附在末尾），`clearSelection: false`。
   - 其他情况：返回 `targetIds: [clickedId]`；若 `selected.size > 0 && !selected.has(clickedId)` 则 `clearSelection: true`，否则 `false`。

2. `buildThreadMenuState(params): ThreadMenuState`
   - 输入：`targetIds`、`threadsById`、`workspaceOf`、`groupsFor`、`workspaceGroups`、`leadIds`。
   - 输出：
     - `isMulti: boolean`、`count: number`
     - `checkedTag: TagId | "none" | null`
     - `leaveGroups: { workspace: string; group: SessionGroup; removeIds: string[] }[]`
     - `joinableGroups: { workspace: string; group: SessionGroup; addIds: string[] }[]`
     - `canRename: boolean`
     - `pinAction: { nextPinned: boolean; targetIds: string[]; displayCount: number } | null`
     - `deleteTargetIds: string[]`
     - `forkTargetIds: string[]`

### 3.2 `desktop/src/components/ThreadSidebar.tsx`

- `menu` 联合类型的 `thread` 分支调整为：
  `{ kind: "thread"; anchorId: string; targetIds: string[] }`
- 新增四个可选批量回调 prop（缺省时自动降级循环调用对应单条回调，保持向后兼容）：
  - `onBatchDelete?: (ids: string[]) => void | Promise<void>`
  - `onBatchTogglePin?: (ids: string[], pinned: boolean) => void | Promise<void>`
  - `onBatchSetTag?: (ids: string[], tag: TagId | null) => void | Promise<void>`
  - `onBatchFork?: (ids: string[]) => void | Promise<void>`
- `renderThread` 中的右键与键盘菜单触发调用 `resolveContextMenuTargets`；菜单内容消费 `buildThreadMenuState`，在 `menu.anchorId === t.thread_id` 的行上渲染 Popover。
- 分组移出/加入直接复用现有 `onSetGroupMembers`（每个涉及的组一次调用）。

### 3.3 `desktop/src/App.tsx`

抽离内部单条执行 helper（不自行调用 `sess.refreshThreads()`），单条与批量回调共享同一实现：

- `batchSetTag(ids, tag)`：对 `ids` 并发（`Promise.allSettled`）调用 `thread/setTag`，汇总失败错误，最后执行一次 `sess.refreshThreads()` + `force`。
- `batchTogglePin(ids, pinned)`：对 `ids` 并发（`Promise.allSettled`）调用 `thread/setPinned`，汇总失败错误，最后执行一次 `sess.refreshThreads()` + `force`。
- `batchFork(ids)`：对 `ids` 并发（`Promise.allSettled`）调用 `thread/fork`，汇总失败错误（例如某条会话运行中返回 `turn_in_progress` 不影响其他条目），最后执行一次 `sess.refreshThreads()` + `force`。
- `batchDelete(ids)`：对 `ids` **串行**执行单条删除逻辑（避免多个 `window.confirm` / `window.alert` 并发弹窗），保留现有的 `needs_confirmation`、worktree 残留提示、本地缓存清理与删除当前会话时切走/清看板逻辑，全部完成后统一 `force` + 一次 `sess.refreshThreads()`。

---

## 4. 错误处理与边界情况

- **部分失败**：批量操作中若部分条目失败，其余条目仍正常完成；失败条目汇总为一条可读错误信息（单条失败沿用原错误文案，多条失败格式为 `K/N 项操作失败：<首条原因>`）写入 `setCurrentError`，并刷新列表以服务端为准。
- **菜单打开期间列表变化**：执行前按当前 `threadsById` 过滤不存在的 id；若过滤后为空则安全 no-op。
- **组框成员删空自动解散**：移出分组复用 `onSetGroupMembers`，服务端自动处理空组解散并广播 `thread/groupsChanged`。
- **置顶重复行**：置顶且在组框里的会话在侧栏有两行（Pinned 区和组框内），`visibleThreadIds` 去重保证 `targetIds` 不重复。

---

## 5. 测试计划

1. `desktop/src/lib/threadContextMenu.test.ts`（新增）：
   - `resolveContextMenuTargets`：单选、多选点已选、多选点未选、单选态点另一条、去重与顺序保持。
   - `buildThreadMenuState`：单选与多选下的标签高亮（全同色/全无/混合）、移出单组与多组、同/跨 workspace 加入分组、置顶混合态（只对未置顶执行）、lead 过滤与全 lead 隐藏、重命名显隐。
2. `desktop/src/components/ThreadSidebar.test.tsx`：
   - 多选后右键已选行弹出多选菜单（含「已选 N 个会话」、隐藏重命名、带数量后缀）。
   - 多选后右键未选行清空多选并弹单会话菜单。
   - 多选触发打标签、加入分组、移出分组、创建副本、置顶/取消置顶、删除（含确认与取消确认）以及操作后清空多选态。
   - 确认所有既有单选右键与长按用例继续通过。
3. `desktop/src/App.test.tsx`：
   - 批量打标签、批量置顶、批量创建副本（含部分失败汇总错误）、批量删除（含删当前会话、单条取消二次确认、单次 `thread/listAll` 刷新）。
