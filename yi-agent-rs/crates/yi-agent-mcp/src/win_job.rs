//! Minimal Windows Job Object wrapper for stdio MCP children.
//!
//! Mirrors `yi-agent-supervisors::win_job` (which is crate-private): creating a
//! Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` makes the whole child
//! process tree die when the handle closes, even if yi-agent crashes without
//! running its cleanup path. Children are spawned `CREATE_SUSPENDED` so they
//! cannot spawn descendants outside the job between `spawn()` and
//! `AssignProcessToJobObject`.

#[cfg(windows)]
use std::io;

/// `CREATE_SUSPENDED`: the primary thread starts suspended.
#[cfg(windows)]
pub(crate) const CREATE_SUSPENDED: u32 = 0x0000_0004;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
#[cfg(windows)]
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenThread, PROCESS_SET_QUOTA, PROCESS_TERMINATE, ResumeThread,
    THREAD_SUSPEND_RESUME, TerminateProcess,
};

/// Resume every thread of `pid` that is still suspended (see the supervisors'
/// `win_job.rs` for why a Toolhelp snapshot is used instead of the primary
/// thread handle).
#[cfg(windows)]
pub(crate) fn resume_process_threads(pid: u32) -> io::Result<()> {
    // SAFETY: a thread snapshot requires no privileges and returns
    // INVALID_HANDLE_VALUE (or NULL) on failure.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }

    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;

    // SAFETY: `snapshot` is a live snapshot handle and `entry` is sized as
    // `Thread32First`/`Thread32Next` require.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) };
    if more == 0 {
        let error = io::Error::last_os_error();
        // SAFETY: `snapshot` is owned by this call.
        unsafe { CloseHandle(snapshot) };
        return Err(error);
    }

    let mut resumed = 0usize;
    let mut first_error: Option<io::Error> = None;
    loop {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: `th32ThreadID` came from the snapshot; the handle is
            // closed immediately after use below.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                first_error.get_or_insert_with(io::Error::last_os_error);
            } else {
                // SAFETY: `thread` is a live thread handle with
                // THREAD_SUSPEND_RESUME access.
                let previous = unsafe { ResumeThread(thread) };
                if previous == u32::MAX {
                    first_error.get_or_insert_with(io::Error::last_os_error);
                } else {
                    resumed += 1;
                }
                // SAFETY: `thread` is owned by this call and no longer needed.
                unsafe { CloseHandle(thread) };
            }
        }
        // SAFETY: `snapshot` and `entry` remain valid across iterations.
        more = unsafe { Thread32Next(snapshot, &mut entry) };
        if more == 0 {
            break;
        }
    }
    // SAFETY: `snapshot` is owned by this call.
    unsafe { CloseHandle(snapshot) };

    if resumed == 0 {
        return Err(first_error.unwrap_or_else(|| {
            io::Error::other(format!("no resumable thread found for process {pid}"))
        }));
    }
    Ok(())
}

/// Resume a child spawned suspended, terminating it when the resume fails so a
/// suspended process is never left behind (mirrors the supervisors' helper).
///
/// Returns `true` when the child was resumed; `false` when it had to be
/// terminated (the caller should then drop the connection).
#[cfg(windows)]
pub(crate) fn resume_or_terminate(pid: u32, reason: &str) -> bool {
    match resume_process_threads(pid) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                %error,
                reason,
                "could not resume the suspended MCP child; terminating it"
            );
            if let Err(err) = terminate_pid(pid) {
                tracing::warn!(%err, "could not terminate the suspended MCP child");
            }
            false
        }
    }
}

/// Terminate a process by pid directly (used for a suspended child that could
/// not be resumed after a Job Object fallback).
#[cfg(windows)]
fn terminate_pid(pid: u32) -> io::Result<()> {
    // SAFETY: `pid` belongs to a child this process just spawned.
    let process = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `process` is a live handle with PROCESS_TERMINATE access.
    let ok = unsafe { TerminateProcess(process, 1) };
    let result = if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    };
    // SAFETY: `process` is owned by this call and no longer needed.
    unsafe { CloseHandle(process) };
    result
}

/// A Job Object owning a stdio MCP child's process tree.
#[cfg(windows)]
pub(crate) struct WinJob {
    handle: HANDLE,
}

#[cfg(windows)]
unsafe impl Send for WinJob {}
#[cfg(windows)]
unsafe impl Sync for WinJob {}

#[cfg(windows)]
impl Drop for WinJob {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `handle` is a live Job Object handle owned by this wrapper.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

#[cfg(windows)]
impl WinJob {
    /// Creates a new anonymous job; `kill_on_close` makes closing the handle
    /// terminate every process still assigned to it.
    pub(crate) fn new(kill_on_close: bool) -> io::Result<Self> {
        // SAFETY: null security attributes and an unnamed job are the
        // documented defaults; NULL means failure.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self { handle: raw };
        if kill_on_close {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `info` is a fully initialized structure matching the
            // requested class and its declared size.
            let ok = unsafe {
                SetInformationJobObject(
                    raw,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(job)
    }

    /// Assign an already-spawned child (by pid) to this job.
    pub(crate) fn assign_pid(&self, pid: u32) -> io::Result<()> {
        // SAFETY: `pid` belongs to a child this process just spawned.
        let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both handles are valid; AssignProcessToJobObject only reads them.
        let ok = unsafe { AssignProcessToJobObject(self.handle, process) };
        let result = if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        // SAFETY: `process` is owned by this call and no longer needed.
        unsafe { CloseHandle(process) };
        result
    }

    /// Terminate every process currently in the job.
    pub(crate) fn terminate(&self, exit_code: u32) -> io::Result<()> {
        // SAFETY: `self.handle` is a live Job Object handle.
        let ok = unsafe { TerminateJobObject(self.handle, exit_code) };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}
