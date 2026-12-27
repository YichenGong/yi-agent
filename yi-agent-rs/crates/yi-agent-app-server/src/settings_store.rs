//! 主题偏好：读写 `<workdir>/.yi-agent/preferences.json` 的 `theme` 键。
//!
//! 该文件是共享的（kanban 插件开关、历史遗留键等也可能在其中），因此
//! 写必须是读-改-写并保留无关键；落盘用「临时文件 + rename」保证原子性。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 桌面端主题。默认跟随系统（`auto`）。
///
/// 三态**偏好**与二态**渲染**是两件事：这里存的是偏好（`auto` 是合法值），
/// 最终落到 DOM 的 `data-theme` 只有 `dark` / `light`，解析在前端
/// （`desktop/src/lib/theme.ts` 的 `resolveTheme`）。后端不认识系统外观，
/// 也不该假装认识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Auto,
    Dark,
    Light,
}

impl Theme {
    pub fn as_str(self) -> &'static str {
        match self {
            Theme::Auto => "auto",
            Theme::Dark => "dark",
            Theme::Light => "light",
        }
    }

    /// 大小写与空白不敏感；未知值一律回退 `Auto`。
    ///
    /// 折成 `auto` 而不是 `dark`：坏值最安全的归宿是「跟随用户的系统」，
    /// 那既不会把浅色系统留在深色界面上，也符合新用户的默认体验。
    pub fn parse(s: &str) -> Theme {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Theme::Dark,
            "light" => Theme::Light,
            _ => Theme::Auto,
        }
    }
}

/// `<workdir>/.yi-agent/preferences.json`。
pub fn preferences_path(workdir: &Path) -> PathBuf {
    workdir.join(".yi-agent").join("preferences.json")
}

/// 读主题。缺文件 / 不可读 / 损坏 / 缺 `theme` 键一律回退 `Auto`——坏偏好绝不阻断启动。
///
/// 缺文件是正常情形,不打日志;
/// 文件存在却读不出来或解析不了则 `tracing::warn!`(两类措辞不同),否则
/// 「我的主题总是复位」在日志里无从诊断。
pub fn load(workdir: &Path) -> Theme {
    let path = preferences_path(workdir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        // 缺文件是首次运行的正常情形,不是故障,不打日志。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Theme::Auto,
        Err(error) => {
            tracing::warn!(
                error = %error,
                path = %path.display(),
                "could not read the theme preference; using the default"
            );
            return Theme::Auto;
        }
    };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value) => value
            .get("theme")
            .and_then(|v| v.as_str())
            .map(Theme::parse)
            .unwrap_or(Theme::Auto),
        Err(error) => {
            tracing::warn!(
                error = %error,
                path = %path.display(),
                "invalid theme preference; using the default"
            );
            Theme::Auto
        }
    }
}

/// 写主题：读-改-写，保留无关的顶层键，最后原子替换。
pub fn save(workdir: &Path, theme: Theme) -> std::io::Result<()> {
    set_object_value(
        workdir,
        "theme",
        serde_json::Value::String(theme.as_str().to_string()),
    )
}

/// `preferences.json` 里侧车中继地址的键名。
///
/// 桌面壳（`desktop/src-tauri/src/bridge.rs`）直接读写同一个文件，故这里把键名
/// 公开出去，避免两边各写一串字面量。
pub const RELAY_URL_KEY: &str = "relay_url";

/// 读侧车要连的中继地址（桌面设置页写入）。
///
/// 缺文件 / 坏文件 / 缺键 / 非字符串 / 纯空白一律回退 `None`——坏偏好绝不阻断
/// 侧车启动，`None` 即今日的纯 stdio 行为。
pub fn load_relay_url(workdir: &Path) -> Option<String> {
    let path = preferences_path(workdir);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| {
            value
                .get(RELAY_URL_KEY)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(str::to_string)
        })
}

/// 写侧车中继地址。`None` / 空白 → **删除**该键（回到纯 stdio），而不是留一个
/// 空串——否则「未配置」与「配置成空」在文件里长得一样。
///
/// 与 [`save`] 同一约定：读-改-写、保留无关键、原子替换。
pub fn save_relay_url(workdir: &Path, url: Option<&str>) -> std::io::Result<()> {
    let value = url
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(|url| serde_json::Value::String(url.to_string()));
    read_write_key(workdir, RELAY_URL_KEY, value)
}

/// `preferences.json` 里界面语言的键名。
pub const LANGUAGE_KEY: &str = "language";

/// 界面语言。默认跟随系统（`auto`）。
///
/// 与 [`Theme`] 完全同构：三态**偏好**（`auto` 是合法值）落盘，二态**显示语言**
/// （`zh-CN` / `en`）由前端 [`resolveLanguage`] 解析后写到 `<html lang>`。后端
/// 不认识系统语言，也不该假装认识——`auto` 的解析属于展示层。
///
/// 线上与磁盘上的取值是 `"auto"` / `"zh-CN"` / `"en"`（注意 `zh-CN` 是大小写敏感的
/// 规范写法）。这是给前端 `Language` 类型直接消费的字符串。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Language::Auto => "auto",
            Language::ZhCn => "zh-CN",
            Language::En => "en",
        }
    }

    /// 严格解析：大小写与空白不敏感，**未知值返回 `None`**。
    ///
    /// 与 [`FontScale::parse`] 同一口径：`ui/settings/write` 用它拒绝非法值，
    /// 不把写错的取值静默折成 `auto`——折错会让「我的设置没生效」无从诊断。
    pub fn parse_strict(s: &str) -> Option<Language> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Language::Auto),
            "zh-cn" => Some(Language::ZhCn),
            "en" => Some(Language::En),
            _ => None,
        }
    }

    /// 宽松解析：未知值回退 [`Language::Auto`]，用于磁盘读取容错。
    pub fn parse_lenient(s: &str) -> Language {
        Self::parse_strict(s).unwrap_or(Language::Auto)
    }
}

/// 读界面语言。缺文件 / 不可读 / 损坏 / 缺键 / 未知取值一律回退 `Auto`——
/// 坏偏好绝不阻断启动（与 [`load`] 同一策略）。
pub fn load_language(workdir: &Path) -> Language {
    let path = preferences_path(workdir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Language::Auto,
        Err(error) => {
            tracing::warn!(
                error = %error,
                path = %path.display(),
                "could not read the language preference; using the default"
            );
            return Language::Auto;
        }
    };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value) => value
            .get(LANGUAGE_KEY)
            .and_then(|v| v.as_str())
            .map(Language::parse_lenient)
            .unwrap_or(Language::Auto),
        Err(error) => {
            tracing::warn!(
                error = %error,
                path = %path.display(),
                "invalid language preference; using the default"
            );
            Language::Auto
        }
    }
}

