use super::*;

pub(crate) const COMMAND_WRITE_DEADLINE: Duration = Duration::from_secs(30);

pub(crate) const CLIENT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Slack added on top of a request's own blocking window.
///
/// The budget must outlive the window *and* the round trip that follows it, or
/// the client gives up in the one moment the daemon is about to answer.
const REPLY_BUDGET_SLACK: Duration = Duration::from_secs(15);

/// How long a client should wait for this request's reply.
///
/// The default [`CLIENT_REQUEST_TIMEOUT`] is a *liveness* bound: it exists so a
/// wedged daemon cannot hang a caller forever. A request that legitimately asks
/// the daemon to block (`WaitAgent` carries its own `timeout_ms`) is slower than
/// that by design, so the generic bound would fire while the daemon is still
/// doing exactly what it was asked to do -- and the caller reads "still
/// working" as "the daemon is broken".
///
/// Deriving the budget from the request keeps the tight bound everywhere else:
/// only a request that declares a longer window gets a longer deadline. An
/// unbounded wait keeps the default, because no finite budget could cover it.
pub fn reply_budget(request: &IpcRequest) -> Duration {
    reply_budget_with(request, CLIENT_REQUEST_TIMEOUT, REPLY_BUDGET_SLACK)
}

/// [`reply_budget`] with the two policy numbers as arguments.
///
/// Production always passes [`CLIENT_REQUEST_TIMEOUT`] and `REPLY_BUDGET_SLACK`;
/// the arguments exist so a test can pin the policy without waiting out the
/// production deadline (a wait longer than 30s costs 30s of wall clock).
pub fn reply_budget_with(
    request: &IpcRequest,
    default_timeout: Duration,
    slack: Duration,
) -> Duration {
    match request {
        IpcRequest::WaitAgent {
            timeout_ms: Some(window_ms),
            ..
        } => Duration::from_millis(*window_ms).saturating_add(slack),
        _ => default_timeout,
    }
}

/// Maps a socket read deadline onto the timeout it actually is.
///
/// macOS reports a unix-socket read deadline as `EAGAIN`
/// ([`std::io::ErrorKind::WouldBlock`], `os error 35`) while Linux reports
/// `TimedOut`; both mean "no reply within the deadline". Passing `EAGAIN`
/// through unchanged made a plain deadline look like an opaque transport fault
/// -- and `IpcError::Io` is `#[error(transparent)]`, so the literal
/// "Resource temporarily unavailable (os error 35)" reached the model.
///
/// Only `WouldBlock` is rewritten: a genuine `TimedOut` is already correct, and
/// rewriting it would discard whatever detail the OS attached.
fn classify_reply_error(error: std::io::Error, deadline: Duration) -> IpcError {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        return IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!(
                "the daemon did not answer within {}s (it may still be working)",
                deadline.as_secs_f32().round() as u64
            ),
        ));
    }
    IpcError::Io(error)
}

/// The longest socket path `sockaddr_un.sun_path` accepts, excluding the
/// terminating NUL. Linux allows 108; macOS and the BSDs allow 104. Taking the
/// smaller bound keeps one behaviour across platforms.
pub use crate::scope::MAX_SOCKET_PATH_BYTES;

/// The business daemon's socket for an explicitly known instance home.
///
/// `<instance_home>/sockets/<hash>/runtime.sock` — the rule itself lives in
/// [`crate::scope::daemon_socket`]; this wrapper adds the error mapping and the
/// `sun_path` length check callers need. Tests that must inject a home rather
/// than read the process environment call this directly.
pub fn socket_path_with_home(
    runtime_dir: &Path,
    instance_home: &Path,
) -> Result<PathBuf, IpcError> {
    let socket = crate::scope::daemon_socket(runtime_dir, instance_home);
    // Windows maps the path onto a Named Pipe name derived from a hash, so
    // `sun_path`'s length limit does not apply there.
    #[cfg(unix)]
    if socket.as_os_str().len() > MAX_SOCKET_PATH_BYTES {
        return Err(IpcError::SocketPathTooLong {
            path: socket.display().to_string(),
            limit: MAX_SOCKET_PATH_BYTES,
        });
    }
    Ok(socket)
}

