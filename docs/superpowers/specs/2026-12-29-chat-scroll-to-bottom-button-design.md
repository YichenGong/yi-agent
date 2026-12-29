# ChatView Floating Scroll-to-Bottom Button Design

**Date:** 2026-12-29
**Scope:** Desktop & Mobile `ChatView` transcript scroll area (main session, side chat panel, and mobile view)

## 1. Goal & User Experience

When reading earlier messages in a conversation and scrolling up by at least one viewport height, a floating circular button appears in the bottom-right corner of the conversation area. Clicking it smoothly scrolls back to the bottom of the conversation and resumes auto-following live output.

Key user-confirmed decisions:
- **Scope:** Built directly into `ChatView` so main session, side chat panel (`SideChatPanel`), and mobile views all share identical behavior automatically.
- **Trigger threshold:** Visible when the distance from the bottom is at least one viewport height (`distanceFromBottom >= clientHeight`).
- **Scroll behavior:** Smooth scroll to the bottom when the transcript tail is mounted; for very long virtualized sessions where the tail is unmounted (`bottomSpacerCount > 0`), jump the window back to the tail and land at the bottom cleanly without scrolling across blank spacer space.
- **Visual theme:** Light theme matches the reference design (pure white circular surface, soft drop shadow, centered dark double downward chevron). Dark theme adapts to the app's elevated dark floating surface (elevated charcoal circle, subtle border and deeper shadow, light double downward chevron).

## 2. Architecture & DOM Layout

### 2.1 Container Structure (`ChatView`)

`ChatView` currently returns `<div ref={setScroller} data-transcript-scroller="" ...>` as its root element. Placing an `absolute` button inside the scrolling `div` would cause it to scroll with content, while relying on external host containers (`MainLayout`, `SideChatPanel`, fixtures) to provide `position: relative` creates fragile implicit coupling.

Instead, `ChatView` wraps the scroller and floating button in a thin outer shell:

```tsx
<div className="relative flex min-h-0 flex-1 flex-col">
  <div
    ref={setScroller}
    data-thread-id={threadId ?? undefined}
    data-transcript-scroller=""
    className="min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-4 py-3 md:[scrollbar-gutter:stable_both-edges]"
    onMouseUp={enableTextSelection ? handleTranscriptMouseUp : undefined}
  >
    {/* existing data-transcript-content and popovers unchanged */}
  </div>
  <ScrollToBottomButton
    visible={showScrollToBottom}
    onClick={handleScrollToBottom}
  />
</div>
```

Critical invariants preserved:
- `div[data-transcript-scroller]` remains a **block-level** scroll container (no `flex` / `flex-col` on the scroller itself), preserving the macOS WKWebView `scrollbar-gutter: stable both-edges` centering fix.
- `ScrollToBottomButton` sits outside the scroll flow (`absolute right-5 bottom-4 z-10`), so it never alters `scrollHeight`, spacer math, or `ResizeObserver` row geometry.
- Legacy tests in `ChatView.test.tsx` that queried `container.firstElementChild` to locate the scroller will be updated to query `container.querySelector("[data-transcript-scroller]")` (the documented stable selector).

### 2.2 Visibility Computation

Define a pure helper function:

```ts
export function shouldShowScrollToBottom(metrics: {
  scrollHeight: number;
  clientHeight: number;
  scrollTop: number;
  itemCount: number;
}): boolean {
  const { scrollHeight, clientHeight, scrollTop, itemCount } = metrics;
  if (itemCount <= 0 || clientHeight <= 0) return false;
  const distanceFromBottom = Math.max(0, scrollHeight - clientHeight - scrollTop);
  return distanceFromBottom >= clientHeight;
}
```

State update rules in `ChatView`:
- Maintain a single boolean state `showScrollToBottom` (default `false`).
- Re-evaluate via a lightweight `syncScrollToBottomButton()` callback whenever:
  - The scroller receives a `scroll` event (user scroll or programmatic scroll).
  - Container or content layout changes (`onLayoutChange` / `ResizeObserver` callback and layout effect).
  - `threadId` or `items.length` changes.
- Only call `setShowScrollToBottom(next)` when `next` differs from the previous value (React `setState` bailout), avoiding re-renders during continuous scrolling or streaming.
- Clicking the button immediately sets `showScrollToBottom` to `false` so the user gets instant feedback instead of waiting for the smooth animation to finish.

## 3. Smooth Scroll & Coordinator Interaction

