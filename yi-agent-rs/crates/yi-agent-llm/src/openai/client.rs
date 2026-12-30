//! OpenaiProvider and Provider trait implementation.

use std::collections::HashSet;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;

use yi_agent_core::{
    ApiStyle, NoticeLevel, Provider, ProviderError, ProviderEvent, ProviderRequest,
};

use crate::openai::channel::{Channel, ChannelCache, looks_like_missing_route};
use crate::openai::error::{
    is_effort_rejection, is_transient_gateway_rejection, map_status_error_with_retry_after,
    parse_retry_after_secs,
};
use crate::openai::responses::stream::ResponsesStream;
use crate::openai::responses::types::responses_request_from;
use crate::openai::stream::OpenaiStream;
use crate::openai::types::OpenaiRequest;
use crate::server_abort::{InflightTracker, ServerAbortGate};

const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
/// 空闲超时；唯一真源在 `yi_agent_core::agent`，与 HTTP `read_timeout` 同值。
const DEFAULT_TIMEOUT_SECS: u64 = yi_agent_core::agent::DEFAULT_STREAM_TIMEOUT_SECS;

/// 「网关瞬时拒绝」时的重投次数（首次之外）。
const TRANSIENT_RETRY_ATTEMPTS: u32 = 2;
/// 首次重投前的等待；随后指数退避（`base * 2^(attempt-1)`）。
const TRANSIENT_RETRY_BASE_DELAY: Duration = Duration::from_millis(50);

/// Configuration for constructing an [`OpenaiProvider`].
///
/// All fields optional — resolved with the following priority:
/// 1. Explicit value here
/// 2. Built-in default
///
/// The process environment is never consulted: model configuration has exactly
/// one source of truth (`~/.yi-agent/models.json` resolved through
/// `RuntimeConfig`).
#[derive(Default)]
pub struct OpenaiProviderOpts {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub timeout: Option<Duration>,
    /// `auto`(默认) | `responses` | `chat`。非法值解析为 `auto`。
    pub api_style: Option<String>,
    /// 推理努力档位;`None` = 不发该字段(零回归默认)。
    pub reasoning_effort: Option<String>,
    /// 服务端取消开关(热切换);`None` = 关闭。
    pub server_abort_enabled: Option<ServerAbortGate>,
}

pub struct OpenaiProvider {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    timeout: Duration,
    /// 端点风格:显式指定直接定通道,`Auto` 走探测/回退。
    api_style: ApiStyle,
    /// resolve 后的权威 effort:请求未显式指定时由它补入。
    reasoning_effort: Option<String>,
    /// 网关能力判定缓存(`base_url` → 实际通道),进程内共享。
    channel_cache: ChannelCache,
    /// effort 拒绝缓存(`base_url|model|channel`),命中后不再补入 effort。
    effort_reject_cache: Arc<Mutex<HashSet<String>>>,
    /// 服务端取消开关(热切换);`None` = 关闭。
    server_abort_enabled: Option<ServerAbortGate>,
    /// 在飞请求映射:`request_id` → 服务端 `wire_id`。
    inflight: InflightTracker,
}

impl std::fmt::Debug for OpenaiProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenaiProvider")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("api_style", &self.api_style)
            .field("reasoning_effort", &self.reasoning_effort)
            .finish_non_exhaustive()
    }
}

/// A non-success POST outcome. The status/body are kept (rather than mapped
/// eagerly) so the `auto` path can inspect them before deciding to fall back.
enum PostError {
    /// Transport-level failure (DNS, connection, timeout) — always terminal.
    Transport(ProviderError),
    /// Non-2xx HTTP status with the body already read for classification and
    /// the `Retry-After` hint read before the body was consumed (`None` when
    /// the header was absent/invalid).
    Status(u16, String, Option<u64>),
}

