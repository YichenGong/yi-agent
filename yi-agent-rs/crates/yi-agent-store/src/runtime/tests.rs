//! Inline unit tests for the runtime coordinator, moved verbatim from `runtime.rs`.

use super::*;

#[cfg(test)]
mod lock_unpoisoned_tests {
    use super::*;

    /// A panic elsewhere must not turn every later coordinator call into a panic.
    ///
    /// Mutex poisoning is the only way a single failed thread can keep failing
    /// work it never touched: the guard is "poisoned" because a panic unwound
    /// while it was held, and every subsequent `lock()` returns `Err` for a
    /// critical section whose data is still intact.
    #[test]
    fn a_poisoned_mutex_is_recoverable() {
        let mutex = std::sync::Arc::new(Mutex::new(7u32));
        let poisoner = std::sync::Arc::clone(&mutex);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock().unwrap();
            panic!("a worker panicked while holding the guard");
        })
        .join();
        assert!(mutex.lock().is_err(), "precondition: the mutex is poisoned");

        assert_eq!(
            *lock_unpoisoned(&mutex),
            7,
            "the data written before the panic must still be reachable"
        );
        // And it keeps working: the guard must not leave it poisoned forever.
        *lock_unpoisoned(&mutex) = 8;
        assert_eq!(*lock_unpoisoned(&mutex), 8);
    }
}

#[cfg(test)]
mod provider_turn_admission_tests {
    use super::*;

    #[test]
    fn worker_failure_terminal_evidence_is_bounded_without_splitting_utf8() {
        let message = format!("{}終", "x".repeat(4 * 1024));
        let terminal = worker_failure_terminal_json(&message).unwrap();
        let payload: serde_json::Value = serde_json::from_str(&terminal).unwrap();
        assert_eq!(payload["reason"], "worker_failed");
        assert_eq!(payload["error"].as_str().unwrap(), "x".repeat(4 * 1024));
    }

    fn test_repository(root: &RootSessionId, tasks: &[TaskId]) -> Arc<Mutex<RuntimeRepository>> {
        let mut repository = RuntimeRepository::open(":memory:").unwrap();
        for task in tasks {
            repository.create_task(task, root, "running").unwrap();
        }
        Arc::new(Mutex::new(repository))
    }

