//! ChatGPT 订阅 OAuth 与模型目录的裸 HTTP 调用。
//!
//! 只做「发一次请求 + 解析响应」，不含令牌存储、加锁与刷新编排（那些在
//! `yi-agent-runtime::chatgpt_oauth`）。
//!
//! 安全约定：本模块的返回错误**永不包含** `access_token` / `refresh_token` /
//! `id_token` / 授权码 / `code_verifier` 的明文，也永不打印请求体。

use std::time::Duration;

/// OAuth 端点与模型目录的请求超时。两者都是「用户正在等一次交互」的短请求，
/// 30s 足够覆盖慢网络，又不至于让设置页转圈几分钟。
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// 上游要求的 `originator` 标识。
const ORIGINATOR: &str = "codex_cli_rs";

/// ChatGPT 令牌响应的形状（换码与刷新共用）。
///
/// 与 [`crate::chatgpt::ChatgptAccessToken`] 一样，`Debug` 手写实现脱敏所有令牌字段。
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthTokenResponse {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub expires_in: u64,
}

impl std::fmt::Debug for OAuthTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthTokenResponse")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("id_token", &self.id_token.as_ref().map(|_| "<redacted>"))
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

/// 刷新失败的两类归因：永久失效只能重新登录，临时错误可以重试。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OAuthRefreshError {
    /// 上游明确判定这条授权链已死（`refresh_token` 被复用/过期/吊销，或
    /// `invalid_grant`）。`code` 是上游错误码（如 `refresh_token_reused`），
    /// `message` 已脱敏，可安全落盘到 `reauth_reason` 或展示给用户。
    Permanent { code: String, message: String },
    /// 网络异常、5xx、限流等可重试错误；不标记 `reauth_required`。
    Transient(String),
}

impl std::fmt::Display for OAuthRefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Permanent { code, message } => {
                write!(f, "refresh permanently failed ({code}): {message}")
            }
            Self::Transient(message) => write!(f, "refresh transiently failed: {message}"),
        }
    }
}

impl std::error::Error for OAuthRefreshError {}

/// 模型目录里的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatgptModelDescriptor {
    pub slug: String,
    pub display_name: String,
    pub description: Option<String>,
    pub context_window: Option<u32>,
    pub priority: i32,
}

/// 用授权码换令牌：`POST token_url`，`application/x-www-form-urlencoded`。
///
/// 表单里含授权码与 `code_verifier`，因此错误信息一律经过脱敏，且绝不打印请求体。
pub async fn exchange_authorization_code(
    token_url: &str,
    client_id: &str,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> Result<OAuthTokenResponse, String> {
    let secrets = [code, code_verifier];
    let client = build_client(token_url)?;

    let response = client
        .post(token_url)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code),
            ("code_verifier", code_verifier),
            ("redirect_uri", redirect_uri),
        ])
        .send()
        .await
        .map_err(|e| {
            format!(
                "token exchange request failed: {}",
                redact(&e.to_string(), &secrets)
            )
        })?;

    read_token_response("token exchange", response, &secrets).await
}

/// 用 `refresh_token` 换新令牌：`POST token_url`，JSON body。
///
/// 错误按「授权链是否已死」分类：命中 [`PERMANENT_REFRESH_CODES`] 报
/// [`OAuthRefreshError::Permanent`]（调用方据此写 `reauth_required`），其余一律
/// [`OAuthRefreshError::Transient`]（可重试）。
pub async fn refresh_oauth_token(
    token_url: &str,
    client_id: &str,
    refresh_token: &str,
) -> Result<OAuthTokenResponse, OAuthRefreshError> {
    let secrets = [refresh_token];
    let client = build_client(token_url).map_err(OAuthRefreshError::Transient)?;

    let response = client
        .post(token_url)
        .json(&serde_json::json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
            "client_id": client_id,
        }))
        .send()
        .await
        .map_err(|e| {
            OAuthRefreshError::Transient(format!(
                "token refresh request failed: {}",
                redact(&e.to_string(), &secrets)
            ))
        })?;

    let status = response.status();
    let body = response.text().await.map_err(|e| {
        OAuthRefreshError::Transient(format!(
            "token refresh response unreadable: {}",
            redact(&e.to_string(), &secrets)
        ))
    })?;

    if !status.is_success() {
        let (code, detail) = error_detail(&body, &secrets);
        return Err(match code {
            Some(code) if is_permanent_refresh_code(&code) => OAuthRefreshError::Permanent {
                code,
                message: detail,
            },
            _ => OAuthRefreshError::Transient(format!(
                "token refresh failed with HTTP {}: {detail}",
                status.as_u16()
            )),
        });
    }

    parse_token_response(&body, &secrets).map_err(OAuthRefreshError::Transient)
}

