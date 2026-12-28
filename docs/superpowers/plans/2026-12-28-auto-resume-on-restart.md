# App-Server 重启自动续跑运行中会话（Auto-Resume on Restart）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 `yi-agent-app-server` 中实现基于 dev-only 实验开关 `auto_resume_on_restart` 的实时运行态账本（`ActiveSessionLedger`）与启动自动续跑调度器（Boot Auto-Resume），使意外关闭/重启前仍在运行的普通会话、组长会话与看板实现卡在重启后自动冷装配并续跑，同时排除 `AwaitingApproval` 会话并内置 Crash-Loop 熔断与 24h Stale TTL 护栏。

**Architecture:** 运行期通过 `ActiveSessionLedger` 将运行中会话状态实时原子写入 `<resident_dir>/active-sessions.json`（仅在开关开启时落盘，turn 正常/中断/错误收尾时清理，崩溃时保留）。重启时在 `serve()` 初始化完成后、首次 `driver_tick` 之前运行 `run_boot_auto_resume`，过滤掉等待审批、超 TTL、触发 Crash-Loop 或工作目录失效的条目，复用 `ServeLauncher::restore_driver_thread` 完成冷装配与 env/delegation 恢复，随后投递带 `RecoveryContext` 的续跑 turn。

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-app-server`, `tokio`, `serde`, `serde_json`, `anyhow`), `cargo nextest`, `just ci-fast` / `just ci`。

---

## Global Constraints

- **严格遵循 worktree 与 CI 规范**：所有代码改动必须在隔离 worktree 分支中进行，不直接改 `main`。
- **Cargo 命令工作目录**：所有 `cargo` / `just` 命令在 `yi-agent-rs/` 目录下执行。
- **TDD 纪律**：每个任务先写失败测试，运行确认失败，再写最小实现使测试通过，随后提交。
- **开关关闭零副作用**：`auto_resume_on_restart` 默认 `false`；关闭时不创建或修改 `active-sessions.json`，不触发任何启动恢复，所有既有测试保持全绿。
- **规格参考**：`docs/superpowers/specs/2026-12-28-auto-resume-on-restart-design.md`

---

## File Map

| 动作 | 路径 | 职责 |
|---|---|---|
| Modify | `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` | 注册 `AUTO_RESUME_ON_RESTART_FLAG`（`default: false`, `expires_on: "2027-06-30"`） |
| Create | `yi-agent-rs/crates/yi-agent-app-server/src/auto_resume_gate.rs` | `AutoResumeGate` 闭包门控与单测（与 `persistent_gate.rs` 同构） |
| Create | `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs` | `ActiveSessionLedger` 原子持久化账本、状态更新与纯函数过滤 `select_resumable_entries` |
| Create | `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs` | 启动自动续跑调度器 `run_boot_auto_resume`、续跑提示词构造与错误隔离 |
| Modify | `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` | 导出 `pub mod auto_resume_gate;` 与 `pub mod active_session_ledger;` |
| Modify | `yi-agent-rs/crates/yi-agent-app-server/src/session.rs` | `RecoveryContext` 定义及 `TurnPrompt.recovery` 字段 |
| Modify | `yi-agent-rs/crates/yi-agent-app-server/src/server.rs` | `RuntimeAttachments` 新增 `auto_resume_gate`，导出 `auto_resume` 子模块 |
| Modify | `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs` | 生产构造点注入 `auto_resume_gate::from_process_environment()` |
| Modify | `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs` | 创建 `ActiveSessionLedger`、`initialize` capabilities 透出 `auto_resume_on_restart`、首次 `driver_tick` 前调用 `run_boot_auto_resume` |
| Modify | `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` | `DriverServices` 接入 `active_ledger`、`extra_session_env`、`persistent_mode`；turn 启动记 `Running`、审批切换 `AwaitingApproval`↔`Running`、断连退出清理 |
| Modify | `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs` | `persist_and_finish_turn` 在 `turn_id.is_some()` 置回 `Idle` 时调用 `active_ledger.remove(thread_id)` |
| Modify | `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs` & `server/driver_resume.rs` & `server/driver/launcher.rs` | 装配 driver 时传入 `active_ledger`、`extra_session_env` 与共享 `persistent_mode` |
| Modify | `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/model.rs`（或 `setPersistentMode` 所在处理函数） | `thread/setPersistentMode` 成功后同步调用 `active_ledger.update_persistent_mode` |
| Modify | `yi-agent-rs/crates/yi-agent-app-server/src/test_support.rs` | 测试夹具默认注入 `auto_resume_gate::constant(false)` 并提供 `with_auto_resume_gate` 配置方法 |
| Create | `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs` | 集成/E2E 测试（普通会话、看板卡、AwaitingApproval 排除、Crash-Loop、TTL、开关关闭、Persistent Mode 恢复） |
| Modify | `docs/project-management/` | 同步更新模块进度条目与 `docs/project-management/README.md` 计数 |

---

### Task 1: 注册 `auto_resume_on_restart` 实验开关（`yi-agent-flags`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

- [ ] **Step 1: 在 `yi-agent-flags` 写测试确认新开关已登记且符合注册表不变量**

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 的 `#[cfg(test)] mod tests` 中添加断言（或新增测试函数 `auto_resume_on_restart_flag_is_registered_and_default_off`）：

