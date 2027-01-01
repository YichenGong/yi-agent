use super::*;

impl RuntimeRepository {
    pub fn task_snapshots(&self) -> Result<Vec<PersistedTask>, RepositoryError> {
        let mut statement = self.connection.prepare(
            "SELECT tasks.id, tasks.state_json
             FROM tasks
             ORDER BY tasks.created_at, tasks.id",
        )?;
        statement
            .query_map([], |row| {
                Ok(PersistedTask {
                    task_id: row.get(0)?,
                    state: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, rusqlite::Error>>()
            .map_err(RepositoryError::from)
    }

    pub fn queued_task_count(&self) -> Result<usize, RepositoryError> {
        Ok(self.connection.query_row(
            "SELECT COUNT(*) FROM tasks WHERE state_json = 'queued' AND parent_id IS NOT NULL",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn task_detail(&self, task: &TaskId) -> Result<PersistedTaskDetail, RepositoryError> {
        let detail = self
            .connection
            .query_row(
                "SELECT tasks.id, tasks.root_session_id, tasks.parent_id, tasks.depth,
                        tasks.state_json, tasks.delivery_json, attempts.terminal_json
                 FROM tasks
                 JOIN attempts ON attempts.id = tasks.active_attempt_id
                 WHERE tasks.id = ?1",
                params![task.to_string()],
                |row| {
                    Ok(PersistedTaskDetail {
                        task_id: row.get(0)?,
                        session_id: row.get(1)?,
                        parent_task_id: row.get(2)?,
                        depth: row.get(3)?,
                        state: row.get(4)?,
                        delivery_json: row.get(5)?,
                        terminal_json: row.get(6)?,
                    })
                },
            )
            .map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => RepositoryError::TaskNotFound {
                    task: task.to_string(),
                },
                error => RepositoryError::Sql(error),
            })?;
        Ok(detail)
    }

    pub fn task_summaries(
        &self,
        root_session_id: Option<&RootSessionId>,
        active_only: bool,
    ) -> Result<Vec<PersistedTaskSummary>, RepositoryError> {
        self.task_summaries_filtered(root_session_id, active_only, None)
    }

    pub fn task_summaries_filtered(
        &self,
        root_session_id: Option<&RootSessionId>,
        active_only: bool,
        thread_id: Option<&str>,
    ) -> Result<Vec<PersistedTaskSummary>, RepositoryError> {
        // A container's `state_json` is the state of its last attempt, which is
        // history. Filtering "active" on it would hide a conversation that is
        // still open for delegation just because its last turn ended badly --
        // exactly the stalled-container case. So the two roles are filtered by
        // their own evidence: executions by state, containers by the container row.
        const ACTIVE: &str = "((t.role = 'session_container' AND COALESCE(c.closed, 0) = 0)
                   OR (t.role <> 'session_container' AND t.state_json NOT IN ('completed', 'completed_no_changes', 'failed', 'cancelled')))";
        // Sidebar titles only ever render a short summary, while `tasks.objective`
        // holds the full delegation prompt (often several KiB). Truncating on the
        // summary read path keeps `ListTaskSummaries` well below the 1 MiB IPC
        // frame cap without discarding the full objective stored in SQLite.
        const SUMMARY_OBJECTIVE_MAX_CHARS: usize = 200;

        let select = "SELECT t.id, t.state_json, t.parent_id IS NULL, t.parent_id, t.thread_id,
                    t.role, c.closed, t.objective, t.subagent_role, t.model
             FROM tasks t LEFT JOIN session_containers c ON c.root_task_id = t.id";
        let mut clauses: Vec<String> = Vec::new();
        let mut parameters: Vec<String> = Vec::new();
        if let Some(session) = root_session_id {
            parameters.push(session.to_string());
            clauses.push(format!("t.root_session_id = ?{}", parameters.len()));
        }
        if let Some(thread) = thread_id {
            parameters.push(thread.to_string());
            clauses.push(format!("t.thread_id = ?{}", parameters.len()));
        }
        if active_only {
            clauses.push(ACTIVE.to_string());
        }
        let sql = if clauses.is_empty() {
            format!("{select} ORDER BY t.created_at, t.id")
        } else {
            format!(
                "{select} WHERE {} ORDER BY t.created_at, t.id",
                clauses.join(" AND ")
            )
        };
        let mut statement = self.connection.prepare(&sql)?;
        let mut summaries = statement
            .query_map(rusqlite::params_from_iter(parameters), |row| {
                let state: String = row.get(1)?;
                let role: String = row.get(5)?;
                let closed: Option<i64> = row.get(6)?;
                // The activity of a container comes only from its own row. A
                // missing row is `unknown` on purpose: filling it from the
                // historical state is how a stale `stalled` would be read as
                // "this conversation is broken".
                let is_container = role == "session_container";
                let container_activity = if is_container {
                    match closed {
                        Some(0) => "open".to_string(),
                        Some(_) => "closed".to_string(),
                        None => "unknown".to_string(),
                    }
                } else {
                    "unknown".to_string()
                };
                let historical_execution_state = is_container.then(|| state.clone());
                // Blank is absence, not a title: a row written by the schedule
                // path or an empty delegation would otherwise render as an
                // empty clickable line.
                let objective: Option<String> = row.get(7)?;
                let subagent_role: Option<String> = row.get(8)?;
                let model: Option<String> = row.get(9)?;
                Ok(PersistedTaskSummary {
                    task_id: row.get(0)?,
                    state,
                    is_root: row.get(2)?,
                    parent_task_id: row.get(3)?,
                    thread_id: row.get(4)?,
                    usage: crate::ipc::IpcTaskUsage::default(),
                    role,
                    container_activity,
                    historical_execution_state,
                    objective: objective
                        .map(|value| value.trim().to_string())
                        .filter(|value| !value.is_empty())
                        .map(|value| truncate_chars(&value, SUMMARY_OBJECTIVE_MAX_CHARS)),
                    subagent_role: subagent_role.as_deref().and_then(SubagentRole::parse),
                    model: model
                        .map(|value| value.trim().to_string())
                        .filter(|value| !value.is_empty()),
                    last_step: None,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(RepositoryError::Sql)?;

        // 用量按 task 聚合后挂上。单开一次查询而不是写进上面的 SQL：分项存在
        // `attempt_watchdogs.usage_json`（JSON 文本）里，SQL 求和不了，只能在
        // Rust 侧解析；一次批量取回避免 N+1。
        let ids: Vec<String> = summaries.iter().map(|s| s.task_id.clone()).collect();
        let usages = self.attempt_usages_for_tasks(&ids)?;
        for summary in &mut summaries {
            if let Some(usage) = usages.get(&summary.task_id) {
                summary.usage = *usage;
            }
        }

        // 「当前步骤」只对还在动的任务有意义。终态与 `paused` 的最新一条 trace
        // 描述的是**不再进行**的工作，展示出来会被读成「还在做这件事」，所以两者
        // 一律不查、恒为 `None`。其余任务用一次批量查询取回，不做 N+1。
        let active_ids: Vec<String> = summaries
            .iter()
            .filter(|summary| !is_terminal_state(&summary.state) && summary.state != "paused")
            .map(|summary| summary.task_id.clone())
            .collect();
        let steps = self.latest_steps_for_tasks(&active_ids)?;
        for summary in &mut summaries {
            if let Some(step) = steps.get(&summary.task_id) {
                summary.last_step = Some(step.clone());
            }
        }
        Ok(summaries)
    }

    /// 每个 task 最新一条 trace 的单行摘要。
    ///
    /// 一条 SQL 取回全部 task 的最新行（`MAX(id) GROUP BY task_id` 再自连接），
    /// 而不是逐 task 查询：列表可能有几十个子任务，N+1 会把这个读路径变成几十次
    /// 往返。解析失败的行跳过而非让整个列表失败——一行坏数据不该让其它子任务
    /// 的标题一起消失。
    fn latest_steps_for_tasks(
        &self,
        task_ids: &[String],
    ) -> Result<std::collections::HashMap<String, String>, RepositoryError> {
        let mut steps = std::collections::HashMap::new();
        if task_ids.is_empty() {
            return Ok(steps);
        }
        let placeholders = (1..=task_ids.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT e.task_id, e.kind, e.payload_json
             FROM task_trace_events e
             JOIN (
                 SELECT task_id, MAX(id) AS max_id
                 FROM task_trace_events
                 WHERE task_id IN ({placeholders})
                 GROUP BY task_id
             ) latest ON latest.task_id = e.task_id AND latest.max_id = e.id"
        );
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(task_ids.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(RepositoryError::Sql)?;
        for (task_id, kind, payload_json) in rows {
            if let Some(step) = summarize_trace_step(&kind, &payload_json) {
                steps.insert(task_id, step);
            }
        }
        Ok(steps)
    }

    /// 按 task 聚合其所有 attempt 的用量分项。
    ///
    /// 一个 task 可以有多次 attempt（重试），用量记在 attempt 上，所以必须 `SUM`
    /// 而不是取最后一次——重试烧掉的 token 同样是真实开销。
    fn attempt_usages_for_tasks(
        &self,
        task_ids: &[String],
    ) -> Result<std::collections::HashMap<String, crate::ipc::IpcTaskUsage>, RepositoryError> {
        let mut totals: std::collections::HashMap<String, crate::ipc::IpcTaskUsage> =
            std::collections::HashMap::new();
        if task_ids.is_empty() {
            return Ok(totals);
        }
        // `IN (?1, ?2, ...)` 的占位符按需生成：sqlite 不支持用单个参数展开数组。
        let placeholders = (1..=task_ids.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT task_id, usage_json FROM attempt_watchdogs WHERE task_id IN ({placeholders})"
        );
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(task_ids.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(RepositoryError::Sql)?;
        for (task_id, usage_json) in rows {
            // 解析失败的 attempt 跳过而不是整个查询失败：一行坏数据不该让整个
            // 子任务列表消失（列表本身还有状态等其它信息要展示）。
            let Ok(usage) = serde_json::from_str::<WatchdogUsage>(&usage_json) else {
                continue;
            };
            let entry = totals.entry(task_id).or_default();
            entry.input_tokens = entry.input_tokens.saturating_add(usage.input_tokens);
            entry.output_tokens = entry.output_tokens.saturating_add(usage.output_tokens);
            entry.cache_read_tokens = entry
                .cache_read_tokens
                .saturating_add(usage.cache_read_tokens);
        }
        Ok(totals)
    }

    /// Returns a task and, when requested, all descendants in stable tree order.
    pub fn task_tree_ids(
        &self,
        task: &TaskId,
        recursive: bool,
    ) -> Result<Vec<TaskId>, RepositoryError> {
        self.task_detail(task)?;
        let mut statement = self.connection.prepare(
            "WITH RECURSIVE affected(id, tree_depth) AS (
                SELECT id, 0 FROM tasks WHERE id = ?1
                UNION ALL
                SELECT tasks.id, affected.tree_depth + 1
                FROM tasks JOIN affected ON tasks.parent_id = affected.id
                WHERE ?2
             )
             SELECT id FROM affected ORDER BY tree_depth, id",
        )?;
        statement
            .query_map(params![task.to_string(), recursive], |row| {
                row.get::<_, String>(0)
            })?
            .map(|row| {
                let task_id = row?;
                task_id
                    .parse()
                    .map_err(|_| RepositoryError::UnknownEventKind {
                        kind: format!("invalid task ID in store: {task_id}"),
                    })
            })
            .collect()
    }

    /// Resolves every durable effect a cancellation confirmation describes.
    /// The stable ordering makes it safe to bind the preview to its action.
    pub fn cancel_scope(
        &self,
        task: &TaskId,
        recursive: bool,
    ) -> Result<PersistedCancelScope, RepositoryError> {
        let task_ids = self.task_tree_ids(task, recursive)?;
        let mut active_leases = Vec::new();
        let mut unmerged_deliveries = Vec::new();
        for task_id in &task_ids {
            let mut leases = self.connection.prepare(
                "SELECT id, resource_key FROM resource_leases
                 WHERE task_id = ?1 AND state = 'active' ORDER BY resource_key, id",
            )?;
            active_leases.extend(
                leases
                    .query_map([task_id.to_string()], |row| {
                        Ok(PersistedActiveLease {
                            lease_id: row.get(0)?,
                            task_id: task_id.clone(),
                            resource_key: row.get(1)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?,
            );
            let mut deliveries = self.connection.prepare(
                // 父审下线后不再写 reviews，所有交付行都尚未被合并，
                // 因此取消预览一律把它们当作待合并交付披露。
                "SELECT deliveries.id, deliveries.payload_json FROM deliveries
                 WHERE deliveries.task_id = ?1
                 ORDER BY deliveries.created_at, deliveries.id",
            )?;
            unmerged_deliveries.extend(
                deliveries
                    .query_map([task_id.to_string()], |row| {
                        Ok(PersistedUnmergedDelivery {
                            delivery_id: row.get(0)?,
                            task_id: task_id.clone(),
                            payload_json: row.get(1)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?,
            );
        }
        Ok(PersistedCancelScope {
            task_ids,
            active_leases,
            unmerged_deliveries,
        })
    }

    /// Read task snapshots, a high-water mark, and replay in one SQLite read transaction.
    pub fn subscription_snapshot(
        &mut self,
        after_event_id: i64,
    ) -> Result<RuntimeSubscriptionSnapshot, RepositoryError> {
        let transaction = self.connection.transaction()?;
        let high_water_event_id: i64 = transaction.query_row(
            "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'events'), 0)",
            [],
            |row| row.get(0),
        )?;
        let oldest_replayable_event_id: i64 = transaction.query_row(
            "SELECT value FROM runtime_metadata WHERE key = 'event_replay_floor'",
            [],
            |row| row.get(0),
        )?;
        let cursor_state = if after_event_id < oldest_replayable_event_id.saturating_sub(1)
            || after_event_id > high_water_event_id
        {
            RuntimeCursorState::Expired {
                oldest_replayable_event_id,
            }
        } else if after_event_id == 0 {
            RuntimeCursorState::Fresh
        } else {
            RuntimeCursorState::Replayable
        };
        let tasks = {
            let mut statement = transaction.prepare(
                "SELECT tasks.id, tasks.state_json
                     FROM tasks
                     ORDER BY tasks.created_at, tasks.id",
            )?;
            statement
                .query_map([], |row| {
                    Ok(PersistedTask {
                        task_id: row.get(0)?,
                        state: row.get(1)?,
                    })
                })?
                .collect::<Result<Vec<_>, rusqlite::Error>>()
                .map_err(RepositoryError::from)?
        };
        let events = if matches!(cursor_state, RuntimeCursorState::Replayable) {
            let mut statement = transaction.prepare(
                "SELECT id, task_id, kind, payload_json FROM events WHERE id > ?1 AND id <= ?2 ORDER BY id",
            )?;
            statement
                .query_map(params![after_event_id, high_water_event_id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?
                .map(|row| {
                    let (id, task_id, kind, payload_json) = row?;
                    Ok(PersistedEvent {
                        id,
                        task_id: task_id.parse().map_err(|_| {
                            RepositoryError::UnknownEventKind {
                                kind: format!("invalid task ID in store: {task_id}"),
                            }
                        })?,
                        event: RuntimeEvent::parse(kind)?,
                        payload_json,
                    })
                })
                .collect::<Result<Vec<_>, RepositoryError>>()?
        } else {
            Vec::new()
        };
        transaction.commit()?;
        Ok(RuntimeSubscriptionSnapshot {
            high_water_event_id,
            cursor_state,
            tasks,
            events,
        })
    }
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    /// Creates a child task through the production insert path, so the summary
    /// reader starts from a row a real delegation would have written.
    fn child_with_objective(
        repository: &mut RuntimeRepository,
        parent: &TaskId,
        session: &RootSessionId,
        objective: &str,
    ) -> (TaskId, AttemptId) {
        let child = TaskId::new();
        let attempt = AttemptId::new();
        repository
            .create_child_task_with_attempt_and_objective(
                &child,
                session,
                parent,
                1,
                &attempt,
                1,
                "running",
                objective,
                ChildWriteMode::Coding,
                None,
                None,
                None,
                None,
                &SubagentTimeoutPolicy::default(),
            )
            .unwrap();
        (child, attempt)
    }

    #[test]
    fn v19_database_migrates_to_v20_and_backfills_objective() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("runtime.sqlite");
        RuntimeRepository::open(&path).unwrap();

        // Roll the database back to the v19 shape: no `objective` column and no
        // v20 version row, so the reopen has to really perform the upgrade and
        // the backfill instead of finding the work already done.
        let session = RootSessionId::new();
        let task = TaskId::new();
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "ALTER TABLE tasks DROP COLUMN objective;
                     DELETE FROM schema_migrations WHERE version >= 20;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO sessions (id, project_root, state, config_json)
                     VALUES (?1, '', 'active', '{}')",
                    params![session.to_string()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO tasks (id, root_session_id, parent_id, depth, state_json,
                                        contract_version, active_attempt_id, delivery_json)
                     VALUES (?1, ?2, NULL, 0, 'running', 1, '', ?3)",
                    params![
                        task.to_string(),
                        session.to_string(),
                        r#"{"objective":"回填目标"}"#
                    ],
                )
                .unwrap();
        }

        let repository = RuntimeRepository::open(&path).unwrap();
        // Opening runs every migration up to the latest, so a v19 database lands
        // on the current ceiling (v21 included), not merely v20.
        assert_eq!(
            repository.schema_version().unwrap(),
            crate::repository::LATEST_SCHEMA_VERSION
        );
        let summaries = repository.task_summaries(None, false).unwrap();
        let summary = summaries
            .iter()
            .find(|summary| summary.task_id == task.to_string())
            .expect("the backfilled task must still be listed");
        assert_eq!(summary.objective.as_deref(), Some("回填目标"));
    }

    #[test]
    fn task_summaries_preserves_objective_after_record_delivery() {
        let directory = tempfile::tempdir().unwrap();
        let mut repository =
            RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
        let session = RootSessionId::new();
        let parent = TaskId::new();
        repository
            .create_task_with_attempt(&parent, &session, &AttemptId::new(), 1, "running")
            .unwrap();
        let (child, child_attempt) = child_with_objective(
            &mut repository,
            &parent,
            &session,
            "检查登录鉴权与会话恢复逻辑",
        );
        let delivery = DeliveryReport::coding(
            "deadbeef",
            "main",
            yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
            "cargo test -p child",
        );

        repository
            .record_delivery(&child, &child_attempt, &delivery)
            .unwrap();

        // Delivering overwrites `delivery_json` with the report, which is exactly
        // why the objective has to live in its own column.
        let detail = repository.task_detail(&child).unwrap();
        assert!(!detail.delivery_json.contains("检查登录鉴权"));

        let summaries = repository.task_summaries(None, false).unwrap();
        let summary = summaries
            .iter()
            .find(|summary| summary.task_id == child.to_string())
            .unwrap();
        assert_eq!(summary.state, "completed");
        assert_eq!(
            summary.objective.as_deref(),
            Some("检查登录鉴权与会话恢复逻辑")
        );
        assert_eq!(
            summary.last_step, None,
            "a finished task has no current step"
        );
    }

    #[test]
    fn task_summaries_derives_latest_step_for_active_tasks_only() {
        let directory = tempfile::tempdir().unwrap();
        let mut repository =
            RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
        let session = RootSessionId::new();
        let running = TaskId::new();
        let paused = TaskId::new();
        let completed = TaskId::new();
        for (task, state) in [
            (&running, "running"),
            (&paused, "paused"),
            (&completed, "completed"),
        ] {
            repository
                .create_task_with_attempt(task, &session, &AttemptId::new(), 1, state)
                .unwrap();
        }

        // Every task gets the same four kinds, so "only the running one has a
        // step" cannot be explained by one of them having no trace at all.
        for task in [&running, &paused, &completed] {
            repository
                .append_trace(
                    task,
                    "assistant_text",
                    r#"{"type":"assistant_text","text":"先看会话恢复的入口\n第二行不该出现"}"#,
                )
                .unwrap();
            repository
                .append_trace(
                    task,
                    "tool_result",
                    r#"{"type":"tool_result","name":"bash","is_error":false,"summary":"ok"}"#,
                )
                .unwrap();
            repository
                .append_trace(
                    task,
                    "state_note",
                    r#"{"type":"state_note","note":"准备读取文件"}"#,
                )
                .unwrap();
        }
        // The newest row decides the step, and a multi-line summary keeps only
        // its first line.
        repository
            .append_trace(
                &running,
                "tool_call",
                r#"{"type":"tool_call","name":"read","summary":"src/auth/session.ts\n第二行不该出现"}"#,
            )
            .unwrap();

        let summaries = repository.task_summaries(None, false).unwrap();
        let last_step = |task: &TaskId| {
            summaries
                .iter()
                .find(|summary| summary.task_id == task.to_string())
                .unwrap()
                .last_step
                .clone()
        };
        assert_eq!(
            last_step(&running).as_deref(),
            Some("正在调用 read · src/auth/session.ts")
        );
        assert_eq!(last_step(&paused), None, "a paused task derives no step");
        assert_eq!(
            last_step(&completed),
            None,
            "a terminal task derives no step"
        );
    }

    #[test]
    fn summarize_trace_step_formats_each_known_kind() {
        assert_eq!(
            summarize_trace_step(
                "tool_call",
                r#"{"type":"tool_call","name":"bash","summary":"cargo test"}"#
            )
            .as_deref(),
            Some("正在调用 bash · cargo test")
        );
        assert_eq!(
            summarize_trace_step(
                "tool_call",
                r#"{"type":"tool_call","name":"bash","summary":"   "}"#
            )
            .as_deref(),
            Some("正在调用 bash")
        );
        assert_eq!(
            summarize_trace_step(
                "tool_result",
                r#"{"type":"tool_result","name":"bash","is_error":false,"summary":"ok"}"#
            )
            .as_deref(),
            Some("已收到 bash 结果")
        );
        assert_eq!(
            summarize_trace_step(
                "tool_result",
                r#"{"type":"tool_result","name":"bash","is_error":true,"summary":"boom"}"#
            )
            .as_deref(),
            Some("bash 执行出错")
        );
        // The first *non-empty* line wins, with surrounding spaces trimmed.
        assert_eq!(
            summarize_trace_step(
                "assistant_text",
                r#"{"type":"assistant_text","text":"\n  第一行  \n第二行"}"#
            )
            .as_deref(),
            Some("第一行")
        );
        assert_eq!(
            summarize_trace_step(
                "state_note",
                r#"{"type":"state_note","note":"已暂停\n等待输入"}"#
            )
            .as_deref(),
            Some("已暂停")
        );

        // Unknown kinds, malformed JSON and missing fields are all `None`: the
        // summary never invents a step it cannot read.
        assert_eq!(
            summarize_trace_step("unknown_kind", r#"{"text":"x"}"#),
            None
        );
        assert_eq!(summarize_trace_step("assistant_text", "not json"), None);
        assert_eq!(
            summarize_trace_step("tool_call", r#"{"summary":"x"}"#),
            None
        );
        assert_eq!(
            summarize_trace_step("state_note", r#"{"note":"   "}"#),
            None
        );
    }

    #[test]
    fn summarize_trace_step_truncates_to_eighty_characters_on_a_char_boundary() {
        let text = "中".repeat(120);
        let payload = serde_json::json!({ "type": "state_note", "note": text }).to_string();
        let step = summarize_trace_step("state_note", &payload).unwrap();
        assert_eq!(step.chars().count(), 80);
        assert!(step.chars().all(|character| character == '中'));
        assert!(!step.contains('\n'));
    }

    #[test]
    fn task_summaries_filtered_narrows_to_matching_thread_id() {
        let directory = tempfile::tempdir().unwrap();
        let mut repository =
            RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
        let session = RootSessionId::new();
        let parent = TaskId::new();
        repository
            .create_task_with_attempt(&parent, &session, &AttemptId::new(), 1, "running")
            .unwrap();
        let child_a = TaskId::new();
        repository
            .create_child_task_with_attempt_and_objective(
                &child_a,
                &session,
                &parent,
                1,
                &AttemptId::new(),
                1,
                "running",
                "thread a work",
                ChildWriteMode::ReadOnly,
                None,
                Some("thread-a"),
                None,
                None,
                &SubagentTimeoutPolicy::default(),
            )
            .unwrap();
        let child_b = TaskId::new();
        repository
            .create_child_task_with_attempt_and_objective(
                &child_b,
                &session,
                &parent,
                1,
                &AttemptId::new(),
                1,
                "running",
                "thread b work",
                ChildWriteMode::ReadOnly,
                None,
                Some("thread-b"),
                None,
                None,
                &SubagentTimeoutPolicy::default(),
            )
            .unwrap();

        let only_a = repository
            .task_summaries_filtered(None, false, Some("thread-a"))
            .unwrap();
        assert_eq!(only_a.len(), 1);
        assert_eq!(only_a[0].task_id, child_a.to_string());
        assert_eq!(only_a[0].thread_id.as_deref(), Some("thread-a"));
    }

    #[test]
    fn task_summaries_truncates_oversized_objective_on_a_char_boundary() {
        let directory = tempfile::tempdir().unwrap();
        let mut repository =
            RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
        let session = RootSessionId::new();
        let parent = TaskId::new();
        repository
            .create_task_with_attempt(&parent, &session, &AttemptId::new(), 1, "running")
            .unwrap();
        let long_objective = format!("  {}  ", "调研".repeat(400));
        let (child, _attempt) =
            child_with_objective(&mut repository, &parent, &session, &long_objective);

        let summaries = repository.task_summaries(Some(&session), false).unwrap();
        let summary = summaries
            .iter()
            .find(|summary| summary.task_id == child.to_string())
            .unwrap();
        let objective = summary
            .objective
            .as_deref()
            .expect("objective must be present");
        assert!(
            objective.chars().count() <= 200,
            "summary objective must stay compact so ListTaskSummaries does not blow past the IPC frame cap, got {} chars",
            objective.chars().count()
        );
        assert!(objective.starts_with("调研"));
    }

    #[test]
    fn task_summaries_include_subagent_role_and_model() {
        let directory = tempfile::tempdir().unwrap();
        let mut repository =
            RuntimeRepository::open(directory.path().join("runtime.sqlite")).unwrap();
        let session = RootSessionId::new();
        let parent = TaskId::new();
        repository
            .create_task_with_attempt(&parent, &session, &AttemptId::new(), 1, "running")
            .unwrap();
        let (child, _attempt) = child_with_objective(&mut repository, &parent, &session, "work");
        repository
            .set_task_subagent_role(&child, Some(yi_agent_core::subagent::SubagentRole::Plan))
            .unwrap();
        repository.set_task_model(&child, "claude-opus").unwrap();

        let summaries = repository.task_summaries(Some(&session), false).unwrap();
        let summary = summaries
            .iter()
            .find(|summary| summary.task_id == child.to_string())
            .unwrap();
        assert_eq!(
            summary.subagent_role,
            Some(yi_agent_core::subagent::SubagentRole::Plan)
        );
        assert_eq!(summary.model.as_deref(), Some("claude-opus"));

        // The root has neither: absence must read as `None`, not a default.
        let root = summaries
            .iter()
            .find(|summary| summary.task_id == parent.to_string())
            .unwrap();
        assert_eq!(root.subagent_role, None);
        assert_eq!(root.model, None);
    }
}
