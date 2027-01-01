# ChatGPT 订阅模型原生 OAuth 接入（实验功能）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 `yi-agent` 中作为受 `yi-agent-flags` 控制的实验功能，实现原生「Sign in with ChatGPT」PKCE OAuth 登录、并发防踩踏 Token 刷新、`openai_chatgpt` 独立 Provider 推理，以及 Desktop 设置页登录与一键添加订阅模型体验。

**Architecture:** 采用三层解耦架构：`yi-agent-llm::chatgpt` 承担 OAuth HTTP 请求、白名单化的 `ChatgptResponsesRequest` 与 `ChatgptProvider`（复用现有 `ResponsesStream` SSE 解析器，仅依赖异步 `TokenProvider` trait，不做文件 IO）；`yi-agent-runtime::chatgpt_oauth` 承担 PKCE 生成、本地 `127.0.0.1:1455` 回调监听、`$YI_AGENT_HOME/chatgpt-oauth.json`（`0600` 原子写回）与两级锁（进程内 `tokio::sync::Mutex` + 跨进程 `flock`）的 `ChatgptTokenManager`；`yi-agent-app-server` 通过 6 个受 `chatgpt_subscription_oauth` gate 保护的 `chatgptAuth/*` RPC 及 `ts-rs` 类型导出向 Desktop 提供服务。

**Tech Stack:** Rust (`edition = "2024"`, `rust-version = "1.89"`), `reqwest 0.12`, `tokio`, `base64 0.22`, `sha2 0.10`, `libc 0.2`, `url 2`, `ts-rs 11`, `wiremock 0.6`, React + TypeScript + Vitest (Desktop).

## Global Constraints

- Rust MSRV 为 `1.89`，`edition = "2024"`，**不引入新的外部 crate**（仅复用 workspace 已有依赖）。
- 实验开关名固定为 `CHATGPT_SUBSCRIPTION_OAUTH_FLAG = "chatgpt_subscription_oauth"`，注册在 `yi-agent-flags::registry::REGISTRY`，`default: false`，`owner: "yichen"`，`expires_on: "2027-06-30"`。
- 凭证文件固定落在 `<yi_agent_home>/chatgpt-oauth.json`（Unix 权限 `0600`，同目录临时文件 + `sync_all` + 原子 `rename`），绝不读写 `~/.codex/auth.json`。
- 任何日志、错误信息、RPC 响应严禁输出明文 `access_token`、`refresh_token`、`id_token`、`code_verifier`。
- `ChatgptResponsesRequest` 必须强制 `store: false`、`stream: true`、`include: ["reasoning.encrypted_content"]`，且绝不序列化 `max_output_tokens`、`temperature`、`top_p`、`metadata`、`truncation`、`user` 等禁用字段。
- 所有 `protocol_responses.rs` 改动必须同步刷新 `desktop/src/lib/generated/` 并通过 `just bindings-check`。
- 严格遵循 worktree 开发与提交规范：禁止在 `main` 上直接修改或提交；提交前在 `yi-agent-rs/` 跑 `cargo fmt --all`、`just ci-fast` 和 `just desktop-check`。

---

## File Structure

| 路径 | 动作 | 职责 |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` | Modify | 注册 `CHATGPT_SUBSCRIPTION_OAUTH_FLAG` |
| `yi-agent-rs/crates/yi-agent-runtime/src/models.rs` | Modify | 新增 `ModelProvider::OpenaiChatgpt` 与默认 URL 补全 |
| `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs` | Modify | 重导出 `CHATGPT_SUBSCRIPTION_OAUTH_FLAG` 常量 |
| `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/mod.rs` | Create | `chatgpt` 子模块入口与公共导出 |
| `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/token.rs` | Create | `ChatgptAccessToken` 与异步 `TokenProvider` trait |
| `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/oauth_http.rs` | Create | OAuth 换码、刷新、`/codex/models` 拉取与 fallback 清单 |
| `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/request.rs` | Create | 白名单 `ChatgptResponsesRequest` 与 `call_id <= 64` 归一化 |
| `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/client.rs` | Create | `ChatgptProvider`（SSE + 401 重试 + 429 限额解析） |
| `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/types.rs` | Modify | 暴露 `pub(crate)` 消息/工具转换辅助函数供 `chatgpt::request` 复用 |
| `yi-agent-rs/crates/yi-agent-llm/src/lib.rs` | Modify | 导出 `pub mod chatgpt;` 与 `ChatgptProvider` |
| `yi-agent-rs/crates/yi-agent-runtime/Cargo.toml` | Modify | 引入 workspace 已有的 `url.workspace = true` |
| `yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/mod.rs` | Create | `chatgpt_oauth` 模块导出 |
| `yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/pkce.rs` | Create | PKCE S256、state、authorize URL 构造与回调输入解析 |
| `yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/store.rs` | Create | `chatgpt-oauth.json` `0600` 原子读写与 JWT claims 提取 |
| `yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/callback_server.rs` | Create | 临时 `127.0.0.1:1455/auth/callback` 监听器与取消控制 |
| `yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/manager.rs` | Create | `ChatgptTokenManager`（进程内 Mutex + 跨进程 `flock` + 登录会话） |
| `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs` | Modify | `build_provider` 支持 `"openai_chatgpt"` 与实验开关检查 |
| `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs` | Modify | 更新 `ModelEntryView.provider` TS 联合类型，新增 `ChatgptAuth*` TS 响应类型 |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/chatgpt_auth.rs` | Create | `chatgptAuth/*` 6 个 JSON-RPC handler |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs` | Modify | 注册 `chatgpt_auth` 模块与 `AppState` 字段 |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs` | Modify | 支持 `openai_chatgpt` 模型 upsert/test/probe 及开关门控 |
| `yi-agent-rs/crates/yi-agent-app-server/src/server.rs` | Modify | 装配 `chatgpt_subscription_oauth_gate` 与 `ChatgptTokenManager` |
| `desktop/src/lib/chatgptAuth.ts` | Create | 前端 `chatgptAuth/*` RPC 封装 |
| `desktop/src/components/ChatgptSubscriptionCard.tsx` | Create | 设置页「ChatGPT 订阅（实验）」登录/模型添加卡片 |
| `desktop/src/components/ChatgptSubscriptionCard.test.tsx` | Create | 前端卡片组件单元测试 |
| `desktop/src/lib/models.ts` | Modify | 扩展 `ModelProvider` 联合类型与默认 URL 处理 |
| `desktop/src/components/SettingsModelForm.tsx` | Modify | 支持 `openai_chatgpt` 选项并条件隐藏 API Key / Base URL / API 风格 |
| `desktop/src/components/SettingsModelsTab.tsx` | Modify | 当 flag 开启时挂载 `ChatgptSubscriptionCard` 并传入开关状态 |

