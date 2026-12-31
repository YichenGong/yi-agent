# WebSearch Hot-Reload Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `WebSearchTool` hot-read `websearch.json` on every `call()` so saving an API key (or updating endpoint/count/freshness/enabled) in Settings takes effect immediately in already-open sessions without starting a new thread or restarting the app.

**Architecture:** Extract a shared `reqwest::Client` builder and `BochaSearchProvider::with_client` constructor in `bocha.rs`, refactor `WebSearchTool` in `search.rs` to support both `Static` (existing mock/test injection) and `LiveConfig` (hot-reading `websearch.json` per call while reusing the HTTP client), and switch `register_web_search_from` in `lib.rs` to register `WebSearchTool::from_config_path`.

**Tech Stack:** Rust (`yi-agent-tools` crate), `reqwest`, `serde_json`, `async_trait`, `wiremock`, `tempfile`, `cargo nextest`, `just`.

## Global Constraints

- Follow repository worktree and CI rules: never commit directly to `main`; run `cargo fmt --all`, `just ci-fast` before task commits, and `just ci` before merging.
- Preserve existing public signatures: `WebSearchTool::new`, `WebSearchTool::with_default_count`, `BochaSearchProvider::new`, `BochaSearchProvider::with_options`, `BochaSearchProvider::with_base_url`, and `register_web_search_from`.
- Preserve existing startup contract: when `websearch.json` has `enabled: false` at registration time, `register_web_search_from` still skips registering `web_search`.
- Do not change `websearch.json` wire schema, RPC payloads, or `UnconfiguredProvider` error text (`"web search is not configured: set an API key in Settings > 网页搜索"`).
- All mock HTTP tests must use `.no_proxy()` on the test `reqwest::Client` so local `wiremock::MockServer` requests never flake behind host proxy environment variables.

---

### Task 1: Add `build_default_client` and `BochaSearchProvider::with_client`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/web/bocha.rs:17-43`

**Interfaces:**
- Consumes: `crate::web::config::{DEFAULT_BOCHA_BASE_URL, Freshness}`
- Produces:
  - `pub(crate) fn build_default_client() -> reqwest::Client`
  - `pub fn BochaSearchProvider::with_client(client: reqwest::Client, api_key: String, base_url: String, freshness: Freshness) -> Self`

- [ ] **Step 1: Write the failing unit test in `bocha.rs`**

Add a test inside `mod tests` at the bottom of `yi-agent-rs/crates/yi-agent-tools/src/web/bocha.rs`:

```rust
    #[tokio::test]
    async fn with_client_reuses_injected_client_for_search() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/web-search"))
            .and(header("authorization", "Bearer shared-client-key"))
            .and(body_json(serde_json::json!({
                "query": "rust",
                "summary": true,
                "count": 4,
                "freshness": "oneDay",
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_string(sample_response()),
            )
            .mount(&server)
            .await;

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .no_proxy()
            .build()
            .unwrap();
        let provider = BochaSearchProvider::with_client(
            client,
            "shared-client-key".to_string(),
            server.uri(),
            Freshness::OneDay,
        );
        let results = provider.search("rust", 4).await.unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "Result One");
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-tools -E 'test(with_client_reuses_injected_client_for_search)'
```
Expected: FAIL to compile (`no function or associated item named with_client found for struct BochaSearchProvider`).

- [ ] **Step 3: Implement `build_default_client` and `BochaSearchProvider::with_client`**

In `yi-agent-rs/crates/yi-agent-tools/src/web/bocha.rs`, add `build_default_client` and update `impl BochaSearchProvider`:

```rust
pub(crate) fn build_default_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .expect("failed to build reqwest client")
}

impl BochaSearchProvider {
    pub fn new(api_key: String) -> Self {
        Self::with_options(
            api_key,
            DEFAULT_BOCHA_BASE_URL.to_string(),
            Freshness::NoLimit,
        )
    }

    /// 带完整参数的构造：设置页可改端点与时效，这两个曾经是硬编码。
    pub fn with_options(api_key: String, base_url: String, freshness: Freshness) -> Self {
        Self::with_client(build_default_client(), api_key, base_url, freshness)
    }

    /// 允许调用方（如热读 `WebSearchTool`）复用同一个 `reqwest::Client` 连接池。
    pub fn with_client(
        client: reqwest::Client,
        api_key: String,
        base_url: String,
        freshness: Freshness,
    ) -> Self {
        Self {
            client,
            api_key,
            base_url,
            freshness,
        }
    }

    pub fn with_base_url(api_key: String, base_url: String) -> Self {
        Self::with_options(api_key, base_url, Freshness::NoLimit)
    }
```

