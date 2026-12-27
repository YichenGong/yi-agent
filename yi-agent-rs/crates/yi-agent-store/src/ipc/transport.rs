//! Local IPC transport boundary.
//!
//! On Unix this is a thin wrapper over `UnixListener` / `UnixStream` with the
//! same behaviour as before. On Windows the same API is backed by Named Pipes
//! (`\\.\pipe\yi-agent-<hash>` derived from the normalised socket path) using
//! overlapped I/O for timeouts, cancellable accepts and deadline-bounded
//! connects.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

use super::IpcError;

/// The platform-native address of a local IPC endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalEndpoint {
    #[cfg(unix)]
    UnixSocket(PathBuf),
    #[cfg(windows)]
    NamedPipe(String),
}

/// Maps a filesystem socket path onto the endpoint the current platform uses.
///
/// Unix binds the path directly. Windows derives a deterministic Named Pipe
/// name from the normalised path so every process resolving the same runtime
/// directory lands on the same pipe.
pub fn endpoint_for_socket_path(path: &Path) -> LocalEndpoint {
    #[cfg(unix)]
    {
        LocalEndpoint::UnixSocket(path.to_path_buf())
    }
    #[cfg(windows)]
    {
        LocalEndpoint::NamedPipe(windows_pipe_name_for(path))
    }
}

/// The Named Pipe name a socket path maps to on Windows.
///
/// The path is normalised (separators unified to `/`, ASCII-lowercased) before
/// hashing: host and plugin can spell the same socket with `/` or `\`, and two
/// spellings of one path must land on one pipe. Kept unconditional (not
/// `cfg(windows)`) so Unix tests can pin the rule.
pub fn windows_pipe_name_for(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let normalized = normalize_path_for_hash(path);
    let digest = Sha256::digest(normalized.as_bytes());
    let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    format!(r"\\.\pipe\yi-agent-{hex}")
}

/// Separator- and case-normal form of a path used as a hash input on Windows.
///
/// Windows paths are case-insensitive and accept both `/` and `\`; a manifest
/// template such as `{state_dir}/superpowers-kanban.sock` therefore produces a
/// mixed spelling while the plugin joins components with `\`. Normalising both
/// sides before hashing keeps host and plugin on one endpoint.
pub(crate) fn normalize_path_for_hash(path: &Path) -> String {
    // Windows paths are case-insensitive and accept both `/` and `\`, so the
    // normalisation is unconditional: Unix tests can pin the rule cross-platform.
    // A `\\?\` verbatim prefix is stripped first so a canonicalised spelling and
    // a plain one hash to the same pipe name.
    yi_agent_paths::strip_verbatim_prefix_str(&path.to_string_lossy())
        .replace('\\', "/")
        .to_ascii_lowercase()
}

/// Converts an optional timeout into a `WaitForSingleObject` millisecond count.
///
/// Unconditional on Windows and under test (not `cfg(windows)` alone) so Unix
/// tests can pin the rounding and clamping rule. A non-zero budget below one
/// millisecond rounds *up* to 1 ms (truncating it to 0 would turn a caller's
/// timeout into a nonblocking probe), and the result never reaches `u32::MAX`,
/// which is `INFINITE`.
#[cfg(any(windows, test))]
fn timeout_millis(timeout: Option<Duration>) -> Option<u32> {
    timeout.map(|duration| {
        if duration.is_zero() {
            0
        } else {
            let ms = duration.as_millis();
            if ms == 0 {
                1
            } else {
                ms.min((u32::MAX - 1) as u128) as u32
            }
        }
    })
}

/// A local listening endpoint. Cloning yields another handle to the same
/// listener (used to wake the accept loop from another thread).
#[derive(Clone)]
pub struct LocalListener {
    #[cfg(unix)]
    inner: Arc<UnixListener>,
    #[cfg(unix)]
    path: PathBuf,
    #[cfg(windows)]
    inner: Arc<win::WindowsListener>,
}

/// How many Named Pipe instances are kept waiting for a connection at once.
///
/// One pending instance serialises concurrent clients behind `ERROR_PIPE_BUSY`;
/// a small pool lets several clients be accepted without waiting for the accept
/// loop to refill the single slot. Each accepted connection is replaced
/// immediately so the pool never drains below this size.
#[cfg(windows)]
pub(crate) const PENDING_PIPE_POOL_SIZE: usize = 4;

/// Default budget for a `deadline: None` Named Pipe connect to find a free
/// instance (`ERROR_PIPE_BUSY` retries). An explicit deadline overrides it.
#[cfg(windows)]
const DEFAULT_PIPE_BUSY_BUDGET: Duration = Duration::from_secs(2);

impl LocalListener {
    pub fn bind(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        #[cfg(unix)]
        {
            let listener = UnixListener::bind(path)?;
            Ok(Self {
                inner: Arc::new(listener),
                path: path.to_path_buf(),
            })
        }
        #[cfg(windows)]
        {
            let listener = win::WindowsListener::bind(&windows_pipe_name_for(path))?;
            Ok(Self {
                inner: Arc::new(listener),
            })
        }
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_nonblocking(nonblocking)
        }
        #[cfg(windows)]
        {
            // Accepts are always bounded by `accept_with_timeout`; there is no
            // per-instance non-blocking flag on a Named Pipe listener.
            let _ = nonblocking;
            Ok(())
        }
    }

    /// Accepts one connection, blocking until one arrives.
    pub fn accept(&self) -> io::Result<LocalStream> {
        loop {
            match self.accept_with_timeout(Duration::from_millis(100))? {
                Some(stream) => return Ok(stream),
                None => continue,
            }
        }
    }

    /// Accepts one connection if one arrives within `timeout`.
    ///
    /// `Ok(None)` means the budget elapsed with no connection. A wake from
    /// [`Self::wake_accept`] also returns promptly; callers re-check their own
    /// stop flag in that case ("no connection this round").
    pub fn accept_with_timeout(&self, timeout: Duration) -> io::Result<Option<LocalStream>> {
        #[cfg(unix)]
        {
            accept_with_timeout_unix(self, timeout)
        }
        #[cfg(windows)]
        {
            self.inner.accept_with_timeout(timeout)
        }
    }

    /// Cancels every pending accept and closes the listener's pipe instances.
    ///
    /// On Unix this is a no-op: the listening fd is released by dropping the
    /// listener, and the socket node is unlinked by the caller's inode-checked
    /// cleanup. On Windows, closing the pipe instance handles removes the pipe
    /// name from the namespace; it is what makes a replacement listener bindable.
    ///
    /// Teardown ordering invariant (see the listener thread's exit path in
    /// `daemon.rs`): call this *before* releasing the instance lock, so a
    /// replacement daemon -- which only starts after acquiring that lock --
    /// cannot race a still-pending pipe instance from the outgoing listener.
    pub fn close(&self) {
        #[cfg(unix)]
        {
            // Nothing to do beyond dropping the listener; see above.
        }
        #[cfg(windows)]
        {
            self.inner.close();
        }
    }

    /// Wakes a thread blocked in [`Self::accept_with_timeout`].
    ///
    /// On Unix this is the historical self-connection: a pending connection
    /// makes `poll` report readable at once. On Windows it signals the
    /// listener's wake event, cancelling the pending accept wait.
    pub fn wake_accept(&self) {
        #[cfg(unix)]
        {
            let _ = UnixStream::connect(&self.path);
        }
        #[cfg(windows)]
        {
            self.inner.wake_accept();
        }
    }

    #[cfg(unix)]
    pub fn as_raw_fd(&self) -> std::os::unix::io::RawFd {
        self.inner.as_raw_fd()
    }
}

#[cfg(unix)]
fn accept_with_timeout_unix(
    listener: &LocalListener,
    timeout: Duration,
) -> io::Result<Option<LocalStream>> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let millis = remaining.as_millis().min(i32::MAX as u128) as i32;
        let mut descriptor = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialized pollfd; poll only reads `fd`/`events` and
        // writes `revents`.
        let ready = unsafe { libc::poll(&mut descriptor, 1, millis) };
        if ready == 0 {
            return Ok(None);
        }
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        match listener.inner.accept() {
            Ok((stream, _)) => return Ok(Some(LocalStream::from_unix(stream))),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

/// A connected local stream.
#[derive(Clone)]
pub struct LocalStream {
    #[cfg(unix)]
    inner: Arc<UnixStream>,
    #[cfg(windows)]
    inner: Arc<win::WindowsStream>,
}

impl std::fmt::Debug for LocalStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalStream").finish_non_exhaustive()
    }
}

