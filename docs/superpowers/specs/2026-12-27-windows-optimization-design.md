# Windows 平台全面优化与缺陷修复设计 Spec

> **日期**: 2026-12-27
> **基线**: `docs/superpowers/specs/2026-12-19-windows-support-design.md`
> **范围**: 全仓 Windows 版本的 P0 阻塞缺陷、P1 核心体验/稳定性/安全优化及高价值 P2 工程收敛。
> **原则**: 保持 macOS / Linux 零破坏；保持 Rust workspace `edition = "2024"`, `rust-version = "1.89"`；所有跨平台共享原语单一真源（DRY）；不依赖 Windows 专属破坏性重写，全部改动在 macOS/Linux 可编译验证并配 `#[cfg(windows)]` 单测，由 Windows CI 跑通。

---

## 1. 背景与问题总览

Windows v1（2026-12-19 设计）已打通了基础编译、Named Pipe 传输、PowerShell + Job Object、Tauri NSIS/MSI 打包与 GitHub Actions Windows CI。但经过全仓 4 个领域的深度审计（核心工具与 TUI、IPC/存储/Daemon/Power/App Server、Desktop Tauri 前后端、打包分发与 CI/CD），发现当前 Windows 版本存在 **5 类 P0 阻塞缺陷**、**20+ 项 P1 体验/稳定性/安全缺口** 及若干高价值 P2 工程隐患：

| 严重级别 | 核心问题摘要 |
|---|---|
| **P0-1** | Windows 默认 `SandboxMode::WorkspaceWrite` 且 `windows_allow_unsandboxed = false`，全仓生产装配未接入 opt-in，导致 `bash` 与 `process_start` 开箱即报 `SandboxUnavailable` |
| **P0-2** | `crossterm 0.28.1` 在 Windows 同时产生 `KeyEventKind::Press` 与 `KeyEventKind::Release`，TUI 未过滤导致普通按键双触发、单次 `Ctrl+C` 立刻二次命中退出整个 TUI |
| **P0-3** | 全仓 15+ 处子进程启动（`bash`、`process_start`、MCP、git、describe、supervisor 插件、Desktop Remote SSH）未设 `CREATE_NO_WINDOW (0x0800_0000)`，GUI 模式下频繁闪黑窗 |
| **P0-4** | `yi-agent-store` 订阅 producer 每 10ms 重新打开 SQLite 并执行 `PRAGMA + migrate()`，且无 `busy_timeout`，在 Windows 文件占用/杀软扫描下极易 `SQLITE_BUSY` 断流 |
| **P0-5** | Desktop 自动更新端到端不可用（`tauri.conf.json` `pubkey` 为空串导致验签必败），且 Windows 更新退出时直接 `std::process::exit(0)` 跳过 sidecar/ssh 清理，遗留孤儿进程 |
| **P1** | MCP `npx.cmd` 无法启动与路径校验盲区；Job Object spawn-after-assign 竞态与 supervisor 无 Job；CRLF/BOM/编码不一致；路径大小写与 `\\?\` 前缀不统一；`yi-agent-paths` Git Bash `HOME` 优先；Named Pipe 无显式 DACL / 单 pending 实例 / `wake_accept` 永久锁存 / `try_clone` & `shutdown` 半关闭语义；`answers()` 无 deadline 与 kanban 查询单连接阻塞；`runtime.lock` 退出删除；Windows 控制台无 `SetConsoleCtrlHandler`；Power 网络探测恒 `Unknown` 导致插电永久保活 & `ACLineStatus=255` 误判；25+ 处 `std::fs::rename` 无 Windows 退避；`preferences.json` / `pairing.json` 缺跨进程锁；Desktop 灵动岛未门禁 / 缺单实例 / 标题栏不随主题 / WebView2 快捷键右键未禁 / 无资源管理器打开 / MSI-NSIS 安装范围不一致；Windows CI 缺 `test-install-desktop.js` 与部分测试硬编码 `kill -9` |

---

## 2. 全局约束与非目标

### 2.1 全局约束
1. **macOS / Linux 零行为退化**：所有 Windows 修复通过 `#[cfg(windows)]`、平台特征检测或严格等价的跨平台抽象实现，不得破坏现有 Unix 测试与行为。
2. **Rust 工具链**：保持 `yi-agent-rs/Cargo.toml` 中 `rust-version = "1.89"`、`edition = "2024"`；如新增 crate 依赖，其 MSRV 不得超过 1.89。
3. **单一真源**：
   - 子进程无黑窗配置（`CREATE_NO_WINDOW`）统一由共享 helper 提供，禁止各处散写 magic number `0x0800_0000`。
   - Windows 原子文件替换退避重试（`replace_file_atomic`）统一收口到共享 helper（`yi-agent-paths` 或底层工具 crate，所有持久化写盘复用）。
4. **可验证性**：每项改动都必须带跨平台纯函数测试或 `#[cfg(windows)]` 单元测试；macOS 本地运行 `cargo fmt --all` + `just ci` + `just desktop-check` + `just npm-link-bin-check` 全绿；Windows 专属分支由 `.github/workflows/ci.yml` 的 `windows` job 实跑验证。

