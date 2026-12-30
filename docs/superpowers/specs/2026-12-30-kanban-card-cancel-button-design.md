# Kanban 卡片详情页「取消任务」按钮设计规范

- **日期**：2026-12-30
- **状态**：已确认（方案 1）
- **范围**：`yi-agent-kanban-runner`、`yi-agent-app-server`、`desktop`（`KanbanCardDrawer`、`ProjectKanban`、中英文 i18n）

---

## 1. 背景与问题

当前桌面端看板详情抽屉（`desktop/src/components/KanbanCardDrawer.tsx`）顶部吸顶操作区只提供以下按钮：

- 「打开执行会话」（`openExec`）
- 「恢复并继续」（`resumeStale`，仅失联实现卡）
- 「打开来源讨论」（`openOrigin`）
- 「合并 / 加入合并队列」（`mergeRequest`，仅 `awaiting_merge` 且未合并）
- 「取消排队」（`mergeCancel`，仅 `merge_queued` 且未合并——**仅退出合并队列回 `awaiting_merge`，并非取消卡片**）

用户无法在界面上将一张不再需要的卡片直接置为终态 `cancelled`，只能手工去命令行执行 `yi-agent kanban state <id> cancelled`，且命令行只改状态、不会中止正在运行的执行会话。

---

## 2. 目标与非目标

### 目标

1. 在卡片详情抽屉中为**所有非终态卡片**提供可点击的「取消任务」按钮（包含 `pre_queued`、`queued`、`running`（含 `stale` 与 `merging`）、`needs_you`、`awaiting_merge`、`merge_queued`）。
2. 统一提供**二次确认**交互，明确告知不可逆性，并按当前卡片上下文动态提示具体风险（中止执行会话、正在合并、阻塞下游依赖卡）。
3. 后端通过专用写操作原子将卡片置为 `cancelled`（清理挂起的合并排队与失联恢复待办），并由宿主**尽力中止关联执行会话的活跃 turn 及其子 agent**。
4. 正在合并中的卡片取消后，不强行破坏合并安全门，继续由既有 `is_merge_settled_state(Cancelled)` 与主仓库 git 洁净检查自动安全结算。

### 非目标

- **不删除**卡片关联的 git worktree 与分支（保留现场供事后检查或用户按需回收）。
- **不自动修改或级联取消**依赖本卡的下游卡片（下游卡片继续沿用现有实时依赖推导，显示「依赖已取消」异常阻塞提示）。
- **不修改** `merge_cancel`（「取消排队」）既有语义与按钮位置。
- 不在看板列卡片（`KanbanCardItem` / `MobileKanbanView`）上直接放取消按钮——入口限定在详情抽屉内，避免误触。

---

## 3. 架构方案（方案 1：runner 原子切状态并返 `thread_id` → app-server 尽力中止会话）

### 3.1 端到端数据流

```
KanbanCardDrawer（「取消任务」→ 内联二次确认 →「确认取消」）
  └─ ProjectKanban.handleCancelCard(cardId)
       └─ RPC: kanban/cancelCard { project, cardId }   (Scope::Control)
            ├─ 1. app-server 校验权限与已登记 workspace
            ├─ 2. spawn_blocking 转发 runner 命令: cancel_card { card_id }
            │     └─ BoardService::cancel_card(card_id)
            │          ├─ persist::with_board 文件锁内校验：未知卡或终态 → Denied
            │          ├─ 迁移到 CardState::Cancelled（设 terminal_at、清 detail、
            │          │   clear_merge_queued、auto_merge_opt_out = false）
            │          ├─ 从进程内 pending_stale_resumes 移除该卡
            │          └─ 返回 Cancelled { thread_id }
            └─ 3. 若返回 Cancelled 且 thread_id 非空：
                  app-server 尽力中止该会话
                    ├─ cancel_thread_children(runtimes, threads, thread_id, true)
                    └─ 若 session 存在且有 active_turn_id：
                         尝试 session.interrupt_tx.try_send(turn_id)，
                         队列满/通道关闭时兜底 session.request_cancel_active_turn()
                  （会话未加载 / 已空闲 / 中止失败均不回滚已落盘的 cancelled 状态）
            └─ 4. 返回 { status: "cancelled", sessionInterrupted: bool }
                  或   { status: "denied", reason: string }
  └─ ProjectKanban 收到结果后立即 refresh()，失败或被拒则在系统 banner 展示原因
```

