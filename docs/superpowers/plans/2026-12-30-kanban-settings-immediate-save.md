# 看板设置页即时生效（自动合并与默认并发数）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让桌面端「设置 → 看板」页中的「自动合并」点击即刻生效、「默认并发数」失焦/回车即刻生效，仅「时段并发规则」保留底部「保存」按钮，同时通过后端局部 patch 与前端区块状态隔离避免互相覆写。

**Architecture:** 先将后端 `ConcurrencyCalendar::from_global_patch_json` 升级为三字段（`default_max_tasks`、`windows`、`auto_merge`）均可独立省略的局部 patch；随后在前端数据层 `desktop/src/lib/kanbanSettings.ts` 拆分校验函数并新增 `writeKanbanSettingsPatch`；最后重构 `desktop/src/components/SettingsKanbanTab.tsx`，将表单拆为三个独立区块状态并通过串行队列落盘，每次写回执仅更新对应区块与顶部负载观测值。

**Tech Stack:** Rust (`yi-agent-kanban-core`, `yi-agent-app-server`, `serde_json`), TypeScript, React, Vitest + Testing Library

## Global Constraints

- 严禁在 `main` 分支上直接修改或提交；所有实现必须在独立 worktree 中完成。
- 后端 `from_global_patch_json` 必须保持对全量三字段调用的 100% 向后兼容；任何显式传入的非法字段必须零落盘拒绝。
- 不改变 TOML 落盘路径与结构，不改变运行期参数（`interval_secs`、`archive_grace_hours`、`instance_wait_secs`）的保留语义。
- 前端仅使用现有 i18n 文案 key，保持中英文兼容，所有就地错误提示均带 `role="alert"`。
- Rust 任务提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 和 `just ci-fast`；合并前后跑 `just ci`；前端测试在 `desktop/` 下用 `npx vitest run`。

---

### Task 1: 后端 `from_global_patch_json` 支持三字段均可选的局部 Patch

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs:347-384`
- Test: `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs:1352-1428`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`（确认现有 `write_global_settings_in` 测试区域并补充局部 patch RPC 测试）

**Interfaces:**
- Consumes: `ConcurrencyCalendar::from_global_patch_json(&self, value: &serde_json::Value) -> Result<Self, SettingsError>`
- Produces: 同签名函数，支持 `default_max_tasks`、`windows`、`auto_merge` 任意子集 patch（省略或 `null` 保留 `self` 原值；非对象根值或显式非法字段返回 `Err(SettingsError)`）。

- [x] **Step 1: 在 `calendar.rs` 编写局部 patch 失败测试**

在 `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs` 的测试模块末尾新增单测 `from_global_patch_json_supports_partial_field_updates`：

```rust
    #[test]
    fn from_global_patch_json_supports_partial_field_updates() {
        let base = ConcurrencyCalendar {
            default_max_tasks: 4,
            interval_secs: 30,
            archive_grace_hours: 48,
            instance_wait_secs: 20,
            auto_merge: false,
            windows: vec![TimeWindow {
                days: [true, true, true, true, true, false, false],
                start_minute: 0,
                end_minute: 9 * 60,
                all_day: false,
                max_tasks: 5,
            }],
        };

        // 1. 仅更新 auto_merge，保留 default_max_tasks 与 windows
        let only_auto_merge = base
            .from_global_patch_json(&serde_json::json!({ "auto_merge": true }))
            .unwrap();
        assert!(only_auto_merge.auto_merge);
        assert_eq!(only_auto_merge.default_max_tasks, 4);
        assert_eq!(only_auto_merge.windows.len(), 1);
        assert_eq!(only_auto_merge.interval_secs, 30);

        // 2. 仅更新 default_max_tasks，保留 windows 与 auto_merge
        let only_default = only_auto_merge
            .from_global_patch_json(&serde_json::json!({ "default_max_tasks": 0 }))
            .unwrap();
        assert_eq!(only_default.default_max_tasks, 0);
        assert!(only_default.auto_merge);
        assert_eq!(only_default.windows.len(), 1);

        // 3. 仅更新 windows，保留 default_max_tasks 与 auto_merge
        let only_windows = only_default
            .from_global_patch_json(&serde_json::json!({ "windows": [] }))
            .unwrap();
        assert_eq!(only_windows.default_max_tasks, 0);
        assert!(only_windows.auto_merge);
        assert!(only_windows.windows.is_empty());

        // 4. 显式 null 保留原值；非对象根值与非法类型仍拒绝
        let null_fields = base
            .from_global_patch_json(&serde_json::json!({
                "default_max_tasks": null,
                "windows": null,
                "auto_merge": null
            }))
            .unwrap();
        assert_eq!(null_fields.default_max_tasks, 4);
        assert_eq!(null_fields.windows.len(), 1);
        assert!(!null_fields.auto_merge);

        assert!(base.from_global_patch_json(&serde_json::json!(123)).is_err());
        assert!(base
            .from_global_patch_json(&serde_json::json!({ "default_max_tasks": -1 }))
            .is_err());
        assert!(base
            .from_global_patch_json(&serde_json::json!({ "windows": "not-an-array" }))
            .is_err());
    }
```

