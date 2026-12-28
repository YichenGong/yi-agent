# 第三批重构（卡 3）：看板合并状态机降层实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在保留 3 个底层文件（`merge.lock`、`merge.lock.holder`、`merge.attempt.json` v1）与 `operations.rs` 幂等账本的前提下，引入单一 `MergeJournal` 状态机 API 统一锁顺序与放门顺序、修复两处锁纪律/恢复隐患，并把 `merge_queue.rs` 的 `Standalone`/`Resume` 双分支合并为统一 `PendingMergeAction` + `MergeMode`。

**Architecture:** 新增 `merge_journal.rs` 作为 `service/` 操作合并锁与 attempt 记录的唯一入口，将“持锁顺序 `plugin.lock -> lease -> merge.lock -> board.lock`”“`with_board` 内写 attempt”“`clear_if_matches` 返回 `true` 才 `clear_holder`”固化为类型与方法契约；随后在 `service/merge_queue.rs` 收口 `PendingKind::Merge(PendingMergeAction)` 并核查清理 `driver_step.rs`/`launch.rs` 中残留的 `CardKind::Merge` 分支。

**Spec:** `docs/superpowers/specs/2026-12-29-batch3-kanban-merge-state-machine-design.md`

---

### 文件清单

- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_journal.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_lock.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`
- Check / Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs`
- Check / Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/launch.rs`

---

### Task 1: 基线测试与两处隐患的回归测试复现（TDD）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`（测试模块）

- [ ] **Step 1: 跑通当前 crate 全量测试作为基线**
  ```bash
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner
  ```
- [ ] **Step 2: 编写两处隐患的回归测试**
  1. `settle_pending_attempt_on_startup` 当 `merge.attempt.json` 已被另一 action_id/card_id 替换（`clear_if_matches` 返回 `false`）时，绝不能清除 `merge.lock.holder`。
  2. 结算阶段（`promote_to_accepted` / `mark_uncertain` / `release_if_matches`）与并发 `merge_recover` 竞争时，attempt 的状态迁移与清理均经受控锁路径执行，不会错删他卡 attempt 或违反锁顺序。
- [ ] **Step 3: 运行新增测试确认问题复现（红灯）**
  ```bash
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(startup) | test(recover)'
  ```

---

### Task 2: 实现 `MergeJournal` 状态机 API 并收紧底层模块暴露

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_journal.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_lock.rs`

- [ ] **Step 1: 设计并实现 `MergeJournal`**
  - 底层继续读写 `<state_dir>/merge.lock`、`merge.lock.holder`、`merge.attempt.json`（v1 schema 100% 兼容）。
  - 在模块顶部明确注释锁顺序契约：`plugin.lock -> lease -> merge.lock -> board.lock`；`Inner` 互斥锁内严禁磁盘 I/O 或文件锁。
  - 提供统一方法：
    - `acquire_gate(&self, card_id: &str)`：封装 `merge_lock::acquire_with_holder` 与旧 holder 严格读/回收。
    - `record_pending_in_board(&self, _board_guard_witness, record)`：显式要求在 `with_board` 内、保存 board 前写入 `Pending` attempt。
    - `promote_to_accepted_in_board(...)` / `mark_uncertain_in_board(...)`：统一纳入 `with_board`（或受控锁路径）执行，消除裸写 attempt 与 `merge_recover` 的竞态。
    - `release_if_matches(&self, card_id, action_id, gate)`：仅当 `clear_if_matches` 返回 `true` 时才调用 `clear_holder_if_matches`，并固化放门顺序（CAS 删 attempt -> 持 gate 清 holder -> 返回后在锁外 drop gate/lease）。
    - `read_attempt` / `recover_on_startup` / `recover_online` / `recover_offline` 辅助方法：保留 `Uncertain` 必须显式恢复、归档/purge 不擦除 attempt、旧版孤儿 holder 阻断等全部不变量。
- [ ] **Step 2: 为 `MergeJournal` 补充单元测试**
  - 覆盖：CAS 返回 `false` 不清 holder、v1 attempt 反序列化兼容、旧版孤儿 holder 阻断、`Reclaimed` 自动接管。
- [ ] **Step 3: 运行 `merge_journal` / `merge_attempt` / `merge_lock` 单测**
  ```bash
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(merge_journal) | test(merge_attempt) | test(merge_lock)'
  ```
- [ ] **Step 4: 提交本阶段进度**
  ```bash
  git add yi-agent-rs/crates/yi-agent-kanban-runner/src/
  git commit -m "refactor(kanban): introduce MergeJournal state machine API"
  ```

---

### Task 3: 收口 `merge_queue.rs` 双分支为 `PendingMergeAction` + `MergeMode`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`

