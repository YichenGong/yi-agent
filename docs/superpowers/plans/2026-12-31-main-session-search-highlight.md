# 主会话内搜索高亮与视口定位修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复主会话内搜索（`Cmd/Ctrl+F`）能搜到关键字但画面中看不到高亮的问题：将具体 `<mark.search-hit>` 精确滚动进视口可视区，补齐 `reasoning`/`thinking` 思考块与普通 `notice` 的高亮渲染及思考块命中自动展开，补充 `offset` 越界与无 `<mark>` 兜底，并优化用户蓝底气泡的高亮对比度。

**Architecture:**
- 新增纯函数模块 `desktop/src/lib/searchViewport.ts` 处理 `<mark>` 节点解析（含越界回退）与视口偏移计算（返回 `TranscriptScrollCoordinator.requestRestore` 所需的 `offset`，兼容负偏移）。
- `ReasoningBlock` 新增 `query` 与 `searchRevealKey`，采用渲染期状态调整模式（与既有 `prevStreaming` 一致）实现同帧同步展开与 `<HighlightText>` 高亮，无闪烁且允许用户手动收起。
- `ChatView` 将 `activeHit` 打标升级为 `useLayoutEffect`，统一做旧标清理、`<mark>` 激活打标 / 行级兜底打标，并严格经由 `releaseFollow()` -> `requestRestore(..., { clamp: true })` -> `planLayout()` 单一写入路径将 `<mark>` 送入视口可见区。

**Tech Stack:** React 19, TypeScript, Vitest, @testing-library/react, jsdom, Tailwind CSS / CSS。

**Spec:** [主会话内搜索高亮与视口定位修复设计](../specs/2026-12-31-main-session-search-highlight-design.md)

---

### 文件变更清单

| 操作 | 文件路径 | 职责 |
|---|---|---|
| Create | `desktop/src/lib/searchViewport.ts` | 纯函数：`resolveActiveSearchMark`、`computeMarkRestoreOffset` |
| Create | `desktop/src/lib/searchViewport.test.ts` | `searchViewport` 全分支单元测试 |
| Modify | `desktop/src/components/ReasoningBlock.tsx` | 接入 `query` 高亮（展开态与静态预览）及 `searchRevealKey` 自动展开 |
| Modify | `desktop/src/components/ReasoningBlock.test.tsx` | 新增高亮与自动展开/手动收起单测 |
| Modify | `desktop/src/components/ChatView.tsx` | `notice` 接入 `HighlightText`、`activeReasoningReveal` 透传、用户气泡 `data-user-bubble`、`activeHit` `useLayoutEffect` 同步打标与 `<mark>` 级视口对位 |
| Modify | `desktop/src/index.css` | 蓝底用户气泡 `mark.search-hit` 对比度优化与 `[data-search-active-row="true"]` 兜底样式 |
| Create | `desktop/src/components/ChatView.searchHighlight.test.tsx` | 端到端组件集成测试：长消息内多命中对位、思考块自动展开、notice 高亮、越界与行级兜底 |

---

### Task 1: 实现 `searchViewport` 纯函数模块与单测

**Files:**
- Create: `desktop/src/lib/searchViewport.ts`
- Create: `desktop/src/lib/searchViewport.test.ts`

- [ ] **Step 1: 编写失败单测 `desktop/src/lib/searchViewport.test.ts`**

