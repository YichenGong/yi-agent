# 第一批 Overdesign 清理（Rust 后端：W2 / W3 / W4）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在不改变任何现役生产行为、不降低核心测试覆盖的前提下，清理 Rust 后端 3 项 Overdesign 冗余：W2（`yi-agent-store` 6 个死 IPC 命令与连带死方法）、W3（`yi-agent-core/src/subagent/contract.rs` 死模块）、W4（`yi-agent-runtime` 零调用 pub API 与跨 crate `compact_keep_turns` 废弃参数）。

**Architecture:** 全部为纯删除、可见性收窄与测试向现役路径迁移。保持 `PROTOCOL_VERSION = 4` 不变；不触碰独立的 `yi-agent-kanban-ipc` 插件镜像协议；严禁误删同名活类型（`subagent/task.rs::EffectiveBudget`）或活跃生产 API（`load_overlay_models_for`）。

**Tech Stack:** Rust workspace (`yi-agent-rs/`), `just`, `cargo nextest`, `cargo fmt`.

---

### Task 1: W3 — 删除 `yi-agent-core/src/subagent/contract.rs` 并精简对应测试

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-core/src/subagent/contract.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/tests/subagent_contract_mailbox.rs`

- [ ] **Step 1: 删除 `contract.rs` 与模块声明**
  - 删除 `yi-agent-rs/crates/yi-agent-core/src/subagent/contract.rs`。
  - 编辑 `yi-agent-rs/crates/yi-agent-core/src/subagent/mod.rs`，删除第 1 行 `pub mod contract;`。
  - 确认未触碰 `yi-agent-rs/crates/yi-agent-core/src/subagent/task.rs` 中的 `EffectiveBudget` 与 `ContractVersion`。

- [ ] **Step 2: 清理 `subagent_contract_mailbox.rs` 中的 contract 测试，保留 mailbox 测试**
  - 编辑 `yi-agent-rs/crates/yi-agent-core/tests/subagent_contract_mailbox.rs`：
    - 删除 `use std::collections::BTreeSet;` 与 `use yi_agent_core::subagent::contract::{...};`。
    - 删除 helper `authority`、`authority_for_root` 及 2 条 contract 测试（`child_authority_cannot_widen_parent_tools_or_paths`、`child_authority_cannot_cross_root_session_boundary`）。
    - 完整保留 mailbox 导入与 2 条 mailbox 测试（`repeated_progress_coalesces_without_waking_the_parent`、`completion_message_wakes_the_parent_and_is_not_coalesced`）。

- [ ] **Step 3: 运行 `yi-agent-core` 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-core`
  - Expected: 全部测试通过，包含 `subagent_contract_mailbox` 中的 2 条 mailbox 测试。

- [ ] **Step 4: 提交 Task 1**
  - Run: `git add -A && git commit -m "chore(core): remove unused subagent contract module"`

---

### Task 2: W4 — 清理 `yi-agent-runtime` 零调用 pub API 与跨 crate `compact_keep_turns`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/config.rs`

- [ ] **Step 1: 清理 `models.rs` 零调用 pub API 并迁移 3 条单测**
  - 在 `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`：
    - 删除 `pub fn save_catalog`（保留 `save_catalog_to`）。
    - 删除 `pub fn is_configured`（保留 `is_usable`）；将单测 `a_catalog_only_model_counts_as_configured` 迁移为使用 `is_usable(&resolve_effective(...))` 断言。
    - 删除 `pub fn subagent_entry` 与 `pub fn subagent_entry_for_role`；将单测 `subagent_falls_back_to_default_then_cfg` 与 `a_dangling_role_reference_falls_through_to_subagent_model` 迁移至 `resolve_subagent_effective`，并清理过时注释。
    - **核对保留** `load_overlay_models_for` 未被改动。

- [ ] **Step 2: 清理 `bootstrap.rs` 死包装并收窄内部函数可见性**
  - 在 `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`：
    - 删除 `pub fn build_tools`；将单测 `build_tools_registers_fs_and_shell` 改调 `build_tool_setup(&cfg, false)`，清理过时注释。
    - 将 `pub fn build_tool_setup_with_switch` 与 `pub fn load_permission_checker_with_switch` 改为私有 `fn`（保留实现，同文件内部继续调用）。

- [ ] **Step 3: 跨 crate 删除 `compact_keep_turns` 与 `YI_AGENT_COMPACT_KEEP_TURNS`**
  - 在 `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`：
    - 删除 `ConfigOverrides.compact_keep_turns` 字段。
    - 删除 `overrides.compact_keep_turns` / `YI_AGENT_COMPACT_KEEP_TURNS` 废弃告警代码块。
    - 清理测试 env 清除列表与 5 处 `ConfigOverrides` 测试构造中的 `compact_keep_turns: None`。
  - 在 `yi-agent-rs/crates/yi-agent/src/config.rs`：
    - 删除隐藏 CLI 参数 `#[arg(long, hide = true)] pub compact_keep_turns: Option<u32>`。
    - 删除向 `ConfigOverrides` 的字段映射。
    - 删除 `cli_adapter_maps_all_overrides` 与 `cli_flag_matrix` 中的对应断言。