---

### Task 1: 注册实验开关与 `ModelProvider::OpenaiChatgpt`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs`

**Interfaces:**
- Consumes: 现有 `yi_agent_flags::registry::REGISTRY` 与 `yi_agent_runtime::models::ModelProvider`
- Produces:
  - `yi_agent_flags::registry::CHATGPT_SUBSCRIPTION_OAUTH_FLAG: &str = "chatgpt_subscription_oauth"`
  - `yi_agent_app_server::feature_gates::CHATGPT_SUBSCRIPTION_OAUTH_FLAG: &str`
  - `yi_agent_runtime::models::ModelProvider::OpenaiChatgpt`（`as_str() == "openai_chatgpt"`）
  - `yi_agent_runtime::models::OPENAI_CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api/codex"`

- [ ] **Step 1: 在 `yi-agent-runtime/src/models.rs` 的测试模块中新增失败测试**

```rust
#[test]
fn openai_chatgpt_provider_roundtrip_and_default_url() {
    assert_eq!(ModelProvider::parse("openai_chatgpt"), Some(ModelProvider::OpenaiChatgpt));
    assert_eq!(ModelProvider::OpenaiChatgpt.as_str(), "openai_chatgpt");
    let json = serde_json::to_string(&ModelProvider::OpenaiChatgpt).unwrap();
    assert_eq!(json, "\"openai_chatgpt\"");
    let decoded: ModelProvider = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, ModelProvider::OpenaiChatgpt);
}
```

- [ ] **Step 2: 运行单测确认编译/测试失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(openai_chatgpt_provider_roundtrip_and_default_url)'`
Expected: FAIL（`OpenaiChatgpt` 变体不存在）

- [ ] **Step 3: 实现 flag 注册与 `ModelProvider::OpenaiChatgpt`**

1. 在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 新增常量与 `REGISTRY` 条目：
```rust
/// ChatGPT 订阅 OAuth 登录与推理的总开关。dev-only，默认关闭。
pub const CHATGPT_SUBSCRIPTION_OAUTH_FLAG: &str = "chatgpt_subscription_oauth";
```
并在 `REGISTRY` 末尾追加：
```rust
    FlagDef {
        name: CHATGPT_SUBSCRIPTION_OAUTH_FLAG,
        summary: "ChatGPT 订阅 OAuth：通过 Sign in with ChatGPT 登录并使用个人订阅模型",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
```

2. 在 `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`：
   - 定义 `pub const OPENAI_CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";`
   - 在 `ModelProvider` 增加 `#[serde(rename = "openai_chatgpt")] OpenaiChatgpt`；
   - 更新 `as_str()`、`parse()`、`de_provider()` 以及 `ModelEntry` 规范化/校验逻辑：`OpenaiChatgpt` 允许 `api_key` 为空；`api_url` 为空时默认补全为 `OPENAI_CHATGPT_BASE_URL`。
   - 检查同文件所有 `match provider` 穷举分支（例如 `default_url_for` / `resolve_effective`）。

3. 在 `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs` 新增重导出：
```rust
pub const CHATGPT_SUBSCRIPTION_OAUTH_FLAG: &str =
    yi_agent_flags::registry::CHATGPT_SUBSCRIPTION_OAUTH_FLAG;
```

- [ ] **Step 4: 运行 flags 与 runtime 单测验证通过**

Run: `cd yi-agent-rs && just test-crate yi-agent-flags && cargo nextest run --all-features -p yi-agent-runtime -E 'test(openai_chatgpt_provider_roundtrip_and_default_url)'`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs \
  yi-agent-rs/crates/yi-agent-runtime/src/models.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs
git commit -m "feat(flags,runtime): register chatgpt_subscription_oauth flag and provider enum"
```

---

### Task 2: `yi-agent-llm::chatgpt` Token Trait、OAuth HTTP 客户端与模型目录解析

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/mod.rs`
- Create: `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/token.rs`
- Create: `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/oauth_http.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/lib.rs`