    /// A worker that is watchdog-killed while holding (or parked on) a
    /// provider-turn slot must not keep that slot.
    ///
    /// The production failure this pins: a subagent dies as `stalled`, its
    /// `llm:<profile>` permit is never released, and every later subagent in
    /// every session blocks on a pool that is permanently short one permit
    /// until the daemon restarts. The leak is purely in-process: the watchdog
    /// transaction already releases the durable `resource_leases` row, so
    /// asserting on the database would pass even while the daemon is wedged.
    ///
    /// The slot is leaked in its `assigned` shape, which is the one a queued
    /// request turns into the moment *another* task's admission draws the
    /// permit on its behalf. `release_resident_lease` already cleared queued
    /// requests, so the queued shape is not enough to observe the bug; the
    /// parked grant is.
    #[tokio::test]
    async fn watchdog_terminal_releases_provider_turn_admission() {
        struct ProfileFactory;

        impl AgentWorkerFactory for ProfileFactory {
            fn provider_profile_id(&self) -> Option<String> {
                Some("test".into())
            }

            fn start(
                &self,
                request: WorkerStart,
            ) -> futures::future::BoxFuture<
                'static,
                Result<WorkerHandle, yi_agent_core::subagent::worker::WorkerError>,
            > {
                Box::pin(async move { Ok(WorkerHandle::new(request.cancellation)) })
            }
        }

        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(&database, Arc::new(ProfileFactory)).unwrap();
        // One provider permit, and no coordination pool to borrow from: a
        // saturated regular pool must stay saturated instead of silently
        // drawing the reserved coordination slot.
        {
            let mut resources = lock_unpoisoned(&coordinator.resource_coordinator);
            resources.set_capacity("llm:test", 0);
            resources.set_capacity("llm-coordination:test", 0);
        }

        let session = coordinator.create_session().unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let child_a = coordinator.spawn_child(&session, &root).await.unwrap();
        let child_b = coordinator.spawn_child(&session, &root).await.unwrap();
        let admissions = coordinator
            .provider_turn_admissions
            .as_ref()
            .expect("a provider profile installs turn admissions");

        // `child_a` asks first against an exhausted pool and is parked.
        assert!(
            admissions
                .acquire_now(
                    session.clone(),
                    root.clone(),
                    child_a.clone(),
                    "llm:test",
                    AdmissionPriority::Normal,
                )
                .unwrap()
                .is_none(),
            "the first request must be parked while the pool is empty"
        );
        lock_unpoisoned(&coordinator.resource_coordinator).set_capacity("llm:test", 1);
        // `child_b`'s admission draws the permit on `child_a`'s behalf, parking
        // it in `assigned` with nothing in the caller's hands to drop. A running
        // turn holds a `ProviderTurnLease` instead (whose `Drop` releases the
        // slot), so this parked grant is precisely the shape that leaks: it is
        // durable only until a waiter wakes to claim it.
        assert!(
            admissions
                .acquire_now(
                    session.clone(),
                    root.clone(),
                    child_b.clone(),
                    "llm:test",
                    AdmissionPriority::Normal,
                )
                .unwrap()
                .is_none(),
            "the permit must be parked for the older waiter, not handed to this caller"
        );
        assert!(
            admissions.assigned.lock().unwrap().contains_key(&child_a),
            "child_a must hold the parked permit before the watchdog runs"
        );

        // The watchdog settles `child_a` as `stalled` -- a terminal path that
        // funnels through `release_resident_lease`.
        let evidence = WatchdogEvidence {
            last_meaningful_event_id: None,
            last_meaningful_at: DateTime::parse_from_rfc3339("2026-08-09T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
            elapsed_secs: 601,
            current_wait: None,
            last_error: None,
        };
        assert!(
            coordinator
                .record_watchdog_terminal(&session, &child_a, WatchdogTerminal::Stalled, evidence,)
                .await
                .unwrap(),
            "the watchdog verdict must settle the task"
        );

        assert!(
            !admissions.assigned.lock().unwrap().contains_key(&child_a),
            "a stalled task must not keep a parked provider turn grant"
        );
        let lease = admissions
            .acquire_now(
                session.clone(),
                root.clone(),
                child_b.clone(),
                "llm:test",
                AdmissionPriority::Normal,
            )
            .unwrap();
        assert!(
            lease.is_some(),
            "a stalled task must not keep its provider turn slot: the surviving \
             task has to be able to take the permit"
        );
        drop(lease);
    }

    #[test]
    fn queued_provider_turn_is_assigned_to_its_selected_task_after_release() {
        let mut resources = ResourceCoordinator::new();
        resources.set_capacity("llm:test", 1);
        let root = RootSessionId::new();
        let first_task = TaskId::new();
        let second_task = TaskId::new();
        let repository = test_repository(&root, &[first_task.clone(), second_task.clone()]);
        let admissions =
            ProviderTurnAdmissions::new(Arc::new(Mutex::new(resources)), Arc::clone(&repository));

        let first = admissions
            .acquire_now(
                root.clone(),
                first_task.clone(),
                first_task.clone(),
                "llm:test",
                AdmissionPriority::Normal,
            )
            .unwrap();
        assert!(first.is_some());
        assert!(
            repository
                .lock()
                .unwrap()
                .has_active_lease_prefix(&first_task, "llm:")
                .unwrap()
        );
        assert!(
            repository
                .lock()
                .unwrap()
                .admission_cursor("llm:test")
                .unwrap()
                .is_some()
        );
        assert!(
            admissions
                .acquire_now(
                    root.clone(),
                    second_task.clone(),
                    second_task.clone(),
                    "llm:test",
                    AdmissionPriority::Normal,
                )
                .unwrap()
                .is_none()
        );

        drop(first);
        assert!(
            !repository
                .lock()
                .unwrap()
                .has_active_lease_prefix(&first_task, "llm:")
                .unwrap()
        );

        assert!(
            admissions
                .acquire_now(
                    root,
                    second_task.clone(),
                    second_task,
                    "llm:test",
                    AdmissionPriority::Normal
                )
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn failed_provider_turn_persistence_returns_its_in_memory_permit() {
        let mut resources = ResourceCoordinator::new();
        resources.set_capacity("llm:test", 1);
        let root = RootSessionId::new();
        let missing_task = TaskId::new();
        let valid_task = TaskId::new();
        let repository = test_repository(&root, std::slice::from_ref(&valid_task));
        let admissions = ProviderTurnAdmissions::new(Arc::new(Mutex::new(resources)), repository);

        // The foreign-key write fails because this task was never persisted.
        assert!(
            admissions
                .acquire_now(
                    root.clone(),
                    missing_task.clone(),
                    missing_task,
                    "llm:test",
                    AdmissionPriority::Normal,
                )
                .is_err()
        );

        // A later valid task must not inherit a leaked permit from the failed
        // durable grant.
        assert!(
            admissions
                .acquire_now(
                    root,
                    valid_task.clone(),
                    valid_task,
                    "llm:test",
                    AdmissionPriority::Normal,
                )
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn waiting_provider_turn_gate_wakes_after_a_lease_releases() {
        let mut resources = ResourceCoordinator::new();
        resources.set_capacity("llm:test", 1);
        let root = RootSessionId::new();
        let supervisor = Arc::new(AsyncMutex::new(AgentSupervisor::new(root.clone())));
        let first_task = supervisor.lock().await.root_task_id().clone();
        let second_task = TaskId::new();
        let repository = test_repository(&root, &[first_task.clone(), second_task.clone()]);
        let admissions = Arc::new(ProviderTurnAdmissions::new(
            Arc::new(Mutex::new(resources)),
            repository,
        ));
        let first = admissions
            .acquire_now(
                root.clone(),
                first_task.clone(),
                first_task,
                "llm:test",
                AdmissionPriority::Normal,
            )
            .unwrap()
            .unwrap();
        let gate = RuntimeProviderTurnGate {
            admissions,
            root_id: root,
            parent_id: second_task.clone(),
            task_id: second_task,
            profile_id: "test".into(),
            supervisor,
        };

        let waiter = tokio::spawn(async move { gate.acquire().await });
        tokio::task::yield_now().await;
        drop(first);

        let lease = tokio::time::timeout(Duration::from_millis(100), waiter)
            .await
            .expect("release must wake the queued provider turn")
            .unwrap()
            .unwrap();
        drop(lease);
    }

    /// A parked waiter must be woken when `grant_next` selects it on behalf of
    /// *another* task.
    ///
    /// In production this is a race between two waiters woken by one release:
    /// whichever of them runs its `acquire_now` pass first gets the permit by
    /// fairness for the *older* one, parks it in `assigned`, and returns
    /// `Ok(None)`. If that pass never broadcasts, the selected waiter stays
    /// asleep holding the `llm:` permit — the slot is consumed for the whole
    /// idle window and the watchdog kills a healthy worker as `stalled`.
    ///
    /// The test forces that ordering instead of racing for it: capacity is
    /// opened out of band so exactly one `acquire_now` pass runs while the
    /// waiter sleeps, which reaches the same `granted_task != task_id` branch.
    /// The waiter's `notified` future is created before its pass, so a
    /// broadcast at any point after that is observed.
    #[tokio::test]
    async fn cross_task_assignment_wakes_the_selected_waiter() {
        let mut resources = ResourceCoordinator::new();
        resources.set_capacity("llm:test", 1);
        let root = RootSessionId::new();
        let holder_task = TaskId::new();
        let waiter_task = TaskId::new();
        let other_task = TaskId::new();
        let repository = test_repository(
            &root,
            &[holder_task.clone(), waiter_task.clone(), other_task.clone()],
        );
        let admissions = Arc::new(ProviderTurnAdmissions::new(
            Arc::new(Mutex::new(resources)),
            Arc::clone(&repository),
        ));

        // The holder keeps the only permit; the waiter therefore parks.
        let holder = admissions
            .acquire_now(
                root.clone(),
                holder_task.clone(),
                holder_task.clone(),
                "llm:test",
                AdmissionPriority::Normal,
            )
            .unwrap()
            .expect("the sole permit is free");

        let waiting = Arc::clone(&admissions);
        let waited_root = root.clone();
        let waited_parent = waiter_task.clone();
        let (parked_sender, parked) = tokio::sync::oneshot::channel();
        let waiter = tokio::spawn(async move {
            let mut parked_sender = Some(parked_sender);
            loop {
                let notified = waiting.notify.notified();
                if let Some(lease) = waiting
                    .acquire_now(
                        waited_root.clone(),
                        waited_parent.clone(),
                        waited_parent.clone(),
                        "llm:test",
                        AdmissionPriority::Normal,
                    )
                    .unwrap()
                {
                    return lease;
                }
                if let Some(sender) = parked_sender.take() {
                    sender.send(()).expect("the test still waits");
                }
                notified.await;
            }
        });
        parked.await.expect("the waiter parks once it is queued");

        // Capacity grows without an admissions release. No broadcast can reach
        // the parked waiter from this path.
        admissions
            .resources
            .lock()
            .unwrap()
            .set_capacity("llm:test", 2);

        // `other_task` runs `grant_next`, which fairness assigns to the older
        // queued waiter. It must wake that waiter as part of doing so.
        let granted_other = admissions
            .acquire_now(
                root.clone(),
                other_task.clone(),
                other_task.clone(),
                "llm:test",
                AdmissionPriority::Normal,
            )
            .unwrap();
        assert!(
            granted_other.is_none(),
            "fairness must hand the permit to the older waiter, not the caller"
        );

        let lease = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("the selected waiter must be woken, not left holding the permit asleep")
            .expect("the waiting task must not panic");
        drop(lease);
        drop(holder);
    }

    /// Cancelling a task in the window between `grant_next` and the durable
    /// grant write must roll that grant back instead of leaking it.
    ///
    /// In that window the request has already left `queued` and has not yet
    /// reached `assigned`, so a plain `cancel_task` finds nothing to release.
    /// Pre-fix, `acquire_now` then committed the dead task's lease into
    /// `assigned`, permanently consuming one `llm:` permit and leaving an
    /// active `resource_leases` row behind.
    #[tokio::test]
    async fn cancelling_an_in_flight_grant_rolls_back_permit_and_db_lease() {
        let mut resources = ResourceCoordinator::new();
        resources.set_capacity("llm:test", 1);
        let root = RootSessionId::new();
        let cancelled_task = TaskId::new();
        let next_task = TaskId::new();
        let repository = test_repository(&root, &[cancelled_task.clone(), next_task.clone()]);
        let admissions =
            ProviderTurnAdmissions::new(Arc::new(Mutex::new(resources)), Arc::clone(&repository));

        let hook_admissions = &admissions;
        let hook_task = cancelled_task.clone();
        let outcome = admissions.acquire_now_inner(
            root.clone(),
            cancelled_task.clone(),
            cancelled_task.clone(),
            "llm:test",
            AdmissionPriority::Normal,
            move |granted| {
                assert_eq!(
                    granted, &hook_task,
                    "the hook must observe the in-flight grant for this task"
                );
                // The task is cancelled while its grant is only in memory.
                hook_admissions.cancel_task(granted);
            },
        );

        assert!(
            outcome.unwrap().is_none(),
            "a cancelled task must never be handed its in-flight lease"
        );
        assert!(
            !repository
                .lock()
                .unwrap()
                .has_active_lease_prefix(&cancelled_task, "llm:")
                .unwrap(),
            "the cancelled grant must not survive as an active durable lease"
        );
        assert!(
            !admissions
                .assigned
                .lock()
                .unwrap()
                .contains_key(&cancelled_task),
            "the cancelled grant must not be parked in `assigned`"
        );
        assert!(
            !admissions
                .in_flight
                .lock()
                .unwrap()
                .contains_key(&cancelled_task),
            "the in-flight entry must be cleared once it is rolled back"
        );
        assert_eq!(
            admissions.resources.lock().unwrap().queued_request_count(),
            0,
            "no stale request may stay queued after the rollback"
        );

        let next = admissions
            .acquire_now(
                root.clone(),
                next_task.clone(),
                next_task.clone(),
                "llm:test",
                AdmissionPriority::Normal,
            )
            .unwrap();
        let next = next.expect("the rolled-back permit must be immediately reusable");
        drop(next);
        assert!(
            !repository
                .lock()
                .unwrap()
                .has_active_lease_prefix(&next_task, "llm:")
                .unwrap(),
            "dropping the replacement lease must release its durable row"
        );
    }

    #[test]
    fn coordination_provider_turn_admits_after_regular_pool_is_saturated() {
        let mut resources = ResourceCoordinator::new();
        resources.configure_provider_llm_capacity("test");
        let root = RootSessionId::new();
        let tasks = (0..8).map(|_| TaskId::new()).collect::<Vec<_>>();
        let repository = test_repository(&root, &tasks);
        let admissions = ProviderTurnAdmissions::new(Arc::new(Mutex::new(resources)), repository);
        let mut regular_leases = Vec::new();

        for task in &tasks[..7] {
            regular_leases.push(
                admissions
                    .acquire_now(
                        root.clone(),
                        task.clone(),
                        task.clone(),
                        "llm:test",
                        AdmissionPriority::Normal,
                    )
                    .unwrap()
                    .expect("regular pool has seven permits"),
            );
        }

        let coordination = admissions
            .acquire_now(
                root,
                tasks[7].clone(),
                tasks[7].clone(),
                "llm-coordination:test",
                AdmissionPriority::High,
            )
            .unwrap();
        assert!(
            coordination.is_some(),
            "parent coordination uses the reserve"
        );
        drop(coordination);
        drop(regular_leases);
    }

    #[test]
    fn queued_provider_turn_migrates_to_coordination_reserve_without_duplicate_request() {
        let mut resources = ResourceCoordinator::new();
        resources.configure_provider_llm_capacity("test");
        let root = RootSessionId::new();
        let tasks = (0..9).map(|_| TaskId::new()).collect::<Vec<_>>();
        let repository = test_repository(&root, &tasks);
        let admissions =
            ProviderTurnAdmissions::new(Arc::new(Mutex::new(resources)), Arc::clone(&repository));
        let mut regular_leases = Vec::new();

        for task in &tasks[..7] {
            regular_leases.push(
                admissions
                    .acquire_now(
                        root.clone(),
                        task.clone(),
                        task.clone(),
                        "llm:test",
                        AdmissionPriority::Normal,
                    )
                    .unwrap()
                    .expect("regular pool has seven permits"),
            );
        }

        // An already eligible coordination request prevents a regular turn
        // from borrowing the reserve, so the target is deterministically
        // queued on the regular key.
        admissions
            .resources
            .lock()
            .unwrap()
            .enqueue_with_priority_for_parent_at(
                root.clone(),
                tasks[8].clone(),
                tasks[8].clone(),
                ResourceRequest {
                    scope: ResourceScope::ProviderKey,
                    key: "llm-coordination:test".into(),
                    mode: LeaseMode::Shared,
                    units: 1,
                    deadline: None,
                },
                AdmissionPriority::High,
                Utc::now(),
            );

        assert!(
            admissions
                .acquire_now(
                    root.clone(),
                    tasks[7].clone(),
                    tasks[7].clone(),
                    "llm:test",
                    AdmissionPriority::Normal,
                )
                .unwrap()
                .is_none(),
            "the eighth normal request waits for a regular permit"
        );
        admissions
            .resources
            .lock()
            .unwrap()
            .cancel_task_requests(&tasks[8]);

        let coordination = admissions
            .acquire_now(
                root,
                tasks[7].clone(),
                tasks[7].clone(),
                "llm-coordination:test",
                AdmissionPriority::High,
            )
            .unwrap();
        assert!(
            coordination.is_some(),
            "a waiting task becomes eligible for the coordination reserve"
        );
        assert_eq!(
            admissions.resources.lock().unwrap().queued_request_count(),
            0,
            "migration removes the obsolete normal queue request"
        );
        drop(coordination);
        drop(regular_leases);
    }

    /// A factory that reports a specific resident capacity, so the test can
    /// prove the value survives the trip into the coordinator.
    struct CapacityFactory {
        units: u16,
        direct_children: usize,
    }

    impl AgentWorkerFactory for CapacityFactory {
        fn is_available(&self) -> bool {
            false
        }
        fn max_resident_subagents(&self) -> u16 {
            self.units
        }
        fn max_direct_children(&self) -> usize {
            self.direct_children
        }
        fn start(
            &self,
            _request: yi_agent_core::subagent::worker::WorkerStart,
        ) -> futures::future::BoxFuture<
            'static,
            Result<WorkerHandle, yi_agent_core::subagent::worker::WorkerError>,
        > {
            Box::pin(async {
                Err(yi_agent_core::subagent::worker::WorkerError::Startup(
                    "unused".into(),
                ))
            })
        }
    }

    #[test]
    fn the_factorys_resident_capacity_reaches_the_coordinator() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(
            &database,
            Arc::new(CapacityFactory {
                units: 128,
                direct_children: 4,
            }),
        )
        .unwrap();
        assert_eq!(
            coordinator.resident_capacity(),
            Some(128),
            "the configured capacity must reach the coordinator, not just the constant"
        );
    }

    #[test]
    fn the_factorys_direct_child_limit_reaches_the_coordinator() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(
            &database,
            Arc::new(CapacityFactory {
                units: 128,
                direct_children: 3,
            }),
        )
        .unwrap();
        assert_eq!(
            coordinator.max_direct_children(),
            3,
            "the configured limit must reach the coordinator, not the default"
        );
    }

    /// The cascade write resolves each victim's attempt at commit time, so a
    /// retry that swapped the victim's active attempt after the supervisor lock
    /// was dropped cannot make the guarded update fail. Releasing the guard
    /// before the writes (the bug) captured the stale attempt id and left the
    /// victim `running` with an active lease; re-reading it here cancels the
    /// successor attempt's row instead.
    #[test]
    fn a_cascade_write_re_reads_the_victims_active_attempt_at_commit_time() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(
            &database,
            Arc::new(CapacityFactory {
                units: 8,
                direct_children: 4,
            }),
        )
        .unwrap();
        let root = RootSessionId::new();
        let victim = TaskId::new();
        let stale_attempt = AttemptId::new();
        let successor_attempt = AttemptId::new();
        {
            let mut repository = RuntimeRepository::open(&database).unwrap();
            repository
                .create_task_with_attempt(&victim, &root, &stale_attempt, 1, "running")
                .unwrap();
            // A concurrent retry replaced the victim's active attempt while the
            // supervisor guard was dropped in the buggy ordering.
            repository
                .activate_successor_attempt(
                    &victim,
                    &successor_attempt,
                    2,
                    "queued",
                    RuntimeEvent::TaskQueued,
                    &yi_agent_core::SubagentTimeoutPolicy::default(),
                )
                .unwrap();
        }

        coordinator
            .persist_cascaded_tasks(vec![victim.clone()])
            .unwrap();

        let repository = RuntimeRepository::open(&database).unwrap();
        assert_eq!(
            repository.task_state(&victim).unwrap(),
            "cancelled",
            "the successor attempt's row must be ended, not left queued"
        );
        assert_eq!(
            repository.active_attempt_id(&victim).unwrap(),
            successor_attempt
        );
        assert_ne!(
            repository.active_attempt_id(&victim).unwrap(),
            stale_attempt
        );
    }

    #[test]
    fn startup_releases_provider_leases_and_restores_the_cursor() {
        struct ProfileFactory;
        impl AgentWorkerFactory for ProfileFactory {
            fn provider_profile_id(&self) -> Option<String> {
                Some("test".into())
            }
            fn start(
                &self,
                request: yi_agent_core::subagent::worker::WorkerStart,
            ) -> futures::future::BoxFuture<
                'static,
                Result<
                    yi_agent_core::subagent::worker::WorkerHandle,
                    yi_agent_core::subagent::worker::WorkerError,
                >,
            > {
                Box::pin(async move {
                    Ok(yi_agent_core::subagent::worker::WorkerHandle::new(
                        request.cancellation,
                    ))
                })
            }
        }

        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let root = RootSessionId::new();
        let task = TaskId::new();
        let mut repository = RuntimeRepository::open(&database).unwrap();
        repository.create_task(&task, &root, "queued").unwrap();
        repository
            .save_provider_turn_grant("interrupted-turn", &task, "llm:test", &root, &task, 41)
            .unwrap();
        drop(repository);

        let coordinator = RuntimeCoordinator::open(&database, Arc::new(ProfileFactory)).unwrap();
        assert_eq!(
            coordinator
                .resource_coordinator
                .lock()
                .unwrap()
                .admission_cursor("llm:test")
                .sequence,
            41
        );
        assert!(
            !RuntimeRepository::open(&database)
                .unwrap()
                .has_active_lease_prefix(&task, "llm:")
                .unwrap()
        );
    }
}

#[cfg(test)]
mod child_snapshot_contention_tests {
    use super::*;
    use std::sync::Arc;

    /// A factory is never started here; only the coordinator's bookkeeping is
    /// exercised, so an unavailable worker is the honest answer.
    struct IdleFactory;

    impl AgentWorkerFactory for IdleFactory {
        fn is_available(&self) -> bool {
            false
        }
        fn start(
            &self,
            _request: yi_agent_core::subagent::worker::WorkerStart,
        ) -> futures::future::BoxFuture<
            'static,
            Result<WorkerHandle, yi_agent_core::subagent::worker::WorkerError>,
        > {
            Box::pin(async {
                Err(yi_agent_core::subagent::worker::WorkerError::Startup(
                    "unused".into(),
                ))
            })
        }
    }

    /// Reading the snapshot while the supervisor guard is held must wait, not
    /// report `supervisor is busy`.
    ///
    /// This is the contract the bounded `wait_agent` path depends on: after a
    /// timeout it takes this snapshot to report partial completions, and it runs
    /// right after the wait released the guard. The old `try_lock` turned that
    /// ordinary hand-off into `invalid_state`, which the caller could neither
    /// explain nor retry. The test holds the guard itself, so it fails
    /// deterministically instead of only under load.
    #[tokio::test]
    async fn a_held_supervisor_guard_delays_the_snapshot_instead_of_failing_it() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(&database, Arc::new(IdleFactory)).unwrap();

        let session = RootSessionId::new();
        let supervisor = Arc::new(AsyncMutex::new(AgentSupervisor::new(session.clone())));
        let caller = supervisor.lock().await.root_task_id().clone();
        coordinator
            .supervisors
            .lock()
            .expect("runtime supervisor mutex poisoned")
            .insert(session.clone(), Arc::clone(&supervisor));

        let guard = supervisor.lock().await;
        let reader = tokio::spawn({
            let coordinator_session = session.clone();
            let coordinator_caller = caller.clone();
            async move {
                coordinator
                    .child_completion_snapshot(&coordinator_session, &coordinator_caller)
                    .await
            }
        });
        // Give the reader a chance to run into the held guard.
        tokio::task::yield_now().await;
        assert!(
            !reader.is_finished(),
            "the snapshot must wait for the guard, not return while it is held"
        );

        drop(guard);
        let snapshot = reader
            .await
            .expect("the reader task must not panic")
            .expect("a held guard must not surface as an error");
        assert!(snapshot.0.is_empty(), "the root has no children yet");
    }

    /// Regression test for the ABBA deadlock between `RuntimeCoordinator`
    /// (`repository` -> `resource_coordinator` via `release_resident_lease`)
    /// and `ProviderTurnAdmissions::acquire_now` (`resources` -> `repository`).
    ///
    /// When `reconcile_worker_events` holds `self.repository` across
    /// `self.release_resident_lease`, a worker concurrently calling
    /// `ProviderTurnAdmissions::acquire_now` holds `resource_coordinator` and
    /// waits for `repository`, permanently wedging the daemon.
    #[tokio::test]
    async fn reconcile_worker_events_does_not_deadlock_with_provider_turn_admissions() {
        struct ImmediateFailFactory;

        impl AgentWorkerFactory for ImmediateFailFactory {
            fn provider_profile_id(&self) -> Option<String> {
                Some("test-profile".into())
            }

            fn recovery_context(&self) -> yi_agent_core::subagent::worker::WorkerRecoveryContext {
                yi_agent_core::subagent::worker::WorkerRecoveryContext {
                    worktree_lease: Some("worktree:test-lease".into()),
                    checkpoint_json: "{}".into(),
                    ..Default::default()
                }
            }

            fn start(
                &self,
                request: yi_agent_core::subagent::worker::WorkerStart,
            ) -> futures::future::BoxFuture<
                'static,
                Result<WorkerHandle, yi_agent_core::subagent::worker::WorkerError>,
            > {
                Box::pin(async move {
                    let (witness, confirmation) =
                        yi_agent_core::subagent::worker::StopWitness::pair();
                    witness.mark_joined();
                    let handle =
                        WorkerHandle::new(request.cancellation).with_confirmation(confirmation);
                    handle.report_failure("boom");
                    Ok(handle)
                })
            }
        }

        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator =
            Arc::new(RuntimeCoordinator::open(&database, Arc::new(ImmediateFailFactory)).unwrap());

        let session = coordinator
            .create_session_with_objective_and_mode(
                "deadlock regression".into(),
                ChildWriteMode::ReadOnly,
                None,
            )
            .unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let worker_task = coordinator
            .spawn_child_with_objective(
                &session,
                &root,
                "failing worker".into(),
                ChildWriteMode::ReadOnly,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let provider_task = coordinator
            .spawn_child_with_objective(
                &session,
                &root,
                "provider worker".into(),
                ChildWriteMode::ReadOnly,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();

        coordinator
            .start_worker(&session, &worker_task)
            .await
            .unwrap();

        // Hold `resource_coordinator` in a background thread that then requests
        // `repository`, replicating the old `ProviderTurnAdmissions::acquire_now`
        // lock order. On the unpatched `reconcile_worker_events`, `reconcile`
        // holds `repository` and blocks on `resource_coordinator`, causing an
        // ABBA deadlock. With the fix, `reconcile` drops `repository` before
        // locking `resource_coordinator`, so the background thread acquires
        // `repository`, releases both locks, and `reconcile` completes cleanly.
        let resources = Arc::clone(&coordinator.resource_coordinator);
        let repository = Arc::clone(&coordinator.repository);
        let entered_resources = Arc::new(std::sync::Barrier::new(2));
        let proceed_to_repo = Arc::new(std::sync::Barrier::new(2));
        let b1 = Arc::clone(&entered_resources);
        let b2 = Arc::clone(&proceed_to_repo);
        let provider_thread = std::thread::spawn(move || {
            let _res_guard = lock_unpoisoned(&resources);
            b1.wait();
            b2.wait();
            let _repo_guard = lock_unpoisoned(&repository);
        });

        // Wait until the provider thread holds `resource_coordinator`.
        entered_resources.wait();
        let reconcile_coord = Arc::clone(&coordinator);
        let reconcile_handle = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(reconcile_coord.reconcile_worker_events())
        });
        // Give reconcile a moment to reach the repository / resource lock, then
        // release the provider thread to attempt locking repository.
        std::thread::sleep(std::time::Duration::from_millis(50));
        proceed_to_repo.wait();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !reconcile_handle.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "reconcile_worker_events deadlocked against ProviderTurnAdmissions lock order"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        reconcile_handle.join().unwrap().unwrap();
        provider_thread.join().unwrap();

        // Also verify ProviderTurnAdmissions::acquire_now still works.
        let admissions = coordinator.provider_turn_admissions.as_ref().unwrap();
        let lease = admissions
            .acquire_now(
                session.clone(),
                root.clone(),
                provider_task.clone(),
                "llm:test-profile",
                AdmissionPriority::Normal,
            )
            .unwrap();
        assert!(lease.is_some());
    }
}

#[cfg(test)]
mod admission_race_tests {
    use super::*;