```ts
/** @vitest-environment jsdom */
import { describe, it, expect } from "vitest";
import { computeMarkRestoreOffset, resolveActiveSearchMark } from "./searchViewport";

describe("resolveActiveSearchMark", () => {
  it("返回行内第 offset 个 mark", () => {
    const row = document.createElement("div");
    row.innerHTML =
      '<mark class="search-hit">a</mark><span>mid</span><mark class="search-hit">b</mark>';
    const first = resolveActiveSearchMark(row, 0);
    const second = resolveActiveSearchMark(row, 1);
    expect(first?.textContent).toBe("a");
    expect(second?.textContent).toBe("b");
  });

  it("offset 越界时安全回退到最后一个 mark", () => {
    const row = document.createElement("div");
    row.innerHTML =
      '<mark class="search-hit">a</mark><mark class="search-hit">b</mark>';
    expect(resolveActiveSearchMark(row, 5)?.textContent).toBe("b");
    expect(resolveActiveSearchMark(row, -2)?.textContent).toBe("a");
  });

  it("行内没有任何 mark 时返回 null", () => {
    const row = document.createElement("div");
    row.textContent = "plain text";
    expect(resolveActiveSearchMark(row, 0)).toBeNull();
  });
});

describe("computeMarkRestoreOffset", () => {
  it("视口高度为 0（如 jsdom 默认几何）时返回 null", () => {
    expect(
      computeMarkRestoreOffset({
        markTop: 0,
        markBottom: 0,
        rowTop: 0,
        viewportTop: 0,
        viewportHeight: 0,
      }),
    ).toBeNull();
  });

  it("mark 已完整落在视口安全区内时返回 null（不触发无谓滚屏）", () => {
    expect(
      computeMarkRestoreOffset({
        markTop: 200,
        markBottom: 220,
        rowTop: 100,
        viewportTop: 100,
        viewportHeight: 600,
      }),
    ).toBeNull();
  });

  it("长消息中后段 mark 落在视口下方时返回负 offset，把 mark 送入视口约 35% 处", () => {
    // 视口 [100, 700]（高 600），目标 mark 顶边在视口内期望落到 round(600 * 0.35) = 210。
    // mark 距行顶 markRelTop = 1500 - 112 = 1388。
    // 期望 offset = 210 - 1388 = -1178。
    const offset = computeMarkRestoreOffset({
      markTop: 1500,
      markBottom: 1520,
      rowTop: 112,
      viewportTop: 100,
      viewportHeight: 600,
    });
    expect(offset).toBe(210 - (1500 - 112));
  });

  it("mark 落在视口上方时返回合适的 offset 将其滚回视口内", () => {
    // 视口 [100, 700]（高 600），mark 在视口上方 y = 40，row 在 y = -200。
    // markRelTop = 40 - (-200) = 240，targetMarkViewportTop = 210 => offset = -30。
    const offset = computeMarkRestoreOffset({
      markTop: 40,
      markBottom: 60,
      rowTop: -200,
      viewportTop: 100,
      viewportHeight: 600,
    });
    expect(offset).toBe(210 - 240);
  });

  it("超高 mark 的顶边已在视口安全区内时返回 null", () => {
    expect(
      computeMarkRestoreOffset({
        markTop: 140,
        markBottom: 900,
        rowTop: 100,
        viewportTop: 100,
        viewportHeight: 400,
      }),
    ).toBeNull();
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/searchViewport.test.ts`
Expected: FAIL，提示找不到 `./searchViewport`。

- [ ] **Step 3: 编写实现 `desktop/src/lib/searchViewport.ts`**

