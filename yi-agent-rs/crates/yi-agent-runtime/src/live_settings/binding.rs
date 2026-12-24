//! 每会话携带的固定来源 + 共享运行期设置源 + core 窄接口适配器。
//!
//! 一次初始装配得到的 `binding` 可以克隆给多个会话，每个会话在各自的安全
//! 执行点经 [`RuntimeSettingsBinding::agent_source`] 取得**一份**有效快照。
//! 适配器只读、每次调用重新 `resolve`，因此保存后下一次操作自然采用新值。
//!
//! 提示词以 [`LivePromptComposer`] 为唯一组合入口：目录扫描是唯一可能耗时较
//! 长的步骤，扫完后必须重查一次快照；指纹变了就丢弃尚未发出的派生结果并按
//! 新值重组（spec §5.2）。压缩用独立的窄快照，绝不渲染正常提示词。

use std::sync::Arc;

use yi_agent_core::live_settings::{
    AdmissionLimits, AdmissionLimitsSource, AgentSettingsSource, LiveAgentSnapshot,
    LiveCompactSnapshot, LiveSettingsError, SharedSettingsSource,
};

use crate::config::{
    COMPACT_RATIO_DEFAULT, MAX_IMAGE_DIMENSION_DEFAULT, MAX_TURNS_DEFAULT, combine_context_length,
    compact_threshold_for,
};
use crate::live_settings::LiveSettings;
use crate::live_settings::prompt::LivePromptComposer;
use crate::live_settings::sources::{FrozenRuntimeSources, ValueSource};

/// 未声明模型上下文时沿用 `config.rs` 的同一兜底长度。
pub const FALLBACK_MODEL_CONTEXT_LENGTH: u32 = 200_000;

/// 目录扫描后重查快照的最大重建次数；超过即按受控错误收口。
///
/// 现实中一次保存不足以触发两次连续变化；给出上限是为了让「持续变化」不会
/// 变成无限循环，而不是为了正常路径。
const MAX_PROMPT_REBUILDS: usize = 3;

/// 一个进程内共享的设置源，加上初始装配时冻结的来源表。
///
/// 两个 `Arc` 都是进程级共享：`live` 按绝对路径全局唯一，`sources` 由初始
/// 装配构造一次后克隆给所有会话。二者都不可变，运行期只读。
#[derive(Clone)]
pub struct RuntimeSettingsBinding {
    pub live: Arc<LiveSettings>,
    pub sources: Arc<FrozenRuntimeSources>,
}

impl std::fmt::Debug for RuntimeSettingsBinding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `LiveSettings` 的路径与 `sources` 的键名可以出现，取值绝不出现。
        formatter
            .debug_struct("RuntimeSettingsBinding")
            .field("sources", &self.sources)
            .finish_non_exhaustive()
    }
}

impl RuntimeSettingsBinding {
    /// 该会话的 core 设置来源。每次操作重新解析，不缓存有效值。
    pub fn agent_source(&self, context: AgentSettingsContext) -> SharedSettingsSource {
        Arc::new(SessionSettingsSource {
            binding: self.clone(),
            context,
        })
    }

    /// 该会话的准入来源，供 worker 工厂在真实准入点读取。
    pub fn admission_source(&self) -> Arc<dyn AdmissionLimitsSource> {
        Arc::new(SessionAdmissionSource {
            binding: self.clone(),
        })
    }

    /// 压缩专用窄来源：不渲染提示词。
    pub fn compact_source(&self, context: AgentSettingsContext) -> SharedSettingsSource {
        self.agent_source(context)
    }

    /// 当前生效的图片最大长边（像素）。
    ///
    /// 走与 [`SessionSettingsSource::snapshot_inner`] 完全相同的
    /// `refresh()` + `resolve_operation` 路径：刚提交的补丁立即可见，不需要
    /// 重建绑定。**不缓存**——`view_image` 每次调用都重新问一次。
    ///
    /// `refresh()` 本身不会失败（读不到 / 坏文件都降级成健康默认快照），因此
    /// 这里没有错误分支；即便快照是降级结果，取值仍走 `resolve_operation` 的
    /// 正常兜底（`vision.max_image_dimension` 缺省 = 2048）。唯一可能的
    /// 降级是「冻结来源与快照都为空」时返回默认值，这正是期望行为。
    pub fn max_image_dimension(&self) -> u32 {
        let snapshot = self.live.refresh();
        resolve_operation(self, &snapshot).max_image_dimension
    }

    /// 当前生效的用户历史图片张数上限；`None` = 用户未设上限（模型上限仍生效）。
    ///
    /// 与 [`Self::max_image_dimension`] 同一路径、同一兜底策略。
    pub fn max_history_images(&self) -> Option<u32> {
        let snapshot = self.live.refresh();
        resolve_operation(self, &snapshot).max_history_images
    }

    /// 当前生效的全局上下文长度软上限（`compact.max_context_length`）；
    /// `None` = 用户未设上限（跟随模型声明窗口）。
    ///
    /// 与 [`Self::max_history_images`] 同一路径、同一兜底策略。
    pub fn max_context_length(&self) -> Option<u32> {
        let snapshot = self.live.refresh();
        resolve_operation(self, &snapshot).max_context_length
    }
}

/// 一个会话的提示词上下文：真实模型上下文长度 + 统一组合器。
///
/// 上下文长度来自本次装配选定的模型（不是 settings 里的目标值），因此阈值的
/// 分母是真实上下文，而不是某一份文档的默认值。`None` = 模型未声明窗口
/// （由 [`combine_context_length`] 回落到兜底长度）。
#[derive(Clone)]
pub struct AgentSettingsContext {
    pub model_context_length: Option<u32>,
    pub prompt: Arc<LivePromptComposer>,
}

/// 从一份已解析的有效值里读出一次操作需要的标量。
struct ResolvedOperation {
    user_prompt: Option<String>,
    catalog_budget: usize,
    catalog_source: ValueSource,
    max_turns: Option<u32>,
    max_history_images: Option<u32>,
    max_image_dimension: u32,
    compact_ratio: u32,
    max_context_length: Option<u32>,
    user_budget_tokens: usize,
    tool_budget_tokens: usize,
}

impl ResolvedOperation {
    /// 提示词派生只依赖这三项；它们变了就必须重组尚未发出的请求。
    fn prompt_fingerprint(&self) -> (Option<&str>, usize, ValueSource) {
        (
            self.user_prompt.as_deref(),
            self.catalog_budget,
            self.catalog_source,
        )
    }
}

