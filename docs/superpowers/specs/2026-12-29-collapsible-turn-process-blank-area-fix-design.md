# 修复 `collapsible_turn_process` 收起执行过程产生大片空白区域设计文档

- **日期**：2026-12-29
- **范围**：桌面端前端（`desktop/src/lib/turnProcessGroup.ts`、`desktop/src/lib/transcriptWindow.ts`、`desktop/src/hooks/useTranscriptWindow.ts`、`desktop/src/components/ChatView.tsx` 及对应 Vitest 单测）
- **关联实验开关**：`collapsible_turn_process`（`yi-agent-flags`，`default: false`，dev-only）
- **复现样例**：看板会话 `看板 · 2026-12-29-sidebar-file-drag-drop-design`（`thread-42ff4c4a-caf9-4484-b708-8297c1785251`，`running` 状态，单回合内有大量过程条目）
- **前置设计**：
  - `docs/superpowers/specs/2026-12-27-collapsible-turn-process-design.md`
  - `docs/superpowers/specs/2026-12-28-collapsible-turn-process-bottom-toggle-design.md`
  - `docs/superpowers/specs/2026-12-28-transcript-window-flicker-fix-design.md`

---

## 1. 问题现象与根因核实

当开启实验开关 `collapsible_turn_process` 后，在长会话（条目数超过 `DEFAULT_LIMITS.initialSize = 60`）运行过程中收起正在执行的回合过程（点击顶部或底部「收起执行过程」按钮），聊天区会出现数千至上万像素的大片空白区域；有时用户消息本身也被留在窗口外不渲染，视口只剩空白底部一个 ~28px 的折叠条。

经逐行核实代码，该现象由以下三个相互耦合的逻辑缺陷共同造成：

### 1.1 根因一：`spacerTop` / `spacerBottom` 按原始扁平 `items` 条数估算，未扣除折叠隐藏的过程项

`desktop/src/components/ChatView.tsx`（第 1546–1550、1579–1582 行）：

```ts
const medianH = spacerMedian;
const spacerTop = win.start * medianH;
const windowStop = Math.min(win.end, Math.max(items.length - 1, 0));
const bottomSpacerCount = Math.max(0, items.length - 1 - windowStop);
const spacerBottom = bottomSpacerCount * medianH;
```

- 在 `collapsibleTurnProcess === true` 时，`useTranscriptWindow` 仍工作在原始扁平 `items` 的下标空间 `[0, items.length)` 上。
- 以运行中的看板单回合会话（如 `userIndex = 0`，`processIndices = [1..199]`，共 200 条）为例：
  - 贴底跟随时，窗口为 `win = [140, 200)`，`win.start = 140`。
  - 用户点击收起后，`<TurnProcessFold>` 将 `children` 全部卸载，实际可渲染高度骤降至 ~28px。
  - 但 `spacerTop` 仍然按 `140 * medianH`（约 5,600px–16,800px）撑开高度，其中 `items[1..139]` 全部属于已折叠的 `processIndices`（真实高度应为 0px），导致视口几乎整屏都是空白。
  - 若用户在非贴底态点击底部收起按钮，`pendingBottomCollapseRef` 调用 `requestFocus({ index: 0, before: 20, after: 60 })` 把窗口切到 `[0, 61)`，则 `bottomSpacerCount = 199 - 61 = 138`，下方 `spacerBottom` 反而变成上万像素的大片空白。
- 多回合场景下同样存在该问题：前面已完结折叠回合里的上百条过程项同样被计入 `spacerTop` / `spacerBottom`。

### 1.2 根因二：窗口区间按原始条数切片，导致活跃回合折叠后 DOM 中零 `[data-item-id]` 行、`userMessage` 被裁出窗口且无法向上补页

`desktop/src/components/ChatView.tsx`（第 625–668 行）与 `desktop/src/lib/transcriptGeometry.ts`（第 75–78 行）：

- 当 `win = [140, 200)` 且这 60 条全部落在活跃回合的 `processIndices` 内时，收起该回合后：
  - `userIndex = 0` 不在 `[140, 200)` 内，未挂载；
  - `processIndices` 因 `expanded === false` 全部卸载；
  - `finalReportIndex` 为 `null`（回合仍在运行）；
  - `<TurnProcessFold>` 遵守契约不挂 `data-item-id`。
