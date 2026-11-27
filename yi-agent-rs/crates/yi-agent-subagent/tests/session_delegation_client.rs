//! The host client against a real daemon.
//!
//! These are the three facts a host depends on, each of which used to be false:
//!
//! 1. A conversation whose last execution ended in `stalled` can still delegate,
//!    because its container role and its live turn -- not `TaskState` -- decide.
//! 2. A host that survives two turns reuses its binding instead of looking like a
//!    driver replacement every time.
//! 3. A host that lost the reply to its own attach can prove its identity with the
//!    credential it stored *before* the request, and adopt the container instead of
//!    creating a second one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use yi_agent_core::subagent::task::AttemptId;
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, WorkerError, WorkerHandle, WorkerRecoveryContext, WorkerStart,
    WorkerWorkspace, WorkerWorkspaceProvider,
};
use yi_agent_core::{RootSessionId, TaskId};
use yi_agent_lifecycle::foreground::SecretCapability;
use yi_agent_lifecycle::session_delegation::{
    SessionFailureCode, SessionIdentity, SessionRef, session_resume_digest,
};
use yi_agent_store::ipc::{Daemon, IpcRequest, IpcResponse, send_request};
use yi_agent_subagent::binding::{RuntimeBinding, RuntimeHandle};
use yi_agent_subagent::session_delegation::{SessionClientError, SessionHost};
use yi_agent_subagent::session_identity::SessionIdentityStore;
use yi_agent_subagent::thread_root::ThreadRoot;

/// One in-place position: the conversation's own directory, no worktree.
struct InPlace(PathBuf);

impl InPlace {
    fn position(&self) -> WorkerWorkspace {
        WorkerWorkspace {
            lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
            repository_root: self.0.clone(),
            path: self.0.clone(),
            branch: "main".into(),
            parent_branch: String::new(),
            base_commit: "0".repeat(40),
        }
    }
}

impl WorkerWorkspaceProvider for InPlace {
    fn in_place_workspace(
        &self,
        _session: &RootSessionId,
        _task_id: &TaskId,
        _attempt: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(self.position())
    }

    /// A container's children live in the same place in these tests; resolving a
    /// separate worktree would make the fixture do git work for no assertion.
    fn workspace_in(
        &self,
        _task_id: &TaskId,
        _workdir: &Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(self.position())
    }

    fn read_only_workspace(
        &self,
        parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Ok(parent.cloned().unwrap_or_else(|| self.position()))
    }
}

#[derive(Clone)]
struct Fixture {
    workspace: PathBuf,
}

impl AgentWorkerFactory for Fixture {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        WorkerRecoveryContext {
            workspace_lease_id: Some("workspace:session-delegation-test".into()),
            worktree_lease: Some("worktree:session-delegation-test".into()),
            checkpoint_json: "{}".into(),
            tool_state_json: "{}".into(),
        }
    }

    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceProvider>> {
        Some(Arc::new(InPlace(self.workspace.clone())))
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
    }
}

fn daemon_in(directory: &tempfile::TempDir) -> Daemon {
    Daemon::start_with_factory(
        directory.path().join("runtime"),
        directory.path().join("runtime.sqlite"),
        Arc::new(Fixture {
            workspace: directory.path().to_path_buf(),
        }),
    )
    .expect("the daemon starts")
}

/// A conversation root over the daemon's socket.
///
/// The root is constructed with `new` (not `from_handle`) so the client really
/// goes through the wire for its container attach instead of using a pre-attached
/// triple. That is the path a restarted host takes.
fn conversation_root(daemon: &Daemon, workspace: &Path, thread_id: &str) -> Arc<ThreadRoot> {
    ThreadRoot::new(
        RuntimeBinding::fixed(RuntimeHandle {
            socket_path: daemon.socket_path().to_path_buf(),
            workspace_root: workspace.to_path_buf(),
            session_id: String::new(),
            task_id: String::new(),
            capability: String::new(),
        }),
        thread_id,
        workspace.to_path_buf(),
        Vec::new(),
    )
}

fn attach_container(
    root: &Arc<ThreadRoot>,
    secret: &SecretCapability,
    operation_id: &str,
    creation: bool,
) -> yi_agent_subagent::thread_root::SessionContainerAttachment {
    root.attach_session_container(
        &SessionIdentity::Embedded(secret.clone()),
        operation_id,
        creation.then(|| session_resume_digest(secret)),
    )
    .expect("the container attaches")
}

/// A slot already holding one prepared turn, for the tool-set tests.
///
/// `TurnSlot::for_test` is `#[cfg(test)] pub(crate)` inside the crate, so an
/// integration test builds a slot the production way and then seeds it: the
/// prepare callback stays unused because `seed` fills the cell first.
fn slot_with_turn(
    turn: Arc<yi_agent_subagent::session_delegation::SessionTurnClient>,
    execution: yi_agent_lifecycle::foreground::ExecutionIdentity,
    directory: &Path,
) -> Arc<yi_agent_subagent::turn_slot::TurnSlot> {
    let root = ThreadRoot::new(
        RuntimeBinding::fixed(RuntimeHandle {
            socket_path: std::path::PathBuf::from("/nonexistent/yi-agent-slot.sock"),
            workspace_root: directory.to_path_buf(),
            session_id: "slot-seed-session".to_string(),
            task_id: "slot-seed-task".to_string(),
            capability: "slot-seed-capability".to_string(),
        }),
        "slot-seed-thread",
        directory.to_path_buf(),
        Vec::new(),
    );
    let driver = yi_agent_subagent::delegation::ThreadDelegation::for_thread(root, directory);
    let slot = Arc::new(yi_agent_subagent::turn_slot::TurnSlot::new(
        Arc::new(std::sync::Mutex::new(driver)),
        turn.context().turn_id.clone(),
    ));
    slot.seed(yi_agent_subagent::delegation::PreparedTurn::Ready { turn, execution });
    slot
}

