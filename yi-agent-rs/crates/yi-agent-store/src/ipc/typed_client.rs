//! A typed, synchronous client over the daemon's business socket.
//!
//! [`send_request`](super::send_request) and friends are deliberately raw: they
//! hand back whatever frame the daemon sent, which leaves every caller to match
//! the response variant, format a rejection, and (for the two-hop control
//! requests) resolve a `session_id` first. Forty-eight call sites grew five
//! copies of each. This module keeps the raw channel and adds one typed layer on
//! top, so a caller reads `client.pause_task(&id)` and gets `Result<(), IpcError>`.
//!
//! The client stays **synchronous**. Its callers include `supervisors` and
//! `subagent::attach`, which have no runtime to `await` on; an `async fn` here
//! would force a runtime into all of them. Async call sites move the blocking
//! call onto `spawn_blocking` at their own boundary instead.

use super::*;
use crate::deadline::Deadline;

/// A daemon rejection, split into its stable category and optional detail.
///
/// Distinguishing "no message" from "an empty message" is the point: an empty
/// string is not a message, and printing `"internal: "` reads as truncated
/// output rather than a bare category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteError {
    pub code: IpcErrorCode,
    pub message: Option<String>,
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self
            .message
            .as_deref()
            .filter(|message| !message.is_empty())
        {
            Some(message) => write!(f, "{}: {message}", self.code),
            None => write!(f, "{}", self.code),
        }
    }
}

/// The rejection carried by an error frame, or `None` for any other frame.
///
/// For callers that hold a raw [`IpcResponse`] (because they must relay the
/// frame, or their own contract is "a response or nothing") and only need to
/// describe the failure.
pub fn remote_error(response: &IpcResponse) -> Option<RemoteError> {
    match response {
        IpcResponse::Error { code, message } => Some(RemoteError {
            code: *code,
            message: message.clone(),
        }),
        _ => None,
    }
}

/// The daemon's health and settings-apply capability, as reported by `Status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonStatus {
    pub high_water_event_id: i64,
    /// `Some(version)` when the daemon applies settings to in-flight work.
    ///
    /// Optional because an older daemon omits the field, and "does not say" is
    /// a different answer from "says no": callers render it as "restart to pick
    /// up settings", which would be wrong advice for a daemon that does support it.
    pub live_apply_version: Option<u8>,
}

/// What a cancellation would destroy, as shown to the user before they confirm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelPreview {
    pub confirmation_token: String,
    pub task_ids: Vec<String>,
    /// Deliveries that are not merged yet, and would be lost by a confirm.
    ///
    /// Kept because the confirmation prompt tells the user *how much* they are
    /// about to throw away; a preview without it makes the warning a bare count.
    pub unmerged_deliveries: Vec<IpcCancelDelivery>,
    pub expires_in_secs: u64,
}

/// A task's delivery plus its produced diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcTaskDiff {
    pub task_id: String,
    pub delivery_json: String,
    /// The child's change as a unified diff. Absent for a task that never
    /// delivered, or whose worktree was already reclaimed.
    pub diff: Option<String>,
}

/// An attached application root: the handles needed to activate and detach it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedRoot {
    pub session_id: String,
    pub root_task_id: String,
    /// The capability that authorizes acting as this root.
    pub message_capability: String,
    /// Carried whole rather than reduced to a path: callers need the lease and
    /// branch identity too, and re-parsing a path back into a workspace is
    /// information the wire already gave us.
    pub workspace: WorkerWorkspace,
}

/// A typed client bound to one daemon socket.
#[derive(Debug, Clone)]
pub struct DaemonClient {
    socket: PathBuf,
}

impl DaemonClient {
    /// The client for a runtime directory's daemon.
    pub fn for_runtime(runtime_dir: &Path) -> Result<Self, IpcError> {
        Ok(Self::with_socket(socket_path_for(runtime_dir)?))
    }

