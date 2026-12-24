# CES Demo 模式开关与首轮延迟重命名 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在「设置 -> 特色功能」新增「CES Demo 模式」开关（`ces_demo_enabled`），开启后将首轮会话自动重命名推迟到主 turn 正常完成并落盘后再异步发起，避免单并发板卡上的请求并发。

**Architecture:** 沿用 `preferences.json` 宿主偏好 + `ui/settings/read|write` + 进程级 `AtomicBool` 闸门（新增 `ces_demo_gate.rs`）模式，在 `turn_driver.rs` 按闸门状态决定首轮重命名是立即 spawn 还是延迟到 `persist_and_finish_turn` 之后且 `TurnStatus::Completed` 时再 spawn；桌面端新增 `lib/cesDemo.ts` 并接入 `App.tsx`、`useHandshakeRecovery.ts`、`MainLayout.tsx`、`SettingsDialog.tsx`、`SettingsFeaturesTab.tsx` 与中英文 i18n。

**Tech Stack:** Rust (`yi-agent-app-server`, `tokio`, `serde_json`, `cargo nextest`), TypeScript / React (`desktop`, `vitest`, `@testing-library/react`).

## Global Constraints

- 配置键名固定为 `ces_demo_enabled`，默认 `false`，缺文件 / 损坏 JSON / 缺键 / 非布尔一律 fail-closed 为 `false`。
- `ui/settings/write` 对非布尔 `ces_demo_enabled` 返回 `-32602`（`RpcError::invalid_params("ces_demo_enabled must be a boolean")`），且不得部分落盘同一请求中的其它键。
- 开启 CES Demo 时采用方案 B：主 turn `persist_and_finish_turn` 完成（落盘且 `TurnEvent::Finished` 已发出）后，仅当本轮终态为 `TurnStatus::Completed` 时才 `tokio::spawn(generate_title_for_first_input(...))`；启动失败、执行出错（`Failed`）或用户中断（`Interrupted`）均跳过重命名，保留兜底截断标题。
- 关闭 CES Demo 时行为与现状完全一致（首轮开始时立即并发 spawn）。
- 代码提交前须在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci` 全绿，桌面端跑 `cd desktop && npm test` 与 `npx tsc --noEmit` 全绿；同步更新 `docs/project-management/` 对应进度文件与 `README.md`。
- Commit message 使用 conventional commits（首行 <= 72 字符），不要写 `Co-Authored-By`。

---

### Task 1: 后端持久化 `settings_store` 与运行期闸门 `ces_demo_gate`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/ces_demo_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`

**Interfaces:**
- Produces:
  - `crate::settings_store::CES_DEMO_KEY: &str` (`"ces_demo_enabled"`)
  - `crate::settings_store::load_ces_demo_enabled(workdir: &Path) -> bool`
  - `crate::settings_store::save_ces_demo_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()>`
  - `crate::ces_demo_gate::set_ces_demo_enabled(enabled: bool)`
  - `crate::ces_demo_gate::is_process_ces_demo_enabled() -> bool`
  - `#[cfg(test)] crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK: tokio::sync::Mutex<()>`
  - `#[cfg(test)] crate::ces_demo_gate::CesDemoGateGuard::set(enabled: bool) -> Self`

- [ ] **Step 1: 在 `settings_store.rs` 编写失败单测**

在 `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` 的 `mod tests` 中（紧邻 `live_stage_enabled` 测试后）添加：

```rust
    #[test]
    fn ces_demo_defaults_to_false_and_round_trips() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(!load_ces_demo_enabled(dir.path()));

        save_ces_demo_enabled(dir.path(), true).unwrap();
        assert!(load_ces_demo_enabled(dir.path()));

        save_ces_demo_enabled(dir.path(), false).unwrap();
        assert!(!load_ces_demo_enabled(dir.path()));
    }

    #[test]
    fn ces_demo_fails_closed_on_invalid_json_or_type_and_preserves_other_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = preferences_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        std::fs::write(&path, r#"{"ces_demo_enabled":"yes","live_stage_enabled":true}"#).unwrap();
        assert!(!load_ces_demo_enabled(dir.path()));

        save_ces_demo_enabled(dir.path(), true).unwrap();
        assert!(load_ces_demo_enabled(dir.path()));
        assert!(load_live_stage_enabled(dir.path()));

        std::fs::write(&path, "not json").unwrap();
        assert!(!load_ces_demo_enabled(dir.path()));
    }
```

