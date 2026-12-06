# Kanban 时段并发设置 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在桌面设置页新增「看板」Tab（并在看板顶栏加「并发设置」快捷按钮），支持按星期 + 24 小时时段配置全机并发上限与默认并发数（允许设为 `0` 暂停看板自动派发），且并发上限合计普通会话与看板任务。

**Architecture:** `yi-agent-kanban-core` 放宽并发下界到 `0` 并新增仅修改并发字段的 `from_global_patch_json` 辅助方法；`yi-agent-app-server` 引入 `yi-agent-kanban-core` 并在 `rpc/kanban.rs` 新增 `kanban/settingsRead`（Observe）与 `kanban/settingsWrite`（Control），同时返回当前生效上限和全机活跃会话数（普通会话 + 看板）；桌面端新增 `kanbanSettings.ts` 与 `SettingsKanbanTab.tsx`，接入 `SettingsDialog`、`KanbanHeader`、`ProjectKanban` 和 `App.tsx`。

**Tech Stack:** Rust (`yi-agent-kanban-core`, `yi-agent-kanban-runner`, `yi-agent-app-server`, `chrono`, `serde_json`, `toml`), React 19 + TypeScript + Tailwind CSS v4 + Vitest (`desktop/`).

## Global Constraints

- 默认并发数 `default_max_tasks` 与时段窗口 `max_tasks` 合法范围均为 `0..=65535`（`u16`）；`0` 表示暂停看板自动派发新任务与合并回合，不影响手动会话，不强杀已运行会话。
- 时段窗口为当天内左闭右开 `[start, end)`，`end = "24:00"` 表示当天结束，`all_day = true` 覆盖全天，不支持跨午夜写法；重叠时按列表顺序命中从上到下的第一条，未命中回退到 `default_max_tasks`。
- 并发配置全局单一落点：`$HOME/.yi-agent/plugins/superpowers-kanban/superpowers-kanban.toml`；写操作必须原子落盘（tmp + rename），校验失败零落盘。
- 并发计数必须合计「普通会话 + 看板任务」，由宿主 `session_driver::running_sessions` 统计且 `kanban-runner` 的 `machine_usage` 取 `max` 避免双扣。
- 桌面端样式只使用 Tailwind v4 语义 token（`surface / panel / raised / line / line-strong / fg / fg-muted / fg-subtle / fg-faint`），严禁硬编码字面色阶，手机端触控目标不小于 44px（`min-h-11` / `size-11`）。
- 提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci` 全绿，在 `desktop/` 下跑 `npm test` 与 `npm run build` 全绿；所有中文文案简明准确，不使用 emoji。

---

## File Structure

- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs` — 放宽 `default_max_tasks`/`max_tasks` 下界至 `0`，新增 `from_global_patch_json` 保留非并发字段并严格校验并发字段。
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs` — 增加回归测试，钉住 `limit = 0`（默认与窗口）不派发且不合并，以及窗口内普通会话 + 看板会话合计占满上限时不派发。
- Modify: `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml` — 引入 `yi-agent-kanban-core`。
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs` — 新增 `kanban/settingsRead`、`kanban/settingsWrite` RPC 及可注入 `home`/`now` 的纯辅助函数与单测。
- Create: `desktop/src/lib/kanbanSettings.ts` — 并发设置类型、星期解析/压缩、24 小时时间与上限校验、响应收敛、RPC 读写封装。
- Create: `desktop/src/lib/kanbanSettings.test.ts` — `kanbanSettings.ts` 单元测试。
- Create: `desktop/src/components/SettingsKanbanTab.tsx` — 桌面设置页「看板」Tab UI（实时负载卡片、默认并发、时段列表增删改排序、保存与错误保留）。
- Create: `desktop/src/components/SettingsKanbanTab.test.tsx` — `SettingsKanbanTab` 组件单测。
- Modify: `desktop/src/components/SettingsDialog.tsx` — 新增 `kanban` Tab、`SettingsTabId` 导出、`initialTab` 与 `kanbanSettingsCall` props。
- Modify: `desktop/src/components/KanbanHeader.tsx` — 顶栏「使用说明」旁新增「并发设置」按钮（`onOpenSettings`）。
- Modify: `desktop/src/components/ProjectKanban.tsx` — 透传 `onOpenSettings` 至 `KanbanHeader`。
- Modify: `desktop/src/App.tsx` — 新增 `kanbanSettingsCall` 回调与 `settingsInitialTab` 状态，连接看板顶栏与设置对话框。

---

### Task 1: `yi-agent-kanban-core` 允许并发上限为 0 并提供全局并发补丁校验

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs:277-336,535-572,850-940`

**Interfaces:**
- Produces:
  - `ConcurrencyCalendar::from_settings_json(&serde_json::Value) -> Result<Self, SettingsError>`（放宽 `default_max_tasks` 与 `window.max_tasks` 到 `0..=u16::MAX`）
  - `ConcurrencyCalendar::from_global_patch_json(&self, value: &serde_json::Value) -> Result<Self, SettingsError>`（保留 `self.interval_secs` / `archive_grace_hours` / `instance_wait_secs`，仅替换并校验 `default_max_tasks` 与 `windows`）

- [ ] **Step 1: 写失败测试，验证 0 并发被接受且 `from_global_patch_json` 保留运行参数**

在 `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs` 的 `#[cfg(test)] mod tests` 中，把原有 `from_settings_json_rejects_a_zero_max_tasks` 更新为允许 `0` 的测试，并新增 `from_global_patch_json` 的单元测试：