- [x] **Step 2: 运行测试确认当前失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-core -E 'test(from_global_patch_json_supports_partial_field_updates)'`
Expected: FAIL（当前 `from_global_patch_json` 要求 `default_max_tasks` 与 `windows` 必传）。

- [x] **Step 3: 更新 `from_global_patch_json` 实现**

修改 `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs:347-383`：

```rust
    /// 仅更新设置在界面可见的全局字段（`default_max_tasks`、`windows`、`auto_merge`
    /// 均为可选补丁字段，省略或传 `null` 保留既有值），同时保留既有节拍与归档/抢锁
    /// 参数。任何非法字段都在此拒绝，保证调用方零落盘。
    pub fn from_global_patch_json(&self, value: &serde_json::Value) -> Result<Self, SettingsError> {
        if !value.is_object() {
            return Err(SettingsError(
                "settings patch must be a JSON object".into(),
            ));
        }
        let default_max_tasks = match value.get("default_max_tasks") {
            None | Some(serde_json::Value::Null) => self.default_max_tasks,
            Some(raw) => {
                let count = raw.as_u64().ok_or_else(|| {
                    SettingsError("default_max_tasks must be a non-negative integer".into())
                })?;
                u16::try_from(count).map_err(|_| {
                    SettingsError(format!(
                        "default_max_tasks must be <= {}, got {count}",
                        u16::MAX
                    ))
                })?
            }
        };
        let windows = match value.get("windows") {
            None | Some(serde_json::Value::Null) => self.windows.clone(),
            Some(raw) => {
                let raw_windows = raw
                    .as_array()
                    .ok_or_else(|| SettingsError("windows must be an array".into()))?;
                let mut parsed = Vec::with_capacity(raw_windows.len());
                for (index, item) in raw_windows.iter().enumerate() {
                    parsed.push(
                        decode_window(item)
                            .map_err(|error| SettingsError(format!("window #{index}: {error}")))?,
                    );
                }
                parsed
            }
        };
        let auto_merge = parse_optional_auto_merge(value, self.auto_merge)?;
        Ok(Self {
            default_max_tasks,
            interval_secs: self.interval_secs,
            archive_grace_hours: self.archive_grace_hours,
            instance_wait_secs: self.instance_wait_secs,
            auto_merge,
            windows,
        })
    }
```

- [x] **Step 4: 在 `yi-agent-app-server` 补充 `write_global_settings_in` 局部写入单测**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs` 的测试模块中添加单测 `write_global_settings_in_supports_partial_patch_and_updates_effective_limit`，验证：
1. 先写入完整设置（`default_max_tasks: 3`, `windows: []`, `auto_merge: false`）。
2. 仅传 `{ "auto_merge": true }`，断言返回 `auto_merge == true`、`default_max_tasks == 3`、`effective_limit == 3`。
3. 再仅传 `{ "default_max_tasks": 0 }`，断言返回 `default_max_tasks == 0`、`auto_merge == true`、`effective_limit == 0`。

- [x] **Step 5: 运行 Rust 单测验证通过**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-core -E 'test(from_global_patch_json)' && cargo nextest run --all-features -p yi-agent-app-server -E 'test(write_global_settings_in)'
```
Expected: 全部 PASS。

- [x] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs
git commit -m "feat(kanban): allow partial field patches in global settings write"
```

---

### Task 2: 前端数据层拆分校验并支持 `writeKanbanSettingsPatch`

**Files:**
- Modify: `desktop/src/lib/kanbanSettings.ts:49-60,152-183,260-271`
- Test: `desktop/src/lib/kanbanSettings.test.ts`

