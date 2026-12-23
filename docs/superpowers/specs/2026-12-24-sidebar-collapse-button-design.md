# Sidebar Collapse Button Design

## Context

Desktop users can already collapse and expand the left thread sidebar via `Cmd+B` / `Ctrl+B` (or the app menu), and once collapsed, the main top bar (`[data-main-topbar]`) renders an expand button (`[data-sidebar-expand]`) to bring the sidebar back. However, when the sidebar is expanded, there is no clickable button inside the sidebar itself to collapse it — users who do not know the keyboard shortcut have no discoverable UI affordance.

This design adds a sidebar collapse button in the top-right corner of the left sidebar across macOS desktop, Windows desktop, and browser Web UI desktop viewports, while keeping mobile drawer behavior unchanged.

## Goals

- Provide a clickable collapse button in the top-right corner of `ThreadSidebar` on desktop (`!isMobile`).
- Align the button with the macOS traffic lights and the main top bar's right-side detail panel toggle on macOS Tauri desktop.
- Keep the button visible and positioned in the top-right corner on Windows Tauri desktop, Linux desktop, and browser Web UI (`yi-agent web`), without reintroducing an empty 36px drag strip on platforms that do not have macOS overlay traffic lights.
- Reuse the existing `sidebarCollapsed` state, persistence (`localStorage` key `app.sidebarCollapsed`), and toggle action (`sess.toggleSidebarCollapsed`).
- Match the visual style, icon language, accessibility attributes, and shortcut tooltip of the existing expand button (`[data-sidebar-expand]`).

## Non-Goals

- Changing mobile (`isMobile`) drawer open/close behavior (the mobile drawer already closes via its backdrop).
- Adding slide/width CSS animations to sidebar collapse/expand.
- Changing keyboard shortcut bindings (`Cmd+B` / `Ctrl+B`) or menu actions.

## Architecture & Placement

### 1. Platform-Aware Top-Right Placement

`ThreadSidebar` renders a fixed header block (`[data-sidebar-top]`). Because macOS Tauri uses `titleBarStyle: "Overlay"` (with traffic lights inside an `h-9` drag strip `.app-titlebar`), whereas Windows Tauri (`[data-platform="windows"] .app-titlebar { display: none }`) and browser Web UI (`[data-host="web"] [data-sidebar-top] .app-titlebar { display: none }`) hide that empty drag strip, placing the collapse button unconditionally inside `.app-titlebar` would hide it on Windows and Web.

Instead, `ThreadSidebar` decides the slot based on whether the macOS overlay titlebar strip is active:

- **Condition:** `const hasOverlayTitlebar = isMacOS() && isTauriRuntime();`
- **Slot A — macOS Tauri desktop (`!isMobile && hasOverlayTitlebar`):**
  - The top `.app-titlebar` strip (`data-tauri-drag-region className="app-titlebar flex h-9 shrink-0 items-center justify-end pr-2.5"`) hosts the collapse button at its right end.
  - Traffic lights occupy ~76px on the left; `MIN_SIDEBAR_WIDTH` is 200px, leaving ample room for both drag area and the button without overlap.
  - When collapsed, the expand button in `[data-main-topbar]` sits at the same `h-9` vertical level right next to the traffic lights, giving a seamless symmetric transition.
- **Slot B — Windows / Linux / Browser Web desktop (`!isMobile && !hasOverlayTitlebar`):**
  - The empty `.app-titlebar` remains hidden by existing CSS rules (`[data-platform="windows"] .app-titlebar` and `[data-host="web"] [data-sidebar-top] .app-titlebar`), avoiding a wasted 36px blank strip.
  - The brand row (`Yi-Agent`, `px-3.5 pt-2.5 pb-2.5`) becomes `flex items-center justify-between gap-2 px-3.5 pt-2.5 pb-2.5`, placing the collapse button at the right end of the brand row — which is the visual top-right corner of the sidebar on these platforms.
- **Mobile (`isMobile`):**
  - Neither slot renders the collapse button.