/// 写界面语言：读-改-写，保留无关的顶层键，最后原子替换（与 [`save`] 同一约定）。
pub fn save_language(workdir: &Path, language: Language) -> std::io::Result<()> {
    set_object_value(
        workdir,
        LANGUAGE_KEY,
        serde_json::Value::String(language.as_str().to_string()),
    )
}

/// 灵动岛开关的偏好键。写入 `<workdir>/.yi-agent/preferences.json`，
/// 桌面壳（`desktop/src-tauri/src/bridge.rs`）启动时也直接读这个键。
pub const DYNAMIC_ISLAND_KEY: &str = "dynamic_island_enabled";

/// 灵动岛开关。缺省 `false`——它是「特色功能」，用户没表态时不开浮窗。
///
/// 坏文件 / 缺键 / 非布尔一律回退 `false`，与 [`load_relay_url`] 的容错策略
/// 一致：坏偏好绝不把浮窗打开。
pub fn load_dynamic_island_enabled(workdir: &Path) -> bool {
    let path = preferences_path(workdir);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.get(DYNAMIC_ISLAND_KEY).and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// 写灵动岛开关：与 [`save`] 同一约定——读-改-写、保留无关键、原子替换。
pub fn save_dynamic_island_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()> {
    set_object_value(
        workdir,
        DYNAMIC_ISLAND_KEY,
        serde_json::Value::Bool(enabled),
    )
}

/// `preferences.json` 里推理速度可视化开关的键名（「特色功能」页）。
pub const INFERENCE_TELEMETRY_KEY: &str = "inference_telemetry_enabled";

/// 读推理速度可视化开关。缺文件 / 损坏 / 缺键 / 非布尔值一律回退 `false`（fail-closed）。
pub fn load_inference_telemetry_enabled(workdir: &Path) -> bool {
    let path = preferences_path(workdir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value.get(INFERENCE_TELEMETRY_KEY).and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// 写推理速度可视化开关：读-改-写，保留其它顶层键，原子替换。
pub fn save_inference_telemetry_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()> {
    set_object_value(
        workdir,
        INFERENCE_TELEMETRY_KEY,
        serde_json::Value::Bool(enabled),
    )
}

/// `preferences.json` 里实时演播台开关的键名（「特色功能」页）。
pub const LIVE_STAGE_KEY: &str = "live_stage_enabled";

/// 读实时演播台开关。缺文件 / 损坏 / 缺键 / 非布尔值一律回退 `false`（fail-closed）。
pub fn load_live_stage_enabled(workdir: &Path) -> bool {
    let path = preferences_path(workdir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value.get(LIVE_STAGE_KEY).and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// 写实时演播台开关：读-改-写，保留其它顶层键，原子替换。
pub fn save_live_stage_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()> {
    set_object_value(workdir, LIVE_STAGE_KEY, serde_json::Value::Bool(enabled))
}

/// `preferences.json` 里 CES Demo 模式开关的键名（「特色功能」页）。
pub const CES_DEMO_KEY: &str = "ces_demo_enabled";

/// 读 CES Demo 模式开关。缺文件 / 损坏 / 缺键 / 非布尔值一律回退 `false`（fail-closed）。
pub fn load_ces_demo_enabled(workdir: &Path) -> bool {
    let path = preferences_path(workdir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value.get(CES_DEMO_KEY).and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// 写 CES Demo 模式开关：读-改-写，保留其它顶层键，原子替换。
pub fn save_ces_demo_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()> {
    set_object_value(workdir, CES_DEMO_KEY, serde_json::Value::Bool(enabled))
}

/// 颜色标签显示名覆盖（`preferences.json` 的 `tag_names` 键）。
pub const TAG_NAMES_KEY: &str = "tag_names";

/// 字号档位。只影响显示，不参与任何执行行为。
///
/// 与 [`Theme`] 一样在磁盘上是小写字符串；与它不同的是**必须能区分「未设置」**：
/// 两个平台的默认值不一样（桌面 `Standard`、配对手机 `Small`），所以读路径返回
/// `Option`，由客户端回落到自己平台的默认，而不是在这里猜一个。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FontScale {
    Small,
    Standard,
    Large,
}

impl FontScale {
    pub fn as_str(self) -> &'static str {
        match self {
            FontScale::Small => "small",
            FontScale::Standard => "standard",
            FontScale::Large => "large",
        }
    }

    /// 严格解析：大小写与空白不敏感，**未知值返回 `None`**。
    ///
    /// 刻意不像 [`Theme::parse`] 那样把坏值折成一个默认档：主题折成深色是安全的
    /// （两种主题都在预期范围内），而字号折错会让「我的设置没生效」无从诊断——
    /// `ui/settings/write` 用同一个解析器拒绝非法值，读写两侧口径因此一致。
    pub fn parse(s: &str) -> Option<FontScale> {
        match s.trim().to_ascii_lowercase().as_str() {
            "small" => Some(FontScale::Small),
            "standard" => Some(FontScale::Standard),
            "large" => Some(FontScale::Large),
            _ => None,
        }
    }
}

/// 字号偏好的平台归属。
///
/// 两个平台**各占一个键**：配对手机经 ws 写的是桌面主机上的同一个
/// `preferences.json`，共用一个键就意味着一端改字号会顺手改掉另一端的观感。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontScalePlatform {
    Desktop,
    Ios,
}

impl FontScalePlatform {
    pub fn key(self) -> &'static str {
        match self {
            FontScalePlatform::Desktop => FONT_SCALE_DESKTOP_KEY,
            FontScalePlatform::Ios => FONT_SCALE_IOS_KEY,
        }
    }
}

/// 组长与普通会话连续自动双向交互上限的 preferences 键。
pub const LEAD_MAX_AUTO_EXCHANGES_KEY: &str = "lead_max_auto_exchanges";
/// 连续自动交互上限的默认值。
pub const DEFAULT_LEAD_MAX_AUTO_EXCHANGES: u32 = 6;
/// 连续自动交互上限的下界。
pub const MIN_LEAD_MAX_AUTO_EXCHANGES: u32 = 1;
/// 连续自动交互上限的上界。
pub const MAX_LEAD_MAX_AUTO_EXCHANGES: u32 = 50;

/// 校验并解析 JSON 中的 `lead_max_auto_exchanges`：仅接受 `1..=50` 的整数。
pub fn parse_lead_max_auto_exchanges(value: &serde_json::Value) -> Option<u32> {
    let raw = value.as_u64()?;
    let n = u32::try_from(raw).ok()?;
    (MIN_LEAD_MAX_AUTO_EXCHANGES..=MAX_LEAD_MAX_AUTO_EXCHANGES)
        .contains(&n)
        .then_some(n)
}

/// 读取连续自动交互上限；缺文件、坏文件或越界一律回落默认值 6。
pub fn load_lead_max_auto_exchanges(workdir: &Path) -> u32 {
    let path = preferences_path(workdir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return DEFAULT_LEAD_MAX_AUTO_EXCHANGES;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return DEFAULT_LEAD_MAX_AUTO_EXCHANGES;
    };
    value
        .get(LEAD_MAX_AUTO_EXCHANGES_KEY)
        .and_then(parse_lead_max_auto_exchanges)
        .unwrap_or(DEFAULT_LEAD_MAX_AUTO_EXCHANGES)
}

/// 写入连续自动交互上限（调用方须先经 `parse_lead_max_auto_exchanges` 校验）。
pub fn save_lead_max_auto_exchanges(workdir: &Path, limit: u32) -> std::io::Result<()> {
    read_write_key(
        workdir,
        LEAD_MAX_AUTO_EXCHANGES_KEY,
        Some(serde_json::Value::Number(serde_json::Number::from(limit))),
    )
}

/// 桌面客户端的字号键。
pub const FONT_SCALE_DESKTOP_KEY: &str = "font_scale_desktop";

/// 配对手机端的字号键。
pub const FONT_SCALE_IOS_KEY: &str = "font_scale_ios";

/// 读某个平台的字号档位。
///
/// 缺文件 / 坏文件 / 缺键 / 值非法一律 `None`——坏偏好绝不阻断启动，也不在磁盘
/// 层替客户端挑一个档位（见 [`FontScale::parse`]）。
pub fn load_font_scale(workdir: &Path, platform: FontScalePlatform) -> Option<FontScale> {
    let path = preferences_path(workdir);
    let text = std::fs::read_to_string(&path).ok()?;
    let value = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    value
        .get(platform.key())
        .and_then(|v| v.as_str())
        .and_then(FontScale::parse)
}

/// 写某个平台的字号档位。`None` → **删除**该键（回到「未设置」，由客户端回落
/// 平台默认），与 [`save_relay_url`] 对空值的处理同一口径。
///
/// 与 [`save`] 同一约定：读-改-写、保留无关键、原子替换。只碰本平台的键。
pub fn save_font_scale(
    workdir: &Path,
    platform: FontScalePlatform,
    scale: Option<FontScale>,
) -> std::io::Result<()> {
    read_write_key(
        workdir,
        platform.key(),
        scale.map(|scale| serde_json::Value::String(scale.as_str().to_string())),
    )
}

/// 读用户自定义的颜色标签显示名（颜色 id → 名称）。
///
/// 返回磁盘上**实际存在的覆盖项**（可能只有 1 个键，也可能是空映射）。**刻意不**
/// 在此补齐 6 个默认名：默认名由前端 `threadTags.ts` 唯一持有，后端再定义一套就会
/// 变成两份必须手工保持一致的默认名。
///
/// 与 [`load`] 同一日志约定：缺文件是正常情形，不打日志；文件存在却读不出来或解析
/// 不了则 `tracing::warn!`（两类措辞不同），否则「我改的标签名总是复位」在日志里
/// 无从诊断。值的形状不是对象（`{"tag_names": "..."}`）静默当空映射——坏偏好绝不
/// 阻断 UI。
pub fn load_tag_names(workdir: &Path) -> std::collections::BTreeMap<String, String> {
    let path = preferences_path(workdir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        // 缺文件是首次运行的正常情形,不是故障,不打日志。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return std::collections::BTreeMap::new();
        }
        Err(error) => {
            tracing::warn!(
                error = %error,
                path = %path.display(),
                "could not read the tag names preference; using the defaults"
            );
            return std::collections::BTreeMap::new();
        }
    };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value) => value
            .get(TAG_NAMES_KEY)
            .and_then(|v| v.as_object())
            .map(|object| {
                object
                    .iter()
                    .filter_map(|(key, value)| value.as_str().map(|s| (key.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default(),
        Err(error) => {
            tracing::warn!(
                error = %error,
                path = %path.display(),
                "invalid tag names preference; using the defaults"
            );
            std::collections::BTreeMap::new()
        }
    }
}

/// 合并写入颜色标签显示名：只覆盖 `updates` 提到的键，保留既有的其它标签键与
/// 同文件的无关顶层键（theme / relay_url / …）。
///
/// [`read_write_key`] 只写单个顶层键，故「按键合并」在它之上实现：先读出既有覆盖
/// 项、并入 `updates`，再把整个对象作为 `tag_names` 的值原子落盘。
pub fn save_tag_names(
    workdir: &Path,
    updates: &std::collections::BTreeMap<String, String>,
) -> std::io::Result<()> {
    let mut merged = load_tag_names(workdir);
    for (key, value) in updates {
        merged.insert(key.clone(), value.clone());
    }
    let object: serde_json::Map<String, serde_json::Value> = merged
        .into_iter()
        .map(|(key, value)| (key, serde_json::Value::String(value)))
        .collect();
    set_object_value(workdir, TAG_NAMES_KEY, serde_json::Value::Object(object))
}

/// 读 `<workdir>/.yi-agent/preferences.json` 的顶层对象、设置（或删除）一个键、
/// 原子替换。
///
/// [`save`]、[`save_relay_url`] 与 [`save_tag_names`]
/// 的唯一实现：它们共处同一文件，若各写各的读-改-写，后写的会把先写的键整个抹掉。
/// `value` 为 `None` 表示删除该键（清理偏好用）。
fn read_write_key(
    workdir: &Path,
    key: &str,
    value: Option<serde_json::Value>,
) -> std::io::Result<()> {
    let dir = workdir.join(".yi-agent");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("preferences.json");
    // 跨进程排他锁覆盖整个读-改-写：`preferences.json` 同时被桌面侧车、
    // kanban 插件与其它实例读写，只靠进程内串行化会互相覆盖掉顶层键。
    let _lock = acquire_cross_process_lock(&path)?;
    let mut object = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default(),
        Err(_) => serde_json::Map::new(),
    };
    match value {
        Some(value) => {
            object.insert(key.to_string(), value);
        }
        None => {
            object.remove(key);
        }
    }
    let text = serde_json::to_string_pretty(&serde_json::Value::Object(object))
        .map_err(std::io::Error::other)?;
    // 临时名逐次唯一:同一目录可能有并发写者(kanban 的 scaffold 等
    // 写的是同一个 `preferences.json`),固定名会互相截断。
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = temp_path_for(&dir, seq);
    std::fs::write(&tmp_path, &text)?;
    yi_agent_paths::fs_atomic::replace_file_atomic(&tmp_path, &path)
}

/// 跨进程排他锁：打开 sibling `.<filename>.lock` 并阻塞取 `flock`。
///
/// `preferences.json` 同时被桌面侧车、kanban 插件与其它实例读写，只靠进程内
/// 串行化会互相覆盖掉顶层键；`pairing.json` / `local-device.json` 同理。
/// 锁文件永不 unlink（删文件会让旧 inode 与新 inode 同时被两个进程持有）。
/// 返回的 `File` 只用于保活，drop 关闭描述符即释放锁。
pub(crate) fn acquire_cross_process_lock(path: &Path) -> std::io::Result<std::fs::File> {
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

/// 写入一个顶层键（保留其余键），[`read_write_key`] 的薄封装。
fn set_object_value(workdir: &Path, key: &str, value: serde_json::Value) -> std::io::Result<()> {
    read_write_key(workdir, key, Some(value))
}

/// 进程内递增序号,给每次写入的临时文件一个不同的后缀。
static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 一次写入所用的临时文件名:`preferences.json.<pid>.<seq>.tmp`。
///
/// 与 `thread_store::write_atomic` 同一约定。`preferences.json` 是共享文件
/// (kanban 的 `scaffold` 等也写它):固定的
/// `preferences.json.tmp` 会让并发写者互相截断、或把对方刚写的内容 rename
/// 成自己的结果。最终的 `preferences.json` 与「读-改-写 + rename」不变。
fn temp_path_for(dir: &Path, seq: u64) -> PathBuf {
    dir.join(format!(
        "preferences.json.{}.{}.tmp",
        std::process::id(),
        seq
    ))
}

/// 中继地址偏好（`relay_url`）的读写测试。
///
/// 该键是桌面设置页与侧车之间的唯一落点：侧车启动时经 `load_relay_url` 读它。
/// 与 `theme` 同处一个文件，故同样断言写不覆盖无关键。
#[cfg(test)]
mod relay_tests {
    use super::*;

    #[test]
    fn a_missing_file_has_no_relay_url() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(load_relay_url(dir.path()), None);
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::TempDir::new().unwrap();
        save_relay_url(
            dir.path(),
            Some("wss://relay.example.com/connect?session=x"),
        )
        .unwrap();
        assert_eq!(
            load_relay_url(dir.path()).as_deref(),
            Some("wss://relay.example.com/connect?session=x")
        );
    }

    /// 落盘前 trim：用户从浏览器地址栏复制过来的地址常带空白。
    #[test]
    fn a_stored_url_is_trimmed_on_save_and_load() {
        let dir = tempfile::TempDir::new().unwrap();
        save_relay_url(
            dir.path(),
            Some("  wss://relay.example.com/connect?session=x  "),
        )
        .unwrap();
        assert_eq!(
            load_relay_url(dir.path()).as_deref(),
            Some("wss://relay.example.com/connect?session=x")
        );
        // 直接写带空白的值进文件，读出来同样 trim。
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(
            preferences_path(dir.path()),
            r#"{"relay_url":"  wss://r/x  "}"#,
        )
        .unwrap();
        assert_eq!(load_relay_url(dir.path()).as_deref(), Some("wss://r/x"));
    }

    /// 空串 / 纯空白等价于未设置：清除该键，而不是留一个空值（空值仍会出现在
    /// `ui/settings/read` 里，让「未配置」长得像「配置成空」）。
    #[test]
    fn saving_an_empty_or_blank_url_clears_the_key() {
        for blank in ["", "   "] {
            let dir = tempfile::TempDir::new().unwrap();
            save_relay_url(
                dir.path(),
                Some("wss://relay.example.com/connect?session=x"),
            )
            .unwrap();
            save_relay_url(dir.path(), Some(blank)).unwrap();
            assert_eq!(load_relay_url(dir.path()), None, "blank: {blank:?}");

            let text = std::fs::read_to_string(preferences_path(dir.path())).unwrap();
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert!(
                value.get("relay_url").is_none(),
                "a cleared key must be removed, not left empty: {text}"
            );
        }
    }

    #[test]
    fn saving_none_clears_the_key() {
        let dir = tempfile::TempDir::new().unwrap();
        save_relay_url(
            dir.path(),
            Some("wss://relay.example.com/connect?session=x"),
        )
        .unwrap();
        save_relay_url(dir.path(), None).unwrap();
        assert_eq!(load_relay_url(dir.path()), None);
    }

    /// 与 `theme` 同处一个文件：写路径不得互相覆盖，也不得抹掉无关键。
    #[test]
    fn saving_the_relay_url_preserves_unrelated_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(
            preferences_path(dir.path()),
            r#"{"theme":"light","unrelated_key":false,"subagent_runtime":"never"}"#,
        )
        .unwrap();
        save_relay_url(
            dir.path(),
            Some("wss://relay.example.com/connect?session=x"),
        )
        .unwrap();

        let text = std::fs::read_to_string(preferences_path(dir.path())).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["relay_url"],
            "wss://relay.example.com/connect?session=x"
        );
        assert_eq!(value["theme"], "light");
        assert_eq!(value["unrelated_key"], false);
        assert_eq!(value["subagent_runtime"], "never");

        // 反向：theme 的写不得抹掉 relay_url。
        save(dir.path(), Theme::Dark).unwrap();
        assert_eq!(
            load_relay_url(dir.path()).as_deref(),
            Some("wss://relay.example.com/connect?session=x")
        );
    }

    /// 坏文件一律回退「未设置」——坏偏好绝不阻断侧车启动。
    #[test]
    fn a_broken_file_falls_back_to_none() {
        for body in [
            "not json",
            r#"{"relay_url":5}"#,
            r#"{"relay_url":""}"#,
            r#"{"relay_url":"   "}"#,
            "[]",
            "{}",
        ] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
            std::fs::write(preferences_path(dir.path()), body).unwrap();
            assert_eq!(load_relay_url(dir.path()), None, "body: {body}");
        }
    }

    /// 保存同样不留临时文件（走的是同一个原子落盘辅助）。
    #[test]
    fn saving_the_relay_url_leaves_no_temp_file_behind() {
        let dir = tempfile::TempDir::new().unwrap();
        save_relay_url(
            dir.path(),
            Some("wss://relay.example.com/connect?session=x"),
        )
        .unwrap();
        let stray: Vec<String> = std::fs::read_dir(dir.path().join(".yi-agent"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "preferences.json" && name != ".preferences.json.lock")
            .collect();
        assert!(
            stray.is_empty(),
            "no temp file may survive a save: {stray:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_defaults_to_auto() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(load(dir.path()), Theme::Auto);
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::TempDir::new().unwrap();
        for theme in [Theme::Light, Theme::Dark, Theme::Auto] {
            save(dir.path(), theme).unwrap();
            assert_eq!(load(dir.path()), theme);
        }
    }

    #[test]
    fn malformed_and_unknown_values_fall_back_to_auto() {
        for body in ["not json", "{\"theme\":\"bogus\"}", "[]", "{\"theme\":5}"] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
            std::fs::write(preferences_path(dir.path()), body).unwrap();
            assert_eq!(load(dir.path()), Theme::Auto, "body: {body}");
        }
    }

    #[test]
    fn saving_theme_preserves_unrelated_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(
            preferences_path(dir.path()),
            r#"{"subagent_runtime":"never","example_plugin_switch":true}"#,
        )
        .unwrap();
        save(dir.path(), Theme::Light).unwrap();
        let text = std::fs::read_to_string(preferences_path(dir.path())).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["theme"], "light");
        assert_eq!(value["subagent_runtime"], "never");
        assert_eq!(value["example_plugin_switch"], true);
    }

    #[test]
    fn parsing_is_case_insensitive() {
        assert_eq!(Theme::parse("LIGHT"), Theme::Light);
        assert_eq!(Theme::parse("dark"), Theme::Dark);
        assert_eq!(Theme::parse("AUTO"), Theme::Auto);
        assert_eq!(Theme::parse("  light "), Theme::Light);
        assert_eq!(Theme::parse("  dark "), Theme::Dark);
        assert_eq!(Theme::parse(""), Theme::Auto);
        assert_eq!(Theme::parse("sepia"), Theme::Auto);
    }

    /// `save` 之后目录里只该剩最终的 `preferences.json`,不留临时文件。
    #[test]
    fn saving_leaves_no_temp_file_behind() {
        let dir = tempfile::TempDir::new().unwrap();
        save(dir.path(), Theme::Light).unwrap();
        save(dir.path(), Theme::Dark).unwrap();
        assert_eq!(load(dir.path()), Theme::Dark);
        let stray: Vec<String> = std::fs::read_dir(dir.path().join(".yi-agent"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "preferences.json" && name != ".preferences.json.lock")
            .collect();
        assert!(
            stray.is_empty(),
            "no temp file may survive a save: {stray:?}"
        );
    }

    /// 每次写入用的临时名必须唯一:固定名会让同一目录的并发写者互相截断。
    ///
    /// 断言的是 `save` 真正调用的 [`temp_path_for`] 本身,不是复制一份命名规则。
    #[test]
    fn each_write_uses_a_unique_temp_name() {
        let dir = tempfile::TempDir::new().unwrap();
        let first = temp_path_for(dir.path(), 0);
        let second = temp_path_for(dir.path(), 1);
        assert_ne!(
            first, second,
            "the temp name must differ per write or concurrent writers clobber each other"
        );
        let name = first.to_string_lossy().into_owned();
        assert!(
            name.contains(&std::process::id().to_string()),
            "the temp name must carry the pid: {name}"
        );
        assert!(
            name.ends_with(".tmp"),
            "the temp name must stay *.tmp: {name}"
        );
        assert_ne!(
            first,
            preferences_path(dir.path()),
            "the temp name must not be the final file name"
        );
    }

    /// 颜色标签显示名覆盖（`tag_names`）的读写。
    ///
    /// 关键语义：`load_tag_names` 只回磁盘上**实际存过的覆盖项**，不补齐 6 个默认
    /// 名（默认名唯一持有者是前端 `threadTags.ts`）；`save_tag_names` 是**按键合并**
    /// 而非整体替换，且与 `theme`/`relay_url` 共处同一文件时互不覆盖。
    #[test]
    fn load_tag_names_returns_empty_map_when_absent() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(load_tag_names(dir.path()).is_empty());
    }

    #[test]
    fn load_tag_names_returns_only_stored_overrides() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut updates = std::collections::BTreeMap::new();
        updates.insert("red".to_string(), "紧急".to_string());
        save_tag_names(dir.path(), &updates).unwrap();
        let got = load_tag_names(dir.path());
        assert_eq!(got.len(), 1, "只存了 1 个键就只该回 1 个: {got:?}");
        assert_eq!(got.get("red").map(String::as_str), Some("紧急"));
    }

    #[test]
    fn save_tag_names_merges_and_preserves_other_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        save(dir.path(), Theme::Light).unwrap();
        save_relay_url(dir.path(), Some("wss://r/connect?session=x")).unwrap();

        let mut first = std::collections::BTreeMap::new();
        first.insert("red".to_string(), "紧急".to_string());
        save_tag_names(dir.path(), &first).unwrap();

        // 第二次只改 blue：red 必须还在（合并而非替换）。
        let mut second = std::collections::BTreeMap::new();
        second.insert("blue".to_string(), "参考".to_string());
        save_tag_names(dir.path(), &second).unwrap();

        let got = load_tag_names(dir.path());
        assert_eq!(
            got.get("red").map(String::as_str),
            Some("紧急"),
            "red 不得被抹掉"
        );
        assert_eq!(got.get("blue").map(String::as_str), Some("参考"));

        // 同文件的其它键不受影响。
        assert_eq!(load(dir.path()), Theme::Light);
        assert_eq!(
            load_relay_url(dir.path()).as_deref(),
            Some("wss://r/connect?session=x")
        );
    }

    /// 灵动岛开关（[`DYNAMIC_ISLAND_KEY`]）的读写。
    ///
    /// 关键语义：**默认关闭**（它是「特色功能」，不是默认行为），且与
    /// `theme` 同处一个 `preferences.json` 时互不覆盖。
    #[test]
    fn dynamic_island_defaults_to_off_and_round_trips() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(!load_dynamic_island_enabled(dir.path()), "default is off");
        save_dynamic_island_enabled(dir.path(), true).unwrap();
        assert!(load_dynamic_island_enabled(dir.path()));
        // 与 theme 共存，两条写路径不得互相覆盖。
        save(dir.path(), Theme::Light).unwrap();
        assert!(
            load_dynamic_island_enabled(dir.path()),
            "theme writes must not clobber the island switch"
        );
        assert_eq!(load(dir.path()), Theme::Light);
        save_dynamic_island_enabled(dir.path(), false).unwrap();
        assert!(!load_dynamic_island_enabled(dir.path()));
        // 反向：关掉灵动岛不得抹掉 theme。
        assert_eq!(load(dir.path()), Theme::Light);
    }

    /// 坏文件 / 缺键 / 非布尔一律回退「关闭」——坏偏好绝不把浮窗打开。
    #[test]
    fn dynamic_island_falls_back_to_off_on_broken_or_non_bool() {
        for body in [
            "not json",
            "{}",
            r#"{"dynamic_island_enabled":"yes"}"#,
            r#"{"dynamic_island_enabled":null}"#,
        ] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
            std::fs::write(preferences_path(dir.path()), body).unwrap();
            assert!(!load_dynamic_island_enabled(dir.path()), "body: {body}");
        }
    }

    /// 推理速度可视化开关（[`INFERENCE_TELEMETRY_KEY`]）的读写。
    ///
    /// 关键语义：**默认关闭**（它是「特色功能」，不是默认行为），且与
    /// `theme` 同处一个 `preferences.json` 时互不覆盖。
    #[test]
    fn inference_telemetry_defaults_to_off_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            !load_inference_telemetry_enabled(dir.path()),
            "default is off"
        );
        save_inference_telemetry_enabled(dir.path(), true).unwrap();
        assert!(load_inference_telemetry_enabled(dir.path()));
        // Saving another key preserves inference_telemetry_enabled.
        save(dir.path(), Theme::Dark).unwrap();
        assert!(load_inference_telemetry_enabled(dir.path()));
        assert_eq!(load(dir.path()), Theme::Dark);
        save_inference_telemetry_enabled(dir.path(), false).unwrap();
        assert!(!load_inference_telemetry_enabled(dir.path()));
    }

    /// 坏文件 / 缺键 / 非布尔一律回退「关闭」——坏偏好绝不把遥测打开。
    #[test]
    fn inference_telemetry_falls_back_to_off_on_broken_or_non_bool() {
        for body in [
            "{ not json",
            r#"{"inference_telemetry_enabled":"true"}"#,
            r#"{"inference_telemetry_enabled":1}"#,
            r#"{"inference_telemetry_enabled":null}"#,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = preferences_path(dir.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            assert!(
                !load_inference_telemetry_enabled(dir.path()),
                "body: {body}"
            );
        }
    }

    #[test]
    fn live_stage_defaults_to_off_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!load_live_stage_enabled(dir.path()), "default is off");
        save_live_stage_enabled(dir.path(), true).unwrap();
        assert!(load_live_stage_enabled(dir.path()));
        // Saving another key preserves live_stage_enabled.
        save(dir.path(), Theme::Dark).unwrap();
        assert!(load_live_stage_enabled(dir.path()));
        assert_eq!(load(dir.path()), Theme::Dark);
        save_live_stage_enabled(dir.path(), false).unwrap();
        assert!(!load_live_stage_enabled(dir.path()));
    }

    #[test]
    fn live_stage_falls_back_to_off_on_broken_or_non_bool() {
        for body in [
            "{ not json",
            r#"{"live_stage_enabled":"true"}"#,
            r#"{"live_stage_enabled":1}"#,
            r#"{"live_stage_enabled":null}"#,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = preferences_path(dir.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            assert!(!load_live_stage_enabled(dir.path()), "body: {body}");
        }
    }

    #[test]
    fn ces_demo_defaults_to_false_and_round_trips() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(!load_ces_demo_enabled(dir.path()));

        save_ces_demo_enabled(dir.path(), true).unwrap();
        assert!(load_ces_demo_enabled(dir.path()));

        save_ces_demo_enabled(dir.path(), false).unwrap();
        assert!(!load_ces_demo_enabled(dir.path()));
    }

    #[test]
    fn ces_demo_fails_closed_on_invalid_json_or_type_and_preserves_other_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = preferences_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        std::fs::write(
            &path,
            r#"{"ces_demo_enabled":"yes","live_stage_enabled":true}"#,
        )
        .unwrap();
        assert!(!load_ces_demo_enabled(dir.path()));

        save_ces_demo_enabled(dir.path(), true).unwrap();
        assert!(load_ces_demo_enabled(dir.path()));
        assert!(load_live_stage_enabled(dir.path()));

        std::fs::write(&path, "not json").unwrap();
        assert!(!load_ces_demo_enabled(dir.path()));
    }

    #[test]
    fn load_tag_names_is_empty_on_corrupt_value_shape() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(
            preferences_path(dir.path()),
            r#"{"tag_names": "not-an-object"}"#,
        )
        .unwrap();
        assert!(load_tag_names(dir.path()).is_empty(), "坏形状当空映射");
    }
}

