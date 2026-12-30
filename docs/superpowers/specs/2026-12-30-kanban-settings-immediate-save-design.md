# 看板设置页即时生效（自动合并与默认并发数）设计

## 背景与问题

当前桌面端「设置 → 看板」（`SettingsKanbanTab`）页面包含 4 个区域：

1. **当前负载**（只读：`effective_limit`、`running_sessions` + 「刷新」按钮）
2. **默认并发数**（`default_max_tasks`，数字输入框）
3. **自动合并**（`auto_merge`，复选框）
4. **时段并发规则**（`windows`，多条规则列表 + 「添加时段」 + 底部「保存」按钮）

现行实现将 `default_max_tasks`、`auto_merge`、`windows` 合并为同一份 `draft` / `saved` 表单状态，用户必须滚动到页面底部点击「保存」按钮才能生效。这带来两个体验问题：

- 点击「自动合并」复选框后不会立即生效，与桌面端设置页中其他复选框/开关的直觉（以及同项目 `SettingsFlagsTab` 的交互惯例）不符，容易误以为已开启而实际未落盘。
- 调整「默认并发数」这类单值配置也需要到底部点「保存」，且容易与正在编辑的「时段并发规则」草稿相互耦合。

## 目标与非目标

### 目标

1. **自动合并（`auto_merge`）**：点击复选框后立即向服务端保存并生效，无需点击底部「保存」按钮。
2. **默认并发数（`default_max_tasks`）**：输入完成后失焦（`onBlur`）或按回车（`Enter`）立即校验并保存生效，同时刷新顶部「当前生效上限」观测值，无需点击底部「保存」按钮。
3. **时段并发规则（`windows`）**：仍保留显式「保存」按钮，且「保存」按钮的可用状态、成功提示与校验错误仅归属时段并发规则，不受其他两个区块影响。
4. **区块状态隔离与局部写入**：后端 `kanban/settingsWrite` 支持三字段均可选的局部 patch；前端按区块独立提交、串行落盘，保证编辑未保存的时段规则时操作自动合并或默认并发数绝不丢失时段草稿，也不互相覆写。

### 非目标

- 不改变全局配置存储位置与格式（仍为 `~/.yi-agent/.../superpowers-kanban.toml`）。
- 不改变「当前负载」区域的手动刷新逻辑与显示样式。
- 不改变「时段并发规则」的增删改序、星期压缩、时间区间校验规则。
- 不新增或修改移动端专属布局结构（移动端复用同一 `SettingsKanbanTab` 组件与 `isMobile` 触控尺寸逻辑）。

---

## 架构与详细设计

### 1. 后端局部 Patch（`yi-agent-kanban-core` & `yi-agent-app-server`）

修改 `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs` 中的 `ConcurrencyCalendar::from_global_patch_json(&self, value: &serde_json::Value) -> Result<Self, SettingsError>`：

- **输入根类型校验**：若 `!value.is_object()`，返回 `SettingsError("settings patch must be a JSON object".into())`。
- **`default_max_tasks`（可选）**：
  - 键不存在或值为 `serde_json::Value::Null` 时，保留 `self.default_max_tasks`。
  - 存在且非 `null` 时，必须是非负整数且 `<= u16::MAX`（`65535`），否则返回 `SettingsError` 并拒绝落盘。
- **`windows`（可选）**：
  - 键不存在或值为 `serde_json::Value::Null` 时，保留 `self.windows.clone()`。
  - 存在且非 `null` 时，必须是 JSON 数组，逐项调用 `decode_window` 校验，任何一项非法均返回 `SettingsError` 并拒绝落盘。
- **`auto_merge`（可选，保持现行行为）**：
  - 键不存在或值为 `serde_json::Value::Null` 时，保留 `self.auto_merge`。
  - 存在且非 `null` 时，必须是布尔值，否则返回 `SettingsError` 并拒绝落盘。
- **运行期只读参数**：`interval_secs`、`archive_grace_hours`、`instance_wait_secs` 一律沿用 `self` 的既有值。
- **向后兼容**：同时传入三个字段的既有调用方式行为完全不变。
- **RPC 契约**：`kanban/settingsWrite`（`yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`）继续调用 `from_global_patch_json` 并返回完整 `settings_payload`（含最新 `default_max_tasks`、`windows`、`auto_merge`、`effective_limit`、`running_sessions`）。

### 2. 前端数据层（`desktop/src/lib/kanbanSettings.ts`）

