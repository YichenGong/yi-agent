//! Main-window sizing and window-state persistence for the desktop app.
//!
//! `tauri.conf.json` carries the default size, but a default tuned for a laptop
//! is wrong on a 3440x1440 ultrawide (too small) and a default tuned for a
//! desktop is wrong on a 1280x720 panel (does not fit). This module clamps the
//! configured size to the monitor's work area, and persists the user's last
//! window geometry to `<instance_home>/window-state.json` so a restart reopens
//! where they left it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Default opening size in logical pixels. Mirrors `tauri.conf.json`.
pub const DESIRED: (f64, f64) = (1280.0, 820.0);

/// Minimum size in logical pixels. Mirrors `tauri.conf.json`.
pub const MIN: (f64, f64) = (900.0, 600.0);

/// Largest fraction of the monitor work area the window may occupy.
const MAX_FRACTION: f64 = 0.9;

/// File name of the persisted geometry inside the instance home.
pub const WINDOW_STATE_FILE: &str = "window-state.json";

/// Debounce window for persisting drag/resize events, in milliseconds.
const SAVE_DEBOUNCE_MS: u64 = 400;

/// Process-wide monotonic origin the save deadline is measured from.
static SAVE_ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Latest deadline (milliseconds since [`SAVE_ORIGIN`]) at which the pending
/// save must run. Every `Moved`/`Resized` pushes it forward.
static SAVE_DEADLINE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the one background save task is currently waiting on the deadline.
static SAVE_TASK_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Logical-pixel geometry for the main window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub width: f64,
    pub height: f64,
    pub min_width: f64,
    pub min_height: f64,
}

/// Logical-pixel work area of one monitor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkArea {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The main window's last known geometry.
///
/// Persisted to `<instance_home>/window-state.json`. Coordinates are logical
/// pixels (macOS / Linux) or raw physical pixels (Windows, `physical: true`) —
/// Windows' per-monitor DPI scaling makes logical coordinates ambiguous across
/// monitors, so the file records which space it is in. A saved state is only
/// applied when it is finite, non-degenerate and anchored inside a currently
/// connected monitor's work area; otherwise the caller falls back to
/// [`fit_main_window`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SavedWindowState {
    pub width: f64,
    pub height: f64,
    pub x: f64,
    pub y: f64,
    pub maximized: bool,
    /// `true` when `x`/`y`/`width`/`height` are raw physical pixels (Windows).
    ///
    /// Defaults to `false` so state files written before this field existed
    /// keep loading as logical pixels.
    #[serde(default)]
    pub physical: bool,
}

impl Default for SavedWindowState {
    fn default() -> Self {
        Self {
            width: DESIRED.0,
            height: DESIRED.1,
            x: 0.0,
            y: 0.0,
            maximized: false,
            physical: false,
        }
    }
}

