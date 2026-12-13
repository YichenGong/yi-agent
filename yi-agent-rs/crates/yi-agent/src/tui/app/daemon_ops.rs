use super::*;

pub(crate) fn format_ipc_error(
    code: yi_agent_store::ipc::IpcErrorCode,
    message: Option<String>,
) -> String {
    match message {
        Some(message) => format!("{code}: {message}"),
        None => code.to_string(),
    }
}

pub(crate) fn daemon_agents_summary(
    workdir: &std::path::Path,
    args: Option<&str>,
) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_agents_summary_at(&socket, args)
}

#[cfg(test)]
pub(crate) fn daemon_agent_detail_at(
    socket: &std::path::Path,
    task_id: &str,
) -> Result<String, String> {
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::InspectTask {
            task_id: task_id.to_owned(),
        },
    )
    .map_err(|error| error.to_string())?;
    let yi_agent_store::ipc::IpcResponse::TaskDetail(detail) = response else {
        return Err("daemon 返回了非任务详情响应".into());
    };
    Ok(format!(
        "Agent {}\nsession: {}\nparent: {}\ndepth: {}\nstate: {}\ndelivery: {}",
        detail.task_id,
        detail.session_id,
        detail.parent_task_id.as_deref().unwrap_or("(root)"),
        detail.depth,
        detail.state,
        detail.delivery_json,
    ))
}

pub(crate) fn parse_cancel_args(args: Option<&str>) -> Result<(&str, bool, Option<&str>), String> {
    let usage = "用法: /cancel <task-id> [--recursive] [--confirm <token>]";
    let Some(args) = args else {
        return Err(usage.into());
    };
    let mut parts = args.split_whitespace();
    let Some(task_id) = parts.next() else {
        return Err(usage.into());
    };
    let mut recursive = false;
    let mut confirmation = None;
    while let Some(argument) = parts.next() {
        match argument {
            "--recursive" if !recursive => recursive = true,
            "--confirm" if confirmation.is_none() => {
                confirmation = Some(parts.next().ok_or_else(|| usage.to_string())?);
            }
            _ => return Err(usage.into()),
        }
    }
    Ok((task_id, recursive, confirmation))
}

pub(crate) fn parse_retry_args(args: Option<&str>) -> Result<&str, String> {
    parse_pause_resume_args(args, "retry")
}

pub(crate) fn parse_review_args(args: Option<&str>) -> Result<&str, String> {
    parse_pause_resume_args(args, "review")
}

pub(crate) fn parse_pause_resume_args<'a>(
    args: Option<&'a str>,
    command: &str,
) -> Result<&'a str, String> {
    let usage = || format!("用法: /{command} <task-id>");
    let Some(args) = args else {
        return Err(usage());
    };
    let mut parts = args.split_whitespace();
    let Some(task_id) = parts.next() else {
        return Err(usage());
    };
    if parts.next().is_some() {
        return Err(usage());
    }
    Ok(task_id)
}

pub(crate) fn parse_user_message_args(args: Option<&str>) -> Result<(&str, &str), String> {
    let Some(args) = args.map(str::trim).filter(|args| !args.is_empty()) else {
        return Err("用法: /message <task-id> <text>".into());
    };
    let Some((task_id, message)) = args.split_once(char::is_whitespace) else {
        return Err("用法: /message <task-id> <text>".into());
    };
    let message = message.trim();
    if task_id.is_empty() || message.is_empty() {
        return Err("用法: /message <task-id> <text>".into());
    }
    Ok((task_id, message))
}

pub(crate) fn daemon_user_message(
    workdir: &std::path::Path,
    task_id: &str,
    message: &str,
) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_user_message_at(&socket, task_id, message)
}

pub(crate) fn daemon_user_message_at(
    socket: &std::path::Path,
    task_id: &str,
    message: &str,
) -> Result<String, String> {
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::SendUserMessage {
            task_id: task_id.to_owned(),
            message: message.to_owned(),
        },
    )
    .map_err(|error| error.to_string())?;
    if !matches!(response, yi_agent_store::ipc::IpcResponse::MessageQueued) {
        return Err("daemon 返回了非消息响应".into());
    }
    Ok(format!("已排队用户指令至任务: {task_id}"))
}

