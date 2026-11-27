# 看板空态阶段可视化与合并队列交互设计

日期：2026-11-27
状态：已确认，待实施

## 1. 目标与范围

解决桌面端项目看板的两个体验缺口：

1. **空态阶段可视化**：当项目看板正常运行但当前没有任何卡片（`cards.length === 0`）时，依然完整渲染「排队中 / 进行中 / 待处理 / 已完成」四个阶段的独立框体，并在空列内显示轻量的「暂无任务」占位，而不是整块退化成单行文本。
2. **看板直接触发合并与查看排位**：在看板界面直接对 `awaiting_merge` 卡片点击按钮下发合并或加入合并队列；入队后在卡片上展示 1-based 的实时排位序号（如 `合并队列 #1`、`#2`）与「取消排队」按钮；真正开始合并时展示「合并中」标记。

### 非目标

- 不改变看板后台的合并锁、安全记录（`merge.attempt.json`）或原会话续跑（`ResumeAppend`）执行机制。
- 不支持插队、重排合并队列、强制立即抢占合并锁，也不支持取消已经开始执行合并（`running` + `merging: true`）的卡片。
- 不调整四列的既有归属规则（`awaiting_merge` 仍在「待处理」，`merge_queued` 与 `running` 仍在「进行中」）。

## 2. 现状与约束

- `yi-agent-kanban-runner` 已经通过项目 `query_socket` 完整支持 `merge_request`、`merge_cancel` 与 `list`；`list` 已返回卡片的 `state`、`merging`、`merge_queued_at`，但未返回 `merge_queue_position`。
- 合并队列的真实调度顺序位于 `BoardService::promote_merge_queue`，排序键为 `(merge_queued_at, order, id)` 升序；`order` 未暴露给前端。
- `yi-agent-app-server` 的 `kanban/*` RPC 当前只有 `kanban/installed`、`kanban/add`、`kanban/remove`、`kanban/board`，尚无卡片级合并写操作通道。
- 桌面端 `ProjectKanban` 在 `cards.length === 0` 时直接返回单行 `<p>暂无任务</p>`；`kanbanColumns.ts` 在投影阶段丢弃了原始 `state`、`merging`、`merge_queued_at`；`useKanbanBoard` 只有 5 秒轮询与带 `retry: true` 的 `retryNow`，没有干净的即时刷新方法；看板视图下没有当前会话，无法复用会话层的 `setCurrentError`。

## 3. 详细设计

### 3.1 看板后端：`merge_queue_position` 单一事实源

位置：`yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`

- 抽出共享排序比较函数 `cmp_merge_queue_order(a: &Card, b: &Card) -> Ordering`，统一供 `promote_merge_queue` 和 `list` 使用，排序规则保持 `(merge_queued_at, order, id)` 升序（`None` 排在 `Some` 前，与现有逻辑完全一致）。
- `BoardService::list()` 在构建 `cards` 数组前，先筛选所有可见且 `state == CardState::MergeQueued` 的卡片，按 `cmp_merge_queue_order` 排序，构建 `card_id -> usize`（1-based：`1, 2, ...`）的排位表。
- 每张卡的 JSON 新增字段：
  - `"merge_queue_position": Option<usize>` — 仅当 `state == MergeQueued` 时为 `1, 2, ...`，其他状态为 `null`。
- 编号口径：`#1` 表示队列中下一个轮到合并的等待卡片；正在合并中的卡片处于 `Running`（`merging: true`），不占用队列排位编号。

### 3.2 宿主侧 RPC：`kanban/mergeRequest` 与 `kanban/mergeCancel`

位置：
- `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`

#### 公共转发辅助函数（`kanban_rpc.rs`）

新增项目级看板命令转发辅助（例如 `query_project_kanban(project: &Path, method: &str, params: &Value, timeout: Duration) -> Result<Value, String>`）：

