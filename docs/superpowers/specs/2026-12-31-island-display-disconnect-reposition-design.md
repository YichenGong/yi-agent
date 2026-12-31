# macOS 拔插外接显示器（HDMI）后灵动岛位置错乱修复设计

- 日期：2026-12-31
- 范围：`desktop/src-tauri/`（macOS 屏幕参数变化监听、原生 Cocoa 顶边居中定位、`show_model`/`island_resize` 定位顺序与去抖协调）+ `desktop/src/`（前端收到 `island://screen` 时解除 `lastSize` 去重屏蔽与回归测试）
- 关联文档：
  - `docs/superpowers/specs/2026-11-29-macos-notch-dynamic-island-design.md`

---

## 1. 问题现象与根因分析

### 1.1 现象
在 macOS 上外接 HDMI 显示器使用灵动岛，拔掉 HDMI 线后，灵动岛窗口的位置会出现错乱：
- 水平位置偏移（未回到主屏顶部正中，常留在右侧边缘或半屏偏移处）；
- 垂直位置偏离绝对顶边 `y = 0`（被系统推到菜单栏下方，未贴合硬件刘海）；
- 有时甚至在后续任务状态变化或展开/收起后仍停留在错误坐标。

### 1.2 根因链（4 个叠加原因）

经代码排查，拔掉 HDMI 时 macOS 会销毁外接显示器、重新指派主屏（`NSScreen.screens[0]` 从外接屏切回 MacBook 内建刘海屏，分辨率与 `backingScaleFactor` 同时变化），并由 AppKit 自动把原外接屏上的窗口「营救」到剩余屏幕的 `visibleFrame`（菜单栏下方）且保留/夹取旧的水平坐标。当前实现存在 4 处叠加缺陷导致窗口无法恢复：

1. **缺少 macOS 显示器变更事件监听（主因）**
   - `desktop/src-tauri/src/island_macos.rs`、`desktop/src-tauri/src/island.rs` 与 `desktop/src-tauri/src/lib.rs` 均未订阅 `NSApplicationDidChangeScreenParametersNotification`。
   - `sync_screen_info_cached` 仅在 `ensure_window`、`show_model`、`island_resize`、`island_screen_info` 时被动触发。拔掉 HDMI 瞬间，只要任务模型未变，Rust 侧完全无感知：`IslandScreenSnapshot` 保持旧外接屏几何、不推送 `island://screen`、不重算窗口位置。
   - 同时，即便在通知回调中立刻重定位，AppKit 内部对其他 `NSWindow` 的屏幕营救调整可能在同一通知派发周期内晚于自定义观察者执行；仅做单次同步重定位容易被 AppKit 随后的内部调整覆盖。

2. **`show_model()` 刷新了屏幕几何却从未重定位窗口**
   - `desktop/src-tauri/src/island.rs:369-384` 中，`show_model` 仅调用 `sync_screen_info_cached(app, window, true)` 更新缓存并推送 `island://screen`，随后直接 `window.show()`，**没有调用任何定位逻辑**。
   - 此外，`island_resize`（`desktop/src-tauri/src/island.rs:579-602`）的顺序是 `set_size` → `show()` → `set_position()`，窗口先在旧坐标显示再移动，且其 `sync_screen_info_cached(..., false)` 在 2 秒 TTL 内会命中旧屏幕缓存。

3. **前端 `lastSize` 去重吞掉了同尺寸跨屏的 `island_resize`**
   - `desktop/src/island.tsx:392, 421-425` 使用模块级 `let lastSize = ""` 对 `width x height` 去重。
   - 当岛处于展开态（宽恒为 `492px`），或前后两块屏均为无刘海屏（收起态宽恒为 `220px`、高恒为 `32px`）时，即便前端收到 `island://screen` 触发 `useLayoutEffect([phase, empty, screen])`，`reportSize` 也会命中 `key === lastSize` 直接返回，不再调用 `island_resize`，导致 Rust 侧永远不执行重定位。

