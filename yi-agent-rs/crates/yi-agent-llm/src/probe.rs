//! 裸 HTTP 的 reasoning effort 探测。
//!
//! **刻意不复用 `Provider::call_stream`**：那条路径在 effort 被网关拒绝时会
//! 剥离字段重投并返回成功，在 `/responses` 缺失时会回退 chat 并返回成功。用
//! 它探测只会得到「全部支持」的假象。这里只看状态码与错误体，不读流内容。

use std::time::Duration;

use yi_agent_core::{GenParams, Message, ProviderRequest, ToolSchema};

use crate::openai::channel::looks_like_missing_route;
use crate::openai::error::is_effort_rejection as openai_effort_rejection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeChannel {
    Chat,
    Responses,
    Anthropic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeVerdict {
    /// 2xx：该档可用。
    Supported,
    /// 400/422 且错误体点名 effort：该档被明确拒绝。
    Unsupported,
    /// 400/422 但没点名 effort：无法归因，按未知处理。
    Indeterminate(String),
    /// 鉴权/网络/服务端错误：整轮探测应中止。
    Fatal(String),
}

pub struct EffortProbeTarget<'a> {
    pub base_url: &'a str,
    pub api_key: &'a str,
    pub model: &'a str,
    pub channel: ProbeChannel,
}

/// 探测专用 dummy tool：真实 agent 请求永远带 tools，Luna/Sol 的 400 正是
/// 「tools + effort」组合触发，不带 tool 测出来的结论在真实对话里不成立。
pub fn probe_tools() -> Vec<ToolSchema> {
    vec![ToolSchema {
        name: "noop".into(),
        description: "noop".into(),
        input_schema: serde_json::json!({"type": "object", "properties": {}}),
    }]
}

fn probe_request(model: &str, effort: Option<&str>) -> ProviderRequest {
    ProviderRequest {
        model: model.to_string(),
        system: None,
        messages: vec![Message::user("ping")],
        tools: probe_tools(),
        params: GenParams {
            max_tokens: Some(64),
            reasoning_effort: effort.map(str::to_string),
            ..Default::default()
        },
        request_id: None,
    }
}

/// 发一次最小请求，只看状态码与错误体。`effort = None` 即基线（不带该字段）。
pub async fn probe_effort(
    target: &EffortProbeTarget<'_>,
    effort: Option<&str>,
    timeout: Duration,
) -> ProbeVerdict {
    let client = match reqwest::Client::builder().timeout(timeout).build() {
        Ok(c) => c,
        Err(e) => return ProbeVerdict::Fatal(format!("failed to build HTTP client: {e}")),
    };
    let request = probe_request(target.model, effort);
    let base = target.base_url.trim_end_matches('/');

    let (url, body): (String, serde_json::Value) = match target.channel {
        ProbeChannel::Chat => (
            format!("{base}/chat/completions"),
            serde_json::to_value(crate::openai::types::OpenaiRequest::from(request))
                .unwrap_or_default(),
        ),
        ProbeChannel::Responses => (
            format!("{base}/responses"),
            serde_json::to_value(crate::openai::responses::types::responses_request_from(
                request,
            ))
            .unwrap_or_default(),
        ),
        ProbeChannel::Anthropic => (
            format!("{base}/v1/messages"),
            serde_json::to_value(crate::anthropic::types::AnthropicRequest::from(request))
                .unwrap_or_default(),
        ),
    };

    let mut builder = client
        .post(url)
        .header("content-type", "application/json")
        .json(&body);
    builder = match target.channel {
        ProbeChannel::Chat | ProbeChannel::Responses => {
            crate::auth::openai_bearer(builder, target.api_key)
        }
        ProbeChannel::Anthropic => crate::auth::anthropic_headers(
            builder,
            target.api_key,
            crate::anthropic::client::DEFAULT_API_VERSION,
        ),
    };

    let resp = match builder.send().await {
        Ok(r) => r,
        Err(e) => return ProbeVerdict::Fatal(format!("network error: {e}")),
    };

    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        // 不读流：拿到 2xx 就丢弃连接，省 token。
        drop(resp);
        return ProbeVerdict::Supported;
    }
    let body = resp.text().await.unwrap_or_default();
    classify(target.channel, status, &body)
}