### 3.2 `yi-agent-kanban-runner` 契约

1. **服务方法**：在 `BoardService` 新增：
   ```rust
   #[derive(Debug, Clone, PartialEq, Eq)]
   pub enum CancelCardOutcome {
       Cancelled { thread_id: Option<String> },
       Denied(String),
   }

   pub fn cancel_card(&self, card_id: &str) -> Result<CancelCardOutcome, String>
   ```
2. **状态校验与落盘规则（全部在 `persist::with_board` 文件锁内完成）**：
   - 卡片不存在：`Ok(CancelCardOutcome::Denied(format!("unknown card: {card_id}")))`。
   - 卡片已处于终态（`Done` / `Failed` / `Cancelled`）：`Ok(CancelCardOutcome::Denied(format!("card {card_id} is already {:?} and cannot be cancelled", card.state)))`。
   - 卡片处于任意非终态（`PreQueued`、`Queued`、`Running`、`NeedsYou`、`AwaitingMerge`、`MergeQueued`）：
     - 先读取 `thread_id`（去掉空白，空串按 `None` 处理）；
     - 调用 `board.transition(&id, CardState::Cancelled)`（自动写入 `terminal_at`）；
     - 调用 `board.set_detail(&id, None)`（终态不保留旧判词）；
     - 调用 `card.clear_merge_queued()` 并将 `card.auto_merge_opt_out = false`；
     - 落盘成功后，在短锁内从进程内存 `pending_stale_resumes` 移除该 `id`（`inner.pending_stale_resumes.retain(|queued| queued != &id)`）。
     - 返回 `Ok(CancelCardOutcome::Cancelled { thread_id })`。
3. **IPC 分派（`dispatch.rs`）**：
   - 新增方法名 `"cancel_card"`，加入 `is_write(method)`（走写账本与幂等键保护）。
   - 参数校验：`card_id` 必须为非空字符串（trim 后非空），否则返回方法错误 `"cancel_card needs a non-empty \`card_id\`"`。
   - 返回 JSON：
     - 成功：`{ "status": "cancelled", "thread_id": <string | null> }`
     - 拒绝：`{ "status": "denied", "reason": <string> }`
   - 注意：`"cancel_card"` 与 `"merge_request"` / `"merge_cancel"` / `"resume_stale"` 同属 app-server 经 `query_project_command` 转发的内部方法，不加入 `kanban/plugin.json` 的 `board/*` 公开列表。
4. **合并安全门联动**：
   - `cancel_card` **绝不**直接删除 `merge_journal` 的 attempt 记录或 `merge.lock` holder。
   - 由于 `BoardService::is_merge_settled_state` 已包含 `CardState::Cancelled`：
     - 当合并会话被宿主中止并进入 `idle` 后，daemon 下一拍 `can_release_merge` 自动满足并安全释放合并门；
     - 若合并会话已卸载且主仓库残留进行中的 git 事务，现有逻辑自动将记录转入 `Uncertain`，阻断后续合并并提示人工核对。

### 3.3 `yi-agent-app-server` 契约

1. **新增 RPC**：`"kanban/cancelCard"`（在 `rpc/kanban/mod.rs`）。
2. **鉴权与入参**：
   - 要求 `Scope::Control`；
   - 复用 `parse_card_command_params(&req.params)` 解析 `{ project, cardId }`；
   - 校验 `project` 属于已登记 `state.workspaces.list()`。
