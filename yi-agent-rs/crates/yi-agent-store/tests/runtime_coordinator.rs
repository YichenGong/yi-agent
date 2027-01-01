mod common;

use common::*;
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
    AttemptId, BudgetKind, ChildWriteMode, DeliveryReport, InheritedSandbox, PermissionRequestId,
    TaskId, TimeoutKind, WorkspaceLeaseId,
};
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, WorkerError, WorkerHandle, WorkerRecoveryAttestation,
    WorkerRecoveryContext, WorkerRecoveryPreflight, WorkerRecoveryPreflightResult, WorkerStart,
    WorkerWorkspace, WorkerWorkspaceService,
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
        common::recovery_context()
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
        common::recovery_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        common::start(request)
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
        common::recovery_context()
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
        common::recovery_context()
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
    workspace_service: Option<Arc<dyn WorkerWorkspaceService>>,
}

impl AgentWorkerFactory for MessageRecordingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        common::recovery_context()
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

    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceService>> {
        self.workspace_service.clone()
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

impl WorkerWorkspaceService for StaticWorkspaceService {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        common::in_place_workspace(self.workspace.clone())
    }

    fn workspace_in(
        &self,
        _task_id: &TaskId,
        workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        // The parent chose this directory; the position is exactly it.
        common::workspace_in(self.workspace.clone(), workdir)
    }

    fn read_only_workspace(
        &self,
        _parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        // Read-only runs in the same place; the mode never changes a position.
        Ok(self.workspace.clone())
    }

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

/// The prepared-workspace lookup the runtime consults for a parent-chosen
/// workdir. The test double holds exactly one prepared workspace.
struct GitWorkspaceService {
    repository_root: std::path::PathBuf,
}

impl GitWorkspaceService {
    fn new(repository_root: std::path::PathBuf) -> Self {
        Self { repository_root }
    }
}

impl WorkerWorkspaceService for GitWorkspaceService {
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
        common::read_only_workspace(&self.repository_root, parent)
    }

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

/// Models a non-git application root: read-only provisioning works in place,
/// while any coding request must be rejected by the coordinator before the
/// service is asked for a worktree.
/// Inspection is the registry's concern, so the double mirrors production: the
/// provider resolves positions, the registry reports deliveries.
#[derive(Clone)]
struct NonGitWorkspaceService {
    repository_root: std::path::PathBuf,
}

impl WorkerWorkspaceService for NonGitWorkspaceService {
    fn read_only_workspace(
        &self,
        parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        common::read_only_workspace(&self.repository_root, parent)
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
    workspace_service: Arc<dyn WorkerWorkspaceService>,
}

impl AgentWorkerFactory for WorkspaceObservingFactory {
    fn recovery_context_for(&self, request: &WorkerStart) -> WorkerRecoveryContext {
        request
            .workspace
            .as_ref()
            .map(workspace_recovery_context)
            .unwrap_or_else(durable_context)
    }

    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceService>> {
        common::default_workspace_service(Arc::clone(&self.workspace_service))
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

impl WorkerWorkspaceService for DerivedWorkspaceService {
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

impl WorkerWorkspaceService for FailingWorkspaceService {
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
        common::recovery_context()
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
        common::recovery_context()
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
        common::recovery_context()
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
        common::recovery_context()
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
        common::recovery_context()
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
            &yi_agent_core::SubagentTimeoutPolicy::default(),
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
            None,
            &yi_agent_core::SubagentTimeoutPolicy::default(),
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
    // becomes admissible. The release raises the wake-up flag and `cancel_task`
    // drains it, so the waiting child takes the slot on the spot: the admission
    // is observable as its own durable state, with no explicit start call (asking
    // again would now report "task already owns a worker").
    let (victim_session, victim_child) = &children[0];
    coordinator
        .cancel_task(victim_session, victim_child, false)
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
    // The freed permit is retained for the child that was already waiting, and
    // the release wakes that queue immediately -- earlier than any later arrival
    // can ask. The round-robin selection itself is pinned by `yi-agent-core`'s
    // scheduler tests (`roots_take_turns_when_contending_for_a_permit`,
    // `same_parent_requests_preserve_fifo_sequence_order`); what this asserts is
    // the end-to-end outcome: a later arrival cannot steal the freed slot.
    assert_eq!(coordinator.task_state(&waiting_child).unwrap(), "running");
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
    assert_eq!(coordinator.task_state(&waiting_child).unwrap(), "running");
    assert_eq!(coordinator.task_state(&later_child).unwrap(), "queued");
}

/// One resident slot and no live admission source.
///
/// This is the shape a released slot used to leave behind: nothing but a
/// settings save could re-run admission, so a queued resident stayed parked
/// until the operator touched a limit.
struct SingleResidentSlotFactory;

impl AgentWorkerFactory for SingleResidentSlotFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        common::recovery_context()
    }

    fn max_resident_subagents(&self) -> u16 {
        1
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move { Ok(joined_handle(request.cancellation)) })
    }
}

/// Seeds one running resident child and two queued ones in the same
/// conversation, in creation order, and returns `(session, running, older,
/// younger)`. The single resident slot is held by `running`.
async fn single_slot_with_two_queued(
    coordinator: &RuntimeCoordinator,
) -> (RootSessionId, TaskId, TaskId, TaskId) {
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();

    let running = coordinator.spawn_child(&session, &root).await.unwrap();
    coordinator.start_worker(&session, &running).await.unwrap();

    // Both later children are refused the single slot and stay durable as
    // `queued` -- the state the watchdog exempts from the idle and wall clocks.
    let older = coordinator.spawn_child(&session, &root).await.unwrap();
    assert!(
        coordinator.start_worker(&session, &older).await.is_err(),
        "the only resident slot is already held"
    );
    let younger = coordinator.spawn_child(&session, &root).await.unwrap();
    assert!(
        coordinator.start_worker(&session, &younger).await.is_err(),
        "the only resident slot is already held"
    );
    (session, running, older, younger)
}

/// The durable watchdog snapshot of a task's active attempt.
///
/// The attempt id is resolved through the task row, so a test can assert on a
/// child it never started (a capacity-refused one has a watchdog row from the
/// moment its attempt was created).
fn persisted_watchdog_snapshot(
    database: &Path,
    task: &TaskId,
) -> yi_agent_store::repository::PersistedAttemptWatchdog {
    let attempt: AttemptId = Connection::open(database)
        .unwrap()
        .query_row(
            "SELECT active_attempt_id FROM tasks WHERE id = ?1",
            [task.to_string()],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
        .parse()
        .unwrap();
    RuntimeRepository::open(database)
        .unwrap()
        .attempt_watchdog_snapshot(&attempt)
        .unwrap()
        .expect("a spawned attempt has a watchdog snapshot")
}

/// Reads the durable `attempts.started_at` of a task's active attempt through
/// the watchdog snapshot the store publishes.
fn durable_attempt_started_at(database: &Path, task: &TaskId) -> DateTime<Utc> {
    persisted_watchdog_snapshot(database, task)
        .observation
        .attempt_started_at
}

/// A released resident slot must wake the oldest queued resident immediately,
/// in FIFO order, with no live admission source wired.
///
/// The wake-up rides on the slot release itself (`cancel_task`), so no settings
/// save and no new user message are involved. Ordering is global FIFO by
/// `(created_at, task_id)`, not the order in which the coordinator happens to
/// walk its hash maps.
#[tokio::test]
async fn queued_resident_wakes_immediately_in_fifo_order_without_live_admission() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator =
        RuntimeCoordinator::open(&database, Arc::new(SingleResidentSlotFactory)).unwrap();
    assert!(
        coordinator.live_admission_wakeup().is_none(),
        "this test runs on static capacity: no live admission source is wired"
    );
    let (session, running, older, younger) = single_slot_with_two_queued(&coordinator).await;
    assert_eq!(coordinator.task_state(&running).unwrap(), "running");
    assert_eq!(coordinator.task_state(&older).unwrap(), "queued");
    assert_eq!(coordinator.task_state(&younger).unwrap(), "queued");

    let released_at = Utc::now();
    coordinator
        .cancel_task(&session, &running, false)
        .await
        .unwrap();

    assert_eq!(
        coordinator.task_state(&older).unwrap(),
        "running",
        "the released slot must go to the oldest queued resident right away"
    );
    assert_eq!(
        coordinator.task_state(&younger).unwrap(),
        "queued",
        "one freed slot admits exactly one queued resident"
    );
    assert_eq!(
        coordinator.maybe_wake_queued_residents().await,
        0,
        "the release's wake-up was already drained by cancel_task, so nothing is left dirty"
    );

    // The winner's clock starts when it is dequeued, not when it was spawned:
    // The store re-bases `attempts.started_at` on the queued -> running
    // transition, so the wall clock charges the work rather than the wait.
    let started_at = durable_attempt_started_at(&database, &older);
    assert!(
        started_at >= released_at,
        "the dequeued attempt must start at or after the slot was released \
         (started_at = {started_at}, released_at = {released_at})"
    );
}

/// A fair grant that lands on a *different* session's waiting child must still
/// start that child.
///
/// The wake pass walks candidates in global FIFO order and asks admission for
/// each one, but the scheduler picks the grantee by root/parent fairness and
/// retains the freed permit for it. A grantee that only holds a lease would stay
/// `queued` with no worker -- the state is exempt from the idle and wall
/// watchdogs, so nothing would ever start it and the single slot would be leaked
/// for the life of the daemon.
#[tokio::test]
async fn a_fair_grant_to_another_sessions_child_is_started_by_the_wake_pass() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator =
        RuntimeCoordinator::open(&database, Arc::new(SingleResidentSlotFactory)).unwrap();

    // Session A owns the only slot and asks for it again first, so its waiter is
    // the oldest candidate the wake pass visits.
    let session_a = coordinator.create_session().unwrap();
    let root_a = coordinator.root_task_id(&session_a).unwrap();
    let holding = coordinator.spawn_child(&session_a, &root_a).await.unwrap();
    coordinator
        .start_worker(&session_a, &holding)
        .await
        .unwrap();
    let older_waiter = coordinator.spawn_child(&session_a, &root_a).await.unwrap();
    assert!(
        coordinator
            .start_worker(&session_a, &older_waiter)
            .await
            .is_err(),
        "the only resident slot is already held"
    );

    // Session B asks later. Round-robin fairness rotates away from the root that
    // took the released permit, so the grant goes here even though the wake pass
    // asks for session A's older waiter first.
    let session_b = coordinator.create_session().unwrap();
    let root_b = coordinator.root_task_id(&session_b).unwrap();
    let younger_waiter = coordinator.spawn_child(&session_b, &root_b).await.unwrap();
    assert!(
        coordinator
            .start_worker(&session_b, &younger_waiter)
            .await
            .is_err(),
        "the only resident slot is already held"
    );

    coordinator
        .cancel_task(&session_a, &holding, false)
        .await
        .unwrap();

    let running: Vec<&TaskId> = [&older_waiter, &younger_waiter]
        .into_iter()
        .filter(|child| coordinator.task_state(child).unwrap() == "running")
        .collect();
    assert_eq!(
        running.len(),
        1,
        "the freed slot must admit exactly one queued resident (older_waiter = {}, \
         younger_waiter = {})",
        coordinator.task_state(&older_waiter).unwrap(),
        coordinator.task_state(&younger_waiter).unwrap()
    );
    // The grantee owns a worker, not merely a lease: `running` is written by the
    // same transition that starts the worker, so asking again must be refused as
    // "already owns a worker" instead of starting it a second time.
    let grantee_session = if running[0] == &older_waiter {
        &session_a
    } else {
        &session_b
    };
    assert!(
        coordinator
            .start_worker(grantee_session, running[0])
            .await
            .is_err(),
        "the grantee must already own a worker"
    );
    // Nothing may hold a resident lease without a running worker: a lease behind
    // a queued task is a slot no later admission can ever get back.
    for task in coordinator.resident_lease_tasks() {
        assert_eq!(
            coordinator.task_state(&task).unwrap(),
            "running",
            "a resident lease holder must own a running worker"
        );
    }
}

/// A child refused a resident slot is parked on the global queue, and its queue
/// deadline starts at that refusal.
///
/// `queued` exempts the attempt from the idle and wall clocks, so
/// `max_resource_wait_secs` is the only clock still bounding it -- and it needs a
/// start time to fire at all. The state machine never writes one for this park
/// (`start_worker` refuses before any transition), so the refusal itself has to.
#[tokio::test]
async fn a_capacity_refused_child_arms_the_global_wait_clock_until_it_is_dequeued() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator =
        RuntimeCoordinator::open(&database, Arc::new(SingleResidentSlotFactory)).unwrap();
    let before = Utc::now();
    let (session, running, older, _younger) = single_slot_with_two_queued(&coordinator).await;

    let parked = persisted_watchdog_snapshot(&database, &older);
    let wait_started = parked
        .observation
        .resource_wait_started_at
        .expect("a capacity refusal must arm the queue deadline");
    assert!(
        wait_started >= before,
        "the queue deadline starts at the refusal (wait_started = {wait_started}, \
         before = {before})"
    );
    assert_eq!(
        parked.current_wait.map(|wait| wait.resource_key),
        Some("resident:global".to_string()),
        "the wait is on the global resident queue"
    );

    // Asking again while the slot is still held must not push the deadline out:
    // the wait began when the attempt first joined the queue.
    assert!(
        coordinator.start_worker(&session, &older).await.is_err(),
        "the only resident slot is still held"
    );
    assert_eq!(
        persisted_watchdog_snapshot(&database, &older)
            .observation
            .resource_wait_started_at,
        Some(wait_started),
        "a repeated refusal must keep the original queue deadline"
    );

    // Freeing the slot dequeues the waiter: the wait is over, so both wait
    // fields clear and the attempt's own clocks start now.
    let released_at = Utc::now();
    coordinator
        .cancel_task(&session, &running, false)
        .await
        .unwrap();
    assert_eq!(coordinator.task_state(&older).unwrap(), "running");
    let dequeued = persisted_watchdog_snapshot(&database, &older);
    assert_eq!(
        dequeued.observation.resource_wait_started_at, None,
        "a dequeued attempt is no longer waiting for a resource"
    );
    assert_eq!(dequeued.current_wait, None);
    assert!(
        dequeued.observation.attempt_started_at >= released_at,
        "dequeue must restart the wall clock (started_at = {}, released_at = {released_at})",
        dequeued.observation.attempt_started_at
    );
    assert!(
        dequeued.observation.last_meaningful_at >= released_at,
        "dequeue must re-base the idle clock (last_meaningful_at = {})",
        dequeued.observation.last_meaningful_at
    );
}

