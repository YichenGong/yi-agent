# Title Generation Default Global Subagent Model Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Route first-turn LLM title-generation requests through the global default subagent model (`subagent_model` in `models.json`) when configured, falling back safely to the current session's `(provider, config)` when unset, dangling, or unbuildable.

**Architecture:** Introduce a lightweight `TitleModelSource { models_path, base_cfg }` carried on `DriverServices` (populated by `start_thread_core` and `driver_resume`, `None` in bare driver tests). Inside the spawned `generate_title_for_first_input` task, read the latest `models.json` via `load_catalog_from`, resolve `catalog.subagent_model` via a pure `resolve_title_model_config` helper, and construct the provider/config via `build_provider` + `build_agent_config(&effective, None)`, falling back to the session's `(provider, config)` whenever `subagent_model` is absent, dangling, or fails to construct.

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-runtime`, `yi-agent-core`, `tokio`, `serde_json`), `cargo nextest`, `just ci-fast` / `just ci`.

## Global Constraints

- Do not add a new `title_model` config field, RPC method, or UI setting; reuse `ModelCatalog::subagent_model`.
- Do not consult `subagent_role_models`; only use the global default `subagent_model`.
- Do not modify `yi-agent-core::title::generate_title` prompt, `TITLE_MAX_TOKENS`, `disable_thinking`, or `TITLE_TIMEOUT` (30s).
- Do not retry against the session's main model when a `subagent_model` HTTP/LLM request fails or times out; keep the fallback truncated title silently as before.
- Do not change manual `thread/rename`, CAS precedence (`set_title_if_unchanged`), lead-thread skip, empty/image-only skip, or CES Demo deferred-title timing.
- Run `cargo fmt --all` and `just ci-fast` in `yi-agent-rs/` before committing.

---

### Task 1: Add `TitleModelSource` and pure/runtime title-model resolution in `server/turn/title.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs:1-250`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/mod.rs:34`

**Interfaces:**
- Consumes: `yi_agent_runtime::config::RuntimeConfig`, `yi_agent_runtime::models::{ModelCatalog, load_catalog_from, resolve_effective}`, `yi_agent_runtime::bootstrap::{build_provider, build_agent_config}`.
- Produces:
  - `pub(crate) struct TitleModelSource { pub(crate) models_path: std::path::PathBuf, pub(crate) base_cfg: yi_agent_runtime::config::RuntimeConfig }` with `pub(crate) fn new(models_path: impl Into<std::path::PathBuf>, base_cfg: yi_agent_runtime::config::RuntimeConfig) -> Self`
  - `pub(crate) fn resolve_title_model_config(base_cfg: &RuntimeConfig, catalog: &ModelCatalog) -> Option<(RuntimeConfig, String)>`
  - Updated `pub(crate) async fn generate_title_for_first_input(..., title_model_source: Option<TitleModelSource>)`

- [ ] **Step 1: Add failing unit tests for `resolve_title_model_config` and fallback behavior in `server/turn/title.rs`**

Append the following unit tests inside `#[cfg(test)] mod tests` in `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs`:

```rust
    fn sample_entry(name: &str, model: &str) -> yi_agent_runtime::models::ModelEntry {
        yi_agent_runtime::models::ModelEntry {
            name: name.to_string(),
            provider: yi_agent_runtime::models::ModelProvider::Openai,
            api_url: format!("https://{name}.example/v1"),
            model: model.to_string(),
            api_key: format!("sk-{name}"),
            api_style: Some(yi_agent_core::ApiStyle::ChatCompletions),
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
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
        let mut fallback_cfg = AgentConfig::default();
        fallback_cfg.model = "session-model".into();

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

        // 3. subagent_model points to an entry whose model string is blank (build_provider fails)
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
```

- [ ] **Step 2: Run the new unit tests to verify they fail (red)**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(resolve_title_model_config) | test(resolve_title_provider_falls_back)'
```
Expected: FAIL to compile (`TitleModelSource`, `resolve_title_model_config`, `resolve_title_provider_and_config` not found).

- [ ] **Step 3: Implement `TitleModelSource`, `resolve_title_model_config`, and `resolve_title_provider_and_config` in `server/turn/title.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs`, add `TitleModelSource`, `resolve_title_model_config`, and `resolve_title_provider_and_config`, and update `generate_title_for_first_input` and `generate_title_for_first_input_with_timeout` to accept `title_model_source: Option<TitleModelSource>`:

```rust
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
```

2. Update `generate_title_for_first_input` and `generate_title_for_first_input_with_timeout`:

```rust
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
    // ... existing match generated { ... } unchanged ...