/// The whole point: a `stalled` history must not stop a conversation delegating.
///
/// The stored digest is written by the *first* attach, before any reply is read,
/// which is what lets a host that lost the reply come back and adopt the container
/// rather than creating a second one.
#[test]
fn session_delegation_lifecycle_a_container_spawns_through_a_prepared_turn() {
    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let identities = SessionIdentityStore::new(directory.path().join("identities"));
    let secret = identities.load_or_create("thread-delegation").unwrap();
    let root = conversation_root(&daemon, &workspace, "thread-delegation");
    let attachment = attach_container(&root, &secret, "op-attach", true);

    let mut host = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret.clone()),
        None,
        attachment,
    );
    host.prepare("op-prepare").expect("the identity prepares");
    let turn = host.begin_turn("turn-1").expect("turn-1 opens");
    host.register_execution("turn-1")
        .expect("the host registers its turn with the daemon");

    let response = turn
        .send(|handle, turn| IpcRequest::SpawnApplicationChild {
            session_id: handle.session_id.clone(),
            parent_task_id: handle.task_id.clone(),
            capability: handle.capability.clone(),
            objective: "a delegated investigation".into(),
            mode: Some("read_only".into()),
            model: None,
            workdir: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: Some(turn.clone()),
        })
        .expect("the daemon answers");
    match response {
        IpcResponse::TaskSpawned { task_id } => {
            assert!(!task_id.is_empty(), "the child must get an id to wait on")
        }
        other => panic!("a prepared turn must be able to spawn, got {other:?}"),
    }

    host.finish_turn(&turn).expect("turn-1 closes");
    assert!(!host.has_unconfirmed_turn());

    // A closed turn is closed locally too: a tool that outlived the turn cannot
    // borrow a newer one, because it only ever holds this snapshot.
    assert!(matches!(
        turn.send(|handle, turn| IpcRequest::SpawnApplicationChild {
            session_id: handle.session_id.clone(),
            parent_task_id: handle.task_id.clone(),
            capability: handle.capability.clone(),
            objective: "late".into(),
            mode: None,
            model: None,
            workdir: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: Some(turn.clone()),
        }),
        Err(SessionClientError::Rejected(failure))
            if failure.code == SessionFailureCode::StaleTurn
    ));
}

/// A tool call that started under turn A must not be able to act under turn B.
///
/// Two turns of one conversation are sequential, not concurrent, so the daemon
/// replaces A with B. A tool holding A's client has A's secret and nothing else:
/// it cannot see B, and its spawn is refused rather than being upgraded into a
/// write under the newer turn.
#[tokio::test]
async fn session_delegation_lifecycle_delayed_old_tool_cannot_borrow_new_turn() {
    use serde_json::json;
    use yi_agent_core::ToolRegistry;
    use yi_agent_subagent::{CallerContext, register_session_turn_tools};

    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let secret = SecretCapability::new("resume-old-tool");
    let root = conversation_root(&daemon, &workspace, "thread-old-tool");
    let attachment = attach_container(&root, &secret, "op-attach", true);
    let mut host = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret),
        None,
        attachment,
    );
    host.prepare("op-prepare").unwrap();

    // Turn A: the tool set a slow model call would be holding while it thinks.
    let turn_a = Arc::new(host.begin_turn("turn-a").unwrap());
    let execution_a = host.register_execution("turn-a").unwrap();
    let slot_a = slot_with_turn(Arc::clone(&turn_a), execution_a, directory.path());
    let mut tools_a = ToolRegistry::new();
    register_session_turn_tools(
        &mut tools_a,
        Arc::clone(&slot_a),
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            false,
        ),
        None,
        CallerContext::unbound(),
    );

    // A starts one child, then ends.
    let spawn_a = tools_a.get("spawn_agent").expect("A has spawn_agent");
    let spawned = spawn_a
        .call(json!({ "task": "work for turn A", "fork": false }))
        .await;
    assert!(
        !spawned.is_error,
        "turn A must spawn its child, got {spawned:?}"
    );
    let child = match &spawned.content[0] {
        yi_agent_core::ContentBlock::Text(text) => serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .and_then(|value| value["task_id"].as_str().map(str::to_owned))
            .expect("the spawn names the child"),
        other => panic!("a spawn answers with JSON text, got {other:?}"),
    };
    host.finish_turn(&turn_a).unwrap();

    // The spec splits this in two layers, and the old version of this test only
    // exercised the first one by accident.
    //
    // 1) **client 层**：`send_read` 在回合本地关闭之后仍然能发。它在文档里承诺的
    //    就是这一层——读不被“还开着吗”拦住，由 daemon 用秘密重新校验（见
    //    `SessionTurnClient::send_read` 与 `is_issued_session_turn` 的文档）。
    //    `finish_turn` 已经在客户端和服务端两侧都关掉了 turn-a，这里照样要能读。
    let read = turn_a.send_read(|handle, _| IpcRequest::InspectChild {
        session_id: handle.session_id.clone(),
        caller_task_id: handle.task_id.clone(),
        capability: handle.capability.clone(),
        task_id: child.clone(),
    });
    assert!(
        read.is_ok(),
        "a closed turn must still be able to READ its child at the client layer, \
         got {read:?}"
    );

    // 2) **tool 层**：回合真正结束时 slot 会被本地封上（宿主在回合末做的就是
    //    `close_local`），之后**任何**调用只能得到 `StaleTurn`——这是 spec §3.2
    //    的原话。所以下面那个 `inspect_agent` 不再有任何“能读”的例外。
    slot_a.close_local();
    let closed_inspect = tools_a.get("inspect_agent").expect("A has inspect_agent");
    let refused_read = closed_inspect
        .call(json!({ "task_id": child, "include_diff": false }))
        .await;
    assert!(
        refused_read.is_error,
        "a tool whose slot closed must not read, got {refused_read:?}"
    );
    let closed_text = format!("{:?}", refused_read.content);
    assert!(
        closed_text.contains("stale_turn"),
        "a closed slot must answer with `stale_turn`, got {closed_text}"
    );

    // B opens -- and B gets a tool set of its own.
    let turn_b = Arc::new(host.begin_turn("turn-b").unwrap());
    let execution_b = host.register_execution("turn-b").unwrap();
    let mut tools_b = ToolRegistry::new();
    register_session_turn_tools(
        &mut tools_b,
        slot_with_turn(Arc::clone(&turn_b), execution_b, directory.path()),
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            false,
        ),
        None,
        CallerContext::unbound(),
    );

    // The delayed call now lands, through A's tool. It must be refused and must
    // not carry B's secret: nothing in A's tool can name B.
    let old_spawn = tools_a.get("spawn_agent").expect("A has spawn_agent");
    let refusal = old_spawn
        .call(json!({ "task": "too late", "fork": false }))
        .await;
    assert!(
        refusal.is_error,
        "a tool from a finished turn must not spawn, got {refusal:?}"
    );
    // Either layer may speak first -- the local gate knows the turn closed, the
    // daemon knows a newer turn replaced it -- and both are the same fact. What
    // matters is that A's tool cannot write, and that nothing in it could name B.
    let message = format!("{:?}", refusal.content);
    assert!(
        message.contains("turn-a") || message.contains("closed") || message.contains("StaleTurn"),
        "the refusal must be about A's ended turn, got {message}"
    );

    // A newer turn supersedes the older read token, which is allowed: the plan
    // promises reads survive *the turn ending*, not that they survive the next
    // turn. B's tools take over the querying, and B works.
    // B, opened after A, still works -- the refusal was A's, not the session's.
    let fresh_spawn = tools_b.get("spawn_agent").expect("B has spawn_agent");
    let accepted = fresh_spawn
        .call(json!({ "task": "on time", "fork": false }))
        .await;
    assert!(
        !accepted.is_error,
        "the current turn must still be able to spawn, got {accepted:?}"
    );
}

