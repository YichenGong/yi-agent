# macOS Command Shortcuts & Native Menu Bar Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a native macOS menu bar with `Cmd + ,` (Settings) and the full set of ready-to-bind macOS Command shortcuts (`Cmd+N`, `Cmd+Shift+N`, `Cmd+B`, `Cmd+=/+/- /0`, `Cmd+.`, `Cmd+1/2/3`), wired through a single deduplicated frontend shortcut dispatcher.

**Architecture:** On macOS, a new `desktop/src-tauri/src/menu.rs` module builds the native menu bar (preserving all standard App/Edit/Window items) and emits `menu://action` to the `main` webview window after revealing/focusing it. On the frontend, pure helpers in `desktop/src/lib/shortcuts.ts` and a unified `desktop/src/hooks/useAppShortcuts.ts` hook handle both `menu://action` events and `document` `keydown` events with cross-source 120ms deduplication, modal/onboarding guards, and desktop sidebar collapse support in `MainLayout.tsx`.

**Tech Stack:** Rust (`tauri` 2 `tauri::menu`), React 19, TypeScript, Vitest + Testing Library.

## Global Constraints

- Zero new Cargo or npm dependencies (`tauri::menu` and `@tauri-apps/api/event` are already present).
- All Rust menu code MUST be gated behind `#[cfg(target_os = "macos")]` so iOS and non-macOS builds remain unaffected.
- Standard macOS Edit (`Cmd+C/V/X/A/Z/Shift+Z`), Window (`Cmd+W/M`), and App (`Cmd+Q/H`) menu items MUST remain intact.
- Do not change existing `Cmd + F` (in-thread search) or `Esc` (modal close) behavior.
- All new i18n keys MUST be added to both `desktop/src/lib/i18n/messages/zh/shell.ts` and `desktop/src/lib/i18n/messages/en/shell.ts` so `i18nCoverage.test.ts` stays green.
- Follow repository commit rules: conventional commits, no `Co-Authored-By`, run `cargo fmt --all` (and `cargo fmt --manifest-path desktop/src-tauri/Cargo.toml`) before committing.

---

### Task 1: Pure Shortcut Vocabulary, Key Matcher & Persistence Helpers (`desktop/src/lib/shortcuts.ts`)

**Files:**
- Create: `desktop/src/lib/shortcuts.ts`
- Test: `desktop/src/lib/shortcuts.test.ts`

**Interfaces:**
- Consumes: `FontScale` from `./fontScale`
- Produces:
  - `MENU_ACTION_EVENT: "menu://action"`
  - `type AppShortcutAction = "open-settings" | "new-thread" | "open-workspace" | "toggle-sidebar" | "zoom-in" | "zoom-out" | "zoom-reset" | "stop-turn" | "detail-tab-subagents" | "detail-tab-diff" | "detail-tab-processes"`
  - `parseAppShortcutAction(value: unknown): AppShortcutAction | null`
  - `matchShortcutKeydown(e: ShortcutKeyEvent): AppShortcutAction | null`
  - `stepFontScale(current: FontScale, direction: "in" | "out"): FontScale`
  - `SIDEBAR_COLLAPSED_STORAGE_KEY: "app.sidebarCollapsed"`
  - `readSidebarCollapsed(storage?: Pick<Storage, "getItem">): boolean`
  - `writeSidebarCollapsed(collapsed: boolean, storage?: Pick<Storage, "setItem">): void`

- [ ] **Step 1: Write the failing unit tests**

