# 主会话内搜索高亮与视口定位修复设计

- **日期**：2026-12-31
- **影响范围**：`desktop/` 主会话转录区搜索（`Cmd/Ctrl+F`）高亮渲染与滚动定位

## 1. 背景与问题现象

用户在主会话中使用 `Cmd/Ctrl+F` 搜索关键词时，搜索栏（`SearchBar`）能够正确统计并显示命中数量（如 `1 / 12`），也能通过回车或上下箭头切换命中索引，但主会话画面中经常看不到任何高亮显示，表现为「搜到了关键字，但画面里没有高亮」。

## 2. 根因分析

排查 `desktop/src/hooks/useTranscriptSearch.ts`、`desktop/src/lib/searchIndex.ts`、`desktop/src/components/ChatView.tsx`、`desktop/src/components/ReasoningBlock.tsx` 与 `desktop/src/index.css` 后，确认该问题由 4 个叠加缺陷造成：

1. **跳转只对位整条消息顶部，从未把目标 `<mark>` 滚动进视口（主因）**
   - `ChatView.tsx` 中 `hostApi.requestFocus`（L1376-1396）与 `pendingJumpRef` 的 `useLayoutEffect`（L1410-1429）仅执行 `requestRestore({ itemId: target.id, offset: FOCUS_JUMP_OFFSET_PX }, { clamp: true })`，把 `[data-item-id]` 行的顶边固定对到视口顶部 +12px。
   - `activeHit` 的 `useEffect`（L1500-1517）只给 `marks[activeHit.offset]` 打 `data-search-active="true"`，没有任何把目标 `<mark>` 滚进视口的逻辑。
   - 此外，`useTranscriptSearch.ts` 的 `step()` / `rescan()` / `reselect()` 中 `reveal(index)`（触发 `onJump` -> `hostApi.requestFocus`）同步调用在 `setActive(index)` 引发的重新渲染之前，且同一条消息内多个命中切换时 `hit.index` 不变，视口一直被锁在消息最顶端。
   - **后果**：只要命中的 `agentMessage` 较长（超过一屏）且关键词落在中后段，画面就只停在消息开头，完全看不到被高亮的 `<mark>`；按 Enter / ↑ / ↓ 在同条消息内切换命中时画面一动不动。

2. **`reasoning` / `thinking` 思考块与普通文本 `notice` 被数据层索引计入命中，但渲染层完全未接入高亮**
   - `searchIndex.ts` 通过 `itemText(item)` 对 `agentMessage`、`userMessage`、`reasoning`、`thinking`、普通 `notice` 均收集 `SearchHit` 并计入 `SearchBar` 的 `total`。
   - 但 `ChatView.tsx` 中：
     - 普通 `notice`（L213-224）直接输出 `{item.text}`，未套 `HighlightText`；
     - `reasoning` / `thinking`（L226-229）渲染 `<ReasoningBlock text={text} ... />`，既未传 `query` 渲染 `HighlightText`，也不会在被 `activeHit` 命中时自动展开（折叠态只显示最后 3 行纯文本预览，既无 `<mark>` 也看不到折叠部分）。
   - **后果**：命中思考块或 notice 时，搜索栏计数正常，跳过去后画面上完全没有高亮，思考块甚至保持折叠不可见。

3. **`marks[activeHit.offset]` 对 Markdown / KaTeX 渲染差异无兜底，越界时静默无高亮**
   - `searchIndex.ts` 在源文本上计数 `offset`，而 `rehypeSearchMark.ts` 在解析后的 HAST 文本节点上插入 `mark.search-hit`（跳过 `.katex` / `<math>`，且 Markdown 语法字符或跨行内元素边界会导致 DOM 中 `<mark>` 数量少于源文本命中数）。
   - `ChatView.tsx` L1513-1514 直接索引 `marks[activeHit.offset]`，越界时既无 `data-search-active` 高亮，也没有可定位的 DOM 目标。

