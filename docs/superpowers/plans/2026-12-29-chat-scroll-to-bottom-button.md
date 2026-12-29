# ChatView Floating Scroll-to-Bottom Button Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a theme-aware floating circular scroll-to-bottom button with a double downward chevron to `ChatView` that appears when scrolled up by at least one viewport height and smoothly returns to the bottom.

**Architecture:** Wrap `ChatView`'s existing block-level `div[data-transcript-scroller]` and a new `<ScrollToBottomButton />` component inside a thin `relative flex min-h-0 flex-1 flex-col` container so main session, side chat panel, and mobile views inherit the feature automatically without altering scroll geometry or WKWebView `scrollbar-gutter` behavior. Extend `useTranscriptScroll`'s `scrollToBottom` with a `smooth?: boolean` option that tracks smooth scroll progress cleanly without triggering false user-scroll takeovers, while still yielding immediately to user upward scroll/wheel/touch interruption and falling back to instant tail focus when virtualized (`bottomSpacerCount > 0`).

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (CSS custom properties in `desktop/src/index.css`), Vitest + `@testing-library/react`, `ui-screenshot` skill.

## Global Constraints

- Never modify `div[data-transcript-scroller]` into a flex container (macOS WKWebView `scrollbar-gutter: stable both-edges` bug requires block-level scroller).
- All UI colors and shadows must use semantic CSS custom properties in `desktop/src/index.css` (both `:root` dark theme and `[data-theme="light"]` light theme), never hardcoded color literals in components.
- All user-visible strings and `aria-label`/`title` attributes must be localized in both `desktop/src/lib/i18n/messages/zh/shell.ts` and `desktop/src/lib/i18n/messages/en/shell.ts`.
- Visibility threshold is strictly `distanceFromBottom >= clientHeight` (with `itemCount > 0 && clientHeight > 0`), where `distanceFromBottom = Math.max(0, scrollHeight - clientHeight - scrollTop)`.
- Respect `prefers-reduced-motion: reduce` (disable entrance animation and fall back to instant scroll).
- Follow conventional commits without `Co-Authored-By` trailers; run `cd desktop && npm test && npm run build` before finishing.

---

### Task 1: Theme Tokens, i18n Copy, and `<ScrollToBottomButton />` Component

**Files:**
- Modify: `desktop/src/index.css` (add `--scroll-bottom-*` tokens in `:root` and `[data-theme="light"]`, plus `.scroll-bottom-btn` / entrance animation respecting `prefers-reduced-motion`)
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts` (add `"chat.scrollToBottom"`)
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts` (add `"chat.scrollToBottom"`)
- Create: `desktop/src/components/ScrollToBottomButton.tsx`
- Create: `desktop/src/components/ScrollToBottomButton.test.tsx`

**Interfaces:**
- Consumes: `useI18n()` from `../lib/i18n`
- Produces:
  - `shouldShowScrollToBottom(metrics: { scrollHeight: number; clientHeight: number; scrollTop: number; itemCount: number }): boolean`
  - `ScrollToBottomButton(props: { visible: boolean; onClick: () => void }): JSX.Element | null`

- [ ] **Step 1: Write the failing tests in `desktop/src/components/ScrollToBottomButton.test.tsx`**

