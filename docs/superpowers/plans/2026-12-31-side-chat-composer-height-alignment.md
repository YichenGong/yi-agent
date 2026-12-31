# Side Chat Composer Height Alignment Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Align the desktop `SideChatPanel` composer card height and vertical edges (`top`, `bottom`, `height`) strictly with the main `MessageInput` (`variant="chat"`) composer card, and give it the same auto-grow behavior via `composerHeight.ts`.

**Architecture:** Update `SideChatPanel`'s composer card to use a `flex flex-col` container (`data-testid="side-composer-card"`) to eliminate inline-block `<textarea>` baseline descender gaps, align its baseline `rows` from `2` to `3`, and wire `measureTextareaMinHeight(el, 3)` + `computeComposerTextareaMetrics` (`variant: "chat"`, `isMobile: false`) with `useLayoutEffect`, `ResizeObserver`, and `window` `resize`. Verify DOM/auto-grow contracts in Vitest and real-browser pixel alignment (`deltaHeight === 0`, `deltaTop === 0`, `deltaBottom === 0`) via the `quote-side-chat` browser fixture.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`desktop/src/index.css`), Vitest + Testing Library (`jsdom`), headless Chrome screenshot & probe harness (`desktop/scripts/browser/shot.mjs`).

## Global Constraints

- Only align `SideChatPanel`'s composer card (`desktop/src/components/SideChatPanel.tsx`); do NOT change `MessageInput.tsx`'s height, `rows={3}`, or toolbar layout.
- Do NOT cross-couple dynamic heights between main and side composers (when one side has quotes/attachments/multi-line text or wraps its toolbar below 480px, the other side stays at its own natural height).
- Do NOT remove `SideChatPanel.tsx:239`'s existing composer wrapper `border-t border-line` or modify `[data-side-chat-footer]` (`41px`).
- Do NOT modify mobile side-chat layout, i18n copy, or Rust backend.
- The side composer card MUST expose `data-testid="side-composer-card"`, use `flex flex-col`, set `<textarea rows={3}>`, and reuse `computeComposerTextareaMetrics` + `measureTextareaMinHeight(el, 3)` from `desktop/src/lib/composerHeight.ts`.
- Update `docs/project-management/desktop.md` and `docs/project-management/README.md` in the same branch/PR when completing the implementation.

---

### Task 1: Align `SideChatPanel` composer baseline height and auto-grow with unit tests

**Files:**
- Modify: `desktop/src/components/SideChatPanel.tsx:11-22, 95-120, 288-315`
- Test: `desktop/src/components/SideChatPanel.test.tsx:81-115`

**Interfaces:**
- Consumes: `computeComposerTextareaMetrics`, `measureTextareaMinHeight` from `desktop/src/lib/composerHeight.ts`.
- Produces:
  - DOM element `[data-testid="side-composer-card"]` inside `[data-testid="side-chat-panel"]` with `flex` and `flex-col` classes.
  - Textarea `[data-testid="side-chat-input"]` with `rows={3}` and auto-grow height synced via `computeComposerTextareaMetrics(..., variant: "chat", isMobile: false)`.

- [ ] **Step 1: Write failing unit tests in `desktop/src/components/SideChatPanel.test.tsx`**

In `desktop/src/components/SideChatPanel.test.tsx`, add a helper `mockTextareaLayout` and tests right after the `"anchors an empty bottom bar to the shared footer height token after the composer"` test (around line 111):

