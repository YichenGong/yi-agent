# TUI 启动当前项目看板 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 支持在 TUI 中为当前项目启动和停止看板，在纯 TUI 下通过项目级无头宿主自动拉起并执行排队卡片的 LLM 会话，实现多 TUI 窗口共享存活、全关即停，以及与桌面端的零冲突协作（含先 TUI 后桌面端的排空让位）。

**Architecture:** 复用 `yi-agent-app-server` 现有的看板装配契约（`install_project` / `uninstall_project` / `plan_removal`）与通用会话驱动引擎（`driver_tick` + `ServeLauncher` + `TurnEvent` 泵），不引入重复会话引擎或心跳协议。用 4 把 OS 原生 `flock` 文件锁统一协调进程生命周期：`app-server.lock`（桌面端在线标识）、`tui-kanban.lease`（多 TUI `LOCK_SH` 引用计数）、`session-driver.lock`（单项目单驱动互斥）、`tui-kanban-host.lock`（项目级无头宿主单实例）。

**Tech Stack:** Rust (`yi-agent-store`, `yi-agent-app-server`, `yi-agent-supervisors`, `yi-agent`), `libc::flock`, `tokio`, `clap`, `ratatui`.

## Global Constraints

- 所有代码与文档改动必须在 worktree `.worktrees/feat-tui-kanban-start`（分支 `feat/tui-kanban-start`）中完成，严禁在 `main` 分支修改。
- 看板装配顺序不可反转：先写 `<project>/.yi-agent/supervisors/superpowers-kanban.json`，再写 `<project>/.yi-agent/superpowers-kanban/added.json`。
- 卸载看板必须先经 `plan_removal` 检查：有非 `stale` 的 `running` 卡片或查询超时（`Busy`）一律拒绝；卸载只删清单与 `added.json`，绝不碰 `board.json` 与 `inbox/`。
- 仅作用于当前 TUI `workdir`，不新增跨项目路径参数。
- TUI 独活时不写 `~/.yi-agent/resident-daemons.json`；仅在桌面端在线或向桌面端排空让位时写入。
- 隔离实例（`YI_AGENT_HOME` / `YI_AGENT_RUNTIME_DIR`）下所有锁路径均解析到对应隔离目录，测试不得污染真实 `~/.yi-agent`。
- 每次提交前在 `yi-agent-rs/` 下执行 `cargo fmt --all`，最终合入前跑 `just ci` 全绿。

---

## File Map

| 文件 | 动作 | 职责 |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-store/src/flock.rs` | Create | `FileLock`（`LOCK_EX` / `LOCK_SH` / 非阻塞探测）及 4 把锁的路径解析函数 |
| `yi-agent-rs/crates/yi-agent-store/src/lib.rs` | Modify | 导出 `pub mod flock;` |
| `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` | Modify | 公开 re-export `kanban_ops`（`install_project`, `uninstall_project`, `plan_removal`, `RemovalPlan`, `is_added`）与 `serve_single_project_driver` |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs` | Modify | 为 `driver_tick` 增加按项目的 `session-driver.lock` 非阻塞互斥 |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs` | Create | 单项目无头驱动循环 `serve_single_project_driver` 与排空让位状态机 |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/mod.rs` | Modify | 挂载 `pub(crate) mod single_project;` |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs` | Modify | `serve()` 启动时持有 `<instance_home>/app-server.lock`，并向 `driver_tick` 传入 `driver_locks` |
| `yi-agent-rs/crates/yi-agent/src/config.rs` | Modify | 新增隐藏子命令 `KanbanHost { #[arg(long)] project: PathBuf }` |
| `yi-agent-rs/crates/yi-agent/src/kanban_host.rs` | Create | `run_kanban_host`、`spawn_kanban_host_detached`、`acquire_tui_kanban_lease` |
| `yi-agent-rs/crates/yi-agent/src/main.rs` | Modify | 分派 `Command::KanbanHost`；TUI 启动时持有 `tui-kanban.lease` 的 `LOCK_SH` |
| `yi-agent-rs/crates/yi-agent/src/tui/kanban_client.rs` | Modify | 新增 `start_project_kanban` 与 `stop_project_kanban` |
| `yi-agent-rs/crates/yi-agent/src/tui/slash.rs` | Modify | 新增 `/kanban start`、`/kanban stop` 解析与帮助文案 |
| `yi-agent-rs/crates/yi-agent/src/tui/kanban_popup.rs` | Modify | 新增 `KanbanAction::{StartProject, StopProject}`、`PendingConfirm::StopProject`、`s` 启动与 `X` 停止交互 |
| `yi-agent-rs/crates/yi-agent/src/tui/app.rs` | Modify | 接入弹窗与斜杠命令的 `StartProject` / `StopProject` 派发 |
| `yi-agent-rs/crates/yi-agent/tests/tui_kanban_start.rs` | Create | 端到端集成测试（纯 TUI 启动、双 TUI 租约、全关即停、桌面端在线分流） |

---

### Task 1: `yi-agent-store::flock` 通用文件锁与路径约定

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-store/src/flock.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/lib.rs`

**Interfaces:**
- Produces:
  - `pub struct FileLock`（Drop 自动释放内核锁）
  - `pub fn try_acquire_exclusive(path: &Path) -> std::io::Result<Option<FileLock>>`
  - `pub fn acquire_shared(path: &Path) -> std::io::Result<FileLock>`
  - `pub fn is_exclusive_held(path: &Path) -> std::io::Result<bool>`
  - `pub fn app_server_lock_path(instance_home: &Path) -> PathBuf`
  - `pub fn tui_kanban_lease_path(runtime_dir: &Path) -> PathBuf`
  - `pub fn tui_kanban_host_lock_path(runtime_dir: &Path) -> PathBuf`
  - `pub fn session_driver_lock_path(runtime_dir: &Path) -> PathBuf`

- [ ] **Step 1: Write the failing unit tests in `flock.rs` and export module**

在 `yi-agent-rs/crates/yi-agent-store/src/lib.rs` 增加 `pub mod flock;`。
先在 `yi-agent-rs/crates/yi-agent-store/src/flock.rs` 写入空壳签名与单元测试：

```rust
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// 进程级建议性文件锁句柄。Drop 关闭 fd 时内核自动释放 `flock`，
/// 包括进程崩溃或 `kill -9`。锁文件本身保留不删除，避免与并发打开者发生 inode 竞态。
#[derive(Debug)]
pub struct FileLock {
    _file: File,
}

pub fn app_server_lock_path(instance_home: &Path) -> PathBuf {
    instance_home.join("app-server.lock")
}

pub fn tui_kanban_lease_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("tui-kanban.lease")
}

