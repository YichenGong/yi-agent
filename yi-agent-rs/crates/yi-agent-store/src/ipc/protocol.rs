use super::*;

/// Bumped whenever the request/response wire shape changes. Adding a variant is
/// not enough on its own: `IpcRequest` is `deny_unknown_fields`, so an older
/// daemon would reject a newer request outright. Bumping makes the mismatch
/// explicit rather than a bare parse failure.
///
/// v4 removes the session-turn fencing contract: the fencing requests and
/// responses are gone. A v3 client that still sends one of them, or names a
/// field this version no longer has, is rejected as an unknown command/field
/// anyway; the explicit bump makes that refusal a stated version mismatch
/// rather than a bare parse failure.
pub const PROTOCOL_VERSION: u32 = 4;

/// The live-apply capability this daemon speaks, advertised on `Status`.
///
/// Absent (or not `1`) means "old daemon": it still answers every pre-existing
/// command, but it does not re-read settings for work already in flight, so a
/// save only reaches new work. Callers degrade to that promise instead of
/// assuming a hot reload they will not get.
///
/// Deliberately **not** a `PROTOCOL_VERSION` bump. The field is additive and the
/// response type has no `deny_unknown_fields`, so old clients parse new frames
/// unchanged and new clients read old frames as `None` -- both directions are
/// covered by tests. Bumping the wire version would instead make every older
/// binary reject the daemon outright, which is not what "you may still use me,
/// just without live apply" means.
pub const LIVE_APPLY_VERSION: u8 = 1;

pub(crate) const MAX_FRAME_BYTES: usize = 1024 * 1024;

pub(crate) const MAX_PENDING_EVENT_FRAMES: usize = 1024;

pub(crate) const MISSING_REQUEST_ID: &str = "";

pub(crate) static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(rename = "command")]
    pub command: IpcRequest,
}

/// One versioned response frame. Subscription event frames additionally carry
/// their durable event ID while retaining the subscription request correlation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<IpcEventPayload>,
    pub result: IpcResponse,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
