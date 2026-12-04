# CoT Collapsed Single-Line Marquee Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Show a single-line vertical fast-scrolling marquee inside collapsed CoT (`ReasoningBlock`) cards while thinking is actively streaming, and collapse back to the minimal `▸ 思考` label with zero height shift once thinking ends.

**Architecture:** Extract pure line-splitting and cursor catch-up logic into `desktop/src/lib/reasoningMarquee.ts`, move `ReasoningBlock` out of `ChatView.tsx` into its own component `desktop/src/components/ReasoningBlock.tsx` reusing the two-row `translateY(-1lh)` track pattern from `RunningMarquee`, and expose `Session.activeReasoningId` so only the live tail CoT block runs the marquee without disturbing `HistoryWindow` memoization.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (semantic tokens in `desktop/src/index.css`), Vitest + `@testing-library/react`, `useSpinPhase` (WAAPI spinner), `prefersReducedMotion`.

## Global Constraints

- Default collapsed, always expandable: `ReasoningBlock` starts collapsed (`expanded === false`) and clicking the header toggles full text visibility.
- Active-only motion: the single-line vertical marquee and 10px spinner render **only** when `streaming === true` and `redacted === false` and `text.trim() !== ""` (spinner still renders when `streaming === true` even if text is empty or expanded; marquee window only renders when `!expanded && streaming && !redacted && text.trim() !== ""`).
- Zero vertical layout shift: collapsed streaming state and collapsed settled state must both keep a single-line height (`py-1 px-2`, `1lh` marquee viewport).
- Accessibility: marquee window and spinner carry `aria-hidden="true"`; toggle button preserves `aria-expanded={expanded}` and accessible name `思考`; `prefers-reduced-motion` disables spinner rotation and CSS `transform` transition (falls back to instant line switch).
- Semantic tokens only: use `border-line`, `bg-line-strong`, `text-fg-subtle`, `text-fg-faint`, `text-fg-muted` — no literal palette colors that break light/dark theme contrast.
- No bare `animate-*` classes: any CSS spin fallback must be prefixed with `motion-safe:` (existing test invariant).
- All frontend unit tests live in `desktop/src/` and run via `cd desktop && npm test`; build check via `cd desktop && npm run build`.

---

### Task 1: Pure Marquee Line-Splitting and Cursor Catch-Up Logic

**Files:**
- Create: `desktop/src/lib/reasoningMarquee.ts`
- Test: `desktop/src/lib/reasoningMarquee.test.ts`

**Interfaces:**
- Consumes: none (pure TypeScript utilities).
- Produces:
  - `export const MAX_LINE_UNITS = 44;`
  - `export const MIN_PUNCT_BREAK_UNITS = 10;`
  - `export function visualUnits(ch: string): number`
  - `export function splitReasoningLines(text: string): string[]`
  - `export function pickNextMarqueeCursor(cursor: number, lineCount: number): number`

- [ ] **Step 1: Write the failing unit tests**