pub(crate) fn daemon_task_session_at(
    socket: &std::path::Path,
    task_id: &str,
) -> Result<String, String> {
    match yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::InspectTask {
            task_id: task_id.into(),
        },
    )
    .map_err(|error| error.to_string())?
    {
        yi_agent_store::ipc::IpcResponse::TaskDetail(detail) => Ok(detail.session_id),
        yi_agent_store::ipc::IpcResponse::Error { code, message } => {
            Err(format_ipc_error(code, message))
        }
        _ => Err("daemon 返回了非任务详情响应".into()),
    }
}

pub(crate) fn daemon_retry(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    let session_id = daemon_task_session_at(&socket, task_id)?;
    daemon_retry_at(&socket, &session_id, task_id)
}

pub(crate) fn daemon_pause(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    let session_id = daemon_task_session_at(&socket, task_id)?;
    daemon_pause_at(&socket, &session_id, task_id)
}

pub(crate) fn daemon_pause_at(
    socket: &std::path::Path,
    session_id: &str,
    task_id: &str,
) -> Result<String, String> {
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::PauseTask {
            session_id: session_id.to_owned(),
            task_id: task_id.to_owned(),
        },
    )
    .map_err(|error| error.to_string())?;
    if !matches!(response, yi_agent_store::ipc::IpcResponse::TaskPaused) {
        return Err("daemon 返回了非暂停响应".into());
    }
    Ok(format!("已请求暂停任务: {task_id}"))
}

pub(crate) fn daemon_resume(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    let session_id = daemon_task_session_at(&socket, task_id)?;
    daemon_resume_at(&socket, &session_id, task_id)
}

pub(crate) fn daemon_resume_at(
    socket: &std::path::Path,
    session_id: &str,
    task_id: &str,
) -> Result<String, String> {
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::ResumeTask {
            session_id: session_id.to_owned(),
            task_id: task_id.to_owned(),
        },
    )
    .map_err(|error| error.to_string())?;
    if !matches!(response, yi_agent_store::ipc::IpcResponse::TaskResumed) {
        return Err("daemon 返回了非恢复响应".into());
    }
    Ok(format!("已请求恢复任务: {task_id}"))
}

pub(crate) fn daemon_retry_at(
    socket: &std::path::Path,
    session_id: &str,
    task_id: &str,
) -> Result<String, String> {
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::RetryTask {
            session_id: session_id.to_owned(),
            task_id: task_id.to_owned(),
        },
    )
    .map_err(|error| error.to_string())?;
    if !matches!(response, yi_agent_store::ipc::IpcResponse::TaskRetried) {
        return Err("daemon 返回了非重试响应".into());
    }
    Ok(format!("已请求重试任务: {task_id}"))
}

pub(crate) fn daemon_cancel(
    workdir: &std::path::Path,
    task_id: &str,
    recursive: bool,
    confirmation: Option<&str>,
) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_cancel_at(&socket, task_id, recursive, confirmation)
}

pub(crate) fn daemon_cancel_at(
    socket: &std::path::Path,
    task_id: &str,
    recursive: bool,
    confirmation: Option<&str>,
) -> Result<String, String> {
    let request = match confirmation {
        Some(confirmation_token) => yi_agent_store::ipc::IpcRequest::ConfirmCancel {
            task_id: task_id.to_owned(),
            recursive,
            confirmation_token: confirmation_token.to_owned(),
        },
        None => yi_agent_store::ipc::IpcRequest::PreviewCancel {
            task_id: task_id.to_owned(),
            recursive,
        },
    };
    let response =
        yi_agent_store::ipc::send_request(socket, request).map_err(|error| error.to_string())?;
    match response {
        yi_agent_store::ipc::IpcResponse::CancelPreview {
            confirmation_token,
            task_ids,
            expires_in_secs,
            ..
        } => Ok(format!(
            "取消预览（{} 个任务）: {}；使用 /cancel {task_id}{} --confirm {confirmation_token} 在 {expires_in_secs}s 内确认",
            task_ids.len(),
            task_ids.join(", "),
            if recursive { " --recursive" } else { "" },
        )),
        yi_agent_store::ipc::IpcResponse::TaskCancelled => Ok(if recursive {
            format!("已递归取消任务树: {task_id}")
        } else {
            format!("已取消任务: {task_id}")
        }),
        yi_agent_store::ipc::IpcResponse::Error { code, message } => Err(format!(
            "daemon 拒绝取消请求: {}",
            format_ipc_error(code, message)
        )),
        _ => Err("daemon 返回了非取消响应".into()),
    }
}

