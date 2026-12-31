# WebSearch 配置热读（保存即生效）设计文档

## 1. 背景与根因

`yi-agent-tools/src/web/config.rs` 的模块文档原本明确承诺：

> 「选择 JSON 文件而不是环境变量：本文件每次搜索前热读，保存即生效」

但当前实现违背了这一契约：

1. `register_web_search_from(registry, path)`（`yi-agent-rs/crates/yi-agent-tools/src/lib.rs:227-246`）仅在**会话工具装配期**（`thread/start`、冷 `thread/resume` 或子代理 worker 启动）读取一次 `websearch.json`。
2. 若当时尚未配置 API Key，`register_web_search_from` 会构造一个静态的 `Arc::new(UnconfiguredProvider)` 并塞进 `WebSearchTool`。
3. `WebSearchTool`（`yi-agent-rs/crates/yi-agent-tools/src/web/search.rs`）静态持有 `engine: Arc<dyn WebSearchProvider>` 与 `default_count: usize`，每次 `call()` 时**不会**重读 `websearch.json`。
4. `websearch/set` RPC（`yi-agent-rs/crates/yi-agent-app-server/src/rpc/websearch.rs`）仅将新配置原子落盘到 `websearch.json`，不会重建内存中 `state.threads` 已活跃会话的工具集；`thread/resume` 的 `skip_history` 路径也会直接复用内存中的原会话。

**直接后果**：用户先打开或新建一个会话（此时未配 key），再去「设置 > 网页搜索」填入 API Key 并点击「保存」，回到原会话发起搜索时，依然命中静态快照的 `UnconfiguredProvider`，报错 `web search is not configured: set an API key in Settings > 网页搜索`，必须新建会话或重启 App 才能生效。同理，运行期修改 `api_key`、`base_url`、`count`、`freshness` 或关闭 `enabled` 对已有活跃会话均不生效。

## 2. 目标与非目标

### 目标
- **兑现热读契约**：通过 `register_web_search_from` 注册的 `WebSearchTool` 在每次 `call()` 时从 `websearch.json` 热读最新配置，无需新建会话、无需重启 App 或刷新 `state.threads`。
- **覆盖全部配置字段**：运行期修改 `api_key`、`base_url`、`count`、`freshness`、`enabled` 在下一次 `web_search` 调用时立即生效。
- **复用 HTTP 连接池**：热读配置不应在每次搜索时重建 `reqwest::Client`（避免重复初始化 TLS/连接池）。
- **保持既有构造与测试接缝兼容**：`WebSearchTool::new` 与 `WebSearchTool::with_default_count` 保留原签名与行为，不破坏现有单测与外部调用方。

### 非目标
- **不改动**多版本 `yi-agent` 共存问题（如 Tauri 单实例锁 `semver`、旧版 `.env` 兼容、跨版本 daemon 复用），那些属于独立议题。
- **不改动**启动期 `enabled == false` 时不注册工具的既有契约（动态刷新已发给 LLM 的 tool schema 不在本需求范围内）。
- **不改动** `websearch.json` 磁盘格式与 `websearch/get|set|test` RPC 协议。

## 3. 架构与接口设计

### 3.1 `BochaSearchProvider` 复用外部 `reqwest::Client`

在 `yi-agent-rs/crates/yi-agent-tools/src/web/bocha.rs` 中：

- 抽取公共客户端构造辅助函数 `pub(crate) fn build_default_client() -> reqwest::Client`（保持 30s 超时配置不变）。
- 新增构造器：
  ```rust
  pub fn with_client(
      client: reqwest::Client,
      api_key: String,
      base_url: String,
      freshness: Freshness,
  ) -> Self
  ```
- `BochaSearchProvider::with_options` 改为委托给 `Self::with_client(build_default_client(), api_key, base_url, freshness)`，消除重复构造代码。

### 3.2 `WebSearchTool` 支持静态与热读两种配置源

在 `yi-agent-rs/crates/yi-agent-tools/src/web/search.rs` 中，将 `WebSearchTool` 的内部持有结构改为枚举 `SearchSource`：

```rust
enum SearchSource {
    /// 静态注入：用于单测 mock 与显式传入固定 provider 的调用方。
    Static {
        engine: Arc<dyn WebSearchProvider>,
        default_count: usize,
    },
    /// 文件热读：每次 `call()` 读取 `path` 对应的 `websearch.json`，复用共享的 `reqwest::Client`。
    LiveConfig {
        path: PathBuf,
        client: reqwest::Client,
    },
}
```

对外构造方法：
- `WebSearchTool::new(engine: Arc<dyn WebSearchProvider>) -> Self`：不变，内部走 `SearchSource::Static`。
- `WebSearchTool::with_default_count(engine: Arc<dyn WebSearchProvider>, default_count: usize) -> Self`：不变，内部走 `SearchSource::Static`。
- `pub fn from_config_path(path: PathBuf) -> Self`：新增，内部走 `SearchSource::LiveConfig { path, client: build_default_client() }`。
- `#[cfg(test)] pub(crate) fn from_config_path_with_client(path: PathBuf, client: reqwest::Client) -> Self`：测试接缝，允许在单测中注入 `.no_proxy()` 客户端，避免受宿主 `HTTP_PROXY` 环境变量干扰。