```tsx
import { describe, expect, it, vi } from "vitest";
import { fireEvent, render } from "@testing-library/react";
import { ScrollToBottomButton, shouldShowScrollToBottom } from "./ScrollToBottomButton";

describe("shouldShowScrollToBottom", () => {
  it("returns false when transcript is empty or viewport has zero height", () => {
    expect(
      shouldShowScrollToBottom({ scrollHeight: 2000, clientHeight: 600, scrollTop: 0, itemCount: 0 }),
    ).toBe(false);
    expect(
      shouldShowScrollToBottom({ scrollHeight: 2000, clientHeight: 0, scrollTop: 0, itemCount: 5 }),
    ).toBe(false);
  });

  it("returns false when scrolled up less than one viewport height from the bottom", () => {
    // maxTop = 2000 - 600 = 1400; distance = 1400 - 801 = 599 < 600
    expect(
      shouldShowScrollToBottom({ scrollHeight: 2000, clientHeight: 600, scrollTop: 801, itemCount: 10 }),
    ).toBe(false);
  });

  it("returns true when scrolled up by at least one viewport height from the bottom", () => {
    // maxTop = 2000 - 600 = 1400; distance = 1400 - 800 = 600 >= 600
    expect(
      shouldShowScrollToBottom({ scrollHeight: 2000, clientHeight: 600, scrollTop: 800, itemCount: 10 }),
    ).toBe(true);
    expect(
      shouldShowScrollToBottom({ scrollHeight: 2000, clientHeight: 600, scrollTop: 100, itemCount: 10 }),
    ).toBe(true);
  });
});

describe("ScrollToBottomButton", () => {
  it("renders nothing when visible is false", () => {
    const { container } = render(<ScrollToBottomButton visible={false} onClick={() => {}} />);
    expect(container.firstElementChild).toBeNull();
  });

  it("renders a circular button with accessible label, double-chevron svg, and fires onClick", () => {
    const onClick = vi.fn();
    const { getByTestId } = render(<ScrollToBottomButton visible={true} onClick={onClick} />);
    const btn = getByTestId("scroll-to-bottom-button") as HTMLButtonElement;
    expect(btn.type).toBe("button");
    expect(btn.getAttribute("aria-label")).toBeTruthy();
    expect(btn.getAttribute("title")).toBe(btn.getAttribute("aria-label"));
    expect(btn.className).toContain("rounded-full");
    expect(btn.querySelectorAll("svg path").length).toBe(2);

    fireEvent.click(btn);
    expect(onClick).toHaveBeenCalledTimes(1);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ScrollToBottomButton.test.tsx`
Expected: FAIL because `ScrollToBottomButton.tsx` does not exist yet.

- [ ] **Step 3: Add semantic theme tokens and entrance animation to `desktop/src/index.css`**

In `:root` (right after `--popover-shadow`), add:

```css
  /* 会话区右下角悬浮「回到底部」圆形按钮（深色主题：深灰浮层 + 浅色双箭头） */
  --scroll-bottom-bg: #242933;
  --scroll-bottom-hover: #2d3340;
  --scroll-bottom-border: rgb(255 255 255 / 0.10);
  --scroll-bottom-fg: #f3f5f8;
  --scroll-bottom-shadow: 0 6px 20px -4px rgb(0 0 0 / 0.55), 0 2px 8px -2px rgb(0 0 0 / 0.35);
  --scroll-bottom-shadow-hover: 0 8px 24px -4px rgb(0 0 0 / 0.65), 0 3px 10px -2px rgb(0 0 0 / 0.42);
```

In `[data-theme="light"]` (right after `--popover-shadow`), add:

```css
  /* 会话区右下角悬浮「回到底部」圆形按钮（浅色主题：纯白圆底 + 柔和投影 + 深色双箭头） */
  --scroll-bottom-bg: #ffffff;
  --scroll-bottom-hover: #f9fafb;
  --scroll-bottom-border: rgb(15 23 42 / 0.06);
  --scroll-bottom-fg: #272a30;
  --scroll-bottom-shadow: 0 4px 16px -2px rgb(15 23 42 / 0.12), 0 2px 6px -1px rgb(15 23 42 / 0.06);
  --scroll-bottom-shadow-hover: 0 6px 20px -2px rgb(15 23 42 / 0.16), 0 3px 8px -1px rgb(15 23 42 / 0.08);
```

And near the bottom of `desktop/src/index.css` (after existing component rules), add:

```css
@keyframes scroll-bottom-enter {
  from {
    opacity: 0;
    transform: translateY(4px) scale(0.96);
  }
  to {
    opacity: 1;
    transform: translateY(0) scale(1);
  }
}

.scroll-bottom-btn {
  background-color: var(--scroll-bottom-bg);
  border: 1px solid var(--scroll-bottom-border);
  color: var(--scroll-bottom-fg);
  box-shadow: var(--scroll-bottom-shadow);
  animation: scroll-bottom-enter 150ms ease-out;
  transition: background-color 150ms ease, box-shadow 150ms ease, transform 150ms ease;
}

.scroll-bottom-btn:hover {
  background-color: var(--scroll-bottom-hover);
  box-shadow: var(--scroll-bottom-shadow-hover);
  transform: translateY(-1px);
}

.scroll-bottom-btn:active {
  transform: translateY(0) scale(0.97);
}

@media (prefers-reduced-motion: reduce) {
  .scroll-bottom-btn {
    animation: none;
    transition: none;
  }
  .scroll-bottom-btn:hover,
  .scroll-bottom-btn:active {
    transform: none;
  }
}
```

