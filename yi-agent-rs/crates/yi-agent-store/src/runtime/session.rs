use super::*;

impl RuntimeCoordinator {
    pub fn create_session(&self) -> Result<RootSessionId, RuntimeCoordinatorError> {
        self.create_session_with_objective("Root session objective not specified.".into())
    }

    /// Creates an isolated root session with an immutable initial objective.
    /// Scheduled fires use this rather than inheriting any interactive session.
    pub fn create_session_with_objective(
        &self,
        objective: String,
    ) -> Result<RootSessionId, RuntimeCoordinatorError> {
        self.create_session_with_objective_and_mode(objective, ChildWriteMode::Coding, None)
    }

    /// Creates an isolated root session with an immutable initial objective and
    /// an explicit workspace mode. A non-git application root passes
    /// `ReadOnly` so its root runs in place.
    pub fn create_session_with_objective_and_mode(
        &self,
        objective: String,
        workspace_mode: ChildWriteMode,
        inherited_sandbox: Option<yi_agent_core::InheritedSandbox>,
    ) -> Result<RootSessionId, RuntimeCoordinatorError> {
        self.create_session_root(
            objective,
            workspace_mode,
            inherited_sandbox,
            TaskRole::Execution,
            None,
        )
    }

    /// The one root-creation path, told explicitly whether the root is a session
    /// container, and optionally under a caller-chosen root id.
    ///
    /// A container root exists to own delegation: it never starts a daemon worker,
    /// so its historical `TaskState` says nothing about whether it may spawn. The
    /// role therefore has to be chosen here, at creation, and travel into both the
    /// in-memory supervisor and the row; deriving it later from `parent_id IS
    /// NULL`, a cwd or a managed classification is exactly what this feature
    /// removes.
    ///
    /// `root_id` lets a caller pin the identity; every embedded path passes `None`
    /// and lets the daemon mint its own.
    pub(super) fn create_session_root(
        &self,
        objective: String,
        workspace_mode: ChildWriteMode,
        inherited_sandbox: Option<yi_agent_core::InheritedSandbox>,
        role: TaskRole,
        root_id: Option<yi_agent_core::TaskId>,
    ) -> Result<RootSessionId, RuntimeCoordinatorError> {
        self.ensure_admitting()?;
        let session_id = RootSessionId::new();
        let mut supervisor = match role {
            TaskRole::SessionContainer => {
                AgentSupervisor::new_session_container_with_objective_and_root(
                    session_id.clone(),
                    objective.clone(),
                    root_id,
                )
            }
            TaskRole::Execution => AgentSupervisor::new_with_objective_and_root(
                session_id.clone(),
                objective.clone(),
                root_id,
            ),
        }
        .with_max_direct_children(self.max_direct_children);
        let root_id = supervisor.root_task_id().clone();
        supervisor.set_workspace_mode(&root_id, workspace_mode);
        if let Some(inherited_sandbox) = inherited_sandbox {
            supervisor.set_inherited_sandbox(&root_id, inherited_sandbox);
        }
        let root_attempt = supervisor
            .task(&root_id)
            .expect("new root task exists")
            .active_attempt()
            .clone();
        lock_unpoisoned(&self.repository).create_task_with_attempt_and_objective_and_role(
            &root_id,
            &session_id,
            &root_attempt.id,
            root_attempt.number,
            "queued",
            &objective,
            workspace_mode,
            None,
            inherited_sandbox,
            role,
        )?;
        lock_unpoisoned(&self.supervisors)
            .insert(session_id.clone(), Arc::new(AsyncMutex::new(supervisor)));
        Ok(session_id)
    }

