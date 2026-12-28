# 第二批 Overdesign 清理（子课题 A：看板与插件去重瘦身）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在保留 `yi-agent-supervisors` 通用多插件托管模型和 `calendar.rs` 并发时段功能的前提下，退役 `kanban-ipc` 旧业务通信协议，收敛五处历史副本（文件锁、`resident`、`daemon_socket`、`plugin_socket`、`plugin.query` 客户端），并清理 `quota.rs` 零调用死配置。

**Architecture:** 严格遵守三条硬约束：`yi-agent-paths` 零第三方依赖、`yi-agent-plugin-wire` 仅 `serde`/`serde_json`、`yi-agent-store` 不反向依赖 `app-server`/`kanban-ipc`。按依赖树自底向上分 6 个独立可验证任务推进：`paths::flock` -> `store::resident` & `quota.rs` -> `store::scope` 替代 `daemon_socket` -> 退役 `kanban-ipc` 旧业务协议 -> `plugin_socket` & `query_client` 收口到 `kanban-ipc` 并由 `supervisors`/`runner` 复用 -> 全量门禁与项目文档收尾。

**Tech Stack:** Rust workspace (`yi-agent-rs/`, MSRV 1.89), `just`, `cargo nextest`, `cargo fmt`, `cargo clippy`.

**Spec:** `docs/superpowers/specs/2026-12-28-batch2-kanban-plugin-dedup-design.md`

---

### Task 1: 统一文件锁到零依赖 `yi-agent-paths::flock`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-paths/src/flock.rs`
- Modify: `yi-agent-rs/crates/yi-agent-paths/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/flock.rs`
- Delete: `yi-agent-rs/crates/yi-agent-kanban-runner/src/file_lock.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/{persist.rs, quota.rs, merge_lock.rs, lease.rs, operations.rs, single_instance.rs, service/tests.rs}`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/switch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`

- [ ] **Step 1: 在 `yi-agent-paths` 新增零依赖 `flock` 模块**
  - 先通读 `yi-agent-store/src/flock.rs` 与 `yi-agent-kanban-runner/src/file_lock.rs`，确认所有不变量与测试。
  - 创建 `yi-agent-rs/crates/yi-agent-paths/src/flock.rs`（仅使用 `std`，不得向 `yi-agent-paths/Cargo.toml` 添加任何依赖）：
    - `pub struct FileLock { _file: File, path: PathBuf }` + `pub fn path(&self) -> &Path`
    - `pub enum TryLockOutcome { Acquired(FileLock), Contended }`
    - `pub fn lock_blocking(path: &Path) -> io::Result<FileLock>`
    - `pub fn try_lock(path: &Path) -> io::Result<TryLockOutcome>`
    - `pub fn try_lock_within(path: &Path, budget: Duration, poll_interval: Duration) -> io::Result<TryLockOutcome>`（零 budget 至少尝试一次）
    - `pub fn acquire_shared(path: &Path) -> io::Result<FileLock>`
    - `pub fn is_exclusive_held(path: &Path) -> io::Result<bool>`（缺失文件返回 `Ok(false)`，不创建文件）
    - `pub fn probe_contended(path: &Path) -> io::Result<bool>`（缺失文件返回 `Err(ErrorKind::NotFound)`，不创建文件）
    - 保持四条硬不变量：自动建父目录、`create(true).read(true).write(true).truncate(false)`、EINTR 重试、Drop 关闭释放、永不 unlink。
  - 迁移 `file_lock.rs` 与 `store/src/flock.rs` 中的全部锁行为单元测试到 `yi-agent-paths/src/flock.rs`。
  - 在 `yi-agent-rs/crates/yi-agent-paths/src/lib.rs` 中导出 `pub mod flock;`。

- [ ] **Step 2: 收口 `store`、`kanban-runner`、`kanban-core`、`app-server` 的四处锁实现**
  - `yi-agent-store/src/flock.rs`：保留 `app_server_lock_path`/`tui_kanban_lease_path`/`tui_kanban_host_lock_path`/`session_driver_lock_path` 路径 helper；`FileLock` 改为 `pub use yi_agent_paths::flock::FileLock;`，`try_acquire_exclusive`/`acquire_shared`/`is_exclusive_held` 薄委托 `yi_agent_paths::flock`，确保 `store` 对外 API 零破坏。
  - 删除 `yi-agent-kanban-runner/src/file_lock.rs` 及 `lib.rs` 中 `mod file_lock;`；将 runner 内所有 `crate::file_lock::*` 引用替换为 `yi_agent_paths::flock::*`。
  - `yi-agent-kanban-core/src/switch.rs`：删除局部 `acquire_cross_process_lock`，改调 `yi_agent_paths::flock::lock_blocking`。
  - `yi-agent-app-server/src/settings_store.rs`：删除局部 `acquire_cross_process_lock`，改调 `yi_agent_paths::flock::lock_blocking`。

- [ ] **Step 3: 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-paths && just test-crate yi-agent-store && just test-crate yi-agent-kanban-core && just test-crate yi-agent-kanban-runner && just test-crate yi-agent-app-server`
  - Expected: 全部测试通过；检查 `yi-agent-rs/crates/yi-agent-paths/Cargo.toml` 仍无第三方依赖。

