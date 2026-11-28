# macOS Notch Dynamic Island Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Redesign the desktop Dynamic Island so it sits above the macOS menu bar at `y = 0` wrapping the physical camera notch with pure-black styling, compact left/right wings by default, and smooth hover/event-triggered downward expansion (with seamless top-centered pill fallback on non-notch displays).

**Architecture:** The Tauri Rust layer (`island_macos.rs` + `island.rs`) elevates the island `NSWindow` above `NSMainMenuWindowLevel`, queries exact physical notch geometry from `NSScreen`, positions the window at `y = 0` centered horizontally, and pushes `ScreenNotchInfo` to the island WebView. The React frontend drives a pure-logic state machine (`stateMachine.ts` + `notch.ts`) that coordinates compact/expanded rendering, pure-black theme lock, and staggered window resizing (expand window before CSS transition; shrink window after collapse CSS transition + 260ms fallback timer).

**Tech Stack:** Rust, Tauri v2, `objc2` / `objc2-app-kit` / `objc2-foundation` (macOS only), React 19, TypeScript, Tailwind CSS v4, Vitest, headless Chrome CDP screenshot harness.

## Global Constraints

- Spec source of truth: `docs/superpowers/specs/2026-11-29-macos-notch-dynamic-island-design.md`.
- Never commit directly to `main`; all work happens in a worktree on a dedicated branch.
- Pure-black island appearance (`#000000` background, high-contrast light foreground); ignore main-window light theme, keep `data-font-scale` sync.
- Empty `IslandModel` must immediately hide the window (`0x0` resize / hide) and cancel all timers.
- Expanded body width stays `472px` (`ISLAND_BODY_WIDTH_PX`), plus two `10px` concave SVG ears (`ISLAND_EAR_WIDTH_PX`), giving `492px` expanded window width (`ISLAND_EXPANDED_WIDTH_PX`).
- Compact dimensions: on notch displays, height = `max(32, round(notchHeight))`, body width = `round(notchWidth) + 2 * 84`, total width = body + 20; on non-notch displays, height = `32`, body width = `200`, total width = `220`.
- Hover leave debounce: `250ms`; auto-peek on newly added `awaiting` or `finished` items: `4000ms`; collapse transition fallback timer: `260ms`.
- Every new Tauri command must be added to `desktop/src-tauri/src/lib.rs`, `desktop/src-tauri/build.rs` (`APP_COMMANDS`), `desktop/src-tauri/capabilities/default.json`, and `desktop/src-tauri/capabilities/dynamic-island.json` so `app_command_capability` tests stay green.
- Use `objc2 = "0.6"`, `objc2-app-kit = { version = "0.3", features = ["NSWindow", "NSScreen", "NSGeometry"] }`, `objc2-foundation = { version = "0.3", features = ["NSGeometry", "MainThreadMarker"] }` (matching existing `Cargo.lock` versions `0.6.4` / `0.3.2` — no new crates introduced).
- Commit messages follow conventional commits without `Co-Authored-By` lines.

---

### Task 1: macOS Notch Geometry & NSWindow Elevation Module (`island_macos.rs`)

**Files:**
- Modify: `desktop/src-tauri/Cargo.toml`
- Create: `desktop/src-tauri/src/island_macos.rs`
- Modify: `desktop/src-tauri/src/lib.rs` (declare `mod island_macos;`)

**Interfaces:**
- Consumes: Tauri `WebviewWindow<R>`, macOS AppKit `NSWindow` / `NSScreen`.
- Produces:
  - `pub struct ScreenNotchInfo { pub has_notch: bool, pub notch_width: f64, pub notch_height: f64, pub screen_width: f64 }` (camelCase serde: `hasNotch`, `notchWidth`, `notchHeight`, `screenWidth`)
  - `pub fn compute_notch_info(frame_width: f64, safe_top: f64, left_aux_width: f64, right_aux_width: f64) -> ScreenNotchInfo`
  - `pub fn query_primary_notch_info() -> Option<ScreenNotchInfo>`
  - `pub fn configure_notch_window<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>)`

- [ ] **Step 1: Add macOS `objc2` dependencies to `desktop/src-tauri/Cargo.toml`**

Add under `[dependencies]` (before `[dev-dependencies]`):

```toml
[target.'cfg(target_os = "macos")'.dependencies]
objc2 = "0.6"
objc2-app-kit = { version = "0.3", features = ["NSWindow", "NSScreen"] }
objc2-foundation = { version = "0.3", features = ["NSGeometry", "objc2-core-foundation"] }
```

- [ ] **Step 2: Create `desktop/src-tauri/src/island_macos.rs` with unit tests for `compute_notch_info`**

Write `desktop/src-tauri/src/island_macos.rs`:

```rust
//! macOS 物理刘海探测与 NSWindow 菜单栏层级配置。
//!
//! 几何换算抽成纯函数 `compute_notch_info`，不依赖 AppKit 对象，在任意平台
//! 均可单测。真实的 `NSScreen` / `NSWindow` 调用全部隔离在 `#[cfg(target_os = "macos")]`。

use serde::{Deserialize, Serialize};

/// 主显示器的物理刘海几何（全部为逻辑像素 pt）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScreenNotchInfo {
    #[serde(rename = "hasNotch")]
    pub has_notch: bool,
    #[serde(rename = "notchWidth")]
    pub notch_width: f64,
    #[serde(rename = "notchHeight")]
    pub notch_height: f64,
    #[serde(rename = "screenWidth")]
    pub screen_width: f64,
}

impl Default for ScreenNotchInfo {
    fn default() -> Self {
        Self {
            has_notch: false,
            notch_width: 0.0,
            notch_height: 0.0,
            screen_width: 0.0,
        }
    }
}

/// 从主屏 frame 宽度、顶部安全区高度及左右辅助顶栏宽度推导物理刘海尺寸。
pub fn compute_notch_info(
    frame_width: f64,
    safe_top: f64,
    left_aux_width: f64,
    right_aux_width: f64,
) -> ScreenNotchInfo {
    let screen_width = if frame_width.is_finite() && frame_width > 0.0 {
        frame_width
    } else {
        0.0
    };
    let aux_sum = left_aux_width + right_aux_width;
    let valid_notch = screen_width > 0.0
        && safe_top.is_finite()
        && safe_top > 0.0
        && left_aux_width.is_finite()
        && left_aux_width > 0.0
        && right_aux_width.is_finite()
        && right_aux_width > 0.0
        && aux_sum < screen_width;

    if valid_notch {
        ScreenNotchInfo {
            has_notch: true,
            notch_width: (screen_width - aux_sum).max(0.0),
            notch_height: safe_top,
            screen_width,
        }
    } else {
        ScreenNotchInfo {
            has_notch: false,
            notch_width: 0.0,
            notch_height: 0.0,
            screen_width,
        }
    }
}

