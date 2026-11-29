//! Tests for the durable foreground-root facts.
//!
//! **migration/reopen** — what an *existing* installation sees after upgrading. The
//! dangerous outcome is not a failed migration, it is a successful one that silently
//! promotes a running root into an unbounded container.

use super::*;
use crate::foreground::ForegroundActivation;

const ATTACHMENT_KEY: &str = "thread-key-1";

/// A root task plus the application attachment a pre-feature build would have written.
fn seed_attached_root(repository: &mut RuntimeRepository) -> (RootSessionId, TaskId, AttemptId) {
    let session = RootSessionId::new();
    let task = TaskId::new();
    let attempt = AttemptId::new();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "running")
        .unwrap();
    repository
        .record_application_root_attachment(
            ATTACHMENT_KEY,
            &session,
            &task,
            "digest",
            "secret",
            "/tmp/workspace",
        )
        .unwrap();
    (session, task, attempt)
}

/// An unattached, scheduled root: the normal execution task.
fn seed_scheduled_root(repository: &mut RuntimeRepository) -> (RootSessionId, TaskId, AttemptId) {
    let session = RootSessionId::new();
    let task = TaskId::new();
    let attempt = AttemptId::new();
    repository
        .create_task_with_attempt(&task, &session, &attempt, 1, "running")
        .unwrap();
    (session, task, attempt)
}

#[test]
fn foreground_root_lifecycle_a_legacy_attachment_stays_an_execution_root() {
    // The whole point of the migration: an installation that upgrades must not have
    // its running delegation tree turned into an unbounded container. An attachment
    // proves the root is a foreground *session*; only an authenticated prepare may
    // change its budget policy.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("runtime.sqlite");
    let (application, scheduled) = {
        let mut repository = RuntimeRepository::open(&path).unwrap();
        let (_, application, _) = seed_attached_root(&mut repository);
        let (_, scheduled, _) = seed_scheduled_root(&mut repository);
        (application, scheduled)
    };

    // Reopen twice: a migration that is only correct on the first open is not correct.
    drop(RuntimeRepository::open(&path).unwrap());
    let repository = RuntimeRepository::open(&path).unwrap();

    assert_eq!(
        repository.foreground_class(&application).unwrap(),
        crate::foreground::RootExecutionClass::Execution,
        "a pre-feature attachment is legacy policy, not managed"
    );
    assert_eq!(
        repository.foreground_class(&scheduled).unwrap(),
        crate::foreground::RootExecutionClass::Execution,
        "an unattached scheduled root is a normal execution task"
    );
    // The policy the watcher obeys follows the classification, not the attachment:
    // an `Execution` root is governed, a managed container is not.
    assert!(crate::foreground::worker_watchdog_applies(
        repository.foreground_class(&application).unwrap()
    ));
}

#[test]
fn foreground_root_lifecycle_a_legacy_row_without_an_attachment_is_corrupt() {
    // A row that claims the foreground role while the attachment it must agree with is
    // gone is a contradiction. Refusing (rather than guessing an exemption) is what
    // stops a hand-edited or half-deleted database from producing an immortal root.
    let directory = tempfile::tempdir().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let (_, root, _) = seed_attached_root(&mut repository);
    repository
        .record_foreground_root(&PersistedForegroundRoot {
            root: root.clone(),
            classification: ForegroundClassification::Legacy,
            binding_epoch: 0,
            driver_epoch: 0,
            owner_client_id: None,
            admission: AdmissionState::Closed,
            driver_bind_operation_id: None,
        })
        .unwrap();
    repository
        .detach_application_root(
            &repository
                .application_root_attachment(ATTACHMENT_KEY)
                .unwrap()
                .unwrap()
                .root_session_id,
            &root,
        )
        .unwrap();
    // Detaching is legal and keeps the row; deleting the attachment out from under a
    // legacy row is not. Simulate the contradiction directly.
    repository
        .connection
        .execute(
            "DELETE FROM application_root_attachments WHERE root_task_id = ?1",
            params![root.to_string()],
        )
        .unwrap();

    assert_eq!(
        repository.foreground_class(&root).unwrap(),
        crate::foreground::RootExecutionClass::Corrupt
    );
}

