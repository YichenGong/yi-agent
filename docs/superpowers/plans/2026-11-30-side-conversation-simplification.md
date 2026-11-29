# `/side` 旁问架构瘦身与缺陷修复实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 `/side` 旁问从 ~19,000 行重型分布式架构瘦身至 ~3,000–4,000 行的纯单端一次性快照问答架构，并一次性根治 Desktop 订阅覆写/退出卡死/5s 失步、App-Server 父屏障/空闲回收/冷父阻塞、Runtime 连续 `Role::User` 与 TUI 状态机竞态等全部已发现缺陷。

**Architecture:** 在 `yi-agent-runtime` 中引入统一的 `SideManager` 状态机（内存 8 槽 `Semaphore`、单父唯一、30 分钟空闲扫尾、父变更屏障、单 `active_turn` 幂等、有界排空）；`yi-agent-app-server` 退化为 4 个 RPC（`side/open`、`side/turnStart`、`side/turnInterrupt`、`side/close`）+ 3 个定向通知（`BroadcastHub::reply`）的薄适配层，冷父经 `spawn_blocking` 调用 `ThreadStore::load_for_activation`；`yi-agent` TUI 直接驱动 `SideManager`；`desktop` 合并为单活 `useSideSession` Hook，零 `thread/subscribe` 副作用、零 `pollTail`、零 `SideExitCoordinator`。

**Tech Stack:** Rust (`tokio`, `serde`, `ts-rs`, `yi-agent-core`, `yi-agent-runtime`, `yi-agent-app-server`, `yi-agent`), TypeScript / React / Vitest (`desktop`).

## Global Constraints

- 设计规格：`docs/superpowers/specs/2026-11-30-side-conversation-simplification-design.md`。
- 严禁在 `main` 上直接修改；必须在独立 worktree 分支开发。
- 所有 `side/*` RPC 必须先过实验开关 `side_conversation`（关闭返 `-32601`），再过认证与 `Scope::Control` 校验；纯单端会话，无 Observe 旁观与多端共享。
- 能力位收敛为单一 `capabilities.side_conversation_v2: bool`，移除 `side_conversation_v1` 与 `side_snapshot_lifecycle_v1`。
- 旁问零外部工具（直接传 `ToolRegistry::default()`）、零磁盘目录/文件锁、不修改父会话；退出即销毁。
- 提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci`（24 道门禁），`desktop/` 下跑 `npm test && npm run build`，并同步更新 `docs/project-management/`。
- Commit message 不写 `Co-Authored-By: Claude ...`。

---

### Task 1: 删除 `yi-agent-tools/src/side_read/` 死代码与 `yi-agent-core` 边界消息兼容修复

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-tools/src/side_read/` (entire directory: `mod.rs`, `file_tools.rs`, `unix.rs`, `blocking.rs`, `blocking_tests.rs`, `file_tools_tests.rs`)
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/side_context.rs`

**Interfaces:**
- Produces:
  - `yi_agent_core::side_context::snapshot_for_side(&Session) -> Result<SideContextSnapshot, SideContextError>`（不再追加 `Role::User` 边界消息；若安全历史以 `Role::User` 结尾则裁剪到最后一条 `Role::Assistant`，确保后续追加首问 `Role::User` 后严格角色交替）
  - `yi_agent_core::side_context::side_agent_config(&AgentConfig) -> AgentConfig`（将 `SIDE_SYSTEM_POLICY` + `SIDE_BOUNDARY` 幂等追加至 `system_prompt` 末尾）

- [ ] **Step 1: 为 `yi-agent-core/src/side_context.rs` 编写失败测试（验证无连续 `Role::User`）**

在 `yi-agent-rs/crates/yi-agent-core/src/side_context.rs` 的 `tests` 模块添加：

```rust
#[test]
fn snapshot_does_not_end_with_user_boundary_or_trailing_unanswered_user() {
    let mut session = Session::new();
    session.push(Message::user("first question"));
    session.push(Message::assistant("first answer"));
    session.push(Message::user("in-flight parent question"));

    let snap = snapshot_for_side(&session).expect("snapshot");
    assert_eq!(snap.messages.len(), 2);
    assert_eq!(snap.messages.last().unwrap().role, Role::Assistant);

    // 模拟首问入栈：不应出现连续两条 Role::User
    let mut with_question = snap.messages.clone();
    with_question.push(Message::user("side question"));
    for pair in with_question.windows(2) {
        assert_ne!(pair[0].role, pair[1].role, "adjacent messages must alternate roles");
    }
}

