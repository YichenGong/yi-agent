# iOS / 移动端 Session 列表下拉刷新设计

日期：2026-12-26
范围：`desktop/src/`（iOS Tauri WebView 与手机端 Web 共用 React 前端）

## 1. 背景与问题

iOS 端与桌面端共用 `desktop/src/` 前端代码。移动端下会话栏（`ThreadSidebar`）以侧边抽屉形式展示，内部 `<div ref={scrollRef} className="flex-1 overflow-y-auto">` 承载工作区与会话列表。

当前行为仅在用户点击主区域左上角抽屉开关按钮时静默触发一次 `sess.refreshThreads()` 与 `refreshKanbanAdded()`（见 `desktop/src/components/MainLayout.tsx`）。抽屉保持打开期间，如果其它端（如桌面端或远端 CLI）新建、重命名、完成或更新了会话，用户无法在会话列表内直接下拉刷新，只能关闭抽屉再重新打开。

## 2. 目标与非目标

### 目标
1. 在移动端布局（`isMobile === true`，覆盖 iOS App WKWebView 与手机端 Web）的 `ThreadSidebar` 会话滚动区支持原生手感的下拉刷新手势。
2. 在线触发下拉刷新时，并行刷新会话列表（`refreshThreads`）、工作区列表（`refreshWorkspaces`）与看板列表（`refreshKanbanAdded`）。
3. 离线/未连接状态下拉时，不发起无效 RPC，短暂显示「未连接」反馈后平滑回弹。
4. 桌面端（`isMobile === false`）零改动、零事件监听、零额外 DOM。

### 非目标
- 不接入 iOS 原生 `UIRefreshControl`（原生控件仅能挂载在顶层 `WKWebView.scrollView`，无法绑定侧栏抽屉内部的 `overflow-y: auto` 容器，且不覆盖手机端 Web）。
- 离线状态下不自动触发手动重连（仅提示未连接并回弹）。
- 不为桌面端添加下拉刷新或鼠标拖拽刷新。

## 3. 架构与模块划分

### 3.1 新增纯逻辑与 Hook：`desktop/src/lib/usePullToRefresh.ts`

拆分为可独立单测的纯函数与 React Hook：

- **常量（导出以便测试复用）**：
  - `PULL_START_DEADZONE_PX = 8`：纵向位移未超过此值时不接管事件，避免误触点击或干扰 `useLongPress` 起手。
  - `PULL_THRESHOLD_PX = 56`：视觉位移达到此值进入 `armed`（松手即刷新）。
  - `PULL_MAX_PX = 88`：最大视觉下拉高度。
  - `PULL_DAMPING = 0.5`：下拉阻尼系数（`visualPx = min(PULL_MAX_PX, max(0, rawDy * PULL_DAMPING))`）。
  - `REFRESHING_HEIGHT_PX = 44`：刷新中与反馈态指示条停靠高度。
  - `MIN_REFRESH_DURATION_MS = 300`：刷新态最短展示时长，防止局域网/本地极快响应导致指示条闪烁。
  - `FEEDBACK_DURATION_MS = 900`：离线或失败反馈文案停留时长。

- **状态模型**：
  ```ts
  export type PullPhase = "idle" | "pulling" | "armed" | "refreshing" | "feedback";
  export type PullFeedbackKind = "offline" | "error" | null;

  export interface PullToRefreshState {
    phase: PullPhase;
    /** 指示条当前应渲染的高度（px）。 */
    pullPx: number;
    /** feedback 阶段的具体原因；其余阶段恒为 null。 */
    feedback: PullFeedbackKind;
  }
  ```

- **纯函数**：
  - `computePullDistance(rawDy: number): number`：输入手指纵向增量（px），返回经过阻尼与上限裁剪后的视觉位移（`<= 0` 返回 `0`，上限 `PULL_MAX_PX`）。
  - `shouldIgnorePullStart(target: EventTarget | null): boolean`：落点位于 `input, textarea, select, [contenteditable="true"]` 内时返回 `true`，防止搜索框或行内重命名输入被手势抢走。

