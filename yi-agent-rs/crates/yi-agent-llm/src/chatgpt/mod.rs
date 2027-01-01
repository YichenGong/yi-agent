//! ChatGPT 订阅（Codex 后端）接入的共享构件。
//!
//! 这里只放「与推理协议无关」的东西：访问令牌抽象（[`TokenProvider`]）与 OAuth /
//! 模型目录的裸 HTTP 调用（[`oauth_http`]）。推理请求体与流式客户端在后续模块中
//! 消费它们。

pub mod client;
pub mod oauth_http;
pub mod request;
pub mod token;

pub use client::{ChatgptProvider, ChatgptProviderOpts, DEFAULT_CHATGPT_BASE_URL};
pub use oauth_http::{
    ChatgptModelDescriptor, OAuthRefreshError, OAuthTokenResponse, exchange_authorization_code,
    fallback_chatgpt_models, fetch_chatgpt_models, refresh_oauth_token,
};
pub use request::{ChatgptResponsesRequest, chatgpt_responses_request_from, normalize_call_id};
pub use token::{ChatgptAccessToken, TokenProvider};
