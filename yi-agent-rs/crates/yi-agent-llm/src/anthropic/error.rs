//! Error mapping from Anthropic HTTP responses to ProviderError.

use yi_agent_core::ProviderError;

/// Map a `reqwest::Response` into a `ProviderError` based on its HTTP status code.
///
/// The response body is consumed as text and included in the error message for
/// diagnostic purposes. Status codes are mapped as follows:
///
/// | Status            | Variant                      |
/// |-------------------|------------------------------|
/// | 401, 403          | `Auth`                       |
/// | 429               | `RateLimited`                |
/// | 400, 422          | `InvalidRequest`             |
/// | 499, 500..=599    | `Server`                     |
/// | other 4xx         | `InvalidRequest` (deterministic) |
/// | other 5xx         | `Server`                     |
pub async fn map_status_error(resp: reqwest::Response) -> ProviderError {
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    map_status_error_from(status, &body)
}

/// Classify a status + already-read body.
pub fn map_status_error_from(status: u16, body: &str) -> ProviderError {
    match status {
        401 | 403 => ProviderError::Auth(format!("{}: {}", status, body)),
        429 => ProviderError::RateLimited,
        400 | 422 => ProviderError::InvalidRequest(format!("{}: {}", status, body)),
        499 | 500..=599 => ProviderError::Server(format!("{}: {}", status, body)),
        // 其余 4xx 是确定性的客户端错误（404 路由/模型不存在、413 请求过大……）：
        // 归为 `Server` 会被重投逻辑误当成可重试的 5xx，故按 `InvalidRequest` 归类。
        _ => ProviderError::InvalidRequest(format!("unexpected status {}: {}", status, body)),
    }
}

/// 网关是否在点名「effort / output_config」拒绝该请求。
///
/// 与 OpenAI 侧 [`crate::openai::error::is_effort_rejection`] 同形：只看
/// 400/422，且 body 必须同时点名字段与「不支持」语义，避免把普通参数错误
/// 误判成档位不支持。
pub fn is_effort_rejection(status: u16, body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    matches!(status, 400 | 422)
        && (lower.contains("output_config") || lower.contains("effort"))
        && (lower.contains("unsupported")
            || lower.contains("does not support")
            || lower.contains("not supported")
            || lower.contains("invalid"))
}

#[cfg(test)]
mod tests {
    use super::map_status_error_from;
    use yi_agent_core::ProviderError;

    #[test]
    fn retryable_and_deterministic_statuses_are_classified_apart() {
        assert_eq!(map_status_error_from(429, ""), ProviderError::RateLimited);
        assert_eq!(
            map_status_error_from(499, "client closed request"),
            ProviderError::Server("499: client closed request".to_string())
        );
        assert!(matches!(
            map_status_error_from(500, "boom"),
            ProviderError::Server(_)
        ));
        assert!(matches!(
            map_status_error_from(503, "boom"),
            ProviderError::Server(_)
        ));
        assert!(matches!(
            map_status_error_from(401, "nope"),
            ProviderError::Auth(_)
        ));
        for status in [400, 404, 413, 422] {
            assert!(
                matches!(
                    map_status_error_from(status, "bad"),
                    ProviderError::InvalidRequest(_)
                ),
                "{status} must map to InvalidRequest"
            );
        }
    }
}
