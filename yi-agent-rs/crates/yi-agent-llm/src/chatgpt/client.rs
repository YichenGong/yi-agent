//! ChatGPT 订阅（Codex 后端）的推理客户端。
//!
//! 一次调用 = `POST {base_url}/responses`（SSE）。令牌只从 [`TokenProvider`] 取，
//! 并且只出现在 `Authorization` 头里；`401` 时强制刷新并**至多重试一次**，
//! `429` 时解析用量上限的重置时间并归为 [`ProviderError::RateLimited`]。

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::Value;
use yi_agent_core::{Provider, ProviderError, ProviderEvent, ProviderRequest};

use crate::chatgpt::request::{ChatgptResponsesRequest, chatgpt_responses_request_from};
use crate::chatgpt::token::{ChatgptAccessToken, TokenProvider};
use crate::openai::responses::stream::ResponsesStream;

/// 订阅（Codex 后端）推理端点默认地址。
pub const DEFAULT_CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";

/// Codex CLI 客户端版本，`User-Agent` 拼成 `codex_cli_rs/<version>`。
const DEFAULT_CLIENT_VERSION: &str = "0.153.4";

/// 默认（连接 + 读空闲）超时；与正式对话同一真源。
const DEFAULT_TIMEOUT_SECS: u64 = yi_agent_core::agent::DEFAULT_STREAM_TIMEOUT_SECS;

/// 构造 [`ChatgptProvider`] 的选项。
///
/// `token_provider` 没有天然默认值（真实实现要读磁盘凭据），
/// [`Default`](ChatgptProviderOpts::default) 里给的是一个「任何调用都报错」的
/// 替身——忘记注入令牌来源会立刻失败，而不是悄悄发出无鉴权请求。
pub struct ChatgptProviderOpts {
    pub base_url: Option<String>,
    pub token_provider: Arc<dyn TokenProvider>,
    pub timeout: Option<Duration>,
    pub reasoning_effort: Option<String>,
    pub client_version: Option<String>,
}

impl Default for ChatgptProviderOpts {
    fn default() -> Self {
        Self {
            base_url: None,
            token_provider: Arc::new(UnconfiguredTokenProvider),
            timeout: None,
            reasoning_effort: None,
            client_version: None,
        }
    }
}

/// 缺省 `TokenProvider`：不做任何网络/磁盘 IO，一律返回 [`ProviderError::Auth`]。
struct UnconfiguredTokenProvider;

#[async_trait]
impl TokenProvider for UnconfiguredTokenProvider {
    async fn get_token(
        &self,
        _failed_access_token: Option<&str>,
    ) -> Result<ChatgptAccessToken, ProviderError> {
        Err(ProviderError::Auth(
            "no chatgpt token provider configured".to_owned(),
        ))
    }
}

/// ChatGPT 订阅（Codex 后端）provider。
///
/// 与 [`crate::openai::client::OpenaiProvider`] 不同，它不持有 `api_key`：
/// 每个请求都从 [`TokenProvider`] 取令牌，因此令牌轮换对同一会话透明。
pub struct ChatgptProvider {
    client: reqwest::Client,
    base_url: String,
    token_provider: Arc<dyn TokenProvider>,
    timeout: Duration,
    /// resolve 后的权威 effort：请求未显式指定时由它补入。
    reasoning_effort: Option<String>,
    client_version: String,
}

impl std::fmt::Debug for ChatgptProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 绝不 `{:?}` 令牌来源：实现里可能握着明文 access/refresh token。
        f.debug_struct("ChatgptProvider")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("client_version", &self.client_version)
            .finish_non_exhaustive()
    }
}

