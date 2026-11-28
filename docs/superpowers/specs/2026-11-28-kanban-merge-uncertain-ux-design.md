# 减少合并 `uncertain` 状态与桌面端在线解锁（方案 1）

日期：2026-11-28
分支：`feat/kanban-merge-uncertain-ux`

## 1. 背景与问题

在 `2026-11-28-kanban-merge-restart-settle-design.md` 之后，仅插件 daemon 重启且原会话仍在内存 `loaded` 时的合并已能自动结算。但在日常使用中，重启（尤其是整个 Desktop / app-server 重启）非常常见，目前仍存在三类明显体验问题：

1. **Desktop / app-server 重启必进 `uncertain`**：重启后原合并会话变为 `not_loaded`（`driver_observation` 映射为 `alive: false, idle: false`）。即使对应卡片已经处于明确收尾状态（如 `Done`）且主仓库已干净，新 daemon 接管 `Accepted` 后第一拍看到 `!fact.alive`，仍会立即将其改写为 `Uncertain` 并锁死后续合并队列。
2. **派发瞬间重启一刀切进 `uncertain`**：`inspect_on_startup` 对处于 `Pending` 的记录无条件降级为 `Uncertain`，即便对应卡片已经明确收尾且主仓库没有任何未完成 git 操作。
3. **一旦进入 `uncertain`，UI 与 CLI 都极难处理**：
   - `list()` 的 `merging` 仅看 `merge.lock.holder`，导致卡住的卡片在桌面端明明已在「已完成」列，却依然挂着「合并中」标签，完全看不到 `uncertain` 原因。
   - 现有 `merge-finish --recover` 要求先停 daemon 以独占 `plugin.lock`，但桌面端监督器会在数百毫秒内自动拉起 daemon，手动停进程 + 恢复几乎必然撞上 `"the plugin (or its daemon) is still running"`。
   - 桌面端看板没有任何操作入口处理 `uncertain`。

## 2. 目标与非目标

### 目标

- **重启安全自动收敛**：在 `Accepted` 会话已卸载（`!fact.alive`）或启动遇到 `Pending` 时，只要对应卡片已处于明确收尾状态、绑定未变且主仓库没有进行中的 git 操作，自动清理记录、释放合并门并推进队列，不再转入 `uncertain`。
- **在线恢复闭环**：由运行中的 daemon 提供 `merge_recover` 在线恢复能力（通过查询 IPC 与宿主 `kanban/mergeRecover` RPC 暴露），并在 CLI `merge-finish --recover` 中优先走在线恢复、daemon 未运行时回退离线恢复。
- **桌面端清晰展示与一键解锁**：`uncertain` 不再显示为「合并中」；看板顶部常驻「合并待确认」提示条，展示原因、关联会话入口及对应的一键解锁按钮（卡片已收尾时直接解锁；卡片仍 `Running` 时一步完成「标为已完成 / 转为待处理」并解锁）。

### 非目标

- 不在卡片仍处于 `Running` 且无人工确认时自动放门（避免主仓库残留未提交半成品改动时放行下一张卡合并）。
- 不允许在线恢复强行中断处于 `Pending` 或 `Accepted` 的正常进行中合并。
- 不改变「损坏的 `merge.attempt.json` / 孤儿 `merge.lock.holder` 保守阻塞」的底线；损坏文件仍不自动删除，由界面提示人工检查。
- 不修改 `merge.attempt.json` 版本号（仍为 v1，新增字段向后兼容）。

## 3. 设计方案

### 3.1 主仓库 git 安全判据（`git_merge_clean`）

在 `yi-agent-kanban-runner` 中新增纯只读检查函数 `is_target_git_clean(project_root: &Path) -> Result<bool, String>`：

1. 通过 `git -C <project_root> rev-parse --git-dir` 解析主仓库真实 `.git` 目录（兼容普通仓库与 worktree 指针文件；命令失败或退出码非 0 一律返回 `Err`，调用方保守视为不安全）。
2. 检查该 git 目录下是否存在以下任何进行中状态文件/目录：
   - `index.lock`
   - `MERGE_HEAD`
   - `REBASE_HEAD`
   - `rebase-merge`
   - `rebase-apply`
   - `CHERRY_PICK_HEAD`
   - `REVERT_HEAD`
3. 全部不存在返回 `Ok(true)`；任一存在返回 `Ok(false)`（并附带命中的标记名用于错误提示）。