fn classify(channel: ProbeChannel, status: u16, body: &str) -> ProbeVerdict {
    if status == 400 || status == 422 {
        let effort_named = match channel {
            ProbeChannel::Chat | ProbeChannel::Responses => openai_effort_rejection(status, body),
            ProbeChannel::Anthropic => crate::anthropic::error::is_effort_rejection(status, body),
        };
        if effort_named {
            return ProbeVerdict::Unsupported;
        }
        return ProbeVerdict::Indeterminate(truncate(body, 160));
    }
    ProbeVerdict::Fatal(format!("HTTP {status}: {}", truncate(body, 160)))
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect::<String>() + "…"
}

/// 图片计数探测的目标。与 effort 探测分开：一次请求只问「这么多张行不行」。
pub struct ImageCountProbeTarget<'a> {
    pub base_url: &'a str,
    pub api_key: &'a str,
    pub model: &'a str,
    pub channel: ProbeChannel,
}

/// 单次图片计数探测的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageCountVerdict {
    /// 网关点名了确切上限（从错误体读出）。
    Limit(u32),
    /// 该张数被接受。
    Accepted,
    /// 该张数被拒，但错误体没给数字。
    Rejected,
    /// 鉴权/网络/服务端错误：本轮探测应中止。
    Fatal(String),
}

/// 8×8 的极小 PNG（内联 base64，96 字符）。只用于探测计数上限，模型不会真去
/// 读它。
///
/// 已用 python3 + zlib 生成并校验：8×8、8bit、RGB、filter 0。换图时必须确认
/// 它仍能被上游解码，否则会得到与张数无关的 400。
const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAD0lEQVR42mNowAEYhpYEAILzYAEllbNjAAAAAElFTkSuQmCC";

/// 从错误体里读「maximum allowed ... is N」。读不出返回 `None`。
///
/// 线上形态：`too many images: maximum allowed for model gemini-4-neon is 10, got 11`。
/// **不能取「marker 之后第一个数字」**：模型名本身就带数字（`gemini-4`），那样
/// 会读出 4。优先认紧跟 `is` 的那个数字；没有 `is` 才退化为窗口内最后一个数字。
pub fn parse_image_limit(body: &str) -> Option<u32> {
    let lower = body.to_ascii_lowercase();
    // 取最靠前的 marker 结尾位置：多个 marker 同时出现时，更早的那个才是真正的
    // 上限描述（后面的可能出现在 `got` 之后的补充说明里）。
    let marker_end = ["maximum allowed", "max allowed"]
        .iter()
        .filter_map(|m| lower.find(m).map(|i| i + m.len()))
        .min()?;
    let rest = &lower[marker_end..];
    // `got N` 是「实际发了多少」，不是上限，截掉。
    let window = rest.split("got").next().unwrap_or(rest);

    // 首选 `is N`：真实体里上限紧跟 is。
    if let Some(n) = window.split(" is ").nth(1).and_then(first_u32) {
        return Some(n);
    }
    // 兜底取窗口内最后一个数字（形如 `maximum allowed 5 images`、`allowed up to 20`）。
    // 取最后，是因为靠前的数字更可能是模型名编号。
    last_u32(window)
}

fn first_u32(text: &str) -> Option<u32> {
    let digits: String = text
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn last_u32(text: &str) -> Option<u32> {
    let mut found = None;
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            cur.push(c);
        } else if !cur.is_empty() {
            found = cur.parse().ok().or(found);
            cur.clear();
        }
    }
    if !cur.is_empty() {
        found = cur.parse().ok().or(found);
    }
    found
}

/// 各通道的图片部件形状不同，写错只会换回一个与张数无关的 400。
fn image_part(channel: ProbeChannel, b64: &str) -> serde_json::Value {
    match channel {
        ProbeChannel::Chat => serde_json::json!({
            "type": "image_url",
            "image_url": { "url": format!("data:image/png;base64,{b64}") }
        }),
        ProbeChannel::Responses => serde_json::json!({
            "type": "input_image",
            "image_url": format!("data:image/png;base64,{b64}")
        }),
        ProbeChannel::Anthropic => serde_json::json!({
            "type": "image",
            "source": { "type": "base64", "media_type": "image/png", "data": b64 }
        }),
    }
}

