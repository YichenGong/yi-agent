# 看板失联卡手动「恢复并继续」设计

**日期**：2026-12-27
**状态**：待实施

## 1. 背景与问题

当看板实现卡处于 `running` 状态，但宿主（`app-server` / 桌面端）重启或热表卸载了该会话时，看板会将其观测结果标为 `stale`（界面显示「执行中 · 已失联」，抽屉提示「当前宿主未加载（历史可能仍存在）」）。

看板有意不对 `running + stale` 的实现卡自动冷恢复和续跑，因为重启后未知上一步是否有副作用或是否已接近收尾，盲目自动续跑风险高。但目前用户在桌面端遇到失联卡时，只能手动点「打开执行会话」加载历史、自行输入续跑提示，操作链路偏长且容易遗漏状态汇报要求（尤其是冷恢复后 shell 环境变量 `SUPERPOWERS_KANBAN_CARD` 可能缺失，需要显式 `--state-dir`）。

本设计在**保留「不自动续跑」安全边界**的前提下，在卡片详情抽屉中为 `stale` 的实现卡增加一个**手动「恢复并继续」按钮**，复用宿主已有的 `resume_append`（热追加 / 冷装配）能力，由用户显式确认后将续跑指令送回原开发会话（同一 `thread_id` 与 `workdir`）。

## 2. 目标与非目标

### 目标
1. **显式人工触发**：只在用户点击「恢复并继续」（或调用看板 `resume_stale` 方法）时触发，绝不自动恢复任何失联卡。
2. **复用原会话**：必须走宿主现有的 `DriverAction::ResumeAppend` 回到原 `thread_id` 与开发 `workdir`，绝不新起替换会话。
3. **准入边界清晰**：
   - 仅允许 `kind == implementation`、`state == running`、`!merging`、且明确观测为 `stale`（`SessionObservation::NotLoaded`）、具备非空 `thread_id` 与存在的 `workdir` 的卡片申请恢复。
   - 不与合并轮（`merging` / `merge.attempt.json`）冲突。
   - 幂等防重：同一张卡已在待恢复队列或本进程已有在飞 `ResumeForStale` 动作时，重复点击返回 `{ status: "queued" }`（幂等，不重复派发）。
4. **失败可解释且安全**：
   - 宿主不支持 `resume_append`、`thread_not_found`、`workdir_missing`、`restore_failed`、`delivery_failed` 或未知错误时，将卡片转为 `needs_you` 并写入清晰的 `detail` 说明原因（不再无限重试）。
   - 宿主回报 `busy`（会话此刻已热加载且正在跑回合）时，仅取消本次续跑待办，不改卡片状态，不覆盖正在运行的回合。
5. **不绕过并发限额与开关**：`driver_step` 派发 `ResumeForStale` 同样受项目推进开关（`enabled`）与全机运行余量（`budget > 0`）约束，并在 `promote_merge_queue` 之后、`next_launch`（起新卡）之前调度。

### 非目标
- 不做自动续跑。
- 不修改 `stale` 的观测语义（`observation::stale` 仍只读 `observations.json`，不自动改卡片状态）。
- 不为独立合并卡（`kind == merge`）或正在合并中的卡提供此按钮（合并异常由现有的 `merge_recover` 路径处理）。
- 不在本需求中新增抽屉快捷改状态按钮（保持单点聚焦）。

## 3. 架构与数据流

```text
Desktop KanbanCardDrawer ("恢复并继续")
  -> ProjectKanban.handleResumeStale(cardId)
  -> RPC: kanban/resumeStale { project, cardId }  (Scope::Control)
  -> app-server rpc/kanban/mod.rs -> ops::query_project_command(..., "resume_stale", { card_id })
  -> yi-agent-kanban-runner dispatch.rs ("resume_stale")
  -> BoardService::resume_stale(card_id)
       - 校验卡状态、kind、merging、stale、thread_id、workdir
       - 登记到进程内 pending_stale_resumes (VecDeque<CardId>，幂等去重)
       - 返回 { status: "queued" } 或 { status: "denied", reason }
  -> 下一拍 driver_step_with_loaded():
       - 开关开启 & budget > 0 & 无合并动作派发
       - 取出队首 pending_stale_resumes，二次重验（仍 running + implementation + !merging + stale + 有 thread_id/workdir）
       - 校验 capabilities.supports("resume_append")（不支持 -> 卡转 needs_you + detail）
       - 构造 DriverAction::ResumeAppend { action_id, thread_id, workdir, objective: stale_resume_objective(...), env: session_env(card_id) }
       - 登记 PendingAction { kind: PendingKind::ResumeForStale, resume: Some(ledger), ... }
  -> app-server ServeLauncher::resume_append_inner (既有冷装配/热追加路径，无需改协议)
  -> 下一拍 results 回报：
       - ok == true && thread_id 匹配 -> 消费完成（不改卡状态，会话进入热表后 observations 下一拍清除 stale）
       - ok == false && error_code == "busy" -> 仅记录日志并结束（说明会话已在跑）
       - 其余失败或 thread_id 不匹配 -> 卡转 needs_you 并写 detail
```

