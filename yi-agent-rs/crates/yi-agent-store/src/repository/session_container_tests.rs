//! Session-container migration and CAS behaviour.
//!
//! The dangerous outcomes are silent ones: a migration that promotes an
//! incoherent attachment, or a CAS retry that turns a lost response into a second
//! grant. Both are pinned here rather than left to a later end-to-end test.

use super::*;
use yi_agent_lifecycle::session_delegation::{SessionFailureCode, SessionRef};

fn seed_legacy_v18(
    repository: &mut RuntimeRepository,
    key: &str,
) -> (RootSessionId, TaskId, AttemptId) {
    let session = RootSessionId::new();
    let root = TaskId::new();
    let attempt = AttemptId::new();
    repository
        .create_task_with_attempt(&root, &session, &attempt, 1, "stalled")
        .unwrap();
    repository
        .record_application_root_attachment(
            key,
            &session,
            &root,
            "old-digest",
            "old-secret",
            "/tmp/workspace",
        )
        .unwrap();
    (session, root, attempt)
}

#[test]
fn session_delegation_lifecycle_migration_preserves_terminal_evidence() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("runtime.sqlite");
    let (session, root, attempt) = {
        let mut repository = RuntimeRepository::open(&path).unwrap();
        let (session, root, attempt) = seed_legacy_v18(&mut repository, "thread:old");
        // Rebuild the exact pre-v19 shape: no role column, no container tables.
        downgrade_to_v18(&mut repository);
        (session, root, attempt)
    };
    for _ in 0..2 {
        let repository = RuntimeRepository::open(&path).unwrap();
        assert_eq!(
            repository.task_role(&root).unwrap(),
            yi_agent_core::subagent::task::TaskRole::SessionContainer
        );
        assert_eq!(
            repository
                .connection
                .query_row(
                    "SELECT state_json FROM tasks WHERE id = ?1",
                    params![root.to_string()],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "stalled"
        );
        assert_eq!(
            repository
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM attempts WHERE task_id = ?1",
                    params![root.to_string()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        let container = repository.session_container(&root).unwrap().unwrap();
        assert!(!container.closed);
        assert_eq!(container.root.session_id, session.to_string());
        assert_eq!(container.binding_epoch, 0);
        assert_eq!(container.driver_epoch, 0);
        assert_eq!(
            repository
                .connection
                .query_row(
                    "SELECT active_attempt_id FROM tasks WHERE id = ?1",
                    params![root.to_string()],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            attempt.to_string()
        );
    }
}

#[test]
fn session_delegation_lifecycle_migration_rejects_corrupt_attachment() {
    let directory = tempfile::tempdir().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();

    // A coherent root, so the test proves valid rows still promote.
    let (_good_session, good_root, _) = seed_legacy_v18(&mut repository, "thread:good");

    // Two thread keys claiming one root.
    let (shared_session, shared_root, _) = seed_legacy_v18(&mut repository, "thread:shared");
    repository
        .record_application_root_attachment(
            "thread:second",
            &shared_session,
            &shared_root,
            "d",
            "s",
            "/tmp/workspace",
        )
        .unwrap();

    // Attachment whose session does not match the task's session.
    let (_, mismatched_root, _) = seed_legacy_v18(&mut repository, "thread:base-mismatch");
    let other_session = RootSessionId::new();
    repository
        .record_application_root_attachment(
            "thread:mismatch",
            &other_session,
            &mismatched_root,
            "d",
            "s",
            "/tmp/workspace",
        )
        .unwrap();

    // Attachment pointing at a child task.
    let (child_session, _, _) = seed_legacy_v18(&mut repository, "thread:child-base");
    let child = TaskId::new();
    let child_attempt = AttemptId::new();
    repository
        .create_child_task_with_attempt(
            &child,
            &child_session,
            &good_root,
            1,
            &child_attempt,
            1,
            "running",
        )
        .unwrap();
    repository
        .record_application_root_attachment(
            "thread:child",
            &child_session,
            &child,
            "d",
            "s",
            "/tmp/workspace",
        )
        .unwrap();

    downgrade_to_v18(&mut repository);
    drop(repository);

    let repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    assert_eq!(
        repository.task_role(&good_root).unwrap(),
        yi_agent_core::subagent::task::TaskRole::SessionContainer
    );
    for (key, root) in [
        ("thread:second", &shared_root),
        ("thread:mismatch", &mismatched_root),
        ("thread:child", &child),
    ] {
        assert!(
            repository.session_migration_error(key).unwrap().is_some(),
            "{key} must be diagnosed, not silently promoted"
        );
        assert_eq!(
            repository.task_role(root).unwrap(),
            yi_agent_core::subagent::task::TaskRole::Execution,
            "{key} must not be promoted"
        );
        assert!(repository.session_container(root).unwrap().is_none());
    }
    // The valid attachment is untouched by its corrupt neighbours.
    assert!(
        repository
            .session_migration_error("thread:good")
            .unwrap()
            .is_none()
    );
}

#[test]
fn session_delegation_lifecycle_binding_cas_and_rollback() {
    let directory = tempfile::tempdir().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let (session, root, _) = seed_legacy_v18(&mut repository, "thread:cas");
    let root_ref = SessionRef {
        session_id: session.to_string(),
        root_id: root.to_string(),
    };
    let commit = SessionBindingCommit {
        root: root_ref.clone(),
        expected_binding_epoch: 0,
        operation_id: "op-1".into(),
        request_digest: "digest-1".into(),
        owner_run_id: "host-run-1".into(),
        generation: "gen-1".into(),
        resume_digest: Some("resume-1".into()),
        consume_legacy_upgrade: false,
    };
    let first = repository.commit_session_binding(&commit).unwrap();
    assert_eq!(first.binding_epoch, 1);
    assert_eq!(first.driver_epoch, 1);
    assert_eq!(first.owner_run_id.as_deref(), Some("host-run-1"));

    // Same operation and digest: original epochs, no extra increment.
    let retry = repository.commit_session_binding(&commit).unwrap();
    assert_eq!(retry.binding_epoch, 1);
    assert_eq!(retry.driver_epoch, 1);

    // Same operation id, different request: refuse rather than mint again.
    let mut conflicting = commit.clone();
    conflicting.request_digest = "digest-2".into();
    match repository.commit_session_binding(&conflicting) {
        Err(RepositoryError::SessionDelegation(failure)) => {
            assert_eq!(failure.code, SessionFailureCode::OwnerConflict)
        }
        other => panic!("expected OwnerConflict, got {other:?}"),
    }

    // A fresh operation against the stale epoch loses the CAS.
    let mut stale = commit.clone();
    stale.operation_id = "op-2".into();
    stale.request_digest = "digest-3".into();
    match repository.commit_session_binding(&stale) {
        Err(RepositoryError::SessionDelegation(failure)) => {
            assert_eq!(failure.code, SessionFailureCode::StaleBinding)
        }
        other => panic!("expected StaleBinding, got {other:?}"),
    }
    assert_eq!(
        repository
            .session_container(&root)
            .unwrap()
            .unwrap()
            .binding_epoch,
        1
    );

    // Close is a tombstone: repeated close is idempotent and stays closed.
    repository.close_session_container(&root).unwrap();
    repository.close_session_container(&root).unwrap();
    assert!(repository.session_container(&root).unwrap().unwrap().closed);
}

/// Registers one unsettled execution row for `root`, as a driver that died.
fn register_unsettled_execution(
    repository: &mut RuntimeRepository,
    root: &TaskId,
    execution_id: &str,
    phase: &str,
) {
    repository
        .register_session_host_execution(&SessionHostExecution {
            execution_id: execution_id.to_string(),
            root_task_id: root.to_string(),
            generation: "gen-1".into(),
            binding_epoch: 1,
            driver_epoch: 1,
            turn_id: "turn-1".into(),
            identity_json: "{}".into(),
            phase: phase.into(),
            evidence_json: None,
            execution_set_version: 0,
        })
        .unwrap();
}

fn unsettled_count(repository: &RuntimeRepository, root: &TaskId) -> i64 {
    repository
        .execute_test_scalar(
            "SELECT COUNT(*) FROM session_host_executions
             WHERE root_task_id = ?1 AND phase IN ('starting','running','unknown')",
            &root.to_string(),
        )
        .unwrap()
}

/// A commit that takes the next epoch is a takeover: the driver it replaced may
/// have left `starting`/`running`/`unknown` rows behind, and they are cleared.
///
/// The rows are deleted rather than faked into `stopped`: a missing proof is not
/// evidence of a live process, and keeping them would refuse every later driver
/// forever. `stopped` rows are history and stay.
#[test]
fn session_delegation_lifecycle_commit_clears_unsettled_rows_on_takeover() {
    let directory = tempfile::tempdir().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let (session, root, _) = seed_legacy_v18(&mut repository, "thread:takeover");
    let root_ref = SessionRef {
        session_id: session.to_string(),
        root_id: root.to_string(),
    };
    let commit = SessionBindingCommit {
        root: root_ref,
        expected_binding_epoch: 0,
        operation_id: "op-first".into(),
        request_digest: "digest-first".into(),
        owner_run_id: "host-run-1".into(),
        generation: "gen-1".into(),
        resume_digest: None,
        consume_legacy_upgrade: false,
    };
    repository.commit_session_binding(&commit).unwrap();

    register_unsettled_execution(&mut repository, &root, "exec-starting", "starting");
    register_unsettled_execution(&mut repository, &root, "exec-running", "running");
    register_unsettled_execution(&mut repository, &root, "exec-unknown", "unknown");
    // A settled row is durable history, not an unsettled leftover.
    repository
        .connection
        .execute(
            "INSERT INTO session_host_executions
                (execution_id, root_task_id, generation, binding_epoch, driver_epoch,
                 turn_id, identity_json, phase, evidence_json, execution_set_version)
             VALUES ('exec-stopped', ?1, 'gen-1', 1, 1, 'turn-1', '{}', 'stopped', '{}', 1)",
            params![root.to_string()],
        )
        .unwrap();
    assert_eq!(unsettled_count(&repository, &root), 3);

    let takeover = SessionBindingCommit {
        expected_binding_epoch: 1,
        operation_id: "op-second".into(),
        request_digest: "digest-second".into(),
        owner_run_id: "host-run-2".into(),
        ..commit
    };
    let record = repository
        .commit_session_binding(&takeover)
        .expect("a takeover must commit without a stop proof");
    assert_eq!(record.binding_epoch, 2);
    assert_eq!(record.driver_epoch, 2);
    assert_eq!(record.owner_run_id.as_deref(), Some("host-run-2"));
    assert_eq!(
        unsettled_count(&repository, &root),
        0,
        "the takeover must clear the previous driver's unsettled rows"
    );
    assert_eq!(
        repository
            .execute_test_scalar(
                "SELECT COUNT(*) FROM session_host_executions
                 WHERE root_task_id = ?1 AND execution_id = 'exec-stopped'",
                &root.to_string(),
            )
            .unwrap(),
        1,
        "a settled row is history and must survive the takeover"
    );
}

/// A commit that loses the CAS must not delete anything.
///
/// The delete sits inside the same transaction, after the epoch check, exactly so
/// a losing `prepare` cannot clear the rows of the driver that is still live.
#[test]
fn session_delegation_lifecycle_lost_cas_keeps_unsettled_rows() {
    let directory = tempfile::tempdir().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let (session, root, _) = seed_legacy_v18(&mut repository, "thread:lost-cas");
    let root_ref = SessionRef {
        session_id: session.to_string(),
        root_id: root.to_string(),
    };
    let commit = SessionBindingCommit {
        root: root_ref,
        expected_binding_epoch: 0,
        operation_id: "op-first".into(),
        request_digest: "digest-first".into(),
        owner_run_id: "host-run-1".into(),
        generation: "gen-1".into(),
        resume_digest: None,
        consume_legacy_upgrade: false,
    };
    repository.commit_session_binding(&commit).unwrap();
    register_unsettled_execution(&mut repository, &root, "exec-live", "running");
    assert_eq!(unsettled_count(&repository, &root), 1);

    // Still decided against epoch 0: this caller lost the CAS.
    let loser = SessionBindingCommit {
        operation_id: "op-loser".into(),
        request_digest: "digest-loser".into(),
        owner_run_id: "host-run-2".into(),
        ..commit
    };
    match repository.commit_session_binding(&loser) {
        Err(RepositoryError::SessionDelegation(failure)) => {
            assert_eq!(failure.code, SessionFailureCode::StaleBinding)
        }
        other => panic!("expected StaleBinding, got {other:?}"),
    }
    assert_eq!(
        unsettled_count(&repository, &root),
        1,
        "a refused CAS must leave the live driver's executions alone"
    );
    assert_eq!(
        repository
            .session_container(&root)
            .unwrap()
            .unwrap()
            .binding_epoch,
        1
    );
}

/// Rebuilds the v18 shape so `open()` really runs the v19 migration.
///
/// Relative to the ceiling (`>= 19`), not just `= 19`: `migrate` gates on
/// `MAX(version)`, so leaving a later row behind would short-circuit and skip
/// v19 entirely — the test would then pass without exercising the upgrade.
fn downgrade_to_v18(repository: &mut RuntimeRepository) {
    repository
        .connection
        .execute_batch(
            "DROP TABLE session_host_executions;
             DROP TABLE session_migration_errors;
             DROP TABLE session_binding_operations;
             DROP TABLE session_containers;
             ALTER TABLE tasks DROP COLUMN role;
             ALTER TABLE tasks DROP COLUMN objective;
             DELETE FROM schema_migrations WHERE version >= 19;",
        )
        .unwrap();
}

#[test]
fn session_delegation_lifecycle_container_is_absent_from_worker_watchdog() {
    let directory = tempfile::tempdir().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let (_session, root, attempt) = seed_legacy_v18(&mut repository, "thread:watchdog");
    // The attachment path already wrote the active attempt's watchdog row; make
    // the task look exactly like a quiet running worker (309s, no progress).
    repository
        .connection
        .execute(
            "UPDATE tasks SET state_json = 'running' WHERE id = ?1",
            params![root.to_string()],
        )
        .unwrap();
    repository
        .connection
        .execute(
            "UPDATE attempt_watchdogs
             SET last_meaningful_at = datetime('now', '-309 seconds'),
                 last_meaningful_event_id = NULL
             WHERE attempt_id = ?1",
            params![attempt.to_string()],
        )
        .unwrap();

    let candidates = repository.active_attempt_watchdogs().unwrap();
    assert!(
        candidates.iter().all(|task| task.task_id != root),
        "a session container must never be a worker-budget candidate"
    );

    // The commit side must reach the same verdict from a stale candidate.
    let outcome = repository
        .record_watchdog_terminal_with_policy(
            &root,
            &attempt,
            WatchdogTerminal::Stalled,
            &WatchdogEvidence {
                last_meaningful_event_id: None,
                last_meaningful_at: chrono::Utc::now(),
                elapsed_secs: 309,
                current_wait: None,
            },
        )
        .unwrap();
    assert!(
        matches!(outcome, WatchdogTerminalOutcome::ForegroundContainer),
        "a stale candidate must not settle the container: {outcome:?}"
    );
    assert_eq!(
        repository
            .connection
            .query_row(
                "SELECT state_json FROM tasks WHERE id = ?1",
                params![root.to_string()],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "running",
        "a refusal must not rewrite the historical row"
    );

    // An execution in the same database is still an ordinary candidate, so the
    // exclusion is about the role and not about the whole table.
    let execution_session = RootSessionId::new();
    let execution = TaskId::new();
    let execution_attempt = AttemptId::new();
    repository
        .create_task_with_attempt(
            &execution,
            &execution_session,
            &execution_attempt,
            1,
            "running",
        )
        .unwrap();
    repository
        .connection
        .execute(
            "UPDATE attempt_watchdogs
             SET last_meaningful_at = datetime('now', '-309 seconds'),
                 last_meaningful_event_id = NULL
             WHERE attempt_id = ?1",
            params![execution_attempt.to_string()],
        )
        .unwrap();
    assert!(
        repository
            .active_attempt_watchdogs()
            .unwrap()
            .iter()
            .any(|task| task.task_id == execution),
        "a running execution must still be a watchdog candidate"
    );
}

/// A stalled container is still an open conversation.
///
/// The bug this pins: `active_only` filtered on `tasks.state_json`, so a
/// conversation whose last attempt ended `stalled` vanished from every "active"
/// list even though its container row was still open. Callers then read that
/// absence as "this session is finished" -- which is how a restarted app decided
/// the kanban session could no longer work. The role, not the historical state,
/// decides whether a container is active.
#[test]
fn session_delegation_lifecycle_a_stalled_container_is_still_active() {
    let directory = tempfile::tempdir().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let (_session, root, _attempt) = seed_legacy_v18(&mut repository, "thread:stalled");
    // The seeded row is already `stalled`; the attachment made it a container,
    // so `active_only` has to surface it anyway.
    assert_eq!(
        repository.task_role(&root).unwrap(),
        TaskRole::SessionContainer
    );

    let active = repository.task_summaries(None, true).unwrap();
    let row = active
        .iter()
        .find(|summary| summary.task_id == root.to_string())
        .expect("an open container must not be hidden by its historical state");
    assert_eq!(row.role, "session_container");
    assert_eq!(row.state, "stalled", "history is reported verbatim");
    assert_eq!(
        row.container_activity, "open",
        "the container row, not the state, says it is usable"
    );
    assert_eq!(
        row.historical_execution_state.as_deref(),
        Some("stalled"),
        "the last attempt state is available, but labelled as history"
    );

    // Closing the container is what removes it -- and only that.
    repository.close_session_container(&root).unwrap();
    let active = repository.task_summaries(None, true).unwrap();
    assert!(
        active
            .iter()
            .all(|summary| summary.task_id != root.to_string()),
        "a closed container is no longer active"
    );
    let all = repository.task_summaries(None, false).unwrap();
    let row = all
        .iter()
        .find(|summary| summary.task_id == root.to_string())
        .expect("a closed container is still listed without the filter");
    assert_eq!(row.container_activity, "closed");
}

/// An execution's state still decides whether it is active.
///
/// The role split must not accidentally keep finished work in the list: an
/// execution has no container row, so its own terminal state is all there is.
#[test]
fn session_delegation_lifecycle_a_finished_execution_is_not_active() {
    let directory = tempfile::tempdir().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let session = RootSessionId::new();
    let task = TaskId::new();
    let attempt = AttemptId::new();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "completed")
        .unwrap();

    let active = repository.task_summaries(None, true).unwrap();
    assert!(
        active
            .iter()
            .all(|summary| summary.task_id != task.to_string()),
        "a completed execution is not active"
    );
    let all = repository
        .task_summaries(None, false)
        .unwrap()
        .into_iter()
        .find(|summary| summary.task_id == task.to_string())
        .expect("it is still listed without the filter");
    assert_eq!(all.role, "execution");
    assert_eq!(
        all.container_activity, "unknown",
        "an execution has no container activity; it must not be guessed"
    );
    assert_eq!(all.historical_execution_state, None);
}
