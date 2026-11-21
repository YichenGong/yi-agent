use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{path::Path, process::Command};

use chrono::{DateTime, Duration as ChronoDuration, Local, Timelike, Utc};
use futures::future::BoxFuture;
use rusqlite::Connection;
use tempfile::TempDir;
use yi_agent_core::ProviderTurnGate;
use yi_agent_core::RootSessionId;
use yi_agent_core::subagent::scheduler::ResourceCoordinator;
use yi_agent_core::subagent::task::{
    AttemptId, BudgetKind, ChildWriteMode, DeliveryReport, InheritedSandbox, PermissionDecision,
    PermissionRequestId, TaskId, TimeoutKind, WorkspaceLeaseId,
};
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, WorkerError, WorkerHandle, WorkerRecoveryAttestation,
    WorkerRecoveryContext, WorkerRecoveryPreflight, WorkerRecoveryPreflightResult, WorkerStart,
    WorkerWorkspace, WorkerWorkspaceProvider, WorkerWorkspaceRegistry,
};
use yi_agent_store::repository::{
    RuntimeEvent, RuntimeRepository, WatchdogEvidence, WatchdogResourceWait, WatchdogTerminal,
};
use yi_agent_store::runtime::{
    CodingRequiresGitReason, RuntimeCoordinator, RuntimeCoordinatorError, RuntimeStopOptions,
};
use yi_agent_store::schedule::{
    MissedRunPolicy, ScheduleDefinition, WatchdogLimits, WatchdogUsage,
};

/// A handle for a fake worker whose execution is already over.
///
/// A test factory runs the worker inline, so there is no thread to join. It must
/// say so explicitly: the production default is "no stop evidence", precisely so
/// that a real thread cannot be declared stopped without an observer.
fn joined_handle(cancellation: tokio_util::sync::CancellationToken) -> WorkerHandle {
    use yi_agent_core::subagent::worker::StopWitness;
    let (witness, confirmation) = StopWitness::pair();
    witness.mark_joined();
    WorkerHandle::new(cancellation).with_confirmation(confirmation)
}

#[derive(Default)]
struct RecordingFactory;

impl AgentWorkerFactory for RecordingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move { Ok(joined_handle(request.cancellation)) })
    }
}

struct FailingFactory;

#[derive(Clone, Default)]
struct ProviderGateRecordingFactory {
    received_gate: Arc<Mutex<bool>>,
}

impl AgentWorkerFactory for ProviderGateRecordingFactory {
    fn provider_profile_id(&self) -> Option<String> {
        Some("test-profile".into())
    }

    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
    }

    fn start_with_provider_turn_gate(
        &self,
        request: WorkerStart,
        gate: Option<Arc<dyn ProviderTurnGate>>,
    ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        *self.received_gate.lock().unwrap() = gate.is_some();
        self.start(request)
    }
}

impl AgentWorkerFactory for FailingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move {
            let handle = WorkerHandle::new(request.cancellation);
            handle.report_failure("provider disconnected");
            Ok(handle)
        })
    }
}

/// Fails `start_with_provider_turn_gate` only for tasks named in `failing`, so a
/// test can start a parent and its child successfully (each claiming a resident
/// lease) and then drive a later start of the parent into the factory-failure
/// branch with a live descendant still present.
#[derive(Clone, Default)]
struct ScopedStartupErrorFactory {
    failing: Arc<Mutex<Vec<TaskId>>>,
    handles: Arc<Mutex<Vec<WorkerHandle>>>,
}

impl ScopedStartupErrorFactory {
    fn fail_for(&self, task: &TaskId) {
        self.failing.lock().unwrap().push(task.clone());
    }

    fn tracks(&self, task: &TaskId) -> bool {
        self.failing.lock().unwrap().contains(task)
    }
}

impl AgentWorkerFactory for ScopedStartupErrorFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation);
        self.handles.lock().unwrap().push(handle.clone());
        Box::pin(async move { Ok(handle) })
    }

    fn start_with_provider_turn_gate(
        &self,
        request: WorkerStart,
        _gate: Option<Arc<dyn ProviderTurnGate>>,
    ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        if self.tracks(&request.task_id) {
            return Box::pin(async {
                Err(WorkerError::Startup("provider bootstrap failed".into()))
            });
        }
        self.start(request)
    }
}

#[derive(Clone, Default)]
struct MessageRecordingFactory {
    starts: Arc<Mutex<Vec<WorkerStart>>>,
    handles: Arc<Mutex<Vec<WorkerHandle>>>,
    recovery_preflights: Arc<Mutex<Vec<WorkerRecoveryPreflight>>>,
    recovery_probes: Arc<Mutex<Vec<WorkerStart>>>,
    workspace_service: Option<Arc<dyn WorkerWorkspaceProvider>>,
    workspace_registry: Option<Arc<dyn WorkerWorkspaceRegistry>>,
}

impl AgentWorkerFactory for MessageRecordingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    /// Recorded so a test can compare the probe a factory inspects against the
    /// request the worker actually starts from. Returning
    /// `self.recovery_context()` is the trait's own default body, so this adds
    /// observability without changing what any factory computes.
    fn recovery_context_for(&self, request: &WorkerStart) -> WorkerRecoveryContext {
        self.recovery_probes.lock().unwrap().push(request.clone());
        self.recovery_context()
    }

    fn preflight_recovery(
        &self,
        request: WorkerRecoveryPreflight,
    ) -> WorkerRecoveryPreflightResult {
        self.recovery_preflights.lock().unwrap().push(request);
        WorkerRecoveryPreflightResult::Attested(durable_attestation())
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation.clone());
        self.starts.lock().unwrap().push(request);
        self.handles.lock().unwrap().push(handle.clone());
        Box::pin(async move { Ok(handle) })
    }

    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceProvider>> {
        self.workspace_service.clone()
    }

    fn worker_workspace_registry(&self) -> Option<Arc<dyn WorkerWorkspaceRegistry>> {
        self.workspace_registry.clone()
    }
}

#[derive(Clone, Default)]
struct PauseRecordingFactory {
    handles: Arc<Mutex<Vec<WorkerHandle>>>,
}

struct AdmissionObservingFactory {
    database: std::path::PathBuf,
}

struct RecoveryStartObservingFactory {
    database: std::path::PathBuf,
    starts: Arc<Mutex<usize>>,
}

#[derive(Default)]
struct ConflictReportingFactory {
    starts: Arc<Mutex<usize>>,
}

struct StartupErrorFactory;

#[derive(Clone)]
struct StaticWorkspaceService {
    workspace: WorkerWorkspace,
}

impl WorkerWorkspaceProvider for StaticWorkspaceService {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(self.workspace.clone())
    }

    fn workspace_in(
        &self,
        _task_id: &TaskId,
        workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        // The parent chose this directory; the position is exactly it.
        Ok(WorkerWorkspace {
            path: workdir.to_path_buf(),
            ..self.workspace.clone()
        })
    }

    fn read_only_workspace(
        &self,
        _parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        // Read-only runs in the same place; the mode never changes a position.
        Ok(self.workspace.clone())
    }
}

/// The prepared-workspace lookup the runtime consults for a parent-chosen
/// workdir. The test double holds exactly one prepared workspace.
impl WorkerWorkspaceRegistry for StaticWorkspaceService {
    fn register_prepared(&self, workspace: &WorkerWorkspace) {
        let _ = workspace;
    }

    fn prepared_workspace_for_workdir(&self, workdir: &std::path::Path) -> Option<WorkerWorkspace> {
        (self.workspace.path == workdir).then(|| self.workspace.clone())
    }

    fn observe_workdir(&self, workdir: &std::path::Path) -> Result<WorkerWorkspace, WorkerError> {
        // A prepared directory is observed as-is: the parent made it, the daemon
        // only reads its position.
        Ok(WorkerWorkspace {
            path: workdir.to_path_buf(),
            ..self.workspace.clone()
        })
    }
}

struct GitWorkspaceService {
    repository_root: std::path::PathBuf,
}

impl GitWorkspaceService {
    fn new(repository_root: std::path::PathBuf) -> Self {
        Self { repository_root }
    }
}

impl WorkerWorkspaceProvider for GitWorkspaceService {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        // In place: the task runs in the project directory. No directory is
        // created and no branch is recorded.
        let _ = task_id;
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path: self.repository_root.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        })
    }

    fn workspace_in(
        &self,
        _task_id: &TaskId,
        workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        // The parent prepared this directory; the provider only resolves it.
        let base = git_output(workdir, &["rev-parse", "HEAD"])?
            .trim()
            .to_owned();
        let branch = git_output(workdir, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|branch| branch.trim().to_owned())?;
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path: workdir.to_path_buf(),
            branch,
            parent_branch: "main".into(),
            base_commit: base,
        })
    }

    fn read_only_workspace(
        &self,
        parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        let path = parent
            .map(|workspace| workspace.path.clone())
            .unwrap_or_else(|| self.repository_root.clone());
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path,
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        })
    }
}

/// Models a non-git application root: read-only provisioning works in place,
/// while any coding request must be rejected by the coordinator before the
/// service is asked for a worktree.
/// Inspection is the registry's concern, so the double mirrors production: the
/// provider resolves positions, the registry reports deliveries.
impl WorkerWorkspaceRegistry for GitWorkspaceService {
    fn register_prepared(&self, _workspace: &WorkerWorkspace) {}

    fn prepared_workspace_for_workdir(
        &self,
        _workdir: &std::path::Path,
    ) -> Option<WorkerWorkspace> {
        None
    }

    fn inspect_delivery(&self, workspace: &WorkerWorkspace) -> Result<DeliveryReport, WorkerError> {
        let status = git_output(&workspace.path, &["status", "--porcelain"])?;
        if !status.is_empty() {
            return Err(WorkerError::Startup(
                "Git workspace error: dirty child".into(),
            ));
        }
        let head = git_output(&workspace.path, &["rev-parse", "HEAD"])?
            .trim()
            .to_owned();
        if head == workspace.base_commit {
            return Err(WorkerError::Startup(
                "Git workspace error: empty delivery".into(),
            ));
        }
        Ok(DeliveryReport::coding(
            head,
            workspace.parent_branch.clone(),
            workspace.lease_id.clone(),
            "inspected delivery",
        ))
    }
}

#[derive(Clone)]
struct NonGitWorkspaceService {
    repository_root: std::path::PathBuf,
}

impl WorkerWorkspaceProvider for NonGitWorkspaceService {
    fn read_only_workspace(
        &self,
        parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        let path = parent
            .map(|workspace| workspace.path.clone())
            .unwrap_or_else(|| self.repository_root.clone());
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path,
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        })
    }

    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup(
            "non-git workspace has no root worktree".into(),
        ))
    }

    fn workspace_in(
        &self,
        _task_id: &TaskId,
        _workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup(
            "non-git workspace has no child worktree".into(),
        ))
    }
}

#[derive(Clone)]
struct WorkspaceObservingFactory {
    starts: Arc<Mutex<Vec<WorkerStart>>>,
    handles: Arc<Mutex<Vec<WorkerHandle>>>,
    workspace_service: Arc<dyn WorkerWorkspaceProvider>,
    workspace_registry: Option<Arc<dyn WorkerWorkspaceRegistry>>,
}

impl AgentWorkerFactory for WorkspaceObservingFactory {
    fn recovery_context_for(&self, request: &WorkerStart) -> WorkerRecoveryContext {
        request
            .workspace
            .as_ref()
            .map(workspace_recovery_context)
            .unwrap_or_else(durable_context)
    }

    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceProvider>> {
        Some(Arc::clone(&self.workspace_service))
    }

    fn worker_workspace_registry(&self) -> Option<Arc<dyn WorkerWorkspaceRegistry>> {
        self.workspace_registry.clone()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let assigned = request
            .workspace
            .as_ref()
            .expect("worker start includes workspace assignment");
        assert!(request.workspace_lease_id.is_some());
        let _ = assigned;
        let handle = WorkerHandle::new(request.cancellation.clone());
        self.starts.lock().unwrap().push(request.clone());
        self.handles.lock().unwrap().push(handle.clone());
        Box::pin(async move { Ok(handle) })
    }
}

fn workspace_recovery_context(workspace: &WorkerWorkspace) -> WorkerRecoveryContext {
    WorkerRecoveryContext {
        workspace_lease_id: Some(format!("workspace:{}", workspace.path.display())),
        worktree_lease: Some(format!("worktree:{}", workspace.repository_root.display())),
        checkpoint_json: r#"{"state":"workspace-test"}"#.into(),
        tool_state_json: r#"{"state":"workspace-test"}"#.into(),
    }
}

#[derive(Clone)]
struct DerivedWorkspaceService {
    repository_root: std::path::PathBuf,
}

impl WorkerWorkspaceProvider for DerivedWorkspaceService {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path: self.repository_root.join(format!("root-{task_id}")),
            branch: format!("feat/root-{task_id}"),
            parent_branch: "main".into(),
            base_commit: "0123456789abcdef0123456789abcdef01234567".into(),
        })
    }

    fn workspace_in(
        &self,
        task_id: &TaskId,
        workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path: workdir.to_path_buf(),
            branch: format!("feat/child-{task_id}"),
            parent_branch: "main".into(),
            base_commit: "0123456789abcdef0123456789abcdef01234567".into(),
        })
    }
}

#[derive(Clone, Default)]
struct FailingWorkspaceService;

impl WorkerWorkspaceProvider for FailingWorkspaceService {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup("Git workspace error: boom".into()))
    }

    fn workspace_in(
        &self,
        _task_id: &TaskId,
        _workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup("Git workspace error: boom".into()))
    }
}

fn durable_context() -> WorkerRecoveryContext {
    WorkerRecoveryContext {
        workspace_lease_id: Some("workspace:test".into()),
        worktree_lease: Some("worktree:test".into()),
        checkpoint_json: r#"{"git_head":"test"}"#.into(),
        tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
    }
}

fn durable_attestation() -> WorkerRecoveryAttestation {
    WorkerRecoveryAttestation {
        checkpoint_json: r#"{"kind":"recovery_attestation","git_head":"test","git_status":""}"#
            .into(),
        tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
        evidence_json: r#"{"kind":"deterministic_recovery_preflight","result":"attested"}"#.into(),
    }
}

impl AgentWorkerFactory for AdmissionObservingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let repository =
            RuntimeRepository::open(&self.database).expect("factory can inspect runtime store");
        assert_eq!(repository.task_state(&request.task_id).unwrap(), "running");
        assert!(
            repository
                .has_active_lease_prefix(&request.task_id, "workspace:")
                .unwrap()
        );
        assert!(
            repository
                .has_active_lease_prefix(&request.task_id, "worktree:")
                .unwrap()
        );
        let connection = Connection::open(&self.database).unwrap();
        let (checkpoint, tool_state): (String, String) = connection
            .query_row(
                "SELECT checkpoint_json, usage_json FROM attempts WHERE id = ?1",
                [request.attempt_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(checkpoint, durable_context().checkpoint_json);
        assert_eq!(tool_state, durable_context().tool_state_json);
        Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
    }
}

impl AgentWorkerFactory for RecoveryStartObservingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn preflight_recovery(
        &self,
        _request: WorkerRecoveryPreflight,
    ) -> WorkerRecoveryPreflightResult {
        WorkerRecoveryPreflightResult::Attested(durable_attestation())
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        *self.starts.lock().unwrap() += 1;
        let connection = Connection::open(&self.database).unwrap();
        let attested: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM events WHERE task_id = ?1 AND kind = 'task_recovery_attested'",
                [request.task_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(attested, 1, "recovery attestation must precede start");
        Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
    }
}

impl AgentWorkerFactory for ConflictReportingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn preflight_recovery(
        &self,
        _request: WorkerRecoveryPreflight,
    ) -> WorkerRecoveryPreflightResult {
        WorkerRecoveryPreflightResult::Conflict(
            "recorded Git HEAD no longer matches checkpoint".into(),
        )
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        *self.starts.lock().unwrap() += 1;
        Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
    }
}

impl AgentWorkerFactory for StartupErrorFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(
        &self,
        _request: WorkerStart,
    ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async { Err(WorkerError::Startup("provider bootstrap failed".into())) })
    }
}

impl AgentWorkerFactory for PauseRecordingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation);
        self.handles.lock().unwrap().push(handle.clone());
        Box::pin(async move { Ok(handle) })
    }
}

#[tokio::test]
async fn worker_receives_its_assigned_workspace_before_provider_start() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let workspace = WorkerWorkspace {
        lease_id: WorkspaceLeaseId::new(),
        repository_root: directory.path().join("repo"),
        path: directory.path().join("repo/.worktrees/worker"),
        branch: "feat/yi-agent-test-root".into(),
        parent_branch: "main".into(),
        base_commit: "0123456789abcdef0123456789abcdef01234567".into(),
    };
    let starts = Arc::new(Mutex::new(Vec::new()));
    let handles = Arc::new(Mutex::new(Vec::new()));
    let factory = Arc::new(WorkspaceObservingFactory {
        starts: Arc::clone(&starts),
        handles,
        workspace_service: Arc::new(StaticWorkspaceService {
            workspace: workspace.clone(),
        }),
        workspace_registry: None,
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();

    coordinator.start_worker(&session, &task).await.unwrap();

    let starts = starts.lock().unwrap();
    assert_eq!(starts.len(), 1);
    assert_eq!(
        starts[0].workspace.as_ref().map(|assigned| &assigned.path),
        Some(&workspace.path)
    );
}

#[tokio::test]
async fn child_recovery_context_uses_the_in_memory_workspace_assignment() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let starts = Arc::new(Mutex::new(Vec::new()));
    let handles = Arc::new(Mutex::new(Vec::new()));
    let factory = Arc::new(WorkspaceObservingFactory {
        starts: Arc::clone(&starts),
        handles: Arc::clone(&handles),
        workspace_service: Arc::new(DerivedWorkspaceService {
            repository_root: directory.path().join("repo"),
        }),
        workspace_registry: None,
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();
    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "Complete the delegated task.".into(),
            ChildWriteMode::Coding,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();

    coordinator.start_worker(&session, &child).await.unwrap();

    let starts = starts.lock().unwrap();
    assert_eq!(starts.len(), 2);
    assert_eq!(
        starts[1].workspace_lease_id,
        starts[1]
            .workspace
            .as_ref()
            .map(|workspace| workspace.lease_id.clone()),
    );
    assert!(starts[1].workspace_lease_id.is_some());
    assert!(
        starts[1]
            .workspace
            .as_ref()
            .is_some_and(|workspace| !workspace.path.as_os_str().is_empty())
    );
}

#[tokio::test]
async fn child_delivery_uses_the_assigned_workspace_lease() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let starts = Arc::new(Mutex::new(Vec::new()));
    let handles = Arc::new(Mutex::new(Vec::new()));
    let factory = Arc::new(WorkspaceObservingFactory {
        starts: Arc::clone(&starts),
        handles: Arc::clone(&handles),
        workspace_service: Arc::new(DerivedWorkspaceService {
            repository_root: directory.path().join("repo"),
        }),
        workspace_registry: None,
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();
    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "Complete the delegated task.".into(),
            ChildWriteMode::Coding,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();
    let workspace = starts.lock().unwrap()[1]
        .workspace_lease_id
        .clone()
        .expect("child start carries assigned workspace lease");

    handles.lock().unwrap()[1].report_delivery(DeliveryReport::coding(
        "deadbeef",
        "main",
        workspace,
        "cargo test",
    ));
    coordinator.reconcile_worker_events().await.unwrap();

    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&child)
            .unwrap(),
        "completed"
    );
}

#[tokio::test]
async fn workspace_provisioning_failure_is_terminal_before_provider_start() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let starts = Arc::new(Mutex::new(Vec::new()));
    let handles = Arc::new(Mutex::new(Vec::new()));
    let factory = Arc::new(WorkspaceObservingFactory {
        starts: Arc::clone(&starts),
        handles,
        workspace_service: Arc::new(FailingWorkspaceService),
        workspace_registry: None,
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();

    assert!(coordinator.start_worker(&session, &task).await.is_err());

    assert!(starts.lock().unwrap().is_empty());
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&task).unwrap(), "failed");
    let terminal = repository
        .attempt_terminal_json_for_task(&task)
        .unwrap()
        .expect("workspace failure is terminal evidence");
    assert!(terminal.contains("workspace_provision_failed"));
    assert!(terminal.contains("Git workspace error"));
}

