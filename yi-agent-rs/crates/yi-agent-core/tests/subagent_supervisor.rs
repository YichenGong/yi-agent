use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use std::time::Duration;

use tracing_subscriber::layer::SubscriberExt as _;
use yi_agent_core::subagent::supervisor::{
    AgentSupervisor, SpawnError, SupervisorError, SupervisorEvent, WorkerStartError,
};
use yi_agent_core::subagent::task::{
    DeliveryReport, InheritedSandbox, PauseReason, RecoveryEvidence, RootSessionId, TaskDepth,
    TaskEvent, TaskId, TaskState,
};
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, SpawnRequest, WorkerError, WorkerHandle, WorkerMailboxItem, WorkerMessage,
    WorkerStart,
};
use yi_agent_core::{ChildWriteMode, ProviderTurnGate, ProviderTurnLease};

#[tokio::test]
async fn child_completion_snapshot_reports_a_childs_delivered_commit() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let factory = HandleCapturingWorkerFactory::default();
    supervisor.start_worker(&factory, &child).await.unwrap();
    let handle = factory.handle.lock().unwrap().as_ref().unwrap().clone();
    // The delivery workspace must match the child task's own workspace.
    let workspace = supervisor
        .task(&child)
        .unwrap()
        .workspace
        .clone()
        .expect("spawned child owns a workspace");
    let delivery = DeliveryReport::coding("deadbeef", "main", workspace, "cargo test -p child");
    handle.report_delivery(delivery);
    supervisor.reconcile_worker_events().unwrap();
    // A delivered child is terminal immediately: no parent review gate stands
    // between the delivery and the completion snapshot.
    let (_, reports) = supervisor.child_completion_snapshot(&root);

    assert_eq!(
        reports[0].delivery.as_deref(),
        Some("deadbeef"),
        "the parent learns the delivered commit"
    );
    assert_eq!(
        reports[0].state, "completed",
        "the delivered child is terminal without any review step"
    );
}

/// A coding child delivers a commit to its parent over the mailbox. If that
/// parent is already terminal (a recovered root is parked in
/// `recovery_required`, which is terminal), the notification has no live
/// audience. Under the cascade design a settled parent must not keep running
/// children at all — any live child is cancelled, and a delivery that has no
/// remaining audience is not kept around. With the review gate gone a delivery
/// lands the child in `Completed` outright, so what this test guards is the
/// weaker but essential invariant that reconciliation never wedges, whether or
/// not the delivery is processed before the cascade lands. Before the fix this
/// `Delivered` event failed, the error aborted the whole reconciliation pass,
/// and the child stayed `running` forever with no completion event.
#[tokio::test]
async fn a_coding_delivery_to_a_terminal_parent_does_not_wedge_reconciliation() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let factory = HandleCapturingWorkerFactory::default();
    supervisor.start_worker(&factory, &child).await.unwrap();
    let handle = factory.handle.lock().unwrap().as_ref().unwrap().clone();
    let workspace = supervisor
        .task(&child)
        .unwrap()
        .workspace
        .clone()
        .expect("spawned child owns a workspace");
    // The parent goes terminal while the child keeps running. A root that was
    // recovered is driven to its terminal state from `running`.
    supervisor.start_task(&root).unwrap();
    supervisor
        .fail_task(&root, "the root's session was recovered")
        .unwrap();
    assert!(
        supervisor.task(&root).unwrap().state().is_terminal(),
        "the fixture needs a terminal parent"
    );

    let delivery = DeliveryReport::coding("deadbeef", "main", workspace, "cargo test -p child");
    handle.report_delivery(delivery);
    let reconciled = supervisor.reconcile_worker_events();

    assert!(
        reconciled.is_ok(),
        "a delivery to a terminal parent must not wedge reconciliation, got {reconciled:?}"
    );
    assert!(
        supervisor.task(&child).unwrap().state().is_terminal(),
        "a child of a settled parent must not keep running, got {:?}",
        supervisor.task(&child).unwrap().state()
    );
}

/// A child cut off at its turn ceiling must reach the parent as an exhausted
/// budget carrying its partial transcript, never as a clean completion: the
/// report is a half-finished sentence, and a parent that merges on sight would
/// treat it as the child's findings.
#[tokio::test]
async fn budget_exhausted_child_reports_exhaustion_with_its_partial_transcript() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let factory = HandleCapturingWorkerFactory::default();
    supervisor.start_worker(&factory, &child).await.unwrap();
    let handle = factory.handle.lock().unwrap().as_ref().unwrap().clone();

    handle.report_budget_exhausted("I got as far as rewriting the lexer");
    supervisor.reconcile_worker_events().unwrap();

    let (_, reports) = supervisor.child_completion_snapshot(&root);
    assert_eq!(
        reports[0].state, "budget_exhausted",
        "the parent must be told the child ran out of turns"
    );
    assert_eq!(
        reports[0].report.as_deref(),
        Some("I got as far as rewriting the lexer"),
        "the partial transcript still reaches the parent"
    );
}

