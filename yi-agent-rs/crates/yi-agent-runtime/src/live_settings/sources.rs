//! 固定来源解析：显式 override > 真实启动环境变量 > 当前 settings > 默认值。
//!
//! 本模块只做**数据**：`capture` 在初始装配时把真实存在的 override / env 取值
//! 冻结成一张 FIELDS 标量表，`resolve` 再把它与**当前** settings 快照合并成
//! 一次可用的有效值。运行期设置变化只需重新 `resolve`，不需要重建本表。
//!
//! 三条硬约束（见 spec 与 Task 3 brief）：
//! 1. 只保留真实存在的来源。初次合并的结果、父会话默认值都不会被固化成 override。
//! 2. 模型 / 凭据键永不进入本表：本表只描述 FIELDS 的运行标量。
//! 3. 两个 Frozen 类型不提供 serde 接口，手写 `Debug` 只显示键名与来源，绝不
//!    显示取值——值里可能有提示词。

use std::collections::BTreeMap;

use serde_json::Value;

use crate::config::{self, ConfigOverrides};
use crate::settings::{FIELDS, FieldType, Settings};

/// 一个值的固定来源。
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueSource {
    /// CLI 覆盖项（或 GUI 请求显式传入的覆盖）。
    Override,
    /// 真实进程环境变量。
    Environment,
    /// 当前 settings 快照（只在 [`EffectiveRuntimeSettings`] 里出现）。
    Settings,
    /// 字段默认值（只在 [`EffectiveRuntimeSettings`] 里出现）。
    Default,
}

/// 一个被冻结的值及其来源。
#[derive(Clone, PartialEq, Eq)]
pub struct FrozenRuntimeValue {
    pub value: Value,
    pub source: ValueSource,
}

impl std::fmt::Debug for FrozenRuntimeValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FrozenRuntimeValue")
            .field("value", &"<redacted>")
            .field("source", &self.source)
            .finish()
    }
}

/// 初始装配时冻结的 override / env 取值表。
///
/// 空表是合法默认：显式无环境测试与宿主可用 `Default` 表示「没有任何固定来源」。
#[derive(Clone, Default)]
pub struct FrozenRuntimeSources {
    values: BTreeMap<String, FrozenRuntimeValue>,
}

impl std::fmt::Debug for FrozenRuntimeSources {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 只暴露键名与来源：取值可能包含提示词等用户内容。
        let keys: BTreeMap<&str, ValueSource> = self
            .values
            .iter()
            .map(|(key, frozen)| (key.as_str(), frozen.source))
            .collect();
        formatter
            .debug_struct("FrozenRuntimeSources")
            .field("values", &keys)
            .finish()
    }
}

/// 一次合并的结果：16 个运行字段的有效值与各自来源。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffectiveRuntimeSettings {
    pub values: BTreeMap<String, Value>,
    pub sources: BTreeMap<String, ValueSource>,
}