```ts
/**
 * 会话内搜索命中节点解析与视口对位偏移计算。
 *
 * 所有滚动仍由 `TranscriptScrollCoordinator`（`requestRestore` -> `planLayout`）
 * 单一路径写入；本模块只提供纯计算，不直接触碰 `scrollTop`。
 */

/** 搜索命中对位时视口上下的默认安全留白（px）。 */
export const SEARCH_VIEWPORT_MARGIN_PX = 24;

/** 需要滚动时，默认把命中 `<mark>` 顶边摆到视口高度的 35% 处。 */
export const SEARCH_VIEWPORT_TARGET_RATIO = 0.35;

export interface MarkViewportParams {
  markTop: number;
  markBottom: number;
  rowTop: number;
  viewportTop: number;
  viewportHeight: number;
  /** 视口上下安全留白（px），默认 24。 */
  marginPx?: number;
  /** 需要滚动时，mark 顶边落到视口高度的比例（0..1），默认 0.35。 */
  targetRatio?: number;
}

/**
 * 在已挂载的消息行内查找当前命中的 `<mark>`。
 *
 * 数据层按源文本计数 `offset`，而 Markdown / KaTeX 渲染后的 DOM `<mark>`
 * 数量可能少于源文本命中数；越界时安全回退到末个/首个 `<mark>`，避免静默无高亮。
 */
export function resolveActiveSearchMark(
  row: HTMLElement,
  offset: number,
  selector = "mark.search-hit",
): HTMLElement | null {
  const marks = row.querySelectorAll<HTMLElement>(selector);
  if (marks.length === 0) return null;
  if (offset < 0) return marks[0] ?? null;
  if (offset >= marks.length) return marks[marks.length - 1] ?? null;
  return marks[offset] ?? null;
}

/**
 * 计算把目标 `<mark>` 送入视口安全区所需的 `ViewAnchor.offset`。
 *
 * - 返回 `null`：视口未布局（height <= 0）或 `<mark>` 已在安全可视区内，无需滚动。
 * - 返回 `number`：传给 `requestRestore({ itemId, offset }, { clamp: true })`。
 *   因为 `planLayout` 计算 `desired = rowTop - offset`，当长消息内 `<mark>` 远在行顶
 *   下方时返回负值是合法且期望的，最终会把 `<mark>` 顶边对到视口 `targetMarkViewportTop`。
 */
export function computeMarkRestoreOffset({
  markTop,
  markBottom,
  rowTop,
  viewportTop,
  viewportHeight,
  marginPx = SEARCH_VIEWPORT_MARGIN_PX,
  targetRatio = SEARCH_VIEWPORT_TARGET_RATIO,
}: MarkViewportParams): number | null {
  if (viewportHeight <= 0) return null;

  const margin = Math.min(marginPx, Math.floor(viewportHeight / 4));
  const relTop = markTop - viewportTop;
  const relBottom = markBottom - viewportTop;
  const markHeight = Math.max(0, markBottom - markTop);
  const safeHeight = Math.max(0, viewportHeight - 2 * margin);

  if (markHeight > safeHeight) {
    if (relTop >= margin && relTop <= viewportHeight - margin) {
      return null;
    }
  } else if (relTop >= margin && relBottom <= viewportHeight - margin) {
    return null;
  }

  const maxTargetTop = Math.max(margin, viewportHeight - markHeight - margin);
  const targetMarkViewportTop = Math.min(
    maxTargetTop,
    Math.max(margin, Math.round(viewportHeight * targetRatio)),
  );
  const markRelTop = markTop - rowTop;
  return targetMarkViewportTop - markRelTop;
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/lib/searchViewport.test.ts`
Expected: PASS (8 tests passed)。

- [ ] **Step 5: 提交 Task 1**

```bash
git add desktop/src/lib/searchViewport.ts desktop/src/lib/searchViewport.test.ts
git commit -m "feat(desktop): add searchViewport helpers for active mark resolution and offset"
```

---

### Task 2: `ReasoningBlock` 接入 `query` 高亮与 `searchRevealKey` 自动展开

**Files:**
- Modify: `desktop/src/components/ReasoningBlock.tsx`
- Modify: `desktop/src/components/ReasoningBlock.test.tsx`

- [ ] **Step 1: 在 `desktop/src/components/ReasoningBlock.test.tsx` 末尾新增失败单测**

先读取 `desktop/src/components/ReasoningBlock.test.tsx` 末尾确认现有导入与 `describe` 结构，然后追加以下用例：

