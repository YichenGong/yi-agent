# Windows 全仓审计缺陷修复设计 Spec

> **日期**: 2026-12-27
> **基线**: `docs/superpowers/specs/2026-12-27-windows-optimization-design.md`
> **范围**: 全面修复 2026-12-27 Windows 全仓深度审计中识别的全部 **12 项高危（High）**、**15 项中危（Medium）** 与 **8 项低危（Low）** 可验证缺陷（覆盖 `yi-agent-paths`、`yi-agent-tools`、`yi-agent-mcp`、`yi-agent-power`、`yi-agent-store`、`yi-agent-supervisors`、`yi-agent-app-server`、`yi-agent-kanban-runner`、`yi-agent` CLI/TUI/Web、`desktop/` Tauri 后端与前端、`yi-agent-cli` 打包脚本与 `.github/workflows` CI/Release）。
> **原则**: 保持 macOS / Linux 零退化；保持 Rust workspace `edition = "2024"`, `rust-version = "1.89"`；共享原语单一真源（DRY）；每项修复配跨平台纯函数测试或 `#[cfg(windows)]` 单测，macOS 本地全绿且 Windows CI 实跑通过。

---

## 1. 背景与缺陷全景

在 `2026-12-27-windows-optimization` 落地后，对仓库全部 Windows 平台代码与跨平台敏感路径进行了二次逐文件审计，识别出 35 项具体可复现的 Windows bug（高危 12 项、中危 15 项、低危 8 项），按子系统归纳为 10 个模块：