pub fn tui_kanban_host_lock_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("tui-kanban-host.lock")
}

pub fn session_driver_lock_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("session-driver.lock")
}

pub fn try_acquire_exclusive(_path: &Path) -> io::Result<Option<FileLock>> {
    todo!()
}

pub fn acquire_shared(_path: &Path) -> io::Result<FileLock> {
    todo!()
}

pub fn is_exclusive_held(_path: &Path) -> io::Result<bool> {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_lock_blocks_second_holder_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = app_server_lock_path(dir.path());

        assert!(!is_exclusive_held(&lock_path).unwrap());

        let first = try_acquire_exclusive(&lock_path)
            .unwrap()
            .expect("first acquire must succeed");
        assert!(is_exclusive_held(&lock_path).unwrap());
        assert!(try_acquire_exclusive(&lock_path).unwrap().is_none());

        drop(first);
        assert!(!is_exclusive_held(&lock_path).unwrap());
        assert!(try_acquire_exclusive(&lock_path).unwrap().is_some());
    }

    #[test]
    fn shared_leases_block_exclusive_until_last_holder_drops() {
        let dir = tempfile::tempdir().unwrap();
        let lease_path = tui_kanban_lease_path(dir.path());

        let lease_1 = acquire_shared(&lease_path).unwrap();
        let lease_2 = acquire_shared(&lease_path).unwrap();
        assert!(try_acquire_exclusive(&lease_path).unwrap().is_none());

        drop(lease_1);
        assert!(
            try_acquire_exclusive(&lease_path).unwrap().is_none(),
            "one shared lease still held"
        );

        drop(lease_2);
        assert!(
            try_acquire_exclusive(&lease_path).unwrap().is_some(),
            "all shared leases released"
        );
    }

    #[test]
    fn is_exclusive_held_returns_false_when_lock_file_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nonexistent-subdir").join("app-server.lock");
        assert!(!is_exclusive_held(&missing).unwrap());
        assert!(!missing.exists(), "probing must not create missing files");
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent-store --lib flock::tests`
Expected: FAIL (`not yet implemented`).

- [ ] **Step 3: Implement `flock.rs`**

在 `yi-agent-rs/crates/yi-agent-store/src/flock.rs` 补全实现：

```rust
fn open_lock_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
}

fn flock_nonblocking(file: &File, flags: libc::c_int) -> io::Result<bool> {
    let outcome = unsafe { libc::flock(file.as_raw_fd(), flags | libc::LOCK_NB) };
    if outcome == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if matches!(
        error.raw_os_error(),
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
    ) {
        return Ok(false);
    }
    Err(error)
}

pub fn try_acquire_exclusive(path: &Path) -> io::Result<Option<FileLock>> {
    let file = open_lock_file(path)?;
    if flock_nonblocking(&file, libc::LOCK_EX)? {
        Ok(Some(FileLock { _file: file }))
    } else {
        Ok(None)
    }
}

pub fn acquire_shared(path: &Path) -> io::Result<FileLock> {
    let file = open_lock_file(path)?;
    let outcome = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) };
    if outcome == 0 {
        Ok(FileLock { _file: file })
    } else {
        Err(io::Error::last_os_error())
    }
}

