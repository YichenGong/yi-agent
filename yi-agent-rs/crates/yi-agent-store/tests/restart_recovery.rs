//! What a daemon restart does to the subagents it interrupted.
//!
//! The startup sweep parks every interrupted execution in `recovery_required`,
//! which is terminal and resumable but never scheduled again. That is the correct
//! durable record -- the work really was interrupted -- but on its own it strands
//! the parent: `wait_agent` blocks on a child nothing will ever run, and no error
//! ever arrives to explain why. These tests pin both halves of the fix: resume the
//! work when the factory can run it, and otherwise fail it with a reason the parent
//! can act on. Either way the child must leave `recovery_required`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use tempfile::TempDir;
use yi_agent_core::RootSessionId;
use yi_agent_core::subagent::task::{AttemptId, ChildWriteMode, TaskId, WorkspaceLeaseId};
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, WorkerError, WorkerHandle, WorkerRecoveryAttestation,
    WorkerRecoveryContext, WorkerRecoveryPreflight, WorkerRecoveryPreflightResult, WorkerStart,
    WorkerWorkspace, WorkerWorkspaceService,
};
use yi_agent_store::repository::RuntimeRepository;
use yi_agent_store::runtime::RuntimeCoordinator;

fn never_stops(cancellation: tokio_util::sync::CancellationToken) -> WorkerHandle {
    // No witness: a worker nothing has observed stopping must never be reported
    // stopped. These tests never stop a worker, so this handle only has to exist.
    WorkerHandle::new(cancellation)
}

fn durable_context() -> WorkerRecoveryContext {
    WorkerRecoveryContext {
        workspace_lease_id: Some("workspace:test".into()),
        worktree_lease: Some("worktree:test".into()),
        checkpoint_json: r#"{"git_head":"test"}"#.into(),
        tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
    }
}

/// Counts the workers a recovery actually started.
///
/// `resume_task` starts a worker only when the factory is available, so this
/// counter is the evidence that "available factory" really means "work resumed"
/// rather than "a row was rewritten".
#[derive(Default)]
struct CountingFactory {
    starts: Arc<Mutex<usize>>,
}

impl AgentWorkerFactory for CountingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    /// A factory that can run work can also say what it would resume from.
    ///
    /// The runtime refuses to start a worker for a recovery-gated task until the
    /// factory attests the deterministic state it expects; that gate exists so a
    /// resume never runs on a checkpoint the durable rows disagree with. A factory
    /// that cannot attest cannot meaningfully resume, which is why the default
    /// answers `Conflict` -- not something this test should work around.
    fn preflight_recovery(
        &self,
        _request: WorkerRecoveryPreflight,
    ) -> WorkerRecoveryPreflightResult {
        WorkerRecoveryPreflightResult::Attested(WorkerRecoveryAttestation {
            checkpoint_json: r#"{"kind":"recovery_attestation","git_head":"test","git_status":""}"#
                .into(),
            tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
            evidence_json: r#"{"kind":"deterministic_recovery_preflight","result":"attested"}"#
                .into(),
        })
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let starts = Arc::clone(&self.starts);
        Box::pin(async move {
            *starts.lock().unwrap() += 1;
            Ok(never_stops(request.cancellation))
        })
    }
}

/// A factory that explicitly cannot run work in this process.
///
/// This is the production shape when no worker binary is wired up: refusing is
/// the honest answer, and the recovery sweep must treat it as "cannot resume"
/// rather than starting a worker nobody is behind.
struct UnavailableFactory;

impl AgentWorkerFactory for UnavailableFactory {
    fn is_available(&self) -> bool {
        false
    }

    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(
        &self,
        _request: WorkerStart,
    ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move {
            Err(WorkerError::Startup(
                "no worker binary in this process".into(),
            ))
        })
    }
}

