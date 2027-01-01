use super::*;

#[derive(Debug, Error)]
pub enum IpcError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Repository(#[from] crate::repository::RepositoryError),
    #[error(transparent)]
    Runtime(#[from] RuntimeCoordinatorError),
    #[error("a daemon is already running for {path}")]
    AlreadyRunning { path: PathBuf },
    /// The database was written by a build this one does not understand. A
    /// user-visible state, not an internal fault: the fix is to upgrade (or stop)
    /// the other build, and the daemon must not write to it in the meantime.
    #[error("incompatible database schema: {0}")]
    SchemaIncompatible(String),
    #[error("IPC frame exceeds {MAX_FRAME_BYTES} bytes")]
    FrameTooLarge,
    #[error("IPC response frame is truncated after {received} bytes (the peer closed mid-frame)")]
    TruncatedFrame { received: usize },
    #[error("timed out writing response frame after {written} of {total} bytes")]
    FrameWriteTimeout { written: usize, total: usize },
    #[error("daemon listener thread panicked during shutdown")]
    ListenerPanicked,
    #[error("socket path {path} exceeds this platform's {limit}-byte sun_path limit")]
    SocketPathTooLong { path: String, limit: usize },
    /// No environment source can name the instance home, so the socket directory
    /// cannot be derived. Reported rather than falling back to a temp directory: a
    /// socket nobody else can find is worse than a clear error.
    #[error(
        "cannot derive the instance home: none of YI_AGENT_INSTANCE_HOME, \
         YI_AGENT_HOME or HOME is set"
    )]
    InstanceHomeUnavailable,
    /// The daemon answered with an error frame. The code is its stable
    /// category and the message is whatever it chose to disclose; both are
    /// already sanitized at the wire boundary.
    ///
    /// `message` stays optional rather than being filled in with the code:
    /// [`RemoteError`](super::RemoteError) prints a bare `"not_found"` for a
    /// message-less frame, and substituting the code here would render
    /// `"not_found: not_found"`. Both types now print one shape, so a caller
    /// that switches from the response to the error cannot change what the
    /// user reads.
    #[error("{code}{}", message_suffix(message))]
    Remote {
        code: IpcErrorCode,
        message: Option<String>,
    },
}

/// The `": message"` half of a remote rejection, or nothing when there is no
/// message to show.
///
/// An empty string is treated as absent: printing `"internal: "` leaves a
/// dangling separator the user reads as truncated output.
fn message_suffix(message: &Option<String>) -> String {
    match message.as_deref().filter(|message| !message.is_empty()) {
        Some(message) => format!(": {message}"),
        None => String::new(),
    }
}

impl IpcError {
    /// Whether this failure means the daemon's socket is gone: absent, refused,
    /// or closed under us.
    ///
    /// Deliberately narrower than "something went wrong". Timeouts are excluded
    /// because they prove the peer *accepted* the connection and stayed quiet —
    /// a busy daemon, not a dead one — and answering "dead" there is what made
    /// a slow query tear down a runtime that was still working. A truncated
    /// frame is excluded for the same reason: bytes did come back.
    ///
    /// Call sites that also treat a timeout as fatal keep that extra condition
    /// next to themselves (`binding::is_liveness_error`), so the divergence is
    /// named at one place instead of hidden inside a shared helper.
    pub fn is_transport_gone(&self) -> bool {
        match self {
            IpcError::Io(error) => matches!(
                error.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::NotConnected
                    | std::io::ErrorKind::UnexpectedEof
            ),
            _ => false,
        }
    }
}

pub(crate) fn request_id_from_frame(frame: &[u8]) -> String {
    request_id_from_json(frame).unwrap_or_else(|| MISSING_REQUEST_ID.into())
}

pub(crate) fn request_id_from_json(frame: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(frame)
        .ok()
        .and_then(|value| value.get("request_id")?.as_str().map(str::to_owned))
}

pub(crate) fn request_id_from_prefix(prefix: &[u8]) -> String {
    request_id_from_json(prefix)
        .or_else(|| json_string_field(prefix, b"\"request_id\""))
        .unwrap_or_else(|| MISSING_REQUEST_ID.into())
}

