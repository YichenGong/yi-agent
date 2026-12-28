//! 状态目录与宿主 `Layout` 的路径关系。
//!
//! 宿主的 `Layout::for_workdir` 固定为：
//! - `state_dir`   = `<workdir>/.yi-agent/superpowers-kanban`
//! - `runtime_dir` = `<workdir>/.yi-agent/runtime`
//! - 项目层偏好     = `<workdir>/.yi-agent/preferences.json`
//!
//! 插件只拿到 `state_dir`，其余都要推导出来。把推导集中在这里，是为了让
//! 「写开关的位置」和「报告项目根的位置」不可能各自漂移。

use std::path::{Path, PathBuf};

/// 项目层偏好路径：`<workdir>/.yi-agent/preferences.json`。
pub fn project_preferences_path(state_dir: &Path) -> PathBuf {
    state_dir
        .parent()
        .unwrap_or(state_dir)
        .join("preferences.json")
}

/// 项目根：`<state_dir>` 的上上级（`…/.yi-agent/superpowers-kanban` → `…`）。
///
/// 取的是 `state_dir` 的**祖父**目录而不是父目录：父目录是 `.yi-agent` 本身，
/// 那是配置目录，不是项目根。
pub fn project_root(state_dir: &Path) -> PathBuf {
    state_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(state_dir)
        .to_path_buf()
}

/// 实例根：`$YI_AGENT_HOME/.yi-agent`（末级不是 `.yi-agent` 就补一层），
/// 未设置则 `$HOME/.yi-agent`。
///
/// 规则本身只有一份实现，在零依赖的 [`yi_agent_paths`]；这里只做转发，不再有
/// 第二份可以漂移的副本。宿主、`yi-agent-flags`、socket 解析全都调同一个函数。
///
/// **为什么全局层偏好必须跟着它走**：`YI_AGENT_HOME` 是"这是哪个实例"的唯一
/// 答案。多实例并存时（开发版与正式版各一个）若全局层仍然读 `$HOME`，两个实例
/// 会共用同一份偏好，一个实例的开关会悄悄改变另一个实例的行为——这正是
/// 打包独立 app 时踩过的坑。跟随实例根，副作用就只落在自己那份上。
pub fn instance_home() -> Option<PathBuf> {
    yi_agent_paths::instance_home()
}

/// 全局层偏好路径：`<实例根>/preferences.json`。解析不出实例根时返回 `None`。
pub fn global_preferences_path() -> Option<PathBuf> {
    instance_home().map(|root| root.join("preferences.json"))
}

pub fn global_settings_path() -> Option<PathBuf> {
    let home = yi_agent_paths::os_home()?;
    global_settings_path_in(&home)
}

/// 插件自己的全局配置目录：`$HOME/.yi-agent/plugins/superpowers-kanban/`。
///
/// 与 `$HOME/.yi-agent/superpowers-kanban/`（看板状态 + `leases/`）刻意分开：
/// 那个是**运行时状态**，这个是**用户配置**。混在一起时，清理状态目录会连带
/// 抹掉用户的并发配额。
pub fn global_plugin_dir(home: &Path) -> PathBuf {
    home.join(".yi-agent")
        .join("plugins")
        .join("superpowers-kanban")
}

/// [`global_plugin_dir`] 下的配置文件路径。
pub fn global_settings_path_in(home: &Path) -> Option<PathBuf> {
    Some(global_plugin_dir(home).join("superpowers-kanban.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `project_root` 取 state_dir 的祖父（项目根），不是 `.yi-agent` 配置目录；
    /// 浅路径不 panic。
    #[test]
    fn project_root_is_the_grandparent_of_the_state_directory() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "derives_root_from_state_dir",
                "/proj/.yi-agent/superpowers-kanban",
                "/proj",
            ),
            ("shallow_state_dir_does_not_panic", "state", "state"),
        ];
        for (name, state_dir, expected) in cases {
            let resolved = project_root(Path::new(state_dir));
            assert_eq!(
                resolved,
                PathBuf::from(expected),
                "case `{name}`: project_root({state_dir:?})"
            );
            if let Some(parent) = Path::new(state_dir).parent() {
                // 这是曾经写错的地方：父目录是 `.yi-agent`，不是项目根。
                assert_ne!(
                    resolved, parent,
                    "case `{name}`: project_root must not be the `.yi-agent` parent"
                );
            }
        }
    }

    #[test]
    fn project_preferences_live_beside_the_state_directory() {
        assert_eq!(
            project_preferences_path(Path::new("/proj/.yi-agent/superpowers-kanban")),
            PathBuf::from("/proj/.yi-agent/preferences.json")
        );
    }

    #[test]
    fn the_global_layer_follows_the_instance_root() {
        // 用一个真实的临时目录验证：全局层偏好在**实例根**下，不是 `$HOME/.yi-agent`。
        // 这条钉住「开发版与正式版各一个实例时，开关互不影响」。
        // 串行执行，避免与并行测试争环境变量。
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let instance = dir.path().join("instance");
        let previous_home = std::env::var_os("YI_AGENT_HOME");
        let previous_user = std::env::var_os("HOME");
        // SAFETY: 环境变量在测试里被串行化（上面的 LOCK），且下面立即复原。
        unsafe {
            std::env::set_var("YI_AGENT_HOME", &instance);
            std::env::set_var("HOME", dir.path().join("home"));
        }
        let resolved = global_preferences_path();
        unsafe {
            match previous_home {
                Some(value) => std::env::set_var("YI_AGENT_HOME", value),
                None => std::env::remove_var("YI_AGENT_HOME"),
            }
            match previous_user {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
        }
        assert_eq!(
            resolved,
            Some(instance.join(".yi-agent").join("preferences.json")),
            "the global layer must live under the instance root, not under `$HOME`"
        );
    }
}