```tsx
describe("ReasoningBlock 搜索高亮与命中自动展开", () => {
  it("折叠态静态预览与展开态全文均按 query 渲染 mark.search-hit", () => {
    const { container } = render(
      <ReasoningBlock text="先检查 needle 关键词，再验证结果" query="needle" />,
    );
    // 折叠态 3 行静态预览包含高亮
    const previewMarks = container.querySelectorAll("mark.search-hit");
    expect(previewMarks.length).toBe(1);
    expect(previewMarks[0]?.textContent).toBe("needle");

    // 展开态全文同样包含高亮
    fireEvent.click(container.querySelector("button")!);
    const expandedMarks = container.querySelectorAll("mark.search-hit");
    expect(expandedMarks.length).toBe(1);
    expect(expandedMarks[0]?.textContent).toBe("needle");
  });

  it("searchRevealKey 变化时自动展开，允许用户手动收起且不反弹", () => {
    const { container, rerender } = render(
      <ReasoningBlock
        text={"第一行\n第二行\n第三行\n第四行含 needle"}
        query="needle"
        searchRevealKey={null}
      />,
    );
    const btn = container.querySelector("button")!;
    expect(btn.getAttribute("aria-expanded")).toBe("false");

    // 命中指向本思考块 -> 同步自动展开
    rerender(
      <ReasoningBlock
        text={"第一行\n第二行\n第三行\n第四行含 needle"}
        query="needle"
        searchRevealKey="t1:r1:0"
      />,
    );
    expect(btn.getAttribute("aria-expanded")).toBe("true");
    expect(container.querySelectorAll("mark.search-hit").length).toBe(1);

    // 用户手动收起后，同 key 重渲染不会被再次顶开
    fireEvent.click(btn);
    expect(btn.getAttribute("aria-expanded")).toBe("false");
    rerender(
      <ReasoningBlock
        text={"第一行\n第二行\n第三行\n第四行含 needle"}
        query="needle"
        searchRevealKey="t1:r1:0"
      />,
    );
    expect(btn.getAttribute("aria-expanded")).toBe("false");

    // 切到下一个命中（新 key）-> 再次自动展开
    rerender(
      <ReasoningBlock
        text={"第一行\n第二行\n第三行\n第四行含 needle"}
        query="needle"
        searchRevealKey="t1:r1:1"
      />,
    );
    expect(btn.getAttribute("aria-expanded")).toBe("true");
  });

  it("query 为空时不渲染任何 mark", () => {
    const { container } = render(
      <ReasoningBlock text="包含 needle 的思考" query="" />,
    );
    expect(container.querySelectorAll("mark.search-hit").length).toBe(0);
  });
});
```

- [ ] **Step 2: 运行测试确认新用例失败**

Run: `cd desktop && npx vitest run src/components/ReasoningBlock.test.tsx`
Expected: FAIL（`ReasoningBlock` 尚未接收 `query` / `searchRevealKey`）。

- [ ] **Step 3: 修改 `desktop/src/components/ReasoningBlock.tsx`**

1. 导入 `HighlightText`：
   ```ts
   import { HighlightText } from "./HighlightText";
   ```
2. 扩展 props：
   ```tsx
   export function ReasoningBlock({
     text,
     redacted = false,
     streaming = false,
     query = "",
     searchRevealKey = null,
   }: {
     text: string;
     redacted?: boolean;
     streaming?: boolean;
     /** 会话内搜索关键词；非空时在静态预览与展开全文中高亮匹配片段。 */
     query?: string;
     /** 当前搜索命中落在本思考块时的唯一键；每次变化自动展开一次，不阻止用户随后收起。 */
     searchRevealKey?: string | null;
   })
   ```
3. 在 `const [expanded, setExpanded] = useState(false);` 下方加入渲染期同步展开逻辑（与 L66 的 `prevStreaming` 同款模式）：
   ```tsx
   const [lastRevealKey, setLastRevealKey] = useState<string | null>(null);
   if (searchRevealKey && searchRevealKey !== lastRevealKey) {
     setLastRevealKey(searchRevealKey);
     if (!expanded) setExpanded(true);
   }
   ```
4. 折叠态静态预览行（`!isLastActiveRow` 分支，约 L287-296）渲染 `<HighlightText text={row.text} query={query} />`：
   ```tsx
   if (!isLastActiveRow) {
     return (
       <span
         key={row.startChar}
         className="block truncate whitespace-nowrap"
         style={{ height: "1lh" }}
       >
         <HighlightText text={row.text} query={query} />
       </span>
     );
   }
   ```