#[serde(deny_unknown_fields)]
pub enum IpcRequest {
    Status,
    Stop,
    CreateSession,
    AttachApplicationRoot {
        idempotency_key: String,
        workspace: PathBuf,
        /// The root session's linked roots (canonical absolute paths). An older
        /// client omits the field, which reads as "no linked roots".
        ///
        /// Additive and `#[serde(default)]`: a new daemon reads an old client's request
        /// as "no linked roots", unchanged. The reverse is not compatible: an old daemon
        /// rejects it as a bare parse error (`Validation`, no message), since
        /// `deny_unknown_fields` covers this internally-tagged variant (ipc.rs:178). A bump
        /// would not fix that (the command is parsed before `protocol_version`, 1492-1493)
        /// and would only force the unrelated plugin crate to bump; no bump, per `fork_token`.
        #[serde(default)]
        extra_roots: Vec<String>,
        /// The App run an attach speaks for, when the caller has one.
        ///
        /// Retained for wire compatibility and accepted by the daemon; the store no
        /// longer attributes an attach by a client run id, because there is no
        /// guardian to vouch for one.
        ///
        /// Additive and `#[serde(default)]` like `extra_roots`: an old client
        /// reads as "no client", and a managed daemon then keeps refusing the
        /// way it always did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_run_id: Option<String>,
    },
    ActivateApplicationRoot {
        session_id: String,
        root_task_id: String,
        capability: String,
        objective: String,
    },
    DetachApplicationRoot {
        session_id: String,
        root_task_id: String,
        capability: String,
    },
    CreateSchedule {
        cron: String,
        objective: String,
    },
    SpawnChild {
        session_id: String,
        parent_task_id: String,
        objective: String,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        workdir: Option<String>,
        #[serde(default)]
        sandbox: Option<String>,
        /// A completed fork upload to seed the child with. Additive and
        /// optional: an older client omits it, which reads as `None` and
        /// spawns exactly as before.
        #[serde(default)]
        fork_token: Option<String>,
        /// The subagent specialization used to route this child to a model.
        /// Additive and optional: an older client omits it, which reads as the
        /// generic subagent and spawns exactly as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_role: Option<yi_agent_core::subagent::SubagentRole>,
    },
    SpawnApplicationChild {
        session_id: String,
        parent_task_id: String,
        capability: String,
        objective: String,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        workdir: Option<String>,
        /// The conversation this child belongs to. Additive and optional: an
        /// older client that omits it deserializes to `None` and the daemon
        /// inherits the parent's marker, or leaves the child unbound.
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        sandbox: Option<String>,
        /// A completed fork upload to seed the child with. Additive and
        /// optional, like `thread_id`: omitting it spawns an unforked child.
        #[serde(default)]
        fork_token: Option<String>,
        /// The subagent specialization used to route this child to a model.
        /// Additive and optional: an older client omits it, which reads as the
        /// generic subagent and spawns exactly as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_role: Option<yi_agent_core::subagent::SubagentRole>,
    },
    /// Opens a fork-payload upload for an authorized application root. The
    /// caller then pushes the payload as base64 chunks and names the token on a
    /// spawn request. Kept separate from the spawn so a payload larger than one
    /// frame still fits the 1 MiB frame cap: each chunk travels on its own.
    BeginForkUpload {
        session_id: String,
        caller_task_id: String,
        capability: String,
        total_bytes: u64,
    },
    /// Appends one base64 chunk to an open upload. `seq` is strict, so a gap,
    /// a replay, or a chunk past the declared length is rejected rather than
    /// silently corrupting the payload.
    AppendForkChunk {
        fork_token: String,
        seq: u64,
        data: String,
    },
    /// Drops an open upload. The token is invalid afterwards.
    AbortForkUpload {
        fork_token: String,
    },
    /// Cancels every live child a conversation owns.
    ///
    /// A conversation shares one attached root with its directory siblings, so
    /// routing a deletion through the root would cancel work belonging to the
    /// other conversations. The conversation marker is the only thing that
    /// separates their children, so this request takes the marker, not a task
    /// id, and the daemon resolves the set itself. Confirmation is the caller's
    /// own decision to delete: no preview token is required, unlike
    /// `PreviewCancel`/`ConfirmCancel`.
    CancelThreadTasks {
        session_id: String,
        thread_id: String,
        /// Whether the caller has already accepted that live children die with
        /// the conversation. `false` makes the daemon refuse without cancelling
        /// anything when children are still running, so the caller can ask the
        /// user first. The check and the cancellation run in one handler, so no
        /// child can appear between "may I?" and "go ahead".
        #[serde(default)]
        force: bool,
    },
    PreviewCancel {
        task_id: String,
        recursive: bool,
    },
    ConfirmCancel {
        task_id: String,
        recursive: bool,
        confirmation_token: String,
    },
    RetryTask {
        session_id: String,
        task_id: String,
    },
    PauseTask {
        session_id: String,
        task_id: String,
    },
    ResumeTask {
        session_id: String,
        task_id: String,
    },
    SendMessage {
        session_id: String,
        sender_task_id: String,
        worker_capability: String,
        recipient_task_id: String,
        message: String,
    },
    SendApplicationMessage {
        session_id: String,
        sender_task_id: String,
        capability: String,
        recipient_task_id: String,
        message: String,
    },
    SendUserMessage {
        task_id: String,
        message: String,
    },
    WaitAgent {
        session_id: String,
        caller_task_id: String,
        capability: String,
        mode: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    InspectTask {
        task_id: String,
    },
    /// A parent reading one of its own descendants. Authorized by the
    /// application-root capability or the caller's own worker capability.
    InspectChild {
        session_id: String,
        caller_task_id: String,
        capability: String,
        task_id: String,
    },
    /// A parent cancelling one of its own descendants.
    CancelChild {
        session_id: String,
        caller_task_id: String,
        capability: String,
        task_id: String,
        #[serde(default)]
        recursive: bool,
    },
    ListTaskSummaries {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default)]
        active_only: bool,
        /// Optional conversation scope: when present, only tasks tagged with
        /// this `thread_id` are returned. Keeping the filter on the daemon side
        /// stops a single thread's view from growing with every historical
        /// conversation in the same project (which otherwise blows past the
        /// IPC frame cap). Omitted on older clients, which still see all tasks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
    ReadTaskEvents {
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_event_id: Option<i64>,
    },
    ReadTaskMailbox {
        task_id: String,
    },
    ReadTaskDiff {
        task_id: String,
    },
    ReadTaskTrace {
        task_id: String,
    },
    /// Follows one or more tasks' traces live.
    ///
    /// `task_ids` is REQUIRED to hold at least one valid task id. The store
    /// reads a trace per task and has no "every task" cursor, so an empty or
    /// wholly invalid list is rejected with a validation error rather than
    /// silently answering like an idle stream.
    ///
    /// `kinds` filters on the RAW trace kind the writer stored (e.g.
    /// `assistant_text`, `tool_call`), not on a derived runtime event name, so a
    /// value that is not a trace kind matches nothing. Empty means every kind.
    SubscribeTrace {
        task_ids: Vec<String>,
        #[serde(default)]
        after_id: Option<i64>,
        #[serde(default)]
        kinds: Vec<String>,
    },
    SubscribeEvents {
        after_event_id: i64,
        #[serde(default)]
        filters: SubscriptionFilters,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionFilters {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
}

impl SubscriptionFilters {
    pub(crate) fn matches(&self, event: &IpcEvent) -> bool {
        (self.task_ids.is_empty() || self.task_ids.contains(&event.task_id))
            && (self.kinds.is_empty() || self.kinds.contains(&event.kind))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum IpcResponse {
    Status {
        high_water_event_id: i64,
        /// `Some(1)` = this daemon applies settings to in-flight work.
        ///
        /// Omitted when unknown so an old client sees byte-identical frames.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        live_apply_version: Option<u8>,
    },
    Stopping,
    SessionCreated {
        session_id: String,
        root_task_id: String,
    },
    ApplicationRootAttached {
        session_id: String,
        root_task_id: String,
        message_capability: String,
        workspace: WorkerWorkspace,
    },
    ApplicationRootActivated,
    ApplicationRootDetached,
    ScheduleCreated {
        schedule_id: String,
    },
    TaskSpawned {
        task_id: String,
    },
    /// An upload is open and can accept chunks under `fork_token`.
    ForkUploadStarted {
        fork_token: String,
    },
    /// A chunk was accepted; `received` is the cumulative decoded byte count.
    ForkChunkAccepted {
        received: u64,
    },
    ForkUploadAborted,
    TaskCancelled,
    /// The children a conversation-scoped cancellation actually cancelled.
    ///
    /// An empty `task_ids` is a success, not an error: the conversation may
    /// have finished everything already, and the caller is deleting anyway.
    ThreadTasksCancelled {
        task_ids: Vec<String>,
    },
    /// The conversation still owns live children and the caller did not force.
    ///
    /// Nothing was cancelled: this is a "please confirm" answer, not a failure,
    /// so it is a result the caller can render rather than an error it must
    /// catch. Re-issue the same request with `force` to proceed.
    ThreadHasActiveChildren {
        count: usize,
    },
    CancelPreview {
        confirmation_token: String,
        task_ids: Vec<String>,
        worktree_leases: Vec<String>,
        active_leases: Vec<IpcCancelLease>,
        unmerged_deliveries: Vec<IpcCancelDelivery>,
        expires_in_secs: u64,
    },
    TaskRetried,
    TaskPaused,
    TaskResumed,
    MessageQueued,
    WaitCompleted {
        status: String,
        children: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reports: Vec<IpcCompletedChildReport>,
    },
    TaskDetail(IpcTaskDetail),
    TaskSummaries {
        tasks: Vec<IpcTaskSummary>,
    },
    TaskEvents {
        events: Vec<IpcEvent>,
    },
    TaskMailbox {
        messages: Vec<IpcMailboxMessage>,
    },
    TaskDiff {
        task_id: String,
        delivery_json: String,
        /// The child's real change as a unified diff, when it can be produced.
        /// Absent for a task that has not delivered, or whose worktree was
        /// already reclaimed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<String>,
    },
    /// A point-in-time snapshot of one task's retained trace.
    TaskTrace {
        task_id: String,
        high_water_id: i64,
        rows: Vec<IpcTraceRow>,
    },
    Subscription(SubscriptionSnapshot),
    Event(IpcEvent),
    /// The wire payload for one followed trace row.
    TraceEvent(IpcTraceRow),
    /// The first frame of a trace subscription: the rows already durable at
    /// subscribe time, plus the cursor to resume from.
    TraceSubscription(TraceSnapshot),
    ResyncRequired,
    UnsupportedProtocol {
        supported_min: u32,
        supported_max: u32,
    },
    Error {
        code: IpcErrorCode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcCancelLease {
    pub lease_id: String,
    pub task_id: String,
    pub resource_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcCancelDelivery {
    pub delivery_id: String,
    pub task_id: String,
    pub payload_json: String,
}

/// Stable public error categories for IPC consumers. Error responses never
/// serialize their underlying database, environment, or implementation detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcErrorCode {
    DaemonNotRunning,
    NotFound,
    InvalidState,
    AuthorityDenied,
    ConfirmationRequired,
    Conflict,
    Validation,
    RateLimited,
    Internal,
}

impl std::fmt::Display for IpcErrorCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = match self {
            Self::DaemonNotRunning => "daemon_not_running",
            Self::NotFound => "not_found",
            Self::InvalidState => "invalid_state",
            Self::AuthorityDenied => "authority_denied",
            Self::ConfirmationRequired => "confirmation_required",
            Self::Conflict => "conflict",
            Self::Validation => "validation",
            Self::RateLimited => "rate_limited",
            Self::Internal => "internal",
        };
        formatter.write_str(code)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionSnapshot {
    pub high_water_event_id: i64,
    pub tasks: Vec<IpcTask>,
    pub events: Vec<IpcEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcTask {
    pub task_id: String,
    pub state: String,
}

/// 一个 task 的累计用量（同一 task 的所有 attempt 求和）。
///
/// 只带展示要用的三项：input / output / cache read。cache write 不在用户口径内，
/// 故既不记账也不传输。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcTaskUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcTaskSummary {
    pub task_id: String,
    pub state: String,
    pub is_root: bool,
    /// The task's parent, absent for a root task.
    pub parent_task_id: Option<String>,
    /// The conversation this task belongs to, when it was tagged with one.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// 该 task 的累计用量。`serde(default)` 让不认识该字段的老客户端/老 daemon
    /// 双向兼容：老 daemon 不回时读出全零，而不是解析失败。
    #[serde(default)]
    pub usage: IpcTaskUsage,
    /// `execution` or `session_container`.
    ///
    /// A container is where a conversation delegates from, not an attempt at work.
    /// `serde(default)` keeps old peers readable: an absent role reads as an
    /// execution, which is what every row written before containers was.
    #[serde(default = "default_task_role")]
    pub role: String,
    /// `open` / `closed` for containers, `unknown` otherwise.
    ///
    /// Never derived from `state`: a container whose last attempt reads `stalled`
    /// is still open. `unknown` is returned as-is rather than filled from history.
    #[serde(default = "default_container_activity")]
    pub container_activity: String,
    /// A container's last attempt state, present only as history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub historical_execution_state: Option<String>,
    /// The delegation goal this task was created for.
    ///
    /// `serde(default)` keeps a peer that predates v20 readable; the field is
    /// omitted when absent so an old client sees no new key at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<String>,
    /// The subagent specialization used to route this task to a model.
    ///
    /// `serde(default)` keeps an old peer readable; omitted when absent so an
    /// old client sees no new key at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_role: Option<yi_agent_core::subagent::SubagentRole>,
    /// The model name the worker resolved for this task, when it has started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A one-line description of the newest trace row, for live tasks only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_step: Option<String>,
}

fn default_task_role() -> String {
    "execution".to_string()
}

fn default_container_activity() -> String {
    "unknown".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcTaskDetail {
    pub task_id: String,
    pub session_id: String,
    pub parent_task_id: Option<String>,
    pub depth: u8,
    pub state: String,
    pub delivery_json: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcEvent {
    pub event_id: i64,
    pub task_id: String,
    pub kind: String,
    pub payload_json: String,
}

/// One durable observation row of a task's trace.
///
/// `event_id` is the row's own monotonic id and doubles as the resume cursor.
/// `kind` and `payload_json` are the writer's own vocabulary, returned verbatim:
/// the IPC layer never interprets a trace payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcTraceRow {
    pub event_id: i64,
    pub task_id: String,
    pub kind: String,
    pub payload_json: String,
}

/// The first frame of a trace subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSnapshot {
    pub high_water_id: i64,
    pub rows: Vec<IpcTraceRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcMailboxMessage {
    pub message_id: String,
    pub recipient_task_id: String,
    pub sender_task_id: Option<String>,
    pub kind: String,
    pub priority: i64,
    pub payload_json: String,
    pub delivered_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcCompletedChildReport {
    pub task_id: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
    /// The child's delivered commit, when the child produced a delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
}

/// The stable wire payload for a top-level subscription event frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcEventPayload {
    pub task_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub payload_json: String,
}

impl From<&IpcEvent> for IpcEventPayload {
    fn from(event: &IpcEvent) -> Self {
        Self {
            task_id: event.task_id.clone(),
            kind: event.kind.clone(),
            payload_json: event.payload_json.clone(),
        }
    }
}

pub(crate) fn response_envelope(
    request_id: &str,
    event_id: Option<i64>,
    response: IpcResponse,
) -> ResponseEnvelope {
    ResponseEnvelope {
        protocol_version: PROTOCOL_VERSION,
        request_id: request_id.into(),
        event_id,
        event: match &response {
            IpcResponse::Event(event) => Some(IpcEventPayload::from(event)),
            _ => None,
        },
        result: response,
    }
}

pub(crate) fn encode_envelope(envelope: &ResponseEnvelope) -> Result<Vec<u8>, IpcError> {
    let frame = serde_json::to_vec(envelope)?;
    if frame.len() <= MAX_FRAME_BYTES {
        return Ok(frame);
    }
    Err(IpcError::FrameTooLarge)
}

pub(crate) fn encode_subscription_envelope(
    envelope: &ResponseEnvelope,
) -> Result<(Vec<u8>, bool, bool), IpcError> {
    if let Ok(frame) = encode_envelope(envelope) {
        return Ok((
            frame,
            matches!(
                envelope.result,
                IpcResponse::Event(_) | IpcResponse::TraceEvent(_)
            ),
            matches!(envelope.result, IpcResponse::ResyncRequired),
        ));
    }
    Ok((
        serde_json::to_vec(&ResponseEnvelope {
            protocol_version: PROTOCOL_VERSION,
            request_id: envelope.request_id.clone(),
            event_id: None,
            event: None,
            result: IpcResponse::ResyncRequired,
        })?,
        false,
        true,
    ))
}

pub(crate) fn next_request_id() -> String {
    format!(
        "request-{}-{}",
        std::process::id(),
        NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
    )
}

pub(crate) enum IncomingFrame {
    Complete(Vec<u8>),
    TooLarge(Vec<u8>),
}

/// Retain at most one frame prefix; oversized input is never buffered in full.
pub(crate) fn read_incoming_frame<R: BufRead>(
    reader: &mut R,
) -> Result<Option<IncomingFrame>, IpcError> {
    let mut prefix = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let remaining = (MAX_FRAME_BYTES + 1).saturating_sub(prefix.len());
        if remaining == 0 {
            return Ok(Some(IncomingFrame::TooLarge(prefix)));
        }
        match reader.take(remaining as u64).read_until(b'\n', &mut prefix) {
            Ok(0) if prefix.is_empty() => return Ok(None),
            Ok(0) => return Ok(Some(IncomingFrame::TooLarge(prefix))),
            Ok(_) if prefix.ends_with(b"\n") => {
                prefix.pop();
                return Ok(Some(IncomingFrame::Complete(prefix)));
            }
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(IpcError::Io(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "timed out reading IPC frame",
                    )));
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => return Err(IpcError::Io(error)),
        }
    }
}

pub(crate) fn read_limited_frame<R: BufRead>(reader: &mut R) -> Result<Option<Vec<u8>>, IpcError> {
    let mut frame = Vec::new();
    let read = reader
        .take((MAX_FRAME_BYTES + 1) as u64)
        .read_until(b'\n', &mut frame)?;
    if read == 0 {
        return Ok(None);
    }
    if frame.len() > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge);
    }
    if !frame.ends_with(b"\n") {
        return Err(IpcError::TruncatedFrame {
            received: frame.len(),
        });
    }
    frame.pop();
    Ok(Some(frame))
}

pub(crate) fn ipc_event(event: crate::repository::PersistedEvent) -> IpcEvent {
    IpcEvent {
        event_id: event.id,
        task_id: event.task_id.to_string(),
        kind: event.event.name().into(),
        payload_json: event.payload_json,
    }
}

pub(crate) fn ipc_trace_row(row: crate::repository::PersistedTraceRow) -> IpcTraceRow {
    IpcTraceRow {
        event_id: row.id,
        task_id: row.task_id.to_string(),
        kind: row.kind,
        payload_json: row.payload_json,
    }
}

impl From<crate::repository::PersistedTask> for IpcTask {
    fn from(task: crate::repository::PersistedTask) -> Self {
        Self {
            task_id: task.task_id,
            state: task.state,
        }
    }
}

impl From<crate::repository::PersistedTaskDetail> for IpcTaskDetail {
    fn from(detail: crate::repository::PersistedTaskDetail) -> Self {
        Self {
            task_id: detail.task_id,
            session_id: detail.session_id,
            parent_task_id: detail.parent_task_id,
            depth: detail.depth,
            state: detail.state,
            delivery_json: detail.delivery_json,
            terminal_json: detail.terminal_json,
        }
    }
}

impl From<crate::repository::PersistedTaskSummary> for IpcTaskSummary {
    fn from(task: crate::repository::PersistedTaskSummary) -> Self {
        Self {
            task_id: task.task_id,
            state: task.state,
            is_root: task.is_root,
            parent_task_id: task.parent_task_id,
            thread_id: task.thread_id,
            usage: task.usage,
            role: task.role,
            container_activity: task.container_activity,
            historical_execution_state: task.historical_execution_state,
            objective: task.objective,
            subagent_role: task.subagent_role,
            model: task.model,
            last_step: task.last_step,
        }
    }
}

impl From<crate::repository::PersistedMailboxMessage> for IpcMailboxMessage {
    fn from(message: crate::repository::PersistedMailboxMessage) -> Self {
        Self {
            message_id: message.message_id,
            recipient_task_id: message.recipient_task_id.to_string(),
            sender_task_id: message.sender_task_id.map(|task_id| task_id.to_string()),
            kind: message.kind,
            priority: message.priority,
            payload_json: message.payload_json,
            delivered_at: message.delivered_at,
            created_at: message.created_at,
        }
    }
}

impl From<crate::repository::PersistedActiveLease> for IpcCancelLease {
    fn from(lease: crate::repository::PersistedActiveLease) -> Self {
        Self {
            lease_id: lease.lease_id,
            task_id: lease.task_id.to_string(),
            resource_key: lease.resource_key,
        }
    }
}

impl From<crate::repository::PersistedUnmergedDelivery> for IpcCancelDelivery {
    fn from(delivery: crate::repository::PersistedUnmergedDelivery) -> Self {
        Self {
            delivery_id: delivery.delivery_id,
            task_id: delivery.task_id.to_string(),
            payload_json: delivery.payload_json,
        }
    }
}

/// Projects one supervisor completion report onto the wire form.
///
/// Named rather than a `From` impl because the source lives in
/// `yi-agent-core` while the target is a local IPC DTO: the projection stays
/// here so the daemon never hand-copies the four fields.
pub(crate) fn ipc_completed_child_report(
    report: yi_agent_core::subagent::supervisor::CompletedChildReport,
) -> IpcCompletedChildReport {
    IpcCompletedChildReport {
        task_id: report.task_id.to_string(),
        state: report.state,
        report: report.report,
        delivery: report.delivery,
    }
}

pub(crate) fn parse_id<T>(value: &str) -> Result<T, IpcError>
where
    T: FromStr,
{
    value.parse().map_err(|_| {
        IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid ID",
        ))
    })
}

/// Resolves the requested workspace mode for a spawn request. An omitted mode
/// defaults to read-only so an existing client cannot accidentally request a
/// writable worktree; an explicit but unknown value is rejected.
pub(crate) fn parse_workspace_mode(
    mode: Option<String>,
) -> Result<yi_agent_core::ChildWriteMode, IpcError> {
    match mode.as_deref() {
        None => Ok(yi_agent_core::ChildWriteMode::ReadOnly),
        Some(value) => yi_agent_core::ChildWriteMode::parse(value).ok_or_else(|| {
            IpcError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("mode must be 'coding' or 'read_only', got {value}"),
            ))
        }),
    }
}

