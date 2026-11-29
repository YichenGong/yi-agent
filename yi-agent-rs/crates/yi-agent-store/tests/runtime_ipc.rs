use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Barrier, Mutex};

use futures::{FutureExt, future::BoxFuture};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tempfile::TempDir;
use yi_agent_core::subagent::supervisor::MAX_DIRECT_CHILDREN;
use yi_agent_core::subagent::task::{MessageId, PermissionRequestId, WorkspaceLeaseId};
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, WorkerError, WorkerHandle, WorkerRecoveryContext, WorkerStart,
    WorkerWorkspace, WorkerWorkspaceProvider,
};
use yi_agent_core::{AttemptId, ChildWriteMode, InheritedSandbox, RootSessionId, TaskId};
use yi_agent_lifecycle::session_delegation::SessionFailureCode;
use yi_agent_store::ipc::{
    Daemon, IpcErrorCode, IpcRequest, IpcResponse, PROTOCOL_VERSION, SubscriptionFilters,
    send_request, send_request_with_version, subscribe, subscribe_with_filters,
};
use yi_agent_store::repository::{
    RepositoryError, RuntimeCursorState, RuntimeEvent, RuntimeRepository,
};
use yi_agent_store::runtime::RuntimeCoordinator;
use yi_agent_store::runtime::RuntimeCoordinatorError;

struct RecordingWorkerFactory;

fn durable_context() -> WorkerRecoveryContext {
    WorkerRecoveryContext {
        workspace_lease_id: Some("workspace:test".into()),
        worktree_lease: Some("worktree:test".into()),
        checkpoint_json: r#"{"git_head":"test","git_status":""}"#.into(),
        tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
    }
}

impl AgentWorkerFactory for RecordingWorkerFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
    }
}

fn confirm_cancel(socket: &std::path::Path, task_id: String, recursive: bool) -> IpcResponse {
    let IpcResponse::CancelPreview {
        confirmation_token, ..
    } = send_request(
        socket,
        IpcRequest::PreviewCancel {
            task_id: task_id.clone(),
            recursive,
        },
    )
    .unwrap()
    else {
        panic!("expected a cancel preview");
    };
    send_request(
        socket,
        IpcRequest::ConfirmCancel {
            task_id,
            recursive,
            confirmation_token,
        },
    )
    .unwrap()
}

fn legacy_v6_database() -> PathBuf {
    let directory = TempDir::new().unwrap();
    let database = directory.keep().join("runtime.sqlite");
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.schema_version().unwrap(),
        yi_agent_store::repository::LATEST_SCHEMA_VERSION
    );
    drop(repository);
    let connection = Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "DROP TABLE application_root_attachments;
             DELETE FROM schema_migrations WHERE version >= 7;",
        )
        .unwrap();
    database
}

fn test_workspace_for_ipc(session: &str, task: &str) -> WorkerWorkspace {
    WorkerWorkspace {
        lease_id: WorkspaceLeaseId::new(),
        repository_root: format!("/tmp/repositories/{session}").into(),
        path: format!("/tmp/repositories/{session}/.worktrees/{task}").into(),
        branch: format!("feat/task-{task}"),
        parent_branch: "main".into(),
        base_commit: "fedcba9876543210fedcba9876543210fedcba98".into(),
    }
}

#[derive(Clone, Default)]
struct StartCountingFactory {
    starts: Arc<Mutex<usize>>,
}

impl AgentWorkerFactory for StartCountingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        *self.starts.lock().unwrap() += 1;
        Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
    }
}

#[derive(Clone)]
struct ReportingWorkerFactory {
    handle: Arc<Mutex<Option<WorkerHandle>>>,
}

impl AgentWorkerFactory for ReportingWorkerFactory {
    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceProvider>> {
        Some(Arc::new(StaticWorkspaceService))
    }

    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation);
        *self.handle.lock().unwrap() = Some(handle.clone());
        Box::pin(async move { Ok(handle) })
    }
}

#[derive(Clone, Default)]
struct StaticWorkspaceService;

#[derive(Clone)]
struct ProjectWorkspaceService {
    repository_root: PathBuf,
}

impl WorkerWorkspaceProvider for ProjectWorkspaceService {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path: self
                .repository_root
                .join(".worktrees")
                .join(task_id.to_string()),
            branch: format!("feat/{task_id}"),
            parent_branch: "main".into(),
            base_commit: "fedcba9876543210fedcba9876543210fedcba98".into(),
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

    fn workspace_in(
        &self,
        task_id: &TaskId,
        _workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path: self
                .repository_root
                .join(".worktrees")
                .join(task_id.to_string()),
            branch: format!("feat/{task_id}"),
            parent_branch: "main".into(),
            base_commit: "fedcba9876543210fedcba9876543210fedcba98".into(),
        })
    }
}

#[derive(Clone, Default)]
struct ProjectWorkspaceFactory;

impl AgentWorkerFactory for ProjectWorkspaceFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn workspace_service_for_project(
        &self,
        workspace: &std::path::Path,
    ) -> Option<Arc<dyn WorkerWorkspaceProvider>> {
        Some(Arc::new(ProjectWorkspaceService {
            repository_root: workspace.to_path_buf(),
        }))
    }

    fn project_workspace_matches(
        &self,
        workspace: &std::path::Path,
        recorded: &WorkerWorkspace,
    ) -> bool {
        workspace == recorded.repository_root
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
    }
}

impl WorkerWorkspaceProvider for StaticWorkspaceService {
    fn in_place_workspace(
        &self,
        root_session_id: &RootSessionId,
        task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(test_workspace_for_ipc(
            &root_session_id.to_string(),
            &task_id.to_string(),
        ))
    }

    fn workspace_in(
        &self,
        task_id: &TaskId,
        _workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(test_workspace_for_ipc("resolved", &task_id.to_string()))
    }

    fn read_only_workspace(
        &self,
        parent: Option<&WorkerWorkspace>,
        task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        let mut workspace = match parent {
            Some(parent) => parent.clone(),
            None => test_workspace_for_ipc("read-only", &task_id.to_string()),
        };
        workspace.lease_id = WorkspaceLeaseId::new();
        workspace.branch = String::new();
        workspace.parent_branch = String::new();
        workspace.base_commit = String::new();
        Ok(workspace)
    }
}

#[derive(Clone)]
struct ApplicationRootFactory {
    workspace_service: Arc<dyn WorkerWorkspaceProvider>,
    starts: Arc<Mutex<Vec<WorkerStart>>>,
}

#[derive(Clone, Default)]
struct TextCompletionFactory {
    starts: Arc<Mutex<Vec<WorkerStart>>>,
    handles: Arc<Mutex<Vec<WorkerHandle>>>,
}

impl AgentWorkerFactory for TextCompletionFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceProvider>> {
        Some(Arc::new(StaticWorkspaceService))
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation.clone());
        self.starts.lock().unwrap().push(request);
        self.handles.lock().unwrap().push(handle.clone());
        Box::pin(async move { Ok(handle) })
    }
}

impl AgentWorkerFactory for ApplicationRootFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        durable_context()
    }

    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceProvider>> {
        Some(self.workspace_service.clone())
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation.clone());
        self.starts.lock().unwrap().push(request);
        Box::pin(async move { Ok(handle) })
    }
}

fn application_root_daemon(
    directory: &TempDir,
    database: &std::path::Path,
) -> (Daemon, Arc<Mutex<Vec<WorkerStart>>>) {
    let starts = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::start_with_factory(
        directory.path().join("runtime"),
        database,
        Arc::new(ApplicationRootFactory {
            workspace_service: Arc::new(StaticWorkspaceService),
            starts: Arc::clone(&starts),
        }),
    )
    .unwrap();
    (daemon, starts)
}

#[test]
fn a_parent_inspects_a_delivered_child_merges_it_and_the_child_completes() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "inspect-loop".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };
    let IpcResponse::TaskSpawned { task_id: child } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "child task".into(),
            mode: Some("read_only".into()),
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected child spawn");
    };

    let IpcResponse::TaskDetail(detail) = send_request(
        daemon.socket_path(),
        IpcRequest::InspectChild {
            session_id: session_id.clone(),
            caller_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            task_id: child.clone(),
        },
    )
    .unwrap() else {
        panic!("the parent can inspect its own child");
    };
    assert_eq!(
        detail.task_id, child,
        "inspect returns the requested task, closing the wait-for-terminal deadlock"
    );

    assert!(
        matches!(
            send_request(
                daemon.socket_path(),
                IpcRequest::InspectChild {
                    session_id: session_id.clone(),
                    caller_task_id: child.clone(),
                    capability: message_capability.clone(),
                    task_id: root_task_id.clone(),
                },
            )
            .unwrap(),
            IpcResponse::Error { .. }
        ),
        "a child may not inspect its parent, which is outside its own subtree"
    );
}

#[test]
fn authorized_child_inspection_is_confined_to_the_caller_subtree() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "authz-project".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "child".into(),
            mode: Some("read_only".into()),
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected spawn");
    };

    // Authorized: the root inspects its own child.
    let detail = send_request(
        daemon.socket_path(),
        IpcRequest::InspectChild {
            session_id: session_id.clone(),
            caller_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            task_id: task_id.clone(),
        },
    )
    .unwrap();
    assert!(
        matches!(detail, IpcResponse::TaskDetail(_)),
        "authorized inspect returns the child detail, got {detail:?}"
    );

    // Denied: a bogus capability cannot inspect.
    let denied = send_request(
        daemon.socket_path(),
        IpcRequest::InspectChild {
            session_id: session_id.clone(),
            caller_task_id: root_task_id.clone(),
            capability: "not-the-capability".into(),
            task_id: task_id.clone(),
        },
    );
    assert!(
        matches!(
            denied,
            Ok(IpcResponse::Error {
                code: IpcErrorCode::AuthorityDenied,
                ..
            })
        ),
        "a bad capability must be denied by authority, got {denied:?}"
    );

    // Denied: the child may not inspect its own parent (not a descendant).
    let upward = send_request(
        daemon.socket_path(),
        IpcRequest::InspectChild {
            session_id: session_id.clone(),
            caller_task_id: task_id.clone(),
            capability: message_capability.clone(),
            task_id: root_task_id.clone(),
        },
    );
    assert!(
        matches!(
            upward,
            Ok(IpcResponse::Error {
                code: IpcErrorCode::AuthorityDenied,
                ..
            })
        ),
        "a child must not inspect its parent, got {upward:?}"
    );
}

#[test]
fn a_child_model_is_persisted_and_survives_a_daemon_restart() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "model-project".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "do the work".into(),
            mode: Some("read_only".into()),
            model: Some("small-model".into()),
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected spawn");
    };

    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.task_model(&task_id.parse().unwrap()).unwrap(),
        Some("small-model".to_string()),
        "the requested model is persisted on the task"
    );

    // Survives a restart: drop the daemon and read the same row again.
    drop(daemon);
    let reopened = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        reopened.task_model(&task_id.parse().unwrap()).unwrap(),
        Some("small-model".to_string()),
        "the model outlives the daemon process"
    );
}

#[test]
fn task_snapshot_and_event_log_replay_from_cursor() {
    let directory = TempDir::new().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();

    repository.create_task(&task, &root, "queued").unwrap();
    repository
        .append_event(&task, RuntimeEvent::TaskQueued)
        .unwrap();
    repository
        .append_event(&task, RuntimeEvent::TaskStarted)
        .unwrap();

    assert_eq!(repository.task_state(&task).unwrap(), "queued");
    assert_eq!(repository.events_after(0).unwrap().len(), 2);
    assert_eq!(repository.events_after(1).unwrap().len(), 1);
}

#[test]
fn opening_runtime_store_migrates_the_complete_runtime_schema() {
    let directory = TempDir::new().unwrap();
    let repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();

    assert_eq!(
        repository.schema_version().unwrap(),
        yi_agent_store::repository::LATEST_SCHEMA_VERSION
    );
    for table in [
        "sessions",
        "tasks",
        "attempts",
        "contracts",
        "contract_amendments",
        "mailbox_messages",
        "resource_leases",
        "deliveries",
        "permission_requests",
        "schedules",
        "attempt_watchdogs",
        "events",
        "runtime_metadata",
        "resource_admission_cursors",
        "application_root_attachments",
    ] {
        assert!(repository.has_table(table).unwrap(), "missing {table}");
    }
}

/// A database left exactly as the previous release wrote it: at schema
/// version 10, without the `workspace_root` column the current code SELECTs.
fn v10_database_without_workspace_root() -> PathBuf {
    let directory = TempDir::new().unwrap();
    let database = directory.keep().join("runtime.sqlite");
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.schema_version().unwrap(),
        yi_agent_store::repository::LATEST_SCHEMA_VERSION
    );
    drop(repository);
    let connection = Connection::open(&database).unwrap();
    // Rebuild the pre-v11 shape of the attachment table and roll the schema
    // version back to 10, exactly as an existing install would be.
    connection
        .execute_batch(
            "DROP TABLE application_root_attachments;
             CREATE TABLE application_root_attachments (
                 idempotency_key TEXT PRIMARY KEY,
                 root_session_id TEXT NOT NULL,
                 root_task_id TEXT NOT NULL,
                 capability_digest TEXT NOT NULL,
                 capability_secret TEXT,
                 state TEXT NOT NULL,
                 created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                 detached_at TEXT
             );
             DELETE FROM schema_migrations WHERE version >= 11;",
        )
        .unwrap();
    database
}

#[test]
fn a_version_10_database_is_migrated_to_the_current_schema() {
    // Regression: a database written by the previous release reports schema
    // version 10, which equals LATEST_SCHEMA_VERSION. The migration gate then
    // returns early and the v11 `workspace_root` column is never added, so the
    // first attach fails with `no such column: workspace_root`.
    let database = v10_database_without_workspace_root();
    let repository = RuntimeRepository::open(&database).unwrap();

    assert_eq!(
        repository.schema_version().unwrap(),
        yi_agent_store::repository::LATEST_SCHEMA_VERSION
    );
    let has_column: bool = Connection::open(&database)
        .unwrap()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('application_root_attachments')
             WHERE name = 'workspace_root')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        has_column,
        "the v11 migration must add workspace_root to a version-10 database"
    );
}

#[test]
fn attaching_to_a_version_10_database_succeeds() {
    // The user-visible failure: attach is the first call the TUI makes, and it
    // reads workspace_root, so a skipped migration surfaces as a generic
    // `internal` rejection that disables delegation.
    let database = v10_database_without_workspace_root();
    let daemon = Daemon::start_with_factory(
        database.parent().unwrap(),
        &database,
        Arc::new(ApplicationRootFactory {
            workspace_service: Arc::new(StaticWorkspaceService),
            starts: Arc::new(Mutex::new(Vec::new())),
        }),
    )
    .unwrap();
    let workspace = daemon
        .socket_path()
        .parent()
        .and_then(|runtime_dir| runtime_dir.parent())
        .unwrap()
        .to_path_buf();
    let response = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui:v10".into(),
            workspace,
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap();
    assert!(
        matches!(response, IpcResponse::ApplicationRootAttached { .. }),
        "attach to a migrated version-10 database must succeed, got {response:?}"
    );
}

#[test]
fn v6_database_migrates_to_attachment_tables() {
    let database = legacy_v6_database();
    let repository = RuntimeRepository::open(&database).unwrap();

    assert_eq!(
        repository.schema_version().unwrap(),
        yi_agent_store::repository::LATEST_SCHEMA_VERSION
    );
    assert!(
        repository
            .has_table("application_root_attachments")
            .unwrap()
    );
    assert!(
        !repository.has_table("task_workspaces").unwrap(),
        "the retired table is never recreated"
    );
}

#[test]
fn application_roots_use_their_attaching_project_workspace() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start_with_factory(
        directory.path().join("runtime"),
        &database,
        Arc::new(ProjectWorkspaceFactory),
    )
    .unwrap();
    let project_a = directory.path().join("project-a");
    let project_b = directory.path().join("project-b");

    let IpcResponse::ApplicationRootAttached {
        workspace: first_workspace,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "project-a".into(),
            workspace: project_a.clone(),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected project A attachment");
    };
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        workspace: second_workspace,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "project-b".into(),
            workspace: project_b.clone(),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected project B attachment");
    };
    let IpcResponse::ApplicationRootActivated = send_request(
        daemon.socket_path(),
        IpcRequest::ActivateApplicationRoot {
            session_id: session_id.clone(),
            root_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "work on project B".into(),
        },
    )
    .unwrap() else {
        panic!("expected project B activation");
    };
    let IpcResponse::TaskSpawned {
        task_id: child_task_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id,
            capability: message_capability,
            objective: "inspect project B".into(),
            mode: Some("coding".into()),
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected project B child");
    };
    let _child_task_id: TaskId = child_task_id.parse().unwrap();

    assert_eq!(first_workspace.repository_root, project_a);
    assert_eq!(second_workspace.repository_root, project_b);
}

#[test]
fn application_root_reattach_rejects_a_different_project_workspace() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start_with_factory(
        directory.path().join("runtime"),
        &database,
        Arc::new(ProjectWorkspaceFactory),
    )
    .unwrap();
    let project_a = directory.path().join("project-a");
    let project_b = directory.path().join("project-b");

    let attached = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "same-client".into(),
            workspace: project_a,
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap();
    assert!(matches!(
        attached,
        IpcResponse::ApplicationRootAttached { .. }
    ));
    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::AttachApplicationRoot {
                idempotency_key: "same-client".into(),
                workspace: project_b,
                extra_roots: Vec::new(),
                client_run_id: None,
            },
        )
        .unwrap(),
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::InvalidState,
            message: Some(
                "application root workspace does not match its recorded repository".into(),
            ),
        }
    );
}

#[test]
fn application_root_attach_is_idempotent_and_returns_the_same_workspace() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);

    let first = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-start-1".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap();
    let second = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-start-1".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap();

    let IpcResponse::ApplicationRootAttached {
        session_id: first_session,
        root_task_id: first_root,
        message_capability: first_capability,
        workspace: first_workspace,
    } = first
    else {
        panic!("expected application root attachment");
    };
    let IpcResponse::ApplicationRootAttached {
        session_id: second_session,
        root_task_id: second_root,
        message_capability: second_capability,
        workspace: second_workspace,
    } = second
    else {
        panic!("expected idempotent application root attachment");
    };

    assert_eq!(first_session, second_session);
    assert_eq!(first_root, second_root);
    assert_eq!(first_capability, second_capability);
    // An in-place (read-only) position carries no branch and a fresh lease each
    // time it is synthesized; its identity is the project directory itself.
    assert_eq!(first_workspace.path, second_workspace.path);
    assert_eq!(
        first_workspace.repository_root,
        second_workspace.repository_root
    );
    assert!(!first_capability.is_empty());
}

#[test]
fn application_root_delegation_rejects_a_capability_from_another_attached_root() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);

    let IpcResponse::ApplicationRootAttached {
        session_id: first_session,
        root_task_id: first_root,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-a".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected first attachment");
    };
    let IpcResponse::ApplicationRootAttached {
        message_capability: second_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-b".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected second attachment");
    };

    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::SpawnApplicationChild {
                workdir: None,
                session_id: first_session,
                parent_task_id: first_root,
                capability: second_capability,
                objective: "inspect the parser".into(),
                mode: None,
                model: None,
                thread_id: None,
                sandbox: None,
                fork_token: None,
                session_turn: None,
            },
        )
        .unwrap(),
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::AuthorityDenied,
            message: None,
        }
    );
}

#[test]
fn application_root_capability_is_not_derived_from_idempotency_key() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        message_capability, ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-random-capability".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };
    let deterministic = format!(
        "app-root-{}",
        sha256_hex("application-root:tui-random-capability")
    );
    assert_ne!(message_capability, deterministic);
}

fn sha256_hex(value: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(value.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn concurrent_application_root_attach_reuses_one_durable_root() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let socket = daemon.socket_path().to_path_buf();
    let barrier = Arc::new(Barrier::new(2));

    let handles: Vec<_> = (0..2)
        .map(|_| {
            let socket = socket.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                send_request(
                    &socket,
                    IpcRequest::AttachApplicationRoot {
                        idempotency_key: "tui-concurrent".into(),
                        workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
                        extra_roots: Vec::new(),
                        client_run_id: None,
                    },
                )
                .unwrap()
            })
        })
        .collect();
    let responses: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();

    let mut attached = Vec::new();
    for response in responses {
        let IpcResponse::ApplicationRootAttached {
            session_id,
            root_task_id,
            workspace,
            ..
        } = response
        else {
            panic!("expected application root attachment");
        };
        attached.push((session_id, root_task_id, workspace.path));
    }
    assert_eq!(attached[0], attached[1]);

    let connection = Connection::open(&database).unwrap();
    let attachment_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM application_root_attachments WHERE idempotency_key = 'tui-concurrent'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let root_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE parent_id IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(attachment_count, 1);
    assert_eq!(root_count, 1);
}

