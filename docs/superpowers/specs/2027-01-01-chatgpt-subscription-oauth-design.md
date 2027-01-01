# ChatGPT 订阅模型原生 OAuth 接入（实验功能）设计文档

- 日期：2027-01-01
- 状态：已批准（Approved）
- 目标范围：Desktop + app-server 原生「Sign in with ChatGPT」OAuth 登录与订阅模型推理（CLI/TUI 自动复用已存凭证）

---

## 1. 背景与目标

### 1.1 背景
用户希望在 `yi-agent` 中直接使用已有的 ChatGPT Plus/Pro 订阅额度模型，而不是单独购买 OpenAI Platform API Key，也不希望通过反代本机 Codex App 导致以下问题：
1. 直接读取/共享 `~/.codex/auth.json` 会与 macOS 上的 Codex App 争抢一次性轮换的 `refresh_token`，触发 `refresh_token_reused` 吊销整条授权链；
2. 本地反代需要维护额外守护进程且存在端口、鉴权与协议翻译脆弱性。

### 1.2 目标
1. 作为受 `yi-agent-flags` 控制的**实验功能**（默认关闭），在 `yi-agent` 中原生实现「Sign in with ChatGPT」PKCE OAuth 登录、Token 并发安全刷新与订阅模型调用；
2. 凭证完全独立存储在 `$YI_AGENT_HOME/chatgpt-oauth.json`（`0600` 权限），与 `~/.codex/auth.json` 彻底隔离；
3. 以独立 Provider（`openai_chatgpt`）接入 `models.json`、`yi-agent-llm`、`yi-agent-app-server` 和 Desktop 模型设置页，对现有 `openai`（API Key）和 `anthropic` 路径零回归；
4. 首批入口以 Desktop + app-server 为主；CLI/TUI 在已登录且开启开关时自动复用本地凭证，暂不新增 CLI 登录交互命令。

### 1.3 非目标（本期不做）
- 不支持多 ChatGPT 账号池与账号轮换（本期单账号，数据结构预留扩展性）；
- 不支持 Device Code 无头轮询登录（用手动粘贴回调 URL 覆盖端口冲突/远程场景）；
- 不将凭证写入 macOS Keychain（保持与 `models.json` 一致的 `$YI_AGENT_HOME` `0600` 文件存储）；
- 不在 release/stable 构建的桌面 UI 中暴露该实验开关（严格遵循现有 `yi-agent-flags` dev-only UI 规范）；
- 不支持 Chat Completions（`/v1/chat/completions`）或 WebSocket 续接模式（ChatGPT 订阅后端仅走 HTTP SSE `/backend-api/codex/responses`）。

---

## 2. 全局约束

- **Rust 工具链**：遵守 workspace `rust-version = "1.89"`，`edition = "2024"`。
- **零新增外部 crate**：HTTP 请求放 `yi-agent-llm`（复用已有 `reqwest = "0.12"`），PKCE / JWT / 文件锁放 `yi-agent-runtime`（复用已有 `base64 = "0.22"`、`sha2 = "0.10"`、`libc = "0.2"`、`uuid`、`url`）。
- **实验开关**：在 `yi-agent-flags::registry::REGISTRY` 注册 `CHATGPT_SUBSCRIPTION_OAUTH_FLAG = "chatgpt_subscription_oauth"`，`default: false`，`owner: "yichen"`，`expires_on: "2027-06-30"`。
- **TS 类型单一真相源**：`yi-agent-app-server/src/protocol_responses.rs` 中新增或修改的响应类型均通过 `ts-rs` 导出到 `desktop/src/lib/generated/`，必须通过 `just bindings-check`。
- **隐私与日志**：任何日志、错误信息、RPC 响应均**严禁**输出明文 `access_token`、`refresh_token`、`id_token` 或 `code_verifier`。
- **文件权限**：`$YI_AGENT_HOME/chatgpt-oauth.json` 在 Unix 平台强制 `0600` 权限，写入必须采用同目录临时文件 + `fsync` + 原子 `rename`。

---

## 3. 架构总览