### 2.2 非目标（显式延后）
- **Windows AppContainer / 受限令牌强隔离沙箱后端**：工程复杂度极高，列为后续独立项目；本期采用「清晰策略 + 显式提示 + 强化 blocklist + 准确 UI 状态」解决开箱不可用与用户知情权。
- **Windows ARM64 (`aarch64-pc-windows-msvc`) 构建与分发**：当前 GitHub Release 与 npm 包仅覆盖 `win32-x64`，ARM64 需单独 CI runner 与签名链，延后。
- **Windows 11 Mica/Acrylic 原生材质与系统托盘常驻**：属大型视觉与生命周期交互改动，延后。
- **Windows 原生 Win32 菜单栏与全局系统托盘**：延后。
- **Authenticode 签名证书采购与 Azure Trusted Signing 运维配置**：仓库脚本已就绪，密钥由发版环境秘密注入；本期仅修复 `tauri.conf.json` 的 minisign pubkey 机制与验证门禁。

---

## 3. 分模块详细设计

### 模块 A：跨平台底层共享原语（`yi-agent-paths`）

`yi-agent-paths` 处于 workspace 依赖图最底层（零重依赖，被 `store` / `tools` / `runtime` / `app-server` / `kanban-*` / `mcp` / `flags` / `supervisors` / `yi-agent` 共同依赖），适合作为 Windows 基础原语的唯一真源。

#### A.1 `os_home()` 在 Git Bash / MSYS2 下的 Windows 路径修正
- **现状**：`yi-agent-paths/src/lib.rs:28-59` 优先读取 `HOME`，再 `USERPROFILE`。在 Git Bash/MSYS2 下 `HOME=/c/Users/alice`，导致 `PathBuf::from("/c/Users/alice")` 被 Windows 当成当前盘根下的相对根路径。
- **设计**：
  - 在 `os_home_from_for_platform(is_windows: bool, home, userprofile, homedrive, homepath)` 中：
    - 当 `is_windows == true` 时：
      1. 若 `HOME` 非空且是有效 Windows 绝对路径（盘符根如 `C:\...` / `C:/...` 或 UNC `\\server\share`），则优先使用 `HOME`（尊重用户显式覆盖）。
      2. 否则跳过 POSIX 风格 `HOME`（如 `/c/Users/...`、`/home/...`），优先回退 `USERPROFILE`，再回退 `HOMEDRIVE + HOMEPATH`。
      3. 若三者皆空才兜底使用 `HOME`。
    - 当 `is_windows == false` 时，保持原顺序（`HOME` -> `USERPROFILE` -> `HOMEDRIVE+HOMEPATH`）。
  - `os_home()` 传入 `cfg!(windows)`。

#### A.2 统一原子文件替换 `replace_file_atomic(tmp: &Path, dst: &Path) -> io::Result<()>`
- **现状**：仅 `merge_lock.rs`、`device_store.rs`、`runtime/settings/store.rs`、`desktop/remote/config.rs` 实现了 Windows `PermissionDenied`/`AlreadyExists` 退避重试，其余 25+ 处持久化写盘直接 `std::fs::rename`，在 Windows 杀软/索引器瞬时占用时失败并遗留 `.tmp`。
- **设计**：
  - 在 `yi-agent-paths` 新增 `pub mod fs_atomic` 导出 `replace_file_atomic(tmp: &Path, dst: &Path) -> io::Result<()>`：
    - 非 Windows：直接 `std::fs::rename(tmp, dst)`，失败时尽力清理 `tmp`。
    - Windows：最多重试 8 次（退避序列 `[10, 20, 30, 50, 80, 120, 200, 300]` ms，合计最长 ~810ms），对 `ErrorKind::PermissionDenied | ErrorKind::AlreadyExists`（及 win32 sharing violation raw os error 32 / 5）重试；重试耗尽后尽力删除 `tmp` 再返回原始错误。
  - `desktop/src-tauri`（独立 workspace）在 `src/fs_atomic.rs` 维护同算法 helper，供 `bridge.rs` 与 `remote/config.rs` 共用。
  - 将仓库中所有 25+ 处持久化 `std::fs::rename` 统一替换为 `replace_file_atomic`（详见 Plan 任务清单）。