```rust
    #[test]
    fn from_settings_json_accepts_zero_max_tasks() {
        let payload = serde_json::json!({
            "default_max_tasks": 0,
            "interval_secs": 10,
            "windows": [
                { "days": "Mon-Fri", "start": "00:00", "end": "09:00", "max_tasks": 0 }
            ]
        });
        let parsed = ConcurrencyCalendar::from_settings_json(&payload).unwrap();
        assert_eq!(parsed.default_max_tasks, 0);
        assert_eq!(parsed.windows.len(), 1);
        assert_eq!(parsed.windows[0].max_tasks, 0);
        // 2026-10-01 是周四，08:00 命中窗口，10:00 回退默认，两者均为 0。
        assert_eq!(parsed.limit_at(at(10, 1, 8, 0)), 0);
        assert_eq!(parsed.limit_at(at(10, 1, 10, 0)), 0);
    }

    #[test]
    fn from_settings_json_rejects_negative_max_tasks() {
        let payload = serde_json::json!({
            "default_max_tasks": -1,
            "interval_secs": 10,
            "windows": []
        });
        assert!(ConcurrencyCalendar::from_settings_json(&payload).is_err());

        let bad_window = serde_json::json!({
            "default_max_tasks": 3,
            "interval_secs": 10,
            "windows": [
                { "days": "Mon", "all_day": true, "max_tasks": -2 }
            ]
        });
        assert!(ConcurrencyCalendar::from_settings_json(&bad_window).is_err());
    }

    #[test]
    fn from_global_patch_json_preserves_runtime_fields_and_validates_concurrency() {
        let base = ConcurrencyCalendar {
            default_max_tasks: 3,
            interval_secs: 45,
            archive_grace_hours: 72,
            instance_wait_secs: 25,
            windows: Vec::new(),
        };
        let patch = serde_json::json!({
            "default_max_tasks": 0,
            "windows": [
                { "days": "Mon-Fri", "start": "00:00", "end": "09:00", "all_day": false, "max_tasks": 5 }
            ]
        });
        let updated = base.from_global_patch_json(&patch).unwrap();
        assert_eq!(updated.default_max_tasks, 0);
        assert_eq!(updated.windows.len(), 1);
        assert_eq!(updated.windows[0].max_tasks, 5);
        assert_eq!(updated.interval_secs, 45);
        assert_eq!(updated.archive_grace_hours, 72);
        assert_eq!(updated.instance_wait_secs, 25);

        // 非法窗口（start >= end）仍被拒绝。
        let bad_patch = serde_json::json!({
            "default_max_tasks": 2,
            "windows": [
                { "days": "Mon", "start": "12:00", "end": "09:00", "all_day": false, "max_tasks": 2 }
            ]
        });
        assert!(base.from_global_patch_json(&bad_patch).is_err());
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-core from_settings_json_accepts_zero_max_tasks`
Expected: FAIL（`from_settings_json` 拒绝 `0`，且 `from_global_patch_json` 尚未定义）

- [ ] **Step 3: 实现 `calendar.rs` 改动**

1. 在 `from_settings_json`（约第 279 行）移除 `if default_max_tasks < 1` 校验，将缺失/类型错误文案改为 `"default_max_tasks must be a non-negative integer"`。
2. 在 `decode_window`（约第 541 行）移除 `if max_tasks < 1` 校验，将缺失/类型错误文案改为 `"max_tasks must be a non-negative integer"`。
3. 在 `impl ConcurrencyCalendar` 中新增 `from_global_patch_json`：

```rust
    /// 仅更新全局并发字段（`default_max_tasks` 与 `windows`），保留既有节拍与
    /// 归档/抢锁参数。任何非法字段都在此拒绝，保证调用方零落盘。
    pub fn from_global_patch_json(&self, value: &serde_json::Value) -> Result<Self, SettingsError> {
        let default_max_tasks = value
            .get("default_max_tasks")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                SettingsError("default_max_tasks must be a non-negative integer".into())
            })?;
        let default_max_tasks = u16::try_from(default_max_tasks).map_err(|_| {
            SettingsError(format!(
                "default_max_tasks must be <= {}, got {default_max_tasks}",
                u16::MAX
            ))
        })?;
        let raw_windows = value
            .get("windows")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| SettingsError("windows must be an array".into()))?;
        let mut windows = Vec::with_capacity(raw_windows.len());
        for (index, raw) in raw_windows.iter().enumerate() {
            windows.push(
                decode_window(raw)
                    .map_err(|error| SettingsError(format!("window #{index}: {error}")))?,
            );
        }
        Ok(Self {
            default_max_tasks,
            interval_secs: self.interval_secs,
            archive_grace_hours: self.archive_grace_hours,
            instance_wait_secs: self.instance_wait_secs,
            windows,
        })
    }
```