/// Resolves the optional inherited sandbox carried by a spawn request. An
/// omitted value means "no inheritance"; an explicit but unknown value is
/// rejected (`invalid_params` at the boundary).
pub(crate) fn parse_inherited_sandbox(
    sandbox: Option<String>,
) -> Result<Option<yi_agent_core::InheritedSandbox>, IpcError> {
    match sandbox.as_deref() {
        None => Ok(None),
        Some(value) => yi_agent_core::InheritedSandbox::parse(value)
            .map(Some)
            .ok_or_else(|| {
                IpcError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "sandbox must be 'read-only', 'workspace-write', or 'danger-full-access', got {value}"
                    ),
                ))
            }),
    }
}

#[cfg(test)]
mod plugin_protocol_tests {
    //! 插件与宿主的协议版本必须同步。
    //!
    //! 插件零 `yi-agent-*` 依赖，协议只能手写复刻，版本号也只能手抄。它曾经停在
    //! 1 而宿主已到 2：daemon 严格拒绝版本不匹配，于是"插件建会话"这条路一直是
    //! 断的（卡片永远停在 queued），而且不报错、只静默失败。
    //!
    //! 对照物是 `yi-agent-rs/contracts/fixtures/ipc-protocol.json`——**公共夹具**，
    //! 不是某个插件的源码文件。主程序因此不依赖任何插件源码是否在树里：独立发布
    //! 之后宿主仍能验证自己与协议声明一致。

