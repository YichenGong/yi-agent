//! Durable session-container role and admission record.
//!
//! The role answers "is this task a session that owns delegation, or an
//! execution that may be settled?" — a question that must survive a restart and
//! must *not* be re-derived from `parent_id`, cwd, thread ids or the watchdog's
//! managed classification. The container record answers a different question: is
//! admission still open for this session? A historical `stalled` state answers
//! neither.
//!
//! Only the two durable facts survive here: the role and the `closed` tombstone.
//! The binding epochs and the host-execution set were the turn-fencing half of
//! this module and are gone with the fence itself.

use super::*;
use yi_agent_core::subagent::task::TaskRole;

/// One container's durable facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContainerRecord {
    /// The public thread key (`root_session_id`) the container was attached
    /// under, and the root task it was promoted from.
    pub session_id: String,
    pub root_id: String,
    pub closed: bool,
}

impl RuntimeRepository {
    /// The persisted role of a task.
    ///
    /// Missing rows are `TaskNotFound`, never a guessed default: a caller that
    /// cannot find the task must not silently treat it as an execution.
    pub fn task_role(&self, task: &TaskId) -> Result<TaskRole, RepositoryError> {
        let role: String = self
            .connection
            .query_row(
                "SELECT role FROM tasks WHERE id = ?1",
                params![task.to_string()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| RepositoryError::TaskNotFound {
                task: task.to_string(),
            })?;
        match role.as_str() {
            "execution" => Ok(TaskRole::Execution),
            "session_container" => Ok(TaskRole::SessionContainer),
            other => Err(RepositoryError::InvalidTaskFact {
                root: task.to_string(),
                reason: format!("unknown task role {other}"),
            }),
        }
    }

    /// The container record for `task`, if it was ever promoted to one.
    ///
    /// Reads only `root_session_id` and `closed`. The legacy columns
    /// (`binding_epoch`, `driver_epoch`, `owner_run_id`, `resume_digest`,
    /// `legacy_upgrade_consumed`) may still exist in an old database; they are
    /// left alone rather than dropped, so an existing DB opens unchanged.
    pub fn session_container(
        &self,
        task: &TaskId,
    ) -> Result<Option<SessionContainerRecord>, RepositoryError> {
        self.connection
            .query_row(
                "SELECT root_session_id, root_task_id, closed
                 FROM session_containers WHERE root_task_id = ?1",
                params![task.to_string()],
                |row| {
                    Ok(SessionContainerRecord {
                        session_id: row.get(0)?,
                        root_id: row.get(1)?,
                        closed: row.get::<_, i64>(2)? != 0,
                    })
                },
            )
            .optional()
            .map_err(RepositoryError::from)
    }

    /// Marks a session permanently closed and revokes admission.
    ///
    /// Idempotent. This is the tombstone a plain attach or a daemon restart must
    /// never clear; "detach" is a different, non-permanent operation.
    pub fn close_session_container(&mut self, task: &TaskId) -> Result<(), RepositoryError> {
        let changed = self.connection.execute(
            "UPDATE session_containers SET closed = 1 WHERE root_task_id = ?1",
            params![task.to_string()],
        )?;
        if changed == 0 {
            return Err(RepositoryError::TaskNotFound {
                task: task.to_string(),
            });
        }
        Ok(())
    }
}

/// Coverage for the container role/tombstone code that survived the fencing
/// deletion.
///
/// These five tests mirror the ones removed with the fenced
/// `session_container_tests.rs`, but only drive production paths that are still
/// reachable: the v18->v19 backfill (which runs on every open of an existing
/// database), the `active_only` / `container_activity` split that decides
/// whether a conversation is listed as active, and the role-based exclusion
/// that keeps a container out of the worker watchdog while the terminal commit
/// agrees with the scan. The assertions on the deleted fencing fields
/// (`binding_epoch`, `driver_epoch`) are dropped; everything else is kept.
#[cfg(test)]
mod container_role_tests {
    use super::*;

    const LEGACY_KEY: &str = "thread:old";
    const GOOD_KEY: &str = "thread:good";
    const SHARED_KEY: &str = "thread:shared";
    const SECOND_KEY: &str = "thread:second";
    const MISMATCH_KEY: &str = "thread:mismatch";
    const CHILD_KEY: &str = "thread:child";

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

    /// Rebuilds the exact pre-v19 shape: no role column, no container tables.
    ///
    /// `IF EXISTS` on every drop: v22 already removed the two turn-fencing
    /// tables (`session_host_executions`, `session_binding_operations`), so a
    /// latest-version database no longer has them to drop. The v19 branch
    /// recreates all four and v22 removes the fencing two again on reopen.
    fn downgrade_to_v18(repository: &mut RuntimeRepository) {
        repository
            .connection_for_test()
            .execute_batch(
                "DROP TABLE IF EXISTS session_host_executions;
                 DROP TABLE IF EXISTS session_migration_errors;
                 DROP TABLE IF EXISTS session_binding_operations;
                 DROP TABLE IF EXISTS session_containers;
                 ALTER TABLE tasks DROP COLUMN role;
                 ALTER TABLE tasks DROP COLUMN objective;
                 DELETE FROM schema_migrations WHERE version >= 19;",
            )
            .unwrap();
    }

    fn migration_error_exists(repository: &RuntimeRepository, key: &str) -> bool {
        repository
            .execute_test_scalar(
                "SELECT COUNT(*) FROM session_migration_errors WHERE attachment_key = ?1",
                key,
            )
            .unwrap()
            > 0
    }

