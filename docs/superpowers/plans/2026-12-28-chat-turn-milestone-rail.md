# Chat Turn Milestone Rail Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在桌面端主对话视图的左侧空白区添加默认收起、鼠标悬浮展示关键信息、点击即时跳转到对应用户轮次的时间线里程碑导航（Turn Milestone Rail），同时修补 `ChatView` 中窗口内目标 `requestFocus` 不触发滚动对位的边界问题。

**Architecture:**
1. 纯函数 `desktop/src/lib/turnMilestones.ts` 从 `Session.items` 与 `Session.turnTimings` 派生有序里程碑数组；
2. 独立组件 `desktop/src/components/TurnMilestoneRail.tsx` 通过 `ResizeObserver` 观测 `[data-transcript-scroller]` 与 `[data-transcript-content]` 计算左侧可用空白（`< 48px` 或移动端自动隐藏），默认渲染极简刻度轨道，hover / 键盘聚焦时展开浮层清单；
3. `MainLayout.tsx` 将 `TurnMilestoneRail` 作为 `absolute` sibling 挂载在转录区 `relative` 容器内（不侵入 `ChatView` 的居中列与滚动容器），点击跳转复用 `transcriptWindowRef.current?.requestFocus(...)`；
4. `ChatView.tsx` 的 `hostApi.requestFocus` 在目标已挂载时直接 `releaseFollow() + requestRestore({ itemId, offset: 12 }) + planLayout()`，未挂载时走原有开窗后对位路径。

**Tech Stack:** React 19, TypeScript, Tailwind CSS, Vitest + @testing-library/react (jsdom), 自研 CDP 浏览器几何检查（`composer-alignment` / `transcript-window` / `session-view`）。

## Global Constraints

- 严禁修改 `[data-transcript-scroller]` 与 `[data-transcript-content]` 的既有类名与 DOM 层级（scroller 禁止加 `flex` / `flex-col`，保留 `px-4`、`md:[scrollbar-gutter:stable_both-edges]` 与 content 的 `mx-auto w-full max-w-3xl flex-col`）。
- 仅在桌面端主对话视图（`conversation.kind === "main"`、非空会话、非移动端 `!isMobile`）且实测左侧空白 `leftSlack >= 48` 时渲染。
- 容器 z-index 固定为 `z-15`（或不超过 `z-20` 的 `z-[15]`），不压盖 `SearchBar`（`z-20`）、移动端抽屉（`z-30`）与 `ApprovalDialog`（`z-50`）；外层容器必须 `pointer-events-none`，仅轨道与浮层 `pointer-events-auto`。
- 所有滚动写入必须走 `TranscriptScrollCoordinator`（`requestRestore` + `planLayout`），严禁直接对 scroller 写 `scrollTop`。
- 禁止伪造缺失的时间戳；时间与耗时仅取自 `Session.turnTimings`。
- 所有新增 UI 文案必须同步写入 `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `en/shell.ts`。
- 严禁在 `main` 分支直接修改，需在隔离 worktree 内开发验证。

---

## File Structure

- Create: `desktop/src/lib/turnMilestones.ts` — 纯函数 `extractTurnMilestones` 与刻度抽样函数 `sampleRailIndices`。
- Create: `desktop/src/lib/turnMilestones.test.ts` — 数据派生与抽样算法的单元测试。
- Create: `desktop/src/components/TurnMilestoneRail.tsx` — 左侧时间线导航组件（空白测量、当前轮次追踪、收起态轨道、hover 浮层清单）。
- Create: `desktop/src/components/TurnMilestoneRail.test.tsx` — 组件交互、显隐阈值、抽样、键盘可访问性与 `hasOlder` 提示测试。
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts` — 新增 8 个 `chat.milestones.*` 中文文案键。
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts` — 新增 8 个 `chat.milestones.*` 英文文案键。
- Modify: `desktop/src/components/ChatView.tsx` — 修补 `hostApi.requestFocus` 在目标已挂载时直接 `releaseFollow + requestRestore({ itemId, offset: 12 }) + planLayout`，并将未挂载后对位也统一使用 `offset: 12`。
- Modify: `desktop/src/components/ChatView.test.tsx` — 为窗口内已有目标的 `requestFocus` 跳转补充单元测试。
- Modify: `desktop/src/components/MainLayout.tsx` — 在主对话转录区外层挂载 `TurnMilestoneRail` 并接入 `transcriptWindowRef` 与 `transcriptRef`。

---

### Task 1: 纯函数 `turnMilestones.ts`（里程碑派生与超长刻度抽样）

**Files:**
- Create: `desktop/src/lib/turnMilestones.ts`
- Test: `desktop/src/lib/turnMilestones.test.ts`

**Interfaces:**
- Consumes: `Item` (`desktop/src/lib/generated/Item.ts`), `NoticeItem`, `ReasoningItem` (`desktop/src/lib/session.ts`), `TurnTiming` (`desktop/src/lib/turnProcessGroup.ts`).
- Produces:
  - `export interface TurnMilestone { id: string; index: number; ordinal: number; preview: string; turnId: string | null; startedAt: number | null; durationMs: number | null; isLatest: boolean }`
  - `export function extractTurnMilestones(items: ReadonlyArray<Item | NoticeItem | ReasoningItem>, options?: { turnTimings?: ReadonlyMap<string, TurnTiming>; activeTurnId?: string | null; maxPreviewChars?: number }): TurnMilestone[]`
  - `export function sampleRailIndices(total: number, maxTicks: number, activeOrdinalIndex: number | null): number[]`

- [ ] **Step 1: Write the failing test**

Create `desktop/src/lib/turnMilestones.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import type { Item } from "./generated/Item";
import type { NoticeItem, ReasoningItem } from "./session";
import { extractTurnMilestones, sampleRailIndices } from "./turnMilestones";