/// A replacement driver takes over silently, and the replaced driver's binding
/// stops being usable the moment the new epoch is committed.
///
/// Two facts have to hold together, and neither is enough alone:
///
/// * The replacement is admitted even though the old driver left an unsettled
///   execution: a crashed frontend must not lock its conversation out forever,
///   and the old execution's stop can never be proven from a later process.
/// * The old driver does **not** get a second life. Its binding names the previous
///   `binding_epoch`, so every control request it sends is refused as
///   `StaleBinding` -- in-process exclusivity survives the silent takeover.
#[test]
fn session_delegation_lifecycle_a_driver_takes_over_silently_and_the_old_binding_is_stale() {
    use yi_agent_lifecycle::foreground::{EvidenceSource, ForegroundFence, RootRef, StopEvidence};

    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let secret = SecretCapability::new("resume-stop-proof");
    let root = conversation_root(&daemon, &workspace, "thread-stop-proof");
    let attachment = attach_container(&root, &secret, "op-attach", true);
    let mut first = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret.clone()),
        None,
        attachment.clone(),
    );
    first.prepare("op-prepare-first").unwrap();
    first.begin_turn("turn-first").unwrap();
    let execution = first
        .register_execution("turn-first")
        .expect("the first driver registers its execution");
    let first_fence = first.binding_fence().expect("a prepared binding");

    // A second host with no stop proof takes over anyway. The daemon clears the
    // replaced driver's unsettled rows inside the same CAS transaction that
    // advances the epoch, so there is nothing left to prove.
    let mut second = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret.clone()),
        None,
        attachment,
    );
    second
        .prepare("op-prepare-second")
        .expect("a replacement must take over even when the old execution is unsettled");
    let second_fence = second.binding_fence().expect("a prepared binding");
    assert!(
        second_fence.binding_epoch > first_fence.binding_epoch,
        "the takeover must advance the binding epoch, got {} -> {}",
        first_fence.binding_epoch,
        second_fence.binding_epoch
    );

    // The superseded driver is not merely "an old epoch": the turn it opens is
    // refused with the one code a client branches on. That refusal is what keeps
    // in-process exclusivity -- two drivers may exist, but only one holds the
    // live binding.
    match first.begin_turn("turn-after-takeover") {
        Ok(_) => panic!("a replaced driver must not open a turn"),
        Err(SessionClientError::Rejected(failure)) => assert_eq!(
            failure.code,
            SessionFailureCode::StaleBinding,
            "a replaced driver must not open a turn, got {failure:?}"
        ),
        Err(other) => panic!("a replaced driver must not open a turn, got {other:?}"),
    }
    // And the proof it would like to file is refused too. The host control stream
    // answers an unrecognised binding with a redacted `conflict` at open
    // (`ipc/daemon.rs`), so the code is not `StaleBinding`; what matters is that a
    // replaced driver cannot retire the new driver's epoch.
    let stale_evidence = StopEvidence {
        evidence_id: "evidence-stale".into(),
        fence: ForegroundFence {
            root: RootRef {
                session_id: first_fence.root.session_id.clone(),
                root_id: first_fence.root.root_id.clone(),
                attempt_id: execution.attempt_id.clone(),
            },
            generation: first_fence.generation.clone(),
            binding_epoch: first_fence.binding_epoch,
            driver_epoch: first_fence.driver_epoch,
        },
        execution: execution.clone(),
        attempt_id: execution.attempt_id.clone(),
        source: EvidenceSource::Host,
        joined: true,
        tools_stopped: true,
        process_identity: None,
    };
    assert!(
        first.record_stopped(stale_evidence).is_err(),
        "a replaced driver must not be able to file a stop proof"
    );

    // The driver that won the epoch is unaffected: it opens a turn and can file
    // the proof for an execution of its own.
    let second_turn = second
        .begin_turn("turn-second")
        .expect("the new driver opens a turn");
    let second_execution = second
        .register_execution("turn-second")
        .expect("the new driver registers its execution");
    second
        .finish_turn(&second_turn)
        .expect("turn-second closes");
    let second_evidence = StopEvidence {
        evidence_id: "evidence-second".into(),
        fence: ForegroundFence {
            root: RootRef {
                session_id: second_fence.root.session_id.clone(),
                root_id: second_fence.root.root_id.clone(),
                attempt_id: second_execution.attempt_id.clone(),
            },
            generation: second_fence.generation.clone(),
            binding_epoch: second_fence.binding_epoch,
            driver_epoch: second_fence.driver_epoch,
        },
        execution: second_execution,
        attempt_id: "attempt-second".into(),
        source: EvidenceSource::Host,
        joined: true,
        tools_stopped: true,
        process_identity: None,
    };
    second
        .record_stopped(second_evidence)
        .expect("the current driver's own proof is recorded");
}

