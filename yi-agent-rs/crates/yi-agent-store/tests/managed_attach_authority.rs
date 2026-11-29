//! The attach gate on a managed daemon.
//!
//! The lifecycle unit tests prove the ledger's own algebra. What they cannot prove
//! is that the coordinator *consults* it: a gate that exists but is never asked is
//! indistinguishable from no gate at all, and the whole point of
//! `RootAuthorization` is that an App attach must not be honoured merely because
//! the caller knew a stable id.
//!
//! So these drive the real `attach_application_root` entry point. The unmanaged
//! case is asserted first and matters just as much: the CLI, the tests, and
//! `daemon serve` have no guardian, and their attach behaviour must not change.

use std::sync::Arc;

use tempfile::TempDir;
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, StopWitness, WorkerError, WorkerHandle, WorkerRecoveryContext, WorkerStart,
    WorkerWorkspace, WorkerWorkspaceProvider,
};
use yi_agent_lifecycle::authorization::{AuthorizationLedger, AuthorizationUpdate};
use yi_agent_lifecycle::types::LeaseMode;
use yi_agent_store::runtime::{RuntimeCoordinator, RuntimeCoordinatorError};

struct JoinedFactory;

/// An application root runs in place, so the runtime refuses to attach without a
/// workspace provider. This one hands back the requested project unchanged: the
/// gate under test is about authority, not about worktree provisioning.
struct InPlaceWorkspaces;

impl WorkerWorkspaceProvider for InPlaceWorkspaces {
    fn in_place_workspace(
        &self,
        root_session_id: &yi_agent_core::subagent::task::RootSessionId,
        task_id: &yi_agent_core::subagent::task::TaskId,
        _attempt_id: &yi_agent_core::subagent::task::AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(workspace_for(
            &root_session_id.to_string(),
            &task_id.to_string(),
        ))
    }

    fn workspace_in(
        &self,
        task_id: &yi_agent_core::subagent::task::TaskId,
        workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        let session = workdir.to_string_lossy().into_owned();
        Ok(workspace_for(&session, &task_id.to_string()))
    }

    fn read_only_workspace(
        &self,
        parent: Option<&WorkerWorkspace>,
        task_id: &yi_agent_core::subagent::task::TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        let mut workspace = match parent {
            Some(parent) => parent.clone(),
            None => workspace_for("read-only", &task_id.to_string()),
        };
        workspace.lease_id = yi_agent_core::subagent::task::WorkspaceLeaseId::new();
        workspace.branch = String::new();
        workspace.parent_branch = String::new();
        workspace.base_commit = String::new();
        Ok(workspace)
    }
}

fn workspace_for(session: &str, task: &str) -> WorkerWorkspace {
    WorkerWorkspace {
        lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
        repository_root: format!("/tmp/repositories/{session}").into(),
        path: format!("/tmp/repositories/{session}/.worktrees/{task}").into(),
        branch: format!("feat/task-{task}"),
        parent_branch: "main".into(),
        base_commit: "fedcba9876543210fedcba9876543210fedcba98".into(),
    }
}

impl AgentWorkerFactory for JoinedFactory {
    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceProvider>> {
        Some(Arc::new(InPlaceWorkspaces))
    }

    fn recovery_context(&self) -> WorkerRecoveryContext {
        Default::default()
    }

    fn start(
        &self,
        request: WorkerStart,
    ) -> futures::future::BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move {
            let (witness, confirmation) = StopWitness::pair();
            witness.mark_joined();
            Ok(WorkerHandle::new(request.cancellation).with_confirmation(confirmation))
        })
    }
}

/// A coordinator over a fresh database, started the way the daemon starts one.
fn coordinator(directory: &TempDir) -> RuntimeCoordinator {
    RuntimeCoordinator::open(
        directory.path().join("runtime.sqlite"),
        Arc::new(JoinedFactory),
    )
    .expect("a fresh database must open")
}

/// The guardian's half of the handshake, pinned to the daemon it will talk to.
///
/// A managed daemon now refuses a ledger whose generation is not its own, so a
/// fixture cannot invent one: the guardian must be told the daemon's generation,
/// which is exactly the value the real bring-up passes down from the guardian's
/// ledger. `verifier` is used on both sides so the secret is the daemon's too.
fn guardian_for(directory: &TempDir, coordinator: &RuntimeCoordinator) -> AuthorizationLedger {
    AuthorizationLedger::new(directory.path().to_string_lossy(), coordinator.generation())
}

fn verifier_for(
    directory: &TempDir,
    coordinator: &RuntimeCoordinator,
    secret: [u8; 32],
) -> AuthorizationLedger {
    AuthorizationLedger::verifier(
        directory.path().to_string_lossy(),
        coordinator.generation(),
        secret,
    )
}