- 新增局部 patch 类型与写入函数：
  ```ts
  export type KanbanSettingsPatch = Partial<KanbanSettingsDraft>;

  export async function writeKanbanSettingsPatch(
    call: KanbanSettingsCall,
    patch: KanbanSettingsPatch,
  ): Promise<KanbanConcurrencySettings>
  ```
  `writeKanbanSettingsPatch` 仅构造包含已定义键（`default_max_tasks` / `windows` / `auto_merge` 中 `!== undefined` 的键）的对象发往 `kanban/settingsWrite`，并用 `parseKanbanSettings` 解析返回结果。
- 保留 `writeKanbanSettings(call, draft)`（内部直接转发给 `writeKanbanSettingsPatch`），保持既有导出与测试兼容。
- 拆分纯校验函数：
  - `validateDefaultMaxTasks(value: number): string | null`：校验 `0..=65535` 整数，非法返回 `t("settings.kanban.invalid.default")`。
  - `validateKanbanWindows(windows: readonly KanbanConcurrencyWindow[]): string | null`：校验每条时段的星期、并发上限、时间格式及 `start < end`。
  - `validateKanbanSettings(draft: KanbanSettingsDraft): string | null`：按原顺序依次调用 `validateDefaultMaxTasks` 与 `validateKanbanWindows`，外部行为零变化。

### 3. 前端组件状态与交互（`desktop/src/components/SettingsKanbanTab.tsx`）

将原本单一的 `draft` / `saved` / `error` / `saving` 拆分为互不干扰的区块状态，同时在组件内维护一条轻量的串行写入队列（基于 `useRef<Promise<void>>`）：

#### 3.1 串行写入队列
- 所有发往 `kanban/settingsWrite` 的请求统一经 `enqueueWrite(task)` 顺序执行（前一次落盘完成或失败后再发出下一次），避免快速连点复选框或在失焦瞬间点击保存导致响应乱序覆盖 `live` 或字段状态。
- 组件卸载后通过 `mountedRef` 忽略晚到的响应状态写入。

#### 3.2 当前负载（只读 + 刷新）
- `live: { effective_limit, running_sessions }` 与 `refreshing`、`refreshError`。
- 点击「刷新」只更新 `live`，绝不覆盖三个配置区块的草稿或错误状态。
- 任意区块写入成功时，均用服务端回执同步更新 `live`（例如将默认并发数设为 `0` 时，顶部「当前生效上限」立即变化）。

#### 3.3 默认并发数（`onBlur` / `Enter` 即时生效）
- 状态：`savedDefaultMaxTasks: number`、`defaultMaxTasksDraft: string`、`defaultSaving: boolean`、`defaultError: string | null`。
- `onChange`：仅更新 `defaultMaxTasksDraft` 并清空 `defaultError`，不发 RPC。
- `onBlur` 与 `onKeyDown`（`e.key === "Enter"`）触发 `commitDefaultMaxTasks()`：
  1. 用 `toCount(defaultMaxTasksDraft)` 解析数字，调用 `validateDefaultMaxTasks(parsed)`：
     - 非法（空串、小数、负数、超上限）：在「默认并发数」卡片内就地显示 `role="alert"` 错误，保留用户输入的非法文本以便修改，不发 RPC。
  2. 若合法且 `parsed === savedDefaultMaxTasks`：清空 `defaultError`，不发 RPC。
  3. 若合法且有变化：入队调用 `writeKanbanSettingsPatch(call, { default_max_tasks: parsed })`：
     - 成功：以回执更新 `savedDefaultMaxTasks`、`defaultMaxTasksDraft`（`String(settings.default_max_tasks)`）和 `live`，清空 `defaultError`；**不动 `autoMerge` 与 `windowsDraft`**。
     - 失败：保留当前 `defaultMaxTasksDraft`（再次失焦或按回车可重试），在「默认并发数」卡片内就地显示 `tr("settings.kanban.saveFailed", { message: errText(e) })`。

#### 3.4 自动合并（点击即生效）
- 状态：`autoMerge: boolean`、`autoMergeSaving: boolean`、`autoMergeError: string | null`（并配合 `savedAutoMergeRef` 记录最新服务端确认值，用于失败回滚）。
- 点击 `Checkbox` 触发 `toggleAutoMerge(next)`：
  1. 立即更新界面显示 `setAutoMerge(next)` 并清空 `autoMergeError`。
  2. 入队调用 `writeKanbanSettingsPatch(call, { auto_merge: next })`：
     - 成功：更新 `savedAutoMergeRef.current = settings.auto_merge`、`setAutoMerge(settings.auto_merge)` 与 `live`，**不动 `defaultMaxTasksDraft` 与 `windowsDraft`**。
     - 失败：回滚界面显示为 `savedAutoMergeRef.current`，并在「自动合并」卡片内就地显示 `tr("settings.kanban.saveFailed", { message: errText(e) })`。
