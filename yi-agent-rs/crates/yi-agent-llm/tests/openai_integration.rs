//! Integration tests for OpenaiProvider against a wiremock mock server.

use std::sync::Mutex;
use std::time::Duration;

use futures::stream::StreamExt;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use yi_agent_core::{
    ContentBlock, GenParams, ImageDetail, ImageSource, Message, Provider, ProviderError,
    ProviderEvent, ProviderRequest, ProviderResponse, Role, StopReason,
};
use yi_agent_llm::{OpenaiProvider, OpenaiProviderOpts};

/// Serialize tests that touch the `OPENAI_API_KEY` env var.
static ENV_LOCK: Mutex<()> = Mutex::new(());

const SSE_TEXT_STREAM: &str = "\
data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n\
data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n\
data: [DONE]\n\n";

const SSE_TOOL_USE_STREAM: &str = "\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_01\",\"function\":{\"name\":\"read\",\"arguments\":\"\"}}]}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"main.rs\\\"}\"}}]}}]}\n\n\
data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
data: [DONE]\n\n";

const SSE_MAX_TOKENS_STREAM: &str = "\
data: {\"choices\":[{\"delta\":{\"content\":\"truncated\"}}]}\n\n\
data: {\"choices\":[{\"finish_reason\":\"length\"}]}\n\n\
data: [DONE]\n\n";

fn provider_for(server: &MockServer) -> OpenaiProvider {
    OpenaiProvider::new(OpenaiProviderOpts {
        base_url: Some(format!("{}/v1", server.uri())),
        api_key: Some("test-key".to_string()),
        timeout: Some(Duration::from_secs(5)),
        ..Default::default()
    })
    .expect("provider construction")
}

/// Explicit `chat` style: used by tests that assert exact stream positions, so
/// the auto-fallback Notice (which only fires on default `auto`) cannot prepend
/// an extra event.
fn chat_provider_for(server: &MockServer) -> OpenaiProvider {
    OpenaiProvider::new(OpenaiProviderOpts {
        base_url: Some(format!("{}/v1", server.uri())),
        api_key: Some("test-key".to_string()),
        timeout: Some(Duration::from_secs(5)),
        api_style: Some("chat".to_string()),
        ..Default::default()
    })
    .expect("provider construction")
}

fn simple_request() -> ProviderRequest {
    ProviderRequest {
        model: "gpt-4o".to_string(),
        system: None,
        messages: vec![Message::user("hi")],
        tools: vec![],
        params: GenParams::default(),
        request_id: None,
    }
}

async fn collect_events(
    stream: futures::stream::BoxStream<'static, ProviderEvent>,
) -> Vec<ProviderEvent> {
    let mut s = stream;
    let mut out = Vec::new();
    while let Some(e) = s.next().await {
        out.push(e);
    }
    out
}

#[tokio::test]
async fn streams_text_deltas_correctly() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("Authorization", "Bearer test-key"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(SSE_TEXT_STREAM),
        )
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let stream = provider
        .call_stream(simple_request())
        .await
        .expect("stream ok");
    let events = collect_events(stream).await;

    let text: String = events
        .iter()
        .filter_map(|e| {
            if let ProviderEvent::TextDelta(t) = e {
                Some(t.clone())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(text, "Hello world");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ProviderEvent::Stop { .. }))
    );
}

#[tokio::test]
async fn accumulates_content_that_shares_a_chunk_with_finish_reason() {
    // Regression: some OpenAI-compatible gateways (e.g. reasoning-model proxies)
    // emit the final text delta in the SAME chunk that carries finish_reason.
    // The provider must still surface that text; otherwise the agent loop sees
    // an empty reply and the user gets no feedback.
    let server = MockServer::start().await;
    let body = "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n\
                data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3424,\"completion_tokens\":2,\"total_tokens\":3426}}\n\n\
                data: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let resp: ProviderResponse = provider.call(simple_request()).await.expect("call ok");

    assert_eq!(resp.stop_reason, StopReason::EndTurn);
    assert_eq!(resp.content.len(), 1, "content: {:?}", resp.content);
    match &resp.content[0] {
        ContentBlock::Text(t) => assert_eq!(t, "Hi"),
        other => panic!("expected Text, got {other:?}"),
    }
}

#[tokio::test]
async fn streams_tool_use_deltas_correctly() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(SSE_TOOL_USE_STREAM),
        )
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let stream = provider
        .call_stream(simple_request())
        .await
        .expect("stream ok");
    let events = collect_events(stream).await;

    assert!(events.iter().any(|e| matches!(
        e, ProviderEvent::ToolUseStart { id, name } if id == "call_01" && name == "read"
    )));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, ProviderEvent::ToolUseDelta { .. }))
            .count(),
        2
    );
    assert!(events.iter().any(|e| matches!(
        e, ProviderEvent::ToolUseEnd { id } if id == "call_01"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        ProviderEvent::Stop {
            reason: StopReason::EndTurn
        }
    )));
}

