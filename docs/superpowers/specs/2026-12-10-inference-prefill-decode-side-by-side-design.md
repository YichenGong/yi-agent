# 推理速度面板 Prefill / Decode 并列展示与无空态设计

**日期**：2026-12-10
**范围**：桌面端前端（`desktop/src/`）

## 1. 背景与目标

当前推理速度可视化（实验开关 `inference_telemetry`）存在三项体验问题：

1. **阶段反复切换、Prefill 与 Decode 不并列**：侧边栏「推理速度」面板顶栏的阶段徽章在 `预填充 / 解码中 / 工具中 / 空闲` 之间来回跳动，主读数区只展示单一的 Decode 速率和 TTFT，不能一眼同时对比 Prefill 速度与 Decode 速度。
2. **频繁出现 `--` 空占位**：每次新回合开始（`onTurnStarted`）都会把当前会话的读数清零，调用等待首字或工具执行期间面板多处回退到 `--`；模型名、TTFT、输出 tokens、纯推理耗时为空时也渲染 `--`。
3. **底部状态栏显示无意义的 `-- tok/s`**：当会话尚未测出有效速率时，主画面底部状态栏仍渲染一个 `-- tok/s` 徽章，占用视觉空间且无信息量。

本次改动目标：
- **Prefill 与 Decode 并列展示（均为 `tok/s`）**：在侧边栏推理速度面板中固定以两列并列展示 `Prefill` 速度（`tok/s`）和 `Decode` 速度（`tok/s`），移除顶栏来回切换的阶段徽章。
- **保留同会话内上一次测出的速度，尽量消除 `--`**：同一会话内开启新回合、等待首字或执行工具时，继续显示本会话上一次测出的有效 Prefill / Decode 速度及相关读数，不再清零；局部字段尚无值时不渲染 `--`，整个会话从未测出任何数据时仅保留简洁等待提示（不显示大号 `--`）。
- **主画面底部状态栏隐藏 `-- tok/s`**：当没有有效速率（`null` / 非有限数）时，底部状态栏不渲染 `inference-badge`；一旦本会话测出有效速度，后续回合保留上次速度，不闪退、不显示 `-- tok/s`。

## 2. 全局约束

- **作用域严格限定为当前会话**：上次测出的速度只在同一 `threadId` 内保留，**不跨会话复用**。切到从未产生过推理数据的其他会话时，依然呈现空态（侧边栏等待提示，状态栏不显示速率徽章）。
- **单一数据源**：侧边栏 `InferencePanel` 与底部状态栏 `StatusBar` 继续共用 `InferenceTelemetryStore.snapshot(threadId)`，不在 UI 组件中用 `useRef` 另行缓存速度。
- **既有节拍保持不变**：`LIVE_WINDOW_MS = 500`、`LIVE_RATE_REFRESH_INTERVAL_MS = 1000`、`SAMPLE_INTERVAL_MS = 500` 及瀑布流贴底行为不变。
- **无后端协议变更**：复用现有 `thread/inference/started` 的 `prefill_est` 和 `thread/inference/completed` 的 `input_tokens`、`output_tokens`、`ttft_ms`、`decode_ms`，不修改 Rust 协议。
- **不引入新依赖**。

## 3. 设计详情

### 3.1 遥测数据模型（`desktop/src/lib/inferenceTelemetry.ts` + `desktop/src/hooks/useNotificationRouter.ts`）

#### 1) 接收 `prefillEst`
`CallStartedPayload` 扩展为：

```ts
export interface CallStartedPayload {
  model: string;
  prefillEst?: number | null;
}
```

`useNotificationRouter.ts` 处理 `thread/inference/started` 时透传 `prefillEst: n.params.prefill_est`。

#### 2) `ThreadTelemetrySnapshot` 新增字段

```ts
export interface ThreadTelemetrySnapshot {
  // ...既有字段保持不变
  prefillTokPerSec: number | null;
  decodeTokPerSec: number | null;
}
```

`EMPTY_INFERENCE_SNAPSHOT` 对应补充 `prefillTokPerSec: null` 与 `decodeTokPerSec: null`。

- `prefillTokPerSec`：本会话最近一次有效的 Prefill 速度（`tokens / (ttftMs / 1000)`）。
- `decodeTokPerSec`：本会话展示用的 Decode 速度，解析优先级为：
  `liveTokPerSec ?? turnAvgTokPerSec ?? lastDecodeTokPerSec`
  - 活跃解码中优先显示节流后的 `liveTokPerSec`；
  - 本轮已有结算均速时显示 `turnAvgTokPerSec`；
  - 新回合刚开始、尚未产生本轮新速率时，回退到同会话上一次有效测出的 `lastDecodeTokPerSec`。