    use super::PROTOCOL_VERSION;

    const IPC_CONTRACT: &str = include_str!("../../../../contracts/fixtures/ipc-protocol.json");

    fn declared_protocol_version() -> u32 {
        let contract: serde_json::Value =
            serde_json::from_str(IPC_CONTRACT).expect("契约必须是合法 JSON");
        contract["protocolVersion"]
            .as_u64()
            .expect("契约必须声明 protocolVersion") as u32
    }

    #[test]
    fn the_host_speaks_the_version_the_shared_contract_declares() {
        let declared = declared_protocol_version();
        assert_eq!(
            declared, PROTOCOL_VERSION,
            "契约说 {declared}、宿主说 {PROTOCOL_VERSION}：改协议就必须同时改契约，\
             否则插件与 daemon 会各自对着不同的数字"
        );
    }
}

#[cfg(test)]
mod inherited_sandbox_param_tests {
    use super::*;

    #[test]
    fn parse_inherited_sandbox_accepts_kebab_and_rejects_snake_case() {
        assert_eq!(parse_inherited_sandbox(None).unwrap(), None);
        assert_eq!(
            parse_inherited_sandbox(Some("danger-full-access".into())).unwrap(),
            Some(yi_agent_core::InheritedSandbox::DangerFullAccess)
        );
        assert_eq!(
            parse_inherited_sandbox(Some("workspace-write".into())).unwrap(),
            Some(yi_agent_core::InheritedSandbox::WorkspaceWrite)
        );
        assert_eq!(
            parse_inherited_sandbox(Some("read-only".into())).unwrap(),
            Some(yi_agent_core::InheritedSandbox::ReadOnly)
        );
        // snake_case must be rejected: the wire form is kebab-case.
        assert!(parse_inherited_sandbox(Some("read_only".into())).is_err());
        assert!(parse_inherited_sandbox(Some("bogus".into())).is_err());
    }
}