### 3.1 Extending `useTranscriptScroll`

`useTranscriptScroll` owns `TranscriptScrollCoordinator` and filters programmatic `scroll` echoes. Native `el.scrollTo({ top, behavior: "smooth" })` emits multiple intermediate `scroll` events as `scrollTop` animates downward. Without coordination, the first intermediate event (where `maxTop - top > 1`) would be misread as a user scroll away from the bottom, turning `followingIntent` off.

Extend `scrollToBottom` in `TranscriptScrollApi`:

```ts
scrollToBottom: (options?: { smooth?: boolean }) => void;
```

Behavior when `options?.smooth === true`:
1. Check `prefers-reduced-motion: reduce` and whether `typeof el.scrollTo === "function"`. If reduced motion is requested or `scrollTo` is unavailable (e.g. jsdom without polyfill), fall back to the existing instant `scrollToBottom()` path.
2. Otherwise:
   - Start a `smoothTargetRef` state: `{ lastTop: el.scrollTop, timer: ReturnType<typeof setTimeout> | null }`.
   - Call `el.scrollTo({ top: el.scrollHeight, behavior: "smooth" })`.
   - Set a safety fallback timeout (`650ms`) so if `scrollHeight` shrinks or the browser finishes slightly before `maxTop - top <= 1`, the hook finalizes cleanly: clears `smoothTargetRef`, snaps to `scrollHeight` if within reach or calls `coord.requestLatest()` + `write(...)`.
3. While `smoothTargetRef.current !== null`:
   - **Programmatic downward progress (`onScroll`)**: If `top >= smooth.lastTop - 1`:
     - Update `smooth.lastTop = top`.
     - If `max - top <= 1`: animation reached the bottom -> finalize (`clearSmoothTarget()`, `coord.requestLatest()`, `coord.acknowledgeWrite(top, max)`).
     - Otherwise return without calling `coord.acceptUserScroll(...)`.
   - **User interruption**:
     - If `onScroll` observes upward movement (`top < smooth.lastTop - 2`), OR
     - The scroller receives `wheel` with `deltaY < 0`, `touchstart`, or `pointerdown`:
     - Immediately call `clearSmoothTarget()` and let normal user scroll handling take over (`followingIntent = false`), never fighting the user.
   - **Layout writes during smooth scroll**: While `smoothTargetRef.current !== null`, `planLayout()` returns `null` (skips instant `scrollTop` overwrites that would cancel the smooth animation). Once finalized at the bottom, normal `planLayout()` following resumes.
   - **`scrollend` event** (where supported): If `smoothTargetRef.current !== null` when `scrollend` fires and `max - el.scrollTop <= 2`, finalize immediately.
4. Cleanup on unmount or `ownerKey` change always clears any active `smoothTargetRef` timer and listeners.

### 3.2 Virtualized Long Sessions (`bottomSpacerCount > 0`)

In `ChatView`, when the user has scrolled far up in a long conversation, `useTranscriptWindow` unmounts the tail messages and renders `spacerBottom` (`bottomSpacerCount > 0`). Smoothly animating across tens of thousands of pixels of placeholder spacer causes blank frames and inaccurate landing heights.

Therefore, `handleScrollToBottom` in `ChatView` handles both cases explicitly:
- Set `setShowScrollToBottom(false)` immediately.
- If `bottomSpacerCount > 0`:
  - Call `requestFocus({ index: Math.max(0, windowItemCount - 1), before: DEFAULT_LIMITS.buffer, after: 0 })` to remount the tail window immediately.
  - Call instant `scrollToBottom()` (so the layout effect lands at the real bottom as soon as the tail mounts).
- Else (`bottomSpacerCount === 0`, tail is already mounted):
  - Call `scrollToBottom({ smooth: true })`.
- If `threadId` is non-null, call `onRememberView?.(threadId, null)` so the persisted view anchor resets to bottom.

## 4. Visual Design & Semantic Tokens

### 4.1 Component: `ScrollToBottomButton`

File: `desktop/src/components/ScrollToBottomButton.tsx`

- **Positioning:** `absolute right-5 bottom-4 z-10` inside `ChatView`'s `relative` wrapper.
- **Geometry:** Circular `h-10 w-10` (`40px × 40px`), `rounded-full`, flex-centered icon.
- **Icon:** 18×18px inline SVG double downward chevron (`viewBox="0 0 20 20"`, `stroke="currentColor"`, `strokeWidth="1.9"`, `strokeLinecap="round"`, `strokeLinejoin="round"`):
  - Upper chevron: `M5.5 6.5 L10 11 L14.5 6.5`
  - Lower chevron: `M5.5 11.5 L10 16 L14.5 11.5`
