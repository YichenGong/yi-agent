use std::path::{Path, PathBuf};

use serde::Deserialize;

/// 开关的唯一键名。
///
/// 三处必须**同名**，这是设计意图而不是巧合：
/// - 宿主 `yi-agent-flags` 的注册项（设置页那一行实验开关）；
/// - 监督器读的清单 `switch_key`（决定起不起进程）；
/// - 看板自己读 `preferences.json` / `flags.json` 时用的键（决定派不派活）。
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

/// 宿主 `flags.json` 的路径：`$YI_AGENT_HOME/.yi-agent/flags.json`，未设则
/// `$HOME/.yi-agent/flags.json`。
///
/// 与 `yi_agent_flags::store::flags_path` 保持一致的归一化：`YI_AGENT_HOME`
/// 的末级若不是 `.yi-agent` 就补一层。看板刻意不依赖那个 crate（它要保持
/// 通用、可独立测），所以这条规则在这里手写一份，由测试钉住。
pub fn host_flags_path() -> Option<PathBuf> {
    let override_value = std::env::var_os("YI_AGENT_HOME").filter(|value| !value.is_empty());
    if let Some(dir) = override_value {
        let dir = PathBuf::from(dir);
        if dir.file_name() == Some(std::ffi::OsStr::new(".yi-agent")) {
            return Some(dir.join("flags.json"));
        }
        return Some(dir.join(".yi-agent").join("flags.json"));
    }
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".yi-agent").join("flags.json"))
}

/// 两层解析：项目层覆盖全局层；两层都缺失 → 默认关闭。
pub fn resolve(global: Option<SwitchValue>, project: Option<SwitchValue>) -> BoardSwitch {
    match project.or(global) {
        Some(SwitchValue::Enabled) => BoardSwitch::Enabled,
        Some(SwitchValue::Disabled) | None => BoardSwitch::Disabled,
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

/// 写一层偏好：读-改-写整个 JSON 对象（保留 `subagent_runtime` 等其他键），
/// 只设置新键 `superpowers_kanban`；temp + rename 原子替换。
///
/// 只写新键、不删旧键：迁移期旧键仍然可读，删它属于清理而非本工具的职责。
pub fn write_layer(path: &Path, value: SwitchValue) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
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
    std::fs::rename(&tmp, path)
}

/// 读任意布尔偏好键（如 `board_auto_merge`）。缺失/损坏/类型不符一律 `None`。
pub fn read_bool(path: &Path, key: &str) -> Option<bool> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get(key)?.as_bool()
}

/// 读宿主 `flags.json` 里同一开关的生效值。
///
/// **为什么看板要读它**：用户唯一的开关是宿主的「实验功能」页，它写进
/// `flags.json`。看板自己的两层偏好（项目层 + 全局层）是给"这个项目干不干活"
/// 用的**更细**的闸门，默认关闭。若两者互不相干，用户拨开宿主开关只会拉起
/// 进程，看板却因为自己的偏好为空而继续空转——「开了但不动」是最难解释的一种
/// 状态。
///
/// 所以解析顺序是：项目层 → 全局偏好层 → **宿主 flags**。前两层显式写了就以
/// 它为准（用户可以在某个项目里单独关掉），都没写才继承宿主开关。
///
/// 只认 `true`：读不到文件、键缺失、构建类型闸把开关关掉（正式版）都返回
/// `None`，于是回落到"两层偏好都没写 → 关闭"。这正是「正式版恒关」的落点，
/// 看板自己不需要再判一次构建类型。
pub fn read_host_flag(path: &Path, key: &str) -> Option<SwitchValue> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let flags = value.get("flags")?.as_object()?;
    match flags.get(key)?.as_bool()? {
        true => Some(SwitchValue::Enabled),
        false => Some(SwitchValue::Disabled),
    }
}

/// 写任意布尔偏好键（读-改-写，保留其他键；temp + rename 原子替换）。
pub fn write_bool(path: &Path, key: &str, value: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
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
    std::fs::rename(&tmp, path)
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
    fn both_layers_missing_defaults_to_disabled() {
        assert_eq!(resolve(None, None), BoardSwitch::Disabled);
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
    fn the_host_flag_is_read_from_its_flags_envelope() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flags.json");
        std::fs::write(
            &path,
            r#"{"version":1,"flags":{"superpowers_kanban":true,"other":false}}"#,
        )
        .unwrap();
        assert_eq!(
            read_host_flag(&path, "superpowers_kanban"),
            Some(SwitchValue::Enabled)
        );
        assert_eq!(read_host_flag(&path, "other"), Some(SwitchValue::Disabled));
        assert_eq!(read_host_flag(&path, "missing"), None);
    }

    #[test]
    fn a_missing_or_malformed_host_flags_file_reads_as_unset() {
        // 正式版里宿主闸门会让开关恒为关；文件缺失/损坏同样必须"未设置"，
        // 绝不能把读不到当成"开着"。
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_host_flag(&dir.path().join("absent.json"), "superpowers_kanban"),
            None
        );
        let broken = dir.path().join("flags.json");
        std::fs::write(&broken, "{ not json").unwrap();
        assert_eq!(read_host_flag(&broken, "superpowers_kanban"), None);
        let no_flags = dir.path().join("flat.json");
        std::fs::write(&no_flags, r#"{"superpowers_kanban":true}"#).unwrap();
        assert_eq!(
            read_host_flag(&no_flags, "superpowers_kanban"),
            None,
            "must look under the `flags` envelope, not the top level"
        );
    }

    #[test]
    fn the_host_flag_enters_the_chain_below_the_preference_layers() {
        // 这是「拨开宿主开关就可用」的核心断言：偏好两层都没写时继承宿主开关；
        // 项目层显式写 false 时仍能单独关掉本项目。
        let host = Some(SwitchValue::Enabled);
        assert_eq!(resolve(host, None), BoardSwitch::Enabled);
        assert_eq!(
            resolve(host, Some(SwitchValue::Disabled)),
            BoardSwitch::Disabled
        );
        assert_eq!(
            resolve(host, Some(SwitchValue::Enabled)),
            BoardSwitch::Enabled
        );
        assert_eq!(resolve(None, None), BoardSwitch::Disabled);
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