/// Lays down the durable shape of "a session with a root that spawned a child".
///
/// The root is attached through the real attachment path so hydration can find
/// it; the child is attached to it exactly as a spawn would leave it. A
/// `running` child is what a crash mid-delegation produces, and the startup
/// sweep is what turns it into `recovery_required`.
fn seed_interrupted_session(
    database: &std::path::Path,
    child_state: &str,
) -> (RootSessionId, TaskId, TaskId) {
    seed_interrupted_child(database, child_state, ChildWriteMode::Coding)
}

/// The same shape, with the child's persisted write mode named explicitly.
///
/// The mode is the child's durable contract -- it survives a restart and decides
/// whether the child owns a worktree at all -- so a test that cares about it
/// cannot leave it to the spawn-time default.
fn seed_interrupted_child(
    database: &std::path::Path,
    child_state: &str,
    workspace_mode: ChildWriteMode,
) -> (RootSessionId, TaskId, TaskId) {
    let mut repository = RuntimeRepository::open(database).unwrap();
    let session = RootSessionId::new();
    let root = TaskId::new();
    let root_attempt = AttemptId::new();
    repository
        .create_task_with_attempt(&root, &session, &root_attempt, 1, "running")
        .unwrap();
    repository
        .record_application_root_attachment(
            "thread-key",
            &session,
            &root,
            "digest",
            "secret",
            "/tmp/workspace",
        )
        .unwrap();
    let child = TaskId::new();
    let child_attempt = AttemptId::new();
    repository
        .create_child_task_with_attempt_and_objective(
            &child,
            &session,
            &root,
            1,
            &child_attempt,
            1,
            child_state,
            "Complete the delegated task.",
            workspace_mode,
            None,
            None,
            None,
            None,
            &yi_agent_core::SubagentTimeoutPolicy::default(),
        )
        .unwrap();
    (session, root, child)
}

fn reopen_interrupted(database: &std::path::Path) {
    // The daemon's own startup sequence, minus the socket: park live work first,
    // then hand the rows to a fresh coordinator. Doing this by hand rather than
    // through `Daemon::start_*` keeps the test able to assert on the coordinator
    // the sweep runs against.
    RuntimeRepository::open(database)
        .unwrap()
        .recover_inflight_tasks()
        .unwrap();
}

#[tokio::test]
async fn a_recoverable_child_is_resumed_and_starts_a_new_attempt() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (_session, _root, child) = seed_interrupted_session(&database, "running");
    reopen_interrupted(&database);

    // The parking step is the premise of the test: if it did not happen, the
    // assertions below would pass for the wrong reason.
    let parked = RuntimeRepository::open(&database).unwrap();
    assert_eq!(parked.task_state(&child).unwrap(), "recovery_required");
    drop(parked);

    let factory = Arc::new(CountingFactory::default());
    let starts = Arc::clone(&factory.starts);
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    coordinator.auto_recover_interrupted_children().await;

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_ne!(
        repository.task_state(&child).unwrap(),
        "recovery_required",
        "a child the factory can run must not stay parked after startup"
    );
    assert_eq!(
        *starts.lock().unwrap(),
        1,
        "resuming is a real worker start, not just a row rewrite"
    );
}

#[tokio::test]
async fn an_unresumable_child_fails_with_a_restart_reason_instead_of_parking() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (_session, _root, child) = seed_interrupted_session(&database, "running");
    reopen_interrupted(&database);

    let parked = RuntimeRepository::open(&database).unwrap();
    assert_eq!(parked.task_state(&child).unwrap(), "recovery_required");
    drop(parked);

    let coordinator = RuntimeCoordinator::open(&database, Arc::new(UnavailableFactory)).unwrap();
    coordinator.auto_recover_interrupted_children().await;

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.task_state(&child).unwrap(),
        "failed",
        "a child that cannot be resumed must settle as a readable failure, not a hang"
    );
    let terminal = repository
        .attempt_terminal_json_for_task(&child)
        .unwrap()
        .expect("a failed child records its terminal evidence on the attempt");
    assert!(
        terminal.contains("interrupted by daemon restart"),
        "the failure must name the restart so the parent knows what to do next, got: {terminal}"
    );
}