pub(crate) fn daemon_review(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_review_at(&socket, task_id)
}

pub(crate) fn daemon_review_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::ReadTaskDiff {
            task_id: task_id.to_owned(),
        },
    )
    .map_err(|error| error.to_string())?;
    match response {
        yi_agent_store::ipc::IpcResponse::TaskDiff { delivery_json, .. } => {
            Ok(format!("Delivery 审查 {task_id}\n{delivery_json}"))
        }
        yi_agent_store::ipc::IpcResponse::Error { code, message } => Err(format!(
            "daemon 拒绝审查请求: {}",
            format_ipc_error(code, message)
        )),
        _ => Err("daemon 返回了非审查响应".into()),
    }
}

pub(crate) fn daemon_events(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_events_at(&socket, task_id)
}

pub(crate) fn daemon_events_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::ReadTaskEvents {
            task_id: task_id.to_owned(),
            after_event_id: None,
        },
    )
    .map_err(|error| error.to_string())?;
    match response {
        yi_agent_store::ipc::IpcResponse::TaskEvents { events } if events.is_empty() => {
            Ok(format!("Events {task_id}: 暂无事件"))
        }
        yi_agent_store::ipc::IpcResponse::TaskEvents { events } => {
            let mut output = format!("Events {}（{} 条）", task_id, events.len());
            for event in events {
                output.push_str(&format!(
                    "\n{} {} {}",
                    event.event_id, event.kind, event.payload_json
                ));
            }
            Ok(output)
        }
        yi_agent_store::ipc::IpcResponse::Error { code, message } => Err(format!(
            "daemon 拒绝事件请求: {}",
            format_ipc_error(code, message)
        )),
        _ => Err("daemon 返回了非事件响应".into()),
    }
}

pub(crate) fn daemon_diff(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_diff_at(&socket, task_id)
}

pub(crate) fn daemon_diff_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::ReadTaskDiff {
            task_id: task_id.to_owned(),
        },
    )
    .map_err(|error| error.to_string())?;
    match response {
        yi_agent_store::ipc::IpcResponse::TaskDiff { delivery_json, .. } => {
            Ok(format!("Diff {task_id}\n{delivery_json}"))
        }
        yi_agent_store::ipc::IpcResponse::Error { code, message } => Err(format!(
            "daemon 拒绝 diff 请求: {}",
            format_ipc_error(code, message)
        )),
        _ => Err("daemon 返回了非 diff 响应".into()),
    }
}

pub(crate) fn daemon_mailbox(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_mailbox_at(&socket, task_id)
}

pub(crate) fn daemon_mailbox_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::ReadTaskMailbox {
            task_id: task_id.to_owned(),
        },
    )
    .map_err(|error| error.to_string())?;
    match response {
        yi_agent_store::ipc::IpcResponse::TaskMailbox { messages } if messages.is_empty() => {
            Ok(format!("Mailbox {task_id}: 暂无消息"))
        }
        yi_agent_store::ipc::IpcResponse::TaskMailbox { messages } => {
            let mut output = format!("Mailbox {}（{} 条）", task_id, messages.len());
            for message in messages {
                output.push_str(&format!(
                    "\n{} {} priority={} {}",
                    message.message_id, message.kind, message.priority, message.payload_json
                ));
            }
            Ok(output)
        }
        yi_agent_store::ipc::IpcResponse::Error { code, message } => Err(format!(
            "daemon 拒绝 mailbox 请求: {}",
            format_ipc_error(code, message)
        )),
        _ => Err("daemon 返回了非 mailbox 响应".into()),
    }
}

