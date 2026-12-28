# 第三批重构（卡 2）：会话数据库双接口合一与 Store DTO 转换收口设计

> **状态**：待实施  
> **前置依赖**：
> - `2026-12-28-batch2-backend-storage-convergence-design-2026-12-28-batch2-backend-storage-convergence`（触碰 `yi-agent-store/src/repository/mod.rs`）
> - `2026-12-28-batch2-cross-end-dedup-design-2026-12-28-batch2-cross-end-dedup`（触碰 `yi-agent-app-server/src/thread_store/mod.rs`）  
> **关联调研**：全仓 Overdesign 调研 · 第三批候选 #3（收窄版）与 #4

---

## 1. 背景与问题

经过代码级核查，第三批原本的两项候选（“双层数据转换模型收口”与“会话数据库双接口合一”）存在明确的真实收益点与硬约束边界：

1. **会话数据库双接口与外部绕道（高收益）**：
   - `yi-agent-app-server/src/thread_db.rs`（1485 行）在 `lib.rs` 中暴露为 `pub(crate) mod thread_db`，与 `thread_store/` 并列。
   - `lead_index.rs` 是全仓唯一绕过 `ThreadStore` 直接调 `crate::thread_db::open_read_only` / `crate::thread_db::scan` 的生产模块，且重复定义了与 `thread_db::TranscriptScan` 同形的 `lead_index::TranscriptScan` 及本地 `scan_legacy_log`。
2. **`yi-agent-store` 中 `Persisted*` → `Ipc*` 转换散落与事件名重复（高收益）**：
   - `repository/mod.rs:237` 的 `RuntimeEvent::name` 与 `ipc/protocol.rs:858` 的 `runtime_event_name` 维护了两份完全相同的字符串映射。
   - `ipc/daemon.rs` 与 `ipc/subscription.rs` 中约 18 处手工逐字段构造 `IpcTask`、`IpcTaskDetail`、`IpcTaskSummary`、`IpcMailboxMessage`、`IpcCancelLease`、`IpcCancelDelivery`、`IpcCompletedChildReport` 等 DTO，而源/目标类型均在 `yi-agent-store` 本地 crate 内，不受 Rust orphan rule 限制。
3. **`app-server` 的 `*Wire` 类型（必须克制）**：
   - 23 个 `*Wire` 中绝大多数源类型位于 `yi-agent-core` / `yi-agent-runtime` / `yi-agent-tools`（均不依赖 `ts-rs`），受 orphan rule、serde 线格式差异（`RetryCause`、`Decision`）和隐私/投影职责（`ModelEntryView`、`EffectiveModel`、`ProcessStatusView`）约束，不能强行合并。
   - 仅有的同 crate 候选 `ThreadModeWire` 删除会牵动 `ts-rs` 导出与等价测试，收益极低，本批明确保留以实现零绑定扰动。

---

## 2. 目标与 Non-Goals

### 目标（In Scope）

1. **收口 `thread_db` 到 `thread_store` 内部**：
   - 将 `thread_db.rs` 迁入 `thread_store/db.rs`（移除 `lib.rs` 中的 `pub(crate) mod thread_db`），收紧内部可见性为 `pub(super)` / `pub(crate)`。
   - 在 `ThreadStore` 上提供单一 `pub(crate)` 只读有界扫描入口（如 `scan_transcript_readonly(thread_id, keep_tail)`），统一处理 legacy `.jsonl` 流式扫描与 SQLite 只读扫描。
   - 收口 `lead_index.rs`：删除本地重复的 `TranscriptScan`、`scan_legacy_log` 和所有 `crate::thread_db` 直接调用，改为调用 `ThreadStore::scan_transcript_readonly`。
2. **收口 `yi-agent-store` 内部 `Persisted*` → `Ipc*` 转换**：
   - 统一 `RuntimeEvent::name` 与 `runtime_event_name` 为单一权威实现（将 `RuntimeEvent::name` 提为 `pub(crate)`，删除 `ipc/protocol.rs::runtime_event_name`）。
   - 在 `yi-agent-store/src/ipc/protocol.rs` 集中提供 `From<Persisted*>`（或具名转换 helper）覆盖同构与字段映射类型，替换 `daemon.rs` / `subscription.rs` 中的散落手工构造。

### Non-Goals（明确不做）