1. 复用与 `board_outcome_for` 一致的清单加载与 `query_socket_path` 解析。
2. 若全局开关 `superpowers_kanban` 关闭、项目未添加看板、清单缺失或 socket 不可连/超时，返回清晰可读的中文错误文案。
3. 通过 `yi_agent_supervisors::query_client::query(&socket, method, params, timeout)` 转发调用并返回原始 JSON 应答。

#### 新增 RPC 方法（`rpc/kanban.rs`）

1. **`kanban/mergeRequest`**
   - 权限：要求 `state.client_scope >= Scope::Control`，不足返回 `insufficient_scope(Scope::Control)`。
   - 参数：`{ "project": string, "cardId": string }`；缺失或空白返回 `invalid_params`；`project` 必须在 `state.workspaces.list()` 已登记项目中。
   - 执行：在 `spawn_blocking` 中校验开关并调用看板 `merge_request`，参数 `{ "card_id": card_id }`，超时复用 `BOARD_TIMEOUT`（3 秒）。
   - 返回：
     - 看板正常应答（`{ "status": "queued", "position": n }` 或 `{ "status": "denied", "reason": "..." }`）时原样作为 `ok_response` 返回。
     - 传输失败 / 进程未运行 / 超时 / 开关关闭时返回 `RpcError::internal(detail)`。

2. **`kanban/mergeCancel`**
   - 权限与参数校验同 `kanban/mergeRequest`。
   - 执行：在 `spawn_blocking` 中调用看板 `merge_cancel`，参数 `{ "card_id": card_id }`。
   - 返回：成功返回 `ok_response(id, json!({ "status": "cancelled" }))`；看板返回错误或通信失败返回 `RpcError::internal(detail)`。

### 3.3 前端数据层与刷新机制

位置：
- `desktop/src/lib/kanbanColumns.ts`
- `desktop/src/hooks/useKanbanBoard.ts`

1. **`KanbanCard` 扩展（`kanbanColumns.ts`）**：
   - 新增字段：
     - `state: string`（保留原始状态字符串，缺失时 `""`）
     - `merging: boolean`（`record.merging === true`）
     - `mergeQueuePosition?: number`（仅当 `typeof record.merge_queue_position === "number" && Number.isInteger(record.merge_queue_position) && record.merge_queue_position >= 1` 时保留）
   - 四列归属函数 `columnForState` 保持不变。

2. **即时刷新（`useKanbanBoard.ts`）**：
   - 新增 `refresh: () => Promise<void>`（或 `() => void`）暴露在 hook 返回值中：立刻取消当前待定轮询定时器，发一次**不带 `retry: true`** 的 `kanban/board` 请求，不影响 `retrying` 状态，避免触发后端自愈冷却绕过逻辑。
   - 合并或取消排队成功后立即调用 `refresh()`，使新状态与排位秒级可见。

### 3.4 前端 UI：空态四列框体与合并交互

位置：`desktop/src/components/ProjectKanban.tsx`

1. **空态四列框体可视化**：
   - 去掉 `cards.length === 0` 的早退分支。只要看板就绪（`displayBoard !== null`），统一渲染 `grid grid-cols-4 gap-3` 四列。
   - 每列渲染为独立的阶段容器框（使用现有主题 token：`flex min-h-36 min-w-0 flex-col rounded-md border border-line bg-raised/30 p-2.5`）。
   - 列头显示 `{COLUMN_TITLES[column]} ({columns[column].length})`（或统一带数量，保持空列与非空列视觉一致）。
   - 当某列卡片数组为空时，在框体内部展示轻量的 `<p className="py-4 text-center text-xs text-fg-muted">暂无任务</p>`。
   - 顶栏右侧继续显示 `{cards.length} 张卡`。
   - 异常态（已暂停 / 首次加载中 / 启动中 / 响应慢 / 未启用 / 不可用）保持现有渲染逻辑不变。

