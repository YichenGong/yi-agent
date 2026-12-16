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

    let settings = MenuItem::with_id(
        app,
        ID_OPEN_SETTINGS,
        "Settings...",
        true,
        Some("CmdOrCtrl+,"),
    )?;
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

    let new_thread =
        MenuItem::with_id(app, ID_NEW_THREAD, "New Thread", true, Some("CmdOrCtrl+N"))?;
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
    let zoom_reset =
        MenuItem::with_id(app, ID_ZOOM_RESET, "Actual Size", true, Some("CmdOrCtrl+0"))?;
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
