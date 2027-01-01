//! yi-agent-llm: LLM provider implementations.
//!
//! 依赖 `yi-agent-core` 的 `Provider` trait,实现 Anthropic Claude 和 OpenAI provider,
//! 架构上预留多 provider 扩展能力。

pub mod anthropic;
mod auth;
pub mod chatgpt;
pub mod http;
pub mod openai;
pub mod probe;
pub mod server_abort;
pub mod sse;

/// Shared classification of errors reported inside an SSE stream. Private: the
/// mapping is an implementation detail, not a public API surface.
mod stream_error;

pub use anthropic::client::AnthropicProvider;
pub use anthropic::client::AnthropicProviderOpts;

pub use chatgpt::client::ChatgptProvider;
pub use chatgpt::client::ChatgptProviderOpts;

pub use openai::client::OpenaiProvider;
pub use openai::client::OpenaiProviderOpts;