- **Hook 接口**：
  ```ts
  export interface UsePullToRefreshOptions {
    /** false 时不注册任何监听且始终保持 idle（桌面端走此分支）。 */
    enabled: boolean;
    /** 会话列表滚动容器 ref。 */
    containerRef: RefObject<HTMLElement | null>;
    /** 当前是否离线 / 未连接。 */
    offline: boolean;
    /**
     * 触发刷新。返回 Promise<boolean>：`true` 表示成功（回弹至 idle），
     * `false` 或 reject 表示失败（进入 feedback: "error" 后回弹）。
     */
    onRefresh: () => Promise<boolean>;
  }

  export function usePullToRefresh(options: UsePullToRefreshOptions): PullToRefreshState;
  ```

- **Touch 事件与手势判定**：
  - 在 `containerRef.current` 上注册 `touchstart`（passive: true）、`touchmove`（**passive: false**，仅在真正接管下拉时调 `preventDefault()` 阻止 WKWebView 橡皮筋回弹）、`touchend`（passive: true）、`touchcancel`（passive: true）。
  - `touchstart`：仅记录单指（`touches.length === 1`）、当前 `phase === "idle"`、且 `container.scrollTop <= 0`、且 `!shouldIgnorePullStart(e.target)` 时的起点 `(clientX, clientY)` 和 `identifier`。
  - `touchmove`：
    - 多指（`touches.length !== 1`）或当前容器 `scrollTop > 0`（尚未进入拉动锁定前）立即放弃本次手势。
    - 尚未锁定拉动时：若 `|dx| > |dy|`（横向滑动）或 `dy < 0`（向上滚动），放弃本次手势并完全放行原生滚动；若 `dy > PULL_START_DEADZONE_PX` 且 `container.scrollTop <= 0`，进入锁定态。
    - 锁定态下：调用 `e.preventDefault()`（仅 `e.cancelable` 为真时），计算 `pullPx = computePullDistance(dy - PULL_START_DEADZONE_PX)`，按 `pullPx >= PULL_THRESHOLD_PX` 切换 `armed` / `pulling`。
  - `touchend` / `touchcancel`：
    - `touchcancel` 或未达阈值（`pulling`）：直接复位 `idle`（`pullPx: 0`）。
    - `armed` 时松手：
      - 若 `offline === true`：不调用 `onRefresh`，直接进入 `{ phase: "feedback", pullPx: REFRESHING_HEIGHT_PX, feedback: "offline" }`，`FEEDBACK_DURATION_MS` 后复位 `idle`。
      - 若 `offline === false`：进入 `{ phase: "refreshing", pullPx: REFRESHING_HEIGHT_PX, feedback: null }`，调用 `onRefresh()` 并与 `MIN_REFRESH_DURATION_MS` 计时器并行等待：
        - 返回 `true`：直接复位 `idle`。
        - 返回 `false` 或抛出异常：进入 `{ phase: "feedback", pullPx: REFRESHING_HEIGHT_PX, feedback: "error" }`，`FEEDBACK_DURATION_MS` 后复位 `idle`。
  - 防重入与卸载清理：刷新或反馈期间新的 `touchstart` 一律忽略；组件卸载或 `enabled` 变为 `false` 时取消所有定时器与事件监听，并通过 mounted/epoch 标记阻止已卸载后的 `setState`。

### 3.2 接入 `ThreadSidebar.tsx`

- 新增可选 props：
  - `onRefresh?: () => Promise<boolean>`
  - `refreshOffline?: boolean`（默认 `false`）
- 仅在 `isMobile && Boolean(onRefresh)` 时启用 `usePullToRefresh`；在 `scrollRef` 容器内部最顶部（`workspacesHeader` 之前）渲染刷新指示条组件 `PullRefreshIndicator`：
  - 属性标记：`data-pull-refresh-indicator=""`、`data-phase={pull.phase}`、`role="status"`、`aria-live="polite"`。
  - 容器高度为 `style={{ height: pull.pullPx }}`，`overflow-hidden`；在 `pulling` / `armed` 拖拽跟手阶段关闭 `transition`，在 `idle` / `refreshing` / `feedback` 阶段启用 `transition-[height] duration-200 ease-out`（若 `prefersReducedMotion()` 为真则不加动画）。
  - 视觉内容：
    - `pulling`：向下箭头图标 + `t("sidebar.pullToRefresh")`
    - `armed`：旋转 180° 箭头图标 + `t("sidebar.releaseToRefresh")`
    - `refreshing`：旋转 spinner（复用 `useSpinPhase` + `supportsWaapi`）+ `t("sidebar.refreshing")`
    - `feedback` + `offline`：`t("sidebar.refreshOffline")`
    - `feedback` + `error`：`t("sidebar.refreshFailed")`
  - 桌面端（`!isMobile || !onRefresh`）完全不渲染 `PullRefreshIndicator`。

