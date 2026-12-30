//! 标题生成：首轮输入后为新 thread 起标题。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 6）。

use std::sync::Arc;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::protocol::Notification;
use crate::server::{TITLE_TIMEOUT, write_notification};

/// 后台标题生成解析全局默认 `subagent_model` 所需的上下文。
#[derive(Clone)]
pub(crate) struct TitleModelSource {
    pub(crate) models_path: std::path::PathBuf,
    pub(crate) base_cfg: yi_agent_runtime::config::RuntimeConfig,
}

impl TitleModelSource {
    pub(crate) fn new(
        models_path: impl Into<std::path::PathBuf>,
        base_cfg: yi_agent_runtime::config::RuntimeConfig,
    ) -> Self {
        Self {
            models_path: models_path.into(),
            base_cfg,
        }
    }
}

/// 若全局默认 `subagent_model` 已配置且在 `catalog.models` 中存在，解析出其有效
/// `RuntimeConfig` 与命中的条目名；否则返回 `None`（调用方回退到当前会话模型）。
///
/// 刻意只看全局 `subagent_model`，不读取 `subagent_role_models`。
pub(crate) fn resolve_title_model_config(
    base_cfg: &yi_agent_runtime::config::RuntimeConfig,
    catalog: &yi_agent_runtime::models::ModelCatalog,
) -> Option<(yi_agent_runtime::config::RuntimeConfig, String)> {
    let name = catalog.subagent_model.as_deref()?;
    catalog.models.iter().find(|m| m.name == name)?;
    let effective = yi_agent_runtime::models::resolve_effective(base_cfg, catalog, Some(name));
    Some((effective, name.to_string()))
}

fn resolve_title_provider_and_config(
    source: Option<&TitleModelSource>,
    fallback_provider: Arc<dyn yi_agent_core::Provider>,
    fallback_config: yi_agent_core::AgentConfig,
) -> (Arc<dyn yi_agent_core::Provider>, yi_agent_core::AgentConfig) {
    let Some(source) = source else {
        return (fallback_provider, fallback_config);
    };
    let catalog = yi_agent_runtime::models::load_catalog_from(&source.models_path);
    let Some((effective, model_ref)) = resolve_title_model_config(&source.base_cfg, &catalog)
    else {
        return (fallback_provider, fallback_config);
    };
    match yi_agent_runtime::bootstrap::build_provider(&effective) {
        Ok(provider) => {
            let config = yi_agent_runtime::bootstrap::build_agent_config(&effective, None);
            (provider, config)
        }
        Err(e) => {
            tracing::warn!(
                %e,
                %model_ref,
                "failed to build subagent provider for title generation; falling back to session model"
            );
            (fallback_provider, fallback_config)
        }
    }
}