```rust
#[test]
fn auto_resume_on_restart_flag_is_registered_and_default_off() {
    let def = find(AUTO_RESUME_ON_RESTART_FLAG)
        .expect("auto_resume_on_restart flag must be registered");
    assert!(!def.default, "auto_resume_on_restart must default to false");
    assert_eq!(def.owner, "yichen");
}
```

- [ ] **Step 2: 运行测试确认失败（常量未定义）**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-flags -E 'test(auto_resume_on_restart_flag_is_registered_and_default_off)'
```
Expected: 编译失败，提示 `AUTO_RESUME_ON_RESTART_FLAG` 不存在。

- [ ] **Step 3: 在 `registry.rs` 中注册常量与 `FlagDef`**

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 常量区添加：

```rust
/// app-server 意外关闭重启后自动续跑运行中会话的总开关。dev-only，默认关闭。
pub const AUTO_RESUME_ON_RESTART_FLAG: &str = "auto_resume_on_restart";
```

在 `REGISTRY` 数组中添加：

```rust
    FlagDef {
        name: AUTO_RESUME_ON_RESTART_FLAG,
        summary: "重启自动续跑：app-server 意外关闭并重启时，自动恢复并续跑关闭前仍在运行的普通、组长与看板会话（不含等待审批中的会话）",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
```

- [ ] **Step 4: 运行 `yi-agent-flags` 全量单测确认通过**

Run (in `yi-agent-rs/`):
```bash
just test-crate yi-agent-flags
```
Expected: 全部测试通过（包含 `all_flags_default_to_false` 与 `no_flag_is_past_its_expiry_date`）。

- [ ] **Step 5: 提交 Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): register auto_resume_on_restart experimental flag"
```

---

### Task 2: 实现 `auto_resume_gate.rs` 门控模块（`yi-agent-app-server`）

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/auto_resume_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`

- [ ] **Step 1: 创建 `auto_resume_gate.rs`（含完整单测）并在 `lib.rs` 导出**

参照 `yi-agent-rs/crates/yi-agent-app-server/src/persistent_gate.rs` 编写 `crates/yi-agent-app-server/src/auto_resume_gate.rs`：

```rust
//! app-server 重启自动续跑（`auto_resume_on_restart`）的实时开关判定。
//!
//! 形状与 [`crate::persistent_gate`] 一致：判定是闭包而非装配时算一次的 `bool`，
//! 生产从 `flags.json` + 构建类型实时解析，测试注入常量或 `Arc<AtomicBool>`。

use std::path::Path;
use std::sync::Arc;

/// 重启自动续跑总开关名称，与注册表同源。
pub const AUTO_RESUME_ON_RESTART_FLAG: &str =
    yi_agent_flags::registry::AUTO_RESUME_ON_RESTART_FLAG;

/// 实时判定重启自动续跑能力是否可用。
pub type AutoResumeGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 从 `flags.json` + 构建类型解析生效值（不读进程级环境变量）。
pub fn resolve_from_store(flags_path: &Path, build_kind: &str) -> bool {
    matches!(
        yi_agent_flags::store::status_at(flags_path, AUTO_RESUME_ON_RESTART_FLAG, build_kind, None),
        (true, _)
    )
}

/// 生产入口：每次调用从进程真实环境重读。
pub fn from_process_environment() -> AutoResumeGate {
    Arc::new(|| yi_agent_flags::is_enabled(AUTO_RESUME_ON_RESTART_FLAG))
}

/// 固定值闭包，供测试注入。
pub fn constant(enabled: bool) -> AutoResumeGate {
    Arc::new(move || enabled)
}

/// 判定入口：`None` 时 fail-closed 返回 `false`。
pub fn is_auto_resume_enabled(gate: Option<&AutoResumeGate>) -> bool {
    gate.is_some_and(|f| f())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn gate_closure_reflects_live_flips() {
        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&flag);
        let gate: AutoResumeGate = Arc::new(move || flag_clone.load(Ordering::Relaxed));
        assert!(!is_auto_resume_enabled(Some(&gate)));
        flag.store(true, Ordering::Relaxed);
        assert!(is_auto_resume_enabled(Some(&gate)));
        flag.store(false, Ordering::Relaxed);
        assert!(!is_auto_resume_enabled(Some(&gate)));
    }

    #[test]
    fn missing_gate_fails_closed() {
        assert!(!is_auto_resume_enabled(None));
        assert!(is_auto_resume_enabled(Some(&constant(true))));
        assert!(!is_auto_resume_enabled(Some(&constant(false))));
    }

    #[test]
    fn the_flag_name_matches_the_registry() {
        assert_eq!(AUTO_RESUME_ON_RESTART_FLAG, "auto_resume_on_restart");
        assert!(yi_agent_flags::find(AUTO_RESUME_ON_RESTART_FLAG).is_some());
    }

    #[test]
    fn resolve_from_store_respects_build_kind_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flags.json");
        assert!(!resolve_from_store(&path, "dev"));
        std::fs::write(&path, r#"{"auto_resume_on_restart": true}"#).unwrap();
        assert!(resolve_from_store(&path, "dev"));
        assert!(!resolve_from_store(&path, "stable"));
    }
}
```

在 `crates/yi-agent-app-server/src/lib.rs` 中添加：
```rust
/// 重启自动续跑运行中会话（`auto_resume_on_restart`）的实时开关判定。
pub mod auto_resume_gate;
```

- [ ] **Step 2: 运行单测确认全部通过**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(auto_resume_gate)'
```
Expected: 4 个测试全部通过。