- **Visibility transition:** Keep the button non-interactive and hidden when `!visible` (either conditional render or `opacity-0 translate-y-2 pointer-events-none` with `aria-hidden`/`tabIndex={-1}` — actually conditional mount or explicit `data-visible`? Conditional render when `!visible` keeps the DOM clean and matches existing `ChatView` overlays like `SelectionPopover` and `TraceTimeline`, while an entrance CSS transition or `@keyframes` fade-up gives smooth appearance without leaving hidden buttons in the tab order or DOM queries). Let's use conditional render (`if (!visible) return null;`) with a lightweight CSS entrance animation (`scroll-bottom-enter`: 150ms fade + 4px slide-up, disabled under `prefers-reduced-motion`).
- **Accessibility & i18n:**
  - `type="button"`
  - `data-testid="scroll-to-bottom-button"`
  - `aria-label={t("chat.scrollToBottom")}`
  - `title={t("chat.scrollToBottom")}`
  - Keyboard focus ring: `focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent-solid)] focus-visible:ring-offset-2 focus-visible:ring-offset-surface`

### 4.2 Theme Tokens (`desktop/src/index.css`)

Add semantic CSS variables in `:root` (dark theme) and `[data-theme="light"]`:

Dark theme (`:root`):
```css
--scroll-bottom-bg: #242933;
--scroll-bottom-hover: #2d3340;
--scroll-bottom-border: rgb(255 255 255 / 0.10);
--scroll-bottom-fg: #f3f5f8;
--scroll-bottom-shadow: 0 6px 20px -4px rgb(0 0 0 / 0.55), 0 2px 8px -2px rgb(0 0 0 / 0.35);
--scroll-bottom-shadow-hover: 0 8px 24px -4px rgb(0 0 0 / 0.65), 0 3px 10px -2px rgb(0 0 0 / 0.42);
```

Light theme (`[data-theme="light"]`):
```css
--scroll-bottom-bg: #ffffff;
--scroll-bottom-hover: #f9fafb;
--scroll-bottom-border: rgb(15 23 42 / 0.06);
--scroll-bottom-fg: #272a30;
--scroll-bottom-shadow: 0 4px 16px -2px rgb(15 23 42 / 0.12), 0 2px 6px -1px rgb(15 23 42 / 0.06);
--scroll-bottom-shadow-hover: 0 6px 20px -2px rgb(15 23 42 / 0.16), 0 3px 8px -1px rgb(15 23 42 / 0.08);
```

### 4.3 i18n Keys

- `desktop/src/lib/i18n/messages/zh/shell.ts`: `"chat.scrollToBottom": "回到底部"`
- `desktop/src/lib/i18n/messages/en/shell.ts`: `"chat.scrollToBottom": "Scroll to bottom"`

## 5. Testing & Verification Strategy

1. **Unit tests (`vitest`):**
   - `ScrollToBottomButton.test.tsx`: renders circular button with accessible label/title and double-chevron SVG when `visible=true`, returns `null` when `visible=false`, fires `onClick`.
   - `useTranscriptScroll.test.tsx`:
     - `scrollToBottom({ smooth: true })` invokes `el.scrollTo({ top, behavior: "smooth" })`.
     - Intermediate downward `scroll` events during smooth scroll do not disable `isFollowing()` once the bottom is reached.
     - User upward scroll or `wheel` (`deltaY < 0`) during smooth scroll cancels the transition and leaves `isFollowing() === false`.
     - Respects `prefers-reduced-motion: reduce` by falling back to instant scroll.
   - `ChatView.test.tsx`:
     - Existing tests updated from `container.firstElementChild` to `[data-transcript-scroller]`.
     - Button stays hidden when at bottom or scrolled up by `< clientHeight`.
     - Button appears when scrolled up by `>= clientHeight`.
     - Clicking button hides it immediately, invokes smooth scroll when tail is mounted, and jumps to tail + bottom when `bottomSpacerCount > 0`.
     - Switching threads resets button visibility appropriately.
2. **Build & visual verification:**
   - `cd desktop && npm test && npm run build` passes cleanly.
   - Visual inspection via `ui-screenshot` skill in both light and dark themes confirming button appearance, shadow, double-chevron icon, and bottom-right spacing above the composer.