该判据只检查主仓库是否处于正在写入或未完成的 git 事务中，不要求工作区 `git status` 完全无未跟踪文件（避免把用户的临时笔记误判为合并冲突）。

### 3.2 重启安全自动收敛

#### A. `Accepted` 会话已卸载（`!fact.alive`）

在 `BoardService::release_gate_when_the_merge_is_over` 中，当满足以下全部条件时：
- `record.phase == MergePhase::Accepted`
- `!pending`（本进程无在飞 `ResumeForMerge` / `LaunchForMerge`）
- `accepted_on_tick.is_some_and(|accepted| tick_seq > accepted)`
- `finished`（卡片存在、绑定 `thread_id` 与 `expected_workdir` 未变、且 `is_merge_settled_state(card.state)` 为真，即 `Done` / `Failed` / `Cancelled` / `NeedsYou` / `AwaitingMerge`）
- `fact.is_some_and(|fact| !fact.alive)`

行为改为：
- 调用 `is_target_git_clean(&self.project_root)`：
  - 返回 `Ok(true)`：执行与正常 `alive && idle` 相同的放门流程（CAS 删除 `merge.attempt.json` → 清 `merge_gate` / `merge_accepted_on_tick` / lease → CAS 清 `merge.lock.holder` → 清卡片 `detail`）。
  - 返回 `Ok(false)` 或 `Err(_)`：降级写为 `MergePhase::Uncertain`，并在 `reason` 中记录具体阻塞原因（例如发现 `MERGE_HEAD` 或 git 探测失败）。
- 当 `fact == None`（尚未收到该会话观测）或卡片仍为 `Running` / 排队态时，保持现有保守行为：前者继续等待，后者不自动放门。

#### B. 启动遇到 `Pending`

在 `BoardService::recover_merge_attempt_on_startup` 中处理 `Pending` 记录时：
- 不再在 `merge_attempt::inspect_on_startup` 中直接无条件落盘 `Uncertain`，而是由 `inspect_on_startup` 返回 `StartupCheck::Pending(record)`，交由持有 `project_root` 与 `board.json` 上下文的 `BoardService` 决策：
  - 若 `board.json` 严格可读、对应卡片存在且处于 `is_merge_settled_state(card.state)`、且 `is_target_git_clean(&self.project_root) == Ok(true)`：
    - CAS 删除 `merge.attempt.json` 并清理对应的 `merge.lock.holder`，返回 `Ok(None)`（无需阻塞，日志记录自动收敛）。
  - 否则（卡片仍 `Running` / `MergeQueued` / 不存在，或主仓库 git 不干净 / 探测失败）：
    - 将记录改写为 `MergePhase::Uncertain`（附带 `reason`），返回 `Ok(Some(reason))`。

#### C. `MergeAttemptRecord` 记录原因字段

