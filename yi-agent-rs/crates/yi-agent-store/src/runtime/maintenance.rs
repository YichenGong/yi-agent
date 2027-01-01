use super::*;

impl RuntimeCoordinator {
    /// Applies a durable watchdog terminal decision and stops the corresponding
    /// worker. The repository transaction is the authority for duplicate scans.
    pub async fn record_watchdog_terminal(
        &self,
        session: &RootSessionId,
        task: &TaskId,
        terminal: WatchdogTerminal,
        evidence: WatchdogEvidence,
    ) -> Result<bool, RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        let attempt = supervisor
            .task(task)
            .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
            .active_attempt_id()
            .clone();
        let outcome = lock_unpoisoned(&self.repository).record_watchdog_terminal_with_policy(
            task,
            &attempt,
            terminal.clone(),
            &evidence,
        )?;
        match outcome {
            crate::repository::WatchdogTerminalOutcome::Committed { .. } => {}
            crate::repository::WatchdogTerminalOutcome::StaleSnapshot => return Ok(false),
            // A container is not governed by worker budgets. Say so rather than
            // reporting "nothing to do": a silent skip is indistinguishable from a
            // watcher that never ran.
            crate::repository::WatchdogTerminalOutcome::ForegroundContainer => {
                tracing::debug!(
                    %task,
                    "watchdog verdict skipped: the root is a foreground container"
                );
                return Ok(false);
            }
        }