## 4. 详细设计

### 4.1 `yi-agent-kanban-runner`：Objective 提示词（`src/tick.rs`）

新增纯函数 `stale_resume_objective(card_id: &str, plan_path: &str, spec_path: &str, state_dir: &Path) -> String`：

- 明确告知模型：这是一次由用户手动触发的「会话恢复并继续」回合，之前由于宿主重启或会话中断导致会话离开热表。
- 要求模型先核对当前 worktree 的实际进展（`git status`、`git log`、已完成的计划任务），不要重复做已经提交并通过验证的工作；继续完成 `plan_path`（参照 `spec_path`）中的剩余任务并跑完必要验证。
- 保留实现轮三条契约约束：只在当前 worktree 工作、`Never merge yourself`、并显式给出带卡号与绝对 `--state-dir` 的状态回写命令（同时说明 `--self` 与显式兜底）：
  - 完成并验证通过：`yi-agent kanban state <card> awaiting_merge --state-dir <state>`
  - 需要用户决策：`yi-agent kanban state <card> needs_you --detail '<reason>' --state-dir <state>`
  - 环境阻塞：`yi-agent kanban state <card> failed --detail '<reason>' --state-dir <state>`
  - 禁止在实现轮写 `done`。

### 4.2 `yi-agent-kanban-runner`：服务状态机与调度（`src/service.rs`）

1. **数据结构**：
   - `PendingKind` 新增变体 `ResumeForStale`。
   - `Inner` 新增字段 `pending_stale_resumes: std::collections::VecDeque<CardId>`（进程内请求队列，不改 `board.json` schema）。
   - 新增返回枚举：
     ```rust
     #[derive(Debug, Clone, PartialEq, Eq)]
     pub enum ResumeStaleRequest {
         Queued,
         Denied(String),
     }
     ```
2. **准入方法 `BoardService::resume_stale(&self, card_id: &str) -> Result<ResumeStaleRequest, String>`**：
   - 严格读 `board.json` 与 `observations.json`，并读 `merge_attempt` / `merge_lock` 判当前是否 `merging`。
   - 按顺序校验，不满足则返回 `Ok(ResumeStaleRequest::Denied(reason))`：
     1. 卡片不存在 → `"unknown card: {card_id}"`。
     2. `card.kind != CardKind::Implementation` → `"only implementation cards can be resumed from stale"`。
     3. `card.state != CardState::Running` → `"card is not running"`。
     4. 卡片正在合并（`merging == true`）→ `"card is currently merging"`。
     5. 非明确 `stale`（`observation::stale(card, &observations).is_none()`）→ `"card session is not stale"`。
     6. 缺少非空 `thread_id` 或 `workdir` → `"card is missing thread_id or workdir"`。
     7. `workdir` 目录在磁盘上不存在 → `"card workdir does not exist"`。
   - 短锁检查 `inner.pending_stale_resumes` 与 `inner.pending_actions`（是否存在同 `card_id` 的 `ResumeForStale`）：
     - 若已存在，直接幂等返回 `Ok(ResumeStaleRequest::Queued)`。
     - 否则 `push_back(card.id.clone())` 并返回 `Ok(ResumeStaleRequest::Queued)`。
3. **`list()` 派生字段**：
   - 每张卡新增只读派生布尔字段 `"resume_pending": bool`（当该 `card.id` 在 `pending_stale_resumes` 或 `pending_actions` 的 `ResumeForStale` 中时为 `true`，否则 `false`）。
   - 前端可据此在轮询期间持续显示「恢复中…」并防止重复点击。
