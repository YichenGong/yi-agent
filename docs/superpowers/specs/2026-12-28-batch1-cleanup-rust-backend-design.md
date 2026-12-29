# 第一批 Overdesign 清理（Rust 后端：W2 / W3 / W4）设计规格

## 1. 背景与目标

基于全仓 Overdesign 调研，Rust 后端存在三类低风险、高确定性的“未接入抽象与死 API”：

1. **W2（`yi-agent-store` 死 IPC 命令）**：daemon 暴露了 6 个全仓零生产调用的 `IpcRequest` 变体及其独占响应、辅助类型和分发分支，持续增加协议面与维护成本。
2. **W3（`yi-agent-core/src/subagent/contract.rs` 死模块）**：181 行权限派生/契约模型从未接入生产执行链路，仅有 2 条模块自测。
3. **W4（`yi-agent-runtime` 零调用 pub API 与废弃参数）**：`models.rs`、`bootstrap.rs` 暴露了若干零生产调用的包装函数；`config.rs`（及 CLI）仍保留已无实际行为的 `compact_keep_turns` 废弃参数与告警。

本规格目标是在**不改变任何现役生产行为**的前提下，彻底清理这三处冗余，同时迁移受影响的合法核心测试，防止测试覆盖回退。

## 2. 非目标（Explicit Non-Goals）

- **不触碰** `yi-agent-kanban-ipc` 与 `yi-agent-kanban-runner` 中的插件侧镜像协议（`Command::CreateAutonomousSession`、`BoardDaemon::create_session` 等）：它们属于独立 crate，归入第二批看板架构清理，删除 store 侧命令不影响其编译。
- **不触碰** `yi-agent-core/src/subagent/task.rs` 中的同名独立活类型 `EffectiveBudget` 与 `ContractVersion`。
- **不删除** `yi-agent-runtime/src/models.rs` 中的 `load_overlay_models_for`（该符号在 `models.rs`、`migrate.rs`、`app-server` 有多处活跃生产调用）。
- **不删除** `yi-agent-runtime/src/bootstrap.rs` 中同文件内部调用的 `build_tool_setup_with_switch` 与 `load_permission_checker_with_switch`（仅收窄可见性为私有）。
- **不改动** `IpcRequest::{CreateSchedule, CancelThreadTasks, PreviewCancel, ConfirmCancel, CancelChild}`、`IpcResponse::{ScheduleCreated, TaskCancelled}`、`IpcErrorCode::ConfirmationRequired` 等现役协议成员。

---

## 3. 详细设计

### 3.1 W2：`yi-agent-store` 清理 6 个无生产调用 IPC 命令

#### 3.1.1 协议与分发清理

1. **`yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs`**：
   - 删除 6 个 `IpcRequest` 变体：
     - `ListSchedules`
     - `DeleteSchedule { schedule_id }`
     - `StartWorker { session_id, task_id }`
     - `CreateAutonomousSession { objective, workdir }`
     - `CancelTask { session_id, task_id, recursive }`
     - `ResolvePermission { request_id, decision }`
   - 删除 5 个仅服务上述命令的独占 `IpcResponse` 变体：
     - `Schedules { schedules: Vec<IpcSchedule> }`
     - `ScheduleDeleted`
     - `TaskStarted`
     - `AutonomousSessionCreated { session_id, root_task_id }`
     - `PermissionResolved`
   - 删除 2 个独占辅助类型及 impl：
     - `IpcSchedule`
     - `IpcPermissionDecision`（含 `From<IpcPermissionDecision>`）
2. **`yi-agent-rs/crates/yi-agent-store/src/ipc/mod.rs`**：
   - 从 re-export 移除 `IpcPermissionDecision` 与 `IpcSchedule`。
3. **`yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`**：
   - 删除上述 6 个 `IpcRequest` 的 `match` 分支（无专属私有 helper 需连带清理；`parse_id`、`error_response` 等均为共享 helper，保留）。

#### 3.1.2 `PROTOCOL_VERSION` 决策