#[tokio::test]
async fn coordinator_starts_root_worker_and_cancels_its_tree() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();

    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();

    coordinator.start_worker(&session, &root).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();
    let root_cancellation = coordinator
        .worker_cancellation(&session, &root)
        .await
        .unwrap();
    let child_cancellation = coordinator
        .worker_cancellation(&session, &child)
        .await
        .unwrap();

    coordinator
        .cancel_task(&session, &root, true)
        .await
        .unwrap();

    assert!(root_cancellation.is_cancelled());
    assert!(child_cancellation.is_cancelled());
    assert_eq!(coordinator.task_state(&root).unwrap(), "cancelled");
    assert_eq!(coordinator.task_state(&child).unwrap(), "cancelled");
}

#[tokio::test]
async fn child_workspace_lease_identity_reaches_worker_and_durable_task() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();

    coordinator.start_worker(&session, &child).await.unwrap();

    let start = factory.starts.lock().unwrap()[0].clone();
    let workspace = start
        .workspace_lease_id
        .expect("coding child receives a workspace lease identity");
    let persisted: String = Connection::open(&database)
        .unwrap()
        .query_row(
            "SELECT workspace_lease_id FROM tasks WHERE id = ?1",
            [child.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(persisted, format!("workspace:{workspace}"));
}

#[tokio::test]
async fn duplicate_worker_start_does_not_fail_the_running_attempt() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    assert!(coordinator.start_worker(&session, &child).await.is_err());

    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&child)
            .unwrap(),
        "running"
    );
    assert_eq!(factory.starts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn coordinator_persists_worker_delivery_and_notifies_direct_parent() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let parent = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &parent).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();
    let workspace = factory.starts.lock().unwrap()[0]
        .workspace_lease_id
        .clone()
        .unwrap();
    let delivery = yi_agent_core::subagent::task::DeliveryReport::coding(
        "deadbeef",
        "main",
        workspace,
        "cargo test -p child",
    );

    factory
        .handles
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .report_delivery(delivery.clone());
    coordinator.reconcile_worker_events().await.unwrap();

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&child).unwrap(), "completed");
    let mailbox = repository.mailbox_messages_for_task(&parent).unwrap();
    assert_eq!(mailbox.len(), 1);
    assert!(mailbox[0].payload_json.contains(&delivery.id.to_string()));
    let outcome = tokio::time::timeout(
        Duration::from_millis(50),
        coordinator.wait_for_children(
            &session,
            &parent,
            yi_agent_core::subagent::supervisor::WaitMode::All,
        ),
    )
    .await
    .expect("delivery wakes the direct parent")
    .unwrap();
    let yi_agent_core::subagent::supervisor::WaitOutcome::NeedsAttention { reports } = outcome
    else {
        panic!("delivery wakes the direct parent with an attention outcome");
    };
    assert_eq!(
        reports
            .first()
            .and_then(|report| report.delivery.as_deref()),
        Some(delivery.commit.as_str()),
        "the attention outcome still carries the delivered commit"
    );
}

/// 子任务交付后 reconcile 直接落 completed，无需任何 review 调用。
#[tokio::test]
async fn a_delivered_child_reconciles_directly_to_completed() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let parent = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &parent).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();
    let workspace = factory.starts.lock().unwrap()[0]
        .workspace_lease_id
        .clone()
        .unwrap();
    let delivery = DeliveryReport::coding("deadbeef", "main", workspace, "cargo test -p child");

    factory
        .handles
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .report_delivery(delivery.clone());
    coordinator.reconcile_worker_events().await.unwrap();

    // 没有 accept_review 之类的调用：交付本身就是终局。
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&child).unwrap(), "completed");
    let child_attempt = repository.active_attempt_id(&child).unwrap();
    assert_eq!(
        repository.attempt_state(&child_attempt).unwrap(),
        "completed"
    );
    // 直接父级仍拿到含交付 commit 的通知。
    let mailbox = repository.mailbox_messages_for_task(&parent).unwrap();
    assert_eq!(mailbox.len(), 1);
    assert_eq!(mailbox[0].kind, "completed");
    assert!(mailbox[0].payload_json.contains(&delivery.id.to_string()));
}

fn git_output(directory: &Path, args: &[&str]) -> Result<String, WorkerError> {
    // Tests assert on git's stderr below, so pin the message language: a
    // gettext-enabled git (e.g. Homebrew's) localizes it from the host locale.
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| WorkerError::Startup(format!("Git workspace error: {error}")))?;
    if !output.status.success() {
        return Err(WorkerError::Startup(format!(
            "Git workspace error: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8(output.stdout)
        .map_err(|error| WorkerError::Startup(format!("Git workspace error: {error}")))
}

fn initialize_git_repository(directory: &Path) {
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.email", "tests@example.com"],
        vec!["config", "user.name", "Runtime Tests"],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(directory)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(directory.join("README.md"), "base\n").unwrap();
    assert!(
        Command::new("git")
            .args(["add", "README.md"])
            .current_dir(directory)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "base"])
            .current_dir(directory)
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn coordinator_creates_an_isolated_root_with_its_objective_snapshot() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator
        .create_session_with_objective("Produce the scheduled report.".into())
        .unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    let detail = RuntimeRepository::open(&database)
        .unwrap()
        .task_detail(&root)
        .unwrap();
    assert_eq!(detail.session_id, session.to_string());
    let delivery = serde_json::from_str::<serde_json::Value>(&detail.delivery_json).unwrap();
    assert_eq!(delivery["objective"], "Produce the scheduled report.");
    assert!(delivery.get("schedule_policy").is_none());
}

#[test]
fn due_schedule_creates_a_new_isolated_root_with_its_objective() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let interactive = coordinator.create_session().unwrap();
    let definition = ScheduleDefinition::new("* * * * *", "Produce the scheduled report.").unwrap();
    RuntimeRepository::open(&database)
        .unwrap()
        .create_schedule(&definition, Local::now())
        .unwrap();

    let sessions = coordinator.evaluate_schedules(Local::now()).unwrap();

    assert_eq!(sessions.len(), 1);
    assert_ne!(sessions[0], interactive);
    let root = coordinator.root_task_id(&sessions[0]).unwrap();
    let detail = RuntimeRepository::open(&database)
        .unwrap()
        .task_detail(&root)
        .unwrap();
    let delivery = serde_json::from_str::<serde_json::Value>(&detail.delivery_json).unwrap();
    assert_eq!(delivery["objective"], "Produce the scheduled report.");
    assert_eq!(delivery["schedule_policy"]["runtime"]["max_turns"], 5000);
}

#[test]
fn active_schedule_instance_skips_a_later_overlapping_occurrence() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let definition = ScheduleDefinition::new("* * * * *", "Produce the scheduled report.").unwrap();
    let first_due = Local::now();
    let schedule = RuntimeRepository::open(&database)
        .unwrap()
        .create_schedule(&definition, first_due)
        .unwrap();

    assert_eq!(
        coordinator.evaluate_schedules(Local::now()).unwrap().len(),
        1
    );
    let second_due = Local::now();
    RuntimeRepository::open(&database)
        .unwrap()
        .advance_schedule(&schedule.id, second_due)
        .unwrap();

    assert!(
        coordinator
            .evaluate_schedules(Local::now())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .schedule_occurrence_outcomes(&schedule.id)
            .unwrap(),
        vec!["fired", "skipped_overlap"]
    );
}

#[test]
fn offline_default_skips_elapsed_schedule_occurrences() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let now = Local::now()
        .with_second(0)
        .and_then(|value| value.with_nanosecond(0))
        .unwrap();
    let definition = ScheduleDefinition::new("* * * * *", "Produce the scheduled report.").unwrap();
    let schedule = RuntimeRepository::open(&database)
        .unwrap()
        .create_schedule(&definition, now - ChronoDuration::minutes(3))
        .unwrap();

    assert!(coordinator.evaluate_schedules(now).unwrap().is_empty());
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .schedule_occurrence_outcomes(&schedule.id)
            .unwrap(),
        vec!["missed", "missed", "missed"]
    );
}

#[test]
fn catch_up_once_fires_only_the_latest_elapsed_occurrence() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let now = Local::now()
        .with_second(0)
        .and_then(|value| value.with_nanosecond(0))
        .unwrap();
    let mut definition =
        ScheduleDefinition::new("* * * * *", "Produce the scheduled report.").unwrap();
    definition.policy.missed_run_policy = MissedRunPolicy::CatchUpOnce;
    let schedule = RuntimeRepository::open(&database)
        .unwrap()
        .create_schedule(&definition, now - ChronoDuration::minutes(3))
        .unwrap();

    assert_eq!(coordinator.evaluate_schedules(now).unwrap().len(), 1);
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .schedule_occurrence_outcomes(&schedule.id)
            .unwrap(),
        vec!["missed", "missed", "fired"]
    );
}

#[tokio::test]
async fn runtime_passes_an_llm_gate_to_a_profile_aware_worker_factory() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(ProviderGateRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    coordinator.start_worker(&session, &root).await.unwrap();

    assert!(*factory.received_gate.lock().unwrap());
}

#[tokio::test]
async fn runtime_persists_initial_attempts_for_root_and_child_workers() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();

    coordinator.start_worker(&session, &root).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    let starts = factory.starts.lock().unwrap();
    let root_attempt = starts
        .iter()
        .find(|start| start.task_id == root)
        .unwrap()
        .attempt_id
        .clone();
    let child_attempt = starts
        .iter()
        .find(|start| start.task_id == child)
        .unwrap()
        .attempt_id
        .clone();
    drop(starts);
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.attempt_state(&root_attempt).unwrap(), "running");
    assert_eq!(repository.attempt_state(&child_attempt).unwrap(), "running");
}

#[tokio::test]
async fn admission_persists_recovery_boundary_before_worker_start() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(
        &database,
        Arc::new(AdmissionObservingFactory {
            database: database.clone(),
        }),
    )
    .unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    coordinator.start_worker(&session, &root).await.unwrap();
}

#[tokio::test]
async fn recovered_root_resumes_in_a_fresh_attempt_after_runtime_restart() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = yi_agent_core::TaskId::new();
    let attempt = yi_agent_core::AttemptId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "running")
        .unwrap();
    repository
        .record_recovery_context(
            &task,
            &attempt,
            "workspace:project",
            "worktree:feature/recovery",
            r#"{"checkpoint":"before restart"}"#,
            r#"{"tool":"git","status":"clean"}"#,
        )
        .unwrap();
    repository.recover_inflight_tasks().unwrap();
    drop(repository);

    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    assert_eq!(coordinator.root_task_id(&session).unwrap(), task);

    coordinator.resume_task(&session, &task).await.unwrap();
    let starts = factory.starts.lock().unwrap();
    assert_eq!(starts.len(), 1);
    assert_ne!(starts[0].attempt_id, attempt);
    drop(starts);
    let events = RuntimeRepository::open(&database)
        .unwrap()
        .event_records_after(0)
        .unwrap();
    let attested = events
        .iter()
        .position(|event| event.event == RuntimeEvent::TaskRecoveryAttested)
        .unwrap();
    let started = events
        .iter()
        .rposition(|event| event.event == RuntimeEvent::TaskStarted)
        .unwrap();
    assert!(attested < started);
}

#[test]
fn recovered_successor_remains_gated_after_restart() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = yi_agent_core::TaskId::new();
    let interrupted_attempt = yi_agent_core::AttemptId::new();
    let successor_attempt = yi_agent_core::AttemptId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&task, &session, &interrupted_attempt, 1, "running")
        .unwrap();
    repository
        .record_recovery_context(
            &task,
            &interrupted_attempt,
            "workspace:test",
            "worktree:test",
            &durable_context().checkpoint_json,
            &durable_context().tool_state_json,
        )
        .unwrap();
    repository.recover_inflight_tasks().unwrap();
    repository
        .activate_successor_attempt(
            &task,
            &successor_attempt,
            2,
            "recovery_gated",
            RuntimeEvent::TaskQueued,
        )
        .unwrap();
    drop(repository);

    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();

    assert_eq!(coordinator.root_task_id(&session).unwrap(), task);
    assert_eq!(coordinator.task_state(&task).unwrap(), "recovery_gated");
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .attempt_state(&successor_attempt)
            .unwrap(),
        "recovery_gated"
    );
}

#[tokio::test]
async fn attested_successor_remains_resumable_after_restart_before_start() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = yi_agent_core::TaskId::new();
    let attempt = yi_agent_core::AttemptId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "recovery_gated")
        .unwrap();
    repository
        .record_recovery_context(
            &task,
            &attempt,
            "workspace:test",
            "worktree:test",
            &durable_context().checkpoint_json,
            &durable_context().tool_state_json,
        )
        .unwrap();
    repository
        .attest_recovery_gate(&task, &attempt, &durable_attestation())
        .unwrap();
    drop(repository);

    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();

    assert_eq!(coordinator.root_task_id(&session).unwrap(), task);
    assert_eq!(coordinator.task_state(&task).unwrap(), "recovery_attested");
    coordinator.resume_task(&session, &task).await.unwrap();
    assert_eq!(coordinator.task_state(&task).unwrap(), "running");
}

#[tokio::test]
async fn recovery_attestation_is_durable_before_worker_start() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = yi_agent_core::TaskId::new();
    let attempt = yi_agent_core::AttemptId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "running")
        .unwrap();
    repository
        .record_recovery_context(
            &task,
            &attempt,
            "workspace:test",
            "worktree:test",
            &durable_context().checkpoint_json,
            &durable_context().tool_state_json,
        )
        .unwrap();
    repository.recover_inflight_tasks().unwrap();
    drop(repository);
    let starts = Arc::new(Mutex::new(0));
    let coordinator = RuntimeCoordinator::open(
        &database,
        Arc::new(RecoveryStartObservingFactory {
            database: database.clone(),
            starts: starts.clone(),
        }),
    )
    .unwrap();

    coordinator.resume_task(&session, &task).await.unwrap();

    assert_eq!(*starts.lock().unwrap(), 1);
}

#[tokio::test]
async fn recovery_conflict_is_durable_without_factory_start() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = yi_agent_core::TaskId::new();
    let attempt = yi_agent_core::AttemptId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "running")
        .unwrap();
    repository.recover_inflight_tasks().unwrap();
    drop(repository);
    let factory = Arc::new(ConflictReportingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();

    coordinator.resume_task(&session, &task).await.unwrap();
    coordinator.reconcile_worker_events().await.unwrap();

    assert_eq!(*factory.starts.lock().unwrap(), 0);
    assert_eq!(coordinator.task_state(&task).unwrap(), "blocked");
    let terminal = RuntimeRepository::open(&database)
        .unwrap()
        .attempt_terminal_json_for_task(&task)
        .unwrap()
        .unwrap();
    let terminal: serde_json::Value = serde_json::from_str(&terminal).unwrap();
    assert_eq!(terminal["reason"], "recovery_conflict");
    assert!(terminal["evidence"].as_str().unwrap().contains("Git HEAD"));
}

/// A recovery conflict settles its parent (`Blocked`), which cascades any live
/// descendant in memory. The reconciler skips tasks it already finds terminal,
/// so without wiring `record_recovery_conflict`'s id list the child would stay
/// `running` in SQLite while its lease was already released in memory.
#[tokio::test]
async fn a_recovery_conflicted_parent_cascades_and_releases_its_live_child() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let parent = TaskId::new();
    let parent_attempt = AttemptId::new();

    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&parent, &session, &parent_attempt, 1, "running")
        .unwrap();
    // Seed the recovery gate so the restarted daemon routes the parent through
    // `preflight_recovery` (which this factory answers with `Conflict`).
    repository
        .record_recovery_context(
            &parent,
            &parent_attempt,
            "workspace:test-parent",
            "worktree:test-parent",
            "{}",
            "{}",
        )
        .unwrap();
    repository.recover_inflight_tasks().unwrap();
    drop(repository);

    let factory = Arc::new(ConflictReportingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();

    // A live child under the (recovery-gated) parent. It is started so it holds
    // a workspace lease, exactly like a normal running subagent.
    let child = coordinator.spawn_child(&session, &parent).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();
    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .has_active_lease_prefix(&child, "workspace:")
            .unwrap(),
        "fixture requires the child to hold an active lease before the conflict"
    );

    coordinator.resume_task(&session, &parent).await.unwrap();
    assert_eq!(
        *factory.starts.lock().unwrap(),
        1,
        "only the child's worker started; the conflicted parent never starts"
    );

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&parent).unwrap(), "blocked");
    assert_eq!(
        repository.task_state(&child).unwrap(),
        "cancelled",
        "the live child of a recovery-conflicted parent must be durably cancelled, not left running"
    );
    assert!(
        !repository
            .has_active_lease_prefix(&child, "workspace:")
            .unwrap(),
        "the cascaded child must release its workspace lease"
    );
}

#[tokio::test]
async fn recovery_required_task_rejects_direct_start_without_factory_action() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = yi_agent_core::TaskId::new();
    let attempt = yi_agent_core::AttemptId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "running")
        .unwrap();
    repository.recover_inflight_tasks().unwrap();
    drop(repository);
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();

    assert!(coordinator.start_worker(&session, &task).await.is_err());

    assert!(factory.starts.lock().unwrap().is_empty());
    assert_eq!(coordinator.task_state(&task).unwrap(), "recovery_required");
}

#[tokio::test]
async fn startup_failure_retains_the_concrete_factory_error() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(StartupErrorFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();

    assert!(coordinator.start_worker(&session, &task).await.is_err());

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&task).unwrap(), "failed");
    let terminal = repository
        .attempt_terminal_json_for_task(&task)
        .unwrap()
        .unwrap();
    let terminal: serde_json::Value = serde_json::from_str(&terminal).unwrap();
    assert_eq!(terminal["reason"], "worker_start_failed");
    let error = terminal
        .get("error")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    assert!(
        error.contains("provider bootstrap failed"),
        "terminal evidence should include concrete startup error: {terminal}"
    );
    let attempt_state: String = Connection::open(&database)
        .unwrap()
        .query_row(
            "SELECT state FROM attempts WHERE task_id = ?1 ORDER BY number DESC LIMIT 1",
            [task.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(attempt_state, "failed");
}

#[tokio::test]
async fn startup_failure_closes_attempt_and_releases_admission_leases() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(StartupErrorFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();

    assert!(coordinator.start_worker(&session, &task).await.is_err());

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&task).unwrap(), "failed");
    assert!(
        !repository
            .has_active_lease_prefix(&task, "workspace:")
            .unwrap()
    );
    assert!(
        !repository
            .has_active_lease_prefix(&task, "worktree:")
            .unwrap()
    );
}

#[tokio::test]
async fn resident_lease_is_released_after_child_startup_failure() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(StartupErrorFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();

    assert!(coordinator.start_worker(&session, &child).await.is_err());

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&child).unwrap(), "failed");
    assert!(
        !repository
            .has_active_lease_prefix(&child, "resident:")
            .unwrap()
    );
}

#[tokio::test]
async fn admission_persistence_failure_leaves_child_queued_and_retryable() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();
    let connection = Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER fail_all_admission_updates
             BEFORE UPDATE OF state_json ON tasks
             BEGIN
                 SELECT RAISE(ABORT, 'injected repeated sqlite failure');
             END;",
        )
        .unwrap();

    assert!(coordinator.start_worker(&session, &child).await.is_err());
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&child)
            .unwrap(),
        "queued"
    );
    assert!(factory.starts.lock().unwrap().is_empty());

    connection
        .execute_batch("DROP TRIGGER fail_all_admission_updates;")
        .unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    assert_eq!(factory.starts.lock().unwrap().len(), 1);
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&child)
            .unwrap(),
        "running"
    );
}