/// The business daemon's socket for a runtime directory.
///
/// `<instance_home>/sockets/<hash>/runtime.sock` — the length depends on where the
/// instance lives, never on how deep the project is. The previous layout put it
/// beside the runtime directory, which overflowed `sun_path` on a deep checkout and
/// failed `bind` with `AF_UNIX path too long`.
///
/// The instance home is resolved from the environment because most callers hold
/// only a `runtime_dir`. A caller that already knows it should call
/// [`socket_path_with_home`] instead.
pub fn socket_path_for(runtime_dir: &Path) -> Result<PathBuf, IpcError> {
    let home =
        crate::scope::instance_home_for_sockets().ok_or(IpcError::InstanceHomeUnavailable)?;
    socket_path_with_home(runtime_dir, &home)
}

pub fn send_request(
    socket_path: impl AsRef<Path>,
    request: IpcRequest,
) -> Result<IpcResponse, IpcError> {
    send_request_with_version(socket_path, PROTOCOL_VERSION, request)
}

pub fn send_request_with_version(
    socket_path: impl AsRef<Path>,
    protocol_version: u32,
    request: IpcRequest,
) -> Result<IpcResponse, IpcError> {
    send_request_with_budget_policy(
        socket_path,
        protocol_version,
        request,
        CLIENT_REQUEST_TIMEOUT,
        REPLY_BUDGET_SLACK,
    )
}

/// [`send_request_with_version`] with the reply-budget policy as arguments.
///
/// The deadline follows the request: a plain query keeps the tight liveness
/// bound, while a request that asks the daemon to block gets a budget that
/// outlives its own window. Taking the default unconditionally here is what
/// turned every `wait_agent` longer than 30s into a transport failure while
/// the child was still running.
///
/// Production passes [`CLIENT_REQUEST_TIMEOUT`] and `REPLY_BUDGET_SLACK`. The
/// arguments exist so a test can shrink both and prove the same policy without
/// spending 30s of wall clock doing it.
pub fn send_request_with_budget_policy(
    socket_path: impl AsRef<Path>,
    protocol_version: u32,
    request: IpcRequest,
    default_timeout: Duration,
    slack: Duration,
) -> Result<IpcResponse, IpcError> {
    let reply_timeout = reply_budget_with(&request, default_timeout, slack);
    send_request_with_version_timeout(socket_path, protocol_version, request, reply_timeout)
}

/// `send_request_with_version` with an explicit reply deadline.
///
/// Factored out so the deadline is a *required argument* of the last hop rather
/// than an optional builder method a call site could forget, and so a test can
/// drive a near-instant deadline instead of waiting out the production one.
pub fn send_request_with_version_timeout(
    socket_path: impl AsRef<Path>,
    protocol_version: u32,
    request: IpcRequest,
    reply_timeout: Duration,
) -> Result<IpcResponse, IpcError> {
    let mut stream = LocalStream::connect(socket_path)?;
    // Bounded on the client too, not only on the server: a daemon that reads the
    // request and then never answers must not block the caller forever. A
    // timeout, like any other read error, surfaces through `read_limited_frame`
    // as a typed `IpcError`.
    stream.set_read_timeout(Some(reply_timeout))?;
    // Bound the write too: a daemon that stops reading must not block the
    // caller forever while the request frame is being sent.
    stream.set_write_timeout(Some(reply_timeout))?;
    let request_id = next_request_id();
    write_request(&mut stream, protocol_version, request_id.clone(), request)?;
    let response = read_limited_frame(&mut BufReader::new(stream))
        .map_err(|error| match error {
            // A deadline that fired must read as a deadline, not as whatever
            // errno this platform happens to use for `EAGAIN`.
            IpcError::Io(io) => classify_reply_error(io, reply_timeout),
            other => other,
        })?
        .ok_or_else(|| {
            IpcError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "daemon closed request connection",
            ))
        })?;
    let envelope: ResponseEnvelope = serde_json::from_slice(&response)?;
    if envelope.protocol_version != PROTOCOL_VERSION || envelope.request_id != request_id {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "response envelope identity mismatch",
        )));
    }
    Ok(envelope.result)
}