- **保持 `PROTOCOL_VERSION = 4` 不变**，不改动 `yi-agent-rs/contracts/fixtures/ipc-protocol.json`。
- **理由**：本次删除的 6 个变体在全仓没有任何生产客户端发送，且 `IpcRequest` 为内部本机 IPC，现役客户端与 daemon 之间无兼容破坏。`the_host_speaks_the_version_the_shared_contract_declares` 与 `the_plugin_speaks_the_version_the_shared_contract_declares` 仅校验版本号一致，保持通过。

#### 3.1.3 连带死代码清理

删除 6 个 daemon 分支后，以下 3 个方法全仓调用数为 0，一并删除：
- `RuntimeRepository::delete_schedule`（`crates/yi-agent-store/src/repository/schedule.rs`）
- `RuntimeCoordinator::create_autonomous_session`（`crates/yi-agent-store/src/runtime/session.rs`）
- `RuntimeCoordinator::resolve_permission`（`crates/yi-agent-store/src/runtime/control.rs`；注意底层 `repository/permission.rs` 与 core supervisor 的同名方法仍被使用，勿删）

以下方法仍有内部调用，**必须保留**：
- `RuntimeRepository::schedules`（`runtime/maintenance.rs` 调用）
- `RuntimeCoordinator::start_worker`（`runtime/spawn.rs`、`runtime/control.rs`、`runtime/worker.rs`、`runtime/mod.rs` 调用）

#### 3.1.4 受影响测试处理策略

原则：**仅删除专门测试死命令本身的用例；凡是借用 `StartWorker` 来驱动 worker 生命周期的核心测试，必须迁移到现役 `SpawnChild`/`SpawnApplicationChild` 自动拉起路径（`runtime/spawn.rs` 在 `factory.is_available()` 时自动调用 `start_worker`），绝不降低覆盖率**。

1. **`crates/yi-agent-store/tests/runtime_ipc.rs`**：
   - `schedule_ipc_validates_creates_lists_and_deletes`：改写为仅验证现役 `CreateSchedule` 校验与创建（可通过 repository 或响应断言），移除 `ListSchedules` / `DeleteSchedule` 步骤。
   - `worker_lifecycle_is_reconciled_without_another_client_request`：已调用 `SpawnApplicationChild`（会自动 `start_worker`），直接移除冗余的 `StartWorker` 请求，确认断言依然成立。
   - `daemon_starts_and_admits_workers_through_its_injected_factory`：改为通过 `CreateSession` + `SpawnChild` 触发 factory 启动 worker，验证 factory 收到启动并进入运行态。
   - `local_daemon_stop_announces_draining_before_requesting_worker_checkpoints`：改为通过 `CreateSession` + `SpawnChild` 拉起运行中 worker，再触发 daemon stop，保持 checkpoint/draining 断言不变。
   - `daemon_retries_a_terminal_task_through_its_control_api`：改为通过 `CreateSession` + `SpawnChild` 拉起 child worker 并失败，再走现役 retry 控制 API 验证。
   - 删除以下 4 条纯死命令测试：`resolve_permission_ipc_uses_only_the_daemon_owned_request_identity`、`raw_cancel_request_cannot_bypass_confirmation`、`daemon_refuses_an_autonomous_session_in_a_missing_directory`、`an_autonomous_session_is_listed_after_a_daemon_restart`。
2. **`crates/yi-agent/src/tui/app/tests.rs`**：
   - `start_daemon_with_delivered_child`：移除对 `root_task_id` 的 `StartWorker` 调用；`SpawnChild` 自动启动 child worker 后，`factory.workspaces[0]` 与 `factory.handles[0]` 即为该 child（原 `[1]` 改为 `[0]`）。
   - `pause_and_resume_controls_route_to_the_daemon_with_explicit_session_scope`：在 `CreateSession` 后通过 `SpawnChild` 拉起运行中 child task，并对该 `child_task_id` 执行 `daemon_pause_at` / `daemon_resume_at` 与状态断言。

---

### 3.2 W3：删除 `yi-agent-core/src/subagent/contract.rs`

