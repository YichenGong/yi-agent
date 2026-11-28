# 回合内 StaleGeneration 自动刷新与单次无缝重试设计

**日期**：2026-11-28
**状态**：Approved（已入队看板）
**关联文档**：
- `docs/superpowers/specs/2026-11-22-session-spawn-always-available-design.md`（回合内 `TurnSlot` 与工具常驻设计）
- `docs/superpowers/specs/2026-11-27-simplify-session-delegation-takeover-design.md`（跨代静默接管，移除 `StopUnproven` 锁死）

---

## 1. 背景与问题

在长回合会话（典型如 kanban 卡片执行会话）中，单次 turn 会持续数分钟并多次调用 `spawn_agent` 等委派工具。如果后台 runtime daemon 在回合进行中途发生重启换代（生成新的 `daemon generation`），会出现以下现象：

1. 本回合开始时由 `TurnSlot` 缓存的 `SessionTurnClient` 仍持有上一代 daemon 签发的 `SessionTurn`（其中 `turn.fence.generation` 为旧值）。
2. 工具发起派活请求（如 `SpawnApplicationChild`）后，新 daemon 在 `authorize_session_write` 入口检测到 `turn.fence.generation != self.generation`，直接返回：
   ```text
   SessionDelegationRejected { failure: SessionFailure { code: StaleGeneration, reason: "the turn belongs to an older daemon generation" } }
   ```
3. 由于 `TurnSlot` 内部使用 `OnceLock<Attempt>`，一旦建立成功便永久锁死在同一份 `SessionTurnClient` 上，不会在回合内刷新；工具层也未对 `StaleGeneration` 做恢复，导致该错误直接暴露给模型，且同一回合内后续所有派活都会持续失败。

### 为什么保留 `StaleGeneration` 校验，而不在服务端移除

1. **新 daemon 内存中没有旧 turn 记录**：`SessionDelegationState`（`bindings` / `turns`）刻意设计为纯内存态，重启即清空。即使跳过 `generation` 校验，后续查 `state.turns` 仍会因无匹配 turn 返回 `AdmissionClosed` / `StaleBinding`。
2. **保留进程内与跨代安全网**：`StaleGeneration` 明确区分“daemon 已换代、需要重绑”与“回合已关闭 / 权限被拒”，避免把旧代次残留调用误当成本代次有效请求。

---

## 2. 设计原则与边界

1. **只对明确拒绝重试，绝不对不确定传输错误重试**：
   - 仅当 daemon 明确返回 `IpcResponse::SessionDelegationRejected { failure }` 且 `failure.code == SessionFailureCode::StaleGeneration` 时触发刷新与重试。此时请求在入口校验阶段即被拒绝，保证未产生任何副作用（不会重复创建子任务）。
   - 连接断开（`Transport`）、超时（`Timeout`）等无法确认是否已落盘的错误，保持现有“绝不重试”红线。
   - `StaleTurn`（本地已关闭）、`SessionClosed`、`AuthorityDenied`、`StaleBinding`、`AdmissionClosed` 等其他拒绝码不触发本次刷新重试。
2. **单次重试上限**：同一次工具调用最多刷新并重试 **1 次**。若刷新失败，或刷新后第二次发送仍失败，直接将错误返回给模型，避免死循环。
3. **跨线程单飞（Single-Flight）**：同一回合内多个并发工具调用同时撞上 `StaleGeneration` 时，通过 `Arc::ptr_eq` 比对只重建一次，后到线程复用刷新后的新 `SessionTurnClient`。
4. **回合关闭守卫不退化**：`TurnSlot::close_local()` 一旦调用，刷新路径在进入前与重建后均检查 `closed` 标志；若回合已关闭或刷新期间被关闭，立刻本地关闭新 turn 并返回 `StaleTurn`，不泄露“活”回合。
5. **不改动服务端协议与校验逻辑**：`yi-agent-store` 与 `yi-agent-lifecycle` 保持不变，全部改动收敛在客户端 `yi-agent-subagent`（及必要时的测试夹具）。

---

## 3. 详细设计

### 3.1 `TurnSlot` 状态模型与受控刷新（`yi-agent-subagent/src/turn_slot.rs`）

**现状**：
`TurnSlot` 使用 `attempt: OnceLock<Attempt>` 缓存建立结果，写入一次后无法替换。

