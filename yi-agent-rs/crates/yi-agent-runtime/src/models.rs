//! 机器级模型清单：`~/.yi-agent/models.json`。
//!
//! 每条模型自带 provider 格式 / api_url / api key，密钥跟随 url 走。该文件是
//! **机器级全局**的（与 `~/.yi-agent/.env` 同目录），跨项目、跨重启共享。
//! 未配置时为空清单，调用方回退 `.env`/cfg，行为与今天一致。
//!
//! 落盘约定与 `yi-agent-app-server/src/settings_store.rs` 一致：读-改-写、
//! 临时名逐次唯一、`rename` 原子替换；文件含密钥，权限收紧为 `0600`。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use yi_agent_core::ApiStyle;
use yi_agent_core::subagent::SubagentRole;

use crate::config::RuntimeConfig;

/// 旧版 openai 默认值（不含版本段）。仅这一精确值会被迁移，自定义地址不动。
const LEGACY_OPENAI_BASE_URL: &str = "https://api.openai.com";
/// 新版 openai 默认值：含版本段的 API 根（对齐 OpenAI 官方 SDK 约定）。
const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
/// ChatGPT 订阅（`openai_chatgpt`）的默认 Base URL：Codex 后端的 Responses 根。
///
/// 条目里 `api_url` 留空时补它（见 [`normalize_chatgpt_api_url`]），与
/// `onboarding::ModelSettings::with_default_url` 的默认地址同源。
pub const OPENAI_CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";

/// 加载期精确迁移：把「恰为旧默认值的 openai 条目」改写为含 `/v1` 的新默认值。
///
/// 只认一对一映射（旧默认值 → 新默认值），不做任何启发式猜测；自定义地址
/// （如网关根 `https://llmapi.horizon.auto`）一律不动，由设置页提示用户自查。
fn migrate_openai_api_url(entry: &mut ModelEntry) {
    if entry.provider == ModelProvider::Openai
        && entry.api_url.trim_end_matches('/') == LEGACY_OPENAI_BASE_URL
    {
        entry.api_url = OPENAI_BASE_URL.to_string();
    }
}

/// ChatGPT 订阅条目留空 `api_url` 时补默认地址。
///
/// 该 provider 走 OAuth（没有 API Key），用户只需选一个模型名；空 `api_url`
/// 若按 openai/anthropic 的口径丢弃整条，就会重现「设置页保存了却读不回来」。
/// 非空的自定义地址一律不动。
fn normalize_chatgpt_api_url(entry: &mut ModelEntry) {
    if entry.provider == ModelProvider::OpenaiChatgpt && entry.api_url.trim().is_empty() {
        entry.api_url = OPENAI_CHATGPT_BASE_URL.to_string();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelProvider {
    Anthropic,
    Openai,
    /// ChatGPT 订阅（OAuth 登录，非 API Key）。`models.json` 里是 `openai_chatgpt`。
    #[serde(rename = "openai_chatgpt")]
    OpenaiChatgpt,
}

impl ModelProvider {
    pub fn as_str(&self) -> &'static str {
        match self {
            ModelProvider::Anthropic => "anthropic",
            ModelProvider::Openai => "openai",
            ModelProvider::OpenaiChatgpt => "openai_chatgpt",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "anthropic" => Some(ModelProvider::Anthropic),
            "openai" => Some(ModelProvider::Openai),
            "openai_chatgpt" => Some(ModelProvider::OpenaiChatgpt),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelEntry {
    pub name: String,
    #[serde(deserialize_with = "de_provider")]
    pub provider: ModelProvider,
    pub api_url: String,
    pub model: String,
    #[serde(default)]
    pub api_key: String,
    /// `auto`（默认）| `responses` | `chat`；未知值按 `auto` 处理。
    /// 非字符串值按「未设置」处理，不让整条被跳过（见 `de_optional_string`）。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub api_style: Option<String>,
    /// 七档之一；`None` = 不发该字段。
    /// 非字符串值按「未设置」处理，不让整条被跳过（见 `de_optional_string`）。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub reasoning_effort: Option<String>,
    /// 各通道的 effort 探测结果；`None` = 从未探测。坏值按「未探测」处理。
    #[serde(default, deserialize_with = "de_optional_capabilities")]
    pub reasoning_capabilities: Option<ReasoningCapabilities>,
    /// 该条目的上下文窗口（tokens）；`None` = 沿用 cfg 的既有阈值。
    #[serde(default)]
    pub context_length: Option<u32>,
    /// 可选单轮生成 token 上限（`models.json` 按模型配置）；`None` = 不向服务端发送 `max_tokens` 字段。
    #[serde(
        default,
        deserialize_with = "de_optional_u32",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_tokens: Option<u32>,
    /// 单请求图片张数上限的探测结果；`None` = 从未探测（行为与探测上线前一致）。
    ///
    /// 两条宽容语义：整个 `limits` 不是对象 → 按「未探测」处理；对象内部某个
    /// 字段类型写错 → 只降级该字段。两种情形都**不会**让整条模型被跳过
    /// （见 `de_optional_limits` / `de_optional_u32` / `de_u64_lossy` /
    /// `de_optional_string`）。
    #[serde(default, deserialize_with = "de_optional_limits")]
    pub limits: Option<ModelLimits>,
}

/// 七档白名单，顺序即 UI 顺序（与 `desktop/src/lib/modelPicker.ts` 的
/// `REASONING_EFFORTS` 逐字一致）。
pub const REASONING_TIERS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// 某条目在某条通道上的 effort 探测结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelCapability {
    /// 探测为支持的档位，按 [`REASONING_TIERS`] 顺序、已去重。
    #[serde(default, deserialize_with = "de_supported_tiers")]
    pub supported: Vec<String>,
    /// 探测完成时间（Unix 秒）。坏值读作 0。
    #[serde(default, deserialize_with = "de_u64_lossy")]
    pub probed_at: u64,
    /// 非空 = 该通道探测未能完成（鉴权/网络/网关异常），`supported` 不可信。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub error: Option<String>,
}

/// 三条通道各一份结果。未探测的通道为 `None`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningCapabilities {
    #[serde(default, deserialize_with = "de_optional_capability")]
    pub chat: Option<ChannelCapability>,
    #[serde(default, deserialize_with = "de_optional_capability")]
    pub responses: Option<ChannelCapability>,
    #[serde(default, deserialize_with = "de_optional_capability")]
    pub anthropic: Option<ChannelCapability>,
}

impl ReasoningCapabilities {
    /// 通道键（`chat` / `responses` / `anthropic`）对应的槽位。
    pub fn channel_mut(&mut self, channel: &str) -> Option<&mut Option<ChannelCapability>> {
        match channel {
            "chat" => Some(&mut self.chat),
            "responses" => Some(&mut self.responses),
            "anthropic" => Some(&mut self.anthropic),
            _ => None,
        }
    }

    pub fn get(&self, channel: &str) -> Option<&ChannelCapability> {
        match channel {
            "chat" => self.chat.as_ref(),
            "responses" => self.responses.as_ref(),
            "anthropic" => self.anthropic.as_ref(),
            _ => None,
        }
    }

    /// 是否存在任一「可信」结果（有记录且 `error` 为空）。
    pub fn has_trustworthy(&self) -> bool {
        [&self.chat, &self.responses, &self.anthropic]
            .into_iter()
            .flatten()
            .any(|c| c.error.is_none())
    }
}

/// 单请求图片张数上限的探测结论。
///
/// 与 effort 能力不同，这是**模型**属性而非通道属性，故只存一份。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLimits {
    /// 探测得出的上限；`None` = 本轮探测没得出结论（见 `error`）。
    /// 非数字值读作 `None`（只降级该字段，不让整条模型被跳过）。
    #[serde(
        default,
        deserialize_with = "de_optional_u32",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_images: Option<u32>,
    /// 探测完成时间（Unix 秒）。坏值读作 0。
    #[serde(default, deserialize_with = "de_u64_lossy")]
    pub probed_at: u64,
    /// 非空 = 该轮探测未能完成（鉴权/网络/无法归因），`max_images` 不可信。
    #[serde(default, deserialize_with = "de_optional_string")]
    pub error: Option<String>,
}

/// 条目实际会走的通道键：`chat` / `responses` / `anthropic`。
///
/// `auto` 必须选一条：`OpenaiProvider` 运行期先试 `/responses`、缺失才回退
/// chat，故能力也按同一优先级取——两条都有可信记录时以 `responses` 为准，只有
/// chat 可信时才落到 chat。这个函数与 [`supported_efforts`] 必须同源，否则
/// 「UI 展示的档位」和「运行期校验的档位」会来自不同通道。
pub fn effective_channel(entry: &ModelEntry) -> &'static str {
    match entry.provider {
        ModelProvider::Anthropic => "anthropic",
        // ChatGPT 订阅只走 Responses 通道（没有 chat 通道），能力与探测都记在
        // `responses` 槽位上。
        ModelProvider::OpenaiChatgpt => "responses",
        ModelProvider::Openai => match entry.api_style.as_deref() {
            Some("chat") => "chat",
            Some("responses") => "responses",
            _ => {
                let caps = entry.reasoning_capabilities.as_ref();
                let trustworthy =
                    |c: &Option<ChannelCapability>| c.as_ref().is_some_and(|c| c.error.is_none());
                match caps {
                    Some(c) if trustworthy(&c.chat) && !trustworthy(&c.responses) => "chat",
                    _ => "responses",
                }
            }
        },
    }
}

/// 该条目在**生效通道**上被证实可用的档位；`None` = 能力未知。
///
/// 「未知」与「空集」是两件事：前者表示没探测过（或探测出错），调用方应保持
/// 宽松（平铺七档、运行期靠剥离重投兜底）；后者表示探测明确得出结论——七档
/// 全被拒。把两者混为一谈会让「探测失败的模型」在 UI 上一个档位都没有。
pub fn supported_efforts(entry: &ModelEntry) -> Option<Vec<String>> {
    let caps = entry.reasoning_capabilities.as_ref()?;
    let cap = caps.get(effective_channel(entry))?;
    if cap.error.is_some() {
        // 这一轮没结论（鉴权失败、超时、基线被拒）：按未知处理，不要谎报
        // 「零个档位可用」。
        return None;
    }
    Some(cap.supported.clone())
}

/// 某档位是否可以发给该模型。能力未知时恒为 `true`（保持探测功能上线前的
/// 行为：靠「被拒剥离重投」兜底）。
pub fn effort_is_allowed(entry: &ModelEntry, effort: &str) -> bool {
    supported_efforts(entry)
        .map(|list| list.iter().any(|s| s == effort))
        .unwrap_or(true)
}

/// 只保留白名单内的档位，并按白名单顺序排序去重。坏值读作空表。
fn de_supported_tiers<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(items) = value.and_then(|v| v.as_array().cloned()) else {
        return Ok(Vec::new());
    };
    let mut kept: Vec<String> = items
        .iter()
        .filter_map(|v| v.as_str())
        .filter(|s| REASONING_TIERS.contains(s))
        .map(str::to_string)
        .collect();
    kept.sort_by_key(|s| {
        REASONING_TIERS
            .iter()
            .position(|t| t == s)
            .unwrap_or(usize::MAX)
    });
    kept.dedup();
    Ok(kept)
}

/// 非对象 / `null` → `None`；对象 → `Some(ChannelCapability)`。
fn de_optional_capability<'de, D>(deserializer: D) -> Result<Option<ChannelCapability>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        Some(serde_json::Value::Object(_)) => serde_json::from_value(value.unwrap())
            .map(Some)
            .map_err(serde::de::Error::custom),
        _ => Ok(None),
    }
}

/// 非数字 → 0。
fn de_u64_lossy<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|v| v.as_u64()).unwrap_or(0))
}

/// 非数字 / 负数 / 超出 `u32` → `None`。
///
/// 与 `de_u64_lossy` 同一条宽容口径：`limits` 对象内部某个字段类型写错，
/// 只让**这个字段**降级，绝不把整条模型判为非法跳过——否则一个手写的
/// `"max_images": "10"` 就会让清单里唯一那条模型消失。
fn de_optional_u32<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok()))
}

/// 非对象 / `null` → `None`；对象 → `Some(ReasoningCapabilities)`。
fn de_optional_capabilities<'de, D>(
    deserializer: D,
) -> Result<Option<ReasoningCapabilities>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        Some(serde_json::Value::Object(_)) => serde_json::from_value(value.unwrap())
            .map(Some)
            .map_err(serde::de::Error::custom),
        _ => Ok(None),
    }
}

/// 反序列化时把非字符串值当作「未设置」（None），避免一个手写值让整条被跳过。
/// 缺失 / `null` / 任意非字符串 → `None`；字符串 → `Some(s)`（不在读路径校验档位）。
fn de_optional_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|v| v.as_str().map(str::to_string)))
}

/// 非对象 / `null` → `None`；对象 → `Some(ModelLimits)`。
fn de_optional_limits<'de, D>(deserializer: D) -> Result<Option<ModelLimits>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        Some(serde_json::Value::Object(_)) => serde_json::from_value(value.unwrap())
            .map(Some)
            .map_err(serde::de::Error::custom),
        _ => Ok(None),
    }
}

/// 反序列化时把非法 provider 变成错误，让整条被跳过（见 `load_catalog_from` 的逐条过滤）。
fn de_provider<'de, D>(deserializer: D) -> Result<ModelProvider, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    ModelProvider::parse(&s).ok_or_else(|| serde::de::Error::custom("unknown provider"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalog {
    #[serde(default)]
    pub models: Vec<ModelEntry>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub subagent_model: Option<String>,
    /// 按角色覆盖子代理模型：`{"explore": "fast", ...}`。
    ///
    /// 这是**路由**而非能力开关：`mode` / 提示词 / 工具集完全不受它影响。
    /// 空 map 不写出，老版 `models.json` 的形状逐字节不变。
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "deserialize_subagent_role_models"
    )]
    pub subagent_role_models: BTreeMap<SubagentRole, String>,
}

