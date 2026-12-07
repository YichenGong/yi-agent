# Home Page Redesign Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Redesign the desktop home page and shell layout to match the reference visual system (full-bleed two-column layout, cool-gray dual-theme palette, centered empty-session hero + composer card, top-right detail panel toggle) without adding or removing any existing features.

**Architecture:** Refine the semantic color tokens in `desktop/src/index.css` (adding `--panel-top` for the sidebar top header), remove the full-width `TitleBar` strip in favor of a full-bleed sidebar top header + transparent main drag bar with top-right detail panel toggle, add a stateless `HomeHero` component, and add a `variant?: "chat" | "home"` prop to `MessageInput` so the empty-session home state reuses the exact same composer logic.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest + Testing Library (`jsdom`), Headless Chrome (`npm run shot`) for visual verification.

## Global Constraints

- **No feature additions or removals:** Keep search, pinned threads, workspace groups, linked folders, kanban, lead avatar, batch selection, environment switcher, slash commands, attachments/drag-drop, model/effort picker, permission mode chip, approval dialog/banner, side sessions, status bar, detail panel, theme switching, font scaling, and mobile drawer intact.
- **Dual-theme semantic tokens only:** No literal `*-neutral-*` Tailwind classes in components (`themeTokens.test.ts`). Both dark (default) and light themes must pass `themeContrast.test.ts` (text >= 4.5:1 on all backgrounds, focus rings >= 3:1, `--line-strong` on `--surface` < 3:1, highlight-light comment/keyword >= 4.5:1).
- **Mobile compatibility:** Preserve `[data-mobile="true"] .app-titlebar { display: none }`, `.app-main { padding-top: 48px }`, and all `mobileLayout.test.ts` invariants.
- **No emoji** in any UI copy, comments, or commit messages.
- **Worktree only:** All work happens in `.worktrees/home-page-redesign` on branch `feat/home-page-redesign`.

---

### Task 1: Dual-theme cool-gray semantic tokens & contrast gate

**Files:**
- Modify: `desktop/src/index.css:12-110`
- Modify: `desktop/src/lib/themeTokens.test.ts:49-68`
- Modify: `desktop/src/themeContrast.test.ts:66-70`

**Interfaces:**
- Produces: CSS custom property `--panel-top` in `:root` and `[data-theme="light"]`, exposed via `@theme inline { --color-panel-top: var(--panel-top); }` so components can use `bg-panel-top`.

- [ ] **Step 1: Add `--panel-top` assertions to token & contrast tests**

In `desktop/src/lib/themeTokens.test.ts`, add `"panel-top"` to the required token array:

```ts
    for (const token of ["surface", "panel", "panel-top", "raised", "line", "line-strong", "fg", "fg-muted", "fg-subtle", "fg-faint"]) {
      expect(css).toContain(`--color-${token}:`);
    }
```

In `desktop/src/themeContrast.test.ts`, add `"--panel-top"` to `BACKGROUNDS`:

```ts
const BACKGROUNDS = ["--surface", "--panel", "--panel-top", "--raised"];
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd .worktrees/home-page-redesign/desktop && npx vitest run src/lib/themeTokens.test.ts src/themeContrast.test.ts`
Expected: FAIL — missing `--color-panel-top` and `--panel-top`.

- [ ] **Step 3: Update `desktop/src/index.css` semantic tokens**

Update `:root` (dark theme):
```css
  --surface: #0e1013;
  --panel: #16191e;
  --panel-top: #1c2026;
  --raised: #242933;
  --line: #262b34;
  --line-strong: #39414f;
  --fg: #f3f5f8;
  --fg-muted: #b2b9c5;
  --fg-subtle: #9ca5b3;
  --fg-faint: #8f99a8;
```

Update `[data-theme="light"]`:
```css
  --surface: #fefefe;
  --panel: #eef0f3;
  --panel-top: #dfe1e8;
  --raised: #e4e6eb;
  --line: #e2e4e9;
  --line-strong: #cdd1da;
  --fg: #121417;
  --fg-muted: #525760;
  --fg-subtle: #5a606a;
  --fg-faint: #616771;
```

Update `@theme inline`:
```css
  --color-panel-top: var(--panel-top);
```

(If `themeContrast.test.ts` reports any foreground/highlight pair below 4.5:1 against `--panel-top` `#dfe1e8` or `--raised` `#e4e6eb`, darken `--fg-faint` / `--fg-subtle` slightly in the same hue until all pairs clear 4.5:1 while remaining strictly monotonic.)

