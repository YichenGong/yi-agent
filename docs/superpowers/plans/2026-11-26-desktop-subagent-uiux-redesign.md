# Desktop 侧边栏子 agent 可视化 UI/UX 重设计实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为 desktop 右侧栏的「子 agent」面板补齐后端 `objective` / `lastStep` 元数据，并将前端升级为紧凑线性委派树 + 统一面包屑 + 顶部紧凑子任务条 + 1px 竖轨时间线。

**Architecture:** 后端通过 SQLite schema v20 持久化 `tasks.objective`（防止交付时被 `delivery_json` 覆写），并在 `task_summaries()` 中批量查询非终态任务的最新 `task_trace_events` 派生 `last_step`，沿 `PersistedTaskSummary -> IpcTaskSummary -> AgentChild` 向后兼容透传。前端抽离纯函数树构建模块 `subagentTree.ts` 与统一状态图标 `SubagentStatusIcon.tsx`（复用 `useSpinPhase` 墙钟旋转相位），重塑 `SubagentRail`、`ThreadDetailPanel`、`SubagentTrace`、`TraceTimeline` 与 `TraceEvent`。

**Tech Stack:** Rust (`yi-agent-store`, `yi-agent-app-server`, rusqlite, serde), TypeScript, React 19, Tailwind CSS v4, Vitest + Testing Library, `ui-screenshot` headless Chrome verification.

## Global Constraints

- 所有代码修改都在 worktree `.worktrees/desktop-subagent-uiux`（分支 `feat/desktop-subagent-uiux`）进行，绝不在 `main` 直接修改。
- 不新增 JSON-RPC 方法；`AgentChild` 既有 TS 字段结构不变（仅补全后端值）。
- 所有颜色使用 `desktop/src/index.css` 语义 token（`surface` / `panel` / `raised` / `line` / `line-strong` / `fg` / `fg-muted` / `fg-subtle` / `fg-faint` / `trace-success` / `trace-warning` / `trace-danger` / `trace-info`），禁止硬编码色阶（如 `text-sky-300`）。
- 不编造工具调用与结果配对，不伪造耗时/成本/完整工具 stdout。
- 装饰性引导线、图标、箭头一律 `aria-hidden="true"`；所有交互行使用原生 `<button>` 且具备完整 `aria-label`。
- 提交前 Rust 代码必须 `cargo fmt --all`，合入 `main` 前跑 `just ci` 与前端 `npm test && npm run build`。

---

### Task 1: 后端 `yi-agent-store` — Schema v20 持久化 `objective` 与批量派生 `last_step`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs` (`LATEST_SCHEMA_VERSION = 20`, `PersistedTaskSummary` 增加 `objective` 与 `last_step`)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/helpers.rs` (新增 v20 迁移：幂等 `ALTER TABLE tasks ADD COLUMN objective TEXT;` + `json_extract` 回填)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/task/create.rs` (`INSERT INTO tasks` 同步写入 `objective` 列)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/task/field.rs` (`update_task_objective` 同步更新 `objective` 列)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/application_root.rs` (`UPDATE tasks SET state_json = 'running', delivery_json = ...` 同步更新 `objective` 列)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/schedule.rs` (`INSERT INTO tasks` 同步写入 `objective` 列)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/read.rs` (`task_summaries` 读取 `t.objective`，并新增 `latest_steps_for_tasks` + `summarize_trace_step`)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs` (`IpcTaskSummary` 新增 `#[serde(default, skip_serializing_if = "Option::is_none")]` 的 `objective` 与 `last_step`)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs` (`ListTaskSummaries` 映射透传 `objective` 与 `last_step`)

**Interfaces:**
- Produces:
  - `PersistedTaskSummary { ..., pub objective: Option<String>, pub last_step: Option<String> }`
  - `IpcTaskSummary { ..., #[serde(default, skip_serializing_if = "Option::is_none")] pub objective: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] pub last_step: Option<String> }`
  - `summarize_trace_step(kind: &str, payload_json: &str) -> Option<String>`

- [ ] **Step 1: 在 `yi-agent-store` 编写失败测试**

