# `yi-agent-store::ipc::DaemonClient` 类型化客户端 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 `yi-agent-store::ipc` 提供同步类型化 `DaemonClient`、`RemoteError` 与 `IpcError::is_transport_gone()`，收敛全仓 48 处裸 `send_request*` 中的多跳协议、错误格式化、attach 握手与断连判定，并修复 `app-server` 两处 async 阻塞缺陷。

**Architecture:** 保留底层同步 `UnixStream` + `libc::poll` 与 `send_request` 兼容层，将 `into_result` 提升为 `pub`，在 `typed_client.rs` 封装高频类型化方法与两跳 `pause/resume/retry`，逐 crate 迁移消费方并将 `app-server` 两处同步 IPC 调用移入 `spawn_blocking`。

**Tech Stack:** Rust (edition 2024, MSRV 1.89), `yi-agent-store`, `yi-agent`, `yi-agent-subagent`, `yi-agent-app-server`, `yi-agent-supervisors`, `tokio::task::spawn_blocking`.

## Global Constraints

- **同步 API**：`DaemonClient` 必须保持同步阻塞实现，不改为 `async fn`。
- **保留 `reply_budget`**：常规请求必须经 `send_request` 发出，不得绕过 `WaitAgent` 的 `timeout_ms + 15s` 余量。
- **保留 `connect` 总预算探活**：健康探针必须通过 `probe_status` 走 `send_status_until`。
- **业务拒绝转为错误**：`DaemonClient` 类型化方法必须经公开后的 `into_result` 将 `IpcResponse::Error` 转为 `Err(IpcError::Remote)`。
- **分层边界**：`yi-agent-store` 不得依赖 `yi-agent-subagent` 或 `yi-agent-app-server`；`RetryPolicy`/repair 留在 `yi-agent-subagent`。
- **MSRV**：`rust-version = "1.89"`、`edition = "2024"`。

---

### Task 1: 在 `yi-agent-store::ipc` 实现 `RemoteError`、`IpcError::is_transport_gone()` 与 `DaemonClient`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/client.rs:150-170` (提升 `into_result` 为 `pub`)
- Create: `yi-agent-rs/crates/yi-agent-store/src/ipc/typed_client.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/mod.rs` (re-export 新类型)

**Interfaces:**
- Consumes: `send_request`, `send_request_with_version_timeout`, `send_status_until`, `socket_path_for`, `subscribe`, `subscribe_with_filters`, `subscribe_trace`, `read_task_trace`, `IpcRequest`, `IpcResponse`, `IpcError`, `IpcErrorCode`.
- Produces:
  - `pub fn into_result(response: IpcResponse) -> Result<IpcResponse, IpcError>`
  - `pub struct RemoteError { pub code: IpcErrorCode, pub message: Option<String> }` (`Display`)
  - `pub fn remote_error(response: &IpcResponse) -> Option<RemoteError>`
  - `IpcError::is_transport_gone(&self) -> bool`
  - `pub struct DaemonStatus { pub high_water_event_id: i64, pub live_apply_version: u32 }`
  - `pub struct CancelPreview { pub confirmation_token: String, pub task_ids: Vec<String>, pub expires_in_secs: u64 }`
  - `pub struct AttachedRoot { pub session_id: String, pub root_task_id: String, pub message_capability: Option<String>, pub workspace: PathBuf }`
  - `pub struct DaemonClient`（spec §3.1 全部方法）

- [ ] **Step 1: 在 `error.rs` 与 `typed_client.rs` 编写单元测试（TDD 红灯）**

覆盖：
- `remote_error_formats_with_and_without_message`
- `ipc_error_is_transport_gone_matches_all_dead_io_kinds`（`NotFound` / `ConnectionRefused` / `ConnectionReset` / `BrokenPipe` / `UnexpectedEof` / `ConnectionAborted` 返回 `true`；`TimedOut` 与 `IpcError::Remote` 返回 `false`）
- `typed_client_converts_ipc_error_response_to_err_remote`（用本地 mock `UnixListener` 返回 `IpcResponse::Error`）
- `typed_client_pause_task_performs_inspect_then_pause`（用 mock `UnixListener` 断言第一帧是 `InspectTask`，第二帧是带对应 `session_id` 的 `PauseTask`）

- [ ] **Step 2: 运行测试确认红灯**

Run: `cd yi-agent-rs && cargo test -p yi-agent-store typed_client`
Expected: FAIL

- [ ] **Step 3: 实现 `error.rs`、`client.rs` 的 `pub fn into_result` 与 `typed_client.rs`**

按 spec §3.1 完整实现 `RemoteError`、`remote_error`、`IpcError::is_transport_gone`、`DaemonStatus`、`CancelPreview`、`AttachedRoot` 及 `DaemonClient` 全部方法；所有常规方法内部走 `send_request` + `into_result`（确保 `reply_budget` 不被绕过），`probe_status` 内部走 `send_status_until`。

- [ ] **Step 4: 运行 `yi-agent-store` 全部测试并提交**

Run: `cd yi-agent-rs && just test-crate yi-agent-store`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent-store
git commit -m "feat(store): add typed synchronous DaemonClient and RemoteError helpers"
```

---

### Task 2: 迁移 `yi-agent`（`main.rs`、`tui/app/daemon_ops.rs`、`tui/app/popups.rs`）与 `yi-agent-supervisors`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/daemon_ops.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/popups.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/daemon.rs:175-215`

**Interfaces:**
- Consumes: `DaemonClient`, `RemoteError`, `remote_error`, `DaemonStatus`, `CancelPreview`, `AttachedRoot`.
- Produces: 消除 `main.rs` 与 `daemon_ops.rs` 中 6 份两跳 `InspectTask -> session_id` 拷贝与 3 份错误格式化拷贝。

