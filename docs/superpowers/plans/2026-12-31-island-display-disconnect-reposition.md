# Dynamic Island Display Disconnect Reposition Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix Dynamic Island window mispositioning when unplugging an external HDMI display on macOS by observing `NSApplicationDidChangeScreenParametersNotification`, positioning via native Cocoa top-left points, repositioning in `show_model`/`island_resize`, and clearing frontend `lastSize` deduplication on screen changes.

**Architecture:** On macOS, `island_macos.rs` owns native AppKit calls: `cocoa_top_center_point` + `position_window_at_primary_top` position the `NSWindow` directly in `NSScreen.screens[0].frame` Cocoa points (eliminating cross-DPI `scale_factor` drift and `visibleFrame` menu-bar clamping), while `ScreenObserverGuard` observes `NSApplicationDidChangeScreenParametersNotification`. `island.rs` coordinates immediate + 250ms coalesced trailing reconciliation (`reconcile_island_screen` / `schedule_screen_reconcile`) without ever showing a hidden window, and ensures `ensure_window`, `show_model`, and `island_resize` all reposition before showing. On the frontend, `island.tsx` clears `lastSize` on `island://screen` when visible so same-dimension cross-display transitions still trigger `island_resize`.

**Tech Stack:** Rust (Tauri v2, `objc2` 0.6, `objc2-app-kit` 0.3, `objc2-foundation` 0.3, `block2` 0.6, `tokio` 1), TypeScript / React / Vitest.

## Global Constraints

- Do NOT introduce any new crate not already present in `desktop/src-tauri/Cargo.lock` (`block2 0.6.2`, `objc2 0.6.4`, `objc2-app-kit 0.3.2`, `objc2-foundation 0.3.2` are already locked).
- All AppKit (`NSScreen`, `NSWindow`, `NSNotificationCenter`) calls MUST be isolated behind `#[cfg(target_os = "macos")]` with non-macOS stubs so Linux/Windows builds stay green.
- `tauri::test::MockRuntime` uses a placeholder `ns_view` pointer (`< 0x1000`); macOS `NSWindow` helpers MUST guard `(ns_view_ptr as usize) < 0x1000` before touching Objective-C pointers.
- `reconcile_island_screen` MUST NOT call `window.show()` — unplugging HDMI while the island is hidden must never pop up an empty window.
- Commit messages use conventional commits (first line <= 72 chars) without `Co-Authored-By`.
- Test commands:
  - Tauri Rust tests: `cd yi-agent-rs && just desktop-rust-check` (or filtered: `bash desktop/scripts/test-tauri-rust.sh --lib <filter>`)
  - Frontend typecheck & tests: `cd desktop && npx tsc --noEmit && npx vitest run src/island.test.tsx`

---

### Task 1: Native Cocoa Top-Center Positioning & Display Change Observer (`island_macos.rs`)

**Files:**
- Modify: `desktop/src-tauri/Cargo.toml:77-85`
- Modify: `desktop/src-tauri/src/island_macos.rs:1-199`

**Interfaces:**
- Consumes: `tauri::WebviewWindow`, `objc2::MainThreadMarker`, `objc2_app_kit::{NSApplicationDidChangeScreenParametersNotification, NSScreen, NSWindow}`, `objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol, NSPoint}`, `block2::RcBlock`.
- Produces (in `crate::island_macos`):
  - `pub fn cocoa_top_center_point(screen_origin_x: f64, screen_origin_y: f64, screen_width: f64, screen_height: f64, window_width: f64) -> Option<(f64, f64)>`
  - `pub fn position_window_at_primary_top<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>, width_override: Option<f64>) -> bool`
  - `pub struct ScreenObserverGuard` (`Send + Sync`, removes observer on `Drop`)
  - `pub fn register_screen_change_observer<F: Fn() + Send + Sync + 'static>(callback: F) -> ScreenObserverGuard`

- [ ] **Step 1: Add macOS Cargo features and `block2` in `desktop/src-tauri/Cargo.toml`**

Update lines 82-84 of `desktop/src-tauri/Cargo.toml`:

```toml
[target.'cfg(target_os = "macos")'.dependencies]
# 物理刘海探测与 NSWindow 层级：必须直接持有 AppKit 绑定，Tauri 的
# `always_on_top` 只到 `NSFloatingWindowLevel`(3)，压不住菜单栏(24)。
# 版本刻意与 Cargo.lock 现有条目对齐（objc2 0.6.4 / objc2-app-kit 0.3.2 /
# objc2-foundation 0.3.2 / block2 0.6.2），不引入新的依赖树。
block2 = "0.6"
objc2 = "0.6"
objc2-app-kit = { version = "0.3", features = ["NSApplication", "NSWindow", "NSScreen"] }
objc2-foundation = { version = "0.3", features = ["NSGeometry", "NSNotification", "NSOperation", "NSProcessInfo", "NSString", "block2", "objc2-core-foundation"] }
```

- [ ] **Step 2: Write failing unit tests in `desktop/src-tauri/src/island_macos.rs`**

Append to `mod tests` in `desktop/src-tauri/src/island_macos.rs`:

```rust
    #[test]
    fn cocoa_top_center_point_centers_on_macbook_pro_14() {
        let pt = cocoa_top_center_point(0.0, 0.0, 1512.0, 982.0, 368.0);
        assert_eq!(pt, Some((572.0, 982.0)));
    }

    #[test]
    fn cocoa_top_center_point_centers_on_external_display() {
        let pt = cocoa_top_center_point(0.0, 0.0, 2560.0, 1440.0, 220.0);
        assert_eq!(pt, Some((1170.0, 1440.0)));
    }

    #[test]
    fn cocoa_top_center_point_clamps_narrow_screen_and_respects_origin() {
        let pt = cocoa_top_center_point(100.0, -50.0, 400.0, 900.0, 492.0);
        assert_eq!(pt, Some((100.0, 850.0)));
    }

    #[test]
    fn cocoa_top_center_point_rejects_invalid_inputs() {
        assert_eq!(cocoa_top_center_point(0.0, 0.0, 0.0, 982.0, 220.0), None);
        assert_eq!(cocoa_top_center_point(0.0, 0.0, 1512.0, -1.0, 220.0), None);
        assert_eq!(
            cocoa_top_center_point(0.0, 0.0, f64::NAN, 982.0, 220.0),
            None
        );
        assert_eq!(
            cocoa_top_center_point(0.0, 0.0, 1512.0, 982.0, -10.0),
            None
        );
    }

    #[test]
    fn screen_observer_guard_registers_and_drops_cleanly() {
        let guard = register_screen_change_observer(|| {});
        drop(guard);
    }
```

- [ ] **Step 3: Run the new tests to verify they fail to compile**

Run: `bash desktop/scripts/test-tauri-rust.sh --lib island_macos::tests`
Expected: FAIL with `cannot find function cocoa_top_center_point` and `cannot find function register_screen_change_observer`.

- [ ] **Step 4: Implement `cocoa_top_center_point`, `position_window_at_primary_top`, and `ScreenObserverGuard` in `desktop/src-tauri/src/island_macos.rs`**

Add to `desktop/src-tauri/src/island_macos.rs` (above `#[cfg(test)] mod tests`):

