use std::path::Path;

use serde::Deserialize;

/// 开关的唯一键名。
///
/// 三处必须**同名**，这是设计意图而不是巧合：
/// - 监督器读的清单 `switch_key`（与 `always_on` 一起决定起不起进程）；
/// - 看板自己读 `preferences.json` 时用的键（决定派不派活）；
/// - `kanban/add` 写记录时引用的键（`added.json` 的 `switch_at_add`）。
///
/// 旧版设置页的实验开关键也用过它，但 `superpowers_kanban` 已从
/// `yi-agent-flags` 毕业——保留同名只为让旧清单与旧偏好文件仍然可读，不再有
/// 任何实验注册表条目靠它。
pub const SWITCH_KEY: &str = "superpowers_kanban";

/// 迁移期旧键：只读，不写。
pub const LEGACY_SWITCH_KEY: &str = "superpowers_board";

/// 单层偏好里记录的开关值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchValue {
    Enabled,
    Disabled,
}

/// 解析后生效的开关。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardSwitch {
    Enabled,
    Disabled,
}

impl BoardSwitch {
    pub fn is_enabled(self) -> bool {
        matches!(self, BoardSwitch::Enabled)
    }
}

/// 两层解析：项目层覆盖全局层；两层都缺失 → 默认开启。
///
/// 看板已转正为默认功能，不再依赖宿主 `flags.json`；项目层或全局层
/// `preferences.json` 显式写 `false`（如 `yi-agent kanban off`）仍可暂停推进。
pub fn resolve(global: Option<SwitchValue>, project: Option<SwitchValue>) -> BoardSwitch {
    match project.or(global) {
        Some(SwitchValue::Disabled) => BoardSwitch::Disabled,
        Some(SwitchValue::Enabled) | None => BoardSwitch::Enabled,
    }
}

/// 从 `preferences.json` 文本里读出开关键：优先 `superpowers_kanban`，
/// 回退旧键 `superpowers_board`（迁移期兼容）。
///
/// 文件损坏、缺键或类型不对一律返回 `None`（调用方视作"该层未设置"），绝不 panic。
/// 其他键（如 `subagent_runtime`）被忽略，因此可以安全读取现有偏好文件。
pub fn parse_switch_json(text: &str) -> Option<SwitchValue> {
    #[derive(Deserialize)]
    struct Preferences {
        superpowers_kanban: Option<bool>,
        superpowers_board: Option<bool>,
    }
    let parsed: Preferences = serde_json::from_str(text).ok()?;
    match parsed.superpowers_kanban.or(parsed.superpowers_board)? {
        true => Some(SwitchValue::Enabled),
        false => Some(SwitchValue::Disabled),
    }
}

/// 读一层偏好：缺失 / 损坏 / 缺键一律 `None`（视作"该层未设置"）。
pub fn read_layer(path: &Path) -> Option<SwitchValue> {
    let text = std::fs::read_to_string(path).ok()?;
    parse_switch_json(&text)
}

/// 跨进程排他锁：打开 sibling `.<filename>.lock` 并阻塞取 `flock`。
///
/// `preferences.json` 同时被桌面侧车与 kanban 插件读写，只靠进程内串行化会
/// 互相覆盖掉顶层键。锁文件永不 unlink，drop 关闭描述符即释放。
fn acquire_cross_process_lock(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("preferences.json");
    let lock_path = path.with_file_name(format!(".{file_name}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    loop {
        match file.lock() {
            Ok(()) => return Ok(file),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

/// 写一层偏好：读-改-写整个 JSON 对象（保留 `subagent_runtime` 等其他键），
/// 只设置新键 `superpowers_kanban`；temp + rename 原子替换。
///
/// 只写新键、不删旧键：迁移期旧键仍然可读，删它属于清理而非本工具的职责。
pub fn write_layer(path: &Path, value: SwitchValue) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _lock = acquire_cross_process_lock(path)?;
    let mut object = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    object.insert(
        "superpowers_kanban".to_string(),
        serde_json::Value::Bool(matches!(value, SwitchValue::Enabled)),
    );
    let body = serde_json::to_string_pretty(&serde_json::Value::Object(object))
        .map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body)?;
    yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, path)
}

/// 读任意布尔偏好键（如 `board_auto_merge`）。缺失/损坏/类型不符一律 `None`。
pub fn read_bool(path: &Path, key: &str) -> Option<bool> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get(key)?.as_bool()
}

