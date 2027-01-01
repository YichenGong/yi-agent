use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use yi_agent_core::{OutputStream, Tool, ToolEvent, ToolMetadata, ToolResult, ToolSource};

use crate::context::ToolsContext;
use crate::error::ToolsError;
use crate::process::manager::{
    DEFAULT_STREAM_CAP_BYTES, OnExitPolicy, ProcessAdoptRequest, local_group_drained,
};
use crate::process_group::WinJobHandle;
use crate::sandbox::{SandboxMode, SandboxPolicy};
use crate::shell::blocklist::is_blocked;

/// Default foreground wait budget, in seconds.
///
/// When the budget expires a still-running command is moved to background
/// management (`ProcessManager`) instead of being killed, unless the caller
/// set `kill_on_timeout`.
pub const DEFAULT_TIMEOUT: u64 = 60;
/// Smallest accepted foreground wait budget (seconds).
pub const MIN_TIMEOUT: u64 = 1;
/// Largest accepted foreground wait budget (seconds).
pub const MAX_TIMEOUT: u64 = 600;
/// Upper bound on waiting for the stdout/stderr reader tasks to reach EOF
/// after the child is gone (an orphaned grandchild may hold the pipe open).
const READER_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// Grace period between a group-wide `SIGTERM` and the `SIGKILL` escalation.
#[cfg(not(windows))]
const KILL_GRACE: Duration = Duration::from_secs(3);
/// Upper bound on waiting for the process group to disappear after `SIGKILL`.
const KILL_REAP_WAIT: Duration = Duration::from_secs(2);
const MAX_OUTPUT_BYTES: usize = 100 * 1024; // 100KB

/// Environment variables injected so a command never blocks on an interactive
/// prompt (pager, git credential prompt, apt/debconf, pip, cargo progress).
///
/// Only injected when neither the host environment nor the session env already
/// sets the variable, so an explicit session/tooling choice always wins.
const DEFAULT_NON_INTERACTIVE_ENV: &[(&str, &str)] = &[
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("DEBIAN_FRONTEND", "noninteractive"),
    ("PIP_NO_INPUT", "1"),
    ("CARGO_TERM_PROGRESS_WHEN", "never"),
];

/// Streaming UTF-8 decoder that retains up to three trailing bytes of an
/// incomplete multi-byte character across chunks.
///
/// A reader chunk boundary can fall inside a multi-byte code point (common for
/// Chinese text and emoji). Decoding each chunk independently with
/// `from_utf8_lossy` would turn those split bytes into U+FFFD. This decoder
/// withholds the incomplete tail until the next chunk completes it.
struct Utf8StreamDecoder {
    pending: Vec<u8>,
}

impl Utf8StreamDecoder {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    /// Decode `data`, returning complete text and retaining any incomplete
    /// trailing UTF-8 sequence for the next call.
    fn push(&mut self, data: &[u8]) -> String {
        let mut combined = std::mem::take(&mut self.pending);
        combined.extend_from_slice(data);
        let split = incomplete_tail_start(&combined);
        self.pending = combined.split_off(split);
        String::from_utf8_lossy(&combined).into_owned()
    }

    /// Flush any retained bytes at EOF (invalid trailing bytes become U+FFFD).
    fn finish(&mut self) -> String {
        let rest = std::mem::take(&mut self.pending);
        if rest.is_empty() {
            String::new()
        } else {
            String::from_utf8_lossy(&rest).into_owned()
        }
    }
}

/// Return the index at which an incomplete trailing UTF-8 sequence begins, or
/// `bytes.len()` when the buffer ends on a valid character boundary.
fn incomplete_tail_start(bytes: &[u8]) -> usize {
    let len = bytes.len();
    if len == 0 {
        return 0;
    }
    // ASCII or a complete sequence ending in a lead/ASCII byte: walk back over
    // continuation bytes (at most 3) to locate the candidate lead byte.
    let mut start = len - 1;
    let mut continuation = 0;
    while start > 0 && continuation < 3 && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
        start -= 1;
        continuation += 1;
    }
    let lead = bytes[start];
    if lead < 0x80 {
        return len;
    }
    let expected = if (lead & 0b1110_0000) == 0b1100_0000 {
        2
    } else if (lead & 0b1111_0000) == 0b1110_0000 {
        3
    } else if (lead & 0b1111_1000) == 0b1111_0000 {
        4
    } else {
        // Invalid lead byte (stray continuation or 0xF8+): let lossy emit it.
        return len;
    };
    if len - start < expected { start } else { len }
}

/// 保证 `bash` 调用结束时回收整个进程组（正常退出、取消、超时一视同仁）。
///
/// 只在未被 disarm 时于 `Drop` 中对整组发 `SIGKILL`。超时分支自己已
/// `stop_local` 收过整组，才 `disarm()` 避免重复发信号；正常退出不再
/// disarm——后台子孙由 `process_start` 显式管理，`bash` 的整组一律收掉。
struct ProcessGroupGuard {
    pgid: Option<u32>,
    /// Windows Job Object holding the child's process tree (None on Unix).
    job: Option<WinJobHandle>,
    armed: bool,
}

/// Filters the cwd sentinel line out of live stdout chunks on Windows.
///
/// The sentinel is only emitted by PowerShell wrappers, and only as the final
/// stdout line, so a trailing partial line that could still become the sentinel
/// is withheld until it resolves. On Unix this is a pass-through so streaming
/// behavior is unchanged.
#[cfg(windows)]
pub(crate) struct StdoutStreamFilter(crate::shell::windows::CwdSentinelFilter);

#[cfg(windows)]
impl StdoutStreamFilter {
    pub(crate) fn new() -> Self {
        Self(crate::shell::windows::CwdSentinelFilter::new())
    }

    pub(crate) fn push(&mut self, data: &[u8]) -> Vec<u8> {
        self.0.push(data)
    }

    pub(crate) fn finish(&mut self) -> Vec<u8> {
        self.0.finish()
    }
}

#[cfg(not(windows))]
pub(crate) struct StdoutStreamFilter;

#[cfg(not(windows))]
impl StdoutStreamFilter {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn push(&mut self, data: &[u8]) -> Vec<u8> {
        data.to_vec()
    }

    pub(crate) fn finish(&mut self) -> Vec<u8> {
        Vec::new()
    }
}

impl ProcessGroupGuard {
    #[cfg(not(windows))]
    fn new(pgid: Option<u32>) -> Self {
        Self {
            pgid,
            job: None,
            armed: true,
        }
    }

    #[cfg(windows)]
    fn with_windows_job(job: Option<WinJobHandle>) -> Self {
        Self {
            pgid: None,
            job,
            armed: true,
        }
    }

    /// 已由调用方就地收掉整组（超时分支的 `stop_local`），Drop 不再重复发信号。
    fn disarm(&mut self) {
        self.armed = false;
    }

    /// Move the Windows Job Object out of the guard, so it can be handed to
    /// `ProcessManager::adopt` with the child it owns. Always `None` on Unix
    /// (which has no job objects; only the handoff path calls this).
    #[cfg_attr(not(windows), allow(dead_code))]
    fn take_job(&mut self) -> Option<WinJobHandle> {
        self.job.take()
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(pgid) = self.pgid {
            crate::process_group::signal_process_group(pgid, crate::process_group::SIGKILL);
        }
        if let Some(job) = &self.job {
            let _ = job.terminate(1);
        }
    }
}

/// 让 `stdout_reader` / `stderr_reader` 两个后台任务在 `call_stream` 返回
/// （正常结束、超时、取消皆然）时一定被 `abort`，避免管道 FD 与 tokio 任务泄露。
///
/// 正常路径上 `reader_wait` 先等它们收尾（读到 EOF 自然退出）；只有被孤儿子孙
/// 攥住写端、`reader_wait` 超时，或整个 future 被取消时，Drop 里的 `abort`
/// 才是唯一的回收手段。
///
/// 进程连同 reader 一起移交给 `ProcessManager`（自动转后台）时 `disarm()`：
/// 此时 reader 的生命周期归 manager 管，abort 它们会切断后台输出。
struct ReaderAbortGuard {
    stdout: tokio::task::AbortHandle,
    stderr: tokio::task::AbortHandle,
    armed: bool,
}

impl ReaderAbortGuard {
    fn new(stdout: tokio::task::AbortHandle, stderr: tokio::task::AbortHandle) -> Self {
        Self {
            stdout,
            stderr,
            armed: true,
        }
    }

    /// 已把两个 reader 任务交给 `ProcessManager`，Drop 不再 abort。
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ReaderAbortGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.stdout.abort();
        self.stderr.abort();
    }
}

pub struct BashTool {
    ctx: Arc<ToolsContext>,
    sandbox: SandboxPolicy,
    /// When present, a command that outlives its foreground wait budget is
    /// adopted by this manager instead of being killed.
    process_manager: Option<Arc<crate::ProcessManager>>,
}

impl BashTool {
    pub fn new(ctx: Arc<ToolsContext>) -> Self {
        let sandbox = SandboxPolicy::new(SandboxMode::DangerFullAccess, ctx.root(), Vec::new());
        Self {
            ctx,
            sandbox,
            process_manager: None,
        }
    }

    pub fn with_sandbox(ctx: Arc<ToolsContext>, sandbox: SandboxPolicy) -> Self {
        Self {
            ctx,
            sandbox,
            process_manager: None,
        }
    }

    /// Let a command that exceeds its foreground wait budget be handed to
    /// `manager` as a background managed process instead of being killed.
    pub fn with_process_manager(mut self, manager: Arc<crate::ProcessManager>) -> Self {
        self.process_manager = Some(manager);
        self
    }
}

/// No `deny_unknown_fields`: legacy callers still send `expected_timeout_sec`,
/// which serde ignores so their calls keep working.
#[derive(Deserialize)]
struct BashArgs {
    command: String,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    kill_on_timeout: Option<bool>,
}

/// Clamp a caller-supplied foreground wait budget into the documented range.
fn wait_budget_secs(timeout: Option<u64>) -> u64 {
    timeout
        .unwrap_or(DEFAULT_TIMEOUT)
        .clamp(MIN_TIMEOUT, MAX_TIMEOUT)
}

