//! SSE stream parser for OpenAI Chat Completions streaming responses.
//!
//! Reads raw bytes from a `reqwest` response stream and emits `ProviderEvent`s.
//! Handles SSE wire format: `data: <json>\n\n` with `data: [DONE]` terminator.

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::Stream;
use serde_json::Value;

use yi_agent_core::provider::TokenUsage;
use yi_agent_core::{ProviderError, ProviderEvent, ReasoningKind, StopReason};

use crate::sse::{SseFrame, SseStreamCore};

/// A tool call being assembled from streamed deltas.
///
/// The provider may split a single tool call across chunks and may send its
/// `id`/`name` in a later chunk than its `arguments` (or never send them at
/// all). We buffer everything by `index` and only emit `ToolUseStart` once both
/// a non-empty `id` and a non-empty `name` are known, so an unnamed/empty-id
/// fragment can never become a tool call.
#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    args: String,
    started: bool,
}

pub struct OpenaiStream<S> {
    core: SseStreamCore<S>,
    pending_events: VecDeque<ProviderEvent>,
    pending_tool_calls: HashMap<usize, PendingToolCall>,
    /// Whether a Stop event has already been emitted (from finish_reason or [DONE]).
    stopped: bool,
    /// 累积本条消息的 `reasoning_content`（DeepSeek 属整条消息，非块）。
    reasoning_buffer: String,
}