Existing CSS rules in `desktop/src/index.css` and existing tests in `desktop/src/lib/platform.test.ts` and `desktop/src/mobileLayout.test.ts` remain completely intact.

### 2. Button Appearance & Attributes

Render a single helper element (`collapseButton`) when `!isMobile && onCollapseSidebar`:

```tsx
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
```

- Uses the exact same sidebar icon SVG, size (`size-4`), padding (`p-1`), and color/hover tokens as `[data-sidebar-expand]` in `MainLayout.tsx`.
- `data-sidebar-collapse=""` mirrors `data-sidebar-expand=""` for clean test selection and semantic clarity.
- Because the button is a native `<button>` inside a `data-tauri-drag-region` container, Tauri's drag handler ignores clicks on interactive controls while preserving window dragging on the surrounding blank space.

### 3. Data Flow & Props

- **`ThreadSidebar.tsx`**: Add an optional prop `onCollapseSidebar?: () => void`. Making it optional preserves backward compatibility with standalone `ThreadSidebar` unit tests that do not need sidebar collapse behavior.
- **`MainLayout.tsx`**: Pass `onCollapseSidebar={isMobile ? undefined : sess.toggleSidebarCollapsed}` to `<ThreadSidebar />`.
- No new state, storage keys, or Context entries are needed: `sess.toggleSidebarCollapsed` in `useSessionState` already updates `sidebarCollapsed` and persists `"0"` / `"1"` to `localStorage` (`app.sidebarCollapsed`).

### 4. Internationalization

Add two new keys matching the existing expand keys (`app.aria.sidebarExpand` and `app.sidebar.expand`):

- `desktop/src/lib/i18n/messages/zh/shell.ts`:
  - `"app.aria.sidebarCollapse": "收起侧边栏"`
  - `"app.sidebar.collapse": "收起侧边栏 ({mod}B)"`
- `desktop/src/lib/i18n/messages/en/shell.ts`:
  - `"app.aria.sidebarCollapse": "Collapse sidebar"`
  - `"app.sidebar.collapse": "Collapse sidebar ({mod}B)"`

Verify whether `desktop/src/lib/i18n/types.ts` derives `MessageKey` automatically from `zh-CN.ts` / `en.ts` (if explicit, update it too) and ensure `i18nCoverage.test.ts` passes.

## Testing & Verification

1. **Unit tests (`desktop/src/components/ThreadSidebar.test.tsx`)**:
   - Renders `[data-sidebar-collapse]` when `onCollapseSidebar` is provided on desktop (`isMobile={false}`) and invokes `onCollapseSidebar` on click.
   - Places the button inside `.app-titlebar` when running on macOS Tauri (`userAgent` Macintosh + `window.__TAURI_INTERNALS__` defined).
   - Places the button in the brand row (outside `.app-titlebar`) on Windows or browser Web (no `__TAURI_INTERNALS__`) so CSS rules hiding `.app-titlebar` never hide the button.
   - Does not render `[data-sidebar-collapse]` when `isMobile={true}` or when `onCollapseSidebar` is omitted.
2. **Integration tests (`desktop/src/App.test.tsx`)**:
   - Clicking `[data-sidebar-collapse]` collapses the sidebar, removes `[data-sidebar-top]`, persists `localStorage.getItem("app.sidebarCollapsed") === "1"`, and reveals `[data-sidebar-expand]`.
   - Clicking `[data-sidebar-expand]` restores the sidebar and `[data-sidebar-collapse]`, persisting `"0"`.
   - Verify on Windows user-agent that `[data-sidebar-collapse]` is rendered outside `.app-titlebar` and works on click.
3. **i18n & Platform tests**:
   - `desktop/src/lib/i18n/i18nCoverage.test.ts`
   - `desktop/src/lib/platform.test.ts`
   - `desktop/src/mobileLayout.test.ts`
4. **Visual verification**:
   - Capture desktop UI screenshot via `ui-screenshot` skill (`cd desktop && npm run shot -- --page ...`) to visually confirm button alignment and spacing in the sidebar header.
5. **CI**:
   - Run `cd desktop && npm test` and `cd yi-agent-rs && just ci` (per project rules).
