# Sidebar Collapse Button Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a clickable sidebar collapse button in the top-right corner of the left `ThreadSidebar` on macOS desktop, Windows desktop, and browser Web desktop, wired to the existing `sidebarCollapsed` toggle.

**Architecture:** `ThreadSidebar` accepts an optional `onCollapseSidebar?: () => void` prop and renders a button (`[data-sidebar-collapse]`) reusing the same icon and styling as `[data-sidebar-expand]`. On macOS Tauri (`isMacOS() && isTauriRuntime()`), the button sits at the right end of the `h-9` `.app-titlebar` drag strip aligned with the traffic lights; on Windows, Linux, and browser Web desktop (`!isMobile && !(isMacOS() && isTauriRuntime())`), it sits at the right end of the `Yi-Agent` brand row so existing CSS rules hiding `.app-titlebar` on Windows/Web never hide the button or reintroduce a blank 36px strip. `MainLayout` passes `sess.toggleSidebarCollapsed` when `!isMobile`.

**Tech Stack:** React 19, TypeScript, Tailwind CSS, Vitest + Testing Library, Tauri desktop + Web UI.

## Global Constraints

- Never modify or commit directly on `main`; work inside a dedicated git worktree (`git worktree add .worktrees/<branch> -b feat/sidebar-collapse-button`).
- Do not break existing CSS rules in `desktop/src/index.css` asserted by `desktop/src/lib/platform.test.ts` and `desktop/src/mobileLayout.test.ts` (`[data-platform="windows"] .app-titlebar`, `[data-host="web"] [data-sidebar-top] .app-titlebar`, `[data-mobile="true"] .app-titlebar`).
- Keep `onCollapseSidebar` optional on `ThreadSidebar` so existing standalone unit tests remain unaffected.
- Use `data-sidebar-collapse=""` on the collapse button to mirror `data-sidebar-expand=""`.
- Before committing, run `cd desktop && npm test` (and `npx tsc --noEmit`) plus visual verification via `ui-screenshot` if applicable; follow repo CI rules (`cd yi-agent-rs && cargo fmt --all && just ci`) before merge.

---

### Task 1: Add i18n keys for sidebar collapse

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts:122-130`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts:103-111`
- Test: `desktop/src/lib/i18n/i18nCoverage.test.ts`

**Interfaces:**
- Consumes: existing i18n dictionary structure in `shell.ts`
- Produces: message keys `"app.aria.sidebarCollapse"` and `"app.sidebar.collapse"` (with `{mod}` placeholder) in both `zh` and `en`

- [ ] **Step 1: Add the new i18n keys to `zh/shell.ts` and `en/shell.ts`**

In `desktop/src/lib/i18n/messages/zh/shell.ts`, directly after `"app.sidebar.expand": "展开侧边栏 ({mod}B)",` add:

```ts
  "app.aria.sidebarCollapse": "收起侧边栏",
  "app.sidebar.collapse": "收起侧边栏 ({mod}B)",
```

In `desktop/src/lib/i18n/messages/en/shell.ts`, directly after `"app.sidebar.expand": "Expand sidebar ({mod}B)",` add:

```ts
  "app.aria.sidebarCollapse": "Collapse sidebar",
  "app.sidebar.collapse": "Collapse sidebar ({mod}B)",
```

- [ ] **Step 2: Run i18n tests and TypeScript check to verify key parity**

Run:
```bash
cd desktop && npx vitest run src/lib/i18n/i18n.test.tsx src/lib/i18n/i18nCoverage.test.ts
```
Expected: PASS (both `zh` and `en` have matching keys and placeholders).

- [ ] **Step 3: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): add i18n keys for sidebar collapse button"
```

---

### Task 2: Render collapse button in `ThreadSidebar` with platform-aware placement

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:50-60, 325-335, 420-435, 2580-2600`
- Test: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: `"app.aria.sidebarCollapse"` and `"app.sidebar.collapse"` from Task 1; `isMacOS`, `isTauriRuntime`, `modKeyLabel` from `../lib/platform`
- Produces: `ThreadSidebar` optional prop `onCollapseSidebar?: () => void`; renders `<button data-sidebar-collapse="">` in `.app-titlebar` on macOS Tauri or in the brand row on Windows/Linux/Web desktop; omitted when `isMobile` or `onCollapseSidebar` is undefined

- [ ] **Step 1: Write failing unit tests in `desktop/src/components/ThreadSidebar.test.tsx`**

Append a new `describe("sidebar collapse button", ...)` block to `desktop/src/components/ThreadSidebar.test.tsx`:

