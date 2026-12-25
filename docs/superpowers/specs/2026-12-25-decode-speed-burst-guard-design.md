# Decode 速度抗缓冲突发与 ToolUseStart 首字打点设计

## 1. 背景与问题

桌面端推理遥测面板（`InferencePanel`）与状态栏徽章在“较长的写文件工具调用（如 `write` / `edit`）突然一次性写完”时，会出现 Decode 速度飙升至 7000+ tok/s（正常约 200 tok/s）的严重失真，同时把波形图 Y 轴拉爆、`peakTokPerSec` 污染，并顺带把本次 `prefillTokPerSec` 拉崩。

### 根因

当上游 Provider / 网关对工具调用入参 JSON 做缓冲并在生成完毕后一次性（或极短时间内大块）下发时，前后端两套计算逻辑都会同时失真：

1. **后端 `first_token_at` 漏掉了 `ToolUseStart`**（`yi-agent-rs/crates/yi-agent-core/src/agent.rs:3298-3324`）：
   - `accumulate_provider_stream` 仅在收到 `TextDelta`、`ToolUseDelta`、`ReasoningDelta` 时调用 `mark_first_token`，忽略了 `ProviderEvent::ToolUseStart`。
   - 若上游在开始工具调用时发出 `ToolUseStart`，但把参数缓冲到最后才发 `ToolUseDelta`，整个参数生成时间会被算进 `ttft_ms`，导致 `decode_ms = total_ms - ttft_ms` 坍缩到几十/几百毫秒。
2. **后端与前端结算层缺少缓冲突发保护**（`desktop/src/lib/inferenceTelemetry.ts:404-488`）：
   - 即使上游连 `ToolUseStart` 也一并缓冲到最后才下发，`first_token_at` 仍只在最后整包到达时打点，真实 decode 时长在物理上已混入 `ttft_ms` 无法剥离。
   - 前端 `onCallCompleted` 仅检查 `decodeMs > 0`，直接用 `outputTokens / (decodeMs / 1000)` 算出 7000+ tok/s，并写入 `turnSumOutputTokens / turnSumDecodeMs`、`peakTokPerSec`、`lastDecodeTokPerSec` 与波形图 `samples`；同时用虚高的 `ttftMs` 覆写 `prefillTokPerSec`。
3. **前端实时滑动窗口无单帧突发防护，且窗口偏窄**（`desktop/src/lib/inferenceTelemetry.ts:155, 628-636`）：
   - `computeLiveRate` 使用 `LIVE_WINDOW_MS = 500` 固定除以 `0.5s`。当整包参数（如 3500 tokens）在单帧内到达时，直接算出 `3500 / 0.5 = 7000 tok/s`，立刻覆写展示值并压入波形采样。
   - 展示刷新节流本身是 `LIVE_RATE_REFRESH_INTERVAL_MS = 1000`，配 `500ms` 窗口会放大网络抖动与合帧毛刺。

## 2. 目标与边界

### 目标

- **能测准的尽量测准**：后端在收到 `ProviderEvent::ToolUseStart` 时即触发 `mark_first_token`，保住工具调用参数生成阶段的真实 `decode_ms`。
- **测不准的跳过失真更新**：前端识别明显的上游缓冲突发（burst）调用，与 100% 缓存命中跳过更新 Prefill 速率的策略一致，跳过本次失真的 Decode / Prefill 速率更新（不写入 `turnAvgTokPerSec`、`peakTokPerSec`、`lastDecodeTokPerSec`、`prefillTokPerSec` 与波形采样），保留本会话上一次有效读数。
- **实时窗口抗突发与平滑**：单帧估算 token 数超过突发阈值的巨包仍正常渲染到瀑布流（`waterfall`），但不污染实时速率窗口；实时滑动窗口 `LIVE_WINDOW_MS` 调整为 `1000ms` 以对齐 1s 刷新节流。
- **不依赖硬编码速率上限**：不通过“超过 N tok/s 就截断”的方式处理，确保未来真正高速流式推理（如 1000~3000+ tok/s）不被误伤。
- **无需修改前后端通信协议**：`protocol.rs` 与 `translate.rs` 保持不变。