- [ ] **Step 4: 运行全 crate 测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-core`
Expected: PASS（全部测试通过）

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs
git commit -m "feat(kanban-core): allow zero concurrency limit and add global patch parser"
```

---

### Task 2: `yi-agent-kanban-runner` 钉住 0 并发与窗口合计口径的调度回归测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs:1733-1775`

**Interfaces:**
- Consumes: Task 1 中 `ConcurrencyCalendar` 的 `default_max_tasks = 0` 与 `ConcurrencyWindow { max_tasks: 0, .. }` 支持。
- Produces: 调度器对 `0` 并发上限与「窗口内普通会话 + 看板会话合计占满上限」的回归测试保护。

- [ ] **Step 1: 在 `dispatch.rs` 中新增回归测试**

紧接 `a_plain_non_board_turn_consumes_the_shared_budget` 之后新增两个测试：

```rust
    /// 默认或命中窗口的并发上限为 0 时，即使整机空闲也不派发任何看板任务。
    #[test]
    fn zero_concurrency_limit_pauses_kanban_dispatch_even_when_idle() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let state = state_dir(&project);
        let service = service_with_one_card(&project);
        let home = project.join("home");
        yi_agent_kanban_core::calendar::ConcurrencyCalendar {
            default_max_tasks: 0,
            ..Default::default()
        }
        .save_global_in(&home)
        .unwrap();

        let value = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 0 } }),
        )
        .unwrap();
        assert_eq!(value["kind"].as_str(), None, "limit=0 时不应派发：{value}");
        assert_eq!(
            crate::persist::read_board(&state)
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::Queued,
            "card must remain queued when concurrency limit is 0"
        );
    }

    /// 命中全天窗口（上限 5）时，普通会话 + 看板会话合计 5 个即占满不派发；
    /// 合计 4 个时仍有 1 个余量允许派发。
    #[test]
    fn window_limit_counts_plain_and_board_sessions_together() {
        let workdir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(workdir.path());
        let state = state_dir(&project);
        let service = service_with_one_card(&project);
        let home = project.join("home");
        yi_agent_kanban_core::calendar::ConcurrencyCalendar::from_toml(
            r#"
default_max_tasks = 1

[[window]]
days = "Mon-Sun"
all_day = true
max_tasks = 5
"#,
        )
        .unwrap()
        .save_global_in(&home)
        .unwrap();

        // 5 个运行中会话（例如 2 个普通会话 + 3 个看板会话）→ 余量为 0，不派发。
        let full = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 5 } }),
        )
        .unwrap();
        assert_eq!(full["kind"].as_str(), None, "5/5 时不应派发：{full}");
        assert_eq!(
            crate::persist::read_board(&state)
                .get(&yi_agent_kanban_core::card::CardId::new("card-1"))
                .unwrap()
                .state,
            yi_agent_kanban_core::card::CardState::Queued
        );

        // 降到 4 个运行中会话 → 余量为 1，允许派发。
        let open = dispatch_with_service(
            &service,
            &state,
            None,
            "driver/next",
            &json!({ "threads": [], "results": [], "sessions": { "running": 4 } }),
        )
        .unwrap();
        assert_eq!(open["kind"].as_str(), Some("launch"), "4/5 时应派发：{open}");
    }
```

- [ ] **Step 2: 运行测试验证**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner zero_concurrency_limit_pauses_kanban_dispatch_even_when_idle && cargo test -p yi-agent-kanban-runner window_limit_counts_plain_and_board_sessions_together`
Expected: PASS

- [ ] **Step 3: 核对 `kanban-runner` 中与 0 并发相关的旧测试（如有失败则修正）**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner settings`
Expected: 若有旧测试断言 `default_max_tasks: 0` 被拒，将其改为断言负数被拒并补充允许 `0` 的断言，重跑全绿。

- [ ] **Step 4: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs
git commit -m "test(kanban-runner): cover zero limit and shared window concurrency budget"
```

---

### Task 3: `yi-agent-app-server` 新增 `kanban/settingsRead` 与 `kanban/settingsWrite` RPC

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml:30-45`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs:20-60,500-600`（并在 `#[cfg(test)] mod tests` 补单测）

**Interfaces:**
- Consumes: `yi_agent_kanban_core::calendar::ConcurrencyCalendar::{load_global_in, from_global_patch_json, save_global_in, settings_json, limit_at}`, `crate::session_driver::running_sessions`
- Produces:
  - RPC `kanban/settingsRead`（Scope `Observe`）→ `{ default_max_tasks: number, windows: [...], effective_limit: number, running_sessions: number }`
  - RPC `kanban/settingsWrite`（Scope `Control`），参数 `{ default_max_tasks: number, windows: [...] }` → 同 `kanban/settingsRead` 返回结构

- [ ] **Step 1: 在 `yi-agent-app-server/Cargo.toml` 添加 `yi-agent-kanban-core` 依赖**

在 `yi-agent-supervisors` 附近添加：

```toml
# `kanban/settingsRead` / `kanban/settingsWrite` 直接复用全机时段并发日历模型与校验，
# 不经项目 daemon 转发，确保未装项目看板或 daemon 未启动时也能读写全机并发设置。
yi-agent-kanban-core = { path = "../yi-agent-kanban-core" }
```