在 `MergeAttemptRecord` 中增加向后兼容字段：

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub reason: Option<String>,
```

- 保持 `ATTEMPT_VERSION = 1`，旧版没有 `reason` 字段的记录可无损反序列化为 `None`。
- 所有调用 `mark_merge_uncertain` 或写入 `Uncertain` 的路径均将可读原因写入 `reason`。
- `BoardService::list()` 在顶层 `merge_attempt` 对象中透出 `"reason": record.reason`。

### 3.3 在线恢复能力（Daemon + App-Server + CLI）

#### A. Daemon 侧：`BoardService::merge_recover` 与 dispatch

新增 `BoardService::merge_recover(&self, card_id: &str, action_id: &str, target_state: Option<CardState>) -> Result<MergeRecoverResult, String>`：

1. 校验 `target_state`（若提供）只允许为 `CardState::Done` 或 `CardState::NeedsYou`，否则拒绝。
2. 校验 `is_target_git_clean(&self.project_root)`：若返回 `Ok(false)` 或 `Err(e)`，直接拒绝并返回可读错误（列出残留 git 标记，提示先在主仓库完成或中止 git 操作）。
3. 进入 `persist::with_board(&self.state_dir, |board| ...)` 原子执行：
   - 严格读取 `merge.attempt.json`；若不存在或损坏则拒绝。
   - 校验 `record.phase == MergePhase::Uncertain`（禁止打断 `Pending` / `Accepted`）。
   - 校验 `record.card_id == card_id` 且 `record.action_id == action_id`。
   - 检查对应卡片：
     - 若卡片存在且 `card.state == CardState::Running`：必须提供 `target_state`（`Done` 或 `NeedsYou`）；未提供则拒绝。提供时在同一持锁事务中将卡片状态更新为 `target_state`（转 `Done` 时清 `detail`）。
     - 若卡片已非 `Running` 或已不存在/归档：无需 `target_state`（若传了且与终态冲突则拒绝）。
   - 删除 `merge.attempt.json`。
4. 清理 daemon 内存与锁状态：
   - 清 `inner.merge_gate = None`、`inner.merge_accepted_on_tick = None`、从 `inner.leases` 移除该卡。
   - 清理 `merge.lock.holder`。
5. 返回 `{ "status": "recovered", "card_id": ..., "action_id": ..., "card_state": ... }`。

在 `dispatch.rs` 中注册 `"merge_recover"`（同时纳入 mutating 方法白名单，走 daemon 查询 socket 转发），入参：
- `card_id`: 必填非空字符串
- `action_id`: 必填非空字符串
- `target_state`: 可选 `"done" | "needs_you"`

#### B. 宿主 App-Server 侧：`kanban/mergeRecover`

在 `yi-agent-app-server/src/rpc/kanban.rs` 中新增 `"kanban/mergeRecover"`：
- 与 `kanban/mergeRequest` / `kanban/mergeCancel` 共享同一套 `Scope::Control` 权限检查、已登记 `project` 校验与 `query_project_command` 转发模式。
- 入参：`{ project: string, cardId: string, actionId: string, targetState?: "done" | "needs_you" }`。
- 转发给看板方法 `"merge_recover"`，参数映射为 `{ card_id, action_id, target_state }`。
- 同步登记到 `thread_index` 的 Domain 路由测试与 `kanban.rs` RPC 集成测试。

#### C. CLI 侧：`merge-finish --recover` 在线优先

`superpowers-kanban merge-finish <card-id> --recover --attempt <action-id> --ack-stopped [--state done|needs_you]`：
- 若能连上运行中的项目 daemon 查询 socket：直接发送 `merge_recover` 在线完成恢复，不再要求先停 daemon。
- 若 daemon 未运行（socket 不存在或连接被拒）：回退到现有的 `merge_attempt::recover_offline` 离线恢复逻辑，保持离线排障能力。

### 3.4 桌面端 UI 呈现与一键处理

#### A. 修正 `merging` 语义

在 `BoardService::list()` 中：
- 卡片字段 `merging` 仅在「存在 `merge_attempt` 且其 `phase` 为 `Pending` 或 `Accepted` 且 `record.card_id == card.id`」时为 `true`（兼容无 `merge_attempt` 仅旧版 holder 的极老数据）。
- 当 `merge_attempt.phase == Uncertain` 时，该卡片的 `merging` 为 `false`，不再在已完成/其他列误显示「合并中」。

#### B. 前端数据模型（`desktop/src/lib/kanbanColumns.ts`）

新增顶层解析函数 `parseMergeBlock(board: unknown): KanbanMergeBlock | null`，提取两种阻塞视图：
- `kind: "uncertain"`：来自 `board.merge_attempt`（当 `phase === "uncertain"`），包含 `cardId`、`actionId`、`threadId?`、`reason?`。
- `kind: "corrupt"`：来自 `board.merge_blocked_reason`（非空字符串，表示记录损坏无法在线自动清理），包含 `reason`。

`mergeBusy` 判定同步纳入 `mergeBlock !== null`，确保阻塞期间其他 `awaiting_merge` 卡片按钮仍显示「加入合并队列」。

#### C. 顶部「合并待确认」提示条（`desktop/src/components/ProjectKanban.tsx`）

在四列正上方渲染提示条（位于现有 `actionError` 附近）：
- **`kind === "uncertain"`**：
  - 标题：「合并待确认」（展示对应卡片标题，若卡片已归档则展示 `cardId`）。
  - 正文：展示 `reason`（若缺失则回落为默认说明「上次合并在重启或异常中断后未能自动确认，合并队列已暂停」）。
  - 快捷入口：若 `threadId` 存在且传入了 `onOpenThread`，提供「打开会话」按钮。
  - 操作按钮（按看板中是否找到对应卡片及其状态分支）：
    - 卡片处于 `running`：提供 **「标为已完成并解锁」**（`targetState: "done"`）与 **「转为待处理并解锁」**（`targetState: "needs_you"`）。
    - 卡片已收尾（如 `done` / `needs_you` / `awaiting_merge` / `failed` / `cancelled`）或卡片已不在当前可见列表中：提供 **「确认并解锁」**（不传 `targetState`）。
  - 点击调用 `call("kanban/mergeRecover", { project, cardId, actionId, targetState })`，按钮进入提交中状态防重复点击；成功后立即 `refresh()`，失败时在 `actionError` 中显示后端返回的明确原因（如主仓库仍有 `MERGE_HEAD`）。
- **`kind === "corrupt"`**：
  - 标题：「合并状态异常」，展示 `reason`，不提供误导性的在线一键删除按钮，提示人工检查状态文件。

## 4. 变更文件清单

- `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge.rs`（或独立小模块）：新增 `is_target_git_clean` 与对应单元测试。
- `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`：
  - `MergeAttemptRecord` 新增向后兼容的 `reason: Option<String>`。
  - `StartupCheck` 新增 `Pending(MergeAttemptRecord)` 变体，`inspect_on_startup` 将 `Pending` 交由 `BoardService` 决策。
- `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`：
  - `release_gate_when_the_merge_is_over` 在 `Accepted + finished + !fact.alive` 时按 `is_target_git_clean` 自动收敛或落盘带 `reason` 的 `Uncertain`。
  - `recover_merge_attempt_on_startup` 处理 `StartupCheck::Pending` 的自动收敛或降级 `Uncertain`。
  - 新增 `merge_recover` 方法；`list()` 修正 `merging` 判定并透出 `merge_attempt.reason`。
- `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs` & `main.rs`：
  - 注册 `merge_recover` dispatch；CLI `merge-finish --recover` 优先在线调用并支持可选 `--state`，daemon 未运行时回退离线恢复。
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`（及 `server/tests/kanban.rs`、`server/tests/thread_index.rs`）：
  - 新增 `kanban/mergeRecover` RPC 转发与测试。