/// 读取主显示器物理刘海几何。非 macOS 平台返回 `None`，由调用方回退到 monitor 尺寸。
#[cfg(target_os = "macos")]
pub fn query_primary_notch_info() -> Option<ScreenNotchInfo> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;

    let mtm = MainThreadMarker::new()?;
    let screens = NSScreen::screens(mtm);
    let primary = screens.firstObject()?;
    let frame = primary.frame();
    let insets = primary.safeAreaInsets();
    let left_aux = primary.auxiliaryTopLeftArea();
    let right_aux = primary.auxiliaryTopRightArea();

    Some(compute_notch_info(
        frame.size.width,
        insets.top,
        left_aux.size.width,
        right_aux.size.width,
    ))
}

#[cfg(not(target_os = "macos"))]
pub fn query_primary_notch_info() -> Option<ScreenNotchInfo> {
    None
}

/// 将灵动岛窗口提升至菜单栏之上并配置多 Space / 全屏辅助集合行为。
#[cfg(target_os = "macos")]
pub fn configure_notch_window<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    use objc2_app_kit::{NSMainMenuWindowLevel, NSWindow, NSWindowCollectionBehavior};

    let Ok(ns_window_ptr) = window.ns_window() else {
        return;
    };
    if ns_window_ptr.is_null() {
        return;
    }
    // SAFETY: Tauri 保证 `ns_window()` 返回有效的 `NSWindow` 指针，且 `ensure_window`
    // 在主线程/窗口创建路径中调用；只配置 level 与 collectionBehavior，不转移所有权。
    let ns_window = unsafe { &*(ns_window_ptr as *const NSWindow) };
    ns_window.setLevel(NSMainMenuWindowLevel + 3);
    ns_window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
}

#[cfg(not(target_os = "macos"))]
pub fn configure_notch_window<R: tauri::Runtime>(_window: &tauri::WebviewWindow<R>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_notch_for_macbook_pro_14() {
        // 典型 14" MacBook Pro 逻辑分辨率 1512x982，刘海宽 180、高 38
        let info = compute_notch_info(1512.0, 38.0, 666.0, 666.0);
        assert!(info.has_notch);
        assert_eq!(info.notch_width, 180.0);
        assert_eq!(info.notch_height, 38.0);
        assert_eq!(info.screen_width, 1512.0);
    }

    #[test]
    fn computes_notch_for_macbook_pro_16() {
        // 典型 16" MacBook Pro 逻辑分辨率 1728x1117，刘海宽 200、高 38
        let info = compute_notch_info(1728.0, 38.0, 764.0, 764.0);
        assert!(info.has_notch);
        assert_eq!(info.notch_width, 200.0);
        assert_eq!(info.notch_height, 38.0);
        assert_eq!(info.screen_width, 1728.0);
    }

    #[test]
    fn returns_no_notch_for_external_display() {
        let info = compute_notch_info(2560.0, 0.0, 0.0, 0.0);
        assert!(!info.has_notch);
        assert_eq!(info.notch_width, 0.0);
        assert_eq!(info.notch_height, 0.0);
        assert_eq!(info.screen_width, 2560.0);
    }

    #[test]
    fn returns_no_notch_when_aux_areas_exceed_screen_width() {
        let info = compute_notch_info(1440.0, 32.0, 800.0, 800.0);
        assert!(!info.has_notch);
        assert_eq!(info.notch_width, 0.0);
        assert_eq!(info.notch_height, 0.0);
    }

    #[test]
    fn handles_non_finite_or_zero_inputs_safely() {
        let info = compute_notch_info(f64::NAN, 32.0, 500.0, 500.0);
        assert!(!info.has_notch);
        assert_eq!(info.screen_width, 0.0);
    }
}
```

- [ ] **Step 3: Declare `pub mod island_macos;` in `desktop/src-tauri/src/lib.rs`**

Add under `#[cfg(desktop)] pub mod island;`:

```rust
#[cfg(desktop)]
pub mod island_macos;
```

- [ ] **Step 4: Run Rust tests for `island_macos`**

Run: `cd desktop/src-tauri && cargo test island_macos`
Expected: 5 tests pass (`computes_notch_for_macbook_pro_14`, `computes_notch_for_macbook_pro_16`, `returns_no_notch_for_external_display`, `returns_no_notch_when_aux_areas_exceed_screen_width`, `handles_non_finite_or_zero_inputs_safely`).

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/Cargo.toml desktop/src-tauri/src/island_macos.rs desktop/src-tauri/src/lib.rs
git commit -m "feat(desktop): add macOS notch geometry probe and menu-bar window elevation"
```

---

### Task 2: Wire Notch Positioning, `island_screen_info` Command & Screen Change Push in `island.rs`

**Files:**
- Modify: `desktop/src-tauri/src/island.rs`
- Modify: `desktop/src-tauri/src/lib.rs`
- Modify: `desktop/src-tauri/build.rs`
- Modify: `desktop/src-tauri/capabilities/default.json`
- Modify: `desktop/src-tauri/capabilities/dynamic-island.json`

**Interfaces:**
- Consumes: `crate::island_macos::{ScreenNotchInfo, configure_notch_window, query_primary_notch_info}`
- Produces:
  - `pub fn position_for_notch(screen_width: f64, window_width: f64) -> (f64, f64)`
  - `pub struct IslandScreenSnapshot(std::sync::Mutex<ScreenNotchInfo>)`
  - `#[tauri::command] pub fn island_screen_info<R: tauri::Runtime>(webview: tauri::WebviewWindow<R>) -> Result<ScreenNotchInfo, String>`
  - Event `"island://screen"` carrying `ScreenNotchInfo` pushed to `ISLAND_WINDOW` whenever detected screen geometry changes.

- [ ] **Step 1: Add unit tests in `desktop/src-tauri/src/island.rs` for `position_for_notch` and `IslandScreenSnapshot`**

In `desktop/src-tauri/src/island.rs` inside `mod tests`, add:

```rust
    #[test]
    fn position_for_notch_centers_at_top_edge() {
        let (x, y) = position_for_notch(1512.0, 368.0);
        assert_eq!(x, 572.0);
        assert_eq!(y, 0.0);
    }

    #[test]
    fn position_for_notch_clamps_negative_x_on_narrow_screen() {
        let (x, y) = position_for_notch(400.0, 492.0);
        assert_eq!(x, 0.0);
        assert_eq!(y, 0.0);
    }

    #[test]
    fn screen_snapshot_reports_changes_only_when_different() {
        let snap = IslandScreenSnapshot::new();
        let notch = crate::island_macos::ScreenNotchInfo {
            has_notch: true,
            notch_width: 180.0,
            notch_height: 38.0,
            screen_width: 1512.0,
        };
        assert!(snap.update_if_changed(notch));
        assert!(!snap.update_if_changed(notch));
        assert_eq!(snap.current(), notch);
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop/src-tauri && cargo test position_for_notch`
Expected: FAIL (unresolved `position_for_notch` / `IslandScreenSnapshot`).