| 模块 | 覆盖范围 | 严重级别分布 |
|---|---|---|
| **M1. 底层共享原语** (`yi-agent-paths`) | `strip_verbatim_prefix` 统一收口、`fs_atomic` 增加 `ERROR_LOCK_VIOLATION (33)` 重试 | Low × 1（并作为多处 High/Medium 的单一真源） |
| **M2. 路径安全与文件工具** (`yi-agent-tools`) | `path_util.rs` verbatim `\\?\` 破坏 `..` 逃逸与 `/` 相对路径、不存在盘符/UNC 根绕过、`D:foo`/`\Windows` 误判；`worktree.rs` verbatim + 正斜杠拼接与 `.git/info/exclude` 反斜杠；`glob.rs` Windows 根扫描检测 | High × 4, Medium × 1, Low × 1 |
| **M3. Shell 与受管进程** (`yi-agent-tools` / `yi-agent-supervisors`) | PowerShell 非文件系统 PSDrive 锁死 `cwd`；`CwdSentinelFilter` 无尾换行泄露 sentinel；`OnExitPolicy::Kill` 自然退出误杀孙进程；`taskkill` 同步阻塞 Tokio 线程；`spawn -> AssignProcessToJobObject` 竞态（含 `supervisors` `reader.join()` 挂死）；`blocklist.rs` 绕过与误报；`process/manager.rs` `.current_dir` 传 verbatim 路径 | High × 1, Medium × 5, Low × 1 |
| **M4. MCP `.cmd`/`.bat` 解析与转义** (`yi-agent-mcp`) | `quote_cmd_arg` 嵌入式双引号命令注入/尾反斜杠/环境变量展开；无扩展名显式路径、含点命令、带引号 `PATH` 项与 `ServerConfig::env` 的 `PATH`/`PATHEXT` 覆盖 | High × 1, Medium × 1 |
| **M5. 电源管理与网络探测** (`yi-agent-power`) | `QueryUnbiasedInterruptTime` 睡眠停走导致跨睡眠计时失准与永久降级；未过滤 Windows 虚拟网卡（WSL2/Hyper-V/Docker/VMware/VirtualBox）导致断网误判 `Online` | High × 2 |
| **M6. Named Pipe IPC 传输层** (`yi-agent-store`) | `finish_overlapped` 吞掉 `BrokenPipe`/`Ok(0)` 与 0ms 非阻塞写饥饿；`WindowsListener::close()` 与 `accept_with_timeout` 锁死锁；`timeout_millis` 亚毫秒截断与大超时变 `INFINITE`；`normalize_path_for_hash` 未剥 `\\?\` | High × 1, Medium × 3 |
| **M7. CLI / TUI / Web / Kanban Host** (`yi-agent`) | `run_tui` 无 ANSI 控制台降级后退出报错及 `EnableBracketedPaste` 容错；`console_ctrl::routine` headless 分支不等待 teardown；`web/mod.rs` 与 `kanban_host.rs` 泄露 `\\?\` 路径 | Medium × 3 |
| **M8. 跨平台单测修复** (`yi-agent-app-server`, `yi-agent-kanban-runner`) | `git_diff.rs` 硬编码 `/dev/null` 与 `tick.rs` 硬编码 `Command::new("sh")` 在 Windows panic | Low × 2 |
| **M9. Desktop Tauri 后端与前端** (`desktop/`) | 混合 DPI 多屏窗口位置保存/恢复错乱；`remote/install.rs` `normalize_local_path_for` 破坏 `\\?\` 与 MSYS2 `scp` 误解析 `C:`；`shortenPath.ts` 损坏 `C:\` 及不处理 UNC/verbatim/混合斜杠/相对反斜杠 | High × 1, Medium × 1, Low × 1 |
| **M10. CI / Release / 打包与 npm CLI** (`.github/workflows/`, `desktop/scripts/`, `yi-agent-cli/`) | `release.yml` `sidecar:release` 覆盖已签名且带 `embed-web-ui` 的 `yi-agent.exe`；`ci.yml` Windows 跑 `test-link-bin.js` 必挂；`entry.js` 缺 `SIGINT` 处理；`verifyProductVersions` 非 ASCII 路径编码乱码；`stageArtifacts` 不清旧包 + `pickInstaller` 字典序；`quoteCmdArg` 未防 `%VAR%` 展开 | High × 2, Medium × 2, Low × 2 |

---

## 2. 全局约束

1. **macOS / Linux 零行为退化**：所有 Windows 修复通过 `#[cfg(windows)]`、平台参数化纯函数或等价的跨平台语义实现，不得破坏现有 Unix 行为与单测。
2. **Rust 工具链与 MSRV**：保持 `yi-agent-rs/Cargo.toml` `edition = "2024"`、`rust-version = "1.89"`；不新增高 MSRV 或重型依赖（`windows-sys = "0.59"` 仅可增补已有 crate 的标准 Win32 feature，如 `Win32_System_Threading` / `Win32_System_SystemInformation`）。
3. **单一真源（DRY）**：
   - Windows verbatim 路径剥离统一收口在 `yi-agent-paths::strip_verbatim_prefix`（`&Path -> PathBuf` 及 `&str -> String`），供 `tools`、`store`、`yi-agent`、`runtime` 等复用，禁止各处重复手写 `\\?\` 字符串切片。
   - `fs_atomic::is_retryable_rename_error`（同时在 `yi-agent-paths/src/fs_atomic.rs` 与 `desktop/src-tauri/src/fs_atomic.rs`）统一包含 Win32 错误码 `5`（`ERROR_ACCESS_DENIED`）、`32`（`ERROR_SHARING_VIOLATION`）、`33`（`ERROR_LOCK_VIOLATION`）。
4. **分支与 CI 规范**：严禁在 `main` 上直接修改；实现按看板 worktree 流程运行，提交前跑 `cargo fmt --all`、`just ci-fast`，最终验收跑 `just ci`、`just desktop-check`、`just npm-link-bin-check` 以及 `node desktop/scripts/test-package-npm-app-windows.mjs`、`node yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js` 全绿。
5. **项目进度维护**：完成实现后在同一分支更新 `docs/project-management/` 对应模块文档与 `README.md` 计数（仅用 `[x]` / `[ ]` / `[-]`，附可验证判据）。

---

## 3. 分模块详细设计

### M1. 底层共享原语（`yi-agent-paths` & `desktop/src-tauri/src/fs_atomic.rs`）

1. **新增 `yi_agent_paths::strip_verbatim_prefix`**：
   - `pub fn strip_verbatim_prefix_str(s: &str) -> String`：
     - `\\?\UNC\server\share\...`（大小写不敏感匹配 `UNC\`）-> `\\server\share\...`
     - `\\?\C:\...` -> `C:\...`（仅当其后为盘符 `<ASCII_ALPHA>:` 时剥离，避免破坏设备路径如 `\\?\Volume{...}`）
     - 其余原样返回。
   - `pub fn strip_verbatim_prefix(path: &Path) -> PathBuf`：对 `to_string_lossy()` 应用上述规则（若无 `\\?\` 前缀直接返回 `path.to_path_buf()`，零额外分配破坏非 UTF-8 路径）。
   - `pub fn canonicalize_clean(path: &Path) -> std::io::Result<PathBuf>`：调用 `std::fs::canonicalize(path)` 后在 Windows 上（或统一调用 `strip_verbatim_prefix`）返回去 verbatim 前缀的规范路径。
2. **`fs_atomic` 增加 `ERROR_LOCK_VIOLATION (33)`**：
   - `yi-agent-rs/crates/yi-agent-paths/src/fs_atomic.rs:15` 与 `desktop/src-tauri/src/fs_atomic.rs` 的 `is_retryable_rename_error` 均改为 `matches!(err.raw_os_error(), Some(5 | 32 | 33))`。

### M2. 路径安全与文件工具（`yi-agent-tools`）

1. **`path_util.rs` 全面修复 Windows 路径安全与 `/` 分隔符**：
   - `canonicalize_roots_with`：对 `root.canonicalize()` 结果调用 `yi_agent_paths::strip_verbatim_prefix`（当 `windows == true` 时同时清理字符串形式的 `\\?\` 前缀），从源头保证 `primary` 不是 `\\?\` verbatim 路径，避免 `primary.join(path)` 破坏 `components()` 解析与 Win32 `/` 转换。
   - **禁止驱动器相对路径与根相对路径逃逸**：新增纯函数 `classify_windows_path(path: &str) -> WindowsPathKind`（跨平台可测）：
     - `DriveRelative`：如 `D:foo`（`bytes[0].is_ascii_alphabetic() && bytes[1] == b':'` 且 `len == 2` 或 `bytes[2]` 不是 `/` 且不是 `\`）-> 在 `resolve_and_check_roots` 与 `resolve_for_write_roots` 中明确返回 `Err(ToolsError::PathEscapesRoot(...))`（拒绝依赖进程隐式每盘 cwd）。
     - `RootRelative`：如 `\Windows\System32`（以单个 `\` 开头但不是 UNC `\\...`）-> 视为绝对路径分支处理或与主根盘符结合后再经 `contained_in_any` 校验，绝不允许静默作为相对路径跳过检查。
   - **跨平台词法规范化 `lexical_normalize_with(path: &Path, windows: bool) -> PathBuf`**：
     - 当 `windows == true` 时先剥 `\\?\` 并将 `/` 统一为 `\` 后再逐段解析 `.` / `..`，确保即使收到 verbatim 或混合斜杠输入，`..` 也能正确向上折叠，绝不会让 `c:\workspace\..\..\outside` 通过 `starts_with("c:\\workspace\\")`。
   - **修复无父目录根路径绕过**（`resolve_and_check_roots:161-174`）：
     - 当 `candidate.parent()` 为 `None` 或空，且 `candidate.canonicalize()` 失败时（例如不存在的盘符 `Z:\` 或不可达 UNC `\\server\share\`），**必须**执行 `let normalized = lexical_normalize_with(&candidate, cfg!(windows)); if !contained_in_any(&normalized, &roots) { return Err(ToolsError::PathEscapesRoot(candidate)); }`，不得直接 `return Ok(candidate)`。
   - **`resolve_and_check_roots` / `resolve_for_write_roots` 返回值**：统一剥离 `\\?\` 前缀后再返回，避免下游工具收到 verbatim 路径。
2. **`worktree.rs` 修复**：
   - `canonicalize_deepest_existing` 对 `std::fs::canonicalize` 的结果调用 `yi_agent_paths::strip_verbatim_prefix`，并将拼接 Git 相对路径前的 `/` 替换为平台分隔符（或直接用去 verbatim 的 `repository_root` + `PathBuf::from(exclude_path.trim())`）。
   - `ensure_worktree_git_excluded`（第 133 行）的相对路径计算改用大小写不敏感的 Windows 前缀剥离辅助函数（比较 key 折叠大小写后按组件数剥离，保留原大小写段）。
   - `repository_relative_ignore_entry`（第 199-208 行）将相对路径中的 `\` 统一转换为 `/` 再写入 `.git/info/exclude`。
3. **`glob.rs` 修复**：
   - `is_unbounded_root_recursive_scan`（第 151-159 行）将 `path` 和 `pattern` 中的 `\` 归一化为 `/` 后再判断 `Some(".") | Some("./")` 与 `"**/*"`。

### M3. Shell 与受管进程（`yi-agent-tools` & `yi-agent-supervisors`）

1. **PowerShell 非文件系统 PSDrive 防护**（`shell/windows.rs` + `shell/bash.rs`）：
   - `shell/windows.rs` 的 sentinel 表达式改用 `(Get-Location).Provider.Name -eq 'FileSystem'` 判断，仅输出 `(Get-Location).ProviderPath`（当不是 FileSystem provider 时不输出 sentinel 或输出空）。
   - `shell/bash.rs:683-689` 在 `self.ctx.set_cwd(new_cwd)` 前做二次校验：`new_cwd.is_dir()` 为 `true` 时才持久化（否则保持原 `cwd` 并记录 `tracing::warn!`）。
2. **`CwdSentinelFilter` 无尾换行泄露修复**（`shell/windows.rs:111-134`）：
   - 当某行包含 `CWD_SENTINEL_PREFIX`（无论在行首还是行中，例如 `hi__YI_AGENT_CWD_SENTINEL__:C:\repo\r\n`）时，仅将前缀之前的用户输出切片（`&line[..pos]`）写入 `out`，丢弃从 `CWD_SENTINEL_PREFIX` 到行尾的内容；并在流式边界（chunk 在 sentinel 中间切开）保留最长 `CWD_SENTINEL_PREFIX.len() - 1` 的尾部缓冲，避免跨 chunk 切分泄露。
3. **`OnExitPolicy::Kill` 自然退出不误杀孙进程**（`process/manager.rs:652-666, 1105`）：
   - 在 `poll_waiter` 检测到直接子进程自然退出准备 `process.child = None` 之前，若 `process.on_exit == OnExitPolicy::Kill` 且持有 `WinJobHandle`，保留 `job` 在 `ManagedProcess` 的独立字段 `job: Option<WinJobHandle>` 上（而非随 `Child` 立即 drop），直到显式 `kill()` 或 `Manager::shutdown()` 时才 `terminate()` 并释放，与 Unix 进程组语义完全对齐。
4. **`terminate_process_tree_fallback` 避免阻塞 Tokio 线程**（`process_group.rs`、`bash.rs`、`process/manager.rs`）：
   - 在 `process_group.rs` 新增 `pub async fn terminate_process_tree_fallback_async(pid: u32)`，通过 `tokio::process::Command::new("taskkill")` 异步等待（带 5s 超时，超时后 `start_kill`），供 `async fn stop_local` 与 `async fn SpawnedChild::terminate` 调用。
   - 在同步 `Drop`（`SpawnCleanupGuard`）中，改为 `spawn()` 分离执行（不调用阻塞的 `.status()`）或通过 `std::thread::spawn` 执行 `taskkill`，绝不阻塞 Tokio worker。
5. **消除 `spawn -> AssignProcessToJobObject` 竞态**（`yi-agent-tools` & `yi-agent-supervisors`）：
   - 在 Windows 上使用 `CREATE_SUSPENDED (0x0000_0004)` 标志创建子进程，在子进程主线程恢复前先调用 `AssignProcessToJobObject` 将其加入 Job Object，随后调用 `ResumeThread`（若使用 `std::process::Command` 拿不到主线程句柄，则在 `win_job` / `process_group` 中提供极简 `spawn_in_job` 或通过 `CreateToolhelp32Snapshot` / `OpenThread(THREAD_SUSPEND_RESUME)` 恢复该 PID 的主线程；优先采用 `CreateProcessW` 极简封装或 `OpenThread` 恢复，保证原子性且无外部 crate 依赖；若 `AssignProcessToJobObject` 失败则立刻 `TerminateProcess` 避免残留挂起进程）。
   - 同时为 `yi-agent-supervisors/src/refresh/describe/process_windows.rs:198-206` 的 `reader.join()` 加上有界等待超时（通过 channel/condvar 或超时轮询，最多等 2s），防止极端情况下逃逸句柄导致 `cleanup()` 永久挂起。
6. **`blocklist.rs` Windows/PowerShell 规则加固**（`yi-agent-tools/src/shell/blocklist.rs:170-229`）：
   - 先将复合命令按 `;` / `&&` / `||` / `|` / 换行切分为子句（尊重引号），对每个子句独立执行 `delete_cmd && recurse && root` 匹配，彻底消除 `Get-ChildItem -Recurse C:\; Remove-Item .\tmp.txt` 这类跨命令误报。
   - 补齐绕过：
     - `RECURSE_FLAG` 支持 PowerShell 参数前缀缩写 `-r` / `-rec` / `-recurs` / `-recurse` 与 `cmd` 粘连开关 `/s/q`、`/(?:[a-z]/){0,2}s`。
     - `ROOT_TARGET` / `PROTECTED_ROOT_TARGET` 补齐 `/`、`~`、`\*`、`C:\Windows`、`%windir%`、`%systemroot%`、`%userprofile%`。
     - `reg delete` 支持完整 hive 名（`HKEY_LOCAL_MACHINE` 等）与引号包裹的键名。
     - `icacls` 支持继承修饰符 `Everyone:(OI)(CI)F` / `Everyone:(F)`。
     - `taskkill` 取消 `/f` 必须在 `/im` 之前的顺序假设（分别检查两个开关都存在）。
     - PowerShell 编码命令支持 `-e` / `-ec` / `-en` / `-enc` / `-encodedcommand` 以及引号包裹的 base64。
7. **`process/manager.rs` `resolve_cwd` 剥离 `\\?\`**：
   - `resolve_cwd` 返回前调用 `yi_agent_paths::strip_verbatim_prefix`，保证传给 `cmd.current_dir(&cwd)` 的路径是常规 Windows 路径。

### M4. MCP `.cmd`/`.bat` 解析与转义（`yi-agent-mcp`）

1. **彻底修复 `wrap_cmd_shim` / `quote_cmd_arg` 安全性与正确性**（`yi-agent-mcp/src/manager.rs:998-1034`）：
   - `quote_cmd_arg` 改用符合 Windows `cmd.exe` + `CommandLineToArgvW` 规则的转义，并增加严格安全校验：
     - 拒绝包含 `\r`、`\n`、`\0` 的参数（返回明确错误而非交给 `cmd.exe`）。
     - 对 `"` 不再用 `\"`，而是遵循 `cmd.exe` 语义处理（并正确加倍引号前的尾随反斜杠，避免 `C:\Program Files\my dir\` 吃掉闭合引号）。
     - 对 `%` 在 `cmd.exe` 命令行中通过 `^%` 或在引号外逃逸（结合 `cmd.exe /D /S /C` 实测规则：在 `cmd /C` 非批处理上下文中，`%VAR%` 若存在对应环境变量会被展开，改为将 `%` 拆出引号用 `^%` 或转义，或在 `quote_cmd_arg` 对 `"` 与 `%` 做显式双层安全处理——具体使用 `cmd.exe` 标准的逐字符 caret 转义策略 `escape_cmd_meta`：对整条命令在必要处做 `CommandLineToArgvW` 引号 + 对 `cmd.exe` 元字符 `(&|<>^%!\"` 做 caret `^` 转义，避免任何 `foo" & calc.exe & "` 注入与 `%PATH%` 展开）。
   - 同时保留清晰的纯函数单元测试覆盖：含空格、尾随 `\`、嵌入 `"` + `& calc.exe`、`%PATH%`、空参数。
