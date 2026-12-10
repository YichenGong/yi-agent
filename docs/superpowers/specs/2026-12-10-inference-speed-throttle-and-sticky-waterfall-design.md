# 推理速度每秒刷新与瀑布流贴底滚动设计

**日期**：2026-12-10
**范围**：桌面端前端（`desktop/src/`）

## 1. 背景与目标

当前推理速度可视化（实验开关 `inference_telemetry`）存在两项体验问题：

1. **实时速率读数闪烁过快**：`InferenceTelemetryStore` 在每个流式 delta 到达后都会按 `requestAnimationFrame`（约 60fps）通知订阅者，且每次 `snapshot()` 都实时重算 500ms 滑动窗口内的 `liveTokPerSec`。结果侧边栏「推理速度」面板与底部状态栏 `tok/s` 徽章的数字每秒跳动数十次，难以看清。
2. **侧边栏瀑布流不贴底且未尊重用户上翻**：`InferencePanel` 的瀑布流目前仅在 `snapshot.waterfall.length`（行数）变化时无条件执行 `el.scrollTop = el.scrollHeight`。存在两个缺陷：
   - 同一行流式追加文本导致折行增高时，`length` 不变，视口不会跟随贴底；
   - 用户向上翻阅历史流式输出时，新行到达会把视口强行拽回底部。

本次改动目标：
- 将侧边栏主速率读数与底部状态栏 `tok/s` 徽章的**实时速率显示**节流为**每秒最多刷新一次**（1000ms），两处保持同源同频；下方瀑布流文本与波形采样保持现有节奏不变；调用结束/结算时立刻刷新到最终结算值，不卡最后一秒。
- 将侧边栏推理速度面板中的瀑布流改为复用主画面的 `useStickToBottom` 贴底逻辑：默认贴底（含首次挂载、新增行、同行流式追加折行），用户向上浏览时暂停跟随，用户重新滚回底部（4px 容差内）时自动恢复跟随。

## 2. 全局约束

- **不改变现有波形采样间隔与通道节拍**：`SAMPLE_INTERVAL_MS = 500`、`LIVE_WINDOW_MS = 500` 及瀑布流流式输出节奏保持不变。
- **单一数据源**：侧边栏 `InferencePanel` 与底部状态栏 `StatusBar` 继续共用 `ThreadTelemetrySnapshot.liveTokPerSec`，不在两个 UI 组件里各自维护独立定时器。
- **不引入新依赖**：复用已有的 `desktop/src/lib/useStickToBottom.ts`。
- **保持向后兼容的公开类型**：`ThreadTelemetrySnapshot` 字段名与类型不变；导出新常量 `LIVE_RATE_REFRESH_INTERVAL_MS = 1000`。

## 3. 设计详情

### 3.1 实时速率每秒刷新一次（`desktop/src/lib/inferenceTelemetry.ts`）

在 `inferenceTelemetry.ts` 中新增导出常量：

```ts
export const LIVE_RATE_REFRESH_INTERVAL_MS = 1000;
```

在每个会话的 `ThreadState` 中新增两个状态字段：

```ts
displayedLiveTokPerSec: number | null;
lastLiveRateUpdateTs: number | null;
```

并在 `createThreadState`、`onTurnStarted`（经由新建 `ThreadState`）、`onCallStarted`、`onCallCompleted`、`onTurnCompleted` 时重置为 `null`。

#### 刷新语义（`resolveDisplayedLiveRate(state, now)`）

在 `snapshot(threadId)` 计算 `liveTokPerSec` 时调用 `resolveDisplayedLiveRate(state, now)`：

1. 先按现有逻辑 `pruneArrivals(state, now)` 并计算瞬时速率 `raw = computeLiveRate(state, now)`。
2. **窗口过期立即清零（`raw === null`）**：
   - 将 `state.displayedLiveTokPerSec = null`、`state.lastLiveRateUpdateTs = null`，返回 `null`。
   - 保证停止输出超过 `LIVE_WINDOW_MS`（500ms）后，不会残留过期的实时数字。
3. **首次拿到有效速率或已满刷新间隔**：
   - 若 `state.displayedLiveTokPerSec === null` 或 `state.lastLiveRateUpdateTs === null` 或 `now - state.lastLiveRateUpdateTs >= LIVE_RATE_REFRESH_INTERVAL_MS`：
     - 更新 `state.displayedLiveTokPerSec = raw`、`state.lastLiveRateUpdateTs = now`；
     - 返回 `raw`。
   - 首次进入解码拿到第一个有效速率时立即显示，避免第 1 秒干等 `--`。
4. **节流窗口内（`now - state.lastLiveRateUpdateTs < LIVE_RATE_REFRESH_INTERVAL_MS`）**：
   - 保持返回 `state.displayedLiveTokPerSec`，不更新 `lastLiveRateUpdateTs`。

#### 结算与生命周期边界

- `onCallCompleted`：
  - 结算样本（`pushSample`）仍使用瞬时 `tokPerSec ?? live`，不受 1000ms 展示节流影响，保证波形末端结算点精度不变。
  - 随后清空 `state.arrivals = []`（以及 `state.displayedLiveTokPerSec = null`、`state.lastLiveRateUpdateTs = null`），使下一次 `snapshot()` 立即让 `liveTokPerSec` 归 `null`，面板和状态栏徽章无缝切换到精确结算的 `turnAvgTokPerSec` / `peakTokPerSec`，不会在调用结束后还残留上一秒的估算值。