```
Desktop UI (SettingsModelsTab / ChatgptSubscriptionCard / SettingsModelForm)
  │  JSON-RPC: chatgptAuth/* & model/* (受 chatgpt_subscription_oauth gate 保护)
  ▼
yi-agent-app-server
  ├── feature_gates::chatgpt_subscription_oauth_gate()
  ├── rpc/chatgpt_auth.rs      (status / loginStart / loginSubmitCallback / loginCancel / logout / models)
  ├── rpc/model/ops.rs         (支持 openai_chatgpt 条目；gate 关闭时拒绝新建)
  └── protocol_responses.rs    (ts-rs 导出 ModelEntryView + ChatgptAuth* 响应类型)
  │
  ▼
yi-agent-runtime
  ├── chatgpt_oauth/
  │     ├── pkce.rs            (S256 verifier/challenge, state, authorize URL, callback 解析)
  │     ├── store.rs           ($YI_AGENT_HOME/chatgpt-oauth.json 0600 原子读写 + JWT claims 解码)
  │     ├── callback_server.rs (临时 127.0.0.1:1455/auth/callback 监听 + 超时/取消)
  │     └── manager.rs         (ChatgptTokenManager: 进程内 Mutex + 跨进程 flock 防并发刷新踩踏)
  ├── models.rs                (ModelProvider::OpenaiChatgpt <-> "openai_chatgpt")
  └── bootstrap.rs             (build_provider 分发 "openai_chatgpt" -> ChatgptProvider)
  │
  ▼
yi-agent-llm
  └── chatgpt/
        ├── oauth_http.rs      (exchange_code / refresh_token / fetch_models HTTP 客户端)
        ├── token.rs           (ChatgptAccessToken + async TokenProvider trait)
        ├── request.rs         (ChatgptResponsesRequest 白名单序列化 + call_id <= 64 归一化)
        └── client.rs          (ChatgptProvider: POST /backend-api/codex/responses, 401 重试, 429 解析)
```

---

## 4. 详细设计

### 4.1 实验开关门控（`yi-agent-flags` & `feature_gates`）

1. `yi-agent-flags/src/registry.rs` 新增常量与注册项：
   ```rust
   pub const CHATGPT_SUBSCRIPTION_OAUTH_FLAG: &str = "chatgpt_subscription_oauth";
   ```
   `FlagDef { name: CHATGPT_SUBSCRIPTION_OAUTH_FLAG, summary: "ChatGPT 订阅 OAuth：支持通过 Sign in with ChatGPT 使用个人订阅模型", owner: "yichen", expires_on: "2027-06-30", default: false }`。
2. `yi-agent-app-server/src/feature_gates.rs` 新增常量 `CHATGPT_SUBSCRIPTION_OAUTH_FLAG` 并由 `AppState` 持有 `chatgpt_subscription_oauth_gate: Option<FeatureGate>`（生产环境装配为 `flag_gate(CHATGPT_SUBSCRIPTION_OAUTH_FLAG)`）。
3. 门控语义：
   - `chatgptAuth/*` 全部 6 个 RPC 入口首行检查 `feature_gates::is_enabled(state.chatgpt_subscription_oauth_gate.as_ref())`，关闭时返回 `-32601`（或明确 `feature_disabled` RPC error）；
   - `model/upsert` 在 `provider == "openai_chatgpt"` 且开关关闭时拒绝新增/修改，返回明确错误提示；
   - `bootstrap::build_provider` 在 `cfg.provider == "openai_chatgpt"` 时检查 `yi_agent_flags::is_enabled(CHATGPT_SUBSCRIPTION_OAUTH_FLAG)`，关闭时返回清晰错误「ChatGPT 订阅实验功能未开启，请在实验功能设置中开启 chatgpt_subscription_oauth」。
   - 关闭开关**不会**删除已有 `chatgpt-oauth.json` 或 `models.json` 条目，重新打开即可恢复使用。

### 4.2 OAuth PKCE 登录与凭证存储（`yi-agent-runtime::chatgpt_oauth`）

