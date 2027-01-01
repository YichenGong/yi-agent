# Bash 前台等待预算、超时自动转后台与基础硬化设计

> Date: 2027-01-01
> Status: Proposed
> Scope: `yi-agent-tools` (`shell/bash.rs`, `process/manager.rs`, `process/tools.rs`, `lib.rs`), `yi-agent-runtime` (`bootstrap.rs`), `yi-agent` (`tui/state.rs`, `tui/app/input_routing.rs`, `tui/bash_popup.rs`), `docs/project-management/yi-agent-tools.md`

---

## 1. 背景与问题诊断

当前 `bash` 工具的超时机制存在多个叠加缺陷，导致长耗时命令（编译、全量测试、依赖安装、大文件构建）频繁被误杀或产生错误语义：

1. **固定 120s 硬超时直接强杀**：`DEFAULT_TIMEOUT = 120` 在 `call_stream` 中作为硬截止时间，到期直接 `SIGKILL` 整组进程并丢弃进行中的工作。模型若未提前猜中耗时并改用 `process_start`，前期构建进度全部作废。
2. **`expected_timeout_sec` 与 `timeout` 语义打架且默认成为死代码**：历史提交引入了 `expected_timeout_sec`（默认 120s，无输出 `1.5x = 180s` 视为卡死），但同时保留了默认 120s 的 `timeout`。结果默认情况下 120s 硬超时必先于 180s 空闲看门狗触发；而且即便模型仅调大 `timeout`、漏传 `expected_timeout_sec`，沉默的链接/下载/测试命令也会在 180s 被“静默误杀”。
3. **`tokio::select! { biased; ... }` 计时器饿死**：主循环将 `stdout_recv` / `stderr_recv` 排在 `sleep_until(hard_deadline)` 之前且使用 `biased;`。高频持续输出（如 `yes` 或密集构建日志）会让计时器分支被持续饿死，超时无法按时触发。
4. **`stop_local` 跳过优雅终止**：超时时直接对进程组发 `SIGKILL`，绕过 `SIGTERM` 宽限期，容易留下 `.git/index.lock`、Cargo 锁文件、临时目录或未清理的监听端口；而同仓 `ProcessManager` 已实现 `SIGTERM -> 3s -> SIGKILL`。
5. **退出后管道排空复用 `idle_limit`（180s）**：进程已退出或被杀后，等待 reader 任务收尾的 `reader_wait` 使用了 `idle_limit`（180s），一旦有孤儿句柄异常粘连会白等 3 分钟。
6. **超时错误文案与边界保护缺失**：超时错误固定打印 `args.timeout.unwrap_or(120)`，未做 `checked_add` 防 `Instant` 溢出 panic，也缺少非交互防卡死环境变量默认注入（如 `GIT_TERMINAL_PROMPT=0`、`PAGER=cat`）。

---

## 2. 目标与非目标

### 目标

1. **将 `bash` 的超时从“硬杀时间”升级为“前台等待预算”**：默认等待 **60s**（模型可按需指定 **1–600s**）。预算到期且命令仍在运行时，默认**不杀进程**，而是零丢失移交给会话共享的 `ProcessManager` 转入后台托管，返回 `process_id`、`next_cursor` 与已捕获输出，由模型继续通过 `process_read` / `process_kill` 交互。
2. **收敛参数模型**：保留 `timeout`（前台等待预算，默认 `60`，范围 `1–600`）并新增 `kill_on_timeout`（默认 `false`）；**彻底移除 `expected_timeout_sec` 与无输出空闲看门狗**（serde 默认忽略未知字段以兼容历史调用）。
3. **增强 `process_read` 阻塞等待能力**：新增 `wait_sec`（默认 `0`，范围 `0–300`），让模型在跟踪后台任务时不必高频空轮询。
4. **落地基础硬化**：修复 `biased;` 饿死、收紧 `READER_DRAIN_TIMEOUT = 2s`、统一 `SIGTERM -> 3s -> SIGKILL` 整组终止、默认注入非交互防卡死环境变量、清理 TUI 中 `expected_timeout_sec` 硬编码并更新文档。