- [ ] **Step 4: Run token & contrast tests to verify pass**

Run: `cd .worktrees/home-page-redesign/desktop && npx vitest run src/lib/themeTokens.test.ts src/themeContrast.test.ts`
Expected: PASS (0 failures).

- [ ] **Step 5: Commit**

```bash
cd .worktrees/home-page-redesign && git add desktop/src/index.css desktop/src/lib/themeTokens.test.ts desktop/src/themeContrast.test.ts && git commit -m "feat(desktop): update dual-theme cool-gray semantic tokens"
```

---

### Task 2: Add `home.headline` i18n key and `HomeHero` component

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Create: `desktop/src/components/HomeHero.tsx`
- Create: `desktop/src/components/HomeHero.test.tsx`

**Interfaces:**
- Produces:
  - i18n key `"home.headline"` in `zhShell` (`"开始构建你的想法"`) and `enShell` (`"Build your future."`).
  - `export function HomeHero(): JSX.Element` rendering `<div data-testid="home-hero">` with an `<h1>` showing `t("home.headline")`.

- [ ] **Step 1: Write failing `HomeHero.test.tsx`**

Create `desktop/src/components/HomeHero.test.tsx`:

```tsx
/** @vitest-environment jsdom */
import { describe, it, expect, afterEach } from "vitest";
import { render, screen, cleanup } from "@testing-library/react";
import { I18nProvider } from "../lib/i18n";
import { HomeHero } from "./HomeHero";

afterEach(cleanup);

describe("HomeHero", () => {
  it("renders the localized English headline", () => {
    render(
      <I18nProvider language="en">
        <HomeHero />
      </I18nProvider>,
    );
    const hero = screen.getByTestId("home-hero");
    expect(hero.querySelector("h1")?.textContent).toBe("Build your future.");
  });

  it("renders the localized Chinese headline", () => {
    render(
      <I18nProvider language="zh-CN">
        <HomeHero />
      </I18nProvider>,
    );
    const hero = screen.getByTestId("home-hero");
    expect(hero.querySelector("h1")?.textContent).toBe("开始构建你的想法");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd .worktrees/home-page-redesign/desktop && npx vitest run src/components/HomeHero.test.tsx`
Expected: FAIL — `HomeHero` module does not exist.

- [ ] **Step 3: Add i18n keys and create `HomeHero.tsx`**

Add `"home.headline": "开始构建你的想法",` to `desktop/src/lib/i18n/messages/zh/shell.ts`.
Add `"home.headline": "Build your future.",` to `desktop/src/lib/i18n/messages/en/shell.ts`.

Create `desktop/src/components/HomeHero.tsx`:

```tsx
import { useI18n } from "../lib/i18n";

/**
 * 空会话首页居中标语。
 *
 * 无业务状态：仅在主视图处于空会话态时由 `App` 挂载，发出首条消息或切到
 * 有历史会话后自然卸载。
 */
export function HomeHero() {
  const { t } = useI18n();
  return (
    <div data-testid="home-hero" className="mb-7 text-center select-none">
      <h1 className="text-[28px] leading-tight font-medium tracking-tight text-fg max-md:text-2xl">
        {t("home.headline")}
      </h1>
    </div>
  );
}
```

- [ ] **Step 4: Run `HomeHero` and `i18nCoverage` tests**

Run: `cd .worktrees/home-page-redesign/desktop && npx vitest run src/components/HomeHero.test.tsx src/lib/i18n/i18nCoverage.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/home-page-redesign && git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts desktop/src/components/HomeHero.tsx desktop/src/components/HomeHero.test.tsx && git commit -m "feat(desktop): add HomeHero component and home.headline i18n copy"
```

---