```rust
/// 计算 Cocoa 全局点坐标系（原点在主屏左下角、`+y` 向上）中，使宽度为
/// `window_width` 的浮窗水平居中并紧贴主屏绝对顶边所需的**左上角**坐标。
///
/// 使用 `NSWindow::setFrameTopLeftPoint` 时只需要顶边 `y = origin_y + height`，
/// 不依赖窗口高度，也不受跨 DPI `scale_factor` 换算误差或 `visibleFrame` 夹取影响。
pub fn cocoa_top_center_point(
    screen_origin_x: f64,
    screen_origin_y: f64,
    screen_width: f64,
    screen_height: f64,
    window_width: f64,
) -> Option<(f64, f64)> {
    if !screen_origin_x.is_finite()
        || !screen_origin_y.is_finite()
        || !screen_width.is_finite()
        || !screen_height.is_finite()
        || !window_width.is_finite()
        || screen_width <= 0.0
        || screen_height <= 0.0
        || window_width < 0.0
    {
        return None;
    }
    let x = screen_origin_x + ((screen_width - window_width) / 2.0).max(0.0);
    let y = screen_origin_y + screen_height;
    Some((x, y))
}

/// 在 macOS 上直接以 Cocoa 全局点坐标将浮窗左上角钉到主屏绝对顶边居中位置。
///
/// 返回 `true` 表示已由 macOS 原生路径处理（或已派发到主线程处理）；
/// 返回 `false` 表示当前为非 macOS 平台或 `tauri::test` 假指针窗口，调用方应回退到
/// `window.set_position(LogicalPosition)`。
#[cfg(target_os = "macos")]
pub fn position_window_at_primary_top<R: tauri::Runtime>(
    window: &tauri::WebviewWindow<R>,
    width_override: Option<f64>,
) -> bool {
    let Ok(ns_view_ptr) = window.ns_view() else {
        return false;
    };
    if (ns_view_ptr as usize) < 0x1000 {
        return false;
    }

    if objc2::MainThreadMarker::new().is_some() {
        apply_primary_top_position(window, width_override);
    } else {
        let win = window.clone();
        let _ = window.run_on_main_thread(move || {
            apply_primary_top_position(&win, width_override);
        });
    }
    true
}

#[cfg(target_os = "macos")]
fn apply_primary_top_position<R: tauri::Runtime>(
    window: &tauri::WebviewWindow<R>,
    width_override: Option<f64>,
) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSScreen, NSWindow};
    use objc2_foundation::NSPoint;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let screens = NSScreen::screens(mtm);
    let Some(primary) = screens.firstObject() else {
        return;
    };
    let screen_frame = primary.frame();

    let Ok(ns_window_ptr) = window.ns_window() else {
        return;
    };
    if ns_window_ptr.is_null() {
        return;
    }
    // SAFETY: 调用方已保证在主线程执行，Tauri 保证 `ns_window()` 返回有效的 `NSWindow` 指针。
    let ns_window = unsafe { &*(ns_window_ptr as *const NSWindow) };
    let window_width = match width_override {
        Some(w) if w.is_finite() && w > 0.0 => w,
        _ => ns_window.frame().size.width,
    };

    if let Some((x, y)) = cocoa_top_center_point(
        screen_frame.origin.x,
        screen_frame.origin.y,
        screen_frame.size.width,
        screen_frame.size.height,
        window_width,
    ) {
        ns_window.setFrameTopLeftPoint(NSPoint::new(x, y));
    }
}

#[cfg(not(target_os = "macos"))]
pub fn position_window_at_primary_top<R: tauri::Runtime>(
    _window: &tauri::WebviewWindow<R>,
    _width_override: Option<f64>,
) -> bool {
    false
}

/// 屏幕参数变更通知（`NSApplicationDidChangeScreenParametersNotification`）观察者守卫。
///
/// 随 Tauri App 生命周期托管；Drop 时自动从 `NSNotificationCenter` 注销。
#[cfg(target_os = "macos")]
pub struct ScreenObserverGuard {
    token: Option<objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>>,
}

#[cfg(target_os = "macos")]
// SAFETY: `NSNotificationCenter::defaultCenter` 的 observer token 注册与 `removeObserver:`
// 均被 Apple Foundation 文档保证线程安全，且仅在进程退出 Drop 时释放一次。
unsafe impl Send for ScreenObserverGuard {}

#[cfg(target_os = "macos")]
unsafe impl Sync for ScreenObserverGuard {}

#[cfg(target_os = "macos")]
impl Drop for ScreenObserverGuard {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            let center = objc2_foundation::NSNotificationCenter::defaultCenter();
            // SAFETY: `token` 由同进程 `addObserverForName:object:queue:usingBlock:` 返回。
            unsafe {
                center.removeObserver(&token);
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub struct ScreenObserverGuard;

/// 订阅 macOS 显示器配置变化（外接屏插拔、分辨率/缩放切换、主屏切换）。
#[cfg(target_os = "macos")]
pub fn register_screen_change_observer<F>(callback: F) -> ScreenObserverGuard
where
    F: Fn() + Send + Sync + 'static,
{
    use block2::RcBlock;
    use objc2_app_kit::NSApplicationDidChangeScreenParametersNotification;
    use objc2_foundation::{NSNotification, NSNotificationCenter};
    use std::ptr::NonNull;

    let center = NSNotificationCenter::defaultCenter();
    let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
        callback();
    });
    // SAFETY: `NSApplicationDidChangeScreenParametersNotification` 为 AppKit 静态通知名常量，
    // `block` 满足 `'static` 生命周期且由返回的 `ScreenObserverGuard` 持有到注销。
    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            None,
            &block,
        )
    };
    ScreenObserverGuard { token: Some(token) }
}

