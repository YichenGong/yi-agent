use super::*;

/// 把一次 IPC 失败变成 TUI 读得懂的一句话。
///
/// 旧代码有两条路：daemon 明确拒绝时打 `daemon 拒绝<动作>: <code>: <message>`，
/// 连不上时直接把 `io` 的错误原样交出。迁移到 [`DaemonClient`] 后两者都是
/// `IpcError`，若一律加前缀，用户会在"daemon 根本没起来"时读到"daemon 拒绝
/// 取消请求"——把不可达说成拒绝，指错了要查的方向。所以拒绝加前缀、其它原样。
pub(super) fn daemon_rejection(action: &str, error: yi_agent_store::ipc::IpcError) -> String {
    match error {
        yi_agent_store::ipc::IpcError::Remote { .. } => {
            format!("daemon 拒绝{action}: {error}")
        }
        other => other.to_string(),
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
    let detail = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .inspect_task(task_id)
        .map_err(|error| error.to_string())?;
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
    yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .send_user_message(task_id, message)
        .map_err(|error| error.to_string())?;
    Ok(format!("已排队用户指令至任务: {task_id}"))
}

pub(crate) fn daemon_retry(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    // The client resolves the `session_id` hop itself; the `_at` form stays only
    // because tests drive it with an explicit session.
    yi_agent_store::ipc::DaemonClient::with_socket(socket)
        .retry_task(task_id)
        .map_err(|error| error.to_string())?;
    Ok(format!("已请求重试任务: {task_id}"))
}

pub(crate) fn daemon_pause(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    yi_agent_store::ipc::DaemonClient::with_socket(socket)
        .pause_task(task_id)
        .map_err(|error| error.to_string())?;
    Ok(format!("已请求暂停任务: {task_id}"))
}

/// Test-facing form of [`daemon_pause`]: the caller already holds the session.
///
/// Kept rather than deleted because `tui/app/tests.rs` asserts the Chinese
/// result line through it. It still sends a raw control frame — the typed
/// `pause_task` would re-resolve a `session_id` this caller just supplied.
#[cfg(test)]
pub(crate) fn daemon_pause_at(
    socket: &std::path::Path,
    session_id: &str,
    task_id: &str,
) -> Result<String, String> {
    let client = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf());
    let response = client
        .send(yi_agent_store::ipc::IpcRequest::PauseTask {
            session_id: session_id.to_owned(),
            task_id: task_id.to_owned(),
        })
        .map_err(|error| error.to_string())?;
    if !matches!(response, yi_agent_store::ipc::IpcResponse::TaskPaused) {
        return Err("daemon 返回了非暂停响应".into());
    }
    Ok(format!("已请求暂停任务: {task_id}"))
}

pub(crate) fn daemon_resume(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    yi_agent_store::ipc::DaemonClient::with_socket(socket)
        .resume_task(task_id)
        .map_err(|error| error.to_string())?;
    Ok(format!("已请求恢复任务: {task_id}"))
}

/// Test-facing form of [`daemon_resume`]; see [`daemon_pause_at`].
#[cfg(test)]
pub(crate) fn daemon_resume_at(
    socket: &std::path::Path,
    session_id: &str,
    task_id: &str,
) -> Result<String, String> {
    let client = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf());
    let response = client
        .send(yi_agent_store::ipc::IpcRequest::ResumeTask {
            session_id: session_id.to_owned(),
            task_id: task_id.to_owned(),
        })
        .map_err(|error| error.to_string())?;
    if !matches!(response, yi_agent_store::ipc::IpcResponse::TaskResumed) {
        return Err("daemon 返回了非恢复响应".into());
    }
    Ok(format!("已请求恢复任务: {task_id}"))
}

/// Test-facing form of [`daemon_retry`]; see [`daemon_pause_at`].
#[cfg(test)]
pub(crate) fn daemon_retry_at(
    socket: &std::path::Path,
    session_id: &str,
    task_id: &str,
) -> Result<String, String> {
    let client = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf());
    let response = client
        .send(yi_agent_store::ipc::IpcRequest::RetryTask {
            session_id: session_id.to_owned(),
            task_id: task_id.to_owned(),
        })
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
    let client = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf());
    match confirmation {
        None => {
            let preview = client
                .preview_cancel(task_id, recursive)
                .map_err(|error| daemon_rejection("取消请求", error))?;
            Ok(format!(
                "取消预览（{} 个任务）: {}；使用 /cancel {task_id}{} --confirm {} 在 {}s 内确认",
                preview.task_ids.len(),
                preview.task_ids.join(", "),
                if recursive { " --recursive" } else { "" },
                preview.confirmation_token,
                preview.expires_in_secs,
            ))
        }
        Some(confirmation_token) => {
            client
                .confirm_cancel(task_id, recursive, confirmation_token)
                .map_err(|error| daemon_rejection("取消请求", error))?;
            Ok(if recursive {
                format!("已递归取消任务树: {task_id}")
            } else {
                format!("已取消任务: {task_id}")
            })
        }
    }
}