4. **视觉对比度与提交时序细节**
   - 用户消息气泡是蓝底白字（`bg-blue-600 text-white`），现有 `mark.search-hit` 的 `rgb(245 158 11 / 0.35)` 在深蓝底上融合度高、辨识度偏弱。
   - `activeHit` 打标放在被动 `useEffect`（绘制后）而非 `useLayoutEffect`（绘制前），展开思考块或切窗口后容易闪一帧未高亮/未对位的画面。

## 3. 设计目标与非目标

### 目标
- 任意命中（无论在短消息、超长 Markdown 消息中后段、同一条消息的多个命中、折叠回合过程项、思考块 `reasoning`/`thinking`、普通文本 `notice`）被激活时，都能在画面可视区域内清晰看到高亮。
- 严格遵守 `TranscriptScrollCoordinator` 的**单一位置写入者原则**：所有滚动定位均通过 `requestRestore` + `planLayout` 执行，绝不直接改 `scrollTop` 或调用 `scrollIntoView()`，不与流式跟随、窗口化、阅读锚点补偿冲突。
- 保持 `HistoryWindow` 与 `ChatItem` 的 `memo` 性能：未开启搜索时零额外开销；切换 `activeHit` 时不引发全量历史消息重渲染。

### 非目标
- 不改变 `searchIndex.ts` 的数据层全量扫描模型（继续覆盖未挂载历史，不退化为仅扫 DOM）。
- 不改造 `ToolCallRow` 工具调用卡的内部搜索（`itemText` 本身不索引 `toolCall`）。
- 不修改 `useInThreadSearch.ts` 的防抖时长或快捷键编排。

## 4. 详细设计

### 4.1 命中节点解析与视口偏移计算（新增 `desktop/src/lib/searchViewport.ts`）

将 DOM `<mark>` 解析和视口偏移数学逻辑抽离为纯函数，便于单测全覆盖：

1. **`resolveActiveSearchMark(row: HTMLElement, offset: number, selector = "mark.search-hit"): HTMLElement | null`**
   - 扫描 `row.querySelectorAll<HTMLElement>(selector)`。
   - 若 `marks.length === 0`，返回 `null`。
   - 若 `offset >= 0 && offset < marks.length`，返回 `marks[offset]`。
   - 若 `offset >= marks.length`（Markdown 语法字符 / KaTeX 跳过导致 DOM 中 `<mark>` 少于源文本计数），安全回退到 `marks[marks.length - 1]`；若 `offset < 0`，回退到 `marks[0]`。

2. **`computeMarkRestoreOffset(params): number | null`**
   - 入参：
     ```ts
     export interface MarkViewportParams {
       markTop: number;
       markBottom: number;
       rowTop: number;
       viewportTop: number;
       viewportHeight: number;
       /** 视口上下安全留白（px），默认 24。 */
       marginPx?: number;
       /** 需要滚动时，把 mark 顶边落到视口高度的比例（0..1），默认 0.35。 */
       targetRatio?: number;
     }
     ```
   - 行为：
     - 若 `viewportHeight <= 0`，返回 `null`。
     - 计算安全留白 `margin = Math.min(marginPx, Math.floor(viewportHeight / 4))`。
     - 计算 `mark` 相对视口顶边的位置：`relTop = markTop - viewportTop`，`relBottom = markBottom - viewportTop`，`markHeight = Math.max(0, markBottom - markTop)`。
     - **已在安全区内判定**：
       - 若 `relTop >= margin && relBottom <= viewportHeight - margin`，说明 `<mark>` 已完整落在视口可视安全区内，返回 `null`（不触发无谓滚屏抖动）。
       - 若单个 `<mark>` 高度本身超过安全区（`markHeight > viewportHeight - 2 * margin`），只要 `relTop >= margin && relTop <= viewportHeight - margin` 即视为已可见，返回 `null`。
     - **需要滚动时计算 `TranscriptScrollCoordinator` 的 `offset`**：
       - 目标 `<mark>` 顶边在视口中的理想位置：
         ```ts
         const maxTargetTop = Math.max(margin, viewportHeight - markHeight - margin);
         const targetMarkViewportTop = Math.min(
           maxTargetTop,
           Math.max(margin, Math.round(viewportHeight * targetRatio)),
         );
         ```
       - `<mark>` 相对所属 `[data-item-id]` 行顶边的垂直距离：`markRelTop = markTop - rowTop`。
       - 根据 `TranscriptScrollCoordinator.planLayout` 公式 `desired = target.top - offset`：要让 `mark` 顶边落在视口 `targetMarkViewportTop` 处，行顶边相对视口顶边的偏移应为：
         ```ts
         return targetMarkViewportTop - markRelTop;
         ```
       - 注：当长消息中 `<mark>` 远在行顶下方时，`offset` 为负值是**合法且期望的**。`planLayout` 在 `clamp: true` 下会算出 `clamp(rowTop - offset, 0, maxTop) = clamp(markContentTop - targetMarkViewportTop, 0, maxTop)`，同时把 `readingAnchorBaseTop = rowTop` 记下，后续流式增量补偿只看 `currTop - baseTop` 差值，完全兼容负 `offset`。

