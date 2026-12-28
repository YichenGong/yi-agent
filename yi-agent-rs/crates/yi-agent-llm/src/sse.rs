//! SSE 字节流的行解析与传输骨架。
//!
//! 三个 provider 流（Anthropic、OpenAI chat、OpenAI responses）共用这里的
//! `SseLineParser`（按行切分、还原 `data:` 负载）与 `SseStreamCore`（缓冲、内部流
//! 轮询、传输错误分类）。provider 各自只保留把一帧 JSON 解析成 `ProviderEvent` 的
//! `parse_frame`。

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::{Stream, StreamExt};

use yi_agent_core::{ProviderError, ProviderEvent};

/// 一个已完成的 SSE 帧：其 `data:` 负载（多个 data 行以 `\n` 连接）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    pub data: String,
}

impl SseFrame {
    fn new(data: String) -> Self {
        Self { data }
    }
}

/// 把原始字节块切分成 SSE 帧。
///
/// 缓冲的是**字节**（不是 `String`），因此 TCP 分片把一个多字节 UTF-8 字符切成两半
/// 时不会丢数据：只有在一整行（以 `\n` 结尾）到齐后才解码 UTF-8。
#[derive(Default)]
pub struct SseLineParser {
    buf: Vec<u8>,
    current_data_lines: Vec<String>,
}

impl SseLineParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一段字节，返回本次新完成的帧。
    ///
    /// 非法 UTF-8 的行产出一个 `Err` 帧，并清空已累积的 `data:` 行。
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<Result<SseFrame, ProviderError>> {
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();

        // 逐行处理，末尾不完整的行留在缓冲里。
        while let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.buf.drain(..=nl).collect();
            let line_bytes = &line_bytes[..line_bytes.len().saturating_sub(1)];

            let mut line = match std::str::from_utf8(line_bytes) {
                Ok(s) => s.to_string(),
                Err(e) => {
                    // 丢弃损坏行，清掉已累积的 data 行，以帧级错误上报。
                    self.current_data_lines.clear();
                    frames.push(Err(ProviderError::Stream(format!(
                        "invalid UTF-8 in SSE line: {e}"
                    ))));
                    continue;
                }
            };

            if line.ends_with('\r') {
                line.pop();
            }

            if line.is_empty() {
                // 空行 = 帧边界。有 data 就产出一帧。
                if !self.current_data_lines.is_empty() {
                    let data = std::mem::take(&mut self.current_data_lines).join("\n");
                    frames.push(Ok(SseFrame::new(data)));
                }
                continue;
            }

            if let Some(rest) = line.strip_prefix("data:") {
                self.current_data_lines.push(rest.trim().to_string());
            }
            // `event:` / `id:` / `retry:` 与 `:` 注释行一律忽略：分派只看 JSON 的
            // `type` 字段。
        }

        frames
    }
}

/// SSE 流共用的传输骨架。
///
/// 持有行解析器、内部字节流与待发帧队列，并把传输层错误分类唯一化：
/// 只有**超时**映射为 `Network`（agent 循环解释为「请求期限到达」），其余传输中断
/// 映射为 `Connection`。二者分开是因为混用会把断连误报成 timeout；`Connection`
/// 是否参与重试由上层策略决定，不在此处。
///
/// 分类必须在 `is_timeout()` 上做：一个 reqwest deadline 的 `Display` 是
/// "error decoding response body"，不含 "timed out" 文本，只有 `is_timeout()`
/// 会回溯 source 链。因此这里**禁止**改用 `is_decode()`（或任何解码分支判定）来分类：
/// 请求 deadline 的 `Display` 同样会匹配它，会把可重试的超时误判成不可重试的传输中断。
pub struct SseStreamCore<S> {
    line_parser: SseLineParser,
    inner: S,
    pending_frames: VecDeque<Result<SseFrame, ProviderError>>,
    /// 内层流是否已结束（一旦结束就永远结束）。
    input_ended: bool,
}