/// 角色 → 模型名的容错读取：非法项只丢弃自己，绝不让整份清单失效。
///
/// - 非对象（含 `null`）→ 空 map；
/// - key 不是 [`SubagentRole`] 的五档之一 → 丢弃并 warn；
/// - value 非字符串 / trim 后为空 → 丢弃并 warn。
///
/// 与 `models` 的「逐条过滤」同一口径：一次手写错误不该让用户的整份配置读不出来。
fn role_models_from_value(
    value: Option<&serde_json::Value>,
    // `&dyn Display` rather than `&str`: the disk path passes `path.display()`,
    // which is zero-cost, so a watcher refresh does not allocate a path string
    // just to carry a log field.
    source: &dyn std::fmt::Display,
) -> BTreeMap<SubagentRole, String> {
    let Some(value) = value else {
        return BTreeMap::new();
    };
    let Some(object) = value.as_object() else {
        tracing::warn!(source = %source, "subagent_role_models is not an object; ignoring it");
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (key, raw) in object {
        let Some(role) = SubagentRole::parse(key) else {
            tracing::warn!(source = %source, role = %key, "unknown subagent role; ignoring it");
            continue;
        };
        let Some(name) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            tracing::warn!(
                source = %source,
                role = %key,
                "subagent role model is not a non-empty string; ignoring it"
            );
            continue;
        };
        out.insert(role, name.to_string());
    }
    out
}

fn deserialize_subagent_role_models<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<SubagentRole, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(role_models_from_value(
        value.as_ref(),
        &"models.json subagent_role_models",
    ))
}

/// `<instance_home>/models.json`；实例目录不可解析时回退 `.yi-agent/models.json`，
/// 与改动前的回退口径逐字一致。
pub fn models_path() -> PathBuf {
    yi_agent_store::paths::home_join("models.json")
        .unwrap_or_else(|| PathBuf::from(".yi-agent").join("models.json"))
}

/// 与主清单同目录的 Magpie 叠加模型文件名。
const MAGPIE_MODELS_FILE: &str = "magpie.models.json";

/// 由主清单路径推导同目录的 Magpie 叠加清单路径（`<dir>/magpie.models.json`）。
///
/// 若传入路径本身已经是 `magpie.models.json` 则返回 `None`，避免自叠加。
pub fn magpie_models_path_for(path: &Path) -> Option<PathBuf> {
    if path.file_name().and_then(|name| name.to_str()) == Some(MAGPIE_MODELS_FILE) {
        return None;
    }
    Some(path.with_file_name(MAGPIE_MODELS_FILE))
}

/// 只读取主清单的宽松版本（不含叠加文件）。
fn load_primary_catalog_lenient(path: &Path) -> ModelCatalog {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ModelCatalog::default();
        }
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "could not read models.json; treating as empty");
            return ModelCatalog::default();
        }
    };
    match parse_catalog(&text, path) {
        Ok(catalog) => catalog,
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "invalid models.json; treating as empty");
            ModelCatalog::default()
        }
    }
}

/// 读取同目录 `magpie.models.json` 的只读条目列表（严格版，区分不存在与损坏）。
///
/// 只取 `models` 数组；忽略其中的 `default_model` / `subagent_model` /
/// `subagent_role_models`，保证指针归属仍由用户主清单 `models.json` 单一决定。
/// 文件缺失或合法空对象（例如 Magpie 断开还原后留下的 `{}`）返回 `Ok(vec![])`。
fn try_load_overlay_models(path: &Path) -> Result<Vec<ModelEntry>, String> {
    let Some(overlay_path) = magpie_models_path_for(path) else {
        return Ok(Vec::new());
    };
    let text = match std::fs::read_to_string(&overlay_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "could not read {}: {error}",
                overlay_path.display()
            ));
        }
    };
    parse_catalog(&text, &overlay_path)
        .map(|overlay| overlay.models)
        .map_err(|error| format!("invalid {}: {error}", overlay_path.display()))
}

/// 读取同目录 `magpie.models.json` 的只读条目列表（宽松版，坏文件告警并忽略）。
pub fn load_overlay_models_for(path: &Path) -> Vec<ModelEntry> {
    match try_load_overlay_models(path) {
        Ok(models) => models,
        Err(reason) => {
            tracing::warn!(%reason, "ignoring unreadable magpie.models.json overlay");
            Vec::new()
        }
    }
}

/// 判断指定条目名是否存在于主清单同目录的叠加模型文件中。
pub fn has_overlay_model(path: &Path, name: &str) -> bool {
    load_overlay_models_for(path)
        .iter()
        .any(|entry| entry.name == name)
}

/// 把叠加文件中的模型条目追加到主清单之后，同名条目始终以用户主清单优先。
fn merge_overlay_models(catalog: &mut ModelCatalog, overlay_models: Vec<ModelEntry>) {
    for entry in overlay_models {
        if !catalog
            .models
            .iter()
            .any(|existing| existing.name == entry.name)
        {
            catalog.models.push(entry);
        }
    }
}

/// 读清单。缺失 / 不可读 / 不可解析 → 空清单（坏文件绝不阻断启动）。
/// 逐条过滤：字段非法（空显示名、未知 provider、空 url/model）的条目被跳过。
///
/// 若同目录存在 `magpie.models.json`，会将其中的有效模型条目以只读叠加层追加在
/// 主清单条目之后（同名时主清单优先），但永不把叠加条目写回 `models.json`。
pub fn load_catalog() -> ModelCatalog {
    load_catalog_from(&models_path())
}

pub fn load_catalog_from(path: &Path) -> ModelCatalog {
    let mut catalog = load_primary_catalog_lenient(path);
    merge_overlay_models(&mut catalog, load_overlay_models_for(path));
    catalog
}

/// 严格读取清单：区分「文件不存在」与「不可读 / 不可解析」。
///
/// **只读取主清单 `path` 本身，绝不合并 `magpie.models.json` 叠加层**：
/// 所有写路径（`update_catalog_inner`、`migrate_model_keys` 等）都依赖这一不变量，
/// 以防把只读叠加条目误写回用户主清单 `models.json`。
///
/// `Ok(空清单)` 表示「确定没有配置」（文件缺失是明确信号，调用方据此回退 `cfg`）；
/// `Err(reason)` 表示「有文件但读不出来 / 解析不了」——调用方据此保留上一次可用值，
/// 而不是把一次坏编辑当成「用户清空了配置」。
///
/// 既有的 [`load_catalog_from`] 保持「绝不报错」的容错语义（坏文件不阻断启动），
/// 两者是**互补**而非替代关系。
pub fn try_load_catalog_from(path: &Path) -> Result<ModelCatalog, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ModelCatalog::default());
        }
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    parse_catalog(&text, path).map_err(|error| format!("invalid {}: {error}", path.display()))
}

/// `models.json` 的指纹：`(mtime, size)`；`None` 的 mtime 表示文件不存在。
///
/// 用 stat 而非内容哈希：每次调用只是一次微秒级 syscall，而重建清单解析只在
/// 指纹真的变化后发生（见 `2026-10-17-model-catalog-live-reload-design.md` §6.3）。
#[derive(Clone, PartialEq, Eq)]
struct Fingerprint {
    mtime: Option<SystemTime>,
    size: u64,
}

fn fingerprint_of(path: &Path) -> Fingerprint {
    match std::fs::metadata(path) {
        Ok(meta) => Fingerprint {
            mtime: meta.modified().ok(),
            size: meta.len(),
        },
        Err(_) => Fingerprint {
            mtime: None,
            size: 0,
        },
    }
}

fn overlay_fingerprint_of(path: &Path) -> Fingerprint {
    magpie_models_path_for(path)
        .map(|overlay_path| fingerprint_of(&overlay_path))
        .unwrap_or(Fingerprint {
            mtime: None,
            size: 0,
        })
}

struct WatcherState {
    primary_fingerprint: Fingerprint,
    primary_catalog: ModelCatalog,
    overlay_fingerprint: Fingerprint,
    overlay_models: Vec<ModelEntry>,
    catalog: Arc<ModelCatalog>,
}

/// 进程内「按指纹自更新的模型清单」句柄。
///
/// 谁使用清单、谁就负责它的新鲜度：daemon 的 worker 工厂与 app-server 的
/// 会话工厂都通过它取清单，于是运行期改 `models.json`（无论手工编辑、CLI/TUI
/// 写入还是设置页 RPC）都会在下一次用到时生效，无需重启进程。
///
/// 语义（与设计文档 §4.2 一致）：
/// - 指纹未变 → 直接返回缓存的 `Arc`（零解析）；
/// - 指纹变化且解析成功 → 换缓存 + 推进指纹；
/// - 指纹变化但解析失败（损坏 / 不可读）→ **保留旧值且不推进指纹**，于是文件
///   修好后下一次调用立即生效；
/// - 文件不存在 → 采纳空清单（「没有配置」是明确信号，不是错误）。
pub struct CatalogWatcher {
    path: PathBuf,
    /// `from_catalog` 造的固定快照：永不重读（见 `current`）。
    pinned: bool,
    state: Mutex<WatcherState>,
}

impl CatalogWatcher {
    /// 构造即读一次并记指纹。
    ///
    /// 首次读取用宽松版：启动期的坏文件不该让 daemon 起不来（与既有
    /// 「坏文件绝不阻断启动」一致）。
    pub fn new(path: PathBuf) -> Arc<Self> {
        // 先取指纹再读内容，避免启动期刚读完就发生写入导致漏掉一次更新。
        let primary_fingerprint = fingerprint_of(&path);
        let overlay_fingerprint = overlay_fingerprint_of(&path);
        let primary_catalog = load_primary_catalog_lenient(&path);
        let overlay_models = load_overlay_models_for(&path);
        let mut merged = primary_catalog.clone();
        merge_overlay_models(&mut merged, overlay_models.clone());
        Arc::new(Self {
            state: Mutex::new(WatcherState {
                primary_fingerprint,
                primary_catalog,
                overlay_fingerprint,
                overlay_models,
                catalog: Arc::new(merged),
            }),
            path,
            pinned: false,
        })
    }

    /// 固定快照：永不重读。测试与「本就持有清单」的调用方用它。
    pub fn from_catalog(path: PathBuf, catalog: ModelCatalog) -> Arc<Self> {
        let primary_fingerprint = fingerprint_of(&path);
        let overlay_fingerprint = overlay_fingerprint_of(&path);
        Arc::new(Self {
            state: Mutex::new(WatcherState {
                primary_fingerprint,
                primary_catalog: catalog.clone(),
                overlay_fingerprint,
                overlay_models: Vec::new(),
                catalog: Arc::new(catalog),
            }),
            path,
            pinned: true,
        })
    }

    /// 返回当前清单：指纹变了才重读，且只在解析成功时推进指纹。
    pub fn current(&self) -> Arc<ModelCatalog> {
        // 固定快照（`from_catalog`）：无论磁盘怎么变都返回构造函数给的那份。
        if self.pinned {
            return Arc::clone(&self.state.lock().unwrap_or_else(|p| p.into_inner()).catalog);
        }
        let observed_primary = fingerprint_of(&self.path);
        let observed_overlay = overlay_fingerprint_of(&self.path);
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let primary_changed = observed_primary != state.primary_fingerprint;
        let overlay_changed = observed_overlay != state.overlay_fingerprint;
        if !primary_changed && !overlay_changed {
            return Arc::clone(&state.catalog);
        }

        let mut updated = false;
        if primary_changed {
            match try_load_catalog_from(&self.path) {
                Ok(catalog) => {
                    state.primary_fingerprint = observed_primary;
                    state.primary_catalog = catalog;
                    updated = true;
                }
                Err(reason) => {
                    // 保留 last-known-good，且**不推进指纹**：文件改好后下一次调用即生效。
                    tracing::warn!(
                        path = %self.path.display(),
                        %reason,
                        "model catalog is unreadable; keeping the last known good catalog"
                    );
                }
            }
        }
        if overlay_changed {
            match try_load_overlay_models(&self.path) {
                Ok(overlay_models) => {
                    state.overlay_fingerprint = observed_overlay;
                    state.overlay_models = overlay_models;
                    updated = true;
                }
                Err(reason) => {
                    // 叠加文件损坏仅保留上次可用叠加条目，绝不阻断主清单热重载。
                    tracing::warn!(
                        path = %self.path.display(),
                        %reason,
                        "magpie model overlay is unreadable; keeping the last known good overlay"
                    );
                }
            }
        }

        if updated {
            let mut merged = state.primary_catalog.clone();
            merge_overlay_models(&mut merged, state.overlay_models.clone());
            state.catalog = Arc::new(merged);
        }
        Arc::clone(&state.catalog)
    }
}

/// 把清单文本解析为 [`ModelCatalog`]。`load_catalog_from`（宽松）与
/// `try_load_catalog_from`（严格）共用它，保证两份读取口径逐字节一致
/// （含 warning 日志字段，故**必须**接收 `path`）。
fn parse_catalog(text: &str, path: &Path) -> Result<ModelCatalog, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_str(text)?;
    // 顶层必须是对象。数组 / 标量 / `null` 都是「合法 JSON，但不是清单文档」：
    // 若当成空清单，调用方会误判「用户没配置」并覆盖掉用户的文件（静默丢失）。
    // `load_catalog_from` 仍是 Err→空清单（坏文件不阻断启动），故此处报错安全。
    let Some(object) = value.as_object() else {
        return Err(<serde_json::Error as serde::de::Error>::custom(format!(
            "{}: expected a JSON object at the top level",
            path.display()
        )));
    };
    let mut catalog = ModelCatalog::default();
    if let Some(models) = object.get("models").and_then(|v| v.as_array()) {
        let mut skipped = 0usize;
        for raw in models {
            match serde_json::from_value::<ModelEntry>(raw.clone()) {
                Ok(mut entry) => {
                    // 先补默认地址再判完整性：`openai_chatgpt` 条目的 `api_url`
                    // 允许留空（见 `normalize_chatgpt_api_url`）。
                    normalize_chatgpt_api_url(&mut entry);
                    if entry.name.trim().is_empty()
                        || entry.api_url.trim().is_empty()
                        || entry.model.trim().is_empty()
                    {
                        skipped += 1;
                        tracing::warn!(path = %path.display(), "skipping incomplete model entry");
                        continue;
                    }
                    migrate_openai_api_url(&mut entry);
                    catalog.models.push(entry);
                }
                Err(error) => {
                    skipped += 1;
                    tracing::warn!(%error, path = %path.display(), "skipping malformed model entry")
                }
            }
        }
        // 写了条目却一条都没能留下 = 用户写坏了，绝不能当成「没有配置」：
        // 否则调用方会导入并整段 rename 掉用户的 `models` 数组。
        if !models.is_empty() && catalog.models.is_empty() {
            return Err(<serde_json::Error as serde::de::Error>::custom(format!(
                "{}: all {skipped} model entries were skipped as invalid",
                path.display()
            )));
        }
    }
    catalog.default_model = object
        .get("default_model")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    catalog.subagent_model = value
        .get("subagent_model")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    catalog.subagent_role_models =
        role_models_from_value(object.get("subagent_role_models"), &path.display());
    Ok(catalog)
}