/// A root id shaped like the ones the guardian derives: a canonical UUID.
const ROOT_ID: &str = "f3a91c48-2d6b-4e07-8a15-6c9b0d2e4f71";

fn workspace(directory: &TempDir) -> std::path::PathBuf {
    let project = directory.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    project
}

/// The compatibility contract: a daemon with no guardian admits the same attach it
/// always did, keyed by the caller's own idempotency key.
#[tokio::test]
async fn an_unmanaged_daemon_attaches_with_the_callers_own_key() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    assert!(!coordinator.is_managed());

    let workspace = workspace(&directory);
    let attached = coordinator
        .attach_application_root("project:1234:/p:uuid", &workspace, &[], None)
        .await
        .expect("an unmanaged attach must keep working");
    assert!(!attached.root_task_id.to_string().is_empty());
}

/// A managed daemon refuses an attach whose key the guardian never minted.
///
/// The key here is a plausible-looking application-root id: exactly what an
/// app-server would have sent before this change, and exactly what a caller who
/// guessed a client id would send.
#[tokio::test]
async fn a_managed_daemon_refuses_an_attach_the_guardian_never_authorized() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let ledger = verifier_for(&directory, &coordinator, [3u8; 32]);
    coordinator
        .adopt_managed_authority(ledger)
        .expect("the ledger names this coordinator\'s generation");
    assert!(coordinator.is_managed());

    let error = coordinator
        .attach_application_root("project:1234:/p:uuid", &workspace, &[], None)
        .await
        .expect_err("a managed daemon must not admit an unauthorized attach");
    let rendered = format!("{error}");
    assert!(rendered.contains("authorization"), "{rendered}");
}

/// The case that broke the desktop: a *project* attach on a managed daemon.
///
/// Its key is its own idempotency string, not a capability, so it resolves to
/// nothing -- and refusing it aborted delegation setup before any conversation
/// root could attach, which is why `spawn_agent` never reached the tool list.
/// Naming the App run it speaks for is what the guardian can actually vouch for,
/// so that is what admits it.
#[tokio::test]
async fn a_managed_daemon_admits_a_project_attach_that_names_an_authorized_client() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    // Only the *lease* is announced, never a binding: this is the real order, and
    // the order is the whole point. A desktop registers its business lease as soon
    // as the runtime answers, and the very next thing it does is this project
    // attach. No conversation exists yet, so the guardian has minted no root
    // capability at all -- a gate that read only bindings would refuse every first
    // attach, which is exactly how `spawn_agent` disappeared from the desktop.
    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::ClientLeased {
            client_run_id: "app-run-1".to_string(),
        })
        .expect("the verifier must accept a lease its guardian announced");
    coordinator
        .adopt_managed_authority(daemon)
        .expect("the ledger names this coordinator's generation");

    let attached = coordinator
        .attach_application_root("project:1234:/p:uuid", &workspace, &[], Some("app-run-1"))
        .await
        .expect("a project attach naming a client the guardian leased must be admitted");
    assert_ne!(
        attached.root_task_id.to_string(),
        ROOT_ID,
        "a project attach opens a connection: it must not adopt the root the guardian \
         authorized for a later conversation"
    );
    // Owned by the client it named, so the follow-up conversation attach finds an
    // owner the guardian already vouched for instead of an invented key.
    assert!(
        coordinator
            .authorize_work("app-run-1", &attached.root_task_id.to_string())
            .is_ok(),
        "the project root must be owned by the client it named"
    );
}

/// Naming a client is not how authority is obtained -- the ledger is.
///
/// This used to assert a whitelist: a managed daemon refused a project attach
/// naming a client the guardian had not announced. That gate is gone. The Unix
/// socket is the boundary (a `0o700` directory with a `0o600` node, so a peer that
/// can connect is already the local user), and the whitelist only turned startup
/// races and post-restart reconnects into `AuthorityDenied` loops without adding
/// any security.
///
/// What must still hold is the part the whitelist was standing in for: the
/// connection a project attach opens carries **no** root authority. Naming any id
/// gets you a connection, not a capability, and the guardian's ledger still refuses
/// every invented capability.
#[tokio::test]
async fn a_project_attach_opens_a_connection_but_confers_no_root_authority() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    // A managed daemon that has announced nobody: the connection is still opened,
    // because local trust does not depend on the guardian having spoken yet.
    let ledger = verifier_for(&directory, &coordinator, [3u8; 32]);
    coordinator
        .adopt_managed_authority(ledger)
        .expect("the ledger names this coordinator's generation");

    let attached = coordinator
        .attach_application_root(
            "project:1234:/p:uuid",
            &workspace,
            &[],
            Some("app-run-impostor"),
        )
        .await
        .expect("a local client must be able to open its project connection");

    // The connection is owned by the name it gave, and that name still holds no
    // root: the attach created no authority of its own.
    assert!(
        coordinator
            .authorize_work("app-run-impostor", &attached.root_task_id.to_string())
            .is_ok(),
        "the connection is attributed to the client that named itself"
    );

    // Presenting the client's own name as a *capability* is still refused: a
    // connection is not a root authorization, and only the ledger can mint one.
    let error = coordinator
        .attach_application_root("app-run-impostor", &workspace, &[], None)
        .await
        .expect_err("a client name must not double as a root capability");
    let rendered = format!("{error}");
    assert!(
        rendered.contains("no root authorization"),
        "the refusal must say the capability resolved to nothing: {rendered}"
    );
}

