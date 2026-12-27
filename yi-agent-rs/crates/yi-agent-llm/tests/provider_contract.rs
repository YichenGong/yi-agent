//! 跨 provider 的能力契约测试。
//!
//! 同一套**语义**用例，对 Anthropic 与 OpenAI 各跑一遍。报文形状由各 provider
//! 自己决定（真实 wire 格式），但断言的是能力结论：文本累积、工具调用、多工具、
//! 混排顺序、无参数工具、usage 合并、错误码分类。
//!
//! 存在理由：两条 provider 路径历史上出现过行为漂移——Anthropic 把
//! `stop_reason: tool_use` 映射成终止原因，导致工具**从不执行**，而 OpenAI 一直
//! 正确。单 provider 的单元测试无法发现这种漂移，只有同一契约下的横向对比可以。
//!
//! 全部默认运行，无需 API key。

use std::sync::Arc;
use std::time::Duration;

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use yi_agent_core::{
    ContentBlock, GenParams, Message, Provider, ProviderError, ProviderRequest, ProviderResponse,
    StopReason, ToolSchema,
};
use yi_agent_llm::{AnthropicProvider, AnthropicProviderOpts, OpenaiProvider, OpenaiProviderOpts};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Anthropic,
    Openai,
}

const KINDS: [Kind; 2] = [Kind::Anthropic, Kind::Openai];

/// All three wire protocols for the cross-layer retry tests: the Anthropic
/// Messages API, and the two distinct OpenAI endpoints (a chat error frame and
/// a Responses `response.failed` frame have different parse chains).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channel {
    Anthropic,
    OpenaiChat,
    OpenaiResponses,
}

const CHANNELS: [Channel; 3] = [
    Channel::Anthropic,
    Channel::OpenaiChat,
    Channel::OpenaiResponses,
];

fn provider(kind: Kind, base_url: &str) -> Box<dyn Provider> {
    match kind {
        Kind::Anthropic => Box::new(
            AnthropicProvider::new(AnthropicProviderOpts {
                base_url: Some(base_url.to_string()),
                api_key: Some("test-key".into()),
                timeout: Some(Duration::from_secs(5)),
                ..Default::default()
            })
            .expect("anthropic provider"),
        ),
        Kind::Openai => Box::new(
            OpenaiProvider::new(OpenaiProviderOpts {
                base_url: Some(format!("{base_url}/v1")),
                api_key: Some("test-key".into()),
                timeout: Some(Duration::from_secs(5)),
                // 显式 chat：避免 auto 探测多打一次 /responses。
                api_style: Some("chat".into()),
                ..Default::default()
            })
            .expect("openai provider"),
        ),
    }
}

fn request_path(kind: Kind) -> &'static str {
    match kind {
        Kind::Anthropic => "/v1/messages",
        Kind::Openai => "/v1/chat/completions",
    }
}

fn read_tool() -> ToolSchema {
    ToolSchema {
        name: "read".into(),
        description: "read a file".into(),
        input_schema: serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    }
}

fn request(tools: Vec<ToolSchema>) -> ProviderRequest {
    ProviderRequest {
        model: "test-model".into(),
        system: None,
        messages: vec![Message::user("go")],
        tools,
        params: GenParams::default(),
        request_id: None,
    }
}

/// What one protocol needs to drive a cross-layer retry test: the path its
/// client posts to, a first response carrying a transient in-stream failure,
/// and a second response that ends cleanly.
struct RetryScript {
    path: &'static str,
    failure_body: &'static str,
    success_body: &'static str,
}

/// Drain an agent event stream to completion.
async fn collect_agent_events(
    mut stream: futures::stream::BoxStream<'static, yi_agent_core::AgentEvent>,
) -> Vec<yi_agent_core::AgentEvent> {
    use futures::StreamExt;
    let mut out = Vec::new();
    while let Some(event) = stream.next().await {
        out.push(event);
    }
    out
}