/// 在清单文件上做一次「读-改-写」，全程持锁。
///
/// **为什么需要它**：`models.json` 的每次写都是「读全文 → 改 → rename」，
/// 而进程内至少有三个会并发写它的来源——`model/upsert`、`model/setDefault`
/// 这类 RPC，以及保存模型后**后台**跑的探测写回。两者交错时，探测那一轮
/// 读到的旧快照会把同时在落盘的 `default_model` 覆盖回去（表现为「设了默认
/// 却读回兜底 cfg」，而且只在探测恰好同时完成时出现，极难复现）。
///
/// 锁分两层：
/// - **进程内**：`CATALOG_WRITE_LOCK` 覆盖同一进程里所有写者；
/// - **跨进程**：同目录下的 `.models.json.lock` 文件锁，覆盖 CLI / app-server
///   等多个进程（桌面的 sidecar 与 TUI 会同时开着同一份清单）。
///
/// 回调拿到的是**持锁后重新读到**的清单，因此基于它做的修改不会覆盖别的写者。
/// 读不出来的既有文件照旧报错（不静默重建），语义与 [`save_catalog_to`] 一致。
pub fn update_catalog<T>(
    path: &Path,
    f: impl FnOnce(&mut ModelCatalog) -> T,
) -> std::io::Result<T> {
    update_catalog_inner(path, |catalog| Some(f(catalog)))
        .map(|out| out.expect("the closure always returns Some"))
}

/// 同 [`update_catalog`]，但回调返回 `None` 表示「无事可做」：**不落盘**并原样
/// 返回 `None`。
///
/// 用于「写前复核后放弃」的场景（例如探测结果因条目已被改而过期）。区别不只是
/// 省一次写：无谓的 `rename` 会推进 mtime，让所有盯着这份清单的 watcher 白重读
/// 一次。
pub fn update_catalog_if<T>(
    path: &Path,
    f: impl FnOnce(&mut ModelCatalog) -> Option<T>,
) -> std::io::Result<Option<T>> {
    update_catalog_inner(path, f)
}

/// 追加条目时对 `default_model` 的处理策略。
///
/// `Always`：这次写入的目的就是成为默认（首启引导、导入 `.env`）。
/// `IfUnset`：只是多一条可选，已有默认绝不抢（TUI 向导）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultPolicy {
    Always,
    IfUnset,
}

/// 清单编辑失败。`NotFound` 表示请求的名字不在清单里（调用方据此给提示，
/// 且此时**零落盘**）；`Io` 覆盖读不出/写不进/文件损坏。
#[derive(Debug)]
pub enum CatalogEditError {
    NotFound(String),
    Io(std::io::Error),
}

impl std::fmt::Display for CatalogEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(name) => write!(f, "unknown model: {name}"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for CatalogEditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotFound(_) => None,
            Self::Io(error) => Some(error),
        }
    }
}

/// 追加一条并返回**最终**显示名（重名时是 `X-2`/`X-3`）。
///
/// 去重、push 与默认的写入必须在同一把锁里：分开做时并发两次追加会挑到
/// 同一个名字（与 `model_rpc::import_env` 同一理由）。
pub fn append_model(
    path: &Path,
    entry: ModelEntry,
    policy: DefaultPolicy,
) -> Result<String, CatalogEditError> {
    append_model_with_outcome(path, entry, policy).map(|outcome| outcome.name)
}

/// 锁内确定的追加结果，供 TUI 判断是否需要切换首次配置的会话。
pub struct AppendModelOutcome {
    pub name: String,
    pub became_default: bool,
}

/// 与 `append_model` 相同，但同时返回本次是否设置了默认指针。
/// 调用方不能通过写入前的旧快照推断这一点：其他进程可能已经设好默认。
pub fn append_model_with_outcome(
    path: &Path,
    entry: ModelEntry,
    policy: DefaultPolicy,
) -> Result<AppendModelOutcome, CatalogEditError> {
    let base = entry.name.trim().to_string();
    update_catalog(path, move |catalog| {
        let overlay_models = load_overlay_models_for(path);
        let mut name = base.clone();
        let mut n = 2u32;
        while catalog.models.iter().any(|m| m.name == name)
            || overlay_models.iter().any(|m| m.name == name)
        {
            name = format!("{base}-{n}");
            n += 1;
        }
        let mut entry = entry;
        entry.name = name.clone();
        catalog.models.push(entry);
        // `IfUnset` 只在「原本没有默认」时写入 —— 判据必须是写入前的状态，
        // 所以这里先判后写，不能靠 `get_or_insert`。
        let became_default = policy == DefaultPolicy::Always || catalog.default_model.is_none();
        if became_default {
            catalog.default_model = Some(name.clone());
        }
        AppendModelOutcome {
            name,
            became_default,
        }
    })
    .map_err(CatalogEditError::Io)
}

/// 设（或清空）默认模型。`None` = 清空指针，解析时回落到 cfg。
pub fn set_default_model(path: &Path, name: Option<&str>) -> Result<(), CatalogEditError> {
    set_reference(path, name, |catalog, value| catalog.default_model = value)
}

/// 设（或清空）默认 subagent 模型。`None` = 跟随全局默认。
pub fn set_subagent_model(path: &Path, name: Option<&str>) -> Result<(), CatalogEditError> {
    set_reference(path, name, |catalog, value| catalog.subagent_model = value)
}

/// 设（或清空）某个角色的子代理模型。`None` = 该角色跟随 `subagent_model`。
///
/// 与 [`set_subagent_model`] 共用 [`set_reference`]：存在性检查与写入在同一把
/// 锁里，不会留下指向已删条目的悬空映射。
pub fn set_subagent_role_model(
    path: &Path,
    role: SubagentRole,
    name: Option<&str>,
) -> Result<(), CatalogEditError> {
    set_reference(path, name, |catalog, value| match value {
        Some(v) => {
            catalog.subagent_role_models.insert(role, v);
        }
        None => {
            catalog.subagent_role_models.remove(&role);
        }
    })
}

/// 两个 setter 的共同部分：存在性检查与写入在同一把锁里。
///
/// 存在性**必须**在锁内判：判完到落盘之间别的写者可能把它删掉，那就留下
/// 一个悬空引用（解析时静默回退，用户看不见）。
fn set_reference(
    path: &Path,
    name: Option<&str>,
    apply: impl FnOnce(&mut ModelCatalog, Option<String>),
) -> Result<(), CatalogEditError> {
    let requested = name.map(str::to_string);
    let outcome = update_catalog_if(path, |catalog| {
        if let Some(name) = &requested
            && !catalog.models.iter().any(|m| &m.name == name)
            && !has_overlay_model(path, name)
        {
            return None;
        }
        apply(catalog, requested.clone());
        Some(())
    })
    .map_err(CatalogEditError::Io)?;
    match outcome {
        Some(()) => Ok(()),
        None => Err(CatalogEditError::NotFound(requested.unwrap_or_default())),
    }
}

fn update_catalog_inner<T>(
    path: &Path,
    f: impl FnOnce(&mut ModelCatalog) -> Option<T>,
) -> std::io::Result<Option<T>> {
    let _guard = CATALOG_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _file_lock = FileLock::acquire(path)?;
    let mut catalog = try_load_for_update(path)?;
    let out = f(&mut catalog);
    if out.is_some() {
        save_catalog_to(path, &catalog)?;
    }
    Ok(out)
}

/// 进程内串行化清单写入。回收 poisoned：一次 panic 不该让后续写永久失败
/// （写的是完整快照，不存在「写了一半的内存状态」）。
static CATALOG_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 跨进程的清单文件锁，drop 时解锁并清掉锁文件。
///
/// 用 `create_new` 轮询而不是 `flock`：不需要引入新依赖，且行为在 macOS /
/// Linux 上一致。持锁时间只有一次读 + 一次 rename，轮询间隔足够小。
struct FileLock {
    path: PathBuf,
}

impl FileLock {
    fn acquire(models_path: &Path) -> std::io::Result<Self> {
        let path = lock_path(models_path);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // 超过这个时间就放弃：调用方会收到错误，而不是无声地永远卡住。
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    // 残留锁文件（持锁进程崩了）不能永久阻塞：文件比
                    // `STALE_LOCK_AGE` 更旧就当作可回收。
                    if lock_is_stale(&path) {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::WouldBlock,
                            format!(
                                "timed out waiting for the catalog lock at {}",
                                path.display()
                            ),
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 锁文件与清单同目录，名字由清单名派生（`.models.json.lock`）。
fn lock_path(models_path: &Path) -> PathBuf {
    let file = models_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "models.json".to_string());
    models_path.with_file_name(format!(".{file}.lock"))
}

/// 持锁进程崩溃留下的锁文件：超过这个年龄即视为可回收。
const STALE_LOCK_AGE: std::time::Duration = std::time::Duration::from_secs(30);

fn lock_is_stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|modified| {
            modified
                .elapsed()
                .map(|age| age > STALE_LOCK_AGE)
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// 为更新而读：严格读取，坏文件报错（与 [`save_catalog_to`] 的「不覆盖读不出来的
/// 文件」同一不变量）。文件不存在由 `try_load_catalog_from` 自己回空清单——
/// 那是真正的首写。
fn try_load_for_update(path: &Path) -> std::io::Result<ModelCatalog> {
    try_load_catalog_from(path)
        .map_err(|reason| std::io::Error::new(std::io::ErrorKind::InvalidData, reason))
}

/// 写清单：读-改-写，保留 `models.json` 里无关的顶层键，最后原子替换。
///
/// 既有文件「读不出来」（损坏 JSON / 非对象）时**报错而不覆盖**：那是用户的配置
/// 出了岔子，不是「没有配置」。静默重建会把整份清单扔掉（含别的条目的 key）。
/// 只有文件**不存在**才从空对象起步（真正的首写）。
pub fn save_catalog_to(path: &Path, catalog: &ModelCatalog) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // 读-改-写：以既有对象为底，仅覆盖本模块拥有的四个键（models /
    // default_model / subagent_model / subagent_role_models），其余顶层键原样保留。
    let mut object = match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.as_object().cloned())
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "{} exists but is not a readable JSON object; refusing to overwrite it",
                        path.display()
                    ),
                )
            })?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(error) => return Err(error),
    };
    let catalog_value = serde_json::to_value(catalog).map_err(std::io::Error::other)?;
    if let serde_json::Value::Object(fields) = catalog_value {
        for (key, value) in fields {
            object.insert(key, value);
        }
    }
    // 空 map 在序列化时被省略（老文件形状不变），所以「清空角色映射」不能靠
    // 覆盖写：必须显式删掉本模块拥有的这个键，否则读-改-写会把它原样留下。
    if catalog.subagent_role_models.is_empty() {
        object.remove("subagent_role_models");
    }
    let text = serde_json::to_string_pretty(&serde_json::Value::Object(object))
        .map_err(std::io::Error::other)?;
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = dir.join(format!("models.json.{}.{}.tmp", std::process::id(), seq));
    write_owner_only(&tmp, &text)?;
    yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, path)?;
    // rename 保留 tmp 的权限位；显式再设一次以防既有文件权限更宽。
    set_owner_only(path)?;
    Ok(())
}

fn write_owner_only(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(text.as_bytes())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, text)
    }
}

fn set_owner_only(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 密钥掩码：只留尾 4 位，其余用 `••••`；长度 ≤4 时全部掩掉。
pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 4 {
        return "••••".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("••••{tail}")
}

/// 会话覆盖 → 全局默认 → 原 cfg 三级解析，返回改写了 provider/api_url/api_key/model
/// 以及 `api_style` / `reasoning_effort` 的 cfg 克隆，其余字段保持原值。
///
/// 条目选择走 [`effective_entry_for`]：会话覆盖 > 整包注入 > 清单默认。
/// 该配置是否「足以发起一次对话」：key 与 model 都非空。
///
/// 供 CLI 的「尚未配置模型」引导复用。**必须作用在 `resolve_effective` 的结果上**：
/// 只看 `load_lenient` 的裸配置会把「模型只存在于 `models.json`」的机器误判成
/// 未配置——那正是设置页配好模型、却没设任何环境变量的常见状态。
///
/// 唯一例外是 [`ModelProvider::OpenaiChatgpt`]：ChatGPT 订阅的凭证来自
/// `<实例目录>/chatgpt-oauth.json`（OAuth 登录），清单里那条条目的 `api_key`
/// 本来就是空的——所以它只要求模型名非空。模型名对任何 provider 都是硬门槛。
pub fn is_usable(cfg: &RuntimeConfig) -> bool {
    let has_credentials = !cfg.api_key.trim().is_empty()
        || matches!(
            ModelProvider::parse(&cfg.provider),
            Some(ModelProvider::OpenaiChatgpt)
        );
    has_credentials && !cfg.model.trim().is_empty()
}

pub fn resolve_effective(
    cfg: &RuntimeConfig,
    catalog: &ModelCatalog,
    session_override: Option<&str>,
) -> RuntimeConfig {
    match effective_entry_for(cfg, catalog, session_override) {
        Some(entry) => {
            let mut out = cfg.clone();
            out.provider = entry.provider.as_str().to_string();
            out.api_url = entry.api_url.clone();
            out.api_key = entry.api_key.clone();
            out.model = entry.model.clone();
            out.api_style = entry
                .api_style
                .as_deref()
                .map(ApiStyle::parse)
                .unwrap_or(RuntimeConfig::default_api_style());
            out.reasoning_effort = entry.reasoning_effort.clone();
            // `max_tokens` 是可选配置：`0` 视为"未配置"（不能发 0 让服务端必拒），
            // 未配置则保持 `None`——绝不补一个硬编码默认数。
            out.max_tokens = entry.max_tokens.filter(|&v| v > 0);
            // 能力可信且该档不在支持列表里 → 按「未发送」处理：发出去必然被拒，
            // 只会让 provider 白跑一轮「剥离字段重投」。`None`（能力未知）不受影响。
            if let Some(effort) = out.reasoning_effort.clone()
                && !effort_is_allowed(entry, &effort)
            {
                tracing::info!(
                    model = %entry.name,
                    %effort,
                    "configured reasoning effort is not supported; dropping it"
                );
                out.reasoning_effort = None;
            }
            // `context_length` 来自手写 `models.json`，是外部输入：饱和乘法挡住 `length * ratio`
            // 的溢出（debug 会 panic、release 会静默回绕）；`0` 视为"未声明"，否则
            // `compact_threshold == 0` 会让每一轮都触发压缩。静默条目保持 cfg 阈值原样。
            if let Some(length) = entry.context_length
                && length > 0
            {
                out.model_context_length = Some(length);
                // 阈值统一由 `effective_context_length()` 计算（用户软上限与模型窗口取小）；
                // 条目静默或写 0 时保持 cfg 阈值原样。
                out.compact_threshold = crate::config::compact_threshold_for(
                    out.effective_context_length(),
                    out.compact_ratio,
                );
            }
            // 图片张数上限来自探测，是**外部事实**而非用户偏好：探测到就照着裁，
            // 没探到（`limits` 缺省、或探测失败而 `max_images` 为 `None`）就保持
            // cfg 原值（正常是 `None` = 不限）。这里绝不能给失败探测补一个默认
            // 张数——那等于用猜测去丢用户的图。
            if let Some(limit) = entry.limits.as_ref().and_then(|limits| limits.max_images) {
                out.model_max_images = Some(limit);
            }
            out
        }
        None => cfg.clone(),
    }
}

/// 条目选择的**唯一**规则：会话覆盖 > 整包注入 > 清单默认。
///
/// `model_injected` 由调用方从真实配置取（[`RuntimeConfig::model_injected`]）。这条
/// 规则单独开一个入口，是给**拿不到完整 `RuntimeConfig`** 的调用方用的（TUI `/effort`
/// 手上只有快照里的几个字段）：让它们复用同一条规则，而不是各自再推导一遍——
/// 「上报 == 实际发出」正是靠这一点成立的。`resolve_effective` 与 TUI 都落到这里。
pub fn effective_entry_with_injection<'a>(
    catalog: &'a ModelCatalog,
    session_override: Option<&str>,
    model_injected: bool,
) -> Option<&'a ModelEntry> {
    let by_name = |name: &str| catalog.models.iter().find(|m| m.name == name);
    if let Some(entry) = session_override.and_then(by_name) {
        return Some(entry);
    }
    if model_injected {
        return None;
    }
    catalog.default_model.as_deref().and_then(by_name)
}

