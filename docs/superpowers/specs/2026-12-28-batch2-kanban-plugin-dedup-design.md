# 第二批 Overdesign 清理（子课题 A：看板与插件去重瘦身）设计规格

## 1. 背景与目标

`superpowers-kanban` 在 2026-11-26 并入主 workspace 之前，作为外部独立插件受“插件不得依赖宿主 crate”约束，因此在 `yi-agent-kanban-ipc` 与 `yi-agent-kanban-runner` 中复制了多份宿主侧能力，并保留了一套仅服务历史插件平台的旧业务 IPC 协议与孤立的 `quota.json` 配置子系统。

通过全仓实证核查与 `cargo tree` 验证：
- `yi-agent-kanban-ipc` 已直接依赖 `yi-agent-store`（用于跨平台 `LocalListener`/`LocalStream`/`Deadline`），因此 `kanban-runner -> kanban-ipc -> yi-agent-store` 早已在运行期依赖树内；旧注释中“runner 运行期不引入 `yi-agent-store`”的说法已过时。
- 真正有效的硬约束只有三条：
  1. `yi-agent-paths` 必须保持**零第三方依赖**（`desktop/src-tauri` 依赖它以避开 `rusqlite`）。
  2. `yi-agent-plugin-wire` 仅允许 `serde` 与 `serde_json`。
  3. `yi-agent-store` 不得反向依赖 `yi-agent-app-server` 或 `yi-agent-kanban-ipc`（会形成循环依赖）。

**本规格目标**：在保留 `yi-agent-supervisors` 通用多插件托管抽象的前提下，完成 3 组无争议去重与死代码清理：
1. **退役 `kanban-ipc` 旧业务通信协议**，将 runner 守护探活切换至 `yi_agent_store::ipc::send_status_until`。
2. **合并五处历史副本**：统一文件锁到 `yi-agent-paths::flock`；统一 Resident 注册表与 Daemon socket 路径规则到 `yi-agent-store`；统一 Plugin socket 回退规则与 `plugin.query` 客户端到 `yi-agent-kanban-ipc` 并由 `yi-agent-supervisors` 复用。
3. **清理 `quota.rs` 零调用死配置**，同步修正过时的依赖注释。

## 2. 明确的非目标（Non-Goals）

以下模块经实证仍在生产使用或需保留扩展性，**严禁删除或破坏**：
- **保留 `yi-agent-supervisors` 通用多插件托管模型**：保留 `SupervisorManifest`、`--describe` 刷新流程、占位符展开、`always_on`/`stop_when_disabled`/`session_driver` 字段。
- **保留 `yi-agent-kanban-core/src/calendar.rs` 全部功能**：`ConcurrencyWindow` 与时段配置已被前端 `desktop/src/lib/kanbanSettings.ts`（桌面端 + 移动端设置页）经 `kanban/settingsRead` / `kanban/settingsWrite` 完整使用，不是空功能。
- **保留 `yi-agent-kanban-runner/src/quota.rs` 的整机活动与租约域**：`QuotaDomain::{resolve, leases_dir, activity_dir}`、`ActivityClaim`、`LocalActivity`、`observe_machine` 均在生产代码（`lease.rs`、`service/quota.rs`、`service/mod.rs`）中活跃使用，必须保留。
- **不新增任何第三方依赖**，且保持 `yi-agent-paths` 零第三方依赖、`yi-agent-plugin-wire` 仅 `serde`/`serde_json`、`desktop/src-tauri` 依赖树零变化。
- **保持外部公开契约不变**：`yi-agent/src/tui/kanban_client.rs:316` 引用的 `kanban_ipc::socket::SocketPathError`、`supervisors::query_client` 导出路径、`contracts/fixtures/{ipc-protocol,daemon-socket}.json` 与 `kanban/contract/plugin-socket.json` 线上/磁盘契约格式不变。

---

## 3. 详细设计

### 3.1 `kanban-ipc` 旧业务协议退役

