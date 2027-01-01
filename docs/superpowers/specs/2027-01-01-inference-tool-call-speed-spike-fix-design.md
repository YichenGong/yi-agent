# 推理速度可视化在 Tool Call 期间异常飙高修复设计

**日期：** 2027-01-01
**范围：** `desktop/src/lib/inferenceTelemetry.ts`、`desktop/src/hooks/notificationRouter.ts` 及对应单元测试

---

## 1. 背景与根因

用户反馈开启「推理速度可视化」后，在模型调用 tool call 时，状态栏与推理面板显示的 Decode 速度（`tok/s`）会异常偏高，波形图被单个峰值压扁。

### 1.1 已排除的假设

经逐层审计前后端链路，**工具执行结果（`ToolOutputDelta`）不会混入 Decode 统计**：

- 后端 `yi-agent-app-server/src/translate.rs` 为每个 `agentMessage` 与 `toolCall` 分配单调递增且互不冲突的 `item_id`，`ToolOutputDelta` 携带工具卡片的 `item_id`。
- 前端 `desktop/src/hooks/notificationRouter.ts` 仅将活跃 `agentMessage` 的 `item/delta` 送入 `store.onDelta(..., "text", ...)`；`toolCall` 的 `item/delta` 与 `item/completed` 均不会进入遥测。
- 后端 `yi-agent-core/src/agent.rs` 在 provider 流结束、进入工具循环前即发出 `InferenceCallCompleted`，工具执行耗时走独立计时器（`ToolCallTiming`）。

### 1.2 实测复现与真实根因

使用本机 `HORIZON-DeepSeek`（OpenAI Chat Completions 协议）进行真实流式对比测试，稳定复现了异常飙高：

| 测试场景 | `ttft_ms` | `decode_ms` | 服务端 `output_tokens` | 流式可见估算 tokens | 比值 (`output / streamed`) | 现有 `isBufferedBurstCall` | 界面显示结算速率 |
|---|---:|---:|---:|---:|---:|---|---|
| 纯文本基线（真实速度） | 599 ms | 485 ms | 156 | 193.5 | 0.81× | 未拦截 | **322 tok/s**（准确） |
| 长参数 `write` tool call | 666 ms | 1296 ms | 382 | 256.0 | 1.49× | 未拦截 | **295 tok/s**（准确） |
| 短参数 `bash` tool call（4/5 次漏网） | 481–1581 ms | 58–73 ms | 38–40 | 4.5–6.8 | **5.93×–8.4×** | **漏网** | **549–657 tok/s**（约 2× 虚高） |
| 短参数 `bash` tool call（极短尾帧） | 882 ms | 1.5 ms | 38 | 4.5 | 8.4× | 仅勉强命中 `<50ms` | 原始 **24,677 tok/s** |
| 并行 3 个短 `bash` tool call | 625 ms | 159 ms | 92 | 13.5 | **6.81×** | **漏网** | **577 tok/s**（约 1.9× 虚高） |
| 隐藏思考 + 短 tool call（理论/实测模拟） | 8000 ms | 400 ms | 3100 | 110.0 | **28.2×** | **漏网** | **7,750 tok/s** |

由此定位出 4 个具体缺陷：

1. **结算口径错配与拦截条件过窄（主因）**
   - 后端 `decode_ms = total_ms - ttft_ms`，`ttft_ms` 在首个可见流式分片（`TextDelta` / `ToolUseStart` / `ToolUseDelta` / `ReasoningDelta`）才打点。
   - 服务端解析工具调用时必须先在内部生成并缓冲约 30+ 个工具模板/函数名 token 才发出首帧 `ToolUseStart`；此外，当模型存在未流式下发的隐藏思考（如 `redacted_thinking`、`display:"omitted"`、无 summary 的加密 reasoning）时，思考耗时也会全部落进 `ttft_ms`。
   - 结算时 `output_tokens` 包含全部未流式 token，分母 `decode_ms` 却只剩最后吐参数的一小段尾帧时间。
   - 现有 `isBufferedBurstCall` 仅拦截 `decodeMs < 50 && outputTokens > 32` 或单帧 `> 128` 且 `decodeMs < 1000`，导致：
     - `decodeMs = 58–160ms` 的短/并行 tool call 以及隐藏思考 + tool call 全部漏网；
     - `decodeMs < 50ms` 且 `outputTokens <= 32`（如 `32 tok / 40ms = 800 tok/s`）也会漏网。
   - **为何恰好在工具执行期间可见**：LLM 刚吐完工具调用结算后，`onCallCompleted` 清空实时滑动窗口（`liveTokPerSec = null`），紧接着进入 `phase = "tool"`；整个工具执行期，界面展示 `liveTokPerSec ?? turnAvgTokPerSec ?? lastDecodeTokPerSec`，恰好把刚才那个失真的结算值钉在屏幕上。

