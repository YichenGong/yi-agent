# Subtle Thin Scrollbar Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the session sidebar (`ThreadSidebar`) and main chat transcript (`ChatView`) scrollbars visually thinner and lighter across light and dark themes, with a subtle always-visible pill thumb that brightens slightly on hover/active drag.

**Architecture:** Define three theme-aware CSS custom properties (`--scrollbar-thumb`, `--scrollbar-thumb-hover`, `--scrollbar-thumb-active`) and a scoped `.subtle-scrollbar` utility in `desktop/src/index.css`. Scope the styling to `html:not([data-mobile="true"])` so iOS mobile keeps native overlay scrollbars unchanged, use `::-webkit-scrollbar*` for exact 6px track / 4px visual pill thumb on WebKit/Blink, and guard standard `scrollbar-width`/`scrollbar-color` inside `@supports not selector(::-webkit-scrollbar)` for Firefox. Attach `.subtle-scrollbar` exclusively to the sidebar list scroller and the main transcript scroller.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`desktop/src/index.css`), Vitest + Testing Library (`jsdom`), headless Chrome browser regression checks & `npm run shot`.

## Global Constraints

- Only touch the two target scrollbars: `ThreadSidebar` session list scroller and `ChatView` `[data-transcript-scroller]`. Do NOT add global `*::-webkit-scrollbar` rules or modify other panels/modals.
- Dark theme (`:root`) tokens: `--scrollbar-thumb: rgb(255 255 255 / 0.14)`, `--scrollbar-thumb-hover: rgb(255 255 255 / 0.26)`, `--scrollbar-thumb-active: rgb(255 255 255 / 0.36)`.
- Light theme (`[data-theme="light"]`) tokens: `--scrollbar-thumb: rgb(15 23 42 / 0.12)`, `--scrollbar-thumb-hover: rgb(15 23 42 / 0.24)`, `--scrollbar-thumb-active: rgb(15 23 42 / 0.34)`.
- Track & corner must be `transparent`; `::-webkit-scrollbar-button` must be `display: none`; scrollbar width/height `6px`; thumb uses `border: 1px solid transparent; background-clip: content-box; border-radius: 9999px;`.
- Standard `scrollbar-width: thin` and `scrollbar-color: var(--scrollbar-thumb) transparent` MUST stay inside `@supports not selector(::-webkit-scrollbar)` so Chromium 121+ / WebKit do not disable `::-webkit-scrollbar*`.
- All custom scrollbar rules MUST be scoped with `html:not([data-mobile="true"])` so mobile (`[data-mobile="true"]`) stays byte-for-byte unchanged.
- Do NOT add `flex` / `flex-col` to `ChatView`'s `[data-transcript-scroller]`, and keep `md:[scrollbar-gutter:stable_both-edges]` intact.
- Do NOT run `cargo` / Rust changes unless required; this is a desktop UI + docs change. When finishing, update `docs/project-management/desktop.md` and `docs/project-management/README.md` in the same branch/PR.

---

### Task 1: Add theme scrollbar tokens and `.subtle-scrollbar` CSS rules with contract test

**Files:**
- Modify: `desktop/src/index.css:115-125` (dark theme tokens)
- Modify: `desktop/src/index.css:213-220` (light theme tokens)
- Modify: `desktop/src/index.css:1085-1090` (append `.subtle-scrollbar` rules)
- Test: `desktop/src/components/ThreadSidebar.test.tsx:3160-3180` (add CSS contract test next to existing `index.css` contract test)

**Interfaces:**
- Produces:
  - CSS variables `--scrollbar-thumb`, `--scrollbar-thumb-hover`, `--scrollbar-thumb-active` in `:root` and `[data-theme="light"]`
  - CSS class `.subtle-scrollbar` in `desktop/src/index.css`

- [ ] **Step 1: Write the failing CSS contract test in `desktop/src/components/ThreadSidebar.test.tsx`**

Locate the existing `index.css` contract test around line 3164 (`it("index.css 对开启 content-visibility: auto 的会话行提供 data-row-popover-open 豁免", ...)`). Immediately after that `it(...)` block, add:

