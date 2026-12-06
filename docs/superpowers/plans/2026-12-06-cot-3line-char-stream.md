# CoT 折叠态三行逐字高速吐出（聚光前沿 + 字元微弹入）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Upgrade `ReasoningBlock` from a single-line sentence-flipping marquee to a 3-line preview card with 60fps adaptive character-by-character streaming, spotlight trailing highlight, per-character pop-in animation, smooth 4-row vertical push-up, and a unified two-state toggle (3-line preview <-> full text) that preserves the last 3 lines when settled.

**Architecture:** Extract pure streaming/layout logic into `desktop/src/lib/reasoningStream.ts` (visual-width soft wrapping to 64 units, adaptive `rAF` reveal step + end-of-stream flush, and trailing highlight/fresh-char slicing). Refactor `desktop/src/components/ReasoningBlock.tsx` to drive `revealedCount` via `requestAnimationFrame` only while actively streaming/flushing (zero `rAF` for settled/history cards), render a 1-3 line viewport with a 4-row `translateY(-1lh)` push-up track and top fog mask when overflowing 3 lines, and add `.cot-char-pop` keyframes to `desktop/src/index.css`.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`@theme inline` semantic tokens), Vitest + Testing Library (`jsdom`), Vite, headless Chrome CDP geometry check (`desktop/scripts/browser/reasoning-marquee-check.mjs`).

## Global Constraints

- Minimalist aesthetic: no extra counters, token/sec badges, or decorative bars — convey high reasoning speed purely through character reveal cadence, spotlight brightness trail, subtle 2px pop-in, and thin cursor.
- Unified two-state toggle across all cards (streaming, just-settled, and historical): default collapsed = 3-line preview (1–3 lines natural height when `<= 3` lines, locked `3lh` when `> 3` lines); clicking toggles expanded full text <-> 3-line preview.
- Settled cards keep the last 3 lines statically in `text-fg-faint` with zero `rAF`, zero spinner, zero cursor, zero highlight trail, and zero vertical height jump on `streaming: true -> false`.
- Top fade mask `linear-gradient(to bottom, transparent 0%, black 38%, black 100%)` is applied ONLY when total lines `> 3` (or during 4-row push-up); never applied when `<= 3` lines with no hidden lines above.
- Empty (`text.trim() === ""`) or `redacted === true` cards hide the 3-line preview viewport and show only the header (`▸ [◌] 思考` or `▸ 思考`).
- Accessibility: preview viewport and spinner carry `aria-hidden="true"`; toggle button carries `aria-expanded={expanded}`; `prefers-reduced-motion` disables spinner rotation, `rAF` stepping, `.cot-char-pop`, spotlight trail, and `translateY(-1lh)` transition.
- Semantic color tokens only (`text-fg`, `text-fg-muted`, `text-fg-subtle`, `text-fg-faint`, `border-line`, `border-line-strong`, `bg-fg-muted/80`) — must pass in both dark and light themes.
- Expanded body `<div>` must NOT be inside the toggle `<button>` so users can select and copy CoT text freely.

---

### Task 1: Pure Streaming & Wrapping Engine (`desktop/src/lib/reasoningStream.ts`)

**Files:**
- Create: `desktop/src/lib/reasoningStream.ts`
- Test: `desktop/src/lib/reasoningStream.test.ts`
- Delete (in Task 4 after `ReasoningBlock.tsx` stops importing it): `desktop/src/lib/reasoningMarquee.ts`, `desktop/src/lib/reasoningMarquee.test.ts`

**Interfaces:**
- Produces:
  - `export const MAX_LINE_UNITS = 64;`
  - `export const PREVIEW_LINES = 3;`
  - `export interface WrappedLine { text: string; startChar: number; endChar: number; }`
  - `export interface TailSlices { base: string; warm: string; bright: string; fresh: Array<{ ch: string; key: number }>; }`
  - `export function visualUnits(ch: string): number`
  - `export function wrapReasoningLines(text: string, maxUnits?: number): WrappedLine[]`
  - `export function computeRevealStep(backlog: number, flushing: boolean): number`
  - `export function sliceHighlightTail(line: WrappedLine, freshFromGlobalChar: number): TailSlices`

- [ ] **Step 1: Write the failing unit tests in `desktop/src/lib/reasoningStream.test.ts`**