### Task 3: Add `variant` prop and rounded card styling to `MessageInput`

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx`
- Modify: `desktop/src/components/MessageInput.test.tsx`

**Interfaces:**
- Produces: `MessageInput` accepts optional `variant?: "chat" | "home"` (default `"chat"`).
  - Outer wrapper carries `data-composer-variant={variant}`.
  - Card (`data-testid="composer-card"`) uses `rounded-2xl border border-line-strong bg-surface transition-colors focus-within:border-fg-subtle` plus `shadow-sm` in `"home"` and `shadow-xs` in `"chat"`.
  - Outer wrapper uses `relative w-full` in `"home"` (no `border-t`, no `bg-panel`), and `relative bg-surface px-4 pb-3 pt-2` in `"chat"`.

- [ ] **Step 1: Update & add tests in `MessageInput.test.tsx`**

Update the two existing assertions expecting `rounded-lg` on `composer-card` (lines ~205 and ~905) to expect `rounded-2xl`.
Add a test verifying `variant="home"` vs default `"chat"`:

```tsx
  it("renders a floating surface card in home variant without bottom bar chrome", () => {
    const { container } = render(
      <MessageInput
        variant="home"
        turnActive={false}
        onSend={async () => true}
        onInterrupt={() => {}}
        mode="normal"
        onModeChange={() => {}}
        onSlashCommand={() => true}
        value=""
        onDraftChange={() => {}}
        attachments={[]}
        onPickAttachments={() => {}}
        onRemoveAttachment={() => {}}
        call={noImageRead}
      />,
    );
    const root = container.querySelector<HTMLElement>("[data-composer-variant='home']");
    expect(root).not.toBeNull();
    expect(root!.className).not.toContain("border-t");
    expect(root!.className).not.toContain("bg-panel");
    const card = screen.getByTestId("composer-card");
    expect(card.className).toContain("rounded-2xl");
    expect(card.className).toContain("shadow-sm");
  });
```

- [ ] **Step 2: Run `MessageInput.test.tsx` to verify failure**

Run: `cd .worktrees/home-page-redesign/desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: FAIL — `rounded-2xl` and `data-composer-variant` not yet implemented.

- [ ] **Step 3: Implement `variant` styling in `MessageInput.tsx`**

Add `variant = "chat"` (`variant?: "chat" | "home"`) to `MessageInput` props.
Update the outer wrapper, card, textarea padding, and toolbar padding:

```tsx
  const isHome = variant === "home";

  return (
    <div
      data-composer-variant={variant}
      className={isHome ? "relative w-full" : "relative bg-surface px-4 pt-2 pb-3"}
    >
      ...
      <div
        ref={cardRef}
        data-drop-active={dropActive ? "" : undefined}
        className={
          `rounded-2xl border border-line-strong bg-surface transition-colors focus-within:border-fg-subtle ${
            isHome ? "shadow-sm" : "shadow-xs"
          }` + (dropActive ? " ring-2 ring-blue-500" : "")
        }
        data-testid="composer-card"
      >
        ...
        <textarea
          ...
          className={
            `min-w-0 w-full resize-none bg-transparent text-sm text-fg placeholder:text-fg-faint focus:outline-none disabled:opacity-50 ${
              isHome ? "px-4 pt-3.5 pb-1" : "px-3.5 pt-2.5 pb-1"
            }`
          }
        />
        <div
          data-composer-toolbar
          className={`flex items-center justify-between gap-2 max-md:flex-wrap max-md:justify-start ${
            isHome ? "px-3.5 pb-3" : "px-3 pb-2.5"
          }`}
        >
```

Keep all button roles, labels, disabled logic, IME guards, slash popup, and attachment chips unchanged.

- [ ] **Step 4: Run `MessageInput.test.tsx`**

Run: `cd .worktrees/home-page-redesign/desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/home-page-redesign && git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx && git commit -m "feat(desktop): add home variant and rounded card styling to MessageInput"
```

---

### Task 4: Full-bleed sidebar top header (brand + New Session card) in `ThreadSidebar`

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Modify: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: `bg-panel-top` token from Task 1.
- Produces: `ThreadSidebar` renders a top `bg-panel-top border-b border-line` header section containing:
  - `<div data-tauri-drag-region className="app-titlebar h-9 shrink-0" />` (hidden on mobile via `.app-titlebar`)
  - Brand wordmark `Yi-Agent` (`data-testid="sidebar-brand"`)
  - Optional `environmentSwitcher`
  - Centered rounded card "New session" button preserving ripple, `aria-haspopup="menu"`, `aria-expanded`, and workspace dropdown.

- [ ] **Step 1: Add failing test to `ThreadSidebar.test.tsx`**

Add a test checking the top header section, drag region, `Yi-Agent` brand, and centered rounded New Session button:

```tsx
  it("renders the full-bleed top header with drag strip, Yi-Agent brand, and rounded new-session button", () => {
    const { container } = renderSidebar();
    const topSection = container.querySelector<HTMLElement>("[data-sidebar-top]");
    expect(topSection).not.toBeNull();
    expect(topSection!.className).toContain("bg-panel-top");
    const dragStrip = topSection!.querySelector<HTMLElement>("[data-tauri-drag-region]");
    expect(dragStrip).not.toBeNull();
    expect(dragStrip!.className).toContain("app-titlebar");
    expect(screen.getByTestId("sidebar-brand").textContent?.trim()).toBe("Yi-Agent");
    const newBtn = screen.getByRole("button", { name: /new session|新建会话/i });
    expect(newBtn.className).toContain("rounded-xl");
    expect(newBtn.className).toContain("text-center");
  });
```

