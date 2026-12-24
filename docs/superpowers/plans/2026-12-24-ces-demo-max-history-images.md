# CES Demo 模式自动启用历史图片上限为 1 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 开启「CES Demo 模式」时，运行期自动将生效的历史图片数量上限（`vision.max_history_images`）收窄为 `1`（不改写 `settings.json`，关闭后自动恢复原设置），并在桌面端 CES Demo 开关下方注释中明确说明该行为。

**Architecture:** 将进程级 `ces_demo_gate` 闸门下沉到 `yi-agent-runtime::ces_demo_gate`，由 `yi-agent-app-server::ces_demo_gate` 重新导出同一份 `AtomicBool` 状态；在 `yi-agent-runtime::live_settings::binding::resolve_operation()` 中统一通过 `ces_demo_gate::effective_max_history_images()` 收窄 `vision.max_history_images`，从而用一处真源同时覆盖主会话热快照、切模型/探测热应用、子代理以及 `/context` 卡片；在 `app-server` 的 `/context` 无绑定兜底路径同步调用同一辅助函数；最后更新桌面端中英文 `settings.features.cesDemoHint` 注释文案并补充测试与项目进度文档。

**Tech Stack:** Rust (`yi-agent-runtime`, `yi-agent-app-server`), TypeScript/React (`desktop`), Vitest, `just ci`

**Global Constraints:**
- 严禁在 `main` 分支直接修改或提交；必须在独立 worktree 分支完成开发、验证与提交。
- 不得修改 `settings.json` 或写入 `vision.max_history_images` 到磁盘。
- 所有读写进程级 `CES_DEMO_ENABLED` 的 Rust 测试必须串行持有 `CES_DEMO_GATE_TEST_LOCK` 并通过 `CesDemoGateGuard` 复位，防止并行测试互相污染。
- 代码改动提交前必须运行 `cargo fmt --all` 和 `just ci` 全绿，桌面端需通过 `npm test` 与 `npm run typecheck`。

---

## 文件变更清单

| 操作 | 路径 | 职责 |
|---|---|---|
| 新建 | `yi-agent-rs/crates/yi-agent-runtime/src/ces_demo_gate.rs` | 进程级 CES Demo 闸门、`CES_DEMO_MAX_HISTORY_IMAGES = 1`、`effective_max_history_images()` 与单元测试 |
| 修改 | `yi-agent-rs/crates/yi-agent-runtime/src/lib.rs` | 导出 `pub mod ces_demo_gate;` |
| 修改 | `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/binding.rs` | `resolve_operation()` 通过 `ces_demo_gate::effective_max_history_images()` 解析 `max_history_images` 并新增单测 |
| 修改 | `yi-agent-rs/crates/yi-agent-app-server/src/ces_demo_gate.rs` | 改为 re-export `yi_agent_runtime::ces_demo_gate` 的函数与常量，保留本地测试锁/守卫 |
| 修改 | `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/context_read.rs` | 无 `live_settings` 绑定时的冷态/热态兜底同步套用 `effective_max_history_images()` |
| 修改 | `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/context_read.rs` | 新增 CES Demo 开关联动 `/context` 的端到端测试（开启压到 1、关闭恢复、不写脏 `settings.json`） |
| 修改 | `desktop/src/lib/i18n/messages/zh/settings.ts` | 更新 `settings.features.cesDemoHint` 中文注释 |
| 修改 | `desktop/src/lib/i18n/messages/en/settings.ts` | 更新 `settings.features.cesDemoHint` 英文注释 |
| 修改 | `desktop/src/components/SettingsFeaturesTab.test.tsx` | 断言 CES Demo 开关下方注释包含历史图片上限自动设为 1 的说明 |
| 修改 | `docs/project-management/yi-agent-runtime.md`、`yi-agent-app-server.md`、`desktop.md`、`README.md` | 同步登记已完成需求与计数 |

---