/// `load` 的日志回归测试。
///
/// 缺文件是正常情形,不该有告警;存在却读不出来(权限/是目录)或损坏(非法 JSON)
/// 才必须留下 warning——否则「我的主题总是复位」在日志里毫无线索。捕获手法与
/// `yi-agent-store` 的 `error_logging_tests` 一致(`tracing_subscriber::fmt` +
/// 自定义 writer,`set_default` 只在当前线程生效),不引入全局 subscriber。
#[cfg(test)]
mod warning_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct CapturedWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedWriter {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// 在捕获 subscriber 下跑 `f`,返回结果与格式化后的日志文本。
    fn capture_logs<T>(f: impl FnOnce() -> T) -> (T, String) {
        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let writer = CapturedWriter(Arc::clone(&captured));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let out = f();
        let logged = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
        (out, logged)
    }

    /// 缺文件是正常的首次运行,不能告警(否则日志被噪声淹没)。
    #[test]
    fn a_missing_file_is_not_logged() {
        let dir = tempfile::TempDir::new().unwrap();
        let (theme, logged) = capture_logs(|| load(dir.path()));
        assert_eq!(theme, Theme::Auto);
        assert!(
            logged.is_empty(),
            "a genuinely missing file must not warn: {logged}"
        );
    }

    /// 存在却读不出来(这里把 `preferences.json` 造成目录):必须 warn 且指明路径。
    #[test]
    fn an_unreadable_file_is_logged_and_falls_back_to_auto() {
        let dir = tempfile::TempDir::new().unwrap();
        let prefs = dir.path().join(".yi-agent").join("preferences.json");
        std::fs::create_dir_all(&prefs).unwrap(); // 目录 → read_to_string 失败且非 NotFound
        let (theme, logged) = capture_logs(|| load(dir.path()));
        assert_eq!(theme, Theme::Auto);
        assert!(logged.contains("WARN"), "must be a warning: {logged}");
        assert!(
            logged.contains("preferences.json"),
            "must name the file: {logged}"
        );
        assert!(
            logged.contains("could not read"),
            "must distinguish the read failure: {logged}"
        );
        assert!(
            !logged.contains("invalid"),
            "a read failure is not a parse failure: {logged}"
        );
    }