#[test]
fn side_agent_config_includes_boundary_and_policy_in_system_prompt() {
    let cfg = side_agent_config(&AgentConfig::default());
    let prompt = cfg.system_prompt.expect("system prompt");
    assert!(prompt.contains(SIDE_SYSTEM_POLICY));
    assert!(prompt.contains(SIDE_BOUNDARY));
    let again = side_agent_config(&cfg);
    assert_eq!(again.system_prompt, cfg.system_prompt);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib side_context`
Expected: FAIL（旧实现末尾 push 了 `Role::User` 边界消息）。

- [ ] **Step 3: 修改 `side_context.rs` 并删除 `yi-agent-tools/src/side_read/`**

1. 修改 `yi-agent-rs/crates/yi-agent-core/src/side_context.rs`：
   - 将 `SIDE_BOUNDARY` 合并进 `prompt_with_policy`（幂等判定以完整合并后缀为准）；
   - `snapshot_for_side` 不再 push `Role::User` 边界消息；在 `sanitize_side_blocks` 后，若 `messages.last().is_some_and(|m| m.role == Role::User)` 且长度 > 1，循环 `pop()` 掉尾部未回答的 `Role::User`（若裁剪后为空则返回 `Err(SideContextError::EmptyHistory)`）；
   - 同步更新 `side_context.rs` 中旧的 `boundary_text` 断言测试。
2. 删除目录 `yi-agent-rs/crates/yi-agent-tools/src/side_read/`，并在 `yi-agent-rs/crates/yi-agent-tools/src/lib.rs` 移除 `pub mod side_read;` 及 `pub use side_read::{...};`。

- [ ] **Step 4: 验证 `yi-agent-core` 与 `yi-agent-tools` 编译通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core --lib side_context && cargo check -p yi-agent-tools --all-targets`
Expected: PASS（注意：若此时 `yi-agent-runtime` 尚未清理对 `side_read` 的引用，仅检查 `core` 和 `tools`）。

- [ ] **Step 5: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-core yi-agent-rs/crates/yi-agent-tools
git commit -m "refactor(side): drop dead side_read tools and move boundary into system prompt"
```

---

### Task 2: 瘦身 `yi-agent-runtime` 底层模块（去磁盘资源、去附件目录、去 256 条账本、transcript 截断）

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/cleanup.rs`
- Delete: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/policy.rs`
- Delete: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/ledger.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/resources.rs`（替换为纯内存配额 `SideQuota`）
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/source.rs`（移除 `SideAttachmentCatalog`、`SideFileAlias`、`StaticSideRoots`、`current_roots`）
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/transcript.rs`（单条序列化 > 128 KiB 自动截断并附加提示，不返回致命错误）
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/runner.rs`（直接传 `ToolRegistry::default()`，不再持有 `PreparedSideResources` / `resource_dir`）
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation.rs`

**Interfaces:**
- Produces:
  - `pub const SIDE_MAX_ACTIVE: usize = 8;`
  - `pub struct SideQuota { semaphore: Arc<tokio::sync::Semaphore> }` with `pub fn new(limit: usize) -> Self`, `pub fn try_acquire(&self) -> Result<OwnedSemaphorePermit, SideError>`, `pub fn available(&self) -> usize`
  - `pub struct EffectiveSideSource`（仅含 `revision`, `session`, `effective_config`, `provider`, `admission_gate` 等纯内存快照依赖，无附件/roots）
  - `SideConversationRunner::new(side_id, generation, snapshot, config, provider, admission) -> Result<Self, SideError>`（直接用空 `ToolRegistry::default()`）
  - `SideTranscript`：任意超 `SIDE_TRANSCRIPT_MAX_ITEM_BYTES` (128 KiB) 的文本按 UTF-8 字符边界截断并附加 `"\n…（内容过长已截断）"`。

- [ ] **Step 1: 为内存配额与 transcript 超限截断写失败测试**

在 `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/resources.rs` 与 `transcript.rs` 添加测试：

```rust
#[test]
fn quota_enforces_limit_and_releases_on_drop() {
    let quota = SideQuota::new(2);
    let p1 = quota.try_acquire().expect("slot 1");
    let p2 = quota.try_acquire().expect("slot 2");
    assert_eq!(quota.try_acquire().unwrap_err().reason(), SideErrorReason::SideLimit);
    drop(p1);
    let _p3 = quota.try_acquire().expect("slot released on drop");
    drop(p2);
}

#[test]
fn oversized_item_is_truncated_instead_of_poisoning_transcript() {
    let mut t = SideTranscript::new();
    let big = "a".repeat(SIDE_TRANSCRIPT_MAX_ITEM_BYTES + 4096);
    t.push_assistant_delta("t1", &big);
    let item = t.items().last().expect("item");
    let encoded = serde_json::to_vec(item).expect("serialize");
    assert!(encoded.len() <= SIDE_TRANSCRIPT_MAX_ITEM_BYTES);
    assert!(item.text_preview().ends_with("（内容过长已截断）"));
}
```

- [ ] **Step 2: 删除旧模块并实现纯内存 `SideQuota`、精简 `source.rs`、`runner.rs` 与截断逻辑**

1. 删除 `cleanup.rs`、`policy.rs`、`ledger.rs`；
2. 重写 `resources.rs` 为 ~60 行 `SideQuota`；
3. 精简 `source.rs` 移除 `SideAttachmentCatalog`/`SideFileAlias`/`StaticSideRoots`/`current_roots` 和过时注释；
4. 修改 `runner.rs`：构造 `Agent` 时直接传 `ToolRegistry::default()`，移除 `PreparedSideResources` 与 `resource_dir()`；
5. 修改 `transcript.rs`：文本写入/序列化前按 `SIDE_TRANSCRIPT_MAX_ITEM_BYTES` 截断并附截断标记；
6. 更新 `side_conversation.rs` 导出，精简 `SideErrorReason`（移除 `EntryExpired`/`EntryLimit`/`EntryMismatch`/`CloseConflict`/`SnapshotExpired`，新增 `NotOwner`/`SideBusy`/`ParentChanging`）与 `CloseReason`（新增 `ClientDisconnected`/`FeatureDisabled`）。

- [ ] **Step 3: 运行 `yi-agent-runtime` 单元测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-runtime --lib side_conversation`
Expected: PASS（同步清理 `tests.rs` 中引用旧磁盘/ledger/policy 的过时用例）。

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-runtime
git commit -m "refactor(runtime): replace side disk resources/policy/ledger with memory quota and truncated transcript"
```

---

### Task 3: 在 `yi-agent-runtime` 实现统一 `SideManager` 状态机

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/manager.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation.rs`

**Interfaces:**
- Consumes: `SideQuota`, `SideConversationRunner`, `SideTranscript`, `EffectiveSideSource`, `SideError`, `CloseReason`
- Produces:
  - `pub const SIDE_OPEN_TIMEOUT: Duration = Duration::from_secs(30);`
  - `pub const SIDE_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);`
  - `pub const SIDE_SWEEP_INTERVAL: Duration = Duration::from_secs(60);`
  - `pub trait SideEventSink: Send + Sync { fn emit(&self, owner: &str, event: SideManagerEvent); }`
  - `pub enum SideManagerEvent { ItemUpdated { side_id: String, seq: u64, item: SideItem }, TurnCompleted { side_id: String, seq: u64, turn_id: String, status: SideStatus, usage: SideUsage, error: Option<String> }, Closed { side_id: String, parent_id: String, reason: CloseReason } }`
  - `pub enum CloseOutcome { Closed, Failed(String) }`
  - `pub struct ParentChangeGuard { ... }` with `pub fn commit(mut self)` and synchronous `Drop` rollback
  - `pub struct SideManager` with:
    - `pub fn new(sink: Arc<dyn SideEventSink>) -> Arc<Self>` (spawns 60s idle sweep task bound to shutdown token)
    - `pub async fn open(&self, owner: String, parent_id: String, request_id: String, resolve: impl Future<Output = Result<EffectiveSideSource, SideError>>) -> Result<OpenSideSummary, SideError>`
    - `pub async fn start_turn(&self, owner: &str, side_id: &str, request_id: String, text: String) -> Result<String, SideError>`
    - `pub async fn interrupt_turn(&self, owner: &str, side_id: &str, turn_id: Option<&str>) -> Result<(), SideError>`
    - `pub async fn close(&self, owner: &str, side_id: Option<&str>, parent_id: Option<&str>, reason: CloseReason) -> Result<CloseOutcome, SideError>`
    - `pub async fn close_for_owner(&self, owner: &str, reason: CloseReason)`
    - `pub async fn close_all(&self, reason: CloseReason)`
    - `pub async fn begin_parent_change(&self, parent_id: &str, reason: CloseReason) -> ParentChangeGuard`
    - `pub async fn shutdown(&self)`

- [ ] **Step 1: 为 `SideManager` 编写核心不变量失败测试**

在 `manager.rs` 的 `#[cfg(test)] mod tests` 编写覆盖全部 P0/P1 不变量的测试：
1. `single_side_per_parent_and_idempotent_open`：同 owner + 同 `request_id` 幂等返回；不同 owner 或不同 `request_id` 拒返 `SideBusy`。
2. `not_owner_cannot_turn_or_close`：非 owner 调用 `start_turn`/`interrupt_turn`/`close` 返回 `NotOwner`。
3. `failed_start_turn_does_not_poison_retry`：`start_turn` 失败后用相同 `request_id` 重试能真正发起请求；运行中同 `request_id` 幂等返回原 `turn_id`；运行中不同 `request_id` 返回 `TurnInProgress`。
4. `close_during_creating_cancels_and_releases_quota`：创建中调 `close` 取消 `CancellationToken`，迟到构造结果被丢弃，配额归还至 8。
5. `failed_close_keeps_slot_and_does_not_emit_closed_until_retry_succeeds`：模拟 `runner.close()` 超时返回 `CloseOutcome::Failed`，不发 `SideClosed`、不放槽位；重试成功后发 `SideClosed` 并归还槽位。
6. `parent_change_guard_closes_live_side_blocks_open_and_rolls_back_on_drop`：`begin_parent_change` 关闭活旁问并阻塞新 `open`（返回 `ParentChanging`）；未 `commit()` 直接 `Drop` 后恢复可开。
7. `idle_sweep_closes_expired_open_side`（`#[tokio::test(start_paused = true)]`）：推进 31 分钟后自动关闭并释放配额。
8. `interrupt_during_closing_is_rejected`：进入 `Closing` 后 `interrupt_turn` 返回 `SideClosing`。