在 `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`（或 `read.rs` 的测试模块）新增 3 个单元测试：
1. `v19_database_migrates_to_v20_and_backfills_objective`：构造 v19 表并插入含 `delivery_json = '{"objective":"回填目标"}'` 的任务，重开 `RuntimeRepository::open` 后断言 `schema_version() == 20` 且 `task_summaries` 返回 `objective == Some("回填目标")`。
2. `task_summaries_preserves_objective_after_record_delivery`：创建带 objective 的子任务，调用 `record_delivery` 覆写 `delivery_json` 为 `DeliveryReport`，断言 `task_summaries` 仍返回原 `objective` 且终态任务的 `last_step` 为 `None`。
3. `task_summaries_derives_latest_step_for_active_tasks_only`：为 `running`、`paused`、`completed` 三个任务分别写入 `task_trace_events`（覆盖 `tool_call`、`tool_result`、`assistant_text`、`state_note`），断言仅 `running` 返回格式化后的单行 `last_step`，`paused` 与 `completed` 返回 `None`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd .worktrees/desktop-subagent-uiux/yi-agent-rs && cargo test -p yi-agent-store --lib task_summaries_`
Expected: FAIL（字段不存在 / 编译失败）

- [ ] **Step 3: 实现 Schema v20、写入口同步、`latest_steps_for_tasks` 与 `IpcTaskSummary` 透传**

核心实现要点：
1. `LATEST_SCHEMA_VERSION` 改为 `20`（并更新 `the_schema_ceiling_matches_the_latest_migration` 里的 `assert_eq!(LATEST_SCHEMA_VERSION, 20)`）。
2. `helpers.rs` 增加 `if current_version < 20`:
```rust
if current_version < 20 {
    let transaction = connection.unchecked_transaction()?;
    let has_column = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name = 'objective')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !has_column {
        transaction.execute_batch("ALTER TABLE tasks ADD COLUMN objective TEXT;")?;
    }
    transaction.execute_batch(
        "UPDATE tasks
         SET objective = json_extract(delivery_json, '$.objective')
         WHERE objective IS NULL
           AND json_valid(delivery_json)
           AND typeof(json_extract(delivery_json, '$.objective')) = 'text';",
    )?;
    transaction.execute("INSERT INTO schema_migrations (version) VALUES (20)", [])?;
    transaction.commit()?;
}
```
3. `read.rs` 在 `task_summaries` 中：
   - `SELECT` 补 `t.objective`（空/纯空白规范化为 `None`）。
   - 仅收集非终态且非 `paused` 的 `task_id` 列表，调用 `self.latest_steps_for_tasks(&active_ids)?`：
```rust
let sql = format!(
    "SELECT e.task_id, e.kind, e.payload_json
     FROM task_trace_events e
     JOIN (
         SELECT task_id, MAX(id) AS max_id
         FROM task_trace_events
         WHERE task_id IN ({placeholders})
         GROUP BY task_id
     ) latest ON latest.task_id = e.task_id AND latest.max_id = e.id"
);
```
   - `summarize_trace_step(kind, payload_json)`：解析 JSON，按 spec 第 2.2 节格式化并按 Unicode char 截断至最多 80 字符。
4. `IpcTaskSummary` 与 `daemon.rs` 补全 `objective` 与 `last_step`，修复仓库中构造 `IpcTaskSummary` 的测试辅助函数。

- [ ] **Step 4: 运行 `yi-agent-store` 测试确认全绿**

Run: `cd .worktrees/desktop-subagent-uiux/yi-agent-rs && cargo test -p yi-agent-store --all-features --lib`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd .worktrees/desktop-subagent-uiux && git add yi-agent-rs/crates/yi-agent-store && git commit -m "feat(store): persist task objective in v20 and derive latest trace step"
```

---

### Task 2: 后端 `yi-agent-app-server` — 透传 `objective` 与 `last_step` 到 `AgentChild`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs:166-195`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/process.rs`

**Interfaces:**
- Consumes: `IpcTaskSummary { objective: Option<String>, last_step: Option<String>, ... }`
- Produces: `AgentChild { objective: Option<String>, last_step: Option<String>, ... }`（向前端推送真实值）

- [ ] **Step 1: 在 `server/tests/process.rs` 写失败测试**