1. 删除文件 `yi-agent-rs/crates/yi-agent-core/src/subagent/contract.rs`。
2. 在 `yi-agent-rs/crates/yi-agent-core/src/subagent/mod.rs` 删除 `pub mod contract;`。
3. 编辑 `yi-agent-rs/crates/yi-agent-core/tests/subagent_contract_mailbox.rs`：
   - 删除 `std::collections::BTreeSet` 导入、`yi_agent_core::subagent::contract::{...}` 导入、`authority` / `authority_for_root` 两个 helper，以及 2 条 contract 测试（`child_authority_cannot_widen_parent_tools_or_paths`、`child_authority_cannot_cross_root_session_boundary`）。
   - 完整保留 2 条 mailbox 测试（`repeated_progress_coalesces_without_waking_the_parent`、`completion_message_wakes_the_parent_and_is_not_coalesced`）；保持测试文件名不变以避免改动测试 target 引用。

---

### 3.3 W4：`yi-agent-runtime` 清理零调用 pub API 与废弃参数

#### 3.3.1 `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`

- 删除 `pub fn save_catalog`（0 生产、0 测试调用；保留 `save_catalog_to`）。
- 删除 `pub fn is_configured`（0 生产调用；将单测 `a_catalog_only_model_counts_as_configured` 迁移为断言 `is_usable(&resolve_effective(...))` 覆盖相同语义）。
- 删除 `pub fn subagent_entry` 与 `pub fn subagent_entry_for_role`（0 生产调用，生产路径走 `resolve_subagent_effective`）：
  - 将单测 `subagent_falls_back_to_default_then_cfg` 与 `a_dangling_role_reference_falls_through_to_subagent_model` 迁移至 `resolve_subagent_effective`，保留角色回退与悬空引用回退断言。
  - 清理注释中对 `subagent_entry` 的过时提及。

#### 3.3.2 `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`

- 删除 `pub fn build_tools`（0 生产调用；单测 `build_tools_registers_fs_and_shell` 改为调用 `build_tool_setup(&cfg, false)`，清理过时注释）。
- 将 `build_tool_setup_with_switch` 与 `load_permission_checker_with_switch` 的可见性从 `pub fn` 收窄为私有 `fn`（两者各被同文件内 1 处生产函数调用，无外部 crate 调用）。

#### 3.3.3 跨 crate 删除 `compact_keep_turns` 与 `YI_AGENT_COMPACT_KEEP_TURNS`

- **`crates/yi-agent-runtime/src/config.rs`**：
  - 从 `ConfigOverrides` 删除 `pub compact_keep_turns: Option<u32>` 字段。
  - 删除 `overrides.compact_keep_turns` 与 `YI_AGENT_COMPACT_KEEP_TURNS` 的废弃告警代码块。
  - 清理测试中的 env 清理列表项与 5 处 `ConfigOverrides { compact_keep_turns: None, .. }` 初始化字段。
- **`crates/yi-agent/src/config.rs`**：
  - 删除隐藏 CLI 参数 `#[arg(long, hide = true)] pub compact_keep_turns: Option<u32>`。
  - 删除向 `ConfigOverrides` 的字段映射。
  - 删除 `cli_adapter_maps_all_overrides` 与 `cli_flag_matrix` 中对应的 2 处断言。

---

## 4. 验收标准

1. 全仓 `grep` 确认以下符号已无生产与测试残留：`ListSchedules`、`DeleteSchedule`、`StartWorker`、`CancelTask`、`ResolvePermission`、`IpcSchedule`、`IpcPermissionDecision`、`subagent::contract`、`save_catalog(`、`is_configured(`、`subagent_entry(`、`subagent_entry_for_role(`、`build_tools(`、`compact_keep_turns`、`YI_AGENT_COMPACT_KEEP_TURNS`（注：`yi-agent-kanban-ipc` 中独立的 `Command::CreateAutonomousSession` 除外）。
2. 在 `yi-agent-rs/` 下执行：
   - `just test-crate yi-agent-core` 全绿
   - `just test-crate yi-agent-store` 全绿
   - `just test-crate yi-agent-runtime` 全绿
   - `just test-crate yi-agent` 全绿
   - `cargo fmt --all -- --check` 与 `just ci-fast` 全绿
   - 合并前与合并后 `just ci` 全绿。