- [ ] **Step 4: Add i18n keys to `zh/shell.ts` and `en/shell.ts`**

In `desktop/src/lib/i18n/messages/zh/shell.ts` (inside the `chat.*` section, next to `"chat.loadOlderButton"`):

```ts
  "chat.scrollToBottom": "回到底部",
```

In `desktop/src/lib/i18n/messages/en/shell.ts` (inside the `chat.*` section, next to `"chat.loadOlderButton"`):

```ts
  "chat.scrollToBottom": "Scroll to bottom",
```

- [ ] **Step 5: Create `desktop/src/components/ScrollToBottomButton.tsx`**

```tsx
import { useI18n } from "../lib/i18n";

export interface ScrollDistanceMetrics {
  scrollHeight: number;
  clientHeight: number;
  scrollTop: number;
  itemCount: number;
}

/**
 * 判断是否显示右下角「回到底部」悬浮按钮：
 * 当会话非空、容器高度有效，且距底部距离 >= 1 个视口高度时显示。
 */
export function shouldShowScrollToBottom({
  scrollHeight,
  clientHeight,
  scrollTop,
  itemCount,
}: ScrollDistanceMetrics): boolean {
  if (itemCount <= 0 || clientHeight <= 0) return false;
  const distanceFromBottom = Math.max(0, scrollHeight - clientHeight - scrollTop);
  return distanceFromBottom >= clientHeight;
}

export interface ScrollToBottomButtonProps {
  visible: boolean;
  onClick: () => void;
}

/**
 * 会话区右下角悬浮「回到底部」圆形按钮。
 * 浅色主题呈现纯白圆底 + 柔和投影 + 深色双向下箭头；深色主题适配深色浮层风格。
 */
export function ScrollToBottomButton({ visible, onClick }: ScrollToBottomButtonProps) {
  const { t } = useI18n();
  if (!visible) return null;

  const label = t("chat.scrollToBottom");

  return (
    <button
      type="button"
      data-testid="scroll-to-bottom-button"
      aria-label={label}
      title={label}
      onClick={onClick}
      className="scroll-bottom-btn absolute right-5 bottom-4 z-10 inline-flex h-10 w-10 cursor-pointer items-center justify-center rounded-full focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent-solid)] focus-visible:ring-offset-2 focus-visible:ring-offset-surface"
    >
      <svg
        viewBox="0 0 20 20"
        fill="none"
        stroke="currentColor"
        strokeWidth={1.9}
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
        className="h-[18px] w-[18px]"
      >
        <path d="M5.5 6.5L10 11L14.5 6.5" />
        <path d="M5.5 11.5L10 16L14.5 11.5" />
      </svg>
    </button>
  );
}
```