4. **跨 DPI 场景下 Tauri `LogicalPosition` 坐标换算失真**
   - `desktop/src-tauri/src/island.rs:445, 599-601` 通过 `window.set_position(tauri::LogicalPosition::new(x, y))` 定位。
   - 在 macOS 上，Tauri/tao 将 `LogicalPosition` 转为 `PhysicalPosition` 时乘以**窗口当前记录的 `scale_factor()`**，随后再除以主屏 `backingScaleFactor` 换算回 Cocoa 点坐标。当从 `1x` 非 Retina HDMI 外接屏拔线切回 `2x` Retina MacBook 内建屏（或反向）时，切换瞬间窗口 `scale_factor` 与主屏 `backingScaleFactor` 不一致，会导致 `x` 被错误缩放（例如偏移半屏）或 `y` 偏离顶边。

---

## 2. 设计方案

### 2.1 原生 Cocoa 主屏顶边居中定位（消除跨 DPI 失真与 `visibleFrame` 夹取）

在 `desktop/src-tauri/src/island_macos.rs` 中新增：

1. **纯几何函数 `cocoa_top_center_point`**（跨平台可单测，不依赖 AppKit）：
   ```rust
   pub fn cocoa_top_center_point(
       screen_origin_x: f64,
       screen_origin_y: f64,
       screen_width: f64,
       screen_height: f64,
       window_width: f64,
   ) -> Option<(f64, f64)>
   ```
   - 输入主屏 `NSScreen.frame`（Cocoa 全局逻辑点坐标，左下角为原点，`+y` 向上）与窗口逻辑宽度 `window_width`。
   - 任意输入非有限值、`screen_width <= 0.0`、`screen_height <= 0.0` 或 `window_width < 0.0` 时返回 `None`。
   - 计算：`x = screen_origin_x + ((screen_width - window_width) / 2.0).max(0.0)`，`y = screen_origin_y + screen_height`（绝对顶边，与 `window_height` 无关）。

2. **原生定位函数 `position_window_at_primary_top`**（macOS 主线程执行）：
   ```rust
   pub fn position_window_at_primary_top<R: tauri::Runtime>(
       window: &tauri::WebviewWindow<R>,
       width_override: Option<f64>,
   ) -> bool
   ```
   - 检查 `window.ns_view()` 指针有效性（`< 0x1000` 为 `tauri::test::MockRuntime` 假指针，直接返回 `false` 供上层走 `LogicalPosition` 回退）。
   - 在主线程（当前在主线程则同步执行，否则 `window.run_on_main_thread`）读取 `NSScreen::screens(mtm).firstObject()?.frame()` 与 `ns_window.frame().size.width`（若调用方传入有限且 `> 0.0` 的 `width_override` 则优先使用该宽度，避免 `set_size` 刚下发时读到旧宽）。
   - 调用 `ns_window.setFrameTopLeftPoint(NSPoint::new(x, y))`：
     - 与 `NSScreen.frame` 使用同一套 Cocoa 全局点坐标系，**彻底绕过 `window.scale_factor()` 跨 DPI 失真**；
     - Apple 文档保证 `setFrameTopLeftPoint:` 不受 `constrainFrameRect:toScreen:` / `visibleFrame` 菜单栏夹取限制，确保紧贴屏幕绝对顶边 `y = 0`；
     - 不依赖窗口高度，`set_size` 改变高度后只需调用一次即可将顶边重新钉回绝对顶端。
   - 非 macOS 平台返回 `false`。

### 2.2 订阅 `NSApplicationDidChangeScreenParametersNotification` + 去抖尾随校正

