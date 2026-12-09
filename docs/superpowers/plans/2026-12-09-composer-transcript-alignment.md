# 修复会话底部输入框与上方消息流未对齐 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Align the bottom composer card, error banner, and feedback line edge-to-edge with the centered `max-w-3xl` transcript column in `ChatView` across both wide desktop and narrow mobile viewports.

**Architecture:** Mirror `ChatView`'s outer-gutter / inner-max-width box model on the chat-mode composer: move the horizontal `px-4` gutter onto `App.tsx`'s full-width `<div key="composer">` outer wrapper, center the inner `[data-composer-inner]` wrapper with `mx-auto w-full max-w-3xl`, and remove the redundant inner `px-4` from `MessageInput` (chat variant), `SessionErrorBanner`, and the composer feedback line so they occupy the full 768px column instead of 736px.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest + `@testing-library/react`, headless Chrome screenshot CLI (`desktop/scripts/browser/shot.mjs`).

## Global Constraints

- Spec source: `docs/superpowers/specs/2026-12-09-composer-transcript-alignment-design.md`
- Both `[data-transcript-content]` and `[data-testid="composer-card"]` must resolve to the exact same `768px` centered column on wide desktop viewports (`> 800px`) and `100% - 32px` (`16px` left/right gutter) on narrow/mobile viewports (`<= 800px`).
- Preserve `<div key="composer">` element type and inner structure across `isHomeEmpty` transitions so React reuses the same `MessageInput` DOM instance (draft, cursor, IME composition, and focus must not reset).
- Keep `[data-composer-variant="home"]` unchanged (`relative w-full`) and keep `isHomeEmpty` outer container unchanged (`px-6 pb-12`).
- No emoji in code comments, UI copy, or commit messages.
- Commit messages follow conventional commits without `Co-Authored-By` trailers.

---

### Task 1: Remove redundant inner `px-4` from `MessageInput` (chat variant) and `SessionErrorBanner`

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx:480-483`
- Modify: `desktop/src/components/SessionErrorBanner.tsx:36-43`
- Test: `desktop/src/components/MessageInput.test.tsx`
- Test: `desktop/src/components/SessionErrorBanner.test.tsx`

**Interfaces:**
- Consumes: `MessageInput` (`variant: "chat" | "home"`) and `SessionErrorBanner`.
- Produces:
  - `[data-composer-variant="chat"]` with `className="relative bg-surface pb-3 pt-2"` (no horizontal `px-*`, delegated to the outer composer gutter).
  - `[data-testid="session-error-banner"]` with `className="shrink-0 pt-2.5"` (no horizontal `px-*`, flush with `composer-card`).

- [ ] **Step 1: Update / add failing tests in `MessageInput.test.tsx` and `SessionErrorBanner.test.tsx`**

In `desktop/src/components/MessageInput.test.tsx`, inside `"keeps the docked chat variant as the default composer shape"` (around line 211), assert that the chat variant root does not add horizontal `px-*` padding:

```tsx
  it("keeps the docked chat variant as the default composer shape", () => {
    const { container } = renderInput();
    const root = container.querySelector<HTMLElement>("[data-composer-variant='chat']");
    expect(root).not.toBeNull();
    // 水平安全边距由 App 外层 composer 容器统一承担，避免在 max-w-3xl 内部二次缩进。
    expect(root!.className).not.toMatch(/(^|\s)px-/);
    const card = screen.getByTestId("composer-card");
    expect(card.className).toContain("rounded-2xl");
    expect(card.className).toContain("shadow-xs");
  });
```

In `desktop/src/components/SessionErrorBanner.test.tsx`, replace the `px-4` test with an assertion that `SessionErrorBanner` has no horizontal `px-*` padding so it sits flush with `composer-card`:

```tsx
  it("omits horizontal padding so the banner stays flush with the centered composer card", () => {
    render(<SessionErrorBanner message="alignment check" />);
    const banner = screen.getByTestId("session-error-banner");
    expect(banner.className).toContain("shrink-0");
    expect(banner.className).toContain("pt-2.5");
    expect(banner.className).not.toMatch(/(^|\s)px-/);
  });
```

- [ ] **Step 2: Run the two test files to verify they fail**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx -t "keeps the docked chat variant" && npx vitest run src/components/SessionErrorBanner.test.tsx`
Expected: FAIL (both currently contain `px-4`).

- [ ] **Step 3: Remove horizontal `px-4` from `MessageInput.tsx` and `SessionErrorBanner.tsx`**

In `desktop/src/components/MessageInput.tsx` line 482, change:

```tsx
      className={isHome ? "relative w-full" : "relative bg-surface px-4 pb-3 pt-2"}
```

to:

```tsx
      className={isHome ? "relative w-full" : "relative bg-surface pb-3 pt-2"}
```

In `desktop/src/components/SessionErrorBanner.tsx` line 42, change:

```tsx
      className="shrink-0 px-4 pt-2.5"
```

to:

```tsx
      className="shrink-0 pt-2.5"
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx src/components/SessionErrorBanner.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx desktop/src/components/SessionErrorBanner.tsx desktop/src/components/SessionErrorBanner.test.tsx
git commit -m "fix(desktop): remove redundant inner horizontal padding from chat composer and error banner"
```

---

### Task 2: Mirror `ChatView`'s outer `px-4` + inner `max-w-3xl` box model in `App.tsx`

**Files:**
- Modify: `desktop/src/App.tsx:5552-5565,6145-6150`
- Test: `desktop/src/App.test.tsx:11993-12017`

**Interfaces:**
- Consumes: `MessageInput` (no inner `px-*`) and `SessionErrorBanner` (no inner `px-*`) from Task 1.
- Produces:
  - Outer `<div key="composer" className={isHomeEmpty ? "w-full max-w-3xl" : "w-full px-4"}>`
  - Inner `<div data-composer-inner="" className={isHomeEmpty ? "w-full" : "mx-auto w-full max-w-3xl"}>{composerSection}</div>`
  - Composer feedback `<p role="status">` without redundant `px-4`.

- [ ] **Step 1: Update the failing test in `desktop/src/App.test.tsx`**

In `desktop/src/App.test.tsx`, update the centering assertions in `"returns to the transcript layout once the session has messages"` (lines 12007-12017) to verify the two-layer mirror structure:

```tsx
    // 对话态输入区采用与 ChatView 完全镜像的两层盒模型：
    // 外层全宽承接 px-4（不限 max-w-3xl），内层 mx-auto w-full max-w-3xl 居中，
    // 保证输入卡与上方 [data-transcript-content] 同为 768px 且左右边缘齐平。
    const chatComposer = document.querySelector<HTMLElement>('[data-composer-variant="chat"]');
    expect(chatComposer).not.toBeNull();
    expect(document.querySelector('[data-composer-variant="home"]')).toBeNull();
    const innerWrap = chatComposer!.parentElement;
    expect(innerWrap).not.toBeNull();
    expect(innerWrap!.hasAttribute("data-composer-inner")).toBe(true);
    expect(innerWrap!.className).toContain("mx-auto");
    expect(innerWrap!.className).toContain("w-full");
    expect(innerWrap!.className).toContain("max-w-3xl");
    expect(innerWrap!.className).not.toMatch(/(^|\s)px-/);

    const outerWrap = innerWrap!.parentElement;
    expect(outerWrap).not.toBeNull();
    expect(outerWrap!.className).toContain("w-full");
    expect(outerWrap!.className).toContain("px-4");
    expect(outerWrap!.className).not.toContain("max-w-3xl");
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "returns to the transcript layout once the session has messages"`
Expected: FAIL (`data-composer-inner` does not exist yet and outer wrap has `max-w-3xl`).

- [ ] **Step 3: Update `desktop/src/App.tsx`**

In `desktop/src/App.tsx` around line 5555, remove `px-4` from `composerFeedback`:

```tsx
      {composerFeedback !== null && (
        <p
          role="status"
          className={`flex items-center gap-2 pt-2 text-xs ${
            composerFeedback.tone === "error"
              ? "text-red-500"
              : composerFeedback.tone === "warn"
                ? "text-amber-600"
                : "text-fg-muted"
          }`}
        >
          <span>{composerFeedback.text}</span>
        </p>
      )}
```

In `desktop/src/App.tsx` around lines 6145-6150, change:

```tsx
                <div
                  key="composer"
                  className={isHomeEmpty ? "w-full max-w-3xl" : "mx-auto w-full max-w-3xl"}
                >
                  {composerSection}
                </div>
```

to:

```tsx
                <div
                  key="composer"
                  className={isHomeEmpty ? "w-full max-w-3xl" : "w-full px-4"}
                >
                  <div
                    data-composer-inner=""
                    className={isHomeEmpty ? "w-full" : "mx-auto w-full max-w-3xl"}
                  >
                    {composerSection}
                  </div>
                </div>
```

- [ ] **Step 4: Run `App.test.tsx` to verify it passes**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "returns to the transcript layout once the session has messages"`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "fix(desktop): mirror ChatView outer-gutter and max-w-3xl wrapper on chat composer"
```

---

### Task 3: Full verification, visual alignment check, and CI gate

**Files:**
- Verify only (no code edits expected unless a test or visual check catches an issue).

**Interfaces:**
- Consumes: `desktop/package.json` scripts (`test`, `build`, `shot`) and `yi-agent-rs/justfile` (`just ci`).
- Produces: verified desktop test suite, production build, and CI pass.

- [ ] **Step 1: Run full desktop tests and build**

Run: `cd desktop && npm test && npm run build`
Expected: all Vitest tests pass and `npm run build` exits 0.

- [ ] **Step 2: Run browser transcript checks**

Run:
```bash
cd desktop
node scripts/browser/session-view-check.mjs
node scripts/browser/transcript-window-check.mjs
```
Expected: exit 0.

- [ ] **Step 3: Run repository CI gate (`just ci`)**

Run: `cd yi-agent-rs && just ci`
Expected: exit 0.
