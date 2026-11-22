# 会话永远可委派：工具常驻与调用时自愈 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让会话根（`SessionContainer`）在任何运行时状态下都保留五个委派工具，并在调用时按需自愈地建立本回合 turn，同时不放松任何授权、栅栏与关闭判定。

**Architecture:** 三层改动。(1) store 层：`activate_application_root` 改为角色感知，只拒绝显式关闭的容器，历史终态一律放行且不写状态；`sync_foreground_root_running` 为容器终态加一条“只设 objective”的分支。(2) subagent 层：把 `ThreadDelegation` 提升为会话级 `Arc<Mutex<_>>`，引入每回合新建的 `TurnSlot`（`OnceCell` 单飞）替代“准备好的 `Arc<SessionTurnClient>`”，五个工具改为持有 slot；`install_turn_tools` 先摘再**无条件**注册；同时给 `unconfirmed_turn` 加一条“调用内确认一次”的清除路径。(3) 宿主层：TUI 的 activation 失败不再丢弃 prompt，headless 不再中止 run。

**Tech Stack:** Rust 2024 edition（workspace）、tokio、rusqlite、async-trait、nextest、wiremock（仅 live/e2e 才用真实网络，本计划全部用临时 socket/SQLite）。

## Global Constraints

- 严禁在 `main` 分支改代码。所有任务在 `.worktrees/spawn-always-available`（分支 `docs/session-spawn-always-available`）中进行。
- 每完成一个任务：`cd yi-agent-rs && cargo fmt --all`，然后 `cargo nextest run --all-features -p <crate> -E 'test(<前缀>)'` 必须通过。
- 合并前在 `yi-agent-rs/` 下跑 `just ci`，必须全绿。
- 不新增 `SessionFailureCode` 变体；错误码只用既有枚举（`SessionClosed` / `AuthorityDenied` / `StaleTurn` / `StaleGeneration` / `StaleBinding` / `StopUnproven` / `OwnerConflict` / `AdmissionClosed` / `SessionIdentityRequired` / `CorruptAttachment` / `ProtocolMismatch`）。
- 不引入 `delegation_disabled` 这个错误码：用户显式禁用时工具不装配。
- 所有新测试函数名以 `session_spawn_always_available` 开头。
- 不给子 agent（`Execution`）改工具装配：`DaemonSpawnAgentTool` / `DaemonApplicationSpawnAgentTool` 的注册路径保持原样。
- 不把历史 `stalled` 写成 `running`；不重开 attempt；不重跑 child。
- 不自动重放“结果不确定”的写（`SessionClientError::Transport` / `Timeout`）；只有 `Connect`（`never_reached_a_daemon()`）允许修复后重试一次。
- 注释与文档用中文；代码标识符与日志字段保持英文，与现有风格一致。
- 提交信息用 conventional commits，**不加** `Co-Authored-By`。

---

### Task 1: 容器 activation 只看 closed，不看历史

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs:1798-1861`（`activate_application_root`）
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs:7087-7132`（`sync_foreground_root_running`）
- Test: `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`

**Interfaces:**
- Consumes: `repository.session_container(&TaskId) -> Result<Option<SessionContainerRecord>, RepositoryError>`（已有，`repository/session_container.rs:116`，记录含 `closed: bool`）；`supervisor.set_objective(&TaskId, String) -> Result<(), String>`（已有，`supervisor.rs:699`，不检查任务状态）。
- Produces: `activate_application_root` 对未关闭容器的**任意**历史状态返回 `Ok(())`，且不写 `tasks.state_json` / `delivery_json` / `attempts`；对 `closed = 1` 返回 `RuntimeCoordinatorError::SessionDelegation { code: SessionClosed, .. }`。`Execution` 角色行为完全不变。

**背景（必读）:**
- `activate_application_root_once`（`repository/application_root.rs:176`）的 SQL 只匹配 `state_json = 'queued'`，其它状态返回 `Ok(false)`。
- 当前 `activate_application_root` 在 `activated == false` 时只接受 `"running"` / `"paused"`，其余报 `application root cannot be activated from state {s}`（`runtime.rs:1852-1860`）。
- `sync_foreground_root_running` 在 `other if other.is_terminal()` 处报 `terminal application root cannot be activated`（`runtime.rs:7124-7127`）。
- `admit_session_container` 内部是 `reduce_task(AdmissionGranted)` → `transition(task, Running)`（`supervisor.rs:1998-2010`、`task.rs:1011`），而 `Stalled -> Running` 在 `can_transition_to` 里非法（`task.rs:168-219`）。**所以终态必须绕开它。**

- [ ] **Step 1: 写失败测试（历史 stalled 可激活且不改历史）**

在 `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs` 末尾追加。该文件已 import `send_request`、`IpcRequest`、`IpcResponse`，并已有 `Daemon::start_with_factory` 的使用先例（见同文件 `application_root_activate_marks_the_foreground_root_running_without_starting_a_worker`）。

```rust
/// S1: a container whose history says `stalled` must still be activatable, and
/// activation must leave every historical fact untouched.
#[test]
fn session_spawn_always_available_stalled_container_activates_without_rewriting_history() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let workspace = std::path::PathBuf::from("/tmp/yi-agent-test-project");

    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "always-available-stalled".into(),
            workspace,
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };

    // Rewrite history to `stalled` behind the daemon's back, the way a previous
    // crashed turn left it. This is evidence, not a gate.
    let before = read_container_history(&database, &root_task_id);
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE tasks SET state_json = 'stalled' WHERE id = ?1",
            rusqlite::params![root_task_id],
        )
        .unwrap();
    let stalled = read_container_history(&database, &root_task_id);
    assert_eq!(stalled.0, "stalled");

    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::ActivateApplicationRoot {
                session_id,
                root_task_id: root_task_id.clone(),
                capability: message_capability,
                objective: "resume after a stall".into(),
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootActivated,
        "a stalled container must activate: history is evidence, not a gate"
    );

    assert_eq!(
        read_container_history(&database, &root_task_id),
        stalled,
        "activation must not rewrite state_json, delivery_json, or the attempt"
    );
    assert_ne!(before, stalled);
}

/// Reads `(state_json, active_attempt_id, terminal_json)` for a container.
fn read_container_history(
    database: &std::path::Path,
    root_task_id: &str,
) -> (String, String, Option<String>) {
    let connection = rusqlite::Connection::open(database).unwrap();
    let (state, attempt): (String, String) = connection
        .query_row(
            "SELECT state_json, active_attempt_id FROM tasks WHERE id = ?1",
            rusqlite::params![root_task_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let terminal: Option<String> = connection
        .query_row(
            "SELECT terminal_json FROM attempts WHERE id = ?1",
            rusqlite::params![attempt],
            |row| row.get(0),
        )
        .unwrap();
    (state, attempt, terminal)
}
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(session_spawn_always_available_stalled_container_activates_without_rewriting_history)'`

Expected: FAIL，`send_request(...).unwrap()` panic，消息含 `application root cannot be activated from state stalled`。

- [ ] **Step 3: 在 `activate_application_root` 里加 closed 检查与角色分流**

把 `runtime.rs` 里 `activate_application_root` 的 `authorize_application_root(...)` 之后到函数结束，替换为：

```rust
        self.authorize_application_root(session, root_task, capability)?;
        // 会话容器的墓碑与历史状态是两件事：关闭是永久拒绝，历史只是证据。
        // 子 agent（Execution）不查容器记录，保持原有行为。
        let (role, closed) = {
            let repository = self
                .repository
                .lock()
                .expect("runtime repository mutex poisoned");
            let role = repository.task_role(root_task)?;
            let closed = if role == TaskRole::SessionContainer {
                repository
                    .session_container(root_task)?
                    .is_some_and(|record| record.closed)
            } else {
                false
            };
            (role, closed)
        };
        if role == TaskRole::SessionContainer && closed {
            return Err(RuntimeCoordinatorError::SessionDelegation {
                code: yi_agent_lifecycle::session_delegation::SessionFailureCode::SessionClosed,
                reason: format!("session {} is closed", root_task),
            });
        }
        let attempt = {
            let supervisor = self.supervisor(session)?;
            let supervisor = supervisor.lock().await;
            supervisor
                .task(root_task)
                .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
                .active_attempt_id()
                .clone()
        };
        let activated = self
            .repository
            .lock()
            .expect("runtime repository mutex poisoned")
            .activate_application_root_once(root_task, &attempt, &objective)?;
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        if activated {
            supervisor
                .set_objective(root_task, objective)
                .map_err(RuntimeCoordinatorError::Supervisor)?;
            sync_foreground_root_running(&mut supervisor, root_task)?;
            return Ok(());
        }

        let current_state = self
            .repository
            .lock()
            .expect("runtime repository mutex poisoned")
            .task_state(root_task)?;
        match current_state.as_str() {
            "running" => {
                sync_foreground_root_running(&mut supervisor, root_task)?;
                Ok(())
            }
            "paused" => {
                self.repository
                    .lock()
                    .expect("runtime repository mutex poisoned")
                    .transition_task_and_attempt(
                        root_task,
                        &attempt,
                        "running",
                        RuntimeEvent::TaskStarted,
                    )?;
                sync_foreground_root_running(&mut supervisor, root_task)?;
                Ok(())
            }
            // 容器：任何历史状态都只意味着「本回合的委派上下文可用」，不是
            // 「这个容器还在跑 worker」。只设 objective，不写库、不转状态。
            other if role == TaskRole::SessionContainer => {
                supervisor
                    .set_objective(root_task, objective)
                    .map_err(RuntimeCoordinatorError::Supervisor)?;
                let _ = other;
                Ok(())
            }
            _ => Err(RuntimeCoordinatorError::Supervisor(format!(
                "application root cannot be activated from state {current_state}"
            ))),
        }
    }
```