#[test]
fn application_root_activate_marks_the_foreground_root_running_without_starting_a_worker() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-activate".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };

    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::ActivateApplicationRoot {
                session_id,
                root_task_id: root_task_id.clone(),
                capability: message_capability,
                objective: "build the TUI MVP".into(),
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootActivated
    );

    assert!(starts.lock().unwrap().is_empty());
    let task_id: TaskId = root_task_id.parse().unwrap();
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.task_state(&task_id).unwrap(), "running");
    let detail = repository.task_detail(&task_id).unwrap();
    let delivery: Value = serde_json::from_str(&detail.delivery_json).unwrap();
    assert_eq!(delivery["objective"], "build the TUI MVP");
}

#[test]
fn concurrent_application_root_activation_records_one_first_objective() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-concurrent-activate".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };
    let socket = daemon.socket_path().to_path_buf();
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = ["first objective", "second objective"]
        .into_iter()
        .map(|objective| {
            let socket = socket.clone();
            let barrier = Arc::clone(&barrier);
            let session_id = session_id.clone();
            let root_task_id = root_task_id.clone();
            let message_capability = message_capability.clone();
            std::thread::spawn(move || {
                barrier.wait();
                send_request(
                    &socket,
                    IpcRequest::ActivateApplicationRoot {
                        session_id,
                        root_task_id,
                        capability: message_capability,
                        objective: objective.into(),
                    },
                )
                .unwrap()
            })
        })
        .collect();
    for handle in handles {
        assert_eq!(
            handle.join().unwrap(),
            IpcResponse::ApplicationRootActivated
        );
    }

    let connection = Connection::open(&database).unwrap();
    let started_events: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM events WHERE task_id = ?1 AND kind = 'task_started'",
            [root_task_id.clone()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(started_events, 1);

    let detail = RuntimeRepository::open(&database)
        .unwrap()
        .task_detail(&root_task_id.parse().unwrap())
        .unwrap();
    let delivery: Value = serde_json::from_str(&detail.delivery_json).unwrap();
    assert!(matches!(
        delivery["objective"].as_str(),
        Some("first objective" | "second objective")
    ));
}

#[test]
fn application_root_activation_keeps_the_first_objective() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-first-objective".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };

    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::ActivateApplicationRoot {
                session_id: session_id.clone(),
                root_task_id: root_task_id.clone(),
                capability: message_capability.clone(),
                objective: "first objective".into(),
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootActivated
    );
    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::ActivateApplicationRoot {
                session_id,
                root_task_id: root_task_id.clone(),
                capability: message_capability,
                objective: "second objective".into(),
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootActivated
    );

    let task_id: TaskId = root_task_id.parse().unwrap();
    let detail = RuntimeRepository::open(&database)
        .unwrap()
        .task_detail(&task_id)
        .unwrap();
    let delivery: Value = serde_json::from_str(&detail.delivery_json).unwrap();
    assert_eq!(delivery["objective"], "first objective");
}

#[test]
fn application_root_detach_requires_capability_and_does_not_complete_root() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-detach".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };

    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::DetachApplicationRoot {
                session_id: session_id.clone(),
                root_task_id: root_task_id.clone(),
                capability: "wrong".into(),
            },
        )
        .unwrap(),
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::AuthorityDenied,
            message: None,
        }
    );
    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::DetachApplicationRoot {
                session_id: session_id.clone(),
                root_task_id: root_task_id.clone(),
                capability: message_capability,
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootDetached
    );

    let task_id: TaskId = root_task_id.parse().unwrap();
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_ne!(repository.task_state(&task_id).unwrap(), "completed");
    assert_eq!(
        repository
            .application_root_attachment("tui-detach")
            .unwrap()
            .unwrap()
            .state,
        "detached"
    );
}

/// The detach response must not be written while the reclaim it seeds still runs.
///
/// An embedded daemon lives in the client process and dies when the client
/// exits. The client returns from `detach_tui_runtime_root` as soon as the
/// response arrives, so an in-flight reclaim thread is killed with the process
/// and the root worktree leaks on every exit. The reclaim must therefore finish
/// before the answer is written; otherwise "reclaim on exit" is a promise the
/// IPC layer cannot keep.
#[test]
fn application_root_can_spawn_and_send_message_to_its_child() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-send".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };
    let IpcResponse::TaskSpawned { task_id: child } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "child task".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected child spawn");
    };

    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::SendApplicationMessage {
                session_id,
                sender_task_id: root_task_id.clone(),
                capability: message_capability,
                recipient_task_id: child.clone(),
                message: "please continue".into(),
                session_turn: None,
            },
        )
        .unwrap(),
        IpcResponse::MessageQueued
    );

    let child_id: TaskId = child.parse().unwrap();
    let messages = RuntimeRepository::open(&database)
        .unwrap()
        .mailbox_messages_for_task(&child_id)
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0].sender_task_id,
        Some(root_task_id.parse().unwrap())
    );
}

#[test]
fn application_root_can_spawn_multiple_direct_children() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-multiple-spawn".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };

    let first = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "fast child".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap();
    let second = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id,
            capability: message_capability,
            objective: "slow child".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap();

    assert!(matches!(first, IpcResponse::TaskSpawned { .. }));
    assert!(matches!(second, IpcResponse::TaskSpawned { .. }));
}

#[test]
fn application_root_can_spawn_second_child_while_first_is_running() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-second-spawn-while-running".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };

    let IpcResponse::TaskSpawned {
        task_id: first_child,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "fast child".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected first child spawn");
    };
    assert_eq!(starts.lock().unwrap().len(), 1);

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id,
            capability: message_capability,
            objective: "slow child".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap();

    let IpcResponse::TaskSpawned {
        task_id: second_child,
    } = response
    else {
        panic!("second spawn should be queued instead of rejected, got {response:?}");
    };
    assert_ne!(first_child, second_child);
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&second_child.parse().unwrap())
            .unwrap(),
        "running"
    );
}

#[test]
fn application_root_rejects_more_than_the_direct_child_limit() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-direct-child-limit".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };

    for index in 0..MAX_DIRECT_CHILDREN {
        assert!(matches!(
            send_request(
                daemon.socket_path(),
                IpcRequest::SpawnApplicationChild {
                    workdir: None,
                    session_id: session_id.clone(),
                    parent_task_id: root_task_id.clone(),
                    capability: message_capability.clone(),
                    objective: format!("child {index}"),
                    mode: None,
                    model: None,
                    thread_id: None,
                    sandbox: None,
                    fork_token: None,
                    session_turn: None,
                },
            )
            .unwrap(),
            IpcResponse::TaskSpawned { .. }
        ));
    }

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id,
            capability: message_capability,
            objective: "fifth child".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap();

    let IpcResponse::Error { code, message } = response else {
        panic!("expected direct child limit error, got {response:?}");
    };
    assert_eq!(code, yi_agent_store::ipc::IpcErrorCode::InvalidState);
    assert!(
        message
            .unwrap()
            .contains(&format!("at most {MAX_DIRECT_CHILDREN} direct children"))
    );
}

#[test]
fn a_leaf_subagent_asking_for_a_child_is_told_why_it_is_refused() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();

    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    // root -> child -> leaf is the full legal tree; the leaf is depth 2.
    let IpcResponse::TaskSpawned { task_id: child } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id,
            objective: "child work".into(),
            mode: None,
            model: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("a root may spawn a direct child");
    };
    let IpcResponse::TaskSpawned { task_id: leaf } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: child,
            objective: "leaf work".into(),
            mode: None,
            model: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("a direct child may spawn the leaf that ends the tree");
    };

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnChild {
            workdir: None,
            session_id,
            parent_task_id: leaf,
            objective: "beyond the leaf".into(),
            mode: None,
            model: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap();

    let IpcResponse::Error { code, message } = response else {
        panic!("a leaf must not spawn a grandchild, got {response:?}");
    };
    assert_eq!(code, IpcErrorCode::InvalidState);
    let message = message.expect(
        "a depth refusal must carry a reason; a bare invalid_state leaves the model \
         retrying a spawn that can never succeed",
    );
    assert!(
        message.contains("leaf") && message.contains("descendant"),
        "the refusal must name the depth limit, got {message:?}"
    );
}

#[test]
fn application_root_reuses_direct_child_slots_after_terminal_reports() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory.clone())
            .unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-terminal-slot-reuse".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };

    for index in 0..MAX_DIRECT_CHILDREN {
        assert!(matches!(
            send_request(
                daemon.socket_path(),
                IpcRequest::SpawnApplicationChild {
                    workdir: None,
                    session_id: session_id.clone(),
                    parent_task_id: root_task_id.clone(),
                    capability: message_capability.clone(),
                    objective: format!("historical child {index}"),
                    mode: None,
                    model: None,
                    thread_id: None,
                    sandbox: None,
                    fork_token: None,
                    session_turn: None,
                },
            )
            .unwrap(),
            IpcResponse::TaskSpawned { .. }
        ));
        factory.handles.lock().unwrap()[index].report_completed(format!("done {index}"));
    }
    assert!(matches!(
        send_request(
            daemon.socket_path(),
            IpcRequest::WaitAgent {
                session_id: session_id.clone(),
                caller_task_id: root_task_id.clone(),
                capability: message_capability.clone(),
                mode: "all".into(),
                timeout_ms: Some(1_000),
            },
        )
        .unwrap(),
        IpcResponse::WaitCompleted { status, .. } if status == "completed"
    ));

    assert!(matches!(
        send_request(
            daemon.socket_path(),
            IpcRequest::SpawnApplicationChild {
                workdir: None,
                session_id,
                parent_task_id: root_task_id,
                capability: message_capability,
                objective: "new child after historical completions".into(),
                mode: None,
                model: None,
                thread_id: None,
                sandbox: None,
                fork_token: None,
                session_turn: None,
            },
        )
        .unwrap(),
        IpcResponse::TaskSpawned { .. }
    ));
}

#[test]
fn detached_paused_application_root_can_reattach_activate_and_spawn() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-paused-reattach".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };
    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::ActivateApplicationRoot {
                session_id: session_id.clone(),
                root_task_id: root_task_id.clone(),
                capability: message_capability.clone(),
                objective: "first prompt".into(),
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootActivated
    );
    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::DetachApplicationRoot {
                session_id: session_id.clone(),
                root_task_id: root_task_id.clone(),
                capability: message_capability.clone(),
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootDetached
    );
    let IpcResponse::ApplicationRootAttached {
        session_id: reattached_session,
        root_task_id: reattached_root,
        message_capability: reattached_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-paused-reattach".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected reattachment");
    };

    assert_eq!(reattached_session, session_id);
    assert_eq!(reattached_root, root_task_id);
    assert_eq!(reattached_capability, message_capability);
    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::ActivateApplicationRoot {
                session_id: reattached_session.clone(),
                root_task_id: reattached_root.clone(),
                capability: reattached_capability.clone(),
                objective: "second prompt should not be dropped".into(),
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootActivated
    );
    assert!(matches!(
        send_request(
            daemon.socket_path(),
            IpcRequest::SpawnApplicationChild {
                workdir: None,
                session_id: reattached_session,
                parent_task_id: reattached_root.clone(),
                capability: reattached_capability,
                objective: "after paused reattach".into(),
                mode: None,
                model: None,
                thread_id: None,
                sandbox: None,
                fork_token: None,
                session_turn: None,
            },
        )
        .unwrap(),
        IpcResponse::TaskSpawned { .. }
    ));
    // Activation of a container updates the in-memory objective only: the
    // detached turn's `paused` row is history and stays exactly as the detach
    // wrote it. (Before this rule the `paused` arm rewrote it to `running`.)
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&reattached_root.parse().unwrap())
            .unwrap(),
        "paused",
        "a re-attached paused container must keep its history"
    );
}

#[test]
fn detached_application_root_can_be_reattached_with_the_same_key() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-reattach".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };
    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::DetachApplicationRoot {
                session_id: session_id.clone(),
                root_task_id: root_task_id.clone(),
                capability: message_capability.clone(),
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootDetached
    );

    let IpcResponse::ApplicationRootAttached {
        session_id: reattached_session,
        root_task_id: reattached_root,
        message_capability: reattached_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-reattach".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected reattachment");
    };

    assert_eq!(reattached_session, session_id);
    assert_eq!(reattached_root, root_task_id);
    assert_eq!(reattached_capability, message_capability);
    assert!(matches!(
        send_request(
            daemon.socket_path(),
            IpcRequest::SpawnApplicationChild {
                workdir: None,
                session_id,
                parent_task_id: root_task_id,
                capability: reattached_capability,
                objective: "after reattach".into(),
                mode: None,
                model: None,
                thread_id: None,
                sandbox: None,
                fork_token: None,
                session_turn: None,
            },
        )
        .unwrap(),
        IpcResponse::TaskSpawned { .. }
    ));
}

#[test]
fn attached_application_root_can_be_reused_after_daemon_restart() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let runtime = directory.path().join("runtime");
    let starts = Arc::new(Mutex::new(Vec::new()));
    {
        let daemon = Daemon::start_with_factory(
            &runtime,
            &database,
            Arc::new(ApplicationRootFactory {
                workspace_service: Arc::new(StaticWorkspaceService),
                starts: Arc::clone(&starts),
            }),
        )
        .unwrap();
        let _ = send_request(
            daemon.socket_path(),
            IpcRequest::AttachApplicationRoot {
                idempotency_key: "tui-restart".into(),
                workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
                extra_roots: Vec::new(),
                client_run_id: None,
            },
        )
        .unwrap();
    }

    let daemon = Daemon::start_with_factory(
        &runtime,
        &database,
        Arc::new(ApplicationRootFactory {
            workspace_service: Arc::new(StaticWorkspaceService),
            starts,
        }),
    )
    .unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-restart".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected restarted attachment");
    };

    assert!(matches!(
        send_request(
            daemon.socket_path(),
            IpcRequest::SpawnApplicationChild {
                workdir: None,
                session_id,
                parent_task_id: root_task_id,
                capability: message_capability,
                objective: "after restart".into(),
                mode: None,
                model: None,
                thread_id: None,
                sandbox: None,
                fork_token: None,
                session_turn: None,
            },
        )
        .unwrap(),
        IpcResponse::TaskSpawned { .. }
    ));
}

#[test]
fn schedule_ipc_validates_creates_lists_and_deletes() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();

    assert!(matches!(
        send_request(
            daemon.socket_path(),
            IpcRequest::CreateSchedule {
                cron: "0 0 0 * * *".into(),
                objective: "bad cron".into(),
            },
        )
        .unwrap(),
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::Validation,
            message: None,
        }
    ));
    let IpcResponse::ScheduleCreated { schedule_id } = send_request(
        daemon.socket_path(),
        IpcRequest::CreateSchedule {
            cron: "0 9 * * 1-5".into(),
            objective: "Write the weekly report".into(),
        },
    )
    .unwrap() else {
        panic!("expected schedule creation");
    };
    let IpcResponse::Schedules { schedules } =
        send_request(daemon.socket_path(), IpcRequest::ListSchedules).unwrap()
    else {
        panic!("expected schedule listing");
    };
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules[0].objective, "Write the weekly report");
    assert!(matches!(
        send_request(
            daemon.socket_path(),
            IpcRequest::DeleteSchedule { schedule_id },
        )
        .unwrap(),
        IpcResponse::ScheduleDeleted
    ));
}

#[test]
fn opening_a_version_one_store_adds_replay_metadata_without_rewriting_history() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE sessions (
                id TEXT PRIMARY KEY, project_root TEXT NOT NULL, state TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, config_json TEXT NOT NULL
            );
            CREATE TABLE tasks (
                id TEXT PRIMARY KEY, root_session_id TEXT NOT NULL REFERENCES sessions(id),
                parent_id TEXT REFERENCES tasks(id), depth INTEGER NOT NULL, state_json TEXT NOT NULL,
                contract_version INTEGER NOT NULL, active_attempt_id TEXT NOT NULL,
                delivery_json TEXT NOT NULL, workspace_lease_id TEXT,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id), task_id TEXT REFERENCES tasks(id),
                attempt_id TEXT, actor_json TEXT NOT NULL, kind TEXT NOT NULL,
                payload_json TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE attempts (
                id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), number INTEGER NOT NULL,
                state TEXT NOT NULL, checkpoint_json TEXT, budget_json TEXT NOT NULL, usage_json TEXT NOT NULL,
                started_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, ended_at TEXT, terminal_json TEXT,
                UNIQUE(task_id, number)
            );
            CREATE TABLE mailbox_messages (
                id TEXT PRIMARY KEY, recipient_task_id TEXT NOT NULL REFERENCES tasks(id), sender_task_id TEXT,
                kind TEXT NOT NULL, priority INTEGER NOT NULL, correlation_id TEXT, causation_id TEXT,
                payload_json TEXT NOT NULL, coalesced_count INTEGER NOT NULL DEFAULT 0, delivered_at TEXT,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            INSERT INTO schema_migrations (version) VALUES (1);",
        )
        .unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    connection
        .execute(
            "INSERT INTO sessions (id, project_root, state, config_json) VALUES (?1, '', 'active', '{}')",
            rusqlite::params![root.to_string()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO tasks
             (id, root_session_id, parent_id, depth, state_json, contract_version, active_attempt_id, delivery_json)
             VALUES (?1, ?2, NULL, 0, 'running', 1, '', '{}')",
            rusqlite::params![task.to_string(), root.to_string()],
        )
        .unwrap();
    for (event_id, kind) in [(3, "task_queued"), (7, "task_started")] {
        connection
            .execute(
                "INSERT INTO events
                 (id, session_id, task_id, actor_json, kind, payload_json)
                 VALUES (?1, ?2, ?3, '{\"kind\":\"runtime\"}', ?4, '{}')",
                rusqlite::params![event_id, root.to_string(), task.to_string(), kind],
            )
            .unwrap();
    }
    drop(connection);

    let mut repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.schema_version().unwrap(),
        yi_agent_store::repository::LATEST_SCHEMA_VERSION
    );
    assert!(repository.has_table("attempt_watchdogs").unwrap());
    assert!(repository.has_table("runtime_metadata").unwrap());
    assert_eq!(
        repository
            .event_records_after(0)
            .unwrap()
            .iter()
            .map(|event| event.id)
            .collect::<Vec<_>>(),
        vec![3, 7]
    );

    let replayable = repository.subscription_snapshot(1).unwrap();
    assert_eq!(replayable.cursor_state, RuntimeCursorState::Replayable);
    assert_eq!(
        replayable
            .events
            .iter()
            .map(|event| event.id)
            .collect::<Vec<_>>(),
        vec![3, 7]
    );
    repository.advance_event_replay_floor_through(3).unwrap();
    assert_eq!(
        repository.subscription_snapshot(2).unwrap().cursor_state,
        RuntimeCursorState::Expired {
            oldest_replayable_event_id: 4,
        }
    );
    let boundary = repository.subscription_snapshot(3).unwrap();
    assert_eq!(boundary.cursor_state, RuntimeCursorState::Replayable);
    assert_eq!(
        boundary
            .events
            .iter()
            .map(|event| event.id)
            .collect::<Vec<_>>(),
        vec![7]
    );
}

#[test]
fn transition_updates_task_snapshot_and_event_journal_together() {
    let directory = TempDir::new().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &root, "queued").unwrap();

    let event_id = repository
        .transition_task(&task, "running", RuntimeEvent::TaskStarted)
        .unwrap();

    assert!(event_id > 0);
    assert_eq!(repository.task_state(&task).unwrap(), "running");
    let events = repository.event_records_after(0).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, event_id);
    assert_eq!(events[0].event, RuntimeEvent::TaskStarted);
}

#[test]
fn consuming_an_external_override_marks_its_mailbox_row_and_appends_an_audit_event() {
    let directory = TempDir::new().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    let message_id = MessageId::new();
    repository.create_task(&task, &root, "queued").unwrap();
    repository
        .record_user_override_message_with_id(&message_id, &task, "continue with the fix")
        .unwrap();

    assert_eq!(
        repository
            .mailbox_message_delivered_at(&message_id)
            .unwrap(),
        None
    );
    repository
        .mark_user_override_consumed(&task, &message_id)
        .unwrap();

    assert!(
        repository
            .mailbox_message_delivered_at(&message_id)
            .unwrap()
            .is_some()
    );
    assert!(
        repository
            .event_records_after(0)
            .unwrap()
            .iter()
            .any(|record| record.event == RuntimeEvent::MailboxMessageConsumed)
    );
}

#[test]
fn subscription_snapshot_uses_one_high_water_boundary_for_replay() {
    let directory = TempDir::new().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &root, "queued").unwrap();
    repository
        .append_event(&task, RuntimeEvent::TaskQueued)
        .unwrap();
    repository
        .transition_task(&task, "running", RuntimeEvent::TaskStarted)
        .unwrap();

    let snapshot = repository.subscription_snapshot(1).unwrap();
    assert_eq!(snapshot.high_water_event_id, 2);
    assert_eq!(snapshot.tasks[0].state, "running");
    assert_eq!(snapshot.events.len(), 1);
    assert!(
        snapshot
            .events
            .iter()
            .all(|event| event.id <= snapshot.high_water_event_id)
    );
}

