//! Main-window sizing for the desktop app.
//!
//! `tauri.conf.json` carries the default size, but a default tuned for a laptop
//! is wrong on a 3440x1440 ultrawide (too small) and a default tuned for a
//! desktop is wrong on a 1280x720 panel (does not fit). This module clamps the
//! configured size to the monitor's work area once, at startup, so the window
//! always opens usable and centred.

/// Default opening size in logical pixels. Mirrors `tauri.conf.json`.
pub const DESIRED: (f64, f64) = (1280.0, 820.0);

/// Minimum size in logical pixels. Mirrors `tauri.conf.json`.
pub const MIN: (f64, f64) = (900.0, 600.0);

/// Largest fraction of the monitor work area the window may occupy.
const MAX_FRACTION: f64 = 0.9;

/// Logical-pixel geometry for the main window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub width: f64,
    pub height: f64,
    pub min_width: f64,
    pub min_height: f64,
}

pub fn fit_to_work_area(
    desired: (f64, f64),
    min_size: (f64, f64),
    work_area: (f64, f64),
    scale: f64,
) -> Fit {
    // An unusable scale factor means we cannot compare physical pixels to the
    // logical ones the window API takes; keep the configured size rather than
    // guessing (a wrong guess would open the window off-screen).
    if !scale.is_finite() || scale <= 0.0 {
        return Fit {
            width: desired.0,
            height: desired.1,
            min_width: min_size.0,
            min_height: min_size.1,
        };
    }

    let work_w = work_area.0 / scale;
    let work_h = work_area.1 / scale;

    // A work area smaller than the minimum relaxes the minimum: opening a
    // window wider than the screen would be worse than a cramped one.
    let min_w = min_size.0.min(work_w);
    let min_h = min_size.1.min(work_h);

    Fit {
        // `clamp` order matters: cap by the work area first, then lift to the
        // minimum, so a tiny screen yields the minimum rather than a negative
        // or inverted range.
        width: desired.0.min(work_w * MAX_FRACTION).max(min_w),
        height: desired.1.min(work_h * MAX_FRACTION).max(min_h),
        min_width: min_w,
        min_height: min_h,
    }
}

/// Resize and centre the main window once, at startup.
///
/// Configuration already gives the window its default size; this only corrects
/// it for the monitor it landed on. Call it exactly once — re-running it after
/// the user has dragged the window would fight them.
///
/// Every "cannot measure" path returns `Ok(())` on purpose: the configured
/// size is a fine fallback, and a window that is merely smaller than ideal is
/// not a reason to fail launch.
pub fn fit_main_window(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::{LogicalSize, Manager};

    let Some(window) = app.get_webview_window("main") else {
        return Ok(());
    };
    let Some(monitor) = window.current_monitor()? else {
        return Ok(());
    };

    let work = monitor.work_area().size;
    let fit = fit_to_work_area(
        DESIRED,
        MIN,
        (f64::from(work.width), f64::from(work.height)),
        monitor.scale_factor(),
    );

    window.set_min_size(Some(LogicalSize::new(fit.min_width, fit.min_height)))?;
    window.set_size(LogicalSize::new(fit.width, fit.height))?;
    window.center()?;
    Ok(())
}

/// The label of the one window that hides instead of closing.
pub const MAIN_WINDOW: &str = "main";

/// Whether a `CloseRequested` on `label` should hide the window.
///
/// Split out from [`hide_on_close`] so the rule is testable without a runtime:
/// `CloseRequestApi` cannot be constructed outside the framework.
pub fn hide_on_close_is_our_window(label: &str) -> bool {
    label == MAIN_WINDOW
}

/// Hide the window instead of closing it, so the app keeps running in the Dock.
///
/// The window object survives — nothing is destroyed — which is why the
/// webview keeps its React state (scroll position, streamed transcript, the
/// draft in the composer) across the hide/show cycle.
///
/// Only `main` is handled; any other window keeps the framework default. A
/// failed `hide` is logged rather than propagated: the close was already
/// prevented, and a window that stays visible is better than a crash.
#[cfg(target_os = "macos")]
pub fn hide_on_close<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
    api: &tauri::CloseRequestApi,
) {
    use tauri::Manager;

    if !hide_on_close_is_our_window(label) {
        return;
    }
    api.prevent_close();
    match app.get_webview_window(label) {
        Some(window) => {
            if let Err(err) = window.hide() {
                eprintln!("[window] hide failed: {err}");
            }
        }
        None => eprintln!("[window] close requested for a missing window: {label}"),
    }
}

