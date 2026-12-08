# 会话主内容区居中限宽（max-w-3xl）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Center and constrain the desktop session transcript and bottom composer area to `max-w-3xl` (768px) with aligned horizontal gutters, while keeping the scrollbar flush on the right edge and leaving mobile/narrow viewports uncrowded.

**Architecture:** Keep `ChatView`'s outer `[data-transcript-scroller]` container full-width so the scrollbar remains on the window's right edge and wheel scrolling works across the entire pane, then wrap the transcript children inside an inner centered flex column (`data-transcript-content`, `mx-auto flex w-full max-w-3xl flex-col`). Apply matching `mx-auto w-full max-w-3xl` centering to `App.tsx`'s chat-mode composer wrapper and align `SessionErrorBanner`'s horizontal padding (`px-4`) with `MessageInput`, feedback text, and `ChatView`.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest + `@testing-library/react`, headless Chrome screenshot CLI (`desktop/scripts/browser/shot.mjs`).

## Global Constraints

- Spec source: `docs/superpowers/specs/2026-12-08-session-content-max-width-design.md`
- Unified content max-width: `max-w-3xl` (768px), matching the empty-session home composer width.
- Outer `[data-transcript-scroller]` stays full-width (`flex min-w-0 flex-1 flex-col overflow-x-hidden overflow-y-auto px-4 py-3`) so the scrollbar stays flush right and side whitespace remains scrollable.
- Narrow/mobile viewports (`<= 768px`) naturally fill `w-full` with only the `px-4` (16px) minimum gutter; no extra squeeze.
- `StatusBar`, `CacheNotice`, `ApprovalBanner`, `SideBackBar`, `ApprovalDialog`, and `ProjectKanban` remain full-width and unchanged.
- Virtual scrolling spacers (`data-spacer="top"` / `data-spacer="bottom"`) must keep `shrink-0` inside a `flex-col` container so flex never collapses them to `0px`.
- No emoji in code comments, UI copy, or commit messages.
- Commit messages follow conventional commits without `Co-Authored-By` trailers.

---

### Task 1: Add centered `max-w-3xl` content column inside `ChatView`

**Files:**
- Modify: `desktop/src/components/ChatView.tsx:1169-1297`
- Test: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes: existing `ChatView` props and `[data-transcript-scroller]` container in `desktop/src/components/ChatView.tsx`.
- Produces: inner wrapper `<div data-transcript-content="" className="mx-auto flex w-full max-w-3xl flex-col">` inside `[data-transcript-scroller]`, containing `TranscriptPlaceholder`, `[data-load-older-banner]`, `[data-spacer="top"]`, `HistoryWindow`, `LiveTail`, `[data-spacer="bottom"]`, retry banner, and error alert.

- [ ] **Step 1: Write the failing test in `desktop/src/components/ChatView.test.tsx`**

Append a new `describe` block at the end of `desktop/src/components/ChatView.test.tsx`:

```tsx
describe("ChatView centered content column", () => {
  it("keeps the scroller full-width and centers transcript content inside max-w-3xl", () => {
    const { container } = render(
      <ChatView
        items={[
          { type: "userMessage", id: "u1", text: "hello" },
          { type: "agentMessage", id: "a1", text: "world" },
        ]}
        threadId="t-center"
      />,
    );

    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]");
    const content = container.querySelector<HTMLElement>("[data-transcript-content]");
    expect(scroller).not.toBeNull();
    expect(content).not.toBeNull();
    expect(content!.parentElement).toBe(scroller);
    expect(scroller!.className).toContain("px-4");
    expect(scroller!.className).not.toContain("max-w-3xl");
    expect(content!.className).toContain("mx-auto");
    expect(content!.className).toContain("w-full");
    expect(content!.className).toContain("max-w-3xl");
    expect(content!.className).toContain("flex-col");

    // Spacers and message rows live inside the centered column.
    expect(content!.querySelector('[data-spacer="top"]')).not.toBeNull();
    expect(content!.querySelector('[data-spacer="bottom"]')).not.toBeNull();
    expect(content!.querySelector('[data-item-id="u1"]')).not.toBeNull();
    expect(content!.querySelector('[data-item-id="a1"]')).not.toBeNull();
  });
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx -t "centers transcript content inside max-w-3xl"`
Expected: FAIL (`expect(content).not.toBeNull()` fails because `[data-transcript-content]` does not exist yet).

- [ ] **Step 3: Wrap transcript children in `[data-transcript-content]` in `desktop/src/components/ChatView.tsx`**

In `desktop/src/components/ChatView.tsx`, keep `[data-transcript-scroller]` unchanged and wrap all of its children in a single centered column div:

```tsx
  return (
    <div
      ref={setScroller}
      data-thread-id={threadId ?? undefined}
      // 稳定的「这是转录滚动容器」标记：设计/验收脚本按它取元素（`data-thread-id`
      // 只表达归属，换会话就变，且旁支的合成 id 也不适合当选择器）。
      data-transcript-scroller=""
      className="flex min-w-0 flex-1 flex-col overflow-x-hidden overflow-y-auto px-4 py-3"
    >
      {/* 居中限宽内容列：滚动容器本身铺满整列以保证滚动条贴右且两侧留白可滚，
          正文/占位/spacer 统一收窄到 max-w-3xl，与空会话首页和底部输入卡对齐。 */}
      <div
        data-transcript-content=""
        className="mx-auto flex w-full max-w-3xl flex-col"
      >
        {/* ...existing TranscriptPlaceholder, load-older banner, spacerTop,
            HistoryWindow, LiveTail, spacerBottom, retrying banner, error alert... */}
      </div>
    </div>
  );
```