### 非目标

- 不使用 `outputTokens / totalMs` 作为兜底 Decode 速度（`totalMs` 混入 Prefill 耗时，长上下文短输出时会严重拉低读数）。
- 不改变 `InferenceCallRecord` 的留存语义（每次调用仍记录进 `calls`，仅将其 `tokPerSec` 置 `null`）。
- 不影响瀑布流内容渲染、`outputTokens` 展示或 `decodeMs` / `prefillMs` / `toolMs` 客观耗时统计。

## 3. 详细设计

### 3.1 后端：`ToolUseStart` 触发 `mark_first_token`

位置：`yi-agent-rs/crates/yi-agent-core/src/agent.rs`（`accumulate_provider_stream`）

在 `accumulate_stream_guarded` 的事件回调中增加 `ProviderEvent::ToolUseStart` 分支：

```rust
ProviderEvent::ToolUseStart { .. } => {
    mark_first_token(&first_token_at, true);
}
```

模型开始输出工具调用（已有非空 id 与 name，经 provider 层校验后才会发出 `ToolUseStart`）意味着 Prefill 已完成、模型已产出首个输出 token。此后即便上游把 `ToolUseDelta` 缓冲到最后一次性下发，`decode_ms = total_ms - ttft_ms` 仍能准确覆盖整个工具参数生成耗时。

### 3.2 前端常量与单次调用流式形态追踪

位置：`desktop/src/lib/inferenceTelemetry.ts`

1. 调整/新增导出常量：
   - `LIVE_WINDOW_MS = 1000`（原 `500`，与 `LIVE_RATE_REFRESH_INTERVAL_MS = 1000` 对齐）。
   - `MAX_LIVE_DELTA_TOKENS = 128`：单帧 delta 估算 token 数的突发阈值（约 512 ASCII 字符或 191 中文字符）。正常流式每帧 1~10 tokens；整包缓冲写文件单帧通常数百至数千 tokens。
   - `BURST_MIN_DECODE_MS = 50`、`BURST_SMALL_WINDOW_MIN_TOKENS = 32`：极小分母整包判定阈值。
   - `BURST_LARGE_DELTA_MIN_TOKENS = 64`、`BURST_LARGE_DELTA_MAX_DECODE_MS = 1000`：巨包突发结算判定阈值。

2. 在 `ThreadState` 中新增单次调用流式特征字段（在 `createThreadState`、`onTurnStarted`、`onTurnCompleted`、`onCallStarted` 中重置为 `0`）：
   - `callDeltaCount: number`：本次调用收到的非空 delta 帧数。
   - `callMaxDeltaTokens: number`：本次调用收到的单帧最大估算 token 数。

### 3.3 前端实时窗口抗突发（`onDelta`）

位置：`desktop/src/lib/inferenceTelemetry.ts`

在 `onDelta` 中：

1. 计算 `const tokens = estimateTokens(text);`，无论是否为突发帧，均更新：
   - `state.callDeltaCount += 1;`
   - `state.callMaxDeltaTokens = Math.max(state.callMaxDeltaTokens, tokens);`
   - 照常推进 `phase`、`lastTtftMs`、`pushWaterfall`（瀑布流内容不受影响）。
2. 判断单帧突发：`const isBurstDelta = tokens > MAX_LIVE_DELTA_TOKENS;`
   - 非突发帧：照常 `state.arrivals.push({ ts: now, tokens })`、`pruneArrivals`、`pushSampleIfDue`。
   - 突发帧：**不压入 `state.arrivals`**，也不触发 `pushSampleIfDue`，仅执行 `pruneArrivals(state, now)`，避免实时速率与波形图在整包到达瞬间飙升。

### 3.4 前端结算层缓冲突发保护（`onCallCompleted`）

位置：`desktop/src/lib/inferenceTelemetry.ts`

新增纯辅助函数 `isBufferedBurstCall`：