#### 4.2.1 OAuth 协议常量
- Authorize URL：`https://auth.openai.com/oauth/authorize`
- Token URL：`https://auth.openai.com/oauth/token`
- Public Client ID：`app_EMoamEEZ73f0CkXaXp7hrann`
- Redirect URI：`http://localhost:1455/auth/callback`
- Scope：`openid profile email offline_access`
- Authorize 附加参数：
  - `response_type=code`
  - `code_challenge=<base64url(sha256(verifier))>`
  - `code_challenge_method=S256`
  - `state=<32 字节随机 base64url>`
  - `id_token_add_organizations=true`
  - `codex_cli_simplified_flow=true`
  - `originator=codex_cli_rs`

#### 4.2.2 登录流程与手动粘贴兜底
1. `loginStart` 创建一次性的 `PendingLogin { session_id, verifier, state, auth_url, cancel_tx }`（若已有旧的未完成登录会话，先取消并释放旧监听端口）。
2. 尝试绑定 `127.0.0.1:1455`：
   - 绑定成功：`callback_listening = true`，后台 tokio 任务等待 `GET /auth/callback?code=...&state=...`（超时 180 秒）。收到后校验 `state`，响应简洁中文/英文 HTML 成功页，并立即执行换码 + 落盘 + 模型列表探活。
   - 绑定失败（如端口被 Codex CLI 占用）：不报错中止，设 `callback_listening = false`，前端直接展示「手动粘贴回调链接」输入框引导用户完成登录。
3. `loginSubmitCallback` 解析用户输入（支持完整 URL `http://localhost:1455/auth/callback?code=...&state=...`、`code#state` 或查询串 `code=...&state=...`）：
   - 必须校验 `state`（若输入含 state 且与当前 `PendingLogin.state` 不一致则拒绝）；
   - 使用当前 `PendingLogin.verifier` 调用 `exchange_code` 换取 token 并落盘；
   - 完成后取消并关闭本地 1455 监听（若仍在监听）。
4. `loginCancel` 取消当前 `PendingLogin` 并立即释放 1455 监听端口。

#### 4.2.3 凭证文件格式与原子写回
路径：`<yi_agent_home>/chatgpt-oauth.json`（默认 `~/.yi-agent/chatgpt-oauth.json`），文件权限 `0600`。

```json
{
  "version": 1,
  "access_token": "eyJ...",
  "refresh_token": "rt_...",
  "id_token": "eyJ...",
  "expires_at": 1798800000,
  "account_id": "acct_...",
  "email": "user@example.com",
  "plan_type": "plus",
  "reauth_required": false,
  "reauth_reason": null,
  "updated_at": 1798796400
}
```

- JWT claims 提取：无签名校验仅 Base64URL 解码 `access_token`（若缺失再看 `id_token`）payload：
  - `account_id`：`payload["https://api.openai.com/auth"]["chatgpt_account_id"]`
  - `plan_type`：`payload["https://api.openai.com/auth"]["chatgpt_plan_type"]`
  - `email`：`payload["https://api.openai.com/profile"]["email"]` 或顶层 `payload["email"]`
- 原子写入：在同目录创建临时文件（`0600`）→ 写入 JSON → `sync_all()` → `std::fs::rename` 覆盖目标文件。

#### 4.2.4 单次轮换 `refresh_token` 并发防踩踏（`ChatgptTokenManager`）
OpenAI 的 `refresh_token` 是一次性轮换的，任意两个并发刷新请求携带同一个旧 `refresh_token` 会导致 `refresh_token_reused` 并吊销整条授权链。`ChatgptTokenManager` 采用**两级锁 + 双重检查**：

