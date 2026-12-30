//! Error mapping from OpenAI HTTP responses to ProviderError.

use yi_agent_core::ProviderError;

/// Map a `reqwest::Response` into a `ProviderError` based on its HTTP status code.
///
/// | Status            | Variant                      |
/// |-------------------|------------------------------|
/// | 401, 403          | `Auth`                       |
/// | 429               | `RateLimited`                |
/// | 400, 422          | `InvalidRequest`             |
/// | 499, 500..=599    | `Server` (503 `worker_recovering` -> `WorkerRecovering`) |
/// | other 4xx         | `InvalidRequest` (deterministic) |
/// | other 5xx         | `Server`                     |
pub async fn map_status_error(resp: reqwest::Response) -> ProviderError {
    let status = resp.status().as_u16();
    // The header must be read before `text()` consumes the response.
    let retry_after_secs = parse_retry_after_secs(resp.headers());
    let body = resp.text().await.unwrap_or_default();
    map_status_error_with_retry_after(status, &body, retry_after_secs)
}

/// Parse the HTTP `Retry-After` header as a positive decimal number of seconds.
///
/// Only the integer-seconds form is accepted (`Retry-After: 15`); an HTTP-date,
/// a non-positive value or any unparsable value is ignored (`None`) rather than
/// trusted, because the wait schedule clamps it anyway.
pub fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        // HTTP `delta-seconds` is a run of ASCII digits only: a leading `+`
        // (which `str::parse::<u64>` would accept) or a fraction is invalid.
        .filter(|trimmed| !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|trimmed| trimmed.parse::<u64>().ok())
        .filter(|secs| *secs > 0)
}

/// Whether a response body is the gateway's structured `worker_recovering` error.
///
/// Only the structured `error.code` field counts, matched case-insensitively;
/// free text that merely mentions the phrase is not a signal.
pub fn is_worker_recovering_body(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .map(|value| {
            value
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(|code| code.as_str())
                .is_some_and(|code| code.eq_ignore_ascii_case("worker_recovering"))
        })
        .unwrap_or(false)
}

/// Classify a status + already-read body, with an optional `Retry-After` hint.
pub fn map_status_error_with_retry_after(
    status: u16,
    body: &str,
    retry_after_secs: Option<u64>,
) -> ProviderError {
    if status == 503 && is_worker_recovering_body(body) {
        return ProviderError::WorkerRecovering {
            retry_after_secs,
            message: format!("{}: {}", status, body),
        };
    }
    map_status_error_arms(status, body)
}

/// Classify a status + already-read body. Split out so callers that must read
/// the body themselves (e.g. the auto-fallback probe) can reuse the same arms.
pub fn map_status_error_from(status: u16, body: &str) -> ProviderError {
    map_status_error_with_retry_after(status, body, None)
}

fn map_status_error_arms(status: u16, body: &str) -> ProviderError {
    match status {
        401 | 403 => ProviderError::Auth(format!("{}: {}", status, body)),
        429 => ProviderError::RateLimited,
        400 | 422 => ProviderError::InvalidRequest(format!("{}: {}", status, body)),
        499..=599 => ProviderError::Server(format!("{}: {}", status, body)),
        // 其余 4xx 是确定性的客户端错误（404 路由/模型不存在、413 请求过大……）：
        // 归为 `Server` 会被重投逻辑误当成可重试的 5xx，故按 `InvalidRequest` 归类。
        _ => ProviderError::InvalidRequest(format!("unexpected status {}: {}", status, body)),
    }
}