- [ ] **Step 3: Implement `position_for_notch`, `IslandScreenSnapshot`, `resolve_screen_info`, `sync_screen_info`, `island_screen_info`, and update `ensure_window` / `show_model` / `island_resize`**

In `desktop/src-tauri/src/island.rs`:
1. Replace `TOP_MARGIN`, `INITIAL_WIDTH`, `INITIAL_HEIGHT`, `centered_at_top`:
   - `const INITIAL_WIDTH: f64 = 220.0;`
   - `const INITIAL_HEIGHT: f64 = 32.0;`
   - `pub fn position_for_notch(screen_width: f64, window_width: f64) -> (f64, f64)` returning `(((screen_width - window_width) / 2.0).max(0.0), 0.0)`.
   - Keep `centered_at_top` delegating to `position_for_notch(screen_width, island_width)` if any existing test calls it, or update existing `centered_at_top` tests in `island.rs` to assert `y == 0.0`.
2. Add `IslandScreenSnapshot`:

```rust
/// 最近一次探测到的主屏刘海几何，用于在屏幕变化（外接屏插拔/切主屏）时推送。
pub struct IslandScreenSnapshot(std::sync::Mutex<crate::island_macos::ScreenNotchInfo>);

impl IslandScreenSnapshot {
    pub fn new() -> Self {
        Self(std::sync::Mutex::new(
            crate::island_macos::ScreenNotchInfo::default(),
        ))
    }

    pub fn current(&self) -> crate::island_macos::ScreenNotchInfo {
        self.0.lock().map(|g| *g).unwrap_or_default()
    }

    pub fn update_if_changed(&self, next: crate::island_macos::ScreenNotchInfo) -> bool {
        let Ok(mut guard) = self.0.lock() else {
            return false;
        };
        if *guard == next {
            return false;
        }
        *guard = next;
        true
    }
}

impl Default for IslandScreenSnapshot {
    fn default() -> Self {
        Self::new()
    }
}
```

3. Add helper `resolve_screen_info` and `sync_screen_info`:

```rust
fn resolve_screen_info<R: tauri::Runtime>(
    window: &tauri::WebviewWindow<R>,
) -> crate::island_macos::ScreenNotchInfo {
    if let Some(info) = crate::island_macos::query_primary_notch_info() {
        return info;
    }
    let screen_width = window
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| f64::from(m.size().width) / m.scale_factor())
        .unwrap_or(0.0);
    crate::island_macos::ScreenNotchInfo {
        has_notch: false,
        notch_width: 0.0,
        notch_height: 0.0,
        screen_width,
    }
}

fn sync_screen_info<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    window: &tauri::WebviewWindow<R>,
) -> crate::island_macos::ScreenNotchInfo {
    use tauri::{Emitter, EventTarget, Manager};

    let info = resolve_screen_info(window);
    let changed = app
        .try_state::<IslandScreenSnapshot>()
        .map(|snap| snap.update_if_changed(info))
        .unwrap_or(false);
    if changed {
        let _ = app.emit_to(
            EventTarget::AnyLabel {
                label: ISLAND_WINDOW.to_string(),
            },
            "island://screen",
            info,
        );
    }
    info
}
```

4. In `ensure_window`:
   - After `.build()?`, call `crate::island_macos::configure_notch_window(&window);`
   - Use `let info = sync_screen_info(app, &window);`
   - If `info.screen_width > 0.0`, position with `position_for_notch(info.screen_width, INITIAL_WIDTH)`.
5. In `show_model`: call `sync_screen_info(app, window);` before `window.show()?`.
6. In `island_resize`:
   - After `window.show()`, call `let info = sync_screen_info(&app, &window);`
   - If `info.screen_width > 0.0`, compute `(x, y) = position_for_notch(info.screen_width, width)` and `window.set_position(tauri::LogicalPosition::new(x, y))`.
7. Add command `island_screen_info`:

```rust
#[tauri::command]
pub fn island_screen_info<R: tauri::Runtime>(
    webview: tauri::WebviewWindow<R>,
) -> Result<crate::island_macos::ScreenNotchInfo, String> {
    require_caller(&webview, ISLAND_WINDOW)?;
    let app = webview.app_handle().clone();
    Ok(sync_screen_info(&app, &webview))
}
```

- [ ] **Step 4: Register `IslandScreenSnapshot` and `island_screen_info` in `lib.rs`, `build.rs`, and capabilities**

1. `desktop/src-tauri/src/lib.rs`:
   - `.manage(island::IslandScreenSnapshot::new())` right after `.manage(island::IslandSnapshot::new())`
   - Add `island::island_screen_info` to `tauri::generate_handler![...]`
2. `desktop/src-tauri/build.rs`:
   - Add `"island_screen_info",` to `APP_COMMANDS`
3. `desktop/src-tauri/capabilities/default.json`:
   - Add `"allow-island-screen-info"` to `"permissions"`
4. `desktop/src-tauri/capabilities/dynamic-island.json`:
   - Add `"allow-island-screen-info"` to `"permissions"`

- [ ] **Step 5: Run Rust tests including `app_command_capability`**