/// 发一次「带 `count` 张图」的最小请求，只看状态码与错误体。
///
/// 刻意不经 `Provider`：那条路径会为兼容而剥离/改写参数，用它探测只会得到
/// 「张数被接受」的假象。
pub async fn probe_image_count(
    target: &ImageCountProbeTarget<'_>,
    count: u32,
    timeout: Duration,
) -> ImageCountVerdict {
    let client = match reqwest::Client::builder().timeout(timeout).build() {
        Ok(c) => c,
        Err(e) => return ImageCountVerdict::Fatal(format!("failed to build HTTP client: {e}")),
    };
    let base = target.base_url.trim_end_matches('/');

    // 首部放一句文字：某些网关拒绝「纯图片、无文本」的消息形态。
    let mut parts: Vec<serde_json::Value> = Vec::with_capacity(count as usize + 1);
    let text_type = match target.channel {
        ProbeChannel::Chat | ProbeChannel::Anthropic => "text",
        ProbeChannel::Responses => "input_text",
    };
    parts.push(serde_json::json!({"type": text_type, "text": "count probe"}));
    for _ in 0..count {
        parts.push(image_part(target.channel, TINY_PNG_B64));
    }

    let noop_tool = match target.channel {
        ProbeChannel::Chat => serde_json::json!([{
            "type":"function",
            "function":{"name":"noop","description":"noop","parameters":{"type":"object","properties":{}}}
        }]),
        ProbeChannel::Responses => serde_json::json!([{
            "type":"function","name":"noop","description":"noop",
            "parameters":{"type":"object","properties":{}}
        }]),
        ProbeChannel::Anthropic => serde_json::json!([{
            "name":"noop","description":"noop","input_schema":{"type":"object","properties":{}}
        }]),
    };

    let (url, body): (String, serde_json::Value) = match target.channel {
        ProbeChannel::Chat => (
            format!("{base}/chat/completions"),
            serde_json::json!({
                "model": target.model,
                "messages": [{"role":"user","content": parts}],
                "tools": noop_tool,
                "max_tokens": 1,
                "stream": false,
            }),
        ),
        ProbeChannel::Responses => (
            format!("{base}/responses"),
            serde_json::json!({
                "model": target.model,
                "input": [{"role":"user","content": parts}],
                "tools": noop_tool,
                "max_output_tokens": 1,
                "stream": false,
            }),
        ),
        ProbeChannel::Anthropic => (
            format!("{base}/v1/messages"),
            serde_json::json!({
                "model": target.model,
                "messages": [{"role":"user","content": parts}],
                "tools": noop_tool,
                "max_tokens": 1,
            }),
        ),
    };

    let mut builder = client
        .post(url)
        .header("content-type", "application/json")
        .json(&body);
    builder = match target.channel {
        ProbeChannel::Chat | ProbeChannel::Responses => {
            crate::auth::openai_bearer(builder, target.api_key)
        }
        ProbeChannel::Anthropic => crate::auth::anthropic_headers(
            builder,
            target.api_key,
            crate::anthropic::client::DEFAULT_API_VERSION,
        ),
    };

    let resp = match builder.send().await {
        Ok(r) => r,
        Err(e) => return ImageCountVerdict::Fatal(format!("network error: {e}")),
    };
    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        // 不读流：拿到 2xx 就丢弃连接，省 token。
        drop(resp);
        return ImageCountVerdict::Accepted;
    }
    let text = resp.text().await.unwrap_or_default();
    if status == 400 || status == 422 {
        if let Some(limit) = parse_image_limit(&text) {
            return ImageCountVerdict::Limit(limit);
        }
        return ImageCountVerdict::Rejected;
    }
    ImageCountVerdict::Fatal(format!("HTTP {status}: {}", truncate(&text, 160)))
}

/// 探测张数上限时依次尝试的张数（封顶 64）。
///
/// 64 是用户确认的探测上限：再往上加码对真实场景没有收益，只会多花请求。
/// 这是**探测阶梯**，不是任何模型的上限——具体上限一律以上游原话为准。
pub const IMAGE_PROBE_STEPS: [u32; 5] = [4, 8, 16, 32, 64];

