# 侧栏底部运行中指示器：主会话 + Subagent 走马灯

日期：2026-12-06
状态：已确认设计

## 1. 背景与目标

侧栏底部（设置齿轮右侧）现有的 `ActiveSessionCount` 只统计运行中的主会话数，显示静态文案 `N 个会话运行中`。当用户的主会话派生出多个 subagent 并行干活时，侧栏底部无法反映全局实际在运行的智能体总量。

本设计将侧栏底部运行中指示器升级为走马灯：在存在运行中的 subagent 时，每 3 秒通过向上翻页动画在两条读数之间切换：

1. `${sessionCount} 个会话运行中`（严格 `running` 的主会话数）
2. `${totalAgents} 个智能体运行中`（主会话数 + 全局严格 `running` 的 subagent 总数）

## 2. 展示与交互规格

设：
- `sessionCount`：当前侧栏状态表中 `status === "running"` 的主会话数（不含 `awaiting_approval`、`idle`）。
- `subagentCount`：服务端上报的全局运行中 subagent 数（非 root 任务且 `state === "running"`，不含 `waiting_for_*`、`queued`、`paused` 及终态）。
- `totalAgents = sessionCount + subagentCount`。

### 2.1 状态矩阵

| `sessionCount` | `subagentCount` | 展示项 | 轮播 |
|---|---|---|---|
| `0` | `0` | 不渲染（与现状逐像素一致） | 无 |
| `N > 0` | `0` | `["${N} 个会话运行中"]` | 静止，不启动定时器 |
| `0` | `K > 0` | `["${K} 个智能体运行中"]` | 静止，不启动定时器 |
| `N > 0` | `K > 0` | `["${N} 个会话运行中", "${N + K} 个智能体运行中"]` | 每 3000ms 向上翻页切换 |

### 2.2 动画与交互

- **翻页机制**：复用 `desktop/src/lib/island/marquee.ts` 的 `nextMarqueeIndex`、`safeMarqueeIndex`、`marqueeRows` 与 `MarqueePhase`，与 `RunningMarquee` 保持同一套向上翻页实现：
  - 裁切容器高度 `1lh`、`overflow-hidden`（跟随字号缩放）；
  - `moving` 阶段 `transform: translateY(-1lh)`，过渡时长 `260ms ease`；
  - `idle` 阶段关闭 `transition`，避免归零时闪白；
  - `onTransitionEnd` 推进索引并回到 `idle`，加 `260 + 100ms` 兜底定时器防止过渡事件缺失。
- **轮播间隔**：`3000ms`（3 秒）。
- **悬停暂停**：鼠标移入指示器时暂停轮播，移出后恢复。
- **减少动态效果**：`prefersReducedMotion()` 为真时，不进入 `moving` 阶段，直接切换文本索引。
- **数据变化复位**：展示项条数或首尾文案结构变化导致索引越界时由 `safeMarqueeIndex` 兜底；当条目从 2 条退化为 1 条时回到 `index = 0`、`phase = "idle"` 并停止定时器。当条目维持 2 条仅数字变化时，保留当前所在项（不强行打断正在看的这一项或正在进行的翻页）。
- **旋转圆环**：继续使用 `useSpinPhase` 锚定墙钟相位，位于文案左侧，`count > 0` 时持续旋转。
- **可访问性与提示**：
  - `role="status"`、`aria-live="polite"` 保留；
  - `aria-label` 与 `title` 使用静态摘要（不随 3 秒翻页变化，避免读屏反复打断）：
    - 仅主会话：`N 个会话运行中`
    - 仅 subagent：`K 个智能体运行中`
    - 两者皆有：`N 个会话运行中，共 M 个智能体运行中`
    - `stale === true` 时 `title` 末尾追加 `（可能过期）`。
  - 翻页轨道节点标 `aria-hidden="true"`。

## 3. 服务端采样与协议（`yi-agent-app-server`）

### 3.1 采样复用 `BusySampler`

`yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs` 中的 `BusySampler` 已在后台线程每 `DAEMON_PROBE_TIMEOUT`（500ms）通过 `current_handle_no_touch()` 向所有已挂载项目 daemon 发送一次 `IpcRequest::ListTaskSummaries { session_id: None, active_only: true, thread_id: None }`。