- [ ] **Step 2: 实现 `manager.rs` 并在 `side_conversation.rs` 导出**

按 spec §4.1–§4.4 实现 `SideManager`（保持在 ~400–500 行，短临界区：绝不跨 `.await` 持 `parents` 锁）。

- [ ] **Step 3: 运行 `SideManager` 全部单元测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-runtime --lib side_conversation::manager`
Expected: PASS (8/8 tests green).

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/manager.rs yi-agent-rs/crates/yi-agent-runtime/src/side_conversation.rs
git commit -m "feat(runtime): add unified SideManager state machine with memory quota and idle sweep"
```

---

### Task 4: 重构 `yi-agent-app-server`（删除旧模块、落地 4 RPC + 3 定向通知、冷父 `spawn_blocking`、父生命周期与断连/开关接线）

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/tickets.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/replay.rs` and `replay/`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/lifecycle.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/registry.rs` and `registry/`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/side_cold.rs` and `side_cold/`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/bridge.rs`（`SideAppBridge`：持有 `Arc<SideManager>`、`BroadcastHub`、`LiveSideParents`、`ThreadStore`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/live_parents.rs`（`refresh` 在锁内克隆 `Vec<Message>`，在锁外做统计）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source.rs`（冷父经 `tokio::task::spawn_blocking` 调 `ThreadStore::load_for_activation`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`（收敛为 `SideOpenParams/Result`、`SideTurnStartParams/Result`、`SideTurnInterruptParams`、`SideCloseParams/Result`、`SideItemUpdatedNotification`、`SideTurnCompletedNotification`、`SideClosedNotification`；删 `SidePrepare*`/`SideExit*`/`SideList*`/`SideReadItems*`/`SideChanged*`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/side.rs`（仅分发 4 个 RPC，统一先查 `side_gate` 再查认证与 `Scope::Control`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`（`thread/clear` 与 `thread/delete` 接入 `begin_parent_change` + `live_parents.remove`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs`（关 `side_conversation` 调 `side_bridge.close_all(CloseReason::FeatureDisabled)`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`（能力位改为单一 `side_conversation_v2`；删 `side_replay`；`hub.unregister(&client)` 时调 `side_bridge.close_for_owner(client.as_str(), CloseReason::ClientDisconnected)`；shutdown 调 `side_bridge.shutdown().await`）

**Interfaces:**
- Consumes: `yi_agent_runtime::side_conversation::{SideManager, SideEventSink, SideManagerEvent, ParentChangeGuard, CloseOutcome}`
- Produces:
  - JSON-RPC methods: `side/open`, `side/turnStart`, `side/turnInterrupt`, `side/close`
  - Directed notifications via `BroadcastHub::reply`: `side/itemUpdated`, `side/turnCompleted`, `side/closed`
  - Capability bit: `capabilities.side_conversation_v2: bool`

- [ ] **Step 1: 删除旧文件并实现 `SideAppBridge`、精简 `protocol.rs` 与 `rpc/side.rs`**

1. 删除 `tickets.rs`、`replay.rs`、`replay/`、`lifecycle.rs`、`registry.rs`、`registry/`、`side_cold.rs`、`side_cold/`，移除 `lib.rs` 中 `mod side_cold;`；
2. 实现 `bridge.rs`：`SideAppBridge` 实现 `SideEventSink`，收到事件后通过 `tokio::spawn` 调用 `BroadcastHub::reply(&owner_client_id, frame)`（`SideClosed` 通知套 1s `tokio::time::timeout`）；
3. 修改 `live_parents.rs`：将 `refresh` 中的消息遍历/统计移到 `session.lock()` 作用域之外；
4. 修改 `source.rs`：冷父解析通过 `tokio::task::spawn_blocking(move || store.load_for_activation(&parent_id))` 完成，组装 `EffectiveSideSource`；
5. 更新 `protocol.rs` 与 `rpc/side.rs` 为 4 RPC + 3 通知契约。

- [ ] **Step 2: 接线父生命周期、断连、实验开关与 `transport/mod.rs`**

1. 在 `rpc/thread/lifecycle/delete.rs` 中 `thread/delete` 与 `thread/clear` 入口获取 `let guard = side_bridge.begin_parent_change(&id, CloseReason::ParentDeleted / ParentCleared).await;`，并调用 `live_parents.remove(&id)`；操作成功后调用 `guard.commit()`；
2. 在 `server/transport/mod.rs`：
   - `initialize` 返回 `"side_conversation_v2": (side_gate)()`，移除 `side_conversation_v1`、`side_snapshot_lifecycle_v1`、`sideHostInstanceId`；
   - `hub.unregister(&client)` 处触发 `side_bridge.close_for_owner(client.as_str(), CloseReason::ClientDisconnected)`；
   - 移除所有 `side_replay` 构造与绑定；
3. 在 `rpc/flags.rs` 保持关闭 `side_conversation` 时调用 `side_bridge.close_all(CloseReason::FeatureDisabled)`。

- [ ] **Step 3: 编写并运行 App-Server 集成测试**

更新 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/side/tests.rs`（以及集成测试），必须覆盖：
- `open -> turnStart -> itemUpdated -> turnCompleted -> turnInterrupt -> close` 全流程，且通知仅发给 owner 连接（另一连接收不到）；
- `Observe` 权限调用任意 `side/*` 均被拒绝；
- `thread/clear` 与 `thread/delete` 触发 `side/closed` 并阻断并发 `open`；
- owner 断开连接自动关闭旁问并释放配额；
- 冷父通过 `ThreadStore::load_for_activation` 成功打开旁问。

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server side`
Expected: PASS.

- [ ] **Step 4: 重新生成 TypeScript bindings 并检查**

Run: `cd yi-agent-rs && just bindings-gen && just bindings-check`（或 `cargo test -p yi-agent-app-server export_bindings`）
Expected: PASS，生成的新 `Side*.ts` 与 `protocol.rs` 一致，清理已删除类型的旧 `.ts` 文件。

- [ ] **Step 5: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/generated
git commit -m "refactor(app-server): simplify side RPC to 4 methods with directed notifications and parent barriers"
```