#[tokio::test]
async fn maps_stop_reason_max_tokens() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(SSE_MAX_TOKENS_STREAM),
        )
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let stream = provider
        .call_stream(simple_request())
        .await
        .expect("stream ok");
    let events = collect_events(stream).await;
    assert!(events.iter().any(|e| matches!(
        e,
        ProviderEvent::Stop {
            reason: StopReason::MaxTokens
        }
    )));
}

#[tokio::test]
async fn returns_auth_error_on_401() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let result = provider.call_stream(simple_request()).await;
    assert!(matches!(result, Err(ProviderError::Auth(_))));
}

#[tokio::test]
async fn returns_rate_limited_on_429() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(429).set_body_string("rate limited"))
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let result = provider.call_stream(simple_request()).await;
    assert!(matches!(result, Err(ProviderError::RateLimited)));
}

#[tokio::test]
async fn returns_server_error_on_500() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(500).set_body_string("internal error"))
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let result = provider.call_stream(simple_request()).await;
    assert!(matches!(result, Err(ProviderError::Server(_))));
}

#[tokio::test]
async fn returns_auth_error_when_no_api_key() {
    let _guard = ENV_LOCK.lock().unwrap();
    unsafe {
        std::env::remove_var("OPENAI_API_KEY");
    }
    let result = OpenaiProvider::new(OpenaiProviderOpts {
        api_key: None,
        ..Default::default()
    });
    assert!(matches!(result, Err(ProviderError::Auth(_))));
}

#[test]
fn new_does_not_fall_back_to_the_openai_env_var() {
    let _guard = ENV_LOCK.lock().unwrap();
    // 第三层已删除：key 只能经 RuntimeConfig 单点流入。
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "sk-from-env");
    }
    let result = OpenaiProvider::new(OpenaiProviderOpts::default());
    unsafe {
        std::env::remove_var("OPENAI_API_KEY");
    }
    assert!(result.is_err(), "the env var must no longer be consulted");
}

#[tokio::test]
async fn returns_invalid_request_error_on_400() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_string("bad request"))
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let result = provider.call_stream(simple_request()).await;
    assert!(matches!(result, Err(ProviderError::InvalidRequest(_))));
}

#[tokio::test]
async fn trims_trailing_slash_in_base_url() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string("data: [DONE]\n\n"),
        )
        .mount(&server)
        .await;

    let provider = OpenaiProvider::new(OpenaiProviderOpts {
        base_url: Some(format!("{}/v1/", server.uri())),
        api_key: Some("test-key".to_string()),
        timeout: Some(Duration::from_secs(5)),
        ..Default::default()
    })
    .expect("provider construction");
    let _ = provider
        .call_stream(simple_request())
        .await
        .expect("stream ok");
}

#[tokio::test]
async fn call_accumulates_full_response_end_to_end() {
    let server = MockServer::start().await;
    let body = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"Hello \"}}]}\n\n\
                data: {\"choices\":[{\"delta\":{\"content\":\"world\"}}]}\n\n\
                data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_42\",\"function\":{\"name\":\"search\",\"arguments\":\"{\\\"q\\\":\\\"rust\\\"}\"}}]}}]}\n\n\
                data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
                data: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let resp: ProviderResponse = provider.call(simple_request()).await.expect("call ok");

    assert_eq!(resp.stop_reason, StopReason::EndTurn);
    assert_eq!(resp.content.len(), 2, "expected text + tool_use");
    match &resp.content[0] {
        ContentBlock::Text(t) => assert_eq!(t, "Hello world"),
        other => panic!("expected Text, got {other:?}"),
    }
    match &resp.content[1] {
        ContentBlock::ToolUse { id, name, input } => {
            assert_eq!(id, "call_42");
            assert_eq!(name, "search");
            assert_eq!(input, &serde_json::json!({"q":"rust"}));
        }
        other => panic!("expected ToolUse, got {other:?}"),
    }
}

#[tokio::test]
async fn sends_system_message_as_role_system() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_string_contains(
            "\"role\":\"system\"",
        ))
        .and(wiremock::matchers::body_string_contains("be helpful"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string("data: [DONE]\n\n"),
        )
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let req = ProviderRequest {
        model: "gpt-4o".to_string(),
        system: None,
        messages: vec![Message::system("be helpful"), Message::user("hi")],
        tools: vec![],
        params: GenParams::default(),
        request_id: None,
    };
    let _ = provider.call_stream(req).await.expect("stream ok");
}

