//! Integration tests for server-side abort (`X-Request-Id` + `/abort_requests`)
//! wired through `OpenaiProvider` and `AnthropicProvider`.
//!
//! Each test owns a fresh `MockServer` (unique port => unique `base_url`), so the
//! process-wide capability cache in `server_abort` never leaks between tests.

use std::sync::Arc;
use std::time::Duration;

use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use yi_agent_core::{GenParams, Message, Provider, ProviderRequest};
use yi_agent_llm::server_abort::ServerAbortGate;
use yi_agent_llm::{AnthropicProvider, AnthropicProviderOpts, OpenaiProvider, OpenaiProviderOpts};

const SSE_CHAT_STREAM: &str = "\
data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n\
data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n\
data: [DONE]\n\n";

const SSE_RESPONSES_STREAM: &str = "\
event: response.output_text.delta\n\
data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n\
event: response.completed\n\
data: {\"type\":\"response.completed\",\"response\":{}}\n\n";

const SSE_ANTHROPIC_STREAM: &str = "\
event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\n";

fn gate(enabled: bool) -> Option<ServerAbortGate> {
    Some(Arc::new(move || enabled))
}

fn request(request_id: Option<&str>) -> ProviderRequest {
    ProviderRequest {
        model: "gpt-4o".to_string(),
        system: None,
        messages: vec![Message::user("hi")],
        tools: vec![],
        params: GenParams::default(),
        request_id: request_id.map(str::to_string),
    }
}

fn anthropic_request(request_id: Option<&str>) -> ProviderRequest {
    ProviderRequest {
        model: "claude-sonnet-4-5".to_string(),
        ..request(request_id)
    }
}

fn openai_provider(
    server: &MockServer,
    style: &str,
    server_abort_enabled: Option<ServerAbortGate>,
) -> OpenaiProvider {
    OpenaiProvider::new(OpenaiProviderOpts {
        base_url: Some(format!("{}/v1", server.uri())),
        api_key: Some("test-key".to_string()),
        timeout: Some(Duration::from_secs(5)),
        api_style: Some(style.to_string()),
        reasoning_effort: None,
        server_abort_enabled,
    })
    .expect("provider construction")
}

fn anthropic_provider(
    server: &MockServer,
    server_abort_enabled: Option<ServerAbortGate>,
) -> AnthropicProvider {
    AnthropicProvider::new(AnthropicProviderOpts {
        base_url: Some(server.uri()),
        api_key: Some("ant-key".to_string()),
        api_version: Some("2023-06-01".to_string()),
        timeout: Some(Duration::from_secs(5)),
        server_abort_enabled,
    })
    .expect("provider construction")
}

async fn count_path(server: &MockServer, wanted: &str) -> usize {
    server
        .received_requests()
        .await
        .expect("received requests")
        .iter()
        .filter(|r| r.url.path() == wanted)
        .count()
}

async fn has_header(server: &MockServer, wanted_path: &str, name: &str, value: &str) -> bool {
    server
        .received_requests()
        .await
        .expect("received requests")
        .iter()
        .any(|r| {
            r.url.path() == wanted_path
                && r.headers
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v == value)
        })
}