- 结果是 DOM 中 **`[data-item-id]` 节点数为 0**，`measureTranscript(el)` 返回 `null`，`useTranscriptWindow` 判定未完成布局而暂停收敛，即使用户在空白区向上滚动也永远无法把 `userMessage` 挂载回来。

### 1.3 根因三：条数骤减时窗口更新滞后一帧，且贴底态下 `up` 禁令会把窗口锁死在极小残片；折叠切换也未纳入结构签名

1. **渲染期未同步钳制**：当 `itemCount` 从 200 骤减到 1 时，`useTranscriptWindow` 的 `state` 仍保留上一帧的 `{ start: 140, end: 200 }`，直到下一帧 `rAF` 执行 `recompute("items")` 才更新，首帧仍会闪出错误的 `spacerTop`。
2. **贴底态收缩残片**：在 `desktop/src/lib/transcriptWindow.ts`（第 200–213 行），当 `following === true` 且 `itemCount` 收缩（例如从 197 缩到 97，而原 `start = 95 < 97`）时，`end` 被钳制为 97，窗口变成仅有 2 条的 `[95, 97)`；由于 `2026-12-28` 的防乒乓修复禁止 `input.following === true` 时触发 `up` 翻页，`start` 会永久卡在 95，上方留下 `95 * medianH` 的空白。
3. **布局结构签名与 ResizeObserver 未感知折叠变化**：`ChatView.tsx` 中 `useLayoutEffect` 的 `structureSig`（第 1565 行）和 `useTranscriptScroll` 的 `windowSignature`（第 1005 行）未包含 `manualOverrides`，导致折叠/展开切换时走 `measureTailHeight()` 而非全量 `measureMountedHeights()`，且 `ResizeObserver` 未重新同步挂载行集合。

---

## 2. 总体方案：可见条目投影（Visible-Index Projection）

### 2.1 核心思路

在 `collapsibleTurnProcess === true` 时，将「窗口化、spacer 估算、几何测量、`anchorIds` / `TranscriptPositionIndex`」统一建立在**当前可见条目列表**（`visibleRawIndices`，即排除所有处于折叠态的 `processIndices` 后的原始下标升序序列）的坐标系之上，而在所有接收**原始 `items` 下标**的外部/内部入口（`hostApi.requestFocus`、锚点恢复、底部收起保位）通过 `O(1)` 映射表 `rawToVisible` 转换到可见坐标系。

当 `collapsibleTurnProcess === false`（默认关闭）时，投影恒为 `null`，100% 沿用既有扁平路径，零 DOM 与零行为变化。

### 2.2 核心不变量

1. **零虚假空白**：`spacerTop` 与 `spacerBottom` 仅估算未挂载的**可见**条目高度；已折叠的 `processIndices` 在可见投影中不存在，占用高度恒为 `0px`。
2. **DOM 预算精准作用在真实挂载节点上**：`initialSize (60)` / `pageSize (100)` / `maxMounted (160)` 约束的是真实挂载的可见 `ChatItem` 数量，不再被已折叠的过程项白白消耗。
3. **无零行死锁**：只要会话至少有一条非折叠条目（如 `userMessage`），挂载窗口内必然包含可见的 `[data-item-id]` 行，`userMessage` 不会在收起活跃回合后被裁出窗外并锁死 `measureTranscript`。
4. **首帧零闪烁 + 贴底不残片**：`itemCount` 收缩时，`useTranscriptWindow` 渲染期同步钳制返回窗口；`nextWindow` 在 `following === true` 时保证窗口长度至少为 `min(itemCount, limits.initialSize)`（绝不因 `up` 禁令卡死在几条残片上，也绝不破坏 `<= maxMounted` 防乒乓不变量）。
5. **外部协议兼容**：`windowApiRef.current.requestFocus({ index, before, after })` 仍接收原始 `session.items` 下标（搜索跳转、里程碑跳转、引用跳转调用方无需改动）；若目标正落在已折叠的过程项内，自动展开对应回合并在挂载后完成对位。
6. **既有契约不变**：`<TurnProcessFold>` 外壳及按钮仍绝不输出 `data-item-id`、`data-item-index`、`data-transcript-region`；`DEFAULT_LIMITS`（60 / 100 / 160）不变；`collapsible_turn_process` 开关默认态不变。

