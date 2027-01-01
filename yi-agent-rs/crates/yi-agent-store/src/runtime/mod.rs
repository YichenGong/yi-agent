//! Process-local ownership of subagent supervisors and application workers.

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
use yi_agent_core::SubagentTimeoutPolicy;
use yi_agent_core::subagent::SubagentRole;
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
    MessageId, PauseReason, PermissionRequestId, RecoveryEvidence, RootSessionId, TaskFailure,
    TaskId, TaskRole, TaskState, TimeoutKind, WatchdogEvidence as CoreWatchdogEvidence,
    WorkspaceLeaseId,
};
use yi_agent_core::subagent::trace::TraceFact;
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, StopConfirmation, WorkerError, WorkerHandle, WorkerRecoveryContext,
    WorkerRecoveryPreflight, WorkerRecoveryPreflightResult, WorkerStart, WorkerWatchdogEvent,
    WorkerWorkspace, WorkerWorkspaceService,
};

use crate::repository::{
    RepositoryError, RuntimeEvent, RuntimeRepository, ScheduleOccurrenceResult, WatchdogEvidence,
    WatchdogTerminal,
};
use crate::schedule::{
    MissedRunPolicy, WatchdogOutcome, WatchdogTokenDelta, evaluate_watchdog, evaluate_wind_down,
};
use crate::terminal::text_completion_report;

mod control;
mod fork;
mod maintenance;
mod session;
mod shutdown;
mod spawn;
#[cfg(test)]
mod tests;
mod worker;

use worker::WorkerStartOutcome;

/// How many confirmed stop records a coordinator keeps before pruning the
/// oldest. Bounded so a daemon opening thousands of sessions does not grow.
const MAX_REMEMBERED_STOPS: usize = 1024;

/// How long a reconcile pass waits for join observers to publish their proofs
/// before returning with the lease still held.
const STOP_CONFIRMATION_GRACE: Duration = Duration::from_millis(250);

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
    #[error(
        "coding workdir is already in use by active task {occupying_task} at {workdir} — \
         create a separate git worktree (`git worktree add <path> -b <branch>`) for each \
         concurrent coding child, or wait for {occupying_task} to finish before reusing this directory",
        workdir = workdir.display()
    )]
    CodingWorkdirInUse {
        workdir: PathBuf,
        occupying_task: TaskId,
    },
    #[error(
        "coding workdir '{workdir}' has uncommitted changes:\n{dirty_summary}\n\
         Commit, stash, or clean the worktree (or create a fresh git worktree) \
         before spawning a coding child.",
        workdir = workdir.display()
    )]
    CodingWorkdirDirty {
        workdir: PathBuf,
        dirty_summary: String,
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
    workspace_service: Option<Arc<dyn WorkerWorkspaceService>>,
    application_root_workspace_services:
        Mutex<HashMap<RootSessionId, Arc<dyn WorkerWorkspaceService>>>,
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
    /// Serializes the coding-workdir conflict check through the supervisor spawn
    /// and the durable row insert. Without it two simultaneous coding spawns
    /// targeting one directory can both pass the check before either registers
    /// as an occupant.
    coding_workdir_admission: AsyncMutex<()>,
    /// In-flight fork payloads, keyed by their opaque upload token. Nothing
    /// durable owns them: an abandoned upload simply vanishes with the process.
    fork_uploads: Mutex<HashMap<String, ForkUpload>>,
    fork_max_bytes: u64,
    /// Direct-child limit inherited by every supervisor this coordinator creates.
    max_direct_children: usize,
    /// Subagent wall-clock / wind-down policy, read off the factory at `open`
    /// and resolved per attempt at spawn time.
    subagent_timeout_policy: SubagentTimeoutPolicy,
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
    /// Whether a resident slot may have been released since the last wake pass.
    ///
    /// `release_resident_lease` runs on lock-holding and recursive paths (it is
    /// called from `start_worker`'s own error handling), so it can only raise
    /// this flag. `maybe_wake_queued_residents` drains it at a safe async
    /// checkpoint, outside every state lock.
    resident_wake_needed: AtomicBool,
    /// Stop proofs taken off worker handles, kept after the supervisor drops the
    /// handle on a terminal transition.
    ///
    /// The handle itself disappears exactly when the task goes terminal, which is
    /// the moment a caller would ask whether the execution really stopped, so the
    /// read side has to outlive it. Entries are removed when the stop is
    /// confirmed and recorded.
    pending_stops: Mutex<HashMap<TaskId, PendingStop>>,
    /// Monotonic ordinal for pending-stop entries, so old confirmed records can
    /// be pruned instead of accumulating for the daemon's whole life.
    stop_sequence: AtomicU64,
}