    /// A factory is never started here; only the coordinator's bookkeeping is
    /// exercised, so an unavailable worker is the honest answer.
    struct IdleFactory;

    impl AgentWorkerFactory for IdleFactory {
        fn is_available(&self) -> bool {
            false
        }
        fn start(
            &self,
            _request: yi_agent_core::subagent::worker::WorkerStart,
        ) -> futures::future::BoxFuture<
            'static,
            Result<WorkerHandle, yi_agent_core::subagent::worker::WorkerError>,
        > {
            Box::pin(async {
                Err(yi_agent_core::subagent::worker::WorkerError::Startup(
                    "unused".into(),
                ))
            })
        }
    }

    /// A drain that lands after the child is built in the supervisor but before
    /// its row is written must not leave the child behind in memory.
    ///
    /// Admission is re-checked immediately before the INSERT, so a concurrent
    /// drain is refused there rather than admitted into a tree that is shutting
    /// down. By then the child already exists in the supervisor and nothing in
    /// the repository describes it: keeping it would make work enumerable that
    /// was never admitted, and the drain's reclamation would chase a task with
    /// no row.
    ///
    /// The window is reached deterministically rather than by racing: the spawn
    /// is held at the supervisor guard it takes before building the child,
    /// which is the last suspension point ahead of the re-check. The drain flag
    /// is set directly because `begin_draining()` would block on that same
    /// guard; it is the only thing `begin_draining()` writes before it walks the
    /// supervisors.
    #[tokio::test]
    async fn a_drain_between_commit_and_insert_does_not_leave_an_uncommitted_child() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(&database, Arc::new(IdleFactory)).unwrap();

