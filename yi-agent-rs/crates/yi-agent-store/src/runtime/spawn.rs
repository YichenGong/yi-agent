use super::*;

impl RuntimeCoordinator {
    // The arguments mirror the IPC spawn request one-for-one; grouping them
    // would only move the field list.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_application_child(
        &self,
        session: &RootSessionId,
        parent: &TaskId,
        capability: &str,
        objective: String,
        workspace_mode: ChildWriteMode,
        model: Option<String>,
        workdir: Option<PathBuf>,
        thread_id: Option<String>,
        inherited_sandbox: Option<yi_agent_core::InheritedSandbox>,
        fork_token: Option<String>,
        subagent_role: Option<SubagentRole>,
    ) -> Result<TaskId, RuntimeCoordinatorError> {
        self.authorize_application_root(session, parent, capability)?;
        self.spawn_child_and_admit(
            session,
            parent,
            objective,
            workspace_mode,
            model,
            workdir,
            thread_id,
            inherited_sandbox,
            fork_token,
            subagent_role,
        )
        .await
    }

    pub async fn spawn_child(
        &self,
        session: &RootSessionId,
        parent: &TaskId,
    ) -> Result<TaskId, RuntimeCoordinatorError> {
        self.spawn_child_with_objective(
            session,
            parent,
            "Complete the delegated task.".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            // No conversation marker, no inherited sandbox, and no fork: this
            // legacy wrapper predates all three.
            None,
            None,
            None,
            None,
        )
        .await
    }

    /// Spawns a child and durably records it.
    ///
    /// `thread_id` is the conversation marker a UI groups subagents by. It is
    /// metadata only: it never gates admission or scheduling. An explicit value
    /// wins; otherwise the child inherits its parent's stored marker, read from
    /// the parent row so inheritance is transitive no matter which entry point
    /// created the intermediate task.
    ///
    /// `fork_token` names a completed fork upload. It is resolved BEFORE the
    /// child row is written: an unknown, incomplete, or mismatched token fails
    /// the spawn outright rather than admitting a child that silently lost its
    /// context.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_child_with_objective(
        &self,
        session: &RootSessionId,
        parent: &TaskId,
        objective: String,
        workspace_mode: ChildWriteMode,
        model: Option<String>,
        workdir: Option<PathBuf>,
        thread_id: Option<String>,
        inherited_sandbox: Option<yi_agent_core::InheritedSandbox>,
        fork_token: Option<String>,
        subagent_role: Option<SubagentRole>,
    ) -> Result<TaskId, RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        if lock_unpoisoned(&self.repository).queued_task_count()?
            >= Self::DEFAULT_GLOBAL_QUEUED_SUBAGENTS
        {
            return Err(RuntimeCoordinatorError::QueueCapacityExceeded);
        }
        let supervisor = self.supervisor(session)?;
        // Refuse a settled parent here, before `take_fork_messages` consumes the
        // upload: the supervisor enforces the same rule, but by then the token is
        // already gone and the caller's retry would fail with an unhelpful
        // "unknown token" instead of the real reason.
        //
        // An unparseable state falls through to the supervisor's authoritative
        // check rather than refusing: the pre-check is a guard, not the verdict,
        // and wrongly refusing a live parent is worse than one wasted upload.
        // An unknown parent must keep reporting `ParentNotFound` (not a bare SQL
        // "no rows" surfacing as `internal`), so a missing row simply falls
        // through to the supervisor, which owns that verdict.
        let parent_state = lock_unpoisoned(&self.repository).task_state(parent);
        // The role decides whether the historical state is an admission verdict:
        // for a `SessionContainer` it is history, for an `Execution` it is final.
        // The lookup is read inside the same pre-check so a container that is
        // merely stale is not refused, while an unknown/missing role falls
        // through to the supervisor's authoritative check.
        let parent_role = lock_unpoisoned(&self.repository).task_role(parent);
        if let Ok(parent_state) = parent_state
            && let Some(state) = TaskState::from_state_label(&parent_state)
            && !matches!(parent_role, Ok(TaskRole::SessionContainer))
            && classify_terminal(&state) == TerminalKind::Settled
        {
            return Err(RuntimeCoordinatorError::ParentSettled {
                state: parent_state,
            });
        }
        // The other half of the same rule: a container is exempt from its
        // *history*, not from an explicit close. The tombstone outranks the role,
        // so the pre-check reads it beside the role rather than trusting the
        // supervisor's in-memory copy, which a restart rebuilds from this row.
        if matches!(parent_role, Ok(TaskRole::SessionContainer))
            && lock_unpoisoned(&self.repository)
                .session_container(parent)
                .ok()
                .flatten()
                .is_some_and(|record| record.closed)
        {
            return Err(RuntimeCoordinatorError::ParentSettled {
                state: "session_closed".to_string(),
            });
        }
        // A parent names the directory from its own position, so a relative
        // workdir resolves against the parent's workdir, not the daemon's cwd
        // (which is unrelated to any task). Resolving before the spawn means the
        // supervisor stores the absolute path worker start will look up.
        let workdir = workdir.map(|workdir| self.resolve_parent_workdir(parent, &workdir));
        // A coding child needs a recoverable git position. Checked before the
        // task row is written: a refusal must not leave a queued ghost task the
        // caller can neither see nor clean up.
        //
        // Only directories that exist are judged. Without an explicit workdir the
        // child inherits the parent's remembered position, which is the directory
        // a coding child would actually write into; a position the factory
        // synthesizes at start time is not knowable here. A missing directory is
        // the parent's earlier mistake and keeps its own, more precise error from
        // `observe_workdir` rather than being reported as a git problem.
        let inherited_position = workdir.is_none().then(|| {
            self.remembered_task_position(parent)
                .map(|position| position.path)
        });
        let target = match (workdir.as_deref(), inherited_position) {
            (Some(workdir), _) => Some(workdir.to_path_buf()),
            (None, Some(position)) => position,
            (None, None) => None,
        };
        if workspace_mode == ChildWriteMode::Coding
            && let Some(target) = target.as_deref().filter(|target| target.is_dir())
        {
            coding_git_precondition(target).map_err(|reason| {
                // Canonicalized so the message names one path, not two spellings
                // of the same directory (`/var` vs `/private/var` on macOS): the
                // model quotes this back to the user and runs the remedy there.
                RuntimeCoordinatorError::CodingRequiresGit {
                    workdir: target
                        .canonicalize()
                        .unwrap_or_else(|_| target.to_path_buf()),
                    reason,
                }
            })?;
        }
        // A coding child must own its workdir exclusively while it is live:
        // two concurrent coding children in one directory clobber each other's
        // index and build artifacts and then fail at delivery on the sibling's
        // uncommitted files. The refusal happens here, before the supervisor
        // entry or the task row exists, so it cannot leave a ghost task.
        //
        // The admission guard is taken BEFORE the check and held until the row
        // is committed: without it two simultaneous spawns could both pass the
        // check before either registered as an occupant.
        let _coding_workdir_guard = if workspace_mode == ChildWriteMode::Coding {
            Some(self.coding_workdir_admission.lock().await)
        } else {
            None
        };
        if workspace_mode == ChildWriteMode::Coding
            && let Some(target) = target.as_deref()
        {
            let canonical_target = target
                .canonicalize()
                .unwrap_or_else(|_| target.to_path_buf());
            if let Some(occupying_task) = self
                .find_active_coding_workdir_occupant(&canonical_target)
                .await
            {
                return Err(RuntimeCoordinatorError::CodingWorkdirInUse {
                    workdir: canonical_target,
                    occupying_task,
                });
            }
            // A dirty workdir is refused last, deliberately: while a coding
            // sibling is live the uncommitted edits in this directory are the
            // sibling's own work, so `CodingWorkdirInUse` must name the occupant
            // rather than blaming the parent for dirt it did not leave.
            //
            // Refused before `observe_workdir` and before the row INSERT: a
            // worktree the parent forgot to clean must fail here, while the
            // parent can still act on it, not after a whole run has burned
            // tokens and failed at delivery.
            if let Some(dirty_summary) = coding_workdir_dirty_summary(&canonical_target) {
                return Err(RuntimeCoordinatorError::CodingWorkdirDirty {
                    workdir: canonical_target,
                    dirty_summary,
                });
            }
        }
        // Validate a parent-prepared workdir BEFORE anything is mutated.
        //
        // The parent prepares the directory (`git worktree add`) and hands over
        // its path; the daemon only observes it. A bad path must fail the spawn
        // rather than defer to worker start, so the parent learns immediately
        // that its workdir was not usable -- and it must fail here, before the
        // supervisor spawn and the row INSERT, because a `?` after either of
        // those leaves an orphan: a supervisor entry nobody committed and a
        // `queued` row no worker will ever start, which the watchdog later
        // marks `stalled`. One bad path per spawn would otherwise litter a busy
        // session with ghost tasks.
        //
        // Read-only children are exempt: `prepare_task_workspace` ignores a
        // read-only task's `workdir` entirely and inherits the nearest
        // ancestor's position, so validating a directory that will never be used
        // only manufactures a failure unrelated to what the task does.
        //
        // `register_prepared` is deferred until after the writes commit, so the
        // workspace is only recorded as prepared once the row that will use it
        // exists. (Note `observe_workdir` itself may already cache the
        // observation; that cache entry is never the thing a later failure
        // depends on, and it is not an orphan task.)
        let observed_workspace: Option<(Arc<dyn WorkerWorkspaceService>, WorkerWorkspace)> =
            if workspace_mode == ChildWriteMode::Coding
                && let Some(workdir) = workdir.as_deref()
            {
                let service = self.factory.default_workspace_service().ok_or_else(|| {
                    RuntimeCoordinatorError::Supervisor(
                        "coding child requires a prepared-workspace service".into(),
                    )
                })?;
                let observed = service
                    .observe_workdir(workdir)
                    .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
                Some((service, observed))
            } else {
                None
            };
        // Resolve the marker before the child row is written so the inherited
        // value lands in the same INSERT as the row: there is no intermediate
        // state in which the task exists but its marker does not.
        let thread_id = thread_id.or_else(|| {
            lock_unpoisoned(&self.repository)
                .task_thread_id(parent)
                .ok()
                .flatten()
        });
        // Taken before the child row so an unusable token is an explicit refusal
        // rather than a child that exists without the context it was promised.
        // A failed take deliberately leaves the upload untouched on the
        // coordinator: `take_fork_messages` promises a foreign caller cannot
        // destroy the owner's live upload, so this path must not blind-abort it.
        let fork_messages = match fork_token.as_deref() {
            Some(token) => Some(self.take_fork_messages(token, session, parent)?),
            None => None,
        };
        // The parent's root set, read before the child row is written so the
        // inherited set can be handed to the seeding sites below as one value.
        // The value is NOT atomic with the row: `create_child_task_with_attempt_and_objective`
        // has no `extra_roots` parameter, so the row is INSERTed first and the set
        // is written by the guarded UPDATE further down. A crash in that window
        // leaves the child row at `extra_roots = NULL`: the child (and every task
        // later spawned beneath it, since each spawn reads its own parent's row)
        // then runs single-rooted. That asymmetry with `inherited_sandbox` (which
        // rides in the same INSERT) is deliberate here: threading the column
        // through the INSERT would touch every call site for a window that needs a
        // crash between two adjacent statements.
        let parent_extra = lock_unpoisoned(&self.repository)
            .task_extra_roots(parent)
            .unwrap_or_default();
        let child_extra = resolve_extra_roots(None, Some(&parent_extra));
        let (child, depth, attempt) = {
            let mut supervisor = supervisor.lock().await;
            // Read while holding the supervisor: the limit and the spawn that
            // consumes it must be one decision, otherwise a save landing
            // between them would be applied to the wrong admission.
            let limits = self.current_admission_limits()?;
            supervisor.set_max_direct_children(usize::from(limits.direct_children));
            let child = supervisor.spawn_with_objective(
                parent.clone(),
                yi_agent_core::subagent::worker::SpawnRequest::new(
                    objective.clone(),
                    workspace_mode,
                    workdir.clone(),
                ),
            )?;
            let depth = match supervisor
                .task(&child)
                .expect("newly spawned task exists")
                .depth
            {
                yi_agent_core::TaskDepth::Root => 0,
                yi_agent_core::TaskDepth::Child => 1,
                yi_agent_core::TaskDepth::Leaf => 2,
            };
            let attempt = supervisor
                .task(&child)
                .expect("newly spawned task exists")
                .active_attempt()
                .clone();
            if let Some(inherited_sandbox) = inherited_sandbox {
                supervisor.set_inherited_sandbox(&child, inherited_sandbox);
            }
            // Guarded like every other seeding site: an empty set means the same
            // as "never set" (`set_extra_roots` would remove the entry anyway),
            // so skipping the call keeps a no-roots spawn free of any new
            // in-memory write and of the redundant statement below.
            if !child_extra.is_empty() {
                supervisor.set_extra_roots(&child, child_extra.iter().map(PathBuf::from).collect());
            }
            if let Some(fork) = fork_messages {
                supervisor.set_fork_messages(&child, fork);
            }
            (child, depth, attempt)
        };
        // The commit step. Admission is re-checked immediately before the row is
        // written, so a spawn cannot slip into a task tree that a concurrent
        // drain closed between the early check and the write.
        //
        // A refusal here still has the child in the supervisor, and no row will
        // ever describe it. Abandoning it is the only honest outcome: keeping it
        // would make work enumerable that was never admitted, and the drain's
        // reclamation would chase a task that does not exist durably.
        if let Err(error) = self.ensure_admitting() {
            supervisor
                .lock()
                .await
                .abandon_uncommitted_task(&child)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            return Err(error);
        }
        // Bound first so the repository guard is dropped at the semicolon. Holding
        // it in the `if let` scrutinee would keep a `std::sync::MutexGuard` alive
        // across the `.await` below, making the whole future non-`Send`.
        let created = lock_unpoisoned(&self.repository)
            .create_child_task_with_attempt_and_objective(
                &child,
                session,
                parent,
                depth,
                &attempt.id,
                attempt.number,
                "queued",
                &objective,
                workspace_mode,
                model.clone(),
                thread_id.as_deref(),
                inherited_sandbox,
                // The role rides in the same INSERT as the row so the child never
                // exists durably without the routing its caller asked for: a failed
                // write rolls back whole instead of leaving a queued task nobody
                // owns.
                subagent_role,
                // The attempt's watchdog limits are resolved from the coordinator's
                // subagent timeout policy and the task's mode/role right here, and
                // persisted with the row.
                &self.subagent_timeout_policy,
            );
        if let Err(error) = created {
            // The child was built in the supervisor but no row describes it.
            // Abandoning it is the only honest outcome: leaving it would make work
            // enumerable that was never admitted.
            supervisor
                .lock()
                .await
                .abandon_uncommitted_task(&child)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            return Err(RuntimeCoordinatorError::Repository(error));
        }
        // The row exists: the new child is now the directory's durable occupant,
        // so the admission guard has served its purpose.
        drop(_coding_workdir_guard);
        // Persisted beside the row above: an inherited set that lived only in
        // memory would be lost on restart while the row survived, and the two
        // would silently disagree. Skipped when empty so a no-roots spawn
        // issues no statement beyond the pre-change ones (the row's column is
        // already NULL by default) — the baseline stays literally untouched.
        if !child_extra.is_empty() {
            lock_unpoisoned(&self.repository).set_task_extra_roots(&child, &child_extra)?;
        }
        // Auto-registration, deferred until the row exists: the parent prepares
        // the directory and hands over its path, and this records that position
        // for worker start. Observation already happened at the top of the
        // spawn, so a bad path never reaches here. Read-only children were
        // exempt there and stay exempt: `prepare_task_workspace` ignores their
        // `workdir` entirely.
        if let Some((service, observed)) = observed_workspace {
            service.register_prepared(&observed);
        }
        if let Some(model) = model {
            supervisor.lock().await.set_model(&child, model);
        }
        Ok(child)
    }

    /// Performs non-blocking scheduler admission after the task has been
    /// durably queued. A capacity wait is represented by the existing queued
    /// state; a real application worker starts immediately when capacity is
    /// available.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_child_and_admit(
        &self,
        session: &RootSessionId,
        parent: &TaskId,
        objective: String,
        workspace_mode: ChildWriteMode,
        model: Option<String>,
        workdir: Option<PathBuf>,
        thread_id: Option<String>,
        inherited_sandbox: Option<yi_agent_core::InheritedSandbox>,
        fork_token: Option<String>,
        subagent_role: Option<SubagentRole>,
    ) -> Result<TaskId, RuntimeCoordinatorError> {
        let child = self
            .spawn_child_with_objective(
                session,
                parent,
                objective,
                workspace_mode,
                model,
                workdir,
                thread_id,
                inherited_sandbox,
                fork_token,
                subagent_role,
            )
            .await?;
        if self.factory.is_available() {
            match self.start_worker(session, &child).await {
                Ok(()) | Err(RuntimeCoordinatorError::ResidentCapacityExhausted) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(child)
    }

    /// An active coding child anywhere in the daemon that already occupies
    /// `canonical_target`, if any.
    ///
    /// Only a live coding child can conflict: settled (and recovery-parked)
    /// tasks no longer write the directory, so serial reuse stays allowed.
    /// Roots are excluded because a root never runs exclusive-worktree
    /// delivery; counting one would refuse a child that reuses its own
    /// project directory.
    ///
    /// Supervisors are locked one at a time and released before the next, so
    /// this never holds two supervisor guards at once and cannot deadlock
    /// against a caller that already owns one.
    async fn find_active_coding_workdir_occupant(&self, canonical_target: &Path) -> Option<TaskId> {
        let supervisors: Vec<Arc<AsyncMutex<AgentSupervisor>>> = lock_unpoisoned(&self.supervisors)
            .values()
            .cloned()
            .collect();
        for supervisor_arc in supervisors {
            let supervisor = supervisor_arc.lock().await;
            for task_id in supervisor.task_ids() {
                let Some(task) = supervisor.task(&task_id) else {
                    continue;
                };
                if task.parent_id.is_none() {
                    continue;
                }
                if supervisor.workspace_mode(&task_id) != ChildWriteMode::Coding {
                    continue;
                }
                if classify_terminal(task.state()) != TerminalKind::NonTerminal {
                    continue;
                }
                let occupant_dir = supervisor.spawn_workdir(&task_id).or_else(|| {
                    self.remembered_task_position(&task_id)
                        .map(|workspace| workspace.path)
                });
                let Some(occupant_dir) = occupant_dir else {
                    continue;
                };
                let canonical_occupant = occupant_dir.canonicalize().unwrap_or(occupant_dir);
                if canonical_occupant == canonical_target {
                    return Some(task_id);
                }
            }
        }
        None
    }

    /// Resolves a spawn `workdir` the way the parent meant it: an absolute path
    /// stands alone, a relative one is taken from the parent task's own workdir.
    pub(super) fn resolve_parent_workdir(&self, parent: &TaskId, workdir: &Path) -> PathBuf {
        if workdir.is_absolute() {
            return workdir.to_path_buf();
        }
        self.remembered_task_position(parent)
            .map(|position| position.path.join(workdir))
            .unwrap_or_else(|| workdir.to_path_buf())
    }

    /// Records the model name a worker resolved for `task_id`.
    ///
    /// Best-effort from the caller's point of view: it is display metadata for
    /// the task list, so a missing row is not an error (the task may have settled
    /// between resolution and this write).
    pub fn set_task_model(
        &self,
        task_id: &TaskId,
        model: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        lock_unpoisoned(&self.repository).set_task_model(task_id, model)?;
        Ok(())
    }

    /// The model name recorded for `task_id`, if a worker has resolved one.
    pub fn task_model(&self, task_id: &TaskId) -> Result<Option<String>, RuntimeCoordinatorError> {
        Ok(lock_unpoisoned(&self.repository).task_model(task_id)?)
    }

    /// The subagent role recorded for `task_id`, or `None` for a generic child.
    pub fn task_subagent_role(
        &self,
        task_id: &TaskId,
    ) -> Result<Option<SubagentRole>, RuntimeCoordinatorError> {
        Ok(lock_unpoisoned(&self.repository).task_subagent_role(task_id)?)
    }

    /// Rewrites the recorded subagent role for `task_id`.
    pub fn set_task_subagent_role(
        &self,
        task_id: &TaskId,
        role: Option<SubagentRole>,
    ) -> Result<(), RuntimeCoordinatorError> {
        lock_unpoisoned(&self.repository).set_task_subagent_role(task_id, role)?;
        Ok(())
    }

    pub(super) fn workspace_service_for(
        &self,
        session: &RootSessionId,
    ) -> Option<Arc<dyn WorkerWorkspaceService>> {
        lock_unpoisoned(&self.application_root_workspace_services)
            .get(session)
            .cloned()
            .or_else(|| self.workspace_service.clone())
    }

    /// The nearest ancestor task's workspace, if any, walking `parent_id`
    /// upward. Used as the read-only execution root so a read-only child sees
    /// its parent's current view rather than a clean baseline.
    /// The workdir a task was given at spawn time, read from its live supervisor.
    ///
    /// Best-effort: a supervisor that is busy or gone yields `None` rather than
    /// blocking, because the only caller renders a delivery diff.
    pub(super) fn supervisor_workdir_for(
        &self,
        task: &TaskId,
    ) -> Result<Option<std::path::PathBuf>, RuntimeCoordinatorError> {
        let session = {
            let repository = lock_unpoisoned(&self.repository);
            repository
                .task_detail(task)?
                .session_id
                .parse::<RootSessionId>()
        };
        let Ok(session) = session else {
            return Ok(None);
        };
        let supervisor = lock_unpoisoned(&self.supervisors).get(&session).cloned();
        let Some(supervisor) = supervisor else {
            return Ok(None);
        };
        let Ok(supervisor) = supervisor.try_lock() else {
            return Ok(None);
        };
        Ok(supervisor.spawn_workdir(task))
    }

    pub(super) fn nearest_ancestor_workspace(
        &self,
        supervisor: &AgentSupervisor,
        task: &TaskId,
    ) -> Result<Option<WorkerWorkspace>, RuntimeCoordinatorError> {
        let mut current = supervisor
            .task(task)
            .and_then(|task| task.parent_id.clone());
        while let Some(ancestor) = current {
            // A parent's position is the workdir it runs in, remembered in the
            // supervisor. Nothing is persisted, so an ancestor with no workdir
            // has simply not run yet.
            if let Some(workdir) = supervisor.spawn_workdir(&ancestor) {
                return Ok(Some(in_place_workspace_at(workdir.clone(), workdir)));
            }
            current = supervisor
                .task(&ancestor)
                .and_then(|task| task.parent_id.clone());
        }
        Ok(None)
    }

    pub(super) fn prepare_task_workspace(
        &self,
        supervisor: &mut AgentSupervisor,
        session: &RootSessionId,
        task: &TaskId,
        attempt: &AttemptId,
        workspace_mode: ChildWriteMode,
    ) -> Result<Option<WorkerWorkspace>, RuntimeCoordinatorError> {
        let Some(provider) = self.workspace_service_for(session) else {
            return Ok(None);
        };
        // A coding task runs where its parent prepared it, when the parent handed
        // over a `workdir`. Without one it runs in place: the runtime resolves a
        // path, it never creates a directory. A read-only task inherits the
        // nearest ancestor's path.
        if workspace_mode == ChildWriteMode::ReadOnly {
            // A read-only task runs in place: it inherits the nearest ancestor's
            // path and records no workspace of its own.
            let parent = self.nearest_ancestor_workspace(supervisor, task)?;
            let workspace = provider
                .read_only_workspace(parent.as_ref(), task)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            supervisor
                .assign_workspace(task, workspace.lease_id.clone())
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            self.remember_task_position(task, &workspace);
            return Ok(Some(workspace));
        }
        // A coding task runs where its parent prepared it, when the parent handed
        // over a `workdir`; without one it falls back to an in-place path. Either
        // way the runtime resolves a path, it never creates a directory.
        let workspace = match supervisor.spawn_workdir(task) {
            Some(workdir) => provider.workspace_in(task, &workdir),
            None => provider.in_place_workspace(session, task, attempt),
        }
        .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        // The position lives only in the supervisor: nothing about it is
        // persisted, so there is no row to write and no worktree to own.
        supervisor
            .assign_workspace(task, workspace.lease_id.clone())
            .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        self.remember_task_position(task, &workspace);
        Ok(Some(workspace))
    }

    /// Remembers where a task runs for this process's lifetime.
    pub(super) fn remember_task_position(&self, task: &TaskId, workspace: &WorkerWorkspace) {
        lock_unpoisoned(&self.task_positions).insert(task.clone(), workspace.clone());
    }

    /// The position a task was last given in this process, if any.
    pub(super) fn remembered_task_position(&self, task: &TaskId) -> Option<WorkerWorkspace> {
        lock_unpoisoned(&self.task_positions).get(task).cloned()
    }
}
