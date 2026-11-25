//! `flags.json` 的读写，以及「默认 → 文件 → 环境变量 → 构建类型硬闸」的取值链。

use std::path::{Path, PathBuf};

use crate::error::FlagError;
use crate::registry::{REGISTRY, find};

/// 一个取值来自哪一层。`flags status` 要把它打出来——值不对时八成是环境变量盖了文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Default,
    File,
    Env,
    /// 构建类型不是 dev，硬闸把所有开关注销。
    BuildKind,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Default => "default",
            Source::File => "file",
            Source::Env => "env",
            Source::BuildKind => "build-kind",
        }
    }
}

/// `flags/list` 与服务端表格共用的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagView {
    pub name: String,
    pub summary: String,
    pub enabled: bool,
    pub expires_on: String,
    pub source: Source,
}

/// `$YI_AGENT_HOME/flags.json`（未设置时 `$HOME/.yi-agent/flags.json`）。
pub fn flags_path() -> Option<PathBuf> {
    instance_home().map(|home| home.join("flags.json"))
}

/// 实例状态根。与 `yi_agent_store::paths::instance_home` **逐字一致**
/// （含「覆盖值不以 `.yi-agent` 结尾就补一层」的归一化），有对照测试钉住。
///
/// 刻意不依赖 `yi-agent-store`：那个 crate 带 `rusqlite`（bundled），桌面壳
/// 一旦依赖本 crate 做开关判定，就会把整个 SQLite 链进 Tauri 二进制。
fn instance_home() -> Option<PathBuf> {
    let override_value = std::env::var_os("YI_AGENT_HOME").filter(|value| !value.is_empty());
    if let Some(dir) = override_value {
        let dir = PathBuf::from(dir);
        if dir.as_os_str().is_empty() {
            // fall through to the default
        } else if dir.file_name() == Some(std::ffi::OsStr::new(".yi-agent")) {
            return Some(dir);
        } else {
            return Some(dir.join(".yi-agent"));
        }
    }
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".yi-agent"))
}

/// 文件里只存开着的键与否；缺省一律视为关。
fn load_map(path: &Path) -> serde_json::Map<String, serde_json::Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Default::default();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        // 坏文件不阻断启动；下一次写入会把它覆盖成合法结构。
        return Default::default();
    };
    value
        .get("flags")
        .and_then(|f| f.as_object())
        .cloned()
        .unwrap_or_default()
}

/// 读一个键的落盘值。未注册的名字一律当作不存在。
pub fn read_at(path: &Path, name: &str) -> Result<Option<bool>, FlagError> {
    if find(name).is_none() && !crate::registry::is_test_known(name) {
        return Ok(None);
    }
    Ok(load_map(path).get(name).and_then(|v| v.as_bool()))
}

/// 插件清单声明的开关：**不要求**名字在宿主注册表里登记过。
///
/// # 为什么必须另开一条路
///
/// 宿主注册表（[`REGISTRY`]）是**宿主自己**的功能开关清单。插件清单里的
/// `switch_key` 是插件自述的，主程序拿到的是字符串而不是一个注册项——要求它
/// 先登记就等于「装一个插件要在主程序里改一次代码」，与「加插件不用改主程序」
/// 直接冲突，而且第二个插件永远忘了改。
///
/// 拼写保护仍然存在，但落在**清单**这一层：`switch_key` 必填非空，且它决定
/// 的是「这个插件该不该起」，读不到的键一律当作关——不会把未知键当成开。
///
/// # 为什么看板内建之后仍然保留
///
/// 看板现在是内建组件，它的 `switch_key` 与宿主注册项同名（[`crate::registry::KANBAN_FLAG`]），
/// 走 [status_at] 也能读出正确值。但这条函数**不删**：它测的是「未知键一律当关」
/// 这条安全属性，任何清单声明了一个没登记的键时都靠它守住「读不到不等于开」。
/// 删掉它等于把这份保护连带丢掉，而收益只是少一个几十行的函数。
pub fn status_for_switch_at(
    path: &Path,
    switch_key: &str,
    build_kind: &str,
    env_override: Option<&str>,
) -> (bool, Source) {
    if build_kind != "dev" {
        return (false, Source::BuildKind);
    }
    if let Some(raw) = env_override {
        return (raw == "1", Source::Env);
    }
    match load_map(path)
        .get(switch_key)
        .and_then(|value| value.as_bool())
    {
        Some(value) => (value, Source::File),
        None => (false, Source::Default),
    }
}