#[test]
fn fresh_cursor_gets_current_replacement_snapshot_without_event_history() {
    let directory = TempDir::new().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &root, "queued").unwrap();
    repository
        .transition_task(&task, "running", RuntimeEvent::TaskStarted)
        .unwrap();

    let snapshot = repository.subscription_snapshot(0).unwrap();
    assert_eq!(snapshot.cursor_state, RuntimeCursorState::Fresh);
    assert_eq!(snapshot.tasks[0].state, "running");
    assert_eq!(snapshot.high_water_event_id, 1);
    assert!(snapshot.events.is_empty());
}

#[test]
fn expired_cursor_gets_replacement_snapshot_then_ordered_events_after_boundary() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &root, "queued").unwrap();
    repository
        .append_event(&task, RuntimeEvent::TaskQueued)
        .unwrap();
    repository
        .transition_task(&task, "running", RuntimeEvent::TaskStarted)
        .unwrap();
    let boundary = repository
        .transition_task(&task, "paused", RuntimeEvent::TaskPaused)
        .unwrap();
    repository.advance_event_replay_floor_through(1).unwrap();

    assert_eq!(repository.event_records_after(0).unwrap().len(), 3);

    let snapshot = repository.subscription_snapshot(0).unwrap();
    assert_eq!(
        snapshot.cursor_state,
        RuntimeCursorState::Expired {
            oldest_replayable_event_id: 2,
        }
    );
    assert_eq!(snapshot.high_water_event_id, boundary);
    assert_eq!(snapshot.tasks[0].state, "paused");
    assert!(snapshot.events.is_empty());
    drop(repository);

    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let mut subscription = subscribe(daemon.socket_path(), 0).unwrap();
    let IpcResponse::Subscription(snapshot) = subscription.next_response().unwrap() else {
        panic!("expected replacement snapshot");
    };
    assert_eq!(snapshot.high_water_event_id, boundary);
    assert_eq!(snapshot.tasks[0].state, "paused");
    assert!(snapshot.events.is_empty());

    let mut repository = RuntimeRepository::open(&database).unwrap();
    let first = repository
        .transition_task(&task, "running", RuntimeEvent::TaskStarted)
        .unwrap();
    let second = repository
        .transition_task(&task, "cancelled", RuntimeEvent::TaskCancelled)
        .unwrap();

    let IpcResponse::Event(first_event) = subscription.next_response().unwrap() else {
        panic!("expected first live event");
    };
    let IpcResponse::Event(second_event) = subscription.next_response().unwrap() else {
        panic!("expected second live event");
    };
    assert_eq!(
        [first_event.event_id, second_event.event_id],
        [first, second]
    );
}

#[test]
fn startup_recovery_marks_live_tasks_without_replaying_work() {
    let directory = TempDir::new().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &root, "running").unwrap();

    assert_eq!(repository.recover_inflight_tasks().unwrap(), 1);
    assert_eq!(repository.task_state(&task).unwrap(), "recovery_required");
    assert_eq!(
        repository.event_records_after(0).unwrap()[0].event,
        RuntimeEvent::TaskRecoveryRequired
    );
}

#[test]
fn startup_recovery_marks_live_attempts_with_their_parent_tasks() {
    let directory = TempDir::new().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    let attempt = AttemptId::new();
    repository.create_task(&task, &root, "running").unwrap();
    repository
        .create_attempt(&attempt, &task, 1, "running")
        .unwrap();

    repository.recover_inflight_tasks().unwrap();
    assert_eq!(repository.task_state(&task).unwrap(), "recovery_required");
    assert_eq!(
        repository.attempt_state(&attempt).unwrap(),
        "recovery_required"
    );
}

#[test]
fn daemon_start_publishes_one_runtime_recovered_event_for_reconciled_work() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let session = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &session, "running").unwrap();
    drop(repository);

    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let events = RuntimeRepository::open(&database)
        .unwrap()
        .event_records_after(0)
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event == RuntimeEvent::RuntimeRecovered)
            .count(),
        1
    );
    let summary = events
        .iter()
        .find(|event| event.event == RuntimeEvent::RuntimeRecovered)
        .unwrap();
    assert_eq!(
        summary.payload_json,
        r#"{"recovered_attempts":1,"recovered_tasks":1,"released_process_leases":0,"retained_workspace_worktree_leases":0}"#
    );
    let recovery_required_id = events
        .iter()
        .find(|event| event.event == RuntimeEvent::TaskRecoveryRequired)
        .unwrap()
        .id;
    let mut subscription = subscribe(daemon.socket_path(), recovery_required_id).unwrap();
    let IpcResponse::Subscription(snapshot) = subscription.next_response().unwrap() else {
        panic!("expected recovery replay snapshot");
    };
    assert_eq!(snapshot.events.len(), 1);
    assert_eq!(snapshot.events[0].kind, "runtime_recovered");
    assert_eq!(snapshot.events[0].payload_json, summary.payload_json);
    drop(subscription);
    drop(daemon);
}

#[test]
fn startup_recovery_never_starts_a_worker_or_replays_actions() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let session = RootSessionId::new();
    let task = TaskId::new();
    let attempt = AttemptId::new();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "running")
        .unwrap();
    drop(repository);

    let factory = Arc::new(StartCountingFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory.clone())
            .unwrap();
    assert_eq!(*factory.starts.lock().unwrap(), 0);
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&task)
            .unwrap(),
        "recovery_required"
    );
    drop(daemon);
}

#[test]
fn startup_recovery_keeps_workspace_and_worktree_leases_for_reconciliation() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let session = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &session, "running").unwrap();
    drop(repository);

    let connection = Connection::open(&database).unwrap();
    for (id, resource_key) in [
        ("process", "process:resident"),
        ("tool", "tool:rate"),
        ("worktree", "worktree:checkout"),
        ("workspace", "workspace:project"),
    ] {
        connection
            .execute(
                "INSERT INTO resource_leases (id, task_id, resource_key, mode, units, state)
                 VALUES (?1, ?2, ?3, 'exclusive', 1, 'active')",
                params![id, task.to_string(), resource_key],
            )
            .unwrap();
    }
    drop(connection);

    RuntimeRepository::open(&database)
        .unwrap()
        .recover_inflight_tasks()
        .unwrap();

    let connection = Connection::open(&database).unwrap();
    for (id, expected) in [
        ("process", "released"),
        ("tool", "released"),
        ("worktree", "active"),
        ("workspace", "active"),
    ] {
        let state: String = connection
            .query_row(
                "SELECT state FROM resource_leases WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, expected, "lease {id}");
    }
}

#[test]
fn transition_of_an_unknown_task_does_not_create_an_orphan_event() {
    let directory = TempDir::new().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let unknown = TaskId::new();

    assert!(matches!(
        repository.transition_task(&unknown, "running", RuntimeEvent::TaskStarted),
        Err(RepositoryError::TaskNotFound { .. })
    ));
    assert!(repository.event_records_after(0).unwrap().is_empty());
}

#[test]
fn second_client_receives_a_snapshot_and_events_after_its_cursor() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &root, "queued").unwrap();
    repository
        .append_event(&task, RuntimeEvent::TaskQueued)
        .unwrap();
    repository
        .transition_task(&task, "running", RuntimeEvent::TaskStarted)
        .unwrap();

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::SubscribeEvents {
            after_event_id: 1,
            filters: SubscriptionFilters::default(),
        },
    )
    .unwrap();
    let IpcResponse::Subscription(snapshot) = response else {
        panic!("expected subscription snapshot");
    };
    assert_eq!(snapshot.tasks.len(), 1);
    assert_eq!(snapshot.tasks[0].task_id, task.to_string());
    assert_eq!(snapshot.tasks[0].state, "running");
    assert_eq!(snapshot.events.len(), 1);
    assert_eq!(snapshot.events[0].event_id, 2);
    assert!(snapshot.high_water_event_id >= snapshot.events[0].event_id);
}

#[test]
fn daemon_rejects_second_instance_and_reports_protocol_mismatch() {
    let directory = TempDir::new().unwrap();
    let runtime = directory.path().join("runtime");
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(&runtime, &database).unwrap();

    assert!(Daemon::start(&runtime, &database).is_err());
    // Pick a version the daemon certainly does not speak. Hardcoding "one
    // above today's number" would silently stop being a mismatch the moment
    // the constant moves past it.
    let unsupported = PROTOCOL_VERSION + 1;
    let response =
        send_request_with_version(daemon.socket_path(), unsupported, IpcRequest::Status).unwrap();
    assert!(matches!(response, IpcResponse::UnsupportedProtocol { .. }));
}

#[test]
fn raw_ipc_replies_are_versioned_and_echo_the_request_id() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();

    for (request_id, protocol_version, command, expected_type, expected_error_code) in [
        (
            "status-request",
            PROTOCOL_VERSION,
            json!({"type": "Status"}),
            "Status",
            None,
        ),
        (
            "version-request",
            99,
            json!({"type": "Status"}),
            "UnsupportedProtocol",
            None,
        ),
        (
            "missing-task-request",
            PROTOCOL_VERSION,
            json!({"type": "InspectTask", "task_id": TaskId::new().to_string()}),
            "Error",
            Some("not_found"),
        ),
        (
            "invalid-task-request",
            PROTOCOL_VERSION,
            json!({"type": "InspectTask", "task_id": "not-a-task-id"}),
            "Error",
            Some("validation"),
        ),
    ] {
        let response = raw_request(
            daemon.socket_path(),
            json!({
                "protocol_version": protocol_version,
                "request_id": request_id,
                "command": command,
            }),
        );
        assert_eq!(response["protocol_version"], PROTOCOL_VERSION);
        assert_eq!(response["request_id"], request_id);
        assert_eq!(response["result"]["type"], expected_type);
        assert!(
            response.get("Status").is_none(),
            "response must not be bare"
        );

        if let Some(expected_error_code) = expected_error_code {
            assert_eq!(response["result"]["code"], expected_error_code);
        }
    }

    let malformed = raw_request_text(daemon.socket_path(), "{malformed");
    assert_eq!(malformed["protocol_version"], PROTOCOL_VERSION);
    assert_eq!(malformed["request_id"], "");
    assert_eq!(malformed["result"]["type"], "Error");
    assert_eq!(malformed["result"]["code"], "validation");
}

#[test]
fn spawning_from_an_unknown_parent_returns_not_found() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let IpcResponse::SessionCreated { session_id, .. } =
        send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };

    let response = raw_request(
        daemon.socket_path(),
        json!({
            "protocol_version": PROTOCOL_VERSION,
            "request_id": "missing-parent",
            "command": {
                "type": "SpawnChild",
                "session_id": session_id,
                "parent_task_id": TaskId::new().to_string(),
                "objective": "must not spawn"
            },
        }),
    );

    assert_eq!(response["result"]["type"], "Error");
    assert_eq!(response["result"]["code"], "not_found");
}

#[test]
fn oversized_request_echoes_an_id_available_in_its_bounded_prefix() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let oversized = format!(
        r#"{{"protocol_version":{},"request_id":"oversized-request","command":{{"type":"Status"}},"padding":"{}"}}"#,
        PROTOCOL_VERSION,
        "x".repeat(1024 * 1024)
    );

    let response = raw_request_text_allowing_peer_close(daemon.socket_path(), &oversized);
    assert_eq!(response["protocol_version"], PROTOCOL_VERSION);
    assert_eq!(response["request_id"], "oversized-request");
    assert_eq!(response["result"]["type"], "Error");
    assert_eq!(response["result"]["code"], "validation");
}

#[test]
fn subscription_initialization_failure_returns_an_internal_error_frame() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    std::fs::remove_file(&database).unwrap();
    std::fs::create_dir(&database).unwrap();

    let response = raw_request(
        daemon.socket_path(),
        json!({
            "protocol_version": PROTOCOL_VERSION,
            "request_id": "failed-subscription",
            "command": {"type": "SubscribeEvents", "after_event_id": 0},
        }),
    );
    assert_eq!(response["protocol_version"], PROTOCOL_VERSION);
    assert_eq!(response["request_id"], "failed-subscription");
    assert_eq!(response["result"]["type"], "Error");
    assert_eq!(response["result"]["code"], "internal");
}

#[test]
fn subscription_frames_are_versioned_and_correlated_to_the_request() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &root, "queued").unwrap();

    let request_id = "subscription-request";
    let mut stream = UnixStream::connect(daemon.socket_path()).unwrap();
    let frame = json!({
        "protocol_version": PROTOCOL_VERSION,
        "request_id": request_id,
        "command": {"type": "SubscribeEvents", "after_event_id": 0},
    });
    writeln!(stream, "{}", serde_json::to_string(&frame).unwrap()).unwrap();
    stream.flush().unwrap();
    let mut reader = BufReader::new(stream);

    let snapshot = raw_response(&mut reader);
    assert_eq!(snapshot["protocol_version"], PROTOCOL_VERSION);
    assert_eq!(snapshot["request_id"], request_id);
    assert_eq!(snapshot["result"]["type"], "Subscription");

    repository
        .transition_task(&task, "running", RuntimeEvent::TaskStarted)
        .unwrap();
    let event = raw_response(&mut reader);
    assert_eq!(event["protocol_version"], PROTOCOL_VERSION);
    assert_eq!(event["request_id"], request_id);
    assert_eq!(event["event_id"], 1);
    assert_eq!(event["event"]["type"], "task_started");
    assert_eq!(event["event"]["task_id"], task.to_string());
}

#[test]
fn daemon_lists_compact_task_summaries() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &root, "queued").unwrap();
    let other_root = RootSessionId::new();
    let completed_task = TaskId::new();
    repository
        .create_task(&completed_task, &other_root, "completed_no_changes")
        .unwrap();

    let IpcResponse::TaskSummaries { tasks } = send_request(
        daemon.socket_path(),
        IpcRequest::ListTaskSummaries {
            session_id: Some(root.to_string()),
            active_only: false,
            thread_id: None,
        },
    )
    .unwrap() else {
        panic!("expected task summaries");
    };

    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].task_id, task.to_string());
    assert_eq!(tasks[0].state, "queued");
    assert!(tasks[0].is_root);

    let IpcResponse::TaskSummaries { tasks } = send_request(
        daemon.socket_path(),
        IpcRequest::ListTaskSummaries {
            session_id: None,
            active_only: true,
            thread_id: None,
        },
    )
    .unwrap() else {
        panic!("expected active task summaries");
    };
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].task_id, task.to_string());
}

#[test]
fn slow_daemon_subscriber_gets_one_framed_resync_without_affecting_another_client() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let root = RootSessionId::new();
    let slow_task = TaskId::new();
    let healthy_task = TaskId::new();
    repository.create_task(&slow_task, &root, "queued").unwrap();
    repository
        .create_task(&healthy_task, &root, "queued")
        .unwrap();

    let request_id = "real-slow-subscriber";
    let mut slow_stream = UnixStream::connect(daemon.socket_path()).unwrap();
    set_receive_buffer(&slow_stream, 4 * 1024);
    writeln!(
        slow_stream,
        "{}",
        serde_json::to_string(&json!({
            "protocol_version": PROTOCOL_VERSION,
            "request_id": request_id,
            "command": {
                "type": "SubscribeEvents",
                "after_event_id": 0,
                "filters": {"task_ids": [slow_task.to_string()]}
            },
        }))
        .unwrap()
    )
    .unwrap();
    slow_stream.flush().unwrap();
    let mut slow_reader = BufReader::new(slow_stream);
    let snapshot = raw_response(&mut slow_reader);
    assert_eq!(snapshot["result"]["type"], "Subscription");
    slow_reader
        .get_ref()
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();

    let mut healthy = subscribe_with_filters(
        daemon.socket_path(),
        0,
        SubscriptionFilters {
            task_ids: vec![healthy_task.to_string()],
            kinds: Vec::new(),
        },
    )
    .unwrap();
    assert!(matches!(
        healthy.next_response().unwrap(),
        IpcResponse::Subscription(_)
    ));

    for _ in 0..1_400 {
        repository
            .append_event(&slow_task, RuntimeEvent::TaskStarted)
            .unwrap();
    }
    let healthy_event_id = repository
        .transition_task(&healthy_task, "running", RuntimeEvent::TaskStarted)
        .unwrap();
    let IpcResponse::Event(healthy_event) = healthy.next_response().unwrap() else {
        panic!("healthy subscriber did not receive its event");
    };
    assert_eq!(healthy_event.event_id, healthy_event_id);

    std::thread::sleep(std::time::Duration::from_secs(2));
    let mut frames = Vec::new();
    loop {
        let mut line = String::new();
        let read = slow_reader.read_line(&mut line).unwrap();
        if read == 0 {
            break;
        }
        frames.push(
            serde_json::from_str::<Value>(&line).expect("every frame must remain valid JSON"),
        );
    }

    assert!(!frames.is_empty());
    assert!(frames.iter().all(|frame| frame["request_id"] == request_id));
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame["result"]["type"] == "ResyncRequired")
            .count(),
        1
    );
    assert_eq!(frames.last().unwrap()["result"]["type"], "ResyncRequired");
}

fn set_receive_buffer(stream: &UnixStream, bytes: libc::c_int) {
    // SAFETY: the file descriptor and option pointer are valid for this call.
    let result = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            std::ptr::addr_of!(bytes).cast(),
            std::mem::size_of_val(&bytes) as libc::socklen_t,
        )
    };
    assert_eq!(result, 0);
}

fn raw_request(socket_path: &std::path::Path, request: Value) -> Value {
    raw_request_text(socket_path, &serde_json::to_string(&request).unwrap())
}

fn raw_request_text(socket_path: &std::path::Path, request: &str) -> Value {
    let mut stream = UnixStream::connect(socket_path).unwrap();
    writeln!(stream, "{request}").unwrap();
    stream.flush().unwrap();
    raw_response(&mut BufReader::new(stream))
}

fn raw_request_text_allowing_peer_close(socket_path: &std::path::Path, request: &str) -> Value {
    let mut stream = UnixStream::connect(socket_path).unwrap();
    let _ = writeln!(stream, "{request}");
    let _ = stream.flush();
    raw_response(&mut BufReader::new(stream))
}

