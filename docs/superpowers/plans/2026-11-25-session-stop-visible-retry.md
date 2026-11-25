# 阶段一：停止上报失败可见 + 自动重试 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把"回合收尾时停止上报失败"从"一行日志 + 一条永久的未结算行"变成：本进程内下一次开回合前自动补报一次；仍失败时，拒绝文案写明这条阻断的性质和后果。

**Architecture:** 在 `ThreadDelegation` 上记住"本回合要退役但没报成功的执行"（`unrecorded_stop`），把补报挂在既有的 `confirm_previous_close` 上（`TurnSlot::new` 每回合都会调，且那里已证明重发是幂等的）。失败信息经 `DelegationFailure::reason()` 到达 `spawn_agent` 的 tool error 与 `thread/delegationStatus/updated` 两条既有通路。

**Tech Stack:** Rust 2024 edition（`yi-agent-subagent`、`yi-agent-app-server`）、TypeScript + vitest（`desktop/`）、`cargo nextest` 经 `just` 入口。

---

## 前置更正（执行前必读，两条都实测过）

本计划此前写过两处**错误前提**，改代码前请先接受这两条事实，否则任务目标会写歪：

**更正 1：`StopUnproven` 只在"换 driver"时产生，不是"同一进程的下一个回合"。**

`yi-agent-store/src/runtime/session_delegation.rs` 的 `prepare_session`（约 195-225 行）有一条
"还是同一个 live owner 就复用"的快路径：`current_binding` 的 generation / binding_epoch /
driver_epoch 全对得上、且 `owner_run_id == host_run_id` 时直接复用，**不进** `settle_replaced_driver`。
因此：

- 同一进程内，收尾停止上报失败之后，下一个回合仍然复用旧 binding，`prepare` **不会**被 `StopUnproven` 挡住；
- 真正被挡住的是**新进程接管**（重启 / daemon 换代）：那时 owner、binding_epoch、generation 至少一项变了，才走 `settle_replaced_driver`。

**更正 2：新进程无法为旧 generation 的执行补报停止证明。**

`record_host_control_stop` → `open_host_control` 要求 presented binding 等于该 root 的 live
binding（`session_delegation.rs:485-525`）。新进程手里只有自己新铸的 binding，旧行属于旧
fence；`record_session_host_stop` 的 UPDATE 也带 generation / binding_epoch / driver_epoch
三个等值条件（`repository/session_container.rs:443-470`）。所以旧 generation 的行
**只能由它自己那一代证明**，换代之后任何 host 都settle 不了。

**由此，阶段一的真实价值边界（写清，别夸大）：**

| 场景 | 阶段一能否救 |
|---|---|
| 收尾时 daemon  momentarily 不可达（传输类失败），进程没退出 | **能**：下一回合补报成功，行被结算 |
| 收尾时 `tools_stopped=false`（进程组还没死），之后才死 | **能**：见 Task 2 的"重新观测"说明——补报用的是新观测，不是旧快照 |
| 进程/daemon 已换代，留下旧 generation 的未结算行 | **不能**：属阶段三（人工解封），阶段一只负责让它可见、可解释 |

`may_replace_driver(joined, tools_stopped)` 的语义、`StopUnproven` 的严格性，
本阶段一个字都不改。

---

## Global Constraints

- **与 plugin 系统无关**（已核实）：本计划不改 `yi-agent-plugins`，也不依赖它。
  查证方式与依据见设计文档 §6.1。执行者若发现需要动 plugin 才能完成某个 task，
  说明方案走偏了，应停下来报告而不是照做。
- 不改 `may_replace_driver(joined, tools_stopped)` 的语义；不放松 `StopUnproven`。
- 不新增 `SessionFailureCode` 变体，不改 IPC 协议版本，不改任何 wire 结构。
- 重试只许重发 `Stopped`（条件更新，幂等），绝不重发 `BeginSessionTurn`。
- `reason` 字段只追加说明，**不改 code**：客户端按 code 分支。
- 每个 task 结束前：`cargo fmt --all`；`cargo clippy --all-targets --all-features` 无新告警。
- 测试入口用项目脚本，不裸调 nextest：
  - 单条：`cargo nextest run --all-features --profile ci -p <crate> -E 'test(<name>)'`
  - 整 crate：`just test-crate <crate>`（带 `--profile ci`）
- 桌面：`cd desktop && npm test -- <path>`。
- 测试必须用**本文件下面给出的真实夹具**：`attach_delegation.rs` 里既有的
  `init_git_repo` / `config_for` / `isolated_models_path` / `attach_project_runtime` /
  `RuntimeBinding::fixed` + 手写 `UnixListener` 假 daemon。不存在
  `stopped_driver_fixture()` / `execution_fixture()` / `failing_stop_harness()` /
  `harness.delegation()` 这类夹具，也不要新造。

## File Structure