impl OpenaiProvider {
    /// Construct a provider.
    ///
    /// `api_key` comes only from `opts.api_key`; when absent the call fails with
    /// [`ProviderError::Auth`]. The process environment is never consulted.
    pub fn new(opts: OpenaiProviderOpts) -> Result<Self, ProviderError> {
        let api_key = opts.api_key.ok_or_else(|| {
            ProviderError::Auth("no api key provided: configure a model entry in settings".into())
        })?;

        let base_url = opts
            .base_url
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string();

        let timeout = opts
            .timeout
            .unwrap_or_else(|| Duration::from_secs(DEFAULT_TIMEOUT_SECS));

        let api_style = opts
            .api_style
            .as_deref()
            .map(ApiStyle::parse)
            .unwrap_or(ApiStyle::Auto);

        // 同 anthropic：连接与「无输出」各有时限，但一条正在持续输出的流不设
        // 总期限（`.timeout()` 会在 300 秒处把长回答硬砍断）。
        // 归一化已在上面完成（`trim_end_matches('/')`），这里直接用。
        // 共享池让新会话不再重付 TCP+TLS 握手。
        let client = crate::http::shared_client(&base_url, timeout)
            .map_err(|e| ProviderError::Network(format!("failed to build HTTP client: {e}")))?;

        Ok(Self {
            client,
            base_url,
            api_key,
            timeout,
            api_style,
            reasoning_effort: opts.reasoning_effort,
            channel_cache: crate::openai::channel::channel_cache(),
            effort_reject_cache: Arc::new(Mutex::new(HashSet::new())),
            inflight: InflightTracker::new(),
            server_abort_enabled: opts.server_abort_enabled,
        })
    }

    /// 内部 client 的只读访问，供测试断言连接复用。
    ///
    /// 生产代码一律走 `call_stream`，不直接用它——暴露引用而不是 clone，
    /// 避免调用方误以为拿到的是独立池。
    #[doc(hidden)]
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Decide which endpoint this request should target.
    ///
    /// `Auto` has no side effects here: an unknown gateway defaults to
    /// `Responses`, and the missing-route fallback in `call_stream` caches the
    /// negative result so later requests skip the wasted POST.
    fn resolve_channel(&self) -> Channel {
        match self.api_style {
            ApiStyle::Chat => Channel::Chat,
            ApiStyle::Responses => Channel::Responses,
            ApiStyle::Auto => self
                .channel_cache
                .lock()
                .ok()
                .and_then(|cache| cache.get(&self.base_url).copied())
                .unwrap_or(Channel::Responses),
        }
    }

    fn cache_channel(&self, channel: Channel) {
        if let Ok(mut cache) = self.channel_cache.lock() {
            cache.insert(self.base_url.clone(), channel);
        }
    }

    /// 记住 (base_url, model, channel) 拒绝过 effort,后续请求不再补入。
    fn cache_effort_reject(&self, key: String) {
        if let Ok(mut cache) = self.effort_reject_cache.lock() {
            cache.insert(key);
        }
    }

    /// POST a serialized body to `channel` and map the streamed response into
    /// provider events. Shared by the normal path and the chat fallback.
    async fn post_channel(
        &self,
        channel: Channel,
        body: &serde_json::Value,
        request_id: Option<&str>,
    ) -> Result<BoxStream<'static, ProviderEvent>, PostError> {
        let path = match channel {
            Channel::Chat => "/chat/completions",
            Channel::Responses => "/responses",
        };

        // 仅在开关打开且网关未被判定为不支持时附带 `X-Request-Id`。
        let attach_id = request_id.filter(|id| !id.is_empty()).filter(|_| {
            crate::server_abort::should_attach_request_id(
                self.server_abort_enabled.as_ref(),
                &self.base_url,
            )
        });

        let mut builder = crate::auth::openai_bearer(
            self.client.post(format!("{}{}", self.base_url, path)),
            &self.api_key,
        )
        .header("content-type", "application/json");

        // 在飞映射由 RAII 守卫持有：future 在 `.send().await` 处被 drop（取消）、
        // 传输错误、非 2xx 都由守卫 Drop 兜底摘除；2xx 后把守卫转交给事件流。
        // 开关关闭时（`attach_id == None`）不构造守卫，零开销。
        let mut guard = None;
        if let Some(id) = attach_id {
            let wire_id = match channel {
                Channel::Chat => format!("chatcmpl-{id}"),
                Channel::Responses => format!("resp_{id}"),
            };
            // 先登记在飞映射再发出请求：即使服务器在 prefill 阶段就被取消，
            // 也能找到对应的服务端 `wire_id`。
            guard = Some(self.inflight.record_guard(id, wire_id));
            builder = builder.header("X-Request-Id", id);
        }

        let resp = match builder.json(body).send().await {
            Ok(resp) => resp,
            Err(e) => {
                tracing::warn!(provider = "openai", error = %e, "request failed");
                // 守卫在此 drop：摘除刚登记的在飞映射，避免陈旧条目。
                return Err(PostError::Transport(ProviderError::Network(e.to_string())));
            }
        };

        let status = resp.status();
        tracing::info!(provider = "openai", %status, ?channel, "response received");

