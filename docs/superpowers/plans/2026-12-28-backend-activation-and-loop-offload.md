# 后端会话激活去重与主事件循环阻塞卸载实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 消除新建/恢复会话时 `build_tool_setup` 的双重重装配，并将 `attach_delegation`、`load_for_activation`、`thread/delete` 的 git 子进程、`thread/list`、`fs/listDir` 与 `driver_tick` 的同步阻塞探测移出主事件循环。

**Architecture:** 先在 `yi-agent-runtime/src/bootstrap.rs` 提供跳过首次工具/MCP 装配的受控入口，再在 `app-server` 的 `SessionAssembleContext`（由前置卡 `agent-rebuild-and-driver-ctx` 引入）挂载 `defer_tool_setup: bool` 与失败回退保护；随后将主循环内 5 处重同步 I/O 封装进 `tokio::task::spawn_blocking`，并为 `worktree_reclaim` 增加命令超时、为 `driver_tick` 增加非重入守卫。

**Tech Stack:** Rust, Tokio (`spawn_blocking`), `yi-agent-runtime`, `yi-agent-app-server`, `just` / `cargo nextest`.

**Spec:** `docs/superpowers/specs/2026-12-28-backend-activation-and-loop-offload-design.md`

---

## Global Constraints

- 本卡依赖 `2026-12-28-agent-rebuild-and-driver-ctx` 合并进 `main` 后再执行，直接基于其 `Agent::rebuild()` 与 `SessionAssembleContext`。
- 所有工作在独立 git worktree 中进行，严禁在 `main` 上直接修改。
- 安全不变量：无论 `attach_delegation` 成功或失败，最终进入 `threads` 的 `Agent` 绝不允许携带空 `ToolRegistry`。
- `spawn_blocking` 期间不持有 `&mut threads`，跨 `.await` 后必须遵守既有 `pending_activation` 与并发状态检查。
- 提交前跑 `cargo fmt --all`、`just test-crate yi-agent-runtime`、`just test-crate yi-agent-app-server`、`just ci-fast`。

---

## Task 1: `yi-agent-runtime` 支持延迟工具装配（消除双重 `build_tool_setup`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`

- [x] **Step 1: 写失败单测验证 `bootstrap_agent_with_binding_deferred_tools`**
  在 `bootstrap.rs` 的测试模块新增测试 `deferred_tools_bootstrap_skips_tool_setup_and_keeps_provider_and_catalog`：
  - 调用 `bootstrap_agent_with_binding_deferred_tools(&cfg, PermissionMode::Default, binding)`；
  - 断言返回的 `Agent` 工具数为 0（未运行内置/MCP 注册），但 `config`、`skills_catalog`、`live_settings` 与常规 `bootstrap_agent_with_binding` 一致。

- [x] **Step 2: 实现 `BootstrapOptions` 与 `bootstrap_agent_with_binding_deferred_tools`**
  在 `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`：
  1. 在 `bootstrap_agent_inner` 增加参数 `defer_tool_setup: bool`（现有 `bootstrap_agent` / `bootstrap_agent_with_binding` 传 `false`，保持签名 100% 向后兼容）。
  2. 新增公开函数：
     ```rust
     pub fn bootstrap_agent_with_binding_deferred_tools(
         cfg: &RuntimeConfig,
         mode: PermissionMode,
         binding: crate::live_settings::binding::RuntimeSettingsBinding,
     ) -> Result<AgentBootstrap> {
         bootstrap_agent_inner(cfg, mode, Some(binding), true)
     }
     ```
  3. 当 `defer_tool_setup == true` 时：跳过 `build_tool_setup_owned` 与 `load_permission_checker_with_roots`，以 `Arc::new(ToolRegistry::new())` 和空的 `Arc::new(ProcessManager::new())` 构造初始 `Agent`，其余 `Provider` / `SkillsCatalogHandle` / `LivePromptComposer` / `AgentConfig` / `live_settings` 装配与原路径完全一致。

- [x] **Step 3: 运行 `yi-agent-runtime` 单测验证通过**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(bootstrap)'`
  Expected: PASS。

- [x] **Step 4: Commit Task 1**
  ```bash
  git add yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs
  git commit -m "perf(runtime): add deferred tool setup bootstrap option to avoid double assembly"
  ```

---

## Task 2: `app-server` 接入 `defer_tool_setup` 与 `attach_delegation_async`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/runtime_binding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`

- [x] **Step 1: 写测试验证只装配一次工具集 + 委派失败时回退补齐工具**
  在 `server/assembly.rs` 或 `server/thread_index.rs` 测试模块新增：
  - 验证生产路径 `defer_tool_setup = true` 下 `start_thread_core` / `resume` 装配的最终 `Agent` 含完整内置工具、委派工具与 `permission_checker`。
  - 验证当 `attach_delegation_async` 返回失败且原先 `defer_tool_setup = true` 时，回退 helper `ensure_fallback_tools_attached` 会补跑一次 `build_tool_setup_owned` 并通过 `agent.rebuild().tools(...).permission(...)` 补齐，工具集非空。

- [x] **Step 2: 扩展 `SessionAssembleContext` 并改造 `production_factory_with_binding`**
  1. 在 `SessionAssembleContext` 新增 `pub(crate) defer_tool_setup: bool`（`Default` 为 `false`）。
  2. 在 `production_factory_with_binding` 中：若 `ctx.defer_tool_setup` 为 `true`，调用 `bootstrap_agent_with_binding_deferred_tools`，否则调用原 `bootstrap_agent_with_binding`。
  3. 新增 `ensure_fallback_tools_attached(agent, cfg, yolo, live_settings) -> Result<Agent, String>`，供 `attach_delegation_async` 失败时兜底。