fn resolve_operation(
    binding: &RuntimeSettingsBinding,
    snapshot: &crate::live_settings::SettingsSnapshot,
) -> ResolvedOperation {
    let effective = binding.sources.resolve(&snapshot.settings);
    let value = |key: &str| effective.values.get(key).cloned().unwrap_or_default();
    let source = |key: &str| {
        effective
            .sources
            .get(key)
            .copied()
            .unwrap_or(ValueSource::Default)
    };
    ResolvedOperation {
        user_prompt: value("agent.system_prompt").as_str().map(str::to_string),
        catalog_budget: value("agent.skills_catalog_budget")
            .as_u64()
            .unwrap_or_default() as usize,
        catalog_source: source("agent.skills_catalog_budget"),
        max_turns: value("agent.max_turns")
            .as_u64()
            .map(|value| value as u32)
            .or(Some(MAX_TURNS_DEFAULT)),
        // `null`（未设置）与「不是数字」都落到 `None`：张数上限缺省即不限；
        // CES Demo 模式开启时自动在运行期收窄为 1，不改写 settings.json。
        max_history_images: crate::ces_demo_gate::effective_max_history_images(
            value("vision.max_history_images")
                .as_u64()
                .and_then(|value| u32::try_from(value).ok()),
        ),
        // 长边永远具体：`resolve` 保证该键存在且是数字（缺省为常量），这里
        // 的 `unwrap_or` 只兜「冻结来源被伪造成非数字」这种构造性错误。
        max_image_dimension: value("vision.max_image_dimension")
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(MAX_IMAGE_DIMENSION_DEFAULT),
        compact_ratio: value("compact.ratio")
            .as_u64()
            .unwrap_or(u64::from(COMPACT_RATIO_DEFAULT)) as u32,
        // `null`（未设置）与「不是数字」都落到 `None`：软上限缺省即跟随模型窗口。
        max_context_length: value("compact.max_context_length")
            .as_u64()
            .and_then(|value| u32::try_from(value).ok()),
        user_budget_tokens: value("compact.user_budget_tokens")
            .as_u64()
            .unwrap_or_default() as usize,
        tool_budget_tokens: value("compact.tool_budget_tokens")
            .as_u64()
            .unwrap_or_default() as usize,
    }
}

/// 每会话适配器：读取共享来源，形成 core 需要的窄快照。
pub struct SessionSettingsSource {
    binding: RuntimeSettingsBinding,
    context: AgentSettingsContext,
}

impl std::fmt::Debug for SessionSettingsSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionSettingsSource")
            .field("context_length", &self.context.model_context_length)
            .finish_non_exhaustive()
    }
}

impl SessionSettingsSource {
    /// 一次操作的完整快照。
    ///
    /// 目录扫描之后重查一次：扫描可能很慢，等待期间保存的用户段/预算必须
    /// 进入**尚未发出**的请求。返回时轮次与压缩参数也取自同一份最终快照，
    /// 因此不会出现「提示词是新值、阈值是旧值」的混合。
    fn snapshot_inner(&self) -> Result<LiveAgentSnapshot, LiveSettingsError> {
        for _ in 0..MAX_PROMPT_REBUILDS {
            let snapshot = self.binding.live.refresh();
            let operation = resolve_operation(&self.binding, &snapshot);
            let (prompt, scanned) = self.context.prompt.render_tracked(
                operation.user_prompt.as_deref(),
                operation.catalog_budget,
                operation.catalog_source,
            )?;
            if !scanned {
                return Ok(self.finish(snapshot.revision.clone(), &operation, prompt));
            }

            // The scan is the only long step: re-read and compare the inputs the
            // prompt actually derives from.
            let recheck = self.binding.live.refresh();
            let rechecked = resolve_operation(&self.binding, &recheck);
            if rechecked.prompt_fingerprint() == operation.prompt_fingerprint() {
                return Ok(self.finish(recheck.revision.clone(), &rechecked, prompt));
            }
            // Settings moved while the catalog was being rendered: drop the
            // derived result and rebuild from the new values.
            tracing::debug!("prompt inputs changed during the catalog scan, rebuilding");
        }
        Err(LiveSettingsError::new("settings_unstable"))
    }

    fn finish(
        &self,
        revision: String,
        operation: &ResolvedOperation,
        prompt: Option<String>,
    ) -> LiveAgentSnapshot {
        let window = combine_context_length(
            operation.max_context_length,
            self.context.model_context_length,
        );
        let threshold = compact_threshold_for(window, operation.compact_ratio);
        LiveAgentSnapshot {
            revision,
            max_turns: operation.max_turns,
            compact_threshold: Some(threshold),
            compact_user_budget_tokens: operation.user_budget_tokens,
            compact_tool_budget_tokens: operation.tool_budget_tokens,
            system_prompt: prompt,
            max_history_images: operation.max_history_images,
            max_image_dimension: operation.max_image_dimension,
        }
    }
}

impl AgentSettingsSource for SessionSettingsSource {
    fn snapshot(&self) -> Result<LiveAgentSnapshot, LiveSettingsError> {
        self.snapshot_inner()
    }

    /// 压缩只解析四个参数：不渲染提示词，也不扫描目录。
    fn compact_snapshot(&self) -> Result<LiveCompactSnapshot, LiveSettingsError> {
        let snapshot = self.binding.live.refresh();
        let operation = resolve_operation(&self.binding, &snapshot);
        let window = combine_context_length(
            operation.max_context_length,
            self.context.model_context_length,
        );
        Ok(LiveCompactSnapshot {
            revision: snapshot.revision.clone(),
            compact_threshold: Some(compact_threshold_for(window, operation.compact_ratio)),
            user_budget_tokens: operation.user_budget_tokens,
            tool_budget_tokens: operation.tool_budget_tokens,
        })
    }
}

/// 子代理准入容量的适配器。
struct SessionAdmissionSource {
    binding: RuntimeSettingsBinding,
}

impl AdmissionLimitsSource for SessionAdmissionSource {
    fn snapshot(&self) -> Result<AdmissionLimits, LiveSettingsError> {
        let snapshot = self.binding.live.refresh();
        let effective = self.binding.sources.resolve(&snapshot.settings);
        let value = |key: &str| {
            effective
                .values
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .map(|value| value as u16)
                .unwrap_or_default()
        };
        Ok(AdmissionLimits {
            direct_children: value("agent.max_direct_children"),
            resident_subagents: value("agent.max_resident_subagents"),
        })
    }

    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.binding.live.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_shares_one_live_source_for_the_same_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let live = LiveSettings::shared(path.clone());

        let first = RuntimeSettingsBinding {
            live: Arc::clone(&live),
            sources: Arc::new(FrozenRuntimeSources::default()),
        };
        let second = first.clone();