- [ ] **Step 3: 提交 Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/auto_resume_gate.rs yi-agent-rs/crates/yi-agent-app-server/src/lib.rs
git commit -m "feat(app-server): add auto_resume_gate module"
```

---

### Task 3: 实现实时运行态账本 `ActiveSessionLedger`（`active_session_ledger.rs`）

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`

- [ ] **Step 1: 定义数据结构、持久化操作与纯函数过滤逻辑**

创建 `crates/yi-agent-app-server/src/active_session_ledger.rs`，包含以下公开接口：

- 常量：
  - `pub const LEDGER_FILE_NAME: &str = "active-sessions.json";`
  - `pub const LEDGER_SCHEMA_VERSION: u32 = 1;`
  - `pub const DEFAULT_STALE_TTL_SECS: i64 = 24 * 60 * 60;`
  - `pub const MAX_RECOVERY_ATTEMPTS: u32 = 3;`
  - `pub const AUTO_RESUME_TTL_ENV: &str = "YI_AGENT_AUTO_RESUME_TTL_SECS";`
- 类型：
  - `LedgerSessionStatus { Running, AwaitingApproval }`
  - `ActiveSessionEntry`（字段与 Spec §3.2.2 逐字一致）
  - `ActiveSessionLedgerFile { version: u32, sessions: Vec<ActiveSessionEntry> }`
  - `DropReason { AwaitingApproval, StaleTtlExceeded, CrashLoopLimitReached, WorkdirMissing }`
  - `ResumableSelection { pub resumable: Vec<ActiveSessionEntry>, pub dropped: Vec<(ActiveSessionEntry, DropReason)> }`
