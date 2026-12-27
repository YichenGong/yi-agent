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
        request_id: None,
    }
}

fn anthropic(server: &MockServer) -> AnthropicProvider {
    anthropic_at(server.uri())
}

fn anthropic_at(base_url: String) -> AnthropicProvider {
    AnthropicProvider::new(AnthropicProviderOpts {
        base_url: Some(base_url),
        api_key: Some("test-key".to_string()),
        api_version: None,
        timeout: Some(Duration::from_secs(5)),
        server_abort_enabled: None,
    })
    .expect("anthropic provider")
}

/// A loopback HTTP/1.1 server whose response is *shorter than its declared
/// `Content-Length`*.
///
/// The response head is valid, so the request itself succeeds; the body starts
/// with `prefix` (a well-formed SSE prefix) and then the socket is closed while
/// `Content-Length: 100000` bytes are still owed. That is a genuine mid-stream
/// transport break: the client parses real headers and real event bytes before
/// the connection dies.
///
/// A wiremock/hyper fixture cannot produce this: hyper panics when a response
/// body is shorter than the `Content-Length` it was told to advertise, so the
/// failure surfaces as a request-builder error instead of a response-body
/// error. Writing the socket by hand is what makes the case real.
///
/// The request is read in full (head plus declared body) before the response is
/// written, so the client is never reset while still sending its request.
fn serve_truncated_sse(prefix: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback server");
    let addr = listener.local_addr().expect("read loopback address");
    let prefix = prefix.to_string();

    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("accept one request");
        socket.set_read_timeout(Some(Duration::from_secs(5))).ok();

        let mut request = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(index) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                break index + 4;
            }
            match std::io::Read::read(&mut socket, &mut chunk) {
                Ok(0) => return,
                Ok(n) => request.extend_from_slice(&chunk[..n]),
                Err(_) => return,
            }
        };

        // Drain the request body as well, so closing the socket cannot reset a
        // request the client is still writing.
        let head = String::from_utf8_lossy(&request[..head_end]).to_ascii_lowercase();
        let declared_body: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(0);
        while request.len() < head_end + declared_body {
            match std::io::Read::read(&mut socket, &mut chunk) {
                Ok(0) => break,
                Ok(n) => request.extend_from_slice(&chunk[..n]),
                Err(_) => break,
            }
        }

        let head = "HTTP/1.1 200 OK\r\n\
                    content-type: text/event-stream\r\n\
                    content-length: 100000\r\n\
                    connection: close\r\n\
                    \r\n";
        std::io::Write::write_all(&mut socket, head.as_bytes()).expect("write response head");
        std::io::Write::write_all(&mut socket, prefix.as_bytes()).expect("write body prefix");
        std::io::Write::flush(&mut socket).expect("flush the body prefix");

        // Let the client consume the bytes it was promised, then hang up with
        // 100000 - prefix.len() bytes still owed.
        std::thread::sleep(Duration::from_millis(50));
        let _ = socket.shutdown(std::net::Shutdown::Both);
    });

    format!("http://{addr}")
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
    // error. A hand-written HTTP/1.1 server promises 100000 body bytes, sends
    // valid headers plus one complete SSE event and a second partial event,
    // then hangs up. The client must therefore have parsed real events before
    // the break, and the break itself must classify as a non-timeout
    // `ProviderError::Connection` and stop the stream.
    let prefix = "event: content_block_delta\n\
            data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n\
            event: content_block_delta\n\
            data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"trunc";
    let provider = anthropic_at(serve_truncated_sse(prefix));

    let events = drain(
        provider
            .call_stream(request())
            .await
            .expect("the response headers are valid, so the request itself succeeds"),
    )
    .await;

    // The valid prefix really was delivered: without this the test could pass
    // on a connection that failed before any body arrived.
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ProviderEvent::TextDelta(text) if text == "partial")),
        "the valid SSE prefix must be delivered before the break: {events:?}"
    );

    let failure = events
        .iter()
        .find_map(|event| match event {
            ProviderEvent::StreamError(error) => Some(error),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected a typed Connection failure, got {events:?}"));

    match failure {
        ProviderError::Connection(message) => {
            assert!(!message.is_empty(), "diagnostics must not be empty");
            // A truncated body is a transport break, not the request deadline.
            assert!(
                !message.contains("timed out"),
                "a dropped connection must not be reported as a timeout: {message}"
            );
        }
        other => panic!("expected a Connection failure, got {other:?}"),
    }

    // Terminal behaviour: no success stop may follow the break, and nothing may
    // be produced after it.
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderEvent::Stop { .. })),
        "a dropped connection must never look like a completed turn: {events:?}"
    );
    let failure_index = events
        .iter()
        .position(|event| matches!(event, ProviderEvent::StreamError(_)))
        .expect("the failure index");
    assert_eq!(
        failure_index,
        events.len() - 1,
        "the failure must be the final event: {events:?}"
    );
}
