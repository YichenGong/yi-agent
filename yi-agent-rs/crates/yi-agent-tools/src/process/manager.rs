use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::broadcast;
use tokio::time;

use crate::fs::path_util;
use crate::process_group::WinJobHandle;
#[cfg(not(windows))]
use crate::process_group::configure_tokio_no_window;
#[cfg(windows)]
use crate::process_group::configure_tokio_no_window_suspended;
#[cfg(not(windows))]
use crate::process_group::{
    self, configure_process_group, configure_process_group_die_with_parent, signal_process_group,
};
#[cfg(windows)]
use crate::process_group::{configure_process_group, configure_process_group_die_with_parent};
use crate::sandbox::{SandboxController, SandboxMode, SandboxPolicy};
use crate::shell::blocklist;

pub const DEFAULT_STREAM_CAP_BYTES: usize = 256 * 1024;

/// Ceiling for `process_read`'s blocking `wait_sec` argument.
pub const MAX_READ_WAIT_SEC: u64 = 300;

/// Hard cap on records in the process table. `BashTool` hands its still-running
/// commands to the same table, so this covers adopted processes too.
pub(crate) const MAX_MANAGED_PROCESSES: usize = 32;

/// kill 时留给进程响应 SIGTERM 的宽限期（仅 Unix：Windows 用 Job Object 直接终止）。
#[cfg(not(windows))]
const KILL_GRACE: Duration = Duration::from_secs(3);
/// 升级到 SIGKILL 后等待整组消散的上限。
const KILL_REAP_WAIT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnExitPolicy {
    #[default]
    Kill,
    Keep,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProcessStatus {
    Starting,
    Running,
    Ready,
    Exited { code: Option<i32> },
    Killed,
    FailedToStart { reason: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct ManagedProcessSnapshot {
    pub process_id: String,
    pub name: Option<String>,
    pub pid: Option<u32>,
    pub command: String,
    pub cwd: String,
    pub status: ProcessStatus,
    pub ready: bool,
    pub on_exit: OnExitPolicy,
    pub exit_code: Option<i32>,
    pub elapsed_sec: f32,
    /// 启动时登记的意图，终态也保留原值。
    pub prevent_idle_sleep: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessReadResult {
    pub process_id: String,
    pub name: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub next_cursor: u64,
    pub truncated: bool,
    pub status: ProcessStatus,
    pub ready: bool,
    /// 启动时登记的意图，终态也保留原值。
    pub prevent_idle_sleep: bool,
}

#[derive(Debug, Clone)]
struct StreamPage {
    text: String,
    /// Earlier bytes exist that this call cannot return.
    data_lost: bool,
}

#[derive(Debug, Clone)]
struct StreamRingBuffer {
    cap: usize,
    chunks: Vec<(u64, Vec<u8>)>,
    next_cursor: u64,
    /// Offset of the first byte ever written to this stream. Positions below it
    /// belong to the *other* stream, so "cursor < origin" is not data loss.
    origin: Option<u64>,
}

impl StreamRingBuffer {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            chunks: Vec::new(),
            next_cursor: 0,
            origin: None,
        }
    }

    /// First offset this stream ever wrote at (its own start), if any.
    fn origin(&self) -> u64 {
        self.origin.unwrap_or(self.next_cursor)
    }

    #[cfg(test)]
    fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let start = self.next_cursor;
        self.push_at(start, bytes);
    }

    fn push_at(&mut self, start: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.origin.get_or_insert(start);
        self.next_cursor = self
            .next_cursor
            .max(start.saturating_add(bytes.len() as u64));
        self.chunks.push((start, bytes.to_vec()));
        self.trim_to_cap();
    }

    fn earliest_cursor(&self) -> u64 {
        self.chunks
            .first()
            .map(|(start, _)| *start)
            .unwrap_or(self.next_cursor)
    }

    /// Lowest cursor this stream can serve *without losing its own bytes*.
    ///
    /// A stream that has never been trimmed can serve from offset 0 — it simply
    /// has nothing in the early part of the shared timeline, because those bytes
    /// belong to the other stream. Only a trimmed stream pushes the floor up.
    fn loss_floor(&self) -> u64 {
        if self.origin() < self.earliest_cursor() {
            self.earliest_cursor()
        } else {
            0
        }
    }

    /// Bytes in `[from, to)` concatenated.
    fn slice_range(&self, from: u64, to: u64) -> Vec<u8> {
        let mut out = Vec::new();
        for (start, bytes) in &self.chunks {
            let end = start.saturating_add(bytes.len() as u64);
            let lo = (*start).max(from);
            let hi = end.min(to);
            if lo >= hi {
                continue;
            }
            out.extend_from_slice(&bytes[(lo - start) as usize..(hi - start) as usize]);
        }
        out
    }

    /// True when bytes this stream wrote at or after `offset` were already
    /// discarded by the cap. Offsets before `origin` belong to the *other*
    /// stream on the shared timeline, so they are not loss for us.
    fn lost_before(&self, offset: u64) -> bool {
        self.origin() < self.earliest_cursor() && offset < self.earliest_cursor()
    }

    /// Page over the shared window `[from, to)`.
    fn read_window(&self, from: u64, to: u64, data_lost: bool) -> StreamPage {
        StreamPage {
            text: String::from_utf8_lossy(&self.slice_range(from, to)).into_owned(),
            data_lost,
        }
    }

    /// Recent bytes of this stream, for snapshot (cursor-less) reads.
    fn read_tail(&self, max_bytes: usize) -> StreamPage {
        let all = self.slice_range(self.earliest_cursor(), self.next_cursor);
        let dropped = all.len() > max_bytes;
        let text = if dropped {
            let start = tail_start_at_boundary(&all, max_bytes);
            String::from_utf8_lossy(&all[start..]).into_owned()
        } else {
            String::from_utf8_lossy(&all).into_owned()
        };
        StreamPage {
            text,
            data_lost: dropped || self.origin() < self.earliest_cursor(),
        }
    }

    /// Shrink `to` so this stream's bytes in `[from, to)` end on a character
    /// boundary. Returns `None` when the stream has no bytes in the window.
    fn boundary_end(&self, from: u64, to: u64) -> Option<u64> {
        let bytes = self.slice_range(from, to);
        if bytes.is_empty() {
            return None;
        }
        match std::str::from_utf8(&bytes) {
            // Incomplete character at the very end: cut it off and let the next
            // page carry it whole.
            Err(err) if err.error_len().is_none() => {
                Some(from.saturating_add(err.valid_up_to() as u64))
            }
            _ => None,
        }
    }

    fn trim_to_cap(&mut self) {
        let mut total: usize = self.chunks.iter().map(|(_, bytes)| bytes.len()).sum();
        while total > self.cap {
            let excess = total - self.cap;
            let Some((start, bytes)) = self.chunks.first_mut() else {
                break;
            };
            if excess > bytes.len() {
                total -= bytes.len();
                self.chunks.remove(0);
            } else {
                bytes.drain(..excess);
                *start = start.saturating_add(excess as u64);
                total -= excess;
            }
        }
    }
}

pub struct ProcessStartOptions {
    pub command: String,
    pub name: Option<String>,
    pub cwd: Option<PathBuf>,
    pub env: HashMap<String, String>,
    pub on_exit: OnExitPolicy,
    pub ready_pattern: Option<String>,
    pub ready_timeout_sec: Option<u64>,
    /// 调用方显式请求「在这段有限的后台工作活着期间别让机器空闲睡眠」。
    ///
    /// 只记录**意图**：它不按 `on_exit` / readiness / 已运行多久被改写，终态也
    /// 保留原值（`list`/`read` 照原样回报）。真正的电源断言只由 app-server 会话
    /// 聚合（见 `power_busy`），其它入口只保留这个意图。
    pub prevent_idle_sleep: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessStartResult {
    pub process_id: String,
    pub name: Option<String>,
    pub pid: Option<u32>,
    pub status: ProcessStatus,
    pub ready: bool,
    pub next_cursor: u64,
    pub start_warning: Option<String>,
    /// 原样复制启动时收到的意图，不随当前状态改写。
    pub prevent_idle_sleep: bool,
}

/// Everything a caller (today: `BashTool`) hands over so a still-running local
/// child becomes a managed process without losing a byte of output.
///
/// The caller owns every handle until it passes this request to
/// [`ProcessManager::adopt`]. On success the manager owns the child, the
/// readers and the stream filter; on failure [`ProcessAdoptError`] returns the
/// handles the caller must terminate itself.
pub(crate) struct ProcessAdoptRequest {
    pub command: String,
    pub cwd: PathBuf,
    pub pid: Option<u32>,
    pub child: tokio::process::Child,
    /// Windows Job Object owning the child's tree (always `None` on Unix).
    #[cfg(windows)]
    pub job: Option<WinJobHandle>,
    /// When the child was originally spawned, so `elapsed_sec` keeps counting
    /// from the real start instead of from the handoff.
    pub start_time: Instant,
    /// Output already captured — and already shown to the user — before the
    /// handoff. Seeded into the record's ring buffers so the returned cursor
    /// resumes exactly after it.
    pub initial_stdout: Vec<u8>,
    pub initial_stderr: Vec<u8>,
    pub stdout_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
    pub stderr_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
    /// Stateful stdout filter carried over from the caller, so a Windows cwd
    /// sentinel withheld across the handoff still resolves in the forwarder.
    pub stdout_filter: crate::shell::bash::StdoutStreamFilter,
    pub stdout_reader: tokio::task::JoinHandle<()>,
    pub stderr_reader: tokio::task::JoinHandle<()>,
    pub on_exit: OnExitPolicy,
    pub prevent_idle_sleep: bool,
}

/// Where the caller resumes reading: `next_cursor` is the record's output
/// cursor after seeding `initial_stdout` / `initial_stderr`.
pub(crate) struct ProcessAdoptResult {
    pub process_id: String,
    pub next_cursor: u64,
}

/// Why the handoff was refused, plus every handle the caller must terminate
/// itself — a refused adoption registers nothing, so nothing leaks into the
/// manager's table.
pub(crate) struct ProcessAdoptError {
    pub reason: String,
    pub child: tokio::process::Child,
    #[cfg(windows)]
    pub job: Option<WinJobHandle>,
    pub stdout_reader: tokio::task::JoinHandle<()>,
    pub stderr_reader: tokio::task::JoinHandle<()>,
}

impl ProcessAdoptError {
    /// Refuse a handoff: the reason plus the handles taken back out of the
    /// request. The request's buffered output is dropped — the caller already
    /// holds and reports it itself.
    fn refused(reason: &str, req: ProcessAdoptRequest) -> Self {
        Self {
            reason: reason.to_owned(),
            child: req.child,
            #[cfg(windows)]
            job: req.job,
            stdout_reader: req.stdout_reader,
            stderr_reader: req.stderr_reader,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessSelector {
    Id(String),
    Name(String),
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProcessEvent {
    Started {
        process_id: String,
    },
    Output {
        process_id: String,
    },
    Ready {
        process_id: String,
    },
    Exited {
        process_id: String,
        code: Option<i32>,
    },
    Killed {
        process_id: String,
    },
}

/// A child this process owns.
///
/// The Windows Job Object that owns its process tree lives on the
/// [`ManagedProcess`] record instead of here, so a natural direct-child exit
/// (which clears `child`) does not drop the job handle and kill the surviving
/// descendants of an `OnExitPolicy::Kill` process.
struct SpawnedChild {
    child: tokio::process::Child,
}

impl SpawnedChild {
    fn local_pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Synchronous best-effort kill for `Drop`: asks the OS to kill the direct
    /// child (`SIGKILL` on Unix, `TerminateProcess` on Windows) without waiting
    /// for it, so a destructor never blocks on a wedged child. Whole-tree
    /// reaping is the caller's job (process group / Job Object).
    fn force_kill_sync(&mut self) {
        let _ = self.child.start_kill();
    }

    fn try_exit(&mut self) -> Option<Option<i32>> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(status.code()),
            Ok(None) => None,
            // An error is terminal: the handle cannot produce an exit later.
            Err(_) => Some(None),
        }
    }

    /// Terminates the whole group and does not return before it is gone.
    ///
    /// A local child keeps the escalation this path always had: SIGTERM to the
    /// group, a grace period, then SIGKILL for descendants that ignore it.
    /// `start_kill()` alone would `SIGKILL` the leader before its own handler
    /// ran -- exactly what the graceful-stop test pins down.
    ///
    /// `job` is the record's Windows Job Object (always `None` on Unix,
    /// including the non-Windows placeholder).
    async fn terminate(mut self, pid: Option<u32>, job: Option<WinJobHandle>) {
        let child = &mut self.child;
        let Some(pid) = pid else {
            // No pid means the spawn never completed; the handle is all there is
            // to kill.
            let _ = child.start_kill();
            return;
        };
        #[cfg(windows)]
        {
            // Job Object termination takes the whole tree, including
            // grandchildren. Fall back to `taskkill /T` when no job could be
            // created (e.g. restricted host job forbids breakaway) before
            // killing the direct child. The fallback is awaited, not run
            // synchronously: a blocking `taskkill` would stall a Tokio worker.
            match &job {
                Some(job) => {
                    let _ = job.terminate(1);
                }
                None => {
                    crate::process_group::terminate_process_tree_fallback_async(pid).await;
                }
            }
            let _ = child.start_kill();
            local_group_drained(child, pid, job.as_ref(), KILL_REAP_WAIT).await;
        }
        #[cfg(not(windows))]
        {
            let _ = job;
            signal_process_group(pid, libc::SIGTERM);
            if local_group_drained(child, pid, None, KILL_GRACE).await {
                return;
            }
            // Grace expired: take the whole group, including grandchildren that ignore
            // SIGTERM. The extra `start_kill()` covers a leader whose group signal
            // landed nowhere (already gone, pid reused).
            signal_process_group(pid, process_group::SIGKILL);
            let _ = child.start_kill();
            local_group_drained(child, pid, None, KILL_REAP_WAIT).await;
        }
    }
}

/// A Job Object's active-process count only means "drained" when the query
/// succeeds and returns 0. A failed query is `false`, never optimistic: the
/// earlier `.unwrap_or(true)` treated an error as drained and could leave
/// grandchildren running. The direct child's `try_wait()` (the `reaped` half
/// of the loop) still tracks the leader independently.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn job_reports_drained(count: Result<u32, std::io::Error>) -> bool {
    matches!(count, Ok(0))
}

/// Waits until the direct child has been reaped *and* the process group is empty.
///
/// Both conditions are needed: reaping the leader says nothing about its
/// descendants, which is exactly the case this wait exists for.
pub(crate) async fn local_group_drained(
    child: &mut tokio::process::Child,
    pid: u32,
    job: Option<&WinJobHandle>,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let reaped = !matches!(child.try_wait(), Ok(None));
        let group_gone = {
            #[cfg(windows)]
            {
                let _ = pid;
                // The job's active-process count drops to zero once every
                // descendant has exited. A failed query is NOT "gone": it
                // keeps the loop waiting (the leader is still tracked by the
                // `try_wait` above); if the query never recovers the wait ends
                // at the timeout rather than returning early.
                match job {
                    Some(job) => {
                        let count = job.active_process_count();
                        if let Err(error) = &count {
                            tracing::warn!(%error, "process: job accounting query failed; falling back to try_wait");
                        }
                        job_reports_drained(count)
                    }
                    None => true,
                }
            }
            #[cfg(not(windows))]
            {
                let _ = job;
                !process_group::group_exists(pid)
            }
        };
        if reaped && group_gone {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        time::sleep(POLL_INTERVAL).await;
    }
}

/// RAII guard for the window between `spawn()` and registration in the
/// process table.
///
/// If the start future is cancelled, or an error returns before the child is
/// stored in its `ManagedProcess`, dropping the guard kills whatever tree was
/// just created so the child cannot leak. Registration calls `take()` to move
/// the child into the record and `disarm()`; the rejection branch takes the
/// child and terminates it asynchronously instead.
struct SpawnCleanupGuard {
    child: Option<SpawnedChild>,
    /// Windows Job Object that owns the child's tree; moved into the
    /// `ManagedProcess` record on registration.
    #[cfg(windows)]
    job: Option<WinJobHandle>,
    pid: Option<u32>,
    armed: bool,
}

impl SpawnCleanupGuard {
    fn new(
        child: SpawnedChild,
        #[cfg(windows)] job: Option<WinJobHandle>,
        pid: Option<u32>,
    ) -> Self {
        Self {
            child: Some(child),
            #[cfg(windows)]
            job,
            pid,
            armed: true,
        }
    }

    fn take(&mut self) -> Option<SpawnedChild> {
        self.child.take()
    }

    #[cfg(windows)]
    fn take_job(&mut self) -> Option<WinJobHandle> {
        self.job.take()
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SpawnCleanupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(child) = self.child.as_mut() else {
            return;
        };
        #[cfg(windows)]
        {
            if let Some(job) = &self.job {
                let _ = job.terminate(1);
            } else if let Some(pid) = self.pid {
                // Synchronous `Drop` has no async context: spawn `taskkill`
                // without waiting (a blocking `.status()` here would stall a
                // Tokio worker). Job-owned trees are reclaimed by the job handle
                // above instead.
                crate::process_group::terminate_process_tree_fallback_detached(pid);
            }
        }
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            crate::process_group::signal_process_group(pid, crate::process_group::SIGKILL);
        }
        let _ = child.child.start_kill();
    }
}

/// What one exit-waiter iteration concluded.
///
/// `Done` covers both "the exit was observed and reported" and "there is no child
/// left to wait for"; `Running` is the only state that justifies another tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaiterTick {
    Done,
    Running,
}

impl ManagedProcess {
    /// Process group the `ProcessManager::drop` safety net should still
    /// signal, if any.
    ///
    /// `None` once an explicit `kill()` / `shutdown()` already drained the
    /// group (`Killed`): re-signalling the historical pid would be a PID-reuse
    /// hazard, because by the time the last owner drops, that number may
    /// already name an unrelated process group.
    #[cfg(unix)]
    fn drop_signal_target(&self) -> Option<u32> {
        if self.on_exit != OnExitPolicy::Kill || matches!(self.status, ProcessStatus::Killed) {
            return None;
        }
        // Prefer the live handle's pid; fall back to the recorded pid so a
        // Kill record whose direct child already exited still reaps the
        // descendants that remain in its process group.
        self.child
            .as_ref()
            .and_then(|child| child.local_pid())
            .or(self.pid)
    }
}

struct ManagedProcess {
    process_id: String,
    name: Option<String>,
    pid: Option<u32>,
    command: String,
    cwd: PathBuf,
    status: ProcessStatus,
    ready: bool,
    on_exit: OnExitPolicy,
    exit_code: Option<i32>,
    start_time: Instant,
    end_time: Option<Instant>,
    output_cursor: u64,
    stdout: StreamRingBuffer,
    stderr: StreamRingBuffer,
    child: Option<SpawnedChild>,
    /// Windows Job Object owning this record's process tree. Kept on the record
    /// (not on `SpawnedChild`) so a natural direct-child exit, which clears
    /// `child`, does NOT drop the job handle and kill the surviving
    /// descendants of an `OnExitPolicy::Kill` process. Terminated and dropped
    /// only by an explicit `kill()` / `shutdown()`.
    #[cfg(windows)]
    job: Option<WinJobHandle>,
    /// 启动时登记的休眠保护意图。只在构造时写，之后不因状态变化改写。
    prevent_idle_sleep: bool,
}

pub struct ProcessManager {
    root: PathBuf,
    sandbox: SandboxPolicy,
    next_id: AtomicU64,
    shutting_down: AtomicBool,
    processes: Arc<Mutex<HashMap<String, ManagedProcess>>>,
    events: broadcast::Sender<ProcessEvent>,
}

impl ProcessManager {
    pub fn new(root: PathBuf) -> Arc<Self> {
        let sandbox = SandboxPolicy::new(SandboxMode::DangerFullAccess, &root, Vec::new());
        Self::with_sandbox(root, sandbox)
    }

    pub fn with_sandbox(root: PathBuf, sandbox: SandboxPolicy) -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        Arc::new(Self {
            root,
            sandbox,
            next_id: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
            processes: Arc::new(Mutex::new(HashMap::new())),
            events,
        })
    }

    /// Build a process manager backed by an externally-owned sandbox controller.
    ///
    /// Sharing the controller with the shell tool keeps a live YOLO switch in
    /// sync across both execution paths.
    pub fn with_controller(
        root: PathBuf,
        controller: SandboxController,
        extra_writable_roots: Vec<PathBuf>,
    ) -> Arc<Self> {
        let sandbox = SandboxPolicy::with_controller(&root, extra_writable_roots, controller);
        Self::with_sandbox(root, sandbox)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ProcessEvent> {
        self.events.subscribe()
    }

    pub async fn start(
        self: &Arc<Self>,
        mut opts: ProcessStartOptions,
    ) -> Result<ProcessStartResult, String> {
        // Optional blank names cannot be selected; an empty readiness substring
        // would match even a process with no output. Treat these as omitted.
        opts.name = opts.name.filter(|name| !name.trim().is_empty());
        opts.ready_pattern = opts.ready_pattern.filter(|pattern| !pattern.is_empty());
        let command = opts.command.trim();
        if command.is_empty() {
            return Err("process command cannot be empty".into());
        }
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err("process manager is shutting down".into());
        }
        if let Some(reason) = blocklist::is_blocked(command) {
            return Err(format!("blocked command: {reason}"));
        }

        // A timeout is only used when a nonempty readiness pattern is requested.
        if opts.ready_pattern.is_some()
            && time::Instant::now()
                .checked_add(Duration::from_secs(opts.ready_timeout_sec.unwrap_or(10)))
                .is_none()
        {
            return Err("ready_timeout_sec is too large".into());
        }
        let cwd = self.resolve_cwd(opts.cwd.as_ref())?;
        // Managed processes surface raw output to the user, so they must use
        // the wrapper without the BashTool cwd sentinel line.
        let (program, args) = self
            .sandbox
            .process_command(command, &cwd)
            .map_err(|err| err.to_string())?;

        let process_id = self.next_process_id();
        let name = opts.name.clone();
        let on_exit = opts.on_exit;
        let prevent_idle_sleep = opts.prevent_idle_sleep;
        {
            let mut processes = self.lock_processes();
            if self.shutting_down.load(Ordering::SeqCst) {
                return Err("process manager is shutting down".into());
            }
            // Terminal processes never produce more output or change state, so
            // they must not hold a slot forever: a long session that runs many
            // short commands would otherwise permanently hit the cap. The one
            // exception is a terminal record whose retained Windows Job Object
            // still owns a live tree (an `OnExitPolicy::Kill` wrapper that
            // exited while its descendants run on): dropping that record would
            // close the job and kill a tree that must stay alive until an
            // explicit `kill()` / `shutdown()`.
            processes
                .retain(|_, process| !is_terminal(&process.status) || holds_live_job_tree(process));
            if processes.len() >= MAX_MANAGED_PROCESSES {
                return Err("maximum managed process count reached".into());
            }
            if let Some(name) = &name
                && processes
                    .values()
                    .any(|process| process.name.as_ref() == Some(name))
            {
                return Err("process name already exists".into());
            }
            processes.insert(
                process_id.clone(),
                ManagedProcess {
                    process_id: process_id.clone(),
                    name: name.clone(),
                    pid: None,
                    command: opts.command.clone(),
                    cwd: cwd.clone(),
                    status: ProcessStatus::Starting,
                    ready: false,
                    on_exit,
                    exit_code: None,
                    start_time: Instant::now(),
                    end_time: None,
                    output_cursor: 0,
                    stdout: StreamRingBuffer::new(DEFAULT_STREAM_CAP_BYTES),
                    stderr: StreamRingBuffer::new(DEFAULT_STREAM_CAP_BYTES),
                    child: None,
                    #[cfg(windows)]
                    job: None,
                    prevent_idle_sleep,
                },
            );
        }

        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .current_dir(&cwd)
            .env_remove("YI_AGENT_RUNTIME_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(false);
        cmd.envs(opts.env.iter());
        // `OnExitPolicy::Kill` 的子进程在 Linux 上登记 PR_SET_PDEATHSIG：父进程
        // 被强杀（收不到任何清理路径）时内核直接收掉它。`OnExitPolicy::Keep`
        // 必须能在父进程退出后继续存活，绝不能设 pdeathsig（全局约束）。
        if opts.on_exit == OnExitPolicy::Kill {
            configure_process_group_die_with_parent(&mut cmd);
        } else {
            configure_process_group(&mut cmd);
        }
        // Windows: create the child *suspended* so it cannot run a single
        // instruction before it is assigned to the Job Object; descendants it
        // spawns in that window would otherwise escape the job.
        #[cfg(windows)]
        configure_tokio_no_window_suspended(&mut cmd);
        #[cfg(not(windows))]
        configure_tokio_no_window(&mut cmd);

        let mut child = cmd
            .spawn()
            .inspect_err(|_| {
                self.lock_processes().remove(&process_id);
            })
            .map_err(|err| format!("failed to start process: {err}"))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        #[cfg(windows)]
        let (child, job) = {
            let kill_on_close = on_exit == OnExitPolicy::Kill;
            let job = crate::process_group::assign_suspended_child(&mut child, kill_on_close)
                .inspect_err(|_| {
                    self.lock_processes().remove(&process_id);
                })
                .map_err(|err| format!("failed to start process: {err}"))?;
            (SpawnedChild { child }, job)
        };
        #[cfg(not(windows))]
        let child = SpawnedChild { child };

        // From here until the child is stored in its `ManagedProcess`, a
        // cancelled start future (or any early return) must not leak the just
        // spawned child/tree. The guard kills on drop; registration or the
        // explicit rejection path disarms it.
        let mut cleanup = SpawnCleanupGuard::new(
            child,
            #[cfg(windows)]
            job,
            pid,
        );

        // The child is moved out so both branches can own it: the rejection path
        // has to terminate it, and the accepted path hands it to the record.
        let rejected = {
            let mut processes = self.lock_processes();
            if self.shutting_down.load(Ordering::SeqCst) {
                processes.remove(&process_id);
                true
            } else {
                let process = processes
                    .get_mut(&process_id)
                    .ok_or_else(|| format!("process reservation missing: {process_id}"))?;
                process.pid = pid;
                process.status = ProcessStatus::Running;
                process.child = cleanup.take();
                #[cfg(windows)]
                {
                    process.job = cleanup.take_job();
                }
                cleanup.disarm();
                false
            }
        };
        if rejected {
            // Nothing was recorded, so this is only cleanup: stop whatever was just
            // started, through whichever authority owns it.
            if let Some(child) = cleanup.take() {
                cleanup.disarm();
                #[cfg(windows)]
                let job = cleanup.take_job();
                #[cfg(not(windows))]
                let job = None;
                child.terminate(pid, job).await;
            }
            return Err("process manager is shutting down".into());
        }

        self.spawn_reader(process_id.clone(), StreamKind::Stdout, stdout);
        self.spawn_reader(process_id.clone(), StreamKind::Stderr, stderr);
        self.spawn_waiter(process_id.clone());
        self.emit(ProcessEvent::Started {
            process_id: process_id.clone(),
        });

        let mut start_warning = None;
        if let Some(pattern) = opts.ready_pattern.as_deref() {
            let timeout = Duration::from_secs(opts.ready_timeout_sec.unwrap_or(10));
            if self.wait_for_ready(&process_id, pattern, timeout).await {
                self.mark_ready_if_running(&process_id);
            } else if self.is_running(&process_id) {
                start_warning = Some(format!("readiness timeout after {}s", timeout.as_secs()));
            }
        }

        let snapshot = self.snapshot(&process_id)?;
        Ok(ProcessStartResult {
            process_id: snapshot.process_id,
            name: snapshot.name,
            pid: snapshot.pid,
            status: snapshot.status,
            ready: snapshot.ready,
            next_cursor: self.next_output_cursor(&process_id).unwrap_or(0),
            start_warning,
            prevent_idle_sleep: snapshot.prevent_idle_sleep,
        })
    }

    /// Take ownership of a still-running local child and register it as a
    /// managed process, so a caller that ran out of foreground wait budget can
    /// hand the work over instead of killing it.
    ///
    /// Nothing is lost at the seam: `initial_stdout` / `initial_stderr` seed the
    /// record's ring buffers (the returned `next_cursor` resumes exactly after
    /// them) and the still-open channels keep streaming through forwarder tasks
    /// that apply the carried-over `stdout_filter` just as the caller did.
    ///
    /// A refusal ([`ProcessAdoptError`]) hands every handle back to the caller
    /// and registers nothing: the caller stays responsible for terminating the
    /// process group. Only two things can refuse — shutdown and a full table.
    // Boxing the error would only add an allocation to the refusal path and
    // hide the handles the caller must reclaim; the size is the point.
    #[allow(clippy::result_large_err)]
    pub(crate) fn adopt(
        self: &Arc<Self>,
        req: ProcessAdoptRequest,
    ) -> Result<ProcessAdoptResult, ProcessAdoptError> {
        let (process_id, output_cursor) = {
            let mut processes = self.lock_processes();
            if self.shutting_down.load(Ordering::SeqCst) {
                return Err(ProcessAdoptError::refused(
                    "process manager is shutting down",
                    req,
                ));
            }
            // Same reclaim as `start`: a terminal record must not hold a slot
            // forever, except one whose retained Windows job still owns a tree.
            processes
                .retain(|_, process| !is_terminal(&process.status) || holds_live_job_tree(process));
            if processes.len() >= MAX_MANAGED_PROCESSES {
                return Err(ProcessAdoptError::refused(
                    "maximum managed process count reached",
                    req,
                ));
            }

            let process_id = self.next_process_id();
            // Both streams share one timeline, so the stderr seed is offset by
            // the stdout seed. The cursor handed back is where both seeds end:
            // reading from it replays nothing the caller has not already shown.
            let mut stdout = StreamRingBuffer::new(DEFAULT_STREAM_CAP_BYTES);
            let mut stderr = StreamRingBuffer::new(DEFAULT_STREAM_CAP_BYTES);
            let mut output_cursor: u64 = 0;
            if !req.initial_stdout.is_empty() {
                stdout.push_at(output_cursor, &req.initial_stdout);
                output_cursor = output_cursor.saturating_add(req.initial_stdout.len() as u64);
            }
            if !req.initial_stderr.is_empty() {
                stderr.push_at(output_cursor, &req.initial_stderr);
                output_cursor = output_cursor.saturating_add(req.initial_stderr.len() as u64);
            }
            processes.insert(
                process_id.clone(),
                ManagedProcess {
                    process_id: process_id.clone(),
                    name: None,
                    pid: req.pid,
                    command: req.command,
                    cwd: req.cwd,
                    status: ProcessStatus::Running,
                    ready: false,
                    on_exit: req.on_exit,
                    exit_code: None,
                    start_time: req.start_time,
                    end_time: None,
                    output_cursor,
                    stdout,
                    stderr,
                    child: Some(SpawnedChild { child: req.child }),
                    #[cfg(windows)]
                    job: req.job,
                    prevent_idle_sleep: req.prevent_idle_sleep,
                },
            );
            (process_id, output_cursor)
        };

        self.spawn_adopted_forward(
            process_id.clone(),
            StreamKind::Stdout,
            req.stdout_rx,
            Some(req.stdout_filter),
            req.stdout_reader.abort_handle(),
        );
        self.spawn_adopted_forward(
            process_id.clone(),
            StreamKind::Stderr,
            req.stderr_rx,
            None,
            req.stderr_reader.abort_handle(),
        );
        // A child that exited in the instant before the handoff is caught by the
        // waiter's first tick, so the record's state machine stays honest.
        self.spawn_waiter(process_id.clone());
        self.emit(ProcessEvent::Started {
            process_id: process_id.clone(),
        });
        Ok(ProcessAdoptResult {
            process_id,
            next_cursor: output_cursor,
        })
    }

    /// 是否存在**仍在活跃**、且显式请求了防休眠的后台进程。
    ///
    /// 只读内存表的轻量谓词（不 spawn、不读盘、不 fork）：主循环每 10 秒采样一次
    /// 电源 busy，这里必须是常数级工作。`Starting` 也算活跃——它已经占了位，正
    /// 在等 readiness；`Ready` 不是终态，`on_exit` / readiness 都不改变意图。
    pub fn has_sleep_preventing_processes(&self) -> bool {
        self.lock_processes().values().any(|p| {
            p.prevent_idle_sleep
                && matches!(
                    p.status,
                    ProcessStatus::Starting | ProcessStatus::Running | ProcessStatus::Ready
                )
        })
    }

    pub fn list(&self) -> Vec<ManagedProcessSnapshot> {
        let processes = self.lock_processes();
        let mut snapshots = processes
            .values()
            .map(Self::snapshot_process)
            .collect::<Vec<_>>();
        snapshots.sort_by_key(|snapshot| process_id_sort_key(&snapshot.process_id));
        snapshots
    }

    pub async fn read(
        &self,
        selector: ProcessSelector,
        cursor: Option<u64>,
        max_bytes: usize,
    ) -> Result<ProcessReadResult, String> {
        if max_bytes == 0 {
            return Err("max_bytes must be greater than 0".into());
        }
        let process_id = self.selector_to_id(&selector)?;
        let processes = self.lock_processes();
        let process = processes
            .get(&process_id)
            .ok_or_else(|| format!("process not found: {process_id}"))?;
        match cursor {
            None => {
                // Snapshot: newest `max_bytes` of each stream, for a detail view.
                let stdout_page = process.stdout.read_tail(max_bytes);
                let stderr_page = process.stderr.read_tail(max_bytes);
                Ok(ProcessReadResult {
                    process_id: process.process_id.clone(),
                    name: process.name.clone(),
                    stdout: stdout_page.text,
                    stderr: stderr_page.text,
                    next_cursor: process.output_cursor,
                    truncated: stdout_page.data_lost || stderr_page.data_lost,
                    status: process.status.clone(),
                    ready: process.ready,
                    prevent_idle_sleep: process.prevent_idle_sleep,
                })
            }
            Some(requested) => {
                // Incremental: one window over the shared timeline. Both streams
                // are served from the same `[start, end)` window, so a caller
                // looping on `next_cursor` sees every byte exactly once.
                let floor = process.stdout.loss_floor().max(process.stderr.loss_floor());
                let start = requested.max(floor);
                let data_lost =
                    process.stdout.lost_before(requested) || process.stderr.lost_before(requested);

                let available = process.output_cursor.saturating_sub(start) as usize;
                let window = max_bytes.min(available);
                let mut end = start.saturating_add(window as u64);

                // Cap the page at `max_bytes` of *rendered* bytes and keep both
                // streams on character boundaries: an incomplete trailing
                // character moves to the next page instead of becoming U+FFFD.
                while end > start {
                    let stdout_bytes = process.stdout.slice_range(start, end);
                    let stderr_bytes = process.stderr.slice_range(start, end);
                    if stdout_bytes.len() + stderr_bytes.len() <= max_bytes {
                        break;
                    }
                    end -= 1;
                }
                for stream in [&process.stdout, &process.stderr] {
                    if let Some(boundary) = stream.boundary_end(start, end) {
                        end = end.min(boundary);
                    }
                }
                // A single character wider than `max_bytes` would collapse the
                // window to empty and stall the cursor forever. Return that one
                // character whole (slightly over budget) so paging stays alive.
                if end == start && window > 0 {
                    let mut widened = start.saturating_add(1);
                    while widened < process.output_cursor
                        && process
                            .stdout
                            .boundary_end(start, widened)
                            .or_else(|| process.stderr.boundary_end(start, widened))
                            .is_some()
                    {
                        widened += 1;
                    }
                    end = widened.min(process.output_cursor);
                }

                let stdout_page = process.stdout.read_window(start, end, data_lost);
                let stderr_page = process.stderr.read_window(start, end, data_lost);
                Ok(ProcessReadResult {
                    process_id: process.process_id.clone(),
                    name: process.name.clone(),
                    stdout: stdout_page.text,
                    stderr: stderr_page.text,
                    next_cursor: end,
                    truncated: data_lost,
                    status: process.status.clone(),
                    ready: process.ready,
                    prevent_idle_sleep: process.prevent_idle_sleep,
                })
            }
        }
    }

    /// Read with an optional blocking wait.
    ///
    /// `wait` of zero (or a cursor-less snapshot request) behaves exactly like
    /// [`Self::read`]. Otherwise this subscribes to the manager's event stream
    /// *before* the first table check, then waits until new output lands after
    /// `cursor`, the process reaches a terminal state, or `wait` expires
    /// (whichever comes first). Timing out is not an error: the caller gets the
    /// current snapshot of its cursor window and can decide to keep waiting or
    /// kill the process.
    pub async fn read_wait(
        &self,
        selector: ProcessSelector,
        cursor: Option<u64>,
        max_bytes: usize,
        wait: Duration,
    ) -> Result<ProcessReadResult, String> {
        if wait.is_zero() || cursor.is_none() {
            return self.read(selector, cursor, max_bytes).await;
        }
        if max_bytes == 0 {
            return Err("max_bytes must be greater than 0".into());
        }
        let process_id = self.selector_to_id(&selector)?;
        // Subscribe BEFORE reading so we cannot miss an Output/Exited/Killed
        // broadcast that lands between the initial check and entering recv().
        let mut events = self.subscribe();
        let initial = self
            .read(ProcessSelector::Id(process_id.clone()), cursor, max_bytes)
            .await?;
        if has_readable_progress(&initial) {
            return Ok(initial);
        }

        let clamped = wait.min(Duration::from_secs(MAX_READ_WAIT_SEC));
        let deadline = time::Instant::now()
            .checked_add(clamped)
            .unwrap_or_else(|| time::Instant::now() + Duration::from_secs(MAX_READ_WAIT_SEC));

        loop {
            let remaining = deadline.saturating_duration_since(time::Instant::now());
            if remaining.is_zero() {
                return self
                    .read(ProcessSelector::Id(process_id), cursor, max_bytes)
                    .await;
            }
            match time::timeout(remaining, events.recv()).await {
                Ok(Ok(event)) => {
                    let matches_id = match &event {
                        ProcessEvent::Output { process_id: id }
                        | ProcessEvent::Exited { process_id: id, .. }
                        | ProcessEvent::Killed { process_id: id } => id == &process_id,
                        ProcessEvent::Started { .. } | ProcessEvent::Ready { .. } => false,
                    };
                    if !matches_id {
                        continue;
                    }
                    let next = self
                        .read(ProcessSelector::Id(process_id.clone()), cursor, max_bytes)
                        .await?;
                    if has_readable_progress(&next) {
                        return Ok(next);
                    }
                }
                // Dropped events mean the buffer may already hold what we are
                // waiting for, so re-read instead of continuing to wait.
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    let next = self
                        .read(ProcessSelector::Id(process_id.clone()), cursor, max_bytes)
                        .await?;
                    if has_readable_progress(&next) {
                        return Ok(next);
                    }
                }
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => {
                    return self
                        .read(ProcessSelector::Id(process_id), cursor, max_bytes)
                        .await;
                }
            }
        }
    }

    pub async fn kill(&self, selector: ProcessSelector) -> Result<(), String> {
        let process_id = self.selector_to_id(&selector)?;
        let (pid, child, job, child_was_running) = {
            let mut processes = self.lock_processes();
            let process = processes
                .get_mut(&process_id)
                .ok_or_else(|| format!("process not found: {process_id}"))?;
            // A naturally exited direct child can still own a live Windows Job
            // Object (the `OnExitPolicy::Kill` record keeps it). `kill()` is an
            // explicit release point for that job, so a terminal record with a
            // job still has work to do; one without a job is a plain no-op.
            #[cfg(windows)]
            let has_job = process.job.is_some();
            #[cfg(not(windows))]
            let has_job = false;
            if is_terminal(&process.status) && !has_job {
                return Ok(());
            }
            let pid = process
                .child
                .as_ref()
                .and_then(|child| child.local_pid())
                .or(process.pid);
            // A terminal record keeps its terminal status; only a live one is
            // being killed by this call (and that is what the event reports).
            if !is_terminal(&process.status) {
                process.status = ProcessStatus::Killed;
                process.ready = false;
                process.end_time = Some(Instant::now());
            }
            // Whether there was a child at all decides the event: a process whose
            // waiter already observed the exit is not "killed" by this call.
            let had_child = process.child.is_some();
            let child = process.child.take();
            #[cfg(windows)]
            let job = process.job.take();
            #[cfg(not(windows))]
            let job = None;
            (pid, child, job, had_child)
        };
        if let Some(child) = child {
            // Signalling belongs to `terminate` for both shapes. Signalling here
            // as well would send SIGTERM twice and let the escalation run behind
            // its back.
            child.terminate(pid, job).await;
        } else if let Some(job) = job {
            // The direct child is already gone; the retained job is the only
            // authority left over the tree it still holds.
            if let Err(err) = job.terminate(1) {
                tracing::warn!(error = %err, "process: TerminateJobObject failed");
            }
        }
        if child_was_running {
            self.emit(ProcessEvent::Killed { process_id });
        }
        Ok(())
    }

    pub async fn shutdown(&self) -> Result<Vec<ManagedProcessSnapshot>, String> {
        self.shutting_down.store(true, Ordering::SeqCst);
        let ids = {
            let processes = self.lock_processes();
            // Every `Kill` record goes through `kill()`: a live one is killed, a
            // terminal one releases its retained Windows job handle (and is a
            // no-op when it holds none).
            processes
                .values()
                .filter(|process| process.on_exit == OnExitPolicy::Kill)
                .map(|process| process.process_id.clone())
                .collect::<Vec<_>>()
        };
        for process_id in ids {
            self.kill(ProcessSelector::Id(process_id)).await?;
        }
        let kept = {
            let processes = self.lock_processes();
            let mut kept = processes
                .values()
                .filter(|process| process.on_exit == OnExitPolicy::Keep)
                .map(Self::snapshot_process)
                .collect::<Vec<_>>();
            kept.sort_by_key(|snapshot| process_id_sort_key(&snapshot.process_id));
            kept
        };
        Ok(kept)
    }

    fn next_process_id(&self) -> String {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        format!("proc_{id}")
    }

    fn resolve_cwd(&self, cwd: Option<&PathBuf>) -> Result<PathBuf, String> {
        // Enforce that the working directory stays inside the configured roots.
        // `resolve_and_check_roots` resolves relative paths against the primary
        // root, canonicalizes, and rejects `../`/absolute/symlink escapes.
        // `SandboxPolicy::with_controller` sorts `writable_roots`, so an extra
        // root can sort before `self.root`; pin `self.root` at index 0.
        let mut roots = vec![self.root.clone()];
        roots.extend(
            self.sandbox
                .writable_roots()
                .iter()
                .filter(|root| *root != &self.root)
                .cloned(),
        );
        let requested = match cwd {
            Some(path) => path.to_string_lossy().into_owned(),
            None => {
                let canonical = self
                    .root
                    .canonicalize()
                    .map_err(|err| format!("invalid cwd {}: {err}", self.root.display()))?;
                return Ok(cwd_for_spawn(canonical));
            }
        };
        let resolved = match path_util::resolve_and_check_roots(&roots, &requested) {
            Ok(resolved) => resolved,
            Err(err) => {
                // `resolve_and_check_roots` is file-oriented: it checks the
                // candidate's parent, so a cwd that *is* a configured root has
                // its parent outside the root set. Accept it only when the
                // canonical directory itself is contained in a root.
                let candidate = if std::path::Path::new(&requested).is_absolute() {
                    PathBuf::from(&requested)
                } else {
                    self.root.join(&requested)
                };
                let canonical = candidate
                    .canonicalize()
                    .map_err(|_| format!("invalid cwd {requested}: {err}"))?;
                if path_util::contained_in_any(&canonical, &roots) {
                    canonical
                } else {
                    return Err(format!("invalid cwd {requested}: {err}"));
                }
            }
        };
        let resolved = cwd_for_spawn(resolved);
        if !resolved.is_dir() {
            return Err(format!("cwd is not a directory: {}", resolved.display()));
        }
        Ok(resolved)
    }

    fn selector_to_id(&self, selector: &ProcessSelector) -> Result<String, String> {
        match selector {
            ProcessSelector::Id(process_id) => {
                if self.lock_processes().contains_key(process_id) {
                    Ok(process_id.clone())
                } else {
                    Err(format!("process not found: {process_id}"))
                }
            }
            ProcessSelector::Name(name) => self
                .lock_processes()
                .values()
                .find(|process| process.name.as_deref() == Some(name.as_str()))
                .map(|process| process.process_id.clone())
                .ok_or_else(|| format!("process not found: {name}")),
        }
    }

    fn snapshot(&self, process_id: &str) -> Result<ManagedProcessSnapshot, String> {
        let processes = self.lock_processes();
        processes
            .get(process_id)
            .map(Self::snapshot_process)
            .ok_or_else(|| format!("process not found: {process_id}"))
    }

    fn snapshot_process(process: &ManagedProcess) -> ManagedProcessSnapshot {
        let elapsed_end = process.end_time.unwrap_or_else(Instant::now);
        ManagedProcessSnapshot {
            process_id: process.process_id.clone(),
            name: process.name.clone(),
            pid: process.pid,
            command: process.command.clone(),
            cwd: path_util::display_path(&process.cwd),
            status: process.status.clone(),
            ready: process.ready,
            on_exit: process.on_exit,
            exit_code: process.exit_code,
            elapsed_sec: elapsed_end.duration_since(process.start_time).as_secs_f32(),
            prevent_idle_sleep: process.prevent_idle_sleep,
        }
    }

    fn emit(&self, event: ProcessEvent) {
        let _ = self.events.send(event);
    }

    fn spawn_reader(
        self: &Arc<Self>,
        process_id: String,
        stream: StreamKind,
        reader: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
    ) {
        let Some(mut reader) = reader else {
            return;
        };
        // `Weak`: a reader task must never keep the manager alive past its last
        // owner. With a strong handle the manager could not drop while a child
        // still produced output, so the `Drop` fallback would never run. Once
        // the manager is gone there is nothing to append to; breaking out drops
        // the read end with the child.
        let manager = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut buf = [0_u8; 8192];
            loop {
                match reader.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        let Some(manager) = manager.upgrade() else {
                            break;
                        };
                        manager.append_output(&process_id, stream, &buf[..n]);
                    }
                    Err(_) => break,
                }
            }
        });
    }

    /// Forward the chunks an adopting caller's reader tasks are still producing
    /// into the record's ring buffers.
    ///
    /// Mirrors [`Self::spawn_reader`]: the task holds only a `Weak`, so it can
    /// never keep the manager alive past its last owner, and it aborts the
    /// underlying reader once the manager is gone.
    fn spawn_adopted_forward(
        self: &Arc<Self>,
        process_id: String,
        stream: StreamKind,
        rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
        mut stream_filter: Option<crate::shell::bash::StdoutStreamFilter>,
        reader_abort: tokio::task::AbortHandle,
    ) {
        let manager = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut rx = rx;
            if let Some(rx) = rx.as_mut() {
                while let Some(chunk) = rx.recv().await {
                    let bytes = match stream_filter.as_mut() {
                        Some(filter) => filter.push(&chunk),
                        None => chunk,
                    };
                    if bytes.is_empty() {
                        continue;
                    }
                    let Some(manager) = manager.upgrade() else {
                        // The table is gone: stop the reader so its pipe FD is
                        // released rather than lingering on a dead manager.
                        reader_abort.abort();
                        return;
                    };
                    manager.append_output(&process_id, stream, &bytes);
                }
            }
            // Channel EOF: the reader has finished, so flush whatever the filter
            // was still withholding. A resolved cwd sentinel is dropped here; any
            // other tail is real output the record must keep.
            if let Some(filter) = stream_filter.as_mut() {
                let tail = filter.finish();
                if !tail.is_empty()
                    && let Some(manager) = manager.upgrade()
                {
                    manager.append_output(&process_id, stream, &tail);
                }
            }
        });
    }

    fn append_output(&self, process_id: &str, stream: StreamKind, bytes: &[u8]) {
        {
            let mut processes = self.lock_processes();
            let Some(process) = processes.get_mut(process_id) else {
                return;
            };
            let start = process.output_cursor;
            process.output_cursor = process.output_cursor.saturating_add(bytes.len() as u64);
            match stream {
                StreamKind::Stdout => process.stdout.push_at(start, bytes),
                StreamKind::Stderr => process.stderr.push_at(start, bytes),
            }
        }
        self.emit(ProcessEvent::Output {
            process_id: process_id.to_owned(),
        });
    }

    fn spawn_waiter(self: &Arc<Self>, process_id: String) {
        // `Weak` for the same reason as `spawn_reader`: a live child's waiter
        // loops forever, so a strong handle would pin the manager and make the
        // `Drop` fallback unreachable exactly when it is needed.
        let manager = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(manager) = manager.upgrade() else {
                    return;
                };
                match manager.poll_waiter(&process_id) {
                    WaiterTick::Done => return,
                    WaiterTick::Running => {
                        // Release the strong handle before sleeping so the last
                        // owner's drop is not delayed by a polling tick.
                        drop(manager);
                        time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        });
    }

    /// One iteration of the exit waiter.
    ///
    /// Split out of the spawned task so the "no child left to wait for" case is
    /// testable: it is the difference between a waiter that stops and one that
    /// polls forever, and neither produces an event or an error to observe.
    fn poll_waiter(&self, process_id: &str) -> WaiterTick {
        // A `try_wait` does not yield, so it is safe to hold the process
        // mutex across it.
        let outcome = {
            let mut processes = self.lock_processes();
            match processes.get_mut(process_id) {
                Some(process) => match process.child.as_mut() {
                    Some(child) => child.try_exit(),
                    // `kill` took the child, or a previous tick already reported
                    // the exit. No child will ever exit now, so polling again can
                    // only repeat this same observation forever.
                    None => return WaiterTick::Done,
                },
                // The record is gone (pruned by a later `start`): nothing to watch.
                None => return WaiterTick::Done,
            }
        };
        let event = {
            let mut processes = self.lock_processes();
            let Some(process) = processes.get_mut(process_id) else {
                return WaiterTick::Done;
            };
            let Some(code) = outcome else {
                // Still running: keep polling. Returning here would stop the
                // waiter on the first tick and leave the process reported as
                // running forever.
                return WaiterTick::Running;
            };
            process.child = None;
            process.ready = false;
            process.end_time.get_or_insert_with(Instant::now);
            // `Killed` was recorded by `kill`, so the exit must be reported as a
            // kill rather than a normal exit with the signal-derived code.
            if matches!(process.status, ProcessStatus::Killed) {
                ProcessEvent::Killed {
                    process_id: process_id.to_owned(),
                }
            } else {
                process.status = ProcessStatus::Exited { code };
                process.exit_code = code;
                ProcessEvent::Exited {
                    process_id: process_id.to_owned(),
                    code,
                }
            }
        };
        self.emit(event);
        WaiterTick::Done
    }

    async fn wait_for_ready(&self, process_id: &str, pattern: &str, timeout: Duration) -> bool {
        let mut events = self.subscribe();
        if self.output_contains(process_id, pattern) {
            return true;
        }
        let Some(deadline) = time::Instant::now().checked_add(timeout) else {
            return false;
        };
        loop {
            let now = time::Instant::now();
            if now >= deadline {
                return self.output_contains(process_id, pattern);
            }
            match time::timeout_at(deadline, events.recv()).await {
                Ok(Ok(event)) => match event {
                    ProcessEvent::Output {
                        process_id: event_id,
                    }
                    | ProcessEvent::Started {
                        process_id: event_id,
                    }
                    | ProcessEvent::Ready {
                        process_id: event_id,
                    } => {
                        if event_id == process_id && self.output_contains(process_id, pattern) {
                            return true;
                        }
                    }
                    ProcessEvent::Exited {
                        process_id: event_id,
                        ..
                    }
                    | ProcessEvent::Killed {
                        process_id: event_id,
                    } => {
                        if event_id == process_id {
                            return self.output_contains(process_id, pattern);
                        }
                    }
                },
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    if self.output_contains(process_id, pattern) {
                        return true;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => {
                    return self.output_contains(process_id, pattern);
                }
            }
        }
    }

    fn output_contains(&self, process_id: &str, pattern: &str) -> bool {
        let processes = self.lock_processes();
        processes.get(process_id).is_some_and(|process| {
            let stdout = process.stdout.read_tail(DEFAULT_STREAM_CAP_BYTES);
            let stderr = process.stderr.read_tail(DEFAULT_STREAM_CAP_BYTES);
            stdout.text.contains(pattern) || stderr.text.contains(pattern)
        })
    }

    fn mark_ready_if_running(&self, process_id: &str) {
        let should_emit = {
            let mut processes = self.lock_processes();
            let Some(process) = processes.get_mut(process_id) else {
                return;
            };
            if matches!(
                process.status,
                ProcessStatus::Starting | ProcessStatus::Running | ProcessStatus::Ready
            ) {
                process.status = ProcessStatus::Ready;
                process.ready = true;
                true
            } else {
                false
            }
        };
        if should_emit {
            self.emit(ProcessEvent::Ready {
                process_id: process_id.to_owned(),
            });
        }
    }

    fn is_running(&self, process_id: &str) -> bool {
        let processes = self.lock_processes();
        processes.get(process_id).is_some_and(|process| {
            matches!(
                process.status,
                ProcessStatus::Starting | ProcessStatus::Running | ProcessStatus::Ready
            )
        })
    }

    fn next_output_cursor(&self, process_id: &str) -> Option<u64> {
        let processes = self.lock_processes();
        processes
            .get(process_id)
            .map(|process| process.output_cursor)
    }

    fn lock_processes(&self) -> std::sync::MutexGuard<'_, HashMap<String, ManagedProcess>> {
        self.processes.lock().unwrap_or_else(|err| err.into_inner())
    }
}