        // The repository transaction above durably recorded the watchdog
        // terminal for `task` itself; this reduction additionally settles the
        // parent-terminal cascade in memory. Its tail (the cascade victims) has
        // never been persisted, so collect the victims while the supervisor
        // borrow is live and persist + release each one below. `affected` always
        // contains `task` first, which the transaction above already handled.
        let affected = match terminal {
            WatchdogTerminal::Stalled => supervisor.stall_task(
                task,
                CoreWatchdogEvidence {
                    last_meaningful_event_id: evidence.last_meaningful_event_id,
                    last_meaningful_at: evidence.last_meaningful_at,
                    elapsed_secs: evidence.elapsed_secs,
                    current_wait: evidence.current_wait.as_ref().map(|wait| {
                        yi_agent_core::subagent::task::ResourceWait(wait.resource_key.clone())
                    }),
                },
            ),
            WatchdogTerminal::TimedOut(kind) => supervisor.timeout_task(task, kind),
            WatchdogTerminal::BudgetExhausted(kind) => supervisor.exhaust_task_budget(task, kind),
        }
        .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        // Drop the guard only after the victims are persisted. A concurrent
        // `retry_task` / `resume_task` for a victim needs the same supervisor,
        // so it cannot install a successor attempt in the window between the
        // reduction above and the guarded writes below. Releasing the guard
        // first would let the retry rewrite the victim's active attempt before
        // the write, failing its `active_attempt_id = ?` guard and stranding the
        // victim `running` with an active lease — the same shape `cancel_task`
        // avoids by holding its guard until the writes are done.
        let victims = affected.into_iter().filter(|id| id != task).collect();
        self.persist_cascaded_tasks(victims)?;
        drop(supervisor);
        self.release_resident_lease(task);
        Ok(true)
    }

    /// Evaluates durable watchdog snapshots without holding either coordinator
    /// mutex across an await. The terminal transaction makes repeated scans
    /// idempotent even when another scan wins the race.
    pub async fn evaluate_watchdogs(
        &self,
        now: DateTime<Utc>,
    ) -> Result<usize, RuntimeCoordinatorError> {
        // 只有「取快照列表」失败才算整轮失败；单条快照处理失败必须隔离，
        // 否则一个未 hydrate 的会话会让它后面所有 attempt 都逃过判定。
        let watchdogs = lock_unpoisoned(&self.repository).active_attempt_watchdogs()?;
        let mut terminal_count = 0;

        for watchdog in watchdogs {
            // The verdict must be decided from the same state read that made this
            // attempt a candidate: the scan query and the exemption for queue states
            // are two halves of one policy.
            let mut observation = watchdog.snapshot.observation.clone();
            observation.task_state = watchdog.task_state.clone();
            let Some(outcome) = evaluate_watchdog(&watchdog.snapshot.limits, &observation, now)
            else {
                // No hard verdict. Inside the pre-timeout lead window the
                // attempt gets one advisory wind-down so it can finish and
                // commit instead of being cut mid-step. This is NOT terminal:
                // no lease is released and `terminal_count` is untouched.
                if let Some(remaining_secs) =
                    evaluate_wind_down(&watchdog.snapshot.limits, &observation, now)
                {
                    self.send_wind_down(&watchdog, remaining_secs, now).await;
                }
                continue;
            };
            let terminal = match outcome {
                WatchdogOutcome::Stalled => WatchdogTerminal::Stalled,
                WatchdogOutcome::TimedOut(kind) => WatchdogTerminal::TimedOut(kind),
                WatchdogOutcome::BudgetExhausted(kind) => WatchdogTerminal::BudgetExhausted(kind),
            };
            let elapsed_secs = now
                .signed_duration_since(watchdog.snapshot.observation.last_meaningful_at)
                .num_seconds()
                .max(0) as u64;
            // 只有「provider 重试预算耗尽」这一种判决带最后一条 provider 错误：别的
            // 终态（stalled / timed-out / 其它预算）拿它没有意义，也可能是过期的。
            let last_error = match &terminal {
                WatchdogTerminal::BudgetExhausted(BudgetKind::ProviderRetries) => watchdog
                    .snapshot
                    .observation
                    .usage
                    .last_provider_error
                    .clone(),
                WatchdogTerminal::Stalled
                | WatchdogTerminal::TimedOut(_)
                | WatchdogTerminal::BudgetExhausted(_) => None,
            };
            let evidence = WatchdogEvidence {
                last_meaningful_event_id: watchdog.snapshot.last_meaningful_event_id,
                last_meaningful_at: watchdog.snapshot.observation.last_meaningful_at,
                elapsed_secs,
                current_wait: watchdog.snapshot.current_wait.clone(),
                last_error,
            };
            match self
                .record_watchdog_terminal(
                    &watchdog.session_id,
                    &watchdog.task_id,
                    terminal,
                    evidence,
                )
                .await
            {
                Ok(true) => terminal_count += 1,
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    session = %watchdog.session_id,
                    task = %watchdog.task_id,
                    error = %error,
                    "watchdog verdict could not be applied; other attempts continue"
                ),
            }
        }
        // Every terminal verdict above released its resident slot, which only
        // raised the wake-up flag. Drain it now that no supervisor lock is held:
        // a watchdog kill is the other way a queued resident's slot frees up.
        self.maybe_wake_queued_residents().await;
        Ok(terminal_count)
    }

    /// Durably claims and delivers the attempt's one-shot wind-down notice.
    ///
    /// Order is load-bearing: the timestamp and the `task_wind_down` event are
    /// committed before the supervisor is touched, so the notice is at-most-once
    /// even if the process dies between the two halves. Every failure after that
    /// commit is a race with worker exit (session gone, worker gone, closed
    /// mailbox) and only warns: one attempt's exit must never abort the sweep.
    async fn send_wind_down(
        &self,
        watchdog: &crate::repository::PersistedWatchdogTask,
        remaining_secs: u64,
        now: DateTime<Utc>,
    ) {
        let claimed = match lock_unpoisoned(&self.repository).mark_wind_down_sent(
            &watchdog.task_id,
            &watchdog.attempt_id,
            remaining_secs,
            now,
        ) {
            Ok(claimed) => claimed,
            Err(error) => {
                tracing::warn!(
                    session = %watchdog.session_id,
                    task = %watchdog.task_id,
                    error = %error,
                    "watchdog wind-down could not be recorded; other attempts continue"
                );
                return;
            }
        };
        if !claimed {
            return;
        }
        let minutes = remaining_secs / 60;
        let seconds = remaining_secs % 60;
        let notice = format!(
            "Watchdog wind-down: about {minutes}m {seconds}s of wall-clock time remain for this task.              Wrap up now: finish the current step, commit any verified coding work, and return a              concise status summary. If the wall-clock limit is reached the task is terminated."
        );
        let supervisor = match self.supervisor(&watchdog.session_id) {
            Ok(supervisor) => supervisor,
            Err(error) => {
                tracing::warn!(
                    session = %watchdog.session_id,
                    task = %watchdog.task_id,
                    error = %error,
                    "watchdog wind-down target session is gone; the worker has already exited"
                );
                return;
            }
        };
        // Hold the supervisor lock only for the synchronous delivery: it never
        // awaits, so nothing else waits behind a worker's inbox push.
        let result = {
            let supervisor = supervisor.lock().await;
            supervisor.send_wind_down(&watchdog.task_id, remaining_secs, notice)
        };
        if let Err(error) = result {
            tracing::warn!(
                session = %watchdog.session_id,
                task = %watchdog.task_id,
                error = %error,
                "watchdog wind-down could not be delivered; the worker has already exited"
            );
        }
    }

    /// Fires all schedules due at `now` into newly isolated root sessions.
    /// The occurrence claim is durable, so repeated daemon ticks cannot create
    /// a duplicate root for the same due time.
    pub fn evaluate_schedules(
        &self,
        now: chrono::DateTime<chrono::Local>,
    ) -> Result<Vec<RootSessionId>, RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        let due = lock_unpoisoned(&self.repository)
            .schedules()?
            .into_iter()
            .filter(|schedule| schedule.state == "active" && schedule.next_run_at <= now)
            .collect::<Vec<_>>();
        let mut sessions = Vec::new();
        for schedule in due {
            let current_minute = now
                .with_second(0)
                .and_then(|value| value.with_nanosecond(0))
                .expect("valid local minute");
            let mut due_at = schedule.next_run_at;
            let mut missed = Vec::new();
            while due_at < current_minute {
                let next = schedule
                    .definition
                    .next_run_after(due_at)
                    .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
                missed.push((due_at, next));
                due_at = next;
            }
            if !missed.is_empty() {
                if schedule.definition.policy.missed_run_policy == MissedRunPolicy::Skip {
                    for (missed_at, next) in missed {
                        lock_unpoisoned(&self.repository).skip_schedule_occurrence(
                            &schedule.id,
                            missed_at,
                            next,
                            "missed",
                        )?;
                    }
                    continue;
                }
                for (missed_at, next) in missed.iter().take(missed.len().saturating_sub(1)) {
                    lock_unpoisoned(&self.repository).skip_schedule_occurrence(
                        &schedule.id,
                        *missed_at,
                        *next,
                        "missed",
                    )?;
                }
                if let Some((latest, _)) = missed.last() {
                    due_at = *latest;
                }
            }
            let next_run_at = schedule
                .definition
                .next_run_after(due_at)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            let session = RootSessionId::new();
            let supervisor = AgentSupervisor::new_with_objective(
                session.clone(),
                schedule.definition.objective.clone(),
            )
            .with_max_direct_children(self.max_direct_children);
            let root_id = supervisor.root_task_id().clone();
            let root_attempt = supervisor
                .task(&root_id)
                .expect("new root task exists")
                .active_attempt()
                .clone();
            let result = lock_unpoisoned(&self.repository).evaluate_schedule_occurrence(
                &schedule.id,
                due_at,
                next_run_at,
                &session,
                &root_id,
                &root_attempt.id,
                &schedule.definition,
            )?;
            if result == ScheduleOccurrenceResult::Fired {
                lock_unpoisoned(&self.supervisors)
                    .insert(session.clone(), Arc::new(AsyncMutex::new(supervisor)));
                sessions.push(session);
            }
        }
        Ok(sessions)
    }
}