5. 展开态正文（约 L352-360）渲染 `<HighlightText text={text} query={query} />`：
   ```tsx
   {expanded && (
     <div className="mt-1 whitespace-pre-wrap break-words [overflow-wrap:anywhere]">
       {redacted ? (
         t("tool.reasoning.redacted")
       ) : text !== "" ? (
         <HighlightText text={text} query={query} />
       ) : (
         t("tool.reasoning.empty")
       )}
     </div>
   )}
   ```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/components/ReasoningBlock.test.tsx`
Expected: PASS（原有 + 新增用例全部通过）。

- [ ] **Step 5: 提交 Task 2**

```bash
git add desktop/src/components/ReasoningBlock.tsx desktop/src/components/ReasoningBlock.test.tsx
git commit -m "feat(desktop): highlight search hits and auto-expand active ReasoningBlock"
```

---

### Task 3: `ChatView.tsx` 接入 `notice` 高亮、思考块透传与 `<mark>` 级视口对位

**Files:**
- Modify: `desktop/src/components/ChatView.tsx`

- [ ] **Step 1: 导入 `HighlightText` 与 `searchViewport` 工具函数**

在 `desktop/src/components/ChatView.tsx` 顶部 import 区添加：
```ts
import { HighlightText } from "./HighlightText";
import { computeMarkRestoreOffset, resolveActiveSearchMark } from "../lib/searchViewport";
```

- [ ] **Step 2: 更新 `ChatItem`（普通 `notice`、`reasoning`/`thinking`、用户气泡标记与 `memo` comparator）**

1. `ChatItem` props 增加 `searchRevealKey = null`（类型 `searchRevealKey?: string | null`）。
2. 普通文本 `notice`（约 L213-224）：
   ```tsx
   return (
     <div
       data-testid="notice"
       className={
         item.level === "Warn"
           ? "my-1 max-w-full self-center rounded-md bg-amber-500/10 px-3 py-1 text-xs break-words text-amber-300"
           : "my-1 max-w-full self-center rounded-md bg-raised/60 px-3 py-1 text-xs break-words text-fg-muted"
       }
     >
       <HighlightText text={item.text} query={query} />
     </div>
   );
   ```
3. `reasoning` / `thinking`（约 L226-229）：
   ```tsx
   case "reasoning":
     return (
       <ReasoningBlock
         text={text}
         streaming={streaming}
         query={query}
         searchRevealKey={searchRevealKey}
       />
     );
   case "thinking":
     return (
       <ReasoningBlock
         text={text}
         redacted={item.redacted}
         streaming={streaming}
         query={query}
         searchRevealKey={searchRevealKey}
       />
     );
   ```
4. 用户消息气泡（约 L249）添加 `data-user-bubble="true"`：
   ```tsx
   <div
     data-user-bubble="true"
     className="my-1 min-w-0 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap break-words [overflow-wrap:anywhere] text-white"
   >
   ```
5. `ChatItem` 的 `memo` comparator（约 L329-349）新增：
   ```ts
   prev.searchRevealKey === next.searchRevealKey &&
   ```

- [ ] **Step 3: 在 `LiveTail`、`HistoryWindow`、`GroupedHistoryWindow` 与 `ChatView` 中透传 `activeReasoningReveal`**

1. 定义内部辅助类型：
   ```ts
   type ActiveReasoningReveal = { itemId: string; key: string } | null;
   ```
2. `LiveTail` 接收 `activeReasoningReveal?: ActiveReasoningReveal`，传给 `ChatItem`：
   ```tsx
   searchRevealKey={
     activeReasoningReveal && item.id === activeReasoningReveal.itemId
       ? activeReasoningReveal.key
       : null
   }
   ```
3. `HistoryWindow` 接收 `activeReasoningReveal?: ActiveReasoningReveal`，传给每个 `ChatItem` 同上；并在其 `memo` comparator 中增加：
   ```ts
   prev.activeReasoningReveal?.itemId === next.activeReasoningReveal?.itemId &&
   prev.activeReasoningReveal?.key === next.activeReasoningReveal?.key &&
   ```
4. `GroupedHistoryWindow` 接收 `activeReasoningReveal?: ActiveReasoningReveal`，透传给内部的 `LiveTail` 与 `ChatItem`。
5. 在 `ChatView` 主体中计算 `activeReasoningReveal`：
   ```ts
   const activeReasoningReveal = useMemo<ActiveReasoningReveal>(() => {
     if (!activeHit) return null;
     const target = items.find((it) => it.id === activeHit.itemId);
     if (!target || (target.type !== "reasoning" && target.type !== "thinking")) {
       return null;
     }
     return {
       itemId: activeHit.itemId,
       key: `${threadId ?? ""}:${activeHit.itemId}:${activeHit.offset}`,
     };
     // eslint-disable-next-line react-hooks/exhaustive-deps
   }, [activeHit, items.length, threadId]);
   ```
   并将其分别传入 `<GroupedHistoryWindow>`、`<HistoryWindow>`、`<LiveTail>`。

- [ ] **Step 4: 将 `activeHit` 打标 effect 升级为 `useLayoutEffect`，加入越界回退、行级兜底与 `<mark>` 级视口定位**

替换 `ChatView.tsx` 原有的 `useEffect`（约 L1500-1517）：

```tsx
  // 记录最近一次已完成视口对位的搜索命中键，避免窗口微调或流式更新把用户手动滚走的视口拽回。
  const alignedHitKeyRef = useRef<string | null>(null);

  // 给「当前命中」的 `<mark>` 打标并在其落出视口安全区时经由单一写入路径滚入画面。
  // 用 `useLayoutEffect` 在绘制前同步落地：
  // 1. `ReasoningBlock` 在同一次渲染中已因 `searchRevealKey` 同步展开，此刻 DOM 已有全部 `<mark>`；
  // 2. 长消息中后段命中或同一条消息内切换多个命中时，不必多等一帧即可将 `<mark>` 对进视口。
  useLayoutEffect(() => {
    const el = elRef.current;
    if (!el) return;
    for (const node of el.querySelectorAll<HTMLElement>("[data-search-active]")) {
      node.removeAttribute("data-search-active");
    }
    for (const node of el.querySelectorAll<HTMLElement>("[data-search-active-row]")) {
      node.removeAttribute("data-search-active-row");
    }
    if (!activeHit) {
      alignedHitKeyRef.current = null;
      return;
    }

    const row = findMountedItem(el, activeHit.itemId);
    if (!row) return;

    const mark = resolveActiveSearchMark(row, activeHit.offset, SEARCH_HIT_SELECTOR);
    if (mark) {
      mark.setAttribute("data-search-active", "true");
    } else {
      row.setAttribute("data-search-active-row", "true");
    }

    const hitKey = `${threadId ?? ""}:${activeHit.itemId}:${activeHit.offset}`;
    if (alignedHitKeyRef.current === hitKey) return;
    alignedHitKeyRef.current = hitKey;

    if (mark) {
      const viewportRect = el.getBoundingClientRect();
      const rowRect = row.getBoundingClientRect();
      const markRect = mark.getBoundingClientRect();
      const offset = computeMarkRestoreOffset({
        markTop: markRect.top,
        markBottom: markRect.bottom,
        rowTop: rowRect.top,
        viewportTop: viewportRect.top,
        viewportHeight: el.clientHeight || viewportRect.height,
      });
      if (offset !== null) {
        releaseFollow();
        requestRestore({ itemId: activeHit.itemId, offset }, { clamp: true });
        planLayout();
      }
      return;
    }

    // 无 `<mark>` 兜底（如 redacted 思考块或仅匹配 Markdown 语法字符）：若行顶不在视口内，对到行顶。
    const viewportHeight = el.clientHeight || el.getBoundingClientRect().height;
    if (viewportHeight > 0) {
      const viewportTop = el.getBoundingClientRect().top;
      const rowRelTop = row.getBoundingClientRect().top - viewportTop;
      if (rowRelTop < 0 || rowRelTop > viewportHeight - FOCUS_JUMP_OFFSET_PX) {
        releaseFollow();
        requestRestore({ itemId: activeHit.itemId, offset: FOCUS_JUMP_OFFSET_PX }, { clamp: true });
        planLayout();
      }
    }
  }, [
    activeHit,
    query,
    win.start,
    win.end,
    manualOverrides,
    threadId,
    releaseFollow,
    requestRestore,
    planLayout,
  ]);
