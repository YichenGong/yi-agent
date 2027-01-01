//! `settings.json`：agent 可调参数的唯一持久化位置。
//!
//! 取代过去的 `~/.yi-agent/.env`。本模块同时承担三件事：类型化存储、
//! 字段元数据（供 web 与桌面端渲染表单）、以及一次性迁移所需的 `.env` 行解析。

use std::collections::BTreeMap;

pub mod document;
pub mod store;

/// 解析一行 `.env`，口径与 `dotenvy` 对齐。
///
/// 对齐的四条：
/// - 剥 `export ` 前缀（`dotenvy` 接受它，旧实现当成键名的一部分）；
/// - 未加引号的 ` #`（空格 + `#`）之后是注释（旧实现并进值）；
/// - 引号内的 `#` 是字面值；
/// - 值两端的配对引号被剥掉。
///
/// 返回 `None` 表示这一行不产生键值对（注释、空行、无 `=`、键为空）。
pub fn parse_env_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
    let eq = line.find('=')?;
    let key = line[..eq].trim();
    if key.is_empty() {
        return None;
    }
    Some((key.to_string(), parse_env_value(line[eq + 1..].trim())))
}

/// 解析 `=` 右侧。先按「是否被配对引号包裹」分流：引号内的一切都是字面值，
/// 否则在第一个前面有空格的 `#` 处截断。
///
/// **不支持转义序列。** `"a\\nb"` 会被读成字面的反斜杠加 `n`，而不是换行；
/// `"a\\"b"` 也不会被识别成转义引号。dotenvy 会展开这些。迁移场景里带转义的
/// 值几乎不存在（`.env` 里的都是数字、URL、API key），所以宁可保持实现简单，
/// 也不要手写一个半对的转义展开器。若将来真的遇到，正确做法是用 dotenvy 的
/// 解析器，而不是在这里加 `replace` 分支。
fn parse_env_value(raw: &str) -> String {
    let quoted = |s: &str, q: char| s.len() >= 2 && s.starts_with(q) && s.ends_with(q);
    if quoted(raw, '"') || quoted(raw, '\'') {
        return raw[1..raw.len() - 1].to_string();
    }
    // 找「前面是空白」的 `#`。没有则整串是值。
    let bytes = raw.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'#' || index == 0 {
            continue;
        }
        if bytes[index - 1].is_ascii_whitespace() {
            return raw[..index].trim_end().to_string();
        }
    }
    raw.trim_end().to_string()
}

/// 解析整份 `.env` 文本；同一键出现多次时后者覆盖前者（与 `dotenvy` 一致）。
///
/// **退役计划 `2027-01-01`**：本函数只服务于存量 `.env` 的一次性迁移
/// （[`crate::migrate::migrate_env_settings`] 是它唯一的生产消费者）。配置读取
/// 路径早已不碰 `.env`，故迁移层到期整体删除时，本函数与 [`parse_env_line`]
/// 一并移除。完整删除清单见 [`crate::migrate`] 的模块文档。
pub fn parse_env_text(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        if let Some((key, value)) = parse_env_line(line) {
            out.insert(key, value);
        }
    }
    out
}

use serde::{Deserialize, Serialize};

/// `settings.json` 的顶层结构。
///
/// 每个字段都是 `Option<T>`：`None` 表示「未设置，用默认值」。这让「恢复默认」
/// 等于删掉该键，而不是把当前默认值写回去——将来默认值改了，用户跟着变。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub agent: AgentSettings,
    pub compact: CompactSettings,
    pub startup: StartupSettings,
    pub tui: TuiSettings,
    pub power: PowerSettings,
    pub vision: VisionSettings,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    #[serde(default, deserialize_with = "de_optional_u32")]
    pub max_turns: Option<u32>,
    #[serde(default, deserialize_with = "de_optional_u16")]
    pub max_direct_children: Option<u16>,
    #[serde(default, deserialize_with = "de_optional_u16")]
    pub max_resident_subagents: Option<u16>,
    #[serde(default, deserialize_with = "de_optional_string")]
    pub system_prompt: Option<String>,
    #[serde(default, deserialize_with = "de_optional_usize")]
    pub skills_catalog_budget: Option<usize>,
    /// Subagent wall-clock budget in seconds; `None` = 跟随默认（2700），
    /// `Some(0)` = 不限时。只从 `settings.json` / env 读，不进 `FIELDS`
    /// （桌面端表单没有对应控件，见本卡的非目标一节）。
    #[serde(default, deserialize_with = "de_optional_u64")]
    pub subagent_max_wall_time_secs: Option<u64>,
    /// 硬超时之前的收尾窗口（秒）；`None` = 默认 300，`Some(0)` = 关闭。
    #[serde(default, deserialize_with = "de_optional_u64")]
    pub subagent_wind_down_secs: Option<u64>,
    /// 按 `ChildWriteMode`（`coding` / `read_only`）覆盖墙钟预算。
    #[serde(default, deserialize_with = "de_lenient_u64_map")]
    pub subagent_max_wall_time_by_mode: BTreeMap<yi_agent_core::ChildWriteMode, u64>,
    /// 按 `SubagentRole` 覆盖墙钟预算；比 `by_mode` 更窄。
    #[serde(default, deserialize_with = "de_lenient_u64_map")]
    pub subagent_max_wall_time_by_role: BTreeMap<yi_agent_core::SubagentRole, u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactSettings {
    #[serde(default, deserialize_with = "de_optional_u32")]
    pub ratio: Option<u32>,
    /// 用户级全局上下文长度软上限（tokens）；`None` = 未设置（跟随模型声明窗口，
    /// 默认 200_000）。范围 `CONTEXT_LENGTH_MIN..=CONTEXT_LENGTH_MAX`。
    #[serde(default, deserialize_with = "de_optional_u32")]
    pub max_context_length: Option<u32>,
    #[serde(default, deserialize_with = "de_optional_usize")]
    pub user_budget_tokens: Option<usize>,
    #[serde(default, deserialize_with = "de_optional_usize")]
    pub tool_budget_tokens: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartupSettings {
    /// `read-only` / `workspace-write` / `danger-full-access`；`None` = 未设置。
    /// 存字符串而非枚举：非法值要能被加载侧识别并 warn 回退，而不是让整份
    /// JSON 反序列化失败（那会把用户其它字段一起丢掉）。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub sandbox: Option<String>,
}

/// 终端 TUI 的行为设置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TuiSettings {
    /// `true` / `false`；`None` = 默认 `true`。
    ///
    /// **为什么是字符串而不是 `Option<bool>`**：`FIELDS` 的三种控件
    /// （`Number`/`Text`/`Select`）里，`Text` 与 `Select` 都只接受 JSON
    /// 字符串（`validate_value`）。用 `Option<bool>` 会导致设置页写进
    /// `"true"` 后反序列化读不回来。存字符串与 `startup.sandbox` 完全同构，
    /// 也让非法值能按字段 warn 回退。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub notifications: Option<String>,
    /// `auto` / `osc9` / `bel`；`None` = `auto`。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub notification_method: Option<String>,
    /// `unfocused` / `always`；`None` = `unfocused`。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub notification_condition: Option<String>,
    /// `true` / `false`；`None` = 默认 `true`。
    ///
    /// 与同组三个通知键同构：必须是字符串而不是 `Option<bool>`，因为
    /// `FIELDS` 的 `Select` / `Text` 只接受 JSON 字符串，用 `Option<bool>`
    /// 会导致设置页写进 `"true"` 后反序列化读不回来。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub terminal_title: Option<String>,
}

/// 电源与休眠设置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerSettings {
    /// `true` / `false`；`None` = 默认 `true`。
    ///
    /// 存字符串而不是 `Option<bool>`：`FIELDS` 的 `Select` 只接受 JSON
    /// 字符串（`validate_value`），用 `Option<bool>` 会让设置页写进
    /// `"true"` 后反序列化读不回来。与 `tui.notifications` 完全同构。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub prevent_idle_sleep: Option<String>,
    /// 条件消失后再保活多久（分钟）。范围 1–120。
    #[serde(default, deserialize_with = "de_optional_u64")]
    pub idle_grace_minutes: Option<u64>,
    /// 最近一次远端交互在多长时间内仍算「有活」（分钟）。范围 1–60。
    #[serde(default, deserialize_with = "de_optional_u64")]
    pub remote_touch_minutes: Option<u64>,
}

/// 视觉图片设置。
///
/// 两个字段都是 `Option<u32>`：`None` = 未设置，用默认值。「恢复默认」即删键，
/// 将来默认值改了用户跟着变。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisionSettings {
    /// 单次请求保留的最近历史图片张数（1–1000）；`None` = 不额外限制，
    /// 仍受模型探测上限约束，二者冲突时取较小值。
    #[serde(default, deserialize_with = "de_optional_u32")]
    pub max_history_images: Option<u32>,
    /// 发送图片与 `view_image`（`detail: high`）时的长边像素上限
    /// （256–6000）；`None` = 默认 `2048`。
    #[serde(default, deserialize_with = "de_optional_u32")]
    pub max_image_dimension: Option<u32>,
}

/// 表单控件类型。`Number` 与 `Text` 在 JSON 里都是标量，区别只在渲染与校验。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    Number,
    Text,
    Select,
}

/// 一个可持久化字段的元数据。web 与桌面端都渲染这张表，故描述与默认值文案
/// 只在这里写一次。
#[derive(Debug, Clone, Copy)]
pub struct FieldSpec {
    /// 点路径键，同时是 RPC 的 `key` 与写入定位。
    pub key: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub field_type: FieldType,
    /// 默认值的展示文案。必须是 `config.rs` 常量的字符串形式（Task 3 会加
    /// 常量并在测试里比对）。
    pub default_display: &'static str,
    pub description: &'static str,
    pub options: &'static [&'static str],
    pub min: Option<u64>,
    pub max: Option<u64>,
}

/// 「条件消失后再保活多久」的默认值，单位分钟。
///
/// 与字段语义同单位（分钟），秒数换算只在取用窗口时做一次。
/// 单位真实值 15 分钟 = `yi_agent_power::policy::DEFAULT_GRACE`，
/// 但本 crate 不依赖 `yi-agent-power`（二者互不依赖），故此处独立定义，
/// 由 `power_windows_minutes` 的测试与 `Policy` 的测试各自钉住。
pub const POWER_IDLE_GRACE_MINUTES_DEFAULT: u64 = 15;

/// 「远端交互有效窗口」的默认值，单位分钟。对应 300 秒。
pub const POWER_REMOTE_TOUCH_MINUTES_DEFAULT: u64 = 5;

/// 开关的点路径键。多处引用同一常量，避免字符串抄错。
///
/// **它从此只表示新键。** 迁移函数里的旧键必须写成字面量
/// `"agent.prevent_idle_sleep"`，不能引用本常量——否则将来再改常量，
/// 迁移就会跟着漂移、静默失效。
pub const PREVENT_IDLE_SLEEP_KEY: &str = "power.prevent_idle_sleep";

/// 开关是否打开。缺文件 / 空串 / 未知值一律按默认（开）处理，与
/// `tui.notifications` 的兜底一致。
pub fn prevent_idle_sleep_enabled(settings: &Settings) -> bool {
    match settings.power.prevent_idle_sleep.as_deref() {
        Some(value) => !value.eq_ignore_ascii_case("false"),
        None => true,
    }
}