/// Turns a daemon error frame into a real error.
///
/// `send_request` deliberately hands back whatever frame the daemon sent. The
/// trace helpers below cannot: their whole contract is "a snapshot or nothing",
/// so an error frame must not reach a caller that would then read an empty
/// trace as a healthy task. [`DaemonClient`](super::DaemonClient) uses the same
/// conversion for every typed method, which is why this is public.
///
/// The message is carried through as-is. Filling a missing one in with the code
/// would make `IpcError::Remote` print `"not_found: not_found"` while
/// [`RemoteError`](super::RemoteError) prints `"not_found"` for the same frame.
pub fn into_result(response: IpcResponse) -> Result<IpcResponse, IpcError> {
    match response {
        IpcResponse::Error { code, message } => Err(IpcError::Remote { code, message }),
        result => Ok(result),
    }
}

pub fn subscribe(
    socket_path: impl AsRef<Path>,
    after_event_id: i64,
) -> Result<Subscription, IpcError> {
    subscribe_with_filters(socket_path, after_event_id, SubscriptionFilters::default())
}

pub fn subscribe_with_filters(
    socket_path: impl AsRef<Path>,
    after_event_id: i64,
    filters: SubscriptionFilters,
) -> Result<Subscription, IpcError> {
    let mut stream = LocalStream::connect(socket_path)?;
    let request_id = next_request_id();
    write_request(
        &mut stream,
        PROTOCOL_VERSION,
        request_id.clone(),
        IpcRequest::SubscribeEvents {
            after_event_id,
            filters,
        },
    )?;
    Ok(Subscription {
        reader: BufReader::new(stream),
        request_id,
    })
}

/// Ask the business socket for its `Status`, bounded end to end by `deadline`.
///
/// Distinct from [`send_request_with_version_timeout`] on purpose. That one sets a
/// *read* timeout and lets `UnixStream::connect` block for as long as the kernel
/// wants; a caller deciding "is a daemon already on this socket?" needs the whole
/// exchange -- connect, write, read -- inside one budget, or it cannot report
/// "unknown" honestly.
///
/// Every wait is therefore non-blocking plus `poll` on the *remaining* budget:
/// connect completes through `poll(POLLOUT)` + `SO_ERROR`, and the request/response
/// go through `write`/`read` retried on `EAGAIN` against the same deadline.
///
/// Read-only by construction: the only request this can send is `Status`, which is
/// how a probe may touch the business channel without changing anything about the
/// daemon it is looking at.
pub fn send_status_until(
    socket_path: impl AsRef<Path>,
    deadline: &crate::deadline::Deadline,
) -> Result<IpcResponse, IpcError> {
    let socket_path = socket_path.as_ref();
    let mut stream = LocalStream::connect_with_deadline(socket_path, deadline)?;
    let request_id = next_request_id();
    let frame = serde_json::to_vec(&RequestEnvelope {
        protocol_version: PROTOCOL_VERSION,
        request_id: request_id.clone(),
        command: IpcRequest::Status,
    })?;
    if frame.len() > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge);
    }
    write_all_until(&mut stream, &frame, deadline)?;
    write_all_until(&mut stream, b"\n", deadline)?;
    let line = read_line_until(&mut stream, deadline)?;
    let envelope: ResponseEnvelope = serde_json::from_slice(&line)?;
    // Same identity check as the blocking client: an answer addressed to a
    // different request, or spoken in a different protocol, is not an answer to
    // this probe. Reporting a mismatch as a reply would let a stale or foreign
    // frame read as "a daemon is here".
    if envelope.protocol_version != PROTOCOL_VERSION || envelope.request_id != request_id {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "response envelope identity mismatch",
        )));
    }
    Ok(envelope.result)
}

/// Waits for the remaining budget when the platform has no `poll` on the
/// transport (Named Pipes expose per-call timeouts instead).
#[cfg(not(unix))]
fn wait_for_deadline(deadline: &crate::deadline::Deadline) -> Result<(), IpcError> {
    if deadline.is_expired() {
        return Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the business socket did not answer within the budget",
        )));
    }
    // A short sleep keeps the retry loop cheap while still honouring the
    // shared deadline on every iteration.
    std::thread::sleep(std::time::Duration::from_millis(1));
    Ok(())
}

