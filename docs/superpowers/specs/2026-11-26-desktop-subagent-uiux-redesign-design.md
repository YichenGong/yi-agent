# Desktop 侧边栏子 agent 可视化 UI/UX 重新设计

日期：2026-11-26
分支：`feat/desktop-subagent-uiux`
状态：设计已确认，待用户审阅 spec 后进入实施计划。

## 1. 目标与范围

对 desktop 右侧详情栏中的「子 agent」体验进行端到端重新设计：

1. **补齐后端元数据**：把子任务的委派目标（`objective`）与当前最新步骤（`lastStep`）从 `yi-agent-store` / `yi-agent-app-server` 透传到现有 `AgentChild` 推送结构中，结束列表行退化为裸 `taskId` 的问题。
2. **紧凑线性树列表**：将平铺列表升级为带细引导线的委派树，增加顶部状态汇总/筛选条与 token 用量展示，并在 Tab 栏与状态栏入口同步运行态感知。
3. **面包屑 + 紧凑子任务条 + 竖轨时间线**：消除内外两层重复的返回按钮，精简详情头部，把下级子任务提到轨迹上方，以 1px 竖轨重构执行轨迹的视觉层次。

### 保留与非目标

- **保留**：右侧栏三个 Tab（子 agent / 后台进程 / Git Diff）、栏宽持久化与拖拽（260–720px，默认 360px）、现有消息投递与两阶段取消协议、渐进窗口与自动跟随滚动机制、不编造工具调用与结果配对的原则。
- **非目标**：不新增 JSON-RPC 方法；不改动 `AgentChild` 的前端 TS 字段结构（字段已存在，仅补全值）；不新增手机端入口；不修改 Git Diff 与后台进程 Tab 的内容布局；不伪造耗时/成本/完整工具 stdout。

## 2. 后端元数据补齐与数据流

### 2.1 持久化 `objective`（Schema Migration v20）

现状中，创建任务时 `objective` 存在 `tasks.delivery_json`（`{"objective": "..."}`），但 `record_delivery()` 在交付 commit 时会覆写 `delivery_json` 为 `DeliveryReport`，导致已完成子任务丢失标题。

- 在 `yi-agent-store` 新增 schema migration **v20**（同步更新 `LATEST_SCHEMA_VERSION = 20` 与 `SUPPORTED_SCHEMA_MAX`）：
  - 通过 `pragma_table_info('tasks')` 幂等探测后执行 `ALTER TABLE tasks ADD COLUMN objective TEXT;`。
  - 执行一次回填：`UPDATE tasks SET objective = json_extract(delivery_json, '$.objective') WHERE objective IS NULL AND json_valid(delivery_json) AND json_extract(delivery_json, '$.objective') IS NOT NULL;`。
- 写入路径同步维护 `objective` 列：
  - `create_task_with_attempt_and_objective_and_role`、`create_child_task_with_attempt_and_objective`、`create_scheduled_task`（如适用）在 `INSERT INTO tasks` 时同时写入 `objective`。
  - `update_task_objective` 与 `application_root` 更新 `objective` 时同步更新 `objective` 列。
  - `record_delivery` 只更新 `delivery_json` 和 `state_json`，不再擦除 `objective` 列。

### 2.2 批量派生 `last_step`

在 `Repository::task_summaries()` 中，沿用 `attempt_usages_for_tasks()` 的批量查询模式，新增 `latest_steps_for_tasks(task_ids: &[String])`：

- 仅对**非终态且非 `paused`** 的任务查询其最新一条 `task_trace_events`（按 `id DESC` 每个 `task_id` 取最新 1 条，单条 SQL 批量查出，无 N+1）。
- 终态任务与 `paused` 任务不查、恒返回 `None`。
- 按确定性规则从 `(kind, payload_json)` 提取简短单行步骤文本（纯函数 `summarize_trace_step(kind, payload_json) -> Option<String>`，单行化并按字符边界截断至最多 80 字符）：
  - `tool_call`：取 `name` 与 `summary`；若 `summary` 非空则格式化为 `正在调用 <name> · <首行截断>`，否则 `正在调用 <name>`。
  - `tool_result`：取 `name`，格式化为 `已收到 <name> 结果`（`is_error == true` 时为 `<name> 执行出错`）。
  - `assistant_text`：取首行非空正文并截断。
  - `state_note`：取 `note` 首行并截断。
  - 解析失败或未知 kind：返回 `None`（不编造）。

### 2.3 IPC 与 app-server 透传

- `PersistedTaskSummary` 新增 `pub objective: Option<String>` 与 `pub last_step: Option<String>`。
- `IpcTaskSummary` 新增带 `#[serde(default, skip_serializing_if = "Option::is_none")]` 的 `pub objective: Option<String>` 与 `pub last_step: Option<String>`，保证与旧版 daemon 双向兼容。
- `yi-agent-app-server/src/server/watchers.rs` 的 `children_for_thread()` 直接透传 `task.objective.clone()` 与 `task.last_step.clone()` 到 `AgentChild`（空白字符串规范化为 `None`）。