pub(crate) fn json_string_field(frame: &[u8], key: &[u8]) -> Option<String> {
    for key_start in frame
        .windows(key.len())
        .enumerate()
        .filter_map(|(index, bytes)| (bytes == key).then_some(index))
    {
        let mut value_start = key_start + key.len();
        while frame.get(value_start).is_some_and(u8::is_ascii_whitespace) {
            value_start += 1;
        }
        if frame.get(value_start) != Some(&b':') {
            continue;
        }
        value_start += 1;
        while frame.get(value_start).is_some_and(u8::is_ascii_whitespace) {
            value_start += 1;
        }
        if frame.get(value_start) != Some(&b'\"') {
            continue;
        }
        let mut escaped = false;
        for value_end in value_start + 1..frame.len() {
            match frame[value_end] {
                b'\\' if !escaped => escaped = true,
                b'\"' if !escaped => {
                    if let Ok(value) = serde_json::from_slice(&frame[value_start..=value_end]) {
                        return Some(value);
                    }
                    break;
                }
                _ => escaped = false,
            }
        }
    }
    None
}

pub(crate) fn error_response(error: &IpcError) -> IpcResponse {
    IpcResponse::Error {
        code: ipc_error_code(error),
        message: ipc_error_message(error),
    }
}

/// Records why a request failed.
///
/// `error_response` deliberately strips the cause so the wire contract never
/// leaks database, environment, or implementation detail, and most variants map
/// to a bare `internal`. Without this the daemon is silently wrong: a wedged
/// runtime that answers every request with `internal` leaves no trace, and the
/// client can only report the opaque code. The full error goes here; the client
/// still gets the stable code.
///
/// Severity follows the kind of answer, not the fact that it was a failure. A
/// refusal (`authority_denied`) is this daemon's own verdict: it is correct, it
/// is expected, and the client is supposed to act on it. Logging those at ERROR
/// made a legitimate bounded retry unreadable -- one client polling every 50ms
/// through a 30s bring-up budget wrote 556 ERROR lines about the same refusal
/// into a single trace file, and the same shape accounted for essentially every
/// ERROR line of that day. Everything else still is a defect and stays at ERROR.
pub(crate) fn log_request_failure(request_id: &str, error: &IpcError) {
    if ipc_error_code(error) == IpcErrorCode::AuthorityDenied {
        // Still names the request and keeps the whole cause: the downgrade is
        // about severity, never about losing what happened.
        tracing::warn!(
            request_id,
            error = %error,
            "request refused; the client acts on the stable error code"
        );
        return;
    }
    tracing::error!(
        request_id,
        error = %error,
        "request failed; the client sees only the stable error code"
    );
}