```tsx
  it("aligns the side composer card structure and 3-row baseline with the main chat composer", () => {
    renderPanel();
    const card = screen.getByTestId("side-composer-card");
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    const tokens = card.className.split(/\s+/);
    expect(tokens).toContain("composer-card-surface");
    expect(tokens).toContain("flex");
    expect(tokens).toContain("flex-col");
    expect(input.rows).toBe(3);
  });

  it("auto-grows the side composer textarea with chat-variant metrics and caps overflow with scroll", () => {
    const origInnerHeight = window.innerHeight;
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 800,
    });
    const styleSpy = vi.spyOn(window, "getComputedStyle").mockReturnValue({
      fontSize: "14px",
      lineHeight: "20px",
      paddingTop: "10px",
      paddingBottom: "4px",
      borderTopWidth: "0px",
      borderBottomWidth: "0px",
    } as unknown as CSSStyleDeclaration);

    let mockScrollHeight = 74;
    const { rerender } = render(
      <SideChatPanel
        side={makeSide()}
        phase="open"
        active={true}
        pendingSideQuote={null}
        onClearQuote={vi.fn()}
        onSubmit={vi.fn()}
        onStop={vi.fn()}
        draft=""
        onDraftChange={vi.fn()}
      />,
    );
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    Object.defineProperty(input, "scrollHeight", {
      configurable: true,
      get: () => mockScrollHeight,
    });

    try {
      // <= 3-row minHeight (74px): resets to native rows={3} height.
      mockScrollHeight = 74;
      rerender(
        <SideChatPanel
          side={makeSide()}
          phase="open"
          active={true}
          pendingSideQuote={null}
          onClearQuote={vi.fn()}
          onSubmit={vi.fn()}
          onStop={vi.fn()}
          draft="short"
          onDraftChange={vi.fn()}
        />,
      );
      expect(input.style.height).toBe("");
      expect(input.style.overflowY).toBe("hidden");

      // Between minHeight (74px) and desktop chat cap (floor(800 * 0.36) = 288px): grows to scrollHeight.
      mockScrollHeight = 140;
      rerender(
        <SideChatPanel
          side={makeSide()}
          phase="open"
          active={true}
          pendingSideQuote={null}
          onClearQuote={vi.fn()}
          onSubmit={vi.fn()}
          onStop={vi.fn()}
          draft={"line1\nline2\nline3\nline4\nline5"}
          onDraftChange={vi.fn()}
        />,
      );
      expect(input.style.height).toBe("140px");
      expect(input.style.overflowY).toBe("hidden");

      // Above desktop chat cap (288px): clamps to 288px and enables internal scroll.
      mockScrollHeight = 420;
      rerender(
        <SideChatPanel
          side={makeSide()}
          phase="open"
          active={true}
          pendingSideQuote={null}
          onClearQuote={vi.fn()}
          onSubmit={vi.fn()}
          onStop={vi.fn()}
          draft={"line\n".repeat(20)}
          onDraftChange={vi.fn()}
        />,
      );
      expect(input.style.height).toBe("288px");
      expect(input.style.overflowY).toBe("auto");
    } finally {
      styleSpy.mockRestore();
      Object.defineProperty(window, "innerHeight", {
        configurable: true,
        writable: true,
        value: origInnerHeight,
      });
    }
  });

  it("re-syncs textarea height when the kept-alive side chat tab becomes active", () => {
    const origInnerHeight = window.innerHeight;
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 800,
    });
    const styleSpy = vi.spyOn(window, "getComputedStyle").mockReturnValue({
      fontSize: "14px",
      lineHeight: "20px",
      paddingTop: "10px",
      paddingBottom: "4px",
      borderTopWidth: "0px",
      borderBottomWidth: "0px",
    } as unknown as CSSStyleDeclaration);

    let mockScrollHeight = 0;
    const { rerender } = render(
      <SideChatPanel
        side={makeSide()}
        phase="open"
        active={false}
        pendingSideQuote={null}
        onClearQuote={vi.fn()}
        onSubmit={vi.fn()}
        onStop={vi.fn()}
        draft={"line1\nline2\nline3\nline4"}
        onDraftChange={vi.fn()}
      />,
    );
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    Object.defineProperty(input, "scrollHeight", {
      configurable: true,
      get: () => mockScrollHeight,
    });

    try {
      expect(input.style.height).toBe("");
      mockScrollHeight = 132;
      rerender(
        <SideChatPanel
          side={makeSide()}
          phase="open"
          active={true}
          pendingSideQuote={null}
          onClearQuote={vi.fn()}
          onSubmit={vi.fn()}
          onStop={vi.fn()}
          draft={"line1\nline2\nline3\nline4"}
          onDraftChange={vi.fn()}
        />,
      );
      expect(input.style.height).toBe("132px");
      expect(input.style.overflowY).toBe("hidden");
    } finally {
      styleSpy.mockRestore();
      Object.defineProperty(window, "innerHeight", {
        configurable: true,
        writable: true,
        value: origInnerHeight,
      });
    }
  });
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/SideChatPanel.test.tsx`
Expected: FAIL (`Unable to find an element by: [data-testid="side-composer-card"]`, `rows` is `2` instead of `3`, and `style.height` is not synced).