/// Write the whole buffer, polling on the remaining budget.
fn write_all_until(
    stream: &mut LocalStream,
    bytes: &[u8],
    deadline: &crate::deadline::Deadline,
) -> Result<(), IpcError> {
    use std::io::Write;
    stream.set_nonblocking(true)?;
    let mut written = 0;
    while written < bytes.len() {
        match stream.write(&bytes[written..]) {
            Ok(0) => {
                return Err(IpcError::Io(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "the peer closed the business socket while the request was being written",
                )));
            }
            Ok(count) => written += count,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                #[cfg(unix)]
                wait_for(stream.as_raw_fd(), libc::POLLOUT, deadline)?;
                #[cfg(not(unix))]
                wait_for_deadline(deadline)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(IpcError::Io(error)),
        }
    }
    Ok(())
}

/// Read one newline-terminated frame, polling on the remaining budget.
fn read_line_until(
    stream: &mut LocalStream,
    deadline: &crate::deadline::Deadline,
) -> Result<Vec<u8>, IpcError> {
    use std::io::Read;
    stream.set_nonblocking(true)?;
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => {
                if out.is_empty() {
                    return Err(IpcError::TruncatedFrame { received: 0 });
                }
                return Err(IpcError::TruncatedFrame {
                    received: out.len(),
                });
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    return Ok(out);
                }
                out.push(byte[0]);
                // Bounded like every other frame read: an unbounded peer must not be
                // able to grow this buffer without limit.
                if out.len() > MAX_FRAME_BYTES {
                    return Err(IpcError::FrameTooLarge);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                #[cfg(unix)]
                wait_for(stream.as_raw_fd(), libc::POLLIN, deadline)?;
                #[cfg(not(unix))]
                wait_for_deadline(deadline)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(IpcError::Io(error)),
        }
    }
}

pub(crate) fn write_request(
    stream: &mut LocalStream,
    protocol_version: u32,
    request_id: String,
    request: IpcRequest,
) -> Result<(), IpcError> {
    let frame = serde_json::to_vec(&RequestEnvelope {
        protocol_version,
        request_id,
        command: request,
    })?;
    if frame.len() > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge);
    }
    stream.write_all(&frame)?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    Ok(())
}

#[cfg(all(test, unix))]
mod frame_limit_tests {
    use super::*;

    /// 请求体变大之后不能被 IPC **截断**。
    ///
    /// 截断比报错危险得多：服务端会解析出一个少了尾巴的 JSON，要么整条拒绝，
    /// 要么在宽容解析下收下一个**假的**请求——于是一条本该被拒绝的写入变成了
    /// 一条内容不完整的成功。这里构造一个确定超过 1 MiB 的请求，断言客户端在
    /// 写盘之前就报 `FrameTooLarge`，而不是把半截帧发出去。
    #[test]
    fn oversized_request_is_refused_not_truncated() {
        // 约 1 MiB 的 objective 稳稳超过帧上限。
        let objective = "x".repeat(2 * 1024 * 1024);
        let request = IpcRequest::SpawnChild {
            session_id: "session-1".into(),
            parent_task_id: "task-1".into(),
            objective,
            mode: None,
            model: None,
            workdir: None,
            sandbox: None,
            fork_token: None,
            subagent_role: None,
        };
        let (client, _server) = LocalStream::pair().unwrap();
        let mut client = client;
        let error = write_request(&mut client, PROTOCOL_VERSION, "req-1".into(), request)
            .expect_err("an oversized frame must be refused");
        assert!(
            matches!(error, IpcError::FrameTooLarge),
            "expected FrameTooLarge, got {error:?}"
        );
    }
}