- [ ] **Step 2: 写纯辅助函数与失败单测**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs` 的 `#[cfg(test)] mod tests` 中新增测试，覆盖：
1. `read_global_settings_in` 在目录为空时回退默认（`default_max_tasks = 3, windows = []`），并正确回填 `effective_limit` 与 `running_sessions`。
2. `write_global_settings_in` 写入 `default_max_tasks = 0` 和 `Mon-Fri 00:00-09:00 => 5`：
   - 保留既有文件中的 `interval_secs = 45`；
   - 返回归一化结果与对应 `now` 的 `effective_limit`；
   - 再次 `read_global_settings_in` 读回一致。
3. `write_global_settings_in` 收到非法窗口（`start >= end` 或负数）返回 `Err`，且**零落盘**（不创建也不覆盖已有文件）。

```rust
    #[test]
    fn settings_read_defaults_when_missing_and_reports_running_sessions() {
        use chrono::TimeZone;
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Local
            .with_ymd_and_hms(2026, 10, 1, 8, 0, 0)
            .single()
            .unwrap();
        let value = read_global_settings_in(Some(dir.path()), now, 2);
        assert_eq!(value["default_max_tasks"], 3);
        assert_eq!(value["windows"].as_array().unwrap().len(), 0);
        assert_eq!(value["effective_limit"], 3);
        assert_eq!(value["running_sessions"], 2);
    }

    #[test]
    fn settings_write_preserves_runtime_fields_and_allows_zero() {
        use chrono::TimeZone;
        let dir = tempfile::tempdir().unwrap();
        let initial = yi_agent_kanban_core::calendar::ConcurrencyCalendar {
            default_max_tasks: 3,
            interval_secs: 45,
            archive_grace_hours: 72,
            instance_wait_secs: 20,
            windows: Vec::new(),
        };
        initial.save_global_in(dir.path()).unwrap();

        let params = serde_json::json!({
            "default_max_tasks": 0,
            "windows": [
                { "days": "Mon-Fri", "start": "00:00", "end": "09:00", "all_day": false, "max_tasks": 5 }
            ]
        });
        // 2026-10-01 是周四 08:00，命中窗口 → effective_limit = 5
        let thursday_morning = chrono::Local
            .with_ymd_and_hms(2026, 10, 1, 8, 0, 0)
            .single()
            .unwrap();
        let written = write_global_settings_in(Some(dir.path()), &params, thursday_morning, 3)
            .expect("valid patch must succeed");
        assert_eq!(written["default_max_tasks"], 0);
        assert_eq!(written["effective_limit"], 5);
        assert_eq!(written["running_sessions"], 3);

        // 2026-10-01 周四 10:00，未命中窗口 → 回退默认 0
        let thursday_midday = chrono::Local
            .with_ymd_and_hms(2026, 10, 1, 10, 0, 0)
            .single()
            .unwrap();
        let reloaded_midday = read_global_settings_in(Some(dir.path()), thursday_midday, 1);
        assert_eq!(reloaded_midday["effective_limit"], 0);

        // 校验非并发字段未被覆盖
        let on_disk = yi_agent_kanban_core::calendar::ConcurrencyCalendar::load_global_in(dir.path());
        assert_eq!(on_disk.interval_secs, 45);
        assert_eq!(on_disk.archive_grace_hours, 72);
        assert_eq!(on_disk.instance_wait_secs, 20);
    }

    #[test]
    fn settings_write_rejects_invalid_payload_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Local::now();
        let bad = serde_json::json!({
            "default_max_tasks": 2,
            "windows": [
                { "days": "Mon", "start": "18:00", "end": "09:00", "all_day": false, "max_tasks": 2 }
            ]
        });
        let err = write_global_settings_in(Some(dir.path()), &bad, now, 0).unwrap_err();
        assert_eq!(err.code, -32602);
        let path = yi_agent_kanban_core::layout::global_settings_path_in(dir.path()).unwrap();
        assert!(!path.exists(), "invalid write must not touch disk");
    }
```

- [ ] **Step 3: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server settings_read_defaults_when_missing`
Expected: FAIL（`read_global_settings_in` / `write_global_settings_in` 尚未定义）

- [ ] **Step 4: 在 `rpc/kanban.rs` 实现辅助函数与两个 RPC 分支**

在 `rpc/kanban.rs` 中实现：

```rust
fn settings_payload(
    calendar: &yi_agent_kanban_core::calendar::ConcurrencyCalendar,
    now: chrono::DateTime<chrono::Local>,
    running_sessions: u32,
) -> serde_json::Value {
    let base = calendar.settings_json();
    let windows = base
        .get("windows")
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
    let default_max_tasks = base
        .get("default_max_tasks")
        .cloned()
        .unwrap_or_else(|| serde_json::json!(calendar.default_max_tasks));
    serde_json::json!({
        "default_max_tasks": default_max_tasks,
        "windows": windows,
        "effective_limit": calendar.limit_at(now),
        "running_sessions": running_sessions,
    })
}

fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn read_global_settings_in(
    home: Option<&Path>,
    now: chrono::DateTime<chrono::Local>,
    running_sessions: u32,
) -> serde_json::Value {
    let calendar = match home {
        Some(home) => yi_agent_kanban_core::calendar::ConcurrencyCalendar::load_global_in(home),
        None => yi_agent_kanban_core::calendar::ConcurrencyCalendar::default(),
    };
    settings_payload(&calendar, now, running_sessions)
}

fn write_global_settings_in(
    home: Option<&Path>,
    params: &serde_json::Value,
    now: chrono::DateTime<chrono::Local>,
    running_sessions: u32,
) -> Result<serde_json::Value, crate::protocol::RpcError> {
    let Some(home) = home else {
        return Err(crate::protocol::RpcError::internal(
            "HOME 未设置，无法保存全局看板设置",
        ));
    };
    let existing = yi_agent_kanban_core::calendar::ConcurrencyCalendar::load_global_in(home);
    let updated = existing
        .from_global_patch_json(params)
        .map_err(|error| crate::protocol::RpcError::invalid_params(error.to_string()))?;
    updated
        .save_global_in(home)
        .map_err(|error| crate::protocol::RpcError::internal(format!("保存全局看板设置失败：{error}")))?;
    Ok(settings_payload(&updated, now, running_sessions))
}
```

并在 `handle(...)` 的 `match req.method.as_str()` 中新增两个分支：

```rust
        "kanban/settingsRead" => {
            let home = current_home_dir();
            let running = crate::session_driver::running_sessions(state.threads);
            let payload = read_global_settings_in(home.as_deref(), chrono::Local::now(), running);
            write_response(state.hub, state.client, ok_response(id, payload)).await?;
        }
        "kanban/settingsWrite" => {
            if state.client_scope < crate::protocol::Scope::Control {
                write_response(
                    state.hub,
                    state.client,
                    err_response(
                        id,
                        crate::protocol::RpcError::insufficient_scope(
                            crate::protocol::Scope::Control,
                        ),
                    ),
                )
                .await?;
                return Ok(Flow::Continue);
            }
            let home = current_home_dir();
            let running = crate::session_driver::running_sessions(state.threads);
            let response = match write_global_settings_in(
                home.as_deref(),
                &req.params,
                chrono::Local::now(),
                running,
            ) {
                Ok(payload) => ok_response(id, payload),
                Err(error) => err_response(id, error),
            };
            write_response(state.hub, state.client, response).await?;
        }
```

- [ ] **Step 5: 运行 `yi-agent-app-server` 单元测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib rpc::kanban`
Expected: PASS

- [ ] **Step 6: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/Cargo.toml yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs
git commit -m "feat(app-server): add kanban/settingsRead and kanban/settingsWrite RPCs"
```

---

### Task 4: 前端数据层 `desktop/src/lib/kanbanSettings.ts` 与单元测试

**Files:**
- Create: `desktop/src/lib/kanbanSettings.ts`
- Create: `desktop/src/lib/kanbanSettings.test.ts`

**Interfaces:**
- Produces:
  - `WEEKDAYS`: 7 天定义 `{ en: "Mon".."Sun", zh: "一".."日" }[]`
  - `type KanbanConcurrencyWindow = { days: string; start: string; end: string; all_day: boolean; max_tasks: number }`
  - `type KanbanConcurrencySettings = { default_max_tasks: number; windows: KanbanConcurrencyWindow[]; effective_limit: number; running_sessions: number }`
  - `type KanbanSettingsDraft = { default_max_tasks: number; windows: KanbanConcurrencyWindow[] }`
  - `type KanbanSettingsCall = (method: "kanban/settingsRead" | "kanban/settingsWrite", params?: Record<string, unknown>) => Promise<unknown>`
  - `parseDays(spec: string): boolean[]`
  - `renderDays(flags: readonly boolean[]): string`
  - `validateKanbanSettings(draft: KanbanSettingsDraft): string | null`
  - `parseKanbanSettings(raw: unknown): KanbanConcurrencySettings`
  - `readKanbanSettings(call: KanbanSettingsCall): Promise<KanbanConcurrencySettings>`
  - `writeKanbanSettings(call: KanbanSettingsCall, draft: KanbanSettingsDraft): Promise<KanbanConcurrencySettings>`

- [ ] **Step 1: 写失败测试 `desktop/src/lib/kanbanSettings.test.ts`**

```ts
import { describe, expect, it, vi } from "vitest";
import {
  parseDays,
  parseKanbanSettings,
  readKanbanSettings,
  renderDays,
  validateKanbanSettings,
  writeKanbanSettings,
} from "./kanbanSettings";

describe("kanbanSettings days helpers", () => {
  it("parses ranges and lists into 7 weekday flags", () => {
    expect(parseDays("Mon-Fri")).toEqual([true, true, true, true, true, false, false]);
    expect(parseDays("Sat,Sun")).toEqual([false, false, false, false, false, true, true]);
    expect(parseDays("Mon,Wed-Fri")).toEqual([true, false, true, true, true, false, false]);
  });

  it("renders weekday flags back into compressed ranges", () => {
    expect(renderDays([true, true, true, true, true, false, false])).toBe("Mon-Fri");
    expect(renderDays([false, false, false, false, false, true, true])).toBe("Sat,Sun");
    expect(renderDays([true, false, true, true, true, false, false])).toBe("Mon,Wed-Fri");
  });
});