- [ ] **Step 3: Implement the aligned composer card and auto-grow in `desktop/src/components/SideChatPanel.tsx`**

1. Update imports at lines 11-22 of `desktop/src/components/SideChatPanel.tsx`:

```tsx
import { useEffect, useLayoutEffect, useRef, useState } from "react";
```

and import the shared height helpers alongside the other `../lib/*` imports:

```tsx
import {
  computeComposerTextareaMetrics,
  measureTextareaMinHeight,
} from "../lib/composerHeight";
```

2. Right after the focus `useEffect` (around line 117), add the height synchronization logic:

```tsx
  const lastWidthRef = useRef<number>(0);
  const syncTextareaHeight = () => {
    const el = inputRef.current;
    if (!el) return;
    const prevScrollTop = el.scrollTop;
    el.style.height = "auto";
    const minHeight = measureTextareaMinHeight(el, 3);
    const viewportHeight = typeof window !== "undefined" ? window.innerHeight : 0;
    const metrics = computeComposerTextareaMetrics({
      scrollHeight: el.scrollHeight,
      minHeight,
      variant: "chat",
      isMobile: false,
      viewportHeight,
    });
    el.style.height = metrics.heightPx === null ? "" : `${metrics.heightPx}px`;
    el.style.overflowY = metrics.overflowY;
    if (metrics.overflowY === "auto") {
      el.scrollTop = prevScrollTop;
    }
  };
  const syncTextareaHeightRef = useRef(syncTextareaHeight);
  syncTextareaHeightRef.current = syncTextareaHeight;

  useLayoutEffect(() => {
    syncTextareaHeight();
  }, [text, active, side?.sideId]);

  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    lastWidthRef.current = el.clientWidth;
    const handleWindowResize = () => syncTextareaHeightRef.current();
    window.addEventListener("resize", handleWindowResize);

    if (typeof ResizeObserver === "undefined") {
      return () => window.removeEventListener("resize", handleWindowResize);
    }
    const observer = new ResizeObserver(() => {
      const width = el.clientWidth;
      if (Math.abs(width - lastWidthRef.current) > 0.5) {
        lastWidthRef.current = width;
        syncTextareaHeightRef.current();
      }
    });
    observer.observe(el);
    return () => {
      window.removeEventListener("resize", handleWindowResize);
      observer.disconnect();
    };
  }, []);
```

3. Update the composer card wrapper (line 288) and `<textarea>` `rows` prop (line 305):

```tsx
        <div
          data-testid="side-composer-card"
          className="composer-card-surface flex flex-col rounded-2xl border border-line bg-surface transition-colors focus-within:border-line-strong"
        >
          <textarea
            ref={inputRef}
            data-testid="side-chat-input"
            value={text}
            onChange={(e) => handleDraftChange(e.target.value)}
            onCompositionStart={ime.onCompositionStart}
            onCompositionEnd={ime.onCompositionEnd}
            onBlur={() => ime.resetComposition()}
            onKeyDown={(e) => {
              if (isImeEnter(e, ime.composing.current)) return;
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void handleSubmit();
              }
            }}
            disabled={opening}
            rows={3}
```

- [ ] **Step 4: Run `SideChatPanel.test.tsx` and `ThreadDetailPanel.test.tsx` to verify pass**