- [ ] **Step 6: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/ScrollToBottomButton.test.tsx src/lib/i18n/i18n.test.ts`
Expected: PASS (all tests green, including i18n key parity checks).

- [ ] **Step 7: Commit**

```bash
git add desktop/src/index.css desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts desktop/src/components/ScrollToBottomButton.tsx desktop/src/components/ScrollToBottomButton.test.tsx
git commit -m "feat(desktop): add ScrollToBottomButton component and theme tokens"
```

---

### Task 2: Smooth Scroll-to-Bottom Support in `useTranscriptScroll`

**Files:**
- Modify: `desktop/src/hooks/useTranscriptScroll.ts`
- Modify: `desktop/src/hooks/useTranscriptScroll.test.tsx`

**Interfaces:**
- Consumes: `TranscriptScrollCoordinator` from `../lib/transcriptScroll`
- Produces: `TranscriptScrollApi.scrollToBottom: (options?: { smooth?: boolean }) => void`

- [ ] **Step 1: Inspect `desktop/src/hooks/useTranscriptScroll.test.tsx` to match its harness style, then add failing tests for smooth scroll-to-bottom**

Add a new `describe("smooth scrollToBottom", ...)` block to `desktop/src/hooks/useTranscriptScroll.test.tsx`:

```tsx
describe("smooth scrollToBottom", () => {
  it("uses native smooth scrollTo, ignores intermediate downward scroll events, and resumes following at bottom", () => {
    let api!: TranscriptScrollApi;
    const { container } = render(
      <Harness ownerKey="smooth-1" onApi={(a) => { api = a; }} />,
    );
    const el = container.firstElementChild as HTMLDivElement;
    setMetrics(el, { scrollHeight: 2000, clientHeight: 500, scrollTop: 200 });
    fireEvent.scroll(el);
    expect(api.isFollowing()).toBe(false);

    const scrollToSpy = vi.fn();
    el.scrollTo = scrollToSpy;

    act(() => {
      api.scrollToBottom({ smooth: true });
    });

    expect(scrollToSpy).toHaveBeenCalledWith({ top: 2000, behavior: "smooth" });

    // Intermediate downward scroll event should not break the smooth transition
    setMetrics(el, { scrollHeight: 2000, clientHeight: 500, scrollTop: 900 });
    fireEvent.scroll(el);
    // planLayout must not overwrite scrollTop mid-animation
    expect(api.planLayout()).toBeNull();

    // Reach bottom -> resumes following
    setMetrics(el, { scrollHeight: 2000, clientHeight: 500, scrollTop: 1500 });
    fireEvent.scroll(el);
    expect(api.isFollowing()).toBe(true);
  });

  it("cancels smooth scroll immediately when the user scrolls upward mid-animation", () => {
    let api!: TranscriptScrollApi;
    const { container } = render(
      <Harness ownerKey="smooth-interrupt" onApi={(a) => { api = a; }} />,
    );
    const el = container.firstElementChild as HTMLDivElement;
    setMetrics(el, { scrollHeight: 2000, clientHeight: 500, scrollTop: 200 });
    fireEvent.scroll(el);
    expect(api.isFollowing()).toBe(false);

    el.scrollTo = vi.fn();
    act(() => {
      api.scrollToBottom({ smooth: true });
    });

    // Animation advances downward to 800
    setMetrics(el, { scrollHeight: 2000, clientHeight: 500, scrollTop: 800 });
    fireEvent.scroll(el);

    // User scrolls upward via wheel
    fireEvent.wheel(el, { deltaY: -40 });
    setMetrics(el, { scrollHeight: 2000, clientHeight: 500, scrollTop: 720 });
    fireEvent.scroll(el);
    expect(api.isFollowing()).toBe(false);
  });

  it("falls back to instant scrollToBottom when prefers-reduced-motion is enabled", () => {
    const origMatchMedia = window.matchMedia;
    window.matchMedia = vi.fn().mockReturnValue({ matches: true }) as unknown as typeof window.matchMedia;
    try {
      let api!: TranscriptScrollApi;
      const { container } = render(
        <Harness ownerKey="smooth-reduced" onApi={(a) => { api = a; }} />,
      );
      const el = container.firstElementChild as HTMLDivElement;
      setMetrics(el, { scrollHeight: 2000, clientHeight: 500, scrollTop: 200 });
      fireEvent.scroll(el);
      const scrollToSpy = vi.fn();
      el.scrollTo = scrollToSpy;

      act(() => {
        api.scrollToBottom({ smooth: true });
      });

      expect(scrollToSpy).not.toHaveBeenCalled();
      expect(el.scrollTop).toBe(1500);
      expect(api.isFollowing()).toBe(true);
    } finally {
      window.matchMedia = origMatchMedia;
    }
  });
});
```

(Adapt `Harness` / `setMetrics` helper names to match the existing helpers in `desktop/src/hooks/useTranscriptScroll.test.tsx`.)

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/useTranscriptScroll.test.tsx`
Expected: FAIL because `scrollToBottom` currently takes no arguments and does not call `el.scrollTo({ behavior: "smooth" })`.

- [ ] **Step 3: Implement smooth scroll coordination in `desktop/src/hooks/useTranscriptScroll.ts`**

Update `TranscriptScrollApi`:
```ts
scrollToBottom: (options?: { smooth?: boolean }) => void;
```

