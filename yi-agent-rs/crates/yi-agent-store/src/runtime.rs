//! Process-local ownership of subagent supervisors and application workers.

pub(crate) mod foreground;
pub mod session_delegation;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Timelike, Utc};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use uuid::Uuid;
use yi_agent_core::Message;
use yi_agent_core::ProviderTurnGate;
use yi_agent_core::subagent::mailbox::MailboxMessage;
use yi_agent_core::subagent::scheduler::{
    AdmissionCursor, AdmissionPriority, LeaseId, LeaseMode, ResourceCoordinator, ResourceRequest,
    ResourceScope,
};
use yi_agent_core::subagent::supervisor::{
    AgentSupervisor, CompletedChildReport, SpawnError, WaitMode, WaitOutcome, WorkerStartError,
};
use yi_agent_core::subagent::supervisor::{TerminalKind, classify_terminal};
use yi_agent_core::subagent::task::{
    AgentTask, AttemptId, BlockReason, BudgetKind, CancelReason, ChildWriteMode, DeliveryReport,
    MessageId, PauseReason, PermissionDecision, PermissionRequestId, RecoveryEvidence,
    RootSessionId, TaskFailure, TaskId, TaskRole, TaskState, TimeoutKind,
    WatchdogEvidence as CoreWatchdogEvidence, WorkspaceLeaseId,
};
use yi_agent_core::subagent::trace::TraceFact;
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, StopConfirmation, WorkerError, WorkerHandle, WorkerRecoveryContext,
    WorkerRecoveryPreflight, WorkerRecoveryPreflightResult, WorkerStart, WorkerWatchdogEvent,
    WorkerWorkspace,
};

use crate::lifecycle::{ExitReason, RootId, RuntimeClients};
use crate::repository::{
    RepositoryError, RuntimeEvent, RuntimeRepository, ScheduleOccurrenceResult, WatchdogEvidence,
    WatchdogTerminal,
};
use crate::schedule::{MissedRunPolicy, WatchdogOutcome, WatchdogTokenDelta, evaluate_watchdog};
use crate::terminal::text_completion_report;

/// How many confirmed stop records a coordinator keeps before pruning the
/// oldest. Bounded so a daemon opening thousands of sessions does not grow.
const MAX_REMEMBERED_STOPS: usize = 1024;

/// How long a reconcile pass waits for join observers to publish their proofs
/// before returning with the lease still held.
const STOP_CONFIRMATION_GRACE: Duration = Duration::from_millis(250);
/// How long a recovery confirmation stays valid.
///
/// Short: the confirmation is for a specific frozen set, and a long-lived token would
/// let a host commit a recovery against a conversation that has moved on since.
const FOREGROUND_CONFIRMATION_WINDOW: Duration = Duration::from_secs(60);

/// The largest fork payload a daemon accepts when `YI_AGENT_FORK_MAX_BYTES` is
/// absent or unparsable.
const DEFAULT_FORK_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Overrides `DEFAULT_FORK_MAX_BYTES` for one daemon process.
const FORK_MAX_BYTES_ENV: &str = "YI_AGENT_FORK_MAX_BYTES";

/// How long an in-flight fork upload may wait before the daemon's sweep
/// reclaims it. A client that crashes between `BeginForkUpload` and its final
/// chunk would otherwise pin the upload's memory until the daemon restarts;
/// `AbortForkUpload` only helps a client that is still alive to send it.
/// A minute is far longer than the seconds a real upload takes, yet short
/// enough that an abandoned one is not a leak.
pub const FORK_UPLOAD_TTL: Duration = Duration::from_secs(60);

/// A root session created to run a single objective autonomously in its own
/// worktree. Generic on purpose: nothing here knows what the objective is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutonomousSession {
    pub session_id: RootSessionId,
    pub root_task_id: TaskId,
}

/// Who an application-root attach is owned by, as the guardian's authority allows.
///
/// The three cases are kept distinct rather than collapsed into
/// `Option<RootAuthorization>`, because they differ in more than "did a capability
/// resolve": an unmanaged daemon must keep attributing the root to the request's
/// own key, a conversation root takes its owner *from* the verified binding, and a
/// project attach takes its owner from the client it named. Folding the last two
/// together would let a project attach mint an `authorized_root` it never received,
/// which is the "name the root you were not granted" confusion this gate refuses.
#[derive(Debug, Clone)]
pub(crate) enum AttachOwner {
    /// No guardian: the key is the owner, unchanged from the embedded path.
    Unmanaged,
    /// The key was a capability this daemon's guardian minted for one conversation.
    Authorized(Box<yi_agent_lifecycle::types::RootAuthorization>),
    /// A project attach by a client the guardian authorized, carrying no capability.
    Project(String),
}

impl AttachOwner {
    /// The client this root is owned by.
    fn client(&self, idempotency_key: &str) -> String {
        match self {
            Self::Unmanaged => idempotency_key.to_string(),
            Self::Authorized(authorization) => authorization.client_run_id.clone(),
            Self::Project(client) => client.clone(),
        }
    }

    /// The root this attach was authorized for, when the guardian named one.
    ///
    /// `None` for a project attach: it was authorized as a *connection*, not for a
    /// particular root, so the daemon still chooses the root id.
    fn authorized_root(&self) -> Option<&yi_agent_lifecycle::types::RootAuthorization> {
        match self {
            Self::Authorized(authorization) => Some(authorization.as_ref()),
            Self::Unmanaged | Self::Project(_) => None,
        }
    }
}

#[derive(Debug, Error)]
pub enum RuntimeCoordinatorError {
    #[error(transparent)]
    Repository(#[from] RepositoryError),
    #[error(
        "controlled recovery persistence failed after acknowledgement error: acknowledgement={acknowledgement}; cleanup={cleanup:?}; recovery={recovery:?}"
    )]
    ControlledRecoveryPersistence {
        acknowledgement: String,
        cleanup: Option<String>,
        recovery: Option<String>,
    },
    #[error("session does not exist: {0}")]
    SessionNotFound(RootSessionId),
    #[error("supervisor error: {0}")]
    Supervisor(String),
    #[error("authority denied: {0}")]
    AuthorityDenied(String),
    #[error("session delegation refused ({code:?}): {reason}")]
    SessionDelegation {
        code: yi_agent_lifecycle::session_delegation::SessionFailureCode,
        reason: String,
    },
    #[error(transparent)]
    Spawn(#[from] SpawnError),
    #[error("a settled parent task (state: {state}) cannot spawn descendants")]
    ParentSettled { state: String },
    #[error("global resident subagent capacity is exhausted")]
    ResidentCapacityExhausted,
    #[error("global queued subagent capacity is exhausted")]
    QueueCapacityExceeded,
    /// The live settings source failed while admitting.
    ///
    /// A settings read failure must stop *this* admission only: it is a
    /// controlled refusal, never a reason to tear down a running worker or a
    /// silently different limit. The code is stable and carries no values.
    #[error("runtime settings unavailable for admission: {code}")]
    LiveSettings { code: &'static str },
    #[error("runtime root rejects new work: {0}")]
    AdmissionClosed(String),
    #[error("the release could not prove that {outstanding} execution(s) under {roots:?} stopped")]
    StopUnproven {
        outstanding: usize,
        roots: Vec<RootId>,
    },
    #[error("runtime is draining and rejects new admissions")]
    Draining,
    #[error("fork payload of {total} bytes exceeds the {max}-byte limit")]
    ForkTooLarge { total: u64, max: u64 },
    #[error("fork upload rejected: {0}")]
    ForkUpload(String),
    #[error(
        "{prefix}{reason} at {workdir}",
        prefix = CODING_REQUIRES_GIT_PREFIX,
        reason = reason.as_str(),
        workdir = workdir.display()
    )]
    CodingRequiresGit {
        workdir: PathBuf,
        reason: CodingRequiresGitReason,
    },
}

/// Stable wire prefix for "a coding child needs a git worktree with a HEAD".
///
/// The daemon cannot hand the model a JSON object through `IpcResponse::Error`
/// without changing the protocol, so the rejection carries this prefix and the
/// tool layer rebuilds the structured payload from it. One definition, one test.
pub const CODING_REQUIRES_GIT_PREFIX: &str = "coding_requires_git:";

/// Which git precondition a coding spawn failed.
///
/// Kept apart so the remedy can omit `git init` for a repository that exists but
/// has no commit: telling a user to re-initialize would be both wrong and
/// destructive-sounding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodingRequiresGitReason {
    /// The directory is not inside any git repository.
    NotARepository,
    /// The repository exists but has no commit, so `rev-parse HEAD` fails and
    /// there is no base the runtime could recover into.
    NoInitialCommit,
}

impl CodingRequiresGitReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotARepository => "not_a_repository",
            Self::NoInitialCommit => "no_initial_commit",
        }
    }
}

/// The `kind` column for a trace fact.
///
/// The store holds no trace vocabulary of its own: the serialized fact is the
/// whole payload, and this tag names the row for readers that index by kind
/// instead of parsing every JSON body. The payload repeats the tag inside
/// `"type"`, which is harmless and expected.
fn trace_fact_kind(fact: &TraceFact) -> &'static str {
    match fact {
        TraceFact::AssistantText { .. } => "assistant_text",
        TraceFact::ToolCall { .. } => "tool_call",
        TraceFact::ToolResult { .. } => "tool_result",
        TraceFact::StateNote { .. } => "state_note",
    }
}

/// Takes a lock even if the mutex is poisoned.
///
/// Poisoning means "a thread panicked while holding this guard", not "the data
/// is corrupt". Every critical section here is a short read-or-mutate on a plain
/// map or table that the panic had not finished changing, so a poisoned guard is
/// recoverable: refusing to continue turns one panicking worker into a daemon
/// where every later call panics on the same lock.
///
/// `unwrap_or_else` rather than `unwrap_or_default`: the latter would silently
/// return a fresh guard if `lock()` ever grew a second failure mode.
pub(crate) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| {
        tracing::warn!("recovering a poisoned runtime coordinator mutex");
        poisoned.into_inner()
    })
}

#[cfg(test)]
mod lock_unpoisoned_tests {
    use super::*;

    /// A panic elsewhere must not turn every later coordinator call into a panic.
    ///
    /// Mutex poisoning is the only way a single failed thread can keep failing
    /// work it never touched: the guard is "poisoned" because a panic unwound
    /// while it was held, and every subsequent `lock()` returns `Err` for a
    /// critical section whose data is still intact.
    #[test]
    fn a_poisoned_mutex_is_recoverable() {
        let mutex = std::sync::Arc::new(Mutex::new(7u32));
        let poisoner = std::sync::Arc::clone(&mutex);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock().unwrap();
            panic!("a worker panicked while holding the guard");
        })
        .join();
        assert!(mutex.lock().is_err(), "precondition: the mutex is poisoned");

        assert_eq!(
            *lock_unpoisoned(&mutex),
            7,
            "the data written before the panic must still be reachable"
        );
        // And it keeps working: the guard must not leave it poisoned forever.
        *lock_unpoisoned(&mutex) = 8;
        assert_eq!(*lock_unpoisoned(&mutex), 8);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RuntimeStopOptions {
    pub grace: Duration,
}

impl Default for RuntimeStopOptions {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeStopSummary {
    pub paused: usize,
    pub recovery_required: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedApplicationRoot {
    pub session_id: RootSessionId,
    pub root_task_id: TaskId,
    pub message_capability: String,
    pub workspace: WorkerWorkspace,
}

/// One in-flight fork payload. Bytes arrive base64-encoded, one chunk per
/// request, and are only decoded once the expected length has arrived.
///
/// The token is the only handle a caller holds, so the session and caller are
/// recorded here and re-checked on take: a token leaked to another tenant
/// cannot claim the conversation.
struct ForkUpload {
    session_id: RootSessionId,
    caller_task_id: TaskId,
    expected_bytes: u64,
    next_seq: u64,
    received: Vec<u8>,
    /// When the minute-tick sweep may reclaim this upload. Set once at
    /// `begin_fork_upload`; an upload that is abandoned (its client never
    /// finishes or aborts) is dropped by `prune_expired_fork_uploads`.
    deadline: Instant,
}

/// Owns all supervisor instances and their worker handles for one daemon.
///
/// The coordinator deliberately receives a factory instead of constructing an
/// `Agent`: provider and tool bootstrapping remain an application concern.
pub struct RuntimeCoordinator {
    repository: Arc<Mutex<RuntimeRepository>>,
    factory: Arc<dyn AgentWorkerFactory>,
    workspace_service: Option<Arc<dyn yi_agent_core::subagent::worker::WorkerWorkspaceProvider>>,
    application_root_workspace_services: Mutex<
        HashMap<RootSessionId, Arc<dyn yi_agent_core::subagent::worker::WorkerWorkspaceProvider>>,
    >,
    supervisors: Mutex<HashMap<RootSessionId, Arc<AsyncMutex<AgentSupervisor>>>>,
    resident_tasks: Mutex<HashSet<TaskId>>,
    resident_leases: Mutex<HashMap<TaskId, LeaseId>>,
    resident_waiting: Mutex<HashSet<TaskId>>,
    resource_coordinator: Arc<Mutex<ResourceCoordinator>>,
    provider_turn_admissions: Option<Arc<ProviderTurnAdmissions>>,
    provider_profile_id: Option<String>,
    recovery_contexts: Mutex<HashMap<TaskId, RecoveryContext>>,
    /// Where a task last ran, remembered for as long as the coordinator lives.
    /// Nothing durable owns it: this replaces the retired `task_workspaces` row.
    task_positions: Mutex<HashMap<TaskId, WorkerWorkspace>>,
    application_root_attach_lock: Mutex<()>,
    /// In-flight fork payloads, keyed by their opaque upload token. Nothing
    /// durable owns them: an abandoned upload simply vanishes with the process.
    fork_uploads: Mutex<HashMap<String, ForkUpload>>,
    fork_max_bytes: u64,
    /// Direct-child limit inherited by every supervisor this coordinator creates.
    max_direct_children: usize,
    /// The factory's live admission source, when the host wired runtime settings.
    ///
    /// Read inside the actual admission paths below, never sampled into a
    /// long-lived copy: a save must reach the next admission, not the next
    /// process. `None` keeps the two static fields authoritative, so every
    /// factory that does not opt in behaves exactly as before.
    live_admission: Option<Arc<dyn yi_agent_core::live_settings::AdmissionLimitsSource>>,
    /// The factory's static resident capacity, kept so the live-source-absent
    /// path can answer without locking the resource coordinator (which the
    /// resident admission path already holds when it asks).
    static_resident_capacity: u16,
    draining: AtomicBool,
    /// Stop proofs taken off worker handles, kept after the supervisor drops the
    /// handle on a terminal transition.
    ///
    /// The handle itself disappears exactly when the task goes terminal, which is
    /// the moment a caller would ask whether the execution really stopped, so the
    /// read side has to outlive it. Entries are removed when the stop is
    /// confirmed and recorded.
    pending_stops: Mutex<HashMap<TaskId, PendingStop>>,
    /// Root ownership and admission, in the daemon's own generation vocabulary.
    ///
    /// Plain state, deliberately not a second lock: it is only ever mutated
    /// through this coordinator's serialized entry points, which is what makes
    /// "check the lease, then spawn" atomic against a concurrent release.
    clients: Mutex<RuntimeClients>,
    /// Permits for committed children whose factory has not been reached yet.
    ///
    /// The permit is the right to start user code for one task. It is parked here
    /// between the commit and the factory call because those happen in different
    /// functions, and it is taken out exactly once (`remove`), so the permission
    /// cannot be reused for a second start.
    foreground_starting: Mutex<HashMap<TaskId, crate::runtime::foreground::StartingPermit>>,
    /// The commit gate: "check admission, register the starting execution, write the
    /// child and its owner" is one step.
    ///
    /// Lock order is supervisor -> commit gate -> clients -> repository, and nothing
    /// inside the gate may await: a network wait or a worker join held here would make
    /// every release wait for unrelated work. The gate exits because the previous
    /// shape read admission, dropped the lock, and wrote -- a release landing in that
    /// window was followed by a child nobody owned and no slot to stop.
    foreground_commit_gate: Arc<crate::runtime::foreground::ForegroundCommitGate>,
    generation: String,
    /// Monotonic ordinal for pending-stop entries, so old confirmed records can
    /// be pruned instead of accumulating for the daemon's whole life.
    stop_sequence: AtomicU64,
    /// The daemon's end of the guardian's private authority bridge.
    ///
    /// Owned here rather than by the socket loop because a bind has to validate against
    /// the same table the install wrote: two copies would let "authorized" and
    /// "bindable" disagree. Lock order is bridge -> repository, never the reverse.
    foreground_bridge: Mutex<crate::ipc::ForegroundBridge>,
    /// Whether the foreground lifecycle semantics are on for this coordinator.
    ///
    /// Production entry points pass `Disabled` until the whole closed loop exists, so a
    /// wire client cannot reach the new admission rules early. Bind refuses with
    /// `admission_closed` in that mode rather than pretending to succeed.
    foreground_activation: crate::foreground::ForegroundActivation,
    /// Confirmation tokens for prepared recoveries, held only in memory.
    ///
    /// A token that could be read back from a row would let a restarted daemon honour
    /// a confirmation the user granted to a process that no longer exists. Keeping it
    /// in memory means a restart makes the host confirm again, which is the honest
    /// reading of "the confirmation was for that daemon".
    foreground_confirmations: Mutex<HashMap<String, PreparedRecovery>>,
    /// The narrow driver capability of each root, held only in memory.
    ///
    /// The secret never reaches a row: a process that could read it back would inherit
    /// the rights of a driver that is gone. A restart therefore issues a new secret on
    /// the next bind, which is exactly what "the driver reconnects" means.
    foreground_drivers: Mutex<HashMap<String, LiveDriver>>,
    /// Who may attach a root, when a guardian is watching.
    ///
    /// `Unmanaged` by default, and that default is the compatibility contract: a
    /// daemon started by `daemon serve` or embedded in the CLI has no guardian to
    /// vouch for anyone, and its attach behaviour must not change. A managed
    /// daemon swaps in the verifier its launcher filled.
    attach_authority: Mutex<yi_agent_lifecycle::authorization::AttachAuthority>,
    /// The guardian's authorization ledger, when this daemon is managed.
    ///
    /// `None` is the unmanaged daemon: no guardian, so nobody can be resolved and
    /// nothing is gated. `Some` holds a *verifier*, not a signer -- it can only
    /// accept capabilities the guardian actually minted.
    managed_authorizations: Mutex<Option<yi_agent_lifecycle::authorization::AuthorizationLedger>>,
    /// Live session-container bindings and open turns, in memory only.
    session_delegation: crate::runtime::session_delegation::State,
    /// Whether a container write must name an open turn.
    ///
    /// Off until the hosts that mint turns are shipped (plan Task 11). While it is
    /// off, every new route is additive and an old host keeps working; turning it
    /// on without a host that prepares would refuse its own first write.
    session_delegation_enforced: AtomicBool,
}

/// A driver capability the daemon issued and has not revoked.
/// One prepared recovery, waiting for the host's confirmation.
#[derive(Clone)]
struct PreparedRecovery {
    fence: yi_agent_lifecycle::foreground::ForegroundFence,
    fingerprint: String,
    impact_version: u64,
    token: String,
    expires_at: Instant,
}

/// The in-memory key for one recovery operation of one root.
fn key_of(root_id: &str, operation: &str) -> String {
    format!("{root_id}\u{1f}{operation}")
}

/// The wire code for one coordinator failure, as the private bridge carries it.
///
/// Whitelisted mapping rather than `Display`: the bridge crosses a process boundary,
/// and error text has leaked paths before. A `Repository(Foreground)` keeps the exact
/// code the store produced; everything else collapses to `CorruptBinding`, which is
/// what "the daemon could not do this and the caller must not retry blindly" means.
fn foreground_code_of(
    error: &RuntimeCoordinatorError,
) -> yi_agent_lifecycle::foreground::ForegroundErrorCode {
    use yi_agent_lifecycle::foreground::ForegroundErrorCode;
    match error {
        RuntimeCoordinatorError::Repository(RepositoryError::Foreground(foreground)) => {
            crate::ipc::foreground_failure_code(foreground)
        }
        RuntimeCoordinatorError::AuthorityDenied(_) => ForegroundErrorCode::AuthorityDenied,
        RuntimeCoordinatorError::AdmissionClosed(_) => ForegroundErrorCode::AdmissionClosed,
        RuntimeCoordinatorError::Repository(RepositoryError::TaskNotFound { .. }) => {
            ForegroundErrorCode::RecoveryAuthorityMissing
        }
        _ => ForegroundErrorCode::CorruptBinding,
    }
}

struct LiveDriver {
    driver_epoch: u64,
    binding_epoch: u64,
    /// The owner that was authorized when this driver bound.
    ///
    /// Kept so a release can drop exactly this owner's drivers without a repository
    /// read: the bind already validated the owner, and re-reading it later would let a
    /// re-bind between the two steps look like the same driver.
    owner: String,
    /// The bind operation that minted this capability.
    ///
    /// A caller that retries `bind` after losing the response must get the *same* secret
    /// back, not a fresh one: minting again would revoke the capability the first answer
    /// already delivered, and the caller has no way to know which copy is live.
    operation_id: String,
    capability: String,
}

/// A task whose terminal state is durable but whose execution is not yet proven
/// gone, together with everything needed to record the stop when it is.
struct PendingStop {
    attempt: String,
    confirmation: StopConfirmation,
    abnormal: bool,
    /// Set once the lease has actually been released for this stop.
    released: bool,
    /// Insertion order, used to prune old confirmed entries in a long-lived daemon.
    sequence: u64,
}

struct WorkspaceAssignedFactory<'a> {
    inner: &'a dyn AgentWorkerFactory,
    workspace: WorkerWorkspace,
}

impl AgentWorkerFactory for WorkspaceAssignedFactory<'_> {
    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn provider_profile_id(&self) -> Option<String> {
        self.inner.provider_profile_id()
    }

    fn recovery_context(&self) -> WorkerRecoveryContext {
        self.inner.recovery_context()
    }

    fn recovery_context_for(&self, request: &WorkerStart) -> WorkerRecoveryContext {
        self.inner.recovery_context_for(request)
    }

    fn preflight_recovery(
        &self,
        request: WorkerRecoveryPreflight,
    ) -> WorkerRecoveryPreflightResult {
        self.inner.preflight_recovery(request)
    }

    fn start(
        &self,
        request: WorkerStart,
    ) -> futures::future::BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        self.inner
            .start(request.with_workspace(self.workspace.clone()))
    }

    fn start_with_provider_turn_gate(
        &self,
        request: WorkerStart,
        gate: Option<Arc<dyn ProviderTurnGate>>,
    ) -> futures::future::BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        self.inner
            .start_with_provider_turn_gate(request.with_workspace(self.workspace.clone()), gate)
    }
}

fn legacy_application_root_capability(idempotency_key: &str) -> String {
    format!(
        "app-root-{}",
        digest_hex(&format!("application-root:{idempotency_key}"))
    )
}

fn new_application_root_capability() -> String {
    format!("app-root-{}", uuid::Uuid::new_v4())
}