Create `desktop/src/lib/shortcuts.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import {
  MENU_ACTION_EVENT,
  SIDEBAR_COLLAPSED_STORAGE_KEY,
  matchShortcutKeydown,
  parseAppShortcutAction,
  readSidebarCollapsed,
  stepFontScale,
  writeSidebarCollapsed,
} from "./shortcuts";

function keyEvent(overrides: Partial<{
  key: string;
  metaKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  isComposing: boolean;
}> = {}) {
  return {
    key: "",
    metaKey: false,
    ctrlKey: false,
    shiftKey: false,
    altKey: false,
    isComposing: false,
    ...overrides,
  };
}

describe("shortcuts pure helpers", () => {
  it("exports the shared menu event channel", () => {
    expect(MENU_ACTION_EVENT).toBe("menu://action");
  });

  it("validates known menu actions and rejects unknown values", () => {
    expect(parseAppShortcutAction("open-settings")).toBe("open-settings");
    expect(parseAppShortcutAction("detail-tab-diff")).toBe("detail-tab-diff");
    expect(parseAppShortcutAction("unknown-action")).toBeNull();
    expect(parseAppShortcutAction(42)).toBeNull();
    expect(parseAppShortcutAction(null)).toBeNull();
  });

  it("matches all Command shortcuts", () => {
    expect(matchShortcutKeydown(keyEvent({ key: ",", metaKey: true }))).toBe("open-settings");
    expect(matchShortcutKeydown(keyEvent({ key: "n", metaKey: true }))).toBe("new-thread");
    expect(matchShortcutKeydown(keyEvent({ key: "N", metaKey: true, shiftKey: true }))).toBe("open-workspace");
    expect(matchShortcutKeydown(keyEvent({ key: "b", metaKey: true }))).toBe("toggle-sidebar");
    expect(matchShortcutKeydown(keyEvent({ key: "=", metaKey: true }))).toBe("zoom-in");
    expect(matchShortcutKeydown(keyEvent({ key: "+", metaKey: true, shiftKey: true }))).toBe("zoom-in");
    expect(matchShortcutKeydown(keyEvent({ key: "-", metaKey: true }))).toBe("zoom-out");
    expect(matchShortcutKeydown(keyEvent({ key: "0", metaKey: true }))).toBe("zoom-reset");
    expect(matchShortcutKeydown(keyEvent({ key: ".", metaKey: true }))).toBe("stop-turn");
    expect(matchShortcutKeydown(keyEvent({ key: "1", metaKey: true }))).toBe("detail-tab-subagents");
    expect(matchShortcutKeydown(keyEvent({ key: "2", metaKey: true }))).toBe("detail-tab-diff");
    expect(matchShortcutKeydown(keyEvent({ key: "3", metaKey: true }))).toBe("detail-tab-processes");
  });

  it("ignores keys without Cmd/Ctrl, during IME composition, or with Alt", () => {
    expect(matchShortcutKeydown(keyEvent({ key: "," }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: ",", metaKey: true, isComposing: true }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: ",", metaKey: true, altKey: true }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: ",", metaKey: true, shiftKey: true }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: "b", metaKey: true, shiftKey: true }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: "f", metaKey: true }))).toBeNull();
  });

  it("steps font scale and clamps at both ends", () => {
    expect(stepFontScale("small", "in")).toBe("standard");
    expect(stepFontScale("standard", "in")).toBe("large");
    expect(stepFontScale("large", "in")).toBe("large");
    expect(stepFontScale("large", "out")).toBe("standard");
    expect(stepFontScale("standard", "out")).toBe("small");
    expect(stepFontScale("small", "out")).toBe("small");
  });

  it("reads and writes sidebarCollapsed state safely", () => {
    const map = new Map<string, string>();
    const storage = {
      getItem: (k: string) => map.get(k) ?? null,
      setItem: (k: string, v: string) => {
        map.set(k, v);
      },
    };
    expect(readSidebarCollapsed(storage)).toBe(false);
    writeSidebarCollapsed(true, storage);
    expect(map.get(SIDEBAR_COLLAPSED_STORAGE_KEY)).toBe("1");
    expect(readSidebarCollapsed(storage)).toBe(true);
    writeSidebarCollapsed(false, storage);
    expect(readSidebarCollapsed(storage)).toBe(false);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/shortcuts.test.ts`
Expected: FAIL because `src/lib/shortcuts.ts` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/lib/shortcuts.ts`**

```ts
import type { FontScale } from "./fontScale";

export const MENU_ACTION_EVENT = "menu://action";

export const APP_SHORTCUT_ACTIONS = [
  "open-settings",
  "new-thread",
  "open-workspace",
  "toggle-sidebar",
  "zoom-in",
  "zoom-out",
  "zoom-reset",
  "stop-turn",
  "detail-tab-subagents",
  "detail-tab-diff",
  "detail-tab-processes",
] as const;

export type AppShortcutAction = (typeof APP_SHORTCUT_ACTIONS)[number];

const ACTION_SET: ReadonlySet<string> = new Set(APP_SHORTCUT_ACTIONS);

export function parseAppShortcutAction(value: unknown): AppShortcutAction | null {
  if (typeof value !== "string") return null;
  return ACTION_SET.has(value) ? (value as AppShortcutAction) : null;
}

export interface ShortcutKeyEvent {
  key: string;
  metaKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  isComposing: boolean;
}

export function matchShortcutKeydown(e: ShortcutKeyEvent): AppShortcutAction | null {
  if (e.isComposing || e.altKey) return null;
  if (!(e.metaKey || e.ctrlKey)) return null;

  const key = e.key;
  const lower = key.toLowerCase();

  if (key === "," && !e.shiftKey) return "open-settings";
  if (lower === "n") return e.shiftKey ? "open-workspace" : "new-thread";
  if (lower === "b" && !e.shiftKey) return "toggle-sidebar";
  if (key === "=" || key === "+") return "zoom-in";
  if (key === "-" && !e.shiftKey) return "zoom-out";
  if (key === "0" && !e.shiftKey) return "zoom-reset";
  if (key === "." && !e.shiftKey) return "stop-turn";
  if (key === "1" && !e.shiftKey) return "detail-tab-subagents";
  if (key === "2" && !e.shiftKey) return "detail-tab-diff";
  if (key === "3" && !e.shiftKey) return "detail-tab-processes";
  return null;
}

const FONT_SCALE_ORDER: readonly FontScale[] = ["small", "standard", "large"];