#[tokio::test]
async fn recovered_legacy_empty_attempt_task_resumes_with_a_successor_attempt() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = yi_agent_core::TaskId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository.create_task(&task, &session, "running").unwrap();
    repository.recover_inflight_tasks().unwrap();
    drop(repository);

    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    assert_eq!(coordinator.root_task_id(&session).unwrap(), task);
    coordinator.resume_task(&session, &task).await.unwrap();
    assert_eq!(factory.starts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn recovered_child_resumes_after_runtime_restart() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let root = yi_agent_core::TaskId::new();
    let root_attempt = yi_agent_core::AttemptId::new();
    let child = yi_agent_core::TaskId::new();
    let child_attempt = yi_agent_core::AttemptId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&root, &session, &root_attempt, 1, "running")
        .unwrap();
    repository
        .create_child_task_with_attempt_and_objective(
            &child,
            &session,
            &root,
            1,
            &child_attempt,
            1,
            "running",
            "Preserve this recovered child objective.",
            yi_agent_core::ChildWriteMode::Coding, // Task 5/6 threads the requested mode through here.
            None,
            None,
            None,
        )
        .unwrap();
    repository.recover_inflight_tasks().unwrap();
    drop(repository);

    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    coordinator.resume_task(&session, &child).await.unwrap();
    assert_eq!(factory.starts.lock().unwrap()[0].task_id, child);
    assert_eq!(
        factory.starts.lock().unwrap()[0].objective,
        "Preserve this recovered child objective."
    );
}

#[tokio::test]
async fn unsafe_recovery_inspection_blocks_the_task_with_recovery_conflict() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = yi_agent_core::TaskId::new();
    let attempt = yi_agent_core::AttemptId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "running")
        .unwrap();
    repository.recover_inflight_tasks().unwrap();
    drop(repository);

    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    coordinator.resume_task(&session, &task).await.unwrap();
    factory.handles.lock().unwrap()[0]
        .report_recovery_conflict("dirty worktree cannot prove a safe base");
    coordinator.reconcile_worker_events().await.unwrap();

    assert_eq!(coordinator.task_state(&task).unwrap(), "blocked");
    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .event_records_after(0)
            .unwrap()
            .iter()
            .any(|event| event.event == RuntimeEvent::TaskBlocked)
    );
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .attempt_terminal_json_for_task(&task)
            .unwrap()
            .as_deref(),
        Some(r#"{"reason":"recovery_conflict"}"#)
    );
}

#[tokio::test]
async fn cancellation_closes_the_active_attempt_before_a_restart() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &task).await.unwrap();
    let attempt = factory.starts.lock().unwrap()[0].attempt_id.clone();

    coordinator
        .cancel_task(&session, &task, false)
        .await
        .unwrap();
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.attempt_state(&attempt).unwrap(), "cancelled");
    assert!(repository.attempt_ended_at(&attempt).unwrap().is_some());
    drop(repository);

    let mut repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.recover_inflight_tasks().unwrap(), 0);
    assert_eq!(repository.attempt_state(&attempt).unwrap(), "cancelled");
}

#[tokio::test]
async fn coordinator_persists_worker_failure_reported_by_the_factory() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(FailingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    coordinator.start_worker(&session, &root).await.unwrap();
    coordinator.reconcile_worker_events().await.unwrap();

    assert_eq!(coordinator.task_state(&root).unwrap(), "failed");
    let terminal = RuntimeRepository::open(&database)
        .unwrap()
        .attempt_terminal_json_for_task(&root)
        .unwrap()
        .expect("worker failure must persist terminal evidence");
    let terminal: serde_json::Value = serde_json::from_str(&terminal).unwrap();
    assert_eq!(terminal["reason"], "worker_failed");
    assert_eq!(terminal["error"], "provider disconnected");
}

#[tokio::test]
async fn resident_admission_persists_and_restores_the_fairness_cursor() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();

    coordinator.start_worker(&session, &child).await.unwrap();
    let in_memory_cursor = coordinator.resident_admission_cursor();
    let cursor = RuntimeRepository::open(&database)
        .unwrap()
        .admission_cursor("resident:global")
        .unwrap();
    assert!(cursor.is_some());
    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .has_active_lease_prefix(&child, "resident:")
            .unwrap()
    );
    assert_eq!(cursor.as_ref().unwrap().sequence, in_memory_cursor.sequence);
    drop(coordinator);

    let reopened = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    assert_eq!(reopened.resident_admission_cursor(), in_memory_cursor);
    drop(reopened);
}

#[tokio::test]
async fn global_resident_capacity_leaves_excess_child_queued() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    // One past the cap, whatever the cap is, so this survives a default change.
    let capacity = usize::from(ResourceCoordinator::DEFAULT_GLOBAL_RESIDENT_SUBAGENTS);
    let mut running = Vec::new();
    for _ in 0..capacity {
        let session = coordinator.create_session().unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let child = coordinator.spawn_child(&session, &root).await.unwrap();
        coordinator.start_worker(&session, &child).await.unwrap();
        running.push((session, child));
    }

    // Admitting each child as it spawns keeps the store's separate queued-task
    // gate out of the way, so this test only exercises the resident capacity.
    let (session, child) = {
        let session = coordinator.create_session().unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let child = coordinator.spawn_child(&session, &root).await.unwrap();
        (session, child)
    };
    assert!(coordinator.start_worker(&session, &child).await.is_err());
    assert_eq!(coordinator.task_state(&child).unwrap(), "queued");
}

#[tokio::test]
async fn releasing_a_resident_lease_admits_a_queued_child() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    // One past the cap, whatever the cap is, so this survives a default change.
    let capacity = usize::from(ResourceCoordinator::DEFAULT_GLOBAL_RESIDENT_SUBAGENTS);
    let mut children = Vec::new();
    for _ in 0..capacity {
        let session = coordinator.create_session().unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let child = coordinator.spawn_child(&session, &root).await.unwrap();
        coordinator.start_worker(&session, &child).await.unwrap();
        children.push((session, child));
    }
    // Admitting each child as it spawns keeps the store's separate queued-task
    // gate out of the way, so this test only exercises the resident capacity.
    let (queued_session, queued_child) = {
        let session = coordinator.create_session().unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let child = coordinator.spawn_child(&session, &root).await.unwrap();
        (session, child)
    };
    assert!(
        coordinator
            .start_worker(&queued_session, &queued_child)
            .await
            .is_err()
    );

    // Freeing one resident slot must release its capacity so the queued child
    // becomes admissible. This pins the `release_resident_lease` bookkeeping
    // that the lock-order fix narrowed without changing its observable effect.
    let (victim_session, victim_child) = &children[0];
    coordinator
        .cancel_task(victim_session, victim_child, false)
        .await
        .unwrap();

    coordinator
        .start_worker(&queued_session, &queued_child)
        .await
        .unwrap();
    assert_eq!(coordinator.task_state(&queued_child).unwrap(), "running");
}

#[tokio::test]
async fn fair_resident_grant_is_retained_for_the_selected_queued_child() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    // One past the cap, whatever the cap is, so this survives a default change.
    let capacity = usize::from(ResourceCoordinator::DEFAULT_GLOBAL_RESIDENT_SUBAGENTS);
    let mut children = Vec::new();
    for _ in 0..capacity {
        let session = coordinator.create_session().unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let child = coordinator.spawn_child(&session, &root).await.unwrap();
        coordinator.start_worker(&session, &child).await.unwrap();
        children.push((session, child));
    }
    // Admitting each child as it spawns keeps the store's separate queued-task
    // gate out of the way, so this test only exercises the resident capacity.
    let (waiting_session, waiting_child) = {
        let session = coordinator.create_session().unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let child = coordinator.spawn_child(&session, &root).await.unwrap();
        (session, child)
    };
    assert!(
        coordinator
            .start_worker(&waiting_session, &waiting_child)
            .await
            .is_err()
    );

    let (released_session, released_child) = &children[0];
    coordinator
        .cancel_task(released_session, released_child, false)
        .await
        .unwrap();
    let later_session = coordinator.create_session().unwrap();
    let later_root = coordinator.root_task_id(&later_session).unwrap();
    let later_child = coordinator
        .spawn_child(&later_session, &later_root)
        .await
        .unwrap();

    assert!(
        coordinator
            .start_worker(&later_session, &later_child)
            .await
            .is_err()
    );
    coordinator
        .start_worker(&waiting_session, &waiting_child)
        .await
        .unwrap();
    assert_eq!(coordinator.task_state(&waiting_child).unwrap(), "running");
    assert_eq!(coordinator.task_state(&later_child).unwrap(), "queued");
}

#[tokio::test]
async fn queued_capacity_rejects_without_persisting_a_child_task() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    for _ in 0..RuntimeCoordinator::DEFAULT_GLOBAL_QUEUED_SUBAGENTS {
        let session = coordinator.create_session().unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        coordinator.spawn_child(&session, &root).await.unwrap();
    }
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    assert!(matches!(
        coordinator.spawn_child(&session, &root).await,
        Err(yi_agent_store::runtime::RuntimeCoordinatorError::QueueCapacityExceeded)
    ));
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .queued_task_count()
            .unwrap(),
        64
    );
}

#[tokio::test]
async fn coordinator_retries_a_terminal_task_as_a_new_running_attempt() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();
    coordinator
        .cancel_task(&session, &root, false)
        .await
        .unwrap();

    coordinator.retry_task(&session, &root).await.unwrap();

    assert_eq!(coordinator.task_state(&root).unwrap(), "running");
}

#[tokio::test]
async fn draining_rejects_all_new_runtime_admissions() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    coordinator.begin_draining().await.unwrap();

    assert!(coordinator.create_session().is_err());
    assert!(coordinator.spawn_child(&session, &root).await.is_err());
    assert!(coordinator.start_worker(&session, &root).await.is_err());
    assert!(coordinator.retry_task(&session, &root).await.is_err());
    assert!(coordinator.resume_task(&session, &root).await.is_err());
}

#[tokio::test]
async fn draining_is_persisted_before_safe_checkpoint_requests() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(PauseRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    coordinator.begin_draining().await.unwrap();
    coordinator.request_safe_checkpoints().await.unwrap();

    let events = RuntimeRepository::open(&database)
        .unwrap()
        .event_records_after(0)
        .unwrap();
    let draining = events
        .iter()
        .position(|event| event.event == RuntimeEvent::RuntimeDraining)
        .expect("draining must be persisted before checkpoint requests");
    let pause_requested = events
        .iter()
        .position(|event| event.event == RuntimeEvent::TaskPauseRequested)
        .expect("safe checkpoint request must be persisted");
    assert!(draining < pause_requested);

    factory.handles.lock().unwrap()[0].report_paused();
    coordinator.reconcile_worker_events().await.unwrap();
    assert_eq!(coordinator.task_state(&root).unwrap(), "paused");
}

#[tokio::test]
async fn draining_interrupts_unacknowledged_workers_after_the_grace_deadline() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();
    let cancellation = coordinator
        .worker_cancellation(&session, &root)
        .await
        .unwrap();

    coordinator.begin_draining().await.unwrap();
    coordinator.request_safe_checkpoints().await.unwrap();
    coordinator
        .interrupt_unacknowledged_workers()
        .await
        .unwrap();

    assert!(cancellation.is_cancelled());
    assert_eq!(coordinator.task_state(&root).unwrap(), "recovery_required");
    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .event_records_after(0)
            .unwrap()
            .iter()
            .any(|event| event.event == RuntimeEvent::TaskRecoveryRequired)
    );
}

#[tokio::test]
async fn graceful_stop_waits_for_a_cooperative_safe_checkpoint() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(PauseRecordingFactory::default());
    let coordinator = Arc::new(RuntimeCoordinator::open(&database, factory.clone()).unwrap());
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    let reporter = factory.handles.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        reporter.lock().unwrap()[0].report_paused();
    });
    let summary = coordinator
        .graceful_stop(RuntimeStopOptions {
            grace: Duration::from_millis(100),
        })
        .await
        .unwrap();

    assert_eq!(summary.paused, 1);
    assert_eq!(summary.recovery_required, 0);
    assert_eq!(coordinator.task_state(&root).unwrap(), "paused");
}

#[tokio::test]
async fn coordinator_persists_pause_only_after_worker_safe_checkpoint_acknowledgement() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(PauseRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    coordinator.start_worker(&session, &root).await.unwrap();
    coordinator.pause_task(&session, &root).await.unwrap();

    assert_eq!(coordinator.task_state(&root).unwrap(), "running");
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&root).unwrap(), "running");
    assert!(
        repository
            .event_records_after(0)
            .unwrap()
            .iter()
            .any(|record| record.event == RuntimeEvent::TaskPauseRequested)
    );
    drop(repository);

    assert!(coordinator.resume_task(&session, &root).await.is_err());
    assert_eq!(coordinator.task_state(&root).unwrap(), "running");

    factory.handles.lock().unwrap()[0].report_paused();
    coordinator.reconcile_worker_events().await.unwrap();

    assert_eq!(coordinator.task_state(&root).unwrap(), "paused");
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&root).unwrap(), "paused");
    assert!(
        repository
            .event_records_after(0)
            .unwrap()
            .iter()
            .any(|record| record.event == RuntimeEvent::TaskPaused)
    );

    coordinator.resume_task(&session, &root).await.unwrap();
    assert_eq!(coordinator.task_state(&root).unwrap(), "running");
}

#[tokio::test]
async fn coordinator_persists_an_external_override_only_after_worker_consumes_it() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    coordinator
        .send_user_override(&root, "continue with the fix".into())
        .await
        .unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    let initial = factory.starts.lock().unwrap()[0]
        .initial_user_messages
        .clone();
    assert_eq!(initial.len(), 1);
    let message_id = initial[0].id.clone();
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .mailbox_message_delivered_at(&message_id)
            .unwrap(),
        None
    );

    factory.handles.lock().unwrap()[0].report_message_consumed(message_id.clone());
    coordinator.reconcile_worker_events().await.unwrap();

    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .mailbox_message_delivered_at(&message_id)
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn retry_replays_an_unconsumed_external_override_but_not_an_acknowledged_one() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    coordinator
        .send_user_override(&root, "keep the existing scope".into())
        .await
        .unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();
    coordinator
        .cancel_task(&session, &root, false)
        .await
        .unwrap();
    coordinator.retry_task(&session, &root).await.unwrap();

    let message_id = {
        let starts = factory.starts.lock().unwrap();
        assert_eq!(starts.len(), 2);
        assert_eq!(starts[1].initial_user_messages.len(), 1);
        starts[1].initial_user_messages[0].id.clone()
    };

    factory.handles.lock().unwrap()[1].report_message_consumed(message_id);
    coordinator.reconcile_worker_events().await.unwrap();
    coordinator
        .cancel_task(&session, &root, false)
        .await
        .unwrap();
    coordinator.retry_task(&session, &root).await.unwrap();

    assert!(
        factory.starts.lock().unwrap()[2]
            .initial_user_messages
            .is_empty()
    );
}

#[test]
fn watchdog_terminal_is_durable_once_and_releases_every_lease() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = yi_agent_core::TaskId::new();
    let attempt = yi_agent_core::AttemptId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "running")
        .unwrap();
    repository
        .record_recovery_context(
            &task,
            &attempt,
            "workspace:watchdog",
            "worktree:watchdog",
            r#"{"git_head":"test"}"#,
            r#"{"state":"available"}"#,
        )
        .unwrap();

    let timestamp = DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let evidence = WatchdogEvidence {
        last_meaningful_event_id: Some(42),
        last_meaningful_at: timestamp,
        elapsed_secs: 301,
        current_wait: Some(WatchdogResourceWait {
            resource_key: "llm:test".into(),
            queued_at: timestamp,
        }),
    };
    let event_id = repository
        .record_watchdog_terminal(&task, &attempt, WatchdogTerminal::Stalled, &evidence)
        .unwrap();
    assert!(event_id.is_some());
    assert_eq!(repository.task_state(&task).unwrap(), "stalled");
    assert_eq!(repository.attempt_state(&attempt).unwrap(), "stalled");
    assert!(repository.attempt_ended_at(&attempt).unwrap().is_some());
    let terminal: serde_json::Value = serde_json::from_str(
        &repository
            .attempt_terminal_json_for_task(&task)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        terminal["watchdog"],
        serde_json::to_value(&evidence).unwrap()
    );
    assert_eq!(terminal["outcome"]["kind"], "stalled");
    assert!(
        !repository
            .has_active_lease_prefix(&task, "workspace:")
            .unwrap()
    );
    assert!(
        !repository
            .has_active_lease_prefix(&task, "worktree:")
            .unwrap()
    );

    // A repeated watchdog pass is a no-op: it cannot append a second terminal event.
    assert_eq!(
        repository
            .record_watchdog_terminal(&task, &attempt, WatchdogTerminal::Stalled, &evidence)
            .unwrap(),
        None
    );
    let stalled_events = repository
        .event_records_after(0)
        .unwrap()
        .into_iter()
        .filter(|event| event.event == RuntimeEvent::TaskStalled)
        .collect::<Vec<_>>();
    assert_eq!(stalled_events.len(), 1);
    assert_eq!(stalled_events[0].payload_json, terminal.to_string());
}

#[tokio::test]
async fn runtime_watchdog_stalls_a_running_worker_once() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &task).await.unwrap();

    let timestamp = DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let evidence = WatchdogEvidence {
        last_meaningful_event_id: None,
        last_meaningful_at: timestamp,
        elapsed_secs: 301,
        current_wait: None,
    };
    assert!(
        coordinator
            .record_watchdog_terminal(&session, &task, WatchdogTerminal::Stalled, evidence.clone())
            .await
            .unwrap()
    );

    assert_eq!(coordinator.task_state(&task).unwrap(), "stalled");
    assert!(
        factory.handles.lock().unwrap()[0]
            .cancellation_token()
            .is_cancelled()
    );
    let terminal: serde_json::Value = serde_json::from_str(
        &RuntimeRepository::open(&database)
            .unwrap()
            .attempt_terminal_json_for_task(&task)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        terminal["watchdog"],
        serde_json::to_value(&evidence).unwrap()
    );
    assert!(
        !coordinator
            .record_watchdog_terminal(&session, &task, WatchdogTerminal::Stalled, evidence)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn runtime_watchdog_can_timeout_a_queued_resource_wait() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();
    let timestamp = DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    assert!(
        coordinator
            .record_watchdog_terminal(
                &session,
                &task,
                WatchdogTerminal::TimedOut(TimeoutKind::Deadline),
                WatchdogEvidence {
                    last_meaningful_event_id: None,
                    last_meaningful_at: timestamp,
                    elapsed_secs: 60,
                    current_wait: Some(WatchdogResourceWait {
                        resource_key: "resident:global".into(),
                        queued_at: timestamp,
                    }),
                },
            )
            .await
            .unwrap()
    );
    assert_eq!(coordinator.task_state(&task).unwrap(), "timed_out");
}

#[tokio::test]
async fn a_watchdog_timed_out_parent_cascades_and_releases_its_childs_lease() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let parent = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &parent).await.unwrap();
    // The coding child claims its workspace lease while running.
    coordinator.start_worker(&session, &child).await.unwrap();

    // The brief's skeleton asserted on a coordinator-level `has_active_lease_prefix`,
    // which does not exist; this file's fixtures read leases from a
    // `RuntimeRepository` handle instead.
    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .has_active_lease_prefix(&child, "workspace:")
            .unwrap(),
        "fixture requires the child to hold a workspace lease"
    );

    let timestamp = DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    assert!(
        coordinator
            .record_watchdog_terminal(
                &session,
                &parent,
                WatchdogTerminal::TimedOut(TimeoutKind::WallClock),
                WatchdogEvidence {
                    last_meaningful_event_id: None,
                    last_meaningful_at: timestamp,
                    elapsed_secs: 301,
                    current_wait: None,
                },
            )
            .await
            .unwrap()
    );

    assert_eq!(coordinator.task_state(&parent).unwrap(), "timed_out");
    assert_eq!(coordinator.task_state(&child).unwrap(), "cancelled");
    assert!(
        !RuntimeRepository::open(&database)
            .unwrap()
            .has_active_lease_prefix(&child, "workspace:")
            .unwrap(),
        "the cascaded child must release its workspace lease"
    );
}