pub(crate) fn daemon_status_at(socket: &std::path::Path) -> Result<String, String> {
    let response =
        yi_agent_store::ipc::send_request(socket, yi_agent_store::ipc::IpcRequest::Status)
            .map_err(|error| error.to_string())?;
    match response {
        yi_agent_store::ipc::IpcResponse::Status {
            high_water_event_id,
            live_apply_version,
        } => {
            // 「运行中」回答不了「改完设置是否立刻生效」——那正是用户会来问的
            // 那一半。旧 daemon 不是错误，但不能被描述成会热加载。
            let live = match live_apply_version {
                Some(version) => format!("设置热生效: 支持（版本 {version}）"),
                None => "设置热生效: 不支持（旧 daemon，只影响尚未开始的工作）".to_string(),
            };
            Ok(format!(
                "daemon 运行中（event high-water: {high_water_event_id}）；{live}"
            ))
        }
        yi_agent_store::ipc::IpcResponse::Error { code, message } => {
            Err(format!("daemon 拒绝请求: {code:?} {message:?}"))
        }
        other => Err(format!("daemon 返回了非预期响应: {other:?}")),
    }
}

pub(crate) fn daemon_stop_at(socket: &std::path::Path) -> Result<String, String> {
    let response = yi_agent_store::ipc::send_request(socket, yi_agent_store::ipc::IpcRequest::Stop)
        .map_err(|error| error.to_string())?;
    match response {
        yi_agent_store::ipc::IpcResponse::Stopping => Ok("daemon 正在停止".to_string()),
        yi_agent_store::ipc::IpcResponse::Error { code, message } => {
            Err(format!("daemon 拒绝请求: {code:?} {message:?}"))
        }
        other => Err(format!("daemon 返回了非预期响应: {other:?}")),
    }
}

pub(crate) fn daemon_agents_summary_at(
    socket: &std::path::Path,
    args: Option<&str>,
) -> Result<String, String> {
    let (session_id, active_only, title, excluded_task_id, empty_label) =
        match args.map(str::trim).filter(|args| !args.is_empty()) {
            None => {
                let root = crate::tui::subagents::current_attached_root().ok_or_else(|| {
                    "当前 TUI 未接入 subagent runtime；使用 /agents --all 查看 daemon 全部任务"
                        .to_string()
                })?;
                (
                    Some(root.session_id),
                    false,
                    "Current session",
                    Some(root.task_id),
                    "暂无子任务",
                )
            }
            Some("--all") => (None, false, "All agents", None, "暂无任务"),
            Some("--active") => (None, true, "Active agents", None, "暂无任务"),
            Some(_) => return Err("用法: /agents [--all|--active]".into()),
        };
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
            session_id,
            active_only,
            thread_id: None,
        },
    )
    .map_err(|error| error.to_string())?;
    let yi_agent_store::ipc::IpcResponse::TaskSummaries { tasks } = response else {
        return Err("daemon 返回了非任务摘要响应".into());
    };
    Ok(format_agents_summary(
        title,
        tasks,
        excluded_task_id.as_deref(),
        empty_label,
    ))
}