/// The long-lived resume secret must never reach anything the daemon, a log or a
/// fork payload keeps.
///
/// Only its digest belongs on the wire. A copy of the secret inside the runtime
/// database would turn one readable file into a permanent identity for every
/// conversation on this machine.
#[test]
fn session_delegation_lifecycle_resume_secret_never_reaches_durable_state() {
    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let identities = SessionIdentityStore::new(directory.path().join("identities"));
    let secret = identities.load_or_create("thread-no-leak").unwrap();
    let root = conversation_root(&daemon, &workspace, "thread-no-leak");
    let attachment = attach_container(&root, &secret, "op-attach", true);
    let mut host = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret.clone()),
        None,
        attachment,
    );
    host.prepare("op-prepare").unwrap();
    let turn = host.begin_turn("turn-leak").unwrap();
    let response = turn
        .send(|handle, turn| IpcRequest::SpawnApplicationChild {
            session_id: handle.session_id.clone(),
            parent_task_id: handle.task_id.clone(),
            capability: handle.capability.clone(),
            objective: "no secret in the database".into(),
            mode: None,
            model: None,
            workdir: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: Some(turn.clone()),
        })
        .expect("the daemon answers");
    assert!(
        matches!(response, IpcResponse::TaskSpawned { .. }),
        "{response:?}"
    );
    host.finish_turn(&turn).unwrap();

    let needle = secret.expose();
    let credentials = directory.path().join("identities");
    let runtime_database = directory.path().join("runtime.sqlite");
    drop(daemon);

    // Every file the run produced, at any depth: the runtime database and its
    // WAL/SHM siblings, thread JSONL, fork payloads, logs. The private
    // credential directory is the one place the secret is meant to live, so it is
    // the only exemption.
    let mut scanned = 0usize;
    let mut saw_database = false;
    let mut pending = vec![directory.path().to_path_buf()];
    while let Some(directory_path) = pending.pop() {
        for entry in std::fs::read_dir(&directory_path).unwrap().flatten() {
            let path = entry.path();
            if path == credentials {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                // Sockets and other non-regular entries hold no payload.
                continue;
            };
            scanned += 1;
            saw_database |= path == runtime_database;
            assert!(
                !bytes
                    .windows(needle.len())
                    .any(|window| window == needle.as_bytes()),
                "the resume secret leaked into {}",
                path.display()
            );
        }
    }
    // Without these two the loop above could pass having read nothing at all,
    // which is the usual way a "no leak" test silently stops testing.
    assert!(saw_database, "the scan must have read the runtime database");
    // The runtime leaves a socket and a lock file behind too; only the database
    // has a payload once the daemon closed it, so one file is the whole scan.
    assert!(scanned >= 1, "the scan read nothing at all");
    // The digest really is in there, so the absence of the secret is a property
    // of what the daemon stores, not of an empty database.
    let digest = yi_agent_lifecycle::session_delegation::session_resume_digest(&secret);
    let database = std::fs::read(&runtime_database).unwrap();
    assert!(
        database
            .windows(digest.len())
            .any(|window| window == digest.as_bytes()),
        "the daemon must record the resume digest"
    );
    assert_ne!(digest, needle, "the digest is not the secret");
}