#### 3) Prefill 速度的两阶段更新
在 `ThreadState` 新增字段：
- `callStartedAt: number | null`
- `currentPrefillEst: number | null`
- `prefillMeasuredThisCall: boolean`
- `prefillTokPerSec: number | null`
- `lastDecodeTokPerSec: number | null`
- `turnHasSettledCall: boolean`

计算规则：
1. **`onCallStarted`**：
   - 记录 `state.callStartedAt = now`、`state.currentPrefillEst = positiveFiniteOrNull(payload.prefillEst)`、`state.prefillMeasuredThisCall = false`。
   - **不清空** `prefillTokPerSec`、`lastDecodeTokPerSec`、`peakTokPerSec`、`lastTtftMs`、`lastOutputTokens`、`lastEstimated`、`prefillMs`、`decodeMs`、`toolMs`。
2. **首个 delta 到达（`onDelta`）**：
   - 若 `!state.prefillMeasuredThisCall` 且 `state.callStartedAt != null`：
     - 标记 `state.prefillMeasuredThisCall = true`。
     - 计算 `elapsedMs = now - state.callStartedAt`。
     - 若 `elapsedMs > 0` 且 `state.currentPrefillEst != null && state.currentPrefillEst > 0`：
       - `rate = state.currentPrefillEst / (elapsedMs / 1000)`，若 `Number.isFinite(rate)` 则更新 `state.prefillTokPerSec = rate` 且 `state.lastTtftMs = elapsedMs`。
   - 这样长回答在首字出来时就能立刻刷新本轮 Prefill 速度，不必等到整个回答结束。
3. **`onCallCompleted`**：
   - 权威 Prefill 结算（仅 `!aborted`）：
     - 取 `prefillTokens = positiveFiniteOrNull(payload.inputTokens) ?? state.currentPrefillEst`。
     - 若 `ttftMs != null && Number.isFinite(ttftMs) && ttftMs > 0 && prefillTokens != null`：
       - `rate = prefillTokens / (ttftMs / 1000)`，若 `Number.isFinite(rate)` 则覆盖 `state.prefillTokPerSec = rate`。
   - 权威 Decode 结算（仅 `!aborted`）：
     - 计算 `tokPerSec`（既有逻辑：`outputTokens / (decodeMs / 1000)`），有效时更新 `state.lastDecodeTokPerSec = tokPerSec`。
     - 若 `tokPerSec == null` 但当前窗口实测 `live != null`（例如 provider 未上报 `outputTokens`），同样把 `state.lastDecodeTokPerSec = live`，保证不丢失最近一次测出的解码速度。
   - **避免新回合首次结算把上一轮时长累加进旧值**：
     - `onTurnStarted` 不清空展示用的 `prefillMs`、`decodeMs`、`toolMs`、`turnSumOutputTokens`、`turnSumDecodeMs`、`peakTokPerSec`、`lastTtftMs`、`lastOutputTokens`、`lastEstimated`、`model`、`prefillTokPerSec`、`lastDecodeTokPerSec`、`samples`、`calls`、`waterfall`，而是将 `state.turnHasSettledCall = false`。
     - 当新回合的**第一条非 aborted 调用**在 `onCallCompleted` 结算时，若 `!state.turnHasSettledCall`：先将 `prefillMs`、`decodeMs`、`toolMs`、`turnSumOutputTokens`、`turnSumDecodeMs` 归零再写入本轮数据，并将 `state.turnHasSettledCall = true`。
     - 同理，`onToolTiming` 若在新回合首次发生且 `!state.turnHasSettledCall`，先归零 `toolMs` 还是直接累加？为避免旧回合的 `toolMs` 混入新回合，若新回合还未结算且收到 `onToolTiming`，同样在第一次新回合统计写入时按本轮重新计（标记 `turnMetricsReset`），同时 `prefillTokPerSec` 与 `lastDecodeTokPerSec` 永远保留上次有效值。
   - **不覆盖已有有效值为 `null`**：
     - `onCallCompleted` 仅当 `ttftMs != null && Number.isFinite(ttftMs)` 时更新 `state.lastTtftMs`；
     - 仅当 `outputTokens != null` 或（从未有过 `lastOutputTokens` 且 `estimated` 为真）时更新 `state.lastOutputTokens` 与 `state.lastEstimated`，避免一次 aborted 或缺字段调用把已有数字刷成空。