    /// 存在但损坏(非法 JSON):必须 warn 且与「读失败」措辞可区分。
    #[test]
    fn a_corrupt_file_is_logged_and_falls_back_to_auto() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(preferences_path(dir.path()), "not json at all").unwrap();
        let (theme, logged) = capture_logs(|| load(dir.path()));
        assert_eq!(theme, Theme::Auto);
        assert!(logged.contains("WARN"), "must be a warning: {logged}");
        assert!(
            logged.contains("preferences.json"),
            "must name the file: {logged}"
        );
        assert!(
            logged.contains("invalid"),
            "must distinguish the parse failure: {logged}"
        );
        assert!(
            !logged.contains("could not read"),
            "a parse failure is not a read failure: {logged}"
        );
    }

    /// 缺文件是正常的首次运行,不能告警。
    #[test]
    fn a_missing_tag_names_file_is_not_logged() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_names, logged) = capture_logs(|| load_tag_names(dir.path()));
        assert!(
            logged.is_empty(),
            "a genuinely missing file must not warn: {logged}"
        );
    }

    /// 存在却读不出来:必须 warn 且指明路径,与「解析失败」措辞可区分。
    #[test]
    fn an_unreadable_tag_names_file_is_logged_and_falls_back_to_empty() {
        let dir = tempfile::TempDir::new().unwrap();
        let prefs = dir.path().join(".yi-agent").join("preferences.json");
        std::fs::create_dir_all(&prefs).unwrap(); // 目录 → read_to_string 失败且非 NotFound
        let (names, logged) = capture_logs(|| load_tag_names(dir.path()));
        assert!(names.is_empty());
        assert!(logged.contains("WARN"), "must be a warning: {logged}");
        assert!(
            logged.contains("preferences.json"),
            "must name the file: {logged}"
        );
        assert!(
            logged.contains("could not read"),
            "must distinguish the read failure: {logged}"
        );
        assert!(
            !logged.contains("invalid"),
            "a read failure is not a parse failure: {logged}"
        );
    }

    /// 存在但损坏(非法 JSON):必须 warn 且与「读失败」措辞可区分。
    #[test]
    fn a_corrupt_tag_names_file_is_logged_and_falls_back_to_empty() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(preferences_path(dir.path()), "not json at all").unwrap();
        let (names, logged) = capture_logs(|| load_tag_names(dir.path()));
        assert!(names.is_empty());
        assert!(logged.contains("WARN"), "must be a warning: {logged}");
        assert!(
            logged.contains("preferences.json"),
            "must name the file: {logged}"
        );
        assert!(
            logged.contains("invalid"),
            "must distinguish the parse failure: {logged}"
        );
        assert!(
            !logged.contains("could not read"),
            "a parse failure is not a read failure: {logged}"
        );
    }
}

