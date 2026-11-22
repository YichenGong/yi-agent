//! The host side of session delegation: one binding per conversation, one turn
//! client per run.
//!
//! The whole point is that a **conversation** is not an execution. Its last run
//! may have ended in `stalled` and that must not make `spawn_agent` impossible
//! forever; what gates a write is the live binding and the turn that is open
//! right now. This module owns both, and splits them so a tool can never hold the
//! wider one:
//!
//! * [`SessionHost`] holds the binding capability. It never leaves the host, and
//!   no tool ever receives it.
//! * [`SessionTurnClient`] holds the turn secret plus a fixed socket. It is a
//!   snapshot of *this* run; a later turn cannot be borrowed through it, because
//!   nothing in it can be refreshed.
//!
//! Failure is reported as [`SessionClientError`] and, in particular, a transport
//! failure is never retried for a write that changes daemon state: a lost reply
//! means the spawn may already have happened.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use yi_agent_lifecycle::foreground::ExecutionIdentity;
use yi_agent_lifecycle::session_delegation::{
    PrepareSession, SessionBinding, SessionFailure, SessionFailureCode, SessionFence,
    SessionIdentity, SessionRef, SessionTurn,
};
use yi_agent_store::ipc::{
    IpcRequest, IpcResponse, PROTOCOL_VERSION, RequestEnvelope, ResponseEnvelope,
    SessionHostControlFrame, SessionHostControlRequest, send_request,
};

use crate::binding::{RuntimeHandle, is_liveness_error};
use crate::thread_root::{SessionContainerAttachment, ThreadRoot};

/// How a host-side session call failed.
///
/// Three kinds, kept apart because they mean different things to a model: the
/// daemon made a decision, the transport broke, or the two sides disagree about
/// the protocol. Only the first is about this conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionClientError {
    /// The daemon answered with a stable `SessionFailure`.
    Rejected(SessionFailure),
    /// The request did not complete. For a write, the outcome is unknown.
    Transport(String),
    /// The client's own reply deadline fired before the daemon answered.
    ///
    /// Kept apart from [`Self::Transport`] because it says nothing about the
    /// daemon's health: a `wait_agent` that blocks for two minutes is *supposed*
    /// to be quiet, so a deadline here means "not finished yet", not "broken".
    /// For a read that is retryable; for a write it is still ambiguous, which is
    /// why the kind is reported rather than silently retried.
    Timeout(String),
    /// The request never reached a daemon: `connect` itself failed.
    ///
    /// Kept apart from [`Self::Transport`] because it is the one transport failure
    /// that is *not* ambiguous. Nothing was written, so a repair followed by a
    /// single retry cannot duplicate a side effect -- which is what makes a host
    /// that lost its daemon able to prepare the next turn instead of failing for
    /// the rest of the process's life.
    Connect(String),
    /// The daemon does not speak this lifecycle, or answered something else.
    Protocol(String),
}

impl SessionClientError {
    pub fn code(&self) -> Option<SessionFailureCode> {
        match self {
            Self::Rejected(failure) => Some(failure.code),
            _ => None,
        }
    }

    /// Whether the request provably never reached a daemon.
    ///
    /// True only for a failure that happened before any byte was written, so the
    /// caller may repair the runtime and send the same request once more without
    /// risking a second real side effect.
    pub fn never_reached_a_daemon(&self) -> bool {
        matches!(self, Self::Connect(_))
    }

    /// Whether the caller may retry the *same* request safely.
    ///
    /// Only a rejection is a decision: a stale binding or a closed turn can be
    /// fixed and retried. A transport failure on a write is explicitly not
    /// retryable here -- the request may have been applied, and "retry" would then
    /// be a second real side effect.
    pub fn is_retryable_decision(&self) -> bool {
        matches!(
            self,
            Self::Rejected(SessionFailure {
                code: SessionFailureCode::StaleBinding
                    | SessionFailureCode::StaleGeneration
                    | SessionFailureCode::StaleTurn
                    | SessionFailureCode::AdmissionClosed,
                ..
            })
        )
    }