### 非目标

- 不另起炉灶重写独立的 PTY 交互式会话系统（复用现有 `ProcessManager` 与 `process_*` 工具家族）。
- 不支持后台转交后向进程 `stdin` 发送输入（沿用现有 `Stdio::null()` 与非交互环境变量防卡死策略）。
- 不修改 `bash` 正常退出时回收整组进程的安全策略（防止 `nohup ... &` 逃逸进程）。
- 不修改 `app-server` 协议字段或桌面端前端组件结构。

---

## 3. 核心架构与接口设计

### 3.1 `bash` 工具参数与常量

在 `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs` 中定义并公开共享常量：

```rust
pub const DEFAULT_TIMEOUT: u64 = 60;
pub const MIN_TIMEOUT: u64 = 1;
pub const MAX_TIMEOUT: u64 = 600;
const READER_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const KILL_GRACE: Duration = Duration::from_secs(3);
const KILL_REAP_WAIT: Duration = Duration::from_secs(2);
```

`BashArgs` 收敛为：

```rust
#[derive(Deserialize)]
struct BashArgs {
    command: String,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    kill_on_timeout: Option<bool>,
}
```

- **向后兼容**：不加 `#[serde(deny_unknown_fields)]`，历史会话或提示词若仍传 `expected_timeout_sec`，serde 静默忽略，不报错。
- **超时边界校验**：
  - `let wait_secs = args.timeout.unwrap_or(DEFAULT_TIMEOUT).clamp(MIN_TIMEOUT, MAX_TIMEOUT);`
  - 使用 `tokio::time::Instant::now().checked_add(Duration::from_secs(wait_secs))` 构造 deadline（虽然 clamp 到 600s 已彻底消除溢出，仍以 `checked_add` 保证无 panic 路径）。
- **`kill_on_timeout`**：默认 `false`。为 `true` 时，预算到期立即按优雅终止流程强杀整组进程并返回错误（适用于明确希望限时失败的场景）。

### 3.2 `bash` 的三条结束路径

#### 路径 1：预算内正常退出（行为不变）
- 进程在 `deadline` 前退出。
- 立即 `drop(pgid_guard)` 回收可能残留的后台子孙，随后在 `READER_DRAIN_TIMEOUT`（2s）内排空 `stdout_reader` / `stderr_reader` 与通道剩余块。
- 刷新 `StdoutStreamFilter` 与 `Utf8StreamDecoder`，发送 `ToolEvent::Exit { code: exit_code }`。
- 若 `exit == 0`，按现有逻辑更新持久 `cwd`（Windows 取 sentinel，Unix 解析独立 `cd`）。
- 返回 `ToolResult::text("cwd: ...\nexit: ...\nstdout:\n...\nstderr:\n...")`。

#### 路径 2：预算到期、进程仍在运行、`kill_on_timeout == false` 且挂载了 `ProcessManager`（自动转后台）
- **不杀进程**，**不更新持久 `cwd`**。
- 从 `BashTool` 零丢失移交运行态给 `ProcessManager::adopt(...)`：
  - `on_exit`: `OnExitPolicy::Kill`（会话退出时自动清理，不留僵尸）。
  - `prevent_idle_sleep`: `false`。
- 刷新 `Utf8StreamDecoder`（保留任何已解码输出流给 UI），**不发送 `ToolEvent::Timeout`，也不发送 `ToolEvent::Exit`**。
  - **UI 状态验证**：
    - `yi-agent-app-server/src/translate.rs:716-729`：收到 `ToolResult { is_error: false }` 且无 `ToolExit`/`ToolTimeout` 时，`pending` 为 `None`，最终状态为 `ToolStatus::Completed`。
    - `yi-agent/src/tui/state.rs:117-129`：`on_result(id, false)` 见 `status == TaskStatus::Running`，置为 `TaskStatus::Done` 且 `exit_code = None`（不会像 `on_exit(None)` 那样误标 `TaskStatus::Timeout`）。
- 返回 `ToolResult::text(...)`（`is_error = false`），格式清晰且便于模型直接续接：