1. **依赖约束（零新依赖树）**
   - `desktop/src-tauri/Cargo.toml` 在 `[target.'cfg(target_os = "macos")'.dependencies]` 下：
     - 显式声明 `block2 = "0.6"`（`Cargo.lock` 中已存在 `block2 0.6.2`）；
     - `objc2-app-kit` 增加 feature `"NSApplication"`（导出 `NSApplicationDidChangeScreenParametersNotification`）；
     - `objc2-foundation` 增加 features `"NSNotification"`, `"NSOperation"`, `"block2"`。
   - 不新增任何未在 `desktop/src-tauri/Cargo.lock` 中的外部依赖树。

2. **观察者守卫 `ScreenObserverGuard`（`desktop/src-tauri/src/island_macos.rs`）**
   - 参照 `desktop/src-tauri/src/app_nap.rs` 中 `AppNapGuard` 的所有权与线程安全模式：
     - `register_screen_change_observer<F: Fn() + Send + Sync + 'static>(callback: F) -> ScreenObserverGuard`
     - macOS 下通过 `NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(...)` 订阅 `NSApplicationDidChangeScreenParametersNotification`（`object: None`, `queue: None`），持有所返回的 opaque observer token，在 `Drop` 中调用 `removeObserver`。
     - 非 macOS 为空实现 stub。
   - 在 `desktop/src-tauri/src/lib.rs` 的 `.setup(...)` 中注册一次并通过 `app.manage(guard)` 随应用生命周期存活；即使用户中途关闭再开启灵动岛，观察者始终有效（窗口不存在时安全 no-op）。

3. **对账逻辑 `reconcile_island_screen` 与 250ms 尾随去抖（`desktop/src-tauri/src/island.rs`）**
   - `reconcile_island_screen<R: tauri::Runtime>(app: &tauri::AppHandle<R>)`：
     1. 获取 `ISLAND_WINDOW`，不存在则直接返回（no-op）。
     2. 调用 `sync_screen_info_cached(app, &window, true)`：强制绕过 2s TTL 缓存，立刻重探 `ScreenNotchInfo`、更新快照并在变化时推送 `island://screen`。
     3. 重新调用 `crate::island_macos::configure_notch_window(&window)`，防止显示器重排后窗口层级或 `collectionBehavior` 退化。
     4. 调用 `reposition_window(&window, &info, None)` 将窗口重新居中钉到新主屏绝对顶边。
     5. **严禁调用 `window.show()`**：若拔线时灵动岛处于空闲隐藏态，只刷新屏幕快照与隐藏窗口位置，绝不把空窗口弹出来。
   - `ScreenReconcileCoalescer`（基于 `AtomicU64` 代次计数，纯 Rust 可单测）：
     - 收到 `NSApplicationDidChangeScreenParametersNotification` 时，调用 `schedule_screen_reconcile(app)`：
       1. 立即执行一次 `reconcile_island_screen`（无感知延迟）；
       2. 递增代次 `token = coalescer.bump()`，在 `tauri::async_runtime::spawn` 中等待 `SCREEN_RECONCILE_TRAILING_DELAY`（`250ms`），若 `coalescer.is_latest(token)` 仍为真，则通过 `app.run_on_main_thread` 再执行一次 `reconcile_island_screen`。
     - 目的：一次 HDMI 拔插往往在 100ms 内连续触发多次通知，且 AppKit 内部对窗口的营救位移可能排在自定义观察者之后；立即 + 250ms 尾随校正既保证响应速度，又兜底吸收 AppKit 滞后的位置覆盖。

### 2.3 `show_model`、`island_resize` 与 `ensure_window` 统一走 `reposition_window`

- `ensure_window`：调用 `reposition_window(&window, &info, Some(initial_width))`。
- `show_model`：在 `sync_screen_info_cached(app, window, true)` 之后、`window.show()?` **之前**调用 `reposition_window(window, &info, None)`，确保隐藏期间拔掉 HDMI 后再次显示时绝不在旧坐标闪现。
- `island_resize`：调整顺序为 `set_size` → `sync_screen_info_cached(&app, &window, false)` → `reposition_window(&window, &info, Some(width))` → `window.show()`，先设尺寸与新位置再显示，消除旧坐标闪烁。