/// A task whose terminal state is durable but whose execution is not yet proven
/// gone, together with everything needed to record the stop when it is.
struct PendingStop {
    attempt: String,
    confirmation: StopConfirmation,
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

    fn subagent_timeout_policy(&self) -> SubagentTimeoutPolicy {
        self.inner.subagent_timeout_policy()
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

/// Stamps a task's persisted subagent role onto every `WorkerStart` the inner
/// factory is asked to build.
///
/// The role lives on the task row, but `AgentSupervisor` assembles the final
/// `WorkerStart` itself, so the store cannot set it at the call site. Wrapping
/// the factory covers both first start and recovery, which share this path, and
/// keeps every other factory capability delegated byte-for-byte.
///
/// Every trait method below is delegated by hand. Most of them have default
/// bodies on `AgentWorkerFactory`, so a method added to the trait later would
/// compile against this wrapper without delegating and silently answer with the
/// trait default. Reviewers must add a delegation for any new trait method.
struct RoleAssignedFactory<'a> {
    inner: &'a dyn AgentWorkerFactory,
    role: Option<SubagentRole>,
}

impl AgentWorkerFactory for RoleAssignedFactory<'_> {
    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn provider_profile_id(&self) -> Option<String> {
        self.inner.provider_profile_id()
    }

    fn max_resident_subagents(&self) -> u16 {
        self.inner.max_resident_subagents()
    }

    fn max_direct_children(&self) -> usize {
        self.inner.max_direct_children()
    }

    fn subagent_timeout_policy(&self) -> SubagentTimeoutPolicy {
        self.inner.subagent_timeout_policy()
    }

    fn live_admission_limits(&self) -> Option<Arc<dyn yi_agent_core::AdmissionLimitsSource>> {
        self.inner.live_admission_limits()
    }

    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceService>> {
        self.inner.default_workspace_service()
    }

    fn workspace_service_for_project(
        &self,
        workspace: &std::path::Path,
    ) -> Option<Arc<dyn WorkerWorkspaceService>> {
        self.inner.workspace_service_for_project(workspace)
    }

    fn project_workspace_matches(
        &self,
        workspace: &std::path::Path,
        recorded: &WorkerWorkspace,
    ) -> bool {
        self.inner.project_workspace_matches(workspace, recorded)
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
        self.inner.start(request.with_subagent_role(self.role))
    }

    fn start_with_provider_turn_gate(
        &self,
        request: WorkerStart,
        gate: Option<Arc<dyn ProviderTurnGate>>,
    ) -> futures::future::BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        self.inner
            .start_with_provider_turn_gate(request.with_subagent_role(self.role), gate)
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
        // Every terminal path already funnels through here, so this is the one
        // place that guarantees a dead task stops holding an `llm:*` slot.
        // Without it, a subagent that is watchdog-killed / cancelled / cascaded
        // while holding or awaiting a provider turn leaks that permit for the
        // life of the daemon -- every later subagent in every session then
        // waits on a permanently shrunken pool.
        if let Some(admissions) = self.provider_turn_admissions.as_ref() {
            admissions.cancel_task(task);
        }
        // A freed resident slot is the only thing a queued resident waits for, so
        // every release raises the wake-up flag. This function is called from
        // lock-holding and recursive paths (including `start_worker`'s own error
        // handling and the parent-terminal cascade), so it must never start a
        // worker itself: `maybe_wake_queued_residents` drains the flag at a safe
        // async checkpoint, outside every state lock.
        self.resident_wake_needed.store(true, Ordering::Release);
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

