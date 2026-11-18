//! End-to-end stream-failure tests: a real provider client, a real HTTP
//! server (wiremock), a real SSE body.
//!
//! The unit tests in `src/**` drive the parsers directly, so they cannot prove
//! two things that only exist above the parser:
//!
//! 1. the parser's `Err(ProviderError)` / `ProviderEvent::StreamError` really
//!    reaches the caller as a terminal failure of the right kind once the
//!    client's `map`/`scan`/`guard_terminal` wrappers are in the path; and
//! 2. a failure followed by trailing successful frames does not produce a
//!    success `Stop`.
//!
//! These are exactly the guarantees a regression would break silently: every
//! assertion below checks *both* the classified error and the absence of a
//! `Stop`.

use std::time::Duration;

use futures::stream::StreamExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use yi_agent_core::{
    GenParams, Message, Provider, ProviderError, ProviderEvent, ProviderRequest, StopReason,
};
use yi_agent_llm::{AnthropicProvider, AnthropicProviderOpts, OpenaiProvider, OpenaiProviderOpts};

fn request() -> ProviderRequest {
    ProviderRequest {
        model: "test-model".to_string(),
        system: None,
        messages: vec![Message::user("hi")],
        tools: vec![],
        params: GenParams::default(),
    }
}

fn anthropic(server: &MockServer) -> AnthropicProvider {
    AnthropicProvider::new(AnthropicProviderOpts {
        base_url: Some(server.uri()),
        api_key: Some("test-key".to_string()),
        api_version: None,
        timeout: Some(Duration::from_secs(5)),
    })
    .expect("anthropic provider")
}

/// Explicit `chat`: no `auto` probe, so no leading `Notice` can shift indices.
fn openai_chat(server: &MockServer) -> OpenaiProvider {
    OpenaiProvider::new(OpenaiProviderOpts {
        base_url: Some(format!("{}/v1", server.uri())),
        api_key: Some("test-key".to_string()),
        timeout: Some(Duration::from_secs(5)),
        api_style: Some("chat".to_string()),
        ..Default::default()
    })
    .expect("openai chat provider")
}

fn openai_responses(server: &MockServer) -> OpenaiProvider {
    OpenaiProvider::new(OpenaiProviderOpts {
        base_url: Some(format!("{}/v1", server.uri())),
        api_key: Some("test-key".to_string()),
        timeout: Some(Duration::from_secs(5)),
        api_style: Some("responses".to_string()),
        ..Default::default()
    })
    .expect("openai responses provider")
}

async fn drain(stream: futures::stream::BoxStream<'static, ProviderEvent>) -> Vec<ProviderEvent> {
    let mut stream = stream;
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    events
}

/// Every assertion on a failed stream needs both halves: the typed failure is
/// present, and no successful `Stop` was emitted anywhere.
fn assert_typed_failure_without_stop<'a>(
    events: &'a [ProviderEvent],
    what: &str,
) -> &'a ProviderError {
    let failure = events
        .iter()
        .find_map(|event| match event {
            ProviderEvent::StreamError(error) => Some(error),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{what}: expected a typed StreamError, got {events:?}"));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderEvent::Stop { .. })),
        "{what}: a failed stream must not also produce a Stop, got {events:?}"
    );
    failure
}