impl<S> OpenaiStream<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    pub fn new(inner: S) -> Self {
        Self {
            core: SseStreamCore::new(inner),
            pending_events: VecDeque::new(),
            pending_tool_calls: HashMap::new(),
            stopped: false,
            reasoning_buffer: String::new(),
        }
    }

    /// Absorb one streamed `tool_calls` delta for `index`.
    ///
    /// Emits `ToolUseStart` only once the call has both a non-empty id and a
    /// non-empty name. Arguments seen before the start are buffered and flushed
    /// (as a `ToolUseDelta`) immediately after the start; arguments seen after
    /// the start are forwarded straight through.
    fn absorb_tool_call_delta(
        &mut self,
        index: usize,
        tc: &Value,
        events: &mut Vec<ProviderEvent>,
    ) {
        let pending = self.pending_tool_calls.entry(index).or_default();

        if let Some(id) = tc.get("id").and_then(Value::as_str)
            && !id.is_empty()
        {
            pending.id = id.to_string();
        }
        if let Some(name) = tc
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            && !name.is_empty()
        {
            pending.name = name.to_string();
        }
        if let Some(args) = tc
            .get("function")
            .and_then(|f| f.get("arguments"))
            .and_then(Value::as_str)
            && !args.is_empty()
        {
            if pending.started {
                events.push(ProviderEvent::ToolUseDelta {
                    id: pending.id.clone(),
                    partial_json: args.to_string(),
                });
            } else {
                pending.args.push_str(args);
            }
        }

        if !pending.started && !pending.id.is_empty() && !pending.name.is_empty() {
            pending.started = true;
            events.push(ProviderEvent::ToolUseStart {
                id: pending.id.clone(),
                name: pending.name.clone(),
            });
            if !pending.args.is_empty() {
                let args = std::mem::take(&mut pending.args);
                events.push(ProviderEvent::ToolUseDelta {
                    id: pending.id.clone(),
                    partial_json: args,
                });
            }
        }
    }

    /// Close out every pending tool call at `finish_reason == "tool_calls"`.
    ///
    /// Started calls emit `ToolUseEnd`. Fragments that never received both an id
    /// and a name are dropped as tool calls; any arguments they carried are
    /// downgraded to text so nothing is silently lost.
    fn finish_tool_calls(&mut self, events: &mut Vec<ProviderEvent>) {
        let mut indices: Vec<usize> = self.pending_tool_calls.keys().copied().collect();
        indices.sort();
        for idx in indices {
            let Some(pending) = self.pending_tool_calls.remove(&idx) else {
                continue;
            };
            if pending.started {
                events.push(ProviderEvent::ToolUseEnd { id: pending.id });
            } else {
                tracing::warn!(
                    provider = "openai",
                    index = idx,
                    "discarding tool call with empty id/name"
                );
                if !pending.args.is_empty() {
                    events.push(ProviderEvent::TextDelta(pending.args));
                }
            }
        }
    }

    fn parse_frame(&mut self, frame: SseFrame) -> Result<Vec<ProviderEvent>, ProviderError> {
        if frame.data == "[DONE]" {
            if self.stopped {
                return Ok(vec![]);
            }
            self.stopped = true;
            let mut events = vec![ProviderEvent::Stop {
                reason: StopReason::EndTurn,
            }];
            // 流结束：整条消息的 reasoning 汇总为一个块（DeepSeek 的粒度是消息级）。
            if !self.reasoning_buffer.is_empty() {
                events.push(ProviderEvent::ThinkingBlock {
                    text: std::mem::take(&mut self.reasoning_buffer),
                    token: yi_agent_core::ThinkingToken::None,
                });
            }
            return Ok(events);
        }

        let data: Value = serde_json::from_str(&frame.data).map_err(|e| {
            ProviderError::Stream(format!("invalid SSE JSON: {e}; data: {}", frame.data))
        })?;

        // An error frame is terminal. Ignoring it let the stream continue and
        // report a later success Stop, hiding the failure entirely.
        //
        // OpenAI's stream protocol sends the error flat (`{"type":"error",
        // "code":...,"message":...}`); some gateways nest it under `error`.
        // Accept both, or a flat frame would be read as an ordinary chunk with
        // no `choices` and silently ignored.
        if let Some(error) = data
            .get("error")
            .filter(|value| !value.is_null())
            .or_else(|| {
                data.get("type")
                    .and_then(Value::as_str)
                    .filter(|kind| kind.eq_ignore_ascii_case("error"))
                    .map(|_| &data)
            })
        {
            self.stopped = true;
            return Err(crate::stream_error::classify_stream_error(error));
        }

        let mut events = Vec::new();

        if let Some(usage) = data.get("usage")
            && !usage.is_null()
        {
            let prompt_tokens = usage
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let completion_tokens = usage
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            // Cache tokens: support two conventions.
            // 1. Anthropic-style direct fields (passed through by some
            //    OpenAI-compatible gateways): usage.cache_creation_input_tokens
            //    and usage.cache_read_input_tokens.
            // 2. OpenAI-style nested field: usage.prompt_tokens_details.cached_tokens
            //    (cache READ only; OpenAI has no "cache creation" concept).
            // Anthropic-style takes precedence when both are present, since it
            // distinguishes creation vs read.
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
                        .get("prompt_tokens_details")
                        .and_then(|d| d.get("cached_tokens"))
                        .and_then(Value::as_u64)
                        .map(|v| v as u32)
                });
            events.push(ProviderEvent::Usage(TokenUsage {
                input_tokens: prompt_tokens,
                output_tokens: completion_tokens,
                cache_creation_input_tokens,
                cache_read_input_tokens,
                reasoning_tokens: None,
                // OpenAI 的 `prompt_tokens` 已包含缓存命中，不是相加关系。
                input_tokens_exclude_cache: false,
            }));
        }

        if let Some(choices) = data.get("choices").and_then(|c| c.as_array()) {
            for choice in choices {
                // Deltas must be emitted before the terminal finish_reason
                // events for the same chunk. Some OpenAI-compatible gateways
                // pack the final content delta and finish_reason into one
                // chunk; emitting Stop first would make downstream guards
                // (which latch on Stop) discard that delta, producing an empty
                // reply.
                if !self.stopped
                    && let Some(delta) = choice.get("delta")
                {
                    // DeepSeek 用 `reasoning_content`；vLLM 等 OpenAI 兼容服务用
                    // `reasoning`（部分网关用 `reasoning_text`）。只认前者时，纯
                    // 思考帧不产出任何事件：累加器看不到活动，60 秒后被判
                    // `StopReason::Stalled` 并重试——思考越久越容易命中。
                    if let Some(reasoning) = ["reasoning_content", "reasoning", "reasoning_text"]
                        .iter()
                        .find_map(|key| delta.get(*key).and_then(Value::as_str))
                        .filter(|text| !text.is_empty())
                    {
                        self.reasoning_buffer.push_str(reasoning);
                        events.push(ProviderEvent::ReasoningDelta {
                            text: reasoning.to_string(),
                            kind: ReasoningKind::Content,
                        });
                    }

                    if let Some(content) = delta.get("content").and_then(Value::as_str)
                        && !content.is_empty()
                    {
                        events.push(ProviderEvent::TextDelta(content.to_string()));
                    }

                    if let Some(tool_calls) = delta.get("tool_calls").and_then(|t| t.as_array()) {
                        for tc in tool_calls {
                            let index =
                                tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                            self.absorb_tool_call_delta(index, tc, &mut events);
                        }
                    }
                }

                if let Some(finish) = choice.get("finish_reason").and_then(Value::as_str) {
                    if self.stopped {
                        continue;
                    }
                    match finish {
                        "stop" => {
                            self.stopped = true;
                            events.push(ProviderEvent::Stop {
                                reason: StopReason::EndTurn,
                            });
                        }
                        "length" => {
                            self.stopped = true;
                            events.push(ProviderEvent::Stop {
                                reason: StopReason::MaxTokens,
                            });
                        }
                        "tool_calls" => {
                            self.stopped = true;
                            self.finish_tool_calls(&mut events);
                            events.push(ProviderEvent::Stop {
                                reason: StopReason::EndTurn,
                            });
                        }
                        other => {
                            self.stopped = true;
                            events.push(ProviderEvent::Stop {
                                reason: StopReason::Other(other.to_string()),
                            });
                        }
                    }
                }
            }
        }

        // 流结束：整条消息的 reasoning 汇总为一个块（DeepSeek 的粒度是消息级）。
        // 两处（finish_reason 与 [DONE]）都用 `mem::take`——先到者清空缓冲，后者成为空操作。
        if self.stopped && !self.reasoning_buffer.is_empty() {
            events.push(ProviderEvent::ThinkingBlock {
                text: std::mem::take(&mut self.reasoning_buffer),
                token: yi_agent_core::ThinkingToken::None,
            });
        }

        Ok(events)
    }
}