/// Once the runtime is draining, a freed resident slot must not wake the queue.
///
/// `begin_draining` is the shutdown barrier: it is set before any worker is
/// cancelled or asked to checkpoint, and this daemon process never reopens it.
/// The guard in `maybe_wake_queued_residents` is defence in depth here --
/// `ensure_admitting` refuses every start while draining, so the child would be
/// left queued either way; what this pins is that the queue survives shutdown
/// parked for the next process. The guard itself is pinned by the unit test
/// `draining_leaves_the_resident_wakeup_flag_untouched`.
#[tokio::test]
async fn shutdown_suppresses_queued_resident_wakeup() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator =
        RuntimeCoordinator::open(&database, Arc::new(SingleResidentSlotFactory)).unwrap();
    let (session, running, older, _younger) = single_slot_with_two_queued(&coordinator).await;

    coordinator.begin_draining().await.unwrap();
    coordinator
        .cancel_task(&session, &running, false)
        .await
        .unwrap();

    assert_eq!(
        coordinator.task_state(&older).unwrap(),
        "queued",
        "a draining runtime must leave the queue parked for the next process"
    );
    assert_eq!(
        coordinator.maybe_wake_queued_residents().await,
        0,
        "a draining runtime must not run the wake pass at all"
    );
    assert_eq!(
        coordinator.task_state(&older).unwrap(),
        "queued",
        "repeated wake attempts must not admit anything once draining started"
    );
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
        last_error: None,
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
        last_error: None,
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
                    last_error: None,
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
                    last_error: None,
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
                    last_error: None,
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
        wind_down_secs: Some(300),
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
        last_provider_error: None,
        wind_down_sent_at: None,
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
                wind_down_secs: Some(300),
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
        assert_eq!(snapshot.limits.max_provider_retries, Some(15));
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
    factory.handles.lock().unwrap()[0].report_provider_retry(None);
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