        if !status.is_success() {
            tracing::warn!(provider = "openai", %status, ?channel, "error response");
            // 守卫在此 drop：摘除本次登记的在飞映射，避免退避重试或
            // 后续重试走 `attach_id == None` 分支时留下陈旧条目。
            let status_u16 = status.as_u16();
            // The header must be read before `text()` consumes the response.
            let retry_after_secs = parse_retry_after_secs(resp.headers());
            let body_text = resp.text().await.unwrap_or_default();
            return Err(PostError::Status(status_u16, body_text, retry_after_secs));
        }

        let byte_stream = resp.bytes_stream();
        let event_stream: BoxStream<'static, ProviderEvent> = match channel {
            Channel::Chat => OpenaiStream::new(byte_stream)
                .map(|item| item.unwrap_or_else(ProviderEvent::StreamError))
                .boxed(),
            Channel::Responses => ResponsesStream::new(byte_stream)
                .map(|item| item.unwrap_or_else(ProviderEvent::StreamError))
                .boxed(),
        };
        let guarded = guard_terminal(event_stream);
        let stream = match guard {
            Some(guard) => guard.wrap_stream(guarded),
            None => guarded,
        };
        Ok(stream)
    }

    /// Resolve the channel, build the body, POST it, and apply the missing-route
    /// fallback. This is today's `call_stream` body minus the effort promotion —
    /// the strip-retry path re-enters *here* so a stripped retry never re-adds
    /// the rejected effort.
    async fn dispatch(
        &self,
        req: &ProviderRequest,
    ) -> Result<BoxStream<'static, ProviderEvent>, PostError> {
        let model = &req.model;
        let msg_count = req.messages.len();
        let channel = self.resolve_channel();
        tracing::info!(provider = "openai", model = %model, msg_count, ?channel, "sending request");

        let body = channel_body(channel, req).map_err(PostError::Transport)?;
        let mut attempt: u32 = 0;
        let (status, body_text, retry_after_secs) = loop {
            match self
                .post_channel(channel, &body, req.request_id.as_deref())
                .await
            {
                Ok(stream) => return Ok(stream),
                Err(PostError::Transport(e)) => return Err(PostError::Transport(e)),
                Err(PostError::Status(status, body_text, retry_after_secs)) => {
                    // 网关内部组件瞬间拒绝了这次请求（无可指认字段）：body 本身没有
                    // 可修之处，原样重投才是正解；退避后重试是有界的，耗尽即按原样上抛。
                    if attempt < TRANSIENT_RETRY_ATTEMPTS
                        && is_transient_gateway_rejection(status, &body_text)
                    {
                        attempt += 1;
                        let delay = TRANSIENT_RETRY_BASE_DELAY * 2u32.pow(attempt - 1);
                        tracing::warn!(
                            provider = "openai",
                            status,
                            attempt,
                            max = TRANSIENT_RETRY_ATTEMPTS,
                            delay_ms = delay.as_millis() as u64,
                            "gateway transiently rejected the request; retrying unchanged"
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    break (status, body_text, retry_after_secs);
                }
            }
        };

        let missing_route = channel == Channel::Responses
            && self.api_style == ApiStyle::Auto
            && looks_like_missing_route(status, &body_text);
        if !missing_route {
            return Err(PostError::Status(status, body_text, retry_after_secs));
        }

        // 网关无 /responses 路由：缓存 chat，并用同一逻辑请求重投一次。
        tracing::info!(
            provider = "openai",
            status,
            "responses route missing; caching Chat and retrying as chat"
        );
        self.cache_channel(Channel::Chat);

        let chat_body = channel_body(Channel::Chat, req).map_err(PostError::Transport)?;
        let chat_stream = self
            .post_channel(Channel::Chat, &chat_body, req.request_id.as_deref())
            .await?;

        let notice = ProviderEvent::Notice {
            level: NoticeLevel::Info,
            text: "该地址不支持 Responses，已自动改用 Chat".into(),
        };
        Ok(futures::stream::once(std::future::ready(notice))
            .chain(chat_stream)
            .boxed())
    }
}

/// 拒绝缓存的键:`base_url|model|channel`。
fn effort_reject_key(base_url: &str, model: &str, channel: Channel) -> String {
    format!("{base_url}|{model}|{channel:?}")
}

