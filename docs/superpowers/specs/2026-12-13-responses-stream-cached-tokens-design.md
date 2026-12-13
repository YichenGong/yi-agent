# OpenAI Responses 流解析缓存 Token 字段设计

## 1. 背景与问题

在 `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs` 中，`usage_from(usage: &Value) -> TokenUsage`（第 291–313 行）目前只解析了 `input_tokens`、`output_tokens` 与 `output_tokens_details.reasoning_tokens`，没有解析缓存命中相关的 token 字段：

- `cache_read_input_tokens` 始终保持 `Default::default()` 带来的 `None`
- `cache_creation_input_tokens` 始终保持 `None`

而同 crate 的 Chat Completions 通道（`yi-agent-rs/crates/yi-agent-llm/src/openai/stream.rs:201-232`）早已同时支持 OpenAI 风格嵌套字段与网关透传的 Anthropic 风格顶层字段。

这一遗漏导致所有走 `/v1/responses` 通道的模型（例如 `HORIZON-GM-Neon`、`HORIZON-OG-*` 等）虽然上游服务端实际返回了 `usage.input_tokens_details.cached_tokens`，但客户端全链路（UI 状态栏、成本估算、`threads.db`、`turn_log`、subagent 聚合）观测到的缓存读取量始终为 `None`（展示为 0），形成客户端可观测性盲区。

## 2. 目标与非目标

### 目标

1. 在 `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs` 的 `usage_from()` 中补齐缓存 token 字段解析，使其与 Chat 通道（`openai/stream.rs:201-232`）保持语义一致：
   - `cache_creation_input_tokens`：读取 `usage.cache_creation_input_tokens`（兼容部分 OpenAI 兼容网关透传 Anthropic 风格字段；不存在时为 `None`）。
   - `cache_read_input_tokens`：优先读取顶层 `usage.cache_read_input_tokens`；缺失时回退读取 OpenAI Responses API 标准字段 `usage.input_tokens_details.cached_tokens`。
   - 当上述字段值为 `0` 时，保留为 `Some(0)`，与未上报（`None`）区分开（与 `openai/stream.rs` 及 `TokenUsage::merge_snapshot` 语义一致）。
   - `input_tokens_exclude_cache` 保持 `false`（OpenAI Responses 的 `input_tokens` 已包含缓存命中部分，不重复相加）。
2. 同时覆盖 `response.completed` 与 `response.incomplete` 两条复用 `usage_from()` 的事件路径。
3. 补齐单元测试，锁定 OpenAI Responses 标准字段、零值保留、字段缺失以及网关透传顶层字段的优先级行为。

### 非目标

- 不修改 `yi_agent_core::provider::TokenUsage` 结构体及其 `merge_snapshot` / `prompt_total_tokens` 逻辑。
- 不修改 `openai/stream.rs`（Chat 通道已实现）或 `anthropic/stream.rs`。
- 不修改下游存储（`threads.db`）、RPC 协议、TUI 或桌面前端组件（它们均已直接消费 `TokenUsage.cache_read_input_tokens` 与 `cache_creation_input_tokens`）。
- 不尝试消除上游模型服务端的隐式缓存尾部窗口行为（属上游服务端特性，不在客户端修复范围）。

## 3. 方案设计

修改 `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs` 中的 `usage_from(usage: &Value) -> TokenUsage`：

```rust
/// `response.usage` → `TokenUsage`。
///
/// - `reasoning_tokens` 取自 `output_tokens_details.reasoning_tokens`。
/// - 缓存字段对齐 Chat 通道（`openai/stream.rs`）：优先读取网关可能透传的
///   Anthropic 风格顶层字段 `cache_creation_input_tokens` / `cache_read_input_tokens`，
///   否则回退到 OpenAI Responses 标准字段 `input_tokens_details.cached_tokens`。
fn usage_from(usage: &Value) -> TokenUsage {
    let input_tokens = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let output_tokens = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let cache_creation_input_tokens = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    let cache_read_input_tokens = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .map(|v| v as u32)
        .or_else(|| {
            usage
                .get("input_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
                .map(|v| v as u32)
        });
    let reasoning_tokens = usage
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    TokenUsage {
        input_tokens,
        output_tokens,
        cache_creation_input_tokens,
        cache_read_input_tokens,
        reasoning_tokens,
        // OpenAI 的 `input_tokens` 已包含缓存命中，不是相加关系。
        input_tokens_exclude_cache: false,
    }
}
```

### 字段语义与边界条件

| 上游 `response.usage` 形态 | `cache_creation_input_tokens` | `cache_read_input_tokens` | `input_tokens_exclude_cache` |
|---|---|---|---|
| 仅有 `input_tokens` / `output_tokens` | `None` | `None` | `false` |
| `input_tokens_details: { cached_tokens: 13174 }` | `None` | `Some(13174)` | `false` |
| `input_tokens_details: { cached_tokens: 0 }` | `None` | `Some(0)` | `false` |
| `input_tokens_details: null` 或 `{}` | `None` | `None` | `false` |
| 顶层 `cache_creation_input_tokens: 50`, `cache_read_input_tokens: 200`（即使同时存在 `input_tokens_details.cached_tokens: 999`） | `Some(50)` | `Some(200)` | `false` |
| `response.incomplete` 附带 `input_tokens_details.cached_tokens` | `None` | `Some(N)` | `false` |

### 显式构造 `TokenUsage`

移除 `..Default::default()`，改为显式列出 `TokenUsage` 全部字段，与 `openai/stream.rs:224-232` 保持一致；今后若 `TokenUsage` 新增字段，编译器会强制提示同步检查 Responses 通道。

## 4. 验证与测试策略

在 `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/stream.rs` 的 `#[cfg(test)] mod tests` 中新增 4 个回归测试：

1. `parses_input_tokens_details_cached_tokens`：验证 `response.completed` 携带 `input_tokens_details.cached_tokens` 时正确产出 `cache_read_input_tokens == Some(13174)`、`cache_creation_input_tokens == None`、`input_tokens_exclude_cache == false`，以及 `cached_tokens == 0` 保留为 `Some(0)`。
2. `absent_input_tokens_details_leaves_cache_fields_none`：验证缺失 `input_tokens_details` 或其为 `null` / `{}` 时，两个缓存字段均为 `None`。
3. `anthropic_style_cache_fields_take_precedence_in_responses_usage`：验证网关透传顶层 `cache_creation_input_tokens` 与 `cache_read_input_tokens` 时正确解析并优先于 `input_tokens_details.cached_tokens`。
4. `incomplete_response_usage_parses_cached_tokens`：验证 `response.incomplete` 事件中的 `response.usage.input_tokens_details.cached_tokens` 同样被正确解析且在 `Stop` 之前发出。

### 门禁要求

- 开发过程中：`cd yi-agent-rs && just test-crate yi-agent-llm`
- 提交前：`cd yi-agent-rs && cargo fmt --all && just ci` 全绿