describe("validateKanbanSettings", () => {
  it("accepts zero limits and 24:00 end time", () => {
    expect(
      validateKanbanSettings({
        default_max_tasks: 0,
        windows: [
          { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
          { days: "Mon-Fri", start: "09:00", end: "24:00", all_day: false, max_tasks: 0 },
        ],
      }),
    ).toBeNull();
  });

  it("rejects start >= end, invalid time format, empty days, and out-of-range limits", () => {
    expect(
      validateKanbanSettings({ default_max_tasks: -1, windows: [] }),
    ).toContain("默认并发数");
    expect(
      validateKanbanSettings({
        default_max_tasks: 3,
        windows: [{ days: "", start: "00:00", end: "09:00", all_day: false, max_tasks: 2 }],
      }),
    ).toContain("至少选择一天");
    expect(
      validateKanbanSettings({
        default_max_tasks: 3,
        windows: [{ days: "Mon", start: "12:00", end: "09:00", all_day: false, max_tasks: 2 }],
      }),
    ).toContain("早于结束时间");
    expect(
      validateKanbanSettings({
        default_max_tasks: 3,
        windows: [{ days: "Mon", start: "24:00", end: "24:00", all_day: false, max_tasks: 2 }],
      }),
    ).toContain("开始时间");
  });
});

describe("parseKanbanSettings & RPC wrappers", () => {
  it("normalizes partial/malformed payloads safely", () => {
    const parsed = parseKanbanSettings({
      default_max_tasks: 0,
      effective_limit: 5,
      running_sessions: 2,
      windows: [
        { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
        "bad-entry",
      ],
    });
    expect(parsed).toEqual({
      default_max_tasks: 0,
      effective_limit: 5,
      running_sessions: 2,
      windows: [{ days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 }],
    });
  });

  it("invokes kanban/settingsRead and kanban/settingsWrite", async () => {
    const call = vi.fn().mockResolvedValue({
      default_max_tasks: 2,
      windows: [],
      effective_limit: 2,
      running_sessions: 1,
    });
    await readKanbanSettings(call);
    expect(call).toHaveBeenCalledWith("kanban/settingsRead", {});

    await writeKanbanSettings(call, { default_max_tasks: 0, windows: [] });
    expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
      default_max_tasks: 0,
      windows: [],
    });
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/kanbanSettings.test.ts`
Expected: FAIL（模块 `./kanbanSettings` 不存在）

- [ ] **Step 3: 实现 `desktop/src/lib/kanbanSettings.ts`**

实现上述所有导出函数与类型：
- `WEEKDAYS` 固定顺序 `Mon..Sun`（`一..日`）；
- `parseDays` 支持大小写不敏感的 3 字母缩写、逗号列表与 `X-Y` 连续段；
- `renderDays` 把长度 `>= 3` 的连续段压缩为 `X-Y`（长度 2 写 `Sat,Sun` 与后端 `calendar.rs` 保持一致）；
- `validateKanbanSettings` 检查 `0..=65535` 整数、非空星期、`start` 匹配 `/^([01]\d|2[0-3]):[0-5]\d$/`、`end` 匹配 `/^(([01]\d|2[0-3]):[0-5]\d|24:00)$/`、非全天时 `start < end`（按分钟数比较，`24:00` = `1440`）；
- `parseKanbanSettings` 过滤坏行、补安全默认值（`default_max_tasks` 缺省 `3`，`running_sessions` 缺省 `0`）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/lib/kanbanSettings.test.ts`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/kanbanSettings.ts desktop/src/lib/kanbanSettings.test.ts
git commit -m "feat(desktop): add kanban concurrency settings helpers and validation"
```

---

### Task 5: 桌面设置页组件 `desktop/src/components/SettingsKanbanTab.tsx` 与单测

**Files:**
- Create: `desktop/src/components/SettingsKanbanTab.tsx`
- Create: `desktop/src/components/SettingsKanbanTab.test.tsx`

**Interfaces:**
- Consumes: Task 4 中 `desktop/src/lib/kanbanSettings.ts` 的全部导出。
- Produces: `export function SettingsKanbanTab({ call, isMobile = false }: { call: KanbanSettingsCall; isMobile?: boolean })`

- [ ] **Step 1: 写失败测试 `desktop/src/components/SettingsKanbanTab.test.tsx`**

覆盖：
1. 挂载时调用 `kanban/settingsRead`，展示「当前生效上限」「当前活跃会话」、默认并发数与已有时段窗口。
2. 允许把默认并发数改为 `0` 并保存，确认发送 `kanban/settingsWrite` 且载荷包含 `default_max_tasks: 0`。
3. 点击「添加时段」新增默认规则（`Mon-Fri 00:00–09:00`，上限 `5`），可切换星期、切换「全天」、调整窗口顺序（上移/下移）、删除窗口。
4. 校验失败（例如 `start >= end`）时不发 RPC，渲染 `role="alert"`，保留用户输入。
5. 后端返回错误（例如权限不足）时展示后端错误文案，保留用户输入。

```tsx
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { SettingsKanbanTab } from "./SettingsKanbanTab";

describe("SettingsKanbanTab", () => {
  it("loads settings, displays live load, and saves zero default limit", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce({
        default_max_tasks: 3,
        windows: [
          { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
        ],
        effective_limit: 5,
        running_sessions: 2,
      })
      .mockResolvedValueOnce({
        default_max_tasks: 0,
        windows: [
          { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
        ],
        effective_limit: 5,
        running_sessions: 2,
      });

    render(<SettingsKanbanTab call={call} />);

    expect(await screen.findByText("当前生效上限")).toBeTruthy();
    expect(screen.getByTestId("kanban-effective-limit").textContent).toBe("5");
    expect(screen.getByTestId("kanban-running-sessions").textContent).toBe("2");

    const defaultInput = screen.getByLabelText("默认并发数") as HTMLInputElement;
    fireEvent.change(defaultInput, { target: { value: "0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
        default_max_tasks: 0,
        windows: [
          { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
        ],
      });
    });
  });

  it("blocks invalid time ranges client-side and preserves user input", async () => {
    const call = vi.fn().mockResolvedValueOnce({
      default_max_tasks: 3,
      windows: [
        { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
      ],
      effective_limit: 3,
      running_sessions: 0,
    });

    render(<SettingsKanbanTab call={call} />);
    const startInput = (await screen.findByLabelText("时段 1 开始时间")) as HTMLInputElement;
    fireEvent.change(startInput, { target: { value: "12:00" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(call).toHaveBeenCalledTimes(1);
    expect(startInput.value).toBe("12:00");
  });

  it("supports adding, reordering, and deleting windows", async () => {
    const call = vi.fn().mockResolvedValueOnce({
      default_max_tasks: 3,
      windows: [
        { days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 10 },
      ],
      effective_limit: 3,
      running_sessions: 0,
    });

    render(<SettingsKanbanTab call={call} />);
    await screen.findByLabelText("默认并发数");

    fireEvent.click(screen.getByRole("button", { name: "添加时段" }));
    expect(screen.getByLabelText("时段 2 并发上限")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "上移时段 2" }));
    expect((screen.getByLabelText("时段 1 并发上限") as HTMLInputElement).value).toBe("5");

    fireEvent.click(screen.getByRole("button", { name: "删除时段 1" }));
    expect(screen.queryByLabelText("时段 2 并发上限")).toBeNull();
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/SettingsKanbanTab.test.tsx`
Expected: FAIL（`SettingsKanbanTab` 尚不存在）

- [ ] **Step 3: 实现 `desktop/src/components/SettingsKanbanTab.tsx`**

实现完整组件：
- 仅使用 Tailwind v4 语义 token（`border-line` / `border-line-strong` / `bg-panel` / `bg-raised` / `text-fg` / `text-fg-muted` / `text-fg-subtle` / `text-fg-faint`）。
- 顶部实时负载卡片：`data-testid="kanban-effective-limit"` 与 `data-testid="kanban-running-sessions"`，注明「含普通会话与看板任务」，带「刷新」按钮。
- 默认并发数区域：`aria-label="默认并发数"`，`min={0}`，`max={65535}`，说明设为 `0` 暂停看板自动派发、不影响手动会话。
- 时段并发规则区域：
  - 说明按服务所在机器本地时间判定、命中从上到下第一条。
  - 每条窗口卡片（1-based 序号用于 `aria-label`）：
    - 7 个星期切换按钮（`aria-pressed`，最后唯一选中项 `disabled`）。
    - 全天复选框（勾选后禁用/隐藏起止时间）。
    - 开始/结束 24 小时文本输入（`aria-label="时段 ${i + 1} 开始时间"` / `"时段 ${i + 1} 结束时间"`，`placeholder="00:00"` / `"24:00"`）。
    - 并发上限数字输入（`aria-label="时段 ${i + 1} 并发上限"`，`min={0}`）。
    - 上移（`aria-label="上移时段 ${i + 1}"`）、下移（`aria-label="下移时段 ${i + 1}"`）、删除（`aria-label="删除时段 ${i + 1}"`）。
  - 「添加时段」按钮，追加 `{ days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 }`。
- 底部保存条：「保存」按钮（无变更或提交中禁用）、内联错误 `role="alert"`、成功提示「已保存」。
- `isMobile` 下主要按钮与输入框保持 `min-h-11`（44px 触控目标）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/components/SettingsKanbanTab.test.tsx`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/components/SettingsKanbanTab.tsx desktop/src/components/SettingsKanbanTab.test.tsx
git commit -m "feat(desktop): add SettingsKanbanTab for schedule-based concurrency limits"
```

---

### Task 6: 接入 `SettingsDialog`、`KanbanHeader`、`ProjectKanban` 与 `App.tsx`

**Files:**
- Modify: `desktop/src/components/SettingsDialog.tsx:30-160,210-280,440-462`
- Modify: `desktop/src/components/KanbanHeader.tsx:19-38,101-118,227-254`
- Modify: `desktop/src/components/ProjectKanban.tsx:87-120,400-460`
- Modify: `desktop/src/App.tsx:1220-1260,5510-5530,6138-6198`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`（或现有测试文件）
- Modify: `desktop/src/components/KanbanHeader.test.tsx`（如无则新建）

**Interfaces:**
- Consumes: Task 5 的 `SettingsKanbanTab`、Task 4 的 `KanbanSettingsCall`
- Produces:
  - `SettingsDialog` 导出 `SettingsTabId`，支持 `initialTab?: SettingsTabId` 与 `kanbanSettingsCall?: KanbanSettingsCall`
  - `KanbanHeader` / `ProjectKanban` 支持 `onOpenSettings?: () => void`
  - 点击看板顶栏「并发设置」直接打开 `SettingsDialog` 的「看板」Tab

- [ ] **Step 1: 为 `SettingsDialog` 和 `KanbanHeader` 编写失败测试**

1. 在 `SettingsDialog` 测试中增加用例：传入 `initialTab="kanban"` 与 `kanbanSettingsCall` 打开时，直接选中「看板」Tab 并渲染 `SettingsKanbanTab`。
2. 在 `KanbanHeader` 测试中增加用例：传入 `onOpenSettings` 时渲染「并发设置」按钮，点击触发回调；未传时不渲染。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/SettingsDialog.test.tsx src/components/KanbanHeader.test.tsx`
Expected: FAIL

- [ ] **Step 3: 修改 `SettingsDialog.tsx`、`KanbanHeader.tsx`、`ProjectKanban.tsx`、`App.tsx`**

1. `SettingsDialog.tsx`：
   - 在 `TABS` 中添加 `{ id: "kanban", label: "看板" }`，导出 `export type SettingsTabId = (typeof TABS)[number]["id"];`。
   - Props 增加 `initialTab?: SettingsTabId` 和 `kanbanSettingsCall?: KanbanSettingsCall`。
   - `visibleTabs` 过滤条件：当 `t.id === "kanban"` 且 `!kanbanSettingsCall` 时隐藏（与 `runtime` / `websearch` 同模式）。
   - 在 `open` 变为 `true` 的 `useEffect` 中：若 `initialTab` 在 `visibleTabs` 中，设置 `setActive(initialTab)`（若 `isMobile`，同时 `setPhonePane("panel")` 直接进入该分类页）。
   - 渲染面板分支加入：
     ```tsx
     ) : active === "kanban" && kanbanSettingsCall ? (
       <SettingsKanbanTab call={kanbanSettingsCall} isMobile={isMobile} />
     ```
2. `KanbanHeader.tsx`：
   - `KanbanHeaderProps` 新增 `onOpenSettings?: () => void`。
   - 在 `actions` 中「使用说明」前增加：
     ```tsx
     {onOpenSettings && (
       <button type="button" onClick={onOpenSettings} className={textButtonClass}>
         并发设置
       </button>
     )}
     ```
3. `ProjectKanban.tsx`：
   - Props 新增 `onOpenSettings?: () => void`，透传给 `<KanbanHeader onOpenSettings={onOpenSettings} ... />`。
4. `App.tsx`：
   - 新增 `const [settingsInitialTab, setSettingsInitialTab] = useState<SettingsTabId | undefined>(undefined);`。
   - 新增稳定回调 `kanbanSettingsCall`（参考 `kanbanCall`）：
     ```tsx
     const kanbanSettingsCall = useCallback<KanbanSettingsCall>(
       (method, params) => {
         const client = clientRef.current;
         if (!client) return Promise.reject(new Error("未连接到服务端"));
         return client.request(method, params ?? {});
       },
       [],
     );
     ```
   - `ProjectKanban` 传 `onOpenSettings={() => { setSettingsInitialTab("kanban"); prefs.setSettingsOpen(true); }}`。
   - `SettingsDialog` 传 `initialTab={settingsInitialTab}`、`kanbanSettingsCall={kanbanSettingsCall}`，并在 `onClose` 里调用 `setSettingsInitialTab(undefined); prefs.setSettingsOpen(false);`。

- [ ] **Step 4: 运行前端全量测试与构建确认通过**

Run: `cd desktop && npm test && npm run build`
Expected: PASS，零 TypeScript 错误、零构建失败

- [ ] **Step 5: 提交**

```bash
git add desktop/src/components/SettingsDialog.tsx desktop/src/components/KanbanHeader.tsx desktop/src/components/ProjectKanban.tsx desktop/src/App.tsx desktop/src/components/SettingsDialog.test.tsx desktop/src/components/KanbanHeader.test.tsx
git commit -m "feat(desktop): wire kanban concurrency settings tab and header shortcut"
```

---

### Task 7: 全量验证与项目进度同步

**Files:**
- Modify: `docs/project-management/` 下对应模块文件与 `docs/project-management/README.md`（若看板模块清单有对应条目，同步勾选 `[x]` 并附代码位置与验证命令）

- [ ] **Step 1: 格式化并运行后端 CI 全套门禁**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: 24 项门禁全绿

- [ ] **Step 2: 运行前端全量单测与构建**

Run: `cd desktop && npm test && npm run build`
Expected: 全绿

- [ ] **Step 3: 同步项目进度文档（如有对应条目）并提交**

```bash
git status
# 若有更新 docs/project-management/，提交：
git add docs/project-management/
git commit -m "docs: update kanban concurrency settings progress"
```