/// 两个窗口的实际生效值（分钟），返回 `(grace, remote)`。
///
/// **只兜 `None`，不兜越界**——越界值由 `normalized()` 的 `clamp!` 先行清空，
/// 调用方必须先取得经过 `normalized()` 的 `Settings`。`load_from` 的返回值
/// 已经过；`write_to` 里要自己先调 `.normalized()`。
///
/// 不做 slack 推导，也不做单位换算：slack 是策略层概念，放在
/// `power_guard::slack_for`；分钟到秒的换算由调用点乘 60。
pub fn power_windows_minutes(settings: &Settings) -> (u64, u64) {
    let grace = settings
        .power
        .idle_grace_minutes
        .unwrap_or(POWER_IDLE_GRACE_MINUTES_DEFAULT);
    let remote = settings
        .power
        .remote_touch_minutes
        .unwrap_or(POWER_REMOTE_TOUCH_MINUTES_DEFAULT);
    (grace, remote)
}

/// 可持久化的全部字段。`workdir` 与 `yolo` 不在其中，见 spec「存储」一节。
pub static FIELDS: &[FieldSpec] = &[
    FieldSpec {
        key: "agent.max_turns",
        group: "agent",
        label: "最大轮次",
        field_type: FieldType::Number,
        default_display: "5000",
        description: "一次对话里 agent 最多执行的轮数",
        options: &[],
        min: Some(1),
        // 上限必须给：`Settings.agent.max_turns` 是 `Option<u32>`，写入
        // 大于 u32::MAX 的值会让下次 `load_from` 反序列化失败，整份文件
        // 静默回默认——用户看到的只是「我改的设置全没了」。
        max: Some(u32::MAX as u64),
    },
    FieldSpec {
        key: "agent.max_direct_children",
        group: "agent",
        label: "直接子 agent 上限",
        field_type: FieldType::Number,
        default_display: "8",
        description: "一个 agent 可同时拥有的未终止直接子 agent 数",
        options: &[],
        min: Some(1),
        max: Some(u16::MAX as u64),
    },
    FieldSpec {
        key: "agent.max_resident_subagents",
        group: "agent",
        label: "常驻子 agent 容量",
        field_type: FieldType::Number,
        default_display: "64",
        description: "本 daemon 可常驻的子 agent 数；根 agent 不占额度",
        options: &[],
        min: Some(1),
        max: Some(u16::MAX as u64),
    },
    FieldSpec {
        key: "agent.system_prompt",
        group: "agent",
        label: "系统提示词",
        field_type: FieldType::Text,
        default_display: "",
        description: "覆盖默认系统提示词；留空表示用默认",
        options: &[],
        min: None,
        max: None,
    },
    FieldSpec {
        key: "agent.skills_catalog_budget",
        group: "agent",
        label: "技能目录预算（字节）",
        field_type: FieldType::Number,
        default_display: "8192",
        description: "注入系统提示词的技能目录上限；超出时按策略截断或询问",
        options: &[],
        min: Some(1),
        max: Some(u32::MAX as u64),
    },
    FieldSpec {
        key: PREVENT_IDLE_SLEEP_KEY,
        group: "power",
        label: "干活期间防止休眠",
        field_type: FieldType::Select,
        default_display: "true",
        description: "有网且（插电 或 有活在跑）时阻止系统空闲休眠；条件消失后按「保活窗口」再等一段时间",
        options: &["true", "false"],
        min: None,
        max: None,
    },
    FieldSpec {
        key: "power.idle_grace_minutes",
        group: "power",
        label: "条件消失后再保活多久（分钟）",
        field_type: FieldType::Number,
        default_display: "15",
        description: "有网且（插电 或 有活在跑）的条件消失后，继续阻止休眠这么久；范围 1–120",
        options: &[],
        min: Some(1),
        max: Some(120),
    },
    FieldSpec {
        key: "power.remote_touch_minutes",
        group: "power",
        label: "远端交互有效窗口（分钟）",
        field_type: FieldType::Number,
        default_display: "5",
        description: "手机等远端客户端最近一次请求在这么久之内，仍算作有活在跑；不得大于上面的保活窗口。范围 1–60",
        options: &[],
        min: Some(1),
        max: Some(60),
    },
    FieldSpec {
        key: "compact.ratio",
        group: "compact",
        label: "压缩触发占比（%）",
        field_type: FieldType::Number,
        default_display: "80",
        description: "上下文占用达到这个百分比时触发自动压缩",
        options: &[],
        min: Some(1),
        max: Some(100),
    },
    FieldSpec {
        key: "compact.max_context_length",
        group: "compact",
        label: "最大上下文长度",
        field_type: FieldType::Number,
        default_display: "",
        description: "全局上下文长度软上限（tokens）；留空跟随模型配置，默认 200000，与模型上下文长度同时设置时取较小值。范围 1000–10000000",
        options: &[],
        min: Some(crate::config::CONTEXT_LENGTH_MIN as u64),
        max: Some(crate::config::CONTEXT_LENGTH_MAX as u64),
    },
    FieldSpec {
        key: "compact.user_budget_tokens",
        group: "compact",
        label: "压缩保留用户 token",
        field_type: FieldType::Number,
        default_display: "20000",
        description: "压缩时保留的真实用户输入 token 数",
        options: &[],
        min: Some(1),
        max: Some(u32::MAX as u64),
    },
    FieldSpec {
        key: "compact.tool_budget_tokens",
        group: "compact",
        label: "压缩保留工具 token",
        field_type: FieldType::Number,
        default_display: "12000",
        description: "压缩时保留的完整工具交互 token 数",
        options: &[],
        min: Some(1),
        max: Some(u32::MAX as u64),
    },
    FieldSpec {
        key: "startup.sandbox",
        group: "startup",
        label: "默认沙箱档位",
        field_type: FieldType::Select,
        default_display: "workspace-write",
        description: "启动时的文件写入沙箱；空表示用默认档位",
        options: &["read-only", "workspace-write", "danger-full-access"],
        min: None,
        max: None,
    },
    FieldSpec {
        key: "tui.notifications",
        group: "tui",
        label: "终端通知",
        field_type: FieldType::Select,
        default_display: "true",
        description: "回合完成或等待批准时发送终端通知；空表示用默认（开）",
        options: &["true", "false"],
        min: None,
        max: None,
    },
    FieldSpec {
        key: "tui.terminal_title",
        group: "tui",
        label: "终端标题",
        field_type: FieldType::Select,
        default_display: "true",
        description: "在终端标签页标题里显示项目名与运行状态；空表示用默认（开）",
        options: &["true", "false"],
        min: None,
        max: None,
    },
    FieldSpec {
        key: "tui.notification_method",
        group: "tui",
        label: "通知协议",
        field_type: FieldType::Select,
        default_display: "auto",
        description: "auto 按终端自动选择；osc9 带正文，bel 只响铃",
        options: &["auto", "osc9", "bel"],
        min: None,
        max: None,
    },
    FieldSpec {
        key: "tui.notification_condition",
        group: "tui",
        label: "通知触发条件",
        field_type: FieldType::Select,
        default_display: "unfocused",
        description: "unfocused 只在窗口失焦时发；always 总是发",
        options: &["unfocused", "always"],
        min: None,
        max: None,
    },
    FieldSpec {
        key: "vision.max_history_images",
        group: "vision",
        label: "历史图片张数上限",
        field_type: FieldType::Number,
        default_display: "",
        description: "单次请求保留的最近历史图片张数；留空表示不额外限制（仍受模型上限约束）。范围 1–1000",
        options: &[],
        min: Some(crate::config::MAX_HISTORY_IMAGES_MIN as u64),
        max: Some(crate::config::MAX_HISTORY_IMAGES_MAX as u64),
    },
    FieldSpec {
        key: "vision.max_image_dimension",
        group: "vision",
        label: "图片最大长边（像素）",
        field_type: FieldType::Number,
        // 常量在 `config.rs`；由 `default_display_matches_the_runtime_constants` 钉住。
        default_display: "2048",
        description: "发送图片与查看图片时的长边像素上限；留空表示默认 2048。范围 256–6000",
        options: &[],
        min: Some(crate::config::MAX_IMAGE_DIMENSION_MIN as u64),
        max: Some(crate::config::MAX_IMAGE_DIMENSION_MAX as u64),
    },
];

/// `Option<T>` 的宽容反序列化：类型不符（如 `"abc"`、`-1`、`1.5`、数组）按
/// **未设置**处理，而不是让整份 `settings.json` 反序列化失败。
///
/// 为什么需要：`#[serde(default)]` 只补缺失字段，**不救坏值**。没有这几个
/// 函数时，用户手改出 `"max_turns": "abc"` 会让 `load_from` 整份回默认，
/// 连正确的 `compact.ratio` 一起丢掉——spec 的错误处理一节要求逐字段降级。
///
/// 与 `models.rs` 的 `de_optional_string` / `de_optional_capabilities` 同一策略。
fn de_optional_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|v| v.as_u64()))
}

fn de_optional_u32<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(de_optional_u64(deserializer)?.and_then(|v| u32::try_from(v).ok()))
}

fn de_optional_u16<'de, D>(deserializer: D) -> Result<Option<u16>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(de_optional_u64(deserializer)?.and_then(|v| u16::try_from(v).ok()))
}

fn de_optional_usize<'de, D>(deserializer: D) -> Result<Option<usize>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(de_optional_u64(deserializer)?.and_then(|v| usize::try_from(v).ok()))
}

fn de_optional_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|v| v.as_str().map(str::to_string)))
}

/// `BTreeMap<K, u64>` 的宽容反序列化：非对象（含 `null`）按空表处理；逐项
/// 尝试把键解析成 `K`、把值取成非负整数（`as_u64` 拒绝负数、浮点、字符串），
/// 坏项直接跳过而不让整份 `settings.json` 反序列化失败。
///
/// 为什么需要：这两张表只在 `settings.json` 里手改（不进 `FIELDS`，桌面端
/// 没有控件）。`#[serde(default)]` 不救坏值：一个 `"read-only"` 拼写错误或
/// `"coding": -1` 会让 `load_from` 整份回默认，也会让 `validate_document`
/// 报 `Corrupt` 挡住无关设置保存。逐项降级，只丢坏项。
fn de_lenient_u64_map<'de, D, K>(deserializer: D) -> Result<BTreeMap<K, u64>, D::Error>
where
    D: serde::Deserializer<'de>,
    K: serde::de::DeserializeOwned + Ord,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(serde_json::Value::Object(entries)) = value else {
        return Ok(BTreeMap::new());
    };
    Ok(entries
        .into_iter()
        .filter_map(|(key, raw)| {
            let key = serde_json::from_value::<K>(serde_json::Value::String(key)).ok()?;
            let secs = raw.as_u64()?;
            Some((key, secs))
        })
        .collect())
}

/// 按点路径键查元数据。
pub fn find_spec(key: &str) -> Option<&'static FieldSpec> {
    FIELDS.iter().find(|field| field.key == key)
}

use std::path::{Path, PathBuf};

/// `<instance_home>/settings.json`；实例目录不可解析时回退 `.yi-agent/settings.json`，
/// 与 `models_path` / `websearch_path` 同口径。
pub fn settings_path() -> PathBuf {
    yi_agent_store::paths::home_join("settings.json")
        .unwrap_or_else(|| PathBuf::from(".yi-agent").join("settings.json"))
}

