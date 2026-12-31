//! 灵动岛的窗口生命周期与模型分发。
//!
//! 三条边界（设计文档 §3.2 / §6）：
//! 1. 主窗口是唯一数据源；浮窗不发业务 RPC，只回传「打开哪条会话」。
//! 2. 窗口尺寸贴着内容；否则透明窗口会挡住屏幕上方一大片点击。
//! 3. label 由这里硬编码，不由前端指定 —— capability 靠 label 授权。

use serde::{Deserialize, Serialize};

/// 浮窗的窗口 label。
pub const ISLAND_WINDOW: &str = "dynamic-island";

/// 共享几何（`desktop/src/lib/island/geometry.json`）的 Rust 侧镜像。
///
/// TS (`desktop/src/lib/island/notch.ts`) 与 Rust 两端都从这一份 JSON 派生尺寸，
/// 双端单测分别断言导出常量与解析值一致，跨端漂移不再靠注释口头约定。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // 字段镜像 geometry.json 全量；Rust 当前只消费首帧尺寸所需的两项，其余由契约单测钉住。
struct IslandGeometry {
    ear_width: f64,
    body_width: f64,
    compact_wing_width: f64,
    compact_no_notch_body_width: f64,
    compact_min_height: f64,
    expanded_no_notch_top_padding: f64,
}

/// 共享几何文件的原文（编译期内嵌，零新增 Cargo 依赖）。
const GEOMETRY_JSON: &str = include_str!("../../src/lib/island/geometry.json");

/// 解析并缓存共享几何（`OnceLock`：只解析一次）。
fn geometry() -> &'static IslandGeometry {
    static GEOMETRY: std::sync::OnceLock<IslandGeometry> = std::sync::OnceLock::new();
    GEOMETRY.get_or_init(|| {
        serde_json::from_str(GEOMETRY_JSON).expect("geometry.json must parse as IslandGeometry")
    })
}

/// 浮窗首帧尺寸 `(width, height)`，由共享 `geometry.json` 推导：
/// 收起态（无刘海）总宽 = `compactNoNotchBodyWidth + 2 * earWidth`（220），
/// 高 = `compactMinHeight`（32）。`apply_model` 推模型后立刻 `show()`，不等前端
/// resize，两处不一致会在每次「空闲 → 有内容」的首次显示时看到一次横向跳变
/// （spec §3.3）。展开/有刘海时的真实尺寸随后由前端测量经 `island_resize` 设置。
fn initial_dimensions() -> (f64, f64) {
    let g = geometry();
    (
        g.compact_no_notch_body_width + 2.0 * g.ear_width,
        g.compact_min_height,
    )
}

/// 屏幕几何缓存的存活时长（spec §2.3）：`island_resize` 在 2s 内重复触发时
/// 复用上次探测结果，避免连续 resize 反复调 AppKit `NSScreen` API。
const SCREEN_INFO_TTL: std::time::Duration = std::time::Duration::from_secs(2);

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