    /// Whether this failure is only "the daemon had not answered yet".
    ///
    /// A read may be sent again: it changes nothing, so a second wait is just a
    /// second wait. A write must not be, which is why the caller decides.
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Timeout(_))
    }
}

impl std::fmt::Display for SessionClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(failure) => {
                write!(
                    formatter,
                    "session delegation refused ({:?}): {}",
                    failure.code, failure.reason
                )
            }
            Self::Transport(message) => {
                write!(formatter, "session delegation transport: {message}")
            }
            Self::Timeout(message) => {
                write!(formatter, "session delegation timed out: {message}")
            }
            Self::Connect(message) => {
                write!(
                    formatter,
                    "session delegation could not reach a daemon: {message}"
                )
            }
            Self::Protocol(message) => write!(formatter, "session delegation protocol: {message}"),
        }
    }
}

impl std::error::Error for SessionClientError {}

/// Whether an IPC failure happened before any byte reached a daemon.
///
/// Same classification the legacy root path uses: a `connect` that never
/// happened means the request was never delivered, so repairing and resending is
/// safe, while `TimedOut` / `UnexpectedEof` are read-side and stay ambiguous.
fn never_connected(error: &yi_agent_store::ipc::IpcError) -> bool {
    match error {
        yi_agent_store::ipc::IpcError::Io(io) => matches!(
            io.kind(),
            std::io::ErrorKind::NotFound
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::NotConnected
        ),
        _ => false,
    }
}

/// Whether the client's own reply deadline fired.
///
/// Read-side by construction: the request was written, so this says nothing
/// about whether the daemon has done it -- only that no answer arrived in time.
fn is_deadline(error: &yi_agent_store::ipc::IpcError) -> bool {
    matches!(
        error,
        yi_agent_store::ipc::IpcError::Io(io)
            if io.kind() == std::io::ErrorKind::TimedOut
    )
}

fn failure_from_response(response: IpcResponse) -> SessionClientError {
    match response {
        IpcResponse::SessionDelegationRejected { failure } => SessionClientError::Rejected(failure),
        IpcResponse::UnsupportedProtocol { .. } => SessionClientError::Protocol(
            "the daemon does not advertise the session delegation lifecycle".to_string(),
        ),
        IpcResponse::Error { code, message } => SessionClientError::Protocol(format!(
            "{code}: {}",
            message.unwrap_or_else(|| code.to_string())
        )),
        other => SessionClientError::Protocol(format!("unexpected session response: {other:?}")),
    }
}

/// One conversation's host: the binding, reused for the life of the driver.
///
/// Prepared once and kept, not rebuilt per turn: a new binding per turn would look
/// like a driver replacement every time and demand a stop proof that has nothing
/// to prove.
pub struct SessionHost {
    root: Arc<ThreadRoot>,
    identity: SessionIdentity,
    /// A replacement resume digest, written only when this host upgrades an
    /// existing capability. `None` for a normal re-prepare.
    replacement_resume_digest: Option<String>,
    host_run_id: String,
    attached: SessionContainerAttachment,
    live: Mutex<Option<SessionBinding>>,
    /// The last turn this host opened and could not prove closed.
    ///
    /// A host that begins a new turn while this is set would be running two turns
    /// for one conversation, so it refuses instead. The whole [`SessionTurn`] is
    /// kept, not just its id: confirming the close re-sends that exact structure,
    /// and an id alone would need a lookup that does not exist.
    unclosed: Mutex<Option<SessionTurn>>,
}