/// 非阻塞探测 `path` 上是否已有其他句柄持锁。文件不存在时直接返回 `Ok(false)`，
/// 不产生磁盘副作用。
pub fn is_exclusive_held(path: &Path) -> io::Result<bool> {
    let file = match OpenOptions::new().write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let acquired = flock_nonblocking(&file, libc::LOCK_EX)?;
    Ok(!acquired)
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent-store --lib flock::tests`
Expected: PASS (3 passed).

- [ ] **Step 5: Format and commit**

```bash
cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-store/src/flock.rs yi-agent-rs/crates/yi-agent-store/src/lib.rs
git commit -m "feat(store): add flock-based file lock and lease primitives"
```

---

### Task 2: `yi-agent-app-server` 公开看板装配契约并接入 `app-server.lock` / `session-driver.lock`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_install.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`

**Interfaces:**
- Consumes: `yi_agent_store::flock::{FileLock, app_server_lock_path, session_driver_lock_path, try_acquire_exclusive}`
- Produces:
  - `pub mod kanban_ops` in `yi-agent-app-server`:
    - `pub use crate::kanban_install::is_added;`
    - `pub use crate::rpc::kanban::{RemovalPlan, install_project, plan_removal, uninstall_project};`
  - `driver_tick_for_projects(projects: &[PathBuf], driver_locks: &mut HashMap<PathBuf, FileLock>, ...)`（供 `driver_tick` 与 Task 3 的单项目驱动共用）

- [ ] **Step 1: Write failing unit tests for per-project `session-driver.lock` mutual exclusion**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs` 底部新增 `#[cfg(test)] mod tests`，验证 `acquire_project_driver_lock`：
1. 锁未被占时获取并缓存进 `driver_locks`；
2. 锁已被另一宿主占用时返回 `false` 且不覆盖表项；
3. 另一宿主释放后再次调用可立即获取；
4. 项目离开活跃列表时 `retain_project_driver_locks` 自动释放对应锁。

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_lock_skips_project_held_by_another_host_and_takes_over_after_release() {
        let project = tempfile::tempdir().unwrap();
        let runtime_dir = yi_agent_store::scope::default_runtime_directory(project.path());
        let lock_path = yi_agent_store::flock::session_driver_lock_path(&runtime_dir);

        let external = yi_agent_store::flock::try_acquire_exclusive(&lock_path)
            .unwrap()
            .expect("external host holds lock");

        let mut locks = HashMap::new();
        assert!(
            !ensure_project_driver_lock(project.path(), &mut locks),
            "must skip while external host holds session-driver.lock"
        );
        assert!(!locks.contains_key(project.path()));

        drop(external);
        assert!(
            ensure_project_driver_lock(project.path(), &mut locks),
            "must take over immediately after external host releases lock"
        );
        assert!(locks.contains_key(project.path()));

        retain_project_driver_locks(&mut locks, &[]);
        assert!(
            yi_agent_store::flock::try_acquire_exclusive(&lock_path)
                .unwrap()
                .is_some(),
            "retaining empty project list must release cached lock"
        );
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent-app-server --lib server::driver::tick::tests`
Expected: FAIL (`ensure_project_driver_lock` not found).

- [ ] **Step 3: Implement `kanban_ops`, `app-server.lock`, and `session-driver.lock` in `driver_tick`**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/kanban_install.rs` 将 `is_added` 改为 `pub fn is_added`。
2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs` 将 `RemovalPlan`、`install_project`、`plan_removal`、`uninstall_project` 改为 `pub`。
3. 在 `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` 增加：
   ```rust
   pub mod kanban_ops {
       pub use crate::kanban_install::is_added;
       pub use crate::rpc::kanban::{RemovalPlan, install_project, plan_removal, uninstall_project};
   }
   ```
4. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs` 实现：
   ```rust
   pub(crate) fn ensure_project_driver_lock(
       project: &Path,
       driver_locks: &mut HashMap<PathBuf, yi_agent_store::flock::FileLock>,
   ) -> bool {
       if driver_locks.contains_key(project) {
           return true;
       }
       let runtime_dir = yi_agent_store::scope::default_runtime_directory(project);
       let lock_path = yi_agent_store::flock::session_driver_lock_path(&runtime_dir);
       match yi_agent_store::flock::try_acquire_exclusive(&lock_path) {
           Ok(Some(lock)) => {
               driver_locks.insert(project.to_path_buf(), lock);
               true
           }
           Ok(None) => false,
           Err(error) => {
               tracing::warn!(
                   project = %project.display(),
                   error = %error,
                   "cannot acquire session-driver.lock; skipping driver tick for project"
               );
               false
           }
       }
   }

   pub(crate) fn retain_project_driver_locks(
       driver_locks: &mut HashMap<PathBuf, yi_agent_store::flock::FileLock>,
       active_projects: &[PathBuf],
   ) {
       driver_locks.retain(|project, _| active_projects.iter().any(|p| p == project));
   }
   ```
   将 `driver_tick` 内部主体抽为 `pub(crate) async fn driver_tick_for_projects(projects: &[PathBuf], driver_locks: &mut HashMap<PathBuf, yi_agent_store::flock::FileLock>, ...)`：
   - 开始时先调用 `retain_project_driver_locks(driver_locks, projects);`
   - 循环遍历 `projects` 时，先检查 `if !ensure_project_driver_lock(project, driver_locks) { continue; }`。
   - `driver_tick` 保持签名仅新增 `driver_locks: &mut HashMap<PathBuf, yi_agent_store::flock::FileLock>`，读取 `let projects = yi_agent_store::resident::list(resident_dir);` 后委托给 `driver_tick_for_projects`。
5. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs` 的 `serve()` 中：
   - 启动时在 `resident_dir`（即 `<instance_home>`，测试中为 harness 隔离目录）上调用 `let _app_server_lock = yi_agent_store::flock::try_acquire_exclusive(&yi_agent_store::flock::app_server_lock_path(&resident_dir)).ok().flatten();` 并持有至 `serve()` 返回。
   - 初始化 `let mut driver_locks: HashMap<PathBuf, yi_agent_store::flock::FileLock> = HashMap::new();` 并传给 `driver_tick(...)`。

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent-app-server --lib server::driver::tick::tests`
Expected: PASS.

- [ ] **Step 5: Format and commit**

```bash
cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): export kanban ops and add app-server/session-driver flock guards"
```

---

### Task 3: `yi-agent-app-server` 单项目无头驱动循环与排空让位状态机

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`

**Interfaces:**
- Consumes: `driver_tick_for_projects`, `running_sessions`, `handle_turn_event`, `production_factory_with_binding`, `yi_agent_store::flock::{FileLock, is_exclusive_held, try_acquire_exclusive}`
- Produces:
  - `pub enum SingleProjectExitReason { Uninstalled, YieldedToDesktop, AllTuisExited }`
  - `pub struct SingleProjectDriverConfig { pub project: PathBuf, pub instance_home: PathBuf, pub runtime_dir: PathBuf, pub cfg: RuntimeConfig, pub models_path: PathBuf }`
  - `pub async fn serve_single_project_driver(config: SingleProjectDriverConfig, live_settings: Option<RuntimeSettingsBinding>) -> SingleProjectExitReason`

- [ ] **Step 1: Write failing unit tests for the lifecycle & drain-yield state machine**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs` 中先将生命周期决策抽为纯函数 `evaluate_lifecycle(input: LifecycleProbe) -> LifecycleDecision`，便于无 I/O 秒级单测覆盖所有分支：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SingleProjectExitReason {
    /// 用户通过 `/kanban stop` 或桌面端卸载了看板（`added.json` 已不存在）。
    Uninstalled,
    /// 桌面端已上线，且本宿主已排空所有活跃 turn，让位给桌面端接管。
    YieldedToDesktop,
    /// 所有持有 `tui-kanban.lease` 的 TUI 窗口均已退出。
    AllTuisExited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LifecycleProbe {
    pub kanban_added: bool,
    pub desktop_online: bool,
    pub any_tui_alive: bool,
    pub running_sessions: usize,
    pub already_draining: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LifecycleDecision {
    /// 正常继续驱动。
    Continue,
    /// 桌面端已上线但仍有活跃 turn：停止接新卡，登记 resident，等活跃 turn 归零。
    DrainForDesktop { first_transition: bool },
    /// 立即退出驱动循环。
    Exit(SingleProjectExitReason),
}

pub(crate) fn evaluate_lifecycle(_probe: LifecycleProbe) -> LifecycleDecision {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exits_immediately_when_uninstalled() {
        let decision = evaluate_lifecycle(LifecycleProbe {
            kanban_added: false,
            desktop_online: false,
            any_tui_alive: true,
            running_sessions: 0,
            already_draining: false,
        });
        assert_eq!(decision, LifecycleDecision::Exit(SingleProjectExitReason::Uninstalled));
    }

    #[test]
    fn yields_immediately_to_desktop_when_idle() {
        let decision = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: true,
            any_tui_alive: true,
            running_sessions: 0,
            already_draining: false,
        });
        assert_eq!(
            decision,
            LifecycleDecision::Exit(SingleProjectExitReason::YieldedToDesktop)
        );
    }

    #[test]
    fn drains_for_desktop_while_sessions_running_then_yields_when_zero() {
        let first = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: true,
            any_tui_alive: true,
            running_sessions: 1,
            already_draining: false,
        });
        assert_eq!(
            first,
            LifecycleDecision::DrainForDesktop {
                first_transition: true
            }
        );

        let second = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: true,
            any_tui_alive: true,
            running_sessions: 1,
            already_draining: true,
        });
        assert_eq!(
            second,
            LifecycleDecision::DrainForDesktop {
                first_transition: false
            }
        );

        let finished = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: true,
            any_tui_alive: true,
            running_sessions: 0,
            already_draining: true,
        });
        assert_eq!(
            finished,
            LifecycleDecision::Exit(SingleProjectExitReason::YieldedToDesktop)
        );
    }

    #[test]
    fn exits_when_all_tuis_gone_and_desktop_offline() {
        let decision = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: false,
            any_tui_alive: false,
            running_sessions: 1,
            already_draining: false,
        });
        assert_eq!(
            decision,
            LifecycleDecision::Exit(SingleProjectExitReason::AllTuisExited)
        );
    }

    #[test]
    fn continues_while_at_least_one_tui_alive_and_desktop_offline() {
        let decision = evaluate_lifecycle(LifecycleProbe {
            kanban_added: true,
            desktop_online: false,
            any_tui_alive: true,
            running_sessions: 0,
            already_draining: false,
        });
        assert_eq!(decision, LifecycleDecision::Continue);
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent-app-server --lib server::driver::single_project::tests`
Expected: FAIL (`not yet implemented`).

- [ ] **Step 3: Implement `evaluate_lifecycle` and `serve_single_project_driver`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs` 中：
1. 实现 `evaluate_lifecycle`：
   ```rust
   pub(crate) fn evaluate_lifecycle(probe: LifecycleProbe) -> LifecycleDecision {
       if !probe.kanban_added {
           return LifecycleDecision::Exit(SingleProjectExitReason::Uninstalled);
       }
       if probe.desktop_online {
           if probe.running_sessions == 0 {
               return LifecycleDecision::Exit(SingleProjectExitReason::YieldedToDesktop);
           }
           return LifecycleDecision::DrainForDesktop {
               first_transition: !probe.already_draining,
           };
       }
       if !probe.any_tui_alive {
           return LifecycleDecision::Exit(SingleProjectExitReason::AllTuisExited);
       }
       LifecycleDecision::Continue
   }
   ```
2. 实现 `serve_single_project_driver`：
   - 构造与 `serve()` 同源的最小局部状态：`drivers`、`driver_locks`、`threads`、`pending_activation`、`process_watches`、`children_watches`、`uploads`、`runtimes`、`thread_roots`、`hub`（空 `Broadcaster`）、`turn_tx/turn_rx`、`pending`、`perm_seq`、`theme`、`git_diff_handle`、`workspaces`、`lead_inbox`、`lead_action_inbox`、`lead_gate`、`build_agent`（调用 `production_factory_with_binding`）。
   - 两个定时器：`driver_ticker`（每 3 秒）与 `lifecycle_ticker`（每 1 秒），以及 `turn_rx.recv()` 分支（直接调用现有 `handle_turn_event`）。
   - 在 `lifecycle_ticker.tick()` 分支中：
     - `kanban_added = crate::kanban_install::is_added(&config.project)`
     - `desktop_online = yi_agent_store::flock::is_exclusive_held(&app_server_lock_path(&config.instance_home)).unwrap_or(false)`
     - `any_tui_alive = yi_agent_store::flock::try_acquire_exclusive(&tui_kanban_lease_path(&config.runtime_dir)).map(|opt| opt.is_none()).unwrap_or(true)`
     - `running = crate::session_driver::running_sessions(&threads)`
     - 根据 `evaluate_lifecycle` 结果：
       - `Continue`：无事发生。
       - `DrainForDesktop { first_transition }`：置 `draining = true`；若 `first_transition`，调用 `let _ = yi_agent_store::resident::require(&config.instance_home, &config.project, "superpowers-kanban");`。
       - `Exit(reason)`：
         - 若 `reason == SingleProjectExitReason::YieldedToDesktop`，确保调用一次 `yi_agent_store::resident::require(&config.instance_home, &config.project, "superpowers-kanban")`；
         - 释放 `driver_locks.clear()`（立刻交出 `session-driver.lock`）；
         - 取消所有仍在跑的活跃会话（`for session in threads.values() { session.cancel(); }`）；
         - 返回 `reason`。
   - 在 `driver_ticker.tick()` 分支中：若 `!draining`，调用 `driver_tick_for_projects(&[config.project.clone()], &mut driver_locks, ...)`。
3. 在 `server/driver/mod.rs`、`server.rs`、`lib.rs` 导出 `SingleProjectDriverConfig`、`SingleProjectExitReason`、`serve_single_project_driver`。

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent-app-server --lib server::driver::single_project::tests`
Expected: PASS (5 passed).

- [ ] **Step 5: Format and commit**

```bash
cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): add headless single-project driver loop with drain-and-yield"
```

---

### Task 4: `yi-agent kanban-host` 隐藏子命令与 TUI 启动租约

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/kanban_host.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`

