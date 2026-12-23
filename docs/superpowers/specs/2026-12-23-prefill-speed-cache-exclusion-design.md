# Prefill 速度扣减缓存命中口径设计

## 1. 背景与问题

当前桌面端推理面板（`InferencePanel`）展示的 `Prefill` 速度（`prefillTokPerSec`）存在两类失真：

1. **未统一扣减缓存命中 token（`cache_read_input_tokens`）**：
   - 后端 `emit_inference_completed`（`yi-agent-rs/crates/yi-agent-core/src/agent.rs:3257`）直接上报 provider 原始 `usage.input_tokens`，遥测协议 `Notification::InferenceCompleted`（`yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs:777-796`）不含缓存字段。
   - **OpenAI 系（Chat Completions / Responses）**：`usage.input_tokens` 包含已命中缓存的 `cached_tokens`（`input_tokens_exclude_cache = false`），导致高缓存命中时 prefill 速度严重虚高。
   - **Anthropic 原生通道**：`usage.input_tokens` 不含 `cache_read_input_tokens`，但也不含 `cache_creation_input_tokens`（`input_tokens_exclude_cache = true`）。首次写缓存时 `cache_creation_input_tokens` 实际参与了 prefill 计算却未被计入，导致速度偏低；而当 `input_tokens == 0` 时，前端 `positiveFinite(0)` 回退到全量 `prefillEst`，又变成虚高。
2. **首字到达时的估算预览失真**：
   - 首字到达时（`desktop/src/lib/inferenceTelemetry.ts:367-379`），前端用后端全量 prompt 估算 `prefillEst` 除以客户端等待时长来预览 `prefillTokPerSec`。由于调用结束前尚不知缓存命中情况，长对话里首字刚到会先显示一个虚高速度，结算后再回落。

## 2. 目标与边界

### 目标

- **统一 prefill token 分子口径**：prefill 速度的分子严格等于「本次请求实际需要 prefill 计算的未命中缓存 token 数」，即：
  $$\text{uncached\_prefill\_tokens} = \text{prompt\_total\_tokens} - \text{cache\_read\_input\_tokens}$$
  - OpenAI 系（`input_tokens_exclude_cache == false`）：`input_tokens - cache_read_input_tokens`
  - Anthropic 原生（`input_tokens_exclude_cache == true`）：`(input_tokens + cache_read + cache_creation) - cache_read = input_tokens + cache_creation`
- **100% 命中缓存时跳过更新**：当 `uncached_prefill_tokens == 0` 时，不更新 `prefillTokPerSec`，保留该会话上一次有效测得的速度（若此前从未测得则保持 `null`），且**禁止**回退到 `prefillEst`。
- **仅在拿到真实 usage 后更新 prefill 速度**：取消首字到达时用 `prefillEst` 预览 `prefillTokPerSec` 的逻辑；只有 `thread/inference/completed` 携带真实 usage 且 `ttft_ms > 0`、`prefill_tokens > 0` 时才更新 `prefillTokPerSec`。

### 非目标

- 不改变 `ttft_ms` 的计时起止点定义（仍为服务端从请求发出到首个非空增量）。
- 不改变 `decode` 速度计算、`prefillMs` 耗时累计、`TokenUsage::prompt_total_tokens()` 的上下文占用口径。
- 不改动 TUI 状态栏（TUI 不消费 `InferenceCall*` 遥测）。
- 不改动 `InferencePanel` 的视觉布局与文案（无读数时继续展示既有的「待测」状态）。

## 3. 详细设计

### 3.1 后端：`TokenUsage::uncached_prefill_tokens`

在 `yi-agent-rs/crates/yi-agent-core/src/provider.rs` 的 `TokenUsage` 上新增方法：

```rust
/// 本次请求实际需要 prefill 计算的 token 数（总 prompt 长度减去缓存读取命中）。
///
/// - OpenAI 系（`input_tokens_exclude_cache == false`）：
///   `prompt_total_tokens() == input_tokens`，减去 `cache_read_input_tokens`
///   得到未命中缓存的新增 prefill token 数。
/// - Anthropic 原生（`input_tokens_exclude_cache == true`）：
///   `prompt_total_tokens() == input_tokens + cache_read + cache_creation`，
///   减去 `cache_read_input_tokens` 得到 `input_tokens + cache_creation`
///   （写入缓存的 token 同样需要本次 prefill 计算）。
pub fn uncached_prefill_tokens(&self) -> u32 {
    self.prompt_total_tokens()
        .saturating_sub(self.cache_read_input_tokens.unwrap_or(0))
}
```

使用 `saturating_sub` 防止异常 provider 上报 `cache_read > input_tokens` 时发生下溢，下溢保护结果为 `0`。

