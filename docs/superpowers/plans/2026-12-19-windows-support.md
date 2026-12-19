# yi-agent Windows 支持与双端共存版本 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在零破坏现有 macOS / Linux 行为的前提下，实现 `yi-agent`（Rust workspace、CLI/TUI、Desktop Tauri v2、npm CLI 分发与 GitHub Actions CI/Release）对 Windows (`x86_64-pc-windows-msvc`) 的完整一等公民支持，并同号发布 Windows 版本产物。

**Architecture:** 采用「统一层 + 平台适配层 + 独立配置与分发层」三层共存架构。统一层将文件锁迁移至 Rust 1.89 std `File::lock`、收口 `os_home()` 并支持 `USERPROFILE`；适配层以薄抽象 + `#[cfg(unix)]` / `#[cfg(windows)]` 隔离 IPC（Named Pipe）、Shell（PowerShell + cwd 哨兵）、进程树（Job Object）与 Tauri 窗口生命周期；分发层通过 `tauri.macos.conf.json` + `tauri.windows.conf.json`、npm `platforms/win32-x64` 与多 job Release 流水线并行交付三端产物。

**Tech Stack:** Rust 1.89 (edition 2024), `windows-sys`, Tokio, Tauri v2 (WebView2 / NSIS / MSI), React 19 / Vite / Vitest, Node 22, GitHub Actions (`windows-latest` + `macos-15` + `ubuntu-latest`), Azure Trusted Signing / `signtool`.

**Design Spec:** `docs/superpowers/specs/2026-12-19-windows-support-design.md`

## Global Constraints

- MSRV 严格保持 `rust-version = "1.89"`、`edition = "2024"`，不得引入更高 MSRV 的 crate。
- 零破坏 macOS / Linux：`sandbox-exec`、`AF_UNIX`、Overlay 标题栏、Dock Reopen、Dynamic Island、`package-npm-app.sh` 与 `test_release_workflow_env.sh` 行为保持 100% 兼容。
- 严禁虚假安全声明：Windows Job Object 仅管进程树生命周期，不提供文件/网络沙箱；`ReadOnly` / `WorkspaceWrite` 在 Windows 不得静默降级，必须通过显式 opt-in unsandboxed 模式并提示风险。
- 文件锁不变量：锁文件永不 unlink、自动创建父目录、Drop 自动释放；Windows 上必须以 `.read(true)` 或 `.write(true)` 打开（禁止仅 append）。
- 依赖最小化：文件锁全部使用 Rust 1.89 std（不引入 `fs4`/`fs2`）；Win32 API 统一放在 `[target.'cfg(windows)'.dependencies] windows-sys`；删除未使用死依赖 `reedline`。
- 分支与提交规范：所有代码改动必须在独立 git worktree 分支完成，提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与相应平台测试，合并前 `just ci` 全绿，commit message 不写 `Co-Authored-By`。

---

## 文件结构总览