---

## 3. 详细设计

### 3.1 纯函数投影：`projectVisibleTranscript`（`desktop/src/lib/turnProcessGroup.ts`）

新增纯函数与类型：

```ts
export interface VisibleTranscriptProjection {
  /** 当前可见（未被折叠隐藏）的原始 `items` 下标，严格升序、无重复。 */
  visibleRawIndices: number[];
  /**
   * 长度等于 `itemCount`：`rawToVisible[rawIndex]` 为该条目在 `visibleRawIndices`
   * 中的位置（`0 .. visibleRawIndices.length - 1`）；若该条目当前被折叠隐藏则返回 `-1`。
   */
  rawToVisible: Int32Array;
}

export function projectVisibleTranscript(
  blocks: readonly TranscriptBlock[],
  manualOverrides: ReadonlyMap<string, boolean>,
  itemCount: number,
): VisibleTranscriptProjection;
```

遍历 `blocks`：
- `standalone`：收录 `block.index`；
- `turn`：
  1. 收录 `block.userIndex`；
  2. 计算 `expanded = manualOverrides.get(block.groupKey) ?? block.isActive`，仅在 `expanded === true` 时按序收录 `block.processIndices`；
  3. 若 `block.finalReportIndex !== null`，收录 `block.finalReportIndex`；
  4. 按序收录 `block.trailingIndices`。

由于 `segmentTurns` 按 `0 .. itemCount - 1` 线性切分，`visibleRawIndices` 天然严格升序且 `O(itemCount)` 完成。

### 3.2 窗口收缩与贴底补齐：`nextWindow`（`desktop/src/lib/transcriptWindow.ts`）

在 `nextWindow` 的非 `focus` 分支中（第 200–202 行）：

```ts
if (following) {
  end = itemCount;
  const minWindow = Math.min(itemCount, limits.initialSize);
  if (end - start < minWindow) {
    start = Math.max(end - minWindow, 0);
  }
}
```

- 当 `following === true` 且因折叠/清理导致 `itemCount` 收缩、`end - start < min(itemCount, initialSize)` 时，同步回拉 `start` 补满至 `min(itemCount, initialSize)`（至多 60 条，`<= maxMounted = 160`）。
- 不翻转 `following`，不触发尾部裁剪，与 `2026-12-28` 防乒乓修复完全兼容。

### 3.3 渲染期同步钳制：`useTranscriptWindow`（`desktop/src/hooks/useTranscriptWindow.ts`）

在 `useTranscriptWindow` 返回 `window` 前，对 `state` 做纯计算同步钳制，避免 `itemCount` 骤减当帧在 `rAF` 运行前渲染出过期的大 `spacerTop` / `spacerBottom`：

```ts
let effectiveWindow: WindowState;
if (state === null) {
  effectiveWindow = {
    start: Math.max(itemCount - initialSize, 0),
    end: itemCount,
    following: true,
  };
} else if (state.start >= itemCount) {
  effectiveWindow = {
    start: Math.max(itemCount - initialSize, 0),
    end: itemCount,
    following: state.following,
  };
} else if (state.end > itemCount) {
  const clampedEnd = itemCount;
  const minWindow = Math.min(itemCount, initialSize);
  const clampedStart = state.following
    ? Math.min(state.start, Math.max(clampedEnd - minWindow, 0))
    : Math.min(state.start, clampedEnd);
  effectiveWindow = {
    start: clampedStart,
    end: clampedEnd,
    following: state.following,
  };
} else {
  effectiveWindow = state;
}
```

同时，当 `itemCount` 变化触发 `useEffect` 中的 `recompute("items")` 时，`nextWindow` 会将状态正式落盘到 `slot` 中。

### 3.4 `ChatView` 接线（`desktop/src/components/ChatView.tsx`）