#### A.3 统一子进程无黑窗辅助 `configure_no_window`
- **设计**：
  - 在 `yi-agent-paths` 新增 `pub mod process_util`（仅依赖 `std`）：
    - `pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;`
    - `pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;`
    - `pub fn configure_no_window(cmd: &mut std::process::Command)`：`#[cfg(windows)]` 调用 `CommandExt::creation_flags(CREATE_NO_WINDOW)`；非 Windows 为 no-op。
    - `pub fn configure_no_window_with_flags(cmd: &mut std::process::Command, extra_flags: u32)`：`#[cfg(windows)]` 设置 `CREATE_NO_WINDOW | extra_flags`。
  - 在 `yi-agent-tools/src/process_group.rs` 补充 `pub fn configure_tokio_no_window(cmd: &mut tokio::process::Command)`，复用 `yi_agent_paths::process_util::CREATE_NO_WINDOW`。
  - 覆盖全仓所有后台/非交互子进程 spawn 点：
    - `yi-agent-tools`: `shell/bash.rs`、`process/manager.rs`、`worktree.rs`
    - `yi-agent-mcp`: `manager.rs`
    - `yi-agent-app-server`: `git_diff.rs`、`worktree_reclaim.rs`
    - `yi-agent-supervisors`: `refresh/describe/process_windows.rs`、`supervisor.rs`
    - `yi-agent-kanban-runner`: `merge.rs`、`worktree.rs`
    - `yi-agent-store`: `runtime/mod.rs`
    - `yi-agent`: `tui/kanban_client.rs`、`main.rs`（`daemon start`）、`web/mod.rs`
    - `desktop/src-tauri`: `remote/install.rs`（本地同款 helper）

---

### 模块 B：核心工具、Shell、进程管理、FS、MCP 与 Skills

#### B.1 Windows 默认沙箱可用性（解决 P0-1）
- **现状**：`SandboxMode::default()` 为 `WorkspaceWrite`，`windows_allow_unsandboxed` 默认 `false`，生产装配从未调用 `with_windows_allow_unsandboxed(true)`，导致 Windows 非 YOLO 默认启动后 `bash` 和 `process_start` 100% 失败。
- **设计**：
  1. 在 `yi-agent-tools/src/sandbox.rs` 新增查询方法：
     - `pub fn is_effectively_sandboxed(&self) -> bool`：在 Windows 上始终返回 `false`（当前无 OS 级文件/网络沙箱后端）；在 Unix 上当 `effective() != SandboxMode::DangerFullAccess` 时返回 `true`。
     - `pub fn windows_unsandboxed_notice(&self) -> Option<&'static str>`：Windows 下运行在 `ReadOnly | WorkspaceWrite` 且 `windows_allow_unsandboxed == true` 时返回清晰提示文案，供 TUI/Desktop 启动状态与模型上下文展示。
  2. 在 `yi-agent-runtime/src/config.rs` 与生产装配点（`yi-agent-runtime/src/bootstrap.rs`、`yi-agent-app-server/src/server/assembly.rs`、`yi-agent/src/main.rs`）：
     - Windows 平台默认启用 `with_windows_allow_unsandboxed(true)`（可通过配置项 `windows_strict_sandbox = true` 显式切回 fail-closed 严格模式，默认 `false`）。
     - `ReadOnly` 模式在 Windows 上仍保持只读语义约束（不开放 `WriteTool`/`EditTool`，`git_diff` custom view command 仍显式返回平台不支持，不静默放开）。
     - 放宽 `sandbox_promotable` 在 Windows unsandboxed 模式下的 YOLO 切换逻辑，允许运行期正常切换。
  3. 扩充 `yi-agent-tools/src/shell/blocklist.rs` 的 `windows_block_reason`：
     - 新增拦截模式：递归删除 `$env:USERPROFILE` / `%USERPROFILE%` / `C:\Users`、`vssadmin delete shadows`、`reg delete HKLM\...` / `HKCU\...`、`takeown /f C:\`、`icacls ... /grant Everyone:F`、`taskkill /F /IM`（系统关键进程如 `csrss`/`lsass`/`wininit`/`explorer`）、PowerShell `-EncodedCommand` / `-Enc` / `-e ` 混淆载荷与 `iex`/`Invoke-Expression` 下载执行链（`irm ... | iex`、`iwr ... | iex`）。
     - 在工具描述（`yi-agent-tools/src/process/tools.rs`、`bash.rs`）中按 `#[cfg(windows)]` 注明使用 PowerShell 语法，并明确 blocklist 是防误操作护栏而非强隔离边界。

#### B.2 Job Object 进程树回收加固（解决 P1-2 & 领域 2 P1-9）
- **现状**：`bash.rs`、`process/manager.rs`、`process_windows.rs` 均在 `spawn()` 之后再 `AssignProcessToJobObject`，存在孙进程逃逸竞态，且失败后静默退化；`supervisor.rs` 启动插件完全未分配 Job Object。
- **设计**：
  1. 在 `yi-agent-tools/src/process_group.rs` 为 `WinJobHandle` 补充兜底终止方法 `pub fn terminate_process_tree_fallback(pid: u32)`：当 `assign_child` 失败时，终止阶段调用 `taskkill /T /F /PID <pid>`（带 `CREATE_NO_WINDOW`）作为进程树清理兜底，不再只杀直接子进程。
  2. 为 `ProcessManager::start` 在 `spawn` 与记录进状态表之间增加 RAII `SpawnCleanupGuard`，防止异步取消导致直接子进程泄漏。
  3. 修复 `ProcessManager::local_group_drained`：区分 `active_process_count()` 的 `Ok(0)` 与 `Err(_)`，查询失败时不直接视为已排空，回退检查子进程退出状态。
  4. 在 `yi-agent-supervisors/src/supervisor.rs` 为 Windows 托管插件进程挂载 `WinJobHandle`（或复用 `process_windows.rs` 的 `KILL_ON_JOB_CLOSE` Job 封装），stop/drop 时终止整棵插件进程树。