/// 用户首次输入落地时立刻命名的入口。
///
/// 旧的实现把标题生成放在 `persist_and_finish_turn`：用户要等整轮跑完（可能数十
/// 秒）才在侧栏看到有意义的标题。这里把它前移到 turn 开始处，材料也从「提问 +
/// 助手回复」收敛成「只取用户输入」——此刻助手还没有任何输出。
///
/// 触发条件是 `ThreadStore::touch` 返回 `true`（meta 的 title 由 `None` 变成兜底
/// 截断值）。组长会话（`is_lead_meta`）被 `touch` 直接跳过；插件驱动会话创建时
/// 标题已非空，因此天然不触发；手动改名之后 title 也非空，同样不会重新生成——
/// 一旦标题非空，`touch` 永不再返回 `true`，这条路径对同一会话只会有一次。
///
/// 材料只有用户输入（`prompt`，即 `display_text` 原话，不含附件清单）。因此
/// 纯图片 / 纯附件消息（`display_text` 为空）没有可用材料，不会生成标题，
/// 会话保留兜底或空标题。
///
/// **不得阻塞 driver**：调用方负责 `tokio::spawn`，本函数只做生成 → 清洗 → CAS
/// → 广播，任何失败都静默保留兜底标题（标题是锦上添花，绝不能影响 turn）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn generate_title_for_first_input(
    thread_id: String,
    prompt: String,
    fallback: String,
    provider: Arc<dyn yi_agent_core::Provider>,
    config: yi_agent_core::AgentConfig,
    title_model_source: Option<TitleModelSource>,
    store: Arc<crate::thread_store::ThreadStore>,
    hub: Arc<crate::broadcast::Broadcaster>,
) {
    generate_title_for_first_input_with_timeout(
        thread_id,
        prompt,
        fallback,
        provider,
        config,
        title_model_source,
        store,
        hub,
        TITLE_TIMEOUT,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn generate_title_for_first_input_with_timeout(
    thread_id: String,
    prompt: String,
    fallback: String,
    provider: Arc<dyn yi_agent_core::Provider>,
    config: yi_agent_core::AgentConfig,
    title_model_source: Option<TitleModelSource>,
    store: Arc<crate::thread_store::ThreadStore>,
    hub: Arc<crate::broadcast::Broadcaster>,
    timeout: std::time::Duration,
) {
    let (provider, config) =
        resolve_title_provider_and_config(title_model_source.as_ref(), provider, config);
    // 材料只有用户输入：`None` 让 `build_title_material` 省略「助手回复：」段。
    let generated = tokio::time::timeout(
        timeout,
        yi_agent_core::title::generate_title(&provider, &config, &prompt, None),
    )
    .await;
    match generated {
        Ok(Ok(Some(title))) => {
            // 仅在 CAS **确实替换**（`Ok(true)`）后广播：`Ok(false)` 表示标题已被
            // 手动改名抢占或 thread 不存在，磁盘上不是这个值，广播它会让客户端
            // 显示一个不存在的标题。
            match store.set_title_if_unchanged(&thread_id, &fallback, &title) {
                Ok(true) => {
                    if let Err(e) = write_notification(
                        &hub,
                        &Notification::TitleChanged {
                            thread_id: thread_id.clone(),
                            title,
                        },
                    )
                    .await
                    {
                        eprintln!("[app-server] failed to broadcast title change {thread_id}: {e}");
                    }
                }
                Ok(false) => {}
                Err(e) => eprintln!("[app-server] failed to set LLM title {thread_id}: {e}"),
            }
        }
        // 模型产出无法作为标题：保留兜底标题。
        //
        // 这条路径过去完全静默，导致「LLM 标题不常见」查了很久：推理模型把
        // `max_tokens` 烧在思考上、正文留空，就落在这里。留一条 info，
        // 下次同类症状能直接从日志看出来。
        Ok(Ok(None)) => {
            tracing::info!(
                %thread_id,
                "title generation produced no usable title; keeping fallback"
            );
        }
        Ok(Err(e)) => {
            tracing::info!(%e, %thread_id, "title generation failed; keeping fallback");
        }
        Err(_) => {
            tracing::info!(%thread_id, "title generation timed out; keeping fallback");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream};
    use std::time::Duration;
    use yi_agent_core::{
        AgentConfig, Provider, ProviderError, ProviderEvent, ProviderRequest, StopReason,
    };

    struct DelayedTitleProvider {
        delay: Duration,
        reply: String,
    }

    #[async_trait]
    impl Provider for DelayedTitleProvider {
        async fn call_stream(
            &self,
            _req: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            tokio::time::sleep(self.delay).await;
            let reply = self.reply.clone();
            Ok(Box::pin(stream::iter(vec![
                ProviderEvent::TextDelta(reply),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ])))
        }
    }

    fn setup_store(
        thread_id: &str,
        prompt: &str,
    ) -> (
        tempfile::TempDir,
        Arc<crate::thread_store::ThreadStore>,
        String,
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(crate::thread_store::ThreadStore::new(dir.path()));
        let now = crate::thread_store::now_millis();
        let meta = crate::thread_store::ThreadMeta {
            thread_id: thread_id.to_string(),
            cwd: dir.path().to_string_lossy().into_owned(),
            model: "test-model".to_string(),
            created_at: now,
            updated_at: now,
            title: None,
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: vec![],
            role: None,
            sandbox_baseline: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
        };
        store.create(&meta).expect("create meta");
        assert!(store.touch(thread_id, Some(prompt)).expect("touch"));
        let fallback = crate::thread_store::title_from(prompt);
        (dir, store, fallback)
    }

    #[test]
    fn title_timeout_allows_normal_cloud_model_latency() {
        assert_eq!(TITLE_TIMEOUT, Duration::from_secs(30));
    }

    #[tokio::test]
    async fn slow_response_within_timeout_updates_title_and_broadcasts() {
        let (_dir, store, fallback) = setup_store("t-slow-ok", "对话时间线的磁力条部分有bug");
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let mut rx = hub.register_reliable(crate::broadcast::ClientId::local());
        let provider: Arc<dyn Provider> = Arc::new(DelayedTitleProvider {
            delay: Duration::from_millis(40),
            reply: "对话时间线磁力条点击Bug".into(),
        });

        generate_title_for_first_input_with_timeout(
            "t-slow-ok".into(),
            "对话时间线的磁力条部分有bug".into(),
            fallback,
            provider,
            AgentConfig::default(),
            None,
            Arc::clone(&store),
            Arc::clone(&hub),
            Duration::from_millis(300),
        )
        .await;

        let meta = store.read_meta("t-slow-ok").expect("read").expect("meta");
        assert_eq!(meta.title.as_deref(), Some("对话时间线磁力条点击Bug"));

        let frame = rx.try_recv().expect("expected TitleChanged notification");
        assert_eq!(frame["method"], "thread/titleChanged");
        assert_eq!(frame["params"]["thread_id"], "t-slow-ok");
        assert_eq!(frame["params"]["title"], "对话时间线磁力条点击Bug");
    }

    #[tokio::test]
    async fn response_exceeding_timeout_keeps_fallback_without_broadcast() {
        let (_dir, store, fallback) = setup_store("t-timeout", "对话时间线的磁力条部分有bug");
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let mut rx = hub.register_reliable(crate::broadcast::ClientId::local());
        let provider: Arc<dyn Provider> = Arc::new(DelayedTitleProvider {
            delay: Duration::from_millis(200),
            reply: "不会落盘的迟到标题".into(),
        });

        generate_title_for_first_input_with_timeout(
            "t-timeout".into(),
            "对话时间线的磁力条部分有bug".into(),
            fallback.clone(),
            provider,
            AgentConfig::default(),
            None,
            Arc::clone(&store),
            Arc::clone(&hub),
            Duration::from_millis(30),
        )
        .await;

        let meta = store.read_meta("t-timeout").expect("read").expect("meta");
        assert_eq!(meta.title.as_deref(), Some(fallback.as_str()));
        assert!(
            rx.try_recv().is_err(),
            "timeout must not broadcast TitleChanged"
        );
    }

    fn sample_entry(name: &str, model: &str) -> yi_agent_runtime::models::ModelEntry {
        yi_agent_runtime::models::ModelEntry {
            name: name.to_string(),
            provider: yi_agent_runtime::models::ModelProvider::Openai,
            api_url: format!("https://{name}.example/v1"),
            model: model.to_string(),
            api_key: format!("sk-{name}"),
            api_style: Some("chat".to_string()),
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            max_tokens: None,
            limits: None,
        }
    }

    #[test]
    fn resolve_title_model_config_uses_global_subagent_model_when_present() {
        let mut base = crate::test_support::test_config();
        base.model = "session-heavy".to_string();
        base.model_injected = true;
        let catalog = yi_agent_runtime::models::ModelCatalog {
            models: vec![
                sample_entry("main", "heavy-model"),
                sample_entry("sub-fast", "fast-mini"),
            ],
            default_model: Some("main".into()),
            subagent_model: Some("sub-fast".into()),
            subagent_role_models: std::collections::BTreeMap::from([(
                yi_agent_core::subagent::SubagentRole::Explore,
                "main".into(),
            )]),
        };

        let (effective, hit) =
            resolve_title_model_config(&base, &catalog).expect("must hit subagent_model");
        assert_eq!(hit, "sub-fast");
        assert_eq!(effective.model, "fast-mini");
        assert_eq!(effective.provider, "openai");
        assert_eq!(effective.api_url, "https://sub-fast.example/v1");
        assert_eq!(effective.api_key, "sk-sub-fast");
    }

    #[test]
    fn resolve_title_model_config_returns_none_when_unset_or_dangling() {
        let base = crate::test_support::test_config();
        let unset = yi_agent_runtime::models::ModelCatalog {
            models: vec![sample_entry("main", "heavy-model")],
            default_model: Some("main".into()),
            subagent_model: None,
            subagent_role_models: Default::default(),
        };
        assert!(resolve_title_model_config(&base, &unset).is_none());

        let dangling = yi_agent_runtime::models::ModelCatalog {
            models: vec![sample_entry("main", "heavy-model")],
            default_model: Some("main".into()),
            subagent_model: Some("deleted-sub".into()),
            subagent_role_models: Default::default(),
        };
        assert!(resolve_title_model_config(&base, &dangling).is_none());
    }

    #[test]
    fn resolve_title_provider_falls_back_when_source_missing_or_unset_or_unbuildable() {
        let fallback_provider: Arc<dyn Provider> = Arc::new(DelayedTitleProvider {
            delay: Duration::from_millis(1),
            reply: "fallback".into(),
        });
        let fallback_cfg = AgentConfig {
            model: "session-model".into(),
            ..AgentConfig::default()
        };

        // 1. source = None
        let (_p, cfg) = resolve_title_provider_and_config(
            None,
            Arc::clone(&fallback_provider),
            fallback_cfg.clone(),
        );
        assert_eq!(cfg.model, "session-model");

        // 2. source points to empty catalog (subagent_model = None)
        let dir = tempfile::tempdir().expect("tempdir");
        let models_path = dir.path().join("models.json");
        let source = TitleModelSource::new(models_path.clone(), crate::test_support::test_config());
        let (_p, cfg) = resolve_title_provider_and_config(
            Some(&source),
            Arc::clone(&fallback_provider),
            fallback_cfg.clone(),
        );
        assert_eq!(cfg.model, "session-model");

        // 3. subagent_model points to an entry whose model string is blank: the loader
        //    filters blank-model entries so the catalog loads empty → unset → fallback
        //    (not the build_provider Err branch).
        let bad_catalog = yi_agent_runtime::models::ModelCatalog {
            models: vec![sample_entry("bad-sub", "   ")],
            default_model: None,
            subagent_model: Some("bad-sub".into()),
            subagent_role_models: Default::default(),
        };
        yi_agent_runtime::models::save_catalog_to(&models_path, &bad_catalog).unwrap();
        let (_p, cfg) = resolve_title_provider_and_config(
            Some(&source),
            Arc::clone(&fallback_provider),
            fallback_cfg,
        );
        assert_eq!(cfg.model, "session-model");
    }
}