/// A project attach no longer waits for the guardian's lease.
///
/// This used to pin a retry contract: the first attach was refused as
/// `AuthorityDenied` while the lease was still in flight, and the caller had to
/// recognise that and retry. The refusal is gone, so the race it described no
/// longer exists -- the sidecar can attach before the shell's `ClientLeased`
/// lands, which is exactly the ordering the desktop actually produces.
///
/// The half that still matters is asserted here: a later attach from the same
/// client is idempotent, so the late lease does not open a second connection or a
/// second root.
#[tokio::test]
async fn a_project_attach_does_not_wait_for_a_late_lease() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    coordinator
        .adopt_managed_authority(verifier_for(&directory, &coordinator, secret))
        .expect("the ledger names this coordinator's generation");

    // The lease has not been announced yet -- the ordering the desktop produces --
    // and the attach succeeds anyway.
    let first = coordinator
        .attach_application_root(
            "project:1234:/p:uuid",
            &workspace,
            &[],
            Some("app-run-late-lease"),
        )
        .await
        .expect("a local client must not have to wait for the guardian's lease");

    // The lease lands, exactly as `announce_client_lease` pushes it.
    coordinator
        .apply_authority_update(AuthorizationUpdate::ClientLeased {
            client_run_id: "app-run-late-lease".to_string(),
        })
        .expect("the serving daemon must accept the lease its guardian announced");

    // The retry -- the same request, a moment later -- adopts the same root rather
    // than opening a second one.
    let retried = coordinator
        .attach_application_root(
            "project:1234:/p:uuid",
            &workspace,
            &[],
            Some("app-run-late-lease"),
        )
        .await
        .expect("the repeated attach must be admitted");
    assert_eq!(
        retried.root_task_id, first.root_task_id,
        "the stable project key must adopt the existing connection, not open a second"
    );
}

/// The authorized case, end to end: a capability the guardian minted *is* the
/// attach key, and the attach succeeds.
#[tokio::test]
async fn a_managed_daemon_admits_the_capability_its_guardian_minted() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    // The guardian's half, in-process: same secret, same generation.
    let mut guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    // The root id is a daemon task id, which is a UUID: a managed attach now creates
    // exactly the root named here, so a fixture that passed a directory would be
    // asserting an identity the daemon could never create.
    let authorization = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .expect("a business client must be authorizable");

    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(authorization.clone())))
        .expect("the verifier must accept its guardian's binding");
    coordinator
        .adopt_managed_authority(daemon)
        .expect("the ledger names this coordinator\'s generation");

    let attached = coordinator
        .attach_application_root(&authorization.capability, &workspace, &[], None)
        .await
        .expect("an authorized attach must be admitted");
    // The owner is the guardian's client, not the capability: the capability is a
    // secret and must never become the identity the daemon binds a root to.
    assert!(
        coordinator
            .authorize_work("app-run-1", &attached.root_task_id.to_string())
            .is_ok(),
        "the root must be owned by the client the guardian authorized"
    );
    assert!(
        coordinator
            .authorize_work(
                &authorization.capability,
                &attached.root_task_id.to_string()
            )
            .is_err(),
        "the capability must not act as a client id"
    );
}

/// A released client's capability stops working, which is what makes reclamation
/// real: authority must not outlive the lease that justified it.
#[tokio::test]
async fn a_released_client_cannot_attach_with_its_old_capability() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let mut guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let authorization = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .unwrap();
    // A verifier only knows what its guardian tells it, so the binding can be
    // installed; the withdrawal is what has to arrive next. That ordering is also
    // the realistic one: the release happens while the daemon is serving.
    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(authorization.clone())))
        .unwrap();
    coordinator
        .adopt_managed_authority(daemon)
        .expect("the ledger names this coordinator\'s generation");
    coordinator
        .apply_authority_update(AuthorizationUpdate::RevokeClient {
            client_run_id: "app-run-1".to_string(),
        })
        .expect("the release must reach the daemon");

    let error = coordinator
        .attach_application_root(&authorization.capability, &workspace, &[], None)
        .await
        .expect_err("a released client must not attach");
    assert!(format!("{error}").contains("authorization"), "{error}");
}

