//! Application-owned worker construction boundary for the runtime daemon.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::agent::ProviderTurnGate;
use crate::live_settings::AdmissionLimitsSource;
use crate::message::Message;

use super::task::{
    AttemptId, ChildWriteMode, DeliveryReport, InheritedSandbox, MessageId, RootSessionId,
    SubagentRole, TaskId, WorkspaceLeaseId,
};
use super::trace::TraceFact;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerWorkspace {
    pub lease_id: WorkspaceLeaseId,
    pub repository_root: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub parent_branch: String,
    pub base_commit: String,
}

impl WorkerWorkspace {
    /// Replaces the runtime-assigned lease identity. Used when the position is
    /// resolved from a path but the identity is carried by a prepared record.
    pub fn with_lease(mut self, lease_id: WorkspaceLeaseId) -> Self {
        self.lease_id = lease_id;
        self
    }
}

/// A parent's decision about one spawned task: what to do, whether it may
/// write, and where it runs. The runtime resolves the workspace from `workdir`;
/// the parent never names a branch or a lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnRequest {
    pub objective: String,
    pub mode: ChildWriteMode,
    /// The directory the parent asked this task to run in. `None` means "you
    /// decide", which is what a read-only task and the root both use.
    pub workdir: Option<PathBuf>,
}

impl SpawnRequest {
    pub fn new(objective: String, mode: ChildWriteMode, workdir: Option<PathBuf>) -> Self {
        Self {
            objective,
            mode,
            workdir,
        }
    }

    pub fn with_workdir(mut self, workdir: PathBuf) -> Self {
        self.workdir = Some(workdir);
        self
    }
}

#[derive(Debug, Clone)]
pub struct WorkerStart {
    pub task_id: TaskId,
    pub attempt_id: AttemptId,
    pub root_session_id: RootSessionId,
    /// Runtime-owned workspace identity required in a coding delivery report.
    pub workspace_lease_id: Option<WorkspaceLeaseId>,
    /// Full application-owned workspace assignment for this task, when known.
    pub workspace: Option<WorkerWorkspace>,
    /// Whether this worker owns a writable worktree or runs read-only in place.
    pub workspace_mode: ChildWriteMode,
    /// The OS sandbox this task inherits from its parent at spawn time. `None`
    /// means "no inheritance": the factory falls back to its configured mode.
    pub inherited_sandbox: Option<InheritedSandbox>,
    pub cancellation: CancellationToken,
    /// Opaque daemon-issued capability required for worker IPC mutations.
    pub message_capability: String,
    /// User instructions queued before admission. Application factories must
    /// preload them before allowing the first Agent turn to start.
    pub initial_user_messages: Vec<WorkerMessage>,
    /// Narrow task instruction supplied by the parent supervisor.
    pub objective: String,
    /// The caller's conversation, when the parent asked for a fork. The worker
    /// seeds its session with these messages before adding `objective`.
    pub fork_messages: Option<Vec<Message>>,
    /// Per-child model override; empty means inherit the parent's model.
    pub model: String,
    /// The role this task plays, used only to route it to a role-specific
    /// model. Orthogonal to `workspace_mode`: it never changes sandbox or
    /// worktree rules. `None` means "no role routing", exactly as before.
    pub subagent_role: Option<SubagentRole>,
    /// The caller's linked roots (the primary root excluded), inherited at spawn
    /// time. Empty means single-root behavior, exactly as before this field.
    pub extra_roots: Vec<PathBuf>,
}

/// Non-secret evidence recorded when a worker is admitted. The runtime keeps
/// it with the attempt so a restart can establish a safe recovery boundary.
#[derive(Debug, Clone)]
pub struct WorkerRecoveryContext {
    pub workspace_lease_id: Option<String>,
    pub worktree_lease: Option<String>,
    pub checkpoint_json: String,
    pub tool_state_json: String,
}

