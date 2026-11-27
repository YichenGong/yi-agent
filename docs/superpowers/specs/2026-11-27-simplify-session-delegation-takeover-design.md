# 会话委派极简化：移除跨驱动/跨重启 StopUnproven 锁死，改为静默接管

**日期**：2026-11-27
**状态**：Approved（待实现）
**关联历史文档**：取代 `docs/superpowers/specs/2026-11-25-session-stop-unproven-reconciliation-design.md` 中阶段二、阶段三对会话委派侧的复杂核销与人工解封方案。

---

## 1. 背景与问题

当前会话委派机制在 `runtime.sqlite` 的 `session_host_executions` 表里采用"开回合先记账、收尾必交停止证明（`joined && tools_stopped`）、缺证明则永久拒绝换代"的严格不变量。

在单机桌面应用中，这套机制带来了与收益不成正比的复杂度和致命体验问题：

1. **任何非优雅退出都会永久锁死会话**：桌面端崩溃、被强杀（`SIGKILL`）、断电、或在回合收尾与发送 `Stopped` 帧之间断开连接，都会在 `session_host_executions` 留下未结算行。
2. **重启无法自愈**：每次启动 daemon 都会生成新的 `generation`，而写停止证明要求出示旧代的内存态 live binding；新进程在协议上无法为旧行作证，只能永久返回 `SessionFailureCode::StopUnproven`。
3. **无用户解封路径**：桌面端向用户展示"这个会话有一个旧执行没有被证明停止，暂时不能派活；重启应用不会清除，需要人工解封"，但全仓没有任何 UI、CLI 或 RPC 解封入口。

## 2. 设计原则

1. **极简优先**：单机桌面 agent 不应维护分布式强一致式的跨重启停止证明账本。
2. **保留进程内安全网**：同一进程内，同一会话的回合互斥、旧 turn capability 失效、并发 `prepare` 的 CAS 竞争保护以及会话身份校验保持不变。
3. **信任 LLM 能力**：跨重启或崩溃后极少数偶发的工作区残留，不需要用"永久封禁派活"来防御；直接静默接管，信任 LLM 自行感知与处理。

## 3. 范围界定

### 3.1 本次包含（会话委派侧）
- `yi-agent-store`：`prepare_session` 换代逻辑、`commit_session_binding` 旧执行清理。
- `yi-agent-subagent`：回合结束上报停止失败改为 best-effort（不再阻塞后续回合）、移除 `StopUnproven` 特判文案拼接。
- `yi-agent-app-server`：不再因为收尾上报失败向前端发送 `stop_unrecorded` 警告。
- `desktop`：`delegationStatus.ts` 移除 `stop_unproven` 与 `stop_unrecorded` 误导文案特判。
- 对应单元/集成测试更新。

### 3.2 本次明确不包含
- **前台根生命周期侧**（`foreground_freeze` / `foreground_stop_evidence` / `ForegroundRootRecovery.tsx` / TUI `/recover-root`）：属于另一套独立机制，本次不动，后续按需独立清理。
- **SQLite 表结构变更**：不删除或修改 `session_host_executions` DDL，保持与现有本地数据库完全向后兼容。
- **协议枚举破坏性变更**：保留 `SessionFailureCode::StopUnproven` 枚举变体，避免破坏已有 wire/serde 兼容；只是 `prepare_session` 不再产生该错误码。

## 4. 详细设计

### 4.1 后端换代：静默淘汰未结算旧执行（`yi-agent-store`）

**现状**：
`RuntimeCoordinator::prepare_session`（`yi-agent-store/src/runtime/session_delegation.rs`）在驱动换代时调用 `settle_replaced_driver`，若 `session_host_executions` 存在未结算行且无法提供满足 7 项 fence 校验的 `StopEvidence`，则直接返回 `SessionFailureCode::StopUnproven`。

**改造**：
1. 在 `prepare_session` 中移除 `settle_replaced_driver` 的阻断门禁（不再因未结算旧行返回 `StopUnproven`）。
2. 在 `Repository::commit_session_binding`（`yi-agent-store/src/repository/session_container.rs`）的同一事务内，在推进 `binding_epoch` / `driver_epoch` 并写入新 owner 的同时，直接将该 `root_task_id` 下所有 `phase IN ('starting', 'running', 'unknown')` 的旧执行行清理掉（`DELETE FROM session_host_executions WHERE root_task_id = ?1 AND phase IN ('starting', 'running', 'unknown')`）。
   - 用 `DELETE` 而非伪造 `StopEvidence`：语义清晰、不造假证据，且能自动清理历史存量卡死的旧行。
   - 放在同一事务内：保证 CAS（`expected_binding_epoch`）失败时不会误删当前活跃驱动的执行记录；只有成功夺得新 epoch 的驱动才会清掉旧驱动遗留行。