    pub fn with_socket(socket: PathBuf) -> Self {
        Self { socket }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Send a request and return the daemon's frame verbatim.
    ///
    /// Raw on purpose: a caller that relays the frame (or whose own contract is
    /// "pass the answer through") needs to see `IpcResponse::Error` as a value,
    /// not as an error. The typed methods below convert it.
    pub fn send(&self, request: IpcRequest) -> Result<IpcResponse, IpcError> {
        send_request(&self.socket, request)
    }

    /// [`Self::send`] with an explicit reply deadline, for a caller that must
    /// not spend the request's own budget.
    pub fn send_bounded(
        &self,
        request: IpcRequest,
        budget: Duration,
    ) -> Result<IpcResponse, IpcError> {
        send_request_with_version_timeout(&self.socket, PROTOCOL_VERSION, request, budget)
    }

    /// Ask for `Status` inside a total budget that also covers the connect.
    ///
    /// Distinct from the typed methods below: `UnixStream::connect` has no
    /// timeout, so a liveness probe that used `send_request` could block outside
    /// the budget the caller believes it set. This goes through
    /// [`send_status_until`](super::send_status_until), which polls the remaining
    /// budget across connect, write and read.
    pub fn probe_status(&self, deadline: &Deadline) -> Result<DaemonStatus, IpcError> {
        let response = into_result(send_status_until(&self.socket, deadline)?)?;
        into_status(response)
    }

    /// Whether *anything* is answering on this socket, inside `deadline`.
    ///
    /// Deliberately weaker than [`Self::probe_status`]: any reply frame counts,
    /// including `Error` and `UnsupportedProtocol`. That is the contract callers
    /// had with the old `send_request(Status).is_ok()` probe, and the two
    /// questions are genuinely different:
    ///
    /// - "is a daemon there?" (this) -- a daemon wedged on a broken repository
    ///   still answers `Status` with `Error(internal)`, and it still owns the
    ///   socket. Calling that "not running" makes a caller spawn a rival daemon
    ///   or declare a live process already stopped.
    /// - "can this daemon serve me?" ([`Self::probe_status`]) -- here an `Error`
    ///   or a protocol mismatch is a real failure.
    ///
    /// Like `probe_status`, the budget covers connect, write and read, so a
    /// wedged daemon cannot hang the probe past `deadline`.
    pub fn answers(&self, deadline: &Deadline) -> bool {
        send_status_until(&self.socket, deadline).is_ok()
    }

    pub fn status(&self) -> Result<DaemonStatus, IpcError> {
        into_status(self.typed(IpcRequest::Status)?)
    }

    pub fn stop(&self) -> Result<(), IpcError> {
        expect_ack(
            self.typed(IpcRequest::Stop)?,
            |response| matches!(response, IpcResponse::Stopping),
            "stop",
        )
    }

    pub fn list_tasks(
        &self,
        session_id: Option<String>,
        active_only: bool,
        thread_id: Option<String>,
    ) -> Result<Vec<IpcTaskSummary>, IpcError> {
        match self.typed(IpcRequest::ListTaskSummaries {
            session_id,
            active_only,
            thread_id,
        })? {
            IpcResponse::TaskSummaries { tasks } => Ok(tasks),
            other => Err(unexpected(other, "task summaries")),
        }
    }

    pub fn inspect_task(&self, task_id: &str) -> Result<IpcTaskDetail, IpcError> {
        match self.typed(IpcRequest::InspectTask {
            task_id: task_id.to_owned(),
        })? {
            IpcResponse::TaskDetail(detail) => Ok(detail),
            other => Err(unexpected(other, "task detail")),
        }
    }

    /// The session a task belongs to, which the control requests also require.
    ///
    /// Public because a caller may need only the id — but prefer
    /// [`Self::pause_task`] and friends, which perform this hop themselves.
    pub fn task_session_id(&self, task_id: &str) -> Result<String, IpcError> {
        Ok(self.inspect_task(task_id)?.session_id)
    }

    pub fn pause_task(&self, task_id: &str) -> Result<(), IpcError> {
        self.control_task(
            task_id,
            |session_id| IpcRequest::PauseTask {
                session_id,
                task_id: task_id.to_owned(),
            },
            |response| matches!(response, IpcResponse::TaskPaused),
            "pause",
        )
    }

    pub fn resume_task(&self, task_id: &str) -> Result<(), IpcError> {
        self.control_task(
            task_id,
            |session_id| IpcRequest::ResumeTask {
                session_id,
                task_id: task_id.to_owned(),
            },
            |response| matches!(response, IpcResponse::TaskResumed),
            "resume",
        )
    }

    pub fn retry_task(&self, task_id: &str) -> Result<(), IpcError> {
        self.control_task(
            task_id,
            |session_id| IpcRequest::RetryTask {
                session_id,
                task_id: task_id.to_owned(),
            },
            |response| matches!(response, IpcResponse::TaskRetried),
            "retry",
        )
    }

    pub fn preview_cancel(
        &self,
        task_id: &str,
        recursive: bool,
    ) -> Result<CancelPreview, IpcError> {
        match self.typed(IpcRequest::PreviewCancel {
            task_id: task_id.to_owned(),
            recursive,
        })? {
            IpcResponse::CancelPreview {
                confirmation_token,
                task_ids,
                unmerged_deliveries,
                expires_in_secs,
                ..
            } => Ok(CancelPreview {
                confirmation_token,
                task_ids,
                unmerged_deliveries,
                expires_in_secs,
            }),
            other => Err(unexpected(other, "cancel preview")),
        }
    }

    pub fn confirm_cancel(
        &self,
        task_id: &str,
        recursive: bool,
        token: &str,
    ) -> Result<(), IpcError> {
        expect_ack(
            self.typed(IpcRequest::ConfirmCancel {
                task_id: task_id.to_owned(),
                recursive,
                confirmation_token: token.to_owned(),
            })?,
            |response| matches!(response, IpcResponse::TaskCancelled),
            "cancel confirmation",
        )
    }

    pub fn send_user_message(&self, task_id: &str, message: &str) -> Result<(), IpcError> {
        expect_ack(
            self.typed(IpcRequest::SendUserMessage {
                task_id: task_id.to_owned(),
                message: message.to_owned(),
            })?,
            |response| matches!(response, IpcResponse::MessageQueued),
            "user message",
        )
    }

    pub fn read_events(
        &self,
        task_id: &str,
        after: Option<i64>,
    ) -> Result<Vec<IpcEvent>, IpcError> {
        match self.typed(IpcRequest::ReadTaskEvents {
            task_id: task_id.to_owned(),
            after_event_id: after,
        })? {
            IpcResponse::TaskEvents { events } => Ok(events),
            other => Err(unexpected(other, "task events")),
        }
    }

    pub fn read_diff(&self, task_id: &str) -> Result<IpcTaskDiff, IpcError> {
        match self.typed(IpcRequest::ReadTaskDiff {
            task_id: task_id.to_owned(),
        })? {
            IpcResponse::TaskDiff {
                task_id,
                delivery_json,
                diff,
            } => Ok(IpcTaskDiff {
                task_id,
                delivery_json,
                diff,
            }),
            other => Err(unexpected(other, "task diff")),
        }
    }

    pub fn read_mailbox(&self, task_id: &str) -> Result<Vec<IpcMailboxMessage>, IpcError> {
        match self.typed(IpcRequest::ReadTaskMailbox {
            task_id: task_id.to_owned(),
        })? {
            IpcResponse::TaskMailbox { messages } => Ok(messages),
            other => Err(unexpected(other, "task mailbox")),
        }
    }

    /// Attach an application root, adopting an existing one for the same key.
    ///
    /// `root_key` is the idempotency key: a retry or a resumed conversation that
    /// passes the same key adopts the root instead of minting a second one.
    pub fn attach_root(
        &self,
        root_key: String,
        workspace: PathBuf,
        extra_workspaces: Vec<String>,
        run_id: Option<String>,
    ) -> Result<AttachedRoot, IpcError> {
        match self.typed(IpcRequest::AttachApplicationRoot {
            idempotency_key: root_key,
            workspace,
            extra_roots: extra_workspaces,
            client_run_id: run_id,
        })? {
            IpcResponse::ApplicationRootAttached {
                session_id,
                root_task_id,
                message_capability,
                workspace,
            } => Ok(AttachedRoot {
                session_id,
                root_task_id,
                message_capability,
                workspace,
            }),
            other => Err(unexpected(other, "application root attach")),
        }
    }

    pub fn activate_root(&self, root: &AttachedRoot, objective: &str) -> Result<(), IpcError> {
        expect_ack(
            self.typed(IpcRequest::ActivateApplicationRoot {
                session_id: root.session_id.clone(),
                root_task_id: root.root_task_id.clone(),
                capability: root.message_capability.clone(),
                objective: objective.to_owned(),
            })?,
            |response| matches!(response, IpcResponse::ApplicationRootActivated),
            "application root activation",
        )
    }

    pub fn detach_root(&self, root: &AttachedRoot) -> Result<(), IpcError> {
        expect_ack(
            self.typed(IpcRequest::DetachApplicationRoot {
                session_id: root.session_id.clone(),
                root_task_id: root.root_task_id.clone(),
                capability: root.message_capability.clone(),
            })?,
            |response| matches!(response, IpcResponse::ApplicationRootDetached),
            "application root detach",
        )
    }

    /// The daemon's event stream, starting after `after`.
    ///
    /// Scoped by `filters` rather than by task, which is what distinguishes this
    /// from [`Self::subscribe_trace`]: an empty filter follows every task.
    /// Returns the subscription by value: it owns its reader, so a caller can
    /// hold it alongside the client instead of borrowing the client mutably.
    pub fn subscribe_events(
        &self,
        after: i64,
        filters: SubscriptionFilters,
    ) -> Result<Subscription, IpcError> {
        subscribe_with_filters(&self.socket, after, filters)
    }

    /// One task's trace, subscribed live.
    ///
    /// `tasks` must not be empty: the daemon rejects an unscoped trace rather
    /// than guessing at "every task", so an empty slice is a caller bug the
    /// daemon reports instead of an idle stream.
    pub fn subscribe_trace(
        &self,
        after: i64,
        tasks: &[String],
        kinds: &[String],
    ) -> Result<TraceSubscription, IpcError> {
        subscribe_trace(&self.socket, after, tasks, kinds)
    }

    /// One task's retained trace, plus the cursor to resume from.
    pub fn read_trace(&self, task_id: &str) -> Result<TraceSnapshot, IpcError> {
        read_task_trace(&self.socket, task_id)
    }

    /// Send one request and turn a rejection into `Err`.
    fn typed(&self, request: IpcRequest) -> Result<IpcResponse, IpcError> {
        into_result(self.send(request)?)
    }

    /// Resolve the task's session, then send one control request.
    ///
    /// The wire protocol requires a `session_id` alongside a `task_id` even
    /// though every caller only holds the latter. That is a property of the
    /// protocol, not of the caller, so the resolution lives here once.
    fn control_task(
        &self,
        task_id: &str,
        build: impl FnOnce(String) -> IpcRequest,
        is_ack: impl FnOnce(&IpcResponse) -> bool,
        label: &str,
    ) -> Result<(), IpcError> {
        let session_id = self.task_session_id(task_id)?;
        expect_ack(self.typed(build(session_id))?, is_ack, label)
    }
}

/// Report a frame that is not the variant this request means.
///
/// Answering `Ok(default)` for a wrong variant is how a caller ends up acting
/// on an empty list it believes is the truth. `InvalidData` says "a peer
/// answered, but not with what this request means" — neither a dead transport
/// nor a business rejection.
fn unexpected(response: IpcResponse, label: &str) -> IpcError {
    IpcError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("daemon returned a non-{label} response: {response:?}"),
    ))
}