#[tokio::test]
async fn a_settled_child_is_left_alone_by_the_sweep() {
    // The sweep must be safe to run on a database with nothing interrupted: it is
    // called unconditionally at boot, so a version that resumed or failed already
    // terminal work would corrupt every ordinary restart.
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let session = RootSessionId::new();
    let root = TaskId::new();
    let root_attempt = AttemptId::new();
    repository
        .create_task_with_attempt(&root, &session, &root_attempt, 1, "running")
        .unwrap();
    repository
        .record_application_root_attachment(
            "thread-key",
            &session,
            &root,
            "digest",
            "secret",
            "/tmp/workspace",
        )
        .unwrap();
    let child = TaskId::new();
    let child_attempt = AttemptId::new();
    repository
        .create_child_task_with_attempt(&child, &session, &root, 1, &child_attempt, 1, "completed")
        .unwrap();
    drop(repository);

    let coordinator = RuntimeCoordinator::open(&database, Arc::new(UnavailableFactory)).unwrap();
    coordinator.auto_recover_interrupted_children().await;

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&child).unwrap(), "completed");
}

struct ZeroCapacityFactory;

impl AgentWorkerFactory for ZeroCapacityFactory {
    fn max_resident_subagents(&self) -> u16 {
        0
    }

    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn preflight_recovery(
        &self,
        _request: WorkerRecoveryPreflight,
    ) -> WorkerRecoveryPreflightResult {
        WorkerRecoveryPreflightResult::Attested(WorkerRecoveryAttestation {
            checkpoint_json: r#"{"kind":"recovery_attestation","git_head":"test","git_status":""}"#
                .into(),
            tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
            evidence_json: r#"{"kind":"deterministic_recovery_preflight","result":"attested"}"#
                .into(),
        })
    }

    fn start(
        &self,
        _request: WorkerStart,
    ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move {
            Err(WorkerError::Startup(
                "should not start when resident capacity is zero".into(),
            ))
        })
    }
}

#[tokio::test]
async fn a_child_whose_resume_hits_capacity_is_failed_instead_of_stranded_in_recovery_gated() {
    // `resume_task` activates a successor attempt (`recovery_gated` in DB, `Queued`
    // in memory) before `start_worker` checks resident capacity. When admission fails,
    // the fallback must fail that active attempt rather than calling `retry_task` on
    // a non-terminal task and silently leaving the child stuck.
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (_session, _root, child) = seed_interrupted_session(&database, "running");
    reopen_interrupted(&database);

    let coordinator = RuntimeCoordinator::open(&database, Arc::new(ZeroCapacityFactory)).unwrap();
    coordinator.auto_recover_interrupted_children().await;

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.task_state(&child).unwrap(),
        "failed",
        "a child whose resume cannot be admitted must settle as failed, not stick in recovery_gated"
    );
    let terminal = repository
        .attempt_terminal_json_for_task(&child)
        .unwrap()
        .expect("the failed attempt must carry restart evidence");
    assert!(
        terminal.contains("interrupted by daemon restart"),
        "unexpected terminal evidence: {terminal}"
    );
}

struct FixedWorkspaceProvider {
    root: PathBuf,
}

impl WorkerWorkspaceService for FixedWorkspaceProvider {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.root.clone(),
            path: self.root.clone(),
            branch: "main".into(),
            parent_branch: "main".into(),
            base_commit: "test".into(),
        })
    }

    fn workspace_in(
        &self,
        _task_id: &TaskId,
        workdir: &Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.root.clone(),
            path: workdir.to_path_buf(),
            branch: "main".into(),
            parent_branch: "main".into(),
            base_commit: "test".into(),
        })
    }

    fn read_only_workspace(
        &self,
        parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        let path = parent
            .map(|workspace| workspace.path.clone())
            .unwrap_or_else(|| self.root.clone());
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.root.clone(),
            path,
            branch: "main".into(),
            parent_branch: "main".into(),
            base_commit: "test".into(),
        })
    }
}

#[derive(Default)]
struct WorkspaceCapturingFactory {
    captured: Arc<Mutex<Vec<Option<PathBuf>>>>,
}