/// B. A delivered child must reach its running parent worker, so the parent
/// learns the commit before choosing its next turn.
#[tokio::test]
async fn a_delivered_child_notifies_the_parent_worker() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let factory = HandleCollectingWorkerFactory::default();
    supervisor.start_worker(&factory, &root).await.unwrap();
    supervisor.start_worker(&factory, &child).await.unwrap();
    let workspace = supervisor
        .task(&child)
        .unwrap()
        .workspace
        .clone()
        .expect("spawned child owns a workspace");
    factory
        .handle_for(&child)
        .expect("child worker was started")
        .report_delivery(DeliveryReport::coding(
            "deadbeef",
            "main",
            workspace,
            "cargo test -p child",
        ));
    supervisor.reconcile_worker_events().unwrap();

    let mut mailbox = factory
        .handle_for(&root)
        .expect("parent worker was started")
        .subscribe_messages();
    let message = direct_message(
        tokio::time::timeout(Duration::from_secs(1), mailbox.recv())
            .await
            .expect("the parent worker must be notified of its child's delivery")
            .expect("the parent mailbox stays open"),
    );
    assert!(
        message.body.contains("deadbeef"),
        "the parent learns the delivered commit, got {:?}",
        message.body
    );
}

#[test]
fn a_caller_only_reaches_its_own_descendants() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let leaf = supervisor.spawn(child.clone()).unwrap();
    let sibling = supervisor.spawn(root.clone()).unwrap();

    assert!(
        supervisor.is_descendant_of(&root, &child),
        "a parent reaches its own child"
    );
    assert!(
        supervisor.is_descendant_of(&root, &leaf),
        "a parent reaches a grandchild"
    );
    assert!(
        supervisor.is_descendant_of(&child, &leaf),
        "an intermediate task reaches its own child"
    );
    assert!(
        !supervisor.is_descendant_of(&child, &sibling),
        "a sibling is not a descendant"
    );
    assert!(
        !supervisor.is_descendant_of(&child, &root),
        "a parent is not a descendant of its child"
    );
    assert!(
        !supervisor.is_descendant_of(&root, &root),
        "a task is not its own descendant"
    );
}

#[test]
fn spawn_enforces_depth_two_and_the_direct_child_limit() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();

    let child = supervisor.spawn(root.clone()).unwrap();
    let leaf = supervisor.spawn(child.clone()).unwrap();
    assert_eq!(supervisor.task(&leaf).unwrap().depth, TaskDepth::Leaf);
    assert!(matches!(
        supervisor.spawn(leaf),
        Err(SpawnError::MaximumDepthReached)
    ));

    let limit = yi_agent_core::subagent::supervisor::MAX_DIRECT_CHILDREN;
    for _ in 1..limit {
        supervisor.spawn(root.clone()).unwrap();
    }
    assert!(matches!(
        supervisor.spawn(root),
        Err(SpawnError::DirectChildLimitReached { limit: reached }) if reached == limit
    ));
}

#[test]
fn terminal_direct_children_do_not_block_future_spawns() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();

    for index in 0..4 {
        let child = supervisor.spawn(root.clone()).unwrap();
        supervisor.start_task(&child).unwrap();
        supervisor
            .fail_task(&child, format!("historical child {index} finished"))
            .unwrap();
    }

    assert!(supervisor.spawn(root).is_ok());
}

#[test]
fn spawning_enqueues_child_and_emits_a_structured_event() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();

    let child = supervisor.spawn(root.clone()).unwrap();

    assert_eq!(supervisor.children_of(&root), std::slice::from_ref(&child));
    assert!(matches!(
        supervisor.events().last(),
        Some(SupervisorEvent::TaskSpawned { parent_id, task_id }) if parent_id == &root && task_id == &child
    ));
}

#[test]
fn spawning_with_an_objective_retains_the_worker_instruction() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();

    let child = supervisor
        .spawn_with_objective(
            root,
            SpawnRequest::new(
                "Audit the scheduler fairness tests".into(),
                ChildWriteMode::ReadOnly,
                None,
            ),
        )
        .unwrap();

    assert_eq!(
        supervisor.objective(&child),
        Some("Audit the scheduler fairness tests")
    );
}

#[test]
fn children_default_to_read_only_and_can_be_spawned_as_coding() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();

    let read_only = supervisor
        .spawn_with_objective(
            root.clone(),
            SpawnRequest::new("audit".into(), ChildWriteMode::ReadOnly, None),
        )
        .unwrap();
    let coding = supervisor
        .spawn_with_objective(
            root.clone(),
            SpawnRequest::new("implement".into(), ChildWriteMode::Coding, None),
        )
        .unwrap();

    assert_eq!(
        supervisor.workspace_mode(&read_only),
        ChildWriteMode::ReadOnly
    );
    assert_eq!(supervisor.workspace_mode(&coding), ChildWriteMode::Coding);
    // Root with no explicit entry defaults to coding.
    assert_eq!(supervisor.workspace_mode(&root), ChildWriteMode::Coding);
}

#[test]
fn unregistered_task_defaults_to_read_only() {
    let supervisor = AgentSupervisor::new(RootSessionId::new());
    assert_eq!(
        supervisor.workspace_mode(&TaskId::new()),
        ChildWriteMode::ReadOnly
    );
}