#[derive(Debug, Clone)]
pub struct WorkerRecoveryPreflight {
    pub task_id: TaskId,
    pub attempt_id: AttemptId,
    pub context: WorkerRecoveryContext,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerRecoveryAttestation {
    pub checkpoint_json: String,
    pub tool_state_json: String,
    pub evidence_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerRecoveryPreflightResult {
    Attested(WorkerRecoveryAttestation),
    Conflict(String),
}

impl Default for WorkerRecoveryContext {
    fn default() -> Self {
        Self {
            workspace_lease_id: None,
            worktree_lease: None,
            checkpoint_json: r#"{"state":"unavailable","reason":"worker factory did not report a safe checkpoint"}"#.into(),
            tool_state_json: r#"{"state":"unavailable","reason":"worker factory did not report tool state"}"#.into(),
        }
    }
}

impl WorkerStart {
    pub fn new(task_id: TaskId, attempt_id: AttemptId, root_session_id: RootSessionId) -> Self {
        Self {
            task_id,
            attempt_id,
            root_session_id,
            workspace_lease_id: None,
            workspace: None,
            workspace_mode: ChildWriteMode::default(),
            inherited_sandbox: None,
            cancellation: CancellationToken::new(),
            message_capability: String::new(),
            initial_user_messages: Vec::new(),
            objective: String::new(),
            fork_messages: None,
            model: String::new(),
            subagent_role: None,
            extra_roots: Vec::new(),
        }
    }

    pub fn with_objective(mut self, objective: impl Into<String>) -> Self {
        self.objective = objective.into();
        self
    }

    pub fn with_workspace_lease(mut self, workspace_lease_id: WorkspaceLeaseId) -> Self {
        self.workspace_lease_id = Some(workspace_lease_id);
        self
    }

    pub fn with_workspace(mut self, workspace: WorkerWorkspace) -> Self {
        self.workspace_lease_id = Some(workspace.lease_id.clone());
        self.workspace = Some(workspace);
        self
    }

    pub fn with_workspace_mode(mut self, workspace_mode: ChildWriteMode) -> Self {
        self.workspace_mode = workspace_mode;
        self
    }

    pub fn with_inherited_sandbox(mut self, inherited_sandbox: InheritedSandbox) -> Self {
        self.inherited_sandbox = Some(inherited_sandbox);
        self
    }

    pub fn maybe_with_inherited_sandbox(mut self, value: Option<InheritedSandbox>) -> Self {
        self.inherited_sandbox = value;
        self
    }

    pub fn with_extra_roots(mut self, extra_roots: Vec<PathBuf>) -> Self {
        self.extra_roots = extra_roots;
        self
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub fn with_subagent_role(mut self, role: Option<SubagentRole>) -> Self {
        self.subagent_role = role;
        self
    }

    pub fn with_message_capability(mut self, capability: impl Into<String>) -> Self {
        self.message_capability = capability.into();
        self
    }

    pub fn with_initial_user_messages(mut self, messages: Vec<WorkerMessage>) -> Self {
        self.initial_user_messages = messages;
        self
    }

    pub fn with_fork_messages(mut self, messages: Vec<Message>) -> Self {
        self.fork_messages = Some(messages);
        self
    }

    pub fn maybe_with_fork_messages(mut self, messages: Option<Vec<Message>>) -> Self {
        self.fork_messages = messages;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subagent::task::WorkspaceLeaseId;

    /// An idle mailbox is woken by `deliver_wind_down` (the epoch bump is what
    /// lets `recv` wake from an empty queue) and the item arrives whole; the
    /// direct-message channel keeps working via the enum.
    #[tokio::test]
    async fn deliver_wind_down_wakes_an_idle_mailbox_and_direct_messages_still_arrive() {
        let handle = WorkerHandle::new(CancellationToken::new());
        let mut mailbox = handle.subscribe_messages();
        handle
            .deliver_wind_down(45, "wrap up".into())
            .expect("the in-memory queue cannot fail");
        let item = tokio::time::timeout(std::time::Duration::from_secs(1), mailbox.recv())
            .await
            .expect("the wind-down must wake an idle mailbox")
            .expect("the mailbox stays open");
        assert!(
            matches!(
                item,
                WorkerMailboxItem::WindDown {
                    remaining_secs: 45,
                    ref message,
                } if message == "wrap up"
            ),
            "unexpected item: {item:?}"
        );

        handle.deliver_message("plain body");
        let item = tokio::time::timeout(std::time::Duration::from_secs(1), mailbox.recv())
            .await
            .expect("a direct message must wake an idle mailbox")
            .expect("the mailbox stays open");
        assert!(
            matches!(
                item,
                WorkerMailboxItem::DirectMessage(WorkerMessage { ref body, .. })
                    if body == "plain body"
            ),
            "unexpected item: {item:?}"
        );
    }

    #[test]
    fn worker_start_retains_the_task_workspace_lease() {
        let workspace = WorkspaceLeaseId::new();
        let start = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_workspace_lease(workspace.clone());
        assert_eq!(start.workspace_lease_id, Some(workspace));
    }

    #[test]
    fn worker_start_workspace_assignment_keeps_legacy_lease_coherent() {
        let lease = WorkspaceLeaseId::new();
        let workspace = WorkerWorkspace {
            lease_id: lease.clone(),
            repository_root: "/repo".into(),
            path: "/repo/.worktrees/task".into(),
            branch: "feat/task".into(),
            parent_branch: "main".into(),
            base_commit: "0123456789abcdef0123456789abcdef01234567".into(),
        };

        let start = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_workspace(workspace.clone());

        assert_eq!(start.workspace_lease_id, Some(lease));
        assert_eq!(start.workspace, Some(workspace));
    }

    #[test]
    fn worker_start_defaults_to_read_only_and_accepts_an_override() {
        let default = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new());
        assert_eq!(default.workspace_mode, ChildWriteMode::ReadOnly);

        let coding = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_workspace_mode(ChildWriteMode::Coding);
        assert_eq!(coding.workspace_mode, ChildWriteMode::Coding);
    }

    #[test]
    fn worker_start_defaults_to_no_extra_roots() {
        let start = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new());
        assert!(start.extra_roots.is_empty());
        let start = start.with_extra_roots(vec![PathBuf::from("/tmp/x")]);
        assert_eq!(start.extra_roots, vec![PathBuf::from("/tmp/x")]);
    }

    #[test]
    fn worker_start_carries_fork_messages_and_defaults_to_none() {
        let default = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new());
        assert!(default.fork_messages.is_none(), "fork is opt-in");

        let forked = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_fork_messages(vec![Message::user("parent said")]);
        assert_eq!(forked.fork_messages.unwrap().len(), 1);
    }

    #[test]
    fn worker_start_defaults_to_no_subagent_role_and_accepts_an_override() {
        let default = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new());
        assert_eq!(default.subagent_role, None);

        let routed = default.with_subagent_role(Some(SubagentRole::Plan));
        assert_eq!(routed.subagent_role, Some(SubagentRole::Plan));

        let cleared = routed.with_subagent_role(None);
        assert_eq!(cleared.subagent_role, None);
    }
}