| 文件 | 职责 | 本阶段动作 |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs` | driver 级状态：`unrecorded_stop`、补报、`StopUnproven` 文案 | 改 |
| `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs` | 真实 daemon 用例 + 假 daemon 用例 | 加用例 |
| `desktop/src/lib/delegationStatus.ts` | `ready:false` 的用户可读文案 | 新建 |
| `desktop/src/lib/delegationStatus.test.ts` | 上面那个模块的测试 | 新建 |
| `desktop/src/hooks/useNotificationRouter.ts` | 收 `thread/delegationStatus/updated`，写可见状态 | 改（小） |

> `yi-agent-app-server` 的 `turn_driver.rs` **不需要改**：`delegation` 在回合循环外
> 声明、只在 `is_none()` 时创建（`turn_driver.rs:142`、`344-356`），slot 拿的是同一个
> `Arc`（`turn_driver.rs:365-371`），`slot.finish(&mut guard)` 与 `guard.record_stopped(..)`
> 在同一个 guard 内（`turn_driver.rs:536-556`）。Task 4 只用测试把这条接线钉住。

---

### Task 1: driver 记住"未上报的停止"

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`
  （`ThreadDelegation` 结构 202-231 行；`record_stopped` 477-512 行）
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`（文件末尾追加）

**Interfaces:**
- Consumes: `SessionHost::record_stopped(&self, evidence: StopEvidence) -> Result<(), SessionClientError>`（`session_delegation.rs:497`）
- Produces:
  - `ThreadDelegation::has_unrecorded_stop(&self) -> bool`
  - `ThreadDelegation::record_stopped(...)`：失败时把 `(ExecutionIdentity, joined, tools_stopped)` 存进 `unrecorded_stop`，成功时清空

- [ ] **Step 1: 写失败测试**

在 `crates/yi-agent-subagent/tests/attach_delegation.rs` 末尾追加。**不新造夹具**：
`init_git_repo` / `config_for` / `isolated_models_path` 是本文件既有函数；
`attach_project_runtime` + `RuntimeBinding::managed` + `ThreadRoot::from_handle` 是
本文件 1060-1076 行已在用的真实链路。

```rust
/// 失败的停止上报必须被记住：它是"下一次开回合前还能补报"的唯一依据。
///
/// 用**真 daemon** 制造失败，不注入假错误：`joined=false` 会被 daemon 按
/// `may_replace_driver` 拒成 `StopUnproven`（`session_delegation.rs:366-372`），
/// 这是生产代码自己的判据，不是测试伪造的形状。
/// 随后用 `joined=true, tools_stopped=true` 成功一次，证明"成功即清空"。
#[test]
fn session_spawn_always_available_a_failed_stop_report_is_remembered_until_it_succeeds() {
    use yi_agent_subagent::delegation::{PreparedTurn, ThreadDelegation};

    let repo = tempfile::TempDir::new().unwrap();
    let runtime = tempfile::TempDir::new().unwrap();
    init_git_repo(repo.path());
    let cfg = config_for(repo.path());
    let models = isolated_models_path(repo.path());
    let attached = Arc::new(
        yi_agent_subagent::attach::attach_project_runtime(
            &cfg,
            runtime.path().to_path_buf(),
            &models,
        )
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

    let (turn, execution) = match driver.prepare_turn("turn-1") {
        PreparedTurn::Ready { turn, execution } => (turn, execution),
        PreparedTurn::NotReady(failure) => panic!("the turn must prepare: {failure:?}"),
    };
    drop(turn);
    assert!(
        !driver.has_unrecorded_stop(),
        "nothing failed yet, so nothing is pending"
    );

    // 1. 一次必然被 daemon 拒绝的上报：`joined=false` 不是停止证明。
    let refused = driver.record_stopped(&execution, false, true);
    assert!(
        refused.is_err(),
        "a join that never happened must not be recorded as a stop"
    );
    assert!(
        driver.has_unrecorded_stop(),
        "the failed report must be kept, or the row stays unsettled forever"
    );

    // 2. 补一次成功：成功即清空，不能留下"永远重试"的幽灵。
    driver
        .record_stopped(&execution, true, true)
        .expect("a joined turn with its tool groups gone is a stop proof");
    assert!(
        !driver.has_unrecorded_stop(),
        "a successful report must clear the pending retry"
    );
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(session_spawn_always_available_a_failed_stop_report_is_remembered_until_it_succeeds)'`
Expected: 编译失败，`has_unrecorded_stop` 不存在。

- [ ] **Step 3: 实现**

`delegation.rs` 的 `ThreadDelegation` 加字段（放在 `unconfirmed_turn` 之后）：

```rust
    /// 本回合要退役、但没能报成功的执行。
    ///
    /// 存在即意味着 daemon 那边这一行还是 unsettled：本进程一旦退出，下一任
    /// driver 就会因为这一行被判 `StopUnproven`，而那时已经没有任何 host 能替
    /// 它作证（`open_host_control` 要求 live binding）。所以必须在**本代之内**
    /// 补报成功，补报点见 `confirm_previous_close`。
    unrecorded_stop: Option<UnrecordedStop>,
```

同文件（`impl` 之外）加：

```rust
/// 一次没能上报成功的停止，连同重发所需的全部事实。
///
/// 存的是"当时观测到的事实"，不是"当时的错误"：重发走的是同一条控制流请求，
/// 要的是 `StopEvidence` 的入参，而不是上一次的失败原因。
struct UnrecordedStop {
    execution: ExecutionIdentity,
    joined: bool,
    tools_stopped: bool,
}
```

`new()` 里补 `unrecorded_stop: None,`。把 `record_stopped` 的函数体整体搬进私有
`fn try_record_stopped(&self, execution: &ExecutionIdentity, joined: bool, tools_stopped: bool)
-> Result<(), SessionClientError>`（逻辑不变，`&self` 够用），然后：

```rust
    pub fn record_stopped(
        &mut self,
        execution: &ExecutionIdentity,
        joined: bool,
        tools_stopped: bool,
    ) -> Result<(), SessionClientError> {
        let result = self.try_record_stopped(execution, joined, tools_stopped);
        if result.is_ok() {
            self.unrecorded_stop = None;
        } else {
            self.unrecorded_stop = Some(UnrecordedStop {
                execution: execution.clone(),
                joined,
                tools_stopped,
            });
        }
        result
    }
```

> 注意：`try_record_stopped` 里那句 `no session host is prepared` 的早退**也要**走
> 这条记账路径——"根本没有 host"同样意味着"这一行没人作证"。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(session_spawn_always_available_a_failed_stop_report_is_remembered_until_it_succeeds)'`
Expected: PASS

- [ ] **Step 5: 跑该 crate 全量**

Run: `just test-crate yi-agent-subagent`
Expected: 全绿。特别确认 `attach_delegation.rs` 既有的三处
`record_stopped(&execution, true, true)`（约 1097 / 1867 / 1998 行）仍通过。

- [ ] **Step 6: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add crates/yi-agent-subagent/src/delegation.rs \
        crates/yi-agent-subagent/tests/attach_delegation.rs
git commit -m "fix: remember a stop report that failed so it can be retried"
```

---

### Task 2: 开回合前自动补报一次

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`（`confirm_previous_close`，555-574 行；新增 `retry_unrecorded_stop`）
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`（加假 daemon 夹具 + 用例）

**Interfaces:**
- Consumes: Task 1 的字段与 `has_unrecorded_stop()`
- Produces:
  - `ThreadDelegation::retry_unrecorded_stop(&mut self, joined: bool, tools_stopped: bool) -> Result<(), SessionClientError>`
  - `confirm_previous_close()` 在 `unconfirmed_turn` 为 `None` 时也会尝试补报

**为什么补报要收新观测：** `tools_stopped` 是**观测**，它会随时间变真。若补报复用
上次那个 `false` 快照，那么"收尾时进程组还没死、之后死了"这一类（正是 16 条里最可能
的成因）永远settle 不了。所以 `retry_unrecorded_stop` 收参数；`confirm_previous_close`
里没有进程管理器可用，它只能沿用已存的观测（对"传输类失败"足够，因为那些进程本来
就已经不在了）。

- [ ] **Step 1: 写失败测试（假 daemon：第一次拒、第二次收）**

先加夹具到 `attach_delegation.rs` 末尾。它只回答 `prepare_turn` 需要的那几帧，
外加控制流上的 `Register` / `Stopped`；`Stopped` 的前 N 次按 `refuse_first_stops`
拒绝。**形状照抄**同文件既有的假 daemon 用例（约 2060-2215 行）：`UnixListener::bind`
+ 逐行 JSON 应答。

```rust
/// 一个只够跑一次 `prepare_turn` 的假 daemon，外加可控的 `Stopped` 应答。
///
/// 两个信封形状不同，必须分开认：
/// 普通请求是 `{"command": {"type": ...}}`（`RequestEnvelope`），
/// 控制帧是 `{"request": {"type": ...}}`（`SessionHostControlFrame`）。
/// 同一条连接上 `open()` 先发 `OpenSessionHostControl`、再发控制帧，所以读循环
/// 不能"一条连接只读一行"。
struct FakeStopDaemon {
    socket: std::path::PathBuf,
    stopped_frames: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    _dir: tempfile::TempDir,
}

fn fake_stop_daemon(refuse_first_stops: usize) -> FakeStopDaemon {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::TempDir::new().unwrap();
    let socket = yi_agent_store::ipc::socket_path_for(dir.path()).expect("a socket path");
    std::fs::create_dir_all(socket.parent().unwrap()).expect("the socket directory");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("the fake daemon binds");
    let stopped_frames = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&stopped_frames);
    let workspace = dir.path().to_path_buf();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let Ok(cloned) = stream.try_clone() else { return };
            let mut reader = BufReader::new(cloned);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                let request_id = value["request_id"].clone();
                let fence = serde_json::json!({
                    "root": { "session_id": "session-stop", "root_id": "root-stop" },
                    "generation": "1", "binding_epoch": 1, "driver_epoch": 1,
                });
                let result = if let Some(kind) = value["command"]["type"].as_str() {
                    match kind {
                        "Status" => serde_json::json!({
                            "type": "Status", "high_water_event_id": 0
                        }),
                        "AttachSessionContainer" => serde_json::json!({
                            "type": "SessionContainerAttached",
                            "root": { "session_id": "session-stop", "root_id": "root-stop" },
                            "workspace": {
                                "lease_id": yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                                "repository_root": workspace,
                                "path": workspace,
                                "branch": "main",
                                "parent_branch": "main",
                                "base_commit": "0000000000000000000000000000000000000000",
                            },
                        }),
                        "PrepareSessionDelegation" => serde_json::json!({
                            "type": "SessionPrepared",
                            "binding": { "fence": fence, "capability": "binding-secret" },
                        }),
                        "BeginSessionTurn" => serde_json::json!({
                            "type": "SessionTurnOpened",
                            "turn": {
                                "fence": fence,
                                "turn_id": value["command"]["turn_id"],
                                "capability": "turn-secret",
                            },
                        }),
                        "OpenSessionHostControl" => serde_json::json!({
                            "type": "SessionHostControlReady"
                        }),
                        other => panic!("unexpected request {other}"),
                    }
                } else if let Some(kind) = value["request"]["type"].as_str() {
                    match kind {
                        "Register" => serde_json::json!({
                            "type": "SessionHostExecutionRegistered",
                            "execution": {
                                "execution_id": "exec-stop",
                                "task_id": "root-stop",
                                "attempt_id": "attempt-stop",
                                "kind": "driver",
                            },
                        }),
                        "Stopped" => {
                            let seen = counter.fetch_add(1, Ordering::SeqCst) + 1;
                            if seen <= refuse_first_stops {
                                serde_json::json!({
                                    "type": "SessionDelegationRejected",
                                    "failure": {
                                        "code": "stop_unproven",
                                        "reason": "the fake daemon refuses this stop",
                                    },
                                })
                            } else {
                                serde_json::json!({ "type": "SessionHostStopRecorded" })
                            }
                        }
                        other => panic!("unexpected control request {other}"),
                    }
                } else {
                    continue;
                };
                let frame = serde_json::json!({
                    "protocol_version": yi_agent_store::ipc::PROTOCOL_VERSION,
                    "request_id": request_id,
                    "result": result,
                });
                let _ = stream.write_all(frame.to_string().as_bytes());
                let _ = stream.write_all(b"\n");
                let _ = stream.flush();
            }
        }
    });
    FakeStopDaemon {
        socket,
        stopped_frames,
        _dir: dir,
    }
}