/// Delivering is a settled terminal transition, so it cascades the delivered
/// task's own live descendants.
///
/// The delivered child here is itself the parent of a running grandchild. When
/// the delivery lands the child completes, the reducer cancels the live
/// grandchild in memory (and cancels its worker), and the returned victim
/// list is the only report that grandchild will ever produce — `reconcile`
/// skips tasks it already finds terminal. The coordinator must persist the
/// grandchild as `cancelled` and release its lease instead of discarding the
/// list.
#[tokio::test]
async fn a_delivery_cascades_and_releases_its_childs_lease() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let delivered = coordinator.spawn_child(&session, &root).await.unwrap();
    coordinator
        .start_worker(&session, &delivered)
        .await
        .unwrap();
    let workspace = factory.starts.lock().unwrap()[0]
        .workspace_lease_id
        .clone()
        .unwrap();
    let grandchild = coordinator.spawn_child(&session, &delivered).await.unwrap();
    coordinator
        .start_worker(&session, &grandchild)
        .await
        .unwrap();
    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .has_active_lease_prefix(&grandchild, "workspace:")
            .unwrap(),
        "fixture requires the grandchild to hold a workspace lease"
    );

    // The child delivers a commit; that is already its terminal transition.
    let delivery = DeliveryReport::coding("deadbeef", "main", workspace, "cargo test -p delivered");
    factory
        .handles
        .lock()
        .unwrap()
        .first()
        .unwrap()
        .report_delivery(delivery.clone());
    coordinator.reconcile_worker_events().await.unwrap();

    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&delivered)
            .unwrap(),
        "completed"
    );
    assert_eq!(
        coordinator.task_state(&grandchild).unwrap(),
        "cancelled",
        "the cascaded grandchild must be durably cancelled, not left running"
    );
    assert!(
        !RuntimeRepository::open(&database)
            .unwrap()
            .has_active_lease_prefix(&grandchild, "workspace:")
            .unwrap(),
        "the cascaded grandchild must release its workspace lease"
    );
}

/// A later start of a non-terminal parent must not strand a live descendant.
///
/// The parent is paused (pausing never cascades) and then resumed, which sends
/// it back through `start_worker`. When that provider start fails, the
/// supervisor fails the parent and cascades the still-live child; the child's
/// worker is gone, so no reconcile event can ever report it again. The
/// coordinator must persist the child as `cancelled` and release its lease from
/// the id list the supervisor returns, not discard it.
#[tokio::test]
async fn a_factory_start_failure_on_a_resumed_parent_persists_and_releases_its_cascade() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(ScopedStartupErrorFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let parent = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &parent).await.unwrap();
    // Both start successfully, so the coding child claims its workspace lease.
    coordinator.start_worker(&session, &parent).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();
    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .has_active_lease_prefix(&child, "workspace:")
            .unwrap(),
        "fixture requires the child to hold a workspace lease"
    );

    // Pausing is not a terminal transition, so the live child survives it.
    coordinator.pause_task(&session, &parent).await.unwrap();
    factory.handles.lock().unwrap()[0].report_paused();
    coordinator.reconcile_worker_events().await.unwrap();
    assert_eq!(coordinator.task_state(&parent).unwrap(), "paused");
    assert_eq!(coordinator.task_state(&child).unwrap(), "running");

    // The resumed parent re-enters the factory, which now fails for it.
    factory.fail_for(&parent);
    assert!(coordinator.resume_task(&session, &parent).await.is_err());

    assert_eq!(coordinator.task_state(&parent).unwrap(), "failed");
    assert_eq!(
        coordinator.task_state(&child).unwrap(),
        "cancelled",
        "the cascaded child must be durably cancelled, not left running"
    );
    assert!(
        !RuntimeRepository::open(&database)
            .unwrap()
            .has_active_lease_prefix(&child, "workspace:")
            .unwrap(),
        "the cascaded child must release its workspace lease"
    );
}

#[test]
fn watchdog_terminal_variants_emit_their_distinct_event_kinds() {
    for (terminal, expected_state, expected_event) in [
        (
            WatchdogTerminal::TimedOut(TimeoutKind::WallClock),
            "timed_out",
            RuntimeEvent::TaskTimedOut,
        ),
        (
            WatchdogTerminal::BudgetExhausted(BudgetKind::Turns),
            "budget_exhausted",
            RuntimeEvent::TaskBudgetExhausted,
        ),
    ] {
        let session = RootSessionId::new();
        let task = yi_agent_core::TaskId::new();
        let attempt = yi_agent_core::AttemptId::new();
        let mut repository = RuntimeRepository::open(":memory:").unwrap();
        repository
            .create_task_with_attempt(&task, &session, &attempt, 1, "running")
            .unwrap();
        let timestamp = DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        repository
            .record_watchdog_terminal(
                &task,
                &attempt,
                terminal,
                &WatchdogEvidence {
                    last_meaningful_event_id: None,
                    last_meaningful_at: timestamp,
                    elapsed_secs: 1,
                    current_wait: None,
                },
            )
            .unwrap();

        assert_eq!(repository.task_state(&task).unwrap(), expected_state);
        let terminal: serde_json::Value = serde_json::from_str(
            &repository
                .attempt_terminal_json_for_task(&task)
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(terminal["outcome"]["kind"], expected_state);
        assert!(
            repository
                .event_records_after(0)
                .unwrap()
                .into_iter()
                .any(|event| event.event == expected_event)
        );
    }
}

#[test]
fn attempt_watchdog_snapshot_survives_a_repository_reopen() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = yi_agent_core::TaskId::new();
    let attempt = yi_agent_core::AttemptId::new();
    let timestamp = DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let limits = WatchdogLimits {
        max_turns: Some(30),
        max_tokens: Some(1_000),
        max_cost_micros: Some(2_000),
        max_wall_time_secs: Some(900),
        max_idle_time_secs: Some(300),
        max_resource_wait_secs: Some(60),
        max_provider_retries: Some(3),
        max_tool_retries: Some(2),
        max_rework_cycles: Some(2),
    };
    let usage = WatchdogUsage {
        turns: 4,
        tokens: 100,
        cost_micros: 30,
        provider_retries: 1,
        tool_retries: 0,
        rework_cycles: 0,
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
    };
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "running")
        .unwrap();
    repository
        .save_attempt_watchdog_snapshot(
            &task,
            &attempt,
            &limits,
            &usage,
            Some(42),
            timestamp,
            Some(&WatchdogResourceWait {
                resource_key: "llm:test".into(),
                queued_at: timestamp,
            }),
        )
        .unwrap();
    drop(repository);

    let persisted = RuntimeRepository::open(&database)
        .unwrap()
        .attempt_watchdog_snapshot(&attempt)
        .unwrap()
        .unwrap();
    assert_eq!(persisted.limits, limits);
    assert_eq!(persisted.observation.usage, usage);
    assert_eq!(persisted.last_meaningful_event_id, Some(42));
    assert_eq!(persisted.observation.last_meaningful_at, timestamp);
    assert_eq!(
        persisted.observation.resource_wait_started_at,
        Some(timestamp)
    );
    assert_eq!(
        persisted.current_wait,
        Some(WatchdogResourceWait {
            resource_key: "llm:test".into(),
            queued_at: timestamp,
        })
    );
}

#[tokio::test]
async fn coordinator_evaluates_a_persisted_watchdog_budget_once() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();
    let attempt: yi_agent_core::AttemptId = Connection::open(&database)
        .unwrap()
        .query_row(
            "SELECT active_attempt_id FROM tasks WHERE id = ?1",
            [task.to_string()],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
        .parse()
        .unwrap();
    let now = Utc::now();
    RuntimeRepository::open(&database)
        .unwrap()
        .save_attempt_watchdog_snapshot(
            &task,
            &attempt,
            &WatchdogLimits {
                max_turns: Some(1),
                max_tokens: None,
                max_cost_micros: None,
                max_wall_time_secs: None,
                max_idle_time_secs: None,
                max_resource_wait_secs: None,
                max_provider_retries: None,
                max_tool_retries: None,
                max_rework_cycles: None,
            },
            &WatchdogUsage {
                turns: 1,
                ..WatchdogUsage::default()
            },
            None,
            now,
            None,
        )
        .unwrap();

    assert_eq!(coordinator.evaluate_watchdogs(now).await.unwrap(), 1);
    assert_eq!(coordinator.task_state(&task).unwrap(), "budget_exhausted");
    assert_eq!(coordinator.evaluate_watchdogs(now).await.unwrap(), 0);
}

#[tokio::test]
async fn coordinator_seeds_watchdog_snapshots_for_root_and_child_attempts() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();
    let repository = RuntimeRepository::open(&database).unwrap();

    for task in [&root, &child] {
        let attempt: yi_agent_core::AttemptId = Connection::open(&database)
            .unwrap()
            .query_row(
                "SELECT active_attempt_id FROM tasks WHERE id = ?1",
                [task.to_string()],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
            .parse()
            .unwrap();
        let snapshot = repository
            .attempt_watchdog_snapshot(&attempt)
            .unwrap()
            .expect("new attempts have a watchdog snapshot");
        assert_eq!(snapshot.limits.max_turns, Some(5000));
        assert_eq!(snapshot.limits.max_wall_time_secs, Some(2_700));
        assert_eq!(snapshot.limits.max_idle_time_secs, Some(300));
        assert_eq!(snapshot.limits.max_provider_retries, Some(3));
        assert_eq!(snapshot.limits.max_tool_retries, Some(2));
        assert_eq!(snapshot.limits.max_rework_cycles, Some(2));
        assert_eq!(snapshot.observation.usage, WatchdogUsage::default());
        assert_eq!(snapshot.current_wait, None);
    }
}

#[tokio::test]
async fn coordinator_persists_worker_usage_and_meaningful_progress() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &task).await.unwrap();

    factory.handles.lock().unwrap()[0].report_provider_usage(11, 5, 3, 7);
    factory.handles.lock().unwrap()[0].report_provider_retry();
    factory.handles.lock().unwrap()[0].report_tool_retry();
    factory.handles.lock().unwrap()[0].report_meaningful_progress();
    coordinator.reconcile_worker_events().await.unwrap();

    let attempt: yi_agent_core::AttemptId = Connection::open(&database)
        .unwrap()
        .query_row(
            "SELECT active_attempt_id FROM tasks WHERE id = ?1",
            [task.to_string()],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
        .parse()
        .unwrap();
    let snapshot = RuntimeRepository::open(&database)
        .unwrap()
        .attempt_watchdog_snapshot(&attempt)
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.observation.usage.turns, 1);
    assert_eq!(snapshot.observation.usage.tokens, 16);
    assert_eq!(snapshot.observation.usage.provider_retries, 1);
    assert_eq!(snapshot.observation.usage.tool_retries, 1);
    assert!(snapshot.last_meaningful_event_id.is_some());
    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .event_records_after(0)
            .unwrap()
            .into_iter()
            .any(|event| event.event == RuntimeEvent::TaskProgress)
    );
}

#[tokio::test]
async fn coordinator_resolves_permission_with_a_daemon_owned_actor() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();
    let request = PermissionRequestId::new();
    coordinator.start_worker(&session, &task).await.unwrap();

    coordinator
        .request_permission(&session, &task, request.clone(), r#"{"tool":"shell"}"#)
        .await
        .unwrap();
    assert_eq!(
        coordinator.task_state(&task).unwrap(),
        "waiting_for_permission"
    );

    coordinator
        .resolve_permission(&request, PermissionDecision::Allow)
        .await
        .unwrap();

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.permission_request_state(&request).unwrap(),
        "allowed"
    );
    assert_eq!(repository.task_state(&task).unwrap(), "queued");
    let event = repository
        .event_records_after(0)
        .unwrap()
        .into_iter()
        .find(|event| event.event == RuntimeEvent::PermissionResolved)
        .expect("permission resolution is audited");
    assert!(event.payload_json.contains("local_user"));
    assert!(!event.payload_json.contains(&task.to_string()));
}

/// Resolves a prepared workdir while letting the root run elsewhere, so the
/// root's row and the child's resolved row never share a workspace path.
#[derive(Clone)]
struct PreparedWorkdirService {
    in_place: WorkerWorkspace,
    prepared: WorkerWorkspace,
}

impl WorkerWorkspaceProvider for PreparedWorkdirService {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(self.in_place.clone())
    }

    fn workspace_in(
        &self,
        _task_id: &TaskId,
        _workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(self.prepared.clone())
    }
}

impl WorkerWorkspaceRegistry for PreparedWorkdirService {
    fn register_prepared(&self, workspace: &WorkerWorkspace) {
        let _ = workspace;
    }

    fn observe_workdir(&self, _workdir: &std::path::Path) -> Result<WorkerWorkspace, WorkerError> {
        Ok(self.prepared.clone())
    }

    fn prepared_workspace_for_workdir(&self, workdir: &std::path::Path) -> Option<WorkerWorkspace> {
        (self.prepared.path == workdir).then(|| self.prepared.clone())
    }
}

#[tokio::test]
async fn a_coding_child_runs_in_the_workdir_its_parent_prepared() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let project_root = directory.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    initialize_git_repository(&project_root);
    let prepared = directory.path().join("prepared-child");
    std::fs::create_dir_all(&prepared).unwrap();
    // A real prepared workdir comes from `git worktree add`, so it is a git
    // checkout with a HEAD. The fixture has to match that or it would model a
    // state the runtime now refuses.
    initialize_git_repository(&prepared);
    let workspace = WorkerWorkspace {
        lease_id: WorkspaceLeaseId::new(),
        repository_root: project_root.clone(),
        path: prepared.clone(),
        branch: "feat/yi-agent-prepared-child".into(),
        parent_branch: "main".into(),
        base_commit: "0123456789abcdef0123456789abcdef01234567".into(),
    };
    let service = Arc::new(PreparedWorkdirService {
        in_place: WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: project_root.clone(),
            path: project_root.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        },
        prepared: workspace.clone(),
    });
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(service.clone() as Arc<dyn WorkerWorkspaceProvider>),
        workspace_registry: Some(service as Arc<dyn WorkerWorkspaceRegistry>),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    // The parent prepared this directory and handed over its path; the runtime
    // must resolve it, not create a `.worktrees/...` directory of its own.
    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "implement".into(),
            ChildWriteMode::Coding,
            None,
            Some(prepared.clone()),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    let starts = factory.starts.lock().unwrap();
    let started = starts
        .iter()
        .find(|start| start.task_id == child)
        .expect("the child worker started");
    assert_eq!(
        started.workspace.as_ref().map(|workspace| &workspace.path),
        Some(&prepared)
    );
    assert!(
        !prepared.join(".worktrees").exists(),
        "no worktree was created"
    );
}

#[tokio::test]
async fn a_root_runs_in_the_project_directory_without_creating_a_worktree() {
    let directory = TempDir::new().unwrap();
    let project_root = directory.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let database = directory.path().join("runtime.sqlite");
    let starts = Arc::new(Mutex::new(Vec::new()));
    let factory = Arc::new(WorkspaceObservingFactory {
        starts: Arc::clone(&starts),
        handles: Arc::new(Mutex::new(Vec::new())),
        workspace_service: Arc::new(StaticWorkspaceService {
            workspace: WorkerWorkspace {
                lease_id: WorkspaceLeaseId::new(),
                repository_root: project_root.clone(),
                path: project_root.clone(),
                branch: String::new(),
                parent_branch: String::new(),
                base_commit: String::new(),
            },
        }),
        workspace_registry: None,
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    coordinator.start_worker(&session, &root).await.unwrap();

    let starts = starts.lock().unwrap();
    assert_eq!(
        starts[0]
            .workspace
            .as_ref()
            .map(|workspace| &workspace.path),
        Some(&project_root),
        "a root runs in the project directory itself"
    );
    assert!(!project_root.join(".worktrees").exists());
}

#[tokio::test]
async fn mode_only_changes_write_access_not_the_directory() {
    let directory = TempDir::new().unwrap();
    let project_root = directory.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let database = directory.path().join("runtime.sqlite");
    let starts = Arc::new(Mutex::new(Vec::new()));
    let service = Arc::new(StaticWorkspaceService {
        workspace: WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: project_root.clone(),
            path: project_root.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        },
    });
    let factory = Arc::new(WorkspaceObservingFactory {
        starts: Arc::clone(&starts),
        handles: Arc::new(Mutex::new(Vec::new())),
        workspace_service: service.clone() as Arc<dyn WorkerWorkspaceProvider>,
        workspace_registry: Some(service as Arc<dyn WorkerWorkspaceRegistry>),
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    // The parent handed over a workdir; the mode alone must not change where
    // the child runs.
    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "audit".into(),
            ChildWriteMode::ReadOnly,
            None,
            Some(project_root.clone()),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    let starts = starts.lock().unwrap();
    let started = starts.iter().find(|start| start.task_id == child).unwrap();
    assert_eq!(
        started.workspace.as_ref().map(|workspace| &workspace.path),
        Some(&project_root),
        "a read-only child still runs in its position, not a generated directory"
    );
    assert_eq!(started.workspace_mode, ChildWriteMode::ReadOnly);
    assert!(!project_root.join(".worktrees").exists());
}

#[tokio::test]
async fn a_relative_workdir_resolves_against_the_parents_position() {
    // A parent typically says `workdir: "."` or names a subdirectory. The daemon
    // must resolve that against the parent's own workdir, not its own cwd.
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let project_root = directory.path().join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    initialize_git_repository(&project_root);
    let child_dir = project_root.join("sub");
    std::fs::create_dir_all(&child_dir).unwrap();
    initialize_git_repository(&child_dir);
    let service = Arc::new(StaticWorkspaceService {
        workspace: WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: project_root.clone(),
            path: project_root.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        },
    });
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(service.clone() as Arc<dyn WorkerWorkspaceProvider>),
        workspace_registry: Some(service as Arc<dyn WorkerWorkspaceRegistry>),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "implement".into(),
            ChildWriteMode::Coding,
            None,
            Some(std::path::PathBuf::from("sub")),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    let starts = factory.starts.lock().unwrap();
    let child_start = starts
        .iter()
        .find(|start| start.task_id == child)
        .expect("the coding child started");
    assert_eq!(
        child_start
            .workspace
            .as_ref()
            .map(|workspace| &workspace.path),
        Some(&child_dir),
        "a relative workdir is resolved against the parent's position"
    );
}

#[tokio::test]
async fn read_only_child_runs_in_place_without_a_workspace_row() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let repository_root = directory.path().join("repo");
    std::fs::create_dir(&repository_root).unwrap();
    initialize_git_repository(&repository_root);
    let service = Arc::new(GitWorkspaceService::new(repository_root.clone()));
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(service.clone() as Arc<dyn WorkerWorkspaceProvider>),
        workspace_registry: Some(service as Arc<dyn WorkerWorkspaceRegistry>),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    // `spawn_child` defaults to read-only, so the child must run in place.
    let child = coordinator.spawn_child(&session, &root).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    let _repository = RuntimeRepository::open(&database).unwrap();

    let starts = factory.starts.lock().unwrap();
    let root_workspace = starts[0]
        .workspace
        .as_ref()
        .expect("root worker owns a workspace");
    let child_workspace = starts[1]
        .workspace
        .as_ref()
        .expect("read-only child still receives a workspace");
    assert_eq!(child_workspace.path, root_workspace.path);
    assert!(child_workspace.branch.is_empty());
    assert_eq!(starts[1].workspace_mode, ChildWriteMode::ReadOnly);
}

/// A read-only child in a plain directory must start and finish. It never
/// writes, so there is nothing to recover or deliver, and the git requirement
/// that gates a coding child does not apply to it.
#[tokio::test]
async fn non_git_read_only_child_starts_and_completes() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let plain = directory.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(Arc::new(NonGitWorkspaceService {
            repository_root: plain.clone(),
        })),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    // A non-git root has no worktree to provision, so it attaches in place as a
    // read-only root; `create_session` would ask the factory for a worktree.
    let attached = coordinator
        .attach_application_root("non-git-read-only", &plain, &[], None)
        .await
        .unwrap();
    let session = attached.session_id.clone();
    let root = attached.root_task_id.clone();
    // The attached root is the session container: it owns delegation and never
    // runs a daemon worker (design §4.1). Only the child below is an execution.

    let child = coordinator.spawn_child(&session, &root).await.unwrap();
    coordinator
        .start_worker(&session, &child)
        .await
        .expect("a read-only child has no worktree to recover into");

    // Reporting a plain text result is how a read-only worker finishes. The
    // handle list is the file's established seam (see
    // `one_supervisors_failure_does_not_discard_another_sessions_completion`),
    // and the child is the second start because the root started first.
    let handles = factory.handles.lock().unwrap().clone();
    assert_eq!(handles.len(), 1, "only the read-only child runs a worker");
    handles[0].report_completed("the investigation finished");
    coordinator.reconcile_worker_events().await.unwrap();

    let state = RuntimeRepository::open(&database)
        .unwrap()
        .task_state(&child)
        .unwrap();
    assert_eq!(
        state, "completed_no_changes",
        "a read-only child must not fail"
    );
}