/// 槽位字段缺省值。老版本前端推来的模型没有 `slot`，那时还没引入远端环境，
/// 一律按本机处理——与 `bridge.rs` 的 `ProfileKey::Local.as_str()` 同一口径。
fn default_local_slot() -> String {
    "local".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandFinished {
    #[serde(rename = "threadId")]
    pub thread_id: String,
    /// 这条会话属于哪个环境（`local` 或远端服务器 id）。
    ///
    /// 同一个 `threadId` 可能在不同槽位上同时存在（两台机器各自的 `threads.db`
    /// 互不知情），所以只凭 id 无法定位「该切到哪个环境再打开它」。
    #[serde(default = "default_local_slot")]
    pub slot: String,
    pub title: String,
    pub outcome: String,
    #[serde(rename = "completedAt")]
    pub completed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandRunning {
    #[serde(rename = "threadId")]
    pub thread_id: String,
    /// 见 [`IslandFinished::slot`]。
    #[serde(default = "default_local_slot")]
    pub slot: String,
    pub title: String,
}

/// 一条等待用户决定的会话。`awaiting_since` 只用于排序，Rust 侧不解释它。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandAwaiting {
    #[serde(rename = "threadId")]
    pub thread_id: String,
    /// 见 [`IslandFinished::slot`]。
    #[serde(default = "default_local_slot")]
    pub slot: String,
    pub title: String,
    #[serde(rename = "awaitingSince")]
    pub awaiting_since: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandModel {
    pub awaiting: Vec<IslandAwaiting>,
    pub running: Vec<IslandRunning>,
    pub finished: Vec<IslandFinished>,
    #[serde(rename = "finishedOverflow")]
    pub finished_overflow: u32,
}

impl IslandModel {
    /// 空模型 = 该把窗口藏起来。
    fn is_empty(&self) -> bool {
        self.awaiting.is_empty() && self.running.is_empty() && self.finished.is_empty()
    }
}

/// 岛在屏幕上的逻辑坐标（左上角）。
///
/// 单独抽出来是为了可测：真实屏幕尺寸在 CI 上不可得，而这套算术
/// （居中 + 夹取）恰恰是最容易写错的部分。
///
/// `y` 恒为 `0.0`：岛要包住物理摄像头刘海，必须紧贴屏幕绝对顶边（设计文档
/// §2.3）。菜单栏层级由 `island_macos::configure_notch_window` 抬到
/// `NSMainMenuWindowLevel + 3`，不再靠留白躲开菜单栏。
pub fn position_for_notch(screen_width: f64, window_width: f64) -> (f64, f64) {
    if !screen_width.is_finite() || !window_width.is_finite() {
        return (0.0, 0.0);
    }
    // 夹到 0：窄屏上岛可能比屏幕还宽，负 x 会把窗口推到屏幕左侧之外，
    // 用户会以为它没出现。
    let x = ((screen_width - window_width) / 2.0).max(0.0);
    (x, 0.0)
}

/// 最近一次探测到的主屏刘海几何，用于在屏幕变化（外接屏插拔/切主屏）时推送。
///
/// 同时承担短窗口缓存（spec §2.3）：`island_resize` 会随尺寸变化连续触发，
/// 每次都去问 AppKit（`NSScreen`）既慢又多余——2s 内的重复非强制同步直接
/// 复用上次探测结果，过期或强制（`show_model`）时才重新探测。
pub struct IslandScreenSnapshot(std::sync::Mutex<ScreenSnapshotState>);

/// `IslandScreenSnapshot` 内部状态：几何本身 + 最近一次**真实探测**的时刻。
///
/// `last_queried` 只在探测写回时更新；`update_if_changed`（测试预置）不动它，
/// 这样预置出来的快照仍然算「未探测」，下一次同步必定走一次真实探测。
struct ScreenSnapshotState {
    info: crate::island_macos::ScreenNotchInfo,
    last_queried: Option<std::time::Instant>,
}

impl IslandScreenSnapshot {
    pub fn new() -> Self {
        Self(std::sync::Mutex::new(ScreenSnapshotState {
            info: crate::island_macos::ScreenNotchInfo::default(),
            last_queried: None,
        }))
    }

    pub fn current(&self) -> crate::island_macos::ScreenNotchInfo {
        self.0.lock().map(|g| g.info).unwrap_or_default()
    }

    /// 只有几何真的变了才返回 `true`，调用方据此决定要不要推 `island://screen`。
    /// `show_model` / `island_resize` 每帧都会走到这里，无条件推送会把事件流灌满。
    ///
    /// 刻意不更新 `last_queried`：这里的语义是「预置一份快照」，不代表刚探测过。
    pub fn update_if_changed(&self, next: crate::island_macos::ScreenNotchInfo) -> bool {
        let Ok(mut guard) = self.0.lock() else {
            return false;
        };
        if guard.info == next {
            return false;
        }
        guard.info = next;
        true
    }

    /// 缓存是否仍在 TTL 内；命中时返回缓存的几何。
    ///
    /// 时刻由调用方注入而不是在这里读 `Instant::now()`：TTL 边界（`< 2s`）
    /// 必须能被单测精确驱动，不依赖真实时间流逝。
    fn cached_within_ttl(
        &self,
        now: std::time::Instant,
    ) -> Option<crate::island_macos::ScreenNotchInfo> {
        let guard = self.0.lock().ok()?;
        let last = guard.last_queried?;
        if now.saturating_duration_since(last) < SCREEN_INFO_TTL {
            Some(guard.info)
        } else {
            None
        }
    }

    /// 记录一次真实探测的结果与时刻；返回几何是否相对上次发生了变化
    /// （调用方据此决定要不要推 `island://screen`）。
    fn record_probe(
        &self,
        next: crate::island_macos::ScreenNotchInfo,
        now: std::time::Instant,
    ) -> bool {
        let Ok(mut guard) = self.0.lock() else {
            return false;
        };
        let changed = guard.info != next;
        guard.info = next;
        guard.last_queried = Some(now);
        changed
    }
}

impl Default for IslandScreenSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

/// 取当前主屏刘海几何；拿不到 AppKit 数据（非 macOS / 非主线程）时退回
/// monitor 尺寸，只填 `screenWidth`。岛靠它决定贴哪条边、居中到哪。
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

/// 探测一次屏幕几何，变化时推给浮窗，并把本次结果返回给调用方用于定位。
///
/// 为什么要"探测 + 推送"绑在一起：插拔外接屏或切换主屏后，浮窗的刘海占位
/// 必须跟着变，否则会留一块不存在的空白（或漏掉真实刘海）。唯一的探测时机
/// 就是这里——`show_model` 与 `island_resize` 都会经过。
///
/// 2s 内的非强制同步直接复用缓存（spec §2.3）：`island_resize` 随内容尺寸
/// 连续触发，没必要每次重问 AppKit。`force = true` 时无条件重新探测
/// （`show_model` 显示前、初始建窗与浮窗主动拉取都用它），保证用户能看到
/// 最新的屏幕几何。
fn sync_screen_info_cached<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    window: &tauri::WebviewWindow<R>,
    force: bool,
) -> crate::island_macos::ScreenNotchInfo {
    sync_screen_info_with(app, force, std::time::Instant::now(), || {
        resolve_screen_info(window)
    })
}

/// `sync_screen_info_cached` 的可测核心：探测来源（闭包）与当前时刻（`now`）
/// 都由调用方注入，TTL 与强制语义可以在不碰真实 AppKit 的前提下精确断言。
fn sync_screen_info_with<R: tauri::Runtime, F>(
    app: &tauri::AppHandle<R>,
    force: bool,
    now: std::time::Instant,
    probe: F,
) -> crate::island_macos::ScreenNotchInfo
where
    F: FnOnce() -> crate::island_macos::ScreenNotchInfo,
{
    use tauri::{Emitter, EventTarget, Manager};

    if !force {
        if let Some(snap) = app.try_state::<IslandScreenSnapshot>() {
            if let Some(cached) = snap.cached_within_ttl(now) {
                return cached;
            }
        }
    }

    let info = probe();
    let changed = app
        .try_state::<IslandScreenSnapshot>()
        .map(|snap| snap.record_probe(info, now))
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

/// 把模型交给浮窗：必要时建窗口、按内容设尺寸、定向推事件。
///
/// 空模型不销毁窗口，只隐藏 —— WebView 冷启动有几百毫秒白屏，反复建/销毁
/// 会让岛在「有任务/没任务」之间肉眼可见地闪（设计文档 §10）。
pub fn apply_model<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    model: IslandModel,
) -> tauri::Result<()> {
    use tauri::Manager;

    let Some(window) = app.get_webview_window(ISLAND_WINDOW) else {
        if model.is_empty() {
            // 空模型 + 没有窗口 = 什么都不用做。不在这里建一扇空窗。
            return Ok(());
        }
        // 有内容却没有窗口 ⇒ 必须补建，不能丢掉这一帧。
        //
        // 为什么不能像早先那样直接放弃：窗口此前**只**在 `setup` 里按桌面壳
        // 自己的 flag 判定创建，而前端上报与否依据的是 **sidecar** 的
        // `flags/list`。两个二进制是各自独立构建的，构建类型一不一致（实测
        // 打包结果：`/Applications/yi-agent.app` 的壳是 release、随包的
        // sidecar 是 dev），壳侧 `is_enabled` 恒为假 ⇒ 永不建窗，前端却看到
        // 「已开启」⇒ 每帧模型都在这里被静默丢弃。用户看到的就是「开关开着、
        // 任务在跑、岛有时候出现有时候不出现」——只有等他手动拨一次开关
        // （走 `island_set_enabled`）才会把窗口建出来。
        //
        // 「模型非空」本身就是前端认为功能已开的证据，所以这个时机是自洽的，
        // 不需要把窗口的生死绑在另一个进程的开关判定上。
        ensure_window(app)?;
        let Some(window) = app.get_webview_window(ISLAND_WINDOW) else {
            // 建了还是拿不到：真的失败了（窗口系统拒绝），这一帧只能放弃。
            return Ok(());
        };
        return show_model(app, &window, model);
    };

    if model.is_empty() {
        // 必须先把空模型推给浮窗再隐藏：否则浮窗内部状态仍保留上一帧条目，
        // 正在跑的收起动画结束后会上报正尺寸，且与 `island_state` 拉取结果不一致。
        // 推送失败也照样收起：`island_report` 早已把快照写成空模型，窗口还留在
        // 屏幕上就是「可见但空」的错位状态。故先取结果、hide 之后再抛错误。
        let emitted = emit_model(app, model);
        window.hide()?;
        emitted?;
        return Ok(());
    }

    show_model(app, &window, model)
}

/// 定向把一帧模型推给浮窗（无论空或非空）。
///
/// 空模型也走推送：浮窗只在收到事件时才会清掉上一帧的条目与计时器，
/// 只 `hide()` 窗口会把它的 React 状态留在原地（本函数存在的全部理由）。
fn emit_model<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    model: IslandModel,
) -> tauri::Result<()> {
    use tauri::{Emitter, EventTarget};

    app.emit_to(
        EventTarget::AnyLabel {
            label: ISLAND_WINDOW.to_string(),
        },
        "island://model",
        model,
    )
}

/// 把一帧非空模型推给已经存在的窗口并让它可见。
fn show_model<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    window: &tauri::WebviewWindow<R>,
    model: IslandModel,
) -> tauri::Result<()> {
    // 先推模型再显示：顺序反了会先看到上一帧的旧内容。
    // 窗口真正的尺寸由前端测完通过 `island_resize` 设置（那里也会 `show`），
    // 这里的 `show` 只保证「有内容就一定可见」。
    emit_model(app, model)?;
    // 每次真正要显示之前对一次屏幕几何：插拔外接屏 / 切主屏后，浮窗的刘海
    // 占位与居中位置都要跟着变（设计文档 §2.3）。这里 `force = true`：显示前
    // 必须拿到最新的屏幕几何，不能吃 `island_resize` 留下的 2s 缓存。
    let info = sync_screen_info_cached(app, window, true);
    reposition_window(window, &info, None);
    window.show()?;
    Ok(())
}