impl<S> SseStreamCore<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    pub fn new(inner: S) -> Self {
        Self {
            line_parser: SseLineParser::new(),
            inner,
            pending_frames: VecDeque::new(),
            input_ended: false,
        }
    }

    /// 取下一个帧（一次一个，调用方消费完再取）。
    ///
    /// - `Some(Ok(frame))`：有新帧；
    /// - `Some(Err(e))`：帧级或传输级错误，调用方应原样上抛并结束流；
    /// - `None`：内部流结束且缓冲已排空；
    /// - `Pending`：当前无数据，调用方应返回 `Poll::Pending`。
    pub fn poll_next_frame(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<SseFrame, ProviderError>>> {
        loop {
            if let Some(frame) = self.pending_frames.pop_front() {
                return Poll::Ready(Some(frame));
            }

            if self.input_ended {
                return Poll::Ready(None);
            }

            match self.inner.poll_next_unpin(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    self.input_ended = true;
                    // 回到循环：若这一批 feed 还有残留帧则先发完，否则返回 None。
                }
                Poll::Ready(Some(Err(e))) => {
                    // 超时与断连必须分开：`Network` 被 agent 循环解释为「请求期限
                    // 到达」，而 connection reset 不是期限问题。二者混用会把
                    // 断连误报成 timeout，也会让断连失去可恢复的分类。
                    let error = if e.is_timeout() {
                        ProviderError::Network(format!("stream error: timed out: {e}"))
                    } else {
                        ProviderError::Connection(format!("stream error: {e}"))
                    };
                    return Poll::Ready(Some(Err(error)));
                }
                Poll::Ready(Some(Ok(chunk))) => {
                    let frames = self.line_parser.feed(&chunk);
                    self.pending_frames.extend(frames);
                }
            }
        }
    }
}

/// Builds the provider-specific parse error for a malformed SSE JSON frame.
///
/// Every provider shared the identical `"invalid SSE JSON: {e}; data: {data}"`
/// text; centralising it keeps the message (and any downstream match on it)
/// in one place.
pub fn invalid_sse_json_error(err: &serde_json::Error, data: &str) -> ProviderError {
    ProviderError::Stream(format!("invalid SSE JSON: {err}; data: {data}"))
}

/// Provider-specific frame decoder.
///
/// The shared [`SseEventStream`] owns the buffering / polling skeleton; a parser
/// only turns one decoded [`SseFrame`] into zero or more [`ProviderEvent`]s.
///
/// **Terminal semantics belong to the parser, not the wrapper.** Returning
/// `Err` is reported to the caller once, but the wrapper keeps polling the
/// next frame; a parser that considers a failure final must latch its own
/// `stopped` flag (as the Anthropic and Responses parsers do) so later frames
/// are swallowed.
pub trait FrameParser: Unpin {
    fn parse_frame(&mut self, frame: SseFrame) -> Result<Vec<ProviderEvent>, ProviderError>;
}

/// A [`Stream`] of provider events over an SSE byte stream.
///
/// Wraps the shared [`SseStreamCore`] with a [`FrameParser`]: frames are decoded
/// one at a time, each yields a batch of events, and the batch is drained in
/// order across successive polls before fetching the next frame. Naturally
/// `Unpin` (no pin projection), so the `Stream` impl can use `Pin::new`.
pub struct SseEventStream<S, P> {
    core: SseStreamCore<S>,
    parser: P,
    pending_events: VecDeque<ProviderEvent>,
}

impl<S, P> SseEventStream<S, P>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
    P: FrameParser,
{
    /// Construct from an inner byte stream and a provider parser.
    ///
    /// Named `with_parser` rather than `new` so provider-specific inherent
    /// `new(inner)` impls (on the type aliases) cannot collide with it.
    pub fn with_parser(inner: S, parser: P) -> Self {
        Self {
            core: SseStreamCore::new(inner),
            parser,
            pending_events: VecDeque::new(),
        }
    }
}