- [ ] **Step 4: Run `ChatView` tests to verify everything passes**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx`
Expected: PASS (all existing virtual-scroll, anchor, and streaming tests plus the new centering test pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "feat(desktop): center ChatView transcript content inside max-w-3xl"
```

---

### Task 2: Center chat-mode composer wrapper and align `SessionErrorBanner` padding

**Files:**
- Modify: `desktop/src/App.tsx:6145-6150`
- Modify: `desktop/src/components/SessionErrorBanner.tsx:36-43`
- Test: `desktop/src/App.test.tsx`
- Test: `desktop/src/components/SessionErrorBanner.test.tsx`

**Interfaces:**
- Consumes: `composerSection` rendered inside `<div key="composer">` in `desktop/src/App.tsx`, and `SessionErrorBanner` in `desktop/src/components/SessionErrorBanner.tsx`.
- Produces:
  - `<div key="composer" className={isHomeEmpty ? "w-full max-w-3xl" : "mx-auto w-full max-w-3xl"}>` in `desktop/src/App.tsx`.
  - `[data-testid="session-error-banner"]` outer container with `className="shrink-0 px-4 pt-2.5"` in `desktop/src/components/SessionErrorBanner.tsx`.

- [ ] **Step 1: Write the failing tests in `desktop/src/components/SessionErrorBanner.test.tsx` and `desktop/src/App.test.tsx`**

In `desktop/src/components/SessionErrorBanner.test.tsx`, add a test case inside `describe("SessionErrorBanner", ...)`:

```tsx
  it("uses px-4 horizontal padding to align with MessageInput and ChatView", () => {
    render(<SessionErrorBanner message="alignment check" />);
    const banner = screen.getByTestId("session-error-banner");
    expect(banner.className).toContain("px-4");
    expect(banner.className).not.toContain("px-3");
  });
```

In `desktop/src/App.test.tsx`, inside the `"returns to the transcript layout once the session has messages"` test (around line 12004), assert that the composer wrapper is centered with `max-w-3xl` in chat mode as well:

```tsx
    const chatComposer = document.querySelector<HTMLElement>('[data-composer-variant="chat"]');
    expect(chatComposer).not.toBeNull();
    expect(document.querySelector('[data-composer-variant="home"]')).toBeNull();
    const composerWrap = chatComposer!.parentElement;
    expect(composerWrap).not.toBeNull();
    expect(composerWrap!.className).toContain("mx-auto");
    expect(composerWrap!.className).toContain("w-full");
    expect(composerWrap!.className).toContain("max-w-3xl");
```

- [ ] **Step 2: Run the two test files to verify the new assertions fail**

Run: `cd desktop && npx vitest run src/components/SessionErrorBanner.test.tsx && npx vitest run src/App.test.tsx -t "returns to the transcript layout once the session has messages"`
Expected: FAIL (`SessionErrorBanner` still has `px-3`; `App` chat composer wrapper has empty `className`).

- [ ] **Step 3: Update `desktop/src/components/SessionErrorBanner.tsx` and `desktop/src/App.tsx`**

In `desktop/src/components/SessionErrorBanner.tsx`, change line 42 from:

```tsx
      className="shrink-0 px-3 pt-2.5"
```

to:

```tsx
      className="shrink-0 px-4 pt-2.5"
```

In `desktop/src/App.tsx`, change lines 6145-6148 from:

```tsx
                <div
                  key="composer"
                  className={isHomeEmpty ? "w-full max-w-3xl" : undefined}
                >
```

to:

```tsx
                <div
                  key="composer"
                  className={isHomeEmpty ? "w-full max-w-3xl" : "mx-auto w-full max-w-3xl"}
                >
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/SessionErrorBanner.test.tsx && npx vitest run src/App.test.tsx -t "returns to the transcript layout once the session has messages"`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx desktop/src/components/SessionErrorBanner.tsx desktop/src/components/SessionErrorBanner.test.tsx
git commit -m "feat(desktop): center chat composer to max-w-3xl and align error banner padding"
```

---

### Task 3: Full desktop verification and visual screenshot check

**Files:**
- Verify only (no code edits expected unless a test or visual check catches an issue).

**Interfaces:**
- Consumes: `desktop/package.json` scripts (`test`, `build`, `shot`).
- Produces: verified desktop test suite, production build, and visual screenshots confirming wide-viewport centering and narrow-viewport fit.

- [ ] **Step 1: Run the full desktop test suite and TypeScript/Vite build**

Run: `cd desktop && npm test && npm run build`
Expected: all Vitest tests pass and `npm run build` exits 0.

- [ ] **Step 2: Capture headless Chrome screenshots to verify visual alignment**

Run:
```bash
cd desktop
npm run shot -- --page session-completeness --viewport 1280x800
npm run shot -- --page session-view --viewport 700x900
```

Inspect both generated PNGs with `view_image` to verify:
- On `1280x800`: transcript content is centered inside `max-w-3xl` with symmetric horizontal whitespace, scrollbar stays flush on the right edge, and there is no horizontal overflow.
- On `700x900`: content fills available width cleanly with `16px` (`px-4`) horizontal margin and no clipping.

- [ ] **Step 3: Run browser-based transcript regression checks (if Chrome is available)**

Run:
```bash
cd desktop
node scripts/browser/session-view-check.mjs
node scripts/browser/transcript-window-check.mjs
```
Expected: both scripts exit 0 (confirming the inner `[data-transcript-content]` wrapper preserves virtual scrolling, spacer heights, and view-anchor restoration).

- [ ] **Step 4: Run repository CI gate (`just ci`) before handing off**

Run: `cd yi-agent-rs && just ci`
Expected: exit 0.