/// Proof that an execution unit's thread has actually joined.
///
/// This is deliberately *not* derived from what the worker reports about itself.
/// A worker saying `Completed` says its agent loop is done; its thread may still
/// be unwinding, and the process group, tools, and provider stream it owns may
/// still be alive. Only the observer that owns the join handle can mint this
/// proof, after the join returned -- normally, or having caught a panic.
///
/// The proof is minted by a drop guard rather than by the worker's last
/// statement, so unwinding also produces it. If the observer itself dies and
/// never joins, nobody mints it and [`WorkerHandle::execution_stopped`] stays
/// false, which is the safe direction: an unconfirmed stop must never release a
/// running lease.
#[derive(Debug)]
pub struct StopWitness {
    stopped: Arc<AtomicBool>,
}

impl StopWitness {
    /// Creates the witness/confirmation pair. Only the returned witness can
    /// report a stop; the handle holds only the read side.
    pub fn pair() -> (Self, StopConfirmation) {
        let stopped = Arc::new(AtomicBool::new(false));
        (
            Self {
                stopped: Arc::clone(&stopped),
            },
            StopConfirmation {
                stopped,
                gate: None,
            },
        )
    }

    /// Records that the observed execution has finished.
    pub fn mark_joined(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    /// A witness for an execution that never produced a live thread.
    ///
    /// Two legitimate uses: a worker that failed before starting, and tests
    /// driving the handle directly. A production factory never calls this; it
    /// spawns an observer that joins the real thread.
    pub fn already_joined() -> Self {
        let (witness, _confirmation) = Self::pair();
        witness.mark_joined();
        witness
    }
}

/// Read side of the stop proof, held by the worker handle.
#[derive(Clone)]
pub struct StopConfirmation {
    stopped: Arc<AtomicBool>,
    /// A second, independent piece of evidence that must also hold.
    ///
    /// A worker's join proves its own task ended; it does not prove the process
    /// groups its tools started are gone. Those are two different facts, and a
    /// shell that forked a background job is exactly where they disagree: the task
    /// joins while the job keeps running. Where a caller can consult the guardian,
    /// it installs that check here, and "stopped" then means both.
    ///
    /// Absent for a runtime with no guardian to ask, where the join is all the
    /// evidence that exists.
    gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl std::fmt::Debug for StopConfirmation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StopConfirmation")
            .field("joined", &self.stopped.load(Ordering::Acquire))
            .field("gated", &self.gate.is_some())
            .finish()
    }
}

impl StopConfirmation {
    pub fn is_stopped(&self) -> bool {
        if !self.stopped.load(Ordering::Acquire) {
            return false;
        }
        match &self.gate {
            Some(gate) => gate(),
            None => true,
        }
    }

    /// Requires `gate` to hold as well before this confirmation reports stopped.
    ///
    /// Shares the join flag, so installing a gate never loses a stop that already
    /// happened. Multiple calls compose: every gate must hold.
    pub fn also_requiring(&self, gate: Arc<dyn Fn() -> bool + Send + Sync>) -> StopConfirmation {
        let previous = self.gate.clone();
        StopConfirmation {
            stopped: Arc::clone(&self.stopped),
            gate: Some(match previous {
                None => gate,
                Some(previous) => Arc::new(move || previous() && gate()),
            }),
        }
    }