3. 保留的约束（**全部不动**）：
   - `role != TaskRole::SessionContainer` → `AuthorityDenied`
   - `record.closed` → `SessionClosed`
   - `authenticate_session_identity` → 身份校验失败拒绝
   - 并发 `prepare_session` 的 `expected_binding_epoch` CAS → 败方得 `StaleBinding`
   - `begin_session_turn` / `end_session_turn` / `authorize_session_write` → 同一会话同时只有一个打开的 turn；旧 binding / 旧 turn capability 在换代或回合结束后立即失效。

**效果**：
- 无论上次是因为应用重启、daemon 重启、桌面端强杀，还是本地已有历史存量未结算行，新驱动下一次 `prepare_session` 都会通过身份校验与 CAS 后**静默接管**，立即恢复派活。
- 旧驱动/旧回合如果仍在内存中尝试操作，会因为 `binding_epoch` / `driver_epoch` / live binding 不匹配而被立刻拒绝（`StaleBinding` / `StaleTurn`）。

### 4.2 客户端与驱动侧：收尾上报降级为 best-effort（`yi-agent-subagent` & `yi-agent-app-server`）

**现状**：
- `yi-agent-subagent/src/delegation.rs` 在回合结束上报停止失败时记录 `unconfirmed_turn` / `unrecorded_stop`，下回合派活前强制重试；且 `failure_from_client` 对 `StopUnproven` 拼接"重启应用也无法清除"。
- `yi-agent-app-server/src/server/driver/turn_driver.rs` 在收尾失败时向前端发送 `thread/delegationStatus/updated`（`code: "stop_unrecorded"`）。

**改造**：
1. `yi-agent-subagent/src/delegation.rs`：
   - 移除 `failure_from_client` 中对 `StopUnproven` 的中文文案拼接（直接返回 `DelegationFailure::from_client(error)`）。
   - 回合收尾（`close_turn` / `finish_turn`）仍然尽力关闭 turn（`end_session_turn`）并上报停止，但若上报停止失败，只打 `tracing::warn`，不再阻断下一回合的 `prepare_turn`，也不再因为旧回合未确认停止而让整个会话进入 `refused` 状态。
2. `yi-agent-app-server/src/server/driver/turn_driver.rs`：
   - 回合收尾上报停止失败时仅记 warn 日志，不再发送 `code: "stop_unrecorded"` 的 `delegationStatus/updated` 警告横幅。

### 4.3 桌面前端：移除误导文案（`desktop`）

**现状**：
`desktop/src/lib/delegationStatus.ts` 对 `stop_unproven` 和 `stop_unrecorded` 硬编码了固定文案（包括"重启应用不会清除，需要人工解封"）。

**改造**：
- `describeDelegationFailure` 移除 `stop_unproven` 和 `stop_unrecorded` 两个 `case`，直接返回 `failure.reason`。
- `DelegationWarningNotice` 保留用于展示真正需要用户知道的委派不可用原因（例如 `session_closed`、`unavailable`）。

## 5. 测试与验收标准

1. **接管与自愈测试（`yi-agent-store` & `yi-agent-subagent`）**：
   - 构造会话存在未结算 `starting` / `running` / `unknown` 执行行，换代（同代换 host 或跨代重启 daemon）调用 `prepare_session`：必须**成功返回新 binding**，不再返回 `StopUnproven`，且未结算旧行被清除。
   - 接管后立刻开启新回合、调用委派写接口：必须成功。
2. **进程内安全网不退化测试**：
   - 旧 binding / 旧 turn capability 在被新驱动接管后继续调用 `begin_session_turn` / `authorize_session_write` / `open_host_control`：仍必须被拒绝（`StaleBinding` / `StaleTurn` / `StaleGeneration`）。
   - 并发 `prepare_session` CAS 竞争：仍只有一个胜出，败方收到 `StaleBinding`。
   - `SessionClosed`、`AuthorityDenied`、身份校验失败用例全部保持通过。
3. **收尾失败不锁死测试（`yi-agent-subagent` & `yi-agent-app-server`）**：
   - 回合结束时停止上报失败，下一回合仍可正常准备和派活，不向前端发送 `stop_unrecorded` 警告。
4. **前端单测（`desktop`）**：
   - `delegationStatus.test.ts` 更新为验证 `describeDelegationFailure` 透传 `failure.reason`，不再存在"需要人工解封"文案。
5. **项目进度文档**：
   - 实现完成时同步更新 `docs/project-management/subagent-runtime.md`，记录本次会话委派极简化变更，并明确不再需要原阶段二/阶段三的会话委派核销与人工解封方案。