Create `desktop/src/lib/reasoningMarquee.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import {
  pickNextMarqueeCursor,
  splitReasoningLines,
  visualUnits,
} from "./reasoningMarquee";

describe("visualUnits", () => {
  it("counts ASCII printable chars as 1 and CJK chars as 2", () => {
    expect(visualUnits("a")).toBe(1);
    expect(visualUnits(" ")).toBe(1);
    expect(visualUnits("思")).toBe(2);
    expect(visualUnits("。")).toBe(2);
  });
});

describe("splitReasoningLines", () => {
  it("returns empty array for empty or whitespace-only text", () => {
    expect(splitReasoningLines("")).toEqual([]);
    expect(splitReasoningLines("   \n\t\r\n  ")).toEqual([]);
  });

  it("splits on newlines, normalizes horizontal spaces, and skips blank lines", () => {
    expect(splitReasoningLines("第一行\r\n\r\n  第二行   测试  \n第三行")).toEqual([
      "第一行",
      "第二行 测试",
      "第三行",
    ]);
  });

  it("splits after sentence punctuation once minimum visual width is reached", () => {
    const text = "正在检查路由逻辑。接下来核对状态机的边界条件！最后跑测试。";
    expect(splitReasoningLines(text)).toEqual([
      "正在检查路由逻辑。",
      "接下来核对状态机的边界条件！",
      "最后跑测试。",
    ]);
  });

  it("does not split on punctuation when the segment is shorter than 10 visual units", () => {
    // "好。" is 4 visual units (< 10), so it stays attached to the following text.
    const text = "好。继续检查接下来的实现细节。完成";
    expect(splitReasoningLines(text)).toEqual([
      "好。继续检查接下来的实现细节。",
      "完成",
    ]);
  });

  it("soft-splits long English text at word boundary near 44 visual units", () => {
    const text = "checking the session event router carefully before updating the component state";
    const lines = splitReasoningLines(text);
    expect(lines.length).toBeGreaterThanOrEqual(2);
    // Should break on spaces rather than slicing a word in half.
    expect(lines[0]).not.toMatch(/\S-$/);
    expect(lines.join(" ")).toBe(text);
  });

  it("hard-splits long CJK text without punctuation around 44 visual units (22 chars)", () => {
    const text = "这是一段没有任何标点符号的连续中文思考过程用来验证定长切分是否生效";
    const lines = splitReasoningLines(text);
    expect(lines).toEqual([
      "这是一段没有任何标点符号的连续中文思考过程用来",
      "验证定长切分是否生效",
    ]);
  });

  it("keeps earlier lines prefix-stable as new deltas append to the tail", () => {
    const step1 = splitReasoningLines("先读代码结构。正在看");
    const step2 = splitReasoningLines("先读代码结构。正在看 ChatView 组件实现。");
    expect(step1[0]).toBe("先读代码结构。");
    expect(step2[0]).toBe("先读代码结构。");
    expect(step2[1]).toBe("正在看 ChatView 组件实现。");
  });
});

describe("pickNextMarqueeCursor", () => {
  it("stays put when already on the latest line or when list is empty", () => {
    expect(pickNextMarqueeCursor(0, 0)).toBe(0);
    expect(pickNextMarqueeCursor(0, 1)).toBe(0);
    expect(pickNextMarqueeCursor(3, 4)).toBe(3);
  });

  it("advances one line at a time when lag is at most 3", () => {
    expect(pickNextMarqueeCursor(0, 2)).toBe(1); // lag 1
    expect(pickNextMarqueeCursor(0, 3)).toBe(1); // lag 2
    expect(pickNextMarqueeCursor(0, 4)).toBe(1); // lag 3
  });

  it("skips stale intermediate lines when lag exceeds 3, keeping the last 3 lines", () => {
    // lineCount = 10 -> last = 9, lag = 9 > 3 -> jumps to last - 2 = 7
    expect(pickNextMarqueeCursor(0, 10)).toBe(7);
    expect(pickNextMarqueeCursor(7, 10)).toBe(8);
    expect(pickNextMarqueeCursor(8, 10)).toBe(9);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/reasoningMarquee.test.ts`
Expected: FAIL with module `./reasoningMarquee` not found.

- [ ] **Step 3: Write minimal implementation**

Create `desktop/src/lib/reasoningMarquee.ts`:

```ts
/** 单行最大视觉宽度（ASCII 计 1，CJK 等宽字符计 2；44 ≈ 22 个汉字或 44 个英文字符）。 */
export const MAX_LINE_UNITS = 44;

/** 触发句读切分的最小视觉宽度，避免「好。」「1.」这种极短前缀单独占一行。 */
export const MIN_PUNCT_BREAK_UNITS = 10;

/** 定长切分时向前回溯寻找英文单词空格的最大视觉宽度。 */
const WORD_BREAK_LOOKBACK_UNITS = 12;

const SENTENCE_PUNCT = new Set(["。", "！", "？", "；", ".", "!", "?", ";"]);

/** 估算单个字符（码点）的视觉宽度：ASCII 计 1，其余宽字符计 2。 */
export function visualUnits(ch: string): number {
  const cp = ch.codePointAt(0) ?? 0;
  return cp <= 0x7f ? 1 : 2;
}

/**
 * 将原始 CoT 文本切分为单行快翻片段。
 *
 * 规则：
 * 1. 按换行拆段，合并段内连续水平空白并跳过空段；
 * 2. 遇到句末标点且当前行已满 `MIN_PUNCT_BREAK_UNITS` 且后面仍有内容时切分；
 * 3. 累计视觉宽度达到 `MAX_LINE_UNITS` 时切分（优先在末尾 `WORD_BREAK_LOOKBACK_UNITS`
 *    内的空格处断开，避免英文单词腰斩）。
 */
export function splitReasoningLines(text: string): string[] {
  if (!text) return [];
  const paragraphs = text.replace(/\r\n?/g, "\n").split("\n");
  const out: string[] = [];

  for (const raw of paragraphs) {
    const para = raw.replace(/[ \t]+/g, " ").trim();
    if (!para) continue;

    const chars = Array.from(para);
    let buf = "";
    let units = 0;
    let lastSpaceIdx = -1;
    let unitsAtLastSpace = 0;

    for (let i = 0; i < chars.length; i += 1) {
      const ch = chars[i];
      const w = visualUnits(ch);

      // 即将超过行宽上限：先吐出当前行
      if (units + w > MAX_LINE_UNITS && buf.length > 0) {
        if (
          lastSpaceIdx > 0 &&
          units - unitsAtLastSpace <= WORD_BREAK_LOOKBACK_UNITS
        ) {
          const head = buf.slice(0, lastSpaceIdx).trim();
          const tail = buf.slice(lastSpaceIdx + 1);
          if (head) out.push(head);
          buf = tail;
          units = 0;
          for (const tc of Array.from(buf)) units += visualUnits(tc);
        } else {
          const flushed = buf.trim();
          if (flushed) out.push(flushed);
          buf = "";
          units = 0;
        }
        lastSpaceIdx = -1;
        unitsAtLastSpace = 0;
        if (ch === " " && buf.length === 0) continue;
      }

      if (ch === " ") {
        lastSpaceIdx = buf.length;
        unitsAtLastSpace = units;
      }
      buf += ch;
      units += w;

      if (
        SENTENCE_PUNCT.has(ch) &&
        units >= MIN_PUNCT_BREAK_UNITS &&
        i + 1 < chars.length
      ) {
        const flushed = buf.trim();
        if (flushed) out.push(flushed);
        buf = "";
        units = 0;
        lastSpaceIdx = -1;
        unitsAtLastSpace = 0;
        // 跳过标点后的紧邻空格
        if (chars[i + 1] === " ") i += 1;
      }
    }

    const tail = buf.trim();
    if (tail) out.push(tail);
  }

  return out;
}

/**
 * 计算下一次纵向翻页的目标行索引。
 *
 * - 落后 <= 3 行时逐行推进，观感最流畅；
 * - 落后 > 3 行时跳过过旧的中间行，只保留最近 3 行连贯滚过，避免长时间落后实时进度。
 */
export function pickNextMarqueeCursor(cursor: number, lineCount: number): number {
  if (lineCount <= 1) return 0;
  const last = lineCount - 1;
  const clamped = Math.min(Math.max(cursor, 0), last);
  const lag = last - clamped;
  if (lag <= 0) return clamped;
  if (lag <= 3) return clamped + 1;
  return last - 2;
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/reasoningMarquee.test.ts`
Expected: PASS (all tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/reasoningMarquee.ts desktop/src/lib/reasoningMarquee.test.ts
git commit -m "feat(desktop): add CoT reasoning marquee line splitter and cursor catch-up"
```

---

### Task 2: Expose `Session.activeReasoningId` and Close Reasoning Run on Turn End

**Files:**
- Modify: `desktop/src/lib/session.ts:202,431-435,1037-1043`
- Test: `desktop/src/lib/session.test.ts`

**Interfaces:**
- Consumes: existing `Session.openReasoning` and `Session.breakReasoningRun()`.
- Produces: `Session.activeReasoningId: string | null` (readonly getter).

- [ ] **Step 1: Write the failing tests in `desktop/src/lib/session.test.ts`**

Append a new `describe("Session activeReasoningId", ...)` block to `desktop/src/lib/session.test.ts`:

```ts
describe("Session activeReasoningId", () => {
  it("tracks the open reasoning block while deltas stream and clears when answered", () => {
    const s = new Session();
    expect(s.activeReasoningId).toBeNull();

    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t1", text: "first thought", kind: "Content" },
    });
    const blockId = s.items[0].id;
    expect(s.activeReasoningId).toBe(blockId);

    s.apply({
      method: "item/delta",
      params: { thread_id: "t1", item_id: "a1", delta: "answer" },
    });
    expect(s.activeReasoningId).toBeNull();
  });

  it("clears activeReasoningId on turn/completed and clearTurn", () => {
    const s = new Session();
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t1", text: "thinking...", kind: "Content" },
    });
    expect(s.activeReasoningId).not.toBeNull();

    s.apply({
      method: "turn/completed",
      params: { thread_id: "t1", turn_id: "u1", status: "interrupted" },
    });
    expect(s.activeReasoningId).toBeNull();

    // Another turn cleared via clearTurn() (e.g. thread/status/updated: idle)
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t1", text: "more thinking", kind: "Content" },
    });
    expect(s.activeReasoningId).not.toBeNull();

    s.clearTurn();
    expect(s.activeReasoningId).toBeNull();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/session.test.ts -t "Session activeReasoningId"`
Expected: FAIL (`activeReasoningId` is undefined).

- [ ] **Step 3: Implement `activeReasoningId` and close reasoning run on `turn/completed` and `clearTurn()`**

In `desktop/src/lib/session.ts`:

1. Right after `private openReasoning: ReasoningItem | null = null;` (around line 202), add:

```ts
  /** 当前仍在流式接收 `thread/reasoningDelta` 的思考块 id；无进行中思考时为 `null`。 */
  get activeReasoningId(): string | null {
    return this.openReasoning?.id ?? null;
  }