> 明确 `turnMetricsReset` 语义：
> - `ThreadState` 维护 `pendingTurnReset: boolean`（初始 `false`）。
> - `onTurnStarted`：若该 `threadId` 已有状态，保留其全部最近有效读数与历史波形/瀑布，只将 `state.pendingTurnReset = true`、重置 `arrivals = []`、`displayedLiveTokPerSec = null`、`lastLiveRateUpdateTs = null`、`openLines = {}`、`formatter.reset()`。
> - 当新回合首次发生有效指标写入（`onCallCompleted` 且 `!aborted`，或 `onToolTiming` 且 `duration > 0`）且 `state.pendingTurnReset === true` 时：将本轮累计字段 `prefillMs = 0`、`decodeMs = 0`、`toolMs = 0`、`turnSumOutputTokens = 0`、`turnSumDecodeMs = 0`、`peakTokPerSec = null` 复位并置 `state.pendingTurnReset = false`，然后累加本次事件的值。
> - 这样在**新回合等待期间**，面板完整展示上一回合的读数与三段占比；一旦**新回合产出有效结果**，指标干净切换到新回合，不会出现跨回合累加污染。

#### 4) 实时解码速率在窗口短暂静音时不回退为空
`resolveDisplayedLiveRate` 保持 1000ms 节流语义；当 `liveTokPerSec` 为 `null` 时，`decodeTokPerSec` 会通过 `turnAvgTokPerSec ?? lastDecodeTokPerSec` 自动承接上一次测出的速度。此外在 `onDelta` 期间若已有有效实时速率，存入 `state.lastDecodeTokPerSec = raw`（仅当之前 `lastDecodeTokPerSec == null` 或在 `resolveDisplayedLiveRate` 刷新时同步更新 `lastDecodeTokPerSec`），确保即使在首轮解码中短暂超过 500ms 停顿，也继续展示最近测出的解码速度而不是回退为空。

### 3.2 侧边栏推理速度面板（`desktop/src/components/InferencePanel.tsx`）

1. **移除顶栏阶段切换徽章**：
   - 删除 `data-testid="inference-phase"` 徽章（不再在「预填充 / 解码中 / 工具中 / 空闲」之间反复切换）。
   - 顶栏左侧仅在 `snapshot.model != null` 时渲染 `data-testid="inference-model"`；无模型名时不渲染 `--`。右侧保留演示模式切换按钮。
2. **Prefill 与 Decode 固定并列展示（普通态与演示态均为两列网格 `grid-cols-2`）**：
   - **左列：Prefill**
     - 标题：`Prefill`（i18n `inference.prefillSpeed` / `Prefill`）
     - 主读数：`RateReadout`（`testId="inference-prefill-tokps"`），展示 `snapshot.prefillTokPerSec` + `tok/s`。
     - 若 `snapshot.prefillTokPerSec == null`：不渲染 `--`，显示轻量中文/英文等待文案（如 `inference.measuring`：`测量中` / `Measuring`）或省略数字占位，避免出现 `--`。
     - 副信息：若 `snapshot.lastTtftMs != null`，紧跟显示 `TTFT 320ms`（`data-testid="inference-ttft"`，演示态复用同一元素或 `data-testid="inference-ttft"`）；为 `null` 时不渲染。
   - **右列：Decode**
     - 标题：普通态 `Decode`（`inference.decode`），演示态 `Decode · 峰值`（或 `Peak Decode` / `inference.peakTokPerSec`）
     - 主读数：`RateReadout`（普通态 `testId="inference-tokps"`，演示态 `testId="inference-peak"`），普通态取 `snapshot.decodeTokPerSec`，演示态取 `snapshot.peakTokPerSec ?? snapshot.decodeTokPerSec`。
     - 同样在值为 `null` 时不渲染 `--`，显示轻量等待文案（`inference.measuring`）。
3. **紧凑元信息行（`MetaRow`）去 `--`**：
   - 仅当 `snapshot.lastOutputTokens != null || snapshot.lastEstimated` 时渲染输出 tokens 项；有精确数字显示数字，仅 `lastEstimated` 且无精确数字时只显示 `~est` 徽章而不显示 `--`。
   - 仅当 `snapshot.decodeMs > 0` 时渲染纯推理耗时项；否则省略该项。
   - 两项都为空时不渲染 `MetaRow`。
4. **完全无数据时的空态（`!hasData`）**：
   - `hasData` 判据更新为包含 `snapshot.prefillTokPerSec != null || snapshot.decodeTokPerSec != null || snapshot.model != null || snapshot.liveTokPerSec != null || snapshot.turnAvgTokPerSec != null || snapshot.waterfall.length > 0`。
   - 空态下仅显示 `data-testid="inference-empty-hint"`（`等待推理事件…` / `Waiting for inference events…`），**去掉**居中的大号 `--`。
5. **波形、三段占比与瀑布流**：
   - 保持现有 `ThroughputWave`、`ProportionBar`（已有 `Prefill / Decode / Tool` 毫秒占比）和 `WaterfallStream`（贴底滚动）不变。

### 3.3 主画面底部状态栏（`desktop/src/components/StatusBar.tsx` + `desktop/src/App.tsx`）