impl FrozenRuntimeSources {
    /// 从覆盖项与真实进程环境变量抽取适用的固定来源。
    ///
    /// 只读取 FIELDS 里存在 override / env 入口的键；每字段的解析规则与
    /// 旧 `config.rs` 完全一致（数字按目标宽度解析，非法值忽略回落；
    /// `YI_AGENT_SANDBOX` 非法仍然报错；空 `system_prompt` 记为 `null`，
    /// 表示「显式清空」，因此能压过 settings）。
    ///
    /// 返回前调用 [`Self::validate`]。
    pub fn capture(overrides: &ConfigOverrides) -> anyhow::Result<Self> {
        let mut values = BTreeMap::new();

        // ---- 覆盖项层 ----
        if let Some(value) = overrides.max_turns {
            insert_override(&mut values, "agent.max_turns", Value::from(value));
        }
        if let Some(value) = overrides.system_prompt.clone() {
            insert_override(
                &mut values,
                "agent.system_prompt",
                if value.is_empty() {
                    Value::Null
                } else {
                    Value::String(value)
                },
            );
        }
        if let Some(value) = overrides.skills_catalog_budget {
            insert_override(
                &mut values,
                "agent.skills_catalog_budget",
                Value::from(value as u64),
            );
        }
        if let Some(value) = overrides.compact_ratio {
            insert_override(&mut values, "compact.ratio", Value::from(value));
        }
        if let Some(value) = overrides.compact_user_budget_tokens {
            insert_override(
                &mut values,
                "compact.user_budget_tokens",
                Value::from(value as u64),
            );
        }
        if let Some(value) = overrides.compact_tool_budget_tokens {
            insert_override(
                &mut values,
                "compact.tool_budget_tokens",
                Value::from(value as u64),
            );
        }
        if let Some(mode) = overrides.sandbox {
            insert_override(
                &mut values,
                "startup.sandbox",
                Value::String(mode.as_str().to_string()),
            );
        }
        if let Some(value) = overrides.max_history_images {
            insert_override(&mut values, "vision.max_history_images", Value::from(value));
        }
        if let Some(value) = overrides.max_image_dimension {
            insert_override(
                &mut values,
                "vision.max_image_dimension",
                Value::from(value),
            );
        }

        // ---- 真实环境变量层（同一键已有 override 时不再读）----
        if !values.contains_key("agent.max_turns")
            && let Some(value) = env_parse::<u32>("YI_AGENT_MAX_TURNS")
        {
            insert_environment(&mut values, "agent.max_turns", Value::from(value));
        }
        if !values.contains_key("agent.max_direct_children")
            && let Some(value) = env_parse::<u16>("YI_AGENT_MAX_DIRECT_CHILDREN")
        {
            insert_environment(&mut values, "agent.max_direct_children", Value::from(value));
        }
        if !values.contains_key("agent.max_resident_subagents")
            && let Some(value) = env_parse::<u16>("YI_AGENT_MAX_RESIDENT_SUBAGENTS")
        {
            insert_environment(
                &mut values,
                "agent.max_resident_subagents",
                Value::from(value),
            );
        }
        if !values.contains_key("agent.system_prompt")
            && let Ok(value) = std::env::var("YI_AGENT_SYSTEM_PROMPT")
        {
            insert_environment(
                &mut values,
                "agent.system_prompt",
                if value.is_empty() {
                    Value::Null
                } else {
                    Value::String(value)
                },
            );
        }
        if !values.contains_key("agent.skills_catalog_budget")
            && let Some(value) = env_parse::<usize>("YI_AGENT_SKILLS_CATALOG_BUDGET")
        {
            insert_environment(
                &mut values,
                "agent.skills_catalog_budget",
                Value::from(value as u64),
            );
        }
        if !values.contains_key("compact.ratio")
            && let Some(value) = env_parse::<u32>("YI_AGENT_COMPACT_RATIO")
        {
            insert_environment(&mut values, "compact.ratio", Value::from(value));
        }
        if !values.contains_key("compact.max_context_length")
            && let Some(value) = env_parse_in_range(
                "YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH",
                config::CONTEXT_LENGTH_MIN,
                config::CONTEXT_LENGTH_MAX,
            )
        {
            insert_environment(
                &mut values,
                "compact.max_context_length",
                Value::from(value),
            );
        }
        if !values.contains_key("compact.user_budget_tokens")
            && let Some(value) = env_parse::<usize>("YI_AGENT_COMPACT_USER_BUDGET_TOKENS")
        {
            insert_environment(
                &mut values,
                "compact.user_budget_tokens",
                Value::from(value as u64),
            );
        }
        if !values.contains_key("compact.tool_budget_tokens")
            && let Some(value) = env_parse::<usize>("YI_AGENT_COMPACT_TOOL_BUDGET_TOKENS")
        {
            insert_environment(
                &mut values,
                "compact.tool_budget_tokens",
                Value::from(value as u64),
            );
        }
        if !values.contains_key("startup.sandbox")
            && let Ok(value) = std::env::var("YI_AGENT_SANDBOX")
        {
            // 沙箱与数字字段不同：非法值在旧实现里是**启动错误**，不是忽略回落。
            let mode = config::parse_sandbox_mode(&value).ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid YI_AGENT_SANDBOX: expected read-only, workspace-write, or danger-full-access"
                )
            })?;
            insert_environment(
                &mut values,
                "startup.sandbox",
                Value::String(mode.as_str().to_string()),
            );
        }
        // vision 的两个数字：环境变量没有错误通道，越界值按「无效回落」处理
        // （warn 后忽略），与其它非法数字 env 的既有行为一致。范围拒绝是 CLI
        // 与 settings 写入侧各自的职责。
        if !values.contains_key("vision.max_history_images")
            && let Some(value) = env_parse_in_range(
                "YI_AGENT_MAX_HISTORY_IMAGES",
                config::MAX_HISTORY_IMAGES_MIN,
                config::MAX_HISTORY_IMAGES_MAX,
            )
        {
            insert_environment(&mut values, "vision.max_history_images", Value::from(value));
        }
        if !values.contains_key("vision.max_image_dimension")
            && let Some(value) = env_parse_in_range(
                "YI_AGENT_MAX_IMAGE_DIMENSION",
                config::MAX_IMAGE_DIMENSION_MIN,
                config::MAX_IMAGE_DIMENSION_MAX,
            )
        {
            insert_environment(
                &mut values,
                "vision.max_image_dimension",
                Value::from(value),
            );
        }

        let sources = Self { values };
        sources.validate()?;
        Ok(sources)
    }

    /// 校验固定来源表：只接受适用的 override / environment 来源、已知键，
    /// 以及能被既有字段解析器接受的取值形状。
    ///
    /// 这里**不**施加 settings 写入侧的 min/max：真实 CLI / env 历史上接受
    /// `YI_AGENT_MAX_TURNS=0` 这类零值，套上写入范围会把既有启动语义变成错误。
    /// 文件候选仍由 `settings::document` 严格校验。
    pub fn validate(&self) -> anyhow::Result<()> {
        for (key, frozen) in &self.values {
            let spec = crate::settings::find_spec(key).ok_or_else(|| {
                anyhow::anyhow!("frozen runtime source names unknown key `{key}`")
            })?;
            match frozen.source {
                ValueSource::Override | ValueSource::Environment => {}
                ValueSource::Settings | ValueSource::Default => {
                    anyhow::bail!(
                        "frozen runtime source `{key}` claims a non-fixed source {:?}",
                        frozen.source
                    );
                }
            }
            if is_model_or_credential_key(key) {
                anyhow::bail!("model or credential key `{key}` must never be frozen");
            }
            match spec.field_type {
                FieldType::Number => {
                    let number = frozen
                        .value
                        .as_u64()
                        .ok_or_else(|| anyhow::anyhow!("frozen `{key}` must be a JSON number"))?;
                    if !number_fits_key(key, number) {
                        anyhow::bail!("frozen `{key}` value is out of range for its type");
                    }
                }
                FieldType::Text => {
                    if !(frozen.value.is_null() || frozen.value.is_string()) {
                        anyhow::bail!("frozen `{key}` must be a string or null");
                    }
                }
                FieldType::Select => {
                    let text = frozen
                        .value
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("frozen `{key}` must be a JSON string"))?;
                    if !spec.options.contains(&text) {
                        anyhow::bail!("frozen `{key}` is not one of the documented options");
                    }
                }
            }
        }
        Ok(())
    }

    /// 与当前 settings 快照合并成一次有效值。
    ///
    /// 每个 FIELDS 键都一定出现在结果里：固定来源优先，其次 settings，
    /// 最后字段默认值。`sources` 记录实际生效的那一层。
    ///
    /// 只接受经 [`Self::capture`] / [`Self::validate`] 构造的实例；`Default` 是
    /// 空表，等价于「没有固定来源」。
    pub fn resolve(&self, settings: &Settings) -> EffectiveRuntimeSettings {
        let mut values = BTreeMap::new();
        let mut sources = BTreeMap::new();
        for field in FIELDS {
            let (value, source) = match self.values.get(field.key) {
                Some(frozen) => (frozen.value.clone(), frozen.source),
                None => match settings_value(settings, field.key) {
                    Some(value) => (value, ValueSource::Settings),
                    None => (default_value(field.key), ValueSource::Default),
                },
            };
            values.insert(field.key.to_string(), value);
            sources.insert(field.key.to_string(), source);
        }
        EffectiveRuntimeSettings { values, sources }
    }

    /// 测试专用：查一个冻结项（生产代码只经 `resolve` 使用本表）。
    #[cfg(test)]
    pub(crate) fn frozen(&self, key: &str) -> Option<&FrozenRuntimeValue> {
        self.values.get(key)
    }

    /// Build a frozen table directly.
    ///
    /// Production code obtains this from [`FrozenRuntimeSources::capture`],
    /// which validates. This constructor exists so callers in *other* crates
    /// (the app-server settings RPC tests) can inject a known override without
    /// mutating the real process environment, which parallel tests share.
    ///
    /// It does **not** validate: the runtime's own tests build deliberately
    /// malformed tables here to exercise [`FrozenRuntimeSources::validate`], and
    /// asserting would make those tests unfalsifiable. Callers assembling a
    /// table that will actually be used must call `validate()` themselves.
    pub fn from_pairs(pairs: &[(&str, Value, ValueSource)]) -> Self {
        let values = pairs
            .iter()
            .map(|(key, value, source)| {
                (
                    (*key).to_string(),
                    FrozenRuntimeValue {
                        value: value.clone(),
                        source: *source,
                    },
                )
            })
            .collect();
        Self { values }
    }
}