Run: `cd desktop/src-tauri && cargo test island && cargo test --test app_command_capability`
Expected: All `island` and `app_command_capability` tests PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src-tauri/src/island.rs desktop/src-tauri/src/lib.rs desktop/src-tauri/build.rs desktop/src-tauri/capabilities/default.json desktop/src-tauri/capabilities/dynamic-island.json
git commit -m "feat(desktop): position dynamic island at notch top and expose island_screen_info"
```

---

### Task 3: Pure-Black Appearance Lock & Font-Scale-Only Sync

**Files:**
- Modify: `desktop/island.html`
- Modify: `desktop/src/lib/island/appearance.ts`
- Modify: `desktop/src/lib/island/appearance.test.ts`

**Interfaces:**
- Consumes: `FONT_SCALE_STORAGE_KEY`, `parseFontScale` from `../fontScale`
- Produces:
  - `applyCachedAppearance()` — always sets `data-theme="dark"`, applies cached `data-font-scale`
  - `watchAppearance()` — ignores `THEME_STORAGE_KEY`, syncs `FONT_SCALE_STORAGE_KEY` and `key === null`
  - `reconcileAppearance()` — ensures `data-theme="dark"` and reconciles `data-font-scale`

- [ ] **Step 1: Update `desktop/src/lib/island/appearance.test.ts` to assert pure-black dark lock**

Replace theme-following assertions in `desktop/src/lib/island/appearance.test.ts` so they verify:
- `applyCachedAppearance()` sets `data-theme="dark"` even when `localStorage` has `app.theme = "light"`
- `watchAppearance()` keeps `data-theme="dark"` when a `storage` event fires for `app.theme = "light"`, while still following `FONT_SCALE_STORAGE_KEY`
- `reconcileAppearance()` forces `data-theme="dark"` if mutated to `"light"`, and reconciles `data-font-scale`

- [ ] **Step 2: Run Vitest on `appearance.test.ts` to verify failure**

Run: `cd desktop && npx vitest run src/lib/island/appearance.test.ts`
Expected: FAIL because `appearance.ts` currently applies `"light"`.

- [ ] **Step 3: Update `desktop/src/lib/island/appearance.ts` and `desktop/island.html`**

1. In `desktop/src/lib/island/appearance.ts`:
   - `applyCachedAppearance()`: always set `document.documentElement.dataset.theme = "dark"`; read and apply `FONT_SCALE_STORAGE_KEY` as before.
   - `watchAppearance()`: ignore `THEME_STORAGE_KEY` events; on `key === null` call `applyCachedAppearance()`; on `FONT_SCALE_STORAGE_KEY` call `applyFontScaleValue(event.newValue)`.
   - `reconcileAppearance()`: if `document.documentElement.dataset.theme !== "dark"`, set it to `"dark"`; reconcile `FONT_SCALE_STORAGE_KEY` as before.
   - `applyThemeValue()`: always set `document.documentElement.dataset.theme = "dark"`.
2. In `desktop/island.html`:
   - Set `<html lang="en" data-theme="dark">` and remove the inline `<script>` that copied `"light"` from `localStorage`.
   - Remove the fixed `width: 472px;` on `#root` (replace with `display: inline-block;` or `width: fit-content;` so compact and expanded widths are driven by the island container rather than clamping compact mode to 472px).

- [ ] **Step 4: Run Vitest on `appearance.test.ts`**

Run: `cd desktop && npx vitest run src/lib/island/appearance.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/island.html desktop/src/lib/island/appearance.ts desktop/src/lib/island/appearance.test.ts
git commit -m "feat(desktop): lock dynamic island to pure-black dark theme while syncing font scale"
```

---

### Task 4: Notch Geometry & Compact Wings Pure Logic (`notch.ts`)

**Files:**
- Create: `desktop/src/lib/island/notch.ts`
- Create: `desktop/src/lib/island/notch.test.ts`
- Modify: `desktop/src/lib/island/model.ts` (keep `ISLAND_WIDTH_PX = 472` exported for compatibility and document relation to `ISLAND_BODY_WIDTH_PX`)

**Interfaces:**
- Consumes: `IslandModel` from `./model`
- Produces (from `desktop/src/lib/island/notch.ts`):
  - `export interface ScreenNotchInfo { hasNotch: boolean; notchWidth: number; notchHeight: number; screenWidth: number; }`
  - `export const DEFAULT_SCREEN_NOTCH: ScreenNotchInfo`
  - `export const ISLAND_EAR_WIDTH_PX = 10`
  - `export const ISLAND_BODY_WIDTH_PX = 472`
  - `export const ISLAND_EXPANDED_WIDTH_PX = 492`
  - `export const COMPACT_WING_WIDTH_PX = 84`
  - `export const COMPACT_NO_NOTCH_BODY_WIDTH_PX = 200`
  - `export const COMPACT_MIN_HEIGHT_PX = 32`
  - `export interface CompactSize { bodyWidth: number; totalWidth: number; height: number; notchSpacerWidth: number; }`
  - `export function computeCompactSize(screen: ScreenNotchInfo): CompactSize`
  - `export function computeExpandedHeaderHeight(screen: ScreenNotchInfo): number`
  - `export type WingTone = "neutral" | "warning" | "danger" | "success"`
  - `export interface CompactWingContent { kind: "spinner" | "icon"; icon?: string; label?: string; tone: WingTone; }`
  - `export interface CompactWings { left: CompactWingContent; right: CompactWingContent; ariaLabel: string; }`
  - `export function buildCompactWings(model: IslandModel): CompactWings | null`

- [ ] **Step 1: Write `desktop/src/lib/island/notch.test.ts`**

```ts
import { describe, expect, it } from "vitest";
import {
  buildCompactWings,
  computeCompactSize,
  computeExpandedHeaderHeight,
  DEFAULT_SCREEN_NOTCH,
  type ScreenNotchInfo,
} from "./notch";
import type { IslandModel } from "./model";

const EMPTY: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

const MBP14: ScreenNotchInfo = {
  hasNotch: true,
  notchWidth: 180,
  notchHeight: 38,
  screenWidth: 1512,
};

describe("computeCompactSize", () => {
  it("wraps physical notch width symmetrically with 84px wings and 10px ears", () => {
    expect(computeCompactSize(MBP14)).toEqual({
      bodyWidth: 180 + 84 * 2,
      totalWidth: 180 + 84 * 2 + 20,
      height: 38,
      notchSpacerWidth: 180,
    });
  });

  it("uses compact pill size without spacer on non-notch screens", () => {
    expect(computeCompactSize(DEFAULT_SCREEN_NOTCH)).toEqual({
      bodyWidth: 200,
      totalWidth: 220,
      height: 32,
      notchSpacerWidth: 0,
    });
  });

  it("clamps notch height to at least 32px", () => {
    expect(
      computeCompactSize({ hasNotch: true, notchWidth: 180, notchHeight: 24, screenWidth: 1440 })
        .height,
    ).toBe(32);
  });
});

describe("computeExpandedHeaderHeight", () => {
  it("reserves physical notch height on notch displays", () => {
    expect(computeExpandedHeaderHeight(MBP14)).toBe(38);
  });

  it("uses compact 10px top inset on non-notch displays", () => {
    expect(computeExpandedHeaderHeight(DEFAULT_SCREEN_NOTCH)).toBe(10);
  });
});

describe("buildCompactWings", () => {
  it("returns null for empty model", () => {
    expect(buildCompactWings(EMPTY)).toBeNull();
  });

  it("shows spinner on left and running count on right when only running", () => {
    const wings = buildCompactWings({
      ...EMPTY,
      running: [
        { threadId: "r1", title: "A" },
        { threadId: "r2", title: "B" },
      ],
    });
    expect(wings).toEqual({
      left: { kind: "spinner", tone: "neutral" },
      right: { kind: "icon", label: "2 运行", tone: "neutral" },
      ariaLabel: "2 个运行中",
    });
  });

  it("shows warning awaiting badge on right when running and awaiting coexist", () => {
    const wings = buildCompactWings({
      awaiting: [{ threadId: "a1", title: "Approve", awaitingSince: 1000 }],
      running: [{ threadId: "r1", title: "Run" }],
      finished: [],
      finishedOverflow: 0,
    });
    expect(wings).toEqual({
      left: { kind: "spinner", label: "1", tone: "neutral" },
      right: { kind: "icon", icon: "⏸", label: "1", tone: "warning" },
      ariaLabel: "1 个运行中，1 个待审批",
    });
  });

  it("shows danger badge when finished contains a failure", () => {
    const wings = buildCompactWings({
      awaiting: [],
      running: [],
      finished: [{ threadId: "f1", title: "Fail", outcome: "failed", completedAt: 1000 }],
      finishedOverflow: 2,
    });
    expect(wings).toEqual({
      left: { kind: "icon", icon: "✗", tone: "danger" },
      right: { kind: "icon", label: "3 完成", tone: "danger" },
      ariaLabel: "3 个已完成（含失败）",
    });
  });

  it("shows success badge when finished has no failures", () => {
    const wings = buildCompactWings({
      awaiting: [],
      running: [],
      finished: [{ threadId: "f1", title: "Done", outcome: "completed", completedAt: 1000 }],
      finishedOverflow: 0,
    });
    expect(wings).toEqual({
      left: { kind: "icon", icon: "✓", tone: "success" },
      right: { kind: "icon", label: "1 完成", tone: "success" },
      ariaLabel: "1 个已完成",
    });
  });
});
```