/// The daemon's own view of a late write: a replaced turn is refused even if it
/// arrives on the wire, so the local gate is not the only protection.
#[test]
fn session_delegation_lifecycle_a_superseded_turn_cannot_spawn() {
    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let secret = SecretCapability::new("resume-superseded");
    let root = conversation_root(&daemon, &workspace, "thread-superseded");
    let attachment = attach_container(&root, &secret, "op-attach", true);
    let mut host = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret),
        None,
        attachment,
    );
    host.prepare("op-prepare").unwrap();
    let stale = host.begin_turn("turn-1").unwrap();
    let live = host.begin_turn("turn-2").unwrap();
    // `turn-1` is opened on the same host from outside `begin_turn`'s unclosed
    // guard only by a second host in production; here the daemon's own rule is
    // what the assertion is about, so send the stale turn straight to the wire.
    stale.close_locally();
    // A real old tool holds *its own* turn secret, so that is what it presents.
    // Presenting the newer turn's secret instead would be a different bug (a tool
    // that somehow learned a capability it was never handed).
    let response = send_request(
        stale.socket_path(),
        IpcRequest::SpawnApplicationChild {
            session_id: live.handle().session_id,
            parent_task_id: live.handle().task_id,
            capability: stale.context().capability.expose().to_string(),
            objective: "from a superseded turn".into(),
            mode: None,
            model: None,
            workdir: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: Some(stale.context().clone()),
        },
    )
    .expect("the socket answers");
    match response {
        IpcResponse::SessionDelegationRejected { failure } => {
            assert_eq!(failure.code, SessionFailureCode::StaleTurn, "{failure:?}")
        }
        IpcResponse::TaskSpawned { .. } => {
            panic!("a superseded turn must not spawn after a newer one opened")
        }
        other => panic!("unexpected response {other:?}"),
    }
}

/// Two turns on one host: the binding is reused, the turns differ.
///
/// Bumping the binding epoch per turn would look like a driver replacement every
/// time and demand a stop proof that has nothing to prove.
#[test]
fn session_delegation_lifecycle_prepare_reuses_live_binding() {
    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let secret = SecretCapability::new("resume-reuse");
    let root = conversation_root(&daemon, &workspace, "thread-reuse");
    let attachment = attach_container(&root, &secret, "op-attach", true);
    let mut host = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret),
        None,
        attachment,
    );
    host.prepare("op-prepare-1").expect("the first prepare");

    let first = host.begin_turn("turn-a").expect("turn-a opens");
    let first_fence = first.context().fence.clone();
    host.finish_turn(&first).expect("turn-a closes");

    let second = host.begin_turn("turn-b").expect("turn-b opens");
    let second_fence = second.context().fence.clone();
    host.finish_turn(&second).expect("turn-b closes");

    assert_eq!(
        first_fence, second_fence,
        "a live owner in the same generation reuses its binding instead of bumping it"
    );
    assert_ne!(
        first.context().turn_id,
        second.context().turn_id,
        "each run still gets its own turn"
    );
    assert_ne!(
        first.context().capability,
        second.context().capability,
        "a turn secret must not be reusable across turns"
    );
}

/// A tool holds a turn secret, never the binding. Presenting the turn secret as a
/// binding must be refused, or a model could register executions and retire them
/// on behalf of the host it runs under.
#[test]
fn session_delegation_lifecycle_a_turn_secret_cannot_open_host_control() {
    use yi_agent_lifecycle::session_delegation::SessionBinding;
    use yi_agent_store::ipc::{PROTOCOL_VERSION, RequestEnvelope, ResponseEnvelope};

    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let secret = SecretCapability::new("resume-turn-control");
    let root = conversation_root(&daemon, &workspace, "thread-turn-control");
    let attachment = attach_container(&root, &secret, "op-attach", true);
    let mut host = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret),
        None,
        attachment,
    );
    host.prepare("op-prepare").unwrap();
    let turn = host.begin_turn("turn-control").unwrap();

    // A forged binding: the turn's own fence and secret, presented as if it were
    // the host binding. Everything matches except the capability.
    let forged = SessionBinding {
        fence: turn.context().fence.clone(),
        capability: turn.context().capability.clone(),
    };
    let mut stream = std::os::unix::net::UnixStream::connect(daemon.socket_path()).unwrap();
    use std::io::{BufRead, BufReader, Write};
    let request_id = "forged-control".to_string();
    let frame = serde_json::to_vec(&RequestEnvelope {
        protocol_version: PROTOCOL_VERSION,
        request_id: request_id.clone(),
        command: IpcRequest::OpenSessionHostControl { binding: forged },
    })
    .unwrap();
    stream.write_all(&frame).unwrap();
    stream.write_all(b"\n").unwrap();
    stream.flush().unwrap();
    let mut line = String::new();
    BufReader::new(stream.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    let envelope: ResponseEnvelope = serde_json::from_str(&line).unwrap();
    assert_eq!(envelope.request_id, request_id);
    match envelope.result {
        IpcResponse::Error { code, .. } => assert_eq!(
            code,
            yi_agent_store::ipc::IpcErrorCode::AuthorityDenied,
            "a turn secret must be refused by name"
        ),
        other => panic!("a turn secret must not open host control, got {other:?}"),
    }
}

/// A second host that only knows the conversation's thread key cannot get the
/// binding: the resume secret is the identity, not the address.
#[test]
fn session_delegation_lifecycle_resume_secret_is_the_identity() {
    use yi_agent_lifecycle::session_delegation::PrepareSession;

    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let secret = SecretCapability::new("resume-real");
    let root = conversation_root(&daemon, &workspace, "thread-identity");
    let attachment = attach_container(&root, &secret, "op-attach", true);

    let response = send_request(
        daemon.socket_path(),
        IpcRequest::PrepareSessionDelegation {
            request: PrepareSession {
                root: SessionRef {
                    session_id: attachment.session_id.clone(),
                    root_id: attachment.root_id.clone(),
                },
                operation_id: "op-impostor".into(),
                host_run_id: "some-other-process".into(),
                expected_binding_epoch: 0,
                identity: SessionIdentity::Embedded(SecretCapability::new("resume-wrong")),
                current_binding: None,
                replacement_resume_digest: None,
                stopped: Vec::new(),
            },
        },
    )
    .expect("the socket answers");
    match response {
        IpcResponse::SessionDelegationRejected { failure } => assert_eq!(
            failure.code,
            SessionFailureCode::AuthorityDenied,
            "a wrong resume secret must be refused, not silently accepted"
        ),
        other => panic!("a wrong resume secret must not prepare, got {other:?}"),
    }
}