/// 创建浮窗。只在 flag 打开时调用一次。
///
/// 属性逐条对应设计文档 §6.1，每一条都有实际后果，不要「简化」：
/// - `transparent` + `macOSPrivateApi`：否则胶囊外是一块灰矩形。
/// - `decorations(false)`：否则有标题栏。
/// - `always_on_top`：否则切到别的 app 就看不见。
/// - `skip_taskbar`：否则 Dock 里多一个窗口。
/// - `focusable(false)` + `accept_first_mouse`：点击不夺走用户当前输入焦点，
///   但第一次点击仍然生效（否则要点两下）。
/// - `shadow(false)`：系统阴影会画出圆角矩形的边，破坏胶囊形状。
/// - `visible_on_all_workspaces`：切 Space 时岛不消失。
pub fn ensure_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<()> {
    #[cfg(not(target_os = "macos"))]
    {
        // 灵动岛是 macOS 刘海专属能力：其他平台彻底 no-op，不创建窗口。
        let _ = app;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        use tauri::Manager;

        if app.get_webview_window(ISLAND_WINDOW).is_some() {
            return Ok(());
        }

        let (initial_width, initial_height) = initial_dimensions();
        let window = tauri::WebviewWindowBuilder::new(
            app,
            ISLAND_WINDOW,
            tauri::WebviewUrl::App("island.html".into()),
        )
        .title("Dynamic Island")
        .inner_size(initial_width, initial_height)
        .transparent(true)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focusable(false)
        .accept_first_mouse(true)
        .shadow(false)
        .visible_on_all_workspaces(true)
        .resizable(false)
        .visible(false)
        .build()?;

        // 层级必须在这里抬一次：Tauri 的 `always_on_top(true)` 只到
        // `NSFloatingWindowLevel`(3)，会被菜单栏(24)压住，也盖不住物理刘海
        // （设计文档 §2.1）。
        crate::island_macos::configure_notch_window(&window);

        // 位置：主显示器顶部居中、紧贴 y=0。用主显示器而不是主窗口所在的那块：
        // 用户把主窗口拖到副屏时，岛不该跟着跑过去（设计文档 §12）。
        // `force = true`：新建窗口必须拿到当前几何来定初始位置，不能复用
        // 之前窗口留下的缓存（比如关了开关又打开时屏幕已经换过）。
        let info = sync_screen_info_cached(app, &window, true);
        reposition_window(&window, &info, Some(initial_width));

        // 创建即隐藏：等第一份模型来了再显示，避免开关瞬间闪一个空框。
        window.hide()?;
        Ok(())
    }
}

/// 销毁浮窗。flag 关掉时调用。
pub fn destroy_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;
    if let Some(window) = app.get_webview_window(ISLAND_WINDOW) {
        let _ = window.destroy();
    }
}

/// 只允许指定窗口调用。capability 是「窗口被允许调用哪些命令」，粒度到不了
/// 「这条命令只许哪个窗口调」——所以在这里补。
///
/// 必要性：`capabilities/default.json` 必须放行 `generate_handler![]` 里的每一条
/// 命令（`tests/app_command_capability.rs` 强制），所以主窗口手里也有
/// `island_open_thread` / `island_resize` 的权限；反过来浮窗也同理。真正「谁是
/// 数据源、谁能开会话」的边界只能在这里判（设计文档 §3.2）。
fn require_caller<R: tauri::Runtime>(
    webview: &tauri::WebviewWindow<R>,
    expected: &str,
) -> Result<(), String> {
    if webview.label() != expected {
        return Err(format!(
            "island command is only callable from `{expected}`, not `{}`",
            webview.label()
        ));
    }
    Ok(())
}

#[tauri::command]
pub fn island_report<R: tauri::Runtime>(
    webview: tauri::WebviewWindow<R>,
    model: IslandModel,
) -> Result<(), String> {
    use tauri::Manager;

    require_caller(&webview, crate::window::MAIN_WINDOW)?;
    let app = webview.app_handle().clone();

    // 先记快照：`island_open_thread` 的校验依赖它，而校验可能在模型推送
    // 之后立刻发生（用户点得快）。
    if let Some(snapshot) = app.try_state::<IslandSnapshot>() {
        snapshot.record(&model);
    }
    apply_model(&app, model).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn island_open_thread<R: tauri::Runtime>(
    webview: tauri::WebviewWindow<R>,
    thread_id: String,
    // 缺省 `local`：老版本浮窗不带这个参数，行为保持不变。
    slot: Option<String>,
) -> Result<(), String> {
    use tauri::{Emitter, EventTarget, Manager};

    require_caller(&webview, ISLAND_WINDOW)?;
    let app = webview.app_handle().clone();
    let slot = slot.unwrap_or_else(default_local_slot);

    // 先确认这条会话真的在浮窗当前看到的模型里。不校验的话，浮窗可以请求
    // 打开任意 thread_id（设计文档 §7.1「权限收口点」）。
    //
    // 必须连 `slot` 一起校验：只比 id 的话，`local` 上存在 `t1` 就会让
    // 「切到远端 gpu-1 再打开 t1」通过，而那里根本没有这条会话。
    let known = app
        .try_state::<IslandSnapshot>()
        .map(|snapshot| snapshot.contains(&slot, &thread_id))
        .unwrap_or(false);
    if !known {
        return Err(format!("unknown thread {thread_id} in slot `{slot}`"));
    }

    // 转发给主窗口执行。主窗口负责（必要时先切槽位再）selectThread、markRead、
    // 前置窗口 —— 这些副作用只有它知道该怎么做（设计文档 §3.2）。
    // 载荷带 `slot`：主窗口据此决定开之前要不要先切环境。
    app.emit_to(
        EventTarget::AnyLabel {
            label: crate::window::MAIN_WINDOW.to_string(),
        },
        "island://open-thread",
        serde_json::json!({ "slot": slot, "threadId": thread_id }),
    )
    .map_err(|e| e.to_string())?;

    // 主窗口被别的 app 挡住时，切了会话用户也看不到。
    if let Some(main) = app.get_webview_window(crate::window::MAIN_WINDOW) {
        let _ = main.show();
        let _ = main.set_focus();
    }
    Ok(())
}

#[tauri::command]
pub fn island_resize<R: tauri::Runtime>(
    webview: tauri::WebviewWindow<R>,
    width: f64,
    height: f64,
) -> Result<(), String> {
    use tauri::Manager;

    require_caller(&webview, ISLAND_WINDOW)?;
    let app = webview.app_handle().clone();

    let Some(window) = app.get_webview_window(ISLAND_WINDOW) else {
        return Ok(());
    };
    // 0 或非有限尺寸是「我不需要显示」的信号，藏起来而不是设一个异常尺寸
    // （NaN / Inf 会绕过 `<= 0.0` 判断并导致底层窗口定位异常）。
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        let _ = window.hide();
        return Ok(());
    }

    // 快照已空说明主窗口已宣告空闲：拒绝任何迟到的正尺寸回调（例如收起动画的
    // 260ms 兜底定时器），防止把刚隐藏的窗口重新拉回屏幕。
    if app
        .try_state::<IslandSnapshot>()
        .is_some_and(|snapshot| snapshot.is_empty())
    {
        let _ = window.hide();
        return Ok(());
    }

    // 尺寸贴着内容：透明窗口里多出来的每一像素都会挡住下面的点击
    // （设计文档 §6.3），所以这里不做「最小宽度」之类的兜底。
    window
        .set_size(tauri::LogicalSize::new(width, height))
        .map_err(|e| e.to_string())?;

    // 每次改尺寸都顺带对一次屏幕几何并重新居中：宽度变了，居中位置就得跟着变；
    // 屏幕本身变了，刘海占位也要同步（设计文档 §2.3 / §4.2）。
    // 先定位再 `show()`，避免窗口先在旧坐标闪一帧再跳回顶部正中。
    // `force = false`：这是最频繁的调用点（每次尺寸变化都来），2s 内复用缓存，
    // 不在连续 resize 时反复问 AppKit。
    let info = sync_screen_info_cached(&app, &window, false);
    reposition_window(&window, &info, Some(width));

    // 设完正尺寸必须 `show()`，让尺寸自己把窗口叫回来。
    //
    // 不加这一句会有一个真实的时序坑：前端挂载时 `#root` 还是空的，首次测量
    // 发的是 `0x0`，上面那段会 `hide()` 掉窗口。之后模型到达、内容渲染、观察器
    // 报出真实尺寸 —— 如果这里不 `show()`，窗口就一直是隐藏的，只能等下一次
    // 模型变化（`apply_model` 里的 `show()`）才重现。用户看到的是「岛该出现
    // 却没出现」。加上这一句，正尺寸即可自愈，不依赖调用顺序。
    window.show().map_err(|e| e.to_string())?;
    Ok(())
}