#[cfg(test)]
mod fork_wire_tests {
    use super::*;

    #[test]
    fn fork_upload_requests_round_trip_over_the_wire() {
        let request = IpcRequest::AppendForkChunk {
            fork_token: "t".into(),
            seq: 0,
            data: "aGk=".into(),
        };
        let encoded = serde_json::to_string(&request).unwrap();
        assert_eq!(
            serde_json::from_str::<IpcRequest>(&encoded).unwrap(),
            request
        );
    }

    /// Additive wire fields (`fork_token`, `subagent_role`): an older client
    /// omits them, so the daemon must read them as absent (`None`) rather than
    /// reject the request; when present they must round-trip verbatim.
    #[test]
    fn optional_spawn_fields_default_when_absent_and_carry_when_present() {
        fn describe(json: &str) -> String {
            match serde_json::from_str::<IpcRequest>(json).expect("request parses") {
                IpcRequest::SpawnChild {
                    fork_token,
                    subagent_role,
                    ..
                }
                | IpcRequest::SpawnApplicationChild {
                    fork_token,
                    subagent_role,
                    ..
                } => format!("fork_token={fork_token:?} subagent_role={subagent_role:?}"),
                other => panic!("unexpected request: {other:?}"),
            }
        }

        let cases = [
            (
                "SpawnApplicationChild without fork_token reads None",
                r#"{"type":"SpawnApplicationChild","session_id":"s","parent_task_id":"p",
                    "capability":"c","objective":"o"}"#,
                "fork_token=None subagent_role=None",
            ),
            (
                "SpawnChild without subagent_role reads generic",
                r#"{"type":"SpawnChild","session_id":"s","parent_task_id":"p","objective":"o"}"#,
                "fork_token=None subagent_role=None",
            ),
            (
                "SpawnChild with subagent_role carries Explore",
                r#"{"type":"SpawnChild","session_id":"s","parent_task_id":"p",
                    "objective":"o","subagent_role":"explore"}"#,
                "fork_token=None subagent_role=Some(Explore)",
            ),
        ];
        for (case, json, expected) in cases {
            assert_eq!(describe(json), expected, "case {case:?}");
        }

        // `IpcTaskSummary`: absent fields are omitted entirely, so an old
        // client sees no new key at all; present fields round-trip.
        let base = IpcTaskSummary {
            task_id: "t".into(),
            state: "running".into(),
            is_root: false,
            parent_task_id: Some("p".into()),
            thread_id: None,
            usage: IpcTaskUsage::default(),
            role: "execution".into(),
            container_activity: "unknown".into(),
            historical_execution_state: None,
            objective: None,
            last_step: None,
            subagent_role: None,
            model: None,
        };
        let encoded = serde_json::to_value(&base).unwrap();
        assert!(
            encoded.get("subagent_role").is_none(),
            "case \"absent subagent_role is omitted\": {encoded}"
        );
        assert!(
            encoded.get("model").is_none(),
            "case \"absent model is omitted\": {encoded}"
        );

        let with_role = IpcTaskSummary {
            subagent_role: Some(yi_agent_core::subagent::SubagentRole::Review),
            model: Some("claude-opus".into()),
            ..base
        };
        let encoded = serde_json::to_string(&with_role).unwrap();
        assert!(
            encoded.contains("\"subagent_role\":\"review\""),
            "case \"present subagent_role round-trips\": {encoded}"
        );
        assert!(
            encoded.contains("\"model\":\"claude-opus\""),
            "case \"present model round-trips\": {encoded}"
        );
        assert_eq!(
            serde_json::from_str::<IpcTaskSummary>(&encoded).unwrap(),
            with_role,
            "case \"present fields deserialize back\""
        );
    }
}