### Task 1: 在 `yi-agent-runtime` 新增 `ces_demo_gate` 模块

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-runtime/src/ces_demo_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/lib.rs`

- [ ] **Step 1: 新建 `yi-agent-rs/crates/yi-agent-runtime/src/ces_demo_gate.rs`（含单元测试）**

写入完整实现与测试：

```rust
//! CES Demo 模式（`ces_demo_enabled`）的进程级运行期闸门。
//!
//! 由宿主在启动时从 `preferences.json` 载入，并经 `ui/settings/write` 热切换。
//! 下沉到 `yi-agent-runtime` 是为了作为唯一真源同时服务运行期设置解析
//! （如自动将 `vision.max_history_images` 生效上限收窄为 1）与 `app-server`
//! 的演示约束（如推迟首轮自动重命名）。CLI 默认不打开此闸门，保持 `false`。

use std::sync::atomic::{AtomicBool, Ordering};

/// CES Demo 模式开启时，历史图片数量上限（`vision.max_history_images`）的强制生效值。
pub const CES_DEMO_MAX_HISTORY_IMAGES: u32 = 1;

static CES_DEMO_ENABLED: AtomicBool = AtomicBool::new(false);

/// 更新进程级 CES Demo 运行期闸门（启动载入与 `ui/settings/write` 写入后调用）。
pub fn set_ces_demo_enabled(enabled: bool) {
    CES_DEMO_ENABLED.store(enabled, Ordering::Relaxed);
}

/// 读取进程级 CES Demo 运行期闸门当前状态。
pub fn is_process_ces_demo_enabled() -> bool {
    CES_DEMO_ENABLED.load(Ordering::Relaxed)
}

/// 计算当前生效的用户历史图片数量上限。
///
/// - CES Demo 开启时：强制返回 `Some(1)`，即便用户曾手动配置更大值也压到 1，
///   且不改写磁盘上的 `settings.json`。
/// - CES Demo 关闭时：原样返回用户配置 `configured`。
pub fn effective_max_history_images(configured: Option<u32>) -> Option<u32> {
    if is_process_ces_demo_enabled() {
        Some(CES_DEMO_MAX_HISTORY_IMAGES)
    } else {
        configured
    }
}

/// 串行化所有读写 [`CES_DEMO_ENABLED`] 的测试，避免并行测试互相踩踏进程级状态。
#[cfg(test)]
pub(crate) static CES_DEMO_GATE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

    #[test]
    fn gate_guard_sets_and_resets_to_false() {
        let _lock = CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set_ces_demo_enabled(false);
        assert!(!is_process_ces_demo_enabled());
        {
            let _guard = CesDemoGateGuard::set(true);
            assert!(is_process_ces_demo_enabled());
        }
        assert!(!is_process_ces_demo_enabled());
    }

    #[test]
    fn effective_max_history_images_caps_to_one_only_when_ces_demo_is_enabled() {
        let _lock = CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set_ces_demo_enabled(false);
        assert_eq!(effective_max_history_images(None), None);
        assert_eq!(effective_max_history_images(Some(5)), Some(5));

        {
            let _guard = CesDemoGateGuard::set(true);
            assert_eq!(effective_max_history_images(None), Some(1));
            assert_eq!(effective_max_history_images(Some(5)), Some(1));
            assert_eq!(effective_max_history_images(Some(1)), Some(1));
        }

        // 离开作用域自动恢复关闭状态
        assert_eq!(effective_max_history_images(None), None);
        assert_eq!(effective_max_history_images(Some(5)), Some(5));
    }
}
```

- [ ] **Step 2: 在 `yi-agent-rs/crates/yi-agent-runtime/src/lib.rs` 导出 `ces_demo_gate`**

在 `pub mod bootstrap;` 下方按字母序插入：

```rust
pub mod ces_demo_gate;
```

- [ ] **Step 3: 运行 `yi-agent-runtime` 新增单测验证**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(ces_demo_gate)'`
Expected: 2 tests pass (`gate_guard_sets_and_resets_to_false`, `effective_max_history_images_caps_to_one_only_when_ces_demo_is_enabled`).

---