```

- [ ] **Step 5: 运行现有 ChatView 与搜索相关测试确认无回归**

Run: `cd desktop && npx vitest run src/hooks/useTranscriptSearch.test.tsx src/hooks/useInThreadSearch.test.tsx src/components/ChatView`
Expected: PASS。

- [ ] **Step 6: 提交 Task 3**

```bash
git add desktop/src/components/ChatView.tsx
git commit -m "fix(desktop): scroll active search mark into view and highlight notice/reasoning"
```

---

### Task 4: 优化用户蓝底气泡高亮对比度与行级兜底样式

**Files:**
- Modify: `desktop/src/index.css`

- [ ] **Step 1: 在 `desktop/src/index.css` 的 `mark.search-hit` 区块后追加样式**

在 `mark.search-hit[data-search-active="true"]`（约 L939）之后追加：

```css
/* 用户消息为蓝底白字（bg-blue-600），半透明琥珀在蓝底上偏暗，单独提升对比度。 */
[data-user-bubble="true"] mark.search-hit {
  background-color: rgb(251 191 36 / 0.55);
  color: #1c1917;
}

[data-user-bubble="true"] mark.search-hit[data-search-active="true"] {
  background-color: rgb(253 224 71 / 0.95);
  color: #1c1917;
  outline: 1.5px solid #fef08a;
}