fn insert_override(values: &mut BTreeMap<String, FrozenRuntimeValue>, key: &str, value: Value) {
    values.insert(
        key.to_string(),
        FrozenRuntimeValue {
            value,
            source: ValueSource::Override,
        },
    );
}

fn insert_environment(values: &mut BTreeMap<String, FrozenRuntimeValue>, key: &str, value: Value) {
    values.insert(
        key.to_string(),
        FrozenRuntimeValue {
            value,
            source: ValueSource::Environment,
        },
    );
}

/// 与旧加载器同一口径：读不到或解析失败都返回 `None`，由下一层接手。
fn env_parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
}

/// 读一个带合法区间的 `u32` 环境变量。
///
/// 环境变量没有错误通道：解析失败与越界都按「没有提供」处理（越界额外
/// `warn`，让用户知道它被忽略了），由 settings / 默认值接手。设置文件与 CLI
/// 各有自己的拒绝路径，无需在此重复。
fn env_parse_in_range(name: &str, min: u32, max: u32) -> Option<u32> {
    let value = env_parse::<u32>(name)?;
    if (min..=max).contains(&value) {
        Some(value)
    } else {
        tracing::warn!(
            variable = name,
            min,
            max,
            "ignoring out-of-range value for {name}; expected {min}..={max}"
        );
        None
    }
}

/// 取值能否装进该字段的 Rust 宽度。宽度由旧实现的反序列化类型决定。
fn number_fits_key(key: &str, value: u64) -> bool {
    match key {
        "agent.max_turns" | "compact.ratio" | "compact.max_context_length" => {
            u32::try_from(value).is_ok()
        }
        "agent.max_direct_children" | "agent.max_resident_subagents" => {
            u16::try_from(value).is_ok()
        }
        "agent.skills_catalog_budget"
        | "compact.user_budget_tokens"
        | "compact.tool_budget_tokens" => usize::try_from(value).is_ok(),
        // u64 -> u64 always fits;列出这两个键是为了让宽度来源完整可读。
        "power.idle_grace_minutes" | "power.remote_touch_minutes" => true,
        "vision.max_history_images" | "vision.max_image_dimension" => u32::try_from(value).is_ok(),
        _ => false,
    }
}

/// 模型 / 凭据键永不允许被冻结。只匹配明确的模式，避免误伤
/// `compact.*_tokens` 之类含 "token" 的运行字段。
fn is_model_or_credential_key(key: &str) -> bool {
    key.contains("api_key")
        || key.contains("secret")
        || key.contains("credential")
        || key == "provider"
        || key == "model"
        || key.starts_with("model.")
        || key.ends_with(".model")
}

