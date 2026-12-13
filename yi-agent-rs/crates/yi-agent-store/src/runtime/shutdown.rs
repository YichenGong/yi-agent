use super::*;

impl RuntimeCoordinator {
    /// Starts the stop admission barrier before workers are asked to reach a
    /// safe checkpoint. Once set, it deliberately never reopens for this
    /// daemon process; restart owns recovery and future admissions.
    pub async fn begin_draining(&self) -> Result<(), RuntimeCoordinatorError> {
        self.draining.store(true, Ordering::Release);
        let supervisors = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut worker_tasks = Vec::new();
        for supervisor in supervisors {
            let supervisor = supervisor.lock().await;
            worker_tasks.extend(supervisor.worker_task_ids().cloned());
        }
        let mut repository = lock_unpoisoned(&self.repository);
        for task in worker_tasks {
            repository.append_event(&task, RuntimeEvent::RuntimeDraining)?;
        }
        Ok(())
    }

    /// Requests cooperative checkpoints only after `begin_draining` has
    /// durably announced the transition. Paused snapshots are persisted by
    /// normal worker reconciliation after each worker acknowledges.
    pub async fn request_safe_checkpoints(&self) -> Result<(), RuntimeCoordinatorError> {
        let supervisors = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut requested = Vec::new();
        for supervisor in supervisors {
            requested.extend(
                supervisor
                    .lock()
                    .await
                    .request_safe_checkpoints()
                    .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?,
            );
        }
        let mut repository = lock_unpoisoned(&self.repository);
        for task in requested {
            repository.append_event(&task, RuntimeEvent::TaskPauseRequested)?;
        }
        Ok(())
    }

    /// Forces the recovery boundary after the daemon's grace period. Only
    /// workers still held by supervisors are included: acknowledged pauses
    /// have already relinquished their handles and resident permits.
    pub async fn interrupt_unacknowledged_workers(&self) -> Result<(), RuntimeCoordinatorError> {
        let supervisors = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut interrupted = Vec::new();
        for supervisor in supervisors {
            let mut supervisor = supervisor.lock().await;
            let tasks = supervisor
                .interrupt_unacknowledged_workers()
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            for task in tasks {
                let attempt = supervisor
                    .task(&task)
                    .expect("interrupted task is retained by its supervisor")
                    .active_attempt_id()
                    .clone();
                interrupted.push((task, attempt));
            }
        }
        {
            let mut repository = lock_unpoisoned(&self.repository);
            for (task, attempt) in &interrupted {
                // The core reducer retains the same active attempt while marking
                // an interruption, so the durable attempt closes with the task.
                repository.transition_task_and_attempt(
                    task,
                    attempt,
                    "recovery_required",
                    RuntimeEvent::TaskRecoveryRequired,
                )?;
            }
        }
        // Release resident leases after dropping `self.repository` to avoid
        // lock-order inversion with `ProviderTurnAdmissions`.
        for (task, _) in interrupted {
            self.release_resident_lease(&task);
        }
        Ok(())
    }