impl SessionHost {
    /// Builds a host for one already-attached container.
    ///
    /// `host_run_id` names this process as the owner; it is not authority. A new
    /// process that only repeats it still cannot get the binding back.
    pub fn new(
        root: Arc<ThreadRoot>,
        identity: SessionIdentity,
        replacement_resume_digest: Option<String>,
        attached: SessionContainerAttachment,
    ) -> Self {
        Self::new_for_run(
            root,
            identity,
            replacement_resume_digest,
            attached,
            format!("host-{}", uuid::Uuid::new_v4()),
        )
    }

    /// The same host, with the run id the *authorization* names.
    ///
    /// A managed identity is verified against `authorization.client_run_id ==
    /// host_run_id`, so a random per-host id could never be authorized by the
    /// guardian. Embedded hosts keep the random id: nothing ties them to a lease.
    pub fn new_for_run(
        root: Arc<ThreadRoot>,
        identity: SessionIdentity,
        replacement_resume_digest: Option<String>,
        attached: SessionContainerAttachment,
        host_run_id: String,
    ) -> Self {
        Self {
            root,
            identity,
            replacement_resume_digest,
            host_run_id,
            attached,
            live: Mutex::new(None),
            unclosed: Mutex::new(None),
        }
    }

    pub fn attached(&self) -> &SessionContainerAttachment {
        &self.attached
    }

    /// The handle a turn's writes must carry: the **container**, not the root the
    /// host attached through.
    ///
    /// `ThreadRoot::handle()` answers with the task the host attached as -- for a
    /// TUI or `run` that is the application root, which is a different task from
    /// this conversation's container. A turn's fence names the container, so a
    /// write sent under the application root is refused as `authority_denied`
    /// ("the turn belongs to another container"): the two have to be the same
    /// task or the daemon cannot tell whose turn is writing.
    ///
    /// Only the identity differs; the socket and workspace still come from the
    /// live runtime, and the capability stays the turn's own secret.
    fn container_handle(&self) -> Result<RuntimeHandle, SessionClientError> {
        let shared = self.root.handle().map_err(SessionClientError::Transport)?;
        Ok(RuntimeHandle {
            socket_path: shared.socket_path,
            workspace_root: self.attached.workspace_root.clone(),
            session_id: self.attached.session_id.clone(),
            task_id: self.attached.root_id.clone(),
            capability: shared.capability,
        })
    }

    pub fn root(&self) -> &Arc<ThreadRoot> {
        &self.root
    }

    /// (Re)establishes the binding, reusing a still-valid one.
    ///
    /// Everything the daemon needs to decide "same live owner" or "genuine
    /// replacement" goes into the request: the current binding when we still have
    /// one, and the stop proofs when we do not.
    pub fn prepare(&mut self, operation_id: &str) -> Result<(), SessionClientError> {
        let current = self
            .live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let handle = self.root.handle().map_err(SessionClientError::Transport)?;
        let request = PrepareSession {
            root: SessionRef {
                session_id: self.attached.session_id.clone(),
                root_id: self.attached.root_id.clone(),
            },
            operation_id: operation_id.to_string(),
            host_run_id: self.host_run_id.clone(),
            expected_binding_epoch: current
                .as_ref()
                .map(|binding| binding.fence.binding_epoch)
                .unwrap_or_default(),
            identity: self.identity.clone(),
            current_binding: current.clone(),
            replacement_resume_digest: self.replacement_resume_digest.clone(),
            // Stop proofs are collected by the host that is replacing a driver.
            // This host has never registered an execution of its own, so it has
            // nothing it can honestly prove -- claiming otherwise would be a lie
            // about a process it did not observe.
            stopped: Vec::new(),
        };
        self.apply_prepared(&handle, request)
    }

    fn apply_prepared(
        &mut self,
        handle: &RuntimeHandle,
        request: PrepareSession,
    ) -> Result<(), SessionClientError> {
        let response = send_request(
            &handle.socket_path,
            IpcRequest::PrepareSessionDelegation {
                request: request.clone(),
            },
        )
        .map_err(|error| self.transport_failure(&error))?;
        let IpcResponse::SessionPrepared { binding } = response else {
            return Err(failure_from_response(response));
        };
        // A prepared binding is adopted only if it describes the container this
        // host attached. Anything else would silently bind us to another session.
        if binding.fence.root != request.root {
            return Err(SessionClientError::Protocol(
                "the daemon prepared a binding for another container".to_string(),
            ));
        }
        *self
            .live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(binding);
        Ok(())
    }