2. **多帧连续突包绕过实时窗口保护（次因）**
   - `onDelta` 只检查单帧 `tokens > MAX_LIVE_DELTA_TOKENS (128)`。若上游把缓冲的工具参数拆成多帧、每帧 ≤ 128 估算 token 在极短时间内刷出，会绕过过滤，被 500ms 预热分母（`MIN_LIVE_WINDOW_MS`）放大到数千 tok/s。

3. **未结算的瞬时速率污染跨回合兜底值**
   - `resolveDisplayedLiveRate` 每次刷新都会直接覆盖 `state.lastDecodeTokPerSec`。一旦某次调用出现实时突包并随后被中断（`aborted`）或结算被突包守卫拦截，该虚高值会永久残留在 `lastDecodeTokPerSec` 中。

4. **回合结束与调用序号边界不严**
   - `onTurnCompleted` 将 `state.callCompleted` 重置为 `false`，导致回合结束后迟到的 `decodeDelta` 能重新打开实时窗口并把 `phase` 翻回 `"decode"`。
   - 后端已在 `thread/inference/started`、`decodeDelta`、`completed` 上携带 `call_seq`，但前端路由与 store 丢弃了该字段，迟到帧可能串到新调用名下。

---

## 2. 设计方案

全部修改收敛在桌面端遥测层（`desktop/src/lib/inferenceTelemetry.ts` 与 `desktop/src/hooks/notificationRouter.ts`），不改变后端协议，不引入任何 `tok/s` 硬上限裁剪（真快流式模型如 2000 tok/s 不受影响）。

### 2.1 结算失真守卫升级（`isBufferedBurstCall`）

在 `ThreadState` 上新增 `callStreamedTokens: number`（在 `onCallStarted` / `onCallCompleted` / `onTurnStarted` / `onTurnCompleted` 归零），在 `onDelta` 中累加每一帧非空 delta 的 `estimateTokens(text)`（含 `text` / `reasoning` / `decode` 通道，不论是否被实时窗口排除）。

`isBufferedBurstCall` 签名扩展为：

```ts
function isBufferedBurstCall(
  outputTokens: number | null,
  decodeMs: number,
  callDeltaCount: number,
  callMaxDeltaTokens: number,
  callStreamedTokens: number,
): boolean
```

保留「绝不做 tok/s 硬上限裁剪」原则，满足以下任一条件即判定为失真调用（跳过更新 `tokPerSec` / `turnSum*` / `peakTokPerSec` / `prefillTokPerSec` / `samples` / `lastDecodeTokPerSec`，界面沿用上一次可信读数）：

1. **极小分母保护（收紧）**：`decodeMs < BURST_MIN_DECODE_MS`（50ms）即返回 `true`（取消原先 `outputTokens > 32` 的漏洞，50ms 以下时钟与网络抖动占比过高，不适合作为权威结算分母）。
2. **单帧超大突包（保留）**：`callDeltaCount > 0 && callMaxDeltaTokens > MAX_LIVE_DELTA_TOKENS && outputTokens > BURST_LARGE_DELTA_MIN_TOKENS && decodeMs < BURST_LARGE_DELTA_MAX_DECODE_MS`。
3. **流式可见量与服务端总量严重错配（新增）**：
   - 新增导出常量：
     - `BURST_MISMATCH_MIN_OUTPUT_TOKENS = 24`
     - `BURST_MISMATCH_MAX_RATIO = 2.5`
   - 当 `callDeltaCount > 0 && outputTokens >= BURST_MISMATCH_MIN_OUTPUT_TOKENS && callStreamedTokens > 0 && outputTokens / callStreamedTokens > BURST_MISMATCH_MAX_RATIO` 时返回 `true`。
   - **边界校验**：
     - 纯文本基线（比值 0.81×）、长参数 `write` 工具调用（比值 1.49×）、真快流式模型 `fast-chip` 2000 tok/s（比值 1.0×）全部放行；
     - 短参数 tool call（5.93×–8.4×）、并行短 tool call（6.81×）、隐藏思考 + tool call（28×）全部拦截；
     - `callDeltaCount === 0`（无流式分片的纯结算场景）不受规则 3 误伤（仍由规则 1 保护 `<50ms`）。

### 2.2 实时窗口多帧突包保护

新增导出常量：

- `LIVE_BURST_WINDOW_MS = 100`
- `MAX_LIVE_BURST_WINDOW_TOKENS = 256`

在 `onDelta` 中，除原有单帧 `tokens > MAX_LIVE_DELTA_TOKENS`（128）外，计算 `state.arrivals` 中时间戳在 `[now - LIVE_BURST_WINDOW_MS, now]` 内的累计 token 数 `recentTokens`：