#[tokio::test]
async fn mid_stream_error_becomes_terminal_stop() {
    let server = MockServer::start().await;
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n\
                data: not valid json\n\n\
                data: {\"choices\":[{\"delta\":{\"content\":\"should-not-arrive\"}}]}\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let provider = chat_provider_for(&server);
    let stream = provider
        .call_stream(simple_request())
        .await
        .expect("stream ok");
    let events = collect_events(stream).await;

    assert!(matches!(&events[0], ProviderEvent::TextDelta(t) if t == "partial"));
    match &events[1] {
        ProviderEvent::StreamError(ProviderError::Stream(msg)) => {
            assert!(msg.contains("invalid SSE JSON") || msg.contains("stream error"));
        }
        _ => panic!("expected StreamError, got: {:?}", events[1]),
    }
    assert_eq!(events.len(), 2, "stream should terminate after the failure");
}

#[tokio::test]
async fn user_image_reaches_request_body_as_image_url() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_string_contains("\"image_url\""))
        .and(wiremock::matchers::body_string_contains(
            "data:image/png;base64,AAA",
        ))
        .and(wiremock::matchers::body_string_contains(
            "\"detail\":\"high\"",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string("data: [DONE]\n\n"),
        )
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let req = ProviderRequest {
        model: "gpt-4o".to_string(),
        system: None,
        messages: vec![Message {
            role: Role::User,
            content: vec![
                ContentBlock::Text("what is this?".into()),
                ContentBlock::Image {
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "AAA".into(),
                    },
                    detail: ImageDetail::High,
                    path: None,
                },
            ],
        }],
        tools: vec![],
        params: GenParams::default(),
        request_id: None,
    };
    let _ = provider.call_stream(req).await.expect("stream ok");
}

#[tokio::test]
async fn tool_result_image_reaches_request_body_as_image_url() {
    let server = MockServer::start().await;
    // The mock only matches if the body carries the image as a data URL, which
    // proves the tool-result image survived the tool -> user split.
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_string_contains("\"image_url\""))
        .and(wiremock::matchers::body_string_contains(
            "data:image/png;base64,BBB",
        ))
        .and(wiremock::matchers::body_string_contains("image attached"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string("data: [DONE]\n\n"),
        )
        .mount(&server)
        .await;

    let provider = provider_for(&server);
    let req = ProviderRequest {
        model: "gpt-4o".to_string(),
        system: None,
        messages: vec![Message::tool_results(vec![ContentBlock::ToolResult {
            tool_use_id: "call_01".into(),
            content: vec![
                ContentBlock::Text("viewed logo.png".into()),
                ContentBlock::Image {
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "BBB".into(),
                    },
                    detail: ImageDetail::Original,
                    path: None,
                },
            ],
            is_error: false,
        }])],
        tools: vec![],
        params: GenParams::default(),
        request_id: None,
    };
    let _ = provider.call_stream(req).await.expect("stream ok");
}

#[tokio::test]
async fn chat_request_carries_reasoning_effort_when_set() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_partial_json(
            serde_json::json!({"reasoning_effort": "none"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(SSE_TEXT_STREAM))
        .mount(&server)
        .await;
    let provider = OpenaiProvider::new(OpenaiProviderOpts {
        base_url: Some(format!("{}/v1", server.uri())),
        api_key: Some("k".into()),
        timeout: Some(Duration::from_secs(5)),
        api_style: Some("chat".into()),
        reasoning_effort: Some("none".into()),
        server_abort_enabled: None,
    })
    .unwrap();
    let mut req = simple_request();
    req.params.reasoning_effort = Some("none".into());
    let _ = provider.call(req).await.expect("call ok");
}

#[tokio::test]
async fn chat_request_omits_reasoning_effort_when_unset() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        // 断言请求体里根本没有 reasoning_effort 键
        .and(|req: &wiremock::Request| {
            !serde_json::from_slice::<serde_json::Value>(&req.body)
                .map(|v| v.get("reasoning_effort").is_some())
                .unwrap_or(true)
        })
        .respond_with(ResponseTemplate::new(200).set_body_string(SSE_TEXT_STREAM))
        .mount(&server)
        .await;
    let provider = OpenaiProvider::new(OpenaiProviderOpts {
        base_url: Some(format!("{}/v1", server.uri())),
        api_key: Some("k".into()),
        timeout: Some(Duration::from_secs(5)),
        api_style: Some("chat".into()),
        reasoning_effort: None,
        server_abort_enabled: None,
    })
    .unwrap();
    let _ = provider.call(simple_request()).await.expect("call ok");
}