- [ ] **Step 4: Run tests to verify they pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-tools -E 'test(bocha)'
```
Expected: PASS (all `bocha` tests including `with_client_reuses_injected_client_for_search`).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/web/bocha.rs
git commit -m "refactor(tools): allow BochaSearchProvider to reuse a shared HTTP client"
```

---

### Task 2: Add `LiveConfig` hot-reload mode to `WebSearchTool`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/web/search.rs:1-208`

**Interfaces:**
- Consumes:
  - `crate::web::bocha::{BochaSearchProvider, build_default_client}`
  - `crate::web::config::load_websearch_config_from`
  - `crate::web::unconfigured::UnconfiguredProvider`
- Produces:
  - `pub fn WebSearchTool::from_config_path(path: std::path::PathBuf) -> Self`
  - `#[cfg(test)] pub(crate) fn WebSearchTool::from_config_path_with_client(path: std::path::PathBuf, client: reqwest::Client) -> Self`
  - Preserved: `WebSearchTool::new`, `WebSearchTool::with_default_count`

- [ ] **Step 1: Write the failing hot-reload tests in `search.rs`**

Add these tests inside `mod tests` in `yi-agent-rs/crates/yi-agent-tools/src/web/search.rs`:

```rust
    fn no_proxy_client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .no_proxy()
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn live_config_picks_up_saved_api_key_without_recreating_tool() {
        use wiremock::matchers::{body_json, header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let dir = tempfile::TempDir::new().unwrap();
        let cfg_path = dir.path().join("websearch.json");
        let tool = WebSearchTool::from_config_path_with_client(cfg_path.clone(), no_proxy_client());

        // 1) 初始无文件：返回明确未配置提示。
        let before = tool.call(serde_json::json!({"query": "rust"})).await;
        assert!(before.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &before.content[0] {
            assert!(s.contains("not configured"), "got: {s}");
        } else {
            panic!("expected text block");
        }

        // 2) 落盘保存 API Key 与端点，复用同一个 tool 实例立即生效。
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/web-search"))
            .and(header("authorization", "Bearer key-v1"))
            .and(body_json(serde_json::json!({
                "query": "rust",
                "summary": true,
                "count": 8,
                "freshness": "noLimit",
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "code": 200,
                "data": {
                    "webPages": {
                        "value": [{
                            "name": "Rust Lang",
                            "url": "https://www.rust-lang.org",
                            "snippet": "Systems programming",
                            "summary": "Fast and reliable"
                        }]
                    }
                }
            })))
            .mount(&server)
            .await;

        std::fs::write(
            &cfg_path,
            serde_json::json!({
                "enabled": true,
                "active_engine": "bocha",
                "engines": {
                    "bocha": {
                        "api_key": "key-v1",
                        "base_url": server.uri(),
                        "count": 8,
                        "freshness": "noLimit"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let after = tool.call(serde_json::json!({"query": "rust"})).await;
        assert!(!after.is_error, "expected success, got: {:?}", after.content);
        if let yi_agent_core::ContentBlock::Text(s) = &after.content[0] {
            assert!(s.contains("Rust Lang"), "got: {s}");
            assert!(s.contains("Fast and reliable"), "got: {s}");
        } else {
            panic!("expected text block");
        }
    }

    #[tokio::test]
    async fn live_config_picks_up_key_rotation_count_freshness_and_disable() {
        use wiremock::matchers::{body_json, header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let dir = tempfile::TempDir::new().unwrap();
        let cfg_path = dir.path().join("websearch.json");
        let tool = WebSearchTool::from_config_path_with_client(cfg_path.clone(), no_proxy_client());

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/web-search"))
            .and(header("authorization", "Bearer key-v2"))
            .and(body_json(serde_json::json!({
                "query": "tokio",
                "summary": true,
                "count": 11,
                "freshness": "oneWeek",
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "code": 200,
                "data": { "webPages": { "value": [] } }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 写入新 key / count / freshness。
        std::fs::write(
            &cfg_path,
            serde_json::json!({
                "enabled": true,
                "active_engine": "bocha",
                "engines": {
                    "bocha": {
                        "api_key": "key-v2",
                        "base_url": server.uri(),
                        "count": 11,
                        "freshness": "oneWeek"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let res = tool.call(serde_json::json!({"query": "tokio"})).await;
        assert!(!res.is_error, "expected success, got: {:?}", res.content);

        // 运行期关闭网页搜索：不得再请求 HTTP，直接返回 disabled 错误。
        std::fs::write(
            &cfg_path,
            serde_json::json!({
                "enabled": false,
                "active_engine": "bocha",
                "engines": {
                    "bocha": {
                        "api_key": "key-v2",
                        "base_url": server.uri(),
                        "count": 11,
                        "freshness": "oneWeek"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let disabled = tool.call(serde_json::json!({"query": "tokio"})).await;
        assert!(disabled.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &disabled.content[0] {
            assert!(s.contains("disabled"), "got: {s}");
        } else {
            panic!("expected text block");
        }
    }

    #[tokio::test]
    async fn live_config_corrupt_json_falls_back_to_not_configured() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg_path = dir.path().join("websearch.json");
        std::fs::write(&cfg_path, "{ invalid json ").unwrap();

        let tool = WebSearchTool::from_config_path_with_client(cfg_path, no_proxy_client());
        let out = tool.call(serde_json::json!({"query": "x"})).await;
        assert!(out.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &out.content[0] {
            assert!(s.contains("not configured"), "got: {s}");
        } else {
            panic!("expected text block");
        }
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-tools -E 'test(live_config_)'
```
Expected: FAIL to compile (`no function or associated item named from_config_path_with_client found for struct WebSearchTool`).

