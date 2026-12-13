# Rust 内部契约收敛设计规范（Settings 投影 + LLM SSE 适配器 + 跨 crate 常量）

日期：2026-12-13  
状态：Approved

## 1. 背景与问题

`yi-agent-rs` 工作区内部存在三处互相独立、但共同表现为"同源契约多处手写副本且缺乏统一真源"的重复：

1. **`Settings` → JSON 字段投影 3 份副本**（全覆盖 `settings.rs:267` 的 18 项 `FIELDS`）：
   - `yi-agent-web/src/api.rs:108` `field_value(&Settings, &FieldSpec) -> Value`（`None` → `Value::Null`）
   - `yi-agent-app-server/src/settings_rpc.rs:289` `current_value(&Settings, &FieldSpec) -> Value`（`None` → `Value::Null`）
   - `yi-agent-runtime/src/live_settings/sources.rs:448` `settings_value(&Settings, key: &str) -> Option<Value>`（必须保留 `Option` 以区分 `ValueSource::Settings` vs `Default`；且 `:476` 硬编码 `"power.prevent_idle_sleep"` 而非 `PREVENT_IDLE_SLEEP_KEY` 常量）
   - 另有同名歧义函数 `yi-agent-runtime/src/settings/document.rs:195` `field_value`（读未反序列化的原始 JSON 点路径），不可合并但易混淆。

2. **LLM SSE 流适配器 3 份副本**：
   - `yi-agent-llm/src/openai/stream.rs:331-352`
   - `yi-agent-llm/src/openai/responses/stream.rs:341-362`
   - `yi-agent-llm/src/anthropic/stream.rs:301-320`
   - 三者 `Stream::poll_next` 循环骨架完全一致，均为 `Unpin`（无 `unsafe`/无 `pin-project`），EOF-without-stop 均在 `yi-agent-core/src/provider.rs:486` 统一处理。差异仅在 Anthropic 返回 `Option` + 维护 `pending_stop` 侧队列，以及三处各自重复 `"invalid SSE JSON: {e}; data: {}"`。

3. **跨 crate 重复常量（多处无对照测试）**：
   - `DEFAULT_MAX_IMAGE_DIMENSION = 2048`：`core/agent.rs:227`、`tools/image_prep.rs:23`（无对照测试，但 `tools` 已依赖 `core`）、`runtime/config.rs:94`。
   - 图像尺寸上下界 `256 / 6000`：`tools/image_prep.rs:25,27` vs `runtime/config.rs:96,98`（无对照测试）。
   - HTTP/Idle 超时 `300s`：`core/agent.rs:245`、`llm/anthropic/client.rs:17`、`llm/openai/client.rs:26`（`llm` 已依赖 `core`）。
   - Compaction budgets `20_000 / 12_000`：`core/compact.rs:31,33` vs `runtime/config.rs:80,83`（无对照测试）。
   - 20 MiB 图像读取上限：`tools/image_prep.rs:15` vs `app-server/src/server/rpc_io.rs:42`（`app-server` 其余文件已直接引用 `tools`）。
   - Anthropic API version `"2023-06-01"` 与 auth header：`llm/anthropic/client.rs:16,122` vs `llm/probe.rs:103,106,107,322,325,326,508`。

## 2. 全局约束（Global Constraints）

- **保留 `Option<Value>` 语义**：`Settings::field_value` 绝不能把未设置折成默认值，否则会破坏 `web/api.rs:64` 的 `source: "default" | "local"` 与 `live_settings` 的 `ValueSource::Settings | Default` 判定。
- **不合并 `document.rs:195`**：它读的是未反序列化原始 JSON `Value`，只做重命名避歧义。
- **不改变 SSE 终态语义**：通用 `SseEventStream<S, P>` **不得**假设 `parse_frame` 返回 `Err` 即终止流，必须保留各 parser 自身的 `stopped` 语义（OpenAI Chat 在非法 JSON 后不设 `stopped`）。
- **不引入 `pin-project` 或 `unsafe`**：保持全部 SSE 类型天然 `Unpin`。
- **不改变既有公开常量路径与类型**：所有消费方通过 `pub use` 或常量引用保持源码兼容。
- **MSRV**：遵循 workspace `rust-version = "1.89"`、`edition = "2024"`。

## 3. 设计方案

### 3.1 `Settings::field_value` 单源化

在 `yi-agent-runtime/src/settings.rs` 新增：

```rust
impl Settings {
    /// 按 `FIELDS` 键名投影单个已配置字段；未设置或未知键返回 `None`。
    pub fn field_value(&self, key: &str) -> Option<serde_json::Value> { ... }
}
```

- 全部 18 项键与 `FIELDS` 在同一文件维护，第 18 项使用 `PREVENT_IDLE_SLEEP_KEY` 常量。
- 在 `settings.rs` 新增测试：遍历 `FIELDS`，逐一写入非空值并断言 `settings.field_value(spec.key).is_some()`，同时断言默认 `Settings::default().field_value(spec.key).is_none()`。
- 消费方迁移：
  - `yi-agent-web/src/api.rs:108`：删除 `field_value` 内 30 行 match 与 `opt` 闭包，改为 `current.field_value(spec.key).unwrap_or(Value::Null)`。
  - `yi-agent-app-server/src/settings_rpc.rs:289`：删除 `current_value` 内 30 行 match 与 `option_to_json`，改为 `current.field_value(spec.key).unwrap_or(Value::Null)`。
  - `yi-agent-runtime/src/live_settings/sources.rs:448`：`settings_value` 直接委派 `settings.field_value(key)`，消除 `"power.prevent_idle_sleep"` 硬编码字面量。
  - `yi-agent-runtime/src/settings/document.rs:195`：`field_value` 重命名为 `raw_field_value`（仅 crate 内调用）。