/// 拉取 ChatGPT 订阅可用模型目录：`GET {base_url}/models?client_version=...`。
///
/// 过滤不可见（`visibility` 为 `hide`/`none`）与 API 不支持的模型，按 `priority`
/// 升序返回（同优先级保持服务端顺序）。
pub async fn fetch_chatgpt_models(
    base_url: &str,
    access_token: &str,
    account_id: Option<&str>,
    client_version: &str,
) -> Result<Vec<ChatgptModelDescriptor>, String> {
    let secrets = [access_token];
    let client = build_client(base_url)?;
    let url = format!("{}/models", base_url.trim_end_matches('/'));

    let mut request = client
        .get(url)
        .query(&[("client_version", client_version)])
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {access_token}"),
        )
        .header("originator", ORIGINATOR)
        .header(
            reqwest::header::USER_AGENT,
            format!("{ORIGINATOR}/{client_version}"),
        );
    if let Some(account_id) = account_id.map(str::trim).filter(|a| !a.is_empty()) {
        request = request.header("ChatGPT-Account-ID", account_id);
    }

    let response = request.send().await.map_err(|e| {
        format!(
            "models request failed: {}",
            redact(&e.to_string(), &secrets)
        )
    })?;

    let status = response.status();
    let body = response.text().await.map_err(|e| {
        format!(
            "models response unreadable: {}",
            redact(&e.to_string(), &secrets)
        )
    })?;

    if !status.is_success() {
        let (_, detail) = error_detail(&body, &secrets);
        return Err(format!(
            "models request failed with HTTP {}: {detail}",
            status.as_u16()
        ));
    }

    let envelope: ModelsEnvelope = serde_json::from_str(&body).map_err(|e| {
        format!(
            "models response is not the expected JSON: {}",
            redact(&e.to_string(), &secrets)
        )
    })?;

    let mut models: Vec<ChatgptModelDescriptor> = envelope
        .models
        .into_iter()
        .filter(|m| !is_hidden(m.visibility.as_deref()))
        .filter(|m| m.supported_in_api != Some(false))
        .filter_map(ChatgptModelDescriptor::from_wire)
        .collect();
    // 稳定排序：同优先级的模型保持服务端给的相对顺序。
    models.sort_by_key(|m| m.priority);
    Ok(models)
}

/// 拉取失败时的内置回退清单，保证「登录成功但目录接口挂了」时用户仍能添加模型。
///
/// `priority` 与返回顺序一致（升序），这样排序后的顺序与这里写的一致。
pub fn fallback_chatgpt_models() -> Vec<ChatgptModelDescriptor> {
    const FALLBACK: [(&str, &str); 6] = [
        ("gpt-5.3-codex", "GPT-5.3 Codex"),
        ("gpt-5.2-codex", "GPT-5.2 Codex"),
        ("gpt-5.2", "GPT-5.2"),
        ("gpt-5.1-codex", "GPT-5.1 Codex"),
        ("gpt-5.1-codex-mini", "GPT-5.1 Codex Mini"),
        ("gpt-5", "GPT-5"),
    ];

    FALLBACK
        .into_iter()
        .enumerate()
        .map(|(i, (slug, display_name))| ChatgptModelDescriptor {
            slug: slug.to_string(),
            display_name: display_name.to_string(),
            description: None,
            context_window: None,
            priority: i32::try_from(i).unwrap_or(i32::MAX),
        })
        .collect()
}

/// 刷新错误里判定「授权链已死」的上游错误码。
const PERMANENT_REFRESH_CODES: [&str; 4] = [
    "refresh_token_reused",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "invalid_grant",
];

/// 上游未返回 `expires_in` 时的保守默认值（OpenAI access token 的典型寿命）。
const DEFAULT_EXPIRES_IN_SECS: u64 = 3600;

/// 上游未返回 `priority` 时的排序权重：排在常见优先级（0..=10）之后。
const DEFAULT_PRIORITY: i32 = 1000;

/// 错误描述的最大字符数：既够定位问题，又不会把整段上游 HTML 塞进 UI。
const MAX_ERROR_DETAIL_CHARS: usize = 200;