impl AgentWorkerFactory for WorkspaceCapturingFactory {
    fn workspace_service_for_project(
        &self,
        workspace: &Path,
    ) -> Option<Arc<dyn WorkerWorkspaceService>> {
        Some(Arc::new(FixedWorkspaceProvider {
            root: workspace.to_path_buf(),
        }))
    }

    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn preflight_recovery(
        &self,
        _request: WorkerRecoveryPreflight,
    ) -> WorkerRecoveryPreflightResult {
        WorkerRecoveryPreflightResult::Attested(WorkerRecoveryAttestation {
            checkpoint_json: r#"{"kind":"recovery_attestation","git_head":"test","git_status":""}"#
                .into(),
            tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
            evidence_json: r#"{"kind":"deterministic_recovery_preflight","result":"attested"}"#
                .into(),
        })
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let captured = Arc::clone(&self.captured);
        Box::pin(async move {
            captured
                .lock()
                .unwrap()
                .push(request.workspace.map(|workspace| workspace.path));
            Ok(never_stops(request.cancellation))
        })
    }
}

#[tokio::test]
async fn a_resumed_child_receives_its_project_workspace_from_the_attachment() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (_session, _root, child) = seed_interrupted_session(&database, "running");
    reopen_interrupted(&database);

    let factory = Arc::new(WorkspaceCapturingFactory::default());
    let captured = Arc::clone(&factory.captured);
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    coordinator.auto_recover_interrupted_children().await;

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&child).unwrap(), "running");
    assert_eq!(
        *captured.lock().unwrap(),
        vec![Some(PathBuf::from("/tmp/workspace"))],
        "boot-time hydration must wire the attachment's project workspace service"
    );
}

/// A live child of a session container is an execution: it is parked on restart
/// even though its root is not.
///
/// The container itself is never swept (a conversation has no worker to recover),
/// so the recovered child has no recovered root. That shape is expected after a
/// restart, not corruption: the sweep must still park the child, and the
/// coordinator's hydration must tolerate the missing root instead of refusing the
/// whole daemon. The role -- not a foreground classification -- is what decides it.
#[tokio::test]
async fn a_live_child_of_a_session_container_is_parked_and_does_not_block_hydration() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let container = TaskId::new();
    let child = TaskId::new();
    {
        let mut repository = RuntimeRepository::open(&database).unwrap();
        let container_attempt = AttemptId::new();
        repository
            .create_task_with_attempt(&container, &session, &container_attempt, 1, "running")
            .unwrap();
        // The attachment is what promotes the root to `session_container` durably.
        repository
            .record_application_root_attachment(
                "thread-key",
                &session,
                &container,
                "digest",
                "secret",
                "/tmp/workspace",
            )
            .unwrap();
        let child_attempt = AttemptId::new();
        repository
            .create_child_task_with_attempt(
                &child,
                &session,
                &container,
                1,
                &child_attempt,
                1,
                "running",
            )
            .unwrap();
    }

    reopen_interrupted(&database);

    let parked = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        parked.task_state(&container).unwrap(),
        "running",
        "a session container is a conversation, not an attempt: it is never parked"
    );
    assert_eq!(
        parked.task_state(&child).unwrap(),
        "recovery_required",
        "a live child of a container is still an execution and is parked"
    );
    drop(parked);

    // Hydration must tolerate the recovered child whose root did not come back.
    // A factory that cannot run the child leaves it parked; the point here is that
    // `open` succeeds rather than refusing the daemon as a corrupt database.
    let factory = Arc::new(CountingFactory::default());
    RuntimeCoordinator::open(&database, factory).unwrap();
}

/// Records the write mode the runtime probes the factory with.
///
/// `recovery_context_for` is where a factory learns what the resumed task
/// actually is: a `Coding` child needs a worktree lease while a `ReadOnly` one
/// runs in place, and the request's mode is the only thing that tells them
/// apart. A runtime that drops the mode makes every resumed coding child look
/// read-only, which is invisible until the checkpoint it writes is judged.
#[derive(Default)]
struct ModeRecordingFactory {
    modes: Arc<Mutex<Vec<&'static str>>>,
}