#### B.3 路径大小写、`\\?\` 前缀、CRLF/编码、Glob 与 Git 统一
1. **统一 Windows 路径规范化（`yi-agent-tools/src/fs/path_util.rs` & `context.rs`）**：
   - 新增 `pub fn display_path(path: &Path) -> String`：Windows 下统一剥离 `\\?\` 与 `\\?\UNC\` verbatim 前缀；`ProcessManager::resolve_cwd` / `ManagedProcessSnapshot`、`Glob`、`Grep`、`process_popup.rs` 统一走 `display_path`。
   - 新增 `pub fn normalize_key_for_compare(path: &Path) -> PathBuf`：Windows 下剥 verbatim、`/` 转 `\`、整条路径做大小写折叠（lowercase）；`canonicalize_roots` 去重、`contained_in_any`、`lexical_contained_in_any`、`relative_to_roots` 全部基于此比较，消除 `C:\Repo` vs `c:\repo` 误判。
   - `ProcessManager::resolve_cwd` 改为校验 roots containment（复用 `resolve_and_check_roots`），防止指定工作区外 cwd。
2. **CRLF、BOM 与编码一致性**：
   - `yi-agent-tools/src/fs/edit.rs`：读取原文件时检测主导行尾（`\r\n` vs `\n`）；将文件内容与 `old_string`/`new_string` 归一为 `\n` 执行匹配与唯一性检查；替换完成后按原文件主导行尾还原行尾，经临时文件 + `replace_file_atomic` 原子写回。
   - `yi-agent-tools/src/fs/write.rs`：同样改为同目录临时文件 + `replace_file_atomic` 原子写。
   - `yi-agent-tools/src/fs/grep.rs`：读取文件时若非有效 UTF-8，在返回结果中统计并提示 `skipped_non_utf8` 数量，不再静默丢弃；识别 UTF-16LE/BE BOM（`FF FE` / `FE FF`）并解码搜索。
   - `yi-agent-skills/src/loader.rs`：`split_frontmatter` 先剥离 UTF-8 BOM（`\u{FEFF}`）并将 `\r\n` 归一为 `\n` 再解析 frontmatter。
   - `yi-agent-tools/src/shell/bash.rs`：流式 `OutputDelta` 维护按流的 UTF-8 未完整字节尾缓冲（streaming decoder），`append_with_truncation` 截断位置前移到下一个合法 UTF-8 char boundary，消除中文跨 4KB chunk 的 `U+FFFD`。
3. **Glob 安全性与大小写（`yi-agent-tools/src/fs/glob.rs` & `walk.rs`）**：
   - `MATCH` 的 `case_sensitive` 设为 `!cfg!(windows)`。
   - `MATCH_TARGETS` 关闭 `follow_links(false)`（与 `FILES` 一致，防止 Windows junction 逃逸与死循环），并对命中结果做 containment 检查与 `display_path` 展示。
4. **MCP `.cmd` shim 启动与路径校验（`yi-agent-mcp`）**：
   - `yi-agent-mcp/Cargo.toml` 为 `rmcp` 启用 `which-command`（或本地实现 `resolve_windows_command` 按 `PATH + PATHEXT` 解析 `.exe/.cmd/.bat`）。
   - 对解析结果为 `.cmd` / `.bat` 的 stdio server，在 Windows 下通过 `cmd.exe /D /S /C` 启动并安全转义参数，同时附加 `CREATE_NO_WINDOW`。
   - `yi-agent-mcp/src/reload_tool.rs` 的 `check_command` 改为按 `cmd.contains('/') || cmd.contains('\\') || is_windows_drive_prefixed(cmd)` 识别路径形态，强制绝对路径且存在。
   - `yi-agent-mcp/src/config.rs` 新增可选 `cwd: Option<PathBuf>`，默认继承项目工作目录。
5. **统一 Git 子进程配置**：
   - 提供共享 `configure_git_command(cmd: &mut Command)`：设置 `stdin(Stdio::null())`、`env("GIT_TERMINAL_PROMPT", "0")`、`env("GIT_PAGER", "cat")` 与 `configure_no_window(cmd)`，覆盖 `worktree.rs`、`git_diff.rs`、`worktree_reclaim.rs`、`kanban_client.rs`、`kanban-runner/{merge.rs,worktree.rs}`。
6. **`web --open` 与 `daemon start` 修复**：
   - `yi-agent/src/web/mod.rs`：验证 URL 仅含合法 `http://`/`https://` 且剥除控制/元字符，Windows 下改为 `rundll32 url.dll,FileProtocolHandler <url>`（直接传参，不经过 `cmd.exe` 解析 `&` 等元字符）并加 `CREATE_NO_WINDOW`。
   - `yi-agent/src/main.rs:840-846`：`daemon start` 复用 `CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`。

---

### 模块 C：TUI Windows 兼容性修复（`yi-agent/src/tui`）

