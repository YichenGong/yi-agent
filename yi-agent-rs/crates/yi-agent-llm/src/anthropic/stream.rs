//! SSE stream parser for Anthropic streaming responses.
//!
//! Reads raw bytes from a `reqwest` response stream and emits `ProviderEvent`s.
//! Handles the standard SSE wire format: `event: <name>\n` / `data: <json>\n` / `\n` (event boundary).

use std::collections::HashMap;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::Stream;
use serde_json::Value;

use yi_agent_core::provider::TokenUsage;
use yi_agent_core::{ProviderError, ProviderEvent, ReasoningKind, StopReason};

use crate::sse::{SseFrame, SseStreamCore};

/// Converts a `Stream<Item = Result<Bytes, reqwest::Error>>` into a
/// `Stream<Item = Result<ProviderEvent, ProviderError>>`.
pub struct AnthropicStream<S> {
    core: SseStreamCore<S>,
    /// Maps content block index → tool_use_id (set on content_block_start, read on delta/stop).
    block_ids: HashMap<usize, String>,
    /// Queued Stop event from a message_delta that carried both usage and stop_reason.
    /// Emitted on the next `poll_next` call, after the Usage event.
    pending_stop: Option<StopReason>,
    /// 进行中的 thinking / redacted_thinking 块缓冲：index → 已累积内容。
    /// signature 分段到达，故必须缓冲到 content_block_stop 才能产出完整块。
    thinking_buffers: HashMap<usize, ThinkingBuffer>,
    /// Latched once a terminal event (an error) has been emitted. A failure is
    /// final: a later `message_delta`/`message_stop` must never turn a broken
    /// response into a successful `Stop`.
    stopped: bool,
}

/// 进行中的 thinking 块累积状态。
#[derive(Default)]
struct ThinkingBuffer {
    /// 明文摘要（thinking_delta 累积）。
    text: String,
    /// 凭证载荷（signature_delta 累积，或 redacted 的一次性 data）。
    token: Option<yi_agent_core::ThinkingToken>,
}