/// 解析 `cfg` 与清单得到本次生效条目。优先级：会话覆盖 > 整包注入 > 清单默认。
///
/// 注入存在时**不看**清单默认：用户显式给的一整包压过持久化的默认值，
/// 这正是「改了没反应」那个病的解药。
pub fn effective_entry_for<'a>(
    cfg: &RuntimeConfig,
    catalog: &'a ModelCatalog,
    session_override: Option<&str>,
) -> Option<&'a ModelEntry> {
    effective_entry_with_injection(catalog, session_override, cfg.model_injected)
}

/// 无注入语境下的条目解析（启动期、`onboarding` 评估等）。等价于
/// [`effective_entry_with_injection`] 且注入标记为 `false`。
pub fn effective_entry<'a>(
    catalog: &'a ModelCatalog,
    session_override: Option<&str>,
) -> Option<&'a ModelEntry> {
    effective_entry_with_injection(catalog, session_override, false)
}

/// 解析子代理实际生效的 `RuntimeConfig` 与命中的条目名。
/// 优先级：`subagent_role_models[role]` → `subagent_model` →（非整包注入时）`default_model` → `cfg`。
///
/// 角色/子代理覆盖作为「会话覆盖」传给 [`effective_entry_for`]：覆盖永远优先，
/// `model_injected` 只挡它下面的 `default_model` 一层，与主会话语义逐字一致。
pub fn resolve_subagent_effective(
    cfg: &RuntimeConfig,
    catalog: &ModelCatalog,
    role: Option<SubagentRole>,
) -> (RuntimeConfig, Option<String>) {
    let by_name = |name: &str| catalog.models.iter().find(|m| m.name == name);
    let override_name = role
        .and_then(|r| catalog.subagent_role_models.get(&r))
        .map(String::as_str)
        .filter(|name| by_name(name).is_some())
        .or_else(|| {
            catalog
                .subagent_model
                .as_deref()
                .filter(|name| by_name(name).is_some())
        });
    let hit = effective_entry_for(cfg, catalog, override_name).map(|e| e.name.clone());
    let effective = resolve_effective(cfg, catalog, override_name);
    (effective, hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> ModelEntry {
        ModelEntry {
            name: name.to_string(),
            provider: ModelProvider::Anthropic,
            api_url: "https://x".into(),
            model: "claude-x".into(),
            api_key: "sk-secret-1234".into(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        }
    }

    /// `openai_chatgpt` 必须能原样穿过 parse / as_str / serde 三道来回：
    /// 它是 `models.json` 的 `provider` 键值、也是 RPC 与 TUI 上报的字符串，
    /// 三处一旦分叉就会让用户配好的条目读不回来。
    #[test]
    fn openai_chatgpt_provider_roundtrip_and_default_url() {
        assert_eq!(
            ModelProvider::parse("openai_chatgpt"),
            Some(ModelProvider::OpenaiChatgpt)
        );
        assert_eq!(ModelProvider::OpenaiChatgpt.as_str(), "openai_chatgpt");
        let json = serde_json::to_string(&ModelProvider::OpenaiChatgpt).unwrap();
        assert_eq!(json, "\"openai_chatgpt\"");
        let decoded: ModelProvider = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, ModelProvider::OpenaiChatgpt);
        assert_eq!(
            OPENAI_CHATGPT_BASE_URL,
            "https://chatgpt.com/backend-api/codex"
        );
    }

    /// ChatGPT 订阅条目没有 API Key（走 OAuth），`api_url` 留空时补默认地址：
    /// 这两条是它和 openai/anthropic 条目唯一的校验差异，缺一条就会让
    /// 「设置页保存了却读不回来」重现。
    #[test]
    fn openai_chatgpt_entries_default_the_base_url_and_allow_an_empty_api_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let text = r#"{"models":[{"name":"C","provider":"openai_chatgpt","api_url":"","model":"gpt-5.3-codex","api_key":""}]}"#;
        std::fs::write(&path, text).unwrap();
        let catalog = load_catalog_from(&path);
        assert_eq!(
            catalog.models.len(),
            1,
            "an openai_chatgpt entry with an empty api_url/api_key must survive loading"
        );
        assert_eq!(catalog.models[0].api_url, OPENAI_CHATGPT_BASE_URL);
        assert_eq!(catalog.models[0].api_key, "");
        assert_eq!(catalog.models[0].provider, ModelProvider::OpenaiChatgpt);
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let catalog = ModelCatalog {
            models: vec![entry("a")],
            default_model: Some("a".into()),
            subagent_model: None,
            ..Default::default()
        };
        save_catalog_to(&path, &catalog).unwrap();
        assert_eq!(load_catalog_from(&path), catalog);
    }

    #[test]
    fn a_missing_file_is_an_empty_catalog() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        assert_eq!(load_catalog_from(&path), ModelCatalog::default());
    }

    #[test]
    fn a_broken_file_is_an_empty_catalog() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(load_catalog_from(&path), ModelCatalog::default());
    }

    #[test]
    fn malformed_entries_are_skipped() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            r#"{"models":[
                {"name":"ok","provider":"openai","api_url":"u","model":"m","api_key":"k"},
                {"name":"","provider":"openai","api_url":"u","model":"m","api_key":"k"},
                {"name":"bad-provider","provider":"gemini","api_url":"u","model":"m","api_key":"k"}
            ],"default_model":"ok"}"#,
        )
        .unwrap();
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].name, "ok");
        assert_eq!(catalog.default_model.as_deref(), Some("ok"));
    }

    #[test]
    #[cfg(unix)]
    fn the_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(&path, &ModelCatalog::default()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "models.json carries API keys and must be 0600");
    }

    #[test]
    fn saving_leaves_no_temp_file_behind() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(&path, &ModelCatalog::default()).unwrap();
        let stray: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != "models.json")
            .collect();
        assert!(
            stray.is_empty(),
            "no temp file may survive a save: {stray:?}"
        );
    }

    #[test]
    fn saving_preserves_unrelated_top_level_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(&path, r#"{"models":[],"future_key":42}"#).unwrap();
        let catalog = ModelCatalog {
            models: vec![entry("a")],
            default_model: Some("a".into()),
            subagent_model: None,
            ..Default::default()
        };
        save_catalog_to(&path, &catalog).unwrap();

        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw.get("future_key"), Some(&serde_json::json!(42)));
        assert_eq!(load_catalog_from(&path), catalog);
    }

    /// 两个写者交错时，后写的那个必须基于**前一个已经落盘**的清单，否则
    /// 一方的修改会被静默丢掉。
    ///
    /// 这里模拟的正是真实故障：后台探测写回能力的同时，另一个 RPC 设了
    /// `default_model`。裸「读-改-写」下后者会消失（表现为「设了默认却读回
    /// 兜底 cfg」，且只在两者恰好同时完成时出现）。
    #[test]
    fn concurrent_updates_do_not_lose_each_others_changes() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("a"), entry("b")],
                default_model: None,
                subagent_model: None,
                subagent_role_models: Default::default(),
            },
        )
        .unwrap();

        // 先在锁外各读一份旧快照（这正是裸写路径拿到的东西）。
        let stale_a = load_catalog_from(&path);
        let stale_b = load_catalog_from(&path);

        let path_a = path.clone();
        let path_b = path.clone();
        let writer_a = std::thread::spawn(move || {
            update_catalog(&path_a, |catalog| {
                let target = catalog.models.iter_mut().find(|m| m.name == "a").unwrap();
                target.reasoning_capabilities = Some(ReasoningCapabilities {
                    chat: Some(ChannelCapability {
                        supported: vec!["low".into()],
                        probed_at: 7,
                        error: None,
                    }),
                    ..Default::default()
                });
            })
            .unwrap();
            drop(stale_a);
        });
        let writer_b = std::thread::spawn(move || {
            update_catalog(&path_b, |catalog| {
                catalog.default_model = Some("b".into());
            })
            .unwrap();
            drop(stale_b);
        });
        writer_a.join().unwrap();
        writer_b.join().unwrap();

        let landed = load_catalog_from(&path);
        assert_eq!(
            landed.default_model.as_deref(),
            Some("b"),
            "the default written by one writer must survive the other writer"
        );
        assert_eq!(
            landed.models[0]
                .reasoning_capabilities
                .as_ref()
                .and_then(|c| c.chat.as_ref())
                .map(|c| c.supported.clone()),
            Some(vec!["low".to_string()]),
            "the capabilities written by the other writer must survive too"
        );
    }

    /// 回调返回 `None`（写前复核判定放弃）时**不落盘**：mtime 不动，盯着清单的
    /// watcher 不会白重读一次。
    #[test]
    fn an_abandoned_update_writes_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("a")],
                default_model: Some("a".into()),
                subagent_model: None,
                subagent_role_models: Default::default(),
            },
        )
        .unwrap();
        let before = std::fs::read_to_string(&path).unwrap();

        let applied: Option<()> = update_catalog_if(&path, |_| None).unwrap();
        assert!(applied.is_none());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            before,
            "an abandoned update must not rewrite the file"
        );
    }

    /// 读不出来的既有文件：`update_catalog` 与 `save_catalog_to` 同样拒绝覆盖。
    #[test]
    fn update_refuses_an_unreadable_base() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(&path, "{ this is not valid json").unwrap();
        let result = update_catalog(&path, |catalog| catalog.models.push(entry("a")));
        assert!(result.is_err(), "an unreadable base must not be clobbered");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{ this is not valid json"
        );
    }

    /// 写入不得把「读不出来的既有文件」当成空对象从头重建——那会静默丢掉用户
    /// 的整个 `models.json`。首写（文件不存在）仍必须成功创建。
    #[test]
    fn saving_refuses_to_overwrite_a_base_it_cannot_read() {
        // (a) 文件不存在：确实没有既有内容 → 正常创建。
        let dir = tempfile::TempDir::new().unwrap();
        let fresh = dir.path().join("models.json");
        save_catalog_to(
            &fresh,
            &ModelCatalog {
                models: vec![entry("a")],
                default_model: Some("a".into()),
                subagent_model: None,
                subagent_role_models: Default::default(),
            },
        )
        .unwrap();
        assert_eq!(load_catalog_from(&fresh).models.len(), 1);

        // (b) 既有文件是损坏 JSON / 非对象：必须报错并保持文件原样，不得覆盖。
        for original in ["{ this is not valid json", r#"["not","an","object"]"#] {
            let path = dir.path().join("models.json");
            std::fs::write(&path, original).unwrap();
            let result = save_catalog_to(
                &path,
                &ModelCatalog {
                    models: vec![entry("a")],
                    default_model: Some("a".into()),
                    subagent_model: None,
                    subagent_role_models: Default::default(),
                },
            );
            assert!(
                result.is_err(),
                "saving over an unreadable base must fail, not silently rebuild it"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                original,
                "an unreadable base must be left byte-identical"
            );
        }
    }

    #[test]
    fn masks_the_key_leaving_the_tail() {
        assert_eq!(mask_key("sk-secret-1234"), "••••1234");
        assert_eq!(mask_key("ab"), "••••");
        assert_eq!(mask_key(""), "••••");
    }

    #[test]
    fn entries_round_trip_the_two_new_optional_fields() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            r#"{"models":[{"name":"L","provider":"openai","api_url":"u","model":"m",
            "api_key":"k","api_style":"responses","reasoning_effort":"none"}]}"#,
        )
        .unwrap();
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].api_style.as_deref(), Some("responses"));
        assert_eq!(catalog.models[0].reasoning_effort.as_deref(), Some("none"));
    }

    #[test]
    fn legacy_entries_without_the_new_fields_still_load() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            r#"{"models":[{"name":"A","provider":"openai","api_url":"u","model":"m","api_key":"k"}]}"#,
        )
        .unwrap();
        let catalog = load_catalog_from(&path);
        assert_eq!(
            catalog.models.len(),
            1,
            "missing optional fields must not skip the entry"
        );
        assert_eq!(catalog.models[0].api_style, None);
        assert_eq!(catalog.models[0].reasoning_effort, None);
    }

    /// 非字符串值（例如手写的 `5` / `["x"]`）必须退化成「未设置」，
    /// 而不能让整条 model entry 被跳过（设计 4.1：非法值按「默认 / 不发」处理）。
    #[test]
    fn non_string_new_fields_degrade_to_none_without_skipping_the_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            r#"{"models":[{"name":"N","provider":"openai","api_url":"u","model":"m",
            "api_key":"k","api_style":5,"reasoning_effort":["x"]}]}"#,
        )
        .unwrap();
        let catalog = load_catalog_from(&path);
        assert_eq!(
            catalog.models.len(),
            1,
            "non-string new fields must not skip the entry"
        );
        assert_eq!(catalog.models[0].api_style, None);
        assert_eq!(catalog.models[0].reasoning_effort, None);
    }

    /// 非字符串值只影响它自己那个字段：同一侧的合法字符串仍照常读出。
    #[test]
    fn non_string_new_field_does_not_clear_a_valid_sibling() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            r#"{"models":[{"name":"N","provider":"openai","api_url":"u","model":"m",
            "api_key":"k","api_style":"responses","reasoning_effort":{"tier":"low"}}]}"#,
        )
        .unwrap();
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.models.len(), 1, "entry must still load");
        assert_eq!(catalog.models[0].api_style.as_deref(), Some("responses"));
        assert_eq!(catalog.models[0].reasoning_effort, None);
    }

    /// 加载期精确迁移：只有「openai 且恰为旧默认值」才改写；其余一律不动。
    #[test]
    fn legacy_openai_default_url_is_migrated_to_v1() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            r#"{"models":[
                {"name":"legacy","provider":"openai","api_url":"https://api.openai.com","model":"m","api_key":"k"},
                {"name":"legacy-slash","provider":"openai","api_url":"https://api.openai.com/","model":"m","api_key":"k"},
                {"name":"custom","provider":"openai","api_url":"https://llmapi.horizon.auto","model":"m","api_key":"k"},
                {"name":"already","provider":"openai","api_url":"https://api.openai.com/v1","model":"m","api_key":"k"},
                {"name":"anth","provider":"anthropic","api_url":"https://api.openai.com","model":"m","api_key":"k"}
            ]}"#,
        )
        .unwrap();

        let catalog = load_catalog_from(&path);
        let url_of = |name: &str| {
            catalog
                .models
                .iter()
                .find(|e| e.name == name)
                .unwrap()
                .api_url
                .clone()
        };
        assert_eq!(url_of("legacy"), "https://api.openai.com/v1");
        assert_eq!(url_of("legacy-slash"), "https://api.openai.com/v1");
        // 自定义地址绝不改写——这正是方案 A 的立场。
        assert_eq!(url_of("custom"), "https://llmapi.horizon.auto");
        // 已是新默认值：幂等，不变。
        assert_eq!(url_of("already"), "https://api.openai.com/v1");
        // anthropic 条目零影响。
        assert_eq!(url_of("anth"), "https://api.openai.com");
    }

    /// 迁移只在内存里发生，不写回文件：读一次不该改用户的数据。
    #[test]
    fn migration_does_not_rewrite_the_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let original = r#"{"models":[{"name":"legacy","provider":"openai","api_url":"https://api.openai.com","model":"m","api_key":"k"}]}"#;
        std::fs::write(&path, original).unwrap();

        let _ = load_catalog_from(&path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    /// 严格读取必须区分「文件不存在」（可判定的明确信号 → Ok 空清单）与
    /// 「不可读 / 不可解析」（→ Err），否则调用方无法实现「坏文件保留旧值」。
    #[test]
    fn try_load_distinguishes_absent_from_corrupt() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");

        // 不存在：Ok 空清单（与 cfg 回退语义一致，不是错误）。
        let absent = try_load_catalog_from(&path).expect("absent file must be Ok(empty)");
        assert!(absent.models.is_empty());
        assert!(absent.default_model.is_none());

        // 合法内容：Ok，条目就位。
        std::fs::write(
            &path,
            r#"{"models":[{"name":"A","provider":"openai","api_url":"https://a/v1","model":"m","api_key":"k"}],"default_model":"A"}"#,
        )
        .unwrap();
        let good = try_load_catalog_from(&path).expect("valid file must be Ok");
        assert_eq!(good.default_model.as_deref(), Some("A"));

        // 坏 JSON：Err（这是「损坏」，绝不能被当成空清单）。
        std::fs::write(&path, "{ not json").unwrap();
        let corrupt = try_load_catalog_from(&path);
        assert!(
            corrupt.is_err(),
            "corrupt file must be Err, got {:?}",
            corrupt.map(|c| c.models.len())
        );

        // 合法但为空清单：Ok（合法空不等于损坏）。
        std::fs::write(&path, r#"{"models":[]}"#).unwrap();
        assert!(try_load_catalog_from(&path).is_ok());
    }

    /// 严格读取必须拒绝「合法 JSON 但根本不是清单文档」（顶层不是对象）。
    ///
    /// 这类文件过去被当成 `Ok(空清单)`，于是调用方（迁移）误判「用户没配置」，
    /// 直接把它 rename 覆盖掉。`Ok(空清单)` 的契约是「**确定**没有配置」，
    /// 一份合法却非对象的文件显然不满足。
    #[test]
    fn try_load_rejects_a_document_that_is_not_a_json_object() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");

        for document in [
            r#"["a","b","c"]"#,
            r#""just a string""#,
            "42",
            "null",
            "true",
        ] {
            std::fs::write(&path, document).unwrap();
            assert!(
                try_load_catalog_from(&path).is_err(),
                "{document} is not a catalog document and must not report Ok(empty)"
            );
        }

        // 合法的空对象本身仍是「结构上可读」的清单文档 → Ok(空)。
        std::fs::write(&path, "{}").unwrap();
        assert!(try_load_catalog_from(&path).is_ok());
    }

    /// 顶层是对象、但 `models` 里**每条都被跳过**时，也不能谎报 `Ok(空清单)`。
    ///
    /// 这代表「用户写了配置、只是写坏了」（例如漏了 `api_url`）。当成空清单，
    /// 迁移就会导入并整段 rename 掉用户的 `models` 数组——静默数据丢失。
    #[test]
    fn try_load_rejects_a_catalog_whose_entries_were_all_skipped() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        // 唯一一条缺 `api_url` → 被逐条过滤跳过 → 幸存 0 条。
        std::fs::write(
            &path,
            r#"{"models":[{"name":"kept-typo","provider":"anthropic","model":"m"}]}"#,
        )
        .unwrap();
        assert!(
            try_load_catalog_from(&path).is_err(),
            "all entries skipped means the user wrote something malformed, not 'no config'"
        );

        // 反过来：只要幸存下一条，就仍是可读清单 → Ok。
        std::fs::write(
            &path,
            r#"{"models":[{"name":"ok","provider":"anthropic","api_url":"u","model":"m"},"#
                .to_string()
                + r#"{"name":"bad","provider":"anthropic","model":"m"}]}"#,
        )
        .unwrap();
        assert!(try_load_catalog_from(&path).is_ok());
    }

    /// 指纹未变时必须复用同一个 `Arc`——用 `ptr_eq` 证明「零重读」，而不是
    /// 只看值相等（值相等无法区分「重读后恰好相同」与「根本没读」）。
    #[test]
    fn watcher_reuses_the_cached_catalog_when_the_fingerprint_is_unchanged() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(&path, r#"{"models":[],"default_model":"A"}"#).unwrap();

        let watcher = CatalogWatcher::new(path.clone());
        let first = watcher.current();
        let second = watcher.current();
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "unchanged fingerprint must return the cached Arc, not a re-read"
        );
    }

    /// 指纹变化后必须读到新值（这是「配置改了进程要跟上」的最小断言）。
    #[test]
    fn watcher_picks_up_a_changed_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(&path, r#"{"models":[],"default_model":"OLD"}"#).unwrap();

        let watcher = CatalogWatcher::new(path.clone());
        assert_eq!(watcher.current().default_model.as_deref(), Some("OLD"));

        // 改 mtime + size 都变，确保指纹判定必然不同。
        std::fs::write(&path, r#"{"models":[],"default_model":"NEWER-VALUE"}"#).unwrap();
        assert_eq!(
            watcher.current().default_model.as_deref(),
            Some("NEWER-VALUE")
        );
    }

    /// 坏文件必须保留上一次可用值，**且不推进指纹**——这样文件修好后下一次
    /// `current()` 立即生效（本修复的核心行为）。
    #[test]
    fn watcher_keeps_last_known_good_across_a_corrupt_file_and_heals() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(&path, r#"{"models":[],"default_model":"GOOD"}"#).unwrap();

        let watcher = CatalogWatcher::new(path.clone());
        let good = watcher.current();
        assert_eq!(good.default_model.as_deref(), Some("GOOD"));

        // 坏文件：保留旧值（同一个 Arc），不 panic、不变空。
        std::fs::write(&path, "{ broken").unwrap();
        let during = watcher.current();
        assert!(
            std::sync::Arc::ptr_eq(&good, &during),
            "a corrupt file must keep the last known good catalog"
        );
        assert_eq!(during.default_model.as_deref(), Some("GOOD"));

        // 修好：下一次 current() 立即生效（不推进指纹的意义所在）。
        std::fs::write(&path, r#"{"models":[],"default_model":"HEALED"}"#).unwrap();
        assert_eq!(
            watcher.current().default_model.as_deref(),
            Some("HEALED"),
            "a fixed file must take effect on the very next call"
        );
    }

    /// 文件被删除是明确信号（不是损坏）：采纳空清单、回退 cfg。
    #[test]
    fn watcher_adopts_an_absent_file_as_empty() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(&path, r#"{"models":[],"default_model":"X"}"#).unwrap();

        let watcher = CatalogWatcher::new(path.clone());
        assert_eq!(watcher.current().default_model.as_deref(), Some("X"));

        std::fs::remove_file(&path).unwrap();
        assert!(
            watcher.current().default_model.is_none(),
            "a deleted file means 'no configured catalog', not 'keep the old one'"
        );
    }

    #[test]
    fn reasoning_capabilities_roundtrip_and_drop_unknown_tiers() {
        let json = r#"{
            "models":[{
                "name":"A","provider":"openai","api_url":"https://a","model":"m",
                "reasoning_capabilities":{
                    "chat":{"supported":["none","bogus","low"],"probed_at":123},
                    "responses":{"supported":["high"],"probed_at":456,"error":"401"}
                }
            }]
        }"#;
        let catalog = parse_catalog(json, Path::new("x")).unwrap();
        let caps = catalog.models[0].reasoning_capabilities.as_ref().unwrap();
        assert_eq!(caps.chat.as_ref().unwrap().supported, vec!["none", "low"]);
        assert_eq!(caps.chat.as_ref().unwrap().probed_at, 123);
        assert_eq!(
            caps.responses.as_ref().unwrap().error.as_deref(),
            Some("401")
        );
        assert!(caps.anthropic.is_none());
    }

    /// 落盘再读回：三个字段都要原样存活。
    ///
    /// 只测解析（读）是不够的——`skip_serializing_if` / `deserialize_with` 这些
    /// 属性一个看似无害的「整理」就能悄悄改掉写出或读回的形状，而下游（探测
    /// 写回、投影裁剪）依赖的正是这个往返。
    #[test]
    fn limits_survive_a_disk_roundtrip() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let catalog = ModelCatalog {
            models: vec![ModelEntry {
                limits: Some(ModelLimits {
                    max_images: Some(10),
                    probed_at: 42,
                    error: Some("x".into()),
                }),
                ..entry("A")
            }],
            default_model: Some("A".into()),
            subagent_model: None,
            ..Default::default()
        };
        save_catalog_to(&path, &catalog).unwrap();
        let landed = load_catalog_from(&path);
        let limits = landed.models[0]
            .limits
            .as_ref()
            .expect("limits must survive save -> load");
        assert_eq!(limits.max_images, Some(10));
        assert_eq!(limits.probed_at, 42);
        assert_eq!(limits.error.as_deref(), Some("x"));
    }

    /// 探测失败形态（`max_images` 缺省、`error` 有值）的写出形状。
    ///
    /// 两条相反的要求同时被钉住：`max_images` 为 `None` 时**必须省略**（旧文件
    /// 的重写字节不变），而 `error` 有值时**必须写出**（否则失败原因丢了）。
    #[test]
    fn an_absent_max_images_is_omitted_but_error_is_written() {
        let catalog = ModelCatalog {
            models: vec![ModelEntry {
                limits: Some(ModelLimits {
                    max_images: None,
                    probed_at: 7,
                    error: Some("HTTP 401".into()),
                }),
                ..entry("A")
            }],
            default_model: Some("A".into()),
            subagent_model: None,
            ..Default::default()
        };
        let value = serde_json::to_value(&catalog).unwrap();
        let limits = &value["models"][0]["limits"];
        assert!(
            limits.get("max_images").is_none(),
            "max_images must be omitted when None, got {limits}"
        );
        assert_eq!(limits["error"], serde_json::json!("HTTP 401"));
        assert_eq!(limits["probed_at"], serde_json::json!(7));
    }

    /// 对象**内部**字段类型错误时，只降级该字段，不让整条落空。
    ///
    /// 这是与 `de_u64_lossy` / `de_optional_string` 同一套宽容口径：`max_images`
    /// 若是坏类型，只有它自己变 `None`；`probed_at` 坏变 0；`error` 坏变 `None`。
    /// 整条模型必须存活（若它是唯一一条，否则 `load_catalog_from` 会返回空清单）。
    #[test]
    fn a_bad_field_inside_limits_degrades_that_field_not_the_entry() {
        let json = r#"{"models":[{"name":"A","provider":"openai","api_url":"https://a","model":"m",
            "limits":{"max_images":"10","probed_at":"x","error":7}}]}"#;
        let catalog = parse_catalog(json, Path::new("x")).unwrap();
        assert_eq!(
            catalog.models.len(),
            1,
            "entry must survive a wrong-typed inner field"
        );
        let limits = catalog.models[0]
            .limits
            .as_ref()
            .expect("the object itself is valid, so limits must exist");
        assert_eq!(
            limits.max_images, None,
            "a non-numeric max_images must degrade to None"
        );
        assert_eq!(
            limits.probed_at, 0,
            "a non-numeric probed_at must read as 0"
        );
        assert_eq!(limits.error, None, "a non-string error must read as None");
    }

    #[test]
    fn limits_with_non_object_value_read_as_unprobed_not_dropped() {
        // 坏值不能让整条模型被跳过（对齐 reasoning_capabilities 的宽容语义）。
        // `null` 单列一次：它是最可能的手写/清空形态，且 `Option` +
        // `deserialize_with` 的组合在它上面行为最微妙。
        for raw in [r#""nope""#, r#"[]"#, r#"42"#, r#"null"#] {
            let json = format!(
                r#"{{"models":[{{"name":"A","provider":"openai","api_url":"https://a","model":"m","limits":{raw}}}]}}"#
            );
            let catalog = parse_catalog(&json, Path::new("x")).unwrap();
            assert_eq!(catalog.models.len(), 1, "entry must survive: {raw}");
            assert!(
                catalog.models[0].limits.is_none(),
                "a non-object limits must read as unprobed: {raw}"
            );
        }
    }

    #[test]
    fn bad_capabilities_values_degrade_to_unknown_without_dropping_the_entry() {
        // 整份能力数据不是对象 → 视作未探测。
        for raw in [r#""nope""#, r#"[]"#, r#"42"#] {
            let json = format!(
                r#"{{"models":[{{"name":"A","provider":"openai","api_url":"https://a","model":"m","reasoning_capabilities":{raw}}}]}}"#
            );
            let catalog = parse_catalog(&json, Path::new("x")).unwrap();
            assert_eq!(catalog.models.len(), 1, "entry must survive: {raw}");
            assert!(
                catalog.models[0].reasoning_capabilities.is_none(),
                "non-object capabilities must read as unknown: {raw}"
            );
        }

        // 单条通道不是对象 → 该通道视作未探测，其它通道不受影响。
        let json = r#"{"models":[{"name":"A","provider":"openai","api_url":"https://a","model":"m",
            "reasoning_capabilities":{"chat":"nope","responses":{"supported":["low"]}}}]}"#;
        let catalog = parse_catalog(json, Path::new("x")).unwrap();
        let caps = catalog.models[0].reasoning_capabilities.as_ref().unwrap();
        assert!(
            caps.chat.is_none(),
            "non-object channel must read as unknown"
        );
        assert_eq!(caps.responses.as_ref().unwrap().supported, vec!["low"]);

        // 通道内字段类型错误 → 该字段降级（空表 / 0），通道本身仍存在。
        let json = r#"{"models":[{"name":"A","provider":"openai","api_url":"https://a","model":"m",
            "reasoning_capabilities":{"chat":{"supported":"nope","probed_at":"x"}}}]}"#;
        let catalog = parse_catalog(json, Path::new("x")).unwrap();
        let chat = catalog.models[0]
            .reasoning_capabilities
            .as_ref()
            .unwrap()
            .chat
            .as_ref()
            .unwrap();
        assert!(
            chat.supported.is_empty(),
            "bad supported must read as empty"
        );
        assert_eq!(chat.probed_at, 0, "bad probed_at must read as 0");
    }

    /// `from_catalog` 是固定快照：即便磁盘变了也不重读（测试与「本就持有清单」的调用方用它）。
    #[test]
    fn from_catalog_is_a_fixed_snapshot() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(&path, r#"{"models":[],"default_model":"DISK"}"#).unwrap();

        let fixed = ModelCatalog {
            models: Vec::new(),
            default_model: Some("PINNED".into()),
            subagent_model: None,
            ..Default::default()
        };
        let watcher = CatalogWatcher::from_catalog(path, fixed);
        let a = watcher.current();
        let b = watcher.current();
        assert_eq!(a.default_model.as_deref(), Some("PINNED"));
        assert!(std::sync::Arc::ptr_eq(&a, &b));
    }

    /// 追加到没有默认的清单：该条目成为默认（首次配置必须立刻可用）。
    #[test]
    fn append_model_if_unset_sets_the_default_when_there_is_none() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");

        let name = append_model(&path, entry("A"), DefaultPolicy::IfUnset).unwrap();

        assert_eq!(name, "A");
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.default_model.as_deref(), Some("A"));
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].api_key, "sk-secret-1234");
    }

    /// 已有默认时追加不得抢走它 —— 这是与 `import_settings_into_catalog`
    /// （`Always`）的唯一行为差异。
    #[test]
    fn append_model_if_unset_does_not_steal_an_existing_default() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("A")],
                default_model: Some("A".into()),
                subagent_model: None,
                subagent_role_models: Default::default(),
            },
        )
        .unwrap();

        let name = append_model(&path, entry("B"), DefaultPolicy::IfUnset).unwrap();

        assert_eq!(name, "B");
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.default_model.as_deref(), Some("A"));
        assert_eq!(catalog.models.len(), 2);
    }

    /// `Always` 无视已有默认：引导/导入的语义就是「这次导入成为默认」。
    #[test]
    fn append_model_always_policy_overwrites_the_default() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("A")],
                default_model: Some("A".into()),
                subagent_model: Some("A".into()),
                subagent_role_models: Default::default(),
            },
        )
        .unwrap();

        let name = append_model(&path, entry("B"), DefaultPolicy::Always).unwrap();

        let catalog = load_catalog_from(&path);
        assert_eq!(name, "B");
        assert_eq!(catalog.default_model.as_deref(), Some("B"));
        // `subagent_model` 不归 append 管：它指向别的条目，动它就是擅自改配置。
        assert_eq!(catalog.subagent_model.as_deref(), Some("A"));
    }

    /// 重名必须加后缀，且要用**这一次**刚挑到的名字，不能与并发写者撞车。
    #[test]
    fn append_model_dedupes_display_names() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");

        let first = append_model(&path, entry("X"), DefaultPolicy::IfUnset).unwrap();
        let second = append_model(&path, entry("X"), DefaultPolicy::IfUnset).unwrap();
        let third = append_model(&path, entry("X"), DefaultPolicy::IfUnset).unwrap();

        assert_eq!(first, "X");
        assert_eq!(second, "X-2");
        assert_eq!(third, "X-3");
        assert_eq!(load_catalog_from(&path).models.len(), 3);
    }

    /// 未知名字必须报 NotFound 且**零落盘**：连 mtime 都不能动
    /// （无谓 rename 会让所有 watcher 白重读一次）。
    #[test]
    fn set_default_model_rejects_an_unknown_name_without_writing() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("A")],
                default_model: Some("A".into()),
                subagent_model: None,
                subagent_role_models: Default::default(),
            },
        )
        .unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();

        let error = set_default_model(&path, Some("nope")).unwrap_err();

        assert!(matches!(error, CatalogEditError::NotFound(ref name) if name == "nope"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
    }

    /// `None` 清空 subagent 覆盖 = 跟随全局默认。
    #[test]
    fn set_subagent_model_none_means_follow_global() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("A"), entry("B")],
                default_model: Some("A".into()),
                subagent_model: None,
                subagent_role_models: Default::default(),
            },
        )
        .unwrap();

        set_subagent_model(&path, Some("B")).unwrap();
        assert_eq!(
            load_catalog_from(&path).subagent_model.as_deref(),
            Some("B")
        );

        set_subagent_model(&path, None).unwrap();
        assert_eq!(load_catalog_from(&path).subagent_model, None);
    }

    /// 坏文件绝不静默重建：重建会扔掉别的条目的密钥。
    #[test]
    fn append_model_refuses_to_overwrite_a_corrupt_catalog() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let broken = "{ this is not valid json";
        std::fs::write(&path, broken).unwrap();

        let error = append_model(&path, entry("A"), DefaultPolicy::IfUnset).unwrap_err();

        assert!(matches!(error, CatalogEditError::Io(_)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
    }

    /// 老版 `models.json`（无 `subagent_role_models` 键）读成空 map；写回时同样
    /// 省略该键，保证旧文件的字节形状不被这一版改写。
    #[test]
    fn a_legacy_catalog_reads_as_empty_and_omits_the_role_map() {
        let raw = r#"{
            "models": [],
            "default_model": "main",
            "subagent_model": null
        }"#;
        let catalog: ModelCatalog = serde_json::from_str(raw).unwrap();
        assert!(catalog.subagent_role_models.is_empty());

        let value = serde_json::to_value(&catalog).unwrap();
        assert!(
            value.get("subagent_role_models").is_none(),
            "an empty role map must be omitted, got {value}"
        );
    }

    /// 落盘读路径（`parse_catalog`）同样容忍非法项；保存一份没有角色映射的
    /// 老文件时不得凭空长出 `subagent_role_models` 键。
    #[test]
    fn a_legacy_file_on_disk_stays_without_the_role_key_after_a_save() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            r#"{"models":[],"default_model":"main","subagent_model":null}"#,
        )
        .unwrap();

        let mut catalog = load_catalog_from(&path);
        assert!(catalog.subagent_role_models.is_empty());
        catalog.subagent_model = Some("main".into());
        save_catalog_to(&path, &catalog).unwrap();

        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            raw.get("subagent_role_models").is_none(),
            "a save must not introduce an empty role map, got {raw}"
        );
    }

    #[test]
    fn subagent_role_models_roundtrip_and_unknown_keys_ignored() {
        let raw = r#"{
            "models": [],
            "default_model": "main",
            "subagent_role_models": {
                "explore": "fast",
                "unknown_role": "bad",
                "plan": "   "
            }
        }"#;
        let catalog: ModelCatalog = serde_json::from_str(raw).unwrap();
        assert_eq!(catalog.subagent_role_models.len(), 1);
        assert_eq!(
            catalog
                .subagent_role_models
                .get(&SubagentRole::Explore)
                .map(String::as_str),
            Some("fast")
        );
    }

    /// 存在同名条目时校验通过并落盘；覆写、`None` 清除、未知名字报
    /// `CatalogEditError::NotFound`，且失败路径不得改动文件。
    #[test]
    fn set_subagent_role_model_sets_validates_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        let catalog = ModelCatalog {
            models: vec![entry("main"), entry("mini")],
            default_model: Some("main".into()),
            subagent_model: None,
            subagent_role_models: BTreeMap::new(),
        };
        save_catalog_to(&path, &catalog).unwrap();

        set_subagent_role_model(&path, SubagentRole::Explore, Some("mini")).unwrap();
        let loaded = load_catalog_from(&path);
        assert_eq!(
            loaded
                .subagent_role_models
                .get(&SubagentRole::Explore)
                .map(String::as_str),
            Some("mini")
        );

        let err = set_subagent_role_model(&path, SubagentRole::Review, Some("ghost")).unwrap_err();
        assert!(matches!(err, CatalogEditError::NotFound(_)));

        set_subagent_role_model(&path, SubagentRole::Explore, None).unwrap();
        let cleared = load_catalog_from(&path);
        assert!(
            !cleared
                .subagent_role_models
                .contains_key(&SubagentRole::Explore)
        );
    }

    /// The on-disk and on-wire shape of a role binding is `{"<role>": "<entry>"}`
    /// with the role spelled in snake_case. `model/list` and the desktop/TUI
    /// pickers read exactly that shape, so pin it directly instead of only
    /// asserting it transitively through a save/load round trip.
    #[test]
    fn a_role_binding_serializes_as_a_snake_case_role_to_entry_map() {
        let catalog = ModelCatalog {
            models: vec![entry("main"), entry("mini")],
            default_model: Some("main".into()),
            subagent_model: None,
            subagent_role_models: [
                (SubagentRole::Explore, "mini".to_string()),
                (SubagentRole::Review, "main".to_string()),
            ]
            .into_iter()
            .collect(),
        };

        let value = serde_json::to_value(&catalog).unwrap();
        assert_eq!(
            value["subagent_role_models"],
            serde_json::json!({ "explore": "mini", "review": "main" }),
            "role keys are the snake_case wire values, not the Rust variant names"
        );

        // An empty map is omitted entirely, so a legacy file keeps its shape.
        let empty = ModelCatalog {
            subagent_role_models: Default::default(),
            ..catalog
        };
        let value = serde_json::to_value(&empty).unwrap();
        assert!(
            value.get("subagent_role_models").is_none(),
            "no bindings must serialize to no key at all: {value}"
        );
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;
    use crate::config::RuntimeConfig;

    /// `config.rs` exposes no reusable test constructor, so build a complete
    /// literal here. The fields the resolver rewrites are deliberately set
    /// to recognizable "base" values so the tests can tell them apart.
    fn cfg() -> RuntimeConfig {
        RuntimeConfig {
            provider: "anthropic".into(),
            api_url: "https://base".into(),
            api_key: "base-key".into(),
            model: "base-model".into(),
            // Base values for the two fields the resolver also rewrites.
            api_style: yi_agent_core::ApiStyle::Chat,
            reasoning_effort: Some("base-effort".into()),
            max_tokens: None,
            max_turns: 200,
            max_resident_subagents: 64,
            max_direct_children: crate::config::DIRECT_CHILDREN_DEFAULT,
            subagent_timeout_policy: yi_agent_core::SubagentTimeoutPolicy::default(),
            workdir: std::path::PathBuf::from("."),
            system_prompt: None,
            append_system_prompt: None,
            compact_threshold: 1000,
            compact_ratio: 80,
            model_context_length: None,
            max_context_length: None,
            model_max_images: None,
            max_history_images: None,
            max_image_dimension: crate::config::MAX_IMAGE_DIMENSION_DEFAULT,
            compact_user_budget_tokens: 100,
            compact_tool_budget_tokens: 100,
            yolo: false,
            sandbox_promotable: false,
            sandbox: yi_agent_tools::SandboxMode::WorkspaceWrite,
            sandbox_writable_roots: Vec::new(),
            windows_strict_sandbox: false,
            skills_catalog_budget: 0,
            skills_catalog_budget_explicit: false,
            model_injected: false,
            notifications: true,
            notification_method: "auto".to_string(),
            notification_condition: "unfocused".to_string(),
            terminal_title: true,
            role_prompt: None,
        }
    }

    /// 只有 `models.json`、没有任何环境变量/CLI 参数时，`run` 必须能起得来。
    ///
    /// `run_agent`（TUI）一直先 `resolve_effective` 再判定，而 `run_headless`
    /// 曾经直接拿裸配置判定——于是「按设置页配好模型、但没设环境变量」的机器上
    /// `yi-agent run` 误报「尚未配置模型」，TUI 用同一份清单却正常。
    /// 两个入口都必须在 `resolve_effective` 之后用 `is_usable` 判定，这条测试
    /// 钉住这条语义。
    #[test]
    fn a_catalog_only_model_counts_as_configured() {
        let mut base = cfg();
        base.api_key.clear();
        let empty = ModelCatalog::default();

        assert!(
            !is_usable(&resolve_effective(&base, &empty, None)),
            "a bare config with no key and an empty catalog must be unusable"
        );

        let catalog = ModelCatalog {
            models: vec![ModelEntry {
                name: "catalog-only".into(),
                provider: ModelProvider::Openai,
                api_url: "https://example.invalid/v1".into(),
                model: "catalog-only-model".into(),
                api_key: "sk-from-catalog".into(),
                api_style: None,
                reasoning_effort: None,
                reasoning_capabilities: None,
                context_length: None,
                max_tokens: None,
                limits: None,
            }],
            default_model: Some("catalog-only".into()),
            subagent_model: None,
            ..Default::default()
        };
        assert!(
            is_usable(&resolve_effective(&base, &catalog, None)),
            "a model that exists only in models.json must count as configured"
        );
    }

    /// ChatGPT 订阅条目不带 API Key（凭证来自 OAuth 存储），但模型名仍是硬门槛。
    #[test]
    fn is_usable_accepts_openai_chatgpt_without_an_api_key() {
        let mut chatgpt = cfg();
        chatgpt.provider = "openai_chatgpt".into();
        chatgpt.api_key.clear();
        chatgpt.model = "gpt-5.3-codex".into();
        assert!(
            is_usable(&chatgpt),
            "an openai_chatgpt entry must be usable with no api_key (credentials come from OAuth)"
        );

        let mut nameless = chatgpt.clone();
        nameless.model = "   ".into();
        assert!(
            !is_usable(&nameless),
            "an openai_chatgpt entry still needs a model"
        );
    }

    /// 回归：按键计费的 provider 空 key 仍然不可用。
    #[test]
    fn is_usable_still_requires_an_api_key_for_keyed_providers() {
        for provider in ["anthropic", "openai"] {
            let mut keyed = cfg();
            keyed.provider = provider.into();
            keyed.api_key.clear();
            assert!(
                !is_usable(&keyed),
                "{provider} without an api_key must stay unusable"
            );
        }
    }

    /// 角色路由测试用的最小条目：`name` / `model` 由测试自己覆写。
    fn entry(name: &str) -> ModelEntry {
        ModelEntry {
            name: name.to_string(),
            provider: ModelProvider::Anthropic,
            api_url: "https://x".into(),
            model: "claude-x".into(),
            api_key: "sk-secret-1234".into(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        }
    }

    fn openai_entry(api_style: Option<&str>, effort: Option<&str>) -> ModelEntry {
        ModelEntry {
            name: "L".into(),
            provider: ModelProvider::Openai,
            api_url: "https://l".into(),
            model: "m".into(),
            api_key: "k".into(),
            api_style: api_style.map(str::to_string),
            reasoning_effort: effort.map(str::to_string),
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        }
    }

    fn caps(
        chat: Option<(&[&str], Option<&str>)>,
        responses: Option<(&[&str], Option<&str>)>,
    ) -> ReasoningCapabilities {
        let conv = |v: Option<(&[&str], Option<&str>)>| {
            v.map(|(tiers, err)| ChannelCapability {
                supported: tiers.iter().map(|s| s.to_string()).collect(),
                probed_at: 1,
                error: err.map(str::to_string),
            })
        };
        ReasoningCapabilities {
            chat: conv(chat),
            responses: conv(responses),
            anthropic: None,
        }
    }

    #[test]
    fn an_unsupported_default_effort_is_dropped_at_resolve_time() {
        let catalog = ModelCatalog {
            models: vec![ModelEntry {
                reasoning_capabilities: Some(caps(Some((&["low"], None)), None)),
                ..openai_entry(Some("chat"), Some("high"))
            }],
            default_model: Some("L".into()),
            subagent_model: None,
            ..Default::default()
        };
        let out = resolve_effective(&cfg(), &catalog, None);
        assert_eq!(
            out.reasoning_effort, None,
            "an unsupported tier must not be sent at all"
        );
    }

    #[test]
    fn a_supported_default_effort_survives_resolution() {
        let catalog = ModelCatalog {
            models: vec![ModelEntry {
                reasoning_capabilities: Some(caps(Some((&["low", "high"], None)), None)),
                ..openai_entry(Some("chat"), Some("high"))
            }],
            default_model: Some("L".into()),
            subagent_model: None,
            ..Default::default()
        };
        assert_eq!(
            resolve_effective(&cfg(), &catalog, None).reasoning_effort,
            Some("high".to_string())
        );
    }

    #[test]
    fn an_unknown_capability_keeps_the_default_effort() {
        let entry = openai_entry(Some("chat"), Some("high"));
        assert!(effort_is_allowed(&entry, "high"), "unknown must not block");
        assert_eq!(supported_efforts(&entry), None);
    }

    #[test]
    fn a_probe_error_is_treated_as_unknown_not_as_zero_tiers() {
        let entry = ModelEntry {
            reasoning_capabilities: Some(caps(None, Some((&[], Some("HTTP 401"))))),
            ..openai_entry(Some("responses"), Some("high"))
        };
        assert_eq!(
            supported_efforts(&entry),
            None,
            "an errored probe says nothing about which tiers work"
        );
        assert!(effort_is_allowed(&entry, "high"));
    }

    /// 明确的「七档全被拒」是结论而非未知：UI 该显示零个档位，运行期必须拦下。
    #[test]
    fn an_empty_but_trustworthy_list_blocks_every_tier() {
        let entry = ModelEntry {
            reasoning_capabilities: Some(caps(Some((&[], None)), None)),
            ..openai_entry(Some("chat"), Some("high"))
        };
        assert_eq!(supported_efforts(&entry), Some(Vec::new()));
        assert!(!effort_is_allowed(&entry, "high"));
    }

    #[test]
    fn auto_prefers_responses_but_falls_back_to_a_trustworthy_chat() {
        let both = ModelEntry {
            reasoning_capabilities: Some(caps(Some((&["low"], None)), Some((&["high"], None)))),
            ..openai_entry(None, None)
        };
        assert_eq!(effective_channel(&both), "responses");
        assert_eq!(supported_efforts(&both), Some(vec!["high".to_string()]));

        let chat_only = ModelEntry {
            reasoning_capabilities: Some(caps(Some((&["low"], None)), None)),
            ..openai_entry(None, None)
        };
        assert_eq!(effective_channel(&chat_only), "chat");
        assert_eq!(supported_efforts(&chat_only), Some(vec!["low".to_string()]));

        // chat 有记录但出错、responses 没有 → 仍是 responses（未知），
        // 不能把「chat 那轮失败」当成 chat 支持集合。
        let errored_chat = ModelEntry {
            reasoning_capabilities: Some(caps(Some((&[], Some("boom"))), None)),
            ..openai_entry(None, None)
        };
        assert_eq!(effective_channel(&errored_chat), "responses");
        assert_eq!(supported_efforts(&errored_chat), None);
    }

    #[test]
    fn an_explicit_api_style_pins_the_channel() {
        let entry = ModelEntry {
            reasoning_capabilities: Some(caps(Some((&["low"], None)), Some((&["high"], None)))),
            ..openai_entry(Some("chat"), None)
        };
        assert_eq!(effective_channel(&entry), "chat");
        assert_eq!(supported_efforts(&entry), Some(vec!["low".to_string()]));
    }

    #[test]
    fn an_anthropic_entry_only_looks_at_the_anthropic_slot() {
        let entry = ModelEntry {
            reasoning_capabilities: Some(ReasoningCapabilities {
                chat: Some(ChannelCapability {
                    supported: vec!["low".into()],
                    probed_at: 1,
                    error: None,
                }),
                ..Default::default()
            }),
            ..openai_entry(None, None)
        };
        let mut entry = entry;
        entry.provider = ModelProvider::Anthropic;
        assert_eq!(effective_channel(&entry), "anthropic");
        assert_eq!(supported_efforts(&entry), None);
    }

    fn catalog() -> ModelCatalog {
        ModelCatalog {
            models: vec![
                ModelEntry {
                    name: "A".into(),
                    provider: ModelProvider::Anthropic,
                    api_url: "https://a".into(),
                    model: "model-a".into(),
                    api_key: "key-a".into(),
                    api_style: None,
                    reasoning_effort: None,
                    reasoning_capabilities: None,
                    context_length: None,
                    max_tokens: None,
                    limits: None,
                },
                ModelEntry {
                    name: "B".into(),
                    provider: ModelProvider::Openai,
                    api_url: "https://b".into(),
                    model: "model-b".into(),
                    api_key: "key-b".into(),
                    api_style: None,
                    reasoning_effort: None,
                    reasoning_capabilities: None,
                    context_length: None,
                    max_tokens: None,
                    limits: None,
                },
            ],
            default_model: Some("A".into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
        }
    }

    /// `max_tokens` 与 `context_length` 同一条宽容口径：缺失、`null`、`0`、非法值
    /// 均降级为 `None`（不向服务端发该字段），且坏值不能让整条模型被跳过。
    #[test]
    fn model_entry_max_tokens_omitted_or_zero_resolves_to_none() {
        let cases = [
            ("missing", String::new()),
            ("null", r#","max_tokens":null"#.to_string()),
            ("zero", r#","max_tokens":0"#.to_string()),
            ("negative", r#","max_tokens":-1"#.to_string()),
            ("float", r#","max_tokens":1.5"#.to_string()),
            ("non-numeric string", r#","max_tokens":"8192""#.to_string()),
        ];
        for (case, field) in cases {
            let json = format!(
                r#"{{"models":[{{"name":"A","provider":"openai","api_url":"https://a","model":"m"{field}}}]}}"#
            );
            let catalog = parse_catalog(&json, Path::new("x")).unwrap();
            assert_eq!(catalog.models.len(), 1, "{case}: entry must survive");
            // `0` 是合法 u32，归一化发生在 `resolve_effective`；其余各形态直接读作 `None`。
            assert!(
                matches!(catalog.models[0].max_tokens, None | Some(0)),
                "{case}: only absent/zero/invalid may survive parsing, got {:?}",
                catalog.models[0].max_tokens
            );
            let out = resolve_effective(&cfg(), &catalog, Some("A"));
            assert_eq!(
                out.max_tokens, None,
                "{case}: must resolve to None, never to a default number"
            );
        }
    }

    /// 正整数 `max_tokens` 从 `models.json` 读入后经 `resolve_effective` 精确透传。
    #[test]
    fn model_entry_max_tokens_positive_flows_through_resolve_effective() {
        let json = r#"{"models":[{"name":"A","provider":"openai","api_url":"https://a","model":"m",
            "max_tokens":8192}]}"#;
        let catalog = parse_catalog(json, Path::new("x")).unwrap();
        assert_eq!(catalog.models[0].max_tokens, Some(8192));
        let out = resolve_effective(&cfg(), &catalog, Some("A"));
        assert_eq!(out.max_tokens, Some(8192));
    }

    #[test]
    fn a_session_override_wins() {
        let out = resolve_effective(&cfg(), &catalog(), Some("B"));
        assert_eq!(out.provider, "openai");
        assert_eq!(out.api_url, "https://b");
        assert_eq!(out.model, "model-b");
        assert_eq!(out.api_key, "key-b");
    }

    #[test]
    fn a_dangling_override_falls_back_to_the_default() {
        let out = resolve_effective(&cfg(), &catalog(), Some("gone"));
        assert_eq!(out.model, "model-a");
    }

    #[test]
    fn an_injection_beats_the_catalog_default() {
        let mut base = cfg();
        base.model_injected = true;
        base.model = "injected-model".into();
        let out = resolve_effective(&base, &catalog(), None);
        assert_eq!(out.model, "injected-model");
    }

    #[test]
    fn a_session_override_still_beats_an_injection() {
        let mut base = cfg();
        base.model_injected = true;
        base.model = "injected-model".into();
        let out = resolve_effective(&base, &catalog(), Some("B"));
        assert_eq!(out.model, "model-b");
    }

    #[test]
    fn no_default_falls_back_to_cfg() {
        let base = cfg();
        let empty = ModelCatalog::default();
        let out = resolve_effective(&base, &empty, None);
        assert_eq!(out.model, base.model);
        assert_eq!(out.api_url, base.api_url);
    }

    /// 条目改写的是四个身份字段（provider/api_url/api_key/model）与两个通道字段
    /// （api_style/reasoning_effort）；其余字段必须原样带过。
    #[test]
    fn only_the_model_identity_fields_change() {
        let base = cfg();
        let out = resolve_effective(&base, &catalog(), Some("B"));
        assert_eq!(out.workdir, base.workdir);
        assert_eq!(out.sandbox, base.sandbox);
        assert_eq!(out.max_turns, base.max_turns);
    }

    #[test]
    fn subagent_falls_back_to_default_then_cfg() {
        let cat = catalog();
        let (eff, hit) = resolve_subagent_effective(&cfg(), &cat, None);
        assert_eq!(eff.model, "model-a");
        assert_eq!(hit.as_deref(), Some("A"));
        let mut cat2 = cat.clone();
        cat2.subagent_model = Some("B".into());
        let (eff, hit) = resolve_subagent_effective(&cfg(), &cat2, None);
        assert_eq!(eff.model, "model-b");
        assert_eq!(hit.as_deref(), Some("B"));
        let (eff, hit) = resolve_subagent_effective(&cfg(), &ModelCatalog::default(), None);
        assert_eq!(eff.model, "base-model");
        assert_eq!(hit, None);
    }

    #[test]
    fn resolve_effective_carries_api_style_and_effort_from_the_entry() {
        let mut cat = catalog();
        cat.models[1].api_style = Some("responses".into());
        cat.models[1].reasoning_effort = Some("low".into());
        let out = resolve_effective(&cfg(), &cat, Some("B"));
        assert_eq!(out.reasoning_effort.as_deref(), Some("low"));
        assert_eq!(out.api_style.as_str(), "responses");
    }

    #[test]
    fn resolve_effective_carries_the_image_limit() {
        let mut cat = catalog();
        cat.models[1].limits = Some(ModelLimits {
            max_images: Some(10),
            probed_at: 1,
            error: None,
        });
        let out = resolve_effective(&cfg(), &cat, Some("B"));
        assert_eq!(out.model_max_images, Some(10));
    }

    /// 探测跑过了但**没得出结论**（`max_images: None`，`error` 有原因）⇒ 同样不裁剪。
    ///
    /// 这条挡的是最坏的一种「自作聪明」：把「探测失败」当成「上限 0」，于是每张图
    /// 都被换掉，模型从此完全看不见任何图片。两者在数据上只差一层 `Option`，在这里
    /// 必须分得清清楚楚。
    #[test]
    fn a_failed_image_probe_leaves_the_limit_unset() {
        let base = cfg();
        let mut cat = catalog();
        cat.models[1].limits = Some(ModelLimits {
            max_images: None,
            probed_at: 7,
            error: Some("HTTP 401".into()),
        });
        let out = resolve_effective(&base, &cat, Some("B"));
        assert_eq!(
            out.model_max_images, None,
            "a failed probe must not be read as a zero-image limit"
        );
        assert_eq!(out.model_max_images, base.model_max_images);
    }

    /// 条目从未探测 ⇒ 保持 cfg 原值（正常是 `None`）。
    #[test]
    fn an_unprobed_entry_leaves_the_limit_alone() {
        let base = cfg();
        let out = resolve_effective(&base, &catalog(), Some("A"));
        assert_eq!(out.model_max_images, base.model_max_images);
    }

    #[test]
    fn resolve_effective_defaults_to_auto_and_no_effort_when_entry_silent() {
        let out = resolve_effective(&cfg(), &catalog(), Some("A"));
        assert_eq!(out.reasoning_effort, None);
        assert_eq!(out.api_style.as_str(), "auto");
    }

    #[test]
    fn an_entrys_context_length_recomputes_the_compact_threshold() {
        let mut cat = catalog();
        cat.models[1].context_length = Some(100_000);
        // cfg() defaults to compact_ratio 80.
        let out = resolve_effective(&cfg(), &cat, Some("B"));
        assert_eq!(out.model_context_length, Some(100_000));
        assert_eq!(out.compact_threshold, 80_000);
    }

    #[test]
    fn a_silent_context_length_leaves_the_threshold_alone() {
        let base = cfg();
        let out = resolve_effective(&base, &catalog(), Some("A"));
        assert_eq!(out.compact_threshold, base.compact_threshold);
    }

    /// `context_length: 0` 是手写 `models.json` 里可达的输入。它必须被当成"未声明"：
    /// 阈值保持 cfg 原值，否则 `compact_threshold == 0` 会让每一轮都触发压缩。
    #[test]
    fn a_zero_context_length_is_treated_as_silent() {
        let base = cfg();
        let mut cat = catalog();
        cat.models[1].context_length = Some(0);
        let out = resolve_effective(&base, &cat, Some("B"));
        assert_eq!(out.compact_threshold, base.compact_threshold);
    }

    /// 一个被误写成原始窗口/字符数的超大值不能在 `length * ratio` 上溢出：
    /// debug 构建会 panic（会话启动路径），release 会静默回绕。u64 中间量必须让它算完。
    #[test]
    fn a_huge_context_length_saturates_instead_of_overflowing() {
        let mut cat = catalog();
        cat.models[1].context_length = Some(1_000_000_000);
        // cfg() 的 compact_ratio 为 80（非零），正是会溢出的倍数。
        let out = resolve_effective(&cfg(), &cat, Some("B"));
        assert_eq!(
            out.compact_threshold,
            (1_000_000_000u64 * 80 / 100).min(u64::from(u32::MAX)) as u32
        );
    }
    #[test]
    fn resolve_subagent_effective_follows_four_tier_fallback() {
        let mut mini = entry("mini");
        mini.model = "claude-haiku".into();
        let mut sub = entry("sub");
        sub.model = "claude-sonnet".into();
        let mut def = entry("def");
        def.model = "claude-opus".into();

        let mut catalog = ModelCatalog {
            models: vec![mini, sub, def],
            default_model: Some("def".into()),
            subagent_model: Some("sub".into()),
            subagent_role_models: BTreeMap::from([(SubagentRole::Explore, "mini".into())]),
        };
        let mut cfg = cfg();
        cfg.model = "fallback-cfg".into();

        let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, Some(SubagentRole::Explore));
        assert_eq!(eff.model, "claude-haiku");
        assert_eq!(hit.as_deref(), Some("mini"));

        let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, Some(SubagentRole::Plan));
        assert_eq!(eff.model, "claude-sonnet");
        assert_eq!(hit.as_deref(), Some("sub"));

        catalog.subagent_model = None;
        let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, Some(SubagentRole::Plan));
        assert_eq!(eff.model, "claude-opus");
        assert_eq!(hit.as_deref(), Some("def"));

        catalog.default_model = None;
        let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, None);
        assert_eq!(eff.model, "fallback-cfg");
        assert_eq!(hit, None);
    }

    /// 角色映射指向一个已删除的条目：视为未配置，继续往下回落，不得产出悬空命中。
    #[test]
    fn a_dangling_role_reference_falls_through_to_subagent_model() {
        let mut sub = entry("sub");
        sub.model = "claude-sonnet".into();
        let mut def = entry("def");
        def.model = "claude-opus".into();
        let catalog = ModelCatalog {
            models: vec![sub, def],
            default_model: Some("def".into()),
            subagent_model: Some("sub".into()),
            subagent_role_models: BTreeMap::from([(SubagentRole::Explore, "deleted".into())]),
        };
        let cfg = cfg();
        let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, Some(SubagentRole::Explore));
        assert_eq!(eff.model, "claude-sonnet");
        assert_eq!(hit.as_deref(), Some("sub"));
    }

    /// 整包注入（`model_injected`）语义与 `resolve_effective` 一致：角色/子代理
    /// 覆盖仍然优先，但其后的 `default_model` 不再参与，直接回退进程 cfg。
    #[test]
    fn injected_model_blocks_the_default_tier_but_not_the_overrides() {
        let mut mini = entry("mini");
        mini.model = "claude-haiku".into();
        let mut def = entry("def");
        def.model = "claude-opus".into();
        let catalog = ModelCatalog {
            models: vec![mini, def],
            default_model: Some("def".into()),
            subagent_model: None,
            subagent_role_models: BTreeMap::from([(SubagentRole::Explore, "mini".into())]),
        };
        let mut cfg = cfg();
        cfg.model = "injected-cfg".into();
        cfg.model_injected = true;

        let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, Some(SubagentRole::Explore));
        assert_eq!(eff.model, "claude-haiku");
        assert_eq!(hit.as_deref(), Some("mini"));

        let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, Some(SubagentRole::Plan));
        assert_eq!(eff.model, "injected-cfg");
        assert_eq!(hit, None);
    }

    /// `Chore` 走与既有角色完全相同的落盘 / 命中 / 清除回退链：
    /// 设置后写入 `subagent_role_models.chore`，清除后退回 `subagent_model`。
    #[test]
    fn chore_role_sets_resolves_and_falls_back_when_cleared() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let mut main = entry("main");
        main.model = "m-main".into();
        let mut sub = entry("sub");
        sub.model = "m-sub".into();
        let mut cheap = entry("cheap");
        cheap.model = "m-cheap".into();
        let initial = ModelCatalog {
            models: vec![main, sub, cheap],
            default_model: Some("main".into()),
            subagent_model: Some("sub".into()),
            subagent_role_models: BTreeMap::new(),
        };
        save_catalog_to(&path, &initial).unwrap();

        set_subagent_role_model(&path, SubagentRole::Chore, Some("cheap")).unwrap();
        let loaded = load_catalog_from(&path);
        assert_eq!(
            loaded
                .subagent_role_models
                .get(&SubagentRole::Chore)
                .map(String::as_str),
            Some("cheap")
        );
        let cfg = cfg();
        let (eff, hit) = resolve_subagent_effective(&cfg, &loaded, Some(SubagentRole::Chore));
        assert_eq!(hit.as_deref(), Some("cheap"));
        assert_eq!(eff.model, "m-cheap");

        set_subagent_role_model(&path, SubagentRole::Chore, None).unwrap();
        let cleared = load_catalog_from(&path);
        let (eff_fb, hit_fb) =
            resolve_subagent_effective(&cfg, &cleared, Some(SubagentRole::Chore));
        assert_eq!(hit_fb.as_deref(), Some("sub"));
        assert_eq!(eff_fb.model, "m-sub");
    }

    /// 同目录存在 `magpie.models.json` 时，读取清单应合并其中的条目，且：
    /// 1) 用户主清单 `models.json` 同名条目优先；
    /// 2) 叠加文件里的指针字段（default/subagent/role）被忽略；
    /// 3) 即使主清单不存在也能读到叠加条目；
    /// 4) 严格读取 `try_load_catalog_from` 绝不把叠加条目混入主清单写路径。
    #[test]
    fn load_catalog_merges_magpie_overlay_without_polluting_primary_writes() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let overlay_path = magpie_models_path_for(&path).unwrap();
        assert_eq!(overlay_path, dir.path().join("magpie.models.json"));
        assert!(magpie_models_path_for(&overlay_path).is_none());

        // 主清单尚不存在时，仍能读到叠加条目，且叠加文件里的指针字段不会生效。
        std::fs::write(
            &overlay_path,
            r#"{
                "models": [
                    {"name":"magpie/a","provider":"openai","api_url":"http://127.0.0.1:3425/v1","model":"a","api_key":"k-magpie"},
                    {"name":"shared","provider":"openai","api_url":"http://127.0.0.1:3425/v1","model":"overlay-model","api_key":"k-overlay"}
                ],
                "default_model": "magpie/a",
                "subagent_model": "magpie/a",
                "subagent_role_models": { "explore": "magpie/a" }
            }"#,
        )
        .unwrap();
        let overlay_only = load_catalog_from(&path);
        assert_eq!(overlay_only.models.len(), 2);
        assert!(overlay_only.default_model.is_none());
        assert!(overlay_only.subagent_model.is_none());
        assert!(overlay_only.subagent_role_models.is_empty());

        // 写入主清单后：用户同名条目 `shared` 优先，非冲突叠加条目追加在后。
        let mut user_shared = entry("shared");
        user_shared.model = "user-model".into();
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![user_shared],
                default_model: Some("magpie/a".into()),
                subagent_model: None,
                subagent_role_models: BTreeMap::new(),
            },
        )
        .unwrap();

        let merged = load_catalog_from(&path);
        let names: Vec<&str> = merged.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["shared", "magpie/a"]);
        assert_eq!(merged.models[0].model, "user-model");
        assert_eq!(merged.default_model.as_deref(), Some("magpie/a"));

        // `try_load_catalog_from` 仅读主清单，保证 update/save 永不把叠加条目写回 models.json。
        let primary_only = try_load_catalog_from(&path).unwrap();
        let primary_names: Vec<&str> = primary_only
            .models
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(primary_names, vec!["shared"]);

        // 对叠加条目设置指针应成功，且只改写 models.json 的指针，不把叠加条目复制进 models.json。
        set_default_model(&path, Some("magpie/a")).unwrap();
        set_subagent_model(&path, Some("magpie/a")).unwrap();
        set_subagent_role_model(&path, SubagentRole::Explore, Some("magpie/a")).unwrap();

        let raw_primary = try_load_catalog_from(&path).unwrap();
        assert_eq!(raw_primary.models.len(), 1);
        assert_eq!(raw_primary.models[0].name, "shared");
        assert_eq!(raw_primary.default_model.as_deref(), Some("magpie/a"));
        assert_eq!(raw_primary.subagent_model.as_deref(), Some("magpie/a"));
        assert_eq!(
            raw_primary
                .subagent_role_models
                .get(&SubagentRole::Explore)
                .map(String::as_str),
            Some("magpie/a")
        );

        // 追加与叠加层同名的用户条目时应自动避让（加 `-2` 后缀）。
        let added = append_model(&path, entry("magpie/a"), DefaultPolicy::IfUnset).unwrap();
        assert_eq!(added, "magpie/a-2");
    }

    /// 叠加文件被 Magpie 断开后留空 `{}` 或损坏时，不得影响用户主清单。
    #[test]
    fn load_catalog_tolerates_empty_or_corrupt_magpie_overlay() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let overlay_path = magpie_models_path_for(&path).unwrap();
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("mine")],
                default_model: Some("mine".into()),
                subagent_model: None,
                subagent_role_models: BTreeMap::new(),
            },
        )
        .unwrap();

        std::fs::write(&overlay_path, "{}").unwrap();
        let after_empty = load_catalog_from(&path);
        assert_eq!(after_empty.models.len(), 1);
        assert_eq!(after_empty.models[0].name, "mine");

        std::fs::write(&overlay_path, "{ broken json").unwrap();
        let after_corrupt = load_catalog_from(&path);
        assert_eq!(after_corrupt.models.len(), 1);
        assert_eq!(after_corrupt.models[0].name, "mine");
    }

    /// `CatalogWatcher` 必须同时感知 `magpie.models.json` 的新增、变更、损坏保留旧值与断开清空。
    #[test]
    fn watcher_tracks_magpie_overlay_changes_and_keeps_last_good_on_corrupt_overlay() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let overlay_path = magpie_models_path_for(&path).unwrap();
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("mine")],
                default_model: Some("mine".into()),
                subagent_model: None,
                subagent_role_models: BTreeMap::new(),
            },
        )
        .unwrap();

        let watcher = CatalogWatcher::new(path.clone());
        let initial = watcher.current();
        assert_eq!(initial.models.len(), 1);
        assert!(std::sync::Arc::ptr_eq(&initial, &watcher.current()));

        // Magpie 写入叠加文件后，watcher 无需改 models.json 即可热重载出新条目。
        std::fs::write(
            &overlay_path,
            r#"{"models":[{"name":"magpie/a","provider":"openai","api_url":"http://127.0.0.1:3425/v1","model":"a","api_key":"k"}]}"#,
        )
        .unwrap();
        let connected = watcher.current();
        let names: Vec<&str> = connected.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["mine", "magpie/a"]);

        // 叠加文件半写损坏：保留上一次可用快照，且不推进指纹。
        std::fs::write(&overlay_path, "{ half-written").unwrap();
        let during_corrupt = watcher.current();
        assert!(std::sync::Arc::ptr_eq(&connected, &during_corrupt));

        // 叠加文件恢复（如目录刷新）：下一次 current() 立即生效。
        std::fs::write(
            &overlay_path,
            r#"{"models":[{"name":"magpie/b","provider":"openai","api_url":"http://127.0.0.1:3425/v1","model":"b","api_key":"k2"}]}"#,
        )
        .unwrap();
        let updated = watcher.current();
        let updated_names: Vec<&str> = updated.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(updated_names, vec!["mine", "magpie/b"]);

        // Magpie 断开（DelJSON 后留下 `{}`）：回到仅剩用户主清单。
        std::fs::write(&overlay_path, "{}").unwrap();
        let disconnected = watcher.current();
        let disconnected_names: Vec<&str> = disconnected
            .models
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(disconnected_names, vec!["mine"]);

        // 叠加文件损坏期间，用户更新主清单 `models.json` 仍必须立刻生效。
        std::fs::write(
            &overlay_path,
            r#"{"models":[{"name":"magpie/c","provider":"openai","api_url":"http://127.0.0.1:3425/v1","model":"c","api_key":"k3"}]}"#,
        )
        .unwrap();
        let before_corrupt = watcher.current();
        assert_eq!(before_corrupt.models.len(), 2);
        std::fs::write(&overlay_path, "{ broken overlay").unwrap();
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("mine"), entry("mine-2")],
                default_model: Some("mine-2".into()),
                subagent_model: None,
                subagent_role_models: BTreeMap::new(),
            },
        )
        .unwrap();
        let primary_reloaded = watcher.current();
        let primary_reloaded_names: Vec<&str> = primary_reloaded
            .models
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(primary_reloaded_names, vec!["mine", "mine-2", "magpie/c"]);
        assert_eq!(primary_reloaded.default_model.as_deref(), Some("mine-2"));

        // 叠加文件被直接删除（而非留空 `{}`）也能热重载移除叠加条目。
        std::fs::remove_file(&overlay_path).unwrap();
        let removed = watcher.current();
        let removed_names: Vec<&str> = removed.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(removed_names, vec!["mine", "mine-2"]);
    }
}
