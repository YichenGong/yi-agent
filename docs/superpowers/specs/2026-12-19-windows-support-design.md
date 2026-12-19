# yi-agent Windows 支持与双端共存版本设计文档

**日期**：2026-12-19  
**目标版本形态**：在同一代码库中与 macOS / Linux 同号并列发布 Windows (`x86_64-pc-windows-msvc`) 版本  
**核心原则**：零破坏现有 macOS / Linux 行为、体验与发布链路；按「统一层 / 平台适配层 / 独立配置与分发层」实现多平台一等公民共存。

---

## 1. 背景与目标

### 1.1 问题陈述
当前 `yi-agent`（Rust 后端 workspace、CLI/TUI、Desktop Tauri v2 应用、npm CLI 分发包与 CI/CD 流水线）在源码、构建脚本与发布配置中存在大量未门控的 Unix/macOS 假设：
- **基础运行时**：`yi-agent-paths` 仅读 `HOME` 环境变量，Windows 下 `instance_home()` 返回 `None`；8 处生产代码无条件使用 `libc::flock`。
- **本地 IPC**：`yi-agent-store`、`yi-agent-kanban-ipc`、`yi-agent-kanban-runner`、`yi-agent-supervisors` 强依赖 `UnixListener`/`UnixStream` + `libc::poll`。
- **Tools 与进程树**：`BashTool` 无条件调用 `.process_group(0)` 与 `sh -c`，`SandboxPolicy` 在非 macOS/Linux 上默认 `WorkspaceWrite` fail-closed 返回 `SandboxUnavailable`，`process_group.rs` 非 Unix 实现为 no-op。
- **Desktop 壳与前端**：`remote/config.rs` 使用 `libc::flock`；`login_shell_path.rs` 用 `:` 拼接并调用 `$SHELL -l -c`；关窗策略依赖 macOS Dock Reopen；前端 `.app-titlebar` 与 `pl-[76px]` 假设 macOS 交通灯；路径 `basename()` 仅识别 `/`。
- **构建、分发与 CI**：`tauri.conf.json` 写死 `targets: ["app"]`；`build-sidecar.sh` 不生成 `.exe`；npm 仅分发 `darwin-x64` / `darwin-arm64` / `linux-x64`；CI/Release 均无 `windows-latest` job。

### 1.2 交付目标（新增 Windows v1 版本）
每次打版本 tag 时，除现有 macOS / Linux 产物外，并行产出一套完整的 Windows (`x86_64-pc-windows-msvc`) 版本交付物：
1. **Desktop 安装包（GitHub Release）**
   - `yi-agent_<ver>_x64-setup.exe`（NSIS，`installMode: "currentUser"` 免 UAC，主推）
   - `yi-agent_<ver>_x64_en-US.msi`（MSI，适合企业/静默部署）
   - 配套 `.sha256` 校验文件及 Authenticode 代码签名
2. **CLI 独立包（GitHub Release）**
   - `yi-agent-<ver>-x86_64-pc-windows-msvc.zip`（含已签名的 `yi-agent.exe`）+ `.sha256`
3. **npm 平台子包**
   - 新增 `@yi-agent/yi-agent-win32-x64`，挂入 `yi-agent` 主包 `optionalDependencies`，Windows 用户 `npm i -g yi-agent` 自动拉取并可用（可选在 `postinstall` 静默安装桌面端，失败 exit 0 不阻断 CLI 安装）

### 1.3 首版范围边界（MVP vs v2）