---

### Task 5: 重构 `yi-agent` CLI/TUI 接入 `SideManager`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/side_driver.rs`（瘦身至 ~350 行薄桥接）
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/side.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`（运行中提交预检并保留草稿、接收背压截断提示）
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`（删 `SideHostResources::new`，改为按需构造 `SideManager`，动态读取实验开关）

**Interfaces:**
- Consumes: `yi_agent_runtime::side_conversation::{SideManager, SideEventSink, SideManagerEvent, ParentChangeGuard}`
- Produces: TUI 本地旁问体验，无竞态、无 ledger 污染、运行中不丢草稿、动态响应实验开关。

- [ ] **Step 1: 重写 `side_driver.rs` 为 `SideManager` 薄桥接**

1. 移除手写的 `creating: Option<CreatingEntry>` + `creation_outcome` 提前 `take()` 逻辑、`SideRequestLedger`、`SideIdleDeadline`、`SideHostResources` 与重复的 `close()`/`leave()` 双路径；
2. 实现 `TuiSideSink: SideEventSink`，将 `SideManagerEvent` 映射为 `TuiSideEvent` 推入有界 channel；遇到 `TrySendError::Full` 时记录 `dropped = true`，在 `TurnCompleted` 或下一次可发送时补发显式截断提示；
3. `Open` / `Submit` / `Interrupt` / `Leave` / `ParentBarrier` / `Shutdown` 全部直接转发到 `SideManager`。