    /// A proof that can never be satisfied.
    ///
    /// Used when the observer was lost before its proof could be captured. It
    /// keeps the caller from mistaking "no observer" for "already stopped" and
    /// freeing a lease that may still be in use.
    pub fn never() -> Self {
        Self {
            stopped: Arc::new(AtomicBool::new(false)),
            gate: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkerHandle {
    cancellation: CancellationToken,
    pause_updates: watch::Sender<bool>,
    events: Arc<Mutex<Vec<WorkerEvent>>>,
    watchdog_events: Arc<Mutex<Vec<WorkerWatchdogEvent>>>,
    trace_events: Arc<Mutex<Vec<TraceFact>>>,
    messages: Arc<Mutex<VecDeque<WorkerMailboxItem>>>,
    message_updates: watch::Sender<u64>,
    stop_confirmation: StopConfirmation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerMessage {
    pub id: MessageId,
    pub body: String,
}

/// One item on a worker's live inbox.
///
/// `DirectMessage` is agent-to-agent mail and keeps the original delivery
/// contract (the worker aborts its current turn so the message becomes the next
/// prompt). `WindDown` is a system watchdog notice: the worker must not cancel
/// its turn, because a running tool (`cargo test`, `git commit`) is exactly the
/// work the notice asks it to finish.
#[derive(Debug, Clone)]
pub enum WorkerMailboxItem {
    DirectMessage(WorkerMessage),
    WindDown {
        remaining_secs: u64,
        message: String,
    },
}

/// A single-worker inbox. Its update channel allows an idle worker to await a
/// message without polling while the queue preserves messages until consumed.
pub struct WorkerMailbox {
    messages: Arc<Mutex<VecDeque<WorkerMailboxItem>>>,
    updates: watch::Receiver<u64>,
}

/// Receives a durable-in-process pause request. A worker acknowledges it by
/// reporting `WorkerEvent::Paused` only after reaching its safe checkpoint.
pub struct WorkerPauseSignal {
    updates: watch::Receiver<bool>,
}

impl WorkerPauseSignal {
    pub async fn requested(&mut self) -> bool {
        loop {
            if *self.updates.borrow() {
                return true;
            }
            if self.updates.changed().await.is_err() {
                return false;
            }
        }
    }
}

impl WorkerMailbox {
    pub async fn recv(&mut self) -> Option<WorkerMailboxItem> {
        loop {
            if let Some(message) = self
                .messages
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pop_front()
            {
                return Some(message);
            }
            self.updates.changed().await.ok()?;
        }
    }
}

/// Facts reported by a worker. The supervisor remains the only component that
/// converts these into task-state transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerEvent {
    /// An inbox item was committed to the next Agent prompt.
    MessageConsumed {
        message_id: MessageId,
    },
    /// A validated coding result awaits inspection by the direct parent.
    Delivered(DeliveryReport),
    /// A normal text-only task completed without a coding delivery.
    Completed {
        report: String,
    },
    /// The child stopped because it exhausted its turn allowance.
    ///
    /// Kept apart from [`Self::Completed`]: the transcript is truncated
    /// mid-work, so reporting it as a completion handed the parent a
    /// half-finished sentence as if it were the child's findings.
    BudgetExhausted {
        report: String,
    },
    CompletedWithoutDelivery,
    Paused,
    Cancelled,
    Failed(String),
    RecoveryConflict(String),
}

/// Non-terminal facts used by the runtime watchdog. Generated model text is
/// deliberately absent: it must not reset the idle-progress deadline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerWatchdogEvent {
    ProviderUsage {
        input_tokens: u64,
        output_tokens: u64,
        /// 本次调用写进缓存的开销。目前**不落库**（用户口径只看 cache read），
        /// 但随事件一起传，避免将来要记账时再动上报链路。
        cache_creation_tokens: u64,
        cache_read_tokens: u64,
    },
    ProviderRetry {
        /// Why the retry happened, as one bounded single line: the provider's
        /// own error text on the outer retry path, or a `RetryCause` label on an
        /// inner-loop backoff. `None` when no cause was available.
        ///
        /// In-process only — `WorkerWatchdogEvent` has no serde representation;
        /// the contract is reporter → `take_watchdog_events`.
        last_error: Option<String>,
    },
    ToolRetry,
    MeaningfulProgress,
}

impl WorkerHandle {
    /// A handle that reports **no** stop evidence.
    ///
    /// Deliberately not the default: a worker whose execution nobody observed
    /// must keep its lease, so callers that really do own a join must say so via
    /// [`Self::with_confirmation`]. Reporting `stopped` by default would let a
    /// fabricated terminal state free a live lease.
    pub fn new(cancellation: CancellationToken) -> Self {
        let (message_updates, _) = watch::channel(0_u64);
        let (pause_updates, _) = watch::channel(false);
        let (_witness, confirmation) = StopWitness::pair();
        Self {
            cancellation,
            pause_updates,
            events: Arc::new(Mutex::new(Vec::new())),
            watchdog_events: Arc::new(Mutex::new(Vec::new())),
            trace_events: Arc::new(Mutex::new(Vec::new())),
            messages: Arc::new(Mutex::new(VecDeque::new())),
            message_updates,
            stop_confirmation: confirmation,
        }
    }

    /// Attaches the stop proof produced by the observer that owns the join.
    pub fn with_confirmation(mut self, confirmation: StopConfirmation) -> Self {
        self.stop_confirmation = confirmation;
        self
    }

    /// Whether an observer has confirmed the execution actually joined.
    ///
    /// `false` means "no evidence", not "still running": the observer may simply
    /// not have reported yet. Callers must not read this as failure.
    pub fn execution_stopped(&self) -> bool {
        self.stop_confirmation.is_stopped()
    }

    /// The read side of the stop proof, for a caller that must keep it after the
    /// handle is dropped.
    pub fn stop_confirmation(&self) -> StopConfirmation {
        self.stop_confirmation.clone()
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub fn request_pause(&self) {
        self.pause_updates.send_replace(true);
    }

    pub fn subscribe_pause(&self) -> WorkerPauseSignal {
        WorkerPauseSignal {
            updates: self.pause_updates.subscribe(),
        }
    }

    pub fn report_completed_without_delivery(&self) {
        self.report(WorkerEvent::CompletedWithoutDelivery);
    }

    pub fn report_delivery(&self, delivery: DeliveryReport) {
        self.report(WorkerEvent::Delivered(delivery));
    }

    pub fn report_completed(&self, report: impl Into<String>) {
        self.report(WorkerEvent::Completed {
            report: report.into(),
        });
    }

    /// The child's agent loop stopped at its turn ceiling, so `report` is a
    /// partial transcript rather than a finished answer.
    pub fn report_budget_exhausted(&self, report: impl Into<String>) {
        self.report(WorkerEvent::BudgetExhausted {
            report: report.into(),
        });
    }

    pub fn report_message_consumed(&self, message_id: MessageId) {
        self.report(WorkerEvent::MessageConsumed { message_id });
    }

    pub fn report_paused(&self) {
        self.report(WorkerEvent::Paused);
    }

    pub fn report_cancelled(&self) {
        self.report(WorkerEvent::Cancelled);
    }

    pub fn report_failure(&self, message: impl Into<String>) {
        self.report(WorkerEvent::Failed(message.into()));
    }

    pub fn report_recovery_conflict(&self, message: impl Into<String>) {
        self.report(WorkerEvent::RecoveryConflict(message.into()));
    }

    /// Records one completed provider turn. The runtime persists this as
    /// budget usage without treating generated model text as progress.
    ///
    /// 四个分项都要传：`input + output` 仍折算成 watchdog 的 `tokens`，
    /// `cache_read` 另立分项记账，`cache_creation` 目前只透传。
    pub fn report_provider_usage(
        &self,
        input_tokens: u64,
        output_tokens: u64,
        cache_creation_tokens: u64,
        cache_read_tokens: u64,
    ) {
        self.report_watchdog(WorkerWatchdogEvent::ProviderUsage {
            input_tokens,
            output_tokens,
            cache_creation_tokens,
            cache_read_tokens,
        });
    }

    /// Records an automatic retry after a classified transient provider failure.
    ///
    /// `last_error` is the root-cause hint the supervisor carries alongside the
    /// retry count: one bounded line (see `truncate_provider_error` in
    /// `yi-agent-subagent`) or `None` when nothing better than the count exists.
    pub fn report_provider_retry(&self, last_error: Option<String>) {
        self.report_watchdog(WorkerWatchdogEvent::ProviderRetry { last_error });
    }

    /// Records an automatic retry of a tool that explicitly opted in.
    pub fn report_tool_retry(&self) {
        self.report_watchdog(WorkerWatchdogEvent::ToolRetry);
    }

    /// Records a durable progress point such as a successful tool result.
    pub fn report_meaningful_progress(&self) {
        self.report_watchdog(WorkerWatchdogEvent::MeaningfulProgress);
    }

    /// Buffers one trace fact for the supervisor to drain. This is an in-memory
    /// hand-off: persistence belongs to the coordinator, not the worker.
    pub fn report_trace(&self, fact: TraceFact) {
        self.trace_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(fact);
    }

    pub fn take_events(&self) -> Vec<WorkerEvent> {
        std::mem::take(
            &mut *self
                .events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    pub fn take_watchdog_events(&self) -> Vec<WorkerWatchdogEvent> {
        std::mem::take(
            &mut *self
                .watchdog_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// Drains buffered trace facts, leaving the buffer empty.
    pub fn take_trace_events(&self) -> Vec<TraceFact> {
        std::mem::take(
            &mut *self
                .trace_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    pub fn subscribe_messages(&self) -> WorkerMailbox {
        WorkerMailbox {
            messages: Arc::clone(&self.messages),
            updates: self.message_updates.subscribe(),
        }
    }

    pub fn deliver_message(&self, body: impl Into<String>) {
        self.deliver_worker_message(WorkerMessage {
            id: MessageId::new(),
            body: body.into(),
        });
    }

    pub fn deliver_worker_message(&self, message: WorkerMessage) {
        self.deliver_item(WorkerMailboxItem::DirectMessage(message));
    }

    /// Delivers a watchdog wind-down notice onto the worker's live inbox.
    ///
    /// The in-memory queue cannot fail, so the `Result` only keeps the delivery
    /// contract uniform with the other channels; callers treat `Err` as a race
    /// with worker exit.
    pub fn deliver_wind_down(
        &self,
        remaining_secs: u64,
        message: String,
    ) -> Result<(), WorkerError> {
        self.deliver_item(WorkerMailboxItem::WindDown {
            remaining_secs,
            message,
        });
        Ok(())
    }

    fn deliver_item(&self, item: WorkerMailboxItem) {
        self.messages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(item);
        self.message_updates
            .send_modify(|epoch| *epoch = epoch.saturating_add(1));
    }

    /// Requeues an event that a transport delivered.
    ///
    /// Used when a worker's execution lives in another process: the transport
    /// reconstructs the event and hands it back here, so the coordinator keeps
    /// reading one buffer regardless of where the worker ran. Deliberately the
    /// same funnel as a locally reported event -- there must not be a second,
    /// differently-behaving path into the queue.
    pub fn report_transported_event(&self, event: WorkerEvent) {
        self.report(event);
    }

    /// Records a watchdog fact that a transport delivered.
    pub fn report_transported_watchdog(&self, event: WorkerWatchdogEvent) {
        self.report_watchdog(event);
    }

    fn report(&self, event: WorkerEvent) {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event);
    }

    fn report_watchdog(&self, event: WorkerWatchdogEvent) {
        self.watchdog_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event);
    }
}

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error("worker startup failed: {0}")]
    Startup(String),
    #[error("delivery error: {message}")]
    Delivery {
        kind: DeliveryFailureKind,
        message: String,
    },
}

/// Why a delivery was rejected, as a value rather than as English prose.
///
/// Two delivery failures are recoverable by the worker itself -- it can commit
/// what it left uncommitted, or report the text it produced when there is
/// nothing new to deliver -- so the caller has to tell them apart. Matching on
/// message substrings made that decision depend on the exact wording of a
/// `WorktreeError`'s `Display`, which meant a reworded error silently disabled
/// the retry. The kind is the contract; the message stays for humans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryFailureKind {
    /// The child left uncommitted or untracked files in its worktree.
    DirtyWorktree,
    /// The child produced no commit beyond its recorded base.
    NoCommitsBeyondBase,
    /// Any other delivery failure, which the worker cannot repair itself.
    Other,
}

impl WorkerError {
    /// Builds a delivery failure of a known kind.
    pub fn delivery(kind: DeliveryFailureKind, message: impl Into<String>) -> Self {
        WorkerError::Delivery {
            kind,
            message: message.into(),
        }
    }

    /// Whether the delivery failed because the worktree still had changes.
    pub fn is_dirty_delivery(&self) -> bool {
        matches!(
            self,
            WorkerError::Delivery {
                kind: DeliveryFailureKind::DirtyWorktree,
                ..
            }
        )
    }

    /// Whether the delivery failed because there was nothing to deliver.
    pub fn is_empty_delivery(&self) -> bool {
        matches!(
            self,
            WorkerError::Delivery {
                kind: DeliveryFailureKind::NoCommitsBeyondBase,
                ..
            }
        )
    }
}

/// Everything the daemon needs to place a task's work and read its result.
///
/// This used to be two traits: a *provider* (resolve a workspace) and a
/// *registry* (remember a parent-prepared one). They were always implemented by
/// the same object and injected through the same factory hook, so the split only
/// produced pairs of near-identical accessors and two `Arc`s to keep in sync.
/// One trait with defaulted optional operations says the same thing without the
/// duplication: a service that cannot observe workdirs or inspect deliveries
/// simply keeps the refusals.
pub trait WorkerWorkspaceService: Send + Sync {
    fn in_place_workspace(
        &self,
        root_session_id: &RootSessionId,
        task_id: &TaskId,
        attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError>;

    /// Resolves the workspace a coding task runs in, from the workdir its parent
    /// prepared. The service looks the path up; it never creates a directory.
    fn workspace_in(
        &self,
        task_id: &TaskId,
        workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError>;

    /// Supplies the in-place execution root for a read-only task. `parent` is
    /// the nearest ancestor workspace, when one exists. The default cannot
    /// invent a path and therefore fails.
    fn read_only_workspace(
        &self,
        _parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup(
            "workspace service does not support read-only tasks".into(),
        ))
    }

    /// Remembers a workspace so a later lookup resolves the same lease.
    fn register_prepared(&self, _workspace: &WorkerWorkspace) {}

    /// Returns the workspace for `workdir`, when one was prepared.
    fn prepared_workspace_for_workdir(
        &self,
        _workdir: &std::path::Path,
    ) -> Option<WorkerWorkspace> {
        None
    }

    /// Observes a parent-prepared workdir, records it, and returns its position.
    ///
    /// The parent prepares the directory itself (`git worktree add`); the daemon
    /// only observes it. A workdir the service cannot accept (missing, or not
    /// inside a git worktree) is refused.
    fn observe_workdir(&self, _workdir: &std::path::Path) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup(
            "workspace service cannot observe a workdir".into(),
        ))
    }

    /// Reads a workspace's delivery, probing its directory rather than a
    /// daemon-managed worktree. The facts a delivery carries (head, branch,
    /// cleanliness) all come from the workdir itself.
    fn inspect_delivery(
        &self,
        _workspace: &WorkerWorkspace,
    ) -> Result<DeliveryReport, WorkerError> {
        Err(WorkerError::delivery(
            DeliveryFailureKind::Other,
            "workspace service cannot inspect deliveries",
        ))
    }
}

/// Constructs an application-specific `Agent` worker without making core
/// depend on the CLI, provider bootstrap, or tool registry construction.
pub trait AgentWorkerFactory: Send + Sync {
    /// Inspection-only daemon instances deliberately use an unavailable
    /// factory, so they must retain queued tasks without starting them.
    fn is_available(&self) -> bool {
        true
    }

    /// A stable, non-secret provider/API-key profile identifier used for
    /// daemon-wide LLM admission. Factories without one opt out of LLM gates.
    fn provider_profile_id(&self) -> Option<String> {
        None
    }

    /// Resident subagent capacity this factory's runtime should admit. A factory
    /// that does not care inherits the shared default.
    ///
    /// The literal mirrors `yi_agent_runtime::config::RESIDENT_SUBAGENTS_DEFAULT`;
    /// core must not depend on the runtime crate, so the two cannot be shared.
    fn max_resident_subagents(&self) -> u16 {
        64
    }

    /// How many non-terminal direct children one task may own. Mirrors
    /// `crate::subagent::supervisor::MAX_DIRECT_CHILDREN`; a factory that does
    /// not override it inherits that default.
    fn max_direct_children(&self) -> usize {
        crate::subagent::supervisor::MAX_DIRECT_CHILDREN
    }

    /// Live replacement for the two capacities above, when the application
    /// wires runtime settings into its factory.
    ///
    /// Defaulting to `None` keeps the static methods authoritative, so every
    /// pre-existing factory and test keeps compiling and behaving as before.
    /// The store reads this inside its actual admission path; it must not be
    /// polled to derive a long-lived copy.
    fn live_admission_limits(&self) -> Option<Arc<dyn AdmissionLimitsSource>> {
        None
    }

    /// Configured subagent wall-clock / wind-down budget.
    ///
    /// The coordinator reads this when it is opened and stamps the resolved
    /// per-attempt limits at spawn time, so a subagent's timeout does not
    /// depend on a per-tick re-read. Factories that do not override it keep
    /// the built-in default policy (2700s wall clock, 300s wind-down).
    fn subagent_timeout_policy(&self) -> crate::live_settings::SubagentTimeoutPolicy {
        crate::live_settings::SubagentTimeoutPolicy::default()
    }

    /// The application's workspace service, when it has one. It both places
    /// work and resolves a parent-chosen workdir to its workspace.
    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceService>> {
        None
    }

    /// Builds the Git workspace service for one application root attachment.
    /// The daemon invokes this with the client-resolved project workspace rather
    /// than its own startup directory, so concurrent projects stay isolated.
    fn workspace_service_for_project(
        &self,
        _workspace: &std::path::Path,
    ) -> Option<Arc<dyn WorkerWorkspaceService>> {
        self.default_workspace_service()
    }

    /// Verifies that a client reattaching an existing root belongs to the
    /// repository that owns its persisted workspace.
    fn project_workspace_matches(
        &self,
        _workspace: &std::path::Path,
        _recorded: &WorkerWorkspace,
    ) -> bool {
        true
    }

    /// Supplies the facts that must survive an interrupted worker attempt.
    /// Factories without a workspace deliberately return explicit absence,
    /// which turns a later recovery attempt into a conflict instead of a
    /// replay from an unknown base.
    fn recovery_context(&self) -> WorkerRecoveryContext {
        WorkerRecoveryContext::default()
    }

    fn recovery_context_for(&self, _request: &WorkerStart) -> WorkerRecoveryContext {
        self.recovery_context()
    }

    /// Inspects durable recovery evidence without constructing an Agent,
    /// provider turn, or ordinary worker tool set.
    fn preflight_recovery(
        &self,
        _request: WorkerRecoveryPreflight,
    ) -> WorkerRecoveryPreflightResult {
        WorkerRecoveryPreflightResult::Conflict(
            "worker factory cannot attest deterministic recovery state".into(),
        )
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>>;

    /// Lets the runtime attach per-provider-turn admission without making
    /// ordinary factories or core task ownership depend on a store type.
    fn start_with_provider_turn_gate(
        &self,
        request: WorkerStart,
        _gate: Option<Arc<dyn ProviderTurnGate>>,
    ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        self.start(request)
    }
}

#[cfg(test)]
mod stop_confirmation_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// A worker that reports a terminal state about itself must not thereby prove
    /// that its thread stopped. This is the failure the temporary `cancelled`
    /// servant helper in the settle-race tests was introduced to catch.
    #[test]
    fn a_terminal_report_is_not_stop_evidence() {
        let handle = WorkerHandle::new(CancellationToken::new());
        handle.report_completed("done");
        handle.report_paused();
        handle.report_cancelled();
        handle.report_failure("boom");
        assert!(
            !handle.execution_stopped(),
            "a self-reported terminal state says nothing about the thread"
        );
    }

    /// `WorkerWatchdogEvent` is an in-process hand-off, not a wire type: it has
    /// no serde representation anywhere in the workspace. The
    /// contract that *does* exist is reporter → `take_watchdog_events`, and the
    /// retry payload must survive it intact so a later persistence step can
    /// read the root cause instead of a bare counter bump.
    #[test]
    fn provider_retry_watchdog_event_carries_its_last_error_through_the_reporter() {
        let handle = WorkerHandle::new(CancellationToken::new());
        handle.report_provider_retry(Some("429 too many requests".into()));
        handle.report_provider_retry(None);

        assert_eq!(
            handle.take_watchdog_events(),
            vec![
                WorkerWatchdogEvent::ProviderRetry {
                    last_error: Some("429 too many requests".into())
                },
                WorkerWatchdogEvent::ProviderRetry { last_error: None },
            ],
            "the reported payload must be the payload the supervisor drains"
        );
        assert!(
            handle.take_watchdog_events().is_empty(),
            "draining must not leave the event behind"
        );
    }

    /// The default is "no evidence", not "stopped": assuming stopped would free a
    /// running lease.
    #[test]
    fn a_fresh_handle_has_no_stop_evidence() {
        let handle = WorkerHandle::new(CancellationToken::new());
        assert!(!handle.execution_stopped());
    }

    /// The proof only flips after the real join returns, so a live thread can
    /// never be reported as stopped.
    #[test]
    fn the_join_observer_proves_the_stop() {
        let (witness, confirmation) = StopWitness::pair();
        let handle = WorkerHandle::new(CancellationToken::new()).with_confirmation(confirmation);

        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            // Stay alive until the test allows the join to complete.
            let _ = stop_rx.recv();
        });
        let observer = std::thread::spawn(move || {
            let _ = worker.join();
            witness.mark_joined();
            let _ = done_tx.send(());
        });

        assert!(
            !handle.execution_stopped(),
            "the thread is still running, so the handle must not claim a stop"
        );
        stop_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        observer.join().unwrap();
        assert!(
            handle.execution_stopped(),
            "after the join, the stop is proven"
        );
    }

    /// A panicking worker still stops: the thread unwinds and the observer's join
    /// returns. Treating a panic as "not stopped" would leak its lease forever.
    #[test]
    fn a_panicking_worker_still_proves_its_stop() {
        let (witness, confirmation) = StopWitness::pair();
        let handle = WorkerHandle::new(CancellationToken::new()).with_confirmation(confirmation);

        let worker = std::thread::spawn(|| panic!("worker exploded"));
        let observer = std::thread::spawn(move || {
            assert!(worker.join().is_err(), "the panic surfaces as a join error");
            witness.mark_joined();
        });
        observer.join().unwrap();
        assert!(handle.execution_stopped());
    }

    /// A join alone is not enough when tools may still hold process groups.
    ///
    /// The join proves the task's own thread ended. A shell that forked a
    /// background job ends with it while the job keeps running, so a lease released
    /// on the join alone would free work that is still happening.
    #[test]
    fn task_join_without_tool_group_exit_retains_execution_lease() {
        let (witness, confirmation) = StopWitness::pair();
        let group_stopped = Arc::new(AtomicBool::new(false));
        let gate_flag = Arc::clone(&group_stopped);
        let gated =
            confirmation.also_requiring(Arc::new(move || gate_flag.load(Ordering::Acquire)));

        witness.mark_joined();
        assert!(
            !gated.is_stopped(),
            "the task joined, but its tool groups have not been observed stopped"
        );

        group_stopped.store(true, Ordering::Release);
        assert!(
            gated.is_stopped(),
            "both facts now hold: the task joined and its groups drained"
        );
    }

    /// Installing a gate must not erase a stop that already happened, and every
    /// gate must hold -- a later one cannot overrule an earlier one.
    #[test]
    fn gates_compose_and_never_mask_an_earlier_stop() {
        let (witness, confirmation) = StopWitness::pair();
        witness.mark_joined();

        let first = Arc::new(AtomicBool::new(true));
        let second = Arc::new(AtomicBool::new(false));
        let first_flag = Arc::clone(&first);
        let second_flag = Arc::clone(&second);
        let gated = confirmation
            .also_requiring(Arc::new(move || first_flag.load(Ordering::Acquire)))
            .also_requiring(Arc::new(move || second_flag.load(Ordering::Acquire)));

        assert!(!gated.is_stopped(), "the second gate is still closed");
        second.store(true, Ordering::Release);
        assert!(gated.is_stopped(), "the already-satisfied join is not lost");
        first.store(false, Ordering::Release);
        assert!(
            !gated.is_stopped(),
            "reopening an earlier gate closes the confirmation again"
        );
    }

    /// Factories that never wired live admission inherit a hard `None`, so the
    /// runtime keeps using the static capacities instead of guessing.
    #[test]
    fn worker_factory_defaults_to_no_live_admission_limits() {
        struct StaticFactory;
        impl AgentWorkerFactory for StaticFactory {
            fn start(
                &self,
                request: WorkerStart,
            ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
                Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
            }
        }

        assert!(StaticFactory.live_admission_limits().is_none());
    }

    /// A wiring factory must be able to hand core a source without changing any
    /// other factory method, and the source must stay observable as an `Arc`.
    #[tokio::test]
    async fn worker_factory_can_expose_a_live_admission_limits_source() {
        struct Limits {
            value: std::sync::Mutex<crate::live_settings::AdmissionLimits>,
            changed: watch::Sender<u64>,
        }
        impl crate::live_settings::AdmissionLimitsSource for Limits {
            fn snapshot(
                &self,
            ) -> Result<
                crate::live_settings::AdmissionLimits,
                crate::live_settings::LiveSettingsError,
            > {
                Ok(*self.value.lock().unwrap())
            }
            fn subscribe(&self) -> watch::Receiver<u64> {
                self.changed.subscribe()
            }
        }

        struct LiveFactory(Arc<Limits>);
        impl AgentWorkerFactory for LiveFactory {
            fn start(
                &self,
                request: WorkerStart,
            ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
                Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
            }
            fn live_admission_limits(
                &self,
            ) -> Option<Arc<dyn crate::live_settings::AdmissionLimitsSource>> {
                Some(self.0.clone())
            }
        }

        let (changed, _keepalive) = watch::channel(0);
        let limits = Arc::new(Limits {
            value: std::sync::Mutex::new(crate::live_settings::AdmissionLimits {
                direct_children: 2,
                resident_subagents: 3,
            }),
            changed,
        });
        let factory = LiveFactory(limits.clone());
        let source = factory.live_admission_limits().expect("source is wired");
        assert_eq!(source.snapshot().unwrap().direct_children, 2);

        let mut woken = source.subscribe();
        *limits.value.lock().unwrap() = crate::live_settings::AdmissionLimits {
            direct_children: 1,
            resident_subagents: 3,
        };
        limits.changed.send(1).unwrap();
        woken.changed().await.unwrap();
        assert_eq!(source.snapshot().unwrap().direct_children, 1);
        assert_eq!(
            factory.max_direct_children(),
            crate::subagent::supervisor::MAX_DIRECT_CHILDREN
        );
    }

    /// `never` is the sentinel for a lost observer; it must not read as stopped.
    #[test]
    fn a_lost_observer_never_confirms() {
        let confirmation = StopConfirmation::never();
        assert!(!confirmation.is_stopped());
        let handle = WorkerHandle::new(CancellationToken::new()).with_confirmation(confirmation);
        assert!(!handle.execution_stopped());
    }

    #[test]
    fn delivery_failure_kind_dirty_worktree_answers_only_the_dirty_matcher() {
        let error = WorkerError::delivery(DeliveryFailureKind::DirtyWorktree, "msg");
        assert!(error.is_dirty_delivery());
        assert!(!error.is_empty_delivery());
        assert_eq!(error.to_string(), "delivery error: msg");
    }

    #[test]
    fn delivery_failure_kind_no_commits_beyond_base_answers_only_the_empty_matcher() {
        let error = WorkerError::delivery(DeliveryFailureKind::NoCommitsBeyondBase, "msg");
        assert!(error.is_empty_delivery());
        assert!(!error.is_dirty_delivery());
        assert_eq!(error.to_string(), "delivery error: msg");
    }

    #[test]
    fn delivery_failure_kind_other_answers_neither_matcher() {
        let error = WorkerError::delivery(DeliveryFailureKind::Other, "msg");
        assert!(!error.is_dirty_delivery());
        assert!(!error.is_empty_delivery());
        assert_eq!(error.to_string(), "delivery error: msg");
    }

    /// The kind serializes as snake_case; that spelling is pinned for wire
    /// stability, so a rename cannot silently break already-serialized rows.
    #[test]
    fn delivery_failure_kind_serializes_as_snake_case() {
        let rendered = serde_json::to_string(&[
            DeliveryFailureKind::DirtyWorktree,
            DeliveryFailureKind::NoCommitsBeyondBase,
            DeliveryFailureKind::Other,
        ])
        .expect("plain enum serializes");
        assert_eq!(
            rendered,
            r#"["dirty_worktree","no_commits_beyond_base","other"]"#
        );
    }
}