/// 从假 daemon 建一个 driver：`fixed` binding 绕开 runtime attach。
fn driver_against(fake: &FakeStopDaemon, dir: &std::path::Path) -> ThreadDelegationFixture {
    let binding = yi_agent_subagent::binding::RuntimeBinding::fixed(
        yi_agent_subagent::binding::RuntimeHandle {
            socket_path: fake.socket.clone(),
            workspace_root: dir.to_path_buf(),
            session_id: "session-stop".to_string(),
            task_id: "root-stop".to_string(),
            capability: "root-secret".to_string(),
        },
    );
    let root = ThreadRoot::from_handle(
        binding,
        yi_agent_subagent::AttachedRoot {
            session_id: "session-stop".to_string(),
            task_id: "root-stop".to_string(),
            capability: "root-secret".to_string(),
            workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                repository_root: dir.to_path_buf(),
                path: dir.to_path_buf(),
                branch: "main".to_string(),
                parent_branch: "main".to_string(),
                base_commit: "0000000000000000000000000000000000000000".to_string(),
            },
        },
    );
    ThreadDelegationFixture {
        driver: yi_agent_subagent::delegation::ThreadDelegation::for_thread(
            root,
            &dir.join(".session-identities"),
        ),
    }
}

struct ThreadDelegationFixture {
    driver: yi_agent_subagent::delegation::ThreadDelegation,
}
```

需要 `use yi_agent_subagent::thread_root::ThreadRoot;`（文件顶部已有）与
`init_git_repo(dir)` 之外的 `isolate_instance_home()`（`init_git_repo` 会调它，
这里直接调一次即可）。

用例本体：

```rust
/// 补报必须真的重发一次 `Stopped`，且成功后清空待重试。
#[test]
fn session_spawn_always_available_the_next_turn_retries_a_pending_stop() {
    use yi_agent_subagent::delegation::PreparedTurn;

    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    // 第一次 Stopped 被拒（模拟收尾时 daemon 忙/拒），之后接受。
    let fake = fake_stop_daemon(1);
    let mut fixture = driver_against(&fake, dir.path());

    let (turn, execution) = match fixture.driver.prepare_turn("turn-1") {
        PreparedTurn::Ready { turn, execution } => (turn, execution),
        PreparedTurn::NotReady(failure) => panic!("the turn must prepare: {failure:?}"),
    };
    drop(turn);
    fixture
        .driver
        .record_stopped(&execution, true, true)
        .expect_err("the fake daemon refuses the first stop");
    assert!(fixture.driver.has_unrecorded_stop());

    // `TurnSlot::new` 的每个回合前都会调这个。用新观测补报：joined 已发生、
    // 进程组此刻已不在——这正是生产里"收尾时还没死、下一回合前死了"的形状。
    fixture
        .driver
        .retry_unrecorded_stop(true, true)
        .expect("the second attempt is accepted");
    assert!(
        !fixture.driver.has_unrecorded_stop(),
        "a successful retry must clear the pending stop"
    );
    assert_eq!(
        fake.stopped_frames.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the retry must actually reach the daemon, not just clear local state"
    );

    // 再补一个断言：补报是通过 `confirm_previous_close` 自动发生的。
    // （下一条测试覆盖：这里手动调用，是因为 `confirm_previous_close` 只能沿用
    //  旧观测，而本条要的是"新观测"路径。）
}
```

再加一条只走自动路径的用例，证明**没有任何显式调用**时也会补报：

```rust
/// `confirm_previous_close` 是 `TurnSlot::new` 每回合的准备前置；补报挂在这里，
/// 才能做到"用户什么都不用做"。
#[test]
fn session_spawn_always_available_confirming_a_close_also_retries_the_stop() {
    use yi_agent_subagent::delegation::{PreparedTurn, TurnSlot};
    use std::sync::Mutex;

    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    let fake = fake_stop_daemon(1);
    let mut fixture = driver_against(&fake, dir.path());

    let (turn, execution) = match fixture.driver.prepare_turn("turn-1") {
        PreparedTurn::Ready { turn, execution } => (turn, execution),
        PreparedTurn::NotReady(failure) => panic!("the turn must prepare: {failure:?}"),
    };
    drop(turn);
    fixture
        .driver
        .record_stopped(&execution, true, true)
        .expect_err("the fake daemon refuses the first stop");
    assert!(fixture.driver.has_unrecorded_stop());

    let shared = Arc::new(Mutex::new(fixture.driver));
    // slot 的准备闭包先 `confirm_previous_close()`，再 `prepare_turn`。
    let slot = TurnSlot::new(Arc::clone(&shared), "turn-2");
    let _ = slot.acquire().expect("the next turn must establish");
    assert!(
        !shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .has_unrecorded_stop(),
        "retiring a turn must carry the pending stop retry with it"
    );
    assert_eq!(
        fake.stopped_frames.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the automatic path must send a second Stopped"
    );
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(session_spawn_always_available_the_next_turn_retries_a_pending_stop) or test(session_spawn_always_available_confirming_a_close_also_retries_the_stop)'`
Expected: 编译失败，`retry_unrecorded_stop` 不存在。

- [ ] **Step 3: 实现**

```rust
    /// 用**新观测**补报一次未上报的停止。
    ///
    /// 收参数而不是复用存下来的快照：`tools_stopped` 是观测，会随时间变真。
    /// 收尾时进程组还没死、下一回合前死了——这一类只有重新观测才settle 得掉。
    /// 重发的是 `Stopped`（`record_session_host_stop` 的条件更新，对已 stopped
    /// 行无副作用），不会铸新权威。
    pub fn retry_unrecorded_stop(
        &mut self,
        joined: bool,
        tools_stopped: bool,
    ) -> Result<(), SessionClientError> {
        let Some(pending) = self.unrecorded_stop.as_ref() else {
            return Ok(());
        };
        let execution = pending.execution.clone();
        // 走 `record_stopped`，让"失败要留住、成功要清空"只有一份实现。
        self.record_stopped(&execution, joined, tools_stopped)
    }
```

`confirm_previous_close` 开头插入（**在** `let Some(turn) = ... else { return Ok(()) }` 之前）：

```rust
        // 未上报的停止和"回合关闭未确认"是同一类问题：都是"本进程欠 daemon 一个
        // 结论"。共用这里，因为 `TurnSlot::new` 在每个新回合前都会调本函数，而
        // 两个重发都是幂等的（关闭对已关闭回合返回 Ok，停止对已 stopped 行不改动）。
        // 先补停止：它决定的是"下一任 driver 能不能接班"，比关闭更硬。
        //
        // 失败仍留在字段里，下一回合再试；这里不把它变成新的错误，否则一个已
        // 收尾成功的回合会因为"补报失败"被误报成回合失败。
        if self.unrecorded_stop.is_some() {
            let joined = self.unrecorded_stop.as_ref().is_some_and(|p| p.joined);
            let tools_stopped = self
                .unrecorded_stop
                .as_ref()
                .is_some_and(|p| p.tools_stopped);
            let _ = self.retry_unrecorded_stop(joined, tools_stopped);
        }
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(session_spawn_always_available_the_next_turn_retries_a_pending_stop) or test(session_spawn_always_available_confirming_a_close_also_retries_the_stop)'`
Expected: PASS

- [ ] **Step 5: 跑该 crate 全量**

Run: `just test-crate yi-agent-subagent`
Expected: 全绿。既有 `session_spawn_always_available_unconfirmed_close_is_cleared_by_confirming`
与 `session_delegation_lifecycle_unproven_old_execution_blocks_rebind` 必须仍然通过。

- [ ] **Step 6: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add crates/yi-agent-subagent/src/delegation.rs \
        crates/yi-agent-subagent/tests/attach_delegation.rs
git commit -m "fix: retry a pending execution stop before the next turn prepares"
```

---

### Task 3: 让 `StopUnproven` 的拒绝说清后果

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`（`prepare_turn`，约 320-420 行）
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`

**Interfaces:**
- Produces: `prepare_turn` 返回的 `DelegationFailure::Refused { code: StopUnproven }` 的
  `reason` 末尾追加一句"这条阻断不会被重启清除"。

**为什么不能按"本地有没有未上报的停止"来加：** 更正 1 已说明，`StopUnproven`
只在换代时产生，而产生它的**新** driver 本地必然是空的（它连旧 binding 都没有）。
所以判据只能是 error code 本身，不能是 `has_unrecorded_stop()`。

- [ ] **Step 1: 写失败测试**

```rust
/// 被 `StopUnproven` 挡住时，文案必须说清"重启不会好转"。
///
/// 用户看到的第一句话是 `spawn_agent` 的 tool error，由
/// `src/lib.rs:1995-2000` 拼成 `delegation rejected spawn request: {reason} ({code})`。
/// 只给 code 等于让用户去猜，而这条错**恰好**是最不该靠猜的：它不会自愈。
#[test]
fn session_spawn_always_available_stop_unproven_names_the_permanent_block() {
    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    let fake = fake_stop_daemon_refusing_prepare(
        "stop_unproven",
        "1 execution(s) of the previous driver are not proven stopped",
    );
    let mut fixture = driver_against(&fake, dir.path());

    let yi_agent_subagent::delegation::PreparedTurn::NotReady(failure) =
        fixture.driver.prepare_turn("turn-1")
    else {
        panic!("a refused prepare must not read as ready");
    };
    assert_eq!(failure.code(), "stop_unproven", "the code must not change");
    let reason = failure.reason();
    assert!(
        reason.contains("not proven stopped"),
        "the daemon's own words must survive, got: {reason}"
    );
    assert!(
        reason.contains("restart"),
        "the reason must say the block survives a restart, got: {reason}"
    );
}
```

夹具：`fake_stop_daemon_refusing_prepare(code, reason)` 与 Task 2 的
`fake_stop_daemon` 同型，只把 `PrepareSessionDelegation` 一支换成：

```rust
                        "PrepareSessionDelegation" => serde_json::json!({
                            "type": "SessionDelegationRejected",
                            "failure": { "code": code, "reason": reason },
                        }),
```

（把 Task 2 的构造函数抽成一个带 `refuse_prepare: Option<(String, String)>` 参数的
内部函数，两个公开的薄包装各自传参，避免复制两份监听循环。）

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(session_spawn_always_available_stop_unproven_names_the_permanent_block)'`
Expected: FAIL —— reason 里没有 `restart`。

- [ ] **Step 3: 实现**

在 `delegation.rs` 加一个私有函数，并在 `PreparedTurn::NotReady(...)` 的两处
`DelegationFailure::from_client(error)` 之后应用它（`prepare_turn` 里
`match self.establish(...)` 的两个 `Err` 分支）：

```rust
/// 给 `StopUnproven` 补上一句本层才知道的后果。
///
/// 这条错的判据是"上一任 driver 有执行没被证明停掉"（`session_delegation.rs:212-219`），
/// 而它只在**换代**时产生：新进程手里没有旧 binding，`open_host_control` 会拒，
/// 所以补报是不可能的。不说这一句，用户会以为重启就好——恰好相反。
fn explain_permanent_stop_block(failure: DelegationFailure) -> DelegationFailure {
    let DelegationFailure::Refused(failure) = failure else {
        return failure;
    };
    if failure.code != SessionFailureCode::StopUnproven {
        return DelegationFailure::Refused(failure);
    }
    let mut failure = failure;
    failure.reason = format!(
        "{}；该会话有一个旧执行没有被证明停止，委派会被持续拒绝（restarting the app will not clear it）",
        failure.reason
    );
    DelegationFailure::Refused(failure)
}
```

`SessionFailureCode` 已在文件顶部 import（`use yi_agent_lifecycle::session_delegation::{...}`），
按需补进 `SessionFailureCode`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(session_spawn_always_available_stop_unproven_names_the_permanent_block)'`
Expected: PASS

- [ ] **Step 5: 跑该 crate 全量**

Run: `just test-crate yi-agent-subagent`
Expected: 全绿。既有 `a_failure_is_reported_rather_than_degraded_silently`（内嵌单测）
必须仍然通过——它断言的是 `reason == "closed by the user"`，走的不是
`StopUnproven`，不应被这句追加影响。

- [ ] **Step 6: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add crates/yi-agent-subagent/src/delegation.rs \
        crates/yi-agent-subagent/tests/attach_delegation.rs
git commit -m "fix: name the permanent stop block when a delegation is refused"
```

---

### Task 4: 用测试钉住 app-server 的接线（不改生产代码）

**Files:**
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`
- **不改** `yi-agent-app-server`：已核实 `delegation` 跨回合共享同一个
  `Arc<Mutex<ThreadDelegation>>`（`turn_driver.rs:142`、`344-356`），且
  `slot.finish(&mut guard)` 与 `guard.record_stopped(...)` 在同一个 guard 内
  （`turn_driver.rs:536-556`）。

**Interfaces:**
- Consumes: Task 1 的 `has_unrecorded_stop()`、`TurnSlot::finish`

- [ ] **Step 1: 写失败测试**

按 app-server 的**真实调用顺序**复刻：`slot.close_local()` → `slot.finish(&mut guard)`
→ `guard.record_stopped(&execution, joined, tools_stopped)`。这是
`finish_delegation!` 宏内的顺序（`turn_driver.rs:536-556`）。

```rust
/// app-server 的收尾顺序：`close_local` → `slot.finish` → `record_stopped`。
///
/// 判据是"失败留在 driver 上"，因为 driver 比回合活得久：下一回合的
/// `TurnSlot::new` 会从这个 driver 上把它捡起来补报。若 driver 是每回合新建的，
/// 这条记忆会随回合一起丢掉——`turn_driver.rs:142` 的 `delegation` 在回合循环
/// 外、只在 `is_none()` 时创建，所以它是同一个实例。
#[test]
fn session_spawn_always_available_the_driver_keeps_a_failed_stop_across_turns() {
    use std::sync::Mutex;
    use yi_agent_subagent::delegation::{PreparedTurn, TurnSlot, ThreadDelegation};

    let dir = tempfile::TempDir::new().unwrap();
    init_git_repo(dir.path());
    let fake = fake_stop_daemon(1);
    let fixture = driver_against(&fake, dir.path());
    let mut driver: ThreadDelegation = fixture.driver;

    let (_, _) = match driver.prepare_turn("turn-1") {
        PreparedTurn::Ready { turn, execution } => (turn, execution),
        PreparedTurn::NotReady(failure) => panic!("the turn must prepare: {failure:?}"),
    };
    let shared = Arc::new(Mutex::new(driver));
    let slot = TurnSlot::new(Arc::clone(&shared), "turn-1");
    let _ = slot.acquire().expect("the slot establishes the turn");
    let execution = slot.execution().expect("an established turn has an execution");

    slot.close_local();
    assert!(
        {
            let mut guard = shared.lock().unwrap_or_else(|p| p.into_inner());
            slot.finish(&mut guard)
        },
        "the slot must report that it closed the turn it established"
    );
    {
        let mut guard = shared.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .record_stopped(&execution, true, true)
            .expect_err("the fake daemon refuses the first stop");
    }
    assert!(
        shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .has_unrecorded_stop(),
        "the failed stop must survive the turn, on the shared driver"
    );
}
```

- [ ] **Step 2: 跑测试确认通过**

Run: `cargo nextest run --all-features --profile ci -p yi-agent-subagent -E 'test(session_spawn_always_available_the_driver_keeps_a_failed_stop_across_turns)'`
Expected: PASS（它消费 Task 1、2 已实现的能力；若 FAIL，说明 driver 的
`record_stopped` 没在失败时记账，回到 Task 1 修）

- [ ] **Step 3: 跑受影响范围**

Run: `cd yi-agent-rs && just test-affected`
Expected: 全绿（`yi-agent-subagent` 的改动会牵动 `yi-agent-app-server` 等反向依赖）

- [ ] **Step 4: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add crates/yi-agent-subagent/tests/attach_delegation.rs
git commit -m "test: pin that a failed stop survives the turn on the shared driver"
```

---

### Task 5: 桌面把 `ready:false` 显示出来

**Files:**
- Create: `desktop/src/lib/delegationStatus.ts`
- Create: `desktop/src/lib/delegationStatus.test.ts`
- Modify: `desktop/src/lib/threadStore.ts`（`ThreadView` 加一个字段 + `applyNotification` 一支）
- Modify: `desktop/src/components/RuntimeActivationNotice.tsx` **不动**；新建
  `desktop/src/components/DelegationWarningNotice.tsx`（照它的形状）
- Modify: `desktop/src/App.tsx`（在 `RuntimeActivationNotice` 旁挂一个）

**Interfaces:**
- Consumes: 既有通知 `thread/delegationStatus/updated { thread_id, turn_id, ready, failure?: { code, reason } }`
  （类型在 `desktop/src/lib/generated/Notification.ts`；当前 `desktop/src` 除 generated
  外零消费，已核实）
- Produces:
  - `describeDelegationFailure(failure: { code: string; reason: string }): string`
  - `delegationWarningFor(ready, failure): string | null`
  - `ThreadView.delegationWarning?: string | null`

**落点为什么选这里（已核实，不要另起一套）：** 桌面端已有"某会话有问题，就挂一条
横幅"的现成模式——`ThreadView.activationError`（`threadStore.ts:70`）+ 由
`App.tsx:4153` 渲染的 `RuntimeActivationNotice`。本功能的可见性要求完全同型：
按会话记账、只读固定文案、不阻塞输入。所以沿用同一套：字段加在 `ThreadView`，
横幅照 `RuntimeActivationNotice` 组件写，挂载点放在它旁边。**不要**新建全局单例，
也**不要**塞进 `session.lastError`（那是模型/运行错误的位置，混用会让用户分不清
"这一轮失败了"和"这个会话不能派活"）。

- [ ] **Step 1: 写失败测试（纯函数 + store 路由）**

`desktop/src/lib/delegationStatus.test.ts`：

```ts
import { describe, expect, it } from 'vitest'
import { delegationWarningFor, describeDelegationFailure } from './delegationStatus'

describe('describeDelegationFailure', () => {
  it('turns a stop_unrecorded code into an actionable sentence', () => {
    const text = describeDelegationFailure({
      code: 'stop_unrecorded',
      reason: "this turn's stop could not be reported to the daemon: timeout",
    })
    expect(text).toContain('上一轮收尾')
    expect(text).not.toContain('stop_unrecorded')
  })

  it('explains that a stop_unproven block survives a restart', () => {
    const text = describeDelegationFailure({ code: 'stop_unproven', reason: 'raw daemon text' })
    expect(text).toContain('重启')
    expect(text).not.toContain('raw daemon text')
  })

  it('falls back to the reason for an unknown code', () => {
    expect(describeDelegationFailure({ code: 'other', reason: 'boom' })).toBe('boom')
  })
})

describe('delegationWarningFor', () => {
  it('says nothing when the turn is ready', () => {
    expect(delegationWarningFor(true, undefined)).toBeNull()
  })

  it('says nothing when a refusal carries no failure payload', () => {
    expect(delegationWarningFor(false, null)).toBeNull()
  })

  it('shows the described sentence when not ready with a failure', () => {
    expect(delegationWarningFor(false, { code: 'stop_unproven', reason: 'x' })).toContain('重启')
  })
})
```

`desktop/src/lib/threadStore.test.ts` 追加一条（该文件已有测试，沿用其构造方式）：

```ts
it('records a delegation warning per thread and clears it when ready', () => {
  const store = new ThreadStore() // 或本文件既有的构造方式
  const warn = {
    method: 'thread/delegationStatus/updated',
    params: {
      thread_id: 't1',
      turn_id: 'turn-1',
      ready: false,
      failure: { code: 'stop_unproven', reason: 'raw' },
    },
  }
  expect(store.applyNotification(warn as never)).toBe(true)
  expect(store.view('t1').delegationWarning).toContain('重启')

  const ok = { ...warn, params: { ...warn.params, ready: true, failure: null } }
  expect(store.applyNotification(ok as never)).toBe(true)
  expect(store.view('t1').delegationWarning).toBeNull()
})
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npm test -- src/lib/delegationStatus.test.ts`
Expected: FAIL —— 模块不存在。

Run: `cd desktop && npm test -- src/lib/threadStore.test.ts`
Expected: FAIL —— `delegationWarning` 未定义。

- [ ] **Step 3: 实现**

`desktop/src/lib/delegationStatus.ts`：

```ts
/**
 * `thread/delegationStatus/updated` 的用户可读文案。
 *
 * 只映射两个 code：`stop_unrecorded`（本回合收尾没报成功，会自动重试）与
 * `stop_unproven`（旧执行没被证明停止，重启也不会好转）。其余一律回落到
 * daemon 给的 reason——它是诊断信息，但至少是准确的。
 */

export interface DelegationFailurePayload {
  code: string
  reason: string
}

export function describeDelegationFailure(failure: DelegationFailurePayload): string {
  switch (failure.code) {
    case 'stop_unrecorded':
      return '上一轮收尾没能上报成功，下一次派活前会自动重试；若仍失败，这个会话可能暂时不能派活。'
    case 'stop_unproven':
      return '这个会话有一个旧执行没有被证明停止，暂时不能派活；重启应用不会清除，需要人工解封。'
    default:
      return failure.reason
  }
}

export function delegationWarningFor(
  ready: boolean,
  failure: DelegationFailurePayload | null | undefined,
): string | null {
  if (ready || !failure) return null
  return describeDelegationFailure(failure)
}
```

`threadStore.ts`：`ThreadView` 加字段（放在 `activationError` 之后）：

```ts
  /**
   * 本会话最近一次"委派不可用"的原因（已格式化成可上屏的一句话）。
   *
   * 与 `activationError` 分开：那个说的是"运行环境没就绪"，这个说的是
   * "这个会话不能派活"。混成一个字段，用户就分不清哪种问题该按哪个按钮。
   */
  delegationWarning?: string | null;
```

`newView()`（该文件里构造 `ThreadView` 的地方）补 `delegationWarning: null`。

`applyNotification` 里加一支（放在 `thread/modelChanged` 等 `thread/*` 分支之间，
**必须**在末尾把 `n.params.thread_id` 当值的写法之前，或显式 `return true`，避免
被后续泛化分支吞掉）：

```ts
    if (n.method === "thread/delegationStatus/updated") {
      const v = this.view(n.params.thread_id);
      // 每次通知都覆盖，包括 `ready: true` 的清除：粘住旧警告会让用户看着
      // 一条已经消失的问题。
      v.delegationWarning = delegationWarningFor(n.params.ready, n.params.failure ?? null);
      return true;
    }
```

`desktop/src/components/DelegationWarningNotice.tsx`（照 `RuntimeActivationNotice`
的形状，无按钮——这里没有可点的恢复动作）：

```tsx
export interface DelegationWarningNoticeProps {
  /** 已格式化的文案；`null` 时不渲染。 */
  warning: string | null;
}

