# Superpowers Kanban：已完成/空闲会话释放并发槽位 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 `yi-agent-kanban-runner` 的全局并发槽位租约（`leases/slot-N.lock`）只对“真正在跑回合（`alive && idle != Some(true)`）”或受保护合并/启动中卡片保活，不再因为已完成或等待中的旧会话仍留在宿主内存热表（`loaded` + `idle: true`）而永久占死并发名额。

**Architecture:** 在 `Observation` 中新增向后兼容的可选字段 `idle: Option<bool>` 与判定方法 `holds_lease()`；在 `driver_observation::normalize` 中落盘宿主上报的 `idle`；在 `BoardService::reconcile_leases` 中改用 `observation.holds_lease()`，并在 `driver_step_with_loaded` 调度（`promote_merge_queue` / `next_launch`）前统一执行一次 `reconcile_leases(limit)`。

**Tech Stack:** Rust (`yi-agent-kanban-runner`), `serde`, `cargo nextest`, `just ci`。

**Spec:** `docs/superpowers/specs/2026-12-14-kanban-lease-idle-release-design.md`

---

### Task 1: 为 `Observation` 增加 `idle: Option<bool>` 与 `holds_lease()`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/observation.rs`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/observation.rs` (inline `#[cfg(test)]`)

- [ ] **Step 1: 在 `observation.rs` 中先写失败单测**

在 `observation.rs` 的 `#[cfg(test)] mod tests` 末尾新增测试：
- `holds_lease_releases_loaded_idle_session_but_keeps_busy_and_legacy_unknown`:
  - `alive: true, idle: Some(false)` → `holds_lease() == true`
  - `alive: true, idle: Some(true)` → `holds_lease() == false`
  - `alive: true, idle: None`（旧格式无 `idle` 字段）→ `holds_lease() == true`
  - `alive: false, idle: Some(false)` → `holds_lease() == false`
- `corrupt_idle_field_degrades_to_none_without_dropping_entry`:
  - JSON 中 `"idle": "bad"` 时整条 `Observation` 仍可反序列化成功且 `idle == None`。

- [ ] **Step 2: 运行单测确认编译失败（TDD 红灯）**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(holds_lease_releases_loaded_idle_session)'
```
预期：编译失败，提示 `Observation` 没有 `idle` 字段或 `holds_lease` 方法。

- [ ] **Step 3: 实现 `optional_bool`、`Observation.idle` 和 `Observation::holds_lease()`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/observation.rs`：
1. 仿照 `optional_string` 新增容错反序列化函数 `optional_bool`（非 bool 值降级为 `None`，不让坏字段毁掉整份 `observations.json`）。
2. 在 `Observation` 结构体上增加：
   ```rust
   /// 这一拍会话是否空闲（`true` = 已停下、没有活跃回合；`false` = 正在跑回合或等审批；
   /// `None` = 未加载或旧文件缺字段）。
   #[serde(
       default,
       skip_serializing_if = "Option::is_none",
       deserialize_with = "optional_bool"
   )]
   pub idle: Option<bool>,
   ```
3. 在 `impl Observation` 中增加：
   ```rust
   /// 这个会话此刻是否应占用一个全局并发槽位。
   ///
   /// 只有「仍在宿主内存里 **且** 不是已知空闲」才占槽：
   /// - `alive == false`：已卸载，不占槽；
   /// - `alive == true && idle == Some(true)`：仅留在热表里，没有活跃回合，不占槽；
   /// - `alive == true && idle == Some(false)`：正在跑回合或等审批，必须占槽；
   /// - `alive == true && idle == None`：旧观测缺 `idle` 字段，保守按占槽算。
   pub fn holds_lease(&self) -> bool {
       self.alive && self.idle != Some(true)
   }
   ```
4. 在 `ObservationFile::observe` 构造 `Observation` 时补上 `idle: None`（并更新 `observation.rs` 内所有字面量构造测试）。

- [ ] **Step 4: 运行 `observation` 模块测试确认绿灯**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(observation::tests)'
```
预期：全部通过。

---

### Task 2: 在 `driver_observation::normalize` 中落盘 `idle`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/driver_observation.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs` (如测试中有 `Observation { ... }` 字面量，补 `idle: None`)
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/driver_observation.rs`

- [ ] **Step 1: 在 `driver_observation.rs` 中补测试覆盖 `idle` 归一化**

在 `driver_observation.rs` 的测试中新增用例：
- `normalize_persists_idle_for_loaded_and_clears_for_not_loaded`:
  - 完整快照中 `thread-busy`（`idle: false`）落盘 `alive: true, idle: Some(false)`；
  - `thread-idle`（`idle: true`）落盘 `alive: true, idle: Some(true)`；
  - 未命中的 `thread-gone` 落盘 `alive: false, idle: None`。
- `normalize_persists_idle_for_legacy_host_facts`:
  - 旧宿主 `legacy` 报 `alive: true, idle: true` 时落盘 `idle: Some(true)`；`alive: false` 时落盘 `idle: None`。

- [ ] **Step 2: 修改 `driver_observation::normalize` 写入 `idle`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/driver_observation.rs`：
- `Some(loaded)` 命中分支：`idle: Some(fact.idle)`。
- `Some(loaded)` 未命中分支：`idle: None`。
- `None`（旧宿主）`Some(fact)` 分支：
  - `Some(alive)` 子分支：`idle: if alive { Some(fact.idle) } else { None }`。
  - `None`（缺显式 `reported_alive`）子分支：`idle: if fact.alive { Some(fact.idle) } else { None }`。
- `None`（旧宿主）`None`（本拍没提到）分支：`idle: None`。
- 同步补齐 `driver_observation.rs` 与 `cli.rs` 测试里的 `Observation { .. }` 字面量 `idle: None`。

