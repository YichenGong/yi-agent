//! Local IPC transport boundary.
//!
//! On Unix this is a thin wrapper over `UnixListener` / `UnixStream` with the
//! same behaviour as before. On Windows the Phase 0 build provides compile-time
//! stubs that fail with [`std::io::ErrorKind::Unsupported`]; the Named Pipe
//! transport replaces them in Phase 2 without changing callers.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

use super::IpcError;

#[cfg(windows)]
const WINDOWS_UNSUPPORTED: &str = "Windows Named Pipe transport not yet enabled";

#[cfg(windows)]
fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, WINDOWS_UNSUPPORTED)
}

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
/// name from the lower-cased path so every process resolving the same runtime
/// directory lands on the same pipe.
pub fn endpoint_for_socket_path(path: &Path) -> LocalEndpoint {
    #[cfg(unix)]
    {
        LocalEndpoint::UnixSocket(path.to_path_buf())
    }
    #[cfg(windows)]
    {
        use sha2::{Digest, Sha256};
        let normalized = path.to_string_lossy().to_ascii_lowercase();
        let digest = Sha256::digest(normalized.as_bytes());
        let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
        LocalEndpoint::NamedPipe(format!(r"\\.\pipe\yi-agent-{hex}"))
    }
}

/// A local listening endpoint.
pub struct LocalListener {
    #[cfg(unix)]
    inner: UnixListener,
    #[cfg(windows)]
    _private: (),
}

impl LocalListener {
    pub fn bind(path: impl AsRef<Path>) -> io::Result<Self> {
        #[cfg(unix)]
        {
            UnixListener::bind(path).map(|inner| Self { inner })
        }
        #[cfg(windows)]
        {
            let _ = path.as_ref();
            Err(unsupported())
        }
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_nonblocking(nonblocking)
        }
        #[cfg(windows)]
        {
            let _ = nonblocking;
            Err(unsupported())
        }
    }

    pub fn accept(&self) -> io::Result<LocalStream> {
        #[cfg(unix)]
        {
            self.inner
                .accept()
                .map(|(stream, _)| LocalStream::from_unix(stream))
        }
        #[cfg(windows)]
        {
            Err(unsupported())
        }
    }

    #[cfg(unix)]
    pub fn as_raw_fd(&self) -> std::os::unix::io::RawFd {
        self.inner.as_raw_fd()
    }
}

/// A connected local stream.
pub struct LocalStream {
    #[cfg(unix)]
    inner: UnixStream,
    #[cfg(windows)]
    _private: (),
}

impl LocalStream {
    pub fn connect(path: impl AsRef<Path>) -> io::Result<Self> {
        #[cfg(unix)]
        {
            UnixStream::connect(path).map(Self::from_unix)
        }
        #[cfg(windows)]
        {
            let _ = path.as_ref();
            Err(unsupported())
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
            let _ = (path, deadline);
            Err(IpcError::Io(unsupported()))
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
            Err(unsupported())
        }
    }

    #[cfg(unix)]
    fn from_unix(inner: UnixStream) -> Self {
        Self { inner }
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_nonblocking(nonblocking)
        }
        #[cfg(windows)]
        {
            let _ = nonblocking;
            Err(unsupported())
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_read_timeout(timeout)
        }
        #[cfg(windows)]
        {
            let _ = timeout;
            Err(unsupported())
        }
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.set_write_timeout(timeout)
        }
        #[cfg(windows)]
        {
            let _ = timeout;
            Err(unsupported())
        }
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        #[cfg(unix)]
        {
            self.inner.try_clone().map(Self::from_unix)
        }
        #[cfg(windows)]
        {
            Err(unsupported())
        }
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.shutdown(how)
        }
        #[cfg(windows)]
        {
            let _ = how;
            Err(unsupported())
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
            self.inner.read(buffer)
        }
        #[cfg(windows)]
        {
            let _ = buffer;
            Err(unsupported())
        }
    }
}

impl Write for LocalStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        #[cfg(unix)]
        {
            self.inner.write(buffer)
        }
        #[cfg(windows)]
        {
            let _ = buffer;
            Err(unsupported())
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.inner.flush()
        }
        #[cfg(windows)]
        {
            Err(unsupported())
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
