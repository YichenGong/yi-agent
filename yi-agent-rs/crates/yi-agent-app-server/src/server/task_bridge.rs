//! 与 daemon 的 IPC 转发，以及子 agent 任务摘要/轨迹的读取。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 2）。

use crate::protocol::RpcError;
use crate::session::ThreadSession;
use std::collections::HashMap;
use std::path::Path;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供；走 `crate::server::`
// 路径引用，避免后续搬移改变 `super::` 的含义。
use crate::server::{
    ProjectRuntimes, ThreadCancelOutcome, project_key, socket_for_thread, trace_rows,
};
use yi_agent_store::ipc::{DaemonClient, remote_error};

/// Cancels every live child a conversation owns, before its files go away.
///
/// The children live in the shared project runtime, where the conversation's
/// files are not the authority, so deleting them alone would leave the agents
/// running where nobody can see them. The cancellation is scoped by the
/// conversation marker rather than the root: several conversations share one
/// attached root, and a root-scoped cancel would stop a sibling's work too.
///
/// Unless `force` is set, live children stop the deletion so the caller can ask
/// the user first: losing running work to one click on a sidebar × is not a
/// decision the backend should make silently.
pub(crate) async fn cancel_thread_children(
    runtimes: &ProjectRuntimes,
    threads: &HashMap<String, ThreadSession>,
    thread_id: &str,
    force: bool,
) -> Result<ThreadCancelOutcome, String> {
    let cwd = threads
        .get(thread_id)
        .map(|session| session.cwd.clone())
        .ok_or_else(|| "the thread is not held in memory".to_string())?;
    let key = project_key(Path::new(&cwd));
    // Resolve the binding here, on the caller's task: it is a map lookup and a
    // lock, not IPC. Only the blocking round-trip moves off the worker.
    let binding = {
        let guard = runtimes.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(&key).cloned()
    }
    .ok_or_else(|| "no attached runtime for this project".to_string())?
    .map_err(|failure| failure.to_string())?;
    let thread_id = thread_id.to_owned();
    tokio::task::spawn_blocking(move || {
        let response =
            binding.send(
                |handle| yi_agent_store::ipc::IpcRequest::CancelThreadTasks {
                    session_id: handle.session_id.clone(),
                    thread_id: thread_id.clone(),
                    force,
                },
            )?;
        match response {
            yi_agent_store::ipc::IpcResponse::ThreadTasksCancelled { task_ids } => {
                Ok(ThreadCancelOutcome::Cancelled(task_ids.len()))
            }
            yi_agent_store::ipc::IpcResponse::ThreadHasActiveChildren { count } => {
                Ok(ThreadCancelOutcome::NeedsConfirmation(count))
            }
            other => Err(format!(
                "daemon returned a non-cancellation response: {other:?}"
            )),
        }
    })
    .await
    .map_err(|join_error| join_error.to_string())?
}
/// The task summaries the daemon holds for a conversation's directory.
pub(crate) async fn list_task_summaries(
    runtimes: &ProjectRuntimes,
    threads: &HashMap<String, ThreadSession>,
    thread_id: &str,
) -> Result<Vec<yi_agent_store::ipc::IpcTaskSummary>, String> {
    let socket = socket_for_thread(runtimes, threads, thread_id)
        .ok_or_else(|| "no attached runtime for this thread".to_string())?;
    let thread_id = thread_id.to_owned();
    tokio::task::spawn_blocking(move || {
        DaemonClient::with_socket(socket)
            .list_tasks(None, false, Some(thread_id))
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|join_error| join_error.to_string())?
}
/// Read a task's persisted trace, plus the high-water mark to resume from.
pub(crate) async fn read_task_trace(
    runtimes: &ProjectRuntimes,
    threads: &HashMap<String, ThreadSession>,
    thread_id: &str,
    task_id: &str,
) -> Result<(Vec<crate::protocol::AgentTraceRow>, i64), RpcError> {
    let socket = socket_for_thread(runtimes, threads, thread_id)
        .ok_or_else(|| RpcError::unknown_thread(thread_id))?;
    let task_id = task_id.to_owned();
    tokio::task::spawn_blocking(move || {
        DaemonClient::with_socket(socket)
            .read_trace(&task_id)
            .map(|snapshot| (trace_rows(snapshot.rows), snapshot.high_water_id))
            .map_err(|error| RpcError::internal(error.to_string()))
    })
    .await
    .map_err(|join_error| RpcError::internal(join_error.to_string()))?
}
/// Send one request to the daemon the conversation is attached to.
///
/// A request the daemon rejects is an error the caller must see, so the daemon's
/// own error frame is turned into the RPC error rather than swallowed. A
/// conversation with no attached runtime is an unknown-thread error, since there
/// is nothing to send to.
pub(crate) async fn forward_to_daemon(
    runtimes: &ProjectRuntimes,
    threads: &HashMap<String, ThreadSession>,
    thread_id: &str,
    request: yi_agent_store::ipc::IpcRequest,
) -> Result<yi_agent_store::ipc::IpcResponse, RpcError> {
    let socket = socket_for_thread(runtimes, threads, thread_id)
        .ok_or_else(|| RpcError::unknown_thread(thread_id))?;
    // The send itself is a blocking socket round-trip with a 30s (or
    // `wait_agent`-sized) budget. Doing it inline would park a tokio worker for
    // the whole reply window, so every other RPC, timer and cancellation in the
    // process waits behind one slow daemon. Hand it to the blocking pool, which
    // is what `rpc/thread/content/mod.rs` already does for the same reason.
    let client = DaemonClient::with_socket(socket);
    let response = tokio::task::spawn_blocking(move || client.send(request))
        .await
        .map_err(|join_error| RpcError::internal(join_error.to_string()))?
        .map_err(|error| RpcError::internal(format!("daemon is unavailable: {error}")))?;
    if let Some(rejection) = remote_error(&response) {
        return Err(RpcError::internal(format!(
            "daemon rejected the request: {rejection}"
        )));
    }
    Ok(response)
}

/// Turn a typed-client failure into the same user-facing wording the raw
/// forwarding used: a rejection is the daemon's answer, anything else means we
/// could not reach it. Collapsing the two into one prefix would tell the user
/// "unavailable" for a request the daemon explicitly refused.
///
/// A wrong-variant frame is a third case, not "unavailable": the daemon did
/// answer, it just answered the wrong question. `DaemonClient` reports that as
/// `Io(InvalidData)` carrying its own sentence, so it must be passed through
/// verbatim rather than prefixed -- the user does not need to be told the
/// daemon is unreachable when it plainly is reachable.
fn daemon_error(error: yi_agent_store::ipc::IpcError) -> RpcError {
    match error {
        yi_agent_store::ipc::IpcError::Remote { .. } => {
            RpcError::internal(format!("daemon rejected the request: {error}"))
        }
        yi_agent_store::ipc::IpcError::Io(io) if io.kind() == std::io::ErrorKind::InvalidData => {
            RpcError::internal(io.to_string())
        }
        other => RpcError::internal(format!("daemon is unavailable: {other}")),
    }
}

/// Ask the daemon what a cancellation would destroy, without doing it.
///
/// Typed rather than relayed: the caller only needs the token, the task ids and
/// the expiry, so a wrong-variant frame must not be mistaken for a preview.
pub(crate) async fn preview_cancel(
    runtimes: &ProjectRuntimes,
    threads: &HashMap<String, ThreadSession>,
    thread_id: &str,
    task_id: &str,
    recursive: bool,
) -> Result<yi_agent_store::ipc::CancelPreview, RpcError> {
    let socket = socket_for_thread(runtimes, threads, thread_id)
        .ok_or_else(|| RpcError::unknown_thread(thread_id))?;
    let task_id = task_id.to_owned();
    tokio::task::spawn_blocking(move || {
        DaemonClient::with_socket(socket)
            .preview_cancel(&task_id, recursive)
            .map_err(daemon_error)
    })
    .await
    .map_err(|join_error| RpcError::internal(join_error.to_string()))?
}

/// Confirm a previewed cancellation with the token it handed out.
pub(crate) async fn confirm_cancel(
    runtimes: &ProjectRuntimes,
    threads: &HashMap<String, ThreadSession>,
    thread_id: &str,
    task_id: &str,
    recursive: bool,
    confirmation_token: &str,
) -> Result<(), RpcError> {
    let socket = socket_for_thread(runtimes, threads, thread_id)
        .ok_or_else(|| RpcError::unknown_thread(thread_id))?;
    let task_id = task_id.to_owned();
    let confirmation_token = confirmation_token.to_owned();
    tokio::task::spawn_blocking(move || {
        DaemonClient::with_socket(socket)
            .confirm_cancel(&task_id, recursive, &confirmation_token)
            .map_err(daemon_error)
    })
    .await
    .map_err(|join_error| RpcError::internal(join_error.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::Mutex as StdMutex;
    use std::time::{Duration, Instant};

    /// A session whose cwd is the temp dir, so `project_key` finds the binding.
    #[cfg(unix)]
    fn session_at(dir: &Path, thread_id: &str) -> ThreadSession {
        let (prompt_tx, _prompt_rx) = tokio::sync::mpsc::channel(1);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel(1);
        let (interject_tx, _interject_rx) = tokio::sync::mpsc::channel(1);
        let (session_tx, _session_rx) = tokio::sync::mpsc::channel(1);
        ThreadSession {
            thread_id: thread_id.to_string(),
            cwd: dir.display().to_string(),
            model: "test".to_string(),
            active_turn_id: None,
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            side_source: None,
            yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
            detected_urls: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
            mcp: None,
            prompt_tx,
            interrupt_tx,
            interject_tx,
            in_flight_interjections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_tx,
            store: Arc::new(crate::thread_store::ThreadStore::new(dir)),
            status: Arc::new(StdMutex::new(crate::protocol::ThreadStatus::Idle)),
            subagent_tx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).0,
            writer_lock: None,
            live_session: None,
            context_inspector: crate::session::empty_context_inspector(),
        }
    }

    /// A daemon that accepts one request, waits `delay`, then answers `Ack`.
    ///
    /// The delay is the whole point: it is the window in which a blocking
    /// `send_request` would hold a tokio worker hostage.
    #[cfg(unix)]
    fn spawn_slow_daemon(
        socket: std::path::PathBuf,
        delay: Duration,
    ) -> std::thread::JoinHandle<()> {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut line = Vec::new();
            if BufReader::new(stream.try_clone().unwrap())
                .read_until(b'\n', &mut line)
                .is_err()
            {
                return;
            }
            let request: yi_agent_store::ipc::RequestEnvelope =
                serde_json::from_slice(&line).expect("the forwarded request must parse");
            std::thread::sleep(delay);
            let reply = yi_agent_store::ipc::ResponseEnvelope {
                protocol_version: yi_agent_store::ipc::PROTOCOL_VERSION,
                request_id: request.request_id,
                event_id: None,
                event: None,
                // `MessageQueued` is the ack for `SendUserMessage`; the exact
                // variant does not matter here, only that it is a valid frame.
                result: yi_agent_store::ipc::IpcResponse::MessageQueued,
            };
            let mut body = serde_json::to_vec(&reply).unwrap();
            body.push(b'\n');
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        })
    }

    #[cfg(unix)]
    fn runtimes_binding_to(socket: std::path::PathBuf, dir: &Path) -> ProjectRuntimes {
        let handle = yi_agent_subagent::binding::RuntimeHandle {
            socket_path: socket,
            workspace_root: dir.to_path_buf(),
            session_id: "s".to_string(),
            task_id: "t".to_string(),
            capability: "c".to_string(),
        };
        let mut map = HashMap::new();
        map.insert(
            project_key(dir),
            Ok(yi_agent_subagent::binding::RuntimeBinding::fixed(handle)),
        );
        Arc::new(StdMutex::new(map))
    }

    /// A slow daemon must not park the tokio worker that is serving the RPC loop.
    ///
    /// `forward_to_daemon` used to call the blocking `send_request` directly from
    /// an `async fn`, so a daemon that took 150ms to answer froze the whole
    /// current-thread runtime for 150ms: timers, other RPCs and cancellation all
    /// waited behind it. Offloading the blocking hop to `spawn_blocking` lets the
    /// 20ms timer fire while the daemon is still thinking.
    #[tokio::test(flavor = "current_thread")]
    #[cfg(unix)]
    async fn forward_to_daemon_does_not_block_the_tokio_worker() {
        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("runtime.sock");
        let daemon = spawn_slow_daemon(socket.clone(), Duration::from_millis(150));

        let runtimes = runtimes_binding_to(socket, dir.path());
        let mut threads = HashMap::new();
        threads.insert("thread-a".to_string(), session_at(dir.path(), "thread-a"));

        let forwarded = forward_to_daemon(
            &runtimes,
            &threads,
            "thread-a",
            yi_agent_store::ipc::IpcRequest::SendUserMessage {
                task_id: "task-1".to_string(),
                message: "hello".to_string(),
            },
        );
        // 起点必须在 `join!` 之前取：如果 timer 自己记时，一个同步阻塞的
        // `forward_to_daemon` 会先把 worker 占满，timer 直到 150ms 后才被首次
        // 轮询，于是它「自己看自己」永远只有 20ms——测试就测不出问题。
        let started = Instant::now();
        let timer = async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            started.elapsed()
        };
        let (response, timer_elapsed) = tokio::join!(forwarded, timer);

        response.expect("the daemon answered with a valid frame");
        assert!(
            timer_elapsed < Duration::from_millis(80),
            "a 20ms timer waited {timer_elapsed:?} behind a 150ms daemon: the worker was parked"
        );
        daemon.join().unwrap();
    }
}