- [ ] **Step 4: 运行测试，确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(session_spawn_always_available_stalled_container_activates_without_rewriting_history)'`

Expected: PASS

- [ ] **Step 5: 写失败测试（closed 容器仍被拒）**

在 `runtime_ipc.rs` 追加：

```rust
/// S2: the tombstone is a permanent refusal, and activation is the newest place
/// that must honour it.
#[test]
fn session_spawn_always_available_closed_container_refuses_activation() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let workspace = std::path::PathBuf::from("/tmp/yi-agent-test-project");

    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "always-available-closed".into(),
            workspace,
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };

    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE session_containers SET closed = 1 WHERE root_task_id = ?1",
            rusqlite::params![root_task_id],
        )
        .unwrap();

    let error = send_request(
        daemon.socket_path(),
        IpcRequest::ActivateApplicationRoot {
            session_id,
            root_task_id: root_task_id.clone(),
            capability: message_capability,
            objective: "must not activate".into(),
        },
    )
    .unwrap_err();
    assert!(
        format!("{error}").contains("SessionClosed"),
        "a closed container must refuse activation with SessionClosed, got {error}"
    );
}
```

- [ ] **Step 6: 运行测试，确认它已通过（Step 3 已覆盖）**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(session_spawn_always_available_closed_container_refuses_activation)'`

Expected: PASS。若 FAIL 且错误是 `TaskNotFound`，说明 `session_containers` 行尚未生成；先 `AttachApplicationRoot` 后立刻写 `closed`，不要插入 sleep。

- [ ] **Step 7: 写失败测试（Execution 行为未变）**

在 `runtime_ipc.rs` 追加（用现有 `TextCompletionFactory`（`runtime_ipc.rs:281`）让子任务停在排队，只验证 activation 层的角色分流）：

```rust
/// S3: an execution root keeps its old refusal. Only containers got the new
/// "history is not a gate" rule.
#[test]
fn session_spawn_always_available_execution_root_still_refuses_terminal_activation() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let workspace = std::path::PathBuf::from("/tmp/yi-agent-test-project");
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "always-available-exec".into(),
            workspace,
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };

    // Turn the row into an execution-shaped task: no container record, terminal.
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute(
            "UPDATE tasks SET role = 'execution', state_json = 'completed' WHERE id = ?1",
            rusqlite::params![root_task_id],
        )
        .unwrap();
    connection
        .execute(
            "DELETE FROM session_containers WHERE root_task_id = ?1",
            rusqlite::params![root_task_id],
        )
        .unwrap();

    let error = send_request(
        daemon.socket_path(),
        IpcRequest::ActivateApplicationRoot {
            session_id,
            root_task_id: root_task_id.clone(),
            capability: message_capability,
            objective: "must not activate".into(),
        },
    )
    .unwrap_err();
    assert!(
        format!("{error}").contains("cannot be activated"),
        "an execution root keeps its terminal refusal, got {error}"
    );
}
```

- [ ] **Step 8: 运行测试；若 `role` 列名不同则先查真实 schema**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(session_spawn_always_available_execution_root_still_refuses_terminal_activation)'`

若报 `no such column: role`，先执行 `sqlite3 <临时库> ".schema tasks"` 确认列名（本仓库 `tasks` 用 `role` 列，`task_role()` 读它）；按实际列名修正 SQL 后重跑。Expected: PASS。

- [ ] **Step 9: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cargo nextest run --all-features -p yi-agent-store -E 'test(session_spawn_always_available)'
git add yi-agent-rs/crates/yi-agent-store/src/runtime.rs yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs
git commit -m "feat(store): activate a container by role, not by its history"
```

---

### Task 2: 让 `ThreadDelegation` 可共享，并引入每回合的 `TurnSlot`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`（在 `pub mod delegation;` 附近加 `pub mod turn_slot;`，先 grep 现有 `mod` 列表）
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs`（`#[cfg(test)] mod tests`）

**Interfaces:**
- Consumes: `ThreadDelegation::prepare_turn(&mut self, turn_id: &str) -> PreparedTurn`（已有，`delegation.rs:286`）；`PreparedTurn::{Ready { turn: Arc<SessionTurnClient>, execution: ExecutionIdentity }, NotReady(DelegationFailure)}`（已有，`delegation.rs:104`）。
- Produces（本任务的完整对外面，后续任务只用这些）：
  - `pub struct TurnSlot`
  - `TurnSlot::new(driver: Arc<Mutex<ThreadDelegation>>, turn_id: impl Into<String>) -> TurnSlot`
  - `TurnSlot::seed(&self, prepared: PreparedTurn)` — 宿主把回合开始时的准备结果填进来（`NotReady` 故意不填）
  - `TurnSlot::acquire(&self) -> Result<Arc<SessionTurnClient>, DelegationFailure>` — 单飞建立
  - `TurnSlot::turn_id(&self) -> &str`
  - `TurnSlot::close_local(&self)`
  - `TurnSlot::execution(&self) -> Option<ExecutionIdentity>`
  - `TurnSlot::finish(&self, driver: &mut ThreadDelegation) -> bool`（Task 4/5 才用到；Task 2 先只保证 `acquire`/`seed`/`close_local` 编译通过）

**为什么 `ThreadDelegation` 要共享：** 驱动必须跨回合存活（它承载 resume secret、host、guardian 授权，重建一次就多一次 driver 换代），而 slot 必须每回合新建（它绑定本回合的 turn id）。两者只能靠 `Arc<Mutex<ThreadDelegation>>` 并存：`TurnSlot::new` 拿 `Arc` 的克隆，宿主保留本体。`TurnSlot` 的 `prepare` 闭包在锁内**同步**调用 `prepare_turn`，因此不存在 `MutexGuard` 跨 `.await` 的可能（编译期就会拒绝，因为 `std::sync::MutexGuard` 不是 `Send`）。

Task 5 的 `turn_driver.rs` 与 Task 6 的 TUI/headless 只改各自的 `Option<ThreadDelegation>` 声明与取锁方式，不改这个模块的对外面。

- [ ] **Step 1: 写失败测试（单飞 + 建立失败仍返回原因）**

创建 `turn_slot.rs`，先只放测试与最小骨架：

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 单飞：同一回合的并发 acquire 只允许建立一次。
    #[test]
    fn session_spawn_always_available_slot_establishes_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let slot = TurnSlot::for_test(Arc::clone(&calls), "no runtime");
        let first = slot.acquire();
        let second = slot.acquire();
        assert!(first.is_err() && second.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the slot must try once per turn");
    }
}
```

- [ ] **Step 2: 运行，确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(session_spawn_always_available_slot_establishes_once)'`

Expected: 编译失败，`TurnSlot` 未定义。

- [ ] **Step 3: 实现 `TurnSlot`**

写入 `turn_slot.rs`：

```rust
//! 一个回合独占的委派上下文。
//!
//! 生命周期与 `ThreadDelegation` 不同：驱动是会话级（承载 resume secret、
//! host、guardian 授权），slot 是回合级。回合末 `close_local` 之后，任何
//! 调用只能看到 `StaleTurn`，不会借到下一回合的秘密。

use crate::delegation::{DelegationFailure, PreparedTurn, ThreadDelegation};
use crate::session_delegation::SessionTurnClient;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// 一次建立尝试的结果。`OnceLock` 保证只写一次，也就保证了单飞。
///
/// 带着 `ExecutionIdentity` 一起存：回合末 `record_stopped` 要它，而那个值只在
/// 建立时拿到一次。让 slot 持有它，工具与回合末逻辑就都能从同一处取，
/// 不必再让宿主在别处并行维护一份。
type Turn = Arc<SessionTurnClient>;
type Attempt = Result<(Turn, yi_agent_lifecycle::foreground::ExecutionIdentity), DelegationFailure>;

/// 建立动作。生产环境就是 `driver.prepare_turn`；测试注入一个可计数的闭包，
/// 这样不需要真的起一个 daemon 也能验证“只尝试一次”。
type Prepare = Box<dyn Fn() -> Attempt + Send + Sync>;

pub struct TurnSlot {
    turn_id: String,
    attempt: OnceLock<Attempt>,
    prepare: Prepare,
    closed: AtomicBool,
}

impl TurnSlot {
    /// 生产入口：本回合的建立动作是 `driver.prepare_turn(turn_id)`。
    ///
    /// 锁只包住同步的 `prepare_turn`，绝不跨 `.await`：`std::sync::Mutex`
    /// 的 guard 不是 `Send`，一旦有人把它带过 await 边界，编译期就会报错，
    /// 而不是在运行时变成一把静默的跨任务锁。
    pub fn new(driver: Arc<Mutex<ThreadDelegation>>, turn_id: impl Into<String>) -> Self {
        let turn_id = turn_id.into();
        let owned = turn_id.clone();
        Self {
            turn_id,
            attempt: OnceLock::new(),
            prepare: Box::new(move || {
                // 同名遮蔽：闭包捕获的是 `Arc`，锁出来的才是可变的驱动。
                let mut guard = driver.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                match guard.prepare_turn(&owned) {
                    PreparedTurn::Ready { turn, execution } => Ok((turn, execution)),
                    PreparedTurn::NotReady(failure) => Err(failure),
                }
            }),
            closed: AtomicBool::new(false),
        }
    }

    /// 固定失败的夹具：只为证明 `acquire` 的行为，不构造真 turn。
    #[cfg(test)]
    pub(crate) fn for_test(
        calls: Arc<std::sync::atomic::AtomicUsize>,
        reason: &'static str,
    ) -> Arc<Self> {
        Self::for_test_with(calls, move || {
            Err(DelegationFailure::Unavailable(reason.to_string()))
        })
    }

    /// 可编程夹具：S5 需要「第 1 次失败、第 2 次成功」这种序列。
    #[cfg(test)]
    pub(crate) fn for_test_with(
        calls: Arc<std::sync::atomic::AtomicUsize>,
        prepare: impl Fn() -> Attempt + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            turn_id: "turn-test".into(),
            attempt: OnceLock::new(),
            prepare: Box::new(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                prepare()
            }),
            closed: AtomicBool::new(false),
        })
    }

    /// 把宿主在回合开始时那次“尽力而为”的准备结果填进来。
    ///
    /// `NotReady` 故意不填：留给 `acquire` 在调用时重试一次，而不是把一次
    /// 瞬时失败当成这回合的最终结论。
    pub fn seed(&self, prepared: PreparedTurn) {
        if let PreparedTurn::Ready { turn, execution } = prepared {
            let _ = self.attempt.set(Ok((turn, execution)));
        }
    }

    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    /// 停止新调用并关掉已经建立的 turn。
    ///
    /// 只关本地：daemon 侧的结束仍由回合末的 `finish_turn` 负责，因为那一步还要
    /// 带上停止证明。这里只保证“这一回合的 slot 不会再发出新写入”。
    pub fn close_local(&self) {
        self.closed.store(true, Ordering::Release);
        if let Some(Ok((turn, _))) = self.attempt.get() {
            turn.close_locally();
        }
    }

    /// 本回合建立成功时的那份执行身份，供回合末记录停止证明。
    pub fn execution(&self) -> Option<yi_agent_lifecycle::foreground::ExecutionIdentity> {
        match self.attempt.get() {
            Some(Ok((_, execution))) => Some(execution.clone()),
            _ => None,
        }
    }

    /// 回合末告诉 daemon 这一回合结束了。
    ///
    /// 收在这里而不是让宿主自己找 turn：turn 是 slot 的私有状态，宿主只该知道
    /// “这个回合结束了”。未建立起 turn 的回合无事可做，返回 `false` 供调用方
    /// 跳过停止证明。
    pub fn finish(&self, driver: &mut ThreadDelegation) -> bool {
        let Some(Ok((turn, _))) = self.attempt.get() else {
            return false;
        };
        driver.finish_turn(turn);
        true
    }

    /// 拿到本回合可用的 turn；没有就当场建立一次。
    pub fn acquire(&self) -> Result<Turn, DelegationFailure> {
        // 本地先判：回合已关闭的调用不必再碰驱动，也不必排队等锁。
        if self.closed.load(Ordering::Acquire) {
            return Err(DelegationFailure::Refused(
                yi_agent_lifecycle::session_delegation::SessionFailure::new(
                    yi_agent_lifecycle::session_delegation::SessionFailureCode::StaleTurn,
                    format!("turn {} was closed locally", self.turn_id),
                ),
            ));
        }
        let attempt = self.attempt.get_or_init(&self.prepare);
        match attempt {
            Ok((turn, _)) => Ok(Arc::clone(turn)),
            Err(failure) => Err(failure.clone()),
        }
    }
}
```

