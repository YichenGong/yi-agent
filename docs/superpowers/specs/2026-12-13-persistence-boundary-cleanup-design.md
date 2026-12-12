# 持久化边界对齐与核心存储模块拆解设计

**状态：** 已确认（待生成实施计划并入看板）
**日期：** 2026-12-13
**范围：** 纯结构治理与文档/依赖边界对齐，**零磁盘格式变更、零线上协议变更、零公共 API 破坏**

---

## 1. 问题与背景

当前仓库存在两套独立的 SQLite 持久化体系，经过多轮演进后出现了**名实错位**与**巨型单文件耦合**：

1. **职责定位与文档错位**：
   - `yi-agent-store/src/lib.rs:1-5` 与 `docs/project-management/yi-agent-store.md` 仍将其描述为“会话历史持久化层（类似 `~/.claude/projects/`）”，并保留未完成的 `[ ] Session 持久化与恢复` 条目。
   - 事实上，`yi-agent-store` 实际承载的是 **daemon / subagent 运行时任务状态库（`runtime.db`，schema v21）、协调器与本地 IPC**；而真正的对话/线程历史持久化（`threads.db`、`<id>.meta.json`、`<id>.partial.json`、`<id>.lock`）位于 `yi-agent-app-server::thread_store`（+ `thread_db.rs`）。
2. **`RuntimeCoordinator` 是第一波重构遗留的巨石**：
   - 第一波重构（`2026-11-02-refactor-wave1-design.md`）已将 `yi-agent-store/src/repository/`（12 个子模块）与 `ipc/`（7 个子模块）拆分清晰，但 `yi-agent-store/src/runtime.rs`（5,550 行，其中 4,681 行生产代码）仍将 **22 个字段、89 个方法（65 `pub` + 24 私有）** 挤在单一 `impl RuntimeCoordinator` 块（L522–4210）里，混杂 session/root、fork 上传、spawn/工作区、worker 启动与恢复、控制/权限/消息、watchdog/schedule、drain/优雅停机七个子域。
3. **`thread_store.rs` 混杂纯存储与产品策略，并反向依赖 `crate::server`**：
   - `yi-agent-app-server/src/thread_store.rs` 共 6,758 行（2,547 行生产代码 + 4,210 行内联测试），将 SQLite/meta/partial/flock 纯持久化与上层产品/UI 策略（avatar grapheme 校验、tag 词表、未读与排序键、标题推导、附件树复制与路径重写）混为一谈。
   - `thread_store.rs` 与 `thread_db.rs` 反向调用 `crate::server::item_id`（`server/thread_index.rs:843`）与 `crate::server::saturate_u32`（`server/thread_index.rs:767`），导致低层存储反向依赖高层服务模块。
4. **外围边界泄漏**：
   - `yi-agent-web/Cargo.toml:17` 声明依赖 `yi-agent-store`（连带引入 `rusqlite` bundled SQLite），但 `yi-agent-web/src/` 中 0 处引用 `yi_agent_store`。
   - `yi-agent-store/src/repository/mod.rs:667,679` 的 `execute_test_scalar` 与 `execute_test_scalar_text` 仅在同 crate 单元测试 `repository/container.rs` 中调用，却对外标为 `pub`。

---

## 2. 方案选择：为何不跨 crate 搬运 `ThreadStore`

- **不把 `ThreadStore` 搬进 `yi-agent-store`**：`runtime.db`（daemon 级任务图与租约）与 `threads.db`（对话级展示记录与 LLM 上下文）是两个正交业务域。`yi-agent-store` 被 `supervisors`、`subagent`、`runtime` 等 6 个底层 crate 依赖，硬塞进 `ThreadStore` 会污染所有底层 crate 的依赖链。
- **不另建新 crate 抽离 `ThreadStore`**：全仓只有 `yi-agent` 这一个外部 crate 消费 `ThreadStore`，且 `yi-agent` 本身承载 `yi-agent app-server` 子命令，本来就必须依赖 `yi-agent-app-server`。为单消费方强行拆出 `protocol::Item` 或造一套平行 `StoredItem` DTO 属于过度设计。
- **选定方案（方案 A）**：正式承认双域分工并修正文档定位；按子域拆清 `yi-agent-store/src/runtime/` 与 `yi-agent-app-server/src/thread_store/`；切断 `thread_store`/`thread_db` 对 `crate::server` 的逆向依赖；清理 `yi-agent-web` 死依赖与测试辅助可见性泄漏。

---

## 3. 详细设计