```

3. Update the two existing calls to `generate_title_for_first_input_with_timeout` in `server/turn/title.rs` tests to pass `None` for `title_model_source`.
4. Re-export `TitleModelSource` from `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/mod.rs`:
```rust
pub(crate) use title::{TitleModelSource, generate_title_for_first_input};
```

Note: `turn_driver.rs` won't compile until Task 2 threads `title_model_source` into `DriverServices` and `turn_driver.rs`. If you want Task 1 to compile independently before committing, combine Task 1 and Task 2's call-site wiring or proceed directly to Task 2 before running `nextest` — see Task 2 below.

---

### Task 2: Thread `title_model_source` through `DriverServices`, `turn_driver`, `start_thread_core`, and `driver_resume`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:56-112,435-450,763-785,1666-1680,1753-1766`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs:406-436`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs:365-395`
- Modify (bare test `DriverServices` literals — add `title_model_source: None,`):
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs` (2 sites: lines ~231, ~328)
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` (11 sites: lines ~601, ~1475, ~1624, ~1942, ~2066, ~2881, ~5194, ~5787, ~6229, ~6581, ~7351)
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs` (3 sites: lines ~638, ~2881, ~3116)
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs` (1 site: line ~3419)

**Interfaces:**
- Consumes: `crate::server::turn::TitleModelSource`, `generate_title_for_first_input`.
- Produces: `DriverServices.title_model_source: Option<crate::server::turn::TitleModelSource>` wired into both immediate and CES-Demo deferred title spawns.

- [ ] **Step 1: Add `title_model_source` field to `DriverServices` and pass it in `turn_driver.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` inside `pub(crate) struct DriverServices`:
```rust
    /// 后台标题生成解析全局默认 `subagent_model` 所需的路径与基线配置；
    /// `None` = 裸测试 driver，直接复用当前会话的 `provider` / `config`。
    pub(crate) title_model_source: Option<crate::server::turn::TitleModelSource>,
```

2. Bind `title_model_source` in both `let DriverServices { ... }` destructurings at lines ~435 (`prepare_turn`) and ~1666 (`finish_turn`), and pass `title_model_source.clone()` to both `tokio::spawn(generate_title_for_first_input(...))` calls (lines ~771 and ~1756):
```rust
tokio::spawn(generate_title_for_first_input(
    thread_id.clone(),
    user_prompt.clone(),
    fallback,
    Arc::clone(provider),
    config.clone(),
    title_model_source.clone(),
    Arc::clone(store),
    Arc::clone(hub),
));
```

- [ ] **Step 2: Populate `title_model_source` in `start_thread_core` and `driver_resume`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs` inside `services: DriverServices { ... }`:
```rust
            title_model_source: Some(crate::server::turn::TitleModelSource::new(
                models_path,
                cfg.clone(),
            )),
```

2. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs` inside `services: DriverServices { ... }`:
```rust
                title_model_source: Some(crate::server::turn::TitleModelSource::new(
                    self.models_path,
                    self.cfg.clone(),
                )),
```

- [ ] **Step 3: Add `title_model_source: None,` to the 17 bare `DriverServices { ... }` test literals**

Update every bare `DriverServices { ... }` construction in:
- `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`

- [ ] **Step 4: Run unit tests and existing title test suite to verify green**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(resolve_title_model_config) | test(resolve_title_provider_falls_back) | test(title)'
```
Expected: All new unit tests and all existing `title` tests PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/turn/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs
git commit -m "feat(app-server): default title generation to global subagent_model"
```

---

### Task 3: Add end-to-end `Harness` integration test verifying `subagent_model` routing and hot-reload fallback

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/title.rs`

**Interfaces:**
- Consumes: `Harness::with_config`, JSON-RPC `model/upsert`, `model/setSubagent`, `thread/start`, `turn/start`, `ThreadStore`, local `tokio::net::TcpListener`.
- Produces: End-to-end integration test `first_turn_title_uses_global_subagent_model_and_falls_back_when_cleared`.

- [ ] **Step 1: Add the end-to-end integration test in `server/tests/title.rs`**

Append to `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/title.rs`:

```rust
/// 启动一个一次性（可多连接）本地 OpenAI Chat Completions SSE 桩服务：
/// 记录每次请求的原始 HTTP 请求体并返回固定标题文本。
async fn spawn_mock_openai_title_server(
    reply_title: &'static str,
) -> (
    String,
    Arc<std::sync::Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let bodies_bg = Arc::clone(&bodies);

    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let bodies = Arc::clone(&bodies_bg);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut content_length: Option<usize> = None;
                let mut header_end: Option<usize> = None;
                loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&buf[..pos]);
                        for line in headers.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_length = v.trim().parse::<usize>().ok();
                            }
                        }
                    }
                    if let (Some(end), Some(len)) = (header_end, content_length)
                        && buf.len() >= end + len
                    {
                        break;
                    }
                    if header_end.is_some() && content_length.is_none() {
                        break;
                    }
                }
                if let Some(end) = header_end {
                    let body = String::from_utf8_lossy(&buf[end..]).into_owned();
                    bodies.lock().unwrap().push(body);
                }
                let sse = format!(
                    "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{reply_title}\"}}}}]}}\n\n\
                     data: {{\"choices\":[{{\"finish_reason\":\"stop\"}}]}}\n\n\
                     data: [DONE]\n\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    (format!("http://{addr}/v1"), bodies, handle)
}