#[tokio::test]
async fn supervisor_drains_trace_facts_keyed_by_task() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root).unwrap();
    let factory = HandleCapturingWorkerFactory::default();
    supervisor.start_worker(&factory, &child).await.unwrap();
    let handle = factory.handle.lock().unwrap().as_ref().unwrap().clone();

    handle.report_trace(yi_agent_core::subagent::trace::TraceFact::StateNote {
        note: "running".into(),
    });

    let drained = supervisor.take_worker_trace_events();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].0, child);
    assert_eq!(
        drained[0].1,
        yi_agent_core::subagent::trace::TraceFact::StateNote {
            note: "running".into()
        }
    );
    // Draining is destructive: a second call yields nothing.
    assert!(supervisor.take_worker_trace_events().is_empty());
}

struct ImmediateWorkerFactory;

impl AgentWorkerFactory for ImmediateWorkerFactory {
    fn start(
        &self,
        request: WorkerStart,
    ) -> BoxFuture<'static, Result<WorkerHandle, yi_agent_core::subagent::worker::WorkerError>>
    {
        Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
    }
}

#[derive(Clone, Default)]
struct PauseReportingWorkerFactory {
    handle: Arc<Mutex<Option<WorkerHandle>>>,
}

impl AgentWorkerFactory for PauseReportingWorkerFactory {
    fn start(
        &self,
        request: WorkerStart,
    ) -> BoxFuture<'static, Result<WorkerHandle, yi_agent_core::subagent::worker::WorkerError>>
    {
        let handle = WorkerHandle::new(request.cancellation);
        *self.handle.lock().unwrap() = Some(handle.clone());
        Box::pin(async move { Ok(handle) })
    }
}

struct FailingWorkerFactory;

impl AgentWorkerFactory for FailingWorkerFactory {
    fn start(
        &self,
        _request: WorkerStart,
    ) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async { Err(WorkerError::Startup("provider bootstrap failed".into())) })
    }
}

struct ReportingWorkerFactory;

impl AgentWorkerFactory for ReportingWorkerFactory {
    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move {
            let handle = WorkerHandle::new(request.cancellation);
            handle.report_failure("provider stream disconnected");
            Ok(handle)
        })
    }
}

#[derive(Clone, Default)]
struct HandleCapturingWorkerFactory {
    handle: Arc<Mutex<Option<WorkerHandle>>>,
}

#[derive(Default)]
struct HandleCollectingWorkerFactory {
    handles: Arc<Mutex<std::collections::HashMap<TaskId, WorkerHandle>>>,
}

impl HandleCollectingWorkerFactory {
    fn handle_for(&self, task: &TaskId) -> Option<WorkerHandle> {
        self.handles.lock().unwrap().get(task).cloned()
    }
}

impl AgentWorkerFactory for HandleCollectingWorkerFactory {
    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation);
        self.handles
            .lock()
            .unwrap()
            .insert(request.task_id.clone(), handle.clone());
        Box::pin(async move { Ok(handle) })
    }
}

impl AgentWorkerFactory for HandleCapturingWorkerFactory {
    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation);
        *self.handle.lock().unwrap() = Some(handle.clone());
        Box::pin(async move { Ok(handle) })
    }
}

#[derive(Clone)]
struct InboxWorkerFactory {
    handle: Arc<Mutex<Option<WorkerHandle>>>,
}

#[derive(Clone)]
struct CapabilityWorkerFactory {
    start: Arc<Mutex<Option<WorkerStart>>>,
}

#[derive(Default)]
struct GateObservingWorkerFactory {
    received_gate: Arc<Mutex<bool>>,
}

struct NoopTurnLease;

struct NoopTurnGate;

impl ProviderTurnGate for NoopTurnGate {
    fn acquire(&self) -> BoxFuture<'static, Result<Box<dyn ProviderTurnLease>, String>> {
        Box::pin(async { Ok(Box::new(NoopTurnLease) as Box<dyn ProviderTurnLease>) })
    }
}

impl AgentWorkerFactory for GateObservingWorkerFactory {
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

impl AgentWorkerFactory for CapabilityWorkerFactory {
    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation.clone());
        *self.start.lock().unwrap() = Some(request);
        Box::pin(async move { Ok(handle) })
    }
}

impl AgentWorkerFactory for InboxWorkerFactory {
    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation);
        for message in request.initial_user_messages {
            handle.deliver_worker_message(message);
        }
        *self.handle.lock().unwrap() = Some(handle.clone());
        Box::pin(async move { Ok(handle) })
    }
}

#[tokio::test]
async fn supervisor_admission_starts_and_cancels_a_owned_worker() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();

    supervisor
        .start_worker(&ImmediateWorkerFactory, &child)
        .await
        .unwrap();
    assert!(supervisor.has_worker(&child));
    let cancellation = supervisor.worker_cancellation(&child).unwrap();
    supervisor.cancel_worker(&child).unwrap();
    assert!(cancellation.is_cancelled());
}