/// 「默认 → 文件 → 环境变量 → 构建类型」的完整取值链。
pub fn status_at(
    path: &Path,
    name: &str,
    build_kind: &str,
    env_override: Option<&str>,
) -> (bool, Source) {
    if build_kind != "dev" {
        return (false, Source::BuildKind);
    }
    if let Some(raw) = env_override {
        return (raw == "1", Source::Env);
    }
    match read_at(path, name) {
        Ok(Some(value)) => (value, Source::File),
        _ => (false, Source::Default),
    }
}

/// 生产入口：用真实构建类型与真实环境变量。
pub fn is_enabled(name: &str) -> bool {
    status(name).map(|(enabled, _)| enabled).unwrap_or(false)
}

pub fn status(name: &str) -> Option<(bool, Source)> {
    let path = flags_path()?;
    let env = env_override_for(name);
    Some(status_at(&path, name, crate::build_kind(), env.as_deref()))
}

/// `YI_AGENT_FLAG_<NAME>`：临时覆盖，用于「不改进程配置就试一下开关」。
fn env_override_for(name: &str) -> Option<String> {
    let key = format!(
        "YI_AGENT_FLAG_{}",
        name.to_ascii_uppercase().replace('-', "_")
    );
    std::env::var(&key).ok().filter(|v| !v.is_empty())
}

/// 写一个键。原子替换：先写临时文件再 rename，避免读到半截 JSON。
pub fn write_at(path: &Path, name: &str, enabled: bool) -> Result<(), FlagError> {
    if find(name).is_none() && !crate::registry::is_test_known(name) {
        return Err(FlagError::UnknownFlag(name.to_string()));
    }
    let mut map = load_map(path);
    map.insert(name.to_string(), serde_json::Value::Bool(enabled));
    let document = serde_json::json!({ "version": 1, "flags": map });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(FlagError::Io)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&document).unwrap())
        .map_err(FlagError::Io)?;
    std::fs::rename(&tmp, path).map_err(FlagError::Io)
}