1. **计算顺序调整**：
   - 将 `overrideState` / `manualOverrides` 和 `blocks`（`useMemo`）的计算移至 `useTranscriptWindow` 之前（它们仅依赖 `items`、`items.length`、`structuralVersion`、`turnActive`、`activeTurnId`、`threadId`、`collapsibleTurnProcess`，不依赖 `win` 或 `scrollApi`）。
   - 计算 `projection = useMemo(() => (blocks ? projectVisibleTranscript(blocks, manualOverrides, items.length) : null), [blocks, manualOverrides, items.length])`，并同步存一份 `projectionRef.current = projection` 供稳定回调读取。
2. **喂给 `useTranscriptWindow` 的坐标系**：
   - `windowItemCount = projection ? projection.visibleRawIndices.length : items.length`
   - `anchorIds`：当 `projection !== null` 时为 `projection.visibleRawIndices.map((i) => items[i]?.id ?? "")`，否则维持 `items.map((it) => it.id ?? "")`。
3. **spacer 计算**：
   - `spacerTop = win.start * medianH`
   - `windowStop = Math.min(win.end, Math.max(windowItemCount - 1, 0))`
   - `bottomSpacerCount = Math.max(0, windowItemCount - 1 - windowStop)`
   - `spacerBottom = bottomSpacerCount * medianH`
   - `useLayoutEffect` 中写入 `spacerTopRef` / `spacerBottomRef` 时使用同样的 `win.start * measured` 与 `bottomSpacerCount * measured`。
4. **结构签名与观察集合同步**：
   - `useTranscriptScroll` 的 `windowSignature` 加入 `manualOverrides`（折叠切换后增量同步 `ResizeObserver` 观察的 `[data-item-id]` 集合）。
   - 布局 `useLayoutEffect` 通过 `lastManualOverridesRef.current !== manualOverrides` 将折叠变更计入 `structureChanged`，触发 `measureMountedHeights()` 再 `planLayout()`。
5. **`GroupedHistoryWindow` 按可见坐标渲染**：
   - 新增 prop `projection: VisibleTranscriptProjection`。
   - `visibleTotal = projection.visibleRawIndices.length`；`stop = Math.min(end, visibleTotal - 1)`；`from = Math.min(start, stop)`。
   - `visible(rawIndex)` 检查 `pos = projection.rawToVisible[rawIndex]` 是否满足 `pos >= 0 && ((pos >= from && pos < stop) || pos === visibleTotal - 1)`。
   - `renderRow(rawIndex)` 将 `index={pos}` 传给 `<LiveTail>`（当 `pos === visibleTotal - 1`）或 `<ChatItem>`（`region="history"`）。
   - 折叠态 `expanded === false` 时，`visibleProcess` 为空，`showFold = visible(userIndex)`，只要该回合的 `userMessage` 在窗口内就会紧随其后渲染折叠条。
6. **原始下标入口映射**：
   - **`hostApi.requestFocus(f)`**：输入 `f.index` 仍是原始 `items` 下标。若 `projectionRef.current !== null`，查 `visIndex = projectionRef.current.rawToVisible[f.index] ?? -1`：
     - `visIndex >= 0`：按 `visIndex` 判断是否在 `[curWin.start, curWin.end)` 内，已在窗内且 DOM 已挂载则直接 `requestRestore` + `planLayout`，否则记录 `pendingJumpRef.current = { rawIndex: f.index, before: f.before, after: f.after }` 并调用 `windowApi.requestFocus({ ...f, index: visIndex })`。
     - `visIndex === -1`（目标正处于折叠过程内）：记录 `pendingJumpRef.current = { rawIndex: f.index, before: f.before, after: f.after }` 并调用 `expandGroupForItem(itemsRef.current[f.index]?.id)`；待下一次 `manualOverrides` 提交使 `visIndex >= 0` 后，由消费 `pendingJumpRef` 的 `useLayoutEffect` 自动开窗并对位。
   - **锚点恢复 `useLayoutEffect`（第 1630 行）**：查到原始 `rawIndex` 后，若 `projection !== null`，查 `visIndex = projection.rawToVisible[rawIndex] ?? -1`；若 `visIndex === -1` 则等待 `anchorRevealedRef` 展开该回合（将 `projection` 加入依赖），待 `visIndex >= 0` 后调用 `requestFocus({ index: visIndex, before, after })`。

