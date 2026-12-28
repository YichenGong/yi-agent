# 后端会话激活去重与主事件循环阻塞卸载设计

- **日期**：2026-12-28
- **状态**：Proposed（待实施）
- **范围**：`yi-agent-rs/crates/yi-agent-runtime`（`bootstrap.rs`）、`yi-agent-rs/crates/yi-agent-app-server`（`server/assembly.rs`、`server/runtime_binding.rs`、`server/thread_index.rs`、`server/turn/start.rs`、`rpc/thread/lifecycle/resume.rs`、`rpc/thread/lifecycle/delete.rs`、`server/driver/tick.rs`、`rpc/thread/content/mod.rs`、`rpc/fs.rs`）
- **前置依赖**：依赖在途看板卡片 `2026-12-28-agent-rebuild-and-driver-ctx`（该卡已引入 `Agent::rebuild()` 与 `SessionAssembleContext`，移除了 6 个 `thread_local!`）。本设计直接基于 `SessionAssembleContext` 和 `Agent::rebuild()` 展开。
- **非目标**：不重写主事件循环的并发模型（不拆 `threads: HashMap` 为全局锁）；不改变外部 JSON-RPC 协议、工具权限或子代理行为语义。

---

## 1. 背景与根因

新建会话和冷开旧会话的后端延迟，以及应用偶发整体卡顿（点击无响应、审批延迟），主要来自两条根因：

1. **新建/恢复会话重复执行两遍 `build_tool_setup`（双倍重装配）**：
   - 第一遍：`production_factory_with_binding` → `bootstrap_agent_with_binding` → `build_tool_setup_owned`（扫描 skills、`AGENTS.md`、起新 OS 线程+新 Tokio Runtime 跑 `yi_agent_mcp::register_mcp_tools`、起新 OS 线程跑 `load_permission_checker_with_roots`）。
   - 第二遍：紧接着 `start_thread_core` / `resume` 调用 `attach_delegation` → `build_runtime_tooling` → **再次调用** `build_tool_setup_with_controller_and_image_dim`（再扫描 skills、再注册一遍 MCP、再加载一遍权限检查器），然后 `wrap_for_delegation` 直接丢弃第一遍建好的 `tools` 与 `permission_checker`。
   - 每次新建/冷开旧会话都白白浪费一整遍工具集 + MCP + 权限装配。
2. **主事件循环（单 task 串行 `select!`）直接执行重同步阻塞 I/O**：
   - `attach_delegation` → `attach_thread_root` → `bring_up_with` → `ensure_owned_runtime_with_binding`：同步探活/启动 daemon，内含 `PEER_START_TIMEOUT = 10s` 与 `std::thread::sleep(25ms)` 重试循环，直接卡死主循环。
   - `thread/delete`：`worktree_reclaim::decide` 和 `remove` 在主循环同步执行 5-6 个 `Command::new("git")` 子进程（含大仓库极慢的 `git status --porcelain`），无 `spawn_blocking`。
   - `thread/resume`：在主循环同步执行 `load_for_activation`（读全量 items + 反序列化整份 `messages_json`）。
   - `thread/list` 与 `fs/listDir`：在主循环同步 `read_dir` + 全读 `.meta.json`（且 `thread/list` 未走 `meta_cache`）。
   - `driver_tick`（每 3s 触发）：在主循环同步读常驻登记、加载插件清单、执行同步 socket `query(..., 3s timeout)`。

---

## 2. 目标与架构设计

### 2.1 消除 `build_tool_setup` 双重装配

**涉及文件**：
- `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/runtime_binding.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`

