# Rust 内部契约收敛 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 单源化 `Settings` 到 JSON 的 18 键字段投影、将 `yi-agent-llm` 三份重复的 SSE `Stream::poll_next` 适配器收敛为通用 `SseEventStream<S, P>`，并消除 6 组跨 crate 重复常量。

**Architecture:** 三个子任务彼此正交：Task 1 在 `yi-agent-runtime` 暴露 `Settings::field_value(&self, key: &str) -> Option<Value>` 并迁移 `web`/`app-server`/`live_settings`；Task 2 在 `yi-agent-llm/src/sse.rs` 抽 `FrameParser` + `SseEventStream<S, P>` 并迁移三个 provider；Task 3 以 `yi-agent-core` / `yi-agent-tools` / `yi-agent-llm` 规范常量为唯一真源替换各副本。

**Tech Stack:** Rust (edition 2024, MSRV 1.89), `serde_json`, `futures::Stream`, `reqwest`.

## Global Constraints

- **保留 `Option<Value>` 语义**：`Settings::field_value` 绝不能把未设置折成默认值。
- **不合并 `document.rs:195`**：仅重命名为 `raw_field_value` 避免歧义。
- **不改变 SSE 终态语义**：`SseEventStream<S, P>` 不得假设 `parse_frame` 错误即终止流，保留各 parser 自身的 `stopped` 语义。
- **不引入 `pin-project` 或 `unsafe`**：保持全部 SSE 流天然 `Unpin`。
- **源码兼容**：公开常量通过 `pub use` 或常量引用保持既有路径与类型不变。
- **MSRV**：`rust-version = "1.89"`、`edition = "2024"`。

---

### Task 1: `Settings::field_value` 单源化

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings/document.rs:195`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/sources.rs:448-485`
- Modify: `yi-agent-rs/crates/yi-agent-web/src/api.rs:108-145`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_rpc.rs:289-328`

**Interfaces:**
- Consumes: `yi_agent_runtime::settings::{Settings, FIELDS, PREVENT_IDLE_SLEEP_KEY}`.
- Produces: `Settings::field_value(&self, key: &str) -> Option<serde_json::Value>`.

- [ ] **Step 1: 在 `settings.rs` 编写覆盖全部 18 项 `FIELDS` 的单元测试（TDD 红灯）**

新增测试 `field_value_covers_every_field_in_fields`：
1. 对 `Settings::default()` 遍历 `FIELDS`，断言每项 `field_value(spec.key).is_none()`；
2. 构造一个将 18 个字段全部设为 `Some(...)` 的 `Settings`，遍历 `FIELDS`，断言每项 `field_value(spec.key).is_some()`，且 `field_value("unknown.key").is_none()`。

- [ ] **Step 2: 运行测试确认红灯**

Run: `cd yi-agent-rs && cargo test -p yi-agent-runtime field_value_covers_every_field_in_fields`
Expected: FAIL（方法不存在）

- [ ] **Step 3: 实现 `Settings::field_value` 并迁移三处消费方**

- 在 `yi-agent-runtime/src/settings.rs` 实现 `pub fn field_value(&self, key: &str) -> Option<serde_json::Value>`，第 18 项使用 `PREVENT_IDLE_SLEEP_KEY` 常量。
- `yi-agent-runtime/src/settings/document.rs:195` 的 `field_value` 重命名为 `raw_field_value` 并更新同文件调用点。
- `yi-agent-runtime/src/live_settings/sources.rs:448`：`settings_value` 改为 `settings.field_value(key)`。
- `yi-agent-web/src/api.rs:108`：改为 `current.field_value(spec.key).unwrap_or(serde_json::Value::Null)`，删除 `opt` 闭包与 18 臂 match。
- `yi-agent-app-server/src/settings_rpc.rs:289`：改为 `current.field_value(spec.key).unwrap_or(serde_json::Value::Null)`，删除 `option_to_json` 与 18 臂 match。

- [ ] **Step 4: 运行三个受影响 crate 的测试并提交**

Run: `cd yi-agent-rs && just test-crate yi-agent-runtime && just test-crate yi-agent-web && just test-crate yi-agent-app-server`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent-runtime yi-agent-rs/crates/yi-agent-web yi-agent-rs/crates/yi-agent-app-server
git commit -m "refactor(settings): unify Settings::field_value projection across runtime, web, and app-server"
```

---