- [ ] **Step 2: Run Vitest to verify failure**

Run: `cd desktop && npx vitest run src/lib/island/notch.test.ts`
Expected: FAIL (`Cannot find module './notch'`).

- [ ] **Step 3: Implement `desktop/src/lib/island/notch.ts`**

```ts
import { islandModelIsEmpty, type IslandModel } from "./model";

export interface ScreenNotchInfo {
  hasNotch: boolean;
  notchWidth: number;
  notchHeight: number;
  screenWidth: number;
}

export const DEFAULT_SCREEN_NOTCH: ScreenNotchInfo = {
  hasNotch: false,
  notchWidth: 0,
  notchHeight: 0,
  screenWidth: 0,
};

export const ISLAND_EAR_WIDTH_PX = 10;
export const ISLAND_BODY_WIDTH_PX = 472;
export const ISLAND_EXPANDED_WIDTH_PX = ISLAND_BODY_WIDTH_PX + ISLAND_EAR_WIDTH_PX * 2;
export const COMPACT_WING_WIDTH_PX = 84;
export const COMPACT_NO_NOTCH_BODY_WIDTH_PX = 200;
export const COMPACT_MIN_HEIGHT_PX = 32;
export const EXPANDED_NO_NOTCH_TOP_PADDING_PX = 10;

export interface CompactSize {
  bodyWidth: number;
  totalWidth: number;
  height: number;
  notchSpacerWidth: number;
}

export function computeCompactSize(screen: ScreenNotchInfo): CompactSize {
  if (screen.hasNotch && screen.notchWidth > 0) {
    const notchSpacerWidth = Math.round(screen.notchWidth);
    const bodyWidth = notchSpacerWidth + COMPACT_WING_WIDTH_PX * 2;
    const height = Math.max(COMPACT_MIN_HEIGHT_PX, Math.round(screen.notchHeight));
    return {
      bodyWidth,
      totalWidth: bodyWidth + ISLAND_EAR_WIDTH_PX * 2,
      height,
      notchSpacerWidth,
    };
  }
  return {
    bodyWidth: COMPACT_NO_NOTCH_BODY_WIDTH_PX,
    totalWidth: COMPACT_NO_NOTCH_BODY_WIDTH_PX + ISLAND_EAR_WIDTH_PX * 2,
    height: COMPACT_MIN_HEIGHT_PX,
    notchSpacerWidth: 0,
  };
}

export function computeExpandedHeaderHeight(screen: ScreenNotchInfo): number {
  if (screen.hasNotch && screen.notchHeight > 0) {
    return Math.max(COMPACT_MIN_HEIGHT_PX, Math.round(screen.notchHeight));
  }
  return EXPANDED_NO_NOTCH_TOP_PADDING_PX;
}

export type WingTone = "neutral" | "warning" | "danger" | "success";

export interface CompactWingContent {
  kind: "spinner" | "icon";
  icon?: string;
  label?: string;
  tone: WingTone;
}

export interface CompactWings {
  left: CompactWingContent;
  right: CompactWingContent;
  ariaLabel: string;
}

export function buildCompactWings(model: IslandModel): CompactWings | null {
  if (islandModelIsEmpty(model)) return null;

  const runningCount = model.running.length;
  const awaitingCount = model.awaiting.length;
  const finishedCount = model.finished.length + model.finishedOverflow;
  const hasFailed = model.finished.some((item) => item.outcome === "failed");

  if (runningCount > 0 && (awaitingCount > 0 || finishedCount > 0)) {
    if (awaitingCount > 0) {
      return {
        left: { kind: "spinner", label: String(runningCount), tone: "neutral" },
        right: { kind: "icon", icon: "⏸", label: String(awaitingCount), tone: "warning" },
        ariaLabel: `${runningCount} 个运行中，${awaitingCount} 个待审批`,
      };
    }
    const tone: WingTone = hasFailed ? "danger" : "success";
    const icon = hasFailed ? "✗" : "✓";
    return {
      left: { kind: "spinner", label: String(runningCount), tone: "neutral" },
      right: { kind: "icon", icon, label: String(finishedCount), tone },
      ariaLabel: hasFailed
        ? `${runningCount} 个运行中，${finishedCount} 个已完成（含失败）`
        : `${runningCount} 个运行中，${finishedCount} 个已完成`,
    };
  }

  if (runningCount > 0) {
    return {
      left: { kind: "spinner", tone: "neutral" },
      right: { kind: "icon", label: `${runningCount} 运行`, tone: "neutral" },
      ariaLabel: `${runningCount} 个运行中`,
    };
  }

  if (awaitingCount > 0) {
    return {
      left: { kind: "icon", icon: "⏸", tone: "warning" },
      right: { kind: "icon", label: `${awaitingCount} 待审`, tone: "warning" },
      ariaLabel: `${awaitingCount} 个待审批`,
    };
  }

  const tone: WingTone = hasFailed ? "danger" : "success";
  const icon = hasFailed ? "✗" : "✓";
  return {
    left: { kind: "icon", icon, tone },
    right: { kind: "icon", label: `${finishedCount} 完成`, tone },
    ariaLabel: hasFailed ? `${finishedCount} 个已完成（含失败）` : `${finishedCount} 个已完成`,
  };
}
```

- [ ] **Step 4: Run Vitest on `notch.test.ts`**