#[tokio::test]
async fn supervisor_passes_a_provider_turn_gate_to_the_factory() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let child = supervisor.spawn(supervisor.root_task_id().clone()).unwrap();
    let factory = GateObservingWorkerFactory::default();

    supervisor
        .start_worker_with_provider_turn_gate(&factory, &child, Some(Arc::new(NoopTurnGate)))
        .await
        .unwrap();

    assert!(*factory.received_gate.lock().unwrap());
}

#[tokio::test]
async fn supervisor_marks_paused_only_after_worker_safe_checkpoint_acknowledgement() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let child = supervisor.spawn(supervisor.root_task_id().clone()).unwrap();
    let factory = PauseReportingWorkerFactory::default();
    supervisor.start_worker(&factory, &child).await.unwrap();
    let cancellation = supervisor.worker_cancellation(&child).unwrap();

    supervisor
        .pause_task(&child, PauseReason("user requested pause".into()))
        .unwrap();
    assert_eq!(
        supervisor.task(&child).unwrap().state(),
        &TaskState::Running
    );
    assert!(supervisor.has_worker(&child));
    assert!(!cancellation.is_cancelled());

    factory
        .handle
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .report_paused();
    assert_eq!(
        supervisor.reconcile_worker_events().unwrap(),
        vec![child.clone()]
    );
    assert!(matches!(
        supervisor.task(&child).unwrap().state(),
        TaskState::Paused(_)
    ));
    assert!(!supervisor.has_worker(&child));

    supervisor.resume_task(&child).unwrap();
    assert_eq!(supervisor.task(&child).unwrap().state(), &TaskState::Queued);
}

#[tokio::test]
async fn worker_message_capability_is_required_and_bound_to_the_started_task() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let factory = CapabilityWorkerFactory {
        start: Arc::new(Mutex::new(None)),
    };

    supervisor.start_worker(&factory, &child).await.unwrap();
    let capability = factory
        .start
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .message_capability
        .clone();

    assert!(
        supervisor
            .send_worker_message(&child, &capability, root.clone(), "continue".into())
            .is_ok()
    );
    assert!(
        supervisor
            .send_worker_message(&child, "forged", root, "continue".into())
            .is_err()
    );
}

#[tokio::test]
async fn queued_user_override_is_delivered_when_its_worker_starts() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let child = supervisor.spawn(supervisor.root_task_id().clone()).unwrap();
    supervisor
        .send_user_override(child.clone(), "explain the blocker first".into())
        .unwrap();
    let handle = Arc::new(Mutex::new(None));
    let factory = InboxWorkerFactory {
        handle: Arc::clone(&handle),
    };

    supervisor.start_worker(&factory, &child).await.unwrap();
    let mut mailbox = handle
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .subscribe_messages();
    let message = direct_message(
        tokio::time::timeout(Duration::from_millis(100), mailbox.recv())
            .await
            .expect("queued user message should reach the worker")
            .expect("worker inbox remains open"),
    );

    assert_eq!(message.body, "explain the blocker first");
}

#[tokio::test]
async fn worker_consumption_acknowledges_a_user_override_only_after_inbox_receipt() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let child = supervisor.spawn(supervisor.root_task_id().clone()).unwrap();
    supervisor
        .send_user_override(child.clone(), "explain the blocker first".into())
        .unwrap();
    let message_id = supervisor.mailbox(&child).unwrap().messages()[0].id.clone();
    let handle = Arc::new(Mutex::new(None));
    let factory = InboxWorkerFactory {
        handle: Arc::clone(&handle),
    };

    supervisor.start_worker(&factory, &child).await.unwrap();
    assert!(supervisor.take_consumed_user_override_ids().is_empty());

    let mut mailbox = handle
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .subscribe_messages();
    let received = direct_message(mailbox.recv().await.unwrap());
    assert_eq!(received.id, message_id);
    assert!(supervisor.take_consumed_user_override_ids().is_empty());

    handle
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .report_message_consumed(received.id);
    supervisor.reconcile_worker_events().unwrap();

    assert_eq!(
        supervisor.take_consumed_user_override_ids(),
        vec![(child, message_id)]
    );
}

#[tokio::test]
async fn worker_consumption_does_not_classify_agent_mail_as_an_external_override() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let handle = Arc::new(Mutex::new(None));
    let factory = InboxWorkerFactory {
        handle: Arc::clone(&handle),
    };
    supervisor.start_worker(&factory, &child).await.unwrap();
    supervisor
        .send_user_message(&root, child.clone(), "report status".into())
        .unwrap();
    let message_id = supervisor.mailbox(&child).unwrap().messages()[0].id.clone();

    handle
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .report_message_consumed(message_id);
    supervisor.reconcile_worker_events().unwrap();

    assert!(supervisor.take_consumed_user_override_ids().is_empty());
}

#[tokio::test]
async fn worker_startup_failure_is_recorded_after_admission_without_a_handle() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let child = supervisor.spawn(supervisor.root_task_id().clone()).unwrap();

    assert!(
        supervisor
            .start_worker(&FailingWorkerFactory, &child)
            .await
            .is_err()
    );

    assert!(!supervisor.has_worker(&child));
    assert!(matches!(
        supervisor.task(&child).unwrap().state(),
        TaskState::Failed(_)
    ));
}