#### C.1 过滤 `KeyEventKind::Release`（解决 P0-2）
- 在 `yi-agent/src/tui/app/mod.rs:1547` 的主事件循环中：
  ```rust
  Some(Event::Key(key)) => {
      if key.kind == KeyEventKind::Release {
          continue;
      }
      ...
  ```
- 同时在 `decide_exit_key` 与 `handle_key_intercepts` / `handle_key` 做防御性检查：若 `key.kind == KeyEventKind::Release`，直接返回 `PassThrough` / 未消费。
- 补充单元测试：模拟 Windows `Ctrl+C` 的 `Press` -> `Release` 序列，断言第一次 `Press` 返回 `ArmConfirm`、`Release` 返回 `PassThrough` 且不清除 `pending_quit`、第二次 `Press` 才返回 `Quit`。

#### C.2 TUI 标题、通知与主题探测兼容性
- **标题 (`yi-agent/src/tui/title.rs`)**：Windows 上用 `crossterm::terminal::SetTitle`（内部支持 WinAPI `SetConsoleTitleW` fallback），移除硬编码 `is_ansi_code_supported() -> true` 且 `execute_winapi()` 报错的脆弱包装。
- **通知 (`yi-agent/src/tui/notify/{mod.rs,osc9.rs,bel.rs}`)**:
  - `osc9.rs` / `bel.rs` 的 `is_ansi_code_supported()` 委派 `crossterm::ansi_support::supports_ansi()`，不再硬编码 `true`；`execute_winapi` 返回 `Ok(())`（安全降级而非报错）。
  - Windows Terminal（检测 `WT_SESSION` 环境变量）保留 BEL 并确保不输出乱码。
- **主题探测 (`yi-agent/src/tui/theme.rs`)**：保持 `YI_AGENT_THEME` 优先；在 Windows 上补充基于 `COLORFGBG` 环境变量及 Windows 注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`（`#[cfg(windows)]` 通过 `winreg` 或直接 Win32 `RegGetValueW` 无额外依赖）检测系统浅/深色主题，不再恒定回落 `Dark`。

---

### 模块 D：IPC、SQLite 存储、Daemon、Supervisor 与 Kanban

#### D.1 SQLite 连接复用与 `busy_timeout`（解决 P0-4）
- **设计**：
  1. `yi-agent-store/src/repository/mod.rs`：
     - `RuntimeRepository::open` 立即设置 `PRAGMA busy_timeout = 5000;` 与 `PRAGMA synchronous = NORMAL;`。
     - 拆分 `RuntimeRepository::open_existing(path)`（仅打开连接 + 设置 `busy_timeout`/`foreign_keys`，**不重复执行** `journal_mode=WAL` 与 `migrate()`），`open()` 仍保留完整迁移语义用于启动阶段。
  2. `yi-agent-store/src/ipc/subscription.rs` 与 `trace.rs`：
     - producer 线程启动时打开**一次** `RuntimeRepository::open_existing(&database_path)` 并在循环内复用，不再每 10ms 重开重迁。
     - 遇到瞬时 `SQLITE_BUSY` 时退避重试而不直接终止订阅。
  3. `yi-agent-store/src/ipc/daemon.rs`：`preview_cancel` / `confirm_cancel` 复用 `RequestContext` 已有数据库连接，不再每次另开。

#### D.2 Named Pipe 安全、并发与半关闭语义修复（`yi-agent-store/src/ipc/transport.rs` & `daemon.rs`）
1. **显式 DACL/SDDL 安全描述符（解决 P1-1）**：
   - Windows `create_pipe_instance` 使用 `ConvertStringSecurityDescriptorToSecurityDescriptorW` 构造当前用户 + SYSTEM 专属 DACL（`D:(A;;GA;;;OW)(A;;GA;;;SY)` 或查询当前进程 Token SID 拼装 `D:(A;;GA;;;<USER_SID>)(A;;GA;;;SY)`），传入 `SECURITY_ATTRIBUTES`，不再传 `null()`。
   - 失败时显式报错（fail-closed），不在宽松默认 ACL 下裸奔。
2. **多 Pending 实例与 Daemon 并发上限（解决 P1-2）**：
   - `WindowsListener` 维护待接听池（如 `PENDING_PIPE_POOL_SIZE = 4`），任一实例连入后立即补充新实例，消除并发连接时的 `ERROR_PIPE_BUSY` 拥堵。
   - `daemon.rs` 增加活跃客户端连接上限（如 `MAX_CONCURRENT_CLIENTS = 64`）与有序回收，防止线程无界增长。
   - `transport.rs` `connect` 遇到 busy 重试时记录重试次数与阶段诊断信息，默认 `deadline: None` 上限从 5s 降为 2s（保留显式 deadline 覆盖）。
3. **`wake_accept` 重置语义（解决 P1-3）**：
   - `WindowsListener::accept_with_timeout` 在被 `wake_accept` 唤醒后复位 `woken` 标志与 `ResetEvent`，使 listener 支持“唤醒后继续 accept”，与 Unix 行为一致；stop 路径由外层 `stop` 原子标志控制退出循环。