```ts
import { describe, expect, it } from "vitest";
import {
  MAX_LINE_UNITS,
  computeRevealStep,
  sliceHighlightTail,
  visualUnits,
  wrapReasoningLines,
} from "./reasoningStream";

describe("visualUnits", () => {
  it("counts ASCII as 1 and CJK/wide chars as 2", () => {
    expect(visualUnits("a")).toBe(1);
    expect(visualUnits(" ")).toBe(1);
    expect(visualUnits("思")).toBe(2);
    expect(visualUnits("。")).toBe(2);
  });
});

describe("wrapReasoningLines", () => {
  it("returns empty array for empty or whitespace-only text", () => {
    expect(wrapReasoningLines("")).toEqual([]);
    expect(wrapReasoningLines("   \n\t\r\n  ")).toEqual([]);
  });

  it("splits on explicit newlines, normalizes horizontal spaces, and skips blank paragraphs", () => {
    const lines = wrapReasoningLines("第一段   逻辑\n\n第二段\t检查");
    expect(lines.map((l) => l.text)).toEqual(["第一段 逻辑", "第二段 检查"]);
  });

  it("does NOT break early on sentence punctuation before reaching maxUnits", () => {
    const text = "第一步。第二步。第三步！";
    const lines = wrapReasoningLines(text, MAX_LINE_UNITS);
    expect(lines).toHaveLength(1);
    expect(lines[0].text).toBe(text);
  });

  it("wraps long CJK paragraphs cleanly at maxUnits", () => {
    // 40 CJK chars = 80 units -> with maxUnits=64, 32 chars on line 1, 8 on line 2
    const text = "思".repeat(40);
    const lines = wrapReasoningLines(text, 64);
    expect(lines).toHaveLength(2);
    expect(Array.from(lines[0].text)).toHaveLength(32);
    expect(Array.from(lines[1].text)).toHaveLength(8);
  });

  it("prefers breaking at nearby English word spaces without splitting words", () => {
    const text = "checking the reasoning stream implementation details carefully now";
    const lines = wrapReasoningLines(text, 30);
    expect(lines.length).toBeGreaterThanOrEqual(2);
    for (const line of lines) {
      expect(line.text.startsWith(" ")).toBe(false);
      expect(line.text.endsWith(" ")).toBe(false);
    }
    expect(lines[0].text).toBe("checking the reasoning stream");
  });

  it("preserves prefix stability as characters are appended one by one", () => {
    const full =
      "正在检查 session.ts 里的事件路由逻辑，准备确认三行预览窗在满行上推时不会改动前面已经折好的行内容。";
    const chars = Array.from(full);
    let prevLines = wrapReasoningLines("", 32);
    for (let i = 1; i <= chars.length; i += 1) {
      const nextLines = wrapReasoningLines(chars.slice(0, i).join(""), 32);
      // Every completed line (all except possibly the last) must stay unchanged
      for (let row = 0; row < prevLines.length - 1; row += 1) {
        expect(nextLines[row].text).toBe(prevLines[row].text);
        expect(nextLines[row].startChar).toBe(prevLines[row].startChar);
      }
      prevLines = nextLines;
    }
  });

  it("tracks monotonically increasing startChar/endChar codepoint indices", () => {
    const lines = wrapReasoningLines("第一行内容。\n第二行内容。", 64);
    expect(lines).toHaveLength(2);
    expect(lines[0].startChar).toBe(0);
    expect(lines[0].endChar).toBe(Array.from(lines[0].text).length);
    expect(lines[1].startChar).toBe(lines[0].endChar);
    expect(lines[1].endChar).toBe(
      lines[0].endChar + Array.from(lines[1].text).length,
    );
  });
});

describe("computeRevealStep", () => {
  it("returns 0 when backlog <= 0", () => {
    expect(computeRevealStep(0, false)).toBe(0);
    expect(computeRevealStep(-3, false)).toBe(0);
    expect(computeRevealStep(0, true)).toBe(0);
  });

  it("reveals 1 char/frame for small backlog and scales smoothly up to 8", () => {
    expect(computeRevealStep(1, false)).toBe(1);
    expect(computeRevealStep(6, false)).toBe(1);
    expect(computeRevealStep(7, false)).toBe(2);
    expect(computeRevealStep(12, false)).toBe(2);
    expect(computeRevealStep(24, false)).toBe(4);
    expect(computeRevealStep(60, false)).toBe(8);
    expect(computeRevealStep(240, false)).toBe(8);
  });

  it("jumps forward when backlog exceeds 240 leaving 40 chars to animate", () => {
    expect(computeRevealStep(300, false)).toBe(260);
  });

  it("flushes <= 40 remaining chars rapidly and snaps > 40 immediately", () => {
    expect(computeRevealStep(10, true)).toBe(4);
    expect(computeRevealStep(40, true)).toBe(10);
    expect(computeRevealStep(41, true)).toBe(41);
    expect(computeRevealStep(2, true)).toBe(2);
  });
});

describe("sliceHighlightTail", () => {
  it("splits a long line into base, warm (3), bright, and fresh chars with global keys", () => {
    const line = { text: "abcdefghij", startChar: 100, endChar: 110 };
    // Last 2 chars ("ij", global 108..110) are fresh
    const slices = sliceHighlightTail(line, 108);
    expect(slices.base).toBe("abcd");
    expect(slices.warm).toBe("efg");
    expect(slices.bright).toBe("h");
    expect(slices.fresh).toEqual([
      { ch: "i", key: 108 },
      { ch: "j", key: 109 },
    ]);
  });

  it("handles short lines and fresh counts exceeding 3 without overlapping slices", () => {
    const line = { text: "你好世界", startChar: 0, endChar: 4 };
    const slices = sliceHighlightTail(line, 0);
    expect(slices.base).toBe("");
    expect(slices.warm).toBe("");
    expect(slices.bright).toBe("");
    expect(slices.fresh.map((f) => f.ch).join("")).toBe("你好世界");
  });

  it("produces no fresh chars when freshFromGlobalChar >= endChar", () => {
    const line = { text: "abcdefgh", startChar: 10, endChar: 18 };
    const slices = sliceHighlightTail(line, 18);
    expect(slices.base).toBe("ab");
    expect(slices.warm).toBe("cde");
    expect(slices.bright).toBe("fgh");
    expect(slices.fresh).toEqual([]);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/reasoningStream.test.ts`
Expected: FAIL — `Cannot find module './reasoningStream'`.

- [ ] **Step 3: Implement `desktop/src/lib/reasoningStream.ts`**