#[cfg(not(target_os = "macos"))]
pub fn register_screen_change_observer<F>(_callback: F) -> ScreenObserverGuard
where
    F: Fn() + Send + Sync + 'static,
{
    ScreenObserverGuard
}
```

- [ ] **Step 5: Run unit tests to verify they pass**

Run: `bash desktop/scripts/test-tauri-rust.sh --lib island_macos::tests`
Expected: PASS (all existing + 5 new tests green).

- [ ] **Step 6: Commit**

```bash
git add desktop/src-tauri/Cargo.toml desktop/src-tauri/src/island_macos.rs
git commit -m "feat(island): add macOS Cocoa top-center positioning and screen observer"
```

---

### Task 2: Reconcile Island on Display Changes & Fix `show_model` / `island_resize` Positioning (`island.rs`, `lib.rs`)

**Files:**
- Modify: `desktop/src-tauri/src/island.rs:53-605, 1550-1578`
- Modify: `desktop/src-tauri/src/lib.rs:68-130`

**Interfaces:**
- Consumes: `crate::island_macos::{configure_notch_window, position_window_at_primary_top, register_screen_change_observer, ScreenObserverGuard}`.
- Produces (in `crate::island`):
  - `pub struct ScreenReconcileCoalescer` with `new() -> Self`, `bump(&self) -> u64`, `is_latest(&self, token: u64) -> bool`
  - `pub fn reconcile_island_screen<R: tauri::Runtime>(app: &tauri::AppHandle<R>)`
  - `pub fn schedule_screen_reconcile<R: tauri::Runtime>(app: &tauri::AppHandle<R>)`

- [ ] **Step 1: Write failing unit tests in `desktop/src-tauri/src/island.rs`**

Append to `mod tests` in `desktop/src-tauri/src/island.rs`:

```rust
    /// 拔插外接屏触发对账时，必须绕过 2s TTL 缓存立刻重探屏幕几何并推送 `island://screen`，
    /// 不能被上次 `island_resize` 留下的旧缓存挡住。
    #[test]
    fn reconcile_island_screen_forces_probe_bypassing_ttl_and_emits_screen_event() {
        use std::sync::{Arc, Mutex};
        use tauri::{Listener, Manager};

        let app = tauri::test::mock_app();
        app.manage(IslandSnapshot::new());
        app.manage(IslandScreenSnapshot::new());
        let island = tauri::WebviewWindowBuilder::new(&app, ISLAND_WINDOW, Default::default())
            .visible(true)
            .build()
            .expect("mock island window");

        // 模拟 0ms 前刚记录过外接屏（2560 无刘海），此时仍在 2s TTL 窗口内。
        let external = crate::island_macos::ScreenNotchInfo {
            has_notch: false,
            notch_width: 0.0,
            notch_height: 0.0,
            screen_width: 2560.0,
        };
        app.state::<IslandScreenSnapshot>()
            .record_probe(external, std::time::Instant::now());

        let screens: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&screens);
        island.listen("island://screen", move |event| {
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap_or(serde_json::Value::Null));
        });

        // 对账必须强制重探（MockRuntime 无真实屏幕，探得默认值 0 与 2560 不同 -> 必推一次事件）。
        reconcile_island_screen(app.handle());
        assert_eq!(
            screens.lock().unwrap().len(),
            1,
            "reconcile_island_screen must bypass the 2s TTL cache and emit updated screen geometry"
        );
    }

    /// 浮窗未创建时收到屏幕变更通知必须安全 no-op（不得凭空建窗或 panic）。
    #[test]
    fn reconcile_island_screen_is_noop_when_window_absent() {
        use tauri::Manager;

        let app = tauri::test::mock_app();
        app.manage(IslandSnapshot::new());
        app.manage(IslandScreenSnapshot::new());

        reconcile_island_screen(app.handle());
        assert!(
            app.get_webview_window(ISLAND_WINDOW).is_none(),
            "reconcile must never create the island window"
        );
    }

    /// 连续多次屏幕变更通知到达时，只有最新代次的尾随校正允许执行，旧代次被去抖吸收。
    #[test]
    fn screen_reconcile_coalescer_only_allows_latest_generation() {
        let coalescer = ScreenReconcileCoalescer::new();
        let t1 = coalescer.bump();
        assert!(coalescer.is_latest(t1));

        let t2 = coalescer.bump();
        assert!(!coalescer.is_latest(t1));
        assert!(coalescer.is_latest(t2));
    }