/// A factory start failure on a task with live descendants must hand the
/// cascade victims to the caller. The descendants have already had their
/// workers removed, so no reconcile event can ever report them again: a caller
/// that discards the list strands them mid-flight.
#[tokio::test]
async fn a_factory_start_failure_reports_the_cascaded_descendants_it_cancelled() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let factory = HandleCollectingWorkerFactory::default();
    supervisor.start_worker(&factory, &root).await.unwrap();
    supervisor.start_worker(&factory, &child).await.unwrap();

    // Pause the root, deliver the acknowledgement, then resume: pausing is not
    // terminal, so the live child survives and the root re-enters the factory.
    supervisor
        .pause_task(&root, PauseReason("paused for the test".into()))
        .unwrap();
    factory.handle_for(&root).unwrap().report_paused();
    supervisor.reconcile_worker_events().unwrap();
    assert!(matches!(
        supervisor.task(&root).unwrap().state(),
        TaskState::Paused(_)
    ));
    assert!(
        !supervisor.task(&child).unwrap().state().is_terminal(),
        "the fixture needs a live descendant when the parent re-enters the factory"
    );

    supervisor.resume_task(&root).unwrap();
    let outcome = supervisor.start_worker(&FailingWorkerFactory, &root).await;
    let affected = match outcome {
        Err(WorkerStartError::Factory { affected, .. }) => affected,
        other => panic!("expected a factory failure carrying its cascade, got {other:?}"),
    };
    assert_eq!(affected.first(), Some(&root));
    assert!(
        affected.contains(&child),
        "the factory failure must report the cascaded child so the caller persists it, got {affected:?}"
    );
    assert!(
        supervisor.task(&child).unwrap().state().is_terminal(),
        "the child was cancelled in memory"
    );
    // Even if the cancelled child's worker reports an event, `reconcile` skips it
    // because its in-memory state is already terminal. Nothing downstream will
    // ever report this row again, so the caller must consume `affected` itself.
    factory.handle_for(&child).unwrap().report_cancelled();
    let reconciled = supervisor.reconcile_worker_events().unwrap();
    assert!(
        !reconciled.contains(&child),
        "reconcile must not be expected to report the cascaded child, got {reconciled:?}"
    );
}

#[tokio::test]
async fn supervisor_reduces_worker_failure_events_and_releases_the_handle() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let child = supervisor.spawn(supervisor.root_task_id().clone()).unwrap();
    supervisor
        .start_worker(&ReportingWorkerFactory, &child)
        .await
        .unwrap();

    assert_eq!(
        supervisor.reconcile_worker_events().unwrap(),
        vec![child.clone()]
    );

    assert!(!supervisor.has_worker(&child));
    assert!(matches!(
        supervisor.task(&child).unwrap().state(),
        TaskState::Failed(_)
    ));
}

#[test]
fn terminal_task_cannot_send_a_message_to_its_parent() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    supervisor.start_task(&child).unwrap();
    supervisor.fail_task(&child, "worker stopped").unwrap();

    let result = supervisor.send_user_message(&child, root, "late message".into());

    assert!(result.is_err());
}

#[test]
fn worker_start_carries_inherited_sandbox_from_supervisor() {
    let session = RootSessionId::new();
    let mut supervisor = AgentSupervisor::new_with_objective(session, "root".into());
    let root = supervisor.root_task_id().clone();
    supervisor.set_inherited_sandbox(&root, InheritedSandbox::DangerFullAccess);
    assert_eq!(
        supervisor.inherited_sandbox(&root),
        Some(InheritedSandbox::DangerFullAccess)
    );

    let child = supervisor
        .spawn_with_objective(
            root.clone(),
            SpawnRequest::new("child".into(), ChildWriteMode::Coding, None),
        )
        .expect("child spawns");
    // A child starts with no recorded inheritance; the coordinator seeds it
    // from the persisted task row before the worker starts.
    assert_eq!(supervisor.inherited_sandbox(&child), None);

    // The value flows into the assembled WorkerStart.
    let factory = CapabilityWorkerFactory {
        start: Arc::new(Mutex::new(None)),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        supervisor.start_worker(&factory, &child).await.unwrap();
    });
    assert_eq!(
        factory
            .start
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .inherited_sandbox,
        None
    );

    supervisor.set_inherited_sandbox(&child, InheritedSandbox::DangerFullAccess);
    assert_eq!(
        supervisor.inherited_sandbox(&child),
        Some(InheritedSandbox::DangerFullAccess)
    );
}