/// A capability for one project must not attach a different one: the binding names
/// a root, and honouring it elsewhere would put work in the wrong runtime.
#[tokio::test]
async fn a_capability_for_another_project_is_refused() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);
    let elsewhere = directory.path().join("other");
    std::fs::create_dir_all(&elsewhere).unwrap();

    let mut guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let authorization = guardian
        .issue(
            "app-run-1",
            &elsewhere.to_string_lossy(),
            LeaseMode::Business,
        )
        .unwrap();

    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(authorization.clone())))
        .unwrap();
    coordinator
        .adopt_managed_authority(daemon)
        .expect("the ledger names this coordinator\'s generation");

    let error = coordinator
        .attach_application_root(&authorization.capability, &workspace, &[], None)
        .await
        .expect_err("a capability for another root must not attach this one");
    assert!(format!("{error}").contains("names"), "{error}");
}

/// Revocation arrives after the daemon is already serving, so it has to be applied
/// through the live update path rather than only at adoption.
#[tokio::test]
async fn a_revocation_applied_while_serving_takes_effect() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let mut guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let authorization = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .unwrap();

    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(authorization.clone())))
        .unwrap();
    coordinator
        .adopt_managed_authority(daemon)
        .expect("the ledger names this coordinator\'s generation");

    // Authorized now...
    coordinator
        .attach_application_root(&authorization.capability, &workspace, &[], None)
        .await
        .expect("the first attach must be admitted");

    // ...and after the guardian withdraws it, the same key is refused.
    coordinator
        .apply_authority_update(AuthorizationUpdate::RevokeClient {
            client_run_id: "app-run-1".to_string(),
        })
        .expect("a live revocation must apply");
    let error = coordinator
        .attach_application_root(&authorization.capability, &workspace, &[], None)
        .await
        .expect_err("the withdrawn capability must stop working");
    assert!(format!("{error}").contains("authorization"), "{error}");
}

/// A lease opens a connection; it does not authorize a root.
///
/// This is the boundary the `ClientLeased` announcement must not cross. A
/// client with only a lease can perform the project attach (that is what makes
/// `spawn_agent` reachable at all), but it must not be able to attach *as* a
/// conversation root -- and it must not be able to present its own name where the
/// protocol demands a capability. Otherwise announcing leases would be a general
/// root grant wearing a smaller name.
#[tokio::test]
async fn a_lease_opens_a_connection_but_authorizes_no_root() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::ClientLeased {
            client_run_id: "app-run-1".to_string(),
        })
        .unwrap();
    coordinator
        .adopt_managed_authority(daemon)
        .expect("the ledger names this coordinator's generation");

    // The lease client may open a connection...
    coordinator
        .attach_application_root("project:1234:/p:uuid", &workspace, &[], Some("app-run-1"))
        .await
        .expect("a leased client may open the project connection");

    // ...but the project root it got is *not* the conversation root: it was created
    // under a daemon-chosen id, and the client still holds no capability. The
    // guardian's ledger answers "no" for every capability the client could invent,
    // so presenting its own name as one must be refused.
    let error = coordinator
        .attach_application_root("app-run-1", &workspace, &[], None)
        .await
        .expect_err("a lease must not double as a root capability");
    let rendered = format!("{error}");
    assert!(
        rendered.contains("no root authorization"),
        "the refusal must say the capability resolved to nothing: {rendered}"
    );
}

/// Releasing the lease takes the connection permission away with it.
///
/// A project attach is only legitimate while the guardian still vouches for that
/// client. If releasing left it admitted, a departed App could keep opening
/// connections under a lease nobody holds -- and the reclaim that follows would
/// target work it never agreed to supervise.
#[tokio::test]
async fn releasing_the_lease_stops_the_project_attach() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::ClientLeased {
            client_run_id: "app-run-1".to_string(),
        })
        .unwrap();
    coordinator
        .adopt_managed_authority(daemon)
        .expect("the ledger names this coordinator's generation");
    coordinator
        .apply_authority_update(AuthorizationUpdate::RevokeClient {
            client_run_id: "app-run-1".to_string(),
        })
        .expect("the release must reach the daemon");

    let error = coordinator
        .attach_application_root("project:9999:/p:uuid", &workspace, &[], Some("app-run-1"))
        .await
        .expect_err("a released client must not open a new connection");
    assert!(format!("{error}").contains("app-run-1"), "{error}");
}