/// 图片计数探测的最终结论。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageLimitProbeOutcome {
    /// 探测得出的上限；`None` = 没得出结论（见 `error`）。
    pub max_images: Option<u32>,
    /// 非空 = 本轮未能完成（鉴权/网络/预算耗尽/无法归因）。
    pub error: Option<String>,
}

impl ImageLimitProbeOutcome {
    /// 预算耗尽时的结论：已通过的档位仍是有价值的保守下界，别丢。
    fn out_of_budget(last_ok: Option<u32>) -> Self {
        Self {
            max_images: last_ok,
            // 已经拿到保守下界时，这不算失败——调用方照着保守值用即可。
            error: last_ok.is_none().then(|| "探测总预算耗尽".to_string()),
        }
    }
}

/// 阶梯探测 + 二分收敛「最后一个通过的值」。
///
/// 优先级：网关点名上限 > 二分 > 全通过封顶 64。
///
/// `timeout` 是单请求超时，`total_budget` 是整轮（阶梯 + 二分）的墙钟预算：
/// 超预算即停手，并保留已通过的档位作为保守下界——少放几张图是安全的，
/// 误判成「支持」才会 400。
pub async fn probe_image_limit(
    target: &ImageCountProbeTarget<'_>,
    timeout: Duration,
    total_budget: Duration,
) -> ImageLimitProbeOutcome {
    let started = std::time::Instant::now();
    let exhausted = |started: std::time::Instant| started.elapsed() >= total_budget;

    let mut last_ok: Option<u32> = None;
    let mut first_reject: Option<u32> = None;

    for count in IMAGE_PROBE_STEPS {
        if exhausted(started) {
            return ImageLimitProbeOutcome::out_of_budget(last_ok);
        }
        match probe_image_count(target, count, timeout).await {
            // 上游点名了上限：这是最权威的结论，立刻采信。
            ImageCountVerdict::Limit(n) => {
                return ImageLimitProbeOutcome {
                    max_images: Some(n),
                    error: None,
                };
            }
            ImageCountVerdict::Accepted => last_ok = Some(count),
            ImageCountVerdict::Rejected => {
                first_reject = Some(count);
                break;
            }
            ImageCountVerdict::Fatal(e) => {
                return ImageLimitProbeOutcome {
                    max_images: None,
                    error: Some(e),
                };
            }
        }
    }

    let Some(reject) = first_reject else {
        // 全部档位都通过：记 64 作为「已确认的下界」。真实上限可能更高，但
        // 保守值是正确的（少放图 ≠ 误拒），不必再往上加码浪费请求。
        return ImageLimitProbeOutcome {
            max_images: IMAGE_PROBE_STEPS.last().copied(),
            error: None,
        };
    };

    // 最小档位就被拒：先试 1 张作基线。连 1 张都被拒，说明拒绝与张数无关
    // （如图片不被该模型支持），此时绝不能编造一个上限。
    let mut low = last_ok.unwrap_or(0);
    let mut high = reject;
    if low == 0 {
        if exhausted(started) {
            return ImageLimitProbeOutcome::out_of_budget(None);
        }
        match probe_image_count(target, 1, timeout).await {
            ImageCountVerdict::Limit(n) => {
                return ImageLimitProbeOutcome {
                    max_images: Some(n),
                    error: None,
                };
            }
            ImageCountVerdict::Accepted => low = 1,
            ImageCountVerdict::Rejected => {
                return ImageLimitProbeOutcome {
                    max_images: None,
                    error: Some("1 张图片的请求也被拒绝，无法归因".into()),
                };
            }
            ImageCountVerdict::Fatal(e) => {
                return ImageLimitProbeOutcome {
                    max_images: None,
                    error: Some(e),
                };
            }
        }
    }

    // 不变式：low 已知通过（≥1），high 已知被拒，收敛到最后一个通过值。
    while high - low > 1 {
        if exhausted(started) {
            return ImageLimitProbeOutcome::out_of_budget(Some(low));
        }
        let mid = low + (high - low) / 2;
        match probe_image_count(target, mid, timeout).await {
            ImageCountVerdict::Limit(n) => {
                return ImageLimitProbeOutcome {
                    max_images: Some(n),
                    error: None,
                };
            }
            ImageCountVerdict::Accepted => low = mid,
            ImageCountVerdict::Rejected => high = mid,
            ImageCountVerdict::Fatal(e) => {
                return ImageLimitProbeOutcome {
                    max_images: None,
                    error: Some(e),
                };
            }
        }
    }

    ImageLimitProbeOutcome {
        max_images: Some(low),
        error: None,
    }
}