- [ ] **Step 2: Run `ThreadSidebar.test.tsx` to verify failure**

Run: `cd .worktrees/home-page-redesign/desktop && npx vitest run src/components/ThreadSidebar.test.tsx`
Expected: FAIL — `[data-sidebar-top]` not found.

- [ ] **Step 3: Implement full-bleed sidebar top header in `ThreadSidebar.tsx`**

Wrap the top of `<aside>` in `ThreadSidebar.tsx` with:

```tsx
      <div data-sidebar-top="" className="shrink-0 border-b border-line bg-panel-top">
        {/* 桌面端给 macOS 交通灯留出拖拽净空；手机端由 `.app-titlebar { display: none }` 隐藏。 */}
        <div data-tauri-drag-region className="app-titlebar h-9 shrink-0" />
        <div className="px-3.5 pb-2.5">
          <div
            data-testid="sidebar-brand"
            className="text-base font-semibold tracking-tight text-fg select-none"
          >
            Yi-Agent
          </div>
        </div>
        {environmentSwitcher !== null && (
          <div className="border-t border-line/70 px-2.5 py-2">{environmentSwitcher}</div>
        )}
        <div className="relative px-2.5 pb-3">
          <button
            type="button"
            aria-haspopup="menu"
            aria-expanded={newMenuOpen}
            onPointerDown={onNewThreadPointerDown}
            onKeyDown={onNewThreadKeyDown}
            onClick={onNewThreadClick}
            className="relative w-full overflow-hidden rounded-xl border border-line bg-surface/90 px-3 py-2 text-center text-sm font-medium text-fg shadow-2xs transition-colors hover:bg-surface"
          >
            {ripples.map((r) => (
              <span
                key={r.id}
                data-ripple
                aria-hidden="true"
                onAnimationEnd={() => removeRipple(r.id)}
                className="thread-ripple"
                style={{ left: r.x, top: r.y, width: r.size, height: r.size }}
              />
            ))}
            <span className="relative">{t("sidebar.newThreadButton")}</span>
          </button>
          <Popover open={newMenuOpen} onClose={closeMenus}>
            ...
          </Popover>
        </div>
      </div>
```

Keep search bar, pinned list, workspace groups, linked children, selection bar, and footer settings + running marquee intact.

- [ ] **Step 4: Run `ThreadSidebar.test.tsx`**

Run: `cd .worktrees/home-page-redesign/desktop && npx vitest run src/components/ThreadSidebar.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/home-page-redesign && git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx && git commit -m "feat(desktop): add full-bleed top brand header to ThreadSidebar"
```

---

### Task 5: Wire full-bleed shell, top-right detail toggle, and empty-session home layout in `App.tsx`

**Files:**
- Modify: `desktop/src/App.tsx`
- Delete: `desktop/src/components/TitleBar.tsx`
- Delete: `desktop/src/components/TitleBar.test.tsx`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `HomeHero` (Task 2), `MessageInput` `variant` prop (Task 3), `ThreadSidebar` top header (Task 4).
- Produces:
  - No top full-width `<TitleBar />` strip; `.app-shell` directly contains the flex row (`sidebar` + `.app-main` + detail panel).
  - `.app-main` top has a transparent drag bar (`data-tauri-drag-region`, class `app-titlebar h-9 shrink-0`) with the detail panel toggle button (`aria-label={tr("app.aria.detailPanelToggle")}`) anchored on the top-right (desktop only, when `sess.currentId` is non-null).
  - `StatusBar` no longer receives the duplicate detail panel toggle in `actions`.
  - When `isHomeEmpty` is true (`kanbanProject === null && conversation.kind === "main" && (current?.session.items.length ?? 0) === 0 && !(isRemoteClient() && (mainSyncing || mainSyncError !== null)) && approval === null`), main column renders a centered layout containing `<HomeHero />` + `<MessageInput variant="home" />` (plus `composerFeedback`, `SessionErrorBanner`, `DelegationWarningNotice` above/below the card).
  - When `isHomeEmpty` is false, main column renders `ChatView` + bottom `<MessageInput variant="chat" />` as before.

- [ ] **Step 1: Add failing integration tests to `App.test.tsx`**