// ---------------------------------------------------------------------------
// Reconnecting an already authorized root.
//
// A managed capability is minted per (generation, client, root). The root id
// itself is derived from the scope and thread key and therefore survives both a
// client restart and a daemon restart; the capability does not. Keying the
// durable attachment *only* by capability meant the second attach missed the
// first row and tried to create the same root id again.
// ---------------------------------------------------------------------------

/// A second client authorized for the same root inside one generation adopts the
/// existing root instead of creating it again.
#[tokio::test]
async fn a_new_capability_for_the_same_authorized_root_reattaches_it() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let mut guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let first = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .expect("the first client is authorizable");
    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(first.clone())))
        .unwrap();
    coordinator
        .adopt_managed_authority(daemon)
        .expect("the ledger names this coordinator's generation");

    let attached = coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .expect("the first attach is authorized");
    assert_eq!(attached.root_task_id.to_string(), ROOT_ID);

    // The shell reconnects under a new run id. The guardian mints a different
    // capability for the same root; the daemon must recognize the root, not the
    // secret that happens to name it this time.
    let second = guardian
        .issue("app-run-2", ROOT_ID, LeaseMode::Business)
        .expect("a second client may be authorized for the same root");
    assert_ne!(first.capability, second.capability);
    coordinator
        .apply_authority_update(AuthorizationUpdate::Bind(Box::new(second.clone())))
        .expect("the second binding reaches the daemon");

    coordinator
        .attach_application_root(&second.capability, &workspace, &[], None)
        .await
        .expect_err("a capability must not steal a root from its still-open owner");
    coordinator.close_client_admission("app-run-1");
    let reattached = coordinator
        .attach_application_root(&second.capability, &workspace, &[], None)
        .await
        .expect("a new capability may adopt an idle root after its old owner closed");

    assert_eq!(
        reattached.session_id, attached.session_id,
        "the same root must keep its session container"
    );
    assert_eq!(reattached.root_task_id, attached.root_task_id);
    assert!(
        coordinator.authorize_work("app-run-2", ROOT_ID).is_ok(),
        "the reconnecting client must own the root it was authorized for"
    );

    // Reopening the historical root must not reopen the departed client's
    // admission or let its old capability move ownership back again.
    coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .expect_err("the departed client's capability must remain unusable");
    assert!(coordinator.authorize_work("app-run-2", ROOT_ID).is_ok());
}

/// Reopening an idle conversation after its previous App client closed must not
/// leave the stable root permanently unusable within the same daemon generation.
#[tokio::test]
async fn a_new_client_reopens_an_idle_root_after_the_previous_client_closed() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);
    let mut guardian = guardian_for(&directory, &coordinator);
    let first = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .unwrap();
    let mut daemon = verifier_for(&directory, &coordinator, guardian.generation_secret());
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(first.clone())))
        .unwrap();
    coordinator.adopt_managed_authority(daemon).unwrap();
    let attached = coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .unwrap();
    // There are no workers or descendants: this is a closed frontend, not an
    // unsettled tool execution that a new host would be allowed to overwrite.
    coordinator
        .apply_authority_update(AuthorizationUpdate::RevokeClient {
            client_run_id: "app-run-1".into(),
        })
        .unwrap();
    let second = guardian
        .issue("app-run-2", ROOT_ID, LeaseMode::Business)
        .unwrap();
    coordinator
        .apply_authority_update(AuthorizationUpdate::Bind(Box::new(second.clone())))
        .unwrap();
    let reopened = coordinator
        .attach_application_root(&second.capability, &workspace, &[], None)
        .await
        .expect("a newly authorized client must reopen an idle historical root");
    assert_eq!(reopened.session_id, attached.session_id);
    assert!(coordinator.authorize_work("app-run-2", ROOT_ID).is_ok());
    assert!(coordinator.authorize_work("app-run-1", ROOT_ID).is_err());
}

