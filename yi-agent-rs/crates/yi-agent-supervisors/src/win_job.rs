//! Windows Job Object wrapper shared by the supervisor and the
//! `refresh::describe` Windows process session.
//!
//! Creating a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` makes the
//! whole process tree die when the job handle is closed, even if the parent
//! crashes without running its cleanup path. Assignment is best-effort: a
//! restricted environment may refuse `AssignProcessToJobObject`, in which case
//! callers fall back to killing the direct child.
//!
//! Children are spawned with `CREATE_SUSPENDED` so they cannot execute (and
//! spawn descendants that would escape the job) between `spawn()` and
//! `AssignProcessToJobObject`: the primary thread is resumed only after the
//! assignment has taken effect.

use std::io;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenThread, PROCESS_SET_QUOTA, PROCESS_TERMINATE, ResumeThread,
    THREAD_SUSPEND_RESUME,
};

/// `CREATE_SUSPENDED`: the primary thread starts suspended. Local constant (not
/// imported from `windows_sys`) so its value is part of this module's contract
/// and can be asserted in a unit test.
pub(crate) const CREATE_SUSPENDED: u32 = 0x0000_0004;

/// Configure a std [`std::process::Command`] to spawn windowless and suspended.
///
/// The caller must resume the child's threads via [`adopt_suspended_child`] (or
/// [`resume_process_threads`]) after assignment to its job, or terminate it.
pub(crate) fn configure_suspended_no_window(command: &mut std::process::Command) {
    yi_agent_paths::process_util::configure_no_window_with_flags(command, CREATE_SUSPENDED);
}

/// Resume every thread of `pid` that is still suspended.
///
/// Enumerates threads through a Toolhelp snapshot because callers holding only
/// the child's pid do not have the `CreateProcessW` primary-thread handle.
/// `ResumeThread` returning 1 means "was suspended, now running"; 0 means the
/// thread was already running; both are fine. A `u32::MAX` return is a
/// failure, and so is finding no thread at all: the process is not a suspended
/// child that can safely be resumed.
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
                    // Capture the error before CloseHandle, which may clobber
                    // the thread-local last error.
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

/// Resume a child spawned suspended, terminating it when the resume fails so
/// a suspended process is never left behind.
fn resume_or_terminate(child: &mut std::process::Child, reason: &str) -> io::Result<()> {
    match resume_process_threads(child.id()) {
        Ok(()) => Ok(()),
        Err(error) => {
            tracing::warn!(
                %error,
                reason,
                "could not resume the suspended child; terminating it"
            );
            let _ = child.kill();
            Err(error)
        }
    }
}

/// Put a just-spawned, still-suspended child under a fresh Job Object.
///
/// The child must have been spawned with [`configure_suspended_no_window`].
/// Assignment happens before the primary thread is resumed, so no descendant
/// can be started outside the job.
///
/// * Job creation failure degrades to a resumed child with no job (`Ok(None)`):
///   the command still runs and the caller falls back to killing only the
///   direct child.
/// * Assignment or resume failure terminates the still-suspended child and
///   returns the error, so a suspended process can never be left behind.
pub(crate) fn adopt_suspended_child(
    child: &mut std::process::Child,
    kill_on_close: bool,
) -> io::Result<Option<WinJob>> {
    let job = match WinJob::new(kill_on_close) {
        Ok(job) => job,
        Err(error) => {
            tracing::warn!(
                %error,
                "could not create a Job Object for the child; resuming it without one"
            );
            resume_or_terminate(child, "job object creation failed")?;
            return Ok(None);
        }
    };
    if let Err(error) = job.assign_pid(child.id()) {
        tracing::warn!(
            %error,
            "could not assign the child to its Job Object; terminating the suspended child"
        );
        let _ = child.kill();
        return Err(error);
    }
    if let Err(error) = resume_process_threads(child.id()) {
        tracing::warn!(
            %error,
            "could not resume the suspended child; terminating it"
        );
        let _ = child.kill();
        return Err(error);
    }
    Ok(Some(job))
}

/// A Job Object owning a process tree. Only does lifetime cleanup, not sandboxing.
pub(crate) struct WinJob {
    handle: HANDLE,
}

// SAFETY: the raw handle is owned exclusively by this wrapper and only used
// through the Win32 APIs below.
unsafe impl Send for WinJob {}
unsafe impl Sync for WinJob {}

impl Drop for WinJob {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `handle` is a live Job Object handle owned by this wrapper.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

impl WinJob {
    /// Creates a new anonymous job. When `kill_on_close` is true, closing the
    /// handle terminates every process still assigned to it.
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