### 3.1 边界文档对齐与外围清理

1. **修正 `yi-agent-store` 定位**：
   - 更新 `yi-agent-rs/crates/yi-agent-store/src/lib.rs` 顶部 crate 文档，明确其职责为：daemon / subagent 运行时状态持久化（`runtime.db`）、`RuntimeCoordinator` 任务协调与本地 Unix socket IPC；并注明对话/线程持久化位于 `yi-agent-app-server::thread_store`。
   - 同步更新 `docs/project-management/yi-agent-store.md`（修正“模块说明 / 范围边界”，将 `[ ] Session 持久化与恢复` 明确移除或标注为 `[-]` 已移交 `yi-agent-app-server::thread_store`）、`docs/project-management/yi-agent-app-server.md` 及 `docs/project-management/README.md` 计数。
2. **移除 `yi-agent-web` 死依赖**：
   - 删除 `yi-agent-rs/crates/yi-agent-web/Cargo.toml` 中的 `yi-agent-store = { workspace = true }`。
3. **收窄 `repository` 测试辅助可见性**：
   - 将 `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs` 中的 `execute_test_scalar`（L667）与 `execute_test_scalar_text`（L679）由 `pub fn` 收窄为 `#[cfg(test)] pub(crate) fn`（与同文件 L702 的 `connection_for_test` 保持一致）。
   - `ThreadStore` 的 4 个 `*_for_test` 钩子已受 `#[cfg(any(test, feature = "test-support"))]` 门控并被 `yi-agent/tests/e2e_resume.rs` 跨 crate 消费，保持 `test-support` 门控不变，仅随模块拆分迁入 `thread_store/test_support.rs`。

### 3.2 `yi-agent-store/src/runtime.rs` 拆分为 `src/runtime/`

删除 `crates/yi-agent-store/src/runtime.rs`，替换为目录模块 `crates/yi-agent-store/src/runtime/`。**`mod.rs` 必须保留所有原对外公开类型与函数的 `pub use` 重导出**，确保所有跨 crate `yi_agent_store::runtime::*` 路径零改动。

`impl RuntimeCoordinator` 全部 89 个方法（65 `pub` + 24 私有）的确定性归组如下：

| 子模块 | 职责 | 归入方法清单 |
|---|---|---|
| `runtime/mod.rs` | 公共类型/错误定义、`RuntimeCoordinator` 结构体与内部类型、构造/配置/通用准入与 resident 租约 helper、`pub use` | `open`, `with_fork_max_bytes`, `fork_max_bytes`, `max_direct_children`, `resident_capacity`, `resident_admission_cursor`, `root_task_id`, `ensure_admitting`, `supervisor`, `persist_resident_cursor`, `release_resident_lease`, `persist_cascaded_tasks`, `live_admission_wakeup`, `current_admission_limits`, `refresh_live_admission`, `wake_queued_residents`（16 个） |
| `runtime/session.rs` | 会话创建与 Application Root 挂接/激活/卸载 | `create_session`, `create_session_with_objective`, `create_session_with_objective_and_mode`, `create_session_root`, `create_autonomous_session`, `attach_application_root`, `ensure_application_root_supervisor`, `authorize_application_root`, `activate_application_root`, `detach_application_root`（10 个） |
| `runtime/fork.rs` | Fork 上下文分块上传与过期清理 | `begin_fork_upload`, `append_fork_chunk`, `abort_fork_upload`, `take_fork_messages`, `prune_expired_fork_uploads`（5 个） |
| `runtime/spawn.rs` | 子任务派发、模型/角色元数据、工作区解析与记忆 | `spawn_application_child`, `spawn_child`, `spawn_child_with_objective`, `spawn_child_and_admit`, `resolve_parent_workdir`, `set_task_model`, `task_model`, `task_subagent_role`, `set_task_subagent_role`, `workspace_service_for`, `supervisor_workdir_for`, `nearest_ancestor_workspace`, `prepare_task_workspace`, `remember_task_position`, `remembered_task_position`（15 个） |
| `runtime/worker.rs` | Worker 启动、重试、断线恢复、事件对账与轨迹清理 | `start_worker`, `retry_task`, `auto_recover_interrupted_children`, `ensure_attached_supervisor`, `fail_interrupted_child`, `reconcile_worker_events`, `persist_worker_trace_facts`, `worker_cancellation`, `task_state`, `prune_terminal_traces`（10 个） |
| `runtime/control.rs` | 任务控制、权限请求/审批、消息与授权查询 | `cancel_task`, `active_thread_children`, `cancel_thread_tasks`, `pause_task`, `resume_task`, `request_permission`, `resolve_permission`, `delivery_diff`, `send_application_message`, `send_message`, `send_user_override`, `wait_for_children`, `authorize_child_access`, `inspect_child_authorized`, `cancel_child_authorized`, `wait_for_children_authorized`, `direct_children`, `child_completion_snapshot`, `mailbox_snapshot`（19 个） |
| `runtime/maintenance.rs` | Watchdog 扫描终止与定时 Schedule 评估 | `record_watchdog_terminal`, `evaluate_watchdogs`, `evaluate_schedules`（3 个） |
| `runtime/shutdown.rs` | Drain、安全检查点、优雅停机与停机证明 | `begin_draining`, `request_safe_checkpoints`, `interrupt_unacknowledged_workers`, `graceful_stop`, `active_worker_task_ids`, `execution_stopped`, `unconfirmed_stops`, `unproven_lease_tasks`, `await_confirmed_stops`, `remember_pending_stop`, `release_confirmed_stops`（11 个） |
| `runtime/tests.rs` | 原 `runtime.rs` 中内联 `#[cfg(test)]` 单元测试 | L192–222 及 L4633–5473 所有内联测试原样迁出 |