### 3.3 `WebSearchTool::call` 执行流程

1. 先反序列化 `SearchArgs`；参数非法时直接返回 `ToolsError::ArgsParse(e).into()`（不触发磁盘读取）。
2. 根据 `self.source` 解析本次调用的 `(provider, count)`：
   - `SearchSource::Static { engine, default_count }`：
     - `count = args.count.unwrap_or(*default_count)`
     - `provider = Arc::clone(engine)`
   - `SearchSource::LiveConfig { path, client }`：
     - 调用 `load_websearch_config_from(path)` 热读配置（缺失文件或损坏 JSON 沿用既有容错逻辑回退默认值）。
     - 若 `!cfg.enabled`：直接返回 `ToolsError::SearchEngine("web search is disabled in Settings > 网页搜索".to_string()).into()`，不发网络请求。
     - `count = args.count.unwrap_or_else(|| cfg.bocha.clamped_count())`
     - 若 `cfg.bocha.resolved_api_key()` 为 `Some(key)`：构造 `Arc::new(BochaSearchProvider::with_client(client.clone(), key, cfg.bocha.resolved_base_url(), cfg.bocha.freshness))`。
     - 若为 `None`：使用 `Arc::new(UnconfiguredProvider)`（保持原有报错文案 `"web search is not configured: set an API key in Settings > 网页搜索"`）。
3. 统一记录 `tracing::info!` / `tracing::warn!` 并执行 `provider.search(&args.query, count).await` 与结果格式化。

### 3.4 `register_web_search_from` 接入热读

在 `yi-agent-rs/crates/yi-agent-tools/src/lib.rs` 中：

```rust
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

- 启动时 `enabled == false`：仍不注册工具（保持既有测试 `a_disabled_config_registers_no_search_tool` 契约）。
- 启动时 `enabled == true`（含首次运行无文件、有文件但未配 key、已配 key 三种情形）：统一注册 `WebSearchTool::from_config_path(path.to_path_buf())`。
- 由于 `register_builtin_tools*`（主会话与 subagent worker）均经由 `register_web_search_from(registry, &websearch_path())` 注册，主会话与子代理自动同步获得热读能力。

## 4. 行为与边界场景矩阵

| 场景 | 启动时 `websearch.json` | 运行期磁盘变更 | 下一次 `web_search` 调用结果 |
|---|---|---|---|
| 未配 key 后保存 | 文件缺失或 `api_key: ""` | 写入有效 `api_key` | 立即走 Bocha 发起请求并返回搜索结果 |
| 轮换 key / 改参数 | `api_key: "k1", count: 5, freshness: "noLimit"` | 改为 `api_key: "k2", count: 12, freshness: "oneWeek"` | 立即带 `Bearer k2`、`count: 12`、`freshness: "oneWeek"` 请求 |
| 显式传 `count` | `count: 12` | 未变 | 仍以工具入参 `args.count` 优先 |
| 运行期关闭开关 | `enabled: true` + 有效 key | 改为 `enabled: false` | 不发 HTTP 请求，返回含 `"disabled"` 的工具错误 |
| 运行期清空 key | `enabled: true` + 有效 key | 改为 `api_key: ""` | 不发 HTTP 请求，返回 `"not configured"` 错误 |
| 文件写坏（非合法 JSON） | 有效配置 | 写入损坏 JSON | `load_websearch_config_from` 记录 warn 并回退默认，返回 `"not configured"`，不 panic |
| 启动期即关闭 | `enabled: false` | 无 | 不注册 `web_search` 工具（与既有行为一致） |

## 5. 验收与测试策略

所有测试在 `yi-agent-tools` crate 内以 `wiremock::MockServer` + `tempfile::TempDir` 完成（不触发真实外网请求，且测试客户端禁用代理 `.no_proxy()`）：

1. **核心回归**：无 `websearch.json` 注册 → 首次调用报 `not configured` → 写盘填入 key 与 mock `base_url` → **不重新注册**、直接再次调用同一工具实例 → 成功拿到解析后的搜索结果。
2. **参数与密钥热更新**：同一工具实例先用 `k1`/`count=5`/`noLimit` 搜索成功 → 改写 `websearch.json` 为 `k2`/`count=11`/`oneWeek` → 再次搜索，`wiremock` 严格断言收到 `Bearer k2`、`count: 11`、`freshness: "oneWeek"`。
3. **运行期关闭开关**：同一工具实例已可用 → 改写 `websearch.json` 为 `{"enabled":false}` → 再次调用返回包含 `disabled` 的错误，且 mock server 收到 0 次新请求。
4. **损坏文件容错**：运行期将 `websearch.json` 覆写为非法 JSON → 调用返回 `not configured`，不 panic。
5. **既有契约回归**：`register_web_search_from` 与 `search.rs` / `bocha.rs` 所有既有测试全部通过，最后执行 `cargo fmt --all`、`just ci-fast` 与 `just ci`。