3. **执行与会话中止**：
   - `spawn_blocking` 调用 `ops::query_project_command(Path::new(&project), switch_on, "cancel_card", &json!({ "card_id": card_id }), BOARD_TIMEOUT)`。
   - 若 runner 返回 `status == "denied"`，原样返回 `{ "status": "denied", "reason": ... }`。
   - 若 runner 返回 `status == "cancelled"`：
     - 读取 `thread_id`（非空字符串）；
     - 若存在 `thread_id`，调用本地 async helper `best_effort_interrupt_thread(state.runtimes, state.threads, &thread_id).await -> bool`：
       1. 调用 `cancel_thread_children(runtimes, threads, thread_id, true).await`（错误仅记 `tracing::warn!`）；
       2. 在 `threads.get(thread_id)` 中查找已加载的 session：若 `active_turn_id` 为 `Some(turn_id)`，先尝试 `session.interrupt_tx.try_send(turn_id)`；若发送返回 `Ok(())` 记 `interrupted = true`，若通道已满或关闭则调用 `session.request_cancel_active_turn()` 并记 `interrupted = true`；若无 `active_turn_id` 或 session 未加载，记 `interrupted = false`（若成功取消了至少 1 个子 agent 也记 `interrupted = true`）。
     - 返回 `{ "status": "cancelled", "sessionInterrupted": interrupted }`。
   - **关键不变量**：会话中断是 best-effort，任何中断侧异常（未加载、已空闲、通道已关）都不得覆盖 runner 已落盘的 `cancelled` 结果，也不返回 RPC error。

### 3.4 桌面端交互与 UI 规范

1. **可见性判定**（`KanbanCardDrawer.tsx`）：
   - 新增辅助判定：`isTerminalState(state: string)` 为 `state === "done" || state === "failed" || state === "cancelled"`。
   - `canCancelCard = Boolean(onCancelCard && !isTerminalState(card.state))`。
   - 只要 `canCancelCard` 为 `true`，吸顶主操作区即渲染（即使没有其他动作按钮，例如 `pre_queued` / `queued` 卡片）。
2. **按钮样式与文案区分**：
   - 主操作区新增「取消任务」按钮（EN: `Cancel task`），采用 danger 描边/文字样式（基于现有 `--trace-danger` / `border-trace-danger/40 text-trace-danger hover:bg-trace-danger/10` 语义令牌，禁止硬编码色值）。
   - 在 `merge_queued` 状态下，「取消排队」（`Cancel queue`，secondary 样式，退回 `awaiting_merge`）与「取消任务」（`Cancel task`，danger 样式，置为终态 `cancelled`）并存，文案与视觉层级清晰区分。
   - 当卡片处于任意 `pendingAction` 时，取消按钮保持禁用，防止并发点击。
3. **统一内联二次确认面板**：
   - 点击「取消任务」后，不立即发 RPC，而是在顶部操作区下方展开内联确认面板（`role="region"` 或带 `aria-label`），包含：
     - 固定说明：「取消后不可恢复，卡片将进入已取消状态。」
     - 动态影响提示列表（按当前卡片事实实时计算，有几条显示几条）：
       1. `card.merging === true`：「该任务正在合并，取消将尝试中止合并会话，并在主仓库安全后释放合并锁。」
       2. `!card.merging && card.state === "running"`：「将尝试中止当前执行中的会话（worktree 与分支会保留）。」
       3. 下游未终态依赖卡数 `activeDependentCount > 0`（统计 `card.dependents` 中 `!isTerminalState(dep.state)` 的条目）：「将阻塞 {count} 张依赖此任务的下游卡片。」
     - 操作按钮：
       - 「确认取消」（danger 实心或强调描边样式；`pendingAction === "cancelCard"` 时禁用并显示「取消中…」）
       - 「暂不取消」（secondary 样式；提交中禁用，点击收起确认面板）
   - 状态自动收起规则：
     - 切换选中卡片（`card?.id` 变化）时自动收起；
     - 卡片进入终态（如轮询刷新已变为 `cancelled` / `done` / `failed`）时自动收起；
     - 关闭抽屉时自动收起。
4. **`ProjectKanban.tsx` 集成**：
   - `PendingAction` 扩展为 `"request" | "cancel" | "resume" | "cancelCard"`（保留 `"cancel"` 给既有 `mergeCancel`，避免混淆与回归）。
   - `runAction` 的 `method` 联合类型增加 `"kanban/cancelCard"`。
   - 新增 `handleCancelCard(cardId)`，调用 `runAction(cardId, "cancelCard", "kanban/cancelCard", t("kanban.card.cancelFailed"))`，并透传 `onCancelCard={handleCancelCard}` 给 `KanbanCardDrawer`。