/// A spawn paused before its durable commit must not survive client revocation,
/// and its provisional supervisor entry must not permanently block reconnect.
#[tokio::test]
#[cfg(feature = "foreground-test-support")]
async fn a_revoked_precommit_spawn_is_rejected_then_the_root_can_reconnect() {
    use std::time::Duration;

    let directory = TempDir::new().unwrap();
    let coordinator = Arc::new(coordinator(&directory));
    let workspace = workspace(&directory);
    let mut guardian = guardian_for(&directory, &coordinator);
    let first = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .unwrap();
    let mut daemon = verifier_for(&directory, &coordinator, guardian.generation_secret());
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(first.clone())))
        .unwrap();
    coordinator.adopt_managed_authority(daemon).unwrap();
    let attached = coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .unwrap();
    let barrier = Arc::new(yi_agent_store::foreground::TestBarrier::new());
    coordinator.install_test_barrier("before_admission_commit", barrier.clone());
    let spawning = {
        let coordinator = coordinator.clone();
        let session = attached.session_id.clone();
        let root = attached.root_task_id.clone();
        tokio::spawn(async move { coordinator.spawn_child(&session, &root).await })
    };
    // Shorter than the barrier's own fallback timeout: timeout cannot masquerade
    // as an arrival and silently turn this into a sequential test.
    tokio::time::timeout(Duration::from_secs(2), barrier.wait_arrival())
        .await
        .expect("the old spawn must reach the precommit barrier");
    assert!(!spawning.is_finished());
    coordinator
        .apply_authority_update(AuthorizationUpdate::RevokeClient {
            client_run_id: "app-run-1".into(),
        })
        .unwrap();
    let second = guardian
        .issue("app-run-2", ROOT_ID, LeaseMode::Business)
        .unwrap();
    coordinator
        .apply_authority_update(AuthorizationUpdate::Bind(Box::new(second.clone())))
        .unwrap();
    let pending = coordinator
        .attach_application_root(&second.capability, &workspace, &[], None)
        .await
        .unwrap_err();
    assert!(matches!(
        pending,
        RuntimeCoordinatorError::StopUnproven { .. }
    ));
    barrier.release_shared();
    let result = tokio::time::timeout(Duration::from_secs(3), spawning)
        .await
        .expect("revoked spawn must finish")
        .unwrap();
    assert!(matches!(
        result,
        Err(RuntimeCoordinatorError::AdmissionClosed(_))
    ));
    let reopened = coordinator
        .attach_application_root(&second.capability, &workspace, &[], None)
        .await
        .expect("the rejected provisional spawn must no longer block reconnect");
    assert_eq!(reopened.session_id, attached.session_id);
    assert!(coordinator.authorize_work("app-run-2", ROOT_ID).is_ok());
    assert!(coordinator.authorize_work("app-run-1", ROOT_ID).is_err());
}

/// A closed frontend is not itself proof that its registered child execution
/// settled. Reconnect must leave that tree closed until recovery proves the stop.
#[tokio::test]
async fn a_closed_client_with_an_unsettled_child_cannot_be_replaced() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);
    let mut guardian = guardian_for(&directory, &coordinator);
    let first = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .unwrap();
    let mut daemon = verifier_for(&directory, &coordinator, guardian.generation_secret());
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(first.clone())))
        .unwrap();
    coordinator.adopt_managed_authority(daemon).unwrap();
    let attached = coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .unwrap();
    let child = coordinator
        .spawn_child(&attached.session_id, &attached.root_task_id)
        .await
        .unwrap();
    let release = coordinator.release_owner_and_stop("app-run-1").await;
    assert!(
        matches!(release, Err(RuntimeCoordinatorError::StopUnproven { .. })),
        "cancellation of a parked start is not a stop certificate: {release:?}"
    );
    let second = guardian
        .issue("app-run-2", ROOT_ID, LeaseMode::Business)
        .unwrap();
    coordinator
        .apply_authority_update(AuthorizationUpdate::Bind(Box::new(second.clone())))
        .unwrap();
    let error = coordinator
        .attach_application_root(&second.capability, &workspace, &[], None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RuntimeCoordinatorError::StopUnproven { .. }),
        "{error}"
    );
    assert!(coordinator.authorize_work("app-run-2", ROOT_ID).is_err());
    assert!(
        coordinator
            .authorize_work("app-run-1", &child.to_string())
            .is_err()
    );
}