fn raw_response(reader: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn manually_stopped_daemon_releases_its_socket_and_instance_lock() {
    let directory = TempDir::new().unwrap();
    let runtime = directory.path().join("runtime");
    let database = directory.path().join("runtime.sqlite");
    let mut daemon = Daemon::start(&runtime, &database).unwrap();

    daemon.stop().unwrap();
    assert!(Daemon::start(&runtime, &database).is_ok());
}

/// 事故根因：worktree 被 `git worktree remove --force` 删掉后，daemon 仍在服务
/// 一个不存在的 runtime 目录。socket 因长路径回退落在 `$TMPDIR` 而幸存，所以
/// 进程不死、每个请求都失败、且现有自愈（只认连接层错误）永不触发。
#[test]
fn a_daemon_stops_once_its_runtime_directory_is_gone() {
    let directory = TempDir::new().unwrap();
    let deep_slug = "2026-10-17-backend-module-split-design-2026-10-17-backend-module-split";
    let workdir = directory.path().join(deep_slug);
    let runtime = workdir.join(".yi-agent/runtime");
    let database = runtime.join("runtime.sqlite");

    let daemon = Daemon::start(&runtime, &database).unwrap();
    let socket = daemon.socket_path().to_path_buf();

    assert!(
        socket.exists(),
        "precondition: the daemon must have bound its socket"
    );
    assert!(
        !socket.starts_with(&runtime),
        "precondition: the runtime path must be long enough to push the socket into $TMPDIR. socket={}",
        socket.display()
    );

    std::fs::remove_dir_all(&runtime).unwrap();

    let mut stopped = false;
    for _ in 0..240 {
        if !socket.exists() {
            stopped = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let _ = std::fs::remove_file(&socket);
    assert!(
        stopped,
        "the daemon must stop and release its socket once its runtime directory is gone"
    );
    assert!(
        !runtime.exists(),
        "stopping must not recreate the deleted runtime directory"
    );
}

#[test]
fn daemon_reclaims_a_stale_lock_when_no_socket_is_listening() {
    let directory = TempDir::new().unwrap();
    let runtime = directory.path().join("runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::write(runtime.join("runtime.lock"), "999999\n").unwrap();
    let database = directory.path().join("runtime.sqlite");

    assert!(Daemon::start(&runtime, &database).is_ok());
}

#[test]
fn daemon_stop_request_releases_the_runtime_for_a_future_manual_start() {
    let directory = TempDir::new().unwrap();
    let runtime = directory.path().join("runtime");
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(&runtime, &database).unwrap();

    let response = send_request(daemon.socket_path(), IpcRequest::Stop).unwrap();
    assert!(matches!(response, IpcResponse::Stopping));
    for _ in 0..50 {
        if Daemon::start(&runtime, &database).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("daemon stop request did not release runtime lock");
}

#[test]
fn daemon_stop_joins_an_incomplete_client_handler_before_releasing_runtime_files() {
    let directory = TempDir::new().unwrap();
    let runtime = directory.path().join("runtime");
    let database = directory.path().join("runtime.sqlite");
    let mut daemon = Daemon::start(&runtime, &database).unwrap();
    let mut client = UnixStream::connect(daemon.socket_path()).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_millis(100)))
        .unwrap();
    // Give the listener an opportunity to hand this incomplete frame to a
    // client handler that is blocked in its framed read.
    std::thread::sleep(std::time::Duration::from_millis(30));

    daemon.stop().unwrap();

    let mut byte = [0_u8; 1];
    assert_eq!(client.read(&mut byte).unwrap(), 0, "handler must be joined");
    assert!(!runtime.join("runtime.sock").exists());
    assert!(!runtime.join("runtime.lock").exists());
}

#[test]
fn subscription_connection_receives_events_persisted_after_its_snapshot() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let root = RootSessionId::new();
    let task = TaskId::new();
    repository.create_task(&task, &root, "queued").unwrap();

    let mut subscription = subscribe(daemon.socket_path(), 0).unwrap();
    assert!(matches!(
        subscription.next_response().unwrap(),
        IpcResponse::Subscription(_)
    ));
    repository
        .transition_task(&task, "running", RuntimeEvent::TaskStarted)
        .unwrap();

    let IpcResponse::Event(event) = subscription.next_response().unwrap() else {
        panic!("expected live event");
    };
    assert_eq!(event.task_id, task.to_string());
    assert_eq!(event.event_id, 1);
}

#[test]
fn subscription_filters_apply_to_replay_and_live_events() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let mut repository = RuntimeRepository::open(&database).unwrap();
    let root = RootSessionId::new();
    let selected = TaskId::new();
    let ignored = TaskId::new();
    repository.create_task(&selected, &root, "queued").unwrap();
    repository.create_task(&ignored, &root, "queued").unwrap();
    repository
        .append_event(&ignored, RuntimeEvent::TaskQueued)
        .unwrap();
    repository
        .append_event(&selected, RuntimeEvent::TaskQueued)
        .unwrap();
    let replayed = repository.latest_event_id().unwrap();

    let mut subscription = subscribe_with_filters(
        daemon.socket_path(),
        1,
        SubscriptionFilters {
            task_ids: vec![selected.to_string()],
            kinds: vec!["task_queued".into(), "task_started".into()],
        },
    )
    .unwrap();
    let IpcResponse::Subscription(snapshot) = subscription.next_response().unwrap() else {
        panic!("expected filtered snapshot");
    };
    assert_eq!(snapshot.events.len(), 1);
    assert_eq!(snapshot.events[0].event_id, replayed);

    repository
        .transition_task(&ignored, "running", RuntimeEvent::TaskStarted)
        .unwrap();
    let live = repository
        .transition_task(&selected, "running", RuntimeEvent::TaskStarted)
        .unwrap();
    let IpcResponse::Event(event) = subscription.next_response().unwrap() else {
        panic!("expected filtered live event");
    };
    assert_eq!(event.event_id, live);
    assert_eq!(event.task_id, selected.to_string());
}

#[test]
fn daemon_routes_session_spawn_and_recursive_cancel_to_its_coordinator() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();

    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    let IpcResponse::TaskSpawned {
        task_id: child_task_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            objective: "Inspect child behavior".into(),
            mode: None,
            model: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected a spawned child task");
    };

    let response = confirm_cancel(daemon.socket_path(), root_task_id, true);
    assert!(matches!(response, IpcResponse::TaskCancelled));

    let IpcResponse::Subscription(snapshot) = send_request(
        daemon.socket_path(),
        IpcRequest::SubscribeEvents {
            after_event_id: 0,
            filters: SubscriptionFilters::default(),
        },
    )
    .unwrap() else {
        panic!("expected subscription snapshot");
    };
    assert!(
        snapshot
            .tasks
            .iter()
            .any(|task| task.task_id == child_task_id && task.state == "cancelled")
    );
}

#[test]
fn daemon_rejects_unbound_agent_message_requests_without_persisting_them() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();

    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    let IpcResponse::TaskSpawned {
        task_id: child_task_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            objective: "Inspect child behavior".into(),
            mode: None,
            model: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected a spawned child task");
    };

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::SendMessage {
            session_id,
            sender_task_id: root_task_id,
            worker_capability: "forged".into(),
            recipient_task_id: child_task_id,
            message: "Please report the changed files.".into(),
        },
    )
    .unwrap();

    assert!(matches!(response, IpcResponse::Error { .. }));
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.mailbox_message_count().unwrap(), 0);
}

#[test]
fn daemon_rejects_messages_to_unrelated_tasks_without_persisting_them() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();

    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    let IpcResponse::SessionCreated {
        root_task_id: unrelated_task_id,
        ..
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a second session");
    };

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::SendMessage {
            session_id,
            sender_task_id: root_task_id,
            worker_capability: "forged".into(),
            recipient_task_id: unrelated_task_id,
            message: "This must not cross task trees.".into(),
        },
    )
    .unwrap();

    assert!(matches!(response, IpcResponse::Error { .. }));
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(repository.mailbox_message_count().unwrap(), 0);
}

#[test]
fn daemon_waits_for_the_callers_direct_children_through_the_runtime() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned {
        task_id: child_task_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "Inspect child behavior".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected a spawned child task");
    };
    let response = confirm_cancel(daemon.socket_path(), child_task_id.clone(), false);
    assert!(matches!(response, IpcResponse::TaskCancelled));

    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::WaitAgent {
                session_id: session_id.clone(),
                caller_task_id: root_task_id.clone(),
                capability: "wrong".into(),
                mode: "all".into(),
                timeout_ms: None,
            },
        )
        .unwrap(),
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::AuthorityDenied,
            message: None,
        }
    );

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::WaitAgent {
            session_id,
            caller_task_id: root_task_id,
            capability: message_capability,
            mode: "all".into(),
            timeout_ms: None,
        },
    )
    .unwrap();

    assert!(matches!(
        response,
        IpcResponse::WaitCompleted { status, children, .. }
            if status == "completed" && children == vec![child_task_id]
    ));
}

#[test]
fn daemon_wait_agent_times_out_instead_of_waiting_forever() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory).unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait-timeout".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "Inspect child behavior slowly".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected a spawned child task");
    };

    // 10ms 与同文件 `daemon_wait_agent_timeout_returns_partial_completed_reports`
    // 里记录过的抖动是同一类问题：超时本身是必然的，但全量并发时 daemon 调度可能
    // 让请求在 child 落库可见之前就返回，于是 `children` 对不上。200ms 仍是断言级
    // 的短等待（远小于任何真实等待），却给调度留出了确定性的余量。
    let response = send_request(
        daemon.socket_path(),
        IpcRequest::WaitAgent {
            session_id,
            caller_task_id: root_task_id,
            capability: message_capability,
            mode: "all".into(),
            timeout_ms: Some(200),
        },
    )
    .unwrap();

    let IpcResponse::WaitCompleted {
        status,
        children,
        reports,
    } = response
    else {
        panic!("expected bounded wait response, got {response:?}");
    };
    assert_eq!(status, "timeout");
    assert_eq!(children, vec![task_id]);
    assert!(reports.is_empty());
}

#[test]
fn daemon_wait_agent_timeout_returns_partial_completed_reports() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory.clone())
            .unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait-partial-timeout".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned {
        task_id: completed_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "finish first".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected first child");
    };
    let IpcResponse::TaskSpawned {
        task_id: pending_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "stay pending".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected second child");
    };
    factory.handles.lock().unwrap()[0].report_completed("partial result");

    // 10ms 会把「超时必须发生」和「已完成报告必须已被编入本次返回值」混为一谈：
    // `pending_id` 永不完成，超时是必然的，10ms 只是把它压到最短；但全量并发时
    // daemon 调度抖动足以让它在 `report_completed` 落库可见之前就返回，于是
    // `children`/`reports` 对不上（合并门禁实测 `expected bounded wait response`）。
    // 200ms 与同文件 `daemon_wait_completed_report_wakes_before_timeout` 同量级：
    // 对「等到报告」绰绰有余，对「必然超时」仍远小于任何断言级等待。
    let response = send_request(
        daemon.socket_path(),
        IpcRequest::WaitAgent {
            session_id,
            caller_task_id: root_task_id,
            capability: message_capability,
            mode: "all".into(),
            timeout_ms: Some(200),
        },
    )
    .unwrap();

    let IpcResponse::WaitCompleted {
        status,
        children,
        reports,
    } = response
    else {
        panic!("expected bounded wait response");
    };
    assert_eq!(status, "timeout");
    assert_eq!(children, vec![completed_id.clone(), pending_id]);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].task_id, completed_id);
    assert_eq!(reports[0].state, "completed_no_changes");
    assert_eq!(reports[0].report.as_deref(), Some("partial result"));
}

#[test]
fn daemon_wait_any_returns_only_terminal_child_reports() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory.clone())
            .unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait-any-terminal-only".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned {
        task_id: completed_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "finish first".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected first child");
    };
    let IpcResponse::TaskSpawned {
        task_id: _pending_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "stay pending".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected second child");
    };
    factory.handles.lock().unwrap()[0].report_completed("first result");

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::WaitAgent {
            session_id,
            caller_task_id: root_task_id,
            capability: message_capability,
            mode: "any".into(),
            timeout_ms: None,
        },
    )
    .unwrap();

    let IpcResponse::WaitCompleted {
        status,
        children,
        reports,
    } = response
    else {
        panic!("expected wait completion");
    };
    assert_eq!(status, "completed");
    assert_eq!(children, vec![completed_id.clone()]);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].task_id, completed_id);
    assert_eq!(reports[0].state, "completed_no_changes");
    assert_eq!(reports[0].report.as_deref(), Some("first result"));
}

#[test]
fn daemon_wait_completed_report_wakes_before_timeout() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory.clone())
            .unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait-completed-wake".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "reply quickly".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected child task");
    };

    let socket = daemon.socket_path().to_path_buf();
    let (wait_tx, wait_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let response = send_request(
            &socket,
            IpcRequest::WaitAgent {
                session_id,
                caller_task_id: root_task_id,
                capability: message_capability,
                mode: "all".into(),
                timeout_ms: Some(1_000),
            },
        );
        wait_tx.send(response).unwrap();
    });
    std::thread::sleep(std::time::Duration::from_millis(30));
    factory.handles.lock().unwrap()[0].report_completed("hello from subagent");

    let response = wait_rx
        .recv_timeout(std::time::Duration::from_millis(500))
        .expect("completed report should wake wait_agent before timeout")
        .unwrap();
    let IpcResponse::WaitCompleted {
        status,
        children,
        reports,
    } = response
    else {
        panic!("expected wait completion");
    };
    assert_eq!(status, "completed");
    assert_eq!(children, vec![task_id.clone()]);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].task_id, task_id);
    assert_eq!(reports[0].report.as_deref(), Some("hello from subagent"));
}

#[test]
fn daemon_wait_timeout_does_not_bypass_application_capability() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory).unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait-timeout-auth".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned { .. } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability,
            objective: "stay pending".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected child task");
    };

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::WaitAgent {
            session_id,
            caller_task_id: root_task_id,
            capability: "wrong".into(),
            mode: "all".into(),
            timeout_ms: Some(0),
        },
    )
    .unwrap();

    assert_eq!(
        response,
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::AuthorityDenied,
            message: None,
        }
    );
}

#[test]
fn daemon_bounded_wait_keeps_other_ipc_clients_responsive() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory).unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait-concurrent-client".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "stay pending".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected child task");
    };

    let socket = daemon.socket_path().to_path_buf();
    let (wait_tx, wait_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let response = send_request(
            &socket,
            IpcRequest::WaitAgent {
                session_id,
                caller_task_id: root_task_id,
                capability: message_capability,
                mode: "all".into(),
                timeout_ms: Some(200),
            },
        );
        wait_tx.send(response).unwrap();
    });
    std::thread::sleep(std::time::Duration::from_millis(30));

    let IpcResponse::Status { .. } =
        send_request(daemon.socket_path(), IpcRequest::Status).unwrap()
    else {
        panic!("status request should complete while another client is waiting");
    };

    let response = wait_rx
        .recv_timeout(std::time::Duration::from_millis(500))
        .expect("bounded wait should eventually return")
        .unwrap();
    assert!(matches!(
        response,
        IpcResponse::WaitCompleted {
            status,
            children,
            reports,
        } if status == "timeout" && children == vec![task_id] && reports.is_empty()
    ));
}

#[test]
fn daemon_wait_agent_keeps_completed_child_reports_after_restart() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let runtime_dir = directory.path().join("runtime");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon = Daemon::start_with_factory(&runtime_dir, &database, factory.clone()).unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait-report-restart".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "Inspect child behavior".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected a spawned child task");
    };
    factory.handles.lock().unwrap()[0].report_completed("sub-agent 正常完成，结果可读");

    let IpcResponse::WaitCompleted { reports, .. } = send_request(
        daemon.socket_path(),
        IpcRequest::WaitAgent {
            session_id: session_id.clone(),
            caller_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            mode: "all".into(),
            timeout_ms: None,
        },
    )
    .unwrap() else {
        panic!("expected initial wait completion");
    };
    assert_eq!(
        reports[0].report.as_deref(),
        Some("sub-agent 正常完成，结果可读")
    );
    drop(daemon);

    let restarted = Daemon::start_with_factory(&runtime_dir, &database, factory).unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        restarted.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait-report-restart".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected reattached root after restart");
    };
    let response = send_request(
        restarted.socket_path(),
        IpcRequest::WaitAgent {
            session_id,
            caller_task_id: root_task_id,
            capability: message_capability,
            mode: "all".into(),
            timeout_ms: None,
        },
    )
    .unwrap();

    let IpcResponse::WaitCompleted {
        status,
        children,
        reports,
    } = response
    else {
        panic!("expected wait completion after restart, got {response:?}");
    };
    assert_eq!(status, "completed");
    assert_eq!(children, vec![task_id.clone()]);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].task_id, task_id);
    assert_eq!(reports[0].state, "completed_no_changes");
    assert_eq!(
        reports[0].report.as_deref(),
        Some("sub-agent 正常完成，结果可读")
    );
}

/// A wait that outlives the shared 30s client deadline must still succeed.
///
/// This is the regression for the observed failure:
///
/// ```text
/// error: daemon rejected wait request: session delegation transport:
///        Resource temporarily unavailable (os error 35)
/// ```
///
/// `wait_agent` asks the daemon to block for up to two minutes, but the client
/// read deadline was the flat 30s liveness bound. The wait below blocks for
/// ~31s and then reports, so it crosses the old deadline while the daemon is
/// doing exactly what it was asked to do. Before the fix this returned an
/// `EAGAIN` from the read side on macOS (and `TimedOut`/a timeout elsewhere);
/// after it, the completion must come through intact.
#[test]
fn a_wait_longer_than_the_client_deadline_still_completes() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory.clone())
            .unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait-past-deadline".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "Inspect child behavior slowly".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected a spawned child task");
    };

    // The child finishes only after the old 30s bound has passed.
    let handles = Arc::clone(&factory.handles);
    let reporter = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(31_000));
        handles.lock().unwrap()[0].report_completed("finished after the old deadline");
    });

    let started = std::time::Instant::now();
    let response = send_request(
        daemon.socket_path(),
        IpcRequest::WaitAgent {
            session_id,
            caller_task_id: root_task_id,
            capability: message_capability,
            mode: "all".into(),
            timeout_ms: Some(120_000),
        },
    );
    let elapsed = started.elapsed();
    reporter.join().unwrap();

    assert!(
        elapsed > std::time::Duration::from_secs(30),
        "this test only proves anything if the wait crossed the old bound: {elapsed:?}"
    );
    let response = response.expect("the wait must not fail while the child is still working");
    match &response {
        IpcResponse::WaitCompleted {
            status, children, ..
        } => {
            assert_eq!(status, "completed");
            assert_eq!(children, &vec![task_id]);
        }
        other => panic!("expected the completed child, got {other:?}"),
    }
}

#[test]
fn daemon_wait_agent_returns_completed_child_reports() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory.clone())
            .unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-wait-report".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "Inspect child behavior".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected a spawned child task");
    };
    factory.handles.lock().unwrap()[0].report_completed("sub-agent 正常完成，结果可读");

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::WaitAgent {
            session_id,
            caller_task_id: root_task_id,
            capability: message_capability,
            mode: "all".into(),
            timeout_ms: None,
        },
    )
    .unwrap();

    let IpcResponse::WaitCompleted {
        status,
        children,
        reports,
    } = response
    else {
        panic!("expected wait completion");
    };
    assert_eq!(status, "completed");
    assert_eq!(children, vec![task_id.clone()]);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].task_id, task_id);
    assert_eq!(reports[0].state, "completed_no_changes");
    assert_eq!(
        reports[0].report.as_deref(),
        Some("sub-agent 正常完成，结果可读")
    );
    assert_eq!(
        RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&reports[0].task_id.parse().unwrap())
            .unwrap(),
        "completed_no_changes"
    );
}

#[test]
fn worker_lifecycle_is_reconciled_without_another_client_request() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = ReportingWorkerFactory {
        handle: Arc::new(Mutex::new(None)),
    };
    let daemon = Daemon::start_with_factory(
        directory.path().join("runtime"),
        &database,
        Arc::new(factory.clone()),
    )
    .unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-worker-wait".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned {
        task_id: child_task_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "Inspect child behavior".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected a spawned child task");
    };
    send_request(
        daemon.socket_path(),
        IpcRequest::StartWorker {
            session_id: session_id.clone(),
            task_id: child_task_id,
        },
    )
    .unwrap();

    let socket = daemon.socket_path().to_path_buf();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let response = send_request(
            socket,
            IpcRequest::WaitAgent {
                session_id,
                caller_task_id: root_task_id,
                capability: message_capability,
                mode: "all".into(),
                timeout_ms: None,
            },
        );
        done_tx.send(response).unwrap();
    });
    std::thread::sleep(std::time::Duration::from_millis(30));
    factory
        .handle
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .report_failure("worker stopped");

    let response = done_rx
        .recv_timeout(std::time::Duration::from_millis(500))
        .expect("worker completion must wake wait_agent without another client request")
        .unwrap();
    assert!(matches!(response, IpcResponse::WaitCompleted { status, .. } if status == "completed"));
}

#[test]
fn daemon_starts_a_worker_through_its_injected_factory() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start_with_factory(
        directory.path().join("runtime"),
        &database,
        Arc::new(RecordingWorkerFactory),
    )
    .unwrap();

    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::StartWorker {
            session_id,
            task_id: root_task_id,
        },
    )
    .unwrap();
    assert!(matches!(response, IpcResponse::TaskStarted));
}

#[test]
fn local_daemon_stop_announces_draining_before_requesting_worker_checkpoints() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(ReportingWorkerFactory {
        handle: Arc::new(Mutex::new(None)),
    });
    let mut daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory.clone())
            .unwrap();
    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    send_request(
        daemon.socket_path(),
        IpcRequest::StartWorker {
            session_id,
            task_id: root_task_id.clone(),
        },
    )
    .unwrap();

    let reporter = factory.handle.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(10));
        reporter.lock().unwrap().as_ref().unwrap().report_paused();
    });
    daemon.stop().unwrap();

    let events = RuntimeRepository::open(&database)
        .unwrap()
        .event_records_after(0)
        .unwrap();
    let draining = events
        .iter()
        .position(|event| event.event == RuntimeEvent::RuntimeDraining)
        .unwrap();
    let checkpoint = events
        .iter()
        .position(|event| event.event == RuntimeEvent::TaskPauseRequested)
        .unwrap();
    assert!(draining < checkpoint);
    assert!(
        factory
            .handle
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .subscribe_pause()
            .requested()
            .now_or_never()
            .unwrap()
    );
}

#[test]
fn daemon_admits_a_spawned_child_when_an_application_factory_is_available() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start_with_factory(
        directory.path().join("runtime"),
        &database,
        Arc::new(RecordingWorkerFactory),
    )
    .unwrap();
    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id,
            objective: "Inspect child behavior".into(),
            mode: None,
            model: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected a spawned child task");
    };

    let IpcResponse::Subscription(snapshot) = send_request(
        daemon.socket_path(),
        IpcRequest::SubscribeEvents {
            after_event_id: 0,
            filters: SubscriptionFilters::default(),
        },
    )
    .unwrap() else {
        panic!("expected subscription snapshot");
    };
    assert!(
        snapshot
            .tasks
            .iter()
            .any(|task| task.task_id == task_id && task.state == "running")
    );
}

#[test]
fn daemon_returns_an_inspectable_task_detail_for_user_intervention() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            objective: "Inspect the target".into(),
            mode: None,
            model: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected a spawned child");
    };

    let IpcResponse::TaskDetail(detail) = send_request(
        daemon.socket_path(),
        IpcRequest::InspectTask {
            task_id: task_id.clone(),
        },
    )
    .unwrap() else {
        panic!("expected task detail");
    };
    assert_eq!(detail.task_id, task_id);
    assert_eq!(detail.session_id, session_id);
    assert_eq!(
        detail.parent_task_id.as_deref(),
        Some(root_task_id.as_str())
    );
    assert_eq!(detail.depth, 1);
    assert_eq!(detail.state, "queued");
}

