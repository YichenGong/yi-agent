# THINK 阶段空闲超时默认值调整为 300s（避免大文件写入触发 Provider Stalled）

日期：2026-12-03
状态：已确认（待入队实现）

## 1. 背景与现象

用户在大模型生成较大文件（调用 `write` / `edit` 等工具、参数体很大）时，经常在等待约 1 分钟后看到界面提示 `Provider stalled`，随后触发重试甚至连续重试失败。模型本身并没有停滞，仍在正常生成工具参数，只是客户端提前判定上游已卡死。

## 2. 根因（实测证据）

### 2.1 客户端两层超时不对齐

- HTTP 层（`yi-agent-llm`）：`openai/client.rs` 与 `anthropic/client.rs` 的 `DEFAULT_TIMEOUT_SECS = 300`，使用 `reqwest` 的 `read_timeout(300s)`（每次读到字节即重置）。
- Agent 核心层（`yi-agent-core`）：`AgentConfig::default().think_idle_timeout` 为 `Some(Duration::from_secs(60))`（`yi-agent-rs/crates/yi-agent-core/src/agent.rs:231`）。
- 累加器 `accumulate_provider_stream` 按「相邻两个 `ProviderEvent` 的间隔」计空闲时间；若 60s 内没有收到任何 SSE 事件，即返回 `StopReason::Stalled` → `RetryCause::IdleStall` → UI 展示 `Provider stalled`，并丢弃当前流后发起重试。

### 2.2 上游网关对大 `tool_call` 参数整块缓冲（实测）

2026-12-03 使用本机配置的模型实测流式响应（`stream: true`）：

- `HORIZON-DeepSeek`（`/chat/completions`，40 行文件）：逐 token 流式下发 `tool_calls` 参数，共 482 个 chunk，最大帧间隔 0.90s。
- `HORIZON-GM-Neon`（`/responses`，400 行文件）：
  - 在 `response.output_item.added` 之后出现 **64.37s 完全静默**（无任何 SSE 帧、无 heartbeat），随后在 +72.98s 一次性下发 `response.function_call_arguments.delta`（单个事件 `len=24103` 字节，总计 `arg_deltas=1`）。
- `HORIZON-GM-Neon`（`/chat/completions`，120 行文件）：
  - 同样在思考后 **22.14s 完全静默**，随后一次性下发单个 `tc_chunk #1`（`len=6247` 字节，`tc_chunks=1`）。

结论：部分上游模型/网关在生成完整 JSON 工具参数期间**不流式分片下发**，而是在服务端攒齐整个参数后一次性吐出单帧。写入较大文件时，该静默窗口很容易超过 60s，导致客户端的 60s `think_idle_timeout` 误判为 `Provider stalled`，把已经生成了一分钟的结果整段丢弃并重试，重试后再次撞到同一个 60s 阈值。

## 3. 设计方案

### 3.1 核心改动

将 `AgentConfig::default().think_idle_timeout` 从 `Some(Duration::from_secs(60))` 调整为 `Some(Duration::from_secs(300))`，与 HTTP 层的 `DEFAULT_TIMEOUT_SECS = 300`（`read_timeout`）保持一致。

- **不变的部分**：
  - `AgentConfig.think_idle_timeout` 字段类型仍为 `Option<std::time::Duration>`，外部仍可按需覆盖（如测试用 50ms/500ms，或显式设为 `None`）。
  - `think_stall_retry_limit`（默认 3）、`think_stall_backoff_base`（默认 2s）、`StopReason::Stalled`、`RetryCause::IdleStall` 以及整个退避重试语义保持不变。
  - HTTP 层 `DEFAULT_TIMEOUT_SECS = 300` 保持不变。
  - 用户中途点击 Stop 仍立即取消（`accumulate_provider_stream` 参与 `cancel_token.cancelled()` 竞速，不受空闲阈值变大影响）。
  - 真正挂死的连接仍会在 300s 时由空闲检测兜底，不会无限挂起。

### 3.2 不做什么（明确边界）

- 不改 SSE 解析或协议层（上游确实在静默期未发任何字节，无法通过解析器续期）。
- 不新增用户配置项或 UI 设置开关（先用合理的 300s 默认值消除误报，避免增加配置负担）。
- 不调整重试次数、退避策略或错误提示文案。

## 4. 变更清单

1. `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
   - `AgentConfig::default()`：`think_idle_timeout` 由 `Duration::from_secs(60)` 改为 `Duration::from_secs(300)`，更新该处注释说明与 HTTP 层 300s `read_timeout` 对齐及网关整块缓冲大工具参数的背景。
   - 同步更新测试注释中提到的 `60s default` 为 `300s default`。
   - 新增单元测试 `default_think_idle_timeout_matches_300s_http_read_timeout`，断言 `AgentConfig::default().think_idle_timeout == Some(Duration::from_secs(300))`。
2. `docs/project-management/yi-agent-core.md`
   - 在 `THINK 阶段空闲停滞退避重试` 条目中补充 `think_idle_timeout` 默认 300s 及新增单测判据。
3. `docs/project-management/yi-agent-llm.md`
   - 将「超时语义改为『无输出才计时』」条目中的 `think_idle_timeout(60s)` 同步更新为 `think_idle_timeout(300s)`。

## 5. 验证要求

- 红绿验证：先写 `default_think_idle_timeout_matches_300s_http_read_timeout`，确认在改默认值前失败（实际 60s vs 期望 300s），改完后通过。
- 在 `yi-agent-rs/` 下执行 `cargo fmt --all` 和 `just ci`，确认 24 道门禁全绿。
