//! effort 能力探测的编排：基线 + 7 档串行、预算控制、结果封装。
//!
//! 只负责「问一轮、收一份结果」；落盘与防覆盖由调用方（app-server）按条目
//! 指纹决定。

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use yi_agent_llm::probe::{
    self, EffortProbeTarget, ImageCountProbeTarget, ProbeChannel, ProbeVerdict,
};

use crate::models::{ChannelCapability, ModelLimits, ModelProvider, REASONING_TIERS};

/// 单个探测请求的超时。
pub const PROBE_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// 整轮探测（基线 + 7 档）的总预算。
pub const PROBE_TOTAL_BUDGET: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct ProbeOutcome {
    /// `"chat"` / `"responses"` / `"anthropic"`。
    pub channel: String,
    pub capability: ChannelCapability,
    /// 单请求图片张数上限的探测结论。
    ///
    /// `None` = 本轮没能问（通道判定失败、或基线就被拒）——那时连「跟谁说话」
    /// 都没确定，写任何上限都是编造。与 `capability` 是两份独立结论：任一方
    /// 失败不影响另一方。
    pub limits: Option<ModelLimits>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn channel_key(channel: ProbeChannel) -> &'static str {
    match channel {
        ProbeChannel::Chat => "chat",
        ProbeChannel::Responses => "responses",
        ProbeChannel::Anthropic => "anthropic",
    }
}

fn failed(channel: ProbeChannel, error: String) -> ProbeOutcome {
    ProbeOutcome {
        channel: channel_key(channel).to_string(),
        capability: ChannelCapability {
            supported: Vec::new(),
            probed_at: now_secs(),
            error: Some(error),
        },
        // 连基线都没过：没有任何关于图片容量的信息可写。
        limits: None,
    }
}