- `ActiveSessionLedger`（`Clone` / `Arc` 包装或内部 `Arc<Mutex<...>>`）：
  - `pub fn new(resident_dir: &Path, gate: AutoResumeGate) -> Self`（若 `resident_dir.as_os_str().is_empty()` 则 `path = None`，无盘模式）
  - `pub fn path(&self) -> Option<&Path>`
  - `pub fn load_from_disk(&self) -> Vec<ActiveSessionEntry>`（文件不存在返回空；JSON 损坏或 `version != LEDGER_SCHEMA_VERSION` 时 `eprintln!` 警告并返回空）
  - `pub fn record_running(&self, entry: ActiveSessionEntry)`（先检查 `(self.gate)()`，关闭时 no-op；开启时 upsert 同 `thread_id` 条目并原子写盘）
  - `pub fn update_status(&self, thread_id: &str, status: LedgerSessionStatus, now_epoch_secs: i64)`（开关关闭时 no-op；条目存在时更新状态与 `updated_at` 并原子写盘）
  - `pub fn update_persistent_mode(&self, thread_id: &str, enabled: bool, now_epoch_secs: i64)`（开关关闭时 no-op；条目存在时更新 `persistent_mode` 与 `updated_at` 并原子写盘）
  - `pub fn remove(&self, thread_id: &str)`（不受 gate 关闭限制：如果内存或磁盘中存在该条目则移除并原子写盘）
  - `pub fn remove_many(&self, thread_ids: &[String])`（批量移除被过滤或失败的条目，单次原子写盘）
  - 原子写盘助手 `write_atomic(path: &Path, file: &ActiveSessionLedgerFile)`：先 `create_dir_all(parent)`，写 `active-sessions.json.tmp.<pid>.<seq>`，再 `std::fs::rename` 覆盖目标文件。
- 纯函数：
  - `pub fn resolve_stale_ttl_secs() -> i64`（读 `YI_AGENT_AUTO_RESUME_TTL_SECS`，非法或负值回退 `DEFAULT_STALE_TTL_SECS`）
  - `pub fn select_resumable_entries(entries: Vec<ActiveSessionEntry>, now_epoch_secs: i64, ttl_secs: i64) -> ResumableSelection`

在 `crates/yi-agent-app-server/src/lib.rs` 中导出 `pub mod active_session_ledger;`。

- [ ] **Step 2: 编写覆盖全部边界条件的单元测试**

在 `active_session_ledger.rs` 的 `#[cfg(test)] mod tests` 编写以下测试：
1. `record_running_and_reload_round_trip`：写入条目后新实例从同目录加载，字段逐一匹配。
2. `gate_disabled_performs_zero_disk_writes`：`gate = constant(false)` 时调用 `record_running` / `update_status` / `update_persistent_mode`，确认 `active-sessions.json` 未创建。
3. `status_transitions_and_remove_update_disk`：`Running` → `AwaitingApproval` → `Running` → `update_persistent_mode(true)` → `remove`，每次验证磁盘内容。
4. `corrupted_json_or_unknown_version_falls_back_to_empty`：写入损坏 JSON 或 `version: 99`，`load_from_disk()` 返回空表不 panic。
5. `empty_resident_dir_never_writes_to_disk`：`Path::new("")` 下记录和更新不报错且 `path().is_none()`。
6. `select_resumable_entries_filters_awaiting_approval_stale_crash_loop_and_missing_cwd`：构造 5 条记录（合法 Running、AwaitingApproval、超 TTL、`recovery_attempts == 3`、不存在的 cwd），断言仅第 1 条在 `resumable` 中，其余 4 条精确匹配各自 `DropReason`。