/// 把旧键 `agent.prevent_idle_sleep` 搬到 `power.prevent_idle_sleep`。
///
/// **必须做在 `serde_json::Value` 上，不能等反序列化之后。**
/// `Settings` 上没有 `deny_unknown_fields`，`AgentSettings` 里删掉该字段后，
/// serde 会静默忽略文件里的旧键——反序列化之后旧值**已经不存在**，无处可搬。
///
/// 三条约束：
/// 1. 只在新键缺失时迁移，否则用户显式设的 `power` 值每次启动都被旧值覆盖；
/// 2. 不落盘（只在内存里搬），避免擅自改用户文件；
/// 3. 幂等——旧键被删掉，同一份 `Value` 上再跑是空操作。
///
/// 旧键字符串是**字面量**，不得引用 `PREVENT_IDLE_SLEEP_KEY`：那个常量
/// 已经指向新键，将来再改值会让迁移跟着漂移、静默失效。
fn migrate_legacy_keys(value: &mut serde_json::Value) {
    const LEGACY_GROUP: &str = "agent";
    const LEGACY_FIELD: &str = "prevent_idle_sleep";
    const NEW_GROUP: &str = "power";

    let existing = value
        .get(LEGACY_GROUP)
        .and_then(|group| group.get(LEGACY_FIELD))
        .cloned();
    let Some(legacy) = existing else {
        return;
    };

    // 目标分组存在但不是对象（例如手改成 `"power": null`）时不能搬：下面的
    // `expect("just inserted an object")` 会 panic。启动期的一条 breach 不能
    // 让进程崩掉，坏形状留给调用方按字段/分组诊断。
    if value.get(NEW_GROUP).is_some_and(|group| !group.is_object()) {
        return;
    }

    // 新键已存在就不动：用户显式设的值优先。
    let already_set = value
        .get(NEW_GROUP)
        .and_then(|group| group.get(LEGACY_FIELD))
        .is_some();
    if already_set {
        return;
    }

    let Some(object) = value.as_object_mut() else {
        return;
    };
    object
        .entry(NEW_GROUP.to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
        .as_object_mut()
        .expect("just inserted an object")
        .insert(LEGACY_FIELD.to_string(), legacy);

    // 删旧键；agent 变空壳则整组删掉，与 `write_to` 的空组清理同口径。
    let agent_now_empty = match object
        .get_mut(LEGACY_GROUP)
        .and_then(|group| group.as_object_mut())
    {
        Some(group) => {
            group.remove(LEGACY_FIELD);
            group.is_empty()
        }
        None => false,
    };
    if agent_now_empty {
        object.remove(LEGACY_GROUP);
    }
}

/// 读 `settings.json`。缺失 / 不可读 / JSON 非法一律回全 `None`（用默认值）——
/// 坏文件绝不阻断启动，与 `models.json` / `preferences.json` 同一约定。
///
/// **单个字段非法只清掉那一个**：先按 `Option<T>` 宽松反序列化（类型不符的字段
/// 会因 `deserialize` 失败而拖垮整份，故这里用 `Value` 中转），再逐字段按
/// `FIELDS` 校验，越界或枚举非法的值置 `None` 并 `warn`。用户手改 `sandbox`
/// 拼错时不该连 `max_turns` 一起回默认。
pub fn load_from(path: &Path) -> Settings {
    count_load_from_call();
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Settings::default(),
        Err(error) => {
            tracing::warn!(error = %error, path = %path.display(), "could not read settings.json; using defaults");
            return Settings::default();
        }
    };
    // 先确认顶层是对象。`serde_json::from_str::<Settings>` 对数组/标量会失败，
    // 那样整份回默认；这条路径单独提出只是为了让 warn 措辞准确。
    let mut value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(error = %error, path = %path.display(), "invalid settings.json; using defaults");
            return Settings::default();
        }
    };
    if !value.is_object() {
        tracing::warn!(path = %path.display(), "settings.json is not a JSON object; using defaults");
        return Settings::default();
    }

    // 旧键在反序列化之后就不存在了，必须在这里搬。
    migrate_legacy_keys(&mut value);

    let settings = match serde_json::from_value::<Settings>(value) {
        Ok(settings) => settings,
        Err(error) => {
            // 到这一步只剩结构性的坏（比如 `"agent": 5`）。字段级的类型不符
            // 已被 `de_optional_*` 吸收成 `None`，不会走到这里。
            tracing::warn!(error = %error, path = %path.display(), "invalid settings.json; using defaults");
            return Settings::default();
        }
    };
    settings.normalized()
}

/// 运行期有界读取绝不该转调无界加载器；测试用它钉住这条边界。
#[cfg(test)]
pub(crate) fn reset_load_from_calls() {
    LOAD_FROM_CALLS.with(|slot| slot.set(0));
}

#[cfg(test)]
pub(crate) fn load_from_calls() -> usize {
    LOAD_FROM_CALLS.with(std::cell::Cell::get)
}

#[cfg(test)]
thread_local! {
    static LOAD_FROM_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn count_load_from_call() {
    LOAD_FROM_CALLS.with(|slot| slot.set(slot.get() + 1));
}

#[cfg(not(test))]
#[inline(always)]
fn count_load_from_call() {}

/// 读实例目录下的 `settings.json`。
pub fn load() -> Settings {
    load_from(&settings_path())
}

impl Settings {
    /// 施加两条加载期约束，让加载侧与写入侧对「有效值」只有一个判据：
    ///
    /// 1. **空串等于未设置**：字符串字段的空白串归一为 `None`。
    /// 2. **单字段非法只清掉那一个**：按 [`FIELDS`] 校验数值边界与枚举白名单，
    ///    不合法就置 `None` 并 `warn`。整份文件丢掉会让用户「改错一个字段、
    ///    全盘回默认」——spec 的错误处理一节明确要求逐字段降级。
    ///
    /// 这是启动期的宽容入口；运行期有界读取走 [`Settings::normalized_silently`]，
    /// 后者不写日志（原文可能含提示词），把键名交给快照健康诊断。
    fn normalized(self) -> Settings {
        let (settings, invalid_keys) = self.normalized_silently();
        log_normalization(&invalid_keys);
        settings
    }

    /// 与 [`Settings::normalized`] 同一套规则，但不写任何一条日志。
    ///
    /// 供运行期有界读取使用：那里拿到的原文可能包含提示词与其它用户值，
    /// 逐字段 `warn` 会把取值写进日志。返回的键名只描述「哪些字段回退了」，
    /// 交给快照的健康诊断，不进日志。
    pub(crate) fn normalized_silently(mut self) -> (Settings, Vec<String>) {
        let mut invalid_keys: Vec<String> = Vec::new();
        self.agent.system_prompt = self
            .agent
            .system_prompt
            .filter(|value| !value.trim().is_empty());
        self.startup.sandbox = self
            .startup
            .sandbox
            .filter(|value| !value.trim().is_empty());

        // 数值上下界。逐字段写出而不做泛型分派：`Option<u32>` / `Option<u16>` /
        // `Option<usize>` 的宽度不同，泛型反而要引入 trait。
        macro_rules! clamp {
            ($key:literal, $field:expr) => {{
                if let Some(value) = $field {
                    if !within($key, value as u64) {
                        invalid_keys.push($key.to_string());
                        $field = None;
                    }
                }
            }};
        }
        clamp!("agent.max_turns", self.agent.max_turns);
        clamp!("agent.max_direct_children", self.agent.max_direct_children);
        clamp!(
            "agent.max_resident_subagents",
            self.agent.max_resident_subagents
        );
        clamp!(
            "agent.skills_catalog_budget",
            self.agent.skills_catalog_budget
        );
        clamp!("compact.ratio", self.compact.ratio);
        clamp!(
            "compact.max_context_length",
            self.compact.max_context_length
        );
        clamp!(
            "compact.user_budget_tokens",
            self.compact.user_budget_tokens
        );
        clamp!(
            "compact.tool_budget_tokens",
            self.compact.tool_budget_tokens
        );
        clamp!("power.idle_grace_minutes", self.power.idle_grace_minutes);
        clamp!(
            "power.remote_touch_minutes",
            self.power.remote_touch_minutes
        );
        clamp!("vision.max_history_images", self.vision.max_history_images);
        clamp!(
            "vision.max_image_dimension",
            self.vision.max_image_dimension
        );

        // 枚举白名单：只认 `parse_sandbox_mode` 那份映射，不另写一遍。
        let mut invalid_two_state = |key: &str, slot: &mut Option<String>| {
            if let Some(value) = slot.as_deref()
                && !matches!(value.to_ascii_lowercase().as_str(), "true" | "false")
            {
                invalid_keys.push(key.to_string());
                *slot = None;
            }
        };
        invalid_two_state("tui.notifications", &mut self.tui.notifications);
        invalid_two_state("tui.terminal_title", &mut self.tui.terminal_title);
        invalid_two_state(PREVENT_IDLE_SLEEP_KEY, &mut self.power.prevent_idle_sleep);

        if let Some(method) = self.tui.notification_method.as_deref()
            && !matches!(
                method.to_ascii_lowercase().as_str(),
                "auto" | "osc9" | "bel"
            )
        {
            invalid_keys.push("tui.notification_method".to_string());
            self.tui.notification_method = None;
        }
        if let Some(condition) = self.tui.notification_condition.as_deref()
            && !matches!(
                condition.to_ascii_lowercase().as_str(),
                "unfocused" | "always"
            )
        {
            invalid_keys.push("tui.notification_condition".to_string());
            self.tui.notification_condition = None;
        }
        if let Some(sandbox) = self.startup.sandbox.as_deref()
            && crate::config::parse_sandbox_mode(sandbox).is_none()
        {
            invalid_keys.push("startup.sandbox".to_string());
            self.startup.sandbox = None;
        }

        // 跨字段：远端窗口长于宽限会让「宽限」在电池场景下失去意义——
        // 用户以为「没活 15 分钟就放睡」，实际因为远端窗口 30 分钟一直在扛。
        // `clamp!` 管不到这个：两个值各自都在范围内，倒挂仍然成立。
        if let (Some(remote), Some(grace)) = (
            self.power.remote_touch_minutes,
            self.power.idle_grace_minutes,
        ) && remote > grace
        {
            invalid_keys.push("power.remote_touch_minutes".to_string());
            invalid_keys.push("power.idle_grace_minutes".to_string());
            self.power.remote_touch_minutes = None;
            self.power.idle_grace_minutes = None;
        }
        invalid_keys.dedup();
        (self, invalid_keys)
    }

    /// 按 [`FIELDS`] 键名投影单个**已设置**字段；未设置或未知键返回 `None`。
    ///
    /// 这是 `Settings` → JSON 的唯一真源：`yi-agent::web` 的配置读取与
    /// `yi-agent-app-server` 的 `settings/read` 都委派到这里，运行期
    /// `live_settings` 也用它区分「settings 有值」与「回落默认」。
    ///
    /// **必须保留 `Option` 语义。** 未设置返回 `None`，绝不折成字段默认值：
    /// 否则调用方无法区分「用户显式设成默认值」与「没设」，`source` 会被
    /// 误报成 `local`，运行期快照也会把默认值错认成 settings 覆盖。
    ///
    /// 与 [`document::raw_field_value`] 不是一回事：那个读的是**未反序列化**的
    /// 原始 JSON 点路径，本方法读的是类型化结构体。
    pub fn field_value(&self, key: &str) -> Option<serde_json::Value> {
        use serde_json::Value;

        // `usize` 字段统一按 `u64` 投影：JSON 数字无平台宽度，且在 64 位与
        // 32 位平台上的显示一致（与 `sources::settings_value` 口径相同）。
        match key {
            "agent.max_turns" => self.agent.max_turns.map(Value::from),
            "agent.max_direct_children" => self.agent.max_direct_children.map(Value::from),
            "agent.max_resident_subagents" => self.agent.max_resident_subagents.map(Value::from),
            "agent.system_prompt" => self.agent.system_prompt.clone().map(Value::String),
            "agent.skills_catalog_budget" => self
                .agent
                .skills_catalog_budget
                .map(|v| Value::from(v as u64)),
            "compact.ratio" => self.compact.ratio.map(Value::from),
            "compact.max_context_length" => self.compact.max_context_length.map(Value::from),
            "compact.user_budget_tokens" => self
                .compact
                .user_budget_tokens
                .map(|v| Value::from(v as u64)),
            "compact.tool_budget_tokens" => self
                .compact
                .tool_budget_tokens
                .map(|v| Value::from(v as u64)),
            "startup.sandbox" => self.startup.sandbox.clone().map(Value::String),
            "tui.notifications" => self.tui.notifications.clone().map(Value::String),
            "tui.terminal_title" => self.tui.terminal_title.clone().map(Value::String),
            "tui.notification_method" => self.tui.notification_method.clone().map(Value::String),
            "tui.notification_condition" => {
                self.tui.notification_condition.clone().map(Value::String)
            }
            PREVENT_IDLE_SLEEP_KEY => self.power.prevent_idle_sleep.clone().map(Value::String),
            "power.idle_grace_minutes" => self.power.idle_grace_minutes.map(Value::from),
            "power.remote_touch_minutes" => self.power.remote_touch_minutes.map(Value::from),
            "vision.max_history_images" => self.vision.max_history_images.map(Value::from),
            "vision.max_image_dimension" => self.vision.max_image_dimension.map(Value::from),
            _ => None,
        }
    }
}

/// 启动期宽容归一化的结果。
pub(crate) struct StartupFallback {
    pub settings: Settings,
    pub invalid_keys: Vec<String>,
}

/// 只用**已经读进内存的字节**做宽容归一化，绝不回头再读文件。
///
/// 可行时返回部分有效设置与回退过的键名；连 JSON 都无法解释时返回 `None`，
/// 由调用方回退到全默认。`strict_keys` 是严格校验已诊断出的坏键，一并并入
/// 诊断，保证「启动期没有严格快照也能说清哪里坏了」。
///
/// 与 [`load_from`] 的差别只有一处：解析失败不再静默回全默认。它不记录取值，
/// 也不调用会输出字段值的 [`Settings::normalized`]。
pub(crate) fn lenient_startup_fallback(
    bytes: &[u8],
    strict_keys: Vec<String>,
) -> Option<StartupFallback> {
    let mut value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if !value.is_object() {
        return None;
    }
    migrate_legacy_keys(&mut value);

    let mut invalid_keys = strict_keys;
    // 已知分组存在但不是对象（`"power": null`）时整组丢弃并记名。留着它会让
    // 整份反序列化失败，把同一文件里**其它合法分组**也一起丢掉——而启动期
    // 宽容回退的整个价值就在于保住那些合法字段。
    let mut drop_groups: Vec<&str> = Vec::new();
    for field in FIELDS {
        let group = field.group;
        if value
            .get(group)
            .is_some_and(|group_value| !group_value.is_object())
            && !drop_groups.contains(&group)
        {
            drop_groups.push(group);
        }
    }
    for group in drop_groups {
        if let Some(object) = value.as_object_mut() {
            object.remove(group);
        }
        if !invalid_keys.iter().any(|key| key == group) {
            invalid_keys.push(group.to_string());
        }
    }

    let settings = serde_json::from_value::<Settings>(value).ok()?;
    let (settings, normalized_keys) = settings.normalized_silently();
    for key in normalized_keys {
        if !invalid_keys.contains(&key) {
            invalid_keys.push(key);
        }
    }
    Some(StartupFallback {
        settings,
        invalid_keys,
    })
}

/// 启动期归一化的诊断：只记键名，不记取值，也不记提示词原文。
fn log_normalization(invalid_keys: &[String]) {
    for key in invalid_keys {
        tracing::warn!(
            key = key.as_str(),
            "settings.json has an invalid value; falling back to the default"
        );
    }
}

/// `key` 的 `min`/`max` 约束是否满足。`FIELDS` 之外的键一律放行。
fn within(key: &str, value: u64) -> bool {
    let Some(spec) = find_spec(key) else {
        return true;
    };
    spec.min.is_none_or(|min| value >= min) && spec.max.is_none_or(|max| value <= max)
}

/// 写入失败的原因。`InvalidSetting` 与 `Corrupt` 是**零写入**的拒绝：
/// 文件的 mtime 与内容都不会变。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsError {
    /// 键不认识、类型不对、数值越界、枚举值非法。
    InvalidSetting {
        key: String,
        reason: String,
    },
    /// 文件存在，但读不出来 / 不是 JSON 对象。拒绝覆盖。
    Corrupt(String),
    Io(String),
    /// 整份文档有多个非法已知字段。**只带键名**：错误会进日志、RPC 和前端，
    /// 不能把用户填的原文（可能含密钥）带出去。
    InvalidDocument {
        keys: Vec<String>,
    },
    /// 等实例写锁超过单调时钟上限（5 秒）。
    LockTimeout,
    /// 完整文件超过 1 MiB 上限。
    TooLarge,
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SettingsError::InvalidSetting { key, reason } => {
                write!(f, "invalid setting {key}: {reason}")
            }
            SettingsError::Corrupt(reason) => write!(f, "settings.json is not writable: {reason}"),
            SettingsError::Io(reason) => write!(f, "settings.json io error: {reason}"),
            SettingsError::InvalidDocument { keys } => {
                write!(f, "invalid settings.json keys: {}", keys.join(", "))
            }
            SettingsError::LockTimeout => {
                write!(
                    f,
                    "settings.json is locked by another writer; try again later"
                )
            }
            SettingsError::TooLarge => write!(f, "settings.json exceeds the 1 MiB limit"),
        }
    }
}