1. **进程内串行**：同一进程内所有会话、子 Agent 和 RPC 共享一个 `Arc<ChatgptTokenManager>`（通过 `OnceLock` 按 `yi_agent_home` 缓存或由调用方注入），内部持有 `tokio::sync::Mutex<()>`。
2. **跨进程串行**：在需要刷新时，通过 `libc::flock(fd, LOCK_EX)` 对 `<yi_agent_home>/chatgpt-oauth.lock` 加排他锁（放在 `tokio::task::spawn_blocking` 中避免阻塞异步运行时）。
3. **锁内双重检查（Double-Check）**：
   - 获取两级锁后，**先重读磁盘上的 `chatgpt-oauth.json`**；
   - 若磁盘凭证的 `expires_at > now + 300s`（主动刷新窗口 5 分钟），且在 `force_refresh` 场景下磁盘 `access_token != failed_access_token`，则说明已被其他协程/进程刷新完成，直接返回最新凭证，**不再调用 `/oauth/token`**；
   - 否则用当前磁盘中的 `refresh_token` 调用 `POST https://auth.openai.com/oauth/token`（JSON body：`{ "grant_type": "refresh_token", "refresh_token": "...", "client_id": "app_EMoamEEZ73f0CkXaXp7hrann" }`）；
   - 成功后合并新 token（服务端若未返回新 `refresh_token` 则保留原值）、重新解析 JWT claims 并原子写盘；
   - 若返回永久性错误码（`refresh_token_reused`、`refresh_token_expired`、`refresh_token_invalidated`、`invalid_grant`），将 `reauth_required = true` 与错误原因原子写盘，返回 `ProviderError::Auth("ChatGPT 登录已失效，请在设置中重新登录")`；
   - 临时网络/5xx 错误不标记 `reauth_required`，原样返回可重试错误。

### 4.3 ChatGPT 订阅推理协议（`yi-agent-llm::chatgpt`）

#### 4.3.1 端点与请求头
- 默认 Base URL：`https://chatgpt.com/backend-api/codex`（支持测试注入 mock URL）
- 推理路径：`POST {base_url}/responses`
- 模型目录路径：`GET {base_url}/models?client_version={client_version}`（内置默认 `client_version = "0.153.4"`）
- 必备请求头：
  - `Authorization: Bearer <access_token>`
  - `ChatGPT-Account-ID: <account_id>`（仅当 `account_id` 非空时发送）
  - `originator: codex_cli_rs`
  - `User-Agent: codex_cli_rs/0.153.4`
  - `OpenAI-Beta: responses=experimental`
  - `Accept: text/event-stream`
  - `Content-Type: application/json`

#### 4.3.2 请求体白名单与约束
`ChatgptResponsesRequest` 采用**显式白名单结构体**（不复用会序列化 `temperature`/`top_p`/`max_output_tokens` 的通用字段），确保永不发出后端拒绝的字段：

```rust
#[derive(Serialize)]
pub struct ChatgptResponsesRequest {
    pub model: String,
    pub instructions: String,
    pub input: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Reasoning>,
    pub store: bool,               // 恒为 false
    pub stream: bool,              // 恒为 true
    pub include: Vec<String>,      // 恒含 "reasoning.encrypted_content"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
}
```

关键转换规则：
1. 复用 `openai::responses::types` 的 `input` 项转换（`user` 文本/图片、`assistant` `type: "message"` + `reasoning` 加密回放 + `function_call`、`tool` `function_call_output` + 连续图片拆 user item）与 `tools` 转换；
2. `instructions` 始终为字符串（`req.system.unwrap_or_default()`），绝不在 `input` 中放入 `role: "system"` 的 message item；
3. **工具 `call_id` 长度归一化**：ChatGPT 后端限制 `call_id` ≤ 64 字符。若历史消息中的 `call_id.len() > 64`，确定性映射为 `call_<hex(sha256(id))[..40]>`，并在流式解析返回 `ToolCallStart` 时若需要可保持原值（上游新生成的 `call_id` 本身 ≤ 64，历史超长 ID 主要来自跨模型切换场景，按一致映射同时改写 `function_call.call_id` 与对应 `function_call_output.call_id` 即可配对成功）；
4. **绝不发送**：`max_output_tokens`、`temperature`、`top_p`、`metadata`、`truncation`、`user`、`previous_response_id`、`background`、`conversation`、`max_tool_calls`、`moderation`、`prompt`、`prompt_cache_retention`、`safety_identifier`、`top_logprobs`。

#### 4.3.3 流式解析、401 重试与 429 限额解析
- 流式 SSE 直接复用 `crate::openai::responses::stream::ResponsesStream`；
- **401 重试**：发送请求前调用 `token_provider.get_token(None).await?`；若响应 HTTP 401，调用 `token_provider.get_token(Some(&used_token.access_token)).await?` 强制刷新并**至多重试 1 次**；若仍 401 返回 `ProviderError::Auth`；
- **429 限额解析**：检查响应体 JSON 中的 `error.type == "usage_limit_reached"`（或顶层 `detail.type`），提取 `resets_in_seconds` 或 `resets_at`（Unix 秒），计算 `retry_after_secs` 并返回 `ProviderError::RateLimited`（附带清晰的重置时间提示）。