**Interfaces:**
- Consumes: `yi_agent_store::flock::*`, `yi_agent_supervisors::daemon::{ensure_running, stop}`, `yi_agent_app_server::{SingleProjectDriverConfig, SingleProjectExitReason, serve_single_project_driver}`
- Produces:
  - `Command::KanbanHost { project: PathBuf }` (`#[command(hide = true)]`)
  - `pub(crate) fn run_kanban_host(cli: Cli, project: PathBuf) -> anyhow::Result<()>`
  - `pub(crate) fn spawn_kanban_host_detached(project: &Path) -> Result<(), String>`
  - `pub(crate) fn acquire_tui_kanban_lease(workdir: &Path) -> Option<yi_agent_store::flock::FileLock>`

- [ ] **Step 1: Write failing unit tests for CLI parsing and lease acquisition**

在 `yi-agent-rs/crates/yi-agent/src/config.rs` 的测试模块增加：

```rust
#[test]
fn cli_parses_hidden_kanban_host_subcommand() {
    let cli = Cli::parse_from(["yi-agent", "kanban-host", "--project", "/tmp/demo"]);
    assert!(matches!(
        cli.command,
        Some(Command::KanbanHost { ref project }) if project == Path::new("/tmp/demo")
    ));
}
```

并在 `yi-agent-rs/crates/yi-agent/src/kanban_host.rs` 写入单元测试：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tui_lease_holds_shared_lock_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = yi_agent_store::scope::default_runtime_directory(dir.path());
        let lease_path = yi_agent_store::flock::tui_kanban_lease_path(&runtime_dir);

        let lease_a = acquire_tui_kanban_lease_at(&runtime_dir).expect("lease a");
        let lease_b = acquire_tui_kanban_lease_at(&runtime_dir).expect("lease b");
        assert!(yi_agent_store::flock::try_acquire_exclusive(&lease_path).unwrap().is_none());

        drop(lease_a);
        assert!(yi_agent_store::flock::try_acquire_exclusive(&lease_path).unwrap().is_none());

        drop(lease_b);
        assert!(yi_agent_store::flock::try_acquire_exclusive(&lease_path).unwrap().is_some());
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent --bin yi-agent cli_parses_hidden_kanban_host_subcommand`
Expected: FAIL (`Command::KanbanHost` not defined).

- [ ] **Step 3: Implement `Command::KanbanHost`, `kanban_host.rs`, and TUI lease wiring**

1. 在 `yi-agent-rs/crates/yi-agent/src/config.rs` 的 `enum Command` 中添加：
   ```rust
   /// 内部命令：TUI 独活时为单个项目运行的无头看板宿主。
   #[command(hide = true)]
   KanbanHost {
       #[arg(long)]
       project: PathBuf,
   },
   ```
2. 在 `yi-agent-rs/crates/yi-agent/src/kanban_host.rs` 实现：
   - `acquire_tui_kanban_lease_at(runtime_dir: &Path) -> Option<FileLock>` 与 `acquire_tui_kanban_lease(workdir: &Path) -> Option<FileLock>`（按 `runtime_directory_for(workdir)` 解析路径并调 `flock::acquire_shared`）。
   - `spawn_kanban_host_detached(project: &Path) -> Result<(), String>`：
     - 取 `std::env::current_exe()`；
     - 构造 `Command::new(exe)`，参数 `["kanban-host", "--project", project]`；
     - `stdin/stdout/stderr(Stdio::null())`；
     - Unix 下通过 `CommandExt::pre_exec` 调用 `libc::setsid()` 脱离当前 TUI 进程组；
     - `spawn()` 并返回 `Ok(())`。
   - `run_kanban_host(cli: Cli, project: PathBuf) -> anyhow::Result<()>`：
     - 规范化 `project` 路径，解析 `runtime_dir` 与 `instance_home = yi_agent_store::paths::instance_home().unwrap_or_else(|| project.join(".yi-agent"))`；
     - 在 `tui_kanban_host_lock_path(&runtime_dir)` 获取排他锁；若 `None`（已有宿主运行），直接 `return Ok(())`；
     - 唤醒独立项目 daemon：`yi_agent_supervisors::daemon::ensure_running(&project)`；
     - 用 `config::load_lenient_with_binding(&cli)` 装配 `RuntimeConfig` 与 `live_settings`（并将 `cfg.workdir = project.clone()`）；
     - 启动 tokio runtime 调用 `serve_single_project_driver(...)`，得到 `exit_reason`；
     - 根据 `exit_reason` 收尾：
       - `SingleProjectExitReason::YieldedToDesktop`：不碰项目 daemon，直接退出（由桌面端无缝接管）；
       - `SingleProjectExitReason::Uninstalled | SingleProjectExitReason::AllTuisExited`：再次确认桌面端不在线（`!is_exclusive_held(&app_server_lock_path(&instance_home))`），若不在线则调用 `let _ = yi_agent_supervisors::daemon::stop(&project);`。
3. 在 `yi-agent-rs/crates/yi-agent/src/main.rs`：
   - 声明 `mod kanban_host;`；
   - 在 `match cli.command` 中增加 `Some(Command::KanbanHost { ref project }) => kanban_host::run_kanban_host(cli.clone(), project.clone())`；
   - 在 `run_agent`（TUI 启动入口）中创建 `let _tui_kanban_lease = kanban_host::acquire_tui_kanban_lease(&config.workdir);` 并持有至整个 TUI 会话退出。

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent --bin yi-agent "cli_parses_hidden_kanban_host_subcommand|tui_lease_holds_shared_lock_until_dropped"`
Expected: PASS.