Add helper and ref inside `useTranscriptScroll`:
```ts
const SMOOTH_SCROLL_TIMEOUT_MS = 650;

function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}
```

Inside `useTranscriptScroll`:
- Add `smoothTargetRef = useRef<{ lastTop: number; timer: ReturnType<typeof setTimeout> | null } | null>(null)`.
- Add `clearSmoothTarget = useCallback(() => { ... }, [])` that clears the timer and sets `smoothTargetRef.current = null`.
- Add `finishSmoothScroll = useCallback((el: HTMLDivElement) => { clearSmoothTarget(); coordRef.current?.requestLatest(); const max = Math.max(0, el.scrollHeight - el.clientHeight); if (max - el.scrollTop <= 2) { coordRef.current?.acknowledgeWrite(el.scrollTop, max); } else { write({ kind: "write", top: max, following: true }); } }, [clearSmoothTarget, write])`.
- Update `scrollToBottom`:
  ```ts
  const scrollToBottom = useCallback(
    (options?: { smooth?: boolean }) => {
      const el = elRef.current;
      clearSmoothTarget();
      if (!el) {
        coordRef.current?.requestLatest();
        return;
      }
      const wantsSmooth =
        Boolean(options?.smooth) &&
        !prefersReducedMotion() &&
        typeof el.scrollTo === "function";
      if (!wantsSmooth) {
        coordRef.current?.requestLatest();
        write({ kind: "write", top: el.scrollHeight - el.clientHeight, following: true });
        return;
      }
      const max = Math.max(0, el.scrollHeight - el.clientHeight);
      if (max - el.scrollTop <= 1) {
        coordRef.current?.requestLatest();
        coordRef.current?.acknowledgeWrite(el.scrollTop, max);
        return;
      }
      const timer = setTimeout(() => {
        const current = elRef.current;
        if (!current || smoothTargetRef.current === null) return;
        finishSmoothScroll(current);
      }, SMOOTH_SCROLL_TIMEOUT_MS);
      smoothTargetRef.current = { lastTop: el.scrollTop, timer };
      el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
    },
    [clearSmoothTarget, finishSmoothScroll, write],
  );
  ```
- In `planLayout`: right after checking `if (!el || !coord) return null;`, add `if (smoothTargetRef.current !== null) return null;` so layout ticks don't cancel an in-flight smooth animation.
- In the `useEffect` (`[ownerKey, mounted]`):
  - At the top of `onScroll`:
    ```ts
    const smooth = smoothTargetRef.current;
    if (smooth !== null) {
      if (top < smooth.lastTop - 2) {
        // User scrolled upward during animation -> cancel smooth scroll and hand control back.
        clearSmoothTarget();
      } else {
        smooth.lastTop = top;
        if (max - top <= 1) {
          finishSmoothScroll(el);
        }
        return;
      }
    }
    ```
  - Add interruption & completion listeners on `el`:
    - `wheel`: if `smoothTargetRef.current !== null && e.deltaY < 0`, call `clearSmoothTarget()`.
    - `touchstart` / `pointerdown`: if `smoothTargetRef.current !== null`, call `clearSmoothTarget()`.
    - `scrollend`: if `smoothTargetRef.current !== null && el.scrollHeight - el.clientHeight - el.scrollTop <= 2`, call `finishSmoothScroll(el)`.
  - Clean up all added listeners and call `clearSmoothTarget()` in the effect cleanup!

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/hooks/useTranscriptScroll.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useTranscriptScroll.ts desktop/src/hooks/useTranscriptScroll.test.tsx
git commit -m "feat(desktop): add smooth scrollToBottom coordination to useTranscriptScroll"
```

---

### Task 3: Integrate `<ScrollToBottomButton />` into `ChatView` and Update Scroller Selectors

**Files:**
- Modify: `desktop/src/components/ChatView.tsx`
- Modify: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes:
  - `ScrollToBottomButton`, `shouldShowScrollToBottom` from `./ScrollToBottomButton`
  - `scrollToBottom(options?: { smooth?: boolean })` from `useTranscriptScroll`
- Produces: `ChatView` renders floating `[data-testid="scroll-to-bottom-button"]` inside its outer `relative` wrapper whenever scrolled up `>= 1` viewport height.

- [ ] **Step 1: Update legacy `container.firstElementChild` scroller lookups in `desktop/src/components/ChatView.test.tsx` and add failing tests for the scroll-to-bottom button**

1. Add a helper near the top of `desktop/src/components/ChatView.test.tsx`:
```ts
const getScroller = (container: HTMLElement) =>
  container.querySelector("[data-transcript-scroller]") as HTMLElement;