#### 4.3.4 模型目录拉取与回退清单
- `GET {base_url}/models?client_version=0.153.4` 响应解析顶层 `models` 数组，每项提取 `slug`（或 `id`）、`display_name`、`description`、`context_window`、`visibility`、`supported_in_api`、`priority`；
- 过滤掉 `visibility` 为 `"hide"` / `"none"` 或 `supported_in_api == Some(false)` 的项，按 `priority` 升序排列；
- 若拉取失败（网络异常/接口结构变化），返回 `is_fallback: true` 与内置默认模型列表（`gpt-5.3-codex`、`gpt-5.2-codex`、`gpt-5.2`、`gpt-5.1-codex`、`gpt-5.1-codex-mini`、`gpt-5`），确保用户仍可正常添加模型。

### 4.4 模型建模（`yi-agent-runtime::models`）

- `ModelProvider` 枚举新增变体：
  ```rust
  #[serde(rename = "openai_chatgpt")]
  OpenaiChatgpt,
  ```
  - `as_str()` 返回 `"openai_chatgpt"`；
  - `parse("openai_chatgpt")` 返回 `Some(ModelProvider::OpenaiChatgpt)`；
- 默认 Base URL 常量：`pub const OPENAI_CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";`
- `ModelEntry` 校验调整：对于 `ModelProvider::OpenaiChatgpt`，允许 `api_key` 为空字符串，且 `api_url` 为空时自动补全为 `OPENAI_CHATGPT_BASE_URL`；
- `model/test` 与 `model/probe`：
  - `model/test` 对 `openai_chatgpt` 检查凭证存在且可成功拉取 `/models`（或发一条极简 `responses` 探活），返回清晰状态；
  - `model/probe` 对 `openai_chatgpt` 暂复用 Responses 通道探测或直接从 `/models` 能力元数据读取（不走 `chat` 通道）。

### 4.5 `app-server` RPC 契约（`rpc/chatgpt_auth.rs` & `protocol_responses.rs`）

全部 6 个方法均需 `chatgpt_subscription_oauth` flag 开启，返回类型均带 `#[derive(Serialize, TS)]` 导出到 `desktop/src/lib/generated/`：

| Method | Params | Result |
|---|---|---|
| `chatgptAuth/status` | `{}` | `{ logged_in: bool, email: Option<String>, account_id_masked: Option<String>, plan_type: Option<String>, token_state: "valid" \| "expiring" \| "expired" \| "reauth_required" \| "logged_out", reauth_reason: Option<String>, login_pending: bool }` |
| `chatgptAuth/loginStart` | `{}` | `{ session_id: String, auth_url: String, callback_listening: bool }` |
| `chatgptAuth/loginSubmitCallback` | `{ session_id: String, callback_input: String }` | `ChatgptAuthStatusResult` |
| `chatgptAuth/loginCancel` | `{ session_id: Option<String> }` | `{ cancelled: bool }` |
| `chatgptAuth/logout` | `{}` | `{ logged_out: bool }` |
| `chatgptAuth/models` | `{}` | `{ models: Vec<ChatgptModelInfo>, is_fallback: bool }` |

其中 `ModelEntryView.provider` 的 TS 注解更新为：
```rust
#[ts(type = "\"anthropic\" | \"openai\" | \"openai_chatgpt\"")]
pub provider: String,
```

### 4.6 Desktop UI 设计（`desktop/src/`）

