//! Provider 鉴权 header 的唯一真源。
//!
//! 正式请求（`anthropic::client` / `openai::client`）与裸 HTTP 探测（`probe`）
//! 必须发出**完全相同**的鉴权 header，否则探测通过、正式请求 401（或反之）的
//! 背锅点极难定位。header 名与 `Bearer` 前缀只在这里写一次。
//!
//! 刻意不含 `content-type`：它不是鉴权信息，且正式请求要带 `.json(body)`。
//! helper 只接管「谁证明我是谁」。

use reqwest::RequestBuilder;

/// Anthropic 鉴权：`x-api-key` + `anthropic-version`。
///
/// `api_version` 由调用方传入而不是在这里写死，因为
/// `AnthropicProviderOpts::api_version` 允许覆盖；默认值见
/// [`crate::anthropic::client::DEFAULT_API_VERSION`]。
pub(crate) fn anthropic_headers(
    builder: RequestBuilder,
    api_key: &str,
    api_version: &str,
) -> RequestBuilder {
    builder
        .header("x-api-key", api_key)
        .header("anthropic-version", api_version)
}

/// OpenAI 兼容网关鉴权：`Authorization: Bearer <key>`。
pub(crate) fn openai_bearer(builder: RequestBuilder, api_key: &str) -> RequestBuilder {
    builder.header("Authorization", format!("Bearer {api_key}"))
}