Run: `cd desktop && npx vitest run src/lib/island/notch.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/island/notch.ts desktop/src/lib/island/notch.test.ts
git commit -m "feat(desktop): add notch geometry and compact wings derivation logic"
```

---

### Task 5: Expand/Collapse State Machine & Peek Detection (`stateMachine.ts`)

**Files:**
- Create: `desktop/src/lib/island/stateMachine.ts`
- Create: `desktop/src/lib/island/stateMachine.test.ts`

**Interfaces:**
- Consumes: `IslandModel`, `islandModelIsEmpty` from `./model`
- Produces:
  - `export type IslandPhase = "hidden" | "compact" | "expanding" | "expanded" | "collapsing"`
  - `export const HOVER_LEAVE_DEBOUNCE_MS = 250`
  - `export const AUTO_PEEK_DURATION_MS = 4000`
  - `export const COLLAPSE_FALLBACK_MS = 260`
  - `export function detectPeekTrigger(prev: IslandModel, next: IslandModel): boolean`
  - `export function nextIslandPhase(current: IslandPhase, isEmpty: boolean, wantExpanded: boolean, reducedMotion: boolean): IslandPhase`

- [ ] **Step 1: Write `desktop/src/lib/island/stateMachine.test.ts`**

```ts
import { describe, expect, it } from "vitest";
import { detectPeekTrigger, nextIslandPhase } from "./stateMachine";
import type { IslandModel } from "./model";

const EMPTY: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

describe("detectPeekTrigger", () => {
  it("returns false when only running items are added or changed", () => {
    const next: IslandModel = {
      ...EMPTY,
      running: [{ threadId: "r1", title: "Task 1" }],
    };
    expect(detectPeekTrigger(EMPTY, next)).toBe(false);
  });

  it("returns true when a new awaiting item appears", () => {
    const next: IslandModel = {
      ...EMPTY,
      awaiting: [{ threadId: "a1", title: "Approve", awaitingSince: 1000 }],
    };
    expect(detectPeekTrigger(EMPTY, next)).toBe(true);
  });

  it("returns false when the same awaiting item remains unchanged", () => {
    const model: IslandModel = {
      ...EMPTY,
      awaiting: [{ threadId: "a1", title: "Approve", awaitingSince: 1000 }],
    };
    expect(detectPeekTrigger(model, model)).toBe(false);
  });

  it("returns true when a new finished item appears", () => {
    const prev: IslandModel = {
      ...EMPTY,
      finished: [{ threadId: "f1", title: "One", outcome: "completed", completedAt: 1000 }],
    };
    const next: IslandModel = {
      ...EMPTY,
      finished: [
        { threadId: "f2", title: "Two", outcome: "failed", completedAt: 2000 },
        { threadId: "f1", title: "One", outcome: "completed", completedAt: 1000 },
      ],
    };
    expect(detectPeekTrigger(prev, next)).toBe(true);
  });

  it("returns false when an item is removed (read/cleared)", () => {
    const prev: IslandModel = {
      ...EMPTY,
      finished: [{ threadId: "f1", title: "One", outcome: "completed", completedAt: 1000 }],
    };
    expect(detectPeekTrigger(prev, EMPTY)).toBe(false);
  });
});

describe("nextIslandPhase", () => {
  it("always returns hidden when model is empty", () => {
    expect(nextIslandPhase("expanded", true, true, false)).toBe("hidden");
    expect(nextIslandPhase("collapsing", true, false, false)).toBe("hidden");
  });

  it("moves compact -> expanding when wantExpanded is true with motion", () => {
    expect(nextIslandPhase("compact", false, true, false)).toBe("expanding");
  });

  it("jumps directly to expanded when reducedMotion is true", () => {
    expect(nextIslandPhase("compact", false, true, true)).toBe("expanded");
  });

  it("moves expanded -> collapsing when wantExpanded becomes false with motion", () => {
    expect(nextIslandPhase("expanded", false, false, false)).toBe("collapsing");
  });

  it("jumps directly to compact when reducedMotion is true", () => {
    expect(nextIslandPhase("expanded", false, false, true)).toBe("compact");
  });

  it("reverses collapsing back to expanding if user re-hovers mid-collapse", () => {
    expect(nextIslandPhase("collapsing", false, true, false)).toBe("expanding");
  });
});
```

- [ ] **Step 2: Run Vitest to verify failure**

Run: `cd desktop && npx vitest run src/lib/island/stateMachine.test.ts`
Expected: FAIL (`Cannot find module './stateMachine'`).

- [ ] **Step 3: Implement `desktop/src/lib/island/stateMachine.ts`**

```ts
import type { IslandModel } from "./model";

export type IslandPhase = "hidden" | "compact" | "expanding" | "expanded" | "collapsing";

export const HOVER_LEAVE_DEBOUNCE_MS = 250;
export const AUTO_PEEK_DURATION_MS = 4000;
export const COLLAPSE_FALLBACK_MS = 260;

/**
 * 判断新模型相对旧模型是否出现了需要短暂自动展开（peek）的关键事件：
 * 新增 `awaiting` 条目或新增 `finished` 条目。仅 `running` 变化不触发。
 */
export function detectPeekTrigger(prev: IslandModel, next: IslandModel): boolean {
  const prevAwaiting = new Set(prev.awaiting.map((item) => item.threadId));
  for (const item of next.awaiting) {
    if (!prevAwaiting.has(item.threadId)) return true;
  }

  const prevFinished = new Set(prev.finished.map((item) => item.threadId));
  for (const item of next.finished) {
    if (!prevFinished.has(item.threadId)) return true;
  }

  return false;
}

/**
 * 纯状态转移：根据当前阶段、模型是否为空、期望是否展开与减少动态效果偏好，
 * 计算下一个目标阶段。
 */
export function nextIslandPhase(
  current: IslandPhase,
  isEmpty: boolean,
  wantExpanded: boolean,
  reducedMotion: boolean,
): IslandPhase {
  if (isEmpty) return "hidden";

  if (wantExpanded) {
    if (current === "expanded") return "expanded";
    return reducedMotion ? "expanded" : "expanding";
  }

  if (current === "hidden" || current === "compact") return "compact";
  if (reducedMotion) return "compact";
  return "collapsing";
}
```

- [ ] **Step 4: Run Vitest on `stateMachine.test.ts`**

Run: `cd desktop && npx vitest run src/lib/island/stateMachine.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/island/stateMachine.ts desktop/src/lib/island/stateMachine.test.ts
git commit -m "feat(desktop): add dynamic island expand/collapse state machine and peek detector"
```

---

### Task 6: Notch UI Components (`NotchEars`, `CompactIsland`, `DynamicIsland`)