/// Serialize the request body for `channel`; both builders read the same
/// normalized `ProviderRequest`, so `reasoning_effort` promotion applies to both.
fn channel_body(
    channel: Channel,
    req: &ProviderRequest,
) -> Result<serde_json::Value, ProviderError> {
    let serialized = match channel {
        Channel::Chat => serde_json::to_value(OpenaiRequest::from(req.clone())),
        Channel::Responses => serde_json::to_value(responses_request_from(req.clone())),
    };
    serialized
        .map_err(|e| ProviderError::InvalidRequest(format!("failed to serialize request: {e}")))
}

/// Latch a terminal guard: after `Stop`/`StreamError` nothing more is yielded
/// (except a trailing `Usage`, which OpenAI sends in a final chunk).
fn guard_terminal(stream: BoxStream<'static, ProviderEvent>) -> BoxStream<'static, ProviderEvent> {
    stream
        .scan(Some(()), |state, event| {
            let yield_event = state.is_some();
            // Both a natural stop and a transport failure are terminal:
            // either must latch the guard, or a failed stream would keep
            // yielding until the server closes (defeating the deadline).
            if matches!(
                event,
                ProviderEvent::Stop { .. } | ProviderEvent::StreamError(_)
            ) {
                *state = None;
            }
            // Usage can arrive after Stop (OpenAI sends it in a final chunk).
            // Always yield it even after Stop so token counts are captured.
            let yield_event = yield_event || matches!(event, ProviderEvent::Usage(_));
            std::future::ready(if yield_event { Some(event) } else { None })
        })
        .boxed()
}

#[async_trait]
impl Provider for OpenaiProvider {
    async fn call_stream(
        &self,
        mut req: ProviderRequest,
    ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
        // provider 级 effort 是 resolve 后的权威值:请求未显式指定时补入。
        // 该 (base_url,model,channel) 曾拒绝 effort 时跳过补入,（Task 6）。
        let channel = self.resolve_channel();
        let eff_key = effort_reject_key(&self.base_url, &req.model, channel);
        let already_rejected = self
            .effort_reject_cache
            .lock()
            .map(|s| s.contains(&eff_key))
            .unwrap_or(false);
        if !already_rejected
            && self.reasoning_effort.is_some()
            && req.params.reasoning_effort.is_none()
        {
            req.params.reasoning_effort = self.reasoning_effort.clone();
        }
        let had_effort = req.params.reasoning_effort.is_some();

        match self.dispatch(&req).await {
            // 网关拒绝所配 effort:剥离该字段重投一次,并低声告知。
            // 重投走 `dispatch`(而非本函数),因此不会再次补入 effort。
            Err(PostError::Status(status, body, _))
                if had_effort && is_effort_rejection(status, &body) =>
            {
                self.cache_effort_reject(eff_key);
                tracing::info!(
                    provider = "openai",
                    status,
                    "reasoning effort rejected; retrying without it"
                );
                let mut retry = req.clone();
                retry.params.reasoning_effort = None;
                let stream = match self.dispatch(&retry).await {
                    Ok(s) => s,
                    Err(PostError::Transport(e)) => return Err(e),
                    Err(PostError::Status(status, body, retry_after)) => {
                        return Err(map_status_error_with_retry_after(
                            status,
                            &body,
                            retry_after,
                        ));
                    }
                };
                let notice = ProviderEvent::Notice {
                    level: NoticeLevel::Info,
                    text: "该模型不支持所配推理档，已忽略".into(),
                };
                Ok(futures::stream::once(std::future::ready(notice))
                    .chain(stream)
                    .boxed())
            }
            Ok(stream) => Ok(stream),
            Err(PostError::Transport(e)) => Err(e),
            Err(PostError::Status(status, body, retry_after)) => Err(
                map_status_error_with_retry_after(status, &body, retry_after),
            ),
        }
    }

    async fn abort_request(&self, request_id: &str) -> bool {
        crate::server_abort::dispatch_abort(
            &self.client,
            &self.base_url,
            crate::server_abort::AbortAuth::OpenaiBearer {
                api_key: &self.api_key,
            },
            self.server_abort_enabled.as_ref(),
            &self.inflight,
            request_id,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::DEFAULT_TIMEOUT_SECS;

    /// 两个 provider 的 `DEFAULT_TIMEOUT_SECS` 都别名同一个 core 常量；
    /// 这里只保留一条断言（Anthropic 侧不再重复）。
    #[test]
    fn default_stream_timeout_is_five_minutes() {
        assert_eq!(DEFAULT_TIMEOUT_SECS, 300);
    }

    use super::guard_terminal;
    use crate::openai::stream::OpenaiStream;
    use bytes::Bytes;
    use futures::StreamExt;
    use yi_agent_core::{ProviderEvent, StopReason, ThinkingToken};

    async fn collect_guarded(body: &'static str) -> Vec<ProviderEvent> {
        let byte_stream = futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from_static(
            body.as_bytes(),
        ))]);
        let event_stream = OpenaiStream::new(byte_stream)
            .map(|item| item.unwrap_or_else(ProviderEvent::StreamError))
            .boxed();
        guard_terminal(event_stream).collect().await
    }

    #[tokio::test]
    async fn guard_terminal_preserves_thinking_block_and_trailing_usage_on_stop() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think \"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"deep\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n\
             data: [DONE]\n\n";
        let events = collect_guarded(body).await;

        let thinking = events.iter().find_map(|e| match e {
            ProviderEvent::ThinkingBlock { text, token } => Some((text.as_str(), token)),
            _ => None,
        });
        assert_eq!(thinking, Some(("think deep", &ThinkingToken::None)));
        assert!(events.iter().any(|e| matches!(
            e,
            ProviderEvent::Stop {
                reason: StopReason::EndTurn
            }
        )));
        assert!(
            events.iter().any(|e| matches!(
                e,
                ProviderEvent::Usage(u) if u.input_tokens == 10 && u.output_tokens == 5
            )),
            "trailing Usage chunk after finish_reason must not be truncated by guard_terminal"
        );
    }

    #[tokio::test]
    async fn guard_terminal_preserves_thinking_block_and_trailing_usage_on_tool_calls() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"plan tool\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"command\\\":\\\"ls\\\"}\"}}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":8}}\n\n\
             data: [DONE]\n\n";
        let events = collect_guarded(body).await;

        assert!(
            events
                .iter()
                .any(|e| matches!(e, ProviderEvent::ToolUseEnd { id } if id == "call_1"))
        );
        assert!(events.iter().any(|e| matches!(
            e,
            ProviderEvent::ThinkingBlock { text, token: ThinkingToken::None } if text == "plan tool"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            ProviderEvent::Usage(u) if u.input_tokens == 20 && u.output_tokens == 8
        )));
    }

    #[tokio::test]
    async fn guard_terminal_preserves_thinking_block_on_done_without_finish_reason() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"implicit stop\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
             data: [DONE]\n\n";
        let events = collect_guarded(body).await;

        let thinking_pos = events
            .iter()
            .position(|e| matches!(
                e,
                ProviderEvent::ThinkingBlock { text, token: ThinkingToken::None } if text == "implicit stop"
            ))
            .expect("ThinkingBlock must survive guard_terminal");
        let stop_pos = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ProviderEvent::Stop {
                        reason: StopReason::EndTurn
                    }
                )
            })
            .expect("Stop must be present");
        assert!(thinking_pos < stop_pos);
    }

    /// 生产 HTTP 路径必须把 `Retry-After` 头带到错误映射：1.0 版 `PostError`
    /// 只保留 status+body，头信息在读取 body 前就丢了，导致线上 503
    /// `worker_recovering` 永远拿到 `retry_after_secs: None`。
    #[tokio::test]
    async fn worker_recovering_503_with_retry_after_header_surfaces_hint() {
        use super::{OpenaiProvider, OpenaiProviderOpts};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        use yi_agent_core::{Provider, ProviderError, ProviderRequest};

        let body = r#"{"error":{"code":"worker_recovering","message":"up"}}"#;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(503)
                    .insert_header("Retry-After", "7")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;

        let provider = OpenaiProvider::new(OpenaiProviderOpts {
            base_url: Some(format!("{}/v1", server.uri())),
            api_key: Some("test-key".into()),
            // 显式 chat：避免 auto 探测先打一次 /responses。
            api_style: Some("chat".into()),
            ..Default::default()
        })
        .expect("provider builds");

        let request = ProviderRequest {
            model: "test-model".into(),
            system: None,
            messages: vec![yi_agent_core::Message::user("hi")],
            tools: vec![],
            params: yi_agent_core::GenParams::default(),
            request_id: None,
        };
        let error = provider
            .call_stream(request)
            .await
            .err()
            .expect("a 503 must not yield a stream");

        assert_eq!(
            error,
            ProviderError::WorkerRecovering {
                retry_after_secs: Some(7),
                message: format!("503: {body}"),
            },
            "the Retry-After header must survive post_channel into the mapping"
        );
    }
}