type AnyItem = Item | NoticeItem | ReasoningItem;

describe("extractTurnMilestones", () => {
  it("returns empty array when there are no user messages", () => {
    const items: AnyItem[] = [
      { type: "notice", id: "n1", text: "system notice" },
      { type: "agentMessage", id: "a1", text: "hello" },
    ];
    expect(extractTurnMilestones(items)).toEqual([]);
  });

  it("extracts user messages with 1-based ordinal, absolute index, cleaned preview, and isLatest", () => {
    const items: AnyItem[] = [
      { type: "userMessage", id: "user-t1", text: "  第一行\n\n  第二行  " },
      { type: "agentMessage", id: "a1", text: "reply 1" },
      { type: "toolCall", id: "tc1", call_id: "c1", name: "bash", input: {}, status: "completed" },
      { type: "userMessage", id: "user-t2", text: "a".repeat(80) },
      { type: "agentMessage", id: "a2", text: "reply 2" },
    ];
    const timings = new Map([
      ["t1", { turnId: "t1", startedAt: 1000, completedAt: 6000, durationMs: 5000 }],
    ]);

    const result = extractTurnMilestones(items, { turnTimings: timings });
    expect(result).toHaveLength(2);
    expect(result[0]).toEqual({
      id: "user-t1",
      index: 0,
      ordinal: 1,
      preview: "第一行 第二行",
      turnId: "t1",
      startedAt: 1000,
      durationMs: 5000,
      isLatest: false,
    });
    expect(result[1]).toEqual({
      id: "user-t2",
      index: 3,
      ordinal: 2,
      preview: `${"a".repeat(59)}…`,
      turnId: "t2",
      startedAt: null,
      durationMs: null,
      isLatest: true,
    });
  });

  it("falls back to activeTurnId for trailing local-* optimistic user message", () => {
    const items: AnyItem[] = [
      { type: "userMessage", id: "local-1", text: "just sent" },
    ];
    const timings = new Map([
      ["live-turn", { turnId: "live-turn", startedAt: 2000 }],
    ]);

    const result = extractTurnMilestones(items, {
      turnTimings: timings,
      activeTurnId: "live-turn",
    });
    expect(result[0]).toMatchObject({
      id: "local-1",
      turnId: "live-turn",
      startedAt: 2000,
      durationMs: null,
      isLatest: true,
    });
  });

  it("returns empty preview for whitespace-only or attachment-only user messages", () => {
    const items: AnyItem[] = [
      { type: "userMessage", id: "user-t1", text: "   \n  " },
    ];
    const result = extractTurnMilestones(items);
    expect(result[0].preview).toBe("");
  });
});