总计：16 + 10 + 5 + 15 + 10 + 19 + 3 + 11 = **89 个方法**，100% 覆盖无遗漏。原 `runtime.rs` 中被多个子模块共用的模块级自由函数与辅助类型保持在 `runtime/mod.rs`（或 `pub(super)` 可见）以便各子模块经 `use super::*;` 访问。

### 3.3 切断 `thread_store` / `thread_db` 对 `crate::server` 的逆向依赖

1. **迁移 `item_id` 到 `protocol.rs`**：
   - 将 `crates/yi-agent-app-server/src/server/thread_index.rs:843` 的 `pub(crate) fn item_id(item: &crate::protocol::Item) -> Option<&str>` 迁至 `crates/yi-agent-app-server/src/protocol.rs`（定义为 `pub(crate) fn item_id(item: &Item) -> Option<&str>`）。
   - `server/thread_index.rs` 改为 `pub(crate) use crate::protocol::item_id;`（保留 `crate::server::item_id` 兼容路径给 `server/tests/` 与 `rpc/` 使用，零破坏）。
   - `thread_db.rs` 与 `thread_store/` 全部改为调用 `crate::protocol::item_id`。
2. **解除 `thread_store` 对 `crate::server::saturate_u32` 的依赖**：
   - `thread_store/fork.rs`（原 `thread_store.rs:829-834`）改为局部使用 `u32::try_from(v).unwrap_or(u32::MAX)`（与 `saturate_u32` 逐字等价）。
   - `crate::server::saturate_u32` 本身保持 `pub` 不变（供 `yi-agent/src/turn_log.rs` 跨 crate 调用）。

### 3.4 `yi-agent-app-server/src/thread_store.rs` 拆分为 `src/thread_store/`

删除 `crates/yi-agent-app-server/src/thread_store.rs`，替换为目录模块 `crates/yi-agent-app-server/src/thread_store/`。**`mod.rs` 必须 `pub use` 重导出所有原公开符号**，确保 `yi-agent`（`resume.rs`、`session_store.rs`、`turn_log.rs`、`main.rs`、`tui/app.rs`、`tests/`）与 `yi-agent-app-server` 内部所有调用方零改动。