#### 现状与死代码边界
- `yi-agent-kanban-ipc/src/{wire.rs, client.rs, status_io.rs, status_io_windows.rs}`：
  - `Command::{CreateAutonomousSession, ListTaskSummaries}`、`Reply::{AutonomousSessionCreated, TaskSummaries}`、`TaskSummary`、`client::{encode_request, decode_response, send}` 全仓零生产调用。
  - 唯一生产调用点是 `kanban-runner/src/cli.rs:1953` 的 `daemon.probe()`，它只做 2s 总预算的 `Status` 探活（连续 3 次失败退出释放 `plugin.lock`）。
- `yi-agent-kanban-runner/src/client.rs`：`CreatedSession`、`BoardDaemon::create_session`、`BoardDaemon::task_state` 全仓零调用。
- `yi-agent-kanban-ipc/src/socket.rs:73`：`daemon_socket_for` 兼容壳全仓零调用。
- `yi-agent-kanban-ipc/src/server.rs:84`：`respond_line` 仅被本文件 `#[cfg(test)]` 调用。

#### 目标设计
1. **删除** `yi-agent-kanban-ipc/src/{wire.rs, client.rs, status_io.rs, status_io_windows.rs}` 与 `yi-agent-kanban-ipc/tests/status_budget.rs`，同步从 `yi-agent-kanban-ipc/src/lib.rs` 移除对应模块声明。
2. **删除** `yi-agent-kanban-ipc/src/socket.rs` 中的 `daemon_socket_for` 兼容壳；将 `yi-agent-kanban-ipc/src/server.rs` 中的 `respond_line` 改为 `#[cfg(test)] fn`（或私有 `fn`）。
3. **精简 `kanban-runner/src/client.rs`**：
   - 删除 `CreatedSession`、`create_session`、`task_state`。
   - `BoardDaemon::probe(&self)` 改调 `yi_agent_store::ipc::send_status_until(&self.socket, &yi_agent_store::deadline::Deadline::after(Duration::from_secs(2)))`。
   - 保持探活语义一致：协议版本均为 4；收到合法应答（含业务 `IpcResponse::Error`）均视为宿主存活；传输错误/超时/坏帧/版本或 `request_id` 不匹配均返回 `Err`，由外层 `Liveness::observe(result.is_ok(), 3)` 处理。
   - 若 `yi_agent_store::ipc::send_status_until` 对 `IpcResponse::Error` 的返回形态与旧 `probe` 有差异（例如映射为 `Err(IpcError::Remote { .. })`），`BoardDaemon::probe` 必须显式将业务错误识别为“宿主存活”（`Ok(())`），仅在传输/协议/超时失败时返回 `Err`，确保现有测试 `business_error_still_counts_as_alive` 语义不退化。
4. **测试与契约迁移**：
   - `yi-agent/tests/support/kanban_daemon.rs`、`yi-agent/tests/kanban_daemon_liveness.rs` 改用 `yi_agent_store::ipc`（`IpcRequest`/`IpcResponse`/`PROTOCOL_VERSION`）与 `yi_agent_store::scope`。
   - `contracts/fixtures/ipc-protocol.json` 保留给 `yi-agent-store/src/ipc/protocol.rs:948` 断言。

---

### 3.2 五处历史副本收口

#### 副本 1：文件锁统一下沉到 `yi-agent-paths::flock`（零第三方依赖）

- **现状副本**：
  1. `yi-agent-store/src/flock.rs`（`FileLock`、`try_acquire_exclusive`、`acquire_shared`、`is_exclusive_held` + 4 个路径构造 helper）
  2. `yi-agent-kanban-runner/src/file_lock.rs`（`FileLock`、`TryLockOutcome`、`lock_blocking`、`try_lock`、`try_lock_within`、`probe_contended`、`path()`）
  3. `yi-agent-kanban-core/src/switch.rs:79-101`（`acquire_cross_process_lock`）
  4. `yi-agent-app-server/src/settings_store.rs:571`（`acquire_cross_process_lock`）
