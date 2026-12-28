# 第三批重构（卡 3）：看板合并状态机降层设计

> **状态**：待实施  
> **前置依赖**：`2026-12-28-batch2-kanban-plugin-dedup-design-2026-12-28-batch2-kanban-plugin-dedup`（该卡删除 `kanban-runner/src/file_lock.rs` 并迁移 `merge_lock.rs`/`operations.rs` 到 `yi_agent_paths::flock`）  
> **关联调研**：全仓 Overdesign 调研 · 第三批候选 #5

---

## 1. 背景与问题

看板合并队列现由 `merge_queue.rs`（1,808 生产行）、`merge_attempt.rs`（352 生产行）与 `merge_lock.rs`（250 生产行）三层拼装而成，存在以下结构性问题与隐患：

1. **锁与记录操作分散，锁纪律未集中约束**：
   - `merge_attempt` 与 `merge_lock` 各自暴露底层读写/清理函数，调用方需手动维持 `plugin.lock -> lease -> merge.lock -> board.lock` 顺序和放门顺序。
   - **摸底发现的真实隐患 #1**：`settle_standalone_merge`、`settle_resume_merge`、`mark_merge_uncertain`、`release_dispatch_resources`、`release_settled_merge_gate` 在 `with_board` 之外裸写/裸删 `merge_attempt`（如 `merge_queue.rs:146,208,388,401,1403,1591`），当 IPC `merge_recover` 并发到达时存在竞态风险。
   - **摸底发现的真实隐患 #2**：`settle_pending_attempt_on_startup`（`merge_queue.rs:1637`）调用 `clear_if_matches(...)?` 后忽略返回的 `bool`，直接无条件 `clear_holder`（`:1672-1677`），违反“确认归属再清 holder”的不变量。
2. **独立合并卡与实现卡 resume merge 双分支重复大量骨架**：
   - `PendingKind::LaunchForMerge` 与 `PendingKind::ResumeForMerge`、`dispatch_standalone` 与 `dispatch_resume`、`settle_standalone_merge` 与 `settle_resume_merge` 在 attempt 构造写入、`with_board` 提交、gate 回滚、`Pending -> Accepted` 结算、资源释放和放门判据上高度同构。
3. **普通 `next_launch` 路径残留历史 merge 分支**：
   - `service/driver_step.rs:262-290` 与 `service/launch.rs:114-117` 存在 `CardKind::Merge` / `is_merge` 在普通 `next_launch` 路径上的处理，需核实是否可达并清理或收口，避免绕过 `merge_gate` / `attempt` 安全门。

---

## 2. 目标与 Non-Goals

### 目标（In Scope）

1. **引入单一 `MergeJournal` 状态机 API**：统一封装 `merge.lock`、`merge.lock.holder`、`merge.attempt.json` 的读取、写入、CAS、阶段转换与放门清理，把锁顺序与放门顺序内化为 API 契约。
2. **统一 `merge_queue.rs` 两条合并路径的共享骨架**：抽取 `PendingMergeAction` + `MergeMode::{Standalone, Resume}`，收口 `PendingKind::LaunchForMerge` / `ResumeForMerge` 及公共提交/结算/释放阶段，仅保留真正的模式差异。
3. **修复摸底发现的两处锁纪律/恢复隐患**：
   - 所有 `merge_attempt` 的写/删/阶段迁移均通过 `MergeJournal` 在既定锁纪律下执行，消除与 `merge_recover` 的竞态窗口。
   - 修正 `settle_pending_attempt_on_startup`，仅在 `clear_if_matches` 返回 `true` 时才 `clear_holder`。
4. **核查并收口 `driver_step.rs` / `launch.rs` 中 `next_launch` 路径上的 `CardKind::Merge` 分支**。

### Non-Goals（明确不做）

1. **不把 `merge.lock`、`merge.lock.holder`、`merge.attempt.json` 物理合并成单个文件**：
   - `holder` 表示“进程持有 flock”，崩溃后可由 pid 死亡触发 `Reclaimed` 自动接管且不在 `board.lock` 内写；
   - `attempt` 表示“可能已向宿主投递合并”，`Pending` 崩溃必须保守阻塞，在 `with_board` 内写；
   - 物理合并成单文件会混淆两种语义并破坏旧版孤儿 holder 兼容。
2. **不删除或削弱 `operations.rs` 幂等账本**：`board.next_launch`、`enqueue_prequeued`、`enqueue_merge` 非自然幂等，且看板 UI 依赖 `board.operation`；账本 TTL / prune 另案处理。
3. **不重做 `FileLock` 抽象**：本卡基于 `batch2-kanban-plugin-dedup` 迁移完成后的 `yi_agent_paths::flock`。
4. **不改变 `BoardService` 对外 RPC 签名与 `merge.attempt.json` v1 落盘格式**（保证升级无缝恢复）。

---

## 3. 详细设计

### 3.1 `MergeJournal` 状态机 API

新增 `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_journal.rs`（或收敛 `merge_attempt.rs` + `merge_lock.rs` 为子模块，由 `MergeJournal` 作为唯一对 `service/` 暴露的入口）：