### 3.2 事件与线协议扩展

在 `AgentEvent::InferenceCallCompleted`（`yi-agent-rs/crates/yi-agent-core/src/agent.rs`）和 `Notification::InferenceCompleted`（`yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`）中新增字段：

- Rust 字段：
  ```rust
  #[serde(default, skip_serializing_if = "Option::is_none")]
  #[ts(type = "number")]
  prefill_tokens: Option<u64>,
  ```
- 赋值位置：`emit_inference_completed`（`agent.rs`）
  ```rust
  prefill_tokens: usage.map(|u| u64::from(u.uncached_prefill_tokens())),
  ```
- 语义与兼容性：
  - 保留既有 `input_tokens: Option<u64>` 字段含义不变，避免影响任何消费原始 input 计数的逻辑。
  - 当 provider 上报了 usage 且 100% 命中缓存时，`prefill_tokens` 为 `Some(0)`，序列化到 JSON 为 `"prefill_tokens": 0`（明确区分于「未上报 usage」的省略/`undefined`）。
  - 通过 `cargo nextest run --all-features -p yi-agent-app-server export_bindings` 重新生成 `desktop/src/lib/generated/Notification.ts`，确保 `just bindings-check` 通过。

### 3.3 桌面端遥测计算

1. **通知路由**（`desktop/src/hooks/useNotificationRouter.ts`）：
   - 在 `thread/inference/completed` 分支将 `prefill_tokens` 透传到 `store.onCallCompleted`：
     ```ts
     ...(n.params.prefill_tokens !== undefined
       ? { prefillTokens: n.params.prefill_tokens }
       : {}),
     ```
2. **首字到达逻辑**（`desktop/src/lib/inferenceTelemetry.ts` 的 `onDelta`）：
   - 移除首字到达时用 `state.currentPrefillEst / (elapsedMs / 1000)` 写入 `state.prefillTokPerSec` 的代码。
   - 保留 `state.lastTtftMs = elapsedMs` 的即时记录（结算时仍由服务端 `ttftMs` 覆盖）。
3. **结算逻辑**（`desktop/src/lib/inferenceTelemetry.ts` 的 `onCallCompleted`）：
   - `CallCompletedPayload` 新增 `prefillTokens?: number | null`。
   - 仅当 `!aborted` 时尝试更新 `prefillTokPerSec`：
     ```ts
     const rawPrefillTokens =
       payload.prefillTokens !== undefined
         ? payload.prefillTokens
         : payload.inputTokens;
     const prefillTokens = positiveFinite(rawPrefillTokens);
     if (
       ttftMs != null &&
       Number.isFinite(ttftMs) &&
       ttftMs > 0 &&
       prefillTokens != null
     ) {
       const rate = prefillTokens / (ttftMs / 1000);
       if (Number.isFinite(rate)) {
         state.prefillTokPerSec = rate;
       }
     }
     ```
   - 行为矩阵：
     | 场景 | `prefillTokens` | `inputTokens` | `prefillTokPerSec` 结果 |
     |---|---|---|---|
     | 新后端正常有未命中 prefill | `1200` | `5000` | 更新为 `1200 / (ttftMs / 1000)` |
     | 新后端 100% 命中缓存 | `0` | `5000` | 跳过更新，保持上次有效值（或 `null`） |
     | 新后端本次无真实 usage | `null` | `null` | 跳过更新，不回退 `prefillEst` |
     | 旧后端未发 `prefill_tokens` | `undefined` | `1200` | 兼容回退为 `1200 / (ttftMs / 1000)` |
     | 调用被中断（`aborted: true`） | 任意 | 任意 | 跳过更新，保持上次有效值 |

## 4. 验证策略

- **Rust 单元测试**：
  - `yi-agent-core`：`TokenUsage::uncached_prefill_tokens` 覆盖 OpenAI/Anthropic 各种缓存组合、100% 命中、下溢保护；`InferenceCallCompleted` 事件携带正确的 `prefill_tokens`。
  - `yi-agent-app-server`：`Notification::InferenceCompleted` 序列化/透传 `prefill_tokens`（含 `Some(0)` 与 `None`），并运行 `export_bindings` 验证 TS 绑定同步。
- **Desktop 单元测试**：
  - `desktop/src/lib/inferenceTelemetry.test.ts`：覆盖首字不提前估算、结算按 `prefillTokens` 计算、100% 命中缓存（`prefillTokens: 0`）跳过更新、缺失 usage 不回退 `prefillEst`、旧后端 `inputTokens` 兼容。
- **CI 门禁**：
  - 在 `yi-agent-rs/` 下跑 `cargo fmt --all` 和 `just ci` 全绿；在 `desktop/` 下跑 `npm test` 和类型检查全绿。