**改造**：
将 `attempt` 替换为 `Mutex<SlotState>`，对外保持原有 5 个方法（`seed`、`acquire`、`close_local`、`execution`、`finish`）的行为契约完全一致，并新增 `refresh_if_stale`：

```rust
enum SlotState {
    Empty,
    Ready(Attempt),
}
```

#### 3.1.1 并发协调与锁粒度
- 为避免持锁调用同步 IPC（`prepare` 闭包内部会锁 `ThreadDelegation` 并做网络/IPC 往返），使用两把职责分离的同步原语，或显式状态机（如 `Mutex<SlotState>` 配合 `Condvar` 的 single-flight 状态 `Empty / Establishing / Ready(Attempt)`）：
  - `close_local()` 只读写原子标志 `closed` 并在已存在 `Turn` 时调 `turn.close_locally()`，**绝不阻塞在 IPC 建立过程中**。
  - `acquire()` 看到 `Empty` 时将状态置为 `Establishing` 并释放锁执行 `prepare`；并发进入的线程看到 `Establishing` 时在 `Condvar` 上等待，完成后共享同一次结果。这完全等价于原有 `OnceLock::get_or_init` 的单飞与线程安全语义。
  - 若 `prepare` 闭包 panic，通过 drop guard 将状态恢复为 `Empty` 并唤醒等待线程，避免永久卡死。

#### 3.1.2 `refresh_if_stale` 语义
新增公开方法：

```rust
pub fn refresh_if_stale(&self, stale: &Arc<SessionTurnClient>) -> Result<Arc<SessionTurnClient>, DelegationFailure>
```

执行顺序：
1. 若 `self.closed.load(Ordering::Acquire)` 为 `true`，立即返回 `Err(self.stale_turn())`。
2. 加锁检查当前状态：
   - 若为 `Ready(Ok((current, _)))` 且 **`!Arc::ptr_eq(current, stale)`**：说明别的并发线程已经刷新成功，直接克隆 `current` 返回（不重复重建）。
   - 若为 `Establishing`：在 `Condvar` 上等待该次建立/刷新结束，再重新检查（若结果已换成新 `Turn` 则直接复用）。
   - 若为 `Ready(Ok((current, _)))` 且 **`Arc::ptr_eq(current, stale)`**（或 `Empty` / `Ready(Err(_))`）：
     - 先调用 `stale.close_locally()`，确保旧客户端不再发出任何新请求；
     - 将状态置为 `Establishing`，释放锁，调用刷新闭包（见 3.2）；
     - 拿到新 `Attempt` 后重新加锁写回 `Ready(new_attempt)`，唤醒等待者；
     - **关闭竞态二次检查**：若此时 `self.closed.load(Ordering::Acquire)` 为 `true`，且新结果为 `Ok((new_turn, _))`，立刻调用 `new_turn.close_locally()` 并返回 `Err(self.stale_turn())`。
3. 刷新成功后，slot 中保存的 `(turn, execution)` 同步更新为新代次的元组。回合结束时 `TurnSlot::execution()` 与 `TurnSlot::finish()` 自动退役新代次的执行与回合；旧代次的未结算执行已在新驱动 `prepare_session` 接管时被事务清理（见 2026-11-27 spec）。

#### 3.1.3 `TurnSlot` 构造器变更
`TurnSlot` 持有两个闭包（或一个带 `refresh: bool` 参数的 `establish` 闭包）：
- `prepare`（首次建立）：保持现有行为，先 `guard.confirm_previous_close()?`，再 `guard.prepare_turn(&turn_id)`。
- `refresh`（代次刷新）：调用 `guard.refresh_turn_for_stale_generation(&turn_id)`。

测试夹具 `for_test_with` 保持兼容，另提供 `for_test_with_refresh` 供单元测试注入可控的刷新序列与竞态门。

---

### 3.2 `ThreadDelegation` 换代刷新路径（`yi-agent-subagent/src/delegation.rs` & `thread_root.rs`）

在 `ThreadDelegation` 上新增方法：

```rust
pub fn refresh_turn_for_stale_generation(&mut self, turn_id: &str) -> PreparedTurn
```

按顺序执行：

1. **清理旧代次本地残留**：
   - `self.root.forget_session_container()`：丢弃指向旧 generation 的容器地址缓存。
   - `self.host = None`：丢弃绑定了旧 generation 的 `SessionHost`，确保重建新 host 而不重发旧 binding。
   - `self.unconfirmed_turn = None` / `self.unrecorded_stop = None`：旧 daemon 已重启，旧回合/旧执行的关闭与停止确认在旧进程内已无意义，且新驱动接管时会在事务内清掉旧未结算行；清空它们避免阻塞本次重建。