- [ ] **Step 3: 运行单测确认全部通过**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(active_session_ledger)'
```
Expected: 6 个测试全部通过。

- [ ] **Step 4: 提交 Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs yi-agent-rs/crates/yi-agent-app-server/src/lib.rs
git commit -m "feat(app-server): implement ActiveSessionLedger with atomic persistence and guards"
```

---

### Task 4: 接入 `RuntimeAttachments`、`TurnPrompt.recovery` 与运行期账本钩子

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/model.rs`（实际处理 `thread/setPersistentMode` 的文件）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/test_support.rs`

- [ ] **Step 1: 在 `session.rs` 中新增 `RecoveryContext` 与 `TurnPrompt.recovery`**

```rust
/// 启动自动续跑投递 turn 时携带的恢复链路上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryContext {
    /// 本次恢复链路的根 turn_id（首次中断前的原始 turn_id）。
    pub root_turn_id: String,
    /// 本次自动续跑是该链路的**第几次**尝试（从 1 开始）。
    pub attempt: u32,
}
```
在 `TurnPrompt` 中新增 `pub recovery: Option<RecoveryContext>`，所有现有构造点补 `recovery: None`。

- [ ] **Step 2: 将 `auto_resume_gate` 接入 `RuntimeAttachments`、`scoped.rs`、`test_support.rs` 与 `initialize` capabilities**

1. `RuntimeAttachments` 新增 `pub auto_resume_gate: crate::auto_resume_gate::AutoResumeGate`。
2. `server/transport/scoped.rs` 两处构造点注入 `auto_resume_gate: crate::auto_resume_gate::from_process_environment()`。
3. `test_support.rs` 及所有其他测试构造点默认注入 `auto_resume_gate: crate::auto_resume_gate::constant(false)`，并为测试 `Harness` 提供 `with_auto_resume_gate(...)` 覆盖入口。
4. `server/transport/mod.rs`：
   - 解构 `auto_resume_gate`；
   - 基于 `resident_dir` 与 `Arc::clone(&auto_resume_gate)` 创建 `let active_ledger = Arc::new(crate::active_session_ledger::ActiveSessionLedger::new(&resident_dir, Arc::clone(&auto_resume_gate)));`；
   - `initialize` 响应 `capabilities` 新增 `"auto_resume_on_restart": (auto_resume_gate)()`。

- [ ] **Step 3: 将 `active_ledger`、`extra_session_env` 与 `persistent_mode` 传入 `DriverServices` 并接入生命周期钩子**

1. `DriverServices` 新增：
   - `pub(crate) active_ledger: Option<Arc<crate::active_session_ledger::ActiveSessionLedger>>`
   - `pub(crate) extra_session_env: Vec<(String, String)>`
   - `pub(crate) persistent_mode: yi_agent_core::PersistentModeController`
2. 在 `start_thread_core`（`server/turn/start.rs`）与 `restore_driver_thread`（`server/driver_resume.rs`）以及所有调用它们的站点（`ServeLauncher`、`rpc/thread/lifecycle`、`lead_actions` 等）透传 `Some(Arc::clone(active_ledger))`、`extra_session_env`（看板实现卡为其 `env`，普通会话为 `Vec::new()`）与 `persistent_mode.clone()`。
3. 在 `turn_driver.rs` 中：
   - turn 首次落盘 `.partial.json` 之后（约 698 行），若 `let Some(ledger) = services.active_ledger.as_ref()`，构造 `ActiveSessionEntry`（读取 `store.read_meta(thread_id)` 拿到 `driver_project`/`driver_ref`，按 `prompt.recovery` 填 `root_turn_id`/`recovery_attempts`，填 `persistent_mode: services.persistent_mode.is_enabled()`），调用 `ledger.record_running(entry)`；
   - 切换 `ThreadStatus::AwaitingApproval`（约 1130 行）时调用 `ledger.update_status(thread_id, LedgerSessionStatus::AwaitingApproval, now_secs)`；
   - 恢复 `ThreadStatus::Running`（约 1164 行）时调用 `ledger.update_status(thread_id, LedgerSessionStatus::Running, now_secs)`；
   - 客户端断连直接退出路径（约 1124 行）调用 `ledger.remove(thread_id)`。