- [ ] **Step 1: 迁移 `yi-agent/src/main.rs`**

- 删除 `format_ipc_error`（`:36-42`）与 `inspect_session`（`:712-728`）。
- `control_agent` 的 Pause/Resume/Retry 改调 `client.pause_task(&task_id)` / `resume_task` / `retry_task`。
- `Status`、`PreviewCancel`/`ConfirmCancel`、`AttachApplicationRoot`（headless `:1142` 与 TUI `:1432` 两处）改调 `DaemonClient` 类型化方法；错误展示统一用 `IpcError` / `RemoteError` 的 `Display`。

- [ ] **Step 2: 迁移 `tui/app/daemon_ops.rs` 与 `tui/app/popups.rs`**

- 删除 `daemon_ops.rs:3-11` `format_ipc_error`、`:138-156` `daemon_task_session_at` 与 `:428-440` 内联 Debug 错误格式。
- `daemon_pause`/`daemon_resume`/`daemon_retry`/`ListTaskSummaries`/`Status`/`Cancel` 全部改调 `DaemonClient`。
- `popups.rs:1728-1756` 改调 `DaemonClient::confirm_cancel`。

- [ ] **Step 3: 迁移 `yi-agent-supervisors/src/daemon.rs`**

- `:186` 与 `:206` 改用 `DaemonClient::with_socket(socket)` 调用 `probe_status` / `stop`。

- [ ] **Step 4: 运行测试并提交**

Run: `cd yi-agent-rs && just test-crate yi-agent && just test-crate yi-agent-supervisors`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent yi-agent-rs/crates/yi-agent-supervisors
git commit -m "refactor(cli,supervisors): migrate daemon IPC calls to DaemonClient"
```

---

### Task 3: 迁移 `yi-agent-subagent`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/binding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation_tools.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:1365-1385`

**Interfaces:**
- Consumes: `DaemonClient`, `IpcError::is_transport_gone`, `remote_error`, `AttachedRoot`.
- Produces: 保留 `thread_root.rs` 的 `RetryPolicy` 与 `RuntimeBinding` 修复策略，底层请求走 `DaemonClient`。

- [ ] **Step 1: 迁移 `attach.rs`、`binding.rs`、`thread_root.rs`**

- `attach.rs` / `binding.rs` / `thread_root.rs` 的 `AttachApplicationRoot` / `ActivateApplicationRoot` / `DetachApplicationRoot` / `Status` 改调 `DaemonClient`。
- `binding.rs:415` `is_liveness_error` 改调 `err.is_transport_gone()`；`attach.rs:602` `is_dead_io` 改为经 `IpcError::Io` 委派 `is_transport_gone()`（保持启动期 `is_startup_io` 独立）。
- `lib.rs:1367` `format_ipc_rejection` 与 `attach.rs:462` `describe_rejection` 收敛为基于 `remote_error(response)` 的前缀格式化。

- [ ] **Step 2: 迁移 `delegation_tools.rs`**

- `ReadTaskDiff` 等共享变体改调 `DaemonClient::read_diff`；`subagent` 独占变体（`Spawn*`/`WaitAgent`）经 `DaemonClient::send` 调用（保留 `reply_budget`）。

- [ ] **Step 3: 运行 `yi-agent-subagent` 全部测试并提交**

Run: `cd yi-agent-rs && just test-crate yi-agent-subagent`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent-subagent
git commit -m "refactor(subagent): adopt DaemonClient and IpcError::is_transport_gone"
```

---

### Task 4: 迁移 `yi-agent-app-server` 并修复两处 async 阻塞缺陷

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs:180-200`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs:100-175`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/task_bridge.rs:65-125`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs:505-528`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/agent.rs:270-385`

**Interfaces:**
- Consumes: `DaemonClient`, `IpcError::is_transport_gone`.
- Produces: `forward_to_daemon` 变为 `async fn`（内部 `tokio::task::spawn_blocking`）；`watchers.rs` 消除 `socket_is_gone` 副本且不再阻塞 tokio worker。

- [ ] **Step 1: 为 `task_bridge` 与 `watchers` 编写不阻塞当前 tokio worker 的异步测试（TDD 红灯）**

在 `task_bridge.rs` 测试中起一个模拟慢响应 `UnixListener`（sleep 150ms），在 `#[tokio::test(flavor = "current_thread")]` 下并发 `tokio::join!` 一个 20ms timer 与 `forward_to_daemon`，断言 timer 在 80ms 内完成（证明未阻塞 worker）。

- [ ] **Step 2: 运行测试确认红灯**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server forward_to_daemon_does_not_block_worker`
Expected: FAIL（同步阻塞导致 timer 被拖到 >150ms）

- [ ] **Step 3: 迁移 5 处调用点并改 `spawn_blocking`**

- `watchers.rs:105` 删除 `socket_is_gone` 副本，改用 `err.is_transport_gone()`；`:155` 的 `ListTaskSummaries` 改用 `tokio::task::spawn_blocking(move || client.list_tasks(...)).await`。
- `task_bridge.rs:104` `forward_to_daemon` 改为 `async fn`，内部 `tokio::task::spawn_blocking(move || client.send(req)).await`，错误格式化改用 `IpcError` / `RemoteError` 的 `Display`；同步更新 `rpc/agent.rs` 调用点加 `.await` 并使用 `DaemonClient::preview_cancel` / `confirm_cancel`。
- `power_busy.rs:185` 与 `content/mod.rs:512` 改调 `DaemonClient::list_tasks`。

- [ ] **Step 4: 全仓校验并提交**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent-app-server
git commit -m "fix(app-server): adopt DaemonClient and offload blocking IPC to spawn_blocking"
```