2. **卡片结构与合并交互**：
   - 卡片 `<li>` 内部使用 `<div className="rounded border border-line bg-surface p-2 text-xs">` 容器，避免按钮嵌套：
     - 上半部为标题 `<button>`（点击调用 `onOpenThread(card.threadId)`；无 `threadId` 或无回调时置灰禁用），保留 `· 已失联` 提示。
     - 下半部仅在需要展示状态角标或操作按钮时渲染（普通排队/进行中/已完成卡片保持简洁）。
   - 项目合并忙碌态：`const mergeBusy = cards.some((card) => card.merging || card.state === "merge_queued")`。
   - 状态分支：
     - `card.state === "awaiting_merge"`（位于「待处理」列）：
       - 渲染主操作按钮：文案在提交中显示「提交中…」，否则按 `mergeBusy` 显示「加入合并队列」或「合并」。
       - 点击调用 `call("kanban/mergeRequest", { project, cardId: card.id })`。
       - 若返回 `{ status: "denied", reason }`，在看板局部错误区展示失败原因并刷新一次板面（便于同步真实状态）；若返回 `{ status: "queued" }`，清空旧错误并立即调用 `refresh()`。
     - `card.state === "merge_queued"`（位于「进行中」列）：
       - 展示排位角标：`card.mergeQueuePosition != null ? \`合并队列 #${card.mergeQueuePosition}\` : "合并排队中"`。
       - 渲染「取消排队」按钮（提交中显示「取消中…」），点击调用 `call("kanban/mergeCancel", { project, cardId: card.id })`，成功后清空错误并调用 `refresh()`。
     - `card.merging === true`（位于「进行中」列）：
       - 展示 `合并中` 状态角标，不提供取消按钮。
   - 并发防重：按 `card.id` 维护提交中集合（`pendingCards`），提交期间禁用该卡按钮；切换 `project` 时清空 `pendingCards` 与局部错误。
   - 局部错误提示：在四列网格上方渲染可关闭的错误提示条（使用 `border-line` / `text-fg` / `bg-raised` 等现有 token），不走 `setCurrentError`。

## 4. 错误处理与边界情况

- **重复点击合并**：看板后端 `merge_request` 本身幂等且不改时间戳，前端提交中禁用按钮进一步防抖。
- **点击取消时恰好已被 daemon 拉起合并**：看板 `merge_cancel` 返回拒绝错误，经 `app-server` 返回给前端，前端展示错误提示并 `refresh()` 刷新为「合并中」。
- **后端旧版本兼容**：若 `merge_queue_position` 缺失，前端安全兜底显示「合并排队中」，不报错。
- **跨项目切换**：切换项目时丢弃在途刷新与旧项目的局部错误/提交中状态，不串台。

## 5. 验证策略

1. **看板后端单测（`yi-agent-kanban-runner`）**：
   - 验证 `list()` 对多张 `merge_queued` 卡按 `(merge_queued_at, order, id)` 输出 1-based `merge_queue_position`；非 `merge_queued` 卡为 `null`；正在 `merging` 的卡不占队列序号。
   - 验证前序卡取消排队后，后续卡的 `merge_queue_position` 自动前移。
2. **宿主 RPC 单测（`yi-agent-app-server`）**：
   - 验证 `kanban/mergeRequest` 与 `kanban/mergeCancel` 的权限门禁（`Scope::Observe` 被拒）、参数校验（缺 `project`/`cardId`、未登记项目）、以及通过本地 Unix socket 成功转发与错误透传。
3. **前端单测（`desktop`）**：
   - `kanbanColumns.test.ts`：覆盖 `state`、`merging`、`merge_queue_position` 的解析与非法值兜底。
   - `useKanbanBoard.test.tsx`：覆盖 `refresh()` 立即重读且不带 `retry: true`。
   - `ProjectKanban.test.tsx`：覆盖空态四列框体渲染、待合并按钮在空闲/忙碌下的文案切换、点击触发 `kanban/mergeRequest` 并立即刷新、队列排位 `#1/#2` 展示、点击取消排队触发 `kanban/mergeCancel`、`merging` 态展示「合并中」且无取消按钮、`denied`/RPC 异常时的局部错误提示与关闭。
4. **视觉自检（可选）**：如需直观核对空态四列框体与合并队列卡片布局，使用桌面构建与现有截图/单测验证。
