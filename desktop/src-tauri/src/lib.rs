#[cfg(desktop)]
mod app_nap;
#[cfg(desktop)]
mod bridge;
#[cfg(desktop)]
mod fs_atomic;
#[cfg(desktop)]
pub mod island;
#[cfg(desktop)]
pub mod island_macos;
#[cfg(desktop)]
mod login_shell_path;
#[cfg(target_os = "macos")]
pub mod menu;
#[cfg(desktop)]
mod remote;
#[cfg(desktop)]
pub mod window;

/// 本壳的构建标识（由 `build.rs` 注入）。
///
/// 缺失时退回 `"release"`：宁可开关全部失效，也不让未验证的功能漏给用户
/// （与 `yi-agent-flags::build_kind` 的兜底一致）。
#[cfg(desktop)]
const BUILD_KIND: &str = match option_env!("YI_AGENT_BUILD_KIND") {
    Some(kind) => kind,
    None => "release",
};

#[cfg(desktop)]
const WRAPPER_VERSION: &str = match option_env!("YI_AGENT_WRAPPER_VERSION") {
    Some(version) => version,
    None => "0.0.0",
};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 全进程只展开一次 `generate_context!()`：探针与正式启动共用同一份
    // context，否则两份 `_EMBED_INFO_PLIST` 静态符号会在链接期撞车。
    let context = tauri::generate_context!();

    // 必须在任何开关判定之前。OnceLock：重复调用无副作用。
    #[cfg(desktop)]
    yi_agent_flags::set_build_info(BUILD_KIND, WRAPPER_VERSION);

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init());

    // 桌面端自带 app-server 侧车（经 stdio 驱动）；iOS 是纯 WebSocket 客户端，
    // **没有侧车**（见 `desktop/src/transportFactory.ts`）。故侧车管理只在桌面注册，
    // 否则 iOS 构建会去找一个它用不上的 externalBin（并试图 spawn 它）。
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        // 单实例锁：第二次启动的进程在插件初始化阶段就退出，
        // 并把参数交给已在运行的实例；回调里把主窗口拉回前台。
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            window::reveal_main_window(app);
        }))
        .manage(bridge::Sidecar::new())
        // macOS App Nap 抑制：保持桌面壳后台时仍实时消费 sidecar stdio，
        // 避免反压 app-server 出口队列。非 macOS 为 no-op。
        .manage(app_nap::AppNapGuard::acquire())
        // 浮窗的模型快照：`island_open_thread` 用它校验要被打开的会话确实
        // 出现在浮窗当前看到的内容里。
        .manage(island::IslandSnapshot::new())
        // 最近一次探测到的主屏刘海几何：屏幕变化时据此判断要不要推 island://screen。
        .manage(island::IslandScreenSnapshot::new())
        // 显示器变更尾随校正的去抖代次器。
        .manage(island::ScreenReconcileCoalescer::new())
        .invoke_handler(tauri::generate_handler![
            bridge::rpc,
            bridge::rpc_respond,
            bridge::set_relay_url,
            bridge::restart_sidecar,
            bridge::kill_remote_slots,
            bridge::prepare_for_update,
            bridge::remote_connect,
            bridge::remote_disconnect,
            bridge::remote_stop_server,
            bridge::remote_status,
            bridge::remote_enabled,
            bridge::remote_list,
            bridge::remote_upsert,
            bridge::remote_remove,
            bridge::remote_workspace_add,
            bridge::remote_workspace_remove,
            bridge::remote_trust_host,
            island::island_report,
            island::island_open_thread,
            island::island_resize,
            island::island_state,
            island::island_screen_info,
            island::island_set_enabled
        ])
        .setup(|app| {
            bridge::spawn(app.handle(), crate::remote::profile::ProfileKey::Local)?;
            // Restore the saved geometry when it still fits a connected monitor;
            // only a first launch (or an unusable state file) falls back to the
            // cosmetic fit. Sizing is cosmetic: log and continue rather than
            // fail launch.
            if let Err(err) = window::restore_or_fit_main_window(app.handle()) {
                eprintln!("[window] restore/fit failed: {err}");
            }
            window::track_main_window_state(app.handle());
            #[cfg(target_os = "macos")]
            {
                let mac_menu = menu::build_macos_menu(app.handle())?;
                app.set_menu(mac_menu)?;
                app.on_menu_event(|app, event| {
                    menu::handle_menu_event(app, event.id().as_ref());
                });
            }
            // 浮窗只在开关打开时才有意义；先建好并保持隐藏，等主窗口第一份
            // 模型到达再显示（设计文档 §10「保活」）。失败只记日志：岛是
            // 附加能力，不该让主窗口启动失败。
            //
            // 灵动岛已从 `yi-agent-flags` 的实验开关毕业为正式偏好：开关存在
            // `preferences.json` 的 `dynamic_island_enabled` 键（设置 →「特色
            // 功能」写入，默认关闭），因此这里直接读那份文件，不再问 flags 注册表。
            //
            // 灵动岛只在 macOS 存在（刘海专属）；其他平台不读偏好也不建窗。
            #[cfg(target_os = "macos")]
            {
                let screen_handle = app.handle().clone();
                let screen_observer = island_macos::register_screen_change_observer(move || {
                    island::schedule_screen_reconcile(&screen_handle);
                });
                tauri::Manager::manage(app, screen_observer);
            }
            #[cfg(target_os = "macos")]
            if bridge::load_dynamic_island_enabled() {
                if let Err(err) = island::ensure_window(app.handle()) {
                    eprintln!("[island] window creation failed: {err}");
                }
            }
            Ok(())
        });

    let app = builder
        .build(context)
        .expect("error while building tauri application");

    // Two desktop policies, applied on every run-loop event:
    //
    // * Closing the main window hides it instead of quitting, so the app keeps
    //   running in the Dock like every other Mac app. `Reopen` (the Dock click)
    //   only exists on macOS.
    // * A real quit (`Cmd+Q`, Dock → Quit, or the framework's own exit) stops the
    //   supervisors before they can respawn a sidecar, then terminates the
    //   sidecars. There is no drain to wait for: the runtime is no longer leased,
    //   so the quit path never blocks on a reclaim budget and defaults to exit.
    //
    // Both belong to the desktop shell: iOS has no sidecar and no window to hide,
    // so the callback stays empty there and the framework handles the event alone.
    app.run(|app, event| {
        #[cfg(desktop)]
        {
            if let tauri::RunEvent::ExitRequested { .. } = event {
                bridge::begin_shutdown(app);
                bridge::kill_all_slots(app);
            }
        }
        #[cfg(target_os = "macos")]
        window::handle_run_event(app, &event);
        // Windows / Linux：关主窗口 = 彻底退出（销毁浮窗、停 sidecar、退出事件循环）。
        #[cfg(all(desktop, not(target_os = "macos")))]
        window::handle_run_event(app, &event);
        #[cfg(not(desktop))]
        let _ = (app, event);
    });
}