fn is_permanent_refresh_code(code: &str) -> bool {
    PERMANENT_REFRESH_CODES
        .iter()
        .any(|known| known.eq_ignore_ascii_case(code))
}

fn is_hidden(visibility: Option<&str>) -> bool {
    matches!(
        visibility.map(str::trim),
        Some(v) if v.eq_ignore_ascii_case("hide") || v.eq_ignore_ascii_case("none")
    )
}

fn build_client(url: &str) -> Result<reqwest::Client, String> {
    crate::http::shared_client(origin_key(url), HTTP_TIMEOUT)
        .map_err(|e| format!("failed to build HTTP client: {e}"))
}

/// 读一个令牌端点响应：非 2xx 转成一句脱敏后的错误，2xx 解析令牌。
async fn read_token_response(
    what: &str,
    response: reqwest::Response,
    secrets: &[&str],
) -> Result<OAuthTokenResponse, String> {
    let status = response.status();
    let body = response.text().await.map_err(|e| {
        format!(
            "{what} response unreadable: {}",
            redact(&e.to_string(), secrets)
        )
    })?;

    if !status.is_success() {
        let (_, detail) = error_detail(&body, secrets);
        return Err(format!(
            "{what} failed with HTTP {}: {detail}",
            status.as_u16()
        ));
    }

    parse_token_response(&body, secrets)
}

fn parse_token_response(body: &str, secrets: &[&str]) -> Result<OAuthTokenResponse, String> {
    let wire: TokenWire = serde_json::from_str(body).map_err(|e| {
        format!(
            "token response is not the expected JSON: {}",
            redact(&e.to_string(), secrets)
        )
    })?;

    let access_token = wire
        .access_token
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "token response did not contain access_token".to_string())?;

    Ok(OAuthTokenResponse {
        access_token,
        refresh_token: wire.refresh_token.filter(|t| !t.is_empty()),
        id_token: wire.id_token.filter(|t| !t.is_empty()),
        expires_in: wire.expires_in.unwrap_or(DEFAULT_EXPIRES_IN_SECS),
    })
}

/// 从错误响应体里抽出 `(错误码, 一句脱敏描述)`。
///
/// 同时兼容 `{"error":"code","error_description":"..."}`、顶层 `message` 与嵌套
/// `{"error":{"code":"...","message":"..."}}` 三种形状；解析不出来时退化为
/// 「没有细节」，而不是把原始响应体整段抛给上层。
fn error_detail(body: &str, secrets: &[&str]) -> (Option<String>, String) {
    let Ok(parsed) = serde_json::from_str::<ErrorBody>(body) else {
        return (None, "no error detail".to_string());
    };

    let (code, nested_message) = match parsed.error {
        Some(ErrorField::Code(code)) => (Some(code), None),
        Some(ErrorField::Object {
            code,
            message,
            kind,
        }) => (code.or(kind), message),
        None => (None, None),
    };
    let message = parsed
        .error_description
        .or(nested_message)
        .or(parsed.message)
        .unwrap_or_default();

    let detail = match &code {
        Some(code) if !message.is_empty() => format!("{code}: {message}"),
        Some(code) => code.clone(),
        None if !message.is_empty() => message,
        None => "no error detail".to_string(),
    };

    let detail = redact(&detail, secrets);
    (code, truncate(&detail, MAX_ERROR_DETAIL_CHARS))
}

/// 把已知凭据从文本里抹掉：上游若在错误描述里回显了我们发过去的令牌，也不能
/// 让它顺着错误串流进日志或 UI。
fn redact(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if !secret.is_empty() && out.contains(secret) {
            out = out.replace(secret, "[redacted]");
        }
    }
    out
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

/// `shared_client` 的缓存键：只取 `scheme://host[:port]`，这样 `.../oauth/token`
/// 与 `.../models` 落在同一个连接池里，而不是各建一条。
fn origin_key(url: &str) -> &str {
    let after_scheme = url.find("://").map_or(0, |i| i + 3);
    match url[after_scheme..].find('/') {
        Some(i) => &url[..after_scheme + i],
        None => url,
    }
}