impl<S> AnthropicStream<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    pub fn new(inner: S) -> Self {
        Self {
            core: SseStreamCore::new(inner),
            block_ids: HashMap::new(),
            pending_stop: None,
            thinking_buffers: HashMap::new(),
            stopped: false,
        }
    }

    /// Try to parse one SSE frame into a `ProviderEvent`.
    /// Returns `Ok(None)` for frames that don't emit an event (ping, message_start, etc).
    fn parse_frame(&mut self, frame: SseFrame) -> Result<Option<ProviderEvent>, ProviderError> {
        // Already terminal: swallow everything that follows, so a stray frame
        // cannot resurrect a failed response.
        if self.stopped {
            return Ok(None);
        }
        let data: Value = serde_json::from_str(&frame.data).map_err(|e| {
            ProviderError::Stream(format!("invalid SSE JSON: {e}; data: {}", frame.data))
        })?;

        let event_type = data.get("type").and_then(Value::as_str).unwrap_or("");

        match event_type {
            "content_block_start" => {
                let index = data.get("index").and_then(Value::as_u64).ok_or_else(|| {
                    ProviderError::Stream("content_block_start missing index".into())
                })? as usize;
                let block = data.get("content_block").cloned().unwrap_or(Value::Null);
                let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");

                if block_type == "thinking" {
                    self.thinking_buffers
                        .insert(index, ThinkingBuffer::default());
                    return Ok(None);
                }
                if block_type == "redacted_thinking" {
                    let data = block
                        .get("data")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    self.thinking_buffers.insert(
                        index,
                        ThinkingBuffer {
                            text: String::new(),
                            token: Some(yi_agent_core::ThinkingToken::Redacted(data)),
                        },
                    );
                    return Ok(None);
                }
                if block_type == "tool_use" {
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    self.block_ids.insert(index, id.clone());
                    return Ok(Some(ProviderEvent::ToolUseStart { id, name }));
                }
                Ok(None)
            }
            "content_block_delta" => {
                let index = data.get("index").and_then(Value::as_u64).ok_or_else(|| {
                    ProviderError::Stream("content_block_delta missing index".into())
                })? as usize;
                let delta = data.get("delta").cloned().unwrap_or(Value::Null);
                let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");

                match delta_type {
                    "text_delta" => {
                        let text = delta
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        Ok(Some(ProviderEvent::TextDelta(text)))
                    }
                    "input_json_delta" => {
                        let partial_json = delta
                            .get("partial_json")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let id = self.block_ids.get(&index).cloned().ok_or_else(|| {
                            ProviderError::Stream(format!(
                                "input_json_delta for unknown block index {index}"
                            ))
                        })?;
                        Ok(Some(ProviderEvent::ToolUseDelta { id, partial_json }))
                    }
                    "thinking_delta" => {
                        let text = delta.get("thinking").and_then(Value::as_str).unwrap_or("");
                        if let Some(buf) = self.thinking_buffers.get_mut(&index) {
                            buf.text.push_str(text);
                        }
                        if text.is_empty() {
                            return Ok(None);
                        }
                        Ok(Some(ProviderEvent::ReasoningDelta {
                            text: text.to_string(),
                            kind: ReasoningKind::Summary,
                        }))
                    }
                    "signature_delta" => {
                        let sig = delta.get("signature").and_then(Value::as_str).unwrap_or("");
                        if let Some(buf) = self.thinking_buffers.get_mut(&index) {
                            // 分段拼接：少一段即回传失败。
                            let buf_token = buf.token.get_or_insert_with(|| {
                                yi_agent_core::ThinkingToken::Signature(String::new())
                            });
                            if let yi_agent_core::ThinkingToken::Signature(s) = buf_token {
                                s.push_str(sig);
                            }
                        }
                        Ok(None)
                    }
                    _ => Ok(None),
                }
            }
            "content_block_stop" => {
                let index = data.get("index").and_then(Value::as_u64).ok_or_else(|| {
                    ProviderError::Stream("content_block_stop missing index".into())
                })? as usize;
                if let Some(buf) = self.thinking_buffers.remove(&index) {
                    let token = buf
                        .token
                        .unwrap_or_else(|| yi_agent_core::ThinkingToken::Signature(String::new()));
                    // 无凭证且无明文：空块无意义，不产出。
                    let meaningful = !buf.text.is_empty()
                        || !matches!(
                            token,
                            yi_agent_core::ThinkingToken::Signature(ref s) if s.is_empty()
                        );
                    if meaningful {
                        return Ok(Some(ProviderEvent::ThinkingBlock {
                            text: buf.text,
                            token,
                        }));
                    }
                    return Ok(None);
                }
                if let Some(id) = self.block_ids.remove(&index) {
                    Ok(Some(ProviderEvent::ToolUseEnd { id }))
                } else {
                    Ok(None)
                }
            }
            "message_delta" => {
                let delta = data.get("delta").cloned().unwrap_or(Value::Null);
                let usage = data.get("usage").cloned();
                let stop_reason =
                    delta
                        .get("stop_reason")
                        .and_then(Value::as_str)
                        .map(|reason_str| match reason_str {
                            "end_turn" => StopReason::EndTurn,
                            // `tool_use` 表示「模型要求执行工具」，属于「继续」
                            // 而非「终止」：agent 循环靠内容里的 ToolUse 块决定是
                            // 否执行，`Other` 会让它直接中断。与 OpenAI 的
                            // finish_reason=tool_calls 归一为 EndTurn 同源。
                            "tool_use" => StopReason::EndTurn,
                            "max_tokens" => StopReason::MaxTokens,
                            "stop_sequence" => StopReason::StopSequence,
                            other => StopReason::Other(other.to_string()),
                        });

                // If we have usage, emit Usage first and queue Stop for next poll.
                if let Some(u) = usage {
                    let output_tokens =
                        u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
                    if let Some(reason) = stop_reason {
                        self.pending_stop = Some(reason);
                    }
                    return Ok(Some(ProviderEvent::Usage(TokenUsage {
                        input_tokens: 0,
                        output_tokens,
                        cache_creation_input_tokens: None,
                        cache_read_input_tokens: None,
                        reasoning_tokens: None,
                        // Anthropic 原生：`input_tokens` 不含缓存命中。
                        input_tokens_exclude_cache: true,
                    })));
                }

                // No usage — just emit Stop if present.
                if let Some(reason) = stop_reason {
                    Ok(Some(ProviderEvent::Stop { reason }))
                } else {
                    Ok(None)
                }
            }
            "message_start" => {
                let usage = data
                    .get("message")
                    .and_then(|m| m.get("usage"))
                    .cloned()
                    .unwrap_or(Value::Null);
                if usage.is_null() {
                    return Ok(None);
                }
                let input_tokens = usage
                    .get("input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                let cache_creation_input_tokens = usage
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
                    .map(|v| v as u32);
                let cache_read_input_tokens = usage
                    .get("cache_read_input_tokens")
                    .and_then(Value::as_u64)
                    .map(|v| v as u32);
                Ok(Some(ProviderEvent::Usage(TokenUsage {
                    input_tokens,
                    output_tokens: 0,
                    cache_creation_input_tokens,
                    cache_read_input_tokens,
                    reasoning_tokens: None,
                    // Anthropic 原生：`input_tokens` 不含缓存命中。
                    input_tokens_exclude_cache: true,
                })))
            }
            "message_stop" | "ping" => Ok(None),
            "error" => {
                // The protocol reports failures as `error.type` (`overloaded_error`,
                // `rate_limit_error`, ...). Mapping them all to `Stream` erased the
                // difference between "the server is momentarily overloaded" and
                // "this key is wrong", so a transient fault could never be retried.
                self.stopped = true;
                Err(crate::stream_error::classify_stream_error(
                    data.get("error").unwrap_or(&Value::Null),
                ))
            }
            _ => Ok(None),
        }
    }
}