### Task 2: 在 `RuntimeSettingsBinding::resolve_operation` 联动 CES Demo 闸门

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/binding.rs`

- [ ] **Step 1: 先在 `binding.rs` 的测试模块末尾新增失败测试（TDD）**

在 `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/binding.rs` 的 `#[cfg(test)] mod tests` 中，紧跟 `a_committed_patch_reaches_the_next_agent_snapshot`（约 1480 行附近）添加测试：

```rust
    /// CES Demo 模式开启时，运行期生效的 `max_history_images` 自动收窄为 1
    /// （无论用户未配置还是已配置更大值），且不改写 `settings.json`；
    /// 关闭后立即恢复用户原有配置。
    #[test]
    fn ces_demo_mode_caps_effective_max_history_images_to_one_without_mutating_file() {
        let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let fixture = fixture();
        let source = fixture.binding.agent_source(fixture.context.clone());

        // 1. 未配置时：关闭为 None，开启为 Some(1)，关闭恢复 None。
        assert_eq!(fixture.binding.max_history_images(), None);
        assert_eq!(source.snapshot().unwrap().max_history_images, None);
        {
            let _gate = crate::ces_demo_gate::CesDemoGateGuard::set(true);
            assert_eq!(fixture.binding.max_history_images(), Some(1));
            assert_eq!(source.snapshot().unwrap().max_history_images, Some(1));
        }
        assert_eq!(fixture.binding.max_history_images(), None);
        assert_eq!(source.snapshot().unwrap().max_history_images, None);

        // 2. 用户已配置为 6 时：开启压为 Some(1)，关闭恢复 Some(6)，磁盘值保持 6。
        fixture
            .live
            .commit(
                &json!({ "vision.max_history_images": 6 }),
                PatchMode::ReplaceProvided,
            )
            .expect("6 is in range");
        assert_eq!(fixture.binding.max_history_images(), Some(6));
        {
            let _gate = crate::ces_demo_gate::CesDemoGateGuard::set(true);
            assert_eq!(fixture.binding.max_history_images(), Some(1));
            assert_eq!(source.snapshot().unwrap().max_history_images, Some(1));
            assert_eq!(
                fixture.live.refresh().settings.vision.max_history_images,
                Some(6),
                "CES Demo must not overwrite persisted settings.json"
            );
        }
        assert_eq!(fixture.binding.max_history_images(), Some(6));
        assert_eq!(source.snapshot().unwrap().max_history_images, Some(6));
    }
```

- [ ] **Step 2: 运行该测试确认红灯**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(ces_demo_mode_caps_effective_max_history_images_to_one_without_mutating_file)'`
Expected: FAIL (`left: None, right: Some(1)`).

- [ ] **Step 3: 修改 `resolve_operation()` 接入 `ces_demo_gate::effective_max_history_images`**

在 `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/binding.rs` 的 `resolve_operation()` 中，将：

```rust
        // `null`（未设置）与「不是数字」都落到 `None`：张数上限缺省即不限。
        max_history_images: value("vision.max_history_images")
            .as_u64()
            .and_then(|value| u32::try_from(value).ok()),
```

替换为：

```rust
        // `null`（未设置）与「不是数字」都落到 `None`：张数上限缺省即不限；
        // CES Demo 模式开启时自动在运行期收窄为 1，不改写 settings.json。
        max_history_images: crate::ces_demo_gate::effective_max_history_images(
            value("vision.max_history_images")
                .as_u64()
                .and_then(|value| u32::try_from(value).ok()),
        ),
```

- [ ] **Step 4: 重新运行 `yi-agent-runtime` 测试确认绿灯**

Run: `cd yi-agent-rs && just test-crate yi-agent-runtime`
Expected: PASS.

---

### Task 3: `yi-agent-app-server` 复用 `yi-agent-runtime::ces_demo_gate` 并补齐 `/context` 兜底与集成测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ces_demo_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/context_read.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/context_read.rs`

- [ ] **Step 1: 修改 `yi-agent-rs/crates/yi-agent-app-server/src/ces_demo_gate.rs` 为 re-export**