4. 在 `persist_and_finish_turn`（`server/turn/persist.rs`）中接收 `active_ledger: Option<&ActiveSessionLedger>`，在置回 `ThreadStatus::Idle` 且 `turn_id.is_some()` 时调用 `ledger.remove(thread_id)`。
5. 在 `thread/setPersistentMode` RPC 处理函数中，切换 `session.persistent_mode` 成功后调用 `active_ledger.update_persistent_mode(thread_id, enabled, now_secs)`。

- [ ] **Step 4: 编译检查并跑 `yi-agent-app-server` 既有测试确认零回归**

Run (in `yi-agent-rs/`):
```bash
just check-fast && cargo nextest run --all-features -p yi-agent-app-server -E 'test(persistent_mode) | test(session_driver)'
```
Expected: 编译通过，既有测试全绿。

- [ ] **Step 5: 提交 Task 4**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): wire ActiveSessionLedger hooks into turn lifecycle and initialize capabilities"
```

---

### Task 5: 实现启动自动续跑调度器（`server/auto_resume.rs`）并接入 `serve()`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`（如需将 `restore_driver_thread` 或投递助手开放为 `pub(crate)`）

- [ ] **Step 1: 实现 `server/auto_resume.rs`**

实现以下核心函数：
1. `pub(crate) fn build_recovery_prompt(entry: &ActiveSessionEntry) -> String`：
   - 当 `entry.driver_project.is_some() || entry.driver_ref.is_some()`（看板实现卡）时返回看板卡片续跑提示词（Spec §3.3.3）；
   - 否则返回普通/组长会话续跑提示词（Spec §3.3.3）。
2. `pub(crate) async fn run_boot_auto_resume<F>(ctx: BootAutoResumeCtx<'_, F>) -> BootAutoResumeReport`：
   - 首先检查 `(ctx.auto_resume_gate)()`，若为 `false` 直接返回空报告（不读、不删账本）；
   - 调用 `ctx.active_ledger.load_from_disk()`，为空则直接返回；
   - 调用 `select_resumable_entries(entries, now_epoch_secs(), resolve_stale_ttl_secs())`；
   - 记录所有被过滤的 `dropped` 条目日志并将其 `thread_id` 加入 `to_remove`；
   - 对每条 `entry` in `resumable`：
     - 若 `ctx.threads.contains_key(&entry.thread_id)` 则跳过；
     - 构造 `ServeLauncher` 并调用 `launcher.restore_driver_thread(&entry.thread_id, &entry.cwd, entry.extra_session_env.clone()).await`；
     - 若恢复失败：打印 `[app-server] auto-resume skipped for {}: {err}`，加入 `to_remove`，继续下一条；
     - 若 `entry.persistent_mode && (ctx.persistent_gate)()`，在已登记的 `ThreadSession` 上调用 `session.persistent_mode.set_enabled(true)`；
     - 构造 `prompt = build_recovery_prompt(&entry)` 与 `recovery = RecoveryContext { root_turn_id: entry.root_turn_id.clone(), attempt: entry.recovery_attempts.saturating_add(1) }`；
     - 通过统一投递路径（复用 `prepare_and_deliver` 或 `deliver_recovery_turn`）投递该 turn，并确保投递失败时回滚占位、打印警告、加入 `to_remove`；
   - 统一调用 `ctx.active_ledger.remove_many(&to_remove)` 清理所有被过滤或失败的条目；
   - 返回 `BootAutoResumeReport { resumed, skipped, failed }`（便于日志打印与集成测试断言）。

- [ ] **Step 2: 在 `server/transport/mod.rs` 的 `serve()` 主循环之前调用 `run_boot_auto_resume`**