impl std::error::Error for SettingsError {}

/// 写实例目录下的 `settings.json`。
pub fn write(patch: &serde_json::Value) -> Result<(), SettingsError> {
    write_to(&settings_path(), patch)
}

/// 部分更新：`patch` 的键是点路径（`agent.max_turns`），值为 `null` 或 `""`
/// 表示删除该键、回退默认。
///
/// 这是 [`store::commit_patch`] 的兼容外壳：所有写入共享同一把实例写锁、同一次
/// 持锁重读和同一个 `rename` 提交点，这里只丢弃回执。**不要再写第二个原子写
/// 实现**——迁移、RPC 与 web 表单都经这里或 `commit_patch`。
///
/// **读-改-写，不是重建**：文件里的未知顶层键原样保留。这是 `env_file::write`
/// 一号缺陷（保存时删掉不认识的键）的直接修复。
///
/// 与旧实现的差别（有意收紧，见 spec §8）：持锁重读后对**完整候选**做严格
/// 校验。文件里既有的非法已知字段若未被本次 patch 修好，整批拒绝并列出键名，
/// 而不是把坏候选保存成成功；反之，一次把所有坏字段都修好的 patch 可以正常
/// 落盘。
pub fn write_to(path: &Path, patch: &serde_json::Value) -> Result<(), SettingsError> {
    store::commit_patch(path, patch, store::PatchMode::ReplaceProvided).map(|_| ())
}

/// 校验单个值；`Ok(None)` 表示「删键」。
pub(super) fn validate_value(
    spec: &'static FieldSpec,
    value: &serde_json::Value,
) -> Result<Option<serde_json::Value>, SettingsError> {
    let reject = |reason: String| SettingsError::InvalidSetting {
        key: spec.key.to_string(),
        reason,
    };

    // `null` 与空串都表示删键。
    if value.is_null() {
        return Ok(None);
    }
    if let Some(text) = value.as_str()
        && text.trim().is_empty()
    {
        return Ok(None);
    }

    match spec.field_type {
        FieldType::Number => {
            let number = match value {
                serde_json::Value::Number(n) => n.as_u64(),
                // 表单发上来的是字符串，这里统一收口，避免两套解析。
                serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
                _ => None,
            }
            .ok_or_else(|| reject("expected a non-negative integer".to_string()))?;
            if let Some(min) = spec.min
                && number < min
            {
                return Err(reject(format!("must be at least {min}")));
            }
            if let Some(max) = spec.max
                && number > max
            {
                return Err(reject(format!("must be at most {max}")));
            }
            Ok(Some(serde_json::Value::from(number)))
        }
        FieldType::Text => Ok(Some(serde_json::Value::String(
            value
                .as_str()
                .ok_or_else(|| reject("expected a string".to_string()))?
                .to_string(),
        ))),
        FieldType::Select => {
            let text = value
                .as_str()
                .ok_or_else(|| reject("expected a string".to_string()))?;
            if !spec.options.contains(&text) {
                return Err(reject(format!(
                    "expected one of {:?}, got {text:?}",
                    spec.options
                )));
            }
            Ok(Some(serde_json::Value::String(text.to_string())))
        }
    }
}