/// `auto` 的通道判定：只发一次 `/responses`，按「404/405 且 body 为空」
/// 判定网关无该路由。判不出来（鉴权/网络）时返回可读原因。
pub async fn detect_openai_channel(
    base_url: &str,
    api_key: &str,
    model: &str,
    timeout: Duration,
) -> Result<ProbeChannel, String> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;
    let base = base_url.trim_end_matches('/');
    let body = serde_json::to_value(crate::openai::responses::types::responses_request_from(
        probe_request(model, None),
    ))
    .unwrap_or_default();
    let resp = crate::auth::openai_bearer(client.post(format!("{base}/responses")), api_key)
        .header("content-type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("network error: {e}"))?;
    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        drop(resp);
        return Ok(ProbeChannel::Responses);
    }
    let text = resp.text().await.unwrap_or_default();
    if looks_like_missing_route(status, &text) {
        return Ok(ProbeChannel::Chat);
    }
    Err(format!("HTTP {status}: {}", truncate(&text, 160)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn target<'a>(base: &'a str, channel: ProbeChannel) -> EffortProbeTarget<'a> {
        EffortProbeTarget {
            base_url: base,
            api_key: "sk-test",
            model: "m",
            channel,
        }
    }

    #[tokio::test]
    async fn a_2xx_means_supported_and_the_request_carries_a_tool() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"reasoning_effort\":\"high\""))
            .and(body_string_contains("\"noop\""))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;
        let v = probe_effort(
            &target(&server.uri(), ProbeChannel::Chat),
            Some("high"),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(v, ProbeVerdict::Supported);
    }

    #[tokio::test]
    async fn an_effort_naming_400_means_unsupported() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(400).set_body_string(
                r#"{"error":{"message":"Unsupported value","param":"reasoning_effort"}}"#,
            ))
            .mount(&server)
            .await;
        let v = probe_effort(
            &target(&server.uri(), ProbeChannel::Chat),
            Some("minimal"),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(v, ProbeVerdict::Unsupported);
    }

    #[tokio::test]
    async fn a_400_not_naming_effort_is_indeterminate() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_string(r#"{"error":{"message":"tools[0].parameters is invalid"}}"#),
            )
            .mount(&server)
            .await;
        let v = probe_effort(
            &target(&server.uri(), ProbeChannel::Chat),
            Some("high"),
            Duration::from_secs(5),
        )
        .await;
        assert!(matches!(v, ProbeVerdict::Indeterminate(_)));
    }

    #[tokio::test]
    async fn a_401_is_fatal() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_string("nope"))
            .mount(&server)
            .await;
        let v = probe_effort(
            &target(&server.uri(), ProbeChannel::Chat),
            Some("high"),
            Duration::from_secs(5),
        )
        .await;
        assert!(matches!(v, ProbeVerdict::Fatal(_)));
    }

    #[tokio::test]
    async fn a_timeout_is_fatal() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
            .mount(&server)
            .await;
        let v = probe_effort(
            &target(&server.uri(), ProbeChannel::Chat),
            Some("high"),
            Duration::from_millis(100),
        )
        .await;
        assert!(matches!(v, ProbeVerdict::Fatal(_)));
    }

    #[tokio::test]
    async fn responses_channel_posts_to_the_responses_path() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/responses"))
            .and(body_string_contains("\"effort\":\"low\""))
            .respond_with(ResponseTemplate::new(200).set_body_string("event: done\n\n"))
            .mount(&server)
            .await;
        let v = probe_effort(
            &target(&server.uri(), ProbeChannel::Responses),
            Some("low"),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(v, ProbeVerdict::Supported);
    }

    #[tokio::test]
    async fn anthropic_channel_posts_to_v1_messages() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(body_string_contains("\"effort\":\"medium\""))
            .respond_with(ResponseTemplate::new(200).set_body_string("event: done\n\n"))
            .mount(&server)
            .await;
        let v = probe_effort(
            &target(&server.uri(), ProbeChannel::Anthropic),
            Some("medium"),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(v, ProbeVerdict::Supported);
    }

    /// 判别性回归：走 `Provider::call_stream` 会把「档位被拒」掩盖成成功
    /// （它剥离字段重投），因此探测**必须**走裸 HTTP。这条测试钉住这个事实：
    /// 同一个 mock 下，provider 返回 Ok，而 probe 判 Unsupported。
    #[tokio::test]
    async fn the_provider_path_would_hide_an_effort_rejection_but_the_probe_does_not() {
        use yi_agent_core::{GenParams, Message, Provider, ProviderRequest};

        let server = MockServer::start().await;
        // 带 effort 的请求被拒；不带 effort 的重投成功。
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"reasoning_effort\""))
            .respond_with(ResponseTemplate::new(400).set_body_string(
                r#"{"error":{"message":"Unsupported value","param":"reasoning_effort"}}"#,
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;

        let provider =
            crate::openai::client::OpenaiProvider::new(crate::openai::client::OpenaiProviderOpts {
                base_url: Some(server.uri()),
                api_key: Some("sk-test".into()),
                api_style: Some("chat".into()),
                ..Default::default()
            })
            .unwrap();
        let ok = provider
            .call_stream(ProviderRequest {
                model: "m".into(),
                system: None,
                messages: vec![Message::user("ping")],
                tools: probe_tools(),
                params: GenParams {
                    max_tokens: Some(64),
                    reasoning_effort: Some("high".into()),
                    ..Default::default()
                },
                request_id: None,
            })
            .await;
        assert!(
            ok.is_ok(),
            "the provider strips and retries, hiding the rejection"
        );

        let verdict = probe_effort(
            &target(&server.uri(), ProbeChannel::Chat),
            Some("high"),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(verdict, ProbeVerdict::Unsupported);
    }

    #[tokio::test]
    async fn auto_detection_reads_a_missing_responses_route_as_chat_only() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/responses"))
            .respond_with(ResponseTemplate::new(404).set_body_string(""))
            .mount(&server)
            .await;
        let ch = detect_openai_channel(&server.uri(), "sk-test", "m", Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(ch, ProbeChannel::Chat);
    }

    #[tokio::test]
    async fn auto_detection_reads_a_live_responses_route_as_responses() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/responses"))
            .respond_with(ResponseTemplate::new(200).set_body_string("event: done\n\n"))
            .mount(&server)
            .await;
        let ch = detect_openai_channel(&server.uri(), "sk-test", "m", Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(ch, ProbeChannel::Responses);
    }

    fn image_target<'a>(base: &'a str, channel: ProbeChannel) -> ImageCountProbeTarget<'a> {
        ImageCountProbeTarget {
            base_url: base,
            api_key: "sk-test",
            model: "m",
            channel,
        }
    }

    /// 请求体里实际塞了几张图。数 base64 前缀，而不是数字段名：
    /// chat 通道的 `image_url` 每张图出现两次（type 与 key），数它会得到 2N。
    async fn images_in_first_request(server: &MockServer) -> usize {
        let requests = server.received_requests().await.unwrap();
        let body = String::from_utf8(requests[0].body.clone()).unwrap();
        let needle = &TINY_PNG_B64[..24];
        body.matches(needle).count()
    }

    /// 线上真实错误体：上限是 10，而模型名 `gemini-4-neon` 里也有数字 4。
    /// 「取 maximum allowed 之后第一个数字」会把 4 当上限——这条钉住它不是这样。
    /// 没有 `is N` 时兜底取窗口内最后一个数字（前面的数字更可能是模型名编号）；
    /// 完全没有数字则不给上限。
    #[test]
    fn parse_image_limit_reads_named_and_trailing_numbers() {
        let cases = [
            (
                "named limit wins over the model-name digit",
                r#"{"error":{"message":"too many images: maximum allowed for model gemini-4-neon is 10, got 11","type":"upstream_error","code":"invalid_request_body"}}"#,
                Some(10),
            ),
            (
                "no `is N` falls back to the last number",
                "maximum allowed 5 images per request",
                Some(5),
            ),
            (
                "no number yields no limit",
                r#"{"error":{"message":"too many images in request","type":"upstream_error","code":"invalid_request_body"}}"#,
                None,
            ),
        ];
        for (label, body, expected) in cases {
            assert_eq!(parse_image_limit(body), expected, "{label}: body {body}");
        }
    }

    #[tokio::test]
    async fn an_image_2xx_means_accepted_and_the_request_carries_n_images() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;
        let v = probe_image_count(
            &image_target(&server.uri(), ProbeChannel::Chat),
            3,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(v, ImageCountVerdict::Accepted);
        assert_eq!(
            images_in_first_request(&server).await,
            3,
            "the request must carry exactly the probed number of images"
        );
    }

    #[tokio::test]
    async fn an_image_400_naming_the_limit_returns_it() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(400).set_body_string(
                r#"{"error":{"message":"too many images: maximum allowed for model m is 2, got 3","type":"upstream_error","code":"invalid_request_body"}}"#,
            ))
            .mount(&server)
            .await;
        let v = probe_image_count(
            &image_target(&server.uri(), ProbeChannel::Chat),
            3,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(v, ImageCountVerdict::Limit(2));
    }

    /// 422 也是「张数被拒」的常见形态（部分网关用它而不是 400）。
    #[tokio::test]
    async fn an_image_422_naming_the_limit_returns_it() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(422).set_body_string(
                r#"{"error":{"message":"maximum allowed for model m is 4","code":"invalid_request_body"}}"#,
            ))
            .mount(&server)
            .await;
        let v = probe_image_count(
            &image_target(&server.uri(), ProbeChannel::Chat),
            8,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(v, ImageCountVerdict::Limit(4));
    }

    #[tokio::test]
    async fn an_image_400_without_a_number_is_rejected_not_fatal() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_string(r#"{"error":{"message":"too many images in request"}}"#),
            )
            .mount(&server)
            .await;
        let v = probe_image_count(
            &image_target(&server.uri(), ProbeChannel::Chat),
            3,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(v, ImageCountVerdict::Rejected);
    }

    #[tokio::test]
    async fn an_image_probe_401_is_fatal() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_string(r#"{"error":"bad key"}"#))
            .mount(&server)
            .await;
        let v = probe_image_count(
            &image_target(&server.uri(), ProbeChannel::Chat),
            3,
            Duration::from_secs(5),
        )
        .await;
        assert!(matches!(v, ImageCountVerdict::Fatal(_)));
    }

    /// `/responses` 与 `/v1/messages` 的图片部件形状完全不同；形状写错只会换回
    /// 一个与张数无关的 400，被误读成「这个张数不被接受」，从而把上限探低。
    #[tokio::test]
    async fn every_channel_posts_to_its_own_path_with_n_images() {
        for (channel, expected_path) in [
            (ProbeChannel::Responses, "/responses"),
            (ProbeChannel::Anthropic, "/v1/messages"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path(expected_path))
                .respond_with(ResponseTemplate::new(200).set_body_string("event: done\n\n"))
                .mount(&server)
                .await;
            let v = probe_image_count(
                &image_target(&server.uri(), channel),
                3,
                Duration::from_secs(5),
            )
            .await;
            assert_eq!(v, ImageCountVerdict::Accepted, "channel {channel:?}");
            assert_eq!(
                images_in_first_request(&server).await,
                3,
                "channel {channel:?} must carry exactly 3 images"
            );
        }
    }

    // ---- 阶梯探测（probe_image_limit） ----

    /// 网关在第一个档位就点名上限：采信它，且不再往上加码。
    /// `expect(1)` 是这条测试的重点：多问一次就是浪费一轮往返。
    #[tokio::test]
    async fn a_named_limit_on_the_first_step_stops_immediately() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(400).set_body_string(
                r#"{"error":{"message":"too many images: maximum allowed for model m is 2, got 4"}}"#,
            ))
            .expect(1)
            .mount(&server)
            .await;
        let out = probe_image_limit(
            &image_target(&server.uri(), ProbeChannel::Chat),
            Duration::from_secs(5),
            Duration::from_secs(30),
        )
        .await;
        assert_eq!(out.max_images, Some(2));
        assert_eq!(out.error, None);
    }

    /// 全部档位都被接受：记 64 作为「探测下界」，而不是继续无限加码。
    #[tokio::test]
    async fn all_steps_accepted_caps_at_64() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;
        let out = probe_image_limit(
            &image_target(&server.uri(), ProbeChannel::Chat),
            Duration::from_secs(5),
            Duration::from_secs(30),
        )
        .await;
        assert_eq!(out.max_images, Some(64));
        assert_eq!(out.error, None);
    }

    /// 鉴权失败这类「与张数无关」的错误必须中止整轮，不能记成上限。
    #[tokio::test]
    async fn a_fatal_stops_with_an_error_and_no_limit() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_string(r#"{"error":"bad key"}"#))
            .mount(&server)
            .await;
        let out = probe_image_limit(
            &image_target(&server.uri(), ProbeChannel::Chat),
            Duration::from_secs(5),
            Duration::from_secs(30),
        )
        .await;
        assert_eq!(out.max_images, None);
        assert!(
            out.error.is_some(),
            "a fatal probe must be recorded as an error"
        );
    }

    /// 被拒但错误体不给数字：二分收敛到「最后一个通过的值」，且请求次数有界。
    #[tokio::test]
    async fn a_reject_without_a_number_bisects_to_the_last_accepted() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let server = MockServer::start().await;
        let counter = hits.clone();
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(move |req: &wiremock::Request| {
                counter.fetch_add(1, Ordering::SeqCst);
                let body = String::from_utf8_lossy(&req.body);
                let n = body.matches(&TINY_PNG_B64[..24]).count();
                if n <= 3 {
                    ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n")
                } else {
                    ResponseTemplate::new(400)
                        .set_body_string(r#"{"error":{"message":"too many images in request"}}"#)
                }
            })
            .mount(&server)
            .await;
        let out = probe_image_limit(
            &image_target(&server.uri(), ProbeChannel::Chat),
            Duration::from_secs(5),
            Duration::from_secs(30),
        )
        .await;
        assert_eq!(out.max_images, Some(3));
        let n = hits.load(Ordering::SeqCst);
        assert!(n <= 10, "bisecting must stay bounded, got {n} requests");
    }

    /// 连 1 张都被拒：与张数无关的拒绝，记无法归因，**不能**编造一个上限。
    #[tokio::test]
    async fn a_reject_at_the_very_first_image_is_unattributable() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(400).set_body_string(
                r#"{"error":{"message":"images are not supported for this model"}}"#,
            ))
            .mount(&server)
            .await;
        let out = probe_image_limit(
            &image_target(&server.uri(), ProbeChannel::Chat),
            Duration::from_secs(5),
            Duration::from_secs(30),
        )
        .await;
        assert_eq!(out.max_images, None);
        assert!(out.error.is_some());
    }

    /// 总预算耗尽时立停：既不能继续发请求，也不能把「还没试完」当成上限。
    #[tokio::test]
    async fn an_exhausted_budget_stops_without_fabricating_a_limit() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;
        let out = probe_image_limit(
            &image_target(&server.uri(), ProbeChannel::Chat),
            Duration::from_secs(5),
            Duration::ZERO,
        )
        .await;
        assert_eq!(
            out.max_images, None,
            "an exhausted budget must not fabricate the 64 ceiling"
        );
        assert!(
            out.error.is_some(),
            "an exhausted budget must say why it stopped"
        );
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "an already-exhausted budget must not spend a single request"
        );
    }

    /// 预算在阶梯中途耗尽：保留已通过的值，别把它丢掉。
    ///
    /// 用服务端固定延迟制造「确定性的预算耗尽」：第一次请求耗时 300ms，而总预算
    /// 只有 100ms，因此跑完第一步（4 张通过）后就必然停手——不依赖机器快慢。
    #[tokio::test]
    async fn a_budget_that_runs_out_midway_keeps_the_last_accepted() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(300))
                    .set_body_string("data: [DONE]\n\n"),
            )
            .mount(&server)
            .await;
        let out = probe_image_limit(
            &image_target(&server.uri(), ProbeChannel::Chat),
            Duration::from_secs(5),
            Duration::from_millis(100),
        )
        .await;
        assert_eq!(
            out.max_images,
            Some(4),
            "the only accepted step (4) must be kept as a conservative lower bound"
        );
        let requests = server.received_requests().await.unwrap().len();
        assert_eq!(
            requests, 1,
            "an exhausted budget must stop the ladder, got {requests} requests"
        );
    }
}