## 3. 前端数据模型与共享原语

### 3.1 `SubagentRow` 与 `subagents.ts`

- `SubagentRow` 新增字段：`usage: AgentChildUsage`（`toRow` 透传 `child.usage`，缺失时回落 `{ inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 }`）。
- 新增辅助函数 `totalTokens(usage: AgentChildUsage): number`（`inputTokens + outputTokens`；与 `UsageCard` 口径一致，`cacheReadTokens` 在详情的完整任务信息里单独列出）。
- `STATE_PRESENTATION` 保持单一事实来源不变；所有组件统一通过 `subagentState(row.state)` 读取中文标签、强调色（tone）、`active` 与 `finished`。

### 3.2 纯函数树构建模块：`desktop/src/lib/subagentTree.ts`

```ts
export interface SubagentTreeNode {
  row: SubagentRow;
  /** 逻辑深度（0 为顶层）。 */
  depth: number;
  /** 视觉缩进深度：min(depth, 3)。 */
  visualDepth: number;
  /** 是否有直接子节点（用于展示结构信息）。 */
  childCount: number;
  /** 同级中是否为最后一个节点（用于绘制 ├─ / └─ 引导线）。 */
  isLastSibling: boolean;
  /** 祖先链的竖线延续标记（长度 = visualDepth，true 表示该层仍有后续兄弟需画竖线）。 */
  ancestorGuides: boolean[];
  /** 直接父任务（若存在且在当前列表中）。 */
  parent: SubagentRow | null;
}
```

规则：
1. **保持同级服务端顺序**：不按状态重排同级节点。
2. **孤儿提升**：若 `parentTaskId` 非空但不在当前列表中，视为顶层节点（`depth = 0`）。
3. **防环保护**：构建前/遍历时维护 `visited` 集合；检测到自环或互相引用环时断边提升为顶层节点，确保所有输入行恰好输出一次，永不丢行、永不死循环。
4. **筛选函数 `filterActiveRows(rows)`**：当用户切换到「进行中」筛选时，返回 `subagentState(r.state).active === true` 的节点列表，同时保留每个节点的 `parent` 引用以便轻量展示所属父任务标题。

### 3.3 共享状态图标组件：`desktop/src/components/SubagentStatusIcon.tsx`

统一渲染子 agent 的状态图标（供 Tab 栏、状态栏入口、树节点、详情头部、子任务条、时间线尾部复用）：

- `active === true`：复用 `useSpinPhase` 墙钟相位驱动的旋转圆环（与左侧栏 `StatusBadge`、灵动岛同相位，不因列表刷新跳回 12 点）：
  - `running`：`border-line-strong border-t-fg`
  - `waiting_*`：`border-line-strong border-t-trace-warning`
  - `queued`：`border-line-strong border-t-fg-muted`
- `tone === "success"`：绿色对勾 SVG（`text-trace-success`）
- `tone === "danger"`：红色叉/叹号 SVG（`text-trace-danger`）
- `paused` / `cancelled` / 未知：中性暂停双竖线或横杠 SVG（`text-fg-faint`）
- 支持 `size?: "sm" | "md"`（12px / 14px），全部 `aria-hidden="true"`（文字语义由相邻标签或 `aria-label` 承载）。

## 4. 右侧栏入口、Tab 栏与树形列表（`ThreadDetailPanel` + `SubagentRail`）

### 4.1 入口与 Tab 栏

- **状态栏右侧详情面板按钮（`App.tsx`）**：
  - 当当前会话存在 `activeCount > 0` 的子 agent 时，在按钮图标旁展示迷你旋转环（`SubagentStatusIcon`）与数字，让面板收起时也能立即感知后台有子 agent 运行中。
- **Tab 栏（「子 agent」Tab，`ThreadDetailPanel.tsx`）**：
  - `railRows.length === 0`：`子 agent`
  - `activeCount > 0`：`子 agent` + 迷你旋转环 + `${activeCount}/${railRows.length}`（等宽 tabular-nums）
  - `activeCount === 0 && railRows.length > 0`：`子 agent ${railRows.length}`
- **移除外层重复返回按钮**：`ThreadDetailPanel` 在 `selectedTaskId && traceProps` 分支不再渲染额外的「← 返回子 agent 列表」按钮，由 `SubagentTrace` 统一承载面包屑导航。

### 4.2 列表视图（`SubagentRail.tsx`）