| 类别 | Windows v1（必须交付） | 明确延后至 v2 |
|---|---|---|
| **Desktop 主界面** | 主窗口、会话列表/搜索、流式对话、模型/设置配置、文件拖放、主题切换、原生标题栏、sidecar 自动启停与关窗彻底退出 | 无边框自绘标题栏、系统托盘（`tray-icon`）后台常驻 |
| **Dynamic Island** | Windows 首版默认关闭并隐藏入口 | WebView2 透明无边框置顶与任务栏避让适配 |
| **CLI / TUI** | `yi-agent.exe` 命令行与 ratatui/crossterm TUI | Windows ARM64 (`aarch64-pc-windows-msvc`) |
| **Tools 与沙箱** | 文件读写/搜索/编辑、PowerShell 执行引擎、真实 cwd 持久化、Job Object 进程树回收、Windows blocklist、显式 opt-in unsandboxed 模式与明确风险提示 | Windows 原生强沙箱（AppContainer / WSL 后端） |
| **本地 IPC / Daemon** | `LocalListener`/`LocalStream` 跨平台传输层（Unix 保持 AF_UNIX，Windows 走 Named Pipe），恢复 runtime daemon、subagent 观察流、kanban 本地协作 | Windows Service 托管模式 |
| **Remote SSH** | Windows 作为 SSH 客户端连接 Linux/macOS 远端（含 OpenSSH 可选功能检测与路径规范化） | Windows 作为 Remote SSH 被控远端主机 |
| **CI / Release** | `windows-latest` PR 门禁 + 多 job Release 自动出包、签名、发布 npm 与 GitHub Release | GitLab CI Windows runner（按需另行接入） |

---

## 2. 总体架构：三层共存设计

### 2.1 层级划分
1. **统一层（无平台分支）**：用 Rust 1.89 标准库与平台无关逻辑替代 Unix-only 实现，两套平台共用一份代码。
   - 跨进程文件锁：`std::fs::File::{lock, lock_shared, try_lock, try_lock_shared, unlock}`（已确认在 Rust `1.89.0` 稳定，Unix 走 `flock`，Windows 走 `LockFileEx`，零新增依赖）。
   - Home 目录解析：`HOME` 优先，缺省回退 `USERPROFILE`。
   - 前端通用逻辑：快捷键 `metaKey || ctrlKey`、CSP 同时含 `ipc:` 与 `http://ipc.localhost`、路径 `pathBasename()` 同时识别 `/` 与 `\`。
2. **平台适配层（薄抽象 + `#[cfg(unix)]` / `#[cfg(windows)]`）**：上层业务零感知，macOS 分支保持现有实现不动，Windows 新增原生对应实现。
   - 本地 IPC：`LocalListener` / `LocalStream`（Unix: `AF_UNIX`；Windows: Named Pipe `\\.\pipe\yi-agent-<hash>`）。
   - Shell & 进程树：`ShellBackend` + `ProcessGroup`（Unix: `sh -c` + `setpgid`/`kill(-pgid)`；Windows: `pwsh`/`powershell.exe` + Job Object）。
   - 守护进程脱离与存活探测：`spawn_detached`（Unix: `setsid`；Windows: `CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS`）、`pid_alive`（Unix: `kill(pid, 0)`；Windows: `OpenProcess` + `WaitForSingleObject`）。
   - Power 模块：`Assertion` / `PowerProbe` / `MonotonicClock`（macOS: IOKit；Windows: `SetThreadExecutionState` / `GetSystemPowerStatus` / `QueryUnbiasedInterruptTime`）。
   - Tauri 壳生命周期：`CloseRequested`、`login_shell_path`、菜单与 Dynamic Island 按 `#[cfg(target_os = "...")]` 分流。
3. **独立配置与分发层（按平台独立文件）**：
   - Tauri：`tauri.conf.json`（公共）+ `tauri.macos.conf.json`（macOS 专属）+ `tauri.windows.conf.json`（Windows 专属）。
   - npm：`platforms/{darwin-arm64,darwin-x64,linux-x64,win32-x64}` 并列。
   - CI/CD：`ci.yml` 新增 `windows-latest` job；`release.yml` 拆分为 `macos-release` + `windows-release` + `publish` + `github-release`。