**Interfaces:**
- Consumes: `yi_agent_core::ProviderError`、`crate::http::shared_client`
- Produces:
  - `pub struct ChatgptAccessToken { pub access_token: String, pub account_id: Option<String> }`
  - `#[async_trait] pub trait TokenProvider: Send + Sync { async fn get_token(&self, failed_access_token: Option<&str>) -> Result<ChatgptAccessToken, ProviderError>; }`
  - `pub struct OAuthTokenResponse { pub access_token: String, pub refresh_token: Option<String>, pub id_token: Option<String>, pub expires_in: u64 }`
  - `pub enum OAuthRefreshError { Permanent { code: String, message: String }, Transient(String) }`
  - `pub struct ChatgptModelDescriptor { pub slug: String, pub display_name: String, pub description: Option<String>, pub context_window: Option<u32>, pub priority: i32 }`
  - `pub async fn exchange_authorization_code(token_url: &str, client_id: &str, code: &str, code_verifier: &str, redirect_uri: &str) -> Result<OAuthTokenResponse, String>`
  - `pub async fn refresh_oauth_token(token_url: &str, client_id: &str, refresh_token: &str) -> Result<OAuthTokenResponse, OAuthRefreshError>`
  - `pub async fn fetch_chatgpt_models(base_url: &str, access_token: &str, account_id: Option<&str>, client_version: &str) -> Result<Vec<ChatgptModelDescriptor>, String>`
  - `pub fn fallback_chatgpt_models() -> Vec<ChatgptModelDescriptor>`

- [ ] **Step 1: 创建 `token.rs`、`oauth_http.rs`（含单元测试）与 `mod.rs`**

在 `oauth_http.rs` 中实现：
- `exchange_authorization_code`：`POST token_url` with `application/x-www-form-urlencoded`（`grant_type=authorization_code`、`client_id`、`code`、`code_verifier`、`redirect_uri`）。
- `refresh_oauth_token`：`POST token_url` with JSON body `{ "grant_type": "refresh_token", "refresh_token": ..., "client_id": ... }`；解析非 2xx 错误体中的 `error` / `error.code`，若命中 `refresh_token_reused` | `refresh_token_expired` | `refresh_token_invalidated` | `invalid_grant` 返回 `OAuthRefreshError::Permanent`，其余返回 `OAuthRefreshError::Transient`。
- `fetch_chatgpt_models`：`GET {base_url}/models?client_version={client_version}`，附带 `Authorization: Bearer ...`、`ChatGPT-Account-ID`（有则带）、`originator: codex_cli_rs`、`User-Agent: codex_cli_rs/{client_version}`；解析顶层 `models` 数组，过滤 `visibility` 为 `"hide"`/`"none"` 及 `supported_in_api == Some(false)`，按 `priority` 升序排列。
- `fallback_chatgpt_models()` 返回 `gpt-5.3-codex`、`gpt-5.2-codex`、`gpt-5.2`、`gpt-5.1-codex`、`gpt-5.1-codex-mini`、`gpt-5`。

在 `oauth_http.rs` 底部添加 `#[cfg(test)] mod tests`（使用 `wiremock::MockServer`）：
```rust
#[tokio::test]
async fn refresh_classifies_reused_token_as_permanent() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/oauth/token"))
        .respond_with(
            wiremock::ResponseTemplate::new(400)
                .set_body_json(serde_json::json!({
                    "error": "refresh_token_reused",
                    "error_description": "refresh token has already been used"
                })),
        )
        .mount(&server)
        .await;

    let err = refresh_oauth_token(
        &format!("{}/oauth/token", server.uri()),
        "app_test",
        "rt_old",
    )
    .await
    .unwrap_err();
    assert!(matches!(err, OAuthRefreshError::Permanent { ref code, .. } if code == "refresh_token_reused"));
}

#[tokio::test]
async fn fetch_models_filters_hidden_and_unsupported() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/models"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "models": [
                    { "slug": "gpt-5.2-codex", "display_name": "GPT-5.2 Codex", "visibility": "list", "supported_in_api": true, "priority": 2, "context_window": 400000 },
                    { "slug": "hidden-model", "visibility": "hide", "supported_in_api": true, "priority": 1 },
                    { "slug": "no-api-model", "visibility": "list", "supported_in_api": false, "priority": 0 },
                    { "slug": "gpt-5.3-codex", "display_name": "GPT-5.3 Codex", "visibility": "list", "supported_in_api": true, "priority": 1 }
                ]
            })),
        )
        .mount(&server)
        .await;

    let models = fetch_chatgpt_models(&server.uri(), "tok", Some("acct_1"), "0.153.4")
        .await
        .unwrap();
    let slugs: Vec<&str> = models.iter().map(|m| m.slug.as_str()).collect();
    assert_eq!(slugs, vec!["gpt-5.3-codex", "gpt-5.2-codex"]);
}
```

- [ ] **Step 2: 在 `yi-agent-llm/src/lib.rs` 中注册 `pub mod chatgpt;`**