impl<S, P> Stream for SseEventStream<S, P>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
    P: FrameParser,
{
    type Item = Result<ProviderEvent, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // `SseEventStream` holds only `Unpin` fields, so this is sound without
        // any `unsafe` / `pin-project`.
        let this = self.get_mut();
        loop {
            if let Some(event) = this.pending_events.pop_front() {
                return Poll::Ready(Some(Ok(event)));
            }

            match this.core.poll_next_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Some(Err(e))),
                Poll::Ready(Some(Ok(frame))) => match this.parser.parse_frame(frame) {
                    Ok(events) => {
                        if events.is_empty() {
                            continue;
                        }
                        this.pending_events.extend(events);
                    }
                    // Reported once, then polling resumes: the parser decides
                    // whether an error is terminal via its own `stopped` flag.
                    Err(e) => return Poll::Ready(Some(Err(e))),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(chunks: &[&[u8]]) -> Vec<Result<SseFrame, ProviderError>> {
        let mut parser = SseLineParser::new();
        let mut out = Vec::new();
        for c in chunks {
            out.extend(parser.feed(c));
        }
        out
    }

    #[test]
    fn parses_single_frame_line_variants() {
        // One frame in, one exact payload out. Each case names itself in a
        // failure so a wrong parse cannot hide behind a shared shape.
        // "中" = E4 B8 AD；在第二个字节后切断。
        let full_utf8 = "data: 中\n\n".as_bytes();
        let cases: Vec<(&str, Vec<&[u8]>, &str)> = vec![
            (
                "single data line",
                vec![b"data: {\"a\":1}\n\n"],
                "{\"a\":1}",
            ),
            (
                "partial trailing line",
                vec![b"data: {\"a\"", b":1}\n\n"],
                "{\"a\":1}",
            ),
            (
                "chunk split inside a utf8 char",
                vec![&full_utf8[..7], &full_utf8[7..]],
                "中",
            ),
            (
                "crlf line endings",
                vec![b"data: {\"a\":1}\r\n\r\n"],
                "{\"a\":1}",
            ),
            (
                "comment line ignored",
                vec![b": ping\ndata: {\"a\":1}\n\n"],
                "{\"a\":1}",
            ),
            (
                "multiple data lines joined with newline",
                vec![b"data: line1\ndata: line2\n\n"],
                "line1\nline2",
            ),
            (
                "done sentinel passed through",
                vec![b"data: [DONE]\n\n"],
                "[DONE]",
            ),
        ];
        for (label, chunks, expected) in cases {
            let frames = feed_all(&chunks);
            assert_eq!(frames.len(), 1, "{label}: expected exactly one frame");
            assert_eq!(
                frames[0].as_ref().unwrap().data,
                expected,
                "{label}: wrong frame payload"
            );
        }
    }

    #[test]
    fn surfaces_invalid_utf8_as_an_error_frame() {
        let frames = feed_all(&[b"data: \xff\n\n"]);
        assert_eq!(frames.len(), 1);
        match frames[0].as_ref().unwrap_err() {
            ProviderError::Stream(msg) => {
                assert!(msg.starts_with("invalid UTF-8 in SSE line: "), "got: {msg}")
            }
            other => panic!("expected Stream error, got {other:?}"),
        }
    }

    /// A break that is not a deadline must not be reported as `Network`: the
    /// agent loop reads `Network` as "the request deadline elapsed". It is a
    /// connection failure instead.
    ///
    /// Note on `Connection` and retry: the classification is independent of
    /// any retry decision. The core agent loop maps `Connection` to
    /// `RetryCause::NetworkError` (`retryable_provider_error_cause`) and resends
    /// it within the shared bounded request-attempt budget, so a transient
    /// transport break is recovered rather than ending the turn. This variant
    /// only classifies; the retry policy lives in core.
    #[tokio::test]
    async fn a_transport_break_is_classified_as_a_connection_failure() {
        use bytes::Bytes;
        // A request that cannot even be built yields a non-timeout
        // `reqwest::Error`. That exercises the "any non-timeout transport
        // error" branch; it is not a simulated TCP reset or DNS failure.
        let transport_error = reqwest::get("not-a-url").await.unwrap_err();
        assert!(
            !transport_error.is_timeout(),
            "the fixture must not be a timeout"
        );
        let inner = futures::stream::iter(vec![
            Ok(Bytes::from_static(b"data: {}\n\n")),
            Err(transport_error),
        ]);
        let mut core = SseStreamCore::new(inner);
        let w = std::task::Waker::noop();
        let mut cx = Context::from_waker(w);

        assert!(matches!(
            core.poll_next_frame(&mut cx),
            Poll::Ready(Some(Ok(_)))
        ));
        match core.poll_next_frame(&mut cx) {
            Poll::Ready(Some(Err(ProviderError::Connection(msg)))) => {
                assert!(msg.starts_with("stream error: "), "got: {msg}");
            }
            other => panic!("expected a Connection failure, got {other:?}"),
        }
    }

    #[test]
    fn core_returns_none_when_the_inner_stream_ends_empty() {
        let w = std::task::Waker::noop();
        let mut cx = Context::from_waker(w);
        let inner = futures::stream::empty::<Result<Bytes, reqwest::Error>>();
        let mut core = SseStreamCore::new(inner);
        assert!(matches!(core.poll_next_frame(&mut cx), Poll::Ready(None)));
    }

    #[test]
    fn core_yields_frames_from_an_inner_chunk_one_at_a_time() {
        let w = std::task::Waker::noop();
        let mut cx = Context::from_waker(w);
        let inner = futures::stream::iter(vec![Ok(Bytes::from_static(
            b"data: {\"a\":1}\n\ndata: {\"b\":2}\n\n",
        ))]);
        let mut core = SseStreamCore::new(inner);
        match core.poll_next_frame(&mut cx) {
            Poll::Ready(Some(Ok(frame))) => assert_eq!(frame.data, "{\"a\":1}"),
            other => panic!("expected first frame, got {other:?}"),
        }
        match core.poll_next_frame(&mut cx) {
            Poll::Ready(Some(Ok(frame))) => assert_eq!(frame.data, "{\"b\":2}"),
            other => panic!("expected second frame, got {other:?}"),
        }
        assert!(matches!(core.poll_next_frame(&mut cx), Poll::Ready(None)));
    }

    // ---- SseEventStream<S, P> ------------------------------------------------

    use std::pin::Pin;

    use futures::stream;
    use yi_agent_core::ProviderEvent;

    /// Deterministic test parser: `"two"` produces two events, `"bad"` errors,
    /// `"empty"` produces nothing, anything else echoes as one `TextDelta`.
    struct TestParser;

    impl FrameParser for TestParser {
        fn parse_frame(&mut self, frame: SseFrame) -> Result<Vec<ProviderEvent>, ProviderError> {
            match frame.data.as_str() {
                "two" => Ok(vec![
                    ProviderEvent::TextDelta("a".into()),
                    ProviderEvent::TextDelta("b".into()),
                ]),
                "bad" => Err(ProviderError::Stream("boom".into())),
                "empty" => Ok(Vec::new()),
                other => Ok(vec![ProviderEvent::TextDelta(other.to_string())]),
            }
        }
    }

    fn bytes_stream(
        body: &'static [u8],
    ) -> impl Stream<Item = Result<Bytes, reqwest::Error>> + Unpin {
        stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from_static(body))])
    }

    #[test]
    fn sse_event_stream_drains_multi_event_vec_in_order() {
        let mut s = SseEventStream::with_parser(bytes_stream(b"data: two\n\n"), TestParser);
        let w = std::task::Waker::noop();
        let mut cx = Context::from_waker(w);

        match Pin::new(&mut s).poll_next(&mut cx) {
            Poll::Ready(Some(Ok(ProviderEvent::TextDelta(t)))) => assert_eq!(t, "a"),
            other => panic!("expected first event, got {other:?}"),
        }
        match Pin::new(&mut s).poll_next(&mut cx) {
            Poll::Ready(Some(Ok(ProviderEvent::TextDelta(t)))) => assert_eq!(t, "b"),
            other => panic!("expected second event, got {other:?}"),
        }
        assert!(matches!(
            Pin::new(&mut s).poll_next(&mut cx),
            Poll::Ready(None)
        ));
    }

    #[test]
    fn sse_event_stream_continues_after_parse_error_when_parser_not_stopped() {
        // The wrapper must not treat a `parse_frame` error as the end of the
        // stream: each parser owns its own `stopped` latch. A non-stopping
        // parser errors once, then the next frame is still delivered.
        let mut s =
            SseEventStream::with_parser(bytes_stream(b"data: bad\n\ndata: ok\n\n"), TestParser);
        let w = std::task::Waker::noop();
        let mut cx = Context::from_waker(w);

        match Pin::new(&mut s).poll_next(&mut cx) {
            Poll::Ready(Some(Err(ProviderError::Stream(msg)))) => assert_eq!(msg, "boom"),
            other => panic!("expected the parse error, got {other:?}"),
        }
        match Pin::new(&mut s).poll_next(&mut cx) {
            Poll::Ready(Some(Ok(ProviderEvent::TextDelta(t)))) => assert_eq!(t, "ok"),
            other => panic!("expected the stream to continue, got {other:?}"),
        }
        assert!(matches!(
            Pin::new(&mut s).poll_next(&mut cx),
            Poll::Ready(None)
        ));
    }

    #[test]
    fn sse_event_stream_skips_empty_event_frames_and_ends_on_eof() {
        let mut s =
            SseEventStream::with_parser(bytes_stream(b"data: empty\n\ndata: x\n\n"), TestParser);
        let w = std::task::Waker::noop();
        let mut cx = Context::from_waker(w);

        match Pin::new(&mut s).poll_next(&mut cx) {
            Poll::Ready(Some(Ok(ProviderEvent::TextDelta(t)))) => assert_eq!(t, "x"),
            other => panic!("expected the empty frame to be skipped, got {other:?}"),
        }
        assert!(matches!(
            Pin::new(&mut s).poll_next(&mut cx),
            Poll::Ready(None)
        ));
    }
}