/// settings 快照里的规范值；`None` = 该键未设置。
///
/// 直接委派 [`Settings::field_value`]：FIELDS 投影只有那里一份，本函数只保留
/// 「必须区分 `Some`/`None`」这一层语义（`ValueSource::Settings` vs `Default`）。
fn settings_value(settings: &Settings, key: &str) -> Option<Value> {
    settings.field_value(key)
}

/// 字段默认值的 JSON 形状：数字是 number，布尔选项仍是字符串，
/// 未设置的 `system_prompt` 是 null。
fn default_value(key: &str) -> Value {
    match key {
        "agent.max_turns" => Value::from(config::MAX_TURNS_DEFAULT),
        "agent.max_direct_children" => Value::from(config::DIRECT_CHILDREN_DEFAULT),
        "agent.max_resident_subagents" => Value::from(config::RESIDENT_SUBAGENTS_DEFAULT),
        "agent.system_prompt" => Value::Null,
        "agent.skills_catalog_budget" => Value::from(config::SKILLS_CATALOG_BUDGET_DEFAULT as u64),
        "compact.ratio" => Value::from(config::COMPACT_RATIO_DEFAULT),
        // 未设置的软上限在 JSON 里如实表达为 null：跟随模型声明窗口。
        "compact.max_context_length" => Value::Null,
        "compact.user_budget_tokens" => Value::from(config::COMPACT_USER_BUDGET_DEFAULT as u64),
        "compact.tool_budget_tokens" => Value::from(config::COMPACT_TOOL_BUDGET_DEFAULT as u64),
        "startup.sandbox" => {
            Value::String(yi_agent_tools::SandboxMode::default().as_str().to_string())
        }
        "tui.notifications" => Value::String("true".to_string()),
        "tui.terminal_title" => Value::String("true".to_string()),
        "tui.notification_method" => Value::String("auto".to_string()),
        "tui.notification_condition" => Value::String("unfocused".to_string()),
        "power.prevent_idle_sleep" => Value::String("true".to_string()),
        "power.idle_grace_minutes" => {
            Value::from(crate::settings::POWER_IDLE_GRACE_MINUTES_DEFAULT)
        }
        "power.remote_touch_minutes" => {
            Value::from(crate::settings::POWER_REMOTE_TOUCH_MINUTES_DEFAULT)
        }
        // 张数上限缺省是「不额外限制」，在 JSON 里如实表达为 null；长边永远
        // 具体，缺省取 `config.rs` 的常量（不另写一份 2048）。
        "vision.max_history_images" => Value::Null,
        "vision.max_image_dimension" => Value::from(config::MAX_IMAGE_DIMENSION_DEFAULT),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    /// 全 16 字段的表驱动覆盖：默认、settings、override/env、逐级撤掉。
    #[test]
    fn every_runtime_field_resolves_through_all_four_layers() {
        // (键, 默认 JSON, settings 能表达的值)
        // 默认值全部引用 config 常量，绝不硬编码第二份默认。
        let cases: Vec<(&str, Value, Option<Value>)> = vec![
            (
                "agent.max_turns",
                Value::from(config::MAX_TURNS_DEFAULT),
                Some(Value::from(37u32)),
            ),
            (
                "agent.max_direct_children",
                Value::from(config::DIRECT_CHILDREN_DEFAULT),
                Some(Value::from(5u16)),
            ),
            (
                "agent.max_resident_subagents",
                Value::from(config::RESIDENT_SUBAGENTS_DEFAULT),
                Some(Value::from(12u16)),
            ),
            (
                "agent.system_prompt",
                Value::Null,
                Some(Value::String("from settings".into())),
            ),
            (
                "agent.skills_catalog_budget",
                Value::from(config::SKILLS_CATALOG_BUDGET_DEFAULT as u64),
                Some(Value::from(4096u64)),
            ),
            (
                "compact.ratio",
                Value::from(config::COMPACT_RATIO_DEFAULT),
                Some(Value::from(55u32)),
            ),
            (
                "compact.max_context_length",
                Value::Null,
                Some(Value::from(100_000u32)),
            ),
            (
                "compact.user_budget_tokens",
                Value::from(config::COMPACT_USER_BUDGET_DEFAULT as u64),
                Some(Value::from(7000u64)),
            ),
            (
                "compact.tool_budget_tokens",
                Value::from(config::COMPACT_TOOL_BUDGET_DEFAULT as u64),
                Some(Value::from(8000u64)),
            ),
            (
                "startup.sandbox",
                Value::String("workspace-write".into()),
                Some(Value::String("read-only".into())),
            ),
            (
                "tui.notifications",
                Value::String("true".into()),
                Some(Value::String("false".into())),
            ),
            (
                "tui.terminal_title",
                Value::String("true".into()),
                Some(Value::String("false".into())),
            ),
            (
                "tui.notification_method",
                Value::String("auto".into()),
                Some(Value::String("bel".into())),
            ),
            (
                "tui.notification_condition",
                Value::String("unfocused".into()),
                Some(Value::String("always".into())),
            ),
            (
                "power.prevent_idle_sleep",
                Value::String("true".into()),
                Some(Value::String("false".into())),
            ),
            (
                "power.idle_grace_minutes",
                Value::from(crate::settings::POWER_IDLE_GRACE_MINUTES_DEFAULT),
                Some(Value::from(30u64)),
            ),
            (
                "power.remote_touch_minutes",
                Value::from(crate::settings::POWER_REMOTE_TOUCH_MINUTES_DEFAULT),
                Some(Value::from(10u64)),
            ),
            (
                "vision.max_history_images",
                Value::Null,
                Some(Value::from(12u32)),
            ),
            (
                "vision.max_image_dimension",
                Value::from(config::MAX_IMAGE_DIMENSION_DEFAULT),
                Some(Value::from(1024u32)),
            ),
        ];
        assert_eq!(
            cases.len(),
            FIELDS.len(),
            "the table must cover every field"
        );

        for (key, default, settings_value) in cases {
            // 1) 什么都没有 -> default
            let empty = FrozenRuntimeSources::default();
            let resolved = empty.resolve(&Settings::default());
            assert_eq!(resolved.values[key], default, "default for {key}");
            assert_eq!(
                resolved.sources[key],
                ValueSource::Default,
                "source for {key}"
            );

            // 2) settings 有值 -> settings
            let settings = settings_with(key, settings_value.clone().unwrap());
            let resolved = empty.resolve(&settings);
            assert_eq!(
                resolved.values[key],
                settings_value.clone().unwrap(),
                "settings wins for {key}"
            );
            assert_eq!(resolved.sources[key], ValueSource::Settings);

            // 3) 固定来源压过 settings
            let fixed_value = fixed_probe_value(key);
            let frozen = FrozenRuntimeSources::from_pairs(&[(
                key,
                fixed_value.clone(),
                ValueSource::Environment,
            )]);
            let resolved = frozen.resolve(&settings);
            assert_eq!(resolved.values[key], fixed_value, "fixed wins for {key}");
            assert_eq!(resolved.sources[key], ValueSource::Environment);

            // 4) 撤掉固定来源 -> 回到 settings，再撤掉 settings -> 默认
            let resolved = FrozenRuntimeSources::default().resolve(&Settings::default());
            assert_eq!(resolved.values[key], default, "delete falls back for {key}");
        }
    }

    /// 覆盖项优先于环境变量；构建固定表本身不读 settings。
    #[test]
    fn capture_keeps_override_above_environment_and_never_reads_settings() {
        let frozen = FrozenRuntimeSources::from_pairs(&[
            ("agent.max_turns", Value::from(11u32), ValueSource::Override),
            (
                "compact.ratio",
                Value::from(60u32),
                ValueSource::Environment,
            ),
        ]);

        let mut settings = Settings::default();
        settings.agent.max_turns = Some(99);
        settings.compact.ratio = Some(45);

        let resolved = frozen.resolve(&settings);
        assert_eq!(resolved.values["agent.max_turns"], Value::from(11u32));
        assert_eq!(resolved.sources["agent.max_turns"], ValueSource::Override);
        assert_eq!(resolved.values["compact.ratio"], Value::from(60u32));
        assert_eq!(resolved.sources["compact.ratio"], ValueSource::Environment);
    }

    /// 运行期换一份 settings 快照，固定来源不变、其余字段跟着走。
    ///
    /// 抓的破坏：把初次 merge 的 settings 结果固化成 override，于是热更新再也
    /// 看不到新值。
    #[test]
    fn resolve_is_recomputed_against_the_current_settings_snapshot() {
        let frozen = FrozenRuntimeSources::from_pairs(&[(
            "agent.max_turns",
            Value::from(11u32),
            ValueSource::Override,
        )]);

        let mut first = Settings::default();
        first.compact.ratio = Some(50);
        let resolved = frozen.resolve(&first);
        assert_eq!(resolved.values["compact.ratio"], Value::from(50u32));
        assert_eq!(resolved.sources["compact.ratio"], ValueSource::Settings);

        let mut second = Settings::default();
        second.compact.ratio = Some(70);
        let resolved = frozen.resolve(&second);
        assert_eq!(resolved.values["compact.ratio"], Value::from(70u32));
        assert_eq!(
            resolved.values["agent.max_turns"],
            Value::from(11u32),
            "the explicit override stays fixed"
        );
    }

    /// 两个 Frozen 类型的手写 Debug 不泄露任何取值。
    #[test]
    fn debug_redacts_values() {
        let frozen = FrozenRuntimeSources::from_pairs(&[
            (
                "agent.system_prompt",
                Value::String("SECRET-PROMPT-BODY".into()),
                ValueSource::Override,
            ),
            (
                "agent.max_turns",
                Value::from(4242u32),
                ValueSource::Environment,
            ),
        ]);
        let rendered = format!("{frozen:?}");
        assert!(rendered.contains("agent.system_prompt"));
        assert!(
            !rendered.contains("SECRET-PROMPT-BODY"),
            "Debug must not print values: {rendered}"
        );
        assert!(
            !rendered.contains("4242"),
            "Debug must not print numbers either: {rendered}"
        );

        let (_, frozen_value) = frozen
            .values
            .iter()
            .next()
            .expect("the frozen table is not empty");
        let rendered = format!("{frozen_value:?}");
        assert!(!rendered.contains("SECRET-PROMPT-BODY"));
        assert!(!rendered.contains("4242"));
    }

    /// 模型 / 凭据键不能伪装成运行标量进入固定表。
    #[test]
    fn validate_rejects_model_and_credential_keys() {
        for key in [
            "model.api_key",
            "provider",
            "agent.model",
            "credentials.secret",
            "unknown.key",
        ] {
            let frozen = FrozenRuntimeSources::from_pairs(&[(
                key,
                Value::String("sk-secret".into()),
                ValueSource::Override,
            )]);
            assert!(
                frozen.validate().is_err(),
                "`{key}` must be rejected as a frozen runtime source"
            );
        }
    }

    /// settings / default 不是「固定来源」，不能出现在冻结表里。
    #[test]
    fn validate_rejects_settings_and_default_sources() {
        for source in [ValueSource::Settings, ValueSource::Default] {
            let frozen =
                FrozenRuntimeSources::from_pairs(&[("agent.max_turns", Value::from(5u32), source)]);
            assert!(frozen.validate().is_err(), "{source:?} must be rejected");
        }
    }

    /// 零值与空串按旧 CLI/env 语义保留：这里不做 settings 写入侧范围校验。
    #[test]
    fn validate_keeps_legacy_zero_and_empty_semantics() {
        let frozen = FrozenRuntimeSources::from_pairs(&[
            (
                "agent.max_turns",
                Value::from(0u32),
                ValueSource::Environment,
            ),
            ("agent.system_prompt", Value::Null, ValueSource::Environment),
        ]);
        frozen
            .validate()
            .expect("zero turns and an explicit blank prompt are legal startup values");

        let resolved = frozen.resolve(&Settings::default());
        assert_eq!(resolved.values["agent.max_turns"], Value::from(0u32));
        assert_eq!(resolved.values["agent.system_prompt"], Value::Null);
    }

    /// 真实环境变量 / 覆盖项的优先级与解析回落，跑在真实进程环境上。
    ///
    /// `cargo test` 下环境变量进程内共享，故用互斥锁串行；实际断言仍走
    /// `capture`，不手搓固定表。
    #[test]
    fn capture_follows_real_cli_and_environment_semantics() {
        // 与 `config::tests` 共用同一把环境变量锁：两个模块都会写
        // `YI_AGENT_MAX_TURNS` 等键，各拿一把锁等于没锁。
        let _lock = crate::config::test_support::ENV_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let guard = EnvVarGuard::new([
            "YI_AGENT_MAX_TURNS",
            "YI_AGENT_MAX_DIRECT_CHILDREN",
            "YI_AGENT_SYSTEM_PROMPT",
            "YI_AGENT_SANDBOX",
            "YI_AGENT_COMPACT_RATIO",
            "YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH",
            "YI_AGENT_MAX_HISTORY_IMAGES",
            "YI_AGENT_MAX_IMAGE_DIMENSION",
        ]);

        // 非法数字忽略回落；合法数字生效。
        guard.set("YI_AGENT_MAX_TURNS", "not-a-number");
        guard.set("YI_AGENT_MAX_DIRECT_CHILDREN", "3");
        guard.set("YI_AGENT_COMPACT_RATIO", "0");
        guard.remove("YI_AGENT_SYSTEM_PROMPT");
        guard.remove("YI_AGENT_SANDBOX");
        guard.remove("YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH");
        let frozen = FrozenRuntimeSources::capture(&ConfigOverrides::default()).unwrap();
        let resolved = frozen.resolve(&Settings::default());
        assert_eq!(
            resolved.sources["agent.max_turns"],
            ValueSource::Default,
            "an unparsable env number must fall through"
        );
        assert_eq!(
            resolved.values["agent.max_direct_children"],
            Value::from(3u16)
        );
        assert_eq!(
            resolved.values["compact.ratio"],
            Value::from(0u32),
            "zero is kept: only the settings file gets range validation"
        );

        // 覆盖项压过环境变量。
        let overrides = ConfigOverrides {
            max_turns: Some(17),
            ..Default::default()
        };
        let frozen = FrozenRuntimeSources::capture(&overrides).unwrap();
        assert_eq!(
            frozen.resolve(&Settings::default()).values["agent.max_turns"],
            Value::from(17u32)
        );
        assert_eq!(
            frozen.resolve(&Settings::default()).sources["agent.max_turns"],
            ValueSource::Override
        );

        // 空 system_prompt 是「显式清空」，压过 settings。
        let guard = guard;
        guard.set("YI_AGENT_SYSTEM_PROMPT", "");
        let frozen = FrozenRuntimeSources::capture(&ConfigOverrides::default()).unwrap();
        let mut settings = Settings::default();
        settings.agent.system_prompt = Some("from settings".into());
        let resolved = frozen.resolve(&settings);
        assert_eq!(resolved.values["agent.system_prompt"], Value::Null);
        assert_eq!(
            resolved.sources["agent.system_prompt"],
            ValueSource::Environment
        );

        // 非法沙箱仍然是启动错误。
        guard.set("YI_AGENT_SANDBOX", "bogus");
        let error = FrozenRuntimeSources::capture(&ConfigOverrides::default()).unwrap_err();
        assert!(
            error.to_string().contains("invalid YI_AGENT_SANDBOX"),
            "unexpected error: {error}"
        );
    }

    /// 模型 / 凭据来源从不进入固定表，即便覆盖项里带着它们。
    #[test]
    fn capture_never_freezes_model_or_credentials() {
        let overrides = ConfigOverrides {
            provider: Some("openai".into()),
            api_key: Some("sk-should-not-be-frozen".into()),
            model: Some("gpt-x".into()),
            ..Default::default()
        };
        let frozen = FrozenRuntimeSources::capture(&overrides).unwrap();
        let rendered = format!("{frozen:?}");
        assert!(!rendered.contains("sk-should-not-be-frozen"));
        assert!(!rendered.contains("gpt-x"));
        assert!(!rendered.contains("openai"));
        assert_eq!(
            frozen.resolve(&Settings::default()).values.len(),
            FIELDS.len(),
            "the effective table only names FIELDS keys"
        );
    }

    fn settings_with(key: &str, value: Value) -> Settings {
        let mut settings = Settings::default();
        match key {
            "agent.max_turns" => settings.agent.max_turns = value.as_u64().map(|v| v as u32),
            "agent.max_direct_children" => {
                settings.agent.max_direct_children = value.as_u64().map(|v| v as u16)
            }
            "agent.max_resident_subagents" => {
                settings.agent.max_resident_subagents = value.as_u64().map(|v| v as u16)
            }
            "agent.system_prompt" => {
                settings.agent.system_prompt = value.as_str().map(String::from)
            }
            "agent.skills_catalog_budget" => {
                settings.agent.skills_catalog_budget = value.as_u64().map(|v| v as usize)
            }
            "compact.ratio" => settings.compact.ratio = value.as_u64().map(|v| v as u32),
            "compact.max_context_length" => {
                settings.compact.max_context_length = value.as_u64().map(|v| v as u32)
            }
            "compact.user_budget_tokens" => {
                settings.compact.user_budget_tokens = value.as_u64().map(|v| v as usize)
            }
            "compact.tool_budget_tokens" => {
                settings.compact.tool_budget_tokens = value.as_u64().map(|v| v as usize)
            }
            "startup.sandbox" => settings.startup.sandbox = value.as_str().map(String::from),
            "tui.notifications" => settings.tui.notifications = value.as_str().map(String::from),
            "tui.terminal_title" => settings.tui.terminal_title = value.as_str().map(String::from),
            "tui.notification_method" => {
                settings.tui.notification_method = value.as_str().map(String::from)
            }
            "tui.notification_condition" => {
                settings.tui.notification_condition = value.as_str().map(String::from)
            }
            "power.prevent_idle_sleep" => {
                settings.power.prevent_idle_sleep = value.as_str().map(String::from)
            }
            "power.idle_grace_minutes" => settings.power.idle_grace_minutes = value.as_u64(),
            "power.remote_touch_minutes" => settings.power.remote_touch_minutes = value.as_u64(),
            "vision.max_history_images" => {
                settings.vision.max_history_images = value.as_u64().map(|v| v as u32)
            }
            "vision.max_image_dimension" => {
                settings.vision.max_image_dimension = value.as_u64().map(|v| v as u32)
            }
            other => panic!("unhandled key {other}"),
        }
        settings
    }

    /// 与默认值、settings 值都不同的探针值，用来证明固定来源真的压过了它们。
    fn fixed_probe_value(key: &str) -> Value {
        match key {
            "agent.system_prompt" => Value::String("from override".into()),
            "startup.sandbox" => Value::String("danger-full-access".into()),
            "tui.notifications" | "tui.terminal_title" | "power.prevent_idle_sleep" => {
                Value::String("false".into())
            }
            "tui.notification_method" => Value::String("osc9".into()),
            "tui.notification_condition" => Value::String("always".into()),
            "compact.max_context_length" => Value::from(300_000u64),
            _ => Value::from(1u64),
        }
    }

    pub(super) struct EnvVarGuard {
        original: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvVarGuard {
        pub(super) fn new(names: impl IntoIterator<Item = &'static str>) -> Self {
            Self {
                original: names
                    .into_iter()
                    .map(|name| (name, std::env::var_os(name)))
                    .collect(),
            }
        }

        pub(super) fn set(&self, name: &'static str, value: impl AsRef<std::ffi::OsStr>) {
            unsafe { std::env::set_var(name, value) };
        }

        pub(super) fn remove(&self, name: &'static str) {
            unsafe { std::env::remove_var(name) };
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            for (name, value) in &self.original {
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(name, value),
                        None => std::env::remove_var(name),
                    }
                }
            }
        }
    }

    /// `YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH`：区间内冻结为 Environment 来源，
    /// 越界或非数字被丢弃（不冻结），不会把坏值带进表里。
    #[test]
    fn capture_freezes_compact_max_context_length_only_within_range() {
        let _lock = crate::config::test_support::ENV_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let guard = EnvVarGuard::new(["YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH"]);
        guard.set("YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH", "100000");

        let frozen = FrozenRuntimeSources::capture(&ConfigOverrides::default()).unwrap();
        frozen.validate().unwrap();
        let captured = frozen
            .frozen("compact.max_context_length")
            .expect("in-range env must be frozen");
        assert_eq!(captured.value, Value::from(100_000u32));
        assert_eq!(captured.source, ValueSource::Environment);

        guard.set("YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH", "999");
        let frozen = FrozenRuntimeSources::capture(&ConfigOverrides::default()).unwrap();
        assert!(
            frozen.frozen("compact.max_context_length").is_none(),
            "below CONTEXT_LENGTH_MIN must not be frozen"
        );

        guard.set("YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH", "10000001");
        let frozen = FrozenRuntimeSources::capture(&ConfigOverrides::default()).unwrap();
        assert!(
            frozen.frozen("compact.max_context_length").is_none(),
            "above CONTEXT_LENGTH_MAX must not be frozen"
        );
    }
}