**核心设计**：
1. 在 `yi-agent-runtime/src/bootstrap.rs` 为 `bootstrap_agent_inner` 增加受控选项（例如 `BootstrapOptions { skip_tool_setup: bool }` 或新增公开函数 `bootstrap_agent_with_binding_deferred_tools(cfg, mode, binding) -> Result<AgentBootstrap>`）：
   - 当 `skip_tool_setup == true` 时：
     - **跳过** `build_tool_setup_owned`（不扫描工具/不启动 MCP 临时线程）与 `load_permission_checker_with_roots`，改用空 `Arc::new(ToolRegistry::new())` 和占位 `ProcessManager`（仍正常装配 `Provider`、system prompt、`SkillsCatalogHandle`、`LiveSettingsSource`、`AgentConfig`）。
     - 在 `AgentBootstrap`（或单独返回）中保留 `skills_catalog` / `provider` / `config`，保证后续 `wrap_for_delegation` 用 `Agent::rebuild()` 替换 `tools`、`permission_checker`、`process_manager` 后与原先产物**逐字段等价**。
2. 在 `app-server` 的 `SessionAssembleContext`（由前置卡引入）增加字段 `pub(crate) defer_tool_setup: bool`（默认 `false`）：
   - 仅当调用方确认紧接着会调用 `attach_delegation`（即生产路径的 `start_thread_core` 与 `resume`）且 `runtimes` 可用时，将 `defer_tool_setup = true` 传入装配上下文。
   - **安全回退不变量**：如果 `attach_delegation` 因异常（例如 daemon 启动失败）未能执行 `wrap_for_delegation`，必须立即补跑一次 `build_tool_setup_owned` 并挂到 `Agent`（或走回退分支），确保任何情况下都不会出现空工具集的 `Agent` 对外服务。
   - 同样，对于测试中注入的自定义 mock `AgentFactory`（不走 `production_factory_with_binding`），`defer_tool_setup` 自动无副作用。

### 2.2 卸载 `attach_delegation` 与 `load_for_activation` 到 `spawn_blocking`

**涉及文件**：
- `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`

**核心设计**：
1. **`attach_delegation` 异步化（`attach_delegation_async`）**：
   - 将 `attach_delegation` 中两段重同步阻塞操作：
     - `attach_thread_root` → `bring_up_with`（daemon 探活/拉起，可能 sleep 达 10s）
     - `build_runtime_tooling`（skills + MCP + 权限装配）
     封装进 `tokio::task::spawn_blocking(...)` 执行。
   - 主循环只在 `spawn_blocking` 返回后，在短暂的内存操作中执行 `wrap_for_delegation` 与 `threads`/`thread_roots` 登记（零 I/O）。
   - 注意所有跨 `spawn_blocking` 边界的参数（`Arc<ProjectRuntimeManager>`、`RuntimeConfig`、`extra_roots`、`thread_id`、`yolo`、`theme`、`lead_inbox`、`peer_inbox` 等）均已是 `Send + 'static` 或可轻量 clone。
2. **`thread/resume` 的 `load_for_activation` 卸载**：
   - `resume.rs:128` 将 `let store_clone = Arc::clone(&thread_store); let tid = thread_id.clone(); tokio::task::spawn_blocking(move || store_clone.load_for_activation(&tid)).await` 移出主循环，避免长会话全量反序列化 `messages_json` 阻塞其他 RPC。

### 2.3 卸载 `thread/delete` 的 `git` 子进程到 `spawn_blocking`（带超时）

**涉及文件**：
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/worktree_reclaim.rs`

**核心设计**：
1. `delete.rs:340-350`：`read_meta` + `worktree_reclaim::decide(...)` 移入 `tokio::task::spawn_blocking`。
2. `delete.rs:485`：`worktree_reclaim::remove(...)` 移入 `tokio::task::spawn_blocking`。
3. 在 `worktree_reclaim.rs` 中为 git 子进程辅助函数增加合理的超时上限（例如单个 git 命令默认 10s 超时，超时视为未知/保守保留 `Keep` 而不无限挂起进程），避免慢盘或损坏 git 仓库永久卡死 blocking 线程。

### 2.4 卸载 `thread/list`、`fs/listDir` 与 `driver_tick` 的主循环同步 I/O

**涉及文件**：
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs`