/// 一次 `POST /responses` 的结果分类。
enum SendOutcome {
    /// 2xx：直接读 SSE 流。
    Stream(BoxStream<'static, ProviderEvent>),
    /// 401：调用方可以换令牌重试一次。
    Unauthorized,
    /// 其余非 2xx，body 已读出。
    Failed {
        status: u16,
        body: String,
        retry_after_secs: Option<u64>,
    },
}

impl ChatgptProvider {
    /// 构造 provider。
    ///
    /// `base_url` 缺省为 [`DEFAULT_CHATGPT_BASE_URL`]；末尾的 `/` 会被归一化掉，
    /// 因为请求路径由 `{base_url}/responses` 直接拼接。
    pub fn new(opts: ChatgptProviderOpts) -> Result<Self, ProviderError> {
        let base_url = opts
            .base_url
            .unwrap_or_else(|| DEFAULT_CHATGPT_BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string();

        let timeout = opts
            .timeout
            .unwrap_or_else(|| Duration::from_secs(DEFAULT_TIMEOUT_SECS));

        // 与 openai/anthropic 同池：连接与「无输出」各有时限，但持续输出的流
        // 不设总期限（`.timeout()` 会在超时处把长回答硬砍断）。
        let client = crate::http::shared_client(&base_url, timeout)
            .map_err(|e| ProviderError::Network(format!("failed to build HTTP client: {e}")))?;

        Ok(Self {
            client,
            base_url,
            token_provider: opts.token_provider,
            timeout,
            reasoning_effort: opts.reasoning_effort,
            client_version: opts
                .client_version
                .unwrap_or_else(|| DEFAULT_CLIENT_VERSION.to_string()),
        })
    }

    /// 内部 client 的只读访问，供测试断言连接复用。
    #[doc(hidden)]
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// `User-Agent` 值：`codex_cli_rs/<client_version>`。
    fn user_agent(&self) -> String {
        format!("codex_cli_rs/{}", self.client_version)
    }

    /// 发一次 `POST {base_url}/responses`。
    ///
    /// 令牌只进 `Authorization` 头，绝不进 URL / 日志 / 错误消息。401 不在这里
    /// 重试：是否换令牌重投由 [`Provider::call_stream`] 决定（至多一次）。
    async fn send_once(
        &self,
        token: &ChatgptAccessToken,
        body: &ChatgptResponsesRequest,
    ) -> Result<SendOutcome, ProviderError> {
        let url = format!("{}/responses", self.base_url);
        let mut builder = crate::auth::openai_bearer(self.client.post(&url), &token.access_token)
            .header("originator", "codex_cli_rs")
            .header("User-Agent", self.user_agent())
            .header("OpenAI-Beta", "responses=experimental")
            .header("Accept", "text/event-stream")
            .header("content-type", "application/json");
        if let Some(account_id) = token.account_id.as_deref().filter(|id| !id.is_empty()) {
            builder = builder.header("ChatGPT-Account-ID", account_id);
        }

        let resp = match builder.json(body).send().await {
            Ok(resp) => resp,
            Err(e) => {
                // `reqwest::Error` 只带 URL 与传输层信息，不含请求头。
                tracing::warn!(provider = "chatgpt", error = %e, "request failed");
                return Err(ProviderError::Network(e.to_string()));
            }
        };

        let status = resp.status();
        tracing::info!(provider = "chatgpt", %status, "response received");

        if status.is_success() {
            let byte_stream = resp.bytes_stream();
            let stream: BoxStream<'static, ProviderEvent> = ResponsesStream::new(byte_stream)
                .map(|item| item.unwrap_or_else(ProviderEvent::StreamError))
                .boxed();
            return Ok(SendOutcome::Stream(latch_terminal(stream)));
        }

        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Ok(SendOutcome::Unauthorized);
        }

        tracing::warn!(provider = "chatgpt", %status, "error response");
        // 头必须在 `text()` 消费响应之前读。
        let retry_after_secs = crate::openai::error::parse_retry_after_secs(resp.headers());
        let body_text = resp.text().await.unwrap_or_default();
        Ok(SendOutcome::Failed {
            status: status.as_u16(),
            body: body_text,
            retry_after_secs,
        })
    }

