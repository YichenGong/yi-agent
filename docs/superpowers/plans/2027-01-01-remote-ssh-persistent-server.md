# Remote SSH 远端常驻 App-Server Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 Remote SSH 远端 `app-server` 改造为脱离 SSH 生命周期的 Unix Domain Socket 常驻守护进程（`--listen unix://` + `attach` + `stop`），支持关闭/强杀本地 Desktop 后远端持续运行、0 客户端挂起审批与重连自动恢复弹窗、版本切换平滑替换及显式停止远端服务。

**Architecture:** 远端常驻 `yi-agent app-server --listen unix://$HOME/.yi-agent/remote-app-server.sock` 复用既有 `serve()` 主循环与 `Broadcaster`（每个 UDS 客户端赋予 `Scope::Admin`、`local_required = false`、`ApprovalDisconnectPolicy::PersistUntilResolved`）。本地 Desktop 的 SSH 命令改为 `yi-agent app-server attach [--replace]`，由 `attach` 在远端负责单实例互斥、按需 `setsid()` 派生、版本替换与 `stdin/stdout ↔ UDS` 双向转发；桌面端同时区分「断开连接」与「停止远端服务（`remote_stop_server`）」并保护运行中版本目录不被清理脚本误删。

**Tech Stack:** Rust (`tokio::net::UnixListener`/`UnixStream`, `libc::setsid`, `yi-agent-paths::flock`, `clap`), Tauri (`desktop/src-tauri`), React + TypeScript + Vitest (`desktop/src`).

## Global Constraints

- **Spec 引用**：完整设计见 `docs/superpowers/specs/2027-01-01-remote-ssh-persistent-server-design.md`。
- **Unix-only 远端约束**：`serve_unix`、`attach`、`stop` 的 Unix Domain Socket 与 `setsid()` 实现必须用 `#[cfg(unix)]` 保护；非 Unix 平台须能正常编译（在 CLI 入口返回明确错误）。
- **零回归约束**：本地 `stdio` 模式与既有 `ws://` / `--relay` 模式的审批超时、断连中断语义及全部既有测试必须保持不变。
- **不改 `remote.json` Schema**：保持 `CONFIG_VERSION = 2`，不做破坏性配置迁移。
- **CI 与提交规范**：每个任务在 `yi-agent-rs/` 下跑对应 crate 测试（`just test-crate <crate>`），桌面端跑 `cd desktop && npm test` 与 `cargo test --manifest-path desktop/src-tauri/Cargo.toml`；最终提交前跑 `cargo fmt --all`、`just ci-fast` / `just ci`。不要在 commit message 中写 `Co-Authored-By: Claude ...`。
- **进度维护**：完成全部任务后同步更新 `docs/project-management/remote-ssh.md` 与 `docs/project-management/README.md`。

---

## File Structure Map

- **Create**:
  - `yi-agent-rs/crates/yi-agent-app-server/src/unix.rs` — UDS 常驻传输层（`serve_unix`、`serve_unix_body`、`RemoteServerMeta`、锁与 socket 权限 `0600`、多客户端 NDJSON 读写循环）。
  - `yi-agent-rs/crates/yi-agent/src/remote_attach.rs` — `app-server attach [--socket] [--replace]` 与 `app-server stop [--socket]` 实现（启动互斥锁、版本检测、平滑替换、`setsid()` 派生、双向流转发）。
