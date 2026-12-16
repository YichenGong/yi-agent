# macOS Command Shortcuts & Native Menu Bar Design

**Date:** 2026-12-16
**Scope:** macOS desktop app (`desktop/src-tauri/` + `desktop/src/`)

## 1. Goal

Add standard macOS `Command` keyboard shortcuts and a matching native macOS menu bar to the `yi-agent` desktop app, anchored by `Cmd + ,` to open Settings, together with the other high-frequency shortcuts backed by already-implemented desktop capabilities.

## 2. Shortcut Matrix & Behavioral Rules

All custom menu actions share one action vocabulary (`MenuAction`) and one execution dispatcher on the frontend.

| Shortcut | macOS Menu Path | Action ID | Behavior | Guard / Edge Cases |
|---|---|---|---|---|
| `Cmd + ,` | `yi-agent` → `Settings...` | `open-settings` | Opens Settings dialog (`setSettingsOpen(true)`). If the main window is hidden in the Dock, reveals & focuses it first. | Ignored when full-screen onboarding wizard (`onboarding.needed`) or pairing/repairing screen (`needsPairing` / `repairing`) is active. Idempotent if settings is already open. |
| `Cmd + N` | `File` → `New Thread` | `new-thread` | Creates a new thread: uses the active thread's workspace `cwd` if a thread is selected; otherwise falls back to `sess.workspaces[0]?.path`; otherwise triggers `onBrowse()` directory picker. | Ignored when Settings dialog, onboarding, or pairing/repairing screen is open. |
| `Cmd + Shift + N` | `File` → `Open Workspace...` | `open-workspace` | Triggers `onBrowse()` (native local directory picker on local slot; `RemoteDirPicker` on remote slot). | Ignored when Settings dialog, onboarding, or pairing/repairing screen is open. |
| `Cmd + B` | `View` → `Toggle Sidebar` | `toggle-sidebar` | Toggles desktop left sidebar collapsed state (`sidebarCollapsed`). | Desktop-only (`!isMobile`). Persisted in `localStorage` under `app.sidebarCollapsed` (`"1"` / `"0"`). Ignored when onboarding or pairing/repairing screen is active. |
| `Cmd + =` / `Cmd + +` | `View` → `Zoom In` | `zoom-in` | Steps `fontScale` up one level: `small` → `standard` → `large`. Calls `prefs.changeFontScale(next)`. No-op at `large`. | Always available unless onboarding or pairing/repairing screen is active. |
| `Cmd + -` | `View` → `Zoom Out` | `zoom-out` | Steps `fontScale` down one level: `large` → `standard` → `small`. Calls `prefs.changeFontScale(next)`. No-op at `small`. | Always available unless onboarding or pairing/repairing screen is active. |
| `Cmd + 0` | `View` → `Actual Size` | `zoom-reset` | Resets `fontScale` to desktop default (`defaultFontScale(isMobile)` → `"standard"` on desktop). Calls `prefs.changeFontScale(next)`. No-op if already at default. | Always available unless onboarding or pairing/repairing screen is active. |
| `Cmd + .` | `Session` → `Stop Turn` | `stop-turn` | Interrupts the currently running turn (`composer.stopTurn()`). | Only fires when `sess.currentId !== null`, the active conversation is currently running (`activeSide === null ? current?.turnActive : sideTurnActive`), and Settings / onboarding / pairing is not open. |
| `Cmd + 1` | `View` → `Subagents Panel` | `detail-tab-subagents` | Ensures right detail panel is open (`setPanelOpen(true)`) and switches tab via `changeDetailTab("subagents")`. | Desktop-only (`!isMobile`), requires `sess.currentId !== null`, and Settings / onboarding / pairing is not open. |
| `Cmd + 2` | `View` → `Git Diff Panel` | `detail-tab-diff` | Ensures right detail panel is open (`setPanelOpen(true)`) and switches tab via `changeDetailTab("diff")` (which also triggers `diff.loadThreadDiff` when opening). | Desktop-only (`!isMobile`), requires `sess.currentId !== null`, and Settings / onboarding / pairing is not open. |
| `Cmd + 3` | `View` → `Processes Panel` | `detail-tab-processes` | Ensures right detail panel is open (`setPanelOpen(true)`) and switches tab via `changeDetailTab("processes")`. | Desktop-only (`!isMobile`), requires `sess.currentId !== null`, and Settings / onboarding / pairing is not open. |

### Preserved System Menu Items (macOS)

The custom macOS menu bar MUST preserve all standard macOS predefined items so native editing and window management never regress:

- **App menu (`yi-agent`)**: About, separator, `Settings...` (`CmdOrCtrl+,`), separator, Services, separator, Hide (`Cmd+H`), Hide Others, Show All, separator, Quit (`Cmd+Q`).
- **File menu**: `New Thread` (`CmdOrCtrl+N`), `Open Workspace...` (`CmdOrCtrl+Shift+N`), separator, Close Window (`Cmd+W`).
- **Edit menu**: Undo, Redo, separator, Cut, Copy, Paste, Select All.
- **View menu**: `Toggle Sidebar` (`CmdOrCtrl+B`), separator, `Zoom In` (`CmdOrCtrl+=`), `Zoom Out` (`CmdOrCtrl+-`), `Actual Size` (`CmdOrCtrl+0`), separator, `Subagents Panel` (`CmdOrCtrl+1`), `Git Diff Panel` (`CmdOrCtrl+2`), `Processes Panel` (`CmdOrCtrl+3`), separator, Fullscreen.
- **Session menu**: `Stop Turn` (`CmdOrCtrl+.`).
- **Window menu**: Minimize (`Cmd+M`), Maximize/Zoom, separator, Close Window.

## 3. Architecture & Data Flow

### 3.1 Rust / Tauri Native Menu (`desktop/src-tauri/src/menu.rs`)