#[async_trait]
impl Tool for BashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        if cfg!(windows) {
            "Execute a PowerShell command via powershell.exe or pwsh.exe. Subject to blocklist. cwd persists across calls. Use PowerShell syntax and `$env:VAR` for environment variables. `timeout` is a foreground wait budget in seconds (default 60, range 1-600): when it expires the still-running command is moved to background management and the result carries `process_id` + `next_cursor` for process_read/process_kill, unless `kill_on_timeout` is true, in which case the command's entire process tree is terminated via Job Object. On cancellation the command's entire process tree is killed via Job Object, including background processes it started; for long-lived services use the managed process tools instead. Prefer combining dependent steps into a single call (e.g. `New-Item -ItemType Directory -Force foo; New-Item foo\\bar.txt; Get-ChildItem foo`) rather than splitting across turns."
        } else {
            "Execute a shell command via sh -c. Subject to blocklist. cwd persists across calls. `timeout` is a foreground wait budget in seconds (default 60, range 1-600): when it expires the still-running command is moved to background management and the result carries `process_id` + `next_cursor` for process_read/process_kill, unless `kill_on_timeout` is true, in which case the command's entire process group is terminated (SIGTERM then SIGKILL). On cancellation the command's entire process group is killed, including background processes it started; for long-lived services use the managed process tools instead. Prefer combining dependent steps with && into a single call (e.g. `mkdir -p foo && touch foo/bar.txt && ls foo`) rather than splitting across turns."
        }
    }

    fn sandbox_mode(&self) -> Option<&'static str> {
        Some(self.sandbox.mode().as_str())
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "The command to execute. Runs in the session working directory, which persists across calls (a successful standalone `cd` changes it for later calls). Every result starts with a `cwd:` line showing the directory after this command." },
                "timeout": {
                    "type": "integer",
                    "description": "Foreground wait budget in seconds (default 60, range 1-600, clamped). When it expires the still-running command is moved to background management and the result carries `process_id` + `next_cursor` (use process_read/process_kill) instead of being killed, unless `kill_on_timeout` is true.",
                    "default": DEFAULT_TIMEOUT,
                    "minimum": MIN_TIMEOUT,
                    "maximum": MAX_TIMEOUT
                },
                "kill_on_timeout": {
                    "type": "boolean",
                    "description": "Default false. When true, terminate the command's process group (SIGTERM then SIGKILL on Unix; Job Object termination on Windows) when `timeout` expires instead of moving it to background.",
                    "default": false
                }
            },
            "required": ["command"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        // `call_stream` sends ToolEvent::OutputDelta/Exit/Timeout/Truncated
        // through `tx`. For the non-streaming `call` API we don't need those
        // events (the ToolResult already carries stdout/stderr/exit), but we
        // must drain the channel or `call_stream`'s `tx.send(...).await` will
        // block once the buffer fills, deadlocking the call. We spawn a task
        // that drains the channel until `call_stream` drops its sender on
        // return, which ends the drainer cleanly.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(8);
        let drainer = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let result = self.call_stream(args, tx).await;
        // `tx` was moved into `call_stream` and is dropped when it returns,
        // so the drainer's `rx.recv().await` returns None and the task exits.
        let _ = drainer.await;
        result
    }

    async fn call_stream(
        &self,
        args: Value,
        tx: tokio::sync::mpsc::Sender<ToolEvent>,
    ) -> ToolResult {
        let args: BashArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => {
                // Never started: emit Exit so the TUI can finalize the task
                // (the agent already sent AgentEvent::ToolCall before
                // invoking us). Without this the timer would tick until
                // the turn-end cleanup aborts the task.
                let _ = tx.send(ToolEvent::Exit { code: Some(-1) }).await;
                return ToolsError::ArgsParse(e).into();
            }
        };

        let wait_secs = wait_budget_secs(args.timeout);
        let kill_on_timeout = args.kill_on_timeout.unwrap_or(false);

        tracing::info!(
            tool = "bash",
            command = %args.command,
            timeout_secs = wait_secs,
            kill_on_timeout,
            "executing"
        );

        if let Some(reason) = is_blocked(&args.command) {
            tracing::warn!(tool = "bash", reason = %reason, "command blocked");
            let _ = tx.send(ToolEvent::Exit { code: Some(-1) }).await;
            return ToolsError::CommandBlocked(reason.to_string()).into();
        }

        let cwd = self.ctx.cwd();

        let (program, command_args) = match self.sandbox.command(&args.command, &cwd) {
            Ok(command) => command,
            Err(error) => {
                let _ = tx.send(ToolEvent::Exit { code: Some(-1) }).await;
                return error.into();
            }
        };

        let session_env = self.ctx.session_env();
        let mut cmd = Command::new(program);
        cmd.args(command_args)
            .current_dir(&cwd)
            // Strip internal runtime-routing overrides inherited from a managed
            // daemon so user/agent commands (such as `cargo test`) never target
            // the host project's live daemon by accident.
            .env_remove("YI_AGENT_RUNTIME_DIR")
            .envs(session_env.iter().cloned())
            // Dropping the agent's tool future must not leave the shell running.
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Non-interactive defaults: a command that would otherwise wait on a
        // pager / prompt would burn its whole wait budget and then get moved to
        // background doing nothing. Only fill in variables neither the host nor
        // the session env already sets.
        for (key, value) in DEFAULT_NON_INTERACTIVE_ENV {
            if std::env::var_os(*key).is_none() && !session_env.iter().any(|(k, _)| k == *key) {
                cmd.env(*key, *value);
            }
        }
        // 自成进程组（pgid == 子进程 pid），与 yi-agent 隔离；Linux 上再登记
        // PR_SET_PDEATHSIG，父进程被强杀时内核直接收掉子进程。仅 Unix：Windows
        // 上 tokio 无此方法，进程树回收走 Job Object（设计 §3.5）。
        #[cfg(unix)]
        crate::process_group::configure_process_group_die_with_parent(&mut cmd);
        // Windows: spawn suspended so the child cannot run before it is in the
        // Job Object (otherwise a fast-starting tree can spawn descendants that
        // escape the job). Resumed right after `assign_child` below.
        #[cfg(windows)]
        crate::process_group::configure_tokio_no_window_suspended(&mut cmd);
        #[cfg(not(windows))]
        crate::process_group::configure_tokio_no_window(&mut cmd);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                let _ = tx.send(ToolEvent::Exit { code: Some(-1) }).await;
                return ToolsError::Io(e).into();
            }
        };

        // 必须在任何 wait() 之前抓取：Child::id() 一旦子进程被 poll 完成
        // 即返回 None（tokio 1.53.0 process/mod.rs:1216-1227）。
        // 隔离后该值同时是子进程的进程组 id，也是转后台时交给 manager 的 pid。
        let child_pid = child.id();
        // `elapsed_sec` of an adopted process counts from the real spawn, not
        // from the handoff.
        let start_time = std::time::Instant::now();

        #[cfg(windows)]
        let mut pgid_guard = {
            // Adopt the still-suspended child into its Job Object, then resume it.
            // Assignment failure or a failed resume terminates the suspended
            // child inside the helper; surface that as a spawn failure instead
            // of continuing with a dead process.
            let job = match crate::process_group::assign_suspended_child(&mut child, true) {
                Ok(job) => job,
                Err(e) => {
                    tracing::warn!(error = %e, "bash: could not adopt the suspended child into its Job Object");
                    let _ = tx.send(ToolEvent::Exit { code: Some(-1) }).await;
                    return ToolsError::Io(e).into();
                }
            };
            ProcessGroupGuard::with_windows_job(job)
        };
        #[cfg(not(windows))]
        let mut pgid_guard = ProcessGroupGuard::new(child_pid);

        // Take stdout/stderr pipes.
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");

        // Spawn reader tasks that send chunks through channels.
        let (stdout_tx, stdout_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        let (stderr_tx, stderr_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);

        let stdout_reader = tokio::spawn(async move {
            let mut stdout = stdout;
            let mut buf = [0u8; 4096];
            loop {
                match stdout.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stdout_tx.send(buf[..n].to_vec()).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let stderr_reader = tokio::spawn(async move {
            let mut stderr = stderr;
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stderr_tx.send(buf[..n].to_vec()).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        // 两个 reader 任务由本守卫兜底 abort：下面无论是正常返回、超时还是
        // future 被取消，它们都不会带着管道 FD 泄露出去。
        let mut reader_guard =
            ReaderAbortGuard::new(stdout_reader.abort_handle(), stderr_reader.abort_handle());
        // Both reader handles are `Option` because the handoff path moves them
        // into `ProcessAdoptRequest`; after that the manager owns them.
        let mut stdout_reader = Some(stdout_reader);
        let mut stderr_reader = Some(stderr_reader);

        // State for the main select loop.
        let mut stdout_buf: Vec<u8> = Vec::new();
        // Filtered stdout bytes already shown to the user, seeded into the
        // manager on handoff (raw `stdout_buf` may still hold a Windows cwd
        // sentinel, which must not leak into the background record).
        let mut filtered_stdout_buf: Vec<u8> = Vec::new();
        let mut stderr_buf: Vec<u8> = Vec::new();
        let mut stdout_truncated = false;
        let mut stderr_truncated = false;
        let mut stdout_skipped: usize = 0;
        let mut stderr_skipped: usize = 0;
        let mut timed_out = false;
        let mut stdout_decoder = Utf8StreamDecoder::new();
        let mut stderr_decoder = Utf8StreamDecoder::new();

        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_secs(wait_secs))
            .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(MAX_TIMEOUT));

        // Track whether each reader channel is still open (and, for the
        // filter, whether it still belongs to this call). The handoff path
        // takes the filter, both receivers and both reader handles; a refused
        // handoff leaves them `None` (they were dropped inside the manager)
        // and the post-loop code naturally skips every step that needs them.
        let mut stdout_rx = Some(stdout_rx);
        let mut stderr_rx = Some(stderr_rx);
        let mut stdout_stream_filter = Some(StdoutStreamFilter::new());

        // The loop only decides *why* the foreground wait ended. `child` is
        // mutably borrowed by the `child.wait()` branch, so it cannot be moved
        // into a `ProcessAdoptRequest` (nor passed to `stop_local`) until the
        // select's borrow has ended.
        enum ForegroundEnd {
            Exited(Option<i32>),
            BudgetExpired,
        }

        let loop_end = loop {
            // Build the select branches conditionally using Option<Receiver>.
            let stdout_recv = async {
                if let Some(rx) = stdout_rx.as_mut() {
                    rx.recv().await
                } else {
                    std::future::pending::<Option<Vec<u8>>>().await
                }
            };
            let stderr_recv = async {
                if let Some(rx) = stderr_rx.as_mut() {
                    rx.recv().await
                } else {
                    std::future::pending::<Option<Vec<u8>>>().await
                }
            };

            tokio::select! {
                biased;

                // The deadline is polled FIRST: with `biased` a command that
                // prints continuously keeps `stdout_recv` ready on every
                // iteration, so any branch after it could starve the budget
                // forever.
                _ = tokio::time::sleep_until(deadline) => {
                    break ForegroundEnd::BudgetExpired;
                }

                chunk = stdout_recv => {
                    match chunk {
                        Some(data) => {
                            let streamed = push_stdout_filter(&mut stdout_stream_filter, &data);
                            append_filtered_capped(&mut filtered_stdout_buf, &streamed);
                            let text = stdout_decoder.push(&streamed);
                            if !text.is_empty() {
                                let _ = tx.send(ToolEvent::OutputDelta {
                                    stream: OutputStream::Stdout,
                                    text,
                                }).await;
                            }

                            let was_truncated = stdout_truncated;
                            append_with_truncation(
                                &mut stdout_buf,
                                &mut stdout_truncated,
                                &mut stdout_skipped,
                                &data,
                            );
                            if !was_truncated && stdout_truncated {
                                let _ = tx.send(ToolEvent::Truncated {
                                    stream: OutputStream::Stdout,
                                    skipped_bytes: stdout_skipped,
                                }).await;
                            }
                        }
                        None => {
                            stdout_rx = None;
                        }
                    }
                }

                chunk = stderr_recv => {
                    match chunk {
                        Some(data) => {
                            let text = stderr_decoder.push(&data);
                            if !text.is_empty() {
                                let _ = tx.send(ToolEvent::OutputDelta {
                                    stream: OutputStream::Stderr,
                                    text,
                                }).await;
                            }

                            let was_truncated = stderr_truncated;
                            append_with_truncation(
                                &mut stderr_buf,
                                &mut stderr_truncated,
                                &mut stderr_skipped,
                                &data,
                            );
                            if !was_truncated && stderr_truncated {
                                let _ = tx.send(ToolEvent::Truncated {
                                    stream: OutputStream::Stderr,
                                    skipped_bytes: stderr_skipped,
                                }).await;
                            }
                        }
                        None => {
                            stderr_rx = None;
                        }
                    }
                }

                status = child.wait() => {
                    break ForegroundEnd::Exited(status.ok().and_then(|status| status.code()));
                }
            }
        };

        // Reason the handoff was refused (if one was attempted), reported in
        // the timeout error so the caller can tell "no manager" from "manager
        // said no".
        let mut adopt_err: Option<String> = None;

        let exit_code = match loop_end {
            ForegroundEnd::Exited(code) => code,
            ForegroundEnd::BudgetExpired => {
                // Prefer handing the still-running command to the manager over
                // killing it: it is often just slow (a big build, a test suite)
                // and moving it to background loses nothing.
                if !kill_on_timeout && let Some(manager) = &self.process_manager {
                    let request = ProcessAdoptRequest {
                        command: args.command.clone(),
                        cwd: cwd.clone(),
                        pid: child_pid,
                        child,
                        #[cfg(windows)]
                        job: pgid_guard.take_job(),
                        start_time,
                        initial_stdout: std::mem::take(&mut filtered_stdout_buf),
                        initial_stderr: stderr_buf.clone(),
                        stdout_rx: stdout_rx.take(),
                        stderr_rx: stderr_rx.take(),
                        stdout_filter: stdout_stream_filter
                            .take()
                            .expect("stdout filter is Some until the handoff"),
                        stdout_reader: stdout_reader
                            .take()
                            .expect("stdout reader is Some until the handoff"),
                        stderr_reader: stderr_reader
                            .take()
                            .expect("stderr reader is Some until the handoff"),
                        on_exit: OnExitPolicy::Kill,
                        prevent_idle_sleep: false,
                    };
                    match manager.adopt(request) {
                        Ok(adopted) => {
                            // The manager owns the child, its group, the
                            // readers and the filter now: none of our guards
                            // may touch them.
                            pgid_guard.disarm();
                            reader_guard.disarm();
                            // Flush decoder tails so the foreground prefix
                            // shown here matches what was streamed.
                            for (stream, tail) in [
                                (OutputStream::Stdout, stdout_decoder.finish()),
                                (OutputStream::Stderr, stderr_decoder.finish()),
                            ] {
                                if !tail.is_empty() {
                                    let _ = tx
                                        .send(ToolEvent::OutputDelta { stream, text: tail })
                                        .await;
                                }
                            }
                            // No `ToolEvent::Timeout` / `ToolEvent::Exit` on
                            // this path: consumers treat an `is_error == false`
                            // result with no prior timeout/exit as completed.
                            let (stdout_text, _) =
                                platform_output_text(&stdout_buf, stdout_truncated, stdout_skipped);
                            let stderr_text =
                                format_truncated(&stderr_buf, stderr_truncated, stderr_skipped);
                            return ToolResult::text(format!(
                                "cwd: {}\nstatus: running (moved to background after {}s)\nprocess_id: {}\nnext_cursor: {}\nhint: Command is still running in the background. Use process_read(process_id=\"{}\", cursor={}, wait_sec=30) to wait for more output or completion, or process_kill(process_id=\"{}\") to stop it.\nstdout:\n{}\nstderr:\n{}",
                                cwd.display(),
                                wait_secs,
                                adopted.process_id,
                                adopted.next_cursor,
                                adopted.process_id,
                                adopted.next_cursor,
                                adopted.process_id,
                                stdout_text,
                                stderr_text,
                            ));
                        }
                        Err(err) => {
                            // The manager gave every handle back: reclaim them
                            // and fall through to terminating the group. The
                            // receivers and the stream filter went with the
                            // request, so those locals stay `None` (type-level:
                            // nothing below can use them on this path).
                            child = err.child;
                            #[cfg(windows)]
                            {
                                pgid_guard.job = err.job;
                            }
                            stdout_reader = Some(err.stdout_reader);
                            stderr_reader = Some(err.stderr_reader);
                            adopt_err = Some(err.reason);
                        }
                    }
                }
                // `kill_on_timeout`, no manager, or a refused handoff: stop the
                // whole group. Background grandchildren (`sh -c 'while :; do
                // :; done' &`) would otherwise be orphaned and keep burning CPU.
                stop_local(&mut child, pgid_guard.job.as_ref(), child_pid).await;
                let _ = tx.send(ToolEvent::Timeout).await;
                timed_out = true;
                pgid_guard.disarm();
                None
            }
        };

        // 调用结束即收掉整个进程组（终止分支已在上面就地收过并 disarm，Drop 是
        // 无操作；正常退出与取消都靠这里的 Drop 收组）。**必须在 `reader_wait`
        // 之前显式 drop**：后台子孙若继承着 stdout/stderr 管道写端，只有先杀掉
        // 它们，reader 才会看到 EOF 干净收尾，而不是等到 READER_DRAIN_TIMEOUT。
        //
        // 需要跨调用长期存活的后台服务请用 `process_start`（受管进程由它自己的
        // 生命周期管理），普通 `bash` 调用不再保留 `nohup ... &` 这类逃逸进程。
        drop(pgid_guard);

        // Wait for the reader tasks to finish so we have all stdout/stderr
        // chunks. The process has exited (or was killed) so the pipes will
        // return EOF. Without this we could lose trailing chunks that were
        // still in flight when the select loop broke on child.wait().
        //
        // However, if an orphaned subprocess inherited the pipe FDs (common
        // with `sleep 30 &`, `nohup`, daemons), the reader tasks will never
        // see EOF even though the main child has exited. The raw `.await`
        // would block forever, hanging call_stream → join_all → Done event
        // → TUI shows frozen decode + ticking bash timer forever.
        //
        // Fix: bound the wait by READER_DRAIN_TIMEOUT. If the readers don't
        // finish by then, an orphan is holding the pipe — give up and drain
        // what we have via try_recv below.
        let reader_wait = tokio::time::timeout(READER_DRAIN_TIMEOUT, async {
            if let Some(reader) = stdout_reader.take() {
                let _ = reader.await;
            }
            if let Some(reader) = stderr_reader.take() {
                let _ = reader.await;
            }
        })
        .await;
        if reader_wait.is_err() {
            tracing::warn!(
                reader_drain_secs = READER_DRAIN_TIMEOUT.as_secs(),
                "bash: reader tasks did not finish within the drain timeout after child exited — \
                 orphaned subprocess is holding the pipe; draining available output"
            );
        }

        // Drain everything the readers already handed to the channels.
        //
        // Awaiting the readers only proves they finished *sending*; the chunks they
        // sent may still be queued. The select loop stops as soon as the child's
        // exit resolves, and an exit and the last chunk of stdout arrive in the same
        // epoll round -- so without this pass `echo hello` can exit 0 with an empty
        // buffer. That is not a timing nicety: it dropped real output.
        if let Some(rx) = stdout_rx.as_mut() {
            while let Ok(data) = rx.try_recv() {
                let streamed = push_stdout_filter(&mut stdout_stream_filter, &data);
                append_filtered_capped(&mut filtered_stdout_buf, &streamed);
                let text = stdout_decoder.push(&streamed);
                if !text.is_empty() {
                    let _ = tx
                        .send(ToolEvent::OutputDelta {
                            stream: OutputStream::Stdout,
                            text,
                        })
                        .await;
                }
                let was_truncated = stdout_truncated;
                append_with_truncation(
                    &mut stdout_buf,
                    &mut stdout_truncated,
                    &mut stdout_skipped,
                    &data,
                );
                if !was_truncated && stdout_truncated {
                    let _ = tx
                        .send(ToolEvent::Truncated {
                            stream: OutputStream::Stdout,
                            skipped_bytes: stdout_skipped,
                        })
                        .await;
                }
            }
        }
        if let Some(rx) = stderr_rx.as_mut() {
            while let Ok(data) = rx.try_recv() {
                let text = stderr_decoder.push(&data);
                if !text.is_empty() {
                    let _ = tx
                        .send(ToolEvent::OutputDelta {
                            stream: OutputStream::Stderr,
                            text,
                        })
                        .await;
                }
                let was_truncated = stderr_truncated;
                append_with_truncation(
                    &mut stderr_buf,
                    &mut stderr_truncated,
                    &mut stderr_skipped,
                    &data,
                );
                if !was_truncated && stderr_truncated {
                    let _ = tx
                        .send(ToolEvent::Truncated {
                            stream: OutputStream::Stderr,
                            skipped_bytes: stderr_skipped,
                        })
                        .await;
                }
            }
        }

        // Flush any withheld non-sentinel stdout remainder before Exit, then
        // flush decoder tails (incomplete UTF-8 at EOF becomes U+FFFD).
        // `None` only after a refused handoff, where the filter went with the
        // request and is gone.
        if let Some(filter) = stdout_stream_filter.as_mut() {
            let flushed = filter.finish();
            let flushed_text = stdout_decoder.push(&flushed);
            if !flushed_text.is_empty() {
                let _ = tx
                    .send(ToolEvent::OutputDelta {
                        stream: OutputStream::Stdout,
                        text: flushed_text,
                    })
                    .await;
            }
        }
        for (stream, tail) in [
            (OutputStream::Stdout, stdout_decoder.finish()),
            (OutputStream::Stderr, stderr_decoder.finish()),
        ] {
            if !tail.is_empty() {
                let _ = tx.send(ToolEvent::OutputDelta { stream, text: tail }).await;
            }
        }

        // Emit Exit event.
        let _ = tx.send(ToolEvent::Exit { code: exit_code }).await;

        // Build the result text. The buffer was already capped at
        // MAX_OUTPUT_BYTES by `append_with_truncation`; the `*_truncated`
        // flag + `*_skipped` count carry the information `format_truncated`
        // needs to build the prefix. The buffer length alone can't tell us
        // whether truncation happened (it is exactly at the cap, not above
        // it).
        let (stdout_text, sentinel_cwd) =
            platform_output_text(&stdout_buf, stdout_truncated, stdout_skipped);
        let stderr_text = format_truncated(&stderr_buf, stderr_truncated, stderr_skipped);

        if timed_out {
            let mut header = format!(
                "cwd: {}\ncommand timeout after {}s",
                cwd.display(),
                wait_secs
            );
            if let Some(reason) = &adopt_err {
                header.push_str(&format!("\ncould not move to background: {reason}"));
            }
            ToolResult::error(format!(
                "{header}\nstdout:\n{stdout_text}\nstderr:\n{stderr_text}"
            ))
        } else {
            let exit = exit_code.unwrap_or(-1);
            // Windows reports the real cwd through the PowerShell sentinel;
            // Unix relies on parsing a standalone `cd`. Only a successful
            // command may move the persistent session cwd.
            if exit == 0 {
                if let Some(new_cwd) = sentinel_cwd {
                    if crate::shell::windows::is_valid_filesystem_cwd(&new_cwd) {
                        self.ctx.set_cwd(new_cwd);
                    } else {
                        tracing::warn!(
                            path = %new_cwd.display(),
                            "ignoring non-filesystem cwd from shell sentinel"
                        );
                    }
                } else {
                    // Legacy fallback: parse a standalone `cd <dir>` from the
                    // command. Unix-only — Windows reports cwd via the sentinel
                    // (which is now suppressed for non-FileSystem providers), so
                    // falling back to regex parsing there would let `cd Env:\`
                    // brick the session cwd.
                    #[cfg(not(windows))]
                    if let Some(new_cwd) = parse_standalone_cd_target(&args.command, &cwd) {
                        self.ctx.set_cwd(new_cwd);
                    }
                }
            }
            ToolResult::text(format!(
                "cwd: {}\nexit: {}\nstdout:\n{}\nstderr:\n{}",
                self.ctx.cwd().display(),
                exit,
                stdout_text,
                stderr_text,
            ))
        }
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Builtin,
            requires_confirmation: true,
            read_only: false,
            version: None,
        }
    }
}

/// Stops the whole process group of a locally spawned child.
///
/// The group signal reaches grandchildren; the wait reaps the leader. A signal to
/// the leader alone would leave a backgrounded `sh -c 'while :; do :; done' &`
/// orphaned and burning CPU.
///
/// Unix escalates gently, mirroring `ManagedProcess::terminate`: `SIGTERM` to
/// the group, wait up to [`KILL_GRACE`] for the leader to be reaped and the
/// group to drain, then `SIGKILL` the group (plus the leader directly) and
/// wait up to [`KILL_REAP_WAIT`]. A command that traps `SIGTERM` gets to run
/// its handler. Windows terminates the Job Object (or `taskkill /T` when no
/// job could be created) and then the direct child.
async fn stop_local(
    child: &mut tokio::process::Child,
    job: Option<&WinJobHandle>,
    pid: Option<u32>,
) {
    #[cfg(windows)]
    {
        match job {
            Some(job) => {
                let _ = job.terminate(1);
            }
            None => {
                // No Job Object could own the tree; `taskkill /T` is the
                // fallback that still reaps grandchildren before we kill the
                // direct child. Await it instead of running `.status()`
                // synchronously: a blocking `taskkill` would stall a Tokio
                // worker thread for the duration of the kill.
                if let Some(pid) = pid {
                    crate::process_group::terminate_process_tree_fallback_async(pid).await;
                }
            }
        }
        // Job Object creation/assignment can fail (e.g. inside a restricted
        // host job); `signal_process_group` is a no-op on Windows, so kill the
        // direct child explicitly or the timeout branch hangs forever.
        let _ = child.start_kill();
        if let Some(pid) = pid {
            local_group_drained(child, pid, job, KILL_REAP_WAIT).await;
        } else {
            let _ = child.wait().await;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = job;
        match pid {
            Some(pid) => {
                crate::process_group::signal_process_group(pid, libc::SIGTERM);
                if local_group_drained(child, pid, None, KILL_GRACE).await {
                    return;
                }
                // Grace expired: take the whole group, including grandchildren
                // that ignore SIGTERM. The extra `start_kill()` covers a
                // leader whose group signal landed nowhere.
                crate::process_group::signal_process_group(pid, crate::process_group::SIGKILL);
                let _ = child.start_kill();
                local_group_drained(child, pid, None, KILL_REAP_WAIT).await;
            }
            None => {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
    }
}

/// Push a raw stdout chunk through the cwd-sentinel filter while it still
/// belongs to this call. `None` only happens after a refused handoff (the
/// filter went with the request), where the bytes pass through untouched.
fn push_stdout_filter(filter: &mut Option<StdoutStreamFilter>, data: &[u8]) -> Vec<u8> {
    match filter.as_mut() {
        Some(filter) => filter.push(data),
        None => data.to_vec(),
    }
}

/// Append filtered stdout to the handoff seed buffer, capped at
/// [`DEFAULT_STREAM_CAP_BYTES`] (the ring buffer cap of a managed process).
/// Once at the cap further bytes are dropped: the seed only carries what the
/// foreground already showed.
fn append_filtered_capped(buf: &mut Vec<u8>, data: &[u8]) {
    if buf.len() >= DEFAULT_STREAM_CAP_BYTES {
        return;
    }
    let room = DEFAULT_STREAM_CAP_BYTES - buf.len();
    let take = data.len().min(room);
    buf.extend_from_slice(&data[..take]);
}

/// Render stdout for the result and, on Windows, strip the trailing cwd
/// sentinel line and return its path.
#[cfg(windows)]
fn platform_output_text(
    bytes: &[u8],
    truncated: bool,
    skipped: usize,
) -> (String, Option<std::path::PathBuf>) {
    let raw = format_truncated(bytes, truncated, skipped);
    crate::shell::windows::extract_cwd_sentinel(&raw)
}

#[cfg(not(windows))]
fn platform_output_text(
    bytes: &[u8],
    truncated: bool,
    skipped: usize,
) -> (String, Option<std::path::PathBuf>) {
    (format_truncated(bytes, truncated, skipped), None)
}

/// Format the captured output for the ToolResult. If `truncated` is true,
/// `append_with_truncation` already capped `bytes` at MAX_OUTPUT_BYTES and
/// `skipped` carries the total bytes dropped from the front. We prepend a
/// human-readable prefix; otherwise we return the bytes verbatim.
fn format_truncated(bytes: &[u8], truncated: bool, skipped: usize) -> String {
    if truncated {
        format!(
            "[truncated: showed last 100KB of {}B]\n{}",
            skipped + bytes.len(),
            String::from_utf8_lossy(bytes)
        )
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Append data to the buffer with truncation at MAX_OUTPUT_BYTES.
/// Once the buffer exceeds the limit, we keep only the last MAX_OUTPUT_BYTES
/// and track total skipped bytes for the Truncated event.
fn append_with_truncation(
    buf: &mut Vec<u8>,
    truncated: &mut bool,
    skipped: &mut usize,
    data: &[u8],
) {
    if *truncated {
        // Already truncated: append data, then trim to keep only last MAX_OUTPUT_BYTES.
        buf.extend_from_slice(data);
        if buf.len() > MAX_OUTPUT_BYTES {
            let excess = buf.len() - MAX_OUTPUT_BYTES;
            let start = snap_to_char_boundary(buf, excess);
            *skipped += start;
            buf.drain(..start);
        }
    } else if buf.len() + data.len() > MAX_OUTPUT_BYTES {
        // Crossing the threshold for the first time.
        buf.extend_from_slice(data);
        let start = snap_to_char_boundary(buf, buf.len() - MAX_OUTPUT_BYTES);
        *skipped = start;
        *truncated = true;
        buf.drain(..start);
    } else {
        buf.extend_from_slice(data);
    }
}

/// Move `offset` forward to the next UTF-8 character boundary so a truncation
/// drain never starts in the middle of a multi-byte code point.
fn snap_to_char_boundary(buf: &[u8], offset: usize) -> usize {
    let mut start = offset.min(buf.len());
    while start < buf.len() && (buf[start] & 0b1100_0000) == 0b1000_0000 {
        start += 1;
    }
    start
}

/// Parse the last `cd <dir>` target from a command string.
/// Returns None if there's no cd command.
///
/// Unix-only: Windows determines cwd through the PowerShell sentinel instead.
#[cfg(not(windows))]
fn parse_standalone_cd_target(
    cmd: &str,
    current_cwd: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let re = regex::Regex::new(r"^\s*cd\s+(\S+)\s*$").unwrap();
    re.captures(cmd).map(|cap| {
        let target = cap[1].trim_matches(|c| c == '"' || c == '\'');
        let target_path = std::path::PathBuf::from(&target);
        if target_path.is_absolute() {
            target_path
        } else {
            current_cwd.join(target_path)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn make_tool(tmp: &TempDir) -> BashTool {
        BashTool::new(Arc::new(ToolsContext::new(tmp.path().to_path_buf())))
    }

    fn text_result(result: &ToolResult) -> &str {
        match &result.content[0] {
            yi_agent_core::ContentBlock::Text(text) => text,
            _ => panic!("expected a text result"),
        }
    }

    /// Value of the first line that starts with `key` (e.g. `"process_id: "`).
    fn field_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
        text.lines().find_map(|line| line.strip_prefix(key))
    }

    /// Compare two filesystem paths for equality across platforms.
    ///
    /// On Windows, PowerShell may report an expanded long path (or differing
    /// drive-letter case) when `%TEMP%` itself uses an 8.3 short name; strip
    /// verbatim prefixes and canonicalize before comparing. On Unix compare
    /// the exact strings.
    fn paths_equal(actual: &std::path::Path, expected: &std::path::Path) -> bool {
        #[cfg(windows)]
        {
            let normalize = |path: &std::path::Path| {
                let stripped = crate::fs::path_util::strip_verbatim_prefix(path);
                stripped
                    .canonicalize()
                    .unwrap_or(stripped)
                    .to_string_lossy()
                    .into_owned()
            };
            normalize(actual).eq_ignore_ascii_case(&normalize(expected))
        }
        #[cfg(not(windows))]
        {
            actual == expected
        }
    }

    /// Assert the leading `cwd:` line of a tool result names `expected`.
    fn assert_cwd_equals(text: &str, expected: &std::path::Path) {
        let cwd_line = text.lines().next().unwrap_or_default();
        let actual = cwd_line
            .strip_prefix("cwd: ")
            .unwrap_or_else(|| panic!("result must lead with a `cwd:` line, got: {text}"));
        assert!(
            paths_equal(std::path::Path::new(actual), expected),
            "cwd line must be {:?}, got: {text}",
            expected.display()
        );
    }

    #[tokio::test]
    async fn bash_echo() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"command": "echo hello"}))
            .await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("exit: 0"));
            assert!(s.contains("hello"));
        } else {
            panic!("expected text block");
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn workspace_sandbox_allows_workspace_writes_and_denies_other_writes() {
        let workspace = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let ctx = Arc::new(ToolsContext::new(workspace.path().to_path_buf()));
        let sandbox = SandboxPolicy::new(SandboxMode::WorkspaceWrite, workspace.path(), vec![]);
        let tool = BashTool::with_sandbox(ctx, sandbox);

        let inside = tool
            .call(serde_json::json!({"command": "touch allowed.txt"}))
            .await;
        assert!(!inside.is_error);
        assert!(workspace.path().join("allowed.txt").exists());

        let denied_path = outside.path().join("denied.txt");
        let denied = tool
            .call(serde_json::json!({"command": format!("touch {}", denied_path.display())}))
            .await;
        assert!(!denied.is_error);
        assert!(
            !denied_path.exists(),
            "sandbox must deny writes outside workspace"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn read_only_sandbox_denies_workspace_writes() {
        let workspace = TempDir::new().unwrap();
        let ctx = Arc::new(ToolsContext::new(workspace.path().to_path_buf()));
        let sandbox = SandboxPolicy::new(SandboxMode::ReadOnly, workspace.path(), vec![]);
        let tool = BashTool::with_sandbox(ctx, sandbox);

        let result = tool
            .call(serde_json::json!({"command": "touch denied.txt"}))
            .await;
        assert!(!result.is_error);
        assert!(!workspace.path().join("denied.txt").exists());
    }

    #[tokio::test]
    async fn bash_nonzero_exit() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"command": "exit 1"})).await;
        assert!(!result.is_error); // errors are data, not ToolResult::is_error
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("exit: 1"));
        } else {
            panic!("expected text block");
        }
    }

    #[tokio::test]
    async fn bash_stderr_captured() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let command = if cfg!(windows) {
            "[Console]::Error.WriteLine('err')"
        } else {
            "echo err >&2"
        };
        let result = tool.call(serde_json::json!({ "command": command })).await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("err"));
        } else {
            panic!("expected text block");
        }
    }

    #[tokio::test]
    async fn bash_cwd_persists() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("subdir")).unwrap();
        let tool = make_tool(&tmp);
        // First call: cd into subdir
        tool.call(serde_json::json!({"command": "cd subdir"})).await;
        // Second call: pwd should show subdir
        let result = tool.call(serde_json::json!({"command": "pwd"})).await;
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("subdir"));
        } else {
            panic!("expected text block");
        }
    }

    #[tokio::test]
    async fn bash_failed_conditional_cd_does_not_persist_cwd() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("subdir")).unwrap();
        let tool = make_tool(&tmp);

        // Conditional cd that must not run. PowerShell 5.1 has no `&&`, so the
        // Windows form uses an if-block that never executes; both must leave
        // the cwd untouched.
        let command = if cfg!(windows) {
            "if ($false) { Set-Location subdir }"
        } else {
            "false && cd subdir"
        };
        let result = tool.call(serde_json::json!({ "command": command })).await;
        assert!(!result.is_error);

        let result = tool.call(serde_json::json!({"command": "pwd"})).await;
        let yi_agent_core::ContentBlock::Text(output) = &result.content[0] else {
            panic!("expected text output");
        };
        assert_cwd_equals(output, tmp.path());
        assert!(!output.contains("subdir"));
    }

    #[tokio::test]
    async fn failed_command_does_not_persist_cwd() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("subdir")).unwrap();
        let tool = make_tool(&tmp);

        // On Windows the sentinel still reports `subdir`, but the non-zero
        // exit must reject the cwd update.
        let command = if cfg!(windows) {
            "Set-Location subdir; exit 3"
        } else {
            "cd subdir; exit 3"
        };
        let result = tool.call(serde_json::json!({ "command": command })).await;
        assert!(!result.is_error);
        assert!(text_result(&result).contains("exit: 3"));

        let pwd_command = if cfg!(windows) { "Get-Location" } else { "pwd" };
        let after = tool
            .call(serde_json::json!({ "command": pwd_command }))
            .await;
        let output = text_result(&after);
        assert_cwd_equals(output, tmp.path());
        assert!(!output.contains("subdir"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_bash_call_stops_the_child_process() {
        let tmp = TempDir::new().unwrap();
        let pid_file = tmp.path().join("child.pid");
        let marker = tmp.path().join("should-not-exist");
        let tool = Arc::new(make_tool(&tmp));
        // 先同步写出自身 pid，再长睡，最后才 touch：给出确定的观察点，
        // 且「是否被杀」可由 pid 存活直接判定。
        let command = format!(
            "echo $$ > {}; sleep 30; touch {}",
            pid_file.display(),
            marker.display()
        );

        let task = tokio::spawn({
            let tool = tool.clone();
            async move { tool.call(serde_json::json!({"command": command})).await }
        });

        // 等子进程真的起来（写出 pid）再取消。原先固定睡 50ms 是**竞态**：满载下
        // 这个 timer 会迟到，命令可能已经跑完（marker 已写出）才 abort，于是一次
        // 本该过的用例误报。先确认「已启动」，abort 才确实是在测「取消会杀掉它」。
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !pid_file.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap_or_default()
            .trim()
            .parse()
            .expect("child must have started and written its pid before we cancel it");

        task.abort();
        let _ = task.await;

        // 取消必须杀掉子进程：有界等待它消失（满载下 SIGKILL 的回收也可能稍晚）。
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while pid_alive(pid) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !pid_alive(pid),
            "cancelled tool call must kill the child (pid {pid} still alive)"
        );
        // 子进程既亡，其后半段（touch）不可能执行。
        assert!(
            !marker.exists(),
            "child process outlived cancelled tool call"
        );
    }

    #[tokio::test]
    async fn bash_timeout_kills() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let command = if cfg!(windows) {
            "Start-Sleep -Seconds 10"
        } else {
            "sleep 10"
        };
        let result = tool
            .call(serde_json::json!({
                "command": command,
                "timeout": 1
            }))
            .await;
        assert!(result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("timeout"));
        } else {
            panic!("expected text block");
        }
    }

    #[tokio::test]
    async fn bash_blocklist_rm_rf() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"command": "rm -rf /"})).await;
        assert!(result.is_error);
    }

    /// Regression: when the bash tool early-returns on a blocked command
    /// (or arg-parse / spawn error), it must still emit `ToolEvent::Exit`
    /// so downstream consumers (the TUI task registry) can finalize the
    /// task. Without this the status-bar timer ticks forever waiting for a
    /// ToolExit that never arrives.
    #[tokio::test]
    async fn bash_error_paths_emit_exit() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);

        // Blocked command path.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(8);
        let _ = tool
            .call_stream(serde_json::json!({"command": "rm -rf /"}), tx)
            .await;
        let mut saw_exit = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, ToolEvent::Exit { .. }) {
                saw_exit = true;
            }
        }
        assert!(
            saw_exit,
            "blocked command should still emit ToolEvent::Exit"
        );

        // Arg-parse error path (missing `command` field).
        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(8);
        let _ = tool
            .call_stream(serde_json::json!({"timeout": 1}), tx)
            .await;
        let mut saw_exit = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, ToolEvent::Exit { .. }) {
                saw_exit = true;
            }
        }
        assert!(
            saw_exit,
            "arg-parse error should still emit ToolEvent::Exit"
        );
    }

    #[tokio::test]
    async fn bash_blocklist_fork_bomb() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"command": ":(){ :|:& };:"}))
            .await;
        assert!(result.is_error);
    }

    #[tokio::test]
    async fn bash_output_truncated() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        // Generate ~200KB output
        let command = if cfg!(windows) {
            // 20000 lines of "hello\r\n" ~= 140KB, past the 100KB cap.
            "for ($i = 0; $i -lt 20000; $i++) { Write-Output 'hello' }"
        } else {
            "yes hello | head -c 200000"
        };
        let result = tool.call(serde_json::json!({ "command": command })).await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("[truncated:"));
        } else {
            panic!("expected text block");
        }
    }

    #[cfg(unix)]
    #[test]
    fn parse_standalone_cd_target_matrix() {
        let cwd = std::path::Path::new("/root");
        assert_eq!(
            parse_standalone_cd_target("cd foo", cwd),
            Some(std::path::PathBuf::from("/root/foo")),
            "relative cd resolves against cwd"
        );
        assert_eq!(
            parse_standalone_cd_target("cd /abs/path", cwd),
            Some(std::path::PathBuf::from("/abs/path")),
            "absolute cd stays absolute"
        );
        assert!(
            parse_standalone_cd_target("cd foo && cd bar", cwd).is_none(),
            "compound command must not be treated as standalone cd"
        );
        assert!(
            parse_standalone_cd_target("ls -la", cwd).is_none(),
            "non-cd command yields none"
        );
    }

    #[test]
    fn bash_description_guides_platform_appropriate_syntax() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let desc = tool.description();
        if cfg!(windows) {
            assert!(
                desc.contains("PowerShell"),
                "Windows description must name PowerShell, got: {desc}"
            );
            assert!(
                desc.contains("$env:"),
                "Windows description must show $env:VAR syntax, got: {desc}"
            );
            assert!(
                !desc.contains("&&"),
                "Windows description must not teach POSIX &&, got: {desc}"
            );
        } else {
            assert!(
                desc.contains("&&"),
                "description should guide combining dependent steps with &&, got: {desc}"
            );
            assert!(
                desc.contains("sh -c"),
                "Unix description must name sh -c, got: {desc}"
            );
        }
    }

    /// Regression: when the main bash process exits but an orphaned
    /// subprocess inherits the stdout/stderr pipes (common with
    /// backgrounded processes, daemons, or `nohup`), the reader tasks
    /// block forever waiting for EOF. The `call_stream` must not hang
    /// indefinitely — it should return within a bounded time after the
    /// main child exits.
    ///
    /// Before the fix, lines 323-324 (`let _ = stdout_reader.await`)
    /// blocked forever because the orphan keeps the pipe open, so the
    /// reader never sees EOF. This caused the agent's ACT phase to hang
    /// (join_all never completes), the Done event to never fire, and
    /// the TUI to show a frozen decode counter + ticking bash timer
    /// until the user manually cancelled.
    #[cfg(unix)]
    #[tokio::test]
    async fn bash_orphan_subprocess_does_not_hang_call_stream() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);

        // Spawn a command that backgrounds a long-running child which
        // inherits stdout/stderr, then exits immediately. The orphan
        // keeps the pipes open so the reader tasks never see EOF.
        //
        // `sleep 30 &` backgrounds a child; `exit 0` exits the main
        // shell. The orphan holds the pipe FDs for 30s.
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            tool.call_stream(
                serde_json::json!({
                    "command": "sleep 30 & exit 0",
                    "timeout": 5
                }),
                tokio::sync::mpsc::channel::<ToolEvent>(8).0,
            ),
        )
        .await;

        // If call_stream hangs forever (the bug), this timeout fires
        // and the test fails with "elapsed".
        let result = result.expect(
            "call_stream hung forever — reader await blocked on orphan-held pipe \
             (no timeout on stdout_reader/stderr_reader after child exits)",
        );
        // Should have completed successfully (exit 0).
        assert!(
            !result.is_error,
            "expected success (exit 0), got error: {:?}",
            result.content
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_child_runs_in_its_own_process_group() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);

        // 子进程打印自身 pgid 与 pid；隔离后应相等（自任组长）。
        let result = tool
            .call(serde_json::json!({
                "command": "echo \"pgid=$(ps -o pgid= -p $$ | tr -d ' ') pid=$$\""
            }))
            .await;
        assert!(!result.is_error);

        let text = match &result.content[0] {
            yi_agent_core::ContentBlock::Text(s) => s.clone(),
            _ => panic!("expected text block"),
        };
        let pgid: i32 = text
            .split("pgid=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let pid: i32 = text
            .split("pid=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(pgid, pid, "child should lead its own process group");

        // 且不与测试进程（即模拟的 yi-agent）同组。
        let own = unsafe { libc::getpgid(0) };
        assert_ne!(pgid, own, "child must not share the caller's group");
    }

    #[cfg(unix)]
    /// 进程组 `pgid` 是否仍存在（至少还有一个成员）。
    ///
    /// 用 `kill(pgid, 0)` 探测，避免 `ps` 全文扫描的自匹配与竞态。
    fn group_still_alive(pgid: i32) -> bool {
        unsafe { libc::kill(-pgid, 0) == 0 }
    }

    #[cfg(unix)]
    /// 进程 `pid` 是否仍存在。`kill(pid, 0)` 探测：`EPERM` 也算存在（无权限≠不存在），
    /// 只有 `ESRCH` 才是真的没了。
    fn pid_alive(pid: i32) -> bool {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_timeout_kills_the_whole_process_group() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);

        // 命令把自身 pgid 写入文件，便于测试精确探测该组是否仍存活。
        let pgid_file = tmp.path().join("pgid.txt");
        let cmd = format!(
            "ps -o pgid= -p $$ | tr -d ' ' > {}; sh -c 'while :; do :; done' & sleep 30",
            pgid_file.display()
        );
        let result = tool
            .call(serde_json::json!({
                "command": cmd,
                "timeout": 1
            }))
            .await;
        assert!(result.is_error, "should report timeout");

        let pgid: i32 = std::fs::read_to_string(&pgid_file)
            .expect("command wrote its pgid")
            .trim()
            .parse()
            .expect("pgid is numeric");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !group_still_alive(pgid),
            "timeout must reap the whole group (pgid {pgid} still alive)"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn normal_exit_reaps_background_grandchild_in_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Arc::new(ToolsContext::new(dir.path().to_path_buf()));
        let tool = BashTool::new(ctx);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);

        let out = tool
            .call_stream(
                serde_json::json!({
                    "command": "sleep 30 </dev/null >/dev/null 2>&1 & echo $!",
                    // 正常路径整组先被收掉、写端立刻关闭，reader 读到 EOF
                    // 即返回；只有回归时孤儿子孙攥着写端，reader_wait 才会
                    // 等满固定的 READER_DRAIN_TIMEOUT（2s）。
                    "timeout": 5
                }),
                tx,
            )
            .await;
        while rx.try_recv().is_ok() {}
        assert!(
            !out.is_error,
            "bash must succeed on a backgrounded command: {:?}",
            out.content
        );

        let text = text_result(&out);
        let bg_pid: i32 = text
            .split("stdout:\n")
            .nth(1)
            .expect("result must carry a stdout section")
            .split("\nstderr:")
            .next()
            .expect("result must carry a stderr section")
            .trim()
            .lines()
            .last()
            .unwrap()
            .trim()
            .parse()
            .unwrap();

        // Poll briefly for SIGKILL delivery to complete.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let mut alive = true;
        while std::time::Instant::now() < deadline {
            if unsafe { libc::kill(bg_pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                alive = false;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        if alive {
            unsafe { libc::kill(bg_pid, libc::SIGKILL) };
        }
        assert!(
            !alive,
            "background grandchild {bg_pid} escaped bash normal exit"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_normal_exit_reaps_background_process_group() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);

        // 正常退出（exit 0）也要收掉整组：`bash` 工具的后台子孙不许逃逸后继续
        // 跑下去（需要长期存活的服务请走 `process_start`，由它自己的生命周期
        // 管理）。前台先同步写下后台 pid，保证断言能区分「后台进程被误杀」与
        // 「后台进程压根没起来」。
        //
        // 只用 `sh`（它在 PATH 上）与 `sleep`：不依赖 /usr/bin 的 `nohup`/`touch`，
        // 避免受限 PATH 下解析失败又被 `>/dev/null 2>&1` 吞掉、外层仍 `exit 0`
        // 的静默误报。
        let pid_file = tmp.path().join("bg.pid");
        let cmd = format!(
            "sh -c 'sleep 30' >/dev/null 2>&1 & echo $! > {}; exit 0",
            pid_file.display()
        );
        let result = tool
            // 整组先被收掉后子进程持有管道的写端立即释放，reader 应很快
            // 看到 EOF；timeout 只约束前台等待预算，正常退出远早于此。
            .call(serde_json::json!({
                "command": cmd,
                "timeout": 5
            }))
            .await;
        assert!(
            !result.is_error,
            "normal exit expected: {:?}",
            result.content
        );

        // 等前台 shell 写下后台 pid（只是等「它已写出」这一正面事件，上限给足）。
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !pid_file.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap_or_default()
            .trim()
            .parse()
            .unwrap_or_else(|e| {
                panic!(
                    "front-end shell never wrote the background pid ({e}); cmd={cmd:?} result={:?}",
                    result.content
                )
            });

        // 核心断言：调用返回后，后台进程必须已被整组回收（轮询等内核收完）。
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let mut alive = true;
        while std::time::Instant::now() < deadline {
            if unsafe { libc::kill(pid as libc::pid_t, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                alive = false;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        if alive {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
        assert!(
            !alive,
            "background process (pid {pid}) must be reaped on normal exit (use process_start for long-lived services); cmd={cmd:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_cancel_reaps_the_whole_process_group() {
        let tmp = TempDir::new().unwrap();
        let tool = Arc::new(make_tool(&tmp));

        let pgid_file = tmp.path().join("pgid.txt");
        let cmd = format!(
            "ps -o pgid= -p $$ | tr -d ' ' > {}; sh -c 'while :; do :; done' & sleep 30",
            pgid_file.display()
        );
        let task = tokio::spawn({
            let tool = tool.clone();
            let cmd = cmd.clone();
            async move {
                tool.call(serde_json::json!({ "command": cmd, "timeout": 30 }))
                    .await
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let pgid: i32 = std::fs::read_to_string(&pgid_file)
            .expect("command wrote its pgid")
            .trim()
            .parse()
            .expect("pgid is numeric");
        task.abort();
        let _ = task.await;
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(
            !group_still_alive(pgid),
            "cancel must reap the whole group (pgid {pgid} still alive)"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_self_kill_by_process_group_does_not_kill_the_caller() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);

        // 复刻事故：命令内杀自身进程组。隔离后不应伤到调用方（本测试进程）。
        // 外层用 `sleep` 制造组内成员，再由组内 sh 执行 kill -TERM -$PGID。
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            tool.call(serde_json::json!({
                "command": "PGID=$(ps -o pgid= -p $$ | tr -d ' '); kill -TERM -$PGID; echo survived",
                "timeout": 5
            })),
        )
        .await;
        // 只要能拿到结果，就说明调用方（本测试进程）没被信号带走。
        assert!(result.is_ok(), "caller must survive a self group-kill");
    }

    #[tokio::test]
    async fn bash_injects_the_session_env_into_the_child() {
        let tmp = TempDir::new().unwrap();
        let ctx = Arc::new(ToolsContext::with_roots_and_env(
            vec![tmp.path().to_path_buf()],
            vec![("YI_AGENT_THREAD_ID".to_string(), "thread-abc".to_string())],
        ));
        let tool = BashTool::new(ctx);
        let command = if cfg!(windows) {
            "Write-Output $env:YI_AGENT_THREAD_ID"
        } else {
            "echo $YI_AGENT_THREAD_ID"
        };
        let result = tool.call(serde_json::json!({ "command": command })).await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(
                s.contains("thread-abc"),
                "child must see the injected env: {s}"
            );
        } else {
            panic!("expected text block");
        }
    }

    /// 没有 session env 时，工具**不额外注入** `YI_AGENT_THREAD_ID`。
    ///
    /// 断言「变量为空」只在测试进程本身干净时成立，而这个测试经常被跑在
    /// yi-agent 自己的会话里（工具调用会继承 `YI_AGENT_THREAD_ID`），子进程
    /// 于是继承了父进程的值，测试就假失败。工具不 `env_clear` 是既定行为
    /// （会话要继承 PATH/HOME 等），所以这里断言的是工具层的事实：
    /// 注入集合为空 → 子进程看到的值等于父进程的值，绝不会是本测试编造的
    /// 某个 session 值。
    #[tokio::test]
    async fn bash_without_a_session_env_does_not_inject_one() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        // 断言的对象是「工具层没有额外注入」，不是「环境里没有这个变量」：子进程
        // 继承父进程的环境，而真实宿主都会设它（app-server 为所服务的 thread
        // 注入，agent 自己跑的测试也会继承）。所以把父进程的值取下来，再要求
        // 子进程看到的**恰是这个值**——工具若多注入了一个，这里就会不同。
        let inherited = std::env::var("YI_AGENT_THREAD_ID").unwrap_or_default();
        let command = if cfg!(windows) {
            "Write-Output \"[$env:YI_AGENT_THREAD_ID]\""
        } else {
            "echo \"[$YI_AGENT_THREAD_ID]\""
        };
        let result = tool.call(serde_json::json!({ "command": command })).await;
        assert!(!result.is_error);
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(
                s.contains(&format!("[{inherited}]")),
                "no session env means the child sees exactly what it inherited \
                 ({inherited:?}): {s}"
            );
        } else {
            panic!("expected text block");
        }
    }

    #[tokio::test]
    async fn result_leads_with_the_current_directory() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);

        let command = if cfg!(windows) {
            "Write-Output ok"
        } else {
            "true"
        };
        let result = tool.call(serde_json::json!({ "command": command })).await;

        let text = text_result(&result);
        // Do not raw-compare `tmp.path().display()`: on Windows PowerShell may
        // report the expanded long path while `%TEMP%` is an 8.3 short name.
        assert_cwd_equals(text, tmp.path());
        assert!(
            text.contains("exit: 0"),
            "exit line must survive, got: {text}"
        );
    }

    #[tokio::test]
    async fn cwd_line_follows_a_successful_cd() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        let tool = make_tool(&tmp);

        let after_cd = tool.call(serde_json::json!({"command": "cd sub"})).await;
        let text = text_result(&after_cd);
        assert!(
            text.lines().next().unwrap_or_default().starts_with("cwd: ")
                && std::path::Path::new(
                    text.lines()
                        .next()
                        .unwrap_or_default()
                        .trim_start_matches("cwd: ")
                )
                .ends_with("sub"),
            "the cd must be visible immediately, got: {text}"
        );

        let pwd_command = if cfg!(windows) { "Get-Location" } else { "pwd" };
        let next = tool
            .call(serde_json::json!({ "command": pwd_command }))
            .await;
        let next_text = text_result(&next);
        assert!(
            next_text
                .lines()
                .next()
                .unwrap_or_default()
                .trim_start_matches("cwd: ")
                .ends_with("sub"),
            "the directory must persist across calls, got: {next_text}"
        );
    }

    #[tokio::test]
    async fn cwd_line_is_present_on_timeout() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);

        let command = if cfg!(windows) {
            "Start-Sleep -Seconds 10"
        } else {
            "sleep 10"
        };
        let result = tool
            // 与既有 `bash_timeout_kills` 同样的形状：sleep 10 + timeout 1。
            .call(serde_json::json!({"command": command, "timeout": 1}))
            .await;

        let text = text_result(&result);
        // `ToolResult::error` 会再加一个 `error: ` 前缀，所以这里不是
        // `starts_with("cwd: ")`。
        assert!(
            text.starts_with("error: cwd: "),
            "the timeout result must still show the cwd, got: {text}"
        );
        assert!(text.contains("command timeout after 1s"), "got: {text}");
    }

    #[cfg(windows)]
    fn windows_pid_alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            ok != 0 && code == STILL_ACTIVE as u32
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_powershell_cwd_sentinel_and_utf8_end_to_end() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("subdir")).unwrap();
        let tool = make_tool(&tmp);

        let result = tool
            .call(serde_json::json!({
                "command": "Set-Location subdir; Write-Output '你好'"
            }))
            .await;
        assert!(!result.is_error, "{result:?}");
        let text = text_result(&result);
        assert!(
            !text.contains(crate::shell::windows::CWD_SENTINEL_PREFIX),
            "sentinel must be stripped from user-visible output: {text}"
        );
        assert!(
            text.contains("你好"),
            "UTF-8 output must round-trip: {text}"
        );
        let cwd_line = text.lines().next().unwrap_or_default();
        assert!(
            std::path::Path::new(cwd_line.trim_start_matches("cwd: ")).ends_with("subdir"),
            "cwd line must reflect the PowerShell location: {text}"
        );

        let next = tool
            .call(serde_json::json!({ "command": "Get-Location" }))
            .await;
        let next_text = text_result(&next);
        assert!(next_text.contains("subdir"), "{next_text}");
        assert!(!next_text.contains(crate::shell::windows::CWD_SENTINEL_PREFIX));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_dropping_bash_call_stops_the_child_process() {
        let tmp = TempDir::new().unwrap();
        let pid_file = tmp.path().join("child.pid");
        let marker = tmp.path().join("should-not-exist");
        let tool = Arc::new(make_tool(&tmp));
        let command = format!(
            "Set-Content -NoNewline -Path '{}' -Value $PID; Start-Sleep -Seconds 30; New-Item -ItemType File -Path '{}'",
            pid_file.display(),
            marker.display()
        );
        let task = tokio::spawn({
            let tool = tool.clone();
            async move { tool.call(serde_json::json!({ "command": command })).await }
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        // `Set-Content` holds the file exclusively while writing; poll until
        // the content is readable and parses instead of an `exists()` race.
        let pid: u32 = loop {
            if let Ok(text) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                break pid;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "PowerShell must write its $PID before we cancel"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };

        task.abort();
        let _ = task.await;

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while windows_pid_alive(pid) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !windows_pid_alive(pid),
            "cancelled PowerShell call must kill the child (pid {pid} still alive)"
        );
        assert!(
            !marker.exists(),
            "child process outlived cancelled tool call"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_blocklist_blocks_powershell_destructive_command() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        for command in [
            r"Remove-Item -Recurse -Force C:\",
            r"rd /s /q C:\",
            "diskpart",
            "Restart-Computer -Force",
        ] {
            let result = tool.call(serde_json::json!({ "command": command })).await;
            assert!(
                result.is_error,
                "PowerShell destructive command must be blocked: {command}"
            );
            let text = text_result(&result);
            assert!(text.contains("blocked"), "got: {text}");
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_timeout_kills_powershell_command() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({
                "command": "Start-Sleep -Seconds 30",
                "timeout": 2
            }))
            .await;
        assert!(result.is_error, "{result:?}");
        let text = text_result(&result);
        assert!(text.contains("timeout"), "got: {text}");
    }

    #[tokio::test]
    async fn cwd_line_is_present_on_nonzero_exit() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);

        let result = tool.call(serde_json::json!({"command": "exit 1"})).await;

        let text = text_result(&result);
        assert!(text.starts_with("cwd: "), "got: {text}");
        assert!(text.contains("exit: 1"), "got: {text}");
    }

    #[test]
    fn utf8_stream_decoder_preserves_multibyte_chars_split_across_chunk_boundaries() {
        let payload = "中文测试✓🚀".repeat(600);
        let mut decoder = Utf8StreamDecoder::new();
        let mut out = String::new();
        for chunk in payload.as_bytes().chunks(4096) {
            out.push_str(&decoder.push(chunk));
        }
        out.push_str(&decoder.finish());
        assert_eq!(out, payload);
        assert!(!out.contains('\u{FFFD}'));
    }

    #[test]
    fn utf8_stream_decoder_handles_single_byte_chunks() {
        let payload = "你好世界，中文";
        let mut decoder = Utf8StreamDecoder::new();
        let mut out = String::new();
        for byte in payload.as_bytes() {
            out.push_str(&decoder.push(std::slice::from_ref(byte)));
        }
        out.push_str(&decoder.finish());
        assert_eq!(out, payload);
        assert!(!out.contains('\u{FFFD}'));
    }

    #[test]
    fn utf8_stream_decoder_keeps_at_most_three_trailing_bytes() {
        let mut decoder = Utf8StreamDecoder::new();
        assert_eq!(decoder.push(&[0xE4]), "");
        assert_eq!(decoder.pending.len(), 1);
        assert_eq!(decoder.push(&[0xB8]), "");
        assert_eq!(decoder.pending.len(), 2);
        assert_eq!(decoder.push(&[0xAD]), "中");
        assert!(decoder.pending.is_empty());
    }

    #[test]
    fn append_with_truncation_never_splits_a_multibyte_character() {
        let payload = "中".repeat(40_000);
        let mut buf = Vec::new();
        let mut truncated = false;
        let mut skipped = 0usize;
        append_with_truncation(&mut buf, &mut truncated, &mut skipped, payload.as_bytes());
        assert!(truncated);
        assert!(buf.len() <= MAX_OUTPUT_BYTES);
        assert_eq!(skipped + buf.len(), payload.len());
        assert!(skipped > 0);
        let text = std::str::from_utf8(&buf).expect("retained tail must be valid UTF-8");
        assert!(payload.ends_with(text));
        assert!(!text.contains('\u{FFFD}'));
    }

    #[test]
    fn append_with_truncation_incremental_drains_on_char_boundaries() {
        // "汉字x" is 3 + 3 + 1 = 7 bytes; 1022 is divisible by 7 so every
        // input chunk is itself valid UTF-8.
        let payload = "汉字x".repeat(20_000);
        let mut buf = Vec::new();
        let mut truncated = false;
        let mut skipped = 0usize;
        for chunk in payload.as_bytes().chunks(1022) {
            append_with_truncation(&mut buf, &mut truncated, &mut skipped, chunk);
        }
        assert!(truncated);
        assert!(buf.len() <= MAX_OUTPUT_BYTES);
        assert_eq!(skipped + buf.len(), payload.len());
        let text = std::str::from_utf8(&buf).expect("retained tail must be valid UTF-8");
        assert!(payload.ends_with(text));
        assert!(!text.contains('\u{FFFD}'));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_delta_utf8_split_across_reader_chunks_has_no_replacement_char() {
        let tmp = TempDir::new().unwrap();
        let payload = "中文测试".repeat(2_000);
        fs::write(tmp.path().join("payload.txt"), &payload).unwrap();
        let tool = make_tool(&tmp);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(64);
        let result = tool
            .call_stream(serde_json::json!({"command": "cat payload.txt"}), tx)
            .await;
        assert!(!result.is_error);
        let mut streamed = String::new();
        while let Ok(event) = rx.try_recv() {
            if let ToolEvent::OutputDelta {
                stream: OutputStream::Stdout,
                text,
            } = event
            {
                streamed.push_str(&text);
            }
        }
        assert_eq!(streamed, payload);
        assert!(
            !streamed.contains('\u{FFFD}'),
            "split multi-byte UTF-8 must not produce replacement characters"
        );
    }

    /// Foreground wait budget expires with a manager attached: the still-running
    /// command is handed to `ProcessManager` instead of killed, the result is
    /// NOT an error, and no Timeout/Exit event is emitted (consumers mark a
    /// call completed from `is_error == false` with no prior timeout/exit).
    #[tokio::test]
    async fn bash_auto_backgrounds_on_timeout_and_hands_off_to_process_manager() {
        let tmp = TempDir::new().unwrap();
        let manager = crate::ProcessManager::new(tmp.path().to_path_buf());
        let tool = make_tool(&tmp).with_process_manager(manager.clone());

        let command = if cfg!(windows) {
            "[Console]::Out.Write(\"part1`n\"); Start-Sleep -Seconds 2; [Console]::Out.Write(\"part2`n\")"
        } else {
            "printf 'part1\\n'; sleep 2; printf 'part2\\n'"
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(64);
        let result = tool
            .call_stream(serde_json::json!({ "command": command, "timeout": 1 }), tx)
            .await;

        assert!(
            !result.is_error,
            "a handoff is not an error: {:?}",
            result.content
        );
        let text = text_result(&result);
        assert!(
            text.contains("status: running (moved to background after 1s)"),
            "got: {text}"
        );
        assert!(text.contains("part1"), "got: {text}");
        let process_id = field_value(text, "process_id: ")
            .unwrap_or_else(|| panic!("missing process_id line: {text}"))
            .trim()
            .to_string();
        let next_cursor: u64 = field_value(text, "next_cursor: ")
            .unwrap_or_else(|| panic!("missing next_cursor line: {text}"))
            .trim()
            .parse()
            .expect("next_cursor is numeric");

        while let Ok(event) = rx.try_recv() {
            assert!(
                !matches!(event, ToolEvent::Timeout | ToolEvent::Exit { .. }),
                "handoff must not emit Timeout/Exit, got {event:?}"
            );
        }

        let mut cursor = next_cursor;
        let mut received = String::new();
        let mut status = crate::ProcessStatus::Running;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while !matches!(status, crate::ProcessStatus::Exited { .. }) || !received.contains("part2")
        {
            let page = manager
                .read_wait(
                    crate::ProcessSelector::Id(process_id.clone()),
                    Some(cursor),
                    4096,
                    Duration::from_secs(5),
                )
                .await
                .expect("read_wait on the adopted process");
            received.push_str(&page.stdout);
            cursor = page.next_cursor;
            status = page.status;
            assert!(
                tokio::time::Instant::now() < deadline,
                "adopted process never produced part2/exit: received={received:?} status={status:?}"
            );
        }
        assert!(
            received.contains("part2\n"),
            "post-handoff output must arrive: {received:?}"
        );
        assert!(
            !received.contains("part1"),
            "the foreground prefix must not replay after next_cursor: {received:?}"
        );
        assert_eq!(status, crate::ProcessStatus::Exited { code: Some(0) });
        manager.shutdown().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_kill_on_timeout_terminates_gracefully_and_emits_timeout_event() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let marker = tmp.path().join("term-marker");

        // The shell traps SIGTERM, writes the marker and exits 0. Only a
        // graceful (SIGTERM-first) stop gives the handler a chance to run; a
        // straight SIGKILL would never produce the marker.
        let command = format!(
            "trap 'echo got > {}; exit 0' TERM; sleep 10",
            marker.display()
        );
        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(64);
        let result = tool
            .call_stream(
                serde_json::json!({
                    "command": command,
                    "timeout": 1,
                    "kill_on_timeout": true
                }),
                tx,
            )
            .await;

        assert!(result.is_error, "{:?}", result.content);
        let text = text_result(&result);
        assert!(text.contains("command timeout after 1s"), "got: {text}");
        let mut saw_timeout = false;
        while let Ok(event) = rx.try_recv() {
            if matches!(event, ToolEvent::Timeout) {
                saw_timeout = true;
            }
        }
        assert!(saw_timeout, "expected a ToolEvent::Timeout");

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !marker.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            marker.exists(),
            "the SIGTERM trap must have run (graceful stop); result: {text}"
        );
    }

    #[tokio::test]
    async fn bash_timeout_does_not_starve_under_continuous_output() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let command = if cfg!(windows) {
            "while ($true) { Write-Output 'spam' }"
        } else {
            "while true; do echo spam; done"
        };
        let start = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(6),
            tool.call(serde_json::json!({
                "command": command,
                "timeout": 1,
                "kill_on_timeout": true
            })),
        )
        .await
        .expect("a command that prints continuously must not starve the foreground wait budget");
        let elapsed = start.elapsed();
        assert!(elapsed < Duration::from_secs(6), "took {elapsed:?}");
        assert!(result.is_error, "{:?}", result.content);
        let text = text_result(&result);
        assert!(text.contains("command timeout after 1s"), "got: {text}");
    }

    #[tokio::test]
    async fn bash_falls_back_to_kill_when_adopt_fails() {
        let tmp = TempDir::new().unwrap();
        let manager = crate::ProcessManager::new(tmp.path().to_path_buf());
        manager.shutdown().await.unwrap();
        let tool = make_tool(&tmp).with_process_manager(manager);

        let command = if cfg!(windows) {
            "Start-Sleep -Seconds 10"
        } else {
            "sleep 10"
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel::<ToolEvent>(64);
        let result = tool
            .call_stream(serde_json::json!({ "command": command, "timeout": 1 }), tx)
            .await;

        assert!(
            result.is_error,
            "a refused handoff must terminate and report an error: {:?}",
            result.content
        );
        let text = text_result(&result);
        assert!(text.contains("command timeout after 1s"), "got: {text}");
        assert!(
            text.contains("could not move to background: "),
            "got: {text}"
        );
        let mut saw_timeout = false;
        let mut saw_exit = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                ToolEvent::Timeout => saw_timeout = true,
                ToolEvent::Exit { code: None } => saw_exit = true,
                _ => {}
            }
        }
        assert!(saw_timeout, "expected a ToolEvent::Timeout");
        assert!(saw_exit, "expected a ToolEvent::Exit");
    }

    #[tokio::test]
    async fn bash_accepts_legacy_expected_timeout_sec_and_clamps_timeout() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let command = if cfg!(windows) {
            "Write-Output ok"
        } else {
            "echo ok"
        };

        // The budget is clamped into the documented range.
        assert_eq!(wait_budget_secs(None), DEFAULT_TIMEOUT);
        assert_eq!(wait_budget_secs(Some(0)), MIN_TIMEOUT);
        assert_eq!(wait_budget_secs(Some(999_999_999_999)), MAX_TIMEOUT);

        // Legacy callers still send `expected_timeout_sec`; serde ignores the
        // unknown field and `timeout: 0` clamps up to MIN_TIMEOUT.
        let result = tool
            .call(serde_json::json!({
                "command": command,
                "expected_timeout_sec": 300,
                "timeout": 0
            }))
            .await;
        assert!(!result.is_error, "{:?}", result.content);
        assert!(text_result(&result).contains("ok"));

        // An absurd timeout clamps down to MAX_TIMEOUT instead of overflowing
        // the deadline arithmetic (`Instant + duration`).
        let result = tool
            .call(serde_json::json!({
                "command": command,
                "timeout": 999_999_999_999u64
            }))
            .await;
        assert!(!result.is_error, "{:?}", result.content);
        assert!(text_result(&result).contains("exit: 0"));
    }

    #[tokio::test]
    async fn bash_injects_default_non_interactive_env_without_overriding_session_env() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);

        let names: Vec<&str> = DEFAULT_NON_INTERACTIVE_ENV
            .iter()
            .map(|(k, _)| *k)
            .collect();
        let command = if cfg!(windows) {
            names
                .iter()
                .map(|name| format!("Write-Output \"{name}=$env:{name}\""))
                .collect::<Vec<_>>()
                .join("; ")
        } else {
            names
                .iter()
                .map(|name| format!("echo \"{name}=${name}\""))
                .collect::<Vec<_>>()
                .join("; ")
        };
        let result = tool.call(serde_json::json!({ "command": command })).await;
        assert!(!result.is_error, "{:?}", result.content);
        let text = text_result(&result);
        // The host environment may already export a variable (PAGER on a dev
        // machine); only assert the injected default for the ones it does not.
        for (name, default_value) in DEFAULT_NON_INTERACTIVE_ENV {
            if std::env::var_os(name).is_none() {
                assert!(
                    text.contains(&format!("{name}={default_value}")),
                    "host sets no {name}, so the child must see the non-interactive default {default_value:?}: {text}"
                );
            }
        }

        // An explicit session_env entry always wins over the injected default.
        let ctx = Arc::new(ToolsContext::with_roots_and_env(
            vec![tmp.path().to_path_buf()],
            vec![("PAGER".to_string(), "less".to_string())],
        ));
        let tool = BashTool::new(ctx);
        let command = if cfg!(windows) {
            "Write-Output \"PAGER=$env:PAGER\""
        } else {
            "echo \"PAGER=$PAGER\""
        };
        let result = tool.call(serde_json::json!({ "command": command })).await;
        assert!(!result.is_error, "{:?}", result.content);
        let text = text_result(&result);
        assert!(
            text.contains("PAGER=less"),
            "an explicit session env must beat the injected default: {text}"
        );
        assert!(!text.contains("PAGER=cat"), "{text}");
    }
}