- [ ] **Step 3: 运行 `yi-agent-llm` 单测验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-llm -E 'test(chatgpt::oauth_http)'`
Expected: PASS

- [ ] **Step 4: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-llm/src/chatgpt/ yi-agent-rs/crates/yi-agent-llm/src/lib.rs
git commit -m "feat(llm): add ChatGPT OAuth HTTP helpers and TokenProvider trait"
```

---

### Task 3: `yi-agent-llm::chatgpt::request` 白名单请求体与 `call_id` 归一化

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/types.rs`
- Create: `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/request.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/mod.rs`

**Interfaces:**
- Consumes: `yi_agent_core::ProviderRequest`、`crate::openai::responses::types::{Reasoning, responses_request_from}`
- Produces:
  - `pub struct ChatgptResponsesRequest`
  - `pub fn chatgpt_responses_request_from(req: ProviderRequest, default_effort: Option<&str>, prompt_cache_key: Option<String>) -> ChatgptResponsesRequest`
  - `pub fn normalize_call_id(id: &str) -> String`

- [ ] **Step 1: 创建 `request.rs` 并在其中先写白名单与 `call_id` 单元测试**

```rust
#[test]
fn chatgpt_request_enforces_allowlist_and_omits_rejected_fields() {
    let req = ProviderRequest {
        model: "gpt-5.3-codex".into(),
        system: None,
        messages: vec![yi_agent_core::Message::user("hi")],
        tools: vec![],
        max_tokens: Some(4096),
        temperature: Some(0.7),
        top_p: Some(0.9),
        reasoning_effort: Some("high".into()),
        request_id: None,
    };
    let wire = chatgpt_responses_request_from(req, None, Some("sess_1".into()));
    let v = serde_json::to_value(&wire).unwrap();
    let obj = v.as_object().unwrap();

    assert_eq!(obj.get("store"), Some(&serde_json::json!(false)));
    assert_eq!(obj.get("stream"), Some(&serde_json::json!(true)));
    assert_eq!(obj.get("instructions"), Some(&serde_json::json!("")));
    assert_eq!(
        obj.get("include"),
        Some(&serde_json::json!(["reasoning.encrypted_content"]))
    );
    assert_eq!(obj.get("prompt_cache_key"), Some(&serde_json::json!("sess_1")));
    for forbidden in [
        "max_output_tokens",
        "temperature",
        "top_p",
        "metadata",
        "truncation",
        "user",
        "previous_response_id",
        "background",
        "conversation",
    ] {
        assert!(!obj.contains_key(forbidden), "forbidden key present: {forbidden}");
    }
}

#[test]
fn normalize_call_id_keeps_short_and_hashes_long_deterministically() {
    assert_eq!(normalize_call_id("call_abc123"), "call_abc123");
    let long = "call_".to_string() + &"x".repeat(80);
    let n1 = normalize_call_id(&long);
    let n2 = normalize_call_id(&long);
    assert_eq!(n1, n2);
    assert!(n1.len() <= 64);
    assert!(n1.starts_with("call_"));
}
```

- [ ] **Step 2: 实现 `ChatgptResponsesRequest` 与 `chatgpt_responses_request_from`**

直接调用 `responses_request_from(req)` 复用其已充分验证的无状态 `input`（含连续工具图片拆分、加密推理回放、`type: "message"`）与 `tools` 转换，然后：
1. 遍历 `input` 数组，对 `type == "function_call"` 与 `type == "function_call_output"` 的 `call_id` 字段应用 `normalize_call_id`（使用纯标准库确定性 128-bit FNV-1a/SipHash 或把超长串哈希成 `call_<hex>`，不增加额外依赖；注意用确定性 SHA-256 或双 FNV-1a 保证跨进程完全一致）；
2. 构造白名单 `ChatgptResponsesRequest`：`instructions: base.instructions.unwrap_or_default()`、`reasoning`（尊重 `req.reasoning_effort` 或 `default_effort`；若遇到 `"ultra"` 降级为 `"max"`）、`store: false`、`stream: true`、`include: vec!["reasoning.encrypted_content".into()]`、`prompt_cache_key`。

- [ ] **Step 3: 运行单测验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-llm -E 'test(chatgpt::request)'`
Expected: PASS

- [ ] **Step 4: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-llm/src/chatgpt/request.rs \
  yi-agent-rs/crates/yi-agent-llm/src/chatgpt/mod.rs \
  yi-agent-rs/crates/yi-agent-llm/src/openai/responses/types.rs
git commit -m "feat(llm): add ChatgptResponsesRequest allowlist builder and call_id normalizer"
```

---

### Task 4: `yi-agent-llm::chatgpt::client` 实现 `ChatgptProvider`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/client.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/chatgpt/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/lib.rs`

**Interfaces:**
- Consumes: `TokenProvider`、`chatgpt_responses_request_from`、`crate::openai::responses::stream::ResponsesStream`、`crate::http::shared_client`
- Produces:
  - `pub struct ChatgptProviderOpts { pub base_url: Option<String>, pub token_provider: Arc<dyn TokenProvider>, pub timeout: Option<Duration>, pub reasoning_effort: Option<String>, pub client_version: Option<String> }`
  - `pub struct ChatgptProvider`（implements `yi_agent_core::Provider`）
  - `pub const DEFAULT_CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api/codex"`

- [ ] **Step 1: 创建 `client.rs` 并实现 `ChatgptProvider` 与 429 限额解析**