- **前提验证**：上述四处均只使用 Rust 1.89 稳定的标准库 `std::fs::File::{lock, try_lock, lock_shared, unlock}`（workspace `rust-version = "1.89"`），零第三方依赖，Unix 走 `flock`、Windows 走 `LockFileEx`。
- **目标 API（`yi-agent-paths/src/flock.rs`）**：
  - `pub struct FileLock { _file: File, path: PathBuf }`，提供 `pub fn path(&self) -> &Path`。
  - `pub enum TryLockOutcome { Acquired(FileLock), Contended }`。
  - 核心方法（全部保证：自动建父目录、`create(true).read(true).write(true).truncate(false)`、EINTR 重试、Drop 关闭释放、**永不 unlink 锁文件**）：
    - `pub fn lock_blocking(path: &Path) -> io::Result<FileLock>`
    - `pub fn try_lock(path: &Path) -> io::Result<TryLockOutcome>`
    - `pub fn try_lock_within(path: &Path, budget: Duration, poll_interval: Duration) -> io::Result<TryLockOutcome>`（零 budget 至少尝试一次）
    - `pub fn acquire_shared(path: &Path) -> io::Result<FileLock>`
    - **显式区分缺失文件探测语义（均不创建文件）**：
      - `pub fn is_exclusive_held(path: &Path) -> io::Result<bool>`：文件不存在返回 `Ok(false)`（对齐 `store/src/flock.rs`）。
      - `pub fn probe_contended(path: &Path) -> io::Result<bool>`：文件不存在返回 `Err(ErrorKind::NotFound)`（对齐 `kanban-runner/src/file_lock.rs`）。
- **各调用方收口**：
  - `yi-agent-store/src/flock.rs`：保留 `app_server_lock_path` / `tui_kanban_lease_path` / `tui_kanban_host_lock_path` / `session_driver_lock_path` 等业务路径 helper；`FileLock` 改为 `pub use yi_agent_paths::flock::FileLock;`（或保持原方法名 `try_acquire_exclusive` / `acquire_shared` / `is_exclusive_held` 薄委托 `yi_agent_paths::flock`，零破坏 `store` 下游调用方）。
  - 删除 `yi-agent-kanban-runner/src/file_lock.rs`，runner 内所有调用（`persist.rs`、`quota.rs`、`merge_lock.rs`、`lease.rs`、`operations.rs`、`single_instance.rs`、`service/tests.rs`）改为直接使用 `yi_agent_paths::flock`。
  - 删除 `yi-agent-kanban-core/src/switch.rs` 与 `yi-agent-app-server/src/settings_store.rs` 中的局部 `acquire_cross_process_lock`，改调 `yi_agent_paths::flock::lock_blocking`。

#### 副本 2：Resident 注册表统一到 `yi-agent-store::resident`

- **现状**：`yi-agent-kanban-runner/src/resident.rs` 与 `yi-agent-store/src/resident.rs` 读写逻辑逐字同构，前者仅缺少 `entries`/`import_legacy_projects`。
- **目标**：
  - 将 `yi-agent-store` 在 `yi-agent-kanban-runner/Cargo.toml` 中从 `[dev-dependencies]` 提升为 `[dependencies]`（运行期依赖树零新增）。
  - 删除 `yi-agent-kanban-runner/src/resident.rs` 及冗余对照测试 `yi-agent-kanban-runner/tests/resident_parity.rs`。
  - runner 内所有调用点改调 `yi_agent_store::resident::{default_dir, registry_path, require, release, list}`。

#### 副本 3：Daemon socket 路径规则统一到 `yi-agent-store::scope` / `ipc::client`