#[cfg(test)]
mod vision_source_tests {
    use super::tests::EnvVarGuard;
    use super::*;
    use crate::config::{ConfigOverrides, MAX_IMAGE_DIMENSION_DEFAULT};

    /// 空表解析：张数上限是 `null`（不清空 settings 的语义），长边是常量。
    #[test]
    fn vision_keys_resolve_to_null_and_constant_defaults() {
        let resolved = FrozenRuntimeSources::default().resolve(&Settings::default());
        assert_eq!(resolved.values["vision.max_history_images"], Value::Null);
        assert_eq!(
            resolved.values["vision.max_image_dimension"],
            Value::from(MAX_IMAGE_DIMENSION_DEFAULT)
        );
        assert_eq!(
            resolved.sources["vision.max_history_images"],
            ValueSource::Default
        );
        assert_eq!(
            resolved.sources["vision.max_image_dimension"],
            ValueSource::Default
        );
    }

    /// `capture` 只在来源真的提供值时才冻结；初次 merge 的默认值绝不进表。
    #[test]
    fn capture_freezes_vision_only_when_a_source_provides_a_value() {
        let _lock = crate::config::test_support::ENV_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let guard = EnvVarGuard::new([
            "YI_AGENT_MAX_HISTORY_IMAGES",
            "YI_AGENT_MAX_IMAGE_DIMENSION",
        ]);
        guard.remove("YI_AGENT_MAX_HISTORY_IMAGES");
        guard.remove("YI_AGENT_MAX_IMAGE_DIMENSION");

        let frozen = FrozenRuntimeSources::capture(&ConfigOverrides::default()).unwrap();
        assert!(frozen.frozen("vision.max_history_images").is_none());
        assert!(frozen.frozen("vision.max_image_dimension").is_none());

        // 覆盖项存在时才冻结，且来源是 Override。
        let overrides = ConfigOverrides {
            max_history_images: Some(9),
            max_image_dimension: Some(777),
            ..Default::default()
        };
        let frozen = FrozenRuntimeSources::capture(&overrides).unwrap();
        assert_eq!(
            frozen.frozen("vision.max_history_images").unwrap().value,
            Value::from(9u32)
        );
        assert_eq!(
            frozen.frozen("vision.max_image_dimension").unwrap().source,
            ValueSource::Override
        );
        frozen.validate().unwrap();
    }