        // The supervisor is installed directly so the spawn takes the same lock
        // it would take through `self.supervisor(session)`; the session is never
        // hydrated because nothing here needs the repository's view of it.
        let session = RootSessionId::new();
        let supervisor = Arc::new(AsyncMutex::new(AgentSupervisor::new(session.clone())));
        let caller = supervisor.lock().await.root_task_id().clone();
        coordinator
            .supervisors
            .lock()
            .expect("runtime supervisor mutex poisoned")
            .insert(session.clone(), Arc::clone(&supervisor));
        let tasks_before = supervisor.lock().await.task_ids().len();

        // Hold the guard so the spawn suspends before it builds the child, then
        // arm the drain while it is suspended.
        let guard = supervisor.lock().await;
        let mut spawn = Box::pin(coordinator.spawn_child_with_objective(
            &session,
            &caller,
            "must not outlive a refused commit".into(),
            ChildWriteMode::ReadOnly,
            None,
            None,
            None,
            None,
            None,
            None,
        ));
        assert!(
            futures::poll!(&mut spawn).is_pending(),
            "the spawn must be waiting for the supervisor guard this test holds"
        );
        coordinator.draining.store(true, Ordering::Release);
        drop(guard);

        let outcome = spawn.await;
        let tasks_after = supervisor.lock().await.task_ids().len();
        assert_eq!(
            tasks_after, tasks_before,
            "a commit refused for draining must abandon the child it already built \
             in the supervisor; a child with no row is work nobody can reclaim"
        );
        match outcome {
            Err(RuntimeCoordinatorError::Draining) => {}
            other => panic!("expected the commit to be refused with Draining, got {other:?}"),
        }
    }