- [ ] **Step 2: 运行单测确认编译失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(ces_demo_)'`
Expected: FAIL（`load_ces_demo_enabled` / `save_ces_demo_enabled` 未定义）。

- [ ] **Step 3: 实现 `settings_store.rs` 读写与新建 `ces_demo_gate.rs`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` 中紧邻 `save_live_stage_enabled` 后添加：

```rust
/// `preferences.json` 里 CES Demo 模式开关的键名（「特色功能」页）。
pub const CES_DEMO_KEY: &str = "ces_demo_enabled";

/// 读 CES Demo 模式开关。缺文件 / 损坏 / 缺键 / 非布尔值一律回退 `false`（fail-closed）。
pub fn load_ces_demo_enabled(workdir: &Path) -> bool {
    let path = preferences_path(workdir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value.get(CES_DEMO_KEY).and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// 写 CES Demo 模式开关：读-改-写，保留其它顶层键，原子替换。
pub fn save_ces_demo_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()> {
    set_object_value(workdir, CES_DEMO_KEY, serde_json::Value::Bool(enabled))
}
```

新建 `yi-agent-rs/crates/yi-agent-app-server/src/ces_demo_gate.rs`：

```rust
//! CES Demo 模式（`ces_demo_enabled`）的运行期闸门。
//!
//! 启动时从 `preferences.json` 载入，经 `ui/settings/write` 热切换。开启后用于启用
//! CES 现场演示专用限制与约束（例如单并发板卡下推迟首轮自动重命名）。

use std::sync::atomic::{AtomicBool, Ordering};

static CES_DEMO_ENABLED: AtomicBool = AtomicBool::new(false);

/// 更新进程级 CES Demo 运行期闸门（启动载入与 `ui/settings/write` 写入后调用）。
pub fn set_ces_demo_enabled(enabled: bool) {
    CES_DEMO_ENABLED.store(enabled, Ordering::Relaxed);
}

/// 读取进程级 CES Demo 运行期闸门当前状态。
pub fn is_process_ces_demo_enabled() -> bool {
    CES_DEMO_ENABLED.load(Ordering::Relaxed)
}

/// 串行化所有读写 [`CES_DEMO_ENABLED`] 的测试，避免并行测试互相踩踏进程级状态。
#[cfg(test)]
pub(crate) static CES_DEMO_GATE_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

/// RAII 守卫：在测试作用域内设置闸门值，离开（含 panic）时复位为 `false`。
#[cfg(test)]
pub(crate) struct CesDemoGateGuard;

#[cfg(test)]
impl CesDemoGateGuard {
    pub(crate) fn set(enabled: bool) -> Self {
        set_ces_demo_enabled(enabled);
        Self
    }
}

#[cfg(test)]
impl Drop for CesDemoGateGuard {
    fn drop(&mut self) {
        set_ces_demo_enabled(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gate_guard_sets_and_resets_to_false() {
        let _lock = CES_DEMO_GATE_TEST_LOCK.lock().await;
        set_ces_demo_enabled(false);
        assert!(!is_process_ces_demo_enabled());
        {
            let _guard = CesDemoGateGuard::set(true);
            assert!(is_process_ces_demo_enabled());
        }
        assert!(!is_process_ces_demo_enabled());
    }
}
```

在 `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` 中注册模块：

```rust
pub mod ces_demo_gate;
```

- [ ] **Step 4: 运行单测确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(ces_demo_) | test(gate_guard_sets_and_resets_to_false)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/ces_demo_gate.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/lib.rs
git commit -m "feat(app-server): add ces_demo_enabled persistence and runtime gate"
```

---

### Task 2: 接入 `ui/settings/read|write` 与四处启动载入点

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`

**Interfaces:**
- Consumes: Task 1 的 `settings_store::{CES_DEMO_KEY, load_ces_demo_enabled, save_ces_demo_enabled}`、`ces_demo_gate::{set_ces_demo_enabled, is_process_ces_demo_enabled, CES_DEMO_GATE_TEST_LOCK, CesDemoGateGuard}`。
- Produces: JSON-RPC `ui/settings/read` 返回 `"ces_demo_enabled": bool`，`ui/settings/write` 接收 `"ces_demo_enabled": bool`（非布尔返 `-32602`）并热切换闸门；进程启动时从 `preferences.json` 载入闸门。

- [ ] **Step 1: 在 `server/tests/model_settings.rs` 编写失败集成测试**

参照该文件中 `live_stage_enabled` 测试（第 1913-2060 行），追加 3 个用例：
1. `ui_settings_read_defaults_ces_demo_to_false`：默认读取 `ces_demo_enabled == false`。
2. `ui_settings_write_ces_demo_round_trips_and_toggles_gate`：先获取 `CES_DEMO_GATE_TEST_LOCK.lock().await` 与 `CesDemoGateGuard::set(false)`，调用 `ui/settings/write` 写 `true`，断言 `is_process_ces_demo_enabled() == true` 且 `ui/settings/read` 返回 `true`；再写 `false`，断言闸门与读回均为 `false`。
3. `ui_settings_write_rejects_non_bool_ces_demo_without_partial_write`：同时传 `{"ces_demo_enabled": "true", "theme": "light"}`，断言返回 `-32602` 且 `theme` 与 `ces_demo_enabled` 均未改写。

- [ ] **Step 2: 运行新增集成测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(ui_settings_.*ces_demo)'`
Expected: FAIL（`ces_demo_enabled` 尚未接入 `rpc/ui.rs`）。

- [ ] **Step 3: 修改 `rpc/ui.rs` 与四处启动入口**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`：
   - `ui/settings/read`：读取 `let ces_demo_enabled = crate::settings_store::load_ces_demo_enabled(workdir);`，在响应 JSON 中加入 `crate::settings_store::CES_DEMO_KEY: ces_demo_enabled,`。
   - `ui/settings/write` 校验段（紧邻 `requested_live_stage` 后）：
     ```rust
     let requested_ces_demo = match req.params.get(crate::settings_store::CES_DEMO_KEY) {
         None => None,
         Some(v) => match v.as_bool() {
             Some(enabled) => Some(enabled),
             None => {
                 state
                     .err(
                         id,
                         RpcError::invalid_params("ces_demo_enabled must be a boolean"),
                     )
                     .await?;
                 return Ok(Flow::Continue);
             }
         },
     };
     ```
   - `ui/settings/write` 落盘段（紧邻 `requested_live_stage` 后）：
     ```rust
     if let Some(enabled) = requested_ces_demo {
         let workdir = state.theme_handle.workdir();
         if let Err(error) = crate::settings_store::save_ces_demo_enabled(workdir, enabled) {
             state.err(id, RpcError::internal(error.to_string())).await?;
             return Ok(Flow::Continue);
         }
         crate::ces_demo_gate::set_ces_demo_enabled(enabled);
     }
     ```
2. 在以下四处紧邻 `set_live_preview_enabled(load_live_stage_enabled(&cfg.workdir))` 添加启动载入：
   - `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`（两处，约第 95 行与第 207 行）
   - `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`（约第 240 行）
   - `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`（约第 159 行）
   ```rust
   crate::ces_demo_gate::set_ces_demo_enabled(
       crate::settings_store::load_ces_demo_enabled(&cfg.workdir),
   );
   ```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(ui_settings_.*ces_demo)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/ws.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs
git commit -m "feat(app-server): wire ces_demo_enabled into ui settings RPC and startup"
```

---

### Task 3: `turn_driver.rs` 按 CES Demo 开关延迟首轮重命名

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/title.rs`

**Interfaces:**
- Consumes: `crate::ces_demo_gate::is_process_ces_demo_enabled()`、`crate::protocol::{Notification, TurnStatus}`、`generate_title_for_first_input`。
- Produces: 开启 CES Demo 时首轮重命名延迟至 `persist_and_finish_turn` 之后且仅当 `TurnStatus::Completed` 时触发；失败/中断跳过；关闭时保持并发。

- [ ] **Step 1: 在 `server/tests/title.rs` 编写 3 个失败集成测试**

使用 `CES_DEMO_GATE_TEST_LOCK.lock().await` 与 `CesDemoGateGuard::set(true)`，编写以下三个用例：
1. `ces_demo_defers_first_turn_title_until_after_main_turn_completes`：
   - 构造自定义 `DeferredCheckProvider`：通过 `AtomicUsize` 记录当前在途请求数 `in_flight` 与最大并发数 `max_in_flight`，主 turn 请求（`system` 不含标题指令或带 tools）延迟 150ms 后返回，标题请求立刻返回 `"演示标题"`。
   - 验证：主 turn 完成后，最终 meta 标题更新为 `"演示标题"` 且收到 `thread/titleChanged`，并且整个过程中 `max_in_flight == 1`（主 turn 与重命名请求零并发）。
2. `ces_demo_skips_first_turn_title_when_turn_fails`：
   - 构造主 turn 返回 `ProviderError`、标题请求计数器 `title_calls: AtomicUsize` 的 Provider。
   - 读到 `turn/completed`（`status: "failed"`）后等待 150ms，验证 `title_calls == 0` 且 meta 标题仍为兜底截断文本。
3. `ces_demo_skips_first_turn_title_when_turn_is_interrupted`：
   - 构造主 turn 挂起等待取消、标题请求计数器 `title_calls: AtomicUsize` 的 Provider。
   - 发出 `turn/start`，收到 `turn/started` 后立即发 `turn/interrupt`，读到 `turn/completed`（`status: "interrupted"`）后等待 150ms，验证 `title_calls == 0` 且 meta 标题仍为兜底截断文本。

- [ ] **Step 2: 运行新增测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(ces_demo_)'`
Expected: FAIL（当前无论开关状态都会在 turn 开始时立即并发发起重命名）。

- [ ] **Step 3: 修改 `turn_driver.rs` 实现延迟重命名与终态判定**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`：
1. 在原 `store.touch` 区块（约第 499-515 行）：
   ```rust
   let mut deferred_title_fallback: Option<String> = None;
   if !user_prompt.trim().is_empty() {
       match store.touch(&thread_id, Some(&user_prompt)) {
           Ok(true) => {
               let fallback = crate::thread_store::title_from(&user_prompt);
               if crate::ces_demo_gate::is_process_ces_demo_enabled() {
                   deferred_title_fallback = Some(fallback);
               } else {
                   tokio::spawn(generate_title_for_first_input(
                       thread_id.clone(),
                       user_prompt.clone(),
                       fallback,
                       Arc::clone(&provider),
                       config.clone(),
                       Arc::clone(&store),
                       Arc::clone(&hub),
                   ));
               }
           }
           Ok(false) => {}
           Err(e) => eprintln!("[app-server] failed to update meta for {thread_id}: {e}"),
       }
   }
   ```
2. 在进入内层 `select!` 循环前声明 `let mut turn_completed_normally = false;`。
3. 在 `for n in notifications` 循环内（约第 878 行）检测终态：
   ```rust
   if let crate::protocol::Notification::TurnCompleted {
       status: crate::protocol::TurnStatus::Completed,
       ..
   } = &n
   {
       turn_completed_normally = true;
   }
   ```
4. 在 `persist_and_finish_turn(...).await;` 之后（约第 1169 行）：
   ```rust
   if turn_completed_normally
       && let Some(fallback) = deferred_title_fallback.take()
   {
       tokio::spawn(generate_title_for_first_input(
           thread_id.clone(),
           user_prompt.clone(),
           fallback,
           Arc::clone(&provider),
           config.clone(),
           Arc::clone(&store),
           Arc::clone(&hub),
       ));
   }
   ```

- [ ] **Step 4: 运行所有标题测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(title) | test(ces_demo_)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/title.rs
git commit -m "feat(app-server): defer first-turn title generation when CES Demo is enabled"
```

---

### Task 4: 桌面端 `cesDemo` 工具模块、i18n 与设置页 UI 接线

**Files:**
- Create: `desktop/src/lib/cesDemo.ts`
- Create: `desktop/src/lib/cesDemo.test.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts`
- Modify: `desktop/src/components/SettingsFeaturesTab.tsx`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/App.tsx`
- Test: `desktop/src/components/SettingsFeaturesTab.test.tsx`
- Test: `desktop/src/components/SettingsDialog.test.tsx`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: 后端 `ui/settings/read` 与 `ui/settings/write` 的 `ces_demo_enabled` 字段。
- Produces:
  - `desktop/src/lib/cesDemo.ts`: `CES_DEMO_KEY`, `parseCesDemo`, `cesDemoFromSettings`, `writeCesDemo`
  - `SettingsFeaturesTab` / `SettingsDialog` / `MainLayout` 新增 `cesDemoEnabled?: boolean`、`onToggleCesDemo?: (next: boolean) => void` props。

- [ ] **Step 1: 编写 `desktop/src/lib/cesDemo.test.ts` 与 `SettingsFeaturesTab.test.tsx` 失败测试**

新建 `desktop/src/lib/cesDemo.test.ts`：

```ts
import { describe, expect, it, vi } from "vitest";
import {
  CES_DEMO_KEY,
  cesDemoFromSettings,
  parseCesDemo,
  writeCesDemo,
} from "./cesDemo";
import { RPC } from "./routes";

describe("cesDemo helpers", () => {
  it("parses only strict boolean true", () => {
    expect(parseCesDemo(true)).toBe(true);
    expect(parseCesDemo(false)).toBe(false);
    expect(parseCesDemo("true")).toBe(false);
    expect(parseCesDemo(1)).toBe(false);
    expect(parseCesDemo(null)).toBe(false);
    expect(parseCesDemo(undefined)).toBe(false);
  });

  it("extracts ces_demo_enabled from settings payload with fail-closed fallback", () => {
    expect(cesDemoFromSettings({ [CES_DEMO_KEY]: true })).toBe(true);
    expect(cesDemoFromSettings({ [CES_DEMO_KEY]: false })).toBe(false);
    expect(cesDemoFromSettings({})).toBe(false);
    expect(cesDemoFromSettings(null)).toBe(false);
  });

  it("writes ces_demo_enabled via ui/settings/write", async () => {
    const call = vi.fn().mockResolvedValue({ ok: true });
    await writeCesDemo(call, true);
    expect(call).toHaveBeenCalledWith(RPC.uiSettingsWrite, {
      [CES_DEMO_KEY]: true,
    });
  });
});
```

在 `desktop/src/components/SettingsFeaturesTab.test.tsx` 补充：
- 传入 `cesDemoEnabled={false}` 与 `onToggleCesDemo` 时渲染 checkbox，点击后以 `true` 回调；
- 未传 `cesDemoEnabled`/`onToggleCesDemo` 或 `isMobile={true}` 时不渲染。

- [ ] **Step 2: 运行前端单测确认失败**

Run: `cd desktop && npx vitest run src/lib/cesDemo.test.ts src/components/SettingsFeaturesTab.test.tsx`
Expected: FAIL（`./cesDemo` 尚不存在）。

- [ ] **Step 3: 实现 `desktop/src/lib/cesDemo.ts`、i18n 文案与 UI 全链路接线**

1. 新建 `desktop/src/lib/cesDemo.ts`：
   ```ts
   import { RPC } from "./routes";

   /** `preferences.json` 中「CES Demo 模式」开关的键名（设置 → 特色功能）。 */
   export const CES_DEMO_KEY = "ces_demo_enabled";

   /** 只认严格布尔 `true`，其余一律 fail-closed 为 `false`。 */
   export function parseCesDemo(raw: unknown): boolean {
     return raw === true;
   }

   /** 从 `ui/settings/read` 应答里提取 CES Demo 开关；缺省或非布尔回退 `false`。 */
   export function cesDemoFromSettings(
     settings: Record<string, unknown> | null | undefined,
   ): boolean {
     if (!settings || typeof settings !== "object") return false;
     return parseCesDemo(settings[CES_DEMO_KEY]);
   }

   /** 经 `ui/settings/write` 持久化 CES Demo 开关。 */
   export async function writeCesDemo(
     call: (method: string, params: Record<string, unknown>) => Promise<unknown>,
     enabled: boolean,
   ): Promise<void> {
     await call(RPC.uiSettingsWrite, { [CES_DEMO_KEY]: enabled });
   }
   ```
2. 在 `desktop/src/lib/i18n/messages/zh/settings.ts` 与 `en/settings.ts` 添加 `settings.features.cesDemo`、`settings.features.cesDemoToggle`、`settings.features.cesDemoHint`（精确文案见 spec §3.5）。
3. 在 `desktop/src/components/SettingsFeaturesTab.tsx` 新增 `cesDemoEnabled?: boolean` 与 `onToggleCesDemo?: (next: boolean) => void` props，在 `showLiveStage` 区块后渲染对应 checkbox 与说明文案。
4. 在 `desktop/src/components/SettingsDialog.tsx`、`desktop/src/components/MainLayout.tsx` 透传 `cesDemoEnabled` 与 `onToggleCesDemo`（非移动端传入，与 `liveStageEnabled` 同口径）。
5. 在 `desktop/src/hooks/useHandshakeRecovery.ts` 读取 `ui/settings/read` 的 `ces_demo_enabled`，受 `cesDemoTouchedRef` 守卫后调 `setCesDemoEnabled(cesDemoFromSettings(settings))`。
6. 在 `desktop/src/App.tsx` 新增 `cesDemoEnabled` state、`cesDemoTouchedRef`、`onToggleCesDemo`（`writeCesDemo` 成功后 `setCesDemoEnabled(next)`）并传入 `useHandshakeRecovery` 与 `MainLayout`。
7. 在 `desktop/src/components/SettingsDialog.test.tsx` 与 `desktop/src/App.test.tsx` 补充透传、切换触发 `ui/settings/write` 及握手恢复测试。

- [ ] **Step 4: 运行前端测试与类型检查**

Run: `cd desktop && npx vitest run src/lib/cesDemo.test.ts src/components/SettingsFeaturesTab.test.tsx src/components/SettingsDialog.test.tsx && npx tsc --noEmit`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/cesDemo.ts \
        desktop/src/lib/cesDemo.test.ts \
        desktop/src/lib/i18n/messages/zh/settings.ts \
        desktop/src/lib/i18n/messages/en/settings.ts \
        desktop/src/components/SettingsFeaturesTab.tsx \
        desktop/src/components/SettingsFeaturesTab.test.tsx \
        desktop/src/components/SettingsDialog.tsx \
        desktop/src/components/SettingsDialog.test.tsx \
        desktop/src/components/MainLayout.tsx \
        desktop/src/hooks/useHandshakeRecovery.ts \
        desktop/src/App.tsx \
        desktop/src/App.test.tsx
git commit -m "feat(desktop): add CES Demo Mode toggle in Features settings"
```

---

### Task 5: 全量验证与项目进度文档更新

**Files:**
- Modify: `docs/project-management/desktop.md`（或对应模块进度文件）
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: Task 1–4 全部改动。
- Produces: 全量 CI 通过证明与更新后的项目进度追踪。

- [ ] **Step 1: 跑 Rust 格式化与完整 CI**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: 全部绿灯，无 clippy/fmt/test 失败。

- [ ] **Step 2: 跑桌面端全量测试与构建检查**

Run: `cd desktop && npm test && npx tsc --noEmit`
Expected: 全部绿灯。

- [ ] **Step 3: 更新项目进度文档**

在 `docs/project-management/` 对应模块文件登记「特色功能新增 CES Demo 模式开关与首轮延迟重命名」（状态 `[x]`，附代码路径与测试命令判据），同步更新 `docs/project-management/README.md` 计数。

- [ ] **Step 4: Commit**

```bash
git add docs/project-management/
git commit -m "docs(project-management): record CES Demo mode toggle and deferred title rename"
```