2. **同步刷新托管模式授权（仅 Managed 模式）**：
   - 若 `self.authority` 是 `Some(ForegroundAuthority::Managed(_))`：
     - 调用 `self.root.refresh_managed_root_authorization()`（新增于 `ThreadRoot`）：先对 `self.managed` 调用 `revoke_thread(&application_root_key(&self.thread_id))` 清除旧 generation 的缓存授权条目，再通过 `context.resolve(...)` 从托管存储/broker 获取新代次的 `RootAuthorization`。
     - 若获取成功：更新 `self.authority = Some(ForegroundAuthority::Managed(new_auth))` 与 `self.managed_run_id = Some(new_auth.client_run_id)`。
     - 若获取失败（如无 broker 或 broker 拒绝）：返回 `PreparedTurn::NotReady(DelegationFailure::Refused(AuthorityDenied, ...))` 或 `Unavailable`，**绝不降级为 Embedded resume secret**。
   - 若为 Embedded 模式（`None` 或 `Some(ForegroundAuthority::Embedded)`）：无需向 broker 申请，直接沿用本地 resume secret。
3. **重建绑定、开新回合、登记执行**：
   - 直接调用 `self.prepare_turn(turn_id)`（内部已包含 `attach_session_container` → 重建 `SessionHost` → `prepare` → `begin_turn` → `register_execution`，以及 `Connect` 失败时 `binding.repair()` 后重试一次的完整自愈链路）。

> **说明**：如果当前进程里的 `RuntimeBinding` 尚未察觉底层 socket 已切换（例如同路径新 daemon 已启动，socket 仍可连通但内部 generation 已变），`attach_session_container` 会重新发送 `AttachSessionContainer` 给新 daemon，随后 `SessionHost::prepare` 以 `current_binding: None` 发起 `PrepareSessionDelegation` 完成新代次静默接管，并由新 daemon 签发带有新 `generation` 的 `SessionBinding` 和 `SessionTurn`。

---

### 3.3 工具层单次无缝重试（`yi-agent-subagent/src/lib.rs`）

新增一个内部判定函数：

```rust
fn is_stale_generation_response(response: &yi_agent_store::ipc::IpcResponse) -> bool {
    matches!(
        response,
        yi_agent_store::ipc::IpcResponse::SessionDelegationRejected { failure }
            if failure.code == yi_agent_lifecycle::session_delegation::SessionFailureCode::StaleGeneration
    )
}
```

以及两个小辅助函数覆盖全部五个会话委派工具：

1. **单请求写/读辅助**：`send_write_with_stale_refresh` / `send_read_with_stale_refresh`
   - 适用于 `send_message`、`cancel_agent`、`wait_agent`、`inspect_agent`（及不带 fork 的 `spawn_agent`）：
   - 流程：
     1. 持当前 `turn` 发请求；
     2. 若返回 `Ok(resp)` 且 `is_stale_generation_response(&resp)`：
        - 调 `let fresh_turn = slot.refresh_if_stale(&turn)`；
        - 刷新成功则用 `fresh_turn` 再发一次同一请求并返回第二次结果；
        - 刷新失败则直接返回刷新失败对应的 `ToolResult::error`；
     3. 其他任何结果（成功、其他业务拒绝、`Transport`、`Timeout`）原样返回，不重试。
2. **`spawn_agent` 的 fork 感知流程**：
   - `spawn_agent` 可能包含两步 IPC：`session_fork_token`（`BeginForkUpload` + `AppendForkChunk`）和 `SpawnApplicationChild`。
   - 情况 A：`BeginForkUpload` 返回 `StaleGeneration`：
     - 调 `slot.refresh_if_stale(&turn)` 拿到 `fresh_turn`，用 `fresh_turn` 重新执行一次 fork 上传与 `SpawnApplicationChild`。
   - 情况 B：`BeginForkUpload` 成功（或无需 fork），但 `SpawnApplicationChild` 返回 `StaleGeneration`：
     - 清理旧 `fork_token`（best-effort `AbortForkUpload`）；
     - 调 `slot.refresh_if_stale(&turn)` 拿到 `fresh_turn`；
     - 若本次调用需要 fork（`ForkChoice::Yes` 或 `ForkChoice::Default`），因为新 daemon 内存中没有旧的 `fork_token`，必须用 `fresh_turn` 重新执行一次 `session_fork_token`，再发 `SpawnApplicationChild`。
   - 整次 `spawn_agent::call` 共享一个 `retried: bool` 标志，**全流程最多触发 1 次刷新重试**（避免 `BeginForkUpload` 刷新一次、`SpawnApplicationChild` 又刷新一次）。