- [ ] **Step 5: Format and commit**

```bash
cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent/src/config.rs yi-agent-rs/crates/yi-agent/src/kanban_host.rs yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "feat(tui): add hidden kanban-host subcommand and TUI shared lease"
```

---

### Task 5: TUI 启动/停止看板客户端、斜杠命令与弹窗交互

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/kanban_client.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/kanban_popup.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`

**Interfaces:**
- Consumes:
  - `yi_agent_app_server::kanban_ops::{RemovalPlan, install_project, is_added, plan_removal, uninstall_project}`
  - `yi_agent_store::flock::{app_server_lock_path, is_exclusive_held}`
  - `yi_agent_store::resident::{release, require}`
  - `yi_agent_supervisors::daemon::ensure_running`
  - `crate::kanban_host::spawn_kanban_host_detached`
- Produces:
  - `pub fn start_project_kanban(workdir: &Path) -> Result<String, String>`
  - `pub fn stop_project_kanban(workdir: &Path) -> Result<String, String>`
  - `KanbanSlashAction::{StartProject, StopProject}`
  - `KanbanAction::{StartProject, StopProject}`

- [ ] **Step 1: Write failing unit tests for slash parsing and popup state machine**

1. 在 `yi-agent-rs/crates/yi-agent/src/tui/slash.rs` 现有 `parse_kanban_args_covers_all_subcommands_and_errors` 中添加断言：
   ```rust
   assert_eq!(parse_kanban_args("start"), Ok(KanbanSlashAction::StartProject));
   assert_eq!(parse_kanban_args("stop"), Ok(KanbanSlashAction::StopProject));
   ```
   并同步更新 `argument_usage` 测试断言包含 `start|stop|`。
2. 在 `yi-agent-rs/crates/yi-agent/src/tui/kanban_popup.rs` 现有测试模块新增：
   ```rust
   #[test]
   fn s_key_triggers_start_project_when_empty_or_offline() {
       for mode in [
           BoardMode::EmptyNoBoard,
           BoardMode::OfflineReadOnly {
               reason: "未连接".into(),
           },
       ] {
           let mut popup = KanbanPopup::new_loading();
           popup.apply_snapshot(KanbanBoardSnapshot {
               mode,
               switch_enabled: true,
               switch_scope: "default".into(),
               cards: vec![],
               merge_block: None,
               parse_warning: None,
           });
           let key = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE);
           assert_eq!(
               popup.handle_key(key),
               KanbanKeyResult::Action(KanbanAction::StartProject)
           );
       }
   }

   #[test]
   fn shift_x_confirms_before_stopping_online_kanban() {
       let mut popup = KanbanPopup::new_loading();
       popup.apply_snapshot(KanbanBoardSnapshot {
           mode: BoardMode::Online,
           switch_enabled: true,
           switch_scope: "default".into(),
           cards: vec![],
           merge_block: None,
           parse_warning: None,
       });

       let stop_key = KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT);
       assert_eq!(popup.handle_key(stop_key), KanbanKeyResult::Handled);

       let cancel = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
       assert_eq!(popup.handle_key(cancel), KanbanKeyResult::Handled);

       assert_eq!(popup.handle_key(stop_key), KanbanKeyResult::Handled);
       let confirm = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
       assert_eq!(
           popup.handle_key(confirm),
           KanbanKeyResult::Action(KanbanAction::StopProject)
       );
   }
   ```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent --bin yi-agent "parse_kanban_args_covers_all_subcommands_and_errors|s_key_triggers_start_project_when_empty_or_offline|shift_x_confirms_before_stopping_online_kanban"`