- **Modify**:
  - `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs` — 新增 `ClientId::unix(uuid)` 与定向发送辅助（如 `send_to`）。
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` — 新增 `ApprovalDisconnectPolicy` 与 `PendingApproval`（含 `thread_id` + `frame`），支持 `PersistUntilResolved`（0 客户端不中断、无 300s 超时）。
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs` — `serve()` 接入 `ApprovalDisconnectPolicy`、在 `initialize` 与 `thread/subscribe` 成功后重放匹配 `PendingApproval`。
  - `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` — 导出 `unix` 模块与 `serve_unix`。
  - `yi-agent-rs/crates/yi-agent/src/config.rs` — 扩展 `Command::AppServer` 支持子命令 `attach` / `stop` 与 `--listen unix://<path>`。
  - `yi-agent-rs/crates/yi-agent/src/main.rs` — `parse_listen` / `AppServerMode` 支持 `Unix(PathBuf)` 并分发 `attach` / `stop`。
  - `desktop/src-tauri/src/remote/argv.rs` — `remote_argv_with_mux` 切到 `app-server attach`，新增 `remote_argv_with_options(..., replace)` 与 `remote_stop_argv_with_mux`。
  - `desktop/src-tauri/src/remote/transfer.rs` — `remote_prune_old_versions_cmd` 保护 `remote-app-server.meta.json` 中正在运行的版本目录。
  - `desktop/src-tauri/src/bridge.rs` & `desktop/src-tauri/src/lib.rs` — `force_reinstall` 首轮传 `replace = true`；新增受闸门保护的 `remote_stop_server` Tauri 命令。
  - `desktop/src/hooks/notificationRouter.ts` & `desktop/src/RemoteSettings.tsx` & i18n — 远端断连清理本地瞬态审批弹窗但不误标中断；设置页新增「停止远端服务」按钮与中英文文案。

---

### Task 1: `yi-agent-app-server` 审批挂起与待审批重放机制

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`

**Interfaces:**
- Consumes: 现有 `Broadcaster`（`broadcast.rs`）、`TurnDriver`（`turn_driver.rs`）、`serve()`（`transport/mod.rs`）。
- Produces:
  - `ClientId::unix(uuid: uuid::Uuid) -> Self`（格式 `"unix-{uuid}"`）。
  - `pub(crate) enum ApprovalDisconnectPolicy { AbortOnDisconnectWithTimeout, PersistUntilResolved }`
  - `pub(crate) struct PendingApproval { pub(crate) tx: oneshot::Sender<Decision>, pub(crate) thread_id: String, pub(crate) frame: serde_json::Value }`
  - `pub(crate) type PendingApprovals = Arc<tokio::sync::Mutex<HashMap<String, PendingApproval>>>;`
  - `Broadcaster::replay_pending_approvals(&self, client: &ClientId, pending: &PendingApprovals, filter_threads: Option<&HashSet<String>>)`（在 `initialize` 与 `thread/subscribe` 时调用）。

- [ ] **Step 1: Write failing unit tests for `PersistUntilResolved` and replay**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` 末尾新增两个测试（使用 `#[tokio::test]`）：
1. `persist_policy_keeps_awaiting_approval_with_zero_clients_and_replays_on_initialize`：
   - 构造 `serve()` 时传入 `ApprovalDisconnectPolicy::PersistUntilResolved`（可用一个共享 `Broadcaster` + `inbound` channel，与 `ws.rs` 测试同款）；
   - 客户端 A 启动一个需要工具审批的 turn，在触发审批前断开客户端 A（从 `hub.unregister(&client_a)`）；
   - 断言线程状态变为 `ThreadStatus::AwaitingApproval` 且不会收到 `TurnCompleted(Interrupted)`；
   - 新注册客户端 B（`ClientId::unix(Uuid::new_v4())`，`Feed::All`），发送 `initialize`；
   - 断言客户端 B 收到重放的 `item/toolCall/requestApproval` 帧（含原始 `id`、`thread_id`、`tool_name`）；
   - 客户端 B 回复 `Allow`，断言收到 `item/toolCall/approvalResolved` 且 turn 正常 `TurnCompleted(Completed)`。
2. `persist_policy_replays_matching_approval_on_thread_subscribe`：
   - 客户端 B 注册为 `Feed::Only(empty)`，发送 `thread/subscribe` 订阅目标 `thread_id`，断言收到该线程未决的 `item/toolCall/requestApproval`。

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(persist_policy_)'`
Expected: FAIL（`ApprovalDisconnectPolicy`、`ClientId::unix` 等尚未定义）。

- [ ] **Step 3: Implement `ClientId::unix`, `PendingApproval`, `ApprovalDisconnectPolicy`, and replay hooks**

1. 在 `broadcast.rs` 新增：
   ```rust
   pub fn unix(uuid: uuid::Uuid) -> Self {
       Self(format!("unix-{uuid}"))
   }
   ```
   并在 `Broadcaster` 新增非阻塞/带背压定向发送方法 `send_to_await(&self, client: &ClientId, frame: Value) -> Result<(), Closed>`（或复用现有 `reply`），供重放未决审批使用。