pub(crate) fn daemon_review(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_review_at(&socket, task_id)
}

pub(crate) fn daemon_review_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
    let diff = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .read_diff(task_id)
        .map_err(|error| daemon_rejection("审查请求", error))?;
    Ok(format!("Delivery 审查 {task_id}\n{}", diff.delivery_json))
}

pub(crate) fn daemon_events(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_events_at(&socket, task_id)
}

pub(crate) fn daemon_events_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
    let events = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .read_events(task_id, None)
        .map_err(|error| daemon_rejection("事件请求", error))?;
    if events.is_empty() {
        return Ok(format!("Events {task_id}: 暂无事件"));
    }
    let mut output = format!("Events {}（{} 条）", task_id, events.len());
    for event in events {
        output.push_str(&format!(
            "\n{} {} {}",
            event.event_id, event.kind, event.payload_json
        ));
    }
    Ok(output)
}

pub(crate) fn daemon_diff(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_diff_at(&socket, task_id)
}

/// `/diff` output: the delivery record, then the produced unified diff body.
///
/// A missing or blank diff must not leave a dangling separator, so the patch
/// is appended only when there is something to read.
fn format_task_diff(task_id: &str, diff: &yi_agent_store::ipc::IpcTaskDiff) -> String {
    let mut out = format!("Diff {task_id}\n{}", diff.delivery_json);
    if let Some(patch) = diff.diff.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str("\n\n");
        out.push_str(patch);
    }
    out
}

pub(crate) fn daemon_diff_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
    let diff = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .read_diff(task_id)
        .map_err(|error| daemon_rejection("diff 请求", error))?;
    Ok(format_task_diff(task_id, &diff))
}

pub(crate) fn daemon_mailbox(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_mailbox_at(&socket, task_id)
}

pub(crate) fn daemon_mailbox_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
    let messages = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .read_mailbox(task_id)
        .map_err(|error| daemon_rejection("mailbox 请求", error))?;
    if messages.is_empty() {
        return Ok(format!("Mailbox {task_id}: 暂无消息"));
    }
    let mut output = format!("Mailbox {}（{} 条）", task_id, messages.len());
    for message in messages {
        output.push_str(&format!(
            "\n{} {} priority={} {}",
            message.message_id, message.kind, message.priority, message.payload_json
        ));
    }
    Ok(output)
}

pub(crate) fn daemon_status_at(socket: &std::path::Path) -> Result<String, String> {
    let status = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .status()
        .map_err(|error| daemon_rejection("请求", error))?;
    // 「运行中」回答不了「改完设置是否立刻生效」——那正是用户会来问的
    // 那一半。旧 daemon 不是错误，但不能被描述成会热加载。
    let live = match status.live_apply_version {
        Some(version) => format!("设置热生效: 支持（版本 {version}）"),
        None => "设置热生效: 不支持（旧 daemon，只影响尚未开始的工作）".to_string(),
    };
    Ok(format!(
        "daemon 运行中（event high-water: {}）；{live}",
        status.high_water_event_id
    ))
}