/// A plain directory is not a git worktree, so the daemon has no repository
/// root to fall back to. A read-only child still must not be gated on it: it
/// never uses the workdir it was handed, and refusing it is exactly the poor
/// experience this change removes.
#[tokio::test]
async fn non_git_read_only_child_accepts_an_explicit_workdir() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let plain = directory.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(Arc::new(NonGitWorkspaceService {
            repository_root: plain.clone(),
        })),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let attached = coordinator
        .attach_application_root("non-git-read-only-workdir", &plain, &[], None)
        .await
        .unwrap();
    let session = attached.session_id;
    let root = attached.root_task_id;
    // No root worker: the container is not an execution.

    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "read the plain directory".into(),
            ChildWriteMode::ReadOnly,
            None,
            Some(plain),
            None,
            None,
            None,
        )
        .await
        .expect("a read-only child must not be gated on git");
    coordinator.start_worker(&session, &child).await.unwrap();
}

#[tokio::test]
async fn non_git_application_root_can_be_reattached() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let application_root = directory.path().join("not-a-repo");
    std::fs::create_dir(&application_root).unwrap();
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(Arc::new(NonGitWorkspaceService {
            repository_root: application_root.clone(),
        })),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();

    let first = coordinator
        .attach_application_root("non-git-project", &application_root, &[], None)
        .await
        .unwrap();
    // Reattaching the same non-git root must stay idempotent even though it
    // keeps no `task_workspaces` row.
    let second = coordinator
        .attach_application_root("non-git-project", &application_root, &[], None)
        .await
        .unwrap();

    assert_eq!(second.session_id, first.session_id);
    assert_eq!(second.root_task_id, first.root_task_id);
    assert_eq!(second.workspace.path, application_root);
    assert!(second.workspace.branch.is_empty());
}

/// A task whose owning daemon is gone can never progress: nothing in the
/// system moves `paused`/`queued`/`running` rows that no live supervisor holds.
/// These are exactly the rows that pile up across restarts.
fn seed_orphan(
    repository: &mut RuntimeRepository,
    session: &RootSessionId,
    state: &str,
    idempotency_key: &str,
    attachment_state: Option<&str>,
) -> (TaskId, AttemptId) {
    let task = TaskId::new();
    let attempt = AttemptId::new();
    repository
        .create_task_with_attempt(&task, session, &attempt, 1, state)
        .unwrap();
    if let Some(attachment_state) = attachment_state {
        repository
            .record_application_root_attachment(
                idempotency_key,
                session,
                &task,
                "digest",
                "secret",
                "/tmp/project",
            )
            .unwrap();
        if attachment_state == "detached" {
            repository.detach_application_root(session, &task).unwrap();
        }
    }
    (task, attempt)
}

/// An execution child under a session root.
///
/// Orphan reclaim applies to executions, not to the container root: the root is
/// governed by its container record (a `detached` binding may be rebound), while
/// a child's owner really can be gone.
fn seed_orphan_child(
    repository: &mut RuntimeRepository,
    session: &RootSessionId,
    parent: &TaskId,
    state: &str,
) -> (TaskId, AttemptId) {
    let task = TaskId::new();
    let attempt = AttemptId::new();
    repository
        .create_child_task_with_attempt(&task, session, parent, 1, &attempt, 1, state)
        .unwrap();
    (task, attempt)
}

#[test]
fn reclaim_cancels_tasks_whose_application_root_detached() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();

    let session = RootSessionId::new();
    let (root, _) = seed_orphan(
        &mut repository,
        &session,
        "paused",
        "detached-project",
        Some("detached"),
    );
    let (task, attempt) = seed_orphan_child(&mut repository, &session, &root, "paused");

    assert_eq!(repository.task_state(&task).unwrap(), "paused");
    assert_eq!(repository.reclaim_orphaned_tasks(0).unwrap(), 1);
    assert_eq!(repository.task_state(&task).unwrap(), "cancelled");
    assert_eq!(repository.attempt_state(&attempt).unwrap(), "cancelled");
    // The session root itself is not an orphan: detach closes the current binding,
    // it does not close the session (design §5.3). Reaping it here would delete
    // the container a rebinding host is about to reuse.
    assert_eq!(repository.task_state(&root).unwrap(), "paused");
    // Idempotent: a second sweep finds nothing left to reclaim.
    assert_eq!(repository.reclaim_orphaned_tasks(0).unwrap(), 0);
}

#[test]
fn reclaim_leaves_tasks_with_a_live_attachment_alone() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();

    let session = RootSessionId::new();
    let (task, _) = seed_orphan(
        &mut repository,
        &session,
        "running",
        "live-project",
        Some("attached"),
    );

    assert_eq!(repository.reclaim_orphaned_tasks(0).unwrap(), 0);
    assert_eq!(repository.task_state(&task).unwrap(), "running");
}

#[test]
fn reclaim_respects_the_grace_window_for_attachmentless_tasks() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();

    // No attachment row at all: a root that is still booting looks like this,
    // so it must survive the grace window and only lapse once it is old.
    let session = RootSessionId::new();
    let (task, _) = seed_orphan(&mut repository, &session, "queued", "booting", None);

    assert_eq!(repository.reclaim_orphaned_tasks(3_600).unwrap(), 0);
    assert_eq!(repository.task_state(&task).unwrap(), "queued");
    assert_eq!(repository.reclaim_orphaned_tasks(0).unwrap(), 1);
    assert_eq!(repository.task_state(&task).unwrap(), "cancelled");
}

#[test]
fn reclaim_preserves_the_partial_report_and_releases_leases() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();

    let session = RootSessionId::new();
    let (root, _) = seed_orphan(
        &mut repository,
        &session,
        "paused",
        "half-done",
        Some("detached"),
    );
    let (task, attempt) = seed_orphan_child(&mut repository, &session, &root, "paused");
    repository
        .transition_task_and_attempt_with_terminal(
            &task,
            &attempt,
            "paused",
            RuntimeEvent::TaskPaused,
            r#"{"kind":"text_completion","report":"I got halfway through the refactor"}"#,
        )
        .unwrap();

    repository.reclaim_orphaned_tasks(0).unwrap();

    let terminal = repository
        .attempt_terminal_json_for_task(&task)
        .unwrap()
        .expect("reclaim records a terminal payload");
    let terminal: serde_json::Value = serde_json::from_str(&terminal).unwrap();
    assert_eq!(terminal["reason"], "reclaimed_orphan");
    assert_eq!(terminal["previous_state"], "paused");
    assert_eq!(
        terminal["report"], "I got halfway through the refactor",
        "the truncated report must survive the reclaim"
    );
}

#[test]
fn reclaim_abandons_recovery_required_tasks_with_nothing_to_resume() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();

    // A detached session parks its interrupted *execution* in
    // `recovery_required`, a terminal state, with no checkpoint and no workspace
    // lease: nothing can ever resume it and nothing owns it.
    let session = RootSessionId::new();
    let (root, _) = seed_orphan(
        &mut repository,
        &session,
        "queued",
        "empty-recovery",
        Some("attached"),
    );
    let (task, _) = seed_orphan_child(&mut repository, &session, &root, "running");
    repository.recover_inflight_tasks().unwrap();
    assert_eq!(repository.task_state(&task).unwrap(), "recovery_required");
    repository.detach_application_root(&session, &root).unwrap();

    assert_eq!(repository.reclaim_orphaned_tasks(0).unwrap(), 1);
    assert_eq!(repository.task_state(&task).unwrap(), "cancelled");
    assert_eq!(
        repository.task_state(&root).unwrap(),
        "queued",
        "the container root survives a detached binding"
    );
}

#[test]
fn reclaim_keeps_recovery_required_tasks_under_a_live_root() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();

    // The root is still attached, so hydration revives this execution and a user
    // can resume it even though it carries no checkpoint yet.
    let session = RootSessionId::new();
    let (root, _) = seed_orphan(
        &mut repository,
        &session,
        "queued",
        "live-recovery",
        Some("attached"),
    );
    let (task, _) = seed_orphan_child(&mut repository, &session, &root, "running");
    repository.recover_inflight_tasks().unwrap();
    assert_eq!(repository.task_state(&task).unwrap(), "recovery_required");

    assert_eq!(
        repository.reclaim_orphaned_tasks(0).unwrap(),
        0,
        "an attached root's recovery row is still the session's own task"
    );
    assert_eq!(repository.task_state(&task).unwrap(), "recovery_required");
}

#[test]
fn reclaim_keeps_recovery_required_tasks_that_can_still_resume() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();

    let session = RootSessionId::new();
    let (root, _) = seed_orphan(
        &mut repository,
        &session,
        "queued",
        "resumable",
        Some("attached"),
    );
    let (task, attempt) = seed_orphan_child(&mut repository, &session, &root, "running");
    repository
        .record_recovery_context(
            &task,
            &attempt,
            "workspace:project",
            "worktree:feature/recovery",
            r#"{"checkpoint":"before restart"}"#,
            r#"{"tool":"git","status":"clean"}"#,
        )
        .unwrap();
    repository.recover_inflight_tasks().unwrap();
    assert_eq!(repository.task_state(&task).unwrap(), "recovery_required");

    assert_eq!(
        repository.reclaim_orphaned_tasks(0).unwrap(),
        0,
        "a task with a checkpoint and a workspace lease is still resumable"
    );
    assert_eq!(repository.task_state(&task).unwrap(), "recovery_required");
}

#[tokio::test]
async fn an_autonomous_session_runs_in_the_given_worktree() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let worktree = directory.path().join("worktree");
    std::fs::create_dir(&worktree).unwrap();
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(Arc::new(StaticWorkspaceService {
            workspace: WorkerWorkspace {
                lease_id: WorkspaceLeaseId::new(),
                repository_root: worktree.clone(),
                path: worktree.clone(),
                branch: String::new(),
                parent_branch: String::new(),
                base_commit: String::new(),
            },
        })),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();

    let session = coordinator
        .create_autonomous_session("implement the plan".into(), worktree.clone())
        .await
        .unwrap();

    assert_eq!(
        coordinator.root_task_id(&session.session_id).unwrap(),
        session.root_task_id
    );
    let starts = factory.starts.lock().unwrap();
    let root_start = starts
        .iter()
        .find(|start| start.task_id == session.root_task_id)
        .expect("the root worker must have been started");
    assert_eq!(root_start.root_session_id, session.session_id);
    // The bound workdir reaches the worker: the workspace the runtime assigned is
    // the directory handed to `create_autonomous_session`, not some other path.
    assert_eq!(
        root_start.workspace.as_ref().map(|assigned| &assigned.path),
        Some(&worktree),
        "the worker must run in the workdir it was given"
    );
}

#[tokio::test]
async fn an_autonomous_session_rejects_a_missing_directory() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();

    let error = coordinator
        .create_autonomous_session(
            "implement the plan".into(),
            directory.path().join("does-not-exist"),
        )
        .await
        .unwrap_err();

    let message = error.to_string();
    assert!(
        message.contains("does not exist") || message.contains("not inside a git worktree"),
        "unexpected error: {message}"
    );
}

#[tokio::test]
async fn an_autonomous_session_refuses_a_workdir_that_is_not_a_git_worktree() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let workdir = directory.path().join("not-a-worktree");
    std::fs::create_dir(&workdir).unwrap();
    // `TMPDIR` sits inside this repository, so a bare directory here would be
    // read as part of it. A gitfile pointing at a missing gitdir makes the
    // directory exist while git refuses to see a worktree at it.
    std::fs::write(workdir.join(".git"), "gitdir: /nonexistent/yi-agent-test\n").unwrap();
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(Arc::new(GitWorkspaceService::new(workdir.clone()))),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();

    let error = coordinator
        .create_autonomous_session("implement the plan".into(), workdir)
        .await
        .unwrap_err();

    // The refusal comes from the git check, not from a silent in-place run. This
    // is the autonomous ROOT's worktree, refused by the worktree service before
    // any child exists, so it keeps the git-level wording rather than the child
    // precondition's `coding_requires_git` code.
    assert!(
        error.to_string().contains("not a git repository"),
        "unexpected error: {error}"
    );
    assert!(
        factory.starts.lock().unwrap().is_empty(),
        "no worker may start in a directory that is not a git worktree"
    );
}

#[tokio::test]
async fn an_empty_objective_is_rejected() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let worktree = directory.path().join("worktree");
    std::fs::create_dir(&worktree).unwrap();
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();

    let error = coordinator
        .create_autonomous_session("   ".into(), worktree)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("objective"), "{error}");
}

#[tokio::test]
async fn inherited_sandbox_is_persisted_and_threaded_to_the_worker() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    // Read-only root/child avoid workspace provisioning; sandbox inheritance is
    // orthogonal to the write mode at this layer.
    let session = coordinator
        .create_session_with_objective_and_mode(
            "root".into(),
            ChildWriteMode::ReadOnly,
            Some(InheritedSandbox::DangerFullAccess),
        )
        .unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_inherited_sandbox(&root)
            .unwrap(),
        Some(InheritedSandbox::DangerFullAccess)
    );
    coordinator.start_worker(&session, &root).await.unwrap();
    assert_eq!(
        factory.starts.lock().unwrap()[0].inherited_sandbox,
        Some(InheritedSandbox::DangerFullAccess)
    );

    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "child".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            Some(InheritedSandbox::DangerFullAccess),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_inherited_sandbox(&child)
            .unwrap(),
        Some(InheritedSandbox::DangerFullAccess)
    );
    coordinator.start_worker(&session, &child).await.unwrap();
    let starts = factory.starts.lock().unwrap();
    let child_start = starts
        .iter()
        .find(|start| start.task_id == child)
        .expect("the child worker was started");
    assert_eq!(
        child_start.inherited_sandbox,
        Some(InheritedSandbox::DangerFullAccess)
    );
}

/// One supervisor's reconcile failure must not discard another session's
/// unrelated completion. A single reconcile pass persists every session's
/// updates after walking all supervisors, so before the fix a failure in one
/// wedged session aborted the pass and left a healthy session's finished root
/// stuck in `running` despite having completed.
#[tokio::test]
async fn one_supervisors_failure_does_not_discard_another_sessions_completion() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();

    // Session A: a healthy root whose worker finishes with no changes, so its
    // supervisor's reconcile step applies a `completed_no_changes` transition.
    let session_a = coordinator.create_session().unwrap();
    let root_a = coordinator.root_task_id(&session_a).unwrap();
    coordinator.start_worker(&session_a, &root_a).await.unwrap();

    // Session B: a root whose worker submits a delivery. A root has no parent,
    // so the delivery cannot be routed and this supervisor's step fails.
    let session_b = coordinator.create_session().unwrap();
    let root_b = coordinator.root_task_id(&session_b).unwrap();
    coordinator.start_worker(&session_b, &root_b).await.unwrap();

    let handles = factory.handles.lock().unwrap().clone();
    assert_eq!(handles.len(), 2, "each root owns one worker");
    handles[0].report_completed("finished cleanly");
    handles[1].report_delivery(DeliveryReport::coding(
        "deadbeef",
        "main",
        WorkspaceLeaseId::new(),
        "cargo test",
    ));

    // The pass may surface the poisoned session's failure, but it must still
    // apply the healthy session's completion before returning.
    let _ = coordinator.reconcile_worker_events().await;

    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&root_a)
            .unwrap(),
        "completed_no_changes",
        "a healthy session's completion must survive another session's failure"
    );
}

/// A spawn that inherits nothing must issue no `UPDATE tasks SET extra_roots`
/// at all — not merely write the same value. The redundant write is invisible to
/// every read-back assertion (the column ends up `NULL` either way), so this
/// counts the statements in SQLite itself with an `AFTER UPDATE OF extra_roots`
/// trigger. Phase B is the live control: it proves the trigger does see the
/// very statement shape phase A forbids, so phase A cannot pass vacuously.
#[tokio::test]
async fn a_no_roots_spawn_issues_no_extra_roots_update() {
    let directory = TempDir::new().unwrap();
    let (coordinator, _factory, database) = linked_roots_coordinator(&directory);
    let application_root = directory.path().join("not-a-repo");

    let attached = coordinator
        .attach_application_root("audit-project", &application_root, &[], None)
        .await
        .unwrap();
    let session = attached.session_id.clone();
    let root = attached.root_task_id.clone();

    let audit = Connection::open(&database).unwrap();
    audit
        .execute_batch(
            "CREATE TABLE extra_roots_writes (id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT);
             CREATE TRIGGER audit_extra_roots_writes AFTER UPDATE OF extra_roots ON tasks
             BEGIN INSERT INTO extra_roots_writes (task_id) VALUES (NEW.id); END;",
        )
        .unwrap();
    let writes = |audit: &Connection| -> i64 {
        audit
            .query_row("SELECT COUNT(*) FROM extra_roots_writes", [], |row| {
                row.get(0)
            })
            .unwrap()
    };

    // Phase A: parent has no roots, so the child inherits none. The guarded
    // write must not run — before the guard this UPDATE existed.
    assert_eq!(writes(&audit), 0, "the trigger starts from a clean slate");
    let bare = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "bare child".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        writes(&audit),
        0,
        "a no-roots spawn must not issue the redundant extra_roots UPDATE"
    );

    // Phase B: give the root a set, then spawn again. Both the direct
    // repository write and the child's inherited write must show up, proving
    // the trigger counts exactly the statement phase A asserted absent.
    RuntimeRepository::open(&database)
        .unwrap()
        .set_task_extra_roots(&root, &["/w/linked-b".to_string()])
        .unwrap();
    assert_eq!(writes(&audit), 1, "the trigger observes a direct write");

    let linked = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "linked child".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        writes(&audit),
        2,
        "a child that inherits a set must still record it"
    );
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_extra_roots(&linked)
            .unwrap(),
        vec!["/w/linked-b".to_string()]
    );
    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_extra_roots(&bare)
            .unwrap()
            .is_empty()
    );
}

fn non_git_coordinator(
    directory: &TempDir,
) -> (RuntimeCoordinator, std::path::PathBuf, std::path::PathBuf) {
    let database = directory.path().join("runtime.sqlite");
    let application_root = directory.path().join("not-a-repo");
    std::fs::create_dir(&application_root).unwrap();
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(Arc::new(NonGitWorkspaceService {
            repository_root: application_root.clone(),
        })),
        ..Default::default()
    });
    (
        RuntimeCoordinator::open(&database, factory).unwrap(),
        database,
        application_root,
    )
}

/// The linked roots ride along with the creation of the root session, so they
/// are readable from the durable row afterwards.
#[tokio::test]
async fn attaching_an_application_root_records_its_linked_roots() {
    let directory = TempDir::new().unwrap();
    let (coordinator, database, application_root) = non_git_coordinator(&directory);
    let linked = vec!["/w/linked-b".to_string(), "/w/linked-c".to_string()];

    let attached = coordinator
        .attach_application_root("linked-roots-project", &application_root, &linked, None)
        .await
        .unwrap();

    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_extra_roots(&attached.root_task_id)
            .unwrap(),
        linked
    );
}

/// Reattaching must not rewrite the root set: it is fixed when the root session
/// is created, and a later attach is idempotent, not an update.
#[tokio::test]
async fn reattaching_an_application_root_keeps_the_originally_recorded_roots() {
    let directory = TempDir::new().unwrap();
    let (coordinator, database, application_root) = non_git_coordinator(&directory);
    let original = vec!["/w/linked-b".to_string()];

    let first = coordinator
        .attach_application_root("linked-roots-project", &application_root, &original, None)
        .await
        .unwrap();
    let second = coordinator
        .attach_application_root(
            "linked-roots-project",
            &application_root,
            &["/w/other".to_string()],
            None,
        )
        .await
        .unwrap();

    assert_eq!(second.session_id, first.session_id);
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_extra_roots(&first.root_task_id)
            .unwrap(),
        original
    );
}

/// No linked roots is today's behavior: the row keeps `NULL`, which reads back
/// as an empty set.
#[tokio::test]
async fn attaching_an_application_root_without_linked_roots_records_nothing() {
    let directory = TempDir::new().unwrap();
    let (coordinator, database, application_root) = non_git_coordinator(&directory);

    let attached = coordinator
        .attach_application_root("single-root-project", &application_root, &[], None)
        .await
        .unwrap();

    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_extra_roots(&attached.root_task_id)
            .unwrap(),
        Vec::<String>::new()
    );
}