#[test]
fn failing_a_parent_cascades_its_live_child_to_terminal() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    supervisor.start_task(&root).unwrap();
    supervisor.start_task(&child).unwrap();

    let affected = supervisor.fail_task(&root, "worker crashed").unwrap();
    assert_eq!(
        affected.first(),
        Some(&root),
        "the failed task itself is always the first affected id"
    );
    assert!(
        affected.contains(&child),
        "the returned id list must carry the cascaded child, got {affected:?}"
    );

    assert!(
        supervisor.task(&child).unwrap().state().is_terminal(),
        "the live child must be cascaded to terminal, got {:?}",
        supervisor.task(&child).unwrap().state()
    );
    assert!(
        matches!(
            supervisor.task(&child).unwrap().state(),
            TaskState::Cancelled(_)
        ),
        "cascade must cancel the child, got {:?}",
        supervisor.task(&child).unwrap().state()
    );
}

#[test]
fn non_recursive_cancel_still_reports_descendants_cascaded_in_memory() {
    // Regression lock for the cascade choke point: cancelling a task with a
    // live grandchild via `cancel_task_tree(&id, /*recursive=*/ false)` reduces
    // only the target, but that reduction settles the target and therefore
    // cascades to its live descendants in memory. Those victims must appear in
    // the returned id list, otherwise the coordinator silently drops them: it
    // only persists and releases leases for ids it is told about.
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let grandchild = supervisor.spawn(child.clone()).unwrap();
    supervisor.start_task(&root).unwrap();
    supervisor.start_task(&child).unwrap();
    supervisor.start_task(&grandchild).unwrap();

    let affected = supervisor.cancel_task_tree(&root, false).unwrap();

    assert!(
        affected.contains(&root),
        "the cancelled target must be reported, got {affected:?}"
    );
    assert!(
        affected.contains(&child),
        "a descendant cascaded in memory must be reported, got {affected:?}"
    );
    assert!(
        affected.contains(&grandchild),
        "a grandchild cascaded in memory must be reported, got {affected:?}"
    );
    assert!(
        matches!(
            supervisor.task(&grandchild).unwrap().state(),
            TaskState::Cancelled(_)
        ),
        "the grandchild must actually be cancelled, got {:?}",
        supervisor.task(&grandchild).unwrap().state()
    );
}

/// Test-time capture of WARN-level log messages emitted while the test's
/// default subscriber is installed. Used to lock the cascade warning behavior.
#[derive(Clone, Default)]
struct CaptureWarns(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureWarns {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        struct V(String);
        impl tracing::field::Visit for V {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut v = V(String::new());
        event.record(&mut v);
        self.0.lock().unwrap().push(v.0);
    }
}

#[tokio::test]
async fn a_completed_parent_with_a_live_child_warns_and_cascades() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let factory = HandleCapturingWorkerFactory::default();
    supervisor.start_worker(&factory, &child).await.unwrap();

    let captured = CaptureWarns::default();
    let subscriber = tracing_subscriber::registry().with(captured.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    // The root completes normally while the child is still running.
    supervisor.start_task(&root).unwrap();
    supervisor
        .reduce_task(
            &root,
            TaskEvent::WorkerCompletedNoChanges {
                attempt_id: supervisor.task(&root).unwrap().active_attempt_id().clone(),
            },
        )
        .unwrap();

    assert!(
        supervisor.task(&child).unwrap().state().is_terminal(),
        "the live child must be cascaded, got {:?}",
        supervisor.task(&child).unwrap().state()
    );
    assert!(
        captured
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.contains("live descendants")),
        "a successful terminal with a live child must warn, got {:?}",
        captured.0.lock().unwrap()
    );
}

#[test]
fn a_recovery_required_parent_does_not_cascade() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    supervisor.start_task(&root).unwrap();
    supervisor.start_task(&child).unwrap();

    let attempt_id = supervisor.task(&root).unwrap().active_attempt_id().clone();
    supervisor
        .reduce_task(
            &root,
            TaskEvent::RuntimeInterrupted {
                attempt_id,
                evidence: RecoveryEvidence("safe checkpoint grace deadline elapsed".into()),
            },
        )
        .unwrap();

    assert!(
        matches!(
            supervisor.task(&root).unwrap().state(),
            TaskState::RecoveryRequired(_)
        ),
        "fixture requires a recovery-required root, got {:?}",
        supervisor.task(&root).unwrap().state()
    );
    assert!(
        !supervisor.task(&child).unwrap().state().is_terminal(),
        "recovery-required must not cascade, got {:?}",
        supervisor.task(&child).unwrap().state()
    );
}