Run: `cd desktop && npx vitest run src/components/SideChatPanel.test.tsx src/components/ThreadDetailPanel.test.tsx`
Expected: PASS (all tests in both suites pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SideChatPanel.tsx desktop/src/components/SideChatPanel.test.tsx
git commit -m "feat(desktop): align SideChatPanel composer height with main MessageInput"
```

---

### Task 2: Add `composerAlignment()` probe to `quote-side-chat` browser fixture and visually verify

**Files:**
- Modify: `desktop/scripts/browser/quote-side-chat.tsx:189-214`

**Interfaces:**
- Consumes: `[data-testid="composer-card"]` from `MessageInput` and `[data-testid="side-composer-card"]` from Task 1.
- Produces: `window.quoteProbe.composerAlignment()` returning `{ mainTop, mainBottom, mainHeight, sideTop, sideBottom, sideHeight, deltaTop, deltaBottom, deltaHeight } | null`.

- [ ] **Step 1: Add `composerAlignment()` to `window.quoteProbe` in `desktop/scripts/browser/quote-side-chat.tsx`**

Right after `footerAlignment()` (around line 212) in `desktop/scripts/browser/quote-side-chat.tsx`, add:

```tsx
      composerAlignment(): {
        mainTop: number;
        mainBottom: number;
        mainHeight: number;
        sideTop: number;
        sideBottom: number;
        sideHeight: number;
        deltaTop: number;
        deltaBottom: number;
        deltaHeight: number;
      } | null {
        const mainCard = document.querySelector<HTMLElement>('[data-testid="composer-card"]');
        const sideCard = document.querySelector<HTMLElement>('[data-testid="side-composer-card"]');
        if (!mainCard || !sideCard) return null;
        const m = mainCard.getBoundingClientRect();
        const s = sideCard.getBoundingClientRect();
        return {
          mainTop: m.top,
          mainBottom: m.bottom,
          mainHeight: m.height,
          sideTop: s.top,
          sideBottom: s.bottom,
          sideHeight: s.height,
          deltaTop: Math.abs(m.top - s.top),
          deltaBottom: Math.abs(m.bottom - s.bottom),
          deltaHeight: Math.abs(m.height - s.height),
        };
      },
```

- [ ] **Step 2: Run headless Chrome screenshots & verify pixel alignment in dark and light themes**

Load the `ui-screenshot` skill if needed and run:

```bash
cd desktop && npm run shot -- --page quote-side-chat --viewport 1200x760 --eval "window.quoteProbe.sideOpen(); JSON.stringify({ composer: window.quoteProbe.composerAlignment(), footer: window.quoteProbe.footerAlignment() })" --out ../.artifacts/shots/quote-side-chat-composer-dark.png
cd desktop && npm run shot -- --page quote-side-chat --viewport 1200x760 --eval "window.quoteProbe.setTheme('light'); window.quoteProbe.sideOpen(); JSON.stringify({ composer: window.quoteProbe.composerAlignment(), footer: window.quoteProbe.footerAlignment() })" --out ../.artifacts/shots/quote-side-chat-composer-light.png
```

Inspect both screenshots with `view_image` and verify:
- `composer.deltaHeight === 0`
- `composer.deltaTop === 0`
- `composer.deltaBottom === 0`
- `footer.deltaTop === 0`
- Visually, the main composer card and side-chat composer card have identical heights and sit on the exact same top and bottom horizontal lines in both dark and light themes.

- [ ] **Step 3: Commit**

```bash
git add desktop/scripts/browser/quote-side-chat.tsx
git commit -m "test(desktop): add composerAlignment probe to quote-side-chat fixture"
```

---

### Task 3: Full desktop verification and project-management docs update

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: completed changes from Task 1 and Task 2.

- [ ] **Step 1: Run desktop build and full test suite**

Run:
```bash
cd desktop && npm run build && npm test
```
Expected: TypeScript build succeeds with 0 errors; all Vitest suites pass.

- [ ] **Step 2: Update project-management tracking**

Record the completed item in `docs/project-management/desktop.md` with verifiable evidence (`desktop/src/components/SideChatPanel.tsx`, `desktop/src/components/SideChatPanel.test.tsx`, `desktop/scripts/browser/quote-side-chat.tsx`) and update the counts in `docs/project-management/README.md` per repository rules.

- [ ] **Step 3: Commit**

```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs: record side chat composer height alignment in project management"
```