    /// Tasks that currently hold a resident slot, in a deterministic order.
    ///
    /// A lease holder must own a worker: `resident_leases`/`resident_tasks` are
    /// the in-process admission record, and a task listed here with no worker
    /// keeps the slot out of every later grant while nothing will ever release
    /// it. Durable state cannot show that leak -- the `resource_leases` row is
    /// written only when the attempt actually starts -- so the runtime's tests
    /// assert the invariant through this accessor.
    pub fn resident_lease_tasks(&self) -> Vec<TaskId> {
        let mut tasks: Vec<TaskId> = lock_unpoisoned(&self.resident_leases)
            .keys()
            .cloned()
            .collect();
        for task in lock_unpoisoned(&self.resident_tasks).iter() {
            if !tasks.contains(task) {
                tasks.push(task.clone());
            }
        }
        tasks.sort_by_key(|task| task.as_uuid());
        tasks
    }

    /// Hydrates the coordinator from a database and a worker factory.
    ///
    /// Recovered children whose root did not come back are tolerated only when the
    /// parent is a **session container**: a container is a conversation, not an
    /// attempt, so the sweep in `watchdog.rs` never recovers it, and its historic
    /// execution can still be parked. That shape is expected after a restart, so the
    /// child is left parked for whoever rebinds the container. For any other role a
    /// recovered child with no recovered parent is a corrupt database and must fail
    /// loudly.
    pub fn open(
        database_path: impl AsRef<Path>,
        factory: Arc<dyn AgentWorkerFactory>,
    ) -> Result<Self, RuntimeCoordinatorError> {
        let mut repository = RuntimeRepository::open(database_path)?;
        // Provider-turn leases are process-local. A restarted daemon must not
        // count an abandoned request against the new process's capacity.
        repository.release_provider_turn_leases()?;
        let resident_cursor = repository.admission_cursor("resident:global")?;
        let mut resource_coordinator =
            ResourceCoordinator::with_resident_capacity(factory.max_resident_subagents());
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
        // Resolved once per coordinator: the policy is a static per-process
        // configuration, and every spawned attempt derives its own limits from it.
        let subagent_timeout_policy = factory.subagent_timeout_policy();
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
                    if parent_is_container {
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
                    .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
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
            coding_workdir_admission: AsyncMutex::new(()),
            fork_uploads: Mutex::new(HashMap::new()),
            fork_max_bytes,
            max_direct_children,
            subagent_timeout_policy,
            live_admission,
            static_resident_capacity: resident_capacity,
            draining: AtomicBool::new(false),
            resident_wake_needed: AtomicBool::new(false),
            pending_stops: Mutex::new(HashMap::new()),
            stop_sequence: AtomicU64::new(0),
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

    /// Overrides the subagent timeout policy for this coordinator. Every attempt
    /// created afterwards resolves its watchdog limits from it; attempts already
    /// spawned keep the limits they were persisted with.
    pub fn with_subagent_timeout_policy(mut self, policy: SubagentTimeoutPolicy) -> Self {
        self.subagent_timeout_policy = policy;
        self
    }

    /// The subagent timeout policy this coordinator resolves attempt limits from.
    pub fn subagent_timeout_policy(&self) -> &SubagentTimeoutPolicy {
        &self.subagent_timeout_policy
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
    /// A released slot must reach the *original* queue: the contract is "wake the
    /// tasks already waiting, do not wait for a new user message". Every
    /// candidate here was refused at spawn time and is durable as `queued`, so
    /// this only re-runs the same admission path — it invents no client request
    /// and touches no remote-interaction timestamp.
    ///
    /// Candidates are tried in global FIFO order by `(created_at, task_id)`. The
    /// ordering has to be explicit: `resident_waiting` is a set and the
    /// supervisors are a hash map, so walking them would hand the freed slot to
    /// whichever task the hash order surfaced first, while the actual grant is
    /// global (`resident:global`) and goes to the first candidate that asks. A
    /// task that has been waiting since before its sibling must therefore be the
    /// one that gets the first chance at the slot.
    ///
    /// Failures are counted, not propagated: one task whose workspace cannot be
    /// provisioned must not strand the rest of the queue.
    ///
    /// A candidate asking for the slot is not necessarily the one that gets it:
    /// the scheduler grants by root/parent fairness and retains the permit for
    /// the child it selects. That child has left `resident_waiting` and holds a
    /// live lease, so the pass starts it here -- a lease held by a task that
    /// stays `queued` (exempt from the idle and wall clocks) would be a resident
    /// slot nothing can ever free again.
    pub async fn wake_queued_residents(&self) -> usize {
        if self.draining.load(Ordering::Acquire) {
            return 0;
        }
        let waiting: HashSet<TaskId> = lock_unpoisoned(&self.resident_waiting)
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

        // A queued id belongs to exactly one supervisor, so each candidate is
        // collected with the session that owns it while that supervisor is
        // locked, and the lock is released before the admission path takes it
        // again. `has_worker` keeps a task another pass already started out of
        // the list: `start_worker` would report "already owns a worker" and be
        // counted as a failure.
        let mut candidates: Vec<(DateTime<Utc>, TaskId, RootSessionId)> = Vec::new();
        for (session, handle) in supervisors {
            let supervisor = handle.lock().await;
            for task in &waiting {
                if supervisor.has_worker(task) {
                    continue;
                }
                if let Some(queued) = supervisor.task(task) {
                    candidates.push((queued.created_at, task.clone(), session.clone()));
                }
            }
        }
        // Global FIFO. The task id breaks a same-instant tie so the order is
        // deterministic rather than iteration-dependent.
        candidates.sort_by(|(left_at, left_task, _), (right_at, right_task, _)| {
            left_at
                .cmp(right_at)
                .then_with(|| left_task.as_uuid().cmp(&right_task.as_uuid()))
        });

        let mut admitted = 0;
        for (_, task, session) in candidates {
            // A candidate another pass admitted while we walked the map is no
            // longer waiting; skip it rather than reporting its refusal.
            let still_waiting = lock_unpoisoned(&self.resident_waiting).contains(&task);
            if !still_waiting {
                continue;
            }
            match self.admit_worker(&session, &task).await {
                Ok(WorkerStartOutcome::Started) => admitted += 1,
                Ok(WorkerStartOutcome::GrantedElsewhere(grantee)) => {
                    // The scheduler selected another waiting child and kept the
                    // permit for it. Start that child now: the grant is already
                    // recorded, so the same admission call finds the lease held
                    // and goes straight to the transition.
                    admitted += self.start_granted_resident(&grantee).await;
                    // Keep walking the queue instead of breaking: a pass can run
                    // with more than one slot free, and the grantee may have been
                    // a later candidate that is now skipped as no longer waiting.
                }
                Err(RuntimeCoordinatorError::ResidentCapacityExhausted) => {
                    // Still full, and no permit was retained: leave the rest
                    // queued. One refusal for capacity speaks for every
                    // candidate, so stop instead of retrying the same refusal
                    // down the queue.
                    break;
                }
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "could not admit a queued resident child"
                    );
                }
            }
        }
        admitted
    }

    /// Starts the resident child the scheduler has just granted a permit to.
    ///
    /// The grant lives only in `resident_leases`/`resident_tasks`; nothing else
    /// will ever start this task, so the owning session is resolved here and the
    /// same admission path runs for it. `admit_worker`'s `resident_leases` check
    /// makes that call grant-free, so this cannot recurse, and its `has_worker`
    /// check refuses a task that already has a worker.
    async fn start_granted_resident(&self, grantee: &TaskId) -> usize {
        let Some(session) = self.session_of_task(grantee).await else {
            tracing::warn!(
                task = %grantee,
                "the resident child the scheduler selected has no supervisor to start"
            );
            return 0;
        };
        match self.admit_worker(&session, grantee).await {
            Ok(WorkerStartOutcome::Started) => 1,
            // Unreachable in practice: the grantee already holds its lease, so
            // admission skips the grant block entirely. Reported rather than
            // counted, so a pass can never claim a worker it did not start.
            Ok(WorkerStartOutcome::GrantedElsewhere(_)) => {
                tracing::warn!(
                    task = %grantee,
                    "the granted resident child was not started; another child was granted instead"
                );
                0
            }
            Err(error) => {
                tracing::warn!(
                    task = %grantee,
                    error = %error,
                    "could not admit the resident child the scheduler selected"
                );
                0
            }
        }
    }

    /// The session whose supervisor owns `task`, if this runtime has one.
    ///
    /// Each supervisor is locked on its own and released before the next, so a
    /// concurrent start in another session is never blocked by this lookup.
    async fn session_of_task(&self, task: &TaskId) -> Option<RootSessionId> {
        let supervisors: Vec<(RootSessionId, Arc<AsyncMutex<AgentSupervisor>>)> =
            lock_unpoisoned(&self.supervisors)
                .iter()
                .map(|(session, handle)| (session.clone(), Arc::clone(handle)))
                .collect();
        for (session, handle) in supervisors {
            let owns = handle.lock().await.task(task).is_some();
            if owns {
                return Some(session);
            }
        }
        None
    }

    /// Drains the resident wake-up flag and admits whatever the queue now allows.
    ///
    /// `release_resident_lease` can only raise the flag — it is reached from
    /// lock-holding and recursive paths — so every caller that is at a safe async
    /// point calls this instead of `wake_queued_residents` directly: an unset flag
    /// means nobody has freed a slot since the last pass, and the pass is skipped
    /// entirely.
    ///
    /// Draining suppresses the wake-up, so the queue stays parked for the process
    /// that restarts it. The plan named a second `shutting_down` flag for this;
    /// `draining` is that same barrier — set by `begin_draining` before any worker
    /// is cancelled or asked to checkpoint, and never reopened for this process —
    /// and a duplicate flag would be one guard in two places that can disagree.
    pub async fn maybe_wake_queued_residents(&self) -> usize {
        if self.draining.load(Ordering::Acquire) {
            return 0;
        }
        if !self.resident_wake_needed.swap(false, Ordering::AcqRel) {
            return 0;
        }
        self.wake_queued_residents().await
    }
}

struct ProviderTurnAdmissions {
    resources: Arc<Mutex<ResourceCoordinator>>,
    repository: Arc<Mutex<RuntimeRepository>>,
    queued: Mutex<HashMap<TaskId, QueuedProviderTurn>>,
    /// Grants selected by `grant_next` whose durable row is not yet committed.
    ///
    /// The window exists because the repository write must happen without
    /// holding `resources`/`queued` (see the lock-order note in `acquire_now`).
    /// During it a grant is in neither `queued` nor `assigned`, so without this
    /// map a concurrent cancellation cannot see it and the permit leaks.
    in_flight: Mutex<HashMap<TaskId, InFlightGrant>>,
    assigned: Mutex<HashMap<TaskId, LeaseId>>,
    notify: Arc<Notify>,
}

/// One grant between selection and its durable commit.
#[derive(Debug, Clone)]
struct InFlightGrant {
    lease_id: LeaseId,
    /// Set by `cancel_task` when the task died mid-window. The owner of the
    /// grant rolls it back once the write returns instead of publishing it.
    cancelled: bool,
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
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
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
        .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))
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
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string())),
        TaskState::Queued => supervisor
            .start_task(root_task)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string())),
        TaskState::Paused(_) if is_container => {
            supervisor
                .resume_task(root_task)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            supervisor
                .admit_session_container(root_task)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))
        }
        TaskState::Paused(_) => {
            supervisor
                .resume_task(root_task)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            supervisor
                .start_task(root_task)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))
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
            in_flight: Mutex::new(HashMap::new()),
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
        self.acquire_now_inner(root_id, parent_id, task_id, resource_key, priority, |_| {})
    }

    /// `acquire_now` with a seam before the durable grant is written.
    ///
    /// The hook exists so a test can interleave a cancellation (or a competing
    /// waiter) into the window where the in-memory permit is already granted but
    /// its durable lease row is not yet committed — the exact window a real
    /// multithreaded daemon races in. Production callers pass a no-op, which
    /// monomorphizes away.
    fn acquire_now_inner(
        &self,
        root_id: RootSessionId,
        parent_id: TaskId,
        task_id: TaskId,
        resource_key: &str,
        priority: AdmissionPriority,
        before_persist: impl FnOnce(&TaskId),
    ) -> Result<Option<ProviderTurnLeaseHandle>, RepositoryError> {
        // Bound first so the `assigned` guard is gone before the branches below
        // take `resources` or `repository`: `assigned` is always locked alone.
        let assigned_lease = lock_unpoisoned(&self.assigned).remove(&task_id);
        if let Some(lease_id) = assigned_lease {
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
            // Lock order: `resources -> queued -> in_flight`. Never `repository`.
            let mut resources = lock_unpoisoned(&self.resources);
            let mut queued = lock_unpoisoned(&self.queued);
            let mut in_flight = lock_unpoisoned(&self.in_flight);
            if in_flight
                .get(&task_id)
                .is_some_and(|entry| !entry.cancelled)
            {
                // Another caller is already persisting this task's grant. A
                // second request would enqueue a duplicate and let one task
                // draw from the provider pool twice.
                return Ok(None);
            }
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
            // Record the selection before the locks are released: from here
            // until the durable row commits, `in_flight` is the only trace of
            // this grant, and it is what lets `cancel_task` reach it.
            in_flight.insert(
                grant.task_id.clone(),
                InFlightGrant {
                    lease_id: grant.lease_id.clone(),
                    cancelled: false,
                },
            );
            (grant, cursor)
        };
        // A granted request is no longer in `self.queued` but is not yet in
        // `self.assigned`; `self.in_flight` above is the only record of it
        // during this window, which is what lets `cancel_task` see and cancel a
        // grant whose persistence has not landed yet.
        before_persist(&grant.task_id);
        // Persist after dropping `self.resources` and `self.queued` so this
        // never nests `resources -> repository` (which deadlocks against any
        // path that holds `repository` while touching `resource_coordinator`).
        // The result is bound first so the `repository` guard is released at the
        // semicolon: the rollback below takes `in_flight` and `resources`, and
        // `repository` must not still be held while it does.
        let saved = lock_unpoisoned(&self.repository).save_provider_turn_grant(
            &grant.lease_id.to_string(),
            &grant.task_id,
            resource_key,
            &grant.root_id,
            cursor
                .parent_id
                .as_ref()
                .expect("granted lease has parent cursor"),
            cursor.sequence,
        );
        if let Err(error) = saved {
            // A selected request cannot run until its durable grant and
            // cursor commit. Undo the in-memory selection on write failure so
            // it never leaks capacity until the daemon restarts.
            let mut in_flight = lock_unpoisoned(&self.in_flight);
            if in_flight
                .get(&grant.task_id)
                .is_some_and(|entry| entry.lease_id == grant.lease_id)
            {
                in_flight.remove(&grant.task_id);
            }
            drop(in_flight);
            lock_unpoisoned(&self.resources)
                .release(grant.lease_id.clone())
                .expect("provider turn grant can be rolled back");
            self.notify.notify_waiters();
            return Err(error);
        }
        let granted_task = grant.task_id.clone();
        let lease_id = grant.lease_id;
        // Close the window: take the entry out and learn whether the task was
        // cancelled while the write was in flight.
        let was_cancelled = {
            let mut in_flight = lock_unpoisoned(&self.in_flight);
            match in_flight.get(&granted_task) {
                Some(entry) if entry.lease_id == lease_id => {
                    let cancelled = entry.cancelled;
                    in_flight.remove(&granted_task);
                    cancelled
                }
                // Replaced or already reclaimed by another path: treat the
                // grant as abandoned rather than publishing it.
                _ => true,
            }
        };
        if was_cancelled {
            // The task died during the write. Its lease exists durably now, so
            // roll back both halves and never hand it out: a cancelled task
            // must not consume provider capacity.
            lock_unpoisoned(&self.resources)
                .release(lease_id.clone())
                .expect("provider turn lease release is idempotent");
            let _ = lock_unpoisoned(&self.repository)
                .release_provider_turn_lease(&lease_id.to_string());
            self.notify.notify_waiters();
            return Ok(None);
        }
        if granted_task == task_id {
            return Ok(Some(ProviderTurnLeaseHandle {
                resources: Arc::clone(&self.resources),
                repository: Arc::clone(&self.repository),
                lease_id,
                notify: Arc::clone(&self.notify),
            }));
        }
        lock_unpoisoned(&self.assigned).insert(granted_task, lease_id);
        // Another task's lease was selected on this caller's behalf. The task
        // that asked for it is asleep on `notified`; without this broadcast it
        // would keep sleeping while holding the permit (lost wakeup).
        self.notify.notify_waiters();
        Ok(None)
    }

    fn cancel_task(&self, task_id: &TaskId) {
        lock_unpoisoned(&self.resources).cancel_task_requests(task_id);
        lock_unpoisoned(&self.queued).remove(task_id);
        // A grant that is still being persisted has no `assigned` entry yet, so
        // marking it here is the only way its owner learns to roll it back. The
        // guard is dropped at the closing `}`, which is safe because no other
        // lock is taken inside the block.
        if let Some(entry) = lock_unpoisoned(&self.in_flight).get_mut(task_id) {
            entry.cancelled = true;
        }
        // Bound first so the `assigned` guard is gone before `resources` and
        // `repository` are locked: `assigned` is always locked alone.
        let assigned_lease = lock_unpoisoned(&self.assigned).remove(task_id);
        if let Some(lease_id) = assigned_lease {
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
        let mut cmd = std::process::Command::new("git");
        yi_agent_paths::process_util::configure_git_command(&mut cmd);
        cmd.args(args)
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

/// The dirty summary lists at most this many paths before it collapses the rest
/// into an overflow marker: the parent needs to recognise the dirt, not read a
/// 400-file listing back through a tool response.
const DIRTY_SUMMARY_MAX_LINES: usize = 5;

/// The `git status --porcelain` summary of a coding workdir, or `None` when it
/// is clean (or git cannot be asked at all).
///
/// A coding child must start from a clean worktree: dirt it did not create is
/// indistinguishable from its own at delivery time, so the spawn would burn a
/// whole run and then fail with `child worktree is dirty`. Rejecting the
/// directory here turns minutes of wasted work into an immediate refusal.
///
/// The probe is the same `git status --porcelain` the delivery inspection runs,
/// so the precheck can never be stricter or laxer than the check it front-runs.
pub(crate) fn coding_workdir_dirty_summary(workdir: &std::path::Path) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    yi_agent_paths::process_util::configure_git_command(&mut cmd);
    let output = cmd
        .args(["status", "--porcelain"])
        .current_dir(workdir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    let lines: Vec<&str> = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let mut summary = lines
        .iter()
        .take(DIRTY_SUMMARY_MAX_LINES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > DIRTY_SUMMARY_MAX_LINES {
        summary.push_str(&format!(
            "\n(+{} more)",
            lines.len() - DIRTY_SUMMARY_MAX_LINES
        ));
    }
    Some(summary)
}

/// Runs git and returns its stdout on success. `None` on any failure keeps the
/// caller's contract simple: a diff that cannot be produced is absent, never an
/// error that would fail an otherwise valid inspection.
fn git_capture(directory: &std::path::Path, args: &[String]) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    yi_agent_paths::process_util::configure_git_command(&mut cmd);
    let output = cmd.args(args).current_dir(directory).output().ok()?;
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