/// Dropping the parent-review gate closes the old spec §5 risk at the source: a
/// child that delivers is `Completed` (terminal) the moment the delivery lands,
/// so it can no longer sit in a non-terminal review wait holding a worktree
/// lease and concurrency slot. What still matters is the follow-on invariant —
/// a settling parent must leave the child's terminal outcome alone rather than
/// re-cancel and overwrite it. Drive the exact order: the child delivers first,
/// the parent settles second.
#[tokio::test]
async fn a_parent_that_settles_leaves_a_completed_child_terminal() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let factory = HandleCapturingWorkerFactory::default();
    supervisor.start_worker(&factory, &child).await.unwrap();
    let handle = factory.handle.lock().unwrap().as_ref().unwrap().clone();
    let workspace = supervisor
        .task(&child)
        .unwrap()
        .workspace
        .clone()
        .expect("spawned child owns a workspace");

    // The child delivers first and lands `Completed` immediately.
    let delivery = DeliveryReport::coding("deadbeef", "main", workspace, "cargo test -p child");
    handle.report_delivery(delivery);
    supervisor.reconcile_worker_events().unwrap();
    assert_eq!(
        supervisor.task(&child).unwrap().state(),
        &TaskState::Completed,
        "fixture requires an already completed child, got {:?}",
        supervisor.task(&child).unwrap().state()
    );

    // The parent settles second.
    supervisor.start_task(&root).unwrap();
    let affected = supervisor.fail_task(&root, "the root crashed").unwrap();

    assert!(
        !affected.contains(&child),
        "a completed child is already settled, so it is not a cascade victim, got {affected:?}"
    );
    assert_eq!(
        supervisor.task(&child).unwrap().state(),
        &TaskState::Completed,
        "a settled parent must not rewrite the completed child's outcome, got {:?}",
        supervisor.task(&child).unwrap().state()
    );
}

#[test]
fn a_configured_direct_child_limit_is_enforced_and_reported() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new()).with_max_direct_children(2);
    let root = supervisor.root_task_id().clone();

    supervisor.spawn(root.clone()).unwrap();
    supervisor.spawn(root.clone()).unwrap();

    assert!(matches!(
        supervisor.spawn(root),
        Err(SpawnError::DirectChildLimitReached { limit: 2 })
    ));
}

/// A lowered limit must stop new children without touching live ones.
///
/// This is the supervisor half of "a settings save applies at the next safe
/// point, never retroactively": shinking capacity can never cancel a running
/// child (its work is already in progress), and raising it must be enough for
/// the very next spawn to succeed — no reconstruction of the supervisor.
#[test]
fn a_live_limit_change_applies_to_the_next_spawn_only() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new()).with_max_direct_children(2);
    let root = supervisor.root_task_id().clone();

    let first = supervisor.spawn(root.clone()).unwrap();
    let second = supervisor.spawn(root.clone()).unwrap();
    assert!(matches!(
        supervisor.spawn(root.clone()),
        Err(SpawnError::DirectChildLimitReached { limit: 2 })
    ));

    // Lower below the number of running children: they survive.
    supervisor.set_max_direct_children(1);
    assert_eq!(supervisor.max_direct_children(), 1);
    for child in [&first, &second] {
        let state = supervisor.task(child).unwrap().state().clone();
        assert!(
            !state.is_terminal(),
            "a lowered limit must not cancel an already admitted child, got {state:?}"
        );
    }
    assert!(matches!(
        supervisor.spawn(root.clone()),
        Err(SpawnError::DirectChildLimitReached { limit: 1 })
    ));

    // Raising it must be visible to the next spawn with no rebuild.
    supervisor.set_max_direct_children(3);
    supervisor
        .spawn(root)
        .expect("a raised limit must admit the next child immediately");
}

/// Drives a task to a settled terminal state through the public reducer.
fn settle_task(supervisor: &mut AgentSupervisor, task: &TaskId, event: TaskEvent) {
    supervisor
        .reduce_task(task, event)
        .unwrap_or_else(|error| panic!("reduce must succeed: {error}"));
}

fn attempt_of(
    supervisor: &AgentSupervisor,
    task: &TaskId,
) -> yi_agent_core::subagent::task::AttemptId {
    supervisor.task(task).unwrap().active_attempt_id().clone()
}

#[test]
fn a_completed_parent_cannot_spawn() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let parent = supervisor.root_task_id().clone();
    supervisor.start_task(&parent).unwrap();
    let attempt = attempt_of(&supervisor, &parent);
    settle_task(
        &mut supervisor,
        &parent,
        TaskEvent::WorkerCompletedNoChanges {
            attempt_id: attempt,
        },
    );
    // WorkerCompletedNoChanges lands on CompletedNoChanges, NOT Completed —
    // verified by running it. Both are Settled, so the label is the other one.
    assert_eq!(
        supervisor.task(&parent).unwrap().state(),
        &TaskState::CompletedNoChanges
    );

    let before = supervisor.children_of(&parent).len();
    let error = supervisor.spawn(parent.clone()).unwrap_err();
    assert_eq!(
        error,
        SpawnError::ParentSettled {
            state: "completed_no_changes"
        }
    );
    assert_eq!(
        supervisor.children_of(&parent).len(),
        before,
        "a refused spawn must not leave half a child behind"
    );
}

#[test]
fn a_failed_parent_cannot_spawn() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let parent = supervisor.root_task_id().clone();
    supervisor.start_task(&parent).unwrap();
    let attempt = attempt_of(&supervisor, &parent);
    settle_task(
        &mut supervisor,
        &parent,
        TaskEvent::WorkerFailed {
            attempt_id: attempt,
            failure: yi_agent_core::subagent::task::TaskFailure::new("boom"),
        },
    );
    assert_eq!(
        supervisor.spawn(parent.clone()).unwrap_err(),
        SpawnError::ParentSettled { state: "failed" }
    );
}