export function stepFontScale(current: FontScale, direction: "in" | "out"): FontScale {
  const idx = FONT_SCALE_ORDER.indexOf(current);
  if (idx === -1) return "standard";
  const nextIdx =
    direction === "in"
      ? Math.min(FONT_SCALE_ORDER.length - 1, idx + 1)
      : Math.max(0, idx - 1);
  return FONT_SCALE_ORDER[nextIdx];
}

export const SIDEBAR_COLLAPSED_STORAGE_KEY = "app.sidebarCollapsed";

export function readSidebarCollapsed(
  storage: Pick<Storage, "getItem"> | undefined = globalThis.localStorage,
): boolean {
  try {
    return storage?.getItem(SIDEBAR_COLLAPSED_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

export function writeSidebarCollapsed(
  collapsed: boolean,
  storage: Pick<Storage, "setItem"> | undefined = globalThis.localStorage,
): void {
  try {
    storage?.setItem(SIDEBAR_COLLAPSED_STORAGE_KEY, collapsed ? "1" : "0");
  } catch {
    // Ignore storage write errors in restricted environments.
  }
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/shortcuts.test.ts`
Expected: PASS (all 6 tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/shortcuts.ts desktop/src/lib/shortcuts.test.ts
git commit -m "feat(desktop): add shortcut action vocabulary and pure helpers"
```

---

### Task 2: macOS Native Menu Bar (`desktop/src-tauri/src/menu.rs` + `lib.rs`)

**Files:**
- Create: `desktop/src-tauri/src/menu.rs`
- Modify: `desktop/src-tauri/src/lib.rs:1-100`

**Interfaces:**
- Consumes: `crate::window::reveal_main_window` (`desktop/src-tauri/src/window.rs:146`)
- Produces:
  - `MENU_ACTION_EVENT: &str = "menu://action"`
  - `action_for_menu_id(id: &str) -> Option<&'static str>`
  - `build_macos_menu<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<tauri::menu::Menu<R>>`
  - `handle_menu_event<R: tauri::Runtime>(app: &tauri::AppHandle<R>, menu_id: &str)`

- [ ] **Step 1: Create `desktop/src-tauri/src/menu.rs` with unit tests first**

Write `desktop/src-tauri/src/menu.rs`:

```rust
//! Native macOS menu bar with standard Command shortcuts.
//!
//! Emits `menu://action` to the `main` webview window after revealing and
//! focusing it, so shortcuts such as `Cmd+,` and `Cmd+N` work even when the
//! window was hidden in the Dock.

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{Emitter, Manager};

pub const MENU_ACTION_EVENT: &str = "menu://action";

pub const ID_OPEN_SETTINGS: &str = "open-settings";
pub const ID_NEW_THREAD: &str = "new-thread";
pub const ID_OPEN_WORKSPACE: &str = "open-workspace";
pub const ID_TOGGLE_SIDEBAR: &str = "toggle-sidebar";
pub const ID_ZOOM_IN: &str = "zoom-in";
pub const ID_ZOOM_OUT: &str = "zoom-out";
pub const ID_ZOOM_RESET: &str = "zoom-reset";
pub const ID_STOP_TURN: &str = "stop-turn";
pub const ID_DETAIL_TAB_SUBAGENTS: &str = "detail-tab-subagents";
pub const ID_DETAIL_TAB_DIFF: &str = "detail-tab-diff";
pub const ID_DETAIL_TAB_PROCESSES: &str = "detail-tab-processes";

const MAIN_WINDOW: &str = "main";

/// Map a custom menu item id to the frontend `AppShortcutAction` string.
pub fn action_for_menu_id(id: &str) -> Option<&'static str> {
    match id {
        ID_OPEN_SETTINGS => Some(ID_OPEN_SETTINGS),
        ID_NEW_THREAD => Some(ID_NEW_THREAD),
        ID_OPEN_WORKSPACE => Some(ID_OPEN_WORKSPACE),
        ID_TOGGLE_SIDEBAR => Some(ID_TOGGLE_SIDEBAR),
        ID_ZOOM_IN => Some(ID_ZOOM_IN),
        ID_ZOOM_OUT => Some(ID_ZOOM_OUT),
        ID_ZOOM_RESET => Some(ID_ZOOM_RESET),
        ID_STOP_TURN => Some(ID_STOP_TURN),
        ID_DETAIL_TAB_SUBAGENTS => Some(ID_DETAIL_TAB_SUBAGENTS),
        ID_DETAIL_TAB_DIFF => Some(ID_DETAIL_TAB_DIFF),
        ID_DETAIL_TAB_PROCESSES => Some(ID_DETAIL_TAB_PROCESSES),
        _ => None,
    }
}

/// Build the macOS application menu bar while preserving all standard items.
pub fn build_macos_menu<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<Menu<R>> {
    let pkg_name = app.package_info().name.clone();

    let settings = MenuItem::with_id(app, ID_OPEN_SETTINGS, "Settings...", true, Some("CmdOrCtrl+,"))?;
    let app_submenu = Submenu::with_items(
        app,
        pkg_name,
        true,
        &[
            &PredefinedMenuItem::about(app, None, None)?,
            &PredefinedMenuItem::separator(app)?,
            &settings,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::services(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::show_all(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, None)?,
        ],
    )?;

    let new_thread = MenuItem::with_id(app, ID_NEW_THREAD, "New Thread", true, Some("CmdOrCtrl+N"))?;
    let open_workspace = MenuItem::with_id(
        app,
        ID_OPEN_WORKSPACE,
        "Open Workspace...",
        true,
        Some("CmdOrCtrl+Shift+N"),
    )?;
    let file_submenu = Submenu::with_items(
        app,
        "File",
        true,
        &[
            &new_thread,
            &open_workspace,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;

    let edit_submenu = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;

    let toggle_sidebar = MenuItem::with_id(
        app,
        ID_TOGGLE_SIDEBAR,
        "Toggle Sidebar",
        true,
        Some("CmdOrCtrl+B"),
    )?;
    let zoom_in = MenuItem::with_id(app, ID_ZOOM_IN, "Zoom In", true, Some("CmdOrCtrl+="))?;
    let zoom_out = MenuItem::with_id(app, ID_ZOOM_OUT, "Zoom Out", true, Some("CmdOrCtrl+-"))?;
    let zoom_reset = MenuItem::with_id(app, ID_ZOOM_RESET, "Actual Size", true, Some("CmdOrCtrl+0"))?;
    let tab_subagents = MenuItem::with_id(
        app,
        ID_DETAIL_TAB_SUBAGENTS,
        "Subagents Panel",
        true,
        Some("CmdOrCtrl+1"),
    )?;
    let tab_diff = MenuItem::with_id(
        app,
        ID_DETAIL_TAB_DIFF,
        "Git Diff Panel",
        true,
        Some("CmdOrCtrl+2"),
    )?;
    let tab_processes = MenuItem::with_id(
        app,
        ID_DETAIL_TAB_PROCESSES,
        "Processes Panel",
        true,
        Some("CmdOrCtrl+3"),
    )?;
    let view_submenu = Submenu::with_items(
        app,
        "View",
        true,
        &[
            &toggle_sidebar,
            &PredefinedMenuItem::separator(app)?,
            &zoom_in,
            &zoom_out,
            &zoom_reset,
            &PredefinedMenuItem::separator(app)?,
            &tab_subagents,
            &tab_diff,
            &tab_processes,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::fullscreen(app, None)?,
        ],
    )?;

    let stop_turn = MenuItem::with_id(app, ID_STOP_TURN, "Stop Turn", true, Some("CmdOrCtrl+."))?;
    let session_submenu = Submenu::with_items(app, "Session", true, &[&stop_turn])?;

    let window_submenu = Submenu::with_items(
        app,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;

    Menu::with_items(
        app,
        &[
            &app_submenu,
            &file_submenu,
            &edit_submenu,
            &view_submenu,
            &session_submenu,
            &window_submenu,
        ],
    )
}

/// Forward a custom menu item click to the `main` webview window.
pub fn handle_menu_event<R: tauri::Runtime>(app: &tauri::AppHandle<R>, menu_id: &str) {
    let Some(action) = action_for_menu_id(menu_id) else {
        return;
    };
    crate::window::reveal_main_window(app);
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        eprintln!("[menu] action {action}: no {MAIN_WINDOW} window");
        return;
    };
    if let Err(err) = window.emit(MENU_ACTION_EVENT, action) {
        eprintln!("[menu] emit {action} failed: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_custom_menu_id_to_matching_frontend_action() {
        let all = [
            ID_OPEN_SETTINGS,
            ID_NEW_THREAD,
            ID_OPEN_WORKSPACE,
            ID_TOGGLE_SIDEBAR,
            ID_ZOOM_IN,
            ID_ZOOM_OUT,
            ID_ZOOM_RESET,
            ID_STOP_TURN,
            ID_DETAIL_TAB_SUBAGENTS,
            ID_DETAIL_TAB_DIFF,
            ID_DETAIL_TAB_PROCESSES,
        ];
        for id in all {
            assert_eq!(action_for_menu_id(id), Some(id));
        }
    }

    #[test]
    fn ignores_unknown_or_predefined_menu_ids() {
        assert_eq!(action_for_menu_id(""), None);
        assert_eq!(action_for_menu_id("quit"), None);
        assert_eq!(action_for_menu_id("about"), None);
    }
}
```

- [ ] **Step 2: Wire `menu` into `desktop/src-tauri/src/lib.rs`**

In `desktop/src-tauri/src/lib.rs`:
1. Add module declaration next to `mod window;`:
```rust
#[cfg(target_os = "macos")]
pub mod menu;
```
2. Inside `.setup(|app| { ... })`, after `bridge::spawn(...)` and `window::fit_main_window(...)`:
```rust
            #[cfg(target_os = "macos")]
            {
                let mac_menu = menu::build_macos_menu(app.handle())?;
                app.set_menu(mac_menu)?;
                app.on_menu_event(|app, event| {
                    menu::handle_menu_event(app, event.id().as_ref());
                });
            }
```

- [ ] **Step 3: Run Rust tests and format check**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml menu`
Expected: PASS (2 tests in `menu::tests` pass, full `desktop` crate compiles cleanly).

- [ ] **Step 4: Commit**

```bash
cargo fmt --manifest-path desktop/src-tauri/Cargo.toml
git add desktop/src-tauri/src/menu.rs desktop/src-tauri/src/lib.rs
git commit -m "feat(desktop): add native macOS menu bar with Command shortcuts"
```

---

### Task 3: Unified Shortcut Dispatcher Hook (`desktop/src/hooks/useAppShortcuts.ts`)

**Files:**
- Create: `desktop/src/hooks/useAppShortcuts.ts`
- Test: `desktop/src/hooks/useAppShortcuts.test.tsx`

**Interfaces:**
- Consumes:
  - `MENU_ACTION_EVENT`, `AppShortcutAction`, `matchShortcutKeydown`, `parseAppShortcutAction`, `stepFontScale` from `../lib/shortcuts`
  - `defaultFontScale`, `type FontScale` from `../lib/fontScale`
  - `type Tab as ThreadDetailTab` from `../components/ThreadDetailPanel`
- Produces:
  - `export interface UseAppShortcutsDeps`
  - `export function useAppShortcuts(deps: UseAppShortcutsDeps): void`

- [ ] **Step 1: Write the failing unit tests**

Create `desktop/src/hooks/useAppShortcuts.test.tsx`:

```tsx
import { act, render } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { useAppShortcuts, type UseAppShortcutsDeps } from "./useAppShortcuts";

function makeDeps(overrides: Partial<UseAppShortcutsDeps> = {}): UseAppShortcutsDeps {
  return {
    isMobile: false,
    blockedByOverlay: false,
    settingsOpen: false,
    currentThreadId: "t1",
    currentWorkspaceCwd: "/proj/a",
    fallbackWorkspaceCwd: "/proj/b",
    turnRunning: false,
    fontScale: "standard",
    onOpenSettings: vi.fn(),
    onNewThread: vi.fn(),
    onOpenWorkspace: vi.fn(),
    onToggleSidebar: vi.fn(),
    onChangeFontScale: vi.fn(),
    onStopTurn: vi.fn(),
    onOpenDetailTab: vi.fn(),
    listenMenuAction: () => () => {},
    ...overrides,
  };
}

function Harness({ deps }: { deps: UseAppShortcutsDeps }) {
  useAppShortcuts(deps);
  return null;
}

describe("useAppShortcuts", () => {
  it("opens settings on Cmd+, and from menu://action", () => {
    let menuEmit: ((payload: unknown) => void) | null = null;
    const deps = makeDeps({
      listenMenuAction: (handler) => {
        menuEmit = handler;
        return () => {
          menuEmit = null;
        };
      },
    });
    render(<Harness deps={deps} />);

    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: ",", metaKey: true, cancelable: true }));
    });
    expect(deps.onOpenSettings).toHaveBeenCalledTimes(1);

    // Same action from the other source within 120ms is deduplicated.
    act(() => {
      menuEmit?.("open-settings");
    });
    expect(deps.onOpenSettings).toHaveBeenCalledTimes(1);
  });

  it("blocks all shortcuts when onboarding or pairing overlay is active", () => {
    const deps = makeDeps({ blockedByOverlay: true });
    render(<Harness deps={deps} />);

    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: ",", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "b", metaKey: true }));
    });
    expect(deps.onOpenSettings).not.toHaveBeenCalled();
    expect(deps.onNewThread).not.toHaveBeenCalled();
    expect(deps.onToggleSidebar).not.toHaveBeenCalled();
  });

  it("resolves workspace cwd for Cmd+N: current -> fallback -> undefined", () => {
    const d1 = makeDeps({ currentWorkspaceCwd: "/active", fallbackWorkspaceCwd: "/recent" });
    const { rerender } = render(<Harness deps={d1} />);
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", metaKey: true }));
    });
    expect(d1.onNewThread).toHaveBeenCalledWith("/active");

    const d2 = makeDeps({ currentWorkspaceCwd: null, fallbackWorkspaceCwd: "/recent" });
    rerender(<Harness deps={d2} />);
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", metaKey: true }));
    });
    expect(d2.onNewThread).toHaveBeenCalledWith("/recent");

    const d3 = makeDeps({ currentWorkspaceCwd: null, fallbackWorkspaceCwd: null });
    rerender(<Harness deps={d3} />);
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", metaKey: true }));
    });
    expect(d3.onNewThread).toHaveBeenCalledWith(undefined);
  });

  it("handles Cmd+Shift+N, Cmd+B, zoom shortcuts, Cmd+., and Cmd+1/2/3", () => {
    const deps = makeDeps({ turnRunning: true, fontScale: "standard" });
    render(<Harness deps={deps} />);

    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "N", metaKey: true, shiftKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "b", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "=", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "-", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: ".", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "1", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "2", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "3", metaKey: true }));
    });

    expect(deps.onOpenWorkspace).toHaveBeenCalledTimes(1);
    expect(deps.onToggleSidebar).toHaveBeenCalledTimes(1);
    expect(deps.onChangeFontScale).toHaveBeenCalledWith("large");
    expect(deps.onChangeFontScale).toHaveBeenCalledWith("small");
    expect(deps.onStopTurn).toHaveBeenCalledTimes(1);
    expect(deps.onOpenDetailTab).toHaveBeenNthCalledWith(1, "subagents");
    expect(deps.onOpenDetailTab).toHaveBeenNthCalledWith(2, "diff");
    expect(deps.onOpenDetailTab).toHaveBeenNthCalledWith(3, "processes");
  });

  it("resets fontScale on Cmd+0 only when not already at default", () => {
    const deps = makeDeps({ fontScale: "large" });
    render(<Harness deps={deps} />);
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "0", metaKey: true }));
    });
    expect(deps.onChangeFontScale).toHaveBeenCalledWith("standard");
  });

  it("suppresses thread/detail/stop shortcuts while settings dialog is open", () => {
    const deps = makeDeps({ settingsOpen: true, turnRunning: true });
    render(<Harness deps={deps} />);
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: ".", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "2", metaKey: true }));
    });
    expect(deps.onNewThread).not.toHaveBeenCalled();
    expect(deps.onStopTurn).not.toHaveBeenCalled();
    expect(deps.onOpenDetailTab).not.toHaveBeenCalled();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/useAppShortcuts.test.tsx`
Expected: FAIL because `useAppShortcuts.ts` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/hooks/useAppShortcuts.ts`**

```ts
import { useEffect, useRef } from "react";
import type { Tab as ThreadDetailTab } from "../components/ThreadDetailPanel";
import { defaultFontScale, type FontScale } from "../lib/fontScale";
import {
  MENU_ACTION_EVENT,
  matchShortcutKeydown,
  parseAppShortcutAction,
  stepFontScale,
  type AppShortcutAction,
} from "../lib/shortcuts";

export type MenuActionSubscriber = (
  handler: (payload: unknown) => void,
) => (() => void) | Promise<() => void>;

export interface UseAppShortcutsDeps {
  isMobile: boolean;
  /** True when onboarding wizard or pairing/repairing full-screen gate is shown. */
  blockedByOverlay: boolean;
  settingsOpen: boolean;
  currentThreadId: string | null;
  currentWorkspaceCwd: string | null;
  fallbackWorkspaceCwd: string | null;
  turnRunning: boolean;
  fontScale: FontScale;
  onOpenSettings: () => void;
  onNewThread: (cwd?: string) => void;
  onOpenWorkspace: () => void;
  onToggleSidebar: () => void;
  onChangeFontScale: (next: FontScale) => void;
  onStopTurn: () => void;
  onOpenDetailTab: (tab: ThreadDetailTab) => void;
  /** Test seam for subscribing to `menu://action`; defaults to `@tauri-apps/api/event`. */
  listenMenuAction?: MenuActionSubscriber;
}

const CROSS_SOURCE_DEDUP_MS = 120;

async function defaultListenMenuAction(
  handler: (payload: unknown) => void,
): Promise<() => void> {
  try {
    const { listen } = await import("@tauri-apps/api/event");
    return await listen<unknown>(MENU_ACTION_EVENT, (event) => {
      handler(event.payload);
    });
  } catch {
    // Browser / non-Tauri runtime: fall back to DOM keydown only.
    return () => {};
  }
}

export function useAppShortcuts(deps: UseAppShortcutsDeps): void {
  const depsRef = useRef(deps);
  depsRef.current = deps;

  useEffect(() => {
    let last: { action: AppShortcutAction; source: "keyboard" | "menu"; at: number } | null = null;

    const dispatch = (action: AppShortcutAction, source: "keyboard" | "menu"): boolean => {
      const now = Date.now();
      if (
        last &&
        last.action === action &&
        last.source !== source &&
        now - last.at < CROSS_SOURCE_DEDUP_MS
      ) {
        return true;
      }
      last = { action, source, at: now };

      const d = depsRef.current;
      if (d.blockedByOverlay) return false;

      switch (action) {
        case "open-settings":
          d.onOpenSettings();
          return true;
        case "new-thread":
          if (d.settingsOpen) return false;
          d.onNewThread(d.currentWorkspaceCwd ?? d.fallbackWorkspaceCwd ?? undefined);
          return true;
        case "open-workspace":
          if (d.settingsOpen) return false;
          d.onOpenWorkspace();
          return true;
        case "toggle-sidebar":
          if (d.isMobile) return false;
          d.onToggleSidebar();
          return true;
        case "zoom-in": {
          const next = stepFontScale(d.fontScale, "in");
          if (next !== d.fontScale) d.onChangeFontScale(next);
          return true;
        }
        case "zoom-out": {
          const next = stepFontScale(d.fontScale, "out");
          if (next !== d.fontScale) d.onChangeFontScale(next);
          return true;
        }
        case "zoom-reset": {
          const target = defaultFontScale(d.isMobile);
          if (target !== d.fontScale) d.onChangeFontScale(target);
          return true;
        }
        case "stop-turn":
          if (d.settingsOpen || !d.currentThreadId || !d.turnRunning) return false;
          d.onStopTurn();
          return true;
        case "detail-tab-subagents":
          if (d.isMobile || d.settingsOpen || !d.currentThreadId) return false;
          d.onOpenDetailTab("subagents");
          return true;
        case "detail-tab-diff":
          if (d.isMobile || d.settingsOpen || !d.currentThreadId) return false;
          d.onOpenDetailTab("diff");
          return true;
        case "detail-tab-processes":
          if (d.isMobile || d.settingsOpen || !d.currentThreadId) return false;
          d.onOpenDetailTab("processes");
          return true;
      }
    };

    const onKeyDown = (e: KeyboardEvent) => {
      const action = matchShortcutKeydown(e);
      if (!action) return;
      if (dispatch(action, "keyboard")) {
        e.preventDefault();
      }
    };

    document.addEventListener("keydown", onKeyDown);

    let cancelled = false;
    let unlisten: (() => void) | null = null;
    const subscribe = depsRef.current.listenMenuAction ?? defaultListenMenuAction;
    Promise.resolve(
      subscribe((payload) => {
        const action = parseAppShortcutAction(payload);
        if (action) dispatch(action, "menu");
      }),
    ).then((fn) => {
      if (cancelled) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    return () => {
      cancelled = true;
      document.removeEventListener("keydown", onKeyDown);
      unlisten?.();
    };
  }, []);
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/hooks/useAppShortcuts.test.tsx`
Expected: PASS (all 6 tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useAppShortcuts.ts desktop/src/hooks/useAppShortcuts.test.tsx
git commit -m "feat(desktop): add useAppShortcuts unified shortcut dispatcher"
```

---

### Task 4: Desktop Sidebar Collapse State, Topbar Expand Button & i18n

**Files:**
- Modify: `desktop/src/hooks/useSessionState.ts`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/lib/i18n/types.ts` (only if keys are explicitly enumerated; check first)

**Interfaces:**
- Consumes: `readSidebarCollapsed`, `writeSidebarCollapsed` from `../lib/shortcuts`
- Produces:
  - `sess.sidebarCollapsed: boolean`
  - `sess.toggleSidebarCollapsed: () => void`
  - `[data-sidebar-expand]` button in `MainLayout.tsx` when `!isMobile && sess.sidebarCollapsed`

- [ ] **Step 1: Add i18n keys in `zh/shell.ts` and `en/shell.ts`**

In `desktop/src/lib/i18n/messages/zh/shell.ts` (right next to `app.aria.detailPanelToggle`):
```ts
  "app.aria.sidebarExpand": "展开侧边栏",
  "app.sidebar.expand": "展开侧边栏 (⌘B)",
```
In `desktop/src/lib/i18n/messages/en/shell.ts` (right next to `app.aria.detailPanelToggle`):
```ts
  "app.aria.sidebarExpand": "Expand sidebar",
  "app.sidebar.expand": "Expand sidebar (⌘B)",
```

- [ ] **Step 2: Add `sidebarCollapsed` and `toggleSidebarCollapsed` to `desktop/src/hooks/useSessionState.ts`**

In `useSessionState.ts`:
- Import `readSidebarCollapsed`, `writeSidebarCollapsed` from `../lib/shortcuts`.
- Add state:
```ts
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(() => readSidebarCollapsed());
  const toggleSidebarCollapsed = useCallback(() => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      writeSidebarCollapsed(next);
      return next;
    });
  }, []);
```
- Expose `sidebarCollapsed` and `toggleSidebarCollapsed` in the returned object.

- [ ] **Step 3: Update `desktop/src/components/MainLayout.tsx` for collapsed desktop sidebar**

1. Around the left sidebar wrapper (`MainLayout.tsx:751-792`): render the `<div className=...><WorkspaceActionsProvider>...<ThreadSidebar .../></WorkspaceActionsProvider></div>` block only when `isMobile || !sess.sidebarCollapsed`.
2. In `[data-main-topbar]` (`MainLayout.tsx:803-809`):
   - Change container class to:
     ```tsx
     className={`app-titlebar relative flex h-9 shrink-0 items-center ${
       !isMobile && sess.sidebarCollapsed ? "justify-between pl-[76px] pr-3" : "justify-end px-3"
     }`}
     ```
   - Render the expand button on the left when `!isMobile && sess.sidebarCollapsed`:
     ```tsx
     {!isMobile && sess.sidebarCollapsed && (
       <button
         type="button"
         data-sidebar-expand=""
         aria-label={tr("app.aria.sidebarExpand")}
         title={tr("app.sidebar.expand")}
         onClick={sess.toggleSidebarCollapsed}
         className="flex items-center rounded p-1 text-fg-muted hover:bg-raised/50 hover:text-fg"
       >
         <svg viewBox="0 0 16 16" className="size-4" fill="currentColor" aria-hidden="true">
           <path d="M1.5 3.5h13v9h-13v-9Zm1.2 1.2v6.6h3.1V4.7H2.7Zm4.3 0v6.6h6.3V4.7H7Z" />
         </svg>
       </button>
     )}
     ```

- [ ] **Step 4: Run i18n coverage & existing layout tests**

Run: `cd desktop && npx vitest run src/lib/i18n/i18nCoverage.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useSessionState.ts desktop/src/components/MainLayout.tsx desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): support collapsing desktop sidebar with topbar expand button"
```

---

### Task 5: Wire `useAppShortcuts` into `App.tsx` + End-to-End Integration Tests

**Files:**
- Modify: `desktop/src/App.tsx`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `useAppShortcuts` from `./hooks/useAppShortcuts`
- Produces: Complete end-to-end wiring for all 11 shortcuts and `menu://action` in `App`.

- [ ] **Step 1: Wire `useAppShortcuts` in `desktop/src/App.tsx`**

In `App.tsx`, import `useAppShortcuts` and invoke it after `prefs`, `sess`, `composer`, `mutations` (`onNew`, `onBrowse`), and `changeDetailTab` are initialized:

```ts
  const activeThreadMeta = useMemo(() => {
    if (!sess.currentId) return null;
    const pinnedHit = sess.pinned.find((t) => t.thread_id === sess.currentId);
    if (pinnedHit) return pinnedHit;
    for (const g of sess.groups) {
      const hit = g.threads.find((t) => t.thread_id === sess.currentId);
      if (hit) return hit;
    }
    return null;
  }, [sess.currentId, sess.pinned, sess.groups]);

  useAppShortcuts({
    isMobile,
    blockedByOverlay: prefs.onboarding.needed || needsPairing || prefs.repairing,
    settingsOpen: prefs.settingsOpen,
    currentThreadId: sess.currentId,
    currentWorkspaceCwd: activeThreadMeta?.cwd ?? null,
    fallbackWorkspaceCwd: sess.workspaces[0]?.path ?? null,
    turnRunning: Boolean(
      activeSide === null ? current?.turnActive : sideTurnActive,
    ),
    fontScale: prefs.fontScale,
    onOpenSettings: () => prefs.setSettingsOpen(true),
    onNewThread: (cwd) => void onNew(cwd),
    onOpenWorkspace: () => void onBrowse(),
    onToggleSidebar: sess.toggleSidebarCollapsed,
    onChangeFontScale: prefs.changeFontScale,
    onStopTurn: () => composer.stopTurn(),
    onOpenDetailTab: (tab) => {
      if (!sess.panelOpen) {
        sess.setPanelOpen(true);
        if (sess.currentId) {
          void diff.loadThreadDiff(sess.currentId, diff.diffBase);
        }
      }
      changeDetailTab(tab);
    },
  });
```

Note: Check the exact local variable names for `needsPairing`, `sideTurnActive`, and `composer.stopTurn` in `App.tsx` during implementation and align them directly (do not introduce duplicate state).

- [ ] **Step 2: Add integration tests in `desktop/src/App.test.tsx`**

Append a focused `describe("App macOS Command shortcuts", ...)` block to `desktop/src/App.test.tsx` testing:
1. Pressing `Cmd + ,` opens the Settings dialog (`[data-settings-backdrop]`), and emitting `menu://action` with `"open-settings"` via the mocked `@tauri-apps/api/event` listener also opens it.
2. Pressing `Cmd + B` hides the desktop sidebar and reveals `[data-sidebar-expand]`; clicking `[data-sidebar-expand]` or pressing `Cmd + B` again restores the sidebar.
3. Pressing `Cmd + =`, `Cmd + -`, and `Cmd + 0` sends `ui/settings/write` with the stepped desktop `font_scale`.
4. Pressing `Cmd + 2` on a selected thread opens the right detail panel and activates the Git Diff tab.
5. Pressing `Cmd + .` while a turn is active sends `turn/interrupt`.

- [ ] **Step 3: Run frontend tests, build, and Rust checks**

Run:
```bash
cd desktop && npm test && npm run build
cargo test --manifest-path desktop/src-tauri/Cargo.toml
```
Expected: All Vitest suites pass, Vite production build succeeds, Cargo tests pass.

- [ ] **Step 4: Commit**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): wire macOS Command shortcuts and menu actions in App"
```

---

### Task 6: Final Verification & Project Progress Sync

**Files:**
- Modify: `docs/project-management/` (update desktop module progress entry if tracked there)

- [ ] **Step 1: Run full CI verification**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: All CI gates pass.

- [ ] **Step 2: Commit any doc/progress sync if needed**

If `docs/project-management/` was updated:
```bash
git add docs/project-management/
git commit -m "docs: record macOS Command shortcuts completion"
```