/// One setup for the linked-roots tree tests: a non-git application root whose
/// workspace service resolves any read-only position, plus the recording
/// factory, so both the durable rows and the `WorkerStart` payloads are
/// observable.
fn linked_roots_coordinator(
    directory: &TempDir,
) -> (
    RuntimeCoordinator,
    Arc<MessageRecordingFactory>,
    std::path::PathBuf,
) {
    let database = directory.path().join("runtime.sqlite");
    let application_root = directory.path().join("not-a-repo");
    std::fs::create_dir(&application_root).unwrap();
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(Arc::new(NonGitWorkspaceService {
            repository_root: application_root.clone(),
        })),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    (coordinator, factory, database)
}

/// A child with no roots of its own inherits its parent's linked roots, and a
/// grandchild inherits them again from the child. The reader never assumes
/// depth: each spawn reads its own parent's row, so the set survives any number
/// of levels without the spawner re-forwarding it.
#[tokio::test]
async fn a_child_inherits_its_parents_linked_roots_transitively() {
    let directory = TempDir::new().unwrap();
    let (coordinator, factory, database) = linked_roots_coordinator(&directory);
    let application_root = directory.path().join("not-a-repo");
    let linked = vec!["/w/linked-b".to_string(), "/w/linked-c".to_string()];

    let attached = coordinator
        .attach_application_root("linked-roots-tree", &application_root, &linked, None)
        .await
        .unwrap();
    let session = attached.session_id.clone();
    let root = attached.root_task_id.clone();
    // The container root has no worker; only executions below it do.

    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "child".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    let grandchild = coordinator
        .spawn_child_with_objective(
            &session,
            &child,
            "grandchild".into(),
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
        .start_worker(&session, &grandchild)
        .await
        .unwrap();

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_extra_roots(&root).unwrap(), linked);
    assert_eq!(
        repository.task_extra_roots(&child).unwrap(),
        linked,
        "an unspecified child inherits its parent's roots"
    );
    assert_eq!(
        repository.task_extra_roots(&grandchild).unwrap(),
        linked,
        "a grandchild inherits through its parent, with no re-forwarding"
    );

    let expected: Vec<std::path::PathBuf> = linked.iter().map(std::path::PathBuf::from).collect();
    let starts = factory.starts.lock().unwrap();
    for (task, label) in [(&child, "child"), (&grandchild, "grandchild")] {
        let start = starts
            .iter()
            .find(|start| start.task_id == *task)
            .unwrap_or_else(|| panic!("the {label} worker started"));
        assert_eq!(
            start.extra_roots, expected,
            "the {label}'s worker must be handed the root set"
        );
    }
}

/// No linked roots is today's behavior: every worker start carries an empty set
/// and no row records anything.
#[tokio::test]
async fn a_session_without_linked_roots_threads_nothing_to_its_workers() {
    let directory = TempDir::new().unwrap();
    let (coordinator, factory, database) = linked_roots_coordinator(&directory);
    let application_root = directory.path().join("not-a-repo");

    let attached = coordinator
        .attach_application_root("single-root-tree", &application_root, &[], None)
        .await
        .unwrap();
    let session = attached.session_id.clone();
    let root = attached.root_task_id.clone();
    // The container root has no worker; only executions below it do.
    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "child".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    let repository = RuntimeRepository::open(&database).unwrap();
    assert!(repository.task_extra_roots(&root).unwrap().is_empty());
    assert!(repository.task_extra_roots(&child).unwrap().is_empty());

    let starts = factory.starts.lock().unwrap();
    assert_eq!(starts.len(), 1, "only the child execution starts a worker");
    assert!(
        starts.iter().all(|start| start.extra_roots.is_empty()),
        "an unlinked tree must stay single-root byte for byte"
    );
}

/// A restart rehydrates the roots from the durable rows for both a root and its
/// child, so resuming either one starts its worker with the same root set.
#[tokio::test]
async fn recovery_hydration_restores_linked_roots_for_roots_and_children() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let root = yi_agent_core::TaskId::new();
    let root_attempt = yi_agent_core::AttemptId::new();
    let child = yi_agent_core::TaskId::new();
    let child_attempt = yi_agent_core::AttemptId::new();
    let roots = vec!["/w/linked-b".to_string()];
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&root, &session, &root_attempt, 1, "running")
        .unwrap();
    repository.set_task_extra_roots(&root, &roots).unwrap();
    repository
        .create_child_task_with_attempt_and_objective(
            &child,
            &session,
            &root,
            1,
            &child_attempt,
            1,
            "running",
            "child objective",
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
        )
        .unwrap();
    repository.set_task_extra_roots(&child, &roots).unwrap();
    repository.recover_inflight_tasks().unwrap();
    drop(repository);

    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    coordinator.resume_task(&session, &root).await.unwrap();
    coordinator.resume_task(&session, &child).await.unwrap();

    let expected = vec![std::path::PathBuf::from("/w/linked-b")];
    let starts = factory.starts.lock().unwrap();
    let root_start = starts
        .iter()
        .find(|start| start.task_id == root)
        .expect("the recovered root worker started");
    assert_eq!(root_start.extra_roots, expected);
    let child_start = starts
        .iter()
        .find(|start| start.task_id == child)
        .expect("the recovered child worker started");
    assert_eq!(
        child_start.extra_roots, expected,
        "a recovered child must not lose the set its row recorded"
    );
    // The recovery probe the factory inspects must carry the same roots as the
    // request the worker starts from. The probe was the one `WorkerStart`
    // construction site that used to be left at the constructor default, so a
    // future field would have gone missing here silently.
    let probes = factory.recovery_probes.lock().unwrap();
    for (task, label) in [(&root, "root"), (&child, "child")] {
        let probe = probes
            .iter()
            .find(|probe| probe.task_id == *task)
            .unwrap_or_else(|| panic!("the {label}'s recovery probe was taken"));
        assert_eq!(
            probe.extra_roots, expected,
            "the {label}'s recovery probe must see the same root set as its start request"
        );
    }
}

/// A replacement daemon starts with an empty supervisor map. Reconnecting must
/// read the roots back from the durable row, not trust the (empty) set the
/// reconnect request carries, or the root's own worker would start without them.
#[tokio::test]
async fn reattaching_a_root_session_restores_its_linked_roots_on_the_supervisor() {
    let directory = TempDir::new().unwrap();
    let (coordinator, factory, database) = linked_roots_coordinator(&directory);
    let application_root = directory.path().join("not-a-repo");
    let linked = vec!["/w/linked-b".to_string()];

    let attached = coordinator
        .attach_application_root("reconnect-project", &application_root, &linked, None)
        .await
        .unwrap();
    drop(coordinator);

    let reopened = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let reattached = reopened
        .attach_application_root("reconnect-project", &application_root, &[], None)
        .await
        .unwrap();
    assert_eq!(reattached.session_id, attached.session_id);
    // The container never runs a daemon worker, so the restored root set cannot be
    // observed through a `WorkerStart`. It must still be restored: a child spawn
    // reads its parent's row, and the supervisor's own view has to agree with it.
    // Spawning a child is therefore the observable proof here, and its worker must
    // carry the recorded set rather than the empty reattach request.
    let child = reopened
        .spawn_child_with_objective(
            &reattached.session_id,
            &reattached.root_task_id,
            "reader".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    reopened
        .start_worker(&reattached.session_id, &child)
        .await
        .unwrap();

    let starts = factory.starts.lock().unwrap();
    let child_start = starts
        .iter()
        .find(|start| start.task_id == child)
        .expect("the child worker started");
    assert_eq!(
        child_start.extra_roots,
        vec![std::path::PathBuf::from("/w/linked-b")],
        "a reattach must restore the recorded roots, not the empty request"
    );
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_extra_roots(&reattached.root_task_id)
            .unwrap(),
        linked,
        "a reattach must never rewrite the recorded roots"
    );
}

/// A supervisor reclaimed while the daemon stays up is rebuilt by
/// `ensure_application_root_supervisor`, which hydrates the root's CHILDREN as
/// well as the root. Each hydrated child must read its roots back off its own
/// durable row: seeding the root alone leaves a child's worker starting
/// single-rooted, the silent capability narrowing this feature exists to
/// prevent. The child is deliberately left `queued`, because `open()`'s recovery
/// hydration only sweeps the `recovery_*` family — so the reopened daemon holds
/// no supervisor for the session and the child can only come back through
/// `ensure_application_root_supervisor`.
#[tokio::test]
async fn a_reattach_restores_a_hydrated_childs_linked_roots() {
    let directory = TempDir::new().unwrap();
    let (coordinator, factory, database) = linked_roots_coordinator(&directory);
    let application_root = directory.path().join("not-a-repo");
    let linked = vec!["/w/linked-b".to_string()];

    let attached = coordinator
        .attach_application_root("hydrated-child-project", &application_root, &linked, None)
        .await
        .unwrap();
    let session = attached.session_id.clone();
    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &attached.root_task_id,
            "child".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&child)
            .unwrap(),
        "queued",
        "the child must stay outside the recovery family for this test to bite"
    );
    drop(coordinator);

    let reopened = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let reattached = reopened
        .attach_application_root("hydrated-child-project", &application_root, &[], None)
        .await
        .unwrap();
    assert_eq!(reattached.session_id, attached.session_id);
    reopened
        .start_worker(&reattached.session_id, &child)
        .await
        .unwrap();

    let starts = factory.starts.lock().unwrap();
    let child_start = starts
        .iter()
        .find(|start| start.task_id == child)
        .expect("the reattached child's worker started");
    assert_eq!(
        child_start.extra_roots,
        vec![std::path::PathBuf::from("/w/linked-b")],
        "a reattached child must restore the roots its own row recorded"
    );
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_extra_roots(&child)
            .unwrap(),
        linked,
        "the child's durable row must already carry the inherited set"
    );
}

/// An attach that brings no linked roots must issue no `UPDATE tasks SET
/// extra_roots` at all — the spawn path guards this write and so must the
/// attach-create path. Counted in SQLite itself (an `AFTER UPDATE OF
/// extra_roots` trigger), because the redundant statement is invisible to every
/// read-back assertion: the column ends up `NULL` either way. Phase B is the
/// live control, proving the trigger sees the statement shape phase A forbids.
#[tokio::test]
async fn an_unlinked_attach_issues_no_extra_roots_update() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let application_root = directory.path().join("not-a-repo");
    std::fs::create_dir(&application_root).unwrap();
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(Arc::new(NonGitWorkspaceService {
            repository_root: application_root.clone(),
        })),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();

    let audit = Connection::open(&database).unwrap();
    audit
        .execute_batch(
            "CREATE TABLE attach_extra_roots_writes (id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT);
             CREATE TRIGGER audit_attach_extra_roots_writes AFTER UPDATE OF extra_roots ON tasks
             BEGIN INSERT INTO attach_extra_roots_writes (task_id) VALUES (NEW.id); END;",
        )
        .unwrap();
    let writes = |audit: &Connection| -> i64 {
        audit
            .query_row(
                "SELECT COUNT(*) FROM attach_extra_roots_writes",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };

    // Phase A: an attach with no linked roots. The guarded write must not run.
    assert_eq!(writes(&audit), 0, "the trigger starts from a clean slate");
    let bare = coordinator
        .attach_application_root("unlinked-attach-project", &application_root, &[], None)
        .await
        .unwrap();
    assert_eq!(
        writes(&audit),
        0,
        "an unlinked attach must not issue the redundant extra_roots UPDATE"
    );
    assert!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_extra_roots(&bare.root_task_id)
            .unwrap()
            .is_empty(),
        "an unlinked attach still reads back as single-rooted"
    );

    // Phase B: a second attach that does carry roots. The write must show up,
    // proving the trigger counts exactly the statement phase A asserted absent.
    coordinator
        .attach_application_root(
            "linked-attach-project",
            &application_root,
            &["/w/linked-b".to_string()],
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        writes(&audit),
        1,
        "a linked attach must still record its roots"
    );
}

/// 一个未 hydrate 的会话（其 supervisor 不在 coordinator 的 map 里）不应
/// 阻断整轮判定。这回归的是「库全局读 × 进程内部分视图」的结构性错配：
/// `active_attempt_watchdogs()` 返回库里的全部快照，而
/// `record_watchdog_terminal` 只认本进程 hydrate 过的会话，未 hydrate 的
/// 返回 `Err(SessionNotFound)`——它的 `?` 曾让 `evaluate_watchdogs` 整轮返回 Err。
#[tokio::test]
async fn an_unhydrated_session_does_not_fail_the_whole_watchdog_sweep() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");

    // 造 2 条越限快照，分属 2 个会话，且都未 hydrate（与真实库里那批越限
    // queued 任务同形）。
    let started = DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let limits = WatchdogLimits {
        max_turns: None,
        max_wall_time_secs: None,
        max_idle_time_secs: Some(1), // started 远在过去 → 必然 Stalled
        ..WatchdogLimits::default()
    };
    let usage = WatchdogUsage::default();
    {
        let mut repository = RuntimeRepository::open(&database).unwrap();
        for _ in 0..2 {
            let session = RootSessionId::new();
            let task = yi_agent_core::TaskId::new();
            let attempt = yi_agent_core::AttemptId::new();
            repository
                .create_task_with_attempt(&task, &session, &attempt, 1, "queued")
                .unwrap();
            repository
                .save_attempt_watchdog_snapshot(
                    &task, &attempt, &limits, &usage, None, started, None,
                )
                .unwrap();
        }
    }

    // 不 hydrate 任何会话：supervisors map 为空。
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();

    let now = started + ChronoDuration::seconds(3600);
    let result = coordinator.evaluate_watchdogs(now).await;

    // 修复前：整轮返回 Err(SessionNotFound)。
    // 修复后：Ok，且 0 条被提交（两条的会话都未 hydrate，各自被隔离跳过）。
    assert!(
        result.is_ok(),
        "an unhydrated session must not fail the whole sweep: {result:?}"
    );
    assert_eq!(
        result.unwrap(),
        0,
        "no verdict can be committed for unhydrated sessions, but the sweep must complete"
    );
    // 库里也不应出现任何 watchdog 终态（两条都被隔离跳过，而非被误判）。
    let leftover = RuntimeRepository::open(&database)
        .unwrap()
        .event_records_after(0)
        .unwrap();
    assert!(
        !leftover.iter().any(|event| matches!(
            event.event,
            RuntimeEvent::TaskStalled
                | RuntimeEvent::TaskTimedOut
                | RuntimeEvent::TaskBudgetExhausted
        )),
        "no watchdog terminal may be written for an unhydrated session"
    );
}

/// 混合：一个会话 hydrate 过、另一个没有。修复前，若未 hydrate 的那条先被
/// 处理（顺序由 SQL 决定，不可控），已 hydrate 的那条就永远不会被判定。
/// 断言"已 hydrate 的必然被终止"覆盖了两种顺序。
#[tokio::test]
async fn a_hydrated_attempt_is_terminated_even_beside_an_unhydrated_one() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();

    // 会话 A：走 create_session，因此其 supervisor 已在 map 里。
    let hydrated = coordinator.create_session().unwrap();
    let hydrated_root = coordinator.root_task_id(&hydrated).unwrap();

    // 会话 B：手工造一条未 hydrate 的 queued 越限快照。
    let started = DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let limits = WatchdogLimits {
        max_turns: None,
        max_wall_time_secs: None,
        max_idle_time_secs: Some(1),
        ..WatchdogLimits::default()
    };
    {
        let mut repository = RuntimeRepository::open(&database).unwrap();
        let session = RootSessionId::new();
        let task = yi_agent_core::TaskId::new();
        let attempt = yi_agent_core::AttemptId::new();
        repository
            .create_task_with_attempt(&task, &session, &attempt, 1, "queued")
            .unwrap();
        repository
            .save_attempt_watchdog_snapshot(
                &task,
                &attempt,
                &limits,
                &WatchdogUsage::default(),
                None,
                started,
                None,
            )
            .unwrap();
        // 让已 hydrate 的那个也越限。
        let hydrated_attempt: yi_agent_core::AttemptId = Connection::open(&database)
            .unwrap()
            .query_row(
                "SELECT active_attempt_id FROM tasks WHERE id = ?1",
                [hydrated_root.to_string()],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
            .parse()
            .unwrap();
        repository
            .save_attempt_watchdog_snapshot(
                &hydrated_root,
                &hydrated_attempt,
                &limits,
                &WatchdogUsage::default(),
                None,
                started,
                None,
            )
            .unwrap();
    }

    let now = started + ChronoDuration::seconds(3600);
    let terminated = coordinator.evaluate_watchdogs(now).await.unwrap();
    assert!(
        terminated >= 1,
        "the hydrated attempt must still be terminated beside an unhydrated sibling"
    );
    assert!(
        matches!(
            coordinator.task_state(&hydrated_root).unwrap().as_str(),
            "stalled" | "timed_out" | "budget_exhausted"
        ),
        "hydrated attempt must reach a watchdog terminal"
    );
}

/// A coding child in a plain directory must be refused before anything durable
/// exists: a queued row the caller cannot see is a ghost task that never runs
/// and never gets cleaned up.
#[tokio::test]
async fn non_git_coding_child_is_refused_without_a_queued_row() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let repository_root = directory.path().join("repo");
    std::fs::create_dir(&repository_root).unwrap();
    initialize_git_repository(&repository_root);
    let plain = directory.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    let service = Arc::new(GitWorkspaceService::new(repository_root.clone()));
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(service.clone() as Arc<dyn WorkerWorkspaceProvider>),
        workspace_registry: Some(service as Arc<dyn WorkerWorkspaceRegistry>),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    let before = RuntimeRepository::open(&database)
        .unwrap()
        .queued_task_count()
        .unwrap();
    let error = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "change the plain directory".into(),
            ChildWriteMode::Coding,
            None,
            Some(plain.clone()),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    let after = RuntimeRepository::open(&database)
        .unwrap()
        .queued_task_count()
        .unwrap();

    match error {
        RuntimeCoordinatorError::CodingRequiresGit { workdir, reason } => {
            assert_eq!(workdir, plain.canonicalize().unwrap_or(plain));
            assert_eq!(reason, CodingRequiresGitReason::NotARepository);
        }
        other => panic!("expected a coding git rejection, got {other}"),
    }
    assert_eq!(after, before, "a refused spawn must not leave a queued row");
    assert_eq!(
        factory.starts.lock().unwrap().len(),
        1,
        "only the root may have started"
    );
}

/// `git init` alone is not enough: `rev-parse --show-toplevel` succeeds while
/// `rev-parse HEAD` fails, so the child would start and only fail later at
/// delivery. Catch it at the spawn instead.
#[tokio::test]
async fn an_empty_repository_is_refused_for_missing_head() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let repository_root = directory.path().join("repo");
    std::fs::create_dir(&repository_root).unwrap();
    initialize_git_repository(&repository_root);
    let empty = directory.path().join("empty-repo");
    std::fs::create_dir(&empty).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&empty)
            .status()
            .unwrap()
            .success()
    );
    let service = Arc::new(GitWorkspaceService::new(repository_root.clone()));
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(service.clone() as Arc<dyn WorkerWorkspaceProvider>),
        workspace_registry: Some(service as Arc<dyn WorkerWorkspaceRegistry>),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    let error = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "change the empty repository".into(),
            ChildWriteMode::Coding,
            None,
            Some(empty),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();

    match error {
        RuntimeCoordinatorError::CodingRequiresGit { reason, .. } => {
            assert_eq!(reason, CodingRequiresGitReason::NoInitialCommit);
        }
        other => panic!("expected no_initial_commit, got {other}"),
    }
}

#[tokio::test]
async fn a_settled_parent_cannot_spawn_and_the_gate_runs_before_the_fork_token() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    // Settle the root: a cancelled root is one of the 8 settled terminal states.
    coordinator
        .cancel_task(&session, &root, false)
        .await
        .unwrap();
    assert_eq!(coordinator.task_state(&root).unwrap(), "cancelled");

    let rows_before = RuntimeRepository::open(&database)
        .unwrap()
        .task_summaries(Some(&session), false)
        .unwrap()
        .len();

    // A bogus fork token is the simplest possible ordering probe: the real
    // upload machine is irrelevant here. If the fork path ran first it would
    // report "fork upload token is unknown"; seeing ParentSettled proves the
    // pre-check is ahead of take_fork_messages.
    let error = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "child".into(),
            yi_agent_core::ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            Some("definitely-not-a-real-fork-token".into()),
        )
        .await
        .unwrap_err();

    assert!(
        matches!(
            &error,
            RuntimeCoordinatorError::ParentSettled { state } if state == "cancelled"
        ),
        "expected ParentSettled(cancelled); a burned or first-checked fork token \
         would surface as ForkUpload instead. got {error:?}"
    );

    // No ghost task row: the refusal happened before anything was persisted.
    let rows_after = RuntimeRepository::open(&database)
        .unwrap()
        .task_summaries(Some(&session), false)
        .unwrap()
        .len();
    assert_eq!(
        rows_after, rows_before,
        "a refused spawn must not leave a queued ghost child"
    );
}