/// Consume the frame, requiring one of the acknowledgement variants.
fn expect_ack(
    response: IpcResponse,
    is_ack: impl FnOnce(&IpcResponse) -> bool,
    label: &str,
) -> Result<(), IpcError> {
    if is_ack(&response) {
        Ok(())
    } else {
        Err(unexpected(response, label))
    }
}

fn into_status(response: IpcResponse) -> Result<DaemonStatus, IpcError> {
    match response {
        IpcResponse::Status {
            high_water_event_id,
            live_apply_version,
        } => Ok(DaemonStatus {
            high_water_event_id,
            live_apply_version,
        }),
        other => Err(unexpected(other, "status")),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// The daemon's rejection has to survive the trip to the caller with both
    /// halves intact. Formatting it twice at each call site is what produced a
    /// `{code:?} {message:?}` dump in one place and `code: message` in another.
    #[test]
    fn remote_error_formats_with_and_without_message() {
        let with_message = remote_error(&IpcResponse::Error {
            code: IpcErrorCode::Validation,
            message: Some("bad input".into()),
        })
        .expect("an error frame is a remote error");
        assert_eq!(with_message.to_string(), "validation: bad input");

        let without_message = remote_error(&IpcResponse::Error {
            code: IpcErrorCode::NotFound,
            message: None,
        })
        .expect("an error frame is a remote error");
        assert_eq!(without_message.to_string(), "not_found");

        // An empty string is not a message. Printing "internal: " would leave a
        // dangling separator the user reads as truncated output.
        let empty_message = remote_error(&IpcResponse::Error {
            code: IpcErrorCode::Internal,
            message: Some(String::new()),
        })
        .expect("an error frame is a remote error");
        assert_eq!(empty_message.to_string(), "internal");

        assert!(
            remote_error(&IpcResponse::Stopping).is_none(),
            "only an error frame is a remote error"
        );
    }

    /// `IpcError::Remote` and `RemoteError` must print a rejection identically.
    ///
    /// They answer the same question from two starting points: one from a raw
    /// frame, one from a typed call. When `into_result` filled a missing message
    /// in with the code, the same `Error { code: NotFound, message: None }`
    /// printed `"not_found: not_found"` as an error and `"not_found"` as a
    /// `RemoteError` -- so migrating a call site silently changed user-visible
    /// output. Pinned here because it is invisible until someone reads a
    /// rejection that happens to carry no message, which the daemon does
    /// routinely.
    #[test]
    fn error_and_remote_error_render_a_rejection_identically() {
        for (message, expected) in [
            (None, "not_found"),
            (Some(String::new()), "not_found"),
            (
                Some("the task is gone".to_string()),
                "not_found: the task is gone",
            ),
        ] {
            let error = into_result(IpcResponse::Error {
                code: IpcErrorCode::NotFound,
                message: message.clone(),
            })
            .expect_err("an error frame must become Err");
            assert_eq!(error.to_string(), expected);

            let remote = remote_error(&IpcResponse::Error {
                code: IpcErrorCode::NotFound,
                message,
            })
            .expect("an error frame is a remote error");
            assert_eq!(
                error.to_string(),
                remote.to_string(),
                "the two renderers must not disagree about the same frame"
            );
        }
    }

    /// A typed method must not hand back a business rejection as `Ok(error
    /// frame)`: every caller would have to match it, which is exactly the
    /// duplication this client removes.
    #[test]
    fn typed_client_converts_ipc_error_response_to_err_remote() {
        let (fixture, server) = serve_one(IpcResponse::Error {
            code: IpcErrorCode::InvalidState,
            message: Some("the daemon is draining".into()),
        });

        let error = fixture
            .client
            .status()
            .expect_err("a rejection must become Err, not Ok(error frame)");

        assert!(
            matches!(
                error,
                IpcError::Remote {
                    code: IpcErrorCode::InvalidState,
                    ..
                }
            ),
            "expected IpcError::Remote, got {error:?}"
        );
        assert_eq!(
            error.to_string(),
            "invalid_state: the daemon is draining",
            "the remote Display must agree with RemoteError, not wrap it again"
        );
        server.join().unwrap();
    }

    /// `PauseTask` is a two-hop request on the wire: the protocol needs a
    /// `session_id` the caller only has a `task_id` for. Six hand-rolled copies
    /// of "inspect, then send" existed; this pins the one implementation.
    #[test]
    fn typed_client_pause_task_performs_inspect_then_pause() {
        let (fixture, server) = serve_many(vec![
            IpcResponse::TaskDetail(IpcTaskDetail {
                task_id: "t-1".into(),
                session_id: "s-1".into(),
                parent_task_id: None,
                depth: 0,
                state: "running".into(),
                delivery_json: "{}".into(),
                terminal_json: None,
            }),
            IpcResponse::TaskPaused,
        ]);

        fixture.client.pause_task("t-1").expect("pause succeeds");

        let seen = server.join().unwrap();
        assert_eq!(seen.len(), 2, "pause must be exactly two hops");
        assert!(
            matches!(&seen[0], IpcRequest::InspectTask { task_id } if task_id == "t-1"),
            "the first hop must resolve the session: {:?}",
            seen[0]
        );
        assert!(
            matches!(
                &seen[1],
                IpcRequest::PauseTask { session_id, task_id }
                    if session_id == "s-1" && task_id == "t-1"
            ),
            "the second hop must carry the resolved session: {:?}",
            seen[1]
        );
    }

    /// A daemon that answers a typed request with the wrong variant is a
    /// protocol fault, not a success. Silently ignoring it is how a caller ends
    /// up acting on an empty list it believes is the truth.
    #[test]
    fn typed_client_rejects_a_response_of_the_wrong_variant() {
        let (fixture, server) = serve_one(IpcResponse::Stopping);

        let error = fixture
            .client
            .list_tasks(None, true, None)
            .expect_err("a non-summary answer must not read as an empty list");

        assert!(
            matches!(&error, IpcError::Io(io) if io.kind() == std::io::ErrorKind::InvalidData),
            "expected an InvalidData io error, got {error:?}"
        );
        server.join().unwrap();
    }

    /// "Is a daemon there?" and "can it serve me?" are different questions.
    ///
    /// A daemon wedged on a broken repository still owns its socket and still
    /// answers `Status` -- with `Error(internal)`. `probe_status` must call that
    /// a failure, but `answers` must call it a live daemon: a caller that reads
    /// it as absent spawns a rival daemon or declares a running process already
    /// stopped. This pins both halves of that split.
    #[test]
    fn answers_counts_a_rejecting_frame_as_a_live_daemon_but_probe_status_does_not() {
        let (fixture, server) = serve_many(vec![
            IpcResponse::Error {
                code: IpcErrorCode::Internal,
                message: Some("the repository is unreadable".into()),
            },
            IpcResponse::Error {
                code: IpcErrorCode::Internal,
                message: Some("the repository is unreadable".into()),
            },
        ]);
        let deadline = Deadline::after(Duration::from_secs(5));

        assert!(
            fixture.client.answers(&deadline),
            "a daemon that answers with a rejection is still a daemon that is there"
        );
        assert!(
            fixture.client.probe_status(&deadline).is_err(),
            "a wedged daemon must not read as able to serve"
        );

        server.join().unwrap();
    }

    /// Accepts one connection, records the request, and answers with a frame
    /// carrying the *same* request id — the client rejects a mismatched
    /// envelope identity before the method ever sees the body.
    fn serve_one(response: IpcResponse) -> (Fixture, std::thread::JoinHandle<Vec<IpcRequest>>) {
        serve_many(vec![response])
    }

    /// A client, the server thread, and the directory holding the socket.
    ///
    /// The directory is part of the fixture on purpose: dropping it unlinks the
    /// socket, and a client that then failed to connect would look like a
    /// protocol bug instead of a test that cleaned up too early.
    struct Fixture {
        client: DaemonClient,
        _dir: tempfile::TempDir,
    }

    fn serve_many(
        responses: Vec<IpcResponse>,
    ) -> (Fixture, std::thread::JoinHandle<Vec<IpcRequest>>) {
        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("runtime.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let expected = responses.len();
        let server = std::thread::spawn(move || {
            let mut seen = Vec::with_capacity(expected);
            for response in responses {
                let (mut stream, _addr) = listener.accept().unwrap();
                let mut line = Vec::new();
                {
                    let mut reader = BufReader::new(&stream);
                    reader.read_until(b'\n', &mut line).unwrap();
                }
                let envelope: RequestEnvelope = serde_json::from_slice(&line).unwrap();
                seen.push(envelope.command);
                let reply = ResponseEnvelope {
                    protocol_version: PROTOCOL_VERSION,
                    request_id: envelope.request_id,
                    event_id: None,
                    event: None,
                    result: response,
                };
                let mut frame = serde_json::to_vec(&reply).unwrap();
                frame.push(b'\n');
                stream.write_all(&frame).unwrap();
            }
            seen
        });
        (
            Fixture {
                client: DaemonClient::with_socket(socket),
                _dir: dir,
            },
            server,
        )
    }
}