```text
┌─────────────────────────────────────────┐
│ 全部 5   进行中 2            总计 42.3k │  ← 汇总筛选条
├─────────────────────────────────────────┤
│ ◌ 检查登录鉴权与会话恢复逻辑       12.4k │
│   正在调用 read · src/auth/session.ts   │
│   │                                     │
│   ├─ ◌ 补充 token 刷新边界测试      8.1k │
│   │    正在调用 bash · cargo test       │
│   │                                     │
│   └─ ✓ 检查 refresh cookie 配置     3.2k │
│                                         │
│ ✕ 重构旧版中间件                    6.8k │
│   已阻塞                                │
└─────────────────────────────────────────┘
```

- **顶部汇总与筛选条**（`rows.length > 0` 时显示）：
  - 左侧：`全部 N` 与 `进行中 M` 两个轻量切换按钮（`aria-pressed`）；当 `M === 0` 时仅显示 `全部 N`，避免点出空列表；若当前处于「进行中」筛选而最后一个活跃任务结束了，自动切回「全部」。
  - 右侧：所有子 agent 的总 token（`formatCompact(sum)`，`sum > 0` 时显示）。
- **树形节点行**：
  - 去掉外层厚卡片边框与 `divide-y` 硬框，采用无边框线性列表，hover 为 `bg-panel`，选中为 `bg-raised` + 左侧 2px 强调竖条（`border-l-2 border-fg` 或语义色）。
  - 左侧按 `visualDepth` 绘制 1px 引导线（每层 14px，最多 3 层 = 42px）；`depth > 3` 时在标题前显示等宽角标 `L${depth + 1}`。
  - **主行**：`SubagentStatusIcon` + 标题（`objective ?? shortId(taskId)`，`line-clamp-2 break-words text-sm`，正常完成态使用 `text-fg-muted`，活跃/异常态使用 `text-fg`）+ 右侧紧凑 token（`formatCompact(tokens)`，`> 0` 时显示）+ hover 显现的 `›`。
  - **副行**：
    - 活跃且 `lastStep !== null`：单行截断 `text-xs text-fg-subtle`；
    - 异常终态 / `paused` / `waiting_*` / `queued`：显示语义状态文案（如「已阻塞」「等待授权」「已暂停」），保证颜色不是唯一信号；
    - 正常完成（`completed` / `completed_no_changes`）：默认省略副行保持清爽（`completed_no_changes` 可保留一行「无变更」），完整状态始终写入 `aria-label`。
- **空态**：
  - 居中柔和排版：小图标 + `暂无子 agent` + `委派子任务后，执行树与实时进展会显示在这里`。

## 5. 详情轨迹视图（`SubagentTrace` + `TraceTimeline` + `TraceEvent`）

### 5.1 统一面包屑与精简头部

```text
┌─────────────────────────────────────────┐
│ ‹ 全部 / 检查登录鉴权…           刷新 ⓘ │
│ ◌ 补充 token 刷新边界测试               │
│   运行中 · a31f9c20 · 8.1k tok          │
├─────────────────────────────────────────┤
│ ▾ 下级子任务 (2)                 1 进行中│
│   ◌ 验证 refresh 边界              ›    │
│   ✓ 清理测试夹具                   ›    │
└─────────────────────────────────────────┘
```

- **单行面包屑栏**：
  - 左侧：`‹ 全部`（回调 `onBack`）；若 `parentIsOther` 为真，后接 `/ <parent.objective ?? shortId(parent.taskId)>`（单行截断按钮，回调 `onDrill(parent.taskId)`）。
  - 右侧：`刷新`（`subscription.phase === "ready"` 时显示，回调 `onRetry`）+ `ⓘ`（点击切换「完整任务信息」，`aria-label="查看完整任务信息"`）。
- **精简任务摘要**：
  - 标题行：`SubagentStatusIcon` + `<h2 ref={headingRef} tabIndex={-1}>`（最多 2 行，缺省时显示 `shortId(taskId)`，不再显示「服务端未提供」）。
  - 元信息行：语义状态文案（使用 `text-trace-success` / `text-trace-warning` / `text-trace-danger` / `text-fg-muted` 正确语义 token——顺手修复当前 `SubagentTrace.tsx` 中 `text-success`/`text-warning`/`text-danger` 未定义 token 的 bug）· 等宽短 ID · 累计 token（`> 0` 时显示）。
  - 「完整任务信息」面板（展开在 `TraceTimeline` 顶部滚动区内）：展示完整 `objective`、完整 `taskId`、当前 `lastStep`（若有），以及 `input / output / cacheRead` 三项精确用量（千分位格式化）。

### 5.2 头部正下方的紧凑子任务条