```text
cwd: <cwd>
status: running (moved to background after <wait_secs>s)
process_id: <process_id>
next_cursor: <next_cursor>
hint: Command is still running in the background. Use process_read(process_id="<process_id>", cursor=<next_cursor>, wait_sec=30) to wait for more output or completion, or process_kill(process_id="<process_id>") to stop it.
stdout:
<captured_stdout_so_far>
stderr:
<captured_stderr_so_far>
```

- **移交失败回退**：若 `ProcessManager::adopt(...)` 返回 `Err(reason)`（例如槽位已满或 `ProcessManager` 正在关闭），`adopt` 将 `Child` 与 Windows `WinJobHandle` 归还调用方（或由调用方在失败路径直接终止），平滑回退到路径 3：优雅终止整组进程、发 `ToolEvent::Timeout`，并在错误消息中附带无法转后台的原因（`could not move to background: <reason>`）。

#### 路径 3：`kill_on_timeout == true` 或未挂载 `ProcessManager` 或 `adopt` 失败（超时终止）
- 调用统一优雅终止 `stop_local(&mut child, pgid_guard.job.as_ref()).await`（`SIGTERM -> 3s -> SIGKILL` 整组回收）。
- `pgid_guard.disarm()`，发 `ToolEvent::Timeout`。
- 在 `READER_DRAIN_TIMEOUT`（2s）内排空已缓冲管道输出。
- 发 `ToolEvent::Exit { code: None }`。
- 返回 `ToolResult::error(...)`，报告真实等待耗时 `wait_secs`（及可选的 `adopt` 失败原因）与截至终止时已捕获的 `stdout`/`stderr`。

---

### 3.3 `BashTool` -> `ProcessManager::adopt` 零丢失移交协议

#### 依赖注入
- `BashTool` 新增字段 `process_manager: Option<Arc<ProcessManager>>`（默认 `None`），提供 builder 方法：
  ```rust
  pub fn with_process_manager(mut self, manager: Arc<ProcessManager>) -> Self
  ```
- 保持 `BashTool::new`、`BashTool::with_sandbox` 以及 `register_builtin_tools_*` 既有签名向后兼容；新增底层选项字段或公开注册入口 `register_builtin_tools_with_process_manager(...)`（或在 `register_builtin_tools_with_options` 中接收 `process_manager: Option<Arc<ProcessManager>>`）。
- 在 `yi-agent-runtime/src/bootstrap.rs` 中将 `ProcessManager::with_controller(...)` 提前到 `register_builtin_tools_*` 之前构造，并将同一份 `Arc<ProcessManager>` 同时注入 `BashTool` 和 `register_process_tools`。

#### 移交数据结构（`yi-agent-tools/src/process/manager.rs`）

```rust
pub(crate) struct ProcessAdoptRequest {
    pub command: String,
    pub cwd: PathBuf,
    pub pid: Option<u32>,
    pub child: tokio::process::Child,
    #[cfg(windows)]
    pub job: Option<WinJobHandle>,
    pub start_time: Instant,
    pub initial_stdout: Vec<u8>,
    pub initial_stderr: Vec<u8>,
    pub stdout_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
    pub stderr_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
    pub stdout_filter: StdoutStreamFilter,
    pub stdout_reader: tokio::task::JoinHandle<()>,
    pub stderr_reader: tokio::task::JoinHandle<()>,
    pub on_exit: OnExitPolicy,
    pub prevent_idle_sleep: bool,
}

pub(crate) struct ProcessAdoptResult {
    pub process_id: String,
    pub next_cursor: u64,
}

pub(crate) struct ProcessAdoptError {
    pub reason: String,
    pub child: tokio::process::Child,
    #[cfg(windows)]
    pub job: Option<WinJobHandle>,
    pub stdout_reader: tokio::task::JoinHandle<()>,
    pub stderr_reader: tokio::task::JoinHandle<()>,
}
```

#### 移交关键不变量（防泄露、防哨兵污染、防句柄双杀）