/// 字号偏好的读写测试。
///
/// 它与 theme/中继同处一个 `preferences.json`，因此除了往返之外还要断言
/// 三个键互不覆盖——这正是本次「参数按平台隔离」的磁盘契约。
#[cfg(test)]
mod font_scale_tests {
    use super::*;

    /// 字号档位：两个平台各一个键，互不覆盖。
    ///
    /// 这是**磁盘契约**：桌面写 `font_scale_desktop`，配对手机写 `font_scale_ios`，
    /// 而两者落在同一个 `preferences.json` 上（配对手机经 ws 写的是桌面主机那份）。
    /// 一旦合并成一个键，在手机上改字号会顺手改掉桌面的观感。
    #[test]
    fn font_scale_keys_are_independent_per_platform() {
        let dir = tempfile::TempDir::new().unwrap();
        save_font_scale(
            dir.path(),
            FontScalePlatform::Desktop,
            Some(FontScale::Small),
        )
        .unwrap();
        assert_eq!(
            load_font_scale(dir.path(), FontScalePlatform::Desktop),
            Some(FontScale::Small)
        );
        assert_eq!(
            load_font_scale(dir.path(), FontScalePlatform::Ios),
            None,
            "writing one platform must not populate the other"
        );

        save_font_scale(dir.path(), FontScalePlatform::Ios, Some(FontScale::Large)).unwrap();
        assert_eq!(
            load_font_scale(dir.path(), FontScalePlatform::Desktop),
            Some(FontScale::Small)
        );
        assert_eq!(
            load_font_scale(dir.path(), FontScalePlatform::Ios),
            Some(FontScale::Large)
        );
    }