说明：`seed` 与 `acquire` 都不需要 `&Arc<Self>`，工具持 `Arc<TurnSlot>` 只是为了让
每回合新建的 slot 能活到本回合结束。`get_or_init(&self.prepare)` 直接接受
`&Box<dyn Fn() -> Attempt + Send + Sync>`（`FnOnce` 由 `&F: Fn` 满足），这是 `OnceLock`
的标准用法。

**为什么用 `OnceLock` 而不是 `OnceCell::get_or_try_init`：** 后者失败不留值，同一回合的
第二次调用会再发一次 `prepare`/`begin`，而 `begin_session_turn` 是写操作——重发等于重放
一次“结果不确定的写”，与本设计「不确定的写不重放」相矛盾。每回合只尝试一次，把失败也
当作本回合的结论缓存到回合末；下一回合换新 slot，自然重新尝试。

- [ ] **Step 4: 运行，确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(session_spawn_always_available_slot_establishes_once)'`

Expected: PASS

- [ ] **Step 5: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cargo nextest run --all-features -p yi-agent-subagent -E 'test(session_spawn_always_available_slot_establishes_once)'
git add yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs yi-agent-rs/crates/yi-agent-subagent/src/lib.rs
git commit -m "feat(subagent): add a per-turn delegation slot with single-flight"
```

---

### Task 3: 五个工具改为持有 slot，`install_turn_tools` 先摘再无条件装

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:1862-2200`（五个 `SessionTurn*Tool` 结构体与 `impl Tool`）
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs:157-177`（`install_turn_tools`）
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:1820-1858`（`register_session_turn_tools` 改为接收 slot）
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`

**Interfaces:**
- Consumes: `TurnSlot`（Task 2）。
- Produces: `pub fn register_session_turn_tools(registry: &mut ToolRegistry, slot: Arc<TurnSlot>, controller: SandboxController, thread_id: Option<String>, caller: CallerContext)`；`pub fn install_turn_tools(registry: &mut ToolRegistry, slot: Arc<TurnSlot>, prepared: PreparedTurn, controller: SandboxController, thread_id: Option<String>, caller: CallerContext) -> Option<DelegationFailure>`（返回值从 `Result` 改为可选失败，**永远会注册工具**）。

- [ ] **Step 1: 写失败测试（准备失败时工具仍在) **

在 `attach_delegation.rs` 追加：

```rust
/// S4: a turn that could not prepare still offers all five tools. The failure
/// is a fact the tools report, not a reason to remove them.
#[test]
fn session_spawn_always_available_tools_survive_a_failed_prepare() {
    let mut registry = yi_agent_core::ToolRegistry::new();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let slot = yi_agent_subagent::turn_slot::TurnSlot::for_test(
        std::sync::Arc::clone(&calls),
        "daemon is down",
    );
    let failure = yi_agent_subagent::delegation::install_turn_tools(
        &mut registry,
        slot,
        yi_agent_subagent::delegation::PreparedTurn::NotReady(
            yi_agent_subagent::delegation::DelegationFailure::Unavailable("daemon is down".into()),
        ),
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            yi_agent_tools::SandboxMode::ReadOnly,
            false,
        ),
        None,
        yi_agent_subagent::CallerContext::unbound(),
    );
    assert!(failure.is_some(), "the failure is still reported");
    for name in yi_agent_subagent::delegation::DELEGATION_TOOL_NAMES {
        assert!(
            registry.get(name).is_some(),
            "{name} must remain in the registry after a failed prepare"
        );
    }
}
```

- [ ] **Step 2: 运行，确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent --test attach_delegation -E 'test(session_spawn_always_available_tools_survive_a_failed_prepare)'`

Expected: 编译失败（`install_turn_tools` 签名不匹配 / `TurnSlot::for_test` 不可见）。

- [ ] **Step 3: 改 `install_turn_tools`**

在 `delegation.rs` 里替换整个函数：

```rust
/// Installs this turn's delegation tools, replacing whatever was there.
///
/// 摘掉旧实例是必须的：clone 来的实例绑的是上一回合的 slot。但**摘完一定重新装**，
/// 无论 `prepared` 成不成功——工具的“在不在”不表达“能不能派”，后者由 daemon 在
/// 每次写入时判定。失败只作为返回值上报。
pub fn install_turn_tools(
    registry: &mut yi_agent_core::ToolRegistry,
    slot: std::sync::Arc<crate::turn_slot::TurnSlot>,
    prepared: PreparedTurn,
    controller: yi_agent_tools::SandboxController,
    thread_id: Option<String>,
    caller: crate::CallerContext,
) -> Option<DelegationFailure> {
    for name in DELEGATION_TOOL_NAMES {
        registry.remove(name);
    }
    // 先按引用分离“有没有失败”，再把 prepared 交给 slot——不能 match 后再 move，
    // 那样 `prepared` 已经被移动进 match 的臂里。
    let failure = match &prepared {
        PreparedTurn::Ready { .. } => None,
        PreparedTurn::NotReady(failure) => Some(failure.clone()),
    };
    slot.seed(prepared);
    crate::register_session_turn_tools(registry, slot, controller, thread_id, caller);
    failure
}
```

- [ ] **Step 4: 改 `register_session_turn_tools` 与五个工具**

把 `register_session_turn_tools` 的 `turn: Arc<SessionTurnClient>` 参数换成
`slot: std::sync::Arc<crate::turn_slot::TurnSlot>`，并把五个结构体字段改成
`slot: Arc<TurnSlot>`。

每个 `impl Tool for SessionTurn*Tool` 的 `call` 开头统一插入：

```rust
        let turn = match self.slot.acquire() {
            Ok(turn) => turn,
            Err(failure) => {
                return ToolResult::error(format!(
                    "{} rejected {}: {} ({})",
                    "delegation",
                    "spawn request",
                    failure.reason(),
                    failure.code()
                ));
            }
        };
```

然后把原来所有 `self.turn` 替换为 `turn`（`SessionTurnSpawnAgentTool` 里
`session_fork_token(&args, &self.turn, ...)` → `&turn`；`self.turn.send(...)` → `turn.send(...)`）。
`spawn_agent` 的文案保持不变。

**`ensure_open()` 要保留，不要删。** 它和 slot 的 `closed` 标记看似重复，实际覆盖面不同：
slot 的标记只在 `close_local()` 之后生效，而 `turn` 可能被别处（例如 `finish_turn` 的
`turn.close_locally()`，见 `session_delegation.rs:404`）关掉。删掉它会让“回合已关、
slot 还持有缓存 turn”这条路径一路走到 daemon 才被拒；保留则本地就能说出 `StaleTurn`，
而且是同一条错误码，不会报两次（`acquire` 成功返回时才轮到它）。