/// The children of the root this TUI is attached to, for the subagent tab.
///
/// A list is navigation, not a work surface: a detached root yields an empty
/// list rather than an error the user has to dismiss, so Ctrl+P keeps working
/// in every runtime state. But a *connected* root whose fetch fails must not
/// masquerade as "no children": the failure is carried as `fetch_error` so the
/// list can say it could not reach the daemon.
pub(crate) fn subagent_children_at(socket: &std::path::Path) -> SubagentListState {
    let Some(root) = crate::tui::subagents::current_attached_root() else {
        return SubagentListState::default();
    };
    let response = match yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
            session_id: Some(root.session_id),
            active_only: false,
            thread_id: None,
        },
    ) {
        Ok(response) => response,
        Err(error) => return SubagentListState::from_error(error.to_string()),
    };
    let yi_agent_store::ipc::IpcResponse::TaskSummaries { tasks } = response else {
        return SubagentListState::from_error("daemon 返回了非任务摘要响应");
    };
    let items = tasks
        .into_iter()
        .filter(|task| !task.is_root && task.task_id != root.task_id)
        .map(|task| {
            let presentation = task_state_presentation(&task.state);
            let terminal = presentation.is_terminal;
            SubagentListItem {
                active: !terminal,
                task_id: task.task_id,
                objective: task.objective,
                state: task.state,
                // A finished task has no current step; the daemon may omit it,
                // and the mapping drops it defensively for terminal rows.
                last_step: if terminal { None } else { task.last_step },
                parent_task_id: task.parent_task_id,
                subagent_role: task.subagent_role,
                model: task.model,
                usage: SubagentUsage {
                    input_tokens: task.usage.input_tokens,
                    output_tokens: task.usage.output_tokens,
                    cache_read_tokens: task.usage.cache_read_tokens,
                },
            }
        })
        .collect();
    SubagentListState::with_root(items, Some(root.task_id))
}

/// The subset of a task summary the tree builder reads.
///
/// `IpcTaskSummary` is a foreign type but `TreeNodeSource` is local, so the impl
/// is allowed here. It lets `/agents` render the same `├─`/`└─` tree the popup
/// list uses, from the daemon's flat snapshot.
impl TreeNodeSource for yi_agent_store::ipc::IpcTaskSummary {
    fn task_id(&self) -> &str {
        &self.task_id
    }

    fn parent_task_id(&self) -> Option<&str> {
        self.parent_task_id.as_deref()
    }

    fn state(&self) -> &str {
        &self.state
    }
}

/// `/agents` output: a `├─`/`└─`-indented tree instead of the old flat list.
///
/// The daemon returns a flat snapshot with `parent_task_id` links; the shared
/// tree builder turns it into the same hierarchical rows the Ctrl+P list draws.
/// When `excluded_task_id` is set (the current-session view) that task is the
/// implicit root and its children are the depth-0 rows; otherwise every
/// `is_root` task becomes a depth-0 row marked `**root**`, so `/agents --all`
/// reads as one forest grouped by root.
pub(crate) fn format_agents_summary(
    title: &str,
    tasks: Vec<yi_agent_store::ipc::IpcTaskSummary>,
    excluded_task_id: Option<&str>,
    empty_label: &str,
) -> String {
    let tasks: Vec<_> = tasks
        .into_iter()
        .filter(|task| Some(task.task_id.as_str()) != excluded_task_id)
        .collect();
    if tasks.is_empty() {
        return format!("**{title}**\n\n{empty_label}");
    }
    let mut output = format!("**{title} ({})**", tasks.len());
    // The current-session view roots at the excluded task; `--all` roots at the
    // forest's own root tasks. Either way the builder yields the display order.
    let nodes = build_subagent_tree(
        &tasks,
        excluded_task_id,
        &std::collections::HashSet::new(),
        false,
    );
    for node in nodes {
        let task = &tasks[node.item_index];
        let presentation = task_state_presentation(&task.state);
        let prefix = tree_prefix(node.depth, node.is_last_sibling, &node.ancestor_guides);
        let role = format_role_badge(task.subagent_role)
            .map(|badge| format!("[{badge}] "))
            .unwrap_or_default();
        let label = task
            .objective
            .clone()
            .unwrap_or_else(|| short_task_id(&task.task_id).to_string());

        let mut line = format!("{prefix}{} {role}{label}", presentation.icon);
        let total = task
            .usage
            .input_tokens
            .saturating_add(task.usage.output_tokens);
        if total > 0 {
            line.push_str(&format!("  {}", format_tokens_compact(total)));
        }
        if !presentation.is_terminal
            && let Some(step) = &task.last_step
        {
            line.push_str(&format!(" · {step}"));
        }
        if task.is_root && excluded_task_id.is_none() {
            line.push_str(" **root**");
        }
        output.push('\n');
        output.push_str(&line);
    }
    output
}