```

- [ ] **Step 2: Run the new tests to verify they fail to compile**

Run: `bash desktop/scripts/test-tauri-rust.sh --lib island::tests`
Expected: FAIL with `cannot find function reconcile_island_screen` and `cannot find type ScreenReconcileCoalescer`.

- [ ] **Step 3: Implement `reposition_window`, `reconcile_island_screen`, `ScreenReconcileCoalescer`, `schedule_screen_reconcile`, and update `ensure_window`/`show_model`/`island_resize` in `desktop/src-tauri/src/island.rs`**

1. Near `SCREEN_INFO_TTL` (around line 55), add the trailing delay constant and `ScreenReconcileCoalescer`:

```rust
/// 显示器重排后的尾随校正延迟：吸收 AppKit 在同一次
/// `NSApplicationDidChangeScreenParametersNotification` 派发中晚于本观察者执行的内部窗口营救位移。
const SCREEN_RECONCILE_TRAILING_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

/// 显示器变更尾随校正的代次去抖器：短时间内连发多次屏幕通知时，只执行最后一次尾随校正。
pub struct ScreenReconcileCoalescer(std::sync::atomic::AtomicU64);

impl ScreenReconcileCoalescer {
    pub fn new() -> Self {
        Self(std::sync::atomic::AtomicU64::new(0))
    }

    pub fn bump(&self) -> u64 {
        self.0
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .wrapping_add(1)
    }

    pub fn is_latest(&self, token: u64) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst) == token
    }
}

impl Default for ScreenReconcileCoalescer {
    fn default() -> Self {
        Self::new()
    }
}
```

2. Add `reposition_window`, `reconcile_island_screen`, and `schedule_screen_reconcile` (right after `sync_screen_info_with`):

```rust
/// 将浮窗水平居中并紧贴主屏绝对顶边。
///
/// macOS 真实窗口优先走 `island_macos::position_window_at_primary_top`（直接按
/// `NSScreen.screens[0].frame` 的 Cocoa 点坐标调用 `setFrameTopLeftPoint:`，
/// 彻底规避跨 DPI `scale_factor` 失真与 `visibleFrame` 菜单栏夹取）；
/// MockRuntime 或非 macOS 平台回退到 `window.set_position(LogicalPosition)`。
fn reposition_window<R: tauri::Runtime>(
    window: &tauri::WebviewWindow<R>,
    info: &crate::island_macos::ScreenNotchInfo,
    width_override: Option<f64>,
) {
    if crate::island_macos::position_window_at_primary_top(window, width_override) {
        return;
    }
    if info.screen_width > 0.0 {
        let width = width_override.unwrap_or_else(|| initial_dimensions().0);
        let (x, y) = position_for_notch(info.screen_width, width);
        let _ = window.set_position(tauri::LogicalPosition::new(x, y));
    }
}

/// 响应显示器配置变化（外接 HDMI 插拔、主屏切换、分辨率/缩放变更）：
/// 强制刷新主屏刘海几何（穿透 2s TTL）、推送 `island://screen`、重申菜单栏层级，
/// 并将浮窗重新钉到新主屏绝对顶边正中。
///
/// 刻意不调用 `window.show()`：空闲隐藏态拔线绝不能把空窗口弹出来。
pub fn reconcile_island_screen<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;

    let Some(window) = app.get_webview_window(ISLAND_WINDOW) else {
        return;
    };
    let info = sync_screen_info_cached(app, &window, true);
    crate::island_macos::configure_notch_window(&window);
    reposition_window(&window, &info, None);
}

