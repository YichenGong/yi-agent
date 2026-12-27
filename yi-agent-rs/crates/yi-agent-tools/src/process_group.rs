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

/// Prevent console window flashing for a tokio child process on Windows.
///
/// Delegates to the shared [`yi_agent_paths::process_util::configure_no_window`]
/// so the `CREATE_NO_WINDOW` constant and platform gate live in one place.
pub fn configure_tokio_no_window(cmd: &mut Command) {
    yi_agent_paths::process_util::configure_no_window(cmd.as_std_mut());
}

/// Best-effort process-tree termination when no Job Object could be assigned.
///
/// Runs `taskkill /T /F /PID <pid>` with `CREATE_NO_WINDOW` so a console window
/// never flashes. Intended only as a Windows fallback after
/// `WinJobHandle::assign_child` failed (for example inside a restricted host
/// job); callers must still kill/wait the direct child.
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
        /// Used when a short command exits normally: the tree must survive the
        /// guard being dropped, so the kill-on-close limit is cleared first.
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