    /// Opens one turn and returns the client the tools run under.
    pub fn begin_turn(&mut self, turn_id: &str) -> Result<SessionTurnClient, SessionClientError> {
        if let Some(unclosed) = self
            .unclosed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|turn| turn.turn_id.clone())
        {
            // Refusing beats opening a second turn: the previous one's tools could
            // still be mid-call, and the daemon would replace it underneath them.
            return Err(SessionClientError::Rejected(SessionFailure::new(
                SessionFailureCode::AdmissionClosed,
                format!("turn {unclosed} was never proven closed"),
            )));
        }
        if self
            .live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_none()
        {
            self.prepare(turn_id)?;
        }
        let binding = self
            .live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .expect("a binding was just prepared");
        let handle = self.container_handle()?;
        let response = send_request(
            &handle.socket_path,
            IpcRequest::BeginSessionTurn {
                binding: binding.clone(),
                turn_id: turn_id.to_string(),
            },
        )
        .map_err(|error| self.transport_failure(&error))?;
        let IpcResponse::SessionTurnOpened { turn } = response else {
            return Err(failure_from_response(response));
        };
        // The turn's own fence must agree with the binding it was opened under,
        // or the daemon answered about a different generation than the one we
        // will send writes to.
        if turn.fence != binding.fence || turn.turn_id != turn_id {
            return Err(SessionClientError::Protocol(
                "the daemon opened a turn outside the prepared binding".to_string(),
            ));
        }
        Ok(SessionTurnClient::new(handle, turn))
    }

    /// Closes a turn. The local side closes first, always.
    ///
    /// A transport failure here leaves the turn *unknown*, not open: the host
    /// refuses to begin another turn until it is proven closed, because that is
    /// the only safe reading of "we could not tell".
    pub fn finish_turn(&mut self, turn: &SessionTurnClient) -> Result<(), SessionClientError> {
        turn.close_locally();
        let handle = turn.handle();
        self.close_turn(&handle.socket_path, turn.context())
    }

    /// Closes a turn we only carry the durable record of.
    ///
    /// `end_session_turn` 对已关闭或不存在的回合都返回 `Ok`，所以这是在“本进程
    /// 不确定上次是否关成功”时唯一安全的确认方式。它是幂等的：重发同一个请求
    /// 不会铸出新的权威，因此可以放心用来清除“未确认的关闭”。
    pub fn end_turn(&mut self, turn: &SessionTurn) -> Result<(), SessionClientError> {
        // 打在容器 socket、以容器 `task_id` 为身份（`container_handle`），而不是
        // `ThreadRoot` 的 handle：后者对 TUI/`run` 来说是应用根，另一个任务。
        let handle = self.container_handle()?;
        self.close_turn(&handle.socket_path, turn)
    }

    /// The one close path: record the outcome in `unclosed` and map the response.
    ///
    /// Both entry points differ only in which handle they send under, so keeping
    /// one body here is what guarantees `finish_turn` and `end_turn` agree about
    /// what counts as confirmed.
    fn close_turn(
        &mut self,
        socket_path: &std::path::Path,
        turn: &SessionTurn,
    ) -> Result<(), SessionClientError> {
        match send_request(
            socket_path,
            IpcRequest::EndSessionTurn { turn: turn.clone() },
        ) {
            Ok(IpcResponse::SessionTurnClosed) => {
                *self
                    .unclosed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                Ok(())
            }
            Ok(response) => {
                // A refusal is still a decision about this turn; the local close
                // stands, and the caller learns the daemon did not confirm it.
                *self
                    .unclosed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(turn.clone());
                Err(failure_from_response(response))
            }
            Err(error) => {
                *self
                    .unclosed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(turn.clone());
                Err(self.transport_failure(&error))
            }
        }
    }

    /// Whether a turn was closed locally but the daemon never confirmed it.
    pub fn has_unconfirmed_turn(&self) -> bool {
        self.unclosed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    /// Registers this turn's execution before it does any work.
    ///
    /// Over the host control stream, never a business command: the daemon records
    /// the row before answering, so a host that dies leaves a `starting` row that
    /// blocks the next driver instead of passing for "never started".
    pub fn register_execution(
        &mut self,
        turn_id: &str,
    ) -> Result<ExecutionIdentity, SessionClientError> {
        let binding = self.binding()?;
        let handle = self.root.handle().map_err(SessionClientError::Transport)?;
        let mut control = HostControl::open(&handle.socket_path, binding)?;
        match control.request(SessionHostControlRequest::Register {
            turn_id: turn_id.to_string(),
        })? {
            IpcResponse::SessionHostExecutionRegistered { execution } => Ok(execution),
            other => Err(failure_from_response(other)),
        }
    }

    /// Reports the stop proof for an execution this stream registered.
    ///
    /// Takes `&self`: reporting a stop is not a change to the host's own identity,
    /// and a caller often holds the host only behind a shared reference while the
    /// turn it just joined is being retired.
    pub fn record_stopped(
        &self,
        evidence: yi_agent_lifecycle::foreground::StopEvidence,
    ) -> Result<(), SessionClientError> {
        let binding = self.binding()?;
        let handle = self.root.handle().map_err(SessionClientError::Transport)?;
        let mut control = HostControl::open(&handle.socket_path, binding)?;
        match control.request(SessionHostControlRequest::Stopped {
            evidence: Box::new(evidence),
        })? {
            IpcResponse::SessionHostStopRecorded => Ok(()),
            other => Err(failure_from_response(other)),
        }
    }

    /// The fence of the binding this host currently holds.
    ///
    /// A host that reports its own execution's stop has to name the fence it is
    /// bound under, and only the host knows it: the caller observed a join, not a
    /// generation. `None` means nothing is prepared, so there is nothing to retire.
    pub fn binding_fence(&self) -> Option<SessionFence> {
        self.live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|binding| binding.fence.clone())
    }

    fn binding(&self) -> Result<SessionBinding, SessionClientError> {
        self.live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(|| {
                SessionClientError::Protocol("the session host is not prepared".to_string())
            })
    }

    /// Turns a transport error into the honest answer for this layer.
    ///
    /// A liveness failure is *not* retried: every request that reaches here changes
    /// daemon state or mints a capability, and a lost reply means it may already
    /// have happened. The message says so, so a model checks before trying again.
    fn transport_failure(&self, error: &yi_agent_store::ipc::IpcError) -> SessionClientError {
        // A failed `connect` wrote nothing, so the request cannot have happened.
        // That is the difference between "the daemon is gone, fix it and continue"
        // and "the answer was lost, so this write is unknown".
        if never_connected(error) {
            return SessionClientError::Connect(error.to_string());
        }
        if is_liveness_error(error) {
            return SessionClientError::Transport(
                "the runtime connection failed and the request was NOT retried: it may \
                 already have been applied. Re-prepare the session before retrying."
                    .to_string(),
            );
        }
        SessionClientError::Transport(error.to_string())
    }
}