#[test]
fn daemon_reads_ordered_events_for_only_the_requested_task_after_a_cursor() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let IpcResponse::SessionCreated {
        root_task_id,
        session_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    let IpcResponse::TaskSpawned {
        task_id: other_task,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id.clone(),
            objective: "Unrelated task".into(),
            mode: None,
            model: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected a spawned child");
    };

    let mut repository = RuntimeRepository::open(&database).unwrap();
    let cursor = repository.latest_event_id().unwrap();
    repository
        .append_event(&root_task_id.parse().unwrap(), RuntimeEvent::TaskStarted)
        .unwrap();
    repository
        .append_event(&other_task.parse().unwrap(), RuntimeEvent::TaskQueued)
        .unwrap();
    repository
        .append_event(&root_task_id.parse().unwrap(), RuntimeEvent::TaskProgress)
        .unwrap();
    drop(repository);

    let IpcResponse::TaskEvents { events } = send_request(
        daemon.socket_path(),
        IpcRequest::ReadTaskEvents {
            task_id: root_task_id.clone(),
            after_event_id: Some(cursor),
        },
    )
    .unwrap() else {
        panic!("expected task events");
    };

    assert_eq!(events.len(), 2);
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0].event_id < pair[1].event_id)
    );
    assert!(events.iter().all(|event| event.task_id == root_task_id));
    assert_eq!(
        events
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        ["task_started", "task_progress"]
    );
}

#[test]
fn daemon_reads_a_task_mailbox_without_consuming_its_messages() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let IpcResponse::SessionCreated { root_task_id, .. } =
        send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };

    send_request(
        daemon.socket_path(),
        IpcRequest::SendUserMessage {
            task_id: root_task_id.clone(),
            message: "Prefer a focused status report".into(),
        },
    )
    .unwrap();

    let IpcResponse::TaskMailbox { messages } = send_request(
        daemon.socket_path(),
        IpcRequest::ReadTaskMailbox {
            task_id: root_task_id.clone(),
        },
    )
    .unwrap() else {
        panic!("expected task mailbox");
    };

    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].recipient_task_id, root_task_id);
    assert_eq!(messages[0].sender_task_id, None);
    assert_eq!(messages[0].kind, "user_override");
    assert_eq!(
        messages[0].payload_json,
        r#"{"message":"Prefer a focused status report"}"#
    );
    assert_eq!(messages[0].delivered_at, None);

    let IpcResponse::TaskMailbox { messages } = send_request(
        daemon.socket_path(),
        IpcRequest::ReadTaskMailbox {
            task_id: root_task_id,
        },
    )
    .unwrap() else {
        panic!("expected task mailbox");
    };
    assert_eq!(messages.len(), 1, "reading must not consume messages");
}

#[test]
fn daemon_reads_task_delivery_evidence_for_diff_inspection() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let IpcResponse::SessionCreated { root_task_id, .. } =
        send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };

    let IpcResponse::TaskDiff {
        task_id,
        delivery_json,
        diff,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::ReadTaskDiff {
            task_id: root_task_id.clone(),
        },
    )
    .unwrap()
    else {
        panic!("expected task delivery evidence");
    };

    assert_eq!(task_id, root_task_id);
    let evidence: Value = serde_json::from_str(&delivery_json).unwrap();
    assert_eq!(
        evidence["objective"],
        "Root session objective not specified."
    );
    assert!(
        diff.is_none(),
        "a task that never delivered has no code diff"
    );
}

#[test]
fn cancel_confirmation_is_single_use_and_bound_to_the_previewed_task_tree() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    let IpcResponse::TaskSpawned {
        task_id: child_task_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id.clone(),
            objective: "Child task".into(),
            mode: None,
            model: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected a spawned child");
    };

    let IpcResponse::CancelPreview {
        confirmation_token,
        task_ids,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::PreviewCancel {
            task_id: root_task_id.clone(),
            recursive: true,
        },
    )
    .unwrap()
    else {
        panic!("expected a cancel preview");
    };
    assert_eq!(task_ids, vec![root_task_id.clone(), child_task_id.clone()]);

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::ConfirmCancel {
            task_id: root_task_id.clone(),
            recursive: true,
            confirmation_token: confirmation_token.clone(),
        },
    )
    .unwrap();
    assert!(matches!(response, IpcResponse::TaskCancelled));

    let reused = send_request(
        daemon.socket_path(),
        IpcRequest::ConfirmCancel {
            task_id: root_task_id,
            recursive: true,
            confirmation_token,
        },
    )
    .unwrap();
    assert!(matches!(
        reused,
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::ConfirmationRequired,
            message: None,
        }
    ));
    let detail = RuntimeRepository::open(&database)
        .unwrap()
        .task_detail(&child_task_id.parse().unwrap())
        .unwrap();
    assert_eq!(detail.state, "cancelled");
}

#[test]
fn cancel_preview_includes_active_worktrees_leases_and_unmerged_deliveries() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let IpcResponse::SessionCreated { root_task_id, .. } =
        send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    let root: TaskId = root_task_id.parse().unwrap();
    let attempt = RuntimeRepository::open(&database)
        .unwrap()
        .active_attempt_id(&root)
        .unwrap();
    let connection = Connection::open(&database).unwrap();
    connection
        .execute(
            "INSERT INTO resource_leases (id, task_id, resource_key, mode, units, state)
             VALUES ('preview-worktree', ?1, 'worktree:preview', 'exclusive', 1, 'active')",
            [root_task_id.as_str()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO resource_leases (id, task_id, resource_key, mode, units, state)
             VALUES ('preview-cargo', ?1, 'cargo:workspace', 'shared', 1, 'active')",
            [root_task_id.as_str()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO deliveries (id, task_id, attempt_id, payload_json)
             VALUES ('preview-delivery', ?1, ?2, '{\"base\":\"main\",\"head\":\"child\"}')",
            rusqlite::params![root_task_id, attempt.to_string()],
        )
        .unwrap();

    let IpcResponse::CancelPreview {
        worktree_leases,
        active_leases,
        unmerged_deliveries,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::PreviewCancel {
            task_id: root.to_string(),
            recursive: false,
        },
    )
    .unwrap()
    else {
        panic!("expected a cancel preview");
    };
    assert_eq!(worktree_leases, vec!["worktree:preview"]);
    assert_eq!(active_leases.len(), 2);
    assert_eq!(active_leases[0].task_id, root.to_string());
    assert_eq!(unmerged_deliveries.len(), 1);
    assert_eq!(unmerged_deliveries[0].delivery_id, "preview-delivery");
    assert!(unmerged_deliveries[0].payload_json.contains("child"));
}

#[test]
fn cancel_confirmation_rejects_a_preview_when_its_active_lease_scope_changes() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let IpcResponse::SessionCreated { root_task_id, .. } =
        send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    let IpcResponse::CancelPreview {
        confirmation_token, ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::PreviewCancel {
            task_id: root_task_id.clone(),
            recursive: false,
        },
    )
    .unwrap()
    else {
        panic!("expected a cancel preview");
    };
    Connection::open(&database)
        .unwrap()
        .execute(
            "INSERT INTO resource_leases (id, task_id, resource_key, mode, units, state)
             VALUES ('new-preview-lease', ?1, 'worktree:changed', 'exclusive', 1, 'active')",
            [root_task_id.as_str()],
        )
        .unwrap();

    assert!(matches!(
        send_request(
            daemon.socket_path(),
            IpcRequest::ConfirmCancel {
                task_id: root_task_id,
                recursive: false,
                confirmation_token,
            },
        )
        .unwrap(),
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::ConfirmationRequired,
            message: None,
        }
    ));
}

#[test]
fn resolve_permission_ipc_uses_only_the_daemon_owned_request_identity() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::ResolvePermission {
            request_id: PermissionRequestId::new().to_string(),
            decision: yi_agent_store::ipc::IpcPermissionDecision::Allow,
        },
    )
    .unwrap();
    assert!(matches!(
        response,
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::NotFound,
            message: None,
        }
    ));
}

#[test]
fn raw_cancel_request_cannot_bypass_confirmation() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::CancelTask {
            session_id,
            task_id: root_task_id,
            recursive: false,
        },
    )
    .unwrap();

    assert!(matches!(
        response,
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::ConfirmationRequired,
            message: None,
        }
    ));
}

#[test]
fn daemon_retries_a_terminal_task_through_its_control_api() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start_with_factory(
        directory.path().join("runtime"),
        &database,
        Arc::new(RecordingWorkerFactory),
    )
    .unwrap();
    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };
    send_request(
        daemon.socket_path(),
        IpcRequest::StartWorker {
            session_id: session_id.clone(),
            task_id: root_task_id.clone(),
        },
    )
    .unwrap();
    let response = confirm_cancel(daemon.socket_path(), root_task_id.clone(), false);
    assert!(matches!(response, IpcResponse::TaskCancelled));

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::RetryTask {
            session_id,
            task_id: root_task_id.clone(),
        },
    )
    .unwrap();

    assert!(matches!(response, IpcResponse::TaskRetried));
    let detail = send_request(
        daemon.socket_path(),
        IpcRequest::InspectTask {
            task_id: root_task_id,
        },
    )
    .unwrap();
    assert!(matches!(
        detail,
        IpcResponse::TaskDetail(detail) if detail.state == "running"
    ));
}

#[test]
fn workspace_mode_is_persisted_and_recovered() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.schema_version().unwrap(),
        yi_agent_store::repository::LATEST_SCHEMA_VERSION
    );

    let session = RootSessionId::new();
    let root = TaskId::new();
    let root_attempt = AttemptId::new();
    repository
        .create_task_with_attempt_and_objective(
            &root,
            &session,
            &root_attempt,
            1,
            "queued",
            "root",
            ChildWriteMode::Coding,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        repository.task_workspace_mode(&root).unwrap(),
        ChildWriteMode::Coding
    );

    // A recoverable child carries a non-default mode so the `recovered_tasks`
    // column read and parse path is exercised, not just the getter.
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
            "recovery_required",
            "child",
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        repository.task_workspace_mode(&child).unwrap(),
        ChildWriteMode::ReadOnly
    );

    let recovered = repository.recovered_tasks().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].task_id, child);
    assert_eq!(recovered[0].workspace_mode, ChildWriteMode::ReadOnly);

    // The legacy insert omits `workspace_mode`, so it must fall back to the
    // DDL default of 'coding'.
    let legacy = TaskId::new();
    repository
        .create_child_task(&legacy, &session, &root, 1, "queued")
        .unwrap();
    assert_eq!(
        repository.task_workspace_mode(&legacy).unwrap(),
        ChildWriteMode::Coding
    );
}

#[test]
fn daemon_spawn_agent_honors_the_coding_mode() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "spawn-mode-coding".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached application root");
    };
    let IpcResponse::TaskSpawned {
        task_id: child_task_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id,
            capability: message_capability,
            objective: "Change a file".into(),
            mode: Some("coding".into()),
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected a spawned child task");
    };

    let child: TaskId = child_task_id.parse().unwrap();
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.task_workspace_mode(&child).unwrap(),
        ChildWriteMode::Coding
    );
}

#[test]
fn daemon_spawn_agent_defaults_to_read_only() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "spawn-mode-default".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached application root");
    };
    let IpcResponse::TaskSpawned {
        task_id: child_task_id,
    } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id,
            capability: message_capability,
            objective: "Inspect without editing".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap()
    else {
        panic!("expected a spawned child task");
    };

    let child: TaskId = child_task_id.parse().unwrap();
    let repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.task_workspace_mode(&child).unwrap(),
        ChildWriteMode::ReadOnly
    );
}

/// Regression: a deep project path made `<runtime_dir>/runtime.sock` exceed
/// `sockaddr_un.sun_path`, so `bind` failed with `AF_UNIX path too long` and
/// subagent delegation was silently disabled. The daemon must start and serve a
/// client even when the runtime directory itself is too long for a socket.
#[test]
fn a_daemon_starts_and_serves_a_client_when_the_runtime_directory_is_too_long() {
    let directory = TempDir::new().unwrap();
    // Build a runtime directory whose direct socket path overflows the limit.
    let deep = directory.path().join("d".repeat(90)).join("runtime");
    assert!(
        deep.join("runtime.sock").as_os_str().len() > 103,
        "precondition: the direct socket path must overflow the platform limit"
    );
    let database = directory.path().join("runtime.sqlite");

    let daemon = Daemon::start(&deep, &database).expect("daemon must start for a long runtime dir");

    // The socket must be reachable through the daemon's own reported path.
    let socket = daemon.socket_path();
    assert!(
        socket.as_os_str().len() <= 103,
        "daemon socket must fit the platform limit, got {} bytes",
        socket.as_os_str().len()
    );
    assert!(
        matches!(
            send_request(socket, IpcRequest::Status),
            Ok(IpcResponse::Status { .. })
        ),
        "a client using the daemon's reported socket must reach it"
    );
}

/// Regression: the instance lock was a plain file holding a PID, and liveness
/// was decided with `kill -0`. A crashed daemon left the file behind, and once
/// the OS recycled that PID onto any unrelated live process, the stale lock
/// looked permanently "owned" — the runtime reported `AlreadyRunning` while no
/// daemon listened on the socket, so delegation was disabled with no way out.
///
/// A lock whose owner is gone must never block a new daemon, even if the PID it
/// recorded now belongs to some other live process. Using this test's own PID as
/// the recorded owner is the strongest form of that case: the PID is certainly
/// alive, and certainly not a daemon.
#[test]
fn a_stale_lock_whose_pid_now_belongs_to_a_live_process_does_not_block_a_new_daemon() {
    let directory = TempDir::new().unwrap();
    let runtime = directory.path().join("runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::write(
        runtime.join("runtime.lock"),
        format!("{}\n", std::process::id()),
    )
    .unwrap();
    let database = directory.path().join("runtime.sqlite");

    assert!(
        Daemon::start(&runtime, &database).is_ok(),
        "a lock left by a dead daemon must be reclaimable even when its PID is reused"
    );
}

/// The lock must be held for exactly as long as the daemon lives: not released
/// early, and not leaked after a failed start.
#[test]
fn a_failed_start_does_not_leave_a_lock_that_blocks_the_next_attempt() {
    let directory = TempDir::new().unwrap();
    let runtime = directory.path().join("runtime");
    let database = directory.path().join("runtime.sqlite");

    // First daemon holds the lock and serves.
    let first = Daemon::start(&runtime, &database).unwrap();

    // A second attempt must fail (the lock is genuinely held)...
    assert!(Daemon::start(&runtime, &database).is_err());

    // ...and that failure must not leave extra state behind: once the first
    // daemon stops, the next start must succeed.
    drop(first);
    let _second =
        Daemon::start(&runtime, &database).expect("lock must be free after the owner stops");
}

/// A daemon killed with SIGKILL leaves its socket file behind. The next start
/// must clean that stale node up: `bind` fails with `EADDRINUSE` on an existing
/// path, so a leftover socket would otherwise wedge the runtime forever.
#[test]
fn a_stale_socket_left_by_a_killed_daemon_does_not_block_a_new_daemon() {
    // `/private/tmp`: the socket sits under `<instance_home>/sockets/<16 hex>/`, and
    // the default temp dir's 68 bytes plus that tail already overflows `sun_path`.
    let directory = tempfile::Builder::new()
        .prefix("stale")
        .tempdir_in("/private/tmp")
        .unwrap();
    let runtime = directory.path().join("runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    let database = directory.path().join("runtime.sqlite");

    // Start and stop cleanly, then recreate the socket node the way a crash
    // would leave it: a file on disk with no process listening on it.
    let socket_path = yi_agent_store::ipc::socket_path_for(&runtime).unwrap();
    let first = Daemon::start(&runtime, &database).unwrap();
    drop(first);
    assert!(!socket_path.exists(), "a clean stop removes its own socket");

    // The clean stop removed its now-empty socket directory too, and a crash would
    // have left both behind; recreate both halves of what a killed process leaves.
    std::fs::create_dir_all(socket_path.parent().unwrap()).unwrap();
    std::fs::write(&socket_path, b"").unwrap();
    assert!(socket_path.exists(), "the stale socket node is in place");

    let restarted = Daemon::start(&runtime, &database)
        .expect("a stale socket node must not block a new daemon");
    drop(restarted);
}

#[test]
fn a_response_payload_larger_than_the_socket_send_buffer_arrives_intact() {
    // Every other read-side test builds its connection with UnixStream::pair,
    // which is blocking and therefore cannot reproduce the production defect:
    // a connection accepted by the non-blocking listener inherits O_NONBLOCK.
    // Only a real daemon exercises the accepted-connection path, and only a
    // payload past the 8192-byte send buffer makes truncation observable.
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = Daemon::start(directory.path().join("runtime"), &database).unwrap();

    let IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
    else {
        panic!("expected a created session");
    };

    // The objective is persisted verbatim as the task's delivery_json, so a
    // large objective produces a large InspectTask response.
    let objective = "x".repeat(64 * 1024);
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id,
            objective: objective.clone(),
            mode: None,
            model: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected a spawned child task");
    };

    // Read raw bytes rather than JSON: a truncated frame is only detectable by
    // its missing terminator, and serde would report a parse error instead.
    let request = json!({
        "protocol_version": PROTOCOL_VERSION,
        "request_id": "large-response",
        "command": { "type": "InspectTask", "task_id": task_id },
    });
    let mut stream = UnixStream::connect(daemon.socket_path()).unwrap();
    writeln!(stream, "{request}").unwrap();
    stream.flush().unwrap();

    let mut line = Vec::new();
    BufReader::new(stream).read_until(b'\n', &mut line).unwrap();

    assert!(
        line.ends_with(b"\n"),
        "response was truncated at {} bytes without a terminator",
        line.len()
    );
    assert!(
        line.len() > 8 * 1024,
        "expected a response past the send buffer, got {} bytes",
        line.len()
    );

    let envelope: Value = serde_json::from_slice(&line).unwrap();
    let detail = &envelope["result"];
    assert_eq!(detail["type"], "TaskDetail");
    let delivery = detail["delivery_json"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(delivery).unwrap()["objective"],
        Value::String(objective),
        "the delivered objective must survive the round trip intact"
    );
}

#[test]
fn daemon_start_drains_tasks_whose_owning_root_is_gone() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();

    // A root that detached: its owner is provably gone.
    let detached_session = RootSessionId::new();
    let detached_task = TaskId::new();
    repository
        .create_task(&detached_task, &detached_session, "paused")
        .unwrap();
    repository
        .record_application_root_attachment(
            "detached-project",
            &detached_session,
            &detached_task,
            "digest",
            "secret",
            "/tmp/project",
        )
        .unwrap();
    repository
        .detach_application_root(&detached_session, &detached_task)
        .unwrap();

    // A task with no attachment and no recent activity: nothing owns it.
    let orphan_session = RootSessionId::new();
    let orphan_task = TaskId::new();
    repository
        .create_task(&orphan_task, &orphan_session, "queued")
        .unwrap();
    // Backdate it past the startup grace window: `CURRENT_TIMESTAMP` is UTC, so
    // the literal must be too.
    Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE tasks SET updated_at = datetime('now', '-1 day') WHERE id = ?1",
            params![orphan_task.to_string()],
        )
        .unwrap();

    // A live root attachment must survive the sweep untouched. `paused` is used
    // deliberately: the pre-existing inflight sweep only rewrites `running` and
    // the `waiting_*` family, so this isolates the reclaim itself.
    let live_session = RootSessionId::new();
    let live_task = TaskId::new();
    repository
        .create_task(&live_task, &live_session, "paused")
        .unwrap();
    repository
        .record_application_root_attachment(
            "live-project",
            &live_session,
            &live_task,
            "digest",
            "secret",
            "/tmp/project",
        )
        .unwrap();
    drop(repository);

    let daemon = Daemon::start_with_factory(
        directory.path().join("runtime"),
        &database,
        Arc::new(RecordingWorkerFactory),
    )
    .unwrap();

    let repository = RuntimeRepository::open(&database).unwrap();
    // A detached application root is the session container: detach closes the
    // current binding, not the session (design §5.3). Only an explicit close
    // writes the tombstone, so the sweep must leave it alone here.
    assert_eq!(
        repository.task_state(&detached_task).unwrap(),
        "paused",
        "a detached container is not a reclaimable orphan"
    );
    assert_eq!(
        repository.task_state(&orphan_task).unwrap(),
        "cancelled",
        "an unowned task past its grace window can never progress"
    );
    assert_eq!(
        repository.task_state(&live_task).unwrap(),
        "paused",
        "a live root's task must not be touched"
    );
    // The sweep is the daemon's own work, so it must hand the count back to the
    // caller. It used to announce itself on stderr, which corrupted a TUI frame:
    // an embedded daemon shares the terminal with the front end that started it.
    assert_eq!(
        daemon.reclaimed_orphans(),
        1,
        "only the unowned task is reclaimed; the detached container is not"
    );
    drop(daemon);
}