- [x] **Step 3: 异步化 `attach_delegation` 与 `load_for_activation`**
  1. 在 `server/thread_index.rs` 将 `attach_delegation` 重构为 `pub(crate) async fn attach_delegation_async(...)`：
     - 将 `attach_thread_root`（含 `bring_up_with` / daemon 启动等待）与 `build_runtime_tooling` 放入 `tokio::task::spawn_blocking(...)` 执行。
     - 返回后在主循环短暂内存操作中调用 `wrap_for_delegation`（使用前置卡的 `agent.rebuild()`）并登记 `thread_roots`。
  2. 在 `server/turn/start.rs` 与 `rpc/thread/lifecycle/resume.rs`：
     - 生产路径设 `assemble_ctx.defer_tool_setup = runtimes.is_some()`，调用 `attach_delegation_async(...).await`；若失败且 `defer_tool_setup` 为真，走 `spawn_blocking` 执行 `ensure_fallback_tools_attached` 兜底。
     - 在 `resume.rs:128` 将 `thread_store.load_for_activation(&thread_id)` 移入 `tokio::task::spawn_blocking`。

- [x] **Step 4: 运行相关测试验证通过**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(assembly) | test(resume) | test(thread_start)'`
  Expected: PASS。

- [x] **Step 5: Commit Task 2**
  ```bash
  git add yi-agent-rs/crates/yi-agent-app-server/src/
  git commit -m "perf(app-server): deduplicate tool setup and offload attach_delegation and resume load"
  ```

---

## Task 3: 卸载 `thread/delete` git 子进程 + 增加命令超时

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/worktree_reclaim.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`

- [x] **Step 1: 为 `worktree_reclaim.rs` 的 git 子进程增加超时上限**
  1. 新增 `const GIT_CMD_TIMEOUT: Duration = Duration::from_secs(10);` 与辅助 `run_git_with_timeout(cmd: &mut Command, timeout: Duration) -> Option<Output>`（使用 `spawn()` + 轮询 `try_wait()` 或子线程 wait，超时则 `kill()` + `wait()` 并返回 `None`）。
  2. 将 `git_ok`、`git_status_ok`、`worktree_list_contains`、`remove` 切换至 `run_git_with_timeout`。
  3. 补充单测验证超时分支返回 `None` / 保守 `Keep` 而不阻塞挂死。

- [x] **Step 2: 将 `delete.rs` 的 `decide` 与 `remove` 移入 `spawn_blocking`**
  1. `delete.rs:340-350`：`let store = Arc::clone(&thread_store); let tid = thread_id.to_string(); tokio::task::spawn_blocking(move || { ... read_meta + worktree_reclaim::decide ... }).await`。
  2. `delete.rs:485`：`worktree_reclaim::remove(...)` 移入 `tokio::task::spawn_blocking`。

- [x] **Step 3: 运行 `worktree_reclaim` 与 `delete` 测试**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(worktree_reclaim) | test(delete)'`
  Expected: PASS。

- [x] **Step 4: Commit Task 3**
  ```bash
  git add yi-agent-rs/crates/yi-agent-app-server/src/server/worktree_reclaim.rs yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs
  git commit -m "perf(app-server): offload git worktree reclaim to spawn_blocking with timeout"
  ```

---

## Task 4: 卸载 `thread/list`、`fs/listDir` 与 `driver_tick` 阻塞探测

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`

- [x] **Step 1: `thread/list` 接入 `global_meta_cache` + `spawn_blocking`**
  在 `rpc/thread/content/mod.rs:196-213`：
  - 将 `store.list()` 改为 `tokio::task::spawn_blocking(move || crate::rpc::thread::content::meta_cache::global_meta_cache().list_dir(&workdir)).await`，保持排序口径（按 `last_input_at` / `updated_at` 降序）与原 `ThreadStore::list()` 完全一致。

- [x] **Step 2: `fs/listDir` 移入 `spawn_blocking`**
  在 `rpc/fs.rs:104-135`：
  - 将 `list_dir_entries(...)` 包装进 `tokio::task::spawn_blocking`。

- [x] **Step 3: `driver_tick` 探测阶段异步化 + 防重入守卫**
  1. 在 `server/driver/tick.rs` 将只读探测（`resident::list`、`driver_plugins`、`query_client::query`）封装为 `async fn poll_driver_projects(...) -> Vec<DriverPollResult>`，内部通过 `tokio::task::spawn_blocking` 执行，不借用 `&mut threads`（所需快照 `loaded_threads_snapshot`、`running_sessions`、`driven.alive` 在调用前采集为 owned 数据）。
  2. 在 `server/transport/mod.rs` 的主循环中维护 `driver_tick_in_flight: Arc<AtomicBool>`（或由 `JoinHandle` / `mpsc` 回传探测结果），若上一拍探测未完成则本拍 3s tick 直接跳过；收到结果后在主循环内执行 `ServeLauncher` 写操作。
  3. 新增单测验证防重入守卫跳过重叠 tick，且阻塞探测不阻塞主循环并发响应。

- [x] **Step 4: 全量校验与本地门禁**
  Run: `cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-runtime && just test-crate yi-agent-app-server && just ci-fast`
  Expected: 全绿，零告警。

- [x] **Step 5: Commit Task 4**
  ```bash
  git add yi-agent-rs/crates/yi-agent-app-server/src/
  git commit -m "perf(app-server): offload thread/list, fs/listDir, and driver_tick polling off main loop"
  ```