    /// 合法 env 被冻结；越界 env 被丢弃（warn）而不是冻结成一个坏值。
    #[test]
    fn capture_keeps_valid_vision_env_and_drops_out_of_range_ones() {
        let _lock = crate::config::test_support::ENV_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let guard = EnvVarGuard::new([
            "YI_AGENT_MAX_HISTORY_IMAGES",
            "YI_AGENT_MAX_IMAGE_DIMENSION",
        ]);

        guard.set("YI_AGENT_MAX_HISTORY_IMAGES", "25");
        guard.set("YI_AGENT_MAX_IMAGE_DIMENSION", "3000");
        let frozen = FrozenRuntimeSources::capture(&ConfigOverrides::default()).unwrap();
        frozen.validate().unwrap();
        assert_eq!(
            frozen.frozen("vision.max_history_images").unwrap().value,
            Value::from(25u32)
        );
        assert_eq!(
            frozen.frozen("vision.max_image_dimension").unwrap().source,
            ValueSource::Environment
        );

        // 越界 / 非数字：整条不冻结，回落默认。
        guard.set("YI_AGENT_MAX_HISTORY_IMAGES", "1001");
        guard.set("YI_AGENT_MAX_IMAGE_DIMENSION", "not-a-number");
        let frozen = FrozenRuntimeSources::capture(&ConfigOverrides::default()).unwrap();
        assert!(
            frozen.frozen("vision.max_history_images").is_none(),
            "an out-of-range env cap must not be frozen"
        );
        assert!(
            frozen.frozen("vision.max_image_dimension").is_none(),
            "an unparsable env dimension must not be frozen"
        );

        // 覆盖项压过 env。
        guard.set("YI_AGENT_MAX_HISTORY_IMAGES", "25");
        let overrides = ConfigOverrides {
            max_history_images: Some(4),
            ..Default::default()
        };
        let frozen = FrozenRuntimeSources::capture(&overrides).unwrap();
        assert_eq!(
            frozen.frozen("vision.max_history_images").unwrap().source,
            ValueSource::Override
        );
        assert_eq!(
            frozen.frozen("vision.max_history_images").unwrap().value,
            Value::from(4u32)
        );
    }

    /// settings 里的值能表达，但冻结表永远不写 Settings 来源。
    #[test]
    fn settings_supplied_vision_values_are_not_frozen() {
        let mut settings = Settings::default();
        settings.vision.max_history_images = Some(15);
        settings.vision.max_image_dimension = Some(1000);
        let resolved = FrozenRuntimeSources::default().resolve(&settings);
        assert_eq!(
            resolved.values["vision.max_history_images"],
            Value::from(15u32)
        );
        assert_eq!(
            resolved.sources["vision.max_history_images"],
            ValueSource::Settings
        );
        assert_eq!(
            resolved.values["vision.max_image_dimension"],
            Value::from(1000u32)
        );
    }
}
