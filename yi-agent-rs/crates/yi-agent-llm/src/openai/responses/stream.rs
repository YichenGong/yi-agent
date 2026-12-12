//! `/v1/responses` 的 SSE 解析。
//!
//! 使用共享的 `crate::sse` 内核（`SseStreamCore`）切分并解析 SSE 帧，按行累积
//! `data:` 负载。区别在于 responses 流同时下发 `event:` 行——那些行一律忽略，
//! 分派只看 JSON 里的 `type` 字段。

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::Stream;
use serde_json::Value;

use yi_agent_core::provider::TokenUsage;
use yi_agent_core::{ProviderError, ProviderEvent, ReasoningKind, StopReason};

use crate::sse::{SseFrame, SseStreamCore};

pub struct ResponsesStream<S> {
    core: SseStreamCore<S>,
    pending_events: VecDeque<ProviderEvent>,
    /// `output_item.added` 记录的 item id → call id。
    ///
    /// `function_call_arguments.delta` 只带 `item_id`，靠它还原成对外稳定的
    /// `call_id`（工具往返要用 call_id 配对）。
    call_ids: HashMap<String, String>,
    /// 是否已发出终止事件，避免重复 `Stop`。
    stopped: bool,
}

impl<S> ResponsesStream<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    pub fn new(inner: S) -> Self {
        Self {
            core: SseStreamCore::new(inner),
            pending_events: VecDeque::new(),
            call_ids: HashMap::new(),
            stopped: false,
        }
    }

    fn parse_frame(&mut self, frame: SseFrame) -> Result<Vec<ProviderEvent>, ProviderError> {
        let data: Value = serde_json::from_str(&frame.data).map_err(|e| {
            // A malformed frame used to be dropped silently. That turns a broken
            // stream into "ended without stop", losing both the cause and any
            // chance of a classified retry.
            self.stopped = true;
            ProviderError::Stream(format!("invalid SSE JSON: {e}; data: {}", frame.data))
        })?;

        Ok(self.map_data(&data))
    }

    /// 按 `data.type` 分派一帧。未知类型一律忽略（协议演进时保持宽容）。
    fn map_data(&mut self, data: &Value) -> Vec<ProviderEvent> {
        // Once the stream reached a terminal state, nothing later may be
        // surfaced: a failure followed by a stray delta or a success stop would
        // make a broken response look whole.
        if self.stopped {
            return Vec::new();
        }
        let mut events = Vec::new();
        let ty = data.get("type").and_then(Value::as_str).unwrap_or_default();

        match ty {
            "response.output_text.delta" => {
                if let Some(delta) = data.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    events.push(ProviderEvent::TextDelta(delta.to_string()));
                }
            }
            "response.reasoning_text.delta" => {
                if let Some(delta) = data.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    events.push(ProviderEvent::ReasoningDelta {
                        text: delta.to_string(),
                        kind: ReasoningKind::Content,
                    });
                }
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(delta) = data.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    events.push(ProviderEvent::ReasoningDelta {
                        text: delta.to_string(),
                        kind: ReasoningKind::Summary,
                    });
                }
            }
            "response.output_item.added" => {
                if let Some(item) = data.get("item")
                    && item.get("type").and_then(Value::as_str) == Some("function_call")
                {
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                    let call_id = item
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                    if !item_id.is_empty() && !call_id.is_empty() {
                        self.call_ids
                            .insert(item_id.to_string(), call_id.to_string());
                    }
                    if !call_id.is_empty() && !name.is_empty() {
                        events.push(ProviderEvent::ToolUseStart {
                            id: call_id.to_string(),
                            name: name.to_string(),
                        });
                    } else {
                        tracing::warn!(
                            provider = "openai-responses",
                            item_id,
                            call_id,
                            "function_call item missing call_id or name"
                        );
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let item_id = data
                    .get("item_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match self.call_ids.get(item_id) {
                    Some(call_id) => {
                        if let Some(delta) = data.get("delta").and_then(Value::as_str)
                            && !delta.is_empty()
                        {
                            events.push(ProviderEvent::ToolUseDelta {
                                id: call_id.clone(),
                                partial_json: delta.to_string(),
                            });
                        }
                    }
                    None => {
                        // 未见过该 item 的 added 帧：跳过，绝不发出空 id 的增量。
                        tracing::warn!(
                            provider = "openai-responses",
                            item_id,
                            "arguments delta for unknown item_id; skipping"
                        );
                    }
                }
            }
            "response.output_item.done" => {
                if let Some(item) = data.get("item") {
                    if item.get("type").and_then(Value::as_str) == Some("reasoning")
                        && let Some(enc) = item
                            .get("encrypted_content")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    {
                        // 逐字带走上游 `summary`（缺失/非数组时落为空 Vec），
                        // 供下一轮回放——回放时该字段必须显式在场。
                        let summary: Vec<Value> = item
                            .get("summary")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        // 展示用明文：同一份数组按序拼出各段 `text`。
                        // 只读不改——`summary` 本体必须保持上游原文。
                        let text: String = summary
                            .iter()
                            .filter_map(|p| p.get("text").and_then(Value::as_str))
                            .collect();
                        events.push(ProviderEvent::ThinkingBlock {
                            text,
                            token: yi_agent_core::ThinkingToken::Encrypted {
                                encrypted_content: enc.to_string(),
                                summary,
                            },
                        });
                    }
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        let item_id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                        let call_id = item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .or_else(|| self.call_ids.remove(item_id));
                        if let Some(call_id) = call_id {
                            events.push(ProviderEvent::ToolUseEnd { id: call_id });
                        }
                    }
                }
            }
            "response.completed" => {
                self.stopped = true;

                // Usage 必须先于 Stop：下游一旦收到 Stop 就收口，晚到的 Usage 会丢。
                if let Some(usage) = data
                    .get("response")
                    .and_then(|r| r.get("usage"))
                    .filter(|u| !u.is_null())
                {
                    events.push(ProviderEvent::Usage(usage_from(usage)));
                }
                events.push(ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                });
            }
            // A failed response is a terminal transport/protocol failure, not a
            // successful turn. It used to be ignored, so the stream closed
            // without stop and the real cause disappeared.
            "response.failed" => {
                self.stopped = true;
                events.push(ProviderEvent::StreamError(
                    crate::stream_error::classify_stream_error(
                        data.get("response")
                            .and_then(|response| response.get("error"))
                            .unwrap_or(&Value::Null),
                    ),
                ));
            }
            // Top-level error events are reported the same way. OpenAI's own
            // stream sends this form *flat* (`{"type":"error","code":...,
            // "message":...}`), while gateways may nest the details under
            // `error`; classify the nested object when present, otherwise the
            // envelope itself, or the flat code would be lost and every real
            // failure would classify as unknown.
            "error" => {
                self.stopped = true;
                let error = data
                    .get("error")
                    .filter(|value| value.as_object().is_some_and(|object| !object.is_empty()))
                    .unwrap_or(data);
                events.push(ProviderEvent::StreamError(
                    crate::stream_error::classify_stream_error(error),
                ));
            }
            // `response.incomplete` is a legitimate stop with an explanation:
            // hitting the output-token cap is not a failure, and the agent loop
            // already continues after `MaxTokens`.
            "response.incomplete" => {
                self.stopped = true;

                if let Some(usage) = data
                    .get("response")
                    .and_then(|r| r.get("usage"))
                    .filter(|u| !u.is_null())
                {
                    events.push(ProviderEvent::Usage(usage_from(usage)));
                }
                let details = data
                    .get("response")
                    .and_then(|response| response.get("incomplete_details"))
                    .and_then(|details| details.get("reason"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|reason| !reason.is_empty());
                match details {
                    Some("max_output_tokens") => events.push(ProviderEvent::Stop {
                        reason: StopReason::MaxTokens,
                    }),
                    Some("content_filter") => events.push(ProviderEvent::Stop {
                        reason: StopReason::Other("content_filter".to_string()),
                    }),
                    // An incomplete response with an unrecognised or missing
                    // explanation must not become a successful stop: nothing
                    // tells the caller the answer is whole. Naming the reason
                    // explicitly (or "unknown" when absent) keeps the failure
                    // diagnosable instead of silently discarded.
                    other => events.push(ProviderEvent::StreamError(ProviderError::Stream(
                        format!("response ended incomplete: {}", other.unwrap_or("unknown")),
                    ))),
                }
            }
            // created / in_progress / content_part.* / output_text.done 等一律忽略。
            _ => {
                tracing::debug!(
                    provider = "openai-responses",
                    event_type = ty,
                    "ignoring event"
                );
            }
        }

        events
    }
}