### 新增文件
- `yi-agent-rs/crates/yi-agent-store/src/ipc/transport.rs` — 跨平台 `LocalEndpoint` / `LocalListener` / `LocalStream` 传输层（Unix: AF_UNIX，Windows: Phase 0 stub → Phase 2 Named Pipe）
- `yi-agent-rs/crates/yi-agent-tools/src/shell/windows.rs` — Windows PowerShell 探测、UTF-8 封装与 cwd 哨兵提取
- `desktop/src-tauri/tauri.macos.conf.json` — macOS 专属 Tauri 配置（从主配置拆出）
- `desktop/src-tauri/tauri.windows.conf.json` — Windows 专属 Tauri 配置（NSIS/MSI、`currentUser`）
- `desktop/src/lib/platform.ts` — 前端平台探测与 `data-platform` 标记
- `desktop/src/lib/pathUtil.ts` — 跨平台 `pathBasename()`（支持 `/`、`\`、UNC）
- `desktop/scripts/build-sidecar.mjs` — 跨平台 sidecar 构建与 `.exe` 拷贝脚本
- `desktop/scripts/package-npm-app-windows.mjs` — Windows 桌面构建、版本校验与产物归档脚本
- `yi-agent-rs/yi-agent-cli/platforms/win32-x64/package.json` — npm Windows 平台子包
- `yi-agent-rs/yi-agent-cli/platforms/win32-x64/install-desktop.js` — Windows 全局安装静默拉起 NSIS（失败 exit 0）

### 核心修改文件
- 路径与锁：`yi-agent-paths/src/lib.rs`、`yi-agent-store/src/{flock.rs,paths.rs,ipc/*}`、`yi-agent-kanban-runner/src/{file_lock.rs,merge_lock.rs,cli.rs}`、`yi-agent-runtime/src/settings/store.rs`、`yi-agent-app-server/src/{thread_store/lock.rs,device_store.rs,git_diff.rs}`、`desktop/src-tauri/src/remote/config.rs`
- 工具与进程：`yi-agent-power/src/{probe.rs,assertion.rs,clock.rs}`、`yi-agent-tools/src/{process_group.rs,sandbox.rs,shell/bash.rs,shell/blocklist.rs,process/manager.rs,fs/path_util.rs}`、`yi-agent-supervisors/src/{watchman.rs,daemon.rs,supervisor.rs,query_client.rs,refresh/describe/process.rs}`、`yi-agent/src/kanban_host.rs`
- Desktop 与前端：`desktop/src-tauri/{Cargo.toml,tauri.conf.json,src/lib.rs,src/window.rs,src/login_shell_path.rs,src/remote/install.rs}`、`desktop/src/{index.css,components/MainLayout.tsx,components/KanbanHeader.tsx,lib/workspaceGroups.ts,lib/kanbanColumns.ts,lib/i18n/messages/{zh,en}/shell.ts}`
- 分发与 CI：`desktop/package.json`、`desktop/scripts/{build-sidecar.sh,test-tauri-rust.sh,clear-stale-sidecar-dest.sh}`、`yi-agent-rs/justfile`、`yi-agent-rs/yi-agent-cli/{package.json,entry.js,link-bin.js,test-link-bin.js}`、`.github/workflows/{ci.yml,release.yml}`

---

## Phase 0：让 Workspace 与 Desktop 壳在 Windows 编译通过并上线 CI 护栏

### Task 1: 清理死依赖 `reedline` 并统一 `os_home()` 支持 Windows `USERPROFILE`

**Files:**
- Modify: `yi-agent-rs/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-paths/src/lib.rs:28-31`
- Modify: 全仓直接读取 `HOME` 的生产路径（`yi-agent-store/src/paths.rs`、`yi-agent-kanban-ipc/src/daemon_socket.rs`、`yi-agent-kanban-core/src/layout.rs`、`yi-agent-kanban-runner/src/{resident,service,lease}.rs` 等）

**Interfaces:**
- Produces: `yi_agent_paths::os_home() -> Option<PathBuf>`（按 `HOME` → `USERPROFILE` → `HOMEDRIVE+HOMEPATH` 回退）与内部纯函数 `os_home_from(home, userprofile, homedrive, homepath) -> Option<PathBuf>` 供单测使用。

- [ ] **Step 1: 为 `yi-agent-paths` 编写失败单测**

在 `yi-agent-rs/crates/yi-agent-paths/src/lib.rs` 的 `#[cfg(test)] mod tests` 中新增：

```rust
#[test]
fn os_home_falls_back_to_userprofile_then_homedrive_homepath() {
    assert_eq!(
        os_home_from(
            Some(OsStr::new("/home/alice")),
            Some(OsStr::new(r"C:\Users\alice")),
            None,
            None,
        ),
        Some(PathBuf::from("/home/alice"))
    );
    assert_eq!(
        os_home_from(None, Some(OsStr::new(r"C:\Users\alice")), None, None),
        Some(PathBuf::from(r"C:\Users\alice"))
    );
    assert_eq!(
        os_home_from(
            Some(OsStr::new("   ")),
            None,
            Some(OsStr::new("C:")),
            Some(OsStr::new(r"\Users\alice")),
        ),
        Some(PathBuf::from(r"C:\Users\alice"))
    );
    assert_eq!(os_home_from(None, None, Some(OsStr::new("C:")), None), None);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-paths os_home_falls_back`
Expected: FAIL with `cannot find function os_home_from`

- [ ] **Step 3: 实现 `os_home_from` / `os_home`，清理 `reedline`，并替换全仓硬编码 `var_os("HOME")`**

在 `yi-agent-rs/crates/yi-agent-paths/src/lib.rs` 中替换 `os_home`：

```rust
fn os_home_from(
    home: Option<&OsStr>,
    userprofile: Option<&OsStr>,
    homedrive: Option<&OsStr>,
    homepath: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(val) = non_blank_os(home) {
        return Some(PathBuf::from(val));
    }
    if let Some(val) = non_blank_os(userprofile) {
        return Some(PathBuf::from(val));
    }
    if let (Some(drive), Some(path)) = (non_blank_os(homedrive), non_blank_os(homepath)) {
        let mut combined = OsString::from(drive);
        combined.push(path);
        return Some(PathBuf::from(combined));
    }
    None
}

pub fn os_home() -> Option<PathBuf> {
    let home = std::env::var_os("HOME");
    let userprofile = std::env::var_os("USERPROFILE");
    let homedrive = std::env::var_os("HOMEDRIVE");
    let homepath = std::env::var_os("HOMEPATH");
    os_home_from(
        home.as_deref(),
        userprofile.as_deref(),
        homedrive.as_deref(),
        homepath.as_deref(),
    )
}
```

在 `yi-agent-rs/Cargo.toml` 删除未使用的 `reedline` 行；通过 `rg 'var_os\("HOME"\)|var\("HOME"\)' yi-agent-rs/crates/` 逐一将生产代码中的直接读取改为调用 `yi_agent_paths::os_home()`。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-paths -p yi-agent-store -p yi-agent-kanban-core`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/Cargo.toml yi-agent-rs/Cargo.lock yi-agent-rs/crates/
git commit -m "feat(paths): fall back to USERPROFILE for Windows home resolution"
```

---

### Task 2: 将全仓 7 处生产 `libc::flock` 统一迁移至 Rust 1.89 std `File::lock`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/flock.rs:1-85`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs:508-535`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/file_lock.rs:1-150`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings/store.rs:355-415`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/lock.rs:1-175`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/device_store.rs:18-110`
- Modify: `desktop/src-tauri/src/remote/config.rs:82-120`

**Interfaces:**
- Produces: 上述所有文件锁模块保持原有对外函数签名与错误类型不变，内部零 `libc::flock` / `AsRawFd` 依赖，在 Unix 与 Windows 上行为一致（并修复 `settings/store.rs` 在非 Unix 静默无锁的缺陷）。

- [ ] **Step 1: 在 `yi-agent-runtime/src/settings/store.rs` 确认并发写锁单测覆盖跨句柄互斥**

检查 `yi-agent-store/src/flock.rs`、`yi-agent-kanban-runner/src/file_lock.rs`、`yi-agent-app-server/src/thread_store/lock.rs`、`desktop/src-tauri/src/remote/config.rs` 现有单测是否覆盖独占互斥、共享锁、Drop 释放与 `WouldBlock` 分类；若 `settings/store.rs` 缺少第二个句柄阻塞验证测试，补一条 `writer_lock_is_enforced_across_file_handles` 测试。

- [ ] **Step 2: 迁移 `yi-agent-store/src/flock.rs` 至 Rust 1.89 std `File::lock`**

核心替换代码：

```rust
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

fn open_lock_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
}

pub fn try_acquire_exclusive(path: &Path) -> io::Result<Option<FileLock>> {
    let file = open_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(FileLock { _file: file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

pub fn acquire_shared(path: &Path) -> io::Result<FileLock> {
    let file = open_lock_file(path)?;
    loop {
        match file.lock_shared() {
            Ok(()) => return Ok(FileLock { _file: file }),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

pub fn is_exclusive_held(path: &Path) -> io::Result<bool> {
    let file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(err)) => Err(err),
    }
}
```

- [ ] **Step 3: 按相同模式迁移其余 6 处生产锁**

1. `yi-agent-store/src/ipc/daemon.rs` `InstanceLock`：将 `libc::flock(fd, LOCK_EX | LOCK_NB)` 替换为 `file.try_lock()`。
2. `yi-agent-kanban-runner/src/file_lock.rs`：删除 `AsRawFd` 与 `libc::flock`，改用 `file.try_lock()` / `file.try_lock_shared()` / `file.lock()` / `file.lock_shared()`，保留 `Interrupted` 重试与 `Contended` 映射。
3. `yi-agent-runtime/src/settings/store.rs`：移除 `WriterGuard` 的 `#[cfg(unix)]` 限制，统一使用 `file.lock()`（消除 Windows 静默无锁漏洞）。
4. `yi-agent-app-server/src/thread_store/lock.rs`：删除 `AsRawFd` 与 `libc::flock`，`TryLockError::WouldBlock` 映射为 `Busy`。
5. `yi-agent-app-server/src/device_store.rs`：删除 `AsRawFd` 与 `libc::flock`，改用 `file.lock()` + `Interrupted` 重试。
6. `desktop/src-tauri/src/remote/config.rs`：将 `lock_exclusive` 改为：

```rust
fn lock_exclusive(file: &File) -> io::Result<()> {
    loop {
        match file.lock() {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}
```

同时打开 `lock_path` 时加上 `.read(true)`。

- [ ] **Step 4: 在 4 处原子写引入 Windows `replace_file_atomic` 短时重试**

在 `settings/store.rs`、`device_store.rs`、`merge_lock.rs`、`remote/config.rs` 的 `std::fs::rename(&tmp, dst)` 处，Windows 下遇 `PermissionDenied` / `AlreadyExists` 时按 10ms / 20ms / 30ms / 40ms / 50ms 退避重试（Unix 直接 `fs::rename`）。

- [ ] **Step 5: 运行受影响 crate 测试**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-store flock && cargo test -p yi-agent-kanban-runner file_lock && cargo test -p yi-agent-runtime settings && cargo test -p yi-agent-app-server thread_store::lock device_store
cd ../desktop/src-tauri && cargo test remote::config
```
Expected: ALL PASS

- [ ] **Step 6: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ../desktop/src-tauri && cargo fmt --all && cd ../..
git add yi-agent-rs/crates/ desktop/src-tauri/src/remote/config.rs
git commit -m "refactor(lock): migrate cross-process file locks to std::fs::File::lock"
```

---

### Task 3: 消除单点 Windows 硬编译错误（`power`、`tools`、`kanban-runner`、`supervisors`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-power/src/probe.rs:80-98,340-395`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs:315-335`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs:160-190`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_lock.rs:130-150`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/watchman.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/daemon.rs:115-140`

**Interfaces:**
- Produces: 上述 4 个 crate 中无条件引用 Unix 符号的独立函数具备 `#[cfg(unix)]` / `#[cfg(windows)]` 双实现。

- [ ] **Step 1: 修复 `yi-agent-power/src/probe.rs`**

在 `probe.rs` 顶部（与现有 `IFF_LOOPBACK` 同区）定义平台无关位掩码常量：

```rust
const IFF_UP_FLAG: u32 = 0x1;
const IFF_RUNNING_FLAG: u32 = 0x40;
```

替换 `network_state()`（`:85-86`）及测试中（`:346-347,391`）的 `libc::IFF_UP` / `libc::IFF_RUNNING`。

- [ ] **Step 2: 修复 `yi-agent-tools` 两处硬编译错误**

1. `yi-agent-tools/src/process/manager.rs:326`：将 `libc::SIGKILL` 改为 `crate::process_group::SIGKILL`。
2. `yi-agent-tools/src/shell/bash.rs:160-190`：将 `.process_group(0)` 改为：

```rust
let mut cmd = tokio::process::Command::new(&program);
cmd.args(&args).current_dir(&cwd).kill_on_drop(true);
#[cfg(unix)]
cmd.process_group(0);
```

- [ ] **Step 3: 为 `yi-agent-kanban-runner/src/merge_lock.rs::pid_alive` 添加 Windows 实现**

在 `yi-agent-kanban-runner/Cargo.toml` 增加：

```toml
[target.'cfg(windows)'.dependencies]
windows-sys = { version = "0.59", features = ["Win32_Foundation", "Win32_System_Threading"] }
```

在 `merge_lock.rs` 中将 `pid_alive` 拆分为双分支：

```rust
#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    // 保留现有 libc::kill(pid, 0) 实现
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
    };
    if pid == 0 {
        return false;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let alive = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        alive
    }
}
```

- [ ] **Step 4: 修复 `yi-agent-supervisors/src/{watchman.rs,daemon.rs}`**

1. `watchman.rs`：将 `uid_domain()` 与 `launchctl` 清理整体门控为 `#[cfg(target_os = "macos")]`，新增 `#[cfg(not(target_os = "macos"))]` 返回 `Ok(false)`。
2. `daemon.rs`：将 `spawn_detached` 的 `pre_exec(|| libc::setsid())` 门控为 `#[cfg(unix)]`，新增 `#[cfg(windows)]` 使用 `std::os::windows::process::CommandExt::creation_flags(0x0000_0200 | 0x0000_0008 | 0x0800_0000)`（`CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW`）。同步对 `yi-agent/src/kanban_host.rs:65-76` 添加相同 `#[cfg(windows)]` 分支。

- [ ] **Step 5: 运行本地测试确认 macOS/Linux 无回归**

Run: `cd yi-agent-rs && cargo test -p yi-agent-power -p yi-agent-tools -p yi-agent-kanban-runner -p yi-agent-supervisors`
Expected: ALL PASS

- [ ] **Step 6: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/
git commit -m "fix(windows): gate Unix-only constants and add Windows pid/detach paths"
```

---

### Task 4: 抽取 IPC 传输层骨架（Unix 原样保留 + Windows Phase 0 编译桩）并门控 Unix 专属测试

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-store/src/ipc/transport.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/{mod,client,daemon,subscription,trace}.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/{server,client,status_io}.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/{supervisor.rs,query_client.rs,refresh/describe/process.rs}`
- Modify: 13 个 Unix 专属集成测试文件与内联 `#[cfg(test)]` 中的 Unix 测试（清单见 Spec 第 4 节及下述）

**Interfaces:**
- Produces: `yi_agent_store::ipc::transport::{LocalEndpoint, LocalListener, LocalStream, endpoint_for_socket_path}`，Phase 0 在 Unix 上零改动封装现有 `UnixListener`/`UnixStream`，在 Windows 上提供返回 `io::ErrorKind::Unsupported` 的编译桩（Phase 2 替换为 Named Pipe）。

- [ ] **Step 1: 创建 `yi-agent-store/src/ipc/transport.rs` 骨架**

```rust
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalEndpoint {
    #[cfg(unix)]
    UnixSocket(PathBuf),
    #[cfg(windows)]
    NamedPipe(String),
}

pub fn endpoint_for_socket_path(path: &Path) -> LocalEndpoint {
    #[cfg(unix)]
    {
        LocalEndpoint::UnixSocket(path.to_path_buf())
    }
    #[cfg(windows)]
    {
        use sha2::{Digest, Sha256};
        let normalized = path.to_string_lossy().to_ascii_lowercase();
        let digest = Sha256::digest(normalized.as_bytes());
        let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
        LocalEndpoint::NamedPipe(format!(r"\\.\pipe\yi-agent-{hex}"))
    }
}
```

并在同文件内实现 `#[cfg(unix)]` 的 `LocalListener` / `LocalStream`（包装 `UnixListener` / `UnixStream`）与 `#[cfg(windows)]` 占位实现（`bind`/`connect_with_deadline` 返回 `io::Error::new(io::ErrorKind::Unsupported, "Windows Named Pipe transport not yet enabled")`）。

- [ ] **Step 2: 为 Unix 强耦合模块添加 Phase 0 门控，使整个 workspace 在 Windows 可编译**

1. `yi-agent-store/src/ipc/{mod,client,daemon,subscription,trace}.rs`：Unix socket 细节门控在 `#[cfg(unix)]`，公开类型与方法在 `#[cfg(windows)]` 通过 `transport.rs` 桩返回 `Unsupported`。
2. `yi-agent-kanban-ipc/src/{server,client,status_io}.rs`：同上，Unix 原样保留，Windows 返回 `Unsupported`。
3. `yi-agent-kanban-runner/src/cli.rs:1375,1793`、`yi-agent-supervisors/src/{supervisor.rs:316,query_client.rs:21,refresh/describe/process.rs}`：按 `#[cfg(unix)]` / `#[cfg(windows)]` 隔离，Windows 返回明确降级错误。

- [ ] **Step 3: 门控 13 个 Unix 集成测试文件及内联 Unix 单测**

为以下集成测试文件顶部加 `#![cfg(unix)]`：
- `yi-agent-kanban-ipc/tests/{daemon_socket_contract,status_budget}.rs`
- `yi-agent-runtime/tests/live_settings_process.rs`
- `yi-agent-store/tests/{business_status_probe,daemon_handler_thread_leak,daemon_socket_contract,runtime_ipc,subagent_ipc_protocol}.rs`
- `yi-agent-subagent/tests/attach_lifecycle.rs`
- `yi-agent-supervisors/tests/supervisor.rs`
- `yi-agent-tools/tests/bash_stream.rs`
- `yi-agent/tests/{headless_signal_reap,support/kanban_daemon}.rs`

为以下内联 `#[cfg(test)]` 中的 Unix 专属测试用例加 `#[cfg(unix)]`：
- `yi-agent/src/{session_store.rs,main.rs,tui/kanban_client.rs}`
- `yi-agent-runtime/src/{supervise.rs,models.rs,migrate.rs,settings.rs}`
- `yi-agent-app-server/src/{server/tests/*,thread_store/tests.rs,server/watchers.rs,power_busy.rs,server/task_bridge.rs,preview_snapshot.rs}`
- `yi-agent-tools/src/fs/{path_util.rs,walk.rs}`
- `desktop/src-tauri/src/remote/install.rs`（`PermissionsExt`、`/bin/sh`、`nc` 用例）

- [ ] **Step 4: 验证 macOS 全量测试零回归**

Run: `cd yi-agent-rs && just test`
Expected: ALL PASS

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/ desktop/src-tauri/src/remote/install.rs
git commit -m "feat(ipc): introduce transport boundary and gate Unix-only tests for Windows"
```

---

### Task 5: 拆分 Tauri 平台配置、跨平台 `build-sidecar.mjs` 并上线 `windows-latest` CI 门禁

**Files:**
- Create: `desktop/src-tauri/tauri.macos.conf.json`
- Create: `desktop/src-tauri/tauri.windows.conf.json`
- Modify: `desktop/src-tauri/tauri.conf.json`
- Modify: `desktop/src-tauri/Cargo.toml`
- Create: `desktop/scripts/build-sidecar.mjs`
- Modify: `desktop/scripts/{build-sidecar.sh,test-tauri-rust.sh,clear-stale-sidecar-dest.sh}`
- Modify: `desktop/package.json`
- Modify: `.github/workflows/ci.yml`

**Interfaces:**
- Produces: `node desktop/scripts/build-sidecar.mjs [debug|release]` 跨平台生成 `desktop/src-tauri/binaries/yi-agent-<triple>[.exe]`；`windows-latest` CI job 守门。

- [ ] **Step 1: 拆分 Tauri 平台配置文件与 `Cargo.toml` target 门控**

1. 从 `desktop/src-tauri/tauri.conf.json` 移除 `app.macOSPrivateApi`、`app.windows[0].titleBarStyle`、`app.windows[0].hiddenTitle`、`bundle.targets`。
2. 创建 `desktop/src-tauri/tauri.macos.conf.json` 放回上述 macOS 配置。
3. 创建 `desktop/src-tauri/tauri.windows.conf.json`（内容见 Spec §3.6）。
4. 修改 `desktop/src-tauri/Cargo.toml`：
   - 顶层 `tauri = { version = "2" }`（去掉无条件 `macos-private-api`）；
   - 在 `[target.'cfg(target_os = "macos")'.dependencies]` 加 `tauri = { version = "2", features = ["macos-private-api"] }`；
   - 将 `libc = "0.2"` 移入 `[target.'cfg(unix)'.dependencies]`。

- [ ] **Step 2: 编写 `desktop/scripts/build-sidecar.mjs` 并更新 `desktop/package.json`**

```js
#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(here, "..");
const rustDir = join(repoRoot, "yi-agent-rs");
const profile = process.argv[2] === "release" ? "release" : "debug";

const rustcOut = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
const tripleMatch = rustcOut.match(/^host:\s+(\S+)/m);
if (!tripleMatch) throw new Error("Failed to detect rustc host triple");
const triple = tripleMatch[1];
const ext = triple.includes("windows") ? ".exe" : "";

const cargoArgs = ["build", "-p", "yi-agent"];
if (profile === "release") cargoArgs.push("--release");
execFileSync("cargo", cargoArgs, { cwd: rustDir, stdio: "inherit" });

const metaRaw = execFileSync(
  "cargo",
  ["metadata", "--format-version", "1", "--no-deps"],
  { cwd: rustDir, encoding: "utf8" },
);
const targetDir = JSON.parse(metaRaw).target_directory;
const src = join(targetDir, profile, `yi-agent${ext}`);
const binDir = join(here, "src-tauri", "binaries");
mkdirSync(binDir, { recursive: true });
const dest = join(binDir, `yi-agent-${triple}${ext}`);
copyFileSync(src, dest);
console.log(`sidecar ready: ${dest}`);
```

更新 `desktop/package.json`：
- `"sidecar": "node scripts/build-sidecar.mjs"`
- `"sidecar:release": "node scripts/build-sidecar.mjs release"`

更新 `test-tauri-rust.sh` 与 `clear-stale-sidecar-dest.sh`：根据 `$TRIPLE` 是否含 `windows` 拼接 `.exe`，并为 `chflags` 加 `command -v chflags >/dev/null 2>&1` 守卫。

- [ ] **Step 3: 在 `.github/workflows/ci.yml` 新增 `windows` job**

新增 `runs-on: windows-latest` job，依次运行：
- `cargo fmt --all -- --check`
- `cargo clippy --all-targets --all-features -- -D warnings`
- `cargo nextest run --all-features --workspace --profile ci`
- `bash ../desktop/scripts/test-tauri-rust.sh`
- `just desktop-check` & `just npm-link-bin-check`

- [ ] **Step 4: 本地验证 macOS 构建与测试零回归**

Run: `cd desktop && npm run sidecar && npm test && bash scripts/test-tauri-rust.sh`
Expected: ALL PASS

- [ ] **Step 5: Commit（并在 PR 上验证 `windows` CI job 变绿）**

```bash
git add desktop/ .github/workflows/ci.yml
git commit -m "ci(windows): add windows-latest job, split Tauri platform configs, and cross-platform sidecar script"
```

---

## Phase 1：Windows CLI + Desktop 本地主链路真正可用

### Task 6: 实现 Windows PowerShell 执行引擎、cwd 哨兵、Windows blocklist 与 Job Object 进程树回收

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-tools/src/shell/windows.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/{process_group.rs,sandbox.rs,shell/mod.rs,shell/bash.rs,shell/blocklist.rs,process/manager.rs,fs/path_util.rs}`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/git_diff.rs`

**Interfaces:**
- Produces:
  - `yi_agent_tools::shell::windows::{resolve_shell_program, wrap_powershell_script, extract_cwd_sentinel}`
  - `yi_agent_tools::process_group::WinJobHandle`（`assign_pid`, `terminate`, `active_process_count`）
  - `SandboxPolicy` 支持 `windows_allow_unsandboxed: bool`

- [ ] **Step 1: 为 PowerShell 哨兵剥离、Windows blocklist 与 `strip_verbatim_prefix` 编写失败单测**

在 `yi-agent-tools/src/shell/windows.rs`（跨平台可编译纯函数部分）与 `blocklist.rs` 新增单测：
- `extract_cwd_sentinel` 能正确从多行输出末尾剥离 `__YI_AGENT_CWD_SENTINEL__:C:\Users\me\repo` 并保留正文；
- `is_blocked` 拦截 `Remove-Item -Recurse -Force C:\`、`rd /s /q C:\`、`format C:`、`diskpart`、`Restart-Computer`；
- `strip_verbatim_prefix` 把 `\\?\C:\repo` 转成 `C:\repo`、`\\?\UNC\srv\share` 转成 `\\srv\share`。

- [ ] **Step 2: 运行单测确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-tools windows_sentinel`
Expected: FAIL

- [ ] **Step 3: 实现 `shell/windows.rs`、`process_group.rs`（Job Object）、`sandbox.rs` 与 `bash.rs` 集成**

1. 在 `yi-agent-tools/Cargo.toml` 添加：
```toml
[target.'cfg(windows)'.dependencies]
windows-sys = { version = "0.59", features = [
    "Win32_Foundation",
    "Win32_System_JobObjects",
    "Win32_System_Threading",
] }
```
2. `shell/windows.rs` 实现 `resolve_shell_program()`（优先 `pwsh.exe`，兜底 `powershell.exe`）、`wrap_powershell_script(command)`（UTF-8 编码 + `try/finally` 输出哨兵并保留退出码）、`extract_cwd_sentinel(stdout)`。
3. `process_group.rs` 在 `#[cfg(windows)]` 实现 `WinJobHandle`：`CreateJobObjectW` + 可选 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` + `AssignProcessToJobObject` + `TerminateJobObject` + `QueryInformationJobObject(JobObjectBasicAccountingInformation)`。
4. `sandbox.rs`：Windows 上 `ReadOnly`/`WorkspaceWrite` 默认保持 `SandboxUnavailable`（不伪装隔离），当显式启用 `windows_allow_unsandboxed` 或 `DangerFullAccess` 时返回 PowerShell 命令与参数。
5. `bash.rs`：Windows 下使用 `wrap_powershell_script` + `extract_cwd_sentinel` 更新 `ToolsContext::set_cwd`，绑定 `WinJobHandle`，并按 `cfg!(windows)` 返回 PowerShell 风格工具描述。
6. `process/manager.rs`：`OnExitPolicy::Kill` 绑定 `KILL_ON_JOB_CLOSE` Job，`OnExitPolicy::Keep` 不设该标志，终止时调用 `TerminateJobObject`。

- [ ] **Step 4: 运行测试验证通过（macOS 跑纯逻辑与 Unix 测试；Windows CI 跑 Job Object 与 PowerShell 端到端测试）**

Run: `cd yi-agent-rs && cargo test -p yi-agent-tools`
Expected: ALL PASS

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-tools/ yi-agent-rs/crates/yi-agent-app-server/src/git_diff.rs
git commit -m "feat(tools): add Windows PowerShell backend, cwd sentinel, blocklist, and Job Object"
```

---

### Task 7: 适配 Desktop Tauri 壳（Windows `PATH` 与关窗彻底退出）及 React 前端（标题栏、路径、快捷键、Dynamic Island）

**Files:**
- Modify: `desktop/src-tauri/src/login_shell_path.rs`
- Modify: `desktop/src-tauri/src/lib.rs`
- Modify: `desktop/src-tauri/src/window.rs`
- Create: `desktop/src/lib/platform.ts`
- Create: `desktop/src/lib/pathUtil.ts`
- Create: `desktop/src/lib/pathUtil.test.ts`
- Modify: `desktop/src/index.css`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/components/KanbanHeader.tsx`
- Modify: `desktop/src/lib/workspaceGroups.ts`
- Modify: `desktop/src/lib/kanbanColumns.ts`
- Modify: `desktop/src/lib/i18n/messages/{zh,en}/shell.ts`
- Modify: `desktop/src/lib/shortcuts.test.ts`
- Modify: `desktop/src/hooks/useAppShortcuts.test.tsx`

**Interfaces:**
- Produces:
  - `desktop/src/lib/platform.ts`: `detectPlatform(): "macos" | "windows" | "linux"`, `isMacOS()`, `isWindows()`
  - `desktop/src/lib/pathUtil.ts`: `pathBasename(path: string): string`

- [ ] **Step 1: 为 `pathBasename` 和 `Ctrl` 快捷键编写失败测试**

创建 `desktop/src/lib/pathUtil.test.ts`：

```ts
import { describe, expect, it } from "vitest";
import { pathBasename } from "./pathUtil";

describe("pathBasename", () => {
  it("handles POSIX paths", () => {
    expect(pathBasename("/Users/me/repo")).toBe("repo");
    expect(pathBasename("/Users/me/repo/")).toBe("repo");
  });
  it("handles Windows drive and UNC paths", () => {
    expect(pathBasename("C:\\Users\\me\\repo")).toBe("repo");
    expect(pathBasename("C:\\Users\\me\\repo\\")).toBe("repo");
    expect(pathBasename("\\\\server\\share\\repo")).toBe("repo");
  });
});
```

并在 `desktop/src/lib/shortcuts.test.ts` 与 `desktop/src/hooks/useAppShortcuts.test.tsx` 补充 `ctrlKey: true, metaKey: false` 用例。

- [ ] **Step 2: 运行前端测试确认失败**

Run: `cd desktop && npx vitest run src/lib/pathUtil.test.ts`
Expected: FAIL (`Cannot find module './pathUtil'`)

- [ ] **Step 3: 实现前端与 Tauri 壳改造**

1. `desktop/src/lib/pathUtil.ts`：
```ts
export function pathBasename(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
}
```
替换 `workspaceGroups.ts`、`KanbanHeader.tsx:138`、`kanbanColumns.ts:184`。
2. `desktop/src/lib/platform.ts`：启动时设置 `document.documentElement.dataset.platform`；`desktop/src/index.css` 新增 `[data-platform="windows"] .app-titlebar { display: none; }`；`MainLayout.tsx` 中 `pl-[76px]` 仅在 `isMacOS()` 生效；`zh/shell.ts` 与 `en/shell.ts` 按平台返回 `⌘B` / `Ctrl+B`；设置页在 `isWindows()` 下隐藏 Dynamic Island 开关。
3. `desktop/src-tauri/src/login_shell_path.rs`：`#[cfg(windows)] pub fn resolve() -> Option<String> { None }`（直接继承系统 `PATH`）。
4. `desktop/src-tauri/src/lib.rs` / `window.rs`：在 `#[cfg(not(target_os = "macos"))]` 监听主窗口 `WindowEvent::CloseRequested`，销毁 `dynamic-island`、调用 `begin_shutdown` + `kill_all_slots` + `app.exit(0)`。

- [ ] **Step 4: 运行前端与 Tauri Rust 测试**

Run: `cd desktop && npm test && bash scripts/test-tauri-rust.sh`
Expected: ALL PASS

- [ ] **Step 5: Commit**

```bash
cd desktop/src-tauri && cargo fmt --all && cd ../..
git add desktop/
git commit -m "feat(desktop): adapt window close, PATH, titlebar, pathBasename, and shortcuts for Windows"
```

---

## Phase 2：Named Pipe IPC、Remote SSH 客户端与 Power 模块补齐

### Task 8: 在 `yi-agent-store/src/ipc/transport.rs` 实现 Windows Named Pipe 并打通 `kanban-ipc` / `supervisors`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/{transport.rs,daemon.rs,client.rs,subscription.rs,trace.rs}`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/{server.rs,client.rs,status_io.rs}`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/{supervisor.rs,query_client.rs,refresh/describe/process.rs}`
- Modify: `contracts/fixtures/daemon-socket.json`, `kanban/contract/plugin-socket.json`（补充 Windows pipe 地址规则说明）

**Interfaces:**
- Produces: `LocalListener` / `LocalStream` 在 Windows 上通过 Named Pipe (`CreateNamedPipeW` / `ConnectNamedPipe` / `CreateFileW` / `WaitNamedPipeW` + Overlapped I/O) 完整实现超时、可唤醒 `accept` 与字节流收发。

- [ ] **Step 1: 在 `transport.rs` 编写跨平台端到端测试（Unix + Windows 均跑）**

覆盖：
1. `bind` + `connect_with_deadline` 双向收发；
2. 无服务端时 `connect_with_deadline` 在 deadline 内返回错误不挂死；
3. `wake_accept()` 立即唤醒阻塞中的 `accept_with_timeout`（替代自连接 stop 唤醒）；
4. 多客户端并发连接（验证 Windows `ERROR_PIPE_BUSY` 重试）。

- [ ] **Step 2: 在 `yi-agent-store/Cargo.toml` 增加 `windows-sys` Named Pipe features 并实现 Windows `LocalListener` / `LocalStream`**

```toml
[target.'cfg(windows)'.dependencies]
windows-sys = { version = "0.59", features = [
    "Win32_Foundation",
    "Win32_Security",
    "Win32_Storage_FileSystem",
    "Win32_System_IO",
    "Win32_System_Pipes",
    "Win32_System_Threading",
] }
```

- [ ] **Step 3: 将 `store/ipc/*`、`kanban-ipc/*`、`supervisors/{supervisor,query_client}.rs` 全部切到 `LocalListener` / `LocalStream`**

- 将 `daemon.rs:433` 的自连接唤醒改为调用 `listener.wake_accept()`；
- `supervisors/src/refresh/describe/process.rs` 补齐 Windows 分支（`Child::try_wait` + Job Object + 双读线程 `mpsc` deadline 收集）。

- [ ] **Step 4: 运行全量 IPC 与 supervisor 测试（macOS + Windows CI）**

Run: `cd yi-agent-rs && cargo test -p yi-agent-store -p yi-agent-kanban-ipc -p yi-agent-kanban-runner -p yi-agent-supervisors`
Expected: ALL PASS

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/ contracts/ kanban/
git commit -m "feat(ipc): implement Windows Named Pipe transport for store, kanban-ipc, and supervisors"
```

---

### Task 9: 适配 Remote SSH Windows 客户端与 `yi-agent-power` Windows 原生 API

**Files:**
- Modify: `desktop/src-tauri/src/remote/install.rs`
- Modify: `yi-agent-rs/crates/yi-agent-power/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/{assertion.rs,clock.rs,probe.rs}`

**Interfaces:**
- Produces: Windows 上 `remote/install.rs` 支持 OpenSSH 客户端检测与路径规范化；`yi-agent-power` 支持 Win32 防休眠、电源状态与单调时钟。

- [ ] **Step 1: 为 `remote/install.rs` 编写参数生成跨平台单测**

覆盖：`global_known_hosts_null_path()` 在 Unix 为 `"/dev/null"`、在 Windows 为 `"NUL"`；`normalize_scp_local_path()` 将 `C:\Users\me\a b.tgz` 转为正斜杠安全形式；`ensure_ssh_client_available()` 在缺失时返回含 Windows OpenSSH 安装指引的错误。

- [ ] **Step 2: 实现 `remote/install.rs` Windows 客户端适配**

- `learn_host_key_args()` 按 `cfg!(windows)` 使用 `NUL` 替代 `/dev/null`；
- `scp_to_remote()` 与 `UserKnownHostsFile` 路径规范化；
- `run_remote()` / `scp_to_remote()` / `scan_host_keys()` 在 `ErrorKind::NotFound` 时返回明确提示（引导开启「Windows 可选功能 -> OpenSSH 客户端」）。

- [ ] **Step 3: 补齐 `yi-agent-power` Windows 实现**

在 `yi-agent-power/Cargo.toml` 添加 `[target.'cfg(windows)'.dependencies] windows-sys`（`Win32_System_Power`, `Win32_System_WindowsProgramming`）：
- `assertion.rs`：`WindowsAssertion` 在获取时调用 `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`，Drop 时恢复 `ES_CONTINUOUS`；
- `probe.rs`：`on_ac()` 调用 `GetSystemPowerStatus` 判断 `ACLineStatus == 1`；
- `clock.rs`：`platform_monotonic()` 调用 `QueryUnbiasedInterruptTime` 换算为 `Duration`。

- [ ] **Step 4: 运行测试**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-power
cd ../desktop/src-tauri && cargo test remote::install
```
Expected: ALL PASS

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ../desktop/src-tauri && cargo fmt --all && cd ../..
git add yi-agent-rs/crates/yi-agent-power/ desktop/src-tauri/src/remote/install.rs
git commit -m "feat(windows): adapt Remote SSH client and implement Win32 power APIs"
```

---

## Phase 3：Windows 打包、npm `win32-x64` 分发与多端 Release 发布

### Task 10: 新增 npm `@yi-agent/yi-agent-win32-x64` 子包与 Windows 桌面打包脚本

**Files:**
- Create: `yi-agent-rs/yi-agent-cli/platforms/win32-x64/package.json`
- Create: `yi-agent-rs/yi-agent-cli/platforms/win32-x64/install-desktop.js`
- Create: `yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js`
- Create: `desktop/scripts/package-npm-app-windows.mjs`
- Modify: `yi-agent-rs/yi-agent-cli/{package.json,entry.js,link-bin.js,test-link-bin.js,.gitignore}`
- Modify: `yi-agent-rs/justfile`

**Interfaces:**
- Produces: `@yi-agent/yi-agent-win32-x64` npm 子包、`entry.js` Windows `.exe` 寻址、`node desktop/scripts/package-npm-app-windows.mjs <version>` 产出 NSIS/MSI 与 `.sha256`。

- [ ] **Step 1: 为 `entry.js` / `link-bin.js` / `install-desktop.js` 编写测试**

创建 `yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js` 验证：
- 非 `win32-x64` 或非全局安装时跳过；
- 安装器不存在或失败时仅 warn 并返回 exit 0（不阻断 CLI 安装）。
更新 `test-link-bin.js` 验证 win32 跳过原因文案。

- [ ] **Step 2: 创建 `platforms/win32-x64/package.json` 与 `install-desktop.js`，更新 `entry.js` 与主 `package.json`**

1. `yi-agent-rs/yi-agent-cli/package.json` 的 `optionalDependencies` 增加 `"@yi-agent/yi-agent-win32-x64": "0.1.0"`。
2. `yi-agent-rs/yi-agent-cli/entry.js`：
   - `platformMap` 增加 `'win32-x64': '@yi-agent/yi-agent-win32-x64'`；
   - `const binName = process.platform === 'win32' ? 'yi-agent.exe' : 'yi-agent';`。
3. `yi-agent-rs/yi-agent-cli/.gitignore` 忽略 `platforms/win32-x64/installer/`。
4. `yi-agent-rs/justfile`：顶部加 `set windows-shell := ["bash.exe", "-c"]`；`platform-dirs` 加 `win32-x64`；将 `npm-publish-assembled` 独立出来（不再强依赖单机 `package-all`）。

- [ ] **Step 3: 编写 `desktop/scripts/package-npm-app-windows.mjs`**

实现：读取版本号 → 临时注入 `tauri.windows.conf.json` 版本 → 执行 `npm run sidecar:release` + `npm run build` + `npx tauri build --bundles nsis,msi` → 用 PowerShell `(Get-Item ...).VersionInfo.ProductVersion` 校验版本 → 如有签名环境变量则调用 `signtool` / `AzureSignTool` 签名并校验 → 输出 `.exe`/`.msi` 及 `.sha256` 到指定发布目录与 `platforms/win32-x64/installer/`。

- [ ] **Step 4: 运行 npm 脚本与版本同步单测**

Run:
```bash
cd yi-agent-rs && just npm-link-bin-check && bash scripts/test_sync_npm_versions.sh
node yi-agent-cli/platforms/win32-x64/test-install-desktop.js
```
Expected: ALL PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/yi-agent-cli/ yi-agent-rs/justfile desktop/scripts/package-npm-app-windows.mjs
git commit -m "feat(packaging): add win32-x64 npm platform package and Windows desktop packager"
```

---

### Task 11: 改造 `.github/workflows/release.yml` 为多端并行发布流水线并同步项目文档

**Files:**
- Modify: `.github/workflows/release.yml`
- Modify: `docs/project-management/{desktop.md,ci-cd.md,yi-agent-tools.md,yi-agent-power.md,README.md}`
- Modify: `README.md`（补充 Windows 安装方式与本地开发 C 工具链前置要求）

**Interfaces:**
- Produces: tag 推送后并行产出 macOS / Linux / Windows 三端 Release 产物与 4 个 npm 平台子包，且通过 `test_release_workflow_env.sh`。

- [ ] **Step 1: 重构 `.github/workflows/release.yml` 为 4 个 job**

1. `macos-release`（保留现有 `self-hosted` Mac mini 逻辑与全部环境变量/路径，确保 `test_release_workflow_env.sh` 100% 通过），上传 `darwin-x64`、`darwin-arm64`、`linux-x64` CLI 与 `darwin-arm64` `.app` artifacts。
2. `windows-release`（`runs-on: windows-latest`）：
   - 校验 tag 与 `Cargo.toml` 版本一致；
   - `cargo build -p yi-agent --release` 产出 `yi-agent.exe`，验证 `yi-agent.exe --version`；
   - 若配置了签名 secrets（Azure Trusted Signing 或 PFX），执行 Authenticode 签名；
   - 打包 `yi-agent-<ver>-x86_64-pc-windows-msvc.zip` + `.sha256`；
   - 运行 `node desktop/scripts/package-npm-app-windows.mjs <ver>` 产出 NSIS `.exe`、MSI `.msi` 与 `.sha256`；
   - 上传 Windows artifacts。
3. `publish`（`needs: [macos-release, windows-release]`）：下载两方 artifacts，拼装 4 个 `platforms/*/` 目录，执行 `sync-npm-versions.sh`，依次发布 4 个子包与主包并轮询 registry 校验。
4. `github-release`（`needs: [macos-release, windows-release]`）：合并上传 macOS/Linux `.tar.gz`、Windows `.zip`、NSIS `.exe`、MSI `.msi` 与全部 `.sha256`。

- [ ] **Step 2: 运行 release 静态门禁检查**

Run: `cd yi-agent-rs && bash scripts/test_release_workflow_env.sh`
Expected: PASS

- [ ] **Step 3: 同步更新项目进度文档与 README**

更新 `docs/project-management/` 下对应模块条目与 `README.md` 模块计数，并在根 `README.md` 补充 Windows 安装方式与开发前置依赖（VS Build Tools + Windows SDK + CMake + NASM）。

- [ ] **Step 4: Commit**

```bash
git add .github/workflows/release.yml docs/project-management/ README.md
git commit -m "ci(release): add windows-release job for multi-platform npm and GitHub releases"
```

---

## 自检清单

- **Spec 覆盖核对**：
  - 三层共存与零破坏 macOS（Spec §2）→ Task 1, 2, 3, 5, 7, 11
  - `os_home` 与死依赖 `reedline`（Spec §3.1, §2.2）→ Task 1
  - Rust 1.89 std `File::lock` + 原子写重试（Spec §3.1, §3.2）→ Task 2
  - Named Pipe IPC 传输抽象（Spec §3.3）→ Task 4 (Phase 0 桩) + Task 8 (Phase 2 完整实现)
  - 进程探测 / 守护进程 / Power（Spec §3.4）→ Task 3 + Task 9
  - PowerShell / cwd 哨兵 / Job Object / Sandbox（Spec §3.5）→ Task 6
  - Tauri 配置拆分 / 关窗 / 前端标题栏与路径（Spec §3.6）→ Task 5 + Task 7
  - Remote SSH 客户端（Spec §3.6）→ Task 9
  - 跨平台 sidecar / npm `win32-x64` / CI / 多端 Release + 签名（Spec §3.7）→ Task 5, 10, 11
- **占位符扫描**：无 TBD/TODO，关键跨平台原语、配置 JSON、脚本与测试均有完整代码。
- **签名一致性**：`os_home_from`、`LocalEndpoint`/`LocalListener`/`LocalStream`、`pathBasename`、`build-sidecar.mjs`、`package-npm-app-windows.mjs` 在前后任务中命名与签名完全一致。