- `onCallStarted` / `onTurnCompleted`：重置 `displayedLiveTokPerSec = null`、`lastLiveRateUpdateTs = null`。
- `onTurnStarted`：创建全新 `ThreadState`，天然为 `null`。

> 注意：`onCallCompleted` 清空 `arrivals` 与 `displayedLiveTokPerSec` 不影响现有 `inferenceTelemetry.test.ts` 与 `App.test.tsx` 的任何断言（所有现有断言在 `onCallCompleted` 后读取的是 `turnAvgTokPerSec`、`peakTokPerSec`、`calls` 与 `samples`）。

### 3.2 侧边栏瀑布流默认贴底与上翻暂停（`desktop/src/components/InferencePanel.tsx`）

将瀑布流区块抽为独立子组件 `WaterfallStream`，仅在 `hasData` 为真时挂载：

```tsx
function WaterfallStream({
  waterfall,
}: {
  waterfall: ThreadTelemetrySnapshot["waterfall"];
})
```

#### 关键设计点

1. **正确绑定滚动监听**：
   - 旧代码把 `waterfallRef` 放在 `InferencePanel` 顶层，但容器 `<div>` 只在 `hasData` 为真时才渲染。如果直接在 `InferencePanel` 顶层调用 `useStickToBottom()`，从空态（`hasData === false`）进入有数据态（`hasData === true`）时 `useStickToBottom` 的 `useEffect(..., [])` 已经跑过且当时 `ref.current === null`，会导致 `scroll` 事件监听与 `ResizeObserver` 永远没绑上。
   - 抽成子组件 `WaterfallStream` 后，只要它挂载，`ref.current` 必然存在，`useStickToBottom()` 的 `scroll` 监听和 `ResizeObserver` 必然成功绑定。
2. **首次挂载落底**：
   - 与 `ChatView.tsx` 保持一致：新挂载的元素初始 `scrollTop` 为 `0`，`useStickToBottom` 的初始化 `onScroll()` 在内容已有溢出（例如打开已有内容的推理 Tab）时会把 `atBottomRef` 设为 `false`。
   - 因此在 `WaterfallStream` 内使用 `didMountRef`：首次挂载执行 `scrollToBottom()`（默认贴底并确立贴底意图），后续内容变化执行 `followIfAtBottom()`（尊重用户上翻）。
3. **内容变化触发信号**：
   - 仅依赖 `waterfall.length` 会漏掉「同行流式追加折行」的高度增长。
   - 改为读取最后一行特征：
     ```ts
     const lastLine = waterfall.length > 0 ? waterfall[waterfall.length - 1] : null;
     const lastLineId = lastLine?.id ?? null;
     const lastLineLen = lastLine?.text.length ?? 0;
     ```
   - `useEffect` 依赖 `[waterfall.length, lastLineId, lastLineLen, scrollToBottom, followIfAtBottom]`：
     - 首次挂载 → `scrollToBottom()`；
     - 后续新增行、末行变更或末行追加字符 → `followIfAtBottom()`；
     - 用户已向上滚动离开底部（超出 `SCROLL_UP_EPSILON_PX` 且距底超过 `STICK_BOTTOM_THRESHOLD_PX`）→ `followIfAtBottom()` 不动视口；
     - 用户重新滚回底部（距底 `<= 4px`）→ `useStickToBottom` 自动恢复 `atBottomRef = true`，后续新内容恢复自动贴底；
     - 切换演示模式或拖拽侧边栏改变高度 → `useStickToBottom` 内置 `ResizeObserver` 按当前贴底意图自动维护位置。

## 4. 测试与验收

### 单元测试

1. **`desktop/src/lib/inferenceTelemetry.test.ts`**：
   - 首次 delta 到达时 `liveTokPerSec` 立即返回计算值；
   - 距离上次刷新不足 `1000ms`（如 `+200ms`、`+800ms`）持续收到不同速率的 delta 时，`liveTokPerSec` 保持原值不变；
   - 达到或超过 `1000ms` 时，`liveTokPerSec` 更新为新的 500ms 滑动窗口速率；
   - 超过 `500ms` 无新 delta（窗口过期）时，`liveTokPerSec` 立即归 `null`；
   - `onCallCompleted` 结算后，`liveTokPerSec` 立即归 `null`，`turnAvgTokPerSec` 立即反映精确结算速率，不受 1000ms 节流延迟；
   - 新调用 `onCallStarted` 后首个 delta 立即显示新速率（不沿用上一次调用的节流时间戳）。

2. **`desktop/src/components/InferencePanel.test.tsx`**：
   - 首次渲染含已有溢出内容的瀑布流时自动贴底（`scrollTop === scrollHeight`）；
   - 同一行流式追加文本（行数不变、末行文本变长）时继续自动贴底；
   - 用户向上滚动离开底部后，新增行或同行追加文本时视口保持在用户位置，不拽回底部；
   - 用户滚回底部后，新内容到达时恢复自动贴底；
   - 从空态（`emptySnapshot`）切换到有数据态时，`WaterfallStream` 挂载并正确响应上翻暂停与滚回恢复。

### 回归验证

- `cd desktop && npm test` 全绿；
- `cd yi-agent-rs && just ci` 全绿。