**Files:**
- Create: `desktop/src/components/NotchEars.tsx`
- Create: `desktop/src/components/CompactIsland.tsx`
- Modify: `desktop/src/components/DynamicIsland.tsx`
- Modify: `desktop/src/components/DynamicIsland.test.tsx`

**Interfaces:**
- Consumes: `ScreenNotchInfo`, `computeCompactSize`, `computeExpandedHeaderHeight`, `buildCompactWings`, `ISLAND_BODY_WIDTH_PX`, `ISLAND_EAR_WIDTH_PX` from `../lib/island/notch`; `IslandPhase` from `../lib/island/stateMachine`; `FinishedList`, `RunningMarquee`.
- Produces:
  - `DynamicIsland({ model, now, onOpen, screen?, phase?, onMouseEnter?, onMouseLeave?, onCompactClick?, onCollapseTransitionEnd? })` — default `screen = DEFAULT_SCREEN_NOTCH`, default `phase = "expanded"` so existing unit tests without phase keep testing expanded content cleanly while new tests cover compact, notch spacer, ears, and callbacks.

- [ ] **Step 1: Create `desktop/src/components/NotchEars.tsx`**

```tsx
import { ISLAND_EAR_WIDTH_PX } from "../lib/island/notch";

/**
 * 顶部左右外侧内凹圆弧耳角：让纯黑岛体像物理刘海一样自然挂在屏幕顶边。
 *
 * 左侧耳角：右上角为纯黑、左下弧线透明，与右侧岛体无缝贴合。
 * 右侧耳角：水平镜像。
 */
export function NotchEar({ side }: { side: "left" | "right" }) {
  const s = ISLAND_EAR_WIDTH_PX;
  const d =
    side === "left"
      ? `M 0 0 L ${s} 0 L ${s} ${s} A ${s} ${s} 0 0 0 0 0 Z`
      : `M 0 0 L ${s} 0 A ${s} ${s} 0 0 0 0 ${s} Z`;

  return (
    <svg
      aria-hidden="true"
      width={s}
      height={s}
      viewBox={`0 0 ${s} ${s}`}
      className="block shrink-0 self-start"
    >
      <path d={d} fill="#000000" />
    </svg>
  );
}
```

- [ ] **Step 2: Create `desktop/src/components/CompactIsland.tsx`**

```tsx
import { useRef } from "react";
import {
  COMPACT_WING_WIDTH_PX,
  type CompactWingContent,
  type CompactWings,
  type WingTone,
} from "../lib/island/notch";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import { supportsWaapi } from "../lib/spinPhase";
import { useSpinPhase } from "../lib/useSpinPhase";

const TONE_CLASS: Record<WingTone, string> = {
  neutral: "text-[#f5f5f5]",
  warning: "text-[#fbbf24]",
  danger: "text-[#f87171]",
  success: "text-[#34d399]",
};

function WingSlot({ content, align }: { content: CompactWingContent; align: "left" | "right" }) {
  const spinnerRef = useRef<HTMLSpanElement>(null);
  const reduced = prefersReducedMotion();
  useSpinPhase(spinnerRef, content.kind === "spinner" && !reduced);

  return (
    <span
      className={[
        "inline-flex items-center gap-1.5 text-xs font-medium leading-none whitespace-nowrap",
        align === "right" ? "justify-end" : "justify-start",
        TONE_CLASS[content.tone],
      ].join(" ")}
    >
      {content.kind === "spinner" && (
        <span
          ref={spinnerRef}
          aria-hidden="true"
          data-island-compact-spinner=""
          className={[
            "shrink-0 rounded-full border-2 border-white/25 border-t-white size-3",
            !reduced && !supportsWaapi() ? "motion-safe:animate-spin" : "",
          ]
            .filter(Boolean)
            .join(" ")}
        />
      )}
      {content.icon && <span aria-hidden="true">{content.icon}</span>}
      {content.label && <span>{content.label}</span>}
    </span>
  );
}

/**
 * 收起态内容：
 * - 有物理刘海时三段排布：[左翼 84px] [刘海纯黑占位] [右翼 84px]；
 * - 无刘海时紧凑分居左右。
 */
export function CompactIsland({
  wings,
  notchSpacerWidth,
  height,
  onClick,
}: {
  wings: CompactWings;
  notchSpacerWidth: number;
  height: number;
  onClick?: () => void;
}) {
  const hasSpacer = notchSpacerWidth > 0;

  return (
    <button
      type="button"
      data-testid="island-compact"
      aria-label={wings.ariaLabel}
      onClick={onClick}
      style={{ height }}
      className="flex w-full items-center bg-black text-left focus:outline-none"
    >
      {hasSpacer ? (
        <>
          <span
            style={{ width: COMPACT_WING_WIDTH_PX }}
            className="flex shrink-0 items-center justify-center px-2"
          >
            <WingSlot content={wings.left} align="left" />
          </span>
          <span
            aria-hidden="true"
            data-testid="island-notch-spacer"
            style={{ width: notchSpacerWidth }}
            className="h-full shrink-0"
          />
          <span
            style={{ width: COMPACT_WING_WIDTH_PX }}
            className="flex shrink-0 items-center justify-center px-2"
          >
            <WingSlot content={wings.right} align="right" />
          </span>
        </>
      ) : (
        <span className="flex w-full items-center justify-between px-3.5">
          <WingSlot content={wings.left} align="left" />
          <WingSlot content={wings.right} align="right" />
        </span>
      )}
    </button>
  );
}
```

- [ ] **Step 3: Refactor `desktop/src/components/DynamicIsland.tsx`**

Update `DynamicIsland.tsx` to:
- Accept optional `screen = DEFAULT_SCREEN_NOTCH`, `phase = "expanded"`, `onMouseEnter`, `onMouseLeave`, `onCompactClick`, `onCollapseTransitionEnd`.
- Return `null` when `islandModelIsEmpty(model)` or `phase === "hidden"`.
- Wrap the black island body between `<NotchEar side="left" />` and `<NotchEar side="right" />`.
- Use pure black background (`bg-black text-fg`), flat top edge, bottom rounded corners (`rounded-b-[14px]` when compact/collapsing, `rounded-b-[22px]` when expanding/expanded), and subtle `border-x border-b border-white/10` when expanded.
- Keep `FinishedList` (with its permanent `role="status"` live region) mounted in the DOM even in compact mode (visually `sr-only` when compact/collapsing) so screen readers always announce new awaiting/finished items without missing insertions.
- In expanded/expanding mode, reserve `computeExpandedHeaderHeight(screen)` px at the top so the physical camera notch never occludes the first item, followed by `FinishedList` and `RunningMarquee`.
- Animate `width` and `border-radius` via inline CSS transition (`220ms cubic-bezier(0.22, 1, 0.36, 1)` on expand, `180ms cubic-bezier(0.4, 0, 0.2, 1)` on collapse, disabled when `prefersReducedMotion()`), and invoke `onCollapseTransitionEnd` on `onTransitionEnd` when `phase === "collapsing"`.