/// 立即执行一次屏幕对账，并预约一次 250ms 后的去抖尾随对账，
/// 防止 AppKit 内部对失联屏幕窗口的延迟营救把浮窗再次推离顶边居中位置。
pub fn schedule_screen_reconcile<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;

    reconcile_island_screen(app);

    let Some(token) = app
        .try_state::<ScreenReconcileCoalescer>()
        .map(|c| c.bump())
    else {
        return;
    };
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(SCREEN_RECONCILE_TRAILING_DELAY).await;
        let still_latest = handle
            .try_state::<ScreenReconcileCoalescer>()
            .is_some_and(|c| c.is_latest(token));
        if !still_latest {
            return;
        }
        let main_handle = handle.clone();
        let _ = handle.run_on_main_thread(move || {
            reconcile_island_screen(&main_handle);
        });
    });
}
```

3. Update `show_model` (around lines 369-384) to reposition BEFORE `window.show()`:

```rust
fn show_model<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    window: &tauri::WebviewWindow<R>,
    model: IslandModel,
) -> tauri::Result<()> {
    emit_model(app, model)?;
    let info = sync_screen_info_cached(app, window, true);
    reposition_window(window, &info, None);
    window.show()?;
    Ok(())
}
```

4. Update `ensure_window` (around lines 442-446) to use `reposition_window`:

```rust
        let info = sync_screen_info_cached(app, &window, true);
        reposition_window(&window, &info, Some(initial_width));
```

5. Update `island_resize` (around lines 579-603) so positioning runs BEFORE `window.show()` and uses `reposition_window`:

```rust
    window
        .set_size(tauri::LogicalSize::new(width, height))
        .map_err(|e| e.to_string())?;

    // 每次改尺寸都顺带对一次屏幕几何并重新居中：宽度变了，居中位置就得跟着变；
    // 屏幕本身变了，刘海占位也要同步（设计文档 §2.3 / §4.2）。
    // 先定位再 `show()`，避免窗口先在旧坐标闪一帧再跳回顶部正中。
    let info = sync_screen_info_cached(&app, &window, false);
    reposition_window(&window, &info, Some(width));

    window.show().map_err(|e| e.to_string())?;
    Ok(())
```

- [ ] **Step 4: Register `ScreenReconcileCoalescer` and `ScreenObserverGuard` in `desktop/src-tauri/src/lib.rs`**

1. Right after `.manage(island::IslandScreenSnapshot::new())` (around line 71):

```rust
        // 显示器变更尾随校正的去抖代次器。
        .manage(island::ScreenReconcileCoalescer::new())
```

2. Inside `.setup(|app| ...)` under `#[cfg(target_os = "macos")]` (around line 123, right before checking `load_dynamic_island_enabled()`):

```rust
            #[cfg(target_os = "macos")]
            {
                let screen_handle = app.handle().clone();
                let screen_observer = island_macos::register_screen_change_observer(move || {
                    island::schedule_screen_reconcile(&screen_handle);
                });
                app.manage(screen_observer);
            }
```
(Make sure `use tauri::Manager;` is in scope in `setup` or call `tauri::Manager::manage(app, screen_observer);`.)

- [ ] **Step 5: Run all Tauri Rust tests**

Run: `cd yi-agent-rs && just desktop-rust-check`
Expected: PASS (all `desktop` Rust unit & integration tests green).

- [ ] **Step 6: Commit**

```bash
git add desktop/src-tauri/src/island.rs desktop/src-tauri/src/lib.rs
git commit -m "fix(island): reconcile position on macOS display changes and before show"
```

---

### Task 3: Frontend `island://screen` `lastSize` Resilience & Regression Tests (`island.tsx`, `island.test.tsx`)

**Files:**
- Modify: `desktop/src/island.tsx:118-121`
- Modify: `desktop/src/island.test.tsx:270-331`

**Interfaces:**
- Consumes: Tauri event `"island://screen"` payload `ScreenNotchInfo`, command `"island_resize"`.
- Produces: Clearing `lastSize` on `"island://screen"` when visible (`lastSize !== "0x0"`) so `reportSize` is not swallowed across displays with identical island dimensions.

- [ ] **Step 1: Write failing regression tests in `desktop/src/island.test.tsx`**