fn retry_script(channel: Channel) -> RetryScript {
    match channel {
        Channel::Anthropic => RetryScript {
            path: "/v1/messages",
            failure_body: "event: content_block_delta\n\
                 data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"stale\"}}\n\n\
                 event: error\n\
                 data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n",
            success_body: "event: content_block_start\n\
                 data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                 event: content_block_delta\n\
                 data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"fresh\"}}\n\n\
                 event: content_block_stop\n\
                 data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                 event: message_delta\n\
                 data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
                 event: message_stop\n\
                 data: {\"type\":\"message_stop\"}\n\n",
        },
        Channel::OpenaiChat => RetryScript {
            path: "/v1/chat/completions",
            failure_body: "data: {\"choices\":[{\"delta\":{\"content\":\"stale\"}}]}\n\n\
                 data: {\"error\":{\"message\":\"boom\",\"type\":\"server_error\",\"code\":\"server_error\"}}\n\n",
            success_body: "data: {\"choices\":[{\"delta\":{\"content\":\"fresh\"}}]}\n\n\
                 data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n\
                 data: [DONE]\n\n",
        },
        Channel::OpenaiResponses => RetryScript {
            path: "/v1/responses",
            failure_body: "event: response.output_text.delta\n\
                 data: {\"type\":\"response.output_text.delta\",\"delta\":\"stale\"}\n\n\
                 event: response.failed\n\
                 data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"overloaded\"}}}\n\n",
            success_body: "event: response.output_text.delta\n\
                 data: {\"type\":\"response.output_text.delta\",\"delta\":\"fresh\"}\n\n\
                 event: response.completed\n\
                 data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
        },
    }
}

fn retry_provider(channel: Channel, base_url: &str) -> Arc<dyn Provider> {
    match channel {
        Channel::Anthropic => Arc::new(
            AnthropicProvider::new(AnthropicProviderOpts {
                base_url: Some(base_url.to_string()),
                api_key: Some("test-key".into()),
                timeout: Some(Duration::from_secs(5)),
                ..Default::default()
            })
            .expect("anthropic provider"),
        ),
        Channel::OpenaiChat => Arc::new(
            OpenaiProvider::new(OpenaiProviderOpts {
                base_url: Some(format!("{base_url}/v1")),
                api_key: Some("test-key".into()),
                timeout: Some(Duration::from_secs(5)),
                api_style: Some("chat".into()),
                ..Default::default()
            })
            .expect("openai chat provider"),
        ),
        Channel::OpenaiResponses => Arc::new(
            OpenaiProvider::new(OpenaiProviderOpts {
                base_url: Some(format!("{base_url}/v1")),
                api_key: Some("test-key".into()),
                timeout: Some(Duration::from_secs(5)),
                api_style: Some("responses".into()),
                ..Default::default()
            })
            .expect("openai responses provider"),
        ),
    }
}

/// 挂一个固定 SSE body 到该 provider 的真实路径。
async fn mount(server: &MockServer, kind: Kind, body: &str) {
    Mock::given(method("POST"))
        .and(path(request_path(kind)))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(server)
        .await;
}

/// 纯文本：累积出单个 Text 块，以 EndTurn 收尾。
#[tokio::test]
async fn contract_plain_text() {
    for kind in KINDS {
        let body = match kind {
            Kind::Anthropic => {
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                 event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n\
                 event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" world\"}}\n\n\
                 event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                 event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
                 event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            }
            Kind::Openai => {
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n\
                 data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n\
                 data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n\
                 data: [DONE]\n\n"
            }
        };
        let server = MockServer::start().await;
        mount(&server, kind, body).await;
        let resp: ProviderResponse = provider(kind, &server.uri())
            .call(request(vec![]))
            .await
            .expect("call ok");

        assert_eq!(text_of_resp(&resp), "Hello world", "{kind:?}");
        assert_eq!(
            resp.content,
            vec![ContentBlock::Text("Hello world".into())],
            "{kind:?}: exactly one text block"
        );
        assert_eq!(resp.stop_reason, StopReason::EndTurn, "{kind:?}");
    }
}

fn text_of_resp(resp: &ProviderResponse) -> String {
    resp.content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

/// 单工具调用：累积出 ToolUse 块，且以 EndTurn 收尾（不是终止）。
///
/// 这是缺陷 A 的契约护栏：Anthropic 曾把 tool_use 映射成 Other，agent 循环因此
/// 直接中断，工具从不执行。
#[tokio::test]
async fn contract_single_tool_call_ends_with_end_turn() {
    for kind in KINDS {
        let body = match kind {
            Kind::Anthropic => {
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read\",\"input\":{}}}\n\n\
                 event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\"}}\n\n\
                 event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"a.rs\\\"}\"}}\n\n\
                 event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                 event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n\
                 event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            }
            Kind::Openai => {
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read\",\"arguments\":\"\"}}]}}]}\n\n\
                 data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n\
                 data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.rs\\\"}\"}}]}}]}\n\n\
                 data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
                 data: [DONE]\n\n"
            }
        };
        let server = MockServer::start().await;
        mount(&server, kind, body).await;
        let resp = provider(kind, &server.uri())
            .call(request(vec![read_tool()]))
            .await
            .expect("call ok");

        assert_eq!(resp.stop_reason, StopReason::EndTurn, "{kind:?}");
        let tool = resp
            .content
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolUse { name, input, .. } => Some((name.clone(), input.clone())),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{kind:?}: a ToolUse block must be accumulated"));
        assert_eq!(tool.0, "read", "{kind:?}");
        assert_eq!(
            tool.1,
            serde_json::json!({"path": "a.rs"}),
            "{kind:?}: argument fragments must be joined"
        );
    }
}

/// 两个工具一次返回：两个 ToolUse 块，顺序与报文一致。
#[tokio::test]
async fn contract_multiple_tool_calls_keep_order() {
    for kind in KINDS {
        let body = match kind {
            Kind::Anthropic => {
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_a\",\"name\":\"read\",\"input\":{}}}\n\n\
                 event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"p\\\":1}\"}}\n\n\
                 event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                 event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_b\",\"name\":\"write\",\"input\":{}}}\n\n\
                 event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"p\\\":2}\"}}\n\n\
                 event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n\
                 event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n\
                 event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            }
            Kind::Openai => {
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"p\\\":1}\"}}]}}]}\n\n\
                 data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_b\",\"function\":{\"name\":\"write\",\"arguments\":\"{\\\"p\\\":2}\"}}]}}]}\n\n\
                 data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
                 data: [DONE]\n\n"
            }
        };
        let server = MockServer::start().await;
        mount(&server, kind, body).await;
        let resp = provider(kind, &server.uri())
            .call(request(vec![read_tool()]))
            .await
            .expect("call ok");

        let names: Vec<String> = resp
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolUse { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            names,
            vec!["read".to_string(), "write".to_string()],
            "{kind:?}"
        );
    }
}

/// 文本 + 工具混排：content 顺序为 [Text, ToolUse]。
#[tokio::test]
async fn contract_text_before_tool_keeps_wire_order() {
    for kind in KINDS {
        let body = match kind {
            Kind::Anthropic => {
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                 event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"reading\"}}\n\n\
                 event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                 event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read\",\"input\":{}}}\n\n\
                 event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}\n\n\
                 event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n\
                 event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n\
                 event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            }
            Kind::Openai => {
                "data: {\"choices\":[{\"delta\":{\"content\":\"reading\"}}]}\n\n\
                 data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read\",\"arguments\":\"{}\"}}]}}]}\n\n\
                 data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
                 data: [DONE]\n\n"
            }
        };
        let server = MockServer::start().await;
        mount(&server, kind, body).await;
        let resp = provider(kind, &server.uri())
            .call(request(vec![read_tool()]))
            .await
            .expect("call ok");

        assert_eq!(
            resp.content.len(),
            2,
            "{kind:?}: text + tool, got {:?}",
            resp.content
        );
        assert!(matches!(resp.content[0], ContentBlock::Text(_)), "{kind:?}");
        assert!(
            matches!(resp.content[1], ContentBlock::ToolUse { .. }),
            "{kind:?}"
        );
    }
}

/// 无参数工具：解析为 `{}`，不报错。
///
/// 缺陷 C 的契约护栏：Anthropic 对无参数工具可以完全不发参数增量。
#[tokio::test]
async fn contract_zero_arg_tool_becomes_empty_object() {
    for kind in KINDS {
        let body = match kind {
            Kind::Anthropic => {
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_z\",\"name\":\"list_files\",\"input\":{}}}\n\n\
                 event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                 event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n\
                 event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            }
            Kind::Openai => {
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_z\",\"function\":{\"name\":\"list_files\",\"arguments\":\"\"}}]}}]}\n\n\
                 data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n\
                 data: [DONE]\n\n"
            }
        };
        let server = MockServer::start().await;
        mount(&server, kind, body).await;
        let resp = provider(kind, &server.uri())
            .call(request(vec![read_tool()]))
            .await
            .unwrap_or_else(|e| panic!("{kind:?}: a zero-arg tool must not error, got {e}"));

        let input = resp
            .content
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolUse { name, input, .. } if name == "list_files" => {
                    Some(input.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{kind:?}: list_files tool must be accumulated"));
        assert_eq!(input, serde_json::json!({}), "{kind:?}");
    }
}

/// usage 分片合并：最终 input 与 output 都保留，互不覆盖。
///
/// 缺陷 B 的契约护栏：Anthropic 的 message_delta 只带 output_tokens，整体覆盖会
/// 把 input_tokens 抹成 0，自动压缩因此永不触发。OpenAI 只在流尾发一次完整
/// usage，本用例对它同样成立（合并是幂等的）。
#[tokio::test]
async fn contract_usage_keeps_input_and_output() {
    for kind in KINDS {
        let body = match kind {
            Kind::Anthropic => {
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100000,\"cache_read_input_tokens\":90000}}}\n\n\
                 event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                 event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n\
                 event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                 event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":42}}\n\n\
                 event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            }
            Kind::Openai => {
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
                 data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n\
                 data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100000,\"completion_tokens\":42,\"prompt_tokens_details\":{\"cached_tokens\":90000}}}\n\n\
                 data: [DONE]\n\n"
            }
        };
        // 必须走 `accumulate_stream` —— 合并逻辑住在 core，测试侧自己合并会
        // 绕过被测代码，让「整体覆盖」的回归漏网。
        let server = MockServer::start().await;
        mount(&server, kind, body).await;
        let stream = provider(kind, &server.uri())
            .call_stream(request(vec![]))
            .await
            .expect("stream ok");
        let (_content, _end, usage) =
            yi_agent_core::provider::accumulate_stream(stream, |_| {}, None)
                .await
                .expect("accumulate ok");
        let usage = usage.unwrap_or_else(|| panic!("{kind:?}: usage must be reported"));
        assert_eq!(usage.input_tokens, 100000, "{kind:?}: input must survive");
        assert_eq!(usage.output_tokens, 42, "{kind:?}: output must survive");
    }
}

/// 错误码分类：401 → Auth，429 → RateLimited，499/500 → Server。
#[tokio::test]
async fn contract_error_status_mapping() {
    let cases = [
        (401u16, "auth"),
        (429, "rate"),
        (499, "server"),
        (500, "server"),
    ];
    for kind in KINDS {
        for (status, label) in cases {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path(request_path(kind)))
                .respond_with(ResponseTemplate::new(status).set_body_string("nope"))
                .mount(&server)
                .await;
            let err = provider(kind, &server.uri())
                .call(request(vec![]))
                .await
                .expect_err("must fail");
            // `matches!` 而不是 `match`：三个分支只产出布尔值，写成 match 会触发
            // clippy 的 `match_like_matches_macro`，而它正是 CI 的 `-D warnings` 门禁。
            let ok = matches!(
                (label, &err),
                ("auth", ProviderError::Auth(_))
                    | ("rate", ProviderError::RateLimited)
                    | ("server", ProviderError::Server(_))
            );
            assert!(ok, "{kind:?} {status}: unexpected {err:?}");
        }
    }
}

/// 跨层验收：真实 Provider + 真实 Agent 循环，wiremock 先返回一条带流内瞬时
/// 故障的 SSE，再返回一条干净收尾的 SSE。
///
/// 断言的是分层契约，而不是 offer 文案：
/// - 失败被分类为可重试并公告一次 `ProviderRetry`；
/// - 最终成功结束（`Done::EndTurn`），没有 `Interrupted`/`Error`；
/// - 重试确实重发了同一请求（服务端收到 2 次），用户消息没有重复；
/// - 失败的 partial（"stale"）不进入会话，只有重试成功的文本留下。
#[tokio::test]
async fn contract_agent_retries_a_stream_failure_then_completes() {
    use wiremock::Request;
    use yi_agent_core::agent::AgentConfig;
    use yi_agent_core::{Agent, AgentEvent, DoneReason, RetryCause, ToolRegistry};

    for channel in CHANNELS {
        let script = retry_script(channel);
        let server = MockServer::start().await;
        let failures: Arc<std::sync::atomic::AtomicUsize> =
            Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&failures);
        Mock::given(method("POST"))
            .and(path(script.path))
            .respond_with(move |_req: &Request| {
                let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let body = if n == 0 {
                    script.failure_body
                } else {
                    script.success_body
                };
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body)
            })
            .mount(&server)
            .await;

        let agent_config = AgentConfig {
            model: "test-model".into(),
            // No idle timeout and a tight backoff: the failure is classified,
            // not stalled, and the test must not wait seconds.
            think_idle_timeout: None,
            think_stall_backoff_base: Duration::from_millis(10),
            ..Default::default()
        };
        let mut agent = Agent::new(
            retry_provider(channel, &server.uri()),
            Arc::new(ToolRegistry::new()),
            agent_config,
        );
        let events = collect_agent_events(agent.run("go".into()).await.unwrap()).await;

        let causes: Vec<RetryCause> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ProviderRetry { cause, .. } => Some(*cause),
                _ => None,
            })
            .collect();
        assert_eq!(
            causes,
            vec![RetryCause::ServerError],
            "{channel:?}: a stream-level 5xx must be retried: {events:?}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Done {
                    reason: DoneReason::EndTurn
                })
            ),
            "{channel:?}: the retried turn must finish cleanly: {events:?}"
        );
        assert!(
            !events.iter().any(|event| matches!(
                event,
                AgentEvent::Done {
                    reason: DoneReason::Interrupted { .. }
                } | AgentEvent::Error(_)
            )),
            "{channel:?}: a transient stream failure must not surface as terminal: {events:?}"
        );

        // The failure really came from the wire (not a request rejection).
        assert_eq!(
            failures.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "{channel:?}: the client must resend the request once"
        );

        let session = &agent.session();
        let rendered = format!("{:?}", session.messages());
        assert!(
            !rendered.contains("stale"),
            "{channel:?}: the failed partial must not be committed: {rendered}"
        );
        let assistants: Vec<String> = session
            .messages()
            .iter()
            .filter(|message| message.role == yi_agent_core::Role::Assistant)
            .flat_map(|message| message.content.iter())
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            assistants,
            vec!["fresh".to_string()],
            "{channel:?}: only the retried answer is kept: {rendered}"
        );
        assert_eq!(
            session
                .messages()
                .iter()
                .filter(|message| message.role == yi_agent_core::Role::User)
                .count(),
            1,
            "{channel:?}: the user message must be recorded exactly once"
        );
    }
}