#[cfg(all(test, unix))]
mod late_reply_tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A reply that arrives after the deadline must be reported as a *timeout*,
    /// not as an opaque syscall error.
    ///
    /// macOS reports a unix-socket read deadline as `EAGAIN`
    /// (`ErrorKind::WouldBlock`, `os error 35`), and `IpcError::Io` is
    /// `#[error(transparent)]`, so the model used to see the literal
    /// "Resource temporarily unavailable (os error 35)". A caller holding a
    /// long-running request (a `wait_agent` that legitimately blocks for two
    /// minutes) read that as "the daemon is broken".
    #[test]
    fn a_reply_after_the_deadline_is_reported_as_a_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("runtime.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        // Accept, read the request, and stay busy: the daemon is *working*,
        // just not done within this client's budget.
        let server = std::thread::spawn(move || {
            let (mut stream, _addr) = listener.accept().unwrap();
            let mut discard = [0_u8; 128];
            let _ = std::io::Read::read(&mut stream, &mut discard);
            std::thread::sleep(Duration::from_secs(5));
        });

        let error = send_request_with_version_timeout(
            &socket,
            PROTOCOL_VERSION,
            IpcRequest::Status,
            Duration::from_millis(150),
        )
        .expect_err("a late reply must fail the client");

        match &error {
            IpcError::Io(io) => assert_eq!(
                io.kind(),
                std::io::ErrorKind::TimedOut,
                "a read deadline is a timeout, not a generic io failure: {error}"
            ),
            other => panic!("expected IpcError::Io, got {other:?}"),
        }
        let text = error.to_string();
        assert!(
            text.contains("did not answer within"),
            "the message must say the daemon did not answer in time: {text}"
        );
        assert!(
            !text.contains("os error"),
            "a raw errno is an implementation detail, not a model-visible fact: {text}"
        );
        drop(server);
    }
}

#[cfg(test)]
mod reply_budget_tests {
    use super::*;

    fn wait(timeout_ms: Option<u64>) -> IpcRequest {
        IpcRequest::WaitAgent {
            session_id: "s".into(),
            caller_task_id: "t".into(),
            capability: "c".into(),
            mode: "any".into(),
            timeout_ms,
        }
    }

    /// A client deadline must never fire before the request's own budget does.
    ///
    /// `wait_agent` asks the daemon to block for up to two minutes, but the
    /// shared client deadline is 30 seconds. Every wait longer than that came
    /// back as "Resource temporarily unavailable (os error 35)" while the child
    /// was still working: "still running" was being reported as "the daemon is
    /// broken".
    #[test]
    fn a_wait_budget_outlives_the_window_the_daemon_blocks_for() {
        let window = Duration::from_millis(120_000);
        let budget = reply_budget(&wait(Some(120_000)));
        assert!(
            budget > window,
            "the client must still be waiting when the daemon's window ends: {budget:?}"
        );
    }

    /// An unbounded wait cannot be covered by any deadline, so it keeps the
    /// default: this method must not silently unbound the client.
    #[test]
    fn an_unbounded_wait_keeps_the_default_budget() {
        assert_eq!(reply_budget(&wait(None)), CLIENT_REQUEST_TIMEOUT);
    }

    /// The budget is derived from the request, not a blanket raise: a plain
    /// query keeps the shared default so a wedged daemon still fails fast.
    #[test]
    fn a_plain_request_keeps_the_default_budget() {
        assert_eq!(reply_budget(&IpcRequest::Status), CLIENT_REQUEST_TIMEOUT);
    }
}

#[cfg(test)]
mod socket_path_tests {
    use super::*;

    /// The real project path that produced `AF_UNIX path too long` in practice:
    /// `<repo>/.yi-agent/runtime/runtime.sock` measured 108 bytes.
    const LONG_RUNTIME_DIR: &str = "/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.yi-agent/runtime";

    #[test]
    fn the_socket_lives_in_the_shared_directory_not_the_runtime_directory() {
        let runtime_dir = Path::new("/tmp/project/.yi-agent/runtime");

        let socket = socket_path_for(runtime_dir).expect("resolves");

        assert!(
            socket
                .components()
                .any(|component| component.as_os_str() == "sockets"),
            "socket must move to the shared directory: {}",
            socket.display()
        );
        assert!(
            !socket.starts_with(runtime_dir),
            "socket must no longer sit inside the runtime directory: {}",
            socket.display()
        );
        assert_eq!(socket.file_name().unwrap(), "runtime.sock");
    }

    #[test]
    fn a_deep_runtime_directory_does_not_lengthen_the_socket() {
        let shallow =
            socket_path_for(Path::new("/tmp/p/.yi-agent/runtime")).expect("shallow resolves");
        let deep = socket_path_for(Path::new(&format!("/tmp/{}", "x".repeat(600))))
            .expect("deep resolves");

        assert_eq!(
            shallow.as_os_str().len(),
            deep.as_os_str().len(),
            "length must depend only on the instance home"
        );
        #[cfg(unix)]
        assert!(deep.as_os_str().len() <= MAX_SOCKET_PATH_BYTES);
    }