    /// Creates a new autonomous root session bound to `workdir` and starts its
    /// worker. Every call creates a *new* session and root task; this method does
    /// not de-duplicate, so a caller that must not start the same objective twice
    /// de-duplicates on its own key before calling.
    ///
    /// The directory must already exist: it is observed, never created. Only the
    /// "exists" requirement is checked here; the "is a git worktree" requirement
    /// is enforced one level down, where the bound workdir is resolved by the
    /// workspace service at worker start.
    ///
    /// The only idempotency on this path is inside `start_worker`, which refuses
    /// to start a second worker for a root task that already owns one.
    pub async fn create_autonomous_session(
        &self,
        objective: String,
        workdir: PathBuf,
    ) -> Result<AutonomousSession, RuntimeCoordinatorError> {
        if objective.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "autonomous session objective must not be empty".into(),
            ));
        }
        if !workdir.is_dir() {
            return Err(RuntimeCoordinatorError::Supervisor(format!(
                "workdir does not exist: {}",
                workdir.display()
            )));
        }
        let session_id =
            self.create_session_with_objective_and_mode(objective, ChildWriteMode::Coding, None)?;
        let root_task_id = self.root_task_id(&session_id)?;
        {
            let handle = self.supervisor(&session_id)?;
            let mut supervisor = handle.lock().await;
            supervisor
                .set_workdir(&root_task_id, workdir)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
        }
        self.start_worker(&session_id, &root_task_id).await?;
        Ok(AutonomousSession {
            session_id,
            root_task_id,
        })
    }

    // This synchronous guard serializes the durable idempotency check and root
    // creation; it intentionally spans awaits to prevent duplicate roots.
    #[allow(clippy::await_holding_lock)]
    pub async fn attach_application_root(
        &self,
        idempotency_key: &str,
        requested_workspace: &Path,
        extra_roots: &[String],
        // Kept in the signature so the IPC request shape and every caller stay
        // unchanged; nothing in the store attributes an attach by a client run id
        // any more, because there is no guardian to vouch for one.
        _client_run_id: Option<&str>,
    ) -> Result<AttachedApplicationRoot, RuntimeCoordinatorError> {
        let _attach_guard = lock_unpoisoned(&self.application_root_attach_lock);
        self.ensure_admitting()?;
        if idempotency_key.trim().is_empty() {
            return Err(RuntimeCoordinatorError::Supervisor(
                "application root idempotency key is required".into(),
            ));
        }
        let service = self
            .factory
            .workspace_service_for_project(requested_workspace)
            .ok_or_else(|| {
                RuntimeCoordinatorError::Supervisor(
                    "application root workspace service is unavailable".into(),
                )
            })?;
        // A root never provisions a worktree: it runs in the project directory.
        let root_mode = ChildWriteMode::ReadOnly;
        let existing =
            lock_unpoisoned(&self.repository).application_root_attachment(idempotency_key)?;
        if let Some(existing) = existing {
            // Every durable write below belongs to the row that *created* the root,
            // so the key is read back from the row rather than assumed to be the one
            // this attach presented.
            let attachment_key = existing.idempotency_key.clone();
            // A root runs in place, so it keeps no workspace row: its project is
            // validated against the durable attachment record, and the in-place
            // position is synthesized from the requested project.
            if let Some(recorded) = existing.workspace_root.as_deref()
                && !self
                    .factory
                    .project_workspace_matches(requested_workspace, &recorded_workspace(recorded))
            {
                return Err(RuntimeCoordinatorError::Supervisor(
                    "application root workspace does not match its recorded repository".into(),
                ));
            }
            let workspace = service
                .read_only_workspace(None, &existing.root_task_id)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            self.remember_task_position(&existing.root_task_id, &workspace);
            if existing.state == "detached" {
                lock_unpoisoned(&self.repository).reattach_application_root(&attachment_key)?;
            }
            lock_unpoisoned(&self.application_root_workspace_services)
                .insert(existing.root_session_id.clone(), service);
            self.ensure_application_root_supervisor(&existing)?;
            // The roots are a session property recorded at creation; a
            // reconnect must read them back off the durable row rather than
            // trust the request (which may carry none), or a root rehydrated by
            // a replacement daemon would start its worker single-rooted. The
            // create branch below keeps the write: an attach never rewrites a
            // root set, it only restores what is already recorded.
            let recorded_roots =
                lock_unpoisoned(&self.repository).task_extra_roots(&existing.root_task_id)?;
            if !recorded_roots.is_empty() {
                self.supervisor(&existing.root_session_id)?
                    .lock()
                    .await
                    .set_extra_roots(
                        &existing.root_task_id,
                        recorded_roots.iter().map(PathBuf::from).collect(),
                    );
            }
            let capability = existing
                .capability_secret
                .clone()
                .unwrap_or_else(|| legacy_application_root_capability(&attachment_key));
            return Ok(AttachedApplicationRoot {
                session_id: existing.root_session_id,
                root_task_id: existing.root_task_id,
                message_capability: capability,
                workspace,
            });
        }

        let capability = new_application_root_capability();
        let capability_digest = digest_hex(&capability);
        // An application root IS the session container: it owns delegation and
        // never runs a daemon worker (design §4.1). Chosen at creation so the
        // supervisor and the row agree from the first instant; the pending
        // activation objective is only a placeholder for the first turn.
        let session_id = self.create_session_root(
            "TUI application root pending activation.".into(),
            root_mode,
            None,
            TaskRole::SessionContainer,
            None,
        )?;
        lock_unpoisoned(&self.application_root_workspace_services)
            .insert(session_id.clone(), service);
        let supervisor_handle = self.supervisor(&session_id)?;
        let mut supervisor = supervisor_handle.lock().await;
        let root_task_id = supervisor.root_task_id().clone();
        let attempt = supervisor
            .task(&root_task_id)
            .expect("root task exists")
            .active_attempt_id()
            .clone();
        let workspace = self
            .prepare_task_workspace(
                &mut supervisor,
                &session_id,
                &root_task_id,
                &attempt,
                root_mode,
            )?
            .ok_or_else(|| {
                RuntimeCoordinatorError::Supervisor(
                    "application root workspace service is unavailable".into(),
                )
            })?;
        lock_unpoisoned(&self.repository).record_application_root_attachment(
            idempotency_key,
            &session_id,
            &root_task_id,
            &capability_digest,
            &capability,
            &workspace.repository_root.to_string_lossy(),
        )?;
        // The linked roots are a property of the session, snapshotted here at
        // creation. The existing/reattach branch above returns before this
        // point precisely so a later attach cannot rewrite them. Guarded on an
        // empty set like every other durable seeding site: "no linked roots"
        // and "never wrote the column" are the same state, so an unlinked attach
        // must not issue `UPDATE tasks SET extra_roots = NULL` — the same rule
        // `spawn_child_with_objective` follows (see
        // `a_no_roots_spawn_issues_no_extra_roots_update`).
        if !extra_roots.is_empty() {
            lock_unpoisoned(&self.repository).set_task_extra_roots(&root_task_id, extra_roots)?;
        }
        // Left unguarded on purpose, unlike the SQL write above: `set_extra_roots`
        // with an empty set is exactly the "this root has no linked roots"
        // normalization (it removes the entry, a no-op for the freshly built
        // supervisor this branch always holds), so it issues no statement, costs
        // no branch, and keeps the supervisor's view explicitly equal to the
        // durable one. Seeded beside the row so the two agree from the first
        // instant: `start_worker` reads the roots off the supervisor, and a root
        // whose row said one thing while its worker was started with another
        // would be the one inconsistency nothing detects.
        supervisor.set_extra_roots(
            &root_task_id,
            extra_roots.iter().map(PathBuf::from).collect(),
        );
        Ok(AttachedApplicationRoot {
            session_id,
            root_task_id,
            message_capability: capability,
            workspace,
        })
    }

    pub(super) fn ensure_application_root_supervisor(
        &self,
        attachment: &crate::repository::ApplicationRootAttachment,
    ) -> Result<(), RuntimeCoordinatorError> {
        if lock_unpoisoned(&self.supervisors).contains_key(&attachment.root_session_id) {
            return Ok(());
        }
        let tasks = lock_unpoisoned(&self.repository)
            .application_root_hydration_tasks(&attachment.root_session_id)?;
        if tasks.is_empty() {
            return Err(RuntimeCoordinatorError::SessionNotFound(
                attachment.root_session_id.clone(),
            ));
        }
        let root_mode = ChildWriteMode::ReadOnly;
        let mut hydrated_supervisor = None;
        for task in tasks {
            let depth = match task.depth {
                0 => yi_agent_core::TaskDepth::Root,
                1 => yi_agent_core::TaskDepth::Child,
                2 => yi_agent_core::TaskDepth::Leaf,
                _ => {
                    return Err(RuntimeCoordinatorError::Supervisor(
                        "persisted application root task has an invalid depth".into(),
                    ));
                }
            };
            let (state, objective, completion_report) = hydrated_application_root_state(
                &task.state,
                &task.delivery_json,
                task.terminal_json.as_deref(),
            )?;
            // Task 1 之后 `hydrated_review_task` 把 attempt.delivery 固定为 None。
            // 终态交付行的 delivery_json 本身就是一份 DeliveryReport，必须在插入
            // 之后补回 attempt，否则重启会丢掉父级可见的 commit。
            let delivered: Option<DeliveryReport> =
                matches!(state, TaskState::Completed | TaskState::CompletedNoChanges)
                    .then(|| serde_json::from_str::<DeliveryReport>(&task.delivery_json).ok())
                    .flatten();
            let task_id = task.task_id.clone();
            let mut hydrated = AgentTask::hydrated_review_task(
                task.session_id.clone(),
                task_id.clone(),
                task.parent_id.clone(),
                depth,
                task.attempt_id.clone(),
                task.attempt_number,
                state,
            );
            // The role is restored from the row, never re-derived. Without this a
            // restarted daemon rebuilds a container as an Execution, and the
            // supervisor then refuses every spawn because the historical state
            // (stalled/completed/...) reads as a settled parent.
            hydrated
                .hydrate_session_role(task.role)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            if task.parent_id.is_none() {
                let mut supervisor =
                    AgentSupervisor::from_hydrated_review_root(hydrated, objective)
                        .with_max_direct_children(self.max_direct_children);
                // A ROOT hydrated here seeds NEITHER inheritance field: no
                // `set_inherited_sandbox` and no `set_extra_roots`. That is
                // deliberate, not an oversight: this root was created by
                // `attach_application_root`, whose create branch writes both the
                // row and the supervisor, and whose reattach branch reads the
                // roots back off the durable row. The read sites (`WorkerStart`
                // assembly) already fall back to "no roots" / "no sandbox", so a
                // root reaching here behaves exactly as an un-inherited session
                // does. The CHILD arm below is NOT symmetric with this one: it
                // seeds BOTH fields from the child's own row, because a child
                // rehydrated into a live daemon (supervisor reclaimed, daemon not
                // restarted, so `open()`'s recovery hydration never saw it) has no
                // other site that could restore them. Keep the two fields in
                // step: whichever arm seeds one must seed the other in the same
                // edit.
                supervisor.set_workspace_mode(&task_id, root_mode);
                hydrate_completion_report(&mut supervisor, task_id.clone(), completion_report)?;
                hydrated_supervisor = Some(supervisor);
            } else {
                let mode = lock_unpoisoned(&self.repository).task_workspace_mode(&task_id)?;
                let model = lock_unpoisoned(&self.repository).task_model(&task_id)?;
                let supervisor = hydrated_supervisor.as_mut().ok_or_else(|| {
                    RuntimeCoordinatorError::Supervisor(
                        "application root child has no hydrated root".into(),
                    )
                })?;
                supervisor
                    .insert_hydrated_review_child(hydrated, objective, mode, model)
                    .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
                // A child rehydrated here is one whose supervisor was reclaimed
                // while the daemon stayed up, so `open()`'s recovery hydration
                // never saw it: nothing else will restore what its row recorded,
                // and `start_worker` reads both values off the supervisor when it
                // assembles `WorkerStart`. Seeding after the insert is required —
                // `insert_hydrated_review_child` clears any stale entry for the id,
                // so the durable value must win. Both fields are seeded together
                // (see the note in the root arm above): a child that kept its
                // inherited sandbox but lost its roots would be exactly the silent
                // capability narrowing this feature exists to prevent.
                let roots = lock_unpoisoned(&self.repository).task_extra_roots(&task_id)?;
                if !roots.is_empty() {
                    supervisor.set_extra_roots(&task_id, roots.iter().map(PathBuf::from).collect());
                }
                let inherited_sandbox =
                    lock_unpoisoned(&self.repository).task_inherited_sandbox(&task_id)?;
                if let Some(inherited_sandbox) = inherited_sandbox {
                    supervisor.set_inherited_sandbox(&task_id, inherited_sandbox);
                }
                hydrate_completion_report(supervisor, task_id.clone(), completion_report)?;
            }
            if let Some(delivery) = delivered {
                let supervisor = hydrated_supervisor.as_mut().ok_or_else(|| {
                    RuntimeCoordinatorError::Supervisor(
                        "delivered application root task has no hydrated supervisor".into(),
                    )
                })?;
                hydrate_delivered_child(supervisor, &task_id, delivery)?;
            }
        }
        let mut supervisor = hydrated_supervisor.ok_or_else(|| {
            RuntimeCoordinatorError::Supervisor("application root hydration found no root".into())
        })?;
        // The tombstone is durable and must survive the restart that rehydrates the
        // root. Without this, a closed conversation would come back open: the row's
        // `closed` flag would still be 1, but the supervisor would hold no memory of
        // it, and every `spawn`/delivery check that reads the in-memory set would
        // answer "open".
        let closed = lock_unpoisoned(&self.repository)
            .session_container(&supervisor.root_task_id().clone())?
            .is_some_and(|record| record.closed);
        if closed {
            supervisor.hydrate_session_container_closed();
        }
        lock_unpoisoned(&self.supervisors).insert(
            attachment.root_session_id.clone(),
            Arc::new(AsyncMutex::new(supervisor)),
        );
        Ok(())
    }

    pub(super) fn authorize_application_root(
        &self,
        session: &RootSessionId,
        root_task: &TaskId,
        capability: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        let capability_digest = digest_hex(capability);
        let authorized = lock_unpoisoned(&self.repository).application_root_capability_matches(
            session,
            root_task,
            &capability_digest,
        )?;
        if !authorized {
            return Err(RuntimeCoordinatorError::AuthorityDenied(
                "application root capability is invalid".into(),
            ));
        }
        Ok(())
    }

    pub async fn activate_application_root(
        &self,
        session: &RootSessionId,
        root_task: &TaskId,
        capability: &str,
        objective: String,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.authorize_application_root(session, root_task, capability)?;
        // 会话容器的墓碑与历史状态是两件事：关闭是永久拒绝，历史只是证据。
        // 子 agent（Execution）不查容器记录，保持原有行为。
        let (role, closed) = {
            let repository = lock_unpoisoned(&self.repository);
            // A missing row defaults to `Execution`, mirroring
            // `authorize_application_root`'s role lookup. That call already
            // required the row, so this default is unreachable in practice; it is
            // here so this site cannot silently disagree with the rest of the
            // file about what a missing row means.
            let role = repository
                .task_role(root_task)
                .or_else(|error| match error {
                    RepositoryError::TaskNotFound { .. } => Ok(TaskRole::Execution),
                    other => Err(other),
                })?;
            let closed = if role == TaskRole::SessionContainer {
                repository
                    .session_container(root_task)?
                    .is_some_and(|record| record.closed)
            } else {
                false
            };
            (role, closed)
        };
        if role == TaskRole::SessionContainer && closed {
            return Err(RuntimeCoordinatorError::Supervisor(format!(
                "session {root_task} is closed"
            )));
        }
        let attempt = {
            let supervisor = self.supervisor(session)?;
            let supervisor = supervisor.lock().await;
            supervisor
                .task(root_task)
                .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
                .active_attempt_id()
                .clone()
        };
        let activated = lock_unpoisoned(&self.repository)
            .activate_application_root_once(root_task, &attempt, &objective)?;
        let supervisor = self.supervisor(session)?;
        let mut supervisor = supervisor.lock().await;
        if activated {
            supervisor
                .set_objective(root_task, objective)
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            sync_foreground_root_running(&mut supervisor, root_task)?;
            return Ok(());
        }

        let current_state = lock_unpoisoned(&self.repository).task_state(root_task)?;
        match current_state.as_str() {
            // 容器：历史状态只意味着「上一回合是怎么结束的」，不是「这个容器还在
            // 跑 worker」。它必须在 `"running"` / `"paused"` 之前匹配，否则
            // `paused`（`detach_application_root` 会写、re-attach 不清）会把历史
            // 改写成 `running` 并动 attempt —— 那正是本任务禁止的。这里只设
            // objective：不写库、不转状态、不开 attempt，也不碰
            // `sync_foreground_root_running`。
            _ if role == TaskRole::SessionContainer => {
                supervisor
                    .set_objective(root_task, objective)
                    .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
                Ok(())
            }
            // 只有 Execution 会走到这里：容器已经被上面那条 arm 接走了。
            // 不设 objective 是有意的 —— 第一回合拥有 objective，attempt 一旦
            // 开始跑，它的目标就是不可变的（见 `application_root_activation_keeps_the_first_objective`：
            // 第二次 activation 的 objective 不覆盖第一次）。容器没有这个语义：
            // 它的 objective 是「本回合的委派上下文」，所以每次 activation 都更新。
            "running" => {
                sync_foreground_root_running(&mut supervisor, root_task)?;
                Ok(())
            }
            "paused" => {
                lock_unpoisoned(&self.repository).transition_task_and_attempt(
                    root_task,
                    &attempt,
                    "running",
                    RuntimeEvent::TaskStarted,
                )?;
                sync_foreground_root_running(&mut supervisor, root_task)?;
                Ok(())
            }
            _ => Err(RuntimeCoordinatorError::Supervisor(format!(
                "application root cannot be activated from state {current_state}"
            ))),
        }
    }

    pub async fn detach_application_root(
        &self,
        session: &RootSessionId,
        root_task: &TaskId,
        capability: &str,
    ) -> Result<(), RuntimeCoordinatorError> {
        self.authorize_application_root(session, root_task, capability)?;
        let attempt = {
            let supervisor = self.supervisor(session)?;
            let mut supervisor = supervisor.lock().await;
            let attempt = supervisor
                .task(root_task)
                .ok_or_else(|| RuntimeCoordinatorError::Supervisor("task does not exist".into()))?
                .active_attempt_id()
                .clone();
            supervisor
                .pause_foreground_task(root_task, PauseReason("foreground TUI detached".into()))
                .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
            attempt
        };
        {
            let mut repository = lock_unpoisoned(&self.repository);
            repository.transition_task_and_attempt(
                root_task,
                &attempt,
                "paused",
                RuntimeEvent::TaskPaused,
            )?;
            repository.detach_application_root(session, root_task)?;
        }
        // The attachment is durably `detached` here, so a reclaimed root worktree
        // can never be observed as attached. The reclaim itself is seeded by the
        // IPC caller (see `ipc.rs`), because this method takes `&self` and cannot
        // clone the `Arc<RuntimeCoordinator>` a background thread needs.
        Ok(())
    }
}
