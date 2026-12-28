//! Shared test fixtures for `yi-agent-store` integration binaries.
//!
//! `runtime_ipc.rs` and `runtime_coordinator.rs` each compile this module into
//! their own test binary, so helpers one binary does not use would trip
//! `dead_code` under `clippy -D warnings`. The module-level allow mirrors the
//! other crates' `tests/common/mod.rs` convention.
#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;

use futures::future::BoxFuture;
use yi_agent_core::subagent::task::WorkspaceLeaseId;
use yi_agent_core::subagent::worker::{
    WorkerError, WorkerHandle, WorkerRecoveryContext, WorkerStart, WorkerWorkspace,
    WorkerWorkspaceService,
};

/// The recovery context every test factory reports when it has no workspace
/// assignment of its own.
pub fn durable_context() -> WorkerRecoveryContext {
    WorkerRecoveryContext {
        workspace_lease_id: Some("workspace:test".into()),
        worktree_lease: Some("worktree:test".into()),
        checkpoint_json: r#"{"git_head":"test","git_status":""}"#.into(),
        tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
    }
}

/// Trait method body shared by factories whose recovery context is constant.
pub fn recovery_context() -> WorkerRecoveryContext {
    durable_context()
}

/// Trait method body shared by factories that just hand back a fresh handle and
/// let the test drive it.
pub fn start(request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
    Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
}

/// Trait method body shared by factories that expose one service.
pub fn default_workspace_service(
    service: Arc<dyn WorkerWorkspaceService>,
) -> Option<Arc<dyn WorkerWorkspaceService>> {
    Some(service)
}

/// Trait method body for a service that already knows its in-place workspace.
pub fn in_place_workspace(workspace: WorkerWorkspace) -> Result<WorkerWorkspace, WorkerError> {
    Ok(workspace)
}

/// Trait method body for a service that resolves a parent-prepared workdir to
/// the given workspace position.
pub fn workspace_in(
    workspace: WorkerWorkspace,
    workdir: &Path,
) -> Result<WorkerWorkspace, WorkerError> {
    Ok(WorkerWorkspace {
        path: workdir.to_path_buf(),
        ..workspace
    })
}

/// Trait method body for a service whose read-only tasks run in the parent's
/// position when one exists, otherwise at the repository root.
pub fn read_only_workspace(
    repository_root: &Path,
    parent: Option<&WorkerWorkspace>,
) -> Result<WorkerWorkspace, WorkerError> {
    let path = parent
        .map(|workspace| workspace.path.clone())
        .unwrap_or_else(|| repository_root.to_path_buf());
    Ok(WorkerWorkspace {
        lease_id: WorkspaceLeaseId::new(),
        repository_root: repository_root.to_path_buf(),
        path,
        branch: String::new(),
        parent_branch: String::new(),
        base_commit: String::new(),
    })
}