#[tokio::test]
async fn openai_chat_attaches_request_id_and_aborts_with_chatcmpl_prefix() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("Authorization", "Bearer test-key"))
        .and(header("X-Request-Id", "test-1"))
        .respond_with(sse(SSE_CHAT_STREAM))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/abort_requests"))
        .and(header("Authorization", "Bearer test-key"))
        .and(body_json(serde_json::json!({
            "request_ids": ["chatcmpl-test-1"]
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let provider = openai_provider(&server, "chat", gate(true));
    let stream = provider
        .call_stream(request(Some("test-1")))
        .await
        .expect("stream ok");

    // Stream stays alive (held, not dropped) while the abort is dispatched.
    let aborted = provider.abort_request("test-1").await;
    assert!(aborted, "abort_request must report the 204 as accepted");

    drop(stream);
    assert_eq!(count_path(&server, "/abort_requests").await, 1);
    assert!(has_header(&server, "/v1/chat/completions", "x-request-id", "test-1").await);
}

#[tokio::test]
async fn openai_responses_attaches_request_id_and_aborts_with_resp_prefix() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(header("X-Request-Id", "test-2"))
        .respond_with(sse(SSE_RESPONSES_STREAM))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/abort_requests"))
        .and(header("Authorization", "Bearer test-key"))
        .and(body_json(serde_json::json!({
            "request_ids": ["resp_test-2"]
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let provider = openai_provider(&server, "responses", gate(true));
    let stream = provider
        .call_stream(request(Some("test-2")))
        .await
        .expect("stream ok");

    let aborted = provider.abort_request("test-2").await;
    assert!(aborted, "abort_request must report the 204 as accepted");

    drop(stream);
    assert!(has_header(&server, "/v1/responses", "x-request-id", "test-2").await);
}

#[tokio::test]
async fn openai_auto_fallback_updates_wire_id_to_chatcmpl() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(404).set_body_string(""))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("X-Request-Id", "test-fb"))
        .respond_with(sse(SSE_CHAT_STREAM))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/abort_requests"))
        .and(body_json(serde_json::json!({
            "request_ids": ["chatcmpl-test-fb"]
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let provider = openai_provider(&server, "auto", gate(true));
    let stream = provider
        .call_stream(request(Some("test-fb")))
        .await
        .expect("stream ok");

    let aborted = provider.abort_request("test-fb").await;
    assert!(aborted, "fallback must record the chat wire id");

    drop(stream);
    assert!(has_header(&server, "/v1/chat/completions", "x-request-id", "test-fb").await);
}

#[tokio::test]
async fn anthropic_attaches_request_id_and_aborts_with_msg_prefix() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", "ant-key"))
        .and(header("anthropic-version", "2023-06-01"))
        .and(header("X-Request-Id", "test-ant"))
        .respond_with(sse(SSE_ANTHROPIC_STREAM))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/abort_requests"))
        .and(header("x-api-key", "ant-key"))
        .and(header("anthropic-version", "2023-06-01"))
        .and(body_json(serde_json::json!({
            "request_ids": ["msg_test-ant"]
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let provider = anthropic_provider(&server, gate(true));
    let stream = provider
        .call_stream(anthropic_request(Some("test-ant")))
        .await
        .expect("stream ok");

    let aborted = provider.abort_request("test-ant").await;
    assert!(aborted, "abort_request must report the 204 as accepted");

    drop(stream);
    assert!(has_header(&server, "/v1/messages", "x-request-id", "test-ant").await);
}

#[tokio::test]
async fn gate_disabled_skips_header_and_abort_request() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(sse(SSE_CHAT_STREAM))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/abort_requests"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let provider = openai_provider(&server, "chat", gate(false));
    let stream = provider
        .call_stream(request(Some("test-off")))
        .await
        .expect("stream ok");

    let aborted = provider.abort_request("test-off").await;
    assert!(!aborted, "closed gate must refuse to abort");

    drop(stream);
    let requests = server.received_requests().await.expect("received requests");
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/abort_requests")
            .count(),
        0,
        "closed gate must send zero /abort_requests"
    );
    assert!(
        !requests
            .iter()
            .filter(|r| r.url.path() == "/v1/chat/completions")
            .any(|r| r.headers.contains_key("x-request-id")),
        "closed gate must not attach X-Request-Id"
    );
}

#[tokio::test]
async fn unsupported_404_caches_and_stops_sending_header_on_next_request() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(sse(SSE_CHAT_STREAM))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/abort_requests"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;

    let provider = openai_provider(&server, "chat", gate(true));

    // First request: attaches X-Request-Id; abort hits 404 -> unsupported.
    let stream = provider
        .call_stream(request(Some("test-u1")))
        .await
        .expect("stream ok");
    let aborted = provider.abort_request("test-u1").await;
    assert!(!aborted, "404 must not report aborted");
    drop(stream);
    assert!(has_header(&server, "/v1/chat/completions", "x-request-id", "test-u1").await);

    // Second request on the same base_url: capability is cached Unsupported.
    let stream = provider
        .call_stream(request(Some("test-u2")))
        .await
        .expect("stream ok");
    let aborted_again = provider.abort_request("test-u2").await;
    assert!(!aborted_again, "cached unsupported must not abort");
    drop(stream);

    let requests = server.received_requests().await.expect("received requests");
    let chat: Vec<_> = requests
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .collect();
    assert_eq!(chat.len(), 2, "both requests must reach chat completions");
    assert!(
        chat[0].headers.contains_key("x-request-id"),
        "first request must attach X-Request-Id"
    );
    assert!(
        !chat[1].headers.contains_key("x-request-id"),
        "second request must NOT attach X-Request-Id after 404 caching"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/abort_requests")
            .count(),
        1,
        "only the first abort may hit the wire"
    );
}

fn sse(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

/// Dropping the `call_stream` future while it is still awaiting response
/// headers (Stop during prefill) must leave no in-flight entry behind: a later
/// `abort_request` must find nothing (return `false`, send zero HTTP).
#[tokio::test]
async fn openai_dropped_call_stream_mid_send_leaves_no_inflight_entry() {
    let server = MockServer::start().await;
    // Delay the response headers well past our drop timeout so the future is
    // cancelled mid-`.send().await`.
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("X-Request-Id", "rt-x"))
        .respond_with(sse(SSE_CHAT_STREAM).set_delay(Duration::from_millis(300)))
        .mount(&server)
        .await;

    let provider = openai_provider(&server, "chat", gate(true));
    let dropped = tokio::time::timeout(
        Duration::from_millis(100),
        provider.call_stream(request(Some("rt-x"))),
    )
    .await;
    assert!(
        dropped.is_err(),
        "call_stream must still be awaiting headers when the timeout drops it"
    );

    assert!(
        !provider.abort_request("rt-x").await,
        "a dropped call must leave no in-flight entry to abort"
    );
    assert_eq!(
        count_path(&server, "/abort_requests").await,
        0,
        "no in-flight entry means zero /abort_requests"
    );
}

#[tokio::test]
async fn anthropic_dropped_call_stream_mid_send_leaves_no_inflight_entry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("X-Request-Id", "rt-a"))
        .respond_with(sse(SSE_ANTHROPIC_STREAM).set_delay(Duration::from_millis(300)))
        .mount(&server)
        .await;

    let provider = anthropic_provider(&server, gate(true));
    let dropped = tokio::time::timeout(
        Duration::from_millis(100),
        provider.call_stream(anthropic_request(Some("rt-a"))),
    )
    .await;
    assert!(
        dropped.is_err(),
        "call_stream must still be awaiting headers when the timeout drops it"
    );

    assert!(
        !provider.abort_request("rt-a").await,
        "a dropped call must leave no in-flight entry to abort"
    );
    assert_eq!(
        count_path(&server, "/abort_requests").await,
        0,
        "no in-flight entry means zero /abort_requests"
    );
}
