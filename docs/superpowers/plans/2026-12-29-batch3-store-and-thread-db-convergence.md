# 第三批重构（卡 2）：会话数据库双接口合一与 Store DTO 转换收口实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 `yi-agent-app-server/src/thread_db.rs` 收口为 `thread_store::db` 私有模块并由 `ThreadStore` 提供统一零副作用只读扫描入口（消除 `lead_index.rs` 绕道与重复结构）；同时在 `yi-agent-store` 中统一 `RuntimeEvent::name` 并集中 `Persisted* -> Ipc*` 转换，保持 `*Wire` 与 `desktop/src/lib/generated/` 零变更。

**Architecture:** 分两个互不耦合的局部重构阶段：阶段 A 在 `yi-agent-app-server` 内把 `thread_db.rs` 迁入 `thread_store/db.rs`、在 `ThreadStore` 增加 `scan_transcript_readonly` 并收敛 `lead_index.rs`；阶段 B 在 `yi-agent-store` 内提升 `RuntimeEvent::name` 可见性并把 `daemon.rs` / `subscription.rs` 的 DTO 手工构造集中到 `ipc/protocol.rs`。

**Spec:** `docs/superpowers/specs/2026-12-29-batch3-store-and-thread-db-convergence-design.md`

---

### 文件清单

- Move: `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs` → `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/db.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/fork.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/test_support.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/subscription.rs`

---

### Task 1: 将 `thread_db.rs` 迁入 `thread_store/db.rs` 并私有化

**Files:**
- Move: `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs` → `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/db.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/{mod,turns,fork,test_support}.rs`

- [x] **Step 1: 全仓排查 `crate::thread_db` 的所有引用**
  ```bash
  rg 'thread_db' yi-agent-rs/crates/yi-agent-app-server/
  ```
- [x] **Step 2: 移动文件并收紧模块可见性**
  - 使用 `git mv yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs yi-agent-rs/crates/yi-agent-app-server/src/thread_store/db.rs`。
  - 从 `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` 删除 `pub(crate) mod thread_db;`。
  - 在 `thread_store/mod.rs` 声明 `mod db;`（仅模块内部可见）并重导出 `pub(crate) use db::TranscriptScan;`（及必要的只读结果类型）。
  - 将 `thread_store/{mod,turns,fork,test_support}.rs` 中的 `crate::thread_db` 引用改为 `self::db` / `super::db`。
  - 将 `db.rs` 中原本因顶层暴露而设为 `pub(crate)` 的内部函数收紧为 `pub(super)`（仅保留需穿透给 `thread_store` 外使用的 `TranscriptScan` 为 `pub(crate)`）。
- [x] **Step 3: 在 `ThreadStore` 上新增零副作用只读扫描入口（TDD）**
  - 先在 `thread_store/mod.rs` 测试模块补充断言：
    1. 对不存在 `threads.db` 的空目录调用 `ThreadStore::scan_transcript_readonly` 后，`threads.db` / `-wal` / `-shm` 均不存在；
    2. 对仅存在未迁移 legacy `.jsonl` 的目录调用 `scan_transcript_readonly` 能正确返回 `TranscriptScan`，且绝不触发 `.jsonl -> SQLite` 懒迁移或创建 `threads.db`；
    3. 对已迁移 SQLite 数据库调用 `scan_transcript_readonly` 走 `db::open_read_only` + `db::scan` 并返回与原路径一致的结果。
  - 在 `ThreadStore` 实现 `pub(crate) fn scan_transcript_readonly(&self, thread_id: &str, keep_tail: usize) -> Result<Option<TranscriptScan>>`（或与 `lead_index.rs` 现有错误/返回签名对齐），复用 `db::scan` 与统一的 legacy `.jsonl` 流式只读扫描逻辑。

---

### Task 2: 收口 `lead_index.rs`，消除绕道与重复 `TranscriptScan`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead_index.rs`