### 2.2 全局约束（不可违反）
- **MSRV**：保持 workspace `rust-version = "1.89"`、`edition = "2024"`，不引入要求更高 MSRV 的依赖。
- **零破坏 macOS**：macOS 的 `sandbox-exec`、`AF_UNIX`、Overlay 标题栏、Dock Reopen、Dynamic Island、`package-npm-app.sh` 与 `test_release_workflow_env.sh` 行为保持 100% 兼容。
- **无虚假安全声明**：Windows Job Object 只负责进程树生命周期回收，不提供文件系统/网络隔离；Windows 下不得把 `WorkspaceWrite` / `ReadOnly` 静默降级为无沙箱，必须保持显式 opt-in unsandboxed 语义并向用户提示。
- **锁文件不变量**：保留「锁文件永不 unlink、自动建父目录、Drop 自动释放」语义，Windows 上 `File::lock` 必须以 `.read(true)` 或 `.write(true)` 打开（禁止仅 append）。
- **依赖最小化**：文件锁直接用 Rust 1.89 std，不新增 `fs4`/`fs2`；Win32 API 统一通过 `[target.'cfg(windows)'.dependencies] windows-sys` 声明，清理 workspace 中未使用的死依赖 `reedline`。

---

## 3. 子系统详细设计

### 3.1 路径解析与原子写（`yi-agent-paths` 及全仓）
- **Home 解析**：
  - `yi-agent-paths/src/lib.rs` 的 `os_home()` 改为按顺序尝试 `HOME` →（仅非空）`USERPROFILE` → `HOMEDRIVE` + `HOMEPATH`。
  - 全仓 15+ 处直接调用 `std::env::var_os("HOME")` 的生产路径（`yi-agent-store/src/paths.rs`、`yi-agent-kanban-ipc/src/daemon_socket.rs`、`yi-agent-kanban-core/src/layout.rs`、`yi-agent-kanban-runner/src/{resident,service,lease}.rs` 等）统一改为调用 `yi_agent_paths::os_home()`。
  - 保证 Tauri 壳侧（`bridge.rs`）与 sidecar 侧解析出的 `instance_home` 在 Windows 上完全一致（均为 `%USERPROFILE%\.yi-agent` 或 `YI_AGENT_HOME` 覆写值）。
