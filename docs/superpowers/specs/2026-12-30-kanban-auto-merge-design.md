# 看板自动合并（AutoMerge）开关设计

- 日期：2026-12-30
- 作用域：`yi-agent-kanban-core`、`yi-agent-kanban-runner`、`yi-agent-app-server`、`desktop`

## 1. 背景与目标

当前看板工作流中，实现卡完成开发后进入「待合并（`AwaitingMerge`）」列，需要用户手动点击合并（触发 `merge_request`）才进入「合并队列（`MergeQueued`）」，由 daemon 依次派发合并回合。

本次需求在全局看板设置（「设置 -> 看板」Tab）中新增一个 **AutoMerge（中文界面称「自动合并」）** 开关：
- **默认关闭（`false`）**：流程与现有行为完全一致，卡片停留在 `AwaitingMerge`，由用户手动加入合并队列。
- **打开（`true`）**：daemon 在推进周期中自动将所有处于 `AwaitingMerge` 状态的卡片（含打开开关前已存在的待合并卡片）加入合并队列（`MergeQueued`）。
- **尊重手动取消**：在自动合并开启期间，若用户对某张处于 `MergeQueued` 的卡片执行「取消合并（`merge_cancel`）」退回 `AwaitingMerge`，daemon 不再自动将该卡重新拉回合并队列；用户仍可随时手动点击合并，或者卡片重新进入 `Running` 开发后再回到 `AwaitingMerge` 时恢复自动入队。

## 2. 架构与存储选型

将 `auto_merge: bool` 存储在现有全局看板配置文件 `~/.yi-agent/.../superpowers-kanban.toml`（对应 `yi-agent-kanban-core::calendar::ConcurrencyCalendar`）中：
- 与「设置 -> 看板」Tab 的其他设置（`default_max_tasks`、`windows`）保持同一数据源、同一套 `kanban/settingsRead` / `kanban/settingsWrite` RPC 以及同一套原子落盘机制（`save_global_in`）。
- `BoardService::calendar()` 在每次 `driver_step` 中本就读取该文件，新增 `auto_merge` 不引入额外磁盘 I/O，也不需要重启 daemon 即可生效。

## 3. 详细设计

### 3.1 配置与卡片模型（`yi-agent-kanban-core`）

#### 全局配置：`calendar.rs`
1. `ConcurrencyCalendar` 新增字段：
   - `pub auto_merge: bool`（`Default` 为 `false`）。
2. TOML 序列化与反序列化：
   - `CalendarFile` 新增 `#[serde(default)] auto_merge: bool`（兼容不含该键的既有配置文件，缺省为 `false`）。
   - `to_toml()` 写出 `auto_merge = true` / `auto_merge = false`。
   - `load_merged_in()` 从全局层读取 `auto_merge: global.auto_merge`（与 `default_max_tasks`、`windows` 保持一致，项目层不覆盖）。
3. JSON 协议与校验：
   - `settings_json()` 新增 `"auto_merge": self.auto_merge`。
   - `from_settings_json()` 解析可选 `auto_merge`：缺失或 `null` 时默认 `false`；传入非布尔值返回 `SettingsError("auto_merge must be a boolean")`。
   - `from_global_patch_json()` 解析可选 `auto_merge`：传入布尔值则更新；缺失或 `null` 时保留 `self.auto_merge`（保证旧版前端不传该字段时不会覆盖现有配置）；传入非布尔值返回 `SettingsError("auto_merge must be a boolean")`。

#### 卡片模型：`card.rs`
1. `Card` 新增字段：
   ```rust
   #[serde(default, skip_serializing_if = "is_false")]
   pub auto_merge_opt_out: bool,
   ```
   - 旧 `board.json` 无此字段时反序列化默认为 `false`。
   - 为 `false` 时不序列化，避免污染既有 JSON 快照。
2. 生命周期与状态联动（在 `yi-agent-kanban-runner` 中维护）：
   - `merge_cancel`（从 `MergeQueued` 退回 `AwaitingMerge`）：设置 `card.auto_merge_opt_out = true`。
   - `merge_request`（用户手动请求合并）：清除 `card.auto_merge_opt_out = false`。
   - `set_state` 将卡片置为 `CardState::Running`（重新开始开发）：清除 `card.auto_merge_opt_out = false`。

### 3.2 自动入队调度（`yi-agent-kanban-runner`）

在 `BoardService::driver_step_with_loaded`（`service/driver_step.rs`）中：
1. 将原本的 `let limit = self.calendar().limit_at(chrono::Local::now());` 改为先保留 `let calendar = self.calendar();`，再取 `let limit = calendar.limit_at(chrono::Local::now());`，本拍零额外读盘。
2. 在 `if !enabled { return Ok(None); }` 检查之后、`promote_merge_queue` 之前：
   - 若 `calendar.auto_merge` 为 `true`，调用 `self.enqueue_auto_merges()`。
3. `enqueue_auto_merges()` 行为（放在 `service/merge_queue.rs`）：
   - **只读快路径**：先用 `persist::load_board_strict` 读取 `board.json`（读失败仅记录日志并返回，不阻断本拍）。检查是否存在 `card.state == CardState::AwaitingMerge && !card.auto_merge_opt_out` 的卡片；若不存在则直接返回，避免每拍空转写盘。
   - **加锁落盘**：进入 `persist::with_board` 再次筛选所有 `card.state == CardState::AwaitingMerge && !card.auto_merge_opt_out` 的卡片，按 `(card.order, card.id)` 排序（与看板展示顺序一致），使用同一个 `now = chrono::Local::now()` 依次执行：
     - `board.transition(&id, CardState::MergeQueued)`
     - `card.mark_merge_queued(now)`（在 `cmp_merge_queue_order` 下同时间戳按 `(order, id)` 保持确定性 FIFO 顺序）。
