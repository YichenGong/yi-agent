# HTTP 499 错误码纳入重试清单设计说明

- 日期：2026-12-18
- 范围：`yi-agent-rs/crates/yi-agent-llm`（OpenAI 与 Anthropic provider 的 HTTP 状态码分类）

## 1. 背景与问题

当前项目中，HTTP 非 2xx 响应的状态码分类分布在两处：

- OpenAI provider：`yi-agent-rs/crates/yi-agent-llm/src/openai/error.rs`（`map_status_error_from`）
- Anthropic provider：`yi-agent-rs/crates/yi-agent-llm/src/anthropic/error.rs`（`map_status_error`）

现有映射规则为：

| Status | `ProviderError` 变体 | 是否重试 |
|---|---|---|
| `401`, `403` | `Auth` | 否 |
| `429` | `RateLimited` | 是（`RetryCause::RateLimited`） |
| `400`, `422` | `InvalidRequest` | 否 |
| `500..=599` | `Server` | 是（`RetryCause::ServerError`） |
| 其余 4xx | `InvalidRequest` | 否 |

当上游网关或反向代理（如 nginx / 网关超时断连）返回非标准状态码 `499`（Client Closed Request / 上游或代理侧中断）时，它会落入 `_ => ProviderError::InvalidRequest(...)` 分支，被 `yi-agent-core` 的 `retryable_provider_error_cause` 与 `yi-agent-subagent` 判定为确定性客户端错误，导致整轮直接失败而不会触发自动重试。

## 2. 目标

将 HTTP `499` 在 OpenAI（Chat / Responses 双通道）与 Anthropic provider 两侧均纳入可重试错误分类：

1. `openai/error.rs` 的 `map_status_error_from` 与 `anthropic/error.rs` 的 `map_status_error` 将 `499` 与 `500..=599` 一同映射为 `ProviderError::Server(format!("{}: {}", status, body))`。
2. 在 `anthropic/error.rs` 中抽出纯函数 `pub fn map_status_error_from(status: u16, body: &str) -> ProviderError`（对齐 OpenAI 侧），便于单元测试直接覆盖状态码映射，且保持 `map_status_error(resp: reqwest::Response)` 的既有签名与行为。
3. 保留完整诊断信息（`"499: <body>"`），并通过既有 `ProviderError::Server` 重试链路自动覆盖：
   - `yi-agent-core` 的 `Agent` THINK 阶段重试（`RetryCause::ServerError`）；
   - `yi-agent-subagent` 的子代理重试分类（`RetryFailure::ProviderServer`）。
4. 同步更新两处函数 doc comment 中的状态码映射表，明确 `499` 映射到 `Server`。

## 3. 非目标

- **不新增** `ProviderError` 或 `RetryCause` 变体，**不修改** app-server 协议、TypeScript bindings、TUI 或桌面端 i18n 文案。
- **不改变**其余未列出 4xx（如 `404`、`405`、`413`、`415`、`418`）的分类，它们仍必须归类为不可重试的 `ProviderError::InvalidRequest`。
- **不改动**重试次数、退避策略或流内 SSE 错误分类逻辑。

## 4. 验证标准

1. **OpenAI 单元测试**（`yi-agent-rs/crates/yi-agent-llm/src/openai/error.rs`）：
   - `map_status_error_from(499, "client closed request")` 返回 `ProviderError::Server(msg)`，且 `msg == "499: client closed request"`。
   - 未列出的 4xx（`404`, `405`, `413`, `415`, `418`）仍返回 `ProviderError::InvalidRequest(_)`。
2. **Anthropic 单元测试**（`yi-agent-rs/crates/yi-agent-llm/src/anthropic/error.rs`）：
   - `map_status_error_from(499, "client closed request")` 返回 `ProviderError::Server(msg)`，且 `msg == "499: client closed request"`。
   - `401`/`403` -> `Auth`，`429` -> `RateLimited`，`400`/`422` 及其他 4xx（`404`, `413`）-> `InvalidRequest`，`500`/`503` -> `Server`。
3. **跨层契约测试**（`yi-agent-rs/crates/yi-agent-llm/tests/provider_contract.rs`）：
   - `contract_error_status_mapping` 增加 `(499, "server")`，覆盖 `Anthropic` 与 `OpenAI` 两种 provider。
   - 新增 Agent 端到端重试契约测试：服务端首次返回 HTTP `499`、第二次返回正常 SSE 流，在 `Anthropic`、`OpenaiChat`、`OpenaiResponses` 三个通道上均断言触发一次 `AgentEvent::ProviderRetry { cause: RetryCause::ServerError, .. }`、请求共发 2 次、最终以 `DoneReason::EndTurn` 正常收尾。
4. **门禁验收**：在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just test-crate yi-agent-llm`、`just ci` 全部通过。