4. **`try_clone` 与 `shutdown` 语义修复（解决 P1-4）**：
   - Windows `WindowsStream::try_clone()` 使用 `DuplicateHandle` 复制独立内核句柄（而非共享同一 HANDLE），避免一端 close 误伤另一端。
   - 在 `subscription.rs` 与 `kanban-ipc/src/server.rs` 审查所有写端收尾路径：写完最后一帧后显式 `flush()` + `shutdown(Shutdown::Both)` 或 drop，不依赖 Windows no-op 的 `Shutdown::Write` 来触发 EOF。
5. **`runtime.lock` 不删除不变量（解决 P1-7）**：
   - 删除 `daemon.rs:361` 的 `remove_if_exists(&cleanup_lock)`，仅释放文件句柄，遵守 lock file 永不 unlink 不变量。
6. **Windows 控制台优雅退出（解决 P1-8）**：
   - 在 `yi-agent/src/main.rs` 控制台 daemon 入口注册 `#[cfg(windows)] SetConsoleCtrlHandler`，将 `CTRL_C_EVENT`、`CTRL_BREAK_EVENT`、`CTRL_CLOSE_EVENT`、`CTRL_LOGOFF_EVENT`、`CTRL_SHUTDOWN_EVENT` 统一映射到现有 graceful stop 信号。
7. **Detached 启动标志清晰化（解决 P1-11）**：
   - `yi-agent-supervisors/src/daemon.rs` 与 `yi-agent/src/kanban_host.rs` 移除 `DETACHED_PROCESS` 与 `CREATE_NO_WINDOW` 混用，统一改为 `CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`（并尝试 `CREATE_BREAKAWAY_FROM_JOB`，若因父 Job 禁止 breakaway 返回 `ERROR_ACCESS_DENIED` 则自动降级为 `CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW` 重试）。

#### D.3 Supervisor 与 Kanban IPC 防卡顿与路径放宽
1. **`answers()` 短 Deadline 探活（解决 P1-5）**：
   - `yi-agent-supervisors/src/supervisor.rs:310-320` 的 `answers()` 改为 `LocalStream::connect_with_deadline(&socket, Duration::from_millis(200))`，避免 Named Pipe busy 时阻塞 500ms 监督循环长达 5 秒。
2. **Kanban 查询服务端并发化（解决 P1-6）**：
   - `yi-agent-kanban-ipc/src/server.rs` 的 `serve_with` 将单连接处理派发到受限并发 worker（上限 8，带 `CLIENT_READ_TIMEOUT = 2s`），单个慢连接不再阻塞后续 `accept`。
3. **`plugin_socket_for` 跳过 Windows 103 字节限制（解决 P1-19）**：
   - `yi-agent-kanban-ipc/src/socket.rs:80-104` 用 `#[cfg(unix)]` 包裹 `103` 字节 `sun_path` 长度检查，Windows 直接返回规范化路径，与 `daemon_socket.rs` 保持一致。

---

### 模块 E：电源管理 Windows 补全（`yi-agent-power` & `power_busy`）

1. **Windows 网络接口探测（解决 P1-12）**：
   - 在 `yi-agent-power/src/probe.rs` 实现 `#[cfg(windows)] collect_interfaces()`：调用 Win32 `GetAdaptersAddresses`（`windows-sys` 已在依赖中），过滤 `IF_TYPE_SOFTWARE_LOOPBACK` 与 `IF_TYPE_TUNNEL`、检查 `OperStatus == IfOperStatusUp` 且存在非 link-local 单播地址，返回准确的 `NetworkState::Online` / `Offline`。
   - 修正 `probe.rs:189-206`：`ACLineStatus == 255`（未知，常见于台式机/VM/无电池主机）视为 `true`（接电），仅 `ACLineStatus == 0` 视为电池供电。
2. **`WindowsAssertion` 防跨线程误用（解决 P1-14）**：
   - 移除 `yi-agent-power/src/assertion.rs:63-64` 的 `unsafe impl Send for WindowsAssertion {}`（改为 `!Send`，并让 `power_guard.rs` 继续在专用 OS 线程内本地构造与持有，编译期静态保证 `SetThreadExecutionState` 线程亲和性）。
   - 补充单测验证同线程 acquire/release 幂等性与引用计数安全。
3. **`power_busy::daemon_sample` 总预算上限（解决 P2-2）**：
   - `yi-agent-app-server/src/power_busy.rs` 为全部 binding 的探测增加总时间预算（如 1000ms），超预算立即返回已汇总结果，不拖慢 10s tick 与退出。

---

### 模块 F：配置文件并发锁与安全加固

1. **`preferences.json` 跨进程文件锁（解决 P1-16）**：
   - `yi-agent-app-server/src/settings_store.rs`、`yi-agent-kanban-core/src/switch.rs` 与 `desktop/src-tauri/src/bridge.rs` 对 `preferences.json` 的读-改-写统一先获取同目录 `.preferences.json.lock` 排他文件锁（std `File::lock`，与 `settings.json` 一致），再读、改、写临时文件并调 `replace_file_atomic`。