    /// 把非 2xx 的 status + body 归到 [`ProviderError`]。
    ///
    /// 429 单独处理：`usage_limit_reached` 的重置时间只用于日志提示（错误变体
    /// 本身不携带字段），因此重试编排看得到的是 `RateLimited`。
    fn classify_status(
        &self,
        status: u16,
        body: &str,
        retry_after_secs: Option<u64>,
    ) -> ProviderError {
        if status == 429 {
            let reset_secs = parse_usage_limit_reset(body, unix_now_secs());
            if is_usage_limit_reached(body) || reset_secs.is_some() {
                match reset_secs {
                    Some(secs) => tracing::warn!(
                        provider = "chatgpt",
                        resets_in_seconds = secs,
                        "chatgpt usage limit reached"
                    ),
                    None => tracing::warn!(provider = "chatgpt", "chatgpt usage limit reached"),
                }
            } else {
                tracing::warn!(provider = "chatgpt", "chatgpt rate limited");
            }
            return ProviderError::RateLimited;
        }
        crate::openai::error::map_status_error_with_retry_after(status, body, retry_after_secs)
    }
}

/// 终止闩锁：`Stop` / `StreamError` 之后不再放行任何事件（`Usage` 例外——上游
/// 可能在 `Stop` 之后补一帧用量）。
///
/// 与 `openai::client` 的同名语义保持一致：没有这道闩锁，一次失败的流可能在下游
/// 已经收口之后继续产出碎片，把半截回答伪装成完整回答。
fn latch_terminal(stream: BoxStream<'static, ProviderEvent>) -> BoxStream<'static, ProviderEvent> {
    stream
        .scan(Some(()), |state, event| {
            let yield_event = state.is_some();
            if matches!(
                event,
                ProviderEvent::Stop { .. } | ProviderEvent::StreamError(_)
            ) {
                *state = None;
            }
            let yield_event = yield_event || matches!(event, ProviderEvent::Usage(_));
            std::future::ready(if yield_event { Some(event) } else { None })
        })
        .boxed()
}

/// 从 429 响应体里算出「距离额度重置还有多少秒」。
///
/// 两种形态都认：`resets_in_seconds`（相对秒数，原样返回）优先，其次
/// `resets_at`（Unix 秒时间戳，减去 `now_secs`，已过期回落为 0）；两者都可以
/// 直接挂在顶层，或裹在 `error` 对象里（Codex 后端用后者）。取不到/不是数字时
/// 返回 `None`。
pub fn parse_usage_limit_reset(body: &str, now_secs: u64) -> Option<u64> {
    let value: Value = serde_json::from_str(body).ok()?;
    if let Some(secs) = field_u64(&value, "resets_in_seconds") {
        return Some(secs);
    }
    field_u64(&value, "resets_at").map(|at| at.saturating_sub(now_secs))
}

/// 响应体是否声明了「用量上限已触顶」（结构化字段，不做自由文本匹配）。
fn is_usage_limit_reached(body: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    ["type", "code"].iter().any(|key| {
        let field = value
            .get("error")
            .and_then(|error| error.get(key))
            .or_else(|| value.get(key))
            .and_then(Value::as_str);
        field.is_some_and(|code| code.eq_ignore_ascii_case("usage_limit_reached"))
    })
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn field_u64(value: &Value, key: &str) -> Option<u64> {
    value
        .get("error")
        .and_then(|error| error.get(key))
        .or_else(|| value.get(key))
        .and_then(Value::as_u64)
}

#[async_trait]
impl Provider for ChatgptProvider {
    async fn call_stream(
        &self,
        req: ProviderRequest,
    ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
        // `prompt_cache_key` 决定上游的缓存路由，必须跨轮稳定；`request_id` 是
        // 「每次尝试」的相关性 ID（每轮都变），拿它当缓存键只会让缓存永不命中，
        // 因此这里发 `None`（不发该字段）。
        let body = chatgpt_responses_request_from(req, self.reasoning_effort.as_deref(), None);
        tracing::info!(
            provider = "chatgpt",
            model = %body.model,
            msg_count = body.input.len(),
            "sending request"
        );

        let token = self.token_provider.get_token(None).await?;
        match self.send_once(&token, &body).await? {
            SendOutcome::Stream(stream) => Ok(stream),
            SendOutcome::Unauthorized => {
                tracing::warn!(
                    provider = "chatgpt",
                    "inference rejected the access token; forcing a refresh and retrying once"
                );
                // 把刚被拒的令牌交给令牌来源：实现据此判断是否真的要强制刷新。
                let fresh = self
                    .token_provider
                    .get_token(Some(&token.access_token))
                    .await?;
                match self.send_once(&fresh, &body).await? {
                    SendOutcome::Stream(stream) => Ok(stream),
                    SendOutcome::Unauthorized => Err(ProviderError::Auth(
                        "chatgpt inference rejected the access token even after a forced refresh (401)"
                            .to_owned(),
                    )),
                    SendOutcome::Failed {
                        status,
                        body: error_body,
                        retry_after_secs,
                    } => Err(self.classify_status(status, &error_body, retry_after_secs)),
                }
            }
            SendOutcome::Failed {
                status,
                body: error_body,
                retry_after_secs,
            } => Err(self.classify_status(status, &error_body, retry_after_secs)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::StreamExt;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, Request as WireRequest, ResponseTemplate};
    use yi_agent_core::{GenParams, Message};

    /// 成功路径的 SSE：**必须**带 `"type"` 字段——`ResponsesStream` 只看 JSON 里的
    /// `type` 分派，`event:` 行一律忽略。
    const SSE_OK: &str = r#"event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"ok"}

event: response.completed
data: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":1,"output_tokens":1}}}

"#;

    struct FakeTokenProvider {
        first: String,
        fresh: String,
        account_id: Option<String>,
        refresh_calls: AtomicUsize,
    }

    impl FakeTokenProvider {
        fn new(first: &str, fresh: &str, account_id: Option<&str>) -> Self {
            Self {
                first: first.to_string(),
                fresh: fresh.to_string(),
                account_id: account_id.map(str::to_string),
                refresh_calls: AtomicUsize::new(0),
            }
        }

        fn refresh_calls(&self) -> usize {
            self.refresh_calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl TokenProvider for FakeTokenProvider {
        async fn get_token(
            &self,
            failed_access_token: Option<&str>,
        ) -> Result<ChatgptAccessToken, ProviderError> {
            let access_token = match failed_access_token {
                Some(_) => {
                    self.refresh_calls.fetch_add(1, Ordering::SeqCst);
                    self.fresh.clone()
                }
                None => self.first.clone(),
            };
            Ok(ChatgptAccessToken {
                access_token,
                account_id: self.account_id.clone(),
            })
        }
    }

    fn simple_request() -> ProviderRequest {
        ProviderRequest {
            model: "gpt-5.3-codex".into(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![],
            params: GenParams::default(),
            request_id: None,
        }
    }

    async fn collect_text(mut stream: BoxStream<'static, ProviderEvent>) -> String {
        let mut text = String::new();
        while let Some(ev) = stream.next().await {
            if let ProviderEvent::TextDelta(t) = ev {
                text.push_str(&t);
            }
        }
        text
    }

    fn provider(server: &MockServer, tp: Arc<FakeTokenProvider>) -> ChatgptProvider {
        ChatgptProvider::new(ChatgptProviderOpts {
            base_url: Some(server.uri()),
            token_provider: tp,
            ..Default::default()
        })
        .expect("provider builds")
    }

    async fn mount_ok(server: &MockServer, token: &str, account_id: Option<&str>) {
        let mut mock = Mock::given(method("POST"))
            .and(path("/responses"))
            .and(header("authorization", &format!("Bearer {token}")));
        if let Some(account_id) = account_id {
            mock = mock.and(header("chatgpt-account-id", account_id));
        }
        mock.respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(SSE_OK),
        )
        .expect(1)
        .mount(server)
        .await;
    }

    #[tokio::test]
    async fn retries_once_on_401_with_forced_token_refresh() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/responses"))
            .and(header("authorization", "Bearer tok_stale"))
            .and(header("originator", "codex_cli_rs"))
            .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
            .expect(1)
            .mount(&server)
            .await;
        mount_ok(&server, "tok_fresh", Some("acct_42")).await;

        let tp = Arc::new(FakeTokenProvider::new(
            "tok_stale",
            "tok_fresh",
            Some("acct_42"),
        ));
        let provider = provider(&server, tp.clone());

        let stream = provider
            .call_stream(simple_request())
            .await
            .expect("retry after 401 must succeed");
        assert_eq!(collect_text(stream).await, "ok");
        assert_eq!(tp.refresh_calls(), 1);
    }

    #[tokio::test]
    async fn second_401_returns_auth_and_retries_at_most_once() {
        let server = MockServer::start().await;
        for token in ["tok_stale", "tok_fresh"] {
            Mock::given(method("POST"))
                .and(path("/responses"))
                .and(header("authorization", &format!("Bearer {token}")))
                .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
                .expect(1)
                .mount(&server)
                .await;
        }

        let tp = Arc::new(FakeTokenProvider::new("tok_stale", "tok_fresh", None));
        let provider = provider(&server, tp.clone());

        let err = provider
            .call_stream(simple_request())
            .await
            .err()
            .expect("a second 401 must not yield a stream");

        assert!(matches!(err, ProviderError::Auth(_)), "got {err:?}");
        assert_eq!(tp.refresh_calls(), 1, "at most one refresh");
        // 令牌是凭据：错误文本里绝不能出现它。
        let msg = err.to_string();
        for token in ["tok_stale", "tok_fresh"] {
            assert!(!msg.contains(token), "token leaked into error: {msg}");
        }
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            2,
            "exactly one retry"
        );
    }

    #[tokio::test]
    async fn posts_required_headers_and_allowlisted_body() {
        let server = MockServer::start().await;
        mount_ok(&server, "tok_1", Some("acct_42")).await;

        let tp = Arc::new(FakeTokenProvider::new("tok_1", "tok_1", Some("acct_42")));
        let provider = ChatgptProvider::new(ChatgptProviderOpts {
            base_url: Some(format!("{}/", server.uri())),
            token_provider: tp,
            reasoning_effort: Some("high".into()),
            ..Default::default()
        })
        .expect("provider builds");

        let stream = provider.call_stream(simple_request()).await.unwrap();
        assert_eq!(collect_text(stream).await, "ok");

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let req: &WireRequest = &requests[0];
        let headers = &req.headers;
        let value = |name: &str| {
            headers
                .get(name)
                .unwrap_or_else(|| panic!("missing header {name}"))
                .to_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(value("authorization"), "Bearer tok_1");
        assert_eq!(value("chatgpt-account-id"), "acct_42");
        assert_eq!(value("originator"), "codex_cli_rs");
        assert_eq!(value("user-agent"), "codex_cli_rs/0.153.4");
        assert_eq!(value("openai-beta"), "responses=experimental");
        assert_eq!(value("accept"), "text/event-stream");
        assert_eq!(value("content-type"), "application/json");

        let body: Value = serde_json::from_slice(&req.body).expect("json body");
        assert_eq!(body["model"], "gpt-5.3-codex");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["reasoning"]["effort"], "high");
        assert!(
            body.get("prompt_cache_key").is_none(),
            "no natural cache key: request_id is per-attempt, so none is sent: {body}"
        );
        for forbidden in ["max_output_tokens", "temperature", "top_p", "metadata"] {
            assert!(body.get(forbidden).is_none(), "forbidden key: {forbidden}");
        }
    }

    #[tokio::test]
    async fn account_id_header_is_omitted_when_absent_or_empty() {
        for account_id in [None, Some("")] {
            let server = MockServer::start().await;
            mount_ok(&server, "tok_1", None).await;

            let tp = Arc::new(FakeTokenProvider::new("tok_1", "tok_1", account_id));
            let provider = provider(&server, tp);

            let stream = provider.call_stream(simple_request()).await.unwrap();
            assert_eq!(collect_text(stream).await, "ok");

            let requests = server.received_requests().await.unwrap();
            assert!(
                !requests[0].headers.contains_key("chatgpt-account-id"),
                "account id header must be omitted for {account_id:?}"
            );
        }
    }

    #[tokio::test]
    async fn custom_client_version_shapes_the_user_agent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/responses"))
            .and(header("user-agent", "codex_cli_rs/9.9.9"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SSE_OK))
            .expect(1)
            .mount(&server)
            .await;

        let tp = Arc::new(FakeTokenProvider::new("tok_1", "tok_1", None));
        let provider = ChatgptProvider::new(ChatgptProviderOpts {
            base_url: Some(server.uri()),
            token_provider: tp,
            client_version: Some("9.9.9".into()),
            ..Default::default()
        })
        .expect("provider builds");

        let stream = provider.call_stream(simple_request()).await.unwrap();
        assert_eq!(collect_text(stream).await, "ok");
    }

    #[tokio::test]
    async fn usage_limit_429_maps_to_rate_limited_without_retrying() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/responses"))
            .respond_with(ResponseTemplate::new(429).set_body_string(
                r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":420}}"#,
            ))
            .expect(1)
            .mount(&server)
            .await;

        let tp = Arc::new(FakeTokenProvider::new("tok_1", "tok_fresh", None));
        let provider = provider(&server, tp.clone());

        let err = provider
            .call_stream(simple_request())
            .await
            .err()
            .expect("429 must not yield a stream");
        assert_eq!(err, ProviderError::RateLimited);
        assert_eq!(tp.refresh_calls(), 0, "a 429 is not an auth failure");
    }

    #[tokio::test]
    async fn server_error_maps_to_server_variant() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/responses"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .expect(1)
            .mount(&server)
            .await;

        let tp = Arc::new(FakeTokenProvider::new("tok_1", "tok_fresh", None));
        let provider = provider(&server, tp);

        let err = provider
            .call_stream(simple_request())
            .await
            .err()
            .expect("500 must not yield a stream");
        assert!(matches!(err, ProviderError::Server(_)), "got {err:?}");
    }

    #[test]
    fn parses_usage_limit_reached_reset_seconds() {
        let body = r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":420}}"#;
        assert_eq!(parse_usage_limit_reset(body, 1_000_000), Some(420));

        let body_at = r#"{"error":{"type":"usage_limit_reached","resets_at":1000600}}"#;
        assert_eq!(parse_usage_limit_reset(body_at, 1_000_000), Some(600));

        // 顶层形态同样认（网关不一定裹 `error`）。
        assert_eq!(
            parse_usage_limit_reset(r#"{"resets_in_seconds":30}"#, 0),
            Some(30)
        );
        assert_eq!(
            parse_usage_limit_reset(r#"{"resets_at":100}"#, 40),
            Some(60)
        );

        // `resets_in_seconds` 优先于 `resets_at`。
        assert_eq!(
            parse_usage_limit_reset(
                r#"{"error":{"resets_in_seconds":5,"resets_at":999999}}"#,
                1_000_000
            ),
            Some(5)
        );

        // 已经过期的 `resets_at` 回落为 0（而非下溢成天文数字）。
        assert_eq!(
            parse_usage_limit_reset(r#"{"error":{"resets_at":900}}"#, 1_000_000),
            Some(0)
        );

        // 非 JSON / 无字段 / 字段类型不对 → None。
        for body in [
            "not json",
            "",
            r#"{"error":{"type":"usage_limit_reached"}}"#,
            r#"{"error":{"resets_in_seconds":"420"}}"#,
            r#"{"error":"usage_limit_reached"}"#,
        ] {
            assert_eq!(parse_usage_limit_reset(body, 1_000_000), None, "{body}");
        }
    }

    #[test]
    fn debug_never_exposes_token_material() {
        let tp = Arc::new(FakeTokenProvider::new("tok_secret", "tok_fresh", None));
        let provider = ChatgptProvider::new(ChatgptProviderOpts {
            base_url: Some("http://127.0.0.1:1".into()),
            token_provider: tp,
            ..Default::default()
        })
        .expect("provider builds");
        let rendered = format!("{provider:?}");
        assert!(!rendered.contains("tok_secret"));
        assert!(rendered.contains("ChatgptProvider"));
    }

    #[tokio::test]
    async fn default_opts_without_a_token_provider_fails_closed() {
        let server = MockServer::start().await;
        let provider = ChatgptProvider::new(ChatgptProviderOpts {
            base_url: Some(server.uri()),
            ..Default::default()
        })
        .expect("provider builds");

        let err = provider
            .call_stream(simple_request())
            .await
            .err()
            .expect("no token provider must fail");
        assert!(matches!(err, ProviderError::Auth(_)), "got {err:?}");
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "must not POST without a token"
        );
    }
}