/// Synchronous safety net for the last owner of a manager.
///
/// Explicit `shutdown().await` is the graceful path (SIGTERM, grace period,
/// then SIGKILL); this destructor only runs when the last `Arc<ProcessManager>`
/// is dropped without it — e.g. an early return, a panic, or a caller that
/// never wired teardown. It must never block: no waiting, no grace period.
///
/// Only `OnExitPolicy::Kill` records are touched. A `Keep` process is, by
/// contract, meant to outlive the manager, so its group/job is left alone and
/// its handle is not signalled.
impl Drop for ProcessManager {
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let mut processes = self.lock_processes();
        for process in processes.values_mut() {
            if process.on_exit != OnExitPolicy::Kill {
                continue;
            }
            // `Killed` means an explicit `kill()` / `shutdown()` already
            // terminated and drained the group. Signalling the historical pid
            // again would be a PID-reuse hazard (the number may already belong
            // to an unrelated process group by the time the last owner drops).
            if matches!(process.status, ProcessStatus::Killed) {
                continue;
            }
            #[cfg(windows)]
            if let Some(job) = process.job.take() {
                if let Err(err) = job.terminate(1) {
                    tracing::warn!(error = %err, "process: TerminateJobObject failed during drop");
                }
            }
            #[cfg(unix)]
            if let Some(pgid) = process.drop_signal_target() {
                crate::process_group::signal_process_group(pgid, crate::process_group::SIGKILL);
            }
            if let Some(mut child) = process.child.take() {
                child.force_kill_sync();
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum StreamKind {
    Stdout,
    Stderr,
}

/// Start offset of the last `max_bytes` of `bytes`, pushed forward to a UTF-8
/// character boundary so a tail snapshot never begins with half a character.
fn tail_start_at_boundary(bytes: &[u8], max_bytes: usize) -> usize {
    let mut start = bytes.len().saturating_sub(max_bytes);
    while start < bytes.len() && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
        start += 1;
    }
    start
}

fn is_terminal(status: &ProcessStatus) -> bool {
    matches!(
        status,
        ProcessStatus::Exited { .. } | ProcessStatus::Killed | ProcessStatus::FailedToStart { .. }
    )
}

/// Whether a read result is worth returning immediately from `read_wait`:
/// it carries bytes past the requested cursor, or the process can produce no
/// more output.
fn has_readable_progress(result: &ProcessReadResult) -> bool {
    !result.stdout.is_empty() || !result.stderr.is_empty() || is_terminal(&result.status)
}

/// Whether this record holds a Windows Job Object that may still own a live
/// tree. On non-Windows there is no job, so a terminal record is always
/// reclaimable.
///
/// A failed accounting query is treated as "still owns a tree": dropping the
/// record would close the job handle and kill descendants we could not confirm
/// were gone.
fn holds_live_job_tree(process: &ManagedProcess) -> bool {
    #[cfg(windows)]
    {
        // Only a `Kill` record's job is meant to outlive the wrapper (and is
        // created with KILL_ON_JOB_CLOSE). A `Keep` record's job has
        // kill-on-close disabled, so dropping the record is harmless and must
        // not pin a managed-process slot forever.
        process.on_exit == OnExitPolicy::Kill
            && process
                .job
                .as_ref()
                .is_some_and(|job| job.active_process_count().map_or(true, |count| count > 0))
    }
    #[cfg(not(windows))]
    {
        let _ = process;
        false
    }
}

/// The working directory handed to `Command::current_dir`.
///
/// Windows canonicalization produces extended-length `\\?\` paths, which break
/// cmd.exe and external tools that receive the cwd as a plain path. Stripping
/// the verbatim prefix is a pure string operation (safe on every platform) so
/// the rule has one testable definition regardless of host OS.
fn cwd_for_spawn(path: PathBuf) -> PathBuf {
    yi_agent_paths::strip_verbatim_prefix(&path)
}

fn process_id_sort_key(process_id: &str) -> (u64, String) {
    let numeric = process_id
        .strip_prefix("proc_")
        .and_then(|suffix| suffix.parse().ok())
        .unwrap_or(u64::MAX);
    (numeric, process_id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Duration, sleep};

    fn sleep_for(secs: u32) -> String {
        if cfg!(windows) {
            format!("Start-Sleep -Seconds {secs}")
        } else {
            format!("sleep {secs}")
        }
    }

    fn sleep_30() -> String {
        sleep_for(30)
    }

    fn write_stdout(text: &str) -> String {
        if cfg!(windows) {
            format!("[Console]::Out.Write('{text}')")
        } else {
            format!("printf '{text}'")
        }
    }

    fn exit_with(code: i32) -> String {
        if cfg!(windows) {
            format!("cmd /c exit {code}")
        } else {
            format!("exit {code}")
        }
    }

    fn start_options(command: &str, name: &str) -> ProcessStartOptions {
        ProcessStartOptions {
            command: command.into(),
            name: Some(name.into()),
            cwd: None,
            env: Default::default(),
            on_exit: OnExitPolicy::Kill,
            ready_pattern: None,
            ready_timeout_sec: None,
            prevent_idle_sleep: false,
        }
    }

    async fn wait_until<F>(timeout: Duration, mut predicate: F)
    where
        F: FnMut() -> bool,
    {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if predicate() {
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert!(predicate());
    }

    /// 进程组 `pgid` 里仍存活的成员。组长被 reap 之后仍能用来探测子孙。
    /// 僵尸（`Z`）不算存活——它已被内核回收，不再占资源。
    #[cfg(unix)]
    fn group_members(pgid: u32) -> Vec<u32> {
        let output = std::process::Command::new("ps")
            .args(["-o", "pid=", "-o", "stat=", "-g", &pgid.to_string()])
            .output()
            .expect("ps");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let pid = fields.next()?.parse().ok()?;
                let stat = fields.next()?;
                (!stat.starts_with('Z')).then_some(pid)
            })
            .collect()
    }

    #[cfg(unix)]
    fn group_is_alive(pgid: u32) -> bool {
        group_members(pgid)
            .iter()
            .any(|pid| *pid != std::process::id())
    }

    /// 等到进程组里出现至少 `min` 个成员，返回观测到的成员数。
    #[cfg(unix)]
    async fn wait_until_group_size(pgid: u32, min: usize) -> usize {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let size = group_members(pgid).len();
            if size >= min {
                return size;
            }
            assert!(
                Instant::now() < deadline,
                "process group {pgid} never reached {min} members, saw {size}"
            );
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// 进程是否仍存在（不含僵尸：僵尸已被内核回收，不再占资源）。
    #[cfg(unix)]
    fn pid_exists(pid: u32) -> bool {
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps");
        let stat = String::from_utf8_lossy(&output.stdout).trim().to_string();
        !stat.is_empty() && !stat.starts_with('Z')
    }

    /// Kills a process group from a `Drop` guard so a failed assertion in the
    /// `Keep` test below never leaves a `sleep` behind.
    #[cfg(unix)]
    struct GroupKillGuard(u32);

    #[cfg(unix)]
    impl Drop for GroupKillGuard {
        fn drop(&mut self) {
            unsafe {
                libc::kill(-(self.0 as libc::pid_t), libc::SIGKILL);
                libc::kill(self.0 as libc::pid_t, libc::SIGKILL);
            }
        }
    }

    /// 最后一个 `Arc<ProcessManager>` 被丢弃（未显式 `shutdown()`）时，`Kill`
    /// 策略的进程组仍必须被同步收掉：整组连同后台子孙。
    #[cfg(unix)]
    #[tokio::test]
    async fn drop_reaps_kill_on_exit_process_group_without_explicit_shutdown() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let started = manager
            .start(start_options("(sleep 30) & wait", "kill-on-drop"))
            .await
            .unwrap();
        let pid = started.pid.expect("pid while running");
        // 先证明子孙真的起来了，否则「组为空」可能只是它还没 spawn。
        let group_size_before = wait_until_group_size(pid, 2).await;

        drop(manager);

        let deadline = Instant::now() + Duration::from_millis(2500);
        loop {
            if !group_is_alive(pid) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "ProcessManager::drop must reap the whole Kill process group (had {group_size_before} members), survivors: {:?}",
                group_members(pid)
            );
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// 显式 `kill()` / `shutdown()` 之后记录仍是 `Killed` 且保留历史 pid；
    /// `Drop` 不得再对它发信号（PID 复用会误杀无关进程组）。
    #[cfg(unix)]
    #[tokio::test]
    async fn drop_does_not_resignal_already_killed_process() {
        let temp = tempfile::tempdir().unwrap();
        let manager = std::sync::Arc::new(ProcessManager::new(temp.path().to_path_buf()));
        let started = manager
            .start(start_options(&sleep_for(30), "killed"))
            .await
            .unwrap();
        let pid = started.pid.expect("pid while running");
        assert!(
            manager
                .lock_processes()
                .get(&started.process_id)
                .and_then(|process| process.drop_signal_target())
                .is_some(),
            "a live Kill record must still be a drop target"
        );

        manager.shutdown().await.unwrap();

        let processes = manager.lock_processes();
        let record = processes
            .get(&started.process_id)
            .expect("record stays registered");
        assert!(
            matches!(record.status, ProcessStatus::Killed),
            "shutdown must mark the record Killed, got {:?}",
            record.status
        );
        assert_eq!(
            record.pid,
            Some(pid),
            "the historical pid stays recorded; that is why Drop must skip it"
        );
        assert_eq!(
            record.drop_signal_target(),
            None,
            "Drop must not re-signal a group an explicit kill/shutdown already drained"
        );
    }

    /// `Drop` 绝不能碰 `OnExitPolicy::Keep`：进程在 manager 消失后必须继续活着。
    #[cfg(unix)]
    #[tokio::test]
    async fn drop_preserves_keep_on_exit_process() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let mut keep_opts = start_options(&sleep_for(5), "keep-on-drop");
        keep_opts.on_exit = OnExitPolicy::Keep;
        let started = manager.start(keep_opts).await.unwrap();
        let pid = started.pid.expect("pid while running");
        let _cleanup = GroupKillGuard(pid);

        drop(manager);

        // 给 Drop 的实现充分时间跑完，确认它没有顺手杀掉 Keep 进程。
        sleep(Duration::from_millis(200)).await;
        assert!(
            pid_exists(pid),
            "Keep process {pid} must survive ProcessManager::drop"
        );
    }

    /// `resolve_cwd` 交给 `Command::current_dir` 的路径绝不能带 Windows 的
    /// `\\?\` 扩展前缀：带前缀的 cwd 会破坏 cmd.exe / 外部工具看到的路径。
    /// 判据是路径语法本身，与宿主平台无关，所以在 macOS/Linux 上同样可测。
    #[test]
    fn cwd_for_spawn_strips_the_windows_verbatim_prefix() {
        assert_eq!(
            cwd_for_spawn(PathBuf::from(r"\\?\C:\work\project")),
            PathBuf::from(r"C:\work\project")
        );
        assert_eq!(
            cwd_for_spawn(PathBuf::from(r"\\?\UNC\server\share\project")),
            PathBuf::from(r"\\server\share\project")
        );
        assert_eq!(
            cwd_for_spawn(PathBuf::from("/plain/unix/path")),
            PathBuf::from("/plain/unix/path")
        );
    }

    #[test]
    fn resolve_cwd_returns_a_path_without_a_verbatim_prefix() {
        let temp = tempfile::tempdir().unwrap();
        let sub = temp.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let root = temp.path().to_path_buf();
        let manager = ProcessManager::new(root.clone());

        let from_default = manager.resolve_cwd(None).expect("default cwd resolves");
        let from_root = manager
            .resolve_cwd(Some(&root))
            .expect("the root itself is a valid cwd");
        let from_sub = manager
            .resolve_cwd(Some(&sub))
            .expect("a subdirectory resolves");

        for resolved in [&from_default, &from_root, &from_sub] {
            assert!(
                !resolved.to_string_lossy().starts_with(r"\\?\"),
                "cwd must not carry a verbatim prefix: {}",
                resolved.display()
            );
            assert!(
                resolved.is_dir(),
                "resolved cwd must be a directory: {}",
                resolved.display()
            );
        }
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

    /// `OnExitPolicy::Kill` 的自然退出不能误杀孙进程：包装脚本自己退出了，但
    /// 它拉起的孙进程仍在跑，必须等到显式 `shutdown()`/`kill()` 才被收掉。
    #[cfg(windows)]
    #[tokio::test]
    async fn manager_kill_policy_keeps_the_grandchild_alive_after_the_wrapper_exits() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let grandchild_pid_file = temp.path().join("grandchild.pid");
        let command = format!(
            "$p = Start-Process -FilePath powershell.exe -ArgumentList '-NoLogo','-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden; Set-Content -Path '{}' -Value $p.Id; exit 0",
            grandchild_pid_file.display()
        );

        manager
            .start(start_options(&command, "wrapper"))
            .await
            .expect("start wrapper");

        // 先等孙进程的 pid 落盘（正面事件），断言才有区分度。
        let deadline = Instant::now() + Duration::from_secs(15);
        let grandchild = loop {
            if let Ok(text) = std::fs::read_to_string(&grandchild_pid_file)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "wrapper never reported the grandchild pid"
            );
            sleep(Duration::from_millis(20)).await;
        };

        // 包装脚本自然退出：直接子进程被 reap，但 Kill 策略的 job 必须留着，
        // 孙进程才能继续活着。
        wait_until(Duration::from_secs(10), || {
            manager
                .list()
                .iter()
                .any(|process| matches!(process.status, ProcessStatus::Exited { code: Some(0) }))
        })
        .await;
        assert!(
            windows_pid_alive(grandchild),
            "a natural wrapper exit must not kill the grandchild (pid {grandchild})"
        );

        manager.shutdown().await.expect("shutdown");
        let deadline = Instant::now() + Duration::from_secs(10);
        while windows_pid_alive(grandchild) && Instant::now() < deadline {
            sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !windows_pid_alive(grandchild),
            "shutdown must reclaim the retained job's grandchild (pid {grandchild})"
        );
    }

    #[tokio::test]
    async fn manager_start_read_and_kill_process() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let ready_cmd = if cfg!(windows) {
            "[Console]::Out.Write('ready'); Start-Sleep -Seconds 30".to_string()
        } else {
            "printf ready; sleep 30".to_string()
        };
        let mut opts = start_options(&ready_cmd, "server");
        opts.ready_pattern = Some("ready".into());
        opts.ready_timeout_sec = Some(5);

        let started = manager.start(opts).await.unwrap();

        assert_eq!(started.process_id, "proc_1");
        assert_eq!(started.status, ProcessStatus::Ready);
        assert!(started.ready);
        let output = manager
            .read(ProcessSelector::Id("proc_1".into()), None, 1024)
            .await
            .unwrap();
        assert!(output.stdout.contains("ready"));
        assert!(
            !output
                .stdout
                .contains(crate::shell::windows::CWD_SENTINEL_PREFIX),
            "managed process output must not leak the cwd sentinel: {:?}",
            output.stdout
        );
        assert!(
            !output
                .stderr
                .contains(crate::shell::windows::CWD_SENTINEL_PREFIX),
            "managed process stderr must not leak the cwd sentinel: {:?}",
            output.stderr
        );

        manager
            .kill(ProcessSelector::Id("proc_1".into()))
            .await
            .unwrap();
        let processes = manager.list();
        assert_eq!(processes[0].status, ProcessStatus::Killed);
    }