    /// Applies the graceful-stop worker lifecycle. Admission closes and the
    /// draining event is durable before a worker receives its pause signal;
    /// any worker that misses the configured deadline crosses a recovery
    /// boundary rather than being treated as a user cancellation.
    pub async fn graceful_stop(
        &self,
        options: RuntimeStopOptions,
    ) -> Result<RuntimeStopSummary, RuntimeCoordinatorError> {
        let draining_tasks = self.active_worker_task_ids().await;
        self.begin_draining().await?;
        self.request_safe_checkpoints().await?;

        let deadline = Instant::now() + options.grace;
        while !self.active_worker_task_ids().await.is_empty() && Instant::now() < deadline {
            self.reconcile_worker_events().await?;
            if !self.active_worker_task_ids().await.is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        self.reconcile_worker_events().await?;
        if !self.active_worker_task_ids().await.is_empty() {
            self.interrupt_unacknowledged_workers().await?;
        }

        let repository = lock_unpoisoned(&self.repository);
        let mut summary = RuntimeStopSummary {
            paused: 0,
            recovery_required: 0,
        };
        for task in draining_tasks {
            match repository.task_state(&task)?.as_str() {
                "paused" => summary.paused += 1,
                "recovery_required" => summary.recovery_required += 1,
                _ => {}
            }
        }
        Ok(summary)
    }

    pub(super) async fn active_worker_task_ids(&self) -> Vec<TaskId> {
        let supervisors = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut tasks = Vec::new();
        for supervisor in supervisors {
            tasks.extend(supervisor.lock().await.worker_task_ids().cloned());
        }
        tasks
    }

    /// Whether a task's execution is proven to have stopped.
    ///
    /// Stays true after the lease is released, so a caller that checks late
    /// still sees the proof rather than "no record". `false` means "no evidence
    /// yet", never "assume stopped".
    pub fn execution_stopped(&self, task: &TaskId) -> bool {
        lock_unpoisoned(&self.pending_stops)
            .get(task)
            .is_some_and(|pending| pending.confirmation.is_stopped())
    }

    /// Tasks whose terminal state is durable but whose execution is unproven.
    pub fn unconfirmed_stops(&self) -> Vec<(TaskId, String)> {
        lock_unpoisoned(&self.pending_stops)
            .iter()
            .filter(|(_, pending)| !pending.confirmation.is_stopped())
            .map(|(task, pending)| (task.clone(), pending.attempt.clone()))
            .collect()
    }

    /// Tasks whose lease is still held while their stop is unproven.
    pub fn unproven_lease_tasks(&self) -> Vec<TaskId> {
        lock_unpoisoned(&self.pending_stops)
            .iter()
            .filter(|(_, pending)| !pending.released)
            .map(|(task, _)| task.clone())
            .collect()
    }

    /// Waits until every listed task's execution is confirmed stopped, or the
    /// grace period runs out. Returns the tasks that never confirmed.
    ///
    /// Poll-based on purpose: the proof is published by a join observer thread
    /// that has no channel to this coordinator, and the poll is bounded by the
    /// caller's budget rather than running forever.
    pub(super) async fn await_confirmed_stops(
        &self,
        tasks: &[TaskId],
        grace: Duration,
    ) -> Vec<TaskId> {
        let deadline = Instant::now() + grace;
        loop {
            let remaining: Vec<TaskId> = tasks
                .iter()
                .filter(|task| !self.execution_stopped(task))
                .cloned()
                .collect();
            if remaining.is_empty() || Instant::now() >= deadline {
                return remaining;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// Remembers a task whose execution is not yet proven stopped, so a later
    /// reconcile pass can release its lease once the join lands.
    pub(super) fn remember_pending_stop(
        &self,
        task: &TaskId,
        attempt: &str,
        confirmation: Option<&StopConfirmation>,
    ) {
        let mut pending = lock_unpoisoned(&self.pending_stops);
        // Keep the first record: a later pass observes the same unconfirmed
        // execution, and overwriting the attempt would lose which attempt the
        // proof belongs to.
        if pending.contains_key(task) {
            return;
        }
        let sequence = self.stop_sequence.fetch_add(1, Ordering::Relaxed);
        pending.insert(
            task.clone(),
            PendingStop {
                attempt: attempt.to_string(),
                // No confirmation at all means the supervisor already dropped the
                // handle before anyone captured its proof. Such a task can never
                // confirm, so it must keep its lease rather than be guessed stopped.
                confirmation: confirmation
                    .cloned()
                    .unwrap_or_else(StopConfirmation::never),
                released: false,
                sequence,
            },
        );
    }

    /// Releases the running lease for tasks whose joins have now been proven.
    ///
    /// Returns the tasks released in this call, so the caller can log or assert
    /// on them.
    pub(super) fn release_confirmed_stops(&self) -> Vec<TaskId> {
        let confirmed: Vec<(TaskId, String, u64)> = {
            let pending = lock_unpoisoned(&self.pending_stops);
            pending
                .iter()
                .filter(|(_, entry)| !entry.released && entry.confirmation.is_stopped())
                .map(|(task, entry)| (task.clone(), entry.attempt.clone(), entry.sequence))
                .collect()
        };
        for (task, _attempt, sequence) in &confirmed {
            {
                let mut pending = lock_unpoisoned(&self.pending_stops);
                if let Some(entry) = pending.get_mut(task) {
                    entry.released = true;
                }
                // Keep only a bounded window of confirmed records: the proof is
                // for in-flight bookkeeping and diagnostics, not a permanent
                // ledger. Unconfirmed records are never pruned -- they represent
                // a lease that is still held.
                if pending.len() > MAX_REMEMBERED_STOPS {
                    let mut released: Vec<(TaskId, u64)> = pending
                        .iter()
                        .filter(|(_, entry)| entry.released)
                        .map(|(task, entry)| (task.clone(), entry.sequence))
                        .collect();
                    released.sort_by_key(|(_, sequence)| *sequence);
                    let excess = pending.len().saturating_sub(MAX_REMEMBERED_STOPS);
                    for (task, _) in released.into_iter().take(excess) {
                        pending.remove(&task);
                    }
                }
            }
            let _ = sequence;
            self.release_resident_lease(task);
        }
        confirmed.into_iter().map(|(task, _, _)| task).collect()
    }
}