/// Reaching the provider-retry budget must persist the last reported provider error,
/// so the terminal record says *why* the attempt was killed and not just that a
/// counter ran out. Driven end to end: worker reports -> reconcile -> watchdog scan.
#[tokio::test]
async fn exhausting_provider_retries_budget_persists_last_provider_error_summary() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &task).await.unwrap();

    let last_error = "429 too many requests: retry after 30s";
    {
        let handles = factory.handles.lock().unwrap();
        let handle = &handles[0];
        // 14 reports carry the error summary; the 15th has none. A summary-less retry
        // must not erase the error already on record.
        for _ in 0..14 {
            handle.report_provider_retry(Some(last_error.to_string()));
        }
        handle.report_provider_retry(None);
    }
    coordinator.reconcile_worker_events().await.unwrap();

    let repository = RuntimeRepository::open(&database).unwrap();
    let attempt = repository.active_attempt_id(&task).unwrap();
    let usage = repository.watchdog_usage(&task, &attempt).unwrap();
    assert_eq!(
        usage.provider_retries, 15,
        "one provider retry per reported event"
    );
    assert_eq!(
        usage.last_provider_error.as_deref(),
        Some(last_error),
        "the summary-less 15th retry must keep the recorded provider error"
    );

    assert_eq!(coordinator.evaluate_watchdogs(Utc::now()).await.unwrap(), 1);
    assert_eq!(coordinator.task_state(&task).unwrap(), "budget_exhausted");

    let terminal: serde_json::Value = serde_json::from_str(
        &repository
            .attempt_terminal_json_for_task(&task)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(terminal["watchdog"]["last_error"], last_error);
    assert_eq!(terminal["outcome"]["kind"], "budget_exhausted");
    assert_eq!(terminal["outcome"]["budget_kind"], "ProviderRetries");
    assert_eq!(
        terminal["outcome"]["summary"],
        format!("provider retry budget exhausted: {last_error}")
    );
    let audited: String = repository
        .event_records_after(0)
        .unwrap()
        .into_iter()
        .find(|event| event.event == RuntimeEvent::TaskBudgetExhausted)
        .expect("the budget terminal must be audited")
        .payload_json;
    assert_eq!(audited, terminal.to_string());
}