2. **修复 `resolve_windows_stdio_command` 解析盲区**（`yi-agent-mcp/src/manager.rs:809-949`）：
   - 在 `connect` 中优先从 `ServerConfig::env`（大小写不敏感匹配 `PATH` / `PATHEXT`）读取覆盖值，未配置时再回退 `std::env::var_os`。
   - 解析 `PATH` 目录项时，对每个 `;` 分隔项先 `trim()` 再剥除首尾成对 `"`。
   - 显式路径（含 `/` 或 `\`）：若路径本身无已知可执行扩展名（或指向的文件无扩展名，例如 npm 的 POSIX `my-mcp` 旁边的 `my-mcp.cmd`），按 `PATHEXT` 顺序探测 `<command><ext>`（如 `my-mcp.exe`、`my-mcp.cmd`、`my-mcp.bat`），优先命中可执行扩展名并按需 `wrap_cmd_shim`。
   - 含 `.` 的命令名（如 `foo.bar`）：仅当其扩展名已属于 `PATHEXT`（如 `.exe`/`.cmd`/`.bat`/`.com`）时跳过追加扩展名，否则仍按 `PATHEXT` 探测 `foo.bar.exe` / `foo.bar.cmd` 等。

### M5. 电源管理与网络探测（`yi-agent-power`）

1. **`clock.rs` Windows 单调时钟改用包含睡眠时间的 API**：
   - 将 `platform_monotonic()` 从 `QueryUnbiasedInterruptTime` 替换为 `GetTickCount64`（`windows_sys::Win32::System::SystemInformation::GetTickCount64`，需在 `yi-agent-power/Cargo.toml` 的 `[target.'cfg(windows)'.dependencies]` 中启用 `Win32_System_SystemInformation` feature，MSRV 1.89 完全兼容且零新 crate）。
   - `GetTickCount64()` 返回自开机以来的毫秒数且**包含系统睡眠/休眠时间**，与 Linux `CLOCK_BOOTTIME` / macOS 跨睡眠行为一致；更新对应注释与单测。
2. **`probe.rs` 过滤 Windows 虚拟网卡**：
   - 在 `is_virtual_interface(name: &str)` 中补充大小写不敏感的 Windows 虚拟适配器识别（或新增 `is_virtual_interface_for_platform(name: &str, windows: bool)` / 统一匹配）：
     - 匹配前缀/关键词（小写折叠后）：`vethernet`（Hyper-V / WSL2 / Docker Desktop）、`vmware network adapter`、`virtualbox host-only`、`tailscale`、`zerotier`、`wintun`、`wireguard`、`loopback`、`pseudo-interface`、`npcap loopback`、`nordlynx`、`clash`、`sing-box`、`mihomo`、`hyper-v virtual`。
   - 在 Windows `GetAdaptersAddresses` 解析中，同时检查 `Description`（`adapter.Description`）与 `FriendlyName`：任一命中虚拟适配器特征即跳过，避免用户重命名虚拟网卡（如把 `vEthernet (WSL)` 改名）后绕过过滤。

### M6. Named Pipe IPC 传输层（`yi-agent-store`）

1. **`finish_overlapped` 保留 `BrokenPipe`/`Ok(0)` 与修复非阻塞写饥饿**（`yi-agent-store/src/ipc/transport.rs`）：
   - `finish_overlapped` 的 `WAIT_TIMEOUT` 分支中：
     - `cancel_and_drain` 返回 `Ok(transferred)` 时（包含 `transferred == 0`，即 EOF）直接返回 `Ok(transferred)`，不再把 `Ok(0)` 吞成超时。
     - `cancel_and_drain` 返回 `Err(e)` 时，仅当 `e.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32)`（取消成功生效）才映射为 `timeout_error()`；若返回 `ERROR_BROKEN_PIPE` / `ERROR_PIPE_NOT_CONNECTED` / 其他真实错误，原样向上透传。
   - 非阻塞写入（`nonblocking == true`）：当 `WriteFile` 返回 `ERROR_IO_PENDING` 且 `millis == 0` 时，给内核极短的异步 IRP 落地窗口（例如 `WaitForSingleObject(event, 1)` 而非 `0`），避免本可立即完成的写操作因 0ms 轮询被立刻 `CancelIoEx` 造成饥饿。
2. **修复 `WindowsListener::close()` 与 `accept_with_timeout` 死锁**（`transport.rs:1165-1231`）：
   - `close()` 中**先**设置原子关闭标志并调用 `self.wake()` 唤醒阻塞在 `WaitForMultipleObjects` 的线程，**再**获取 `self.pending.lock()` 清空 pending 池；确保 `accept_with_timeout` 被唤醒后立即释放锁并退出，绝不死锁。
3. **修复 `timeout_millis` 边界截断**（`transport.rs:870-878`）：
   - 保持 `duration.is_zero() => 0`。
   - 对非零但 `< 1ms` 的超时向上取整为 `1`（避免被当成 0ms 轮询并误报 `WouldBlock`）。
   - 上限钳位到 `u32::MAX - 1`（`INFINITE - 1`），绝不把有限超时变成 `INFINITE (0xFFFF_FFFF)`。
4. **`normalize_path_for_hash` 剥离 `\\?\` 前缀**（`transport.rs:69-75`）：
   - 调用 `yi_agent_paths::strip_verbatim_prefix_str` 后再执行 `\` -> `/` 与 `.to_ascii_lowercase()`，确保 canonicalized 与非 canonicalized 路径算出相同的 Named Pipe 名称。

### M7. CLI / TUI / Web / Kanban Host（`yi-agent`）

1. **`tui/app/mod.rs` 无 ANSI Windows 控制台降级修复**：
   - `EnableBracketedPaste` 在 Windows 上同样改为容错降级（记录 `paste_enabled: bool`），失败时打 `tracing::info!` 而非中止 TUI 启动。
   - `run_cleanup_with` 仅在 `paste_enabled == true` 时调用 `DisableBracketedPaste`，仅在 `!focus_degraded` 时调用 `DisableFocusChange`，彻底消除正常退出时返回 `Err` 的问题。
2. **`main.rs` `console_ctrl::routine` headless 分支等待 teardown**：
   - 对 `index >= event_index(CTRL_CLOSE_EVENT)`（即 `CTRL_CLOSE_EVENT`、`CTRL_LOGOFF_EVENT`、`CTRL_SHUTDOWN_EVENT`），headless 分支在 `NOTIFY.notify_one()` 之后同样调用 `wait_for_teardown(remaining)`，并在 headless 主流程退出收尾时调用 `console_ctrl::signal_teardown_done()`，确保进程在 Windows 强杀前有时间完成 `agent.cancel()` 与 `turn_log` flush。
3. **`web/mod.rs` 与 `kanban_host.rs` 剥离 `\\?\` 前缀**：
   - `web/mod.rs:105` 与 `kanban_host.rs:92` 改用 `yi_agent_paths::canonicalize_clean(...)`，避免 `\\?\` 泄漏到 `workspaces.json`、前端 UI 及下游 `cmd.exe`/子进程。

### M8. 跨平台单测修复（`yi-agent-app-server`, `yi-agent-kanban-runner`）

1. `yi-agent-rs/crates/yi-agent-app-server/src/git_diff.rs:1656-1688`：给 `read_untracked_capped_refuses_a_non_regular_file` 添加 `#[cfg(unix)]`（并在注释中说明 `/dev/null` 依赖 Unix 设备文件；若需要可补一个跨平台目录非 regular file 拒绝测试）。
2. `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs:419-461`：给 `shell_quoting_survives_a_real_shell_round_trip` 与 `shell_quoting_does_not_execute_injected_commands` 添加 `#[cfg(unix)]`。

