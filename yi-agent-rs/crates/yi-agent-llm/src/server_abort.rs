//! 服务端请求取消（`POST /abort_requests`）的支撑件。
//!
//! 能力自动探测 + 进程级缓存、在飞请求映射（`request_id` → 服务端 `wire_id`）、
//! 以及裸 HTTP 发送。能力缓存是进程级的：同一个 `base_url` 探测一次就记住结论，
//! 之后只在「非 Unsupported」时才会派发。

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::stream::BoxStream;
use futures::{Stream, StreamExt};
use yi_agent_core::ProviderEvent;

/// 单次取消请求的 HTTP 超时：取消是尽力而为，不能拖住前端。
const ABORT_HTTP_TIMEOUT: Duration = Duration::from_secs(2);

/// 进程级能力缓存：同一个 `base_url` 探测一次，结论复用。
///
/// key 用 `trim_end_matches('/')` 归一（见 [`cache_key`]），
/// `http://h:1/v1` 与 `http://h:1/v1/` 共享一条结论。
fn capability_cache() -> &'static Mutex<HashMap<String, AbortCapability>> {
    static CACHE: OnceLock<Mutex<HashMap<String, AbortCapability>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_key(base_url: &str) -> &str {
    base_url.trim_end_matches('/')
}

/// 读缓存，未探测过时返回 [`AbortCapability::Unknown`]。
fn capability_for(base_url: &str) -> AbortCapability {
    let map = capability_cache().lock().unwrap_or_else(|e| e.into_inner());
    map.get(cache_key(base_url))
        .copied()
        .unwrap_or(AbortCapability::Unknown)
}

fn set_capability(base_url: &str, cap: AbortCapability) {
    let mut map = capability_cache().lock().unwrap_or_else(|e| e.into_inner());
    map.insert(cache_key(base_url).to_string(), cap);
}

/// 是否启用服务端取消的运行时开关（CES Demo 热切换用）。
pub type ServerAbortGate = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortCapability {
    Unknown,
    Supported,
    Unsupported,
}

pub enum AbortAuth<'a> {
    OpenaiBearer {
        api_key: &'a str,
    },
    Anthropic {
        api_key: &'a str,
        api_version: &'a str,
    },
}

/// 在飞请求映射：本地 `request_id` → 服务端 `wire_id`（如 `chatcmpl-<id>`）。
///
/// 登记优先走 [`InflightTracker::record_guard`]：它返回的 RAII 守卫在
/// `.send().await` 被 drop（future 取消）、传输错误、非 2xx 等所有路径上
/// 都会摘除条目，因此映射不会泄漏。`wrap_stream` 的守卫在流被 drop
/// （自然结束、出错或被取消）时自动摘除条目。
#[derive(Clone, Default)]
pub struct InflightTracker {
    inner: Arc<Mutex<HashMap<String, String>>>,
}

impl InflightTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, request_id: &str, wire_id: String) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id.to_string(), wire_id);
    }

    /// 登记条目并返回 RAII 守卫。
    ///
    /// 守卫覆盖整个 `call_stream` 的前置阶段：若 future 在 `.send().await`
    /// 处被 drop（prefill 阶段取消），守卫析构会摘除条目；成功拿到流后调用
    /// [`InflightCallGuard::wrap_stream`] 把所有权转交给流。
    pub fn record_guard(&self, request_id: &str, wire_id: String) -> InflightCallGuard {
        let guard = InflightCallGuard {
            request_id: request_id.to_string(),
            wire_id: wire_id.clone(),
            map: Arc::clone(&self.inner),
            armed: true,
        };
        self.record(request_id, wire_id);
        guard
    }

    pub fn get(&self, request_id: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(request_id)
            .cloned()
    }

    pub fn remove(&self, request_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(request_id);
    }

    pub fn wrap_stream(
        &self,
        request_id: String,
        stream: BoxStream<'static, ProviderEvent>,
    ) -> BoxStream<'static, ProviderEvent> {
        InflightGuardStream {
            inner: stream,
            request_id,
            map: Arc::clone(&self.inner),
        }
        .boxed()
    }
}