#[test]
fn a_cancelled_parent_cannot_spawn() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let parent = supervisor.root_task_id().clone();
    supervisor.start_task(&parent).unwrap();
    let attempt = attempt_of(&supervisor, &parent);
    settle_task(
        &mut supervisor,
        &parent,
        TaskEvent::CancelRequested {
            attempt_id: attempt,
            reason: yi_agent_core::subagent::task::CancelReason("test".into()),
        },
    );
    assert_eq!(
        supervisor.spawn(parent.clone()).unwrap_err(),
        SpawnError::ParentSettled { state: "cancelled" }
    );
}

#[test]
fn a_recovery_required_parent_can_still_spawn() {
    // The whole reason the gate uses classify_terminal instead of is_terminal:
    // recovery_required is terminal for bookkeeping but is a parked, resumable
    // state, and a resumed parent still needs to spawn.
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let parent = supervisor.root_task_id().clone();
    supervisor.start_task(&parent).unwrap();
    let attempt = attempt_of(&supervisor, &parent);
    settle_task(
        &mut supervisor,
        &parent,
        TaskEvent::RuntimeInterrupted {
            attempt_id: attempt,
            evidence: RecoveryEvidence("interrupted".into()),
        },
    );
    assert!(
        matches!(
            supervisor.task(&parent).unwrap().state(),
            TaskState::RecoveryRequired(_)
        ),
        "precondition: parent must be recovery_required"
    );
    let child = supervisor
        .spawn(parent.clone())
        .expect("a recovery-required parent must still be able to spawn");
    assert_eq!(supervisor.task(&child).unwrap().state(), &TaskState::Queued);
}

#[test]
fn a_running_parent_can_still_spawn() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let parent = supervisor.root_task_id().clone();
    supervisor.start_task(&parent).unwrap();
    supervisor
        .spawn(parent.clone())
        .expect("a running parent must spawn normally");
}

fn direct_message(item: WorkerMailboxItem) -> WorkerMessage {
    match item {
        WorkerMailboxItem::DirectMessage(message) => message,
        other => panic!("expected a direct message, got {other:?}"),
    }
}

/// A system wind-down is a watchdog signal, not agent mail: it reaches the
/// target worker even when the sender/recipient are not adjacent.
#[tokio::test]
async fn send_wind_down_reaches_a_non_adjacent_worker_without_adjacency_checks() {
    let mut supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();
    let child = supervisor.spawn(root.clone()).unwrap();
    let leaf = supervisor.spawn(child.clone()).unwrap();
    let factory = HandleCollectingWorkerFactory::default();
    supervisor.start_worker(&factory, &root).await.unwrap();
    supervisor.start_worker(&factory, &child).await.unwrap();
    supervisor.start_worker(&factory, &leaf).await.unwrap();

    // Root and leaf are not adjacent; `send_message` would refuse this pair.
    supervisor
        .send_wind_down(&leaf, 120, "wrap up now".into())
        .unwrap();
    let mut mailbox = factory
        .handle_for(&leaf)
        .expect("leaf worker was started")
        .subscribe_messages();
    let item = tokio::time::timeout(Duration::from_secs(1), mailbox.recv())
        .await
        .expect("the leaf mailbox must receive the wind-down")
        .expect("the leaf mailbox stays open");
    assert!(
        matches!(
            item,
            WorkerMailboxItem::WindDown {
                remaining_secs: 120,
                ref message,
            } if message == "wrap up now"
        ),
        "unexpected mailbox item: {item:?}"
    );

    // A child is reachable too, and the direct-message channel still carries
    // `DirectMessage` after the enum extension.
    supervisor
        .send_wind_down(&child, 60, "finish the commit".into())
        .unwrap();
    let mut child_mailbox = factory
        .handle_for(&child)
        .expect("child worker was started")
        .subscribe_messages();
    let item = child_mailbox
        .recv()
        .await
        .expect("child mailbox stays open");
    assert!(matches!(
        item,
        WorkerMailboxItem::WindDown {
            remaining_secs: 60,
            ..
        }
    ));

    factory
        .handle_for(&root)
        .expect("root worker was started")
        .deliver_message("plain body");
    let item = factory
        .handle_for(&root)
        .expect("root worker was started")
        .subscribe_messages()
        .recv()
        .await
        .expect("root mailbox stays open");
    assert!(matches!(
        item,
        WorkerMailboxItem::DirectMessage(WorkerMessage { ref body, .. }) if body == "plain body"
    ));
}

#[tokio::test]
async fn send_wind_down_rejects_unknown_tasks_and_tasks_without_a_worker() {
    let supervisor = AgentSupervisor::new(RootSessionId::new());
    let root = supervisor.root_task_id().clone();

    let unknown = TaskId::new();
    assert!(
        matches!(
            supervisor.send_wind_down(&unknown, 60, "wrap up".into()),
            Err(SupervisorError::TaskNotFound(task)) if task == unknown
        ),
        "an unknown task must be reported as TaskNotFound"
    );
    assert!(
        matches!(
            supervisor.send_wind_down(&root, 60, "wrap up".into()),
            Err(SupervisorError::Worker(_))
        ),
        "a task with no worker handle must be reported as Worker(..)"
    );
}