/// Bring the main window back after the user clicks the Dock icon.
///
/// Called only when macOS reports no visible windows, so this never fights a
/// window the user already has in front. `show` and `set_focus` failures are
/// logged, not propagated: `App::run`'s callback has no way to surface them and
/// a window that is visible but unfocused is still usable.
#[cfg(target_os = "macos")]
pub fn reveal_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;

    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        eprintln!("[window] reopen: no {MAIN_WINDOW} window to show");
        return;
    };
    if let Err(err) = window.show() {
        eprintln!("[window] show failed: {err}");
    }
    if let Err(err) = window.set_focus() {
        eprintln!("[window] focus failed: {err}");
    }
}

/// The window-visibility policy, wired to the app's event loop.
///
/// Kept as a named function so a test can drive the real policy instead of
/// re-writing the match. `lib.rs` does nothing but forward to it.
#[cfg(target_os = "macos")]
pub fn handle_run_event<R: tauri::Runtime>(app: &tauri::AppHandle<R>, event: &tauri::RunEvent) {
    match event {
        tauri::RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::CloseRequested { api, .. },
            ..
        } => hide_on_close(app, label, api),
        // `has_visible_windows == true` means the app is merely behind
        // another one: macOS already brings it forward, and calling `show()`
        // there would steal focus the user is in the middle of moving.
        tauri::RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => reveal_main_window(app),
        _ => {}
    }
}

