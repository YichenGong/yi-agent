# `yi-agent-store::ipc::DaemonClient` 类型化客户端设计规范

日期：2026-12-13  
状态：Approved

## 1. 背景与问题

全仓生产代码中直接调用 `yi_agent_store::ipc::send_request*` 的位置共有 **48 处**（`yi-agent` 25、`yi-agent-subagent` 16、`yi-agent-app-server` 5、`yi-agent-supervisors` 2），衍生出五类系统性重复与一类并发缺陷：

1. **两跳控制协议重复 6 份**：`PauseTask` / `ResumeTask` / `RetryTask` 在协议层要求 `session_id + task_id`，`main.rs:570-590,712-728` 与 `tui/app/daemon_ops.rs:138-193` 各自实现了一套"先 `InspectTask` 取 `session_id`，再发控制请求"。
2. **错误格式化 6-7 份**：`main.rs:36`、`daemon_ops.rs:3`、`daemon_ops.rs:428`、`subagent/lib.rs:1367`、`subagent/attach.rs:462`、`main.rs:1289`、`app-server/server/task_bridge.rs:114` 各自手工格式化 `IpcResponse::Error { code, message }`。
3. **响应解包与握手重复**：`ListTaskSummaries` 响应解包 6 份、`AttachApplicationRoot` 握手 4 份、`Cancel` 预览/确认 4-5 份、`Status` 解析 4 份。
4. **传输断连判定重复 3 份**：`subagent/binding.rs:415` `is_liveness_error`、`subagent/attach.rs:602` `is_dead_io`、`app-server/server/watchers.rs:105` `socket_is_gone`（注释自认副本）。
5. **现存并发缺陷**：`app-server/server/watchers.rs:155` 与 `app-server/server/task_bridge.rs:104` 在 `async fn` 中直接调用阻塞的 `send_request`（最长阻塞 tokio worker 30 秒），而 `content/mod.rs:505` 已正确使用 `spawn_blocking`。

## 2. 全局约束（Global Constraints）

- **同步 API**：`DaemonClient` 必须保持同步阻塞实现（底层是 `std::os::unix::net::UnixStream` + `libc::poll`），不引入 `async fn` 污染 `supervisors`、`subagent/attach.rs` 等同步调用方。
- **保留 `reply_budget`**：所有常规请求必须经 `send_request` 发出，不得绕过 `reply_budget`（确保 `WaitAgent { timeout_ms }` 保留 `timeout_ms + 15s` 余量）。
- **保留 `connect` 总预算探活**：健康探针必须通过 `probe_status` 走 `send_status_until`，避免 `UnixStream::connect` 无超时卡死。
- **业务拒绝转为错误**：`send_request` 仍原样返回 `Ok(IpcResponse::Error { .. })` 以保持向后兼容，但 `DaemonClient` 的所有类型化方法必须经公开后的 `into_result`，将业务拒绝统一转为 `Err(IpcError::Remote { .. })`。
- **分层边界**：`yi-agent-store` 不得依赖 `yi-agent-subagent` 或 `yi-agent-app-server`。`thread_root.rs` 的 `RetryPolicy` 与 `RuntimeBinding` 修复逻辑留在 `yi-agent-subagent`。
- **MSRV**：遵循 workspace `rust-version = "1.89"`、`edition = "2024"`。

## 3. 设计方案

### 3.1 `yi-agent-store::ipc` 新增类型与方法

在 `yi-agent-store/src/ipc/client.rs` 将 `into_result` 从 `pub(crate)` 提升为 `pub`，并新增 `yi-agent-store/src/ipc/typed_client.rs`（从 `ipc/mod.rs` re-export）。

#### 统一错误与断连判定

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteError {
    pub code: IpcErrorCode,
    pub message: Option<String>,
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.message.as_deref().filter(|m| !m.is_empty()) {
            Some(msg) => write!(f, "{}: {msg}", self.code),
            None => write!(f, "{}", self.code),
        }
    }
}

pub fn remote_error(response: &IpcResponse) -> Option<RemoteError>;
```

在 `IpcError` 上新增：
- `pub fn is_transport_gone(&self) -> bool`：统一判定底层 socket 断开/不存在/对端已死（`NotFound` / `ConnectionRefused` / `ConnectionReset` / `BrokenPipe` / `UnexpectedEof` / `ConnectionAborted`）。
- 同步确保 `IpcError::Remote` 的 `Display` 使用与 `RemoteError` 一致的 `"{code}: {message}"` 格式。

#### 配套 DTO（仅依赖 `protocol.rs` 已有类型）

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonStatus {
    pub high_water_event_id: i64,
    pub live_apply_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelPreview {
    pub confirmation_token: String,
    pub task_ids: Vec<String>,
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedRoot {
    pub session_id: String,
    pub root_task_id: String,
    pub message_capability: Option<String>,
    pub workspace: PathBuf,
}
```

#### `DaemonClient` 接口