2. 在 `turn_driver.rs`：
   - 定义 `ApprovalDisconnectPolicy` 与 `PendingApproval`；
   - 将 `pending` 的值类型从 `oneshot::Sender<Decision>` 改为 `PendingApproval`（同步更新 `transport/mod.rs` 中的 `route_client_response` 调用 `entry.tx.send(decision)`）；
   - 序列化 `frame` 成功后插入 `PendingApproval { tx: dtx, thread_id: thread_id.clone(), frame: frame.clone() }`；
   - 在 `hub.broadcast_await(Some(thread_id), frame).await` 之后：仅当 `approval_policy == ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout && !hub.is_connected(client)` 时走断连中止分支；
   - 在等待 `tokio::select!` 循环中：当 `approval_policy == ApprovalDisconnectPolicy::PersistUntilResolved` 时，超时分支改为 `std::future::pending::<()>()`（仅响应 `drx` 与 `interrupt_rx`）。
3. 在 `transport/mod.rs`：
   - `serve()` 新增 `approval_policy: ApprovalDisconnectPolicy` 参数（`scoped.rs` 与 `ws.rs` 传 `ApprovalDisconnectPolicy::AbortOnDisconnectWithTimeout`）；
   - 在 `initialize` 响应写回后：若当前客户端为 `Feed::All`，按 `perm_id` 排序重放 `pending` 中全部 `frame`；
   - 在 `thread/subscribe` 响应写回后：重放 `pending` 中 `thread_id` 位于订阅集合内的 `frame`。

- [ ] **Step 4: Run tests to verify pass and no regressions**

Run: `cd yi-agent-rs && just test-crate yi-agent-app-server`
Expected: PASS（新增测试与既有全部 `yi-agent-app-server` 测试全绿）。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): support persistent pending approvals and reconnect replay"
```

---

### Task 2: `yi-agent-app-server` Unix Domain Socket 传输层（`serve_unix`）

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/unix.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/unix.rs`（`#[cfg(all(test, unix))]`）

**Interfaces:**
- Consumes: Task 1 的 `ClientId::unix`、`ApprovalDisconnectPolicy::PersistUntilResolved`、`serve()`；以及 `yi_agent_paths::flock`、`crate::server::startup::run_production_startup`、`crate::server::transport::stdio::{read_lines, pump_stdout}`。
- Produces:
  - `#[cfg(unix)] pub struct RemoteServerMeta { pub pid: u32, pub version: String, pub socket_path: String, pub started_at: i64 }`
  - `#[cfg(unix)] pub fn remote_server_lock_path(instance_home: &Path) -> PathBuf`（`<instance_home>/remote-app-server.lock`）
  - `#[cfg(unix)] pub fn remote_server_meta_path(instance_home: &Path) -> PathBuf`（`<instance_home>/remote-app-server.meta.json`）
  - `#[cfg(unix)] pub fn default_remote_socket_path(instance_home: &Path) -> PathBuf`（`<instance_home>/remote-app-server.sock`）
  - `#[cfg(unix)] pub async fn serve_unix(socket_path: PathBuf, cfg: ServerConfig, workspaces: Vec<PathBuf>, ...) -> anyhow::Result<()>`（生产入口）与 `serve_unix_body`（测试接缝，跳过 `run_production_startup`）。

- [ ] **Step 1: Write failing tests in `src/unix.rs`**

在新建的 `yi-agent-rs/crates/yi-agent-app-server/src/unix.rs` 中先写 `#[cfg(all(test, unix))] mod tests`：
1. `unix_socket_has_0600_permissions_and_writes_meta_and_lock`：启动 `serve_unix_body` 到 tempdir 下的 `.sock`，验证 socket 文件权限 `mode & 0o777 == 0o600`、`remote-app-server.meta.json` 含当前 `pid` 与版本、以及 `remote-app-server.lock` 已被独占持有（二次启动应返回错误）。
2. `unix_server_survives_all_clients_disconnecting_and_reattaches`：
   - 客户端 1 连 UDS、发 `initialize` 并验证 `Scope::Admin` 能力（如调用一个 `Admin` 方法或 `thread/listAll`）；
   - 断开客户端 1；
   - 等待 100ms 后客户端 2 连同一个 UDS，发 `initialize` 并成功收到响应，证明主循环在 0 客户端期间保持存活；
   - 触发关停信号后，验证 `serve_unix_body` 优雅退出并清理 `.sock` 与 `.meta.json`。