```ts
/** 单行最大视觉宽度（ASCII 计 1，CJK 宽字符计 2；64 ≈ 32 个汉字或 64 个英文字符，贴合 38rem 容器）。 */
export const MAX_LINE_UNITS = 64;

/** 折叠态预览视窗最多展示的行数。 */
export const PREVIEW_LINES = 3;

/** 软折行时向前回溯寻找英文单词空格的最大视觉宽度。 */
const WORD_BREAK_LOOKBACK_UNITS = 14;

/** 正常流式单帧最大步长（~480 字/秒）。 */
const MAX_STREAM_STEP = 8;

/** 积压超过此阈值（例如切回后台标签页）时快进到距末尾保留区。 */
const CATCHUP_THRESHOLD = 240;

/** 快进与结束冲刷共同使用的尾部保留字数上限。 */
const TAIL_RESERVE_CHARS = 40;

/** 聚光前沿总宽度（warm 3 字 + bright/fresh 最多 3 字以上）。 */
const SPOTLIGHT_TAIL_CHARS = 6;
const BRIGHT_TAIL_CHARS = 3;

export interface WrappedLine {
  text: string;
  /** 本行首字符在规范化输出流中的码点起始偏移（用于稳定 React key）。 */
  startChar: number;
  /** 本行尾字符之后的码点偏移（`startChar + Array.from(text).length`）。 */
  endChar: number;
}

export interface TailSlices {
  base: string;
  warm: string;
  bright: string;
  fresh: Array<{ ch: string; key: number }>;
}

/** 估算单个字符（码点）的视觉宽度：ASCII 计 1，其余宽字符计 2。 */
export function visualUnits(ch: string): number {
  const cp = ch.codePointAt(0) ?? 0;
  return cp <= 0x7f ? 1 : 2;
}

/**
 * 将 CoT 文本按自然段落与视觉宽度软折行。
 *
 * 规则：
 * 1. 统一 `\r\n` 为 `\n`，按换行分原始段落；
 * 2. 合并段内连续水平空白并跳过空段；
 * 3. 不在句号处提前断行，仅在视觉宽度将超出 `maxUnits` 时折行（优先在末尾
 *    `WORD_BREAK_LOOKBACK_UNITS` 内的空格处断词，避免英文单词腰斩）。
 */
export function wrapReasoningLines(
  text: string,
  maxUnits: number = MAX_LINE_UNITS,
): WrappedLine[] {
  if (!text) return [];
  const paragraphs = text.replace(/\r\n?/g, "\n").split("\n");
  const out: WrappedLine[] = [];
  let charOffset = 0;

  const pushLine = (rawLine: string) => {
    const trimmed = rawLine.trim();
    if (!trimmed) return;
    const len = Array.from(trimmed).length;
    out.push({
      text: trimmed,
      startChar: charOffset,
      endChar: charOffset + len,
    });
    charOffset += len;
  };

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

      if (units + w > maxUnits && buf.length > 0) {
        if (
          lastSpaceIdx > 0 &&
          units - unitsAtLastSpace <= WORD_BREAK_LOOKBACK_UNITS
        ) {
          const head = buf.slice(0, lastSpaceIdx);
          const tail = buf.slice(lastSpaceIdx + 1);
          pushLine(head);
          buf = tail;
          units = 0;
          for (const tc of Array.from(buf)) units += visualUnits(tc);
        } else {
          pushLine(buf);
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
    }

    pushLine(buf);
  }

  return out;
}

/**
 * 计算下一帧 `rAF` 应推进的字符数（码点）。
 *
 * - 正常流式：积压少时 1 字/帧（~60 字/秒），积压多时按 `ceil(backlog / 6)`
 *   平滑提速至最多 8 字/帧；超过 240 字时快进至距末尾 40 字。
 * - 结束冲刷：残余 `<= 40` 字时在 ~60–120ms 内冲刷完；`> 40` 字直接落地到末尾。
 */
export function computeRevealStep(backlog: number, flushing: boolean): number {
  if (backlog <= 0) return 0;
  if (flushing) {
    if (backlog > TAIL_RESERVE_CHARS) return backlog;
    return Math.min(backlog, Math.max(4, Math.ceil(backlog / 4)));
  }
  if (backlog > CATCHUP_THRESHOLD) {
    return backlog - TAIL_RESERVE_CHARS;
  }
  return Math.min(
    backlog,
    Math.min(MAX_STREAM_STEP, Math.max(1, Math.ceil(backlog / 6))),
  );
}

/**
 * 将末行文本切分为四段以渲染聚光前沿与字元微弹入：
 * - `base`：静默正文（`text-fg-faint`）
 * - `warm`：回落过渡（`text-fg-subtle`）
 * - `bright`：次亮尾迹（`text-fg-muted`）
 * - `fresh`：本帧新蹦出的字符（`text-fg` + `.cot-char-pop`，带全局稳定 `key`）
 */
export function sliceHighlightTail(
  line: WrappedLine,
  freshFromGlobalChar: number,
): TailSlices {
  const chars = Array.from(line.text);
  const len = chars.length;
  if (len === 0) {
    return { base: "", warm: "", bright: "", fresh: [] };
  }

  const freshStartLocal = Math.min(
    len,
    Math.max(0, freshFromGlobalChar - line.startChar),
  );
  const brightStartLocal = Math.min(
    freshStartLocal,
    Math.max(0, len - BRIGHT_TAIL_CHARS),
  );
  const warmStartLocal = Math.min(
    brightStartLocal,
    Math.max(0, len - SPOTLIGHT_TAIL_CHARS),
  );

  const fresh: Array<{ ch: string; key: number }> = [];
  for (let i = freshStartLocal; i < len; i += 1) {
    fresh.push({ ch: chars[i], key: line.startChar + i });
  }

  return {
    base: chars.slice(0, warmStartLocal).join(""),
    warm: chars.slice(warmStartLocal, brightStartLocal).join(""),
    bright: chars.slice(brightStartLocal, freshStartLocal).join(""),
    fresh,
  };
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/reasoningStream.test.ts`
Expected: PASS (all tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/reasoningStream.ts desktop/src/lib/reasoningStream.test.ts
git commit -m "feat(desktop): add 3-line soft wrap and adaptive char reveal helpers"
```

---

### Task 2: Character Pop-In CSS Keyframe (`desktop/src/index.css`)

**Files:**
- Modify: `desktop/src/index.css` (append at end of file after `@keyframes compact-indeterminate`)

**Interfaces:**
- Produces: CSS class `.cot-char-pop` with `@keyframes cot-char-pop` (75ms `ease-out`, `opacity: 0 -> 1`, `translateY(2px -> 0)`), disabled under `@media (prefers-reduced-motion: reduce)`.

- [ ] **Step 1: Inspect the tail of `desktop/src/index.css`**

Run: `tail -n 30 desktop/src/index.css`
Expected: See `@keyframes compact-indeterminate` and reduced-motion rules at the end of `desktop/src/index.css`.

- [ ] **Step 2: Add `@keyframes cot-char-pop` and `.cot-char-pop` to `desktop/src/index.css`**

Append to the end of `desktop/src/index.css`:

```css
/* CoT 折叠态三行逐字吐出：刚蹦出的字符 75ms 微位移淡入，强化高速推理颗粒感。 */
@keyframes cot-char-pop {
  from {
    opacity: 0;
    transform: translateY(2px);
  }
  to {
    opacity: 1;
    transform: translateY(0);
  }
}

.cot-char-pop {
  display: inline-block;
  animation: cot-char-pop 75ms ease-out both;
}

@media (prefers-reduced-motion: reduce) {
  .cot-char-pop {
    animation: none;
  }
}
```

- [ ] **Step 3: Verify Tailwind/Vite CSS build succeeds**

Run: `cd desktop && npm run build`
Expected: Build exits 0 with no CSS errors.

- [ ] **Step 4: Commit**

```bash
git add desktop/src/index.css
git commit -m "style(desktop): add cot-char-pop keyframe for char-by-char CoT streaming"
```

---

### Task 3: Refactor `ReasoningBlock` for 3-Line Char-by-Char Streaming (`desktop/src/components/ReasoningBlock.tsx`)

**Files:**
- Modify: `desktop/src/components/ReasoningBlock.tsx`
- Modify: `desktop/src/components/ReasoningBlock.test.tsx`

**Interfaces:**
- Consumes from Task 1:
  - `PREVIEW_LINES`, `computeRevealStep`, `sliceHighlightTail`, `wrapReasoningLines`, `type WrappedLine` from `../lib/reasoningStream`
- Consumes from Task 2:
  - `.cot-char-pop` CSS class from `../index.css`
- Preserves existing props & data attributes (with updated preview attributes):
  - `ReasoningBlock({ text, redacted = false, streaming = false })`
  - `data-testid="reasoning-block"`
  - `data-reasoning-spinner=""` (present when `streaming === true`)
  - `data-reasoning-preview=""` (present when collapsed and `!redacted && visibleLines.length > 0`)
  - `data-reasoning-track=""` (inner vertical sliding track)
  - `data-reasoning-cursor=""` (thin `1.5px` trailing cursor, present only while actively streaming/flushing and `!reduced`)
  - `data-reasoning-fresh=""` (marks freshly popped character spans)
  - `data-reasoning-masked="true" | "false"` (explicitly exposes whether top fade mask is active so tests and browser checks can assert it deterministically)

- [ ] **Step 1: Rewrite `desktop/src/components/ReasoningBlock.test.tsx` to specify the new behavior**

```tsx
/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { ReasoningBlock } from "./ReasoningBlock";

function mockRafQueue() {
  const callbacks: FrameRequestCallback[] = [];
  const spy = vi
    .spyOn(window, "requestAnimationFrame")
    .mockImplementation((cb: FrameRequestCallback) => {
      callbacks.push(cb);
      return callbacks.length;
    });
  const cancelSpy = vi
    .spyOn(window, "cancelAnimationFrame")
    .mockImplementation(() => {});
  const flushFrame = (count = 1) => {
    for (let i = 0; i < count; i += 1) {
      const next = callbacks.shift();
      if (!next) break;
      act(() => {
        next(performance.now());
      });
    }
  };
  return { spy, cancelSpy, callbacks, flushFrame };
}

describe("ReasoningBlock", () => {
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("renders static 3-line preview for settled/history block without scheduling rAF", () => {
    const rafSpy = vi.spyOn(window, "requestAnimationFrame");
    render(
      <ReasoningBlock
        text={"第一行历史思考。\n第二行历史思考。\n第三行历史思考。\n第四行历史思考。"}
        streaming={false}
      />,
    );
    const block = screen.getByTestId("reasoning-block");
    const toggle = screen.getByRole("button", { name: /思考/ });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(block.querySelector("[data-reasoning-spinner]")).toBeNull();
    expect(block.querySelector("[data-reasoning-cursor]")).toBeNull();

    const preview = block.querySelector("[data-reasoning-preview]");
    expect(preview).not.toBeNull();
    expect(preview?.getAttribute("aria-hidden")).toBe("true");
    expect(preview?.getAttribute("data-reasoning-masked")).toBe("true");
    expect(preview?.textContent).toContain("第二行历史思考。");
    expect(preview?.textContent).toContain("第三行历史思考。");
    expect(preview?.textContent).toContain("第四行历史思考。");
    expect(preview?.textContent).not.toContain("第一行历史思考。");
    expect(rafSpy).not.toHaveBeenCalled();
  });

  it("does not apply top fade mask when total lines <= 3", () => {
    render(<ReasoningBlock text={"短思考第一行。\n短思考第二行。"} streaming={false} />);
    const block = screen.getByTestId("reasoning-block");
    const preview = block.querySelector("[data-reasoning-preview]");
    expect(preview).not.toBeNull();
    expect(preview?.getAttribute("data-reasoning-masked")).toBe("false");
    expect(preview?.textContent).toContain("短思考第一行。");
    expect(preview?.textContent).toContain("短思考第二行。");
  });

  it("reveals characters via rAF with fresh pop-in spans and trailing cursor while streaming", () => {
    const { flushFrame } = mockRafQueue();
    const { rerender } = render(<ReasoningBlock text="" streaming={true} />);
    const block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-preview]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).not.toBeNull();

    rerender(<ReasoningBlock text="你好世界" streaming={true} />);
    // Frame 1: backlog = 4 -> reveals 1 char ("你")
    flushFrame(1);
    const preview = block.querySelector("[data-reasoning-preview]");
    expect(preview?.textContent).toBe("你");
    expect(block.querySelectorAll("[data-reasoning-fresh]").length).toBe(1);
    expect(block.querySelector("[data-reasoning-cursor]")).not.toBeNull();

    // Frame 2..4: reveals remaining 3 chars one by one
    flushFrame(3);
    expect(preview?.textContent).toBe("你好世界");
  });

  it("keeps last 3 lines statically and removes cursor/spinner after streaming settles", () => {
    const { flushFrame } = mockRafQueue();
    const text = "第一行。\n第二行。\n第三行。\n第四行。";
    const { rerender } = render(<ReasoningBlock text="" streaming={true} />);
    rerender(<ReasoningBlock text={text} streaming={true} />);
    // Advance partially so some backlog remains when streaming ends
    flushFrame(2);

    rerender(<ReasoningBlock text={text} streaming={false} />);
    // Flush remaining frames (<= 40 chars flushes rapidly)
    flushFrame(10);

    const block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-spinner]")).toBeNull();
    expect(block.querySelector("[data-reasoning-cursor]")).toBeNull();
    expect(block.querySelectorAll("[data-reasoning-fresh]").length).toBe(0);
    const preview = block.querySelector("[data-reasoning-preview]");
    expect(preview).not.toBeNull();
    expect(preview?.textContent).toContain("第二行。");
    expect(preview?.textContent).toContain("第三行。");
    expect(preview?.textContent).toContain("第四行。");
    expect(preview?.textContent).not.toContain("第一行。");
  });

  it("triggers 4-row vertical push-up animation when a 4th line appears", () => {
    vi.useFakeTimers();
    const { flushFrame } = mockRafQueue();
    const initial = "第一行内容。\n第二行内容。\n第三行内容。";
    const { rerender } = render(<ReasoningBlock text={initial} streaming={true} />);
    const block = screen.getByTestId("reasoning-block");

    rerender(
      <ReasoningBlock text={`${initial}\n第四行内容。`} streaming={true} />,
    );
    flushFrame(6);

    const track = block.querySelector("[data-reasoning-track]") as HTMLElement | null;
    expect(track).not.toBeNull();
    expect(track?.style.transform).toBe("translateY(-1lh)");

    act(() => {
      vi.advanceTimersByTime(150);
    });
    expect(track?.style.transform).toBe("translateY(0px)");
    expect(block.querySelector("[data-reasoning-preview]")?.textContent).toContain(
      "第四行内容。",
    );
    expect(block.querySelector("[data-reasoning-preview]")?.textContent).not.toContain(
      "第一行内容。",
    );
  });

  it("toggles between 3-line preview and expanded full text without replaying history on collapse", () => {
    const { flushFrame } = mockRafQueue();
    const text = "第一行。\n第二行。\n第三行。\n第四行。";
    const { rerender } = render(<ReasoningBlock text={text} streaming={true} />);
    const block = screen.getByTestId("reasoning-block");
    const toggle = screen.getByRole("button", { name: /思考/ });

    expect(block.querySelector("[data-reasoning-preview]")).not.toBeNull();

    // Expand -> preview hidden, full text shown outside toggle button
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(block.querySelector("[data-reasoning-preview]")).toBeNull();
    const body = screen.getByText(/第一行。/);
    expect(body.closest("button")).toBeNull();

    // New text arrives while expanded
    const grown = `${text}\n第五行。`;
    rerender(<ReasoningBlock text={grown} streaming={true} />);

    // Collapse -> immediately at latest text without replaying from char 0
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    const preview = block.querySelector("[data-reasoning-preview]");
    expect(preview).not.toBeNull();
    expect(preview?.textContent).toContain("第五行。");
    flushFrame(1);
    expect(preview?.textContent).toContain("第五行。");
  });

  it("hides preview for empty or redacted blocks even while streaming", () => {
    const { rerender } = render(<ReasoningBlock text="" streaming={true} />);
    let block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-preview]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).not.toBeNull();

    rerender(<ReasoningBlock text="secret" redacted={true} streaming={true} />);
    block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-preview]")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /思考/ }));
    expect(screen.getByText("已加密的思考")).toBeTruthy();
  });

  it("skips rAF stepping, pop-in, and push-up transform under prefers-reduced-motion", () => {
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
    const rafSpy = vi.spyOn(window, "requestAnimationFrame");

    const { rerender } = render(
      <ReasoningBlock text={"一\n二\n三"} streaming={true} />,
    );
    rerender(<ReasoningBlock text={"一\n二\n三\n四"} streaming={true} />);

    const block = screen.getByTestId("reasoning-block");
    const track = block.querySelector("[data-reasoning-track]") as HTMLElement | null;
    expect(track?.style.transform).toBe("translateY(0px)");
    expect(track?.style.transition).toBe("none");
    expect(block.querySelector("[data-reasoning-cursor]")).toBeNull();
    expect(block.querySelectorAll("[data-reasoning-fresh]").length).toBe(0);
    expect(block.querySelector("[data-reasoning-preview]")?.textContent).toContain("四");
    expect(rafSpy).not.toHaveBeenCalled();
  });
});
```

- [ ] **Step 2: Run test to verify it fails against the old single-line implementation**

Run: `cd desktop && npx vitest run src/components/ReasoningBlock.test.tsx`
Expected: FAIL — `data-reasoning-preview` not found, settled preview missing.

- [ ] **Step 3: Implement the new `desktop/src/components/ReasoningBlock.tsx`**

```tsx
import { useEffect, useMemo, useRef, useState } from "react";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import {
  PREVIEW_LINES,
  computeRevealStep,
  sliceHighlightTail,
  wrapReasoningLines,
  type WrappedLine,
} from "../lib/reasoningStream";
import { supportsWaapi } from "../lib/spinPhase";
import { useSpinPhase } from "../lib/useSpinPhase";