/// The response to a creation attach can be lost; the credential was stored
/// first, so the host can still adopt the same container instead of minting a
/// second one.
#[test]
fn session_delegation_lifecycle_a_lost_attach_reply_is_recovered_by_the_stored_secret() {
    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let identities = SessionIdentityStore::new(directory.path().join("identities"));
    let secret = identities.load_or_create("thread-lost-reply").unwrap();
    let root = conversation_root(&daemon, &workspace, "thread-lost-reply");
    let created = attach_container(&root, &secret, "op-attach", true);

    // A fresh host, as if the process had died after the daemon committed the
    // attach but before the reply reached it. Adoption sends no digest, so it
    // cannot propose a new identity to an existing container.
    let restarted = conversation_root(&daemon, &workspace, "thread-lost-reply");
    let adopted = attach_container(&restarted, &secret, "op-attach-again", false);
    assert_eq!(
        adopted.root_id, created.root_id,
        "a re-attach adopts the same container instead of creating another"
    );

    let mut host = SessionHost::new(restarted, SessionIdentity::Embedded(secret), None, adopted);
    host.prepare("op-prepare-after-lost-reply")
        .expect("the stored credential still proves identity");
    let turn = host.begin_turn("turn-after-restart").expect("a turn opens");
    let response = turn
        .send(|handle, turn| IpcRequest::SpawnApplicationChild {
            session_id: handle.session_id.clone(),
            parent_task_id: handle.task_id.clone(),
            capability: handle.capability.clone(),
            objective: "after a lost attach reply".into(),
            mode: None,
            model: None,
            workdir: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: Some(turn.clone()),
        })
        .expect("the daemon answers");
    assert!(
        matches!(response, IpcResponse::TaskSpawned { .. }),
        "a recovered host must be able to delegate, got {response:?}"
    );
}

/// A frontend restart (daemon still alive): a *new* host, with no in-memory
/// binding, proves the identity from the stored secret and delegates again.
///
/// This is the user-visible promise behind "restart the app and keep working":
/// nothing about the previous host survives except the credential on disk.
#[test]
fn session_delegation_lifecycle_a_new_host_after_a_frontend_restart_delegates() {
    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let identities = SessionIdentityStore::new(directory.path().join("identities"));
    let secret = identities.load_or_create("thread-restart").unwrap();
    let root = conversation_root(&daemon, &workspace, "thread-restart");
    let attachment = attach_container(&root, &secret, "op-attach", true);

    // First host: a full turn that is *proven* stopped, which is what a normal
    // finish does. Its only durable trace is the credential plus a settled row.
    let mut first = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret.clone()),
        None,
        attachment.clone(),
    );
    first.prepare("op-prepare-1").expect("first host prepares");
    let first_turn = first.begin_turn("turn-1").expect("turn-1 opens");
    let execution = first
        .register_execution("turn-1")
        .expect("the first execution is registered");
    let fence = first.binding_fence().expect("a prepared binding");
    first.finish_turn(&first_turn).expect("turn-1 closes");
    assert!(!first.has_unconfirmed_turn());
    first
        .record_stopped(stop_evidence(&fence, &execution))
        .expect("the first execution is retired");

    // Second host: as if the app process had been restarted. It has the same
    // credential and the same container, and nothing else.
    let restarted = conversation_root(&daemon, &workspace, "thread-restart");
    let adopted = attach_container(&restarted, &secret, "op-attach-2", false);
    assert_eq!(
        adopted.root_id, attachment.root_id,
        "a restarted frontend must adopt the same container"
    );

    let mut second = SessionHost::new(restarted, SessionIdentity::Embedded(secret), None, adopted);
    second
        .prepare("op-prepare-2")
        .expect("a proven stop lets a new host prepare");
    let turn = second.begin_turn("turn-2").expect("a turn opens");
    let response = turn
        .send(|handle, turn| IpcRequest::SpawnApplicationChild {
            session_id: handle.session_id.clone(),
            parent_task_id: handle.task_id.clone(),
            capability: handle.capability.clone(),
            objective: "after a frontend restart".into(),
            mode: None,
            model: None,
            workdir: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: Some(turn.clone()),
        })
        .expect("the daemon answers");
    assert!(
        matches!(response, IpcResponse::TaskSpawned { .. }),
        "a restarted frontend must delegate again, got {response:?}"
    );
}

/// A host that died with its turn still open leaves a `starting` row; the next
/// driver is admitted anyway and delegates normally.
///
/// The old execution cannot be *proven* stopped from a later process -- proving it
/// needs a live binding for its fence, and that process is gone. So the fact that
/// it is unproven must not be a lockout: the takeover clears the unsettled row
/// instead of waiting for a proof that can never arrive.
#[test]
fn session_delegation_lifecycle_a_crashed_restart_takes_over_and_delegates() {
    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let identities = SessionIdentityStore::new(directory.path().join("identities"));
    let secret = identities.load_or_create("thread-crashed").unwrap();
    let root = conversation_root(&daemon, &workspace, "thread-crashed");
    let attachment = attach_container(&root, &secret, "op-attach", true);

    // The first host registers its execution and then "dies": no stop proof is
    // ever reported, exactly like a process killed mid-turn.
    let mut first = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret.clone()),
        None,
        attachment.clone(),
    );
    first.prepare("op-prepare-1").expect("first host prepares");
    first.begin_turn("turn-1").expect("turn-1 opens");
    first
        .register_execution("turn-1")
        .expect("the first execution is registered");
    drop(first);

    let restarted = conversation_root(&daemon, &workspace, "thread-crashed");
    let adopted = attach_container(&restarted, &secret, "op-attach-2", false);
    let mut second = SessionHost::new(restarted, SessionIdentity::Embedded(secret), None, adopted);
    second
        .prepare("op-prepare-2")
        .expect("an unproven old execution must not block the next driver");
    let turn = second.begin_turn("turn-2").expect("a turn opens");
    let response = turn
        .send(|handle, turn| IpcRequest::SpawnApplicationChild {
            session_id: handle.session_id.clone(),
            parent_task_id: handle.task_id.clone(),
            capability: handle.capability.clone(),
            objective: "after a crashed frontend".into(),
            mode: None,
            model: None,
            workdir: None,
            thread_id: None,
            sandbox: None,
            fork_token: None,
            session_turn: Some(turn.clone()),
        })
        .expect("the daemon answers");
    assert!(
        matches!(response, IpcResponse::TaskSpawned { .. }),
        "a driver that took over from a crash must delegate again, got {response:?}"
    );
}