// ---- stop confirmation ----------------------------------------------------

/// A worker whose agent loop ends normally (so the task goes terminal and its
/// delivery is recorded) while the thread that ran it is still alive.
///
/// This is the shape the plan calls "假报终态但执行仍存活": the terminal report is
/// true about the loop and false about the lease. If reconciliation freed the
/// resident slot on the report alone, a new task could start writing the same
/// worktree while the old thread still runs.
struct LingeringWorkerFactory {
    release: Arc<std::sync::atomic::AtomicBool>,
    confirmation: Arc<Mutex<Option<yi_agent_core::subagent::worker::StopConfirmation>>>,
}

impl AgentWorkerFactory for LingeringWorkerFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn max_resident_subagents(&self) -> u16 {
        // One slot makes the leak observable: a released slot must admit the
        // queued child, a leaked one must not.
        1
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let release = Arc::clone(&self.release);
        let slot = Arc::clone(&self.confirmation);
        Box::pin(async move {
            let (witness, confirmation) = yi_agent_core::subagent::worker::StopWitness::pair();
            *slot.lock().unwrap() = Some(confirmation.clone());
            let handle =
                WorkerHandle::new(request.cancellation.clone()).with_confirmation(confirmation);
            let reporter = handle.clone();
            std::thread::spawn(move || {
                // Report a completed loop immediately, then keep running until the
                // test says otherwise. The join has therefore NOT happened when
                // the daemon reconciles the terminal state.
                reporter.report_completed("finished");
                while !release.load(std::sync::atomic::Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                witness.mark_joined();
            });
            Ok(handle)
        })
    }
}

/// The resident slot is not freed by a self-reported terminal state.
#[tokio::test]
async fn a_terminal_report_alone_does_not_release_the_running_lease() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let confirmation = Arc::new(Mutex::new(None));
    let factory = LingeringWorkerFactory {
        release: Arc::clone(&release),
        confirmation: Arc::clone(&confirmation),
    };
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(factory)).unwrap();

    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    // Let the worker report completion without ending its thread, then reconcile
    // exactly as the daemon's accept loop does.
    tokio::time::sleep(Duration::from_millis(50)).await;
    coordinator.reconcile_worker_events().await.unwrap();

    assert_eq!(
        coordinator.task_state(&child).unwrap(),
        "completed_no_changes",
        "the loop's report is still recorded: it is true about the agent loop"
    );
    assert!(
        !coordinator.execution_stopped(&child),
        "no join has happened, so there is no stop evidence"
    );
    assert_eq!(
        coordinator.unconfirmed_stops().len(),
        1,
        "the unproven stop must be visible to the operator, not silently dropped"
    );

    // The single resident slot is still held, so a second child cannot run.
    let other_session = coordinator.create_session().unwrap();
    let other_root = coordinator.root_task_id(&other_session).unwrap();
    let other = coordinator
        .spawn_child(&other_session, &other_root)
        .await
        .unwrap();
    assert!(
        coordinator
            .start_worker(&other_session, &other)
            .await
            .is_err(),
        "a lease whose execution is unproven must not be handed to another task"
    );

    // Once the thread really ends, the next pass releases it and admits the child.
    release.store(true, std::sync::atomic::Ordering::Release);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        coordinator.reconcile_worker_events().await.unwrap();
        if coordinator.execution_stopped(&child) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the observer never published its join"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(coordinator.unconfirmed_stops().is_empty());
    coordinator
        .start_worker(&other_session, &other)
        .await
        .expect("a confirmed stop frees the slot");
}

/// Dropping the observer without a join must never read as stopped.
#[tokio::test]
async fn a_lost_observer_keeps_the_lease() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");

    struct OrphanFactory;
    impl AgentWorkerFactory for OrphanFactory {
        fn recovery_context(&self) -> WorkerRecoveryContext {
            durable_context()
        }
        fn max_resident_subagents(&self) -> u16 {
            1
        }
        fn start(
            &self,
            request: WorkerStart,
        ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
            Box::pin(async move {
                // No observer: the handle keeps the "never confirmed" sentinel.
                let handle = WorkerHandle::new(request.cancellation.clone());
                handle.report_completed("finished");
                Ok(handle)
            })
        }
    }

    let coordinator = RuntimeCoordinator::open(&database, Arc::new(OrphanFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    coordinator.reconcile_worker_events().await.unwrap();

    assert!(
        !coordinator.execution_stopped(&child),
        "no observer means no evidence, never a guessed stop"
    );
    assert_eq!(coordinator.unconfirmed_stops().len(), 1);
}

// ---------------------------------------------------------------------------
// Foreground root lifecycle: startup reconciliation (Task 2)
// ---------------------------------------------------------------------------

/// Opens a database with two roots inside a live session, then reopens it through the
/// daemon's real startup path with the foreground switch on.
///
/// The point is the *interaction*: the generic sweep parks live work, and the
/// foreground reconciliation has to run in the same window without either of them
/// contradicting the other. A unit test on `recover_inflight_tasks_with_activation`
/// alone cannot show that ordering.
#[test]
fn foreground_root_lifecycle_daemon_startup_keeps_a_managed_container_and_parks_execution() {
    use yi_agent_store::foreground::{ForegroundActivation, RootExecutionClass};
    use yi_agent_store::repository::foreground::{
        AdmissionState, ForegroundClassification, PersistedForegroundRoot,
    };

    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let runtime_dir = directory.path().join("runtime");

    let (managed, execution, session) = {
        let mut repository = RuntimeRepository::open(&database).unwrap();
        let session = RootSessionId::new();
        let managed = TaskId::new();
        let managed_attempt = AttemptId::new();
        repository
            .create_task_with_attempt(&managed, &session, &managed_attempt, 1, "running")
            .unwrap();
        repository
            .record_application_root_attachment(
                "thread-key",
                &session,
                &managed,
                "digest",
                "secret",
                "/tmp/workspace",
            )
            .unwrap();
        repository
            .record_foreground_root(&PersistedForegroundRoot {
                root: managed.clone(),
                classification: ForegroundClassification::Managed,
                binding_epoch: 3,
                driver_epoch: 2,
                owner_client_id: Some("owner-a".into()),
                admission: AdmissionState::Closed,
                driver_bind_operation_id: Some("bind-1".into()),
            })
            .unwrap();

        // A queued reservation whose prepare never finished.
        let pending = TaskId::new();
        let pending_attempt = AttemptId::new();
        repository
            .create_task_with_attempt(&pending, &session, &pending_attempt, 1, "running")
            .unwrap();
        repository
            .record_foreground_root(&PersistedForegroundRoot {
                root: pending.clone(),
                classification: ForegroundClassification::Pending,
                binding_epoch: 0,
                driver_epoch: 0,
                owner_client_id: None,
                admission: AdmissionState::Closed,
                driver_bind_operation_id: Some("abandoned".into()),
            })
            .unwrap();
        // A child of the managed root: children keep the execution policy.
        let execution = TaskId::new();
        let execution_attempt = AttemptId::new();
        repository
            .create_child_task_with_attempt(
                &execution,
                &session,
                &managed,
                1,
                &execution_attempt,
                1,
                "running",
            )
            .unwrap();
        (managed, execution, session)
    };
    let _ = session;

    let daemon = yi_agent_store::ipc::Daemon::start_with_factory_and_activation(
        &runtime_dir,
        &database,
        Arc::new(RecordingFactory),
        ForegroundActivation::Enabled,
    )
    .unwrap();

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.foreground_class(&managed).unwrap(),
        RootExecutionClass::ForegroundManaged,
        "a managed container keeps its identity across a restart"
    );
    assert_eq!(repository.task_state(&managed).unwrap(), "running");
    assert_eq!(
        repository.foreground_class(&execution).unwrap(),
        RootExecutionClass::Execution,
        "a child is execution work even when its root is a container"
    );
    assert_eq!(
        repository.task_state(&execution).unwrap(),
        "recovery_required",
        "a live child of a container is still parked: the watchdog does govern it"
    );

    let persisted = repository
        .persisted_foreground_root(&managed)
        .unwrap()
        .unwrap();
    assert_eq!(
        persisted.admission,
        AdmissionState::Closed,
        "a new generation holds no authorization for a surviving root"
    );
    assert!(!persisted.admission.admits_business());
    assert_eq!(persisted.binding_epoch, 3);
    assert_eq!(persisted.driver_epoch, 2);

    drop(daemon);
}

/// A root that is still pending authentication may not dispatch: it runs nothing,
/// so a child created under it would be work in a tree with no owner to stop it.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_a_pending_root_refuses_dispatch() {
    let fixture = ForegroundFixture::managed().await;
    fixture.mark_root_pending().unwrap();
    let refusal = fixture
        .root_dispatch_refusal()
        .expect_err("a pending root must refuse dispatch");
    assert!(
        matches!(refusal, RuntimeCoordinatorError::AdmissionClosed(_)),
        "a pending root is a closed admission, not a supervisor failure, got {refusal:?}"
    );
    let spawned = fixture.spawn("never admitted").await;
    assert!(
        matches!(spawned, Err(RuntimeCoordinatorError::AdmissionClosed(_))),
        "the spawn path must reach the same verdict as the guard, got {spawned:?}"
    );
    assert!(
        fixture.child_ids().is_empty(),
        "a refused dispatch must not persist a child row"
    );
    fixture.assert_no_started_workers();
}

/// A record that contradicts its own attachment is refused rather than exempted.
/// Guessing an exemption is how an immortal container gets created.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_a_corrupt_root_refuses_dispatch() {
    let fixture = ForegroundFixture::managed().await;
    fixture.mark_root_corrupt().unwrap();
    let refusal = fixture
        .root_dispatch_refusal()
        .expect_err("a corrupt root must refuse dispatch");
    assert!(
        matches!(refusal, RuntimeCoordinatorError::AdmissionClosed(_)),
        "a corrupt root is a closed admission, got {refusal:?}"
    );
    assert!(fixture.spawn("never admitted").await.is_err());
    fixture.assert_no_started_workers();
}

/// One owner's release must not drain another's tree, and the other owner must still
/// be able to dispatch afterwards.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_release_leaves_another_owner_alone() {
    let fixture = ForegroundFixture::managed().await;
    let (other_session, other_root) = fixture.bind_second_owner("tui").unwrap();

    let before = fixture
        .spawn_under(&other_session, &other_root, "before")
        .await
        .expect("the second owner may dispatch while both are open");
    fixture.release_owner().await.unwrap();

    // The released owner's tree is closed...
    assert!(matches!(
        fixture.spawn("after release").await,
        Err(RuntimeCoordinatorError::AdmissionClosed(_))
    ));
    // ...and the other owner still dispatches.
    let after = fixture
        .spawn_under(&other_session, &other_root, "after")
        .await
        .expect("a release of app must not drain tui");
    assert_ne!(before, after);
    assert!(
        fixture
            .coordinator()
            .authorize_work("tui", &other_root.to_string())
            .is_ok(),
        "the second owner's admission must still be open"
    );
}

/// A release must not be held hostage by a long wait elsewhere in the runtime: it
/// closes admission and settles its own slots without waiting for unrelated work.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_release_is_not_blocked_by_a_parked_start() {
    let fixture = std::sync::Arc::new(ForegroundFixture::managed().await);
    let mut barrier = fixture.hold_after_admission_commit();
    let spawning = {
        let fixture = std::sync::Arc::clone(&fixture);
        tokio::spawn(async move { fixture.spawn("parked").await })
    };
    tokio::time::timeout(Duration::from_secs(5), barrier.arrived())
        .await
        .expect("the spawn must reach the post-commit barrier");
    let started = tokio::time::Instant::now();
    let releasing = {
        let fixture = std::sync::Arc::clone(&fixture);
        tokio::spawn(async move { fixture.release_owner().await })
    };
    fixture.wait_owner_admission_closed().await;
    // Admission closes *before* the parked slot is settled: the release must not wait
    // for the factory that the barrier is holding.
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "closing admission must not wait for the parked start"
    );
    barrier.release();
    let _ = tokio::time::timeout(Duration::from_secs(5), spawning).await;
    tokio::time::timeout(Duration::from_secs(10), releasing)
        .await
        .expect("the release must finish once the slot settles")
        .unwrap()
        .unwrap();
    fixture.assert_all_owned();
    fixture.assert_no_started_workers();
}

/// The third window: a handle exists but has not been published when the release
/// lands. The cancel must reach that handle, not a token nobody is watching.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_release_during_factory_return_cancels_the_handle() {
    let fixture = std::sync::Arc::new(ForegroundFixture::managed().await);
    let mut barrier = fixture.hold_after_factory_returned();
    let spawning = {
        let fixture = std::sync::Arc::clone(&fixture);
        tokio::spawn(async move { fixture.spawn("racing factory").await })
    };
    tokio::time::timeout(Duration::from_secs(5), barrier.arrived())
        .await
        .expect("the spawn must reach the post-factory barrier");
    // Release concurrently: awaiting it here would deadlock on the very slot the
    // barrier is holding, and the release would honestly report StopUnproven after
    // its bounded wait. Close admission first, then let the parked start answer.
    let releasing = {
        let fixture = std::sync::Arc::clone(&fixture);
        tokio::spawn(async move { fixture.release_owner().await })
    };
    fixture.wait_owner_admission_closed().await;
    barrier.release();
    tokio::time::timeout(Duration::from_secs(10), releasing)
        .await
        .expect("the release must finish once the parked start answers")
        .unwrap()
        .unwrap();
    let spawned = tokio::time::timeout(Duration::from_secs(5), spawning)
        .await
        .expect("the spawning task must answer")
        .unwrap();
    assert!(
        spawned.is_err(),
        "a worker whose start was released must not be reported as started, got {spawned:?}"
    );
    // The window really was the interesting one: the factory did run (so a handle
    // existed), and yet nothing was published.
    assert_eq!(
        fixture.started_workers().len(),
        1,
        "the barrier must sit after the factory ran, not before it"
    );
    assert!(
        fixture.no_live_executions(),
        "a cancelled handle must leave no live execution behind"
    );
    fixture.assert_all_owned();
    assert!(
        !fixture.child_ids().contains(fixture.root()),
        "the root itself is not a spawned child"
    );
}

/// A live foreground container is not settled by the worker budgets: no idle budget
/// (300s) and no wall-time budget (2700s) may end it.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_survives_idle_and_wall_time_without_progress() {
    let fixture = ForegroundFixture::managed().await;
    fixture
        .coordinator()
        .record_foreground_class_for_test(
            &fixture.root_task(),
            yi_agent_store::repository::foreground::ForegroundClassification::Managed,
        )
        .unwrap();
    let started = Utc::now();
    fixture.seed_watchdog(&fixture.root_task(), started);
    let state_before = fixture.initial_root_state();

    // Past the idle budget, then past the wall-time budget. The owner's liveness is
    // the guardian lease's business, not the watchdog's: this layer must require no
    // progress at all, which is why the only clock that moves is the observation the
    // budget is measured against.
    assert_eq!(
        fixture
            .advance_watchdog_to(started + chrono::Duration::seconds(301))
            .await,
        0,
        "a container must not be settled for 301s of idleness"
    );
    assert_eq!(
        fixture
            .advance_watchdog_to(started + chrono::Duration::seconds(2_701))
            .await,
        0,
        "a container must not be settled by the wall-time budget"
    );
    assert_eq!(
        fixture.root_state(),
        state_before,
        "a container's task state must be untouched by the watchdog"
    );
    assert!(
        !fixture.root_has_watchdog_terminal(),
        "no watchdog terminal may be recorded for a container"
    );
    assert_eq!(
        fixture.root_meaningful_progress_count(),
        0,
        "skipping the decision must not manufacture progress"
    );
    assert!(fixture.spawn("still admitted").await.is_ok());
}

/// A child that makes progress and has budget left stays alive; the same child with
/// no progress is still settled, so the exemption is confined to the container.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_a_child_keeps_its_execution_budget() {
    let fixture = ForegroundFixture::managed().await;
    fixture
        .coordinator()
        .record_foreground_class_for_test(
            &fixture.root_task(),
            yi_agent_store::repository::foreground::ForegroundClassification::Managed,
        )
        .unwrap();
    let child = fixture.spawn("working child").await.unwrap();
    let started = Utc::now();
    fixture.seed_watchdog(&child, started);

    // Progress resets the observation, so an old snapshot no longer trips the budget.
    fixture.seed_watchdog(&child, Utc::now());
    assert_eq!(
        fixture
            .advance_watchdog_to(Utc::now() + chrono::Duration::seconds(1))
            .await,
        0,
        "a child with fresh progress must not be settled"
    );
    assert!(!fixture.root_has_watchdog_terminal());

    // The child's own budget still bites: past idle with no progress, it is settled.
    let stale = Utc::now() - chrono::Duration::seconds(400);
    fixture.seed_watchdog(&child, stale);
    assert_eq!(
        fixture.advance_watchdog_to(Utc::now()).await,
        1,
        "a child with no progress past the idle budget is still stalled"
    );
}

/// A pending root is not admissible, so the watchdog must neither settle it into a
/// fake liveness verdict nor quietly ignore it. It refuses with a reason.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_a_pending_root_is_not_settled_by_the_watchdog() {
    let fixture = ForegroundFixture::managed().await;
    fixture.mark_root_pending().unwrap();
    let started = Utc::now() - chrono::Duration::seconds(400);
    fixture.seed_watchdog(&fixture.root_task(), started);
    assert_eq!(
        fixture.advance_watchdog_to(Utc::now()).await,
        0,
        "a pending root must not produce a watchdog terminal"
    );
    assert!(!fixture.root_has_watchdog_terminal());
    assert_eq!(
        fixture.root_state(),
        fixture.initial_root_state(),
        "a refused verdict must not change the task state either way"
    );
    assert_eq!(fixture.root_meaningful_progress_count(), 0);
}

/// The snapshot can be older than the classification: a managed bind landing after
/// the scan must still prevent the terminal, which is why the commit re-checks it.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_a_managed_bind_after_the_scan_still_wins() {
    let fixture = ForegroundFixture::managed().await;
    let started = Utc::now() - chrono::Duration::seconds(400);
    fixture.seed_watchdog(&fixture.root_task(), started);
    // The scan lists the root while it is still an execution task, and the bind
    // lands before the terminal commit. The SQL exclusion cannot help here (the
    // candidate was already chosen); only the commit-time re-check can.
    let coordinator = fixture.coordinator();
    let root = fixture.root_task();
    assert_eq!(
        coordinator
            .evaluate_watchdogs_with_stale_candidates(Utc::now(), || {
                coordinator
                    .record_foreground_class_for_test(
                        &root,
                        yi_agent_store::repository::foreground::ForegroundClassification::Managed,
                    )
                    .expect("the classification is rewritable between phases");
            })
            .await
            .unwrap(),
        0,
        "the commit must observe the classification the scan did not"
    );
    assert!(!fixture.root_has_watchdog_terminal());
    assert_eq!(fixture.root_state(), fixture.initial_root_state());
}

/// Mutation guard for the commit-time role re-check.
///
/// The candidate query already excludes containers, so deleting the re-check inside
/// `record_watchdog_terminal_with_policy` cannot be caught by a scan that starts at a
/// container -- it never lists one. The only way to reach the re-check is the race it
/// exists for: the scan lists an execution, and the root becomes a container before
/// the terminal commit. That is a real shape (the app attaches a root while a scan is
/// in flight), and it must not settle the freshly attached conversation.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_a_container_after_the_scan_still_wins() {
    let fixture = ForegroundFixture::managed().await;
    let started = Utc::now() - chrono::Duration::seconds(400);
    fixture.seed_watchdog(&fixture.root_task(), started);

    let coordinator = fixture.coordinator();
    let root = fixture.root_task();
    assert_eq!(
        coordinator
            .evaluate_watchdogs_with_stale_candidates(Utc::now(), || {
                // The row's role changes between the scan and the commit. This is
                // written straight to the row because no supported API demotes an
                // execution to a container: the point is to exercise the guard, not
                // to endorse the transition.
                coordinator
                    .repository_for_test()
                    .expect("the test hook owns the repository")
                    .execute_test_statement_params(
                        "UPDATE tasks SET role = 'session_container' WHERE id = ?1",
                        &[&root.to_string()],
                    )
                    .expect("the role is rewritable between phases");
            })
            .await
            .unwrap(),
        0,
        "the commit must observe the role the scan did not"
    );
    assert!(
        !fixture.root_has_watchdog_terminal(),
        "a container must never carry a watchdog terminal, however late it became one"
    );
    assert_eq!(fixture.root_state(), fixture.initial_root_state());
}