/// A daemon restart is a new generation. The App presents a capability minted by
/// the new guardian for the same stable root, and the durable attachment from the
/// old generation must be adopted, not duplicated.
#[tokio::test]
async fn a_restarted_daemon_reattaches_the_same_authorized_root() {
    let directory = TempDir::new().unwrap();
    let workspace = workspace(&directory);
    let database = directory.path().join("runtime.sqlite");

    let first_coordinator = coordinator(&directory);
    let mut first_guardian = guardian_for(&directory, &first_coordinator);
    let first_secret = first_guardian.generation_secret();
    let first = first_guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .expect("the first client is authorizable");
    let mut first_daemon = verifier_for(&directory, &first_coordinator, first_secret);
    first_daemon
        .apply(AuthorizationUpdate::Bind(Box::new(first.clone())))
        .unwrap();
    first_coordinator
        .adopt_managed_authority(first_daemon)
        .expect("the ledger names the first generation");

    let attached = first_coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .expect("the first attach is authorized");
    let first_generation = first_coordinator.generation().to_string();
    drop(first_coordinator);

    // A replacement daemon over the same database: different generation, and the
    // previous ledger is gone with the process.
    let restarted = coordinator(&directory);
    assert_ne!(
        first_generation,
        restarted.generation(),
        "reopening the database is a new daemon generation"
    );
    let mut restarted_guardian = guardian_for(&directory, &restarted);
    let secret = restarted_guardian.generation_secret();
    let reconnected = restarted_guardian
        .issue("app-run-restarted", ROOT_ID, LeaseMode::Business)
        .expect("the restarted guardian authorizes the same stable root");
    let mut daemon = verifier_for(&directory, &restarted, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(reconnected.clone())))
        .unwrap();
    restarted
        .adopt_managed_authority(daemon)
        .expect("the ledger names the restarted generation");

    let reattached = restarted
        .attach_application_root(&reconnected.capability, &workspace, &[], None)
        .await
        .expect("a restarted daemon must adopt the root it already has");

    assert_eq!(
        reattached.root_task_id, attached.root_task_id,
        "the stable root id is the identity a reconnect must preserve"
    );
    assert_eq!(
        reattached.session_id, attached.session_id,
        "the restarted daemon must hydrate the original container, not make a new one"
    );
    assert!(
        restarted
            .authorize_work("app-run-restarted", ROOT_ID)
            .is_ok(),
        "the restarted generation must bind the root to the new client"
    );
    // The old generation's capability cannot be replayed on the new daemon: it is
    // not in this ledger, and nothing names a client that would admit it.
    restarted
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .expect_err("a capability from a previous generation must not be replayed");

    assert!(database.exists());
}

/// Restoring a root must not rewrite the properties recorded at creation. The
/// linked roots are the durable half of "same session"; a reconnect that carried
/// none must still start the worker with the original set.
#[tokio::test]
async fn reattaching_an_authorized_root_keeps_its_linked_roots() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);
    let linked = directory.path().join("linked");
    std::fs::create_dir_all(&linked).unwrap();
    let linked_roots = vec![linked.to_string_lossy().into_owned()];

    let mut guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let first = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .unwrap();
    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(first.clone())))
        .unwrap();
    coordinator.adopt_managed_authority(daemon).unwrap();

    let attached = coordinator
        .attach_application_root(&first.capability, &workspace, &linked_roots, None)
        .await
        .expect("the first attach records its linked roots");
    coordinator.close_client_admission("app-run-1");

    let second = guardian
        .issue("app-run-2", ROOT_ID, LeaseMode::Business)
        .unwrap();
    coordinator
        .apply_authority_update(AuthorizationUpdate::Bind(Box::new(second.clone())))
        .unwrap();

    let reattached = coordinator
        .attach_application_root(&second.capability, &workspace, &[], None)
        .await
        .expect("the reconnect must adopt the recorded root");

    let repository = yi_agent_store::repository::RuntimeRepository::open(
        directory.path().join("runtime.sqlite"),
    )
    .unwrap();
    assert_eq!(
        repository
            .task_extra_roots(&reattached.root_task_id)
            .unwrap(),
        linked_roots,
        "a reconnect that carries no roots must not erase the recorded ones"
    );
    assert_eq!(reattached.session_id, attached.session_id);
}

/// A detached root is re-adopted on reconnect, and the durable row is restored
/// through its own key -- the capability that created it is not the key of the
/// row forever.
#[tokio::test]
async fn reattaching_an_authorized_root_restores_its_detached_attachment() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let mut guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let first = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .unwrap();
    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(first.clone())))
        .unwrap();
    coordinator.adopt_managed_authority(daemon).unwrap();

    let attached = coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .expect("the first attach is authorized");
    // Detach authenticates with the capability the daemon issued for this root
    // (`message_capability`), not with the guardian's attach capability: they are
    // different secrets with different lifetimes.
    coordinator
        .detach_application_root(
            &attached.session_id,
            &attached.root_task_id,
            &attached.message_capability,
        )
        .await
        .expect("the App may detach its own root");

    let database = directory.path().join("runtime.sqlite");
    let repository = yi_agent_store::repository::RuntimeRepository::open(&database).unwrap();
    assert_eq!(
        repository
            .application_root_attachment(&first.capability)
            .unwrap()
            .expect("the attachment row survives the detach")
            .state,
        "detached"
    );
    drop(repository);
    coordinator.close_client_admission("app-run-1");

    let second = guardian
        .issue("app-run-2", ROOT_ID, LeaseMode::Business)
        .unwrap();
    coordinator
        .apply_authority_update(AuthorizationUpdate::Bind(Box::new(second.clone())))
        .unwrap();

    coordinator
        .attach_application_root(&second.capability, &workspace, &[], None)
        .await
        .expect("a reconnect must re-adopt a detached root");

    let repository = yi_agent_store::repository::RuntimeRepository::open(&database).unwrap();
    let restored = repository
        .application_root_attachment(&first.capability)
        .unwrap()
        .expect("the row is identified by the key it was created with");
    assert_eq!(
        restored.state, "attached",
        "the reconnect must clear the durable detached state"
    );
}