```
Replace the ~20 occurrences of `container.firstElementChild` that fetch the scroller element in `ChatView.test.tsx` with `getScroller(container)` (leave line 928 `first.firstElementChild` untouched since it inspects an item node).

2. Add a new test suite at the bottom of `desktop/src/components/ChatView.test.tsx`:

```tsx
describe("ChatView floating scroll-to-bottom button", () => {
  it("hides at bottom or < 1 viewport up, appears >= 1 viewport up, and smoothly scrolls to bottom on click", () => {
    const list: Item[] = Array.from({ length: 20 }, (_, i) => ({
      type: "agentMessage",
      id: `m-${i}`,
      text: `message ${i}`,
    }));
    const remembered: Array<[string, ViewAnchor | null]> = [];
    const { container, queryByTestId } = render(
      <ChatView
        items={list}
        threadId="t-scroll-btn"
        onRememberView={(id, anchor) => remembered.push([id, anchor])}
      />,
    );
    const scroller = getScroller(container);

    Object.defineProperty(scroller, "scrollHeight", { value: 2400, configurable: true });
    Object.defineProperty(scroller, "clientHeight", { value: 600, configurable: true });
    let top = 1800;
    Object.defineProperty(scroller, "scrollTop", {
      get: () => top,
      set: (v: number) => { top = v; },
      configurable: true,
    });
    const scrollToSpy = vi.fn();
    scroller.scrollTo = scrollToSpy;

    // At bottom -> hidden
    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();

    // Scrolled up less than 1 viewport (distance = 1800 - 1201 = 599 < 600) -> hidden
    top = 1201;
    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();

    // Scrolled up 1 full viewport (distance = 1800 - 1200 = 600 >= 600) -> visible
    top = 1200;
    fireEvent.scroll(scroller);
    const btn = queryByTestId("scroll-to-bottom-button")!;
    expect(btn).not.toBeNull();

    // Clicking button hides it immediately, triggers smooth scroll, and clears view anchor
    fireEvent.click(btn);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();
    expect(scrollToSpy).toHaveBeenCalledWith({ top: 2400, behavior: "smooth" });
    expect(remembered[remembered.length - 1]).toEqual(["t-scroll-btn", null]);
  });

  it("hides button when switching to a different thread at bottom", () => {
    const list: Item[] = Array.from({ length: 10 }, (_, i) => ({
      type: "agentMessage",
      id: `m-${i}`,
      text: `msg ${i}`,
    }));
    const { container, queryByTestId, rerender } = render(
      <ChatView items={list} threadId="t-a" />,
    );
    const scroller = getScroller(container);
    Object.defineProperty(scroller, "scrollHeight", { value: 2400, configurable: true });
    Object.defineProperty(scroller, "clientHeight", { value: 600, configurable: true });
    let top = 200;
    Object.defineProperty(scroller, "scrollTop", {
      get: () => top,
      set: (v: number) => { top = v; },
      configurable: true,
    });

    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).not.toBeNull();

    top = 1800;
    rerender(<ChatView items={list} threadId="t-b" />);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();
  });
});
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx -t "floating scroll-to-bottom button"`
Expected: FAIL because `ChatView` does not render `ScrollToBottomButton` yet.

- [ ] **Step 3: Wire `ScrollToBottomButton` into `desktop/src/components/ChatView.tsx`**

1. Import `ScrollToBottomButton` and `shouldShowScrollToBottom` from `./ScrollToBottomButton`.
2. Add state and sync helper inside `ChatView`:
```ts
const [showScrollToBottom, setShowScrollToBottom] = useState(false);