1. **进程所有权无缝转移**：
   - `BashTool` 构造 `ProcessAdoptRequest` 前，**暂不** `disarm` `pgid_guard` 与 `reader_guard`；只有进入 `adopt` 准备移交时才取出 `child`、`job`（`pgid_guard.take_job()`）与 `stdout_reader`/`stderr_reader`。
   - 一旦 `adopt` 成功将 `ManagedProcess` 插入表内，`BashTool` 立即 `pgid_guard.disarm()` 与 `reader_guard.disarm()`，此后由 `ProcessManager` 全权负责生命周期与 `shutdown()`/`Drop` 清理。
   - 若 `adopt` 因容量满或 `shutting_down` 失败，通过 `ProcessAdoptError` 完整归还 `child`、`job` 与 reader handles，由 `BashTool` 立即走路径 3 优雅终止并回收，**绝不泄露子进程或 Windows Job Object**。
2. **Windows CWD sentinel 过滤延续**：
   - `BashTool` 在 Windows 下用 PowerShell 包装并追加 cwd sentinel 末行。移交时将当前带状态的 `StdoutStreamFilter` 一并交给 `ProcessManager::adopt` 的 stdout 转发任务：
     - 移交前已经缓冲的 `initial_stdout`：取自 `stdout_stream_filter` 过滤后的字节流（或 `BashTool` 同步维护 `filtered_stdout_buf` / 仅对已通过 filter 的字节写入 `initial_stdout`），确保 `StreamRingBuffer` 里不含未过滤的半截 sentinel 行。
     - 移交后的 `stdout_rx` 转发任务：每收到一块字节，先过 `stdout_filter.push(&chunk)` 再调用 `manager.append_output(&process_id, StreamKind::Stdout, &filtered)`；当通道 EOF 时调用 `stdout_filter.finish()` 并将剩余非 sentinel 字节写入 `append_output`。
     - Unix 下 `StdoutStreamFilter` 为零开销透传。
3. **已有输出写入 `StreamRingBuffer` 与游标对齐**：
   - `adopt` 在锁内新建 `ManagedProcess` 时，依次把 `initial_stdout` 和 `initial_stderr` 写入对应的 `StreamRingBuffer` 并推进 `output_cursor`。
   - 返回的 `next_cursor` 即为写入初始缓冲后的 `process.output_cursor`——模型在 `bash` 返回结果里已经看到初始输出，后续调用 `process_read(process_id, cursor=next_cursor)` 恰好从断点续读，既不重复也不漏字节。
4. **`kill_on_drop` 注意事项**：
   - `BashTool` 原本对 `Command` 设置了 `.kill_on_drop(true)`。`tokio::process::Child` 在移交给 `ProcessManager` 后会被一直保存在 `ManagedProcess.child` 中直到进程退出或被 `kill()`/`shutdown()` 显式终止；只有在 `ProcessManager` 自身被 drop 时才会触发 `kill_on_drop`，与 `OnExitPolicy::Kill` 语义完全一致（无需改动 `kill_on_drop`）。
5. **容量上限调整**：
   - `ProcessManager` 活跃槽位上限由 `16` 调整为 `32`（提取常量 `MAX_MANAGED_PROCESSES = 32`），保留启动/移交前先清理已终结且无存活 Job 树记录的既有回收逻辑。
6. **转发任务弱引用**：
   - `adopt` 派生的通道转发任务与 `spawn_reader` 一致，仅持有 `Weak<ProcessManager>`，并在转发任务结束或 manager 失效时自动退出并 abort 底层 `stdout_reader`/`stderr_reader`，不延长 `ProcessManager` 生命周期。
7. **移交时恰好退出的竞态**：
   - `adopt` 插入后照常调用 `self.spawn_waiter(process_id.clone())` 与 `self.emit(ProcessEvent::Started { process_id })`。若子进程在移交瞬间已退出，`spawn_waiter` 第一次 `poll_waiter`（50ms 内）就会观测到退出并广播 `ProcessEvent::Exited`，状态机自洽。

---

### 3.4 `process_read` 阻塞等待增强（`wait_sec`）

在 `yi-agent-rs/crates/yi-agent-tools/src/process/tools.rs` 与 `manager.rs` 中：