/// 把一个点路径键套进顶层对象。`None` 表示删键。
pub(super) fn apply_op(
    object: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: Option<serde_json::Value>,
) {
    let (group, field) = match key.split_once('.') {
        Some(pair) => pair,
        // FIELDS 里每一项都是 `group.field`，走不到这里。
        None => return,
    };
    match value {
        Some(value) => {
            let entry = object
                .entry(group.to_string())
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            if let Some(inner) = entry.as_object_mut() {
                inner.insert(field.to_string(), value);
            }
        }
        None => {
            if let Some(inner) = object.get_mut(group).and_then(|v| v.as_object_mut()) {
                inner.remove(field);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_settings_path() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        (dir, path)
    }

    /// `compact.max_context_length`：读写往返（嵌套在 compact 分组）、`null` 清空并
    /// 删掉空分组、边界 1000/10_000_000 接受、越界整批拒绝、`normalized()` 越界清零。
    #[test]
    fn compact_max_context_length_roundtrip_clear_and_bounds() {
        let (_dir, path) = temp_settings_path();
        write_to(
            &path,
            &serde_json::json!({"compact.max_context_length": 100_000}),
        )
        .unwrap();
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            raw["compact"],
            serde_json::json!({"max_context_length": 100_000}),
            "writes must nest under the `compact` group"
        );
        let settings = load_from(&path);
        assert_eq!(settings.compact.max_context_length, Some(100_000));
        assert_eq!(
            settings.field_value("compact.max_context_length"),
            Some(serde_json::json!(100_000))
        );

        // `null` 删键，空分组整组移除。
        write_to(
            &path,
            &serde_json::json!({"compact.max_context_length": serde_json::Value::Null}),
        )
        .unwrap();
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            raw.get("compact").is_none(),
            "an emptied group must be removed entirely, got {raw}"
        );
        assert_eq!(load_from(&path), Settings::default());

        // 边界值可写。
        for value in [1_000u64, 10_000_000] {
            let (_dir, path) = temp_settings_path();
            write_to(
                &path,
                &serde_json::json!({"compact.max_context_length": value}),
            )
            .unwrap();
            assert_eq!(
                load_from(&path).compact.max_context_length,
                Some(value as u32),
                "boundary {value} must be accepted"
            );
        }

        // 越界整批拒绝，文件不创建。
        for value in [0u64, 999, 10_000_001] {
            let (_dir, path) = temp_settings_path();
            let error = write_to(
                &path,
                &serde_json::json!({"compact.max_context_length": value}),
            )
            .unwrap_err();
            let rendered = error.to_string();
            assert!(
                rendered.contains("compact.max_context_length"),
                "{value} must be rejected with the key in the message, got {rendered}"
            );
            assert!(
                !path.exists(),
                "{value}: a rejected write must not create the file"
            );
        }

        // 宽容加载时 `normalized()` 清零越界值，合法值原样保留。
        let mut settings = Settings::default();
        settings.compact.max_context_length = Some(10_000_001);
        assert_eq!(settings.normalized().compact.max_context_length, None);
        let mut settings = Settings::default();
        settings.compact.max_context_length = Some(999);
        assert_eq!(settings.normalized().compact.max_context_length, None);
        let mut settings = Settings::default();
        settings.compact.max_context_length = Some(1_000);
        assert_eq!(
            settings.clone().normalized(),
            settings,
            "a boundary value must survive normalization"
        );
        let mut settings = Settings::default();
        settings.compact.max_context_length = Some(10_000_000);
        assert_eq!(settings.clone().normalized(), settings);
    }

    /// Table-driven `parse_env_line` parser matrix: well-formed lines produce
    /// key/value pairs.
    #[test]
    fn parse_env_line_parses_valid_lines() {
        let cases: Vec<(&str, &str, &str, String)> = vec![
            (
                "plain key value",
                "YI_AGENT_MAX_TURNS=500",
                "YI_AGENT_MAX_TURNS",
                "500".to_string(),
            ),
            (
                "surrounding whitespace is trimmed",
                "  KEY = value  ",
                "KEY",
                "value".to_string(),
            ),
            (
                "unquoted trailing comment is stripped",
                "MODEL_API_KEY=sk-x #note",
                "MODEL_API_KEY",
                "sk-x".to_string(),
            ),
            (
                "hash without preceding space stays in value",
                "KEY=ab#cd",
                "KEY",
                "ab#cd".to_string(),
            ),
            (
                "hash inside double quotes is kept",
                r#"KEY="ab # cd""#,
                "KEY",
                "ab # cd".to_string(),
            ),
            (
                "hash inside single quotes is kept",
                "KEY='ab # cd'",
                "KEY",
                "ab # cd".to_string(),
            ),
            (
                "export prefix is stripped",
                "export MODEL_API_KEY=sk-x",
                "MODEL_API_KEY",
                "sk-x".to_string(),
            ),
            (
                "paired double quotes are stripped",
                r#"A="quoted""#,
                "A",
                "quoted".to_string(),
            ),
            (
                "paired single quotes are stripped",
                "B='single'",
                "B",
                "single".to_string(),
            ),
            ("empty value is allowed", "KEY=", "KEY", String::new()),
            (
                "non-ascii value with comment",
                "A=中文值 # 注释",
                "A",
                "中文值".to_string(),
            ),
        ];
        for (name, line, expected_key, expected_value) in cases {
            assert_eq!(
                parse_env_line(line),
                Some((expected_key.to_string(), expected_value)),
                "case `{name}`: {line:?}"
            );
        }
    }

    /// Table-driven `parse_env_line` malformed-line matrix: rejected lines yield
    /// `None`.
    #[test]
    fn parse_env_line_rejects_malformed_lines() {
        for (name, line) in [
            ("comment", "# just a comment"),
            ("empty", ""),
            ("whitespace only", "   "),
            ("no equals", "NO_EQUALS_HERE"),
            ("empty key", "=value"),
            ("whitespace key", " =value"),
        ] {
            assert_eq!(parse_env_line(line), None, "case `{name}`: {line:?}");
        }
    }

    #[test]
    fn text_parsing_collects_lines_and_later_wins() {
        let text = "\
# comment
A=1
export B=2
A=3
malformed line
";
        let parsed = parse_env_text(text);
        assert_eq!(parsed.get("A").map(String::as_str), Some("3"));
        assert_eq!(parsed.get("B").map(String::as_str), Some("2"));
        assert_eq!(parsed.len(), 2);
    }

    #[test]
    fn field_keys_are_unique() {
        let mut keys: Vec<&str> = FIELDS.iter().map(|f| f.key).collect();
        keys.sort();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "duplicate field keys in FIELDS");
    }

    #[test]
    fn every_select_field_has_options_and_every_other_field_has_none() {
        for field in FIELDS {
            match field.field_type {
                FieldType::Select => {
                    assert!(
                        !field.options.is_empty(),
                        "{} is Select but has no options",
                        field.key
                    );
                }
                _ => {
                    assert!(
                        field.options.is_empty(),
                        "{} is not Select but has options",
                        field.key
                    );
                }
            }
        }
    }

    /// 默认值文案必须与 `config.rs` 的常量一致。这条测试是「默认值只有一处」的
    /// 回归网：改了常量却忘了改文案，这里会红。
    #[test]
    fn default_display_matches_the_runtime_constants() {
        use crate::config::{
            COMPACT_RATIO_DEFAULT, COMPACT_TOOL_BUDGET_DEFAULT, COMPACT_USER_BUDGET_DEFAULT,
            DIRECT_CHILDREN_DEFAULT, MAX_TURNS_DEFAULT, RESIDENT_SUBAGENTS_DEFAULT,
            SKILLS_CATALOG_BUDGET_DEFAULT,
        };
        use crate::settings::{
            POWER_IDLE_GRACE_MINUTES_DEFAULT, POWER_REMOTE_TOUCH_MINUTES_DEFAULT,
        };
        let cases: &[(&str, String)] = &[
            ("agent.max_turns", MAX_TURNS_DEFAULT.to_string()),
            (
                "agent.max_direct_children",
                DIRECT_CHILDREN_DEFAULT.to_string(),
            ),
            (
                "agent.max_resident_subagents",
                RESIDENT_SUBAGENTS_DEFAULT.to_string(),
            ),
            (
                "agent.skills_catalog_budget",
                SKILLS_CATALOG_BUDGET_DEFAULT.to_string(),
            ),
            ("compact.ratio", COMPACT_RATIO_DEFAULT.to_string()),
            // 「未设置」的默认文案是空串：全局软上限未设置时跟随模型声明窗口。
            ("compact.max_context_length", String::new()),
            (
                "compact.user_budget_tokens",
                COMPACT_USER_BUDGET_DEFAULT.to_string(),
            ),
            (
                "compact.tool_budget_tokens",
                COMPACT_TOOL_BUDGET_DEFAULT.to_string(),
            ),
            (
                "power.idle_grace_minutes",
                POWER_IDLE_GRACE_MINUTES_DEFAULT.to_string(),
            ),
            (
                "power.remote_touch_minutes",
                POWER_REMOTE_TOUCH_MINUTES_DEFAULT.to_string(),
            ),
            // 「未设置」的默认文案是空串：张数上限的默认语义是「不额外限制」，
            // 不是一个数字。长边永远具体，所以展示常量的字符串形式。
            ("vision.max_history_images", String::new()),
            (
                "vision.max_image_dimension",
                crate::config::MAX_IMAGE_DIMENSION_DEFAULT.to_string(),
            ),
        ];
        for (key, expected) in cases {
            assert_eq!(find_spec(key).unwrap().default_display, *expected);
        }
        assert_eq!(
            find_spec("startup.sandbox").unwrap().default_display,
            yi_agent_tools::SandboxMode::default().as_str(),
            "the sandbox default must come from SandboxMode::default(), not a literal"
        );
    }

    /// `workdir` 与 `yolo` 刻意不在表里。workdir 只由启动方式决定，yolo 必须每次
    /// 启动显式给出——持久化它会让 `sandbox_promotable` 恒为 false。
    #[test]
    fn workdir_and_yolo_are_not_persistable() {
        for forbidden in ["workdir", "agent.workdir", "yolo", "startup.yolo"] {
            assert!(
                find_spec(forbidden).is_none(),
                "{forbidden} must not be persistable"
            );
        }
    }

    #[test]
    fn sandbox_options_match_the_sandbox_mode_variants() {
        let spec = find_spec("startup.sandbox").unwrap();
        assert_eq!(
            spec.options,
            &["read-only", "workspace-write", "danger-full-access"]
        );
        // 与 SandboxMode::as_str 同源，不是另抄一份。
        for mode in [
            yi_agent_tools::SandboxMode::ReadOnly,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            yi_agent_tools::SandboxMode::DangerFullAccess,
        ] {
            assert!(spec.options.contains(&mode.as_str()));
        }
    }

    fn temp_dir() -> tempfile::TempDir {
        tempfile::TempDir::new().unwrap()
    }

    #[test]
    fn missing_file_loads_as_all_none() {
        let dir = temp_dir();
        let settings = load_from(&dir.path().join("settings.json"));
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn corrupt_json_loads_as_all_none_without_panicking() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(load_from(&path), Settings::default());
    }

    #[test]
    fn loads_typed_values() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"agent":{"max_turns":500},"compact":{"ratio":75},"startup":{"sandbox":"read-only"}}"#,
        )
        .unwrap();
        let settings = load_from(&path);
        assert_eq!(settings.agent.max_turns, Some(500));
        assert_eq!(settings.compact.ratio, Some(75));
        assert_eq!(settings.startup.sandbox.as_deref(), Some("read-only"));
        assert_eq!(settings.agent.system_prompt, None);
    }

    #[test]
    fn write_then_load_round_trips() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        write_to(
            &path,
            &serde_json::json!({
                "agent.max_turns": 500,
                "compact.ratio": 75,
                "startup.sandbox": "read-only",
            }),
        )
        .unwrap();
        let settings = load_from(&path);
        assert_eq!(settings.agent.max_turns, Some(500));
        assert_eq!(settings.compact.ratio, Some(75));
        assert_eq!(settings.startup.sandbox.as_deref(), Some("read-only"));
    }

    /// 一号缺陷的回归网：写入绝不能把文件里用户手写的未知顶层键删掉。
    /// 旧 `env_file::write` 的循环源是元数据表而不是文件内容，所以会删。
    #[test]
    fn write_preserves_unknown_top_level_keys() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"my_note":"keep me","agent":{"max_turns":100}}"#).unwrap();

        write_to(&path, &serde_json::json!({"agent.max_turns": 500})).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["my_note"], "keep me");
        assert_eq!(value["agent"]["max_turns"], 500);
    }

    /// 未设置的字段不得被写成空值或 null 占位——那会让「未设置」与「设成空」失配。
    #[test]
    fn write_does_not_emit_keys_for_unset_fields() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        write_to(&path, &serde_json::json!({"agent.max_turns": 500})).unwrap();

        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let agent = value["agent"].as_object().unwrap();
        assert_eq!(
            agent.len(),
            1,
            "only max_turns should be present: {agent:?}"
        );
        assert!(
            value.get("compact").is_none(),
            "compact must not be materialized"
        );
        assert!(
            value.get("startup").is_none(),
            "startup must not be materialized"
        );
    }

    /// 空串等于未设置：写入侧必须删键，而不是写空串或 0。
    #[test]
    fn empty_string_removes_the_key() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        write_to(&path, &serde_json::json!({"agent.max_turns": 500})).unwrap();

        write_to(&path, &serde_json::json!({"agent.max_turns": ""})).unwrap();

        let settings = load_from(&path);
        assert_eq!(settings.agent.max_turns, None);
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            value
                .get("agent")
                .and_then(|a| a.get("max_turns"))
                .is_none()
        );
    }

    #[test]
    fn null_removes_the_key() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        write_to(&path, &serde_json::json!({"agent.max_turns": 500})).unwrap();
        write_to(&path, &serde_json::json!({"agent.max_turns": null})).unwrap();
        assert_eq!(load_from(&path).agent.max_turns, None);
    }

    #[test]
    fn rejects_unknown_keys_without_writing() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        write_to(&path, &serde_json::json!({"agent.max_turns": 500})).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();

        let error = write_to(&path, &serde_json::json!({"agent.not_a_field": 1})).unwrap_err();
        assert!(matches!(error, SettingsError::InvalidSetting { .. }));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            before,
            "a rejected write must not touch the file"
        );
    }

    #[test]
    fn rejects_out_of_range_numbers_without_writing() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");

        for (key, value) in [
            ("agent.max_turns", serde_json::json!(0)),
            ("agent.max_direct_children", serde_json::json!(0)),
            ("compact.ratio", serde_json::json!(0)),
            ("compact.ratio", serde_json::json!(101)),
            ("compact.user_budget_tokens", serde_json::json!(0)),
            // 上限：`agent.max_turns` 落盘后要能反序列化回 `Option<u32>`。
            // 不设上限的话，写 u32::MAX+1 会让下次 `load_from` 整份失败回默认，
            // 用户只会看到「我改的设置全没了」。
            ("agent.max_turns", serde_json::json!(u32::MAX as u64 + 1)),
            (
                "agent.max_direct_children",
                serde_json::json!(u16::MAX as u64 + 1),
            ),
            (
                "agent.max_resident_subagents",
                serde_json::json!(u16::MAX as u64 + 1),
            ),
            (
                "agent.skills_catalog_budget",
                serde_json::json!(u32::MAX as u64 + 1),
            ),
        ] {
            let error = write_to(&path, &serde_json::json!({ key: value })).unwrap_err();
            assert!(
                matches!(error, SettingsError::InvalidSetting { .. }),
                "{key}={value} should be rejected, got {error:?}"
            );
        }
        assert!(!path.exists(), "no rejected write may create the file");
    }

    #[test]
    fn rejects_unknown_select_option_without_writing() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        let error = write_to(&path, &serde_json::json!({"startup.sandbox": "bogus"})).unwrap_err();
        assert!(matches!(error, SettingsError::InvalidSetting { .. }));
        assert!(!path.exists());
    }

    /// 文件存在但读不出来 → 拒绝覆盖。那是用户的配置坏了，不是「没有配置」；
    /// 静默重建会把 `my_note` 之类手写内容整份扔掉。
    #[test]
    fn refuses_to_overwrite_a_corrupt_file() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ broken").unwrap();

        let error = write_to(&path, &serde_json::json!({"agent.max_turns": 500})).unwrap_err();
        assert!(matches!(error, SettingsError::Corrupt(_)));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{ broken",
            "the corrupt file must be left exactly as it was"
        );
    }

    #[cfg(unix)]
    #[test]
    fn written_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        write_to(&path, &serde_json::json!({"agent.max_turns": 500})).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "settings.json must be 0600");
    }

    #[test]
    fn write_creates_the_parent_directory() {
        let dir = temp_dir();
        let path = dir.path().join("nested/deeper/settings.json");
        write_to(&path, &serde_json::json!({"agent.max_turns": 500})).unwrap();
        assert!(path.exists());
    }

    /// 字符串字段的空白等同未设置。
    #[test]
    fn whitespace_only_string_is_treated_as_unset() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        write_to(&path, &serde_json::json!({"agent.system_prompt": "   "})).unwrap();
        assert_eq!(load_from(&path).agent.system_prompt, None);
    }

    /// spec 的「错误处理」一节：单个字段非法**只清掉那一个**，不把整份文件丢掉。
    /// 用户手改了 `sandbox` 拼错，不该连 `max_turns` 一起回默认。
    #[test]
    fn an_invalid_field_is_dropped_but_the_rest_survives() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"agent":{"max_turns":500},"compact":{"ratio":0},"startup":{"sandbox":"bogus"}}"#,
        )
        .unwrap();

        let settings = load_from(&path);

        assert_eq!(
            settings.agent.max_turns,
            Some(500),
            "a valid neighbour survives"
        );
        assert_eq!(
            settings.compact.ratio, None,
            "an out-of-range value falls back to the default"
        );
        assert_eq!(
            settings.startup.sandbox, None,
            "an unknown enum value falls back to the default"
        );
    }

    /// 顶层不是对象（比如被写成了数组）→ 整份回默认，而不是 panic。
    #[test]
    fn a_non_object_settings_file_falls_back_to_defaults() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "[1,2,3]").unwrap();
        assert_eq!(load_from(&path), Settings::default());
    }

    /// 单个字段类型不对（`"abc"`、`-1`、数组）只让它自己变未设置。
    #[test]
    fn a_wrong_typed_field_is_dropped_but_the_rest_survives() {
        let dir = temp_dir();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"agent":{"max_turns":"abc","max_direct_children":-1,"system_prompt":42},
                "compact":{"ratio":75}}"#,
        )
        .unwrap();

        let settings = load_from(&path);

        assert_eq!(settings.agent.max_turns, None);
        assert_eq!(settings.agent.max_direct_children, None);
        assert_eq!(settings.agent.system_prompt, None);
        assert_eq!(
            settings.compact.ratio,
            Some(75),
            "a well-typed neighbour must survive"
        );
    }

    #[test]
    fn tui_defaults_are_all_none() {
        let settings = Settings::default();
        assert!(settings.tui.notifications.is_none());
        assert!(settings.tui.notification_method.is_none());
        assert!(settings.tui.notification_condition.is_none());
        assert!(settings.tui.terminal_title.is_none());
    }

    #[test]
    fn tui_fields_are_registered() {
        for key in [
            "tui.notifications",
            "tui.notification_method",
            "tui.notification_condition",
            "tui.terminal_title",
        ] {
            assert!(
                find_spec(key).is_some(),
                "{key} must be in FIELDS or the settings UI will not show it"
            );
        }
    }

    #[test]
    fn invalid_notification_method_is_dropped_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"tui":{"notification_method":"carrier-pigeon","notifications":"false"},
                "agent":{"max_turns":42}}"#,
        )
        .unwrap();

        let settings = load_from(&path);
        // 非法值被清成 None（回退默认），而不是让整份文件失败。
        assert_eq!(settings.tui.notification_method, None);
        // 同一份文件里的其它字段必须还在。
        assert_eq!(settings.tui.notifications.as_deref(), Some("false"));
        assert_eq!(settings.agent.max_turns, Some(42));
    }

    #[test]
    fn invalid_notification_condition_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"tui":{"notification_condition":"sometimes"}}"#).unwrap();
        assert_eq!(load_from(&path).tui.notification_condition, None);
    }

    #[test]
    fn invalid_notifications_flag_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"tui":{"notifications":"maybe"}}"#).unwrap();
        assert_eq!(load_from(&path).tui.notifications, None);
    }

    #[test]
    fn valid_notification_values_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"tui":{"notifications":"true","notification_method":"osc9","notification_condition":"always"}}"#,
        )
        .unwrap();
        let settings = load_from(&path);
        assert_eq!(settings.tui.notifications.as_deref(), Some("true"));
        assert_eq!(settings.tui.notification_method.as_deref(), Some("osc9"));
        assert_eq!(
            settings.tui.notification_condition.as_deref(),
            Some("always")
        );
    }

    #[test]
    fn invalid_terminal_title_flag_is_dropped_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"tui":{"terminal_title":"maybe"}}"#).unwrap();
        let settings = load_from(&path);
        assert_eq!(
            settings.tui.terminal_title, None,
            "an unknown value must fall back to the default, not abort"
        );
    }

    #[test]
    fn valid_terminal_title_values_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"tui":{"terminal_title":"false"}}"#).unwrap();
        let settings = load_from(&path);
        assert_eq!(settings.tui.terminal_title.as_deref(), Some("false"));
    }

    #[test]
    fn deleting_all_tui_keys_removes_the_empty_group() {
        // 写三个键再全部删掉，文件里不该留下 {"tui":{}} 这种空壳。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        write_to(
            &path,
            &serde_json::json!({
                "tui.notifications": "true",
                "tui.notification_method": "bel",
            }),
        )
        .unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"tui\""), "group must exist: {text}");

        write_to(
            &path,
            &serde_json::json!({
                "tui.notifications": null,
                "tui.notification_method": null,
            }),
        )
        .unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            value.get("tui").is_none(),
            "empty tui group must be pruned, got {text}"
        );
    }

    #[test]
    fn prevent_idle_sleep_defaults_to_enabled() {
        let settings = Settings::default();
        assert!(prevent_idle_sleep_enabled(&settings));
    }

    #[test]
    fn prevent_idle_sleep_honours_false() {
        let mut settings = Settings::default();
        settings.power.prevent_idle_sleep = Some("false".to_string());
        assert!(!prevent_idle_sleep_enabled(&settings));
    }

    /// 未知值在 `normalized` 里被清成 `None`，于是读取端按默认（开）处理。
    #[test]
    fn an_unknown_prevent_idle_sleep_falls_back_to_enabled() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"agent":{"prevent_idle_sleep":"yes"}}"#).unwrap();
        let settings = load_from(&path);
        assert_eq!(settings.power.prevent_idle_sleep, None);
        assert!(prevent_idle_sleep_enabled(&settings));
    }

    /// 空串等于未设置。
    #[test]
    fn an_empty_prevent_idle_sleep_is_unset() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"agent":{"prevent_idle_sleep":""}}"#).unwrap();
        let settings = load_from(&path);
        assert_eq!(settings.power.prevent_idle_sleep, None);
    }

    /// 整份 JSON 坏掉时 `load_from` 返回默认值，即开关回到「开」。
    ///
    /// 方向是刻意的：坏文件下**不能**让保活失效（那正是「夜里跑着跑着睡了」
    /// 的原始故障），所以兜底偏向「继续保活」。用户在设置页重新保存一次即可
    /// 修正文件。
    #[test]
    fn a_corrupt_settings_file_still_enables_prevention() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ this is not json").unwrap();
        let settings = load_from(&path);
        assert!(prevent_idle_sleep_enabled(&settings));
    }

    /// `"FALSE"` / `"False"` 也算关闭——大小写不敏感。
    /// 设置页写的是小写，但用户手改文件时不该因为大小写就悄悄打开。
    #[test]
    fn prevent_idle_sleep_is_case_insensitive() {
        for raw in ["false", "FALSE", "False"] {
            let mut settings = Settings::default();
            settings.power.prevent_idle_sleep = Some(raw.to_string());
            assert!(!prevent_idle_sleep_enabled(&settings), "{raw} must disable");
        }
    }

    #[test]
    fn power_windows_default_to_fifteen_and_five() {
        let (grace, remote) = power_windows_minutes(&Settings::default());
        assert_eq!(grace, POWER_IDLE_GRACE_MINUTES_DEFAULT);
        assert_eq!(remote, POWER_REMOTE_TOUCH_MINUTES_DEFAULT);
        assert_eq!((grace, remote), (15, 5));
    }

    /// 两个值各自合法但倒挂（宽限 5、远端 30）→ 两个都回默认。
    ///
    /// 只清远端会留下「宽限 5 单独生效」，用户看到的仍是自己设的 5 分钟，
    /// 而文件里那对矛盾值会一直在，每次启动 warn 一次。两个一起回默认，
    /// 行为单调且可解释。
    #[test]
    fn power_windows_inverted_pair_falls_back_to_both_defaults() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"power":{"idle_grace_minutes":5,"remote_touch_minutes":30}}"#,
        )
        .unwrap();
        let (grace, remote) = power_windows_minutes(&load_from(&path));
        assert_eq!(grace, POWER_IDLE_GRACE_MINUTES_DEFAULT);
        assert_eq!(remote, POWER_REMOTE_TOUCH_MINUTES_DEFAULT);
    }

    /// 相等是合法的：远端窗口在宽限到期的同一刻失效，语义自洽。
    #[test]
    fn power_windows_allow_equal_values() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"power":{"idle_grace_minutes":10,"remote_touch_minutes":10}}"#,
        )
        .unwrap();
        let (grace, remote) = power_windows_minutes(&load_from(&path));
        assert_eq!((grace, remote), (10, 10));
    }

    #[test]
    fn power_windows_read_through_from_a_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"power":{"idle_grace_minutes":45,"remote_touch_minutes":20}}"#,
        )
        .unwrap();
        let (grace, remote) = power_windows_minutes(&load_from(&path));
        assert_eq!((grace, remote), (45, 20));
    }

    #[test]
    fn migrate_moves_the_legacy_key_into_power() {
        let mut value = serde_json::json!({"agent":{"prevent_idle_sleep":"false"}});
        migrate_legacy_keys(&mut value);
        assert_eq!(value["power"]["prevent_idle_sleep"], "false");
        // 旧键必须被删掉，否则幂等性靠的是「新键已存在」这个间接条件。
        assert!(
            value["agent"].get("prevent_idle_sleep").is_none(),
            "the legacy key must be removed, got {value}"
        );
        // agent 变空壳则整组删掉，不留 {"agent":{}} 噪音。
        assert!(
            value.get("agent").is_none(),
            "an emptied agent group must be pruned, got {value}"
        );
    }

    #[test]
    fn migrate_keeps_an_explicit_power_key() {
        let mut value = serde_json::json!({
            "agent": {"prevent_idle_sleep": "false"},
            "power": {"prevent_idle_sleep": "true"}
        });
        migrate_legacy_keys(&mut value);
        // 新键优先：不能被旧的 false 覆盖。
        assert_eq!(value["power"]["prevent_idle_sleep"], "true");
    }

    #[test]
    fn migrate_twice_is_a_no_op() {
        let mut value = serde_json::json!({"agent":{"prevent_idle_sleep":"false"}});
        migrate_legacy_keys(&mut value);
        let once = value.clone();
        migrate_legacy_keys(&mut value);
        assert_eq!(value, once, "migration must be idempotent");
    }

    fn write_json(dir: &tempfile::TempDir, body: &str) -> std::path::PathBuf {
        let path = dir.path().join("settings.json");
        std::fs::write(&path, body).unwrap();
        path
    }

    /// 造真实旧格式文件，走完整的「读 → 解析 → 迁移 → 反序列化 → normalized」。
    #[test]
    fn migrate_the_old_agent_key_into_the_power_group() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_json(&dir, r#"{"agent":{"prevent_idle_sleep":"false"}}"#);
        let settings = load_from(&path);
        assert_eq!(settings.power.prevent_idle_sleep.as_deref(), Some("false"));
        assert!(!prevent_idle_sleep_enabled(&settings));
    }

    #[test]
    fn migrate_twice_on_disk_is_stable() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_json(&dir, r#"{"agent":{"prevent_idle_sleep":"false"}}"#);
        let first = load_from(&path);
        let second = load_from(&path);
        assert_eq!(first, second);
        assert_eq!(first.power.prevent_idle_sleep.as_deref(), Some("false"));
    }

    /// 两个键都在且冲突时，`power` 的值生效。
    #[test]
    fn migrate_keeps_an_explicit_power_key_on_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_json(
            &dir,
            r#"{"agent":{"prevent_idle_sleep":"false"},"power":{"prevent_idle_sleep":"true"}}"#,
        );
        let settings = load_from(&path);
        assert_eq!(settings.power.prevent_idle_sleep.as_deref(), Some("true"));
        assert!(prevent_idle_sleep_enabled(&settings));
    }

    /// 写入被拒时文件必须**逐字节不变**。
    /// 不断言 mtime：同一秒内两次写入的 mtime 可能一样，APFS 的粗粒度
    /// 时间戳会让这条断言假通过。字节比对才是「零写入」的真正判据。
    #[test]
    fn power_windows_reject_a_remote_window_longer_than_the_grace() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_json(
            &dir,
            r#"{"power":{"idle_grace_minutes":5,"remote_touch_minutes":5}}"#,
        );
        let before = std::fs::read(&path).unwrap();

        // 只 patch 宽限（5 → 60 会合法；这里相反：把宽限压到 2，远端 5 就倒挂了）。
        //
        // 统一入口对完整候选做严格文档校验，跨字段错误因此报成
        // `InvalidDocument`（点名远端窗口），而不是单字段的 `InvalidSetting`：
        // 倒挂不是某个字段自身越界，而是两个字段合起来非法。
        let patch = serde_json::json!({"power.idle_grace_minutes": 2});
        let error = write_to(&path, &patch).unwrap_err();
        match error {
            SettingsError::InvalidDocument { keys } => {
                assert_eq!(keys, vec!["power.remote_touch_minutes".to_string()]);
            }
            other => panic!("expected InvalidDocument, got {other:?}"),
        }

        let after = std::fs::read(&path).unwrap();
        assert_eq!(after, before, "a rejected write must not touch the file");
    }

    /// 一次无关写入会把旧别名规范化到新键——值不丢，旧键不残留。
    ///
    /// 统一入口写的是 `validate_document` 的规范原文，所以「只改别的字段」也会
    /// 顺手把 `agent.prevent_idle_sleep` 搬到 `power.prevent_idle_sleep`。这是
    /// 有意的收紧：旧键留着会让清空新键时旧值复活（见 store 的回归用例）。
    #[test]
    fn an_unrelated_write_normalises_the_legacy_alias() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_json(&dir, r#"{"agent":{"prevent_idle_sleep":"false"}}"#);
        write_to(&path, &serde_json::json!({"power.idle_grace_minutes": 30})).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["power"]["prevent_idle_sleep"], "false");
        assert_eq!(value["power"]["idle_grace_minutes"], 30);
        assert!(
            value.get("agent").is_none(),
            "the emptied legacy group must be pruned, got {text}"
        );
        // 迁移后的语义没有丢：开关仍是关。
        assert!(!prevent_idle_sleep_enabled(&load_from(&path)));
    }

    /// 迁移结果可重放：把迁好的 Settings 整份写回，再读一次必须相等。
    /// 若迁移只在内存搬、而值本身落不进新键，第二次读会退回默认（开）。
    #[test]
    fn migrate_value_survives_a_fresh_write() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_json(&dir, r#"{"agent":{"prevent_idle_sleep":"false"}}"#);
        let first = load_from(&path);
        assert_eq!(first.power.prevent_idle_sleep.as_deref(), Some("false"));

        std::fs::write(&path, serde_json::to_string(&first).unwrap()).unwrap();
        let second = load_from(&path);
        assert_eq!(first, second, "a migrated value must survive a rewrite");
        assert_eq!(second.power.prevent_idle_sleep.as_deref(), Some("false"));
    }

    /// `clamp!` 是逐字段列举的，新增字段漏了它不会报错、越界值会一路进
    /// 策略层。这条测试是那两个 `clamp!` 的唯一问责令。
    ///
    /// 它必须放在本 Task 而不是 Task 3：`within` 靠 `find_spec` 取 min/max，
    /// `FIELDS` 里没有 `power.*` 时 `within` 返回 true、`clamp!` 清不掉任何值。
    #[test]
    fn power_windows_out_of_range_fall_back_to_defaults() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");

        // 下限：0 被清成 None。
        std::fs::write(&path, r#"{"power":{"idle_grace_minutes":0}}"#).unwrap();
        let (grace, _) = power_windows_minutes(&load_from(&path));
        assert_eq!(
            grace, POWER_IDLE_GRACE_MINUTES_DEFAULT,
            "0 must be clamped away, not passed through"
        );

        // 上限：121 > 120 被清成 None。
        std::fs::write(&path, r#"{"power":{"idle_grace_minutes":121}}"#).unwrap();
        let (grace, _) = power_windows_minutes(&load_from(&path));
        assert_eq!(grace, POWER_IDLE_GRACE_MINUTES_DEFAULT);

        // 远端窗口上限 60。
        std::fs::write(&path, r#"{"power":{"remote_touch_minutes":61}}"#).unwrap();
        let (_, remote) = power_windows_minutes(&load_from(&path));
        assert_eq!(remote, POWER_REMOTE_TOUCH_MINUTES_DEFAULT);
    }

    /// 文件里已有一对倒挂的手改值（宽限 5、远端 30）时，写**无关**字段也被拒：
    /// 统一入口不允许把未修复的非法候选保存成成功，但错误点名要修的键，用户
    /// 因此能一次修好，而不是被锁在文件外面。
    #[test]
    fn an_unrelated_write_is_rejected_until_the_inverted_pair_is_repaired() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_json(
            &dir,
            r#"{"power":{"idle_grace_minutes":5,"remote_touch_minutes":30}}"#,
        );
        let before = std::fs::read(&path).unwrap();

        let error = write_to(&path, &serde_json::json!({"agent.max_turns": 123})).unwrap_err();
        assert!(
            matches!(&error, SettingsError::InvalidDocument { keys } if keys == &vec!["power.remote_touch_minutes".to_string()]),
            "the unrepaired candidate must be rejected with the key to fix, got {error:?}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "a rejected write must not touch the file"
        );

        // 同一次 patch 里把这对窗口一起修好即可落盘——用户不会被锁在文件外面。
        write_to(
            &path,
            &serde_json::json!({
                "agent.max_turns": 123,
                "power.idle_grace_minutes": 30,
                "power.remote_touch_minutes": 5,
            }),
        )
        .unwrap();
        let settings = load_from(&path);
        assert_eq!(settings.agent.max_turns, Some(123));
        assert_eq!(
            (
                settings.power.idle_grace_minutes,
                settings.power.remote_touch_minutes
            ),
            (Some(30), Some(5))
        );
    }

    /// 只把宽限压小（远端窗口保持不变）造成的倒挂同样被拒，且零写入。
    #[test]
    fn touching_an_inverted_pair_is_still_rejected() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_json(
            &dir,
            r#"{"power":{"idle_grace_minutes":5,"remote_touch_minutes":30}}"#,
        );
        let error =
            write_to(&path, &serde_json::json!({"power.idle_grace_minutes": 2})).unwrap_err();
        assert!(
            matches!(
                &error,
                SettingsError::InvalidDocument { keys }
                    if keys == &vec!["power.remote_touch_minutes".to_string()]
            ),
            "touching the inverted pair must be rejected, got {error:?}"
        );
    }
}

