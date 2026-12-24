# Sidebar Footer & StatusBar Divider Alignment Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Align the top divider line of the main session `StatusBar` with the top divider line above the left `ThreadSidebar` settings footer at a shared `41px` height across all desktop states and themes.

**Architecture:** Introduce a single CSS custom property `--app-footer-height: 41px` in `desktop/src/index.css` and apply `h-[var(--app-footer-height)] shrink-0 border-t border-line` to both `ThreadSidebar`'s footer and `StatusBar`'s root (replacing `StatusBar`'s `border-b` and vertical padding). Lock the contract with Vitest unit tests and a real-Chrome geometry check using the `home-page` fixture extended with `StatusBar`.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest, Testing Library, headless Chrome CDP (`desktop/scripts/browser/`).

## Global Constraints

- Both `[data-sidebar-footer]` and `.app-statusbar` MUST share the exact CSS variable `--app-footer-height: 41px` defined in `desktop/src/index.css`.
- `StatusBar` MUST use `border-t border-line` (NOT `border-b`) so its top divider meets `ThreadSidebar`'s `border-t border-line` continuously at the same Y coordinate.
- `StatusBar` root MUST keep the `.app-statusbar` class name (mobile single-line CSS hook in `desktop/src/index.css` and `StatusBar.test.tsx`).
- Mobile `[data-mobile="true"] .app-statusbar` MUST remain single-line (`white-space: nowrap`) and safe-area compatible.
- Do NOT alter `ApprovalBanner`, `MessageInput`, `UsagePanel`, `selectionBar`, backend code, or theme color tokens.
- Verify with `cd desktop && npm test`, `cd desktop && npm run build`, and real browser geometry measurement + `ui-screenshot` visual check.

---

## File Structure

- Modify: `desktop/src/index.css`
  - Define `--app-footer-height: 41px;` inside `:root`.
- Modify: `desktop/src/components/ThreadSidebar.tsx`
  - Footer `<div>` (~line 2760): add `data-sidebar-footer=""`, replace `p-2` with `h-[var(--app-footer-height)] shrink-0 px-2`.
- Modify: `desktop/src/components/StatusBar.tsx`
  - Root `<div>` (~line 207): replace `border-b border-line` with `border-t border-line`, replace `py-2` with `h-[var(--app-footer-height)] shrink-0`.
- Test: `desktop/src/components/StatusBar.test.tsx`
  - Add unit test verifying `border-t`, `border-line`, `h-[var(--app-footer-height)]`, `shrink-0`, and absence of `border-b`.
- Test: `desktop/src/components/ThreadSidebar.test.tsx`
  - Add unit test verifying `[data-sidebar-footer]` carries `border-t`, `border-line`, `h-[var(--app-footer-height)]`, `shrink-0`.
- Modify: `desktop/scripts/browser/home-page.tsx`
  - Mount the real `StatusBar` at the bottom of `.app-main` (matching `MainLayout.tsx:1163`) and expose footer alignment metrics on `window.homePageProbe` for browser verification and screenshot inspection.

---

### Task 1: Define shared footer height token and align `ThreadSidebar` footer with `StatusBar`

**Files:**
- Modify: `desktop/src/index.css` (`:root` block)
- Modify: `desktop/src/components/ThreadSidebar.tsx:2760`
- Modify: `desktop/src/components/StatusBar.tsx:207`
- Test: `desktop/src/components/StatusBar.test.tsx`
- Test: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: Existing CSS variables `--line`, `--panel`, `--surface` in `desktop/src/index.css`; existing `StatusBar` and `ThreadSidebar` props and test helpers.
- Produces: CSS custom property `--app-footer-height: 41px`, DOM hook `data-sidebar-footer=""` on `ThreadSidebar`'s footer, and aligned `border-t border-line h-[var(--app-footer-height)] shrink-0` styling on both footers.

- [ ] **Step 1: Write failing unit tests in `StatusBar.test.tsx` and `ThreadSidebar.test.tsx`**

In `desktop/src/components/StatusBar.test.tsx`, add a test inside `describe("StatusBar", ...)`:

```tsx
  it("uses a top border and shared footer height token to align with the sidebar footer", () => {
    const { container } = render(
      bar({ cwd: "/w", status: "connected", totals: null, fallbackUsage: null }),
    );
    const root = container.firstElementChild as HTMLElement;
    const tokens = root.className.split(/\s+/);
    expect(tokens).toContain("app-statusbar");
    expect(tokens).toContain("border-t");
    expect(tokens).toContain("border-line");
    expect(tokens).toContain("h-[var(--app-footer-height)]");
    expect(tokens).toContain("shrink-0");
    expect(tokens).not.toContain("border-b");
  });
```

In `desktop/src/components/ThreadSidebar.test.tsx`, add a test near the existing `"offers a settings button in the footer"` test (~line 956):

```tsx
  it("anchors the footer to the shared footer height token with a top divider", () => {
    const { container } = renderSidebar();
    const footer = container.querySelector<HTMLElement>("[data-sidebar-footer]");
    expect(footer).not.toBeNull();
    const tokens = footer!.className.split(/\s+/);
    expect(tokens).toContain("border-t");
    expect(tokens).toContain("border-line");
    expect(tokens).toContain("h-[var(--app-footer-height)]");
    expect(tokens).toContain("shrink-0");
  });
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npm test -- StatusBar.test.tsx ThreadSidebar.test.tsx`
Expected: FAIL (`StatusBar` still has `border-b` and lacks `h-[var(--app-footer-height)]`; `ThreadSidebar` lacks `[data-sidebar-footer]` and `h-[var(--app-footer-height)]`).

- [ ] **Step 3: Add `--app-footer-height: 41px;` to `desktop/src/index.css`**

In `desktop/src/index.css`, inside the `:root` block (right next to the existing layout/theme tokens, before `}`), add:

```css
  /* 左右底栏（侧栏设置区与主区 StatusBar）共享高度，保证两侧 border-t 严格齐平。 */
  --app-footer-height: 41px;
```

Also inspect `[data-mobile="true"] .app-statusbar` in `desktop/src/index.css` (~line 490). Confirm whether mobile applies `padding-bottom` directly on `.app-statusbar`. If it does not (mobile safe-area padding lives on `body`), no override is needed; if `.app-statusbar` has its own vertical safe-area padding, add `height: auto; min-height: var(--app-footer-height);` inside `[data-mobile="true"] .app-statusbar`.

- [ ] **Step 4: Update `ThreadSidebar.tsx` footer and `StatusBar.tsx` root**

In `desktop/src/components/ThreadSidebar.tsx` (~line 2760), replace:

```tsx
      <div className="mt-auto flex items-center gap-1.5 border-t border-line p-2">
```

with:

```tsx
      <div
        data-sidebar-footer=""
        className="mt-auto flex h-[var(--app-footer-height)] shrink-0 items-center gap-1.5 border-t border-line px-2"
      >
```

In `desktop/src/components/StatusBar.tsx` (~line 207), replace:

```tsx
    <div className="app-statusbar relative flex items-center gap-3 border-b border-line bg-panel px-4 py-2 text-xs text-fg-muted">
```

with:

```tsx
    <div className="app-statusbar relative flex h-[var(--app-footer-height)] shrink-0 items-center gap-3 border-t border-line bg-panel px-4 text-xs text-fg-muted">
```

- [ ] **Step 5: Run tests and TypeScript/Vite build to verify**

Run: `cd desktop && npm test -- StatusBar.test.tsx ThreadSidebar.test.tsx && npm run build`
Expected: PASS for all tests and clean build.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/index.css desktop/src/components/ThreadSidebar.tsx desktop/src/components/StatusBar.tsx desktop/src/components/StatusBar.test.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "fix(desktop): align StatusBar top divider with sidebar footer height"
```

---

### Task 2: Mount `StatusBar` in `home-page` browser fixture and verify pixel alignment

**Files:**
- Modify: `desktop/scripts/browser/home-page.tsx`

**Interfaces:**
- Consumes: `StatusBar` from `desktop/src/components/StatusBar.tsx`, `[data-sidebar-footer]` and `.app-statusbar` from Task 1.
- Produces: Real-Chrome rendered `home-page` fixture containing both `ThreadSidebar` and `StatusBar`, plus `footerAlignment()` helper on `window.homePageProbe` reporting `{ sidebarTop, sidebarHeight, statusBarTop, statusBarHeight, deltaTop }`.

- [ ] **Step 1: Mount `StatusBar` in `desktop/scripts/browser/home-page.tsx`**

1. Import `StatusBar` from `../../src/components/StatusBar`.
2. Inside the `.app-main` column, right after the hero+composer container `<div>` (matching `MainLayout.tsx:1163`), render:

```tsx
            <StatusBar
              cwd="/Users/you/Code/api-server"
              status="connected"
              totals={{ input: 12_400, output: 3_200, cacheRead: 48_000, cacheWrite: 0 }}
              subagentTotals={{ input: 0, output: 0, cacheRead: 0 }}
              subagentCount={0}
              fallbackUsage={null}
            />
```

3. On `window.homePageProbe`, add a `footerAlignment()` method:

```ts
footerAlignment() {
  const sidebar = document.querySelector<HTMLElement>("[data-sidebar-footer]");
  const statusBar = document.querySelector<HTMLElement>(".app-statusbar");
  if (!sidebar || !statusBar) return null;
  const s = sidebar.getBoundingClientRect();
  const b = statusBar.getBoundingClientRect();
  return {
    sidebarTop: s.top,
    sidebarHeight: s.height,
    statusBarTop: b.top,
    statusBarHeight: b.height,
    deltaTop: Math.abs(s.top - b.top),
  };
}
```

- [ ] **Step 2: Run full frontend tests, build, and capture screenshots in dark & light themes**

Run:
```bash
cd desktop && npm test && npm run build
cd desktop && npm run shot -- --page home-page --viewport 1280x800 --theme dark --out ../.artifacts/shots/footer-align-dark.png
cd desktop && npm run shot -- --page home-page --viewport 1280x800 --theme light --out ../.artifacts/shots/footer-align-light.png
```

Inspect both screenshots with `view_image` (following the `ui-screenshot` skill) and verify:
- Left sidebar footer top line and right `StatusBar` top line form one continuous horizontal line with zero vertical step (`deltaTop === 0`, both `41px` tall).
- Setting gear, active session count, connection dot, cwd, and token usage are vertically centered without clipping.
- Also verify with `?updater=available` (or via `shot.mjs` URL query) that `UpdateButton` stays vertically centered inside the `41px` footer without shifting the top divider.

- [ ] **Step 3: Commit**

```bash
git add desktop/scripts/browser/home-page.tsx
git commit -m "test(desktop): mount StatusBar in home-page fixture for footer alignment verification"
```