- [ ] **Step 4: 提交 Task 1**
  - Run: `git add -A && git commit -m "refactor(paths): consolidate file locks into zero-dep yi-agent-paths::flock"`

---

### Task 2: 收口 `resident` 注册表到 `yi-agent-store` 并清理 `quota.rs` 死配置

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml`
- Delete: `yi-agent-rs/crates/yi-agent-kanban-runner/src/resident.rs`
- Delete: `yi-agent-rs/crates/yi-agent-kanban-runner/tests/resident_parity.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/quota.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/**`（所有引用 `crate::resident` 的文件）

- [ ] **Step 1: 将 `yi-agent-store` 升为 `kanban-runner` 的 normal 依赖并移除 `resident.rs` 副本**
  - 编辑 `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml`：把 `yi-agent-store = { workspace = true }` 从 `[dev-dependencies]` 移到 `[dependencies]`，并删除声称“插件运行时不依赖 store”的过时注释。
  - 用 `grep` 找出 `yi-agent-kanban-runner` 内所有 `resident::` / `crate::resident` 调用点，全部改为 `yi_agent_store::resident`。
  - 删除 `yi-agent-rs/crates/yi-agent-kanban-runner/src/resident.rs`、`tests/resident_parity.rs` 与 `lib.rs` 中 `pub mod resident;`。

- [ ] **Step 2: 清理 `quota.rs` 中的 `quota.json` 死配置**
  - 在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/quota.rs` 中：
    - 删除 `SharedQuotaConfig`、`QuotaDomain::config_path`、`QuotaDomain::read_config`、`QuotaDomain::write_config` 及仅测这些方法的单测。
    - 完整保留 `QuotaDomain::{resolve, leases_dir, activity_dir}`、`ActivityClaim`、`LocalActivity`、`MachineActivity`、`observe_machine` 及其单测。
    - 清理文件顶部过时的“零依赖”与 `quota.json` 注释。
  - 核查未触碰 `yi-agent-kanban-core/src/calendar.rs`。

- [ ] **Step 3: 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-runner`
  - Expected: 全部测试通过，无 dead_code 或未用导入告警。

- [ ] **Step 4: 提交 Task 2**
  - Run: `git add -A && git commit -m "refactor(kanban-runner): reuse store::resident and prune dead quota config"`

---

### Task 3: 用 `yi-agent-store::scope` / `ipc::client` 替代 `kanban-ipc/src/daemon_socket.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/scope.rs`（或 `src/ipc/client.rs`）
- Delete: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/daemon_socket.rs`
- Delete: `yi-agent-rs/crates/yi-agent-kanban-ipc/tests/daemon_socket_contract.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/socket.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/client.rs`（若本 Task 先于 Task 4，或同步改用 store）
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`
- Modify: `yi-agent-rs/crates/yi-agent/tests/kanban_daemon_liveness.rs`

- [ ] **Step 1: 在 `yi-agent-store` 补齐 `daemon_socket_with_home` 公开入口（含 Unix 103 字节校验）**
  - 检查 `yi-agent-store/src/scope.rs` 与 `src/ipc/client.rs:74-87`：若 `scope::daemon_socket` 不含 103 字节校验，提供一个公开函数 `yi_agent_store::ipc::client::socket_path_with_home(runtime_dir: &Path, instance_home: &Path) -> Result<PathBuf, IpcError>`（`#[cfg(unix)]` 检查 `MAX_SOCKET_PATH_BYTES`），使需要显式注入 `home` 的测试（如 `kanban_daemon_liveness.rs`）可直接调用。

- [ ] **Step 2: 删除 `kanban-ipc/src/daemon_socket.rs` 与重复契约测试并切换调用方**
  - 删除 `yi-agent-kanban-ipc/src/daemon_socket.rs`、`tests/daemon_socket_contract.rs`、`lib.rs` 的 `pub mod daemon_socket;` 以及 `socket.rs:73` 零调用的 `daemon_socket_for` 兼容壳。
  - 将 `kanban-runner/src/cli.rs:1870`（`client::socket_path(&args.runtime_dir)`）和 `yi-agent/tests/kanban_daemon_liveness.rs:42`（`daemon_socket_with_home`）切换为 `yi_agent_store::ipc::client::socket_path_for` / `socket_path_with_home`。
  - `grep` 检查 `yi-agent-store/examples/daemon_socket_contract_probe.rs` 与 `plugin_environment_worker` 的引用方：若仅被已删测试引用则一并清理，若仍被其他测试引用则保留并修正过时注释。

- [ ] **Step 3: 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-store && just test-crate yi-agent-kanban-ipc && just test-crate yi-agent-kanban-runner && just test-crate yi-agent`
  - Expected: 全部测试通过（含 `yi-agent-store` 的 `daemon_socket_contract` 测试）。

- [ ] **Step 4: 提交 Task 3**
  - Run: `git add -A && git commit -m "refactor(kanban-ipc): deduplicate daemon socket path resolution into store"`

---

### Task 4: 退役 `kanban-ipc` 旧业务协议，探活改用 `yi_agent_store::ipc::send_status_until`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/wire.rs`
- Delete: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/client.rs`
- Delete: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/status_io.rs`
- Delete: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/status_io_windows.rs`
- Delete: `yi-agent-rs/crates/yi-agent-kanban-ipc/tests/status_budget.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/client.rs`
- Modify: `yi-agent-rs/crates/yi-agent/tests/support/kanban_daemon.rs`

- [ ] **Step 1: 删除 `kanban-ipc` 旧协议模块并收窄 `server::respond_line`**
  - 删除 `wire.rs`、`client.rs`、`status_io.rs`、`status_io_windows.rs`、`tests/status_budget.rs`。
  - 更新 `yi-agent-kanban-ipc/src/lib.rs` 移除 `client`/`wire`/`status_io` 模块声明。
  - 在 `yi-agent-kanban-ipc/src/server.rs` 中将 `pub fn respond_line` 收窄为 `#[cfg(test)] fn respond_line`（或私有 `fn`）。
  - 检查 `yi-agent-kanban-ipc/Cargo.toml`：`libc` 若仅在 `server.rs` 的 `#[cfg(test)]` 使用，移到 `[target.'cfg(unix)'.dev-dependencies]`。

- [ ] **Step 2: 精简 `kanban-runner/src/client.rs` 并切换探活到 `store::ipc::send_status_until`**
  - 删除 `CreatedSession`、`BoardDaemon::create_session`、`BoardDaemon::task_state`。
  - `BoardDaemon::probe(&self)` 改调 `yi_agent_store::ipc::send_status_until(&self.socket, &yi_agent_store::deadline::Deadline::after(Duration::from_secs(2)))`。
  - 核对 `send_status_until` 对业务错误 `IpcResponse::Error` 的返回值：确保业务错误在 `probe()` 中仍判定为宿主存活（`Ok(())`），传输错误/超时/坏帧返回 `Err`，迁移并保留 `runner/src/client.rs` 两条单测（业务错误算活 + 缺 socket 保留错误）。
  - 同步更新 `yi-agent/tests/support/kanban_daemon.rs` 中对 `kanban_ipc::wire` 的引用，改为 `yi_agent_store::ipc` 对应类型与 `PROTOCOL_VERSION`。

- [ ] **Step 3: 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-ipc && just test-crate yi-agent-kanban-runner && just test-crate yi-agent`
  - Expected: 全部测试通过，含 `kanban_daemon_liveness` 与 `business_status_probe`。

- [ ] **Step 4: 提交 Task 4**
  - Run: `git add -A && git commit -m "refactor(kanban-ipc): retire legacy business wire protocol in favor of store ipc"`

---

### Task 5: 收口 Plugin socket 回退规则与 `plugin.query` 客户端到 `yi-agent-kanban-ipc`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/query_client.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/query_client.rs`（改为薄重导出或直接在 `lib.rs` 重导出并删除重复实现）
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/manifest.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`

- [ ] **Step 1: 将 `query_client` 移入 `yi-agent-kanban-ipc` 并增加 `is_not_listening()` 辅助判断**
  - 把 `yi-agent-supervisors/src/query_client.rs`（连同其单元测试）整体迁入 `yi-agent-kanban-ipc/src/query_client.rs`，在 `kanban-ipc/src/lib.rs` 导出 `pub mod query_client;`。
  - 在 `QueryError` 中为 `Connect` 保留可判定 `NotFound` / `ConnectionRefused` 的信息（例如保留 `kind: io::ErrorKind` 字段或提供 `pub fn is_not_listening(&self) -> bool`），不破坏现有 `Display` 与匹配方。

- [ ] **Step 2: `yi-agent-supervisors` 依赖 `yi-agent-kanban-ipc` 并消除两处副本**
  - 在 `yi-agent-supervisors/Cargo.toml` 添加 `yi-agent-kanban-ipc = { path = "../yi-agent-kanban-ipc" }`。
  - `yi-agent-supervisors/src/lib.rs` / `query_client.rs` 改为 `pub use yi_agent_kanban_ipc::query_client;`（确保 `app-server` 与 TUI 所有 `yi_agent_supervisors::query_client::*` 路径零改动）。
  - `yi-agent-supervisors/src/manifest.rs`：删除重复的 `resolve_plugin_socket` / `resolve_plugin_socket_for_platform` 实现，改调 `yi_agent_kanban_ipc::socket::plugin_socket_for`，并把 `SocketPathError` 转换为 `SocketPathTooLong`（保持 `manifest.rs` 公开类型兼容与 `yi-agent/src/tui/kanban_client.rs:316` 零破坏）。

- [ ] **Step 3: `kanban-runner/src/cli.rs` 复用统一 `query_client`**
  - 将 `cli.rs:1363-1432` 的 `query_live_daemon` 改为调用 `yi_agent_kanban_ipc::query_client::query(&socket, method, params, Duration::from_secs(10))`：
    - `Ok(value)` -> `Some(Ok(value))`
    - `Err(err) if err.is_not_listening()` -> `None`
    - `Err(err)` -> `Some(Err(err.to_string()))`
  - 删除重复的 `decode_query_reply` 及其冗余手写测试，保留/适配 `query_live_daemon` 端到端测试。

- [ ] **Step 4: 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-ipc && just test-crate yi-agent-supervisors && just test-crate yi-agent-kanban-runner && just test-crate yi-agent-app-server && just test-crate yi-agent`
  - Expected: 5 个 crate 测试全部通过。

- [ ] **Step 5: 提交 Task 5**
  - Run: `git add -A && git commit -m "refactor(kanban-ipc): unify plugin socket fallback and plugin.query client"`

---

### Task 6: 依赖纪律复核、进度文档更新与完整 CI 验收

**Files:**
- Modify: `docs/project-management/yi-agent-paths.md`（若记录模块清单，补充 `flock` 模块条目）
- Modify: `docs/project-management/README.md`（若计数变化）

- [ ] **Step 1: 核对硬约束与依赖树**
  - 确认 `yi-agent-rs/crates/yi-agent-paths/Cargo.toml` 的 `[dependencies]` 仍为空。
  - 确认 `yi-agent-rs/crates/yi-agent-plugin-wire/Cargo.toml` 仅依赖 `serde`/`serde_json`。
  - 确认 `git diff -- desktop/src-tauri/Cargo.toml` 为空。
  - 检查 `docs/project-management/yi-agent-paths.md` 是否需要补充 `flock` 模块记录，如有则同步更新。

- [ ] **Step 2: 格式化与完整 CI 验收**
  - Run: `cd yi-agent-rs && cargo fmt --all && just ci`
  - Expected: `fmt-check`、`lint`、`test`、`build`、`bindings-diff-check`、`fast-checks`、`dep-gates`（含 `msrv-check`）全部绿灯。

- [ ] **Step 3: 如有文档或格式修正，提交收尾 commit**
  - Run: `git status -sb`（若有改动：`git add -A && git commit -m "docs(pm): record yi-agent-paths flock module"`）