impl LocalStream {
    pub fn connect(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        #[cfg(unix)]
        {
            UnixStream::connect(path).map(Self::from_unix)
        }
        #[cfg(windows)]
        {
            win::connect(&windows_pipe_name_for(path), None, "the business socket")
                .map(Self::from_windows)
        }
    }

    /// Connects within `deadline`, returning a socket error if the budget runs
    /// out before the listener accepts.
    pub fn connect_with_deadline(
        path: &Path,
        deadline: &crate::deadline::Deadline,
    ) -> Result<Self, IpcError> {
        #[cfg(unix)]
        {
            connect_with_deadline_unix(path, deadline)
        }
        #[cfg(windows)]
        {
            let remaining = deadline.remaining();
            if remaining.is_zero() {
                return Err(IpcError::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the business socket did not answer within the budget",
                )));
            }
            let limit = Instant::now().checked_add(remaining);
            win::connect(&windows_pipe_name_for(path), limit, "the business socket")
                .map(Self::from_windows)
                .map_err(IpcError::Io)
        }
    }

    pub fn pair() -> io::Result<(Self, Self)> {
        #[cfg(unix)]
        {
            let (first, second) = UnixStream::pair()?;
            Ok((Self::from_unix(first), Self::from_unix(second)))
        }
        #[cfg(windows)]
        {
            // Named pipes have no anonymous socketpair equivalent; pair() is
            // only used by Unix-gated unit tests.
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "LocalStream::pair is not supported on Windows",
            ))
        }
    }

    #[cfg(unix)]
    fn from_unix(inner: UnixStream) -> Self {
        Self {
            inner: Arc::new(inner),
        }
    }

    #[cfg(windows)]
    fn from_windows(inner: win::WindowsStream) -> Self {
        Self {
            inner: Arc::new(inner),
        }
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_nonblocking(nonblocking)
        }
        #[cfg(windows)]
        {
            self.inner.set_nonblocking(nonblocking);
            Ok(())
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_read_timeout(timeout)
        }
        #[cfg(windows)]
        {
            self.inner.set_read_timeout(timeout);
            Ok(())
        }
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_write_timeout(timeout)
        }
        #[cfg(windows)]
        {
            self.inner.set_write_timeout(timeout);
            Ok(())
        }
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        #[cfg(unix)]
        {
            self.inner.try_clone().map(Self::from_unix)
        }
        #[cfg(windows)]
        {
            self.inner.try_clone().map(Self::from_windows)
        }
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.shutdown(how)
        }
        #[cfg(windows)]
        {
            self.inner.shutdown(how);
            Ok(())
        }
    }

    #[cfg(unix)]
    pub fn as_raw_fd(&self) -> std::os::unix::io::RawFd {
        self.inner.as_raw_fd()
    }
}

impl Read for LocalStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        #[cfg(unix)]
        {
            (&*self.inner).read(buffer)
        }
        #[cfg(windows)]
        {
            self.inner.read(buffer)
        }
    }
}

impl Write for LocalStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        #[cfg(unix)]
        {
            (&*self.inner).write(buffer)
        }
        #[cfg(windows)]
        {
            self.inner.write(buffer)
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            (&*self.inner).flush()
        }
        #[cfg(windows)]
        {
            self.inner.flush()
        }
    }
}

/// Wait until `events` on `fd`, or fail when the budget is spent.
///
/// `poll` rather than a socket timeout: a timeout set on the stream is per-syscall,
/// so a stream trickling one byte at a time would never trip it. Asking for the
/// *remaining* budget each time makes the whole exchange bounded.
#[cfg(unix)]
pub(crate) fn wait_for(
    fd: std::os::unix::io::RawFd,
    events: libc::c_short,
    deadline: &crate::deadline::Deadline,
) -> Result<(), IpcError> {
    let remaining = deadline.remaining();
    if remaining.is_zero() {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the business socket did not answer within the budget",
        )));
    }
    let millis = remaining.as_millis().min(i32::MAX as u128) as i32;
    let mut pollfd = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    let ready = unsafe { libc::poll(&mut pollfd, 1, millis) };
    if ready > 0 {
        return Ok(());
    }
    if ready == 0 {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the business socket did not answer within the budget",
        )));
    }
    Err(IpcError::Io(std::io::Error::last_os_error()))
}