    /// 与 theme/中继同处一个文件：写路径不得互相覆盖，也不得抹掉无关键。
    #[test]
    fn saving_the_font_scale_preserves_unrelated_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
        std::fs::write(
            preferences_path(dir.path()),
            r#"{"theme":"light","unrelated_key":false,"relay_url":"wss://r/x"}"#,
        )
        .unwrap();
        save_font_scale(dir.path(), FontScalePlatform::Ios, Some(FontScale::Small)).unwrap();

        let text = std::fs::read_to_string(preferences_path(dir.path())).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["theme"], "light");
        assert_eq!(value["unrelated_key"], false);
        assert_eq!(value["relay_url"], "wss://r/x");
        assert_eq!(value[FONT_SCALE_IOS_KEY], "small");
    }

    /// `None` 删键：否则「未设置」与「设成默认」在文件里长得一样，手机端也
    /// 分不出该不该回落到自己的默认档。
    #[test]
    fn clearing_a_font_scale_removes_the_key() {
        let dir = tempfile::TempDir::new().unwrap();
        save_font_scale(dir.path(), FontScalePlatform::Ios, Some(FontScale::Large)).unwrap();
        save_font_scale(dir.path(), FontScalePlatform::Ios, None).unwrap();
        let text = std::fs::read_to_string(preferences_path(dir.path())).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(value.get(FONT_SCALE_IOS_KEY).is_none(), "{text}");
        assert_eq!(load_font_scale(dir.path(), FontScalePlatform::Ios), None);
        assert_eq!(value.get(FONT_SCALE_DESKTOP_KEY), None);
    }

    /// 坏值 / 坏文件 / 缺文件一律读作 `None`——由客户端回落到平台默认，
    /// 而不是在磁盘层猜一个档位。
    #[test]
    fn a_bad_font_scale_reads_as_unset() {
        for raw in ["\"tiny\"", "3", "null", "\"\""] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
            std::fs::write(
                preferences_path(dir.path()),
                format!(r#"{{"{FONT_SCALE_IOS_KEY}":{raw}}}"#),
            )
            .unwrap();
            assert_eq!(
                load_font_scale(dir.path(), FontScalePlatform::Ios),
                None,
                "raw: {raw}"
            );
        }

        let empty = tempfile::TempDir::new().unwrap();
        assert_eq!(load_font_scale(empty.path(), FontScalePlatform::Ios), None);
    }
    #[test]
    fn lead_max_auto_exchanges_defaults_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load_lead_max_auto_exchanges(dir.path()),
            DEFAULT_LEAD_MAX_AUTO_EXCHANGES
        );

        save_lead_max_auto_exchanges(dir.path(), 12).unwrap();
        assert_eq!(load_lead_max_auto_exchanges(dir.path()), 12);

        // 越界或非法 JSON 值回落默认值
        let pref = dir.path().join(".yi-agent").join("preferences.json");
        std::fs::write(&pref, r#"{"lead_max_auto_exchanges": 0}"#).unwrap();
        assert_eq!(
            load_lead_max_auto_exchanges(dir.path()),
            DEFAULT_LEAD_MAX_AUTO_EXCHANGES
        );
        std::fs::write(&pref, r#"{"lead_max_auto_exchanges": 51}"#).unwrap();
        assert_eq!(
            load_lead_max_auto_exchanges(dir.path()),
            DEFAULT_LEAD_MAX_AUTO_EXCHANGES
        );
        std::fs::write(&pref, r#"{"lead_max_auto_exchanges": "10"}"#).unwrap();
        assert_eq!(
            load_lead_max_auto_exchanges(dir.path()),
            DEFAULT_LEAD_MAX_AUTO_EXCHANGES
        );
    }

    #[test]
    fn parse_lead_max_auto_exchanges_validates_bounds() {
        assert_eq!(
            parse_lead_max_auto_exchanges(&serde_json::json!(1)),
            Some(1)
        );
        assert_eq!(
            parse_lead_max_auto_exchanges(&serde_json::json!(50)),
            Some(50)
        );
        assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!(0)), None);
        assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!(51)), None);
        assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!(-1)), None);
        assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!(6.5)), None);
        assert_eq!(parse_lead_max_auto_exchanges(&serde_json::json!("6")), None);
    }
}