impl SavedWindowState {
    /// Validate against one monitor's work area and clamp the geometry into it.
    ///
    /// Returns `None` when the state cannot be trusted: non-finite or
    /// non-positive sizes, a work area that is itself unusable, or a window
    /// rectangle that does not overlap the work area at all (e.g. the monitor
    /// was unplugged).
    ///
    /// Membership is decided by rectangle overlap, not by requiring the
    /// top-left corner to be inside `work`: on Windows 10/11 DWM's invisible
    /// resize borders place a maximized window at about `(-8, -8)` and a
    /// left-edge-snapped window at a negative `x`, so a strict corner check
    /// would discard exactly the maximized/snapped states we most want to keep.
    pub fn clamp_to_work_area(
        &self,
        work: WorkArea,
        min_size: (f64, f64),
    ) -> Option<SavedWindowState> {
        let finite_positive = |v: f64| v.is_finite() && v > 0.0;
        if !finite_positive(self.width)
            || !finite_positive(self.height)
            || !self.x.is_finite()
            || !self.y.is_finite()
        {
            return None;
        }
        if !work.x.is_finite()
            || !work.y.is_finite()
            || !finite_positive(work.width)
            || !finite_positive(work.height)
        {
            return None;
        }

        // The window rectangle must overlap this monitor at all: a saved
        // position on a disconnected second display is rejected and the caller
        // re-fits. Overlap (rather than the top-left corner) keeps maximized
        // and edge-snapped Windows states whose top-left sits at the DWM
        // invisible-border offset (about `(-8, -8)`).
        let overlaps =
            |a_start: f64, a_end: f64, b_start: f64, b_end: f64| a_start < b_end && b_start < a_end;
        let within_work = overlaps(self.x, self.x + self.width, work.x, work.x + work.width)
            && overlaps(self.y, self.y + self.height, work.y, work.y + work.height);
        if !within_work {
            return None;
        }

        let min_w = min_size.0.min(work.width);
        let min_h = min_size.1.min(work.height);
        let width = self.width.min(work.width).max(min_w);
        let height = self.height.min(work.height).max(min_h);
        let max_x = work.x + work.width - width;
        let max_y = work.y + work.height - height;
        let x = self.x.clamp(work.x, max_x);
        let y = self.y.clamp(work.y, max_y);

        Some(SavedWindowState {
            width,
            height,
            x,
            y,
            maximized: self.maximized,
            physical: self.physical,
        })
    }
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
pub fn fit_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<()> {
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

/// `<instance home>/window-state.json`.
pub fn window_state_path(instance_home: &Path) -> PathBuf {
    instance_home.join(WINDOW_STATE_FILE)
}

/// Read the persisted window state. Missing, unreadable or malformed files
/// read as `None` — a bad state file must never stop the app from starting.
pub fn load_saved_window_state(path: &Path) -> Option<SavedWindowState> {
    let bytes = std::fs::read(path).ok()?;
    let state: SavedWindowState = serde_json::from_slice(&bytes).ok()?;
    let finite_positive = |v: f64| v.is_finite() && v > 0.0;
    (finite_positive(state.width)
        && finite_positive(state.height)
        && state.x.is_finite()
        && state.y.is_finite())
    .then_some(state)
}

/// Persist the window state atomically via [`crate::fs_atomic`].
pub fn save_saved_window_state(path: &Path, state: &SavedWindowState) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(state).map_err(std::io::Error::other)?;
    crate::fs_atomic::write_file_atomic(path, text.as_bytes())
}

/// Convert a physical monitor work area into logical pixels.
fn logical_work_area(position: (i32, i32), size: (u32, u32), scale: f64) -> Option<WorkArea> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    Some(WorkArea {
        x: f64::from(position.0) / scale,
        y: f64::from(position.1) / scale,
        width: f64::from(size.0) / scale,
        height: f64::from(size.1) / scale,
    })
}

/// Raw physical-pixel work area: no division by `scale`.
///
/// On a mixed-DPI Windows desktop there is no single scale factor to divide
/// by — dividing by the wrong monitor's scale is exactly what moved saved
/// windows onto the primary display. Physical pixels compare directly against
/// a physical save.
fn physical_work_area(position: (i32, i32), size: (u32, u32)) -> WorkArea {
    WorkArea {
        x: f64::from(position.0),
        y: f64::from(position.1),
        width: f64::from(size.0),
        height: f64::from(size.1),
    }
}

/// The physical-pixel work area and scale factor of one connected monitor.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MonitorGeometry {
    position: (i32, i32),
    size: (u32, u32),
    scale: f64,
}

/// The clamped state and the scale factor of the monitor it matched.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ResolvedState {
    state: SavedWindowState,
    scale: f64,
}

/// Minimum window size expressed in the same coordinate space as the saved state.
///
/// `MIN` is logical; a physical (Windows) state needs it scaled by the matched
/// monitor's `scale_factor()` so the minimum is the same physical size on a
/// 100% and a 200% display.
fn min_size_for(physical: bool, scale: f64) -> (f64, f64) {
    if physical && scale.is_finite() && scale > 0.0 {
        (MIN.0 * scale, MIN.1 * scale)
    } else {
        MIN
    }
}

/// Pick the first connected monitor that can hold `saved` (clamped), if any.
///
/// `saved.physical` decides the coordinate space: physical states clamp
/// against raw physical work areas with a scaled minimum and are restored with
/// `PhysicalPosition`/`PhysicalSize`; logical states keep the historical
/// logical-pixel behaviour.
fn resolve_saved_state_for_monitors(
    saved: SavedWindowState,
    monitors: &[MonitorGeometry],
) -> Option<ResolvedState> {
    monitors.iter().find_map(|monitor| {
        let work = if saved.physical {
            physical_work_area(monitor.position, monitor.size)
        } else {
            logical_work_area(monitor.position, monitor.size, monitor.scale)?
        };
        let min_size = min_size_for(saved.physical, monitor.scale);
        saved
            .clamp_to_work_area(work, min_size)
            .map(|state| ResolvedState {
                state,
                scale: monitor.scale,
            })
    })
}