/// 在飞条目的 RAII 守卫：登记时创建，`Drop` 兜底摘除。
///
/// 成功拿到响应流后必须用 [`InflightCallGuard::wrap_stream`] 消费它，把
/// 摘除责任转交给流（流 drop 时摘除）；其余任何路径（future 被 drop、
/// 传输错误、非 2xx）都由这里的 `Drop` 兜底。
pub struct InflightCallGuard {
    request_id: String,
    wire_id: String,
    map: Arc<Mutex<HashMap<String, String>>>,
    /// `true` = 尚未转交给流，Drop 时摘除条目。
    armed: bool,
}

impl InflightCallGuard {
    /// 把守卫转交给事件流：返回的流 drop 时摘除条目，本守卫随即解除武装。
    pub fn wrap_stream(
        mut self,
        stream: BoxStream<'static, ProviderEvent>,
    ) -> BoxStream<'static, ProviderEvent> {
        self.armed = false;
        InflightGuardStream {
            inner: stream,
            request_id: std::mem::take(&mut self.request_id),
            map: Arc::clone(&self.map),
        }
        .boxed()
    }
}

impl Drop for InflightCallGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        // 只在映射仍指向本次登记的 `wire_id` 时摘除：同一 `request_id`
        // 若已被更新的尝试重新登记，陈旧守卫不能误删新条目。
        if map
            .get(&self.request_id)
            .is_some_and(|w| w == &self.wire_id)
        {
            map.remove(&self.request_id);
        }
    }
}

/// 透传事件流，drop 时把 `request_id` 从 [`InflightTracker`] 的映射里摘掉。
struct InflightGuardStream {
    inner: BoxStream<'static, ProviderEvent>,
    request_id: String,
    map: Arc<Mutex<HashMap<String, String>>>,
}

impl Stream for InflightGuardStream {
    type Item = ProviderEvent;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<ProviderEvent>> {
        self.get_mut().inner.as_mut().poll_next(cx)
    }
}

impl Drop for InflightGuardStream {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.request_id);
    }
}

/// 由 `base_url` 推导取消端点：去掉末尾 `/` 与尾部的 `/v1` 再拼 `/abort_requests`。
pub fn abort_requests_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    format!("{root}/abort_requests")
}

/// 是否应在正式请求上附带 `X-Request-Id`（也即是否值得尝试服务端取消）。
pub fn should_attach_request_id(gate: Option<&ServerAbortGate>, base_url: &str) -> bool {
    gate.is_some_and(|g| g()) && capability_for(base_url) != AbortCapability::Unsupported
}

/// 向服务端发 `POST /abort_requests` 取消一个在飞请求。
///
/// 返回 `true` 仅当服务端 2xx 确认。404/405/501 视为「该网关不支持」，写入
/// [`AbortCapability::Unsupported`] 后不再重试；其余状态与传输错误只告警，
/// **不写缓存**（避免把偶发 5xx 误判成永久不支持）。
pub async fn dispatch_abort(
    client: &reqwest::Client,
    base_url: &str,
    auth: AbortAuth<'_>,
    gate: Option<&ServerAbortGate>,
    inflight: &InflightTracker,
    request_id: &str,
) -> bool {
    if !should_attach_request_id(gate, base_url) {
        return false;
    }
    let Some(wire_id) = inflight.get(request_id) else {
        tracing::debug!(request_id, "no in-flight wire_id; skipping server abort");
        return false;
    };

    let url = abort_requests_url(base_url);
    let builder = client
        .post(&url)
        .timeout(ABORT_HTTP_TIMEOUT)
        .header("content-type", "application/json");
    let builder = match auth {
        AbortAuth::OpenaiBearer { api_key } => crate::auth::openai_bearer(builder, api_key),
        AbortAuth::Anthropic {
            api_key,
            api_version,
        } => crate::auth::anthropic_headers(builder, api_key, api_version),
    };
    let body = serde_json::json!({ "request_ids": [wire_id] });

    match builder.json(&body).send().await {
        Ok(resp) => {
            let status = resp.status();
            if status.is_success() {
                set_capability(base_url, AbortCapability::Supported);
                tracing::info!(%url, %status, request_id, "server abort accepted");
                true
            } else if matches!(status.as_u16(), 404 | 405 | 501) {
                set_capability(base_url, AbortCapability::Unsupported);
                tracing::info!(
                    %url,
                    %status,
                    request_id,
                    "server abort unsupported by gateway; disabling"
                );
                false
            } else {
                tracing::warn!(
                    %url,
                    %status,
                    request_id,
                    "server abort rejected with unexpected status"
                );
                false
            }
        }
        Err(e) => {
            tracing::warn!(%url, request_id, error = %e, "server abort request failed");
            false
        }
    }
}