- **Windows 路径规范化**：
  - `yi-agent-tools/src/fs/path_util.rs` 新增 `strip_verbatim_prefix(path: &Path) -> PathBuf`（在 Windows 剥离 `\\?\` 与 `\\?\UNC\` 展示前缀），路径越界比较在 Windows 上对盘符字母统一大写后再做 component 比较。
- **Windows 原子 rename 重试**：
  - 抽取小型辅助函数 `replace_file_atomic(tmp: &Path, dst: &Path) -> io::Result<()>`：Unix 直接 `fs::rename`；Windows 在 `PermissionDenied` / `AlreadyExists` 时按退避重试（最多 5 次，累计 <= 150ms），应对索引器/杀软短暂占用。应用于 `settings/store.rs`、`device_store.rs`、`merge_lock.rs`、`remote/config.rs`。

### 3.2 跨进程文件锁统一迁移（Rust 1.89 std）
涉及 8 处生产代码（及 `runtime/settings/store.rs` 缺失的 `not(unix)` 分支）：
1. `yi-agent-store/src/flock.rs`
2. `yi-agent-store/src/ipc/daemon.rs`（`InstanceLock`）
3. `yi-agent-kanban-runner/src/file_lock.rs`
4. `yi-agent-runtime/src/settings/store.rs`（补全跨平台 `WriterGuard`，消除 Windows 静默无锁漏洞）
5. `yi-agent-app-server/src/thread_store/lock.rs`
6. `yi-agent-app-server/src/device_store.rs`
7. `desktop/src-tauri/src/remote/config.rs`

统一迁移规则：
- 阻塞排他锁：`file.lock()`（如遇到 `ErrorKind::Interrupted` 重试）。
- 非阻塞排他锁：`file.try_lock()`，`Err(TryLockError::WouldBlock)` 映射为既有 `Contended` / `Busy` / `Ok(None)`；`Err(TryLockError::Error(e))` 按原错误传播。
- 共享锁：`file.lock_shared()` / `file.try_lock_shared()`。
- 打开选项：统一 `.create(true).read(true).write(true).truncate(false)`，兼容 Windows `LockFileEx` 句柄权限要求。

### 3.3 本地 IPC 传输抽象（`yi-agent-store` / `kanban-ipc` / `supervisors`）
在 `yi-agent-store/src/ipc/transport.rs`（新增模块）中提供跨平台同步/异步兼容传输原语：
- **地址抽象**：
  - `pub enum LocalEndpoint { #[cfg(unix)] UnixSocket(PathBuf), #[cfg(windows)] NamedPipe(String) }`
  - 映射函数 `endpoint_for_socket_path(path: &Path) -> LocalEndpoint`：Unix 直接返回 `UnixSocket(path)`（保留 103 字节 `sun_path` 约束）；Windows 对规范化路径做 SHA-256 取前 32 位 hex 生成 `\\.\pipe\yi-agent-<32hex>`，彻底避开路径长度和非法字符问题。
- **传输原语**：
  - `LocalListener`：`bind(&LocalEndpoint)`、`accept_with_timeout(Duration)`、`wake_accept()`（显式唤醒 stop，彻底取代 `daemon.rs:433` 的"向自己 socket 发伪连接"）。
  - `LocalStream`：`connect_with_deadline(&LocalEndpoint, Instant)`、`set_read_timeout`、`set_write_timeout`、`shutdown_write`、`Read` + `Write`。
- **平台实现**：
  - `#[cfg(unix)]`：封装现有 `UnixListener`/`UnixStream` + `poll(2)` 实现，行为 100% 保持不变。
  - `#[cfg(windows)]`：基于 `windows-sys` Named Pipe（`CreateNamedPipeW` / `ConnectNamedPipe` / `CreateFileW` + `WaitNamedPipeW` + Overlapped I/O 实现超时与可取消 accept），处理 `ERROR_PIPE_BUSY` 在 deadline 内退避重试，并复用同一传输给 `yi-agent-kanban-ipc`（`server.rs`、`client.rs`、`status_io.rs`）和 `yi-agent-supervisors`（`query_client.rs`、`supervisor.rs`）。
- **分阶段策略**：
  - Phase 0 先在 `transport.rs` 提供 `#[cfg(windows)]` 编译桩（返回 `ErrorKind::Unsupported`），立刻解锁 9 个下游 crate 编译与 `windows-latest` CI；
  - Phase 2 将 Windows 桩替换为完整 Named Pipe 实现，并同步更新 `contracts/fixtures/daemon-socket.json` 与 `kanban/contract/plugin-socket.json` 的平台地址规则。

### 3.4 进程探测、守护进程与 Power 模块
- **`yi-agent-kanban-runner/src/merge_lock.rs`**：`pid_alive(pid: u32) -> bool` 在 Windows 上使用 `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)` + `WaitForSingleObject(handle, 0) == WAIT_TIMEOUT` 并 `CloseHandle`。
- **`yi-agent-supervisors/src/daemon.rs` & `yi-agent/src/kanban_host.rs`**：`spawn_detached` 在 Windows 上通过 `std::os::windows::process::CommandExt::creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW)` 实现脱离。
- **`yi-agent-supervisors/src/watchman.rs`**：launchd 清理逻辑整体 `#[cfg(target_os = "macos")]`，非 macOS 返回 `Ok(false)`。
- **`yi-agent-supervisors/src/refresh/describe/process.rs`**：Unix 保持 `waitid(WNOWAIT)` + `kill(-pgid)` + `O_NONBLOCK`；Windows 实现基于 `Child::try_wait()` + Job Object + 双读线程 `mpsc` deadline 收集，保留 15 秒总预算与输出截断上限。
- **`yi-agent-power`**：
  - Phase 0：`probe.rs:85-86` 将 `libc::IFF_UP` / `libc::IFF_RUNNING` 替换为模块本地常量 `0x1` / `0x40`，立即消除 Windows 编译错。
  - Phase 2：补齐 Windows 实现——`assertion.rs` 使用 `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`，`probe.rs` 使用 `GetSystemPowerStatus` 判断 `ACLineStatus == 1`，`clock.rs` 使用 `QueryUnbiasedInterruptTime` 提供不计睡眠时间的单调时钟。

### 3.5 Tools：PowerShell、cwd 持久化、Job Object 与 Sandbox
- **Shell 后端（`yi-agent-tools/src/shell/`）**：
  - `#[cfg(unix)]`：维持 `sh -c`。
  - `#[cfg(windows)]`：优先探测 `pwsh.exe`（PowerShell 7），否则回退系统内置 `powershell.exe`（Windows PowerShell 5.1）。启动参数：
    `-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command <wrapped_script>`。
  - `<wrapped_script>` 统一前缀设置 UTF-8：
    `[Console]::InputEncoding = [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $OutputEncoding = [Console]::OutputEncoding;`
  - 末尾使用唯一哨兵输出真实 cwd 与退出码：
    `try { <user_command> } finally { $yi_rc = if ($null -ne $LASTEXITCODE) { $LASTEXITCODE } elseif ($?) { 0 } else { 1 }; [Console]::Out.WriteLine("__YI_AGENT_CWD_SENTINEL__:" + (Get-Location).Path); exit $yi_rc }`
  - `BashTool` 剥离最后一行哨兵，更新 `ToolsContext::set_cwd`，并按平台返回对应的工具描述（Windows 下提示使用 PowerShell 语法与 `$env:VAR`，不再示范 `mkdir -p foo && touch`）。
- **危险命令拦截（`shell/blocklist.rs`）**：保留全部 POSIX 规则，补充 Windows 规则（拦截 `Remove-Item ... -Recurse -Force C:\`、`rd /s /q C:\`、`format`、`diskpart`、`Stop-Computer`/`Restart-Computer`、`bcdedit` 等）。
- **进程树管理（`process_group.rs` + `process/manager.rs`）**：
  - `#[cfg(unix)]` 保持现有 `process_group(0)` / `kill(-pgid)` 实现。
  - `#[cfg(windows)]` 引入 `WinJobHandle`（封装 `CreateJobObjectW` + `AssignProcessToJobObject` + `TerminateJobObject` + `QueryInformationJobObject`）：
    - `BashTool`（短时命令）启用 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，超时/取消/Drop 时整棵进程树必回收；
    - `ManagedProcess` 的 `OnExitPolicy::Kill` 启用 `KILL_ON_JOB_CLOSE`，`OnExitPolicy::Keep` 不设该标志以避免退出时误杀保活进程；
    - 若宿主本身在不支持 breakaway 的受限 Job 中，自动降级为 `child.kill()` 并记录 warning，不导致命令无法启动。
- **Sandbox 策略（`sandbox.rs` + `git_diff.rs`）**：
  - Windows 上 `ReadOnly` / `WorkspaceWrite` 默认保持 fail-closed（不伪装安全），同时新增显式配置项 `windows_allow_unsandboxed: bool`（或对应 `DangerFullAccess` 模式），启用后允许通过 PowerShell + Job Object 执行，并在 UI/CLI 醒目提示当前无文件/网络隔离。
  - `app-server/src/git_diff.rs` 的结构化 `thread_diff` 直接走 `git` 正常可用；模型自定义只读命令帧在 Windows 未开启显式放行时返回明确可读提示。

### 3.6 Desktop 壳与前端适配
- **Tauri 配置拆分**：
  - `desktop/src-tauri/tauri.conf.json`：移除 macOS 专属字段 `macOSPrivateApi`、`titleBarStyle`、`hiddenTitle` 与 `bundle.targets: ["app"]`。
  - 新增 `desktop/src-tauri/tauri.macos.conf.json`：承载上述 macOS 专属配置，与现有行为完全一致。
  - 新增 `desktop/src-tauri/tauri.windows.conf.json`：
    ```json
    {
      "app": {
        "windows": [
          {
            "label": "main",
            "decorations": true
          }
        ]
      },
      "bundle": {
        "targets": ["nsis", "msi"],
        "windows": {
          "webviewInstallMode": { "type": "downloadBootstrapper" },
          "nsis": {
            "installMode": "currentUser"
          }
        }
      }
    }
    ```
- **Tauri Rust 壳改动**：
  - `desktop/src-tauri/Cargo.toml`：`macos-private-api` 迁入 `[target.'cfg(target_os = "macos")'.dependencies]`，`libc` 迁入 `[target.'cfg(unix)'.dependencies]`。
  - `login_shell_path.rs`：`#[cfg(windows)]` `resolve()` 直接返回 `None`（使用继承 `PATH`），绝不按 `:` 切分。
  - `lib.rs` / `window.rs`：在 `#[cfg(not(target_os = "macos"))]` 下监听主窗口 `WindowEvent::CloseRequested`，立即销毁 `dynamic-island`（如存在）、执行 `begin_shutdown` + `kill_all_slots` + `app.exit(0)`，杜绝残留无界面进程。
  - `remote/install.rs`：Windows 客户端启动 SSH 前检测 `ssh`/`scp`/`ssh-keyscan` 是否可用，缺失时返回含 Windows「可选功能 -> OpenSSH 客户端」安装指引的结构化错误；`GlobalKnownHostsFile` 在 Windows 改用 `NUL`；`UserKnownHostsFile` 与 `scp` 本地路径规范化；Unix-only 单测加 `#[cfg(unix)]`。
- **React 前端改动（最小侵入）**：
  - 在 `desktop/src/lib/platform.ts`（新增）统一识别平台（`isMacOS` / `isWindows`），启动时设置 `document.documentElement.dataset.platform`。
  - CSS 规则：`[data-platform="windows"] .app-titlebar { display: none; }`；`MainLayout.tsx` 中 `pl-[76px]` 仅在 `isMacOS` 时应用。
  - 抽取 `desktop/src/lib/pathUtil.ts` 的 `pathBasename()`（按 `/[\\/]+/` 分割，兼容 `C:\...` 与 UNC `\\server\share\repo`），替换 `workspaceGroups.ts`、`KanbanHeader.tsx`、`kanbanColumns.ts` 中的手写 `/` 分割。
  - `zh/shell.ts` 与 `en/shell.ts` 快捷键文案按平台返回 `⌘B` / `Ctrl+B`；`shortcuts.test.ts` 与 `useAppShortcuts.test.tsx` 补齐 `ctrlKey: true` 测试矩阵。
  - 设置页中的 Dynamic Island 开关在 `isWindows` 下默认隐藏。

### 3.7 构建脚本、npm 分发与 CI/CD
- **Sidecar 构建脚本跨平台化**：
  - 新增 `desktop/scripts/build-sidecar.mjs`（Node 22 原生跨平台，不依赖 bash/awk），调用 `rustc -vV` 解析 host triple，按 triple 是否含 `windows` 自动附加 `.exe`，执行 `cargo build` 并复制到 `desktop/src-tauri/binaries/yi-agent-<triple>[.exe]`。
  - `desktop/package.json` 的 `sidecar` / `sidecar:release` 切换为 `node scripts/build-sidecar.mjs [release]`；保留 `build-sidecar.sh` 作为兼容包装器（转发给 `.mjs`）。
  - `desktop/scripts/test-tauri-rust.sh` 与 `clear-stale-sidecar-dest.sh` 增加 Windows `.exe` 命名兼容与 `command -v chflags` 守卫。
- **npm `win32-x64` 子包**：
  - 新建 `yi-agent-rs/yi-agent-cli/platforms/win32-x64/package.json`（`os: ["win32"]`, `cpu: ["x64"]`）及可选 `install-desktop.js`（仅 `npm_config_global === 'true'` 时静默执行 NSIS `/S`，任何异常 `console.warn` 并 `exit 0`）。
  - `yi-agent-rs/yi-agent-cli/package.json` 的 `optionalDependencies` 增加 `"@yi-agent/yi-agent-win32-x64"`。
  - `yi-agent-rs/yi-agent-cli/entry.js` 增加 `'win32-x64'` 映射与 `process.platform === 'win32' ? 'yi-agent.exe' : 'yi-agent'`。
  - `yi-agent-rs/yi-agent-cli/link-bin.js` 与 `test-link-bin.js` 更新 Windows 跳过原因文案（npm 在 Windows 原生生成 `.cmd`/`.ps1` shim）。
  - `yi-agent-rs/justfile`：`platform-dirs` 加 `win32-x64`，`set windows-shell := ["bash.exe", "-c"]`，拆解 `npm-publish` 与 `package-all` 的强耦合，使其支持多 runner 产物汇总发布。
- **CI 门禁（`.github/workflows/ci.yml`）**：
  - 新增 `windows` job（`runs-on: windows-latest`），安装 Rust stable、Node 22、Python 3.12、nextest、just，执行：
    1. `cargo fmt --all -- --check`
    2. `cargo clippy --all-targets --all-features -- -D warnings`
    3. `cargo nextest run --all-features --workspace --profile ci`
    4. `bash ../desktop/scripts/test-tauri-rust.sh`
    5. `just desktop-check` & `just npm-link-bin-check`
- **多端 Release（`.github/workflows/release.yml`）**：
  - 拆分为 4 个 job：
    1. `macos-release`（现有 `self-hosted` Mac mini）：产出 `darwin-x64` / `darwin-arm64` / `linux-x64` CLI 与 macOS `.app`，保留现有 `test_release_workflow_env.sh` 全部约束，上传 artifacts。
    2. `windows-release`（`runs-on: windows-latest`）：编 `yi-agent.exe` → Authenticode 签名 → 打 `.zip` + `.sha256`；前端 `npm run build` + `tauri build --bundles nsis,msi`（配置 `AzureSignTool` / `signtool`）→ 校验版本与签名 → 上传 artifacts。
    3. `publish`（`needs: [macos-release, windows-release]`）：下载两端产物，填充 4 个 `platforms/*/` 目录，运行 `sync-npm-versions.sh`，依次发布 4 个平台子包与主包并轮询 registry 确认。
    4. `github-release`（`needs: [macos-release, windows-release]`）：上传 macOS/Linux `.tar.gz`、Windows `.zip`、NSIS `.exe`、MSI `.msi` 及全部 `.sha256`。

---

## 4. 测试与验证策略

1. **三端自动化门禁**：`ubuntu-latest` + `macos-15` + `windows-latest` 全部通过 `clippy` + `nextest` + 前端 vitest + Tauri Rust tests。
2. **测试分层原则**：
   - 依赖 Unix 语义的 13 个集成测试与内联测试标记 `#[cfg(unix)]`，继续在 macOS/Linux 全量运行；
   - 新增跨平台测试覆盖：`os_home` 回退、std `File::lock` 并发/共享锁、`pathBasename` Windows/UNC 路径、`shortcuts` Ctrl 组合键、Named Pipe 收发与超时、Job Object 杀进程树、PowerShell UTF-8 与 cwd 哨兵。
3. **Windows 真机验收清单**：
   - `tauri dev` 与 NSIS/MSI 安装包安装启动、升级、卸载；
   - 本地会话对话、中文输出、PowerShell 命令执行、超时取消无残留进程；
   - 关闭主窗口后 `yi-agent.exe` 与全部子进程退出；
   - Remote SSH 连接 Linux/macOS 主机（含 `learn_host_key`、`scp` 上传 `C:\` 文件）；
   - 资源管理器拖入含空格/中文路径的多文件；
   - `npm i -g yi-agent` 后 `yi-agent --version` 正常运行且无 SmartScreen 拦截。

---

## 5. 风险与缓解

| 风险 | 影响 | 缓解措施 |
|---|---|---|
| Named Pipe 超时与 `daemon_accept_wait` 唤醒语义漂移 | daemon 挂死或 stop 卡住 | 单独抽 `transport.rs` 编写超时、高并发、取消 stop 压测；Phase 0 先用 stub 解锁编译与 CI，Phase 2 独立交付 Named Pipe |
| 宿主 Job Object 不允许 breakaway | 受限 CI/沙箱下 `AssignProcessToJobObject` 失败 | 启动时检测错误码并优雅降级到 `child.kill()` + 告警日志 |
| Windows 杀软/索引器导致 `fs::rename` 瞬时 `PermissionDenied` | 设置/设备配置保存偶发失败 | 统一 `replace_file_atomic` 有限退避重试 |
| 未签名 `.exe`/安装包触发 SmartScreen 拦截 | 用户无法直接安装运行 | Phase 3 接入 Azure Trusted Signing（或 OV/EV 证书 + `signtool`），对 CLI `.exe` 与 NSIS/MSI 同时签名 |
| Windows 本地开发缺少 C 工具链（`rusqlite`/`ring`/`aws-lc-sys`） | 开发者首次 `cargo build` 失败 | 在 `README.md` / 开发文档明确列出 VS Build Tools + Windows SDK + CMake + NASM 前置清单 |