pub(crate) fn ipc_error_message(error: &IpcError) -> Option<String> {
    match error {
        IpcError::Runtime(RuntimeCoordinatorError::Supervisor(message)) => Some(message.clone()),
        IpcError::Runtime(RuntimeCoordinatorError::Spawn(
            yi_agent_core::subagent::supervisor::SpawnError::DirectChildLimitReached { limit },
        )) => Some(format!("an agent may have at most {limit} direct children")),
        // The error's own Display already names the settled state, which is what
        // tells the model whether retrying could ever help.
        IpcError::Runtime(error @ RuntimeCoordinatorError::ParentSettled { .. }) => {
            Some(error.to_string())
        }
        // The supervisor returns the same verdict as its own `SpawnError`, and the
        // store pre-check can be skipped by a stale in-memory role. Without this arm
        // the client gets `invalid_state` with no reason at all, which is exactly the
        // unhelpful shape that hides which state blocked the spawn.
        IpcError::Runtime(RuntimeCoordinatorError::Spawn(
            yi_agent_core::subagent::supervisor::SpawnError::ParentSettled { state },
        )) => Some(format!(
            "a settled parent task (state: {state}) cannot spawn descendants"
        )),
        // A leaf is depth 2 by design: the tree is root -> child -> leaf, and a
        // third level is refused. Without this arm the leaf's `spawn_agent` came
        // back as a bare `invalid_state`, so the model could not tell a policy
        // limit from a transient failure and retried a spawn that can never
        // succeed. The reason states the limit *and* what is left to do, because
        // the caller is a model that must decide its next step from this text.
        IpcError::Runtime(RuntimeCoordinatorError::Spawn(
            yi_agent_core::subagent::supervisor::SpawnError::MaximumDepthReached,
        )) => Some(
            "a leaf task cannot spawn descendants: the task tree is limited to two levels \
             (root -> child -> leaf), so this task must do the work itself"
                .into(),
        ),
        // A fork rejection is the caller's mistake (unknown, incomplete, or
        // mismatched token), so the reason is safe to hand back verbatim rather
        // than leaving the client with only a bare code.
        IpcError::Runtime(RuntimeCoordinatorError::ForkUpload(reason)) => Some(reason.clone()),
        IpcError::Runtime(RuntimeCoordinatorError::ForkTooLarge { total, max }) => Some(format!(
            "fork payload of {total} bytes exceeds the {max}-byte limit"
        )),
        // Carries a stable prefix plus the reason and the path, so the tool layer
        // can rebuild a structured rejection the model can act on.
        IpcError::Runtime(error @ RuntimeCoordinatorError::CodingRequiresGit { .. }) => {
            Some(error.to_string())
        }
        // The model must see the conflicting task id, canonical path, and the
        // concrete remedy, or it will simply retry the same shared worktree.
        IpcError::Runtime(error @ RuntimeCoordinatorError::CodingWorkdirInUse { .. }) => {
            Some(error.to_string())
        }
        // The dirty summary has to travel with the refusal: the parent cannot
        // clean (or avoid) paths it was never told about.
        IpcError::Runtime(error @ RuntimeCoordinatorError::CodingWorkdirDirty { .. }) => {
            Some(error.to_string())
        }
        // A draining generation refuses *everything*, and the refusal is only
        // actionable if the client is told so. Observed in the field as a bare
        // `invalid_state` with no message, which the app-server could only wrap in
        // "retry opening the conversation" -- advice that cannot work, because this
        // daemon never reopens admission. The client has to wait for the next
        // generation instead, and this sentence is what says that.
        IpcError::Runtime(error @ RuntimeCoordinatorError::Draining) => Some(error.to_string()),
        _ => None,
    }
}

pub(crate) fn ipc_error_code(error: &IpcError) -> IpcErrorCode {
    match error {
        IpcError::Repository(error) => repository_error_code(error),
        IpcError::Runtime(RuntimeCoordinatorError::SessionNotFound(_)) => IpcErrorCode::NotFound,
        IpcError::Runtime(RuntimeCoordinatorError::Repository(error)) => {
            repository_error_code(error)
        }
        IpcError::Runtime(RuntimeCoordinatorError::Spawn(
            yi_agent_core::subagent::supervisor::SpawnError::ParentNotFound,
        )) => IpcErrorCode::NotFound,
        IpcError::Runtime(RuntimeCoordinatorError::Supervisor(_))
        | IpcError::Runtime(RuntimeCoordinatorError::Spawn(_))
        | IpcError::Runtime(RuntimeCoordinatorError::ParentSettled { .. }) => {
            IpcErrorCode::InvalidState
        }
        IpcError::Runtime(RuntimeCoordinatorError::ResidentCapacityExhausted) => {
            IpcErrorCode::RateLimited
        }
        // Unknown settings are not a daemon fault and not the caller's mistake:
        // the daemon refused an admission because it could not read the
        // configuration it must obey. Reporting Internal would send operators
        // hunting for a crash that is not there, and Validation would blame a
        // caller whose request was fine.
        IpcError::Runtime(RuntimeCoordinatorError::LiveSettings { .. }) => {
            IpcErrorCode::InvalidState
        }
        IpcError::Runtime(RuntimeCoordinatorError::Draining) => IpcErrorCode::InvalidState,
        IpcError::Runtime(RuntimeCoordinatorError::AuthorityDenied(_)) => {
            IpcErrorCode::AuthorityDenied
        }
        // A bad fork token or an oversized payload is the caller's error, not a
        // daemon fault: surface it as validation so the client can react.
        IpcError::Runtime(RuntimeCoordinatorError::CodingRequiresGit { .. })
        | IpcError::Runtime(RuntimeCoordinatorError::CodingWorkdirInUse { .. })
        | IpcError::Runtime(RuntimeCoordinatorError::CodingWorkdirDirty { .. })
        | IpcError::Runtime(RuntimeCoordinatorError::ForkTooLarge { .. })
        | IpcError::Runtime(RuntimeCoordinatorError::ForkUpload(_)) => IpcErrorCode::Validation,
        IpcError::Io(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
            IpcErrorCode::Validation
        }
        // Transport-layer failures stay Validation: a truncated or timed-out
        // response is not a daemon fault, and reporting it as Internal sends
        // operators hunting for a crashed daemon that is running fine.
        IpcError::Json(_)
        | IpcError::FrameTooLarge
        | IpcError::TruncatedFrame { .. }
        | IpcError::FrameWriteTimeout { .. } => IpcErrorCode::Validation,
        IpcError::SchemaIncompatible(_) => IpcErrorCode::InvalidState,
        IpcError::Remote { code, .. } => *code,
        _ => IpcErrorCode::Internal,
    }
}