impl AgentWorkerFactory for ModeRecordingFactory {
    fn workspace_service_for_project(
        &self,
        workspace: &Path,
    ) -> Option<Arc<dyn WorkerWorkspaceService>> {
        Some(Arc::new(FixedWorkspaceProvider {
            root: workspace.to_path_buf(),
        }))
    }

    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn recovery_context_for(&self, request: &WorkerStart) -> WorkerRecoveryContext {
        self.modes
            .lock()
            .unwrap()
            .push(request.workspace_mode.as_str());
        self.recovery_context()
    }

    fn preflight_recovery(
        &self,
        _request: WorkerRecoveryPreflight,
    ) -> WorkerRecoveryPreflightResult {
        WorkerRecoveryPreflightResult::Attested(WorkerRecoveryAttestation {
            checkpoint_json: r#"{"kind":"recovery_attestation","git_head":"test","git_status":""}"#
                .into(),
            tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
            evidence_json: r#"{"kind":"deterministic_recovery_preflight","result":"attested"}"#
                .into(),
        })
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move { Ok(never_stops(request.cancellation)) })
    }
}

#[tokio::test]
async fn restart_recovery_propagates_the_persisted_workspace_mode_to_the_factory() {
    // Both modes, because the bug is one-sided: the probe's default is
    // `ReadOnly`, so only the coding child can observe the mode being dropped.
    for (mode, expected) in [
        (ChildWriteMode::Coding, "coding"),
        (ChildWriteMode::ReadOnly, "read_only"),
    ] {
        let directory = TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let (_session, _root, child) = seed_interrupted_child(&database, "running", mode);
        reopen_interrupted(&database);

        let factory = Arc::new(ModeRecordingFactory::default());
        let modes = Arc::clone(&factory.modes);
        let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
        coordinator.auto_recover_interrupted_children().await;

        assert_eq!(
            *modes.lock().unwrap(),
            vec![expected],
            "a resumed {mode:?} child must be probed with its persisted mode"
        );
        assert_eq!(
            RuntimeRepository::open(&database)
                .unwrap()
                .task_state(&child)
                .unwrap(),
            "running",
            "the mode-carrying probe must still let the child resume"
        );
    }
}

/// A factory whose recovery preflight refuses to attest -- what a real one does
/// when the repository moved under a coding child while the daemon was down.
struct ConflictFactory {
    starts: Arc<Mutex<usize>>,
}

impl AgentWorkerFactory for ConflictFactory {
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

    fn start(
        &self,
        _request: WorkerStart,
    ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let starts = Arc::clone(&self.starts);
        Box::pin(async move {
            *starts.lock().unwrap() += 1;
            Err(WorkerError::Startup(
                "a conflicted recovery must not start a worker".into(),
            ))
        })
    }
}

#[tokio::test]
async fn a_resumed_child_whose_preflight_conflicts_settles_blocked_with_recovery_conflict() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (_session, _root, child) =
        seed_interrupted_child(&database, "running", ChildWriteMode::Coding);
    reopen_interrupted(&database);

    let factory = Arc::new(ConflictFactory {
        starts: Arc::new(Mutex::new(0)),
    });
    let starts = Arc::clone(&factory.starts);
    let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
    coordinator.auto_recover_interrupted_children().await;

    assert_eq!(
        *starts.lock().unwrap(),
        0,
        "a conflicted recovery must not start a worker"
    );
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.task_state(&child).unwrap(),
        "blocked",
        "a child whose resume conflicts must settle blocked, not stay parked"
    );
    let terminal = repository
        .attempt_terminal_json_for_task(&child)
        .unwrap()
        .expect("a blocked child records why on its attempt");
    let terminal: serde_json::Value = serde_json::from_str(&terminal).unwrap();
    assert_eq!(terminal["reason"], "recovery_conflict");
    assert!(
        terminal["evidence"].as_str().unwrap().contains("Git HEAD"),
        "the conflict must keep the reason the factory gave, got: {terminal}"
    );
}