/// 界面语言的读写测试。
///
/// `language` 与 `theme` 同处一个 `preferences.json`，故同样断言写不覆盖无关
/// 键；坏值（坏 JSON、未知取值、非字符串、顶层不是对象）一律回落 `Auto`——
/// 坏偏好绝不阻断启动，与主题同一策略。
#[cfg(test)]
mod language_tests {
    use super::*;

    #[test]
    fn missing_file_defaults_to_auto() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(load_language(dir.path()), Language::Auto);
    }

    #[test]
    fn save_then_load_round_trips_and_preserves_other_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        save(dir.path(), Theme::Light).unwrap();
        for lang in [Language::ZhCn, Language::En, Language::Auto] {
            save_language(dir.path(), lang).unwrap();
            assert_eq!(load_language(dir.path()), lang);
        }
        assert_eq!(load(dir.path()), Theme::Light);
    }

    #[test]
    fn parse_strict_accepts_canonical_values_case_insensitively_and_rejects_others() {
        assert_eq!(Language::parse_strict("auto"), Some(Language::Auto));
        assert_eq!(Language::parse_strict("  ZH-CN "), Some(Language::ZhCn));
        assert_eq!(Language::parse_strict("en"), Some(Language::En));
        assert_eq!(Language::parse_strict("EN"), Some(Language::En));
        assert_eq!(Language::parse_strict("fr"), None);
        assert_eq!(Language::parse_strict(""), None);
    }

    #[test]
    fn broken_file_falls_back_to_auto() {
        for body in [
            "not json",
            r#"{"language":"fr"}"#,
            r#"{"language":5}"#,
            "[]",
        ] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
            std::fs::write(preferences_path(dir.path()), body).unwrap();
            assert_eq!(load_language(dir.path()), Language::Auto, "body: {body}");
        }
    }

    #[test]
    fn concurrent_read_write_key_preserves_all_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for i in 0..8 {
            let root = root.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                read_write_key(&root, &format!("k{i}"), Some(serde_json::json!(i)))
                    .expect("read_write_key must succeed");
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let text = std::fs::read_to_string(preferences_path(&root)).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
        let doc = doc.as_object().expect("preferences.json must be an object");
        for i in 0..8 {
            assert_eq!(
                doc.get(&format!("k{i}")),
                Some(&serde_json::json!(i)),
                "key k{i} was lost"
            );
        }
    }
}