**Interfaces:**
- Consumes: Task 1 提供的 `kanban/settingsWrite` 局部 patch 能力。
- Produces:
  - `export type KanbanSettingsPatch = Partial<KanbanSettingsDraft>;`
  - `export function validateDefaultMaxTasks(value: number): string | null`
  - `export function validateKanbanWindows(windows: readonly KanbanConcurrencyWindow[]): string | null`
  - `export async function writeKanbanSettingsPatch(call: KanbanSettingsCall, patch: KanbanSettingsPatch): Promise<KanbanConcurrencySettings>`

- [x] **Step 1: 在 `desktop/src/lib/kanbanSettings.test.ts` 编写失败测试**

在 `desktop/src/lib/kanbanSettings.test.ts` 导入 `validateDefaultMaxTasks`、`validateKanbanWindows`、`writeKanbanSettingsPatch`，新增测试：

```ts
describe("granular validators and partial patch write", () => {
  it("validates default_max_tasks and windows independently", () => {
    expect(validateDefaultMaxTasks(0)).toBeNull();
    expect(validateDefaultMaxTasks(65535)).toBeNull();
    expect(validateDefaultMaxTasks(-1)).toContain("默认并发数");
    expect(validateDefaultMaxTasks(Number.NaN)).toContain("默认并发数");

    expect(
      validateKanbanWindows([
        { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
      ]),
    ).toBeNull();
    expect(
      validateKanbanWindows([
        { days: "Mon", start: "12:00", end: "09:00", all_day: false, max_tasks: 2 },
      ]),
    ).toContain("早于结束时间");
  });

  it("sends only defined keys in writeKanbanSettingsPatch", async () => {
    const call = vi.fn().mockResolvedValue({
      default_max_tasks: 3,
      windows: [],
      auto_merge: true,
      effective_limit: 3,
      running_sessions: 0,
    });

    await writeKanbanSettingsPatch(call, { auto_merge: true });
    expect(call).toHaveBeenLastCalledWith("kanban/settingsWrite", { auto_merge: true });

    await writeKanbanSettingsPatch(call, { default_max_tasks: 0 });
    expect(call).toHaveBeenLastCalledWith("kanban/settingsWrite", { default_max_tasks: 0 });

    await writeKanbanSettingsPatch(call, {
      windows: [{ days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 8 }],
    });
    expect(call).toHaveBeenLastCalledWith("kanban/settingsWrite", {
      windows: [{ days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 8 }],
    });
  });
});
```

- [x] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/kanbanSettings.test.ts`
Expected: FAIL（新增导出尚不存在）。

- [x] **Step 3: 实现 `desktop/src/lib/kanbanSettings.ts` 的拆分校验与局部写入**

1. 在 `KanbanSettingsDraft` 下方新增：
```ts
/** 局部补丁：只传本次改动的区块，未传字段由后端保留现值。 */
export type KanbanSettingsPatch = Partial<KanbanSettingsDraft>;
```
2. 拆分 `validateKanbanSettings`：
```ts
/** 校验默认并发数（0..=65535 整数）。 */
export function validateDefaultMaxTasks(value: number): string | null {
  if (!isTaskLimit(value)) {
    return t("settings.kanban.invalid.default");
  }
  return null;
}

/** 校验时段并发规则列表。 */
export function validateKanbanWindows(
  windows: readonly KanbanConcurrencyWindow[],
): string | null {
  for (const [index, window] of windows.entries()) {
    const n = index + 1;
    if (parseDays(window.days).every((day) => !day)) {
      return t("settings.kanban.invalid.days", { n });
    }
    if (!isTaskLimit(window.max_tasks)) {
      return t("settings.kanban.invalid.maxTasks", { n });
    }
    if (window.all_day) continue;
    if (!START_TIME_RE.test(window.start)) {
      return t("settings.kanban.invalid.startFormat", { n });
    }
    if (!END_TIME_RE.test(window.end)) {
      return t("settings.kanban.invalid.endFormat", { n });
    }
    if (minutesOf(window.start) >= minutesOf(window.end)) {
      return t("settings.kanban.invalid.order", { n });
    }
  }
  return null;
}