#[cfg(test)]
mod coding_requires_git_mapping_tests {
    use super::*;
    use crate::runtime::{CodingRequiresGitReason, RuntimeCoordinatorError};

    #[test]
    fn coding_requires_git_is_a_validation_error_with_a_stable_prefix() {
        let error = IpcError::Runtime(RuntimeCoordinatorError::CodingRequiresGit {
            workdir: std::path::PathBuf::from("/tmp/notes"),
            reason: CodingRequiresGitReason::NotARepository,
        });

        // The client must be able to tell "your environment is not ready" apart
        // from "the daemon is broken": Internal would send users chasing a
        // crashed daemon that is running fine.
        assert_eq!(ipc_error_code(&error), IpcErrorCode::Validation);

        let message = ipc_error_message(&error).expect("a validation rejection carries a message");
        assert!(
            message.starts_with(crate::runtime::CODING_REQUIRES_GIT_PREFIX),
            "the tool layer keys off this prefix, got {message:?}"
        );
        assert!(message.contains("not_a_repository"), "{message}");
        assert!(message.contains("/tmp/notes"), "{message}");
    }

    #[test]
    fn the_missing_commit_reason_is_distinguishable_at_the_wire() {
        let error = IpcError::Runtime(RuntimeCoordinatorError::CodingRequiresGit {
            workdir: std::path::PathBuf::from("/tmp/notes"),
            reason: CodingRequiresGitReason::NoInitialCommit,
        });
        let message = ipc_error_message(&error).expect("message");
        assert!(message.contains("no_initial_commit"), "{message}");
        assert!(
            !message.contains("not_a_repository"),
            "the two reasons must not be conflated: {message}"
        );
    }
}

#[cfg(test)]
mod settled_parent_wire_tests {
    use super::*;
    use crate::runtime::RuntimeCoordinatorError;

    /// The tool layer renders `daemon rejected {action}: {code}: {message}` and
    /// falls back to a bare code when there is no message. A settled-parent
    /// refusal is the caller's mistake with an actionable cause, so it has to
    /// reach the model as text, not as `invalid_state` alone.
    #[test]
    fn a_settled_parent_rejection_carries_a_readable_message() {
        let error = IpcError::Runtime(RuntimeCoordinatorError::ParentSettled {
            state: "completed".into(),
        });
        let message = ipc_error_message(&error)
            .expect("a settled-parent rejection must not reach the model as a bare code");
        assert!(message.contains("settled parent"), "{message}");
        assert!(message.contains("completed"), "{message}");
        assert_eq!(
            ipc_error_code(&error),
            IpcErrorCode::InvalidState,
            "a settled parent is an invalid-state refusal, not internal: {message}"
        );
    }

    /// A client with no vouched authority is refused on that authority.
    ///
    /// The point of pinning the code is that a client decides whether to retry
    /// from the code alone -- the daemon strips the message before the frame
    /// leaves. `AuthorityDenied` means the caller may be able to act (present
    /// credentials, re-attach); folding it into a generic refusal would tell the
    /// client to give up instead of what to do next.
    #[test]
    fn an_unvouched_client_is_denied_on_its_authority() {
        let unvouched = IpcError::Runtime(RuntimeCoordinatorError::AuthorityDenied(
            "client app-run-1 holds no root authorization on this daemon".into(),
        ));
        assert_eq!(
            ipc_error_code(&unvouched),
            IpcErrorCode::AuthorityDenied,
            "an unvouched client must be retryable, and only the code can say so"
        );
    }
}

#[cfg(test)]
mod persisted_to_ipc_conversion_tests {
    //! Field-level fidelity of the centralized `Persisted* -> Ipc*` conversions.
    //!
    //! Each conversion is the single place a persisted row becomes wire data, so
    //! these tests pin both the Rust field mapping and the serialized JSON shape:
    //! the wire format must stay byte-for-byte compatible with what the scattered
    //! hand-built constructions produced before the conversions were centralized.

    use super::*;
    use crate::repository::{
        PersistedActiveLease, PersistedMailboxMessage, PersistedTask, PersistedTaskDetail,
        PersistedTaskSummary, PersistedUnmergedDelivery, RuntimeEvent,
    };
    use yi_agent_core::subagent::supervisor::CompletedChildReport;

    fn task_id() -> TaskId {
        "11111111-1111-1111-1111-111111111111".parse().unwrap()
    }

    #[test]
    fn persisted_task_maps_to_ipc_task_with_identical_fields() {
        let persisted = PersistedTask {
            task_id: "task-1".into(),
            state: "running".into(),
        };
        let ipc = IpcTask::from(persisted);
        assert_eq!(
            ipc,
            IpcTask {
                task_id: "task-1".into(),
                state: "running".into(),
            }
        );
        assert_eq!(
            serde_json::to_string(&ipc).unwrap(),
            r#"{"task_id":"task-1","state":"running"}"#
        );
    }