3. `unix_server_keeps_in_flight_approval_across_client_reconnect`：
   - 使用 mock permission agent，客户端 1 发起需要审批的 turn 后立刻断开 UDS；
   - 客户端 2 随后连接并发送 `initialize`，断言收到重放的 `item/toolCall/requestApproval`，回复 `Allow` 后 turn 正常完成。

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(unix_)'`
Expected: FAIL（`serve_unix_body` 未实现）。

- [ ] **Step 3: Implement `src/unix.rs` and export in `src/lib.rs`**

核心实现要点：
- 获取 `remote_server_lock_path(&instance_home)` 的独占非阻塞 `flock`（失败即 `bail!("remote app-server is already running")`）；
- 确保父目录存在且权限 `0700`；若旧 socket 文件存在则 `remove_file`；`UnixListener::bind(&socket_path)` 后用 `std::os::unix::fs::PermissionsExt::from_mode(0o600)` 设置权限；
- 原子写入 `RemoteServerMeta`（临时文件 + `rename`）；
- 创建共享 `Broadcaster`、`inbound` mpsc channel（容量同 `ws.rs`）、`client_scopes`、`initialized` 等共享状态；
- 启动 accept 任务：每接入一条 `UnixStream`，`stream.into_split()`，分配 `ClientId::unix(Uuid::new_v4())`，注册到 `Broadcaster`（`Feed::All`）与 `client_scopes`（`Scope::Admin`），派生读任务（复用 `read_lines` 语义，但 EOF 时只注销该 `ClientId`、不关闭主 `inbound`）与写任务（复用 `pump_stdout`）；
- 主任务调用 `serve(..., None /* stdio_eof */, ApprovalDisconnectPolicy::PersistUntilResolved)`；
- `serve()` 返回后 abort accept 任务、清理 `socket_path` 与 `meta_path`、drop 文件锁。
- 在 `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` 导出 `#[cfg(unix)] pub mod unix;` 与 `#[cfg(unix)] pub use unix::serve_unix;`。

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-app-server`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): add persistent Unix domain socket transport"
```

---

### Task 3: `yi-agent` CLI 支持 `--listen unix://`、`app-server attach` 与 `app-server stop`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/remote_attach.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Test: `yi-agent-rs/crates/yi-agent/src/remote_attach.rs`（`#[cfg(all(test, unix))]`）与 `yi-agent-rs/crates/yi-agent/src/config.rs`

**Interfaces:**
- Consumes: Task 2 的 `yi_agent_app_server::unix::{serve_unix, RemoteServerMeta, remote_server_lock_path, remote_server_meta_path, default_remote_socket_path}`、`yi_agent_paths::flock`。
- Produces:
  - CLI 入口：
    - `yi-agent app-server --listen unix://<path>`
    - `yi-agent app-server attach [--socket <path>] [--replace]`
    - `yi-agent app-server stop [--socket <path>]`
  - `pub(crate) fn run_attach(socket: Option<PathBuf>, replace: bool) -> anyhow::Result<()>`
  - `pub(crate) fn run_stop(socket: Option<PathBuf>) -> anyhow::Result<()>`

- [ ] **Step 1: Write failing tests for CLI parsing and `attach`/`stop` lifecycle**

1. 在 `yi-agent-rs/crates/yi-agent/src/config.rs` tests 中增加 clap 解析测试：
   - `yi-agent app-server --listen unix:///tmp/test.sock` → `Command::AppServer { listen: "unix:///tmp/test.sock", action: None, .. }`
   - `yi-agent app-server attach` → `action: Some(AppServerAction::Attach { socket: None, replace: false })`
   - `yi-agent app-server attach --replace --socket /tmp/a.sock` → `replace: true, socket: Some("/tmp/a.sock")`
   - `yi-agent app-server stop` → `action: Some(AppServerAction::Stop { socket: None })`