将 `yi-agent-rs/crates/yi-agent-app-server/src/ces_demo_gate.rs` 的主体改为复用 `yi_agent_runtime::ces_demo_gate`（确保全进程只有一份 `AtomicBool`）：

```rust
//! CES Demo 模式（`ces_demo_enabled`）的运行期闸门。
//!
//! 底层状态唯一真源位于 [`yi_agent_runtime::ces_demo_gate`]：此处重导出供
//! `app-server` 内各模块调用，保证 `ui/settings/write` 翻转闸门后，
//! `yi-agent-runtime`（历史图片上限自动收窄为 1）与 `app-server`（首轮重命名延迟）
//! 读到的是同一份原子状态。

pub use yi_agent_runtime::ces_demo_gate::{
    CES_DEMO_MAX_HISTORY_IMAGES, effective_max_history_images, is_process_ces_demo_enabled,
    set_ces_demo_enabled,
};

/// 串行化所有读写进程级 CES Demo 闸门的测试，避免并行测试互相踩踏状态。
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
        assert!(!yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled());
        {
            let _guard = CesDemoGateGuard::set(true);
            assert!(is_process_ces_demo_enabled());
            assert!(yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled());
        }
        assert!(!is_process_ces_demo_enabled());
        assert!(!yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled());
    }
}
```

- [ ] **Step 2: 更新 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/context_read.rs` 无绑定兜底**

在热态分支（约 122 行）：

```rust
        let effective_user_cap = state
            .live_settings
            .map(|b| b.max_history_images())
            .unwrap_or_else(|| crate::ces_demo_gate::effective_max_history_images(None));
        if let Some(user_cap) = effective_user_cap {
            status.request_max_images = match status.request_max_images {
                Some(current) => Some(current.min(user_cap)),
                None => Some(user_cap),
            };
        }
```

在冷态分支（约 152 行）：

```rust
    let live_user_cap = state
        .live_settings
        .map(|binding| binding.max_history_images())
        .unwrap_or_else(|| {
            crate::ces_demo_gate::effective_max_history_images(cfg.max_history_images)
        });
```

- [ ] **Step 3: 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/context_read.rs` 新增集成测试**

在文件末尾添加测试：通过 `ui/settings/write` 开关 `ces_demo_enabled`，验证 `thread/context/read` 返回的 `request_max_images` 在开启时自动变为 `1`、关闭后自动恢复用户原配置 `5`，且 `settings.json` 中的 `vision.max_history_images` 仍为 `5`。

```rust
/// 通过 `ui/settings/write` 打开 CES Demo 模式时，`/context` 上报的历史图片上限
/// 自动收窄为 1 且不改写 `settings.json`；关闭后立刻恢复用户原配置。
#[tokio::test(flavor = "multi_thread")]
async fn ces_demo_toggle_caps_context_request_max_images_to_one_and_restores() {
    use yi_agent_runtime::live_settings::LiveSettings;
    use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
    use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;

    let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK.lock().await;
    let _gate = crate::ces_demo_gate::CesDemoGateGuard::set(false);

    let dir = tempfile::TempDir::new().unwrap();
    let settings_dir = tempfile::TempDir::new().unwrap();
    let mut cfg = test_config();
    cfg.workdir = dir.path().to_path_buf();
    cfg.model_max_images = Some(10);

    let binding = RuntimeSettingsBinding {
        live: LiveSettings::shared(settings_dir.path().join("settings.json")),
        sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
    };
    binding
        .live
        .commit(
            &serde_json::json!({ "vision.max_history_images": 5 }),
            yi_agent_runtime::settings::store::PatchMode::ReplaceProvided,
        )
        .expect("5 is in range");

    let mut h = Harness::with_live_settings_and_build(cfg, build_test_agent, binding.clone()).await;
    initialize(&mut h).await;

    let started = rpc(
        &mut h,
        2,
        "thread/start",
        serde_json::json!({ "cwd": dir.path().to_string_lossy() }),
    )
    .await;
    let tid = started["result"]["threadId"].as_str().unwrap().to_string();

    // 默认关闭：按用户配置的 5 生效。
    let before = rpc(
        &mut h,
        3,
        "thread/context/read",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(before["result"]["request_max_images"], json!(5), "{before}");

    // 打开 CES Demo：立即收窄为 1，但不改写 settings.json。
    let enable = rpc(
        &mut h,
        4,
        "ui/settings/write",
        serde_json::json!({ "ces_demo_enabled": true }),
    )
    .await;
    assert_eq!(enable["result"]["ok"], true, "{enable}");

    let during = rpc(
        &mut h,
        5,
        "thread/context/read",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(during["result"]["request_max_images"], json!(1), "{during}");
    assert_eq!(
        binding.live.refresh().settings.vision.max_history_images,
        Some(5),
        "CES Demo must not overwrite persisted settings.json"
    );

    // 关闭 CES Demo：立即恢复用户原配置 5。
    let disable = rpc(
        &mut h,
        6,
        "ui/settings/write",
        serde_json::json!({ "ces_demo_enabled": false }),
    )
    .await;
    assert_eq!(disable["result"]["ok"], true, "{disable}");

    let after = rpc(
        &mut h,
        7,
        "thread/context/read",
        serde_json::json!({ "threadId": tid }),
    )
    .await;
    assert_eq!(after["result"]["request_max_images"], json!(5), "{after}");

    h.shutdown().await;
}
```