| 子模块 | 层级 | 职责与包含内容 |
|---|---|---|
| `thread_store/mod.rs` | 纯存储入口 | `ThreadStore` 结构体、路径与构造（`new`, `root`, `workdir`, `session_identity_directory`, `meta_path`, `log_path`, `migrated_log_path`, `partial_path`, `db`）、懒迁移与生命周期（`ensure_migrated`, `thread_known`, `exists`, `delete`, `truncate`, `create`）、底层文件工具（`read_optional_text`, `canonical_or_self`, `io_err`, `is_valid_thread_id`, `valid_id`, `invalid_id`, `now_millis`, `write_atomic`）及全部 `pub use` |
| `thread_store/meta.rs` | 元数据存储 | `ThreadMode`, `ThreadMeta`, `MetaPolicy`, `deserialize_present_baseline`, `default_true`, `read_meta`, `read_meta_strict`, `read_meta_for_activation`, `update_meta`, `update_meta_with`, `list`, `project_key`, `find_lead`, 所有 `set_*` / `mark_*` / `touch` / `rename` / `bump_content_epoch` |
| `thread_store/policy.rs` | 产品/展示策略 | `LEAD_ROLE`, `TAG_IDS`, `is_valid_tag`, `AVATAR_MAX_BYTES`, `AVATAR_MAX_SCALARS`, `normalize_avatar`, `is_lead_meta`, `ThreadMeta::{is_unread, sort_key}`, `title_from`, `first_user_text`, `rebuild_meta`, `assign_pin_seqs` |
| `thread_store/turns.rs` | 回合/分页/Partial 存储 | `DEFAULT_BEFORE_PAGE_LIMIT`, `MAX_READ_ITEMS_LIMIT`, `TurnUsage`, `UsageTotals`, `TurnLine`, `PartialTurn`, `LoadedThread`, `ReadItemsQuery`, `ReadItemsPage`, `ReadItemLookup`, `trim_tail`, `append_turn`, `read_log`, `log_contains_item_id`, `partial_is_committed`, `uncommitted_partial`, `restore_for_driver`, `promote_partial_strict`, `read_partial_strict`, `load`, `load_for_activation`, `load_with_meta_policy`, `contains_item_id`, `read_item`, `log_exists`, `write_partial`, `clear_partial`, `promote_partial`, `read_partial`, `read_tail_with_partial`, `read_items_page` |
| `thread_store/fork.rs` | Fork 与附件重写 | `fork_thread`, `copy_attachment_tree`, `rewrite_attachment_paths` |
| `thread_store/lock.rs` | 并发写锁 | `thread_lock_path`, `ThreadBusy`, `ThreadLockError`, `ThreadWriterLock`, `LockTable`, `process_locks`, `classify_flock_error`, `acquire_thread_lock` |
| `thread_store/test_support.rs` | 测试观察钩子 | `set_last_read_at_for_test`（`#[cfg(test)]`）以及 4 个 `#[cfg(any(test, feature = "test-support"))]` 方法（`persisted_item_count_for_test`, `persisted_item_jsons_for_test`, `persisted_full_for_test`, `rename_thread_rows_for_test`） |
| `thread_store/tests.rs` | 单元测试 | 原 `thread_store.rs:2548-6758` 全部内联单元测试原样迁出 |

---

## 4. 非目标（明确不做）

- 不修改 `runtime.db`（schema v21）或 `threads.db` 的任何表结构、索引、迁移逻辑与磁盘路径。
- 不修改任何 IPC / JSON-RPC 线协议字段或错误码。
- 不重命名 `yi-agent-store` crate，不跨 crate 移动 `ThreadStore` 或 `protocol::Item`。
- 不顺带重构 `RuntimeCoordinator` 或 `ThreadStore` 内部的业务逻辑与锁算法（纯结构搬移 + 逆向依赖解耦）。

---

## 5. 验收门禁

实施完成并合并前，以下全部门禁必须逐项实测通过：

1. **目录结构落位**：
   - `yi-agent-rs/crates/yi-agent-store/src/runtime.rs` 不存在；`src/runtime/{mod,session,fork,spawn,worker,control,maintenance,shutdown,tests}.rs` 全部存在。
   - `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs` 不存在；`src/thread_store/{mod,meta,policy,turns,fork,lock,test_support,tests}.rs` 全部存在。
2. **逆向依赖清零**：
   - `grep -rn "crate::server" yi-agent-rs/crates/yi-agent-app-server/src/thread_store/ yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs` 返回 **0 命中**（不含 `tests.rs` 亦应为 0，含 `tests.rs` 同样改为 `crate::protocol::item_id` 做到全目录 0 命中）。
3. **死依赖与可见性收口**：
   - `yi-agent-rs/crates/yi-agent-web/Cargo.toml` 不含 `yi-agent-store`。
   - `execute_test_scalar` 与 `execute_test_scalar_text` 均为 `#[cfg(test)] pub(crate) fn`。
4. **测试守恒与全量 CI**：
   - 搬移前后对比 `cargo test -p yi-agent-store --all-features -- --list` 与 `cargo test -p yi-agent-app-server --all-features -- --list` 的末段测试函数名集合，零丢失。
   - 在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci` 全绿（24 道门禁全过）。
5. **项目文档同步**：
   - `yi-agent-store/src/lib.rs`、`docs/project-management/yi-agent-store.md`、`docs/project-management/yi-agent-app-server.md`、`docs/project-management/README.md` 已同步更新。