- [ ] **Step 4: 运行 `yi-agent-runtime` 与 `yi-agent` 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-runtime && just test-crate yi-agent`
  - Expected: 两个 crate 测试全部通过，无 dead_code 或未用导入告警。

- [ ] **Step 5: 提交 Task 2**
  - Run: `git add -A && git commit -m "chore(runtime): prune unused pub APIs and compact_keep_turns flag"`

---

### Task 3: W2 — 删除 `yi-agent-store` 6 个死 IPC 命令与连带死方法

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/schedule.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/session.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/control.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`

- [ ] **Step 1: 删除 `protocol.rs` 与 `mod.rs` 中的 6 个命令及独占类型**
  - 在 `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs`：
    - 删除 `IpcRequest::{ListSchedules, DeleteSchedule, StartWorker, CreateAutonomousSession, CancelTask, ResolvePermission}`。
    - 删除 `IpcResponse::{Schedules, ScheduleDeleted, TaskStarted, AutonomousSessionCreated, PermissionResolved}`。
    - 删除 `IpcSchedule`、`IpcPermissionDecision`（及其 `From` impl）。
    - 保持 `PROTOCOL_VERSION = 4` 及 `IpcResponse::{ScheduleCreated, TaskCancelled}`、`IpcErrorCode::ConfirmationRequired` 不变。
  - 在 `yi-agent-rs/crates/yi-agent-store/src/ipc/mod.rs` 移除 `IpcPermissionDecision` 与 `IpcSchedule` re-export。

- [ ] **Step 2: 删除 `daemon.rs` 对应 6 个分支及 3 个连带死方法**
  - 在 `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs` 删除 6 个 `IpcRequest` 的 `match` 分支。
  - 删除连带 0 调用方法：
    - `RuntimeRepository::delete_schedule`（`repository/schedule.rs`）
    - `RuntimeCoordinator::create_autonomous_session`（`runtime/session.rs`）
    - `RuntimeCoordinator::resolve_permission`（`runtime/control.rs`）
  - 保留 `RuntimeRepository::schedules` 与 `RuntimeCoordinator::start_worker`（仍有内部调用）。

- [ ] **Step 3: 迁移 `runtime_ipc.rs` 与 `tui/app/tests.rs` 受影响测试**
  - 编辑 `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`：
    - `schedule_ipc_validates_creates_lists_and_deletes`：改写为仅验证 `CreateSchedule` 校验与创建。
    - `worker_lifecycle_is_reconciled_without_another_client_request`：删除 `SpawnApplicationChild` 后多余的 `StartWorker` 调用。
    - `daemon_starts_and_admits_workers_through_its_injected_factory`、`local_daemon_stop_announces_draining_before_requesting_worker_checkpoints`、`daemon_retries_a_terminal_task_through_its_control_api`：改用 `CreateSession` + `SpawnChild` 触发自动 `start_worker` 拉起运行中 worker，保持核心生命周期/停止/重试断言不变。
    - 删除 4 条纯死命令测试：`resolve_permission_ipc_uses_only_the_daemon_owned_request_identity`、`raw_cancel_request_cannot_bypass_confirmation`、`daemon_refuses_an_autonomous_session_in_a_missing_directory`、`an_autonomous_session_is_listed_after_a_daemon_restart`。
  - 编辑 `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`：
    - `start_daemon_with_delivered_child`：删除对 `root_task_id` 的 `StartWorker` 调用，并将 `factory.workspaces[1]`/`handles[1]` 调整为 `[0]`（仅 spawned child 被拉起）。
    - `pause_and_resume_controls_route_to_the_daemon_with_explicit_session_scope`：在 `CreateSession` 后通过 `SpawnChild` 拉起 child task，并对该 `child_task_id` 执行 pause/resume 与状态断言。

- [ ] **Step 4: 运行 `yi-agent-store` 与 `yi-agent` 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-store && just test-crate yi-agent`
  - Expected: 全部测试通过（包含 `the_host_speaks_the_version_the_shared_contract_declares`）。

- [ ] **Step 5: 提交 Task 3**
  - Run: `git add -A && git commit -m "chore(store): remove 6 unused IPC commands and dead handlers"`

---

### Task 4: 全量格式化、残留核对与 CI 门禁验证

**Files:**
- Verify only (no planned new files)

- [ ] **Step 1: 检查符号残留**
  - Run: `git grep -n -E 'ListSchedules|DeleteSchedule|StartWorker|CancelTask|ResolvePermission|IpcSchedule|IpcPermissionDecision|subagent::contract|save_catalog\(|is_configured\(|subagent_entry\(|subagent_entry_for_role\(|build_tools\(|compact_keep_turns|YI_AGENT_COMPACT_KEEP_TURNS' yi-agent-rs/crates/`
  - Expected: 无任何命中（`yi-agent-kanban-ipc` 中的独立 `Command::CreateAutonomousSession` 不在本次正则内）。

- [ ] **Step 2: 运行格式与完整 CI 门禁**
  - Run: `cd yi-agent-rs && cargo fmt --all && just ci-fast && just ci`
  - Expected: 全部通过，工作区干净（如 `cargo fmt` 有改动则补提交）。