Add tests in `desktop/src/App.test.tsx`:
1. Empty main session renders `home-hero` and `[data-composer-variant="home"]`.
2. Session with existing messages hides `home-hero` and renders `[data-composer-variant="chat"]`.
3. Detail panel toggle button (`aria-label="会话详情面板"` / `"Session details panel"`) is rendered inside the top main drag bar (`[data-main-topbar]`) rather than `StatusBar`, and clicking it toggles the detail panel.

- [ ] **Step 2: Run the new `App.test.tsx` cases to verify failure**

Run: `cd .worktrees/home-page-redesign/desktop && npx vitest run src/App.test.tsx -t "home-page redesign"`
Expected: FAIL.

- [ ] **Step 3: Update `App.tsx` and remove obsolete `TitleBar.tsx` / `TitleBar.test.tsx`**

1. Remove `import { TitleBar } from "./components/TitleBar";` and `<TitleBar />`.
2. Import `HomeHero` from `./components/HomeHero`.
3. Extract `mainSyncing`, `mainSyncError`, and `isHomeEmpty` before the JSX return:
   ```ts
   const mainSyncing = sess.currentId
     ? store.peek(sess.currentId)?.syncState === "syncing"
     : false;
   const mainSyncError = sess.currentId
     ? store.peek(sess.currentId)?.syncState === "failed"
       ? (store.peek(sess.currentId)?.syncError ?? tr("app.loadFailed"))
       : null
     : null;
   const isHomeEmpty =
     kanbanProject === null &&
     conversation.kind === "main" &&
     (current?.session.items.length ?? 0) === 0 &&
     !(isRemoteClient() && (mainSyncing || mainSyncError !== null)) &&
     approval === null;
   ```
4. At the top of `.app-main` (before the kanban/chat ternary), add the transparent desktop drag bar with the top-right detail panel toggle button:
   ```tsx
   <div
     data-main-topbar=""
     data-tauri-drag-region
     className="app-titlebar relative flex h-9 shrink-0 items-center justify-end px-3"
   >
     {sess.currentId && !isMobile && detailPanelToggleButton}
   </div>
   ```
   Move the existing detail panel toggle button JSX out of `StatusBar`'s `actions` prop into `detailPanelToggleButton` (preserving `aria-label`, `aria-expanded`, `title`, `onClick`, subagent/process counters, and icon).
5. Extract the composer block (`composerFeedback`, `SessionErrorBanner`, `<MessageInput variant={isHomeEmpty ? "home" : "chat"} ... />`, `DelegationWarningNotice`) so there is zero duplication of `MessageInput` props, and render:
   - When `isHomeEmpty`:
     ```tsx
     <div className="flex min-h-0 flex-1 flex-col items-center justify-center px-6 pb-12">
       <HomeHero />
       <div className="w-full max-w-3xl">{composerSection}</div>
     </div>
     ```
   - When `!isHomeEmpty`: existing transcript `ErrorBoundary` + `ChatView` + `SearchBar` + `ApprovalDialog` container followed by `{composerSection}`.
6. Delete `desktop/src/components/TitleBar.tsx` and `desktop/src/components/TitleBar.test.tsx`.

- [ ] **Step 4: Run `desktop` full test suite and typecheck**

Run: `cd .worktrees/home-page-redesign/desktop && npm test && npm run build`
Expected: All tests PASS, `tsc && vite build` exits 0.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/home-page-redesign && git add -A desktop/src && git commit -m "feat(desktop): switch to full-bleed shell and centered empty-session home layout"
```

---

### Task 6: Visual verification with headless Chrome (`ui-screenshot`) & final checks

**Files:**
- Verify only (no production code changes unless visual inspection catches spacing/alignment defects).

- [ ] **Step 1: Verify `mobileLayout.test.ts`, `themeContrast.test.ts`, `themeTokens.test.ts`, and `npm run build`**

Run: `cd .worktrees/home-page-redesign/desktop && npm test && npm run build`
Expected: 100% pass.

- [ ] **Step 2: Capture screenshots for light & dark themes (if fixtures apply) or verify built app visuals**

Check existing screenshot fixtures under `desktop/scripts/browser/` and run `npm run shot` (or render a verification screenshot) to visually inspect light/dark theme contrast, alignment, and spacing.

- [ ] **Step 3: Run `just ci` / desktop checks before merging**

Run repository CI verification appropriate for desktop-only changes (`cd .worktrees/home-page-redesign/desktop && npm test && npm run build` and check `yi-agent-rs/justfile` for any desktop gate).