2. **`pairing.json` & `local-device.json` 跨进程锁与原子替换（解决 P1-17）**：
   - `yi-agent-app-server/src/pairing.rs` 在进程内 Mutex 外叠加同目录 `.pairing.json.lock` / `.local-device.json.lock` 跨进程文件锁，写盘统一走 `replace_file_atomic`。
   - `yi-agent-runtime/src/settings/store.rs:318-320` 的 `lock_key` 在 Windows 下增加大小写归一化 + 剥 `\\?\`，消除同文件不同拼写拿到不同进程内 Mutex 的问题。
3. **WS / LAN 安全收口（解决 P1-18）**：
   - `yi-agent-app-server/src/server/transport/scoped.rs`：默认 `bind_lan_ws_listener` 支持显式配置绑定地址（默认优先 `127.0.0.1` 仅本机，显式开启 LAN 直连时才绑定 `0.0.0.0`），并默认开启浏览器入口 `require_same_origin` 保护（白名单允许本地与配对 origin）。

---

### 模块 G：Desktop Tauri 后端与前端优化（`desktop/`）

#### G.1 自动更新端到端修复与更新前清理（解决 P0-5）
1. **Minisign 公钥与发版门禁**：
   - `desktop/src-tauri/tauri.conf.json`：不再长期保留空串 `""`；在 `generate-updater-manifest.mjs` 与 `package-npm-app-windows.mjs` 中增加显式校验——若 `TAURI_SIGNING_PRIVATE_KEY` 已配置但 `tauri.conf.json` 的 `plugins.updater.pubkey` 为空，构建直接报错失败（防止再发出验签必败的 `latest.json`）。
   - 同时由用户/发版流程生成 minisign 密钥对并将对应公钥写入 `desktop/src-tauri/tauri.conf.json`（Plan 中保留清晰配置步骤与自动化校验测试）。
   - `useAppUpdater.ts`：不再静默吞掉安装校验错误，保留可读错误态与诊断日志。
2. **更新前子进程清理**：
   - 新增 Tauri 命令 `prepare_for_update`（同步注册到 `lib.rs`、`build.rs`、`capabilities/default.json`）：调用 `bridge::begin_shutdown()` + `bridge::kill_all_slots()`，等待 sidecar 与所有 remote ssh 槽位退出（带 2s 上限）。
   - 前端 `useAppUpdater.ts` 的 `installUpdate` 在调用 `update.downloadAndInstall(...)` 之前（或下载完成准备安装前）先 invoke `prepare_for_update`，彻底消除 Windows 更新后遗留孤儿 `yi-agent.exe` / `ssh.exe`。

#### G.2 灵动岛门禁、单实例锁与窗口体验（解决 P1-3, P1-4, P1-5, P1-6, P1-7, P1-8）
1. **灵动岛非 macOS 彻底门禁**：
   - `desktop/src-tauri/src/lib.rs:102-106` 与 `island.rs` 的 `island_set_enabled` / `ensure_window` 加 `#[cfg(target_os = "macos")]` 保护，非 macOS 直接返回 `Ok(())` / no-op。
   - `desktop/src-tauri/capabilities/dynamic-island.json` 增加 `"platforms": ["macOS"]`。
   - `desktop/src/hooks/useDynamicIsland.ts:127` 增加 `isWindows()` 早退。
2. **单实例锁 (`tauri-plugin-single-instance`)**：
   - `desktop/src-tauri/Cargo.toml` 添加 `tauri-plugin-single-instance = "2"`，在 `lib.rs` 注册：二次启动时调用跨平台版 `window::reveal_main_window`（去除 `#[cfg(target_os = "macos")]` 限制，Windows 上执行 `unminimize()` + `show()` + `set_focus()`）。
3. **原生标题栏跟随深浅主题**：
   - `desktop/src-tauri/capabilities/default.json` 增加 `"core:window:allow-set-theme"`。
   - `desktop/src/hooks/useSettingsState.ts` 在 `applyTheme` 生效后，若为 Tauri 运行时，同步调用 `getCurrentWindow().setTheme(resolved === "dark" ? "dark" : "light")`（catch 静默降级）。
4. **WebView2 快捷键与右键菜单收敛**：
   - `desktop/src-tauri/tauri.windows.conf.json` 主窗口增加 `"browserAcceleratorKeys": false`（禁用 F5/Ctrl+R/Ctrl+P 等浏览器级快捷键，保留 Ctrl+C/V/A 编辑快捷键）。
   - 前端 `desktop/src/App.tsx` 增加全局 `contextmenu` 监听：当目标在 `input`、`textarea`、`[contenteditable]` 或存在非空文本选区时放行，其余区域 `e.preventDefault()`。