/// 对一条模型条目跑一轮探测。
///
/// `api_style` 只对 `openai` 有意义：`chat` / `responses` 直接定通道，`None`
/// （= auto）先判定网关通道再只测那一条。
pub async fn probe_entry(
    provider: ModelProvider,
    api_url: &str,
    api_key: &str,
    model: &str,
    api_style: Option<&str>,
) -> ProbeOutcome {
    let channel = match provider {
        ModelProvider::Anthropic => ProbeChannel::Anthropic,
        // ChatGPT 订阅只提供 Responses 通道，探测直接落在 responses 上。
        ModelProvider::OpenaiChatgpt => ProbeChannel::Responses,
        ModelProvider::Openai => match api_style {
            Some("chat") => ProbeChannel::Chat,
            Some("responses") => ProbeChannel::Responses,
            _ => match probe::detect_openai_channel(api_url, api_key, model, PROBE_REQUEST_TIMEOUT)
                .await
            {
                Ok(ch) => ch,
                // 判不出通道时记在 chat 槽位上：它是 `auto` 的默认落点，
                // UI 读到 `error` 只会显示「未探测」，不会误报支持集合。
                Err(error) => return failed(ProbeChannel::Chat, error),
            },
        },
    };

    let started = Instant::now();
    let target = EffortProbeTarget {
        base_url: api_url,
        api_key,
        model,
        channel,
    };

    // 基线：不带 effort。它把「鉴权/模型不存在/网络」与「档位不支持」分开，
    // 否则 401 会被记成「7 档都不支持」。
    match probe::probe_effort(&target, None, PROBE_REQUEST_TIMEOUT).await {
        ProbeVerdict::Supported => {}
        ProbeVerdict::Unsupported | ProbeVerdict::Indeterminate(_) => {
            return failed(channel, "baseline request was rejected".to_string());
        }
        ProbeVerdict::Fatal(error) => return failed(channel, error),
    }

    let mut supported: Vec<String> = Vec::new();
    let mut fatal: Option<String> = None;
    for tier in REASONING_TIERS {
        if started.elapsed() >= PROBE_TOTAL_BUDGET {
            // 预算耗尽：保留已得结果，剩余档位按未知处理（不算不支持）。
            break;
        }
        match probe::probe_effort(&target, Some(tier), PROBE_REQUEST_TIMEOUT).await {
            ProbeVerdict::Supported => supported.push(tier.to_string()),
            ProbeVerdict::Unsupported => {}
            // 无法归因：不写进 supported，也不中止其余档位。
            ProbeVerdict::Indeterminate(_) => {}
            ProbeVerdict::Fatal(error) => {
                fatal = Some(error);
                break;
            }
        }
    }

    // effort 结论已定，再探图片张数上限。两份结论互相独立：上面即便记了
    // `fatal`，这里照跑——「不支持某个 effort 档位」与「一次能放几张图」是
    // 两件毫不相干的事，用一个失败去否定另一个只会白丢信息。
    //
    // 预算在 `probe_image_limit` 内部自己记账（阶梯 + 二分共享同一个
    // `PROBE_TOTAL_BUDGET`），这里不重复扣减：它返回时要么已有结论，要么
    // 明确说明为何没有。
    let limits = {
        let target = ImageCountProbeTarget {
            base_url: api_url,
            api_key,
            model,
            channel,
        };
        let outcome =
            probe::probe_image_limit(&target, PROBE_REQUEST_TIMEOUT, PROBE_TOTAL_BUDGET).await;
        Some(ModelLimits {
            max_images: outcome.max_images,
            probed_at: now_secs(),
            error: outcome.error,
        })
    };

    ProbeOutcome {
        channel: channel_key(channel).to_string(),
        capability: ChannelCapability {
            supported,
            probed_at: now_secs(),
            error: fatal,
        },
        limits,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// 基线 + 指定档位的响应：命中 `reasoning_effort` 时按 `status` 回。
    async fn server_with(tiers: &[(&str, u16)]) -> MockServer {
        let server = MockServer::start().await;
        for (tier, status) in tiers {
            let body = if *status == 200 {
                "data: [DONE]\n\n".to_string()
            } else {
                r#"{"error":{"message":"Unsupported value","param":"reasoning_effort"}}"#
                    .to_string()
            };
            Mock::given(method("POST"))
                .and(path("/chat/completions"))
                .and(body_string_contains(format!(
                    "\"reasoning_effort\":\"{tier}\""
                )))
                .respond_with(ResponseTemplate::new(*status).set_body_string(body))
                .mount(&server)
                .await;
        }
        // 基线（不带 reasoning_effort）与未命中档位的兜底：都回 200。
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn only_the_accepted_tiers_are_recorded() {
        // 七档全部显式声明，才能断言精确列表（否则兜底 200 会把未声明的
        // 档位也算成支持，测试就失去判别力）。
        let server = server_with(&[
            ("none", 400),
            ("minimal", 400),
            ("low", 200),
            ("medium", 400),
            ("high", 200),
            ("xhigh", 400),
            ("max", 400),
        ])
        .await;
        let out = probe_entry(
            ModelProvider::Openai,
            &server.uri(),
            "sk-test",
            "m",
            Some("chat"),
        )
        .await;
        assert_eq!(out.channel, "chat");
        assert_eq!(out.capability.supported, vec!["low", "high"]);
        assert!(out.capability.error.is_none());
        assert!(out.capability.probed_at > 0);
    }

    #[tokio::test]
    async fn an_anthropic_entry_probes_the_anthropic_channel_only() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_string("event: done\n\n"))
            .mount(&server)
            .await;
        let out = probe_entry(
            ModelProvider::Anthropic,
            &server.uri(),
            "sk-test",
            "claude",
            None,
        )
        .await;
        assert_eq!(out.channel, "anthropic");
        assert_eq!(out.capability.supported.len(), 7);
    }

    #[tokio::test]
    async fn a_failing_baseline_stops_immediately_and_records_an_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_string("nope"))
            .mount(&server)
            .await;
        let out = probe_entry(
            ModelProvider::Openai,
            &server.uri(),
            "sk-test",
            "m",
            Some("chat"),
        )
        .await;
        assert!(out.capability.supported.is_empty());
        assert!(out.capability.error.is_some());
        // 只发了基线那一次。
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn auto_style_probes_only_the_detected_channel() {
        let server = MockServer::start().await;
        // /responses 缺失 → 判定为 chat-only。
        Mock::given(method("POST"))
            .and(path("/responses"))
            .respond_with(ResponseTemplate::new(404).set_body_string(""))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;
        let out = probe_entry(ModelProvider::Openai, &server.uri(), "sk-test", "m", None).await;
        assert_eq!(out.channel, "chat");
        assert_eq!(out.capability.supported.len(), 7);
    }

    /// 图片张数探测与 effort 探测互相独立：两者落在同一个 `ProbeOutcome` 上，
    /// 但一个失败不许牵连另一个。
    #[tokio::test]
    async fn a_successful_probe_also_reports_image_limits() {
        let server = MockServer::start().await;
        // 上限 2：第 4 张的请求被点名拒绝，effort 请求一律 200。
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("data:image/png;base64"))
            .respond_with(ResponseTemplate::new(400).set_body_string(
                r#"{"error":{"message":"too many images: maximum allowed for model m is 2, got 4"}}"#,
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;

        let out = probe_entry(
            ModelProvider::Openai,
            &server.uri(),
            "sk-test",
            "m",
            Some("chat"),
        )
        .await;
        // effort 结论不受图片探测影响。
        assert_eq!(out.capability.supported.len(), 7);
        assert!(out.capability.error.is_none());
        let limits = out.limits.expect("a successful probe must report limits");
        assert_eq!(limits.max_images, Some(2));
        assert_eq!(limits.error, None);
        assert!(limits.probed_at > 0);
    }

    /// 连 4 张都被拒且不给数字时，记一条无法归因的 error，而不是编一个上限。
    #[tokio::test]
    async fn an_unattributable_image_rejection_is_recorded_without_a_limit() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("data:image/png;base64"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_string(r#"{"error":{"message":"images are not supported here"}}"#),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("data: [DONE]\n\n"))
            .mount(&server)
            .await;

        let out = probe_entry(
            ModelProvider::Openai,
            &server.uri(),
            "sk-test",
            "m",
            Some("chat"),
        )
        .await;
        let limits = out.limits.expect("limits conclusion must be reported");
        assert_eq!(limits.max_images, None, "no limit may be invented");
        assert!(limits.error.is_some(), "the failure reason must be kept");
    }

    /// 通道判定/基线失败这种「早失败」路径：连通道都没定，绝不能写上限。
    #[tokio::test]
    async fn an_early_failure_leaves_limits_unset() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_string("nope"))
            .mount(&server)
            .await;
        let out = probe_entry(
            ModelProvider::Openai,
            &server.uri(),
            "sk-test",
            "m",
            Some("chat"),
        )
        .await;
        assert!(out.capability.error.is_some());
        assert!(
            out.limits.is_none(),
            "a probe that never reached a usable channel must not record limits"
        );
    }
}
