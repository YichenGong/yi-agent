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

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    count: Option<usize>,
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str {
        "web_search"
    }

    fn description(&self) -> &str {
        "Search the web using a search engine. Returns titles, URLs, and snippets."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Search query" },
                "count": { "type": "integer", "description": "Max results, default 25" }
            },
            "required": ["query"]
        })
    }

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

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Builtin,
            requires_confirmation: false,
            read_only: true,
            version: None,
        }
    }
}

fn format_results(results: &[SearchResult]) -> String {
    results
        .iter()
        .enumerate()
        .map(|(i, r)| format!("{}. {}\n   {}\n   {}", i + 1, r.title, r.url, r.snippet))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockProvider {
        results: Vec<SearchResult>,
        last_count: std::sync::Mutex<Option<usize>>,
    }

    #[async_trait]
    impl WebSearchProvider for MockProvider {
        async fn search(
            &self,
            _query: &str,
            count: usize,
        ) -> Result<Vec<SearchResult>, ToolsError> {
            *self.last_count.lock().unwrap() = Some(count);
            Ok(self.results.clone())
        }
    }

    fn make_tool(results: Vec<SearchResult>) -> (WebSearchTool, std::sync::Arc<MockProvider>) {
        let provider = std::sync::Arc::new(MockProvider {
            results,
            last_count: std::sync::Mutex::new(None),
        });
        let tool = WebSearchTool::new(provider.clone());
        (tool, provider)
    }

    #[tokio::test]
    async fn search_returns_results() {
        let results = vec![
            SearchResult {
                title: "Title One".to_string(),
                url: "https://example.com/1".to_string(),
                snippet: "Snippet one".to_string(),
            },
            SearchResult {
                title: "Title Two".to_string(),
                url: "https://example.com/2".to_string(),
                snippet: "Snippet two".to_string(),
            },
        ];
        let (tool, _provider) = make_tool(results);
        let result = tool.call(serde_json::json!({"query": "test"})).await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("1. Title One"));
            assert!(s.contains("https://example.com/1"));
            assert!(s.contains("Snippet one"));
            assert!(s.contains("2. Title Two"));
        } else {
            panic!("expected text block");
        }
    }

    #[tokio::test]
    async fn search_no_results() {
        let (tool, _provider) = make_tool(vec![]);
        let result = tool.call(serde_json::json!({"query": "nothing"})).await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert_eq!(s, "no results");
        } else {
            panic!("expected text block");
        }
    }

    #[tokio::test]
    async fn a_configured_default_count_replaces_the_hardcoded_25() {
        let provider = std::sync::Arc::new(MockProvider {
            results: vec![],
            last_count: std::sync::Mutex::new(None),
        });
        let tool = WebSearchTool::with_default_count(provider.clone(), 7);
        tool.call(serde_json::json!({"query": "test"})).await;
        assert_eq!(*provider.last_count.lock().unwrap(), Some(7));
    }

    #[tokio::test]
    async fn an_explicit_count_still_wins_over_the_default() {
        let provider = std::sync::Arc::new(MockProvider {
            results: vec![],
            last_count: std::sync::Mutex::new(None),
        });
        let tool = WebSearchTool::with_default_count(provider.clone(), 7);
        tool.call(serde_json::json!({"query": "test", "count": 3}))
            .await;
        assert_eq!(*provider.last_count.lock().unwrap(), Some(3));
    }

    #[tokio::test]
    async fn search_uses_default_count() {
        let (tool, provider) = make_tool(vec![]);
        tool.call(serde_json::json!({"query": "test"})).await;
        let captured = provider.last_count.lock().unwrap();
        assert_eq!(*captured, Some(25), "default count should be 25");
    }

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
        assert!(
            !after.is_error,
            "expected success, got: {:?}",
            after.content
        );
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

        // 初始配置：k1 / count=5 / noLimit —— 同一个 tool 实例先成功一次。
        Mock::given(method("POST"))
            .and(path("/web-search"))
            .and(header("authorization", "Bearer key-v1"))
            .and(body_json(serde_json::json!({
                "query": "rust",
                "summary": true,
                "count": 5,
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
            .expect(1)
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
                        "count": 5,
                        "freshness": "noLimit"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let first = tool.call(serde_json::json!({"query": "rust"})).await;
        assert!(
            !first.is_error,
            "expected success, got: {:?}",
            first.content
        );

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

        // 关掉后不得有第三次请求；两次 expect(1) 的 mock 也钉住了这一点。
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            2,
            "the disabled call must not hit the network"
        );
    }

    #[tokio::test]
    async fn live_config_clearing_the_key_stops_hitting_the_network() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let dir = tempfile::TempDir::new().unwrap();
        let cfg_path = dir.path().join("websearch.json");
        let tool = WebSearchTool::from_config_path_with_client(cfg_path.clone(), no_proxy_client());

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/web-search"))
            .and(header("authorization", "Bearer key-v1"))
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
            .expect(1)
            .mount(&server)
            .await;

        std::fs::write(
            &cfg_path,
            serde_json::json!({
                "enabled": true,
                "active_engine": "bocha",
                "engines": { "bocha": { "api_key": "key-v1", "base_url": server.uri() } }
            })
            .to_string(),
        )
        .unwrap();
        let ok = tool.call(serde_json::json!({"query": "rust"})).await;
        assert!(!ok.is_error, "expected success, got: {:?}", ok.content);

        // 运行期清空 key：回到「未配置」，且不得再发 HTTP 请求。
        std::fs::write(
            &cfg_path,
            serde_json::json!({
                "enabled": true,
                "active_engine": "bocha",
                "engines": { "bocha": { "api_key": "", "base_url": server.uri() } }
            })
            .to_string(),
        )
        .unwrap();
        let cleared = tool.call(serde_json::json!({"query": "rust"})).await;
        assert!(cleared.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &cleared.content[0] {
            assert!(s.contains("not configured"), "got: {s}");
        } else {
            panic!("expected text block");
        }
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "a cleared key must not hit the network"
        );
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
}