- **现状**：`yi-agent-kanban-ipc/src/daemon_socket.rs` 逐字复制了 `yi-agent-store/src/scope.rs` 与 `ipc/client.rs:74-87` 的 SHA-256 哈希与 103 字节校验规则。
- **目标**：
  - 在 `yi-agent-store/src/scope.rs`（或 `ipc/client.rs`）提供公开的 `daemon_socket_with_home(runtime_dir: &Path, instance_home: &Path) -> Result<PathBuf, ...>`（含 `#[cfg(unix)]` 103 字节长度检查），供需要注入 home 的测试与调用方复用。
  - 删除 `yi-agent-kanban-ipc/src/daemon_socket.rs`（及其在 `lib.rs` 的导出），相关调用点（`kanban-runner/src/cli.rs`、`yi-agent/tests/kanban_daemon_liveness.rs`）直接改用 `yi_agent_store::ipc::client::socket_path_for` / `yi_agent_store::scope`。
  - 删除过时的 `yi-agent-kanban-ipc/tests/daemon_socket_contract.rs`（`yi-agent-store/tests/daemon_socket_contract.rs` 已覆盖完全相同的 `contracts/fixtures/daemon-socket.json` 契约），并清理 `yi-agent-store/examples/daemon_socket_contract_probe.rs` 中若不再被任何测试引用的孤立代码（先 grep 核查引用方再决定保留或删除）。

#### 副本 4：Plugin socket 回退规则统一到 `yi-agent-kanban-ipc::socket`

- **现状**：`yi-agent-supervisors/src/manifest.rs:190-226` 与 `yi-agent-kanban-ipc/src/socket.rs:29-112` 各有一份 SHA-256 回退算法；`yi-agent/src/tui/kanban_client.rs:316` 生产签名依赖 `kanban_ipc::socket::SocketPathError`。
- **依赖验证**：让 `yi-agent-supervisors` 依赖 `yi-agent-kanban-ipc` **无循环依赖**（`kanban-ipc` 依赖树为 `paths`/`plugin-wire`/`store`/`serde`/`serde_json`/`sha2`/`libc`，全部已在 `supervisors` 依赖树中，零新增第三方依赖）。
- **目标**：
  - 在 `yi-agent-supervisors/Cargo.toml` 中添加 `yi-agent-kanban-ipc = { path = "../yi-agent-kanban-ipc" }`。
  - `yi-agent-supervisors/src/manifest.rs` 删除重复的 `resolve_plugin_socket` / `resolve_plugin_socket_for_platform` 实现，改为委托 `yi_agent_kanban_ipc::socket::plugin_socket_for`（并将 `SocketPathError` 映射为 `SocketPathTooLong` 或设为类型别名，保持 `manifest.rs` 对外签名兼容）。
  - 保留 `yi-agent-kanban-ipc/src/socket.rs` 的编译期契约测试与 `manifest.rs` 的占位符展开测试。

#### 副本 5：`plugin.query` 客户端统一到 `yi-agent-kanban-ipc::query_client`

- **现状**：
  - `yi-agent-supervisors/src/query_client.rs` 实现更完整（共享 `Deadline`、`LocalStream::connect_with_deadline`、显式 `set_nonblocking(false)` 适配 macOS/connect 行为、帧上限校验、结构化 `QueryError::{Connect, Io, Protocol, Refused}`）。
  - `yi-agent-kanban-runner/src/cli.rs:1363-1432` 的 `query_live_daemon` 直接阻塞 `LocalStream::connect`（无连接超时）并手工编码解码。
- **目标**：
  - 将 `yi-agent-supervisors/src/query_client.rs` 整体迁入 `yi-agent-kanban-ipc/src/query_client.rs`（`kanban-ipc` 已有 `store::LocalStream`/`Deadline`、`plugin-wire`、`serde_json`，无新增依赖）。
  - 为了让 runner 精确区分“socket 无人监听（`NotFound` / `ConnectionRefused`）”与“其他连接错误”，在 `QueryError::Connect` 中保留 `io::ErrorKind`（或保留 `std::io::Error` / 辅助方法 `is_not_listening(&self) -> bool`），确保无损替换。
  - `yi-agent-supervisors/src/query_client.rs`（或 `lib.rs`）改为 `pub use yi_agent_kanban_ipc::query_client;` 薄重导出，**零改动** `app-server` 和 TUI 的全部既有调用点。
  - `yi-agent-kanban-runner/src/cli.rs` 的 `query_live_daemon` 改调 `yi_agent_kanban_ipc::query_client::query(socket, method, params, Duration::from_secs(10))`，将 `is_not_listening()` 映射为 `None`，其余 `Err` 映射为 `Some(Err(...))`，`Ok(v)` 映射为 `Some(Ok(v))`，同时修复原阻塞 connect 无超时的隐患。删除重复的 `decode_query_reply` 及其冗余手工帧处理。