1. **实验开关感知**：`SettingsModelsTab` 通过现有 `flags/list`（或由 `SettingsDialog` 传入已加载的 flag 状态）判断 `chatgpt_subscription_oauth` 是否开启。未开启时完全不渲染 ChatGPT 订阅区块，也不在 `SettingsModelForm` 的 Provider 下拉框中展示 `openai_chatgpt`。
2. **「ChatGPT 订阅（实验）」卡片**（新组件 `desktop/src/components/ChatgptSubscriptionCard.tsx`，嵌入 `SettingsModelsTab`）：
   - 未登录状态：
     - 「Sign in with ChatGPT」主按钮：调用 `chatgptAuth/loginStart`，并通过 Tauri `openUrl` / `window.open` 打开 `auth_url`；
     - 登录等待中：每 1.5s 轮询 `chatgptAuth/status` 直到 `logged_in == true` 或取消；同时提供「取消登录」按钮和可展开的「端口被占用或未自动跳转？手动粘贴回调链接」输入框 + 提交按钮（若 `callback_listening == false` 则默认展开）；
   - 已登录状态：
     - 显示邮箱、`plan_type`（若有）、状态徽标（正常 / 需重新登录）；
     - 「拉取并添加模型」操作：调用 `chatgptAuth/models` 展示可选模型列表，点击模型旁的「添加到模型列表」一键调用 `model/upsert` 写入 `models.json`（自动填充 `provider: "openai_chatgpt"`、`name: "chatgpt/<slug>"`、`model: "<slug>"`、`api_url: ""`）；
     - 「退出登录」按钮：调用 `chatgptAuth/logout`。
3. **模型表单适配（`SettingsModelForm.tsx`）**：
   - 当 `provider === "openai_chatgpt"` 时：
     - 隐藏「API Key」和「Base URL」输入框（展示一行提示「使用当前已登录的 ChatGPT 订阅账号自动鉴权」）；
     - 隐藏「API 风格（chat / responses）」选项（固定走 Responses）；
     - 保留「名称」「模型 ID」「推理努力（Reasoning Effort）」「上下文长度」配置。

---

## 5. 测试与验收策略

### 5.1 自动化测试（纯 Mock，永不调真实外部 API）
- `yi-agent-llm`:
  - `ChatgptResponsesRequest` JSON 快照/字段断言：必含 `store: false`、`stream: true`、`include: ["reasoning.encrypted_content"]`、`instructions`；必不含 `max_output_tokens`、`temperature`、`top_p`、`metadata`、`truncation`、`user`；超长 `call_id` 归一化且 call/output 成对匹配；
  - `ChatgptProvider` + `wiremock`：验证必备 Header、SSE 正常流式输出、401 触发 `force_refresh` 并仅重试 1 次、429 `usage_limit_reached` 解析 `resets_in_seconds`/`resets_at`、模型目录解析与过滤逻辑。
- `yi-agent-runtime`:
  - PKCE S256 向量校验、authorize URL 参数校验、回调 URL / `code#state` 解析；
  - 凭证文件原子读写 + Unix `0600` 权限校验 + JWT claims 提取；
  - `ChatgptTokenManager` 并发刷新测试：10 个并发任务同时命中过期 token 时，mock `/oauth/token` 仅被调用 1 次；遇到 `refresh_token_reused` 写入 `reauth_required = true`；
  - `ModelProvider::OpenaiChatgpt` 序列化/反序列化与 `models.json` 兼容测试。
- `yi-agent-app-server`:
  - `chatgpt_subscription_oauth` 开关关闭时 6 个 `chatgptAuth/*` RPC 及 `model/upsert(openai_chatgpt)` 均被拒绝；
  - 开关开启时 `status` / `loginStart` / `loginSubmitCallback` / `loginCancel` / `logout` / `models` 端到端 mock 测试；
  - `just bindings-check` 验证 TS 生成文件零 diff。
- `desktop`:
  - `just desktop-check`（tsc + vitest + lint）全绿，含 `ChatgptSubscriptionCard` 和 `SettingsModelForm` 条件渲染单测。

### 5.2 人工真机验收
1. 本地 dev 构建启动 Desktop → 「设置 → 实验功能」开启 `chatgpt_subscription_oauth`；
2. 进入「设置 → 模型」→ 点击「Sign in with ChatGPT」→ 浏览器完成登录并自动回跳；
3. 拉取订阅模型列表，一键添加模型并设为默认；
4. 新建会话完成多轮对话 + 工具调用 + 推理摘要展示；确认 `~/.codex/auth.json` 未被修改，Mac 上 Codex App 仍正常工作。