2. 在 `yi-agent-rs/crates/yi-agent/src/remote_attach.rs` 新增集成测试（使用独立 `tempdir` 作为 `instance_home`，可注入测试子命令或启动真实 `serve_unix` 桩进程）：
   - `attach_spawns_detached_server_and_reuses_same_pid_on_second_attach`：首次 `ensure_remote_server` 拉起常驻进程（验证 `setsid` 后 `getsid(child_pid) != getsid(0)`），第二次调用返回相同 PID；
   - `attach_replace_restarts_running_server_with_new_pid`：传 `replace = true` 或模拟 `meta.version != expected_version`，验证旧 PID 退出且拉起新 PID；
   - `concurrent_attach_spawns_only_one_server`：双线程并发调用 `ensure_remote_server`，验证两者拿到同一个 PID；
   - `stop_terminates_running_server_and_is_idempotent`：调用 `stop_remote_server` 后验证进程退出、锁释放，再次调用仍返回 `Ok(())`。

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(attach_|concurrent_attach|stop_terminates|app_server_)'`
Expected: FAIL（`AppServerAction` / `remote_attach` 尚未实现）。

- [ ] **Step 3: Implement `config.rs`, `main.rs`, and `remote_attach.rs`**

1. `config.rs`：
   ```rust
   #[derive(Subcommand, Debug)]
   pub enum AppServerAction {
       /// Attach stdin/stdout to the persistent Unix-socket app-server, starting it if needed.
       Attach {
           #[arg(long)]
           socket: Option<PathBuf>,
           #[arg(long)]
           replace: bool,
       },
       /// Gracefully stop the persistent Unix-socket app-server if running.
       Stop {
           #[arg(long)]
           socket: Option<PathBuf>,
       },
   }
   ```
   在 `Command::AppServer` 中添加 `#[command(subcommand)] action: Option<AppServerAction>`（注意原有 `--listen`、`--relay` 保持默认无子命令时的全部兼容行为）。
2. `main.rs`：
   - `Listen` 新增 `Unix(PathBuf)`，`parse_listen` 解析 `unix://<path>`（拒绝空路径）；
   - `AppServerMode` 新增 `Unix(PathBuf)`，在 `run_app_server` 中先判断 `action`（`Some(Attach)` → `remote_attach::run_attach`，`Some(Stop)` → `remote_attach::run_stop`），`None` 时按 `AppServerMode` 分发，其中 `Unix(path)` 在 `#[cfg(unix)]` 调用 `yi_agent_app_server::serve_unix(...)`、`#[cfg(not(unix))]` 返回不支持错误。