### 3.2 `yi-agent-llm` 通用 `SseEventStream<S, P>`

在 `yi-agent-llm/src/sse.rs` 新增：

```rust
pub trait FrameParser: Unpin {
    fn parse_frame(&mut self, frame: SseFrame) -> Result<Vec<ProviderEvent>, ProviderError>;
}

pub fn invalid_sse_json_error(err: &serde_json::Error, data: &str) -> ProviderError {
    ProviderError::Stream(format!("invalid SSE JSON: {err}; data: {data}"))
}

pub struct SseEventStream<S, P> {
    core: SseStreamCore<S>,
    parser: P,
    pending_events: VecDeque<ProviderEvent>,
}

impl<S, P> SseEventStream<S, P> {
    pub fn new(inner: S, parser: P) -> Self { ... }
}

impl<S, P> Stream for SseEventStream<S, P>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
    P: FrameParser,
{
    type Item = Result<ProviderEvent, ProviderError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> { ... }
}
```

三个 provider 迁移：
- `openai/stream.rs`：提取 `OpenaiParser` 实现 `FrameParser`；`pub type OpenaiStream<S> = SseEventStream<S, OpenaiParser>;` 并保留 `OpenaiStream::new(inner)` 构造方法（或薄包装 struct）。
- `openai/responses/stream.rs`：提取 `ResponsesParser` 实现 `FrameParser`；保留现有 `ResponsesStream::new(inner)` 公共入口。
- `anthropic/stream.rs`：提取 `AnthropicParser` 实现 `FrameParser`；`parse_frame` 改为返回 `Result<Vec<ProviderEvent>, ProviderError>`，在 `message_delta` 同时携带 `usage` 和 `stop_reason` 时直接返回 `vec![Usage, Stop]`，删除 `pending_stop` 字段与 drain 分支。
- 三处 JSON 解析错误统一调用 `sse::invalid_sse_json_error(&e, &frame.data)`。

### 3.3 跨 crate 常量单源化

| 常量 | 唯一真源 | 替换的副本 |
|---|---|---|
| `DEFAULT_MAX_IMAGE_DIMENSION = 2048` | `yi_agent_core::agent::DEFAULT_MAX_IMAGE_DIMENSION` | `yi-agent-tools/src/image_prep.rs:23` 改为 `pub use yi_agent_core::agent::DEFAULT_MAX_IMAGE_DIMENSION;`；`runtime/config.rs:94` 改为 `pub const MAX_IMAGE_DIMENSION_DEFAULT: u32 = yi_agent_core::agent::DEFAULT_MAX_IMAGE_DIMENSION;` |
| 图像尺寸上下界 `256 / 6000` | `yi_agent_core::agent::{MIN_CONFIGURABLE_IMAGE_DIMENSION, MAX_CONFIGURABLE_IMAGE_DIMENSION}` | `tools/image_prep.rs:25,27` 改为 `pub use`；`runtime/config.rs:96,98` 改为直接引用 core 常量 |
| 流/HTTP 超时 `300s` | `yi_agent_core::agent::DEFAULT_STREAM_TIMEOUT_SECS = 300` | `core/agent.rs:245`、`llm/anthropic/client.rs:17`、`llm/openai/client.rs:26` 统一引用 |
| Compaction budgets `20_000 / 12_000` | `yi_agent_core::compact::DEFAULT_COMPACT_{USER,TOOL}_BUDGET_TOKENS` | `runtime/config.rs:80,83` 改为直接引用 core 常量 |
| 20 MiB 图像上限 | `yi_agent_tools::image_prep::MAX_IMAGE_BYTES` | `app-server/src/server/rpc_io.rs:42` 改为 `use yi_agent_tools::image_prep::MAX_IMAGE_BYTES as IMAGE_READ_MAX_BYTES;` |
| Anthropic API version `"2023-06-01"` & auth headers | `yi_agent_llm::anthropic::client::DEFAULT_API_VERSION` + 公共 auth header helper（如 `auth.rs` 或 `client` 辅助函数） | `yi-agent-llm/src/probe.rs:103,106,107,322,325,326,508` 改用共享常量与 helper |

## 4. 非目标（Non-Goals）

- 不改动 `runtime/config.rs:107` 的 `combine_max_images`（已有 `usize`/`u32` 类型分层理由与 parity test）。
- 不改动 `settings/live_settings/sources.rs:487` 的 `default_value`（它不是 `Settings` 实例投影，而是未设置时的兜底表）。

## 5. 验证标准

- `yi-agent-runtime`、`yi-agent-web`、`yi-agent-app-server`、`yi-agent-llm`、`yi-agent-tools`、`yi-agent-core` 单测全绿。
- `just ci` 全绿。