/// 写任意布尔偏好键（读-改-写，保留其他键；temp + rename 原子替换）。
pub fn write_bool(path: &Path, key: &str, value: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _lock = acquire_cross_process_lock(path)?;
    let mut object = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    object.insert(key.to_string(), serde_json::Value::Bool(value));
    let body = serde_json::to_string_pretty(&serde_json::Value::Object(object))
        .map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body)?;
    yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_legacy_key_when_the_new_one_is_absent() {
        assert_eq!(
            parse_switch_json(r#"{"superpowers_board": true}"#),
            Some(SwitchValue::Enabled)
        );
    }

    #[test]
    fn the_new_key_wins_over_the_legacy_one() {
        assert_eq!(
            parse_switch_json(r#"{"superpowers_board": true, "superpowers_kanban": false}"#),
            Some(SwitchValue::Disabled)
        );
    }

    #[test]
    fn the_project_layer_overrides_the_global_layer() {
        assert_eq!(
            resolve(Some(SwitchValue::Enabled), Some(SwitchValue::Disabled)),
            BoardSwitch::Disabled
        );
        assert_eq!(
            resolve(Some(SwitchValue::Disabled), Some(SwitchValue::Enabled)),
            BoardSwitch::Enabled
        );
    }

    #[test]
    fn a_missing_project_layer_inherits_the_global_layer() {
        assert_eq!(
            resolve(Some(SwitchValue::Enabled), None),
            BoardSwitch::Enabled
        );
        assert_eq!(
            resolve(Some(SwitchValue::Disabled), None),
            BoardSwitch::Disabled
        );
    }

    #[test]
    fn both_layers_missing_defaults_to_enabled() {
        assert_eq!(resolve(None, None), BoardSwitch::Enabled);
    }

    #[test]
    fn json_parsing_reads_the_board_key() {
        assert_eq!(
            parse_switch_json(r#"{"superpowers_board": true}"#),
            Some(SwitchValue::Enabled)
        );
        assert_eq!(
            parse_switch_json(r#"{"superpowers_board": false}"#),
            Some(SwitchValue::Disabled)
        );
    }

    #[test]
    fn a_broken_or_irrelevant_file_yields_none_instead_of_panicking() {
        assert_eq!(parse_switch_json("not json"), None);
        assert_eq!(parse_switch_json("{}"), None);
        assert_eq!(parse_switch_json(r#"{"other": 1}"#), None);
    }

    #[test]
    fn a_wrong_typed_switch_value_is_treated_as_unset() {
        // 类型不对（字符串/数字）不是解析错误，而是"该层未设置"：返回 None 且绝不 panic。
        assert_eq!(parse_switch_json(r#"{"superpowers_board":"yes"}"#), None);
        assert_eq!(parse_switch_json(r#"{"superpowers_board":1}"#), None);
        assert_eq!(parse_switch_json(r#"{"superpowers_board":null}"#), None);
    }

    #[test]
    fn an_unset_layer_falls_through_to_the_other_layer() {
        // 项目层类型不对 → 视作未设置，必须继承全局层而不是被读成 false。
        assert_eq!(parse_switch_json(r#"{"superpowers_board":"yes"}"#), None);
        assert_eq!(
            resolve(Some(SwitchValue::Enabled), None),
            BoardSwitch::Enabled
        );
    }

    #[test]
    fn a_preferences_file_keeps_its_other_keys_untouched_on_read() {
        // 现有 preferences.json 里已有 subagent_runtime 等键，读取必须忽略它们。
        assert_eq!(
            parse_switch_json(r#"{"subagent_runtime":"always","superpowers_board":true}"#),
            Some(SwitchValue::Enabled)
        );
    }

    #[test]
    fn writing_sets_the_new_key_and_preserves_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        std::fs::write(&path, r#"{"subagent_runtime":"always"}"#).unwrap();
        write_layer(&path, SwitchValue::Enabled).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["superpowers_kanban"], true);
        assert_eq!(value["subagent_runtime"], "always");
        assert_eq!(parse_switch_json(&text), Some(SwitchValue::Enabled));
    }

    #[test]
    fn writing_into_a_missing_directory_creates_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".yi-agent/preferences.json");
        write_layer(&path, SwitchValue::Disabled).unwrap();
        assert_eq!(read_layer(&path), Some(SwitchValue::Disabled));
    }

    #[test]
    fn writing_replaces_a_previous_value_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        write_layer(&path, SwitchValue::Enabled).unwrap();
        write_layer(&path, SwitchValue::Disabled).unwrap();
        assert_eq!(read_layer(&path), Some(SwitchValue::Disabled));
        assert!(!dir.path().join("preferences.json.tmp").exists());
    }

    #[test]
    fn a_broken_file_is_repaired_rather_than_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        std::fs::write(&path, "not json").unwrap();
        write_layer(&path, SwitchValue::Enabled).unwrap();
        assert_eq!(read_layer(&path), Some(SwitchValue::Enabled));
    }

    #[test]
    fn read_layer_reports_none_for_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_layer(&dir.path().join("nope.json")), None);
    }

    #[test]
    fn reads_an_arbitrary_boolean_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        std::fs::write(&path, r#"{"board_auto_merge":true}"#).unwrap();
        assert_eq!(read_bool(&path, "board_auto_merge"), Some(true));
        assert_eq!(read_bool(&path, "missing"), None);
    }
}