Expected: FAIL (`StartProject` / `StopProject` variants not found).

- [ ] **Step 3: Implement client operations, slash commands, popup shortcuts, and `app.rs` dispatch**

1. **`tui/kanban_client.rs`**：
   - 新增 `start_project_kanban(workdir: &Path) -> Result<String, String>`（及便于测试注入路径的内部函数）：
     1. 校验 `workdir` 存在且在 git 仓库内（`git rev-parse --is-inside-work-tree` 或 `.git` 探测，非 git 仓库返回明确中文错误）；
     2. 若当前 `fetch_board(workdir).mode == BoardMode::Online` 且 `kanban_ops::is_added(workdir)`，直接返回 `Ok("当前项目看板已在运行".into())`；
     3. 解析 `exe = std::env::current_exe()`，调用 `kanban_ops::install_project(workdir, &exe)?`；
     4. 检查桌面端是否在线：`desktop_online = instance_home.map(|h| flock::is_exclusive_held(&flock::app_server_lock_path(&h)).unwrap_or(false)).unwrap_or(false)`；
     5. 若 `desktop_online`：
        - 调用 `yi_agent_store::resident::require(&instance_home, workdir, "superpowers-kanban")`；
        - 调用 `yi_agent_supervisors::daemon::ensure_running(workdir)`；
     6. 否则（仅 TUI）：
        - 调用 `crate::kanban_host::spawn_kanban_host_detached(workdir)?`；
     7. 轮询等待 `fetch_board(workdir).mode == BoardMode::Online`（每 100ms，最长 10 秒）；超时返回清晰中文错误，成功返回：
        - `desktop_online`：`Ok("当前项目看板已启动（由桌面端驱动）".into())`
        - 仅 TUI：`Ok("当前项目看板已启动".into())`
   - 新增 `stop_project_kanban(workdir: &Path) -> Result<String, String>`：
     1. 调用 `kanban_ops::plan_removal(workdir, Duration::from_secs(2))`：
        - `RefuseNotAdded` → `Err("当前项目尚未启动看板".into())`
        - `RefuseBusy(reason)` → `Err(format!("看板当前正忙，无法安全停止：{reason}"))`
        - `Proceed(board)` → 调用 `kanban_ops::uninstall_project(workdir, board.as_ref())?`；
     2. 若 `instance_home` 存在，调用 `let _ = yi_agent_store::resident::release(&instance_home, workdir, "superpowers-kanban");`；
     3. 等待看板下线（轮询最多 3 秒，直到 query socket 不再应答，确保用户立即看到离线状态）；
     4. 返回 `Ok("当前项目看板已停止（历史数据已保留）".into())`。