- [ ] **Step 5: 运行，确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent --test attach_delegation -E 'test(session_spawn_always_available_tools_survive_a_failed_prepare)'`

Expected: PASS

- [ ] **Step 6: 修既有测试的编译错误**

`install_turn_tools` / `register_session_turn_tools` 的调用点共有：
`yi-agent-subagent/tests/attach_delegation.rs:249`、`:1278`、`session_delegation_client.rs:253`、`:298`、
`yi-agent-app-server/src/server/driver/turn_driver.rs:413`、`yi-agent/src/main.rs:3017` 与 `:4609`。

测试里的调用点按新签名改：构造一个 `TurnSlot`（用 `TurnSlot::for_test`，或先
`TurnDelegation` + `TurnSlot::new`），其余参数不变。

Run: `cd yi-agent-rs && cargo check --all-features -p yi-agent-subagent --tests`

Expected: 只剩测试调用点的参数错误，逐个修到通过。

- [ ] **Step 7: 补 S5 —— 宿主 seed 失败后，调用仍会真正建立一次**

S5 的实质是「工具存在 + 调用时才建立」：宿主在回合开始那次尽力而为的准备失败，
`seed` 不会把失败写进 slot，于是 `acquire` 首次被调用时才执行建立动作，且只执行一次。

在 `turn_slot.rs` 的 `#[cfg(test)] mod tests` 追加：

```rust
    /// S5: a seeded failure is not a verdict. The first call still establishes,
    /// and later calls share that one attempt.
    #[test]
    fn session_spawn_always_available_seeded_failure_still_establishes_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let slot = TurnSlot::for_test(Arc::clone(&calls), "the seeded prepare failed");
        // 回合开始那次尽力而为失败：`seed` 故意不写，slot 保持空白。
        slot.seed(PreparedTurn::NotReady(DelegationFailure::Unavailable(
            "the seeded prepare failed".into(),
        )));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "seed must not prepare");

        let first = slot.acquire();
        let second = slot.acquire();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the first call establishes, the second shares the same attempt"
        );
        assert_eq!(format!("{:?}", first.unwrap_err()), format!("{:?}", second.unwrap_err()));
    }
```

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(session_spawn_always_available_seeded_failure_still_establishes_once)'`

Expected: PASS。真正「建立成功并 spawn」的路径由 Task 7 的端到端测试证明；
这条只钉住 slot 的状态机（seed 不写、首次建立、之后共用）。

- [ ] **Step 8: 补 S13 —— guardian 明确拒绝仍是阻断**

`refused` 是 guardian 对「这台宿主能否委派」作出的决定，不是瞬时故障，所以在
`prepare_turn` 里永远先于任何重试返回 `AuthorityDenied`（`delegation.rs:296-303`）。
这条不需要新代码，只要钉住顺序：即使调用时自愈，也不能把「不」变成「是」。

在 `attach_delegation.rs` 追加（该文件已有 `ThreadDelegation::for_thread` + 真实 daemon 的
用法）：

```rust
/// S13: a guardian's "no" is a decision, not a transient failure. Tools stay
/// installed, the call reports `authority_denied`, and nothing is retried.
#[test]
fn session_spawn_always_available_refused_authority_stays_blocked() {
    use yi_agent_subagent::delegation::{DelegationFailure, PreparedTurn, ThreadDelegation};
    use yi_agent_subagent::thread_root::ForegroundAuthority;

    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let models = isolated_models_path(repo.path());
    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(&cfg, runtime.path().to_path_buf(), &models)
            .expect("a clean git repo must attach"),
    );
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        models,
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    let mut driver =
        ThreadDelegation::for_thread(Arc::clone(&root), &repo.path().join(".session-identities"));
    driver.set_authority(ForegroundAuthority::Refused("no lease for you".into()));

    match driver.prepare_turn("turn-refused") {
        PreparedTurn::NotReady(DelegationFailure::Refused(failure)) => {
            // `SessionFailureCode` 没有 `Display`，只有 `Debug` 与 serde 的
            // `snake_case`。断言 `Debug`，避免为一个测试给生产类型加 impl。
            assert_eq!(format!("{:?}", failure.code), "AuthorityDenied");
        }
        other => panic!("a refused authority must stay refused, got {other:?}"),
    }
}
```

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent --test attach_delegation -E 'test(session_spawn_always_available_refused_authority_stays_blocked)'`

Expected: PASS。`ForegroundAuthority::Refused(String)` 定义在
`yi-agent-subagent/src/thread_root.rs:157`（不在 crate 根，导入路径是
`yi_agent_subagent::thread_root::ForegroundAuthority`）。

- [ ] **Step 9: 补 S6 —— 已结束回合返回 `StaleTurn`，不借新回合的秘密**

同一文件追加。这条与 S5 是一对：S5 证明「没准备好也能自愈」，S6 证明确实被关掉的回合
不会再借出任何 turn。

```rust
/// S6: a closed slot refuses with the stable `StaleTurn` code and never prepares.
#[test]
fn session_spawn_always_available_closed_slot_reports_stale_turn() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let slot = yi_agent_subagent::turn_slot::TurnSlot::for_test(
        std::sync::Arc::clone(&calls),
        "the daemon is down",
    );
    slot.close_local();
    let failure = slot.acquire().expect_err("a closed slot must not hand out a turn");
    assert_eq!(failure.code(), "stale_turn");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a closed slot must not even try to prepare"
    );
}
```

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(session_spawn_always_available_closed_slot_reports_stale_turn)'`

Expected: PASS（Task 2 的 `acquire` 已实现该判定）。

- [ ] **Step 10: 补 S7 —— 只有 `Connect` 重试一次，`Transport`/`Timeout` 不重放**

这条**不新增生产逻辑**：`ThreadDelegation::prepare_turn` 已经有
`Err(error) if error.never_reached_a_daemon()` → `forget_session_container()` → `repair()`
→ 再试一次的分支（`delegation.rs:336-346`），而 `never_reached_a_daemon()` 只在
`SessionClientError::Connect` 上为真（`session_delegation.rs:84`）。要做的是把这条既有
契约用测试钉住，避免以后有人把 `Transport` 也放进去。

在 `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs` 追加
（该文件已有构造 `SessionClientError` 与 mock socket 的夹具；若没有，就放在
`session_delegation.rs` 的 `#[cfg(test)] mod tests` 里，只断言分类函数）：