### 4.2 `ChatView.tsx`：同步打标 + `<mark>` 级视口对位

将 `ChatView.tsx` 中原有的 `activeHit` 被动 `useEffect`（L1500-1517）升级为 `useLayoutEffect`，统一负责高亮打标与 `<mark>` 视口对位：

1. **属性清理与打标**
   - 清理滚动容器内所有旧的 `[data-search-active]` 和 `[data-search-active-row]`。
   - 若 `!activeHit`，重置 `alignedHitKeyRef.current = null` 后返回。
   - 用 `findMountedItem(el, activeHit.itemId)` 找到对应 `[data-item-id]` 行；未找到（尚未挂载或仍在折叠回合中等待展开）则直接返回，等待 `win.start`/`win.end`/`manualOverrides` 变更后重跑。
   - 调用 `resolveActiveSearchMark(row, activeHit.offset, SEARCH_HIT_SELECTOR)`：
     - 若找到目标 `mark`，设置 `mark.setAttribute("data-search-active", "true")`；
     - 若 `mark === null`（例如仅匹配了 Markdown 语法符号或 redacted 思考块），设置 `row.setAttribute("data-search-active-row", "true")` 作为行级高亮兜底。

2. **去重且不抢夺用户滚动的对位逻辑**
   - 构造命中键：`const hitKey = `${threadId ?? ""}:${activeHit.itemId}:${activeHit.offset}` `。
   - 若 `alignedHitKeyRef.current === hitKey`，只完成打标（应对 `query` 或窗口微调导致的 DOM 重建），不再重复滚动，避免把用户手动滚走的视口拽回去。
   - 若尚未对该 `hitKey` 对位：
     - 标记 `alignedHitKeyRef.current = hitKey`。
     - 若存在目标 `mark`：读取 `el.getBoundingClientRect()`、`row.getBoundingClientRect()`、`mark.getBoundingClientRect()`，调用 `computeMarkRestoreOffset(...)`：
       - 若返回非 `null` 的 `offset`，执行：
         ```ts
         releaseFollow();
         requestRestore({ itemId: activeHit.itemId, offset }, { clamp: true });
         planLayout();
         ```
     - 若 `mark === null`（行级兜底）：若行顶不在视口安全区内，复用 `FOCUS_JUMP_OFFSET_PX` 做一次行顶对位。

