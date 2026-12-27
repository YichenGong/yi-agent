//! Windows Job Object wrapper shared by the supervisor and the
//! `refresh::describe` Windows process session.
//!
//! Creating a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` makes the
//! whole process tree die when the job handle is closed, even if the parent
//! crashes without running its cleanup path. Assignment is best-effort: a
//! restricted environment may refuse `AssignProcessToJobObject`, in which case
//! callers fall back to killing the direct child.

use std::io;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};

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