### Task 2: `yi-agent-llm` 通用 `SseEventStream<S, P>` 收敛三份流适配器

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/sse.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/anthropic/stream.rs`

**Interfaces:**
- Consumes: `SseStreamCore<S>`, `SseFrame`, `ProviderEvent`, `ProviderError`.
- Produces:
  - `pub trait FrameParser: Unpin { fn parse_frame(&mut self, frame: SseFrame) -> Result<Vec<ProviderEvent>, ProviderError>; }`
  - `pub fn invalid_sse_json_error(err: &serde_json::Error, data: &str) -> ProviderError`
  - `pub struct SseEventStream<S, P>`（`impl<S, P> Stream`）
  - 保留既有公共构造签名：`OpenaiStream::new(inner)`、`ResponsesStream::new(inner)`、`AnthropicStream::new(inner)`。

- [ ] **Step 1: 在 `sse.rs` 编写 `SseEventStream` 单元测试（TDD 红灯）**

覆盖：
- `sse_event_stream_drains_multi_event_vec_in_order`（单帧产出 2 个事件时按序逐个 yield）
- `sse_event_stream_continues_after_parse_error_when_parser_not_stopped`（验证 wrapper 不把 `Err` 当终态）
- `sse_event_stream_skips_empty_event_frames_and_ends_on_eof`

- [ ] **Step 2: 运行测试确认红灯**

Run: `cd yi-agent-rs && cargo test -p yi-agent-llm sse_event_stream_`
Expected: FAIL

- [ ] **Step 3: 实现 `sse.rs` 泛型流与三处 provider 迁移**

- 在 `sse.rs` 实现 `FrameParser`、`invalid_sse_json_error`、`SseEventStream<S, P>` 及 `Stream` 实现。
- `openai/stream.rs`：提取 `OpenaiParser` 实现 `FrameParser`；`pub type OpenaiStream<S> = SseEventStream<S, OpenaiParser>;`（或在 `impl<S> OpenaiStream<S>` 提供 `pub fn new(inner: S) -> Self`），替换 `invalid SSE JSON` 字面量。
- `openai/responses/stream.rs`：提取 `ResponsesParser` 实现 `FrameParser`；提供 `ResponsesStream::new(inner)`，替换 `invalid SSE JSON` 字面量。
- `anthropic/stream.rs`：提取 `AnthropicParser` 实现 `FrameParser`；`parse_frame` 返回 `Result<Vec<ProviderEvent>, ProviderError>`，`message_delta` 同时含 `usage` 与 `stop_reason` 时返回 `vec![Usage, Stop]`；删除 `pending_stop` 字段与 drain 代码；替换 `invalid SSE JSON` 字面量。

- [ ] **Step 4: 运行 `yi-agent-llm` 全部测试并提交**

Run: `cd yi-agent-rs && just test-crate yi-agent-llm`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent-llm
git commit -m "refactor(llm): unify OpenAI, Responses, and Anthropic SSE streams with SseEventStream"
```

---

### Task 3: 跨 crate 重复常量单源化

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:225-250`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/image_prep.rs:20-35`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs:78-102`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/anthropic/client.rs:15-25,120-130`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/client.rs:24-32,208-218`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/probe.rs:100-115,318-332,505-515`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/rpc_io.rs:38-48`

**Interfaces:**
- Consumes: `yi_agent_core::agent`, `yi_agent_core::compact`, `yi_agent_tools::image_prep`, `yi_agent_llm::anthropic::client::DEFAULT_API_VERSION`.
- Produces:
  - `yi_agent_core::agent::{MIN_CONFIGURABLE_IMAGE_DIMENSION, MAX_CONFIGURABLE_IMAGE_DIMENSION, DEFAULT_STREAM_TIMEOUT_SECS}`
  - 其余 crate 全部通过 `pub use` 或 `const ... = <canonical>` 绑定，零字面量重复。

- [ ] **Step 1: 在 `yi-agent-core/src/agent.rs` 导出规范常量**

新增：
- `pub const MIN_CONFIGURABLE_IMAGE_DIMENSION: u32 = 256;`
- `pub const MAX_CONFIGURABLE_IMAGE_DIMENSION: u32 = 6000;`
- `pub const DEFAULT_STREAM_TIMEOUT_SECS: u64 = 300;`
并让 `AgentConfig::default()` 的 `think_idle_timeout` 使用 `Duration::from_secs(DEFAULT_STREAM_TIMEOUT_SECS)`。

- [ ] **Step 2: 替换 `tools`、`runtime`、`llm`、`app-server` 中的 6 组副本**

- `yi-agent-tools/src/image_prep.rs`：`DEFAULT_MAX_IMAGE_DIMENSION`、`MIN_CONFIGURABLE_IMAGE_DIMENSION`、`MAX_CONFIGURABLE_IMAGE_DIMENSION` 改为 `pub use yi_agent_core::agent::{...};`。
- `yi-agent-runtime/src/config.rs`：
  - `COMPACT_USER_BUDGET_DEFAULT` / `COMPACT_TOOL_BUDGET_DEFAULT` 绑定到 `yi_agent_core::compact::DEFAULT_COMPACT_{USER,TOOL}_BUDGET_TOKENS`。
  - `MAX_IMAGE_DIMENSION_DEFAULT` / `_MIN` / `_MAX` 绑定到 `yi_agent_core::agent::{DEFAULT_MAX_IMAGE_DIMENSION, MIN_CONFIGURABLE_IMAGE_DIMENSION, MAX_CONFIGURABLE_IMAGE_DIMENSION}`。
- `yi-agent-llm/src/anthropic/client.rs` 与 `openai/client.rs`：`DEFAULT_TIMEOUT_SECS` 绑定到 `yi_agent_core::agent::DEFAULT_STREAM_TIMEOUT_SECS`。
- `yi-agent-llm/src/probe.rs`：改用 `crate::anthropic::client::DEFAULT_API_VERSION` 并提取公共 auth header 设置 helper 供 `probe.rs` 与两个 client 复用。
- `yi-agent-app-server/src/server/rpc_io.rs:42`：`IMAGE_READ_MAX_BYTES` 绑定到 `yi_agent_tools::image_prep::MAX_IMAGE_BYTES`。

- [ ] **Step 3: 运行全量 CI 校验并提交**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent-core yi-agent-rs/crates/yi-agent-tools yi-agent-rs/crates/yi-agent-runtime yi-agent-rs/crates/yi-agent-llm yi-agent-rs/crates/yi-agent-app-server
git commit -m "refactor(contracts): single-source shared image, timeout, compact, and protocol constants"
```