/// Restore the saved geometry when it is valid for a connected monitor;
/// otherwise fall back to [`fit_main_window`].
///
/// Returns `Ok(true)` when a saved state was applied. Every failure path falls
/// back to the cosmetic fit rather than failing launch.
pub fn restore_or_fit_main_window<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> tauri::Result<bool> {
    use tauri::{LogicalPosition, LogicalSize, Manager, PhysicalPosition, PhysicalSize};

    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return Ok(false);
    };
    let Some(home) = crate::bridge::instance_home() else {
        fit_main_window(app)?;
        return Ok(false);
    };
    let Some(saved) = load_saved_window_state(&window_state_path(&home)) else {
        fit_main_window(app)?;
        return Ok(false);
    };
    let monitors: Vec<MonitorGeometry> = window
        .available_monitors()?
        .iter()
        .map(|monitor| {
            let work = monitor.work_area();
            MonitorGeometry {
                position: (work.position.x, work.position.y),
                size: (work.size.width, work.size.height),
                scale: monitor.scale_factor(),
            }
        })
        .collect();
    let Some(resolved) = resolve_saved_state_for_monitors(saved, &monitors) else {
        fit_main_window(app)?;
        return Ok(false);
    };
    let clamped = resolved.state;
    let min = min_size_for(clamped.physical, resolved.scale);
    let min_w = min.0.min(clamped.width);
    let min_h = min.1.min(clamped.height);

    if clamped.physical {
        // Physical pixels: move first so the per-monitor DPI switch happens on
        // the target monitor, then size in that monitor's physical space.
        window.set_min_size(Some(PhysicalSize::new(min_w, min_h)))?;
        window.set_position(PhysicalPosition::new(clamped.x, clamped.y))?;
        window.set_size(PhysicalSize::new(clamped.width, clamped.height))?;
    } else {
        window.set_min_size(Some(LogicalSize::new(min_w, min_h)))?;
        window.set_size(LogicalSize::new(clamped.width, clamped.height))?;
        window.set_position(LogicalPosition::new(clamped.x, clamped.y))?;
    }
    if clamped.maximized {
        window.maximize()?;
    }
    Ok(true)
}

/// Build a persistable state from raw OS geometry, refusing minimized windows.
///
/// Split from [`capture_window_state`] so the minimized guard is testable
/// without a runtime: on Windows, minimizing emits `Moved`/`Resized` with
/// `outer_position` around `(-32000, -32000)` while `inner_size` can still be
/// non-zero, and saving that would wipe the user's real geometry.
fn state_from_geometry(
    minimized: bool,
    scale: Option<f64>,
    position: Option<(i32, i32)>,
    size: Option<(u32, u32)>,
    maximized: bool,
) -> Option<SavedWindowState> {
    state_from_geometry_for_platform(cfg!(windows), minimized, scale, position, size, maximized)
}

/// Platform-parameterized [`state_from_geometry`].
///
/// `windows == true` stores raw physical pixels with `physical: true`: the OS
/// geometry Tauri reports is already physical, and dividing by the *current*
/// monitor's scale factor loses the window's monitor on a mixed-DPI desktop.
/// Other platforms keep dividing by `scale` (logical pixels, `physical: false`)
/// so their state files and behaviour are unchanged.
fn state_from_geometry_for_platform(
    windows: bool,
    minimized: bool,
    scale: Option<f64>,
    position: Option<(i32, i32)>,
    size: Option<(u32, u32)>,
    maximized: bool,
) -> Option<SavedWindowState> {
    if minimized {
        return None;
    }
    let (px, py) = position?;
    let (sw, sh) = size?;
    let state = if windows {
        SavedWindowState {
            width: f64::from(sw),
            height: f64::from(sh),
            x: f64::from(px),
            y: f64::from(py),
            maximized,
            physical: true,
        }
    } else {
        let scale = scale.filter(|s| *s > 0.0 && s.is_finite())?;
        SavedWindowState {
            width: f64::from(sw) / scale,
            height: f64::from(sh) / scale,
            x: f64::from(px) / scale,
            y: f64::from(py) / scale,
            maximized,
            physical: false,
        }
    };
    (state.width > 0.0 && state.height > 0.0).then_some(state)
}

/// Capture the main window's current geometry.
fn capture_window_state<R: tauri::Runtime>(
    window: &tauri::WebviewWindow<R>,
) -> Option<SavedWindowState> {
    state_from_geometry(
        window.is_minimized().unwrap_or(false),
        window.scale_factor().ok(),
        window.outer_position().ok().map(|p| (p.x, p.y)),
        window.inner_size().ok().map(|s| (s.width, s.height)),
        window.is_maximized().unwrap_or(false),
    )
}