- 若 `tokens > MAX_LIVE_DELTA_TOKENS || recentTokens + tokens > MAX_LIVE_BURST_WINDOW_TOKENS`，则将本帧判为 `isBurstDelta = true`（不计入 `arrivals`，不锚定 `decodeStartedAt`，不触发实时采样，但仍正常写入瀑布流与 `callStreamedTokens`）。
- **边界校验**：2000 tok/s 匀速流式模型（每 5ms 到达 10 token）在任意 100ms 闭区间内累计最多 210 token ≤ 256，完全不受影响；连续多帧 100–127 token 的参数突包在 100ms 内第 3 帧即被截住。

### 2.3 隔离未结算实时速率与会话兜底值

在 `ThreadState` 上新增 `callLastLiveTokPerSec: number | null`：

- 在 `onTurnStarted`、`onTurnCompleted`、`onCallStarted`、`onCallCompleted` 中清为 `null`。
- `resolveDisplayedLiveRate` 刷新展示值时写入 `state.callLastLiveTokPerSec = raw`，**不再写入 `state.lastDecodeTokPerSec`**。
- `state.lastDecodeTokPerSec` **仅**在 `onCallCompleted` 拿到有效、非 `aborted`、非 `bufferedBurst` 的结算值时更新。
- `snapshot()` 的 `decodeTokPerSec` 解析优先级调整为：
  `liveTokPerSec ?? state.callLastLiveTokPerSec ?? turnAvgTokPerSec ?? state.lastDecodeTokPerSec`
- **效果**：单次调用流式途中短暂停顿超 5s 仍由 `callLastLiveTokPerSec` 兜底不闪空；但一旦该次调用被中断或结算被突包守卫拒收，`callLastLiveTokPerSec` 清空，绝不污染后续回合与工具阶段的 `lastDecodeTokPerSec`。

### 2.4 回合结束与 `callSeq` 隔离

- `onTurnCompleted` 将 `state.callCompleted = true`（而非 `false`），防止回合结束后的迟到 `decodeDelta` 重新拉起实时窗口并把 `phase` 改回 `"decode"`。
- `CallStartedPayload`、`CallCompletedPayload` 增加可选字段 `callSeq?: number`，`onDelta` 增加可选第四参数 `callSeq?: number`（保持向后兼容，老调用方不传时行为不变）：
  - `ThreadState` 新增 `activeCallSeq: number | null`（在 `onCallStarted` 时记为 `payload.callSeq ?? null`，在 `onTurnStarted` / `onTurnCompleted` / `onCallCompleted` 时清为 `null`）。
  - `onDelta` 与 `onCallCompleted` 若收到 `callSeq != null` 且 `state.activeCallSeq != null` 且两者不等，直接丢弃该错配帧。
- `desktop/src/hooks/notificationRouter.ts` 在处理 `thread/inference/started`、`thread/inference/decodeDelta`、`thread/inference/completed` 时透传 `n.params.call_seq`。

---

## 3. 全局约束

- **不修改后端协议**，不新增 RPC 字段，兼容老版不传 `call_seq` 的测试与调用方。
- **不做任何 `tok/s` 硬上限裁剪**，确保 2000 tok/s 等真快流式模型测量不受损。
- **不破坏既有工具结果过滤逻辑**（`agentMessageIdsByThread` 保持原样）。
- 所有既有单测通过；原测试中用极短占位文本（如 `"normal chunk"` / `"hello"` 仅 1–3 个估算 token）搭配 `outputTokens: 200` 模拟正常流式结算的用例，需调整为合理长度的流式文本以符合真实调用口径。

---

## 4. 验收标准

1. `cd desktop && npm test -- src/lib/inferenceTelemetry.test.ts src/hooks/notificationRouter.test.ts` 全绿。
2. `cd desktop && npm run typecheck` 全绿。
3. 新增单测覆盖以下全部场景：
   - 短参数 tool call（如 40 outputTokens / 6.8 streamed / 65ms decodeMs）被结算守卫拦截，界面保持上一次正常速率。
   - 并行短 tool call（92 outputTokens / 13.5 streamed / 159ms decodeMs）被拦截。
   - 隐藏思考 + tool call（3100 outputTokens / 110 streamed / 400ms decodeMs）被拦截。
   - 极小分母（`decodeMs = 40ms, outputTokens = 32`）被拦截。
   - 长参数 `write` tool call（382 outputTokens / 256 streamed / 1296ms）与 2000 tok/s 真快流式模型（4000 outputTokens / 4000 streamed / 2000ms）照常精确结算。
   - 多帧 ≤ 128 token 的连续突包（如 9 帧 × 125 token 在 200ms 内到达）被实时窗口拦截，不产生数千 tok/s 峰值。
   - 被中断（`aborted`）或被拦截的调用不会通过 `lastDecodeTokPerSec` 残留历史高值。
   - `onTurnCompleted` 后迟到的 `decodeDelta` 不再重新激活 `"decode"` 阶段；错配 `callSeq` 的 `decodeDelta` / `completed` 被忽略。