---

### 3.3 清理 `quota.rs` 死配置与过时依赖注释

1. 在 `yi-agent-kanban-runner/src/quota.rs` 中：
   - **删除**：`SharedQuotaConfig` 结构体、`QuotaDomain::config_path`、`QuotaDomain::read_config`、`QuotaDomain::write_config` 以及只测试这些方法的单元测试。
   - **保留**：`QuotaDomain::{resolve, leases_dir, activity_dir}`、`ActivityClaim`、`LocalActivity`、`MachineActivity`、`observe_machine` 及对应全部测试。
   - 更新文件头注释，删除关于 `quota.json` 和“插件对主程序保持零依赖”的过时描述。
2. 更新 `yi-agent-kanban-runner/Cargo.toml`、`yi-agent-kanban-ipc/Cargo.toml` 中的过时注释，真实反映依赖 DAG。
3. 清理 `yi-agent-kanban-ipc/Cargo.toml` 中因删除 `status_io.rs` 后可能不再使用的直接依赖（若 `libc` 在 `server.rs` 的 `#[cfg(test)]` 仍有 `fcntl` 回归测试，则移至 `[dev-dependencies]` 或保留在 `[target.'cfg(unix)'.dev-dependencies]`，以 `cargo clippy` / `cargo check` 实测为准）。

---

## 4. 平台兼容性与风险控制

- **macOS**：
  - `LocalStream::connect_with_deadline` 之后必须保持 `set_nonblocking(false)`；`server.rs` 的 `O_NONBLOCK` 回归测试与 `EINVAL` 忽略逻辑保持原样。
  - `/var` vs `/private/var` 的 `canonical_or_self` 规则由 `store::scope` 唯一提供。
- **Linux**：
  - `sun_path` 上限继续统一取 `103`（`#[cfg(unix)]`）。
- **Windows**：
  - `yi-agent-paths::flock` 使用 Rust 1.89 std `File::lock`/`try_lock`/`lock_shared`（底层 `LockFileEx`），无需 `windows-sys` 或 `libc`。
  - 103 字节 socket 路径检查继续仅在 `#[cfg(unix)]` 生效；Windows 经 `store::ipc::transport` 映射为 Named Pipe。
- **MSRV（Rust 1.89）**：
  - `yi-agent-paths::flock` 依赖 Rust 1.89 稳定的 `File` 锁 API，验证阶段必须通过 `just ci`（含 `msrv-check`）确认 1.89 工具链实编通过。

---

## 5. 验收标准

1. **依赖约束**：
   - `yi-agent-paths/Cargo.toml` `[dependencies]` 仍为空（零第三方依赖）。
   - `yi-agent-plugin-wire/Cargo.toml` 仅依赖 `serde`、`serde_json`。
   - `desktop/src-tauri` 依赖树无新增 crate。
2. **死代码与副本已清除**：
   - `yi-agent-kanban-ipc/src/{wire.rs, client.rs, status_io.rs, status_io_windows.rs, daemon_socket.rs}` 不再存在。
   - `yi-agent-kanban-runner/src/{file_lock.rs, resident.rs}` 不再存在。
   - `yi-agent-kanban-runner/src/quota.rs` 中不再包含 `SharedQuotaConfig` / `max_starts_per_hour` / `read_config` / `write_config`。
   - 全仓文件锁统一复用 `yi_agent_paths::flock`；`plugin.query` 客户端与 plugin socket 回退规则统一收口到 `yi-agent-kanban-ipc`。
3. **测试与门禁全绿**：
   - `cd yi-agent-rs && cargo fmt --all` 无 diff。
   - `cd yi-agent-rs && just ci` 全绿（含 `fmt-check`、`lint`、`test`、`build`、`msrv-check`、`audit`）。
   - 同步更新 `docs/project-management/` 相关模块进度文档（如涉及 `yi-agent-paths` 新增 `flock` 模块）。