- [ ] **Step 2: 修复 `tui/app.rs` 运行中提交丢草稿与 `main.rs` 动态实验开关**

1. 在 `tui/app.rs` 的 `submit_side_draft` 入口：若 `side.side_running()` 为真，不调用 `take_submitted()`，保留原草稿并显示“旁问正在回答，请等待本轮结束或按 Esc 停止”；
2. 在 `main.rs`：不再于启动时冻结 `side_enabled`；始终构造轻量内存 `SideManager`（零磁盘副作用），在进入 `/side` 时实时检查 `yi_agent_flags::is_enabled`。

- [ ] **Step 3: 编写并运行 TUI 单元测试**

在 `yi-agent-rs/crates/yi-agent/src/side_driver/tests.rs` 与 `tui/app.rs` 测试中覆盖：
- `Leave` 与创建完成竞态后仍可再次 `/side`；
- 失败的 `start_turn` 后重发同一问题不再静默被吞；
- `close()` 失败不派发 `SideClosed`；
- 运行中回车提交保留输入框原草稿；
- `/clear` 父屏障正确关闭旁问。

Run: `cd yi-agent-rs && cargo test -p yi-agent side`
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent
git commit -m "refactor(tui): drive side conversations via shared SideManager and fix draft/race bugs"
```

---

### Task 6: 重构 `desktop` 为单活 `useSideSession` Hook 并修复前端全部缺陷

**Files:**
- Delete: `desktop/src/lib/sideConversation.ts`, `desktop/src/lib/sideConversation.test.ts`
- Delete: `desktop/src/lib/sideSync.ts`, `desktop/src/lib/sideSync.test.ts`
- Delete: `desktop/src/lib/sideExit.ts`, `desktop/src/lib/sideExit.test.ts`
- Delete: `desktop/src/hooks/useSideConversation.ts`, `desktop/src/hooks/useSideConversation.test.tsx`
- Delete: `desktop/src/hooks/useSideConversationController.ts`, `desktop/src/hooks/useSideConversationController.test.tsx`
- Create: `desktop/src/hooks/useSideSession.ts`
- Create: `desktop/src/hooks/useSideSession.test.tsx`
- Modify: `desktop/src/lib/sideCommands.ts`, `desktop/src/lib/sideCommands.test.ts`（适配单能力位 `side_conversation_v2`，移除 Observe 旁观特例）
- Modify: `desktop/src/lib/currentConversation.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.ts`（路由 3 个定向通知 `side/itemUpdated`、`side/turnCompleted`、`side/closed` 到 `useSideSession`）
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`, `desktop/src/hooks/useHandshakeRecovery.test.ts`（移除 `sideExits` 与 `side_snapshot_lifecycle_v1`）
- Modify: `desktop/src/hooks/connectionLifecycle.ts`
- Modify: `desktop/src/components/MessageInput.tsx`（弹窗选 slash 统一先过 `sideInputPolicy` 校验）
- Modify: `desktop/src/App.tsx`, `desktop/src/App.test.tsx`（接入 `useSideSession`，移除 `subscribeParent` / `sideExits` / `sideStore`，为旁问 `SessionErrorBanner` 接通 `onDismiss`）