```tsx
  it("index.css 定义双主题 --scrollbar-thumb* token 与桌面隔离的 .subtle-scrollbar 细滚动条规则", () => {
    const css = readFileSync(
      String((import.meta as unknown as { dirname: string }).dirname) + "/../index.css",
      "utf8",
    );
    // 深色主题（:root）与浅色主题（[data-theme="light"]）三档滑块 token
    expect(css).toMatch(/--scrollbar-thumb:\s*rgb\(255 255 255 \/ 0\.14\)\s*;/);
    expect(css).toMatch(/--scrollbar-thumb-hover:\s*rgb\(255 255 255 \/ 0\.26\)\s*;/);
    expect(css).toMatch(/--scrollbar-thumb-active:\s*rgb\(255 255 255 \/ 0\.36\)\s*;/);
    expect(css).toMatch(/--scrollbar-thumb:\s*rgb\(15 23 42 \/ 0\.12\)\s*;/);
    expect(css).toMatch(/--scrollbar-thumb-hover:\s*rgb\(15 23 42 \/ 0\.24\)\s*;/);
    expect(css).toMatch(/--scrollbar-thumb-active:\s*rgb\(15 23 42 \/ 0\.34\)\s*;/);

    // 桌面隔离（排除 [data-mobile="true"]）与 6px 轨道 + 4px 视觉胶囊滑块
    expect(css).toMatch(
      /html:not\(\[data-mobile="true"\]\)\s+\.subtle-scrollbar::-webkit-scrollbar\s*\{[^}]*width:\s*6px\s*;[^}]*height:\s*6px\s*;/,
    );
    expect(css).toMatch(
      /html:not\(\[data-mobile="true"\]\)\s+\.subtle-scrollbar::-webkit-scrollbar-thumb\s*\{[^}]*background-color:\s*var\(--scrollbar-thumb\)\s*;[^}]*border-radius:\s*9999px\s*;[^}]*border:\s*1px solid transparent\s*;[^}]*background-clip:\s*content-box\s*;/,
    );
    expect(css).toMatch(
      /html:not\(\[data-mobile="true"\]\)\s+\.subtle-scrollbar::-webkit-scrollbar-thumb:hover\s*\{[^}]*background-color:\s*var\(--scrollbar-thumb-hover\)\s*;/,
    );
    expect(css).toMatch(
      /html:not\(\[data-mobile="true"\]\)\s+\.subtle-scrollbar::-webkit-scrollbar-thumb:active\s*\{[^}]*background-color:\s*var\(--scrollbar-thumb-active\)\s*;/,
    );

    // Firefox 回退必须包裹在 @supports not selector(::-webkit-scrollbar) 中
    expect(css).toMatch(
      /@supports not selector\(::-webkit-scrollbar\)\s*\{[\s\S]*html:not\(\[data-mobile="true"\]\)\s+\.subtle-scrollbar\s*\{[^}]*scrollbar-width:\s*thin\s*;[^}]*scrollbar-color:\s*var\(--scrollbar-thumb\)\s+transparent\s*;/,
    );
  });
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "subtle-scrollbar"`
Expected: FAIL because `--scrollbar-thumb` and `.subtle-scrollbar` do not exist in `desktop/src/index.css` yet.

- [ ] **Step 3: Add dark & light theme tokens and `.subtle-scrollbar` rules to `desktop/src/index.css`**

In `desktop/src/index.css`:

1. Inside `:root { ... }`, right after `--scroll-bottom-shadow-hover` (around line 120), add:

```css
  /* 会话选择栏与主会话区极浅细滚动条（深色主题） */
  --scrollbar-thumb: rgb(255 255 255 / 0.14);
  --scrollbar-thumb-hover: rgb(255 255 255 / 0.26);
  --scrollbar-thumb-active: rgb(255 255 255 / 0.36);
```

2. Inside `[data-theme="light"] { ... }`, right after `--scroll-bottom-shadow-hover` (around line 219), add:

```css
  /* 会话选择栏与主会话区极浅细滚动条（浅色主题） */
  --scrollbar-thumb: rgb(15 23 42 / 0.12);
  --scrollbar-thumb-hover: rgb(15 23 42 / 0.24);
  --scrollbar-thumb-active: rgb(15 23 42 / 0.34);
```

3. At the bottom of `desktop/src/index.css` (after `.trace-prose .katex-display`), append:

```css
/*
 * 会话选择栏与主会话转录区的极浅细滚动条（仅桌面端与非移动 Web 生效）。
 *
 * - 限定 `html:not([data-mobile="true"])`：iOS 保持原生叠加滚动条逐字节不变。
 * - WebKit / Blink（macOS WKWebView、Windows WebView2、Chrome/Safari）走
 *   `::-webkit-scrollbar*`：总宽 6px，滑块用 1px 透明边框 + `background-clip: content-box`
 *   呈现 4px 视觉胶囊条与两侧 1px 呼吸边距，同时保留 6px 指针命中热区。
 * - 标准 `scrollbar-width` / `scrollbar-color` 必须放进
 *   `@supports not selector(::-webkit-scrollbar)`，否则 Chromium 121+ 与新版
 *   WebKit 会在检测到标准属性时屏蔽 `::-webkit-scrollbar*`，导致粗细与圆角失效。
 */
html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar {
  width: 6px;
  height: 6px;
}

html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-track,
html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-corner {
  background: transparent;
}

html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-button {
  display: none;
  width: 0;
  height: 0;
}

html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-thumb {
  background-color: var(--scrollbar-thumb);
  border-radius: 9999px;
  border: 1px solid transparent;
  background-clip: content-box;
}

html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-thumb:hover {
  background-color: var(--scrollbar-thumb-hover);
}

html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-thumb:active {
  background-color: var(--scrollbar-thumb-active);
}

@supports not selector(::-webkit-scrollbar) {
  html:not([data-mobile="true"]) .subtle-scrollbar {
    scrollbar-width: thin;
    scrollbar-color: var(--scrollbar-thumb) transparent;
  }
}
```

- [ ] **Step 4: Run CSS contract test and themeContrast test**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "subtle-scrollbar" && npx vitest run src/themeContrast.test.ts`
Expected: PASS (both suites green).

- [ ] **Step 5: Commit Task 1**

```bash
git add desktop/src/index.css desktop/src/components/ThreadSidebar.test.tsx
git commit -m "style(desktop): add subtle-scrollbar CSS tokens and rules"
```

---

### Task 2: Wire `.subtle-scrollbar` to `ThreadSidebar` and `ChatView` with component tests

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:2715-2720`
- Modify: `desktop/src/components/ChatView.tsx:2338-2349`
- Test: `desktop/src/components/ThreadSidebar.test.tsx` (add scroller class & attribute test)
- Test: `desktop/src/components/ChatView.test.tsx` (add scroller class & layout-guard test)

**Interfaces:**
- Consumes: `.subtle-scrollbar` CSS class from `desktop/src/index.css` (Task 1)
- Produces:
  - `[data-sidebar-scroller]` on `ThreadSidebar`'s scrollable list `div` with class `subtle-scrollbar`
  - `[data-transcript-scroller]` on `ChatView`'s scrollable transcript `div` with class `subtle-scrollbar`

- [ ] **Step 1: Write the failing component tests in `ThreadSidebar.test.tsx` and `ChatView.test.tsx`**

1. In `desktop/src/components/ThreadSidebar.test.tsx`, right next to the CSS contract test added in Task 1, add:

```tsx
  it("侧栏会话列表滚动容器带有 data-sidebar-scroller 与 subtle-scrollbar 类名", () => {
    const { container } = render(<ThreadSidebar {...sidebarProps()} />);
    const scroller = container.querySelector("[data-sidebar-scroller]");
    expect(scroller).not.toBeNull();
    expect(scroller?.className).toContain("subtle-scrollbar");
    expect(scroller?.className).toContain("overflow-y-auto");
  });
```

2. At the bottom of `desktop/src/components/ChatView.test.tsx` (inside the final `describe` block or as a standalone `describe`), add:

```tsx
describe("ChatView subtle scrollbar", () => {
  it("主会话转录滚动容器带有 subtle-scrollbar 且保留非 flex 块级与稳定滚动槽契约", () => {
    const { container } = render(
      <ChatView
        items={[]}
        streamingText=""
        streamingReasoning=""
        running={false}
        threadId="t-scrollbar"
      />,
    );
    const scroller = getScroller(container);
    expect(scroller).not.toBeNull();
    expect(scroller.className).toContain("subtle-scrollbar");
    expect(scroller.className).toContain("overflow-y-auto");
    expect(scroller.className).toContain("md:[scrollbar-gutter:stable_both-edges]");
    expect(scroller.classList.contains("flex")).toBe(false);
    expect(scroller.classList.contains("flex-col")).toBe(false);
  });
});
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "data-sidebar-scroller" && npx vitest run src/components/ChatView.test.tsx -t "subtle scrollbar"`
Expected: FAIL (`scroller` is `null` in `ThreadSidebar.test.tsx`; `scroller.className` does not contain `subtle-scrollbar` in `ChatView.test.tsx`).

- [ ] **Step 3: Apply `.subtle-scrollbar` to `ThreadSidebar.tsx` and `ChatView.tsx`**

1. In `desktop/src/components/ThreadSidebar.tsx` around line 2716, change:

```tsx
      <div ref={scrollRef} className="flex-1 overflow-y-auto">
```

to:

```tsx
      <div ref={scrollRef} data-sidebar-scroller="" className="subtle-scrollbar flex-1 overflow-y-auto">
```

2. In `desktop/src/components/ChatView.tsx` around line 2347, change:

```tsx
        className="min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-4 py-3 md:[scrollbar-gutter:stable_both-edges]"
```

to:

```tsx
        className="subtle-scrollbar min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-4 py-3 md:[scrollbar-gutter:stable_both-edges]"
```

- [ ] **Step 4: Run full unit tests for both components and typecheck**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx src/components/ChatView.test.tsx src/themeContrast.test.ts && npx tsc --noEmit`
Expected: PASS (all tests green, `tsc --noEmit` exit 0).

- [ ] **Step 5: Commit Task 2**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ChatView.tsx desktop/src/components/ThreadSidebar.test.tsx desktop/src/components/ChatView.test.tsx
git commit -m "feat(desktop): apply subtle thin scrollbar to sidebar and main chat scrollers"
```

---

### Task 3: Browser layout regression gates, light/dark visual screenshots, and project management docs

**Files:**
- Modify: `docs/project-management/desktop.md` (add completed requirement entry with verifiable criteria)
- Modify: `docs/project-management/README.md` (increment completed count for `desktop`)

**Interfaces:**
- Consumes: built desktop assets from Tasks 1–2

- [ ] **Step 1: Run desktop production build and browser geometry regression gates**

Run:
```bash
cd desktop && npm run build && npm run test:browser:session-view && npm run test:browser:transcript-window && npm run test:browser:composer-alignment
```
Expected: All commands exit 0 with zero layout/alignment regressions.

- [ ] **Step 2: Capture light & dark screenshots via `npm run shot` and inspect visually**

Run:
```bash
cd desktop && npm run shot -- --page session-view --theme light --viewport 1280x800 --out ../.artifacts/shots/subtle-scrollbar-session-light.png && npm run shot -- --page session-view --theme dark --viewport 1280x800 --out ../.artifacts/shots/subtle-scrollbar-session-dark.png && npm run shot -- --page transcript-window --theme light --viewport 1280x800 --out ../.artifacts/shots/subtle-scrollbar-transcript-light.png && npm run shot -- --page transcript-window --theme dark --viewport 1280x800 --out ../.artifacts/shots/subtle-scrollbar-transcript-dark.png
```
Inspect all four PNGs with `view_image` to verify:
- Scrollbar thumb is thin, subtle/light in both themes, with transparent track.
- Main transcript column remains horizontally centered with no clipping or shift.
- Note in the final report that headless Chrome screenshots do not replace native macOS WKWebView visual verification.

- [ ] **Step 3: Update `docs/project-management/desktop.md` and `docs/project-management/README.md`**

1. At the top of `docs/project-management/desktop.md` (right below the `# desktop（Tauri GUI）` header / note), add a section recording the completed requirement with `[x]`, exact file:line references, and verification commands run.
2. Update the `desktop` row count in `docs/project-management/README.md` to match the exact `[x]` count in `desktop.md`.

- [ ] **Step 4: Commit docs update and run final verification**

```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs(pm): record subtle thin scrollbar completion"
```
Run `git status --short` to ensure clean working tree (`.artifacts/` is gitignored).