    #[tokio::test]
    async fn manager_rejects_duplicate_names() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());

        manager
            .start(start_options(&sleep_30(), "dup"))
            .await
            .unwrap();
        let err = manager
            .start(start_options(&sleep_30(), "dup"))
            .await
            .unwrap_err();

        assert!(err.contains("process name already exists"));
        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn manager_ready_timeout_keeps_process_running() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let mut opts = start_options(&sleep_30(), "slow");
        opts.ready_pattern = Some("never".into());
        opts.ready_timeout_sec = Some(1);

        let started = manager.start(opts).await.unwrap();

        assert_eq!(started.status, ProcessStatus::Running);
        assert!(!started.ready);
        assert!(
            started
                .start_warning
                .as_deref()
                .unwrap_or_default()
                .contains("readiness timeout")
        );
        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn manager_shutdown_kills_kill_policy_and_keeps_keep_policy() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        manager
            .start(start_options(&sleep_30(), "kill-me"))
            .await
            .unwrap();
        let mut keep_opts = start_options(&sleep_30(), "keep-me");
        keep_opts.on_exit = OnExitPolicy::Keep;
        manager.start(keep_opts).await.unwrap();

        let kept = manager.shutdown().await.unwrap();

        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].name.as_deref(), Some("keep-me"));
        let killed = manager
            .read(ProcessSelector::Name("kill-me".into()), None, 1024)
            .await
            .unwrap();
        assert_eq!(killed.status, ProcessStatus::Killed);

        manager
            .kill(ProcessSelector::Name("keep-me".into()))
            .await
            .unwrap();
        let keep = manager
            .read(ProcessSelector::Name("keep-me".into()), None, 1024)
            .await
            .unwrap();
        assert_eq!(keep.status, ProcessStatus::Killed);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn manager_kill_lets_the_child_shut_down_gracefully_before_killing() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let started = manager
            .start(start_options(
                "trap 'echo GRACEFUL_SHUTDOWN' TERM; sleep 300",
                "graceful",
            ))
            .await
            .unwrap();
        // 保证 child 已装好 handler 再发信号（未命中默认动作会直接终止）。
        sleep(Duration::from_millis(500)).await;

        manager
            .kill(ProcessSelector::Id(started.process_id.clone()))
            .await
            .unwrap();

        // 直接子进程必须先拿到 SIGTERM 并跑完自己的 handler，而不是一上来就被 SIGKILL。
        let out = manager
            .read(ProcessSelector::Id(started.process_id.clone()), None, 4096)
            .await
            .unwrap();
        assert!(
            out.stdout.contains("GRACEFUL_SHUTDOWN"),
            "kill must let the child handle SIGTERM, stdout was {:?}",
            out.stdout
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn manager_kill_reaps_grandchildren_that_ignore_sigterm() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        // shell 自任组长；孙进程刻意忽略 SIGTERM，只有整组升级到 SIGKILL 才能收掉它。
        let started = manager
            .start(start_options(
                "(trap '' TERM; exec sleep 300) & wait",
                "stubborn",
            ))
            .await
            .unwrap();
        let pid = started.pid.expect("pid while running");
        // 必须等到孙进程真的出现（组内比子孙只有组长时更多），否则「组为空」可能
        // 只是子孙还没起来，测试会假通过。
        let group_size_before = wait_until_group_size(pid, 2).await;

        manager
            .kill(ProcessSelector::Id(started.process_id.clone()))
            .await
            .unwrap();

        // 对整组发信号 0：还有任何成员存活就返回 0，整组清空才返回 -1。
        let deadline = Instant::now() + Duration::from_secs(10);
        while group_is_alive(pid) {
            assert!(
                Instant::now() < deadline,
                "kill must reap the whole process group (had {group_size_before} members), survivors: {:?}",
                group_members(pid)
            );
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// A killed process stops polling (no child left), and a naturally exited
    /// process is reported once and then stops polling. Together they pin both
    /// shapes of `poll_waiter`'s "no child means done" branch.
    #[tokio::test]
    async fn killed_and_exited_processes_stop_polling() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let mut events = manager.subscribe();

        let started = manager
            .start(start_options(&sleep_30(), "victim"))
            .await
            .unwrap();
        let process_id = started.process_id.clone();

        // A live child is the one case that must keep polling.
        assert_eq!(manager.poll_waiter(&process_id), WaiterTick::Running);

        manager
            .kill(ProcessSelector::Id(process_id.clone()))
            .await
            .unwrap();

        // After `kill` the record has no child: there is nothing left to wait for.
        assert!(
            manager
                .lock_processes()
                .get(&process_id)
                .expect("record survives the kill until the next start")
                .child
                .is_none(),
            "kill takes the child out of the record"
        );
        assert_eq!(
            manager.poll_waiter(&process_id),
            WaiterTick::Done,
            "a process with no child must not be polled again"
        );

        // `kill` already reported the kill; the waiter must not add a second event.
        let mut killed_events = 0;
        while let Ok(event) = time::timeout(Duration::from_millis(200), events.recv()).await {
            match event.expect("event channel stays open") {
                ProcessEvent::Killed { process_id: id } if id == process_id => {
                    killed_events += 1;
                }
                _ => {}
            }
        }
        assert_eq!(
            killed_events, 1,
            "the kill is reported exactly once, by `kill` itself"
        );

        // The naturally exited half: the observing tick reports once, then stops.
        let mut events = manager.subscribe();
        let started = manager
            .start(start_options(&exit_with(7), "short"))
            .await
            .unwrap();
        let process_id = started.process_id.clone();

        let mut exits = 0;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match time::timeout(Duration::from_millis(200), events.recv()).await {
                Ok(Ok(ProcessEvent::Exited {
                    process_id: id,
                    code,
                })) if id == process_id => {
                    assert_eq!(code, Some(7));
                    exits += 1;
                    // Keep draining briefly: a buggy tick could report twice.
                    while let Ok(Ok(event)) =
                        time::timeout(Duration::from_millis(300), events.recv()).await
                    {
                        match event {
                            ProcessEvent::Exited {
                                process_id: ref id, ..
                            } if *id == process_id => exits += 1,
                            _ => {}
                        }
                    }
                    break;
                }
                Ok(Ok(_)) => continue,
                Ok(Err(_)) | Err(_) => continue,
            }
        }
        assert_eq!(exits, 1, "the exit is reported exactly once");
        assert_eq!(
            manager.poll_waiter(&process_id),
            WaiterTick::Done,
            "once the exit was observed the tick is done"
        );
        assert!(matches!(
            manager.snapshot(&process_id).unwrap().status,
            ProcessStatus::Exited { code: Some(7) }
        ));
        manager.shutdown().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn manager_kill_does_not_return_until_the_process_is_gone() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        // 子进程收到 TERM 后要花 300ms 收尾：若 kill 发完信号就返回，断言会抓到它
        // 还在跑。用 `sleep 300` 抓不到——它被 SIGKILL 时是瞬时的。
        let started = manager
            .start(start_options(
                "trap 'sleep 0.3; exit 0' TERM; sleep 300",
                "slow",
            ))
            .await
            .unwrap();
        let pid = started.pid.expect("pid while running");
        sleep(Duration::from_millis(500)).await;

        manager
            .kill(ProcessSelector::Id(started.process_id.clone()))
            .await
            .unwrap();

        // `kill` 返回即意味着进程已经不在：状态说是终态、进程也必须真没了。
        assert!(
            !pid_exists(pid),
            "kill must not return while the child is still alive"
        );
    }

    #[tokio::test]
    async fn manager_shutdown_prevents_late_start_leak() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());

        manager.shutdown().await.unwrap();
        let err = manager
            .start(start_options(&sleep_30(), "late"))
            .await
            .unwrap_err();

        assert!(err.contains("process manager is shutting down"));
        assert!(manager.list().is_empty());
    }

    #[tokio::test]
    async fn manager_read_cursor_does_not_skip_slower_stderr() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let mixed_cmd = if cfg!(windows) {
            "[Console]::Out.Write('out'); Start-Sleep -Seconds 1; [Console]::Error.Write('err'); Start-Sleep -Seconds 30".to_string()
        } else {
            "printf out; sleep 1; printf err >&2; sleep 30".to_string()
        };
        let mut opts = start_options(&mixed_cmd, "mixed");
        opts.ready_pattern = Some("out".into());
        opts.ready_timeout_sec = Some(2);
        manager.start(opts).await.unwrap();

        let first = manager
            .read(ProcessSelector::Name("mixed".into()), None, 1024)
            .await
            .unwrap();
        assert!(first.stdout.contains("out"));
        assert!(first.stderr.is_empty());

        wait_until(Duration::from_secs(3), || {
            let output = futures::executor::block_on(manager.read(
                ProcessSelector::Name("mixed".into()),
                Some(first.next_cursor),
                1024,
            ))
            .unwrap();
            output.stderr.contains("err")
        })
        .await;
        let second = manager
            .read(
                ProcessSelector::Name("mixed".into()),
                Some(first.next_cursor),
                1024,
            )
            .await
            .unwrap();
        assert!(second.stdout.is_empty());
        assert!(second.stderr.contains("err"));

        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn manager_shutdown_leaves_exited_kill_policy_process_exited() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        manager
            .start(start_options(&write_stdout("done"), "short"))
            .await
            .unwrap();

        wait_until(Duration::from_secs(5), || {
            manager
                .list()
                .iter()
                .any(|process| matches!(process.status, ProcessStatus::Exited { code: Some(0) }))
        })
        .await;

        let kept = manager.shutdown().await.unwrap();

        assert!(kept.is_empty());
        let processes = manager.list();
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].status, ProcessStatus::Exited { code: Some(0) });
    }

    #[test]
    fn stream_ring_buffer_snapshot_and_window_reads() {
        let mut buf = StreamRingBuffer::new(32);
        buf.push(b"hello ");
        buf.push(b"world");

        let page = buf.read_tail(64);

        assert_eq!(page.text, "hello world");
        assert!(!page.data_lost);

        let mut dropped = StreamRingBuffer::new(64);
        dropped.push(b"abcdefghij");
        let page = dropped.read_tail(4);

        // Snapshot 取最近 4 字节,前面的 6 字节确实读不回来了,必须如实报告。
        assert_eq!(page.text, "ghij");
        assert!(page.data_lost);

        let mut windowed = StreamRingBuffer::new(1024);
        windowed.push_at(0, b"0123");
        windowed.push_at(4, b"4567");
        windowed.push_at(8, b"89");

        assert_eq!(windowed.read_window(0, 4, false).text, "0123");
        assert_eq!(windowed.read_window(4, 8, false).text, "4567");
        assert_eq!(windowed.read_window(8, 10, false).text, "89");
    }

    #[test]
    fn stream_ring_buffer_boundaries_and_loss_reporting() {
        let mut buf = StreamRingBuffer::new(6);
        buf.push_at(0, b"abcdef");
        buf.push_at(6, b"ghij");

        // "ab" 已被 cap 丢掉,从 0 读会真的漏数据。
        assert!(buf.lost_before(0));
        // 从现存最早位置读,没有丢失。
        assert!(!buf.lost_before(buf.loss_floor()));

        let mut chars = StreamRingBuffer::new(1024);
        chars.push_at(0, "中文字".as_bytes()); // 每个字 3 字节,共 9 字节

        // 窗口末落在"中"的字中间:回退到 3,让下一个窗口从"文"整字开始。
        assert_eq!(chars.boundary_end(0, 4), Some(3));
        // 正好落在字符边界上:无需调整。
        assert_eq!(chars.boundary_end(0, 3), None);

        assert_eq!(chars.read_window(0, 3, false).text, "中");
        assert_eq!(chars.read_window(3, 6, false).text, "文");
        assert_eq!(chars.read_window(6, 9, false).text, "字");

        // 只保留 4 字节会切在"文"中间,必须往前退到"字"。
        let page = chars.read_tail(4);
        assert_eq!(page.text, "字");
    }

    #[tokio::test]
    async fn manager_read_reports_loss_before_retained_window() {
        for stream in [StreamKind::Stdout, StreamKind::Stderr] {
            let temp = tempfile::tempdir().unwrap();
            let manager = ProcessManager::new(temp.path().to_path_buf());
            let started = manager
                .start(start_options(&sleep_30(), "trimmed"))
                .await
                .unwrap();
            {
                let mut processes = manager.lock_processes();
                let process = processes.get_mut(&started.process_id).unwrap();
                process.stdout = StreamRingBuffer::new(4);
                process.stderr = StreamRingBuffer::new(4);
            }
            manager.append_output(&started.process_id, stream, b"abcdef");
            let stale = manager
                .read(ProcessSelector::Id(started.process_id.clone()), Some(0), 2)
                .await
                .unwrap();
            let fresh = manager
                .read(ProcessSelector::Id(started.process_id), Some(2), 2)
                .await
                .unwrap();
            manager.shutdown().await.unwrap();

            assert_eq!(format!("{}{}", stale.stdout, stale.stderr), "cd");
            assert_eq!(stale.next_cursor, 4);
            assert!(
                stale.truncated,
                "discarded prefix must be reported: {stale:?}"
            );
            assert!(
                !fresh.truncated,
                "reading from retained boundary loses no bytes"
            );
        }
    }

    #[tokio::test]
    async fn manager_read_rejects_zero_max_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let started = manager
            .start(start_options(&sleep_30(), "zero-budget"))
            .await
            .unwrap();
        manager.append_output(&started.process_id, StreamKind::Stdout, b"output");
        let snapshot = manager
            .read(ProcessSelector::Id(started.process_id.clone()), None, 0)
            .await;
        let page = manager
            .read(ProcessSelector::Id(started.process_id), Some(0), 0)
            .await;
        manager.shutdown().await.unwrap();

        for result in [snapshot, page] {
            let err = result.expect_err("zero byte reads must fail rather than stall the cursor");
            assert!(err.contains("max_bytes must be greater than 0"), "{err}");
        }
    }

    #[tokio::test]
    async fn manager_read_pages_incrementally_without_gaps() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        manager
            .start(start_options(&write_stdout("0123456789"), "paged"))
            .await
            .unwrap();
        wait_until(Duration::from_secs(3), || {
            manager
                .list()
                .iter()
                .any(|p| p.status == ProcessStatus::Exited { code: Some(0) })
        })
        .await;

        let mut collected = String::new();
        let mut cursor = Some(0u64);
        for _ in 0..8 {
            let out = manager
                .read(ProcessSelector::Name("paged".into()), cursor, 4)
                .await
                .unwrap();
            if out.stdout.is_empty() {
                break;
            }
            collected.push_str(&out.stdout);
            cursor = Some(out.next_cursor);
        }

        assert_eq!(collected, "0123456789");
    }

    #[tokio::test]
    async fn manager_read_always_advances_the_cursor() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        // 非法 UTF-8 字节渲染成 3 字节的 U+FFFD,max_bytes=1 时按渲染长度收窗口
        // 会把它整段裁掉。游标必须仍然前进,否则轮询方会永远停在同一位置。
        let binary_cmd = if cfg!(windows) {
            "$b = [byte[]](0xff, 0xfe); [Console]::OpenStandardOutput().Write($b, 0, 2)".to_string()
        } else {
            r#"printf '\xff\xfe'"#.to_string()
        };
        manager
            .start(start_options(&binary_cmd, "binary"))
            .await
            .unwrap();
        wait_until(Duration::from_secs(5), || {
            manager
                .list()
                .iter()
                .any(|p| matches!(p.status, ProcessStatus::Exited { .. }))
        })
        .await;

        let mut cursor = 0u64;
        for _ in 0..4 {
            let out = manager
                .read(ProcessSelector::Name("binary".into()), Some(cursor), 1)
                .await
                .unwrap();
            if out.next_cursor == cursor {
                assert_eq!(
                    out.next_cursor, 2,
                    "游标停住了: {} (text={:?})",
                    out.next_cursor, out.stdout
                );
                break;
            }
            cursor = out.next_cursor;
        }
        assert_eq!(cursor, 2, "两个非法字节必须被分页读完");
    }

    #[tokio::test]
    async fn manager_read_advances_past_a_char_wider_than_max_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        // 单个汉字 3 字节。max_bytes=1 时窗口装不下它:无论如何都要让游标前进,
        // 否则轮询方永远读同一位置(死循环),而整字返回只是稍微超一点上限。
        manager
            .start(start_options(&write_stdout("中"), "wide-char"))
            .await
            .unwrap();
        wait_until(Duration::from_secs(5), || {
            manager
                .list()
                .iter()
                .any(|p| matches!(p.status, ProcessStatus::Exited { .. }))
        })
        .await;

        let out = manager
            .read(ProcessSelector::Name("wide-char".into()), Some(0), 1)
            .await
            .unwrap();

        assert_eq!(out.stdout, "中", "整字返回,不得切成 U+FFFD");
        assert_eq!(out.next_cursor, 3, "游标必须越过这个字");
    }

    #[tokio::test]
    async fn manager_read_does_not_mark_truncated_for_fresh_cursor() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        // stdout 在前、stderr 在后:两条流都完整保留,游标 0 一定能读到全部。
        let interleaved_cmd = if cfg!(windows) {
            r#"[Console]::Out.Write("O1`n"); Start-Sleep -Milliseconds 200; [Console]::Error.Write("E1`n")"#
                .to_string()
        } else {
            "printf 'O1\n'; sleep 0.2; printf 'E1\n' >&2".to_string()
        };
        manager
            .start(start_options(&interleaved_cmd, "interleaved"))
            .await
            .unwrap();
        wait_until(Duration::from_secs(5), || {
            manager
                .list()
                .iter()
                .any(|p| matches!(p.status, ProcessStatus::Exited { .. }))
        })
        .await;

        let out = manager
            .read(ProcessSelector::Name("interleaved".into()), Some(0), 1024)
            .await
            .unwrap();

        assert_eq!(out.stdout, "O1\n");
        assert_eq!(out.stderr, "E1\n");
        assert!(
            !out.truncated,
            "两条流都完整返回,不应误报 truncated: {out:?}"
        );
    }

    #[tokio::test]
    async fn manager_read_keeps_stderr_after_stdout_exceeds_cap() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        // stdout 远超单流 256 KiB 上限,stderr 写在最后。共享游标若跳过头,
        // 这条错误信息会被永久跳过。
        let overflow_cmd = if cfg!(windows) {
            "[Console]::Out.Write([string]::new('o', 300000)); [Console]::Error.Write('ERRMARK')"
                .to_string()
        } else {
            r#"sh -c 'head -c 300000 /dev/zero | tr "\0" "o"; printf "ERRMARK" >&2'"#.to_string()
        };
        manager
            .start(start_options(&overflow_cmd, "overflow"))
            .await
            .unwrap();
        wait_until(Duration::from_secs(10), || {
            manager
                .list()
                .iter()
                .any(|p| matches!(p.status, ProcessStatus::Exited { .. }))
        })
        .await;

        let mut stderr = String::new();
        let mut cursor = Some(0u64);
        for _ in 0..12 {
            let out = manager
                .read(ProcessSelector::Name("overflow".into()), cursor, 64 * 1024)
                .await
                .unwrap();
            stderr.push_str(&out.stderr);
            if out.next_cursor <= cursor.unwrap_or(0) && out.stdout.is_empty() {
                break;
            }
            cursor = Some(out.next_cursor);
        }

        assert!(
            stderr.contains("ERRMARK"),
            "stdout 溢出后 stderr 仍必须可读,实际: {stderr:?}"
        );
    }

    #[tokio::test]
    async fn manager_start_reclaims_slots_from_exited_processes() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());

        let done = write_stdout("done");
        for i in 0..16 {
            manager
                .start(start_options(&done, &format!("short-{i}")))
                .await
                .unwrap();
        }
        wait_until(Duration::from_secs(10), || {
            manager
                .list()
                .iter()
                .filter(|p| matches!(p.status, ProcessStatus::Exited { .. }))
                .count()
                == 16
        })
        .await;

        // 已退出的进程占着槽位却永远不再产生输出,必须能被回收。
        manager
            .start(start_options(&sleep_30(), "after-eviction"))
            .await
            .expect("terminal processes must not exhaust the slot budget");

        manager.shutdown().await.unwrap();
    }

    /// A child spawned outside the manager's table the way `BashTool` spawns its
    /// shell: piped streams drained by two reader tasks into channels. This is
    /// exactly the handoff state `ProcessManager::adopt` receives.
    struct AdoptableChild {
        child: tokio::process::Child,
        stdout_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
        stderr_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
        stdout_reader: tokio::task::JoinHandle<()>,
        stderr_reader: tokio::task::JoinHandle<()>,
    }

    async fn spawn_adoptable(manager: &ProcessManager, command: &str) -> AdoptableChild {
        let cwd = manager.root.clone();
        let (program, args) = manager
            .sandbox
            .process_command(command, &cwd)
            .expect("shell wrapper");
        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .current_dir(&cwd)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        configure_process_group_die_with_parent(&mut cmd);
        #[cfg(windows)]
        crate::process_group::configure_tokio_no_window(&mut cmd);
        let mut child = cmd.spawn().expect("spawn adoptable child");
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        let (stdout_tx, stdout_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        let (stderr_tx, stderr_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        let stdout_reader = tokio::spawn(async move {
            let mut stdout = stdout;
            let mut buf = [0_u8; 4096];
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
            let mut buf = [0_u8; 4096];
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
        AdoptableChild {
            child,
            stdout_rx: Some(stdout_rx),
            stderr_rx: Some(stderr_rx),
            stdout_reader,
            stderr_reader,
        }
    }

    impl AdoptableChild {
        fn into_adopt_request(
            self,
            command: &str,
            cwd: PathBuf,
            initial_stdout: Vec<u8>,
            initial_stderr: Vec<u8>,
        ) -> ProcessAdoptRequest {
            ProcessAdoptRequest {
                command: command.to_owned(),
                cwd,
                pid: self.child.id(),
                child: self.child,
                #[cfg(windows)]
                job: None,
                start_time: Instant::now(),
                initial_stdout,
                initial_stderr,
                stdout_rx: self.stdout_rx,
                stderr_rx: self.stderr_rx,
                stdout_filter: crate::shell::bash::StdoutStreamFilter::new(),
                stdout_reader: self.stdout_reader,
                stderr_reader: self.stderr_reader,
                on_exit: OnExitPolicy::Kill,
                prevent_idle_sleep: false,
            }
        }
    }

    /// Terminates the handles a rejected `adopt` handed back, so a failed
    /// adoption leaves neither a process nor a reader task behind.
    async fn terminate_rejected_adoption(err: ProcessAdoptError) {
        let mut child = err.child;
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            crate::process_group::signal_process_group(pid, crate::process_group::SIGKILL);
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
        err.stdout_reader.abort();
        err.stderr_reader.abort();
    }

    #[tokio::test]
    async fn adopt_transfers_live_process_initial_buffers_and_streams_further_output() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let command = if cfg!(windows) {
            "[Console]::Out.Write(\"before`n\"); Start-Sleep -Milliseconds 300; [Console]::Out.Write(\"after`n\")"
        } else {
            "printf 'before\\n'; sleep 0.3; printf 'after\\n'"
        };
        let mut raw = spawn_adoptable(&manager, command).await;

        // Bytes the caller already showed the user before the handoff.
        let mut initial_stdout = Vec::new();
        while initial_stdout.len() < b"before\n".len() {
            let chunk = time::timeout(
                Duration::from_secs(5),
                raw.stdout_rx.as_mut().unwrap().recv(),
            )
            .await
            .expect("initial stdout chunk within 5s")
            .expect("stdout channel still open");
            initial_stdout.extend_from_slice(&chunk);
        }
        assert_eq!(initial_stdout, b"before\n".to_vec());

        let request = raw.into_adopt_request(
            command,
            temp.path().to_path_buf(),
            initial_stdout.clone(),
            Vec::new(),
        );
        let adopted = match manager.adopt(request) {
            Ok(adopted) => adopted,
            Err(err) => panic!("adopt must accept a healthy live process: {}", err.reason),
        };
        assert_eq!(
            adopted.next_cursor,
            initial_stdout.len() as u64,
            "the cursor must resume exactly where the initial buffer ends"
        );

        let mut cursor = adopted.next_cursor;
        let mut received = String::new();
        let mut status;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let page = manager
                .read(
                    ProcessSelector::Id(adopted.process_id.clone()),
                    Some(cursor),
                    4096,
                )
                .await
                .unwrap();
            received.push_str(&page.stdout);
            cursor = page.next_cursor;
            status = page.status;
            if received == "after\n" && matches!(status, ProcessStatus::Exited { .. }) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "adopted process never streamed its remaining output: {received:?} ({status:?})"
            );
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            received, "after\n",
            "only post-handoff bytes may follow the cursor; the prefix must not replay"
        );
        assert_eq!(status, ProcessStatus::Exited { code: Some(0) });
        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn adopt_returns_handles_on_shutting_down_without_leaking() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let command = sleep_for(30);
        let raw = spawn_adoptable(&manager, &command).await;
        let pid = raw.child.id();
        manager.shutdown().await.unwrap();

        let request =
            raw.into_adopt_request(&command, temp.path().to_path_buf(), Vec::new(), Vec::new());
        let err = match manager.adopt(request) {
            Ok(_) => panic!("adopt must refuse once the manager is shutting down"),
            Err(err) => err,
        };
        assert!(
            err.reason.contains("shutting down"),
            "the refusal must explain itself, got {:?}",
            err.reason
        );
        assert!(
            manager.list().is_empty(),
            "a rejected adoption must not register a record"
        );

        terminate_rejected_adoption(err).await;

        #[cfg(unix)]
        if let Some(pid) = pid {
            wait_until(Duration::from_secs(5), || !pid_exists(pid)).await;
        }
        #[cfg(not(unix))]
        let _ = pid;
    }

    #[tokio::test]
    async fn adopt_respects_max_managed_processes_cap() {
        assert_eq!(
            MAX_MANAGED_PROCESSES, 32,
            "the slot cap is part of the contract"
        );
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        {
            // Fill every slot with a live-looking record: `Running` is not
            // terminal, so the prune inside `adopt` must not reclaim them.
            let mut processes = manager.lock_processes();
            for index in 0..MAX_MANAGED_PROCESSES {
                let process_id = format!("proc_fill_{index}");
                processes.insert(
                    process_id.clone(),
                    ManagedProcess {
                        process_id,
                        name: None,
                        pid: None,
                        command: "fill".into(),
                        cwd: temp.path().to_path_buf(),
                        status: ProcessStatus::Running,
                        ready: false,
                        on_exit: OnExitPolicy::Kill,
                        exit_code: None,
                        start_time: Instant::now(),
                        end_time: None,
                        output_cursor: 0,
                        stdout: StreamRingBuffer::new(1024),
                        stderr: StreamRingBuffer::new(1024),
                        child: None,
                        #[cfg(windows)]
                        job: None,
                        prevent_idle_sleep: false,
                    },
                );
            }
        }

        let command = sleep_for(30);
        let raw = spawn_adoptable(&manager, &command).await;
        let request =
            raw.into_adopt_request(&command, temp.path().to_path_buf(), Vec::new(), Vec::new());
        let err = match manager.adopt(request) {
            Ok(_) => panic!("adopt must refuse when every slot is taken"),
            Err(err) => err,
        };
        assert!(
            err.reason.contains("maximum managed process count"),
            "unexpected refusal reason: {:?}",
            err.reason
        );
        assert_eq!(
            manager.list().len(),
            MAX_MANAGED_PROCESSES,
            "a refused adoption must not add a record"
        );

        terminate_rejected_adoption(err).await;
    }

    /// Boot token, then a short pause, then `late` — used to prove `read_wait`
    /// wakes on output that had not arrived yet when the call started.
    fn boot_then_late() -> String {
        if cfg!(windows) {
            "[Console]::Out.Write('boot'); Start-Sleep -Milliseconds 250; \
             [Console]::Out.Write('late-token'); Start-Sleep -Seconds 30"
                .to_string()
        } else {
            "printf boot; sleep 0.25; printf late-token; sleep 30".to_string()
        }
    }

    #[tokio::test]
    async fn read_wait_returns_immediately_when_output_already_available() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let command = format!("{}; {}", write_stdout("hello-token"), sleep_30());
        let started = manager
            .start(start_options(&command, "buffered"))
            .await
            .unwrap();
        let process_id = started.process_id;
        wait_until(Duration::from_secs(5), || {
            manager.output_contains(&process_id, "hello-token")
        })
        .await;

        let before = Instant::now();
        let result = manager
            .read_wait(
                ProcessSelector::Id(process_id.clone()),
                Some(0),
                4096,
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        let elapsed = before.elapsed();

        assert_eq!(result.stdout, "hello-token");
        assert!(
            elapsed < Duration::from_millis(200),
            "buffered output must return without waiting, took {elapsed:?}"
        );

        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn read_wait_blocks_until_new_output_arrives() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let command = boot_then_late();
        let started = manager
            .start(start_options(&command, "late"))
            .await
            .unwrap();
        let process_id = started.process_id;
        wait_until(Duration::from_secs(5), || {
            manager.output_contains(&process_id, "boot")
        })
        .await;
        let cursor = manager
            .next_output_cursor(&process_id)
            .expect("started process has a cursor");

        let before = Instant::now();
        let result = manager
            .read_wait(
                ProcessSelector::Id(process_id.clone()),
                Some(cursor),
                4096,
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        let elapsed = before.elapsed();

        assert!(
            result.stdout.contains("late-token"),
            "expected the late chunk, got {:?}",
            result.stdout
        );
        assert!(
            !result.stdout.contains("boot"),
            "read_wait must resume at the cursor, got {:?}",
            result.stdout
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "read_wait must wake on new output, took {elapsed:?}"
        );

        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn read_wait_blocks_until_process_exits_without_output() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let command = if cfg!(windows) {
            "Start-Sleep -Milliseconds 250".to_string()
        } else {
            "sleep 0.25".to_string()
        };
        let started = manager
            .start(start_options(&command, "silent-exit"))
            .await
            .unwrap();
        let process_id = started.process_id;

        let before = Instant::now();
        let result = manager
            .read_wait(
                ProcessSelector::Id(process_id.clone()),
                Some(0),
                4096,
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        let elapsed = before.elapsed();

        assert_eq!(result.status, ProcessStatus::Exited { code: Some(0) });
        assert!(result.stdout.is_empty() && result.stderr.is_empty());
        assert!(
            elapsed < Duration::from_secs(3),
            "read_wait must wake on process exit, took {elapsed:?}"
        );

        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn read_wait_returns_empty_result_on_timeout() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let command = sleep_30();
        let started = manager
            .start(start_options(&command, "quiet"))
            .await
            .unwrap();
        let process_id = started.process_id;

        let before = Instant::now();
        let result = manager
            .read_wait(
                ProcessSelector::Id(process_id.clone()),
                Some(0),
                4096,
                Duration::from_millis(200),
            )
            .await
            .unwrap();
        let elapsed = before.elapsed();

        assert_eq!(result.status, ProcessStatus::Running);
        assert!(result.stdout.is_empty(), "got {:?}", result.stdout);
        assert!(result.stderr.is_empty(), "got {:?}", result.stderr);
        assert!(
            elapsed >= Duration::from_millis(150) && elapsed < Duration::from_secs(3),
            "read_wait must wait for its own timeout, took {elapsed:?}"
        );

        manager.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod sleep_hardening_tests {
    use super::*;
    use tokio::time::{Duration, sleep};

    fn sleep_for(secs: u32) -> String {
        if cfg!(windows) {
            format!("Start-Sleep -Seconds {secs}")
        } else {
            format!("sleep {secs}")
        }
    }

    fn sleep_30() -> String {
        sleep_for(30)
    }

    fn options(command: &str, name: &str) -> ProcessStartOptions {
        ProcessStartOptions {
            command: command.into(),
            name: Some(name.into()),
            cwd: None,
            env: Default::default(),
            on_exit: OnExitPolicy::Kill,
            ready_pattern: None,
            ready_timeout_sec: None,
            prevent_idle_sleep: false,
        }
    }

    /// B2/B3：意图只按状态判定活跃，不因终态被抹掉。
    ///
    /// 直接改记录里的 `status` 覆盖全部 6 态：这是纯状态谓词，不需要真实进程。
    #[tokio::test]
    async fn sleep_hardening_predicate_covers_every_status() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        // 先起一个真实进程拿到一条记录，再在锁内直接改它的状态与意图——
        // 这样不依赖 `start` 之外的任何新入口。
        manager.start(options(&sleep_for(300), "st")).await.unwrap();

        let cases = [
            (ProcessStatus::Starting, true),
            (ProcessStatus::Running, true),
            (ProcessStatus::Ready, true),
            (ProcessStatus::Exited { code: Some(0) }, false),
            (ProcessStatus::Killed, false),
            (
                ProcessStatus::FailedToStart {
                    reason: "boom".into(),
                },
                false,
            ),
        ];
        for (status, expected) in cases {
            {
                let mut processes = manager.lock_processes();
                let process = processes.values_mut().next().expect("one record");
                process.prevent_idle_sleep = true;
                process.status = status.clone();
            }
            assert_eq!(
                manager.has_sleep_preventing_processes(),
                expected,
                "status {status:?} with prevent_idle_sleep=true must yield {expected}"
            );
            // 终态也保留原意图：这是「只记录意图、不按状态抹掉」的判据。
            assert!(
                manager.list()[0].prevent_idle_sleep,
                "the intent must survive the terminal status {status:?}"
            );
        }

        // false 的任何活跃状态都不算忙。
        {
            let mut processes = manager.lock_processes();
            let process = processes.values_mut().next().expect("one record");
            process.prevent_idle_sleep = false;
            process.status = ProcessStatus::Running;
        }
        assert!(!manager.has_sleep_preventing_processes());

        manager.shutdown().await.unwrap();
    }

    /// B1–B4 的真实路径：门闩进程保持活跃 ⇒ true；写完门闩到终态 ⇒ false；
    /// 且 ready 终态前后 `list` / `read` / `start` 三处读回都等于 `true`。
    ///
    /// 用「读一行 stdin 再退出」会因 `stdin` 是 null 而立即结束，**不能**用它保持
    /// 活跃；这里用临时文件门闩。
    #[tokio::test]
    async fn sleep_hardening_gated_process_reports_the_intent_end_to_end() {
        let temp = tempfile::tempdir().unwrap();
        let gate = temp.path().join("done");
        let manager = ProcessManager::new(temp.path().to_path_buf());

        let gated_cmd = if cfg!(windows) {
            "[Console]::Out.Write('READY'); while (-not (Test-Path -LiteralPath $env:DONE)) { Start-Sleep -Milliseconds 20 }".to_string()
        } else {
            "printf READY; while [ ! -e \"$DONE\" ]; do sleep 0.02; done".to_string()
        };
        let mut opts = options(&gated_cmd, "gated");
        opts.env.insert("DONE".into(), gate.display().to_string());
        opts.ready_pattern = Some("READY".into());
        opts.ready_timeout_sec = Some(5);
        opts.prevent_idle_sleep = true;

        let started = manager.start(opts).await.expect("the gated process starts");
        assert!(
            started.prevent_idle_sleep,
            "start result must carry the intent"
        );
        assert!(started.ready, "the gate printed READY");
        assert!(
            manager.has_sleep_preventing_processes(),
            "a ready, gated, opted-in process must count as busy"
        );

        let listed = manager.list();
        assert!(listed[0].prevent_idle_sleep, "list must carry the intent");
        assert!(
            matches!(listed[0].status, ProcessStatus::Ready),
            "readiness is not a terminal state, got {:?}",
            listed[0].status
        );

        let read = manager
            .read(ProcessSelector::Name("gated".into()), None, 4096)
            .await
            .unwrap();
        assert!(read.prevent_idle_sleep, "read must carry the intent");

        // 放行：写门闩，等它真的进入终态。
        std::fs::write(&gate, b"go").unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let terminal = manager
                .list()
                .first()
                .is_some_and(|p| matches!(p.status, ProcessStatus::Exited { .. }));
            if terminal {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the gated process must exit after the gate is written"
            );
            sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !manager.has_sleep_preventing_processes(),
            "a terminal process must not keep the machine awake"
        );
        assert!(
            manager.list()[0].prevent_idle_sleep,
            "the intent is retained even after exit"
        );

        manager.shutdown().await.unwrap();
    }

    /// B4：默认 false 的常驻进程不算忙。
    #[tokio::test]
    async fn sleep_hardening_default_false_process_is_not_busy() {
        let temp = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let started = manager
            .start(options(&sleep_30(), "resident"))
            .await
            .unwrap();
        assert!(!started.prevent_idle_sleep, "the default is false");
        assert!(
            !manager.has_sleep_preventing_processes(),
            "an opted-out process must never count as busy"
        );
        manager.shutdown().await.unwrap();
    }

    #[test]
    fn resolve_cwd_accepts_configured_root_and_descendant() {
        let temp = tempfile::tempdir().unwrap();
        let subdir = temp.path().join("subdir");
        std::fs::create_dir(&subdir).unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());

        let root = manager.resolve_cwd(None).expect("root cwd is allowed");
        assert_eq!(root, temp.path().canonicalize().unwrap());

        let resolved = manager
            .resolve_cwd(Some(&subdir))
            .expect("descendant cwd is allowed");
        assert_eq!(resolved, subdir.canonicalize().unwrap());
    }

    #[test]
    fn resolve_cwd_rejects_paths_outside_configured_roots() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let manager = ProcessManager::new(temp.path().to_path_buf());
        let outside = outside.path().canonicalize().unwrap();

        let err = manager
            .resolve_cwd(Some(&outside))
            .expect_err("cwd outside configured roots must be rejected");
        assert!(
            err.contains("escape") || err.contains("cwd"),
            "error should name the rejected cwd, got: {err}"
        );

        let relative_escape = PathBuf::from("../outside");
        assert!(
            manager.resolve_cwd(Some(&relative_escape)).is_err(),
            "relative ../ escape must be rejected"
        );
    }

    #[test]
    fn resolve_cwd_accepts_extra_configured_root() {
        let temp = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let sandbox = SandboxPolicy::new(
            SandboxMode::WorkspaceWrite,
            temp.path(),
            vec![extra.path().to_path_buf()],
        );
        let manager = ProcessManager::with_sandbox(temp.path().to_path_buf(), sandbox);
        let extra = extra.path().canonicalize().unwrap();

        let resolved = manager
            .resolve_cwd(Some(&extra))
            .expect("extra writable root is a configured cwd root");
        assert_eq!(resolved, extra);
    }

    #[test]
    fn resolve_cwd_resolves_relative_against_root_when_extra_root_sorts_first() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("zz-root");
        let extra = base.join("aa-extra");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(extra.join("sub")).unwrap();
        assert!(
            extra < root,
            "precondition: extra root must sort before the manager root"
        );
        let sandbox = SandboxPolicy::new(SandboxMode::WorkspaceWrite, &root, vec![extra.clone()]);
        // `with_controller` sorts writable_roots, so `extra` becomes index 0.
        assert_eq!(sandbox.writable_roots()[0], extra);
        let manager = ProcessManager::with_sandbox(root.clone(), sandbox);

        let resolved = manager
            .resolve_cwd(Some(&PathBuf::from("sub")))
            .expect("relative cwd under manager root must resolve");
        assert_eq!(resolved, root.join("sub"));
    }

    #[test]
    fn snapshot_cwd_strips_verbatim_prefix() {
        let process = ManagedProcess {
            process_id: "proc_1".into(),
            name: None,
            pid: Some(1),
            command: "x".into(),
            cwd: PathBuf::from(r"\\?\C:\repo"),
            status: ProcessStatus::Running,
            ready: false,
            on_exit: OnExitPolicy::Kill,
            exit_code: None,
            start_time: Instant::now(),
            end_time: None,
            output_cursor: 0,
            stdout: StreamRingBuffer::new(1024),
            stderr: StreamRingBuffer::new(1024),
            child: None,
            prevent_idle_sleep: false,
        };
        let snapshot = ProcessManager::snapshot_process(&process);
        assert_eq!(snapshot.cwd, r"C:\repo");
    }

    #[test]
    fn job_active_count_drained_requires_ok_zero() {
        assert!(job_reports_drained(Ok(0)));
        assert!(!job_reports_drained(Ok(1)));
        assert!(
            !job_reports_drained(Err(std::io::Error::other("query failed"))),
            "a failed job query must not be treated as drained"
        );
    }
}