/// 令牌端点响应里我们关心的字段；缺失/空串一律当「没给」。
#[derive(serde::Deserialize)]
struct TokenWire {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

#[derive(serde::Deserialize)]
struct ModelsEnvelope {
    #[serde(default)]
    models: Vec<ModelWire>,
}

/// 模型目录响应里的一项。`display_name` / `priority` 缺失是真实存在的形状
/// （隐藏模型就只给 `slug`），因此全部按 `Option` 收，再用兜底值补齐。
#[derive(serde::Deserialize)]
struct ModelWire {
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    context_window: Option<u32>,
    #[serde(default)]
    visibility: Option<String>,
    #[serde(default)]
    supported_in_api: Option<bool>,
    #[serde(default)]
    priority: Option<i32>,
}

impl ChatgptModelDescriptor {
    /// 既没有 `slug` 也没有 `id` 的条目没有可调用的模型名，直接丢弃（返回 `None`）。
    fn from_wire(wire: ModelWire) -> Option<Self> {
        let slug = wire
            .slug
            .filter(|s| !s.is_empty())
            .or_else(|| wire.id.filter(|s| !s.is_empty()))?;
        let display_name = wire
            .display_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| slug.clone());
        Some(Self {
            slug,
            display_name,
            description: wire.description.filter(|s| !s.is_empty()),
            context_window: wire.context_window,
            priority: wire.priority.unwrap_or(DEFAULT_PRIORITY),
        })
    }
}