- [ ] **Step 4: 运行 `yi-agent-app-server` 相关测试**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(ces_demo)'`
Expected: PASS.

---

### Task 4: 更新桌面端 CES Demo 开关下方注释文案与测试

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts`
- Modify: `desktop/src/components/SettingsFeaturesTab.test.tsx`

- [ ] **Step 1: 更新中文注释文案（`desktop/src/lib/i18n/messages/zh/settings.ts`）**

将 `"settings.features.cesDemoHint"` 替换为：

```ts
  "settings.features.cesDemoHint":
    "为 CES 现场演示启用专用限制与约束：开启后在单并发板卡下首轮会话自动重命名将推迟到主回复结束后执行，且历史图片数量上限自动设为 1（不改写运行参数，关闭后恢复原设置）。默认关闭。",
```

- [ ] **Step 2: 更新英文注释文案（`desktop/src/lib/i18n/messages/en/settings.ts`）**

将 `"settings.features.cesDemoHint"` 替换为：

```ts
  "settings.features.cesDemoHint":
    "Applies dedicated constraints for CES live demos: defers first-turn automatic session renaming until after the main reply completes on single-concurrency hardware, and automatically caps history images at 1 (without overwriting runtime settings; restores your previous setting when turned off). Off by default.",
```

- [ ] **Step 3: 更新 `desktop/src/components/SettingsFeaturesTab.test.tsx`**

在 `renders the CES Demo Mode toggle reflecting the current value` 用例中补充断言，确认开关下方注释包含历史图片数量上限自动设为 1 的说明：

```ts
    expect(screen.getByText(/历史图片数量上限自动设为 1/)).toBeTruthy();
```

- [ ] **Step 4: 运行桌面端测试与类型检查**

Run: `cd desktop && npm test -- src/components/SettingsFeaturesTab.test.tsx && npm run typecheck`
Expected: PASS.

---

### Task 5: 同步项目进度文档与全量验收

**Files:**
- Modify: `docs/project-management/yi-agent-runtime.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: 更新项目进度文档与计数**

按 `CLAUDE.md` 的「项目进度维护」规范，在对应模块文件中登记已完成条目（状态 `[x]`，附代码位置与验证命令），并同步更新 `docs/project-management/README.md` 中的统计数字。

- [ ] **Step 2: 运行 Rust 格式化与全量 CI，以及桌面端全量单测**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm test && npm run typecheck
```
Expected: 全部绿灯通过。

- [ ] **Step 3: 提交代码**

使用 conventional commit 提交，例如：
```bash
git add -A
git commit -m "feat(ces-demo): auto-cap effective max_history_images to 1"
```