impl<S> Stream for OpenaiStream<S>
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
    use futures::stream;
    use futures::stream::StreamExt;

    async fn collect_events(chunks: Vec<&[u8]>) -> Vec<Result<ProviderEvent, ProviderError>> {
        let inner = stream::iter(
            chunks
                .into_iter()
                .map(|c| Ok::<_, reqwest::Error>(Bytes::copy_from_slice(c))),
        );
        let mut s = OpenaiStream::new(inner);
        let mut out = Vec::new();
        while let Some(item) = s.next().await {
            out.push(item);
        }
        out
    }

    #[tokio::test]
    async fn parses_text_delta_sequence() {
        let body = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n\
             data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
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
    async fn emits_text_delta_before_stop_when_finish_reason_shares_chunk() {
        // Regression: gateways may put the final content delta and
        // finish_reason in one chunk. Content must be emitted before Stop, or
        // downstream guards that latch on Stop will drop the text.
        let body = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"finish_reason\":\"stop\"}]}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 2, "events: {:?}", events);
        assert!(matches!(&events[0], ProviderEvent::TextDelta(t) if t == "Hi"));
        assert!(matches!(
            &events[1],
            ProviderEvent::Stop {
                reason: StopReason::EndTurn
            }
        ));
    }

    #[tokio::test]
    async fn parses_tool_call_with_incremental_arguments() {
        let body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"function\":{\"name\":\"read\",\"arguments\":\"\"}}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"main.rs\\\"}\"}}]}}]}\n\n\
             data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 5, "events: {:?}", events);
        match &events[0] {
            ProviderEvent::ToolUseStart { id, name } => {
                assert_eq!(id, "call_abc");
                assert_eq!(name, "read");
            }
            _ => panic!("expected ToolUseStart"),
        }
        match &events[1] {
            ProviderEvent::ToolUseDelta { id, partial_json } => {
                assert_eq!(id, "call_abc");
                assert_eq!(partial_json, "{\"path\":");
            }
            _ => panic!("expected ToolUseDelta 1"),
        }
        match &events[2] {
            ProviderEvent::ToolUseDelta { id, partial_json } => {
                assert_eq!(id, "call_abc");
                assert_eq!(partial_json, "\"main.rs\"}");
            }
            _ => panic!("expected ToolUseDelta 2"),
        }
        match &events[3] {
            ProviderEvent::ToolUseEnd { id } => assert_eq!(id, "call_abc"),
            _ => panic!("expected ToolUseEnd"),
        }
        assert!(matches!(
            &events[4],
            ProviderEvent::Stop {
                reason: StopReason::EndTurn
            }
        ));
    }

    #[tokio::test]
    async fn handles_chunk_splits_inside_line() {
        let full = "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n".to_string();
        let split_at = "data: {\"cho".len();
        let part1 = &full.as_bytes()[..split_at];
        let part2 = &full.as_bytes()[split_at..];
        let events = collect_events(vec![part1, part2]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], ProviderEvent::TextDelta(t) if t == "Hello"));
    }

    #[tokio::test]
    async fn handles_chunk_split_inside_multibyte_utf8() {
        let text = "你好";
        let full = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{}\"}}}}]}}\n\n",
            text
        );
        let full_bytes = full.into_bytes();
        let text_bytes = text.as_bytes();
        let text_start = full_bytes
            .windows(text_bytes.len())
            .position(|w| w == text_bytes)
            .expect("text bytes should be present");
        let split_at = text_start + 3;
        let part1 = &full_bytes[..split_at];
        let part2 = &full_bytes[split_at..];
        let events = collect_events(vec![part1, part2]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 1);
        match &events[0] {
            ProviderEvent::TextDelta(t) => assert_eq!(t, "你好"),
            _ => panic!("expected TextDelta"),
        }
    }

    #[tokio::test]
    async fn maps_finish_reasons_correctly() {
        for (input, expected) in [
            ("stop", StopReason::EndTurn),
            ("length", StopReason::MaxTokens),
            ("tool_calls", StopReason::EndTurn),
        ] {
            let body = format!(
                "data: {{\"choices\":[{{\"finish_reason\":\"{}\"}}]}}\n\ndata: [DONE]\n\n",
                input
            );
            let bytes = body.into_bytes();
            let events = collect_events(vec![bytes.as_slice()]).await;
            let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
            let stop = events
                .iter()
                .find(|e| matches!(e, ProviderEvent::Stop { .. }));
            assert!(stop.is_some(), "input: {}, events: {:?}", input, events);
            match stop.unwrap() {
                ProviderEvent::Stop { reason } => assert_eq!(*reason, expected, "input: {}", input),
                _ => unreachable!(),
            }
        }
    }

    #[tokio::test]
    async fn parses_done_marker_without_finish_reason() {
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], ProviderEvent::TextDelta(t) if t == "hi"));
        assert!(matches!(
            &events[1],
            ProviderEvent::Stop {
                reason: StopReason::EndTurn
            }
        ));
    }

    #[tokio::test]
    async fn parses_usage_in_final_chunk() {
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 3);
        match &events[1] {
            ProviderEvent::Usage(u) => {
                assert_eq!(u.input_tokens, 10);
                assert_eq!(u.output_tokens, 5);
                assert_eq!(u.cache_creation_input_tokens, None);
                assert_eq!(u.cache_read_input_tokens, None);
            }
            _ => panic!("expected Usage event, got: {:?}", events[1]),
        }
    }

    #[tokio::test]
    async fn parses_anthropic_style_cache_tokens() {
        // OpenAI-compatible gateway passing through Anthropic-style cache fields
        // directly on the usage object.
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":20,\"cache_creation_input_tokens\":50,\"cache_read_input_tokens\":200}}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        match &events[1] {
            ProviderEvent::Usage(u) => {
                assert_eq!(u.input_tokens, 100);
                assert_eq!(u.output_tokens, 20);
                assert_eq!(u.cache_creation_input_tokens, Some(50));
                assert_eq!(u.cache_read_input_tokens, Some(200));
            }
            _ => panic!("expected Usage event, got: {:?}", events[1]),
        }
    }

    #[tokio::test]
    async fn parses_openai_style_cached_tokens() {
        // OpenAI native convention: usage.prompt_tokens_details.cached_tokens
        // (cache READ only; no cache creation concept).
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":20,\"prompt_tokens_details\":{\"cached_tokens\":150}}}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        match &events[1] {
            ProviderEvent::Usage(u) => {
                assert_eq!(u.input_tokens, 100);
                assert_eq!(u.output_tokens, 20);
                assert_eq!(u.cache_creation_input_tokens, None);
                assert_eq!(u.cache_read_input_tokens, Some(150));
            }
            _ => panic!("expected Usage event, got: {:?}", events[1]),
        }
    }

    #[tokio::test]
    async fn anthropic_style_cache_tokens_take_precedence() {
        // When both conventions are present, Anthropic-style wins for
        // cache_read (it's more specific), and cache_creation is populated.
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":20,\"cache_creation_input_tokens\":50,\"cache_read_input_tokens\":200,\"prompt_tokens_details\":{\"cached_tokens\":999}}}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        match &events[1] {
            ProviderEvent::Usage(u) => {
                assert_eq!(u.cache_creation_input_tokens, Some(50));
                assert_eq!(u.cache_read_input_tokens, Some(200));
            }
            _ => panic!("expected Usage event, got: {:?}", events[1]),
        }
    }

    #[tokio::test]
    async fn ignores_empty_delta_chunks() {
        let body = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 2);
    }

    #[tokio::test]
    async fn multiple_tool_calls_in_one_response() {
        let body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"function\":{\"name\":\"read\",\"arguments\":\"\"}}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_b\",\"function\":{\"name\":\"write\",\"arguments\":\"\"}}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{}\"}}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"function\":{\"arguments\":\"{}\"}}]}}]}\n\n\
             data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 7, "events: {:?}", events);
        assert!(
            matches!(&events[0], ProviderEvent::ToolUseStart { id, name } if id == "call_a" && name == "read")
        );
        assert!(
            matches!(&events[1], ProviderEvent::ToolUseStart { id, name } if id == "call_b" && name == "write")
        );
        assert!(matches!(&events[2], ProviderEvent::ToolUseDelta { id, .. } if id == "call_a"));
        assert!(matches!(&events[3], ProviderEvent::ToolUseDelta { id, .. } if id == "call_b"));
        assert!(matches!(&events[4], ProviderEvent::ToolUseEnd { id } if id == "call_a"));
        assert!(matches!(&events[5], ProviderEvent::ToolUseEnd { id } if id == "call_b"));
        assert!(matches!(
            &events[6],
            ProviderEvent::Stop {
                reason: StopReason::EndTurn
            }
        ));
    }

    #[tokio::test]
    async fn surfaces_invalid_json_as_error() {
        let body = "data: not valid json\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Err(ProviderError::Stream(_))));
    }

    #[tokio::test]
    async fn surfaces_a_nested_stream_error_instead_of_ignoring_it() {
        let body = "data: {\"error\":{\"message\":\"overloaded\",\"type\":\"server_error\",\"code\":\"server_error\"}}\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        match &events[0] {
            Err(ProviderError::Server(msg)) => assert!(msg.contains("overloaded"), "got: {msg}"),
            other => panic!("expected a Server error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn classifies_openai_codes_apart() {
        let cases = [
            ("server_error", "server"),
            ("rate_limit_exceeded", "rate"),
            ("invalid_api_key", "auth"),
            ("invalid_request_error", "invalid"),
        ];
        for (code, expected) in cases {
            let body = format!(
                "data: {{\"error\":{{\"message\":\"m\",\"type\":\"{code}\",\"code\":\"{code}\"}}}}\n\n"
            );
            let events = collect_events(vec![body.as_bytes()]).await;
            let ok = matches!(
                (expected, &events[0]),
                ("server", Err(ProviderError::Server(_)))
                    | ("rate", Err(ProviderError::RateLimited))
                    | ("auth", Err(ProviderError::Auth(_)))
                    | ("invalid", Err(ProviderError::InvalidRequest(_)))
            );
            assert!(ok, "{code} -> {expected}, got {:?}", events[0]);
        }
    }

    #[tokio::test]
    async fn an_unknown_code_stays_terminal() {
        // Review M6: the brief requires an unknown-code case. A code that is
        // not recognised must not be promoted to a retryable fault, even when
        // the surrounding `type` is unrecognised too.
        let body = "data: {\"error\":{\"message\":\"m\",\"type\":\"some_type\",\"code\":\"mystery_code\"}}\n\n";
        let events = collect_events(vec![body.as_bytes()]).await;
        assert!(
            matches!(&events[0], Err(ProviderError::Stream(_))),
            "an unknown code must stay terminal, got {:?}",
            events[0]
        );
    }

    #[tokio::test]
    async fn a_flat_error_frame_is_classified_too() {
        // OpenAI's documented stream error is flat: `{"type":"error","code":
        // "rate_limit_exceeded","message":"..."}`. It carries no nested
        // `error` object, so classifying only the nested shape would let a real
        // rate limit through unclassified.
        let body =
            "data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\",\"message\":\"slow\"}\n\n";
        let events = collect_events(vec![body.as_bytes()]).await;
        assert!(
            matches!(&events[0], Err(ProviderError::RateLimited)),
            "a flat error frame must be classified, got {:?}",
            events[0]
        );
    }

    #[tokio::test]
    async fn an_exhausted_quota_is_not_treated_as_a_transient_rate_limit() {
        let body = "data: {\"error\":{\"message\":\"quota\",\"code\":\"insufficient_quota\"}}\n\n";
        let events = collect_events(vec![body.as_bytes()]).await;
        assert!(
            matches!(&events[0], Err(ProviderError::InvalidRequest(_))),
            "an exhausted quota must not be retried as rate limiting: {:?}",
            events[0]
        );
    }

    #[tokio::test]
    async fn an_error_frame_prevents_a_later_success_stop() {
        let body = "data: {\"error\":{\"message\":\"boom\",\"code\":\"server_error\"}}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"never\"},\"finish_reason\":\"stop\"}]}\n\n";
        let events = collect_events(vec![body.to_string().into_bytes().as_slice()]).await;
        assert_eq!(events.len(), 1, "events: {events:?}");
        assert!(
            matches!(&events[0], Err(ProviderError::Server(_))),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn defers_tool_use_start_until_name_present() {
        // id arrives before name: no ToolUseStart until the name shows up.
        let body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_x\"}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"read\",\"arguments\":\"\"}}]}}]}\n\n\
             data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 3, "events: {:?}", events);
        assert!(
            matches!(&events[0], ProviderEvent::ToolUseStart { id, name } if id == "call_x" && name == "read")
        );
        assert!(matches!(&events[1], ProviderEvent::ToolUseEnd { id } if id == "call_x"));
    }

    #[tokio::test]
    async fn buffers_arguments_arriving_before_name() {
        // Arguments that arrive before the name must not be lost; they are
        // re-emitted as a ToolUseDelta right after the deferred ToolUseStart.
        let body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_x\",\"function\":{\"arguments\":\"{\\\"p\\\":\"}}]}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"read\"}}]}}]}\n\n\
             data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert_eq!(events.len(), 4, "events: {:?}", events);
        assert!(
            matches!(&events[0], ProviderEvent::ToolUseStart { id, name } if id == "call_x" && name == "read")
        );
        assert!(
            matches!(&events[1], ProviderEvent::ToolUseDelta { id, partial_json } if id == "call_x" && partial_json == "{\"p\":")
        );
        assert!(matches!(&events[2], ProviderEvent::ToolUseEnd { id } if id == "call_x"));
    }

    #[tokio::test]
    async fn discards_tool_call_that_never_gets_a_name() {
        // An id with no name must never become a tool call. Its arguments are
        // downgraded to text so the model's intent is not silently lost.
        let body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_y\",\"function\":{\"arguments\":\"{}\"}}]}}]}\n\n\
             data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events = collect_events(vec![bytes.as_slice()]).await;
        let events: Vec<ProviderEvent> = events.into_iter().filter_map(|r| r.ok()).collect();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ProviderEvent::ToolUseStart { .. })),
            "no ToolUseStart may be emitted: {:?}",
            events
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ProviderEvent::TextDelta(t) if t == "{}")),
            "arguments must be downgraded to text: {:?}",
            events
        );
        assert!(matches!(events.last(), Some(ProviderEvent::Stop { .. })));
    }

    #[tokio::test]
    async fn reasoning_content_is_parsed_as_thinking_block() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"step \"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"one\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"answer\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_events(vec![bytes.as_slice()])
            .await
            .into_iter()
            .filter_map(|r| r.ok())
            .collect();

        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                ProviderEvent::ReasoningDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["step ", "one"], "展示通道按增量产出");

        let block = events.iter().find_map(|e| match e {
            ProviderEvent::ThinkingBlock { text, token } => Some((text.clone(), token.clone())),
            _ => None,
        });
        let (text, token) = block.expect("stream end must emit one ThinkingBlock");
        assert_eq!(
            text, "step one",
            "整条消息的 reasoning_content 汇总为一个块"
        );
        assert_eq!(token, yi_agent_core::ThinkingToken::None, "DeepSeek 无凭证");
    }

    /// vLLM (and several other OpenAI-compatible servers) stream the chain of
    /// thought in `delta.reasoning`, not DeepSeek's `delta.reasoning_content`.
    /// A chat-mode stream that only carries that key emitted **no** events at
    /// all, so the accumulator saw a silent stream and the turn died as an
    /// idle stall 60s in — exactly the "simple tasks work, hard tasks stall"
    /// shape, because only long reasoning streams send that many frames.
    #[tokio::test]
    async fn parses_vllm_reasoning_field_as_reasoning_delta() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning\":\"step \"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"reasoning\":\"one\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"answer\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
             data: [DONE]\n\n";
        let bytes = body.to_string().into_bytes();
        let events: Vec<ProviderEvent> = collect_events(vec![bytes.as_slice()])
            .await
            .into_iter()
            .filter_map(|r| r.ok())
            .collect();

        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                ProviderEvent::ReasoningDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            deltas,
            vec!["step ", "one"],
            "vLLM 的 reasoning 也必须进展示通道"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ProviderEvent::TextDelta(t) if t == "answer")),
            "正文不受影响: {events:?}"
        );
    }

    /// The user-visible symptom this class of bug causes: a hard task streams
    /// minutes of chain-of-thought, the accumulator sees no event, and the turn
    /// is killed as an idle stall. Frames spaced well inside the idle window
    /// must keep the stream alive.
    #[tokio::test]
    async fn reasoning_only_frames_keep_the_stream_from_stalling() {
        use std::time::Duration;
        use yi_agent_core::provider::{StreamEnd, accumulate_stream};

        // Five frames, 20ms apart, with a 120ms idle window: any single gap is
        // well inside the window, so only a parser that emits *no event* for a
        // reasoning frame can trip the stall.
        let frames: Vec<Vec<u8>> = (0..5)
            .map(|i| {
                format!(
                    "data: {{\"choices\":[{{\"delta\":{{\"reasoning\":\"r{i}\"}}}}]}}\n\n"
                )
                .into_bytes()
            })
            .chain(std::iter::once(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n".to_vec(),
            ))
            .collect();

        let stream = futures::stream::unfold(0usize, move |i| {
            let frames = frames.clone();
            async move {
                if i >= frames.len() {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
                Some((
                    Ok::<_, reqwest::Error>(Bytes::from(frames[i].clone())),
                    i + 1,
                ))
            }
        })
        .boxed();

        let events =
            OpenaiStream::new(stream).map(|item| item.unwrap_or_else(ProviderEvent::StreamError));
        let (content, end, _) =
            accumulate_stream(events.boxed(), |_| {}, Some(Duration::from_millis(120)))
                .await
                .expect("stream must not fail");

        assert_ne!(
            end,
            StreamEnd::Stopped(yi_agent_core::StopReason::Stalled),
            "reasoning frames must count as activity"
        );
        assert!(
            content
                .iter()
                .any(|b| matches!(b, yi_agent_core::ContentBlock::Text(t) if t == "done")),
            "the answer text must survive: {content:?}"
        );
        assert!(
            content
                .iter()
                .any(|b| matches!(b, yi_agent_core::ContentBlock::Thinking { text, .. } if text == "r0r1r2r3r4")),
            "the reasoning must be accumulated, not dropped: {content:?}"
        );
    }

    #[tokio::test]
    async fn surfaces_invalid_utf8_as_a_stream_error() {
        let chunks: Vec<Result<Bytes, reqwest::Error>> =
            vec![Ok(Bytes::from_static(b"data: \xff\n\n"))];
        let stream = OpenaiStream::new(stream::iter(chunks));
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