In `beforeEach` (around line 185), reset `h.state.screen` so screen-change tests don't leak across cases:

```tsx
  h.state.screen = { hasNotch: false, notchWidth: 0, notchHeight: 0, screenWidth: 1512 };
```

Then append a new `describe("island screen change handling", ...)` block at the end of `desktop/src/island.test.tsx`:

```tsx
describe("island screen change handling", () => {
  it("resizes from no-notch compact width to notch compact width when HDMI disconnects", async () => {
    h.state.model = runningModel;
    h.state.screen = {
      hasNotch: false,
      notchWidth: 0,
      notchHeight: 0,
      screenWidth: 2560,
    };
    stubRootHeight(290);

    await mountIsland();
    expect(h.resizes.at(-1)).toEqual({ width: 220, height: 290 });

    // 模拟拔掉 HDMI：主屏切回 MacBook Pro 14" 刘海屏（1512, notchWidth=180, notchHeight=38）
    await emit("island://screen", {
      hasNotch: true,
      notchWidth: 180,
      notchHeight: 38,
      screenWidth: 1512,
    });
    await flushMicrotasks();

    // 有刘海收起宽 = notchWidth(180) + 2*wing(84) + 2*ear(10) = 368
    expect(h.resizes.at(-1)).toEqual({ width: 368, height: 290 });
  });

  it("still reports island_resize on screen change even when width and height are unchanged", async () => {
    h.state.model = runningModel;
    h.state.screen = {
      hasNotch: false,
      notchWidth: 0,
      notchHeight: 0,
      screenWidth: 2560,
    };
    stubRootHeight(295);

    await mountIsland();
    const countBefore = h.resizes.length;
    expect(h.resizes.at(-1)).toEqual({ width: 220, height: 295 });

    // 从 2560 无刘海屏切到 1440 无刘海屏：宽高仍是 220x295，但必须重报以触发重定位
    await emit("island://screen", {
      hasNotch: false,
      notchWidth: 0,
      notchHeight: 0,
      screenWidth: 1440,
    });
    await flushMicrotasks();

    expect(h.resizes.length).toBeGreaterThan(countBefore);
    expect(h.resizes.at(-1)).toEqual({ width: 220, height: 295 });
  });

  it("does not emit redundant 0x0 resize when screen changes while hidden", async () => {
    h.state.model = EMPTY;
    stubRootHeight(0);

    await mountIsland();
    const countBefore = h.resizes.length;

    await emit("island://screen", {
      hasNotch: true,
      notchWidth: 180,
      notchHeight: 38,
      screenWidth: 1512,
    });
    await flushMicrotasks();

    expect(h.resizes.length).toBe(countBefore);
  });
});
```

- [ ] **Step 2: Run the frontend test to verify the same-dimensions test fails**

Run: `cd desktop && npx vitest run src/island.test.tsx`
Expected: FAIL on `still reports island_resize on screen change even when width and height are unchanged` because `lastSize` swallows `"220x295"`.

- [ ] **Step 3: Reset `lastSize` on `"island://screen"` when not hidden in `desktop/src/island.tsx`**

Update lines 118-121 of `desktop/src/island.tsx`:

```tsx
      const unlistenScreen = await listen<ScreenNotchInfo>("island://screen", (event) => {
        screenPushed = true;
        // 屏幕变化（外接屏插拔/切主屏）后即便宽高不变（如展开态 492px 或两块无刘海屏），
        // 也要放行下一次尺寸上报以协同 Rust 重定位；隐藏态（"0x0"）保持静默不发多余 IPC。
        if (lastSize !== "0x0") lastSize = "";
        setScreen(event.payload);
      });
```

- [ ] **Step 4: Run frontend typecheck and tests**

Run: `cd desktop && npx tsc --noEmit && npx vitest run src/island.test.tsx`
Expected: PASS (typecheck clean, all tests in `island.test.tsx` green).

- [ ] **Step 5: Run full desktop verification suite**

Run:
- `cd yi-agent-rs && just desktop-rust-check`
- `cd desktop && npx tsc --noEmit && npx vitest run`
Expected: All Rust and frontend tests PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/island.tsx desktop/src/island.test.tsx
git commit -m "fix(island): bypass lastSize dedup on screen change when visible"
```