/// 跨层验收（HTTP 499）：服务端首次返回 HTTP 499，第二次返回正常 SSE。
/// 三个通道（Anthropic / OpenAI Chat / OpenAI Responses）都必须触发一次
/// `RetryCause::ServerError` 重试并最终正常收尾。
#[tokio::test]
async fn contract_agent_retries_http_499_then_completes() {
    use wiremock::Request;
    use yi_agent_core::agent::AgentConfig;
    use yi_agent_core::{Agent, AgentEvent, DoneReason, RetryCause, ToolRegistry};

    for channel in CHANNELS {
        let script = retry_script(channel);
        let server = MockServer::start().await;
        let attempts: Arc<std::sync::atomic::AtomicUsize> =
            Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        Mock::given(method("POST"))
            .and(path(script.path))
            .respond_with(move |_req: &Request| {
                let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    ResponseTemplate::new(499).set_body_string("client closed request")
                } else {
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "text/event-stream")
                        .set_body_string(script.success_body)
                }
            })
            .mount(&server)
            .await;

        let agent_config = AgentConfig {
            model: "test-model".into(),
            think_idle_timeout: None,
            think_stall_backoff_base: Duration::from_millis(10),
            ..Default::default()
        };
        let mut agent = Agent::new(
            retry_provider(channel, &server.uri()),
            Arc::new(ToolRegistry::new()),
            agent_config,
        );
        let events = collect_agent_events(agent.run("go".into()).await.unwrap()).await;

        let causes: Vec<RetryCause> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ProviderRetry { cause, .. } => Some(*cause),
                _ => None,
            })
            .collect();
        assert_eq!(
            causes,
            vec![RetryCause::ServerError],
            "{channel:?}: HTTP 499 must be retried as ServerError: {events:?}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Done {
                    reason: DoneReason::EndTurn
                })
            ),
            "{channel:?}: the retried turn must finish cleanly: {events:?}"
        );
        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "{channel:?}: the client must resend the request once after HTTP 499"
        );
    }
}