- 新增常量：`pub const MAX_READ_WAIT_SEC: u64 = 300;`
- `ProcessReadArgs` 新增可选字段 `wait_sec: Option<u64>`（默认 `0`）：
  - `wait_sec == 0`：保持现有非阻塞即时读取行为。
  - `wait_sec > 0`：clamp 到 `MAX_READ_WAIT_SEC`（300s），调用 `ProcessManager::read_wait(selector, cursor, max_bytes, Duration::from_secs(wait_sec))`。
- **`read_wait` 无竞态实现**：
  1. 先校验 `max_bytes > 0`，解析 `process_id = self.selector_to_id(&selector)?`。
  2. **先订阅** `let mut events = self.subscribe();`（必须在锁表检查之前，防止在检查与等待之间漏掉最后一次 `Output` / `Exited` / `Killed` 广播）。
  3. 调用内部即时读取：若已有新数据（`result.stdout` 或 `result.stderr` 非空，或 `cursor.is_none()` 时直接返回快照），或进程已处于终态（`is_terminal(&result.status)`），立即返回 `Ok(result)`。
  4. 否则进入 `tokio::time::sleep_until(deadline)` 循环等待 `events.recv()`：
     - 收到匹配 `process_id` 的 `ProcessEvent::Output` / `Exited` / `Killed`，或发生 `RecvError::Lagged(_)`：重新执行即时读取；只要有新数据或进入终态即返回。
     - `RecvError::Closed` 或到达 `deadline`：执行最后一次即时读取并返回（不视为错误，返回当前状态与空增量，供模型决定继续等或 `process_kill`）。

---

### 3.5 基础硬化清单

1. **修复 `biased;` 计时器饿死**：
   - 在 `BashTool::call_stream` 的 `tokio::select!` 中，将 `sleep_until(deadline)` 置于 `stdout_recv` / `stderr_recv` 之前（或移除 `biased;` 并保留 deadline 优先检查），确保高频输出命令严格在 `wait_secs` 内触发到期逻辑。
2. **收紧退出后排空等待**：
   - 进程退出或被杀后的 `reader_wait` 超时固定为 `READER_DRAIN_TIMEOUT = Duration::from_secs(2)`（不再使用 180s 的 `idle_limit`）。
3. **统一 `BashTool::stop_local` 优雅终止**：
   - Unix：`signal_process_group(pgid, libc::SIGTERM)` -> 等待最多 `KILL_GRACE`（3s）直到进程组排空 -> 未排空则 `signal_process_group(pgid, SIGKILL)` + `child.start_kill()` + 等待最多 `KILL_REAP_WAIT`（2s）。（复用或对齐 `process/manager.rs` 的 `local_group_drained` 逻辑）。
   - Windows：保持 Job Object `terminate(1)` / `taskkill /T` fallback + `start_kill()` + drain。
   - `ProcessGroupGuard::drop`（取消/panic 路径）仍保持同步非阻塞 `SIGKILL` / `job.terminate(1)`，不引入异步阻塞。
4. **默认非交互防卡死环境变量**：
   - 在 `BashTool` 构造 `Command` 时，对以下键若**当前进程环境与 `session_env` 均未显式设置**，则注入默认值：
     - `PAGER=cat`
     - `GIT_PAGER=cat`
     - `GIT_TERMINAL_PROMPT=0`
     - `DEBIAN_FRONTEND=noninteractive`
     - `PIP_NO_INPUT=1`
     - `CARGO_TERM_PROGRESS_WHEN=never`
   - 若宿主环境或 `session_env` 已设置同名变量，不覆盖用户的显式配置。
5. **TUI 与文档清理**：
   - `tui/app/input_routing.rs`：读取 `input.get("timeout")`（回退 `yi_agent_tools::shell::bash::DEFAULT_TIMEOUT` 即 `60`），不再读取已移除的 `expected_timeout_sec` 或硬编码 `120`。
   - `tui/state.rs` & `tui/bash_popup.rs`：将 `expected_timeout_sec` 字段与展示文案更新为 `timeout_sec`（如 `(timeout 60s)`），移除“exceeds expected timeout”误导提示（因为到期后会自动转后台而非超期卡死）。
   - 更新 `BashTool::description()`、`BashTool::schema()`、`ProcessReadTool::description()`、`ProcessReadTool::schema()`。
   - 同步更新 `docs/project-management/yi-agent-tools.md` 中关于 `bash` 超时与 `process_read` 的描述与判据。