- [ ] **Step 4: Update `desktop/src/components/DynamicIsland.test.tsx` with compact & notch tests**

Add tests verifying:
1. Compact mode on notch display renders `island-compact` and `island-notch-spacer` with width `180px`, and clicking it invokes `onCompactClick`.
2. Compact mode on non-notch display renders `island-compact` without `island-notch-spacer`.
3. Expanded mode on notch display reserves `38px` top safe header above list rows.
4. `role="status"` live region remains mounted in compact mode.
5. Existing expanded tests continue to pass unchanged.

- [ ] **Step 5: Run Vitest on `DynamicIsland.test.tsx`**

Run: `cd desktop && npx vitest run src/components/DynamicIsland.test.tsx`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/NotchEars.tsx desktop/src/components/CompactIsland.tsx desktop/src/components/DynamicIsland.tsx desktop/src/components/DynamicIsland.test.tsx
git commit -m "feat(desktop): render pure-black notch dynamic island with compact wings and ears"
```

---

### Task 7: Coordinate Screen Info, State Machine & Staggered Window Resize in `island.tsx`

**Files:**
- Modify: `desktop/src/island.tsx`

**Interfaces:**
- Consumes:
  - Rust commands: `island_state`, `island_screen_info`, `island_resize`, `island_open_thread`
  - Rust events: `island://model`, `island://screen`
  - `DEFAULT_SCREEN_NOTCH`, `computeCompactSize`, `ISLAND_EXPANDED_WIDTH_PX` from `./lib/island/notch`
  - `AUTO_PEEK_DURATION_MS`, `COLLAPSE_FALLBACK_MS`, `HOVER_LEAVE_DEBOUNCE_MS`, `detectPeekTrigger`, `nextIslandPhase` from `./lib/island/stateMachine`

- [ ] **Step 1: Update `desktop/src/island.tsx`**

Implement inside `IslandRoot`:
1. State: `model`, `screen` (default `DEFAULT_SCREEN_NOTCH`), `now`, `hovered`, `peeking`, `phase` (`IslandPhase`, initial `"hidden"`).
2. On mount, subscribe to `island://model` and `island://screen`, then pull initial snapshots via `invoke("island_state")` and `invoke("island_screen_info")`.
3. Track `prevModelRef` so whenever `model` updates:
   - If `islandModelIsEmpty(model)`: immediately clear hover-leave timer, peek timer, collapse-fallback timer, reset `hovered = false`, `peeking = false`, `phase = "hidden"`, and report `0x0`.
   - Else if `detectPeekTrigger(prevModelRef.current, model)`: set `peeking = true` and (re)start a `4000ms` timer to clear `peeking = false`.
4. Hover handlers:
   - `handleMouseEnter`: clear any pending leave timer, set `hovered = true`.
   - `handleMouseLeave`: start `250ms` timer to set `hovered = false`.
   - `handleCompactClick`: clear any pending leave timer, set `hovered = true`.
   - `handleOpen(threadId)`: call `invoke("island_open_thread", { threadId }).catch(() => {})`, clear timers, set `hovered = false` and `peeking = false` so the island collapses right after activating the main window.
5. Phase transitions & staggered resize:
   - Compute `wantExpanded = hovered || peeking`.
   - `expanding`: measure/resize window to expanded width (`ISLAND_EXPANDED_WIDTH_PX`) and rendered height first, then advance `phase` to `"expanded"` on next animation frame (`requestAnimationFrame`).
   - `collapsing`: keep window size frozen while CSS transition runs; start `COLLAPSE_FALLBACK_MS` (`260ms`) fallback timer; on `onCollapseTransitionEnd` or fallback timeout, clear timer, set `phase = "compact"`, and let `reportSize()` shrink the native window to `computeCompactSize(screen)`.
   - `ResizeObserver` on `#root` skips reporting while `phase === "collapsing"` so the native window never shrinks before the collapse animation finishes.

- [ ] **Step 2: Run full frontend test suite and TypeScript typecheck**

Run: `cd desktop && npx tsc --noEmit && npx vitest run`
Expected: TypeScript compiles with 0 errors and all Vitest tests PASS.

- [ ] **Step 3: Commit**

```bash
git add desktop/src/island.tsx
git commit -m "feat(desktop): wire notch screen sync, hover/peek state machine, and staggered resize"
```

---

### Task 8: Browser Screenshot Fixture & Visual Verification

**Files:**
- Modify: `desktop/scripts/browser/island.tsx`
- Modify: `desktop/scripts/browser/island-width-check.mjs`

**Interfaces:**
- Consumes: `DynamicIsland`, `ScreenNotchInfo`, `IslandPhase`.
- Produces: `window.islandProbe` methods `compactNotch()`, `expandedNotch()`, `compactNoNotch()`, `expandedNoNotch()`, plus existing `idle()`, `running()`, `mixed()`, `runningTitles()`.

- [ ] **Step 1: Update `desktop/scripts/browser/island.tsx`**

Update fixture models (include `awaiting` field on all `IslandModel` literals) and add `screen` + `phase` state controlled by `window.islandProbe`:
- `compactNotch`: MBP 14" notch (`180x38`) + `MIXED` + `phase="compact"`
- `expandedNotch`: MBP 14" notch (`180x38`) + `MIXED` + `phase="expanded"`
- `compactNoNotch`: non-notch + `MIXED` + `phase="compact"`
- `expandedNoNotch`: non-notch + `MIXED` + `phase="expanded"`
- Default scene renders `expandedNotch` so `npm run shot -- --page island` immediately shows the pure-black notch island with concave ears and top notch safe area.

- [ ] **Step 2: Update `desktop/scripts/browser/island-width-check.mjs`**

Verify expanded total width is `492` (body `472` + `20` ears) across expanded scenes and varying title lengths, and compact width matches `computeCompactSize` (`368` on 180px notch, `220` on non-notch).

- [ ] **Step 3: Run browser screenshot & width check and visually inspect PNGs**

Run:
```bash
cd desktop && npm run shot -- --page island --viewport 700x400 && node scripts/browser/island-width-check.mjs
```
Inspect the generated PNG with `view_image` to confirm pure-black body, clean concave top ears, notch safe-area spacing, high-contrast badges, and proper title truncation.

- [ ] **Step 4: Run final Rust + frontend verification**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run && npm run build
cd desktop/src-tauri && cargo fmt --all -- --check && cargo test
```
Expected: All checks and tests PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/scripts/browser/island.tsx desktop/scripts/browser/island-width-check.mjs
git commit -m "test(desktop): update island browser fixture and width check for notch layout"
```