在 `serve()` 中，位于 `lead_exchange_guard` 初始化之后、进入 `loop { tokio::select! { ... } }` 之前调用 `run_boot_auto_resume(...)`。若 `report.resumed > 0 || report.failed > 0`，打印一条汇总日志。

- [ ] **Step 3: 编写 `build_recovery_prompt` 单元测试并运行**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(auto_resume)'
```
Expected: 单元测试通过。

- [ ] **Step 4: 提交 Task 5**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs yi-agent-rs/crates/yi-agent-app-server/src/server.rs yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs
git commit -m "feat(app-server): add boot auto-resume scheduler before first driver_tick"
```

---

### Task 6: 编写完整集成 / E2E 测试（`server/tests/auto_resume.rs`）

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests.rs`（注册 `mod auto_resume;`）

- [ ] **Step 1: 编写 6 个端到端场景测试（复用 mock provider 与隔离 tempdir `resident_dir`）**

1. `boot_auto_resume_resumes_interrupted_normal_session_and_clears_ledger`：
   - 预置一个带 `.partial.json` 的普通会话以及 `active-sessions.json` 中的 `Running` 条目（`recovery_attempts: 0`）；
   - 开启 `auto_resume_gate = constant(true)` 启动 `serve()`；
   - 验证 mock provider 收到续跑 prompt、turn 完成后消息落盘、且 `active-sessions.json` 中该条目被清理。
2. `boot_auto_resume_resumes_kanban_card_with_driver_prompt`：
   - 预置带 `driver_project`/`driver_ref` 的看板会话账本条目；
   - 验证冷装配成功、mock provider 收到含看板续跑契约的 prompt、完成后账本清理。
3. `boot_auto_resume_skips_awaiting_approval_and_clears_entry`：
   - 预置 `status: AwaitingApproval` 条目；
   - 验证启动后不调用 provider、`thread/listAll` 不显示为 `running`，且账本条目被清理。
4. `boot_auto_resume_enforces_crash_loop_limit_and_stale_ttl`：
   - 同时预置 `recovery_attempts: 3` 条目与 `updated_at` 超过 24 小时的条目；
   - 验证两者均不被续跑且均从账本清理。
5. `boot_auto_resume_is_noop_when_flag_disabled`：
   - `auto_resume_gate = constant(false)`；
   - 预置合法 `Running` 条目，启动 `serve()` 并发送普通 turn；
   - 验证不触发自动恢复，且 `initialize` 响应 `capabilities.auto_resume_on_restart == false`。
6. `boot_auto_resume_restores_persistent_mode_when_both_flags_enabled`：
   - 预置 `persistent_mode: true` 条目，`auto_resume_gate = constant(true)`、`persistent_gate = constant(true)`；
   - 启动 `serve()` 后验证该会话续跑时持久模式处于开启状态。

- [ ] **Step 2: 运行全部新集成测试确认通过**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(auto_resume)'
```
Expected: 所有单元测试与 6 个集成测试全部通过。

- [ ] **Step 3: 提交 Task 6**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests.rs
git commit -m "test(app-server): add end-to-end tests for boot auto-resume and safety guards"
```

---

### Task 7: 项目进度更新与完整 CI 验证

**Files:**
- Modify: `docs/project-management/` 对应模块进度文件与 `docs/project-management/README.md`

- [ ] **Step 1: 更新 `docs/project-management/` 进度条目与统计计数**

在对应 `yi-agent-app-server` 模块进度文件登记「App-Server 重启自动续跑运行中会话（`auto_resume_on_restart`）」条目并标 `[x]`（附可验证代码位置与测试命令），同步更新 `docs/project-management/README.md` 计数。

- [ ] **Step 2: 运行格式化与快速 CI 门禁**

Run (in `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Expected: 全部绿灯。

- [ ] **Step 3: 运行完整本地 CI 门禁**

Run (in `yi-agent-rs/`):
```bash
just ci
```
Expected: 全部绿灯。

- [ ] **Step 4: 提交文档并按 `finishing-a-development-branch` 准备合并**

```bash
git add docs/project-management/
git commit -m "docs(pm): record auto-resume on restart completion"
```