- [ ] **Step 3: Implement `SearchSource` and hot-reload in `WebSearchTool`**

Update `yi-agent-rs/crates/yi-agent-tools/src/web/search.rs`:

```rust
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use yi_agent_core::{Tool, ToolMetadata, ToolResult, ToolSource};

use crate::error::ToolsError;
use crate::web::bocha::{BochaSearchProvider, build_default_client};
use crate::web::config::load_websearch_config_from;
use crate::web::provider::{SearchResult, WebSearchProvider};
use crate::web::unconfigured::UnconfiguredProvider;

const DEFAULT_COUNT: usize = 25;

enum SearchSource {
    /// 静态注入：保留给单测 mock 与显式传入固定 provider 的调用方。
    Static {
        engine: Arc<dyn WebSearchProvider>,
        default_count: usize,
    },
    /// 文件热读：每次搜索前读取 `websearch.json`，保存即生效，同时复用 HTTP 连接池。
    LiveConfig {
        path: PathBuf,
        client: reqwest::Client,
    },
}

pub struct WebSearchTool {
    source: SearchSource,
}

impl WebSearchTool {
    pub fn new(engine: Arc<dyn WebSearchProvider>) -> Self {
        Self::with_default_count(engine, DEFAULT_COUNT)
    }

    pub fn with_default_count(engine: Arc<dyn WebSearchProvider>, default_count: usize) -> Self {
        Self {
            source: SearchSource::Static {
                engine,
                default_count: default_count.clamp(1, 50),
            },
        }
    }

    /// 按配置文件路径构造热读搜索工具：每次 `call()` 实时加载 `websearch.json`。
    pub fn from_config_path(path: PathBuf) -> Self {
        Self {
            source: SearchSource::LiveConfig {
                path,
                client: build_default_client(),
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn from_config_path_with_client(path: PathBuf, client: reqwest::Client) -> Self {
        Self {
            source: SearchSource::LiveConfig { path, client },
        }
    }

    fn resolve_provider(
        &self,
        explicit_count: Option<usize>,
    ) -> Result<(Arc<dyn WebSearchProvider>, usize), ToolsError> {
        match &self.source {
            SearchSource::Static {
                engine,
                default_count,
            } => Ok((Arc::clone(engine), explicit_count.unwrap_or(*default_count))),
            SearchSource::LiveConfig { path, client } => {
                let cfg = load_websearch_config_from(path);
                if !cfg.enabled {
                    return Err(ToolsError::SearchEngine(
                        "web search is disabled in Settings > 网页搜索".to_string(),
                    ));
                }
                let engine_cfg = &cfg.bocha;
                let count = explicit_count.unwrap_or_else(|| engine_cfg.clamped_count());
                let provider: Arc<dyn WebSearchProvider> = match engine_cfg.resolved_api_key() {
                    Some(key) => Arc::new(BochaSearchProvider::with_client(
                        client.clone(),
                        key,
                        engine_cfg.resolved_base_url(),
                        engine_cfg.freshness,
                    )),
                    None => Arc::new(UnconfiguredProvider),
                };
                Ok((provider, count))
            }
        }
    }
}
```

And update `Tool::call` in `yi-agent-rs/crates/yi-agent-tools/src/web/search.rs`:

```rust
    async fn call(&self, args: Value) -> ToolResult {
        let args: SearchArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolsError::ArgsParse(e).into(),
        };

        let (provider, count) = match self.resolve_provider(args.count) {
            Ok(resolved) => resolved,
            Err(e) => {
                tracing::warn!(tool = "web_search", error = %e, "search rejected");
                return e.into();
            }
        };

        tracing::info!(tool = "web_search", query = %args.query, count, "search start");

        match provider.search(&args.query, count).await {
            Ok(results) => {
                tracing::info!(
                    tool = "web_search",
                    result_count = results.len(),
                    "search done"
                );
                if results.is_empty() {
                    ToolResult::text("no results")
                } else {
                    let formatted = format_results(&results);
                    ToolResult::text(formatted)
                }
            }
            Err(e) => {
                tracing::warn!(tool = "web_search", error = %e, "search failed");
                e.into()
            }
        }
    }
```

- [ ] **Step 4: Run tests to verify they pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-tools -E 'test(search)'
```
Expected: PASS (all existing `search` tests + 3 new `live_config_*` tests).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/web/search.rs
git commit -m "feat(tools): hot-reload websearch.json on each WebSearchTool call"
```

---

### Task 3: Wire `register_web_search_from` to `WebSearchTool::from_config_path` and verify end-to-end

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/lib.rs:221-246` and `tests` around lines 296-356

**Interfaces:**
- Consumes: `WebSearchTool::from_config_path(path: PathBuf) -> Self`
- Produces: `pub fn register_web_search_from(registry: &mut ToolRegistry, path: &Path)` (unchanged signature, now registers hot-reloading tool)

- [ ] **Step 1: Write the failing registration hot-reload test in `lib.rs`**

Add this test right after `a_configured_key_registers_the_bocha_provider` in `yi-agent-rs/crates/yi-agent-tools/src/lib.rs`:

```rust
    /// 先在未配置 key 时注册工具，再落盘写入 key：同一个已注册工具实例必须立刻生效，
    /// 无需重新装配会话。
    #[tokio::test]
    async fn registered_web_search_tool_hot_reloads_after_saving_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = dir.path().join("websearch.json");
        std::fs::write(
            &cfg,
            r#"{"enabled":true,"engines":{"bocha":{"api_key":""}}}"#,
        )
        .unwrap();

        let mut registry = yi_agent_core::ToolRegistry::new();
        register_web_search_from(&mut registry, &cfg);
        let tool = registry.get("web_search").expect("registered");

        // 首次调用尚未配置 key。
        let before = tool.call(serde_json::json!({"query": "x"})).await;
        assert!(before.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &before.content[0] {
            assert!(s.contains("not configured"), "got: {s}");
        } else {
            panic!("expected text block");
        }

        // 落盘写入 key 与不可达端点；复用同一个 tool 应直接命中 HTTP 层而非「未配置」。
        std::fs::write(
            &cfg,
            r#"{"enabled":true,"engines":{"bocha":{"api_key":"k","base_url":"http://127.0.0.1:1","count":9}}}"#,
        )
        .unwrap();
        let after = tool.call(serde_json::json!({"query": "x"})).await;
        assert!(after.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &after.content[0] {
            assert!(
                !s.contains("not configured"),
                "should hot-reload and hit HTTP: {s}"
            );
        } else {
            panic!("expected text block");
        }
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-tools -E 'test(registered_web_search_tool_hot_reloads_after_saving_key)'
```
Expected: FAIL (`should hot-reload and hit HTTP: ... not configured ...`).

- [ ] **Step 3: Update `register_web_search_from` in `lib.rs`**

Replace `register_web_search_from` in `yi-agent-rs/crates/yi-agent-tools/src/lib.rs:221-246`:

```rust
/// 按配置注册网页搜索工具。
///
/// - 启动时 `enabled == false`：用户明确关掉了，不注册。
/// - 启动时 `enabled == true`（含首次无文件或尚未配 key）：注册热读配置的
///   `WebSearchTool::from_config_path`，每次调用实时读取 `websearch.json`，
///   在设置页保存 API Key 后当前会话立即生效。
pub fn register_web_search_from(registry: &mut ToolRegistry, path: &Path) {
    let cfg = web::config::load_websearch_config_from(path);
    if !cfg.enabled {
        return;
    }
    registry.register(Arc::new(WebSearchTool::from_config_path(
        path.to_path_buf(),
    )));
}
```

- [ ] **Step 4: Run full crate tests and CI gates**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all
just test-crate yi-agent-tools
just ci-fast
```
Expected: All tests in `yi-agent-tools` pass and `just ci-fast` is green.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/lib.rs
git commit -m "fix(tools): register hot-reloading WebSearchTool so saved API keys apply immediately"
```

---

### Task 4: Final Verification Before Merge

**Files:**
- Verify: workspace formatting, lint, and full CI suite.

- [ ] **Step 1: Run full local CI in the worktree**

Run (from `yi-agent-rs/`):
```bash
just ci
```
Expected: Exit 0, all gates green.
