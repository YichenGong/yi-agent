//! 网页搜索的机器级配置：`~/.yi-agent/websearch.json`。
//!
//! 选择 JSON 文件而不是环境变量：本文件每次搜索前热读，保存即生效；环境变量
//! 只在进程启动时读一次，改完必须重启。命名与 `models.json` 一致，故字段一律
//! snake_case。
//!
//! 磁盘形状仍是历史的 `{ enabled, active_engine, engines: { bocha: {...} } }`
//! 多引擎布局，但全仓只有 Bocha 一个真实引擎，故内存里只保留 `bocha` 一份配置；
//! 读写兼容层（私有 wire 结构）让老文件与老客户端继续无损互通。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Bocha 的默认端点。`base_url` 留空时用它。
pub const DEFAULT_BOCHA_BASE_URL: &str = "https://api.bocha.cn/v1";
/// 结果条数默认值，与 `web/search.rs` 的默认一致。
pub const DEFAULT_COUNT: usize = 25;
/// 结果条数的下界：0 条等于不出结果。
pub const MIN_COUNT: usize = 1;
/// 结果条数的上界：再多只会稀释上下文。
pub const MAX_COUNT: usize = 50;

/// 搜索时效范围，映射到 Bocha 的 `freshness` 字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Freshness {
    #[default]
    #[serde(rename = "noLimit")]
    NoLimit,
    #[serde(rename = "oneDay")]
    OneDay,
    #[serde(rename = "oneWeek")]
    OneWeek,
    #[serde(rename = "oneMonth")]
    OneMonth,
    #[serde(rename = "oneYear")]
    OneYear,
}

impl Freshness {
    pub fn as_bocha_str(self) -> &'static str {
        match self {
            Freshness::NoLimit => "noLimit",
            Freshness::OneDay => "oneDay",
            Freshness::OneWeek => "oneWeek",
            Freshness::OneMonth => "oneMonth",
            Freshness::OneYear => "oneYear",
        }
    }

    /// 未知值一律回退 `NoLimit`——用户手改文件写错字不该让搜索整体不可用。
    pub fn parse(s: &str) -> Freshness {
        match s {
            "oneDay" => Freshness::OneDay,
            "oneWeek" => Freshness::OneWeek,
            "oneMonth" => Freshness::OneMonth,
            "oneYear" => Freshness::OneYear,
            _ => Freshness::NoLimit,
        }
    }
}

/// 单个引擎的配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineConfig {
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default = "default_count")]
    pub count: usize,
    #[serde(default)]
    pub freshness: Freshness,
}

fn default_count() -> usize {
    DEFAULT_COUNT
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: DEFAULT_BOCHA_BASE_URL.to_string(),
            count: DEFAULT_COUNT,
            freshness: Freshness::NoLimit,
        }
    }
}

impl EngineConfig {
    /// 生效的 key：只认文件里的值。
    ///
    /// 过去这里还有一层 `std::env::var("BOCHA_API_KEY")` 回退，目的是「老用户
    /// 不改配置也能继续用」。`.env` 下线后那个 env 值在下次启动时必然为 `None`，
    /// 回退只会造出「当前进程能用、重启后静默失效」的难查故障。迁移已把旧 key
    /// 写进 `websearch.json`，故文件是唯一来源。
    pub fn resolved_api_key(&self) -> Option<String> {
        if self.api_key.is_empty() {
            None
        } else {
            Some(self.api_key.clone())
        }
    }

    /// 钳制到 1–50。越界不报错：用户输错数字不该让整页保存失败。
    pub fn clamped_count(&self) -> usize {
        self.count.clamp(MIN_COUNT, MAX_COUNT)
    }

    /// 生效的端点：留空回退默认值。
    pub fn resolved_base_url(&self) -> String {
        if self.base_url.is_empty() {
            DEFAULT_BOCHA_BASE_URL.to_string()
        } else {
            self.base_url.clone()
        }
    }
}

