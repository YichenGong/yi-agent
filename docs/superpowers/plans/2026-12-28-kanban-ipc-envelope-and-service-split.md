# 看板 IPC 协议信封单源化与 `BoardService` 拆分 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 新建零业务依赖协议信封 crate `yi-agent-plugin-wire` 统一 `yi-agent-supervisors`、`yi-agent-kanban-ipc`、`yi-agent-kanban-runner` 三处手写的 `plugin.query` 协议帧，并将 9,854 行的 `yi-agent-kanban-runner/src/service.rs` 按职责拆分为 `service/` 子模块目录。

**Architecture:** 先落盘仅依赖 `serde`/`serde_json` 的 `yi-agent-plugin-wire` 与 `contracts/fixtures/plugin-query-protocol.json` 契约夹具，再逐一替换三处消费方的手写编解码（严格保证 `yi-agent-kanban-runner` 不引入重依赖）；随后在不改动任何 `pub`/`pub(crate)` 签名与三锁并发不变量的前提下，将 `service.rs` 按 6 个生产子模块 + 测试子模块拆分。

**Tech Stack:** Rust (`yi-agent-plugin-wire`, `yi-agent-supervisors`, `yi-agent-kanban-ipc`, `yi-agent-kanban-runner`), `serde`, `serde_json`, `cargo nextest`, `just ci-fast` / `just ci-full`.

**Global Constraints:**
- 严禁在 `main` 分支直接修改，所有改动必须在独立 git worktree 中执行。
- `yi-agent-plugin-wire` 仅允许依赖 `serde` + `serde_json`；`yi-agent-kanban-runner` 不得新增运行期 `yi-agent-store` 或 `yi-agent-supervisors` 依赖。
- 严格遵守 `{Inner, activity, board.lock}` 三锁无跨锁顺序纪律。
- 新增 workspace crate 需同步登记到 `docs/project-management/`，并在合并前跑 `just ci-full`。

**Spec:** `docs/superpowers/specs/2026-12-28-kanban-ipc-envelope-and-service-split-design.md`

---

### Task 1: 新建 `yi-agent-plugin-wire` crate 与共享契约夹具

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-plugin-wire/Cargo.toml`
- Create: `yi-agent-rs/crates/yi-agent-plugin-wire/src/lib.rs`
- Create: `yi-agent-rs/contracts/fixtures/plugin-query-protocol.json`
- Modify: `yi-agent-rs/Cargo.toml`（加入 workspace members 与 workspace.dependencies）
- Modify: `yi-agent-rs/contracts/README.md`（登记新夹具与消费方）

**Interfaces:**
- Produces: `MAX_FRAME_BYTES`, `WireError`, `PluginQueryRequest`, `PluginQueryReply`, `encode_request`, `decode_request`, `encode_result`, `encode_error`, `decode_reply`。

- [ ] **Step 1: Create crate skeleton and contract fixture**

在 `yi-agent-rs/Cargo.toml` 的 `members` 与 `[workspace.dependencies]` 中登记 `yi-agent-plugin-wire`。
创建 `yi-agent-rs/crates/yi-agent-plugin-wire/Cargo.toml`，仅依赖 `serde = { workspace = true, features = ["derive"] }` 与 `serde_json = { workspace = true }`，设置 `edition.workspace = true`、`rust-version.workspace = true`。
创建 `yi-agent-rs/contracts/fixtures/plugin-query-protocol.json`：
```json
{
  "maxFrameBytes": 1048576,
  "request": { "type": "plugin.query", "method": "board.list", "params": { "project": "/tmp/demo" } },
  "result": { "type": "plugin.result", "value": { "cards": [] } },
  "error": { "type": "plugin.error", "error": "board locked" }
}
```
并在 `yi-agent-rs/contracts/README.md` 登记该夹具。

- [ ] **Step 2: Write `src/lib.rs` with unit & contract tests (TDD)**

在 `yi-agent-rs/crates/yi-agent-plugin-wire/src/lib.rs` 实现：
- `pub const MAX_FRAME_BYTES: usize = 1024 * 1024;`
- `pub enum WireError { FrameTooLarge { actual: usize, limit: usize }, EmptyFrame, InvalidJson(String), UnexpectedEnvelope(String) }`（实现 `Display` + `std::error::Error`）
- `PluginQueryRequest`（`#[serde(tag = "type")]`）与 `PluginQueryReply`（`#[serde(tag = "type")]`）
- `encode_request` / `decode_request` / `encode_result` / `encode_error` / `decode_reply`（编码均带尾 `\n` 且做 `MAX_FRAME_BYTES` 检查；解码先查长度再 strip `\r\n` 再反序列化，空行返回 `WireError::EmptyFrame`）。
- 单元测试：
  1. 加载 `include_str!("../../../contracts/fixtures/plugin-query-protocol.json")` 校验 `MAX_FRAME_BYTES`、request/result/error 往返编码一致；
  2. 超 1MB 帧返回 `WireError::FrameTooLarge`；
  3. 空帧返回 `WireError::EmptyFrame`；
  4. 未知 `type` 标签返回 `WireError::InvalidJson` 或 `WireError::UnexpectedEnvelope`；
  5. `params` 缺失时默认反序列化为 `Value::Null`。