---

## 4. 边界条件与交互矩阵

| 场景 | 预期行为 |
|---|---|
| `collapsible_turn_process` 关闭（默认） | `projection === null`，100% 走原扁平路径，零变更 |
| 单活跃回合 200 条过程项，贴底时点顶部或底部收起 | `visibleRawIndices` 立即变为 `[0]`，`win` 首帧钳制为 `[0, 1)`，`spacerTop = 0px`、`spacerBottom = 0px`，`userMessage` + 折叠条紧贴顶部显示，零空白 |
| 收起活跃回合期间，服务端继续流式追加过程项（200 → 250） | `visibleRawIndices` 维持 `[0]`，`spacerTop` / `spacerBottom` 保持 `0px`，折叠条计时与步数正常递增 |
| 收起后再次点顶部展开 | `visibleRawIndices` 恢复为 `[0..249]`，跟随态重新锚定尾部并挂载最新窗口，非跟随态向下补页显示过程 |
| 多回合长会话（前两回合各 100 条已折叠 + 当前活跃回合 80 条），收起活跃回合 | `visibleRawIndices` 从 84 缩至 5，`win` 同步变为 `[0, 5)`，`spacerTop = 0px`，所有回合的用户消息与最终报告完整显示 |
| 超长多回合会话（如 100 回合 = 200 可见行），中间回合展开 150 条后在底部点收起 | `visibleRawIndices` 从 350 缩至 200；若用户消息在窗内直接 `requestRestore`，若仍在窗外通过 `hostApi.requestFocus` 按可见下标开窗对位，上下 spacer 仅反映真实可见行数 |
| 搜索命中 / 锚点 / 引用指向已折叠回合内的过程项 | 自动展开对应回合，展开后映射为有效可见下标并开窗精准对位 |
| 已有防乒乓回归（232+ 条长会话贴底态） | `following === true` 时绝不裁尾、绝不 60fps 振荡 |

---

## 5. 测试与验收计划

1. **纯函数层（`desktop/src/lib/turnProcessGroup.test.ts`）**：
   - `projectVisibleTranscript` 覆盖：空列表、纯 `standalone`、活跃回合展开/手动收起、已完结回合默认收起/手动展开、多回合混合态，验证 `visibleRawIndices` 严格升序及 `rawToVisible` 双向一致（折叠项为 `-1`）。
2. **窗口算法层（`desktop/src/lib/transcriptWindow.test.ts`）**：
   - 新增回归：`following: true` 且 `itemCount` 从 197 收缩到 97（原 `start = 95 < 97`）时，窗口补满至 `[37, 97)`（长度 `initialSize = 60`）且不振荡。
3. **Hook 层（`desktop/src/hooks/useTranscriptWindow.test.tsx`）**：
   - 新增回归：`itemCount` 从 200 骤减到 1 时，**同步首帧**（不等 rAF）返回的 `window` 即为 `{ start: 0, end: 1 }`，不暴露过期 `start: 140`。
4. **组件集成层（`desktop/src/components/ChatView.test.tsx`）**：
   - 复现看板长活跃回合（200 条过程项，`turnActive={true}`，`collapsibleTurnProcess={true}`）：
     - 贴底态点击顶部/底部收起 → 验证 `spacerTop` 与 `spacerBottom` 均为 `0px`，`userMessage` 与 `<TurnProcessFold data-collapsed="true">` 同时在 DOM 中；
     - 收起态下继续追加 20 条过程项 → `spacerTop`/`spacerBottom` 仍为 `0px`；
     - 再次展开 → 恢复挂载尾部过程项；
   - 更新受旧原始下标假设影响的 2 处既有测试（`requestFocus-remounts the turn user message when bottom collapse finds it clipped out of the window` 与 `stays anchored at tail without ping-pong when collapsibleTurnProcess collapses older turns`），使它们在可见投影语义下真正覆盖跨窗口裁剪与防乒乓场景。
5. **CI 门禁**：
   - 在 `yi-agent-rs/` 下跑 `just ci`（含 `desktop-check`：`npx tsc --noEmit` + `npx vitest run`）全绿。