**Interfaces:**
- Consumes: `side/open`, `side/turnStart`, `side/turnInterrupt`, `side/close` RPCs; `side/itemUpdated`, `side/turnCompleted`, `side/closed` notifications; `capabilities.side_conversation_v2`.
- Produces: `useSideSession` single-active hook returning `{ active, open, submit, stop, closeSide, dismissError, handleNotification }`.

- [ ] **Step 1: 实现 `useSideSession.ts` 与单元测试 `useSideSession.test.tsx`**

在 `useSideSession.test.tsx` 中必须断言：
1. 整个 `open -> turnStart -> itemUpdated -> turnCompleted -> close` 周期中 **零 `thread/subscribe` 调用**、**零 5s 定时轮询**；
2. 运行中调用 `closeSide()` 立即退出到主视图并发送 `side/close`，随后可立刻重新 `open()`（无 `closing` 永久锁死）；
3. `open()` 在途时切换会话（`navRev` 递增），迟到的 `open` 回包立刻补发 `side/close({ sideId })` 且不切回旁问；
4. 首问 `turnStart` 失败时回调 `restoreDraft(question)` 保留原问题文本；
5. `dismissError()` 清除失败轮次错误横幅。

- [ ] **Step 2: 清理旧文件并接入 `App.tsx`、`MessageInput.tsx`、`useNotificationRouter.ts`、`useHandshakeRecovery.ts`**