    #[test]
    fn session_delegation_lifecycle_migration_preserves_terminal_evidence() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("runtime.sqlite");
        let (session, root, attempt) = {
            let mut repository = RuntimeRepository::open(&path).unwrap();
            let ids = seed_legacy_v18(&mut repository, LEGACY_KEY);
            downgrade_to_v18(&mut repository);
            ids
        };
        // 两次重开：第一次真实回填，第二次确认回填不会被重放清掉。
        for _ in 0..2 {
            let repository = RuntimeRepository::open(&path).unwrap();
            assert_eq!(
                repository.task_role(&root).unwrap(),
                TaskRole::SessionContainer
            );
            assert_eq!(
                repository
                    .execute_test_scalar_text(
                        "SELECT state_json FROM tasks WHERE id = ?1",
                        &root.to_string()
                    )
                    .unwrap()
                    .as_deref(),
                Some("stalled")
            );
            assert_eq!(
                repository
                    .execute_test_scalar(
                        "SELECT COUNT(*) FROM attempts WHERE task_id = ?1",
                        &root.to_string()
                    )
                    .unwrap(),
                1
            );
            let container = repository.session_container(&root).unwrap().unwrap();
            assert!(!container.closed);
            assert_eq!(container.session_id, session.to_string());
            assert_eq!(
                repository
                    .execute_test_scalar_text(
                        "SELECT active_attempt_id FROM tasks WHERE id = ?1",
                        &root.to_string()
                    )
                    .unwrap()
                    .as_deref(),
                Some(attempt.to_string().as_str())
            );
        }
    }

    #[test]
    fn session_delegation_lifecycle_migration_rejects_corrupt_attachment() {
        let directory = tempfile::tempdir().unwrap();
        let mut repository =
            RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();

        // A coherent root, so the test proves valid rows still promote.
        let (_good_session, good_root, _) = seed_legacy_v18(&mut repository, GOOD_KEY);

        // Two thread keys claiming one root.
        let (shared_session, shared_root, _) = seed_legacy_v18(&mut repository, SHARED_KEY);
        repository
            .record_application_root_attachment(
                SECOND_KEY,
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
                MISMATCH_KEY,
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
                CHILD_KEY,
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
            TaskRole::SessionContainer
        );
        for (key, root) in [
            (SECOND_KEY, &shared_root),
            (MISMATCH_KEY, &mismatched_root),
            (CHILD_KEY, &child),
        ] {
            assert!(
                migration_error_exists(&repository, key),
                "{key} must be diagnosed, not silently promoted"
            );
            assert_eq!(
                repository.task_role(root).unwrap(),
                TaskRole::Execution,
                "{key} must not be promoted"
            );
            assert!(
                repository.session_container(root).unwrap().is_none(),
                "{key} must not gain a container record"
            );
        }
        // The valid attachment is untouched by its corrupt neighbours.
        assert!(!migration_error_exists(&repository, GOOD_KEY));
    }

    /// A stalled container is still an open conversation.
    ///
    /// `active_only` must filter a container on its `closed` tombstone, not on
    /// its historical `state_json`: a conversation whose last attempt ended
    /// `stalled` is still usable, and hiding it made a restarted app decide the
    /// session could no longer work.
    #[test]
    fn session_delegation_lifecycle_a_stalled_container_is_still_active() {
        let directory = tempfile::tempdir().unwrap();
        let mut repository =
            RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
        let (session, root, _attempt) = seed_legacy_v18(&mut repository, "thread:stalled");
        // The seeded row is already `stalled`; the attachment made it a
        // container, so `active_only` has to surface it anyway.
        assert_eq!(
            repository.task_role(&root).unwrap(),
            TaskRole::SessionContainer
        );
        assert!(repository.session_container(&root).unwrap().is_some());
        let _ = session;

        let active = repository.task_summaries(None, true).unwrap();
        let row = active
            .iter()
            .find(|summary| summary.task_id == root.to_string())
            .expect("an open container must not be hidden by its historical state");
        assert_eq!(row.role, "session_container");
        assert_eq!(row.container_activity, "open");
        assert_eq!(row.historical_execution_state.as_deref(), Some("stalled"));

        // Closing the container is what removes it — and only that.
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

    /// An execution's state still decides whether it is active: it has no
    /// container row, so its own terminal state is all there is.
    #[test]
    fn session_delegation_lifecycle_a_finished_execution_is_not_active() {
        let directory = tempfile::tempdir().unwrap();
        let mut repository =
            RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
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
        assert_eq!(all.container_activity, "unknown");
        assert_eq!(all.historical_execution_state, None);
    }

    /// A container is excluded from the worker watchdog by its persisted role,
    /// and the terminal commit reaches the same verdict as the scan.
    ///
    /// The candidate query (`active_attempt_watchdogs`) and the commit
    /// (`record_watchdog_terminal_with_policy`) must share one policy: if the
    /// scan excluded a container but the commit settled it anyway, a quiet
    /// conversation would be killed by a stale snapshot. The fourth assertion
    /// (a real execution in the same database *is* a candidate) is what makes
    /// this about the role rather than about the whole table.
    #[test]
    fn session_delegation_lifecycle_container_is_absent_from_worker_watchdog() {
        let directory = tempfile::tempdir().unwrap();
        let mut repository =
            RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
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
                    last_error: None,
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
}