#[tokio::test]
async fn coordinator_requests_permission_for_a_running_task() {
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
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.permission_request_state(&request).unwrap(),
        "pending"
    );
}

/// Resolves a prepared workdir while letting the root run elsewhere, so the
/// root's row and the child's resolved row never share a workspace path.
#[derive(Clone)]
struct PreparedWorkdirService {
    in_place: WorkerWorkspace,
    prepared: WorkerWorkspace,
}

impl WorkerWorkspaceService for PreparedWorkdirService {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        common::in_place_workspace(self.in_place.clone())
    }

    fn workspace_in(
        &self,
        _task_id: &TaskId,
        _workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(self.prepared.clone())
    }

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
        workspace_service: Some(service.clone() as Arc<dyn WorkerWorkspaceService>),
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
        workspace_service: service.clone() as Arc<dyn WorkerWorkspaceService>,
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

    // The mode is a task-row column, not just the request field: the root
    // keeps `Coding`, a recoverable child parses back `ReadOnly` through the
    // recovery query, and a row inserted without one falls back to the DDL
    // default `Coding`.
    let mut repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.task_workspace_mode(&root).unwrap(),
        ChildWriteMode::Coding
    );
    assert_eq!(
        repository.task_workspace_mode(&child).unwrap(),
        ChildWriteMode::ReadOnly
    );
    let recovering = TaskId::new();
    let recovering_attempt = AttemptId::new();
    repository
        .create_child_task_with_attempt_and_objective(
            &recovering,
            &session,
            &root,
            1,
            &recovering_attempt,
            1,
            "recovery_required",
            "recovering",
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            &yi_agent_core::SubagentTimeoutPolicy::default(),
        )
        .unwrap();
    let legacy = TaskId::new();
    repository
        .create_child_task(&legacy, &session, &root, 1, "queued")
        .unwrap();
    let recovered = repository.recovered_tasks().unwrap();
    let row = recovered
        .iter()
        .find(|row| row.task_id == recovering)
        .expect("the recoverable child is listed");
    assert_eq!(row.workspace_mode, ChildWriteMode::ReadOnly);
    assert_eq!(
        repository.task_workspace_mode(&legacy).unwrap(),
        ChildWriteMode::Coding
    );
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
        workspace_service: Some(service.clone() as Arc<dyn WorkerWorkspaceService>),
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
        workspace_service: Some(service.clone() as Arc<dyn WorkerWorkspaceService>),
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

    // The same column travels through the recovery query and the legacy
    // insert: a recoverable child parses back its recorded value, while a row
    // inserted without one reads back as `None` (no inheritance).
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let recovering = TaskId::new();
    let recovering_attempt = AttemptId::new();
    repository
        .create_child_task_with_attempt_and_objective(
            &recovering,
            &session,
            &root,
            1,
            &recovering_attempt,
            1,
            "recovery_required",
            "recovering",
            ChildWriteMode::ReadOnly,
            None,
            None,
            Some(InheritedSandbox::DangerFullAccess),
            None,
            &yi_agent_core::SubagentTimeoutPolicy::default(),
        )
        .unwrap();
    let legacy = TaskId::new();
    repository
        .create_child_task(&legacy, &session, &root, 1, "queued")
        .unwrap();
    let recovered = repository.recovered_tasks().unwrap();
    let row = recovered
        .iter()
        .find(|row| row.task_id == recovering)
        .expect("the recoverable child is listed");
    assert_eq!(
        row.inherited_sandbox,
        Some(InheritedSandbox::DangerFullAccess)
    );
    assert_eq!(repository.task_inherited_sandbox(&legacy).unwrap(), None);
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
            None,
            &yi_agent_core::SubagentTimeoutPolicy::default(),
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
        wind_down_secs: Some(300),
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

    // 会话 B：手工造一条未 hydrate 的 `running` 越限快照。
    //
    // 必须是 `running` 而不是 `queued`：`queued`/`waiting_for_resource` 已被豁免于
    // idle/墙钟（等在队列里不算「卡住」），那样这条坏记录根本走不到 commit，
    // 「逐条隔离」也就无从验证。
    let started = DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let limits = WatchdogLimits {
        max_turns: None,
        max_wall_time_secs: None,
        wind_down_secs: Some(300),
        max_idle_time_secs: Some(1),
        ..WatchdogLimits::default()
    };
    {
        let mut repository = RuntimeRepository::open(&database).unwrap();
        let session = RootSessionId::new();
        let task = yi_agent_core::TaskId::new();
        let attempt = yi_agent_core::AttemptId::new();
        repository
            .create_task_with_attempt(&task, &session, &attempt, 1, "running")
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
        // 让已 hydrate 的那个也越限：同样先推进到 `running`，否则它也躲在
        // `queued` 的豁免里。
        repository
            .transition_task(&hydrated_root, "running", RuntimeEvent::TaskStarted)
            .unwrap();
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
        workspace_service: Some(service.clone() as Arc<dyn WorkerWorkspaceService>),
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
        workspace_service: Some(service.clone() as Arc<dyn WorkerWorkspaceService>),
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
            None,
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
        common::recovery_context()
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

#[tokio::test]
async fn a_session_container_survives_worker_deadlines() {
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
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    // A plain application-root attach promotes the root to a session container: a
    // conversation that owns delegation and never runs a daemon worker.
    let attached = coordinator
        .attach_application_root("project:container:1", &workspace, &[], None)
        .await
        .unwrap();
    let root: TaskId = attached.root_task_id;
    let session: RootSessionId = attached.session_id;

    let attempt: AttemptId = Connection::open(&database)
        .unwrap()
        .query_row(
            "SELECT active_attempt_id FROM tasks WHERE id = ?1",
            [root.to_string()],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
        .parse()
        .unwrap();
    // Zero progress: the observation never moves, which is the state a session sits
    // in while the user is away. The budgets are measured against it.
    let started = Utc::now();
    RuntimeRepository::open(&database)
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
        "301s of idleness must not settle a session container"
    );
    assert_eq!(
        coordinator
            .evaluate_watchdogs(started + ChronoDuration::seconds(2_701))
            .await
            .unwrap(),
        0,
        "the 2700s wall-time budget must not settle a session container"
    );
    assert_eq!(
        coordinator.task_state(&root).unwrap(),
        "queued",
        "the container's durable state must be untouched by the watchdog"
    );

    // The actual failing call from the bug report.
    let child = coordinator
        .spawn_child_and_admit(
            &session,
            &root,
            "work after a long quiet period".into(),
            yi_agent_core::subagent::task::ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap_or_else(|error| {
            panic!("a live session must still spawn after quiet time: {error}")
        });
    assert_ne!(child, root);
}

// ---- per-role subagent routing -------------------------------------------

/// Records the `subagent_role` on every `WorkerStart` it is asked to build, so a
/// test can prove the store stamped the *persisted* role rather than a default.
#[derive(Clone, Default)]
struct RoleRecordingFactory {
    seen: Arc<Mutex<Vec<Option<yi_agent_core::subagent::SubagentRole>>>>,
}

impl AgentWorkerFactory for RoleRecordingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        common::recovery_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        self.seen.lock().unwrap().push(request.subagent_role);
        Box::pin(async move { Ok(joined_handle(request.cancellation)) })
    }
}