5. **在资源管理器中显示路径 & 原生分隔符**：
   - `desktop/src-tauri/capabilities/default.json` 增加 `"opener:allow-reveal-item-in-dir"`。
   - `desktop/src/components/StatusBar.tsx` 为 cwd 增加点击/右键操作（复制路径 + 在资源管理器/Finder 中显示，调用 `revealItemInDir`）。
   - `desktop/src/lib/shortenPath.ts` 在 Windows 平台展示时保留原生 `\` 分隔符。
6. **窗口位置/尺寸持久化**：
   - 在 `desktop/src-tauri/src/window.rs` 中将主窗口尺寸/位置/最大化状态持久化到 `<instance_home>/window-state.json`（走 `fs_atomic`），启动时若存在合法且落在当前可见显示器 work_area 内的状态则恢复，否则才调用 `fit_main_window`；窗口移动/缩放/关闭时防抖写盘。
7. **Remote SSH 无黑窗与 GBK stderr 解码**：
   - `desktop/src-tauri/src/remote/install.rs` 所有 `Command::new` 统一设置 `CREATE_NO_WINDOW`。
   - `run_guarded` 改用 `read_to_end` + `String::from_utf8_lossy`，不再因中文 Windows OpenSSH 输出 GBK 而静默丢失 stderr。
8. **高价值前端与配置收口**：
   - `desktop/src/index.css`：声明 Windows 友好 sans/mono 字体栈（`Segoe UI Variable Text`, `Segoe UI`, `Microsoft YaHei UI` / `Cascadia Mono`, `Consolas`）；扩展 `prefers-reduced-motion` 覆盖 `.thread-ripple`、`.compact-progress-bar` 与 rolling 动画；为 `1lh` 提供 `@supports` 回退。
   - `desktop/src-tauri/build.rs`：版本号统一从 `tauri.conf.json` 读取并与 `Cargo.toml` 一致化，消除 `0.1.0` vs `0.1.26` 漂移。

---

### 模块 H：打包、分发、CLI 安装与 CI/CD 优化

1. **Windows 安装包配置对齐 (`desktop/src-tauri/tauri.windows.conf.json`)**：
   - 为 `bundle.windows.wix` 增加 `"installMode": "currentUser"`，与 NSIS 安装范围一致，避免用户混装两份或无故弹 UAC。
   - 为 `bundle.windows.nsis` 增加 `"languages": ["SimpChinese", "English"]` 与 `"displayLanguageSelector": false`（自动跟随系统语言）。
   - 将 `webviewInstallMode.type` 改为 `"embedBootstrapper"`（体积仅增 ~1.5MB，显著提升国内/弱网/内网环境安装成功率）。
2. **`install-desktop.js` 静默安装超时与容错**：
   - `yi-agent-rs/yi-agent-cli/platforms/win32-x64/install-desktop.js` 的 `execFileSync` 增加 `timeout: 120_000` 与 `windowsHide: true`，防止安装器卡死拖挂 `npm i -g`。
3. **测试可移植性与 Windows CI 覆盖补全**：
   - 修复 `yi-agent-rs/crates/yi-agent-kanban-runner/src/{single_instance.rs,lease.rs}` 中无条件调用 `kill -9` 的测试，改用 `#[cfg(unix)]` / `child.kill()` 跨平台终止，使 Windows CI 可覆盖崩溃锁回收测试。
   - `.github/workflows/ci.yml` 的 `windows` job 补充运行 `node --test yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js` 与 `desktop/scripts/package-npm-app-windows.test.mjs`（若存在），确保 Windows 打包与安装脚本在 PR 阶段受门禁保护。

---

## 4. 验收标准

1. **P0 全消**：
   - Windows 默认配置下 `bash`、`process_start` 可正常执行，且 `is_effectively_sandboxed()` 准确返回 `false`。
   - Windows TUI 输入无重复字符，单次 `Ctrl+C` 仅进入确认态不退出。
   - 全仓非交互子进程全部带 `CREATE_NO_WINDOW`。
   - `yi-agent-store` 订阅循环复用 SQLite 连接且设置 `busy_timeout = 5000`。
   - Updater pubkey 校验门禁生效，且更新安装前自动清理 sidecar 与 ssh 槽位。
2. **P1 核心能力闭环**：
   - MCP `npx` / `.cmd` 在 Windows 下可正常解析并启动；`reload_tool` 正确校验反斜杠路径。
   - CRLF 文件 `EditTool` 替换不失败、不破坏原行尾；BOM/CRLF `SKILL.md` 可正常加载。
   - Named Pipe 带当前用户 + SYSTEM DACL、多 pending 实例、独立 `DuplicateHandle`、可重置 `wake_accept`、`answers()` 短超时、kanban 查询并发。
   - Windows 电源探测使用 `GetAdaptersAddresses` 且 `ACLineStatus == 255` 不误判电池；`WindowsAssertion` 不公开 `Send`。
   - 所有 25+ 持久化路径统一走 `replace_file_atomic`；`preferences.json` / `pairing.json` / `local-device.json` 具备跨进程文件锁。
   - Desktop 灵动岛在 Windows 彻底门禁、单实例锁生效、标题栏跟随主题、禁用 WebView2 浏览器快捷键、支持资源管理器打开目录、窗口状态持久化。
3. **CI 全绿**：
   - macOS 本地 `cargo fmt --all`、`just ci`、`just desktop-check`、`just npm-link-bin-check` 全绿。
   - GitHub Actions `ci`、`desktop`、`windows`、`macos`、`kanban` 全部通过。