/** 委派不可用时的固定文案横幅。没有重试按钮：恢复要么自动，要么需人工。 */
export function DelegationWarningNotice({ warning }: DelegationWarningNoticeProps) {
  if (!warning) return null;
  return (
    <div className="runtime-startup-notice" role="status">
      <span className="runtime-startup-notice__text">{warning}</span>
    </div>
  );
}
```

`App.tsx`：在 `RuntimeActivationNotice` 之后挂上，数据取当前会话的视图字段：

```tsx
            <DelegationWarningNotice
              warning={current?.delegationWarning ?? null}
            />
```

（`current` 是本组件里已有的当前 `ThreadView` 变量，紧邻的几个横幅都在用它；
模块顶部补一行 import。）

- [ ] **Step 4: 跑测试确认通过**

Run: `cd desktop && npm test -- src/lib/delegationStatus.test.ts`
Run: `cd desktop && npm test -- src/lib/threadStore.test.ts`
Expected: 都 PASS

- [ ] **Step 5: 类型检查**

Run: `cd desktop && npx tsc --noEmit`
Expected: 无新错误

- [ ] **Step 6: 视觉确认（可选，但建议）**

改完横幅后若要确认渲染，用项目 skill `ui-screenshot`（`desktop/` 下
`npm run shot`）。注意 `--viewport` 不得小于 fixture 宽度。

- [ ] **Step 7: Commit**

```bash
git add desktop/src/lib/delegationStatus.ts desktop/src/lib/delegationStatus.test.ts \
        desktop/src/lib/threadStore.ts desktop/src/lib/threadStore.test.ts \
        desktop/src/components/DelegationWarningNotice.tsx \
        desktop/src/App.tsx