1. **不删除 `app-server/src/protocol.rs` 与 `protocol_responses.rs` 中的 `*Wire` / `*View` 类型**（包括 `ThreadModeWire`），不向 `yi-agent-core` / `yi-agent-runtime` / `yi-agent-tools` 引入 `ts-rs`，不改变 `desktop/src/lib/generated/*.ts` 任何文件。
2. **不修改 `Ipc*` 公开线协议类型名、字段名与 `serde(default / skip_serializing_if)` 兼容属性**（受 `contracts/fixtures/ipc-protocol.json`、`typed_client.rs`、`app-server`、`yi-agent` 约束）。
3. **不把 `thread_store` 下沉出 `yi-agent-app-server`**（遵循 `batch2-cross-end-dedup` 既定边界）。
4. **不把 `thread_db.rs` 的 1485 行 SQL 平铺进 `thread_store/mod.rs`**；保持 `ThreadDb` 为 `thread_store::db` 私有协作对象，仅收口对外读模型入口。

---

## 3. 详细设计

### 3.1 `thread_db` 私有化与 `ThreadStore` 统一只读扫描

涉及文件：
- `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs` → 迁至 `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/db.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs`（及 `turns.rs`、`fork.rs`、`test_support.rs` 中 `crate::thread_db` 引用更新为 `super::db`）
- `yi-agent-rs/crates/yi-agent-app-server/src/lead_index.rs`

关键不变量（严禁破坏）：
1. **只读路径零磁盘副作用**：`ThreadStore::scan_transcript_readonly` 在 `threads.db` 不存在时绝不创建数据库文件，也不触发 `.jsonl -> SQLite` 懒迁移，不产生 WAL/SHM 文件。判定顺序保持与现有 `lead_index.rs` 一致（先纯 stat 检查存在性；存在未迁移 legacy `.jsonl` 时走流式只读扫描；已迁移走 `db::open_read_only` + `db::scan`）。
2. **单一权威 `TranscriptScan`**：由 `thread_store` 导出 `pub(crate) use db::TranscriptScan;`（或定义在 `thread_store/db.rs` 并由 `thread_store` 透出），删除 `lead_index.rs` 中的重复结构体与 `scan_legacy_log`。
3. **既有测试保留完整覆盖**：`thread_db.rs` 内的只读无副作用测试（`open_read_only` 无 WAL/有 WAL、`immutable=1`、bounded `scan`）随文件迁移到 `thread_store/db.rs` 并继续运行；`lead_index.rs` 测试通过新入口验证相同行为。

### 3.2 `yi-agent-store` DTO 转换收口与事件名去重

涉及文件：
- `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs`
- `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- `yi-agent-rs/crates/yi-agent-store/src/ipc/subscription.rs`

收口清单：
1. **事件名单一真源**：将 `repository/mod.rs` 的 `RuntimeEvent::name(&self) -> &'static str` 可见性设为 `pub(crate)`，`ipc/protocol.rs::ipc_event` 直接调用 `event.event.name()`，删除重复的 `runtime_event_name`。
2. **在 `ipc/protocol.rs` 集中实现 `From`**：
   - `impl From<PersistedTask> for IpcTask`
   - `impl From<PersistedTaskDetail> for IpcTaskDetail`
   - `impl From<PersistedTaskSummary> for IpcTaskSummary`
   - `impl From<PersistedMailboxMessage> for IpcMailboxMessage`
   - `impl From<PersistedActiveLease> for IpcCancelLease`
   - `impl From<PersistedUnmergedDelivery> for IpcCancelDelivery`
3. **具名投影 helper**（结构不同或需格式化，避免滥用 `From`）：
   - `ipc_schedule(PersistedSchedule) -> IpcSchedule`（含 RFC3339 时间格式化、丢弃 `state`）
   - `ipc_completed_child_report(...) -> IpcCompletedChildReport`（收口 `daemon.rs` 中 3 处重复手工构造）
4. **替换调用点**：将 `daemon.rs` 与 `subscription.rs` 中的散落手工构造全部替换为 `.into()` / `Ipc*::from(...)` / 具名 helper；保留既有 `ipc_event` 与 `ipc_trace_row` 风格。

---

## 4. 验收标准

1. `yi-agent-app-server/src/thread_db.rs` 不再存在；全仓（含测试）无 `crate::thread_db` 顶层引用；`lead_index.rs` 仅通过 `ThreadStore` 读会话且无重复 `TranscriptScan`。
2. `yi-agent-store/src/ipc/protocol.rs` 不再存在 `runtime_event_name` 副本；`daemon.rs` 与 `subscription.rs` 不再散落手工逐字段构造已收口的 `Ipc*` 类型。
3. `desktop/src/lib/generated/` 零变更，`just bindings-diff-check` 通过。
4. 定向测试通过：
   - `cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_db) | test(thread_store) | test(lead_index)'`
   - `cargo nextest run --all-features -p yi-agent-store -E 'test(ipc) | test(daemon) | test(protocol)'`
5. `cd yi-agent-rs && cargo fmt --all && just ci-fast` 与合并前 `just ci` 全绿。