/// 列出全部注册项及其生效值。
pub fn all_at(path: &Path, build_kind: &str) -> Vec<FlagView> {
    REGISTRY
        .iter()
        .map(|def| {
            let env = env_override_for(def.name);
            let (enabled, source) = status_at(path, def.name, build_kind, env.as_deref());
            FlagView {
                name: def.name.to_string(),
                summary: def.summary.to_string(),
                enabled,
                expires_on: def.expires_on.to_string(),
                source,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // 说明：以下用例通过 `set_at` / `read_at` 注入路径，不改进程环境变量
    // （cargo 并行跑测试，全局量会让用例互相竞态）。唯一例外是环境变量层，
    // 那几个用例用 `serial` 风格的互斥量串行。

    /// 改环境变量是进程级副作用，cargo 并行跑测试时必须串行。
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 路径解析必须与 `yi-agent-store` 逐字一致——两侧读的必须是同一个文件，
    /// 否则桌面壳看到的开关永远与 app-server 写的不一致。
    #[test]
    fn instance_home_matches_the_store_crate() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for value in [
            None,
            Some("/tmp/x"),
            Some("/tmp/x/.yi-agent"),
            Some("/tmp/x/"),
        ] {
            // SAFETY: 本用例独占地改环境变量，并立刻恢复。
            let previous = std::env::var_os("YI_AGENT_HOME");
            match value {
                Some(v) => unsafe { std::env::set_var("YI_AGENT_HOME", v) },
                None => unsafe { std::env::remove_var("YI_AGENT_HOME") },
            }
            let ours = instance_home();
            let theirs = if value.is_some() {
                Some(yi_agent_store::paths::instance_home().expect("store resolves an override"))
            } else {
                // 无覆盖时两者都退化为 `$HOME/.yi-agent`；比较尾段即可，
                // 避免测试受真实 HOME 影响。
                None
            };
            match value {
                Some(raw) => assert_eq!(
                    ours.as_deref(),
                    theirs.as_deref(),
                    "`{raw}` must resolve identically"
                ),
                None => assert!(
                    ours.as_ref().is_some_and(|p| p.ends_with(".yi-agent")),
                    "unset must fall back to $HOME/.yi-agent"
                ),
            }
            match previous {
                Some(v) => unsafe { std::env::set_var("YI_AGENT_HOME", v) },
                None => unsafe { std::env::remove_var("YI_AGENT_HOME") },
            }
        }
    }

    #[test]
    fn a_missing_file_means_everything_is_off() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        assert_eq!(read_at(&path, "known").unwrap(), None);
    }

    #[test]
    fn a_saved_value_round_trips() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        write_at(&path, "known", true).unwrap();
        assert_eq!(read_at(&path, "known").unwrap(), Some(true));
        write_at(&path, "known", false).unwrap();
        assert_eq!(read_at(&path, "known").unwrap(), Some(false));
    }

    #[test]
    fn a_corrupt_file_reads_as_empty_instead_of_failing_startup() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(read_at(&path, "known").unwrap(), None);
    }

    #[test]
    fn writing_an_unregistered_name_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        let err = write_at(&path, "no_such_flag", true).unwrap_err();
        assert!(matches!(err, FlagError::UnknownFlag(_)), "got {err:?}");
    }

    #[test]
    fn a_manifest_declared_switch_needs_no_registry_entry() {
        // 插件清单自述 `switch_key`；主程序不该要求它先在注册表登记。
        // 第二个插件因此不需要改主程序代码。
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        std::fs::write(
            &path,
            r#"{"version":1,"flags":{"some_plugin_switch":true}}"#,
        )
        .unwrap();
        assert_eq!(
            status_for_switch_at(&path, "some_plugin_switch", "dev", None),
            (true, Source::File)
        );
        // 清单里没有的键仍然是关，不会被当成开。
        assert_eq!(
            status_for_switch_at(&path, "never_declared", "dev", None),
            (false, Source::Default)
        );
    }

    #[test]
    fn a_manifest_switch_is_still_subject_to_the_build_kind_gate() {
        // 这条捷径只跳过「注册表登记」，不跳过 stable 硬闸。
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        std::fs::write(&path, r#"{"version":1,"flags":{"k":true}}"#).unwrap();
        assert_eq!(
            status_for_switch_at(&path, "k", "release", Some("1")),
            (false, Source::BuildKind)
        );
    }

    #[test]
    fn unknown_keys_in_the_file_are_ignored() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        std::fs::write(&path, r#"{"version":1,"flags":{"bogus_key":true}}"#).unwrap();
        assert_eq!(read_at(&path, "bogus_key").unwrap(), None);
    }

    #[test]
    fn the_build_kind_gate_wins_over_everything() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        write_at(&path, "known", true).unwrap();
        let (enabled, source) = status_at(&path, "known", "release", Some("1"));
        assert!(!enabled, "a release build must not honour any flag");
        assert_eq!(source, Source::BuildKind);
    }

    #[test]
    fn a_dev_build_reads_the_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        write_at(&path, "known", true).unwrap();
        let (enabled, source) = status_at(&path, "known", "dev", None);
        assert!(enabled);
        assert_eq!(source, Source::File);
    }

    #[test]
    fn an_env_override_beats_the_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        write_at(&path, "known", true).unwrap();
        let (enabled, source) = status_at(&path, "known", "dev", Some("0"));
        assert!(!enabled);
        assert_eq!(source, Source::Env);
    }

    #[test]
    fn an_absent_flag_reports_the_default_source() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        let (enabled, source) = status_at(&path, "known", "dev", None);
        assert!(!enabled);
        assert_eq!(source, Source::Default);
    }

    #[test]
    fn a_nogit_build_is_treated_like_release() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("flags.json");
        write_at(&path, "known", true).unwrap();
        let (enabled, source) = status_at(&path, "known", "nogit", None);
        assert!(!enabled);
        assert_eq!(source, Source::BuildKind);
    }
}