#[cfg(test)]
mod vision_settings_tests {
    use super::*;

    fn temp_path() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        (dir, path)
    }

    /// 读 / 写都必须能往返两个字段，且写出来的形状是嵌套分组。
    #[test]
    fn vision_fields_round_trip_through_write_and_load() {
        let (_dir, path) = temp_path();
        write_to(
            &path,
            &serde_json::json!({
                "vision.max_history_images": 12,
                "vision.max_image_dimension": 1024,
            }),
        )
        .unwrap();

        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            raw["vision"],
            serde_json::json!({"max_history_images": 12, "max_image_dimension": 1024}),
            "writes must nest under the `vision` group"
        );

        let settings = load_from(&path);
        assert_eq!(settings.vision.max_history_images, Some(12));
        assert_eq!(settings.vision.max_image_dimension, Some(1024));
    }

    /// 越界值在写入侧整批拒绝，且文件不发生任何变化。
    #[test]
    fn vision_fields_reject_out_of_range_values() {
        let cases = [
            ("vision.max_history_images", 0u64),
            ("vision.max_history_images", 1001),
            ("vision.max_image_dimension", 255),
            ("vision.max_image_dimension", 6001),
        ];
        for (key, value) in cases {
            let (_dir, path) = temp_path();
            let error = write_to(&path, &serde_json::json!({ key: value })).unwrap_err();
            let rendered = error.to_string();
            assert!(
                rendered.contains(key),
                "{key}={value} must be rejected with the key in the message, got {rendered}"
            );
            assert!(
                !path.exists(),
                "{key}={value}: a rejected write must not create the file"
            );
        }
    }

    /// 边界值可写：1 / 1000 / 256 / 6000。
    #[test]
    fn vision_fields_accept_their_boundaries() {
        let (_dir, path) = temp_path();
        write_to(
            &path,
            &serde_json::json!({
                "vision.max_history_images": 1000,
                "vision.max_image_dimension": 256,
            }),
        )
        .unwrap();
        let settings = load_from(&path);
        assert_eq!(settings.vision.max_history_images, Some(1000));
        assert_eq!(settings.vision.max_image_dimension, Some(256));

        write_to(
            &path,
            &serde_json::json!({
                "vision.max_history_images": 1,
                "vision.max_image_dimension": 6000,
            }),
        )
        .unwrap();
        let settings = load_from(&path);
        assert_eq!(settings.vision.max_history_images, Some(1));
        assert_eq!(settings.vision.max_image_dimension, Some(6000));
    }

    /// 写 `null` 即删键，读回来是「未设置」——恢复默认靠删键而不是写默认值。
    #[test]
    fn clearing_vision_fields_restores_the_unset_default() {
        let (_dir, path) = temp_path();
        write_to(
            &path,
            &serde_json::json!({
                "vision.max_history_images": 5,
                "vision.max_image_dimension": 512,
            }),
        )
        .unwrap();
        write_to(
            &path,
            &serde_json::json!({
                "vision.max_history_images": serde_json::Value::Null,
                "vision.max_image_dimension": serde_json::Value::Null,
            }),
        )
        .unwrap();

        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            raw.get("vision").is_none(),
            "an emptied group must be removed entirely, got {raw}"
        );
        assert_eq!(load_from(&path), Settings::default());
    }

    /// 一个越界字段只清掉它自己，另一个合法字段照常生效。
    #[test]
    fn an_out_of_range_vision_value_does_not_discard_the_whole_file() {
        let (_dir, path) = temp_path();
        std::fs::write(
            &path,
            r#"{"vision":{"max_history_images":0,"max_image_dimension":1024}}"#,
        )
        .unwrap();
        let settings = load_from(&path);
        assert_eq!(
            settings.vision.max_history_images, None,
            "an out-of-range history cap falls back to `None`"
        );
        assert_eq!(
            settings.vision.max_image_dimension,
            Some(1024),
            "the sibling valid field must survive"
        );
    }

    /// `normalized()` 对越界值清零（宽容加载降级到默认，而不是报错）。
    #[test]
    fn normalized_clears_out_of_range_vision_values() {
        let mut settings = Settings::default();
        settings.vision.max_history_images = Some(5000);
        settings.vision.max_image_dimension = Some(10);
        let normalized = settings.normalized();
        assert_eq!(normalized.vision.max_history_images, None);
        assert_eq!(normalized.vision.max_image_dimension, None);

        let mut settings = Settings::default();
        settings.vision.max_history_images = Some(500);
        settings.vision.max_image_dimension = Some(2048);
        assert_eq!(settings.clone().normalized(), settings);
    }

    /// 非对象的分组整组拒绝，并点名分组——不是静默回默认。
    #[test]
    fn a_non_object_vision_group_is_rejected_by_document_validation() {
        let error = crate::settings::document::validate_document(serde_json::json!({"vision": 5}))
            .unwrap_err();
        assert!(
            error.to_string().contains("vision"),
            "the error must name the broken group, got {error}"
        );
    }

    /// `field_value` 必须覆盖 `FIELDS` 里的每一个键，且不把「未设置」折成默认值。
    ///
    /// 这是 `web/api.rs` 与 `app-server/settings_rpc.rs` 两处投影的唯一真源：
    /// 漏一个键会让设置页静默读到 `null`，多出来的键则说明真源与 `FIELDS` 漂移。
    #[test]
    fn field_value_covers_every_field_in_fields() {
        let unset = Settings::default();
        for spec in FIELDS {
            assert!(
                unset.field_value(spec.key).is_none(),
                "unset field {} must project to None, not a default",
                spec.key
            );
        }

        let mut all = Settings::default();
        all.agent.max_turns = Some(5000);
        all.agent.max_direct_children = Some(8);
        all.agent.max_resident_subagents = Some(64);
        all.agent.system_prompt = Some("you are helpful".to_string());
        all.agent.skills_catalog_budget = Some(8192);
        all.compact.ratio = Some(80);
        all.compact.max_context_length = Some(100_000);
        all.compact.user_budget_tokens = Some(20_000);
        all.compact.tool_budget_tokens = Some(12_000);
        all.startup.sandbox = Some("workspace-write".to_string());
        all.tui.notifications = Some("true".to_string());
        all.tui.terminal_title = Some("false".to_string());
        all.tui.notification_method = Some("osc9".to_string());
        all.tui.notification_condition = Some("unfocused".to_string());
        all.power.prevent_idle_sleep = Some("true".to_string());
        all.power.idle_grace_minutes = Some(15);
        all.power.remote_touch_minutes = Some(5);
        all.vision.max_history_images = Some(100);
        all.vision.max_image_dimension = Some(2048);

        for spec in FIELDS {
            assert!(
                all.field_value(spec.key).is_some(),
                "every field in FIELDS must project: {} is missing",
                spec.key
            );
        }
        assert!(
            all.field_value("unknown.key").is_none(),
            "an unknown key must project to None"
        );
    }

    /// 四个 subagent 超时键都是可选的：缺失时是空/未设置，出现时按 snake_case 解析。
    #[test]
    fn subagent_timeout_policy_settings_fields_deserialize_with_and_without_values() {
        let legacy: Settings = serde_json::from_str(r#"{"agent":{"max_turns":1234}}"#).unwrap();
        assert_eq!(legacy.agent.subagent_max_wall_time_secs, None);
        assert_eq!(legacy.agent.subagent_wind_down_secs, None);
        assert!(legacy.agent.subagent_max_wall_time_by_mode.is_empty());
        assert!(legacy.agent.subagent_max_wall_time_by_role.is_empty());

        let configured: Settings = serde_json::from_str(
            r#"{"agent":{
                "subagent_max_wall_time_secs":5400,
                "subagent_wind_down_secs":120,
                "subagent_max_wall_time_by_mode":{"coding":7200,"read_only":600},
                "subagent_max_wall_time_by_role":{"coding":9000,"explore":300}
            }}"#,
        )
        .unwrap();
        assert_eq!(configured.agent.subagent_max_wall_time_secs, Some(5_400));
        assert_eq!(configured.agent.subagent_wind_down_secs, Some(120));
        assert_eq!(
            configured
                .agent
                .subagent_max_wall_time_by_mode
                .get(&yi_agent_core::ChildWriteMode::Coding),
            Some(&7_200)
        );
        assert_eq!(
            configured
                .agent
                .subagent_max_wall_time_by_mode
                .get(&yi_agent_core::ChildWriteMode::ReadOnly),
            Some(&600)
        );
        assert_eq!(
            configured
                .agent
                .subagent_max_wall_time_by_role
                .get(&yi_agent_core::SubagentRole::Coding),
            Some(&9_000)
        );
        assert_eq!(
            configured
                .agent
                .subagent_max_wall_time_by_role
                .get(&yi_agent_core::SubagentRole::Explore),
            Some(&300)
        );
        // 坏值只丢该字段，不让整份 settings 回默认。
        let bad: Settings = serde_json::from_str(
            r#"{"agent":{"subagent_max_wall_time_secs":"soon","subagent_wind_down_secs":120}}"#,
        )
        .unwrap();
        assert_eq!(bad.agent.subagent_max_wall_time_secs, None);
        assert_eq!(bad.agent.subagent_wind_down_secs, Some(120));
    }

    /// 两张覆盖表里手改错的键/值只丢坏项：有效项与其它 `AgentSettings`
    /// 字段照常保留，绝不让整份 settings 回默认。
    #[test]
    fn subagent_timeout_map_fields_tolerate_malformed_entries() {
        let parsed: Settings = serde_json::from_str(
            r#"{"agent":{
                "max_turns":1234,
                "subagent_max_wall_time_by_mode":{
                    "coding":7200,
                    "read-only":600,
                    "read_only":"600",
                    "ghost":-1
                },
                "subagent_max_wall_time_by_role":{
                    "coding":9000,
                    "ghost":600,
                    "explore":-1
                }
            }}"#,
        )
        .unwrap();
        assert_eq!(parsed.agent.max_turns, Some(1_234));
        assert_eq!(
            parsed.agent.subagent_max_wall_time_by_mode,
            BTreeMap::from([(yi_agent_core::ChildWriteMode::Coding, 7_200)])
        );
        assert_eq!(
            parsed.agent.subagent_max_wall_time_by_role,
            BTreeMap::from([(yi_agent_core::SubagentRole::Coding, 9_000)])
        );

        // 非对象 / null 按空表处理，不应报错。
        let odd: Settings = serde_json::from_str(
            r#"{"agent":{
                "max_turns":1234,
                "subagent_max_wall_time_by_mode":null,
                "subagent_max_wall_time_by_role":"oops"
            }}"#,
        )
        .unwrap();
        assert_eq!(odd.agent.max_turns, Some(1_234));
        assert!(odd.agent.subagent_max_wall_time_by_mode.is_empty());
        assert!(odd.agent.subagent_max_wall_time_by_role.is_empty());
    }

    /// 带坏项的覆盖表不再让严格文档校验报 `Corrupt`：无关的设置保存不被挡住。
    #[test]
    fn validate_document_tolerates_malformed_subagent_timeout_map_entries() {
        let raw = serde_json::json!({
            "agent": {
                "max_turns": 1234,
                "subagent_max_wall_time_by_mode": {"coding": 7200, "read-only": 600, "ghost": -1},
                "subagent_max_wall_time_by_role": {"coding": 9000, "explore": "600"}
            }
        });
        let validated = document::validate_document(raw)
            .expect("malformed map entries must not turn the document Corrupt");
        assert_eq!(validated.settings.agent.max_turns, Some(1_234));
        assert_eq!(
            validated
                .settings
                .agent
                .subagent_max_wall_time_by_mode
                .get(&yi_agent_core::ChildWriteMode::Coding),
            Some(&7_200)
        );
        assert_eq!(
            validated
                .settings
                .agent
                .subagent_max_wall_time_by_role
                .get(&yi_agent_core::SubagentRole::Coding),
            Some(&9_000)
        );
    }
}