扩展该采样结果而非新增独立轮询器（零额外 IPC）：

- 定义结构体：
  ```rust
  #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
  pub(crate) struct DaemonSample {
      pub(crate) busy: bool,
      pub(crate) running_subagents: usize,
  }
  ```
- 新增纯函数 `count_running_subagents(tasks: &[IpcTaskSummary]) -> usize`：统计 `!task.is_root && task.state == "running"` 的条数。
- `daemon_sample(runtimes: &ProjectRuntimes) -> DaemonSample` 遍历所有已挂载项目（不再因 `busy == true` 短路）：
  - `busy |= tasks.iter().any(|t| state_counts_as_busy(&t.state))`（保持既有防休眠语义不变）；
  - `running_subagents += count_running_subagents(&tasks)`；
  - daemon 不可达或超时按 `(false, 0)` 跳过，不拉起 daemon，不 panic。
- 保留 `daemon_busy(runtimes)` 作为 `daemon_sample(runtimes).busy` 的薄包装，避免破坏既有调用点与测试。
- `BusySampler` 维护最新 `DaemonSample`：
  - `latest(&self) -> bool` 继续返回 `busy`；
  - 新增 `running_subagents(&self) -> usize` 非阻塞读取上一拍的 `running_subagents`；
  - `BusySampler::spawn_with_hub(runtimes, Option<Arc<Broadcaster>>)`（或将 `hub` 传入 `spawn`）：采样线程在 `running_subagents` 相对上一拍发生变化时，通过 `tokio::sync::watch::Sender<usize>` 唤醒一个轻量 async pump 任务，调用 `write_notification(&hub, &Notification::AgentRunningCountUpdated { count })` 广播。
  - 使用 `watch` channel 而非在 `spawn_blocking` 线程里直接 `block_on`，保持阻塞线程与 async runtime 边界清晰，且高频抖动自动合并到最新值。

### 3.2 协议变更

1. **新通知**：`Notification::AgentRunningCountUpdated`
   - JSON `method`: `"agent/runningCount/updated"`
   - 载荷：`{ count: number }`（Rust 字段 `count: u64` 或 `#[ts(type = "number")] count: usize`；为与协议其他整数字段一致且避免 `bigint`，使用 `u32` 或 `#[ts(type = "number")] count: usize`）
   - `thread_key()` 返回 `None`
   - `delivery()` 返回 `Delivery::List`（列表层恒推：桌面端与移动端无论订阅哪些会话都能实时收到）
2. **`thread/listAll` 响应扩展**：
   - 返回对象新增可选字段 `running_subagents: usize`（当前 `busy_sampler.running_subagents()` 快照），供客户端冷启动和重连后初始化。
   - `ifNoneMatch`（ETag / 摘要比较）**不**将 `running_subagents` 纳入哈希：否则每个 subagent 启停都会令全量会话列表缓存失效。`notModified: true` 时前端沿用当前已同步的 `runningSubagents`（实时变化由 `agent/runningCount/updated` 推送）。
3. **TS 绑定同步**：
   - 运行 `just bindings`（或 `cargo test` 对应的导出测试）更新 `desktop/src/lib/generated/` 中的 `Notification.ts` 与 `NotificationEnvelope.ts`，确保 `just bindings-check` 通过。

## 4. 前端数据流与组件（`desktop/src/`）

### 4.1 纯函数层（`desktop/src/lib/runningSessions.ts`）

扩展现有模块，所有计数与文案规则集中在一处：

- `countRunningSessions(statuses)`：保持不变（严格 `running`）。
- `runningSessionsLabel(n)`：`${n} 个会话运行中`。
- `runningAgentsLabel(n)`：`${n} 个智能体运行中`。
- `runningIndicatorItems(sessionCount, subagentCount): string[]`：
  - `sessionCount <= 0 && subagentCount <= 0` → `[]`
  - `sessionCount > 0 && subagentCount <= 0` → `[runningSessionsLabel(sessionCount)]`
  - `sessionCount <= 0 && subagentCount > 0` → `[runningAgentsLabel(subagentCount)]`
  - `sessionCount > 0 && subagentCount > 0` → `[runningSessionsLabel(sessionCount), runningAgentsLabel(sessionCount + subagentCount)]`