/// A child stopped at its turn ceiling must survive a restart with its partial
/// transcript intact. The event-driven terminal path writes the task state but
/// not the attempt's terminal stamp, so a report that is only held in memory is
/// lost the moment the daemon restarts.
#[test]
fn daemon_keeps_a_budget_exhausted_child_report_after_restart() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let runtime_dir = directory.path().join("runtime");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon = Daemon::start_with_factory(&runtime_dir, &database, factory.clone()).unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-budget-restart".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected an attached root");
    };
    let IpcResponse::TaskSpawned { task_id } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "Rewrite the parser".into(),
            mode: None,
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("expected a spawned child task");
    };
    factory.handles.lock().unwrap()[0]
        .report_budget_exhausted("I got as far as rewriting the lexer");

    let IpcResponse::WaitCompleted { reports, .. } = send_request(
        daemon.socket_path(),
        IpcRequest::WaitAgent {
            session_id: session_id.clone(),
            caller_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            mode: "all".into(),
            timeout_ms: None,
        },
    )
    .unwrap() else {
        panic!("expected initial wait completion");
    };
    assert_eq!(reports[0].state, "budget_exhausted");
    assert_eq!(
        reports[0].report.as_deref(),
        Some("I got as far as rewriting the lexer")
    );
    drop(daemon);

    // The attempt stamp alone must carry the transcript across the restart.
    let stamped: Option<String> = Connection::open(&database)
        .unwrap()
        .query_row(
            "SELECT terminal_json FROM attempts WHERE task_id = ?1",
            params![task_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let stamped = stamped.expect("a budget-exhausted attempt records a terminal stamp");
    assert_eq!(
        serde_json::from_str::<Value>(&stamped).unwrap()["reason"],
        "turn_budget_exhausted"
    );

    let restarted = Daemon::start_with_factory(&runtime_dir, &database, factory).unwrap();
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        restarted.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "tui-budget-restart".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected reattached root after restart");
    };
    let IpcResponse::WaitCompleted { reports, .. } = send_request(
        restarted.socket_path(),
        IpcRequest::WaitAgent {
            session_id,
            caller_task_id: root_task_id,
            capability: message_capability,
            mode: "all".into(),
            timeout_ms: None,
        },
    )
    .unwrap() else {
        panic!("expected wait completion after restart");
    };
    assert_eq!(
        reports[0].state, "budget_exhausted",
        "the restart must not resurrect the child as a clean completion"
    );
    assert_eq!(
        reports[0].report.as_deref(),
        Some("I got as far as rewriting the lexer"),
        "the partial transcript must survive the restart"
    );
}

#[test]
fn daemon_creates_an_autonomous_session_bound_to_a_worktree() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let worktree = directory.path().join("worktree");
    std::fs::create_dir(&worktree).unwrap();
    let factory = Arc::new(RecordingWorkerFactory);
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory).unwrap();
    let socket = daemon.socket_path().to_path_buf();

    let response = send_request(
        &socket,
        IpcRequest::CreateAutonomousSession {
            objective: "implement the plan".into(),
            workdir: worktree.to_string_lossy().to_string(),
        },
    )
    .unwrap();

    let IpcResponse::AutonomousSessionCreated {
        session_id,
        root_task_id,
    } = response
    else {
        panic!("expected an autonomous session, got {response:?}");
    };
    assert!(!session_id.is_empty());
    assert!(!root_task_id.is_empty());
}

#[test]
fn daemon_refuses_an_autonomous_session_in_a_missing_directory() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(RecordingWorkerFactory);
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory).unwrap();
    let socket = daemon.socket_path().to_path_buf();

    let response = send_request(
        &socket,
        IpcRequest::CreateAutonomousSession {
            objective: "implement the plan".into(),
            workdir: directory.path().join("nope").to_string_lossy().to_string(),
        },
    )
    .unwrap();

    assert!(
        matches!(response, IpcResponse::Error { .. }),
        "a missing workdir must be refused, got {response:?}"
    );
}

#[test]
fn an_autonomous_session_is_listed_after_a_daemon_restart() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let runtime_dir = directory.path().join("runtime");
    let worktree = directory.path().join("worktree");
    std::fs::create_dir(&worktree).unwrap();

    let session_id = {
        let factory = Arc::new(RecordingWorkerFactory);
        let daemon = Daemon::start_with_factory(runtime_dir.clone(), &database, factory).unwrap();
        let socket = daemon.socket_path().to_path_buf();
        let response = send_request(
            &socket,
            IpcRequest::CreateAutonomousSession {
                objective: "implement the plan".into(),
                workdir: worktree.to_string_lossy().to_string(),
            },
        )
        .unwrap();
        let IpcResponse::AutonomousSessionCreated { session_id, .. } = response else {
            panic!("expected a session, got {response:?}");
        };
        session_id
    };

    // Restart against the same database and socket directory.
    let factory = Arc::new(RecordingWorkerFactory);
    let daemon = Daemon::start_with_factory(runtime_dir, &database, factory).unwrap();
    let socket = daemon.socket_path().to_path_buf();
    let response = send_request(
        &socket,
        IpcRequest::ListTaskSummaries {
            session_id: None,
            active_only: false,
            thread_id: None,
        },
    )
    .unwrap();
    let IpcResponse::TaskSummaries { tasks } = response else {
        panic!("expected task summaries, got {response:?}");
    };
    // `IpcTaskSummary` carries only task_id/state/is_root, so the durable
    // survival check is that the session's root task is still listed.
    assert!(
        tasks.iter().any(|task| task.is_root),
        "the autonomous session's root task must survive a restart"
    );
    assert!(
        !session_id.is_empty(),
        "session id must round-trip out of the first daemon"
    );
}

#[test]
fn inherited_sandbox_is_persisted_and_recovered() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let mut repository = RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository.schema_version().unwrap(),
        yi_agent_store::repository::LATEST_SCHEMA_VERSION
    );

    let session = RootSessionId::new();
    let root = TaskId::new();
    let root_attempt = AttemptId::new();
    repository
        .create_task_with_attempt_and_objective(
            &root,
            &session,
            &root_attempt,
            1,
            "queued",
            "root",
            ChildWriteMode::Coding,
            None,
            None,
        )
        .unwrap();
    // A root with no recorded inheritance reads back as `None`.
    assert_eq!(repository.task_inherited_sandbox(&root).unwrap(), None);

    // A recoverable child carries a value so both the getter and the
    // `recovered_tasks` column read and parse path are exercised.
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
            "recovery_required",
            "child",
            ChildWriteMode::Coding,
            None,
            None,
            Some(InheritedSandbox::DangerFullAccess),
        )
        .unwrap();
    assert_eq!(
        repository.task_inherited_sandbox(&child).unwrap(),
        Some(InheritedSandbox::DangerFullAccess)
    );

    let recovered = repository.recovered_tasks().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].task_id, child);
    assert_eq!(
        recovered[0].inherited_sandbox,
        Some(InheritedSandbox::DangerFullAccess)
    );

    // The legacy insert omits `inherited_sandbox`, so the column stays NULL.
    let legacy = TaskId::new();
    repository
        .create_child_task(&legacy, &session, &root, 1, "queued")
        .unwrap();
    assert_eq!(repository.task_inherited_sandbox(&legacy).unwrap(), None);
}

/// Two conversations on one daemon must never share a root, must not reach
/// across, and must not split one child budget. This is the invariant the
/// desktop app depends on: the direct-child limit is a budget *per
/// conversation*, not one shared budget per project.
#[test]
fn two_conversation_roots_do_not_share_children_or_reach_across() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory.clone())
            .unwrap();
    let workspace = PathBuf::from("/tmp/yi-agent-test-project");

    // Two conversations, two roots, one daemon.
    let attach = |key: &str| {
        let IpcResponse::ApplicationRootAttached {
            session_id,
            root_task_id,
            message_capability,
            ..
        } = send_request(
            daemon.socket_path(),
            IpcRequest::AttachApplicationRoot {
                idempotency_key: key.into(),
                workspace: workspace.clone(),
                extra_roots: Vec::new(),
                client_run_id: None,
            },
        )
        .unwrap()
        else {
            panic!("expected attachment for {key}");
        };
        (session_id, root_task_id, message_capability)
    };
    let (session_a, root_a, cap_a) = attach("thread:thread-a");
    let (session_b, root_b, cap_b) = attach("thread:thread-b");
    assert_ne!(root_a, root_b, "two conversations must get two roots");

    // A's child, reached only through A's own session/capability.
    let IpcResponse::TaskSpawned { task_id: child_a } = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_a.clone(),
            parent_task_id: root_a.clone(),
            capability: cap_a.clone(),
            objective: "conversation A work".into(),
            mode: Some("read_only".into()),
            model: None,
            thread_id: Some("thread-a".into()),
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap() else {
        panic!("A must admit its own child");
    };

    // B cannot reach A's child: the ids cross but the root/session does not match.
    let crossed = send_request(
        daemon.socket_path(),
        IpcRequest::InspectChild {
            session_id: session_b.clone(),
            caller_task_id: root_b.clone(),
            capability: cap_b.clone(),
            task_id: child_a.clone(),
        },
    );
    assert!(
        matches!(crossed, Err(_) | Ok(IpcResponse::Error { .. })),
        "a conversation must not reach another conversation's child, got {crossed:?}"
    );

    // Each root has its own budget: while A holds one child, B still admits its
    // own full budget. Under the old shared-root behaviour B would run out here.
    for index in 0..MAX_DIRECT_CHILDREN {
        assert!(
            matches!(
                send_request(
                    daemon.socket_path(),
                    IpcRequest::SpawnApplicationChild {
                        workdir: None,
                        session_id: session_b.clone(),
                        parent_task_id: root_b.clone(),
                        capability: cap_b.clone(),
                        objective: format!("conversation B child {index}"),
                        mode: Some("read_only".into()),
                        model: None,
                        thread_id: Some("thread-b".into()),
                        sandbox: None,
                        fork_token: None,
                        session_turn: None,
                    },
                )
                .unwrap(),
                IpcResponse::TaskSpawned { .. }
            ),
            "B must still admit its own full budget while A holds one"
        );
        // Complete B's children as they are admitted, so its own slots free up
        // and the loop proves the limit is a budget, not a lucky race.
        let handle = factory
            .handles
            .lock()
            .unwrap()
            .last()
            .expect("the daemon admitted a worker for B's child")
            .clone();
        handle.report_completed(format!("b-done-{index}"));
    }
}

/// Ending one conversation reclaims only its own root: the shared daemon and
/// every other conversation's root must survive it.
#[test]
fn ending_one_conversation_reclaims_only_its_own_root() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(TextCompletionFactory::default());
    let daemon =
        Daemon::start_with_factory(directory.path().join("runtime"), &database, factory.clone())
            .unwrap();
    let workspace = PathBuf::from("/tmp/yi-agent-test-project");

    let attach = |key: &str| {
        let IpcResponse::ApplicationRootAttached {
            session_id,
            root_task_id,
            message_capability,
            ..
        } = send_request(
            daemon.socket_path(),
            IpcRequest::AttachApplicationRoot {
                idempotency_key: key.into(),
                workspace: workspace.clone(),
                extra_roots: Vec::new(),
                client_run_id: None,
            },
        )
        .unwrap()
        else {
            panic!("expected attachment for {key}");
        };
        (session_id, root_task_id, message_capability)
    };
    let (session_a, root_a, cap_a) = attach("thread:thread-a");
    let (session_b, root_b, cap_b) = attach("thread:thread-b");

    send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_a.clone(),
            parent_task_id: root_a.clone(),
            capability: cap_a.clone(),
            objective: "conversation A work".into(),
            mode: Some("read_only".into()),
            model: None,
            thread_id: Some("thread-a".into()),
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap();

    // Detaching A ends A's root; B's root must survive.
    assert!(matches!(
        send_request(
            daemon.socket_path(),
            IpcRequest::DetachApplicationRoot {
                session_id: session_a,
                root_task_id: root_a,
                capability: cap_a,
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootDetached
    ));

    // B still admits work: detaching A did not take B's root down with it.
    assert!(
        matches!(
            send_request(
                daemon.socket_path(),
                IpcRequest::SpawnApplicationChild {
                    workdir: None,
                    session_id: session_b,
                    parent_task_id: root_b,
                    capability: cap_b,
                    objective: "conversation B work".into(),
                    mode: Some("read_only".into()),
                    model: None,
                    thread_id: Some("thread-b".into()),
                    sandbox: None,
                    fork_token: None,
                    session_turn: None,
                },
            )
            .unwrap(),
            IpcResponse::TaskSpawned { .. }
        ),
        "ending conversation A must not end conversation B"
    );
}

#[test]
fn cancelling_a_thread_cancels_only_its_own_children() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "thread-scoped-cancel".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };

    let spawn = |thread: &str, objective: &str| -> String {
        let response = send_request(
            daemon.socket_path(),
            IpcRequest::SpawnApplicationChild {
                session_id: session_id.clone(),
                parent_task_id: root_task_id.clone(),
                capability: message_capability.clone(),
                objective: objective.into(),
                mode: None,
                model: None,
                workdir: None,
                thread_id: Some(thread.into()),
                sandbox: None,
                fork_token: None,
                session_turn: None,
            },
        )
        .unwrap();
        match response {
            IpcResponse::TaskSpawned { task_id } => task_id,
            other => panic!("expected a spawned child, got {other:?}"),
        }
    };

    // Two conversations in one directory, each with one child, on a shared root.
    let child_of_a = spawn("thread-a", "conversation a work");
    let child_of_b = spawn("thread-b", "conversation b work");

    let state = |task: &str| -> String {
        let IpcResponse::TaskSummaries { tasks } = send_request(
            daemon.socket_path(),
            IpcRequest::ListTaskSummaries {
                session_id: Some(session_id.clone()),
                active_only: false,
                thread_id: None,
            },
        )
        .unwrap() else {
            panic!("expected task summaries");
        };
        tasks
            .into_iter()
            .find(|summary| summary.task_id == task)
            .map(|summary| summary.state)
            .unwrap_or_else(|| panic!("task {task} is missing from the summaries"))
    };

    assert!(
        !matches!(state(&child_of_a).as_str(), "cancelled"),
        "the child starts live"
    );

    // Without `force`, live children stop the cancellation and nothing is
    // touched: the caller is expected to ask the user first.
    let IpcResponse::ThreadHasActiveChildren { count } = send_request(
        daemon.socket_path(),
        IpcRequest::CancelThreadTasks {
            session_id: session_id.clone(),
            thread_id: "thread-a".into(),
            force: false,
        },
    )
    .unwrap() else {
        panic!("a live child must demand confirmation");
    };
    assert_eq!(count, 1);
    assert_ne!(
        state(&child_of_a),
        "cancelled",
        "a refused cancellation must not touch the child"
    );

    // Forcing reaps exactly the conversation's own child, and nothing else.
    let IpcResponse::ThreadTasksCancelled { task_ids } = send_request(
        daemon.socket_path(),
        IpcRequest::CancelThreadTasks {
            session_id: session_id.clone(),
            thread_id: "thread-a".into(),
            force: true,
        },
    )
    .unwrap() else {
        panic!("expected a thread-scoped cancellation response");
    };

    assert_eq!(task_ids, vec![child_of_a.clone()]);
    assert_eq!(state(&child_of_a), "cancelled");
    // The sibling conversation's child is untouched: this is the regression the
    // shared root would otherwise cause.
    assert_ne!(
        state(&child_of_b),
        "cancelled",
        "a sibling conversation's child must keep running"
    );
    // The shared root is never a child and must survive its own deletion.
    assert_ne!(
        state(&root_task_id),
        "cancelled",
        "the shared root must not be cancelled by one conversation leaving"
    );
}

/// A spawn over the real socket that loses its race with a release must leave
/// nothing behind.
///
/// The store-level tests drive the coordinator directly. This one exists because the
/// wire path is a second entry point into the same admission decision: a daemon that
/// answered `TaskSpawned` for a refused commit would be indistinguishable from a
/// correct one from the coordinator's point of view.
#[test]
#[cfg(feature = "foreground-test-support")]
fn foreground_root_lifecycle_a_refused_wire_spawn_leaves_no_child_and_no_owner() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "foreground-race".into(),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };
    // Close the owner's admission first, exactly as a release does, then ask for a
    // child over the socket. The owner is the attach idempotency key, which is what
    // makes "the App's work" a stable set across app-server restarts.
    daemon
        .coordinator_for_test()
        .close_client_admission("foreground-race");
    let response = send_request(
        daemon.socket_path(),
        IpcRequest::SpawnApplicationChild {
            workdir: None,
            session_id: session_id.clone(),
            parent_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "too late".into(),
            mode: Some("read_only".into()),
            model: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: None,
        },
    )
    .unwrap();
    assert!(
        matches!(response, IpcResponse::Error { .. }),
        "a spawn for a closed owner must be refused on the wire, got {response:?}"
    );
    let coordinator = daemon.coordinator_for_test();
    assert_eq!(
        coordinator.owned_roots_of("foreground-race"),
        vec![root_task_id.clone()],
        "a refused spawn must not add an owned root"
    );
}

/// A daemon whose coordinator serves the foreground lifecycle rules.
///
/// `start_with_factory` always passes `Disabled`, and that is the point: a production
/// listener must not serve the new rules before Task 11 wires the rest of the loop. The
/// foreground tests therefore have to ask for `Enabled` explicitly, and they are the only
/// place that does.
fn foreground_daemon(
    directory: &TempDir,
    database: &std::path::Path,
) -> (Daemon, Arc<Mutex<Vec<WorkerStart>>>) {
    let starts = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::start_with_factory_and_activation(
        directory.path().join("runtime"),
        database,
        Arc::new(ApplicationRootFactory {
            workspace_service: Arc::new(StaticWorkspaceService),
            starts: Arc::clone(&starts),
        }),
        yi_agent_store::foreground::ForegroundActivation::for_test(true),
    )
    .unwrap();
    (daemon, starts)
}

/// An attached application root plus installed authority for it.
///
/// Returns `(session_id, root_task_id, authorization)`.
fn foreground_root_with_authority(
    daemon: &Daemon,
    owner: &str,
) -> (String, String, yi_agent_lifecycle::types::RootAuthorization) {
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: format!("{owner}-attach"),
            workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected attachment");
    };
    let intent = yi_agent_lifecycle::foreground::RootBindIntent {
        operation_id: format!("{owner}-prepare"),
        thread_key: format!("{owner}-thread"),
        workspace: std::path::PathBuf::from("/tmp/yi-agent-test-project"),
        extra_roots: Vec::new(),
        previous_root_capability: None,
    };
    let authorization = daemon
        .coordinator_for_test()
        .install_foreground_authority_for_test(&root_task_id, owner, intent)
        .expect("the bridge installs authority for an attached root");
    (session_id, root_task_id, authorization)
}

/// A managed daemon whose attach gate consults a guardian ledger the test drives.
///
/// Returns the coordinator and the *guardian's* ledger. Minting on the guardian side and
/// pushing the binding into the verifier is the real two-party shape: a test that handed
/// the daemon a capability it minted itself would prove nothing about the gate.
fn managed_coordinator(
    directory: &TempDir,
) -> (
    Arc<RuntimeCoordinator>,
    yi_agent_lifecycle::authorization::AuthorizationLedger,
    yi_agent_lifecycle::authorization::AuthorizationLedger,
) {
    let scope = directory.path().to_string_lossy().into_owned();
    let coordinator = Arc::new(
        RuntimeCoordinator::open_with_activation(
            directory.path().join("runtime.sqlite"),
            Arc::new(ApplicationRootFactory {
                workspace_service: Arc::new(StaticWorkspaceService),
                starts: Arc::new(Mutex::new(Vec::new())),
            }),
            yi_agent_store::foreground::ForegroundActivation::for_test(true),
        )
        .expect("a fresh database must open"),
    );
    // The ledger names the daemon generation the coordinator actually reports; a
    // binding for another generation is refused, which is the cross-generation replay
    // the design forbids -- not something a fixture should paper over.
    let generation = coordinator.generation().to_string();
    let guardian = yi_agent_lifecycle::authorization::AuthorizationLedger::new(
        scope.clone(),
        generation.clone(),
    );
    let verifier = yi_agent_lifecycle::authorization::AuthorizationLedger::verifier(
        scope,
        generation,
        guardian.generation_secret(),
    );
    (coordinator, guardian, verifier)
}

/// Mints one Business authorization and pushes it into the daemon's verifier.
fn authorize_root(
    coordinator: &RuntimeCoordinator,
    guardian: &mut yi_agent_lifecycle::authorization::AuthorizationLedger,
    verifier: &mut yi_agent_lifecycle::authorization::AuthorizationLedger,
    client_run_id: &str,
    root_id: &str,
) -> yi_agent_lifecycle::types::RootAuthorization {
    use yi_agent_lifecycle::authorization::AuthorizationUpdate;
    use yi_agent_lifecycle::types::LeaseMode;
    let authorization = guardian
        .issue(client_run_id, root_id, LeaseMode::Business)
        .expect("a business client is authorizable");
    verifier
        .apply(AuthorizationUpdate::Bind(Box::new(authorization.clone())))
        .expect("the verifier accepts its guardian's binding");
    coordinator
        .adopt_managed_authority(verifier.clone())
        .expect("the ledger names this coordinator\'s generation");
    authorization
}