pub(crate) fn repository_error_code(error: &crate::repository::RepositoryError) -> IpcErrorCode {
    match error {
        crate::repository::RepositoryError::TaskNotFound { .. }
        | crate::repository::RepositoryError::MailboxMessageNotFound { .. }
        | crate::repository::RepositoryError::PermissionRequestNotFound { .. } => {
            IpcErrorCode::NotFound
        }
        crate::repository::RepositoryError::PermissionRequestNotPending { .. } => {
            IpcErrorCode::InvalidState
        }
        crate::repository::RepositoryError::DeliveryRequiresParent { .. }
        | crate::repository::RepositoryError::TaskNotReadyForDelivery { .. } => {
            IpcErrorCode::InvalidState
        }
        // A schema outside this build's range is a configuration/version problem
        // the caller must report, not an internal defect: mapping it to `Internal`
        // would send it down the "daemon is broken, restart it" path.
        crate::repository::RepositoryError::SchemaIncompatible { .. } => IpcErrorCode::InvalidState,
        crate::repository::RepositoryError::Sql(_)
        | crate::repository::RepositoryError::Json(_)
        | crate::repository::RepositoryError::InvalidWorkerRecoveryContext { .. }
        | crate::repository::RepositoryError::InvalidAdmissionCursor { .. }
        | crate::repository::RepositoryError::InvalidWatchdogSnapshot { .. }
        | crate::repository::RepositoryError::InvalidTaskFact { .. }
        | crate::repository::RepositoryError::UnknownEventKind { .. } => IpcErrorCode::Internal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A draining generation is the one refusal whose cause is *actionable*: the
    /// client must know to wait for the next daemon generation (or reopen the
    /// conversation) rather than to retry into the same closed door.
    ///
    /// Filed because this exact shape reached a user as a bare
    /// `Error { code: InvalidState, message: None }`, which app-server then wrapped
    /// in "prepare this project and retry" -- advice that can never work while the
    /// old daemon is still draining.
    #[test]
    fn draining_names_its_cause_on_the_wire() {
        let message = ipc_error_message(&IpcError::Runtime(RuntimeCoordinatorError::Draining));
        assert_eq!(
            message.as_deref(),
            Some("runtime is draining and rejects new admissions"),
            "a draining refusal must explain itself; an opaque invalid_state sends the \
             caller into a retry loop against a daemon that will never admit it"
        );
    }

    /// A leaf agent asking for a child is a policy answer, not a daemon fault:
    /// the tree is only two levels deep on purpose. Without a message the model
    /// sees a bare `invalid_state` and keeps retrying a spawn that can never
    /// succeed, instead of telling the user what it is.
    ///
    /// The message must also say what is left to do. "Refused" alone still leaves
    /// the model guessing, and the leaf has exactly one alternative: do the work
    /// itself. That is the part a model acts on, so it is pinned here.
    #[test]
    fn a_leaf_spawn_names_the_depth_limit_on_the_wire() {
        let error = IpcError::Runtime(RuntimeCoordinatorError::Spawn(
            yi_agent_core::subagent::supervisor::SpawnError::MaximumDepthReached,
        ));
        let message = ipc_error_message(&error)
            .expect("a depth refusal must not reach the model as a bare invalid_state");
        assert!(
            message.contains("leaf"),
            "the message has to say the caller is a leaf, got {message:?}"
        );
        assert!(
            message.contains("descendant"),
            "the message has to say what was refused, got {message:?}"
        );
        assert!(
            message.contains("two levels"),
            "the message has to name the depth limit, not just the refusal, got {message:?}"
        );
        assert!(
            message.contains("itself"),
            "the message has to say what the leaf can do instead, got {message:?}"
        );
        assert_eq!(
            ipc_error_code(&error),
            IpcErrorCode::InvalidState,
            "a depth refusal is an invalid-state answer, not internal: {message}"
        );
    }

    /// One predicate for "the socket is gone", so the three copies of it stop
    /// drifting. Each of them had a different opinion about timeouts, which is
    /// why the extras stay at their own call sites and only this core moves.
    ///
    /// `TimedOut` / `WouldBlock` are deliberately absent: they prove the peer
    /// *accepted* the connection and is merely busy, and treating that as death
    /// made a slow daemon look like a missing one. `TruncatedFrame` is absent
    /// for the same reason — bytes did come back.
    #[test]
    fn ipc_error_is_transport_gone_matches_all_dead_io_kinds() {
        use std::io::ErrorKind;
        for kind in [
            ErrorKind::NotFound,
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionReset,
            ErrorKind::BrokenPipe,
            ErrorKind::UnexpectedEof,
            ErrorKind::ConnectionAborted,
            ErrorKind::NotConnected,
        ] {
            let error = IpcError::Io(std::io::Error::from(kind));
            assert!(error.is_transport_gone(), "{kind:?} means nobody is there");
        }

        for kind in [ErrorKind::TimedOut, ErrorKind::WouldBlock] {
            let error = IpcError::Io(std::io::Error::from(kind));
            assert!(
                !error.is_transport_gone(),
                "{kind:?} means the peer accepted and then went quiet: it is busy, not gone"
            );
        }

        assert!(
            !IpcError::TruncatedFrame { received: 3 }.is_transport_gone(),
            "a truncated frame means bytes came back, so a peer is there"
        );
        assert!(
            !IpcError::Remote {
                code: IpcErrorCode::NotFound,
                message: Some("the task is gone".into()),
            }
            .is_transport_gone(),
            "a business rejection is an answer, not a dead transport"
        );
    }

    /// The stripping rule still holds for everything else: a schema refusal carries
    /// a path and a version range that must not travel to the client.
    #[test]
    fn coding_workdir_in_use_maps_to_validation_with_actionable_message() {
        let task = yi_agent_core::subagent::task::TaskId::new();
        let error = IpcError::Runtime(RuntimeCoordinatorError::CodingWorkdirInUse {
            workdir: PathBuf::from("/tmp/shared-wt"),
            occupying_task: task.clone(),
        });
        assert_eq!(ipc_error_code(&error), IpcErrorCode::Validation);
        let message = ipc_error_message(&error)
            .expect("CodingWorkdirInUse must include a message on the wire");
        assert!(message.contains(&task.to_string()), "{message}");
        assert!(message.contains("/tmp/shared-wt"), "{message}");
        assert!(message.contains("git worktree add"), "{message}");
    }

    /// The refusal is the caller's to act on, and only if it arrives intact:
    /// the dirty paths are the whole remedy, so the wire message must carry
    /// them, not a stripped placeholder.
    #[test]
    fn coding_workdir_dirty_maps_to_validation_with_the_dirty_summary() {
        let error = IpcError::Runtime(RuntimeCoordinatorError::CodingWorkdirDirty {
            workdir: PathBuf::from("/tmp/shared-wt"),
            dirty_summary: "?? a.txt\n?? b.txt".into(),
        });
        assert_eq!(ipc_error_code(&error), IpcErrorCode::Validation);
        let message = ipc_error_message(&error)
            .expect("CodingWorkdirDirty must include a message on the wire");
        assert!(message.contains("/tmp/shared-wt"), "{message}");
        assert!(message.contains("?? a.txt"), "{message}");
        assert!(message.contains("?? b.txt"), "{message}");
        assert!(
            message.contains("Commit, stash, or clean the worktree"),
            "{message}"
        );
    }

    /// The stripping rule still holds for everything else: a schema refusal carries
    /// a path and a version range that must not travel to the client.
    #[test]
    fn a_schema_refusal_still_does_not_leak_its_detail() {
        assert_eq!(
            ipc_error_message(&IpcError::SchemaIncompatible(
                "database at /Users/someone/.yi-agent/runtime.sqlite is version 99".into()
            )),
            None,
            "disclosing the database path and version was never the intent"
        );
    }
}
