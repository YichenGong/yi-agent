use super::*;

impl RuntimeRepository {
    /// Atomically changes the task snapshot and appends its corresponding journal entry.
    pub fn transition_task(
        &mut self,
        task: &TaskId,
        state: &str,
        event: RuntimeEvent,
    ) -> Result<i64, RepositoryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE tasks SET state_json = ?1, updated_at = CURRENT_TIMESTAMP WHERE id = ?2",
            params![state, task.to_string()],
        )?;
        if changed == 0 {
            return Err(RepositoryError::TaskNotFound {
                task: task.to_string(),
            });
        }
        let event_id = append_event(&transaction, task, event)?;
        transaction.commit()?;
        Ok(event_id)
    }

    /// Keeps the task snapshot, active attempt, and audit event aligned.
    pub fn transition_task_and_attempt(
        &mut self,
        task: &TaskId,
        attempt: &AttemptId,
        state: &str,
        event: RuntimeEvent,
    ) -> Result<i64, RepositoryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE tasks SET state_json = ?1, updated_at = CURRENT_TIMESTAMP
             WHERE id = ?2 AND active_attempt_id = ?3",
            params![state, task.to_string(), attempt.to_string()],
        )?;
        if changed == 0 {
            return Err(RepositoryError::TaskNotFound {
                task: task.to_string(),
            });
        }
        transaction.execute(
            "UPDATE attempts SET state = ?1, ended_at = CASE
                WHEN ?1 IN ('paused', 'blocked', 'cancelled', 'failed', 'recovery_required')
                THEN CURRENT_TIMESTAMP ELSE ended_at END
             WHERE id = ?2 AND task_id = ?3",
            params![state, attempt.to_string(), task.to_string()],
        )?;
        // A worker that has reached a terminal state no longer owns admission
        // resources, including failures reported after a factory accepted it.
        //
        // This is "did the task settle?" rather than a list of settled states:
        // the list used to be `blocked | cancelled | failed`, which silently
        // omitted `completed`. The reducer sends a Completed with no delivery
        // evidence (terminal replay) down exactly this path, so every such child
        // stranded its `worker-worktree-context-*` and
        // `worker-workspace-context-*` leases as `active` forever. Recovery
        // states are excluded on purpose: those are parked and resumable, and
        // their lease is what a resume needs.
        if SETTLED_TASK_STATES.contains(&state) {
            transaction.execute(
                "UPDATE resource_leases SET state = 'released', released_at = CURRENT_TIMESTAMP
                 WHERE task_id = ?1 AND state = 'active'",
                params![task.to_string()],
            )?;
        }
        let event_id = append_event(&transaction, task, event)?;
        transaction.commit()?;
        Ok(event_id)
    }

    /// Commits worker admission and restart evidence together, so a running
    /// attempt never becomes durable without a recoverable safety boundary.
    pub fn transition_task_and_attempt_with_recovery_context(
        &mut self,
        task: &TaskId,
        attempt: &AttemptId,
        state: &str,
        event: RuntimeEvent,
        context: &WorkerRecoveryContext,
    ) -> Result<i64, RepositoryError> {
        self.transition_task_and_attempt_with_recovery_context_and_resident_lease(
            task, attempt, state, event, context, None,
        )
    }

    pub fn transition_task_and_attempt_with_recovery_context_and_resident_lease(
        &mut self,
        task: &TaskId,
        attempt: &AttemptId,
        state: &str,
        event: RuntimeEvent,
        context: &WorkerRecoveryContext,
        resident_resource_key: Option<&str>,
    ) -> Result<i64, RepositoryError> {
        validate_recovery_context(context)?;
        // One timestamp for every clock this transition writes, so the attempt's
        // start and the watchdog's baseline cannot disagree by a few milliseconds.
        let now = Utc::now().to_rfc3339();
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Read the state being left before writing: whether this transition is a
        // dequeue is a property of the pair (previous, next).
        let previous_state: Option<String> = transaction
            .query_row(
                "SELECT state_json FROM tasks WHERE id = ?1",
                params![task.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let changed = transaction.execute(
            "UPDATE tasks SET state_json = ?1, workspace_lease_id = ?2, updated_at = CURRENT_TIMESTAMP
             WHERE id = ?3 AND active_attempt_id = ?4",
            params![
                state,
                context.workspace_lease_id,
                task.to_string(),
                attempt.to_string()
            ],
        )?;
        if changed == 0 {
            return Err(RepositoryError::TaskNotFound {
                task: task.to_string(),
            });
        }
        transaction.execute(
            "UPDATE attempts SET state = ?1, checkpoint_json = ?2, usage_json = ?3,
                 ended_at = NULL, terminal_json = NULL
             WHERE id = ?4 AND task_id = ?5",
            params![
                state,
                context.checkpoint_json,
                context.tool_state_json,
                attempt.to_string(),
                task.to_string()
            ],
        )?;
        if let Some(worktree_lease) = &context.worktree_lease {
            transaction.execute(
                "INSERT INTO resource_leases (id, task_id, resource_key, mode, units, state)
                 VALUES (?1, ?2, ?3, 'exclusive', 1, 'active')
                 ON CONFLICT(id) DO UPDATE SET resource_key = excluded.resource_key,
                     state = 'active', released_at = NULL",
                params![
                    format!("worker-worktree-context-{attempt}"),
                    task.to_string(),
                    worktree_lease,
                ],
            )?;
        }
        if let Some(workspace_lease) = &context.workspace_lease_id {
            transaction.execute(
                "INSERT INTO resource_leases (id, task_id, resource_key, mode, units, state)
                 VALUES (?1, ?2, ?3, 'exclusive', 1, 'active')
                 ON CONFLICT(id) DO UPDATE SET resource_key = excluded.resource_key,
                     state = 'active', released_at = NULL",
                params![
                    format!("worker-workspace-context-{attempt}"),
                    task.to_string(),
                    workspace_lease,
                ],
            )?;
        }
        if let Some(resource_key) = resident_resource_key {
            transaction.execute(
                "INSERT INTO resource_leases (id, task_id, resource_key, mode, units, state)
                 VALUES (?1, ?2, ?3, 'shared', 1, 'active')
                 ON CONFLICT(id) DO UPDATE SET resource_key = excluded.resource_key,
                     state = 'active', released_at = NULL",
                params![
                    format!("worker-resident-{attempt}"),
                    task.to_string(),
                    resource_key,
                ],
            )?;
        }
        Self::apply_watchdog_queue_clocks(
            &transaction,
            attempt,
            state,
            previous_state.as_deref(),
            &now,
        )?;
        let event_id = append_event(&transaction, task, event)?;
        transaction.commit()?;
        Ok(event_id)
    }

    /// Keeps the watchdog's two clocks honest across a queue round trip.
    ///
    /// A task parked in `queued`/`waiting_for_resource` is not idle — nothing it
    /// could report would advance `last_meaningful_at` or `attempt_started_at` —
    /// so the clocks are re-based at the only two moments that mean something:
    /// when it joins a queue (start the queue deadline) and when it is dequeued
    /// (start the attempt).
    fn apply_watchdog_queue_clocks(
        transaction: &Transaction<'_>,
        attempt: &AttemptId,
        next_state: &str,
        previous_state: Option<&str>,
        now: &str,
    ) -> Result<(), RepositoryError> {
        let next = TaskState::from_state_label(next_state);
        let previous = previous_state.and_then(TaskState::from_state_label);

        if matches!(
            next,
            Some(TaskState::Queued | TaskState::WaitingForResource(_))
        ) {
            // A granted resident slot is an admission, not a wait: only an attempt
            // that holds no resident lease is parked on the global queue.
            let holds_resident_lease: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM resource_leases WHERE id = ?1 AND state = 'active')",
                params![format!("worker-resident-{attempt}")],
                |row| row.get(0),
            )?;
            if !holds_resident_lease {
                // COALESCE keeps the timestamp of the *original* join: rewriting the
                // state of a task that is already waiting must not restart its queue
                // deadline. A missing watchdog row stays missing — the scan only
                // reads rows that exist.
                transaction.execute(
                    "UPDATE attempt_watchdogs
                        SET resource_wait_key = COALESCE(resource_wait_key, 'resident:global'),
                            resource_wait_started_at = COALESCE(resource_wait_started_at, ?1)
                      WHERE attempt_id = ?2",
                    params![now, attempt.to_string()],
                )?;
            }
        }

        if !matches!(previous, Some(TaskState::Running)) && matches!(next, Some(TaskState::Running))
        {
            // Dequeue: the attempt starts now. Without this reset a task that waited
            // in the queue longer than `max_idle_time_secs` (300s by default) is
            // killed by the next watchdog scan before its worker finishes booting,
            // and the wall clock charges the wait to the work.
            transaction.execute(
                "UPDATE attempts SET started_at = ?1 WHERE id = ?2",
                params![now, attempt.to_string()],
            )?;
            transaction.execute(
                "UPDATE attempt_watchdogs
                    SET last_meaningful_at = ?1, resource_wait_key = NULL,
                        resource_wait_started_at = NULL
                  WHERE attempt_id = ?2",
                params![now, attempt.to_string()],
            )?;
        }
        Ok(())
    }

    pub fn transition_task_and_attempt_with_terminal(
        &mut self,
        task: &TaskId,
        attempt: &AttemptId,
        state: &str,
        event: RuntimeEvent,
        terminal_json: &str,
    ) -> Result<i64, RepositoryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE tasks SET state_json = ?1, updated_at = CURRENT_TIMESTAMP
             WHERE id = ?2 AND active_attempt_id = ?3",
            params![state, task.to_string(), attempt.to_string()],
        )?;
        if changed == 0 {
            return Err(RepositoryError::TaskNotFound {
                task: task.to_string(),
            });
        }
        transaction.execute(
            "UPDATE attempts SET state = ?1, ended_at = CURRENT_TIMESTAMP, terminal_json = ?2
             WHERE id = ?3 AND task_id = ?4",
            params![state, terminal_json, attempt.to_string(), task.to_string()],
        )?;
        transaction.execute(
            "UPDATE resource_leases SET state = 'released', released_at = CURRENT_TIMESTAMP
             WHERE task_id = ?1 AND state = 'active'",
            params![task.to_string()],
        )?;
        let event_id = append_event(&transaction, task, event)?;
        transaction.commit()?;
        Ok(event_id)
    }

    /// Enters controlled recovery while releasing process-local leases and
    /// retaining workspace/worktree leases needed for explicit resume.
    #[allow(clippy::result_large_err)]
    pub fn transition_task_to_recovery_required_releasing_process_leases(
        &mut self,
        task: &TaskId,
        attempt: &AttemptId,
        terminal_json: &str,
    ) -> Result<i64, ControlledRecoveryTransitionError> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| ControlledRecoveryTransitionError {
                cleanup: None,
                recovery: Some(error.into()),
            })?;
        let cleanup_result = transaction
            .execute(
                "UPDATE resource_leases SET state = 'released', released_at = CURRENT_TIMESTAMP
                 WHERE task_id = ?1
                   AND state = 'active'
                   AND resource_key NOT LIKE 'workspace:%'
                   AND resource_key NOT LIKE 'worktree:%'",
                params![task.to_string()],
            )
            .map(|_| ())
            .map_err(RepositoryError::from);
        let recovery_result = (|| -> Result<i64, RepositoryError> {
            let changed = transaction.execute(
                "UPDATE tasks SET state_json = 'recovery_required', updated_at = CURRENT_TIMESTAMP
                 WHERE id = ?1 AND active_attempt_id = ?2",
                params![task.to_string(), attempt.to_string()],
            )?;
            if changed == 0 {
                return Err(RepositoryError::TaskNotFound {
                    task: task.to_string(),
                });
            }
            transaction.execute(
                "UPDATE attempts SET state = 'recovery_required',
                     ended_at = CURRENT_TIMESTAMP, terminal_json = ?1
                 WHERE id = ?2 AND task_id = ?3",
                params![terminal_json, attempt.to_string(), task.to_string()],
            )?;
            append_event(&transaction, task, RuntimeEvent::TaskRecoveryRequired)
        })();
        let cleanup_error = cleanup_result.err();
        let (event_id, recovery_error) = match recovery_result {
            Ok(event_id) => (Some(event_id), None),
            Err(error) => (None, Some(error)),
        };
        if cleanup_error.is_some() || recovery_error.is_some() {
            drop(transaction);
            let cleanup_error = if cleanup_error.is_none() && recovery_error.is_some() {
                self.release_process_leases_for_task(task).err()
            } else {
                cleanup_error
            };
            return Err(ControlledRecoveryTransitionError {
                cleanup: cleanup_error,
                recovery: recovery_error,
            });
        }
        let event_id = event_id.expect("recovery result checked above");
        if let Err(error) = transaction.commit() {
            let cleanup = self.release_process_leases_for_task(task).err();
            return Err(ControlledRecoveryTransitionError {
                cleanup,
                recovery: Some(error.into()),
            });
        }
        Ok(event_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESIDENT_GLOBAL: &str = "resident:global";

    fn context() -> WorkerRecoveryContext {
        WorkerRecoveryContext {
            workspace_lease_id: Some("workspace:test".into()),
            worktree_lease: Some("worktree:test".into()),
            checkpoint_json: r#"{"git_head":"test","git_status":""}"#.into(),
            tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
        }
    }

    /// Long enough ago to exceed every default ceiling (300s idle, 2700s wall).
    fn ancient() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn seed(
        repository: &mut RuntimeRepository,
        state: &str,
        current_wait: Option<&WatchdogResourceWait>,
    ) -> (TaskId, AttemptId) {
        let session = RootSessionId::new();
        let task = TaskId::new();
        let attempt = AttemptId::new();
        repository
            .create_task_with_attempt(&task, &session, &attempt, 1, state)
            .unwrap();
        repository
            .save_attempt_watchdog_snapshot(
                &task,
                &attempt,
                &WatchdogLimits::default(),
                &WatchdogUsage::default(),
                None,
                ancient(),
                current_wait,
            )
            .unwrap();
        (task, attempt)
    }

    fn open() -> (tempfile::TempDir, RuntimeRepository) {
        let directory = tempfile::tempdir().unwrap();
        let repository = RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
        (directory, repository)
    }

    fn waiter(key: &str) -> WatchdogResourceWait {
        WatchdogResourceWait {
            resource_key: key.into(),
            queued_at: ancient(),
        }
    }

    /// Dequeueing is the moment work actually starts. Both the wall clock
    /// (`attempts.started_at`) and the idle clock (`last_meaningful_at`) must be
    /// re-based to it, otherwise a task that sat in the queue longer than 300s is
    /// killed by the very next watchdog scan.
    #[test]
    fn dequeuing_rebases_the_attempt_and_watchdog_clocks() {
        let (_directory, mut repository) = open();
        let (task, attempt) = seed(&mut repository, "queued", Some(&waiter(RESIDENT_GLOBAL)));
        // Backdate the attempt start explicitly. The seed leaves `attempts.started_at`
        // at `CURRENT_TIMESTAMP`, which is second-precision and therefore already
        // older than a `Utc::now()` taken right after it -- the rebase assertion
        // below would hold even if the clock were never reset.
        repository
            .connection_for_test()
            .execute(
                "UPDATE attempts SET started_at = ?1 WHERE id = ?2",
                params![ancient().to_rfc3339(), attempt.to_string()],
            )
            .unwrap();
        let before = Utc::now();

        repository
            .transition_task_and_attempt_with_recovery_context_and_resident_lease(
                &task,
                &attempt,
                "running",
                RuntimeEvent::TaskStarted,
                &context(),
                Some(RESIDENT_GLOBAL),
            )
            .unwrap();

        let snapshot = repository
            .attempt_watchdog_snapshot(&attempt)
            .unwrap()
            .expect("the attempt keeps its watchdog row");
        assert_eq!(snapshot.observation.task_state, TaskState::Running);
        assert!(
            snapshot.observation.attempt_started_at >= before,
            "dequeue must restart the wall clock, got {:?}",
            snapshot.observation.attempt_started_at
        );
        assert!(
            snapshot.observation.last_meaningful_at >= before,
            "dequeue must re-base the idle clock, got {:?}",
            snapshot.observation.last_meaningful_at
        );
        assert_eq!(
            snapshot.observation.resource_wait_started_at, None,
            "the attempt is no longer waiting for a resource"
        );
        assert_eq!(snapshot.current_wait, None);
    }

    /// Re-entering `running` from `running` is not a dequeue: both clocks keep the
    /// values the running attempt already had. A reset here would silently erase
    /// how long the attempt has actually been running.
    #[test]
    fn re_entering_running_from_running_keeps_the_clocks() {
        let (_directory, mut repository) = open();
        let (task, attempt) = seed(&mut repository, "running", None);
        repository
            .connection_for_test()
            .execute(
                "UPDATE attempts SET started_at = ?1 WHERE id = ?2",
                params![ancient().to_rfc3339(), attempt.to_string()],
            )
            .unwrap();

        repository
            .transition_task_and_attempt_with_recovery_context_and_resident_lease(
                &task,
                &attempt,
                "running",
                RuntimeEvent::TaskStarted,
                &context(),
                Some(RESIDENT_GLOBAL),
            )
            .unwrap();

        let snapshot = repository
            .attempt_watchdog_snapshot(&attempt)
            .unwrap()
            .expect("the attempt keeps its watchdog row");
        assert_eq!(
            snapshot.observation.attempt_started_at,
            ancient(),
            "running -> running must not restart the wall clock"
        );
        assert_eq!(
            snapshot.observation.last_meaningful_at,
            ancient(),
            "running -> running must not re-base the idle clock"
        );
        assert_eq!(snapshot.observation.resource_wait_started_at, None);
    }

    /// Parking an attempt that holds no resident slot on the global queue starts
    /// its queue deadline — the one clock a queued attempt is still judged by.
    #[test]
    fn queueing_without_a_resident_lease_starts_the_global_wait_clock() {
        let (_directory, mut repository) = open();
        let (task, attempt) = seed(&mut repository, "running", None);
        let before = Utc::now();

        repository
            .transition_task_and_attempt_with_recovery_context_and_resident_lease(
                &task,
                &attempt,
                "waiting_for_resource",
                RuntimeEvent::TaskQueued,
                &context(),
                None,
            )
            .unwrap();

        let snapshot = repository
            .attempt_watchdog_snapshot(&attempt)
            .unwrap()
            .expect("the attempt keeps its watchdog row");
        assert!(matches!(
            snapshot.observation.task_state,
            TaskState::WaitingForResource(_)
        ));
        let wait_started = snapshot
            .observation
            .resource_wait_started_at
            .expect("a queue wait must carry the moment it started");
        assert!(
            wait_started >= before,
            "the queue deadline starts at this transition, got {wait_started:?}"
        );
        assert_eq!(
            snapshot.current_wait.map(|wait| wait.resource_key),
            Some(RESIDENT_GLOBAL.to_string()),
            "the wait is on the global resident queue"
        );
    }

    /// A transition that grants a resident slot is an admission, not a wait: there
    /// is no queue to time out of, so no wait clock may be started.
    #[test]
    fn a_granted_resident_lease_does_not_start_the_wait_clock() {
        let (_directory, mut repository) = open();
        let (task, attempt) = seed(&mut repository, "running", None);

        repository
            .transition_task_and_attempt_with_recovery_context_and_resident_lease(
                &task,
                &attempt,
                "queued",
                RuntimeEvent::TaskQueued,
                &context(),
                Some(RESIDENT_GLOBAL),
            )
            .unwrap();

        let snapshot = repository
            .attempt_watchdog_snapshot(&attempt)
            .unwrap()
            .expect("the attempt keeps its watchdog row");
        assert_eq!(
            snapshot.observation.resource_wait_started_at, None,
            "an attempt holding a resident lease is not waiting for admission"
        );
        assert_eq!(snapshot.current_wait, None);
    }

    /// Re-writing the state of an already waiting task must not restart its queue
    /// deadline: the wait began when the attempt first joined the queue.
    #[test]
    fn re_queueing_keeps_the_original_wait_deadline() {
        let (_directory, mut repository) = open();
        let (task, attempt) = seed(&mut repository, "queued", Some(&waiter(RESIDENT_GLOBAL)));

        repository
            .transition_task_and_attempt_with_recovery_context_and_resident_lease(
                &task,
                &attempt,
                "waiting_for_resource",
                RuntimeEvent::TaskQueued,
                &context(),
                None,
            )
            .unwrap();

        let snapshot = repository
            .attempt_watchdog_snapshot(&attempt)
            .unwrap()
            .expect("the attempt keeps its watchdog row");
        assert_eq!(
            snapshot.observation.resource_wait_started_at,
            Some(ancient()),
            "the queue deadline must keep the original join time"
        );
        assert_eq!(snapshot.current_wait, Some(waiter(RESIDENT_GLOBAL)));
    }

    /// The clock bookkeeping is best-effort on a row that may not exist: an attempt
    /// without a watchdog row still transitions, and no row is conjured for it.
    #[test]
    fn a_transition_without_a_watchdog_row_still_commits() {
        let (_directory, mut repository) = open();
        let (task, attempt) = seed(&mut repository, "running", None);
        repository
            .connection_for_test()
            .execute(
                "DELETE FROM attempt_watchdogs WHERE attempt_id = ?1",
                params![attempt.to_string()],
            )
            .unwrap();

        // Both clock branches: joining the queue, then being dequeued.
        repository
            .transition_task_and_attempt_with_recovery_context_and_resident_lease(
                &task,
                &attempt,
                "queued",
                RuntimeEvent::TaskQueued,
                &context(),
                None,
            )
            .unwrap();
        assert_eq!(repository.task_state(&task).unwrap(), "queued");

        repository
            .transition_task_and_attempt_with_recovery_context_and_resident_lease(
                &task,
                &attempt,
                "running",
                RuntimeEvent::TaskStarted,
                &context(),
                Some(RESIDENT_GLOBAL),
            )
            .unwrap();
        assert_eq!(repository.task_state(&task).unwrap(), "running");
        assert!(
            repository
                .attempt_watchdog_snapshot(&attempt)
                .unwrap()
                .is_none(),
            "no watchdog row may be created by the clock bookkeeping"
        );
    }
}