        assert!(Arc::ptr_eq(&first.live, &second.live));
        assert!(Arc::ptr_eq(&first.sources, &second.sources));
        assert!(
            Arc::ptr_eq(&first.live, &LiveSettings::shared(path)),
            "the binding must use the process-wide shared instance"
        );
    }

    #[test]
    fn binding_resolves_frozen_sources_against_the_live_snapshot() {
        use crate::settings::store::PatchMode;
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let live = LiveSettings::shared(path.clone());
        live.commit(&json!({"agent.max_turns": 41}), PatchMode::ReplaceProvided)
            .unwrap();

        let sources = FrozenRuntimeSources::from_pairs(&[(
            "compact.ratio",
            json!(60),
            crate::live_settings::sources::ValueSource::Override,
        )]);
        let binding = RuntimeSettingsBinding {
            live,
            sources: Arc::new(sources),
        };

        let snapshot = binding.live.refresh();
        let effective = binding.sources.resolve(&snapshot.settings);
        assert_eq!(effective.values["agent.max_turns"], json!(41));
        assert_eq!(
            effective.sources["agent.max_turns"],
            crate::live_settings::sources::ValueSource::Settings
        );
        assert_eq!(effective.values["compact.ratio"], json!(60));
        assert_eq!(
            effective.sources["compact.ratio"],
            crate::live_settings::sources::ValueSource::Override
        );
    }

    /// `compact.max_context_length` 实时生效：软上限与模型窗口取小，未声明窗口时
    /// 以 200k 兜底，清空后回到模型窗口/兜底长度。
    #[test]
    fn live_max_context_length_updates_compact_threshold_for_declared_and_undeclared_models() {
        use crate::config::sample_config;
        use crate::live_settings::prompt::{InitialCatalogPolicy, LivePromptComposer, PromptRole};
        use crate::settings::store::PatchMode;
        use serde_json::json;

        struct Fixture {
            _project: tempfile::TempDir,
            live: Arc<LiveSettings>,
            source: SharedSettingsSource,
        }

        fn fixture(model_context_length: Option<u32>) -> Fixture {
            let project = tempfile::tempdir().unwrap();
            let mut cfg = sample_config();
            cfg.workdir = project.path().to_path_buf();
            let prompt = Arc::new(
                LivePromptComposer::new(
                    &cfg,
                    PromptRole::Normal,
                    None,
                    InitialCatalogPolicy::Bounded,
                )
                .unwrap(),
            );
            let live = LiveSettings::shared(project.path().join("settings.json"));
            let binding = RuntimeSettingsBinding {
                live: Arc::clone(&live),
                sources: Arc::new(FrozenRuntimeSources::default()),
            };
            let source = binding.agent_source(AgentSettingsContext {
                model_context_length,
                prompt,
            });
            Fixture {
                _project: project,
                live,
                source,
            }
        }

        // 已声明 200k 窗口：软上限 100k 取小；设 300k 不放大；清空回到窗口。
        let declared = fixture(Some(200_000));
        assert_eq!(
            declared
                .source
                .compact_snapshot()
                .unwrap()
                .compact_threshold,
            Some(160_000),
            "no soft cap: 200k * 80%"
        );
        declared
            .live
            .commit(
                &json!({"compact.max_context_length": 100_000}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(
            declared.source.snapshot().unwrap().compact_threshold,
            Some(80_000)
        );
        assert_eq!(
            declared
                .source
                .compact_snapshot()
                .unwrap()
                .compact_threshold,
            Some(80_000)
        );
        declared
            .live
            .commit(
                &json!({"compact.max_context_length": 300_000}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(
            declared
                .source
                .compact_snapshot()
                .unwrap()
                .compact_threshold,
            Some(160_000),
            "a soft cap larger than the model window must not widen it"
        );
        declared
            .live
            .commit(
                &json!({"compact.max_context_length": null}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(
            declared
                .source
                .compact_snapshot()
                .unwrap()
                .compact_threshold,
            Some(160_000)
        );

        // 未声明窗口：软上限成为唯一窗口；清空回到 200k 兜底。
        let undeclared = fixture(None);
        assert_eq!(
            undeclared
                .source
                .compact_snapshot()
                .unwrap()
                .compact_threshold,
            Some(160_000),
            "both unset falls back to 200k * 80%"
        );
        undeclared
            .live
            .commit(
                &json!({"compact.max_context_length": 100_000}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(
            undeclared
                .source
                .compact_snapshot()
                .unwrap()
                .compact_threshold,
            Some(80_000)
        );
        undeclared
            .live
            .commit(
                &json!({"compact.max_context_length": 300_000}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(
            undeclared
                .source
                .compact_snapshot()
                .unwrap()
                .compact_threshold,
            Some(240_000)
        );
        undeclared
            .live
            .commit(
                &json!({"compact.max_context_length": null}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(
            undeclared
                .source
                .compact_snapshot()
                .unwrap()
                .compact_threshold,
            Some(160_000)
        );

        // 绑定层直接暴露实时值。
        let binding = RuntimeSettingsBinding {
            live: Arc::clone(&declared.live),
            sources: Arc::new(FrozenRuntimeSources::default()),
        };
        assert_eq!(binding.max_context_length(), None);
        binding
            .live
            .commit(
                &json!({"compact.max_context_length": 100_000}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(binding.max_context_length(), Some(100_000));
    }
}

#[cfg(test)]
mod adapter_tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use crate::config::sample_config;
    use crate::live_settings::prompt::test_hooks;
    use crate::live_settings::prompt::{InitialCatalogPolicy, LivePromptComposer, PromptRole};
    use crate::settings::Settings;
    use crate::settings::store::PatchMode;
    use serde_json::json;

    fn skill_dir(dir: &Path, name: &str, description: &str) {
        let path = dir.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\nbody"),
        )
        .unwrap();
    }

    struct Fixture {
        _project: tempfile::TempDir,
        _skills: tempfile::TempDir,
        live: Arc<LiveSettings>,
        binding: RuntimeSettingsBinding,
        context: AgentSettingsContext,
    }

    fn fixture(with_skills: bool, model_context_length: Option<u32>) -> Fixture {
        let project = tempfile::TempDir::new().unwrap();
        let skills = tempfile::TempDir::new().unwrap();
        std::fs::write(project.path().join("AGENTS.md"), "PROJECT").unwrap();
        if with_skills {
            skill_dir(skills.path(), "alpha-skill", "first catalog entry");
        }
        let mut cfg = sample_config();
        cfg.workdir = project.path().to_path_buf();
        let service = with_skills.then(|| {
            Arc::new(yi_agent_skills::SkillsService::new(vec![(
                skills.path().to_path_buf(),
                yi_agent_skills::SkillScope::User,
            )]))
        });
        let prompt = Arc::new(
            LivePromptComposer::new(
                &cfg,
                PromptRole::Normal,
                service,
                InitialCatalogPolicy::Bounded,
            )
            .unwrap(),
        );
        let live = LiveSettings::shared(project.path().join("settings.json"));
        Fixture {
            binding: RuntimeSettingsBinding {
                live: Arc::clone(&live),
                sources: Arc::new(FrozenRuntimeSources::default()),
            },
            live,
            context: AgentSettingsContext {
                model_context_length,
                prompt,
            },
            _project: project,
            _skills: skills,
        }
    }

    /// The threshold uses the session's real model context, not a global
    /// default: 100000 @ 50% and 200000 @ 50% must differ by exactly 2x.
    #[test]
    fn same_snapshot_uses_session_model_context() {
        let small = fixture(false, Some(100_000));
        small
            .live
            .commit(&json!({"compact.ratio": 50}), PatchMode::ReplaceProvided)
            .unwrap();
        let small_snapshot = small
            .binding
            .agent_source(small.context.clone())
            .snapshot()
            .unwrap();

        let large = fixture(false, Some(200_000));
        large
            .live
            .commit(&json!({"compact.ratio": 50}), PatchMode::ReplaceProvided)
            .unwrap();
        let large_snapshot = large
            .binding
            .agent_source(large.context.clone())
            .snapshot()
            .unwrap();

        assert_eq!(small_snapshot.compact_threshold, Some(50_000));
        assert_eq!(large_snapshot.compact_threshold, Some(100_000));
    }

    /// An undeclared context length falls back to the same 200k the config uses.
    #[test]
    fn undeclared_context_falls_back_to_the_config_length() {
        let fx = fixture(false, None);
        fx.live
            .commit(&json!({"compact.ratio": 80}), PatchMode::ReplaceProvided)
            .unwrap();
        let snapshot = fx
            .binding
            .agent_source(fx.context.clone())
            .snapshot()
            .unwrap();
        assert_eq!(snapshot.compact_threshold, Some(160_000));
    }

    /// Rendered prompt follows the live user segment and budget on each call.
    #[test]
    fn snapshot_renders_the_live_user_segment_and_budget() {
        let fx = fixture(true, Some(200_000));
        fx.live
            .commit(
                &json!({"agent.system_prompt": "USER-A"}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        let source = fx.binding.agent_source(fx.context.clone());
        let first = source.snapshot().unwrap();
        assert!(first.system_prompt.as_deref().unwrap().contains("USER-A"));
        assert!(
            first
                .system_prompt
                .as_deref()
                .unwrap()
                .contains("alpha-skill")
        );

        fx.live
            .commit(
                &json!({"agent.system_prompt": "USER-B"}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        let second = source.snapshot().unwrap();
        let prompt = second.system_prompt.as_deref().unwrap();
        assert!(prompt.contains("USER-B"));
        assert!(!prompt.contains("USER-A"), "the old segment must be gone");
        assert!(prompt.contains("alpha-skill"), "the catalog stays");
    }

    /// Compaction must never render the normal prompt or scan the catalog.
    #[test]
    fn compact_snapshot_never_renders_the_prompt() {
        let _serial = test_hooks::serial();
        let fx = fixture(true, Some(200_000));
        fx.live
            .commit(
                &json!({
                    "agent.system_prompt": "USER-A",
                    "compact.ratio": 60,
                    "compact.user_budget_tokens": 111,
                    "compact.tool_budget_tokens": 222,
                }),
                PatchMode::ReplaceProvided,
            )
            .unwrap();

        // Install a barrier that would hang a normal render; compaction must
        // never reach it.
        let target = Arc::as_ptr(&fx.context.prompt) as usize;
        let (entered_tx, entered_rx) = mpsc::channel();
        test_hooks::install(
            target,
            Arc::new(move || {
                let _ = entered_tx.send(());
            }),
        );

        let source = fx.binding.agent_source(fx.context.clone());
        let compact = source.compact_snapshot().unwrap();
        assert_eq!(compact.compact_threshold, Some(120_000));
        assert_eq!(compact.user_budget_tokens, 111);
        assert_eq!(compact.tool_budget_tokens, 222);
        assert!(
            entered_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "compaction must not scan the catalog"
        );
        test_hooks::clear();

        // The normal path does reach it, which proves the barrier is live.
        let (entered_tx, entered_rx) = mpsc::channel();
        test_hooks::install(
            target,
            Arc::new(move || {
                let _ = entered_tx.send(());
            }),
        );
        source.snapshot().unwrap();
        assert!(
            entered_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the normal path must scan"
        );
        test_hooks::clear();
    }

    /// A save during the catalog scan must be reflected in the returned
    /// snapshot, not just inside the composer.
    #[test]
    fn catalog_wait_rechecks_the_unstarted_snapshot() {
        let _serial = test_hooks::serial();
        let fx = fixture(true, Some(200_000));
        fx.live
            .commit(
                &json!({"agent.system_prompt": "USER-A", "agent.max_turns": 7}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        let live = Arc::clone(&fx.live);
        let source = fx.binding.agent_source(fx.context.clone());

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
        let target = Arc::as_ptr(&fx.context.prompt) as usize;
        {
            let release_rx = Arc::clone(&release_rx);
            test_hooks::install(
                target,
                Arc::new(move || {
                    let _ = entered_tx.send(());
                    let _ = release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10));
                }),
            );
        }

        let handle = std::thread::spawn(move || source.snapshot());
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the scan must reach the barrier");

        // Save while the scan is parked: a new user segment, budget and cap.
        live.commit(
            &json!({
                "agent.system_prompt": "USER-B",
                "agent.max_turns": 9,
                "compact.ratio": 25,
            }),
            PatchMode::ReplaceProvided,
        )
        .unwrap();
        release_tx.send(()).unwrap();

        let snapshot = handle.join().unwrap().unwrap();
        let prompt = snapshot.system_prompt.as_deref().unwrap();
        assert!(prompt.contains("USER-B"), "prompt: {prompt}");
        assert!(!prompt.contains("USER-A"));
        assert_eq!(
            snapshot.max_turns,
            Some(9),
            "the cap must come from the final read"
        );
        assert_eq!(snapshot.compact_threshold, Some(50_000));
        test_hooks::clear();
    }

    /// Without a catalog scan there is no wait, so one read is enough and the
    /// snapshot is consistent.
    #[test]
    fn snapshot_without_skills_reads_once_and_stays_consistent() {
        let fx = fixture(false, Some(200_000));
        fx.live
            .commit(
                &json!({"agent.system_prompt": "USER-A", "agent.max_turns": 11}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        let snapshot = fx
            .binding
            .agent_source(fx.context.clone())
            .snapshot()
            .unwrap();
        assert_eq!(snapshot.max_turns, Some(11));
        assert!(snapshot.system_prompt.unwrap().contains("USER-A"));
    }

    /// Admission limits come from the same source and wake subscribers.
    #[test]
    fn admission_source_resolves_live_capacities() {
        let fx = fixture(false, Some(200_000));
        fx.live
            .commit(
                &json!({"agent.max_direct_children": 3, "agent.max_resident_subagents": 5}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        let source = fx.binding.admission_source();
        let limits = source.snapshot().unwrap();
        assert_eq!(limits.direct_children, 3);
        assert_eq!(limits.resident_subagents, 5);

        let receiver = source.subscribe();
        assert!(!receiver.has_changed().unwrap());
        fx.live
            .commit(
                &json!({"agent.max_direct_children": 2}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert!(receiver.has_changed().unwrap());
        assert_eq!(source.snapshot().unwrap().direct_children, 2);
    }

    /// A configuration without explicit values still resolves defaults, never
    /// zeroes: a missing document must not read as "no children allowed".
    #[test]
    fn missing_settings_resolve_to_defaults_not_zero() {
        let fx = fixture(false, Some(200_000));
        let limits = fx.binding.admission_source().snapshot().unwrap();
        assert_eq!(
            limits.direct_children,
            crate::config::DIRECT_CHILDREN_DEFAULT
        );
        assert_eq!(
            limits.resident_subagents,
            crate::config::RESIDENT_SUBAGENTS_DEFAULT
        );
        let _ = Settings::default();
    }
}

/// Host-level assertions: a real `Agent` against a recording provider.
///
/// These live in the library (not `tests/`) because they drive the catalog
/// barrier, which is an internal test-only injection point. The claim under test
/// is "the request that actually went out used the final settings".
#[cfg(test)]
mod host_tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::Duration;

    use futures::StreamExt;
    use serde_json::json;
    use tokio::time::timeout;

    use yi_agent_core::{
        Agent, AgentConfig, AgentEvent, DoneReason, Provider, ProviderEvent, ProviderRequest,
        StopReason, ToolRegistry,
    };

    use super::*;
    use crate::config::sample_config;
    use crate::live_settings::prompt::{
        InitialCatalogPolicy, LivePromptComposer, PromptRole, test_hooks,
    };
    use crate::settings::store::PatchMode;

    struct RecordingProvider {
        requests: Arc<std::sync::Mutex<Vec<ProviderRequest>>>,
    }

    impl RecordingProvider {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                requests: Arc::new(std::sync::Mutex::new(Vec::new())),
            })
        }

        fn recorded(&self) -> Vec<ProviderRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl Provider for RecordingProvider {
        async fn call_stream(
            &self,
            req: ProviderRequest,
        ) -> Result<futures::stream::BoxStream<'static, ProviderEvent>, yi_agent_core::ProviderError>
        {
            self.requests.lock().unwrap().push(req);
            Ok(futures::stream::iter(vec![
                ProviderEvent::TextDelta("done".to_string()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ])
            .boxed())
        }
    }

    fn skill_dir(dir: &Path, name: &str) {
        let path = dir.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: a skill for the catalog\n---\nbody"),
        )
        .unwrap();
    }

    struct Harness {
        _project: tempfile::TempDir,
        _skills: tempfile::TempDir,
        live: Arc<LiveSettings>,
        binding: RuntimeSettingsBinding,
        context: AgentSettingsContext,
    }

    fn harness(model_context_length: Option<u32>) -> Harness {
        let project = tempfile::TempDir::new().unwrap();
        let skills = tempfile::TempDir::new().unwrap();
        skill_dir(skills.path(), "alpha-skill");
        std::fs::write(project.path().join("AGENTS.md"), "PROJECT-RULES").unwrap();

        let mut cfg = sample_config();
        cfg.workdir = project.path().to_path_buf();
        cfg.system_prompt = None;
        cfg.max_turns = 3;

        let service = Arc::new(yi_agent_skills::SkillsService::new(vec![(
            skills.path().to_path_buf(),
            yi_agent_skills::SkillScope::User,
        )]));
        let prompt = Arc::new(
            LivePromptComposer::new(
                &cfg,
                PromptRole::Normal,
                Some(service),
                InitialCatalogPolicy::Bounded,
            )
            .unwrap(),
        );

        let live = LiveSettings::shared(project.path().join("settings.json"));
        Harness {
            binding: RuntimeSettingsBinding {
                live: Arc::clone(&live),
                sources: Arc::new(FrozenRuntimeSources::default()),
            },
            live,
            context: AgentSettingsContext {
                model_context_length,
                prompt,
            },
            _project: project,
            _skills: skills,
        }
    }

    async fn run(agent: &mut Agent, prompt: &str) -> Vec<AgentEvent> {
        let stream = agent
            .run(prompt.to_string())
            .await
            .expect("the run must start");
        timeout(Duration::from_secs(15), async move {
            stream.collect::<Vec<_>>().await
        })
        .await
        .expect("run did not finish")
    }

    fn composer_key(context: &AgentSettingsContext) -> usize {
        Arc::as_ptr(&context.prompt) as usize
    }

    /// A save that lands while the catalog is being scanned must reach the
    /// request that has not been sent yet: user segment, cap and compaction
    /// parameters all come from one final snapshot.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn catalog_wait_rechecks_the_first_provider_request() {
        // This test installs a process-global barrier; serialise it, but never
        // hold the guard across an await (clippy::await_holding_lock).
        let serial = test_hooks::serial();
        let harness = harness(Some(200_000));
        harness
            .live
            .commit(
                &json!({
                    "agent.system_prompt": "USER-A",
                    "agent.max_turns": 5,
                    "compact.ratio": 80,
                }),
                PatchMode::ReplaceProvided,
            )
            .unwrap();

        let source = harness.binding.agent_source(harness.context.clone());
        let live = Arc::clone(&harness.live);
        let target = composer_key(&harness.context);

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
        {
            let release_rx = Arc::clone(&release_rx);
            test_hooks::install(
                target,
                Arc::new(move || {
                    let _ = entered_tx.send(());
                    let _ = release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10));
                }),
            );
        }

        let saver = tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the scan must park");
            live.commit(
                &json!({
                    "agent.system_prompt": "USER-B",
                    "agent.max_turns": 9,
                    "compact.ratio": 25,
                }),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
            release_tx.send(()).unwrap();
        });

        let provider = RecordingProvider::new();
        let config = AgentConfig {
            max_turns: Some(200),
            system_prompt: Some("static-should-not-be-used".to_string()),
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(provider.clone(), Arc::new(ToolRegistry::new()), config);
        agent.set_live_settings(source);

        // Release the global serialisation before any await: the barrier itself
        // already guarantees the ordering this test needs.
        drop(serial);
        let events = run(&mut agent, "hello").await;
        saver.await.unwrap();
        test_hooks::clear();

        assert!(
            events
                .iter()
                .all(|event| !matches!(event, AgentEvent::Error(_))),
            "unexpected error: {events:?}"
        );
        let requests = provider.recorded();
        let system = requests
            .first()
            .and_then(|request| request.system.clone())
            .expect("the request must carry a system prompt");
        assert!(system.contains("USER-B"), "prompt: {system}");
        assert!(
            !system.contains("USER-A"),
            "the parked scan must be discarded"
        );
        assert!(!system.contains("static-should-not-be-used"));
        assert!(system.contains("alpha-skill"), "catalog: {system}");
        assert!(system.contains("PROJECT-RULES"));
    }

    /// Clearing the user segment between turns keeps every other block.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clearing_the_user_prompt_between_turns_keeps_the_other_segments() {
        let harness = harness(Some(200_000));
        harness
            .live
            .commit(
                &json!({"agent.system_prompt": "USER-A"}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();

        let provider = RecordingProvider::new();
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );
        agent.set_live_settings(harness.binding.agent_source(harness.context.clone()));

        run(&mut agent, "first").await;
        harness
            .live
            .commit(
                &json!({"agent.system_prompt": ""}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        run(&mut agent, "second").await;

        let requests = provider.recorded();
        assert!(requests.len() >= 2, "two turns must reach the provider");
        let first = requests[0].system.clone().unwrap();
        let second = requests[1].system.clone().unwrap();
        assert!(first.contains("USER-A"));
        assert!(!second.contains("USER-A"), "second: {second}");
        assert!(!second.contains("User-provided instructions:"));
        assert!(second.contains("PROJECT-RULES"), "second: {second}");
        assert!(second.contains("alpha-skill"), "second: {second}");
        assert!(second.contains("Current date:"));
    }

    /// `compact.max_context_length` 收紧后，下一轮在下一个安全执行点真的触发
    /// 自动压缩：阈值随实时软上限变小，上一轮实测用量越过新阈值。
    ///
    /// 起始 200k 窗口（默认阈值 160k），第一轮实测 100k 不触发；把软上限收紧
    /// 到下限 1_000（阈值 800）后，第二轮在 THINK 之前先走摘要压缩，再发正常
    /// 请求。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_max_context_length_triggers_auto_compaction_at_next_safe_point() {
        use yi_agent_core::{TokenUsage, ToolRegistry};

        struct ScriptedProvider {
            scripts: Vec<Vec<ProviderEvent>>,
            next: std::sync::Mutex<usize>,
        }

        #[async_trait::async_trait]
        impl Provider for ScriptedProvider {
            async fn call_stream(
                &self,
                _req: ProviderRequest,
            ) -> Result<
                futures::stream::BoxStream<'static, ProviderEvent>,
                yi_agent_core::ProviderError,
            > {
                let mut next = self.next.lock().unwrap();
                let script = self.scripts.get(*next).cloned().unwrap_or_default();
                *next += 1;
                Ok(futures::stream::iter(script).boxed())
            }
        }

        let harness = harness(Some(200_000));
        let provider: Arc<dyn Provider> = Arc::new(ScriptedProvider {
            scripts: vec![
                vec![
                    ProviderEvent::TextDelta("first answer".to_string()),
                    ProviderEvent::Usage(TokenUsage {
                        input_tokens: 100_000,
                        ..Default::default()
                    }),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
                vec![
                    ProviderEvent::TextDelta("summary".to_string()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
                vec![
                    ProviderEvent::TextDelta("second answer".to_string()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ],
            ],
            next: std::sync::Mutex::new(0),
        });
        // Seed two completed turns so compaction has something to drop: a
        // two-message session cannot shrink below [user, summary].
        let mut session = yi_agent_core::Session::new();
        session.push(yi_agent_core::Message::user("old1"));
        session.push(yi_agent_core::Message::assistant(vec![
            yi_agent_core::ContentBlock::Text("reply1".into()),
        ]));
        session.push(yi_agent_core::Message::user("old2"));
        session.push(yi_agent_core::Message::assistant(vec![
            yi_agent_core::ContentBlock::Text("reply2".into()),
        ]));
        let mut agent = Agent::new(
            provider,
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        )
        .with_session(session);
        agent.set_live_settings(harness.binding.agent_source(harness.context.clone()));

        // 第一轮：200k * 80% = 160k 阈值，实测 100k 未越过 —— 不压缩。
        let first = run(&mut agent, "first").await;
        assert!(
            first
                .iter()
                .all(|event| !matches!(event, AgentEvent::AutoCompacting { .. })),
            "the large window must not auto-compact: {first:?}"
        );
        assert_eq!(agent.session().last_input_tokens(), Some(100_000));
        assert_eq!(
            agent.session().len(),
            6,
            "turn 1 must append the prompt and reply without compacting"
        );

        harness
            .live
            .commit(
                &json!({"compact.max_context_length": 1_000}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(
            harness
                .binding
                .agent_source(harness.context.clone())
                .compact_snapshot()
                .unwrap()
                .compact_threshold,
            Some(800),
            "1_000 * 80% must be the tightened threshold"
        );

        // 第二轮：实测 100k >= 800，在下一个安全执行点触发自动压缩。
        let second = run(&mut agent, "second").await;
        assert!(
            second.iter().any(|event| matches!(
                event,
                AgentEvent::AutoCompacting {
                    old_msg_count,
                    new_msg_count,
                } if *old_msg_count > *new_msg_count
            )),
            "lowering the soft cap must trigger auto-compaction: {second:?}"
        );
        assert_eq!(
            agent.session().last_input_tokens(),
            None,
            "compaction must clear the measured usage baseline"
        );
    }

    /// A cap reached at the safe point ends the run before the next iteration,
    /// so no second request is built and no tool is replayed.
    ///
    /// The provider asks for one tool call, which is what makes a second
    /// iteration possible; the live snapshot then reports a cap of one, so the
    /// loop must stop with `MaxTurns` after exactly one completed request.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reached_turn_limit_stops_before_the_next_iteration() {
        let harness = harness(Some(200_000));
        harness
            .live
            .commit(&json!({"agent.max_turns": 1}), PatchMode::ReplaceProvided)
            .unwrap();

        struct ToolCallingProvider {
            requests: Arc<std::sync::Mutex<Vec<ProviderRequest>>>,
        }

        #[async_trait::async_trait]
        impl Provider for ToolCallingProvider {
            async fn call_stream(
                &self,
                req: ProviderRequest,
            ) -> Result<
                futures::stream::BoxStream<'static, ProviderEvent>,
                yi_agent_core::ProviderError,
            > {
                let index = {
                    let mut requests = self.requests.lock().unwrap();
                    requests.push(req);
                    requests.len()
                };
                let events = if index == 1 {
                    vec![
                        ProviderEvent::ToolUseStart {
                            id: "call-1".to_string(),
                            name: "bash".to_string(),
                        },
                        ProviderEvent::ToolUseDelta {
                            id: "call-1".to_string(),
                            partial_json: "{\"command\":\"echo hi\"}".to_string(),
                        },
                        ProviderEvent::ToolUseEnd {
                            id: "call-1".to_string(),
                        },
                        // A tool-bearing turn is what makes another iteration
                        // possible; the stop reason itself carries no tool tag.
                        ProviderEvent::Stop {
                            reason: StopReason::EndTurn,
                        },
                    ]
                } else {
                    vec![
                        ProviderEvent::TextDelta("done".to_string()),
                        ProviderEvent::Stop {
                            reason: StopReason::EndTurn,
                        },
                    ]
                };
                Ok(futures::stream::iter(events).boxed())
            }
        }

        let provider = Arc::new(ToolCallingProvider {
            requests: Arc::new(std::sync::Mutex::new(Vec::new())),
        });
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
        );
        agent.set_live_settings(harness.binding.agent_source(harness.context.clone()));

        let events = run(&mut agent, "hello").await;
        let reasons: Vec<DoneReason> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Done { reason } => Some(reason.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            reasons,
            vec![DoneReason::MaxTurns],
            "the cap must stop the second iteration: {events:?}"
        );
        assert_eq!(
            provider.requests.lock().unwrap().len(),
            1,
            "no second request may be built"
        );
    }
}

#[cfg(test)]
mod vision_binding_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use futures::StreamExt;
    use tokio::time::timeout;
    use yi_agent_core::{
        Agent, AgentConfig, ContentBlock, ImageSource, Provider, ProviderError, ProviderEvent,
        ProviderRequest, StopReason, ToolRegistry,
    };

    use super::*;
    use crate::config::{MAX_IMAGE_DIMENSION_DEFAULT, sample_config};
    use crate::live_settings::LiveSettings;
    use crate::live_settings::prompt::{InitialCatalogPolicy, LivePromptComposer, PromptRole};
    use crate::settings::store::PatchMode;
    use serde_json::json;

    struct Fixture {
        _project: tempfile::TempDir,
        live: Arc<LiveSettings>,
        binding: RuntimeSettingsBinding,
        context: AgentSettingsContext,
    }

    fn fixture() -> Fixture {
        let project = tempfile::TempDir::new().unwrap();
        let cfg = sample_config();
        let prompt = Arc::new(
            LivePromptComposer::new(
                &cfg,
                PromptRole::Normal,
                None,
                InitialCatalogPolicy::Bounded,
            )
            .unwrap(),
        );
        let live = LiveSettings::shared(project.path().join("settings.json"));
        Fixture {
            binding: RuntimeSettingsBinding {
                live: Arc::clone(&live),
                sources: Arc::new(FrozenRuntimeSources::default()),
            },
            live,
            context: AgentSettingsContext {
                model_context_length: Some(200_000),
                prompt,
            },
            _project: project,
        }
    }

    /// 首次快照即带上 vision 默认值：`None` 上限 + 常量长边。
    #[test]
    fn the_agent_snapshot_carries_the_vision_defaults() {
        let fixture = fixture();
        let snapshot = fixture
            .binding
            .agent_source(fixture.context.clone())
            .snapshot()
            .unwrap();
        assert_eq!(snapshot.max_history_images, None);
        assert_eq!(snapshot.max_image_dimension, MAX_IMAGE_DIMENSION_DEFAULT);
    }

    /// 提交补丁后，下一次 `snapshot()` 必须看到新值（无需重建绑定）。
    #[test]
    fn a_committed_patch_reaches_the_next_agent_snapshot() {
        let fixture = fixture();
        fixture
            .live
            .commit(
                &json!({
                    "vision.max_history_images": 6,
                    "vision.max_image_dimension": 900,
                }),
                PatchMode::ReplaceProvided,
            )
            .unwrap();

        let snapshot = fixture
            .binding
            .agent_source(fixture.context.clone())
            .snapshot()
            .unwrap();
        assert_eq!(snapshot.max_history_images, Some(6));
        assert_eq!(snapshot.max_image_dimension, 900);
    }

    /// 访问器与快照同源：提交后立即读到新值，且不缓存。
    #[test]
    fn the_accessors_read_the_live_snapshot() {
        let fixture = fixture();
        assert_eq!(fixture.binding.max_history_images(), None);
        assert_eq!(
            fixture.binding.max_image_dimension(),
            MAX_IMAGE_DIMENSION_DEFAULT
        );

        fixture
            .live
            .commit(
                &json!({
                    "vision.max_history_images": 11,
                    "vision.max_image_dimension": 1500,
                }),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(fixture.binding.max_history_images(), Some(11));
        assert_eq!(fixture.binding.max_image_dimension(), 1500);

        // 删键回落：访问器不缓存旧值。
        fixture
            .live
            .commit(
                &json!({
                    "vision.max_history_images": serde_json::Value::Null,
                    "vision.max_image_dimension": serde_json::Value::Null,
                }),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(fixture.binding.max_history_images(), None);
        assert_eq!(
            fixture.binding.max_image_dimension(),
            MAX_IMAGE_DIMENSION_DEFAULT
        );
    }

    /// 冻结 override 压过 live 编辑：访问器走的是同一条 resolve 路径。
    #[test]
    fn a_frozen_override_wins_over_live_edits_in_the_accessors() {
        let fixture = fixture();
        let binding = RuntimeSettingsBinding {
            live: Arc::clone(&fixture.live),
            sources: Arc::new(FrozenRuntimeSources::from_pairs(&[(
                "vision.max_image_dimension",
                json!(333),
                crate::live_settings::sources::ValueSource::Override,
            )])),
        };
        fixture
            .live
            .commit(
                &json!({"vision.max_image_dimension": 1200}),
                PatchMode::ReplaceProvided,
            )
            .unwrap();
        assert_eq!(binding.max_image_dimension(), 333);
    }

    /// 坏文件不会让访问器 panic：刷新降级成健康默认，取值回落到默认常量。
    #[test]
    fn the_accessors_survive_an_unreadable_settings_file() {
        let fixture = fixture();
        std::fs::write(fixture.live.path(), "{ not json").unwrap();
        assert_eq!(fixture.binding.max_history_images(), None);
        assert_eq!(
            fixture.binding.max_image_dimension(),
            MAX_IMAGE_DIMENSION_DEFAULT
        );
    }

    /// 两个视觉键都必须在**真实请求**上生效，而不是只出现在快照里。
    ///
    /// `vision.max_history_images` 决定请求里能带几张图；
    /// `vision.max_image_dimension` 决定二级降级的缩放长边。两者都从 live
    /// 设置读，所以这里提交补丁后跑一轮，直接看 provider 收到的请求。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_vision_keys_change_the_request_the_provider_receives() {
        struct RecordingProvider {
            requests: Arc<std::sync::Mutex<Vec<ProviderRequest>>>,
        }

        #[async_trait::async_trait]
        impl Provider for RecordingProvider {
            async fn call_stream(
                &self,
                req: ProviderRequest,
            ) -> Result<futures::stream::BoxStream<'static, ProviderEvent>, ProviderError>
            {
                self.requests.lock().unwrap().push(req);
                Ok(futures::stream::iter(vec![
                    ProviderEvent::TextDelta("done".to_string()),
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn,
                    },
                ])
                .boxed())
            }
        }

        /// 记录收到的缩放长边，并真的把 payload 截小（否则不省字节就不降级）。
        struct RecordingDownscaler {
            seen: Arc<std::sync::Mutex<Vec<u32>>>,
        }

        impl yi_agent_core::image_projection::ImageDownscaler for RecordingDownscaler {
            fn downscale(
                &self,
                data: &str,
                media_type: &str,
                max_edge: u32,
            ) -> Option<(String, String)> {
                self.seen.lock().unwrap().push(max_edge);
                Some((data[..data.len() / 100].to_string(), media_type.to_string()))
            }
        }

        fn image(path: &str) -> ContentBlock {
            ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: "image/jpeg".to_string(),
                    data: "A".repeat(300_000),
                },
                detail: Default::default(),
                path: Some(path.to_string()),
            }
        }

        fn image_blocks(request: &ProviderRequest) -> usize {
            request
                .messages
                .iter()
                .flat_map(|message| message.content.iter())
                .filter(|block| matches!(block, ContentBlock::Image { .. }))
                .count()
        }

        let fixture = fixture();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let provider = Arc::new(RecordingProvider {
            requests: Arc::clone(&requests),
        });
        let seen_edges = Arc::new(std::sync::Mutex::new(Vec::new()));
        let config = AgentConfig {
            request_body_soft_limit: 10,
            request_body_hard_limit: 100_000,
            request_keep_full_images: 0,
            image_downscaler: Some(Arc::new(RecordingDownscaler {
                seen: Arc::clone(&seen_edges),
            })),
            ..AgentConfig::default()
        };

        // 两张不同 path 的图：上限设 1 时只能留下一张。
        let mut session = yi_agent_core::agent::Session::new();
        session.push(yi_agent_core::Message {
            role: yi_agent_core::Role::User,
            content: vec![ContentBlock::Text("look".to_string()), image("a.png")],
        });
        session.push(yi_agent_core::Message {
            role: yi_agent_core::Role::User,
            content: vec![ContentBlock::Text("and".to_string()), image("b.png")],
        });
        let mut agent =
            Agent::new(provider, Arc::new(ToolRegistry::new()), config).with_session(session);
        agent.set_live_settings(fixture.binding.agent_source(fixture.context.clone()));

        fixture
            .live
            .commit(
                &json!({
                    "vision.max_history_images": 1,
                    "vision.max_image_dimension": 512,
                }),
                PatchMode::ReplaceProvided,
            )
            .unwrap();

        let stream = agent.run("hello".to_string()).await.expect("run starts");
        timeout(Duration::from_secs(15), async move {
            stream.collect::<Vec<_>>().await
        })
        .await
        .expect("run must finish");

        let recorded = requests.lock().unwrap().clone();
        let request = recorded.first().expect("the provider must be called");
        assert_eq!(
            image_blocks(request),
            1,
            "`vision.max_history_images`=1 must trim the request to one image"
        );
        assert_eq!(
            seen_edges.lock().unwrap().as_slice(),
            &[512u32],
            "`vision.max_image_dimension` must bound the downscale edge"
        );
    }

    /// CES Demo 模式开启时，运行期生效的 `max_history_images` 自动收窄为 1
    /// （无论用户未配置还是已配置更大值），且不改写 `settings.json`；
    /// 关闭后立即恢复用户原有配置。
    #[test]
    fn ces_demo_mode_caps_effective_max_history_images_to_one_without_mutating_file() {
        let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let fixture = fixture();
        let source = fixture.binding.agent_source(fixture.context.clone());

        // 1. 未配置时：关闭为 None，开启为 Some(1)，关闭恢复 None。
        assert_eq!(fixture.binding.max_history_images(), None);
        assert_eq!(source.snapshot().unwrap().max_history_images, None);
        {
            let _gate = crate::ces_demo_gate::CesDemoGateGuard::set(true);
            assert_eq!(fixture.binding.max_history_images(), Some(1));
            assert_eq!(source.snapshot().unwrap().max_history_images, Some(1));
        }
        assert_eq!(fixture.binding.max_history_images(), None);
        assert_eq!(source.snapshot().unwrap().max_history_images, None);

        // 2. 用户已配置为 6 时：开启压为 Some(1)，关闭恢复 Some(6)，磁盘值保持 6。
        fixture
            .live
            .commit(
                &json!({ "vision.max_history_images": 6 }),
                PatchMode::ReplaceProvided,
            )
            .expect("6 is in range");
        assert_eq!(fixture.binding.max_history_images(), Some(6));
        {
            let _gate = crate::ces_demo_gate::CesDemoGateGuard::set(true);
            assert_eq!(fixture.binding.max_history_images(), Some(1));
            assert_eq!(source.snapshot().unwrap().max_history_images, Some(1));
            assert_eq!(
                fixture.live.refresh().settings.vision.max_history_images,
                Some(6),
                "CES Demo must not overwrite persisted settings.json"
            );
        }
        assert_eq!(fixture.binding.max_history_images(), Some(6));
        assert_eq!(source.snapshot().unwrap().max_history_images, Some(6));
    }
}
