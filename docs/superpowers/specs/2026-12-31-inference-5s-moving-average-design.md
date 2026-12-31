# 推理速度可视化：5 秒滑动窗口（不足 5 秒按实际窗口）设计

## 1. 背景与问题

当前桌面端「推理速度可视化」（`InferenceTelemetryStore`）在流式解码阶段的实时 Decoding Speed 使用固定 1 秒滑动窗口（`LIVE_WINDOW_MS = 1000`），且首个增量到达时即以 `首帧估算 token / 1.0s` 计算并锁定显示 1 秒：

1. **首秒显著偏低**：流式输出通常是每帧 1–2 个 token，首帧到达瞬间除以固定 1 秒会显示 `0.25 ~ 1.34 tok/s`，并持续锁定 1 秒；对短思考段（如 2 秒）近一半时间显示失真低值。
2. **稳态边界抖动偏大**：1 秒短窗在慢速流（约 15–20 tok/s）下受窗口边界单 token 截断和网络包抖动影响较大，中文长输出稳态实时读数常偏低 1.4%–9%。

本次改动将流式解码阶段的实时测速升级为 **5 秒滑动窗口移动平均**，并在解码初期不足 5 秒时按实际已过窗口长度做分母，同时保持每 1 秒刷新一次界面展示值。

## 2. 范围与非目标

### 范围
- 适用于所有启用「推理速度可视化」的会话与模型（通用能力，不限 CES Demo 开关）。
- 仅修改前端遥测状态存储 `desktop/src/lib/inferenceTelemetry.ts` 及其单元测试 `desktop/src/lib/inferenceTelemetry.test.ts`。

### 非目标
- **不改调用结算口径**：`onCallCompleted` 仍按服务端真实 `usage.output_tokens / (decodeMs / 1000)` 结算，不接入板卡 `/metrics` 接口。
- **不改后端、协议与 UI 布局**：`InferencePanel.tsx`、`MainLayout.tsx`、`notificationRouter.ts` 及 Rust 侧零改动；`decodeTokPerSec` 的展示兜底链仍为 `liveTokPerSec ?? turnAvgTokPerSec ?? lastDecodeTokPerSec`。
- **不改 token 启发式估算系数**（ASCII `0.25` / 非 ASCII `0.67`）与单帧突发过滤阈值（`MAX_LIVE_DELTA_TOKENS = 128`）。

## 3. 核心设计

### 3.1 常量定义

在 `desktop/src/lib/inferenceTelemetry.ts` 中定义/更新：

- `LIVE_WINDOW_MS = 5000`（原为 `1000`）：滑动窗口最大长度 5 秒。
- `MIN_LIVE_WINDOW_MS = 500`（新增导出常量）：最小预热时长 500 毫秒，避免首帧时刻除以 0 或极短时长产生假尖峰。
- `LIVE_RATE_REFRESH_INTERVAL_MS = 1000`（保持不变）：界面实时数字每 1 秒刷新一次。
- `SAMPLE_INTERVAL_MS = 500`（保持不变）：波形每 500 毫秒采样一次。

### 3.2 状态扩展

在 `ThreadState` 中新增字段：

```ts
/** 本次调用首个有效（非 burst）增量到达的单调时间戳，用于计算不足 5s 时的实际窗口长度。 */
decodeStartedAt: number | null;
```

生命周期管理：
- `createThreadState` 初始化为 `null`。
- `onTurnStarted`、`onTurnCompleted`、`onCallStarted`、`onCallCompleted` 一律重置为 `null`（与 `arrivals = []` 同步清理，确保跨调用/跨回合零串扰）。
- `onDelta` 中，仅在 `!isBurstDelta`（有效非突发增量进入 `arrivals`）且 `state.decodeStartedAt === null` 时设为 `now`。

### 3.3 速率计算（`computeLiveRate`）

`pruneArrivals(state, now)` 保持语义不变，仅窗口长度随 `LIVE_WINDOW_MS` 变为 `5000ms`（保留 `a.ts > now - 5000` 的记录）。

`computeLiveRate(state, now)` 按以下顺序判定：