3. `remote_attach.rs`（`#[cfg(unix)]` 主实现 + `#[cfg(not(unix))]` 明确报错桩）：
   - 持有 `<instance_home>/remote-app-server.start.lock` 期间完成「探测现有实例 → 版本不一致/replace 时 `SIGTERM`(5s)+`SIGKILL`(2s) 停旧 → `pre_exec(libc::setsid())` 派生 `current_exe() app-server --listen unix://<sock>`（`stdin/stdout = null`，`stderr` 追加打开 `<instance_home>/logs/remote-app-server.log`，超过 10 MiB 轮转 `.1`）→ 轮询等待 socket 可连（上限 10s）」；
   - 释放启动锁后，进入 `tokio::io::copy` 双向转发 `tokio::io::stdin() ↔ UDS write` 与 `UDS read ↔ tokio::io::stdout()`，任一端 EOF/错误即退出；
   - `stop` 同样在持有启动锁下读取 `meta.json` 与 `remote-app-server.lock`，若存活则发 `SIGTERM` 等锁释放（5s，超时 `SIGKILL` 等 2s），最后清理残留 `sock`/`meta.json`。

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/
git commit -m "feat(cli): add app-server unix listen, attach, and stop subcommands"
```

---

### Task 4: Tauri 桥接层切换为 `attach`、保护运行中版本目录并新增 `remote_stop_server`

**Files:**
- Modify: `desktop/src-tauri/src/remote/argv.rs`
- Modify: `desktop/src-tauri/src/remote/transfer.rs`
- Modify: `desktop/src-tauri/src/bridge.rs`
- Modify: `desktop/src-tauri/src/lib.rs`
- Test: `desktop/src-tauri/src/remote/argv.rs`、`desktop/src-tauri/src/remote/transfer.rs`、`desktop/src-tauri/src/bridge.rs`

**Interfaces:**
- Consumes: Task 3 提供的远端命令 `yi-agent app-server attach [--replace]` 与 `yi-agent app-server stop`。
- Produces:
  - `argv::remote_argv_with_options(server: &RemoteServer, version: &str, mux: Option<&Path>, replace: bool) -> Result<Vec<String>, ProfileError>`
  - `argv::remote_stop_argv_with_mux(server: &RemoteServer, version: &str, mux: Option<&Path>) -> Result<Vec<String>, ProfileError>`
  - Tauri command: `pub async fn remote_stop_server(app: AppHandle, server_id: String) -> Result<(), String>`

- [ ] **Step 1: Write failing unit tests in `argv.rs`, `transfer.rs`, and `bridge.rs`**

1. `argv.rs`：
   - 更新并新增测试：默认 `remote_argv` 生成 `exec "$HOME/.yi-agent/bin/<ver>/yi-agent" app-server attach`；
   - `remote_argv_with_options(..., true)` 生成 `... app-server attach --replace`；
   - `remote_stop_argv_with_mux` 生成 `... app-server stop`。
2. `transfer.rs`：
   - 在 `remote_prune_old_versions_cmd` 测试中新增用例：在临时 `HOME/.yi-agent/bin/` 创建 3 个版本目录（`0.1.29`、`0.1.30`、`0.1.31`），写入 `HOME/.yi-agent/remote-app-server.meta.json` 指向 `"version": "0.1.29"`，执行 `sh -c <cmd>`（`keep_version = "0.1.31"`），断言 `0.1.31`（目标）、`0.1.30`（最新旧版）和 `0.1.29`（正在运行）均被保留，而更老的 `0.1.28` 被删除。
3. `bridge.rs`：
   - 确认现有静态审计测试 `every_remote_command_is_gated_or_is_cleanup` 把 `remote_stop_server` 纳入受闸门保护命令清单。

- [ ] **Step 2: Run Rust tests to verify they fail**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml remote::argv remote::transfer every_remote_command`
Expected: FAIL（`argv.rs` 仍生成 `--listen stdio://`，`remote_stop_argv_with_mux` 与 `remote_stop_server` 未定义）。

- [ ] **Step 3: Implement changes in `argv.rs`, `transfer.rs`, `bridge.rs`, and `lib.rs`**

1. `argv.rs`：
   - `remote_argv_with_mux` 委托给 `remote_argv_with_options(server, version, mux, false)`；
   - `remote_argv_with_options` 生成 `exec "{bin}" app-server attach`（`replace == true` 时追加 ` --replace`）；
   - 新增 `remote_stop_argv_with_mux` 生成 `exec "{bin}" app-server stop`（同样带 `BatchMode=yes`、`ConnectTimeout=20`、`StrictHostKeyChecking=yes` 及可选 mux/port）。
2. `transfer.rs`：
   - `remote_prune_old_versions_cmd` 增加：
     ```sh
     RUNNING=$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$HOME/.yi-agent/remote-app-server.meta.json" 2>/dev/null | head -n 1);
     ```
     并在循环内跳过 `[ -n "$RUNNING" ] && [ "$d" = "$RUNNING" ] && continue;`。
3. `bridge.rs` & `lib.rs`：
   - `Sidecar` 新增 `pending_replace: Mutex<HashSet<ProfileKey>>`（`connect_remote` 在 `force_reinstall == true` 时插入该槽位；`spawn_remote_once` 调用 `take` 消费一次并传给 `remote_argv_with_options`）；
   - 新增 `#[tauri::command] pub async fn remote_stop_server(app: AppHandle, server_id: String) -> Result<(), String>`：校验 `remote_gate()` → 先执行本地槽位断开（同 `remote_disconnect`）→ 在阻塞线程上跑带 15s 超时的 `ssh` 执行 `remote_stop_argv_with_mux`（若远端二进制不存在返回 127，视作未运行返回 `Ok(())`）；
   - 在 `desktop/src-tauri/src/lib.rs` 的 `tauri::generate_handler![...]` 注册 `bridge::remote_stop_server`。