- 若正在写入过程中用户再次点击，串行队列会按点击顺序依次发送最终期望值，不会丢操作。

#### 3.5 时段并发规则（显式「保存」按钮）
- 状态：`savedWindows: EditableWindow[]`、`windowsDraft: EditableWindow[]`、`windowsSaving: boolean`、`windowsError: string | null`、`windowsToast: string | null`。
- `windowsDirty = JSON.stringify(windowsDraft) !== JSON.stringify(savedWindows)`。
- 底部「保存」按钮仅绑定 `disabled={windowsSaving || !windowsDirty}`：
  - 单独修改「默认并发数」或切换「自动合并」不会使底部「保存」按钮变为可用。
  - 点击「保存」仅校验 `validateKanbanWindows(windowsPayload)`：
    - 即使「默认并发数」输入框当前正处于未提交的非法草稿态，也不会阻断保存时段规则。
    - 校验通过后入队调用 `writeKanbanSettingsPatch(call, { windows: windowsPayload })`：
      - 成功：以回执更新 `savedWindows`、`windowsDraft`、`live`，展示 `tr("settings.kanban.saved")`；**不动 `defaultMaxTasksDraft` 与 `autoMerge`**。
      - 失败：保留 `windowsDraft`，在时段区域底部显示 `tr("settings.kanban.saveFailed", { message: errText(e) })`。

### 4. 文案与可访问性

- 复用现有 i18n key（`settings.kanban.saved`、`settings.kanban.saveFailed`、`settings.kanban.invalid.default`、`settings.kanban.refreshFailed` 等），中英文无需破坏性变更。
- 每个独立错误提示均带有 `role="alert"`，且紧邻各自所属卡片，避免用户操作上方「自动合并」报错却必须滚到最底部才看得到。

---

## 验证标准

1. **Rust 单测**（`yi-agent-kanban-core` & `yi-agent-app-server`）：
   - `from_global_patch_json` 仅传 `{ "auto_merge": true }` 时只改 `auto_merge`，保留原有 `default_max_tasks`、`windows` 及运行期字段。
   - 仅传 `{ "default_max_tasks": 5 }` 时只改 `default_max_tasks`，保留原有 `windows` 与 `auto_merge`。
   - 仅传 `{ "windows": [...] }` 时只改 `windows`，保留原有 `default_max_tasks` 与 `auto_merge`。
   - 显式传入非法值（如 `default_max_tasks: -1`、`windows: "bad"`、`auto_merge: "yes"`、根非对象）仍返回错误。
   - `kanban/settingsWrite` RPC 局部写入端到端落盘与返回新 `effective_limit` 通过。
2. **前端纯数据层单测**（`desktop/src/lib/kanbanSettings.test.ts`）：
   - `validateDefaultMaxTasks` 与 `validateKanbanWindows` 覆盖边界与非法输入。
   - `writeKanbanSettingsPatch` 仅发送传入字段，不附带 `undefined` 键。
3. **前端组件单测**（`desktop/src/components/SettingsKanbanTab.test.tsx`）：
   - 点击「自动合并」立即触发 `kanban/settingsWrite` 且仅带 `{ auto_merge: true }`，底部「保存」按钮仍为禁用态；写入失败时回滚复选框并就地报错。
   - 修改「默认并发数」后触发 `blur` 或按 `Enter` 立即调用 `kanban/settingsWrite` 且仅带 `{ default_max_tasks: ... }`，顶部 `effective_limit` 同步更新；输入非法值时失焦不发请求且就地报错并保留输入；值未变时不发请求。
   - 编辑未保存的时段并发规则后，切换「自动合并」或提交「默认并发数」不会冲掉时段草稿，且底部「保存」按钮保持可用。
   - 点击「保存」仅发送 `{ windows: [...] }`，且在「默认并发数」为非法草稿时依然可正常保存时段规则。
   - 连续快速切换「自动合并」时串行发出请求且最终状态一致。
4. **工程门禁**：
   - Rust 侧 `cargo fmt --all` 与 `just ci-fast`（合并前后跑 `just ci`）全绿。
   - 前端侧 `cd desktop && npx vitest run src/lib/kanbanSettings.test.ts src/components/SettingsKanbanTab.test.tsx` 与 `npm run build` / 类型检查全绿。