- **底层文件不变**：继续操作 `<state_dir>/merge.lock`、`merge.lock.holder`、`merge.attempt.json`（v1 schema 完全兼容）。
- **锁顺序契约（写进模块文档与方法签名）**：
  - 全链路严格遵循 `plugin.lock -> lease -> merge.lock -> board.lock`；
  - `Inner` 内存互斥锁内严禁磁盘 I/O 或文件锁获取；
  - 放门顺序严格遵循：`CAS 删除 attempt` → 短锁取出 `merge_gate`/`lease` → 仍持 gate 时 `clear_holder_if_matches` → 锁外 drop gate/lease → 清卡片 detail。
- **核心操作收口**：
  - `acquire_gate(card_id)`：封装 `merge_lock::acquire_with_holder` 与旧 holder 严格读/回收。
  - `record_pending_in_board(&mut board, record)`：必须在 `with_board` 闭包内、保存 board 之前调用，保证“不会卡在 `Running` 却无 attempt”。
  - `promote_to_accepted(card_id, action_id, thread_id)` / `mark_uncertain(card_id, action_id, reason)`：在 `with_board`（或持有对应锁纪律）下执行，消除与并发 `merge_recover` 的竞态。
  - `release_if_matches(card_id, action_id, gate)`：仅当 `clear_if_matches` 返回 `true` 时才 `clear_holder_if_matches`（一并修复 `settle_pending_attempt_on_startup` 忽略 `bool` 的漏洞）。
  - `recover_on_startup(...)` / `recover_online(...)` / `recover_offline(...)`：统一收口恢复入口，保留全部不变量（`Uncertain` 必须显式恢复、归档/purge 不擦除 attempt、旧版孤儿 holder 阻断）。

### 3.2 `PendingMergeAction` 与 `MergeMode`

位置：`yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs` 与 `service/mod.rs`

```rust
pub(crate) enum MergeMode {
    Standalone,
    Resume(ResumeLedger),
}

pub(crate) struct PendingMergeAction {
    pub action_id: String,
    pub card_id: String,
    pub merge_queued_at: u64,
    pub expected_workdir: PathBuf,
    pub thread_id: Option<String>,
    pub mode: MergeMode,
    // source / base / target_tree 等公共派发上下文
}
```

- 将 `PendingKind::LaunchForMerge` 与 `PendingKind::ResumeForMerge` 收口为 `PendingKind::Merge(PendingMergeAction)`。
- **统一公共阶段**：
  1. `commit_merge_dispatch`：在同一次 `with_board` 中完成前置模式校验（`Resume` 保留强 CAS：`state == MergeQueued` + `thread_id`/`workdir`/`merge_queued_at` 精确匹配）、`MergeJournal::record_pending_in_board`、置 `Running` 并清 `merge_queued_at`。
  2. `settle_merge_dispatch`：统一校验 `action_id`/`card_id`、成功时经 `MergeJournal` 升为 `Accepted`（`Standalone` 要求 `result.thread_id` 非空，否则 `Uncertain`；`Resume` 要求 `thread_id` 匹配）。
  3. 失败分流显式按 `MergeMode` 分支：
     - `Standalone`：释放本次资源；
     - `Resume`：`busy` 安全退回 `MergeQueued` 并保留原 `merge_queued_at`；`thread_not_found`/`workdir_missing`/`restore_failed`/`delivery_failed` 转 `NeedsYou`；未知错误转 `Uncertain`。
  4. `release_dispatch_resources` 与 `release_settled_merge_gate` / `can_release_merge`：共用一套放门逻辑，不再按两种 merge 重复实现。

### 3.3 `next_launch` 中残留 `CardKind::Merge` 分支核查

- 先检索全仓所有创建或迁移 `CardKind::Merge` 卡片的路径（`board.rs`、`inbox.rs`、`cli.rs`、`service/`、`tests/`）。
- 若确认生产路径不可能产生 `Queued + CardKind::Merge`（正常 `add-merge` 均进入 `MergeQueued`），清理 `driver_step.rs:262-290` 与 `launch.rs:114-117` 中的孤立 merge 分支（并确保 `next_launch` 不会认领 `CardKind::Merge`）；若存在历史兼容数据可能进入该状态，则显式纳入 `MergeJournal` 保护并加回归测试，绝不允许绕过 `merge_gate`。

---

## 4. 验收标准

1. `service/merge_queue.rs` 不再直接裸调 `merge_attempt::save` / `clear_if_matches` 或 `merge_lock::clear_holder_if_matches`，全部经 `MergeJournal` 收口。
2. `PendingKind::LaunchForMerge` 与 `ResumeForMerge` 已合并为统一 `PendingMergeAction` + `MergeMode`，重复的提交/结算/放门代码消除。
3. 新增回归测试覆盖：
   - `settle_pending_attempt_on_startup` 在 CAS 返回 `false` 时绝不清 holder；
   - `merge_recover` 与结算路径并发执行时不会破坏锁顺序或错删 attempt；
   - `Standalone` 与 `Resume`（含 `busy` 保序退队、绑定错交 `NeedsYou`、无 thread 转 `Uncertain`）全路径行为与原逻辑一致。
4. `cargo nextest run --all-features -p yi-agent-kanban-runner` 全绿。
5. `cd yi-agent-rs && cargo fmt --all && just ci-fast` 与合并前 `just ci` 全绿。