/// `response.usage` → `TokenUsage`。
///
/// - `reasoning_tokens` 取自 `output_tokens_details.reasoning_tokens`。
/// - 缓存字段对齐 Chat 通道（`openai/stream.rs`）：优先读取网关可能透传的
///   Anthropic 风格顶层字段 `cache_creation_input_tokens` / `cache_read_input_tokens`，
///   否则回退到 OpenAI Responses 标准字段 `input_tokens_details.cached_tokens`。
fn usage_from(usage: &Value) -> TokenUsage {
    let input_tokens = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let output_tokens = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let cache_creation_input_tokens = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    let cache_read_input_tokens = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .map(|v| v as u32)
        .or_else(|| {
            usage
                .get("input_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
                .map(|v| v as u32)
        });
    let reasoning_tokens = usage
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    TokenUsage {
        input_tokens,
        output_tokens,
        cache_creation_input_tokens,
        cache_read_input_tokens,
        reasoning_tokens,
        // OpenAI 的 `input_tokens` 已包含缓存命中，不是相加关系。
        input_tokens_exclude_cache: false,
    }
}

impl<S> Stream for ResponsesStream<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    type Item = Result<ProviderEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(event) = self.pending_events.pop_front() {
                return Poll::Ready(Some(Ok(event)));
            }

            match self.core.poll_next_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Some(Err(e))),
                Poll::Ready(Some(Ok(frame))) => match self.parse_frame(frame) {
                    Ok(events) => {
                        if events.is_empty() {
                            continue;
                        }
                        self.pending_events.extend(events);
                    }
                    Err(e) => return Poll::Ready(Some(Err(e))),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use futures::stream;
    use yi_agent_core::{ContentBlock, GenParams, Message, ProviderRequest, ToolSchema};

    use crate::openai::responses::types::responses_request_from;

    /// 把整段 body 喂给解析器，收集全部事件（测试用）。
    async fn collect(body: &str) -> Vec<ProviderEvent> {
        collect_chunks(&[body.as_bytes()]).await
    }

    /// Stream items verbatim: an error frame is data under test, not a panic.
    async fn collect_results(body: &str) -> Vec<Result<ProviderEvent, ProviderError>> {
        let inner = stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::copy_from_slice(
            body.as_bytes(),
        ))]);
        let mut s = ResponsesStream::new(inner);
        let mut out = Vec::new();
        while let Some(item) = s.next().await {
            out.push(item);
        }
        out
    }

    async fn collect_chunks(chunks: &[&[u8]]) -> Vec<ProviderEvent> {
        let inner = stream::iter(
            chunks
                .iter()
                .map(|c| Ok::<_, reqwest::Error>(Bytes::copy_from_slice(c))),
        );
        let mut s = ResponsesStream::new(inner);
        let mut out = Vec::new();
        while let Some(item) = s.next().await {
            out.push(item.expect("stream item should be Ok"));
        }
        out
    }

    #[tokio::test]
    async fn maps_output_text_and_reasoning_deltas() {
        let body = "event: response.output_text.delta\n\
            data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n\
            event: response.reasoning_text.delta\n\
            data: {\"type\":\"response.reasoning_text.delta\",\"delta\":\"think\"}\n\n\
            event: response.reasoning_summary_text.delta\n\
            data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"sum\"}\n\n\
            event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":4,\"output_tokens_details\":{\"reasoning_tokens\":9}}}}\n\n";
        let events = collect(body).await;
        assert!(matches!(&events[0], ProviderEvent::TextDelta(t) if t == "Hi"));
        assert!(
            matches!(&events[1], ProviderEvent::ReasoningDelta{ text, kind: ReasoningKind::Content } if text == "think")
        );
        assert!(
            matches!(&events[2], ProviderEvent::ReasoningDelta{ text, kind: ReasoningKind::Summary } if text == "sum")
        );
        assert!(matches!(events.last(), Some(ProviderEvent::Stop { .. })));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ProviderEvent::Usage(u) if u.reasoning_tokens == Some(9)))
        );
    }

    #[tokio::test]
    async fn maps_function_call_lifecycle() {
        let body = "event: response.output_item.added\n\
            data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"ls\",\"arguments\":\"\"}}\n\n\
            event: response.function_call_arguments.delta\n\
            data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"{}\"}\n\n\
            event: response.output_item.done\n\
            data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"ls\",\"arguments\":\"{}\"}}\n\n\
            event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";
        let events = collect(body).await;
        assert!(
            matches!(&events[0], ProviderEvent::ToolUseStart{ id, name } if id == "call_1" && name == "ls")
        );
        assert!(
            matches!(&events[1], ProviderEvent::ToolUseDelta{ id, partial_json } if id == "call_1" && partial_json == "{}")
        );
        assert!(matches!(&events[2], ProviderEvent::ToolUseEnd{ id } if id == "call_1"));
    }

    #[tokio::test]
    async fn failed_response_preserves_server_error() {
        let events = collect_results(
            "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"overloaded\"}}}\n\n",
        )
        .await;
        assert!(
            matches!(events.as_slice(), [Ok(ProviderEvent::StreamError(ProviderError::Server(message)))] if message.contains("overloaded")),
            "events: {events:?}"
        );
    }

    #[tokio::test]
    async fn failed_response_without_any_structured_label_stays_terminal() {
        // Review M4: the previous test claimed to cover a "fallback to the
        // nested error object" but still carried `code: "server_error"`, so it
        // proved nothing. With no structured code/type the failure is unknown,
        // and an unknown error must stay terminal rather than be guessed from
        // its message text.
        let events = collect_results(
            "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"server capacity\"}}}\n\n",
        )
        .await;
        assert!(
            matches!(
                events.as_slice(),
                [Ok(ProviderEvent::StreamError(ProviderError::Stream(_)))]
            ),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn top_level_error_event_is_surfaced() {
        let events = collect_results(
            "data: {\"type\":\"error\",\"error\":{\"type\":\"server_error\",\"code\":\"server_error\",\"message\":\"boom\"}}\n\n",
        )
        .await;
        assert!(
            matches!(events.as_slice(), [Ok(ProviderEvent::StreamError(ProviderError::Server(m)))] if m.contains("boom")),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn a_flat_error_event_is_classified_from_its_own_envelope() {
        // Review F2: OpenAI's own streaming error event is flat -
        // `{"type":"error","code":"server_error","message":"..."}` - with no
        // nested `error` object. Classifying only `data.error` sent every such
        // frame down the "unknown" path.
        let events = collect_results(
            "data: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"overloaded\"}\n\n",
        )
        .await;
        assert!(
            matches!(
                events.as_slice(),
                [Ok(ProviderEvent::StreamError(ProviderError::Server(m)))] if m.contains("overloaded")
            ),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn a_flat_error_event_is_terminal_and_suppresses_a_following_success() {
        // The flat form must latch the terminal guard exactly like the nested
        // form, or a possibly-broken stream would still emit a success Stop.
        let events = collect_results(
            "data: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"boom\"}\n\n\
             data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
        )
        .await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        assert!(
            matches!(
                &events[0],
                Ok(ProviderEvent::StreamError(ProviderError::Server(_)))
            ),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn flat_error_codes_keep_their_terminal_classification() {
        // A flat `invalid_api_key`/`rate_limit_exceeded`/unknown code must map
        // exactly as the nested form does.
        for (code, expected) in [
            ("invalid_api_key", "auth"),
            ("rate_limit_exceeded", "rate"),
            ("mystery_code", "stream"),
        ] {
            let body =
                format!("data: {{\"type\":\"error\",\"code\":\"{code}\",\"message\":\"m\"}}\n\n");
            let events = collect_results(&body).await;
            let ok = matches!(
                (expected, events.as_slice()),
                (
                    "auth",
                    [Ok(ProviderEvent::StreamError(ProviderError::Auth(_)))]
                ) | (
                    "rate",
                    [Ok(ProviderEvent::StreamError(ProviderError::RateLimited))]
                ) | (
                    "stream",
                    [Ok(ProviderEvent::StreamError(ProviderError::Stream(_)))]
                )
            );
            assert!(ok, "{code} -> {expected}, got {events:?}");
        }
    }

    #[tokio::test]
    async fn a_failure_never_emits_a_successful_stop() {
        let events = collect_results(
            "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"x\"}}}\n\n\
             data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
        )
        .await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        assert!(
            !events
                .iter()
                .any(|item| matches!(item, Ok(ProviderEvent::Stop { .. }))),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn incomplete_max_output_tokens_emits_a_length_stop_with_usage_first() {
        let events = collect_results(
            "data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}}\n\n",
        )
        .await;
        let events: Vec<ProviderEvent> = events.into_iter().map(|item| item.expect("ok")).collect();
        assert!(
            matches!(&events[0], ProviderEvent::Usage(usage) if usage.output_tokens == 4),
            "{events:?}"
        );
        assert!(
            matches!(
                &events[1],
                ProviderEvent::Stop {
                    reason: StopReason::MaxTokens
                }
            ),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn incomplete_content_filter_is_a_terminal_stop_not_a_retry() {
        let events = collect_results(
            "data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"content_filter\"}}}\n\n",
        )
        .await;
        let events: Vec<ProviderEvent> = events.into_iter().map(|item| item.expect("ok")).collect();
        // Review M2: matching only `Other(_)` let any other reason pass. The
        // assertion must name the exact reason.
        assert!(
            matches!(
                &events[0],
                ProviderEvent::Stop {
                    reason: StopReason::Other(reason)
                } if reason == "content_filter"
            ),
            "{events:?}"
        );
        // And a filtered answer must never be reported as a retryable failure.
        assert!(
            !events
                .iter()
                .any(|item| matches!(item, ProviderEvent::StreamError(_))),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn incomplete_without_details_is_an_error_not_a_successful_stop() {
        let events =
            collect_results("data: {\"type\":\"response.incomplete\",\"response\":{}}\n\n").await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        assert!(
            matches!(
                &events[0],
                Ok(ProviderEvent::StreamError(ProviderError::Stream(message)))
                    if message.contains("incomplete") && message.contains("unknown")
            ),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn incomplete_with_an_explicitly_unknown_reason_is_a_stream_error() {
        // Review M3: the previous test only covered a *missing*
        // `incomplete_details`. An explicit unrecognised reason must also be
        // reported as an error, and the reason must appear in the diagnostics.
        let events = collect_results(
            "data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"mystery\"}}}\n\n",
        )
        .await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        assert!(
            matches!(
                &events[0],
                Ok(ProviderEvent::StreamError(ProviderError::Stream(message)))
                    if message.contains("mystery")
            ),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn a_malformed_frame_is_a_stream_error_not_a_silent_drop() {
        let events = collect_results("data: not json\n\n").await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        assert!(
            matches!(&events[0], Err(ProviderError::Stream(message)) if message.contains("invalid SSE JSON")),
            "{events:?}"
        );
    }

    #[test]
    fn request_builds_instructions_input_tools_and_reasoning() {
        let req = ProviderRequest {
            model: "HORIZON-OG-Luna".into(),
            system: Some("be brief".into()),
            messages: vec![Message::user("hi")],
            tools: vec![ToolSchema {
                name: "ls".into(),
                description: "list".into(),
                input_schema: serde_json::json!({"type":"object"}),
            }],
            params: GenParams {
                reasoning_effort: Some("low".into()),
                ..Default::default()
            },
        };
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        assert_eq!(body["instructions"], "be brief");
        assert_eq!(body["reasoning"]["effort"], "low");
        assert_eq!(body["reasoning"]["summary"], "auto");
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["name"], "ls");
        assert!(
            body["tools"][0].get("function").is_none(),
            "responses tools 无 function 包裹"
        );
        assert_eq!(body["input"][0]["role"], "user");
    }

    /// `disable_thinking` 必须让 responses 通道不发 `reasoning` 块。
    #[test]
    fn request_omits_reasoning_block_when_thinking_disabled() {
        use yi_agent_core::{GenParams, Message};
        let req = yi_agent_core::ProviderRequest {
            model: "m".into(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![],
            params: GenParams {
                max_tokens: Some(512),
                disable_thinking: Some(true),
                ..Default::default()
            },
        };
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        assert!(
            body.get("reasoning").is_none(),
            "disable_thinking must omit reasoning: {body}"
        );
    }

    #[tokio::test]
    async fn request_omits_reasoning_block_when_effort_unset() {
        let req = ProviderRequest {
            model: "m".into(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![],
            params: GenParams::default(),
        };
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        assert!(body.get("reasoning").is_none());
    }

    // ---- 以下为超出 brief 的防御性用例 ----

    #[tokio::test]
    async fn request_replays_assistant_and_tool_turns() {
        let req = ProviderRequest {
            model: "m".into(),
            system: None,
            messages: vec![
                Message::user("hi"),
                Message::assistant(vec![
                    ContentBlock::Text("calling".into()),
                    ContentBlock::ToolUse {
                        id: "call_1".into(),
                        name: "ls".into(),
                        input: serde_json::json!({"path":"/"}),
                    },
                ]),
                Message::tool_results(vec![ContentBlock::ToolResult {
                    tool_use_id: "call_1".into(),
                    content: vec![ContentBlock::Text("boom".into())],
                    is_error: true,
                }]),
            ],
            tools: vec![],
            params: GenParams::default(),
        };
        let body = serde_json::to_value(responses_request_from(req)).unwrap();
        let input = body["input"].as_array().unwrap();
        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[1]["content"][0]["type"], "output_text");
        assert_eq!(input[2]["type"], "function_call");
        assert_eq!(input[2]["call_id"], "call_1");
        assert_eq!(input[2]["arguments"], "{\"path\":\"/\"}");
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(input[3]["call_id"], "call_1");
        assert_eq!(input[3]["output"], "error: boom");
    }

    #[tokio::test]
    async fn ignores_unknown_events_and_missing_usage() {
        let body = "event: response.created\n\
            data: {\"type\":\"response.created\",\"response\":{\"id\":\"r_1\"}}\n\n\
            event: response.in_progress\n\
            data: {\"type\":\"response.in_progress\"}\n\n\
            event: response.totally.unknown\n\
            data: {\"type\":\"response.totally.unknown\",\"delta\":\"x\"}\n\n\
            event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{}}\n\n";
        let events = collect(body).await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        assert!(matches!(events[0], ProviderEvent::Stop { .. }));
    }

    #[tokio::test]
    async fn skips_arguments_delta_for_unknown_item() {
        let body = "event: response.function_call_arguments.delta\n\
            data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"nope\",\"delta\":\"{}\"}\n\n\
            event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":0,\"output_tokens\":0}}}\n\n";
        let events = collect(body).await;
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ProviderEvent::ToolUseDelta { .. })),
            "no delta for unseen item: {events:?}"
        );
        assert!(matches!(events.last(), Some(ProviderEvent::Stop { .. })));
    }

    #[tokio::test]
    async fn a_malformed_frame_terminates_the_stream_with_a_stream_error() {
        // A dropped frame silently turns a broken stream into "ended without
        // stop", losing the cause. The failure must be reported instead.
        let body = "event: response.output_text.delta\n\
            data: not json\n\n\
            event: response.output_text.delta\n\
            data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n";
        let events = collect_results(body).await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        assert!(
            matches!(&events[0], Err(ProviderError::Stream(message)) if message.contains("invalid SSE JSON")),
            "events: {events:?}"
        );
    }

    #[tokio::test]
    async fn handles_chunk_splits_inside_line() {
        let full = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello\"}\n\n";
        let split_at = "event: response.out".len();
        let events =
            collect_chunks(&[&full.as_bytes()[..split_at], &full.as_bytes()[split_at..]]).await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        assert!(matches!(&events[0], ProviderEvent::TextDelta(t) if t == "Hello"));
    }

    #[tokio::test]
    async fn respects_crlf_line_endings() {
        let body = "event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\r\n\r\n";
        let events = collect(body).await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        assert!(matches!(&events[0], ProviderEvent::TextDelta(t) if t == "Hi"));
    }

    #[tokio::test]
    async fn reasoning_item_done_emits_thinking_block_with_encrypted_content() {
        let body = "event: response.output_item.done\n\
             data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"encrypted_content\":\"enc-blob\",\"summary\":[]}}\n\n\
             event: response.completed\n\
             data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_chunks(&[bytes.as_slice()])
            .await
            .into_iter()
            .collect();

        let found = events.iter().any(|e| {
            matches!(
                e,
                ProviderEvent::ThinkingBlock { token, .. }
                    if *token == yi_agent_core::ThinkingToken::Encrypted {
                        encrypted_content: "enc-blob".into(),
                        summary: vec![],
                    }
            )
        });
        assert!(found, "reasoning item must surface its encrypted_content");
    }

    #[tokio::test]
    async fn reasoning_item_done_captures_summary_verbatim() {
        // B 方案内核：捕获端必须把上游 `summary` 原样存进凭证，供下一轮回放。
        let body = "event: response.output_item.done\n\
             data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"encrypted_content\":\"enc-blob\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"thought\"}]}}\n\n\
             event: response.completed\n\
             data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_chunks(&[bytes.as_slice()])
            .await
            .into_iter()
            .collect();

        let found = events.iter().any(|e| {
            matches!(
                e,
                ProviderEvent::ThinkingBlock { token, .. }
                    if *token == yi_agent_core::ThinkingToken::Encrypted {
                        encrypted_content: "enc-blob".into(),
                        summary: vec![serde_json::json!({"type": "summary_text", "text": "thought"})],
                    }
            )
        });
        assert!(
            found,
            "reasoning item must capture its summary verbatim: {events:?}"
        );
    }

    #[tokio::test]
    async fn reasoning_item_done_captures_an_empty_summary_as_an_empty_vec() {
        // 上游 `summary` 常见为 `[]`；捕获端须落为空 Vec（回放时仍显式发出）。
        let body = "event: response.output_item.done\n\
             data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"encrypted_content\":\"enc-blob\",\"summary\":[]}}\n\n\
             event: response.completed\n\
             data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_chunks(&[bytes.as_slice()])
            .await
            .into_iter()
            .collect();

        let found = events.iter().any(|e| {
            matches!(
                e,
                ProviderEvent::ThinkingBlock { token, .. }
                    if *token == yi_agent_core::ThinkingToken::Encrypted {
                        encrypted_content: "enc-blob".into(),
                        summary: vec![],
                    }
            )
        });
        assert!(found, "empty summary must be captured as an empty vec");
    }

    #[tokio::test]
    async fn reasoning_item_summary_text_is_carried_into_the_thinking_block() {
        // 上游 reasoning item 的 summary[] 是展示用明文。此前的实现把
        // `ThinkingBlock.text` 写死成空串，导致前端接管后「思考」块空白。
        // 这里钉住：text = 各段 text 的拼接；而 token.summary 仍是原始结构。
        let body = "event: response.output_item.done\n\
             data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"encrypted_content\":\"enc-blob\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"thought A\"},{\"type\":\"summary_text\",\"text\":\" B\"}]}}\n\n\
             event: response.completed\n\
             data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_chunks(&[bytes.as_slice()])
            .await
            .into_iter()
            .collect();

        let (text, token) = events
            .iter()
            .find_map(|e| match e {
                ProviderEvent::ThinkingBlock { text, token } => Some((text.clone(), token.clone())),
                _ => None,
            })
            .expect("a thinking block must be emitted");

        assert_eq!(text, "thought A B", "summary 各段文本须按序拼成展示文本");
        assert_eq!(
            token,
            yi_agent_core::ThinkingToken::Encrypted {
                encrypted_content: "enc-blob".into(),
                // 原始结构逐字保留：两段、带 type 字段，未被拼平或改造。
                summary: vec![
                    serde_json::json!({"type": "summary_text", "text": "thought A"}),
                    serde_json::json!({"type": "summary_text", "text": " B"}),
                ],
            },
            "凭证里的 summary 必须保持上游原文"
        );
    }

    #[tokio::test]
    async fn empty_summary_yields_an_empty_thinking_block_text() {
        // 上游返回 summary: [] 时（实测 Sol 在部分轮次如此），展示文本为空，
        // 由渲染层降级为「已推理（无明文）」。凭证仍必须带上空数组以支持回放。
        let body = "event: response.output_item.done\n\
             data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"encrypted_content\":\"enc-blob\",\"summary\":[]}}\n\n\
             event: response.completed\n\
             data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_chunks(&[bytes.as_slice()])
            .await
            .into_iter()
            .collect();

        let text = events
            .iter()
            .find_map(|e| match e {
                ProviderEvent::ThinkingBlock { text, .. } => Some(text.clone()),
                _ => None,
            })
            .expect("a thinking block must be emitted");
        assert_eq!(text, "", "空 summary must degrade to an empty display text");
    }

    // ---- 以下为超出 brief 的防御性用例 ----

    #[tokio::test]
    async fn reasoning_item_without_encrypted_content_emits_no_block() {
        // 空 encrypted_content 与缺失字段都不得产出块（否则回传空凭证）。
        for item in [
            r#"{"type":"reasoning","id":"rs_1","encrypted_content":"","summary":[]}"#,
            r#"{"type":"reasoning","id":"rs_1","summary":[]}"#,
        ] {
            let body = format!(
                "event: response.output_item.done\n\
                 data: {{\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{item}}}\n\n\
                 event: response.completed\n\
                 data: {{\"type\":\"response.completed\",\"response\":{{\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}}}\n\n"
            );
            let events = collect(&body).await;
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, ProviderEvent::ThinkingBlock { .. })),
                "item {item} must not emit a thinking block: {events:?}"
            );
        }
    }

    #[tokio::test]
    async fn parses_input_tokens_details_cached_tokens() {
        let body = "event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":15231,\"output_tokens\":42,\"input_tokens_details\":{\"cached_tokens\":13174},\"output_tokens_details\":{\"reasoning_tokens\":12}}}}\n\n";
        let events = collect(body).await;
        let usage = events
            .iter()
            .find_map(|e| match e {
                ProviderEvent::Usage(u) => Some(u),
                _ => None,
            })
            .expect("expected Usage event");
        assert_eq!(usage.input_tokens, 15_231);
        assert_eq!(usage.output_tokens, 42);
        assert_eq!(usage.cache_creation_input_tokens, None);
        assert_eq!(usage.cache_read_input_tokens, Some(13_174));
        assert_eq!(usage.reasoning_tokens, Some(12));
        assert!(!usage.input_tokens_exclude_cache);

        // Explicit 0 must remain Some(0), distinct from absent (None).
        let zero_body = "event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":3302,\"output_tokens\":10,\"input_tokens_details\":{\"cached_tokens\":0}}}}\n\n";
        let zero_events = collect(zero_body).await;
        let zero_usage = zero_events
            .iter()
            .find_map(|e| match e {
                ProviderEvent::Usage(u) => Some(u),
                _ => None,
            })
            .expect("expected Usage event for zero cached_tokens");
        assert_eq!(zero_usage.cache_read_input_tokens, Some(0));
        assert_eq!(zero_usage.cache_creation_input_tokens, None);
    }

    #[tokio::test]
    async fn absent_input_tokens_details_leaves_cache_fields_none() {
        for usage_json in [
            r#"{"input_tokens":100,"output_tokens":20}"#,
            r#"{"input_tokens":100,"output_tokens":20,"input_tokens_details":null}"#,
            r#"{"input_tokens":100,"output_tokens":20,"input_tokens_details":{}}"#,
        ] {
            let body = format!(
                "event: response.completed\n\
                 data: {{\"type\":\"response.completed\",\"response\":{{\"usage\":{usage_json}}}}}\n\n"
            );
            let events = collect(&body).await;
            let usage = events
                .iter()
                .find_map(|e| match e {
                    ProviderEvent::Usage(u) => Some(u),
                    _ => None,
                })
                .expect("expected Usage event");
            assert_eq!(
                usage.cache_creation_input_tokens, None,
                "usage={usage_json}"
            );
            assert_eq!(usage.cache_read_input_tokens, None, "usage={usage_json}");
        }
    }

    #[tokio::test]
    async fn anthropic_style_cache_fields_take_precedence_in_responses_usage() {
        let body = "event: response.completed\n\
            data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1000,\"output_tokens\":50,\"cache_creation_input_tokens\":50,\"cache_read_input_tokens\":200,\"input_tokens_details\":{\"cached_tokens\":999}}}}\n\n";
        let events = collect(body).await;
        let usage = events
            .iter()
            .find_map(|e| match e {
                ProviderEvent::Usage(u) => Some(u),
                _ => None,
            })
            .expect("expected Usage event");
        assert_eq!(usage.cache_creation_input_tokens, Some(50));
        assert_eq!(usage.cache_read_input_tokens, Some(200));
        assert!(!usage.input_tokens_exclude_cache);
    }

    #[tokio::test]
    async fn incomplete_response_usage_parses_cached_tokens() {
        let body = "event: response.incomplete\n\
            data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":5533,\"output_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":3476}}}}\n\n";
        let events = collect(body).await;
        assert_eq!(events.len(), 2, "events: {events:?}");
        match &events[0] {
            ProviderEvent::Usage(u) => {
                assert_eq!(u.input_tokens, 5_533);
                assert_eq!(u.output_tokens, 100);
                assert_eq!(u.cache_read_input_tokens, Some(3_476));
                assert_eq!(u.cache_creation_input_tokens, None);
                assert!(!u.input_tokens_exclude_cache);
            }
            other => panic!("expected Usage before Stop, got: {other:?}"),
        }
        assert!(matches!(
            events[1],
            ProviderEvent::Stop {
                reason: StopReason::MaxTokens
            }
        ));
    }
}