const syncScrollToBottomButton = useCallback(() => {
  const el = elRef.current;
  if (!el) {
    setShowScrollToBottom(false);
    return;
  }
  const next = shouldShowScrollToBottom({
    scrollHeight: el.scrollHeight,
    clientHeight: el.clientHeight,
    scrollTop: el.scrollTop,
    itemCount: itemsRef.current.length,
  });
  setShowScrollToBottom(next);
}, []);
```
3. Attach a passive `scroll` listener on `elRef.current` (or call `syncScrollToBottomButton()` inside the scroll listener + inside `layoutTickRef` + on `[threadId, items.length]` effect) so both user scrolls and programmatic layout changes keep `showScrollToBottom` accurate:
```ts
useEffect(() => {
  const el = elRef.current;
  if (!el) return;
  syncScrollToBottomButton();
  el.addEventListener("scroll", syncScrollToBottomButton, { passive: true });
  return () => {
    el.removeEventListener("scroll", syncScrollToBottomButton);
  };
}, [threadId, items.length, syncScrollToBottomButton]);
```
Also invoke `syncScrollToBottomButton()` at the end of `layoutTickRef.current` (so container resize or content shrink updates visibility immediately).
4. Add `handleScrollToBottom`:
```ts
const handleScrollToBottom = useCallback(() => {
  setShowScrollToBottom(false);
  if (bottomSpacerCount > 0 && windowItemCount > 0) {
    requestFocus({
      index: windowItemCount - 1,
      before: DEFAULT_LIMITS.buffer,
      after: 0,
    });
    scrollToBottom();
  } else {
    scrollToBottom({ smooth: true });
  }
  if (threadId) {
    onRememberView?.(threadId, null);
  }
}, [bottomSpacerCount, windowItemCount, requestFocus, scrollToBottom, threadId, onRememberView]);
```
(Confirm `DEFAULT_LIMITS` is imported from `../lib/transcriptWindow` in `ChatView.tsx`; if not, import it or use the existing buffer constant in `ChatView.tsx`.)
5. Wrap the returned `<div ref={setScroller} data-transcript-scroller="" ...>` and `<ScrollToBottomButton visible={showScrollToBottom} onClick={handleScrollToBottom} />` inside:
```tsx
<div className="relative flex min-h-0 flex-1 flex-col">
  <div
    ref={setScroller}
    data-thread-id={threadId ?? undefined}
    data-transcript-scroller=""
    className="min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-4 py-3 md:[scrollbar-gutter:stable_both-edges]"
    onMouseUp={enableTextSelection ? handleTranscriptMouseUp : undefined}
  >
    {/* existing children unchanged */}
  </div>
  <ScrollToBottomButton
    visible={showScrollToBottom}
    onClick={handleScrollToBottom}
  />
</div>
```

- [ ] **Step 4: Run `ChatView.test.tsx` to verify all existing and new tests pass**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx`
Expected: PASS (all existing tests + new scroll-to-bottom button tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "feat(desktop): integrate floating scroll-to-bottom button in ChatView"
```

---

### Task 4: Full Verification & Visual Inspection

**Files:**
- Verify: `desktop/` unit tests, TypeScript build, and visual rendering via `ui-screenshot` skill

**Interfaces:**
- Consumes: Tasks 1–3

- [ ] **Step 1: Run full desktop test suite and production build**

Run: `cd desktop && npm test && npm run build`
Expected: All Vitest tests pass and `tsc && vite build` exits 0 with zero errors.

- [ ] **Step 2: Visual verification in light and dark themes**

Load the `ui-screenshot` skill and capture `session-view` (or a scrolled-up state where `ScrollToBottomButton` is visible) in both light and dark themes (`--viewport` >= 650 for `session-view`, >= 900 for `transcript-window`). Inspect the captured PNGs with `view_image` to verify:
- Light theme: white circular floating button, soft diffused shadow, dark double downward chevron matching the reference design.
- Dark theme: elevated dark circular button, subtle border + deep shadow, light double downward chevron.
- Positioning: sits cleanly in the bottom-right corner above the composer with clear breathing room from the right scrollbar gutter and without overlapping message text.

- [ ] **Step 3: Run browser layout checks if applicable**

Run: `cd desktop && npm run test:browser:session-view && npm run test:browser:composer-alignment`
Expected: Both browser checks exit 0 (confirming WKWebView/Chromium layout and composer alignment invariants are untouched).