git commit -m "feat(desktop): surface a delegation stop warning per thread"
```

---

## Self-Review

**Spec 覆盖**

| Spec 条目 | 对应 task | 备注 |
|---|---|---|
| §4.4 收尾失败可见 + 自动重试一次 | Task 1、2、4 | 补报用新观测，见 Task 2 的说明 |
| §4.4 错误文案说清后果 | Task 3 | 判据是 error code，不是本地字段（更正 1） |
| §4.4 桌面 `ready:false` 可见 | Task 5 | 复用 `activationError` 同型的 per-thread 字段 + 横幅 |
| §4.1 桌面托管 | **不在本计划**，阶段二 | |
| §4.2 guardian 证明核销 | **不在本计划**，阶段二 | |
| §5 存量人工解封 | **不在本计划**，阶段三 | 阶段一只让它可见，见"前置更正"表格 |

**占位符扫描：** 无。所有测试都指向本文件给出的真实夹具；`fake_stop_daemon` 的
两个变体共用一个带参数的内部构造，已写明不要复制两份监听循环。

**类型一致性：** `has_unrecorded_stop` / `retry_unrecorded_stop` / `record_stopped`
在 Task 1-2 定义，Task 3-4 复用；`fake_stop_daemon` / `driver_against` /
`FakeStopDaemon` 在 Task 2 定义，Task 3-4 复用；`describeDelegationFailure` /
`delegationWarningFor` 在 Task 5 定义，`threadStore` 的 `delegationWarning` 消费它。

**落点已定，不留猜测：** Task 5 的每个文件、每条断言、挂载位置都写死了；不要求
执行者在 `useNotificationRouter.ts` 里自己找位置（那一步原稿确实含糊，已改为在
`ThreadStore.applyNotification` 里加一支，因为通知带 `thread_id`、需要 per-thread
记账，而 `useNotificationRouter` 的职责是跨 store 的扇出）。

**已消除的旧风险：** 原计划 Task 4 的"`shared` 与 `slot.finish` 是否同一实例"
已核实为真，本计划不再要求执行者现场确认。

**新增风险（执行者需知道）：**

1. `fake_stop_daemon` 的 JSON 形状若与 wire 不符，会在**运行时**以
   `Protocol("unexpected session response: ...")` 暴露，不会静默通过——看到这个
   错误就去核对 `IpcResponse` 的变体名（PascalCase，无 `rename_all`）与
   `SessionHostControlFrame` 的 `request` 键。
2. 假 daemon 的线程随测试结束自然收摊（临时目录删掉后 `accept` 报错即返回），
   与同文件既有写法一致；不要让它 panic 到测试线程。
3. `confirm_previous_close` 的补报沿用旧观测。若某条测试期望"上一回合观测为
   `false`、这一回合变 `true` 也能补报成功"，那是 `retry_unrecorded_stop`
   的职责（新观测），不是 `confirm_previous_close` 的。