5. **中英文 i18n 键清单**（`desktop/src/lib/i18n/messages/zh/kanban.ts` 与 `en/kanban.ts` 严格对齐）：
   - `kanban.card.cancel`: `"取消任务"` / `"Cancel task"`
   - `kanban.card.cancelling`: `"取消中…"` / `"Cancelling…"`
   - `kanban.card.cancelFailed`: `"无法取消该任务"` / `"Could not cancel this card"`
   - `kanban.drawer.cancelConfirm.title`: `"确认取消此任务？"` / `"Cancel this task?"`
   - `kanban.drawer.cancelConfirm.irreversible`: `"取消后不可恢复，卡片将进入已取消状态。"` / `"This cannot be undone. The card will move to cancelled."`
   - `kanban.drawer.cancelConfirm.warnMerging`: `"该任务正在合并，取消将尝试中止合并会话，并在主仓库安全后释放合并锁。"` / `"This task is currently merging. Cancelling will try to interrupt the merge session and release the merge lock once the main repo is safe."`
   - `kanban.drawer.cancelConfirm.warnRunning`: `"将尝试中止当前执行中的会话（worktree 与分支会保留）。"` / `"This will try to interrupt the active session (worktree and branch are preserved)."`
   - `kanban.drawer.cancelConfirm.warnDependents`: `"将阻塞 {count} 张依赖此任务的下游卡片。"` / `"This will block {count} downstream card(s) depending on this task."`
   - `kanban.drawer.cancelConfirm.confirm`: `"确认取消"` / `"Confirm cancel"`
   - `kanban.drawer.cancelConfirm.keep`: `"暂不取消"` / `"Keep task"`

---

## 4. 全局约束

- 所有 Rust 改动须遵循 `yi-agent-rs` 现有 crate 边界：状态机与落盘规则归 `yi-agent-kanban-runner`，宿主 RPC 与会话中断归 `yi-agent-app-server`，前端不做业务状态机猜测。
- 不新增第三方依赖，不修改 `Cargo.toml` 依赖项或 `rust-version`。
- 颜色全部使用现有语义 CSS 变量 / Tailwind 工具类（如 `trace-danger`、`fg-muted`、`line-strong`），不硬编码十六进制色值。
- 严格区分既有 `mergeCancel`（「取消排队」）与新增 `cancelCard`（「取消任务」），不得破坏现有测试。

---

## 5. 验证与测试要求

1. **`yi-agent-kanban-runner`**：
   - 覆盖 6 种非终态（`PreQueued`、`Queued`、`Running`、`NeedsYou`、`AwaitingMerge`、`MergeQueued`）取消均成功变为 `Cancelled`、写入 `terminal_at`、清空 `detail` 与 `merge_queued_at`、清零 `auto_merge_opt_out`、并返回卡片原 `thread_id`。
   - 覆盖清理 `pending_stale_resumes`。
   - 覆盖终态（`Done`、`Failed`、`Cancelled`）与未知卡均返回 `Denied`。
   - 覆盖 `dispatch.rs` 中 `is_write("cancel_card") == true`、参数校验及 `cancelled`/`denied` JSON 形状。
   - 覆盖正在合并（`merging`）的卡片被 `cancel_card` 后，不直接删除合并安全门，而在会话变为 `idle` 后由现有安全门自动放行。
2. **`yi-agent-app-server`**：
   - 覆盖 `kanban/cancelCard` 鉴权（非 `Control` 拒绝）、未知项目拒绝、转发 runner 成功并当存在活跃 session 时发送中断信号并返回 `sessionInterrupted: true`。
   - 覆盖无活跃会话 / `thread_id` 为 `null` 时仍返回 `{ status: "cancelled", sessionInterrupted: false }`。
   - 覆盖 runner 返回 `denied` 时原样透传。
3. **`desktop`**：
   - `KanbanCardDrawer.test.tsx`：非终态显示「取消任务」、终态隐藏；点击展开内联确认面板；「暂不取消」收起且不调用 `onCancelCard`；「确认取消」触发 `onCancelCard(card.id)`；动态风险提示正确覆盖普通卡 / `running` 卡 / `merging` 卡 / 有未终态下游卡（排除已终态下游卡）；切换卡片自动收起确认面板；`merge_queued` 同时显示「取消排队」与「取消任务」。
   - `ProjectKanban.test.tsx`：点击确认后发起 `kanban/cancelCard` RPC、触发 `refresh()`；被拒时在错误横幅展示 `reason`。