/* 命中行内不存在 `<mark>`（如 redacted 思考块或 Markdown 语法字符命中）时的行级兜底提示。 */
[data-search-active-row="true"] {
  outline: 1.5px solid rgb(245 158 11 / 0.75);
  outline-offset: 2px;
  border-radius: 6px;
}
```

- [ ] **Step 2: 提交 Task 4**

```bash
git add desktop/src/index.css
git commit -m "style(desktop): improve search highlight contrast on user bubbles and row fallback"
```

---

### Task 5: 编写端到端组件集成测试与全量验证

**Files:**
- Create: `desktop/src/components/ChatView.searchHighlight.test.tsx`

- [ ] **Step 1: 编写 `desktop/src/components/ChatView.searchHighlight.test.tsx`**

```tsx
/** @vitest-environment jsdom */
import { describe, it, expect, afterEach, vi } from "vitest";
import { render, cleanup } from "@testing-library/react";
import { ChatView } from "./ChatView";
import type { Item } from "../lib/protocol";
import type { NoticeItem, ReasoningItem } from "../lib/session";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const noopCall = vi.fn(async () => ({})) as unknown as Parameters<typeof ChatView>[0]["call"];

describe("ChatView 主会话搜索高亮与视口定位", () => {
  it("普通 notice 文本接入 HighlightText 高亮", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      { type: "notice", id: "n1", text: "检测到 needle 提示" },
    ];
    const { container } = render(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "n1", offset: 0 }}
      />,
    );
    const marks = container.querySelectorAll("mark.search-hit");
    expect(marks.length).toBe(1);
    expect(marks[0]?.textContent).toBe("needle");
    expect(marks[0]?.getAttribute("data-search-active")).toBe("true");
  });

  it("activeHit 指向思考块时自动展开并高亮当前命中", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      {
        type: "reasoning",
        id: "r1",
        text: "第一行\n第二行\n第三行\n第四行包含 needle 内容",
      },
    ];
    const { container } = render(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "r1", offset: 0 }}
      />,
    );
    const btn = container.querySelector('[data-testid="reasoning-block"] button');
    expect(btn?.getAttribute("aria-expanded")).toBe("true");
    const activeMark = container.querySelector('mark.search-hit[data-search-active="true"]');
    expect(activeMark?.textContent).toBe("needle");
  });

  it("offset 越界时回退到行内最后一个 mark", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      { type: "agentMessage", id: "a1", text: "只有一个 needle 命中" } as Item,
    ];
    const { container } = render(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "a1", offset: 9 }}
      />,
    );
    const activeMarks = container.querySelectorAll('mark.search-hit[data-search-active="true"]');
    expect(activeMarks.length).toBe(1);
    expect(activeMarks[0]?.textContent).toBe("needle");
  });

  it("行内没有任何 mark（如 redacted 思考块）时打上 data-search-active-row 兜底", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      { type: "thinking", id: "th1", text: "secret needle", redacted: true },
    ];
    const { container } = render(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "th1", offset: 0 }}
      />,
    );
    const row = container.querySelector('[data-item-id="th1"]');
    expect(row?.getAttribute("data-search-active-row")).toBe("true");
  });

  it("长消息中后段命中与同消息多命中切换时，通过滚动协调器将对应 mark 滚入视口", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      {
        type: "agentMessage",
        id: "long1",
        text: "前段 needle 命中\n\n中段填充文本\n\n末段 needle 命中",
      } as Item,
    ];

    const { container, rerender } = render(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "long1", offset: 0 }}
      />,
    );

    const scroller = container.querySelector<HTMLElement>('[data-testid="chat-scroller"]') ??
      (container.firstElementChild as HTMLElement);
    const row = container.querySelector<HTMLElement>('[data-item-id="long1"]')!;
    const marks = row.querySelectorAll<HTMLElement>("mark.search-hit");
    expect(marks.length).toBe(2);

    // 模拟长消息几何：视口高 400，总内容高 2400，第 2 个 mark 位于行顶下方 1500px 处。
    Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 400 });
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 2400 });
    scroller.scrollTop = 0;

    vi.spyOn(scroller, "getBoundingClientRect").mockReturnValue({
      top: 0,
      bottom: 400,
      left: 0,
      right: 600,
      width: 600,
      height: 400,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    vi.spyOn(row, "getBoundingClientRect").mockImplementation(() => ({
      top: 12 - scroller.scrollTop,
      bottom: 2212 - scroller.scrollTop,
      left: 0,
      right: 600,
      width: 600,
      height: 2200,
      x: 0,
      y: 12 - scroller.scrollTop,
      toJSON: () => ({}),
    }));
    vi.spyOn(marks[1]!, "getBoundingClientRect").mockImplementation(() => ({
      top: 1512 - scroller.scrollTop,
      bottom: 1532 - scroller.scrollTop,
      left: 0,
      right: 100,
      width: 100,
      height: 20,
      x: 0,
      y: 1512 - scroller.scrollTop,
      toJSON: () => ({}),
    }));

    // 切换到同一条长消息里的第 2 个命中（offset: 1）
    rerender(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "long1", offset: 1 }}
      />,
    );

    expect(marks[1]?.getAttribute("data-search-active")).toBe("true");
    // 期望 scrollTop 滚到约 1512 - round(400 * 0.35) = 1372，将第 2 个 mark 送入视口。
    expect(scroller.scrollTop).toBeGreaterThan(1000);
    expect(scroller.scrollTop).toBeLessThan(1600);
  });
});
```

- [ ] **Step 2: 运行新增集成测试**

Run: `cd desktop && npx vitest run src/components/ChatView.searchHighlight.test.tsx`
Expected: PASS (5 tests passed)。若 `scroller` 选择器在当前 `ChatView` 中对应不同属性（例如通过 `ref` 挂在 `overflow-y-auto` 容器），在实现时按 `ChatView.tsx` 实际 `elRef` 所在节点微调测试定位器并重新验证通过。

- [ ] **Step 3: 运行全量前端测试、类型检查与构建**

Run:
```bash
cd desktop && npx vitest run && npx tsc --noEmit && npm run build
```
Expected: 全部测试通过、无 TypeScript 错误、Vite 生产构建成功。

- [ ] **Step 4: 提交 Task 5**

```bash
git add desktop/src/components/ChatView.searchHighlight.test.tsx
git commit -m "test(desktop): add ChatView search highlight and viewport alignment integration tests"
```