/// 该响应是否为「网关内部组件瞬时拒绝了请求」——请求本身没有可指认的问题。
///
/// 实测形态（horizon MaaS 网关，Responses 与 Chat 两个通道都会返回；内层 JSON
/// 是被转义后的字符串，故特征码在原始 body 里不带引号边界）：
///
/// ```text
/// {"error":{"message":"{\"error\":{\"type\":\"invalid_request_error\",\"code\":\"400001\",
///   \"message\":\"The request is invalid: the request was rejected by an internal MaaS
///   component. Please check the request body, required fields, and request format.\",
///   \"source\":\"client\",\"request_id\":\"…\"}}\n","type":"upstream_error"}}
/// ```
///
/// 判定要求**两个特征同时命中**：
///
/// 1. 外层 `type` 为 `upstream_error`（网关把上游/内部的失败原样透传，而非客户端
///    请求有错）；
/// 2. 携带 `400001` 或 `internal MaaS component` 这一对专属标记。
///
/// 为什么不能只看状态码：带 `param` 的 400 是**确定性**的（`reasoning_effort` 档位
/// 被拒、`tools[5].function.parameters` schema 非法、`code: context_length_exceeded`
/// 等），重投必然再失败，必须原样上抛；只有「无可指认字段」的拒绝才值得原样重投。
/// 依据：线上同一段会话在被拒后数十秒、以几乎相同的 body 重发即 200 正常流式，
/// 且对全部可疑 body 形态（超长 instructions、非法 tool schema、控制字符、
/// 悬空 `function_call_output`、空 `call_id` 等约 150 例探针）逐一实测均为 200。
pub fn is_transient_gateway_rejection(status: u16, body: &str) -> bool {
    (400..=599).contains(&status)
        && body.contains("\"upstream_error\"")
        && (body.contains("400001") || body.contains("internal MaaS component"))
        // 指名了字段的拒绝是可修的确定性问题，不能当瞬时故障吞掉。
        && !body.contains("\"param\"")
}

/// 该 400/422 是否为「模型不支持所配 effort」类拒绝。
///
/// 实测 horizon 回 `param: "reasoning_effort"` 或 `param: "reasoning.effort"`，
/// 并伴随 `Supported value` / `does not support` / `not supported` / `unsupported`
/// 之一。要求状态码与两个特征同时命中，避免把无关的 400 误判成 effort 拒绝。
pub fn is_effort_rejection(status: u16, body: &str) -> bool {
    // 大小写不敏感：不同网关对 "Unsupported value" / "unsupported value" 的
    // 拼法不一致，而语义完全相同。字段名保持原样匹配（它总是小写）。
    let lower = body.to_ascii_lowercase();
    // 认三种写法：JSON 字段名 `"reasoning_effort"`、Anthropic 的点号形态
    // `reasoning.effort`，以及 vLLM 只在 message 自然语言里写的
    // `reasoning effort`（实测形态见下一个单测）。三者都指同一个入参。
    let names_effort = body.contains("\"reasoning_effort\"")
        || body.contains("reasoning.effort")
        || lower.contains("reasoning effort");
    matches!(status, 400 | 422)
        && names_effort
        // 三种实测措辞：OpenAI 的 `Unsupported value`、horizon 的 `are not
        // supported`、vLLM 的 `Supported types are ...`（正向枚举也同样是拒绝，
        // 因为它只在请求的档不被接受时才出现）。
        //
        // 边界靠上一条的 effort 词组守：`reasoning is not supported` 说的是
        // 「这个模型不做 reasoning」，不含 "reasoning effort"，故不会命中。
        && (lower.contains("supported value")
            || lower.contains("does not support")
            || lower.contains("not supported")
            || lower.contains("unsupported")
            || lower.contains("supported types"))
}

#[cfg(test)]
mod tests {
    use super::{
        is_effort_rejection, is_transient_gateway_rejection, map_status_error,
        map_status_error_from, map_status_error_with_retry_after, parse_retry_after_secs,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    use yi_agent_core::ProviderError;

    #[tokio::test]
    async fn status_503_worker_recovering_with_retry_after_header_maps_to_worker_recovering() {
        let body = r#"{"error":{"code":"worker_recovering","message":"worker restarting"}}"#;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(503)
                    .insert_header("Retry-After", "15")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;

        let resp = reqwest::Client::new()
            .post(server.uri())
            .send()
            .await
            .expect("the mock server answers");

        assert_eq!(
            map_status_error(resp).await,
            ProviderError::WorkerRecovering {
                retry_after_secs: Some(15),
                message: format!("503: {body}"),
            },
            "the Retry-After header must be read before the body is consumed"
        );
    }

    #[test]
    fn parse_retry_after_secs_accepts_only_positive_decimal_values() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, "15".parse().unwrap());
        assert_eq!(parse_retry_after_secs(&headers), Some(15));