#[tokio::test(flavor = "multi_thread")]
async fn first_turn_title_uses_global_subagent_model_and_falls_back_when_cleared() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();

    let (subagent_url, captured_bodies, server_handle) =
        spawn_mock_openai_title_server("子代理生成的标题").await;

    let session_title_calls = Arc::new(AtomicUsize::new(0));
    let provider: Arc<dyn yi_agent_core::Provider> = Arc::new(CountingTitleProvider {
        title_calls: Arc::clone(&session_title_calls),
    });

    let mut h = Harness::with_config(
        cfg,
        move |session, cwd, mode, ctx| {
            build_test_agent_with_provider(provider.clone(), session, cwd, mode, ctx)
        },
        PERMISSION_TIMEOUT,
    );
    initialize(&mut h).await;

    // 1. 注册一个轻量 OpenAI 条目并设为全局默认 subagent_model。
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":10,"method":"model/upsert","params":{{"entry":{{"name":"sub-fast","provider":"openai","api_url":"{subagent_url}","model":"sub-fast-model","api_key":"sk-sub","api_style":"chat_completions"}}}}}}"#
    ))
    .await;
    let upsert_resp = read_response(&mut h, 10).await;
    assert!(
        upsert_resp.get("error").is_none(),
        "model/upsert must succeed: {upsert_resp}"
    );

    h.send(r#"{"jsonrpc":"2.0","id":11,"method":"model/setSubagent","params":{"name":"sub-fast"}}"#)
        .await;
    let set_resp = read_response(&mut h, 11).await;
    assert!(
        set_resp.get("error").is_none(),
        "model/setSubagent must succeed: {set_resp}"
    );

    // 2. 新会话首轮对话：标题请求必须发给 sub-fast，会话主 provider 零标题请求。
    h.send(r#"{"jsonrpc":"2.0","id":12,"method":"thread/start","params":{}}"#)
        .await;
    let tid1 = read_thread_start_response(&mut h, 12).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":13,"method":"turn/start","params":{{"threadId":"{tid1}","input":[{{"type":"text","text":"帮我排查登录页白屏问题"}}]}}}}"#
    ))
    .await;

    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    let mut title1 = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(loaded)) = crate::thread_store::ThreadStore::new(dir.path()).load(&tid1)
            && loaded.meta.title.as_deref() == Some("子代理生成的标题")
        {
            title1 = loaded.meta.title;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(title1.as_deref(), Some("子代理生成的标题"));
    assert_eq!(
        session_title_calls.load(Ordering::SeqCst),
        0,
        "session main provider must not receive title requests when subagent_model is configured"
    );
    {
        let bodies = captured_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 1, "subagent endpoint must receive 1 title request");
        assert!(
            bodies[0].contains("sub-fast-model"),
            "title request must target subagent model: {}",
            bodies[0]
        );
        assert!(
            bodies[0].contains("生成一个简短的标题"),
            "title request must carry TITLE_INSTRUCTIONS: {}",
            bodies[0]
        );
    }

    // 3. 清空全局 subagent_model 后，下一个新会话自动回退到会话主 provider（热生效）。
    h.send(r#"{"jsonrpc":"2.0","id":14,"method":"model/setSubagent","params":{"name":null}}"#)
        .await;
    let clear_resp = read_response(&mut h, 14).await;
    assert!(
        clear_resp.get("error").is_none(),
        "clearing subagent_model must succeed: {clear_resp}"
    );

    h.send(r#"{"jsonrpc":"2.0","id":15,"method":"thread/start","params":{}}"#)
        .await;
    let tid2 = read_thread_start_response(&mut h, 15).await;
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":16,"method":"turn/start","params":{{"threadId":"{tid2}","input":[{{"type":"text","text":"回退到当前会话模型生成标题"}}]}}}}"#
    ))
    .await;

    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while session_title_calls.load(Ordering::SeqCst) < 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        session_title_calls.load(Ordering::SeqCst),
        1,
        "clearing subagent_model must immediately fall back to session provider for new threads"
    );
    assert_eq!(
        captured_bodies.lock().unwrap().len(),
        1,
        "cleared subagent endpoint must not receive further title requests"
    );

    server_handle.abort();
    h.shutdown().await;
}
```

- [ ] **Step 2: Run the new integration test and full `title` suite**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(first_turn_title_uses_global_subagent_model) | test(title)'
```
Expected: PASS.

- [ ] **Step 3: Format and run `just ci-fast` (and `just ci` before merging)**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: All checks pass.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/tests/title.rs
git commit -m "test(app-server): verify title generation uses global subagent_model"
```