/** 满 3 行后新行折出时的整块上推时长（ms）。 */
const PUSH_DURATION_MS = 85;

/** 兜底落地超时（ms）：防隐藏标签页或 jsdom 不触发 `transitionend`。 */
const PUSH_FALLBACK_MS = PUSH_DURATION_MS + 50;

/** 仅顶部雾化渐隐，底部保持 100% 清晰，让当前正在写入的末行锐利可读。 */
const TOP_FOG_MASK =
  "linear-gradient(to bottom, transparent 0%, black 38%, black 100%)";

/**
 * 折叠态 CoT 思考块（三行逐字高速吐出 + 聚光前沿 + 字元微弹入）。
 *
 * - 全站统一「3 行预览 ↔ 展开全文」两态：
 *   - 思考进行中（`streaming === true`）：通过 `requestAnimationFrame` 弹性逐字吐出，
 *     末行叠加聚光前沿、75ms 微弹入（`.cot-char-pop`）与细竖光标；超过 3 行时触发
 *     4 行轨道 `translateY(-1lh)` 顺滑上推并开启顶部雾化遮罩。
 *   - 思考结束（`streaming === false`，含历史对话）：保留最后 3 行静态预览（`text-fg-faint`），
 *     零 `rAF`、零光标、零高度抖动；超过 3 行时保留顶部雾化作为折叠提示。
 *   - 展开态：隐藏 3 行预览窗，仅头部按钮负责收起，正文区可自由框选复制。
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
  const reduced = prefersReducedMotion();

  const chars = useMemo(() => Array.from(text), [text]);
  const totalChars = chars.length;

  // 挂载时即同步到当前完整文本：历史块零 rAF；流式块从后续新 delta 开始逐字吐出。
  const [reveal, setReveal] = useState<{ count: number; freshFrom: number }>(() => ({
    count: totalChars,
    freshFrom: totalChars,
  }));

  // 追踪是否正处于“思考刚结束的短暂冲刷”阶段，避免历史块误启动 rAF。
  const wasStreamingRef = useRef(streaming);
  const [flushing, setFlushing] = useState(false);

  // `streaming` 从 true 切到 false 且仍有未吐完的字符时进入短暂冲刷。
  useEffect(() => {
    const wasStreaming = wasStreamingRef.current;
    wasStreamingRef.current = streaming;
    if (streaming) {
      setFlushing(false);
      return;
    }
    if (wasStreaming && !reduced && !expanded && !redacted) {
      setFlushing((prev) => prev || reveal.count < totalChars);
    } else {
      setFlushing(false);
      setReveal({ count: totalChars, freshFrom: totalChars });
    }
  }, [streaming, reduced, expanded, redacted, totalChars]);

  // 降级模式、已展开或 redacted 时直接对齐末尾，不保留积压。
  useEffect(() => {
    if (reduced || expanded || redacted || (!streaming && !flushing)) {
      setReveal({ count: totalChars, freshFrom: totalChars });
    }
  }, [reduced, expanded, redacted, streaming, flushing, totalChars]);

  // rAF 驱动的弹性逐字吐出：仅在流式/冲刷且存在积压时运行，零空闲开销。
  const targetCharsRef = useRef(totalChars);
  targetCharsRef.current = totalChars;
  const flushingRef = useRef(flushing);
  flushingRef.current = flushing;

  const shouldAnimateChars =
    !reduced && !expanded && !redacted && (streaming || flushing);

  useEffect(() => {
    if (!shouldAnimateChars) return;
    if (reveal.count >= totalChars) {
      if (flushing) setFlushing(false);
      return;
    }

    const frameId = window.requestAnimationFrame(() => {
      setReveal((prev) => {
        const target = targetCharsRef.current;
        const backlog = target - prev.count;
        if (backlog <= 0) {
          if (flushingRef.current) setFlushing(false);
          return prev;
        }
        const step = computeRevealStep(backlog, flushingRef.current);
        const nextCount = Math.min(target, prev.count + step);
        if (flushingRef.current && nextCount >= target) {
          setFlushing(false);
        }
        return { count: nextCount, freshFrom: prev.count };
      });
    });

    return () => window.cancelAnimationFrame(frameId);
  }, [shouldAnimateChars, reveal.count, totalChars, flushing]);

  const effectiveCount = shouldAnimateChars
    ? Math.min(reveal.count, totalChars)
    : totalChars;

  const visibleText = useMemo(() => {
    if (redacted || expanded) return "";
    if (effectiveCount >= totalChars) return text;
    return chars.slice(0, effectiveCount).join("");
  }, [redacted, expanded, effectiveCount, totalChars, text, chars]);

  const lines = useMemo(
    () => (redacted || expanded ? [] : wrapReasoningLines(visibleText)),
    [redacted, expanded, visibleText],
  );

  const showPreview = !redacted && !expanded && lines.length > 0;
  const isActivelyAnimating =
    showPreview && !reduced && (streaming || flushing);

  // 4 行垂直上推轨道状态
  const [windowStart, setWindowStart] = useState(() =>
    Math.max(0, lines.length - PREVIEW_LINES),
  );
  const [scrollPhase, setScrollPhase] = useState<"idle" | "moving">("idle");
  const [nextWindowStart, setNextWindowStart] = useState(0);

  useEffect(() => {
    if (!showPreview) {
      setScrollPhase("idle");
      setWindowStart(0);
      return;
    }
    const maxStart = Math.max(0, lines.length - PREVIEW_LINES);
    if (!isActivelyAnimating) {
      setScrollPhase("idle");
      setWindowStart(maxStart);
      return;
    }
    setWindowStart((prev) => (prev > maxStart ? maxStart : prev));
  }, [showPreview, isActivelyAnimating, lines.length]);

  useEffect(() => {
    if (!showPreview || !isActivelyAnimating || scrollPhase !== "idle") return;
    const maxStart = Math.max(0, lines.length - PREVIEW_LINES);
    if (maxStart <= windowStart) return;
    setNextWindowStart(maxStart);
    setScrollPhase("moving");
  }, [showPreview, isActivelyAnimating, scrollPhase, windowStart, lines.length]);

  useEffect(() => {
    if (scrollPhase !== "moving") return;
    const timer = setTimeout(() => {
      setWindowStart(nextWindowStart);
      setScrollPhase("idle");
    }, PUSH_FALLBACK_MS);
    return () => clearTimeout(timer);
  }, [scrollPhase, nextWindowStart]);

  const finishPush = () => {
    if (scrollPhase !== "moving") return;
    setWindowStart(nextWindowStart);
    setScrollPhase("idle");
  };

  const spinnerRef = useRef<HTMLSpanElement>(null);
  useSpinPhase(spinnerRef, streaming && !reduced);

  const maxStart = Math.max(0, lines.length - PREVIEW_LINES);
  const safeStart = Math.min(windowStart, maxStart);
  const safeNextStart = Math.min(nextWindowStart, maxStart);

  // moving 阶段渲染 4 行：[旧顶行, 新第1行, 新第2行, 新第3行]；idle 阶段渲染当前可见 1–3 行
  const trackRows: WrappedLine[] = useMemo(() => {
    if (!showPreview) return [];
    if (scrollPhase === "moving") {
      const leaving = lines[safeStart];
      const incoming = lines.slice(safeNextStart, safeNextStart + PREVIEW_LINES);
      return leaving ? [leaving, ...incoming] : incoming;
    }
    return lines.slice(safeStart, safeStart + PREVIEW_LINES);
  }, [showPreview, scrollPhase, lines, safeStart, safeNextStart]);

  const hasHiddenLinesAbove =
    lines.length > PREVIEW_LINES || scrollPhase === "moving";

  const handleToggle = () => {
    setExpanded((wasExpanded) => {
      const nextExpanded = !wasExpanded;
      if (!nextExpanded) {
        // 收起时直接同步到最新文本，避免重播已看过的历史
        setFlushing(false);
        setReveal({ count: totalChars, freshFrom: totalChars });
        const latestLines = redacted ? [] : wrapReasoningLines(text);
        setWindowStart(Math.max(0, latestLines.length - PREVIEW_LINES));
        setScrollPhase("idle");
      }
      return nextExpanded;
    });
  };

  // 将全局码点 `freshFrom` 映射到规范化后的行坐标：用当前总规范化长度反推本帧新增量。
  const freshCount = Math.max(0, effectiveCount - reveal.freshFrom);
  const lastLine = lines[lines.length - 1];
  const freshFromNormalized = lastLine
    ? Math.max(0, lastLine.endChar - freshCount)
    : 0;

  const headerContent = (
    <span className="flex w-full max-w-full items-center gap-1.5 text-left font-medium hover:text-fg-muted">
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
    </span>
  );

  const previewViewport = showPreview ? (
    <span
      aria-hidden="true"
      data-reasoning-preview=""
      data-reasoning-masked={hasHiddenLinesAbove ? "true" : "false"}
      className="relative mt-1 block w-full overflow-hidden text-left font-normal text-fg-faint"
      style={{
        height: hasHiddenLinesAbove ? `${PREVIEW_LINES}lh` : undefined,
        maskImage: hasHiddenLinesAbove ? TOP_FOG_MASK : undefined,
        WebkitMaskImage: hasHiddenLinesAbove ? TOP_FOG_MASK : undefined,
      }}
    >
      <span
        data-reasoning-track=""
        className="block"
        style={{
          transform:
            scrollPhase === "moving" ? "translateY(-1lh)" : "translateY(0px)",
          transition:
            reduced || scrollPhase !== "moving"
              ? "none"
              : `transform ${PUSH_DURATION_MS}ms ease-out`,
        }}
        onTransitionEnd={scrollPhase === "moving" ? finishPush : undefined}
      >
        {trackRows.map((row, idx) => {
          const isLastActiveRow =
            isActivelyAnimating && idx === trackRows.length - 1;
          if (!isLastActiveRow) {
            return (
              <span
                key={`${row.startChar}-${idx}`}
                className="block truncate whitespace-nowrap"
                style={{ height: "1lh" }}
              >
                {row.text}
              </span>
            );
          }

          const slices = sliceHighlightTail(row, freshFromNormalized);
          return (
            <span
              key={`${row.startChar}-${idx}`}
              className="block truncate whitespace-nowrap"
              style={{ height: "1lh" }}
            >
              {slices.base}
              {slices.warm && (
                <span className="text-fg-subtle">{slices.warm}</span>
              )}
              {slices.bright && (
                <span className="text-fg-muted">{slices.bright}</span>
              )}
              {slices.fresh.map(({ ch, key }) =>
                ch === " " ? (
                  <span key={key}> </span>
                ) : (
                  <span
                    key={key}
                    data-reasoning-fresh=""
                    className="cot-char-pop text-fg"
                  >
                    {ch}
                  </span>
                ),
              )}
              <span
                aria-hidden="true"
                data-reasoning-cursor=""
                className="ml-px inline-block h-[0.95em] w-[1.5px] align-[-0.12em] bg-fg-muted/80"
              />
            </span>
          );
        })}
      </span>
    </span>
  ) : null;

  return (
    <div
      data-testid="reasoning-block"
      className="my-1 max-w-[min(100%,38rem)] self-start rounded-md border border-line px-2.5 py-1.5 text-xs text-fg-subtle"
    >
      <button
        type="button"
        aria-expanded={expanded}
        onClick={handleToggle}
        className="block w-full max-w-full text-left"
      >
        {headerContent}
        {previewViewport}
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

- [ ] **Step 4: Run `ReasoningBlock.test.tsx` to verify all tests pass**

Run: `cd desktop && npx vitest run src/components/ReasoningBlock.test.tsx`
Expected: PASS (all 8 tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ReasoningBlock.tsx desktop/src/components/ReasoningBlock.test.tsx
git commit -m "feat(desktop): upgrade ReasoningBlock to 3-line char-by-char stream with pop-in"
```

---

### Task 4: Remove Deprecated `reasoningMarquee` Module & Update `ChatView.test.tsx`

**Files:**
- Delete: `desktop/src/lib/reasoningMarquee.ts`
- Delete: `desktop/src/lib/reasoningMarquee.test.ts`
- Modify: `desktop/src/components/ChatView.test.tsx:481-509`

**Interfaces:**
- Verifies zero remaining imports of `reasoningMarquee` or `[data-reasoning-marquee]` in `desktop/src/`.

- [ ] **Step 1: Verify no remaining references to `reasoningMarquee`**

Run: `rg "reasoningMarquee" desktop/src`
Expected: Only `desktop/src/lib/reasoningMarquee.ts` and `desktop/src/lib/reasoningMarquee.test.ts`.

- [ ] **Step 2: Remove `desktop/src/lib/reasoningMarquee.ts` and `desktop/src/lib/reasoningMarquee.test.ts`**

Run: `rm desktop/src/lib/reasoningMarquee.ts desktop/src/lib/reasoningMarquee.test.ts`

- [ ] **Step 3: Update the CoT streaming test in `desktop/src/components/ChatView.test.tsx:481-509`**

Replace lines 481–509 in `desktop/src/components/ChatView.test.tsx` with:

```tsx
  it("passes streaming=true only to the active tail reasoning block and keeps static 3-line preview when settled", () => {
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
    // 历史块静态展示预览，不带 spinner 与光标
    expect(blocks[0].querySelector("[data-reasoning-spinner]")).toBeNull();
    expect(blocks[0].querySelector("[data-reasoning-cursor]")).toBeNull();
    expect(blocks[0].querySelector("[data-reasoning-preview]")?.textContent).toContain(
      "历史思考内容。",
    );
    // 尾部活跃块带 spinner、光标与预览
    expect(blocks[1].querySelector("[data-reasoning-spinner]")).not.toBeNull();
    expect(blocks[1].querySelector("[data-reasoning-cursor]")).not.toBeNull();
    expect(blocks[1].querySelector("[data-reasoning-preview]")?.textContent).toContain(
      "正在高速推理这段逻辑。",
    );

    // 思考结束后（activeReasoningId 变为 null）保留 3 行预览，撤除 spinner 与光标
    rerender(
      <ChatView
        items={[oldBlock, activeBlock] as unknown as (Item | NoticeItem)[]}
        activeReasoningId={null}
      />,
    );
    const settledBlocks = screen.getAllByTestId("reasoning-block");
    expect(settledBlocks[1].querySelector("[data-reasoning-spinner]")).toBeNull();
    expect(settledBlocks[1].querySelector("[data-reasoning-cursor]")).toBeNull();
    expect(
      settledBlocks[1].querySelector("[data-reasoning-preview]")?.textContent,
    ).toContain("正在高速推理这段逻辑。");
  });
```

- [ ] **Step 4: Run full frontend test suite & build**

Run: `cd desktop && npm test && npm run build`
Expected: All Vitest tests pass and `npm run build` exits 0.

- [ ] **Step 5: Commit**

```bash
git add -A desktop/src/lib/reasoningMarquee.ts desktop/src/lib/reasoningMarquee.test.ts desktop/src/components/ChatView.test.tsx
git commit -m "refactor(desktop): remove legacy single-line reasoningMarquee and update ChatView test"
```

---

### Task 5: Update Real-Browser Geometry Regression & Visual Verification (`desktop/scripts/browser/reasoning-marquee.*`)

**Files:**
- Modify: `desktop/scripts/browser/reasoning-marquee.tsx`
- Modify: `desktop/scripts/browser/reasoning-marquee-check.mjs`

**Interfaces:**
- Asserts in headless Chrome across BOTH dark and light themes:
  1. History card (settled, `<= 3` lines): shows static preview, `spinner === false`, `cursor === false`, `masked === "false"`, `previewHeight <= 3 * oneLh`.
  2. Active streaming card (`> 3` lines): `previewPresent === true`, `previewHeight === 3 * oneLh (±0.5px)`, every row `=== 1lh`, `spinner === true`, `cursor === true`, `masked === "true"`, `overflowsX === false`.
  3. Settled card (after `endTurn()`): `previewPresent === true`, `spinner === false`, `cursor === false`, `masked === "true"`, `cardHeight` unchanged from streaming (`±0.5px`, zero layout shift).
  4. Expanded card: `previewPresent === false`, `cardHeight > settled.cardHeight`, full CoT text rendered.
  5. Re-collapsed card: returns to exact `settled.cardHeight (±0.5px)`.

- [ ] **Step 1: Update `desktop/scripts/browser/reasoning-marquee.tsx`**

Update `COT` to span > 3 lines (4+ wrapped lines at 64 units) and update `measure()` to query `[data-reasoning-preview]`, `[data-reasoning-cursor]`, `data-reasoning-masked`, and history card preview/animation invariants:

```tsx
const COT =
  "第一段：正在检查 session.ts 里的事件路由逻辑，确认 thread/reasoningDelta 的增量文本能够稳定进入 LiveTail。\n" +
  "第二段：接着核对 60fps 弹性逐字吐出节奏，观察聚光前沿与 75ms 微弹入在深浅主题下的对比度是否自然。\n" +
  "第三段：当新折出的第四行把旧行顶入顶部雾化遮罩时，视窗高度应严格锁定在 3lh 且不出现水平溢出。\n" +
  "第四段：最后确认 turn/completed 到达后保留最后三行静态预览，撤除光标与 spinner 且整体高度零抖动。";
```

In `measure()` of `desktop/scripts/browser/reasoning-marquee.tsx`:

```tsx
function measure() {
  const card = tail();
  if (!card) return { cards: 0 };
  const preview = card.querySelector<HTMLElement>("[data-reasoning-preview]");
  const rows = Array.from(
    card.querySelectorAll<HTMLElement>("[data-reasoning-track] > span"),
  );
  const button = card.querySelector<HTMLElement>("button");
  const cardBox = card.getBoundingClientRect();
  const btnBox = button?.getBoundingClientRect();
  const historyCards = cards().slice(0, -1);
  return {
    cards: cards().length,
    cardHeight: cardBox.height,
    cardWidth: cardBox.width,
    cardTop: cardBox.top,
    headerHeight: btnBox?.height ?? null,
    previewPresent: Boolean(preview),
    previewHeight: preview?.getBoundingClientRect().height ?? null,
    previewWidth: preview?.getBoundingClientRect().width ?? null,
    previewMasked: preview?.getAttribute("data-reasoning-masked") ?? null,
    oneLh: oneLh(card),
    previewText: preview?.textContent?.trim() ?? null,
    rowHeights: rows.map((r) => r.getBoundingClientRect().height),
    spinner: Boolean(card.querySelector("[data-reasoning-spinner]")),
    cursor: Boolean(card.querySelector("[data-reasoning-cursor]")),
    expanded: button?.getAttribute("aria-expanded") ?? null,
    historyAnimating: historyCards.filter(
      (c) =>
        Boolean(c.querySelector("[data-reasoning-spinner]")) ||
        Boolean(c.querySelector("[data-reasoning-cursor]")),
    ).length,
    historyPreviews: historyCards.filter((c) =>
      Boolean(c.querySelector("[data-reasoning-preview]")),
    ).length,
    bodyText: card.textContent ?? "",
    overflowsX: card.scrollWidth > card.clientWidth + 1,
  };
}
```

- [ ] **Step 2: Update assertions in `desktop/scripts/browser/reasoning-marquee-check.mjs`**

Update the loop assertions inside `for (const theme of ["dark", "light"])` to wait ~600ms after `probe.cot()` (so `rAF` reveals all 4+ lines) and verify:
- `streaming.previewPresent === true`
- `Math.abs(streaming.previewHeight - streaming.oneLh * 3) <= TOLERANCE`
- `streaming.previewMasked === "true"`
- `streaming.spinner === true` and `streaming.cursor === true`
- `streaming.historyAnimating === 0` and `streaming.historyPreviews >= 1`
- `settled.previewPresent === true`, `settled.spinner === false`, `settled.cursor === false`, `settled.previewMasked === "true"`
- `Math.abs(settled.cardHeight - streaming.cardHeight) <= TOLERANCE`
- `expanded.previewPresent === false`, `expanded.cardHeight > settled.cardHeight`, `expanded.bodyText.includes("session.ts")` and `expanded.bodyText.includes("turn/completed")`
- `recollapsed.expanded === "false"` and `Math.abs(recollapsed.cardHeight - settled.cardHeight) <= TOLERANCE`

- [ ] **Step 3: Run the real-browser geometry check**

Run: `cd desktop && node scripts/browser/reasoning-marquee-check.mjs`
Expected: `PASS` across both dark and light themes with exit code 0.

- [ ] **Step 4: Capture dark & light visual screenshots using `ui-screenshot` skill**

Run:
```bash
cd desktop && npm run shot -- --page reasoning-marquee --viewport 820x700
```
Inspect the rendered PNG with `view_image` to confirm typography, 3-line height, top fog fade, cursor, contrast, and alignment in both themes.

- [ ] **Step 5: Commit**

```bash
git add desktop/scripts/browser/reasoning-marquee.tsx desktop/scripts/browser/reasoning-marquee-check.mjs
git commit -m "test(desktop): update browser geometry regression for 3-line char-stream CoT"
```

---

### Task 6: Final Verification

**Files:**
- None (verification only)

- [ ] **Step 1: Run full desktop unit tests, build, and browser regression**

Run:
```bash
cd desktop && npm test && npm run build && node scripts/browser/reasoning-marquee-check.mjs
```
Expected: All unit tests pass, Vite build exits 0, browser geometry check prints `PASS` and exits 0.