---

## 4. 风险与边界情况

| 场景 | 预期行为 |
|---|---|
| 模型传 `timeout: 0` | clamp 至 `MIN_TIMEOUT`（1s），不 panic |
| 模型传 `timeout: 999999999999999` | clamp 至 `MAX_TIMEOUT`（600s），`checked_add` 不溢出 |
| 历史调用仍传 `expected_timeout_sec: 300` | serde 忽略未知字段，正常执行不报错 |
| 命令持续高频刷屏（如 `yes`）超过 `timeout` | deadline 不被饿死，准时触发转后台（或 `kill_on_timeout` 强杀） |
| 自动转后台后用户关闭会话 / drop `ProcessManager` | `on_exit: OnExitPolicy::Kill` 保证进程组被清理 |
| 自动转后台时 `ProcessManager` 已满 32 个活跃进程 | `adopt` 返回 `ProcessAdoptError` 归还句柄，`BashTool` 优雅终止整组并返回错误说明原因 |
| 进程在 `adopt` 瞬间刚好退出 | `spawn_waiter` 首个 tick 观测并标为 `Exited`，`process_read` 立即可读到退出状态与全部输出 |
| Windows PowerShell 命令中途转后台后退出 | `StdoutStreamFilter` 随转发任务延续，末行 cwd sentinel 被过滤，不污染 `process_read` 输出 |
| `process_read(wait_sec=30)` 调用时进程恰在锁前退出 | 先 `subscribe()` 再查表，即时检测到终态立即返回，不会白等 30s |

---

## 5. 测试与验收标准

1. **单元测试与集成测试（`yi-agent-tools`）**：
   - 预算内正常退出：行为、退出码、`cwd` 持久更新不变。
   - 自动转后台闭环：`bash(command="...", timeout=1)` 返回 `ToolResult::ok` 含 `process_id` 和 `next_cursor`，无 `ToolEvent::Timeout` / `ToolEvent::Exit`；随后 `process_read(process_id, cursor, wait_sec=5)` 能无损收到后续输出并观测到 `Exited { code: Some(0) }`。
   - `kill_on_timeout: true` 与无 `ProcessManager`：走 `SIGTERM -> SIGKILL` 整组终止，发 `ToolEvent::Timeout`，返回 `ToolResult::error` 且准确报告耗时。
   - 优雅终止验证：捕获 `SIGTERM` 写入标记文件的脚本在 `kill_on_timeout: true` 时能收到 `SIGTERM` 并优雅退出；忽略 `SIGTERM` 的脚本在 3s 宽限后被 `SIGKILL` 整组回收。
   - 高频输出不饿死：持续输出循环在 `timeout: 1` 下按时触发（< 3s 内返回）。
   - `adopt` 失败回退：当 `ProcessManager` 满载或 shutting down 时，自动回退为优雅终止且无进程泄露。
   - `process_read` 的 `wait_sec` 测试：新输出唤醒、进程退出唤醒、超时空返回、终态即时返回、竞态不丢事件。
   - 默认非交互环境变量注入测试：未设置时默认注入 `PAGER=cat`、`GIT_TERMINAL_PROMPT=0` 等；已显式设置时不覆盖。
   - 兼容历史 `expected_timeout_sec` 参数不报错；`timeout` 越界值（0 / `u64::MAX`）安全 clamp。
2. **TUI 与装配测试**：
   - `yi-agent-runtime` 的 `build_tool_setup` 将同一 `Arc<ProcessManager>` 注入 `bash` 与 `process_*` 工具。
   - `yi-agent` TUI 状态机与 popup 测试全绿。
3. **CI 门禁**：
   - worktree 内 `cargo fmt --all` + `just ci-fast` 全绿；
   - 合并后 `just ci-merge "$PRE_MERGE"` 全绿。
