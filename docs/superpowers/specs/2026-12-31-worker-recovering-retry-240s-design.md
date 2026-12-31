# 503 `worker_recovering` 重试累计时长提升至 240s 设计文档

## 1. 背景与目标

前序设计（`docs/superpowers/specs/2026-12-30-clawbox-stream-resilience-design.md` §3.2）为网关 HTTP 503 `worker_recovering`（及 SSE 同码）建立了独立恢复等待策略：
- `worker_recovering_retries = 6`
- `worker_recovering_backoff_secs = [5, 10, 15, 20, 30, 30]`（名义累计 110s）
- `worker_recovering_max_delay_secs = 60`

在板端/网关 worker 重启耗时更长的场景下，110s 的累计恢复窗口仍可能提前耗尽，导致本可自动恢复的请求失败。

本设计的目标：
1. 仅针对 **`ProviderError::WorkerRecovering`**（HTTP 503 `error.code == "worker_recovering"` 与 SSE 同码），将默认重试累计时长从名义 **110s** 提升至 **240s**。
2. 引入硬累计等待上限 `worker_recovering_max_total_wait_secs`（默认 `240` 秒），防止在正向 jitter 或服务端持续返回较大 `Retry-After`（如 60s）时累计等待失控拉长（如 600s）。
3. 普通 HTTP 503（非 `worker_recovering`）与其他 5xx 维持现有共享重试预算（3 次、`[2, 4, 8]`s）不变；`AgentEvent::ProviderRetry` 与前端/RPC 协议保持不变。

## 2. 配置与默认值变更

位置：`yi-agent-rs/crates/yi-agent-core/src/agent.rs`（`AgentConfig`、`AgentConfig::default`、`Debug for AgentConfig`、`RetryPolicy`、`AgentConfig::retry_policy`）。

| 字段 | 类型 | 现值 | 新默认值 | 说明 |
|---|---|---|---|---|
| `worker_recovering_retries` | `u16` | `6` | **`10`** | 单轮 `think_phase` 内 `worker_recovering` 最大重试次数 |
| `worker_recovering_backoff_secs` | `Vec<u64>` | `vec![5, 10, 15, 20, 30, 30]` | **`vec![5, 10, 15, 20, 30, 30, 30, 30, 35, 35]`** | 10 项名义合计恰好 `240s`；前 4 次保持 5/10/15/20s 快速探测，中后期 30–35s 稳态轮询 |
| `worker_recovering_max_delay_secs` | `u64` | `60` | `60`（不变） | 单次退避硬上限（含 `Retry-After` 钳位） |
| `worker_recovering_max_total_wait_secs` | `u64` | 新增 | **`240`** | 单轮 `think_phase` 内 `worker_recovering` 累计退避等待硬上限（秒）；设为 `0` 等同禁用重试 |

## 3. 退避与累计时长决策

在 `yi-agent-core/src/agent.rs` 中保留现有 `worker_recovering_delay(...)`，新增纯函数 `worker_recovering_next_delay(...)` 统一处理次数上限与累计等待时长上限：

```rust
fn worker_recovering_next_delay(
    attempt: u16,
    max_retries: u16,
    waited: std::time::Duration,
    schedule: &[u64],
    max_delay_secs: u64,
    max_total_wait_secs: u64,
    retry_after_secs: Option<u64>,
    jitter_factor: f64,
) -> Option<std::time::Duration>
```

判定规则：
1. **次数门控**：若 `attempt == 0 || attempt > max_retries`，返回 `None`。
2. **累计时长门控**：令 `max_total = Duration::from_secs(max_total_wait_secs)`、`remaining = max_total.checked_sub(waited)`；若 `remaining` 为 `None` 或 `remaining.is_zero()`，返回 `None`。
   - 当 `max_total_wait_secs == 0` 时，`remaining` 为 0，直接返回 `None`（不重试）。
   - 当已累计等待达到上限（例如此前连续收到 4 次 `Retry-After: 60`，`waited == 240s`），下一次直接返回 `None`，终止本轮而不触发额外重试。
3. **单次延迟计算**：调用现有 `worker_recovering_delay(attempt, schedule, max_delay_secs, retry_after_secs, jitter_factor)`，保留 `±20%` jitter、`Retry-After` 下限与 `max_delay_secs` 单次上限语义。
4. **累计上限钳位**：返回 `Some(raw_delay.min(remaining))`，确保本次 sleep 完成后累计等待绝不超过 `max_total_wait_secs`。
   - 当单测配置 `worker_recovering_backoff_secs: vec![0, ...]` 且 `max_total_wait_secs > 0` 时，`raw_delay == 0`、`waited` 保持 0s，仍由 `worker_recovering_retries` 控制次数，保持与既有测试兼容。