- [x] **Step 1: 替换 `lead_index.rs` 对 `thread_db` 的直接调用**
  - 删除 `lead_index.rs` 中本地重复定义的 `TranscriptScan` 结构体与 `scan_legacy_log` 函数。
  - 改为使用 `crate::thread_store::TranscriptScan` 与 `ThreadStore::scan_transcript_readonly`（保持纯 stat 判定与无盘副作用语义不变）。
  - 检查 `lead_index.rs` 测试中若存在直接构造 `thread_db` 的夹具，改为通过 `ThreadStore` 公开/包内测试入口构造。
- [x] **Step 2: 确认无残留顶层 `thread_db` 引用并运行定向测试**
  ```bash
  rg 'crate::thread_db' yi-agent-rs/
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_db) | test(thread_store) | test(lead_index)'
  ```
- [x] **Step 3: 提交阶段 A**
  ```bash
  git add yi-agent-rs/crates/yi-agent-app-server/
  git commit -m "refactor(app-server): encapsulate thread_db inside thread_store and unify readonly scan"
  ```

---

### Task 3: 统一 `yi-agent-store` 事件名并集中 `Persisted* -> Ipc*` 转换

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/subscription.rs`

- [x] **Step 1: 统一 `RuntimeEvent::name`**
  - 在 `yi-agent-store/src/repository/mod.rs` 中将 `RuntimeEvent::name(&self) -> &'static str` 提升为 `pub(crate)`。
  - 在 `yi-agent-store/src/ipc/protocol.rs` 的 `ipc_event` 中直接调用 `event.event.name()`，删除重复的 `runtime_event_name` 函数。
- [x] **Step 2: 在 `ipc/protocol.rs` 集中实现 `From` 与具名投影 helper**
  - 先补充针对下列转换的字段级单元测试（校验字段保真、可选字段、`serde` 序列化线格式不变）：
    - `impl From<PersistedTask> for IpcTask`
    - `impl From<PersistedTaskDetail> for IpcTaskDetail`
    - `impl From<PersistedTaskSummary> for IpcTaskSummary`
    - `impl From<PersistedMailboxMessage> for IpcMailboxMessage`
    - `impl From<PersistedActiveLease> for IpcCancelLease`
    - `impl From<PersistedUnmergedDelivery> for IpcCancelDelivery`
    - `pub(crate) fn ipc_schedule(schedule: PersistedSchedule) -> IpcSchedule`（保留 RFC3339 格式化与丢弃 `state`）
    - `pub(crate) fn ipc_completed_child_report(...) -> IpcCompletedChildReport`（覆盖 `daemon.rs` 3 处重复手工构造）
  - 严禁修改任何 `Ipc*` 结构体的字段名、类型或 `serde(default / skip_serializing_if)` 属性。
- [x] **Step 3: 替换 `daemon.rs` 与 `subscription.rs` 中的散落手工构造**
  - 将约 18 处手工构造替换为 `Ipc*::from(...)` / `.into()` / `ipc_schedule` / `ipc_completed_child_report`。
- [x] **Step 4: 运行 `yi-agent-store` 定向与全 crate 测试**
  ```bash
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(ipc) | test(daemon) | test(protocol)'
  cd yi-agent-rs && just test-crate yi-agent-store
  ```
- [x] **Step 5: 提交阶段 B**
  ```bash
  git add yi-agent-rs/crates/yi-agent-store/
  git commit -m "refactor(store): deduplicate RuntimeEvent::name and centralize Persisted-to-Ipc conversions"
  ```

---

### Task 4: 绑定零变更核验与完整 CI 门禁

- [x] **Step 1: 验证 `*Wire` 与前端生成绑定零变更**
  ```bash
  git status --short desktop/src/lib/generated/
  cd yi-agent-rs && just bindings-diff-check
  ```
- [x] **Step 2: 格式化并运行分支快速门禁与完整 CI**
  ```bash
  cd yi-agent-rs && cargo fmt --all && just ci-fast
  cd yi-agent-rs && just ci
  ```