**核心设计**：
1. **`thread/list`（`rpc/thread/content/mod.rs:196-213`）**：
   - 改走已有的 `global_meta_cache().list_dir(&workdir)`（复用 `thread/listAll` 同款 mtime 缓存）并在 `tokio::task::spawn_blocking` 内执行，彻底消除主循环同步 `read_dir` + 全量 JSON 解析。
2. **`fs/listDir`（`rpc/fs.rs:104-135`）**：
   - 将 `list_dir_entries` 移入 `tokio::task::spawn_blocking`，避免大目录枚举阻塞主循环。
3. **`driver_tick`（`server/driver/tick.rs`）**：
   - 将只读探测阶段——`resident::list(resident_dir)`、`driver_plugins(project)`、`query_client::query(socket, "driver/next", params, DEFAULT_TIMEOUT)`——收集成纯数据 `Vec<DriverPollResult>` 在 `tokio::task::spawn_blocking` 中执行。
   - 仅在拿到 `DriverPollResult` 后回到主循环对 `&mut threads` 执行 `ServeLauncher` 动作（真正需要变更会话状态时才触碰主循环）。
   - 同时增加防重入守卫（`driver_tick_in_flight: bool`）：若上一拍的后台 `spawn_blocking` 尚未返回，本拍 3s tick 直接跳过，避免慢 daemon 导致 blocking 线程堆积。

---

## 3. 边界条件与不变量

1. **工具集完整性不变量**：开启 `defer_tool_setup` 后，无论 `attach_delegation` 成功还是失败，最终注册进 `threads` 的 `Agent` 必须拥有完整的内置工具 + MCP 工具 + 权限检查器，绝不允许空 `ToolRegistry` 泄漏到会话运行期。
2. **主循环借用安全**：`spawn_blocking` 期间不持有 `&mut threads` 引用；在 `resume` / `delete` 中跨越 `.await` 后必须重新检查 `threads` 中对应 `thread_id` 状态（与既有 `pending_activation` 机制兼容，防止并发 `resume`/`delete` 竞态）。
3. **测试可控性**：所有新增 `spawn_blocking` 路径在单线程/多线程 Tokio 测试 runtime 下均可正常完成，不引入 `block_on` 嵌套 panic。

---

## 4. 验收与测试策略

运行 `just test-crate yi-agent-runtime`、`just test-crate yi-agent-app-server` 与 `just ci-fast`：

1. **双重装配消除测试**（`yi-agent-runtime` & `yi-agent-app-server`）：
   - 单元测试断言 `bootstrap_agent_with_binding_deferred_tools` 不调用工具/MCP 装配，返回空 `ToolRegistry` 但保留完整 `Provider`/`SkillsCatalogHandle`/`AgentConfig`。
   - 集成测试验证 `start_thread_core` / `resume` 走 `defer_tool_setup = true` 时，最终 `Agent` 具备全部内置工具、委派工具与权限检查器，且工具装配计数器仅递增 **1 次**（而非 2 次）；同时验证当 `attach_delegation` 失败时回退路径仍补齐完整工具集。
2. **`thread/list` 缓存与异步测试**：
   - 验证 `thread/list` 返回顺序、字段与既有实现完全一致，且复用 `global_meta_cache`。
3. **`worktree_reclaim` 与 `thread/delete` 测试**：
   - 验证 `delete_thread_core` 在 `spawn_blocking` 卸载后，正常删除、需确认（`NeedsConfirmation`）、`force: true` 语义均保持不变。
4. **`driver_tick` 防重入与异步探测测试**：
   - 验证 `driver_tick` 在阻塞 query 期间不阻塞并行 RPC（例如同时发 `ping` / `config/read` 能在 query 超时前立即返回），且 `in_flight` 守卫能跳过重叠 tick。
