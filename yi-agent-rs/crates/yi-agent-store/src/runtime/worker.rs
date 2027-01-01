use super::*;

/// What one worker-admission call did.
///
/// `start_worker` collapses this to a plain `Result`, but the queue wake pass
/// needs the distinction: a permit the fair scheduler retained for a *different*
/// waiting child has to be followed by starting that child.
pub(super) enum WorkerStartOutcome {
    /// The requested task was started, or its start was settled another way
    /// (a recovery conflict blocks it and releases the permit).
    Started,
    /// The scheduler granted the resident permit to a different waiting child,
    /// so nothing was started for the requested task. The grantee has already
    /// left `resident_waiting` and holds the lease.
    GrantedElsewhere(TaskId),
}

impl RuntimeCoordinator {
    pub async fn start_worker(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<(), RuntimeCoordinatorError> {
        match self.admit_worker(session, task).await? {
            WorkerStartOutcome::Started => Ok(()),
            WorkerStartOutcome::GrantedElsewhere(grantee) => {
                // The permit was retained for another waiting child, so the
                // requested task was not admitted. Start the child that was --
                // a lease behind a queued task is a slot nothing can free -- and
                // still report this task's refusal, which is what every caller
                // already handles as "parked for capacity".
                self.start_granted_resident(&grantee).await;
                Err(RuntimeCoordinatorError::ResidentCapacityExhausted)
            }
        }
    }

    /// The single admission path, also reporting which resident child the fair
    /// scheduler granted the permit to.
    ///
    /// Every admission decision stays here: the only difference from
    /// `start_worker` is that a grant retained for another waiting child is
    /// reported instead of being collapsed into a capacity refusal, so the
    /// queue wake pass can start that child. `has_worker` and the
    /// `resident_leases` contain-check keep this safe to call again for a child
    /// that was just granted: it skips the admission block entirely and so can
    /// never grant a second time (no recursion, no double start).
    pub(super) async fn admit_worker(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<WorkerStartOutcome, RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        let supervisor_handle = self.supervisor(session)?;
        let mut supervisor = supervisor_handle.lock().await;
        let recovery_boundary = lock_unpoisoned(&self.recovery_contexts).get(task).cloned();
        if recovery_boundary
            .as_ref()
            .is_some_and(|context| !context.recovery_gated && !context.recovery_attested)
        {
            return Err(RuntimeCoordinatorError::Supervisor(
                "recovery-required task must be explicitly resumed".into(),
            ));
        }
        if supervisor.has_worker(task) {
            return Err(RuntimeCoordinatorError::Supervisor(
                "task already owns a worker".into(),
            ));
        }
        let is_subagent = !matches!(
            supervisor
                .task(task)
                .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
                .depth,
            yi_agent_core::TaskDepth::Root
        );
        let attempt = supervisor
            .task(task)
            .expect("worker task exists")
            .active_attempt_id()
            .clone();
        let workspace_mode = supervisor.workspace_mode(task);
        // Read once, and read EARLY: the role shapes the recovery probe and the
        // factory both, and a second read could observe a different value
        // mid-start. Reading before the resident-lease block keeps this new
        // fallible call above every `?` that would otherwise strand a lease.
        let subagent_role = lock_unpoisoned(&self.repository).task_subagent_role(task)?;
        let workspace_assignment = match self.prepare_task_workspace(
            &mut supervisor,
            session,
            task,
            &attempt,
            workspace_mode,
        ) {
            Ok(workspace) => workspace,
            Err(error) => {
                let reason = "workspace_provision_failed";
                let evidence = serde_json::to_string(&serde_json::json!({
                    "reason": reason,
                    "error": error.to_string(),
                }))
                .expect("workspace failure evidence is serializable");
                lock_unpoisoned(&self.repository).transition_task_and_attempt_with_terminal(
                    task,
                    &attempt,
                    "failed",
                    RuntimeEvent::TaskFailed,
                    &evidence,
                )?;
                // The failed row was written above, but the in-memory task is
                // still non-terminal: this reduce is what fails it, and it is
                // exactly that transition which can fire the parent-terminal
                // cascade. The returned ids therefore matter — a live
                // descendant is cancelled in memory here and no reconcile event
                // will ever report it again, so it must be persisted below or
                // it stays `running` while holding its leases. A reduce error
                // is not actionable (the task is already durably failed above)
                // and must not mask the real provisioning error.
                let cascaded = supervisor
                    .fail_task(task, error.to_string())
                    .unwrap_or_default();
                let victims = cascaded.into_iter().filter(|id| *id != *task).collect();
                drop(supervisor);
                self.persist_cascaded_tasks(victims)?;
                return Err(RuntimeCoordinatorError::Supervisor(error.to_string()));
            }
        };
        if is_subagent {
            let parent_id = supervisor
                .task(task)
                .expect("worker task exists")
                .parent_id
                .clone()
                .unwrap_or_else(|| task.clone());
            let already_admitted = lock_unpoisoned(&self.resident_leases).contains_key(task);
            if !already_admitted {
                let already_waiting = lock_unpoisoned(&self.resident_waiting).contains(task);
                let mut coordinator = lock_unpoisoned(&self.resource_coordinator);
                if !already_waiting {
                    coordinator.enqueue_with_priority_for_parent_at(
                        session.clone(),
                        parent_id,
                        task.clone(),
                        ResourceRequest {
                            scope: ResourceScope::Global,
                            key: "resident:global".into(),
                            mode: LeaseMode::Shared,
                            units: 1,
                            deadline: None,
                        },
                        AdmissionPriority::Normal,
                        Utc::now(),
                    );
                    lock_unpoisoned(&self.resident_waiting).insert(task.clone());
                }
                // Safe point: a save that landed while this task waited is
                // visible here, and one that lands after this grant must not
                // revoke a lease that already exists. The capacity is written
                // into the live coordinator, so the queued entries evaluated
                // below (including other tasks) use the same value.
                let limits = self.current_admission_limits()?;
                coordinator.set_capacity("resident:global", limits.resident_subagents);
                let Some(lease) = coordinator.grant_next("resident:global") else {
                    // Parked for capacity. The state machine never writes this
                    // wait state -- the task is already durably `queued`, and the
                    // only transition this path makes is the one to `running`,
                    // which a refusal does not reach -- so the queue deadline has
                    // to be armed here. `queued` exempts the attempt from the idle
                    // and wall clocks, which leaves `max_resource_wait_secs` as the
                    // only clock bounding it, and that clock needs a start time.
                    drop(coordinator);
                    lock_unpoisoned(&self.repository).arm_resource_wait_clock(
                        &attempt,
                        "resident:global",
                        Utc::now(),
                    )?;
                    return Err(RuntimeCoordinatorError::ResidentCapacityExhausted);
                };
                let admitted_task = lease.task_id.clone();
                lock_unpoisoned(&self.resident_waiting).remove(&admitted_task);
                lock_unpoisoned(&self.resident_leases)
                    .insert(admitted_task.clone(), lease.lease_id);
                lock_unpoisoned(&self.resident_tasks).insert(admitted_task.clone());
                drop(coordinator);
                if let Err(error) = self.persist_resident_cursor() {
                    self.release_resident_lease(&admitted_task);
                    return Err(error);
                }
                if admitted_task != *task {
                    // The scheduler retained the permit for a different waiting
                    // child (root/parent fairness). It holds a live lease, so the
                    // caller has to start it; `start_worker` reports it as a plain
                    // capacity refusal.
                    return Ok(WorkerStartOutcome::GrantedElsewhere(admitted_task));
                }
            }
        }
        let gate = recovery_boundary
            .as_ref()
            .filter(|context| context.recovery_gated)
            .cloned();
        if let Some(gate) = gate {
            match self.factory.preflight_recovery(WorkerRecoveryPreflight {
                task_id: task.clone(),
                attempt_id: attempt.clone(),
                context: gate.worker_context(),
            }) {
                WorkerRecoveryPreflightResult::Attested(attestation) => {
                    lock_unpoisoned(&self.repository).attest_recovery_gate(
                        task,
                        &attempt,
                        &attestation,
                    )?;
                    lock_unpoisoned(&self.recovery_contexts).remove(task);
                }
                WorkerRecoveryPreflightResult::Conflict(reason) => {
                    let affected = supervisor
                        .record_recovery_conflict(task, reason.clone())
                        .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
                    let evidence = serde_json::to_string(&serde_json::json!({
                        "reason": "recovery_conflict",
                        "evidence": reason,
                    }))
                    .expect("recovery conflict payload is serializable");
                    lock_unpoisoned(&self.repository).transition_task_and_attempt_with_terminal(
                        task,
                        &attempt,
                        "blocked",
                        RuntimeEvent::TaskBlocked,
                        &evidence,
                    )?;
                    // The durable row above covers `task` itself. Reducing the
                    // conflict also settled the task in memory (`Blocked` is a
                    // settled terminal), which cascaded its live descendants.
                    // `reconcile` skips tasks it already finds terminal, so
                    // these victims would otherwise stay `running` while
                    // holding leases. Persist and release them while the
                    // supervisor guard is still held, mirroring the watchdog
                    // path, so no concurrent retry can swap a victim's active
                    // attempt and defeat the guarded write.
                    let victims = affected.into_iter().filter(|id| id != task).collect();
                    self.persist_cascaded_tasks(victims)?;
                    lock_unpoisoned(&self.recovery_contexts).remove(task);
                    if is_subagent {
                        self.release_resident_lease(task);
                    }
                    return Ok(WorkerStartOutcome::Started);
                }
            }
        }
        let mut recovery_request = WorkerStart::new(task.clone(), attempt.clone(), session.clone());
        recovery_request = recovery_request.with_subagent_role(subagent_role);
        // The probe carries the mode for the same reason the start does: a
        // factory judges a `Coding` child by its worktree lease and a `ReadOnly`
        // child by its bare workspace. Left at the struct default (`ReadOnly`)
        // every resumed coding child would be recorded as a read-only
        // checkpoint, and the next restart would skip its Git verification.
        recovery_request = recovery_request.with_workspace_mode(workspace_mode);
        if let Some(workspace) = workspace_assignment.clone() {
            recovery_request = recovery_request.with_workspace(workspace);
        }
        // The probe used to carry no root set. Populate it from the supervisor so
        // this request is structurally consistent with the one the worker
        // actually starts from (`AgentSupervisor`'s assembly): the factory's
        // `recovery_context_for` sees the same view of the task, and a future
        // `WorkerStart` field has a defined answer here instead of silently
        // defaulting.
        recovery_request =
            recovery_request.with_extra_roots(supervisor.extra_roots(task).unwrap_or_default());
        let mut recovery_context = self.factory.recovery_context_for(&recovery_request);
        if workspace_assignment.is_none()
            && let Some(workspace) = supervisor
                .task(task)
                .expect("worker task exists")
                .workspace
                .as_ref()
        {
            recovery_context.workspace_lease_id = Some(format!("workspace:{workspace}"));
        }
        let admission = {
            lock_unpoisoned(&self.repository)
                .transition_task_and_attempt_with_recovery_context_and_resident_lease(
                    task,
                    &attempt,
                    "running",
                    RuntimeEvent::TaskStarted,
                    &recovery_context,
                    is_subagent.then_some("resident:global"),
                )
        };
        if let Err(error) = admission {
            if is_subagent {
                self.release_resident_lease(task);
            }
            return Err(RuntimeCoordinatorError::Repository(error));
        }
        lock_unpoisoned(&self.recovery_contexts).remove(task);
        let provider_turn_gate = self
            .provider_turn_admissions
            .as_ref()
            .and_then(|admissions| {
                self.provider_profile_id.as_ref().map(|profile_id| {
                    Arc::new(RuntimeProviderTurnGate {
                        admissions: Arc::clone(admissions),
                        root_id: session.clone(),
                        parent_id: supervisor
                            .task(task)
                            .expect("worker task exists")
                            .parent_id
                            .clone()
                            .unwrap_or_else(|| task.clone()),
                        task_id: task.clone(),
                        profile_id: profile_id.clone(),
                        supervisor: Arc::clone(&supervisor_handle),
                    }) as Arc<dyn ProviderTurnGate>
                })
            });
        let workspace_factory =
            workspace_assignment
                .clone()
                .map(|workspace| WorkspaceAssignedFactory {
                    inner: self.factory.as_ref(),
                    workspace,
                });
        let worker_factory: &dyn AgentWorkerFactory = workspace_factory
            .as_ref()
            .map(|factory| factory as &dyn AgentWorkerFactory)
            .unwrap_or_else(|| self.factory.as_ref());
        // The supervisor assembles the final `WorkerStart`, so the persisted role
        // is stamped on through the factory rather than at a call site.
        let role_assigned_factory = RoleAssignedFactory {
            inner: worker_factory,
            role: subagent_role,
        };
        let worker_factory: &dyn AgentWorkerFactory = &role_assigned_factory;
        let start_outcome = supervisor
            .start_worker_with_provider_turn_gate(worker_factory, task, provider_turn_gate)
            .await;
        if let Err(error) = start_outcome {
            let (message, affected) = match error {
                WorkerStartError::Factory { message, affected } => (message, affected),
                WorkerStartError::Catalogue(message) => (message, Vec::new()),
            };
            let terminal = serde_json::to_string(&serde_json::json!({
                "reason": "worker_start_failed",
                "error": message,
            }))
            .expect("worker start failure payload is serializable");
            lock_unpoisoned(&self.repository).transition_task_and_attempt_with_terminal(
                task,
                &attempt,
                "failed",
                RuntimeEvent::TaskFailed,
                &terminal,
            )?;
            // The factory failure cascaded every live descendant of `task` in
            // memory. `reconcile` skips tasks already terminal, so no event will
            // ever report them again: persist each victim from the id list the
            // supervisor returned, or it stays `running` while holding leases.
            let victims = affected.into_iter().filter(|id| id != task).collect();
            self.persist_cascaded_tasks(victims)?;
            if is_subagent {
                self.release_resident_lease(task);
            }
            return Err(RuntimeCoordinatorError::Supervisor(message));
        }
        Ok(WorkerStartOutcome::Started)
    }

    pub async fn retry_task(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        let supervisor = self.supervisor(session)?;
        let attempt = supervisor
            .lock()
            .await
            .retry_task(task)
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        {
            let mut repository = lock_unpoisoned(&self.repository);
            repository.activate_successor_attempt(
                task,
                &attempt.id,
                attempt.number,
                "queued",
                RuntimeEvent::TaskQueued,
                &self.subagent_timeout_policy,
            )?;
        }
        if self.factory.is_available() {
            self.start_worker(session, task).await?;
        }
        Ok(())
    }

    /// Resumes the children a daemon restart interrupted, once, at boot.
    ///
    /// The startup sweep parks every interrupted execution in
    /// `recovery_required`, which is terminal: nothing schedules it again, so
    /// without this it sits there forever and its parent waits on a child that
    /// can never answer. There are two honest outcomes and this applies whichever
    /// one is true:
    ///
    /// * the factory can run work, so the child is resumed and gets a fresh
    ///   attempt -- the delegation the user asked for continues by itself;
    /// * it cannot (or resuming fails), so the child is failed with a reason that
    ///   says *why*, which is the only form `wait_agent` / `inspect_agent` can
    ///   act on. A parked task that never reports is a hang, not a status.
    ///
    /// Supervisor state, not supervisor objects, is the source of truth here:
    /// boot has no supervisors yet (they are hydrated lazily when a host
    /// re-attaches), so the interrupted set has to come from the store.
    ///
    /// Only parked execution descendants are touched: the query selects
    /// `recovery_required` tasks below a root, so a conversation container that is
    /// merely idle is never mistaken for an interrupted child and churned.
    ///
    /// Never fails: this runs during startup, and refusing to boot because one
    /// child could not be tidied would be a worse outcome than a daemon that
    /// starts and reports what it could not recover.
    pub async fn auto_recover_interrupted_children(&self) {
        let interrupted = match lock_unpoisoned(&self.repository).interrupted_children() {
            Ok(interrupted) => interrupted,
            Err(error) => {
                tracing::warn!(%error, "could not list interrupted subagents at startup");
                return;
            }
        };
        if interrupted.is_empty() {
            return;
        }
        let resumable = self.factory.is_available();
        let mut resumed = 0usize;
        let mut failed = 0usize;
        for (session, task) in interrupted {
            // A resumed child is only worth starting under a supervisor that
            // exists; boot has none, so one is hydrated on demand. A factory that
            // cannot run work fails instead of instantiating a supervisor no
            // worker will ever be attached to.
            if resumable && self.ensure_attached_supervisor(&session).await {
                match self.resume_task(&session, &task).await {
                    Ok(()) => {
                        resumed += 1;
                        tracing::info!(%task, %session, "resumed an interrupted subagent after restart");
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(
                            %task,
                            %session,
                            %error,
                            "an interrupted subagent could not be resumed; failing it instead"
                        );
                    }
                }
            }
            if self.fail_interrupted_child(&session, &task).await {
                failed += 1;
            }
        }
        if resumed > 0 || failed > 0 {
            tracing::info!(
                resumed,
                failed,
                "startup recovery settled interrupted subagents"
            );
        }
    }

    /// Hydrates the supervisor for `session` from the store, if it is not there yet.
    ///
    /// Returns whether the session now has one. The supervisor a boot-time resume
    /// needs is the same one a host re-attach builds, so this deliberately routes
    /// through the one hydration path rather than constructing a second, subtly
    /// different supervisor for recovery, and restores the project workspace
    /// service and extra roots recorded on the attachment.
    pub(super) async fn ensure_attached_supervisor(&self, session: &RootSessionId) -> bool {
        if lock_unpoisoned(&self.supervisors).contains_key(session) {
            return true;
        }
        let attachment =
            lock_unpoisoned(&self.repository).application_root_attachment_for_session(session);
        let Ok(Some(attachment)) = attachment else {
            return false;
        };
        if let Some(workspace_root) = attachment.workspace_root.as_deref()
            && let Some(service) = self
                .factory
                .workspace_service_for_project(Path::new(workspace_root))
        {
            if let Ok(workspace) = service.read_only_workspace(None, &attachment.root_task_id) {
                self.remember_task_position(&attachment.root_task_id, &workspace);
            }
            lock_unpoisoned(&self.application_root_workspace_services)
                .insert(attachment.root_session_id.clone(), service);
        }
        if self
            .ensure_application_root_supervisor(&attachment)
            .is_err()
        {
            return false;
        }
        let recorded_roots =
            lock_unpoisoned(&self.repository).task_extra_roots(&attachment.root_task_id);
        if let Ok(recorded_roots) = recorded_roots
            && !recorded_roots.is_empty()
            && let Ok(supervisor) = self.supervisor(&attachment.root_session_id)
        {
            supervisor.lock().await.set_extra_roots(
                &attachment.root_task_id,
                recorded_roots.iter().map(PathBuf::from).collect(),
            );
        }
        true
    }

    /// Fails one interrupted child with a reason that names the restart, and
    /// persists both the task and its active attempt.
    ///
    /// `RecoveryRequired` has no outgoing edge in the state machine -- it is a
    /// parked, resumable state, and parking is the whole contract. So there is no
    /// "fail it in place" shortcut: the only legal route back to a settled state is
    /// `RecoveryRequired -> Queued -> Running -> Failed`, i.e. a successor attempt
    /// that is admitted and then dies at once. When a preceding `resume_task`
    /// already created that successor attempt and moved the task to `Queued` before
    /// failing to start a worker (for instance, resident capacity exhaustion), this
    /// finishes failing that successor attempt directly instead of calling
    /// `retry_task` a second time.
    ///
    /// Every step is mirrored in memory and in the repository, in the same order
    /// `resume_task` uses, so a reduce error can never leave the daemon holding a
    /// state the row disagrees with.
    pub(super) async fn fail_interrupted_child(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> bool {
        if !self.ensure_attached_supervisor(session).await {
            // Nothing can be said about a task whose session no longer hydrates;
            // the orphan sweep is the path that owns those rows.
            tracing::warn!(
                %task,
                %session,
                "an interrupted subagent belongs to a session that no longer hydrates; leaving it to the orphan sweep"
            );
            return false;
        }
        let Ok(supervisor) = self.supervisor(session) else {
            return false;
        };
        let mut supervisor = supervisor.lock().await;
        let Some(existing) = supervisor.task(task) else {
            return false;
        };
        let (attempt_id, needs_start) = match existing.state() {
            TaskState::RecoveryRequired(_) => {
                // Step 1: park -> queued, with a fresh attempt. This is the reducer's
                // own retry path, so the in-memory task and the successor id stay in
                // step.
                let Ok(successor) = supervisor.retry_task(task) else {
                    return false;
                };
                if lock_unpoisoned(&self.repository)
                    .activate_successor_attempt(
                        task,
                        &successor.id,
                        successor.number,
                        "queued",
                        RuntimeEvent::TaskQueued,
                        &self.subagent_timeout_policy,
                    )
                    .is_err()
                {
                    return false;
                }
                (successor.id, true)
            }
            TaskState::Queued => {
                // `resume_task` already activated a successor attempt and parked the
                // row in `recovery_gated`/`queued` before `start_worker` failed
                // without settling the task (e.g. resident capacity exhausted). Fail
                // that active attempt directly instead of trying to retry a non-terminal
                // task.
                (existing.active_attempt_id().clone(), true)
            }
            TaskState::Running => (existing.active_attempt_id().clone(), false),
            _ => {
                // Already settled into another terminal state (e.g. `start_worker`
                // failed the task itself when the factory returned a startup error).
                return false;
            }
        };
        // Step 2: queued -> running. `start_task` is the same admission a scheduled
        // worker gets; nothing starts a real worker here, the attempt is only being
        // advanced far enough to carry a terminal failure.
        if needs_start && supervisor.start_task(task).is_err() {
            return false;
        }
        let evidence = match serde_json::to_string(&serde_json::json!({
            "reason": "interrupted_by_restart",
            "error": INTERRUPTED_CHILD_MESSAGE,
        })) {
            Ok(evidence) => evidence,
            Err(_) => return false,
        };
        // Step 3: commit the failure on the active attempt. Leases the
        // interrupted attempt still held are released by this same transaction,
        // which is what stops a dead child from pinning a workspace.
        let committed = lock_unpoisoned(&self.repository)
            .transition_task_and_attempt_with_terminal(
                task,
                &attempt_id,
                "failed",
                RuntimeEvent::TaskFailed,
                &evidence,
            );
        // In memory the task is still `Running`, so the reducer will accept the
        // failure. Doing this even when the commit above reported an error keeps
        // the daemon's view terminal: a child reported as failed in memory while
        // its row still says queued is recoverable on the next open, whereas a
        // child left `Running` in memory with no worker is a hang.
        let cascaded = supervisor
            .fail_task(task, INTERRUPTED_CHILD_MESSAGE)
            .unwrap_or_default();
        let victims: Vec<TaskId> = cascaded.into_iter().filter(|id| id != task).collect();
        drop(supervisor);
        lock_unpoisoned(&self.recovery_contexts).remove(task);
        if committed.is_err() {
            // The successor guard could not match (a concurrent writer moved the
            // row), so force the label without the attempt guard. Losing the exact
            // attempt row is acceptable; leaving the task non-terminal is not.
            let forced = lock_unpoisoned(&self.repository).transition_task(
                task,
                "failed",
                RuntimeEvent::TaskFailed,
            );
            if forced.is_err() {
                tracing::warn!(
                    %task,
                    %session,
                    "could not persist the failure of an interrupted subagent"
                );
                return false;
            }
        }
        let _ = self.persist_cascaded_tasks(victims);
        tracing::info!(
            %task,
            %session,
            "failed an interrupted subagent that could not be resumed after restart"
        );
        true
    }

    /// Drains facts emitted by application workers and persists their reducer
    /// outcomes. Workers themselves never write task snapshots or events.
    pub async fn reconcile_worker_events(&self) -> Result<(), RuntimeCoordinatorError> {
        // Release anything a previous pass left waiting whose join has since
        // been proven. Without this, a proof that landed just after the bounded
        // wait would hold its lease until some unrelated event triggered another
        // pass.
        self.release_confirmed_stops();
        let supervisors = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut updates = Vec::new();
        let mut deliveries = Vec::new();
        let mut consumed_overrides = Vec::new();
        let mut watchdog_updates = Vec::new();
        // Stop proofs for every terminal task in this pass, keyed by task.
        let mut confirmations: HashMap<TaskId, StopConfirmation> = HashMap::new();
        // A failure in one session's supervisor (a wedged reducer, a delivery
        // that can no longer be routed to a terminal parent) must not discard
        // the transitions already collected from every other session: those
        // updates are persisted only after this loop, so an early `?` here
        // would silently un-complete other sessions' finished work and strand
        // their tasks. Remember the first error and keep walking.
        let mut first_error: Option<RuntimeCoordinatorError> = None;
        for supervisor in &supervisors {
            let mut supervisor = supervisor.lock().await;
            // Drain and persist trace facts before the reducer runs. Two
            // orderings are load-bearing here. Draining first is required
            // because a terminal or paused transition removes the worker from
            // `workers`, taking every fact it still buffers with it, so a
            // later drain would silently drop the terminal note that explains
            // why the worker stopped. Persisting in the same step, ahead of
            // the reducer and the transition collection below, keeps the
            // writes independent: a failure in either later stage can no
            // longer discard facts that this drain already took off the worker.
            if let Err(error) =
                self.persist_worker_trace_facts(supervisor.take_worker_trace_events())
            {
                first_error.get_or_insert(error);
                continue;
            }
            watchdog_updates.extend(supervisor.take_worker_watchdog_events());
            // Capture the stop proof *before* reconciling: the reducer drops the
            // handle on a terminal transition, and the proof is exactly what is
            // needed afterwards to decide whether the running lease may go.
            confirmations.extend(supervisor.worker_stop_confirmations());
            let changed = match supervisor.reconcile_worker_events() {
                Ok(changed) => changed,
                Err(error) => {
                    first_error
                        .get_or_insert(RuntimeCoordinatorError::Supervisor(error.to_string()));
                    continue;
                }
            };
            for task_id in changed {
                let task = supervisor.task(&task_id).expect("reconciled task exists");
                let state = task.state();
                let attempt = task.active_attempt_id().clone();
                if matches!(state, yi_agent_core::TaskState::Completed)
                    && let Some(delivery) = task.active_attempt().delivery.clone()
                {
                    // 交付即完成。交付的 commit 必须落库：`tasks.delivery_json`
                    // 是 ReadTaskDiff 与重启后父级可见交付的唯一来源，`deliveries`
                    // 行与父级通知也一并由这一笔事务写入。没有交付证据的 Completed
                    //（例如终端回放）走下面的普通终态路径。
                    deliveries.push((task_id, attempt, delivery));
                    continue;
                }
                let (state, event, terminal_json) = match state {
                    yi_agent_core::TaskState::Paused(_) => {
                        ("paused", RuntimeEvent::TaskPaused, None)
                    }
                    yi_agent_core::TaskState::Completed => {
                        ("completed", RuntimeEvent::TaskCompleted, None)
                    }
                    yi_agent_core::TaskState::CompletedNoChanges => (
                        "completed_no_changes",
                        RuntimeEvent::TaskCompleted,
                        Some(text_completion_terminal_json(
                            supervisor.completion_report(&task_id),
                        )?),
                    ),
                    yi_agent_core::TaskState::Blocked(reason) => (
                        "blocked",
                        RuntimeEvent::TaskBlocked,
                        reason
                            .0
                            .strip_prefix("recovery_conflict:")
                            .map(|_| r#"{"reason":"recovery_conflict"}"#.to_string()),
                    ),
                    yi_agent_core::TaskState::Cancelled(_) => {
                        ("cancelled", RuntimeEvent::TaskCancelled, None)
                    }
                    yi_agent_core::TaskState::BudgetExhausted(_) => (
                        "budget_exhausted",
                        RuntimeEvent::TaskBudgetExhausted,
                        Some(budget_exhausted_terminal_json(
                            supervisor.completion_report(&task_id),
                        )?),
                    ),
                    yi_agent_core::TaskState::Failed(failure) => (
                        "failed",
                        RuntimeEvent::TaskFailed,
                        Some(worker_failure_terminal_json(&failure.0)?),
                    ),
                    _ => continue,
                };
                updates.push((task_id, attempt, state, event, terminal_json));
            }
            consumed_overrides.extend(supervisor.pending_user_override_acks().iter().cloned());
        }
        for (task_id, update) in watchdog_updates {
            let mut repository = lock_unpoisoned(&self.repository);
            let attempt = repository.active_attempt_id(&task_id)?;
            let (
                turn_delta,
                token_delta,
                provider_retry_delta,
                tool_retry_delta,
                meaningful,
                usage_delta,
                last_provider_error,
            ) = match update {
                WorkerWatchdogEvent::ProviderUsage {
                    input_tokens,
                    output_tokens,
                    // cache write 本次不统计（用户口径只关注 input/output/cache read）。
                    // 保留在事件里是为了将来记账不需要再动上报链路。
                    cache_creation_tokens: _,
                    cache_read_tokens,
                } => (
                    1,
                    input_tokens.saturating_add(output_tokens),
                    0,
                    0,
                    false,
                    WatchdogTokenDelta {
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                    },
                    None,
                ),
                WorkerWatchdogEvent::ProviderRetry { last_error } => {
                    (0, 0, 1, 0, false, WatchdogTokenDelta::default(), last_error)
                }
                WorkerWatchdogEvent::ToolRetry => {
                    (0, 0, 0, 1, false, WatchdogTokenDelta::default(), None)
                }
                WorkerWatchdogEvent::MeaningfulProgress => {
                    (0, 0, 0, 0, true, WatchdogTokenDelta::default(), None)
                }
            };
            repository.record_watchdog_progress(
                &task_id,
                &attempt,
                turn_delta,
                token_delta,
                provider_retry_delta,
                tool_retry_delta,
                meaningful,
                Utc::now(),
                usage_delta,
                last_provider_error,
            )?;
        }
        for (task_id, message_id) in &consumed_overrides {
            lock_unpoisoned(&self.repository).mark_user_override_consumed(task_id, message_id)?;
            for supervisor in &supervisors {
                supervisor
                    .lock()
                    .await
                    .confirm_user_override_consumed(task_id, message_id);
            }
        }
        // 交付即终态：这里落库的是 `task_delivered`，它才是「已交付子任务」的终止
        // 标记（交付子任务不会再发 `task_completed`）。v14 只把历史 review 行改成
        // `task_completed`，不要因此改动新事件类型，否则重启的逐字事件断言会失效。
        // A terminal state is the *agent loop* finishing, not proof that its
        // thread and tool children are gone. The running lease therefore stays
        // held until an independent observer confirms the join; releasing it here
        // would let a new task write the same worktree while the old one is still
        // running.
        let mut awaiting_stop: Vec<TaskId> = Vec::new();
        for (task_id, attempt, delivery) in deliveries {
            lock_unpoisoned(&self.repository).record_delivery(&task_id, &attempt, &delivery)?;
            let confirmed = confirmations
                .get(&task_id)
                .is_some_and(StopConfirmation::is_stopped);
            if confirmed {
                self.release_resident_lease(&task_id);
            } else {
                self.remember_pending_stop(
                    &task_id,
                    &attempt.to_string(),
                    confirmations.get(&task_id),
                );
                awaiting_stop.push(task_id);
            }
        }
        for (task_id, attempt, state, event, terminal_json) in updates {
            {
                let mut repository = lock_unpoisoned(&self.repository);
                if let Some(terminal_json) = terminal_json {
                    repository.transition_task_and_attempt_with_terminal(
                        &task_id,
                        &attempt,
                        state,
                        event,
                        &terminal_json,
                    )?;
                } else {
                    repository.transition_task_and_attempt(&task_id, &attempt, state, event)?;
                }
            }
            // Drop `self.repository` before `release_resident_lease` (which locks
            // `self.resource_coordinator`). Holding `repository` while acquiring
            // `resource_coordinator` inverts `ProviderTurnAdmissions::acquire_now`'s
            // lock order and deadlocks the daemon reconcile loop.
            let confirmed = confirmations
                .get(&task_id)
                .is_some_and(StopConfirmation::is_stopped);
            if confirmed {
                self.release_resident_lease(&task_id);
            } else {
                // Any terminal state reached here is a non-steady one from the
                // worker's own account: a pause for draining, a cancellation, a
                // failure. The lease stays held until a join observer proves the
                // execution gone, so it is never silently freed forever.
                self.remember_pending_stop(
                    &task_id,
                    &attempt.to_string(),
                    confirmations.get(&task_id),
                );
                awaiting_stop.push(task_id);
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        // Give the observers a bounded chance to publish their joins before this
        // pass returns. Anything still unconfirmed stays in `pending_stops` and
        // keeps holding its lease -- including across the next pass.
        if !awaiting_stop.is_empty() {
            let _unconfirmed = self
                .await_confirmed_stops(&awaiting_stop, STOP_CONFIRMATION_GRACE)
                .await;
        }
        Ok(())
    }

    /// Persists drained worker trace facts in one repository transaction.
    ///
    /// Kept apart from the reducer and transition bookkeeping so that draining
    /// a worker's facts and committing them are a single step: a later `?` in
    /// the reconcile pass cannot lose facts already taken off a worker, and
    /// every supervisor's facts are committed before the reducer runs over the
    /// next supervisor.
    pub(super) fn persist_worker_trace_facts(
        &self,
        facts: Vec<(TaskId, TraceFact)>,
    ) -> Result<(), RuntimeCoordinatorError> {
        if facts.is_empty() {
            return Ok(());
        }
        let mut repository = lock_unpoisoned(&self.repository);
        for (task_id, fact) in facts {
            let payload = serde_json::to_string(&fact).map_err(RepositoryError::from)?;
            repository.append_trace(&task_id, trace_fact_kind(&fact), &payload)?;
        }
        Ok(())
    }

    pub async fn worker_cancellation(
        &self,
        session: &RootSessionId,
        task: &TaskId,
    ) -> Result<tokio_util::sync::CancellationToken, RuntimeCoordinatorError> {
        let supervisor = self.supervisor(session)?;
        supervisor
            .lock()
            .await
            .worker_cancellation(task)
            .ok_or_else(|| RuntimeCoordinatorError::Supervisor("worker does not exist".into()))
    }

    pub fn task_state(&self, task: &TaskId) -> Result<String, RuntimeCoordinatorError> {
        Ok(lock_unpoisoned(&self.repository).task_state(task)?)
    }

    /// Deletes the trace rows of terminal tasks past the retention window and
    /// returns how many rows went away.
    ///
    /// This is the daemon's maintenance entry point, called from the minute
    /// tick. The count is observability only: a wedged database is a caller
    /// concern, not a result this method can hide.
    pub fn prune_terminal_traces(
        &self,
        now: DateTime<Utc>,
    ) -> Result<usize, RuntimeCoordinatorError> {
        Ok(lock_unpoisoned(&self.repository).prune_terminal_traces(now)?)
    }
}
