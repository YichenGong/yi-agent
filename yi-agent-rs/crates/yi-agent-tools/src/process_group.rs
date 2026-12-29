//! 进程组机制：让工具 spawn 的子进程自成进程组，并能整组回收。
//!
//! 只放「机制」，不放策略：发什么信号、何时发，由各调用点决定。

use tokio::process::Command;

/// `SIGKILL` value, defined on every platform so the policy layer can name it
/// unconditionally. On non-unix nothing is ever signalled (both helpers below
/// are no-ops), so the value is only a placeholder there.
#[cfg(unix)]
pub(crate) const SIGKILL: i32 = libc::SIGKILL;

#[cfg(not(unix))]
pub(crate) const SIGKILL: i32 = 9;

/// 让 `cmd` spawn 出的子进程自任组长（等价于子进程内 `setpgid(0, 0)`）。
///
/// 使子进程组 pgid == 子进程 pid，从而与 yi-agent 自身进程组隔离。
#[cfg(unix)]
pub(crate) fn configure_process_group(cmd: &mut Command) {
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
pub(crate) fn configure_process_group(_cmd: &mut Command) {}

/// 让 `cmd` spawn 出的子进程自任组长，并在 Linux 上登记 `PR_SET_PDEATHSIG`
/// （父进程死亡时内核直接 `SIGKILL` 子进程）。
///
/// 仅用于「父死子必须死」的子进程（`bash` 工具、`OnExitPolicy::Kill` 的受管
/// 进程、MCP stdio、Supervisor 插件）。`OnExitPolicy::Keep` 与脱离会话的
/// daemon 绝不能走这条路——它们要能在父进程退出后存活。
///
/// Linux 上 fork 与 `prctl` 之间存在竞态：若父进程恰在这段窗口里死掉，
/// `PR_SET_PDEATHSIG` 便不会触达（信号只在父进程存活时发送）。因此 `prctl`
/// 之后立刻用 `getppid() == parent_pid` 复核；不等即父已死，子进程自行退出。
#[cfg(unix)]
pub(crate) fn configure_process_group_die_with_parent(cmd: &mut Command) {
    #[cfg(target_os = "linux")]
    let parent_pid = unsafe { libc::getpid() };
    unsafe {
        cmd.pre_exec(move || {
            if libc::setpgid(0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid {
                    libc::_exit(128 + libc::SIGKILL);
                }
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
pub(crate) fn configure_process_group_die_with_parent(_cmd: &mut Command) {}

/// Prevent console window flashing for a tokio child process on Windows.
///
/// Delegates to the shared [`yi_agent_paths::process_util::configure_no_window`]
/// so the `CREATE_NO_WINDOW` constant and platform gate live in one place.
pub fn configure_tokio_no_window(cmd: &mut Command) {
    yi_agent_paths::process_util::configure_no_window(cmd.as_std_mut());
}

/// The Win32 `CREATE_SUSPENDED` process creation flag: the primary thread starts
/// suspended so it cannot execute a single instruction until `ResumeThread` is
/// called after the process has been assigned to its Job Object.
///
/// Defined on every platform so the flag-composition helper (and its test) can
/// be named unconditionally; only Windows ever passes it to `CreateProcessW`.
pub const CREATE_SUSPENDED: u32 = 0x0000_0004;

/// Creation flags for a Windows child that must be created *suspended*: no
/// console window, primary thread held until the caller resumes it.
///
/// The value is composed even on non-Windows (`CREATE_NO_WINDOW |
/// CREATE_SUSPENDED`) so the flag math has a single, testable definition; the
/// corresponding command configuration is applied only on Windows.
pub fn suspended_no_window_flags() -> u32 {
    yi_agent_paths::process_util::CREATE_NO_WINDOW | CREATE_SUSPENDED
}

/// Configure a tokio command to spawn a suspended, windowless child on Windows.
///
/// On Unix the command is left untouched: there is no `CREATE_SUSPENDED`, and
/// `configure_no_window_with_flags` is a no-op there.
pub fn configure_tokio_no_window_suspended(cmd: &mut Command) {
    yi_agent_paths::process_util::configure_no_window_with_flags(
        cmd.as_std_mut(),
        CREATE_SUSPENDED,
    );
}

/// Resume every thread of the process `pid` that is still suspended.
///
/// Used with `CREATE_SUSPENDED`: the child is created with its primary thread
/// suspended, assigned to the Job Object (so descendants inherit the job), and
/// only then resumed here. Enumeration goes through a Toolhelp thread snapshot
/// because the `CreateProcessW` thread handle is not available to callers
/// holding only a pid. Finding no thread at all is an error: the process is not
/// a suspended child that can safely be resumed.
#[cfg(windows)]
pub fn resume_process_threads(pid: u32) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }

    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut resumed = 0usize;
    let mut first_error: Option<std::io::Error> = None;

    let mut more = unsafe { Thread32First(snapshot, &mut entry) };
    if more == 0 {
        let err = std::io::Error::last_os_error();
        unsafe { CloseHandle(snapshot) };
        return Err(err);
    }
    loop {
        if entry.th32OwnerProcessID == pid {
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                first_error.get_or_insert_with(std::io::Error::last_os_error);
            } else {
                let previous = unsafe { ResumeThread(thread) };
                if previous == u32::MAX {
                    // Capture the error before CloseHandle, which may clobber
                    // the thread-local last error.
                    first_error.get_or_insert_with(std::io::Error::last_os_error);
                } else {
                    resumed += 1;
                }
                unsafe { CloseHandle(thread) };
            }
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) };
        if more == 0 {
            break;
        }
    }
    unsafe { CloseHandle(snapshot) };

    if resumed == 0 {
        return Err(first_error.unwrap_or_else(|| {
            std::io::Error::other(format!("no resumable thread found for process {pid}"))
        }));
    }
    Ok(())
}

/// Windows: adopt a just-spawned (suspended) tokio child into a fresh Job
/// Object, then resume its threads.
///
/// The child must have been configured with
/// [`configure_tokio_no_window_suspended`]. Assigning before resuming closes
/// the spawn-to-assign race: the child cannot run — and cannot start a
/// descendant that would escape the job — until the assignment has taken
/// effect.
///
/// * Job creation failure degrades to a resumed child with no job (`Ok(None)`)
///   so the command still runs; callers fall back to killing the direct child.
/// * Assignment or resume failure terminates the still-suspended child and
///   returns the error, so a suspended process can never be left behind.
#[cfg(windows)]
pub fn assign_suspended_child(
    child: &mut tokio::process::Child,
    kill_on_close: bool,
) -> std::io::Result<Option<WinJobHandle>> {
    let kill_unsuspended =
        |child: &mut tokio::process::Child, error: &std::io::Error, what: &str| {
            tracing::warn!(error = %error, "process: {what}; terminating the suspended child");
            let _ = child.start_kill();
        };
    let job = match WinJobHandle::new(kill_on_close) {
        Ok(job) => job,
        Err(err) => {
            tracing::warn!(error = %err, "process: CreateJobObjectW failed; resuming the child without a job");
            let Some(pid) = child.id() else {
                kill_unsuspended(child, &err, "spawned child has no pid");
                return Err(std::io::Error::other("spawned child has no pid"));
            };
            if let Err(resume_err) = resume_process_threads(pid) {
                kill_unsuspended(child, &resume_err, "ResumeThread failed");
                return Err(resume_err);
            }
            return Ok(None);
        }
    };
    if let Err(err) = job.assign_child(child) {
        kill_unsuspended(child, &err, "AssignProcessToJobObject failed");
        return Err(err);
    }
    let Some(pid) = child.id() else {
        let _ = job.terminate(1);
        let _ = child.start_kill();
        return Err(std::io::Error::other("spawned child has no pid"));
    };
    if let Err(err) = resume_process_threads(pid) {
        kill_unsuspended(child, &err, "ResumeThread failed");
        let _ = job.terminate(1);
        return Err(err);
    }
    Ok(Some(job))
}

/// Best-effort process-tree termination when no Job Object could be assigned.
///
/// Runs `taskkill /T /F /PID <pid>` with `CREATE_NO_WINDOW` so a console window
/// never flashes. Intended only as a Windows fallback after
/// `WinJobHandle::assign_child` failed (for example inside a restricted host
/// job); callers must still kill/wait the direct child.
///
/// This is the **blocking** form (`.status()`). Async callers must use
/// [`terminate_process_tree_fallback_async`] and sync `Drop` paths must use
/// [`terminate_process_tree_fallback_detached`], because a synchronous wait on
/// `taskkill` stalls a Tokio worker thread.
#[cfg(windows)]
pub fn terminate_process_tree_fallback(pid: u32) {
    let mut cmd = std::process::Command::new("taskkill");
    cmd.args(["/T", "/F", "/PID", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    yi_agent_paths::process_util::configure_no_window(&mut cmd);
    let _ = cmd.status();
}

/// Async, bounded process-tree termination fallback (`taskkill /T /F`).
///
/// Spawns `taskkill` on Tokio's process driver and awaits it with a 5s timeout
/// so a hung `taskkill` cannot stall the caller. On timeout (or spawn failure)
/// the child is force-killed via `start_kill` and forgotten; the caller is
/// responsible for the direct child's own kill/wait.
#[cfg(windows)]
pub async fn terminate_process_tree_fallback_async(pid: u32) {
    const TASKKILL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
    let mut cmd = tokio::process::Command::new("taskkill");
    cmd.args(["/T", "/F", "/PID", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    configure_tokio_no_window(&mut cmd);
    let Ok(mut child) = cmd.spawn() else {
        return;
    };
    if tokio::time::timeout(TASKKILL_TIMEOUT, child.wait())
        .await
        .is_err()
    {
        let _ = child.start_kill();
    }
}

/// Fire-and-forget process-tree termination fallback for synchronous `Drop`.
///
/// Spawns `taskkill` without waiting for it: a `Drop` implementation has no
/// async context and must not block a Tokio worker with `.status()`. On
/// non-Windows this is a no-op.
pub fn terminate_process_tree_fallback_detached(pid: u32) {
    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        yi_agent_paths::process_util::configure_no_window(&mut cmd);
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
    }
}

/// 向进程组 `pid` 发送信号 `sig`。`pid` 为组长 pid（即子进程自身 pid）。
///
/// 对已消失的组返回 `ESRCH`，属正常情况，调用方应忽略。
#[cfg(unix)]
pub(crate) fn signal_process_group(pid: u32, sig: i32) {
    unsafe {
        libc::kill(-(pid as libc::pid_t), sig);
    }
}

/// 进程组 `pgid` 是否还有存活成员。
///
/// 用信号 `0` 探测「组」而不是查组长 pid：组长被 reap 之后 pid 在任何实现下都
/// 查不到，只有对整组探测才能区分「子孙仍在」与「已清空」。
#[cfg(unix)]
pub(crate) fn group_exists(pgid: u32) -> bool {
    unsafe { libc::kill(-(pgid as libc::pid_t), 0) == 0 }
}

#[cfg(not(unix))]
pub(crate) fn signal_process_group(_pid: u32, _sig: i32) {}

/// Windows Job Object wrapper used to track and reclaim a whole process tree.
///
/// On Unix process groups cover this; on Windows every child and descendant is
/// assigned to a job so `terminate` can kill the entire tree in one call.
#[cfg(windows)]
pub mod win_job {
    use std::sync::Mutex;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// Owns a Job Object handle and knows how to reclaim every process in it.
    pub struct WinJobHandle {
        handle: Mutex<Option<HANDLE>>,
    }

    // The raw handle is owned exclusively by this wrapper and only used through
    // the Win32 APIs under the mutex.
    unsafe impl Send for WinJobHandle {}
    unsafe impl Sync for WinJobHandle {}

    impl std::fmt::Debug for WinJobHandle {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("WinJobHandle").finish()
        }
    }

    impl Drop for WinJobHandle {
        fn drop(&mut self) {
            if let Ok(mut guard) = self.handle.lock()
                && let Some(handle) = guard.take()
                && !handle.is_null()
            {
                unsafe { CloseHandle(handle) };
            }
        }
    }

    impl WinJobHandle {
        /// Create a Job Object.
        ///
        /// When `kill_on_close` is set, closing the last handle to the job
        /// terminates every process assigned to it. `OnExitPolicy::Keep` must
        /// pass `false` so a kept process survives the manager shutting down.
        pub fn new(kill_on_close: bool) -> Result<Self, std::io::Error> {
            // CreateJobObjectW returns NULL on failure.
            let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if raw.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = Self {
                handle: Mutex::new(Some(raw)),
            };
            if kill_on_close {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = unsafe {
                    SetInformationJobObject(
                        raw,
                        JobObjectExtendedLimitInformation,
                        &info as *const _ as *const std::ffi::c_void,
                        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    )
                };
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(job)
        }

        /// Assign an already-spawned child process (by pid) to this job.
        ///
        /// Failure (e.g. the host already runs inside a restricted job that
        /// forbids breakaway) is returned so callers can fall back to killing
        /// the direct child and log a warning.
        pub fn assign_pid(&self, pid: u32) -> Result<(), std::io::Error> {
            // OpenProcess returns NULL on failure.
            let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
            if process.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let handle = self.handle.lock().ok().and_then(|g| *g);
            let Some(job) = handle else {
                unsafe { CloseHandle(process) };
                return Err(std::io::Error::other("job handle already closed"));
            };
            let ok = unsafe { AssignProcessToJobObject(job, process) };
            let result = if ok == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            };
            unsafe { CloseHandle(process) };
            result
        }

        /// Assign the given child process handle to this job.
        pub fn assign_child(&self, child: &tokio::process::Child) -> Result<(), std::io::Error> {
            let process = child
                .raw_handle()
                .ok_or_else(|| std::io::Error::other("child has no process handle"))?
                as HANDLE;
            if process.is_null() {
                return Err(std::io::Error::other("child has no process handle"));
            }
            let handle = self.handle.lock().ok().and_then(|g| *g);
            let Some(job) = handle else {
                return Err(std::io::Error::other("job handle already closed"));
            };
            let ok = unsafe { AssignProcessToJobObject(job, process) };
            if ok == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        /// Toggle `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` on an existing job.
        ///
        /// 保留给需要临时放开「关句柄即杀树」的调用方；`bash` 工具已不再在正常
        /// 退出时放开它——调用结束即整组回收，需要长期存活的服务走 `process_start`。
        pub fn set_kill_on_close(&self, enabled: bool) -> Result<(), std::io::Error> {
            let handle = self.handle.lock().ok().and_then(|g| *g);
            let Some(job) = handle else {
                return Err(std::io::Error::other("job handle already closed"));
            };
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            if enabled {
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            }
            let ok = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        /// Terminate every process currently in the job.
        pub fn terminate(&self, exit_code: u32) -> Result<(), std::io::Error> {
            let handle = self.handle.lock().ok().and_then(|g| *g);
            let Some(job) = handle else {
                return Err(std::io::Error::other("job handle already closed"));
            };
            let ok = unsafe { TerminateJobObject(job, exit_code) };
            if ok == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        /// Number of processes still active in the job.
        pub fn active_process_count(&self) -> Result<u32, std::io::Error> {
            let handle = self.handle.lock().ok().and_then(|g| *g);
            let Some(job) = handle else {
                return Err(std::io::Error::other("job handle already closed"));
            };
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            let mut returned: u32 = 0;
            let ok = unsafe {
                QueryInformationJobObject(
                    job,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    &mut returned,
                )
            };
            if ok == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(info.ActiveProcesses)
            }
        }
    }
}

#[cfg(windows)]
pub use win_job::WinJobHandle;

/// Non-Windows placeholder so call sites can name the type unconditionally.
#[cfg(not(windows))]
#[derive(Debug)]
pub struct WinJobHandle;

#[cfg(not(windows))]
impl WinJobHandle {
    pub fn new(_kill_on_close: bool) -> Result<Self, std::io::Error> {
        Ok(Self)
    }
    pub fn assign_pid(&self, _pid: u32) -> Result<(), std::io::Error> {
        Ok(())
    }
    pub fn set_kill_on_close(&self, _enabled: bool) -> Result<(), std::io::Error> {
        Ok(())
    }
    pub fn terminate(&self, _exit_code: u32) -> Result<(), std::io::Error> {
        Ok(())
    }
    pub fn active_process_count(&self) -> Result<u32, std::io::Error> {
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::process::Command;

    #[cfg(unix)]
    #[tokio::test]
    async fn configure_process_group_puts_child_in_its_own_group() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("sleep 5");
        configure_process_group(&mut cmd);
        let mut child = cmd.spawn().expect("spawn");
        let pid = child.id().expect("child id while running");

        // 子进程自成一组：pgid == 自身 pid。
        let pgid = unsafe { libc::getpgid(pid as libc::pid_t) };
        assert_eq!(pgid, pid as libc::pid_t, "child should lead its own group");

        // 且不与当前进程同组。
        let own = unsafe { libc::getpgid(0) };
        assert_ne!(pgid, own, "child must not share the caller's group");

        signal_process_group(pid, libc::SIGKILL);
        let _ = child.wait().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signal_process_group_kills_a_surviving_background_child() {
        // shell 自任组长，内部再起一个后台子孙；杀整组应把子孙一并收掉。
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("sh -c 'sleep 30' & wait");
        configure_process_group(&mut cmd);
        let mut child = cmd.spawn().expect("spawn");
        let pid = child.id().expect("child id");

        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        signal_process_group(pid, libc::SIGKILL);
        let _ = child.wait().await;

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        // 探测「进程组」而非「组长 pid」：wait() 已 reap 组长，组长 pid 在
        // 任何实现下都查不到（含只杀组长/完全不杀），无区分度。对整组发
        // 信号 0 才能区分：还有子孙存活时返回 0，整组已清时返回 -1(ESRCH)。
        let group = unsafe { libc::kill(-(pid as libc::pid_t), 0) };
        assert_eq!(
            group, -1,
            "process group must be gone after group kill (survivors remain)"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn win_job_assigns_child_and_reports_active_process_count() {
        let job = WinJobHandle::new(true).expect("CreateJobObjectW");
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 30",
        ]);
        let mut child = cmd.spawn().expect("spawn");
        job.assign_child(&child).expect("AssignProcessToJobObject");

        // The direct child is active in the job right after assignment.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let count = job.active_process_count().expect("query job accounting");
            if count >= 1 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "assigned child never appeared in the job"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        job.terminate(1).expect("TerminateJobObject");
        let status = child.wait().await.expect("reap child");
        assert!(!status.success(), "terminated child must not exit 0");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn win_job_terminate_kills_the_whole_process_tree() {
        // A PowerShell parent that spawns a long-lived grandchild; terminating
        // the job must reclaim both, not just the direct child.
        let job = WinJobHandle::new(true).expect("CreateJobObjectW");
        let script = "Start-Process -FilePath powershell.exe -ArgumentList '-NoLogo','-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 60' -WindowStyle Hidden; Start-Sleep -Seconds 60";
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ]);
        let mut child = cmd.spawn().expect("spawn");
        job.assign_child(&child).expect("AssignProcessToJobObject");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let count = job.active_process_count().expect("query job accounting");
            if count >= 2 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "grandchild never joined the job (active count {count})"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        job.terminate(1).expect("TerminateJobObject");
        let _ = child.wait().await;

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let count = job.active_process_count().expect("query job accounting");
            if count == 0 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "job still has {count} active processes after terminate"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    #[test]
    fn suspended_no_window_flags_compose_create_no_window_and_create_suspended() {
        // 夹在 `CREATE_NO_WINDOW` 之上：子进程既不弹控制台，又停在主线程上等
        // Job Object 分配完再恢复。两个位都必须真的落在合成的 flags 里，否则
        // 竞态窗口（或控制台闪烁）会原样回来。
        assert_eq!(
            CREATE_SUSPENDED, 0x0000_0004,
            "CREATE_SUSPENDED 是 Win32 取值"
        );
        let flags = suspended_no_window_flags();
        let no_window = yi_agent_paths::process_util::CREATE_NO_WINDOW;
        assert_eq!(flags, no_window | CREATE_SUSPENDED);
        assert_eq!(flags & no_window, no_window, "CREATE_NO_WINDOW 位必须在");
        assert_eq!(
            flags & CREATE_SUSPENDED,
            CREATE_SUSPENDED,
            "CREATE_SUSPENDED 位必须在"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn suspended_spawn_assigned_to_job_then_resumed_runs_and_is_reclaimed() {
        // 竞态的修复路径本身：挂起 spawn -> 进 job -> 恢复线程。恢复成功前子进程
        // 一步也不能跑（所以它不能抢先拉起后代逃出 job）。
        let job = WinJobHandle::new(true).expect("CreateJobObjectW");
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 30",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
        configure_tokio_no_window_suspended(&mut cmd);
        let mut child = cmd.spawn().expect("spawn suspended");
        let pid = child.id().expect("pid while suspended");

        job.assign_child(&child).expect("AssignProcessToJobObject");
        resume_process_threads(pid).expect("ResumeThread");

        // 恢复后子进程确实在跑且在 job 里，能被一次 terminate 收掉。
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let count = job.active_process_count().expect("query job accounting");
            if count >= 1 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "resumed child never appeared in the job"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        job.terminate(1).expect("TerminateJobObject");
        let status = child.wait().await.expect("reap child");
        assert!(!status.success(), "terminated child must not exit 0");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn win_job_kill_on_close_reclaims_the_child_when_dropped() {
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 30",
        ]);
        let mut child = cmd.spawn().expect("spawn");
        {
            let job = WinJobHandle::new(true).expect("CreateJobObjectW");
            job.assign_child(&child).expect("AssignProcessToJobObject");
            // Closing the last job handle with KILL_ON_JOB_CLOSE ends the child.
        }
        tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
            .await
            .expect("child must exit after the job handle closes")
            .expect("reap child");
    }
}
