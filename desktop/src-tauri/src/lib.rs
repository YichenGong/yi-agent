#[cfg(desktop)]
mod bridge;
#[cfg(desktop)]
mod foreground_root;
/// 桌面壳持有的 runtime 租约、退出屏障。
///
/// 必须由壳持有而不是 sidecar：App 的身份不能随 app-server 重启改变，残留的
/// sidecar 也不能替一个已经退出的 App 续租。
#[cfg(desktop)]
pub mod island;
#[cfg(desktop)]
pub mod island_macos;
#[cfg(desktop)]
mod login_shell_path;
#[cfg(desktop)]
mod remote;
#[cfg(desktop)]
pub mod runtime_lifecycle;
pub mod runtime_management;
mod runtime_manifest;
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
        .manage(bridge::Sidecar::new())
        // 浮窗的模型快照：`island_open_thread` 用它校验要被打开的会话确实
        // 出现在浮窗当前看到的内容里。
        .manage(island::IslandSnapshot::new())
        // 最近一次探测到的主屏刘海几何：屏幕变化时据此判断要不要推 island://screen。
        .manage(island::IslandScreenSnapshot::new())
        .invoke_handler(tauri::generate_handler![
            bridge::rpc,
            bridge::rpc_respond,
            bridge::set_relay_url,
            bridge::restart_sidecar,
            bridge::kill_remote_slots,
            bridge::remote_connect,
            bridge::remote_disconnect,
            bridge::remote_status,
            bridge::remote_enabled,
            bridge::remote_list,
            bridge::remote_upsert,
            bridge::remote_remove,
            runtime_lifecycle::runtime_acquire_project,
            runtime_lifecycle::runtime_release_project,
            runtime_lifecycle::runtime_registered_projects,
            runtime_lifecycle::runtime_quit_outcome,
            runtime_lifecycle::runtime_status,
            runtime_lifecycle::runtime_preview,
            runtime_lifecycle::runtime_confirm,
            runtime_lifecycle::runtime_operation,
            runtime_lifecycle::runtime_active_operation,
            runtime_lifecycle::runtime_known_scopes,
            runtime_lifecycle::runtime_scope_for_project,
            runtime_lifecycle::runtime_migration_preview,
            runtime_lifecycle::runtime_migration_confirm,
            runtime_lifecycle::runtime_migration_operation,
            runtime_lifecycle::runtime_active_migration,
            foreground_root::foreground_root_recovery_inspect,
            foreground_root::foreground_root_recovery_prepare,
            foreground_root::foreground_root_recovery_confirm,
            foreground_root::foreground_root_recovery_operation,
            island::island_report,
            island::island_open_thread,
            island::island_resize,
            island::island_state,
            island::island_screen_info,
            island::island_set_enabled
        ])
        .setup(|app| {
            // 先装生命周期状态：`spawn` 起的监督循环与窗口事件都可能立刻用到它。
            runtime_lifecycle::install(app.handle());
            bridge::spawn(app.handle(), crate::remote::profile::ProfileKey::Local)?;
            // Sizing is cosmetic: log and continue rather than fail launch.
            if let Err(err) = window::fit_main_window(app.handle()) {
                eprintln!("[window] fit failed: {err}");
            }
            // 浮窗只在开关打开时才有意义；先建好并保持隐藏，等主窗口第一份
            // 模型到达再显示（设计文档 §10「保活」）。失败只记日志：岛是
            // 附加能力，不该让主窗口启动失败。
            //
            // 灵动岛已从 `yi-agent-flags` 的实验开关毕业为正式偏好：开关存在
            // `preferences.json` 的 `dynamic_island_enabled` 键（设置 →「特色
            // 功能」写入，默认关闭），因此这里直接读那份文件，不再问 flags 注册表。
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
    // * A real quit (`Cmd+Q`, Dock → Quit, or the framework's own exit) first
    //   releases every project's runtime lease, in parallel, under one budget.
    //
    // Both belong to the desktop shell: iOS has no sidecar, no runtime leases
    // (`runtime_lifecycle` is `cfg(desktop)`) and no window to hide, so the
    // callback stays empty there and the framework handles the event alone.
    app.run(|app, event| {
        #[cfg(desktop)]
        runtime_lifecycle::handle_run_event(app, &event);
        #[cfg(target_os = "macos")]
        window::handle_run_event(app, &event);
        #[cfg(not(desktop))]
        let _ = (app, event);
    });
}