4. **`related_thread_ids`**：
   - 在 `PendingKind::ResumeForMerge` 处理处同步包含 `PendingKind::ResumeForStale`，确保续跑成功回报的 `thread_id` 也被纳入观测集合。
5. **`driver_step_with_loaded` 调度点**：
   - 位置：在 `promote_merge_queue` 之后、`next_launch`（启动新卡）之前。
   - 条件：`enabled && budget > 0`。
   - 新增辅助函数 `promote_stale_resume_queue(&self, capabilities: &DriverCapabilities) -> Option<DriverAction>`：
     - 每次循环弹出队首 `card_id`（直到队列为空或成功派发一个动作）。
     - 二次重验卡片仍是 `Implementation`、`Running`、非 `merging`、且 `observation::stale` 为 `Some`，且有 `thread_id` 与存在的 `workdir`。若已不再满足（例如用户刚打开会话让它恢复热表，或已转状态），安静跳过继续看下一张。
     - 若 `!capabilities.supports("resume_append")`：将该卡转 `NeedsYou` 并写 detail `"the host does not declare the resume_append action; open the session manually to continue"`，继续下一张。
     - 否则：
       - 生成 `action_id = self.mint_action_id()`。
       - 构造 `ResumeLedger { action_id, thread_id, expected_workdir: workdir, merge_queued_at: None }`。
       - 写入 `pending_actions`（`kind: PendingKind::ResumeForStale`, `resume: Some(ledger)`）。
       - 返回 `Some(DriverAction::ResumeAppend { action_id, driver_project, driver_ref: card_id, card_id, thread_id, workdir, objective: stale_resume_objective(...), env: self.session_env(&card_id) })`。
6. **回报结算 `settle_resume_stale(&self, pending: &PendingAction, result: &DriverResult, ok: bool)`**：
   - 核对 `pending.resume`（`ledger`）。
   - 若 `ok == true`：
     - 若 `result.thread_id.as_deref() == Some(ledger.thread_id.as_str())`：成功，不动卡片状态（卡片仍为 `Running`，宿主热表下一拍将观测为 `loaded` 并自动清除 `stale`）。
     - 若返回了不同 `thread_id`：转 `NeedsYou` 并写 detail `"the stale resume reported a different thread id than the card's own session"`。
   - 若 `ok == false`：
     - `Some("busy")`：说明原会话此刻已在跑回合，不改状态，仅打日志返回 `Ok(())`。
     - 其他错误码（`thread_not_found` / `workdir_missing` / `restore_failed` / `delivery_failed` / 未知）：将卡（仅当仍处于 `Running` 时）转为 `NeedsYou`，写清 detail（含 `error_code` 与 `result.detail`）。

### 4.3 `yi-agent-kanban-runner`：查询分发（`src/dispatch.rs`）

- `is_write` 加入 `"resume_stale"`。
- `dispatch_in` 新增 `"resume_stale"` 分支：
  - 解析必填非空 `card_id`。
  - 调用 `service.resume_stale(card_id)?`。
  - 返回 `{"status": "queued"}` 或 `{"status": "denied", "reason": reason}`。

### 4.4 `yi-agent-app-server`：RPC 转发（`src/rpc/kanban/mod.rs`）

- 在 `"kanban/mergeRequest" | "kanban/mergeCancel"` 同一匹配臂中增加 `"kanban/resumeStale"`：
  - 复用 `Scope::Control` 权限检查、`parse_card_command_params`（解析 `project` 与 `cardId`）、已登记 `workspaces` 校验、`ops::query_project_command`。
  - 方法名映射：`"kanban/resumeStale" => "resume_stale"`。
- `Domain::Kanban` 已按 `"kanban"` 前缀自动路由，无需修改顶层路由器；在 `server/tests/thread_index.rs` 与 `server/tests/kanban.rs` 补齐测试覆盖。

### 4.5 `desktop`：数据模型、交互与国际化

1. **`desktop/src/lib/kanbanColumns.ts`**：
   - `KanbanCard` 新增可选字段 `resumePending?: boolean`（由 `record.resume_pending === true` 映射）。