/// 跨层验收（确定性错误）：一条 HTTP 200 的 SSE 内 `invalid_request_error` 帧
/// 不重试——一次调用即终止，不消耗退避预算。这条与上一条互为约束：只有瞬时故障
/// 才重发。（这是**流内确定性无效请求**，不是 HTTP 400 的请求前拒绝。）
#[tokio::test]
async fn contract_agent_does_not_retry_a_deterministic_stream_error() {
    use wiremock::Request;
    use yi_agent_core::agent::{AgentConfig, AgentError};
    use yi_agent_core::{Agent, AgentEvent, ProviderError, ToolRegistry};

    for channel in CHANNELS {
        let script = retry_script(channel);
        // A deterministic protocol error frame, same path and envelope as the
        // transient case but a non-retryable code.
        let failure_body = match channel {
            Channel::Anthropic => {
                "event: error\n\
                 data: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"bad param\"}}\n\n"
            }
            Channel::OpenaiChat => {
                "data: {\"error\":{\"message\":\"bad param\",\"type\":\"invalid_request_error\",\"code\":\"invalid_request_error\"}}\n\n"
            }
            Channel::OpenaiResponses => {
                "event: response.failed\n\
                 data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"invalid_request_error\",\"message\":\"bad param\"}}}\n\n"
            }
        };
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(script.path))
            .respond_with(move |_req: &Request| {
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(failure_body)
            })
            .mount(&server)
            .await;

        let agent_config = AgentConfig {
            model: "test-model".into(),
            think_idle_timeout: None,
            think_stall_backoff_base: Duration::from_millis(10),
            ..Default::default()
        };
        let mut agent = Agent::new(
            retry_provider(channel, &server.uri()),
            Arc::new(ToolRegistry::new()),
            agent_config,
        );
        let events = collect_agent_events(agent.run("go".into()).await.unwrap()).await;

        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AgentEvent::ProviderRetry { .. })),
            "{channel:?}: a deterministic error must never be retried: {events:?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                AgentEvent::Error(AgentError::Provider(ProviderError::InvalidRequest(_)))
            )),
            "{channel:?}: the classified error must surface: {events:?}"
        );
        let requests = server
            .received_requests()
            .await
            .expect("request recording is enabled by default");
        assert_eq!(
            requests.len(),
            1,
            "{channel:?}: a deterministic failure gets exactly one attempt"
        );
    }
}