新增 `children_for_thread_forwards_objective_and_last_step_and_drops_blank`：构造带有正常文本、空白字符串、`None` 的 `IpcTaskSummary`，断言 `children_for_thread` 正确透传非空值、并将纯空白规范化为 `None`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd .worktrees/desktop-subagent-uiux/yi-agent-rs && cargo test -p yi-agent-app-server --lib children_for_thread`
Expected: FAIL（`objective` 与 `last_step` 仍为 `None`）

- [ ] **Step 3: 更新 `children_for_thread` 透传逻辑**

```rust
fn non_blank(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
```
在 `children_for_thread` 中设置：
```rust
objective: non_blank(task.objective.as_deref()),
last_step: non_blank(task.last_step.as_deref()),
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd .worktrees/desktop-subagent-uiux/yi-agent-rs && cargo test -p yi-agent-app-server --lib children_for_thread`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd .worktrees/desktop-subagent-uiux && git add yi-agent-rs/crates/yi-agent-app-server && git commit -m "feat(app-server): forward task objective and last_step to AgentChild"
```

---

### Task 3: 前端数据层 — `SubagentRow.usage` 与纯函数树构建 `subagentTree.ts`

**Files:**
- Modify: `desktop/src/lib/subagents.ts` (`SubagentRow` 增加 `usage: AgentChildUsage`，新增 `totalTokens`, `shortTaskId`)
- Modify: `desktop/src/lib/subagents.test.ts` (补充 `usage` 透传与 `totalTokens` 单测)
- Create: `desktop/src/lib/subagentTree.ts` (`buildSubagentTree`, `filterActiveNodes`, `SubagentTreeNode`)
- Create: `desktop/src/lib/subagentTree.test.ts`

**Interfaces:**
- Produces:
  - `SubagentRow` 新增 `usage: AgentChildUsage`
  - `totalTokens(usage: AgentChildUsage): number`
  - `shortTaskId(taskId: string): string`
  - `buildSubagentTree(rows: readonly SubagentRow[]): SubagentTreeNode[]`
  - `filterActiveNodes(nodes: readonly SubagentTreeNode[]): SubagentTreeNode[]`

- [ ] **Step 1: 编写 `subagentTree.test.ts` 与 `subagents.test.ts` 失败测试**

覆盖：
- 空列表返回 `[]`
- 多层父子关系保留同级服务端顺序，正确计算 `depth`、`visualDepth = Math.min(depth, 3)`、`isLastSibling`、`ancestorGuides`、`childCount`、`parent`
- 深度 > 3（如 depth = 4）时 `visualDepth === 3` 而 `depth === 4`
- 孤儿节点（`parentTaskId` 不在列表中）提升为顶层节点（`depth = 0`, `parent = null`）
- 自环（`parentTaskId === taskId`）和 2 节点互环断边提升，所有行恰好出现一次、无死循环
- `filterActiveNodes` 仅保留 `subagentState(n.row.state).active === true` 的节点并保留 `parent` 引用
- `toRow` 透传 `usage`，`totalTokens` 计算 `inputTokens + outputTokens`

- [ ] **Step 2: 运行测试确认失败**

Run: `cd .worktrees/desktop-subagent-uiux/desktop && npx vitest run src/lib/subagentTree.test.ts src/lib/subagents.test.ts`
Expected: FAIL

- [ ] **Step 3: 实现 `subagents.ts` 扩展与 `subagentTree.ts`**

在 `subagents.ts`：
- `SubagentRow` 增加 `usage: AgentChildUsage`（默认 `{ inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 }`）。
- `export function totalTokens(usage: AgentChildUsage): number { return usage.inputTokens + usage.outputTokens; }`
- `export function shortTaskId(taskId: string): string { return taskId.length <= 8 ? taskId : taskId.slice(0, 8); }`

在 `subagentTree.ts`：实现线性时间建树 + DFS 展平 + 防环 + `filterActiveNodes`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd .worktrees/desktop-subagent-uiux/desktop && npx vitest run src/lib/subagentTree.test.ts src/lib/subagents.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd .worktrees/desktop-subagent-uiux && git add desktop/src/lib/subagents.ts desktop/src/lib/subagents.test.ts desktop/src/lib/subagentTree.ts desktop/src/lib/subagentTree.test.ts && git commit -m "feat(desktop): add subagent tree builder and usage on SubagentRow"
```

---

### Task 4: 共享状态图标 `SubagentStatusIcon.tsx` 与树形列表 `SubagentRail.tsx`

**Files:**
- Create: `desktop/src/components/SubagentStatusIcon.tsx`
- Modify: `desktop/src/components/SubagentRail.tsx`
- Modify: `desktop/src/components/SubagentRail.test.tsx`

**Interfaces:**
- Consumes: `subagentState`, `totalTokens`, `shortTaskId`, `buildSubagentTree`, `filterActiveNodes`, `useSpinPhase`, `supportsWaapi`, `formatCompact`
- Produces:
  - `SubagentStatusIcon({ state, size?: "sm" | "md" })`
  - 升级后的 `SubagentRail`（紧凑线性树 + 顶部汇总/筛选条 + token 用量 + 空态）

- [ ] **Step 1: 更新 `SubagentRail.test.tsx` 编写失败测试**

保留既有核心契约测试（空态、点击回调、收起回调、`aria-current`、降级 `taskId`、共享状态表、paused 隐藏步骤、活跃保留步骤），并新增：
- 父子嵌套渲染：子节点带有 `data-depth="1"`，深度 > 3 显示 `L4`/`L5` 层级角标
- 顶部汇总与筛选条：显示 `全部 N` / `进行中 M` 与总 token（`formatCompact`）；点击 `进行中` 过滤列表；当活跃数变为 0 时自动回退到全部视图
- 节点 token 用量：`> 0` 时显示紧凑数字，`=== 0` 时不显示

- [ ] **Step 2: 运行测试确认失败**

Run: `cd .worktrees/desktop-subagent-uiux/desktop && npx vitest run src/components/SubagentRail.test.tsx`
Expected: FAIL

- [ ] **Step 3: 实现 `SubagentStatusIcon.tsx` 与重设计的 `SubagentRail.tsx`**

关键要点：
- `SubagentStatusIcon`：活跃态用 `useSpinPhase` 驱动旋转圆环（`running` 实主色环、`waiting_*` `border-t-trace-warning`、`queued` `border-t-fg-muted`）；`success` 用 12/14px 对勾 SVG；`danger` 用叉号 SVG；中性非活跃用暂停/横杠 SVG；全部 `aria-hidden="true"`。
- `SubagentRail`：
  - 顶部汇总筛选条（`rows.length > 0` 时显示）：`全部 N`、`进行中 M`（`M > 0` 时可切换）、右侧累计 token 总量。
  - 线性树列表：无外框卡片，按 `ancestorGuides` 与 `isLastSibling` 绘制 1px `bg-line` 细引导线（每层 14px，最多 3 层）。
  - 行内容：`SubagentStatusIcon` + 标题（`row.objective ?? shortTaskId(row.taskId)`，完整 `taskId` 在 `aria-label`）+ 右侧 token + hover `›`；副行在活跃有步骤时展示 `lastStep`，非正常状态或需要提示的状态展示语义标签（确保颜色不是唯一信号），`aria-label` 始终包含 `查看子 agent ${row.taskId}` 与状态文案。
  - 空态：居中展示小图标 + `暂无子 agent` + `委派子任务后，执行树与实时进展会显示在这里`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd .worktrees/desktop-subagent-uiux/desktop && npx vitest run src/components/SubagentRail.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd .worktrees/desktop-subagent-uiux && git add desktop/src/components/SubagentStatusIcon.tsx desktop/src/components/SubagentRail.tsx desktop/src/components/SubagentRail.test.tsx && git commit -m "feat(desktop): redesign SubagentRail as compact linear tree with filter and usage"
```

---

### Task 5: 详情轨迹重设计（`SubagentTrace` + `TraceTimeline` + `TraceEvent`）与右栏/入口集成（`ThreadDetailPanel` + `App.tsx`）

**Files:**
- Modify: `desktop/src/components/SubagentTrace.tsx`
- Modify: `desktop/src/components/TraceTimeline.tsx`
- Modify: `desktop/src/components/TraceEvent.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.tsx`
- Modify: `desktop/src/App.tsx`（状态栏右侧面板入口按钮在有活跃子 agent 时显示迷你旋转环）
- Modify: `desktop/src/components/SubagentTrace.test.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.test.tsx`
- Modify: `desktop/src/components/TraceEvent.test.tsx`
- Modify: `desktop/src/components/TraceTimeline.test.tsx`

**Interfaces:**
- Consumes: `SubagentStatusIcon`, `totalTokens`, `shortTaskId`, `formatCompact`, `subagentState`

- [ ] **Step 1: 更新 `SubagentTrace.test.tsx`、`ThreadDetailPanel.test.tsx`、`TraceEvent.test.tsx` 编写失败测试**

覆盖：
- `ThreadDetailPanel`：
  - Tab 栏在有进行中子 agent 时显示活跃计数（如 `2/5`），全部结束时显示总数（如 `5`），空时仅显示 `子 agent`。
  - 详情态**不再**渲染重复的外层「← 返回子 agent 列表」按钮，点击 `SubagentTrace` 面包屑里的「全部」触发 `onLeaveTask`。
- `SubagentTrace`：
  - 单行面包屑：顶层显示 `‹ 全部`，嵌套显示 `‹ 全部` + `/` + 父任务按钮；点击各自回调 `onBack` / `onDrill(parent.taskId)`。
  - 头部使用正确语义色类名（`text-trace-success` / `text-trace-warning` / `text-trace-danger`），显示状态 + 短 ID + token 用量（`> 0` 时）；不再在头部渲染「服务端未提供」。
  - 完整任务信息面板展示完整 `taskId`、`objective`、`lastStep` 及 `input / output / cacheRead` 用量明细。
  - 下级子任务条位于头部正下方（时间线之前）：`<= 3` 个默认展开，`> 3` 个默认折叠，切任务重置。
- `TraceEvent`：竖轨节点与轻底色块，错误结果带 `border-trace-danger`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd .worktrees/desktop-subagent-uiux/desktop && npx vitest run src/components/SubagentTrace.test.tsx src/components/ThreadDetailPanel.test.tsx src/components/TraceEvent.test.tsx src/components/TraceTimeline.test.tsx`
Expected: FAIL

- [ ] **Step 3: 实现 `SubagentTrace`、`TraceTimeline`、`TraceEvent`、`ThreadDetailPanel` 与 `App.tsx` 入口更新**

关键要点：
1. `ThreadDetailPanel.tsx`：
   - 计算 `activeCount = railRows.filter((r) => subagentState(r.state).active).length`。
   - Tab 按钮渲染 `子 agent` +（有活跃时 `<SubagentStatusIcon state="running" size="sm" />` + `${activeCount}/${railRows.length}`；无活跃但非空时 `${railRows.length}`）。
   - 移除 `selectedTaskId && traceProps` 分支中多余的 `← 返回子 agent 列表` 按钮，直接渲染 `<SubagentTrace {...traceProps} />`（注意 `traceProps.onBack` 在 `App.tsx` 里本就绑定到 `leaveSubagentTask`）。
2. `SubagentTrace.tsx`：
   - 修复 `TONE` 映射到 `text-trace-success` / `text-trace-warning` / `text-trace-danger` / `text-fg-muted`。
   - 单行面包屑 + 右侧 `刷新` 与 `ⓘ`（「查看完整任务信息」）。
   - 精简头部：`SubagentStatusIcon` + `<h2 ref={headingRef} tabIndex={-1}>` + 单行元信息（状态 · 短 ID · 累计 token）。
   - 紧凑子任务条放在 `<header>` 与 `<TraceTimeline>` 之间，`<= 3` 默认展开、`> 3` 默认折叠。
   - `taskInfo` 传入 `usage: row?.usage ?? null`，供 `TraceTimeline` 完整任务信息展开区展示明细。
3. `TraceTimeline.tsx` + `TraceEvent.tsx`：
   - `<ol>` 使用 1px 左侧竖轨（`relative ml-2 border-l border-line pl-4`），每项左侧定位状态圆点；`assistant_text` 无外框，`tool_call` / `tool_result` 用轻底色 `bg-panel/60`，错误态 `border-l-2 border-trace-danger`。
   - 活跃尾部展示 `<SubagentStatusIcon state={row?.state ?? "running"} size="sm" />` + `等待新的执行进展…`。
   - 浮钮文案「回到最新 ↓」。
4. `App.tsx`：
   - 状态栏「会话详情面板」按钮：有活跃子 agent 时在图标旁显示迷你 `SubagentStatusIcon` + 计数。

- [ ] **Step 4: 运行全量前端单测与构建**

Run: `cd .worktrees/desktop-subagent-uiux/desktop && npm test && npm run build`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd .worktrees/desktop-subagent-uiux && git add desktop/src && git commit -m "feat(desktop): redesign SubagentTrace with breadcrumbs, top children bar, and rail timeline"
```

---

### Task 6: 视觉截图验收（`ui-screenshot`）与全量门禁

**Files:**
- Check/Add fixture if needed under `desktop/src/shot/`（视现有 `ui-screenshot` 结构而定）

- [ ] **Step 1: 用 `ui-screenshot` 截图检查深/浅双主题与 360px / 260px 宽度**

加载 `ui-screenshot` skill，截取树形列表与详情轨迹在深色/浅色主题、360px 默认宽与 260px 最窄宽的 PNG，用 `view_image` 逐张核查引导线对齐、截断、对比度与竖轨排版；若发现视觉瑕疵，就地修正并重新截图确认。

- [ ] **Step 2: 跑 Rust 格式化与 `just ci`**

Run:
```bash
cd .worktrees/desktop-subagent-uiux/yi-agent-rs && cargo fmt --all && just ci
```
Expected: 全绿 exit 0。

- [ ] **Step 3: 跑前端完整测试与构建**

Run:
```bash
cd .worktrees/desktop-subagent-uiux/desktop && npm test && npm run build
```
Expected: 全绿 exit 0。

- [ ] **Step 4: 同步进度文档（如有对应模块项）并收尾合并**

按 `finishing-a-development-branch` 流程确认合回 `main` 并在合并结果上复跑门禁。