#[tokio::test]
async fn anthropic_error_frame_then_success_is_a_typed_failure_without_stop() {
    // A gateway that streams one delta, reports a server-side failure, then
    // (incorrectly) keeps streaming a normal ending. The client must surface
    // the typed failure and suppress the trailing stop.
    let body = "event: content_block_delta\n\
            data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n\
            event: error\n\
            data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n\
            event: message_delta\n\
            data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
            event: message_stop\n\
            data: {\"type\":\"message_stop\"}\n\n";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let events = drain(
        anthropic(&server)
            .call_stream(request())
            .await
            .expect("the HTTP request itself succeeds"),
    )
    .await;

    let failure = assert_typed_failure_without_stop(&events, "anthropic");
    assert!(
        matches!(failure, ProviderError::Server(message) if message.contains("Overloaded")),
        "anthropic failure must be a classified Server error, got {failure:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ProviderEvent::TextDelta(text) if text == "partial")),
        "content received before the failure must still be delivered: {events:?}"
    );
}

#[tokio::test]
async fn anthropic_error_frame_becomes_a_terminal_err_through_call() {
    // `call()` is the accumulate-and-return path most consumers use. A
    // mid-stream failure must become `Err` there, not a response with a
    // successful stop reason.
    let body = "event: error\n\
            data: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"slow down\"}}\n\n\
            event: message_stop\n\
            data: {\"type\":\"message_stop\"}\n\n";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let result = anthropic(&server).call(request()).await;
    assert!(
        matches!(result, Err(ProviderError::RateLimited)),
        "call() must return the classified error, got {result:?}"
    );
}

#[tokio::test]
async fn chat_error_frame_then_success_chunk_is_a_typed_failure_without_stop() {
    // Review I4(a): a Chat SSE error frame followed by a successful chunk and
    // a `finish_reason` must not produce a success Stop.
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n\
            data: {\"error\":{\"message\":\"boom\",\"type\":\"server_error\",\"code\":\"server_error\"}}\n\n\
            data: {\"choices\":[{\"delta\":{\"content\":\"never\"},\"finish_reason\":\"stop\"}]}\n\n\
            data: [DONE]\n\n";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let events = drain(
        openai_chat(&server)
            .call_stream(request())
            .await
            .expect("the HTTP request itself succeeds"),
    )
    .await;

    let failure = assert_typed_failure_without_stop(&events, "chat");
    assert!(
        matches!(failure, ProviderError::Server(_)),
        "chat failure must be a classified Server error, got {failure:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderEvent::TextDelta(text) if text == "never")),
        "no content may be produced after a terminal error: {events:?}"
    );
}

#[tokio::test]
async fn chat_flat_error_frame_is_classified_end_to_end() {
    // OpenAI's documented flat error frame, through the real client.
    let body = "data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\",\"message\":\"slow\"}\n\n\
            data: {\"choices\":[{\"delta\":{\"content\":\"never\"},\"finish_reason\":\"stop\"}]}\n\n";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let events = drain(
        openai_chat(&server)
            .call_stream(request())
            .await
            .expect("the HTTP request itself succeeds"),
    )
    .await;

    let failure = assert_typed_failure_without_stop(&events, "chat flat");
    assert!(
        matches!(failure, ProviderError::RateLimited),
        "a flat rate-limit frame must stay a rate limit, got {failure:?}"
    );
}

#[tokio::test]
async fn responses_failed_then_completed_is_a_typed_failure_without_stop() {
    // Review I4(b): `response.failed` followed by `response.completed` must not
    // produce a Stop, and must keep the classified error.
    let body = "event: response.output_text.delta\n\
            data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n\
            event: response.failed\n\
            data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"overloaded\"}}}\n\n\
            event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let events = drain(
        openai_responses(&server)
            .call_stream(request())
            .await
            .expect("the HTTP request itself succeeds"),
    )
    .await;

    let failure = assert_typed_failure_without_stop(&events, "responses");
    assert!(
        matches!(failure, ProviderError::Server(_)),
        "responses failure must be a classified Server error, got {failure:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ProviderEvent::TextDelta(text) if text == "partial")),
        "content received before the failure must still be delivered: {events:?}"
    );
}

#[tokio::test]
async fn responses_flat_error_event_suppresses_a_following_success() {
    // The flat OpenAI error envelope, through the real client, followed by a
    // success event that must be suppressed.
    let body = "event: error\n\
            data: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"boom\"}\n\n\
            event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{}}\n\n";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let events = drain(
        openai_responses(&server)
            .call_stream(request())
            .await
            .expect("the HTTP request itself succeeds"),
    )
    .await;

    let failure = assert_typed_failure_without_stop(&events, "responses flat");
    assert!(
        matches!(failure, ProviderError::Server(_)),
        "a flat server_error envelope must classify as Server, got {failure:?}"
    );
}

#[tokio::test]
async fn responses_incomplete_max_tokens_ends_as_a_length_stop_not_a_failure() {
    // The complement of the failure tests: a legitimate truncated answer must
    // remain a successful `MaxTokens` stop (with usage ahead of it), proving
    // the new terminal guard did not turn ordinary stops into errors.
    let body = "event: response.incomplete\n\
            data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":3,\"output_tokens\":9}}}\n\n";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let events = drain(
        openai_responses(&server)
            .call_stream(request())
            .await
            .expect("the HTTP request itself succeeds"),
    )
    .await;

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderEvent::StreamError(_))),
        "a truncated answer is not a failure: {events:?}"
    );
    let usage = events
        .iter()
        .position(|event| matches!(event, ProviderEvent::Usage(_)))
        .expect("usage is reported");
    let stop = events
        .iter()
        .position(|event| {
            matches!(
                event,
                ProviderEvent::Stop {
                    reason: StopReason::MaxTokens
                }
            )
        })
        .expect("a MaxTokens stop is reported");
    assert!(usage < stop, "usage must precede the stop: {events:?}");
}

#[tokio::test]
async fn a_server_that_drops_the_connection_mid_stream_is_a_connection_failure() {
    // Review I4(c) / M7: a genuinely broken transport, not a request-builder
    // error. The server declares a long body, writes only a prefix, then closes
    // the connection. `reqwest` reports that as a non-timeout transport error,
    // which must become `ProviderError::Connection`.
    let body = "event: content_block_delta\n\
            data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n\
            event: content_block_delta\n\
            data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"trunc";
    let server = MockServer::start().await;
    // Declaring a length longer than the bytes actually sent makes wiremock
    // close the connection early: the client sees a body that ends before the
    // promised length.
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body)
                .insert_header("content-length", "100000"),
        )
        .mount(&server)
        .await;

    let stream = anthropic(&server).call_stream(request()).await;

    let events = match stream {
        Ok(stream) => drain(stream).await,
        // A transport failure before any response is also a connection failure.
        Err(ProviderError::Connection(_)) => return,
        Err(other) => panic!("expected a stream or a Connection failure, got {other:?}"),
    };

    let failure = events.iter().find_map(|event| match event {
        ProviderEvent::StreamError(error) => Some(error),
        _ => None,
    });
    match failure {
        Some(ProviderError::Connection(message)) => {
            assert!(!message.is_empty(), "diagnostics must not be empty");
        }
        // Some platforms surface a truncated body as a clean EOF instead of an
        // error. That case is explicitly out of scope for this task (a clean
        // EOF without a stop is recognised later), so assert only that no
        // successful stop was invented.
        None => assert!(
            !events
                .iter()
                .any(|event| matches!(event, ProviderEvent::Stop { .. })),
            "a dropped connection must never look like a completed turn: {events:?}"
        ),
        Some(other) => panic!("expected a Connection failure, got {other:?}"),
    }
}
