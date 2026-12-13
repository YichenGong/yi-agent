use super::*;

impl RuntimeCoordinator {
    pub async fn cancel_task(
        &self,
        session: &RootSessionId,
        task: &TaskId,
        recursive: bool,
    ) -> Result<(), RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        let cancelled = supervisor
            .cancel_task_tree(task, recursive)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        let cancelled_attempts = cancelled
            .iter()
            .map(|task| {
                let attempt = supervisor
                    .task(task)
                    .expect("cancelled task exists")
                    .active_attempt_id()
                    .clone();
                (task.clone(), attempt)
            })
            .collect::<Vec<_>>();
        // Capture proofs before the transition: the reducer drops the worker
        // handle (and its proof) as it records the terminal state.
        let confirmations = supervisor.worker_stop_confirmations();
        let awaiting_stop = {
            // Scoped so the repository guard is provably gone before both
            // `release_resident_lease` (which locks `resource_coordinator`,
            // avoiding lock-order inversion with `ProviderTurnAdmissions`) and
            // the async wait below.
            let mut confirmed_releases = Vec::new();
            let mut awaiting_stop = Vec::new();
            {
                let mut repository = lock_unpoisoned(&self.repository);
                for (task, attempt) in cancelled_attempts {
                    repository.transition_task_and_attempt_with_terminal(
                        &task,
                        &attempt,
                        "cancelled",
                        RuntimeEvent::TaskCancelled,
                        r#"{"reason":"cancelled"}"#,
                    )?;
                    // Cancellation is the *request*. The lease may go only once the
                    // execution is proven gone; otherwise a replacement task can start
                    // writing the worktree while the cancelled thread still runs.
                    let confirmed = confirmations
                        .get(&task)
                        .is_some_and(StopConfirmation::is_stopped);
                    if confirmed {
                        confirmed_releases.push(task);
                    } else {
                        self.remember_pending_stop(
                            &task,
                            &attempt.to_string(),
                            confirmations.get(&task),
                        );
                        awaiting_stop.push(task);
                    }
                }
            }
            for task in confirmed_releases {
                self.release_resident_lease(&task);
            }
            awaiting_stop
        };
        // Tasks still awaiting stop confirmation do not reach
        // `release_resident_lease` until `release_confirmed_stops` runs, which
        // can be up to `STOP_CONFIRMATION_GRACE` later. Free their `llm:*`
        // slots now: the cancellation is already a decision, and a worker that
        // is on its way out must not keep blocking the pool it was queued on.
        // The repository guard is provably dropped above.
        if let Some(admissions) = self.provider_turn_admissions.as_ref() {
            for task in &awaiting_stop {
                admissions.cancel_task(task);
            }
        }
        if !awaiting_stop.is_empty() {
            self.await_confirmed_stops(&awaiting_stop, STOP_CONFIRMATION_GRACE)
                .await;
            self.release_confirmed_stops();
        }
        Ok(())
    }

    /// The live (non-terminal) children a conversation owns.
    ///
    /// Exposed so a caller can ask "does this conversation still have work?"
    /// without cancelling it. Roots are never tagged with a conversation, so a
    /// shared directory's root is never counted here.
    pub fn active_thread_children(
        &self,
        thread_id: &str,
    ) -> Result<Vec<TaskId>, RuntimeCoordinatorError> {
        Ok(lock_unpoisoned(&self.repository).active_children_for_thread(thread_id)?)
    }

    /// Cancels every live child a conversation owns, leaving its directory
    /// siblings and the shared root untouched.
    ///
    /// The work is per task and reuses [`Self::cancel_task`], so leases and
    /// unmerged deliveries are accounted for by the same path a single-task
    /// cancel uses. Returns the tasks that were cancelled; an empty result
    /// means the conversation had nothing live, which is not an error.
    pub async fn cancel_thread_tasks(
        &self,
        session: &RootSessionId,
        thread_id: &str,
    ) -> Result<Vec<TaskId>, RuntimeCoordinatorError> {
        let targets = lock_unpoisoned(&self.repository).active_children_for_thread(thread_id)?;
        for task in &targets {
            self.cancel_task(session, task, true).await?;
        }
        Ok(targets)
    }

    pub async fn pause_task(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<(), RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        supervisor
            .lock()
            .await
            .pause_task(task, PauseReason("paused by user".into()))
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        lock_unpoisoned(&self.repository).append_event(task, RuntimeEvent::TaskPauseRequested)?;
        Ok(())
    }

    pub async fn resume_task(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        let supervisor = self.supervisor(session)?;
        let already_prepared = lock_unpoisoned(&self.recovery_contexts)
            .get(task)
            .is_some_and(|context| context.recovery_gated || context.recovery_attested);
        let recovery_attempt = {
            let mut supervisor = supervisor.lock().await;
            if already_prepared {
                None
            } else if matches!(
                supervisor.task(task).map(|task| task.state()),
                Some(yi_agent_core::TaskState::RecoveryRequired(_))
            ) {
                Some(
                    supervisor
                        .resume_recovery_task(task)
                        .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?,
                )
            } else {
                supervisor
                    .resume_task(task)
                    .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
                None
            }
        };
        {
            let mut repository = lock_unpoisoned(&self.repository);
            if let Some(attempt) = recovery_attempt {
                repository.activate_successor_attempt(
                    task,
                    &attempt.id,
                    attempt.number,
                    "recovery_gated",
                    RuntimeEvent::TaskQueued,
                )?;
                lock_unpoisoned(&self.recovery_contexts)
                    .entry(task.clone())
                    .or_default()
                    .recovery_gated = true;
            } else if !already_prepared {
                repository.transition_task(task, "queued", RuntimeEvent::TaskQueued)?;
            }
        }
        if self.factory.is_available() {
            self.start_worker(session, task).await?;
        }
        Ok(())
    }

    /// Records a tool/security permission wait through both durable and
    /// reducer-owned state before it becomes visible to control clients.
    pub async fn request_permission(
        &self,
        session: &RootSessionId,
        task: &TaskId,
        request: PermissionRequestId,
        payload_json: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        let attempt = supervisor
            .task(task)
            .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
            .active_attempt_id()
            .clone();
        if !matches!(
            supervisor.task(task).map(|task| task.state()),
            Some(TaskState::Running)
        ) {
            return Err(RuntimeCoordinatorError::Supervisor(
                "permission requests require a running task".into(),
            ));
        }
        lock_unpoisoned(&self.repository).request_permission(
            task,
            &attempt,
            &request,
            payload_json,
        )?;
        supervisor
            .request_permission(task, request)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        Ok(())
    }

    /// Applies a daemon-owned local-user decision. The request itself resolves
    /// its task and session, so an IPC caller cannot impersonate a task actor.
    pub async fn resolve_permission(
        &self,
        request: &PermissionRequestId,
        decision: PermissionDecision,
    ) -> Result<(), RuntimeCoordinatorError> {
        let (task, session) = {
            let repository = lock_unpoisoned(&self.repository);
            let task = repository.pending_permission_task(request)?;
            let session = repository
                .task_detail(&task)?
                .session_id
                .parse()
                .map_err(|_| {
                    RuntimeCoordinatorError::Supervisor(
                        "persisted task has an invalid session ID".into(),
                    )
                })?;
            (task, session)
        };
        let supervisor = self.supervisor(&session)?;
        let mut supervisor = supervisor.lock().await;
        if !matches!(
            supervisor.task(&task).map(|task| task.state()),
            Some(TaskState::WaitingForPermission(expected)) if expected == request
        ) {
            return Err(RuntimeCoordinatorError::Supervisor(
                "permission request does not match the active task wait".into(),
            ));
        }
        // Unix-domain IPC peer authentication establishes this local principal;
        // control clients never get to choose an arbitrary task identity.
        lock_unpoisoned(&self.repository).resolve_permission(
            request,
            decision.clone(),
            r#"{"kind":"local_user","source":"daemon"}"#,
        )?;
        supervisor
            .resolve_permission(&task, request.clone(), decision.clone())
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        if matches!(decision, PermissionDecision::Deny)
            && !matches!(
                supervisor.task(&task).expect("task was checked").depth,
                yi_agent_core::TaskDepth::Root
            )
        {
            drop(supervisor);
            self.release_resident_lease(&task);
        }
        Ok(())
    }

    /// The change a delivered child introduced, as a unified diff.
    ///
    /// Recomputes the diff from the child's delivered commit rather than
    /// echoing the child's own report, so a caller can inspect the change. Returns `None` when git cannot produce
    /// one: no commit, no recorded worktree, or a worktree already reclaimed.
    pub fn delivery_diff(&self, task: &TaskId) -> Result<Option<String>, RuntimeCoordinatorError> {
        let (repository_root, path, delivery) = {
            let Some(workdir) = self.supervisor_workdir_for(task)? else {
                return Ok(None);
            };
            let repository = lock_unpoisoned(&self.repository);
            let detail = repository.task_detail(task)?;
            let Ok(delivery) = serde_json::from_str::<DeliveryReport>(&detail.delivery_json) else {
                return Ok(None);
            };
            (workdir.clone(), workdir, delivery)
        };
        if delivery.commit.trim().is_empty() {
            return Ok(None);
        }
        // The branch the child recorded as its base is the intended comparison.
        // When it is unreachable, the commit's own parent is the honest fallback.
        let directory = if path.exists() { path } else { repository_root };
        let mut attempts: Vec<Vec<String>> = Vec::new();
        if !delivery.base_ref.trim().is_empty() {
            attempts.push(vec![
                "diff".into(),
                "--no-color".into(),
                format!("{}...{}", delivery.base_ref, delivery.commit),
            ]);
        }
        attempts.push(vec![
            "diff".into(),
            "--no-color".into(),
            format!("{}^", delivery.commit),
        ]);
        for args in attempts {
            if let Some(diff) = git_capture(&directory, &args) {
                return Ok(Some(truncate_diff(diff)));
            }
        }
        Ok(None)
    }

    pub async fn send_application_message(
        &self,
        session: &RootSessionId,
        sender: &TaskId,
        capability: &str,
        recipient: TaskId,
        message: String,
    ) -> Result<(), RuntimeCoordinatorError> {
        if message.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "message must be non-empty".into(),
            ));
        }
        self.authorize_application_root(session, sender, capability)?;
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        // Reuse supervisor adjacency and terminal-state checks without requiring
        // the daemon-worker-only message capability map.
        supervisor
            .send_user_message(sender, recipient.clone(), message.clone())
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        lock_unpoisoned(&self.repository).record_user_message(sender, &recipient, &message)?;
        Ok(())
    }

    /// Routes external task messages through the owning supervisor before
    /// recording an auditable mailbox row and runtime event.
    pub async fn send_message(
        &self,
        session: &RootSessionId,
        sender: &TaskId,
        worker_capability: &str,
        recipient: TaskId,
        message: String,
    ) -> Result<(), RuntimeCoordinatorError> {
        if message.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "message must be non-empty".into(),
            ));
        }
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        supervisor
            .can_send_worker_message(sender, worker_capability, &recipient)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        lock_unpoisoned(&self.repository).record_user_message(sender, &recipient, &message)?;
        supervisor
            .send_worker_message(sender, worker_capability, recipient, message)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        Ok(())
    }

    /// Resolves a task's owning session server-side so an external TUI/CLI
    /// user cannot impersonate an adjacent agent as the message sender.
    pub async fn send_user_override(
        &self,
        recipient: &TaskId,
        message: String,
    ) -> Result<(), RuntimeCoordinatorError> {
        if message.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "message must be non-empty".into(),
            ));
        }
        let session_id = lock_unpoisoned(&self.repository)
            .task_detail(recipient)?
            .session_id;
        let session = session_id.parse().map_err(|_| {
            RuntimeCoordinatorError::Supervisor("persisted task has an invalid session ID".into())
        })?;
        let supervisor = self.supervisor(&session)?;
        let mut supervisor = supervisor.lock().await;
        supervisor
            .can_accept_user_override(recipient)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        let message_id = MessageId::new();
        lock_unpoisoned(&self.repository).record_user_override_message_with_id(
            &message_id,
            recipient,
            &message,
        )?;
        supervisor
            .send_user_override_with_id(message_id, recipient.clone(), message)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        Ok(())
    }

    /// Waits without retaining the supervisor lock, allowing child lifecycle
    /// events and cancellation to continue while the parent is suspended.
    pub async fn wait_for_children(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        mode: WaitMode,
    ) -> Result<WaitOutcome, RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let mut updates = supervisor.lock().await.subscribe_updates();
        loop {
            if let Some(outcome) = supervisor.lock().await.wait_outcome(caller, mode) {
                return Ok(outcome);
            }
            updates.changed().await.map_err(|_| {
                RuntimeCoordinatorError::Supervisor("supervisor is no longer available".into())
            })?;
        }
    }

    /// Authenticates a caller for a child-scoped operation: either the
    /// application root capability or the caller's own worker capability.
    pub(super) async fn authorize_child_access(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        if self
            .authorize_application_root(session, caller, capability)
            .is_err()
        {
            let supervisor = self.supervisor(session)?;
            supervisor
                .lock()
                .await
                .can_use_worker_capability(caller, capability)
                .map_err(|_| {
                    RuntimeCoordinatorError::AuthorityDenied(
                        "child access capability is invalid".into(),
                    )
                })?;
        }
        Ok(())
    }

    /// Reads one task's detail, but only when it lies in the caller's own
    /// descendant subtree. Unlike `send_message`, a terminal target is fine:
    /// a parent learns a finished child's result through this path.
    pub async fn inspect_child_authorized(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
        target: &TaskId,
    ) -> Result<crate::repository::PersistedTaskDetail, RuntimeCoordinatorError> {
        self.authorize_child_access(session, caller, capability)
            .await?;
        let allowed = self
            .supervisor(session)?
            .lock()
            .await
            .is_descendant_of(caller, target);
        if !allowed {
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                "task is not a descendant of the caller".into(),
            ));
        }
        lock_unpoisoned(&self.repository)
            .task_detail(target)
            .map_err(RuntimeCoordinatorError::from)
    }

    /// Cancels one task, but only when it lies in the caller's own descendant
    /// subtree. Applies the same cancellation path `confirm_cancel` uses.
    pub async fn cancel_child_authorized(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
        target: &TaskId,
        recursive: bool,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.authorize_child_access(session, caller, capability)
            .await?;
        let allowed = self
            .supervisor(session)?
            .lock()
            .await
            .is_descendant_of(caller, target);
        if !allowed {
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                "task is not a descendant of the caller".into(),
            ));
        }
        self.cancel_task(session, target, recursive).await
    }

    pub async fn wait_for_children_authorized(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
        capability: &str,
        mode: WaitMode,
    ) -> Result<WaitOutcome, RuntimeCoordinatorError> {
        if self
            .authorize_application_root(session, caller, capability)
            .is_err()
        {
            let supervisor = self.supervisor(session)?;
            supervisor
                .lock()
                .await
                .can_use_worker_capability(caller, capability)
                .map_err(|_| {
                    RuntimeCoordinatorError::AuthorityDenied(
                        "wait_agent capability is invalid".into(),
                    )
                })?;
        }
        self.wait_for_children(session, caller, mode).await
    }

    pub async fn direct_children(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
    ) -> Result<Vec<TaskId>, RuntimeCoordinatorError> {
        Ok(self.child_completion_snapshot(session, caller).await?.0)
    }

    /// Reads the completion snapshot for `caller`'s direct children.
    ///
    /// Waits for the supervisor instead of `try_lock`: this is a pure read, and
    /// a briefly held guard means a turn is progressing, not that the request is
    /// invalid. Reporting contention as `invalid_state: supervisor is busy` broke
    /// the bounded wait path -- the timeout branch takes this snapshot to report
    /// partial completions, so a busy supervisor turned a legitimate timeout into
    /// a protocol error the caller could not act on.
    pub async fn child_completion_snapshot(
        &self,
        session: &RootSessionId,
        caller: &TaskId,
    ) -> Result<(Vec<TaskId>, Vec<CompletedChildReport>), RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let supervisor = supervisor.lock().await;
        Ok(supervisor.child_completion_snapshot(caller))
    }

    pub async fn mailbox_snapshot(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<Vec<MailboxMessage>, RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        let supervisor = supervisor.lock().await;
        let mailbox = supervisor
            .mailbox(task)
            .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?;
        Ok(mailbox.messages().to_vec())
    }
}