```tsx
describe("sidebar collapse button", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  });

  it("places the collapse button inside .app-titlebar on macOS Tauri desktop and triggers callback", () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15",
    );
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
    const onCollapseSidebar = vi.fn();

    render(<ThreadSidebar {...sidebarProps({ onCollapseSidebar })} />);

    const btn = document.querySelector<HTMLButtonElement>("[data-sidebar-collapse]");
    expect(btn).not.toBeNull();
    expect(btn!.closest(".app-titlebar")).not.toBeNull();
    expect(btn!.getAttribute("aria-label")).toBe("收起侧边栏");
    expect(btn!.getAttribute("title")).toBe("收起侧边栏 (⌘B)");

    fireEvent.click(btn!);
    expect(onCollapseSidebar).toHaveBeenCalledTimes(1);
  });

  it("places the collapse button in the brand row (outside .app-titlebar) on Windows", () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
    );
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
    const onCollapseSidebar = vi.fn();

    render(<ThreadSidebar {...sidebarProps({ onCollapseSidebar })} />);

    const btn = document.querySelector<HTMLButtonElement>("[data-sidebar-collapse]");
    expect(btn).not.toBeNull();
    expect(btn!.closest(".app-titlebar")).toBeNull();
    expect(btn!.getAttribute("title")).toBe("收起侧边栏 (Ctrl+B)");

    fireEvent.click(btn!);
    expect(onCollapseSidebar).toHaveBeenCalledTimes(1);
  });

  it("places the collapse button in the brand row (outside .app-titlebar) in browser Web UI on macOS", () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36",
    );
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
    const onCollapseSidebar = vi.fn();

    render(<ThreadSidebar {...sidebarProps({ onCollapseSidebar })} />);

    const btn = document.querySelector<HTMLButtonElement>("[data-sidebar-collapse]");
    expect(btn).not.toBeNull();
    expect(btn!.closest(".app-titlebar")).toBeNull();

    fireEvent.click(btn!);
    expect(onCollapseSidebar).toHaveBeenCalledTimes(1);
  });

  it("does not render the collapse button on mobile or when onCollapseSidebar is omitted", () => {
    const onCollapseSidebar = vi.fn();
    const { rerender } = render(
      <ThreadSidebar {...sidebarProps({ isMobile: true, onCollapseSidebar })} />,
    );
    expect(document.querySelector("[data-sidebar-collapse]")).toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ isMobile: false })} />);
    expect(document.querySelector("[data-sidebar-collapse]")).toBeNull();
  });
});
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "sidebar collapse button"
```
Expected: FAIL (prop `onCollapseSidebar` does not exist / `[data-sidebar-collapse]` is null).

- [ ] **Step 3: Implement `onCollapseSidebar` and platform-aware button rendering in `ThreadSidebar.tsx`**

1. Import `isMacOS`, `isTauriRuntime`, `modKeyLabel` from `"../lib/platform"` at the top of `desktop/src/components/ThreadSidebar.tsx`.
2. Destructure `onCollapseSidebar` in `ThreadSidebar` props and declare `onCollapseSidebar?: () => void;` in its prop type.
3. Just before the `return (<aside ...>)` around line 2570, build the collapse button element and placement flag:

```tsx
  const hasOverlayTitlebar = isMacOS() && isTauriRuntime();
  const collapseButton =
    !isMobile && onCollapseSidebar ? (
      <button
        type="button"
        data-sidebar-collapse=""
        aria-label={t("app.aria.sidebarCollapse")}
        title={t("app.sidebar.collapse", { mod: modKeyLabel() })}
        onClick={onCollapseSidebar}
        className="flex items-center rounded p-1 text-fg-muted hover:bg-raised/50 hover:text-fg"
      >
        <svg viewBox="0 0 16 16" className="size-4" fill="currentColor" aria-hidden="true">
          <path d="M1.5 3.5h13v9h-13v-9Zm1.2 1.2v6.6h3.1V4.7H2.7Zm4.3 0v6.6h6.3V4.7H7Z" />
        </svg>
      </button>
    ) : null;
```

4. Update the `[data-sidebar-top]` header block (lines ~2581-2597):

```tsx
      <div data-sidebar-top="" className="shrink-0 border-b border-line bg-panel-top">
        {/* 桌面端给 macOS 交通灯留出拖拽净空；手机端/Windows/Web 由 CSS 隐藏。 */}
        <div
          data-tauri-drag-region
          className="app-titlebar flex h-9 shrink-0 items-center justify-end pr-2.5"
        >
          {hasOverlayTitlebar ? collapseButton : null}
        </div>
        {/*
          上内边距不能指望上面那条拖拽条：手机端/Windows/Web 下 `.app-titlebar` 被整条
          `display: none` 隐藏，净空随之消失，`Yi-Agent` 会贴着 `aside` 的安全区
          边缘（非刘海机型 `env(safe-area-inset-top)` 为 0，就是完全贴顶）。
          因此品牌块自带上下对称的留白，两种布局都不贴顶；在无自绘拖拽条的桌面宿主
          （Windows / Linux / 浏览器 Web）上，收起按钮落在本行右端。
        */}
        <div className="flex items-center justify-between gap-2 px-3.5 pt-2.5 pb-2.5">
          <div
            data-testid="sidebar-brand"
            className="text-base font-semibold tracking-tight text-fg select-none"
          >
            Yi-Agent
          </div>
          {!hasOverlayTitlebar ? collapseButton : null}
        </div>
```