    /// Draining must suppress the wake-up *before* the flag is consumed.
    ///
    /// The end-to-end contract ("a queued child stays queued") also holds without
    /// the guard, because `ensure_admitting` refuses every start while draining:
    /// the pass would run, admit nothing and swap the flag away, leaving the
    /// suppression indistinguishable from "nothing to do". Keeping the flag set is
    /// the only part of the guard that is observable at all, so it is pinned here.
    #[tokio::test]
    async fn draining_leaves_the_resident_wakeup_flag_untouched() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator = RuntimeCoordinator::open(&database, Arc::new(IdleFactory)).unwrap();

        coordinator
            .resident_wake_needed
            .store(true, Ordering::Release);
        coordinator.draining.store(true, Ordering::Release);

        assert_eq!(
            coordinator.maybe_wake_queued_residents().await,
            0,
            "a draining runtime admits nothing"
        );
        assert!(
            coordinator.resident_wake_needed.load(Ordering::Acquire),
            "the wake-up must not be consumed while draining: the skipped pass would \
             lose the signal for the process that restarts the queue"
        );
    }
}

#[cfg(test)]
mod extra_roots_resolution_tests {
    use super::*;

    #[test]
    fn child_inherits_parent_extra_roots_when_not_given_explicitly() {
        // 直接测"解析函数"而非整条 daemon 链路（后者由 app-server 的端到端测试覆盖）。
        let parent_roots = vec!["/tmp/linked".to_string()];
        let resolved = resolve_extra_roots(None, Some(&parent_roots));
        assert_eq!(resolved, parent_roots);
        // 显式给值则用显式值（未来逐 spawn 覆盖的接缝）。
        let explicit = vec!["/tmp/other".to_string()];
        assert_eq!(
            resolve_extra_roots(Some(&explicit), Some(&parent_roots)),
            explicit
        );
        // 父子都没有 → 空。
        assert!(resolve_extra_roots(None, None).is_empty());
    }
}