关键实现细节：
- `send_once(token, body)` 发送 `POST {base_url}/responses`，携带头：
  - `Authorization: Bearer {token.access_token}`
  - `ChatGPT-Account-ID: {account_id}`（仅 `Some(id)` 且非空时）
  - `originator: codex_cli_rs`
  - `User-Agent: codex_cli_rs/{client_version}`
  - `OpenAI-Beta: responses=experimental`
  - `Accept: text/event-stream`
- 401 处理：第一次收到 `401` 时调用 `self.token_provider.get_token(Some(&token.access_token)).await?`，成功拿到新 token 后重试一次；第二次仍 401 则返回 `ProviderError::Auth`。
- 429 处理：实现 `parse_usage_limit_reset(body: &str, now_secs: u64) -> Option<u64>`，从 `error.resets_in_seconds` / `resets_in_seconds` 或 `error.resets_at` / `resets_at` 计算秒数，返回 `ProviderError::RateLimited { retry_after_secs, message }`。
- 成功 2xx 时用 `ResponsesStream::new(resp.bytes_stream())` 返回流。

- [ ] **Step 2: 编写 `wiremock` 单元测试（覆盖 Header、SSE、401 重试仅一次、429 限额解析）**

```rust
#[tokio::test]
async fn retries_once_on_401_with_forced_token_refresh() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/responses"))
        .and(wiremock::matchers::header("authorization", "Bearer tok_stale"))
        .and(wiremock::matchers::header("originator", "codex_cli_rs"))
        .respond_with(wiremock::ResponseTemplate::new(401).set_body_string("unauthorized"))
        .expect(1)
        .mount(&server)
        .await;

    let sse = "event: response.output_text.delta\ndata: {\"delta\":\"ok\"}\n\nevent: response.completed\ndata: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/responses"))
        .and(wiremock::matchers::header("authorization", "Bearer tok_fresh"))
        .and(wiremock::matchers::header("chatgpt-account-id", "acct_42"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse),
        )
        .expect(1)
        .mount(&server)
        .await;

    let tp = Arc::new(FakeTokenProvider::new("tok_stale", "tok_fresh", Some("acct_42")));
    let provider = ChatgptProvider::new(ChatgptProviderOpts {
        base_url: Some(server.uri()),
        token_provider: tp.clone(),
        ..Default::default()
    })
    .unwrap();

    let mut stream = provider
        .stream(ProviderRequest::simple("gpt-5.3-codex", "hi"))
        .await
        .unwrap();
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        if let ProviderEvent::TextDelta(t) = ev.unwrap() {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "ok");
    assert_eq!(tp.refresh_calls(), 1);
}

#[test]
fn parses_usage_limit_reached_reset_seconds() {
    let body = r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":420}}"#;
    assert_eq!(parse_usage_limit_reset(body, 1_000_000), Some(420));
    let body_at = r#"{"error":{"type":"usage_limit_reached","resets_at":1000600}}"#;
    assert_eq!(parse_usage_limit_reset(body_at, 1_000_000), Some(600));
}
```

- [ ] **Step 3: 运行 `yi-agent-llm` 全部单测验证通过**

Run: `cd yi-agent-rs && just test-crate yi-agent-llm`
Expected: PASS

- [ ] **Step 4: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-llm/src/chatgpt/ yi-agent-rs/crates/yi-agent-llm/src/lib.rs
git commit -m "feat(llm): implement ChatgptProvider with 401 refresh retry and 429 reset parsing"
```

---

### Task 5: `yi-agent-runtime::chatgpt_oauth` PKCE、凭证存储、回调监听与并发安全刷新管理器

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/lib.rs`
- Create: `yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/mod.rs`
- Create: `yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/pkce.rs`
- Create: `yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/store.rs`
- Create: `yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/callback_server.rs`
- Create: `yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/manager.rs`

**Interfaces:**
- Consumes: `yi_agent_llm::chatgpt::{TokenProvider, ChatgptAccessToken, oauth_http::*}`、`yi_agent_paths`
- Produces:
  - `pub struct ChatgptCredentials`（序列化为 `chatgpt-oauth.json`）
  - `pub struct ChatgptAuthStatus`（脱敏状态视图：无明文 token）
  - `pub struct LoginStartOutcome { pub session_id: String, pub auth_url: String, pub callback_listening: bool }`
  - `pub struct ChatgptTokenManager`（实现 `yi_agent_llm::chatgpt::TokenProvider`）
  - `pub fn shared_token_manager(yi_agent_home: &Path) -> Arc<ChatgptTokenManager>`

- [ ] **Step 1: 在 `yi-agent-runtime/Cargo.toml` 增加 `url.workspace = true`**