/// A non-blocking connect that gives up when the budget does.
///
/// `UnixStream::connect` has no timeout and blocks once the listener's backlog is
/// full, so a wedged daemon would pin the caller inside `connect` -- outside any
/// budget the caller thinks it set. Doing the connect by hand keeps it on the same
/// deadline as the rest of the exchange: non-blocking `connect`, wait for
/// writability, then read `SO_ERROR` for the result.
#[cfg(unix)]
fn connect_with_deadline_unix(
    socket_path: &Path,
    deadline: &crate::deadline::Deadline,
) -> Result<LocalStream, IpcError> {
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;

    let path_bytes = socket_path.as_os_str().as_bytes();
    if path_bytes.len() > crate::scope::MAX_SOCKET_PATH_BYTES {
        return Err(IpcError::SocketPathTooLong {
            path: socket_path.display().to_string(),
            limit: crate::scope::MAX_SOCKET_PATH_BYTES,
        });
    }
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(IpcError::Io(std::io::Error::last_os_error()));
    }
    // From here the descriptor must be closed on every path, so it is owned by a
    // `UnixStream` as soon as it exists and only handed out once connected.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    stream.set_nonblocking(true)?;

    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path.iter_mut().zip(path_bytes.iter()) {
        *slot = *byte as libc::c_char;
    }
    // The length is the offset of `sun_path` plus the path, **not** the size of the
    // family type plus the path: the BSDs put a `sun_len` byte ahead of the family,
    // so the naive sum points `connect` at a shorter string than intended. On macOS
    // that lands the path in the wrong place and `connect` reports ENOENT for a
    // socket that is right there -- which a probe would read as "nothing running".
    let path_offset = std::mem::offset_of!(libc::sockaddr_un, sun_path);
    let length = (path_offset + path_bytes.len()) as libc::socklen_t;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        address.sun_len = length as u8;
    }
    let connected = unsafe {
        libc::connect(
            fd,
            &address as *const libc::sockaddr_un as *const libc::sockaddr,
            length,
        )
    };
    if connected == 0 {
        return Ok(LocalStream::from_unix(stream));
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::EINPROGRESS) {
        // Refused, missing, permission denied: the caller maps this to absence or
        // to "unknown", never to a launch decision on its own.
        return Err(IpcError::Io(error));
    }
    wait_for(fd, libc::POLLOUT, deadline)?;
    let mut so_error: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let read = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            &mut so_error as *mut libc::c_int as *mut libc::c_void,
            &mut size,
        )
    };
    if read != 0 {
        return Err(IpcError::Io(std::io::Error::last_os_error()));
    }
    if so_error != 0 {
        return Err(IpcError::Io(std::io::Error::from_raw_os_error(so_error)));
    }
    Ok(LocalStream::from_unix(stream))
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED,
        ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_NOT_FOUND,
        ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
        ERROR_SEM_TIMEOUT, FALSE, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, HLOCAL,
        INVALID_HANDLE_VALUE, LocalFree, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, INFINITE, OpenProcessToken, SetEvent,
        WaitForMultipleObjects, WaitForSingleObject,
    };

    const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

    /// The SDDL for the pipe's DACL: full access for the current user's SID
    /// and for SYSTEM, nobody else.
    ///
    /// A Named Pipe created with null security attributes gets the default
    /// DACL, which grants every local user access. The Unix socket this
    /// replaces is `0600` inside a `0700` directory, so the pipe must be
    /// equally narrow. Built from the process token rather than `OW` so the
    /// ACE names the concrete user SID.
    pub(crate) fn current_user_pipe_sddl() -> io::Result<Vec<u16>> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: `GetCurrentProcess()` is a pseudo-handle for this process and
        // `token` is a valid out pointer.
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if opened == 0 {
            return Err(last_error());
        }
        // Owned from here so every early return closes the token handle.
        let token = OwnedHandle(token);
        // A null buffer with length 0 asks only for the required size.
        let mut needed: u32 = 0;
        // SAFETY: null information pointer and zero length is the documented
        // size query; `needed` is a valid out pointer.
        let sized = unsafe {
            GetTokenInformation(token.raw(), TokenUser, std::ptr::null_mut(), 0, &mut needed)
        };
        if sized != 0 || needed == 0 {
            return Err(io::Error::other(
                "GetTokenInformation(TokenUser) did not report a buffer size",
            ));
        }
        // `Vec<usize>` rather than `Vec<u8>`: `TOKEN_USER` holds a pointer and
        // must be 8-aligned on 64-bit targets.
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buffer = vec![0_usize; words.max(1)];
        // SAFETY: `buffer` is at least `needed` bytes and outlives the call.
        let filled = unsafe {
            GetTokenInformation(
                token.raw(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if filled == 0 {
            return Err(last_error());
        }
        // SAFETY: the kernel wrote a `TOKEN_USER` into the aligned buffer whose
        // `User.Sid` points into the same allocation.
        let user_sid = unsafe { (*(buffer.as_ptr().cast::<TOKEN_USER>())).User.Sid };
        let mut sid_string: windows_sys::core::PWSTR = std::ptr::null_mut();
        // SAFETY: `user_sid` is a valid SID inside `buffer`; `sid_string` is a
        // valid out pointer that receives a LocalAlloc'd string.
        let converted = unsafe { ConvertSidToStringSidW(user_sid, &mut sid_string) };
        if converted == 0 || sid_string.is_null() {
            return Err(last_error());
        }
        // SAFETY: the returned string is nul-terminated UTF-16; read until the
        // terminator, then release it with LocalFree.
        let sid = unsafe {
            let mut len = 0_usize;
            while *sid_string.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_string, len);
            let sid = String::from_utf16_lossy(slice);
            LocalFree(sid_string as HLOCAL);
            sid
        };
        if sid.is_empty() {
            return Err(io::Error::other(
                "the process token carried an empty user SID",
            ));
        }
        Ok(wide(&format!("D:(A;;GA;;;{sid})(A;;GA;;;SY)")))
    }

    /// Owns a `PSECURITY_DESCRIPTOR` built from an SDDL string.
    ///
    /// `ConvertStringSecurityDescriptorToSecurityDescriptorW` allocates with
    /// `LocalAlloc`, so the descriptor must be released with `LocalFree` once
    /// `CreateNamedPipeW` has copied it.
    struct OwnedSecurityDescriptor(PSECURITY_DESCRIPTOR);

    impl Drop for OwnedSecurityDescriptor {
        fn drop(&mut self) {
            // SAFETY: the pointer came from the SSDL converter (LocalAlloc).
            unsafe {
                LocalFree(self.0 as HLOCAL);
            }
        }
    }

    fn pipe_security_descriptor(sddl: &[u16]) -> io::Result<OwnedSecurityDescriptor> {
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `sddl` is a nul-terminated UTF-16 string that outlives the
        // call; `descriptor` is a valid out pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || descriptor.is_null() {
            return Err(last_error());
        }
        Ok(OwnedSecurityDescriptor(descriptor))
    }

    /// Owns a Win32 `HANDLE` and closes it on drop.
    struct OwnedHandle(HANDLE);

    // SAFETY: a kernel handle may be used from any thread; operations on it are
    // synchronized by the kernel (and by the mutexes/atomics in this module).
    unsafe impl Send for OwnedHandle {}
    unsafe impl Sync for OwnedHandle {}

    impl OwnedHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle is valid and owned by this wrapper.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn wide(name: &str) -> Vec<u16> {
        name.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn map_error(code: u32) -> io::Error {
        match code {
            ERROR_FILE_NOT_FOUND => io::Error::from_raw_os_error(code as i32),
            ERROR_ACCESS_DENIED => io::Error::from_raw_os_error(code as i32),
            ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA => {
                io::Error::new(io::ErrorKind::BrokenPipe, "the peer closed the pipe")
            }
            ERROR_PIPE_BUSY => io::Error::new(io::ErrorKind::WouldBlock, "the pipe is busy"),
            ERROR_SEM_TIMEOUT => {
                io::Error::new(io::ErrorKind::TimedOut, "the pipe operation timed out")
            }
            ERROR_OPERATION_ABORTED => {
                io::Error::new(io::ErrorKind::Interrupted, "the pipe operation was aborted")
            }
            other => io::Error::from_raw_os_error(other as i32),
        }
    }

    fn last_error() -> io::Error {
        // SAFETY: no arguments; reads the calling thread's last error.
        let code = unsafe { GetLastError() };
        map_error(code)
    }

    fn check_handle(handle: HANDLE, what: &str) -> io::Result<HANDLE> {
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            let error = last_error();
            return Err(io::Error::new(
                error.kind(),
                format!("{what} failed: {error}"),
            ));
        }
        Ok(handle)
    }

    fn create_event() -> io::Result<OwnedHandle> {
        // SAFETY: null security attributes, manual-reset event, initially
        // unsignaled, unnamed. A null return means failure.
        let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let handle = check_handle(handle, "CreateEventW")?;
        Ok(OwnedHandle(handle))
    }

    /// An auto-reset event: `WaitForSingleObject`/`WaitForMultipleObjects`
    /// atomically consumes the signal when the waiter observes it, so no
    /// `ResetEvent` bookkeeping is needed and a concurrent `SetEvent` can never
    /// be cleared by a racing reset.
    fn create_auto_reset_event() -> io::Result<OwnedHandle> {
        // SAFETY: null security attributes, auto-reset event (manual reset
        // FALSE), initially unsignaled, unnamed. A null return means failure.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        let handle = check_handle(handle, "CreateEventW")?;
        Ok(OwnedHandle(handle))
    }

    fn new_overlapped(event: HANDLE) -> OVERLAPPED {
        // SAFETY: OVERLAPPED is plain data whose documented initial state is
        // all-zero except for hEvent.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event;
        overlapped
    }

    /// Waits for an overlapped operation, then reports its byte count.
    ///
    /// On timeout the operation is cancelled and awaited to completion so the
    /// caller's `OVERLAPPED` (which lives on its stack) stays valid until the
    /// kernel is finished with it.
    fn finish_overlapped(
        handle: HANDLE,
        overlapped: &mut OVERLAPPED,
        timeout_ms: u32,
        timeout_error: impl FnOnce() -> io::Error,
    ) -> io::Result<u32> {
        let event = overlapped.hEvent;
        // SAFETY: `event` is this call's own event handle.
        let wait = unsafe { WaitForSingleObject(event, timeout_ms) };
        if wait == WAIT_OBJECT_0 {
            let mut transferred: u32 = 0;
            // SAFETY: `overlapped` is a live stack object whose I/O completed.
            let ok = unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, 0) };
            if ok != 0 {
                return Ok(transferred);
            }
            return Err(last_error());
        }
        if wait == WAIT_TIMEOUT {
            // A timeout can race with completion: the operation may have
            // transferred bytes, failed with a peer error, or been aborted.
            // Preserve the real outcome instead of flattening everything into
            // the timeout error: `Ok(0)` is EOF, `ERROR_BROKEN_PIPE` is a peer
            // disconnect, and only `ERROR_OPERATION_ABORTED` means "timed out".
            return match cancel_and_drain(handle, overlapped) {
                Ok(transferred) => Ok(transferred),
                // `map_error` already folds `ERROR_OPERATION_ABORTED` into
                // `Interrupted` and `ERROR_SEM_TIMEOUT` into `TimedOut`, so the
                // kind match is the whole condition.
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
                    ) =>
                {
                    Err(timeout_error())
                }
                Err(error) => Err(error),
            };
        }
        if wait == WAIT_FAILED {
            // Capture WAIT_FAILED's error before draining, because the drain
            // overwrites the thread's last-error value.
            let wait_error = last_error();
            let _ = cancel_and_drain(handle, overlapped);
            return Err(wait_error);
        }
        let _ = cancel_and_drain(handle, overlapped);
        Err(io::Error::other(format!("unexpected wait result {wait}")))
    }

    /// Cancels an in-flight overlapped request and waits for the kernel to
    /// release it. Returns the number of bytes the operation actually moved:
    /// cancellation can lose the race to completion, in which case the data
    /// must not be thrown away.
    fn cancel_and_drain(handle: HANDLE, overlapped: &mut OVERLAPPED) -> io::Result<u32> {
        // SAFETY: `overlapped` is the in-flight request owned by this thread.
        let cancelled = unsafe { CancelIoEx(handle, overlapped) };
        let cancel_error = if cancelled == 0 {
            // SAFETY: reads this thread's last error.
            unsafe { GetLastError() }
        } else {
            0
        };
        let mut transferred: u32 = 0;
        // SAFETY: `overlapped` is still owned by this thread and the kernel
        // finishes with it before GetOverlappedResult returns.
        let completed = unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, 1) };
        if completed != 0 {
            return Ok(transferred);
        }
        // SAFETY: reads this thread's last error.
        let result_error = unsafe { GetLastError() };
        if cancel_error != 0
            && cancel_error != ERROR_NOT_FOUND
            && cancel_error != ERROR_OPERATION_ABORTED
        {
            return Err(map_error(cancel_error));
        }
        Err(map_error(result_error))
    }

    // ---- client end -------------------------------------------------------

    fn open_client_pipe(name: &[u16]) -> io::Result<HANDLE> {
        // SAFETY: `name` is a nul-terminated UTF-16 string that outlives the call;
        // null security attributes / template handle are the documented defaults.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(last_error());
        }
        Ok(handle)
    }

    /// Connects a client end.
    ///
    /// `deadline: None` means a plain blocking connect that retries
    /// `ERROR_PIPE_BUSY` for up to two seconds. With a deadline, busy retries
    /// stop at the budget and a missing pipe fails immediately with `NotFound`.
    pub(super) fn connect(
        name: &str,
        deadline: Option<Instant>,
        peer: &str,
    ) -> io::Result<WindowsStream> {
        let wide_name = wide(name);
        let started = Instant::now();
        let hard_deadline = deadline.or_else(|| started.checked_add(DEFAULT_PIPE_BUSY_BUDGET));
        let mut retries: u32 = 0;
        loop {
            if let Some(deadline) = deadline
                && Instant::now() >= deadline
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "{peer} did not answer within the budget (after {retries} pipe-busy retries)"
                    ),
                ));
            }
            match open_client_pipe(&wide_name) {
                Ok(handle) => return Ok(WindowsStream::new(OwnedHandle(handle))),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    retries = retries.saturating_add(1);
                    // ERROR_PIPE_BUSY: every instance is busy. WaitNamedPipeW
                    // sleeps until an instance is free or the slice elapses.
                    let slice = match hard_deadline {
                        Some(limit) => limit
                            .saturating_duration_since(Instant::now())
                            .as_millis()
                            .clamp(1, 20) as u32,
                        None => 20,
                    };
                    if let Some(limit) = hard_deadline
                        && Instant::now() >= limit
                    {
                        if deadline.is_none() {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                format!(
                                    "timed out waiting for a free pipe instance after {retries} retries"
                                ),
                            ));
                        }
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "{peer} did not answer within the budget (after {retries} pipe-busy retries)"
                            ),
                        ));
                    }
                    // SAFETY: name pointer is valid for the call.
                    unsafe {
                        WaitNamedPipeW(wide_name.as_ptr(), slice);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    // ---- listener ---------------------------------------------------------

    struct PendingInstance {
        /// `None` once the connected pipe has been handed to a stream.
        handle: Option<OwnedHandle>,
        event: OwnedHandle,
        overlapped: Box<OVERLAPPED>,
        connect_issued: bool,
        connected: bool,
    }

    // SAFETY: the raw pointer inside `OVERLAPPED` is only read and written by
    // the kernel while the instance is owned by the listener mutex.
    unsafe impl Send for PendingInstance {}

    impl PendingInstance {
        fn raw_handle(&self) -> HANDLE {
            self.handle
                .as_ref()
                .expect("pending instance owns its handle until accepted")
                .raw()
        }

        fn take_connected(&mut self) -> io::Result<OwnedHandle> {
            self.handle
                .take()
                .ok_or_else(|| io::Error::other("connected pipe instance lost its handle"))
        }
    }

    impl Drop for PendingInstance {
        fn drop(&mut self) {
            // A pending ConnectNamedPipe must be cancelled and drained before the
            // OVERLAPPED (and its event) can be freed; otherwise the kernel
            // could write into released memory.
            if self.connect_issued
                && !self.connected
                && let Some(handle) = self.handle.as_ref()
            {
                let _ = cancel_and_drain(handle.raw(), &mut self.overlapped);
            }
        }
    }

    pub(super) struct WindowsListener {
        name: Vec<u16>,
        /// Wide SDDL (`D:(A;;GA;;;<USER_SID>)(A;;GA;;;SY)`) every pipe instance is
        /// created with, so a new instance never falls back to the permissive
        /// default DACL.
        sddl: Vec<u16>,
        /// Auto-reset wake event. The kernel consumes the signal when the accept
        /// wait observes it, so a wake is one-shot with no manual reset.
        wake: OwnedHandle,
        /// Set once [`Self::close`] has run. A closed listener rejects accepts
        /// instead of refilling the pool and re-creating the pipe name.
        closed: AtomicBool,
        pending: Mutex<Vec<PendingInstance>>,
    }

    impl WindowsListener {
        pub(super) fn bind(name: &str) -> io::Result<Self> {
            let wide_name = wide(name);
            let sddl = current_user_pipe_sddl()?;
            let wake = create_auto_reset_event()?;
            let listener = Self {
                name: wide_name,
                sddl,
                wake,
                closed: AtomicBool::new(false),
                pending: Mutex::new(Vec::new()),
            };
            // Fill the pool immediately so a client that connects right after
            // `bind` never sees a missing pipe, and several concurrent clients
            // can connect without tripping `ERROR_PIPE_BUSY`.
            {
                let mut guard = listener
                    .pending
                    .lock()
                    .expect("listener pending mutex poisoned");
                listener.fill_pool(&mut guard)?;
            }
            Ok(listener)
        }

        fn create_instance(&self) -> io::Result<PendingInstance> {
            // Build the descriptor before the pipe so a failure here is
            // fail-closed: no pipe exists under the permissive default DACL.
            let descriptor = pipe_security_descriptor(&self.sddl)?;
            let security = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: FALSE,
            };
            // SAFETY: `self.name` and `security` outlive the call; the kernel
            // copies the descriptor, so it is freed with LocalFree when
            // `descriptor` drops at the end of this function.
            let handle = unsafe {
                CreateNamedPipeW(
                    self.name.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    PIPE_BUFFER_BYTES,
                    PIPE_BUFFER_BYTES,
                    0,
                    &security,
                )
            };
            let handle = check_handle(handle, "CreateNamedPipeW")?;
            let event = create_event()?;
            let overlapped = Box::new(new_overlapped(event.raw()));
            Ok(PendingInstance {
                handle: Some(OwnedHandle(handle)),
                event,
                overlapped,
                connect_issued: false,
                connected: false,
            })
        }

        /// Ensures `PENDING_PIPE_POOL_SIZE` instances exist and all have a
        /// pending `ConnectNamedPipe` issued.
        fn fill_pool(&self, pool: &mut Vec<PendingInstance>) -> io::Result<()> {
            // Never re-create instances after `close`: the pipe name is gone,
            // and a replacement daemon may already own it. This is gated here
            // (not only at the accept call sites) so no path can re-create an
            // instance under a closed listener's name.
            if self.closed.load(Ordering::Acquire) {
                return Ok(());
            }
            while pool.len() < PENDING_PIPE_POOL_SIZE {
                let instance = self.create_instance()?;
                pool.push(instance);
            }
            for instance in pool.iter_mut() {
                if !instance.connect_issued {
                    Self::issue_connect(instance)?;
                }
            }
            Ok(())
        }

        /// Best-effort refill after a connection was handed out. A failure here
        /// leaves the pool short, and the next accept fills it again.
        fn refill_best_effort(&self, pool: &mut Vec<PendingInstance>) {
            // Never re-create instances after `close`: the pipe name is gone,
            // and a replacement daemon may already own it.
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            while pool.len() < PENDING_PIPE_POOL_SIZE {
                let Ok(mut instance) = self.create_instance() else {
                    break;
                };
                if Self::issue_connect(&mut instance).is_err() {
                    break;
                }
                pool.push(instance);
            }
        }

        fn issue_connect(instance: &mut PendingInstance) -> io::Result<()> {
            // SAFETY: `overlapped` is heap-pinned with the instance's event; the
            // handle is a live Named Pipe server instance.
            let ok = unsafe { ConnectNamedPipe(instance.raw_handle(), &mut *instance.overlapped) };
            if ok != 0 {
                instance.connect_issued = true;
                instance.connected = true;
                return Ok(());
            }
            // SAFETY: reads this thread's last error.
            let code = unsafe { GetLastError() };
            match code {
                ERROR_PIPE_CONNECTED => {
                    instance.connect_issued = true;
                    instance.connected = true;
                    Ok(())
                }
                ERROR_IO_PENDING => {
                    instance.connect_issued = true;
                    Ok(())
                }
                other => Err(map_error(other)),
            }
        }

        fn complete_connect(instance: &mut PendingInstance) -> io::Result<()> {
            let mut ignored: u32 = 0;
            // SAFETY: the connect overlapped I/O signalled; read its result.
            let ok = unsafe {
                GetOverlappedResult(
                    instance.raw_handle(),
                    &*instance.overlapped,
                    &mut ignored,
                    0,
                )
            };
            if ok != 0 {
                instance.connected = true;
                return Ok(());
            }
            Err(last_error())
        }

        pub(super) fn accept_with_timeout(
            &self,
            timeout: Duration,
        ) -> io::Result<Option<LocalStream>> {
            // A closed listener has no pipe instances (and must not re-create
            // them under a name a replacement daemon may by now own).
            if self.closed.load(Ordering::Acquire) {
                return Ok(None);
            }
            let deadline = Instant::now() + timeout;
            // Wake handling lives entirely in the kernel event below: it is
            // auto-reset, so `WaitForMultipleObjects` consumes an already
            // pending wake (returning immediately) or blocks until one arrives,
            // and the next accept waits normally again.
            let mut pool = self
                .pending
                .lock()
                .expect("listener pending mutex poisoned");
            // Re-check under the lock. `close` may have run after the fast-path
            // check above -- either between that check and this lock, or while
            // this accept blocked on the mutex behind another accept. Without
            // this re-check `fill_pool` would re-create pipe instances under the
            // name `close` just released, and the accept would then block its
            // full budget holding the mutex, stalling teardown.
            if self.closed.load(Ordering::Acquire) {
                // Drop the stale instances outside the lock, mirroring `close`.
                let stale = std::mem::take(&mut *pool);
                drop(pool);
                drop(stale);
                return Ok(None);
            }
            self.fill_pool(&mut pool)?;
            // A client may already be connected on an instance whose connect
            // completed synchronously or between accepts.
            if let Some(index) = pool.iter().position(|instance| instance.connected) {
                let handle = pool.remove(index).take_connected()?;
                self.refill_best_effort(&mut pool);
                drop(pool);
                return Ok(Some(LocalStream::from_windows(WindowsStream::new(handle))));
            }
            let mut handles: Vec<HANDLE> = pool.iter().map(|i| i.event.raw()).collect();
            let wake_index = handles.len();
            handles.push(self.wake.raw());
            let remaining = deadline.saturating_duration_since(Instant::now());
            let millis = remaining.as_millis().min((u32::MAX - 1) as u128) as u32;
            // SAFETY: every handle is a live event; `wake_index` identifies the
            // wake event in the returned index.
            let wait = unsafe {
                WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, millis)
            };
            if wait == WAIT_TIMEOUT {
                return Ok(None);
            }
            if wait == WAIT_OBJECT_0 + wake_index as u32 {
                // The wait already consumed the auto-reset wake event; nothing
                // to clear, and a wake that raced in afterwards stays signaled
                // for the next accept instead of being lost.
                return Ok(None);
            }
            if wait < WAIT_OBJECT_0 + wake_index as u32 {
                let index = (wait - WAIT_OBJECT_0) as usize;
                let mut instance = pool.remove(index);
                if let Err(error) = Self::complete_connect(&mut instance) {
                    drop(instance);
                    self.refill_best_effort(&mut pool);
                    return Err(error);
                }
                let handle = instance.take_connected()?;
                self.refill_best_effort(&mut pool);
                drop(pool);
                drop(instance);
                return Ok(Some(LocalStream::from_windows(WindowsStream::new(handle))));
            }
            let error = last_error();
            Err(error)
        }

        /// Cancels every pending accept and closes each pipe instance handle,
        /// removing the pipe name from the namespace. Idempotent.
        ///
        /// This does not need the listener to be dropped: another handle to the
        /// same `WindowsListener` (the daemon's wake handle after the accept
        /// thread exits) must not keep pending instances alive, or a replacement
        /// daemon bound under the same name would race clients that connect to
        /// the old instances and are never served.
        pub(super) fn close(&self) {
            // Publish the closed flag and wake any accept that is blocked in its
            // kernel wait *before* taking the pool lock: `accept_with_timeout`
            // holds that lock across the wait, so a `close` that locked first
            // would stall until the accept budget ran out (30 s on some paths).
            self.closed.store(true, Ordering::Release);
            self.wake_accept();
            // Take the pool out under the lock, then drop it outside: each
            // `PendingInstance::drop` cancels and drains its pending
            // `ConnectNamedPipe`, then closes the handle, which is what takes
            // the instance out of the pipe namespace.
            let instances = {
                let mut guard = self
                    .pending
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                std::mem::take(&mut *guard)
            };
            drop(instances);
            // `wake` is deliberately left alive: it is not a pipe instance, and
            // a `wake_accept` racing teardown from `stop_listener` must still
            // signal a live handle instead of touching a closed one.
        }

        pub(super) fn wake_accept(&self) {
            // SAFETY: `wake` is a live auto-reset event handle. A wake racing
            // the accept wait either wakes it or stays signaled for the next
            // wait, so it is never lost.
            unsafe {
                SetEvent(self.wake.raw());
            }
        }
    }

    impl Drop for WindowsListener {
        fn drop(&mut self) {
            // Safety net for windows that never went through the daemon's
            // ordered teardown: the pipe instances must never outlive the
            // listener struct they belong to.
            self.close();
        }
    }

    // ---- connected stream -------------------------------------------------

    pub(super) struct WindowsStream {
        /// The pipe handle for this stream, or `None` after
        /// [`Self::shutdown`] with `Shutdown::Both` has released it.
        ///
        /// The handle sits behind an `Arc` so in-flight I/O can keep it open
        /// while `shutdown` releases the stream's own reference without waiting
        /// for that I/O to finish. Once the last reference drops the kernel
        /// handle closes; the peer can still drain bytes already in the pipe
        /// and then observes `ERROR_BROKEN_PIPE` (EOF).
        handle: Mutex<Option<Arc<OwnedHandle>>>,
        nonblocking: AtomicBool,
        read_timeout: Mutex<Option<Duration>>,
        write_timeout: Mutex<Option<Duration>>,
    }

    impl WindowsStream {
        fn new(handle: OwnedHandle) -> Self {
            Self {
                handle: Mutex::new(Some(Arc::new(handle))),
                nonblocking: AtomicBool::new(false),
                read_timeout: Mutex::new(None),
                write_timeout: Mutex::new(None),
            }
        }

        /// Takes a reference-counted copy of the pipe handle, or `None` when
        /// the stream has already been closed by `Shutdown::Both`.
        fn acquire_handle(&self) -> Option<Arc<OwnedHandle>> {
            self.handle
                .lock()
                .expect("pipe handle mutex poisoned")
                .as_ref()
                .map(Arc::clone)
        }

        pub(super) fn set_nonblocking(&self, nonblocking: bool) {
            self.nonblocking.store(nonblocking, Ordering::Release);
        }

        /// Duplicates this stream's kernel pipe handle so the clone owns an
        /// independent HANDLE.
        ///
        /// Sharing one `Arc<WindowsStream>` (the old behaviour) means closing or
        /// disconnecting either end tears down the other: a reader on a cloned
        /// handle would see EOF the moment the writer's clone dropped. A true
        /// `DuplicateHandle` closes only when every duplicate is closed, matching
        /// Unix `try_clone`.
        pub(super) fn try_clone(&self) -> io::Result<Self> {
            // Hold a reference to the source handle for the whole call so a
            // concurrent `Shutdown::Both` cannot close it while we duplicate it.
            let source = self
                .acquire_handle()
                .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "the pipe is closed"))?;
            let process = unsafe { GetCurrentProcess() };
            let mut duplicate: HANDLE = std::ptr::null_mut();
            // SAFETY: `process` is a pseudo-handle valid in this process,
            // `source` keeps the live pipe handle open, and `duplicate` is a
            // valid out pointer.
            let ok = unsafe {
                DuplicateHandle(
                    process,
                    source.raw(),
                    process,
                    &mut duplicate,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok == 0 || duplicate.is_null() {
                return Err(last_error());
            }
            // Share the current timeout/non-blocking settings at clone time: they
            // are configuration, not I/O state, and handlers set them before the
            // clone is used.
            let clone = Self::new(OwnedHandle(duplicate));
            clone
                .nonblocking
                .store(self.nonblocking.load(Ordering::Acquire), Ordering::Release);
            *clone
                .read_timeout
                .lock()
                .expect("read timeout mutex poisoned") = *self
                .read_timeout
                .lock()
                .expect("read timeout mutex poisoned");
            *clone
                .write_timeout
                .lock()
                .expect("write timeout mutex poisoned") = *self
                .write_timeout
                .lock()
                .expect("write timeout mutex poisoned");
            Ok(clone)
        }

        pub(super) fn set_read_timeout(&self, timeout: Option<Duration>) {
            *self
                .read_timeout
                .lock()
                .expect("read timeout mutex poisoned") = timeout;
        }

        pub(super) fn set_write_timeout(&self, timeout: Option<Duration>) {
            *self
                .write_timeout
                .lock()
                .expect("write timeout mutex poisoned") = timeout;
        }

        pub(super) fn shutdown(&self, how: Shutdown) {
            match how {
                // A Named Pipe has no half-close: there is no way to shut down
                // only one direction. Both directions stay usable until the
                // handle closes, so `Shutdown::Write` and `Shutdown::Read` are
                // no-ops. Callers that need the peer to observe EOF must use
                // `Shutdown::Both`.
                Shutdown::Write | Shutdown::Read => {}
                Shutdown::Both => {
                    // Signal EOF by releasing this stream's reference to the
                    // pipe handle; the kernel handle closes as soon as no
                    // in-flight I/O on this stream still holds a reference.
                    //
                    // Do NOT call `FlushFileBuffers` here: on the server end of
                    // a Named Pipe it blocks unconditionally until the peer has
                    // read every buffered byte (it ignores overlapped mode and
                    // stream timeouts). A stalled subscriber would pin the
                    // writer thread forever and deadlock teardown.
                    //
                    // Do NOT call `DisconnectNamedPipe` instead: it discards
                    // unread bytes, which loses the final frame whenever the
                    // peer has not drained the pipe yet.
                    //
                    // Closing the handle gives us both properties: the peer can
                    // drain everything already written to the pipe and then
                    // observes `ERROR_BROKEN_PIPE` (EOF), and the close itself
                    // does not wait for the peer. If another `try_clone`d
                    // handle to this pipe instance is still open, the instance
                    // stays alive until that duplicate closes too (like `close`
                    // on a dup'ed descriptor); our call sites drop the
                    // request-reading clone before streaming.
                    let handle = self
                        .handle
                        .lock()
                        .expect("pipe handle mutex poisoned")
                        .take();
                    drop(handle);
                }
            }
        }

        fn effective_timeout(&self, read: bool) -> Option<Duration> {
            if self.nonblocking.load(Ordering::Acquire) {
                return Some(Duration::ZERO);
            }
            let guard = if read {
                self.read_timeout
                    .lock()
                    .expect("read timeout mutex poisoned")
            } else {
                self.write_timeout
                    .lock()
                    .expect("write timeout mutex poisoned")
            };
            *guard
        }

        pub(super) fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            // A stream closed by `Shutdown::Both` reads as EOF.
            let Some(handle) = self.acquire_handle() else {
                return Ok(0);
            };
            let raw = handle.raw();
            let len = buffer.len().min(u32::MAX as usize) as u32;
            let event = create_event()?;
            let mut overlapped = new_overlapped(event.raw());
            let mut transferred: u32 = 0;
            // SAFETY: buffer and overlapped are valid for the duration of the
            // call; overlapped I/O keeps them alive until completion/cancel.
            let ok = unsafe {
                ReadFile(
                    raw,
                    buffer.as_mut_ptr(),
                    len,
                    &mut transferred,
                    &mut overlapped,
                )
            };
            if ok != 0 {
                return Ok(transferred as usize);
            }
            // SAFETY: reads this thread's last error.
            let code = unsafe { GetLastError() };
            match code {
                ERROR_IO_PENDING => {
                    let timeout = self.effective_timeout(true);
                    let millis = match timeout {
                        Some(_) => timeout_millis(timeout).unwrap_or(0),
                        None => INFINITE,
                    };
                    let timed_out_kind = if millis == 0 {
                        io::ErrorKind::WouldBlock
                    } else {
                        io::ErrorKind::TimedOut
                    };
                    // Unlike the write path below, a nonblocking read gets no
                    // 1 ms grace before cancelling: a `ReadFile` that returned
                    // `ERROR_IO_PENDING` has no data buffered yet, so
                    // `WouldBlock` is the right answer (a peer disconnect still
                    // surfaces as the real error from `cancel_and_drain`).
                    match finish_overlapped(raw, &mut overlapped, millis, || {
                        io::Error::new(timed_out_kind, "timed out reading from the pipe")
                    }) {
                        Ok(count) => Ok(count as usize),
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::BrokenPipe
                                    | io::ErrorKind::ConnectionReset
                                    | io::ErrorKind::UnexpectedEof
                            ) =>
                        {
                            Ok(0)
                        }
                        Err(error) => Err(error),
                    }
                }
                ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA => Ok(0),
                other => Err(map_error(other)),
            }
        }

        pub(super) fn write(&self, buffer: &[u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            let Some(handle) = self.acquire_handle() else {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "the pipe is closed",
                ));
            };
            let raw = handle.raw();
            let len = buffer.len().min(u32::MAX as usize) as u32;
            let event = create_event()?;
            let mut overlapped = new_overlapped(event.raw());
            let mut transferred: u32 = 0;
            // SAFETY: buffer and overlapped are valid for the duration of the
            // call; overlapped I/O keeps them alive until completion/cancel.
            let ok =
                unsafe { WriteFile(raw, buffer.as_ptr(), len, &mut transferred, &mut overlapped) };
            if ok != 0 {
                return Ok(transferred as usize);
            }
            // SAFETY: reads this thread's last error.
            let code = unsafe { GetLastError() };
            match code {
                ERROR_IO_PENDING => {
                    let timeout = self.effective_timeout(false);
                    let millis = match timeout {
                        Some(_) => timeout_millis(timeout).unwrap_or(0),
                        None => INFINITE,
                    };
                    let timed_out_kind = if millis == 0 {
                        io::ErrorKind::WouldBlock
                    } else {
                        io::ErrorKind::TimedOut
                    };
                    // Nonblocking write: wait 1 ms before cancelling so an async
                    // IRP the kernel can complete right away does finish instead
                    // of being starved into a spurious `WouldBlock`.
                    let wait_ms = if millis == 0 { 1 } else { millis };
                    let count = finish_overlapped(raw, &mut overlapped, wait_ms, || {
                        io::Error::new(timed_out_kind, "timed out writing to the pipe")
                    })?;
                    Ok(count as usize)
                }
                other => Err(map_error(other)),
            }
        }

        pub(super) fn flush(&self) -> io::Result<()> {
            // Byte-mode pipe writes are not user-space buffered; FlushFileBuffers
            // would block until the peer reads, which would bypass the write
            // timeout the caller configured.
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Instant;

    fn temp_socket_path(tag: &str) -> PathBuf {
        let dir = tempfile::tempdir().expect("tempdir");
        // Keep the directory alive by leaking it: the socket path must remain
        // valid for the test and `TempDir` would remove it on drop otherwise.
        let path = dir.path().join(format!("{tag}.sock"));
        std::mem::forget(dir);
        path
    }

    #[test]
    fn normalize_path_for_hash_strips_verbatim_prefix() {
        assert_eq!(
            normalize_path_for_hash(Path::new(r"\\?\C:\Users\Alice\app.sock")),
            normalize_path_for_hash(Path::new(r"C:\Users\Alice\app.sock")),
            "a verbatim path and its plain spelling must hash to one pipe"
        );
    }

    #[test]
    fn timeout_millis_rounds_sub_ms_up_and_avoids_infinite() {
        assert_eq!(timeout_millis(Some(Duration::ZERO)), Some(0));
        assert_eq!(timeout_millis(Some(Duration::from_micros(500))), Some(1));
        assert_eq!(
            timeout_millis(Some(Duration::from_secs(u64::MAX / 2))),
            Some(u32::MAX - 1),
            "a huge timeout must clamp below INFINITE so it cannot block forever"
        );
    }

    /// `close` must wake a blocked accept *before* waiting on the pool lock.
    ///
    /// `accept_with_timeout` holds the pool lock across its kernel wait, so a
    /// `close` that acquired the lock first would deadlock until the accept
    /// budget ran out. The closed flag plus the wake must release it promptly.
    #[cfg(windows)]
    #[test]
    fn close_unblocks_a_concurrent_accept_without_deadlock() {
        let path = temp_socket_path("close-unblocks-accept");
        let listener = LocalListener::bind(&path).expect("bind");
        let accepter = listener.clone();
        let accepted = std::thread::spawn(move || {
            accepter
                .accept_with_timeout(Duration::from_secs(30))
                .expect("a closed listener must not error the accept")
        });
        // Let the accept thread enter the kernel wait while holding the pool lock.
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        listener.close();
        let close_elapsed = started.elapsed();
        assert!(
            close_elapsed < Duration::from_millis(500),
            "close must not wait for a blocked accept: {close_elapsed:?}"
        );
        let outcome = accepted.join().expect("accept thread");
        assert!(
            outcome.is_none(),
            "a closed listener reports no connection, got {}",
            outcome.is_some()
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "accept must return promptly after close: {:?}",
            started.elapsed()
        );
    }

    /// A `close` that lands after an accept passed its pre-lock `closed` check
    /// must still be honoured once that accept (or a second accept queued on
    /// the pool mutex behind it) takes the lock: the accept returns `Ok(None)`
    /// promptly instead of refilling the pool and blocking its full 30 s budget
    /// while holding the mutex, and no pipe instance is left under the name.
    #[cfg(windows)]
    #[test]
    fn close_raced_with_a_queued_accept_recreates_no_pipe_instances() {
        let path = temp_socket_path("close-queued-accept");
        let listener = LocalListener::bind(&path).expect("bind");
        let first = listener.clone();
        let first_accept = std::thread::spawn(move || {
            first
                .accept_with_timeout(Duration::from_secs(30))
                .expect("a closed listener must not error the first accept")
        });
        // Let the first accept block in its kernel wait while holding the pool
        // lock, so the second accept queues on that mutex.
        std::thread::sleep(Duration::from_millis(100));
        let second = listener.clone();
        let second_accept = std::thread::spawn(move || {
            second
                .accept_with_timeout(Duration::from_secs(30))
                .expect("a closed listener must not error the second accept")
        });
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        listener.close();
        assert!(
            first_accept.join().expect("first accept thread").is_none(),
            "the first accept must report no connection after close"
        );
        assert!(
            second_accept
                .join()
                .expect("second accept thread")
                .is_none(),
            "an accept queued on the pool lock must report no connection after close"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "neither the queued accept nor close may wait out the 30 s budget: {:?}",
            started.elapsed()
        );

        // The pipe name must be gone: a client connect finds no instance, and
        // a later accept on the closed listener is a prompt no-op that does not
        // re-create one.
        let error =
            LocalStream::connect(&path).expect_err("no pipe instance may exist after close");
        assert_eq!(
            error.kind(),
            io::ErrorKind::NotFound,
            "a closed listener must leave no pipe instance behind, got {error:?}"
        );
        let again = Instant::now();
        assert!(
            listener
                .accept_with_timeout(Duration::from_secs(30))
                .expect("an accept on a closed listener must not error")
                .is_none(),
            "a closed listener must report no connection"
        );
        assert!(
            again.elapsed() < Duration::from_millis(500),
            "an accept on a closed listener must return promptly: {:?}",
            again.elapsed()
        );
        let error = LocalStream::connect(&path)
            .expect_err("an accept after close must not re-create a pipe instance");
        assert_eq!(
            error.kind(),
            io::ErrorKind::NotFound,
            "an accept after close must leave no pipe instance behind, got {error:?}"
        );
    }

    /// A peer disconnect must surface as EOF / `BrokenPipe` on a nonblocking
    /// stream instead of being folded into the timeout (which callers read as
    /// `WouldBlock` and spin on until their own budget expires).
    #[cfg(windows)]
    #[test]
    fn nonblocking_stream_detects_peer_disconnect_instead_of_spinning_to_timeout() {
        let path = temp_socket_path("nonblocking-disconnect");
        let listener = LocalListener::bind(&path).expect("bind");
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Some(stream) = listener
                    .accept_with_timeout(Duration::from_millis(100))
                    .expect("accept")
                {
                    return stream;
                }
            }
            panic!("the client never connected");
        });
        let client = LocalStream::connect(&path).expect("client connect");
        let mut server = server.join().expect("accept thread");
        drop(client);
        // Give the peer's close time to reach the server end of the pipe.
        std::thread::sleep(Duration::from_millis(50));
        server.set_nonblocking(true).expect("nonblocking");

        let started = Instant::now();
        let mut buffer = [0_u8; 16];
        let mut saw_disconnect = false;
        for _ in 0..20 {
            match server.read(&mut buffer) {
                Ok(0) => {
                    saw_disconnect = true;
                    break;
                }
                Ok(_) => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    saw_disconnect = true;
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => panic!("unexpected read error: {error}"),
            }
        }
        assert!(
            saw_disconnect,
            "a nonblocking read must report EOF/BrokenPipe, not keep returning WouldBlock"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "disconnect detection must be immediate: {:?}",
            started.elapsed()
        );

        let started = Instant::now();
        let mut saw_write_error = false;
        for _ in 0..20 {
            match server.write(b"ping") {
                Ok(_) => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    saw_write_error = true;
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => panic!("unexpected write error: {error}"),
            }
        }
        assert!(
            saw_write_error,
            "a nonblocking write must report BrokenPipe on a disconnected peer"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "write disconnect detection must be immediate: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn windows_pipe_name_is_deterministic_and_normalises_the_path() {
        let first = windows_pipe_name_for(Path::new(r"C:\Users\Me\State\superpowers-kanban.sock"));
        let second = windows_pipe_name_for(Path::new(r"C:\Users\Me\State\superpowers-kanban.sock"));
        assert_eq!(first, second, "same path must map to the same pipe");
        assert!(first.starts_with(r"\\.\pipe\yi-agent-"), "{first}");
        assert_eq!(first.len(), r"\\.\pipe\yi-agent-".len() + 32, "{first}");
        assert_ne!(first, windows_pipe_name_for(Path::new(r"C:\other.sock")));
        // Normalisation is unconditional so this holds on Unix too: casing and
        // `/` vs `\` spellings of one path map to one pipe on every platform.
        let other_case =
            windows_pipe_name_for(Path::new(r"c:\users\me\state\superpowers-kanban.sock"));
        assert_eq!(first, other_case);
        let mixed = windows_pipe_name_for(Path::new("C:\\Users/Me\\State/superpowers-kanban.sock"));
        assert_eq!(first, mixed);
    }

    #[test]
    fn bind_and_connect_round_trip() {
        let path = temp_socket_path("roundtrip");
        let listener = LocalListener::bind(&path).expect("bind");
        let server = std::thread::spawn(move || {
            let mut stream = listener
                .accept_with_timeout(Duration::from_secs(5))
                .expect("accept")
                .expect("a client must connect");
            let mut request = [0_u8; 4];
            stream.read_exact(&mut request).expect("read request");
            assert_eq!(&request, b"ping");
            stream.write_all(b"pong").expect("write reply");
            stream.flush().expect("flush");
        });
        let mut client = LocalStream::connect(&path).expect("connect");
        client.write_all(b"ping").expect("write request");
        client.flush().expect("flush");
        let mut reply = [0_u8; 4];
        client.read_exact(&mut reply).expect("read reply");
        assert_eq!(&reply, b"pong");
        server.join().expect("server thread");
    }

    /// `shutdown(Shutdown::Both)` must signal EOF to the peer without blocking
    /// on a peer that has not read the buffered bytes yet, and it must not
    /// discard those bytes either.
    ///
    /// A previous Windows implementation called `FlushFileBuffers` here, which
    /// blocks indefinitely until the peer reads, and `DisconnectNamedPipe`,
    /// which discards unread bytes. Closing the server handle instead lets the
    /// peer drain everything already written and then observe
    /// `ERROR_BROKEN_PIPE` (EOF) without the server waiting.
    #[test]
    fn shutdown_both_is_bounded_and_lets_the_peer_drain_buffered_bytes() {
        let path = temp_socket_path("shutdown-drain");
        let listener = LocalListener::bind(&path).expect("bind");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut stream = listener
                .accept_with_timeout(Duration::from_secs(5))
                .expect("accept")
                .expect("a client must connect");
            stream.write_all(b"final-frame").expect("write");
            stream.flush().expect("flush");
            // Signal EOF only through `shutdown`, while this stream is still
            // alive, so the close cannot be attributed to dropping it.
            started_tx.send(()).expect("notify start");
            stream.shutdown(Shutdown::Both).expect("close");
            done_tx.send(()).expect("notify done");
            // Keep the stream alive until the main thread has drained the peer.
            stream
        });

        let mut client = LocalStream::connect(&path).expect("connect");
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("server reached shutdown");
        // Deliberately do NOT read before `shutdown` returns: a stalled peer
        // must not be able to block the server's shutdown.
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("shutdown(Both) must not block on an unread pipe");

        // Buffered bytes written before shutdown must drain, followed by EOF.
        let mut received = Vec::new();
        let mut buf = [0_u8; 32];
        loop {
            let read = client.read(&mut buf).expect("read");
            if read == 0 {
                break;
            }
            received.extend_from_slice(&buf[..read]);
        }
        assert_eq!(received, b"final-frame");

        let _server_stream = server.join().expect("server thread");
    }

    #[test]
    fn connect_without_a_listener_fails_within_the_deadline() {
        let path = temp_socket_path("missing");
        let deadline = crate::deadline::Deadline::after(Duration::from_millis(300));
        let started = Instant::now();
        let error = LocalStream::connect_with_deadline(&path, &deadline).expect_err("no listener");
        let io_kind = match error {
            IpcError::Io(error) => error.kind(),
            other => panic!("expected IpcError::Io, got {other:?}"),
        };
        assert!(
            matches!(
                io_kind,
                io::ErrorKind::NotFound
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::TimedOut
            ),
            "{io_kind:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "connect must not hang: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn wake_accept_returns_from_a_blocked_accept_promptly() {
        let path = temp_socket_path("wake");
        let listener = LocalListener::bind(&path).expect("bind");
        let waker = listener.clone();
        let started = Instant::now();
        let wake_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            waker.wake_accept();
        });
        let outcome = listener
            .accept_with_timeout(Duration::from_secs(5))
            .expect("accept must not error");
        // Unix's self-connection surfaces as a real (empty) stream; Windows
        // wakes the wait and reports no connection. Both must return quickly.
        let _ = outcome;
        wake_thread.join().expect("wake thread");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "wake_accept must interrupt the wait: {:?}",
            started.elapsed()
        );
    }

    /// A wake is a one-shot nudge, not a latch: after it is observed the
    /// listener must go back to accepting new connections.
    ///
    /// On Unix the wake is a self-connection consumed by the next `accept`;
    /// on Windows it is an auto-reset kernel event consumed by the accept wait.
    /// Without consumption the first stop-path wake would leave
    /// `accept_with_timeout` returning `Ok(None)` forever, so a listener that
    /// was woken once could never serve another client.
    #[test]
    fn wake_accept_is_one_shot_and_accept_still_works_afterwards() {
        let path = temp_socket_path("wake-once");
        let listener = LocalListener::bind(&path).expect("bind");

        // The wake must land while the accept loop is blocked, so drive the
        // wake from another thread and let the main thread observe it.
        let waker = listener.clone();
        let wake = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            waker.wake_accept();
        });
        let woke = listener
            .accept_with_timeout(Duration::from_secs(5))
            .expect("accept must not error");
        wake.join().expect("wake thread");
        // Unix reports the self-connection as a stream and consumes it; Windows
        // reports `Ok(None)`. Either way the wake has been observed here.
        let _ = woke;

        // The listener must still accept a genuine client after the wake.
        let client = std::thread::spawn({
            let path = path.clone();
            move || {
                let mut stream = LocalStream::connect(&path).expect("client connects");
                stream.write_all(b"after-wake").expect("client writes");
                stream.flush().expect("client flushes");
                stream
            }
        });
        let mut accepted = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while accepted.is_none() && Instant::now() < deadline {
            accepted = listener
                .accept_with_timeout(Duration::from_millis(200))
                .expect("accept after wake");
        }
        let mut accepted = accepted
            .expect("a woken listener must accept a new client, not stay latched on the wake");
        let mut payload = [0_u8; 10];
        accepted
            .read_exact(&mut payload)
            .expect("accepted stream reads the client payload");
        assert_eq!(&payload, b"after-wake");
        drop(client.join().expect("client thread"));
    }

    /// `close` must release the listener's pending pipe instances even while a
    /// clone of the listener is still alive, and a wake racing that teardown
    /// must still be safe.
    ///
    /// The daemon keeps its `listener_wake` clone alive after the accept thread
    /// exits, so the pipe instances must be closed explicitly -- not merely when
    /// the last `LocalListener` reference drops -- before the instance lock is
    /// released and a replacement can bind the same name. On Unix `close` is a
    /// no-op (the socket is unlinked separately), so this pins the shared
    /// contract and type-checks the Windows path.
    #[test]
    fn close_is_idempotent_with_a_live_clone_and_wake_stays_safe() {
        let path = temp_socket_path("close");
        let listener = LocalListener::bind(&path).expect("bind");
        let waker = listener.clone();

        listener.close();
        listener.close();
        // The wake event is not a pipe instance and outlives `close`; a stop
        // from another thread that raced teardown must not touch a closed handle.
        waker.wake_accept();
        drop(waker);
        drop(listener);
    }

    #[test]
    fn concurrent_clients_are_all_served() {
        const CLIENTS: usize = 4;
        let path = temp_socket_path("concurrent");
        let listener = LocalListener::bind(&path).expect("bind");
        let server = std::thread::spawn(move || {
            let mut received = Vec::new();
            for _ in 0..CLIENTS {
                let mut stream = None;
                let deadline = Instant::now() + Duration::from_secs(10);
                while stream.is_none() && Instant::now() < deadline {
                    stream = listener
                        .accept_with_timeout(Duration::from_millis(200))
                        .expect("accept");
                }
                let mut stream = stream.expect("client connected");
                let mut line = Vec::new();
                let mut byte = [0_u8; 1];
                loop {
                    stream.read_exact(&mut byte).expect("read");
                    if byte[0] == b'\n' {
                        break;
                    }
                    line.push(byte[0]);
                }
                stream.write_all(&line).expect("echo");
                stream.write_all(b"\n").expect("echo newline");
                received.push(String::from_utf8(line).expect("utf8"));
            }
            received
        });

        let mut handles = Vec::new();
        for index in 0..CLIENTS {
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                let mut stream = LocalStream::connect(&path).expect("client connect");
                let payload = format!("client-{index}");
                stream
                    .write_all(format!("{payload}\n").as_bytes())
                    .expect("write");
                stream.flush().expect("flush");
                let mut reply = [0_u8; 64];
                let mut got = Vec::new();
                loop {
                    let read = stream.read(&mut reply).expect("read reply");
                    assert!(read > 0, "server closed before replying");
                    got.extend_from_slice(&reply[..read]);
                    if got.ends_with(b"\n") {
                        break;
                    }
                }
                got
            }));
        }

        for handle in handles {
            let got = handle.join().expect("client thread");
            assert!(got.ends_with(b"\n"));
        }
        let received = server.join().expect("server thread");
        let mut sorted = received;
        sorted.sort();
        assert_eq!(sorted, vec!["client-0", "client-1", "client-2", "client-3"]);
    }
}