/// The root is stable, but its project is not negotiable: a capability for this
/// root must not adopt it while pointing at another workspace.
#[tokio::test]
async fn an_authorized_root_cannot_be_reattached_to_another_workspace() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);
    let elsewhere = directory.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();

    let mut guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let first = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .unwrap();
    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(first.clone())))
        .unwrap();
    coordinator.adopt_managed_authority(daemon).unwrap();
    // The project a root belongs to is recorded by the guardian's reservation, not
    // derived from the root id. Without one this test would be asserting only the
    // permissive workspace factory, not the check a real managed attach runs.
    coordinator
        .reserve_foreground_root_for_test(
            ROOT_ID,
            "app-run-1",
            &first.scope_key,
            yi_agent_lifecycle::foreground::RootBindIntent {
                operation_id: "managed-root:thread:workspace".into(),
                thread_key: "thread:workspace".into(),
                workspace: workspace.clone(),
                extra_roots: Vec::new(),
                previous_root_capability: None,
            },
            yi_agent_lifecycle::foreground::RootAuthorityScope::Business,
        )
        .expect("the bridge reserves the root for its project");
    coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .expect("the first attach is authorized");

    let second = guardian
        .issue("app-run-2", ROOT_ID, LeaseMode::Business)
        .unwrap();
    coordinator
        .apply_authority_update(AuthorizationUpdate::Bind(Box::new(second.clone())))
        .unwrap();
    let error = coordinator
        .attach_application_root(&second.capability, &elsewhere, &[], None)
        .await
        .expect_err("a root's project is recorded, not chosen by the reconnect");
    let rendered = format!("{error}");
    assert!(
        rendered.contains("workspace") || rendered.contains("project"),
        "the refusal must name the workspace mismatch: {rendered}"
    );
}

/// A reconnect is not a resurrection: after the guardian withdraws the root, the
/// durable attachment must not be reachable any more.
///
/// This is the dangerous half of "look the row up by root id": the lookup is only
/// correct because it happens *after* the capability is verified. A revoked root's
/// binding is gone, so nothing can resolve to it, and a project attach (which never
/// names a root) must not adopt it either just because the row still exists.
#[tokio::test]
async fn a_revoked_root_cannot_be_reattached() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let mut guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let first = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .unwrap();
    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(first.clone())))
        .unwrap();
    coordinator.adopt_managed_authority(daemon).unwrap();
    let attached = coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .expect("the first attach is authorized");

    coordinator
        .apply_authority_update(AuthorizationUpdate::RevokeRoot {
            root_id: ROOT_ID.to_string(),
        })
        .expect("the guardian may withdraw the root");

    // The capability that named the root is spent.
    let error = coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .expect_err("a revoked root must not reattach");
    assert!(format!("{error}").contains("authorization"), "{error}");

    // A project attach is authorized as a *connection*, not for a root, so it may
    // open one -- but it must open its own, never the revoked conversation root.
    coordinator
        .apply_authority_update(AuthorizationUpdate::ClientLeased {
            client_run_id: "app-run-2".to_string(),
        })
        .expect("the guardian may lease a new client");
    let project = coordinator
        .attach_application_root("project:1234:/p:uuid", &workspace, &[], Some("app-run-2"))
        .await
        .expect("a leased client may open its own connection");
    assert_ne!(
        project.root_task_id, attached.root_task_id,
        "a project attach must not adopt a revoked root through its stable id"
    );
}

/// The durable lookup is reachable only through an authorized capability: naming a
/// stable root id as the key is still the unattributed attach it always was.
#[tokio::test]
async fn a_known_root_id_is_not_an_attach_credential() {
    let directory = TempDir::new().unwrap();
    let coordinator = coordinator(&directory);
    let workspace = workspace(&directory);

    let mut guardian = guardian_for(&directory, &coordinator);
    let secret = guardian.generation_secret();
    let first = guardian
        .issue("app-run-1", ROOT_ID, LeaseMode::Business)
        .unwrap();
    let mut daemon = verifier_for(&directory, &coordinator, secret);
    daemon
        .apply(AuthorizationUpdate::Bind(Box::new(first.clone())))
        .unwrap();
    coordinator.adopt_managed_authority(daemon).unwrap();
    coordinator
        .attach_application_root(&first.capability, &workspace, &[], None)
        .await
        .expect("the first attach is authorized");

    let error = coordinator
        .attach_application_root(ROOT_ID, &workspace, &[], None)
        .await
        .expect_err("a root id must not act as a capability");
    assert!(format!("{error}").contains("authorization"), "{error}");
}