## 4. `think_phase` 集成与可观测性

1. **状态追踪**：
   - `think_phase` 新增局部变量 `let mut worker_recovering_waited = std::time::Duration::ZERO;`，与 `worker_recovering_retries` 同生命周期（按单次 `think_phase` / 单轮 turn 隔离，不跨 turn 累积）。
   - 累计口径为**实际退避等待时长**（sleep 完成后累加 `worker_recovering_waited = worker_recovering_waited.saturating_add(delay)`），不受单次请求建连/首包耗时波动影响，且可确定性测试。
2. **双入口统一决策**：
   - `ConsumeOutcome::Drained`（SSE 中断 `StreamEnd::Failed(ProviderError::WorkerRecovering { retry_after_secs, .. })`）与 `ConsumeOutcome::Rejected`（HTTP 503 `ProviderError::WorkerRecovering { retry_after_secs, .. }`）两处均通过 `worker_recovering_next_delay(worker_recovering_retries.saturating_add(1), ...)` 决策：
     - 返回 `Some(delay)`：释放 `ProviderTurnLease`，`worker_recovering_retries += 1`，调用 `wait_for_worker_recovering(..., delay, worker_recovering_waited, &policy)`；若返回 `RetryWait::Retry`，累加 `worker_recovering_waited` 并 `continue`；若取消/通道关闭，返回 `ThinkOutcome::Stopped`。
     - 返回 `None`：预算（次数或累计时长）耗尽，不发射 `AgentEvent::ProviderRetry`，不消耗 `stall_retries`（`retryable_provider_error_cause(WorkerRecovering)` 保持返回 `None`），以原始 `ProviderError::WorkerRecovering` 终止该轮。
3. **事件与日志**：
   - `AgentEvent::ProviderRetry { attempt, max: policy.worker_recovering_retries, idle_secs: 0, cause: RetryCause::ServerError }` 字段与协议保持不变。
   - `wait_for_worker_recovering` 的 `tracing::warn!` 在原有 `turn`、`worker_recovering = true`、`attempt`、`max`、`delay_ms`、`delay_secs`、`retry_after_secs` 基础上，新增 `waited_ms = waited.as_millis() as u64` 与 `max_total_wait_secs = policy.worker_recovering_max_total_wait_secs`。

## 5. 测试验证计划

1. **默认值与既有测试更新**（`yi-agent-core/src/agent.rs`）：
   - 更新 `AgentConfig::default()` 断言：`worker_recovering_retries == 10`、`worker_recovering_backoff_secs == vec![5, 10, 15, 20, 30, 30, 30, 30, 35, 35]`、`worker_recovering_max_delay_secs == 60`、`worker_recovering_max_total_wait_secs == 240`。
   - 补齐显式构造 `AgentConfig` 的单测字段（`worker_recovering_max_total_wait_secs`）。
   - 更新依赖默认 `worker_recovering_retries` 的既有 `ProviderRetry.max` 断言（`6 -> 10`）。
2. **纯函数单测（`worker_recovering_next_delay`）**：
   - 默认序列在无 jitter（`1.0`）下连续 10 次恰好累计 `240s`，第 11 次返回 `None`。
   - 正向 jitter（`1.2`）下延迟被剩余累计预算钳位，最终总等待严格等于 `240s`，且预算用尽后立刻返回 `None`。
   - 网关持续返回 `Retry-After: Some(60)` 时，前 4 次各返回 `60s`（累计 `240s`），第 5 次返回 `None`（即使次数上限为 10）。
   - `max_total_wait_secs == 0` 时第 1 次即返回 `None`。
   - `backoff = [0]` 且 `max_total_wait_secs > 0` 时不误触时间上限，由 `max_retries` 封顶。
3. **异步集成单测（`think_phase`）**：
   - 在 `max_total_wait_secs` 较小的配置下（如 `worker_recovering_retries = 10`、`backoff = [1]`、`max_total_wait_secs = 1` 或 `0`），验证累计时长耗尽后直接以 `ProviderError::WorkerRecovering` 终止、不再发射多余 `ProviderRetry`、不消耗 `stall_retries`（覆盖 pre-stream 拒绝与 mid-stream SSE 失败）。

## 6. 范围界定（Non-Goals）

- 不调整普通 HTTP 503（非 `worker_recovering`）及其他 5xx 的重试策略。
- 不改动 `AgentEvent::ProviderRetry` 枚举或桌面端/TUI 展示文案。
- 不新增用户配置文件项或环境变量（保持 `AgentConfig` 代码级配置，与前序 §3.2 一致）。