#[cfg(feature = "foreground-test-support")]
mod foreground_support;

#[cfg(feature = "foreground-test-support")]
use foreground_support::ForegroundFixture;

/// The release wins the race before the child row exists: the spawn must be refused,
/// not admitted into a tree nobody owns.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_release_before_commit_refuses_spawn() {
    let fixture = std::sync::Arc::new(ForegroundFixture::managed().await);
    let mut barrier = fixture.hold_before_admission_commit();
    let spawning = {
        let fixture = std::sync::Arc::clone(&fixture);
        tokio::spawn(async move { fixture.spawn("late").await })
    };
    // Bounded waits everywhere: a RED run must fail the assertion, not hang the suite.
    tokio::time::timeout(Duration::from_secs(5), barrier.arrived())
        .await
        .expect("the spawn must reach the pre-commit barrier");
    fixture.release_owner().await.unwrap();
    barrier.release();
    let spawned = tokio::time::timeout(Duration::from_secs(5), spawning)
        .await
        .expect("the spawn must answer after the barrier opens")
        .unwrap();
    assert!(
        matches!(spawned, Err(RuntimeCoordinatorError::AdmissionClosed(_))),
        "a spawn that lost the race to a release must be refused, got {spawned:?}"
    );
    assert!(
        fixture.child_ids().is_empty(),
        "a refused spawn must not persist a child row"
    );
    fixture.assert_no_started_workers();
}

/// The spawn wins the race to the commit: the child exists and its starting slot is
/// registered, so the release must cancel it and leave nothing started.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_release_tracks_committed_pending_start() {
    let fixture = std::sync::Arc::new(ForegroundFixture::managed().await);
    let mut barrier = fixture.hold_after_admission_commit();
    let spawning = {
        let fixture = std::sync::Arc::clone(&fixture);
        tokio::spawn(async move { fixture.spawn("admitted").await })
    };
    tokio::time::timeout(Duration::from_secs(5), barrier.arrived())
        .await
        .expect("the spawn must reach the post-commit barrier");
    let releasing = {
        let fixture = std::sync::Arc::clone(&fixture);
        tokio::spawn(async move { fixture.release_owner().await })
    };
    fixture.wait_owner_admission_closed().await;
    // Release only after the admission is confirmed closed: awaiting the release
    // itself here would deadlock on the very starting slot it is waiting for.
    barrier.release();
    let _outcome = tokio::time::timeout(Duration::from_secs(5), spawning)
        .await
        .expect("the spawn must answer once the slot is cancelled")
        .unwrap();
    let released = tokio::time::timeout(Duration::from_secs(10), releasing)
        .await
        .expect("the release must finish")
        .unwrap();
    released.unwrap();
    assert!(
        !fixture.child_ids().is_empty(),
        "the spawn committed before the release, so the child must exist"
    );
    fixture.assert_all_owned();
    fixture.assert_no_started_workers();
}

/// Looking at a recovery must not perform it.
///
/// The inspect step exists so a user can read the impact before deciding, which means
/// it must be observationally inert: no freeze, no stopped executions, no token. A
/// version that froze while inspecting would stop the very conversation the user was
/// still deciding whether to repair.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_inspect_reports_the_impact_without_freezing() {
    let fixture = ForegroundFixture::stalled_from_watchdog().await;
    let starts = fixture.worker_start_count();
    let count = fixture.attempt_count();

    let impact = fixture
        .inspect_recovery()
        .expect("a stalled root is inspectable");
    assert_eq!(impact.root.root_id, fixture.fence().root.root_id);
    assert!(
        !fixture.is_frozen(),
        "inspecting must leave the root unfrozen: freezing stops the conversation"
    );
    // Nothing was repaired: the inspect reports what *would* stop, it does not stop it.
    assert_eq!(
        fixture.attempt_count(),
        count,
        "inspect creates no successor"
    );
    assert_eq!(
        fixture.worker_start_count(),
        starts,
        "inspect restarts nothing"
    );
    // The preparation still works afterwards: an inspect that consumed the one
    // allowed freeze would make the following prepare fail.
    match fixture.prepare_recovery("recover-after-inspect").unwrap() {
        yi_agent_lifecycle::foreground::RecoveryOperationStatus::Ready(preview) => {
            assert!(preview.confirmation_token.is_some());
        }
        other => panic!("prepare after inspect must still be ready, got {other:?}"),
    }
}

/// A stalled root can be repaired exactly once, and the repair leaves no scar.
///
/// The assertions are the spec's C9 in one place: one successor, the old attempt's
/// evidence untouched, children untouched, no worker restarted, root running again.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_recovery_is_idempotent_without_restarting_children() {
    let fixture = ForegroundFixture::stalled_from_watchdog().await;
    let old_terminal = fixture.previous_terminal_json();
    let old_children = fixture.child_ids();
    let starts = fixture.worker_start_count();
    let count = fixture.attempt_count();

    let preview = match fixture.prepare_recovery("recover-1").unwrap() {
        yi_agent_lifecycle::foreground::RecoveryOperationStatus::Ready(preview) => preview,
        other => panic!("a proven stop must produce a ready preview, got {other:?}"),
    };
    let first = fixture.recover(&preview).unwrap();
    // The response was lost and the host retries the same operation. It must get the
    // same receipt, not a second successor.
    let second = fixture.recover(&preview).unwrap();

    assert_eq!(first, second, "a replay returns the committed receipt");
    assert_eq!(
        fixture.attempt_count(),
        count + 1,
        "exactly one successor attempt"
    );
    assert_eq!(
        fixture.previous_terminal_json(),
        old_terminal,
        "the settled attempt keeps its stall and its evidence"
    );
    assert_eq!(
        fixture.child_ids(),
        old_children,
        "recovery re-points the root; it does not touch children"
    );
    assert_eq!(
        fixture.worker_start_count(),
        starts,
        "recovery never restarts a worker"
    );
    assert_eq!(fixture.root_state(), "running");
}

/// Only a stalled root may be recovered.
///
/// A completed, failed or cancelled root is a real terminal state; reviving it would
/// undo a decision the user or the system actually made.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_recovery_refuses_a_root_that_is_not_stalled() {
    for state in ["completed", "failed", "cancelled", "recovery_required"] {
        let fixture = ForegroundFixture::managed_live().await;
        {
            let repository = fixture
                .coordinator()
                .repository_for_test()
                .expect("the repository lock is free");
            repository
                .execute_test_statement_params(
                    "UPDATE tasks SET state_json = ?1 WHERE id = ?2",
                    &[state, &fixture.root().to_string()],
                )
                .expect("the test can settle the root");
            repository
                .execute_test_statement_params(
                    "UPDATE attempts SET state = ?1 WHERE id = (
                         SELECT active_attempt_id FROM tasks WHERE id = ?2
                     )",
                    &[state, &fixture.root().to_string()],
                )
                .expect("the test can settle the attempt");
        }
        let refusal = fixture
            .prepare_recovery(&format!("recover-{state}"))
            .expect_err("only a stalled root is recoverable");
        assert!(
            matches!(
                refusal,
                RuntimeCoordinatorError::Repository(
                    yi_agent_store::repository::RepositoryError::Foreground(
                        yi_agent_store::foreground::ForegroundError::RecoveryRequired
                    )
                )
            ),
            "{state} must be refused as not-recoverable, got {refusal:?}"
        );
    }
}

/// A recovery scope may prepare and query, but may never own.
///
/// This is the boundary that makes `RecoveryOnly` safe to hand out before a stop: it
/// cannot bind a driver, spawn, write activity or start a tool.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_recovery_scope_cannot_own_or_spawn() {
    let fixture = ForegroundFixture::stalled_from_watchdog().await;
    let authorization = fixture.authorization();
    let root = fixture.root().to_string();

    // Prepare and query are allowed.
    let status = fixture
        .prepare_recovery("recover-scope")
        .expect("a recovery scope may prepare");
    assert!(
        matches!(
            status,
            yi_agent_lifecycle::foreground::RecoveryOperationStatus::Ready(_)
        ),
        "the fixture's single proven execution yields a ready preview, got {status:?}"
    );
    fixture
        .coordinator()
        .foreground_recovery_status(&authorization, &fixture.fence().root, "recover-scope")
        .expect("a recovery scope may query");

    // Binding is not.
    let bound = fixture
        .coordinator()
        .bind_foreground_driver(&authorization, "recovery-scope-bind");
    assert!(
        matches!(bound, Err(RuntimeCoordinatorError::AuthorityDenied(_))),
        "a recovery scope must not bind a driver, got {bound:?}"
    );

    // Spawning is not.
    let spawned = fixture.spawn("must not start").await;
    assert!(
        spawned.is_err(),
        "a stalled root under recovery authority must not admit a spawn, got {spawned:?}"
    );
    let _ = root;
}

/// A second operation cannot steal the same stalled attempt.
///
/// Two operations that both saw the same stalled root must not both commit: the CAS on
/// the expected attempt is what turns "at most one successor" from a hope into a fact.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_only_one_recovery_operation_can_commit() {
    let fixture = ForegroundFixture::stalled_from_watchdog().await;
    let count = fixture.attempt_count();
    let first = match fixture.prepare_recovery("recover-a").unwrap() {
        yi_agent_lifecycle::foreground::RecoveryOperationStatus::Ready(preview) => preview,
        other => panic!("expected a ready preview, got {other:?}"),
    };
    // The second prepare is refused because the root is already frozen under the first
    // operation's set, which is the honest answer: it did not get its own impact.
    let second = fixture.prepare_recovery("recover-b");
    assert!(
        second.is_err(),
        "a second freeze over the same root must be refused, got {second:?}"
    );

    let result = fixture.recover(&first).unwrap();
    assert_eq!(result.operation_id, "recover-a");
    assert_eq!(
        fixture.attempt_count(),
        count + 1,
        "one committed operation, one successor"
    );
}

/// A recovery receipt survives the token that produced it.
///
/// The host may lose the answer and ask later, possibly after the confirmation expired
/// or the daemon restarted. The receipt is durable history, so the query must still
/// answer — and it must still require authority.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_a_committed_receipt_outlives_its_token() {
    let fixture = ForegroundFixture::stalled_from_watchdog().await;
    let preview = match fixture.prepare_recovery("recover-durable").unwrap() {
        yi_agent_lifecycle::foreground::RecoveryOperationStatus::Ready(preview) => preview,
        other => panic!("expected a ready preview, got {other:?}"),
    };
    let committed = fixture.recover(&preview).unwrap();

    let status = fixture
        .coordinator()
        .foreground_recovery_status(
            &fixture.authorization(),
            &preview.request.expected.root,
            "recover-durable",
        )
        .expect("the query is authorized")
        .expect("the operation exists");
    match status {
        yi_agent_lifecycle::foreground::RecoveryOperationStatus::Committed(result) => {
            assert_eq!(result, committed);
        }
        other => panic!("a committed operation must read back committed, got {other:?}"),
    }

    // An unknown operation is absent, not an error and not a false success.
    let absent = fixture
        .coordinator()
        .foreground_recovery_status(
            &fixture.authorization(),
            &preview.request.expected.root,
            "never-prepared",
        )
        .expect("the query is authorized");
    assert!(absent.is_none());
}

/// A stale fence cannot prepare, and a forged token cannot commit.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_recovery_refuses_a_stale_fence_or_a_forged_token() {
    let fixture = ForegroundFixture::stalled_from_watchdog().await;
    let mut stale = fixture.fence();
    stale.binding_epoch = stale.binding_epoch.saturating_sub(1);
    let request = yi_agent_lifecycle::foreground::RecoveryRequest {
        expected: stale,
        operation_id: "recover-stale".into(),
    };
    let refused = fixture
        .coordinator()
        .prepare_foreground_recovery(&fixture.authorization(), &request)
        .expect_err("a stale binding epoch must be refused");
    assert!(
        matches!(
            refused,
            RuntimeCoordinatorError::Repository(
                yi_agent_store::repository::RepositoryError::Foreground(
                    yi_agent_store::foreground::ForegroundError::StaleDriver
                )
            )
        ),
        "got {refused:?}"
    );

    let preview = match fixture.prepare_recovery("recover-forged").unwrap() {
        yi_agent_lifecycle::foreground::RecoveryOperationStatus::Ready(preview) => preview,
        other => panic!("expected a ready preview, got {other:?}"),
    };
    let forged = yi_agent_lifecycle::foreground::SecretCapability::new("not-the-token");
    let refused = fixture
        .coordinator()
        .recover_foreground_root(&fixture.authorization(), &preview.request, &forged)
        .expect_err("a wrong token must not commit");
    assert!(
        matches!(
            refused,
            RuntimeCoordinatorError::Repository(
                yi_agent_store::repository::RepositoryError::Foreground(
                    yi_agent_store::foreground::ForegroundError::ConfirmationRequired
                )
            )
        ),
        "got {refused:?}"
    );
}

/// Recovering under another operation id with different parameters is a conflict.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_recovery_refuses_a_reused_operation_with_other_parameters() {
    let fixture = ForegroundFixture::stalled_from_watchdog().await;
    match fixture.prepare_recovery("recover-same-id").unwrap() {
        yi_agent_lifecycle::foreground::RecoveryOperationStatus::Ready(_) => {}
        other => panic!("expected a ready preview, got {other:?}"),
    }
    // Same id, different fence (a moved attempt): the stored fingerprint disagrees.
    let mut other = fixture.fence();
    other.driver_epoch = other.driver_epoch.saturating_add(7);
    let request = yi_agent_lifecycle::foreground::RecoveryRequest {
        expected: other,
        operation_id: "recover-same-id".into(),
    };
    let refused = fixture
        .coordinator()
        .prepare_foreground_recovery(&fixture.authorization(), &request)
        .expect_err("reusing an id with other parameters must be refused");
    assert!(
        matches!(
            refused,
            RuntimeCoordinatorError::Repository(
                yi_agent_store::repository::RepositoryError::Foreground(
                    yi_agent_store::foreground::ForegroundError::StaleDriver
                )
            )
        ),
        "got {refused:?}"
    );
}

/// A committed recovery is a durable fact, and reopening the database agrees.
///
/// The successor, the root pointer and the receipt are all read back through a second
/// coordinator: anything that only lived in memory would vanish here, which is the
/// failure a "recovery" that cannot survive a restart would produce.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn foreground_root_lifecycle_recovery_survives_a_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let fixture = ForegroundFixture::stalled_from_watchdog_in(directory.path()).await;
    let old_terminal = fixture.previous_terminal_json();
    let preview = match fixture.prepare_recovery("recover-restart").unwrap() {
        yi_agent_lifecycle::foreground::RecoveryOperationStatus::Ready(preview) => preview,
        other => panic!("expected a ready preview, got {other:?}"),
    };
    let committed = fixture.recover(&preview).unwrap();
    let successor = committed.successor.attempt_id.clone();
    drop(fixture);

    let reopened = RuntimeCoordinator::open_with_activation(
        &database,
        Arc::new(RecordingFactory),
        yi_agent_store::foreground::ForegroundActivation::for_test(true),
    )
    .expect("the database reopens");
    let root: TaskId = committed.previous.root_id.parse().unwrap();
    // Read the durable pointer, not the live supervisor: a reopened daemon has not
    // hydrated this session yet, and the question is what the database says.
    assert_eq!(
        reopened
            .repository_for_test()
            .expect("the repository lock is free")
            .active_attempt_id(&root)
            .expect("the root row is readable")
            .to_string(),
        successor,
        "the active attempt is the successor after a reopen"
    );
    assert_eq!(
        reopened.task_state(&root).unwrap(),
        "running",
        "the root is running, not falsely stalled"
    );
    let receipt = reopened
        .repository_for_test()
        .expect("the repository lock is free")
        .foreground_recovery_result(&root, "recover-restart")
        .expect("the receipt is readable")
        .expect("the receipt persisted");
    assert_eq!(receipt.successor.attempt_id, successor);
    assert_eq!(
        reopened
            .repository_for_test()
            .expect("the repository lock is free")
            .first_attempt_terminal_json(&root)
            .expect("the settled attempt is readable")
            .expect("the settled attempt kept its terminal"),
        old_terminal,
        "the old attempt's evidence is history, not something recovery rewrites"
    );
}

/// C2: the reported bug, end to end.
///
/// A kanban session that stays quiet is spawned from long after both worker budgets
/// have elapsed -- for an embedded session and a guardian-managed one alike. The
/// watchdog scan is real (`evaluate_watchdogs`), the progress count is real (zero),
/// and the spawn goes through the production admission path.
///
/// Before the role was separated from the state this is exactly what failed: the
/// scan settled the root, the settled root read as a settled parent, and every later
/// `spawn_agent` was refused with "a settled parent task (state: stalled) cannot
/// spawn descendants" -- including after an app restart, because the settled state
/// was durable.
#[tokio::test]
async fn session_delegation_lifecycle_managed_and_embedded_survive_worker_deadlines() {
    use yi_agent_store::repository::foreground::ForegroundClassification;

    for (label, classification) in [
        ("embedded", ForegroundClassification::Legacy),
        ("managed", ForegroundClassification::Managed),
    ] {
        let directory = TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let workspace = directory.path().join("project");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace_position = WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: workspace.clone(),
            path: workspace.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        };
        let factory = Arc::new(WorkspaceObservingFactory {
            starts: Arc::new(Mutex::new(Vec::new())),
            handles: Arc::new(Mutex::new(Vec::new())),
            workspace_service: Arc::new(StaticWorkspaceService {
                workspace: workspace_position,
            }),
            workspace_registry: None,
        });
        let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
        let attached = coordinator
            .attach_session_container(
                &format!("project:{label}:1"),
                &workspace,
                &[],
                "op-attach",
                None,
                None,
            )
            .await
            .unwrap();
        let root: yi_agent_core::TaskId = attached.root.root_id.parse().unwrap();
        let session: RootSessionId = attached.root.session_id.parse().unwrap();
        coordinator
            .record_foreground_class_for_test(&root, classification)
            .unwrap();

        let attempt: AttemptId = {
            let repository = coordinator.repository_for_test().unwrap();
            repository
                .execute_test_scalar_text(
                    "SELECT active_attempt_id FROM tasks WHERE id = ?1",
                    &root.to_string(),
                )
                .unwrap()
                .unwrap_or_else(|| panic!("{label}: the container has an active attempt"))
                .parse()
                .unwrap()
        };
        // Zero progress: the observation never moves, which is the state a session
        // sits in while the user is away. The budgets are measured against it.
        let started = Utc::now();
        coordinator
            .repository_for_test()
            .unwrap()
            .save_attempt_watchdog_snapshot(
                &root,
                &attempt,
                &WatchdogLimits::default(),
                &WatchdogUsage::default(),
                None,
                started,
                None,
            )
            .unwrap();

        assert_eq!(
            coordinator
                .evaluate_watchdogs(started + ChronoDuration::seconds(301))
                .await
                .unwrap(),
            0,
            "{label}: 301s of idleness must not settle a session container"
        );
        assert_eq!(
            coordinator
                .evaluate_watchdogs(started + ChronoDuration::seconds(2_701))
                .await
                .unwrap(),
            0,
            "{label}: the 2700s wall-time budget must not settle a session container"
        );
        assert_eq!(
            coordinator.task_state(&root).unwrap(),
            "queued",
            "{label}: the container's durable state must be untouched by the watchdog"
        );

        // The actual failing call from the bug report.
        let child = coordinator
            .spawn_child_and_admit(
                &session,
                &root,
                format!("{label}: work after a long quiet period"),
                yi_agent_core::subagent::task::ChildWriteMode::ReadOnly,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap_or_else(|error| {
                panic!("{label}: a live session must still spawn after quiet time: {error}")
            });
        assert_ne!(child, root);
    }
}