/// 顶层配置。
///
/// Bocha 是唯一真实引擎：内存里直接持有它的配置，不再保留 `active_engine`
/// 伪分派与多引擎 map。磁盘 JSON 形状由下面手写的 `Serialize` / `Deserialize`
/// 保持与历史文件 100% 兼容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSearchConfig {
    pub enabled: bool,
    pub bocha: EngineConfig,
}

fn default_true() -> bool {
    true
}

/// 磁盘线格式：与既有 `~/.yi-agent/websearch.json` 完全一致的形状。
///
/// 未知顶层字段（包括 `active_engine`，无论 JSON 类型）由 serde 默认忽略；
/// `engines` 里只声明 `bocha` 一个键，其余引擎名连同任意类型的值一并跳过——
/// 若用 `BTreeMap<String, EngineConfig>`，未知引擎的非 `EngineConfig` 形状
/// （如 `{"tavily": {"count": "auto"}}`）会让整个反序列化失败、连带丢掉用户
/// 有效的 bocha 配置。`EngineConfig` 里的未知字段同样被忽略；缺省字段走默认。
#[derive(Deserialize)]
struct WebSearchConfigFile {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    engines: EnginesFile,
}

/// `engines` 对象里唯一被识别的键：其余引擎名一律跳过（serde 默认忽略未知字段）。
#[derive(Default, Deserialize)]
struct EnginesFile {
    #[serde(default)]
    bocha: Option<EngineConfig>,
}

impl<'de> Deserialize<'de> for WebSearchConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let file = WebSearchConfigFile::deserialize(deserializer)?;
        Ok(Self {
            enabled: file.enabled,
            bocha: file.engines.bocha.unwrap_or_default(),
        })
    }
}

impl Serialize for WebSearchConfig {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(Serialize)]
        struct BochaEngines<'a> {
            bocha: &'a EngineConfig,
        }
        #[derive(Serialize)]
        struct Wire<'a> {
            enabled: bool,
            active_engine: &'static str,
            engines: BochaEngines<'a>,
        }
        Wire {
            enabled: self.enabled,
            active_engine: "bocha",
            engines: BochaEngines { bocha: &self.bocha },
        }
        .serialize(serializer)
    }
}

impl Default for WebSearchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bocha: EngineConfig::default(),
        }
    }
}

/// `<instance_home>/websearch.json`；实例目录不可解析时回退
/// `.yi-agent/websearch.json`，与 `models_path` 同口径。
///
/// 实例状态根的规则只有一份实现，在零依赖的 [`yi_agent_paths`]（`YI_AGENT_HOME`
/// 优先、不以 `.yi-agent` 结尾则补一层，否则 `$HOME/.yi-agent`）。本模块不再自带
/// 副本，也因此不必为拼一个路径把 `yi-agent-store` 的 SQLite 链进工具层。
pub fn websearch_path() -> PathBuf {
    yi_agent_paths::instance_home()
        .map(|home| home.join("websearch.json"))
        .unwrap_or_else(|| PathBuf::from(".yi-agent").join("websearch.json"))
}

pub fn load_websearch_config() -> WebSearchConfig {
    load_websearch_config_from(&websearch_path())
}