/// 浮窗启动时主动拉一次屏幕几何，补上「推送早于监听」丢掉的那一帧
/// （与 `island_state` 同一个理由）。同时刷新缓存快照并推送变化。
#[tauri::command]
pub fn island_screen_info<R: tauri::Runtime>(
    webview: tauri::WebviewWindow<R>,
) -> Result<crate::island_macos::ScreenNotchInfo, String> {
    use tauri::Manager;

    require_caller(&webview, ISLAND_WINDOW)?;
    let app = webview.app_handle().clone();
    // `force = true`：浮窗挂载时的主动拉取要拿最新几何，不吃别处留下的缓存。
    Ok(sync_screen_info_cached(&app, &webview, true))
}

/// 浮窗加载完成后主动拉取当前模型。
///
/// 为什么需要它：模型只有推送（`island://model`）一条路，而 `listen()` 要等
/// 页面 JS 跑起来才注册。窗口刚建好时 `island_report` 已经发出——那一帧
/// 落在空处，岛会一直空白到下一次模型变化。用户看到的正是「开了开关，岛不出现」。
/// 拉一次把当前快照补上，时序问题消失，不再依赖「推送恰好晚于监听」。
#[tauri::command]
pub fn island_state<R: tauri::Runtime>(
    webview: tauri::WebviewWindow<R>,
) -> Result<IslandModel, String> {
    use tauri::Manager;

    require_caller(&webview, ISLAND_WINDOW)?;
    Ok(webview
        .app_handle()
        .try_state::<IslandSnapshot>()
        .map(|snapshot| snapshot.current())
        .unwrap_or(IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        }))
}

/// 按实验开关建/销毁浮窗，让开合**立即生效**而不是等重启。
///
/// 为什么 `setup` 里读 flag 不够：`setup` 只跑一次。用户在设置里打开开关后
/// 窗口不会自己出现，关掉后旧窗口也不会自己消失——用户看到的是「开关无效」。
/// 设计文档 §9 明确要求改完立即生效，参照 `remote_ssh` 关闭即刻清理的既有做法。
#[tauri::command]
pub fn island_set_enabled<R: tauri::Runtime>(
    webview: tauri::WebviewWindow<R>,
    enabled: bool,
) -> Result<(), String> {
    use tauri::Manager;

    // 只有主窗口能改：岛自己不能决定自己的存亡，别的 webview 也不行。
    require_caller(&webview, crate::window::MAIN_WINDOW)?;
    let app = webview.app_handle().clone();

    #[cfg(not(target_os = "macos"))]
    {
        // 灵动岛是 macOS 专属能力：其他平台即使偏好里开着也只返回 Ok(())。
        let _ = (app, enabled);
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        if enabled {
            ensure_window(&app).map_err(|e| e.to_string())?;
        } else {
            destroy_window(&app);
            // 快照一起清掉：否则「打开某条会话」的校验会拿旧模型放行，
            // 而岛的窗口已经不存在了。
            if let Some(snapshot) = app.try_state::<IslandSnapshot>() {
                snapshot.record(&IslandModel {
                    awaiting: vec![],
                    running: vec![],
                    finished: vec![],
                    finished_overflow: 0,
                });
            }
        }
        Ok(())
    }
}

/// 浮窗当前看到的模型快照。`island_open_thread` 用它校验 id 真实性。
pub struct IslandSnapshot(std::sync::Mutex<IslandModel>);

impl IslandSnapshot {
    pub fn new() -> Self {
        Self(std::sync::Mutex::new(IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        }))
    }

    /// 记下最新模型，供 `island_open_thread` 校验。
    pub fn record(&self, model: &IslandModel) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = model.clone();
        }
    }

    /// 最新模型的一份拷贝。浮窗加载完成后主动拉一次，用来补上「推送早于监听」
    /// 丢掉的那一帧。
    pub fn current(&self) -> IslandModel {
        match self.0.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => IslandModel {
                awaiting: vec![],
                running: vec![],
                finished: vec![],
                finished_overflow: 0,
            },
        }
    }

    /// 当前快照是否为空模型。锁中毒时按空处理，避免把窗口凭空拉回可见。
    pub fn is_empty(&self) -> bool {
        self.0.lock().map(|guard| guard.is_empty()).unwrap_or(true)
    }

    /// 这条 `(slot, thread_id)` 是否出现在浮窗当前看到的模型里。
    ///
    /// 两段必须同时匹配：`thread_id` 只在它所属的槽位里唯一，跨槽位同名是常态
    /// （两台机器的 `threads.db` 互不知情）。只比 id 会让「切到别的环境再打开」
    /// 通过校验，随后在那边开出一个不存在的会话。
    pub fn contains(&self, slot: &str, thread_id: &str) -> bool {
        let Ok(guard) = self.0.lock() else {
            return false;
        };
        guard
            .running
            .iter()
            .any(|r| r.slot == slot && r.thread_id == thread_id)
            || guard
                .awaiting
                .iter()
                .any(|a| a.slot == slot && a.thread_id == thread_id)
            || guard
                .finished
                .iter()
                .any(|f| f.slot == slot && f.thread_id == thread_id)
    }
}