/// The host control stream: one connection, opened with the binding capability.
struct HostControl {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    request_id: String,
}

impl HostControl {
    fn open(
        socket_path: &std::path::Path,
        binding: SessionBinding,
    ) -> Result<Self, SessionClientError> {
        let mut stream = UnixStream::connect(socket_path)
            .map_err(|error| SessionClientError::Transport(error.to_string()))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .map_err(|error| SessionClientError::Transport(error.to_string()))?;
        let request_id = format!("host-control-{}", uuid::Uuid::new_v4());
        let envelope = RequestEnvelope {
            protocol_version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            command: IpcRequest::OpenSessionHostControl { binding },
        };
        write_envelope(&mut stream, &envelope)?;
        let mut reader = BufReader::new(
            stream
                .try_clone()
                .map_err(|error| SessionClientError::Transport(error.to_string()))?,
        );
        let ready = read_envelope(&mut reader, &request_id)?;
        match ready {
            IpcResponse::SessionHostControlReady => Ok(Self {
                writer: stream,
                reader,
                request_id,
            }),
            other => Err(failure_from_response(other)),
        }
    }

    fn request(
        &mut self,
        request: SessionHostControlRequest,
    ) -> Result<IpcResponse, SessionClientError> {
        let frame = SessionHostControlFrame {
            request_id: format!("{}-{}", self.request_id, next_sequence()),
            request,
        };
        let bytes = serde_json::to_vec(&frame)
            .map_err(|error| SessionClientError::Protocol(error.to_string()))?;
        self.writer
            .write_all(&bytes)
            .and_then(|()| self.writer.write_all(b"\n"))
            .and_then(|()| self.writer.flush())
            .map_err(|error| SessionClientError::Transport(error.to_string()))?;
        // The daemon answers each control frame in place; a read failure means the
        // stream is gone, which is not retryable for a state-changing frame.
        read_envelope(&mut self.reader, &self.request_id).map_err(|error| match error {
            SessionClientError::Protocol(_) => error,
            SessionClientError::Rejected(failure) => SessionClientError::Rejected(failure),
            SessionClientError::Transport(message) => SessionClientError::Transport(message),
            SessionClientError::Timeout(message) => SessionClientError::Timeout(message),
            SessionClientError::Connect(message) => SessionClientError::Connect(message),
        })
    }
}