### 3.3 接入 `MainLayout.tsx`

在 `MainLayout.tsx` 向 `ThreadSidebar` 传递：
- `refreshOffline={offline}`（`live.offline` 已在作用域内）
- `onRefresh`：
  ```ts
  onRefresh={
    isMobile
      ? async () => {
          const [threads] = await Promise.all([
            sess.refreshThreads(),
            sess.refreshWorkspaces(),
            refreshKanbanAdded().catch(() => null),
          ]);
          return threads !== null;
        }
      : undefined
  }
  ```
- 并发安全说明：`sess.refreshThreads()` 内部已有 `inFlightRefreshRef` 合并在飞 `thread/listAll` 请求，因此用户刚点开抽屉又立刻下拉刷新不会产生重复 RPC。

### 3.4 国际化文案

在 `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `desktop/src/lib/i18n/messages/en/shell.ts` 的 `sidebar.*` 分区新增 5 条键值：

| Key | zh | en |
|---|---|---|
| `sidebar.pullToRefresh` | 下拉刷新 | Pull to refresh |
| `sidebar.releaseToRefresh` | 松手刷新 | Release to refresh |
| `sidebar.refreshing` | 刷新中… | Refreshing… |
| `sidebar.refreshOffline` | 未连接 | Offline |
| `sidebar.refreshFailed` | 刷新失败 | Refresh failed |

## 4. 边界与兼容性

- **与 `useLongPress` 共存**：`useLongPress` 允许 `MOVE_TOLERANCE_PX = 10`；`PULL_START_DEADZONE_PX = 8`，手指下拉超过 10px 时 `useLongPress` 自动取消长按计时器，不会在下拉过程中误弹上下文菜单。
- **输入框保护**：在搜索框或行内重命名输入框内起手下拉时，`shouldIgnorePullStart` 返回 `true`，不劫持输入框聚焦或文本选择。
- **滚动非顶部**：当 `scrollTop > 0` 时下拉只做正常内容滚动，不会中途突然切入刷新态；必须滚回顶部后重新起手下拉才会触发。
- **无障碍与减弱动画**：状态条使用 `role="status" aria-live="polite"`；尊重 `prefersReducedMotion()`。

## 5. 测试策略

1. **单元测试（`desktop/src/lib/usePullToRefresh.test.ts`）**：
   - `computePullDistance` 阻尼与上限边界；`shouldIgnorePullStart` 对 input/textarea/普通元素的判定。
   - 状态机流转：未达阈值松手回弹、达阈值松手触发 `onRefresh` 且至少展示 `MIN_REFRESH_DURATION_MS`、刷新成功回 `idle`、刷新返回 `false` / reject 进入 `feedback: "error"` 并在 `FEEDBACK_DURATION_MS` 后回 `idle`。
   - 离线态：`offline: true` 时松手不调用 `onRefresh`，进入 `feedback: "offline"` 后自动回 `idle`。
   - 门控条件：`enabled: false` 不挂监听、`scrollTop > 0` 不触发、横向滑动不触发、刷新中再次下拉不重入、在 `<input>` 上起手不触发。
2. **组件集成测试（`desktop/src/components/ThreadSidebar.test.tsx`）**：
   - 移动端（`isMobile={true}`）传入 `onRefresh` 后，下拉超过阈值并松手触发 `onRefresh` 并渲染对应状态文案。
   - 移动端 `refreshOffline={true}` 下拉松手不调用 `onRefresh` 并显示离线提示。
   - 桌面端（`isMobile={false}`）不渲染 `[data-pull-refresh-indicator]`。
3. **全量验证**：
   - `cd desktop && npm test`
   - `cd desktop && npm run build`
   - `cd yi-agent-rs && just ci`（按项目规范在合并前全绿）。