fn digest_hex(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// An in-place position: a task running directly in `path`, owning no branch.
fn in_place_workspace_at(
    repository_root: std::path::PathBuf,
    path: std::path::PathBuf,
) -> WorkerWorkspace {
    WorkerWorkspace {
        lease_id: WorkspaceLeaseId::new(),
        repository_root,
        path,
        branch: String::new(),
        parent_branch: String::new(),
        base_commit: String::new(),
    }
}

/// The minimum recorded position `project_workspace_matches` needs: it compares
/// only `repository_root`.
fn recorded_workspace(repository_root: &str) -> WorkerWorkspace {
    WorkerWorkspace {
        lease_id: WorkspaceLeaseId::new(),
        repository_root: PathBuf::from(repository_root),
        path: PathBuf::from(repository_root),
        branch: String::new(),
        parent_branch: String::new(),
        base_commit: String::new(),
    }
}

impl RuntimeCoordinator {
    pub const DEFAULT_GLOBAL_QUEUED_SUBAGENTS: usize = 64;

    fn persist_resident_cursor(&self) -> Result<(), RuntimeCoordinatorError> {
        let cursor =
            lock_unpoisoned(&self.resource_coordinator).admission_cursor("resident:global");
        lock_unpoisoned(&self.repository).save_admission_cursor(
            "resident:global",
            cursor.root_id.as_ref(),
            cursor.parent_id.as_ref(),
            cursor.sequence,
        )?;
        Ok(())
    }

    fn release_resident_lease(&self, task: &TaskId) {
        lock_unpoisoned(&self.resource_coordinator).cancel_task_requests(task);
        lock_unpoisoned(&self.resident_waiting).remove(task);
        // Take the lease id out under `resident_leases` alone, then release it
        // under `resource_coordinator` alone. Holding both at once here would
        // invert the `resource_coordinator -> resident_*` order used by
        // `start_worker` and deadlock the reconcile loop.
        let lease_id = lock_unpoisoned(&self.resident_leases).remove(task);
        if let Some(lease_id) = lease_id {
            lock_unpoisoned(&self.resource_coordinator)
                .release(lease_id)
                .expect("resident lease release is idempotent");
        }
        lock_unpoisoned(&self.resident_tasks).remove(task);
    }

    /// Persists every parent-terminal cascade victim in one repository
    /// transaction and releases each victim's resident lease.
    ///
    /// Holding the repository lock across the batch keeps the task rows and the
    /// release stop in step. Attempt ids are re-read through
    /// `RuntimeRepository::active_attempt_id` at commit time rather than
    /// captured before the write, so a retry that swapped the victim's active
    /// attempt after the supervisor lock was dropped can no longer make the
    /// guarded update fail and strand a victim with an active lease. A victim
    /// that has since moved on is skipped rather than mis-persisted, and is
    /// still released because the cascade has already ended it in memory
    /// (release is idempotent for a task that never held a lease).
    fn persist_cascaded_tasks(&self, victims: Vec<TaskId>) -> Result<(), RuntimeCoordinatorError> {
        if victims.is_empty() {
            return Ok(());
        }
        let mut repository = lock_unpoisoned(&self.repository);
        let mut releases = Vec::with_capacity(victims.len());
        for victim in victims {
            let attempt = match repository.active_attempt_id(&victim) {
                Ok(attempt) => attempt,
                Err(RepositoryError::TaskNotFound { .. }) => {
                    releases.push(victim);
                    continue;
                }
                Err(error) => return Err(RuntimeCoordinatorError::Repository(error)),
            };
            match repository.transition_task_and_attempt(
                &victim,
                &attempt,
                "cancelled",
                RuntimeEvent::TaskCancelled,
            ) {
                Ok(_) => releases.push(victim),
                Err(RepositoryError::TaskNotFound { .. }) => {
                    releases.push(victim);
                }
                Err(error) => return Err(RuntimeCoordinatorError::Repository(error)),
            }
        }
        drop(repository);
        for victim in releases {
            self.release_resident_lease(&victim);
        }
        Ok(())
    }

    pub fn resident_admission_cursor(&self) -> AdmissionCursor {
        lock_unpoisoned(&self.resource_coordinator).admission_cursor("resident:global")
    }

    pub fn open(
        database_path: impl AsRef<Path>,
        factory: Arc<dyn AgentWorkerFactory>,
    ) -> Result<Self, RuntimeCoordinatorError> {
        Self::open_with_activation(
            database_path,
            factory,
            crate::foreground::ForegroundActivation::Disabled,
        )
    }

    /// Hydrates the coordinator, with the foreground switch made explicit.
    ///
    /// The switch matters in exactly one place today: a `managed` foreground root is
    /// deliberately left out of the startup sweep (it is the user's live conversation,
    /// not a parked worker), so its children are parked *without* a recovered root
    /// under them. `Disabled` keeps the original strictness — a recovered child with no
    /// recovered parent is a corrupt database and must fail loudly — while `Enabled`
    /// treats that shape as the expected consequence of a container that survived, and
    /// leaves the child parked for its owner instead of failing the whole daemon.
    pub fn open_with_activation(
        database_path: impl AsRef<Path>,
        factory: Arc<dyn AgentWorkerFactory>,
        activation: crate::foreground::ForegroundActivation,
    ) -> Result<Self, RuntimeCoordinatorError> {
        Self::open_with_activation_and_generation(database_path, factory, activation, None)
    }

    /// [`Self::open_with_activation`] with the generation decided by the caller.
    ///
    /// A managed daemon must use the generation its guardian named, because every
    /// authority frame the guardian sends carries that name: a daemon that invented
    /// its own would refuse the first `Install` as a stale attempt, and the whole
    /// managed foreground contract would be unreachable while looking merely "not
    /// supported". Embedded daemons pass `None` and keep the per-process UUID.
    pub fn open_with_activation_and_generation(
        database_path: impl AsRef<Path>,
        factory: Arc<dyn AgentWorkerFactory>,
        activation: crate::foreground::ForegroundActivation,
        generation: Option<String>,
    ) -> Result<Self, RuntimeCoordinatorError> {
        let mut repository = RuntimeRepository::open(database_path)?;
        // Provider-turn leases are process-local. A restarted daemon must not
        // count an abandoned request against the new process's capacity.
        repository.release_provider_turn_leases()?;
        // A fresh generation for every process. Root bindings from a previous
        // generation are recorded in `root_owners` for explanation, but never
        // authorize work here: a restart must not resurrect an identity whose
        // lease was already gone.
        let generation = generation.unwrap_or_else(|| Uuid::new_v4().to_string());
        let resident_cursor = repository.admission_cursor("resident:global")?;
        let mut resource_coordinator =
            ResourceCoordinator::with_resident_capacity(factory.max_resident_subagents());
        // Read before the moves below; the coordinator records the switch so every
        // foreground entry point can refuse while production keeps it disabled.
        let foreground_activation = activation;
        let foreground_bridge = Mutex::new(crate::ipc::ForegroundBridge::new(generation.clone()));
        if let Some(cursor) = resident_cursor {
            resource_coordinator.restore_admission_cursor(
                "resident:global",
                AdmissionCursor {
                    root_id: cursor.root_id,
                    parent_id: cursor.parent_id,
                    sequence: cursor.sequence,
                },
            );
        }
        // `open` is an associated constructor with no `self`, and the
        // recovery loops below build supervisors before `Self` exists, so the
        // limit is read off the factory here and threaded through as a local.
        let max_direct_children = factory.max_direct_children();
        let recovered_tasks = repository.recovered_tasks()?;
        let mut supervisors: HashMap<RootSessionId, Arc<AsyncMutex<AgentSupervisor>>> =
            HashMap::new();
        let mut recovery_contexts = HashMap::new();
        for task in recovered_tasks {
            recovery_contexts.insert(
                task.task_id.clone(),
                RecoveryContext {
                    workspace_lease_id: task.workspace_lease_id.clone(),
                    worktree_lease: task.worktree_lease.clone(),
                    checkpoint_json: task.checkpoint_json.clone(),
                    tool_state_json: task.tool_state_json.clone(),
                    recovery_gated: task.recovery_gated,
                    recovery_attested: task.recovery_attested,
                },
            );
            if let Some(parent_id) = task.parent_id {
                let depth = match task.depth {
                    1 => yi_agent_core::TaskDepth::Child,
                    2 => yi_agent_core::TaskDepth::Leaf,
                    _ => {
                        return Err(RuntimeCoordinatorError::Supervisor(
                            "persisted recovered child has an invalid depth".into(),
                        ));
                    }
                };
                let Some(supervisor) = supervisors.get(&task.session_id) else {
                    // A child can be parked while its root is not in the recovery set,
                    // and that is not corruption when the root is a **session
                    // container**: a container is a conversation, not an attempt, so
                    // it is never swept into recovery (see `watchdog.rs`, which
                    // excludes containers from the attempt sweep unconditionally). Its
                    // historic execution can still be parked, and refusing the whole
                    // daemon for that shape means a restarted host cannot start at all
                    // -- the conversation's own subagent rows would make every later
                    // launch fail with "persisted recovered child has no recovered
                    // root".
                    //
                    // The child stays parked either way; whoever binds the container
                    // next hydrates the session. Only the verdict differs, and the role
                    // is what decides it: for an execution that is still corruption,
                    // because an execution's root has to be recoverable.
                    // The parent, not `session_id`: the latter is the root *session*
                    // (a UUID minted per attach), while the role lives on the task.
                    // For a first-level child the parent is the conversation's
                    // container, which is what makes this the tolerated shape.
                    let parent_is_container = match parent_id.to_string().parse() {
                        Ok(parent) => repository
                            .task_role(&parent)
                            .is_ok_and(|role| role == TaskRole::SessionContainer),
                        Err(_) => false,
                    };
                    if activation.is_enabled() || parent_is_container {
                        continue;
                    }
                    return Err(RuntimeCoordinatorError::Supervisor(
                        "persisted recovered child has no recovered root".into(),
                    ));
                };
                // Read the model and inherited sandbox before `task.task_id`
                // is moved into the call.
                let model = repository.task_model(&task.task_id)?;
                let inherited_sandbox = repository.task_inherited_sandbox(&task.task_id)?;
                let extra_roots = repository.task_extra_roots(&task.task_id)?;
                let task_id = task.task_id.clone();
                let mut supervisor = supervisor.try_lock().map_err(|_| {
                    RuntimeCoordinatorError::Supervisor("recovery hydration is busy".into())
                })?;
                supervisor
                    .insert_recovered_child(
                        task.task_id,
                        parent_id,
                        depth,
                        task.attempt_id,
                        task.attempt_number,
                        task.recovery_gated || task.recovery_attested,
                        task.objective,
                        task.workspace_mode,
                        model,
                    )
                    .map_err(RuntimeCoordinatorError::Supervisor)?;
                // Seed after the insert: `insert_recovered_child` clears any
                // stale entry for the id, so the recovered value must win.
                if let Some(inherited_sandbox) = inherited_sandbox {
                    supervisor.set_inherited_sandbox(&task_id, inherited_sandbox);
                }
                if !extra_roots.is_empty() {
                    supervisor
                        .set_extra_roots(&task_id, extra_roots.iter().map(PathBuf::from).collect());
                }
            } else {
                // A recovered root must keep the mode persisted at spawn time:
                // reattaching an application root early-returns before the
                // per-root service is consulted, so a factory-global guess would
                // wrongly promote a non-git root to `Coding`.
                let root_mode = task.workspace_mode;
                let mut supervisor = if task.recovery_gated || task.recovery_attested {
                    AgentSupervisor::from_recovered_gated_root(
                        task.session_id.clone(),
                        task.task_id,
                        task.attempt_id,
                        task.attempt_number,
                        task.objective,
                    )
                } else {
                    AgentSupervisor::from_recovered_root(
                        task.session_id.clone(),
                        task.task_id,
                        task.attempt_id,
                        task.attempt_number,
                        task.objective,
                    )
                }
                .with_max_direct_children(max_direct_children);
                let root_id = supervisor.root_task_id().clone();
                supervisor.set_workspace_mode(&root_id, root_mode);
                if let Some(inherited_sandbox) = repository.task_inherited_sandbox(&root_id)? {
                    supervisor.set_inherited_sandbox(&root_id, inherited_sandbox);
                }
                let root_extra = repository.task_extra_roots(&root_id)?;
                if !root_extra.is_empty() {
                    supervisor
                        .set_extra_roots(&root_id, root_extra.iter().map(PathBuf::from).collect());
                }
                supervisors.insert(task.session_id, Arc::new(AsyncMutex::new(supervisor)));
            }
        }
        let provider_profile_id = factory.provider_profile_id();
        let live_admission = factory.live_admission_limits();
        let resident_capacity = factory.max_resident_subagents();
        let workspace_service = factory.default_workspace_service();
        if let Some(profile_id) = &provider_profile_id {
            resource_coordinator.configure_provider_llm_capacity(profile_id);
            for resource_key in [
                format!("llm:{profile_id}"),
                format!("llm-coordination:{profile_id}"),
            ] {
                if let Some(cursor) = repository.admission_cursor(&resource_key)? {
                    resource_coordinator.restore_admission_cursor(
                        &resource_key,
                        AdmissionCursor {
                            root_id: cursor.root_id,
                            parent_id: cursor.parent_id,
                            sequence: cursor.sequence,
                        },
                    );
                }
            }
        }
        let repository = Arc::new(Mutex::new(repository));
        let resource_coordinator = Arc::new(Mutex::new(resource_coordinator));
        let provider_turn_admissions = provider_profile_id.as_ref().map(|_| {
            Arc::new(ProviderTurnAdmissions::new(
                Arc::clone(&resource_coordinator),
                Arc::clone(&repository),
            ))
        });
        // A payload limit is daemon policy, so it comes from the environment
        // rather than any request. A malformed value must not disable the cap.
        let fork_max_bytes = std::env::var(FORK_MAX_BYTES_ENV)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(DEFAULT_FORK_MAX_BYTES);
        Ok(Self {
            repository,
            factory,
            workspace_service,
            application_root_workspace_services: Mutex::new(HashMap::new()),
            supervisors: Mutex::new(supervisors),
            resident_tasks: Mutex::new(HashSet::new()),
            resident_leases: Mutex::new(HashMap::new()),
            resident_waiting: Mutex::new(HashSet::new()),
            resource_coordinator,
            provider_turn_admissions,
            provider_profile_id,
            recovery_contexts: Mutex::new(recovery_contexts),
            task_positions: Mutex::new(HashMap::new()),
            application_root_attach_lock: Mutex::new(()),
            fork_uploads: Mutex::new(HashMap::new()),
            fork_max_bytes,
            max_direct_children,
            live_admission,
            static_resident_capacity: resident_capacity,
            draining: AtomicBool::new(false),
            pending_stops: Mutex::new(HashMap::new()),
            clients: Mutex::new(RuntimeClients::new()),
            foreground_starting: Mutex::new(HashMap::new()),
            foreground_commit_gate: Arc::new(
                crate::runtime::foreground::ForegroundCommitGate::new(),
            ),
            generation,
            stop_sequence: AtomicU64::new(0),
            foreground_bridge,
            foreground_activation,
            foreground_confirmations: Mutex::new(HashMap::new()),
            foreground_drivers: Mutex::new(HashMap::new()),
            attach_authority: Mutex::new(
                yi_agent_lifecycle::authorization::AttachAuthority::Unmanaged,
            ),
            managed_authorizations: Mutex::new(None),
            session_delegation: Mutex::new(Default::default()),
            session_delegation_enforced: AtomicBool::new(activation.is_enabled()),
        })
    }

    /// Overrides the fork payload ceiling for this coordinator. Tests use it to
    /// exercise the cap without generating megabytes of history.
    pub fn with_fork_max_bytes(mut self, bytes: u64) -> Self {
        self.fork_max_bytes = bytes;
        self
    }

    /// The largest fork payload this coordinator accepts.
    pub fn fork_max_bytes(&self) -> u64 {
        self.fork_max_bytes
    }

    /// How many non-terminal direct children each agent this coordinator creates
    /// may own, inherited from the worker factory at `open`.
    pub fn max_direct_children(&self) -> usize {
        self.max_direct_children
    }

    pub fn create_session(&self) -> Result<RootSessionId, RuntimeCoordinatorError> {
        self.create_session_with_objective("Root session objective not specified.".into())
    }

    /// Creates an isolated root session with an immutable initial objective.
    /// Scheduled fires use this rather than inheriting any interactive session.
    pub fn create_session_with_objective(
        &self,
        objective: String,
    ) -> Result<RootSessionId, RuntimeCoordinatorError> {
        self.create_session_with_objective_and_mode(objective, ChildWriteMode::Coding, None)
    }

    /// Creates an isolated root session with an immutable initial objective and
    /// an explicit workspace mode. A non-git application root passes
    /// `ReadOnly` so its root runs in place.
    pub fn create_session_with_objective_and_mode(
        &self,
        objective: String,
        workspace_mode: ChildWriteMode,
        inherited_sandbox: Option<yi_agent_core::InheritedSandbox>,
    ) -> Result<RootSessionId, RuntimeCoordinatorError> {
        self.create_session_root(
            objective,
            workspace_mode,
            inherited_sandbox,
            TaskRole::Execution,
            None,
        )
    }

    /// The one root-creation path, told explicitly whether the root is a session
    /// container, and optionally under a caller-chosen root id.
    ///
    /// A container root exists to own delegation: it never starts a daemon worker,
    /// so its historical `TaskState` says nothing about whether it may spawn. The
    /// role therefore has to be chosen here, at creation, and travel into both the
    /// in-memory supervisor and the row; deriving it later from `parent_id IS
    /// NULL`, a cwd or a managed classification is exactly what this feature
    /// removes.
    ///
    /// `root_id` is the managed-attach case: the guardian authorized one specific
    /// root, the bridge installed authority for it, and the driver bind later
    /// compares the attached root against that authorization. The identity has to be
    /// the same one, so the daemon may not mint its own here. `None` is the ordinary
    /// unmanaged path.
    fn create_session_root(
        &self,
        objective: String,
        workspace_mode: ChildWriteMode,
        inherited_sandbox: Option<yi_agent_core::InheritedSandbox>,
        role: TaskRole,
        root_id: Option<yi_agent_core::TaskId>,
    ) -> Result<RootSessionId, RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        let session_id = RootSessionId::new();
        let mut supervisor = match role {
            TaskRole::SessionContainer => {
                AgentSupervisor::new_session_container_with_objective_and_root(
                    session_id.clone(),
                    objective.clone(),
                    root_id,
                )
            }
            TaskRole::Execution => AgentSupervisor::new_with_objective_and_root(
                session_id.clone(),
                objective.clone(),
                root_id,
            ),
        }
        .with_max_direct_children(self.max_direct_children);
        let root_id = supervisor.root_task_id().clone();
        supervisor.set_workspace_mode(&root_id, workspace_mode);
        if let Some(inherited_sandbox) = inherited_sandbox {
            supervisor.set_inherited_sandbox(&root_id, inherited_sandbox);
        }
        let root_attempt = supervisor
            .task(&root_id)
            .expect("new root task exists")
            .active_attempt()
            .clone();
        lock_unpoisoned(&self.repository).create_task_with_attempt_and_objective_and_role(
            &root_id,
            &session_id,
            &root_attempt.id,
            root_attempt.number,
            "queued",
            &objective,
            workspace_mode,
            None,
            inherited_sandbox,
            role,
        )?;
        lock_unpoisoned(&self.supervisors)
            .insert(session_id.clone(), Arc::new(AsyncMutex::new(supervisor)));
        Ok(session_id)
    }

    /// Creates a new autonomous root session bound to `workdir` and starts its
    /// worker. Every call creates a *new* session and root task; this method does
    /// not de-duplicate, so a caller that must not start the same objective twice
    /// de-duplicates on its own key before calling.
    ///
    /// The directory must already exist: it is observed, never created. Only the
    /// "exists" requirement is checked here; the "is a git worktree" requirement
    /// is enforced one level down, where the bound workdir is resolved by the
    /// workspace service at worker start.
    ///
    /// The only idempotency on this path is inside `start_worker`, which refuses
    /// to start a second worker for a root task that already owns one.
    pub async fn create_autonomous_session(
        &self,
        objective: String,
        workdir: PathBuf,
    ) -> Result<AutonomousSession, RuntimeCoordinatorError> {
        if objective.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "autonomous session objective must not be empty".into(),
            ));
        }
        if !workdir.is_dir() {
            return Err(RuntimeCoordinatorError::Supervisor(format!(
                "workdir does not exist: {}",
                workdir.display()
            )));
        }
        let session_id =
            self.create_session_with_objective_and_mode(objective, ChildWriteMode::Coding, None)?;
        let root_task_id = self.root_task_id(&session_id)?;
        {
            let handle = self.supervisor(&session_id)?;
            let mut supervisor = handle.lock().await;
            supervisor
                .set_workdir(&root_task_id, workdir)
                .map_err(RuntimeCoordinatorError::Supervisor)?;
        }
        self.start_worker(&session_id, &root_task_id).await?;
        Ok(AutonomousSession {
            session_id,
            root_task_id,
        })
    }

    // This synchronous guard serializes the durable idempotency check and root
    // creation; it intentionally spans awaits to prevent duplicate roots.
    #[allow(clippy::await_holding_lock)]
    pub async fn attach_application_root(
        &self,
        idempotency_key: &str,
        requested_workspace: &Path,
        extra_roots: &[String],
        client_run_id: Option<&str>,
    ) -> Result<AttachedApplicationRoot, RuntimeCoordinatorError> {
        let _attach_guard = lock_unpoisoned(&self.application_root_attach_lock);
        self.ensure_admitting()?;
        // On a managed daemon the presented key *is* the guardian's capability for a
        // conversation root, so this both authenticates the attach and names its
        // owner. The client id is then read from the verified binding, never from the
        // request: a caller that could fill in "who I am" would be naming an owner it
        // does not speak for, which is the exact confusion this gate exists to
        // prevent. A project attach carries no such capability and is attributed from
        // the client it names instead -- see `authorize_attach_key`.
        //
        // On an unmanaged daemon (CLI, tests, `daemon serve`) nothing changes: the
        // key is the app-server's own idempotency key and the owner is that key.
        let owner_kind = self.authorize_attach_key(idempotency_key, client_run_id)?;
        let owner = owner_kind.client(idempotency_key);
        // Which project a capability belongs to is a question about the *intent* the
        // guardian reserved, not about the root id. A root id is a daemon identity
        // (the guardian derives it as a digest of scope and thread key), so treating
        // it as a path would refuse every managed attach whose id does not happen to
        // spell the directory -- and would accept one whose id happens to spell a
        // different directory that shares the string.
        if let Some(authorization) = owner_kind.authorized_root() {
            let reserved = self.with_foreground_bridge(|bridge| {
                bridge
                    .reservation_workspace_for(&authorization.root_id)
                    .map(std::path::Path::to_path_buf)
            });
            if let Some(reserved) = reserved
                && !same_path(&reserved, requested_workspace)
            {
                // The capability was issued for another project: attaching it would be
                // work in the wrong runtime, under an owner that never asked for it.
                return Err(RuntimeCoordinatorError::AdmissionClosed(format!(
                    "root authorization is for {} but this attach requested {}",
                    reserved.display(),
                    requested_workspace.display()
                )));
            }
        }
        self.ensure_owner_open(&owner)?;
        if idempotency_key.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "application root idempotency key is required".into(),
            ));
        }
        let service = self
            .factory
            .workspace_service_for_project(requested_workspace)
            .ok_or_else(|| {
                RuntimeCoordinatorError::Supervisor(
                    "application root workspace service is unavailable".into(),
                )
            })?;
        // A root never provisions a worktree: it runs in the project directory.
        let root_mode = ChildWriteMode::ReadOnly;
        let existing = {
            let repository = lock_unpoisoned(&self.repository);
            match repository.application_root_attachment(idempotency_key)? {
                Some(attachment) => Some(attachment),
                // A managed capability is per (generation, client, root) and changes
                // whenever the App or the daemon restarts, while the root id is
                // derived from the scope and thread key and deliberately does not.
                // The presented key has already been authorized for that exact root
                // above, so this looks up the *row* the authorized root already owns
                // rather than trusting any caller-chosen identity.
                None => match owner_kind.authorized_root() {
                    Some(authorization) => repository.application_root_attachment_for_root(
                        &authorization
                            .root_id
                            .parse::<yi_agent_core::TaskId>()
                            .map_err(|_| {
                                RuntimeCoordinatorError::AdmissionClosed(
                                    "root authorization names a root id the daemon cannot parse"
                                        .into(),
                                )
                            })?,
                    )?,
                    None => None,
                },
            }
        };
        if let Some(existing) = existing {
            // Every durable write below belongs to the row that *created* the root.
            // Its key is not necessarily the key this attach presented: a reconnect
            // names the same root through a new capability, and using that one for a
            // detach or for a legacy fallback capability would address a row that
            // does not exist.
            let attachment_key = existing.idempotency_key.clone();
            // A root runs in place, so it keeps no workspace row: its project is
            // validated against the durable attachment record, and the in-place
            // position is synthesized from the requested project.
            if let Some(recorded) = existing.workspace_root.as_deref()
                && !self
                    .factory
                    .project_workspace_matches(requested_workspace, &recorded_workspace(recorded))
            {
                return Err(RuntimeCoordinatorError::Supervisor(
                    "application root workspace does not match its recorded repository".into(),
                ));
            }
            if owner_kind.authorized_root().is_some() {
                self.ensure_verified_root_can_rebind(&owner, &existing)
                    .await?;
            }
            let workspace = service
                .read_only_workspace(None, &existing.root_task_id)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            self.remember_task_position(&existing.root_task_id, &workspace);
            if existing.state == "detached" {
                lock_unpoisoned(&self.repository).reattach_application_root(&attachment_key)?;
            }
            lock_unpoisoned(&self.application_root_workspace_services)
                .insert(existing.root_session_id.clone(), service);
            self.ensure_application_root_supervisor(&existing)?;
            // The roots are a session property recorded at creation; a
            // reconnect must read them back off the durable row rather than
            // trust the request (which may carry none), or a root rehydrated by
            // a replacement daemon would start its worker single-rooted. The
            // create branch below keeps the write: an attach never rewrites a
            // root set, it only restores what is already recorded.
            let recorded_roots =
                lock_unpoisoned(&self.repository).task_extra_roots(&existing.root_task_id)?;
            if !recorded_roots.is_empty() {
                self.supervisor(&existing.root_session_id)?
                    .lock()
                    .await
                    .set_extra_roots(
                        &existing.root_task_id,
                        recorded_roots.iter().map(PathBuf::from).collect(),
                    );
            }
            let capability = existing
                .capability_secret
                .clone()
                .unwrap_or_else(|| legacy_application_root_capability(&attachment_key));
            // Re-attaching in this generation re-establishes ownership: the root
            // is that app's again, and a closed owner was refused above.
            //
            // A managed reconnect presents a capability the ledger verified for this
            // same root, which is the one thing that may move ownership between
            // clients. An unmanaged or project attach has no such proof and keeps
            // the strict binding, so a guessed root id still cannot take a live
            // session over.
            if owner_kind.authorized_root().is_some() {
                self.bind_verified_root(&owner, &existing.root_task_id.to_string())?;
            } else {
                self.bind_root(&owner, &existing.root_task_id.to_string())?;
            }
            return Ok(AttachedApplicationRoot {
                session_id: existing.root_session_id,
                root_task_id: existing.root_task_id,
                message_capability: capability,
                workspace,
            });
        }

        // A conversation attach creates the root the guardian already authorized, not
        // a fresh one: the install wrote authority for that id and the bridge's foreign
        // key wants the task row to carry it. An unmanaged attach and a project attach
        // both keep minting their own -- the latter was authorized as a connection, not
        // for a particular root.
        let authorized_root = owner_kind
            .authorized_root()
            .map(|authorization| authorization.root_id.parse::<yi_agent_core::TaskId>())
            .transpose()
            .map_err(|_| {
                RuntimeCoordinatorError::AdmissionClosed(
                    "root authorization names a root id the daemon cannot parse".into(),
                )
            })?;
        let capability = new_application_root_capability();
        let capability_digest = digest_hex(&capability);
        // An application root IS the session container: it owns delegation and
        // never runs a daemon worker (design §4.1). Chosen at creation so the
        // supervisor and the row agree from the first instant; the pending
        // activation objective is only a placeholder for the first turn.
        //
        // `authorized_root` is the managed case: when the guardian authorized a
        // root, the container has to be created under exactly that id.
        let session_id = self.create_session_root(
            "TUI application root pending activation.".into(),
            root_mode,
            None,
            TaskRole::SessionContainer,
            authorized_root,
        )?;
        lock_unpoisoned(&self.application_root_workspace_services)
            .insert(session_id.clone(), service);
        let supervisor_handle = self.supervisor(&session_id)?;
        let mut supervisor = supervisor_handle.lock().await;
        let root_task_id = supervisor.root_task_id().clone();
        let attempt = supervisor
            .task(&root_task_id)
            .expect("root task exists")
            .active_attempt_id()
            .clone();
        let workspace = self
            .prepare_task_workspace(
                &mut supervisor,
                &session_id,
                &root_task_id,
                &attempt,
                root_mode,
            )?
            .ok_or_else(|| {
                RuntimeCoordinatorError::Supervisor(
                    "application root workspace service is unavailable".into(),
                )
            })?;
        lock_unpoisoned(&self.repository).record_application_root_attachment(
            idempotency_key,
            &session_id,
            &root_task_id,
            &capability_digest,
            &capability,
            &workspace.repository_root.to_string_lossy(),
        )?;
        // The linked roots are a property of the session, snapshotted here at
        // creation. The existing/reattach branch above returns before this
        // point precisely so a later attach cannot rewrite them. Guarded on an
        // empty set like every other durable seeding site: "no linked roots"
        // and "never wrote the column" are the same state, so an unlinked attach
        // must not issue `UPDATE tasks SET extra_roots = NULL` — the same rule
        // `spawn_child_with_objective` follows (see
        // `a_no_roots_spawn_issues_no_extra_roots_update`).
        if !extra_roots.is_empty() {
            lock_unpoisoned(&self.repository).set_task_extra_roots(&root_task_id, extra_roots)?;
        }
        // Left unguarded on purpose, unlike the SQL write above: `set_extra_roots`
        // with an empty set is exactly the "this root has no linked roots"
        // normalization (it removes the entry, a no-op for the freshly built
        // supervisor this branch always holds), so it issues no statement, costs
        // no branch, and keeps the supervisor's view explicitly equal to the
        // durable one. Seeded beside the row so the two agree from the first
        // instant: `start_worker` reads the roots off the supervisor, and a root
        // whose row said one thing while its worker was started with another
        // would be the one inconsistency nothing detects.
        supervisor.set_extra_roots(
            &root_task_id,
            extra_roots.iter().map(PathBuf::from).collect(),
        );
        // The root row exists now, so an install that had to defer its classification
        // (the guardian authorizes before the attach creates the task) can be written.
        // Only for a conversation attach: neither an unmanaged attach nor a project
        // attach installed an authority for this root, and asking the bridge to
        // classify one would be refused -- correctly so.
        if owner_kind.authorized_root().is_some() {
            self.with_foreground_bridge(|bridge| {
                let mut repository = lock_unpoisoned(&self.repository);
                bridge.classify_installed_root(&mut repository, &root_task_id.to_string())
            })
            .map_err(|error| {
                RuntimeCoordinatorError::AdmissionClosed(format!(
                    "the attached root could not be classified: {error:?}"
                ))
            })?;
        }
        self.bind_root(&owner, &root_task_id.to_string())?;
        Ok(AttachedApplicationRoot {
            session_id,
            root_task_id,
            message_capability: capability,
            workspace,
        })
    }

    fn ensure_application_root_supervisor(
        &self,
        attachment: &crate::repository::ApplicationRootAttachment,
    ) -> Result<(), RuntimeCoordinatorError> {
        if lock_unpoisoned(&self.supervisors).contains_key(&attachment.root_session_id) {
            return Ok(());
        }
        let tasks = lock_unpoisoned(&self.repository)
            .application_root_hydration_tasks(&attachment.root_session_id)?;
        if tasks.is_empty() {
            return Err(RuntimeCoordinatorError::SessionNotFound(
                attachment.root_session_id.clone(),
            ));
        }
        let root_mode = ChildWriteMode::ReadOnly;
        let mut hydrated_supervisor = None;
        for task in tasks {
            let depth = match task.depth {
                0 => yi_agent_core::TaskDepth::Root,
                1 => yi_agent_core::TaskDepth::Child,
                2 => yi_agent_core::TaskDepth::Leaf,
                _ => {
                    return Err(RuntimeCoordinatorError::Supervisor(
                        "persisted application root task has an invalid depth".into(),
                    ));
                }
            };
            let (state, objective, completion_report) = hydrated_application_root_state(
                &task.state,
                &task.delivery_json,
                task.terminal_json.as_deref(),
            )?;
            // Task 1 之后 `hydrated_review_task` 把 attempt.delivery 固定为 None。
            // 终态交付行的 delivery_json 本身就是一份 DeliveryReport，必须在插入
            // 之后补回 attempt，否则重启会丢掉父级可见的 commit。
            let delivered: Option<DeliveryReport> =
                matches!(state, TaskState::Completed | TaskState::CompletedNoChanges)
                    .then(|| serde_json::from_str::<DeliveryReport>(&task.delivery_json).ok())
                    .flatten();
            let task_id = task.task_id.clone();
            let mut hydrated = AgentTask::hydrated_review_task(
                task.session_id.clone(),
                task_id.clone(),
                task.parent_id.clone(),
                depth,
                task.attempt_id.clone(),
                task.attempt_number,
                state,
            );
            // The role is restored from the row, never re-derived. Without this a
            // restarted daemon rebuilds a container as an Execution, and the
            // supervisor then refuses every spawn because the historical state
            // (stalled/completed/...) reads as a settled parent.
            hydrated
                .hydrate_session_role(task.role)
                .map_err(RuntimeCoordinatorError::Supervisor)?;
            if task.parent_id.is_none() {
                let mut supervisor =
                    AgentSupervisor::from_hydrated_review_root(hydrated, objective)
                        .with_max_direct_children(self.max_direct_children);
                // A ROOT hydrated here seeds NEITHER inheritance field: no
                // `set_inherited_sandbox` and no `set_extra_roots`. That is
                // deliberate, not an oversight: this root was created by
                // `attach_application_root`, whose create branch writes both the
                // row and the supervisor, and whose reattach branch reads the
                // roots back off the durable row. The read sites (`WorkerStart`
                // assembly) already fall back to "no roots" / "no sandbox", so a
                // root reaching here behaves exactly as an un-inherited session
                // does. The CHILD arm below is NOT symmetric with this one: it
                // seeds BOTH fields from the child's own row, because a child
                // rehydrated into a live daemon (supervisor reclaimed, daemon not
                // restarted, so `open()`'s recovery hydration never saw it) has no
                // other site that could restore them. Keep the two fields in
                // step: whichever arm seeds one must seed the other in the same
                // edit.
                supervisor.set_workspace_mode(&task_id, root_mode);
                hydrate_completion_report(&mut supervisor, task_id.clone(), completion_report)?;
                hydrated_supervisor = Some(supervisor);
            } else {
                let mode = lock_unpoisoned(&self.repository).task_workspace_mode(&task_id)?;
                let model = lock_unpoisoned(&self.repository).task_model(&task_id)?;
                let supervisor = hydrated_supervisor.as_mut().ok_or_else(|| {
                    RuntimeCoordinatorError::Supervisor(
                        "application root child has no hydrated root".into(),
                    )
                })?;
                supervisor
                    .insert_hydrated_review_child(hydrated, objective, mode, model)
                    .map_err(RuntimeCoordinatorError::Supervisor)?;
                // A child rehydrated here is one whose supervisor was reclaimed
                // while the daemon stayed up, so `open()`'s recovery hydration
                // never saw it: nothing else will restore what its row recorded,
                // and `start_worker` reads both values off the supervisor when it
                // assembles `WorkerStart`. Seeding after the insert is required —
                // `insert_hydrated_review_child` clears any stale entry for the id,
                // so the durable value must win. Both fields are seeded together
                // (see the note in the root arm above): a child that kept its
                // inherited sandbox but lost its roots would be exactly the silent
                // capability narrowing this feature exists to prevent.
                let roots = lock_unpoisoned(&self.repository).task_extra_roots(&task_id)?;
                if !roots.is_empty() {
                    supervisor.set_extra_roots(&task_id, roots.iter().map(PathBuf::from).collect());
                }
                let inherited_sandbox =
                    lock_unpoisoned(&self.repository).task_inherited_sandbox(&task_id)?;
                if let Some(inherited_sandbox) = inherited_sandbox {
                    supervisor.set_inherited_sandbox(&task_id, inherited_sandbox);
                }
                hydrate_completion_report(supervisor, task_id.clone(), completion_report)?;
            }
            if let Some(delivery) = delivered {
                let supervisor = hydrated_supervisor.as_mut().ok_or_else(|| {
                    RuntimeCoordinatorError::Supervisor(
                        "delivered application root task has no hydrated supervisor".into(),
                    )
                })?;
                hydrate_delivered_child(supervisor, &task_id, delivery)?;
            }
        }
        let mut supervisor = hydrated_supervisor.ok_or_else(|| {
            RuntimeCoordinatorError::Supervisor("application root hydration found no root".into())
        })?;
        // The tombstone is durable and must survive the restart that rehydrates the
        // root. Without this, a closed conversation would come back open: the row's
        // `closed` flag would still be 1, but the supervisor would hold no memory of
        // it, and every `spawn`/delivery check that reads the in-memory set would
        // answer "open".
        let closed = lock_unpoisoned(&self.repository)
            .session_container(&supervisor.root_task_id().clone())?
            .is_some_and(|record| record.closed);
        if closed {
            supervisor.hydrate_session_container_closed();
        }
        lock_unpoisoned(&self.supervisors).insert(
            attachment.root_session_id.clone(),
            Arc::new(AsyncMutex::new(supervisor)),
        );
        Ok(())
    }

    /// Whether a container write is authorised by its turn instead of a capability.
    ///
    /// A tool holds the turn secret, never the host's binding or the legacy
    /// application capability: those two are the host's identity, and handing one
    /// to a model would let it act after the turn it belonged to ended. So when the
    /// presented `capability` *is* the open turn's secret, the turn is the whole
    /// authority.
    ///
    /// Every other shape returns `Ok(false)` and keeps the legacy capability check
    /// exactly as it was -- including for a container whose host has not migrated
    /// yet and still presents the application capability alongside its turn. That
    /// is not a bypass: the daemon entry points already require the open turn for a
    /// container, so the legacy capability only ever adds a check, never removes
    /// one.
    fn authorize_container_write(
        &self,
        parent: &TaskId,
        capability: &str,
        turn: Option<&yi_agent_lifecycle::session_delegation::SessionTurn>,
    ) -> Result<bool, RuntimeCoordinatorError> {
        let Some(turn) = turn else {
            return Ok(false);
        };
        let role = lock_unpoisoned(&self.repository)
            .task_role(parent)
            .or_else(|error| match error {
                crate::repository::RepositoryError::TaskNotFound { .. } => Ok(TaskRole::Execution),
                other => Err(other),
            })?;
        if role != TaskRole::SessionContainer {
            // An execution may not borrow the container admission; the legacy
            // capability check below gives it its own verdict.
            return Ok(false);
        }
        if turn.fence.root.root_id != parent.to_string() {
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                "the turn belongs to another container".into(),
            ));
        }
        if turn.capability.expose() != capability {
            // Not the turn secret: let the caller fall back to the application
            // capability path, which the daemon entry point already fenced with
            // this same turn.
            return Ok(false);
        }
        self.authorize_session_write(turn)?;
        Ok(true)
    }

    fn authorize_application_root(
        &self,
        session: &RootSessionId,
        root_task: &TaskId,
        capability: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        let capability_digest = digest_hex(capability);
        let authorized = lock_unpoisoned(&self.repository).application_root_capability_matches(
            session,
            root_task,
            &capability_digest,
        )?;
        if !authorized {
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                "application root capability is invalid".into(),
            ));
        }
        Ok(())
    }

    /// Opens a fork upload for an authorized caller. A caller is either the
    /// application root or a subagent forking its own conversation, so the
    /// capability check is the same one every other child-scoped operation uses
    /// (`authorize_child_access`): the application root capability, or the
    /// caller's own worker capability. A foreign or forged capability is still
    /// refused. The payload's size is declared up front: an oversized upload is
    /// rejected here, before any bytes move, rather than being silently
    /// truncated later. A zero-byte declaration is refused too: an empty fork
    /// payload is never legitimate, and failing here beats failing later at JSON
    /// decode.
    pub async fn begin_fork_upload(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
        total_bytes: u64,
    ) -> Result<String, RuntimeCoordinatorError> {
        self.authorize_child_access(session, caller, capability)
            .await?;
        if total_bytes == 0 {
            return Err(RuntimeCoordinatorError::ForkUpload(
                "fork upload declares zero bytes".into(),
            ));
        }
        if total_bytes > self.fork_max_bytes {
            return Err(RuntimeCoordinatorError::ForkTooLarge {
                total: total_bytes,
                max: self.fork_max_bytes,
            });
        }
        let token = Uuid::new_v4().to_string();
        lock_unpoisoned(&self.fork_uploads).insert(
            token.clone(),
            ForkUpload {
                session_id: session.clone(),
                caller_task_id: caller.clone(),
                expected_bytes: total_bytes,
                next_seq: 0,
                received: Vec::new(),
                deadline: Instant::now() + FORK_UPLOAD_TTL,
            },
        );
        Ok(token)
    }

    /// Appends one base64-encoded chunk and returns the cumulative decoded byte
    /// count. Sequence numbers are strict: `seq` must be exactly the next
    /// expected ordinal, so a gap, a replay, or a chunk past the declared length
    /// fails explicitly instead of corrupting the payload.
    pub fn append_fork_chunk(
        &self,
        token: &str,
        seq: u64,
        data: &str,
    ) -> Result<u64, RuntimeCoordinatorError> {
        let chunk = STANDARD.decode(data).map_err(|error| {
            RuntimeCoordinatorError::ForkUpload(format!("chunk is not valid base64: {error}"))
        })?;
        let mut uploads = lock_unpoisoned(&self.fork_uploads);
        let upload = uploads.get_mut(token).ok_or_else(|| {
            RuntimeCoordinatorError::ForkUpload("fork upload token is unknown".into())
        })?;
        if seq != upload.next_seq {
            return Err(RuntimeCoordinatorError::ForkUpload(format!(
                "fork chunk {seq} arrived out of order; expected {}",
                upload.next_seq
            )));
        }
        if upload.received.len() as u64 + chunk.len() as u64 > upload.expected_bytes {
            return Err(RuntimeCoordinatorError::ForkUpload(format!(
                "fork chunk {seq} would exceed the declared {} bytes",
                upload.expected_bytes
            )));
        }
        upload.received.extend_from_slice(&chunk);
        upload.next_seq += 1;
        Ok(upload.received.len() as u64)
    }

    /// Drops an upload. The token is invalid afterwards, and aborting an unknown
    /// token is an explicit error rather than a silent no-op.
    pub fn abort_fork_upload(&self, token: &str) -> Result<(), RuntimeCoordinatorError> {
        lock_unpoisoned(&self.fork_uploads)
            .remove(token)
            .map(|_| ())
            .ok_or_else(|| {
                RuntimeCoordinatorError::ForkUpload("fork upload token is unknown".into())
            })
    }

    /// Consumes a completed upload exactly once. The token alone is not enough:
    /// the session and caller must match the ones the upload was opened for, and
    /// every declared byte must have arrived, or the take is refused.
    ///
    /// Validation happens before the token is removed: a caller presenting a
    /// token that is not its own cannot destroy the legitimate owner's upload,
    /// and a premature take leaves the upload live for the remaining chunks.
    pub fn take_fork_messages(
        &self,
        token: &str,
        session: &RootSessionId,
        caller: &TaskId,
    ) -> Result<Vec<Message>, RuntimeCoordinatorError> {
        let mut uploads = lock_unpoisoned(&self.fork_uploads);
        {
            let upload = uploads.get(token).ok_or_else(|| {
                RuntimeCoordinatorError::ForkUpload("fork upload token is unknown".into())
            })?;
            if &upload.session_id != session || &upload.caller_task_id != caller {
                return Err(RuntimeCoordinatorError::ForkUpload(
                    "fork upload belongs to a different session or caller".into(),
                ));
            }
            if upload.received.len() as u64 != upload.expected_bytes {
                return Err(RuntimeCoordinatorError::ForkUpload(format!(
                    "fork upload is incomplete: received {} of {} bytes",
                    upload.received.len(),
                    upload.expected_bytes
                )));
            }
        }
        let upload = uploads
            .remove(token)
            .expect("fork upload token is present while its mutex is held");
        serde_json::from_slice::<Vec<Message>>(&upload.received).map_err(|error| {
            RuntimeCoordinatorError::ForkUpload(format!(
                "fork payload is not a message list: {error}"
            ))
        })
    }

    pub async fn activate_application_root(
        &self,
        session: &RootSessionId,
        root_task: &TaskId,
        capability: &str,
        objective: String,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.authorize_application_root(session, root_task, capability)?;
        // 会话容器的墓碑与历史状态是两件事：关闭是永久拒绝，历史只是证据。
        // 子 agent（Execution）不查容器记录，保持原有行为。
        let (role, closed) = {
            let repository = lock_unpoisoned(&self.repository);
            // A missing row defaults to `Execution`, mirroring the two sibling
            // role lookups below (`authorize_container_write` and
            // `authorize_issued_session_turn`). `authorize_application_root`
            // already required the row, so this default is unreachable in
            // practice; it is here so this site cannot silently disagree with
            // the rest of the file about what a missing row means.
            let role = repository
                .task_role(root_task)
                .or_else(|error| match error {
                    RepositoryError::TaskNotFound { .. } => Ok(TaskRole::Execution),
                    other => Err(other),
                })?;
            let closed = if role == TaskRole::SessionContainer {
                repository
                    .session_container(root_task)?
                    .is_some_and(|record| record.closed)
            } else {
                false
            };
            (role, closed)
        };
        if role == TaskRole::SessionContainer && closed {
            return Err(RuntimeCoordinatorError::SessionDelegation {
                code: yi_agent_lifecycle::session_delegation::SessionFailureCode::SessionClosed,
                reason: format!("session {} is closed", root_task),
            });
        }
        let attempt = {
            let supervisor = self.supervisor(session)?;
            let supervisor = supervisor.lock().await;
            supervisor
                .task(root_task)
                .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
                .active_attempt_id()
                .clone()
        };
        let activated = lock_unpoisoned(&self.repository)
            .activate_application_root_once(root_task, &attempt, &objective)?;
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        if activated {
            supervisor
                .set_objective(root_task, objective)
                .map_err(RuntimeCoordinatorError::Supervisor)?;
            sync_foreground_root_running(&mut supervisor, root_task)?;
            return Ok(());
        }

        let current_state = lock_unpoisoned(&self.repository).task_state(root_task)?;
        match current_state.as_str() {
            // 容器：历史状态只意味着「上一回合是怎么结束的」，不是「这个容器还在
            // 跑 worker」。它必须在 `"running"` / `"paused"` 之前匹配，否则
            // `paused`（`detach_application_root` 会写、re-attach 不清）会把历史
            // 改写成 `running` 并动 attempt —— 那正是本任务禁止的。这里只设
            // objective：不写库、不转状态、不开 attempt，也不碰
            // `sync_foreground_root_running`。
            _ if role == TaskRole::SessionContainer => {
                supervisor
                    .set_objective(root_task, objective)
                    .map_err(RuntimeCoordinatorError::Supervisor)?;
                Ok(())
            }
            // 只有 Execution 会走到这里：容器已经被上面那条 arm 接走了。
            // 不设 objective 是有意的 —— 第一回合拥有 objective，attempt 一旦
            // 开始跑，它的目标就是不可变的（见 `application_root_activation_keeps_the_first_objective`：
            // 第二次 activation 的 objective 不覆盖第一次）。容器没有这个语义：
            // 它的 objective 是「本回合的委派上下文」，所以每次 activation 都更新。
            "running" => {
                sync_foreground_root_running(&mut supervisor, root_task)?;
                Ok(())
            }
            "paused" => {
                lock_unpoisoned(&self.repository).transition_task_and_attempt(
                    root_task,
                    &attempt,
                    "running",
                    RuntimeEvent::TaskStarted,
                )?;
                sync_foreground_root_running(&mut supervisor, root_task)?;
                Ok(())
            }
            _ => Err(RuntimeCoordinatorError::Supervisor(format!(
                "application root cannot be activated from state {current_state}"
            ))),
        }
    }

    pub async fn detach_application_root(
        &self,
        session: &RootSessionId,
        root_task: &TaskId,
        capability: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.authorize_application_root(session, root_task, capability)?;
        let attempt = {
            let supervisor = self.supervisor(session)?;
            let mut supervisor = supervisor.lock().await;
            let attempt = supervisor
                .task(root_task)
                .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
                .active_attempt_id()
                .clone();
            supervisor
                .pause_foreground_task(root_task, PauseReason("foreground TUI detached".into()))
                .map_err(RuntimeCoordinatorError::Supervisor)?;
            attempt
        };
        {
            let mut repository = lock_unpoisoned(&self.repository);
            repository.transition_task_and_attempt(
                root_task,
                &attempt,
                "paused",
                RuntimeEvent::TaskPaused,
            )?;
            repository.detach_application_root(session, root_task)?;
        }
        // The attachment is durably `detached` here, so a reclaimed root worktree
        // can never be observed as attached. The reclaim itself is seeded by the
        // IPC caller (see `ipc.rs`), because this method takes `&self` and cannot
        // clone the `Arc<RuntimeCoordinator>` a background thread needs.
        Ok(())
    }

    // The arguments mirror the IPC spawn request one-for-one; grouping them
    // would only move the field list.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_application_child(
        &self,
        session: &RootSessionId,
        parent: &TaskId,
        capability: &str,
        objective: String,
        workspace_mode: ChildWriteMode,
        model: Option<String>,
        workdir: Option<PathBuf>,
        thread_id: Option<String>,
        inherited_sandbox: Option<yi_agent_core::InheritedSandbox>,
        fork_token: Option<String>,
        session_turn: Option<&yi_agent_lifecycle::session_delegation::SessionTurn>,
    ) -> Result<TaskId, RuntimeCoordinatorError> {
        if !self.authorize_container_write(parent, capability, session_turn)? {
            self.authorize_application_root(session, parent, capability)?;
        }
        self.spawn_child_and_admit(
            session,
            parent,
            objective,
            workspace_mode,
            model,
            workdir,
            thread_id,
            inherited_sandbox,
            fork_token,
        )
        .await
    }

    /// A wake-up receiver for live admission changes, if this coordinator has a
    /// live source.
    ///
    /// The daemon uses this to retry its queue as soon as a save lands instead of
    /// polling. `None` = static configuration, nothing to wake for.
    pub fn live_admission_wakeup(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.live_admission
            .as_ref()
            .map(|source| source.subscribe())
    }

    /// The live resident subagent capacity. Exists so tests assert the value
    /// actually reached the coordinator instead of re-asserting the constant.
    pub fn resident_capacity(&self) -> Option<u16> {
        lock_unpoisoned(&self.resource_coordinator).capacity("resident:global")
    }

    pub fn root_task_id(&self, session: &RootSessionId) -> Result<TaskId, RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let root_id = supervisor
            .try_lock()
            .map_err(|_| RuntimeCoordinatorError::Supervisor("session is busy".into()))?
            .root_task_id()
            .clone();
        Ok(root_id)
    }

    /// Deletes the trace rows of terminal tasks past the retention window and
    /// returns how many rows went away.
    ///
    /// This is the daemon's maintenance entry point, called from the minute
    /// tick. The count is observability only: a wedged database is a caller
    /// concern, not a result this method can hide.
    pub fn prune_terminal_traces(
        &self,
        now: DateTime<Utc>,
    ) -> Result<usize, RuntimeCoordinatorError> {
        Ok(lock_unpoisoned(&self.repository).prune_terminal_traces(now)?)
    }

    /// Drops every fork upload whose deadline has passed and returns how many
    /// were reclaimed. Non-blocking, like `prune_terminal_traces`: it only
    /// walks the in-memory map, so the daemon's sweep can call it every minute
    /// without touching the database.
    ///
    /// An expired upload is simply gone, so a late `AppendForkChunk` or
    /// `take_fork_messages` against its token fails with the ordinary "fork
    /// upload token is unknown" error. That is the intended treatment: an
    /// expired token is unknown, never a resurrected upload.
    pub fn prune_expired_fork_uploads(&self, now: Instant) -> usize {
        let mut uploads = lock_unpoisoned(&self.fork_uploads);
        let before = uploads.len();
        uploads.retain(|_, upload| upload.deadline > now);
        before - uploads.len()
    }

    /// Fires all schedules due at `now` into newly isolated root sessions.
    /// The occurrence claim is durable, so repeated daemon ticks cannot create
    /// a duplicate root for the same due time.
    pub fn evaluate_schedules(
        &self,
        now: chrono::DateTime<chrono::Local>,
    ) -> Result<Vec<RootSessionId>, RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        let due = lock_unpoisoned(&self.repository)
            .schedules()?
            .into_iter()
            .filter(|schedule| schedule.state == "active" && schedule.next_run_at <= now)
            .collect::<Vec<_>>();
        let mut sessions = Vec::new();
        for schedule in due {
            let current_minute = now
                .with_second(0)
                .and_then(|value| value.with_nanosecond(0))
                .expect("valid local minute");
            let mut due_at = schedule.next_run_at;
            let mut missed = Vec::new();
            while due_at < current_minute {
                let next = schedule
                    .definition
                    .next_run_after(due_at)
                    .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
                missed.push((due_at, next));
                due_at = next;
            }
            if !missed.is_empty() {
                if schedule.definition.policy.missed_run_policy == MissedRunPolicy::Skip {
                    for (missed_at, next) in missed {
                        lock_unpoisoned(&self.repository).skip_schedule_occurrence(
                            &schedule.id,
                            missed_at,
                            next,
                            "missed",
                        )?;
                    }
                    continue;
                }
                for (missed_at, next) in missed.iter().take(missed.len().saturating_sub(1)) {
                    lock_unpoisoned(&self.repository).skip_schedule_occurrence(
                        &schedule.id,
                        *missed_at,
                        *next,
                        "missed",
                    )?;
                }
                if let Some((latest, _)) = missed.last() {
                    due_at = *latest;
                }
            }
            let next_run_at = schedule
                .definition
                .next_run_after(due_at)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            let session = RootSessionId::new();
            let supervisor = AgentSupervisor::new_with_objective(
                session.clone(),
                schedule.definition.objective.clone(),
            )
            .with_max_direct_children(self.max_direct_children);
            let root_id = supervisor.root_task_id().clone();
            let root_attempt = supervisor
                .task(&root_id)
                .expect("new root task exists")
                .active_attempt()
                .clone();
            let result = lock_unpoisoned(&self.repository).evaluate_schedule_occurrence(
                &schedule.id,
                due_at,
                next_run_at,
                &session,
                &root_id,
                &root_attempt.id,
                &schedule.definition,
            )?;
            if result == ScheduleOccurrenceResult::Fired {
                lock_unpoisoned(&self.supervisors)
                    .insert(session.clone(), Arc::new(AsyncMutex::new(supervisor)));
                sessions.push(session);
            }
        }
        Ok(sessions)
    }

    pub async fn spawn_child(
        &self,
        session: &RootSessionId,
        parent: &TaskId,
    ) -> Result<TaskId, RuntimeCoordinatorError> {
        self.spawn_child_with_objective(
            session,
            parent,
            "Complete the delegated task.".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            // No conversation marker, no inherited sandbox, and no fork: this
            // legacy wrapper predates all three.
            None,
            None,
            None,
        )
        .await
    }

    /// Spawns a child and durably records it.
    ///
    /// `thread_id` is the conversation marker a UI groups subagents by. It is
    /// metadata only: it never gates admission or scheduling. An explicit value
    /// wins; otherwise the child inherits its parent's stored marker, read from
    /// the parent row so inheritance is transitive no matter which entry point
    /// created the intermediate task.
    ///
    /// `fork_token` names a completed fork upload. It is resolved BEFORE the
    /// child row is written: an unknown, incomplete, or mismatched token fails
    /// the spawn outright rather than admitting a child that silently lost its
    /// context.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_child_with_objective(
        &self,
        session: &RootSessionId,
        parent: &TaskId,
        objective: String,
        workspace_mode: ChildWriteMode,
        model: Option<String>,
        workdir: Option<PathBuf>,
        thread_id: Option<String>,
        inherited_sandbox: Option<yi_agent_core::InheritedSandbox>,
        fork_token: Option<String>,
    ) -> Result<TaskId, RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        // Every task-creating path shares this gate. Without it a descendant
        // spawned microseconds after its client's release would be admitted into
        // a tree nobody can reclaim.
        let session_root = self.session_root(session).await?;
        let admission_owner = {
            let clients = lock_unpoisoned(&self.clients);
            clients
                .root_is_open(&session_root.to_string(), &self.generation)
                .map_err(RuntimeCoordinatorError::AdmissionClosed)?;
            clients.owner_of(&session_root.to_string())
        };
        if lock_unpoisoned(&self.repository).queued_task_count()?
            >= Self::DEFAULT_GLOBAL_QUEUED_SUBAGENTS
        {
            return Err(RuntimeCoordinatorError::QueueCapacityExceeded);
        }
        let supervisor = self.supervisor(session)?;
        // Refuse a settled parent here, before `take_fork_messages` consumes the
        // upload: the supervisor enforces the same rule, but by then the token is
        // already gone and the caller's retry would fail with an unhelpful
        // "unknown token" instead of the real reason.
        //
        // An unparseable state falls through to the supervisor's authoritative
        // check rather than refusing: the pre-check is a guard, not the verdict,
        // and wrongly refusing a live parent is worse than one wasted upload.
        // An unknown parent must keep reporting `ParentNotFound` (not a bare SQL
        // "no rows" surfacing as `internal`), so a missing row simply falls
        // through to the supervisor, which owns that verdict.
        let parent_state = lock_unpoisoned(&self.repository).task_state(parent);
        // The role decides whether the historical state is an admission verdict:
        // for a `SessionContainer` it is history, for an `Execution` it is final.
        // The lookup is read inside the same pre-check so a container that is
        // merely stale is not refused, while an unknown/missing role falls
        // through to the supervisor's authoritative check.
        let parent_role = lock_unpoisoned(&self.repository).task_role(parent);
        if let Ok(parent_state) = parent_state
            && let Some(state) = TaskState::from_state_label(&parent_state)
            && !matches!(parent_role, Ok(TaskRole::SessionContainer))
            && classify_terminal(&state) == TerminalKind::Settled
        {
            return Err(RuntimeCoordinatorError::ParentSettled {
                state: parent_state,
            });
        }
        // The other half of the same rule: a container is exempt from its
        // *history*, not from an explicit close. The tombstone outranks the role,
        // so the pre-check reads it beside the role rather than trusting the
        // supervisor's in-memory copy, which a restart rebuilds from this row.
        if matches!(parent_role, Ok(TaskRole::SessionContainer))
            && lock_unpoisoned(&self.repository)
                .session_container(parent)
                .ok()
                .flatten()
                .is_some_and(|record| record.closed)
        {
            return Err(RuntimeCoordinatorError::ParentSettled {
                state: "session_closed".to_string(),
            });
        }
        // A parent names the directory from its own position, so a relative
        // workdir resolves against the parent's workdir, not the daemon's cwd
        // (which is unrelated to any task). Resolving before the spawn means the
        // supervisor stores the absolute path worker start will look up.
        let workdir = workdir.map(|workdir| self.resolve_parent_workdir(parent, &workdir));
        // A coding child needs a recoverable git position. Checked before the
        // task row is written: a refusal must not leave a queued ghost task the
        // caller can neither see nor clean up.
        //
        // Only directories that exist are judged. Without an explicit workdir the
        // child inherits the parent's remembered position, which is the directory
        // a coding child would actually write into; a position the factory
        // synthesizes at start time is not knowable here. A missing directory is
        // the parent's earlier mistake and keeps its own, more precise error from
        // `observe_workdir` rather than being reported as a git problem.
        let inherited_position = workdir.is_none().then(|| {
            self.remembered_task_position(parent)
                .map(|position| position.path)
        });
        let target = match (workdir.as_deref(), inherited_position) {
            (Some(workdir), _) => Some(workdir.to_path_buf()),
            (None, Some(position)) => position,
            (None, None) => None,
        };
        if workspace_mode == ChildWriteMode::Coding
            && let Some(target) = target.as_deref().filter(|target| target.is_dir())
        {
            coding_git_precondition(target).map_err(|reason| {
                // Canonicalized so the message names one path, not two spellings
                // of the same directory (`/var` vs `/private/var` on macOS): the
                // model quotes this back to the user and runs the remedy there.
                RuntimeCoordinatorError::CodingRequiresGit {
                    workdir: target
                        .canonicalize()
                        .unwrap_or_else(|_| target.to_path_buf()),
                    reason,
                }
            })?;
        }
        // Resolve the marker before the child row is written so the inherited
        // value lands in the same INSERT as the row: there is no intermediate
        // state in which the task exists but its marker does not.
        let thread_id = thread_id.or_else(|| {
            lock_unpoisoned(&self.repository)
                .task_thread_id(parent)
                .ok()
                .flatten()
        });
        // Taken before the child row so an unusable token is an explicit refusal
        // rather than a child that exists without the context it was promised.
        // A failed take deliberately leaves the upload untouched on the
        // coordinator: `take_fork_messages` promises a foreign caller cannot
        // destroy the owner's live upload, so this path must not blind-abort it.
        let fork_messages = match fork_token.as_deref() {
            Some(token) => Some(self.take_fork_messages(token, session, parent)?),
            None => None,
        };
        // The parent's root set, read before the child row is written so the
        // inherited set can be handed to the seeding sites below as one value.
        // The value is NOT atomic with the row: `create_child_task_with_attempt_and_objective`
        // has no `extra_roots` parameter, so the row is INSERTed first and the set
        // is written by the guarded UPDATE further down. A crash in that window
        // leaves the child row at `extra_roots = NULL`: the child (and every task
        // later spawned beneath it, since each spawn reads its own parent's row)
        // then runs single-rooted. That asymmetry with `inherited_sandbox` (which
        // rides in the same INSERT) is deliberate here: threading the column
        // through the INSERT would touch every call site for a window that needs a
        // crash between two adjacent statements.
        let parent_extra = lock_unpoisoned(&self.repository)
            .task_extra_roots(parent)
            .unwrap_or_default();
        let child_extra = resolve_extra_roots(None, Some(&parent_extra));
        let (child, depth, attempt) = {
            let mut supervisor = supervisor.lock().await;
            // Read while holding the supervisor: the limit and the spawn that
            // consumes it must be one decision, otherwise a save landing
            // between them would be applied to the wrong admission.
            let limits = self.current_admission_limits()?;
            supervisor.set_max_direct_children(usize::from(limits.direct_children));
            let child = supervisor.spawn_with_objective(
                parent.clone(),
                yi_agent_core::subagent::worker::SpawnRequest::new(
                    objective.clone(),
                    workspace_mode,
                    workdir.clone(),
                ),
            )?;
            let depth = match supervisor
                .task(&child)
                .expect("newly spawned task exists")
                .depth
            {
                yi_agent_core::TaskDepth::Root => 0,
                yi_agent_core::TaskDepth::Child => 1,
                yi_agent_core::TaskDepth::Leaf => 2,
            };
            let attempt = supervisor
                .task(&child)
                .expect("newly spawned task exists")
                .active_attempt()
                .clone();
            if let Some(inherited_sandbox) = inherited_sandbox {
                supervisor.set_inherited_sandbox(&child, inherited_sandbox);
            }
            // Guarded like every other seeding site: an empty set means the same
            // as "never set" (`set_extra_roots` would remove the entry anyway),
            // so skipping the call keeps a no-roots spawn free of any new
            // in-memory write and of the redundant statement below.
            if !child_extra.is_empty() {
                supervisor.set_extra_roots(&child, child_extra.iter().map(PathBuf::from).collect());
            }
            if let Some(fork) = fork_messages {
                supervisor.set_fork_messages(&child, fork);
            }
            (child, depth, attempt)
        };
        // The commit step. Admission is re-checked *inside* the gate, the row is
        // written, and the starting execution is registered before the gate is
        // released -- so a release that lands during this window either sees the
        // child and its slot (and can stop both) or closed admission first (and this
        // commit is refused). Nothing here awaits: the factory is called later.
        let session_root_key = session_root.to_string();
        // Test hook: before the commit, so a test can release the owner and prove the
        // spawn is then refused rather than admitted into a closed tree.
        #[cfg(any(test, feature = "foreground-test-support"))]
        self.foreground_commit_gate
            .hold_at("before_admission_commit")
            .await;
        let (admitted, starting, ()) = {
            let admitted = self.foreground_commit_gate.clone().commit(
                || {
                    self.ensure_admitting()?;
                    self.ensure_root_open(&session_root_key)?;
                    // A root that is only *pending* authentication, or whose
                    // declaration contradicts its rows, may not dispatch. Keeping
                    // this inside the commit check rather than in the caller means a
                    // root cannot be reclassified between "the check passed" and
                    // "the child row exists": `foreground_class` reads the same
                    // durable facts the settlement path reads.
                    self.ensure_root_dispatchable(&session_root)?;
                    Ok(crate::runtime::foreground::AdmissionStamp {
                        root: session_root_key.clone(),
                        owner: admission_owner.clone(),
                        task: child.clone(),
                        attempt: attempt.id.clone(),
                        generation: self.generation.clone(),
                        authority_sequence: 0,
                    })
                },
                |stamp| -> Result<(), crate::repository::RepositoryError> {
                    lock_unpoisoned(&self.repository)
                        .create_child_task_with_attempt_and_objective(
                            &stamp.task,
                            session,
                            parent,
                            depth,
                            &stamp.attempt,
                            attempt.number,
                            "queued",
                            &objective,
                            workspace_mode,
                            model.clone(),
                            thread_id.as_deref(),
                            inherited_sandbox,
                        )?;
                    Ok(())
                },
            );
            match admitted {
                Ok((stamp, permit, ())) => (stamp, permit, ()),
                Err(crate::runtime::foreground::CommitRefusal::Refused(error)) => {
                    // The child was built in the supervisor but no row describes it.
                    // Abandoning it is the only honest outcome: leaving it would make
                    // work enumerable that was never admitted, and a later release
                    // would try to stop a task that does not exist durably.
                    supervisor
                        .lock()
                        .await
                        .abandon_uncommitted_task(&child)
                        .map_err(RuntimeCoordinatorError::Supervisor)?;
                    return Err(error);
                }
                Err(crate::runtime::foreground::CommitRefusal::Commit(error)) => {
                    supervisor
                        .lock()
                        .await
                        .abandon_uncommitted_task(&child)
                        .map_err(RuntimeCoordinatorError::Supervisor)?;
                    return Err(RuntimeCoordinatorError::Repository(error));
                }
            }
        };
        debug_assert_eq!(admitted.task, child);
        // Ownership is recorded immediately after the row, before the gate's
        // exclusion ends: `bind_child_root` takes the clients lock, so calling it
        // inside `register` would nest a lock the caller may already hold.
        //
        // A parent root that was never bound is not a spawn failure. Root binding is
        // an attach-time concern, and many callers (schedules, tests, headless runs)
        // never bind a client at all; refusing the spawn would break every such path
        // for a bookkeeping gap that a release's own enumeration is what defines.
        if let Err(error) = self.bind_child_root(&session_root_key, &child.to_string()) {
            tracing::debug!(
                %child,
                "child ownership was not recorded: {error}"
            );
        }
        // Test hook: the window between "committed" and "factory asked" is where a
        // release must be able to see the child. Nothing is installed in production.
        #[cfg(any(test, feature = "foreground-test-support"))]
        self.foreground_commit_gate
            .hold_at("after_admission_commit")
            .await;
        // Parked until `start_worker` hands it to the factory wrapper. A child that
        // is never started keeps the permit, which keeps the slot visible as
        // starting -- and therefore cancellable by a release.
        lock_unpoisoned(&self.foreground_starting).insert(child.clone(), starting);
        // Persisted beside the row above: an inherited set that lived only in
        // memory would be lost on restart while the row survived, and the two
        // would silently disagree. Skipped when empty so a no-roots spawn
        // issues no statement beyond the pre-change ones (the row's column is
        // already NULL by default) — the baseline stays literally untouched.
        if !child_extra.is_empty() {
            lock_unpoisoned(&self.repository).set_task_extra_roots(&child, &child_extra)?;
        }
        // Auto-registration: the parent prepares the directory (`git worktree
        // add`) and hands over its path; the daemon only records that position.
        // A bad path fails the spawn rather than deferring to worker start, so
        // the parent learns immediately that its workdir was not usable.
        //
        // Read-only children are exempt: `prepare_task_workspace` ignores a
        // read-only task's `workdir` entirely and inherits the nearest
        // ancestor's position, so validating a directory that will never be used
        // only manufactures a failure unrelated to what the task does.
        if workspace_mode == ChildWriteMode::Coding
            && let Some(workdir) = workdir.as_deref()
        {
            let registry = self.factory.worker_workspace_registry().ok_or_else(|| {
                RuntimeCoordinatorError::Supervisor(
                    "coding child requires a prepared-workspace registry".into(),
                )
            })?;
            let observed = registry
                .observe_workdir(workdir)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            registry.register_prepared(&observed);
        }
        if let Some(model) = model {
            supervisor.lock().await.set_model(&child, model);
        }
        Ok(child)
    }

    /// Resolves a spawn `workdir` the way the parent meant it: an absolute path
    /// stands alone, a relative one is taken from the parent task's own workdir.
    fn resolve_parent_workdir(&self, parent: &TaskId, workdir: &Path) -> PathBuf {
        if workdir.is_absolute() {
            return workdir.to_path_buf();
        }
        self.remembered_task_position(parent)
            .map(|position| position.path.join(workdir))
            .unwrap_or_else(|| workdir.to_path_buf())
    }

    /// Performs non-blocking scheduler admission after the task has been
    /// durably queued. A capacity wait is represented by the existing queued
    /// state; a real application worker starts immediately when capacity is
    /// available.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_child_and_admit(
        &self,
        session: &RootSessionId,
        parent: &TaskId,
        objective: String,
        workspace_mode: ChildWriteMode,
        model: Option<String>,
        workdir: Option<PathBuf>,
        thread_id: Option<String>,
        inherited_sandbox: Option<yi_agent_core::InheritedSandbox>,
        fork_token: Option<String>,
    ) -> Result<TaskId, RuntimeCoordinatorError> {
        let child = self
            .spawn_child_with_objective(
                session,
                parent,
                objective,
                workspace_mode,
                model,
                workdir,
                thread_id,
                inherited_sandbox,
                fork_token,
            )
            .await?;
        if self.factory.is_available() {
            match self.start_worker(session, &child).await {
                Ok(()) | Err(RuntimeCoordinatorError::ResidentCapacityExhausted) => {}
                Err(error) => {
                    // The start failed before a factory was asked (workspace
                    // provisioning, a recovery gate, capacity). The slot must not stay
                    // "starting" for the daemon's life: nobody is going to answer for
                    // it, and a release would then report an unproven stop for work
                    // that never existed.
                    self.abandon_foreground_start(&child);
                    return Err(error);
                }
            }
        }
        Ok(child)
    }

    pub async fn start_worker(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        let supervisor_handle = self.supervisor(session)?;
        let mut supervisor = supervisor_handle.lock().await;
        let recovery_boundary = lock_unpoisoned(&self.recovery_contexts).get(task).cloned();
        if recovery_boundary
            .as_ref()
            .is_some_and(|context| !context.recovery_gated && !context.recovery_attested)
        {
            return Err(RuntimeCoordinatorError::Supervisor(
                "recovery-required task must be explicitly resumed".into(),
            ));
        }
        if supervisor.has_worker(task) {
            return Err(RuntimeCoordinatorError::Supervisor(
                "task already owns a worker".into(),
            ));
        }
        let is_subagent = !matches!(
            supervisor
                .task(task)
                .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
                .depth,
            yi_agent_core::TaskDepth::Root
        );
        let attempt = supervisor
            .task(task)
            .expect("worker task exists")
            .active_attempt_id()
            .clone();
        let workspace_mode = supervisor.workspace_mode(task);
        let workspace_assignment = match self.prepare_task_workspace(
            &mut supervisor,
            session,
            task,
            &attempt,
            workspace_mode,
        ) {
            Ok(workspace) => workspace,
            Err(error) => {
                let reason = "workspace_provision_failed";
                let evidence = serde_json::to_string(&serde_json::json!({
                    "reason": reason,
                    "error": error.to_string(),
                }))
                .expect("workspace failure evidence is serializable");
                lock_unpoisoned(&self.repository).transition_task_and_attempt_with_terminal(
                    task,
                    &attempt,
                    "failed",
                    RuntimeEvent::TaskFailed,
                    &evidence,
                )?;
                // The failed row was written above, but the in-memory task is
                // still non-terminal: this reduce is what fails it, and it is
                // exactly that transition which can fire the parent-terminal
                // cascade. The returned ids therefore matter — a live
                // descendant is cancelled in memory here and no reconcile event
                // will ever report it again, so it must be persisted below or
                // it stays `running` while holding its leases. A reduce error
                // is not actionable (the task is already durably failed above)
                // and must not mask the real provisioning error.
                let cascaded = supervisor
                    .fail_task(task, error.to_string())
                    .unwrap_or_default();
                let victims = cascaded.into_iter().filter(|id| *id != *task).collect();
                drop(supervisor);
                self.persist_cascaded_tasks(victims)?;
                return Err(RuntimeCoordinatorError::Supervisor(error.to_string()));
            }
        };
        if is_subagent {
            let parent_id = supervisor
                .task(task)
                .expect("worker task exists")
                .parent_id
                .clone()
                .unwrap_or_else(|| task.clone());
            let already_admitted = lock_unpoisoned(&self.resident_leases).contains_key(task);
            if !already_admitted {
                let already_waiting = lock_unpoisoned(&self.resident_waiting).contains(task);
                let mut coordinator = lock_unpoisoned(&self.resource_coordinator);
                if !already_waiting {
                    coordinator.enqueue_with_priority_for_parent_at(
                        session.clone(),
                        parent_id,
                        task.clone(),
                        ResourceRequest {
                            scope: ResourceScope::Global,
                            key: "resident:global".into(),
                            mode: LeaseMode::Shared,
                            units: 1,
                            deadline: None,
                        },
                        AdmissionPriority::Normal,
                        Utc::now(),
                    );
                    lock_unpoisoned(&self.resident_waiting).insert(task.clone());
                }
                // Safe point: a save that landed while this task waited is
                // visible here, and one that lands after this grant must not
                // revoke a lease that already exists. The capacity is written
                // into the live coordinator, so the queued entries evaluated
                // below (including other tasks) use the same value.
                let limits = self.current_admission_limits()?;
                coordinator.set_capacity("resident:global", limits.resident_subagents);
                let Some(lease) = coordinator.grant_next("resident:global") else {
                    return Err(RuntimeCoordinatorError::ResidentCapacityExhausted);
                };
                let admitted_task = lease.task_id.clone();
                lock_unpoisoned(&self.resident_waiting).remove(&admitted_task);
                lock_unpoisoned(&self.resident_leases)
                    .insert(admitted_task.clone(), lease.lease_id);
                lock_unpoisoned(&self.resident_tasks).insert(admitted_task.clone());
                drop(coordinator);
                if let Err(error) = self.persist_resident_cursor() {
                    self.release_resident_lease(&admitted_task);
                    return Err(error);
                }
                if admitted_task != *task {
                    return Err(RuntimeCoordinatorError::ResidentCapacityExhausted);
                }
            }
        }
        let gate = recovery_boundary
            .as_ref()
            .filter(|context| context.recovery_gated)
            .cloned();
        if let Some(gate) = gate {
            match self.factory.preflight_recovery(WorkerRecoveryPreflight {
                task_id: task.clone(),
                attempt_id: attempt.clone(),
                context: gate.worker_context(),
            }) {
                WorkerRecoveryPreflightResult::Attested(attestation) => {
                    lock_unpoisoned(&self.repository).attest_recovery_gate(
                        task,
                        &attempt,
                        &attestation,
                    )?;
                    lock_unpoisoned(&self.recovery_contexts).remove(task);
                }
                WorkerRecoveryPreflightResult::Conflict(reason) => {
                    let affected = supervisor
                        .record_recovery_conflict(task, reason.clone())
                        .map_err(RuntimeCoordinatorError::Supervisor)?;
                    let evidence = serde_json::to_string(&serde_json::json!({
                        "reason": "recovery_conflict",
                        "evidence": reason,
                    }))
                    .expect("recovery conflict payload is serializable");
                    lock_unpoisoned(&self.repository).transition_task_and_attempt_with_terminal(
                        task,
                        &attempt,
                        "blocked",
                        RuntimeEvent::TaskBlocked,
                        &evidence,
                    )?;
                    // The durable row above covers `task` itself. Reducing the
                    // conflict also settled the task in memory (`Blocked` is a
                    // settled terminal), which cascaded its live descendants.
                    // `reconcile` skips tasks it already finds terminal, so
                    // these victims would otherwise stay `running` while
                    // holding leases. Persist and release them while the
                    // supervisor guard is still held, mirroring the watchdog
                    // path, so no concurrent retry can swap a victim's active
                    // attempt and defeat the guarded write.
                    let victims = affected.into_iter().filter(|id| id != task).collect();
                    self.persist_cascaded_tasks(victims)?;
                    lock_unpoisoned(&self.recovery_contexts).remove(task);
                    if is_subagent {
                        self.release_resident_lease(task);
                    }
                    return Ok(());
                }
            }
        }
        let mut recovery_request = WorkerStart::new(task.clone(), attempt.clone(), session.clone());
        if let Some(workspace) = workspace_assignment.clone() {
            recovery_request = recovery_request.with_workspace(workspace);
        }
        // The probe used to carry no root set. Populate it from the supervisor so
        // this request is structurally consistent with the one the worker
        // actually starts from (`AgentSupervisor`'s assembly): the factory's
        // `recovery_context_for` sees the same view of the task, and a future
        // `WorkerStart` field has a defined answer here instead of silently
        // defaulting.
        recovery_request =
            recovery_request.with_extra_roots(supervisor.extra_roots(task).unwrap_or_default());
        let mut recovery_context = self.factory.recovery_context_for(&recovery_request);
        if workspace_assignment.is_none()
            && let Some(workspace) = supervisor
                .task(task)
                .expect("worker task exists")
                .workspace
                .as_ref()
        {
            recovery_context.workspace_lease_id = Some(format!("workspace:{workspace}"));
        }
        let admission = {
            lock_unpoisoned(&self.repository)
                .transition_task_and_attempt_with_recovery_context_and_resident_lease(
                    task,
                    &attempt,
                    "running",
                    RuntimeEvent::TaskStarted,
                    &recovery_context,
                    is_subagent.then_some("resident:global"),
                )
        };
        if let Err(error) = admission {
            if is_subagent {
                self.release_resident_lease(task);
            }
            return Err(RuntimeCoordinatorError::Repository(error));
        }
        lock_unpoisoned(&self.recovery_contexts).remove(task);
        let provider_turn_gate = self
            .provider_turn_admissions
            .as_ref()
            .and_then(|admissions| {
                self.provider_profile_id.as_ref().map(|profile_id| {
                    Arc::new(RuntimeProviderTurnGate {
                        admissions: Arc::clone(admissions),
                        root_id: session.clone(),
                        parent_id: supervisor
                            .task(task)
                            .expect("worker task exists")
                            .parent_id
                            .clone()
                            .unwrap_or_else(|| task.clone()),
                        task_id: task.clone(),
                        profile_id: profile_id.clone(),
                        supervisor: Arc::clone(&supervisor_handle),
                    }) as Arc<dyn ProviderTurnGate>
                })
            });
        let workspace_factory =
            workspace_assignment
                .clone()
                .map(|workspace| WorkspaceAssignedFactory {
                    inner: self.factory.as_ref(),
                    workspace,
                });
        let worker_factory: &dyn AgentWorkerFactory = workspace_factory
            .as_ref()
            .map(|factory| factory as &dyn AgentWorkerFactory)
            .unwrap_or_else(|| self.factory.as_ref());
        // The factory is wrapped so "user code may start" is a permission: the
        // wrapper refuses before delegating when the slot was released, installs the
        // slot's cancellation token on the worker it starts, and settles the slot on
        // failure or cancellation. Without the wrapper a release could cancel a slot
        // whose `Start` frame had already been sent.
        let permit = match lock_unpoisoned(&self.foreground_starting).remove(task) {
            Some(permit) => permit,
            // A root task is created by its supervisor rather than by a spawn, so it
            // has no commit to ride on. It still gets a slot: otherwise the first
            // execution of a session would be the one a release cannot see.
            None => {
                let root = supervisor.root_task_id().to_string();
                let owner = lock_unpoisoned(&self.clients).owner_of(&root);
                self.foreground_commit_gate
                    .begin_root_start(task.clone(), root, owner)
            }
        };
        let admitted_factory = crate::runtime::foreground::AdmittedWorkerFactory {
            inner: worker_factory,
            permit,
        };
        let start_outcome = supervisor
            .start_worker_with_provider_turn_gate(&admitted_factory, task, provider_turn_gate)
            .await;
        if let Err(error) = start_outcome {
            let (message, affected) = match error {
                WorkerStartError::Factory { message, affected } => (message, affected),
                WorkerStartError::Catalogue(message) => (message, Vec::new()),
            };
            let terminal = serde_json::to_string(&serde_json::json!({
                "reason": "worker_start_failed",
                "error": message,
            }))
            .expect("worker start failure payload is serializable");
            lock_unpoisoned(&self.repository).transition_task_and_attempt_with_terminal(
                task,
                &attempt,
                "failed",
                RuntimeEvent::TaskFailed,
                &terminal,
            )?;
            // The factory failure cascaded every live descendant of `task` in
            // memory. `reconcile` skips tasks already terminal, so no event will
            // ever report them again: persist each victim from the id list the
            // supervisor returned, or it stays `running` while holding leases.
            let victims = affected.into_iter().filter(|id| id != task).collect();
            self.persist_cascaded_tasks(victims)?;
            if is_subagent {
                self.release_resident_lease(task);
            }
            return Err(RuntimeCoordinatorError::Supervisor(message));
        }
        Ok(())
    }

    fn workspace_service_for(
        &self,
        session: &RootSessionId,
    ) -> Option<Arc<dyn yi_agent_core::subagent::worker::WorkerWorkspaceProvider>> {
        lock_unpoisoned(&self.application_root_workspace_services)
            .get(session)
            .cloned()
            .or_else(|| self.workspace_service.clone())
    }

    /// The nearest ancestor task's workspace, if any, walking `parent_id`
    /// upward. Used as the read-only execution root so a read-only child sees
    /// its parent's current view rather than a clean baseline.
    /// The workdir a task was given at spawn time, read from its live supervisor.
    ///
    /// Best-effort: a supervisor that is busy or gone yields `None` rather than
    /// blocking, because the only caller renders a delivery diff.
    fn supervisor_workdir_for(
        &self,
        task: &TaskId,
    ) -> Result<Option<std::path::PathBuf>, RuntimeCoordinatorError> {
        let session = {
            let repository = lock_unpoisoned(&self.repository);
            repository
                .task_detail(task)?
                .session_id
                .parse::<RootSessionId>()
        };
        let Ok(session) = session else {
            return Ok(None);
        };
        let supervisor = lock_unpoisoned(&self.supervisors).get(&session).cloned();
        let Some(supervisor) = supervisor else {
            return Ok(None);
        };
        let Ok(supervisor) = supervisor.try_lock() else {
            return Ok(None);
        };
        Ok(supervisor.spawn_workdir(task))
    }

    fn nearest_ancestor_workspace(
        &self,
        supervisor: &AgentSupervisor,
        task: &TaskId,
    ) -> Result<Option<WorkerWorkspace>, RuntimeCoordinatorError> {
        let mut current = supervisor
            .task(task)
            .and_then(|task| task.parent_id.clone());
        while let Some(ancestor) = current {
            // A parent's position is the workdir it runs in, remembered in the
            // supervisor. Nothing is persisted, so an ancestor with no workdir
            // has simply not run yet.
            if let Some(workdir) = supervisor.spawn_workdir(&ancestor) {
                return Ok(Some(in_place_workspace_at(workdir.clone(), workdir)));
            }
            current = supervisor
                .task(&ancestor)
                .and_then(|task| task.parent_id.clone());
        }
        Ok(None)
    }

    fn prepare_task_workspace(
        &self,
        supervisor: &mut AgentSupervisor,
        session: &RootSessionId,
        task: &TaskId,
        attempt: &AttemptId,
        workspace_mode: ChildWriteMode,
    ) -> Result<Option<WorkerWorkspace>, RuntimeCoordinatorError> {
        let Some(provider) = self.workspace_service_for(session) else {
            return Ok(None);
        };
        // A coding task runs where its parent prepared it, when the parent handed
        // over a `workdir`. Without one it runs in place: the runtime resolves a
        // path, it never creates a directory. A read-only task inherits the
        // nearest ancestor's path.
        if workspace_mode == ChildWriteMode::ReadOnly {
            // A read-only task runs in place: it inherits the nearest ancestor's
            // path and records no workspace of its own.
            let parent = self.nearest_ancestor_workspace(supervisor, task)?;
            let workspace = provider
                .read_only_workspace(parent.as_ref(), task)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            supervisor
                .assign_workspace(task, workspace.lease_id.clone())
                .map_err(RuntimeCoordinatorError::Supervisor)?;
            self.remember_task_position(task, &workspace);
            return Ok(Some(workspace));
        }
        // A coding task runs where its parent prepared it, when the parent handed
        // over a `workdir`; without one it falls back to an in-place path. Either
        // way the runtime resolves a path, it never creates a directory.
        let workspace = match supervisor.spawn_workdir(task) {
            Some(workdir) => provider.workspace_in(task, &workdir),
            None => provider.in_place_workspace(session, task, attempt),
        }
        .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        // The position lives only in the supervisor: nothing about it is
        // persisted, so there is no row to write and no worktree to own.
        supervisor
            .assign_workspace(task, workspace.lease_id.clone())
            .map_err(RuntimeCoordinatorError::Supervisor)?;
        self.remember_task_position(task, &workspace);
        Ok(Some(workspace))
    }

    /// Remembers where a task runs for this process's lifetime.
    fn remember_task_position(&self, task: &TaskId, workspace: &WorkerWorkspace) {
        lock_unpoisoned(&self.task_positions).insert(task.clone(), workspace.clone());
    }

    /// The position a task was last given in this process, if any.
    fn remembered_task_position(&self, task: &TaskId) -> Option<WorkerWorkspace> {
        lock_unpoisoned(&self.task_positions).get(task).cloned()
    }

    pub async fn retry_task(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        let supervisor = self.supervisor(session)?;
        let attempt = supervisor
            .lock()
            .await
            .retry_task(task)
            .map_err(RuntimeCoordinatorError::Supervisor)?;
        {
            let mut repository = lock_unpoisoned(&self.repository);
            repository.activate_successor_attempt(
                task,
                &attempt.id,
                attempt.number,
                "queued",
                RuntimeEvent::TaskQueued,
            )?;
        }
        if self.factory.is_available() {
            self.start_worker(session, task).await?;
        }
        Ok(())
    }

    /// Resumes the children a daemon restart interrupted, once, at boot.
    ///
    /// The startup sweep parks every interrupted execution in
    /// `recovery_required`, which is terminal: nothing schedules it again, so
    /// without this it sits there forever and its parent waits on a child that
    /// can never answer. There are two honest outcomes and this applies whichever
    /// one is true:
    ///
    /// * the factory can run work, so the child is resumed and gets a fresh
    ///   attempt -- the delegation the user asked for continues by itself;
    /// * it cannot (or resuming fails), so the child is failed with a reason that
    ///   says *why*, which is the only form `wait_agent` / `inspect_agent` can
    ///   act on. A parked task that never reports is a hang, not a status.
    ///
    /// Supervisor state, not supervisor objects, is the source of truth here:
    /// boot has no supervisors yet (they are hydrated lazily when a host
    /// re-attaches), so the interrupted set has to come from the store.
    ///
    /// Managed roots are skipped. Their admission is closed at boot and only a
    /// fresh authorization reopens it, so a project connection that comes back
    /// will re-attach; treating every heartbeat as "interrupted" would churn
    /// conversations that are merely idle.
    ///
    /// Never fails: this runs during startup, and refusing to boot because one
    /// child could not be tidied would be a worse outcome than a daemon that
    /// starts and reports what it could not recover.
    pub async fn auto_recover_interrupted_children(&self) {
        let interrupted = match lock_unpoisoned(&self.repository).interrupted_children() {
            Ok(interrupted) => interrupted,
            Err(error) => {
                tracing::warn!(%error, "could not list interrupted subagents at startup");
                return;
            }
        };
        if interrupted.is_empty() {
            return;
        }
        let resumable = self.factory.is_available();
        let mut resumed = 0usize;
        let mut failed = 0usize;
        for (session, task) in interrupted {
            // A resumed child is only worth starting under a supervisor that
            // exists; boot has none, so one is hydrated on demand. A factory that
            // cannot run work fails instead of instantiating a supervisor no
            // worker will ever be attached to.
            if resumable && self.ensure_attached_supervisor(&session).await {
                match self.resume_task(&session, &task).await {
                    Ok(()) => {
                        resumed += 1;
                        tracing::info!(%task, %session, "resumed an interrupted subagent after restart");
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(
                            %task,
                            %session,
                            %error,
                            "an interrupted subagent could not be resumed; failing it instead"
                        );
                    }
                }
            }
            if self.fail_interrupted_child(&session, &task).await {
                failed += 1;
            }
        }
        if resumed > 0 || failed > 0 {
            tracing::info!(
                resumed,
                failed,
                "startup recovery settled interrupted subagents"
            );
        }
    }

    /// Hydrates the supervisor for `session` from the store, if it is not there yet.
    ///
    /// Returns whether the session now has one. The supervisor a boot-time resume
    /// needs is the same one a host re-attach builds, so this deliberately routes
    /// through the one hydration path rather than constructing a second, subtly
    /// different supervisor for recovery, and restores the project workspace
    /// service and extra roots recorded on the attachment.
    async fn ensure_attached_supervisor(&self, session: &RootSessionId) -> bool {
        if lock_unpoisoned(&self.supervisors).contains_key(session) {
            return true;
        }
        let attachment =
            lock_unpoisoned(&self.repository).application_root_attachment_for_session(session);
        let Ok(Some(attachment)) = attachment else {
            return false;
        };
        if let Some(workspace_root) = attachment.workspace_root.as_deref()
            && let Some(service) = self
                .factory
                .workspace_service_for_project(Path::new(workspace_root))
        {
            if let Ok(workspace) = service.read_only_workspace(None, &attachment.root_task_id) {
                self.remember_task_position(&attachment.root_task_id, &workspace);
            }
            lock_unpoisoned(&self.application_root_workspace_services)
                .insert(attachment.root_session_id.clone(), service);
        }
        if self
            .ensure_application_root_supervisor(&attachment)
            .is_err()
        {
            return false;
        }
        let recorded_roots =
            lock_unpoisoned(&self.repository).task_extra_roots(&attachment.root_task_id);
        if let Ok(recorded_roots) = recorded_roots
            && !recorded_roots.is_empty()
            && let Ok(supervisor) = self.supervisor(&attachment.root_session_id)
        {
            supervisor.lock().await.set_extra_roots(
                &attachment.root_task_id,
                recorded_roots.iter().map(PathBuf::from).collect(),
            );
        }
        true
    }

    /// Fails one interrupted child with a reason that names the restart, and
    /// persists both the task and its active attempt.
    ///
    /// `RecoveryRequired` has no outgoing edge in the state machine -- it is a
    /// parked, resumable state, and parking is the whole contract. So there is no
    /// "fail it in place" shortcut: the only legal route back to a settled state is
    /// `RecoveryRequired -> Queued -> Running -> Failed`, i.e. a successor attempt
    /// that is admitted and then dies at once. When a preceding `resume_task`
    /// already created that successor attempt and moved the task to `Queued` before
    /// failing to start a worker (for instance, resident capacity exhaustion), this
    /// finishes failing that successor attempt directly instead of calling
    /// `retry_task` a second time.
    ///
    /// Every step is mirrored in memory and in the repository, in the same order
    /// `resume_task` uses, so a reduce error can never leave the daemon holding a
    /// state the row disagrees with.
    async fn fail_interrupted_child(&self, session: &RootSessionId, task: &TaskId) -> bool {
        if !self.ensure_attached_supervisor(session).await {
            // Nothing can be said about a task whose session no longer hydrates;
            // the orphan sweep is the path that owns those rows.
            tracing::warn!(
                %task,
                %session,
                "an interrupted subagent belongs to a session that no longer hydrates; leaving it to the orphan sweep"
            );
            return false;
        }
        let Ok(supervisor) = self.supervisor(session) else {
            return false;
        };
        let mut supervisor = supervisor.lock().await;
        let Some(existing) = supervisor.task(task) else {
            return false;
        };
        let (attempt_id, needs_start) = match existing.state() {
            TaskState::RecoveryRequired(_) => {
                // Step 1: park -> queued, with a fresh attempt. This is the reducer's
                // own retry path, so the in-memory task and the successor id stay in
                // step.
                let Ok(successor) = supervisor.retry_task(task) else {
                    return false;
                };
                if lock_unpoisoned(&self.repository)
                    .activate_successor_attempt(
                        task,
                        &successor.id,
                        successor.number,
                        "queued",
                        RuntimeEvent::TaskQueued,
                    )
                    .is_err()
                {
                    return false;
                }
                (successor.id, true)
            }
            TaskState::Queued => {
                // `resume_task` already activated a successor attempt and parked the
                // row in `recovery_gated`/`queued` before `start_worker` failed
                // without settling the task (e.g. resident capacity exhausted). Fail
                // that active attempt directly instead of trying to retry a non-terminal
                // task.
                (existing.active_attempt_id().clone(), true)
            }
            TaskState::Running => (existing.active_attempt_id().clone(), false),
            _ => {
                // Already settled into another terminal state (e.g. `start_worker`
                // failed the task itself when the factory returned a startup error).
                return false;
            }
        };
        // Step 2: queued -> running. `start_task` is the same admission a scheduled
        // worker gets; nothing starts a real worker here, the attempt is only being
        // advanced far enough to carry a terminal failure.
        if needs_start && supervisor.start_task(task).is_err() {
            return false;
        }
        let evidence = match serde_json::to_string(&serde_json::json!({
            "reason": "interrupted_by_restart",
            "error": INTERRUPTED_CHILD_MESSAGE,
        })) {
            Ok(evidence) => evidence,
            Err(_) => return false,
        };
        // Step 3: commit the failure on the active attempt. Leases the
        // interrupted attempt still held are released by this same transaction,
        // which is what stops a dead child from pinning a workspace.
        let committed = lock_unpoisoned(&self.repository)
            .transition_task_and_attempt_with_terminal(
                task,
                &attempt_id,
                "failed",
                RuntimeEvent::TaskFailed,
                &evidence,
            );
        // In memory the task is still `Running`, so the reducer will accept the
        // failure. Doing this even when the commit above reported an error keeps
        // the daemon's view terminal: a child reported as failed in memory while
        // its row still says queued is recoverable on the next open, whereas a
        // child left `Running` in memory with no worker is a hang.
        let cascaded = supervisor
            .fail_task(task, INTERRUPTED_CHILD_MESSAGE)
            .unwrap_or_default();
        let victims: Vec<TaskId> = cascaded.into_iter().filter(|id| id != task).collect();
        drop(supervisor);
        lock_unpoisoned(&self.recovery_contexts).remove(task);
        if committed.is_err() {
            // The successor guard could not match (a concurrent writer moved the
            // row), so force the label without the attempt guard. Losing the exact
            // attempt row is acceptable; leaving the task non-terminal is not.
            let forced = lock_unpoisoned(&self.repository).transition_task(
                task,
                "failed",
                RuntimeEvent::TaskFailed,
            );
            if forced.is_err() {
                tracing::warn!(
                    %task,
                    %session,
                    "could not persist the failure of an interrupted subagent"
                );
                return false;
            }
        }
        let _ = self.persist_cascaded_tasks(victims);
        tracing::info!(
            %task,
            %session,
            "failed an interrupted subagent that could not be resumed after restart"
        );
        true
    }

    /// Applies a durable watchdog terminal decision and stops the corresponding
    /// worker. The repository transaction is the authority for duplicate scans.
    pub async fn record_watchdog_terminal(
        &self,
        session: &RootSessionId,
        task: &TaskId,
        terminal: WatchdogTerminal,
        evidence: WatchdogEvidence,
    ) -> Result<bool, RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        let attempt = supervisor
            .task(task)
            .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
            .active_attempt_id()
            .clone();
        let outcome = lock_unpoisoned(&self.repository).record_watchdog_terminal_with_policy(
            task,
            &attempt,
            terminal.clone(),
            &evidence,
        )?;
        match outcome {
            crate::repository::WatchdogTerminalOutcome::Committed { .. } => {}
            crate::repository::WatchdogTerminalOutcome::StaleSnapshot => return Ok(false),
            // A container is not governed by worker budgets. Say so rather than
            // reporting "nothing to do": a silent skip is indistinguishable from a
            // watcher that never ran.
            crate::repository::WatchdogTerminalOutcome::ForegroundContainer => {
                tracing::debug!(
                    %task,
                    "watchdog verdict skipped: the root is a foreground container"
                );
                return Ok(false);
            }
            crate::repository::WatchdogTerminalOutcome::ClosedRoot { reason } => {
                tracing::warn!(
                    %task,
                    %reason,
                    "watchdog verdict refused: the root may not accept business"
                );
                return Ok(false);
            }
        }

        // The repository transaction above durably recorded the watchdog
        // terminal for `task` itself; this reduction additionally settles the
        // parent-terminal cascade in memory. Its tail (the cascade victims) has
        // never been persisted, so collect the victims while the supervisor
        // borrow is live and persist + release each one below. `affected` always
        // contains `task` first, which the transaction above already handled.
        let affected = match terminal {
            WatchdogTerminal::Stalled => supervisor.stall_task(
                task,
                CoreWatchdogEvidence {
                    last_meaningful_event_id: evidence.last_meaningful_event_id,
                    last_meaningful_at: evidence.last_meaningful_at,
                    elapsed_secs: evidence.elapsed_secs,
                    current_wait: evidence.current_wait.as_ref().map(|wait| {
                        yi_agent_core::subagent::task::ResourceWait(wait.resource_key.clone())
                    }),
                },
            ),
            WatchdogTerminal::TimedOut(kind) => supervisor.timeout_task(task, kind),
            WatchdogTerminal::BudgetExhausted(kind) => supervisor.exhaust_task_budget(task, kind),
        }
        .map_err(RuntimeCoordinatorError::Supervisor)?;
        // Drop the guard only after the victims are persisted. A concurrent
        // `retry_task` / `resume_task` for a victim needs the same supervisor,
        // so it cannot install a successor attempt in the window between the
        // reduction above and the guarded writes below. Releasing the guard
        // first would let the retry rewrite the victim's active attempt before
        // the write, failing its `active_attempt_id = ?` guard and stranding the
        // victim `running` with an active lease — the same shape `cancel_task`
        // avoids by holding its guard until the writes are done.
        let victims = affected.into_iter().filter(|id| id != task).collect();
        self.persist_cascaded_tasks(victims)?;
        drop(supervisor);
        self.release_resident_lease(task);
        Ok(true)
    }

    /// Evaluates durable watchdog snapshots without holding either coordinator
    /// mutex across an await. The terminal transaction makes repeated scans
    /// idempotent even when another scan wins the race.
    pub async fn evaluate_watchdogs(
        &self,
        now: DateTime<Utc>,
    ) -> Result<usize, RuntimeCoordinatorError> {
        // 只有「取快照列表」失败才算整轮失败；单条快照处理失败必须隔离，
        // 否则一个未 hydrate 的会话会让它后面所有 attempt 都逃过判定。
        let watchdogs = lock_unpoisoned(&self.repository).active_attempt_watchdogs()?;
        let mut terminal_count = 0;

        for watchdog in watchdogs {
            let Some(outcome) = evaluate_watchdog(
                &watchdog.snapshot.limits,
                &watchdog.snapshot.observation,
                now,
            ) else {
                continue;
            };
            let terminal = match outcome {
                WatchdogOutcome::Stalled => WatchdogTerminal::Stalled,
                WatchdogOutcome::TimedOut(kind) => WatchdogTerminal::TimedOut(kind),
                WatchdogOutcome::BudgetExhausted(kind) => WatchdogTerminal::BudgetExhausted(kind),
            };
            let elapsed_secs = now
                .signed_duration_since(watchdog.snapshot.observation.last_meaningful_at)
                .num_seconds()
                .max(0) as u64;
            let evidence = WatchdogEvidence {
                last_meaningful_event_id: watchdog.snapshot.last_meaningful_event_id,
                last_meaningful_at: watchdog.snapshot.observation.last_meaningful_at,
                elapsed_secs,
                current_wait: watchdog.snapshot.current_wait.clone(),
            };
            match self
                .record_watchdog_terminal(
                    &watchdog.session_id,
                    &watchdog.task_id,
                    terminal,
                    evidence,
                )
                .await
            {
                Ok(true) => terminal_count += 1,
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    session = %watchdog.session_id,
                    task = %watchdog.task_id,
                    error = %error,
                    "watchdog verdict could not be applied; other attempts continue"
                ),
            }
        }
        Ok(terminal_count)
    }

    pub async fn cancel_task(
        &self,
        session: &RootSessionId,
        task: &TaskId,
        recursive: bool,
    ) -> Result<(), RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        let cancelled = supervisor
            .cancel_task_tree(task, recursive)
            .map_err(RuntimeCoordinatorError::Supervisor)?;
        let cancelled_attempts = cancelled
            .iter()
            .map(|task| {
                let attempt = supervisor
                    .task(task)
                    .expect("cancelled task exists")
                    .active_attempt_id()
                    .clone();
                (task.clone(), attempt)
            })
            .collect::<Vec<_>>();
        // Capture proofs before the transition: the reducer drops the worker
        // handle (and its proof) as it records the terminal state.
        let confirmations = supervisor.worker_stop_confirmations();
        let awaiting_stop = {
            // Scoped so the repository guard is provably gone before both
            // `release_resident_lease` (which locks `resource_coordinator`,
            // avoiding lock-order inversion with `ProviderTurnAdmissions`) and
            // the async wait below.
            let mut confirmed_releases = Vec::new();
            let mut awaiting_stop = Vec::new();
            {
                let mut repository = lock_unpoisoned(&self.repository);
                for (task, attempt) in cancelled_attempts {
                    repository.transition_task_and_attempt_with_terminal(
                        &task,
                        &attempt,
                        "cancelled",
                        RuntimeEvent::TaskCancelled,
                        r#"{"reason":"cancelled"}"#,
                    )?;
                    // Cancellation is the *request*. The lease may go only once the
                    // execution is proven gone; otherwise a replacement task can start
                    // writing the worktree while the cancelled thread still runs.
                    let confirmed = confirmations
                        .get(&task)
                        .is_some_and(StopConfirmation::is_stopped);
                    if confirmed {
                        confirmed_releases.push(task);
                    } else {
                        self.remember_pending_stop(
                            &task,
                            &attempt.to_string(),
                            confirmations.get(&task),
                            false,
                        );
                        awaiting_stop.push(task);
                    }
                }
            }
            for task in confirmed_releases {
                self.release_resident_lease(&task);
            }
            awaiting_stop
        };
        if !awaiting_stop.is_empty() {
            self.await_confirmed_stops(&awaiting_stop, STOP_CONFIRMATION_GRACE)
                .await;
            self.release_confirmed_stops();
        }
        Ok(())
    }

    /// The live (non-terminal) children a conversation owns.
    ///
    /// Exposed so a caller can ask "does this conversation still have work?"
    /// without cancelling it. Roots are never tagged with a conversation, so a
    /// shared directory's root is never counted here.
    pub fn active_thread_children(
        &self,
        thread_id: &str,
    ) -> Result<Vec<TaskId>, RuntimeCoordinatorError> {
        Ok(lock_unpoisoned(&self.repository).active_children_for_thread(thread_id)?)
    }

    /// Cancels every live child a conversation owns, leaving its directory
    /// siblings and the shared root untouched.
    ///
    /// The work is per task and reuses [`Self::cancel_task`], so leases and
    /// unmerged deliveries are accounted for by the same path a single-task
    /// cancel uses. Returns the tasks that were cancelled; an empty result
    /// means the conversation had nothing live, which is not an error.
    pub async fn cancel_thread_tasks(
        &self,
        session: &RootSessionId,
        thread_id: &str,
    ) -> Result<Vec<TaskId>, RuntimeCoordinatorError> {
        let targets = lock_unpoisoned(&self.repository).active_children_for_thread(thread_id)?;
        for task in &targets {
            self.cancel_task(session, task, true).await?;
        }
        Ok(targets)
    }

    pub async fn pause_task(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<(), RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        supervisor
            .lock()
            .await
            .pause_task(task, PauseReason("paused by user".into()))
            .map_err(RuntimeCoordinatorError::Supervisor)?;
        lock_unpoisoned(&self.repository).append_event(task, RuntimeEvent::TaskPauseRequested)?;
        Ok(())
    }

    pub async fn resume_task(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        let supervisor = self.supervisor(session)?;
        let already_prepared = lock_unpoisoned(&self.recovery_contexts)
            .get(task)
            .is_some_and(|context| context.recovery_gated || context.recovery_attested);
        let recovery_attempt = {
            let mut supervisor = supervisor.lock().await;
            if already_prepared {
                None
            } else if matches!(
                supervisor.task(task).map(|task| task.state()),
                Some(yi_agent_core::TaskState::RecoveryRequired(_))
            ) {
                Some(
                    supervisor
                        .resume_recovery_task(task)
                        .map_err(RuntimeCoordinatorError::Supervisor)?,
                )
            } else {
                supervisor
                    .resume_task(task)
                    .map_err(RuntimeCoordinatorError::Supervisor)?;
                None
            }
        };
        {
            let mut repository = lock_unpoisoned(&self.repository);
            if let Some(attempt) = recovery_attempt {
                repository.activate_successor_attempt(
                    task,
                    &attempt.id,
                    attempt.number,
                    "recovery_gated",
                    RuntimeEvent::TaskQueued,
                )?;
                lock_unpoisoned(&self.recovery_contexts)
                    .entry(task.clone())
                    .or_default()
                    .recovery_gated = true;
            } else if !already_prepared {
                repository.transition_task(task, "queued", RuntimeEvent::TaskQueued)?;
            }
        }
        if self.factory.is_available() {
            self.start_worker(session, task).await?;
        }
        Ok(())
    }

    /// Records a tool/security permission wait through both durable and
    /// reducer-owned state before it becomes visible to control clients.
    pub async fn request_permission(
        &self,
        session: &RootSessionId,
        task: &TaskId,
        request: PermissionRequestId,
        payload_json: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        let attempt = supervisor
            .task(task)
            .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
            .active_attempt_id()
            .clone();
        if !matches!(
            supervisor.task(task).map(|task| task.state()),
            Some(TaskState::Running)
        ) {
            return Err(RuntimeCoordinatorError::Supervisor(
                "permission requests require a running task".into(),
            ));
        }
        lock_unpoisoned(&self.repository).request_permission(
            task,
            &attempt,
            &request,
            payload_json,
        )?;
        supervisor
            .request_permission(task, request)
            .map_err(RuntimeCoordinatorError::Supervisor)?;
        Ok(())
    }

    /// Applies a daemon-owned local-user decision. The request itself resolves
    /// its task and session, so an IPC caller cannot impersonate a task actor.
    pub async fn resolve_permission(
        &self,
        request: &PermissionRequestId,
        decision: PermissionDecision,
    ) -> Result<(), RuntimeCoordinatorError> {
        let (task, session) = {
            let repository = lock_unpoisoned(&self.repository);
            let task = repository.pending_permission_task(request)?;
            let session = repository
                .task_detail(&task)?
                .session_id
                .parse()
                .map_err(|_| {
                    RuntimeCoordinatorError::Supervisor(
                        "persisted task has an invalid session ID".into(),
                    )
                })?;
            (task, session)
        };
        let supervisor = self.supervisor(&session)?;
        let mut supervisor = supervisor.lock().await;
        if !matches!(
            supervisor.task(&task).map(|task| task.state()),
            Some(TaskState::WaitingForPermission(expected)) if expected == request
        ) {
            return Err(RuntimeCoordinatorError::Supervisor(
                "permission request does not match the active task wait".into(),
            ));
        }
        // Unix-domain IPC peer authentication establishes this local principal;
        // control clients never get to choose an arbitrary task identity.
        lock_unpoisoned(&self.repository).resolve_permission(
            request,
            decision.clone(),
            r#"{"kind":"local_user","source":"daemon"}"#,
        )?;
        supervisor
            .resolve_permission(&task, request.clone(), decision.clone())
            .map_err(RuntimeCoordinatorError::Supervisor)?;
        if matches!(decision, PermissionDecision::Deny)
            && !matches!(
                supervisor.task(&task).expect("task was checked").depth,
                yi_agent_core::TaskDepth::Root
            )
        {
            drop(supervisor);
            self.release_resident_lease(&task);
        }
        Ok(())
    }

    /// The change a delivered child introduced, as a unified diff.
    ///
    /// Recomputes the diff from the child's delivered commit rather than
    /// echoing the child's own report, so a caller can inspect the change. Returns `None` when git cannot produce
    /// one: no commit, no recorded worktree, or a worktree already reclaimed.
    pub fn delivery_diff(&self, task: &TaskId) -> Result<Option<String>, RuntimeCoordinatorError> {
        let (repository_root, path, delivery) = {
            let Some(workdir) = self.supervisor_workdir_for(task)? else {
                return Ok(None);
            };
            let repository = lock_unpoisoned(&self.repository);
            let detail = repository.task_detail(task)?;
            let Ok(delivery) = serde_json::from_str::<DeliveryReport>(&detail.delivery_json) else {
                return Ok(None);
            };
            (workdir.clone(), workdir, delivery)
        };
        if delivery.commit.trim().is_empty() {
            return Ok(None);
        }
        // The branch the child recorded as its base is the intended comparison.
        // When it is unreachable, the commit's own parent is the honest fallback.
        let directory = if path.exists() { path } else { repository_root };
        let mut attempts: Vec<Vec<String>> = Vec::new();
        if !delivery.base_ref.trim().is_empty() {
            attempts.push(vec![
                "diff".into(),
                "--no-color".into(),
                format!("{}...{}", delivery.base_ref, delivery.commit),
            ]);
        }
        attempts.push(vec![
            "diff".into(),
            "--no-color".into(),
            format!("{}^", delivery.commit),
        ]);
        for args in attempts {
            if let Some(diff) = git_capture(&directory, &args) {
                return Ok(Some(truncate_diff(diff)));
            }
        }
        Ok(None)
    }

    pub async fn send_application_message(
        &self,
        session: &RootSessionId,
        sender: &TaskId,
        capability: &str,
        recipient: TaskId,
        message: String,
        session_turn: Option<&yi_agent_lifecycle::session_delegation::SessionTurn>,
    ) -> Result<(), RuntimeCoordinatorError> {
        if message.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "message must be non-empty".into(),
            ));
        }
        if !self.authorize_container_write(sender, capability, session_turn)? {
            self.authorize_application_root(session, sender, capability)?;
        }
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        // Reuse supervisor adjacency and terminal-state checks without requiring
        // the daemon-worker-only message capability map.
        supervisor
            .send_user_message(sender, recipient.clone(), message.clone())
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        lock_unpoisoned(&self.repository).record_user_message(sender, &recipient, &message)?;
        Ok(())
    }

    /// Routes external task messages through the owning supervisor before
    /// recording an auditable mailbox row and runtime event.
    pub async fn send_message(
        &self,
        session: &RootSessionId,
        sender: &TaskId,
        worker_capability: &str,
        recipient: TaskId,
        message: String,
    ) -> Result<(), RuntimeCoordinatorError> {
        if message.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "message must be non-empty".into(),
            ));
        }
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        supervisor
            .can_send_worker_message(sender, worker_capability, &recipient)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        lock_unpoisoned(&self.repository).record_user_message(sender, &recipient, &message)?;
        supervisor
            .send_worker_message(sender, worker_capability, recipient, message)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        Ok(())
    }

    /// Resolves a task's owning session server-side so an external TUI/CLI
    /// user cannot impersonate an adjacent agent as the message sender.
    pub async fn send_user_override(
        &self,
        recipient: &TaskId,
        message: String,
    ) -> Result<(), RuntimeCoordinatorError> {
        if message.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "message must be non-empty".into(),
            ));
        }
        let session_id = lock_unpoisoned(&self.repository)
            .task_detail(recipient)?
            .session_id;
        let session = session_id.parse().map_err(|_| {
            RuntimeCoordinatorError::Supervisor("persisted task has an invalid session ID".into())
        })?;
        let supervisor = self.supervisor(&session)?;
        let mut supervisor = supervisor.lock().await;
        supervisor
            .can_accept_user_override(recipient)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        let message_id = MessageId::new();
        lock_unpoisoned(&self.repository).record_user_override_message_with_id(
            &message_id,
            recipient,
            &message,
        )?;
        supervisor
            .send_user_override_with_id(message_id, recipient.clone(), message)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        Ok(())
    }

    /// Waits without retaining the supervisor lock, allowing child lifecycle
    /// events and cancellation to continue while the parent is suspended.
    pub async fn wait_for_children(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        mode: WaitMode,
    ) -> Result<WaitOutcome, RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let mut updates = supervisor.lock().await.subscribe_updates();
        loop {
            if let Some(outcome) = supervisor.lock().await.wait_outcome(caller, mode) {
                return Ok(outcome);
            }
            updates.changed().await.map_err(|_| {
                RuntimeCoordinatorError::Supervisor("supervisor is no longer available".into())
            })?;
        }
    }

    /// Authenticates a caller for a child-scoped operation: either the
    /// application root capability or the caller's own worker capability.
    async fn authorize_child_access(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        if self.authorize_issued_session_turn(session, caller, capability)? {
            return Ok(());
        }
        if self
            .authorize_application_root(session, caller, capability)
            .is_err()
        {
            let supervisor = self.supervisor(session)?;
            supervisor
                .lock()
                .await
                .can_use_worker_capability(caller, capability)
                .map_err(|_| {
                    RuntimeCoordinatorError::AuthorityDenied(
                        "child access capability is invalid".into(),
                    )
                })?;
        }
        Ok(())
    }

    /// Whether a read may proceed because the caller holds a turn secret this
    /// daemon minted for the container it is acting as.
    ///
    /// Only the container itself, never an execution: an execution has its own
    /// worker capability and must keep using it. Returns `false` rather than an
    /// error for "not this kind of caller", so the caller falls through to the
    /// legacy capability check and its own, more specific refusal.
    fn authorize_issued_session_turn(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
    ) -> Result<bool, RuntimeCoordinatorError> {
        let role = lock_unpoisoned(&self.repository)
            .task_role(caller)
            .or_else(|error| match error {
                crate::repository::RepositoryError::TaskNotFound { .. } => Ok(TaskRole::Execution),
                other => Err(other),
            })?;
        let _ = session;
        if role != TaskRole::SessionContainer {
            return Ok(false);
        }
        // A binding only ever exists for a container root, so a task that has one
        // is the root of its session by construction; no extra lookup can make
        // this stricter, it can only disagree with the binding table.
        self.is_issued_session_turn(caller, capability)
    }

    /// Reads one task's detail, but only when it lies in the caller's own
    /// descendant subtree. Unlike `send_message`, a terminal target is fine:
    /// a parent learns a finished child's result through this path.
    pub async fn inspect_child_authorized(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
        target: &TaskId,
    ) -> Result<crate::repository::PersistedTaskDetail, RuntimeCoordinatorError> {
        self.authorize_child_access(session, caller, capability)
            .await?;
        let allowed = self
            .supervisor(session)?
            .lock()
            .await
            .is_descendant_of(caller, target);
        if !allowed {
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                "task is not a descendant of the caller".into(),
            ));
        }
        lock_unpoisoned(&self.repository)
            .task_detail(target)
            .map_err(RuntimeCoordinatorError::from)
    }

    /// Cancels one task, but only when it lies in the caller's own descendant
    /// subtree. Applies the same cancellation path `confirm_cancel` uses.
    pub async fn cancel_child_authorized(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
        target: &TaskId,
        recursive: bool,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.authorize_child_access(session, caller, capability)
            .await?;
        let allowed = self
            .supervisor(session)?
            .lock()
            .await
            .is_descendant_of(caller, target);
        if !allowed {
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                "task is not a descendant of the caller".into(),
            ));
        }
        self.cancel_task(session, target, recursive).await
    }

    pub async fn wait_for_children_authorized(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
        mode: WaitMode,
    ) -> Result<WaitOutcome, RuntimeCoordinatorError> {
        if !self.authorize_issued_session_turn(session, caller, capability)?
            && self
                .authorize_application_root(session, caller, capability)
                .is_err()
        {
            let supervisor = self.supervisor(session)?;
            supervisor
                .lock()
                .await
                .can_use_worker_capability(caller, capability)
                .map_err(|_| {
                    RuntimeCoordinatorError::AuthorityDenied(
                        "wait_agent capability is invalid".into(),
                    )
                })?;
        }
        self.wait_for_children(session, caller, mode).await
    }

    pub async fn direct_children(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
    ) -> Result<Vec<TaskId>, RuntimeCoordinatorError> {
        Ok(self.child_completion_snapshot(session, caller).await?.0)
    }

    /// Reads the completion snapshot for `caller`'s direct children.
    ///
    /// Waits for the supervisor instead of `try_lock`: this is a pure read, and
    /// a briefly held guard means a turn is progressing, not that the request is
    /// invalid. Reporting contention as `invalid_state: supervisor is busy` broke
    /// the bounded wait path -- the timeout branch takes this snapshot to report
    /// partial completions, so a busy supervisor turned a legitimate timeout into
    /// a protocol error the caller could not act on.
    pub async fn child_completion_snapshot(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
    ) -> Result<(Vec<TaskId>, Vec<CompletedChildReport>), RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let supervisor = supervisor.lock().await;
        Ok(supervisor.child_completion_snapshot(caller))
    }

    /// Drains facts emitted by application workers and persists their reducer
    /// outcomes. Workers themselves never write task snapshots or events.
    pub async fn reconcile_worker_events(&self) -> Result<(), RuntimeCoordinatorError> {
        // Release anything a previous pass left waiting whose join has since
        // been proven. Without this, a proof that landed just after the bounded
        // wait would hold its lease until some unrelated event triggered another
        // pass.
        self.release_confirmed_stops();
        let supervisors = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut updates = Vec::new();
        let mut deliveries = Vec::new();
        let mut consumed_overrides = Vec::new();
        let mut watchdog_updates = Vec::new();
        // Stop proofs for every terminal task in this pass, keyed by task.
        let mut confirmations: HashMap<TaskId, StopConfirmation> = HashMap::new();
        // A failure in one session's supervisor (a wedged reducer, a delivery
        // that can no longer be routed to a terminal parent) must not discard
        // the transitions already collected from every other session: those
        // updates are persisted only after this loop, so an early `?` here
        // would silently un-complete other sessions' finished work and strand
        // their tasks. Remember the first error and keep walking.
        let mut first_error: Option<RuntimeCoordinatorError> = None;
        for supervisor in &supervisors {
            let mut supervisor = supervisor.lock().await;
            // Drain and persist trace facts before the reducer runs. Two
            // orderings are load-bearing here. Draining first is required
            // because a terminal or paused transition removes the worker from
            // `workers`, taking every fact it still buffers with it, so a
            // later drain would silently drop the terminal note that explains
            // why the worker stopped. Persisting in the same step, ahead of
            // the reducer and the transition collection below, keeps the
            // writes independent: a failure in either later stage can no
            // longer discard facts that this drain already took off the worker.
            if let Err(error) =
                self.persist_worker_trace_facts(supervisor.take_worker_trace_events())
            {
                first_error.get_or_insert(error);
                continue;
            }
            watchdog_updates.extend(supervisor.take_worker_watchdog_events());
            // Capture the stop proof *before* reconciling: the reducer drops the
            // handle on a terminal transition, and the proof is exactly what is
            // needed afterwards to decide whether the running lease may go.
            confirmations.extend(supervisor.worker_stop_confirmations());
            let changed = match supervisor.reconcile_worker_events() {
                Ok(changed) => changed,
                Err(error) => {
                    first_error.get_or_insert(RuntimeCoordinatorError::Supervisor(error));
                    continue;
                }
            };
            for task_id in changed {
                let task = supervisor.task(&task_id).expect("reconciled task exists");
                let state = task.state();
                let attempt = task.active_attempt_id().clone();
                if matches!(state, yi_agent_core::TaskState::Completed)
                    && let Some(delivery) = task.active_attempt().delivery.clone()
                {
                    // 交付即完成。交付的 commit 必须落库：`tasks.delivery_json`
                    // 是 ReadTaskDiff 与重启后父级可见交付的唯一来源，`deliveries`
                    // 行与父级通知也一并由这一笔事务写入。没有交付证据的 Completed
                    //（例如终端回放）走下面的普通终态路径。
                    deliveries.push((task_id, attempt, delivery));
                    continue;
                }
                let (state, event, terminal_json) = match state {
                    yi_agent_core::TaskState::Paused(_) => {
                        ("paused", RuntimeEvent::TaskPaused, None)
                    }
                    yi_agent_core::TaskState::Completed => {
                        ("completed", RuntimeEvent::TaskCompleted, None)
                    }
                    yi_agent_core::TaskState::CompletedNoChanges => (
                        "completed_no_changes",
                        RuntimeEvent::TaskCompleted,
                        Some(text_completion_terminal_json(
                            supervisor.completion_report(&task_id),
                        )?),
                    ),
                    yi_agent_core::TaskState::Blocked(reason) => (
                        "blocked",
                        RuntimeEvent::TaskBlocked,
                        reason
                            .0
                            .strip_prefix("recovery_conflict:")
                            .map(|_| r#"{"reason":"recovery_conflict"}"#.to_string()),
                    ),
                    yi_agent_core::TaskState::Cancelled(_) => {
                        ("cancelled", RuntimeEvent::TaskCancelled, None)
                    }
                    yi_agent_core::TaskState::BudgetExhausted(_) => (
                        "budget_exhausted",
                        RuntimeEvent::TaskBudgetExhausted,
                        Some(budget_exhausted_terminal_json(
                            supervisor.completion_report(&task_id),
                        )?),
                    ),
                    yi_agent_core::TaskState::Failed(failure) => (
                        "failed",
                        RuntimeEvent::TaskFailed,
                        Some(worker_failure_terminal_json(&failure.0)?),
                    ),
                    _ => continue,
                };
                updates.push((task_id, attempt, state, event, terminal_json));
            }
            consumed_overrides.extend(supervisor.pending_user_override_acks().iter().cloned());
        }
        for (task_id, update) in watchdog_updates {
            let mut repository = lock_unpoisoned(&self.repository);
            let attempt = repository.active_attempt_id(&task_id)?;
            let (
                turn_delta,
                token_delta,
                provider_retry_delta,
                tool_retry_delta,
                meaningful,
                usage_delta,
            ) = match update {
                WorkerWatchdogEvent::ProviderUsage {
                    input_tokens,
                    output_tokens,
                    // cache write 本次不统计（用户口径只关注 input/output/cache read）。
                    // 保留在事件里是为了将来记账不需要再动上报链路。
                    cache_creation_tokens: _,
                    cache_read_tokens,
                } => (
                    1,
                    input_tokens.saturating_add(output_tokens),
                    0,
                    0,
                    false,
                    WatchdogTokenDelta {
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                    },
                ),
                WorkerWatchdogEvent::ProviderRetry => {
                    (0, 0, 1, 0, false, WatchdogTokenDelta::default())
                }
                WorkerWatchdogEvent::ToolRetry => {
                    (0, 0, 0, 1, false, WatchdogTokenDelta::default())
                }
                WorkerWatchdogEvent::MeaningfulProgress => {
                    (0, 0, 0, 0, true, WatchdogTokenDelta::default())
                }
            };
            repository.record_watchdog_progress(
                &task_id,
                &attempt,
                turn_delta,
                token_delta,
                provider_retry_delta,
                tool_retry_delta,
                meaningful,
                Utc::now(),
                usage_delta,
            )?;
        }
        for (task_id, message_id) in &consumed_overrides {
            lock_unpoisoned(&self.repository).mark_user_override_consumed(task_id, message_id)?;
            for supervisor in &supervisors {
                supervisor
                    .lock()
                    .await
                    .confirm_user_override_consumed(task_id, message_id);
            }
        }
        // 交付即终态：这里落库的是 `task_delivered`，它才是「已交付子任务」的终止
        // 标记（交付子任务不会再发 `task_completed`）。v14 只把历史 review 行改成
        // `task_completed`，不要因此改动新事件类型，否则重启的逐字事件断言会失效。
        // A terminal state is the *agent loop* finishing, not proof that its
        // thread and tool children are gone. The running lease therefore stays
        // held until an independent observer confirms the join; releasing it here
        // would let a new task write the same worktree while the old one is still
        // running.
        let mut awaiting_stop: Vec<TaskId> = Vec::new();
        for (task_id, attempt, delivery) in deliveries {
            lock_unpoisoned(&self.repository).record_delivery(&task_id, &attempt, &delivery)?;
            let confirmed = confirmations
                .get(&task_id)
                .is_some_and(StopConfirmation::is_stopped);
            if confirmed {
                self.release_resident_lease(&task_id);
            } else {
                self.remember_pending_stop(
                    &task_id,
                    &attempt.to_string(),
                    confirmations.get(&task_id),
                    false,
                );
                awaiting_stop.push(task_id);
            }
        }
        for (task_id, attempt, state, event, terminal_json) in updates {
            {
                let mut repository = lock_unpoisoned(&self.repository);
                if let Some(terminal_json) = terminal_json {
                    repository.transition_task_and_attempt_with_terminal(
                        &task_id,
                        &attempt,
                        state,
                        event,
                        &terminal_json,
                    )?;
                } else {
                    repository.transition_task_and_attempt(&task_id, &attempt, state, event)?;
                }
            }
            // Drop `self.repository` before `release_resident_lease` (which locks
            // `self.resource_coordinator`). Holding `repository` while acquiring
            // `resource_coordinator` inverts `ProviderTurnAdmissions::acquire_now`'s
            // lock order and deadlocks the daemon reconcile loop.
            let confirmed = confirmations
                .get(&task_id)
                .is_some_and(StopConfirmation::is_stopped);
            if confirmed {
                self.release_resident_lease(&task_id);
            } else {
                // Any terminal state reached here is a non-steady one from the
                // worker's own account: a pause for draining, a cancellation, a
                // failure. Paused and recovery_required are legitimate endings;
                // anything else that goes terminal without a join is recorded as
                // abnormal so the lease is not silently freed forever.
                let abnormal = !matches!(state, "paused" | "recovery_required");
                self.remember_pending_stop(
                    &task_id,
                    &attempt.to_string(),
                    confirmations.get(&task_id),
                    abnormal,
                );
                awaiting_stop.push(task_id);
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        // Give the observers a bounded chance to publish their joins before this
        // pass returns. Anything still unconfirmed stays in `pending_stops` and
        // keeps holding its lease -- including across the next pass.
        if !awaiting_stop.is_empty() {
            let _unconfirmed = self
                .await_confirmed_stops(&awaiting_stop, STOP_CONFIRMATION_GRACE)
                .await;
        }
        Ok(())
    }

    /// Persists drained worker trace facts in one repository transaction.
    ///
    /// Kept apart from the reducer and transition bookkeeping so that draining
    /// a worker's facts and committing them are a single step: a later `?` in
    /// the reconcile pass cannot lose facts already taken off a worker, and
    /// every supervisor's facts are committed before the reducer runs over the
    /// next supervisor.
    fn persist_worker_trace_facts(
        &self,
        facts: Vec<(TaskId, TraceFact)>,
    ) -> Result<(), RuntimeCoordinatorError> {
        if facts.is_empty() {
            return Ok(());
        }
        let mut repository = lock_unpoisoned(&self.repository);
        for (task_id, fact) in facts {
            let payload = serde_json::to_string(&fact).map_err(RepositoryError::from)?;
            repository.append_trace(&task_id, trace_fact_kind(&fact), &payload)?;
        }
        Ok(())
    }

    pub async fn worker_cancellation(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<tokio_util::sync::CancellationToken, RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        supervisor
            .lock()
            .await
            .worker_cancellation(task)
            .ok_or_else(|| RuntimeCoordinatorError::Supervisor("worker does not exist".into()))
    }

    pub fn task_state(&self, task: &TaskId) -> Result<String, RuntimeCoordinatorError> {
        Ok(lock_unpoisoned(&self.repository).task_state(task)?)
    }

    pub async fn mailbox_snapshot(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<Vec<MailboxMessage>, RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let supervisor = supervisor.lock().await;
        let mailbox = supervisor
            .mailbox(task)
            .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?;
        Ok(mailbox.messages().to_vec())
    }

    /// Starts the stop admission barrier before workers are asked to reach a
    /// safe checkpoint. Once set, it deliberately never reopens for this
    /// daemon process; restart owns recovery and future admissions.
    pub async fn begin_draining(&self) -> Result<(), RuntimeCoordinatorError> {
        self.draining.store(true, Ordering::Release);
        // The ownership table has to agree with the coordinator's own flag. A
        // project-level drain that left `authorize` answering "yes" would admit new
        // roots into a runtime that is already going away.
        lock_unpoisoned(&self.clients).begin_global_drain();
        let supervisors = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut worker_tasks = Vec::new();
        for supervisor in supervisors {
            let supervisor = supervisor.lock().await;
            worker_tasks.extend(supervisor.worker_task_ids().cloned());
        }
        let mut repository = lock_unpoisoned(&self.repository);
        for task in worker_tasks {
            repository.append_event(&task, RuntimeEvent::RuntimeDraining)?;
        }
        Ok(())
    }

    /// Requests cooperative checkpoints only after `begin_draining` has
    /// durably announced the transition. Paused snapshots are persisted by
    /// normal worker reconciliation after each worker acknowledges.
    pub async fn request_safe_checkpoints(&self) -> Result<(), RuntimeCoordinatorError> {
        let supervisors = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut requested = Vec::new();
        for supervisor in supervisors {
            requested.extend(
                supervisor
                    .lock()
                    .await
                    .request_safe_checkpoints()
                    .map_err(RuntimeCoordinatorError::Supervisor)?,
            );
        }
        let mut repository = lock_unpoisoned(&self.repository);
        for task in requested {
            repository.append_event(&task, RuntimeEvent::TaskPauseRequested)?;
        }
        Ok(())
    }

    /// Forces the recovery boundary after the daemon's grace period. Only
    /// workers still held by supervisors are included: acknowledged pauses
    /// have already relinquished their handles and resident permits.
    pub async fn interrupt_unacknowledged_workers(&self) -> Result<(), RuntimeCoordinatorError> {
        let supervisors = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut interrupted = Vec::new();
        for supervisor in supervisors {
            let mut supervisor = supervisor.lock().await;
            let tasks = supervisor
                .interrupt_unacknowledged_workers()
                .map_err(RuntimeCoordinatorError::Supervisor)?;
            for task in tasks {
                let attempt = supervisor
                    .task(&task)
                    .expect("interrupted task is retained by its supervisor")
                    .active_attempt_id()
                    .clone();
                interrupted.push((task, attempt));
            }
        }
        {
            let mut repository = lock_unpoisoned(&self.repository);
            for (task, attempt) in &interrupted {
                // The core reducer retains the same active attempt while marking
                // an interruption, so the durable attempt closes with the task.
                repository.transition_task_and_attempt(
                    task,
                    attempt,
                    "recovery_required",
                    RuntimeEvent::TaskRecoveryRequired,
                )?;
            }
        }
        // Release resident leases after dropping `self.repository` to avoid
        // lock-order inversion with `ProviderTurnAdmissions`.
        for (task, _) in interrupted {
            self.release_resident_lease(&task);
        }
        Ok(())
    }

    /// Applies the graceful-stop worker lifecycle. Admission closes and the
    /// draining event is durable before a worker receives its pause signal;
    /// any worker that misses the configured deadline crosses a recovery
    /// boundary rather than being treated as a user cancellation.
    pub async fn graceful_stop(
        &self,
        options: RuntimeStopOptions,
    ) -> Result<RuntimeStopSummary, RuntimeCoordinatorError> {
        let draining_tasks = self.active_worker_task_ids().await;
        self.begin_draining().await?;
        self.request_safe_checkpoints().await?;

        let deadline = Instant::now() + options.grace;
        while !self.active_worker_task_ids().await.is_empty() && Instant::now() < deadline {
            self.reconcile_worker_events().await?;
            if !self.active_worker_task_ids().await.is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        self.reconcile_worker_events().await?;
        if !self.active_worker_task_ids().await.is_empty() {
            self.interrupt_unacknowledged_workers().await?;
        }

        let repository = lock_unpoisoned(&self.repository);
        let mut summary = RuntimeStopSummary {
            paused: 0,
            recovery_required: 0,
        };
        for task in draining_tasks {
            match repository.task_state(&task)?.as_str() {
                "paused" => summary.paused += 1,
                "recovery_required" => summary.recovery_required += 1,
                _ => {}
            }
        }
        Ok(summary)
    }

    async fn active_worker_task_ids(&self) -> Vec<TaskId> {
        let supervisors = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut tasks = Vec::new();
        for supervisor in supervisors {
            tasks.extend(supervisor.lock().await.worker_task_ids().cloned());
        }
        tasks
    }

    /// The daemon generation this coordinator belongs to.
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// Binds a root (session) to the client that attached it.
    ///
    /// The client id must come from the guardian's authenticated connection, not
    /// from a field on the business RPC; that private channel is wired in a later
    /// task, so this method only takes the already-verified id.
    /// Installs the guardian's verifier, making this a managed daemon.
    ///
    /// Called once, before the business socket binds: an attach that raced the
    /// handshake would otherwise be judged by the unmanaged default and admitted
    /// with no authorization at all.
    pub fn adopt_managed_authority(
        &self,
        ledger: yi_agent_lifecycle::authorization::AuthorizationLedger,
    ) -> Result<(), String> {
        // The ledger names the generation its capabilities are bound to. A daemon
        // whose own generation differed would verify those capabilities and then
        // refuse them at the first bind, so the mismatch is refused here -- at the one
        // moment both values exist -- rather than surfacing as an unexplained
        // `StaleAttempt` per request.
        if ledger.daemon_instance_id() != self.generation {
            return Err(format!(
                "the guardian authorized generation {}, but this daemon is {}",
                ledger.daemon_instance_id(),
                self.generation
            ));
        }
        *lock_unpoisoned(&self.managed_authorizations) = Some(ledger);
        self.refresh_attach_authority();
        Ok(())
    }

    /// Applies one authority update from the guardian.
    pub fn apply_authority_update(
        &self,
        update: yi_agent_lifecycle::authorization::AuthorizationUpdate,
    ) -> Result<(), String> {
        let mut guard = lock_unpoisoned(&self.managed_authorizations);
        let Some(ledger) = guard.as_mut() else {
            return Err("this daemon has no guardian authority to update".to_string());
        };
        let revoked_client = match &update {
            yi_agent_lifecycle::authorization::AuthorizationUpdate::RevokeClient {
                client_run_id,
            } => Some(client_run_id.clone()),
            _ => None,
        };
        let result = ledger.apply(update);
        drop(guard);
        if result.is_ok()
            && let Some(client) = revoked_client
        {
            self.close_client_admission(&client);
        }
        self.refresh_attach_authority();
        result
    }

    /// Whether this daemon is supervised by a guardian.
    pub fn is_managed(&self) -> bool {
        lock_unpoisoned(&self.managed_authorizations).is_some()
    }

    /// Recomputes the client set the attach gate consults.
    ///
    /// Derived from the ledger rather than tracked separately: two views of "who is
    /// authorized" would eventually disagree, and the disagreement would be an
    /// attach admitted for a client whose authority was withdrawn.
    ///
    /// "Authorized" here means both things the guardian can vouch for: a client that
    /// holds a root binding, and a client it registered a business lease for. The
    /// second is what makes a *project* attach reachable at all -- the lease exists
    /// before any conversation does, while a binding only appears once a conversation
    /// asks for its root, so a gate reading bindings alone refuses every first attach.
    fn refresh_attach_authority(&self) {
        let managed = lock_unpoisoned(&self.managed_authorizations);
        let authority = match managed.as_ref() {
            None => yi_agent_lifecycle::authorization::AttachAuthority::Unmanaged,
            Some(ledger) => yi_agent_lifecycle::authorization::AttachAuthority::Managed(
                ledger.authorized_clients(),
            ),
        };
        *lock_unpoisoned(&self.attach_authority) = authority;
    }

    /// Checks the presented key against the guardian's authority, when managed.
    ///
    /// An unmanaged daemon returns `Unmanaged` and the caller keeps its old
    /// behaviour byte for byte. A managed one must resolve the key to a binding the
    /// guardian minted: for a *conversation* root the key *is* the capability, so
    /// resolving it and verifying it is the same act.
    ///
    /// A *project* attach is the exception, and it is why `client_run_id` is a
    /// parameter rather than inferred. Its key is its own idempotency string
    /// (`project:<pid>:<path>:<uuid>`) and resolves to nothing, by design: the
    /// project attach only opens the connection a conversation will later attach
    /// its own root over, so there is no per-conversation capability to present
    /// yet. What it can name is the App run it speaks for, and the guardian does
    /// vouch for App runs independently of any root -- it registers their business
    /// lease and announces it on the lifeline (`ClientLeased`). So a key that
    /// resolves to nothing is admitted only if the caller names such a client, and
    /// the attach is then owned by that client rather than by an invented key.
    ///
    /// The client id arriving on the request is acceptable *here* and nowhere else:
    /// this attach creates no authority of its own (`authorized_root()` stays
    /// `None`), so the worst a caller gains by naming a client is a connection the
    /// guardian already vouched for that client to open. Every operation that would
    /// actually do work still demands a root authorization minted by the guardian
    /// and delivered as a capability.
    ///
    /// Refusing instead (the previous behaviour) is what broke the desktop: the
    /// first thing delegation setup does is the project attach, so failing it
    /// meant no conversation ever got far enough to attach its own root.
    fn authorize_attach_key(
        &self,
        idempotency_key: &str,
        client_run_id: Option<&str>,
    ) -> Result<AttachOwner, RuntimeCoordinatorError> {
        let managed = lock_unpoisoned(&self.managed_authorizations);
        let Some(ledger) = managed.as_ref() else {
            return Ok(AttachOwner::Unmanaged);
        };
        // The capability path first: a key that names a binding is a conversation
        // root and keeps the exact semantics it had. Only a key the ledger does not
        // know can be the project attach.
        match ledger.resolve(idempotency_key) {
            Ok(authorization) => {
                let authorization = authorization.clone();
                ledger
                    .verify(&authorization)
                    .map_err(RuntimeCoordinatorError::AdmissionClosed)?;
                Ok(AttachOwner::Authorized(Box::new(authorization)))
            }
            Err(reason) => {
                // Keep the capability refusal for a caller that named no client:
                // nothing identifies it, so it is exactly the unattributed attach
                // this gate exists to refuse -- and with the message that says so.
                let Some(client) = client_run_id else {
                    return Err(RuntimeCoordinatorError::AdmissionClosed(reason));
                };
                // A managed daemon with no authorized client is not "open": the
                // guardian exists and vouched for nobody, so there is no owner to
                // attribute this attach to.
                //
                // The refusal is `AuthorityDenied`, not `AdmissionClosed`, because
                // the two say different things to the caller. Admission is closed
                // for a *root* that exists; this one is about whether the guardian
                // has vouched for the caller *yet*. That distinction is load-bearing
                // at startup: the shell registers a lease and pushes `ClientLeased`
                // on the guardian's lifeline, while the sidecar attaches in parallel.
                // A `ClientLeased` still in flight looks exactly like a client that
                // was never authorized, and only the code can tell the client which
                // one it is -- the daemon strips the message before the wire.
                let authority = lock_unpoisoned(&self.attach_authority);
                authority.admits(client).map_err(|reason| {
                    RuntimeCoordinatorError::AuthorityDenied(format!(
                        "{reason} (project attach for {client})"
                    ))
                })?;
                Ok(AttachOwner::Project(client.to_string()))
            }
        }
    }

    pub fn bind_root(&self, client: &str, root: &str) -> Result<(), RuntimeCoordinatorError> {
        self.bind_root_with_authority(client, root, false)
    }

    /// A valid guardian capability authenticates the new client; it is not proof
    /// that another client's execution has stopped. Admission of the old owner
    /// must already be closed, and its registered executions must be settled.
    /// The attach lock serializes reconnects; the closed old owner cannot race a
    /// new spawn into the interval between this check and the binding write.
    async fn ensure_verified_root_can_rebind(
        &self,
        client: &str,
        attachment: &crate::repository::ApplicationRootAttachment,
    ) -> Result<(), RuntimeCoordinatorError> {
        let root = attachment.root_task_id.to_string();
        {
            let clients = lock_unpoisoned(&self.clients);
            match clients.owner_of(&root) {
                None => return Ok(()), // A new daemon generation hydrates below.
                Some(owner) if owner == client => return Ok(()),
                Some(owner) if !clients.is_closed(&owner) => {
                    return Err(RuntimeCoordinatorError::AdmissionClosed(format!(
                        "root {root} is still owned by an active client"
                    )));
                }
                Some(_) => {}
            }
        }
        let pending = self.foreground_commit_gate.snapshot_root(&root);
        let mut outstanding = pending.starting.len() + pending.running.len();
        let handle = self.supervisor(&attachment.root_session_id)?;
        let supervisor = handle.lock().await;
        outstanding += supervisor.worker_task_ids().count();
        let tasks = supervisor.task_ids();
        outstanding += tasks
            .iter()
            .filter(|task| {
                **task != attachment.root_task_id
                    && supervisor
                        .task(task)
                        .is_some_and(|task| !task.state().is_terminal())
            })
            .count();
        // A terminal row is not a join certificate. Keep the old owner's
        // unconfirmed executions in the stop set even after worker reconciliation.
        outstanding += self
            .unconfirmed_stops()
            .iter()
            .filter(|(task, _)| tasks.contains(task))
            .count();
        outstanding += self
            .unproven_lease_tasks()
            .iter()
            .filter(|task| tasks.contains(task))
            .count();
        if outstanding != 0 {
            return Err(RuntimeCoordinatorError::StopUnproven {
                outstanding,
                roots: vec![root],
            });
        }
        Ok(())
    }

    /// Binds an authenticated, quiescent historical root to its new client.
    /// Only managed attach calls this after its authorization and idle checks.
    fn bind_verified_root(&self, client: &str, root: &str) -> Result<(), RuntimeCoordinatorError> {
        self.bind_root_with_authority(client, root, true)
    }

    fn bind_root_with_authority(
        &self,
        client: &str,
        root: &str,
        takeover_authorized: bool,
    ) -> Result<(), RuntimeCoordinatorError> {
        let mut clients = lock_unpoisoned(&self.clients);
        if takeover_authorized {
            clients
                .bind_verified_root(client, root, &self.generation)
                .map_err(RuntimeCoordinatorError::Supervisor)?;
        } else {
            clients
                .bind_root(client, root, &self.generation)
                .map_err(RuntimeCoordinatorError::Supervisor)?;
        }
        let repository = lock_unpoisoned(&self.repository);
        crate::lifecycle::store::record_binding(
            &repository,
            &root.to_string(),
            client,
            &self.generation,
        )?;
        Ok(())
    }

    /// Records a descendant's ownership, inheriting from its parent root.
    pub fn bind_child_root(
        &self,
        parent_root: &str,
        root: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        let mut clients = lock_unpoisoned(&self.clients);
        clients
            .adopt_descendant(parent_root, root, &self.generation)
            .map_err(RuntimeCoordinatorError::Supervisor)?;
        let owner = clients
            .owner_of(root)
            .expect("just-bound root has an owner");
        let repository = lock_unpoisoned(&self.repository);
        crate::lifecycle::store::record_binding(
            &repository,
            &root.to_string(),
            &owner,
            &self.generation,
        )?;
        Ok(())
    }

    /// Refuses new work under a root whose client has left, whose generation is
    /// stale, or while a maintenance barrier is up.
    ///
    /// Used at the task-entry points that create work (spawn). It needs no caller
    /// identity, so it cannot be bypassed by a self-reported client id.
    /// Refuses dispatch under a root whose classification forbids it.
    ///
    /// `ForegroundPending` is a root that is being authenticated but is not yet
    /// bound: it runs nothing, so delegating under it would create work in a tree
    /// that has no owner to stop it. `Corrupt` is a record that contradicts its own
    /// attachment, and guessing an exemption for it is how an immortal container
    /// gets created. Only `Execution` and `ForegroundManaged` may dispatch.
    ///
    /// The class is read from the repository, not from a cached copy, so a
    /// reclassification committed by the prepare path is observed here rather than
    /// one admission later.
    fn ensure_root_dispatchable(&self, root: &TaskId) -> Result<(), RuntimeCoordinatorError> {
        // The root is passed in rather than re-derived: this runs inside the commit
        // gate, and re-deriving it would take the supervisor map lock in the opposite
        // order (gate -> supervisor) from the documented one.
        let class = lock_unpoisoned(&self.repository).foreground_class(root)?;
        match class {
            crate::foreground::RootExecutionClass::Execution
            | crate::foreground::RootExecutionClass::ForegroundManaged => Ok(()),
            crate::foreground::RootExecutionClass::ForegroundPending => {
                Err(RuntimeCoordinatorError::AdmissionClosed(
                    "the foreground root is still pending authentication".into(),
                ))
            }
            crate::foreground::RootExecutionClass::Corrupt => {
                Err(RuntimeCoordinatorError::AdmissionClosed(
                    "the foreground root's classification contradicts its rows".into(),
                ))
            }
        }
    }

    fn ensure_root_open(&self, root: &str) -> Result<(), RuntimeCoordinatorError> {
        lock_unpoisoned(&self.clients)
            .root_is_open(root, &self.generation)
            .map_err(RuntimeCoordinatorError::AdmissionClosed)
    }

    /// Refuses a fresh attach (and with it any work) for an owner whose
    /// admission was closed.
    fn ensure_owner_open(&self, owner: &str) -> Result<(), RuntimeCoordinatorError> {
        let clients = lock_unpoisoned(&self.clients);
        if clients.is_closed(owner) {
            return Err(RuntimeCoordinatorError::AdmissionClosed(format!(
                "client {owner} has closed admission"
            )));
        }
        Ok(())
    }

    /// The session's root task id, which is the key ownership is bound under.
    ///
    /// Waits for the supervisor instead of `try_lock`: a busy supervisor means the
    /// session is *running*, not that the request is invalid. Refusing on
    /// contention turned a second concurrent spawn into `invalid_state: session is
    /// busy` -- an error the caller can neither understand nor retry with
    /// confidence, and one that showed up as a flaky e2e failure only when the
    /// machine was loaded enough to overlap two requests.
    async fn session_root(
        &self,
        session: &RootSessionId,
    ) -> Result<TaskId, RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let guard = supervisor.lock().await;
        Ok(guard.root_task_id().clone())
    }

    /// Refuses work under a root whose client has left or whose generation is
    /// stale. Every path that can create work consults this before acting.
    pub fn authorize_work(&self, client: &str, root: &str) -> Result<(), RuntimeCoordinatorError> {
        let clients = lock_unpoisoned(&self.clients);
        clients
            .authorize(client, root, &self.generation)
            .map_err(RuntimeCoordinatorError::Supervisor)
    }

    /// Installs authority for one root through the private bridge's own frames.
    ///
    /// Test support only, and deliberately shaped like the real two-phase install: a
    /// `Prepare` is answered by a `Challenge`, and only the `Authority(Install)` frame
    /// commits the managed row. A fixture that wrote the authority table directly would
    /// let the bridge's validation rot while its tests kept passing.
    ///
    /// The returned authorization is what the *guardian* would hand the host, capability
    /// included, so a test presents exactly what a real caller presents.
    /// Whether the in-memory admission gate has frozen `root`.
    ///
    /// Test-only: production reads the admission state from the repository, which is
    /// the durable answer. This exists so a test can assert that *inspecting* a root
    /// left it unfrozen, which is a property of memory rather than of the row.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn is_foreground_root_frozen_for_test(&self, root: &RootId) -> bool {
        self.foreground_commit_gate.is_frozen(root)
    }

    /// Installs one root's authority through the bridge, as a guardian does.
    ///
    /// Test support only. The install is the only step that records the pair "this
    /// root, this project", so a fixture that wants to prove the attach gate reads it
    /// has to perform a real install.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn reserve_foreground_root_for_test(
        &self,
        root_id: &str,
        client_run_id: &str,
        scope_key: &str,
        intent: yi_agent_lifecycle::foreground::RootBindIntent,
        scope: yi_agent_lifecycle::foreground::RootAuthorityScope,
    ) -> Result<(), RuntimeCoordinatorError> {
        use yi_agent_lifecycle::foreground::{AuthorityMessage, AuthorityStamp, BridgeFrame};

        let now = Instant::now();
        let capability = format!("reserve-only-{}", Uuid::new_v4());
        let authorization = yi_agent_lifecycle::types::RootAuthorization {
            scope_key: scope_key.to_string(),
            daemon_instance_id: self.generation.clone(),
            client_run_id: client_run_id.to_string(),
            root_id: root_id.to_string(),
            capability: capability.clone(),
        };
        let stamp = AuthorityStamp {
            scope_key: scope_key.to_string(),
            generation: self.generation.clone(),
            owner: client_run_id.to_string(),
            root_id: root_id.to_string(),
            binding_epoch: 1,
            nonce: Uuid::new_v4().to_string(),
            remaining_lease_ms: 30_000,
            authority_scope: scope,
            workspace: intent.workspace.clone(),
        };
        let answer = self.with_foreground_bridge(|bridge| {
            let mut repository = lock_unpoisoned(&self.repository);
            bridge.handle(
                BridgeFrame::Authority(AuthorityMessage::Install {
                    stamp,
                    authorization: Box::new(authorization),
                }),
                &mut repository,
                now,
            )
        });
        match answer {
            Some(BridgeFrame::Committed { .. }) => Ok(()),
            other => Err(RuntimeCoordinatorError::AuthorityDenied(format!(
                "the bridge refused the install: {other:?}"
            ))),
        }
    }

    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn install_foreground_authority_for_test(
        &self,
        root_id: &str,
        client_run_id: &str,
        intent: yi_agent_lifecycle::foreground::RootBindIntent,
    ) -> Result<yi_agent_lifecycle::types::RootAuthorization, RuntimeCoordinatorError> {
        use yi_agent_lifecycle::foreground::{
            AuthorityMessage, AuthorityStamp, BridgeFrame, RootAuthorityScope,
        };

        let authorization = yi_agent_lifecycle::types::RootAuthorization {
            scope_key: "test-scope".into(),
            daemon_instance_id: self.generation.clone(),
            client_run_id: client_run_id.to_string(),
            root_id: root_id.to_string(),
            capability: format!("cap-{}-{root_id}", Uuid::new_v4()),
        };
        let stamp = AuthorityStamp {
            scope_key: "test-scope".into(),
            generation: self.generation.clone(),
            owner: client_run_id.to_string(),
            root_id: root_id.to_string(),
            binding_epoch: 1,
            nonce: Uuid::new_v4().to_string(),
            remaining_lease_ms: 30_000,
            authority_scope: RootAuthorityScope::Business,
            workspace: intent.workspace.clone(),
        };
        let now = Instant::now();
        let answer = self.with_foreground_bridge(|bridge| {
            let mut repository = lock_unpoisoned(&self.repository);
            bridge.handle(
                BridgeFrame::Authority(AuthorityMessage::Install {
                    stamp,
                    authorization: Box::new(authorization.clone()),
                }),
                &mut repository,
                now,
            )
        });
        if let Some(BridgeFrame::Denied { code, .. }) = answer {
            return Err(RuntimeCoordinatorError::AuthorityDenied(format!(
                "the install was refused: {code:?}"
            )));
        }
        Ok(authorization)
    }

    /// Installs one already-minted authorization through the bridge, as the guardian
    /// does before the host's attach.
    ///
    /// Test support only. The difference from
    /// [`Self::install_foreground_authority_for_test`] is the capability: this one
    /// installs the secret the caller will present, so a fixture can follow the real
    /// order -- mint, install, attach -- without inventing a second secret.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn install_given_authorization_for_test(
        &self,
        authorization: &yi_agent_lifecycle::types::RootAuthorization,
        intent: yi_agent_lifecycle::foreground::RootBindIntent,
    ) -> Result<(), RuntimeCoordinatorError> {
        use yi_agent_lifecycle::foreground::{
            AuthorityMessage, AuthorityStamp, BridgeFrame, RootAuthorityScope,
        };

        let now = Instant::now();
        let stamp = AuthorityStamp {
            scope_key: authorization.scope_key.clone(),
            generation: self.generation.clone(),
            owner: authorization.client_run_id.clone(),
            root_id: authorization.root_id.clone(),
            binding_epoch: 1,
            nonce: Uuid::new_v4().to_string(),
            remaining_lease_ms: 30_000,
            authority_scope: RootAuthorityScope::Business,
            workspace: intent.workspace.clone(),
        };
        let answer = self.with_foreground_bridge(|bridge| {
            let mut repository = lock_unpoisoned(&self.repository);
            bridge.handle(
                BridgeFrame::Authority(AuthorityMessage::Install {
                    stamp,
                    authorization: Box::new(authorization.clone()),
                }),
                &mut repository,
                now,
            )
        });
        match answer {
            Some(BridgeFrame::Committed { .. }) => Ok(()),
            Some(BridgeFrame::Denied { code, .. }) => {
                Err(RuntimeCoordinatorError::AuthorityDenied(format!(
                    "the install was refused: {code:?}"
                )))
            }
            other => Err(RuntimeCoordinatorError::AuthorityDenied(format!(
                "the bridge gave an unexpected answer to an install: {other:?}"
            ))),
        }
    }

    /// Authorizes, installs and attaches one managed conversation root.
    ///
    /// The steps are the production ones and in the production order -- prepare,
    /// challenge, install, then attach -- so the fixture exercises the reservation,
    /// the install commit and the attach gate together. The root id is a digest of
    /// scope and thread key, exactly as the guardian derives it, which is what makes
    /// the fixture able to catch a gate that mistakes the id for a directory.
    ///
    /// Test hook only: a production entry point that minted authority from a thread
    /// key would be the "guess the thread key" bypass the spec forbids.
    #[cfg(any(test, feature = "foreground-test-support"))]
    /// Authorizes, installs and attaches one managed conversation root.
    ///
    /// The steps are the production ones and in the production order -- authorize,
    /// install, then attach -- so the fixture exercises the install commit and the
    /// attach gate together. The root id is a digest of scope and thread key, exactly
    /// as the guardian derives it, which is what makes the fixture able to catch a
    /// gate that mistakes the id for a directory.
    ///
    /// Test hook only: a production entry point that minted authority from a thread
    /// key would be the "guess the thread key" bypass the spec forbids.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn admit_managed_root_for_test(
        &self,
        thread_key: &str,
        workspace: &std::path::Path,
        client_run_id: &str,
    ) -> Result<yi_agent_lifecycle::types::RootAuthorization, RuntimeCoordinatorError> {
        use sha2::{Digest as _, Sha256};
        use yi_agent_lifecycle::foreground::{
            AuthorityMessage, AuthorityStamp, BridgeFrame, RootAuthorityScope, RootBindIntent,
        };

        // The same derivation the guardian uses, down to the rendering: 16 digest bytes
        // as a canonical UUID. The rendering is not cosmetic -- the daemon parses a root
        // id as a task id, so a bare-hex digest would be refused as a corrupt binding
        // and this fixture would be testing a shape no deployment produces.
        let mut hasher = Sha256::new();
        hasher.update(b"test-scope");
        hasher.update([0u8]);
        hasher.update(thread_key.as_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        let root_id = Uuid::from_bytes(bytes).to_string();

        let intent = RootBindIntent {
            operation_id: format!("managed-root:{thread_key}"),
            thread_key: thread_key.to_string(),
            workspace: workspace.to_path_buf(),
            extra_roots: Vec::new(),
            previous_root_capability: None,
        };
        let authorization = yi_agent_lifecycle::types::RootAuthorization {
            scope_key: "test-scope".into(),
            daemon_instance_id: self.generation.clone(),
            client_run_id: client_run_id.to_string(),
            root_id: root_id.clone(),
            capability: format!("cap-{}-{}", Uuid::new_v4(), root_id),
        };
        let stamp = AuthorityStamp {
            scope_key: "test-scope".into(),
            generation: self.generation.clone(),
            owner: client_run_id.to_string(),
            root_id,
            binding_epoch: 1,
            nonce: Uuid::new_v4().to_string(),
            remaining_lease_ms: 30_000,
            authority_scope: RootAuthorityScope::Business,
            workspace: intent.workspace.clone(),
        };
        let now = Instant::now();
        let answer = self.with_foreground_bridge(|bridge| {
            let mut repository = lock_unpoisoned(&self.repository);
            bridge.handle(
                BridgeFrame::Authority(AuthorityMessage::Install {
                    stamp,
                    authorization: Box::new(authorization.clone()),
                }),
                &mut repository,
                now,
            )
        });
        if let Some(BridgeFrame::Denied { code, .. }) = answer {
            return Err(RuntimeCoordinatorError::AuthorityDenied(format!(
                "the install was refused: {code:?}"
            )));
        }
        Ok(authorization)
    }

    /// Serves one frame from the guardian's private authority bridge.
    ///
    /// This is the production half that was missing: `ForegroundBridge::handle` existed
    /// and was only ever called from test hooks, so a real daemon never installed any
    /// authority and every managed root would have been refused at its first bind.
    ///
    /// Holds the bridge lock and then the repository lock, in that order, for the whole
    /// frame. That order is the daemon's single rule for these two (`bind_foreground_driver`
    /// takes them the same way); the reverse order somewhere else would be a deadlock
    /// that only a concurrent install plus bind would ever surface.
    pub fn serve_bridge_frame(
        &self,
        frame: yi_agent_lifecycle::foreground::BridgeFrame,
    ) -> Option<yi_agent_lifecycle::foreground::BridgeFrame> {
        use yi_agent_lifecycle::foreground::BridgeFrame;
        // Recovery is peeled off before the bridge lock is taken. Its handlers call
        // `ensure_foreground_authority`, which takes that same lock to check the
        // capability; routing them through `with_foreground_bridge` below would
        // re-enter a non-reentrant mutex and deadlock the bridge thread.
        match frame {
            BridgeFrame::Recovery(recovery) => Some(BridgeFrame::RecoveryAnswer(Box::new(
                self.serve_recovery_frame(*recovery),
            ))),
            // A recovery answer only travels daemon -> guardian; the daemon never
            // receives one, so silence is the honest reply.
            BridgeFrame::RecoveryAnswer(_) => None,
            frame => {
                let now = Instant::now();
                // Kept so a committed install can also teach the *attach* gate. The
                // daemon has two views of authority and only one of them was being
                // written here: the bridge table learns from the private exchange, the
                // attach ledger learns from the lifeline. Those arrive over different
                // sockets, so relying on the lifeline alone would let a client attach
                // in the window after the guardian answered and before the frame was
                // consumed -- and the guardian answers only after this call returns.
                let install = match &frame {
                    BridgeFrame::Authority(
                        yi_agent_lifecycle::foreground::AuthorityMessage::Install {
                            authorization,
                            stamp,
                        },
                    ) => Some((authorization.clone(), stamp.root_id.clone())),
                    _ => None,
                };
                let answer = self.with_foreground_bridge(|bridge| {
                    let mut repository = lock_unpoisoned(&self.repository);
                    bridge.handle(frame, &mut repository, now)
                });
                // The bridge's `Install` is the authority the daemon commits; the attach
                // gate reads a different table fed by the lifeline. Those two sockets
                // are independent, so a client could attach in the window between the
                // committed answer and the lifeline frame being consumed. Recording the
                // binding here closes that window: the guardian only answers after this
                // call returns.
                let installed = match (&answer, install) {
                    (
                        Some(BridgeFrame::Committed { root_id, .. }),
                        Some((authorization, installed)),
                    ) if root_id == &installed => Some((authorization, root_id.clone())),
                    _ => None,
                };
                if let Some((authorization, _)) = installed {
                    // Best effort on purpose: an unmanaged daemon has no ledger, and a
                    // refused update is already a refusal the guardian will see. Making
                    // this fatal would turn a bookkeeping failure into a lost install.
                    let _ = self.apply_authority_update(
                        yi_agent_lifecycle::authorization::AuthorizationUpdate::Bind(authorization),
                    );
                }
                answer
            }
        }
    }

    /// Answers one recovery control operation that arrived on the private bridge.
    ///
    /// Runs without the bridge lock held: the coordinator methods below take it
    /// themselves to verify the capability. Every arm answers, including the failures:
    /// the guardian's `round_trip` waits for exactly one frame, and a silent refusal
    /// would be indistinguishable from a wedged daemon.
    fn serve_recovery_frame(
        &self,
        recovery: yi_agent_lifecycle::foreground::BridgeRecovery,
    ) -> yi_agent_lifecycle::foreground::BridgeRecoveryAnswer {
        use yi_agent_lifecycle::foreground::{
            BridgeRecovery, BridgeRecoveryAnswer, BridgeRecoveryOutcome, RecoveryOperationStatus,
        };
        let nonce = recovery.nonce().to_string();
        let outcome = match recovery {
            BridgeRecovery::Inspect {
                authorization,
                expected,
                ..
            } => match self.inspect_foreground_recovery(&authorization, &expected) {
                Ok(impact) => BridgeRecoveryOutcome::Impact(impact),
                Err(error) => BridgeRecoveryOutcome::Failed(foreground_code_of(&error)),
            },
            BridgeRecovery::Prepare {
                authorization,
                request,
                ..
            } => match self.prepare_foreground_recovery(&authorization, &request) {
                Ok(status) => BridgeRecoveryOutcome::Status(Some(status)),
                Err(error) => BridgeRecoveryOutcome::Failed(foreground_code_of(&error)),
            },
            BridgeRecovery::Confirm {
                authorization,
                request,
                token,
                ..
            } => match self.recover_foreground_root(&authorization, &request, &token) {
                Ok(result) => {
                    BridgeRecoveryOutcome::Status(Some(RecoveryOperationStatus::Committed(result)))
                }
                Err(error) => BridgeRecoveryOutcome::Failed(foreground_code_of(&error)),
            },
            BridgeRecovery::Operation {
                authorization,
                root,
                operation_id,
                ..
            } => match self.foreground_recovery_status(&authorization, &root, &operation_id) {
                Ok(status) => BridgeRecoveryOutcome::Status(status),
                Err(error) => BridgeRecoveryOutcome::Failed(foreground_code_of(&error)),
            },
        };
        BridgeRecoveryAnswer { nonce, outcome }
    }

    /// Notes that a new bridge connection was accepted.
    ///
    /// Notes that a new guardian bridge was accepted, reopening admission so the
    /// guardian can re-install whatever roots it still vouches for.
    pub fn bridge_reconnected(&self) {
        self.with_foreground_bridge(|bridge| bridge.bridge_reconnected());
    }

    /// Notes that the bridge reached EOF, closing admission for managed roots.
    ///
    /// Closing is one-way on purpose: a crashed guardian is not a decision to revoke,
    /// so persisted classifications stay intact, but nothing new is admitted either.
    pub fn bridge_closed(&self) {
        self.with_foreground_bridge(|bridge| bridge.bridge_eof());
    }

    /// Whether the foreground lifecycle semantics are enabled for this coordinator.
    pub fn foreground_activation(&self) -> crate::foreground::ForegroundActivation {
        self.foreground_activation
    }

    /// Runs `f` against the private authority bridge.
    ///
    /// One accessor so the socket loop and the business handlers share the table: a
    /// second copy would let an install and a bind disagree about who owns a root.
    pub(crate) fn with_foreground_bridge<R>(
        &self,
        f: impl FnOnce(&mut crate::ipc::ForegroundBridge) -> R,
    ) -> R {
        let mut bridge = lock_unpoisoned(&self.foreground_bridge);
        f(&mut bridge)
    }

    /// Binds the one driver that may report this root's activity.
    ///
    /// The authorization is validated against the daemon's own authority table, in the
    /// same lock a revocation would take: a client that names a root and an owner is
    /// not authority, and a table consulted *after* the bind could already have revoked
    /// the client whose driver just took over.
    ///
    /// `operation_id` is the identity of the bind, not of the driver. A transport that
    /// lost the answer retries with the same id and gets the same epoch and sequence
    /// back; only a proven stop may mint a new epoch (Task 7), so a second operation
    /// here is a refusal rather than a takeover.
    /// Binds, or replays, the one driver allowed to report this root.
    ///
    /// Synchronous on purpose: every step is a lock-and-check, so an `async fn` would
    /// only invite the caller to build a runtime around it (and the socket loop did).
    pub fn bind_foreground_driver(
        &self,
        authorization: &yi_agent_lifecycle::types::RootAuthorization,
        operation_id: &str,
    ) -> Result<yi_agent_lifecycle::foreground::DriverBinding, RuntimeCoordinatorError> {
        use yi_agent_lifecycle::foreground::{
            DriverBinding, ForegroundFence, RootRef, SecretCapability,
        };
        if !self.foreground_activation.is_enabled() {
            // The switch exists so a wire client cannot reach the new admission rules
            // before the whole loop is wired. Answering anything but a refusal would
            // advertise a contract this build does not honour.
            return Err(RuntimeCoordinatorError::AdmissionClosed(
                "foreground root lifecycle is not enabled in this build".into(),
            ));
        }
        if operation_id.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "a driver bind needs an operation id".into(),
            ));
        }
        let root: TaskId = authorization
            .root_id
            .parse()
            .map_err(|_| RuntimeCoordinatorError::Supervisor("root id is not a task id".into()))?;
        if authorization.daemon_instance_id != self.generation {
            // An authorization minted by another daemon generation names a runtime this
            // process is not: its authority table is gone, and accepting it would let a
            // stale grant be spent twice (once per generation).
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                authorization.root_id.clone(),
            ));
        }
        let now = Instant::now();
        let binding_epoch = self.with_foreground_bridge(|bridge| {
            if !bridge.presents_capability(
                &authorization.root_id,
                &authorization.client_run_id,
                &authorization.capability,
                now,
            ) {
                // Covers a revoked client, an expired lease, a capability for another
                // root, and a capability the guardian never issued. They are one answer
                // on purpose: telling them apart would describe the table.
                return Err(RuntimeCoordinatorError::AuthorityDenied(
                    authorization.root_id.clone(),
                ));
            }
            if bridge
                .authority()
                .installed_identity(&authorization.root_id)
                .is_none_or(|(_, scope_key, _)| scope_key != authorization.scope_key)
            {
                // The scope key is how the bridge remembers which project an authority
                // belongs to. An authorization that carries a different one was issued
                // for another scope, so binding through it would classify this root
                // under a decision nobody made about it.
                return Err(RuntimeCoordinatorError::AuthorityDenied(
                    authorization.root_id.clone(),
                ));
            }
            bridge
                .authority()
                .binding_epoch(&authorization.root_id)
                .ok_or_else(|| {
                    RuntimeCoordinatorError::AuthorityDenied(authorization.root_id.clone())
                })
        })?;
        let record = {
            let mut repository = lock_unpoisoned(&self.repository);
            repository.bind_foreground_driver(
                &root,
                &authorization.client_run_id,
                binding_epoch,
                operation_id,
            )?
        };
        // The capability is minted here and kept only in this process. A row that could
        // be read back would hand a future process the rights of a dead driver.
        let capability = {
            let mut drivers = lock_unpoisoned(&self.foreground_drivers);
            match drivers.get(&authorization.root_id) {
                // Same operation, same driver epoch: this is the caller's retry of a bind
                // whose answer it lost. Hand back the secret it was already given.
                Some(live)
                    if live.operation_id == operation_id
                        && live.driver_epoch == record.driver_epoch
                        && live.owner == authorization.client_run_id =>
                {
                    SecretCapability::new(live.capability.clone())
                }
                _ => {
                    let capability = SecretCapability::new(format!(
                        "{}:{}:{}",
                        Uuid::new_v4(),
                        record.driver_epoch,
                        record.attempt
                    ));
                    drivers.insert(
                        authorization.root_id.clone(),
                        LiveDriver {
                            driver_epoch: record.driver_epoch,
                            binding_epoch,
                            owner: authorization.client_run_id.clone(),
                            operation_id: operation_id.to_string(),
                            capability: capability.expose().to_string(),
                        },
                    );
                    capability
                }
            }
        };
        Ok(DriverBinding {
            fence: ForegroundFence {
                root: RootRef {
                    session_id: record.session,
                    root_id: authorization.root_id.clone(),
                    attempt_id: record.attempt,
                },
                generation: self.generation.clone(),
                binding_epoch,
                driver_epoch: record.driver_epoch,
            },
            last_seq: record.last_seq,
            driver_capability: capability,
        })
    }

    /// Applies one activity report from the driver that holds this root.
    ///
    /// The capability is checked against the live in-memory entry *and* the reported
    /// fence, and then the repository re-checks everything against the persisted row.
    /// Both are needed: the memory check gives a fast `stale_driver` without a write, the
    /// persisted check is what stops a bind committed after either read.
    pub fn set_foreground_activity(
        &self,
        driver_capability: &yi_agent_lifecycle::foreground::SecretCapability,
        update: &yi_agent_lifecycle::foreground::ActivityUpdate,
    ) -> Result<yi_agent_lifecycle::foreground::ActivitySnapshot, RuntimeCoordinatorError> {
        if !self.foreground_activation.is_enabled() {
            return Err(RuntimeCoordinatorError::AdmissionClosed(
                "foreground root lifecycle is not enabled in this build".into(),
            ));
        }
        {
            let drivers = lock_unpoisoned(&self.foreground_drivers);
            let live = drivers.get(&update.fence.root.root_id).ok_or_else(|| {
                // No driver was ever issued, or the daemon restarted. Either way this
                // capability cannot be the current one.
                RuntimeCoordinatorError::AuthorityDenied(update.fence.root.root_id.clone())
            })?;
            if live.driver_epoch != update.fence.driver_epoch
                || live.binding_epoch != update.fence.binding_epoch
            {
                return Err(RuntimeCoordinatorError::Repository(
                    RepositoryError::Foreground(crate::foreground::ForegroundError::StaleDriver),
                ));
            }
            if live.capability != driver_capability.expose() {
                return Err(RuntimeCoordinatorError::AuthorityDenied(
                    update.fence.root.root_id.clone(),
                ));
            }
        }
        if update.fence.generation != self.generation {
            // A report minted for a previous daemon process: its epoch numbers mean
            // nothing here, and accepting it would let a restart be overwritten by a
            // message written before it.
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(crate::foreground::ForegroundError::StaleAttempt),
            ));
        }
        let mut repository = lock_unpoisoned(&self.repository);
        repository
            .apply_foreground_activity(update)
            .map_err(RuntimeCoordinatorError::Repository)
    }

    /// Reads what a freeze would stop, without freezing or stopping anything.
    ///
    /// The read-only twin of [`Self::freeze_foreground_root`], added so a user can see
    /// the impact before deciding. It deliberately does not write the freeze: merely
    /// looking at a conversation must not close its admission, or an accidental click
    /// on "inspect" would silently halt the work the user is watching.
    ///
    /// The authority check is the same one prepare uses, so an observer cannot read
    /// somebody else's impact.
    pub fn inspect_foreground_recovery(
        &self,
        authorization: &yi_agent_lifecycle::types::RootAuthorization,
        expected: &yi_agent_lifecycle::foreground::ForegroundFence,
    ) -> Result<yi_agent_lifecycle::foreground::RecoveryImpact, RuntimeCoordinatorError> {
        use yi_agent_lifecycle::foreground::{
            ExecutionIdentity, ExecutionKind, RecoveryImpact, RootRef,
        };
        if !self.foreground_activation.is_enabled() {
            return Err(RuntimeCoordinatorError::AdmissionClosed(
                "foreground root lifecycle is not enabled in this build".into(),
            ));
        }
        self.ensure_foreground_authority(authorization, &expected.root.root_id)?;
        let task: TaskId =
            expected.root.root_id.parse().map_err(|_| {
                RuntimeCoordinatorError::Supervisor("root id is not a task id".into())
            })?;
        // The fence's epochs must still describe the persisted row. An inspect for an
        // attempt that has moved on would show an impact about a different
        // conversation, which is worse than refusing.
        {
            let repository = lock_unpoisoned(&self.repository);
            let Some(persisted) = repository.persisted_foreground_root(&task)? else {
                return Err(RuntimeCoordinatorError::Repository(
                    RepositoryError::Foreground(
                        crate::foreground::ForegroundError::RecoveryAuthorityMissing,
                    ),
                ));
            };
            if persisted.binding_epoch != expected.binding_epoch
                || persisted.driver_epoch != expected.driver_epoch
                || expected.generation != self.generation
            {
                return Err(RuntimeCoordinatorError::Repository(
                    RepositoryError::Foreground(crate::foreground::ForegroundError::StaleAttempt),
                ));
            }
        }
        let slots = self
            .foreground_commit_gate
            .snapshot_root(&expected.root.root_id);
        let mut executions: Vec<ExecutionIdentity> = Vec::new();
        let mut child_ids: Vec<String> = Vec::new();
        let mut push = |task: &TaskId, kind: ExecutionKind| {
            let execution = ExecutionIdentity {
                execution_id: format!("{kind:?}:{}:{}", task, expected.root.attempt_id),
                task_id: task.to_string(),
                attempt_id: expected.root.attempt_id.clone(),
                kind,
            };
            if !executions.iter().any(|seen| seen == &execution) {
                executions.push(execution);
            }
            let id = task.to_string();
            if !child_ids.contains(&id) {
                child_ids.push(id);
            }
        };
        for task in slots.starting.iter().chain(slots.running.iter()) {
            push(task, ExecutionKind::Worker);
        }
        let session: RootSessionId = expected.root.session_id.parse().map_err(|_| {
            RuntimeCoordinatorError::Supervisor("session id is not a session".into())
        })?;
        for child in self.registered_tasks_of(&session)? {
            if child == task {
                continue;
            }
            push(&child, ExecutionKind::Worker);
        }
        child_ids.sort();
        // Report the *stored* freeze when one exists: a second inspect after a prepare
        // must describe the set the prepare is actually proving, not a fresh estimate
        // that could differ by a slot. When nothing was frozen yet, the in-memory
        // snapshot is the best available estimate -- and it is only an estimate, so it
        // is written nowhere.
        let stored = {
            let repository = lock_unpoisoned(&self.repository);
            repository.frozen_execution_set(&task)?
        };
        let (version, blocked) = match stored {
            Some((version, frozen)) => (
                version,
                frozen
                    .iter()
                    .map(|execution| execution.execution_id.clone())
                    .collect::<Vec<_>>(),
            ),
            None => (
                0,
                executions
                    .iter()
                    .map(|execution| execution.execution_id.clone())
                    .collect::<Vec<_>>(),
            ),
        };
        Ok(RecoveryImpact {
            root: RootRef {
                session_id: expected.root.session_id.clone(),
                root_id: expected.root.root_id.clone(),
                attempt_id: expected.root.attempt_id.clone(),
            },
            stopped_execution_ids: Vec::new(),
            blocked_execution_ids: blocked,
            child_ids,
            version,
            reason: "foreground recovery inspection".to_string(),
        })
    }

    /// Reads the committed activity of one root, without writing anything.
    ///
    /// Read-only on purpose: a query must never refresh a deadline or a phase. The
    /// caller's authorization is checked against the live table exactly like a bind, so
    /// an observer cannot poll a conversation it does not own.
    pub fn get_foreground_activity(
        &self,
        authorization: &yi_agent_lifecycle::types::RootAuthorization,
        root: &yi_agent_lifecycle::foreground::RootRef,
    ) -> Result<Option<yi_agent_lifecycle::foreground::ActivitySnapshot>, RuntimeCoordinatorError>
    {
        if !self.foreground_activation.is_enabled() {
            return Err(RuntimeCoordinatorError::AdmissionClosed(
                "foreground root lifecycle is not enabled in this build".into(),
            ));
        }
        if root.root_id != authorization.root_id {
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                root.root_id.clone(),
            ));
        }
        if authorization.daemon_instance_id != self.generation {
            // A query answered across generations would describe a table this process
            // does not have: the rows were written by a daemon that is gone, and the
            // in-memory authority that justified them went with it.
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                root.root_id.clone(),
            ));
        }
        let now = Instant::now();
        self.with_foreground_bridge(|bridge| {
            if !bridge.presents_capability(
                &authorization.root_id,
                &authorization.client_run_id,
                &authorization.capability,
                now,
            ) {
                return Err(RuntimeCoordinatorError::AuthorityDenied(
                    root.root_id.clone(),
                ));
            }
            if bridge
                .authority()
                .installed_identity(&authorization.root_id)
                .is_none_or(|(_, scope_key, _)| scope_key != authorization.scope_key)
            {
                // Same rule as a bind: a capability carried under another scope's key
                // was issued for a different project decision.
                return Err(RuntimeCoordinatorError::AuthorityDenied(
                    root.root_id.clone(),
                ));
            }
            Ok(())
        })?;
        let task: TaskId = root
            .root_id
            .parse()
            .map_err(|_| RuntimeCoordinatorError::Supervisor("root id is not a task id".into()))?;
        let repository = lock_unpoisoned(&self.repository);
        repository
            .foreground_activity(&task)
            .map_err(RuntimeCoordinatorError::Repository)
    }

    /// Freezes one root for a rebind and reports what it must stop.
    ///
    /// Three steps, and the order is the whole guarantee:
    ///
    /// 1. freeze the root in the gate, which refuses new admissions and cancels
    ///    starting slots, and returns the live set the gate knows;
    /// 2. merge that set with what the supervisor has registered, so a child that was
    ///    admitted but whose factory has not been reached is still in the set;
    /// 3. persist that closed set with a fresh version.
    ///
    /// The merge is why this cannot be "read the supervisors and freeze": between
    /// those two reads a spawn would be admitted and land in neither view. Freezing
    /// first means anything arriving later is refused, so the set read afterwards is
    /// already closed.
    ///
    /// The gate is released before any waiting. Nothing here awaits, blocks on a
    /// worker, or talks to a process: stopping is the caller's job, outside this call.
    pub fn freeze_foreground_root(
        &self,
        root: &yi_agent_lifecycle::foreground::RootRef,
    ) -> Result<yi_agent_lifecycle::foreground::RecoveryImpact, RuntimeCoordinatorError> {
        use yi_agent_lifecycle::foreground::{
            ExecutionIdentity, ExecutionKind, ForegroundFence, RecoveryImpact, RootRef,
        };
        if !self.foreground_activation.is_enabled() {
            return Err(RuntimeCoordinatorError::AdmissionClosed(
                "foreground root lifecycle is not enabled in this build".into(),
            ));
        }
        let task: TaskId = root
            .root_id
            .parse()
            .map_err(|_| RuntimeCoordinatorError::Supervisor("root id is not a task id".into()))?;
        if self.foreground_commit_gate.is_frozen(&root.root_id.clone()) {
            // A second freeze would replace the set the first one is proving, and the
            // caller would then be verifying evidence against a different set than the
            // one its stop requests went out for.
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(crate::foreground::ForegroundError::OperationConflict),
            ));
        }
        // The persisted row is the fence: an attempt that has already moved on must not
        // be frozen as if it were still current.
        let persisted = {
            let repository = lock_unpoisoned(&self.repository);
            repository.persisted_foreground_root(&task)?
        };
        let Some(persisted) = persisted else {
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(
                    crate::foreground::ForegroundError::RecoveryAuthorityMissing,
                ),
            ));
        };
        let fence = ForegroundFence {
            root: RootRef {
                session_id: root.session_id.clone(),
                root_id: root.root_id.clone(),
                attempt_id: root.attempt_id.clone(),
            },
            generation: self.generation.clone(),
            binding_epoch: persisted.binding_epoch,
            driver_epoch: persisted.driver_epoch,
        };
        // Freeze first: from here on nothing new is admitted under this root, so the
        // set collected next cannot grow.
        let frozen_slots = self
            .foreground_commit_gate
            .freeze_root(&root.root_id.clone());
        let mut executions: Vec<ExecutionIdentity> = Vec::new();
        let mut child_ids: Vec<String> = Vec::new();
        let mut push = |task: &TaskId, kind: ExecutionKind| {
            // One identity per task *and* attempt. Restarting the same task mints a new
            // attempt, so evidence written here can never match the new execution.
            let attempt = root.attempt_id.clone();
            let execution = ExecutionIdentity {
                execution_id: format!("{kind:?}:{}:{attempt}", task),
                task_id: task.to_string(),
                attempt_id: attempt,
                kind,
            };
            if !executions.iter().any(|seen| seen == &execution) {
                executions.push(execution);
            }
            let id = task.to_string();
            if !child_ids.contains(&id) {
                child_ids.push(id);
            }
        };
        for task in frozen_slots
            .starting
            .iter()
            .chain(frozen_slots.running.iter())
        {
            push(task, ExecutionKind::Worker);
        }
        // Registered children that never reached the gate still belong to the set.
        // The root itself is *excluded*: it has no daemon worker, so demanding a
        // worker join for it would invent evidence the spec forbids. Its foreground
        // turn is stopped by the host and proven through its tool groups instead.
        let session: RootSessionId = root.session_id.parse().map_err(|_| {
            RuntimeCoordinatorError::Supervisor("session id is not a session".into())
        })?;
        for child in self.registered_tasks_of(&session)? {
            if child == task {
                continue;
            }
            push(&child, ExecutionKind::Worker);
        }
        child_ids.sort();
        let (version, frozen) = {
            let mut repository = lock_unpoisoned(&self.repository);
            repository.freeze_foreground_root(&fence, &executions, "foreground recovery")?
        };
        Ok(RecoveryImpact {
            root: fence.root.clone(),
            stopped_execution_ids: Vec::new(),
            blocked_execution_ids: frozen
                .iter()
                .map(|execution| execution.execution_id.clone())
                .collect(),
            child_ids,
            version,
            reason: "foreground recovery".to_string(),
        })
    }

    /// Re-checks the stored evidence against the frozen set, inside one transaction.
    ///
    /// Called before a confirmation is issued and again inside the recovery commit,
    /// because between those two moments the evidence could have been superseded. The
    /// set is read from persistence rather than memory: after a restart the in-memory
    /// set is gone, and "no pending stop" would otherwise read as "everything
    /// stopped".
    pub fn verify_foreground_quiescence(
        &self,
        fence: &yi_agent_lifecycle::foreground::ForegroundFence,
    ) -> Result<(), RuntimeCoordinatorError> {
        if !self.foreground_activation.is_enabled() {
            return Err(RuntimeCoordinatorError::AdmissionClosed(
                "foreground root lifecycle is not enabled in this build".into(),
            ));
        }
        let task: TaskId =
            fence.root.root_id.parse().map_err(|_| {
                RuntimeCoordinatorError::Supervisor("root id is not a task id".into())
            })?;
        let repository = lock_unpoisoned(&self.repository);
        let Some((version, frozen)) = repository.frozen_execution_set(&task)? else {
            // No freeze at all: nothing was ever closed, so nothing can be verified.
            // Reporting success here is what would let a rebind skip the stop proof.
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(crate::foreground::ForegroundError::StopUnproven(
                    vec![fence.root.root_id.clone()],
                )),
            ));
        };
        let _ = version;
        let evidence = repository.stop_evidence_for(&task, &fence.root.attempt_id)?;
        let report =
            yi_agent_lifecycle::foreground::assess_quiescence(fence, version, &frozen, &evidence);
        if !report.blocked.is_empty() {
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(crate::foreground::ForegroundError::StopUnproven(
                    report
                        .blocked
                        .iter()
                        .map(|execution| execution.execution_id.clone())
                        .collect(),
                )),
            ));
        }
        Ok(())
    }

    /// Prepares a recovery: freeze, stop, and issue a confirmation only if proven.
    ///
    /// Authorization comes first, then the freeze. That order matters: a caller with
    /// no authority must not be able to close a conversation's admission even
    /// temporarily, and a freeze is not reversible.
    ///
    /// The token is withheld while any frozen execution is unproven, so "prepare
    /// returned" never means "you may commit". It is bound to the request
    /// fingerprint, the fence and the set version, and it expires.
    pub fn prepare_foreground_recovery(
        &self,
        authorization: &yi_agent_lifecycle::types::RootAuthorization,
        request: &yi_agent_lifecycle::foreground::RecoveryRequest,
    ) -> Result<yi_agent_lifecycle::foreground::RecoveryOperationStatus, RuntimeCoordinatorError>
    {
        use yi_agent_lifecycle::foreground::{
            RecoveryOperationStatus, RecoveryPreview, SecretCapability,
        };
        if !self.foreground_activation.is_enabled() {
            return Err(RuntimeCoordinatorError::AdmissionClosed(
                "foreground root lifecycle is not enabled in this build".into(),
            ));
        }
        self.ensure_foreground_authority(authorization, &request.expected.root.root_id)?;
        // The request names the attempt it expects; a fence whose attempt does not
        // match the live row is stale, and stopping under it would close the wrong
        // conversation.
        let root_task: TaskId =
            request.expected.root.root_id.parse().map_err(|_| {
                RuntimeCoordinatorError::Supervisor("root id is not a task id".into())
            })?;
        let persisted = {
            let repository = lock_unpoisoned(&self.repository);
            repository.persisted_foreground_root(&root_task)?
        };
        let Some(persisted) = persisted else {
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(
                    crate::foreground::ForegroundError::RecoveryAuthorityMissing,
                ),
            ));
        };
        if persisted.binding_epoch != request.expected.binding_epoch
            || persisted.driver_epoch != request.expected.driver_epoch
            || request.expected.generation != self.generation
        {
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(crate::foreground::ForegroundError::StaleDriver),
            ));
        }
        {
            // Refuse before freezing: a freeze is not reversible, so a caller must not
            // be able to close a conversation's admission by asking to "recover" a root
            // that is done.
            let repository = lock_unpoisoned(&self.repository);
            if !repository.foreground_attempt_is_stalled(&root_task)? {
                return Err(RuntimeCoordinatorError::Repository(
                    RepositoryError::Foreground(
                        crate::foreground::ForegroundError::RecoveryRequired,
                    ),
                ));
            }
        }
        let impact = self.freeze_foreground_root(&request.expected.root)?;
        // The freeze closed admission; now ask whether the set it closed is proven
        // stopped. A failure here is information, not an error path: the caller gets
        // `Blocked` with the entities it must deal with.
        let unproven = self.verify_foreground_quiescence(&request.expected);
        let fingerprint = format!(
            "{}:{}:{}:{}",
            request.operation_id,
            request.expected.root.root_id,
            request.expected.root.attempt_id,
            impact.version
        );
        let request_json = serde_json::to_string(&request.expected)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        {
            let mut repository = lock_unpoisoned(&self.repository);
            repository.record_foreground_recovery_prepare(
                &root_task,
                &request.operation_id,
                &request.expected.root.attempt_id,
                &fingerprint,
                &request_json,
                &impact,
            )?;
        }
        match unproven {
            Ok(()) => {
                let token = SecretCapability::new(format!(
                    "{}:{}:{}",
                    Uuid::new_v4(),
                    impact.version,
                    request.operation_id
                ));
                let expires_at = Instant::now() + FOREGROUND_CONFIRMATION_WINDOW;
                let preview = RecoveryPreview {
                    request: request.clone(),
                    impact: impact.clone(),
                    confirmation_token: Some(SecretCapability::new(token.expose().to_string())),
                    expires_at: Some(chrono::Utc::now().to_rfc3339()),
                };
                lock_unpoisoned(&self.foreground_confirmations).insert(
                    key_of(&request.expected.root.root_id, &request.operation_id),
                    PreparedRecovery {
                        fence: request.expected.clone(),
                        fingerprint,
                        impact_version: impact.version,
                        token: token.expose().to_string(),
                        expires_at,
                    },
                );
                Ok(RecoveryOperationStatus::Ready(preview))
            }
            Err(RuntimeCoordinatorError::Repository(RepositoryError::Foreground(
                crate::foreground::ForegroundError::StopUnproven(blocked),
            ))) => Ok(RecoveryOperationStatus::Blocked(
                yi_agent_lifecycle::foreground::RecoveryImpact {
                    blocked_execution_ids: blocked,
                    ..impact
                },
            )),
            Err(error) => Err(error),
        }
    }

    /// Commits a prepared recovery, or replays its receipt.
    ///
    /// The confirmation is consumed only after the transaction commits. Consuming it
    /// first would let a rollback burn a token for a recovery that never happened.
    pub fn recover_foreground_root(
        &self,
        authorization: &yi_agent_lifecycle::types::RootAuthorization,
        request: &yi_agent_lifecycle::foreground::RecoveryRequest,
        token: &yi_agent_lifecycle::foreground::SecretCapability,
    ) -> Result<yi_agent_lifecycle::foreground::RecoveryResult, RuntimeCoordinatorError> {
        use crate::foreground::ForegroundError;
        if !self.foreground_activation.is_enabled() {
            return Err(RuntimeCoordinatorError::AdmissionClosed(
                "foreground root lifecycle is not enabled in this build".into(),
            ));
        }
        self.ensure_foreground_authority(authorization, &request.expected.root.root_id)?;
        let root_task: TaskId =
            request.expected.root.root_id.parse().map_err(|_| {
                RuntimeCoordinatorError::Supervisor("root id is not a task id".into())
            })?;
        let key = key_of(&request.expected.root.root_id, &request.operation_id);
        let prepared = lock_unpoisoned(&self.foreground_confirmations)
            .get(&key)
            .cloned();
        // A replay of an already committed operation must work without a token: the
        // token was consumed by the first call and the receipt is the answer.
        let already = {
            let repository = lock_unpoisoned(&self.repository);
            repository.foreground_recovery_result(&root_task, &request.operation_id)?
        };
        if let Some(result) = already {
            if prepared
                .as_ref()
                .is_some_and(|prepared| prepared.fence != request.expected)
            {
                return Err(RuntimeCoordinatorError::Repository(
                    RepositoryError::Foreground(ForegroundError::OperationConflict),
                ));
            }
            return Ok(result);
        }
        let _ = token;
        let Some(prepared) = prepared else {
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(ForegroundError::ConfirmationRequired),
            ));
        };
        if prepared.fence != request.expected {
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(ForegroundError::StaleAttempt),
            ));
        }
        if prepared.token != token.expose() {
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(ForegroundError::ConfirmationRequired),
            ));
        }
        if Instant::now() >= prepared.expires_at {
            lock_unpoisoned(&self.foreground_confirmations).remove(&key);
            return Err(RuntimeCoordinatorError::Repository(
                RepositoryError::Foreground(ForegroundError::ConfirmationExpired),
            ));
        }
        // Re-verify immediately before the transaction: the confirmation was issued
        // earlier, and evidence could have been withdrawn or the set replaced.
        self.verify_foreground_quiescence(&request.expected)?;
        let successor = Uuid::new_v4().to_string();
        let result = {
            let mut repository = lock_unpoisoned(&self.repository);
            repository.commit_foreground_recovery(
                &root_task,
                &request.operation_id,
                &prepared.fingerprint,
                &request.expected.root.attempt_id,
                &successor,
            )?
        };
        // Committed: the token has served its purpose. Dropping the driver entry makes
        // the old driver's capability stop working even before a new bind.
        lock_unpoisoned(&self.foreground_confirmations).remove(&key);
        lock_unpoisoned(&self.foreground_drivers).remove(&request.expected.root.root_id);
        // The in-memory gate still holds the old root frozen. That is deliberate: the
        // successor has no executions, and a later bind is what reopens admission.
        Ok(result)
    }

    /// Reads one recovery operation's state, after re-authenticating the caller.
    ///
    /// A committed receipt outlives the token and the generation that wrote it, so a
    /// host that lost the answer can still learn what happened -- but only with a
    /// valid authorization for the root.
    pub fn foreground_recovery_status(
        &self,
        authorization: &yi_agent_lifecycle::types::RootAuthorization,
        root: &yi_agent_lifecycle::foreground::RootRef,
        operation: &str,
    ) -> Result<
        Option<yi_agent_lifecycle::foreground::RecoveryOperationStatus>,
        RuntimeCoordinatorError,
    > {
        use yi_agent_lifecycle::foreground::{
            RecoveryOperationStatus, RecoveryPreview, SecretCapability,
        };
        if !self.foreground_activation.is_enabled() {
            return Err(RuntimeCoordinatorError::AdmissionClosed(
                "foreground root lifecycle is not enabled in this build".into(),
            ));
        }
        self.ensure_foreground_authority(authorization, &root.root_id)?;
        let root_task: TaskId = root
            .root_id
            .parse()
            .map_err(|_| RuntimeCoordinatorError::Supervisor("root id is not a task id".into()))?;
        let repository = lock_unpoisoned(&self.repository);
        if let Some(result) = repository.foreground_recovery_result(&root_task, operation)? {
            return Ok(Some(RecoveryOperationStatus::Committed(result)));
        }
        let phase = repository.foreground_recovery_phase(&root_task, operation)?;
        let Some(phase) = phase else {
            return Ok(None);
        };
        Ok(Some(match phase.as_str() {
            "preparing" => RecoveryOperationStatus::Preparing,
            "needs_preview" => RecoveryOperationStatus::NeedsPreview,
            "blocked" | "ready" => {
                // The preview itself lived in memory; after a restart only the phase
                // survives, and the honest answer is "prepare again".
                let prepared = lock_unpoisoned(&self.foreground_confirmations)
                    .get(&key_of(&root.root_id, operation))
                    .cloned();
                match prepared {
                    Some(prepared) => RecoveryOperationStatus::Ready(RecoveryPreview {
                        request: yi_agent_lifecycle::foreground::RecoveryRequest {
                            expected: prepared.fence.clone(),
                            operation_id: operation.to_string(),
                        },
                        impact: yi_agent_lifecycle::foreground::RecoveryImpact {
                            root: prepared.fence.root.clone(),
                            stopped_execution_ids: Vec::new(),
                            blocked_execution_ids: Vec::new(),
                            child_ids: Vec::new(),
                            version: prepared.impact_version,
                            reason: "foreground recovery".to_string(),
                        },
                        confirmation_token: Some(SecretCapability::new(prepared.token.clone())),
                        expires_at: Some(chrono::Utc::now().to_rfc3339()),
                    }),
                    None => RecoveryOperationStatus::NeedsPreview,
                }
            }
            _ => {
                return Err(RuntimeCoordinatorError::Repository(
                    RepositoryError::Foreground(crate::foreground::ForegroundError::CorruptBinding),
                ));
            }
        }))
    }

    /// Checks a root authorization against the live bridge, the same way a bind does.
    fn ensure_foreground_authority(
        &self,
        authorization: &yi_agent_lifecycle::types::RootAuthorization,
        root_id: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        if authorization.root_id != root_id {
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                root_id.to_string(),
            ));
        }
        if authorization.daemon_instance_id != self.generation {
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                root_id.to_string(),
            ));
        }
        let now = Instant::now();
        // Recovery is exactly the case a `RecoveryOnly` install exists for: the old
        // owner is gone, so nobody holds business authority, but the guardian can still
        // vouch for the same secret. Accepting only `Business` here would make recovery
        // depend on the very authority it is trying to replace.
        self.with_foreground_bridge(|bridge| {
            if !bridge.presents_capability(
                root_id,
                &authorization.client_run_id,
                &authorization.capability,
                now,
            ) && !bridge.presents_recovery_capability(
                root_id,
                &authorization.client_run_id,
                &authorization.capability,
                now,
            ) {
                return Err(RuntimeCoordinatorError::AuthorityDenied(
                    root_id.to_string(),
                ));
            }
            if bridge
                .authority()
                .installed_identity(root_id)
                .is_none_or(|(_, scope_key, _)| scope_key != authorization.scope_key)
            {
                return Err(RuntimeCoordinatorError::AuthorityDenied(
                    root_id.to_string(),
                ));
            }
            Ok(())
        })
    }

    /// Records one trusted party's stop observation for a frozen execution.
    ///
    /// Not reachable from the business socket: the daemon's own join observer and the
    /// guardian's private bridge are the only callers. A business client that could
    /// reach this would be able to mint the very proof the freeze exists to demand.
    pub fn record_foreground_stop_evidence(
        &self,
        evidence: &yi_agent_lifecycle::foreground::StopEvidence,
    ) -> Result<yi_agent_lifecycle::foreground::StopEvidence, RuntimeCoordinatorError> {
        if !self.foreground_activation.is_enabled() {
            return Err(RuntimeCoordinatorError::AdmissionClosed(
                "foreground root lifecycle is not enabled in this build".into(),
            ));
        }
        let mut repository = lock_unpoisoned(&self.repository);
        repository
            .record_stop_evidence(evidence)
            .map_err(RuntimeCoordinatorError::Repository)
    }

    /// Every task a session's supervisor has registered, sorted.
    ///
    /// Reads through `try_lock` rather than awaiting: this runs while a root is frozen
    /// and a supervisor lock held across an await here would stall unrelated work. A
    /// busy supervisor yields an empty list, which makes the freeze look smaller than
    /// it is — so the caller must verify against persistence, not against this.
    fn registered_tasks_of(
        &self,
        session: &RootSessionId,
    ) -> Result<Vec<TaskId>, RuntimeCoordinatorError> {
        let mut tasks = {
            let supervisors = lock_unpoisoned(&self.supervisors);
            let Some(supervisor) = supervisors.get(session) else {
                return Ok(Vec::new());
            };
            match supervisor.try_lock() {
                Ok(supervisor) => supervisor.task_ids(),
                // A busy supervisor is an error, not an empty list: a set that
                // silently came back smaller would make the freeze look complete when
                // it was not, and the missing children would never be proven stopped.
                Err(_) => {
                    return Err(RuntimeCoordinatorError::Supervisor(
                        "the session is busy; the frozen execution set could not be enumerated"
                            .into(),
                    ));
                }
            }
        };
        tasks.sort_by_key(|task| task.to_string());
        Ok(tasks)
    }

    /// Closes one client's admission and returns the roots it owned.
    ///
    /// Idempotent. Only this client's tree is affected: other clients keep
    /// admitting work, which is the difference between a client drain and the
    /// project-level drain [`Self::begin_draining`] performs.
    pub fn close_client_admission(&self, client: &str) -> Vec<RootId> {
        // Closing admission and cancelling the client's starting executions are one
        // step, for the same reason commit is: a spawn that commits after this must
        // be refused, and a spawn that committed before it must be cancelled rather
        // than left running with nobody to ask. Nothing awaits inside.
        // Close the gate first: commit observes this owner's tombstone even
        // before the client ledger is updated. Never hold clients while taking
        // the gate (commit takes them in the opposite order).
        self.foreground_commit_gate.release_owner(client);
        let roots = lock_unpoisoned(&self.clients).close_client_admission(client);
        {
            // A released owner's driver capability must stop working with its
            // admission: leaving it in the map would let a driver that outlived the
            // release keep writing activity for a root nobody owns.
            let mut drivers = lock_unpoisoned(&self.foreground_drivers);
            drivers.retain(|_, driver| driver.owner != client);
        }
        let repository = lock_unpoisoned(&self.repository);
        for root in &roots {
            // Best effort: a failure to *record* the exit must not reopen
            // admission that the in-memory table already closed.
            let _ =
                crate::lifecycle::store::record_exit(&repository, root, ExitReason::ClientReleased);
        }
        roots
    }

    /// Close one client's admission and report whether it was the last one.
    ///
    /// Returns `true` when the departing client was the final open one, i.e. when
    /// this exit means the whole scope must drain. That distinction is the whole
    /// point: a single frontend leaving closes only its own tree, and a still-open
    /// TUI must never be told the project is draining.
    pub fn release_client(&self, client: &str) -> bool {
        let _ = self.close_client_admission(client);
        let mut clients = lock_unpoisoned(&self.clients);
        if clients.open_clients() == 0 {
            clients.begin_global_drain();
            self.draining.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Close admission, then stop everything the gate registered.
    ///
    /// The two halves are deliberately split. Closing and enumerating happens under
    /// the gate, because that is what makes "nothing new is admitted" and "this is
    /// the complete set" true together. Stopping happens *after* the gate is
    /// released: a cancel, a join or a supervisor lock held here would make an
    /// unrelated session's spawn wait for this client's teardown, and the plan
    /// forbids exactly that.
    ///
    /// `starting` slots are cancelled by the gate already; this waits for their
    /// answer. `running` slots already have a handle and are cancelled here.
    pub async fn release_owner_and_stop(
        &self,
        client: &str,
    ) -> Result<Vec<RootId>, RuntimeCoordinatorError> {
        let roots = self.close_client_admission(client);
        let released = self.foreground_commit_gate.release_owner(client);
        for task in &released.running {
            self.foreground_commit_gate.stopped(task);
        }
        for task in &released.starting {
            // A starting slot may still be waiting for a factory. Its own token was
            // cancelled under the gate, so the answer arrives without us holding
            // anything; wait for the slot to settle rather than reporting success on
            // an execution that may yet run.
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.foreground_commit_gate.is_starting(task) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        // A release must not claim more than it proved. Slots still live here either
        // ignored their cancellation or are running and their stop has not been
        // recorded; reporting them is what lets a caller retry instead of believing a
        // teardown succeeded.
        let outstanding = released
            .starting
            .iter()
            .chain(&released.running)
            .filter(|task| self.foreground_commit_gate.is_unsettled(task))
            .count();
        if outstanding > 0 {
            return Err(RuntimeCoordinatorError::StopUnproven {
                outstanding,
                roots: roots.clone(),
            });
        }
        Ok(roots)
    }

    /// Every task the session's supervisor knows about, root included.
    ///
    /// Test hook: the assertions are about what was *registered*, so they must read
    /// the live supervisor rather than a projection of it.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn children_of_root(&self, session: &RootSessionId) -> Vec<TaskId> {
        lock_unpoisoned(&self.supervisors)
            .get(session)
            .map(|supervisor| {
                supervisor
                    .try_lock()
                    .map(|supervisor| supervisor.task_ids())
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    }

    /// One watchdog scan that lists its candidates *before* the caller acts.
    ///
    /// Exists so a test can hold the scan's view of the world still while the
    /// classification changes underneath it -- the exact shape of the race the
    /// commit-time re-check defends against. Production calls
    /// [`Self::evaluate_watchdogs`] directly; this only splits the two phases.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub async fn evaluate_watchdogs_with_stale_candidates(
        &self,
        now: DateTime<Utc>,
        on_listed: impl FnOnce(),
    ) -> Result<usize, RuntimeCoordinatorError> {
        let watchdogs = lock_unpoisoned(&self.repository).active_attempt_watchdogs()?;
        // The world changes after the scan read it.
        on_listed();
        let mut terminal_count = 0;
        for watchdog in watchdogs {
            let Some(outcome) = evaluate_watchdog(
                &watchdog.snapshot.limits,
                &watchdog.snapshot.observation,
                now,
            ) else {
                continue;
            };
            let terminal = match outcome {
                WatchdogOutcome::Stalled => WatchdogTerminal::Stalled,
                WatchdogOutcome::TimedOut(kind) => WatchdogTerminal::TimedOut(kind),
                WatchdogOutcome::BudgetExhausted(kind) => WatchdogTerminal::BudgetExhausted(kind),
            };
            let elapsed_secs = now
                .signed_duration_since(watchdog.snapshot.observation.last_meaningful_at)
                .num_seconds()
                .max(0) as u64;
            let evidence = WatchdogEvidence {
                last_meaningful_event_id: watchdog.snapshot.last_meaningful_event_id,
                last_meaningful_at: watchdog.snapshot.observation.last_meaningful_at,
                elapsed_secs,
                current_wait: watchdog.snapshot.current_wait.clone(),
            };
            if self
                .record_watchdog_terminal(
                    &watchdog.session_id,
                    &watchdog.task_id,
                    terminal,
                    evidence,
                )
                .await?
            {
                terminal_count += 1;
            }
        }
        Ok(terminal_count)
    }

    /// Imports a pre-fix `stalled` snapshot for a root, for recovery tests.
    ///
    /// The production writer refuses a managed container on purpose (Task 5), so no
    /// production path can still produce this shape. What recovery has to handle is the
    /// *history*: rows that a previous build settled before the exemption existed. This
    /// hook writes exactly that history, through the repository's own terminal encoding,
    /// so the recovery reader meets a faithful row rather than a hand-set flag.
    ///
    /// Test hook only, and it must stay that way: a production entry point that accepts
    /// "please set this root stalled" would be the bypass the spec forbids.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn import_stalled_snapshot_for_test(
        &self,
        task: &TaskId,
        evidence: crate::repository::WatchdogEvidence,
    ) -> Result<(), RuntimeCoordinatorError> {
        lock_unpoisoned(&self.repository)
            .import_stalled_snapshot(task, &evidence)
            .map_err(RuntimeCoordinatorError::Repository)
    }

    /// Re-installs one root's authority as `RecoveryOnly`, keeping its capability.
    ///
    /// Test hook mirroring the guardian's own step: when an owner is revoked, the host
    /// that still holds the conversation's capability may be issued a recovery scope to
    /// break the stop/authorize cycle. Only the scope and owner change.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn install_recovery_authority_for_test(
        &self,
        previous: &yi_agent_lifecycle::types::RootAuthorization,
    ) -> Result<yi_agent_lifecycle::types::RootAuthorization, RuntimeCoordinatorError> {
        use yi_agent_lifecycle::foreground::{
            AuthorityMessage, AuthorityStamp, BridgeFrame, RootAuthorityScope,
        };
        let now = Instant::now();
        let stamp = AuthorityStamp {
            scope_key: previous.scope_key.clone(),
            generation: self.generation.clone(),
            owner: previous.client_run_id.clone(),
            root_id: previous.root_id.clone(),
            binding_epoch: 1,
            nonce: Uuid::new_v4().to_string(),
            remaining_lease_ms: 30_000,
            authority_scope: RootAuthorityScope::RecoveryOnly,
            workspace: std::path::PathBuf::from("/tmp"),
        };
        let answer = self.with_foreground_bridge(|bridge| {
            let mut repository = lock_unpoisoned(&self.repository);
            bridge.handle(
                BridgeFrame::Authority(AuthorityMessage::Install {
                    stamp,
                    authorization: Box::new(previous.clone()),
                }),
                &mut repository,
                now,
            )
        });
        if let Some(BridgeFrame::Denied { code, .. }) = answer {
            return Err(RuntimeCoordinatorError::AuthorityDenied(format!(
                "the recovery install was refused: {code:?}"
            )));
        }
        Ok(previous.clone())
    }

    /// A task's active attempt, read from the live supervisor.
    ///
    /// Test hook: watchdog tests must name the attempt the durable row points at,
    /// which is exactly the value a stale snapshot would disagree with.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn active_attempt_for_test(&self, task: &TaskId) -> Option<AttemptId> {
        lock_unpoisoned(&self.supervisors)
            .values()
            .find_map(|supervisor| {
                supervisor.try_lock().ok().and_then(|supervisor| {
                    supervisor
                        .task(task)
                        .map(|task| task.active_attempt_id().clone())
                })
            })
    }

    /// How many registered executions have not been proven stopped.
    ///
    /// Test hook: a cancelled handle that was never settled would still count here,
    /// so the assertion is about the gate's own bookkeeping rather than a projection.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn live_execution_count(&self) -> usize {
        self.foreground_commit_gate.live_count()
    }

    /// The fixture's direct repository handle, for building the durable
    /// contradictions the reader must refuse.
    ///
    /// Test hook only: production code never reaches around the coordinator to the
    /// repository, and doing so here is the point -- a corrupt row is something the
    /// production path cannot produce, so a test must be able to.
    ///
    /// Contention here is expected: the daemon's own threads take this lock while
    /// the test is between statements. A bare `try_lock()` therefore turned ordinary
    /// scheduling into a spurious `None` (and a `unwrap()` panic under the full
    /// workspace run). Waiting is bounded so a real same-thread re-entry -- which
    /// would deadlock a plain `lock()` -- still fails loudly instead of hanging.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn repository_for_test(&self) -> Option<std::sync::MutexGuard<'_, RuntimeRepository>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match self.repository.try_lock() {
                Ok(guard) => return Some(guard),
                Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                    return Some(poisoned.into_inner());
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "the test repository stayed locked for 10s; a test hook is being \
                         called while the guard is already held on this thread"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        }
    }

    /// Marks a root's classification for the admission tests.
    ///
    /// Test hook only: the real writer is the authenticated prepare (Task 3/9). The
    /// tests here need a root that is *already* pending or corrupt, and building one
    /// through the real bridge would test the bridge instead of the gate.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn record_foreground_class_for_test(
        &self,
        root: &TaskId,
        classification: crate::repository::foreground::ForegroundClassification,
    ) -> Result<(), RuntimeCoordinatorError> {
        lock_unpoisoned(&self.repository).record_foreground_root(
            &crate::repository::foreground::PersistedForegroundRoot {
                root: root.clone(),
                classification,
                binding_epoch: 0,
                driver_epoch: 0,
                owner_client_id: None,
                admission: crate::repository::foreground::AdmissionState::Closed,
                driver_bind_operation_id: None,
            },
        )?;
        Ok(())
    }

    /// Runs the guard a spawn commit consults, without spawning.
    ///
    /// Exposed so a test can prove a pending or corrupt root is refused *by name*
    /// instead of inferring it from a failed spawn that might have failed earlier.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn check_root_dispatchable_for_test(
        &self,
        session: &RootSessionId,
    ) -> Result<(), RuntimeCoordinatorError> {
        // `session_root` awaits the supervisor, which a synchronous test hook cannot
        // do. The assertion here is about the *dispatch guard*, not about waiting, so
        // a momentary busy supervisor is reported as such rather than being hidden.
        let supervisor = self.supervisor(session)?;
        let guard = supervisor
            .try_lock()
            .map_err(|_| RuntimeCoordinatorError::Supervisor("session is busy".to_string()))?;
        let root = guard.root_task_id().clone();
        drop(guard);
        self.ensure_root_dispatchable(&root)
    }

    /// Installs a test barrier inside the admission protocol.
    #[cfg(any(test, feature = "foreground-test-support"))]
    pub fn install_test_barrier(
        &self,
        point: &'static str,
        barrier: Arc<crate::foreground::TestBarrier>,
    ) {
        self.foreground_commit_gate
            .install_test_barrier(point, barrier);
    }

    /// Settles a start that will never be attempted.
    ///
    /// A committed child can fail before the factory is reached (workspace
    /// provisioning, a recovery gate, a provider profile refusal). The row and the
    /// slot already exist, so the honest outcome is to record that the execution is
    /// over rather than leave a starting slot that no one will ever answer for. The
    /// permit is dropped here too: a parked permit is a second claim on a slot that
    /// has none.
    fn abandon_foreground_start(&self, task: &TaskId) {
        lock_unpoisoned(&self.foreground_starting).remove(task);
        self.foreground_commit_gate.stopped(task);
    }

    /// Every root a client owns, for reclamation and diagnostics.
    pub fn owned_roots_of(&self, client: &str) -> Vec<RootId> {
        lock_unpoisoned(&self.clients).roots_of(client)
    }

    /// Whether a task's execution is proven to have stopped.
    ///
    /// Stays true after the lease is released, so a caller that checks late
    /// still sees the proof rather than "no record". `false` means "no evidence
    /// yet", never "assume stopped".
    pub fn execution_stopped(&self, task: &TaskId) -> bool {
        lock_unpoisoned(&self.pending_stops)
            .get(task)
            .is_some_and(|pending| pending.confirmation.is_stopped())
    }

    /// Tasks whose terminal state is durable but whose execution is unproven.
    pub fn unconfirmed_stops(&self) -> Vec<(TaskId, String)> {
        lock_unpoisoned(&self.pending_stops)
            .iter()
            .filter(|(_, pending)| !pending.confirmation.is_stopped())
            .map(|(task, pending)| (task.clone(), pending.attempt.clone()))
            .collect()
    }

    /// Tasks whose lease is still held while their stop is unproven.
    pub fn unproven_lease_tasks(&self) -> Vec<TaskId> {
        lock_unpoisoned(&self.pending_stops)
            .iter()
            .filter(|(_, pending)| !pending.released)
            .map(|(task, _)| task.clone())
            .collect()
    }

    /// Waits until every listed task's execution is confirmed stopped, or the
    /// grace period runs out. Returns the tasks that never confirmed.
    ///
    /// Poll-based on purpose: the proof is published by a join observer thread
    /// that has no channel to this coordinator, and the poll is bounded by the
    /// caller's budget rather than running forever.
    async fn await_confirmed_stops(&self, tasks: &[TaskId], grace: Duration) -> Vec<TaskId> {
        let deadline = Instant::now() + grace;
        loop {
            let remaining: Vec<TaskId> = tasks
                .iter()
                .filter(|task| !self.execution_stopped(task))
                .cloned()
                .collect();
            if remaining.is_empty() || Instant::now() >= deadline {
                return remaining;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// Remembers a task whose execution is not yet proven stopped, so a later
    /// reconcile pass can release its lease once the join lands.
    fn remember_pending_stop(
        &self,
        task: &TaskId,
        attempt: &str,
        confirmation: Option<&StopConfirmation>,
        abnormal: bool,
    ) {
        let mut pending = lock_unpoisoned(&self.pending_stops);
        // Keep the first record: a later pass observes the same unconfirmed
        // execution, and overwriting the attempt would lose which attempt the
        // proof belongs to.
        if pending.contains_key(task) {
            return;
        }
        let sequence = self.stop_sequence.fetch_add(1, Ordering::Relaxed);
        pending.insert(
            task.clone(),
            PendingStop {
                attempt: attempt.to_string(),
                // No confirmation at all means the supervisor already dropped the
                // handle before anyone captured its proof. Such a task can never
                // confirm, so it must keep its lease rather than be guessed stopped.
                confirmation: confirmation
                    .cloned()
                    .unwrap_or_else(StopConfirmation::never),
                abnormal,
                released: false,
                sequence,
            },
        );
    }

    /// Releases the running lease for tasks whose joins have now been proven.
    ///
    /// Returns the tasks released in this call, so the caller can log or assert
    /// on them. A task that ends abnormally is recorded in `root_owners` with
    /// `recovery_required` before its lease goes, which keeps the reason visible
    /// after a restart without changing the delivery or workspace retention rules.
    fn release_confirmed_stops(&self) -> Vec<TaskId> {
        let confirmed: Vec<(TaskId, String, bool, u64)> = {
            let pending = lock_unpoisoned(&self.pending_stops);
            pending
                .iter()
                .filter(|(_, entry)| !entry.released && entry.confirmation.is_stopped())
                .map(|(task, entry)| {
                    (
                        task.clone(),
                        entry.attempt.clone(),
                        entry.abnormal,
                        entry.sequence,
                    )
                })
                .collect()
        };
        for (task, _attempt, abnormal, sequence) in &confirmed {
            {
                let mut pending = lock_unpoisoned(&self.pending_stops);
                if let Some(entry) = pending.get_mut(task) {
                    entry.released = true;
                }
                // Keep only a bounded window of confirmed records: the proof is
                // for in-flight bookkeeping and diagnostics, not a permanent
                // ledger. Unconfirmed records are never pruned -- they represent
                // a lease that is still held.
                if pending.len() > MAX_REMEMBERED_STOPS {
                    let mut released: Vec<(TaskId, u64)> = pending
                        .iter()
                        .filter(|(_, entry)| entry.released)
                        .map(|(task, entry)| (task.clone(), entry.sequence))
                        .collect();
                    released.sort_by_key(|(_, sequence)| *sequence);
                    let excess = pending.len().saturating_sub(MAX_REMEMBERED_STOPS);
                    for (task, _) in released.into_iter().take(excess) {
                        pending.remove(&task);
                    }
                }
            }
            if *abnormal {
                let repository = lock_unpoisoned(&self.repository);
                let _ = crate::lifecycle::store::record_exit(
                    &repository,
                    &task.to_string(),
                    ExitReason::Maintenance,
                );
            }
            let _ = sequence;
            self.release_resident_lease(task);
        }
        confirmed.into_iter().map(|(task, _, _, _)| task).collect()
    }

    /// The two capacities as they stand *now*.
    ///
    /// Called inside an admission path, after any wait that could have parked:
    /// reading it earlier would let a save that landed during the wait be
    /// ignored, and caching it would let one beyond the next save.
    fn current_admission_limits(
        &self,
    ) -> Result<yi_agent_core::live_settings::AdmissionLimits, RuntimeCoordinatorError> {
        // Never take `resource_coordinator` here: the resident admission path
        // calls this while it already holds that lock, and `std::sync::Mutex`
        // is not reentrant.
        match &self.live_admission {
            Some(source) => source
                .snapshot()
                .map_err(|error| RuntimeCoordinatorError::LiveSettings { code: error.code }),
            None => Ok(yi_agent_core::live_settings::AdmissionLimits {
                direct_children: u16::try_from(self.max_direct_children).unwrap_or(u16::MAX),
                resident_subagents: self.static_resident_capacity,
            }),
        }
    }

    /// Re-reads the live limits and applies them, then returns.
    ///
    /// This is the explicit entry a host calls after a save. Reading the source
    /// once per refresh keeps a multi-key change consistent, and the actual
    /// admission paths read again before every grant, so a save that lands
    /// after this call is still honoured by the next admission. Callers that
    /// already hold a supervisor lock must not call this (it locks them all).
    pub async fn refresh_live_admission(&self) -> Result<(), RuntimeCoordinatorError> {
        let limits = self.current_admission_limits()?;
        lock_unpoisoned(&self.resource_coordinator)
            .set_capacity("resident:global", limits.resident_subagents);
        // Clone the handles and release the map before awaiting, so a session
        // attaching concurrently is not blocked for the whole refresh and no
        // std mutex guard is held across an await.
        let supervisors: Vec<Arc<AsyncMutex<AgentSupervisor>>> = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect();
        for supervisor in supervisors {
            supervisor
                .lock()
                .await
                .set_max_direct_children(usize::from(limits.direct_children));
        }
        Ok(())
    }

    /// Retries admission for resident children that are queued for capacity.
    ///
    /// A raised limit must reach the *original* queue: the contract is "wake the
    /// tasks already waiting, do not wait for a new user message". Every
    /// candidate here was refused at spawn time and is durable as `queued`, so
    /// this only re-runs the same admission path — it invents no client request
    /// and touches no remote-interaction timestamp.
    ///
    /// Failures are counted, not propagated: one task whose workspace cannot be
    /// provisioned must not strand the rest of the queue.
    pub async fn wake_queued_residents(&self) -> usize {
        if self.live_admission.is_none() {
            return 0;
        }
        let waiting: std::collections::HashSet<TaskId> = lock_unpoisoned(&self.resident_waiting)
            .iter()
            .cloned()
            .collect();
        if waiting.is_empty() {
            return 0;
        }
        // Clone the handles and drop the map guard before awaiting, for the same
        // reason `refresh_live_admission` does: a session attaching concurrently
        // must not wait for this whole pass.
        let supervisors: Vec<(RootSessionId, Arc<AsyncMutex<AgentSupervisor>>)> =
            lock_unpoisoned(&self.supervisors)
                .iter()
                .map(|(session, handle)| (session.clone(), Arc::clone(handle)))
                .collect();

        let mut admitted = 0;
        for (session, handle) in supervisors {
            // A queued id belongs to exactly one supervisor. Look it up under a
            // short lock, then release it before the admission path takes the
            // same lock again.
            let queued: Vec<TaskId> = {
                let supervisor = handle.lock().await;
                waiting
                    .iter()
                    .filter(|task| supervisor.task(task).is_some() && !supervisor.has_worker(task))
                    .cloned()
                    .collect()
            };
            for task in queued {
                // Skip tasks another pass already admitted while we walked the
                // map; `start_worker` would otherwise report "already owns a
                // worker" and be counted as a failure.
                let still_waiting = lock_unpoisoned(&self.resident_waiting).contains(&task);
                if !still_waiting {
                    continue;
                }
                match self.start_worker(&session, &task).await {
                    Ok(()) => admitted += 1,
                    Err(RuntimeCoordinatorError::ResidentCapacityExhausted) => {
                        // Still full: leave it queued and stop scanning this
                        // session rather than retrying the same refusal.
                        break;
                    }
                    Err(error) => {
                        tracing::warn!(
                            error = %error,
                            "could not admit a queued resident child after a capacity change"
                        );
                    }
                }
            }
        }
        admitted
    }

    fn ensure_admitting(&self) -> Result<(), RuntimeCoordinatorError> {
        if self.draining.load(Ordering::Acquire) {
            return Err(RuntimeCoordinatorError::Draining);
        }
        Ok(())
    }

    fn supervisor(
        &self,
        session: &RootSessionId,
    ) -> Result<Arc<AsyncMutex<AgentSupervisor>>, RuntimeCoordinatorError> {
        lock_unpoisoned(&self.supervisors)
            .get(session)
            .cloned()
            .ok_or_else(|| RuntimeCoordinatorError::SessionNotFound(session.clone()))
    }
}

struct ProviderTurnAdmissions {
    resources: Arc<Mutex<ResourceCoordinator>>,
    repository: Arc<Mutex<RuntimeRepository>>,
    queued: Mutex<HashMap<TaskId, QueuedProviderTurn>>,
    assigned: Mutex<HashMap<TaskId, LeaseId>>,
    notify: Arc<Notify>,
}

/// 解析一次 spawn 实际使用的关联根：显式值优先，否则继承父任务。
///
/// 逐层转发会随层级增加漏点，所以子任务默认从父任务继承——孙任务因此自动获得
/// 同一根集，无需 worker 自己再传一遍。
fn resolve_extra_roots(explicit: Option<&[String]>, parent: Option<&[String]>) -> Vec<String> {
    match explicit {
        Some(roots) => roots.to_vec(),
        None => parent.map(<[String]>::to_vec).unwrap_or_default(),
    }
}

/// What an interrupted child is told when a restart stopped it and nothing could
/// bring it back. It names the reason rather than saying "failed": the parent is
/// the reader, and "interrupted by a daemon restart" is a different decision
/// (retry the work) from "the worker crashed" (investigate).
const INTERRUPTED_CHILD_MESSAGE: &str =
    "interrupted by daemon restart and could not be automatically resumed";

fn worker_failure_terminal_json(message: &str) -> Result<String, RuntimeCoordinatorError> {
    const MAX_ERROR_BYTES: usize = 4 * 1024;
    let error = truncate_utf8(message, MAX_ERROR_BYTES);
    serde_json::to_string(&serde_json::json!({
        "reason": "worker_failed",
        "error": error,
    }))
    .map_err(RepositoryError::from)
    .map_err(RuntimeCoordinatorError::from)
}

fn truncate_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn text_completion_terminal_json(report: Option<&str>) -> Result<String, RuntimeCoordinatorError> {
    serde_json::to_string(&serde_json::json!({
        "kind": "text_completion",
        "report": report.unwrap_or(""),
    }))
    .map_err(RepositoryError::from)
    .map_err(RuntimeCoordinatorError::from)
}

/// A child that ran out of turns still yields whatever it had managed to say.
///
/// The partial transcript is stored under the same `text_completion` shape the
/// completed-report path uses, so hydration hands it back to the parent after a
/// restart instead of losing it; `reason` records why the child stopped.
fn budget_exhausted_terminal_json(report: Option<&str>) -> Result<String, RuntimeCoordinatorError> {
    serde_json::to_string(&serde_json::json!({
        "reason": "turn_budget_exhausted",
        "kind": "text_completion",
        "report": report.unwrap_or(""),
    }))
    .map_err(RepositoryError::from)
    .map_err(RuntimeCoordinatorError::from)
}

fn hydrate_completion_report(
    supervisor: &mut AgentSupervisor,
    task_id: TaskId,
    report: Option<String>,
) -> Result<(), RuntimeCoordinatorError> {
    if let Some(report) = report {
        supervisor
            .hydrate_completion_report(task_id, report)
            .map_err(RuntimeCoordinatorError::Supervisor)?;
    }
    Ok(())
}

/// Task 1 之后 `hydrated_review_task` 把 attempt.delivery 固定为 None。终态交付行
/// 重新水合时必须把交付补回 attempt，否则重启后父级再也读不到子任务的 commit
/// （`completed_child_reports` 的 delivery 会变成 None）。
fn hydrate_delivered_child(
    supervisor: &mut AgentSupervisor,
    task_id: &TaskId,
    delivery: DeliveryReport,
) -> Result<(), RuntimeCoordinatorError> {
    supervisor
        .hydrate_delivered_child(task_id, delivery)
        .map_err(RuntimeCoordinatorError::Supervisor)
}

fn sync_foreground_root_running(
    supervisor: &mut AgentSupervisor,
    root_task: &TaskId,
) -> Result<(), RuntimeCoordinatorError> {
    let task = supervisor
        .task(root_task)
        .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?;
    let state = task.state().clone();
    // A container begins a turn, not a worker. `start_task` refuses it on purpose
    // (a container must never run as a worker), so the row and the in-memory task
    // are advanced through the container-only admission instead. The persisted
    // `running` here is still a historical execution label: it says the first turn
    // opened, never that a worker is alive.
    let is_container = task.role() == TaskRole::SessionContainer;
    match state {
        TaskState::Running => Ok(()),
        TaskState::Queued if is_container => supervisor
            .admit_session_container(root_task)
            .map_err(RuntimeCoordinatorError::Supervisor),
        TaskState::Queued => supervisor
            .start_task(root_task)
            .map_err(RuntimeCoordinatorError::Supervisor),
        TaskState::Paused(_) if is_container => {
            supervisor
                .resume_task(root_task)
                .map_err(RuntimeCoordinatorError::Supervisor)?;
            supervisor
                .admit_session_container(root_task)
                .map_err(RuntimeCoordinatorError::Supervisor)
        }
        TaskState::Paused(_) => {
            supervisor
                .resume_task(root_task)
                .map_err(RuntimeCoordinatorError::Supervisor)?;
            supervisor
                .start_task(root_task)
                .map_err(RuntimeCoordinatorError::Supervisor)
        }
        other if other.is_terminal() => Err(RuntimeCoordinatorError::Supervisor(
            "terminal application root cannot be activated".into(),
        )),
        _ => Ok(()),
    }
}

fn hydrated_application_root_state(
    state: &str,
    delivery_json: &str,
    terminal_json: Option<&str>,
) -> Result<(TaskState, String, Option<String>), RuntimeCoordinatorError> {
    let payload =
        serde_json::from_str::<serde_json::Value>(delivery_json).map_err(RepositoryError::from)?;
    let objective = payload
        .get("objective")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Continue the foreground TUI root safely.")
        .to_owned();
    let state = match state {
        "queued"
        | "running"
        | "waiting_for_resource"
        | "waiting_for_permission"
        | "waiting_for_children" => TaskState::Queued,
        "paused" => TaskState::Paused(PauseReason("persisted application root pause".into())),
        "completed" => TaskState::Completed,
        "completed_no_changes" => TaskState::CompletedNoChanges,
        "blocked" => TaskState::Blocked(BlockReason("persisted application root block".into())),
        "stalled" => TaskState::Stalled(CoreWatchdogEvidence {
            last_meaningful_event_id: None,
            last_meaningful_at: Utc::now(),
            elapsed_secs: 0,
            current_wait: None,
        }),
        "timed_out" => TaskState::TimedOut(TimeoutKind::WallClock),
        "budget_exhausted" => TaskState::BudgetExhausted(BudgetKind::WallTime),
        "failed" => TaskState::Failed(TaskFailure::new("persisted application root failure")),
        "cancelled" => TaskState::Cancelled(CancelReason(
            "persisted application root cancellation".into(),
        )),
        "recovery_required" | "recovery_gated" | "recovery_attested" => {
            TaskState::RecoveryRequired(RecoveryEvidence(
                "persisted application root requires recovery".into(),
            ))
        }
        other => {
            return Err(RuntimeCoordinatorError::Supervisor(format!(
                "persisted application root has unsupported state: {other}"
            )));
        }
    };
    let completion_report = text_completion_report(terminal_json);
    Ok((state, objective, completion_report))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QueuedProviderTurn {
    resource_key: String,
    priority: AdmissionPriority,
}

impl ProviderTurnAdmissions {
    fn new(
        resources: Arc<Mutex<ResourceCoordinator>>,
        repository: Arc<Mutex<RuntimeRepository>>,
    ) -> Self {
        Self {
            resources,
            repository,
            queued: Mutex::new(HashMap::new()),
            assigned: Mutex::new(HashMap::new()),
            notify: Arc::new(Notify::new()),
        }
    }

    fn acquire_now(
        &self,
        root_id: RootSessionId,
        parent_id: TaskId,
        task_id: TaskId,
        resource_key: &str,
        priority: AdmissionPriority,
    ) -> Result<Option<ProviderTurnLeaseHandle>, RepositoryError> {
        if let Some(lease_id) = lock_unpoisoned(&self.assigned).remove(&task_id) {
            if priority == AdmissionPriority::Normal {
                return Ok(Some(ProviderTurnLeaseHandle {
                    resources: Arc::clone(&self.resources),
                    repository: Arc::clone(&self.repository),
                    lease_id,
                    notify: Arc::clone(&self.notify),
                }));
            }
            // Mailbox work became coordination-eligible after fair selection
            // but before the worker consumed its assigned normal turn. Yield
            // that assignment and re-enter through the coordination pool.
            lock_unpoisoned(&self.resources)
                .release(lease_id.clone())
                .expect("assigned provider turn lease release is idempotent");
            lock_unpoisoned(&self.repository).release_provider_turn_lease(&lease_id.to_string())?;
            self.notify.notify_waiters();
        }

        let (grant, cursor) = {
            let mut resources = lock_unpoisoned(&self.resources);
            let mut queued = lock_unpoisoned(&self.queued);
            let queued_request = QueuedProviderTurn {
                resource_key: resource_key.into(),
                priority,
            };
            if queued
                .get(&task_id)
                .is_some_and(|existing| *existing != queued_request)
            {
                // A turn can become coordination-eligible while it waits. Remove
                // its former request before queueing the replacement so one task
                // cannot receive grants from both provider pools.
                resources.cancel_task_requests(&task_id);
                queued.remove(&task_id);
            }
            if !queued.contains_key(&task_id) {
                resources.enqueue_with_priority_for_parent_at(
                    root_id,
                    parent_id,
                    task_id.clone(),
                    ResourceRequest {
                        scope: ResourceScope::ProviderKey,
                        key: resource_key.into(),
                        mode: LeaseMode::Shared,
                        units: 1,
                        deadline: None,
                    },
                    priority,
                    Utc::now(),
                );
                queued.insert(task_id.clone(), queued_request);
            }
            let Some(grant) = resources.grant_next(resource_key) else {
                return Ok(None);
            };
            let cursor = resources.admission_cursor(resource_key);
            queued.remove(&grant.task_id);
            (grant, cursor)
        };
        // Persist after dropping `self.resources` and `self.queued` so this
        // never nests `resources -> repository` (which deadlocks against any
        // path that holds `repository` while touching `resource_coordinator`).
        if let Err(error) = lock_unpoisoned(&self.repository).save_provider_turn_grant(
            &grant.lease_id.to_string(),
            &grant.task_id,
            resource_key,
            &grant.root_id,
            cursor
                .parent_id
                .as_ref()
                .expect("granted lease has parent cursor"),
            cursor.sequence,
        ) {
            // A selected request cannot run until its durable grant and
            // cursor commit. Undo the in-memory selection on write failure so
            // it never leaks capacity until the daemon restarts.
            lock_unpoisoned(&self.resources)
                .release(grant.lease_id.clone())
                .expect("provider turn grant can be rolled back");
            self.notify.notify_waiters();
            return Err(error);
        }
        let granted_task = grant.task_id.clone();
        let lease_id = grant.lease_id;
        if granted_task == task_id {
            return Ok(Some(ProviderTurnLeaseHandle {
                resources: Arc::clone(&self.resources),
                repository: Arc::clone(&self.repository),
                lease_id,
                notify: Arc::clone(&self.notify),
            }));
        }
        lock_unpoisoned(&self.assigned).insert(granted_task, lease_id);
        Ok(None)
    }

    fn cancel_task(&self, task_id: &TaskId) {
        lock_unpoisoned(&self.resources).cancel_task_requests(task_id);
        lock_unpoisoned(&self.queued).remove(task_id);
        if let Some(lease_id) = lock_unpoisoned(&self.assigned).remove(task_id) {
            lock_unpoisoned(&self.resources)
                .release(lease_id.clone())
                .expect("provider turn lease release is idempotent");
            let _ = lock_unpoisoned(&self.repository)
                .release_provider_turn_lease(&lease_id.to_string());
        }
        self.notify.notify_waiters();
    }
}

struct ProviderTurnLeaseHandle {
    resources: Arc<Mutex<ResourceCoordinator>>,
    repository: Arc<Mutex<RuntimeRepository>>,
    lease_id: LeaseId,
    notify: Arc<Notify>,
}

impl Drop for ProviderTurnLeaseHandle {
    fn drop(&mut self) {
        lock_unpoisoned(&self.resources)
            .release(self.lease_id.clone())
            .expect("provider turn lease release is idempotent");
        let _ = lock_unpoisoned(&self.repository)
            .release_provider_turn_lease(&self.lease_id.to_string());
        self.notify.notify_waiters();
    }
}

struct RuntimeProviderTurnGate {
    admissions: Arc<ProviderTurnAdmissions>,
    root_id: RootSessionId,
    parent_id: TaskId,
    task_id: TaskId,
    profile_id: String,
    supervisor: Arc<AsyncMutex<AgentSupervisor>>,
}

impl ProviderTurnGate for RuntimeProviderTurnGate {
    fn acquire(
        &self,
    ) -> futures::future::BoxFuture<
        'static,
        Result<Box<dyn yi_agent_core::ProviderTurnLease>, String>,
    > {
        let admissions = Arc::clone(&self.admissions);
        let root_id = self.root_id.clone();
        let parent_id = self.parent_id.clone();
        let task_id = self.task_id.clone();
        let profile_id = self.profile_id.clone();
        let supervisor = Arc::clone(&self.supervisor);
        Box::pin(async move {
            let mut cleanup = ProviderTurnWaitCleanup {
                admissions: Arc::clone(&admissions),
                task_id: task_id.clone(),
                active: true,
            };
            loop {
                let notified = admissions.notify.notified();
                let priority = supervisor
                    .lock()
                    .await
                    .provider_turn_admission_priority(&task_id);
                let resource_key = if priority == AdmissionPriority::Normal {
                    format!("llm:{profile_id}")
                } else {
                    format!("llm-coordination:{profile_id}")
                };
                if let Some(lease) = admissions
                    .acquire_now(
                        root_id.clone(),
                        parent_id.clone(),
                        task_id.clone(),
                        &resource_key,
                        priority,
                    )
                    .map_err(|error| error.to_string())?
                {
                    cleanup.active = false;
                    return Ok(Box::new(lease) as Box<dyn yi_agent_core::ProviderTurnLease>);
                }
                notified.await;
            }
        })
    }
}

struct ProviderTurnWaitCleanup {
    admissions: Arc<ProviderTurnAdmissions>,
    task_id: TaskId,
    active: bool,
}

impl Drop for ProviderTurnWaitCleanup {
    fn drop(&mut self) {
        if self.active {
            self.admissions.cancel_task(&self.task_id);
        }
    }
}

#[cfg(test)]
mod provider_turn_admission_tests {
    use super::*;

    #[test]
    fn worker_failure_terminal_evidence_is_bounded_without_splitting_utf8() {
        let message = format!("{}終", "x".repeat(4 * 1024));
        let terminal = worker_failure_terminal_json(&message).unwrap();
        let payload: serde_json::Value = serde_json::from_str(&terminal).unwrap();
        assert_eq!(payload["reason"], "worker_failed");
        assert_eq!(payload["error"].as_str().unwrap(), "x".repeat(4 * 1024));
    }

    fn test_repository(root: &RootSessionId, tasks: &[TaskId]) -> Arc<Mutex<RuntimeRepository>> {
        let mut repository = RuntimeRepository::open(":memory:").unwrap();
        for task in tasks {
            repository.create_task(task, root, "running").unwrap();
        }
        Arc::new(Mutex::new(repository))
    }

    #[test]
    fn queued_provider_turn_is_assigned_to_its_selected_task_after_release() {
        let mut resources = ResourceCoordinator::new();
        resources.set_capacity("llm:test", 1);
        let root = RootSessionId::new();
        let first_task = TaskId::new();
        let second_task = TaskId::new();
        let repository = test_repository(&root, &[first_task.clone(), second_task.clone()]);
        let admissions =
            ProviderTurnAdmissions::new(Arc::new(Mutex::new(resources)), Arc::clone(&repository));

        let first = admissions
            .acquire_now(
                root.clone(),
                first_task.clone(),
                first_task.clone(),
                "llm:test",
                AdmissionPriority::Normal,
            )
            .unwrap();
        assert!(first.is_some());
        assert!(
            repository
                .lock()
                .unwrap()
                .has_active_lease_prefix(&first_task, "llm:")
                .unwrap()
        );
        assert!(
            repository
                .lock()
                .unwrap()
                .admission_cursor("llm:test")
                .unwrap()
                .is_some()
        );
        assert!(
            admissions
                .acquire_now(
                    root.clone(),
                    second_task.clone(),
                    second_task.clone(),
                    "llm:test",
                    AdmissionPriority::Normal,
                )
                .unwrap()
                .is_none()
        );

        drop(first);
        assert!(
            !repository
                .lock()
                .unwrap()
                .has_active_lease_prefix(&first_task, "llm:")
                .unwrap()
        );

        assert!(
            admissions
                .acquire_now(
                    root,
                    second_task.clone(),
                    second_task,
                    "llm:test",
                    AdmissionPriority::Normal
                )
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn failed_provider_turn_persistence_returns_its_in_memory_permit() {
        let mut resources = ResourceCoordinator::new();
        resources.set_capacity("llm:test", 1);
        let root = RootSessionId::new();
        let missing_task = TaskId::new();
        let valid_task = TaskId::new();
        let repository = test_repository(&root, std::slice::from_ref(&valid_task));
        let admissions = ProviderTurnAdmissions::new(Arc::new(Mutex::new(resources)), repository);

        // The foreign-key write fails because this task was never persisted.
        assert!(
            admissions
                .acquire_now(
                    root.clone(),
                    missing_task.clone(),
                    missing_task,
                    "llm:test",
                    AdmissionPriority::Normal,
                )
                .is_err()
        );

        // A later valid task must not inherit a leaked permit from the failed
        // durable grant.
        assert!(
            admissions
                .acquire_now(
                    root,
                    valid_task.clone(),
                    valid_task,
                    "llm:test",
                    AdmissionPriority::Normal,
                )
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn waiting_provider_turn_gate_wakes_after_a_lease_releases() {
        let mut resources = ResourceCoordinator::new();
        resources.set_capacity("llm:test", 1);
        let root = RootSessionId::new();
        let supervisor = Arc::new(AsyncMutex::new(AgentSupervisor::new(root.clone())));
        let first_task = supervisor.lock().await.root_task_id().clone();
        let second_task = TaskId::new();
        let repository = test_repository(&root, &[first_task.clone(), second_task.clone()]);
        let admissions = Arc::new(ProviderTurnAdmissions::new(
            Arc::new(Mutex::new(resources)),
            repository,
        ));
        let first = admissions
            .acquire_now(
                root.clone(),
                first_task.clone(),
                first_task,
                "llm:test",
                AdmissionPriority::Normal,
            )
            .unwrap()
            .unwrap();
        let gate = RuntimeProviderTurnGate {
            admissions,
            root_id: root,
            parent_id: second_task.clone(),
            task_id: second_task,
            profile_id: "test".into(),
            supervisor,
        };

        let waiter = tokio::spawn(async move { gate.acquire().await });
        tokio::task::yield_now().await;
        drop(first);

        let lease = tokio::time::timeout(Duration::from_millis(100), waiter)
            .await
            .expect("release must wake the queued provider turn")
            .unwrap()
            .unwrap();
        drop(lease);
    }

    #[test]
    fn coordination_provider_turn_admits_after_regular_pool_is_saturated() {
        let mut resources = ResourceCoordinator::new();
        resources.configure_provider_llm_capacity("test");
        let root = RootSessionId::new();
        let tasks = (0..8).map(|_| TaskId::new()).collect::<Vec<_>>();
        let repository = test_repository(&root, &tasks);
        let admissions = ProviderTurnAdmissions::new(Arc::new(Mutex::new(resources)), repository);
        let mut regular_leases = Vec::new();

        for task in &tasks[..7] {
            regular_leases.push(
                admissions
                    .acquire_now(
                        root.clone(),
                        task.clone(),
                        task.clone(),
                        "llm:test",
                        AdmissionPriority::Normal,
                    )
                    .unwrap()
                    .expect("regular pool has seven permits"),
            );
        }

        let coordination = admissions
            .acquire_now(
                root,
                tasks[7].clone(),
                tasks[7].clone(),
                "llm-coordination:test",
                AdmissionPriority::High,
            )
            .unwrap();
        assert!(
            coordination.is_some(),
            "parent coordination uses the reserve"
        );
        drop(coordination);
        drop(regular_leases);
    }

    #[test]
    fn queued_provider_turn_migrates_to_coordination_reserve_without_duplicate_request() {
        let mut resources = ResourceCoordinator::new();
        resources.configure_provider_llm_capacity("test");
        let root = RootSessionId::new();
        let tasks = (0..9).map(|_| TaskId::new()).collect::<Vec<_>>();
        let repository = test_repository(&root, &tasks);
        let admissions =
            ProviderTurnAdmissions::new(Arc::new(Mutex::new(resources)), Arc::clone(&repository));
        let mut regular_leases = Vec::new();

        for task in &tasks[..7] {
            regular_leases.push(
                admissions
                    .acquire_now(
                        root.clone(),
                        task.clone(),
                        task.clone(),
                        "llm:test",
                        AdmissionPriority::Normal,
                    )
                    .unwrap()
                    .expect("regular pool has seven permits"),
            );
        }

        // An already eligible coordination request prevents a regular turn
        // from borrowing the reserve, so the target is deterministically
        // queued on the regular key.
        admissions
            .resources
            .lock()
            .unwrap()
            .enqueue_with_priority_for_parent_at(
                root.clone(),
                tasks[8].clone(),
                tasks[8].clone(),
                ResourceRequest {
                    scope: ResourceScope::ProviderKey,
                    key: "llm-coordination:test".into(),
                    mode: LeaseMode::Shared,
                    units: 1,
                    deadline: None,
                },
                AdmissionPriority::High,
                Utc::now(),
            );

        assert!(
            admissions
                .acquire_now(
                    root.clone(),
                    tasks[7].clone(),
                    tasks[7].clone(),
                    "llm:test",
                    AdmissionPriority::Normal,
                )
                .unwrap()
                .is_none(),
            "the eighth normal request waits for a regular permit"
        );
        admissions
            .resources
            .lock()
            .unwrap()
            .cancel_task_requests(&tasks[8]);

        let coordination = admissions
            .acquire_now(
                root,
                tasks[7].clone(),
                tasks[7].clone(),
                "llm-coordination:test",
                AdmissionPriority::High,
            )
            .unwrap();
        assert!(
            coordination.is_some(),
            "a waiting task becomes eligible for the coordination reserve"
        );
        assert_eq!(
            admissions.resources.lock().unwrap().queued_request_count(),
            0,
            "migration removes the obsolete normal queue request"
        );
        drop(coordination);
        drop(regular_leases);
    }

    /// A factory that reports a specific resident capacity, so the test can
    /// prove the value survives the trip into the coordinator.
    struct CapacityFactory {
        units: u16,
        direct_children: usize,
    }

    impl AgentWorkerFactory for CapacityFactory {
        fn is_available(&self) -> bool {
            false
        }
        fn max_resident_subagents(&self) -> u16 {
            self.units
        }
        fn max_direct_children(&self) -> usize {
            self.direct_children
        }
        fn start(
            &self,
            _request: yi_agent_core::subagent::worker::WorkerStart,
        ) -> futures::future::BoxFuture<
            'static,
            Result<WorkerHandle, yi_agent_core::subagent::worker::WorkerError>,
        > {
            Box::pin(async {
                Err(yi_agent_core::subagent::worker::WorkerError::Startup(
                    "unused".into(),
                ))
            })
        }
    }

    #[test]
    fn the_factorys_resident_capacity_reaches_the_coordinator() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(
            &database,
            Arc::new(CapacityFactory {
                units: 128,
                direct_children: 4,
            }),
        )
        .unwrap();
        assert_eq!(
            coordinator.resident_capacity(),
            Some(128),
            "the configured capacity must reach the coordinator, not just the constant"
        );
    }

    #[test]
    fn the_factorys_direct_child_limit_reaches_the_coordinator() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(
            &database,
            Arc::new(CapacityFactory {
                units: 128,
                direct_children: 3,
            }),
        )
        .unwrap();
        assert_eq!(
            coordinator.max_direct_children(),
            3,
            "the configured limit must reach the coordinator, not the default"
        );
    }

    /// The cascade write resolves each victim's attempt at commit time, so a
    /// retry that swapped the victim's active attempt after the supervisor lock
    /// was dropped cannot make the guarded update fail. Releasing the guard
    /// before the writes (the bug) captured the stale attempt id and left the
    /// victim `running` with an active lease; re-reading it here cancels the
    /// successor attempt's row instead.
    #[test]
    fn a_cascade_write_re_reads_the_victims_active_attempt_at_commit_time() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(
            &database,
            Arc::new(CapacityFactory {
                units: 8,
                direct_children: 4,
            }),
        )
        .unwrap();
        let root = RootSessionId::new();
        let victim = TaskId::new();
        let stale_attempt = AttemptId::new();
        let successor_attempt = AttemptId::new();
        {
            let mut repository = RuntimeRepository::open(&database).unwrap();
            repository
                .create_task_with_attempt(&victim, &root, &stale_attempt, 1, "running")
                .unwrap();
            // A concurrent retry replaced the victim's active attempt while the
            // supervisor guard was dropped in the buggy ordering.
            repository
                .activate_successor_attempt(
                    &victim,
                    &successor_attempt,
                    2,
                    "queued",
                    RuntimeEvent::TaskQueued,
                )
                .unwrap();
        }

        coordinator
            .persist_cascaded_tasks(vec![victim.clone()])
            .unwrap();

        let repository = RuntimeRepository::open(&database).unwrap();
        assert_eq!(
            repository.task_state(&victim).unwrap(),
            "cancelled",
            "the successor attempt's row must be ended, not left queued"
        );
        assert_eq!(
            repository.active_attempt_id(&victim).unwrap(),
            successor_attempt
        );
        assert_ne!(
            repository.active_attempt_id(&victim).unwrap(),
            stale_attempt
        );
    }

    #[test]
    fn startup_releases_provider_leases_and_restores_the_cursor() {
        struct ProfileFactory;
        impl AgentWorkerFactory for ProfileFactory {
            fn provider_profile_id(&self) -> Option<String> {
                Some("test".into())
            }
            fn start(
                &self,
                request: yi_agent_core::subagent::worker::WorkerStart,
            ) -> futures::future::BoxFuture<
                'static,
                Result<
                    yi_agent_core::subagent::worker::WorkerHandle,
                    yi_agent_core::subagent::worker::WorkerError,
                >,
            > {
                Box::pin(async move {
                    Ok(yi_agent_core::subagent::worker::WorkerHandle::new(
                        request.cancellation,
                    ))
                })
            }
        }

        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let root = RootSessionId::new();
        let task = TaskId::new();
        let mut repository = RuntimeRepository::open(&database).unwrap();
        repository.create_task(&task, &root, "queued").unwrap();
        repository
            .save_provider_turn_grant("interrupted-turn", &task, "llm:test", &root, &task, 41)
            .unwrap();
        drop(repository);

        let coordinator = RuntimeCoordinator::open(&database, Arc::new(ProfileFactory)).unwrap();
        assert_eq!(
            coordinator
                .resource_coordinator
                .lock()
                .unwrap()
                .admission_cursor("llm:test")
                .sequence,
            41
        );
        assert!(
            !RuntimeRepository::open(&database)
                .unwrap()
                .has_active_lease_prefix(&task, "llm:")
                .unwrap()
        );
    }
}

#[cfg(test)]
mod child_snapshot_contention_tests {
    use super::*;
    use std::sync::Arc;

    /// A factory is never started here; only the coordinator's bookkeeping is
    /// exercised, so an unavailable worker is the honest answer.
    struct IdleFactory;

    impl AgentWorkerFactory for IdleFactory {
        fn is_available(&self) -> bool {
            false
        }
        fn start(
            &self,
            _request: yi_agent_core::subagent::worker::WorkerStart,
        ) -> futures::future::BoxFuture<
            'static,
            Result<WorkerHandle, yi_agent_core::subagent::worker::WorkerError>,
        > {
            Box::pin(async {
                Err(yi_agent_core::subagent::worker::WorkerError::Startup(
                    "unused".into(),
                ))
            })
        }
    }

    /// Reading the snapshot while the supervisor guard is held must wait, not
    /// report `supervisor is busy`.
    ///
    /// This is the contract the bounded `wait_agent` path depends on: after a
    /// timeout it takes this snapshot to report partial completions, and it runs
    /// right after the wait released the guard. The old `try_lock` turned that
    /// ordinary hand-off into `invalid_state`, which the caller could neither
    /// explain nor retry. The test holds the guard itself, so it fails
    /// deterministically instead of only under load.
    #[tokio::test]
    async fn a_held_supervisor_guard_delays_the_snapshot_instead_of_failing_it() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(&database, Arc::new(IdleFactory)).unwrap();

        let session = RootSessionId::new();
        let supervisor = Arc::new(AsyncMutex::new(AgentSupervisor::new(session.clone())));
        let caller = supervisor.lock().await.root_task_id().clone();
        coordinator
            .supervisors
            .lock()
            .expect("runtime supervisor mutex poisoned")
            .insert(session.clone(), Arc::clone(&supervisor));

        let guard = supervisor.lock().await;
        let reader = tokio::spawn({
            let coordinator_session = session.clone();
            let coordinator_caller = caller.clone();
            async move {
                coordinator
                    .child_completion_snapshot(&coordinator_session, &coordinator_caller)
                    .await
            }
        });
        // Give the reader a chance to run into the held guard.
        tokio::task::yield_now().await;
        assert!(
            !reader.is_finished(),
            "the snapshot must wait for the guard, not return while it is held"
        );

        drop(guard);
        let snapshot = reader
            .await
            .expect("the reader task must not panic")
            .expect("a held guard must not surface as an error");
        assert!(snapshot.0.is_empty(), "the root has no children yet");
    }

    /// Regression test for the ABBA deadlock between `RuntimeCoordinator`
    /// (`repository` -> `resource_coordinator` via `release_resident_lease`)
    /// and `ProviderTurnAdmissions::acquire_now` (`resources` -> `repository`).
    ///
    /// When `reconcile_worker_events` holds `self.repository` across
    /// `self.release_resident_lease`, a worker concurrently calling
    /// `ProviderTurnAdmissions::acquire_now` holds `resource_coordinator` and
    /// waits for `repository`, permanently wedging the daemon.
    #[tokio::test]
    async fn reconcile_worker_events_does_not_deadlock_with_provider_turn_admissions() {
        struct ImmediateFailFactory;

        impl AgentWorkerFactory for ImmediateFailFactory {
            fn provider_profile_id(&self) -> Option<String> {
                Some("test-profile".into())
            }

            fn recovery_context(&self) -> yi_agent_core::subagent::worker::WorkerRecoveryContext {
                yi_agent_core::subagent::worker::WorkerRecoveryContext {
                    worktree_lease: Some("worktree:test-lease".into()),
                    checkpoint_json: "{}".into(),
                    ..Default::default()
                }
            }

            fn start(
                &self,
                request: yi_agent_core::subagent::worker::WorkerStart,
            ) -> futures::future::BoxFuture<
                'static,
                Result<WorkerHandle, yi_agent_core::subagent::worker::WorkerError>,
            > {
                Box::pin(async move {
                    let (witness, confirmation) =
                        yi_agent_core::subagent::worker::StopWitness::pair();
                    witness.mark_joined();
                    let handle =
                        WorkerHandle::new(request.cancellation).with_confirmation(confirmation);
                    handle.report_failure("boom");
                    Ok(handle)
                })
            }
        }

        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator =
            Arc::new(RuntimeCoordinator::open(&database, Arc::new(ImmediateFailFactory)).unwrap());

        let session = coordinator
            .create_session_with_objective_and_mode(
                "deadlock regression".into(),
                ChildWriteMode::ReadOnly,
                None,
            )
            .unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let worker_task = coordinator
            .spawn_child_with_objective(
                &session,
                &root,
                "failing worker".into(),
                ChildWriteMode::ReadOnly,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let provider_task = coordinator
            .spawn_child_with_objective(
                &session,
                &root,
                "provider worker".into(),
                ChildWriteMode::ReadOnly,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();

        coordinator
            .start_worker(&session, &worker_task)
            .await
            .unwrap();

        // Hold `resource_coordinator` in a background thread that then requests
        // `repository`, replicating the old `ProviderTurnAdmissions::acquire_now`
        // lock order. On the unpatched `reconcile_worker_events`, `reconcile`
        // holds `repository` and blocks on `resource_coordinator`, causing an
        // ABBA deadlock. With the fix, `reconcile` drops `repository` before
        // locking `resource_coordinator`, so the background thread acquires
        // `repository`, releases both locks, and `reconcile` completes cleanly.
        let resources = Arc::clone(&coordinator.resource_coordinator);
        let repository = Arc::clone(&coordinator.repository);
        let entered_resources = Arc::new(std::sync::Barrier::new(2));
        let proceed_to_repo = Arc::new(std::sync::Barrier::new(2));
        let b1 = Arc::clone(&entered_resources);
        let b2 = Arc::clone(&proceed_to_repo);
        let provider_thread = std::thread::spawn(move || {
            let _res_guard = lock_unpoisoned(&resources);
            b1.wait();
            b2.wait();
            let _repo_guard = lock_unpoisoned(&repository);
        });

        // Wait until the provider thread holds `resource_coordinator`.
        entered_resources.wait();
        let reconcile_coord = Arc::clone(&coordinator);
        let reconcile_handle = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(reconcile_coord.reconcile_worker_events())
        });
        // Give reconcile a moment to reach the repository / resource lock, then
        // release the provider thread to attempt locking repository.
        std::thread::sleep(std::time::Duration::from_millis(50));
        proceed_to_repo.wait();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !reconcile_handle.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "reconcile_worker_events deadlocked against ProviderTurnAdmissions lock order"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        reconcile_handle.join().unwrap().unwrap();
        provider_thread.join().unwrap();

        // Also verify ProviderTurnAdmissions::acquire_now still works.
        let admissions = coordinator.provider_turn_admissions.as_ref().unwrap();
        let lease = admissions
            .acquire_now(
                session.clone(),
                root.clone(),
                provider_task.clone(),
                "llm:test-profile",
                AdmissionPriority::Normal,
            )
            .unwrap();
        assert!(lease.is_some());
    }
}

#[cfg(test)]
mod extra_roots_resolution_tests {
    use super::*;

    #[test]
    fn child_inherits_parent_extra_roots_when_not_given_explicitly() {
        // 直接测"解析函数"而非整条 daemon 链路（后者由 app-server 的端到端测试覆盖）。
        let parent_roots = vec!["/tmp/linked".to_string()];
        let resolved = resolve_extra_roots(None, Some(&parent_roots));
        assert_eq!(resolved, parent_roots);
        // 显式给值则用显式值（未来逐 spawn 覆盖的接缝）。
        let explicit = vec!["/tmp/other".to_string()];
        assert_eq!(
            resolve_extra_roots(Some(&explicit), Some(&parent_roots)),
            explicit
        );
        // 父子都没有 → 空。
        assert!(resolve_extra_roots(None, None).is_empty());
    }
}

#[derive(Clone, Default)]
struct RecoveryContext {
    workspace_lease_id: Option<String>,
    worktree_lease: Option<String>,
    checkpoint_json: Option<String>,
    tool_state_json: String,
    recovery_gated: bool,
    recovery_attested: bool,
}

impl RecoveryContext {
    fn worker_context(&self) -> WorkerRecoveryContext {
        WorkerRecoveryContext {
            workspace_lease_id: self.workspace_lease_id.clone(),
            worktree_lease: self.worktree_lease.clone(),
            checkpoint_json: self.checkpoint_json.clone().unwrap_or_default(),
            tool_state_json: self.tool_state_json.clone(),
        }
    }
}

/// Whether `workdir` can host a coding child: it must be inside a git worktree
/// *and* that worktree must already have a commit.
///
/// The second half is not redundant. `git init` alone makes `--show-toplevel`
/// succeed while `rev-parse HEAD` still fails, so a check on the toplevel only
/// would admit the child, let it run its whole task, and then fail it at
/// delivery with an opaque `Git workspace error`. Checking HEAD here turns that
/// into an immediate, actionable refusal.
fn coding_git_precondition(workdir: &std::path::Path) -> Result<(), CodingRequiresGitReason> {
    let run = |args: &[&str]| -> bool {
        std::process::Command::new("git")
            .args(args)
            .current_dir(workdir)
            .output()
            .is_ok_and(|output| output.status.success())
    };
    if !run(&["rev-parse", "--show-toplevel"]) {
        return Err(CodingRequiresGitReason::NotARepository);
    }
    if !run(&["rev-parse", "HEAD"]) {
        return Err(CodingRequiresGitReason::NoInitialCommit);
    }
    Ok(())
}

/// Runs git and returns its stdout on success. `None` on any failure keeps the
/// caller's contract simple: a diff that cannot be produced is absent, never an
/// error that would fail an otherwise valid inspection.
fn git_capture(directory: &std::path::Path, args: &[String]) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(directory)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// Diff bytes are unbounded in principle. A reviewer needs the shape of the
/// change, not an entire vendored dependency: cap it and say so.
fn truncate_diff(diff: String) -> String {
    const MAX_DIFF_BYTES: usize = 64 * 1024;
    if diff.len() <= MAX_DIFF_BYTES {
        return diff;
    }
    let mut boundary = MAX_DIFF_BYTES;
    while boundary > 0 && !diff.is_char_boundary(boundary) {
        boundary -= 1;
    }
    let mut truncated = diff[..boundary].to_owned();
    truncated.push_str("\n... diff truncated\n");
    truncated
}

/// Whether a root authorization names this workspace.
///
/// Whether two spellings name one project directory.
///
/// Canonicalised when both paths resolve, because the shell records the project as
/// it sees it while the sidecar derives the same directory from its own invocation:
/// `/p`, `/p/` and a symlinked alias are one root. Falls back to a textual
/// comparison when a path does not resolve, rather than claiming a mismatch it
/// cannot prove.
///
/// This compares *directories*, never root ids. `same_root` used to be called with a
/// root id as its first argument, which silently made the check's answer depend on
/// whether the id happened to look like a path.
fn same_path(reserved: &std::path::Path, requested: &std::path::Path) -> bool {
    match (
        std::fs::canonicalize(reserved),
        std::fs::canonicalize(requested),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => reserved == requested,
    }
}