    #[test]
    fn persisted_task_detail_maps_to_ipc_task_detail_and_keeps_terminal_omission() {
        let persisted = PersistedTaskDetail {
            task_id: "task-1".into(),
            session_id: "session-1".into(),
            parent_task_id: Some("parent-1".into()),
            depth: 2,
            state: "completed".into(),
            delivery_json: "{}".into(),
            terminal_json: None,
        };
        let ipc = IpcTaskDetail::from(persisted.clone());
        assert_eq!(ipc.task_id, persisted.task_id);
        assert_eq!(ipc.session_id, persisted.session_id);
        assert_eq!(ipc.parent_task_id, persisted.parent_task_id);
        assert_eq!(ipc.depth, persisted.depth);
        assert_eq!(ipc.state, persisted.state);
        assert_eq!(ipc.delivery_json, persisted.delivery_json);
        assert_eq!(ipc.terminal_json, None);

        let wire = serde_json::to_value(&ipc).unwrap();
        assert!(wire.get("terminal_json").is_none(), "{wire}");
        assert_eq!(
            wire,
            serde_json::json!({
                "task_id": "task-1",
                "session_id": "session-1",
                "parent_task_id": "parent-1",
                "depth": 2,
                "state": "completed",
                "delivery_json": "{}",
            })
        );

        let with_terminal = IpcTaskDetail::from(PersistedTaskDetail {
            terminal_json: Some("{\"kind\":\"failed\"}".into()),
            ..persisted
        });
        assert_eq!(
            with_terminal.terminal_json.as_deref(),
            Some("{\"kind\":\"failed\"}")
        );
        assert_eq!(
            serde_json::to_value(&with_terminal)
                .unwrap()
                .get("terminal_json")
                .unwrap(),
            "{\"kind\":\"failed\"}"
        );
    }