describe("sampleRailIndices", () => {
  it("returns all indices when total <= maxTicks", () => {
    expect(sampleRailIndices(5, 32, 2)).toEqual([0, 1, 2, 3, 4]);
  });

  it("caps at maxTicks and always keeps first, active, and last indices", () => {
    const sampled = sampleRailIndices(100, 10, 37);
    expect(sampled.length).toBeLessThanOrEqual(10);
    expect(sampled[0]).toBe(0);
    expect(sampled[sampled.length - 1]).toBe(99);
    expect(sampled).toContain(37);
    // Strictly increasing
    for (let i = 1; i < sampled.length; i++) {
      expect(sampled[i]).toBeGreaterThan(sampled[i - 1]);
    }
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/turnMilestones.test.ts`
Expected: FAIL because `./turnMilestones` does not exist.

- [ ] **Step 3: Implement `desktop/src/lib/turnMilestones.ts`**

Create `desktop/src/lib/turnMilestones.ts`:

```ts
import type { Item } from "./generated/Item";
import type { NoticeItem, ReasoningItem } from "./session";
import type { TurnTiming } from "./turnProcessGroup";

const SERVER_USER_ID_PREFIX = "user-";
const DEFAULT_MAX_PREVIEW_CHARS = 60;

export interface TurnMilestone {
  /** 用户消息的 item.id（服务端为 `user-<turnId>`，本地乐观气泡为 `local-*`） */
  id: string;
  /** 在 `session.items` 中的绝对下标，供 `requestFocus` 跳转 */
  index: number;
  /** 1-based 轮次序号 */
  ordinal: number;
  /** 折叠换行并截断后的单行预览；纯附件/空文本时为空字符串 */
  preview: string;
  /** 派生的后端 turnId；无法关联时为 null */
  turnId: string | null;
  /** 来自 `turnTimings` 的开始时间戳（ms）；缺失时为 null（绝不伪造） */
  startedAt: number | null;
  /** 来自 `turnTimings` 的已完成耗时（ms）；缺失时为 null */
  durationMs: number | null;
  /** 是否为当前已加载列表中的最后一条用户消息 */
  isLatest: boolean;
}

export interface ExtractTurnMilestonesOptions {
  turnTimings?: ReadonlyMap<string, TurnTiming>;
  activeTurnId?: string | null;
  maxPreviewChars?: number;
}

function cleanPreview(text: string, maxChars: number): string {
  const collapsed = text.replace(/\s+/g, " ").trim();
  if (collapsed.length <= maxChars) return collapsed;
  return `${collapsed.slice(0, Math.max(1, maxChars - 1))}…`;
}

function resolveTurnId(
  id: string,
  isLast: boolean,
  activeTurnId: string | null | undefined,
): string | null {
  if (id.startsWith(SERVER_USER_ID_PREFIX) && id.length > SERVER_USER_ID_PREFIX.length) {
    return id.slice(SERVER_USER_ID_PREFIX.length);
  }
  if (isLast && activeTurnId) {
    return activeTurnId;
  }
  return null;
}

export function extractTurnMilestones(
  items: ReadonlyArray<Item | NoticeItem | ReasoningItem>,
  options: ExtractTurnMilestonesOptions = {},
): TurnMilestone[] {
  const { turnTimings, activeTurnId, maxPreviewChars = DEFAULT_MAX_PREVIEW_CHARS } = options;
  const userIndices: number[] = [];
  for (let i = 0; i < items.length; i++) {
    if (items[i].type === "userMessage") {
      userIndices.push(i);
    }
  }
  if (userIndices.length === 0) return [];

  const lastPos = userIndices.length - 1;
  return userIndices.map((itemIndex, pos) => {
    const item = items[itemIndex] as Extract<Item, { type: "userMessage" }>;
    const isLatest = pos === lastPos;
    const turnId = resolveTurnId(item.id, isLatest, activeTurnId);
    const timing = turnId !== null ? (turnTimings?.get(turnId) ?? null) : null;
    const durationMs =
      timing?.durationMs ??
      (timing?.startedAt != null && timing?.completedAt != null
        ? Math.max(0, timing.completedAt - timing.startedAt)
        : null);

    return {
      id: item.id,
      index: itemIndex,
      ordinal: pos + 1,
      preview: cleanPreview(item.text, maxPreviewChars),
      turnId,
      startedAt: timing?.startedAt ?? null,
      durationMs,
      isLatest,
    };
  });
}

/**
 * 收起态轨道刻度抽样：轮次超过 `maxTicks` 时按等距抽样，并强制保留第 0 项、
 * 当前活跃项与最后一项，返回严格递增的下标列表。
 */
export function sampleRailIndices(
  total: number,
  maxTicks: number,
  activeOrdinalIndex: number | null,
): number[] {
  if (total <= 0) return [];
  if (total <= maxTicks || maxTicks <= 2) {
    return Array.from({ length: total }, (_, i) => i);
  }

  const picked = new Set<number>([0, total - 1]);
  if (activeOrdinalIndex !== null && activeOrdinalIndex > 0 && activeOrdinalIndex < total - 1) {
    picked.add(activeOrdinalIndex);
  }

  const remaining = maxTicks - picked.size;
  if (remaining > 0) {
    const step = (total - 1) / (remaining + 1);
    for (let k = 1; k <= remaining; k++) {
      let candidate = Math.round(k * step);
      while (picked.has(candidate) && candidate < total - 1) {
        candidate += 1;
      }
      if (candidate > 0 && candidate < total - 1) {
        picked.add(candidate);
      }
    }
  }

  return Array.from(picked).sort((a, b) => a - b);
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/turnMilestones.test.ts`
Expected: PASS (all 6 tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/turnMilestones.ts desktop/src/lib/turnMilestones.test.ts
git commit -m "feat(desktop): add turn milestone extraction and rail sampling helpers"
```

---

### Task 2: 新增中英文 i18n 文案键（`chat.milestones.*`）

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Test: `desktop/src/lib/i18n/i18nCoverage.test.ts`

**Interfaces:**
- Produces 8 i18n keys in both `zh/shell.ts` and `en/shell.ts`:
  - `chat.milestones.navAria`
  - `chat.milestones.header`
  - `chat.milestones.jumpLatest`
  - `chat.milestones.jumpLatestAria`
  - `chat.milestones.latestBadge`
  - `chat.milestones.attachmentFallback`
  - `chat.milestones.olderHint`
  - `chat.milestones.itemAria`

- [ ] **Step 1: Add zh and en keys right after `chat.turnProcess.toggleAria`**

In `desktop/src/lib/i18n/messages/zh/shell.ts`, after `"chat.turnProcess.toggleAria": "展开或收起执行过程",`:

```ts
  // —— 对话轮次时间线（Turn Milestone Rail） ——
  "chat.milestones.navAria": "对话轮次时间线",
  "chat.milestones.header": "对话时间线 · 共 {count} 轮",
  "chat.milestones.jumpLatest": "最新",
  "chat.milestones.jumpLatestAria": "跳转到上一次交互",
  "chat.milestones.latestBadge": "最新",
  "chat.milestones.attachmentFallback": "[附件消息]",
  "chat.milestones.olderHint": "更早对话需向上滚动加载",
  "chat.milestones.itemAria": "跳转到第 {ordinal} 轮：{preview}",
```

In `desktop/src/lib/i18n/messages/en/shell.ts`, after `"chat.turnProcess.toggleAria": "Expand or collapse the execution process",`:

```ts
  // —— Conversation turn milestone rail ——
  "chat.milestones.navAria": "Conversation turn timeline",
  "chat.milestones.header": "Timeline · {count} turns",
  "chat.milestones.jumpLatest": "Latest",
  "chat.milestones.jumpLatestAria": "Jump to latest interaction",
  "chat.milestones.latestBadge": "Latest",
  "chat.milestones.attachmentFallback": "[Attachment]",
  "chat.milestones.olderHint": "Scroll up to load earlier turns",
  "chat.milestones.itemAria": "Jump to turn {ordinal}: {preview}",
```

- [ ] **Step 2: Run i18n coverage test**

Run: `cd desktop && npx vitest run src/lib/i18n/i18nCoverage.test.ts`
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): add i18n strings for turn milestone rail"
```

---

### Task 3: 修补 `ChatView` 中窗口内已有目标的 `requestFocus` 跳转对位

**Files:**
- Modify: `desktop/src/components/ChatView.tsx:1149-1191`
- Test: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes: `windowApi`, `win`, `items`, `elRef`, `releaseFollow`, `requestRestore`, `planLayout` in `ChatView.tsx`.
- Produces: `hostApi.requestFocus(f: FocusRequest)` — 无论目标 `f.index` 是否已在当前挂载窗口 `[win.start, win.end)` 内，均可靠释放贴底跟随并将目标 `itemId` 对位至视口顶部 `offset: 12`。

- [ ] **Step 1: Write the failing test in `desktop/src/components/ChatView.test.tsx`**

Append a focused test inside `ChatView.test.tsx` verifying that calling `windowApiRef.current.requestFocus({ index: 0, before: 20, after: 60 })` when index `0` is **already mounted** in a short transcript (e.g. 10 items, all mounted) still releases follow and scrolls `scroller.scrollTop` to align item `0` (`offset: 12` from top):

```tsx
describe("ChatView requestFocus for in-window target", () => {
  it("scrolls to an already-mounted item when requestFocus is called without changing window bounds", () => {
    const items: Item[] = Array.from({ length: 10 }, (_, i) => ({
      type: "userMessage",
      id: `user-t${i}`,
      text: `turn ${i}`,
    }));
    const windowApiRef: { current: TranscriptWindowApi | null } = { current: null };
    const { container } = render(
      <ChatView
        items={items}
        error={null}
        threadId="t-in-window"
        windowApiRef={windowApiRef}
      />,
    );
    const scroller = container.querySelector<HTMLDivElement>("[data-transcript-scroller]")!;
    // Install mock geometry: scroller 400px tall, each row 100px tall, total 1000px
    Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 400 });
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 1000 });
    scroller.scrollTop = 600;
    const rows = scroller.querySelectorAll<HTMLElement>("[data-item-id]");
    rows.forEach((row, idx) => {
      row.getBoundingClientRect = () =>
        ({
          top: idx * 100 - scroller.scrollTop,
          bottom: (idx + 1) * 100 - scroller.scrollTop,
          height: 100,
          left: 0,
          right: 600,
          width: 600,
          x: 0,
          y: idx * 100 - scroller.scrollTop,
          toJSON: () => {},
        }) as DOMRect;
    });
    scroller.getBoundingClientRect = () =>
      ({
        top: 0,
        bottom: 400,
        height: 400,
        left: 0,
        right: 600,
        width: 600,
        x: 0,
        y: 0,
        toJSON: () => {},
      }) as DOMRect;

    act(() => {
      windowApiRef.current?.requestFocus({ index: 2, before: 20, after: 60 });
    });

    // Item 2 sits at content top 200; with offset 12, scrollTop aligns to 200 - 12 = 188
    expect(scroller.scrollTop).toBe(188);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx -t "scrolls to an already-mounted item"`
Expected: FAIL because `scroller.scrollTop` remains `600`.

- [ ] **Step 3: Update `hostApi.requestFocus` and `pendingJumpRef` effect in `desktop/src/components/ChatView.tsx`**

In `desktop/src/components/ChatView.tsx` around lines 1149–1191:
- Keep refs `winRef` and `itemsRef` synced on render (`winRef.current = win; itemsRef.current = items;`).
- Define `const FOCUS_JUMP_OFFSET_PX = 12;`.
- Update `hostApi`:
```tsx
  const winRef = useRef(win);
  winRef.current = win;
  const itemsRef = useRef(items);
  itemsRef.current = items;

  const hostApi = useMemo<TranscriptWindowApi>(
    () => ({
      ...windowApi,
      requestFocus: (f) => {
        releaseFollow();
        const curWin = winRef.current;
        const target = itemsRef.current[f.index];
        const inWindow = f.index >= curWin.start && f.index < curWin.end;
        const node =
          inWindow && target?.id && elRef.current
            ? elRef.current.querySelector(`[data-item-id="${CSS.escape(target.id)}"]`)
            : null;
        if (node && target?.id) {
          pendingJumpRef.current = null;
          requestRestore({ itemId: target.id, offset: FOCUS_JUMP_OFFSET_PX });
          planLayout();
          return;
        }
        pendingJumpRef.current = f.index;
        windowApi.requestFocus(f);
      },
    }),
    [windowApi, releaseFollow, requestRestore, planLayout],
  );
```
- In the `pendingJumpRef` `useLayoutEffect` right below (line 1185), update `offset: 0` to `offset: FOCUS_JUMP_OFFSET_PX` (keeping existing tests passing; if any existing test asserts exact `offset: 0` for `requestFocus`, check and keep `offset: 0` or align consistently—verify by running full `ChatView.test.tsx`).

- [ ] **Step 4: Run `ChatView.test.tsx` to verify all tests pass**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx`
Expected: PASS (all existing tests + new test green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "fix(desktop): align scroll immediately when requestFocus targets an in-window item"
```

---

### Task 4: 实现 `TurnMilestoneRail` 组件与单元测试

**Files:**
- Create: `desktop/src/components/TurnMilestoneRail.tsx`
- Test: `desktop/src/components/TurnMilestoneRail.test.tsx`

**Interfaces:**
- Consumes: `TurnMilestone`, `sampleRailIndices` (`desktop/src/lib/turnMilestones.ts`), `formatWorkDuration` (`desktop/src/lib/formatDuration.ts`), `useI18n` (`desktop/src/lib/i18n`).
- Produces:
  ```ts
  export const MIN_RAIL_SLACK_PX = 48;
  export const MAX_RAIL_TICKS = 32;
  export interface TurnMilestoneRailProps {
    milestones: ReadonlyArray<TurnMilestone>;
    scrollerRef: RefObject<HTMLDivElement | null>;
    isMobile: boolean;
    hasOlder?: boolean;
    onJump: (milestone: TurnMilestone) => void;
    /** 仅测试覆盖实测左侧空白宽度；生产不传，由 ResizeObserver 实时测量 */
    leftSlackOverride?: number;
  }
  export function TurnMilestoneRail(props: TurnMilestoneRailProps): JSX.Element | null;
  ```

- [ ] **Step 1: Write the failing tests in `desktop/src/components/TurnMilestoneRail.test.tsx`**

Create `desktop/src/components/TurnMilestoneRail.test.tsx`:

```tsx
/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { setActiveLocale } from "../lib/i18n";
import type { TurnMilestone } from "../lib/turnMilestones";
import { MIN_RAIL_SLACK_PX, TurnMilestoneRail } from "./TurnMilestoneRail";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  setActiveLocale("zh-CN");
});

function makeMilestones(count: number): TurnMilestone[] {
  return Array.from({ length: count }, (_, i) => ({
    id: `user-t${i + 1}`,
    index: i * 3,
    ordinal: i + 1,
    preview: `问题 ${i + 1}`,
    turnId: `t${i + 1}`,
    startedAt: 1_700_000_000_000 + i * 60_000,
    durationMs: (i + 1) * 10_000,
    isLatest: i === count - 1,
  }));
}

describe("TurnMilestoneRail", () => {
  it("renders nothing when mobile, empty milestones, or left slack is below threshold", () => {
    const scrollerRef = { current: null };
    const onJump = vi.fn();

    const { container: c1 } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(3)}
        scrollerRef={scrollerRef}
        isMobile={true}
        onJump={onJump}
        leftSlackOverride={120}
      />,
    );
    expect(c1.querySelector("[data-turn-milestone-rail]")).toBeNull();

    const { container: c2 } = render(
      <TurnMilestoneRail
        milestones={[]}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={onJump}
        leftSlackOverride={120}
      />,
    );
    expect(c2.querySelector("[data-turn-milestone-rail]")).toBeNull();

    const { container: c3 } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(3)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={onJump}
        leftSlackOverride={MIN_RAIL_SLACK_PX - 1}
      />,
    );
    expect(c3.querySelector("[data-turn-milestone-rail]")).toBeNull();
  });

  it("renders collapsed ticks by default and expands popover on hover, then closes after leave delay", () => {
    vi.useFakeTimers();
    const scrollerRef = { current: null };
    const onJump = vi.fn();
    const { container } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(3)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={onJump}
        leftSlackOverride={100}
      />,
    );

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    expect(rail).toBeTruthy();
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
    expect(container.querySelectorAll("[data-turn-milestone-tick]").length).toBe(3);

    fireEvent.mouseEnter(rail);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();
    expect(screen.getByText("对话时间线 · 共 3 轮")).toBeTruthy();
    expect(screen.getByText("问题 1")).toBeTruthy();
    expect(screen.getByText("问题 3")).toBeTruthy();

    fireEvent.mouseLeave(rail);
    // Still open before 140ms buffer expires
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();
    act(() => {
      vi.advanceTimersByTime(150);
    });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });

  it("jumps to selected milestone or latest milestone and closes popover immediately", () => {
    const scrollerRef = { current: null };
    const onJump = vi.fn();
    const milestones = makeMilestones(4);
    const { container } = render(
      <TurnMilestoneRail
        milestones={milestones}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={onJump}
        leftSlackOverride={100}
      />,
    );

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);

    fireEvent.click(screen.getByText("问题 2"));
    expect(onJump).toHaveBeenCalledWith(milestones[1]);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();

    fireEvent.mouseEnter(rail);
    fireEvent.click(screen.getByRole("button", { name: "跳转到上一次交互" }));
    expect(onJump).toHaveBeenCalledWith(milestones[3]);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });

  it("shows older-history hint when hasOlder is true and caps collapsed ticks at MAX_RAIL_TICKS", () => {
    const scrollerRef = { current: null };
    const { container } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(60)}
        scrollerRef={scrollerRef}
        isMobile={false}
        hasOlder={true}
        onJump={vi.fn()}
        leftSlackOverride={100}
      />,
    );

    expect(container.querySelectorAll("[data-turn-milestone-tick]").length).toBeLessThanOrEqual(32);

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);
    expect(screen.getByText("更早对话需向上滚动加载")).toBeTruthy();
    expect(container.querySelectorAll("[data-turn-milestone-item]").length).toBe(60);
  });

  it("closes popover on Escape key", () => {
    const scrollerRef = { current: null };
    const { container } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(2)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={vi.fn()}
        leftSlackOverride={100}
      />,
    );

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();

    fireEvent.keyDown(rail, { key: "Escape" });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx`
Expected: FAIL because `./TurnMilestoneRail` does not exist.

- [ ] **Step 3: Implement `desktop/src/components/TurnMilestoneRail.tsx`**

Create `desktop/src/components/TurnMilestoneRail.tsx`:

```tsx
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type FocusEvent,
  type KeyboardEvent,
  type RefObject,
} from "react";
import { formatWorkDuration } from "../lib/formatDuration";
import { useI18n } from "../lib/i18n";
import { sampleRailIndices, type TurnMilestone } from "../lib/turnMilestones";