/// Persist the main window geometry right now (no debounce).
fn save_main_window_state_now<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;

    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let Some(state) = capture_window_state(&window) else {
        return;
    };
    let Some(home) = crate::bridge::instance_home() else {
        return;
    };
    if let Err(err) = save_saved_window_state(&window_state_path(&home), &state) {
        eprintln!("[window] failed to save window state: {err}");
    }
}

/// Single-task debounce driver for bursty move/resize events.
///
/// `schedule` pushes a deadline forward and returns `true` only for the one
/// caller that claimed the lane and should spawn the background task. The task
/// then owns the lane: it sleeps until the newest deadline, saves once, and
/// releases the lane (re-checking the deadline so an event that landed while
/// the lane was being released is never lost).
///
/// The state is injected rather than read from the module statics so the
/// coalescing test can drive it without touching process-global state.
#[derive(Debug)]
struct SaveDebounce<'a> {
    deadline_ms: &'a std::sync::atomic::AtomicU64,
    task_running: &'a std::sync::atomic::AtomicBool,
    debounce_ms: u64,
}

impl<'a> SaveDebounce<'a> {
    fn new(
        deadline_ms: &'a std::sync::atomic::AtomicU64,
        task_running: &'a std::sync::atomic::AtomicBool,
        debounce_ms: u64,
    ) -> Self {
        Self {
            deadline_ms,
            task_running,
            debounce_ms,
        }
    }

    /// Record a new event. Returns `true` when the caller must spawn the one
    /// background task; `false` when a task is already waiting and the deadline
    /// was merely pushed forward.
    fn schedule(&self, now_ms: u64) -> bool {
        // Dekker 式交接：写 deadline 与抢占 lane 必须都是 SeqCst，否则
        // `wait_to_save` 在释放 lane 后仍可能读到旧 deadline，两边同时认为
        // 对方会负责保存/重睡，造成丢事件。`fetch_max` 防止并发 schedule
        // 用较旧的 `now_ms` 把已推进的 deadline 写回去。
        self.deadline_ms.fetch_max(
            now_ms.saturating_add(self.debounce_ms),
            std::sync::atomic::Ordering::SeqCst,
        );
        !self
            .task_running
            .swap(true, std::sync::atomic::Ordering::SeqCst)
    }

    /// Background task body: sleep until the deadline is stable, then save once.
    ///
    /// Lane protocol: while the deadline is in the future the task keeps the
    /// lane (so `schedule` only moves the deadline and never spawns). Once the
    /// deadline is reached it releases the lane, then re-reads the deadline:
    /// an event that landed before the release saw the lane held (no spawn) and
    /// is reclaimed here; an event that lands after the release sees the lane
    /// free and spawns a fresh task (which saves again), so no event is lost
    /// and the lane is never left held without a task.
    async fn wait_to_save<Now, Sleep, SleepFut, Save>(&self, now_ms: Now, sleep: Sleep, save: Save)
    where
        Now: Fn() -> u64,
        Sleep: Fn(std::time::Duration) -> SleepFut,
        SleepFut: std::future::Future<Output = ()>,
        Save: Fn(),
    {
        loop {
            let deadline = self.deadline_ms.load(std::sync::atomic::Ordering::SeqCst);
            let now = now_ms();
            if deadline > now {
                sleep(std::time::Duration::from_millis(deadline - now)).await;
                continue;
            }
            // Deadline reached. A newer event may have pushed the deadline
            // forward while the lane was held: keep holding and sleep again.
            if self.deadline_ms.load(std::sync::atomic::Ordering::SeqCst) > deadline {
                continue;
            }
            self.task_running
                .store(false, std::sync::atomic::Ordering::SeqCst);
            if self.deadline_ms.load(std::sync::atomic::Ordering::SeqCst) > deadline {
                // An event landed between the check and the release: it saw
                // the lane held and did not spawn, so take the lane back and
                // keep waiting. If a fresh task already claimed the lane, let
                // it finish this round instead.
                if self
                    .task_running
                    .swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    return;
                }
                continue;
            }
            save();
            return;
        }
    }
}