/// The role accepted at spawn must survive to the row *and* to the worker start.
/// If either link breaks, a child spawned as `explore` silently runs on the
/// generic model, which is the failure this whole feature exists to avoid.
#[tokio::test]
async fn a_spawned_role_is_persisted_and_reaches_the_worker_start() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = RoleRecordingFactory::default();
    let seen = Arc::clone(&factory.seen);
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(factory)).unwrap();

    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator
        .spawn_child_and_admit(
            &session,
            &root,
            "map the codebase".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            None,
            Some(yi_agent_core::subagent::SubagentRole::Explore),
        )
        .await
        .unwrap();

    assert_eq!(
        coordinator.task_subagent_role(&child).unwrap(),
        Some(yi_agent_core::subagent::SubagentRole::Explore),
        "the role must be durable, not just in memory"
    );
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[Some(yi_agent_core::subagent::SubagentRole::Explore)],
        "the persisted role must reach WorkerStart"
    );
}

/// `start_worker` reads the role from the row, not from a variable captured at
/// spawn time. That is what makes recovery work: after a restart the only thing
/// left is the row, and a role held only in memory would be lost.
#[tokio::test]
async fn the_worker_start_reads_the_role_from_the_row() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = RoleRecordingFactory::default();
    let seen = Arc::clone(&factory.seen);
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(factory)).unwrap();

    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    // Queue without admitting, so the worker start happens after the row is
    // rewritten: this is the shape a restart-recovery start has.
    let child = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "review the patch".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            None,
            Some(yi_agent_core::subagent::SubagentRole::Review),
        )
        .await
        .unwrap();
    assert!(
        seen.lock().unwrap().is_empty(),
        "queuing must not start a worker"
    );

    coordinator
        .set_task_subagent_role(&child, Some(yi_agent_core::subagent::SubagentRole::Plan))
        .unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[Some(yi_agent_core::subagent::SubagentRole::Plan)],
        "the row is the source of truth at start time"
    );
}

/// A generic child (no role) must keep running on the generic model: the store
/// must not invent a role just because the column exists.
#[tokio::test]
async fn a_generic_child_reaches_the_worker_start_without_a_role() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = RoleRecordingFactory::default();
    let seen = Arc::clone(&factory.seen);
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(factory)).unwrap();

    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();
    coordinator.start_worker(&session, &child).await.unwrap();

    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[None],
        "an unroled spawn must stay unroled"
    );
}

/// `set_task_model` is what the worker-start path calls once it has resolved the
/// real model name, and the summary readers must surface it.
#[tokio::test]
async fn the_resolved_model_is_recorded_and_listed() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    let child = coordinator.spawn_child(&session, &root).await.unwrap();

    coordinator
        .set_task_model(&child, "claude-sonnet-4.5")
        .unwrap();
    assert_eq!(
        coordinator.task_model(&child).unwrap().as_deref(),
        Some("claude-sonnet-4.5")
    );
    // The summary path is what the desktop/IPC list reads; assert the model
    // actually surfaces there, over the same database the coordinator wrote.
    let repository = RuntimeRepository::open(&database).unwrap();
    let summaries = repository.task_summaries(Some(&session), false).unwrap();
    let summary = summaries
        .iter()
        .find(|summary| summary.task_id == child.to_string())
        .expect("the child is listed");
    assert_eq!(summary.model.as_deref(), Some("claude-sonnet-4.5"));
}

/// A prepared-workspace lookup that exists only to refuse: `observe_workdir`
/// rejects every path, modelling a parent that named a directory the daemon
/// cannot accept. Everything before it (the git precondition included) still
/// passes, so a failure isolates the observation step.
struct RefusingWorkspaceRegistry;

impl WorkerWorkspaceService for RefusingWorkspaceRegistry {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        // Nothing is created: the task runs in place, as it would in production.
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: std::env::temp_dir(),
            path: std::env::temp_dir(),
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
        // Only observation is refused; resolution has to work or the fixture
        // would fail for the wrong reason.
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: workdir.to_path_buf(),
            path: workdir.to_path_buf(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        })
    }

    fn register_prepared(&self, _workspace: &WorkerWorkspace) {}

    fn prepared_workspace_for_workdir(
        &self,
        _workdir: &std::path::Path,
    ) -> Option<WorkerWorkspace> {
        None
    }

    /// The single refusal this fixture exists for.
    fn observe_workdir(&self, _workdir: &std::path::Path) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup("workdir does not exist".into()))
    }
}