- [ ] **Step 2: 实现 `pkce.rs`、`store.rs`、`callback_server.rs`**
  - `pkce.rs`：
    - 生成 32 字节随机 `verifier`（基于 `uuid::Uuid::new_v4()` 两段拼接或 OS 随机源经 `URL_SAFE_NO_PAD` 编码，确保长度 ≥ 43 字符）；`challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))`；
    - `build_authorize_url(challenge, state)` 严格构造 spec §4.2.1 全部参数；
    - `parse_callback_input(input)` 支持完整回调 URL、`code#state`、`code=...&state=...` 与裸 `code`。
  - `store.rs`：
    - `credentials_path(home) = home.join("chatgpt-oauth.json")`；
    - `load_credentials(home)` / `save_credentials_atomic(home, &creds)`（Unix `PermissionsExt::from_mode(0o600)` + 同目录临时文件 + `sync_all` + `rename`）/ `delete_credentials(home)`；
    - `extract_jwt_claims(token)` 无签名校验解析 JWT payload 的 `account_id`、`plan_type`、`email`。
  - `callback_server.rs`：
    - 用 `tokio::net::TcpListener::bind("127.0.0.1:1455")` 尝试绑定；成功返回监听句柄与 oneshot 取消通道，处理 `GET /auth/callback?code=...&state=...` 并回写 `200 OK` HTML 页面（验证 `state` 匹配）；180s 超时自动退出释放端口。

- [ ] **Step 3: 实现 `manager.rs`（两级锁 + 双重检查 + 登录生命周期）**
  - `ChatgptTokenManager` 持有 `home: PathBuf`、`token_url: String`、`api_base_url: String`、`client_id: String`、`refresh_mutex: tokio::sync::Mutex<()>`、`pending_login: tokio::sync::Mutex<Option<PendingLogin>>`；
  - `get_token(failed_access_token: Option<&str>)`：
    1. 无锁快速路径：读盘，若 `!creds.reauth_required`、`creds.expires_at > now + 300` 且 `failed_access_token != Some(creds.access_token.as_str())`，直接返回；
    2. 进入慢路径：获取 `self.refresh_mutex.lock().await` → `spawn_blocking` 获取 `chatgpt-oauth.lock` 文件的 `libc::flock(LOCK_EX)` → **重读磁盘**做 Double-Check → 确实需要刷新时调用 `refresh_oauth_token` → 原子写盘并释放文件锁；
    3. 遇到 `OAuthRefreshError::Permanent` 时写入 `reauth_required = true`、`reauth_reason = Some(code)` 并原子落盘，返回 `ProviderError::Auth`。
  - 提供 `status()`、`start_login()`、`submit_callback(session_id, input)`、`cancel_login(session_id)`、`logout()`、`list_models()`。

- [ ] **Step 4: 编写核心单元测试（PKCE、0600 原子写、10 并发刷新去重、永久失效写回）**

```rust
#[tokio::test]
async fn concurrent_refresh_calls_upstream_only_once() {
    let tmp = tempfile::tempdir().unwrap();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/oauth/token"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "eyJhbGciOiJub25lIn0.e30.sig",
            "refresh_token": "rt_new_2",
            "expires_in": 3600
        })))
        .expect(1)
        .mount(&server)
        .await;

    let expired = ChatgptCredentials {
        version: 1,
        access_token: "tok_expired".into(),
        refresh_token: "rt_old_1".into(),
        id_token: None,
        expires_at: 100, // already expired
        account_id: Some("acct_1".into()),
        email: Some("a@b.com".into()),
        plan_type: Some("plus".into()),
        reauth_required: false,
        reauth_reason: None,
        updated_at: 100,
    };
    save_credentials_atomic(tmp.path(), &expired).unwrap();

    let mgr = Arc::new(ChatgptTokenManager::with_endpoints(
        tmp.path().to_path_buf(),
        format!("{}/oauth/token", server.uri()),
        server.uri(),
    ));
    let mut handles = Vec::new();
    for _ in 0..10 {
        let m = mgr.clone();
        handles.push(tokio::spawn(async move { m.get_token(None).await.unwrap() }));
    }
    for h in handles {
        let tok = h.await.unwrap();
        assert_eq!(tok.access_token, "eyJhbGciOiJub25lIn0.e30.sig");
    }
}
```

- [ ] **Step 5: 运行 `yi-agent-runtime` 单测验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(chatgpt_oauth)'`
Expected: PASS

- [ ] **Step 6: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-runtime/Cargo.toml \
  yi-agent-rs/crates/yi-agent-runtime/src/lib.rs \
  yi-agent-rs/crates/yi-agent-runtime/src/chatgpt_oauth/
git commit -m "feat(runtime): add ChatGPT PKCE OAuth, 0600 store, and flock-protected token manager"
```

---

### Task 6: `yi-agent-runtime::bootstrap` 接入 `"openai_chatgpt"` Provider 分发

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`

**Interfaces:**
- Consumes: `crate::chatgpt_oauth::shared_token_manager`、`yi_agent_llm::chatgpt::{ChatgptProvider, ChatgptProviderOpts}`、`yi_agent_flags::is_enabled`
- Produces: `build_provider(cfg: &RuntimeConfig)` 支持 `cfg.provider == "openai_chatgpt"`

- [ ] **Step 1: 在 `bootstrap.rs` 测试中新增失败测试**

```rust
#[test]
fn build_provider_rejects_openai_chatgpt_when_flag_disabled() {
    let mut cfg = RuntimeConfig::default();
    cfg.provider = "openai_chatgpt".into();
    cfg.model = "gpt-5.3-codex".into();
    let err = build_provider_with_flag(&cfg, false).unwrap_err();
    assert!(err.to_string().contains("chatgpt_subscription_oauth"));
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(build_provider_rejects_openai_chatgpt_when_flag_disabled)'`
Expected: FAIL

- [ ] **Step 3: 实现 `build_provider` 对 `"openai_chatgpt"` 的分发**