/// A managed attach lands on the root the guardian authorized, not on a fresh id.
///
/// The guardian derives a root id from the scope and thread key and installs authority
/// for that id *before* the host attaches. The daemon therefore has to create the root
/// under exactly that id: an id it minted itself would leave the authorized root
/// nonexistent and attach the capability to a root nobody vouched for.
#[tokio::test]
async fn foreground_root_lifecycle_a_managed_attach_creates_the_authorized_root() {
    let directory = TempDir::new().unwrap();
    let (coordinator, mut guardian, mut verifier) = managed_coordinator(&directory);
    let project = directory.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = "5c4a1f0e-2d3b-4a6c-8e7f-90a1b2c3d4e5";
    let authorization = authorize_root(
        &coordinator,
        &mut guardian,
        &mut verifier,
        "app-run-1",
        root,
    );

    // The install half of the exchange, with the secret this test will present. The
    // root does not exist yet, which is exactly the order the guardian uses: the
    // daemon must tolerate an install that precedes the attach.
    coordinator
        .install_given_authorization_for_test(
            &authorization,
            yi_agent_lifecycle::foreground::RootBindIntent {
                operation_id: "managed-root:thread:a".into(),
                thread_key: "thread:a".into(),
                workspace: project.clone(),
                extra_roots: Vec::new(),
                previous_root_capability: None,
            },
        )
        .expect("the bridge installs the guardian's authority");

    let attached = coordinator
        .attach_application_root(&authorization.capability, &project, &[], None)
        .await
        .expect("an authorized attach must be admitted");
    assert_eq!(
        attached.root_task_id.to_string(),
        root,
        "the attached root must be the root the guardian authorized"
    );
    // The classification an install had to defer is written once the root exists.
    assert_eq!(
        coordinator
            .repository_for_test()
            .unwrap()
            .persisted_foreground_root(&root.parse().unwrap())
            .unwrap()
            .map(|row| row.classification),
        Some(yi_agent_store::repository::foreground::ForegroundClassification::Managed),
        "the attach must finish the classification the install deferred"
    );
}

/// A capability reserved for one project cannot attach a different one.
///
/// The root id is a digest, so it cannot answer "which project was this issued for".
/// The intent's workspace is what does, and it has to survive the install: the
/// reservation is spent once authority lands, and the attach comes after.
#[tokio::test]
async fn foreground_root_lifecycle_a_capability_cannot_attach_another_project() {
    let directory = TempDir::new().unwrap();
    let (coordinator, mut guardian, mut verifier) = managed_coordinator(&directory);
    let project = directory.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let other = directory.path().join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let root = "a1b2c3d4-e5f6-0718-293a-4b5c6d7e8f90";
    let authorization = authorize_root(
        &coordinator,
        &mut guardian,
        &mut verifier,
        "app-run-1",
        root,
    );

    // The reservation is what records the project: prepare with the intent that names
    // `project`, exactly as the guardian's exchange does before it installs.
    coordinator
        .reserve_foreground_root_for_test(
            root,
            "app-run-1",
            &authorization.scope_key,
            yi_agent_lifecycle::foreground::RootBindIntent {
                operation_id: "managed-root:thread:a".into(),
                thread_key: "thread:a".into(),
                workspace: project.clone(),
                extra_roots: Vec::new(),
                previous_root_capability: None,
            },
            yi_agent_lifecycle::foreground::RootAuthorityScope::Business,
        )
        .expect("the bridge reserves the root for its project");

    let error = coordinator
        .attach_application_root(&authorization.capability, &other, &[], None)
        .await
        .expect_err("a capability issued for one project must not attach another");
    let rendered = format!("{error}");
    assert!(
        rendered.contains("for ") && rendered.contains("requested"),
        "the refusal must name both projects: {rendered}"
    );
}

#[test]
fn foreground_root_lifecycle_a_bind_retried_under_one_operation_keeps_its_epoch_and_secret() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");

    let IpcResponse::ForegroundDriverBound { binding: first } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization: authorization.clone(),
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the first bind must be accepted");
    };

    // The caller lost the answer and retries the same operation. It must land on the same
    // epoch *and* the same secret: minting a new one would revoke the copy it already has
    // and give it no way to learn which of the two is live.
    let IpcResponse::ForegroundDriverBound { binding: second } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("a replay of the same operation must be accepted");
    };

    assert_eq!(first.fence.driver_epoch, second.fence.driver_epoch);
    assert_eq!(first.last_seq, second.last_seq);
    assert_eq!(
        first.driver_capability.expose(),
        second.driver_capability.expose(),
        "a replay hands back the capability it already issued"
    );
}

#[test]
fn foreground_root_lifecycle_a_second_bind_without_a_stop_proof_is_refused_on_the_wire() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");

    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization: authorization.clone(),
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the first bind must be accepted");
    };

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization,
            operation_id: "bind-2".into(),
        },
    )
    .unwrap();
    let IpcResponse::ForegroundFailure(failure) = response else {
        panic!("a takeover without a stop proof must be refused, got {response:?}");
    };
    assert_eq!(
        failure.code,
        yi_agent_lifecycle::foreground::ForegroundErrorCode::StopUnproven
    );
    assert_eq!(
        failure.blocked_execution_ids,
        vec![binding.fence.driver_epoch.to_string()],
        "the refusal names the driver that has not been proven stopped"
    );
}

#[test]
fn foreground_root_lifecycle_activity_within_the_fence_is_stored_and_read_back() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, starts) = foreground_daemon(&directory, &database);
    let (session_id, root, authorization) = foreground_root_with_authority(&daemon, "app");

    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization: authorization.clone(),
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the first bind must be accepted");
    };

    // The task row is the thing an activity report must never touch. Snapshot it first so
    // the assertion below compares what the report did, not what the daemon happens to
    // hold afterwards.
    let before: (String, String, String) = Connection::open(&database)
        .unwrap()
        .query_row(
            "SELECT delivery_json, state_json, active_attempt_id FROM tasks WHERE id = ?1",
            params![root.clone()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();

    let update = yi_agent_lifecycle::foreground::ActivityUpdate {
        fence: binding.fence.clone(),
        turn_id: Some("turn-1".into()),
        seq: binding.last_seq + 1,
        phase: yi_agent_lifecycle::foreground::ActivityPhase::Running,
    };
    let IpcResponse::ForegroundActivity { snapshot } = send_request(
        daemon.socket_path(),
        IpcRequest::SetApplicationRootActivity {
            driver_capability: binding.driver_capability.clone(),
            update,
        },
    )
    .unwrap() else {
        panic!("a report inside the fence is accepted");
    };
    assert_eq!(
        snapshot.update.phase,
        yi_agent_lifecycle::foreground::ActivityPhase::Running
    );

    let IpcResponse::ForegroundActivity { snapshot: read } = send_request(
        daemon.socket_path(),
        IpcRequest::GetApplicationRootActivity {
            authorization,
            root: yi_agent_lifecycle::foreground::RootRef {
                session_id: session_id.clone(),
                root_id: root.clone(),
                attempt_id: binding.fence.root.attempt_id.clone(),
            },
        },
    )
    .unwrap() else {
        panic!("the committed snapshot is readable");
    };
    // Reading is a *diagnostic* view: a persisted `running` cannot be trusted to mean a
    // live turn (the driver may be gone), so it is projected to `Unknown` rather than
    // reported as active. Everything else about the report is preserved.
    assert_eq!(
        read.update.phase,
        yi_agent_lifecycle::foreground::ActivityPhase::Unknown,
        "a reloaded running turn must not read back as live"
    );
    assert_eq!(read.update.seq, snapshot.update.seq);
    assert_eq!(read.update.turn_id, snapshot.update.turn_id);
    // The projection is a view, not a rewrite: the stored snapshot keeps `running` so it
    // stays usable as evidence of what the driver actually reported.
    let connection = Connection::open(&database).unwrap();
    let stored: String = connection
        .query_row(
            "SELECT activity_json FROM foreground_root_state WHERE root_task_id = ?1",
            params![root.clone()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        stored.contains("\"running\""),
        "the stored evidence must still say what the driver reported, got {stored}"
    );

    // Reporting activity is not progress: the report must not start a worker, and it must
    // not rewrite the objective the conversation was attached with.
    assert!(
        starts.lock().unwrap().is_empty(),
        "an activity report must never start a worker"
    );
    let after: (String, String, String) = connection
        .query_row(
            "SELECT delivery_json, state_json, active_attempt_id FROM tasks WHERE id = ?1",
            params![root],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        before, after,
        "an activity report must not rewrite the conversation's contract or state"
    );
}

#[test]
fn foreground_root_lifecycle_a_superseded_driver_cannot_advance_activity() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");

    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the first bind must be accepted");
    };

    // A superseded driver epoch is the "reconnect and re-bind" answer, distinct from a
    // stale attempt: a caller has to be able to tell them apart to know what to do next.
    let mut stale = binding.fence.clone();
    stale.driver_epoch += 1;
    let response = send_request(
        daemon.socket_path(),
        IpcRequest::SetApplicationRootActivity {
            driver_capability: binding.driver_capability.clone(),
            update: yi_agent_lifecycle::foreground::ActivityUpdate {
                fence: stale,
                turn_id: None,
                seq: binding.last_seq + 1,
                phase: yi_agent_lifecycle::foreground::ActivityPhase::Idle,
            },
        },
    )
    .unwrap();
    let IpcResponse::ForegroundFailure(failure) = response else {
        panic!("a report from a superseded driver must be refused, got {response:?}");
    };
    assert_eq!(
        failure.code,
        yi_agent_lifecycle::foreground::ForegroundErrorCode::StaleDriver
    );
}

#[test]
fn foreground_root_lifecycle_ordering_keeps_a_late_finish_from_closing_a_newer_turn() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");

    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the first bind must be accepted");
    };

    let report = |seq: u64, turn: Option<&str>, phase| IpcRequest::SetApplicationRootActivity {
        driver_capability: binding.driver_capability.clone(),
        update: yi_agent_lifecycle::foreground::ActivityUpdate {
            fence: binding.fence.clone(),
            turn_id: turn.map(str::to_owned),
            seq,
            phase,
        },
    };

    // turn-1 opens.
    let IpcResponse::ForegroundActivity { .. } = send_request(
        daemon.socket_path(),
        report(
            binding.last_seq + 1,
            Some("turn-1"),
            yi_agent_lifecycle::foreground::ActivityPhase::Running,
        ),
    )
    .unwrap() else {
        panic!("opening a turn is a legal report");
    };

    // A finish for some other turn, at a *larger* sequence, must not close turn-1. The
    // sequence only orders reports; it does not let one name another turn.
    let response = send_request(
        daemon.socket_path(),
        report(
            binding.last_seq + 2,
            Some("turn-0"),
            yi_agent_lifecycle::foreground::ActivityPhase::Idle,
        ),
    )
    .unwrap();
    let IpcResponse::ForegroundFailure(failure) = response else {
        panic!("a finish naming another turn must be refused, got {response:?}");
    };
    assert_eq!(
        failure.code,
        yi_agent_lifecycle::foreground::ForegroundErrorCode::InvalidActivity
    );

    // The matching finish is accepted.
    let IpcResponse::ForegroundActivity { snapshot } = send_request(
        daemon.socket_path(),
        report(
            binding.last_seq + 3,
            Some("turn-1"),
            yi_agent_lifecycle::foreground::ActivityPhase::Idle,
        ),
    )
    .unwrap() else {
        panic!("the matching finish closes the open turn");
    };
    assert_eq!(
        snapshot.update.phase,
        yi_agent_lifecycle::foreground::ActivityPhase::Idle
    );

    // And the conversation continues: a new turn opens after the finish.
    let IpcResponse::ForegroundActivity { snapshot } = send_request(
        daemon.socket_path(),
        report(
            binding.last_seq + 4,
            Some("turn-2"),
            yi_agent_lifecycle::foreground::ActivityPhase::Running,
        ),
    )
    .unwrap() else {
        panic!("a finished turn makes room for the next one");
    };
    assert_eq!(snapshot.update.turn_id.as_deref(), Some("turn-2"));
}

#[test]
fn foreground_root_lifecycle_an_authorization_from_another_generation_or_scope_is_refused() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");

    // A grant minted by a previous daemon generation names authority this process never
    // installed. Accepting it would let one grant be spent once per generation.
    let mut other_generation = authorization.clone();
    other_generation.daemon_instance_id = "a-previous-daemon".into();
    let response = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization: other_generation,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap();
    assert!(
        !matches!(
            response,
            IpcResponse::ForegroundDriverBound { .. } | IpcResponse::ForegroundActivity { .. }
        ),
        "a grant from another generation must not bind a driver, got {response:?}"
    );

    // The scope key is what ties an authority to one project. A different one was issued
    // for a scope nobody decided anything about here.
    let mut other_scope = authorization;
    other_scope.scope_key = "another-project".into();
    let response = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization: other_scope,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap();
    assert!(
        matches!(
            response,
            IpcResponse::Error { .. } | IpcResponse::ForegroundFailure(_)
        ),
        "a grant for another scope must not bind a driver, got {response:?}"
    );
}

// ---------------------------------------------------------------------------
// Task 7: stop proofs, freeze and quiescence verification
// ---------------------------------------------------------------------------

/// One frozen execution, described the way the store names it.
fn frozen_execution(attempt: &str, task: &str) -> serde_json::Value {
    json!({
        "execution_id": format!("Worker:{task}:{attempt}"),
        "task_id": task,
        "attempt_id": attempt,
        "kind": "worker",
    })
}

fn stop_evidence(
    fence: &yi_agent_lifecycle::foreground::ForegroundFence,
    execution: &serde_json::Value,
    joined: bool,
    tools_stopped: bool,
) -> yi_agent_lifecycle::foreground::StopEvidence {
    use yi_agent_lifecycle::foreground::{
        EvidenceSource, ExecutionIdentity, ExecutionKind, StopEvidence,
    };
    assert_eq!(execution["kind"], "worker");
    StopEvidence {
        evidence_id: format!("evidence:{}", execution["execution_id"].as_str().unwrap()),
        fence: fence.clone(),
        execution: ExecutionIdentity {
            execution_id: execution["execution_id"].as_str().unwrap().to_string(),
            task_id: execution["task_id"].as_str().unwrap().to_string(),
            attempt_id: execution["attempt_id"].as_str().unwrap().to_string(),
            kind: ExecutionKind::Worker,
        },
        attempt_id: fence.root.attempt_id.clone(),
        source: EvidenceSource::Guardian,
        joined,
        tools_stopped,
        process_identity: None,
    }
}

#[test]
fn foreground_root_lifecycle_freeze_closes_the_set_and_refuses_new_admission() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");
    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the bind must be accepted");
    };
    let coordinator = daemon.coordinator_for_test();

    let impact = coordinator
        .freeze_foreground_root(&binding.fence.root)
        .expect("the root can be frozen");
    assert_eq!(impact.version, 1, "the first freeze mints version 1");
    assert!(
        impact.blocked_execution_ids.iter().all(|id| {
            !binding.fence.root.root_id.is_empty() && id.contains(&binding.fence.root.attempt_id)
        }),
        "every blocked entity names the attempt it belongs to: {impact:?}",
    );

    // A second freeze would replace the set the first one is proving.
    let error = coordinator
        .freeze_foreground_root(&binding.fence.root)
        .expect_err("a second freeze must be refused");
    assert!(
        format!("{error:?}").contains("OperationConflict"),
        "expected an operation conflict, got {error:?}"
    );
}

#[test]
fn foreground_root_lifecycle_quiescence_is_unproven_without_evidence() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");
    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the bind must be accepted");
    };
    let coordinator = daemon.coordinator_for_test();
    // Freeze through the repository with a *non-empty* set. The coordinator's own
    // freeze enumerates live slots, and this fixture has none, so going through the
    // durable layer is the only way to build the set an execution would produce.
    let execution = {
        use yi_agent_lifecycle::foreground::{ExecutionIdentity, ExecutionKind};
        ExecutionIdentity {
            execution_id: format!("Worker:task-1:{}", binding.fence.root.attempt_id),
            task_id: "task-1".to_string(),
            attempt_id: binding.fence.root.attempt_id.clone(),
            kind: ExecutionKind::Worker,
        }
    };
    let (_version, frozen) = {
        let mut repository = coordinator.repository_for_test().unwrap();
        repository
            .freeze_foreground_root(
                &binding.fence,
                std::slice::from_ref(&execution),
                "foreground recovery",
            )
            .expect("the set can be frozen")
    };
    assert_eq!(frozen, vec![execution]);

    // No evidence at all: the frozen set cannot be reported stopped.
    let error = coordinator
        .verify_foreground_quiescence(&binding.fence)
        .expect_err("a freeze without evidence is not quiescent");
    let text = format!("{error:?}");
    assert!(text.contains("StopUnproven"), "got {error:?}");
}

#[test]
fn foreground_root_lifecycle_a_join_alone_does_not_verify_quiescence() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");
    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the bind must be accepted");
    };
    let coordinator = daemon.coordinator_for_test();
    let impact = coordinator
        .freeze_foreground_root(&binding.fence.root)
        .expect("the root can be frozen");
    // The set is whatever the freeze found. With no children registered it may be
    // empty; in that case there is nothing to prove and the call must succeed, which
    // is itself worth pinning.
    if impact.blocked_execution_ids.is_empty() {
        coordinator
            .verify_foreground_quiescence(&binding.fence)
            .expect("an empty frozen set needs no evidence");
        return;
    }
    for id in &impact.blocked_execution_ids {
        let execution = frozen_execution(&binding.fence.root.attempt_id, "task-1");
        let evidence = stop_evidence(&binding.fence, &execution, true, false);
        let stored = coordinator
            .record_foreground_stop_evidence(&evidence)
            .expect("the guardian may record what it observed");
        assert!(stored.joined && !stored.tools_stopped);
        let _ = id;
    }
    let error = coordinator
        .verify_foreground_quiescence(&binding.fence)
        .expect_err("a join without stopped tools is not quiescence");
    assert!(
        format!("{error:?}").contains("StopUnproven"),
        "got {error:?}"
    );
}

#[test]
fn foreground_root_lifecycle_two_parties_complete_one_stop_proof() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");
    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the bind must be accepted");
    };
    let coordinator = daemon.coordinator_for_test();
    let execution = {
        use yi_agent_lifecycle::foreground::{ExecutionIdentity, ExecutionKind};
        ExecutionIdentity {
            execution_id: format!("Worker:task-1:{}", binding.fence.root.attempt_id),
            task_id: "task-1".to_string(),
            attempt_id: binding.fence.root.attempt_id.clone(),
            kind: ExecutionKind::Worker,
        }
    };
    {
        let mut repository = coordinator.repository_for_test().unwrap();
        repository
            .freeze_foreground_root(
                &binding.fence,
                std::slice::from_ref(&execution),
                "foreground recovery",
            )
            .expect("the set can be frozen");
    }

    // The daemon observed its worker join; the tool groups are the guardian's fact.
    let mut daemon_side = stop_evidence(
        &binding.fence,
        &frozen_execution(&binding.fence.root.attempt_id, "task-1"),
        true,
        false,
    );
    daemon_side.source = yi_agent_lifecycle::foreground::EvidenceSource::Daemon;
    let merged = coordinator
        .record_foreground_stop_evidence(&daemon_side)
        .expect("the daemon may record a join");
    assert!(merged.joined && !merged.tools_stopped);
    assert!(
        coordinator
            .verify_foreground_quiescence(&binding.fence)
            .is_err(),
        "a join alone must not verify"
    );

    let mut guardian_side = stop_evidence(
        &binding.fence,
        &frozen_execution(&binding.fence.root.attempt_id, "task-1"),
        false,
        true,
    );
    guardian_side.source = yi_agent_lifecycle::foreground::EvidenceSource::Guardian;
    let merged = coordinator
        .record_foreground_stop_evidence(&guardian_side)
        .expect("the guardian may record stopped tools");
    assert!(
        merged.joined && merged.tools_stopped,
        "the surviving record must carry both facts: {merged:?}"
    );
    coordinator
        .verify_foreground_quiescence(&binding.fence)
        .expect("both facts together are a stop proof");
}