pub(crate) fn daemon_stop_at(socket: &std::path::Path) -> Result<String, String> {
    yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .stop()
        .map_err(|error| daemon_rejection("请求", error))?;
    Ok("daemon 正在停止".to_string())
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
    let tasks = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .list_tasks(session_id, active_only, None)
        .map_err(|error| error.to_string())?;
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
    let tasks = match yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf())
        .list_tasks(Some(root.session_id), false, None)
    {
        Ok(tasks) => tasks,
        Err(error) => return SubagentListState::from_error(error.to_string()),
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

#[cfg(test)]
mod rejection_tests {
    use super::*;

    /// A daemon that says "no" must not be reported as a daemon that is gone.
    ///
    /// The migration to [`DaemonClient`] collapsed two very different lines
    /// into one `map_err`: a `Remote` rejection ("the daemon answered and
    /// refused") and a transport failure ("there is no daemon"). The old code
    /// prefixed only the first. Prefixing both tells a user whose daemon is not
    /// running to look for a permission problem, so this pins the split.
    #[test]
    fn a_rejection_is_prefixed_but_a_transport_failure_is_not() {
        let rejection = daemon_rejection(
            "取消请求",
            yi_agent_store::ipc::IpcError::Remote {
                code: yi_agent_store::ipc::IpcErrorCode::InvalidState,
                message: Some("no such task".into()),
            },
        );
        assert!(
            rejection.starts_with("daemon 拒绝取消请求: "),
            "a rejection must name the daemon as the refuser, got: {rejection}"
        );
        assert!(
            rejection.contains("no such task"),
            "the daemon's own message must survive, got: {rejection}"
        );

        let transport = daemon_rejection(
            "取消请求",
            yi_agent_store::ipc::IpcError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "socket missing",
            )),
        );
        assert!(
            !transport.contains("拒绝"),
            "a transport failure must never claim the daemon answered, got: {transport}"
        );
        assert!(
            transport.contains("socket missing"),
            "the transport cause must survive verbatim, got: {transport}"
        );
    }
}

#[cfg(all(test, unix))]
mod diff_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    /// A one-shot daemon that answers the next `ReadTaskDiff` with `diff`.
    ///
    /// The returned `TempDir` must stay alive for the whole test: dropping it
    /// unlinks the socket and turns a failed assertion into a confusing
    /// "connection refused" instead of the rendered output.
    fn serve_task_diff(
        task_id: &str,
        delivery_json: &str,
        diff: Option<&str>,
    ) -> (tempfile::TempDir, std::thread::JoinHandle<()>) {
        let directory = tempfile::TempDir::new().unwrap();
        let socket = directory.path().join("runtime.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let reply = yi_agent_store::ipc::IpcResponse::TaskDiff {
            task_id: task_id.to_owned(),
            delivery_json: delivery_json.to_owned(),
            diff: diff.map(str::to_owned),
        };
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = Vec::new();
            {
                let mut reader = BufReader::new(&stream);
                reader.read_until(b'\n', &mut line).unwrap();
            }
            let envelope: yi_agent_store::ipc::RequestEnvelope =
                serde_json::from_slice(&line).unwrap();
            let reply = yi_agent_store::ipc::ResponseEnvelope {
                protocol_version: yi_agent_store::ipc::PROTOCOL_VERSION,
                request_id: envelope.request_id,
                event_id: None,
                event: None,
                result: reply,
            };
            let mut frame = serde_json::to_vec(&reply).unwrap();
            frame.push(b'\n');
            stream.write_all(&frame).unwrap();
        });
        (directory, server)
    }

    /// `/diff` is supposed to show the change, not just the delivery record.
    ///
    /// The daemon already produces a unified diff; dropping it here left the
    /// user reading a JSON blob and then opening a shell to see what changed.
    #[test]
    fn daemon_diff_at_includes_unified_diff_body_when_present() {
        let delivery = r#"{"delivery":"ready"}"#;
        let patch = "--- a/foo.rs\n+++ b/foo.rs\n+hello";
        let (directory, server) = serve_task_diff("task-1", delivery, Some(patch));
        let output = daemon_diff_at(&directory.path().join("runtime.sock"), "task-1").unwrap();
        server.join().unwrap();

        assert!(
            output.contains("Diff task-1"),
            "header missing, got: {output}"
        );
        assert!(
            output.contains(delivery),
            "delivery json missing, got: {output}"
        );
        assert!(
            output.contains("--- a/foo.rs"),
            "the unified diff body must reach /diff, got: {output}"
        );
        assert!(
            output.ends_with(patch),
            "the patch must be rendered verbatim after the header, got: {output}"
        );
    }

    /// No diff (never delivered, worktree reclaimed) must not add a dangling
    /// separator or trailing blank lines: `/diff` would look truncated.
    #[test]
    fn daemon_diff_at_omits_diff_when_absent_or_blank() {
        let delivery = r#"{"delivery":"ready"}"#;
        let expected = format!("Diff task-1\n{delivery}");
        for diff in [None, Some("   "), Some("\n\t \n")] {
            let (directory, server) = serve_task_diff("task-1", delivery, diff);
            let output = daemon_diff_at(&directory.path().join("runtime.sock"), "task-1").unwrap();
            server.join().unwrap();

            assert_eq!(
                output, expected,
                "a missing or blank diff must render exactly the header and delivery (diff: {diff:?})"
            );
        }
    }
}