/// A stop proof built the way the app-server builds one: host-reported, joined,
/// with the tool groups observed gone.
fn stop_evidence(
    fence: &yi_agent_lifecycle::session_delegation::SessionFence,
    execution: &yi_agent_lifecycle::foreground::ExecutionIdentity,
) -> yi_agent_lifecycle::foreground::StopEvidence {
    yi_agent_lifecycle::foreground::StopEvidence {
        evidence_id: format!("host:{}:{}", execution.execution_id, fence.driver_epoch),
        fence: yi_agent_lifecycle::foreground::ForegroundFence {
            root: yi_agent_lifecycle::foreground::RootRef {
                session_id: fence.root.session_id.clone(),
                root_id: fence.root.root_id.clone(),
                attempt_id: execution.attempt_id.clone(),
            },
            generation: fence.generation.clone(),
            binding_epoch: fence.binding_epoch,
            driver_epoch: fence.driver_epoch,
        },
        execution: execution.clone(),
        attempt_id: execution.attempt_id.clone(),
        source: yi_agent_lifecycle::foreground::EvidenceSource::Host,
        joined: true,
        tools_stopped: true,
        process_identity: None,
    }
}

/// A managed conversation's container attach must present the guardian's
/// capability, not the conversation's stable key.
///
/// A managed daemon resolves an attach key through the guardian's ledger, where the
/// key *is* the `rootcap1:` capability the shell brokered (see
/// `managed_attach_authority`). `thread:<id>` appears nowhere in that ledger, so a
/// container attach that presents it is refused with
/// `no root authorization matches this capability` -- which is exactly what made
/// every delegated turn on a managed runtime fail with
/// `the daemon did not attach a session container`.
///
/// The two halves are asserted separately: without authority the attach must fail
/// closed (never silently fall back to the legacy key), and with it the same
/// conversation must attach.
#[test]
fn session_delegation_lifecycle_a_managed_container_attach_presents_the_brokered_capability() {
    use yi_agent_lifecycle::authorization::{AuthorizationLedger, AuthorizationUpdate};
    use yi_agent_lifecycle::types::LeaseMode;
    use yi_agent_subagent::managed_binding::{ManagedContext, RootAuthorityStore};
    use yi_agent_subagent::thread_root::application_root_key;

    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    // The daemon's half of the handshake: a verifier bound to the generation the
    // daemon actually reports, fed by the guardian's minted authorization.
    let scope = "managed-scope";
    let generation = daemon.coordinator_for_test().generation().to_string();
    let mut guardian = AuthorizationLedger::new(scope, generation.clone());
    let mut verifier =
        AuthorizationLedger::verifier(scope, generation.clone(), guardian.generation_secret());
    let root_id = "5c4a1f0e-2d3b-4a6c-8e7f-90a1b2c3d4e5";
    let authorization = guardian
        .issue("app-run-1", root_id, LeaseMode::Business)
        .expect("a business client is authorizable");
    verifier
        .apply(AuthorizationUpdate::Bind(Box::new(authorization.clone())))
        .expect("the verifier accepts its guardian's binding");
    daemon
        .coordinator_for_test()
        .adopt_managed_authority(verifier)
        .expect("the ledger names this daemon's generation");

    // The sidecar's half: the shell brokered this conversation's authority under the
    // authenticated epoch, keyed by the five-part key the attach path looks up.
    let mut store = RootAuthorityStore::new();
    store
        .bind_epoch(&generation)
        .expect("the handshake fixed an epoch");
    store
        .install_entry(yi_agent_lifecycle::production::RootAuthorityEntry {
            key: yi_agent_lifecycle::production::RootAuthorityKey {
                scope_key: scope.into(),
                generation: generation.clone(),
                client_run_id: "app-run-1".into(),
                thread_key: application_root_key("thread-managed"),
                root_id: root_id.into(),
            },
            capability: SecretCapability::new(authorization.capability.clone()),
        })
        .expect("the entry belongs to this session");
    let context = Arc::new(ManagedContext::new(
        Arc::new(std::sync::Mutex::new(store)),
        scope,
        "app-run-1",
    ));

    let root = ThreadRoot::managed(
        RuntimeBinding::fixed(RuntimeHandle {
            socket_path: daemon.socket_path().to_path_buf(),
            workspace_root: workspace.clone(),
            session_id: String::new(),
            task_id: String::new(),
            capability: String::new(),
        }),
        "thread-managed",
        workspace,
        Vec::new(),
        context,
    );

    let attachment = root
        .attach_session_container(
            &SessionIdentity::Embedded(SecretCapability::new("resume-secret")),
            "op-attach-1",
            None,
        )
        .unwrap_or_else(|error| {
            panic!(
                "a managed container attach must present the brokered capability; \
                 presenting thread:<id> is refused by the ledger: {error:?}"
            )
        });
    assert_eq!(
        attachment.root_id, root_id,
        "the container must be the root the guardian authorized"
    );
}