#[tokio::test]
async fn invalid_coding_workdir_leaves_no_orphan_task_in_supervisor_or_store() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    // `coding_git_precondition` skips paths that are not directories, so the
    // refused workdir must be a real, healthy git checkout for the registry's
    // refusal to be the only thing that can fail. A missing directory would be
    // rejected by `observe_workdir`'s own `is_dir()` check instead, which is a
    // different gate and would prove nothing about this ordering.
    let refused = directory.path().join("refused-child");
    std::fs::create_dir_all(&refused).unwrap();
    initialize_git_repository(&refused);
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(
            Arc::new(RefusingWorkspaceRegistry) as Arc<dyn WorkerWorkspaceService>
        ),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    let result = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "implement".into(),
            ChildWriteMode::Coding,
            None,
            Some(refused.clone()),
            None,
            None,
            None,
            None,
        )
        .await;
    assert!(
        result.is_err(),
        "a workdir the registry refuses must fail the spawn"
    );

    // No child may survive in the supervisor: a refused spawn must not register
    // work that the model can enumerate or that the watchdog can later stall.
    let children = coordinator.direct_children(&session, &root).await.unwrap();
    assert!(
        children.is_empty(),
        "a refused spawn left {children:?} in the supervisor"
    );

    // And no row may survive in SQLite, read back through a fresh connection so
    // the assertion sees committed state rather than a live lock.
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.queued_task_count().unwrap(),
        0,
        "a refused spawn left a queued child row"
    );
    let snapshots = repository.task_snapshots().unwrap();
    assert_eq!(
        snapshots.len(),
        1,
        "only the root task may exist, found {snapshots:?}"
    );
    assert_eq!(snapshots[0].task_id, root.to_string());
}