### M9. Desktop Tauri 后端与前端（`desktop/`）

1. **混合 DPI 多屏窗口保存/恢复修复**（`desktop/src-tauri/src/window.rs`）：
   - 在 Windows 上（`#[cfg(windows)]` 或通过 `coordinate_space` 区分）：
     - `SavedWindowState` 仍兼容现有 JSON 格式，新增可选字段 `#[serde(default)] physical: bool`（或 Windows 直接按**物理像素**保存与校验 `work_area`、`outer_position`、`inner_size`）：
       - 策略：保存时在 Windows 上将 `x`/`y`/`width`/`height` 按物理像素存储并置 `physical: true`；恢复时若 `physical == true`，直接用每个显示器的物理 `work_area`（不除以 `scale`）做 `clamp_to_work_area` 匹配，并调用 `window.set_position(PhysicalPosition::new(...))`、`window.set_size(PhysicalSize::new(...))`（先移动再设尺寸，确保 DPI 切换发生在目标显示器上）。
       - 对旧版未带 `physical` 字段的 JSON 文件（`physical: false`），在 Windows 上仍兼容按单屏逻辑像素迁移并在下次移动/缩放时自动升级为 `physical: true`。
       - macOS / Linux 保持原有逻辑像素语义不变。
   - 新增纯函数单元测试覆盖「主屏 1920x1080@100% + 副屏 3840x2160@200%」混合 DPI 场景的保存与恢复往返。