export function validateKanbanSettings(draft: KanbanSettingsDraft): string | null {
  return validateDefaultMaxTasks(draft.default_max_tasks) ?? validateKanbanWindows(draft.windows);
}
```
3. 新增 `writeKanbanSettingsPatch` 并让 `writeKanbanSettings` 复用它：
```ts
/** 按局部补丁写回设置并用后端回执刷新对应字段与实时负载。 */
export async function writeKanbanSettingsPatch(
  call: KanbanSettingsCall,
  patch: KanbanSettingsPatch,
): Promise<KanbanConcurrencySettings> {
  const params: Record<string, unknown> = {};
  if (patch.default_max_tasks !== undefined) params.default_max_tasks = patch.default_max_tasks;
  if (patch.windows !== undefined) params.windows = patch.windows;
  if (patch.auto_merge !== undefined) params.auto_merge = patch.auto_merge;
  const raw = await call("kanban/settingsWrite", params);
  return parseKanbanSettings(raw);
}

/** 写回全量设置并用后端回执刷新界面。 */
export async function writeKanbanSettings(
  call: KanbanSettingsCall,
  draft: KanbanSettingsDraft,
): Promise<KanbanConcurrencySettings> {
  return writeKanbanSettingsPatch(call, {
    default_max_tasks: draft.default_max_tasks,
    windows: draft.windows,
    auto_merge: draft.auto_merge,
  });
}
```

- [x] **Step 4: 运行测试验证通过**

Run: `cd desktop && npx vitest run src/lib/kanbanSettings.test.ts`
Expected: 全部 PASS。

- [x] **Step 5: Commit**

```bash
git add desktop/src/lib/kanbanSettings.ts desktop/src/lib/kanbanSettings.test.ts
git commit -m "feat(desktop): add partial patch write and granular kanban settings validators"
```

---

### Task 3: 重构 `SettingsKanbanTab` 实现自动合并与默认并发数即时生效

**Files:**
- Modify: `desktop/src/components/SettingsKanbanTab.tsx`
- Test: `desktop/src/components/SettingsKanbanTab.test.tsx`

**Interfaces:**
- Consumes: Task 2 导出的 `validateDefaultMaxTasks`、`validateKanbanWindows`、`writeKanbanSettingsPatch`。
- Produces: `SettingsKanbanTab` 组件（props 签名 `{ call: KanbanSettingsCall; isMobile?: boolean }` 保持不变）。

- [x] **Step 1: 在 `SettingsKanbanTab.test.tsx` 更新并新增交互测试**

调整原本依赖「点击自动合并/改默认并发数后再点保存」的旧断言，并补齐以下关键场景测试：
1. **自动合并即时生效**：点击「自动合并」立即调用 `kanban/settingsWrite` 并仅发送 `{ auto_merge: true }`，底部「保存」按钮仍为禁用；写入失败时复选框回滚为 `false` 并在自动合并区域就地显示 `role="alert"` 错误。
2. **默认并发数 `blur` / `Enter` 即时生效**：
   - 将「默认并发数」改为 `"0"` 后触发 `blur`，立即调用 `kanban/settingsWrite` 并仅发送 `{ default_max_tasks: 0 }`，顶部 `kanban-effective-limit` 同步更新，底部「保存」按钮仍为禁用。
   - 按 `Enter` 同样立即提交。
   - 值未改变时 `blur` 不发请求；输入非法值（如 `"-1"` 或 `""`）时 `blur` 不发请求、就地显示 `role="alert"` 且保留输入文本。
3. **跨区块草稿隔离**：
   - 修改「时段 1 开始时间」为 `"01:00"`（未保存，此时底部「保存」按钮可用），随后勾选「自动合并」与修改「默认并发数」并失焦：两次即时保存分别仅发 `{ auto_merge: true }` 和 `{ default_max_tasks: 1 }`，且「时段 1 开始时间」仍保持 `"01:00"`、底部「保存」按钮仍可用。
   - 将「默认并发数」输入非法值 `""` 后点击底部「保存」，时段规则依然能正常发出 `{ windows: [...] }` 并保存成功。
4. **连续点击串行化**：用延迟 Promise 模拟第一次 `auto_merge: true` 尚未返回时再次点击取消 `auto_merge: false`，验证第二次请求在第一次 resolve 后才发出，最终复选框状态为 `false`。

- [x] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/SettingsKanbanTab.test.tsx`
Expected: FAIL（当前自动合并与默认并发数仍需点「保存」）。

- [x] **Step 3: 重构 `desktop/src/components/SettingsKanbanTab.tsx`**