```rust
/// S7: only "provably never reached a daemon" may be retried. A lost reply may
/// already have started a child, so re-sending it would create a second one.
#[test]
fn session_spawn_always_available_only_connect_is_retryable_after_repair() {
    use yi_agent_subagent::session_delegation::SessionClientError;

    assert!(
        SessionClientError::Connect("connection refused".into()).never_reached_a_daemon(),
        "a refused connect wrote nothing, so a repair + one retry is safe"
    );
    assert!(
        !SessionClientError::Transport("the reply was lost".into()).never_reached_a_daemon(),
        "a lost reply may already have been applied: it must never be replayed"
    );
}
```

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(session_spawn_always_available_only_connect_is_retryable'`

Expected: PASS。这一条若失败，说明有人放宽了 `never_reached_a_daemon()` 的判定，
必须回退那处改动，而不是改测试。

- [ ] **Step 11: 全量跑该 crate 测试并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cargo nextest run --all-features -p yi-agent-subagent
git add yi-agent-rs/crates/yi-agent-subagent/src/lib.rs yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs
git commit -m "feat(subagent): keep delegation tools across a failed turn prepare"
```

---

### Task 4: 清掉 `unconfirmed_turn` 的永久阻断

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs:286-300`（`prepare_turn` 开头）与新增 `pub fn confirm_previous_close(&mut self) -> Result<(), DelegationFailure>`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs`（`acquire` 先调 `confirm_previous_close`）
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`（`#[cfg(test)]`）或 `tests/attach_delegation.rs`

**Interfaces:**
- Produces: `ThreadDelegation::confirm_previous_close(&mut self) -> Result<(), DelegationFailure>`：若 `unconfirmed_turn` 为 `None` 返回 `Ok`；否则对该 turn id 发一次 `EndSessionTurn`（复用 `SessionHost::finish_turn` 的幂等语义），成功则清空并 `Ok`，失败则保留并返回 `Unavailable`。

- [ ] **Step 1: 写失败测试（未确认的关闭可以被确认掉）**

在 `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs` 追加。该文件已有
`init_git_repo` / `config_for` / `isolated_models_path` / `attach_project_runtime` /
`ThreadDelegation::for_thread` 的真实用法（见同文件 `a_stalled_container_...` 与
“替换运行时后工具必须拒绝”两条测试），照抄它们的起法即可，不要另造夹具。

```rust
/// S12: an unconfirmed close is retried on demand, not remembered forever.
///
/// The daemon's `end_session_turn` returns `Ok` for a turn it no longer knows
/// (`session_delegation.rs:463-478`), so re-sending the same close after the
/// daemon came back is idempotent -- and that is what turns "one lost reply
/// poisoned this process for good" into "the next attempt confirms it".
#[test]
fn session_spawn_always_available_unconfirmed_close_is_cleared_by_confirming() {
    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let models = isolated_models_path(repo.path());

    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(&cfg, runtime.path().to_path_buf(), &models)
            .expect("a clean git repo must attach"),
    );
    let socket = attached.socket_path.clone();
    let binding = yi_agent_subagent::binding::RuntimeBinding::managed(
        &cfg,
        runtime.path().to_path_buf(),
        models.clone(),
        Arc::clone(&attached),
    );
    let root = ThreadRoot::from_handle(Arc::clone(&binding), attached.attached_root.clone());
    let mut driver = yi_agent_subagent::delegation::ThreadDelegation::for_thread(
        Arc::clone(&root),
        &repo.path().join(".session-identities"),
    );

    // 1. 正常开一个回合。
    let (turn, _execution) = match driver.prepare_turn("turn-1") {
        yi_agent_subagent::delegation::PreparedTurn::Ready { turn, execution } => (turn, execution),
        yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) => {
            panic!("the first turn must prepare: {failure:?}")
        }
    };

    // 2. 把 daemon 停掉，再关这个回合 —— 关闭没有回执，于是记成“未确认”。
    let _ = yi_agent_store::ipc::send_request(&socket, yi_agent_store::ipc::IpcRequest::Stop);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while matches!(
        yi_agent_subagent::attach::probe_runtime(&socket),
        yi_agent_subagent::attach::RuntimeProbe::Healthy
    ) {
        assert!(std::time::Instant::now() < deadline, "the daemon must stop");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    driver.finish_turn(&turn);
    assert!(
        driver.has_unconfirmed_turn(),
        "a close without a reply must be recorded as unconfirmed"
    );

    // 3. daemon 回来（同伴起一个新的，与既有测试同一手法）。
    let _fresh = yi_agent_subagent::attach::attach_project_runtime(
        &cfg,
        runtime.path().to_path_buf(),
        &models,
    )
    .expect("a peer brings a fresh daemon up");

    // 4. 确认必须清掉它，并且 afterward 的 prepare 不再被它挡住。
    driver
        .confirm_previous_close()
        .expect("a reachable daemon can confirm (or idempotently absorb) the close");
    assert!(
        !driver.has_unconfirmed_turn(),
        "a confirmed close must be forgotten"
    );
}
```

`ThreadDelegation::has_unconfirmed_turn` 目前不存在（只有 `SessionHost` 上有
`has_unconfirmed_turn`），本步顺带在 `ThreadDelegation` 上补一个读法：

```rust
    /// Whether the last turn's close was never confirmed by the daemon.
    pub fn has_unconfirmed_turn(&self) -> bool {
        self.unconfirmed_turn.is_some()
    }
```

- [ ] **Step 2: 运行，确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(session_spawn_always_available_unconfirmed_close_is_cleared_by_confirming)'`

Expected: 编译失败（`confirm_previous_close` 不存在）。

- [ ] **Step 3: 实现 `confirm_previous_close` 并接到 slot**

先做数据结构改动，让“未确认的回合”保留完整 `SessionTurn`，而不只是一个 id。
`IpcRequest::EndSessionTurn { turn: SessionTurn }` 需要的正是这个结构，存整条才能在
确认时原样重发；只存 id 会逼出一个并不存在的 `turn_by_id` 查询。

`delegation.rs`：

```rust
    // Before:
    //     unconfirmed_turn: Option<String>,
    // After:
    unconfirmed_turn: Option<crate::session_delegation::SessionTurn>,
```

`prepare_turn` 开头改为：

```rust
        if let Some(unclosed) = self.unconfirmed_turn.as_ref() {
            // Never open a second turn while the previous one is unaccounted for:
            // its tools may still be mid-call, and the daemon would replace it
            // underneath them.
            return PreparedTurn::NotReady(DelegationFailure::Unavailable(format!(
                "turn {} was never confirmed closed",
                unclosed.turn_id
            )));
        }
```

`finish_turn` 的失败臂改为保存整条 turn：

```rust
            Err(error) => {
                self.unconfirmed_turn = Some(turn.context().clone());
                tracing::warn!(
                    thread_id = %self.root.thread_id(),
                    turn_id = %turn.context().turn_id,
                    %error,
                    "the daemon did not confirm this turn's close"
                );
            }
```

`SessionHost` 里同样把 `unclosed: Mutex<Option<String>>` 改成
`unclosed: Mutex<Option<SessionTurn>>`；`begin_turn` 的判断改成读取
`unclosed.as_ref().map(|turn| turn.turn_id.clone())`（文案不变），`finish_turn` 的失败臂
保存 `Some(turn.context().clone())`。

然后加确认方法：

```rust
    /// 给上一回合那次未确认的关闭一次确认机会。
    ///
    /// `unconfirmed_turn` 原本没有清除路径：一旦置上，本进程内所有后续回合都会在
    /// `prepare_turn` 开头被拒。而 daemon 的 `end_session_turn` 对已经关闭或不存在的
    /// 回合都返回 `Ok`（`session_delegation.rs:463-478` 的 `let Some(open) = ... else
    /// { return Ok(()) }`），所以这里重发同一请求是幂等且安全的。仍然不确认时保留
    /// 该值，让调用方拿到结构化原因，而不是假装成功。
    pub fn confirm_previous_close(&mut self) -> Result<(), DelegationFailure> {
        let Some(turn) = self.unconfirmed_turn.clone() else {
            return Ok(());
        };
        let Some(host) = self.host.as_mut() else {
            return Err(DelegationFailure::Unavailable(
                "no session host is prepared, so a close cannot be confirmed".to_string(),
            ));
        };
        match host.end_turn(&turn) {
            Ok(()) => {
                self.unconfirmed_turn = None;
                Ok(())
            }
            Err(error) => Err(DelegationFailure::from_client(error)),
        }
    }
```

`SessionHost` 增加一个按结构关闭的入口，与既有 `finish_turn(&SessionTurnClient)` 共用
同一套请求与错误映射：

```rust
    /// Closes a turn we only carry the durable record of.
    ///
    /// `end_session_turn` 对已关闭或不存在的回合都返回 `Ok`，所以这是在“本进程
    /// 不确定上次是否关成功”时唯一安全的确认方式。
    pub fn end_turn(&mut self, turn: &SessionTurn) -> Result<(), SessionClientError> {
        let handle = self.container_handle()?;
        match send_request(
            &handle.socket_path,
            IpcRequest::EndSessionTurn { turn: turn.clone() },
        ) {
            Ok(IpcResponse::SessionTurnClosed) => {
                *self
                    .unclosed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                Ok(())
            }
            Ok(response) => Err(failure_from_response(response)),
            Err(error) => Err(self.transport_failure(&error)),
        }
    }
```

注意这里**不能**走 `ThreadRoot` 的 handle：`IpcRequest::EndSessionTurn` 要打在容器 socket、
以容器 `task_id` 为身份，`container_handle()` 才是对的（`finish_turn` 的 `turn.handle()` 得到
的也是同一组字段）。

最后在 `turn_slot.rs` 的 `prepare` 闭包里，`prepare_turn` 之前先确认一次：

```rust
            prepare: Box::new(move || {
                let mut guard = driver.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                // 先给上一回合那次未确认的关闭一次机会：它原本是一条永不清除的
                // 阻断，会让本进程内所有后续回合都派不出去。
                if let Err(failure) = guard.confirm_previous_close() {
                    return Err(failure);
                }
                match guard.prepare_turn(&owned) {
                    PreparedTurn::Ready { turn, execution } => Ok((turn, execution)),
                    PreparedTurn::NotReady(failure) => Err(failure),
                }
            }),
```
即 Task 2 的 `TurnSlot::new` 闭包在 Task 4 完成后长这个样子（`owned` 就是 Task 2 里
`turn_id.clone()` 那个变量）。两处改动都落在同一个闭包里，所以 Task 4 只加三行。

- [ ] **Step 4: 运行，确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(session_spawn_always_available_unconfirmed_close_is_cleared_by_confirming)'`

Expected: PASS

- [ ] **Step 5: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cargo nextest run --all-features -p yi-agent-subagent
git add yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs
git commit -m "fix(subagent): retry an unconfirmed turn close instead of blocking forever"
```

---

### Task 5: app-server 接入 slot（驱动跨回合，slot 每回合）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:158-165`（把 `delegation` 提升为 `Arc<Mutex<Option<ThreadDelegation>>>`，或在 `Some` 之后转成 `Arc<Mutex<_>>`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:392-440`（`install_turn_tools` 调用点）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/` 下的既有测试模块（先 `ls` 找 `*_tests.rs`）

**Interfaces:**
- Consumes: Task 2/3 的 `TurnSlot`、`install_turn_tools` 新签名。
- Produces: 每个回合新建 `TurnSlot`；`DelegationStatusUpdated.ready` 语义不变（= `failure.is_none()`）。

- [ ] **Step 1: 写失败测试（准备失败时通知为 not ready 但工具仍在）**

在 `turn_driver.rs` 同一个文件末尾的 `#[cfg(test)] mod tests` 追加。`include_str!("turn_driver.rs")`
与同目录 `main.rs:5720` 的既有手法一致（自指当前文件，路径不受模块布局影响）：

```rust
/// S4 (app-server half): the turn driver installs the slot-bound tools and then
/// unconditionally keeps the slot, whether or not the prepare succeeded.
#[test]
fn session_spawn_always_available_app_server_registers_tools_unconditionally() {
    let source = include_str!("turn_driver.rs");
    assert!(
        source.contains("install_turn_tools"),
        "the turn driver must install through the shared function"
    );
    assert!(
        source.contains("delegation_turn = Some(std::sync::Arc::clone(&slot));"),
        "the slot must be kept regardless of the prepare outcome"
    );
    assert!(
        !source.contains("Err(failure) => Some(failure),"),
        "the old `Ok(installed) / Err(failure)` split registered tools only on success"
    );
}
```

- [ ] **Step 2: 运行，确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(session_spawn_always_available_app_server)'`

Expected: FAIL

- [ ] **Step 3: 改 driver 的安装段**

先解决所有权。`delegation` 目前是 `Option<ThreadDelegation>`，每回合
`delegation.as_mut()` 就地使用（`authority()` / `set_authority` / `prepare_turn` /
`finish_turn` / `record_stopped`）。slot 需要跨回合共享同一份驱动，所以把声明改成
`Option<Arc<Mutex<ThreadDelegation>>>`，并用一个局部别名承担原来的 `as_mut()` 用法：

```rust
        // 驱动跨回合、slot 每回合：slot 持 Arc，回合末仍要拿回驱动去记停止证明。
        let delegation_driver: Option<std::sync::Arc<
            std::sync::Mutex<crate::server::delegation::ThreadDelegation>,
        >> = delegation.clone();
```

原来所有 `delegation.as_mut()` / `delegation.as_ref()` 的调用点改为先取一次锁：

```rust
        let mut guard;
        let driver = match delegation_driver.as_ref() {
            Some(shared) => {
                guard = shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                Some(&mut *guard)
            }
            None => None,
        };
```

**锁的作用域就是这一段同步代码**，必须在 `agent.set_tools_for_next_run` 之前
`drop(guard)`，否则回合末的 `finish_turn` 会在同一线程上二次加锁而死锁。
`std::sync::MutexGuard` 也不允许跨 `.await`，而这一段没有任何 `.await`。

然后替换安装段：

```rust
        // 本回合新建 slot：驱动跨回合，slot 不跨。准备失败只是把 slot 留空，
        // 工具照样装——能不能派由 daemon 在每次写入时判定。
        let slot = std::sync::Arc::new(yi_agent_subagent::turn_slot::TurnSlot::new(
            std::sync::Arc::clone(
                delegation_driver.as_ref().expect("a slot needs a driver"),
            ),
            turn_id.clone(),
        ));
        let failure = yi_agent_subagent::delegation::install_turn_tools(
            &mut registry,
            std::sync::Arc::clone(&slot),
            prepared,
            sandbox.clone(),
            Some(thread_id.clone()),
            caller,
        );
        delegation_turn = Some(std::sync::Arc::clone(&slot));
        agent.set_tools_for_next_run(Arc::new(registry));
```

`failure` 仍然要保留：紧随其后的 `DelegationStatusUpdated` 通知用
`ready: failure.is_none()` 表达「本回合现在能不能派」，这个语义没有变——变的是
「不能派」不再等于「没有工具」。

`delegation_turn` 的声明随之改成：

```rust
        let mut delegation_turn: Option<std::sync::Arc<yi_agent_subagent::turn_slot::TurnSlot>> = None;
```

`execution` 不再需要单独并存：slot 已经在 `seed` 时留下它，回合末取
`slot.execution()` 即可。

回合末的 `finish_delegation!` 宏改为：

```rust
                if let Some(slot) = delegation_turn.as_ref() {
                    // 本地先封：这一回合的 slot 从此不再发出任何写入。
                    slot.close_local();
                    // 没建立起 turn 就没有执行要退役；只是跳过，不要 `return`
                    // ——宏处在回合主体的块表达式里，`return` 会退出整个函数，
                    // 把后面的收尾（落盘、通知）一起跳过。
                    if let (Some(execution), Some(shared)) =
                        (slot.execution(), delegation_driver.as_ref())
                    {
                        // `.await` 在前，加锁在后：绝不让 `MutexGuard` 跨 await。
                        let joined = match $run.as_mut() {
                            Some(run) => run.stop_and_join(Duration::from_secs(2)).await.is_ok(),
                            None => false,
                        };
                        let tools_stopped = tools_stopped_since(&process_manager, $before);
                        let mut guard = shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        // 先关回合（daemon 侧），再退役执行；两步同一把锁内。
                        if slot.finish(&mut guard)
                            && let Err(error) =
                                guard.record_stopped(&execution, joined, tools_stopped)
                        {
                            tracing::warn!(
                                thread_id = %thread_id,
                                turn_id = %slot.turn_id(),
                                %error,
                                "the turn closed but its execution stop was not recorded"
                            );
                        }
                    }
                }
```

注意三点，写错会直接编译失败、丢收尾或死锁：

- `stop_and_join` 是 `.await`，因此必须先算出 `joined`/`tools_stopped`，**之后**才加锁；
  绝不能持着 `MutexGuard` 跨 `.await`。
- 宏里不能用 `return`：它在回合主体里展开，`return` 会跳过后续的落盘与通知。
- `finish` 与 `record_stopped` 用同一把锁、按这个顺序调用：先 `slot.finish(&mut guard)`
  让 daemon 关掉回合（并记录未确认的关闭），再 `guard.record_stopped(...)` 退役执行。
  两者都在加锁后才调用，因此 `finish` 必须接受 `&mut ThreadDelegation` 而不是自己
  取锁——否则就是同一把锁的二次加锁。

- [ ] **Step 4: 运行，确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(session_spawn_always_available_app_server)'`

Expected: PASS

- [ ] **Step 5: 跑整个 crate 并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cargo nextest run --all-features -p yi-agent-app-server
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs
git commit -m "feat(app-server): bind delegation tools to a per-turn slot"
```

---

### Task 6: TUI 与 headless 接入 slot，且 activation 失败不再丢工作

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:2122-2145`（`prepare_tui_turn_delegation` 返回 slot）
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:4472-4497`（TUI activation 失败分支）
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:2824-2834`（headless activation 调用）
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:4556-4640`（TUI 安装段）与 `2990-3036`（headless 安装段）
- Test: `yi-agent-rs/crates/yi-agent/src/main.rs`（既有 `#[cfg(test)]`，风格见 `main.rs:5720`）

**Interfaces:**
- Consumes: Task 2/3 的 `TurnSlot` 与新签名。
- Produces: `prepare_tui_turn_delegation(...) -> (Arc<TurnSlot>, Option<DelegationFailure>)`；TUI/headless 的 `delegation_turn: Option<Arc<TurnSlot>>`。

- [ ] **Step 1: 写失败测试（TUI 不再 continue / headless 不再 ?）**

在 `main.rs` 测试模块追加：

```rust
/// S8: a failed session activation is a diagnostic, never a reason to drop the
/// user's prompt or abort a one-shot run.
#[test]
fn session_spawn_always_available_hosts_keep_the_prompt_on_activation_failure() {
    let source = include_str!("main.rs");

    // 正向断言：旧文案「continuing without delegation」正是丢 prompt 的那条路径。
    // 断言它已经消失、新文案存在，比「截一段文本里没有 continue」可靠得多
    // （截取式断言很容易变成恒真）。
    assert!(
        !source.contains("could not activate TUI runtime root; continuing without delegation"),
        "the old branch dropped the prompt; it must be gone"
    );
    assert!(
        source.contains("could not activate TUI runtime root; continuing with this prompt"),
        "the TUI must warn and then carry on with the prompt it already has"
    );

    // headless：不能再 `?` 掉整轮。
    let headless = source
        .split("fn run_headless(")
        .nth(1)
        .and_then(|rest| rest.split("\nfn ").next())
        .expect("run_headless exists");
    assert!(
        !headless.contains("activate_headless_runtime_root(&runtime, &prompt_text)?;"),
        "a failed headless activation must not abort the run"
    );
    assert!(
        headless.contains("if let Err(error) = activate_headless_runtime_root(&runtime, &prompt_text)"),
        "the headless activation failure must be handled, not propagated"
    );
}
```

- [ ] **Step 2: 运行，确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(session_spawn_always_available_hosts_keep_the_prompt)'`

Expected: FAIL

- [ ] **Step 3: 改 TUI 的 activation 分支**

把 `if !root_activated { if let Some(...) && let Err(error) = activate_tui_runtime_root(...) { ... continue; } root_activated = true; }`
改成：失败时只发事件、**不设** `root_activated`、**不** `continue`：

```rust
                if !root_activated {
                    if let Some(TuiRuntimeSession::Attached(attached)) = current_runtime.as_ref() {
                        match activate_tui_runtime_root(
                            &attached.socket_path,
                            &attached.attached_root,
                            &text,
                        ) {
                            Ok(()) => root_activated = true,
                            Err(error) => {
                                // 激活失败是诊断，不是丢 prompt 的理由：工具已常驻，
                                // 调用时经 slot 自愈；下一回合仍会重试 activation。
                                let cause = error.to_string();
                                tracing::warn!(
                                    %cause,
                                    "could not activate TUI runtime root; continuing with this prompt"
                                );
                                let _ = agent_tx
                                    .send(runtime_unavailable_event("runtime activation", cause))
                                    .await;
                            }
                        }
                    } else {
                        root_activated = true;
                    }
                }
```

- [ ] **Step 4: 改 headless 的 activation 调用**

把 `activate_headless_runtime_root(&runtime, &prompt_text)?;` 改为：

```rust
        if let Err(error) = activate_headless_runtime_root(&runtime, &prompt_text) {
            // `run` 是一次性调用：不因激活失败丢掉整轮。工具常驻，调用时报告原因。
            eprintln!("[yi-agent] 子 agent 运行时未激活: {error}");
        }
```

- [ ] **Step 5: 运行，确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(session_spawn_always_available_hosts_keep_the_prompt)'`

Expected: PASS

- [ ] **Step 6: 两个安装段改用 slot**

先改 `prepare_tui_turn_delegation`（`main.rs:2122`，当前签名是
`(&mut Option<ThreadDelegation>, ..) -> PreparedTurn`）。它必须同时给出「驱动」和
「本回合的 slot」，否则调用方拿不到 `Arc` 去建 slot：

```rust
fn prepare_tui_turn_delegation(
    root: Arc<yi_agent_subagent::thread_root::ThreadRoot>,
    delegation: &mut Option<std::sync::Arc<std::sync::Mutex<yi_agent_subagent::delegation::ThreadDelegation>>>,
    identity_directory: &std::path::Path,
    turn_id: &str,
    authority: impl FnOnce() -> Option<yi_agent_subagent::thread_root::ForegroundAuthority>,
) -> yi_agent_subagent::delegation::PreparedTurn {
    if delegation.is_none() {
        *delegation = Some(std::sync::Arc::new(std::sync::Mutex::new(
            yi_agent_subagent::delegation::ThreadDelegation::for_thread(
                Arc::clone(&root),
                identity_directory,
            ),
        )));
    }
    // 锁只包住同步的 prepare：本函数是同步的，guard 不会跨 await。
    let mut driver = delegation
        .as_ref()
        .expect("just built")
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if driver.authority().is_none()
        && let Some(authority) = authority()
    {
        driver.set_authority(authority);
    }
    driver.prepare_turn(turn_id)
}
```

两处 `let mut delegation: Option<ThreadDelegation>` 声明（TUI `main.rs:3818`、headless
`main.rs:2936` 附近）改成 `Option<Arc<Mutex<ThreadDelegation>>>`。

安装段（TUI `main.rs:4609`、headless `main.rs:3017`）改为：

```rust
                let slot = std::sync::Arc::new(yi_agent_subagent::turn_slot::TurnSlot::new(
                    std::sync::Arc::clone(
                    delegation_driver.as_ref().expect("a slot needs a driver"),
                ),
                    turn_id.clone(),
                ));
                let failure = yi_agent_subagent::delegation::install_turn_tools(
                    &mut registry,
                    std::sync::Arc::clone(&slot),
                    prepared,
                    sandbox.clone(),
                    None,
                    caller.clone(),
                );
                delegation_turn = Some(std::sync::Arc::clone(&slot));
```

`delegation_turn` 在两处都从 `Option<(Arc<SessionTurnClient>, ExecutionIdentity)>`
改成 `Option<Arc<TurnSlot>>`；回合末（`main.rs:3057`/`3090`/`4832`）改成
Task 5 Step 3 写的那套：先算 `joined`/`tools_stopped`，再加锁调
`slot.finish(&mut driver)` 与 `driver.record_stopped(&execution, ..)`。
`execution` 从 `slot.execution()` 取。

- [ ] **Step 7: 补 S9 —— 用户显式禁用时工具不装配，且行为不变**

这一条**不新增生产代码**，它验证的是既有门控没有被「工具常驻」改坏：没有委派驱动
就没有 `install_turn_tools` 的调用点，因此五个工具不会出现。三处门控分别是：

- TUI：`RuntimePreference::Never` → `RuntimeStartupIntent::DisabledNotice`
  （`main.rs:1697`），不启动也不连接运行时；
- headless：`if subagents { .. } else { None }`（`main.rs:2816`）整个包住运行时，
  `--subagents` 缺席时 `headless_runtime` 为 `None`，装配段整段跳过；
- `--naked`：沿用既有语义，不注册委派工具。

在 `main.rs` 的测试模块追加一条源码断言（风格与 `main.rs:5720` 既有断言一致）：

```rust
/// S9: the "tools are always installed" rule is about sessions that *have* a
/// delegation driver. A user who turned delegation off must still get no tools:
/// there is no driver to install them from, and that gate stays where it is.
#[test]
fn session_spawn_always_available_disabled_delegation_installs_no_tools() {
    let source = include_str!("main.rs");
    assert!(
        source.contains("if subagents {"),
        "headless must still gate the whole runtime on `--subagents`"
    );
    assert!(
        source.contains("RuntimePreference::Never => RuntimeStartupIntent::DisabledNotice"),
        "TUI `never` must still produce a notice instead of a runtime"
    );
}
```

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(session_spawn_always_available_disabled_delegation_installs_no_tools)'`

Expected: PASS

- [ ] **Step 8: 补 S10 —— 三端装配路径都走同一常驻工具集**

同为源码级断言：三端都必须调用 `install_turn_tools`，且都不再出现「失败就不装」的分支。
这条把「统一」变成可检查的事实，而不是口头约定。

```rust
/// S10: the CLI's two hosts install through the one shared function, and neither
/// keeps a "failed prepare means no tools" branch.
#[test]
fn session_spawn_always_available_all_hosts_use_the_same_installer() {
    let cli = include_str!("main.rs");
    let installs = cli
        .matches("yi_agent_subagent::delegation::install_turn_tools")
        .count();
    assert!(
        installs >= 2,
        "both the TUI and `run` paths must install through the shared function, found {installs}"
    );
    for needle in ["fn prepare_tui_turn_delegation", "fn build_headless_root_tools"] {
        assert!(cli.contains(needle), "entry point missing: {needle}");
    }
    assert!(
        !cli.contains("Err(failure) => delegation_turn = None"),
        "a failed prepare must never skip installing the tools"
    );
}
```

app-server 那一端由 Task 5 Step 1 的 `include_str!("turn_driver.rs")` 断言覆盖（同一 crate 内，
相对路径稳定）；这里不跨 crate `include_str!`，那会因为模块布局变化而失效。

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(session_spawn_always_available_all_hosts_use_the_same_installer)'`

Expected: PASS

- [ ] **Step 9: 补 S11 —— 子 agent（Execution）的委派装配不变**

`Execution` 走的是 `register_attached_root_tools*` / `register_application_subagent_tools*`，
本计划一个字都没改它。钉住两件事：装配路径没被 slot 化，终态仍 `ParentSettled`。

S11 分两部分，都放在各自 crate 里，避免跨 crate `include_str!`：

(a) 装配未变 —— 放在 `yi-agent-subagent/tests/attach_delegation.rs`：

```rust
/// S11a: the strip list is exactly the five conversation tools, and the slot does
/// not reach the child-side assembly (which registers its own instances).
#[test]
fn session_spawn_always_available_execution_tools_are_not_slot_bound() {
    use yi_agent_subagent::delegation::DELEGATION_TOOL_NAMES;
    assert_eq!(
        DELEGATION_TOOL_NAMES,
        ["spawn_agent", "send_message", "wait_agent", "inspect_agent", "cancel_agent"],
        "the strip list must stay exactly the five conversation tools"
    );
    // 子 agent 的装配仍走 `register_application_subagent_tools*`：签名里没有 slot，
    // 也不在 `DELEGATION_TOOL_NAMES` 的摘除范围内。把函数指针钉成旧签名，
    // 任何人给它加 slot 参数都会在这里编译失败。
    let subagent_assembly: fn(
        &mut yi_agent_core::ToolRegistry,
        std::sync::Arc<yi_agent_subagent::thread_root::ThreadRoot>,
        yi_agent_tools::SandboxController,
        yi_agent_subagent::CallerContext,
    ) = yi_agent_subagent::register_application_subagent_tools;
    let _ = subagent_assembly;
}
```

(b) 终态仍不能 spawn —— 这条已有测试，跑它即可，不新写：

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(session_delegation_lifecycle_execution_stays_settled)'`

Expected: PASS（既有测试，`yi-agent-core/src/subagent/supervisor.rs:2552`）。

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(session_spawn_always_available_execution_assembly_is_unchanged)'`

Expected: PASS

- [ ] **Step 10: 跑整个 crate 并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cargo nextest run --all-features -p yi-agent
git add yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "fix(cli): keep the prompt when session activation fails"
```

---

### Task 7: 端到端验收：stalled 会话真的能派出子 agent

**Files:**
- Test: `yi-agent-rs/crates/yi-agent/tests/session_delegation_lifecycle.rs`

**Interfaces:**
- Consumes: Task 1-6 的全部产物。
- Produces: 无（仅测试）。

- [ ] **Step 1: 写失败测试（真实 headless 二进制 + 历史 stalled）**

在 `yi-agent-rs/crates/yi-agent/tests/session_delegation_lifecycle.rs` 追加。该文件已有
现成夹具，直接复用，不要新造：

- `SpawnGateway::start()` —— mock provider，收到 `PARENT_SPAWN_ONCE` 这个 marker 时
  在首轮调用 `spawn_agent`（`tests/session_delegation_lifecycle.rs:41`）；
- `run_headless_once(directory, &gateway, marker, resume)` —— 跑一次 `yi-agent run`
  （`:193`），`resume` 让第二次跑续同一个会话；
- `runtime_database(&runtime_dir)` —— 库路径（`:177`）；
- `common::parse_events` / `common::yi_agent_bin`（`tests/common`）。

```rust
/// Runs one `sqlite3` statement against the runtime database and returns stdout.
///
/// 本 crate 刻意没有 `rusqlite`（见 `tests/model_catalog_live_reload_e2e.rs` 开头的
/// 说明），既有的 `tests/managed_production_integration.rs:3546` 也是这么读库的。
/// 直接读文件而不是走 IPC：断言的对象是「落盘的历史」，经进程查询可能被内存掩盖。
fn sqlite(database: &Path, statement: &str) -> String {
    let output = Command::new("sqlite3")
        .arg(database)
        .arg(statement)
        .output()
        .expect("sqlite3 must be installed; the assertion is about durable rows");
    assert!(
        output.status.success(),
        "sqlite3 failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// S1 + S8 end to end: a container whose row says `stalled` still spawns.
///
/// The history is written directly into the database, because that is the only
/// way to express "a previous process left this conversation stalled" without
/// waiting for a real watchdog. Everything after that line is a real run of the
/// real binary against the enforcing daemon.
#[test]
fn session_spawn_always_available_stalled_headless_container_still_spawns() {
    let directory = tempfile::Builder::new()
        .prefix("sdl-always")
        .tempdir_in("/private/tmp")
        .expect("a temp dir");
    let gateway = SpawnGateway::start();
    let runtime = directory.path().join("runtime");

    // 第一次 run 建立容器（不要求它成功 spawn）。
    let first = run_headless_once(directory.path(), &gateway, PARENT_SPAWN_ONCE, None);
    assert!(
        first.status.success(),
        "first run stderr: {}",
        String::from_utf8_lossy(&first.stderr)
    );

    let database = runtime_database(&runtime);
    let root_task_id = sqlite(
        &database,
        "SELECT id FROM tasks WHERE role = 'session_container' LIMIT 1;",
    );
    assert!(!root_task_id.is_empty(), "the first run persisted one container");
    sqlite(
        &database,
        &format!("UPDATE tasks SET state_json = 'stalled' WHERE id = '{root_task_id}';"),
    );
    let before = sqlite(
        &database,
        &format!(
            "SELECT state_json || '|' || active_attempt_id FROM tasks WHERE id = '{root_task_id}';"
        ),
    );
    assert!(
        before.starts_with("stalled|"),
        "history is evidence, and a test may write it: {before}"
    );

    // 续同一个会话再跑一次：这一步在旧实现上会因为 activation 被拒而丢掉工作。
    let thread_id: String = yi_agent_app_server::thread_store::ThreadStore::new(directory.path())
        .list()
        .expect("list conversations")
        .into_iter()
        .next()
        .map(|meta| meta.thread_id)
        .expect("the first run wrote a conversation");
    let second = run_headless_once(directory.path(), &gateway, PARENT_SPAWN_ONCE, Some(&thread_id));
    assert!(
        second.status.success(),
        "a stalled container must not abort the run; stderr: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let stdout_text = String::from_utf8_lossy(&second.stdout).to_string();
    let events = common::parse_events(&stdout_text);
    let spawned = events.iter().any(|event| {
        event
            .get("ToolResult")
            .is_some_and(|result| result.to_string().contains("task_id"))
    });
    assert!(
        spawned,
        "spawn_agent must succeed from a stalled container; stdout:\n{stdout_text}"
    );

    // 历史必须原样留着：activation 只在内存里设 objective。
    let after = sqlite(
        &database,
        &format!(
            "SELECT state_json || '|' || active_attempt_id FROM tasks WHERE id = '{root_task_id}';"
        ),
    );
    assert_eq!(
        after, before,
        "activation must not rewrite state_json or the active attempt"
    );
}
```

上面取 `thread_id` 的写法与同文件 `session_delegation_lifecycle_restarted_host_still_spawns_in_the_same_conversation`
（`:340-346`）逐字一致：`ThreadMeta` 的字段名是 `thread_id`，不是 `id`。

`sqlite3` 在 CI 与开发机上都有（`just ci` 已依赖它），所以不需要给 `yi-agent`
新增 `rusqlite` dev-dependency——那条路会把这个 crate 的测试链接进一份 bundled
SQLite，与它目前的刻意选择相反。

- [ ] **Step 2: 运行，确认它在旧实现上失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent --test session_delegation_lifecycle -E 'test(session_spawn_always_available_stalled_headless_container_still_spawns)'`

Expected: FAIL —— 第二次 run 的 stderr 里能看到 activation 被拒（`cannot be activated from state stalled`），并且 `spawn_agent` 的结果是错误。

- [ ] **Step 3: 让测试通过（不改测试，只修生产代码残留）**

Task 1-6 全部落地后这一步应当直接通过。若仍失败，读失败信息判断是哪一个残留：
activation 分支、工具装配、还是 slot 建立。不要为了让测试变绿而放宽断言。

Expected: PASS

- [ ] **Step 4: 跑全仓相关 crate 并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cargo nextest run --all-features -p yi-agent -p yi-agent-store -p yi-agent-subagent -p yi-agent-app-server
git add yi-agent-rs/crates/yi-agent/tests/session_delegation_lifecycle.rs
git commit -m "test: prove a stalled container still spawns end to end"
```

---

### Task 8: 收尾——文档、`just ci`、合并

**Files:**
- Modify: `docs/project-management/yi-agent-subagent.md`（`## Features` 列表追加三条）
- Modify: `docs/project-management/subagent-runtime.md`（会话容器状态机条目）
- Modify: `docs/project-management/yi-agent-store.md`（activation 状态机条目）
- Modify: `docs/project-management/README.md`（模块索引里的“完成 / 总计”计数）

- [ ] **Step 1: 更新项目进度文档**

三个模块各加一条 `[x]`，每条都写可验证判据（文件 + 符号 + 测试名），不写
主观描述。直接追加到各文件的 `## Features` 列表末尾（`subagent-runtime.md` 放在
会话容器状态机那一段之后）：

`docs/project-management/yi-agent-subagent.md`：

```markdown
- [x] 委派工具常驻：会话内工具不再因准备失败消失 — `src/delegation.rs` 的
  `install_turn_tools` 先 `remove(DELEGATION_TOOL_NAMES)` 再**无条件**注册五个
  slot 绑定工具，返回 `Option<DelegationFailure>` 只用于 `DelegationStatusUpdated.ready`；
  `src/turn_slot.rs` 的 `TurnSlot` 每回合新建、`OnceLock` 保证一回合只建立一次
  （失败也缓存到回合末，避免重放 `begin_session_turn` 这类写）。验证
  `cargo nextest run --all-features -p yi-agent-subagent -E 'test(session_spawn_always_available)'`
```

`docs/project-management/subagent-runtime.md`（会话容器状态机段）：

```markdown
- [x] 会话容器不因历史终态失去委派能力 — 容器 activation 只看 `session_containers.closed`，
  与 `tasks.state_json` 的 `stalled`/`completed`/`failed` 等历史无关；`Execution` 角色的
  终态拒绝保持不变。验证
  `cargo nextest run --all-features -p yi-agent-store -E 'test(session_spawn_always_available_stalled_container_activates)'`
  与 `... -p yi-agent -E 'test(session_spawn_always_available_stalled_headless_container_still_spawns)'`
```

`docs/project-management/yi-agent-store.md`：

```markdown
- [x] `activate_application_root` 按角色分流终态 — `runtime.rs`
  `activate_application_root` / `sync_foreground_root_running`：`SessionContainer` 只拒
  `SessionClosed`，终态返回成功且只更新内存 objective（不写 `tasks.state_json`、
  不追加 attempt）；`Execution` 终态仍报原错误。验证
  `cargo nextest run --all-features -p yi-agent-store -E 'test(session_spawn_always_available)'`
```

同步 `docs/project-management/README.md` 模块索引表的“完成 / 总计”：这三个模块
各 +1 完成数（`yi-agent-subagent`、`subagent-runtime`、`yi-agent-store` 三行）。

- [ ] **Step 2: 跑完整 CI**

```bash
cd yi-agent-rs && just ci
```

Expected: 全绿（22 道门禁）。若有失败，逐个修：`fmt-check` → `cargo fmt --all`；`lint` → 按 clippy 建议改；`test` → 修测试。

- [ ] **Step 3: 提交文档**

```bash
git add docs/project-management
git commit -m "docs: record always-available session delegation as done"
```

- [ ] **Step 4: 合并回 main**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent
git checkout main && git merge --no-ff docs/session-spawn-always-available
cd yi-agent-rs && just ci
```

Expected: 合并后 `just ci` 仍全绿。

- [ ] **Step 5: 清理 worktree**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent
git worktree remove .worktrees/spawn-always-available
git branch -d docs/session-spawn-always-available
```

---

## 验收覆盖表

spec 的 13 条验收逐条落到具体测试；改名或删除任何一条都要同步这张表。

| 编号 | 测试 | 所在任务 |
|---|---|---|
| S1 | `session_spawn_always_available_stalled_container_activates_without_rewriting_history` | Task 1 |
| S2 | `session_spawn_always_available_closed_container_refuses_activation` | Task 1 |
| S3 | `session_spawn_always_available_execution_root_still_refuses_terminal_activation` | Task 1 |
| S4 | `session_spawn_always_available_tools_survive_a_failed_prepare` / `..._app_server_registers_tools_unconditionally` | Task 3 / Task 5 |
| S5 | `session_spawn_always_available_seeded_failure_still_establishes_once` | Task 3 |
| S6 | `session_spawn_always_available_closed_slot_reports_stale_turn` | Task 3 |
| S7 | `session_spawn_always_available_only_connect_is_retryable_after_repair` | Task 3 |
| S8 | `session_spawn_always_available_hosts_keep_the_prompt_on_activation_failure` | Task 6 |
| S9 | `session_spawn_always_available_disabled_delegation_installs_no_tools` | Task 6 |
| S10 | `session_spawn_always_available_all_hosts_use_the_same_installer` | Task 6 |
| S11 | `session_spawn_always_available_execution_tools_are_not_slot_bound` + 既有 `session_delegation_lifecycle_execution_stays_settled` | Task 6 |
| S12 | `session_spawn_always_available_unconfirmed_close_is_cleared_by_confirming` | Task 4 |
| S13 | `session_spawn_always_available_refused_authority_stays_blocked` | Task 3 |
| S1+S8 端到端 | `session_spawn_always_available_stalled_headless_container_still_spawns` | Task 7 |


## 风险与回退

- **`TurnSlot` 的 `Box<dyn Fn>` 让 `TurnSlot` 无法 `Clone`**：设计上不需要 `Clone`，工具持
  `Arc<TurnSlot>`。若编译器要求 `Send + Sync`，`Prepare` 已声明为
  `Box<dyn Fn() -> Attempt + Send + Sync>`；`OnceLock<Attempt>`、`AtomicBool` 都满足。
- **`delegation_turn` 从 `Option<(turn, execution)>` 变成 `Option<Arc<TurnSlot>>`**：这是
  Task 5/6 的必做项，不是可选项。之所以能这么做，是因为 `TurnSlot::execution()` 提供了原先
  并存的那份 `ExecutionIdentity`，`TurnSlot::finish(&mut driver)` 提供了原先的
  `driver.finish_turn(turn)`。两个替代品都在 Task 2 的接口表里，缺任何一个都说明 Task 2 没做完。
- **`unconfirmed_turn` 改存整个 `SessionTurn`**：`SessionTurn` 已经是
  `#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]`（`yi-agent-lifecycle/src/session_delegation.rs:50`），
  所以 `Option<SessionTurn>` 直接可用，不需要元组或第二份 `SessionTurnClient`。
- **`Execution` 的 `classify_terminal`**：本计划不碰。改 `install_turn_tools` 之后要用
  `grep -n "DaemonSpawnAgentTool\|register_application_subagent_tools" yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
  复核：子 agent 路径仍然只走 `register_*` 的旧实例，`DELEGATION_TOOL_NAMES` 的摘除只发生在
  `install_turn_tools` 里（只被三个宿主的会话回合调用）。