/// Windows / Linux 的关闭策略：关主窗口就是彻底退出，不留无界面进程。
///
/// 与 macOS 的「隐藏到 Dock」不同，Windows/Linux 没有 Dock 与 `Reopen` 事件，
/// 隐藏主窗口只会留下一个用户再也点不出来的后台进程（还带着 sidecar 与浮窗）。
/// 所以在主窗口收到 `CloseRequested` 时：
/// 1. 销毁灵动岛浮窗（如果存在）——它是独立窗口，不随主窗口一起关；
/// 2. `begin_shutdown` 先禁止槽位重生，再 `kill_all_slots` 真正杀掉 sidecar
///    （与 `lib.rs` 的 `ExitRequested` 处理重复调用是幂等的）；
/// 3. `app.exit(0)` 结束事件循环。
///
/// 不拦截关闭（不调用 `prevent_close`），系统照常销毁主窗口。
#[cfg(not(target_os = "macos"))]
pub fn handle_run_event<R: tauri::Runtime>(app: &tauri::AppHandle<R>, event: &tauri::RunEvent) {
    use tauri::Manager;

    match event {
        tauri::RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::CloseRequested { .. },
            ..
        } if hide_on_close_is_our_window(label) => {
            if let Some(island) = app.get_webview_window(crate::island::ISLAND_WINDOW) {
                if let Err(err) = island.destroy() {
                    eprintln!("[window] failed to destroy island window: {err}");
                }
            }
            crate::bridge::begin_shutdown(app);
            crate::bridge::kill_all_slots(app);
            app.exit(0);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compare geometry with a tolerance: `work * 0.9` is exact for today's
    /// test inputs, but the tests should not depend on that.
    #[track_caller]
    fn assert_fit(actual: Fit, width: f64, height: f64, min_width: f64, min_height: f64) {
        const EPS: f64 = 1e-6;
        let expected = Fit {
            width,
            height,
            min_width,
            min_height,
        };
        let close = (actual.width - expected.width).abs() < EPS
            && (actual.height - expected.height).abs() < EPS
            && (actual.min_width - expected.min_width).abs() < EPS
            && (actual.min_height - expected.min_height).abs() < EPS;
        assert!(close, "expected {expected:?}, got {actual:?}");
    }

    #[test]
    fn keeps_the_default_size_on_a_large_display() {
        let fit = fit_to_work_area(DESIRED, MIN, (3440.0, 1410.0), 1.0);
        assert_fit(fit, 1280.0, 820.0, 900.0, 600.0);
    }

    #[test]
    fn converts_physical_work_area_with_the_scale_factor() {
        // 2880x1800 physical at scale 2 is 1440x900 logical: the height cap
        // binds (900 * 0.9 = 810) while the width fits (1280 <= 1296).
        let fit = fit_to_work_area(DESIRED, MIN, (2880.0, 1800.0), 2.0);
        assert_fit(fit, 1280.0, 810.0, 900.0, 600.0);
    }

    #[test]
    fn shrinks_to_ninety_percent_of_a_small_work_area() {
        let fit = fit_to_work_area(DESIRED, MIN, (1280.0, 720.0), 1.0);
        assert_fit(fit, 1152.0, 648.0, 900.0, 600.0);
    }

    #[test]
    fn never_opens_below_the_minimum_even_on_a_tiny_work_area() {
        // A work area smaller than the minimum relaxes the minimum to the work
        // area itself, so the window is never larger than the screen.
        let fit = fit_to_work_area(DESIRED, MIN, (800.0, 600.0), 1.0);
        assert_fit(fit, 800.0, 600.0, 800.0, 600.0);
    }

    #[test]
    fn falls_back_to_the_configured_size_without_a_usable_scale() {
        for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let fit = fit_to_work_area(DESIRED, MIN, (1280.0, 720.0), scale);
            assert_fit(fit, 1280.0, 820.0, 900.0, 600.0);
        }
    }

    /// The hide-on-close rule matches exactly the main window label and no
    /// other. This covers the label predicate only; the actual hide/show path
    /// is exercised by the `close_hides_window` integration test and by manual
    /// acceptance.
    #[test]
    fn hide_on_close_only_applies_to_the_main_window() {
        assert!(hide_on_close_is_our_window("main"));
        assert!(!hide_on_close_is_our_window("other"));
    }

    /// 主窗口不得锁死深色外观。
    ///
    /// `theme: "Dark"` 会把 macOS 的 `NSWindow.appearance` 钉死，于是 WKWebView 里的
    /// `prefers-color-scheme` **永远**报深色——前端的「跟随系统」再正确也读不到系统
    /// 真实外观。`backgroundColor` 同理：浅色系统下会在首帧前闪一下黑底。
    ///
    /// 断言的是**提交进仓库的那份 JSON**，因为它就是打包进应用的配置；改回硬编码
    /// 会让这条测试直接变红，而不是等到用户报告「自动档没反应」。
    #[test]
    fn main_window_does_not_lock_theme_so_prefers_color_scheme_follows_os() {
        let raw = include_str!("../tauri.conf.json");
        let config: serde_json::Value = serde_json::from_str(raw).expect("valid tauri.conf.json");
        let win = &config["app"]["windows"][0];
        assert!(
            win.get("theme").is_none(),
            "locking window.theme breaks prefers-color-scheme auto theme"
        );
        assert!(
            win.get("backgroundColor").is_none(),
            "hardcoding a dark backgroundColor flashes black under light OS appearance"
        );
    }

    /// Guards the one thing two sources of truth can silently disagree on: the
    /// config opens the window, `fit_main_window` then resizes it. A mismatch
    /// shows up as a visible jump at launch.
    #[test]
    fn config_matches_the_constants() {
        let raw = include_str!("../tauri.conf.json");
        let config: serde_json::Value = serde_json::from_str(raw).expect("valid tauri.conf.json");
        let win = &config["app"]["windows"][0];

        assert_eq!(win["width"].as_f64(), Some(DESIRED.0), "width");
        assert_eq!(win["height"].as_f64(), Some(DESIRED.1), "height");
        assert_eq!(win["minWidth"].as_f64(), Some(MIN.0), "minWidth");
        assert_eq!(win["minHeight"].as_f64(), Some(MIN.1), "minHeight");
        assert_eq!(win["center"].as_bool(), Some(true), "center");
    }
}