- Compiled only on `#[cfg(target_os = "macos")]` (other platforms keep Tauri's default menu).
- Exports:
  - `pub const MENU_ACTION_EVENT: &str = "menu://action";`
  - `pub fn action_for_menu_id(id: &str) -> Option<&'static str>` — pure mapping function for unit testing.
  - `pub fn build_macos_menu<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<tauri::menu::Menu<R>>`
  - `pub fn handle_menu_event<R: tauri::Runtime>(app: &tauri::AppHandle<R>, menu_id: &str)`
- In `lib.rs` `setup`:
  ```rust
  #[cfg(target_os = "macos")]
  {
      let menu = menu::build_macos_menu(app.handle())?;
      app.set_menu(menu)?;
      app.on_menu_event(|app, event| {
          menu::handle_menu_event(app, event.id().as_ref());
      });
  }
  ```
- When `handle_menu_event` receives a recognized custom menu ID:
  1. Calls `window::reveal_main_window(app)` so invoking `Cmd + ,` or `Cmd + N` while the window is hidden in the Dock brings `main` back into view and focuses it.
  2. Emits `MENU_ACTION_EVENT` (`"menu://action"`) with the action string payload directly to the `main` webview window via `window.emit(MENU_ACTION_EVENT, action)` (falls back gracefully with `eprintln!` on error).

### 3.2 Frontend Action Vocabulary & Pure Helpers (`desktop/src/lib/shortcuts.ts`)

Pure TypeScript module (zero React or Tauri imports) owning:
- `export const MENU_ACTION_EVENT = "menu://action";`
- `export type AppShortcutAction = "open-settings" | "new-thread" | "open-workspace" | "toggle-sidebar" | "zoom-in" | "zoom-out" | "zoom-reset" | "stop-turn" | "detail-tab-subagents" | "detail-tab-diff" | "detail-tab-processes";`
- `export function parseAppShortcutAction(value: unknown): AppShortcutAction | null`
- `export function matchShortcutKeydown(e: Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "shiftKey" | "altKey" | "isComposing">): AppShortcutAction | null`
  - Requires `(e.metaKey || e.ctrlKey) && !e.altKey && !e.isComposing`.
  - Exact matching:
    - `,` (no shift) → `"open-settings"`
    - `n` / `N` + `shiftKey` → `"open-workspace"`
    - `n` / `N` (no shift) → `"new-thread"`
    - `b` / `B` (no shift) → `"toggle-sidebar"`
    - `=` or `+` → `"zoom-in"` (handles both unshifted `=` and shifted `+`)
    - `-` or `_` (no shift for `-`) → `"zoom-out"`
    - `0` (no shift) → `"zoom-reset"`
    - `.` (no shift) → `"stop-turn"`
    - `1` / `2` / `3` (no shift) → `"detail-tab-subagents"` / `"detail-tab-diff"` / `"detail-tab-processes"`
- `export function stepFontScale(current: FontScale, direction: "in" | "out"): FontScale`
  - Ordered scale: `["small", "standard", "large"]`, clamped at both ends.
- `export const SIDEBAR_COLLAPSED_STORAGE_KEY = "app.sidebarCollapsed";`
- `export function readSidebarCollapsed(): boolean` / `export function writeSidebarCollapsed(collapsed: boolean): void` (wrapped in `try/catch` for restricted storage environments).

### 3.3 Unified Shortcut Hook (`desktop/src/hooks/useAppShortcuts.ts`)

- Single hook wired in `App.tsx`, receiving latest state/callbacks via a `useRef` snapshot (same pattern as `canSearchRef` and `useWorkspaceActions` so event listeners are registered once and never read stale closures).
- Subscribes to two sources:
  1. `document` `keydown` listener → calls `matchShortcutKeydown(e)` → if matched, calls `e.preventDefault()` and dispatches through `dispatch(action, "keyboard")`.
  2. Tauri `listen<unknown>(MENU_ACTION_EVENT, ...)` (dynamically imported `@tauri-apps/api/event`, guarded so non-Tauri browser/jsdom environments degrade cleanly without throwing; also supports an optional injected `listenMenuAction` seam for unit tests) → calls `parseAppShortcutAction(event.payload)` → dispatches through `dispatch(action, "menu")`.
- **Double-fire deduplication**: On macOS Tauri, AppKit intercepts menu accelerators and emits `menu://action` without forwarding `keydown` to WKWebView. As defense-in-depth (e.g., if a specific key or webview version ever delivers both), `useAppShortcuts` tracks `lastDispatched: { action, at }` and suppresses a duplicate dispatch of the same action from the *other* source within `120ms`. Repeated presses from the *same* source (e.g., tapping `Cmd + =` twice quickly) are NOT suppressed.

### 3.4 Desktop Sidebar Collapse (`desktop/src/components/MainLayout.tsx` + `desktop/src/hooks/useSessionState.ts`)

- `useSessionState` holds `sidebarCollapsed: boolean` (initialized from `readSidebarCollapsed()`, default `false`) and `toggleSidebarCollapsed()` (flips state and persists via `writeSidebarCollapsed`).
- In `MainLayout.tsx` (desktop only, `!isMobile`):
  - When `sess.sidebarCollapsed` is `true`, the left `ThreadSidebar` wrapper is not rendered.
  - The main area top drag bar (`[data-main-topbar]`) switches layout from `justify-end px-3` to `justify-between pl-[76px] pr-3` (76px clears the macOS traffic-light window controls in `titleBarStyle: "Overlay"`).
  - On the left side of `[data-main-topbar]`, renders a compact expand-sidebar button (`data-sidebar-expand`, `aria-label={tr("app.aria.sidebarExpand")}`, `title={tr("app.sidebar.expand")}`) calling `sess.toggleSidebarCollapsed()`.
- Internationalization keys added in both `desktop/src/lib/i18n/messages/zh/shell.ts` and `desktop/src/lib/i18n/messages/en/shell.ts` (and registered in `types.ts` if typed):
  - `"app.aria.sidebarExpand"`: `"展开侧边栏"` / `"Expand sidebar"`
  - `"app.sidebar.expand"`: `"展开侧边栏 (⌘B)"` / `"Expand sidebar (⌘B)"`

## 4. Non-Goals / Constraints

- Do not alter `Cmd + F` (in-thread search) or `Esc` (modal close) behavior.
- Do not add new Cargo or npm dependencies; `tauri` 2 already includes `tauri::menu` and `@tauri-apps/api/event` is already installed.
- Do not break iOS/mobile builds (`#[cfg(target_os = "macos")]` gates all Rust menu code; `isMobile` gates desktop-only sidebar/detail-panel shortcuts).
- Preserve all existing macOS Edit/Window/App standard shortcuts (`Cmd+Q`, `Cmd+W`, `Cmd+H`, `Cmd+M`, `Cmd+C/V/X/A/Z`).

## 5. Verification Plan

1. **Rust tests**: `cargo test --manifest-path desktop/src-tauri/Cargo.toml` — unit tests in `menu.rs` covering every menu item ID → action string mapping and unknown ID handling.
2. **Frontend unit tests**: `cd desktop && npm test` — unit tests for `lib/shortcuts.ts`, `hooks/useAppShortcuts.ts` (including dedup, modal guards, font-scale stepping, detail panel auto-open, menu event dispatch), and integration tests in `App.test.tsx` (including `Cmd+,`, `Cmd+B` sidebar collapse + expand button, `Cmd+=/- /0`, `Cmd+N`, `Cmd+Shift+N`, `Cmd+.`, `Cmd+1/2/3`, and `menu://action` event handling).
3. **Typecheck & build**: `cd desktop && npm run build` and `cargo check --manifest-path desktop/src-tauri/Cargo.toml`.
4. **Full repo gate**: `cd yi-agent-rs && just ci` (before merge).