#[cfg(test)]
mod subagent_timeout_policy_tests {
    use super::*;
    use crate::schedule::WatchdogLimits;
    use std::collections::BTreeMap;

    /// A factory that reports a specific subagent timeout policy, so the test can
    /// prove the configured policy reaches the coordinator and each attempt's
    /// persisted watchdog limits.
    struct PolicyFactory {
        policy: yi_agent_core::SubagentTimeoutPolicy,
    }

    impl AgentWorkerFactory for PolicyFactory {
        fn is_available(&self) -> bool {
            false
        }

        fn subagent_timeout_policy(&self) -> yi_agent_core::SubagentTimeoutPolicy {
            self.policy.clone()
        }

        fn start(
            &self,
            _request: WorkerStart,
        ) -> futures::future::BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
            Box::pin(async { Err(WorkerError::Startup("unused".into())) })
        }
    }

    fn policy() -> yi_agent_core::SubagentTimeoutPolicy {
        yi_agent_core::SubagentTimeoutPolicy {
            default_max_wall_time_secs: 1_000,
            wind_down_secs: 45,
            by_mode: BTreeMap::from([(ChildWriteMode::ReadOnly, 700)]),
            by_role: BTreeMap::from([(SubagentRole::Explore, 900)]),
        }
    }

    #[tokio::test]
    async fn a_spawned_child_attempt_persists_limits_resolved_from_the_factory_policy() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator =
            RuntimeCoordinator::open(&database, Arc::new(PolicyFactory { policy: policy() }))
                .unwrap();
        assert_eq!(
            coordinator.subagent_timeout_policy(),
            &policy(),
            "the factory's policy must reach the coordinator, not just the default"
        );

        let session = coordinator
            .create_session_with_objective_and_mode(
                "policy aware root".into(),
                ChildWriteMode::ReadOnly,
                None,
            )
            .unwrap();
        let root = coordinator.root_task_id(&session).unwrap();

        let by_mode = coordinator
            .spawn_child_with_objective(
                &session,
                &root,
                "mode override child".into(),
                ChildWriteMode::ReadOnly,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let by_role = coordinator
            .spawn_child_with_objective(
                &session,
                &root,
                "role override child".into(),
                ChildWriteMode::ReadOnly,
                None,
                None,
                None,
                None,
                None,
                Some(SubagentRole::Explore),
            )
            .await
            .unwrap();

        let repository = lock_unpoisoned(&coordinator.repository);
        let limits_of = |task: &TaskId| {
            let attempt = repository.active_attempt_id(task).unwrap();
            repository
                .attempt_watchdog_snapshot(&attempt)
                .unwrap()
                .expect("every attempt has a watchdog snapshot")
                .limits
        };

        let mode_limits = limits_of(&by_mode);
        assert_eq!(mode_limits.max_wall_time_secs, Some(700));
        assert_eq!(mode_limits.wind_down_secs, Some(45));

        let role_limits = limits_of(&by_role);
        assert_eq!(
            role_limits.max_wall_time_secs,
            Some(900),
            "the role override is narrower than the mode override"
        );
        assert_eq!(role_limits.wind_down_secs, Some(45));

        let root_limits = limits_of(&root);
        assert_eq!(
            root_limits.max_wall_time_secs,
            WatchdogLimits::default().max_wall_time_secs,
            "a root session is not a subagent and keeps the baseline wall limit"
        );
        assert_eq!(
            root_limits.wind_down_secs,
            WatchdogLimits::default().wind_down_secs
        );
    }

    #[tokio::test]
    async fn a_successor_attempt_resolves_limits_from_the_policy_and_the_tasks_mode_role() {
        let directory = tempfile::TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let coordinator =
            RuntimeCoordinator::open(&database, Arc::new(PolicyFactory { policy: policy() }))
                .unwrap();
        let session = coordinator
            .create_session_with_objective_and_mode(
                "successor policy root".into(),
                ChildWriteMode::ReadOnly,
                None,
            )
            .unwrap();
        let root = coordinator.root_task_id(&session).unwrap();

        let child = coordinator
            .spawn_child_with_objective(
                &session,
                &root,
                "retried child".into(),
                ChildWriteMode::ReadOnly,
                None,
                None,
                None,
                None,
                None,
                Some(SubagentRole::Explore),
            )
            .await
            .unwrap();

        let successor = AttemptId::new();
        let mut repository = lock_unpoisoned(&coordinator.repository);
        repository
            .activate_successor_attempt(
                &child,
                &successor,
                2,
                "queued",
                RuntimeEvent::TaskQueued,
                &policy(),
            )
            .unwrap();
        let limits = repository
            .attempt_watchdog_snapshot(&successor)
            .unwrap()
            .expect("the successor attempt has a watchdog snapshot")
            .limits;
        assert_eq!(limits.max_wall_time_secs, Some(900));
        assert_eq!(limits.wind_down_secs, Some(45));

        // A root successor keeps the built-in baseline: the subagent policy does
        // not describe root sessions.
        let root_successor = AttemptId::new();
        repository
            .activate_successor_attempt(
                &root,
                &root_successor,
                2,
                "queued",
                RuntimeEvent::TaskQueued,
                &policy(),
            )
            .unwrap();
        let root_limits = repository
            .attempt_watchdog_snapshot(&root_successor)
            .unwrap()
            .expect("the root successor has a watchdog snapshot")
            .limits;
        assert_eq!(
            root_limits.max_wall_time_secs,
            WatchdogLimits::default().max_wall_time_secs
        );
        assert_eq!(
            root_limits.wind_down_secs,
            WatchdogLimits::default().wind_down_secs
        );
    }
}