1. **`StatusBar.tsx` 的 `InferenceBadge`**：
   - 计算 `value = tokPerSec == null || !Number.isFinite(tokPerSec) ? null : Math.max(0, tokPerSec)`。
   - 当 `value == null` 时，**直接返回 `null`**，不渲染 `<button data-testid="inference-badge">`，因此主画面下方绝不会出现 `-- tok/s`。
2. **`App.tsx` 的 `inferenceBadge` 接线**：
   - `tokPerSec` 改为 `telemetrySnapshot?.decodeTokPerSec ?? null`。
   - `active` 为 `(telemetrySnapshot?.liveTokPerSec ?? null) !== null && telemetrySnapshot?.phase !== "idle"`。
   - 结果：
     - 开关关闭或旁支视图：`inferenceBadge = null`（不渲染）。
     - 开关打开但当前会话尚未测出任何有效速度：`tokPerSec = null` -> `InferenceBadge` 返回 `null`（不渲染 `-- tok/s`）。
     - 一旦测出速度：状态栏显示数值 `tok/s`，并在后续回合/工具调用期间持续显示同会话上一次测出的速度，点击可打开侧边栏「推理速度」Tab。

### 3.4 国际化文案（`desktop/src/lib/i18n/messages/{zh,en}/shell.ts`）

- 新增：
  - `zh`: `"inference.measuring": "待测"`
  - `en`: `"inference.measuring": "Pending"`
- 保留现有 `inference.prefill`（`Prefill`）、`inference.decode`（`Decode`）、`inference.peakTokPerSec`、`inference.ttft`、`inference.emptyHint` 等键值（若 `inference.empty` 或 `inference.phase.*` 不再被使用，可检查 i18n 完整性测试后决定是否移除或保留；优先只保留仍在使用的键并保持中英文键集严格一致）。

## 4. 测试与验收

### 单元测试
1. **`desktop/src/lib/inferenceTelemetry.test.ts`**：
   - `onCallStarted` 传入 `prefillEst` 后，首个 delta 到达即算出 `prefillTokPerSec` 与 `lastTtftMs`；
   - `onCallCompleted` 收到权威 `inputTokens` 与 `ttftMs` 后用权威值覆盖 `prefillTokPerSec`，并更新 `decodeTokPerSec`；
   - 新回合 `onTurnStarted` 不清空同会话上一轮的 `prefillTokPerSec`、`decodeTokPerSec`、`lastTtftMs`、`lastOutputTokens`、`model`、`prefillMs`/`decodeMs`/`toolMs`；
   - 新回合首次非 aborted 调用结算时，本轮累计时长（`prefillMs`/`decodeMs`/`toolMs`）与 `turnAvgTokPerSec` 干净切换到新回合值，不叠加旧回合时长；
   - 被 aborted 或缺少 `outputTokens` 的调用不会把已有的 `prefillTokPerSec` / `decodeTokPerSec` / `lastOutputTokens` 刷回 `null`；
   - 不同 `threadId` 严格隔离：另一条从未测过的会话快照仍为空。
2. **`desktop/src/components/InferencePanel.test.tsx`**：
   - 空态下仅显示等待提示，不渲染 `--`；
   - 有数据时固定并列展示 `Prefill`（`inference-prefill-tokps`）与 `Decode`（`inference-tokps`）两组 `tok/s` 读数，不再渲染阶段切换徽章 `inference-phase`；
   - 单侧尚无数据时显示待测占位而不显示 `--`；
   - 演示模式下同样并列展示 Prefill 与 Peak Decode；
   - `MetaRow` 在无精确 token 数或耗时为 0 时不渲染 `--`。
3. **`desktop/src/components/StatusBar.test.tsx`**：
   - `inferenceBadge.tokPerSec` 为 `null`、`NaN` 或 `Infinity` 时不渲染 `inference-badge`（页面不出现 `-- tok/s`）；
   - `inferenceBadge.tokPerSec` 为有效数字时正常渲染并响应点击。
4. **`desktop/src/App.test.tsx`**：
   - 开关打开且尚无推理数据时，底部状态栏不显示 `inference-badge`（不出现 `-- tok/s`），但侧边栏详情面板仍可切换到「推理速度」Tab；
   - 收到推理事件并测出速度后，底部状态栏出现有效数值 `tok/s` 徽章，点击可打开「推理速度」Tab；
   - 开启下一轮 `turn/started` 时，侧边栏和状态栏继续保留上一次测出的速度，不闪退为 `--`。
5. **`desktop/src/components/ThreadDetailPanel.test.tsx`**：
   - 补充 `prefillTokPerSec` 与 `decodeTokPerSec` 字段，验证推理 Tab 渲染正常。

### 构建与视觉验收
- 在 `desktop/` 下执行 `npm test` 与 `npm run build` 全部通过。
- 使用 `ui-screenshot` skill 核验侧边栏推理速度面板的并列排版与无 `--` 视觉效果（若存在对应 fixture）。