拆出可测试内部 helper `build_provider_with_flag(cfg: &RuntimeConfig, chatgpt_oauth_enabled: bool)`，`build_provider(cfg)` 传入 `yi_agent_flags::is_enabled(yi_agent_flags::registry::CHATGPT_SUBSCRIPTION_OAUTH_FLAG)`：
- 当 `cfg.provider == "openai_chatgpt"`：
  - 若 `!chatgpt_oauth_enabled`：`anyhow::bail!("ChatGPT 订阅实验功能未开启：请在实验功能设置中开启 chatgpt_subscription_oauth")`；
  - 获取 `yi_agent_paths::yi_agent_home()`，构造 `shared_token_manager(&home)`，返回 `Arc::new(yi_agent_llm::chatgpt::ChatgptProvider::new(ChatgptProviderOpts { base_url: (!cfg.api_url.is_empty()).then(|| cfg.api_url.clone()), token_provider, reasoning_effort: cfg.reasoning_effort.clone(), ..Default::default() })?)`。

- [ ] **Step 4: 运行单测验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(build_provider_rejects_openai_chatgpt_when_flag_disabled)'`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs
git commit -m "feat(runtime): wire openai_chatgpt provider in bootstrap with feature flag gate"
```

---

### Task 7: `yi-agent-app-server` 协议绑定、`chatgptAuth/*` RPC 与 `model/*` 适配

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/chatgpt_auth.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify (auto-generated): `desktop/src/lib/generated/*.ts`

**Interfaces:**
- Consumes: `yi_agent_runtime::chatgpt_oauth::ChatgptTokenManager`、`crate::feature_gates::{FeatureGate, CHATGPT_SUBSCRIPTION_OAUTH_FLAG, flag_gate, is_enabled}`
- Produces:
  - 6 个 JSON-RPC 方法：`chatgptAuth/status`、`chatgptAuth/loginStart`、`chatgptAuth/loginSubmitCallback`、`chatgptAuth/loginCancel`、`chatgptAuth/logout`、`chatgptAuth/models`
  - TS 绑定：`ChatgptAuthStatusResult`、`ChatgptLoginStartResult`、`ChatgptLoginCancelResult`、`ChatgptLogoutResult`、`ChatgptModelInfo`、`ChatgptModelsResult` 以及更新后的 `ModelEntryView`

- [ ] **Step 1: 在 `protocol_responses.rs` 更新 `ModelEntryView.provider` 并定义 6 个 `Chatgpt*` 响应结构体（带 `#[derive(Serialize, TS)]`）**

```rust
#[ts(type = "\"anthropic\" | \"openai\" | \"openai_chatgpt\"")]
pub provider: String,
```
同时在 `protocol_responses.rs` 定义 `ChatgptAuthStatusResult`、`ChatgptLoginStartResult`、`ChatgptLoginCancelResult`、`ChatgptLogoutResult`、`ChatgptModelInfo`、`ChatgptModelsResult`，均标注 `#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]`。

- [ ] **Step 2: 创建 `rpc/chatgpt_auth.rs` 并在 `rpc/mod.rs` / `server.rs` 挂载**
  - 在 `AppState` 增加 `chatgpt_subscription_oauth_gate: Option<FeatureGate>` 与 `chatgpt_token_manager: Arc<ChatgptTokenManager>`；
  - 所有 6 个 `chatgptAuth/*` handler 首行校验 `feature_gates::is_enabled(state.chatgpt_subscription_oauth_gate.as_ref())`，关闭时返回 `RpcError::method_not_found("chatgpt_subscription_oauth is disabled")`；
  - 分别委托给 `state.chatgpt_token_manager` 的 `status()`、`start_login()`、`submit_callback()`、`cancel_login()`、`logout()`、`list_models()`。

- [ ] **Step 3: 适配 `rpc/model/ops.rs`**
  - `model/upsert`：当 `provider == "openai_chatgpt"` 时：
    - 检查 `chatgpt_subscription_oauth_gate`，关闭则拒绝并返回明确错误；
    - 允许 `api_key` 为空、`api_url` 为空（自动填 `OPENAI_CHATGPT_BASE_URL`）。
  - `model/test`：当 `provider == "openai_chatgpt"` 时调用 `chatgpt_token_manager.list_models()` 校验凭证可用性，不走 API Key 校验分支。

- [ ] **Step 4: 编写 `chatgpt_auth.rs` 单元测试（开关关闭拒绝 + 开关开启各 RPC 正常返回）**

- [ ] **Step 5: 生成 TS 绑定并跑 `bindings-check` 与 `yi-agent-app-server` 单测**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server export_bindings && just bindings-check && cargo nextest run --all-features -p yi-agent-app-server -E 'test(chatgpt_auth)'`
Expected: PASS

- [ ] **Step 6: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/ desktop/src/lib/generated/
git commit -m "feat(app-server): add chatgptAuth/* RPCs, feature gate, and TS bindings"
```

---

### Task 8: Desktop 设置页「ChatGPT 订阅（实验）」卡片与模型表单适配

**Files:**
- Create: `desktop/src/lib/chatgptAuth.ts`
- Create: `desktop/src/components/ChatgptSubscriptionCard.tsx`
- Create: `desktop/src/components/ChatgptSubscriptionCard.test.tsx`
- Modify: `desktop/src/lib/models.ts`
- Modify: `desktop/src/components/SettingsModelForm.tsx`
- Modify: `desktop/src/components/SettingsModelsTab.tsx`
- Modify: `desktop/src/lib/i18n/zh.ts` & `desktop/src/lib/i18n/en.ts`（或实际 locale 文件，按现有 i18n 结构补齐双语 key）

**Interfaces:**
- Consumes: `desktop/src/lib/generated/Chatgpt*.ts`、`desktop/src/lib/models.ts`、`desktop/src/lib/flags.ts`（或 `flags/list` RPC）
- Produces:
  - `chatgptAuthStatus`, `chatgptAuthLoginStart`, `chatgptAuthSubmitCallback`, `chatgptAuthCancel`, `chatgptAuthLogout`, `chatgptAuthModels`
  - `<ChatgptSubscriptionCard call={...} onModelAdded={...} />`

- [ ] **Step 1: 创建 `desktop/src/lib/chatgptAuth.ts` 并更新 `desktop/src/lib/models.ts`**
  - `chatgptAuth.ts` 封装 6 个 `chatgptAuth/*` RPC 调用，类型直接 import 自 `./generated/`。
  - `models.ts` 将 `ModelProvider` 联合类型扩展为 `"anthropic" | "openai" | "openai_chatgpt"`。

- [ ] **Step 2: 创建 `ChatgptSubscriptionCard.tsx` 与单元测试 `ChatgptSubscriptionCard.test.tsx`**
  - 卡片完整支持：
    - 未登录态：「Sign in with ChatGPT」按钮 → 调用 `chatgptAuth/loginStart` → 打开外部浏览器 → 轮询 `chatgptAuth/status`（1.5s）→ 支持取消与手动粘贴回调 URL 提交（`callback_listening === false` 时默认展开手动粘贴区域）；
    - 已登录态：显示邮箱、`plan_type`、token 状态（含 `reauth_required` 醒目提示与重新登录按钮）、「拉取订阅模型」一键添加到 `models.json`、「退出登录」。
  - 在 `ChatgptSubscriptionCard.test.tsx` 用 Vitest + React Testing Library 测试：
    1. 未登录态点击登录触发 `chatgptAuth/loginStart` 并在 `callback_listening: false` 时展示手动粘贴输入框；
    2. 已登录态点击「拉取模型」后点击「添加」调用 `model/upsert`（`provider: "openai_chatgpt"`、`api_key: ""`）。

- [ ] **Step 3: 更新 `SettingsModelForm.tsx` 与 `SettingsModelsTab.tsx`**
  - `SettingsModelsTab.tsx` 查询 `chatgpt_subscription_oauth` flag 状态（开关关闭时静默忽略，兼容非 dev 构建 `method_not_found`）；仅在开启且当前目标为本机槽位（`LOCAL_SLOT`）时渲染 `<ChatgptSubscriptionCard />` 并向 `SettingsModelForm` 传入 `chatgptOAuthEnabled={true}`。
  - `SettingsModelForm.tsx`：
    - `chatgptOAuthEnabled` 为 `true`（或编辑已有 `openai_chatgpt` 条目）时在 Provider 下拉中展示 `ChatGPT 订阅 (openai_chatgpt)`；
    - 选中 `openai_chatgpt` 时隐藏 API Key、Base URL 与 API Style 控件，展示自动鉴权提示。

- [ ] **Step 4: 运行前端检查与全量快速 CI 门禁**

Run: `cd yi-agent-rs && cargo fmt --all && just ci-fast && just desktop-check`
Expected: PASS（0 error、0 warning、bindings-check / secret-check / desktop tsc+vitest 全绿）

- [ ] **Step 5: 提交**

```bash
git add desktop/
git commit -m "feat(desktop): add ChatGPT subscription OAuth settings card and model form support"
```

---

## Self-Review Checklist

- **Spec 覆盖核对**：
  - §4.1 实验开关（`chatgpt_subscription_oauth`）→ Task 1、Task 6、Task 7、Task 8。
  - §4.2 OAuth PKCE、1455 回调 + 手动粘贴兜底、`0600` 原子写回、两级锁并发防踩踏 → Task 2、Task 5。
  - §4.3 `ChatgptProvider` 白名单请求体、`call_id <= 64`、必备 Header、401 重试、429 限额解析、`/models` 与 fallback → Task 2、Task 3、Task 4。
  - §4.4 `ModelProvider::OpenaiChatgpt` 与默认 URL → Task 1、Task 6、Task 7。
  - §4.5 `chatgptAuth/*` 6 个 RPC + `ts-rs` 绑定 → Task 7。
  - §4.6 Desktop `ChatgptSubscriptionCard` + `SettingsModelForm` 条件隐藏 → Task 8。
- **占位符扫描**：无 TBD/TODO/省略步骤，关键接口签名、测试代码与验证命令均已给齐。
- **类型一致性**：`ChatgptAccessToken`、`TokenProvider::get_token(&self, failed_access_token: Option<&str>)`、`ChatgptTokenManager`、`ModelProvider::OpenaiChatgpt`（`"openai_chatgpt"`）、`CHATGPT_SUBSCRIPTION_OAUTH_FLAG`（`"chatgpt_subscription_oauth"`）在所有 Task 中保持一致。