- [ ] **Step 4: Run `ThreadSidebar.test.tsx` to verify all tests pass**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): add collapse button to ThreadSidebar header"
```

---

### Task 3: Wire `onCollapseSidebar` in `MainLayout` and add integration tests

**Files:**
- Modify: `desktop/src/components/MainLayout.tsx:775-807`
- Test: `desktop/src/App.test.tsx:12725-12760`

**Interfaces:**
- Consumes: `ThreadSidebar` prop `onCollapseSidebar?: () => void` from Task 2; `sess.toggleSidebarCollapsed` from `useSessionState`
- Produces: full end-to-end click-to-collapse and click-to-expand flow in `App`

- [ ] **Step 1: Write failing integration tests in `desktop/src/App.test.tsx`**

In `desktop/src/App.test.tsx`, directly after the existing test `"hides the desktop sidebar with Cmd+B and restores it from the expand button"` (around line 12755), add:

```tsx
  it("collapses the desktop sidebar from the sidebar collapse button and restores it from the expand button", async () => {
    render(<App />);
    await settle();

    const collapseBtn = document.querySelector<HTMLButtonElement>("[data-sidebar-collapse]");
    expect(collapseBtn).not.toBeNull();
    expect(document.querySelector("[data-sidebar-expand]")).toBeNull();

    fireEvent.click(collapseBtn!);

    await waitFor(() =>
      expect(document.querySelector("[data-sidebar-expand]")).not.toBeNull(),
    );
    expect(document.querySelector("[data-sidebar-top]")).toBeNull();
    expect(localStorage.getItem("app.sidebarCollapsed")).toBe("1");

    fireEvent.click(document.querySelector("[data-sidebar-expand]")!);

    await waitFor(() =>
      expect(document.querySelector("[data-sidebar-collapse]")).not.toBeNull(),
    );
    expect(document.querySelector("[data-sidebar-expand]")).toBeNull();
    expect(localStorage.getItem("app.sidebarCollapsed")).toBe("0");
  });

  it("keeps the sidebar collapse button visible outside .app-titlebar on Windows", async () => {
    const spy = vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
    );
    try {
      render(<App />);
      await settle();

      const collapseBtn = document.querySelector<HTMLButtonElement>("[data-sidebar-collapse]");
      expect(collapseBtn).not.toBeNull();
      expect(collapseBtn!.closest(".app-titlebar")).toBeNull();

      fireEvent.click(collapseBtn!);
      await waitFor(() =>
        expect(document.querySelector("[data-sidebar-expand]")).not.toBeNull(),
      );
    } finally {
      spy.mockRestore();
    }
  });
```

- [ ] **Step 2: Run the new integration tests to verify they fail**

Run:
```bash
cd desktop && npx vitest run src/App.test.tsx -t "collapses the desktop sidebar from the sidebar collapse button|keeps the sidebar collapse button visible outside .app-titlebar on Windows"
```
Expected: FAIL (`collapseBtn` is null because `MainLayout` does not pass `onCollapseSidebar` yet).

- [ ] **Step 3: Wire `onCollapseSidebar` in `desktop/src/components/MainLayout.tsx`**

In `desktop/src/components/MainLayout.tsx`, inside `<ThreadSidebar ... />` (around line 790), pass:

```tsx
                  onCollapseSidebar={isMobile ? undefined : sess.toggleSidebarCollapsed}
```

- [ ] **Step 4: Run targeted tests, full desktop test suite, and typecheck**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run src/App.test.tsx -t "sidebar" && npx vitest run src/lib/platform.test.ts src/mobileLayout.test.ts src/lib/i18n/i18nCoverage.test.ts
```
Expected: PASS.

- [ ] **Step 5: Run full desktop test suite**

Run:
```bash
cd desktop && npm test
```
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/MainLayout.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): wire sidebar collapse button in MainLayout"
```

---

### Task 4: Visual verification and CI check

**Files:**
- Verify only (no code edits expected unless screenshot reveals spacing issue)

- [ ] **Step 1: Inspect rendered layout via `ui-screenshot` (if a sidebar fixture exists)**

Check available fixtures in `desktop/` and run a screenshot capture of a page showing `ThreadSidebar` to verify alignment and padding of `[data-sidebar-collapse]`.

- [ ] **Step 2: Run workspace CI**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: PASS with zero warnings/errors.