/// Two concurrent coding children must not share one workdir. The second spawn
/// is refused at admission, naming the occupying child, before it writes any
/// row: a refusal that left a queued ghost task would litter the session with
/// work that can never run.
#[tokio::test]
async fn concurrent_coding_spawns_in_same_workdir_reject_the_second_without_ghost_row() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let wt_a = directory.path().join("wt_a");
    let wt_b = directory.path().join("wt_b");
    std::fs::create_dir_all(&wt_a).unwrap();
    std::fs::create_dir_all(&wt_b).unwrap();
    initialize_git_repository(&wt_a);
    initialize_git_repository(&wt_b);
    let service = Arc::new(StaticWorkspaceService {
        workspace: WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: wt_a.clone(),
            path: wt_a.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        },
    });
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(service as Arc<dyn WorkerWorkspaceService>),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    let child1 = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "first coding child".into(),
            ChildWriteMode::Coding,
            None,
            Some(wt_a.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    coordinator.start_worker(&session, &child1).await.unwrap();

    let error = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "second coding child".into(),
            ChildWriteMode::Coding,
            None,
            Some(wt_a.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    match error {
        RuntimeCoordinatorError::CodingWorkdirInUse { occupying_task, .. } => {
            assert_eq!(
                occupying_task, child1,
                "the first child is the active occupant of the workdir"
            );
        }
        other => panic!("expected CodingWorkdirInUse, got {other:?}"),
    }

    let rows = RuntimeRepository::open(&database)
        .unwrap()
        .task_snapshots()
        .unwrap();
    let mut ids: Vec<String> = rows.into_iter().map(|row| row.task_id).collect();
    ids.sort();
    let mut expected = vec![root.to_string(), child1.to_string()];
    expected.sort();
    assert_eq!(
        ids, expected,
        "the refused spawn must not leave a ghost task row"
    );

    coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "coding child in another worktree".into(),
            ChildWriteMode::Coding,
            None,
            Some(wt_b.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("a distinct workdir admits a second concurrent coding child");

    coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "read-only sibling".into(),
            ChildWriteMode::ReadOnly,
            None,
            Some(wt_a.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("a read-only child may inspect an occupied coding workdir");
}

/// Once the previous coding child settles, its workdir is free: reuse is a
/// serial pattern, only concurrency is refused.
#[tokio::test]
async fn coding_workdir_can_be_reused_serially_after_first_child_settles() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let wt_a = directory.path().join("wt_a");
    std::fs::create_dir_all(&wt_a).unwrap();
    initialize_git_repository(&wt_a);
    let service = Arc::new(StaticWorkspaceService {
        workspace: WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: wt_a.clone(),
            path: wt_a.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        },
    });
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(service as Arc<dyn WorkerWorkspaceService>),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    let child1 = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "first coding child".into(),
            ChildWriteMode::Coding,
            None,
            Some(wt_a.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    coordinator.start_worker(&session, &child1).await.unwrap();
    coordinator
        .cancel_task(&session, &child1, false)
        .await
        .unwrap();
    assert_eq!(coordinator.task_state(&child1).unwrap(), "cancelled");

    let child2 = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "second coding child reusing the workdir".into(),
            ChildWriteMode::Coding,
            None,
            Some(wt_a.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("a settled coding child frees its workdir for serial reuse");
    assert_ne!(child2, child1);
}

/// A coding child must not start in a worktree that already carries
/// uncommitted work: it would spend minutes running and then fail at delivery
/// when the inspection reports `child worktree is dirty`. The refusal is
/// synchronous, happens before any row is written, and names the paths.
#[tokio::test]
async fn coding_spawn_rejects_dirty_workdir_synchronously() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let wt = directory.path().join("wt_dirty");
    std::fs::create_dir_all(&wt).unwrap();
    initialize_git_repository(&wt);
    // One modified tracked file plus six untracked ones: both kinds of dirt
    // must count, and `git status --porcelain` sorts the listing by path, so
    // the modified `README.md` leads.
    std::fs::write(wt.join("README.md"), "modified\n").unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"] {
        std::fs::write(wt.join(name), "uncommitted\n").unwrap();
    }
    let service = Arc::new(StaticWorkspaceService {
        workspace: WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: wt.clone(),
            path: wt.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        },
    });
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(service as Arc<dyn WorkerWorkspaceService>),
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
            "coding child in a dirty worktree".into(),
            ChildWriteMode::Coding,
            None,
            Some(wt.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap_err();

    match error {
        RuntimeCoordinatorError::CodingWorkdirDirty {
            workdir,
            dirty_summary,
        } => {
            assert_eq!(workdir, wt.canonicalize().unwrap_or_else(|_| wt.clone()));
            let lines: Vec<&str> = dirty_summary.lines().collect();
            assert_eq!(
                lines.len(),
                6,
                "five paths plus the overflow marker, got: {dirty_summary}"
            );
            assert!(dirty_summary.contains("a.txt"), "{dirty_summary}");
            assert!(
                dirty_summary.contains("M README.md"),
                "a modified tracked file is dirt too: {dirty_summary}"
            );
            assert!(
                !dirty_summary.contains("e.txt") && !dirty_summary.contains("f.txt"),
                "only the first five paths are listed: {dirty_summary}"
            );
            assert_eq!(lines[5], "(+2 more)", "{dirty_summary}");
        }
        other => panic!("expected CodingWorkdirDirty, got {other:?}"),
    }

    let snapshots = RuntimeRepository::open(&database)
        .unwrap()
        .task_snapshots()
        .unwrap();
    assert_eq!(
        snapshots.len(),
        1,
        "a refused spawn must not insert a child row, found {snapshots:?}"
    );
    assert_eq!(snapshots[0].task_id, root.to_string());
}

/// Ordering matters: while a coding sibling is live its in-progress edits are
/// the sibling's, so the refusal names the occupant instead of blaming the
/// parent for leaving dirt behind. The in-use verdict must win over the dirty
/// one even though the workdir really is dirty at that moment.
#[tokio::test]
async fn coding_spawn_reports_in_use_before_dirty_when_sibling_active() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let wt = directory.path().join("wt_shared");
    std::fs::create_dir_all(&wt).unwrap();
    initialize_git_repository(&wt);
    let service = Arc::new(StaticWorkspaceService {
        workspace: WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: wt.clone(),
            path: wt.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        },
    });
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(service as Arc<dyn WorkerWorkspaceService>),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    let child_a = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "first coding child".into(),
            ChildWriteMode::Coding,
            None,
            Some(wt.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("a clean worktree admits a coding child");
    coordinator.start_worker(&session, &child_a).await.unwrap();

    // The live child edits its workdir: dirt the parent did not leave.
    std::fs::write(wt.join("in-progress.txt"), "edit\n").unwrap();

    let error = coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "second coding child".into(),
            ChildWriteMode::Coding,
            None,
            Some(wt.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    match error {
        RuntimeCoordinatorError::CodingWorkdirInUse { occupying_task, .. } => {
            assert_eq!(
                occupying_task, child_a,
                "the live sibling is the occupant, not leftover dirt"
            );
        }
        other => panic!("expected CodingWorkdirInUse, got {other:?}"),
    }
}

/// Read-only children inspect a directory without mutating it, so uncommitted
/// work in that directory is none of their business.
#[tokio::test]
async fn read_only_spawn_allows_dirty_git_workdir() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let wt = directory.path().join("wt_dirty");
    std::fs::create_dir_all(&wt).unwrap();
    initialize_git_repository(&wt);
    std::fs::write(wt.join("uncommitted.txt"), "dirty\n").unwrap();
    let service = Arc::new(StaticWorkspaceService {
        workspace: WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: wt.clone(),
            path: wt.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        },
    });
    let factory = Arc::new(MessageRecordingFactory {
        workspace_service: Some(service as Arc<dyn WorkerWorkspaceService>),
        ..Default::default()
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    let session = coordinator.create_session().unwrap();
    let root = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &root).await.unwrap();

    coordinator
        .spawn_child_with_objective(
            &session,
            &root,
            "read-only child in a dirty worktree".into(),
            ChildWriteMode::ReadOnly,
            None,
            Some(wt.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("a read-only child may inspect a dirty git workdir");
}

// ---------------------------------------------------------------------------
// Watchdog wind-down: one durable claim, one advisory notice, no terminal.
// ---------------------------------------------------------------------------

/// Limits that only govern the wall clock: the wind-down window opens at 540s
/// and the hard timeout lands at 600s, with no idle/budget deadlines to fire
/// first and muddy the verdict.
fn wind_down_limits() -> WatchdogLimits {
    WatchdogLimits {
        max_turns: None,
        max_tokens: None,
        max_cost_micros: None,
        max_wall_time_secs: Some(600),
        wind_down_secs: Some(60),
        max_idle_time_secs: None,
        max_resource_wait_secs: None,
        max_provider_retries: None,
        max_tool_retries: None,
        max_rework_cycles: None,
    }
}

fn wind_down_events(
    events: &[yi_agent_store::repository::PersistedEvent],
    task: &TaskId,
) -> Vec<yi_agent_store::repository::PersistedEvent> {
    events
        .iter()
        .filter(|event| event.task_id == *task && event.event == RuntimeEvent::TaskWindDown)
        .cloned()
        .collect()
}

async fn active_attempt(database: &Path, task: &TaskId) -> AttemptId {
    Connection::open(database)
        .unwrap()
        .query_row(
            "SELECT active_attempt_id FROM tasks WHERE id = ?1",
            [task.to_string()],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn mark_wind_down_sent_claims_the_notice_once_and_appends_one_event() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let coordinator = RuntimeCoordinator::open(&database, Arc::new(RecordingFactory)).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();
    let attempt = active_attempt(&database, &task).await;
    let started = Utc::now();
    RuntimeRepository::open(&database)
        .unwrap()
        .save_attempt_watchdog_snapshot(
            &task,
            &attempt,
            &wind_down_limits(),
            &WatchdogUsage::default(),
            None,
            started,
            None,
        )
        .unwrap();

    let now = started + ChronoDuration::seconds(560);
    let mut repository = RuntimeRepository::open(&database).unwrap();
    assert!(
        repository
            .mark_wind_down_sent(&task, &attempt, 40, now)
            .unwrap(),
        "the first claim must win"
    );
    assert!(
        !repository
            .mark_wind_down_sent(&task, &attempt, 40, now)
            .unwrap(),
        "a second claim must not send again"
    );
    assert!(
        !repository
            .mark_wind_down_sent(&task, &AttemptId::new(), 40, now)
            .unwrap(),
        "an attempt that does not exist is not a claim either"
    );

    let usage = repository.watchdog_usage(&task, &attempt).unwrap();
    assert_eq!(
        usage.wind_down_sent_at,
        Some(now),
        "the one-shot flag lives in usage_json and must persist"
    );
    let events = repository.event_records_after(0).unwrap();
    let wind_downs = wind_down_events(&events, &task);
    assert_eq!(wind_downs.len(), 1, "exactly one task_wind_down event");
    let payload: serde_json::Value = serde_json::from_str(&wind_downs[0].payload_json).unwrap();
    assert_eq!(payload["remaining_secs"], 40);
}

#[tokio::test]
async fn evaluate_watchdogs_sends_a_wind_down_once_inside_the_window() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &task).await.unwrap();

    let attempt = active_attempt(&database, &task).await;
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let started = Utc::now();
    repository
        .save_attempt_watchdog_snapshot(
            &task,
            &attempt,
            &wind_down_limits(),
            &WatchdogUsage::default(),
            None,
            started,
            None,
        )
        .unwrap();
    let started = repository
        .attempt_watchdog_snapshot(&attempt)
        .unwrap()
        .unwrap()
        .observation
        .attempt_started_at;

    // 560s in: 40s remain, inside the 60s lead window, short of the 600s wall.
    let tick = started + ChronoDuration::seconds(560);
    assert_eq!(
        coordinator.evaluate_watchdogs(tick).await.unwrap(),
        0,
        "a wind-down is not a terminal verdict"
    );
    assert_eq!(
        coordinator.task_state(&task).unwrap(),
        "running",
        "the task keeps running after a wind-down"
    );
    assert_eq!(
        repository
            .watchdog_usage(&task, &attempt)
            .unwrap()
            .wind_down_sent_at,
        Some(tick)
    );
    let events = repository.event_records_after(0).unwrap();
    assert_eq!(wind_down_events(&events, &task).len(), 1);

    let handle = factory.handles.lock().unwrap()[0].clone();
    let mut mailbox = handle.subscribe_messages();
    let item = tokio::time::timeout(Duration::from_secs(1), mailbox.recv())
        .await
        .expect("the worker must receive its wind-down")
        .expect("the worker mailbox stays open");
    match item {
        yi_agent_core::subagent::worker::WorkerMailboxItem::WindDown {
            remaining_secs,
            message,
        } => {
            assert_eq!(remaining_secs, 40);
            assert!(
                message.contains("Wrap up") && message.contains("40s"),
                "the notice must say how long is left and what to do: {message}"
            );
            assert!(
                !message.contains("  "),
                "the notice must be single-spaced: {message:?}"
            );
        }
        other => panic!("expected a wind-down, got {other:?}"),
    }

    // A second tick must send nothing: no second notice, no second event.
    let second_tick = started + ChronoDuration::seconds(561);
    assert_eq!(
        coordinator.evaluate_watchdogs(second_tick).await.unwrap(),
        0
    );
    assert_eq!(
        repository
            .watchdog_usage(&task, &attempt)
            .unwrap()
            .wind_down_sent_at,
        Some(tick),
        "the timestamp must not move on a later tick"
    );
    let events = repository.event_records_after(0).unwrap();
    assert_eq!(wind_down_events(&events, &task).len(), 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), mailbox.recv())
            .await
            .is_err(),
        "a second tick must not deliver a second wind-down"
    );
    assert_eq!(
        coordinator.task_state(&task).unwrap(),
        "running",
        "repeated wind-down ticks never settle the task"
    );
}