    #[test]
    fn the_socket_is_deterministic_for_one_runtime_directory() {
        let runtime_dir = Path::new(LONG_RUNTIME_DIR);

        let first = socket_path_for(runtime_dir).expect("resolves");
        let second = socket_path_for(runtime_dir).expect("resolves");

        assert_eq!(
            first, second,
            "the daemon and every client must resolve the identical socket"
        );
    }

    #[test]
    fn distinct_runtime_directories_get_distinct_sockets() {
        let one = socket_path_for(Path::new(LONG_RUNTIME_DIR)).expect("resolves");
        let other =
            socket_path_for(Path::new(&format!("{LONG_RUNTIME_DIR}-other"))).expect("resolves");

        assert_ne!(
            one, other,
            "project isolation must survive the fallback: different projects need different sockets"
        );
    }

    #[test]
    fn a_shared_runtime_directory_resolves_to_one_socket() {
        // An explicitly shared runtime directory must still yield a single socket,
        // so two projects pointed at it attach to the same daemon.
        let shared = Path::new(
            "/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/shared-runtime-dir/runtime",
        );

        let first = socket_path_for(shared).expect("resolves");
        let second = socket_path_for(shared).expect("resolves");

        assert_eq!(first, second);
    }
}

#[cfg(all(test, unix))]
mod socket_identity_tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixListener;

    fn identity(path: &Path) -> (u64, u64) {
        let metadata = fs::symlink_metadata(path).expect("node must exist");
        (metadata.dev(), metadata.ino())
    }

    #[test]
    fn a_socket_node_we_still_own_is_removed() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("own.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let recorded = identity(&path);

        remove_socket_if_same_inode(&path, Some(recorded));

        assert!(!path.exists(), "our own socket node must be cleaned up");
        drop(listener);
    }

    #[test]
    fn a_replacement_socket_at_the_same_path_is_left_alone() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("reused.sock");
        let first = UnixListener::bind(&path).unwrap();
        let stale_identity = identity(&path);
        // 换掉节点：unlink 后重新 bind，拿到一个 (dev, ino) 不同的新节点。
        // 注意 drop(listener) 本身**不会** unlink 文件——必须先显式删。
        drop(first);
        std::fs::remove_file(&path).unwrap();
        let _replacement = UnixListener::bind(&path).unwrap();
        assert_ne!(
            stale_identity,
            identity(&path),
            "precondition: rebinding the same path must yield a new inode"
        );

        remove_socket_if_same_inode(&path, Some(stale_identity));

        assert!(
            path.exists(),
            "a socket node bound by a replacement daemon must survive the outgoing daemon's cleanup"
        );
    }

    #[test]
    fn an_unknown_identity_removes_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("unknown.sock");
        let _listener = UnixListener::bind(&path).unwrap();

        remove_socket_if_same_inode(&path, None);

        assert!(
            path.exists(),
            "without a recorded identity the cleanup must not guess"
        );
    }

    #[test]
    fn a_vanished_node_is_not_an_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("absent.sock");

        remove_socket_if_same_inode(&path, Some((0, 0)));

        assert!(!path.exists());
    }
}

#[cfg(all(test, unix))]
mod client_request_timeout_tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A client must never block forever on a daemon that accepts the
    /// connection but never answers. The server side already bounds its reads
    /// (1s) and writes (30s), and the plugin hop bounds both; the client->daemon
    /// hop was the only one left unbounded, so a wedged daemon turned into an
    /// infinite hang for every caller (and for any tokio thread that called it).
    #[test]
    fn a_daemon_that_never_answers_fails_the_client_fast() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("runtime.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        // Accept in the background and then deliberately say nothing: this is a
        // daemon that is up (connect succeeds) but wedged (no reply).
        let server = std::thread::spawn(move || {
            let (_stream, _addr) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_secs(30));
        });

        let started = Instant::now();
        let result = send_request_with_version_timeout(
            &socket,
            PROTOCOL_VERSION,
            IpcRequest::Status,
            Duration::from_millis(150),
        );
        let elapsed = started.elapsed();

        assert!(
            result.is_err(),
            "a silent daemon must surface an error, not block: {result:?}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "the client must give up promptly, took {elapsed:?}"
        );
        drop(server);
    }
}