```

2. In `clearTurn()` (around line 431), add `this.breakReasoningRun();`:

```ts
  clearTurn(): void {
    this.turnActive = false;
    this.retrying = null;
    this.breakReasoningRun();
  }
```

3. In `case "turn/completed":` (around line 1037), add `this.breakReasoningRun();`:

```ts
      case "turn/completed":
        this.turnActive = false;
        this.retrying = null;
        this.breakReasoningRun();
        this.lastStatus = notification.params.status;
        this.lastError = notification.params.error ?? null;
        visible = true;
        break;
```

- [ ] **Step 4: Run session tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/session.test.ts`
Expected: PASS (all existing and new session tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/session.ts desktop/src/lib/session.test.ts
git commit -m "feat(desktop): expose Session.activeReasoningId and close reasoning on turn end"
```

---

### Task 3: Extract `ReasoningBlock` Component with Single-Line Vertical Marquee

**Files:**
- Create: `desktop/src/components/ReasoningBlock.tsx`
- Test: `desktop/src/components/ReasoningBlock.test.tsx`

**Interfaces:**
- Consumes:
  - `splitReasoningLines`, `pickNextMarqueeCursor` from `../lib/reasoningMarquee`
  - `prefersReducedMotion` from `../lib/prefersReducedMotion`
  - `supportsWaapi` from `../lib/spinPhase`
  - `useSpinPhase` from `../lib/useSpinPhase`
- Produces:
  - `export function ReasoningBlock({ text, redacted = false, streaming = false }: { text: string; redacted?: boolean; streaming?: boolean }): JSX.Element`

- [ ] **Step 1: Write the failing component tests**

Create `desktop/src/components/ReasoningBlock.test.tsx`:

```tsx
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { ReasoningBlock } from "./ReasoningBlock";

describe("ReasoningBlock", () => {
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("renders minimal collapsed label when settled (streaming=false)", () => {
    render(<ReasoningBlock text="一段历史思考内容。" streaming={false} />);
    const block = screen.getByTestId("reasoning-block");
    expect(block.className).toContain("text-fg-subtle");
    const toggle = screen.getByRole("button", { name: /思考/ });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(block.querySelector("[data-reasoning-marquee]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).toBeNull();
    expect(screen.queryByText("一段历史思考内容。")).toBeNull();
  });

  it("shows single-line marquee and spinner while streaming and collapsed", () => {
    render(<ReasoningBlock text="正在检查 session.ts 里的事件路由逻辑。" streaming={true} />);
    const block = screen.getByTestId("reasoning-block");
    const marquee = block.querySelector("[data-reasoning-marquee]");
    expect(marquee).not.toBeNull();
    expect(marquee?.getAttribute("aria-hidden")).toBe("true");
    expect(block.querySelector("[data-reasoning-spinner]")).not.toBeNull();
    expect(marquee?.textContent).toContain("正在检查 session.ts 里的事件路由逻辑。");
  });

  it("scrolls vertically to new lines as streaming text grows and settles cleanly", () => {
    vi.useFakeTimers();
    const { rerender } = render(
      <ReasoningBlock text="第一段思考内容完成。" streaming={true} />,
    );
    const block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-marquee]")?.textContent).toContain(
      "第一段思考内容完成。",
    );

    rerender(
      <ReasoningBlock
        text="第一段思考内容完成。第二段思考内容正在生成。"
        streaming={true}
      />,
    );
    // Moving phase renders 2-row track with translateY(-1lh)
    const track = block.querySelector("[data-reasoning-track]") as HTMLElement | null;
    expect(track).not.toBeNull();
    expect(track?.style.transform).toBe("translateY(-1lh)");

    // Fallback timer lands on the new line
    act(() => {
      vi.advanceTimersByTime(170);
    });
    expect(block.querySelector("[data-reasoning-marquee]")?.textContent).toBe(
      "第二段思考内容正在生成。",
    );

    // Streaming ends -> marquee and spinner disappear, minimal header remains
    rerender(
      <ReasoningBlock
        text="第一段思考内容完成。第二段思考内容正在生成。"
        streaming={false}
      />,
    );
    expect(block.querySelector("[data-reasoning-marquee]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).toBeNull();
  });

  it("hides marquee when expanded and restores it when collapsed again while streaming", () => {
    render(<ReasoningBlock text="完整思考正文。" streaming={true} />);
    const block = screen.getByTestId("reasoning-block");
    const toggle = screen.getByRole("button", { name: /思考/ });

    expect(block.querySelector("[data-reasoning-marquee]")).not.toBeNull();

    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(block.querySelector("[data-reasoning-marquee]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).not.toBeNull();
    expect(screen.getByText("完整思考正文。")).toBeTruthy();

    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(block.querySelector("[data-reasoning-marquee]")).not.toBeNull();
  });

  it("does not render marquee for redacted or empty text even while streaming", () => {
    const { rerender } = render(<ReasoningBlock text="" streaming={true} />);
    let block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-marquee]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).not.toBeNull();

    rerender(<ReasoningBlock text="secret" redacted={true} streaming={true} />);
    block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-marquee]")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /思考/ }));
    expect(screen.getByText("已加密的思考")).toBeTruthy();
  });

  it("jumps directly to the latest line without transform animation under prefers-reduced-motion", () => {
    vi.spyOn(window, "matchMedia").mockImplementation(
      (query: string) =>
        ({
          matches: query === "(prefers-reduced-motion: reduce)",
          media: query,
          onchange: null,
          addListener: vi.fn(),
          removeListener: vi.fn(),
          addEventListener: vi.fn(),
          removeEventListener: vi.fn(),
          dispatchEvent: vi.fn(),
        }) as unknown as MediaQueryList,
    );

    const { rerender } = render(
      <ReasoningBlock text="第一段思考内容完成。" streaming={true} />,
    );
    rerender(
      <ReasoningBlock
        text="第一段思考内容完成。第二段思考内容正在生成。"
        streaming={true}
      />,
    );
    const block = screen.getByTestId("reasoning-block");
    const track = block.querySelector("[data-reasoning-track]") as HTMLElement | null;
    expect(track?.style.transform).toBe("translateY(0px)");
    expect(track?.style.transition).toBe("none");
    expect(block.querySelector("[data-reasoning-marquee]")?.textContent).toBe(
      "第二段思考内容正在生成。",
    );
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ReasoningBlock.test.tsx`
Expected: FAIL with module `./ReasoningBlock` not found.

- [ ] **Step 3: Implement `desktop/src/components/ReasoningBlock.tsx`**

Create `desktop/src/components/ReasoningBlock.tsx`:

```tsx
import { useEffect, useMemo, useRef, useState } from "react";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import {
  pickNextMarqueeCursor,
  splitReasoningLines,
} from "../lib/reasoningMarquee";
import { supportsWaapi } from "../lib/spinPhase";
import { useSpinPhase } from "../lib/useSpinPhase";

/** 单次向上翻页时长（ms）：干脆紧凑，形成「字跳得很快」的节奏感。 */
const FLIP_DURATION_MS = 110;

/** 兜底落地超时（ms）：防隐藏标签页或跳帧导致 `transitionend` 不触发。 */
const FLIP_FALLBACK_MS = FLIP_DURATION_MS + 50;

/** 上下边缘渐隐遮罩：让顶出顶部与滑入底部的文字自然淡入淡出。 */
const MARQUEE_MASK =
  "linear-gradient(to bottom, transparent 0%, black 18%, black 82%, transparent 100%)";

/**
 * 折叠态 CoT 思考块。
 *
 * - 思考进行中（`streaming === true`）且默认折叠时：单行内联展示 10px 细环旋转标 +
 *   「思考」 + 竖分隔 + 单行纵向快翻走马灯（`1lh` 高，上下渐隐遮罩）。
 * - 思考结束（`streaming === false`）且折叠时：静默收拢回极简 `▸ 思考`，单行高度不变，
 *   零垂直布局抖动。
 * - 点击整条头部随时展开/收起完整思考正文；展开时隐藏单行快翻窗，避免内容重复。
 */
export function ReasoningBlock({
  text,
  redacted = false,
  streaming = false,
}: {
  text: string;
  redacted?: boolean;
  streaming?: boolean;
}) {
  const [expanded, setExpanded] = useState(false);

  const lines = useMemo(
    () => (streaming && !redacted && !expanded ? splitReasoningLines(text) : []),
    [streaming, redacted, expanded, text],
  );
  const showMarquee = streaming && !redacted && !expanded && lines.length > 0;

  const [cursor, setCursor] = useState(() => Math.max(0, lines.length - 1));
  const [phase, setPhase] = useState<"idle" | "moving">("idle");
  const [nextIndex, setNextIndex] = useState(0);

  const spinnerRef = useRef<HTMLSpanElement>(null);
  const reduced = prefersReducedMotion();
  useSpinPhase(spinnerRef, streaming && !reduced);

  // 走马灯隐藏（收拢或展开）时复位阶段，避免下次再显示时卡在半截 moving。
  useEffect(() => {
    if (!showMarquee) {
      setPhase("idle");
      return;
    }
    setCursor((prev) => {
      if (lines.length === 0) return 0;
      return prev >= lines.length ? lines.length - 1 : prev;
    });
  }, [showMarquee, lines.length]);

  // 有新行顶出来时启动一次 110ms 上滑翻页（reduced-motion 直接跳到最新行）。
  useEffect(() => {
    if (!showMarquee || phase !== "idle") return;
    const last = lines.length - 1;
    if (last <= cursor) return;
    if (prefersReducedMotion()) {
      setCursor(last);
      return;
    }
    setNextIndex(pickNextMarqueeCursor(cursor, lines.length));
    setPhase("moving");
  }, [showMarquee, phase, cursor, lines.length]);

  // 兜底定时器：确保隐藏 tab / jsdom 等不触发 transitionend 的环境也能正常落地。
  useEffect(() => {
    if (phase !== "moving") return;
    const timer = setTimeout(() => {
      setCursor(nextIndex);
      setPhase("idle");
    }, FLIP_FALLBACK_MS);
    return () => clearTimeout(timer);
  }, [phase, nextIndex]);

  const finishFlip = () => {
    if (phase !== "moving") return;
    setCursor(nextIndex);
    setPhase("idle");
  };

  const safeCursor = lines.length > 0 ? Math.min(cursor, lines.length - 1) : 0;
  const safeNext = lines.length > 0 ? Math.min(nextIndex, lines.length - 1) : 0;
  const trackRows =
    phase === "moving" ? [lines[safeCursor], lines[safeNext]] : [lines[safeCursor] ?? ""];

  return (
    <div
      data-testid="reasoning-block"
      className={
        showMarquee
          ? "my-1 max-w-[min(100%,34rem)] self-start rounded-md border border-line px-2 py-1 text-xs text-fg-subtle"
          : "my-1 self-start rounded-md border border-line px-2 py-1 text-xs text-fg-subtle"
      }
    >
      <button
        type="button"
        aria-expanded={expanded}
        onClick={() => {
          setExpanded((wasExpanded) => {
            const nextExpanded = !wasExpanded;
            // 从展开切回折叠时直接定位到最新行，避免从第 0 行重播。
            if (!nextExpanded && streaming && !redacted) {
              const currentLines = splitReasoningLines(text);
              setCursor(Math.max(0, currentLines.length - 1));
              setPhase("idle");
            }
            return nextExpanded;
          });
        }}
        className="flex w-full max-w-full items-center gap-1.5 text-left font-medium hover:text-fg-muted"
      >
        <span aria-hidden="true" className="shrink-0">
          {expanded ? "▾" : "▸"}
        </span>
        {streaming && (
          <span
            ref={spinnerRef}
            aria-hidden="true"
            data-reasoning-spinner=""
            className={[
              "size-2.5 shrink-0 rounded-full border-[1.5px] border-line-strong border-t-fg-muted",
              !reduced && !supportsWaapi() ? "motion-safe:animate-spin" : "",
            ]
              .filter(Boolean)
              .join(" ")}
          />
        )}
        <span className="shrink-0">思考</span>
        {showMarquee && (
          <>
            <span
              aria-hidden="true"
              className="h-[0.85em] w-px shrink-0 bg-line-strong/60"
            />
            <span
              aria-hidden="true"
              data-reasoning-marquee=""
              className="relative min-w-0 flex-1 overflow-hidden font-normal text-fg-faint"
              style={{
                height: "1lh",
                maskImage: MARQUEE_MASK,
                WebkitMaskImage: MARQUEE_MASK,
              }}
            >
              <span
                data-reasoning-track=""
                className="block"
                style={{
                  transform: phase === "moving" ? "translateY(-1lh)" : "translateY(0px)",
                  transition:
                    reduced || phase !== "moving"
                      ? "none"
                      : `transform ${FLIP_DURATION_MS}ms ease-out`,
                }}
                onTransitionEnd={phase === "moving" ? finishFlip : undefined}
              >
                {trackRows.map((row, idx) => (
                  <span
                    key={`${safeCursor}-${idx}`}
                    className="block truncate whitespace-nowrap"
                    style={{ height: "1lh" }}
                  >
                    {row}
                  </span>
                ))}
              </span>
            </span>
          </>
        )}
      </button>
      {expanded && (
        <div className="mt-1 whitespace-pre-wrap">
          {redacted ? "已加密的思考" : text !== "" ? text : "已推理（无明文）"}
        </div>
      )}
    </div>
  );
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/ReasoningBlock.test.tsx`
Expected: PASS (all 6 tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ReasoningBlock.tsx desktop/src/components/ReasoningBlock.test.tsx
git commit -m "feat(desktop): add ReasoningBlock component with collapsed vertical marquee"
```

---

### Task 4: Wire `ReasoningBlock` and `activeReasoningId` into `ChatView` and `App`

**Files:**
- Modify: `desktop/src/components/ChatView.tsx:59-99,145-378,505-560,1266-1278`
- Modify: `desktop/src/App.tsx:5647-5665`
- Test: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes:
  - `ReasoningBlock` from `./ReasoningBlock`
  - `Session.activeReasoningId` from `../lib/session`
- Produces:
  - `ChatView` optional prop `activeReasoningId?: string | null` (defaults to `null`).

- [ ] **Step 1: Write the failing test in `desktop/src/components/ChatView.test.tsx`**

Inside `describe("ChatView reasoning", ...)` (right after line 479), add:

```tsx
  it("passes streaming=true only to the active tail reasoning block and collapses marquee when settled", () => {
    const oldBlock = { type: "reasoning", id: "r0", text: "历史思考内容。" };
    const activeBlock = { type: "reasoning", id: "r1", text: "正在高速推理这段逻辑。" };
    const { rerender } = render(
      <ChatView
        items={[oldBlock, activeBlock] as unknown as (Item | NoticeItem)[]}
        activeReasoningId="r1"
      />,
    );
    const blocks = screen.getAllByTestId("reasoning-block");
    expect(blocks).toHaveLength(2);
    // 历史块不显示走马灯
    expect(blocks[0].querySelector("[data-reasoning-marquee]")).toBeNull();
    // 尾部活跃块显示走马灯
    expect(blocks[1].querySelector("[data-reasoning-marquee]")?.textContent).toContain(
      "正在高速推理这段逻辑。",
    );

    // 思考结束后（activeReasoningId 变为 null）即使文本没变，尾部块也立刻收拢
    rerender(
      <ChatView
        items={[oldBlock, activeBlock] as unknown as (Item | NoticeItem)[]}
        activeReasoningId={null}
      />,
    );
    const settledBlocks = screen.getAllByTestId("reasoning-block");
    expect(settledBlocks[1].querySelector("[data-reasoning-marquee]")).toBeNull();
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx -t "passes streaming=true only to the active tail reasoning block"`
Expected: FAIL (`activeReasoningId` is not handled yet; marquee element is null).

- [ ] **Step 3: Wire `ReasoningBlock` and `activeReasoningId` in `ChatView.tsx` and `App.tsx`**

1. In `desktop/src/components/ChatView.tsx`:
   - Import `ReasoningBlock` from `"./ReasoningBlock"` and remove the inline `function ReasoningBlock(...)` (lines 59–99).
   - Add `streaming?: boolean` prop (default `false`) to `ChatItem`, pass `streaming={streaming}` to `<ReasoningBlock text={text} streaming={streaming} />` (note: pass `text` prop, not `item.text`, so in-place appends always match memoized `text`), and include `prev.streaming === next.streaming` in `ChatItem`'s memo comparator.
   - Add `activeReasoningId?: string | null` to `LiveTail` and pass `streaming={activeReasoningId !== null && item.id === activeReasoningId}` to `<ChatItem ... />`.
   - Add `activeReasoningId?: string | null` (default `null`) to `ChatView` props and pass `activeReasoningId={activeReasoningId}` to `<LiveTail ... />`.
   - Leave `HistoryWindow` untouched (`streaming` defaults to `false`).

2. In `desktop/src/App.tsx` (around line 5662, inside the main `<ChatView>`):
   - Add `activeReasoningId={current?.session.activeReasoningId ?? null}`.

- [ ] **Step 4: Run tests and TypeScript build**

Run:
```bash
cd desktop && npx vitest run src/components/ChatView.test.tsx src/components/ReasoningBlock.test.tsx src/lib/reasoningMarquee.test.ts src/lib/session.test.ts
cd desktop && npm test && npm run build
```
Expected: All tests PASS and `npm run build` exits 0.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx desktop/src/App.tsx
git commit -m "feat(desktop): wire activeReasoningId into ChatView LiveTail for CoT marquee"
```

---

### Task 5: Visual Verification in Headless Chrome (Dark & Light Themes)

**Files:**
- Optional fixture update if needed under `desktop/scripts/` or `desktop/src/` only if `ui-screenshot` lacks a reasoning fixture; otherwise capture existing `session-view` / `stream-live` fixture.

- [ ] **Step 1: Load the `ui-screenshot` skill and capture screenshots**

Follow `.yi-agent/skills/ui-screenshot/SKILL.md` to capture PNG screenshots in both dark and light themes covering:
1. Streaming collapsed CoT card (single-line height, 10px spinner, `思考`, divider, marquee text with vertical fade mask).
2. Settled collapsed CoT card (`▸ 思考` minimal pill, same single-line height).
3. Expanded CoT card (full text visible, no duplicate marquee).

- [ ] **Step 2: Inspect screenshots with `view_image`**

Verify:
- No text clipping, overlap, or flex collapse;
- Marquee height is strictly 1 line (`1lh`) and matches settled collapsed height;
- Contrast in both dark and light themes is crisp and readable.
- Fix any visual defect found, re-run `cd desktop && npm test && npm run build`, and re-verify.