/// S7: only "provably never reached a daemon" may be retried. A lost reply may
/// already have started a child, so re-sending it would create a second one.
#[test]
fn session_spawn_always_available_only_connect_is_retryable_after_repair() {
    use yi_agent_subagent::session_delegation::SessionClientError;

    assert!(
        SessionClientError::Connect("connection refused".into()).never_reached_a_daemon(),
        "a refused connect wrote nothing, so a repair + one retry is safe"
    );
    assert!(
        !SessionClientError::Transport("the reply was lost".into()).never_reached_a_daemon(),
        "a lost reply may already have been applied: it must never be replayed"
    );
}

/// S6 at the tool layer: once the turn's slot is closed, all five tools refuse.
///
/// 与 `session_delegation_lifecycle_delayed_old_tool_cannot_borrow_new_turn` 里
/// 那半条 client 断言配对：那一半证明“回合结束了，读请求本身还能发出去”（daemon
/// 按秘密判定），这一条证明“回合结束了，工具层面一个都不许再动”（spec §3.2：
/// 回合结束时关闭（本地先封），之后任何调用只能得到 `StaleTurn`）。
///
/// 两边不是矛盾，是两个层次：旧测试以前之所以能断言“已关回合仍可 inspect”，
/// 只是因为它的夹具从没调过 `slot.close_local()`，`acquire()` 一直拿到 Ok。
/// 现在把本地封回合这一步补上，工具面的结论就与 spec 一致了。
#[tokio::test]
async fn session_spawn_always_available_closed_slot_tools_all_report_stale_turn() {
    use serde_json::json;
    use yi_agent_core::ToolRegistry;
    use yi_agent_subagent::{CallerContext, register_session_turn_tools};

    let directory = tempfile::tempdir().unwrap();
    let daemon = daemon_in(&directory);
    let workspace = directory.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();

    let secret = SecretCapability::new("resume-closed-tools");
    let root = conversation_root(&daemon, &workspace, "thread-closed-tools");
    let attachment = attach_container(&root, &secret, "op-attach", true);
    let mut host = SessionHost::new(
        Arc::clone(&root),
        SessionIdentity::Embedded(secret),
        None,
        attachment,
    );
    host.prepare("op-prepare").unwrap();
    let turn = Arc::new(host.begin_turn("turn-1").unwrap());
    let execution = host.register_execution("turn-1").unwrap();
    let slot = slot_with_turn(Arc::clone(&turn), execution, directory.path());

    let mut tools = ToolRegistry::new();
    register_session_turn_tools(
        &mut tools,
        Arc::clone(&slot),
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            false,
        ),
        None,
        CallerContext::unbound(),
    );

    // 回合结束：宿主做的就是这一步，同步、不取锁。
    slot.close_local();

    // 每个工具都给足参数，确保失败来自 `acquire()` 而不是参数校验。
    let calls = [
        ("spawn_agent", json!({ "task": "late", "fork": false })),
        (
            "send_message",
            json!({ "recipient": "11111111-1111-1111-1111-111111111111", "message": "late" }),
        ),
        ("wait_agent", json!({ "mode": "any" })),
        (
            "inspect_agent",
            json!({ "task_id": "11111111-1111-1111-1111-111111111111", "include_diff": false }),
        ),
        (
            "cancel_agent",
            json!({ "task_id": "11111111-1111-1111-1111-111111111111", "recursive": false }),
        ),
    ];
    for (name, args) in calls {
        let tool = tools
            .get(name)
            .unwrap_or_else(|| panic!("{name} must exist"));
        let result = tool.call(args).await;
        assert!(
            result.is_error,
            "{name} must refuse once its slot closed, got {result:?}"
        );
        let text = format!("{:?}", result.content);
        assert!(
            text.contains("stale_turn"),
            "{name} must carry `stale_turn`, got {text}"
        );
    }

    // 反证：同一个 slot 在关闭前是能用的，所以上面失败的不是“工具永远坏”。
    let fresh = tempfile::tempdir().unwrap();
    let fresh_daemon = daemon_in(&fresh);
    let fresh_workspace = fresh.path().join("project");
    std::fs::create_dir_all(&fresh_workspace).unwrap();
    let fresh_secret = SecretCapability::new("resume-open-tools");
    let fresh_root = conversation_root(&fresh_daemon, &fresh_workspace, "thread-open-tools");
    let fresh_attachment = attach_container(&fresh_root, &fresh_secret, "op-attach", true);
    let mut fresh_host = SessionHost::new(
        Arc::clone(&fresh_root),
        SessionIdentity::Embedded(fresh_secret),
        None,
        fresh_attachment,
    );
    fresh_host.prepare("op-prepare").unwrap();
    let fresh_turn = Arc::new(fresh_host.begin_turn("turn-open").unwrap());
    let fresh_execution = fresh_host.register_execution("turn-open").unwrap();
    let mut open_tools = ToolRegistry::new();
    register_session_turn_tools(
        &mut open_tools,
        slot_with_turn(Arc::clone(&fresh_turn), fresh_execution, fresh.path()),
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            false,
        ),
        None,
        CallerContext::unbound(),
    );
    let spawned = open_tools
        .get("spawn_agent")
        .expect("the open turn has spawn_agent")
        .call(json!({ "task": "on time", "fork": false }))
        .await;
    assert!(
        !spawned.is_error,
        "an open slot must still spawn, got {spawned:?}"
    );
}