- `desktop/src/lib/kanbanColumns.ts` & `desktop/src/components/ProjectKanban.tsx`（及对应单测）：
  - 解析 `merge_attempt` / `merge_blocked_reason`，渲染顶部「合并待确认」处理条与一键解锁交互。

## 5. 验收与测试矩阵

1. **git 安全检查**：主仓库干净返回 `Ok(true)`；分别存在 `index.lock`、`MERGE_HEAD`、`REBASE_HEAD`、`rebase-merge`、`rebase-apply`、`CHERRY_PICK_HEAD`、`REVERT_HEAD` 时返回 `Ok(false)`；非 git 目录返回 `Err`。
2. **`Accepted` + 会话 `not_loaded` 自动收敛**：
   - 卡片已 `Done`（或 `NeedsYou`/`AwaitingMerge`/`Failed`/`Cancelled`）且主仓库干净 → 自动清理 `merge.attempt.json`、`merge.lock.holder`、`merge_gate`，下一拍推进排队合并卡。
   - 卡片已 `Done` 但主仓库存在 `MERGE_HEAD` → 转 `Uncertain` 且记录原因，不放门。
   - 卡片仍 `Running` 且会话 `not_loaded` → 不自动放门。
3. **启动 `Pending` 自动收敛**：
   - 卡片已 `Done` 且主仓库干净 → 启动时直接清理残留 `Pending` 与 holder，返回 `Ok(None)`。
   - 卡片仍 `Running` 或主仓库存在 `index.lock` → 降级为 `Uncertain` 并写入原因。
4. **在线恢复 `merge_recover`**：
   - 卡片已 `Done` + `Uncertain` + 仓库干净 → 成功释放，队列恢复。
   - 卡片仍 `Running` + 未传 `target_state` → 拒绝；传 `done` 或 `needs_you` → 原子更新卡片状态并解锁。
   - 处于 `Accepted` 或 `Pending` 时调用 → 拒绝（不打断正常合并）。
   - `action_id` 不匹配或主仓库存在 `MERGE_HEAD` → 拒绝。
   - CLI `merge-finish --recover` 在 daemon 运行时走在线恢复成功，不报 `"still running"`。
5. **App-Server RPC**：`kanban/mergeRecover` 权限校验、项目校验、参数校验与转发到 `merge_recover` 的端到端测试通过。
6. **桌面端 UI**：
   - `uncertain` 状态下卡片不再显示「合并中」，顶部展示「合并待确认」条及原因；
   - 卡片已 `Done` 时展示「确认并解锁」，卡片 `Running` 时展示「标为已完成并解锁」与「转为待处理并解锁」；
   - 点击后调用 `kanban/mergeRecover` 并在成功后刷新板面、失败时展示错误。
7. **门禁**：Rust 侧 `cargo fmt --all` + `just ci` 全绿；桌面端 `npm test` + `npm run build` 全绿。