```rust
#[derive(Debug, Clone)]
pub struct DaemonClient {
    socket: PathBuf,
}

impl DaemonClient {
    pub fn for_runtime(runtime_dir: &Path) -> Result<Self, IpcError>;
    pub fn with_socket(socket: PathBuf) -> Self;
    pub fn socket(&self) -> &Path;

    // 原始与有界通道
    pub fn send(&self, req: IpcRequest) -> Result<IpcResponse, IpcError>;
    pub fn send_bounded(&self, req: IpcRequest, budget: Duration) -> Result<IpcResponse, IpcError>;
    pub fn probe_status(&self, deadline: &Deadline) -> Result<DaemonStatus, IpcError>;

    // 高频类型化方法
    pub fn status(&self) -> Result<DaemonStatus, IpcError>;
    pub fn stop(&self) -> Result<(), IpcError>;
    pub fn list_tasks(
        &self,
        session_id: Option<String>,
        active_only: bool,
        thread_id: Option<String>,
    ) -> Result<Vec<IpcTaskSummary>, IpcError>;
    pub fn inspect_task(&self, task_id: &str) -> Result<IpcTaskDetail, IpcError>;

    // 两跳控制（内部先 InspectTask 取 session_id）
    pub fn task_session_id(&self, task_id: &str) -> Result<String, IpcError>;
    pub fn pause_task(&self, task_id: &str) -> Result<(), IpcError>;
    pub fn resume_task(&self, task_id: &str) -> Result<(), IpcError>;
    pub fn retry_task(&self, task_id: &str) -> Result<(), IpcError>;

    pub fn preview_cancel(&self, task_id: &str, recursive: bool) -> Result<CancelPreview, IpcError>;
    pub fn confirm_cancel(
        &self,
        task_id: &str,
        recursive: bool,
        token: &str,
    ) -> Result<(), IpcError>;
    pub fn send_user_message(&self, task_id: &str, message: &str) -> Result<(), IpcError>;
    pub fn read_events(&self, task_id: &str, after: Option<i64>) -> Result<Vec<IpcEvent>, IpcError>;
    pub fn read_diff(&self, task_id: &str) -> Result<IpcTaskDiff, IpcError>;
    pub fn read_mailbox(&self, task_id: &str) -> Result<Vec<IpcMailboxMessage>, IpcError>;

    // Application Root 生命周期
    pub fn attach_root(
        &self,
        root_key: String,
        workspace: PathBuf,
        extra_workspaces: Vec<String>,
        run_id: Option<String>,
    ) -> Result<AttachedRoot, IpcError>;
    pub fn activate_root(&self, root: &AttachedRoot, objective: &str) -> Result<(), IpcError>;
    pub fn detach_root(&self, root: &AttachedRoot) -> Result<(), IpcError>;

    // 订阅（返回所有权，避免 &mut self 借用冲突）
    pub fn subscribe_events(
        &self,
        after: i64,
        filters: SubscriptionFilters,
    ) -> Result<Subscription, IpcError>;
    pub fn subscribe_trace(
        &self,
        after: i64,
        tasks: &[String],
        kinds: &[String],
    ) -> Result<TraceSubscription, IpcError>;
    pub fn read_trace(&self, task_id: &str) -> Result<TraceSnapshot, IpcError>;
}
```

### 3.2 四大消费方迁移

1. **`yi-agent`（`main.rs`、`tui/app/daemon_ops.rs`、`tui/app/popups.rs`）**：
   - 删除 `main.rs:36` 与 `daemon_ops.rs:3` 两份 `format_ipc_error` 及 `:428` 内联 Debug 格式化。
   - 删除 `main.rs:712` `inspect_session` 与 `daemon_ops.rs:138` `daemon_task_session_at`，`pause/resume/retry` 改调 `DaemonClient::{pause_task, resume_task, retry_task}`。
   - `Status`、`ListTaskSummaries`、`PreviewCancel`/`ConfirmCancel`、`AttachApplicationRoot` 全部改调 `DaemonClient`。
2. **`yi-agent-subagent`（`attach.rs`、`binding.rs`、`thread_root.rs`、`delegation_tools.rs`、`lib.rs`）**：
   - `attach.rs`、`binding.rs`、`thread_root.rs` 的 `Attach`/`Activate`/`Detach`/`Status` 改调 `DaemonClient`；`thread_root.rs` 的 `RetryPolicy` + repair 作为 `DaemonClient` 的薄包装保留。
   - `is_liveness_error`（`binding.rs:415`）与 `is_dead_io`（`attach.rs:602`）改为复用 `IpcError::is_transport_gone()`。
   - `format_ipc_rejection`（`lib.rs:1367`）与 `describe_rejection`（`attach.rs:462`）收敛为基于 `remote_error()` 的轻量前缀包装。
3. **`yi-agent-app-server`（`power_busy.rs`、`server/watchers.rs`、`server/task_bridge.rs`、`rpc/thread/content/mod.rs`、`rpc/agent.rs`）**：
   - 全部改用 `DaemonClient`。
   - `watchers.rs:105` 删除 `socket_is_gone` 副本，改用 `IpcError::is_transport_gone()`。
   - **修复 async 阻塞**：`watchers.rs:155` 与 `task_bridge.rs:104`（`forward_to_daemon`）改为 `tokio::task::spawn_blocking` 执行 `DaemonClient` 调用，不再阻塞 tokio worker 线程。
4. **`yi-agent-supervisors`（`daemon.rs:186,206`）**：
   - 改调 `DaemonClient::probe_status` / `stop`。

## 4. 非目标（Non-Goals）

- 不修改 daemon 侧 Wire 协议（`PROTOCOL_VERSION = 4` 不变，不把 `PauseTask` 等改成单跳协议以免破坏旧客户端兼容性）。
- 不将 `yi-agent-subagent` 独占的 `Spawn*`/`WaitAgent`/`fork-upload` 全部强行搬入 `DaemonClient`——单 crate 独占变体可继续经 `DaemonClient::send` + `into_result` 调用。

## 5. 验证标准

- `yi-agent-store` 新增测试覆盖：`RemoteError` 显示格式、`into_result` 对 `Error` 变体转 `Err(IpcError::Remote)`、`DaemonClient` 两跳 `pause/resume/retry`、`WaitAgent` 经 `DaemonClient::send` 仍保留 `reply_budget`、`IpcError::is_transport_gone()` 覆盖全部断连 `ErrorKind`。
- `yi-agent-app-server` 测试验证 `watchers` 与 `task_bridge` 在 tokio 多线程/单线程 runtime 下不阻塞 worker。
- 全仓 `just ci` 通过。