- [ ] **Step 3: Run crate tests and commit**

Run (in `yi-agent-rs/`):
```bash
just test-crate yi-agent-plugin-wire
```
Expected: PASS.

```bash
git add yi-agent-rs/Cargo.toml yi-agent-rs/crates/yi-agent-plugin-wire/ yi-agent-rs/contracts/fixtures/plugin-query-protocol.json yi-agent-rs/contracts/README.md
git commit -m "feat(plugin-wire): add zero-heavy-dep crate for plugin.query wire envelope"
```

---

### Task 2: 迁移 `yi-agent-supervisors`、`yi-agent-kanban-ipc`、`yi-agent-kanban-runner` 三处 `plugin.query` 编解码

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/query_client.rs`（L43, L78-155）
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/server.rs`（L68-112）
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`（L1352-1428）

**Interfaces:**
- Consumes: `yi_agent_plugin_wire::{MAX_FRAME_BYTES, PluginQueryReply, encode_request, decode_request, encode_result, encode_error, decode_reply}`。

- [ ] **Step 1: Migrate `yi-agent-supervisors/src/query_client.rs`**

在 `yi-agent-supervisors/Cargo.toml` 添加 `yi-agent-plugin-wire.workspace = true`。
在 `query_client.rs` 中：
- 改为 `pub const MAX_FRAME_BYTES: usize = yi_agent_plugin_wire::MAX_FRAME_BYTES;`；
- `query()` 使用 `yi_agent_plugin_wire::encode_request(method, params)` 写帧，使用 `yi_agent_plugin_wire::decode_reply(&buf)` 解析响应，将 `PluginQueryReply::Result { value }` 映射为 `Ok(value)`、`PluginQueryReply::Error { error }` 映射为 `Err(QueryError::Refused(error))`、`WireError` 映射为 `Err(QueryError::Protocol(...))`。

- [ ] **Step 2: Migrate `yi-agent-kanban-ipc/src/server.rs`**

在 `yi-agent-kanban-ipc/Cargo.toml` 添加 `yi-agent-plugin-wire.workspace = true`。
在 `server.rs` 中：
- `evaluate_line`（L68-96）改用 `yi_agent_plugin_wire::decode_request` 解析 `(method, params)`，成功时调用 `encode_result(val)`，失败时调用 `encode_error(msg)`；
- `frame` / `error_frame`（L102-112）改用 `encode_error` / `encode_result`，删除手写的 `"plugin.query"` / `"plugin.result"` / `"plugin.error"` 字面量。

- [ ] **Step 3: Migrate `yi-agent-kanban-runner/src/cli.rs`**

在 `yi-agent-kanban-runner/Cargo.toml` 添加 `yi-agent-plugin-wire.workspace = true`（确认不引入任何重依赖）。
在 `cli.rs` 中：
- `query_live_daemon`（L1352-1405）改用 `yi_agent_plugin_wire::encode_request`；
- `decode_query_reply`（L1412-1428）改用 `yi_agent_plugin_wire::decode_reply`。

- [ ] **Step 4: Run all protocol & consumer tests and commit**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-supervisors
cargo nextest run --all-features -p yi-agent-kanban-ipc
cargo nextest run --all-features -p yi-agent-store plugin_protocol_tests
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(decode_query_reply)'
cargo nextest run --all-features -p yi-agent -E 'test(online_write_commands_send_expected_plugin_query_frames)'
```
Expected: ALL PASS.

```bash
git add yi-agent-rs/crates/yi-agent-supervisors/ yi-agent-rs/crates/yi-agent-kanban-ipc/ yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs
git commit -m "refactor(kanban,supervisors): use yi-agent-plugin-wire as single source for plugin.query frames"
```

---