1. 若 `state.arrivals.length === 0` 或 `state.decodeStartedAt === null`，返回 `null`。
2. 过期判定：取最近一条增量 `last = state.arrivals[state.arrivals.length - 1]`，若 `now - last.ts > LIVE_WINDOW_MS`（超过 5 秒无增量），返回 `null`。
3. 预热判定：`elapsedMs = now - state.decodeStartedAt`，若 `elapsedMs < MIN_LIVE_WINDOW_MS`（不足 500ms），返回 `null`。
4. 有效窗口长度：`windowMs = Math.min(elapsedMs, LIVE_WINDOW_MS)`。
   - `500ms <= elapsedMs < 5000ms` 时，分母为实际已过窗口秒数 `elapsedMs / 1000`；
   - `elapsedMs >= 5000ms` 时，分母封顶为 `5.0` 秒。
5. 求和窗口内 `arrivals` 的估算 token 数 `tokens`，计算 `rate = tokens / (windowMs / 1000)`；若 `Number.isFinite(rate)` 返回 `rate`，否则返回 `null`。

### 3.4 展示节流（`resolveDisplayedLiveRate`）

保持既有 1 秒节流机制不变：
- 当 `computeLiveRate(state, now)` 为 `null`（包括 < 500ms 预热期或 > 5000ms 过期）时，清空 `displayedLiveTokPerSec` 与 `lastLiveRateUpdateTs` 并返回 `null`。界面通过 `liveTokPerSec ?? turnAvgTokPerSec ?? lastDecodeTokPerSec` 兜底展示，不会闪空，也不再出现首秒 `0.25 tok/s`。
- 满 500ms 首次拿到非 `null` 的实时速率时立即展示，并记录 `lastLiveRateUpdateTs = now` 与 `lastDecodeTokPerSec = raw`。
- 此后每满 `LIVE_RATE_REFRESH_INTERVAL_MS`（1000ms）刷新一次展示值。
- `onCallCompleted` 立即清空 `arrivals`、`decodeStartedAt`、`displayedLiveTokPerSec`、`lastLiveRateUpdateTs`，切回真实 usage 结算值。

### 3.5 波形采样（`pushSampleIfDue`）

`pushSampleIfDue` 复用 `computeLiveRate(state, now)`：
- 若 `now - state.lastSampleTs < SAMPLE_INTERVAL_MS`，直接返回。
- 若 `computeLiveRate(state, now)` 返回 `null`（例如处于前 500ms 预热期），**直接返回，不推入 `0` 样本且不推进 `lastSampleTs`**，避免在波形起点画出无依据的 0 值深谷；一旦满 500ms 且采样间隔已到，首个波形点即落为真实预热后速率。

## 4. 边界条件与行为矩阵

| 场景 | 行为 |
|---|---|
| 首次增量到达（`elapsed = 0`）至 `< 500ms` | `phase` 仍立即切为 `decode`、TTFT 正常记录、瀑布流正常输出；`liveTokPerSec` 为 `null`；波形不补 0 |
| `elapsed` 达到 `500ms` | 立即输出首个实时速率 `tokens / 0.5`，随后按 1s 节奏刷新 |
| `500ms < elapsed < 5000ms` | 分母随 `elapsedMs` 线性增长，实时展示该段实际窗口均速 |
| `elapsed >= 5000ms` | 稳定在 5 秒滑动窗口移动平均，旧于 `now - 5000ms` 的增量滑出 |
| 流式暂停 `> 5000ms` | 窗口过期，`liveTokPerSec` 归空（UI 兜底上次有效速度）；恢复后继续按 5 秒窗平滑计算 |
| 短调用（解码总耗时 `< 500ms`） | 流式期不展示假尖峰；`onCallCompleted` 仍按权威 `outputTokens / decodeMs` 正常结算 |
| 单帧超大突发（`> 128` 估算 token） | 不入 `arrivals`、不设置 `decodeStartedAt`，不影响实时速度与波形，瀑布流照常显示 |

## 5. 验证策略

在 `desktop/` 下执行单元测试 `npm test -- src/lib/inferenceTelemetry.test.ts` 与类型检查 `npx tsc --noEmit`，重点覆盖：
1. 预热期（`< 500ms`）`liveTokPerSec` 为 `null` 且波形不落 0 点；
2. 不足 5 秒窗口（`500ms`、`1500ms`、`3000ms` 等）按实际已过时长做分母；
3. 满 5 秒后封顶 5 秒窗口并滑出过期增量；
4. 展示值在首个有效值后每 1 秒刷新一次；
5. 超过 5 秒无增量时窗口过期清空；
6. 短调用（`< 500ms`）结算、跨调用重置 `decodeStartedAt`、burst 过滤与 buffered-burst 保护全部通过。