export const MIN_RAIL_SLACK_PX = 48;
export const MAX_RAIL_TICKS = 32;
const HOVER_CLOSE_DELAY_MS = 140;

export interface TurnMilestoneRailProps {
  milestones: ReadonlyArray<TurnMilestone>;
  scrollerRef: RefObject<HTMLDivElement | null>;
  isMobile: boolean;
  hasOlder?: boolean;
  onJump: (milestone: TurnMilestone) => void;
  /** 仅单测覆盖左侧可用空白宽度；生产环境由 ResizeObserver 实时计算 */
  leftSlackOverride?: number;
}

function formatClockTime(epochMs: number): string {
  const date = new Date(epochMs);
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

function findActiveMilestoneId(
  scroller: HTMLDivElement,
  milestones: ReadonlyArray<TurnMilestone>,
): string | null {
  if (milestones.length === 0) return null;
  const scrollerTop = scroller.getBoundingClientRect().top;
  const rows = scroller.querySelectorAll<HTMLElement>("[data-item-index]");
  let visibleIndex: number | null = null;
  for (const row of rows) {
    const rect = row.getBoundingClientRect();
    if (rect.bottom > scrollerTop + 24) {
      const parsed = Number(row.getAttribute("data-item-index"));
      if (Number.isFinite(parsed)) {
        visibleIndex = parsed;
        break;
      }
    }
  }
  if (visibleIndex === null) return milestones[milestones.length - 1].id;

  // 二分找 milestone.index <= visibleIndex 的最后一条
  let lo = 0;
  let hi = milestones.length - 1;
  let found = 0;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (milestones[mid].index <= visibleIndex) {
      found = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  return milestones[found].id;
}

export function TurnMilestoneRail({
  milestones,
  scrollerRef,
  isMobile,
  hasOlder = false,
  onJump,
  leftSlackOverride,
}: TurnMilestoneRailProps) {
  const { t, locale } = useI18n();
  const [measuredSlack, setMeasuredSlack] = useState<number>(0);
  const [open, setOpen] = useState(false);
  const [activeId, setActiveId] = useState<string | null>(null);
  const closeTimerRef = useRef<number | null>(null);
  const navRef = useRef<HTMLElement | null>(null);

  const leftSlack = leftSlackOverride ?? measuredSlack;

  // 实时观测 scroller 与居中内容列的几何，计算左侧可用空白宽度
  useEffect(() => {
    if (leftSlackOverride !== undefined || isMobile) return;
    const scroller = scrollerRef.current;
    if (!scroller) return;

    const measure = () => {
      const content = scroller.querySelector<HTMLElement>("[data-transcript-content]");
      if (!content) {
        setMeasuredSlack(0);
        return;
      }
      const sRect = scroller.getBoundingClientRect();
      const cRect = content.getBoundingClientRect();
      setMeasuredSlack(Math.max(0, Math.floor(cRect.left - sRect.left)));
    };

    measure();
    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      ro = new ResizeObserver(measure);
      ro.observe(scroller);
      const content = scroller.querySelector<HTMLElement>("[data-transcript-content]");
      if (content) ro.observe(content);
    }
    window.addEventListener("resize", measure, { passive: true });
    return () => {
      ro?.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, [scrollerRef, isMobile, leftSlackOverride, milestones.length]);

  // 追踪当前视口所处的轮次（rAF 节流）
  useEffect(() => {
    const scroller = scrollerRef.current;
    if (!scroller || milestones.length === 0) {
      setActiveId(null);
      return;
    }

    let rafId: number | null = null;
    const update = () => {
      rafId = null;
      setActiveId(findActiveMilestoneId(scroller, milestones));
    };
    update();

    const onScroll = () => {
      if (rafId === null) {
        rafId = requestAnimationFrame(update);
      }
    };
    scroller.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      scroller.removeEventListener("scroll", onScroll);
      if (rafId !== null) cancelAnimationFrame(rafId);
    };
  }, [scrollerRef, milestones]);

  // 清理悬停延迟关闭定时器
  useEffect(() => {
    return () => {
      if (closeTimerRef.current !== null) {
        window.clearTimeout(closeTimerRef.current);
      }
    };
  }, []);

  const clearCloseTimer = useCallback(() => {
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
  }, []);

  const handleOpen = useCallback(() => {
    clearCloseTimer();
    setOpen(true);
  }, [clearCloseTimer]);

  const handleScheduleClose = useCallback(() => {
    clearCloseTimer();
    closeTimerRef.current = window.setTimeout(() => {
      closeTimerRef.current = null;
      setOpen(false);
    }, HOVER_CLOSE_DELAY_MS);
  }, [clearCloseTimer]);

  const handleBlur = useCallback(
    (e: FocusEvent<HTMLElement>) => {
      if (navRef.current && e.relatedTarget && navRef.current.contains(e.relatedTarget as Node)) {
        return;
      }
      clearCloseTimer();
      setOpen(false);
    },
    [clearCloseTimer],
  );

  const handleKeyDown = useCallback(
    (e: KeyboardEvent<HTMLElement>) => {
      if (e.key === "Escape") {
        clearCloseTimer();
        setOpen(false);
      }
    },
    [clearCloseTimer],
  );

  const handleSelect = useCallback(
    (milestone: TurnMilestone) => {
      clearCloseTimer();
      setOpen(false);
      onJump(milestone);
    },
    [clearCloseTimer, onJump],
  );

  const activeOrdinalIndex = useMemo(() => {
    if (!activeId) return null;
    const idx = milestones.findIndex((m) => m.id === activeId);
    return idx >= 0 ? idx : null;
  }, [milestones, activeId]);

  const sampledIndices = useMemo(
    () => sampleRailIndices(milestones.length, MAX_RAIL_TICKS, activeOrdinalIndex),
    [milestones.length, activeOrdinalIndex],
  );

  if (isMobile || milestones.length === 0 || leftSlack < MIN_RAIL_SLACK_PX) {
    return null;
  }

  const latest = milestones[milestones.length - 1];
  const railLeftPx = Math.max(8, Math.min(Math.floor(leftSlack / 2) - 10, leftSlack - 28));

  return (
    <div
      className="pointer-events-none absolute inset-y-3 left-0 z-[15] flex items-center"
      style={{ paddingLeft: `${railLeftPx}px` }}
    >
      <nav
        ref={navRef}
        aria-label={t("chat.milestones.navAria")}
        data-turn-milestone-rail=""
        onMouseEnter={handleOpen}
        onMouseLeave={handleScheduleClose}
        onFocus={handleOpen}
        onBlur={handleBlur}
        onKeyDown={handleKeyDown}
        className="pointer-events-auto relative flex max-h-[65%] items-center"
      >
        {/* 默认收起态：极简竖向刻度轨道 */}
        <div className="flex flex-col items-start gap-1.5 rounded-full px-1.5 py-2 transition-colors hover:bg-raised/60">
          {sampledIndices.map((idx) => {
            const m = milestones[idx];
            const isActive = m.id === activeId;
            const previewText = m.preview || t("chat.milestones.attachmentFallback");
            return (
              <button
                key={m.id}
                type="button"
                data-turn-milestone-tick={m.id}
                aria-label={t("chat.milestones.itemAria", {
                  ordinal: m.ordinal,
                  preview: previewText,
                })}
                onClick={() => handleSelect(m)}
                className="group flex h-2.5 items-center py-0.5 focus:outline-none"
              >
                <span
                  aria-hidden="true"
                  className={[
                    "block h-0.5 rounded-full transition-all",
                    isActive
                      ? "w-4 bg-fg"
                      : m.isLatest
                        ? "w-3.5 bg-blue-500/80 group-hover:w-4 group-hover:bg-blue-500"
                        : "w-2.5 bg-fg-faint/55 group-hover:w-3.5 group-hover:bg-fg-muted",
                  ].join(" ")}
                />
              </button>
            );
          })}
        </div>

        {/* 悬浮 / 聚焦展开态：关键信息浮层清单 */}
        {open && (
          <div
            data-turn-milestone-popover=""
            className="absolute left-full top-1/2 ml-2 flex max-h-[360px] w-64 -translate-y-1/2 flex-col rounded-lg border border-line-strong bg-panel/95 p-2 shadow-lg backdrop-blur-sm"
          >
            <div className="mb-1.5 flex items-center justify-between gap-2 border-b border-line pb-1.5">
              <span className="truncate text-xs font-medium text-fg-muted">
                {t("chat.milestones.header", { count: milestones.length })}
              </span>
              <button
                type="button"
                aria-label={t("chat.milestones.jumpLatestAria")}
                onClick={() => handleSelect(latest)}
                className="shrink-0 rounded border border-line bg-raised/70 px-1.5 py-0.5 text-[11px] font-medium text-blue-500 transition-colors hover:bg-raised"
              >
                {t("chat.milestones.jumpLatest")}
              </button>
            </div>

            {hasOlder && (
              <div className="mb-1 px-1.5 text-[11px] text-fg-faint">
                {t("chat.milestones.olderHint")}
              </div>
            )}

            <div className="flex min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto">
              {milestones.map((m) => {
                const isActive = m.id === activeId;
                const previewText = m.preview || t("chat.milestones.attachmentFallback");
                const meta =
                  m.durationMs !== null
                    ? formatWorkDuration(m.durationMs, locale)
                    : m.startedAt !== null
                      ? formatClockTime(m.startedAt)
                      : null;

                return (
                  <button
                    key={m.id}
                    type="button"
                    data-turn-milestone-item={m.id}
                    aria-current={isActive ? "location" : undefined}
                    onClick={() => handleSelect(m)}
                    className={[
                      "flex w-full items-center gap-1.5 rounded-md px-2 py-1 text-left text-xs transition-colors",
                      isActive
                        ? "bg-raised text-fg"
                        : "text-fg-muted hover:bg-raised/60 hover:text-fg",
                    ].join(" ")}
                  >
                    <span className="shrink-0 font-mono text-[11px] text-fg-faint">
                      #{m.ordinal}
                    </span>
                    <span className="min-w-0 flex-1 truncate">{previewText}</span>
                    {m.isLatest && (
                      <span className="shrink-0 rounded bg-blue-500/15 px-1 py-0.2 text-[10px] font-medium text-blue-500">
                        {t("chat.milestones.latestBadge")}
                      </span>
                    )}
                    {meta && (
                      <span className="shrink-0 text-[10px] text-fg-faint">{meta}</span>
                    )}
                  </button>
                );
              })}
            </div>
          </div>
        )}
      </nav>
    </div>
  );
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx`
Expected: PASS (all 5 tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/TurnMilestoneRail.tsx desktop/src/components/TurnMilestoneRail.test.tsx
git commit -m "feat(desktop): add TurnMilestoneRail hover timeline component"
```

---

### Task 5: 在 `MainLayout` 接入 `TurnMilestoneRail` 并跑通全量验证

**Files:**
- Modify: `desktop/src/components/MainLayout.tsx` (imports + milestone `useMemo` + render `<TurnMilestoneRail>` right after `<ErrorBoundary>` / before `{searchBar}` inside line 1057 relative container)

**Interfaces:**
- Consumes: `extractTurnMilestones` (`desktop/src/lib/turnMilestones.ts`), `TurnMilestoneRail` (`desktop/src/components/TurnMilestoneRail.tsx`), `DEFAULT_LIMITS` (`desktop/src/lib/transcriptWindow.ts`), `transcriptWindowRef`, `transcriptRef`, `current`, `conversation`, `isMobile`.

- [ ] **Step 1: Wire `extractTurnMilestones` and `TurnMilestoneRail` into `desktop/src/components/MainLayout.tsx`**

1. Import `extractTurnMilestones` from `../lib/turnMilestones`, `TurnMilestoneRail` from `./TurnMilestoneRail`, and `DEFAULT_LIMITS` from `../lib/transcriptWindow`.
2. In `MainLayout`, derive `turnMilestones` via `useMemo` with exact mutation-safe dependencies:
```tsx
  const mainItems = current?.session.items ?? EMPTY_ITEMS;
  const mainStructuralVersion = current?.session.structuralVersion ?? 0;
  const mainTextVersion = current?.session.textVersion ?? 0;
  const mainTurnTimings = current?.session.turnTimings;
  const mainActiveTurnId = current?.session.activeTurnId ?? null;
  const turnMilestones = useMemo(
    () =>
      conversation.kind === "main"
        ? extractTurnMilestones(mainItems, {
            turnTimings: mainTurnTimings,
            activeTurnId: mainActiveTurnId,
          })
        : [],
    // `Session.items` 原地变异，依赖 length / structuralVersion / textVersion 触发重算
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [
      conversation.kind,
      mainItems,
      mainItems.length,
      mainStructuralVersion,
      mainTextVersion,
      mainTurnTimings,
      mainActiveTurnId,
    ],
  );
```
3. Right after `</ErrorBoundary>` and before `{searchBar}` (around line 1200 in `MainLayout.tsx`), render:
```tsx
                      {conversation.kind === "main" && (
                        <TurnMilestoneRail
                          milestones={turnMilestones}
                          scrollerRef={transcriptRef}
                          isMobile={isMobile}
                          hasOlder={current?.hasOlder ?? false}
                          onJump={(milestone) => {
                            transcriptWindowRef.current?.requestFocus({
                              index: milestone.index,
                              before: DEFAULT_LIMITS.buffer,
                              after: 3 * DEFAULT_LIMITS.buffer,
                            });
                          }}
                        />
                      )}
```

- [ ] **Step 2: Run TypeScript check, Vitest, and browser layout regression tests**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run src/lib/turnMilestones.test.ts src/components/TurnMilestoneRail.test.tsx src/components/ChatView.test.tsx src/lib/i18n/i18nCoverage.test.ts
```
And run browser layout regression scripts:
```bash
cd desktop && npm run test:browser:composer-alignment && npm run test:browser:transcript-window && npm run test:browser:session-view
```
Expected: All type checks, unit tests, and browser checks PASS with zero regressions.

- [ ] **Step 3: Commit and run project CI**

```bash
git add desktop/src/components/MainLayout.tsx
git commit -m "feat(desktop): mount TurnMilestoneRail in main chat transcript view"
```
Then run `cd yi-agent-rs && just ci-fast` (and `just ci` before merging to `main`).