impl Default for IslandSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 等审批行也是可点的（决策 6：与完成项同一条路径），所以快照校验必须认它。
    /// 不认的后果是 `island_open_thread` 返回 `unknown thread`，而浮窗侧
    /// `.catch(() => {})` 静默吞掉——用户点了像坏了一样，比不显示更糟。
    #[test]
    fn the_snapshot_accepts_an_awaiting_thread() {
        let snapshot = IslandSnapshot::new();
        snapshot.record(&IslandModel {
            awaiting: vec![IslandAwaiting {
                thread_id: "p1".into(),
                slot: "local".into(),
                title: "P".into(),
                awaiting_since: 1000,
            }],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        });
        assert!(
            snapshot.contains("local", "p1"),
            "an awaiting thread is in the model the window shows, so it must pass the gate"
        );
    }

    /// 反向：不在模型里的 id 仍要拒绝，守卫不能退化成「永远放行」。
    #[test]
    fn the_snapshot_rejects_an_unknown_thread() {
        let snapshot = IslandSnapshot::new();
        snapshot.record(&IslandModel {
            awaiting: vec![IslandAwaiting {
                thread_id: "p1".into(),
                slot: "local".into(),
                title: "P".into(),
                awaiting_since: 1000,
            }],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        });
        assert!(!snapshot.contains("local", "other"));
    }

    /// 浮窗加载后主动拉取：返回的必须是最新记录的那一版，而不是空模型。
    #[test]
    fn the_snapshot_hands_back_the_latest_model() {
        let snapshot = IslandSnapshot::new();
        snapshot.record(&IslandModel {
            awaiting: vec![],
            running: vec![IslandRunning {
                thread_id: "a".into(),
                slot: "local".into(),
                title: "A".into(),
            }],
            finished: vec![],
            finished_overflow: 0,
        });
        let pulled = snapshot.current();
        assert_eq!(
            pulled.running.len(),
            1,
            "the island must see the reported model"
        );
        assert_eq!(pulled.running[0].thread_id, "a");
    }

    /// 什么都没报过时拉到空模型：岛据此隐藏，而不是显示一个空壳。
    #[test]
    fn a_fresh_snapshot_is_empty() {
        let pulled = IslandSnapshot::new().current();
        assert!(pulled.is_empty());
    }

    /// 开关是「建/销毁窗口」的唯一驱动：`setup` 时读一次只能覆盖启动那一刻，
    /// 用户中途开合开关必须也能生效（设计文档 §9「开关生效时机」）。
    #[test]
    fn the_enable_command_only_accepts_the_main_window() {
        let app = tauri::test::mock_app();
        let main =
            tauri::WebviewWindowBuilder::new(&app, crate::window::MAIN_WINDOW, Default::default())
                .build()
                .expect("mock window");

        assert!(require_caller(&main, crate::window::MAIN_WINDOW).is_ok());
        assert!(
            require_caller(&main, ISLAND_WINDOW).is_err(),
            "the island must not be able to turn itself on or off"
        );
    }

    /// 有内容的模型必须自己把窗口建出来。
    ///
    /// 这是一条真实的失败路径的回归测试：「开关开着、任务在跑、岛上什么都没有」。
    /// 窗口此前只在 `setup` 里按**桌面壳自己的** flag 判定创建，而前端读的是
    /// **sidecar** 的 `flags/list`——两个二进制构建类型不一致时（实测：
    /// `/Applications/yi-agent.app` 的壳是 release、带的 sidecar 是 dev），壳侧
    /// 恒为关、前端恒为开，`apply_model` 就永远落在「没有窗口」这一支，把每一帧
    /// 模型静默丢掉。只有用户手动拨一次开关（走 `island_set_enabled`）才会建窗，
    /// 于是表现为「有时候出现有时候不出现」。
    ///
    /// 模型能送到这里，本身就是「前端认为功能已开」的证据，所以这里必须补建，
    /// 而不是依赖某个更早的、可能与前端判据不一致的时机。
    #[test]
    fn a_non_empty_model_creates_the_window_it_reports_to() {
        use tauri::Manager;
        let app = tauri::test::mock_app();
        assert!(
            app.get_webview_window(ISLAND_WINDOW).is_none(),
            "precondition: no island window yet"
        );

        apply_model(
            app.handle(),
            IslandModel {
                awaiting: vec![],
                running: vec![IslandRunning {
                    thread_id: "a".into(),
                    slot: "local".into(),
                    title: "A".into(),
                }],
                finished: vec![],
                finished_overflow: 0,
            },
        )
        .expect("apply_model must not fail");

        let window = app
            .get_webview_window(ISLAND_WINDOW)
            .expect("a model with content must materialise the island window");
        assert!(
            window.is_visible().unwrap_or(false),
            "the island must be visible once it has content"
        );
    }

    /// 空模型不许建窗：否则「开关开着但从没跑过任务」也会留一扇隐形窗口。
    #[test]
    fn an_empty_model_does_not_create_a_window() {
        use tauri::Manager;
        let app = tauri::test::mock_app();
        apply_model(
            app.handle(),
            IslandModel {
                awaiting: vec![],
                running: vec![],
                finished: vec![],
                finished_overflow: 0,
            },
        )
        .expect("apply_model must not fail");
        assert!(
            app.get_webview_window(ISLAND_WINDOW).is_none(),
            "nothing to show means no window at all"
        );
    }

    /// 只有等审批时岛必须可见：这是本次功能的全部意义。
    #[test]
    fn awaiting_alone_is_not_empty() {
        let model = IslandModel {
            awaiting: vec![IslandAwaiting {
                thread_id: "a".into(),
                slot: "local".into(),
                title: "A".into(),
                awaiting_since: 1000,
            }],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        };
        assert!(!model.is_empty());
    }

    /// 前端推来的 JSON 必须能反序列化：字段名以 `awaitingSince` 上线。
    #[test]
    fn awaiting_deserialises_from_the_frontend_shape() {
        let json = r#"{
            "awaiting":[{"threadId":"a","title":"A","awaitingSince":1000}],
            "running":[],"finished":[],"finishedOverflow":0
        }"#;
        let model: IslandModel = serde_json::from_str(json).expect("must parse");
        assert_eq!(model.awaiting.len(), 1);
        assert_eq!(model.awaiting[0].awaiting_since, 1000);
    }

    #[test]
    fn an_empty_model_is_empty() {
        let model = IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        };
        assert!(model.is_empty());
    }

    #[test]
    fn running_alone_is_not_empty() {
        let model = IslandModel {
            awaiting: vec![],
            running: vec![IslandRunning {
                thread_id: "a".into(),
                slot: "local".into(),
                title: "A".into(),
            }],
            finished: vec![],
            finished_overflow: 0,
        };
        assert!(!model.is_empty());
    }

    // overflow 单独存在不算内容：它是「没有可见完成项」的计数，
    // 渲染层永远不会只靠它出岛（模型推导保证 finished 非空）。
    #[test]
    fn overflow_without_rows_is_still_empty() {
        let model = IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![],
            finished_overflow: 2,
        };
        assert!(model.is_empty());
    }

    #[test]
    fn the_window_label_is_the_documented_one() {
        // 这个字符串同时出现在 capability 的 `windows` 与前端入口，
        // 改它必须三处一起改，所以钉死。
        assert_eq!(ISLAND_WINDOW, "dynamic-island");
    }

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
    fn position_for_notch_handles_non_finite_inputs_safely() {
        assert_eq!(position_for_notch(f64::NAN, 492.0), (0.0, 0.0));
        assert_eq!(position_for_notch(1512.0, f64::INFINITY), (0.0, 0.0));
        assert_eq!(position_for_notch(f64::NEG_INFINITY, 220.0), (0.0, 0.0));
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

    // 居中位置：屏幕上宽 1440 时，宽 320 的岛应落在 x=560，且恒贴 y=0
    // （菜单栏层级已由 `configure_notch_window` 抬到菜单栏之上，不再靠留白）。
    #[test]
    fn centres_horizontally_at_the_top_edge() {
        let (x, y) = super::position_for_notch(1440.0, 320.0);
        assert_eq!(x, 560.0);
        assert_eq!(y, 0.0);
    }

    // 岛比屏幕还宽时（窄屏），x 不能是负数 —— 那会把窗口推到屏幕外。
    #[test]
    fn clamps_to_zero_when_wider_than_the_screen() {
        let (x, _) = super::position_for_notch(200.0, 320.0);
        assert_eq!(x, 0.0);
    }

    // Step 4b 的安全边界：两边都持有所需 capability，所以「谁能调哪条」只能
    // 靠 label 校验。这里断言它真的拒绝错窗口，否则那条边界只是注释。
    #[test]
    fn require_caller_rejects_the_other_window() {
        let app = tauri::test::mock_app();
        let main =
            tauri::WebviewWindowBuilder::new(&app, crate::window::MAIN_WINDOW, Default::default())
                .build()
                .expect("mock window");

        assert!(require_caller(&main, crate::window::MAIN_WINDOW).is_ok());
        let rejected = require_caller(&main, ISLAND_WINDOW);
        assert!(
            rejected.is_err(),
            "the main window must not be able to act as the island"
        );
        // 错误信息要能让排查的人一眼看出是调用方不对，而不是权限或参数。
        assert!(rejected.unwrap_err().contains(ISLAND_WINDOW));
    }

    // 快照校验：只有当前模型里出现过的 thread 才能被「打开」。
    #[test]
    fn the_snapshot_only_knows_threads_it_was_given() {
        let snapshot = IslandSnapshot::new();
        assert!(!snapshot.contains("local", "t1"));

        snapshot.record(&IslandModel {
            awaiting: vec![],
            running: vec![IslandRunning {
                thread_id: "t1".into(),
                slot: "local".into(),
                title: "A".into(),
            }],
            finished: vec![IslandFinished {
                thread_id: "t2".into(),
                slot: "local".into(),
                title: "B".into(),
                outcome: "done".into(),
                completed_at: 0,
            }],
            finished_overflow: 0,
        });

        assert!(
            snapshot.contains("local", "t1"),
            "a running row must be openable"
        );
        assert!(
            snapshot.contains("local", "t2"),
            "a finished row must be openable"
        );
        assert!(!snapshot.contains("local", "t3"));

        // 模型换掉后旧 id 失效：点的应该是「现在看到的」那一条。
        snapshot.record(&IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        });
        assert!(!snapshot.contains("local", "t1"));
    }

    /// 跨槽位：同一个 `threadId` 在两台机器上可能同时存在（各自的 `threads.db`
    /// 互不知情），所以归属判定必须带上 `slot`。只比 id 的话，「浮窗看到的是
    /// gpu-1 上的 t1」会让主窗口在 `local` 上打开一条根本不存在的会话。
    #[test]
    fn the_snapshot_distinguishes_same_thread_id_across_slots() {
        let snapshot = IslandSnapshot::new();
        snapshot.record(&IslandModel {
            awaiting: vec![],
            running: vec![IslandRunning {
                thread_id: "t1".into(),
                slot: "gpu-1".into(),
                title: "A".into(),
            }],
            finished: vec![],
            finished_overflow: 0,
        });

        assert!(
            snapshot.contains("gpu-1", "t1"),
            "the exact (slot, thread) pair must pass"
        );
        assert!(
            !snapshot.contains("local", "t1"),
            "the same id under another slot is a different session and must not pass"
        );
    }

    /// 老版本前端推来的模型没有 `slot` 字段；缺省必须读成 `local`，否则整个
    /// `island_report` 会因缺字段反序列化失败，浮窗变成永远空白。
    #[test]
    fn missing_slot_deserializes_as_local() {
        let json = r#"{
            "awaiting":[{"threadId":"a","title":"A","awaitingSince":1000}],
            "running":[{"threadId":"r","title":"R"}],
            "finished":[{"threadId":"f","title":"F","outcome":"done","completedAt":1}],
            "finishedOverflow":0
        }"#;
        let model: IslandModel = serde_json::from_str(json).expect("must parse");
        assert_eq!(model.awaiting[0].slot, "local");
        assert_eq!(model.running[0].slot, "local");
        assert_eq!(model.finished[0].slot, "local");
    }

    /// `slot` 必须原样上线：主窗口靠它决定开会话前切到哪个环境。
    #[test]
    fn slot_round_trips_through_the_wire_shape() {
        let model = IslandModel {
            awaiting: vec![IslandAwaiting {
                thread_id: "a".into(),
                slot: "gpu-1".into(),
                title: "A".into(),
                awaiting_since: 1000,
            }],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        };
        let value = serde_json::to_value(&model).expect("must serialize");
        assert_eq!(value["awaiting"][0]["slot"], "gpu-1");
    }

    /// 空模型必须先把空模型推给浮窗，再隐藏窗口。
    ///
    /// 主因回归：`apply_model` 的空分支原先只 `hide()`、从不发 `island://model`，
    /// 浮窗 React 状态因此停在上一帧；收起动画结束后的正尺寸回调又把窗口拉回来，
    /// 用户看到「打开了已完成任务，岛上还留着它」，再点那条残留行则因为
    /// `IslandSnapshot` 已空而被 `island_open_thread` 拒绝、表现为点了没反应。
    ///
    /// 为什么不断言 `is_visible()`：`tauri::test` 的 MockRuntime 把 `is_visible`
    /// 硬编码成常量 `Ok(true)`（tauri-2.11.6 `src/test/mock_runtime.rs:777`），
    /// `hide` / `show` 都是不记账的空操作。写 `!is_visible()` 恒假、写
    /// `is_visible()` 恒真，两种断言都不反映真实行为。所以这里断言**可观测的
    /// 事件载荷**，那才是浮窗真正消费的东西。
    #[test]
    fn apply_model_emits_empty_model_before_hiding_existing_window() {
        use std::sync::{Arc, Mutex};
        use tauri::Listener;

        let app = tauri::test::mock_app();
        let island = tauri::WebviewWindowBuilder::new(&app, ISLAND_WINDOW, Default::default())
            .visible(true)
            .build()
            .expect("mock island window");

        let received: Arc<Mutex<Vec<IslandModel>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        island.listen("island://model", move |event| {
            if let Ok(model) = serde_json::from_str::<IslandModel>(event.payload()) {
                sink.lock().unwrap().push(model);
            }
        });

        let empty = IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        };
        apply_model(app.handle(), empty.clone()).expect("apply_model must succeed");

        let payloads = received.lock().unwrap();
        assert_eq!(
            payloads.as_slice(),
            &[empty],
            "empty model must be emitted to the island view so it clears stale state and timers"
        );
    }

    /// 快照为空时，迟到的正尺寸上报不得走「显示」那条路径；快照非空时必须走。
    ///
    /// 为什么用 `island://screen` 做探针：MockRuntime 上报不了可见性（见上一条
    /// 测试的说明），而 `island_resize` 的完整路径必定经过 `sync_screen_info`，
    /// 它在几何变化时发 `island://screen`；空快照守卫在到达那里之前就返回。
    /// 所以「屏幕同步事件有没有发出」精确对应「守卫有没有短路」。
    #[test]
    fn island_resize_does_not_reshow_when_snapshot_is_empty() {
        use std::sync::{Arc, Mutex};
        use tauri::{Listener, Manager};

        let app = tauri::test::mock_app();
        app.manage(IslandSnapshot::new());
        app.manage(IslandScreenSnapshot::new());
        let island = tauri::WebviewWindowBuilder::new(&app, ISLAND_WINDOW, Default::default())
            .visible(false)
            .build()
            .expect("mock island window");

        // 先塞一份与默认值不同的几何：全路径一旦跑到 `sync_screen_info`，
        // `update_if_changed` 必然认为变了并发事件（默认值是 0/0/0/无刘海）。
        app.state::<IslandScreenSnapshot>().update_if_changed(
            crate::island_macos::ScreenNotchInfo {
                has_notch: true,
                notch_width: 180.0,
                notch_height: 32.0,
                screen_width: 3000.0,
            },
        );

        let screens: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&screens);
        island.listen("island://screen", move |event| {
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap_or(serde_json::Value::Null));
        });

        // 快照为空：守卫必须短路，屏幕同步一次都不该发生。
        island_resize(island.clone(), 220.0, 32.0).expect("resize must succeed");
        assert!(
            screens.lock().unwrap().is_empty(),
            "a late positive resize must short-circuit while the snapshot is empty \
             (reaching screen-sync would mean it took the show path)"
        );

        // 快照非空：完整路径必须跑到，屏幕同步恰好一次（首次 0x0 隐藏后的自愈）。
        app.state::<IslandSnapshot>().record(&IslandModel {
            awaiting: vec![],
            running: vec![IslandRunning {
                thread_id: "r1".into(),
                slot: "local".into(),
                title: "Running".into(),
            }],
            finished: vec![],
            finished_overflow: 0,
        });
        island_resize(island.clone(), 220.0, 32.0).expect("resize must succeed");
        assert_eq!(
            screens.lock().unwrap().len(),
            1,
            "positive resize must still run the full path when the snapshot is non-empty"
        );
    }

    /// `is_empty()` 只是最新一帧的镜像：初始为空、记录非空后为假、再记空回到真。
    #[test]
    fn snapshot_is_empty_tracks_latest_model() {
        let snapshot = IslandSnapshot::new();
        assert!(snapshot.is_empty());

        snapshot.record(&IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![IslandFinished {
                thread_id: "t1".into(),
                slot: "local".into(),
                title: "Done".into(),
                outcome: "completed".into(),
                completed_at: 100,
            }],
            finished_overflow: 0,
        });
        assert!(!snapshot.is_empty());

        snapshot.record(&IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        });
        assert!(snapshot.is_empty());
    }

    #[test]
    fn initial_width_matches_the_compact_no_notch_width() {
        // 首帧窗口宽度必须是**收起态（无刘海）总宽** = compactNoNotchBodyWidth(200)
        // + 2 * earWidth(10) = 220，高 = compactMinHeight(32)，均由共享
        // `geometry.json` 推导（见 `desktop/src/lib/island/notch.ts` 的同源常量）。
        // 展开态与有刘海收起态的真实宽度随后由前端测量经 `island_resize` 设置，
        // 所以这里不再钉展开态的 `bodyWidth`(472)。
        assert_eq!(initial_dimensions(), (220.0, 32.0));
        let g: IslandGeometry = serde_json::from_str(GEOMETRY_JSON).unwrap();
        assert_eq!(
            initial_dimensions(),
            (
                g.compact_no_notch_body_width + 2.0 * g.ear_width,
                g.compact_min_height,
            ),
            "first-frame window size must derive from geometry.json"
        );
    }

    /// 几何单一真源双端校验（Rust 半）：`geometry.json` 必须被正确解析，且与前端
    /// `notch.ts` 派生常量完全一致。TS 半在 `desktop/src/lib/island/contract.test.ts`。
    #[test]
    fn geometry_json_matches_the_frontend_constants() {
        let g: IslandGeometry = serde_json::from_str(GEOMETRY_JSON).unwrap();
        assert_eq!(g.ear_width, 10.0);
        assert_eq!(g.body_width, 472.0);
        assert_eq!(g.compact_wing_width, 84.0);
        assert_eq!(g.compact_no_notch_body_width, 200.0);
        assert_eq!(g.compact_min_height, 32.0);
        assert_eq!(g.expanded_no_notch_top_padding, 10.0);
        assert_eq!(
            g.body_width + g.ear_width * 2.0,
            492.0,
            "expanded width = bodyWidth + 2 * earWidth (ISLAND_EXPANDED_WIDTH_PX)"
        );
    }

    /// 跨端模型契约夹具（Rust 半）：同一份 `model-contract.json` 也被前端
    /// `contract.test.ts` 消费，双端共同钉住 `IslandModel` / `ScreenNotchInfo` 的
    /// wire 形态、缺省语义（缺 `slot` ⇒ `"local"`）与序列化往返键名。
    #[test]
    fn model_contract_json_round_trips_on_the_rust_side() {
        const CONTRACT_JSON: &str = include_str!("../../src/lib/island/model-contract.json");
        let contract: serde_json::Value = serde_json::from_str(CONTRACT_JSON).unwrap();

        let full_raw = contract.get("fullModel").expect("fullModel sample");
        let full: IslandModel = serde_json::from_value(full_raw.clone()).unwrap();
        assert!(!full.is_empty(), "fullModel must not be empty");
        assert_eq!(full.awaiting.len(), 1);
        assert_eq!(full.awaiting[0].slot, "remote-a");
        assert_eq!(full.awaiting[0].thread_id, "thread-await");
        assert_eq!(full.awaiting[0].awaiting_since, 1_700_000_000_000);
        assert_eq!(full.running.len(), 1);
        assert_eq!(full.running[0].slot, "local");
        assert_eq!(full.running[0].thread_id, "thread-run");
        assert_eq!(full.finished.len(), 1);
        assert_eq!(full.finished[0].slot, "remote-b");
        assert_eq!(full.finished[0].thread_id, "thread-done");
        assert_eq!(full.finished[0].outcome, "completed");
        assert_eq!(full.finished[0].completed_at, 1_700_000_005_000);
        assert_eq!(full.finished_overflow, 2);

        // 序列化往返：键名必须与契约夹具逐键一致（camelCase wire 形态）。
        let round_tripped = serde_json::to_value(&full).unwrap();
        assert_eq!(
            round_tripped, *full_raw,
            "fullModel must survive a deserialize→serialize round trip unchanged"
        );
        assert!(round_tripped.get("finishedOverflow").is_some());
        assert!(round_tripped["awaiting"][0].get("awaitingSince").is_some());
        assert!(round_tripped["finished"][0].get("completedAt").is_some());
        assert!(round_tripped["running"][0].get("threadId").is_some());

        // 老版本模型缺 `slot`：三条目一律缺省为 "local"。
        let legacy_raw = contract
            .get("legacyModelWithoutSlot")
            .expect("legacyModelWithoutSlot sample");
        let legacy: IslandModel = serde_json::from_value(legacy_raw.clone()).unwrap();
        assert_eq!(legacy.awaiting.len(), 1);
        assert_eq!(legacy.running.len(), 1);
        assert_eq!(legacy.finished.len(), 1);
        assert_eq!(legacy.awaiting[0].slot, "local");
        assert_eq!(legacy.running[0].slot, "local");
        assert_eq!(legacy.finished[0].slot, "local");
        assert_eq!(legacy.finished[0].outcome, "failed");

        // 空模型：`is_empty()` 为真（窗口该隐藏）；序列化键名不变。
        let empty_raw = contract.get("emptyModel").expect("emptyModel sample");
        let empty: IslandModel = serde_json::from_value(empty_raw.clone()).unwrap();
        assert!(empty.is_empty());
        assert_eq!(serde_json::to_value(&empty).unwrap(), *empty_raw);

        // 屏幕刘海几何样本：双端 `ScreenNotchInfo` 同名同形。
        let notch: crate::island_macos::ScreenNotchInfo =
            serde_json::from_value(contract.get("notchScreen").unwrap().clone()).unwrap();
        assert!(notch.has_notch);
        assert_eq!(notch.notch_width, 180.0);
        assert_eq!(notch.notch_height, 32.0);
        assert_eq!(notch.screen_width, 1512.0);
        let no_notch: crate::island_macos::ScreenNotchInfo =
            serde_json::from_value(contract.get("noNotchScreen").unwrap().clone()).unwrap();
        assert!(!no_notch.has_notch);
        assert_eq!(no_notch.notch_width, 0.0);
        assert_eq!(no_notch.notch_height, 0.0);
        assert_eq!(no_notch.screen_width, 1440.0);
        assert_eq!(
            serde_json::to_value(notch).unwrap(),
            *contract.get("notchScreen").unwrap()
        );
    }

    /// spec §2.3 / §4.2：`island_resize` 连发时 2s 内的非强制同步必须复用缓存，
    /// 不得每次都去问 AppKit（`NSScreen`）；TTL 过期或 `force = true` 时必须
    /// 重新探测并更新缓存。用注入的探测闭包 + 注入的时刻做断言，不碰真实屏幕。
    #[test]
    fn screen_snapshot_cache_reuses_within_ttl() {
        use std::cell::Cell;
        use tauri::Manager;

        let app = tauri::test::mock_app();
        app.manage(IslandScreenSnapshot::new());

        let geometry_a = crate::island_macos::ScreenNotchInfo {
            has_notch: true,
            notch_width: 180.0,
            notch_height: 32.0,
            screen_width: 1512.0,
        };
        let geometry_b = crate::island_macos::ScreenNotchInfo {
            has_notch: false,
            notch_width: 0.0,
            notch_height: 0.0,
            screen_width: 3000.0,
        };
        let geometry_c = crate::island_macos::ScreenNotchInfo {
            has_notch: true,
            notch_width: 200.0,
            notch_height: 38.0,
            screen_width: 1920.0,
        };

        assert_eq!(
            SCREEN_INFO_TTL,
            std::time::Duration::from_secs(2),
            "the cache window is specified as 2s"
        );

        let probes = Cell::new(0u32);
        let t0 = std::time::Instant::now();

        // 冷缓存：第一次非强制同步必须探测。
        let got = super::sync_screen_info_with(app.handle(), false, t0, || {
            probes.set(probes.get() + 1);
            geometry_a
        });
        assert_eq!(got, geometry_a);
        assert_eq!(probes.get(), 1, "a cold cache must probe once");

        // TTL 内（1s < 2s）：复用缓存，探测闭包一次都不能跑，即便它会给出新值。
        let got = super::sync_screen_info_with(
            app.handle(),
            false,
            t0 + std::time::Duration::from_secs(1),
            || {
                probes.set(probes.get() + 1);
                geometry_b
            },
        );
        assert_eq!(
            got, geometry_a,
            "within the TTL the cached geometry is reused"
        );
        assert_eq!(probes.get(), 1, "a cache hit must not re-query the screen");
        assert_eq!(
            app.state::<IslandScreenSnapshot>().current(),
            geometry_a,
            "a cache hit must not overwrite the snapshot"
        );

        // 到期（2s 整，不再「不足 2s」）：重新探测并写回快照。
        let got = super::sync_screen_info_with(app.handle(), false, t0 + SCREEN_INFO_TTL, || {
            probes.set(probes.get() + 1);
            geometry_b
        });
        assert_eq!(
            got, geometry_b,
            "after the TTL expires the geometry refreshes"
        );
        assert_eq!(probes.get(), 2);
        assert_eq!(app.state::<IslandScreenSnapshot>().current(), geometry_b);

        // 即使还没到期，`force = true` 也必须重新探测（`show_model` 用）。
        let got = super::sync_screen_info_with(
            app.handle(),
            true,
            t0 + SCREEN_INFO_TTL + std::time::Duration::from_millis(500),
            || {
                probes.set(probes.get() + 1);
                geometry_c
            },
        );
        assert_eq!(got, geometry_c, "a forced sync must bypass the cache");
        assert_eq!(probes.get(), 3);
        assert_eq!(app.state::<IslandScreenSnapshot>().current(), geometry_c);
    }

    /// 缓存命中时不得重复推 `island://screen`；探测到新几何时恰好推一次。
    #[test]
    fn screen_snapshot_cache_emits_only_when_probe_changes_geometry() {
        use std::cell::Cell;
        use std::sync::{Arc, Mutex};
        use tauri::{Listener, Manager};

        let app = tauri::test::mock_app();
        app.manage(IslandScreenSnapshot::new());
        let island = tauri::WebviewWindowBuilder::new(&app, ISLAND_WINDOW, Default::default())
            .build()
            .expect("mock island window");

        let screens: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&screens);
        island.listen("island://screen", move |event| {
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap_or(serde_json::Value::Null));
        });

        let geometry_a = crate::island_macos::ScreenNotchInfo {
            has_notch: true,
            notch_width: 180.0,
            notch_height: 32.0,
            screen_width: 1512.0,
        };
        let geometry_b = crate::island_macos::ScreenNotchInfo {
            screen_width: 3000.0,
            ..geometry_a
        };

        let probes = Cell::new(0u32);
        let t0 = std::time::Instant::now();
        let probe = |info| {
            probes.set(probes.get() + 1);
            info
        };

        // 首次探测：默认快照 -> A，算变化，推一次。
        super::sync_screen_info_with(app.handle(), false, t0, || probe(geometry_a));
        assert_eq!(screens.lock().unwrap().len(), 1);

        // TTL 内再次同步：缓存命中，探测闭包不跑，不推送。
        super::sync_screen_info_with(
            app.handle(),
            false,
            t0 + std::time::Duration::from_millis(500),
            || probe(geometry_b),
        );
        assert_eq!(screens.lock().unwrap().len(), 1);
        assert_eq!(probes.get(), 1);

        // 到期后探测到新几何 B：更新快照并再推一次。
        super::sync_screen_info_with(app.handle(), false, t0 + SCREEN_INFO_TTL, || {
            probe(geometry_b)
        });
        assert_eq!(
            screens.lock().unwrap().len(),
            2,
            "a refreshed probe with a new geometry must emit once more"
        );
        assert_eq!(screens.lock().unwrap()[1]["screenWidth"], 3000.0);
        assert_eq!(probes.get(), 2);
    }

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
}