1. 删除 5 对旧文件；
2. 更新 `sideCommands.ts` 仅检查 `sideSupported`（`capabilities.side_conversation_v2`）与 `canControl`；
3. 在 `MessageInput.tsx` 中将弹窗点击/回车选中的 slash 命令统一构造成文本经 `sideInputPolicy` 判定，被 `blocked` 时直接拒绝并提示；
4. 在 `App.tsx` 中：
   - 接入 `useSideSession`，彻底删掉 `subscribeParent`、`sideExits`、`sideStoreRef`、`sideApi`；
   - 旁问视图的 `SessionErrorBanner` 传入 `onDismiss={sideSession.dismissError}`；
   - 保留 StrictMode 卸载延迟终结保护，在真正 unmount / 切 session / 切项目 / 关实验开关时调 `closeSide()`；
5. 更新 `App.test.tsx` 与 `useHandshakeRecovery.test.ts` 对齐新能力位与 4 个 RPC。

- [ ] **Step 3: 运行 Desktop 测试与构建**

Run: `cd desktop && npm test && npm run build`
Expected: PASS（全量 vitest 绿灯，TypeScript 与 Vite 构建零错误）。

- [ ] **Step 4: Commit**

```bash
git add -A desktop
git commit -m "refactor(desktop): replace multi-layer side store with single-active useSideSession hook"
```

---

### Task 7: 项目进度文档更新与全量 CI 验证

**Files:**
- Modify: `docs/project-management/` 下对应模块文件与 `docs/project-management/README.md`（同步更新 `/side` 架构瘦身与缺陷修复状态及计数）

- [ ] **Step 1: 更新项目进度文档**

检查 `docs/project-management/` 中记录 `/side` / `side_conversation` 的模块文件，按三态规范（`[x]` / `[ ]` / `[-]`）更新可验证的完成判据，并同步 `docs/project-management/README.md` 索引计数。

- [ ] **Step 2: 格式化并运行全量 Rust 24 道门禁与 Desktop 验证**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm test && npm run build
```
Expected: 全部 24 道 Rust CI 门禁与 Desktop 测试构建全绿。

- [ ] **Step 3: Commit**

```bash
git add docs/project-management
git commit -m "docs(pm): update side conversation simplification and bugfix status"
```

---

## Plan Self-Review

- **Spec coverage**：Spec §3.2 全部删除项、§4.1–§4.5 `SideManager` 与 Anthropic 角色交替、§5.1–§5.3 4 RPC + 3 定向通知 + 冷父 `spawn_blocking` + `clear`/`delete`/断连/flag 接线、§6.1–§6.2 Desktop 单活 Hook & TUI 薄桥接、§7 全部 12 项缺陷验收均有明确任务和测试覆盖。
- **No placeholders**：无 TBD/TODO，每个任务均有确切文件路径、接口签名、测试项与验证命令。
- **Type consistency**：`SideManager`、`SideEventSink`、`SideManagerEvent`、`CloseOutcome`、`ParentChangeGuard`、`capabilities.side_conversation_v2`、`useSideSession` 在所有任务中命名与签名完全一致。