2. **`remote/install.rs` `normalize_local_path_for` 修复**（`desktop/src-tauri/src/remote/install.rs:160-171`）：
   - 在 `windows == true` 时：
     1. 先剥离 `\\?\UNC\` -> `\\` 及 `\\?\<drive>:` -> `<drive>:`（防止 `//?/C:/...` 破坏 OpenSSH）。
     2. 对于 `UserKnownHostsFile` / `ssh` 参数使用 `/` 规范化后的常规路径；对于 `scp` 本地源路径，保留原生盘符路径或在执行 `scp` 时优先解析系统自带 `C:\Windows\System32\OpenSSH\scp.exe`（若存在则优先使用，避免被 PATH 中靠前的 Git for Windows / MSYS2 `scp.exe` 抢占并把 `C:` 误解析为主机名）。
3. **`shortenPath.ts` 修复**（`desktop/src/lib/shortenPath.ts`）：
   - 识别所有 Windows 路径形态：盘符根（`C:\` / `C:/`）、UNC（`\\server\share\...`）、verbatim（`\\?\C:\...` 先剥离展示）、混合分隔符（`C:/Users\alice\...`）以及反斜杠相对路径（`src\components\...`）。
   - 保护盘符根：`C:\` / `C:/` 去尾斜杠时不剥离冒号后的根目录斜杠，输出 `C:\`（或 `C:/`）而非 `C:`。
   - 在 `desktop/src/lib/shortenPath.test.ts`（或现有测试文件）补全上述全部用例。

### M10. CI / Release / 打包与 npm CLI（`.github/workflows/`, `desktop/scripts/`, `yi-agent-cli/`）

1. **修复 `release.yml` 覆盖已签名 `yi-agent.exe` 的高危缺陷**（`.github/workflows/release.yml:623-733`）：
   - 将 `Package Windows CLI zip and stage win32-x64 binary` 移到 `Build Windows desktop installers (NSIS + MSI)` **之前**（紧跟在 `Sign yi-agent.exe (optional)` 之后），确保打进 Release `.zip` 与 `@yi-agent/yi-agent-win32-x64` npm 包的是刚构建好且已签名的 `--features embed-web-ui` 版本，绝不被 `sidecar:release` 的 `--no-default-features` 覆盖。
   - 额外增加校验断言：在打包 CLI zip 前再次确认 `yi-agent.exe` 存在且（当签名启用时）签名有效。
2. **修复 `test-link-bin.js` 在 Windows CI 必挂**（`yi-agent-rs/yi-agent-cli/test-link-bin.js:365-401`）：
   - 在 `invariant: injected internal failure exits 0 and warns on stderr` 的 preload 脚本中，同时将 `Object.defineProperty(process, 'platform', { value: 'linux' })` 注入到子进程（并在 `env` 中同时设置 `HOME: home` 与 `USERPROFILE: home`），使该测试验证「非 win32 平台下内部失败安全降级」在 Linux/macOS/Windows 三端都能稳定通过；同时保留专门验证 `platform: 'win32'` 跳过逻辑的单元测试。
3. **修复 `entry.js` Windows `Ctrl+C` 处理**（`yi-agent-rs/yi-agent-cli/entry.js:40-46`）：
   - 在 `spawn` 子进程前注册 `process.on('SIGINT', () => {})`（以及非 Windows 下的信号转发），避免 Windows 控制台按 `Ctrl+C` 时 `node.exe` 先于 `yi-agent.exe` 退出。
4. **修复 `package-npm-app-windows.mjs` 的 PowerShell 编码、旧包清理与 `%` 转义**（`desktop/scripts/package-npm-app-windows.mjs` & `install-desktop.js`）：
   - `runPowerShell` 在传入的脚本前自动注入 `[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8;` 解决非 ASCII 路径在 PowerShell 5.1 下 OEM 编码乱码。
   - `stageArtifacts` 在拷贝新安装包到 `npmInstallerDir` 前，清理其中已有的旧 `*-setup.exe` / `*.msi` / `*.sha256` / `*.sig` 文件。
   - `install-desktop.js` 的 `pickInstaller` 改用语义化版本比较（提取 `x.y.z` 数字段比较，回退字典序），确保 `0.1.10 > 0.1.9`。
   - `quoteCmdArg`（`package-npm-app-windows.mjs:280-284`）在 `cmd.exe /c` 参数中包含 `%` 时进行防护处理（将 `%` 转义为 `^%` 或在测试中验证含 `%` 路径不发生变量展开）。

---

## 4. 验证策略

1. **Rust 单元测试（本地 macOS + Windows CI）**：
   - 每个任务先写失败单测再实现，跨平台逻辑使用参数化纯函数（如 `windows: bool`）在 macOS 直接跑通，Win32 API 路径使用 `#[cfg(windows)]` 单测并在 Windows CI 实跑。
2. **Desktop 前端 & Tauri 测试**：
   - `cd desktop && npm test`（覆盖 `shortenPath` 新用例）
   - `cd yi-agent-rs && just desktop-check`（覆盖 `window.rs`、`remote/install.rs`、`fs_atomic.rs`）
3. **Node 打包与安装脚本测试**：
   - `cd yi-agent-rs && just npm-link-bin-check`
   - `node desktop/scripts/test-package-npm-app-windows.mjs`
   - `node yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js`
4. **最终门禁**：
   - `cd yi-agent-rs && cargo fmt --all && just ci`