#[test]
fn foreground_root_lifecycle_migration_leaves_a_settled_attempt_untouched() {
    // A stall recorded before the upgrade is history. The migration must not rewrite
    // `terminal_json`, or an operator loses the only evidence of why the tree died.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("runtime.sqlite");
    let root = {
        let mut repository = RuntimeRepository::open(&path).unwrap();
        let (_, root, attempt) = seed_attached_root(&mut repository);
        repository
            .transition_task(&root, "stalled", RuntimeEvent::TaskStalled)
            .unwrap();
        repository
            .connection
            .execute(
                "UPDATE attempts SET terminal_json = '{\"reason\":\"pre-existing\"}'
                 WHERE id = ?1",
                params![attempt.to_string()],
            )
            .unwrap();
        root
    };
    let repository = RuntimeRepository::open(&path).unwrap();
    let terminal: Option<String> = repository
        .connection
        .query_row(
            "SELECT terminal_json FROM attempts
             WHERE id = (SELECT active_attempt_id FROM tasks WHERE id = ?1)",
            params![root.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(terminal.as_deref(), Some("{\"reason\":\"pre-existing\"}"));
}

#[test]
fn foreground_root_lifecycle_managed_identity_survives_a_restart_closed() {
    // A `managed` row must not be demoted to `Execution` on restart — that would hand
    // the container back to the worker watchdog, which is the bug this feature exists
    // to fix. But it also must not stay open: no authorization survives the process.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("runtime.sqlite");
    let root = {
        let mut repository = RuntimeRepository::open(&path).unwrap();
        let (_, root, _) = seed_attached_root(&mut repository);
        repository
            .record_foreground_root(&PersistedForegroundRoot {
                root: root.clone(),
                classification: ForegroundClassification::Managed,
                binding_epoch: 3,
                driver_epoch: 2,
                owner_client_id: Some("owner-a".into()),
                admission: AdmissionState::Closed,
                driver_bind_operation_id: Some("op-1".into()),
            })
            .unwrap();
        // Pretend a previous generation had opened it, to prove persistence cannot
        // express that state at all.
        let opened = repository.connection.execute(
            "UPDATE foreground_root_state SET admission_state = 'open' WHERE root_task_id = ?1",
            params![root.to_string()],
        );
        assert!(
            opened.is_err(),
            "the schema must make a persisted 'open' unrepresentable"
        );
        root
    };

    let mut repository = RuntimeRepository::open(&path).unwrap();
    repository.close_foreground_admission().unwrap();
    assert_eq!(
        repository.foreground_class(&root).unwrap(),
        crate::foreground::RootExecutionClass::ForegroundManaged
    );
    let persisted = repository
        .persisted_foreground_root(&root)
        .unwrap()
        .expect("the row survives the restart");
    assert_eq!(persisted.binding_epoch, 3);
    assert_eq!(persisted.driver_epoch, 2);
    assert_eq!(persisted.admission, AdmissionState::Closed);
    assert!(!persisted.admission.admits_business());
}

#[test]
fn foreground_root_lifecycle_startup_leaves_pending_and_managed_roots_alone_when_enabled() {
    // `pending`/`managed` must not be parked in `recovery_required`: one never ran,
    // the other is the user's live conversation. `legacy` keeps the historical sweep
    // because it keeps the historical budget policy.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("runtime.sqlite");
    let (pending, managed, legacy, scheduled) = {
        let mut repository = RuntimeRepository::open(&path).unwrap();
        let (_, pending, _) = seed_scheduled_root(&mut repository);
        let (_, managed, _) = seed_attached_root(&mut repository);
        let (_, legacy, _) = seed_scheduled_root(&mut repository);
        let (_, legacy_attempt, _) = (0, AttemptId::new(), 0);
        let _ = legacy_attempt;
        let (session, scheduled, _) = seed_scheduled_root(&mut repository);
        let _ = session;
        // `legacy` needs an attachment so its row is not corrupt.
        let legacy_session = RootSessionId::new();
        repository
            .record_application_root_attachment(
                "legacy-key",
                &legacy_session,
                &legacy,
                "digest",
                "secret",
                "/tmp/workspace",
            )
            .unwrap();
        for (root, classification) in [
            (pending.clone(), ForegroundClassification::Pending),
            (managed.clone(), ForegroundClassification::Managed),
            (legacy.clone(), ForegroundClassification::Legacy),
        ] {
            repository
                .record_foreground_root(&PersistedForegroundRoot {
                    root: root.clone(),
                    classification,
                    binding_epoch: 1,
                    driver_epoch: 1,
                    owner_client_id: None,
                    admission: AdmissionState::Closed,
                    driver_bind_operation_id: None,
                })
                .unwrap();
        }
        (pending, managed, legacy, scheduled)
    };

    let mut repository = RuntimeRepository::open(&path).unwrap();
    let recovered = repository
        .recover_inflight_tasks_with_activation(ForegroundActivation::Enabled)
        .unwrap();
    // Only the unattached scheduled root is swept. `legacy` is now a session
    // container by persisted role, and the role — not the old managed
    // classification — decides whether a root had a worker to recover. This is the
    // boundary this feature deliberately replaces (design §6.2/§9): a legacy
    // application root used to be parked here like an execution.
    assert_eq!(recovered, 1);

    let state = |repository: &RuntimeRepository, task: &TaskId| -> String {
        repository
            .connection
            .query_row(
                "SELECT state_json FROM tasks WHERE id = ?1",
                params![task.to_string()],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(state(&repository, &pending), "running");
    assert_eq!(state(&repository, &managed), "running");
    assert_eq!(
        state(&repository, &legacy),
        "running",
        "a container is never parked as recovery_required"
    );
    assert_eq!(state(&repository, &scheduled), "recovery_required");
}

#[test]
fn foreground_root_lifecycle_disabled_startup_is_the_historical_sweep() {
    // The production default until Task 11. An execution root is parked, including
    // one that carries a managed row: with the feature off, nothing about the
    // managed classification may change behaviour. A session container is still
    // excluded, because that exclusion comes from the persisted role, not from the
    // foreground switch and not from the classification.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("runtime.sqlite");
    let (managed_a, managed_b) = {
        let mut repository = RuntimeRepository::open(&path).unwrap();
        let (_, managed_a, _) = seed_attached_root(&mut repository);
        let (_, managed_b, _) = seed_scheduled_root(&mut repository);
        for root in [managed_a.clone(), managed_b.clone()] {
            repository
                .record_foreground_root(&PersistedForegroundRoot {
                    root,
                    classification: ForegroundClassification::Managed,
                    binding_epoch: 1,
                    driver_epoch: 1,
                    owner_client_id: None,
                    admission: AdmissionState::Closed,
                    driver_bind_operation_id: None,
                })
                .unwrap();
        }
        (managed_a, managed_b)
    };
    let mut repository = RuntimeRepository::open(&path).unwrap();
    // `managed_a` is attached, so it now carries the session-container role and is
    // excluded even with the foreground switch off: the sweep's role check is not
    // a feature flag, because no worker ever existed for that root to recover.
    assert_eq!(repository.recover_inflight_tasks().unwrap(), 1);
    {
        let state: String = repository
            .connection
            .query_row(
                "SELECT state_json FROM tasks WHERE id = ?1",
                params![managed_a.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "running", "the attached container is not swept");
    }
    let state: String = repository
        .connection
        .query_row(
            "SELECT state_json FROM tasks WHERE id = ?1",
            params![managed_b.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "recovery_required");
}

#[test]
fn foreground_root_lifecycle_startup_cancels_an_abandoned_pending_reservation() {
    // A prepare that never completed leaves nothing that can resume it: the operation
    // id and deadline died with the process. Parking it would create a root that
    // refuses business forever.
    let directory = tempfile::tempdir().unwrap();
    let mut repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    let (_, root, _) = seed_scheduled_root(&mut repository);
    repository
        .record_foreground_root(&PersistedForegroundRoot {
            root: root.clone(),
            classification: ForegroundClassification::Pending,
            binding_epoch: 0,
            driver_epoch: 0,
            owner_client_id: None,
            admission: AdmissionState::Closed,
            driver_bind_operation_id: Some("abandoned-op".into()),
        })
        .unwrap();

    let cancelled = repository.cancel_pending_foreground_roots().unwrap();
    assert_eq!(cancelled, vec![root.clone()]);

    let (state, terminal): (String, Option<String>) = repository
        .connection
        .query_row(
            "SELECT tasks.state_json, attempts.terminal_json
             FROM tasks JOIN attempts ON attempts.id = tasks.active_attempt_id
             WHERE tasks.id = ?1",
            params![root.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "cancelled");
    assert!(
        terminal
            .unwrap()
            .contains("pending_foreground_root_abandoned"),
        "the cancellation must say why, or the user cannot tell it from a real failure"
    );
}

#[test]
fn foreground_root_lifecycle_no_capability_is_written_to_the_new_tables() {
    // A regression guard with teeth: if someone stores a secret here, this fails on the
    // column-name check rather than on a manual audit months later.
    let directory = tempfile::tempdir().unwrap();
    let repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
    for table in [
        "foreground_root_state",
        "foreground_recovery_operations",
        "foreground_stop_evidence",
    ] {
        let mut statement = repository
            .connection
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
            .unwrap();
        let columns: Vec<String> = statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for column in &columns {
            let lowered = column.to_ascii_lowercase();
            assert!(
                !lowered.contains("capability")
                    && !lowered.contains("secret")
                    && !lowered.contains("token"),
                "{table}.{column} looks like it stores a secret; capabilities belong in the \
                 lifecycle grant/lease tables or in memory"
            );
        }
    }
}