核心实现要点：
1. 引入 `useRef`，维护：
   - `mountedRef`：卸载保护；
   - `writeQueueRef = useRef<Promise<void>>(Promise.resolve())` 与 `enqueueWrite(run: () => Promise<void>)`：串行执行所有 `kanban/settingsWrite` 调用，单个任务失败不阻塞后续任务；
   - `savedAutoMergeRef`：记录最新服务端确认的 `auto_merge`，供失败回滚使用；
   - `savedDefaultRef`：记录最新服务端确认的 `default_max_tasks`，避免快速连续 `Enter` + `blur` 重复发送相同值。
2. 拆分状态：
   - 负载：`live`、`refreshing`、`refreshError`
   - 默认并发数：`defaultMaxTasksDraft`、`defaultError`、`defaultSaving`
   - 自动合并：`autoMerge`、`autoMergeError`、`autoMergeSaving`
   - 时段规则：`savedWindows`、`windowsDraft`、`windowsSaving`、`windowsError`、`windowsToast`
   - `windowsDirty = useMemo(() => JSON.stringify(windowsDraft) !== JSON.stringify(savedWindows), [windowsDraft, savedWindows])`
3. `applyFullSettings(settings)` 仅在初始加载与失败重试 `load()` 时调用，同时初始化三个区块与 `live`。
4. `commitDefaultMaxTasks()`：
   - 校验 `validateDefaultMaxTasks(toCount(defaultMaxTasksDraft))`；非法则 `setDefaultError(problem)` 并返回；
   - 若 `parsed === savedDefaultRef.current`，清错并返回；
   - 入队调用 `writeKanbanSettingsPatch(call, { default_max_tasks: parsed })`，成功更新 `savedDefaultRef.current`、`defaultMaxTasksDraft` 与 `live`，失败保留草稿并 `setDefaultError(...)`。
   - 绑定到 `<input>` 的 `onBlur` 与 `onKeyDown`（`if (e.key === "Enter") void commitDefaultMaxTasks()`）。
5. `toggleAutoMerge(next: boolean)`：
   - 立即 `setAutoMerge(next)`、`setAutoMergeError(null)`；
   - 入队调用 `writeKanbanSettingsPatch(call, { auto_merge: next })`；成功更新 `savedAutoMergeRef.current`、`autoMerge` 与 `live`；失败回滚 `setAutoMerge(savedAutoMergeRef.current)` 并 `setAutoMergeError(...)`。
6. `saveWindows()`：
   - 仅校验 `validateKanbanWindows(payload)`；
   - 入队调用 `writeKanbanSettingsPatch(call, { windows: payload })`；成功更新 `savedWindows`、`windowsDraft`、`live` 与 `windowsToast`，失败保留 `windowsDraft` 并 `setWindowsError(...)`。
7. 在 JSX 中：
   - 顶部「当前负载」卡片下方就地渲染 `refreshError`（`role="alert"`）；
   - 「默认并发数」卡片内就地渲染 `defaultError`（`role="alert"`）；
   - 「自动合并」卡片内就地渲染 `autoMergeError`（`role="alert"`）；
   - 「时段并发规则」底部保留「保存」按钮（`disabled={windowsSaving || !windowsDirty}`）、`windowsToast` 与 `windowsError`（`role="alert"`）。

- [x] **Step 4: 运行前端测试与构建检查**

Run:
```bash
cd desktop && npx vitest run src/lib/kanbanSettings.test.ts src/components/SettingsKanbanTab.test.tsx && npm run typecheck
```
（若 `package.json` 无 `typecheck` 脚本则跑 `npx tsc --noEmit`。）
Expected: 全部 PASS，无类型错误。

- [x] **Step 5: Commit**

```bash
git add desktop/src/components/SettingsKanbanTab.tsx desktop/src/components/SettingsKanbanTab.test.tsx
git commit -m "feat(desktop): auto-save kanban auto_merge and default_max_tasks immediately"
```

---

### Task 4: 最终验证与项目门禁

**Files:**
- Verify only（不改业务逻辑；如 `docs/project-management/` 有对应进度项则按需同步更新）

- [x] **Step 1: 运行 Rust 格式化与快速门禁**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: 全绿。

- [x] **Step 2: 运行桌面端完整相关测试**

Run:
```bash
cd desktop && npx vitest run src/lib/kanbanSettings.test.ts src/components/SettingsKanbanTab.test.tsx src/components/SettingsDialog.test.tsx
```
Expected: 全绿。

- [x] **Step 3: 合并前完整 CI 验证**

按 `CLAUDE.md` 规范在合并到 `main` 前跑 `cd yi-agent-rs && just ci` 确认全绿。