impl<S> Stream for AnthropicStream<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    type Item = Result<ProviderEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            // 先发挂起的 Stop（来自同时带 usage + stop_reason 的 message_delta），
            // 必须早于取帧，才能保证 Stop 排在 Usage 之后。
            if let Some(reason) = self.pending_stop.take() {
                return Poll::Ready(Some(Ok(ProviderEvent::Stop { reason })));
            }

            match self.core.poll_next_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Some(Err(e))),
                Poll::Ready(Some(Ok(frame))) => match self.parse_frame(frame) {
                    Ok(Some(event)) => return Poll::Ready(Some(Ok(event))),
                    Ok(None) => continue,
                    Err(e) => return Poll::Ready(Some(Err(e))),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;
    use futures::stream::StreamExt;

    /// Helper: feed bytes through an AnthropicStream and collect all events.
    async fn collect_events(chunks: Vec<&[u8]>) -> Vec<Result<ProviderEvent, ProviderError>> {
        let inner = stream::iter(
            chunks
                .into_iter()
                .map(|c| Ok::<_, reqwest::Error>(Bytes::copy_from_slice(c))),
        );
        let mut s = AnthropicStream::new(inner);
        let mut out = Vec::new();
        while let Some(item) = s.next().await {
            out.push(item);
        }
        out
    }

    #[tokio::test]
    async fn parses_text_delta_sequence() {
        let body = "event: message_start\ndata: {\"type\":\"message_start\"}\n\n\
             event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" world\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
             event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
             event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;

        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        // 3 events: TextDelta("Hello"), TextDelta(" world"), Stop{EndTurn}.
        // (content_block_stop for a text block emits None — no ToolUseEnd.)
        assert_eq!(events.len(), 3);
        assert!(matches!(&events[0], ProviderEvent::TextDelta(t) if t == "Hello"));
        assert!(matches!(&events[1], ProviderEvent::TextDelta(t) if t == " world"));
        assert!(matches!(
            &events[2],
            ProviderEvent::Stop {
                reason: StopReason::EndTurn
            }
        ));
    }

    #[tokio::test]
    async fn parses_tool_use_with_partial_json() {
        let body = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_01\",\"name\":\"read\",\"input\":{}}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"main.rs\\\"}\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
             event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;

        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        // 5 events: ToolUseStart, 2x ToolUseDelta, ToolUseEnd, Stop.
        assert_eq!(events.len(), 5);
        match &events[0] {
            ProviderEvent::ToolUseStart { id, name } => {
                assert_eq!(id, "toolu_01");
                assert_eq!(name, "read");
            }
            _ => panic!("expected ToolUseStart"),
        }
        match &events[1] {
            ProviderEvent::ToolUseDelta { id, partial_json } => {
                assert_eq!(id, "toolu_01");
                assert_eq!(partial_json, "{\"path\":");
            }
            _ => panic!("expected ToolUseDelta"),
        }
        match &events[2] {
            ProviderEvent::ToolUseDelta { id, partial_json } => {
                assert_eq!(id, "toolu_01");
                assert_eq!(partial_json, "\"main.rs\"}");
            }
            _ => panic!("expected ToolUseDelta"),
        }
        match &events[3] {
            ProviderEvent::ToolUseEnd { id } => assert_eq!(id, "toolu_01"),
            _ => panic!("expected ToolUseEnd"),
        }
        match &events[4] {
            ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            } => {}
            _ => panic!("expected Stop{{EndTurn}}"),
        }
    }

    #[tokio::test]
    async fn handles_chunk_splits_inside_line() {
        // Simulate the case where a SSE event is split across multiple byte chunks.
        let full = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n".to_string();
        // Split into "event: content_block_delta\nda" and the rest.
        let split_at = "event: content_block_delta\nda".len();
        let part1 = &full.as_bytes()[..split_at];
        let part2 = &full.as_bytes()[split_at..];

        let events = collect_events(vec![part1, part2]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], ProviderEvent::TextDelta(t) if t == "Hello"));
    }

    #[tokio::test]
    async fn handles_chunk_split_inside_multibyte_utf8() {
        // "你好" is 6 bytes in UTF-8: E4 BD A0 E5 A5 BD.
        // Split after 3 bytes (inside the first character) to simulate TCP fragmentation.
        let text = "你好";
        let text_bytes = text.as_bytes();
        // Build an SSE event containing "你好" in the text field.
        let full = format!(
            "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{}\"}}}}\n\n",
            text
        );
        let full_bytes = full.into_bytes();
        // Find where "你好" starts in the full byte stream and split in the middle of it.
        let text_start = full_bytes
            .windows(text_bytes.len())
            .position(|w| w == text_bytes)
            .expect("text bytes should be present");
        let split_at = text_start + 3; // middle of first character (3 bytes)
        let part1 = &full_bytes[..split_at];
        let part2 = &full_bytes[split_at..];

        let events = collect_events(vec![part1, part2]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 1, "expected exactly one event");
        match &events[0] {
            ProviderEvent::TextDelta(t) => assert_eq!(t, "你好", "text should be intact"),
            _ => panic!("expected TextDelta"),
        }
    }

    #[tokio::test]
    async fn maps_stop_reasons_correctly() {
        for (input, expected) in [
            ("end_turn", StopReason::EndTurn),
            ("max_tokens", StopReason::MaxTokens),
            ("stop_sequence", StopReason::StopSequence),
            // Anthropic 用 `tool_use` 表示「模型要求执行工具」。agent 循环靠内容里
            // 的 ToolUse 块决定是否执行，而 `Other` 会被当成终止原因直接中断
            // （agent.rs 的 StopReason::Other 分支），故必须归一为 EndTurn，与
            // OpenAI 的 finish_reason=tool_calls 处理一致。
            ("tool_use", StopReason::EndTurn),
        ] {
            let body = format!(
                "event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"{}\"}}}}\n\n",
                input
            );
            let bytes = body.into_bytes();
            let events = collect_events(vec![bytes.as_slice()]).await;
            let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
            assert_eq!(events.len(), 1, "input: {}", input);
            match &events[0] {
                ProviderEvent::Stop { reason } => assert_eq!(*reason, expected),
                _ => panic!("expected Stop for input {}", input),
            }
        }
    }

    #[tokio::test]
    async fn ignores_ping_and_message_start() {
        let body = "event: ping\ndata: {\"type\":\"ping\"}\n\n\
             event: message_start\ndata: {\"type\":\"message_start\",\"message\":{}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn surfaces_sse_error_event() {
        let body =
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"overloaded\"}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        assert_eq!(events.len(), 1);
        match &events[0] {
            // The type is absent from this frame, so it cannot be classified
            // further; the message still carries the upstream text.
            Err(ProviderError::Stream(msg)) => assert!(msg.contains("overloaded"), "got: {msg}"),
            _ => panic!("expected Stream error"),
        }
    }

    #[tokio::test]
    async fn classifies_overloaded_error_as_a_server_fault() {
        let body = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        assert_eq!(events.len(), 1);
        match &events[0] {
            Err(ProviderError::Server(msg)) => {
                assert!(msg.contains("Overloaded"), "diagnostics: {msg}");
                assert!(msg.contains("overloaded_error"), "diagnostics: {msg}");
            }
            other => panic!("expected a Server error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn classifies_an_api_error_as_a_server_fault() {
        let body = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"boom\"}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        assert!(
            matches!(&events[0], Err(ProviderError::Server(_))),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn classifies_rate_limit_and_auth_errors() {
        for (error_type, expected) in [
            ("rate_limit_error", "rate"),
            ("authentication_error", "auth"),
            ("permission_error", "auth"),
            ("invalid_request_error", "invalid"),
        ] {
            let body = format!(
                "event: error\ndata: {{\"type\":\"error\",\"error\":{{\"type\":\"{error_type}\",\"message\":\"m\"}}}}\n\n"
            );
            let events = collect_events(vec![body.as_bytes()]).await;
            let ok = matches!(
                (expected, &events[0]),
                ("rate", Err(ProviderError::RateLimited))
                    | ("auth", Err(ProviderError::Auth(_)))
                    | ("invalid", Err(ProviderError::InvalidRequest(_)))
            );
            assert!(ok, "{error_type} -> {expected}, got {:?}", events[0]);
        }
    }

    #[tokio::test]
    async fn an_unknown_error_type_stays_terminal_but_keeps_its_diagnostics() {
        let body = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"mystery_error\",\"message\":\"what\"}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        match &events[0] {
            Err(ProviderError::Stream(msg)) => {
                assert!(
                    msg.contains("mystery_error") && msg.contains("what"),
                    "got: {msg}"
                );
            }
            other => panic!("an unknown error must stay a Stream error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_error_event_suppresses_a_later_successful_stop() {
        // Review M9: the Anthropic parser itself must latch the terminal state.
        // The client's `scan` guard also stops the stream, but relying on it
        // alone means a parser-level test would show a success Stop after the
        // failure — exactly the "looks complete" bug this task is fixing.
        let body = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n\
             event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n\
             event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
             event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let events = collect_events(vec![body.as_bytes()]).await;

        assert_eq!(
            events.len(),
            2,
            "nothing may follow a terminal error: {events:?}"
        );
        assert!(
            matches!(&events[0], Ok(ProviderEvent::TextDelta(text)) if text == "partial"),
            "{events:?}"
        );
        assert!(
            matches!(
                &events[1],
                Err(ProviderError::Server(message)) if message.contains("Overloaded")
            ),
            "{events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Ok(ProviderEvent::Stop { .. }))),
            "a failure must not be reported as a successful stop: {events:?}"
        );
    }

    #[tokio::test]
    async fn parses_message_start_usage() {
        let body = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":120,\"cache_creation_input_tokens\":10,\"cache_read_input_tokens\":5}}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 1);
        match &events[0] {
            ProviderEvent::Usage(u) => {
                assert_eq!(u.input_tokens, 120);
                assert_eq!(u.output_tokens, 0);
                assert_eq!(u.cache_creation_input_tokens, Some(10));
                assert_eq!(u.cache_read_input_tokens, Some(5));
            }
            _ => panic!("expected Usage event"),
        }
    }

    #[tokio::test]
    async fn parses_message_start_usage_no_cache_fields() {
        let body = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":50}}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 1);
        match &events[0] {
            ProviderEvent::Usage(u) => {
                assert_eq!(u.input_tokens, 50);
                assert_eq!(u.cache_creation_input_tokens, None);
                assert_eq!(u.cache_read_input_tokens, None);
            }
            _ => panic!("expected Usage event"),
        }
    }

    #[tokio::test]
    async fn parses_message_delta_usage() {
        let body = "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":45}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 2);
        match &events[0] {
            ProviderEvent::Usage(u) => {
                assert_eq!(u.input_tokens, 0);
                assert_eq!(u.output_tokens, 45);
                assert_eq!(u.cache_creation_input_tokens, None);
                assert_eq!(u.cache_read_input_tokens, None);
            }
            _ => panic!("expected Usage event first"),
        }
        assert!(matches!(
            &events[1],
            ProviderEvent::Stop {
                reason: StopReason::EndTurn
            }
        ));
    }

    #[tokio::test]
    async fn thinking_block_concatenates_fragmented_signature() {
        let body = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"let me \"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"think\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"AAA\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"BBB\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"CCC\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
             event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_events(vec![bytes.as_slice()])
            .await
            .into_iter()
            .filter_map(|r| r.ok())
            .collect();

        let block = events
            .iter()
            .find_map(|e| match e {
                ProviderEvent::ThinkingBlock { text, token } => Some((text.clone(), token.clone())),
                _ => None,
            })
            .expect("a ThinkingBlock must be emitted at content_block_stop");

        assert_eq!(block.0, "let me think", "明文按序拼接");
        assert_eq!(
            block.1,
            yi_agent_core::ThinkingToken::Signature("AAABBBCCC".into()),
            "分段 signature 必须完整拼接——少一段即回传失败"
        );

        // 展示通道照常收到增量。
        let deltas: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                ProviderEvent::ReasoningDelta { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["let me ".to_string(), "think".to_string()]);
    }

    #[tokio::test]
    async fn redacted_thinking_is_emitted_as_its_own_token() {
        let body = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"enc-blob\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
             event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_events(vec![bytes.as_slice()])
            .await
            .into_iter()
            .filter_map(|r| r.ok())
            .collect();

        let found = events.iter().any(|e| {
            matches!(
                e,
                ProviderEvent::ThinkingBlock { text, token }
                    if text.is_empty()
                        && *token == yi_agent_core::ThinkingToken::Redacted("enc-blob".into())
            )
        });
        assert!(
            found,
            "redacted_thinking must map to ThinkingToken::Redacted"
        );
    }

    #[tokio::test]
    async fn thinking_emitted_before_tool_use_in_stream_order() {
        let body = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"SIG\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
             event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read\",\"input\":{}}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n\
             event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_events(vec![bytes.as_slice()])
            .await
            .into_iter()
            .filter_map(|r| r.ok())
            .collect();

        let thinking_at = events
            .iter()
            .position(|e| matches!(e, ProviderEvent::ThinkingBlock { .. }))
            .expect("thinking emitted");
        let tool_at = events
            .iter()
            .position(|e| matches!(e, ProviderEvent::ToolUseStart { .. }))
            .expect("tool use emitted");
        assert!(thinking_at < tool_at, "thinking must precede tool_use");
    }

    /// 回归护栏：重放 Anthropic 真实的 tool_use 报文。
    ///
    /// 修复前 `stop_reason: tool_use` 被映射成 `Other("tool_use")`，agent 循环
    /// 对 `Other` 直接发 Interrupted 并 return，工具**从不执行**。这条测试钉住
    /// 「tool_use 报文必须以 EndTurn 收尾」。
    #[tokio::test]
    async fn a_full_tool_use_response_ends_with_end_turn() {
        let body = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100}}}\n\n\
             event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Let me read.\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
             event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read\",\"input\":{}}}\n\n\
             event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}}\n\n\
             event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n\
             event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":50}}\n\n\
             event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_events(vec![bytes.as_slice()])
            .await
            .into_iter()
            .filter_map(|r| r.ok())
            .collect();

        let stop = events
            .iter()
            .find_map(|e| match e {
                ProviderEvent::Stop { reason } => Some(reason.clone()),
                _ => None,
            })
            .expect("a Stop event must be emitted");
        assert_eq!(
            stop,
            StopReason::EndTurn,
            "tool_use must map to EndTurn or the agent loop never executes the tool"
        );
    }

    #[tokio::test]
    async fn surfaces_invalid_utf8_as_a_stream_error() {
        let chunks: Vec<Result<Bytes, reqwest::Error>> =
            vec![Ok(Bytes::from_static(b"data: \xff\n\n"))];
        let stream = AnthropicStream::new(stream::iter(chunks));
        let events: Vec<_> = stream.collect().await;
        assert_eq!(events.len(), 1);
        match &events[0] {
            Err(ProviderError::Stream(msg)) => {
                assert!(msg.starts_with("invalid UTF-8 in SSE line: "), "got: {msg}")
            }
            other => panic!("expected Stream error, got {other:?}"),
        }
    }
}