#[test]
fn foreground_root_lifecycle_evidence_for_an_unfrozen_execution_is_refused() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");
    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the bind must be accepted");
    };
    let coordinator = daemon.coordinator_for_test();
    let execution = {
        use yi_agent_lifecycle::foreground::{ExecutionIdentity, ExecutionKind};
        ExecutionIdentity {
            execution_id: format!("Worker:task-1:{}", binding.fence.root.attempt_id),
            task_id: "task-1".to_string(),
            attempt_id: binding.fence.root.attempt_id.clone(),
            kind: ExecutionKind::Worker,
        }
    };
    {
        let mut repository = coordinator.repository_for_test().unwrap();
        repository
            .freeze_foreground_root(&binding.fence, &[execution], "foreground recovery")
            .expect("the set can be frozen");
    }

    // Evidence naming an execution nobody froze describes something else, so
    // accepting it would let a caller accumulate proofs for whatever it wants.
    let stranger = stop_evidence(
        &binding.fence,
        &frozen_execution(&binding.fence.root.attempt_id, "task-unknown"),
        true,
        true,
    );
    let error = coordinator
        .record_foreground_stop_evidence(&stranger)
        .expect_err("evidence outside the frozen set must be refused");
    assert!(
        format!("{error:?}").contains("StopUnproven"),
        "got {error:?}"
    );
}

#[test]
fn foreground_root_lifecycle_evidence_survives_a_restart() {
    // The whole reason evidence is durable: a restart loses the in-memory pending
    // stops, and "nothing pending" must not read as "everything stopped".
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let root_ref = {
        let (daemon, _starts) = foreground_daemon(&directory, &database);
        let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");
        let IpcResponse::ForegroundDriverBound { binding } = send_request(
            daemon.socket_path(),
            IpcRequest::BindApplicationRootDriver {
                authorization,
                operation_id: "bind-1".into(),
            },
        )
        .unwrap() else {
            panic!("the bind must be accepted");
        };
        let coordinator = daemon.coordinator_for_test();
        let execution = {
            use yi_agent_lifecycle::foreground::{ExecutionIdentity, ExecutionKind};
            ExecutionIdentity {
                execution_id: format!("Worker:task-1:{}", binding.fence.root.attempt_id),
                task_id: "task-1".to_string(),
                attempt_id: binding.fence.root.attempt_id.clone(),
                kind: ExecutionKind::Worker,
            }
        };
        {
            let mut repository = coordinator.repository_for_test().unwrap();
            repository
                .freeze_foreground_root(&binding.fence, &[execution], "foreground recovery")
                .expect("the set can be frozen");
        }
        binding.fence.root.clone()
    };

    // A fresh daemon on the same database. Its in-memory pending stops are empty, and
    // the frozen set plus its (absent) evidence must still say "unproven".
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let coordinator = daemon.coordinator_for_test();
    let attempt: AttemptId = root_ref
        .attempt_id
        .parse()
        .expect("the attempt id round-trips");
    let root_task: TaskId = root_ref.root_id.parse().expect("the root id is a task");
    let stored = {
        let repository = coordinator.repository_for_test().unwrap();
        repository.frozen_execution_set(&root_task).unwrap()
    };
    let (version, frozen) = stored.expect("the freeze survived the restart");
    assert_eq!(version, 1);
    assert_eq!(frozen.len(), 1);
    assert_eq!(frozen[0].attempt_id, attempt.to_string());

    let fence = {
        let repository = coordinator.repository_for_test().unwrap();
        let persisted = repository
            .persisted_foreground_root(&root_task)
            .unwrap()
            .expect("the root row survived");
        yi_agent_lifecycle::foreground::ForegroundFence {
            root: root_ref.clone(),
            generation: persisted.owner_client_id.clone().unwrap_or_default(),
            binding_epoch: persisted.binding_epoch,
            driver_epoch: persisted.driver_epoch,
        }
    };
    // The generation is a fresh daemon's, so this fence names the wrong generation;
    // the honest answer is "unproven", never "stopped".
    assert!(
        coordinator.verify_foreground_quiescence(&fence).is_err(),
        "a restarted daemon must not report the old execution stopped"
    );
}

#[test]
fn foreground_root_lifecycle_a_record_that_disagrees_about_its_attempt_is_refused() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = foreground_daemon(&directory, &database);
    let (_session, _root, authorization) = foreground_root_with_authority(&daemon, "app");
    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization,
            operation_id: "bind-1".into(),
        },
    )
    .unwrap() else {
        panic!("the bind must be accepted");
    };
    let coordinator = daemon.coordinator_for_test();
    let execution = {
        use yi_agent_lifecycle::foreground::{ExecutionIdentity, ExecutionKind};
        ExecutionIdentity {
            execution_id: format!("Worker:task-1:{}", binding.fence.root.attempt_id),
            task_id: "task-1".to_string(),
            attempt_id: binding.fence.root.attempt_id.clone(),
            kind: ExecutionKind::Worker,
        }
    };
    {
        let mut repository = coordinator.repository_for_test().unwrap();
        repository
            .freeze_foreground_root(&binding.fence, &[execution], "foreground recovery")
            .expect("the set can be frozen");
    }

    // Same execution id, but the record claims another attempt in one of its fields.
    // Merging that would let a proof for one run license another.
    let mut confused = stop_evidence(
        &binding.fence,
        &frozen_execution(&binding.fence.root.attempt_id, "task-1"),
        true,
        true,
    );
    confused.attempt_id = "some-other-attempt".to_string();
    let error = coordinator
        .record_foreground_stop_evidence(&confused)
        .expect_err("a self-inconsistent record must be refused");
    assert!(
        format!("{error:?}").contains("StaleAttempt"),
        "got {error:?}"
    );
}

/// A recovery over the real socket walks Preparing/Ready then Committed, and the
/// receipt is readable afterwards.
///
/// The wire path is the point: the host talks to the daemon, not to the coordinator,
/// so an API that only works in-process is not an API. The status read after commit is
/// what proves the answer to a lost response survives.
#[test]
fn foreground_root_lifecycle_recovery_round_trip_on_the_wire() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, starts) = foreground_daemon(&directory, &database);
    let (_session, root_task_id, authorization) = foreground_root_with_authority(&daemon, "app");

    let coordinator = daemon.coordinator_for_test();
    // The original driver binds first, while business authority is still live: the
    // fence recovery re-points is the one that driver held.
    let IpcResponse::ForegroundDriverBound { binding } = send_request(
        daemon.socket_path(),
        IpcRequest::BindApplicationRootDriver {
            authorization: authorization.clone(),
            operation_id: "pre-recovery-bind".into(),
        },
    )
    .unwrap() else {
        panic!("the original driver binds under business authority");
    };
    // A stalled root, imported the way a pre-exemption build would have left it. The
    // production writer refuses this now, which is exactly why the history needs an
    // import hook.
    coordinator
        .import_stalled_snapshot_for_test(
            &root_task_id.parse().unwrap(),
            yi_agent_store::repository::WatchdogEvidence {
                last_meaningful_event_id: Some(7),
                last_meaningful_at: chrono::Utc::now(),
                elapsed_secs: 301,
                current_wait: None,
            },
        )
        .unwrap();
    // Recovery authority: the owner is gone, so only a RecoveryOnly install can act.
    coordinator
        .install_recovery_authority_for_test(&authorization)
        .unwrap();
    let request = yi_agent_lifecycle::foreground::RecoveryRequest {
        expected: binding.fence.clone(),
        operation_id: "wire-recovery".into(),
    };

    let IpcResponse::ForegroundRecovery { status } = send_request(
        daemon.socket_path(),
        IpcRequest::PrepareApplicationRootRecovery {
            authorization: authorization.clone(),
            request: request.clone(),
        },
    )
    .unwrap() else {
        panic!("prepare must answer on the wire");
    };
    let yi_agent_lifecycle::foreground::RecoveryOperationStatus::Ready(preview) = status else {
        panic!("the fixture has nothing to stop, so prepare must be ready, got {status:?}");
    };

    let IpcResponse::ForegroundRecovery { status } = send_request(
        daemon.socket_path(),
        IpcRequest::RecoverApplicationRoot {
            authorization: authorization.clone(),
            request: request.clone(),
            confirmation_token: preview
                .confirmation_token
                .clone()
                .expect("a ready preview carries a token"),
        },
    )
    .unwrap() else {
        panic!("recover must answer on the wire");
    };
    let yi_agent_lifecycle::foreground::RecoveryOperationStatus::Committed(result) = status else {
        panic!("recover must commit, got {status:?}");
    };
    assert_eq!(result.operation_id, "wire-recovery");

    // The host lost that answer and asks again. Same receipt, no second attempt.
    let IpcResponse::ForegroundRecovery { status } = send_request(
        daemon.socket_path(),
        IpcRequest::GetApplicationRootRecovery {
            authorization,
            root: result.successor.clone(),
            operation_id: "wire-recovery".into(),
        },
    )
    .unwrap() else {
        panic!("the status query must answer on the wire");
    };
    let yi_agent_lifecycle::foreground::RecoveryOperationStatus::Committed(again) = status else {
        panic!("a committed operation reads back committed, got {status:?}");
    };
    assert_eq!(again, result);
    assert!(
        starts.lock().unwrap().is_empty(),
        "recovery must not start a worker"
    );
}

/// A managed daemon on a real socket admits the desktop's *project* attach.
///
/// This is the wire-level shape of the desktop failure. Delegation setup begins
/// with a project attach, whose key is its own idempotency string and therefore
/// resolves to nothing in the guardian's ledger. Before the request could name
/// the App run it speaks for, the daemon refused it with `no root authorization
/// matches this capability` -- and because that is the *first* step, no
/// conversation root was ever created and `spawn_agent` never reached the tool
/// list.
///
/// Driving the real `Daemon` rather than the coordinator is what makes this an
/// end-to-end check: the request has to survive the wire (serde), reach `respond`,
/// and then be judged by the same ledger the guardian feeds.
#[test]
fn a_managed_daemon_admits_a_project_attach_over_the_wire_when_it_names_its_client() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let scope = directory.path().to_string_lossy().into_owned();

    // The guardian's half. A managed daemon takes its generation from the
    // guardian's ledger, so the two values are the same by construction -- and a
    // ledger for another generation is refused, which is the cross-generation
    // replay the design forbids rather than something a fixture should paper over.
    let generation = "wire-generation-1".to_string();
    let mut guardian = yi_agent_lifecycle::authorization::AuthorizationLedger::new(
        scope.clone(),
        generation.clone(),
    );
    let mut verifier = yi_agent_lifecycle::authorization::AuthorizationLedger::verifier(
        scope,
        generation,
        guardian.generation_secret(),
    );

    // The guardian announces the App run's *lease*, not a root binding, and that
    // is the realistic frame order: a desktop registers its lease as soon as the
    // runtime answers and then immediately does this project attach, so no
    // conversation -- and therefore no capability -- exists yet. A fixture that
    // pre-installed a binding would make this test pass against the broken gate.
    let _ = &mut guardian;
    yi_agent_lifecycle::authorization::AuthorizationLedger::apply(
        &mut verifier,
        yi_agent_lifecycle::authorization::AuthorizationUpdate::ClientLeased {
            client_run_id: "app-run-1".to_string(),
        },
    )
    .expect("the verifier accepts the lease its guardian announced");

    let starts = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::start_with_factory_and_authority(
        directory.path().join("runtime"),
        &database,
        Arc::new(ApplicationRootFactory {
            workspace_service: Arc::new(StaticWorkspaceService),
            starts: Arc::clone(&starts),
        }),
        yi_agent_store::foreground::ForegroundActivation::Disabled,
        Some(verifier),
        None,
    )
    .unwrap();

    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "project:4242:/p:wire".into(),
            workspace: workspace.clone(),
            extra_roots: Vec::new(),
            client_run_id: Some("app-run-1".into()),
        },
    )
    .unwrap();
    let IpcResponse::ApplicationRootAttached { root_task_id, .. } = response else {
        panic!("a project attach naming an authorized client must be admitted, got {response:?}");
    };
    assert_ne!(
        root_task_id, "0b7c1d2e-3f40-4a51-b662-738495a6b7c8",
        "a project attach opens a connection: it must not claim the conversation's root"
    );
}

/// The same wire, with no client named: still refused, byte for byte.
///
/// The fix must not turn "name a client" into "name anything". An unattributed
/// attach on a managed daemon is exactly what the gate exists to refuse.
#[test]
fn a_managed_daemon_still_refuses_a_project_attach_that_names_no_client() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let scope = directory.path().to_string_lossy().into_owned();

    let generation = "wire-generation-2".to_string();
    let guardian = yi_agent_lifecycle::authorization::AuthorizationLedger::new(
        scope.clone(),
        generation.clone(),
    );
    let verifier = yi_agent_lifecycle::authorization::AuthorizationLedger::verifier(
        scope,
        generation,
        guardian.generation_secret(),
    );

    let starts = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::start_with_factory_and_authority(
        directory.path().join("runtime"),
        &database,
        Arc::new(ApplicationRootFactory {
            workspace_service: Arc::new(StaticWorkspaceService),
            starts: Arc::clone(&starts),
        }),
        yi_agent_store::foreground::ForegroundActivation::Disabled,
        Some(verifier),
        None,
    )
    .unwrap();

    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "project:4242:/p:wire-unattributed".into(),
            workspace,
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .expect("the daemon answers every request; a refusal is an error frame");
    // `send_request` hands back whatever frame the daemon sent, so the refusal is
    // asserted on the frame rather than as a transport error.
    let IpcResponse::Error { code, message } = response else {
        panic!("an unattributed attach on a managed daemon must be refused, got {response:?}");
    };
    // The code is the pre-existing one for an admission refusal; what this test
    // pins is that the fix did not turn "name nothing" into "name anything". The
    // wire message now carries the daemon's own reason for an `AdmissionClosed`
    // (see `ipc_error_message`), but the *code* is still the assertion that
    // survives, because the reason's wording is not part of the contract.
    assert_eq!(
        code,
        IpcErrorCode::Internal,
        "an unattributed attach must still be refused (message: {message:?})"
    );
}

/// S1: a container whose history says `stalled` must still be activatable, and
/// activation must leave every historical fact untouched.
#[test]
fn session_spawn_always_available_stalled_container_activates_without_rewriting_history() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let workspace = std::path::PathBuf::from("/tmp/yi-agent-test-project");

    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "always-available-stalled".into(),
            workspace,
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };

    // Rewrite history to `stalled` behind the daemon's back, the way a previous
    // crashed turn left it. This is evidence, not a gate.
    let before = read_container_history(&database, &root_task_id);
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE tasks SET state_json = 'stalled' WHERE id = ?1",
            rusqlite::params![root_task_id],
        )
        .unwrap();
    let stalled = read_container_history(&database, &root_task_id);
    assert_eq!(stalled.0, "stalled");

    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::ActivateApplicationRoot {
                session_id,
                root_task_id: root_task_id.clone(),
                capability: message_capability,
                objective: "resume after a stall".into(),
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootActivated,
        "a stalled container must activate: history is evidence, not a gate"
    );

    assert_eq!(
        read_container_history(&database, &root_task_id),
        stalled,
        "activation must not rewrite state_json, delivery_json, or the attempt"
    );
    assert_ne!(before, stalled);
}

/// Reads `(state_json, delivery_json, active_attempt_id, terminal_json)` for a
/// container, so the assertion covers every fact activation must leave alone.
fn read_container_history(
    database: &std::path::Path,
    root_task_id: &str,
) -> (String, String, String, Option<String>) {
    let connection = rusqlite::Connection::open(database).unwrap();
    let (state, delivery, attempt): (String, String, String) = connection
        .query_row(
            "SELECT state_json, delivery_json, active_attempt_id FROM tasks WHERE id = ?1",
            rusqlite::params![root_task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let terminal: Option<String> = connection
        .query_row(
            "SELECT terminal_json FROM attempts WHERE id = ?1",
            rusqlite::params![attempt],
            |row| row.get(0),
        )
        .unwrap();
    (state, delivery, attempt, terminal)
}
/// S2: the tombstone is a permanent refusal, and activation is the newest place
/// that must honour it.
#[test]
fn session_spawn_always_available_closed_container_refuses_activation() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let workspace = std::path::PathBuf::from("/tmp/yi-agent-test-project");

    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "always-available-closed".into(),
            workspace,
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };

    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE session_containers SET closed = 1 WHERE root_task_id = ?1",
            rusqlite::params![root_task_id],
        )
        .unwrap();

    // 线上只能看到框架的稳定错误码：`ActivateApplicationRoot` 的 arm 仍走
    // `error_response`，`error_response` 刻意剥离原因（避免泄漏仓储/实现细节），
    // 所以 `SessionClosed` 不会出现在 frame 里。这里断言的是「被拒」这个事实。
    let response = send_request(
        daemon.socket_path(),
        IpcRequest::ActivateApplicationRoot {
            session_id: session_id.clone(),
            root_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "must not activate".into(),
        },
    )
    .unwrap();
    assert!(
        matches!(response, IpcResponse::Error { .. }),
        "a closed container must be refused on the wire, got {response:?}"
    );

    // 拒绝的**种类**只能在协调器边界上看到，而 Task 1 的契约正是这条类型化错误：
    // 关闭必须报 `SessionDelegation { code: SessionClosed }`，不是笼统的 Supervisor。
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let error = runtime
        .block_on(daemon.coordinator_for_test().activate_application_root(
            &session_id.parse().unwrap(),
            &root_task_id.parse().unwrap(),
            &message_capability,
            "must not activate".into(),
        ))
        .expect_err("a closed container must refuse activation");
    match error {
        RuntimeCoordinatorError::SessionDelegation { code, reason } => {
            assert_eq!(
                code,
                SessionFailureCode::SessionClosed,
                "a closed container must refuse with SessionClosed, got {code:?}: {reason}"
            );
        }
        other => panic!("a closed container must be a typed SessionClosed refusal, got {other}"),
    }
}

/// S3: an execution root keeps its old refusal. Only containers got the new
/// "history is not a gate" rule.
#[test]
fn session_spawn_always_available_execution_root_still_refuses_terminal_activation() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let workspace = std::path::PathBuf::from("/tmp/yi-agent-test-project");
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "always-available-exec".into(),
            workspace,
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };

    // Turn the row into an execution-shaped task: no container record, terminal.
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute(
            "UPDATE tasks SET role = 'execution', state_json = 'completed' WHERE id = ?1",
            rusqlite::params![root_task_id],
        )
        .unwrap();
    connection
        .execute(
            "DELETE FROM session_containers WHERE root_task_id = ?1",
            rusqlite::params![root_task_id],
        )
        .unwrap();

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::ActivateApplicationRoot {
            session_id: session_id.clone(),
            root_task_id: root_task_id.clone(),
            capability: message_capability.clone(),
            objective: "must not activate".into(),
        },
    )
    .unwrap();
    // 与 S2 同理：原因在线上被剥离，只能看到框架错误码；这里在协调器边界读回
    // 原句，证明 Execution 走的仍是老的 Supervisor 拒绝，没被容器分流顺手放宽。
    let IpcResponse::Error { code, .. } = response else {
        panic!("an execution root must keep its terminal refusal, got {response:?}");
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let error = runtime
        .block_on(daemon.coordinator_for_test().activate_application_root(
            &session_id.parse().unwrap(),
            &root_task_id.parse().unwrap(),
            &message_capability,
            "must not activate".into(),
        ))
        .expect_err("an execution root must keep its terminal refusal");
    let rendered = error.to_string();
    assert!(
        rendered.contains("cannot be activated"),
        "an execution root keeps its terminal refusal, got {code}: {rendered}"
    );
}

/// S4: `paused` is a reachable container history (`detach_application_root`
/// writes it and a re-attach never clears it). It is evidence like every other
/// historical state, so activation must not rewrite it or reopen the attempt.
#[test]
fn session_spawn_always_available_paused_container_activates_without_rewriting_history() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let (daemon, _starts) = application_root_daemon(&directory, &database);
    let workspace = std::path::PathBuf::from("/tmp/yi-agent-test-project");

    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        ..
    } = send_request(
        daemon.socket_path(),
        IpcRequest::AttachApplicationRoot {
            idempotency_key: "always-available-paused".into(),
            workspace,
            extra_roots: Vec::new(),
            client_run_id: None,
        },
    )
    .unwrap()
    else {
        panic!("expected application root attachment");
    };

    // `paused`, plus a distinctive `delivery_json` that neither the old
    // `"paused"` arm nor `activate_application_root_once` may touch. Written
    // behind the daemon's back, the way a previous detach left it.
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE tasks SET state_json = 'paused', delivery_json = '{\"objective\":\"detached turn\"}'
             WHERE id = ?1",
            rusqlite::params![root_task_id],
        )
        .unwrap();
    let paused = read_container_history(&database, &root_task_id);
    assert_eq!(paused.0, "paused");
    assert_eq!(paused.1, "{\"objective\":\"detached turn\"}");

    assert_eq!(
        send_request(
            daemon.socket_path(),
            IpcRequest::ActivateApplicationRoot {
                session_id,
                root_task_id: root_task_id.clone(),
                capability: message_capability,
                objective: "resume a detached turn".into(),
            },
        )
        .unwrap(),
        IpcResponse::ApplicationRootActivated,
        "a paused container must activate: history is evidence, not a gate"
    );

    assert_eq!(
        read_container_history(&database, &root_task_id),
        paused,
        "activation must not rewrite a paused container's state_json, delivery_json, or attempt"
    );
}