3. **与 `hostApi.requestFocus` / `pendingJumpRef` 的分工**
   - `hostApi.requestFocus` 与 `pendingJumpRef` 继续负责把**未挂载**或**位于折叠回合内**的目标行拉进窗口（`windowApi.requestFocus` / `expandGroupForItem`），并在行刚挂载时做一次行级初定位。
   - 当目标行已经在 DOM 中且 `activeHit` 更新（含同一条长消息内按 Enter / ↑ / ↓ 切换 `offset`、以及 `ReasoningBlock` 展开后出现 `<mark>`）时，上述 `useLayoutEffect` 在同一提交的绘制前把具体 `<mark>` 精确送入视口可见区。

### 4.3 `ReasoningBlock` 接入高亮与命中自动展开

1. **新增可选 Props**
   - `query?: string`（默认 `""`）
   - `searchRevealKey?: string | null`（默认 `null`）

2. **渲染期同步自动展开（零闪帧、可手动收起）**
   - 在 `ReasoningBlock` 内新增 state：`const [lastRevealKey, setLastRevealKey] = useState<string | null>(null)`。
   - 在渲染期沿用该文件既有 `prevStreaming` 模式：
     ```ts
     if (searchRevealKey && searchRevealKey !== lastRevealKey) {
       setLastRevealKey(searchRevealKey);
       if (!expanded) setExpanded(true);
     }
     ```
   - **效果**：
     - 当 `activeHit` 切到某条 `reasoning`/`thinking` 项时，同一次 React 提交里 `expanded` 即变为 `true`，展开后的全文与 `<mark.search-hit>` 同步挂载进 DOM，`ChatView` 的 `useLayoutEffect` 当帧即可找到 `<mark>` 并完成打标与对位，无二次闪动。
     - 用户随后手动点击思考块标题收起时，`searchRevealKey` 未变化（等于 `lastRevealKey`），不会被反复顶开；直到用户切到下一个命中（`offset` 或 `itemId` 变了，新 `searchRevealKey` 传入）才会再次自动展开。

3. **全文与静态预览高亮**
   - 展开态正文（`!redacted && text !== ""`）：
     ```tsx
     <HighlightText text={text} query={query} />
     ```
   - 折叠态 3 行预览（`previewViewport` 中 `!isLastActiveRow` 的静态行，即流式已结束的历史预览与非末行）：
     ```tsx
     <HighlightText text={row.text} query={query} />
     ```
   - 正在逐字动画的末行（`isLastActiveRow === true`）保持原有 `.cot-char-pop` 切片渲染，避免流式动效中断；`query === ""` 时 `HighlightText` 直接返回原字符串，零 DOM 节点开销。

4. **`ChatView` 透传与 `memo` 保守更新**
   - 在 `ChatView` 中，计算针对思考块的揭示目标：
     ```ts
     const activeReasoningReveal = useMemo(() => {
       if (!activeHit) return null;
       const target = items.find((it) => it.id === activeHit.itemId);
       if (!target || (target.type !== "reasoning" && target.type !== "thinking")) {
         return null;
       }
       return {
         itemId: activeHit.itemId,
         key: `${threadId ?? ""}:${activeHit.itemId}:${activeHit.offset}`,
       };
     }, [activeHit, items, items.length, threadId]);
     ```
   - `ChatItem` 新增可选 prop `searchRevealKey?: string | null`，并纳入其 `memo` comparator（`prev.searchRevealKey === next.searchRevealKey`）。
   - `HistoryWindow`、`GroupedHistoryWindow`、`LiveTail` 接收可选 prop `activeReasoningReveal?: { itemId: string; key: string } | null`：
     - 仅当 `activeReasoningReveal && it.id === activeReasoningReveal.itemId` 时向该 `ChatItem` 传入 `searchRevealKey={activeReasoningReveal.key}`，其余全部传 `null`。
     - `HistoryWindow` 的 `memo` comparator 比较 `prev.activeReasoningReveal?.itemId === next.activeReasoningReveal?.itemId && prev.activeReasoningReveal?.key === next.activeReasoningReveal?.key`。
     - 当 `activeHit` 落在 `agentMessage` / `userMessage` / `notice` 时，`activeReasoningReveal` 恒为 `null`，**`HistoryWindow` 完全不重渲染**；即使命中思考块，也只有那 1 条 `ChatItem` 重渲染。

