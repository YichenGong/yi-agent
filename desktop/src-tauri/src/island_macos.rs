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
    // 先用 `ns_view` 做一次指针有效性判断，再取 `ns_window`：`ns_window()`
    // 内部会对 view 发 `window` 消息，遇到假指针时**在 Tauri 内部**就段错误，
    // 我们来不及拦。
    //
    // 为什么会有假指针：`tauri::test` 的 MockRuntime 用 `NonNull::from(&())`
    // 的地址（1）冒充 AppKit view。真实 AppKit 指针远高于 0x1000，用这个下界
    // 就能把单测里的 mock 窗口挡掉——对一个占位地址发 objc 消息必然 SIGSEGV。
    let Ok(ns_view_ptr) = window.ns_view() else {
        return;
    };
    if (ns_view_ptr as usize) < 0x1000 {
        return;
    }

    // AppKit 的 NSWindow 修改必须在主线程执行；若当前已在主线程直接配置，
    // 否则派发回主线程，避免后台线程触发 Main Thread Checker 或未定义行为。
    if objc2::MainThreadMarker::new().is_some() {
        apply_notch_window_config(window);
    } else {
        let win = window.clone();
        let _ = window.run_on_main_thread(move || {
            apply_notch_window_config(&win);
        });
    }
}

#[cfg(target_os = "macos")]
fn apply_notch_window_config<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    use objc2_app_kit::{NSMainMenuWindowLevel, NSWindow, NSWindowCollectionBehavior};

    let Ok(ns_window_ptr) = window.ns_window() else {
        return;
    };
    if ns_window_ptr.is_null() {
        return;
    }
    // SAFETY: 调用方已保证在主线程执行，Tauri 保证 `ns_window()` 返回有效的 `NSWindow`
    // 指针；只配置 level 与 collectionBehavior，不转移所有权。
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
    token: Option<
        objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
    >,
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
            let observer: &objc2::runtime::AnyObject = (&*token).as_ref();
            // SAFETY: `token` 由同进程 `addObserverForName:object:queue:usingBlock:` 返回。
            unsafe {
                center.removeObserver(observer);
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
        assert_eq!(cocoa_top_center_point(0.0, 0.0, 1512.0, 982.0, -10.0), None);
    }

    #[test]
    fn screen_observer_guard_registers_and_drops_cleanly() {
        let guard = register_screen_change_observer(|| {});
        drop(guard);
    }
}