- [ ] **Step 4: Run Tauri tests to verify pass**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/
git commit -m "feat(desktop): attach to persistent remote app-server and add remote_stop_server"
```

---

### Task 5: 前端断连保护、审批重连恢复与设置页「停止远端服务」按钮

**Files:**
- Modify: `desktop/src/hooks/notificationRouter.ts`
- Modify: `desktop/src/RemoteSettings.tsx`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts`
- Test: `desktop/src/hooks/notificationRouter.test.ts`、`desktop/src/RemoteSettings.test.tsx`

**Interfaces:**
- Consumes: Task 4 的 Tauri 命令 `remote_stop_server({ serverId })` 与 Task 1/2 重连后重放的 `item/toolCall/requestApproval` 反向请求。
- Produces:
  - 远端槽位断连不误标 `sidecar_exited` 且清理过期瞬态审批弹窗句柄；
  - 设置页 `ServerRow` 新增「停止远端服务」操作按钮及中英文提示文案。

- [ ] **Step 1: Write failing frontend tests**

1. 在 `desktop/src/hooks/notificationRouter.test.ts` 新增测试：
   - 模拟远端槽位（非 `local`）存在 `running` / `awaiting_approval` 会话时收到 `disconnected` 状态事件，断言线程状态**不会**被标记为 `interrupted (sidecar_exited)`，且重连后收到 `item/toolCall/requestApproval` 能正常进入待审批状态。
2. 在 `desktop/src/RemoteSettings.test.tsx` 新增测试：
   - 渲染已配置的服务器行，断言存在「停止远端服务」按钮，点击后调用 `invoke("remote_stop_server", { serverId: server.id })`；安装中/停止中时按钮禁用，失败时展示错误提示。

- [ ] **Step 2: Run frontend tests to verify they fail**

Run: `cd desktop && npx vitest run src/hooks/notificationRouter.test.ts src/RemoteSettings.test.tsx`
Expected: FAIL（设置页尚无「停止远端服务」按钮）。

- [ ] **Step 3: Implement frontend changes**

1. `desktop/src/hooks/notificationRouter.ts`：
   - 核查并确保仅 `local` 槽位的 `exited` 才触发 `markInterrupted("sidecar_exited")`；远端槽位断连时只清掉该槽位已失效的瞬态待答审批句柄（避免离线误点），保留线程视图等重连后由 `thread/listAll` + 重放的 `item/toolCall/requestApproval` 权威覆写。
2. `desktop/src/lib/i18n/messages/zh/settings.ts` & `en/settings.ts`：
   - 新增文案键：
     - `zh`：`stopServer: "停止服务"`、`stoppingServer: "停止中..."`、`disconnectHint: "仅断开本地连接，远端任务继续运行"`、`stopServerConfirmTitle` / `stopServerTooltip: "停止远端常驻 app-server 进程"`；
     - `en`：`stopServer: "Stop server"`、`stoppingServer: "Stopping..."`、`disconnectHint: "Disconnects locally; remote tasks keep running"`、`stopServerTooltip: "Stop the persistent remote app-server process"`。
3. `desktop/src/RemoteSettings.tsx`：
   - 在 `ServerRow` 操作栏中为已连接（或曾连接）的服务器增加「停止服务」按钮（次级样式 `SETTINGS_BTN_GHOST`，点击调用 `invoke("remote_stop_server", { serverId: server.id })`，管理局部 `stopping` 加载态与错误反馈）。

- [ ] **Step 4: Run frontend tests and typecheck**

Run: `cd desktop && npm test && npm run build`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/
git commit -m "feat(desktop-ui): add stop remote server action and preserve remote state on disconnect"
```

---

### Task 6: 项目进度更新与全量 CI 验证

**Files:**
- Modify: `docs/project-management/remote-ssh.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: Update project management docs**

在 `docs/project-management/remote-ssh.md` 登记远端常驻 UDS `app-server`、`attach`/`stop`、0 客户端挂起审批重放及桌面「停止远端服务」条目（状态 `[x]`，附可验证代码位置与命令），并同步更新 `docs/project-management/README.md` 计数。

- [ ] **Step 2: Format and run full CI verification**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm test && cargo test --manifest-path src-tauri/Cargo.toml
```
Expected: 全部绿灯通过。

- [ ] **Step 3: Commit**

```bash
git add docs/project-management/
git commit -m "docs(pm): record remote ssh persistent app-server completion"
```