---

## 4. 错误处理与安全不变量核对

| 场景 | 预期行为 | 安全保证 |
|---|---|---|
| 写请求收到 `StaleGeneration` | 刷新一次并重发，成功则模型无感知 | 请求在 daemon 入口被拒，零副作用 |
| 刷新后第二次仍收到 `StaleGeneration` 或其他错误 | 直接返回错误，不再重试 | 防止反复重启导致死循环 |
| 写请求收到 `Transport` / `Timeout` | 不刷新、不重试，直接报错 | 避免“已落盘但丢回执”导致重复派活 |
| 回合已结束（`close_local`）后收到 `StaleGeneration` | `refresh_if_stale` 返回 `StaleTurn` | 绝不给已结束回合重开新 turn |
| 并发 2+ 工具同时收到 `StaleGeneration` | 仅 1 个线程重建，其余复用新 `Turn` | 避免重复 `prepare`/`begin_turn` 覆盖彼此 |
| 托管模式换代但 broker 拒绝 | 返回拒绝错误，不回退 Embedded | 保持托管鉴权 fail-closed 边界 |
| 刷新成功后回合正常结束 | `finish()` 关新 turn，`record_stopped()` 退役新 execution | 收尾账本与实际代次一致 |

---

## 5. 测试与验收标准

### 5.1 `TurnSlot` 单元测试（`yi-agent-subagent/src/turn_slot.rs`）
1. **`refresh_if_stale` 替换成功**：初始 `acquire` 拿到 `turn_1`/`exec_1`，调用 `refresh_if_stale(&turn_1)` 后 `turn_1.is_closed()` 为真，返回 `turn_2`，且 `slot.execution()` 更新为 `exec_2`，后续 `acquire()` 直接返回 `turn_2`。
2. **并发单飞去重**：8 个线程拿着同一个 `turn_1` 同时调 `refresh_if_stale(&turn_1)`，刷新闭包只被调用 1 次，所有线程拿到同一个 `turn_2`。
3. **关闭守卫**：
   - `close_local()` 后调 `refresh_if_stale` → 返回 `StaleTurn`，不调用刷新闭包。
   - 刷新执行窗口内并发调用 `close_local()` → 新建的 `turn_2` 被本地关闭，返回 `StaleTurn`。
4. **刷新闭包 panic 恢复**：刷新闭包 panic 后状态不永久卡在 `Establishing`。

### 5.2 工具与驱动集成测试（`yi-agent-subagent/tests/session_delegation_client.rs` 或 `attach_delegation.rs`）
1. **端到端换代无缝派活（Embedded 模式）**：
   - 起 daemon A → 开 turn → `spawn_agent`（`fork: false`）成功；
   - 停 daemon A，在同路径起 daemon B（新 generation）；
   - **不结束当前回合**，再次调用 `spawn_agent`（分别测 `fork: false` 与 `fork: true`）→ 必须无缝成功返回 `queued`，不暴露 `StaleGeneration`；
   - 同一回合内继续调用 `send_message` / `cancel_agent` / `wait_agent` → 直接复用新 turn 成功，不再触发二次刷新。
2. **托管模式（Managed）换代刷新**：
   - 模拟托管 broker 在旧 generation 授权条目被吊销后下发新 generation 授权 → 遇到 `StaleGeneration` 时自动吊销旧条目、向 broker 重新申请并派活成功；broker 拒绝时返回错误且不降级为 Embedded。
3. **单次重试上限**：
   - 脚本化假 daemon 连续两次返回 `StaleGeneration` → 刷新只执行 1 次，第二次拒绝原样返回给调用方。
4. **非 `StaleGeneration` 不重试**：
   - 传输断开、超时、`SessionClosed`、`AuthorityDenied` 均不触发刷新重试。

### 5.3 项目进度文档
实现完成并合入前，同步更新 `docs/project-management/subagent-runtime.md`（若适用），登记该项回合内换代自愈能力与对应测试验收命令。