### 4.4 普通文本 `notice` 接入高亮

- `ChatView.tsx` L213-224 普通文本 `notice` 胶囊内将 `{item.text}` 替换为 `<HighlightText text={item.text} query={query} />`。

### 4.5 高亮对比度与行级兜底样式（`desktop/src/index.css`）

- 在用户蓝底消息气泡容器上添加标识属性 `data-user-bubble="true"`（`ChatView.tsx` L249）。
- 在 `desktop/src/index.css` 补充：
  ```css
  [data-user-bubble="true"] mark.search-hit {
    background-color: rgb(251 191 36 / 0.55);
    color: #1c1917;
  }

  [data-user-bubble="true"] mark.search-hit[data-search-active="true"] {
    background-color: rgb(253 224 71 / 0.95);
    color: #1c1917;
    outline: 1.5px solid #fef08a;
  }

  [data-search-active-row="true"] {
    outline: 1.5px solid rgb(245 158 11 / 0.75);
    outline-offset: 2px;
    border-radius: 6px;
  }
  ```

## 5. 边界条件与回归防护

1. **滚动单写入者**：全程只经 `releaseFollow()` -> `requestRestore(..., { clamp: true })` -> `planLayout()` 写 `scrollTop`，不破坏 `useTranscriptScroll` 的回声过滤和阅读锚点基线。
2. **长消息内多次切换命中**：`activeHit` 变为同 `itemId` 的新 `offset` 时，`hitKey` 变化，驱动 `computeMarkRestoreOffset` 将新的 `<mark>` 送入视口，不再卡死在消息顶部。
3. **用户手动滚动后不被拽回**：同一 `hitKey` 只执行一次视口对位；后续流式增量或窗口微调只重打 `data-search-active`，不再重置滚动位置。
4. **用户手动收起思考块后不被顶开**：`ReasoningBlock` 按 `searchRevealKey` 去重，同一命中只自动展开一次。
5. **切换会话**：`threadId` 包含在 `hitKey` 中，且关闭搜索时 `activeHit` 变为 `null`，`alignedHitKeyRef` 自动清零，无跨会话污染。
6. **测试环境（jsdom）兼容**：jsdom 下 `getBoundingClientRect()` 默认全 0、`clientHeight === 0`，`computeMarkRestoreOffset` 在 `viewportHeight <= 0` 时直接返回 `null`，不触发无效滚动，兼容现有全部单测。

## 6. 验证计划

1. **单元测试（Vitest）**
   - `desktop/src/lib/searchViewport.test.ts`：覆盖 `resolveActiveSearchMark`（正常索引、越界回退、空列表）与 `computeMarkRestoreOffset`（视口内不滚、视口下方长消息中后段滚入并返回负 offset、视口上方滚入、超高 mark 处理、零高度视口返回 null）。
   - `desktop/src/components/ReasoningBlock.test.tsx`：覆盖展开态与静态预览态高亮 `<mark.search-hit>`、`searchRevealKey` 自动展开、手动收起后不反弹、新 `searchRevealKey` 再次展开、`query === ""` 无 mark。
   - `desktop/src/components/ChatView.searchHighlight.test.tsx`：覆盖：
     - 长消息内多个命中切换时，通过滚动协调器将对应 `<mark>` 滚入视口并更新 `data-search-active`；
     - 普通 `notice` 文本渲染 `<mark.search-hit>`；
     - 思考块命中时自动展开、高亮并打 `data-search-active`；
     - `offset` 越界时回退到最后一个 `<mark>`；无 `<mark>` 时打 `data-search-active-row="true"`。
2. **全量前端测试与构建检查**
   - `cd desktop && npx vitest run`
   - `cd desktop && npm run typecheck`（或 `npx tsc --noEmit`）
   - `cd desktop && npm run build`