- [ ] **Step 1: 合并 `PendingKind::LaunchForMerge` 与 `ResumeForMerge`**
  - 引入 `MergeMode::{Standalone, Resume(ResumeLedger)}` 与 `PendingMergeAction`。
  - 在 `service/mod.rs` 与 `service/merge_queue.rs` 中将双 `PendingKind` 替换为 `PendingKind::Merge(PendingMergeAction)`。
- [ ] **Step 2: 抽取公共提交、结算与放门阶段，全部经 `MergeJournal` 执行**
  - `commit_merge_dispatch`：在单次 `with_board` 内执行前置校验（`Resume` 保留强 CAS：`state == MergeQueued` + `thread_id`/`workdir`/`merge_queued_at` 精确匹配）、`MergeJournal::record_pending_in_board`、置 `Running` 并清 `merge_queued_at`。
  - `settle_merge_dispatch`：统一校验 `action_id`/`card_id`，成功时经 `MergeJournal::promote_to_accepted_in_board` 升为 `Accepted`（`Standalone` 校验 `thread_id` 非空，否则 `Uncertain`；`Resume` 校验 `thread_id` 匹配）。
  - 失败分流按 `MergeMode` 显式处理：`Standalone` 释放资源；`Resume` 的 `busy` 退回 `MergeQueued` 并保留原 `merge_queued_at`，绑定/投递错误转 `NeedsYou`，未知错误转 `Uncertain`。
  - `release_dispatch_resources`、`release_settled_merge_gate`、`settle_pending_attempt_on_startup` 全部切到 `MergeJournal::release_if_matches`，彻底消除 `service/merge_queue.rs` 对 `merge_attempt::*` / `merge_lock::*` 的裸调。
- [ ] **Step 3: 运行 `yi-agent-kanban-runner` 全量测试确认 Task 1 红灯全部转绿**
  ```bash
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner
  ```
- [ ] **Step 4: 提交本阶段进度**
  ```bash
  git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service/
  git commit -m "refactor(kanban): unify standalone and resume merge paths via MergeJournal"
  ```

---

### Task 4: 核查并收口 `driver_step.rs` / `launch.rs` 中的 `CardKind::Merge` 残留分支

**Files:**
- Check / Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs`
- Check / Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/launch.rs`

- [ ] **Step 1: 全仓检索 `CardKind::Merge` 与 `is_merge` 的产生和流转路径**
  ```bash
  rg 'CardKind::Merge|is_merge' yi-agent-rs/crates/yi-agent-kanban-runner/
  ```
- [ ] **Step 2: 依据可达性核查结果收口分支**
  - 若确认生产路径中 `CardKind::Merge` 仅进入 `MergeQueued`、绝不经普通 `Queued` 队列流转：清理 `driver_step.rs:262-290` 与 `launch.rs:114-117` 中的孤立 merge 分支，并在普通 `next_launch` 认领条件中显式排除 `CardKind::Merge`（配单测断言普通 `next_launch` 不认领 `CardKind::Merge`）。
  - 若存在历史兼容数据确实可进入该分支：将其显式纳入 `MergeJournal` 保护并补充回归测试，确保不存在绕过 `merge_gate` / `attempt` 的路径。
- [ ] **Step 3: 确认 `operations.rs` 未被削弱且测试全绿**
  ```bash
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner
  ```
- [ ] **Step 4: 提交本阶段进度**
  ```bash
  git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service/
  git commit -m "refactor(kanban): close legacy CardKind::Merge branch in next_launch path"
  ```

---

### Task 5: 最终门禁验证

- [ ] **Step 1: 核查 `service/merge_queue.rs` 无绕过 `MergeJournal` 的底层调用**
  ```bash
  rg 'merge_attempt::|merge_lock::' yi-agent-rs/crates/yi-agent-kanban-runner/src/service/
  ```
- [ ] **Step 2: 格式化并运行分支快速门禁与完整 CI**
  ```bash
  cd yi-agent-rs && cargo fmt --all && just ci-fast
  cd yi-agent-rs && just ci
  ```