### Task 3: 将 `yi-agent-kanban-runner/src/service.rs` 拆分为 `service/` 目录模块（第一阶段：骨架与测试分离）

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/lifecycle_tests.rs`

**Interfaces:**
- Keeps: `crate::service::*` 全部 `pub` 与 `pub(crate)` 类型及方法签名 100% 不变。

- [ ] **Step 1: Move `service.rs` to `service/mod.rs` and extract test modules**

将原 `service.rs` 第 1-3639 行迁至 `service/mod.rs`；
将原 `#[cfg(test)] mod tests`（L3640-9648）迁至 `service/tests.rs`，将原 `#[cfg(test)] mod lifecycle_tests`（L9649-9854）迁至 `service/lifecycle_tests.rs`；
在 `service/mod.rs` 底部声明：
```rust
#[cfg(test)]
mod tests;
#[cfg(test)]
mod lifecycle_tests;
```

- [ ] **Step 2: Run full `yi-agent-kanban-runner` test suite and commit**

Run (in `yi-agent-rs/`):
```bash
just test-crate yi-agent-kanban-runner
```
Expected: ALL PASS（基线零变化）。

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service/
git rm yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "refactor(kanban-runner): convert service.rs to service/ module and extract test files"
```

---

### Task 4: 按 5 个业务职责域拆分 `service/mod.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs`
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/quota.rs`
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/launch.rs`
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/leases.rs`

**Interfaces:**
- Keeps: `BoardService` 所有 72 个方法的签名、可见性与 `{Inner, activity, board.lock}` 三锁不变量不变；子模块均以 `impl BoardService { ... }` 挂接在 `service` 模块树内。

- [ ] **Step 1: Extract `driver_step.rs`, `quota.rs`, `launch.rs`, `leases.rs`**

在 `service/mod.rs` 声明子模块 `mod driver_step; mod launch; mod leases; mod merge_queue; mod quota;`：
- `service/driver_step.rs`：迁入组 B（`related_thread_ids`, `driver_step`, `driver_step_with_loaded`, `consume_results`, `apply_result`）。
- `service/quota.rs`：迁入组 D（`calendar`, `board_running_count`, `launch_budget`, `machine_usage`, `quota_domain`, `publish_activity`, `instance_owner_prefix`）。
- `service/launch.rs`：迁入组 E（`locked_cards`, `session_env`, `mint_action_id`, `remember_pending`, `remember_pending_with_resume`, `take_pending`, `archive_due`, `ensure_head_worktree_ready_async`, `next_launch`）与 `title_for`。
- `service/leases.rs`：迁入组 F（`reconcile_leases`, `adopt_running_leases`, `reap_expired_launches`, `rollback_undelivered_launch`, `mark_running`, `mark_terminal`, `release`）。

- [ ] **Step 2: Extract `merge_queue.rs`**

- `service/merge_queue.rs`：迁入合并辅助函数（`can_release_merge`, `merge_source`, `thread_fact`, `cmp_merge_queue_order`, `merge_queue_ahead`, `MergeBinding`）、组 C（`settle_standalone_merge` .. `defer_merge`）、组 H（`merge_request` .. `release_settled_merge_gate`）与组 J（`settle_pending_attempt_on_startup` .. `next_free_prequeued_id`）。
- 保留 `service/mod.rs` 中的模块级锁纪律文档、全部核心结构体定义、组 A（构造/配置/开关/锁访问器）、组 G（生命周期/迁移/inbox）与组 I（状态写入/列表）。

- [ ] **Step 3: Run full `yi-agent-kanban-runner` tests including lock concurrency & contract tests and commit**

Run (in `yi-agent-rs/`):
```bash
just test-crate yi-agent-kanban-runner
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(publish_activity_and_inner_operations_run_concurrently_without_deadlock) | test(next_launch_waiting_on_board_lock_does_not_block_inner) | test(the_driver_contract_)'
```
Expected: ALL PASS.

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service/
git commit -m "refactor(kanban-runner): split BoardService into domain submodules"
```

---

### Task 5: 登记项目进度文档与全量 CI 门禁验证

**Files:**
- Create: `docs/project-management/yi-agent-plugin-wire.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: Register new crate in `docs/project-management/`**

按项目规范为新增 crate `yi-agent-plugin-wire` 创建模块文档并在 `docs/project-management/README.md` 索引表登记计数。

- [ ] **Step 2: Run full CI gate (`just ci-full`) and commit**

Run (in `yi-agent-rs/`):
```bash
cargo fmt --all
just ci-fast
just ci-full
```
Expected: `fmt-check`, `lint`, `test`, `build`, `bindings-diff-check`, `fast-checks`, `msrv-check`, `audit` 全部通过。

```bash
git add docs/project-management/
git commit -m "docs(pm): register yi-agent-plugin-wire crate in project management index"
```