    #[test]
    fn persisted_task_summary_maps_all_thirteen_fields_verbatim() {
        let persisted = PersistedTaskSummary {
            task_id: "task-1".into(),
            state: "paused".into(),
            is_root: true,
            parent_task_id: None,
            thread_id: Some("thread-1".into()),
            usage: IpcTaskUsage {
                input_tokens: 10,
                output_tokens: 20,
                cache_read_tokens: 30,
            },
            role: "session_container".into(),
            container_activity: "open".into(),
            historical_execution_state: Some("stalled".into()),
            objective: Some("ship it".into()),
            subagent_role: Some(yi_agent_core::subagent::SubagentRole::Review),
            model: Some("claude-opus".into()),
            last_step: Some("calling Read".into()),
        };
        let ipc = IpcTaskSummary::from(persisted);
        assert_eq!(ipc.task_id, "task-1");
        assert_eq!(ipc.state, "paused");
        assert!(ipc.is_root);
        assert_eq!(ipc.parent_task_id, None);
        assert_eq!(ipc.thread_id.as_deref(), Some("thread-1"));
        assert_eq!(
            ipc.usage,
            IpcTaskUsage {
                input_tokens: 10,
                output_tokens: 20,
                cache_read_tokens: 30,
            }
        );
        assert_eq!(ipc.role, "session_container");
        assert_eq!(ipc.container_activity, "open");
        assert_eq!(ipc.historical_execution_state.as_deref(), Some("stalled"));
        assert_eq!(ipc.objective.as_deref(), Some("ship it"));
        assert_eq!(
            ipc.subagent_role,
            Some(yi_agent_core::subagent::SubagentRole::Review)
        );
        assert_eq!(ipc.model.as_deref(), Some("claude-opus"));
        assert_eq!(ipc.last_step.as_deref(), Some("calling Read"));

        let wire = serde_json::to_value(&ipc).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "task_id": "task-1",
                "state": "paused",
                "is_root": true,
                "parent_task_id": null,
                "thread_id": "thread-1",
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 20,
                    "cache_read_tokens": 30,
                },
                "role": "session_container",
                "container_activity": "open",
                "historical_execution_state": "stalled",
                "objective": "ship it",
                "subagent_role": "review",
                "model": "claude-opus",
                "last_step": "calling Read",
            })
        );
    }

    #[test]
    fn persisted_task_summary_keeps_absent_optional_fields_omitted_on_the_wire() {
        let ipc = IpcTaskSummary::from(PersistedTaskSummary {
            task_id: "task-1".into(),
            state: "queued".into(),
            is_root: false,
            parent_task_id: Some("parent-1".into()),
            thread_id: None,
            usage: IpcTaskUsage::default(),
            role: "execution".into(),
            container_activity: "unknown".into(),
            historical_execution_state: None,
            objective: None,
            subagent_role: None,
            model: None,
            last_step: None,
        });
        let wire = serde_json::to_value(&ipc).unwrap();
        for absent in [
            "historical_execution_state",
            "objective",
            "subagent_role",
            "model",
            "last_step",
        ] {
            assert!(
                wire.get(absent).is_none(),
                "{absent} must be omitted: {wire}"
            );
        }
        // Non-omit fields stay present even when absent, just as before.
        assert_eq!(wire.get("thread_id").unwrap(), &serde_json::Value::Null);
        assert_eq!(
            wire.get("parent_task_id").unwrap(),
            &serde_json::json!("parent-1")
        );
    }

    #[test]
    fn persisted_mailbox_message_converts_task_ids_to_strings() {
        let sender = task_id();
        let recipient = "22222222-2222-2222-2222-222222222222"
            .parse::<TaskId>()
            .unwrap();
        let persisted = PersistedMailboxMessage {
            message_id: "msg-1".into(),
            recipient_task_id: recipient.clone(),
            sender_task_id: Some(sender.clone()),
            kind: "note".into(),
            priority: 3,
            payload_json: "{\"text\":\"hi\"}".into(),
            delivered_at: Some("2026-01-01T00:00:00Z".into()),
            created_at: "2025-12-31T00:00:00Z".into(),
        };
        let ipc = IpcMailboxMessage::from(persisted);
        assert_eq!(ipc.message_id, "msg-1");
        assert_eq!(ipc.recipient_task_id, recipient.to_string());
        assert_eq!(ipc.sender_task_id, Some(sender.to_string()));
        assert_eq!(ipc.kind, "note");
        assert_eq!(ipc.priority, 3);
        assert_eq!(ipc.payload_json, "{\"text\":\"hi\"}");
        assert_eq!(ipc.delivered_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(ipc.created_at, "2025-12-31T00:00:00Z");

        let wire = serde_json::to_value(&ipc).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "message_id": "msg-1",
                "recipient_task_id": recipient.to_string(),
                "sender_task_id": sender.to_string(),
                "kind": "note",
                "priority": 3,
                "payload_json": "{\"text\":\"hi\"}",
                "delivered_at": "2026-01-01T00:00:00Z",
                "created_at": "2025-12-31T00:00:00Z",
            })
        );

        let without_sender = IpcMailboxMessage::from(PersistedMailboxMessage {
            message_id: "msg-2".into(),
            recipient_task_id: recipient.clone(),
            sender_task_id: None,
            kind: "note".into(),
            priority: 0,
            payload_json: "{}".into(),
            delivered_at: None,
            created_at: "2025-12-31T00:00:00Z".into(),
        });
        assert_eq!(without_sender.sender_task_id, None);
        let wire = serde_json::to_value(&without_sender).unwrap();
        // `sender_task_id` has no `skip_serializing_if`: absent is `null` on the wire.
        assert_eq!(
            wire.get("sender_task_id").unwrap(),
            &serde_json::Value::Null
        );
        assert_eq!(wire.get("delivered_at").unwrap(), &serde_json::Value::Null);
    }

    #[test]
    fn persisted_cancel_scope_rows_map_to_ipc_cancel_rows() {
        let task = task_id();
        let lease = IpcCancelLease::from(PersistedActiveLease {
            lease_id: "lease-1".into(),
            task_id: task.clone(),
            resource_key: "workspace:/tmp/wt".into(),
        });
        assert_eq!(
            lease,
            IpcCancelLease {
                lease_id: "lease-1".into(),
                task_id: task.to_string(),
                resource_key: "workspace:/tmp/wt".into(),
            }
        );
        assert_eq!(
            serde_json::to_string(&lease).unwrap(),
            format!(
                r#"{{"lease_id":"lease-1","task_id":"{task}","resource_key":"workspace:/tmp/wt"}}"#
            )
        );

        let delivery = IpcCancelDelivery::from(PersistedUnmergedDelivery {
            delivery_id: "delivery-1".into(),
            task_id: task.clone(),
            payload_json: "{\"commit\":\"abc\"}".into(),
        });
        assert_eq!(
            delivery,
            IpcCancelDelivery {
                delivery_id: "delivery-1".into(),
                task_id: task.to_string(),
                payload_json: "{\"commit\":\"abc\"}".into(),
            }
        );
        assert_eq!(
            serde_json::to_string(&delivery).unwrap(),
            format!(
                r#"{{"delivery_id":"delivery-1","task_id":"{task}","payload_json":"{{\"commit\":\"abc\"}}"}}"#
            )
        );
    }

    #[test]
    fn completed_child_report_helper_maps_ids_and_keeps_optional_omission() {
        let task = task_id();
        let ipc = ipc_completed_child_report(CompletedChildReport {
            task_id: task.clone(),
            state: "completed".into(),
            report: Some("done".into()),
            delivery: Some("abc123".into()),
        });
        assert_eq!(
            ipc,
            IpcCompletedChildReport {
                task_id: task.to_string(),
                state: "completed".into(),
                report: Some("done".into()),
                delivery: Some("abc123".into()),
            }
        );
        assert_eq!(
            serde_json::to_value(&ipc).unwrap(),
            serde_json::json!({
                "task_id": task.to_string(),
                "state": "completed",
                "report": "done",
                "delivery": "abc123",
            })
        );

        let bare = ipc_completed_child_report(CompletedChildReport {
            task_id: task.clone(),
            state: "failed".into(),
            report: None,
            delivery: None,
        });
        assert_eq!(bare.task_id, task.to_string());
        assert_eq!(bare.state, "failed");
        assert_eq!(bare.report, None);
        assert_eq!(bare.delivery, None);
        let wire = serde_json::to_value(&bare).unwrap();
        assert!(wire.get("report").is_none(), "{wire}");
        assert!(wire.get("delivery").is_none(), "{wire}");
    }

    #[test]
    fn ipc_event_kind_matches_the_shared_event_vocabulary() {
        let variants = [
            (RuntimeEvent::RuntimeDraining, "runtime_draining"),
            (RuntimeEvent::RuntimeRecovered, "runtime_recovered"),
            (RuntimeEvent::TaskQueued, "task_queued"),
            (RuntimeEvent::TaskStarted, "task_started"),
            (RuntimeEvent::TaskCompleted, "task_completed"),
            (RuntimeEvent::TaskCancelled, "task_cancelled"),
            (RuntimeEvent::TaskPauseRequested, "task_pause_requested"),
            (RuntimeEvent::TaskPaused, "task_paused"),
            (RuntimeEvent::TaskProgress, "task_progress"),
            (RuntimeEvent::TaskBlocked, "task_blocked"),
            (RuntimeEvent::TaskStalled, "task_stalled"),
            (RuntimeEvent::TaskTimedOut, "task_timed_out"),
            (RuntimeEvent::TaskWindDown, "task_wind_down"),
            (RuntimeEvent::TaskBudgetExhausted, "task_budget_exhausted"),
            (RuntimeEvent::TaskFailed, "task_failed"),
            (RuntimeEvent::TaskRecoveryRequired, "task_recovery_required"),
            (RuntimeEvent::TaskRecoveryAttested, "task_recovery_attested"),
            (RuntimeEvent::TaskDelivered, "task_delivered"),
            (RuntimeEvent::MailboxMessageQueued, "mailbox_message_queued"),
            (
                RuntimeEvent::MailboxMessageConsumed,
                "mailbox_message_consumed",
            ),
            (RuntimeEvent::PermissionRequested, "permission_requested"),
            (RuntimeEvent::PermissionResolved, "permission_resolved"),
        ];
        let task = task_id();
        for (event, expected) in variants {
            assert_eq!(event.name(), expected);
            let ipc = ipc_event(crate::repository::PersistedEvent {
                id: 7,
                task_id: task.clone(),
                event,
                payload_json: "{}".into(),
            });
            assert_eq!(
                ipc,
                IpcEvent {
                    event_id: 7,
                    task_id: task.to_string(),
                    kind: expected.into(),
                    payload_json: "{}".into(),
                }
            );
        }
    }
}