### 2.4 前端 `island://screen` 解除 `lastSize` 屏蔽（纵深防御）

- 在 `desktop/src/island.tsx` 的 `island://screen` 监听器中：
  - 当收到新屏幕几何且 `lastSize !== "0x0"`（即当前非隐藏态）时，将 `lastSize` 清空为 `""`，再执行 `setScreen(event.payload)`。
  - 效果：
    - 可见态下即使换屏前后 `(width, height)` 完全一致（例如展开态 `492px` 或两块无刘海屏均为 `220x32`），`useLayoutEffect([phase, empty, screen])` 仍会上报一次 `island_resize`，与 Rust 侧原生重定位构成双保险；
    - 隐藏态（`lastSize === "0x0"`）保持静默，不产生多余的 `island_resize(0, 0)` IPC。

---

## 3. 模块边界与文件清单

| 文件 | 变更内容 |
|---|---|
| `desktop/src-tauri/Cargo.toml` | macOS 依赖新增 `block2 = "0.6"`，启用 `objc2-app-kit` 的 `NSApplication` 与 `objc2-foundation` 的 `NSNotification`/`NSOperation`/`block2` |
| `desktop/src-tauri/src/island_macos.rs` | 新增 `cocoa_top_center_point`、`position_window_at_primary_top`、`ScreenObserverGuard`、`register_screen_change_observer` 及单元测试 |
| `desktop/src-tauri/src/island.rs` | 新增 `reposition_window`、`reconcile_island_screen`、`ScreenReconcileCoalescer`、`schedule_screen_reconcile`；修复 `ensure_window`/`show_model`/`island_resize` 定位与顺序；新增单元测试 |
| `desktop/src-tauri/src/lib.rs` | `.manage(island::ScreenReconcileCoalescer::new())`，macOS `.setup` 中注册 `register_screen_change_observer` 并 `.manage(guard)` |
| `desktop/src/island.tsx` | 收到 `island://screen` 且当前非 `"0x0"` 时重置 `lastSize = ""` |
| `desktop/src/island.test.tsx` | 补充 `island://screen` 变更（无刘海 ↔ 有刘海、同尺寸跨屏、隐藏态静默）回归测试 |

---

## 4. 验收标准

1. **Rust 单元测试全绿**（`cd yi-agent-rs && just desktop-rust-check`）：
   - `island_macos::tests` 覆盖 `cocoa_top_center_point`（MBP 14"、2560×1440 外接屏、窄屏夹取、非零原点、非法输入）及 `ScreenObserverGuard` 注册与释放；
   - `island::tests` 覆盖 `reconcile_island_screen` 强制穿透 2s TTL 并推送 `island://screen`、无窗口时安全 no-op、空快照时不破坏隐藏状态、`ScreenReconcileCoalescer` 仅允许最新代次执行；
   - 所有既有 `desktop/src-tauri` 测试保持全绿。
2. **前端类型检查与单元测试全绿**（`cd desktop && npx tsc --noEmit && npx vitest run src/island.test.tsx`）：
   - 覆盖 `island://screen` 触发紧凑宽度切换、同尺寸跨屏仍触发 `island_resize`、隐藏态不发多余 `0x0` 上报。
3. **macOS 实机验证场景**：
   - 外接 HDMI 设为/作为扩展或主屏显示灵动岛（收起态与展开态）→ 拔掉 HDMI 线 → 灵动岛立即自动回到 MacBook 内建屏顶部正中（`y = 0`）并贴合刘海（有刘海屏展开两翼、无刘海屏居中药丸）；
   - 灵动岛空闲隐藏时拔掉 HDMI 线 → 不凭空弹出窗口 → 随后启动任务时直接出现在新主屏顶部正中，无旧位置闪烁。