fn next_sequence() -> u64 {
    use std::sync::atomic::AtomicU64;
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

fn write_envelope(
    stream: &mut UnixStream,
    envelope: &RequestEnvelope,
) -> Result<(), SessionClientError> {
    let frame = serde_json::to_vec(envelope)
        .map_err(|error| SessionClientError::Protocol(error.to_string()))?;
    stream
        .write_all(&frame)
        .and_then(|()| stream.write_all(b"\n"))
        .and_then(|()| stream.flush())
        .map_err(|error| SessionClientError::Transport(error.to_string()))
}

fn read_envelope(
    reader: &mut BufReader<UnixStream>,
    request_id: &str,
) -> Result<IpcResponse, SessionClientError> {
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|error| SessionClientError::Transport(error.to_string()))?;
    if line.trim().is_empty() {
        return Err(SessionClientError::Transport(
            "the daemon closed the host control stream".to_string(),
        ));
    }
    let envelope: ResponseEnvelope = serde_json::from_str(&line)
        .map_err(|error| SessionClientError::Protocol(error.to_string()))?;
    if envelope.request_id != request_id || envelope.protocol_version != PROTOCOL_VERSION {
        return Err(SessionClientError::Protocol(
            "the host control stream answered another request".to_string(),
        ));
    }
    Ok(envelope.result)
}

/// One run's capabilities, captured when the turn opened.
///
/// Cloned into the tool table, never refreshed afterwards. That is what makes a
/// delayed old tool harmless: it holds a closed turn and a socket, and nothing it
/// can do reaches the newer turn.
#[derive(Clone)]
pub struct SessionTurnClient {
    handle: RuntimeHandle,
    turn: SessionTurn,
    closed: Arc<AtomicBool>,
}