- [ ] **Step 3: 运行 `driver_observation` 与 `cli` 测试**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(driver_observation::tests) | test(cli::tests)'
```
预期：全部通过。

---

### Task 3: 在 `BoardService` 中按 `holds_lease()` 对账租约并前置对账时机

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`

- [ ] **Step 1: 先在 `service.rs` 编写本次 bug 的回归测试（红灯）**

在 `service.rs` 的 `#[cfg(test)] mod tests` 中新增 3 条回归测试：
1. `done_card_with_loaded_idle_session_releases_its_slot_for_queued_card`:
   - `one_slot_only(&service)`，入队 `card-1`、`card-2`。
   - `card-1` 启动并绑定 `thread-1`，标记 `CardState::Done`。
   - 宿主通过 `driver_step_with_loaded` 上报 `thread-1` 为 `loaded` 且 `idle: true`（`sessions_running = Some(0)`）。
   - 断言：
     - `service.list()` 中 `card-1` 的 `session_observation` 仍是 `"loaded"`；
     - `card-1` 的租约已释放，本拍直接返回 `DriverAction::Launch { card_id: "card-2", .. }`。
2. `done_card_with_loaded_busy_session_still_keeps_its_slot_until_idle`:
   - `one_slot_only(&service)`，`card-1` 标 `Done` 但宿主上报 `thread-1` 为 `loaded` 且 `idle: false` → `card-2` 不能启动；
   - 下一拍宿主上报 `thread-1` 为 `loaded` 且 `idle: true` → 租约释放，`card-2` 立即启动。
3. `idle_done_card_does_not_block_merge_queue_promotion`:
   - `one_slot_only(&service)`，`card-1`（`Done`，`thread-1` 仍 `loaded` + `idle: true`）原本占着唯一槽位，`card-2` 处于 `MergeQueued`（已绑定真实 workdir 与空闲 `thread-2`）。
   - `driver_step_with_loaded` 先对账释放 `card-1` 的槽位，本拍成功返回 `card-2` 的合并续跑动作（`DriverAction::Resume`）。

- [ ] **Step 2: 运行新回归测试确认失败（红灯）**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(done_card_with_loaded_idle_session_releases_its_slot) | test(idle_done_card_does_not_block_merge_queue_promotion)'
```
预期：失败，因为当前 `reconcile_leases` 只看 `observation.alive` 且 `promote_merge_queue` 前未对账。

- [ ] **Step 3: 修改 `reconcile_leases` 与 `driver_step_with_loaded`**

在 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`：
1. 在 `reconcile_leases`（约 `:2186`）中将：
   ```rust
   Some(observation) => observation.alive,
   ```
   改为：
   ```rust
   Some(observation) => observation.holds_lease(),
   ```
   并同步更新模块顶部、`next_launch` 与 `reconcile_leases` 的中文注释，准确表达“租约按正在跑回合的活会话持有，仅加载但已空闲的会话不占槽”。
2. 在 `driver_step_with_loaded`（约 `:836`）中，在 `self.publish_activity(...)` 之后、`if !enabled` 之前调用：
   ```rust
   // 先把租约池与本拍观测对齐：已空闲/已退出的旧会话立即还槽（即便开关关闭或
   // 余量为 0 也不把槽位留给僵尸记录；重启后正在跑的会话也能在 budget=0 时补领）。
   self.reconcile_leases(limit);
   ```
3. 审视并更新既有单测中依赖 `loaded_input` 固定 `idle: true` 来代表“会话还在跑”的用例：
   - 新增辅助函数 `loaded_busy_input(ids: &[&str])`（构造 `idle: false`），保留 `loaded_input`（或明确语义为 `loaded_idle_input`）。
   - `kanban_observation_archived_card_still_holds_its_lease`（`:7373`）：该测试的意图是“报失败但会话仍在跑、随后归档的卡仍占槽”，把它的输入改为 `loaded_busy_input(&["thread-1"])`。
   - `kanban_observation_zero_budget_still_adopts_exactly_one_lease`（`:7497`）：该测试的意图是“全机跑满 `budget=0` 时重启补领正在跑的会话租约”，把它的输入改为 `loaded_busy_input(&["thread-1"])`。
   - `kanban_observation_corrupt_attempt_is_rejected_before_any_effect`（`:7537`）：把 `facts("thread-1", true, true)` 改为 `facts("thread-1", false, true)`（会话仍在跑时坏 journal 不得提前释放租约）。
   - 检查 `a_live_session_keeps_its_slot_even_after_the_card_is_done`（`:7701`）：它本身传的是 `facts("thread-1", false, true)`（`idle: false`），语义完全吻合，无需改动。

- [ ] **Step 4: 跑完 `yi-agent-kanban-runner` 全量单测**

```bash
cd yi-agent-rs && just test-crate yi-agent-kanban-runner
```
预期：所有测试通过，无失败、无编译警告。

---

### Task 4: 格式化、全量 CI 自检与进度文档

**Files:**
- Modify: `docs/project-management/` 下对应看板模块文档（如有对应条目则同步）

- [ ] **Step 1: 运行格式化与受影响测试**

```bash
cd yi-agent-rs && cargo fmt --all && just test-affected
```
预期：全部通过。

- [ ] **Step 2: 运行完整 `just ci`**

```bash
cd yi-agent-rs && just ci
```
预期：全部门禁绿灯。

- [ ] **Step 3: 核对 git diff 与提交规范**

确认无多余改动、无 `Co-Authored-By`、commit message 符合 conventional commits（如 `fix(kanban-runner): release concurrency leases for idle sessions`）。