- 当 `visibleChildren.length > 0` 时，渲染在 `<header>` 下方、`<TraceTimeline>` 上方（属于紧凑固定摘要区，最大高度限制为 3 行以内或可一键折叠，避免抢占过多轨迹空间）。
- 默认状态：子任务数量 `<= 3` 时默认展开，`> 3` 时默认折叠；切换 `identityKey` 时按新任务的直接子任务数量重置。
- 顶部栏：`下级子任务 (N)` + 若有活跃子任务显示 `M 进行中` + 展开/收起箭头。
- 每一项展示 `SubagentStatusIcon` + 截断标题 + 右侧状态/用量 + `›`，点击调用 `onDrill(child.taskId)`。

### 5.3 竖轨时间线（`TraceTimeline` + `TraceEvent`）

保持唯一主纵向滚动区、渐进窗口（200 段向上加载）、底部自动跟随与「回到最新 ↓」浮钮。

- 时间线列表 `<ol>` 使用左侧 1px 细竖轨（`relative ml-2 border-l border-line pl-4`），每条事件在竖轨上放置 6px 节点圆点（`-left-[3.5px]`）：
  - **`assistant_text`**：中性圆点（`bg-fg-faint`）+ 无外框 Markdown 正文（`.subagent-trace .trace-prose`）。
  - **`tool_call`**：`bg-trace-info` 蓝点；极轻的 `rounded bg-panel/60 px-2.5 py-1.5` 块，首行等宽工具名，次行单行/折行参数摘要（弱化字色 `text-fg-muted`）。
  - **`tool_result`**：`bg-trace-success` 或 `bg-trace-danger` 节点；结果块去掉厚四边边框，改用 `rounded bg-panel/60 px-2.5 py-1.5`，错误态加 `border-l-2 border-trace-danger` 强调；保留「结果摘要」文案、工具名、展开/收起按钮与展开后的「这是服务端提供的摘要，不是完整输出。」提示。
  - **`state_note`**：极轻单行灰字贴竖轨。
  - **`raw`**：保留原文折叠/展开机制，不丢数据。
- **活跃尾部**：`waiting === true` 时在竖轨末端渲染 `SubagentStatusIcon`（旋转环）+ `等待新的执行进展…`。

## 6. 主题对比度与无障碍约束

- 所有颜色继续严格走 `desktop/src/index.css` 的语义 token（`--surface`、`--panel`、`--raised`、`--line`、`--fg`、`--fg-muted`、`--fg-subtle`、`--fg-faint`、`--trace-success`、`--trace-warning`、`--trace-danger`、`--trace-info`），不在组件内硬编码深浅色阶（修复 `SubagentTrace.tsx` 中失效的 `text-success`/`text-warning`/`text-danger` 类名和 `ThreadDetailPanel.tsx` 中硬编码的 `text-sky-300`）。
- 所有装饰性引导线、箭头、状态图标标记 `aria-hidden="true"`；所有交互行使用原生 `<button>` 并具备完整 `aria-label` 与清晰的键盘 focus-visible 样式。
- `TraceComposer` 保持现有焦点管理、IME 守卫与两阶段停止确认逻辑不变。

## 7. 验证与验收计划

1. **Rust 单元测试**：
   - `yi-agent-store`：v19 → v20 schema 迁移与回填测试；`record_delivery` 后 `task_summaries` 仍返回完整 `objective`；`latest_steps_for_tasks` 对 `tool_call` / `tool_result` / `assistant_text` / `state_note` / 终态 / `paused` / 坏 JSON 的全覆盖测试。
   - `yi-agent-app-server`：`children_for_thread` 透传 `objective` 与 `last_step`，且空白字符串规范化为 `None`。
2. **前端单元测试（Vitest）**：
   - `subagentTree.test.ts`：单层、多层（含深度 > 3）、同级顺序保持、孤儿节点提升、自环/互环防御、活跃筛选。
   - `SubagentRail.test.tsx`：树形缩进渲染、筛选切换与活跃归零自动回退、token 汇总与展示、空态、选中态与点击回调。
   - `SubagentTrace.test.tsx`：单行面包屑（顶层与嵌套）、不再有重复返回按钮、头部精简与完整信息展开（含用量明细）、子任务条展开/折叠规则、正确语义色类名。
   - `ThreadDetailPanel.test.tsx`：Tab 栏活跃计数/旋转环、详情态移除外层重复返回按钮。
   - `TraceEvent.test.tsx`：竖轨样式下 `tool_call` / `tool_result`（含错误态）/ `assistant_text` / `state_note` / `raw` 的语义与展开行为。
3. **视觉截图验收（`ui-screenshot`）**：
   - 新增或复用 fixture，在深色与浅色两种主题、360px 默认宽与 260px 最窄宽下截图检查：树形引导线像素对齐、长中文/英文标题截断、竖轨时间线层次、深浅主题文字对比度。
4. **全量门禁**：
   - 前端 `cd desktop && npm test && npm run build`
   - 后端 `cd yi-agent-rs && cargo fmt --all && just ci`