impl SessionTurnClient {
    pub fn new(handle: RuntimeHandle, turn: SessionTurn) -> Self {
        Self {
            handle,
            turn,
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn context(&self) -> &SessionTurn {
        &self.turn
    }

    /// The fixed handle for this turn: this socket, this root, this turn secret.
    ///
    /// The capability is the turn secret, never the binding secret -- a tool must
    /// not be able to open a host control stream.
    pub fn handle(&self) -> RuntimeHandle {
        RuntimeHandle {
            socket_path: self.handle.socket_path.clone(),
            workspace_root: self.handle.workspace_root.clone(),
            session_id: self.handle.session_id.clone(),
            task_id: self.handle.task_id.clone(),
            capability: self.turn.capability.expose().to_string(),
        }
    }

    pub fn socket_path(&self) -> &PathBuf {
        &self.handle.socket_path
    }

    /// Marks this turn unusable for new calls. Idempotent.
    pub fn close_locally(&self) {
        self.closed.store(true, Ordering::Release);
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Whether a new call may proceed.
    ///
    /// Purely local: the daemon re-checks the turn on every write, and this is the
    /// cheaper first gate so a closed turn is refused without a round trip.
    pub fn ensure_open(&self) -> Result<(), SessionClientError> {
        if self.is_closed() {
            return Err(SessionClientError::Rejected(SessionFailure::new(
                SessionFailureCode::StaleTurn,
                format!("turn {} was closed locally", self.turn.turn_id),
            )));
        }
        Ok(())
    }

    /// Sends one read-only request, even after this turn was closed.
    ///
    /// This is the **client/daemon** layer, and it is narrower than it looks: a
    /// closed turn may still *send* a read, because the daemon is the one that
    /// decides, and it decides from the secret rather than from "still open" --
    /// `is_issued_session_turn` only requires a secret this daemon minted, whose
    /// fence still names the live binding and this generation. That is what makes
    /// a conversation resumable instead of amnesiac: a run that ended can still
    /// read the results of the children it started, and a replaced driver's turn
    /// still fails because the new binding epoch invalidates every older secret.
    ///
    /// It does **not** mean the tool layer keeps working after a turn ends. The
    /// five delegation tools get their turn from a `TurnSlot`, and spec §3.2 is
    /// explicit: 回合结束时关闭（本地先封），之后任何调用只能得到 `StaleTurn`.
    /// So `acquire()` refuses once the slot is closed, and `send_read` is never
    /// reached -- this method's guarantee is about the client, not about what a
    /// finished turn's tools may still do.
    pub fn send_read(
        &self,
        build: impl Fn(&RuntimeHandle, &SessionTurn) -> IpcRequest,
    ) -> Result<IpcResponse, SessionClientError> {
        let handle = self.handle();
        let request = build(&handle, &self.turn);
        match send_request(&handle.socket_path, request) {
            Ok(response) => Ok(response),
            // A deadline is not a transport fault: the wait may simply outlive
            // the client's budget while the daemon is doing what it was asked.
            Err(error) if is_deadline(&error) => {
                Err(SessionClientError::Timeout(error.to_string()))
            }
            Err(error) => Err(SessionClientError::Transport(error.to_string())),
        }
    }

    /// Sends one business request as this turn.
    pub fn send(
        &self,
        build: impl Fn(&RuntimeHandle, &SessionTurn) -> IpcRequest,
    ) -> Result<IpcResponse, SessionClientError> {
        self.ensure_open()?;
        let handle = self.handle();
        let request = build(&handle, &self.turn);
        match send_request(&handle.socket_path, request) {
            Ok(response) => Ok(response),
            // A write whose deadline fired is ambiguous, not a connection
            // fault: the daemon may have applied it and only the reply went
            // missing. That is exactly the case this path must not retry.
            Err(error) if is_deadline(&error) => Err(SessionClientError::Timeout(
                "the request was NOT retried: it may already have been applied.".to_string(),
            )),
            Err(error) if is_liveness_error(&error) => Err(SessionClientError::Transport(
                "the runtime connection failed and the request was NOT retried: it may \
                 already have been applied."
                    .to_string(),
            )),
            Err(error) => Err(SessionClientError::Transport(error.to_string())),
        }
    }
}