/// 测试用：清掉某个 `base_url` 的进程级能力缓存，保证用例间互不污染。
#[cfg(test)]
pub fn reset_capability_for_test(base_url: &str) {
    capability_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(cache_key(base_url));
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn gate_open() -> ServerAbortGate {
        Arc::new(|| true)
    }

    fn gate_closed() -> ServerAbortGate {
        Arc::new(|| false)
    }

    #[test]
    fn abort_requests_url_normalizes_v1_and_trailing_slashes() {
        assert_eq!(
            abort_requests_url("http://10.79.11.79:12345/v1"),
            "http://10.79.11.79:12345/abort_requests"
        );
        assert_eq!(
            abort_requests_url("http://10.79.11.79:12345/v1/"),
            "http://10.79.11.79:12345/abort_requests"
        );
        assert_eq!(
            abort_requests_url("http://10.79.11.79:12345"),
            "http://10.79.11.79:12345/abort_requests"
        );
        assert_eq!(
            abort_requests_url("http://10.79.11.79:12345/proxy/v1"),
            "http://10.79.11.79:12345/proxy/abort_requests"
        );
    }

    #[test]
    fn inflight_guard_stream_clears_entry_on_drop() {
        let tracker = InflightTracker::new();
        tracker.record("req-1", "chatcmpl-req-1".to_string());
        assert_eq!(tracker.get("req-1"), Some("chatcmpl-req-1".to_string()));

        let wrapped = tracker.wrap_stream(
            "req-1".to_string(),
            futures::stream::pending::<ProviderEvent>().boxed(),
        );
        assert_eq!(tracker.get("req-1"), Some("chatcmpl-req-1".to_string()));

        drop(wrapped);
        assert_eq!(tracker.get("req-1"), None);
    }

    #[test]
    fn inflight_call_guard_drop_clears_entry() {
        let tracker = InflightTracker::new();
        let guard = tracker.record_guard("req-1", "chatcmpl-req-1".to_string());
        assert_eq!(tracker.get("req-1"), Some("chatcmpl-req-1".to_string()));

        // Dropping without transferring to a stream must still clean up: this
        // is the future-cancellation path (drop during `.send().await`).
        drop(guard);
        assert_eq!(tracker.get("req-1"), None);
    }

    #[test]
    fn inflight_call_guard_wrap_stream_keeps_entry_until_stream_dropped() {
        let tracker = InflightTracker::new();
        let guard = tracker.record_guard("req-1", "msg_req-1".to_string());
        let wrapped = guard.wrap_stream(futures::stream::pending::<ProviderEvent>().boxed());
        assert_eq!(
            tracker.get("req-1"),
            Some("msg_req-1".to_string()),
            "transferring the guard to the stream must keep the entry alive"
        );

        drop(wrapped);
        assert_eq!(tracker.get("req-1"), None);
    }

    #[tokio::test]
    async fn inflight_guard_stream_polls_events_through_and_clears_on_drop() {
        let tracker = InflightTracker::new();
        let guard = tracker.record_guard("req-1", "chatcmpl-req-1".to_string());
        let mut wrapped = guard.wrap_stream(
            futures::stream::iter(vec![ProviderEvent::TextDelta("hi".into())]).boxed(),
        );

        let event = wrapped
            .next()
            .await
            .expect("the one event must pass through");
        assert!(matches!(event, ProviderEvent::TextDelta(t) if t == "hi"));
        assert!(
            wrapped.next().await.is_none(),
            "stream must end after the event"
        );
        assert_eq!(
            tracker.get("req-1"),
            Some("chatcmpl-req-1".to_string()),
            "entry stays until the guard stream itself is dropped"
        );

        drop(wrapped);
        assert_eq!(tracker.get("req-1"), None);
    }

    #[tokio::test]
    async fn dispatch_abort_transport_error_returns_false_and_keeps_capability_unknown() {
        // Bind then drop a loopback listener so the port refuses connections.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let base = format!("http://{addr}");
        reset_capability_for_test(&base);

        let tracker = InflightTracker::new();
        tracker.record("req-1", "chatcmpl-req-1".to_string());
        let client = reqwest::Client::new();

        let aborted = dispatch_abort(
            &client,
            &base,
            AbortAuth::OpenaiBearer { api_key: "sk-test" },
            Some(&gate_open()),
            &tracker,
            "req-1",
        )
        .await;

        assert!(!aborted, "a transport error must not report aborted");
        assert_eq!(
            capability_for(&base),
            AbortCapability::Unknown,
            "a transport error must not poison the capability cache"
        );
        reset_capability_for_test(&base);
    }

    #[tokio::test]
    async fn dispatch_abort_unknown_request_id_sends_no_http_and_returns_false() {
        let server = MockServer::start().await;
        let base = server.uri();
        reset_capability_for_test(&base);
        Mock::given(method("POST"))
            .and(path("/abort_requests"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        // Tracker knows a different request, not `missing`.
        let tracker = InflightTracker::new();
        tracker.record("req-1", "chatcmpl-req-1".to_string());
        let client = reqwest::Client::new();

        let aborted = dispatch_abort(
            &client,
            &base,
            AbortAuth::OpenaiBearer { api_key: "sk-test" },
            Some(&gate_open()),
            &tracker,
            "missing",
        )
        .await;

        assert!(!aborted);
        assert!(server.received_requests().await.unwrap().is_empty());
        assert_eq!(capability_for(&base), AbortCapability::Unknown);
        reset_capability_for_test(&base);
    }

    #[tokio::test]
    async fn dispatch_abort_gate_none_sends_no_http_and_returns_false() {
        let server = MockServer::start().await;
        let base = server.uri();
        reset_capability_for_test(&base);
        Mock::given(method("POST"))
            .and(path("/abort_requests"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let tracker = InflightTracker::new();
        tracker.record("req-1", "chatcmpl-req-1".to_string());
        let client = reqwest::Client::new();

        let aborted = dispatch_abort(
            &client,
            &base,
            AbortAuth::OpenaiBearer { api_key: "sk-test" },
            None,
            &tracker,
            "req-1",
        )
        .await;

        assert!(!aborted);
        assert!(server.received_requests().await.unwrap().is_empty());
        assert_eq!(capability_for(&base), AbortCapability::Unknown);
        reset_capability_for_test(&base);
    }

    #[tokio::test]
    async fn dispatch_abort_204_marks_supported_and_returns_true() {
        let server = MockServer::start().await;
        let base = server.uri();
        reset_capability_for_test(&base);
        Mock::given(method("POST"))
            .and(path("/abort_requests"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let tracker = InflightTracker::new();
        tracker.record("req-1", "chatcmpl-req-1".to_string());
        let client = reqwest::Client::new();

        let aborted = dispatch_abort(
            &client,
            &base,
            AbortAuth::OpenaiBearer { api_key: "sk-test" },
            Some(&gate_open()),
            &tracker,
            "req-1",
        )
        .await;

        assert!(aborted);
        assert_eq!(capability_for(&base), AbortCapability::Supported);

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "request_ids": ["chatcmpl-req-1"] })
        );
        assert_eq!(
            requests[0].headers.get("Authorization").unwrap(),
            "Bearer sk-test"
        );
        assert_eq!(
            requests[0].headers.get("content-type").unwrap(),
            "application/json"
        );
        reset_capability_for_test(&base);
    }

    #[tokio::test]
    async fn dispatch_abort_404_405_501_marks_unsupported_and_stops_retrying() {
        for status in [404u16, 405, 501] {
            let server = MockServer::start().await;
            let base = server.uri();
            reset_capability_for_test(&base);
            Mock::given(method("POST"))
                .and(path("/abort_requests"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;

            let tracker = InflightTracker::new();
            tracker.record("req-1", "chatcmpl-req-1".to_string());
            let client = reqwest::Client::new();
            let gate = gate_open();

            let aborted = dispatch_abort(
                &client,
                &base,
                AbortAuth::OpenaiBearer { api_key: "sk-test" },
                Some(&gate),
                &tracker,
                "req-1",
            )
            .await;

            assert!(!aborted, "status {status} must not report aborted");
            assert_eq!(
                capability_for(&base),
                AbortCapability::Unsupported,
                "status {status} marks unsupported"
            );
            assert!(
                !should_attach_request_id(Some(&gate), &base),
                "status {status} disables request_id attachment"
            );

            let again = dispatch_abort(
                &client,
                &base,
                AbortAuth::OpenaiBearer { api_key: "sk-test" },
                Some(&gate),
                &tracker,
                "req-1",
            )
            .await;
            assert!(!again);
            assert_eq!(
                server.received_requests().await.unwrap().len(),
                1,
                "status {status} must not send a second HTTP request"
            );
            reset_capability_for_test(&base);
        }
    }

    #[tokio::test]
    async fn dispatch_abort_502_returns_false_and_keeps_capability_unknown() {
        let server = MockServer::start().await;
        let base = server.uri();
        reset_capability_for_test(&base);
        Mock::given(method("POST"))
            .and(path("/abort_requests"))
            .respond_with(ResponseTemplate::new(502))
            .mount(&server)
            .await;

        let tracker = InflightTracker::new();
        tracker.record("req-1", "msg_req-1".to_string());
        let client = reqwest::Client::new();

        let aborted = dispatch_abort(
            &client,
            &base,
            AbortAuth::Anthropic {
                api_key: "sk-ant-test",
                api_version: "2023-06-01",
            },
            Some(&gate_open()),
            &tracker,
            "req-1",
        )
        .await;

        assert!(!aborted);
        assert_eq!(capability_for(&base), AbortCapability::Unknown);

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].headers.get("x-api-key").unwrap(), "sk-ant-test");
        assert_eq!(
            requests[0].headers.get("anthropic-version").unwrap(),
            "2023-06-01"
        );
        reset_capability_for_test(&base);
    }

    #[tokio::test]
    async fn dispatch_abort_gate_false_sends_no_http_and_returns_false() {
        let server = MockServer::start().await;
        let base = server.uri();
        reset_capability_for_test(&base);

        let tracker = InflightTracker::new();
        tracker.record("req-1", "chatcmpl-req-1".to_string());
        let client = reqwest::Client::new();

        let aborted = dispatch_abort(
            &client,
            &base,
            AbortAuth::OpenaiBearer { api_key: "sk-test" },
            Some(&gate_closed()),
            &tracker,
            "req-1",
        )
        .await;

        assert!(!aborted);
        assert!(server.received_requests().await.unwrap().is_empty());
        assert_eq!(capability_for(&base), AbortCapability::Unknown);
        reset_capability_for_test(&base);
    }
}