        // HTTP delta-seconds is digits only: a leading `+` is rejected too
        // (`"+15".parse::<u64>()` would otherwise accept it).
        for raw in ["0", "-1", "abc", "1.5", "", "+15"] {
            headers.insert(reqwest::header::RETRY_AFTER, raw.parse().unwrap());
            assert_eq!(
                parse_retry_after_secs(&headers),
                None,
                "{raw:?} must be ignored instead of trusted"
            );
        }
        assert_eq!(
            parse_retry_after_secs(&reqwest::header::HeaderMap::new()),
            None,
            "a missing header is None"
        );
    }

    #[test]
    fn status_503_generic_body_stays_server_error() {
        assert_eq!(
            map_status_error_from(503, "boom"),
            ProviderError::Server("503: boom".to_string())
        );
        let overloaded = r#"{"error":{"code":"overloaded","message":"busy"}}"#;
        assert!(
            matches!(
                map_status_error_from(503, overloaded),
                ProviderError::Server(_)
            ),
            "a 503 whose code is not worker_recovering keeps the generic Server arm"
        );
        let not_json = r#"{"error":{"message":"worker_recovering"}}"#;
        assert!(
            matches!(
                map_status_error_from(503, not_json),
                ProviderError::Server(_)
            ),
            "the marker must sit in error.code, not in free text"
        );
    }

    #[test]
    fn status_503_worker_recovering_body_without_retry_after_has_no_header_hint() {
        let body = r#"{"error":{"code":"Worker_Recovering","message":"restarting"}}"#;
        assert_eq!(
            map_status_error_from(503, body),
            ProviderError::WorkerRecovering {
                retry_after_secs: None,
                message: format!("503: {body}"),
            },
            "error.code matching is case-insensitive and header-less mapping yields None"
        );
        assert!(
            matches!(
                map_status_error_with_retry_after(500, body, Some(9)),
                ProviderError::Server(_)
            ),
            "only status 503 maps to WorkerRecovering"
        );
    }

    #[test]
    fn retryable_and_deterministic_statuses_are_classified_apart() {
        // 429/5xx are capacity faults: the retry logic may resend them.
        assert_eq!(map_status_error_from(429, ""), ProviderError::RateLimited);
        assert!(matches!(
            map_status_error_from(500, "boom"),
            ProviderError::Server(_)
        ));
        assert!(matches!(
            map_status_error_from(503, "boom"),
            ProviderError::Server(_)
        ));
        // Auth never resolves by waiting.
        assert!(matches!(
            map_status_error_from(401, "nope"),
            ProviderError::Auth(_)
        ));
    }

    #[test]
    fn status_499_is_classified_as_retryable_server_error() {
        assert_eq!(
            map_status_error_from(499, "client closed request"),
            ProviderError::Server("499: client closed request".to_string())
        );
    }

    #[test]
    fn an_unlisted_4xx_is_deterministic_not_a_server_error() {
        // 404 (route/model not found) and 413 (payload too large) must NOT be
        // classified as `Server`: that variant is retryable, and resending a
        // request the gateway will never accept only triples the latency.
        for status in [404, 405, 413, 415, 418] {
            let mapped = map_status_error_from(status, "unexpected status");
            assert!(
                matches!(mapped, ProviderError::InvalidRequest(_)),
                "{status} must be a deterministic InvalidRequest, got {mapped:?}"
            );
        }
    }

    /// 线上真实形态（外层内层都是 JSON，内层被转义成字符串）。
    const REAL_MAAS_BODY: &str = concat!(
        r#"{"error":{"message":"{\"error\":{\"type\":\"invalid_request_error\",\"code\":\"400001\","#,
        r#"\"message\":\"The request is invalid: the request was rejected by an internal MaaS component. "#,
        r#"Please check the request body, required fields, and request format.\",\"message_zh\":\"请求不合法：the "#,
        r#"request was rejected by an internal MaaS component，请检查请求体、必填字段及请求格式是否正确。\","#,
        r#"\"source\":\"client\",\"request_id\":\"5f5338e2-5c52-46b3-99b2-6c0780e2dcc4\"}}\n","type":"upstream_error"}}"#
    );

    #[test]
    fn real_maas_rejection_is_transient() {
        // 线上原始 400 形态，以及网关换状态码（500）但标记不变的情况：都算瞬时。
        let cases = [
            ("real MaaS rejection on 400", 400),
            ("same marker on a server-side status", 500),
        ];
        for (case, status) in cases {
            assert!(
                is_transient_gateway_rejection(status, REAL_MAAS_BODY),
                "{case}: status {status} must be treated as transient"
            );
        }
    }

    #[test]
    fn a_gateway_error_naming_a_field_is_not_transient() {
        // 带 param 的 400 是确定性的：重投必然再失败，必须上抛。
        let body = r#"{"error":{"message":"x","type":"upstream_error","code":"400001","param":"reasoning_effort"}}"#;
        assert!(!is_transient_gateway_rejection(400, body));
    }

    #[test]
    fn other_400s_are_not_transient() {
        let effort = r#"{"error":{"message":"Unsupported value","param":"reasoning_effort"}}"#;
        assert!(!is_transient_gateway_rejection(400, effort));
        let schema = r#"{"error":{"message":"Invalid schema for function 'process_kill'","type":"invalid_request_error","param":"tools[5].function.parameters"}}"#;
        assert!(!is_transient_gateway_rejection(400, schema));
        let overflow = r#"{"error":{"message":"Input tokens exceed the configured limit","code":"context_length_exceeded"}}"#;
        assert!(!is_transient_gateway_rejection(400, overflow));
        assert!(!is_transient_gateway_rejection(200, REAL_MAAS_BODY));
    }

    #[test]
    fn real_horizon_effort_rejection_is_detected() {
        // 真实 horizon 报错形态。
        let body = r#"{"error":{"message":"reasoning_effort are not supported for gpt-6-luna","param":"reasoning_effort"}}"#;
        assert!(is_effort_rejection(400, body));
    }

    /// vLLM (实测 Qwen3.8-Flash-Next，`/v1/chat/completions`) 拒绝档位时既不改
    /// `param`、也不给字段名，只把字段名写进 message 的自然语言里：
    ///
    /// `Unexpected reasoning effort high. Supported types are xhigh (default),
    ///  medium, and low.`
    ///
    /// 只按 `"reasoning_effort"`（带下划线的 JSON 字段名）匹配会漏判，后果有两层：
    /// 探测把该档记成 `Indeterminate`（面板错误地显示「七档可用」），运行期
    /// 「剥离 effort 重投」的自愈也不会触发 —— 用户选中被拒档位后整轮直接以
    /// `InvalidRequest` 终止。
    #[test]
    fn vllm_effort_rejection_that_names_no_field_is_detected() {
        let body = r#"{"error":{"message":"Unexpected reasoning effort high. Supported types are xhigh (default), medium, and low.","type":"BadRequestError","param":null,"code":400}}"#;
        assert!(
            is_effort_rejection(400, body),
            "vLLM 只在 message 里写 'reasoning effort' 也必须认"
        );
    }

    /// 反向守卫：message 里出现 "reasoning" 和 "supported"，但讨论的不是 effort
    /// 档位时（例如说 content 的 reasoning 不支持某种参数），不能被当成 effort
    /// 拒绝，否则会误剥掉用户显式配置的档位。
    #[test]
    fn a_400_about_reasoning_but_not_effort_is_not_an_effort_rejection() {
        let body =
            r#"{"error":{"message":"reasoning is not supported for this model","param":null}}"#;
        assert!(!is_effort_rejection(400, body));
    }

    #[test]
    fn unsupported_value_variant_is_detected() {
        let body = r#"{"error":{"message":"Unsupported value","param":"reasoning_effort","code":"unsupported_value"}}"#;
        assert!(is_effort_rejection(400, body));
    }

    #[test]
    fn dotted_param_is_detected() {
        let body = r#"{"error":{"message":"unsupported parameter","param":"reasoning.effort"}}"#;
        assert!(is_effort_rejection(422, body));
    }

    #[test]
    fn generic_400_about_temperature_is_not_effort() {
        let body =
            r#"{"error":{"message":"Unsupported value for temperature","param":"temperature"}}"#;
        assert!(!is_effort_rejection(400, body));
    }

    #[test]
    fn server_error_mentioning_effort_is_not_effort_rejection() {
        let body = r#"{"error":{"message":"reasoning_effort field unrecognized"}}"#;
        assert!(!is_effort_rejection(500, body));
    }
}