2. **`desktop/src/components/ProjectKanban.tsx`**：
   - `PendingAction` 扩展为 `"request" | "cancel" | "resume"`。
   - `runAction` 的 `method` 类型扩展支持 `"kanban/resumeStale"`。
   - 新增 `handleResumeStale(cardId)`，调用 `runAction(cardId, "resume", "kanban/resumeStale", t("kanban.resume.failed"))`。
   - 传给 `<KanbanCardDrawer onResumeStale={handleResumeStale} />`。
3. **`desktop/src/components/KanbanCardDrawer.tsx`**：
   - `KanbanCardDrawerProps`：
     - `pendingAction?: "request" | "cancel" | "resume"`
     - `onResumeStale?: (cardId: string) => void`
   - 按钮显示条件：
     ```ts
     const canResumeStale = Boolean(
       onResumeStale &&
         card.kind === "implementation" &&
         card.state === "running" &&
         !card.merging &&
         card.stale &&
         card.threadId,
     );
     const pendingResume = pendingAction === "resume" || card.resumePending === true;
     ```
   - 位置：放在抽屉吸顶主操作条（紧邻「打开执行会话」按钮），使用 `primaryButton` 样式：
     - 默认文案：`t("kanban.drawer.resumeStale")`（中文：「恢复并继续」，英文："Resume and continue"）
     - 提交中 / 待派发文案：`t("kanban.drawer.resumingStale")`（中文：「恢复中…」，英文："Resuming…"），按钮 `disabled={pendingResume}`。
4. **i18n 文案**：
   - `desktop/src/lib/i18n/messages/zh/kanban.ts`：
     - `"kanban.drawer.resumeStale": "恢复并继续"`
     - `"kanban.drawer.resumingStale": "恢复中…"`
     - `"kanban.resume.failed": "无法恢复该失联会话"`
   - `desktop/src/lib/i18n/messages/en/kanban.ts`：
     - `"kanban.drawer.resumeStale": "Resume and continue"`
     - `"kanban.drawer.resumingStale": "Resuming…"`
     - `"kanban.resume.failed": "Could not resume this stale session"`

## 5. 测试与验收判据

1. **`yi-agent-kanban-runner` 单元测试**：
   - `tick::tests`：`stale_resume_objective` 包含 `Never merge yourself`、卡号、绝对 `--state-dir`、`awaiting_merge`、`needs_you` 与 `plan_path`/`spec_path`。
   - `service::tests`：
     - `resume_stale` 拒绝未知卡、非实现卡、非 running 卡、merging 卡、非 stale 卡、缺绑定/缺 workdir 的卡。
     - `resume_stale` 对合法 stale 卡入队且幂等，`list()` 中透出 `resume_pending: true`。
     - `driver_step` 在 `enabled && budget > 0` 时派发 `DriverAction::ResumeAppend`（优先于 `next_launch`，次于 `promote_merge_queue`），且传入 `session_env`。
     - `settle_resume_stale`：成功保留 `Running`；`busy` 保留 `Running`；`restore_failed` / `thread_not_found` / `workdir_missing` / `delivery_failed` / 未知码 / `thread_id` 不匹配将卡转 `NeedsYou` 并写 `detail`。
     - 宿主不支持 `resume_append` 时将卡转 `NeedsYou` 并写 `detail`。
   - `dispatch::tests`：`resume_stale` 路由返回 `queued` / `denied`，且 `is_write("resume_stale") == true`。
2. **`yi-agent-app-server` 单元测试**：
   - `kanban/resumeStale` 的 `Scope::Observe` 拒绝、非法参数、未登记项目拒绝、以及成功转发到 `resume_stale` 的端到端 socket 测试。
3. **`desktop` 单元测试**：
   - `kanbanColumns.test.ts`：`resume_pending` 透传到 `resumePending`。
   - `KanbanCardDrawer.test.tsx`：stale 实现卡显示「恢复并继续」按钮并触发 `onResumeStale(card.id)`；非 stale / 非 running / merging / 独立合并卡不显示；`pendingAction="resume"` 或 `card.resumePending=true` 时禁用并显示「恢复中…」。
   - `ProjectKanban.test.tsx`：点击抽屉「恢复并继续」发送 `kanban/resumeStale` 并立即刷新；`denied` 或 reject 时在面板内展示可关闭的错误条。
4. **门禁**：
   - `cd yi-agent-rs && just ci-fast` 与 `just ci` 全绿。
   - `cd desktop && npm test && npm run build` 全绿。
