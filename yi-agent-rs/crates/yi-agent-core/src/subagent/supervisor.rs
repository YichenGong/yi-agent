use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use thiserror::Error;
use tokio::sync::watch;
use uuid::Uuid;

use super::mailbox::{Mailbox, MailboxMessageDraft, MessageKind, MessagePriority, UserInstruction};
use super::scheduler::AdmissionPriority;
use super::task::{
    AgentTask, AttemptId, BlockReason, BudgetKind, CancelReason, ChildWriteMode, DeliveryReport,
    InheritedSandbox, PauseReason, PermissionDecision, PermissionRequestId, RecoveryEvidence,
    RootSessionId, TaskEvent, TaskFailure, TaskId, TaskRole, TaskState, TimeoutKind,
    TransitionResult, WatchdogEvidence, WorkspaceLeaseId,
};
use super::trace::TraceFact;
use super::worker::{
    AgentWorkerFactory, SpawnRequest, StopConfirmation, WorkerEvent, WorkerHandle, WorkerMessage,
    WorkerStart, WorkerWatchdogEvent,
};
use crate::agent::ProviderTurnGate;
use crate::message::Message;

pub const MAX_DIRECT_CHILDREN: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorEvent {
    TaskSpawned { parent_id: TaskId, task_id: TaskId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SpawnError {
    #[error("parent task does not exist")]
    ParentNotFound,
    #[error("leaf tasks cannot spawn descendants")]
    MaximumDepthReached,
    #[error("an agent may have at most {limit} direct children")]
    DirectChildLimitReached { limit: usize },
    #[error("a settled parent task (state: {state}) cannot spawn descendants")]
    ParentSettled { state: &'static str },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum MessageDeliveryError {
    #[error("sender task does not exist")]
    SenderNotFound,
    #[error("terminal tasks cannot send mailbox messages")]
    SenderTerminal,
    #[error("recipient task does not exist")]
    RecipientNotFound,
    #[error("messages may only be sent to a direct parent or child")]
    RecipientNotAdjacent,
    #[error("terminal tasks do not accept mailbox messages")]
    RecipientTerminal,
}

/// Why a supervisor mutation was refused.
///
/// Every variant keeps the semantics of the `String` it replaced, so existing
/// log greps still find the same situations; only the *type* is new, which is
/// what lets callers branch on cause instead of parsing prose.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SupervisorError {
    /// No record exists for this id. Replaces every `"task does not exist"`.
    #[error("unknown task {0}")]
    TaskNotFound(TaskId),
    /// The session container was explicitly closed and no longer admits work.
    #[error("session container {0} is closed")]
    SessionClosed(TaskId),
    /// The task exists but its current state forbids the operation.
    #[error("{detail}")]
    InvalidState {
        task_id: Option<TaskId>,
        detail: String,
    },
    /// The arguments, not the task state, are unusable.
    #[error("{0}")]
    Validation(String),
    /// A worker-level precondition failed (missing worker, terminal worker).
    #[error("{0}")]
    Worker(String),
}

/// Why `start_worker` could not install a worker.
///
/// `Factory` carries every id whose state changed. That is usually just the
/// task itself, but a non-terminal task may still own live descendants when a
/// later start attempt fails (for example a paused parent that was resumed, so
/// its children were never cascaded). The supervisor cancels those descendants
/// in memory, and `reconcile_worker_events` skips any task already terminal, so
/// no event will ever report them again. A caller with a repository (the
/// runtime coordinator) must therefore persist each cascaded id and release its
/// lease; discarding the list strands them in `running` while holding active
/// leases.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WorkerStartError {
    #[error("{message}")]
    Factory {
        message: String,
        affected: Vec<TaskId>,
    },
    #[error("{0}")]
    Catalogue(String),
}

impl From<String> for WorkerStartError {
    fn from(message: String) -> Self {
        Self::Catalogue(message)
    }
}

#[derive(Clone, Copy)]
pub enum WaitMode {
    Any,
    All,
}

pub enum WaitOutcome {
    /// The caller has mailbox work at high priority or above, such as a
    /// permission request. Any child that has already finished still carries
    /// its report, so a caller that only checks `reports` never loses a
    /// delivery just because something else also needs attention.
    NeedsAttention { reports: Vec<CompletedChildReport> },
    Completed {
        children: Vec<TaskId>,
        reports: Vec<CompletedChildReport>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedChildReport {
    pub task_id: TaskId,
    pub state: String,
    pub report: Option<String>,
    /// The child's delivered commit, when the child produced a delivery.
    pub delivery: Option<String>,
}

/// Everything the supervisor knows about one task.
///
/// Replaces the thirteen parallel `HashMap<TaskId, _>` tables that used to sit
/// on [`AgentSupervisor`]. A task's record is created with the task itself, so
/// no attribute table can drift out of step with the task map: a task that
/// exists always has a complete record.
struct TaskRecord {
    task: AgentTask,
    objective: String,
    workspace_mode: Option<ChildWriteMode>,
    inherited_sandbox: Option<InheritedSandbox>,
    /// The linked roots a task's worker runs with, primary root excluded. Same
    /// shape as `inherited_sandbox`: a child that names none of its own
    /// inherits its parent's set, so a grandchild gets the same roots without
    /// anyone re-forwarding them per spawn. `None` means "never set".
    extra_roots: Option<Vec<PathBuf>>,
    /// The caller's conversation a forked child should start from. Written
    /// after a spawn resolves its fork token and read when the worker starts.
    fork_messages: Option<Vec<Message>>,
    /// `None` means the workdir was never written; `Some(None)` means it was
    /// explicitly cleared. Equivalent to the old `HashMap<TaskId, Option<_>>`.
    workdir: Option<Option<PathBuf>>,
    model: Option<String>,
    children: Vec<TaskId>,
    mailbox: Mailbox,
    worker: Option<WorkerHandle>,
    completion_report: Option<String>,
    worker_message_capability: Option<String>,
}

impl TaskRecord {
    fn new(task: AgentTask, objective: String) -> Self {
        Self {
            task,
            objective,
            workspace_mode: None,
            inherited_sandbox: None,
            extra_roots: None,
            fork_messages: None,
            workdir: None,
            model: None,
            children: Vec::new(),
            mailbox: Mailbox::default(),
            worker: None,
            completion_report: None,
            worker_message_capability: None,
        }
    }
}

pub struct AgentSupervisor {
    root_task_id: TaskId,
    max_direct_children: usize,
    records: HashMap<TaskId, TaskRecord>,
    pending_user_override_acks: Vec<(TaskId, super::task::MessageId)>,
    events: Vec<SupervisorEvent>,
    updates: watch::Sender<u64>,
    /// Containers explicitly closed through the lifecycle API. Distinct from a
    /// terminal `state`: this is the tombstone a plain attach/restart cannot
    /// clear, and the only thing that stops new business messages reaching an
    /// otherwise-open session.
    closed_containers: std::collections::HashSet<TaskId>,
}

impl AgentSupervisor {
    pub fn new(root_session_id: RootSessionId) -> Self {
        Self::new_with_objective(
            root_session_id,
            "Root session objective not specified.".into(),
        )
    }

    pub fn new_with_objective(root_session_id: RootSessionId, objective: String) -> Self {
        Self::new_with_objective_and_root(root_session_id, objective, None)
    }

    /// Same as [`Self::new_with_objective`], with an optional caller-chosen root id.
    ///
    /// `None` mints a fresh id (the unmanaged behaviour). `Some` is used by a managed
    /// attach, where the guardian has already authorized one specific root and the
    /// daemon must create that exact identity.
    pub fn new_with_objective_and_root(
        root_session_id: RootSessionId,
        objective: String,
        root_id: Option<TaskId>,
    ) -> Self {
        let root = match root_id {
            Some(root_id) => AgentTask::new_root_with_id(root_session_id, root_id),
            None => AgentTask::new_root(root_session_id),
        };
        let root_task_id = root.id.clone();
        let mut records = HashMap::new();
        records.insert(root_task_id.clone(), TaskRecord::new(root, objective));
        let (updates, _) = watch::channel(0_u64);
        Self {
            root_task_id,
            max_direct_children: MAX_DIRECT_CHILDREN,
            records,
            pending_user_override_acks: Vec::new(),
            events: Vec::new(),
            updates,
            closed_containers: std::collections::HashSet::new(),
        }
    }

    /// Overrides how many non-terminal direct children one task may own.
    pub fn with_max_direct_children(mut self, max_direct_children: usize) -> Self {
        self.max_direct_children = max_direct_children;
        self
    }

    /// A supervisor whose root is a session container.
    ///
    /// The root will not be started as a worker and its historical state will not
    /// cascade; children it spawns are ordinary executions with the normal
    /// budgets and depth rules.
    pub fn new_session_container(root_session_id: RootSessionId) -> Self {
        Self::new_session_container_with_objective(
            root_session_id,
            "Root session objective not specified.".into(),
        )
    }

    pub fn new_session_container_with_objective(
        root_session_id: RootSessionId,
        objective: String,
    ) -> Self {
        Self::new_session_container_with_objective_and_root(root_session_id, objective, None)
    }

    /// A session container whose root id the caller chose.
    ///
    /// `None` mints a fresh id (the unmanaged behaviour). `Some` is the managed
    /// attach: the guardian authorized that exact root, so the container has to be
    /// created under it or the attach lands on a root nobody authorized.
    pub fn new_session_container_with_objective_and_root(
        root_session_id: RootSessionId,
        objective: String,
        root_id: Option<TaskId>,
    ) -> Self {
        // The container's own `id` must be the key it is stored under and the id
        // every fence compares against. Inserting it under a *different*
        // `root_task_id` leaves `task(&root).id != root` for the rest of the
        // supervisor's life, which silently disables every identity comparison:
        // a closed container would never look closed, and a role check keyed on
        // the root id would never match the task it just fetched.
        let root = match root_id {
            Some(root_id) => {
                AgentTask::new_session_container_with_id(root_session_id.clone(), root_id)
            }
            None => AgentTask::new_session_container(root_session_id.clone()),
        };
        let root_id = root.id.clone();
        let mut supervisor = Self::new_with_objective(root_session_id, objective.clone());
        supervisor.root_task_id = root_id.clone();
        supervisor.records.clear();
        supervisor
            .records
            .insert(root_id, TaskRecord::new(root, objective));
        supervisor
    }

    /// Explicitly closes the container: cancels the live subtree and refuses new
    /// work. Idempotent, and independent of any historical `TaskState`.
    ///
    /// This is the *only* place a session's open lifetime ends. A normal turn
    /// end, a temporary detach or a daemon restart must not call it.
    pub fn close_session_container(&mut self) -> Result<Vec<TaskId>, SupervisorError> {
        let root = self.root_task_id.clone();
        if self
            .records
            .get(&root)
            .map(|record| record.task.role() != TaskRole::SessionContainer)
            != Some(false)
        {
            return Err(SupervisorError::InvalidState {
                task_id: Some(root.clone()),
                detail: "this supervisor's root is not a session container".into(),
            });
        }
        self.mark_session_container_closed();
        let mut changed = Vec::new();
        for id in self.collect_subtree(&root) {
            if id == root {
                continue;
            }
            // A single record borrow keeps `task` and `worker` available
            // together, so cancellation only happens for a live task.
            let Some(record) = self.records.get_mut(&id) else {
                continue;
            };
            let task = &mut record.task;
            if classify_terminal(task.state()) != TerminalKind::NonTerminal {
                continue;
            }
            if let Some(worker) = record.worker.as_ref() {
                worker.cancel();
            }
            let attempt_id = task.active_attempt_id().clone();
            if task
                .reduce(
                    TaskEvent::CancelRequested {
                        attempt_id,
                        reason: CancelReason("session container was closed".into()),
                    },
                    chrono::Utc::now(),
                )
                .is_ok()
            {
                changed.push(id);
            }
        }
        self.notify_update();
        Ok(changed)
    }

    /// Restores the durable tombstone without re-running the close.
    ///
    /// Hydration must know a container was closed, but it must not cancel the
    /// subtree again: those rows are already settled, and re-cancelling them would
    /// rewrite history the restart is supposed to preserve. This is the read half
    /// of the close, and it is idempotent.
    pub fn hydrate_session_container_closed(&mut self) {
        self.mark_session_container_closed();
    }

    /// Marks the container closed without touching its subtree.
    ///
    /// The one place "closed" is represented, shared by the close and by
    /// hydration, so the two cannot drift. A non-container has no tombstone to
    /// set; that requirement is the same one `close_session_container` refuses
    /// on, so the check lives here rather than being repeated.
    fn mark_session_container_closed(&mut self) {
        if self
            .records
            .get(&self.root_task_id)
            .is_some_and(|record| record.task.role() == TaskRole::SessionContainer)
        {
            self.closed_containers.insert(self.root_task_id.clone());
        }
    }

    /// Whether this container is explicitly closed.
    pub fn session_container_closed(&self) -> bool {
        self.closed_containers.contains(&self.root_task_id)
    }

    /// Replaces the direct-child limit on a live supervisor.
    ///
    /// `spawn_with_objective` reads this field at the moment it admits a child,
    /// so a lowered limit stops *new* children and never cancels one already
    /// running, and a raised one makes an earlier refusal succeed on the next
    /// attempt. The caller re-reads the live source per admission instead of
    /// holding a copy, which is what keeps a save visible without a restart.
    pub fn set_max_direct_children(&mut self, max_direct_children: usize) {
        self.max_direct_children = max_direct_children;
    }

    /// The limit currently applied to this supervisor.
    pub fn max_direct_children(&self) -> usize {
        self.max_direct_children
    }

    pub fn from_recovered_root(
        root_session_id: RootSessionId,
        root_task_id: TaskId,
        attempt_id: super::task::AttemptId,
        attempt_number: u32,
        objective: String,
    ) -> Self {
        let root = AgentTask::recovered_root(
            root_session_id,
            root_task_id.clone(),
            attempt_id,
            attempt_number,
        );
        let mut records = HashMap::new();
        records.insert(root_task_id.clone(), TaskRecord::new(root, objective));
        let (updates, _) = watch::channel(0_u64);
        Self {
            root_task_id,
            max_direct_children: MAX_DIRECT_CHILDREN,
            records,
            pending_user_override_acks: Vec::new(),
            events: Vec::new(),
            updates,
            closed_containers: std::collections::HashSet::new(),
        }
    }

    pub fn from_recovered_gated_root(
        root_session_id: RootSessionId,
        root_task_id: TaskId,
        attempt_id: super::task::AttemptId,
        attempt_number: u32,
        objective: String,
    ) -> Self {
        let mut supervisor = Self::from_recovered_root(
            root_session_id.clone(),
            root_task_id.clone(),
            attempt_id.clone(),
            attempt_number,
            objective,
        );
        // `from_recovered_root` just inserted this record, so replacing its task
        // in place keeps the id, objective and mailbox seeded there.
        if let Some(record) = supervisor.records.get_mut(&root_task_id) {
            record.task = AgentTask::recovered_gated_root(
                root_session_id,
                root_task_id,
                attempt_id,
                attempt_number,
            );
        }
        supervisor
    }

    pub fn from_hydrated_review_root(task: AgentTask, objective: String) -> Self {
        let root_task_id = task.id.clone();
        let mut records = HashMap::new();
        records.insert(root_task_id.clone(), TaskRecord::new(task, objective));
        let (updates, _) = watch::channel(0_u64);
        Self {
            root_task_id,
            max_direct_children: MAX_DIRECT_CHILDREN,
            records,
            pending_user_override_acks: Vec::new(),
            events: Vec::new(),
            updates,
            closed_containers: std::collections::HashSet::new(),
        }
    }

    pub fn insert_hydrated_review_child(
        &mut self,
        task: AgentTask,
        objective: String,
        workspace_mode: ChildWriteMode,
        model: Option<String>,
    ) -> Result<(), SupervisorError> {
        let parent_id = task
            .parent_id
            .clone()
            .ok_or_else(|| SupervisorError::Validation("hydrated child has no parent".into()))?;
        if !self.records.contains_key(&parent_id) {
            return Err(SupervisorError::TaskNotFound(parent_id));
        }
        let task_id = task.id.clone();
        let mut record = TaskRecord::new(task, objective);
        record.workspace_mode = Some(workspace_mode);
        record.model = model;
        self.records.insert(task_id.clone(), record);
        if let Some(parent) = self.records.get_mut(&parent_id) {
            parent.children.push(task_id);
        }
        Ok(())
    }

    pub fn hydrate_completion_report(
        &mut self,
        task_id: TaskId,
        report: String,
    ) -> Result<(), SupervisorError> {
        let Some(record) = self.records.get_mut(&task_id) else {
            return Err(SupervisorError::TaskNotFound(task_id));
        };
        record.completion_report = Some(report);
        Ok(())
    }

    /// Restores a hydrated task's delivered commit onto its active attempt.
    ///
    /// `AgentTask::hydrated_review_task` cannot carry the delivery itself, so a
    /// caller holding a terminal delivery row calls this right after inserting
    /// the task. Without it, restart would resurrect the task as `Completed`
    /// while `completed_child_reports` reported no delivery, and the parent
    /// would lose the commit its child had produced.
    pub fn hydrate_delivered_child(
        &mut self,
        task_id: &TaskId,
        delivery: DeliveryReport,
    ) -> Result<(), SupervisorError> {
        let record = self
            .records
            .get_mut(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?;
        record.task.hydrate_delivery(delivery);
        Ok(())
    }

    pub fn completion_report(&self, task_id: &TaskId) -> Option<&str> {
        self.records
            .get(task_id)
            .and_then(|record| record.completion_report.as_deref())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_recovered_child(
        &mut self,
        task_id: TaskId,
        parent_id: TaskId,
        depth: super::task::TaskDepth,
        attempt_id: super::task::AttemptId,
        attempt_number: u32,
        recovery_gated: bool,
        objective: String,
        workspace_mode: ChildWriteMode,
        model: Option<String>,
    ) -> Result<(), SupervisorError> {
        if !self.records.contains_key(&parent_id) {
            return Err(SupervisorError::TaskNotFound(parent_id));
        }
        if matches!(depth, super::task::TaskDepth::Root) {
            return Err(SupervisorError::Validation(
                "recovered child has root depth".into(),
            ));
        }
        let root_session_id = self
            .records
            .get(&parent_id)
            .expect("recovered parent was checked")
            .task
            .root_session_id
            .clone();
        let task = if recovery_gated {
            AgentTask::recovered_gated_child(
                root_session_id,
                task_id.clone(),
                parent_id.clone(),
                depth,
                attempt_id,
                attempt_number,
            )
        } else {
            AgentTask::recovered_child(
                root_session_id,
                task_id.clone(),
                parent_id.clone(),
                depth,
                attempt_id,
                attempt_number,
            )
        };
        let mut record = TaskRecord::new(task, objective);
        record.workspace_mode = Some(workspace_mode);
        record.model = model;
        self.records.insert(task_id.clone(), record);
        if let Some(parent) = self.records.get_mut(&parent_id) {
            parent.children.push(task_id);
        }
        Ok(())
    }

    pub fn root_task_id(&self) -> &TaskId {
        &self.root_task_id
    }

    pub fn task(&self, task_id: &TaskId) -> Option<&AgentTask> {
        self.records.get(task_id).map(|record| &record.task)
    }

    fn record_mut(&mut self, task_id: &TaskId) -> Option<&mut TaskRecord> {
        self.records.get_mut(task_id)
    }

    /// Every task this supervisor knows, in no particular order.
    ///
    /// Exists so a caller can enumerate what is registered rather than projecting a
    /// set from a side table that may disagree with it. Used by the foreground
    /// lifecycle fixtures, which must assert about what was really registered.
    pub fn task_ids(&self) -> Vec<TaskId> {
        self.records.keys().cloned().collect()
    }

    pub fn objective(&self, task_id: &TaskId) -> Option<&str> {
        self.records
            .get(task_id)
            .map(|record| record.objective.as_str())
    }

    /// Records the model the child should run with. The runtime seeds this
    /// from the persisted task row so it survives a restart.
    pub fn set_model(&mut self, task_id: &TaskId, model: String) {
        if let Some(record) = self.record_mut(task_id) {
            record.model = Some(model);
        }
    }

    pub fn model(&self, task_id: &TaskId) -> Option<&str> {
        self.records
            .get(task_id)
            .and_then(|record| record.model.as_deref())
    }

    pub fn set_workspace_mode(&mut self, task_id: &TaskId, mode: ChildWriteMode) {
        if let Some(record) = self.record_mut(task_id) {
            record.workspace_mode = Some(mode);
        }
    }

    pub fn set_inherited_sandbox(&mut self, task_id: &TaskId, sandbox: InheritedSandbox) {
        if let Some(record) = self.record_mut(task_id) {
            record.inherited_sandbox = Some(sandbox);
        }
    }

    pub fn inherited_sandbox(&self, task_id: &TaskId) -> Option<InheritedSandbox> {
        self.records
            .get(task_id)
            .and_then(|record| record.inherited_sandbox)
    }

    /// Records the linked roots this task's worker should run with. An empty set
    /// clears the entry, so "never set" and "explicitly none" are one state and
    /// a cleared task is indistinguishable from one that never had roots.
    pub fn set_extra_roots(&mut self, task_id: &TaskId, roots: Vec<PathBuf>) {
        if let Some(record) = self.record_mut(task_id) {
            record.extra_roots = if roots.is_empty() { None } else { Some(roots) };
        }
    }

    /// The linked roots recorded for a task, if any. `None` means "no linked
    /// roots": the worker falls back to its single primary root.
    pub fn extra_roots(&self, task_id: &TaskId) -> Option<Vec<PathBuf>> {
        self.records
            .get(task_id)
            .and_then(|record| record.extra_roots.clone())
    }

    /// Records the caller's conversation a forked child should start from.
    pub fn set_fork_messages(&mut self, task_id: &TaskId, messages: Vec<Message>) {
        if let Some(record) = self.record_mut(task_id) {
            record.fork_messages = Some(messages);
        }
    }

    /// The forked conversation prefix recorded for a task, if any. Read when
    /// the task's worker starts so the worker can seed its session.
    pub fn fork_messages(&self, task_id: &TaskId) -> Option<Vec<Message>> {
        self.records
            .get(task_id)
            .and_then(|record| record.fork_messages.clone())
    }

    /// Removes and returns the forked conversation prefix recorded for a task.
    ///
    /// The prefix is a one-shot seed. Once the worker's `WorkerStart` carries a
    /// clone of these messages the supervisor has no further use for its own
    /// copy, so it must not pin a forked child's full transcript for the
    /// daemon's lifetime. Resuming does not re-seed from here -- a restarted
    /// worker recovers from its own checkpoint and the prefix is dropped with
    /// the process anyway -- so taking it cannot strand a resume.
    pub fn take_fork_messages(&mut self, task_id: &TaskId) -> Option<Vec<Message>> {
        self.record_mut(task_id)
            .and_then(|record| record.fork_messages.take())
    }

    /// Binds a directory to a task. A root has no workdir by default, so this is
    /// how an autonomous session is told to run in an isolated worktree instead of
    /// in the project directory. The directory must already exist: the runtime
    /// resolves a path, it never creates one.
    pub fn set_workdir(
        &mut self,
        task_id: &TaskId,
        workdir: PathBuf,
    ) -> Result<(), SupervisorError> {
        let Some(record) = self.record_mut(task_id) else {
            return Err(SupervisorError::TaskNotFound(task_id.clone()));
        };
        record.workdir = Some(Some(workdir));
        self.notify_update();
        Ok(())
    }

    /// The directory this task's parent asked it to run in, if any.
    pub fn spawn_workdir(&self, task_id: &TaskId) -> Option<PathBuf> {
        self.records
            .get(task_id)
            .and_then(|record| record.workdir.clone())
            .flatten()
    }

    /// The task's workspace mode. A registered entry wins; otherwise the root
    /// defaults to `Coding` (it owns session isolation) and any other task to
    /// `ReadOnly`. The root's implicit `Coding` is a default pending persisted
    /// mode hydration.
    pub fn workspace_mode(&self, task_id: &TaskId) -> ChildWriteMode {
        if let Some(mode) = self
            .records
            .get(task_id)
            .and_then(|record| record.workspace_mode)
        {
            return mode;
        }
        if task_id == &self.root_task_id {
            ChildWriteMode::Coding
        } else {
            ChildWriteMode::ReadOnly
        }
    }

    pub fn set_objective(
        &mut self,
        task_id: &TaskId,
        objective: String,
    ) -> Result<(), SupervisorError> {
        if objective.trim().is_empty() {
            return Err(SupervisorError::Validation(
                "task objective must be non-empty".into(),
            ));
        }
        let Some(record) = self.record_mut(task_id) else {
            return Err(SupervisorError::TaskNotFound(task_id.clone()));
        };
        record.objective = objective;
        self.notify_update();
        Ok(())
    }

    /// Whether `candidate` is `caller` or is reachable from `caller` by
    /// descending through `parent_id`.
    pub fn is_descendant_of(&self, caller: &TaskId, candidate: &TaskId) -> bool {
        let mut current = self.task(candidate).and_then(|task| task.parent_id.clone());
        while let Some(id) = current {
            if &id == caller {
                return true;
            }
            current = self.task(&id).and_then(|task| task.parent_id.clone());
        }
        false
    }

    pub fn children_of(&self, task_id: &TaskId) -> &[TaskId] {
        self.records
            .get(task_id)
            .map(|record| record.children.as_slice())
            .unwrap_or(&[])
    }

    pub fn events(&self) -> &[SupervisorEvent] {
        &self.events
    }

    pub fn mailbox(&self, task_id: &TaskId) -> Option<&Mailbox> {
        self.records.get(task_id).map(|record| &record.mailbox)
    }

    /// High-priority parent/root mailbox work must be able to consume the
    /// provider coordination reserve on its next model turn.
    pub fn provider_turn_admission_priority(&self, task_id: &TaskId) -> AdmissionPriority {
        let is_root_or_parent =
            task_id == &self.root_task_id || !self.children_of(task_id).is_empty();
        if is_root_or_parent
            && self.mailbox(task_id).is_some_and(|mailbox| {
                mailbox.messages().iter().any(|message| {
                    !message.consumed_by_worker && message.priority <= MessagePriority::High
                })
            })
        {
            AdmissionPriority::High
        } else {
            AdmissionPriority::Normal
        }
    }

    pub fn has_worker(&self, task_id: &TaskId) -> bool {
        self.records
            .get(task_id)
            .is_some_and(|record| record.worker.is_some())
    }

    pub fn worker_task_ids(&self) -> impl Iterator<Item = &TaskId> {
        self.records
            .iter()
            .filter(|(_, record)| record.worker.is_some())
            .map(|(task_id, _)| task_id)
    }

    /// The stop proofs held by the current workers, keyed by task.
    ///
    /// Callers take these *before* reconciling, because a terminal transition
    /// removes the handle — and the proof with it — inside `reconcile_worker_events`.
    pub fn worker_stop_confirmations(&self) -> std::collections::HashMap<TaskId, StopConfirmation> {
        self.records
            .iter()
            .filter_map(|(task, record)| {
                record
                    .worker
                    .as_ref()
                    .map(|handle| (task.clone(), handle.stop_confirmation()))
            })
            .collect()
    }

    pub fn worker_cancellation(
        &self,
        task_id: &TaskId,
    ) -> Option<tokio_util::sync::CancellationToken> {
        self.records
            .get(task_id)
            .and_then(|record| record.worker.as_ref())
            .map(WorkerHandle::cancellation_token)
    }

    /// Requests a cooperative safe checkpoint from every active worker. The
    /// caller is responsible for durably recording the paired runtime events.
    pub fn request_safe_checkpoints(&mut self) -> Result<Vec<TaskId>, SupervisorError> {
        let task_ids = self
            .records
            .iter()
            .filter(|(_, record)| record.worker.is_some())
            .map(|(task_id, _)| task_id.clone())
            .collect::<Vec<_>>();
        for task_id in &task_ids {
            self.pause_task(task_id, PauseReason("daemon is draining".into()))?;
        }
        Ok(task_ids)
    }

    /// Records a recovery boundary for workers that missed the daemon's safe
    /// checkpoint deadline. The handles are removed so no provider/tool work
    /// can be replayed by this process after shutdown begins.
    pub fn interrupt_unacknowledged_workers(&mut self) -> Result<Vec<TaskId>, SupervisorError> {
        let task_ids = self
            .records
            .iter()
            .filter(|(_, record)| record.worker.is_some())
            .map(|(task_id, _)| task_id.clone())
            .collect::<Vec<_>>();
        let mut affected = Vec::new();
        for task_id in &task_ids {
            let record = self
                .records
                .get(task_id)
                .expect("worker key was collected from this map");
            record
                .worker
                .as_ref()
                .expect("record was collected with a worker")
                .cancel();
            let attempt_id = record.task.active_attempt_id().clone();
            affected.extend(self.reduce_task(
                task_id,
                TaskEvent::RuntimeInterrupted {
                    attempt_id,
                    evidence: RecoveryEvidence("safe checkpoint grace deadline elapsed".into()),
                },
            )?);
            if let Some(record) = self.records.get_mut(task_id) {
                record.worker = None;
                record.worker_message_capability = None;
            }
        }
        if !task_ids.is_empty() {
            self.notify_update();
        }
        Ok(affected)
    }

    /// Quarantines one worker at an ambiguous durable-delivery boundary. The
    /// message may be offered again only through the explicit recovery gate.
    ///
    /// `_message_ids` names the ambiguous messages for callers; the mailbox no
    /// longer carries in-memory delivery state, so nothing is mutated here.
    pub fn interrupt_worker_for_recovery(
        &mut self,
        task_id: &TaskId,
        _message_ids: &[super::task::MessageId],
        evidence: impl Into<String>,
    ) -> Result<(), SupervisorError> {
        self.records
            .get(task_id)
            .and_then(|record| record.worker.as_ref())
            .ok_or_else(|| SupervisorError::Worker(format!("worker does not exist: {task_id}")))?
            .cancel();
        let attempt_id = self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task
            .active_attempt_id()
            .clone();
        self.reduce_task(
            task_id,
            TaskEvent::RuntimeInterrupted {
                attempt_id,
                evidence: RecoveryEvidence(evidence.into()),
            },
        )?;
        if let Some(record) = self.records.get_mut(task_id) {
            record.worker = None;
            record.worker_message_capability = None;
        }
        self.notify_update();
        Ok(())
    }

    /// Creates a worker only after the task has passed supervised admission.
    pub async fn start_worker(
        &mut self,
        factory: &dyn AgentWorkerFactory,
        task_id: &TaskId,
    ) -> Result<(), WorkerStartError> {
        self.start_worker_with_provider_turn_gate(factory, task_id, None)
            .await
    }

    /// Creates a worker with runtime-owned provider-turn admission attached.
    pub async fn start_worker_with_provider_turn_gate(
        &mut self,
        factory: &dyn AgentWorkerFactory,
        task_id: &TaskId,
        provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>,
    ) -> Result<(), WorkerStartError> {
        if self.has_worker(task_id) {
            return Err(WorkerStartError::Catalogue(
                "task already owns a worker".into(),
            ));
        }
        // Everything the `WorkerStart` needs is captured before the one-shot fork
        // prefix is taken, because taking it needs `&mut self` while the record
        // borrow would still be live.
        // `workspace_mode` falls back to the root/child default when the record
        // carries no explicit mode, so it is resolved through the accessor.
        let workspace_mode = self.workspace_mode(task_id);
        let (
            objective,
            initial_user_messages,
            task_id_value,
            attempt_id,
            root_session_id,
            workspace_lease,
            inherited_sandbox,
            extra_roots,
            model,
        ) = {
            let record = self
                .records
                .get(task_id)
                .ok_or_else(|| WorkerStartError::Catalogue("task does not exist".into()))?;
            let task = &record.task;
            let objective = record.objective.clone();
            (
                objective,
                record.mailbox.pending_worker_inputs(),
                task.id.clone(),
                task.active_attempt_id().clone(),
                task.root_session_id.clone(),
                task.workspace.clone(),
                record.inherited_sandbox,
                record.extra_roots.clone().unwrap_or_default(),
                record.model.clone().unwrap_or_default(),
            )
        };
        // The fork prefix is a one-shot seed: take it as the `WorkerStart` is
        // assembled, so the supervisor does not retain a forked child's whole
        // transcript for the daemon's life.
        //
        // It is also where the task boundary is attached. Doing it here, at
        // the single exit every factory passes through, means an in-process
        // child and a cross-process executor child get the same seed, and a
        // caller cannot forget the marker when it uploads a fork payload.
        let fork_messages = self
            .take_fork_messages(task_id)
            .map(super::fork_context::forked_seed);
        let start = WorkerStart::new(task_id_value, attempt_id, root_session_id)
            .with_objective(objective)
            .with_workspace_mode(workspace_mode)
            .maybe_with_inherited_sandbox(inherited_sandbox)
            .with_extra_roots(extra_roots)
            .with_model(model)
            .with_message_capability(Uuid::new_v4().to_string())
            .with_initial_user_messages(
                initial_user_messages
                    .iter()
                    .map(|(id, body)| WorkerMessage {
                        id: id.clone(),
                        body: body.clone(),
                    })
                    .collect(),
            )
            .maybe_with_fork_messages(fork_messages);
        let start = if let Some(workspace) = workspace_lease {
            start.with_workspace_lease(workspace)
        } else {
            start
        };
        let message_capability = start.message_capability.clone();
        // Admission is visible before the application factory can create any
        // side effects. A factory failure is reduced to a terminal task state.
        self.start_task(task_id)
            .map_err(|error| WorkerStartError::Catalogue(error.to_string()))?;
        let handle = match factory
            .start_with_provider_turn_gate(start, provider_turn_gate)
            .await
        {
            Ok(handle) => handle,
            Err(error) => {
                // `fail_task` returns the failed task plus any live descendants
                // the parent-terminal cascade just cancelled. `reconcile` skips
                // tasks that are already terminal, so those descendants will
                // never be reported again: the caller must carry the list to the
                // repository, or they stay `running` while holding leases.
                let message = error.to_string();
                let affected = self
                    .fail_task(task_id, message.clone())
                    .map_err(|error| WorkerStartError::Catalogue(error.to_string()))?;
                return Err(WorkerStartError::Factory { message, affected });
            }
        };
        if let Some(record) = self.records.get_mut(task_id) {
            record.worker_message_capability = Some(message_capability);
            record.worker = Some(handle);
        }
        Ok(())
    }

    pub fn cancel_worker(&mut self, task_id: &TaskId) -> Result<(), SupervisorError> {
        self.records
            .get(task_id)
            .and_then(|record| record.worker.as_ref())
            .ok_or_else(|| SupervisorError::Worker(format!("worker does not exist: {task_id}")))?
            .cancel();
        Ok(())
    }

    pub fn assign_workspace(
        &mut self,
        task_id: &TaskId,
        workspace: WorkspaceLeaseId,
    ) -> Result<(), SupervisorError> {
        let record = self
            .records
            .get_mut(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?;
        record.task.workspace = Some(workspace);
        self.notify_update();
        Ok(())
    }

    /// Applies worker facts through the task reducer and discards handles for
    /// terminal tasks. A normal model completion without a structured delivery
    /// is intentionally not a coding completion: a coding child finishes only
    /// by delivering a validated commit.
    pub fn reconcile_worker_events(&mut self) -> Result<Vec<TaskId>, SupervisorError> {
        let events = self
            .records
            .iter()
            .filter_map(|(task_id, record)| record.worker.as_ref().map(|h| (task_id, h)))
            .flat_map(|(task_id, handle)| {
                handle
                    .take_events()
                    .into_iter()
                    .map(|event| (task_id.clone(), event))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let mut changed = Vec::new();
        for (task_id, event) in events {
            if let WorkerEvent::MessageConsumed { message_id } = event {
                if self.records.get(&task_id).is_some_and(|record| {
                    record
                        .mailbox
                        .pending_user_overrides()
                        .iter()
                        .any(|(id, _)| id == &message_id)
                }) {
                    self.pending_user_override_acks
                        .push((task_id.clone(), message_id));
                    self.notify_update();
                }
                continue;
            }
            let record = self
                .records
                .get(&task_id)
                .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?;
            if record.task.state().is_terminal() {
                continue;
            }
            let mut affected = Vec::new();
            match event {
                WorkerEvent::MessageConsumed { .. } => unreachable!("handled before task state"),
                WorkerEvent::Delivered(delivery) => {
                    let (attempt_id, parent_id) = {
                        let attempt_id = self
                            .records
                            .get(&task_id)
                            .expect("worker task was checked above")
                            .task
                            .active_attempt_id()
                            .clone();
                        let parent_id = self
                            .records
                            .get(&task_id)
                            .expect("worker task was checked above")
                            .task
                            .parent_id
                            .clone()
                            .ok_or_else(|| SupervisorError::InvalidState {
                                task_id: Some(task_id.clone()),
                                detail: "root tasks cannot submit parent delivery".into(),
                            })?;
                        affected.extend(self.reduce_task(
                            &task_id,
                            TaskEvent::WorkerDelivered {
                                attempt_id: attempt_id.clone(),
                                delivery: delivery.clone(),
                            },
                        )?);
                        (attempt_id, parent_id)
                    };
                    // The child's terminal outcome is normally the parent's next
                    // input. A parent that has already gone terminal — its root
                    // was recovered, cancelled, or otherwise finished — can never
                    // accept that message. That is not the child's fault: the
                    // delivery is already recorded above, so the completed task
                    // must still be reported instead of letting this notification
                    // failure abort the whole reconciliation pass (which would
                    // strand the child in `running` forever and starve every other
                    // task in the same pass).
                    //
                    // The child is terminal by now, so the live-sender rule is
                    // relaxed for this one outcome announcement; its own delivery
                    // is precisely what the parent must receive.
                    let notification = self.deliver_message(
                        &task_id,
                        MailboxMessageDraft::new(
                            task_id.clone(),
                            parent_id,
                            MessageKind::Completed(delivery),
                            Some(attempt_id),
                        ),
                        false,
                    );
                    if let Err(error) = notification
                        && !matches!(error, MessageDeliveryError::RecipientTerminal)
                    {
                        return Err(SupervisorError::Worker(error.to_string()));
                    }
                }
                WorkerEvent::Completed { report } => {
                    let attempt_id = self
                        .records
                        .get(&task_id)
                        .expect("worker task was checked above")
                        .task
                        .active_attempt_id()
                        .clone();
                    affected = self.reduce_task(
                        &task_id,
                        TaskEvent::WorkerCompletedNoChanges { attempt_id },
                    )?;
                    if let Some(record) = self.records.get_mut(&task_id) {
                        record.completion_report = Some(report);
                    }
                }
                WorkerEvent::BudgetExhausted { report } => {
                    let attempt_id = self
                        .records
                        .get(&task_id)
                        .expect("worker task was checked above")
                        .task
                        .active_attempt_id()
                        .clone();
                    affected = self.reduce_task(
                        &task_id,
                        TaskEvent::WorkerBudgetExhausted {
                            attempt_id,
                            kind: BudgetKind::Turns,
                        },
                    )?;
                    // Keep the partial transcript: a truncated report is still
                    // the parent's only window into what the child managed.
                    if let Some(record) = self.records.get_mut(&task_id) {
                        record.completion_report = Some(report);
                    }
                }
                WorkerEvent::Paused => {
                    let attempt_id = self
                        .records
                        .get(&task_id)
                        .expect("worker task was checked above")
                        .task
                        .active_attempt_id()
                        .clone();
                    affected =
                        self.reduce_task(&task_id, TaskEvent::PauseAcknowledged { attempt_id })?;
                }
                WorkerEvent::Failed(message) => {
                    let attempt_id = self
                        .records
                        .get(&task_id)
                        .expect("worker task was checked above")
                        .task
                        .active_attempt_id()
                        .clone();
                    affected = self.reduce_task(
                        &task_id,
                        TaskEvent::WorkerFailed {
                            attempt_id,
                            failure: TaskFailure::new(message),
                        },
                    )?;
                }
                WorkerEvent::RecoveryConflict(message) => {
                    let attempt_id = self
                        .records
                        .get(&task_id)
                        .expect("worker task was checked above")
                        .task
                        .active_attempt_id()
                        .clone();
                    affected = self.reduce_task(
                        &task_id,
                        TaskEvent::RecoveryConflict {
                            attempt_id,
                            reason: BlockReason(format!("recovery_conflict: {message}")),
                        },
                    )?;
                }
                WorkerEvent::Cancelled => {
                    // Cancelling the task reduces it to `Cancelled`, a settled
                    // terminal, so `reduce_task` inside the tree cancel already
                    // cascades to its live descendants.
                    affected = self.cancel_task_tree(&task_id, false)?;
                }
                WorkerEvent::CompletedWithoutDelivery => {
                    let attempt_id = self
                        .records
                        .get(&task_id)
                        .expect("worker task was checked above")
                        .task
                        .active_attempt_id()
                        .clone();
                    affected = self.reduce_task(
                        &task_id,
                        TaskEvent::WorkerFailed {
                            attempt_id,
                            failure: TaskFailure::new(
                                "worker completed without a structured delivery report",
                            ),
                        },
                    )?;
                }
            }
            for id in std::iter::once(task_id.clone()).chain(affected) {
                if self.records.get(&id).is_some_and(|record| {
                    record.task.state().is_terminal()
                        || matches!(record.task.state(), TaskState::Paused(_))
                }) {
                    if let Some(record) = self.records.get_mut(&id) {
                        record.worker = None;
                        record.worker_message_capability = None;
                    }
                    if !changed.contains(&id) {
                        changed.push(id);
                    }
                    self.notify_update();
                }
            }
        }
        Ok(changed)
    }

    /// Drains non-terminal watchdog facts without applying task transitions.
    /// The coordinator persists these separately from reducer-owned events.
    pub fn take_worker_watchdog_events(&self) -> Vec<(TaskId, WorkerWatchdogEvent)> {
        self.records
            .iter()
            .filter_map(|(task_id, record)| record.worker.as_ref().map(|h| (task_id, h)))
            .flat_map(|(task_id, handle)| {
                handle
                    .take_watchdog_events()
                    .into_iter()
                    .map(|event| (task_id.clone(), event))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Drains trace facts buffered by running workers, keyed by the task that
    /// produced them. Destructive: a second call yields nothing until a worker
    /// reports again. Persistence belongs to the coordinator.
    pub fn take_worker_trace_events(&self) -> Vec<(TaskId, TraceFact)> {
        self.records
            .iter()
            .filter_map(|(task_id, record)| record.worker.as_ref().map(|h| (task_id, h)))
            .flat_map(|(task_id, handle)| {
                handle
                    .take_trace_events()
                    .into_iter()
                    .map(|fact| (task_id.clone(), fact))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Drains external override acknowledgements for RuntimeCoordinator to
    /// durably persist after its worker reconciliation pass.
    pub fn pending_user_override_acks(&self) -> &[(TaskId, super::task::MessageId)] {
        &self.pending_user_override_acks
    }

    /// Compatibility view for callers inspecting acknowledgements. Acks remain
    /// staged until the coordinator confirms their durable transaction.
    pub fn take_consumed_user_override_ids(&self) -> Vec<(TaskId, super::task::MessageId)> {
        self.pending_user_override_acks.clone()
    }

    pub fn confirm_user_override_consumed(
        &mut self,
        task_id: &TaskId,
        message_id: &super::task::MessageId,
    ) {
        if self
            .records
            .get_mut(task_id)
            .is_some_and(|record| record.mailbox.mark_user_override_consumed(message_id))
        {
            self.pending_user_override_acks
                .retain(|ack| ack != &(task_id.clone(), message_id.clone()));
        }
    }

    /// Cancels a task and, when requested, every descendant owned by this
    /// supervisor. State reduction accompanies token cancellation so callers
    /// never see a running task after its worker was signalled.
    ///
    /// The returned ids are the union of every [`Self::reduce_task`] result,
    /// not merely the ids the traversal planned to visit. A reduction to a
    /// settled terminal cascades in memory to descendants the traversal did not
    /// enumerate (in particular when `recursive == false`), and those cascade
    /// victims must reach the caller so the coordinator persists them and
    /// releases their leases.
    pub fn cancel_task_tree(
        &mut self,
        task_id: &TaskId,
        recursive: bool,
    ) -> Result<Vec<TaskId>, SupervisorError> {
        if !self.records.contains_key(task_id) {
            return Err(SupervisorError::TaskNotFound(task_id.clone()));
        }
        let mut task_ids = Vec::new();
        self.collect_cancellation_targets(task_id, recursive, &mut task_ids);
        let mut affected = Vec::new();
        for id in &task_ids {
            if let Some(worker) = self
                .records
                .get(id)
                .and_then(|record| record.worker.as_ref())
            {
                worker.cancel();
            }
            if self
                .records
                .get(id)
                .is_some_and(|record| !record.task.state().is_terminal())
            {
                let attempt_id = self
                    .records
                    .get(id)
                    .expect("collected task exists")
                    .task
                    .active_attempt_id()
                    .clone();
                affected.extend(self.reduce_task(
                    id,
                    TaskEvent::CancelRequested {
                        attempt_id,
                        reason: CancelReason("cancelled by runtime coordinator".into()),
                    },
                )?);
            }
        }
        self.notify_update();
        Ok(affected)
    }

    pub fn pause_task(
        &mut self,
        task_id: &TaskId,
        reason: PauseReason,
    ) -> Result<(), SupervisorError> {
        if !self.has_worker(task_id) {
            return Err(SupervisorError::Worker(format!(
                "worker does not exist: {task_id}"
            )));
        }
        let attempt_id = self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task
            .active_attempt_id()
            .clone();
        // A pause request is not a terminal transition, so no cascade can fire
        // and the handle can be re-fetched after the reduction.
        self.reduce_task(task_id, TaskEvent::PauseRequested { attempt_id, reason })?;
        if let Some(worker) = self
            .records
            .get(task_id)
            .and_then(|record| record.worker.as_ref())
        {
            worker.request_pause();
        }
        self.notify_update();
        Ok(())
    }

    pub fn resume_task(&mut self, task_id: &TaskId) -> Result<(), SupervisorError> {
        let attempt_id = self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task
            .active_attempt_id()
            .clone();
        self.reduce_task(task_id, TaskEvent::ResumeRequested { attempt_id })?;
        if let Some(record) = self.records.get_mut(task_id) {
            record.worker = None;
            record.worker_message_capability = None;
        }
        self.notify_update();
        Ok(())
    }

    fn collect_cancellation_targets(
        &self,
        task_id: &TaskId,
        recursive: bool,
        targets: &mut Vec<TaskId>,
    ) {
        targets.push(task_id.clone());
        if recursive {
            for child_id in self.children_of(task_id) {
                self.collect_cancellation_targets(child_id, true, targets);
            }
        }
    }

    pub fn subscribe_updates(&self) -> watch::Receiver<u64> {
        self.updates.subscribe()
    }

    /// Computes the non-blocking part of a child join. Runtime callers own
    /// waiting on the update receiver so the supervisor mutex stays available.
    pub fn wait_outcome(&self, caller: &TaskId, mode: WaitMode) -> Option<WaitOutcome> {
        let children = self.children_of(caller);
        let needs_attention = self.mailbox(caller).is_some_and(|mailbox| {
            mailbox
                .messages()
                .iter()
                .any(|message| message.priority <= MessagePriority::High)
        });
        let completed_children: Vec<TaskId> = children
            .iter()
            .filter(|child| {
                self.task(child)
                    .is_some_and(|task| task.state().is_terminal())
            })
            .cloned()
            .collect();
        let selected_children = match mode {
            WaitMode::Any => completed_children,
            WaitMode::All => children.to_vec(),
        };
        let complete = match mode {
            WaitMode::Any => !selected_children.is_empty(),
            WaitMode::All => {
                !children.is_empty()
                    && children.iter().all(|child| {
                        self.task(child)
                            .is_some_and(|task| task.state().is_terminal())
                    })
            }
        };
        if needs_attention {
            return Some(WaitOutcome::NeedsAttention {
                reports: self.completed_child_reports(&self.children_needing_attention(caller)),
            });
        }
        complete.then(|| WaitOutcome::Completed {
            reports: self.completed_child_reports(&selected_children),
            children: selected_children,
        })
    }

    /// Children whose outcome the caller must act on: finished children, or
    /// children that produced a completion report. A delivered child is now
    /// terminal on delivery, so `is_terminal()` covers the old review wait.
    fn children_needing_attention(&self, caller: &TaskId) -> Vec<TaskId> {
        self.children_of(caller)
            .iter()
            .filter(|child| {
                self.records.get(child).is_some_and(|record| {
                    record.task.state().is_terminal() || record.completion_report.is_some()
                })
            })
            .cloned()
            .collect()
    }

    pub fn child_completion_snapshot(
        &self,
        caller: &TaskId,
    ) -> (Vec<TaskId>, Vec<CompletedChildReport>) {
        let children = self.children_of(caller).to_vec();
        let terminal_children = children
            .iter()
            .filter(|child| {
                self.task(child)
                    .is_some_and(|task| task.state().is_terminal())
            })
            .cloned()
            .collect::<Vec<_>>();
        let reports = self.completed_child_reports(&terminal_children);
        (children, reports)
    }

    fn completed_child_reports(&self, children: &[TaskId]) -> Vec<CompletedChildReport> {
        children
            .iter()
            .filter_map(|child| {
                let task = self.task(child)?;
                Some(CompletedChildReport {
                    task_id: child.clone(),
                    state: task_state_label(task.state()).to_string(),
                    report: self
                        .records
                        .get(child)
                        .and_then(|record| record.completion_report.clone()),
                    delivery: task
                        .active_attempt()
                        .delivery
                        .as_ref()
                        .map(|delivery| delivery.commit.clone()),
                })
            })
            .collect()
    }

    fn notify_update(&self) {
        self.updates
            .send_modify(|epoch| *epoch = epoch.saturating_add(1));
    }

    pub fn spawn(&mut self, parent_id: TaskId) -> Result<TaskId, SpawnError> {
        self.spawn_with_objective(
            parent_id,
            SpawnRequest::new(
                "Complete the delegated task.".into(),
                ChildWriteMode::ReadOnly,
                None,
            ),
        )
    }

    pub fn spawn_with_objective(
        &mut self,
        parent_id: TaskId,
        request: SpawnRequest,
    ) -> Result<TaskId, SpawnError> {
        let parent = self
            .records
            .get(&parent_id)
            .ok_or(SpawnError::ParentNotFound)?
            .task
            .clone();
        // A settled parent is finished: any child spawned now falls outside the
        // terminal cascade (which only fires on the transition itself) and its
        // result has nowhere to go, because deliver_message refuses a terminal
        // recipient. Refuse the spawn instead of building a dead subtree.
        //
        // classify_terminal, not is_terminal: recovery_required is terminal for
        // bookkeeping but parked and resumable, and a resumed parent keeps
        // spawning.
        //
        // A session container is exempt on purpose: its `state` describes the
        // *last execution*, which may be stalled or completed long ago, while the
        // container itself is still open. Its admission is decided by the daemon's
        // binding/turn fence before this point; the role check here is the
        // authoritative second half of that rule, not a replacement for it.
        if execution_is_settled(&parent) {
            return Err(SpawnError::ParentSettled {
                state: task_state_label(parent.state()),
            });
        }
        // An explicitly closed container is the one case where a role does *not*
        // keep admitting: the tombstone outranks the historical state, and the
        // daemon's admission check cannot be the only enforcement (the store's
        // pre-check and this authoritative check must agree).
        if parent.role() == TaskRole::SessionContainer
            && self.closed_containers.contains(&parent_id)
        {
            return Err(SpawnError::ParentSettled {
                state: "session_closed",
            });
        }
        let child_depth = parent
            .depth
            .can_spawn_child()
            .map_err(|_| SpawnError::MaximumDepthReached)?;
        let active_direct_children = self
            .children_of(&parent_id)
            .iter()
            .filter(|child| {
                self.task(child)
                    .is_some_and(|task| !task.state().is_terminal())
            })
            .count();
        if active_direct_children >= self.max_direct_children {
            return Err(SpawnError::DirectChildLimitReached {
                limit: self.max_direct_children,
            });
        }

        let mut child = AgentTask::new_child(parent.root_session_id.clone(), parent_id.clone())
            .with_workspace(WorkspaceLeaseId::new());
        child.depth = child_depth;
        let child_id = child.id.clone();
        let mut record = TaskRecord::new(child, request.objective.clone());
        record.workspace_mode = Some(request.mode);
        // A child starts with no recorded inheritance; the caller (coordinator)
        // seeds it from the persisted task row before the worker starts.
        record.workdir = Some(request.workdir);
        self.records.insert(child_id.clone(), record);
        if let Some(parent) = self.records.get_mut(&parent_id) {
            parent.children.push(child_id.clone());
        }
        self.events.push(SupervisorEvent::TaskSpawned {
            parent_id,
            task_id: child_id.clone(),
        });
        self.notify_update();
        Ok(child_id)
    }

    pub fn send_message(
        &mut self,
        sender: &TaskId,
        draft: MailboxMessageDraft,
    ) -> Result<(), MessageDeliveryError> {
        self.deliver_message(sender, draft, true)
    }

    /// Delivers a watchdog wind-down notice to the task's live worker.
    ///
    /// This is a system signal, not agent-to-agent mail: it deliberately skips
    /// the parent-child adjacency and terminal-mailbox checks that govern
    /// [`Self::send_message`]. The caller records the at-most-once timestamp
    /// before calling, so an error here is only a race with worker exit.
    pub fn send_wind_down(
        &self,
        task_id: &TaskId,
        remaining_secs: u64,
        message: String,
    ) -> Result<(), SupervisorError> {
        let record = self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?;
        let worker = record.worker.as_ref().ok_or_else(|| {
            SupervisorError::Worker(format!("task {task_id} has no active worker"))
        })?;
        worker
            .deliver_wind_down(remaining_secs, message)
            .map_err(|error| SupervisorError::Worker(error.to_string()))
    }

    /// Shared mailbox delivery path. `enforce_live_sender` is normally `true`,
    /// keeping the rule that a terminal task cannot inject new work. It is
    /// `false` only for a child announcing its own terminal delivery: that child
    /// is terminal precisely *because* the delivery landed, and that outcome is
    /// exactly the parent's next input, so the live-sender rule must not
    /// suppress the notification. Recipient adjacency and terminal-recipient
    /// checks still apply.
    fn deliver_message(
        &mut self,
        sender: &TaskId,
        draft: MailboxMessageDraft,
        enforce_live_sender: bool,
    ) -> Result<(), MessageDeliveryError> {
        let recipient = draft.recipient().clone();
        let worker_message = match draft.kind() {
            MessageKind::UserInstruction(UserInstruction(body)) => Some(body.clone()),
            // A child's terminal outcome is the parent's next input: the parent
            // acts on a delivery even when it never called wait_agent.
            MessageKind::Completed(delivery) => {
                Some(format!("Your child delivered commit {}.", delivery.commit))
            }
            MessageKind::Failed(failure) => Some(format!(
                "Your child's task failed: {}. Investigate before continuing.",
                failure.0
            )),
            MessageKind::Blocked(reason) => Some(format!(
                "Your child's task is blocked: {}. Resolve the blocker before continuing.",
                reason.0
            )),
            _ => None,
        };
        let sender_task = &self
            .records
            .get(sender)
            .ok_or(MessageDeliveryError::SenderNotFound)?
            .task;
        // Same rule as the recipient side: a container's historical terminal
        // state says an old execution ended, never that the conversation did.
        // Reading it as a bare `is_terminal()` refused live sessions their own
        // mailbox after any turn that settled.
        if enforce_live_sender && mailbox_is_closed(sender_task, &self.closed_containers) {
            return Err(MessageDeliveryError::SenderTerminal);
        }
        let recipient_task = &self
            .records
            .get(&recipient)
            .ok_or(MessageDeliveryError::RecipientNotFound)?
            .task;
        // A container's historical terminal state is evidence about an old
        // execution, not "this mailbox is gone". `mailbox_is_closed` is the one
        // rule every delivery path shares, sender and recipient, so this cannot
        // drift again.
        if mailbox_is_closed(recipient_task, &self.closed_containers) {
            return Err(MessageDeliveryError::RecipientTerminal);
        }
        let is_parent = self
            .records
            .get(sender)
            .is_some_and(|record| record.task.parent_id.as_ref() == Some(&recipient));
        let is_child = self
            .children_of(sender)
            .iter()
            .any(|child| child == &recipient);
        if !is_parent && !is_child {
            return Err(MessageDeliveryError::RecipientNotAdjacent);
        }
        let receipt = self
            .records
            .get_mut(&recipient)
            .expect("task mailbox is created with task")
            .mailbox
            .push(draft);
        if let (Some(body), Some(worker)) = (
            worker_message,
            self.records
                .get(&recipient)
                .and_then(|record| record.worker.as_ref()),
        ) {
            worker.deliver_worker_message(WorkerMessage {
                id: receipt.message_id,
                body,
            });
        }
        self.notify_update();
        Ok(())
    }

    /// Restores or stages an already-authorized durable mailbox fact. This is
    /// reserved for runtime hydration transactions and deliberately does not
    /// weaken ordinary live sender, adjacency, or terminal checks.
    pub fn stage_persisted_message(
        &mut self,
        draft: MailboxMessageDraft,
    ) -> Result<(), MessageDeliveryError> {
        let recipient = draft.recipient().clone();
        let record = self
            .records
            .get_mut(&recipient)
            .ok_or(MessageDeliveryError::RecipientNotFound)?;
        record.mailbox.push(draft);
        Ok(())
    }

    /// Bridges a committed external mailbox fact to an already-running worker.
    /// Callers must not invoke this until the matching repository transaction
    /// commits because a `WorkerHandle` delivery cannot be rolled back.
    pub fn deliver_committed_user_instruction(
        &mut self,
        recipient: &TaskId,
        message_id: &super::task::MessageId,
    ) -> Result<(), SupervisorError> {
        let body = self
            .records
            .get(recipient)
            .ok_or_else(|| SupervisorError::TaskNotFound(recipient.clone()))?
            .mailbox
            .user_instruction(message_id)
            .ok_or_else(|| {
                SupervisorError::Validation("committed user instruction does not exist".into())
            })?;
        if let Some(worker) = self
            .records
            .get(recipient)
            .and_then(|record| record.worker.as_ref())
        {
            worker.deliver_worker_message(WorkerMessage {
                id: message_id.clone(),
                body,
            });
        }
        self.notify_update();
        Ok(())
    }

    /// Delivers the daemon's text-only control message through the same
    /// adjacency and terminal-state checks as the model-facing tool.
    pub fn send_user_message(
        &mut self,
        sender: &TaskId,
        recipient: TaskId,
        message: String,
    ) -> Result<(), MessageDeliveryError> {
        self.send_message(
            sender,
            MailboxMessageDraft::new(
                sender.clone(),
                recipient.clone(),
                MessageKind::UserInstruction(UserInstruction(message)),
                None,
            ),
        )
    }

    /// Authenticates daemon-worker IPC before applying the ordinary adjacency
    /// rules. UI clients never receive this random per-worker capability.
    pub fn can_use_worker_capability(
        &self,
        task: &TaskId,
        capability: &str,
    ) -> Result<(), MessageDeliveryError> {
        let record = self
            .records
            .get(task)
            .ok_or(MessageDeliveryError::SenderNotFound)?;
        if record
            .worker_message_capability
            .as_deref()
            .is_none_or(|expected| expected != capability)
        {
            return Err(MessageDeliveryError::SenderNotFound);
        }
        if record.task.state().is_terminal() {
            return Err(MessageDeliveryError::SenderTerminal);
        }
        Ok(())
    }

    pub fn pause_foreground_task(
        &mut self,
        task_id: &TaskId,
        reason: PauseReason,
    ) -> Result<(), SupervisorError> {
        if self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task
            .state()
            .is_terminal()
        {
            return Err(SupervisorError::InvalidState {
                task_id: Some(task_id.clone()),
                detail: "terminal task cannot be paused".into(),
            });
        }
        if matches!(
            self.records.get(task_id).map(|record| record.task.state()),
            Some(TaskState::Paused(_))
        ) {
            return Ok(());
        }
        let attempt_id = self
            .records
            .get(task_id)
            .expect("task existence was checked above")
            .task
            .active_attempt_id()
            .clone();
        self.reduce_task(task_id, TaskEvent::PauseRequested { attempt_id, reason })?;
        self.notify_update();
        Ok(())
    }
    pub fn send_worker_message(
        &mut self,
        sender: &TaskId,
        capability: &str,
        recipient: TaskId,
        message: String,
    ) -> Result<(), MessageDeliveryError> {
        self.can_send_worker_message(sender, capability, &recipient)?;
        self.send_user_message(sender, recipient, message)
    }

    pub fn can_send_worker_message(
        &self,
        sender: &TaskId,
        capability: &str,
        recipient: &TaskId,
    ) -> Result<(), MessageDeliveryError> {
        self.can_use_worker_capability(sender, capability)?;
        let sender_task = &self
            .records
            .get(sender)
            .ok_or(MessageDeliveryError::SenderNotFound)?
            .task;
        let recipient_task = &self
            .records
            .get(recipient)
            .ok_or(MessageDeliveryError::RecipientNotFound)?
            .task;
        // The same rule `deliver_message` follows: an execution's terminal state
        // closes its mailbox, a container's does not. A child reporting to the
        // conversation it belongs to has to keep working after that conversation's
        // last *execution* ended, or a restarted session could never receive the
        // work its own children finished.
        if mailbox_is_closed(recipient_task, &self.closed_containers) {
            return Err(MessageDeliveryError::RecipientTerminal);
        }
        let is_parent = sender_task.parent_id.as_ref() == Some(recipient);
        let is_child = self
            .children_of(sender)
            .iter()
            .any(|child| child == recipient);
        if !is_parent && !is_child {
            return Err(MessageDeliveryError::RecipientNotAdjacent);
        }
        Ok(())
    }

    /// User controls may cross the task tree, but may never target a closed
    /// mailbox. What "closed" means follows the role, exactly as it does for
    /// agent-to-agent delivery: an `Execution`'s terminal state ends it, a
    /// `SessionContainer`'s does not -- otherwise a restarted session that still
    /// carries its last execution's `stalled` outcome could never be told to
    /// continue, and the user would have no way back in.
    ///
    /// The persisted sender is `None`, preserving the external actor.
    pub fn send_user_override(
        &mut self,
        recipient: TaskId,
        message: String,
    ) -> Result<(), MessageDeliveryError> {
        self.send_user_override_with_id(super::task::MessageId::new(), recipient, message)
    }

    /// Delivers a persisted external override under its durable mailbox ID.
    pub fn send_user_override_with_id(
        &mut self,
        message_id: super::task::MessageId,
        recipient: TaskId,
        message: String,
    ) -> Result<(), MessageDeliveryError> {
        self.can_accept_user_override(&recipient)?;
        let receipt = self
            .records
            .get_mut(&recipient)
            .expect("task mailbox is created with task")
            .mailbox
            .push(MailboxMessageDraft::user_override_with_id(
                message_id,
                recipient.clone(),
                message.clone(),
            ));
        if let Some(worker) = self
            .records
            .get(&recipient)
            .and_then(|record| record.worker.as_ref())
        {
            worker.deliver_worker_message(WorkerMessage {
                id: receipt.message_id.clone(),
                body: message,
            });
        }
        self.notify_update();
        Ok(())
    }

    pub fn can_accept_user_override(&self, recipient: &TaskId) -> Result<(), MessageDeliveryError> {
        let recipient_task = &self
            .records
            .get(recipient)
            .ok_or(MessageDeliveryError::RecipientNotFound)?
            .task;
        if mailbox_is_closed(recipient_task, &self.closed_containers) {
            return Err(MessageDeliveryError::RecipientTerminal);
        }
        Ok(())
    }

    /// Removes a task that was created in memory but never committed to the
    /// repository.
    ///
    /// The spawn path builds the child in the supervisor first and persists it
    /// second, so a refused commit leaves a task that no row describes. Leaving it
    /// would be worse than a leak: it is enumerable, so a later release would try to
    /// stop work that was never admitted, and a caller could address it. This is the
    /// inverse of `spawn_with_objective` and touches nothing durable.
    ///
    /// Only a task with no worker and no committed children may be abandoned; those
    /// invariants are asserted rather than assumed, because abandoning a live task
    /// would strand its worker outside every enumerable set.
    pub fn abandon_uncommitted_task(&mut self, task_id: &TaskId) -> Result<(), SupervisorError> {
        if !self.records.contains_key(task_id) {
            return Ok(());
        }
        if self.has_worker(task_id) {
            return Err(SupervisorError::InvalidState {
                task_id: Some(task_id.clone()),
                detail: "a task with a worker cannot be abandoned".into(),
            });
        }
        let has_children = self
            .records
            .get(task_id)
            .is_some_and(|record| !record.children.is_empty());
        if has_children {
            return Err(SupervisorError::InvalidState {
                task_id: Some(task_id.clone()),
                detail: "a task with children cannot be abandoned".into(),
            });
        }
        if let Some(record) = self.records.remove(task_id) {
            let parent_id = record.task.parent_id.unwrap_or_else(|| task_id.clone());
            if let Some(parent) = self.records.get_mut(&parent_id) {
                parent.children.retain(|child| child != task_id);
            }
        }
        self.notify_update();
        Ok(())
    }

    /// Fails a task and returns every id whose state changed: the failed task
    /// plus any descendants the parent-terminal cascade cancelled. Callers that
    /// persist or release leases (the runtime coordinator) must consume the id
    /// list rather than discard it.
    pub fn fail_task(
        &mut self,
        task_id: &TaskId,
        message: impl Into<String>,
    ) -> Result<Vec<TaskId>, SupervisorError> {
        let attempt_id = self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task
            .active_attempt_id()
            .clone();
        self.reduce_task(
            task_id,
            TaskEvent::WorkerFailed {
                attempt_id,
                failure: TaskFailure::new(message),
            },
        )
    }

    pub fn stall_task(
        &mut self,
        task_id: &TaskId,
        evidence: WatchdogEvidence,
    ) -> Result<Vec<TaskId>, SupervisorError> {
        self.reduce_watchdog_event(task_id, |attempt_id| TaskEvent::WatchdogStalled {
            attempt_id,
            evidence,
        })
    }

    pub fn timeout_task(
        &mut self,
        task_id: &TaskId,
        kind: TimeoutKind,
    ) -> Result<Vec<TaskId>, SupervisorError> {
        self.reduce_watchdog_event(task_id, |attempt_id| TaskEvent::WatchdogTimedOut {
            attempt_id,
            kind,
        })
    }

    pub fn exhaust_task_budget(
        &mut self,
        task_id: &TaskId,
        kind: BudgetKind,
    ) -> Result<Vec<TaskId>, SupervisorError> {
        self.reduce_watchdog_event(task_id, |attempt_id| TaskEvent::WatchdogBudgetExhausted {
            attempt_id,
            kind,
        })
    }

    /// Returns every id whose state changed (the watchdog-terminal task plus any
    /// cascade victims), so the runtime coordinator persists and releases each.
    /// `reduce_task` already notifies, so no extra notification is issued here.
    fn reduce_watchdog_event(
        &mut self,
        task_id: &TaskId,
        event: impl FnOnce(AttemptId) -> TaskEvent,
    ) -> Result<Vec<TaskId>, SupervisorError> {
        if let Some(worker) = self
            .records
            .get(task_id)
            .and_then(|record| record.worker.as_ref())
        {
            worker.cancel();
        }
        let attempt_id = self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task
            .active_attempt_id()
            .clone();
        self.reduce_task(task_id, event(attempt_id))
    }

    pub fn start_task(&mut self, task_id: &TaskId) -> Result<(), SupervisorError> {
        let task = &self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task;
        if task.role() == TaskRole::SessionContainer {
            return Err(SupervisorError::InvalidState {
                task_id: Some(task_id.clone()),
                detail: "a session container does not run as a worker".into(),
            });
        }
        let attempt_id = task.active_attempt_id().clone();
        self.reduce_task(task_id, TaskEvent::AdmissionGranted { attempt_id })?;
        self.notify_update();
        Ok(())
    }

    /// Admits a session container for its current turn.
    ///
    /// The container has no worker to start, so [`Self::start_task`] must keep
    /// refusing it; but its row still records "the first turn began", and the
    /// in-memory task must agree with that row or the next hydration would read
    /// two different states. This performs only the reducer transition.
    pub fn admit_session_container(&mut self, task_id: &TaskId) -> Result<(), SupervisorError> {
        let task = &self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task;
        if task.role() != TaskRole::SessionContainer {
            return Err(SupervisorError::InvalidState {
                task_id: Some(task_id.clone()),
                detail: "only a session container is admitted without a worker".into(),
            });
        }
        let attempt_id = task.active_attempt_id().clone();
        self.reduce_task(task_id, TaskEvent::AdmissionGranted { attempt_id })?;
        self.notify_update();
        Ok(())
    }

    /// Places a running task in its reducer-owned permission wait state.
    pub fn request_permission(
        &mut self,
        task_id: &TaskId,
        request: PermissionRequestId,
    ) -> Result<AttemptId, SupervisorError> {
        let attempt_id = self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task
            .active_attempt_id()
            .clone();
        self.reduce_task(
            task_id,
            TaskEvent::PermissionRequested {
                attempt_id: attempt_id.clone(),
                request,
            },
        )?;
        self.notify_update();
        Ok(attempt_id)
    }

    /// Applies an immutable permission decision through the same task reducer
    /// used by workers, so an external control surface cannot invent state.
    pub fn resolve_permission(
        &mut self,
        task_id: &TaskId,
        request: PermissionRequestId,
        decision: PermissionDecision,
    ) -> Result<AttemptId, SupervisorError> {
        let attempt_id = self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task
            .active_attempt_id()
            .clone();
        self.reduce_task(
            task_id,
            TaskEvent::PermissionResolved {
                attempt_id: attempt_id.clone(),
                request,
                decision,
            },
        )?;
        self.notify_update();
        Ok(attempt_id)
    }

    /// Records a recovery conflict as a settled `Blocked` state.
    ///
    /// `Blocked` is a settled terminal, so the reduction can cascade live
    /// descendants. The returned id list (the task first, then any cascade
    /// victims) is the only report those victims will ever produce — the
    /// reconciler skips tasks it already finds terminal — so every caller that
    /// owns a repository must persist and release them.
    pub fn record_recovery_conflict(
        &mut self,
        task_id: &TaskId,
        message: impl Into<String>,
    ) -> Result<Vec<TaskId>, SupervisorError> {
        if matches!(
            self.task(task_id).map(AgentTask::state),
            Some(TaskState::Queued)
        ) {
            self.start_task(task_id)?;
        }
        let attempt_id = self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task
            .active_attempt_id()
            .clone();
        let affected = self.reduce_task(
            task_id,
            TaskEvent::RecoveryConflict {
                attempt_id,
                reason: BlockReason(format!("recovery_conflict: {}", message.into())),
            },
        )?;
        self.notify_update();
        Ok(affected)
    }

    /// Creates a fresh attempt only after a terminal outcome, preserving the
    /// prior attempt's evidence for later user inspection.
    pub fn retry_task(
        &mut self,
        task_id: &TaskId,
    ) -> Result<super::task::TaskAttempt, SupervisorError> {
        let task = &self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task;
        if task.role() == TaskRole::SessionContainer {
            // Re-delegation is a fresh binding/turn, never a re-run of the old
            // execution and never a new worker attempt.
            return Err(SupervisorError::InvalidState {
                task_id: Some(task_id.clone()),
                detail: "a session container is refreshed by a new turn, not a retry".into(),
            });
        }
        if !task.state().is_terminal() {
            return Err(SupervisorError::InvalidState {
                task_id: Some(task_id.clone()),
                detail: "retry requires a terminal task state".into(),
            });
        }
        // A cancelled worker may still have a handle until its asynchronous
        // event is reconciled; a successor attempt must not inherit it.
        if let Some(record) = self.records.get_mut(task_id) {
            record.worker = None;
            record.worker_message_capability = None;
        }
        let attempt_id = self
            .records
            .get(task_id)
            .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?
            .task
            .active_attempt_id()
            .clone();
        let (_affected, transition) = self
            .reduce_task_returning_transition(task_id, TaskEvent::RetryRequested { attempt_id })?;
        // `RetryRequested` installs the successor as the active attempt; read it
        // from the reducer's transition so the invariant is typed, not implied.
        let next = transition
            .new_attempt
            .expect("retry creates a successor attempt");
        self.notify_update();
        Ok(next)
    }

    pub fn resume_recovery_task(
        &mut self,
        task_id: &TaskId,
    ) -> Result<super::task::TaskAttempt, SupervisorError> {
        if !matches!(
            self.task(task_id).map(|task| task.state()),
            Some(TaskState::RecoveryRequired(_))
        ) {
            return Err(SupervisorError::InvalidState {
                task_id: Some(task_id.clone()),
                detail: "recovery resume requires a recovery-required task".into(),
            });
        }
        self.retry_task(task_id)
    }

    /// After `task_id` has been reduced, enforce the tree invariant: a task in a
    /// settled terminal state must not leave live descendants behind. Returns only
    /// ids whose state actually changed, so callers persist exactly what moved.
    fn settle_terminal(&mut self, task_id: &TaskId) -> Vec<TaskId> {
        let Some(state) = self
            .records
            .get(task_id)
            .map(|record| record.task.state().clone())
        else {
            return Vec::new();
        };
        // A container's state is a historical execution result. Cascading on it
        // would kill children that the *open* session still owns — exactly the
        // behaviour this feature removes. Explicit close cancels the subtree
        // instead (`close_session_container`).
        if self
            .records
            .get(task_id)
            .is_some_and(|record| record.task.role() == TaskRole::SessionContainer)
        {
            return Vec::new();
        }
        if classify_terminal(&state) != TerminalKind::Settled {
            return Vec::new();
        }
        if matches!(state, TaskState::Completed | TaskState::CompletedNoChanges) {
            let live: Vec<TaskId> = self
                .collect_subtree(task_id)
                .into_iter()
                .filter(|id| {
                    self.records.get(id).is_some_and(|record| {
                        classify_terminal(record.task.state()) == TerminalKind::NonTerminal
                    })
                })
                .collect();
            if !live.is_empty() {
                tracing::warn!(
                    ?task_id,
                    live_children = live.len(),
                    "task reached a successful terminal state while live descendants remained; cascading cancellation"
                );
            }
        }
        let mut changed = Vec::new();
        for id in self.collect_subtree(task_id) {
            if id == *task_id {
                continue;
            }
            // A single record borrow keeps `task` and `worker` available
            // together, so cancellation only happens for a live task.
            let Some(record) = self.records.get_mut(&id) else {
                continue;
            };
            let task = &mut record.task;
            if classify_terminal(task.state()) != TerminalKind::NonTerminal {
                continue;
            }
            if let Some(worker) = record.worker.as_ref() {
                worker.cancel();
            }
            let attempt_id = task.active_attempt_id().clone();
            let cancel_state = task.state().clone();
            if task
                .reduce(
                    TaskEvent::CancelRequested {
                        attempt_id,
                        reason: CancelReason("parent reached a terminal state".into()),
                    },
                    chrono::Utc::now(),
                )
                .is_ok()
            {
                changed.push(id);
            } else {
                // Never skip silently (`留痕而非静默`): a rejected cancellation
                // leaves a live child under a settled parent with no other
                // trace. `can_transition_to` currently permits `Cancelled` from
                // every non-terminal state, so this is defensive, but it must
                // still be visible if a future state has no legal edge here.
                tracing::warn!(
                    task_id = ?id,
                    state = task_state_label(&cancel_state),
                    "live descendant of a settled parent rejected cancellation; it remains live with no trace"
                );
            }
        }
        if !changed.is_empty() {
            self.notify_update();
        }
        changed
    }

    fn collect_subtree(&self, task_id: &TaskId) -> Vec<TaskId> {
        let mut out = Vec::new();
        self.collect_subtree_into(task_id, &mut out);
        out
    }

    fn collect_subtree_into(&self, task_id: &TaskId, out: &mut Vec<TaskId>) {
        out.push(task_id.clone());
        for child in self.children_of(task_id) {
            self.collect_subtree_into(child, out);
        }
    }

    /// The single entry point every state-changing reduce must go through. It
    /// performs the reduction, then enforces the parent-terminal cascade. Returns
    /// every task id whose state changed (the reduced task plus any cascade
    /// victims), so the runtime coordinator can persist and release each one.
    ///
    /// `RecoveryRequired` is deliberately excluded from the cascade: it is
    /// terminal for bookkeeping but *parked and resumable*, so cancelling its
    /// descendants would destroy children a resumed attempt still needs.
    pub fn reduce_task(
        &mut self,
        task_id: &TaskId,
        event: TaskEvent,
    ) -> Result<Vec<TaskId>, SupervisorError> {
        self.reduce_task_returning_transition(task_id, event)
            .map(|(changed, _transition)| changed)
    }

    /// Same single choke point as [`Self::reduce_task`], but additionally returns
    /// the reducer's [`TransitionResult`]. Callers that need the successor
    /// attempt created by an event must use this: read `TransitionResult::new_attempt`
    /// rather than re-deriving it from `active_attempt()` after the fact, so a
    /// reducer change that stops installing the successor as active cannot
    /// silently hand back the wrong attempt id.
    pub fn reduce_task_returning_transition(
        &mut self,
        task_id: &TaskId,
        event: TaskEvent,
    ) -> Result<(Vec<TaskId>, TransitionResult), SupervisorError> {
        let transition = {
            let record = self
                .records
                .get_mut(task_id)
                .ok_or_else(|| SupervisorError::TaskNotFound(task_id.clone()))?;
            record
                .task
                .reduce(event, chrono::Utc::now())
                .map_err(|error| SupervisorError::InvalidState {
                    task_id: Some(task_id.clone()),
                    detail: error.to_string(),
                })?
        };
        let mut changed = vec![task_id.clone()];
        changed.extend(self.settle_terminal(task_id));
        self.notify_update();
        Ok((changed, transition))
    }
}

/// Whether a state should trigger the parent-terminal cascade. Deliberately
/// narrower than `TaskState::is_terminal`: `RecoveryRequired` is terminal for
/// bookkeeping but is a *parked, resumable* state, so cascading on it would
/// kill children the parent could still need after a resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKind {
    NonTerminal,
    Settled,
    RecoveryRequired,
}

/// Whether a recipient's mailbox is closed to new messages.
///
/// One rule for every delivery path, senders and recipients alike: only an
/// `Execution`'s terminal state closes a mailbox. A container's state describes its
/// last execution, and an explicitly closed container is that tombstone -- never
/// the historical state.
///
/// A container never executes, so reading its `TaskState` as "this conversation is
/// over" is the execution rule misapplied to a role it does not describe. Only the
/// close tombstone ends a conversation, so a live session may still message its own
/// children after a turn that ended in a terminal label.
fn mailbox_is_closed(
    task: &AgentTask,
    closed_containers: &std::collections::HashSet<TaskId>,
) -> bool {
    match task.role() {
        TaskRole::Execution => task.state().is_terminal(),
        TaskRole::SessionContainer => closed_containers.contains(&task.id),
    }
}

/// The single rule for "this task may not spawn because its execution ended".
///
/// A settled `Execution` is finished; a `SessionContainer` is not, however its
/// last execution went. Keeping this in one function is what makes the store
/// pre-check and this authoritative check agree instead of drifting.
pub fn execution_is_settled(task: &AgentTask) -> bool {
    task.role() == TaskRole::Execution && classify_terminal(task.state()) == TerminalKind::Settled
}

pub fn classify_terminal(state: &TaskState) -> TerminalKind {
    match state {
        TaskState::Completed
        | TaskState::CompletedNoChanges
        | TaskState::Blocked(_)
        | TaskState::Stalled(_)
        | TaskState::TimedOut(_)
        | TaskState::BudgetExhausted(_)
        | TaskState::Failed(_)
        | TaskState::Cancelled(_) => TerminalKind::Settled,
        TaskState::RecoveryRequired(_) => TerminalKind::RecoveryRequired,
        _ => TerminalKind::NonTerminal,
    }
}

fn task_state_label(state: &TaskState) -> &'static str {
    match state {
        TaskState::Queued => "queued",
        TaskState::Running => "running",
        TaskState::WaitingForResource(_) => "waiting_for_resource",
        TaskState::WaitingForPermission(_) => "waiting_for_permission",
        TaskState::WaitingForChildren(_) => "waiting_for_children",
        TaskState::Paused(_) => "paused",
        TaskState::Completed => "completed",
        TaskState::CompletedNoChanges => "completed_no_changes",
        TaskState::Blocked(_) => "blocked",
        TaskState::Stalled(_) => "stalled",
        TaskState::TimedOut(_) => "timed_out",
        TaskState::BudgetExhausted(_) => "budget_exhausted",
        TaskState::Failed(_) => "failed",
        TaskState::Cancelled(_) => "cancelled",
        TaskState::RecoveryRequired(_) => "recovery_required",
    }
}

// This focused test intentionally sits beside the provider-turn routing API.
#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod provider_turn_priority_tests {
    use super::*;
    use crate::subagent::task::{
        DeliveryReport, PermissionDecision, PermissionRequestId, WorkspaceLeaseId,
    };

    #[test]
    fn spawn_request_carries_the_parents_workdir() {
        let mut supervisor = AgentSupervisor::new(RootSessionId::new());
        let root = supervisor.root_task_id().clone();
        let child = supervisor
            .spawn_with_objective(
                root,
                SpawnRequest::new(
                    "implement".into(),
                    ChildWriteMode::Coding,
                    Some(PathBuf::from("/tmp/yi-agent-impl")),
                ),
            )
            .unwrap();

        assert_eq!(
            supervisor.spawn_workdir(&child),
            Some(PathBuf::from("/tmp/yi-agent-impl"))
        );
    }

    #[test]
    fn parent_routes_pending_high_priority_mail_to_the_coordination_reserve() {
        let mut supervisor = AgentSupervisor::new(RootSessionId::new());
        let root = supervisor.root_task_id().clone();
        let child = supervisor.spawn(root.clone()).unwrap();

        assert_eq!(
            supervisor.provider_turn_admission_priority(&root),
            AdmissionPriority::Normal
        );
        supervisor
            .send_message(
                &child,
                MailboxMessageDraft::new(
                    child.clone(),
                    root.clone(),
                    MessageKind::Blocked(BlockReason("needs a parent decision".into())),
                    None,
                ),
            )
            .unwrap();

        assert_eq!(
            supervisor.provider_turn_admission_priority(&root),
            AdmissionPriority::High
        );
    }

    #[test]
    fn permission_resolution_is_reduced_by_the_owning_supervisor() {
        let mut supervisor = AgentSupervisor::new(RootSessionId::new());
        let root = supervisor.root_task_id().clone();
        let request = PermissionRequestId::new();
        supervisor.start_task(&root).unwrap();

        supervisor
            .request_permission(&root, request.clone())
            .unwrap();
        assert_eq!(
            supervisor.task(&root).unwrap().state(),
            &TaskState::WaitingForPermission(request.clone())
        );

        supervisor
            .resolve_permission(&root, request, PermissionDecision::Allow)
            .unwrap();
        assert_eq!(supervisor.task(&root).unwrap().state(), &TaskState::Queued);
    }

    #[test]
    fn worker_delivery_transitions_a_child_straight_to_completed() {
        let (supervisor, _parent, child, delivery) = delivered_child();

        assert_eq!(
            supervisor.task(&child).unwrap().state(),
            &TaskState::Completed,
            "a delivered child is terminal on delivery, with no review wait"
        );
        assert_eq!(
            supervisor.task(&child).unwrap().active_attempt().delivery,
            Some(delivery),
            "the attempt keeps the delivery so the parent can read the commit"
        );
    }

    fn delivered_child() -> (AgentSupervisor, TaskId, TaskId, DeliveryReport) {
        let mut supervisor = AgentSupervisor::new(RootSessionId::new());
        let parent = supervisor.root_task_id().clone();
        let child = supervisor.spawn(parent.clone()).unwrap();
        let workspace = WorkspaceLeaseId::new();
        supervisor.records.get_mut(&child).unwrap().task.workspace = Some(workspace.clone());
        supervisor.start_task(&child).unwrap();
        let handle = WorkerHandle::new(tokio_util::sync::CancellationToken::new());
        supervisor.records.get_mut(&child).unwrap().worker = Some(handle.clone());
        let delivery = DeliveryReport::coding("deadbeef", "main", workspace, "checks passed");
        handle.report_delivery(delivery.clone());
        supervisor.reconcile_worker_events().unwrap();
        (supervisor, parent, child, delivery)
    }
}

#[cfg(test)]
mod state_label_inverse_tests {
    use super::*;
    use crate::subagent::task::WaitSelector;

    /// `task_state_label` 与 `TaskState::from_state_label` 必须互为逆运算：
    /// 否则 runtime 的预检会用一个库能存的标签喂给一个不认识它的解析器。
    #[test]
    fn supervisor_labels_round_trip_through_from_state_label() {
        let states = vec![
            TaskState::Queued,
            TaskState::Running,
            TaskState::WaitingForChildren(WaitSelector::AnyChild),
            TaskState::Paused(PauseReason("p".into())),
            TaskState::Completed,
            TaskState::CompletedNoChanges,
            TaskState::Blocked(BlockReason("b".into())),
            TaskState::TimedOut(TimeoutKind::WallClock),
            TaskState::BudgetExhausted(BudgetKind::Turns),
            TaskState::Failed(TaskFailure::new("f")),
            TaskState::Cancelled(CancelReason("c".into())),
            TaskState::RecoveryRequired(RecoveryEvidence("r".into())),
        ];
        for state in states {
            let label = task_state_label(&state);
            let parsed = TaskState::from_state_label(label)
                .unwrap_or_else(|| panic!("{label} must parse back"));
            assert_eq!(
                task_state_label(&parsed),
                label,
                "round trip changed the label for {label}"
            );
            assert_eq!(
                classify_terminal(&parsed),
                classify_terminal(&state),
                "round trip changed the terminal kind for {label}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    #[test]
    fn session_delegation_lifecycle_old_terminal_is_not_container_admission() {
        let (session, root, attempt) = (RootSessionId::new(), TaskId::new(), AttemptId::new());
        let mut historical = AgentTask::hydrated_review_task(
            session,
            root.clone(),
            None,
            super::super::task::TaskDepth::Root,
            attempt.clone(),
            1,
            TaskState::Failed(TaskFailure::new("old failure")),
        );
        historical
            .hydrate_session_role(TaskRole::SessionContainer)
            .unwrap();
        let mut supervisor =
            AgentSupervisor::from_hydrated_review_root(historical, "old objective".into());
        let child = supervisor.spawn(root.clone()).unwrap();
        assert_eq!(supervisor.task(&child).unwrap().role(), TaskRole::Execution);
        assert_eq!(
            supervisor.task(&root).unwrap().active_attempt_id(),
            &attempt
        );
        assert!(matches!(
            supervisor.task(&root).unwrap().state(),
            TaskState::Failed(_)
        ));
        supervisor.close_session_container().unwrap();
        assert!(supervisor.spawn(root).is_err());
    }

    #[test]
    fn session_delegation_lifecycle_execution_stays_settled() {
        for (label, state) in settled_states() {
            let mut task = AgentTask::hydrated_review_task(
                RootSessionId::new(),
                TaskId::new(),
                None,
                super::super::task::TaskDepth::Root,
                AttemptId::new(),
                1,
                state.clone(),
            );
            let mut supervisor =
                AgentSupervisor::from_hydrated_review_root(task.clone(), "objective".into());
            assert!(
                supervisor.spawn(supervisor.root_task_id().clone()).is_err(),
                "execution in {label} must not spawn"
            );

            task.hydrate_session_role(TaskRole::SessionContainer)
                .unwrap();
            let mut container =
                AgentSupervisor::from_hydrated_review_root(task, "objective".into());
            let root = container.root_task_id().clone();
            let child = container
                .spawn(root.clone())
                .unwrap_or_else(|error| panic!("container in {label} must spawn: {error:?}"));
            assert_eq!(
                container.task(&child).unwrap().role(),
                TaskRole::Execution,
                "a container's child is always an execution"
            );
            // The historical outcome is preserved, not rewritten.
            assert_eq!(container.task(&root).unwrap().state(), &state);
        }
    }

    #[test]
    fn session_delegation_lifecycle_container_close_cascades_and_is_idempotent() {
        let mut supervisor = AgentSupervisor::new_session_container(RootSessionId::new());
        let root = supervisor.root_task_id().clone();
        assert_eq!(
            supervisor.task(&root).unwrap().role(),
            TaskRole::SessionContainer
        );
        let child = supervisor.spawn(root.clone()).unwrap();
        supervisor.start_task(&child).unwrap();

        let cancelled = supervisor.close_session_container().unwrap();
        assert_eq!(cancelled, vec![child.clone()]);
        assert!(matches!(
            supervisor.task(&child).unwrap().state(),
            TaskState::Cancelled(_)
        ));
        assert!(supervisor.session_container_closed());
        assert_eq!(
            supervisor.close_session_container().unwrap(),
            Vec::<TaskId>::new()
        );
        assert!(supervisor.spawn(root.clone()).is_err());

        // A delivery to a closed container is refused; the mailbox does not
        // become a back door around the tombstone.
        let draft = MailboxMessageDraft::new(
            child.clone(),
            root.clone(),
            MessageKind::UserInstruction(UserInstruction("late work".into())),
            None,
        );
        assert_eq!(
            supervisor
                .deliver_message(&child, draft, false)
                .unwrap_err(),
            MessageDeliveryError::RecipientTerminal
        );
    }

    /// A container whose history says `completed` still SENDS to its own child.
    ///
    /// The mirror of [`Self::session_delegation_lifecycle_terminal_container_regains_its_children`].
    /// A container never runs a worker, so its `TaskState` is only a record of the
    /// last *execution*; reading it as "this conversation is over" is the execution
    /// rule misapplied to a role it does not describe. That is what made a live
    /// session unable to message the children it owns after any turn that ended in a
    /// terminal label.
    #[test]
    fn session_delegation_lifecycle_terminal_container_still_sends_to_its_child() {
        let (mut supervisor, root, child) = completed_container_with_child();
        let draft = MailboxMessageDraft::new(
            root.clone(),
            child.clone(),
            MessageKind::UserInstruction(UserInstruction("keep going".into())),
            None,
        );

        supervisor
            .deliver_message(&root, draft, true)
            .unwrap_or_else(|error| {
                panic!("a completed-but-open container must still message its child: {error:?}")
            });
    }

    /// Closing the container is what ends it, and it must still refuse the sender.
    ///
    /// The exemption above is the role plus the absent tombstone, never a blanket
    /// "containers may always send": a closed conversation must not reach the
    /// children the close just cancelled.
    #[test]
    fn session_delegation_lifecycle_closed_container_cannot_send() {
        let (mut supervisor, root, child) = completed_container_with_child();
        supervisor.close_session_container().unwrap();
        let draft = MailboxMessageDraft::new(
            root.clone(),
            child.clone(),
            MessageKind::UserInstruction(UserInstruction("late work".into())),
            None,
        );

        assert_eq!(
            supervisor.deliver_message(&root, draft, true).unwrap_err(),
            MessageDeliveryError::SenderTerminal
        );
    }

    /// A root hydrated with a historical terminal state, still open, owning one child.
    fn completed_container_with_child() -> (AgentSupervisor, TaskId, TaskId) {
        let session = RootSessionId::new();
        let root = TaskId::new();
        let mut historical = AgentTask::hydrated_review_task(
            session,
            root.clone(),
            None,
            super::super::task::TaskDepth::Root,
            AttemptId::new(),
            1,
            TaskState::Completed,
        );
        historical
            .hydrate_session_role(TaskRole::SessionContainer)
            .unwrap();
        let mut supervisor =
            AgentSupervisor::from_hydrated_review_root(historical, "restarted".into());
        let child = supervisor.spawn(root.clone()).unwrap();
        (supervisor, root, child)
    }

    /// A container whose history says `completed` still takes reports from its own
    /// child, on the worker-capability path as well as the mailbox path.
    ///
    /// `state().is_terminal()` is the *execution* rule. Applying it to a container
    /// is what makes a restarted session unable to hear the children it spawned:
    /// the persisted container row carries the last execution's outcome forever,
    /// so every later report is refused as `RecipientTerminal`.
    #[test]
    fn session_delegation_lifecycle_terminal_container_regains_its_children() {
        let result = (RootSessionId::new(), TaskId::new(), AttemptId::new());
        let (session, root, attempt) = result;
        let historical = AgentTask::hydrated_review_task(
            session,
            root.clone(),
            None,
            super::super::task::TaskDepth::Root,
            attempt,
            1,
            TaskState::Completed,
        );
        let mut historical = historical;
        historical
            .hydrate_session_role(TaskRole::SessionContainer)
            .unwrap();
        let mut supervisor =
            AgentSupervisor::from_hydrated_review_root(historical, "restarted".into());
        let child = supervisor.spawn(root.clone()).unwrap();
        let capability = "worker-capability-of-the-child".to_string();
        supervisor
            .records
            .get_mut(&child)
            .unwrap()
            .worker_message_capability = Some(capability.clone());

        assert!(
            supervisor
                .can_send_worker_message(&child, &capability, &root)
                .is_ok(),
            "a completed container must still accept its child's report"
        );

        // The exemption is the role plus the tombstone, never the shape of the
        // mailbox call: closing the container is what closes it, and the historical
        // `completed` state is untouched by that.
        supervisor.close_session_container().unwrap();
        let closed = supervisor.task(&root).unwrap();
        assert!(
            mailbox_is_closed(closed, &supervisor.closed_containers),
            "closing the container must close the mailbox even though its persisted \
             state stays `completed`"
        );
        assert_eq!(closed.state(), &TaskState::Completed);
    }

    /// The user's own way back in follows the same role rule as agent delivery.
    ///
    /// A kanban session that comes back as `stalled` (or `completed`, or `failed`)
    /// is still a conversation: the user must be able to type the next instruction,
    /// and that instruction is what restarts the work. Judging it by the historical
    /// state strands the session with no reachable recovery path.
    #[test]
    fn session_delegation_lifecycle_user_override_reaches_a_settled_container() {
        for (label, state) in settled_states() {
            let mut root = AgentTask::hydrated_review_task(
                RootSessionId::new(),
                TaskId::new(),
                None,
                super::super::task::TaskDepth::Root,
                AttemptId::new(),
                1,
                state,
            );
            let root_id = root.id.clone();
            root.hydrate_session_role(TaskRole::SessionContainer)
                .unwrap();
            let mut supervisor =
                AgentSupervisor::from_hydrated_review_root(root, "objective".into());

            supervisor
                .send_user_override(root_id.clone(), "continue from here".into())
                .unwrap_or_else(|error| {
                    panic!("a {label} container must accept a user override: {error:?}")
                });

            // Closing is the only thing that closes it.
            supervisor.close_session_container().unwrap();
            assert_eq!(
                supervisor.can_accept_user_override(&root_id).unwrap_err(),
                MessageDeliveryError::RecipientTerminal,
                "a closed container in {label} must refuse"
            );
        }
    }

    fn settled_states() -> Vec<(&'static str, TaskState)> {
        vec![
            ("completed", TaskState::Completed),
            ("completed_no_changes", TaskState::CompletedNoChanges),
            ("blocked", TaskState::Blocked(BlockReason("blocked".into()))),
            (
                "stalled",
                TaskState::Stalled(WatchdogEvidence {
                    last_meaningful_event_id: None,
                    last_meaningful_at: chrono::Utc::now(),
                    elapsed_secs: 309,
                    current_wait: None,
                }),
            ),
            ("timed_out", TaskState::TimedOut(TimeoutKind::WallClock)),
            (
                "budget_exhausted",
                TaskState::BudgetExhausted(BudgetKind::Tokens),
            ),
            ("failed", TaskState::Failed(TaskFailure::new("failed"))),
            (
                "cancelled",
                TaskState::Cancelled(CancelReason("cancelled".into())),
            ),
        ]
    }

    #[test]
    fn set_workdir_binds_a_directory_to_the_root() {
        let session = RootSessionId::new();
        let mut supervisor = AgentSupervisor::new_with_objective(session, "objective".into());
        let root = supervisor.root_task_id().clone();
        assert_eq!(
            supervisor.spawn_workdir(&root),
            None,
            "a root starts with no workdir"
        );

        supervisor
            .set_workdir(&root, PathBuf::from("/tmp/example-worktree"))
            .unwrap();

        assert_eq!(
            supervisor.spawn_workdir(&root),
            Some(PathBuf::from("/tmp/example-worktree"))
        );
    }

    #[test]
    fn set_workdir_rejects_an_unknown_task() {
        let session = RootSessionId::new();
        let mut supervisor = AgentSupervisor::new_with_objective(session, "objective".into());
        let unknown = TaskId::new();
        let error = supervisor
            .set_workdir(&unknown, PathBuf::from("/tmp/example-worktree"))
            .unwrap_err();
        assert!(
            matches!(error, SupervisorError::TaskNotFound(ref id) if id == &unknown),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn record_recovery_conflict_reports_the_cascaded_live_child() {
        let mut supervisor = AgentSupervisor::new(RootSessionId::new());
        let parent = supervisor.root_task_id().clone();
        let child = supervisor.spawn(parent.clone()).unwrap();
        supervisor.start_task(&child).unwrap();

        let affected = supervisor
            .record_recovery_conflict(&parent, "git head moved")
            .unwrap();

        assert_eq!(
            supervisor.task(&parent).unwrap().state(),
            &TaskState::Blocked(BlockReason("recovery_conflict: git head moved".into()))
        );
        assert!(
            affected.contains(&parent),
            "the reduced task is always reported first"
        );
        assert!(
            affected.contains(&child),
            "a live descendant cancelled by the settled-parent cascade must be reported"
        );
        assert_eq!(
            supervisor.task(&child).unwrap().state(),
            &TaskState::Cancelled(CancelReason("parent reached a terminal state".into()))
        );
    }

    #[test]
    fn retry_task_never_reports_cascade_victims() {
        // `RetryRequested` moves the task to `Queued` (`start_next_attempt`),
        // which is NonTerminal, so `settle_terminal` cannot fire and the
        // retried task's live children are deliberately left untouched. The
        // parent is parked in `RecoveryRequired` (the one terminal state the
        // cascade excludes) so the retry itself is the only transition at play.
        let mut supervisor = AgentSupervisor::new(RootSessionId::new());
        let parent = supervisor.root_task_id().clone();
        let child = supervisor.spawn(parent.clone()).unwrap();
        supervisor.start_task(&parent).unwrap();
        supervisor.start_task(&child).unwrap();
        let attempt = supervisor
            .task(&parent)
            .unwrap()
            .active_attempt_id()
            .clone();
        supervisor
            .reduce_task(
                &parent,
                TaskEvent::RuntimeInterrupted {
                    attempt_id: attempt.clone(),
                    evidence: RecoveryEvidence("interrupted".into()),
                },
            )
            .unwrap();
        assert_eq!(
            supervisor.task(&child).unwrap().state(),
            &TaskState::Running,
            "a recovery-required parent must not cascade its live children"
        );

        let affected = supervisor
            .reduce_task(
                &parent,
                TaskEvent::RetryRequested {
                    attempt_id: attempt,
                },
            )
            .unwrap();

        assert_eq!(
            affected,
            vec![parent.clone()],
            "a retry reports only the retried task, never cascade victims"
        );
        assert_eq!(
            supervisor.task(&child).unwrap().state(),
            &TaskState::Running,
            "a retried (queued) parent must not cascade its live children"
        );
    }

    #[test]
    fn retry_task_returns_the_installed_successor_attempt() {
        // Pins the typed invariant restored at the reduce choke point:
        // `retry_task` reports exactly the successor `TransitionResult::new_attempt`
        // names, which `start_next_attempt` installs as the active attempt.
        let mut supervisor = AgentSupervisor::new(RootSessionId::new());
        let task = supervisor.root_task_id().clone();
        supervisor.start_task(&task).unwrap();
        let previous = supervisor.task(&task).unwrap().active_attempt_id().clone();
        supervisor.fail_task(&task, "boom").unwrap();

        let next = supervisor.retry_task(&task).unwrap();

        assert_ne!(next.id, previous);
        assert_eq!(next.number, 2);
        assert_eq!(
            supervisor.task(&task).unwrap().active_attempt_id(),
            &next.id,
            "the successor reported by retry_task must be the installed active attempt"
        );
        assert_eq!(supervisor.task(&task).unwrap().state(), &TaskState::Queued);
    }

    #[test]
    fn a_cascade_victim_child_can_be_retried_back_to_queued() {
        // The settled-parent cascade cancels a live child into `Cancelled`.
        // That is a terminal state, and `RetryRequested` accepts any terminal
        // state, so the victim is recoverable rather than a dead end. Pin it:
        // a future terminal-state allowlist on `RetryRequested` would strand
        // every cascade victim with no in-band way back.
        let mut supervisor = AgentSupervisor::new(RootSessionId::new());
        let parent = supervisor.root_task_id().clone();
        let child = supervisor.spawn(parent.clone()).unwrap();
        supervisor.start_task(&child).unwrap();

        supervisor
            .record_recovery_conflict(&parent, "git head moved")
            .unwrap();

        let victim_state = supervisor.task(&child).unwrap().state().clone();
        assert!(
            matches!(victim_state, TaskState::Cancelled(_)),
            "a live descendant of a settled parent is cancelled, got {victim_state:?}"
        );
        assert!(
            victim_state.is_terminal(),
            "the cascade victim must be terminal"
        );

        let successor = supervisor.retry_task(&child).unwrap();

        assert_eq!(
            supervisor.task(&child).unwrap().state(),
            &TaskState::Queued,
            "a cascade victim must be retryable back to `queued`, not a dead end"
        );
        assert_eq!(successor.number, 2);
        assert_eq!(
            supervisor.task(&child).unwrap().active_attempt_id(),
            &successor.id
        );
    }

    #[test]
    fn a_blocked_task_can_be_retried_back_to_queued() {
        // `Blocked` (here, a recovery conflict) is a settled terminal the
        // reducer reaches from `Running`. It must stay reachable by
        // `RetryRequested`; if it ever became a state with no way back, a
        // blocked parent could never resume.
        let mut supervisor = AgentSupervisor::new(RootSessionId::new());
        let task = supervisor.root_task_id().clone();
        supervisor.start_task(&task).unwrap();

        supervisor
            .record_recovery_conflict(&task, "git head moved")
            .unwrap();
        assert!(
            matches!(
                supervisor.task(&task).unwrap().state(),
                TaskState::Blocked(_)
            ),
            "a recovery conflict settles the task in `Blocked`"
        );

        let successor = supervisor.retry_task(&task).unwrap();

        assert_eq!(
            supervisor.task(&task).unwrap().state(),
            &TaskState::Queued,
            "a blocked task must be retryable back to `queued`"
        );
        assert_eq!(successor.number, 2);
    }

    #[test]
    fn supervisor_remembers_fork_messages_per_task() {
        let mut supervisor =
            AgentSupervisor::new_with_objective(RootSessionId::new(), "obj".into());
        let child = supervisor
            .spawn_with_objective(
                supervisor.root_task_id().clone(),
                crate::subagent::worker::SpawnRequest::new(
                    "child".into(),
                    ChildWriteMode::ReadOnly,
                    None,
                ),
            )
            .unwrap();

        supervisor.set_fork_messages(&child, vec![Message::user("inherited")]);
        assert_eq!(supervisor.fork_messages(&child).unwrap().len(), 1);
        assert!(
            supervisor
                .fork_messages(&supervisor.root_task_id().clone())
                .is_none()
        );
    }

    struct CapturingWorkerFactory {
        start: Arc<Mutex<Option<WorkerStart>>>,
    }

    impl AgentWorkerFactory for CapturingWorkerFactory {
        fn start(
            &self,
            request: WorkerStart,
        ) -> futures::future::BoxFuture<
            'static,
            Result<WorkerHandle, crate::subagent::worker::WorkerError>,
        > {
            let handle = WorkerHandle::new(request.cancellation.clone());
            *self.start.lock().unwrap() = Some(request);
            Box::pin(async move { Ok(handle) })
        }
    }

    fn spawn_child(supervisor: &mut AgentSupervisor) -> TaskId {
        supervisor
            .spawn_with_objective(
                supervisor.root_task_id().clone(),
                crate::subagent::worker::SpawnRequest::new(
                    "child".into(),
                    ChildWriteMode::ReadOnly,
                    None,
                ),
            )
            .unwrap()
    }

    #[tokio::test]
    async fn supervisor_forwards_recorded_fork_messages_to_the_worker() {
        let mut supervisor =
            AgentSupervisor::new_with_objective(RootSessionId::new(), "obj".into());
        let child = spawn_child(&mut supervisor);
        supervisor.set_fork_messages(&child, vec![Message::user("parent said")]);

        let captured = Arc::new(Mutex::new(None));
        let factory = CapturingWorkerFactory {
            start: captured.clone(),
        };
        supervisor.start_worker(&factory, &child).await.unwrap();

        let request = captured
            .lock()
            .unwrap()
            .take()
            .expect("the factory received a WorkerStart");
        let seed = request.fork_messages.expect("the fork prefix is forwarded");
        assert_eq!(
            seed.len(),
            2,
            "the recorded history is forwarded unchanged, plus the boundary"
        );
        assert_eq!(
            seed[0],
            Message::user("parent said"),
            "the recorded history must be forwarded verbatim"
        );
        assert!(
            supervisor.fork_messages(&child).is_none(),
            "the one-shot prefix must not be retained once the worker start carries it"
        );
    }

    #[test]
    fn supervisor_takes_fork_messages_exactly_once() {
        let mut supervisor =
            AgentSupervisor::new_with_objective(RootSessionId::new(), "obj".into());
        let child = spawn_child(&mut supervisor);
        supervisor.set_fork_messages(&child, vec![Message::user("inherited")]);

        assert_eq!(
            supervisor.take_fork_messages(&child),
            Some(vec![Message::user("inherited")])
        );
        assert!(supervisor.take_fork_messages(&child).is_none());
        assert!(supervisor.fork_messages(&child).is_none());
    }

    #[test]
    fn extra_roots_are_stored_per_task_and_absent_by_default() {
        let mut supervisor = AgentSupervisor::new(RootSessionId::new());
        let root = supervisor.root_task_id().clone();
        assert_eq!(supervisor.extra_roots(&root), None);
        supervisor.set_extra_roots(&root, vec![PathBuf::from("/tmp/linked")]);
        assert_eq!(
            supervisor.extra_roots(&root),
            Some(vec![PathBuf::from("/tmp/linked")])
        );
    }

    #[tokio::test]
    async fn supervisor_forwards_no_fork_messages_by_default() {
        let mut supervisor =
            AgentSupervisor::new_with_objective(RootSessionId::new(), "obj".into());
        let child = spawn_child(&mut supervisor);

        let captured = Arc::new(Mutex::new(None));
        let factory = CapturingWorkerFactory {
            start: captured.clone(),
        };
        supervisor.start_worker(&factory, &child).await.unwrap();

        let request = captured
            .lock()
            .unwrap()
            .take()
            .expect("the factory received a WorkerStart");
        assert!(request.fork_messages.is_none(), "fork is opt-in");
    }

    #[tokio::test]
    async fn a_forked_worker_receives_its_inherited_history_closed_by_a_boundary() {
        use crate::message::{ContentBlock, Role};
        let mut supervisor =
            AgentSupervisor::new_with_objective(RootSessionId::new(), "obj".into());
        let child = spawn_child(&mut supervisor);
        supervisor.set_fork_messages(
            &child,
            vec![
                Message::user("parent said"),
                Message::assistant(vec![ContentBlock::Text("parent working".into())]),
            ],
        );

        let captured = Arc::new(Mutex::new(None));
        let factory = CapturingWorkerFactory {
            start: captured.clone(),
        };
        supervisor.start_worker(&factory, &child).await.unwrap();

        let request = captured
            .lock()
            .unwrap()
            .take()
            .expect("the factory received a WorkerStart");
        let seed = request
            .fork_messages
            .expect("a forked worker must receive its inherited history");

        assert_eq!(
            seed.len(),
            3,
            "two inherited messages plus the boundary marker"
        );
        assert_eq!(
            seed.last().unwrap().content,
            vec![ContentBlock::Text(
                crate::subagent::fork_context::SUBAGENT_FORK_BOUNDARY.into()
            )],
            "the worker's seed must end on the task boundary, not on the parent's last turn"
        );
        assert_eq!(
            seed.last().unwrap().role,
            Role::User,
            "the boundary must be a user turn so the objective follows as user"
        );
    }

    /// The record is the single owner of every per-task attribute. This test is
    /// the regression net for the consolidation: if any attribute drifts back
    /// into its own map, one of these getters stops agreeing with the setter.
    #[test]
    fn task_record_keeps_all_per_task_attributes_in_sync() {
        let mut supervisor =
            AgentSupervisor::new_with_objective(RootSessionId::new(), "root objective".into());
        let root = supervisor.root_task_id().clone();
        let child = supervisor
            .spawn_with_objective(
                root,
                SpawnRequest::new("child objective".into(), ChildWriteMode::ReadOnly, None),
            )
            .expect("spawn child");

        supervisor.set_model(&child, "test-model".into());
        supervisor
            .set_workdir(&child, PathBuf::from("/tmp/child-work"))
            .expect("a spawned child owns a record");
        supervisor.set_extra_roots(&child, vec![PathBuf::from("/tmp/extra")]);
        supervisor.set_inherited_sandbox(&child, InheritedSandbox::ReadOnly);
        supervisor
            .hydrate_completion_report(child.clone(), "child finished".into())
            .expect("a spawned child owns a record");
        supervisor.set_fork_messages(&child, vec![Message::user("hi")]);

        assert_eq!(supervisor.objective(&child), Some("child objective"));
        assert_eq!(supervisor.model(&child), Some("test-model"));
        assert_eq!(
            supervisor.spawn_workdir(&child),
            Some(PathBuf::from("/tmp/child-work"))
        );
        assert_eq!(
            supervisor.extra_roots(&child).map(|roots| roots.len()),
            Some(1)
        );
        assert_eq!(
            supervisor.inherited_sandbox(&child),
            Some(InheritedSandbox::ReadOnly)
        );
        assert_eq!(supervisor.completion_report(&child), Some("child finished"));
        assert_eq!(supervisor.workspace_mode(&child), ChildWriteMode::ReadOnly);

        // The fork prefix is a one-shot seed: take yields it exactly once.
        assert_eq!(
            supervisor.take_fork_messages(&child).map(|m| m.len()),
            Some(1)
        );
        assert!(supervisor.fork_messages(&child).is_none());

        // Clearing extra roots is the same "never set" state, not a stale set.
        supervisor.set_extra_roots(&child, Vec::new());
        assert!(supervisor.extra_roots(&child).is_none());
    }

    /// The typed error has to actually distinguish causes, not just replace one
    /// opaque `String` with another. These are the two branches the runtime and
    /// the UI make different decisions on.
    #[test]
    fn supervisor_error_distinguishes_unknown_task_and_validation() {
        let mut supervisor =
            AgentSupervisor::new_with_objective(RootSessionId::new(), "first".into());
        let missing = TaskId::new();

        let error = supervisor.start_task(&missing).unwrap_err();
        assert!(
            matches!(error, SupervisorError::TaskNotFound(ref id) if id == &missing),
            "a missing task must be typed, got {error:?}"
        );

        let root = supervisor.root_task_id().clone();
        let error = supervisor.set_objective(&root, "   ".into()).unwrap_err();
        assert!(
            matches!(error, SupervisorError::Validation(_)),
            "blank objective is an argument problem, not a missing task, got {error:?}"
        );

        // A state refusal names the task it refused, so a UI can address it.
        let error = supervisor.admit_session_container(&root).unwrap_err();
        assert!(
            matches!(error, SupervisorError::InvalidState { task_id: Some(ref id), .. } if id == &root),
            "admitting a non-container is a state refusal, got {error:?}"
        );
    }
}