2. **`tui/slash.rs`**：
   - `KanbanSlashAction` 新增 `StartProject`、`StopProject`；
   - `parse_kanban_args` 增加 `["start"] => Ok(KanbanSlashAction::StartProject)` 与 `["stop"] => Ok(KanbanSlashAction::StopProject)`；
   - 更新 `KANBAN_USAGE` 与 `SlashCommand::Kanban.argument_usage()`。

3. **`tui/kanban_popup.rs`**：
   - `KanbanAction` 新增 `StartProject`、`StopProject`；
   - `PendingConfirm` 新增 `StopProject`；
   - `handle_key` 中：
     - `EmptyNoBoard` / `OfflineReadOnly` 状态下按 `s`：设置 `self.status = Some("正在启动当前项目看板...".into())`，返回 `KanbanKeyResult::Action(KanbanAction::StartProject)`；
     - `Online` 状态下按 `X`：设置 `self.confirm = Some(PendingConfirm::StopProject)`，返回 `KanbanKeyResult::Handled`；
     - 确认态 `PendingConfirm::StopProject` 下按 `y`：设置 `self.status = Some("正在停止当前项目看板...".into())`，返回 `KanbanKeyResult::Action(KanbanAction::StopProject)`。
   - 渲染逻辑：
     - `EmptyNoBoard` / `OfflineReadOnly` 的底部快捷键栏和空态提示展示 `s 启动看板`；
     - `Online` 的底部快捷键栏补充 `X 停止看板`；
     - `PendingConfirm::StopProject` 显示 `确认停止当前项目看板？(保留历史数据) [y/N]`。