#[tokio::test]
async fn hard_wall_timeout_wins_over_wind_down_at_the_wall_limit() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(MessageRecordingFactory::default());
    let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
    let session = coordinator.create_session().unwrap();
    let task = coordinator.root_task_id(&session).unwrap();
    coordinator.start_worker(&session, &task).await.unwrap();

    let attempt = active_attempt(&database, &task).await;
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .save_attempt_watchdog_snapshot(
            &task,
            &attempt,
            &wind_down_limits(),
            &WatchdogUsage::default(),
            None,
            Utc::now(),
            None,
        )
        .unwrap();
    let started = repository
        .attempt_watchdog_snapshot(&attempt)
        .unwrap()
        .unwrap()
        .observation
        .attempt_started_at;

    // At the limit the hard wall-clock verdict must win: no advisory notice.
    let tick = started + ChronoDuration::seconds(600);
    assert_eq!(
        coordinator.evaluate_watchdogs(tick).await.unwrap(),
        1,
        "the wall-clock limit still settles the attempt"
    );
    assert_eq!(coordinator.task_state(&task).unwrap(), "timed_out");
    let usage = repository.watchdog_usage(&task, &attempt).unwrap();
    assert_eq!(
        usage.wind_down_sent_at, None,
        "a terminated attempt must not also get a wind-down"
    );
    let events = repository.event_records_after(0).unwrap();
    assert!(
        wind_down_events(&events, &task).is_empty(),
        "no task_wind_down event may accompany the hard timeout"
    );
    let handle = factory.handles.lock().unwrap()[0].clone();
    let mut mailbox = handle.subscribe_messages();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), mailbox.recv())
            .await
            .is_err(),
        "a timed-out worker must not receive a wind-down"
    );
}

#[tokio::test]
async fn a_session_container_root_gets_no_wind_down() {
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
    });
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    // A plain application-root attach promotes the root to a session container.
    let attached = coordinator
        .attach_application_root("project:container:wind-down", &workspace, &[], None)
        .await
        .unwrap();
    let root: TaskId = attached.root_task_id;

    let attempt = active_attempt(&database, &root).await;
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .save_attempt_watchdog_snapshot(
            &root,
            &attempt,
            &wind_down_limits(),
            &WatchdogUsage::default(),
            None,
            Utc::now(),
            None,
        )
        .unwrap();
    let started = repository
        .attempt_watchdog_snapshot(&attempt)
        .unwrap()
        .unwrap()
        .observation
        .attempt_started_at;

    assert_eq!(
        coordinator
            .evaluate_watchdogs(started + ChronoDuration::seconds(560))
            .await
            .unwrap(),
        0
    );
    assert!(
        wind_down_events(&repository.event_records_after(0).unwrap(), &root).is_empty(),
        "a session container is not governed by worker wind-downs"
    );
    assert_eq!(
        repository
            .watchdog_usage(&root, &attempt)
            .unwrap()
            .wind_down_sent_at,
        None
    );
    assert_eq!(coordinator.task_state(&root).unwrap(), "queued");
}