- `runningIndicatorSummary(sessionCount, subagentCount): string`：返回 `aria-label` 与 `title` 用的静态摘要。

### 4.2 状态接入（`App.tsx` + `useNotificationRouter.ts` + `useSessionState.ts`）

- 在 `App.tsx`（或 `useSessionState.ts`）维护 `runningSubagents: number`（初始 `0`）。
- `thread/listAll` 返回完整列表且包含 `typeof res.running_subagents === "number"` 时，更新 `runningSubagents`。
- `useNotificationRouter.ts` 处理 `n.method === "agent/runningCount/updated"`，调用 `onRunningSubagentsChange(n.params.count)` 更新状态。
- 切换环境槽位（多主机场景）时将 `runningSubagents` 重置为 `0`，待新槽位 `thread/listAll` 或通知回填。
- 将 `runningSubagents` 作为可选 prop（默认 `0`）传给 `<ThreadSidebar />`。

### 4.3 组件升级（`ThreadSidebar.tsx`）

- `ActiveSessionCount` 接收 `{ sessionCount: number; subagentCount?: number; stale?: boolean }`（或 `{ count, subagentCount = 0, stale = false }` 保持最小改动）。
- 内部基于 `runningIndicatorItems(sessionCount, subagentCount)` 渲染：
  - `items.length === 0` → 返回 `null`；
  - `items.length === 1` → 直接静态渲染单行 `<span className="truncate">{items[0]}</span>`，不设 `setInterval`；
  - `items.length >= 2` → 使用 `marqueeRows` + `1lh` 裁切窗口 + `translateY(-1lh)` 260ms 过渡，3000ms 间隔轮播，支持悬停暂停与 `prefersReducedMotion()`。

## 5. 边界与错误处理

- **老服务端兼容**：老服务端既不发 `agent/runningCount/updated` 也不在 `thread/listAll` 里带 `running_subagents`。前端缺省按 `0` 处理，完全退化为现有 `N 个会话运行中` 静止显示，零破坏。
- **未挂载项目的 daemon**：沿用 `BusySampler` 的既有边界——只统计当前 app-server 已挂载过的项目 daemon，不扫描磁盘上的冷 socket，不拉起已退出的 daemon。
- **断线 / 缓存过期**：`statusStale` 为真时指示器整体降透明度（`opacity-40`），`title` 标明 `（可能过期）`，与现有行为一致。
- **多端同步**：`agent/runningCount/updated` 走 `Delivery::List`，桌面端与移动端同时收到，侧栏底部显示一致。

## 6. 验证计划

1. **Rust 单测与集成测试**（`yi-agent-app-server`）：
   - `power_busy`：多项目 daemon 汇总测试，验证 `running_subagents` 严格只数 `!is_root && state == "running"`，且不破坏 `busy` 原有语义。
   - `protocol`：`Notification::AgentRunningCountUpdated` JSON 序列化、`thread_key() == None`、`delivery() == Delivery::List`。
   - `thread/listAll` 响应包含 `running_subagents` 字段；`BusySampler` 变化触发 `agent/runningCount/updated` 广播。
2. **前端单测**（`desktop`）：
   - `runningSessions.test.ts`：覆盖 `0/0`、`N/0`、`0/K`、`N/K` 的 `runningIndicatorItems` 与 `runningIndicatorSummary`。
   - `ThreadSidebar.test.tsx`：验证 3000ms 向上翻页、悬停暂停、无 subagent 时静止、仅 subagent 时显示 `K 个智能体运行中`、`prefers-reduced-motion` 直接切换、静态 `aria-label` 与 `title`。
   - `useNotificationRouter.test.ts`：验证收到 `agent/runningCount/updated` 回调正确触发。
3. **契约与全量门禁**：
   - `just bindings-check`、`just desktop-check`、并在合并前跑通 `just ci`。