/// Schedule a debounced save: bursty move/resize events coalesce into one
/// background task that persists the window state once, 400 ms after the last
/// event.
fn schedule_window_state_save<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let debounce = SaveDebounce::new(&SAVE_DEADLINE_MS, &SAVE_TASK_RUNNING, SAVE_DEBOUNCE_MS);
    let origin = *SAVE_ORIGIN.get_or_init(std::time::Instant::now);
    let now_ms = move || u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX);
    if !debounce.schedule(now_ms()) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        debounce
            .wait_to_save(
                now_ms,
                |duration| tokio::time::sleep(duration),
                || save_main_window_state_now(&app),
            )
            .await;
    });
}

/// Watch the main window and persist its geometry on move / resize / close.
///
/// Move and resize events are debounced (400 ms) so dragging does not write on
/// every frame; closing flushes immediately so the last position is not lost.
pub fn track_main_window_state<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;

    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let app = app.clone();
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => {
            schedule_window_state_save(&app);
        }
        tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed => {
            save_main_window_state_now(&app);
        }
        _ => {}
    });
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

/// Bring the main window back: Dock click on macOS, a second launch elsewhere.
///
/// `unminimize` first so a minimized window actually returns; `show` and
/// `set_focus` failures are logged, not propagated: the single-instance
/// callback and `App::run`'s callback have no way to surface them and a window
/// that is visible but unfocused is still usable.
pub fn reveal_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;

    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        eprintln!("[window] reveal: no {MAIN_WINDOW} window to show");
        return;
    };
    if let Err(err) = window.unminimize() {
        eprintln!("[window] unminimize failed: {err}");
    }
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

    /// 窗口拖拽/缩放的高频事件必须合并成**一个**后台任务、**一次**落盘。
    ///
    /// 驱动的是生产代码同一条 [`SaveDebounce`] 路径，只把时钟和 sleep 换成
    /// 假实现：`schedule` 返回 `true` 的次数 == 生产里 `spawn` 的次数；第一次
    /// `sleep` 内部注入 burst 剩余事件（模拟后台任务已经开始睡后才到达的拖拽
    /// 帧），断言 10 次与 500 次连续触发都只启动 1 个任务、只落盘 1 次。
    #[test]
    fn schedule_save_coalesces_burst_into_single_task() {
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

        // `step` 让 burst 都落在第一次 sleep 的窗口内：10 次 * 40ms = 360ms，
        // 500 次 * 1ms = 499ms（略超 400ms 也没关系，只是多睡一轮）。
        for (burst, step) in [(10usize, 40u64), (500usize, 1u64)] {
            let deadline = AtomicU64::new(0);
            let running = AtomicBool::new(false);
            let debounce = SaveDebounce::new(&deadline, &running, SAVE_DEBOUNCE_MS);
            let clock = AtomicU64::new(0);
            let tasks_started = AtomicUsize::new(0);
            let saves = AtomicUsize::new(0);
            let sleeps = AtomicUsize::new(0);

            // t = 0：burst 的第一个事件，这一下才应启动后台任务。
            if debounce.schedule(0) {
                tasks_started.fetch_add(1, Ordering::SeqCst);
            }

            let now = || clock.load(Ordering::SeqCst);
            let sleep = |requested: std::time::Duration| {
                let start = clock.load(Ordering::SeqCst);
                if sleeps.fetch_add(1, Ordering::SeqCst) == 0 {
                    // 后台任务已经睡下之后，拖拽还在继续：补上 burst 剩余事件，
                    // 它们只能推后 deadline，不能另起任务。
                    for i in 1..burst {
                        let t = start + (i as u64) * step;
                        clock.store(t, Ordering::SeqCst);
                        if debounce.schedule(t) {
                            tasks_started.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
                // sleep 在它被请求的那个截止时刻醒来（真实时间下事件发生在睡眠
                // 途中，不会把这次 sleep 一起推迟）。
                let requested_ms = u64::try_from(requested.as_millis()).unwrap_or(u64::MAX);
                let woke = start.saturating_add(requested_ms);
                let current = clock.load(Ordering::SeqCst);
                clock.store(woke.max(current), Ordering::SeqCst);
                std::future::ready(())
            };
            let save = || {
                saves.fetch_add(1, Ordering::SeqCst);
            };

            tauri::async_runtime::block_on(debounce.wait_to_save(now, sleep, save));

            assert_eq!(
                tasks_started.load(Ordering::SeqCst),
                1,
                "{burst}-event burst must start exactly one background task"
            );
            assert_eq!(
                saves.load(Ordering::SeqCst),
                1,
                "{burst}-event burst must persist the window state exactly once"
            );
            let last_event = ((burst - 1) as u64) * step;
            assert_eq!(
                deadline.load(Ordering::SeqCst),
                last_event + SAVE_DEBOUNCE_MS,
                "deadline must track the last event of the burst"
            );
            // 每次 sleep 至少推进到请求的截止时刻（10 次 burst 恰好 2 次 sleep）。
            assert!(
                sleeps.load(Ordering::SeqCst) >= 2,
                "burst must re-wait for the pushed-forward deadline"
            );
            assert!(
                !running.load(Ordering::SeqCst),
                "the lane must be released once the coalesced save ran"
            );

            // 第一轮落盘之后又来一个事件：lane 必须可复用，再起一个任务、
            // 再落盘一次（而不是永久卡在 running=true）。
            let t = clock.load(Ordering::SeqCst) + 1;
            clock.store(t, Ordering::SeqCst);
            assert!(
                debounce.schedule(t),
                "an event after the save must claim the lane again"
            );
            tasks_started.fetch_add(1, Ordering::SeqCst);
            tauri::async_runtime::block_on(debounce.wait_to_save(now, sleep, save));
            assert_eq!(tasks_started.load(Ordering::SeqCst), 2);
            assert_eq!(saves.load(Ordering::SeqCst), 2);
            assert!(!running.load(Ordering::SeqCst));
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

    /// Saved state must survive the JSON round trip with every field present;
    /// the file format is user-visible and must stay stable across upgrades.
    #[test]
    fn saved_window_state_round_trips_through_json() {
        let state = SavedWindowState {
            width: 1200.0,
            height: 800.0,
            x: 120.0,
            y: 80.0,
            maximized: true,
            physical: false,
        };
        let text = serde_json::to_string(&state).expect("must serialize");
        let parsed: SavedWindowState = serde_json::from_str(&text).expect("must parse");
        assert_eq!(parsed, state);
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        for key in ["width", "height", "x", "y", "maximized", "physical"] {
            assert!(value.get(key).is_some(), "missing `{key}`: {text}");
        }
    }

    /// State files written before the mixed-DPI fix have no `physical` field;
    /// they must keep loading (as logical pixels) instead of resetting the
    /// window on upgrade.
    #[test]
    fn saved_window_state_deserializes_legacy_without_physical_field() {
        let legacy = r#"{"width":1200.0,"height":800.0,"x":120.0,"y":80.0,"maximized":true}"#;
        let parsed: SavedWindowState =
            serde_json::from_str(legacy).expect("legacy JSON must keep parsing");
        assert_eq!(
            parsed,
            SavedWindowState {
                width: 1200.0,
                height: 800.0,
                x: 120.0,
                y: 80.0,
                maximized: true,
                physical: false,
            }
        );
        assert!(!parsed.physical, "legacy states are logical pixels");
    }

    /// 混合 DPI：主屏 1920x1080@1.0（x 0..1920）与副屏 3840x2160@2.0
    /// （x 1920..5760）。窗口在副屏上必须按**物理像素**保存与恢复，否则
    /// 逻辑坐标会被 Tauri 用当前/主屏的缩放重算，一恢复就跳回主屏。
    #[test]
    fn mixed_dpi_windows_physical_save_and_restore_preserves_secondary_monitor() {
        let saved = state_from_geometry_for_platform(
            true,
            false,
            Some(2.0),
            Some((2000, 100)),
            Some((1600, 1000)),
            false,
        )
        .expect("a visible window must be captured");
        assert!(saved.physical, "Windows stores raw physical pixels");
        assert_eq!(
            (saved.x, saved.y, saved.width, saved.height),
            (2000.0, 100.0, 1600.0, 1000.0),
            "physical coordinates must be stored verbatim, never divided by scale"
        );

        let monitors = [
            MonitorGeometry {
                position: (0, 0),
                size: (1920, 1080),
                scale: 1.0,
            },
            MonitorGeometry {
                position: (1920, 0),
                size: (3840, 2160),
                scale: 2.0,
            },
        ];
        let matched = resolve_saved_state_for_monitors(saved, &monitors)
            .expect("the saved window overlaps the secondary monitor");
        let restored = matched.state;
        assert!(
            restored.x >= 1920.0,
            "must stay on the secondary monitor, not jump to primary: {restored:?}"
        );
        assert_eq!((restored.x, restored.y), (2000.0, 100.0));
        assert!(restored.physical, "physical flag must survive restore");
        assert_eq!(
            matched.scale, 2.0,
            "the matched monitor's scale factor drives the physical minimum"
        );
        // MIN is logical 900x600 → 1800x1200 physical on a 200% display.
        assert_eq!((restored.width, restored.height), (1800.0, 1200.0));
    }

    /// 逻辑像素（macOS/Linux，以及 Windows 上旧版 `physical: false` 的状态）
    /// 仍按各自显示器的缩放换算 work_area，并用未缩放的 logical MIN 钳位。
    #[test]
    fn resolve_keeps_logical_coordinates_for_non_physical_state() {
        let saved = state_from_geometry_for_platform(
            false,
            false,
            Some(2.0),
            Some((240, 160)),
            Some((2400, 1600)),
            false,
        )
        .expect("a visible window must be captured");
        assert!(!saved.physical);
        assert_eq!(
            (saved.x, saved.y, saved.width, saved.height),
            (120.0, 80.0, 1200.0, 800.0)
        );

        let monitors = [MonitorGeometry {
            position: (0, 0),
            size: (2880, 1800),
            scale: 2.0,
        }];
        let matched =
            resolve_saved_state_for_monitors(saved, &monitors).expect("state must fit the monitor");
        assert_eq!((matched.state.x, matched.state.y), (120.0, 80.0));
        assert_eq!((matched.state.width, matched.state.height), (1200.0, 800.0));
        assert!(!matched.state.physical);
        assert_eq!(matched.scale, 2.0);
    }

    /// 物理 work area 是原始像素，绝不能除以缩放（混合 DPI 下除以哪块屏的
    /// 缩放都不对）。
    #[test]
    fn physical_work_area_keeps_raw_pixels_without_dividing_by_scale() {
        let work = physical_work_area((1920, 0), (3840, 2160));
        assert_eq!(
            work,
            WorkArea {
                x: 1920.0,
                y: 0.0,
                width: 3840.0,
                height: 2160.0,
            }
        );
    }

    #[test]
    fn saved_window_state_clamps_to_a_smaller_work_area() {
        let work = WorkArea {
            x: 0.0,
            y: 25.0,
            width: 1440.0,
            height: 875.0,
        };
        let saved = SavedWindowState {
            width: 1600.0,
            height: 1000.0,
            x: 100.0,
            y: 100.0,
            maximized: false,
            physical: false,
        };
        let clamped = saved
            .clamp_to_work_area(work, MIN)
            .expect("overlapping state must be accepted");
        assert_eq!(clamped.width, work.width);
        assert_eq!(clamped.height, work.height);
        assert_eq!(clamped.x, 0.0);
        assert_eq!(clamped.y, 25.0);
        assert!(!clamped.maximized);
    }

    #[test]
    fn saved_window_state_clamps_position_into_the_work_area() {
        let work = WorkArea {
            x: 0.0,
            y: 25.0,
            width: 1440.0,
            height: 875.0,
        };
        let saved = SavedWindowState {
            width: 1200.0,
            height: 800.0,
            x: 400.0,
            y: 200.0,
            maximized: false,
            physical: false,
        };
        let clamped = saved.clamp_to_work_area(work, MIN).expect("must fit");
        assert_eq!(clamped.width, 1200.0);
        assert_eq!(clamped.height, 800.0);
        assert_eq!(clamped.x, 240.0);
        assert_eq!(clamped.y, 100.0);
    }

    #[test]
    fn saved_window_state_keeps_a_fitting_state_untouched() {
        let work = WorkArea {
            x: 0.0,
            y: 0.0,
            width: 3440.0,
            height: 1410.0,
        };
        let saved = SavedWindowState {
            width: 1280.0,
            height: 820.0,
            x: 100.0,
            y: 100.0,
            maximized: true,
            physical: false,
        };
        let clamped = saved.clamp_to_work_area(work, MIN).expect("must fit");
        assert_eq!(clamped, saved);
    }

    /// Windows maximized/left-snapped windows report a negative top-left corner
    /// (DWM invisible resize borders, about `(-8, -8)`). The overlap check must
    /// keep them and clamp the restored position into the work area instead of
    /// rejecting them and falling back to `fit_main_window`.
    #[test]
    fn saved_window_state_accepts_maximized_and_snapped_negative_coordinates() {
        let work = WorkArea {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 900.0,
        };
        let maximized = SavedWindowState {
            width: 1456.0,
            height: 916.0,
            x: -8.0,
            y: -8.0,
            maximized: true,
            physical: false,
        };
        let clamped = maximized
            .clamp_to_work_area(work, MIN)
            .expect("maximized state at (-8, -8) must be accepted");
        assert_eq!(clamped.x, 0.0);
        assert_eq!(clamped.y, 0.0);
        assert_eq!(clamped.width, work.width);
        assert_eq!(clamped.height, work.height);
        assert!(clamped.maximized, "maximized flag must survive restore");

        let snapped = SavedWindowState {
            width: 720.0,
            height: 900.0,
            x: -8.0,
            y: 0.0,
            maximized: false,
            physical: false,
        };
        let clamped = snapped
            .clamp_to_work_area(work, MIN)
            .expect("left-snapped state at x = -8 must be accepted");
        assert_eq!(clamped.x, 0.0);
        assert!(!clamped.maximized);
    }

    /// Windows reports `outer_position` around `(-32000, -32000)` while
    /// minimized; that geometry must never be captured or persisted.
    ///
    /// Pinned to the logical (non-Windows) coordinate space so the assertion is
    /// platform-independent: on Windows the same helper stores physical pixels.
    #[test]
    fn minimized_window_state_is_not_captured() {
        assert_eq!(
            state_from_geometry_for_platform(
                false,
                true,
                Some(1.0),
                Some((-32000, -32000)),
                Some((1200, 800)),
                false
            ),
            None,
            "minimized window must not overwrite the saved geometry"
        );
        let normal = state_from_geometry_for_platform(
            false,
            false,
            Some(2.0),
            Some((240, 160)),
            Some((2400, 1600)),
            true,
        )
        .expect("visible window must be captured");
        assert_eq!(
            normal,
            SavedWindowState {
                width: 1200.0,
                height: 800.0,
                x: 120.0,
                y: 80.0,
                maximized: true,
                physical: false,
            }
        );
    }

    #[test]
    fn saved_window_state_rejects_off_screen_coordinates() {
        let work = WorkArea {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 900.0,
        };
        for (x, y) in [(5000.0, 100.0), (-2000.0, 100.0), (100.0, 4000.0)] {
            let saved = SavedWindowState {
                width: 1200.0,
                height: 800.0,
                x,
                y,
                maximized: false,
                physical: false,
            };
            assert!(
                saved.clamp_to_work_area(work, MIN).is_none(),
                "off-screen coordinate ({x}, {y}) must be rejected"
            );
        }
    }

    #[test]
    fn saved_window_state_rejects_non_finite_and_empty_geometry() {
        let work = WorkArea {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 900.0,
        };
        for saved in [
            SavedWindowState {
                width: f64::NAN,
                ..SavedWindowState::default()
            },
            SavedWindowState {
                height: f64::INFINITY,
                ..SavedWindowState::default()
            },
            SavedWindowState {
                width: 0.0,
                ..SavedWindowState::default()
            },
            SavedWindowState {
                x: f64::NEG_INFINITY,
                ..SavedWindowState::default()
            },
        ] {
            assert!(
                saved.clamp_to_work_area(work, MIN).is_none(),
                "invalid geometry must be rejected: {saved:?}"
            );
        }
    }

    #[test]
    fn window_state_file_round_trips_through_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = window_state_path(dir.path());
        let state = SavedWindowState {
            width: 1280.0,
            height: 820.0,
            x: 40.0,
            y: 60.0,
            maximized: false,
            physical: false,
        };
        save_saved_window_state(&path, &state).expect("save must succeed");
        assert!(path.is_file());
        assert_eq!(load_saved_window_state(&path), Some(state));

        let stray: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != WINDOW_STATE_FILE)
            .collect();
        assert!(stray.is_empty(), "temp files leaked: {stray:?}");
    }

    #[test]
    fn corrupt_window_state_file_reads_as_none() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = window_state_path(dir.path());
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(load_saved_window_state(&path), None);
        assert_eq!(
            load_saved_window_state(&dir.path().join("missing.json")),
            None
        );
    }

    /// 两个版本号的唯一真源：`Cargo.toml` 与 `tauri.conf.json`。漂移时这里直接变红。
    #[test]
    fn crate_version_matches_tauri_conf() {
        let raw = include_str!("../tauri.conf.json");
        let config: serde_json::Value = serde_json::from_str(raw).expect("valid tauri.conf.json");
        assert_eq!(
            config["version"].as_str(),
            Some(env!("CARGO_PKG_VERSION")),
            "Cargo.toml version must match tauri.conf.json"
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