#[derive(serde::Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: Option<ErrorField>,
    #[serde(default)]
    error_description: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// `error` 字段既可能是字符串码，也可能是 `{ code, message }` 对象。
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum ErrorField {
    Code(String),
    Object {
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        message: Option<String>,
        /// 有些网关用 `type` 而不是 `code` 承载错误码。
        #[serde(default, rename = "type")]
        kind: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn refresh_classifies_reused_token_as_permanent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "refresh_token_reused",
                "error_description": "refresh token has already been used"
            })))
            .mount(&server)
            .await;

        let err = refresh_oauth_token(
            &format!("{}/oauth/token", server.uri()),
            "app_test",
            "rt_old",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, OAuthRefreshError::Permanent { ref code, .. } if code == "refresh_token_reused")
        );
    }

    #[tokio::test]
    async fn fetch_models_filters_hidden_and_unsupported() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [
                    { "slug": "gpt-5.2-codex", "display_name": "GPT-5.2 Codex", "visibility": "list", "supported_in_api": true, "priority": 2, "context_window": 400000 },
                    { "slug": "hidden-model", "visibility": "hide", "supported_in_api": true, "priority": 1 },
                    { "slug": "no-api-model", "visibility": "list", "supported_in_api": false, "priority": 0 },
                    { "slug": "gpt-5.3-codex", "display_name": "GPT-5.3 Codex", "visibility": "list", "supported_in_api": true, "priority": 1 }
                ]
            })))
            .mount(&server)
            .await;

        let models = fetch_chatgpt_models(&server.uri(), "tok", Some("acct_1"), "0.153.4")
            .await
            .unwrap();
        let slugs: Vec<&str> = models.iter().map(|m| m.slug.as_str()).collect();
        assert_eq!(slugs, vec!["gpt-5.3-codex", "gpt-5.2-codex"]);
    }

    // ---- 刷新：成功路径与错误归因 ------------------------------------------

    #[tokio::test]
    async fn refresh_posts_json_body_and_parses_tokens() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_json(json!({
                "grant_type": "refresh_token",
                "refresh_token": "rt_old",
                "client_id": "app_test"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at_new",
                "refresh_token": "rt_new",
                "id_token": "id_new",
                "expires_in": 3600
            })))
            .expect(1)
            .mount(&server)
            .await;

        let tokens = refresh_oauth_token(
            &format!("{}/oauth/token", server.uri()),
            "app_test",
            "rt_old",
        )
        .await
        .unwrap();
        assert_eq!(tokens.access_token, "at_new");
        assert_eq!(tokens.refresh_token.as_deref(), Some("rt_new"));
        assert_eq!(tokens.id_token.as_deref(), Some("id_new"));
        assert_eq!(tokens.expires_in, 3600);
    }

    #[tokio::test]
    async fn refresh_defaults_missing_expires_in() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "access_token": "at_only" })),
            )
            .mount(&server)
            .await;

        let tokens = refresh_oauth_token(
            &format!("{}/oauth/token", server.uri()),
            "app_test",
            "rt_old",
        )
        .await
        .unwrap();
        assert_eq!(tokens.expires_in, 3600);
        assert!(tokens.refresh_token.is_none());
    }

    #[tokio::test]
    async fn refresh_classifies_unknown_error_as_transient() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(503).set_body_json(json!({ "error": "server_error" })),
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
        match err {
            OAuthRefreshError::Transient(message) => {
                assert!(
                    message.contains("503"),
                    "message should name the status: {message}"
                );
            }
            other => panic!("expected Transient, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn refresh_classifies_nested_error_code_as_permanent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": { "code": "invalid_grant", "message": "grant is no longer valid" }
            })))
            .mount(&server)
            .await;

        let err = refresh_oauth_token(
            &format!("{}/oauth/token", server.uri()),
            "app_test",
            "rt_old",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, OAuthRefreshError::Permanent { ref code, .. } if code == "invalid_grant")
        );
    }

    #[tokio::test]
    async fn refresh_error_never_contains_refresh_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "refresh_token_reused",
                "error_description": "refresh token rt_secret_value was already rotated"
            })))
            .mount(&server)
            .await;

        let err = refresh_oauth_token(
            &format!("{}/oauth/token", server.uri()),
            "app_test",
            "rt_secret_value",
        )
        .await
        .unwrap_err();
        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains("rt_secret_value"),
            "refresh token leaked into error: {rendered}"
        );
    }

    // ---- 换码 --------------------------------------------------------------

    #[tokio::test]
    async fn exchange_posts_form_body_and_parses_tokens() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("grant_type=authorization_code"))
            .and(body_string_contains("client_id=app_test"))
            .and(body_string_contains("code=auth_code_1"))
            .and(body_string_contains("code_verifier=verifier_1"))
            .and(body_string_contains(
                "redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at_exchanged",
                "refresh_token": "rt_exchanged",
                "id_token": "id_exchanged",
                "expires_in": 8640
            })))
            .expect(1)
            .mount(&server)
            .await;

        let tokens = exchange_authorization_code(
            &format!("{}/oauth/token", server.uri()),
            "app_test",
            "auth_code_1",
            "verifier_1",
            "http://127.0.0.1:1455/auth/callback",
        )
        .await
        .unwrap();
        assert_eq!(tokens.access_token, "at_exchanged");
        assert_eq!(tokens.refresh_token.as_deref(), Some("rt_exchanged"));
        assert_eq!(tokens.id_token.as_deref(), Some("id_exchanged"));
        assert_eq!(tokens.expires_in, 8640);
    }

    #[tokio::test]
    async fn exchange_reports_upstream_failure_without_leaking_code() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "invalid_grant",
                "error_description": "code auth_code_secret is malformed"
            })))
            .mount(&server)
            .await;

        let err = exchange_authorization_code(
            &format!("{}/oauth/token", server.uri()),
            "app_test",
            "auth_code_secret",
            "verifier_secret",
            "http://127.0.0.1:1455/auth/callback",
        )
        .await
        .unwrap_err();
        assert!(err.contains("400"), "error should name the status: {err}");
        assert!(
            err.contains("invalid_grant"),
            "error should name the code: {err}"
        );
        assert!(!err.contains("auth_code_secret"), "code leaked: {err}");
        assert!(!err.contains("verifier_secret"), "verifier leaked: {err}");
    }

    // ---- 模型目录 ----------------------------------------------------------

    #[tokio::test]
    async fn fetch_models_sends_codex_headers() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "models": [] })))
            .mount(&server)
            .await;

        let models = fetch_chatgpt_models(&server.uri(), "tok", Some("acct_1"), "0.153.4")
            .await
            .unwrap();
        assert!(models.is_empty());

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        assert_eq!(
            req.headers.get("authorization").unwrap().to_str().unwrap(),
            "Bearer tok"
        );
        assert_eq!(
            req.headers
                .get("chatgpt-account-id")
                .unwrap()
                .to_str()
                .unwrap(),
            "acct_1"
        );
        assert_eq!(
            req.headers.get("originator").unwrap().to_str().unwrap(),
            "codex_cli_rs"
        );
        assert_eq!(
            req.headers.get("user-agent").unwrap().to_str().unwrap(),
            "codex_cli_rs/0.153.4"
        );
        assert_eq!(req.url.query(), Some("client_version=0.153.4"));
    }

    #[tokio::test]
    async fn fetch_models_omits_account_id_when_absent() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "models": [] })))
            .mount(&server)
            .await;

        fetch_chatgpt_models(&server.uri(), "tok", None, "0.153.4")
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        assert!(
            requests[0].headers.get("chatgpt-account-id").is_none(),
            "account id header must be omitted when account_id is None"
        );
    }

    #[tokio::test]
    async fn fetch_models_accepts_id_alias_and_sorts_by_priority() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [
                    { "id": "gpt-5", "visibility": "list", "priority": 30 },
                    { "slug": "gpt-5.1-codex", "display_name": "GPT-5.1 Codex", "visibility": "none", "priority": 1 },
                    { "slug": "gpt-5.2", "display_name": "GPT-5.2", "visibility": "list", "priority": 10, "description": "balanced" }
                ]
            })))
            .mount(&server)
            .await;

        let models = fetch_chatgpt_models(&server.uri(), "tok", None, "0.153.4")
            .await
            .unwrap();
        let slugs: Vec<&str> = models.iter().map(|m| m.slug.as_str()).collect();
        assert_eq!(slugs, vec!["gpt-5.2", "gpt-5"]);
        assert_eq!(models[0].description.as_deref(), Some("balanced"));
        assert_eq!(models[0].priority, 10);
        // 缺 display_name 时回退为 slug，列表不会渲染出空标题。
        assert_eq!(models[1].display_name, "gpt-5");
    }

    #[tokio::test]
    async fn fetch_models_error_never_leaks_access_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({
                "error": {
                    "code": "invalid_api_key",
                    "message": "token at_secret_value is not valid"
                }
            })))
            .mount(&server)
            .await;

        let err = fetch_chatgpt_models(&server.uri(), "at_secret_value", None, "0.153.4")
            .await
            .unwrap_err();
        assert!(err.contains("401"), "error should name the status: {err}");
        assert!(
            !err.contains("at_secret_value"),
            "access token leaked: {err}"
        );
    }

    #[tokio::test]
    async fn fetch_models_rejects_non_json_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>not json</html>"))
            .mount(&server)
            .await;

        let err = fetch_chatgpt_models(&server.uri(), "tok", None, "0.153.4")
            .await
            .unwrap_err();
        assert!(
            err.contains("JSON"),
            "error should name the parse failure: {err}"
        );
    }

    // ---- 回退清单与内部工具 -------------------------------------------------

    #[test]
    fn fallback_models_are_offered_in_stable_order() {
        let slugs: Vec<String> = fallback_chatgpt_models()
            .into_iter()
            .map(|m| m.slug)
            .collect();
        assert_eq!(
            slugs,
            vec![
                "gpt-5.3-codex",
                "gpt-5.2-codex",
                "gpt-5.2",
                "gpt-5.1-codex",
                "gpt-5.1-codex-mini",
                "gpt-5",
            ]
        );
        let priorities: Vec<i32> = fallback_chatgpt_models()
            .iter()
            .map(|m| m.priority)
            .collect();
        assert!(
            priorities.windows(2).all(|w| w[0] < w[1]),
            "priorities must ascend so the list order is stable after sorting: {priorities:?}"
        );
    }

    #[test]
    fn debug_output_redacts_token_material() {
        let token = crate::chatgpt::ChatgptAccessToken {
            access_token: "at_secret_value".into(),
            account_id: Some("acct_1".into()),
        };
        let rendered = format!("{token:?}");
        assert!(!rendered.contains("at_secret_value"), "leaked: {rendered}");
        assert!(
            rendered.contains("acct_1"),
            "account id is not a secret: {rendered}"
        );

        let response = OAuthTokenResponse {
            access_token: "at_secret_value".into(),
            refresh_token: Some("rt_secret_value".into()),
            id_token: Some("id_secret_value".into()),
            expires_in: 60,
        };
        let rendered = format!("{response:?}");
        assert!(!rendered.contains("at_secret_value"), "leaked: {rendered}");
        assert!(!rendered.contains("rt_secret_value"), "leaked: {rendered}");
        assert!(!rendered.contains("id_secret_value"), "leaked: {rendered}");
    }

    #[test]
    fn origin_key_keeps_scheme_and_host_only() {
        assert_eq!(
            origin_key("https://auth.openai.com/oauth/token"),
            "https://auth.openai.com"
        );
        assert_eq!(
            origin_key("http://127.0.0.1:1234/oauth/token"),
            "http://127.0.0.1:1234"
        );
        assert_eq!(origin_key("https://chatgpt.com"), "https://chatgpt.com");
    }
}