/// 容错读：缺失是首次运行的正常情形（不打日志）；不可读或损坏则 warn 后回默认。
pub fn load_websearch_config_from(path: &Path) -> WebSearchConfig {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return WebSearchConfig::default();
        }
        Err(error) => {
            tracing::warn!(error = %error, path = %path.display(), "could not read websearch.json");
            return WebSearchConfig::default();
        }
    };
    match serde_json::from_str(&text) {
        Ok(cfg) => cfg,
        Err(error) => {
            tracing::warn!(error = %error, path = %path.display(), "invalid websearch.json; using defaults");
            WebSearchConfig::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_text(json: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("websearch.json");
        std::fs::write(&path, json).unwrap();
        (dir, path)
    }

    #[test]
    fn defaults_are_bocha_with_25_results_and_no_limit() {
        let c = WebSearchConfig::default();
        assert!(c.enabled);
        let e = &c.bocha;
        assert_eq!(e.count, 25);
        assert_eq!(e.freshness, Freshness::NoLimit);
        assert_eq!(e.base_url, "https://api.bocha.cn/v1");
        assert_eq!(e.api_key, "");
    }

    #[test]
    fn a_missing_file_yields_defaults() {
        let dir = tempfile::TempDir::new().unwrap();
        let c = load_websearch_config_from(&dir.path().join("nope.json"));
        assert!(c.enabled);
        assert_eq!(c.bocha.count, 25);
    }

    #[test]
    fn a_corrupt_file_yields_defaults_instead_of_failing() {
        let (_dir, path) = cfg_text("{ not json ");
        let c = load_websearch_config_from(&path);
        assert_eq!(c.bocha.count, 25);
    }

    #[test]
    fn a_partial_file_keeps_the_missing_fields_at_defaults() {
        let (_dir, path) = cfg_text(r#"{"engines":{"bocha":{"api_key":"k"}}}"#);
        let c = load_websearch_config_from(&path);
        let e = &c.bocha;
        assert_eq!(e.api_key, "k");
        assert_eq!(e.count, 25, "an omitted count must fall back to 25");
        assert_eq!(e.freshness, Freshness::NoLimit);
    }

    #[test]
    fn count_is_clamped_to_the_supported_range() {
        let (_dir, path) = cfg_text(r#"{"engines":{"bocha":{"count":900}}}"#);
        assert_eq!(load_websearch_config_from(&path).bocha.clamped_count(), 50);
        let (_dir2, path2) = cfg_text(r#"{"engines":{"bocha":{"count":0}}}"#);
        assert_eq!(load_websearch_config_from(&path2).bocha.clamped_count(), 1);
    }

    #[test]
    fn an_unknown_freshness_falls_back_to_no_limit() {
        let (_dir, path) = cfg_text(r#"{"engines":{"bocha":{"freshness":"lastDecade"}}}"#);
        assert_eq!(
            load_websearch_config_from(&path).bocha.freshness,
            Freshness::NoLimit
        );
    }

    /// 旧文件里的 `active_engine`（无论指向哪个引擎）与未知引擎名都被忽略：
    /// bocha 条目照常读入，未知引擎不造成失败。
    #[test]
    fn a_legacy_multi_engine_file_reads_the_bocha_entry_and_ignores_the_rest() {
        let (_dir, path) = cfg_text(
            r#"{
                "enabled": false,
                "active_engine": "tavily",
                "engines": {
                    "tavily": {"api_key": "tv-1", "count": 10},
                    "bocha": {"api_key": "b-1", "base_url": "https://x.example", "count": 9, "freshness": "oneDay"}
                },
                "future_key": "ignored"
            }"#,
        );
        let c = load_websearch_config_from(&path);
        assert!(!c.enabled);
        assert_eq!(c.bocha.api_key, "b-1");
        assert_eq!(c.bocha.base_url, "https://x.example");
        assert_eq!(c.bocha.count, 9);
        assert_eq!(c.bocha.freshness, Freshness::OneDay);
    }

    /// 未知引擎的值可以是任意 JSON 形状：即便非 `EngineConfig`（如 `{"custom": true}`
    /// 或 `{"count": "auto"}`）也必须跳过，绝不能因为整个反序列化失败而丢掉有效的 bocha 配置。
    #[test]
    fn unknown_engines_of_any_shape_are_ignored_without_losing_bocha() {
        let (_dir, path) = cfg_text(
            r#"{
                "enabled": true,
                "active_engine": 42,
                "engines": {
                    "custom": true,
                    "tavily": {"count": "auto", "freshness": ["nope"]},
                    "bocha": {"api_key": "b-keep", "count": 13, "freshness": "oneWeek"}
                }
            }"#,
        );
        let c = load_websearch_config_from(&path);
        assert!(c.enabled);
        assert_eq!(c.bocha.api_key, "b-keep");
        assert_eq!(c.bocha.count, 13);
        assert_eq!(c.bocha.freshness, Freshness::OneWeek);
    }

    /// 只有未知引擎、没有 bocha 条目时回落默认配置，而不是丢掉整份文件。
    #[test]
    fn a_file_without_a_bocha_entry_falls_back_to_bocha_defaults() {
        let (_dir, path) =
            cfg_text(r#"{"active_engine":"tavily","engines":{"tavily":{"api_key":"tv-1"}}}"#);
        let c = load_websearch_config_from(&path);
        assert_eq!(c.bocha, EngineConfig::default());
    }

    /// 写回磁盘的形状必须与历史文件一致：`active_engine: "bocha"` + `engines.bocha.*`。
    #[test]
    fn serializes_to_the_legacy_on_disk_shape() {
        let c = WebSearchConfig {
            enabled: false,
            bocha: EngineConfig {
                api_key: "k".to_string(),
                count: 7,
                ..Default::default()
            },
        };
        let value = serde_json::to_value(&c).unwrap();
        assert_eq!(value["enabled"], false);
        assert_eq!(value["active_engine"], "bocha");
        assert_eq!(value["engines"]["bocha"]["api_key"], "k");
        assert_eq!(value["engines"]["bocha"]["count"], 7);
        assert_eq!(value["engines"]["bocha"]["freshness"], "noLimit");
        assert!(value["engines"]["bocha"]["base_url"].is_string());
        // 屏上只有 bocha 一个引擎键。
        assert_eq!(
            value["engines"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec!["bocha"]
        );
    }

    /// 读旧形状 → 写回 → 再读：无损。
    #[test]
    fn a_legacy_file_round_trips_through_serialization() {
        let (_dir, path) = cfg_text(
            r#"{"enabled":true,"active_engine":"bocha","engines":{"bocha":{"api_key":"rt","base_url":"","count":12,"freshness":"oneMonth"}}}"#,
        );
        let before = load_websearch_config_from(&path);
        let text = serde_json::to_string(&before).unwrap();
        let after: WebSearchConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(after, before);
        assert_eq!(after.bocha.api_key, "rt");
        assert_eq!(after.bocha.count, 12);
        assert_eq!(after.bocha.freshness, Freshness::OneMonth);
    }

    /// 涉及 `BOCHA_API_KEY` 的测试必须串行：进程环境是全局量。
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn resolved_api_key_reads_the_file_value() {
        let (_dir, path) = cfg_text(r#"{"engines":{"bocha":{"api_key":"from-file"}}}"#);
        let e = load_websearch_config_from(&path).bocha;
        assert_eq!(e.resolved_api_key().as_deref(), Some("from-file"));
    }

    /// `BOCHA_API_KEY` 不再是回退层：文件里没有 key 就是没配，哪怕进程环境里有。
    /// 这一条钉住「不再读 env」——`.env` 下线后那个 env 值在重启时必然消失，
    /// 留着回退会造出「当前能用、重启失效」的故障。
    #[test]
    fn resolved_api_key_does_not_fall_back_to_the_environment() {
        let _lock = ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let engine = EngineConfig {
            api_key: String::new(),
            ..EngineConfig::default()
        };
        // env 里有值也不能被采用。
        unsafe { std::env::set_var("BOCHA_API_KEY", "from-env") };
        let resolved = engine.resolved_api_key();
        unsafe { std::env::remove_var("BOCHA_API_KEY") };
        assert_eq!(resolved, None, "the env fallback must be gone");
    }

    #[test]
    fn freshness_maps_onto_the_bocha_vocabulary() {
        assert_eq!(Freshness::NoLimit.as_bocha_str(), "noLimit");
        assert_eq!(Freshness::OneDay.as_bocha_str(), "oneDay");
        assert_eq!(Freshness::OneWeek.as_bocha_str(), "oneWeek");
        assert_eq!(Freshness::OneMonth.as_bocha_str(), "oneMonth");
        assert_eq!(Freshness::OneYear.as_bocha_str(), "oneYear");
    }
}