4. **`tui/app.rs`**：
   - `dispatch_kanban_action` 中增加：
     - `KanbanAction::StartProject => super::kanban_client::start_project_kanban(workdir)`
     - `KanbanAction::StopProject => super::kanban_client::stop_project_kanban(workdir)`
   - `execute_slash_command` 的 `SlashCommand::Kanban` 分支增加：
     - `Ok(KanbanSlashAction::StartProject)`：调用 `super::kanban_client::start_project_kanban(workdir)`，把结果写入 `HistoryCell::Separator`；
     - `Ok(KanbanSlashAction::StopProject)`：调用 `super::kanban_client::stop_project_kanban(workdir)`，把结果写入 `HistoryCell::Separator`。
   - 同步更新 `app.rs` 中列举全部 `KanbanAction` 变体的单元测试。

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent --bin yi-agent "kanban"`
Expected: PASS.

- [ ] **Step 5: Format and commit**

```bash
cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent/src/tui/
git commit -m "feat(tui): add /kanban start|stop commands and popup shortcuts"
```

---

### Task 6: 端到端集成测试与全量验证

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/tests/tui_kanban_start.rs`

**Interfaces:**
- Consumes: `CARGO_BIN_EXE_yi-agent`, `yi_agent_store::flock::*`, `yi_agent_store::resident::list`, `yi_agent_app_server::kanban_ops::install_project`

- [ ] **Step 1: Write end-to-end integration tests**

创建 `yi-agent-rs/crates/yi-agent/tests/tui_kanban_start.rs`，使用隔离的 `YI_AGENT_HOME` 与 `YI_AGENT_RUNTIME_DIR`（均为 `tempfile::tempdir()`）测试 3 个真实进程场景：

1. `kanban_host_stays_alive_across_multiple_tui_leases_and_exits_when_last_drops`：
   - 初始化临时 git 仓库，调用 `install_project` 装配看板；
   - 持有两把 `tui-kanban.lease` 的 `LOCK_SH`（`lease_1`, `lease_2`）；
   - 拉起 `yi-agent kanban-host --project <repo>`；
   - 轮询验证 `superpowers-kanban` query socket 在线（`board/list` 返回成功）；
   - 释放 `lease_1`，等待 2 秒，验证 `kanban-host` 子进程仍在运行且 `board/list` 仍在线；
   - 释放 `lease_2`，在 8 秒内等待 `kanban-host` 退出（`try_wait` 返回 `Some(status)`），并验证 `board/list` 已不可达（看板进程已停）。
2. `kanban_host_exits_when_uninstalled_via_added_json_removal`：
   - 持有 `lease_1`，拉起 `kanban-host` 并确认 `board/list` 在线；
   - 调用 `uninstall_project` 删掉清单与 `added.json`；
   - 在 8 秒内验证 `kanban-host` 自动退出（无需释放 `lease_1`）。
3. `kanban_host_yields_to_desktop_and_registers_resident`：
   - 持有 `lease_1`，拉起 `kanban-host` 并确认 `board/list` 在线；
   - 测试进程获取 `<instance_home>/app-server.lock`（模拟桌面端上线）；
   - 在 8 秒内验证 `kanban-host` 自动退出，`<instance_home>/resident-daemons.json` 已登记该项目，且 `session-driver.lock` 已被释放（桌面端可立即获取）。

- [ ] **Step 2: Run integration tests**

Run: `cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo test -p yi-agent --test tui_kanban_start`
Expected: PASS (3 passed).

- [ ] **Step 3: Update project-management docs, format, commit, and run full `just ci`**

同步更新 `docs/project-management/` 下对应 TUI/看板模块条目（标记 `[x]` 并附代码位置）与 `docs/project-management/README.md` 计数，然后提交并跑全量门禁：

```bash
cd .worktrees/feat-tui-kanban-start/yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent/tests/tui_kanban_start.rs docs/project-management/
git commit -m "test(tui): add e2e integration tests for kanban-host lifecycle and desktop yield"
cd yi-agent-rs && just ci
```
Expected: `just ci` 全绿（24 道门禁全部通过）。