4. **同拍即派发**：`enqueue_auto_merges()` 执行完毕后，同一拍紧接着进入 `promote_merge_queue`，若当前有并发余量且无进行中合并，队首卡片将立即被派发合并。
5. **边界保障**：
   - `auto_merge == false` 时完全不调用 `enqueue_auto_merges()`，现有手动流程零变化。
   - 看板总开关 `superpowers_kanban` 关闭（`!enabled`）时提前返回，不自动入队。
   - 并发上限为 `0`（`budget == 0`）时，自动合并仍可将 `AwaitingMerge` 卡片排入 `MergeQueued` 等待，但 `promote_merge_queue` 仍受 `budget > 0` 约束不会派发，避免超发并发。

### 3.3 RPC 接口（`yi-agent-app-server`）

在 `crates/yi-agent-app-server/src/rpc/kanban/mod.rs`：
- `settings_payload()` 返回的 JSON 对象新增 `"auto_merge": calendar.auto_merge`。
- `kanban/settingsWrite` 保持现有结构，透传 `req.params` 给 `ConcurrencyCalendar::from_global_patch_json()`，自动校验并原子保存，并在应答中回传最新 `auto_merge`。

### 3.4 前端设置页（`desktop`）

1. **纯数据层（`desktop/src/lib/kanbanSettings.ts`）**：
   - `KanbanConcurrencySettings` 与 `KanbanSettingsDraft` 新增 `auto_merge: boolean`。
   - `parseKanbanSettings(raw)`：`auto_merge: record.auto_merge === true`（缺失或非布尔安全回退 `false`，兼容旧版宿主）。
   - `writeKanbanSettings(call, draft)`：向 `kanban/settingsWrite` 发送 `{ default_max_tasks, windows, auto_merge }`。
2. **设置界面（`desktop/src/components/SettingsKanbanTab.tsx`，桌面弹窗与移动端表单共用）**：
   - `EditableSettings` 新增 `auto_merge: boolean`（`EMPTY_DRAFT` 默认 `false`）。
   - 在「默认并发数」区块与「时段并发规则」区块之间，新增独立的「自动合并」设置区块：
     - 标题：`settings.kanban.autoMerge.title`（中文：`自动合并`，英文：`AutoMerge`）。
     - 控件：使用现有 `Checkbox` 组件，带可点击 label 和 `touchTarget={isMobile}` 适配移动端触摸区。
     - 说明文字：`settings.kanban.autoMerge.hint`（中文：`开启后，待合并的卡片会自动加入合并队列；关闭时需手动加入合并队列。`，英文：`When enabled, cards awaiting merge are automatically added to the merge queue. When disabled, you add them manually.`）。
   - 切换开关更新 `draft.auto_merge` 并清空 `toast`，纳入 `isDirty` 判定，与并发设置共用底部的「保存」按钮统一落盘。
3. **i18n 文案**：
   - 更新 `desktop/src/lib/i18n/messages/zh/settings.ts`（中文称「自动合并」）与 `desktop/src/lib/i18n/messages/en/settings.ts`（英文称 `AutoMerge`）。

## 4. 测试计划

1. **`yi-agent-kanban-core`**：
   - `ConcurrencyCalendar`：`auto_merge` 默认为 `false`；TOML 缺失该键读出 `false`；`to_toml` / `from_toml` 往返一致；`load_merged_in` 以全局层为准；`settings_json` 包含 `auto_merge`；`from_global_patch_json` 正确更新布尔值、缺省保留旧值、非布尔报错拒绝。
   - `Card`：`auto_merge_opt_out` 缺省反序列化为 `false`，为 `false` 时不写出字段，为 `true` 时正常往返。
2. **`yi-agent-kanban-runner`**：
   - `auto_merge = false` 时 `driver_step` 不把 `AwaitingMerge` 卡片转入 `MergeQueued`。
   - `auto_merge = true` 时 `driver_step` 将已存在的 `AwaitingMerge` 卡片按 `(order, id)` 自动转入 `MergeQueued`，并在有余量时推进合并。
   - 对排队中的卡片调用 `merge_cancel` 后，`auto_merge_opt_out` 置为 `true`，后续 `driver_step` 不再将其拉回 `MergeQueued`。
   - 被 `opt_out` 的卡片在 `set_state(..., Running)` 或手动 `merge_request` 后清除标记，后续恢复自动合并资格。
   - 看板总开关关闭时，即使 `auto_merge = true` 也不自动入队。
3. **`yi-agent-app-server`**：
   - `kanban/settingsRead` 默认返回 `auto_merge: false`。
   - `kanban/settingsWrite` 写入 `auto_merge: true` 后落盘并在 `settingsRead` 读回；不传 `auto_merge` 时保留既有值；传入非法类型（如字符串）返回 `invalid_params` 且零落盘。
4. **`desktop`**：
   - `kanbanSettings.test.ts`：`parseKanbanSettings` 缺省回退 `false`、正确解析 `true`；`writeKanbanSettings` 携带 `auto_merge`。
   - `SettingsKanbanTab.test.tsx`：初始加载回显勾选态、切换开关激活保存按钮、提交载荷包含 `auto_merge`、保存后状态同步。