```ts
function isBufferedBurstCall(
  outputTokens: number | null,
  decodeMs: number,
  callDeltaCount: number,
  callMaxDeltaTokens: number,
): boolean {
  if (outputTokens == null || !Number.isFinite(outputTokens) || outputTokens <= 0) {
    return false;
  }
  if (!Number.isFinite(decodeMs) || decodeMs <= 0) {
    return false;
  }
  // 极小分母整包：不足 50ms 结算超过 32 tokens，物理上必然经过缓冲。
  if (decodeMs < BURST_MIN_DECODE_MS && outputTokens > BURST_SMALL_WINDOW_MIN_TOKENS) {
    return true;
  }
  // 巨包突发：本次调用出现过 >128 tokens 的单帧缓冲包，且解码时长 < 1000ms、总输出 > 64 tokens。
  // 注：若后端通过 ToolUseStart 保住了真实 decodeMs（>= 1000ms），则不触发此分支，
  // 仍可算出准确的结算速率。
  if (
    callDeltaCount > 0 &&
    callMaxDeltaTokens > MAX_LIVE_DELTA_TOKENS &&
    outputTokens > BURST_LARGE_DELTA_MIN_TOKENS &&
    decodeMs < BURST_LARGE_DELTA_MAX_DECODE_MS
  ) {
    return true;
  }
  return false;
}
```

当 `onCallCompleted` 判定 `bufferedBurst === true` 时：

1. `tokPerSec` 强制为 `null`（不计入 `turnSumOutputTokens` / `turnSumDecodeMs`，不更新 `peakTokPerSec`）。
2. `settled` 强制为 `null`（不向波形图 `samples` 压入尖峰点，不覆写 `lastDecodeTokPerSec`，界面保留上次有效 Decode 读数）。
3. 跳过本次 `prefillTokPerSec` 更新（此时 `ttftMs` 吞掉了实际解码耗时，同样不可信，保留上次有效 Prefill 读数）。
4. `record` 照常记录进 `calls`（`tokPerSec: null`），`lastOutputTokens`、`prefillMs`、`decodeMs` 客观字段照常保留。
5. 结算末尾重置 `callDeltaCount = 0`、`callMaxDeltaTokens = 0`。

## 4. 验证策略

- **后端单元测试**（`yi-agent-rs/crates/yi-agent-core/src/agent.rs`）：
  - 构造仅先发 `ToolUseStart`、延迟后再一次性发大块 `ToolUseDelta` + `ToolUseEnd` + `Stop` 的 mock stream，断言 `InferenceCallCompleted` 的 `ttft_ms` 贴近 `ToolUseStart` 到达时刻，且 `decode_ms` 覆盖了延迟等待时间（不再坍缩为 0）。
- **前端单元测试**（`desktop/src/lib/inferenceTelemetry.test.ts`）：
  - 更新既有 `500ms` 滑动窗口断言至 `1000ms` 口径。
  - 新增用例：单帧巨型 `decode` delta（如 3500 tokens）到达时，瀑布流正常展示该内容，但 `liveTokPerSec` 不飙升、波形图不压入尖峰，且保留上次有效 `decodeTokPerSec`。
  - 新增用例：缓冲突发调用结算（`outputTokens: 3500, decodeMs: 500` 且经历单帧巨包；以及极小分母 `outputTokens: 500, decodeMs: 20`）时，`record.tokPerSec` 为 `null`，`turnAvgTokPerSec` / `peakTokPerSec` / `lastDecodeTokPerSec` / `prefillTokPerSec` / `samples` 均不被污染，保留前一次有效调用的读数。
  - 新增用例：当 `ToolUseStart` 保住了真实 `decodeMs`（如 `outputTokens: 3500, decodeMs: 17000` 且仅 1 帧大包）时，结算正常算出 `~205.9 tok/s`。
  - 新增用例：高速真流式调用（如 4000 tokens 分 400 帧在 2000ms 内到达，真实 2000 tok/s）不被误判，正常显示并结算 `2000 tok/s`。
- **全量校验**：
  - 后端：`cd yi-agent-rs && cargo fmt --all && just ci`
  - 前端：`cd desktop && npm test -- --run && npx tsc --noEmit`
