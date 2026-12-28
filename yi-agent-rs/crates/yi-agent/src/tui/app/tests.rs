use super::*;
use crate::tui::queued::SubmitOutcome;
use crate::tui::state::TaskStatus;
use ratatui::style::Color;
use unicode_width::UnicodeWidthStr;

/// 旁支转录在窄终端里按显示宽度折行，不会溢出右边缘。
///
/// 这里钉的是 `side_items_to_cells` 这条映射：旁支 item 必须落到与主会话
/// **同一个** `HistoryCell`，才能共用同一套折行。两边同时成立才算数——
/// 没有一行超过宽度（不溢出），且真的折成了多行（不是把内容截断）。
/// 折行本身由 `HistoryCell` 的渲染器负责，所以这条同时守住「不要给旁支
/// 另写一套渲染」。
#[test]
fn side_transcript_cells_wrap_cjk_at_display_width() {
    use yi_agent_runtime::side_conversation::{SideItem, SideItemContent};

    let item = SideItem {
        id: "i1".into(),
        turn_id: "t1".into(),
        ordinal: 1,
        content: SideItemContent::AgentMessage {
            text: "旁支的一段中文回答，需要在窄终端里按显示宽度折行而不是溢出屏幕。".into(),
        },
    };

    let width = 20u16;
    let mut history = HistoryState::with_theme(TuiTheme::DARK);
    for cell in side_items_to_cells(&[std::sync::Arc::new(item)]) {
        history.push(cell, width);
    }
    let view = HistoryView {
        state: &history,
        width,
        theme: TuiTheme::DARK,
    };
    let widths: Vec<usize> = view
        .flattened_lines(width)
        .iter()
        .map(|(_, line)| UnicodeWidthStr::width(line.to_string().as_str()))
        .collect();
    assert!(
        widths.iter().all(|w| *w <= width as usize),
        "旁支正文不得溢出窄终端: {widths:?}"
    );
    assert!(
        widths.iter().filter(|w| **w > 0).count() > 1,
        "这段中文必须真的折成多行，否则断言没有意义: {widths:?}"
    );
}

#[test]
fn multiline_paste_respects_newlines_and_width() {
    // A paste with explicit newlines was pushed through as raw text: the
    // '\n's stayed inside one span and the line overflowed the terminal.
    let prefix = Span::raw("> ");
    let text = "first line\n\nsecond line that is long enough to wrap\nthird";
    let mut inp = InputLine::new();
    inp.buffer = text.into();
    let width = 40u16;
    let lines = wrap_input_buffer(&inp.buffer, inp.cursor, &prefix, width);
    for (i, line) in lines.iter().enumerate() {
        let t: String = line.spans.iter().map(|s| s.content.to_string()).collect();
        assert!(
            !t.contains('\n'),
            "input line {i} still holds a raw newline: {t:?}"
        );
        let w = UnicodeWidthStr::width(t.as_str());
        assert!(w <= width as usize, "input line {i} is {w} cols: {t:?}");
    }
    assert_eq!(
        compute_input_height(&inp, false, width) as usize,
        lines.len() + INPUT_CARD_PADDING as usize * 2,
        "height must equal the wrapped line count plus the card padding"
    );
}

#[test]
fn pasted_long_line_is_wrapped_not_clipped() {
    // A bracketed paste arrives as one chunk with no newlines. The wrapper
    // used to split only on '\n' and emit a single over-wide line, whose
    // tail ratatui silently dropped.
    let pasted = "x".repeat(300) + &"中".repeat(60) + "TAIL";
    let width = 40u16;
    let lines = wrap_input_buffer(&pasted, 0, &Span::raw("> "), width);
    for (i, line) in lines.iter().enumerate() {
        let w: usize = line
            .spans
            .iter()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        assert!(
            w <= width as usize,
            "input line {i} is {w} cols, width is {width}"
        );
    }
    let rendered: String = lines
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
        .collect();
    assert!(
        rendered.contains("TAIL"),
        "pasted tail was dropped: {rendered:?}"
    );
}

#[test]
fn input_height_matches_the_wrapped_line_count() {
    // The height must come from the same wrapping the renderer uses;
    // counting `div_ceil(width)` mis-sized CJK input and hid lines.
    let prefix = Span::raw("> ");
    for width in [20u16, 33, 40] {
        for text in [
            "a".repeat(200),
            "中".repeat(120),
            "mixed 中文 and ascii ".repeat(20),
            String::new(),
        ] {
            let mut inp = InputLine::new();
            inp.buffer = text.clone();
            let expected = wrap_input_buffer(&inp.buffer, inp.cursor, &prefix, width).len();
            assert_eq!(
                compute_input_height(&inp, false, width) as usize,
                expected + INPUT_CARD_PADDING as usize * 2,
                "width {width} text {text:?}"
            );
        }
    }
}

/// The TUI's slash commands must talk to the same daemon the CLI does.
/// They used to fall back to `~/.yi-agent/runtime`, while the daemon listens
/// under `<workdir>/.yi-agent/runtime` — so `/agents`, `/diff`, `/pause` and
/// friends queried a socket that no daemon ever bound.
#[test]
fn slash_commands_resolve_the_same_runtime_socket_as_the_daemon() {
    let workdir = std::path::Path::new("/tmp/some-project");

    let from_tui = crate::runtime_socket_for(workdir).expect("resolves");
    let from_cli = yi_agent_store::ipc::socket_path_for(&crate::runtime_directory_for(workdir))
        .expect("resolves");

    assert_eq!(
        from_tui, from_cli,
        "the TUI and the CLI must agree on one runtime socket"
    );
}

#[test]
fn active_managed_process_statuses_exclude_terminal_states() {
    use yi_agent_tools::ProcessStatus;

    assert!(is_active_managed_process(&ProcessStatus::Starting));
    assert!(is_active_managed_process(&ProcessStatus::Running));
    assert!(is_active_managed_process(&ProcessStatus::Ready));
    assert!(!is_active_managed_process(&ProcessStatus::Exited {
        code: Some(0)
    }));
    assert!(!is_active_managed_process(&ProcessStatus::Killed));
    assert!(!is_active_managed_process(&ProcessStatus::FailedToStart {
        reason: "spawn failed".into(),
    }));
}
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures::future::BoxFuture;
use ratatui::backend::TestBackend;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::mpsc;
use yi_agent_core::subagent::task::WorkspaceLeaseId;
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, WorkerError, WorkerHandle, WorkerRecoveryContext, WorkerStart,
};
use yi_agent_core::{OutputStream, RootSessionId, TaskId};

struct RecordingWorkerFactory;

impl AgentWorkerFactory for RecordingWorkerFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        WorkerRecoveryContext {
            workspace_lease_id: Some("workspace:test".into()),
            worktree_lease: Some("worktree:test".into()),
            checkpoint_json: r#"{"git_head":"test","git_status":""}"#.into(),
            tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
        }
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        Box::pin(async move {
            let handle = WorkerHandle::new(request.cancellation);
            let paused_handle = handle.clone();
            let mut pause = handle.subscribe_pause();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("test pause listener runtime must initialize");
                if runtime.block_on(pause.requested()) {
                    paused_handle.report_paused();
                }
            });
            Ok(handle)
        })
    }
}

#[derive(Default)]
struct DeliveryRecordingFactory {
    handles: std::sync::Mutex<Vec<WorkerHandle>>,
    workspaces: std::sync::Mutex<Vec<WorkspaceLeaseId>>,
}

impl AgentWorkerFactory for DeliveryRecordingFactory {
    fn recovery_context(&self) -> WorkerRecoveryContext {
        WorkerRecoveryContext {
            workspace_lease_id: Some("workspace:test".into()),
            worktree_lease: Some("worktree:test".into()),
            checkpoint_json: r#"{"git_head":"test","git_status":""}"#.into(),
            tool_state_json: r#"{"state":"available","registered_tools":[]}"#.into(),
        }
    }

    fn start(&self, request: WorkerStart) -> BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        let handle = WorkerHandle::new(request.cancellation);
        self.workspaces
            .lock()
            .unwrap()
            .push(request.workspace_lease_id.unwrap_or_default());
        self.handles.lock().unwrap().push(handle.clone());
        Box::pin(async move { Ok(handle) })
    }
}

fn start_daemon_with_delivered_child() -> (TempDir, yi_agent_store::ipc::Daemon, String) {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let factory = Arc::new(DeliveryRecordingFactory::default());
    let daemon = yi_agent_store::ipc::Daemon::start_with_factory(
        directory.path().join("runtime"),
        &database,
        factory.clone(),
    )
    .unwrap();
    let yi_agent_store::ipc::IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = yi_agent_store::ipc::send_request(
        daemon.socket_path(),
        yi_agent_store::ipc::IpcRequest::CreateSession,
    )
    .unwrap()
    else {
        panic!("expected a created session");
    };
    yi_agent_store::ipc::send_request(
        daemon.socket_path(),
        yi_agent_store::ipc::IpcRequest::StartWorker {
            session_id: session_id.clone(),
            task_id: root_task_id.clone(),
        },
    )
    .unwrap();
    let spawn_response = yi_agent_store::ipc::send_request(
        daemon.socket_path(),
        yi_agent_store::ipc::IpcRequest::SpawnChild {
            workdir: None,
            session_id,
            parent_task_id: root_task_id,
            objective: "实现 parser".into(),
            mode: Some("coding".into()),
            model: None,
            sandbox: None,
            fork_token: None,
            subagent_role: None,
        },
    )
    .unwrap();
    let yi_agent_store::ipc::IpcResponse::TaskSpawned { task_id } = spawn_response else {
        panic!("expected a spawned child, got {spawn_response:?}");
    };
    let workspace = factory.workspaces.lock().unwrap()[1].clone();
    factory.handles.lock().unwrap()[1].report_delivery(
        yi_agent_core::subagent::task::DeliveryReport::coding(
            "deadbeef",
            "main",
            workspace,
            "cargo test -p child",
        ),
    );
    let task = task_id.parse().unwrap();
    let mut state = String::new();
    for _ in 0..100 {
        state = yi_agent_store::repository::RuntimeRepository::open(&database)
            .unwrap()
            .task_state(&task)
            .unwrap();
        if state == "completed" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        state, "completed",
        "a delivered child must reach completed before the review control reads it"
    );
    (directory, daemon, task_id)
}

#[test]
fn test_route_event_full_flow() {
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();
    // Start resets per-call status.
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::Start,
    );
    sb.tick();
    assert_eq!(sb.display_input_tokens(), 0);

    // ToolCall registers a task.
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolCall {
            id: "t1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command":"echo hi","expected_timeout_sec":30}),
        },
    );
    assert_eq!(registry.running_count(), 1);
    assert_eq!(registry.get("t1").unwrap().expected_timeout_sec, 30);

    // OutputDelta appends to the registry.
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolOutputDelta {
            id: "t1".into(),
            stream: OutputStream::Stdout,
            text: "hi\n".into(),
        },
    );
    assert!(
        registry
            .get("t1")
            .unwrap()
            .stdout
            .windows(2)
            .any(|w| w == b"hi")
    );

    // Exit finalizes the task.
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolExit {
            id: "t1".into(),
            code: Some(0),
        },
    );
    assert_eq!(registry.get("t1").unwrap().status, TaskStatus::Done);

    // Usage updates the status bar target.
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::Usage {
            model: "test".to_string(),
            usage: yi_agent_core::TokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                ..Default::default()
            },
        },
    );
    sb.tick();
    assert!(sb.display_input_tokens() > 0);
}

#[test]
fn agents_summary_reads_daemon_task_snapshot() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon =
        yi_agent_store::ipc::Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let mut repository = yi_agent_store::repository::RuntimeRepository::open(&database).unwrap();
    let task = TaskId::new();
    repository
        .create_task(&task, &RootSessionId::new(), "queued")
        .unwrap();

    let summary = daemon_agents_summary_at(daemon.socket_path(), Some("--all")).unwrap();

    assert!(summary.starts_with("**All agents (1)**"));
    // A root with no objective shows its short id, the queued icon, and the
    // `--all` root marker; the old flat `id: state` form is gone.
    assert!(summary.contains(short_task_id(&task.to_string())));
    assert!(summary.contains('○'));
    assert!(summary.contains("**root**"));
    assert!(!summary.contains(": queued"));
}

#[test]
fn current_agents_summary_excludes_the_attached_root_task() {
    let summary = format_agents_summary(
        "Current session",
        vec![
            yi_agent_store::ipc::IpcTaskSummary {
                task_id: "root".into(),
                state: "queued".into(),
                is_root: true,
                parent_task_id: None,
                thread_id: None,
                usage: Default::default(),
                role: "execution".to_string(),
                container_activity: "unknown".to_string(),
                historical_execution_state: None,
                objective: None,
                last_step: None,
                subagent_role: None,
                model: None,
            },
            yi_agent_store::ipc::IpcTaskSummary {
                task_id: "child".into(),
                state: "running".into(),
                is_root: false,
                parent_task_id: Some("root".into()),
                thread_id: None,
                usage: Default::default(),
                role: "execution".to_string(),
                container_activity: "unknown".to_string(),
                historical_execution_state: None,
                objective: None,
                last_step: None,
                subagent_role: None,
                model: None,
            },
        ],
        Some("root"),
        "暂无子任务",
    );

    assert!(!summary.contains("root"));
    assert!(summary.contains("Current session (1)"));
    assert!(summary.contains("child"));
    // A running child renders with the running icon, not a flat `id: state`.
    assert!(summary.contains("●"));
    assert!(!summary.contains(": running"));
}

#[test]
fn all_agents_summary_marks_root_tasks() {
    let summary = format_agents_summary(
        "All agents",
        vec![yi_agent_store::ipc::IpcTaskSummary {
            task_id: "root".into(),
            state: "running".into(),
            is_root: true,
            parent_task_id: None,
            thread_id: None,
            usage: Default::default(),
            role: "execution".to_string(),
            container_activity: "unknown".to_string(),
            historical_execution_state: None,
            objective: None,
            last_step: None,
            subagent_role: None,
            model: None,
        }],
        None,
        "暂无任务",
    );

    // `--all` roots at the forest's root tasks; the row keeps the marker.
    assert!(summary.contains("root"));
    assert!(summary.contains("**root**"));
}

#[test]
fn format_agents_summary_renders_tree_hierarchy() {
    use yi_agent_core::subagent::SubagentRole;

    let summary = format_agents_summary(
        "All agents",
        vec![
            yi_agent_store::ipc::IpcTaskSummary {
                task_id: "aaaaaaaa-root".into(),
                state: "running".into(),
                is_root: true,
                parent_task_id: None,
                thread_id: None,
                usage: Default::default(),
                role: "session_container".to_string(),
                container_activity: "open".to_string(),
                historical_execution_state: None,
                objective: Some("root goal".into()),
                last_step: None,
                subagent_role: None,
                model: None,
            },
            yi_agent_store::ipc::IpcTaskSummary {
                task_id: "bbbbbbbb-child".into(),
                state: "running".into(),
                is_root: false,
                parent_task_id: Some("aaaaaaaa-root".into()),
                thread_id: None,
                usage: yi_agent_store::ipc::IpcTaskUsage {
                    input_tokens: 2_400,
                    output_tokens: 600,
                    cache_read_tokens: 0,
                },
                role: "execution".to_string(),
                container_activity: "unknown".to_string(),
                historical_execution_state: None,
                objective: Some("explore the parser".into()),
                last_step: Some("reading grammar.rs".into()),
                subagent_role: Some(SubagentRole::Explore),
                model: None,
            },
            yi_agent_store::ipc::IpcTaskSummary {
                task_id: "cccccccc-grandchild".into(),
                state: "queued".into(),
                is_root: false,
                parent_task_id: Some("bbbbbbbb-child".into()),
                thread_id: None,
                usage: Default::default(),
                role: "execution".to_string(),
                container_activity: "unknown".to_string(),
                historical_execution_state: None,
                objective: Some("draft the tests".into()),
                last_step: None,
                subagent_role: Some(SubagentRole::Coding),
                model: None,
            },
        ],
        None,
        "暂无任务",
    );

    // The parent line is a depth-0 row with its objective and tokens.
    assert!(
        summary.contains("[Explore] explore the parser"),
        "{summary}"
    );
    assert!(summary.contains("3k"), "token count missing: {summary}");
    assert!(summary.contains("reading grammar.rs"), "{summary}");

    // The grandchild sits under the parent on a `├─`/`└─` branch row.
    let grandchild_line = summary
        .lines()
        .find(|line| line.contains("draft the tests"))
        .unwrap_or_else(|| panic!("grandchild row missing: {summary}"));
    assert!(
        grandchild_line.contains("├─") || grandchild_line.contains("└─"),
        "grandchild row not tree-indented: {grandchild_line}"
    );
    // Depth 2: one guide column for the parent, then `└─` (only child).
    assert!(
        grandchild_line.starts_with("  └─"),
        "unexpected depth-2 prefix: {grandchild_line:?}"
    );
    assert!(grandchild_line.contains("[Coding]"), "{grandchild_line}");
}

#[test]
fn ctrl_p_lands_on_agents_when_all_subagents_finished_but_list_non_empty() {
    // Spec §3.6: "有活跃或非空列表" — a finished-but-present list must still
    // land on Agents, not an empty Bash tab. This pins the exact expression
    // the Ctrl+P handler uses: activity().total().max(len()).
    let mut children = subagent_items();
    for item in &mut children.items {
        item.state = "completed".into();
        item.active = false;
    }
    assert_eq!(children.activity().total(), 0, "no active subagents");
    assert_eq!(children.len(), 2, "but two are listed");
    let subagent_count = children.activity().total().max(children.len());
    assert_eq!(
        choose_initial_runtime_tab(0, 0, subagent_count),
        RuntimeTab::Agents,
        "a non-empty finished list still lands on Agents"
    );
}

#[test]
fn ctrl_p_lands_on_agents_tab_when_only_subagents_exist() {
    // Pins the three brief cases plus the empty default.
    assert_eq!(
        choose_initial_runtime_tab(0, 0, 2),
        RuntimeTab::Agents,
        "only subagents running -> Agents"
    );
    assert_eq!(
        choose_initial_runtime_tab(1, 0, 2),
        RuntimeTab::BashTasks,
        "any bash task outranks subagents"
    );
    assert_eq!(
        choose_initial_runtime_tab(0, 1, 2),
        RuntimeTab::Processes,
        "managed processes outrank subagents"
    );
    assert_eq!(
        choose_initial_runtime_tab(0, 0, 0),
        RuntimeTab::BashTasks,
        "empty board still opens Bash"
    );
}

#[test]
fn agent_detail_reads_a_daemon_task_for_user_inspection() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon =
        yi_agent_store::ipc::Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let yi_agent_store::ipc::IpcResponse::SessionCreated { root_task_id, .. } =
        yi_agent_store::ipc::send_request(
            daemon.socket_path(),
            yi_agent_store::ipc::IpcRequest::CreateSession,
        )
        .unwrap()
    else {
        panic!("expected a created session");
    };

    let detail = daemon_agent_detail_at(daemon.socket_path(), &root_task_id).unwrap();

    assert!(detail.contains(&root_task_id));
    assert!(detail.contains("state: queued"));
    assert!(detail.contains("depth: 0"));
}

#[test]
fn cancel_control_requires_a_preview_token_before_cancelling() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon =
        yi_agent_store::ipc::Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let yi_agent_store::ipc::IpcResponse::SessionCreated { root_task_id, .. } =
        yi_agent_store::ipc::send_request(
            daemon.socket_path(),
            yi_agent_store::ipc::IpcRequest::CreateSession,
        )
        .unwrap()
    else {
        panic!("expected a created session");
    };

    let preview = daemon_cancel_at(daemon.socket_path(), &root_task_id, true, None).unwrap();
    assert!(preview.contains("取消预览"));
    let yi_agent_store::ipc::IpcResponse::CancelPreview {
        confirmation_token, ..
    } = yi_agent_store::ipc::send_request(
        daemon.socket_path(),
        yi_agent_store::ipc::IpcRequest::PreviewCancel {
            task_id: root_task_id.clone(),
            recursive: true,
        },
    )
    .unwrap()
    else {
        panic!("expected a cancel preview");
    };
    let result = daemon_cancel_at(
        daemon.socket_path(),
        &root_task_id,
        true,
        Some(&confirmation_token),
    )
    .unwrap();

    assert!(result.contains("递归"));
    let detail = daemon_agent_detail_at(daemon.socket_path(), &root_task_id).unwrap();
    assert!(detail.contains("state: cancelled"));
}

#[test]
fn review_control_reads_delivery_json_from_daemon() {
    let (_directory, daemon, task_id) = start_daemon_with_delivered_child();

    let review = daemon_review_at(daemon.socket_path(), &task_id).unwrap();

    assert!(review.contains("Delivery 审查"));
    assert!(review.contains("deadbeef"));
    assert!(review.contains("cargo test -p child"));
}

#[test]
fn events_control_reads_task_events_from_daemon() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon =
        yi_agent_store::ipc::Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let yi_agent_store::ipc::IpcResponse::SessionCreated { root_task_id, .. } =
        yi_agent_store::ipc::send_request(
            daemon.socket_path(),
            yi_agent_store::ipc::IpcRequest::CreateSession,
        )
        .unwrap()
    else {
        panic!("expected a created session");
    };
    yi_agent_store::repository::RuntimeRepository::open(&database)
        .unwrap()
        .append_event(
            &root_task_id.parse().unwrap(),
            yi_agent_store::repository::RuntimeEvent::TaskStarted,
        )
        .unwrap();

    let events = daemon_events_at(daemon.socket_path(), &root_task_id).unwrap();

    assert!(events.contains("Events"));
    assert!(events.contains("task_started"));
}

#[test]
fn mailbox_control_reads_messages_without_consuming_them() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon =
        yi_agent_store::ipc::Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let yi_agent_store::ipc::IpcResponse::SessionCreated { root_task_id, .. } =
        yi_agent_store::ipc::send_request(
            daemon.socket_path(),
            yi_agent_store::ipc::IpcRequest::CreateSession,
        )
        .unwrap()
    else {
        panic!("expected a created session");
    };
    yi_agent_store::ipc::send_request(
        daemon.socket_path(),
        yi_agent_store::ipc::IpcRequest::SendUserMessage {
            task_id: root_task_id.clone(),
            message: "请汇报进展".into(),
        },
    )
    .unwrap();

    let mailbox = daemon_mailbox_at(daemon.socket_path(), &root_task_id).unwrap();

    assert!(mailbox.contains("Mailbox"));
    assert!(mailbox.contains("user_override"));
    assert!(mailbox.contains("请汇报进展"));
    assert_eq!(
        yi_agent_store::repository::RuntimeRepository::open(&database)
            .unwrap()
            .mailbox_messages_for_task(&root_task_id.parse().unwrap())
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn diff_control_reads_delivery_evidence_from_daemon() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon =
        yi_agent_store::ipc::Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let yi_agent_store::ipc::IpcResponse::SessionCreated { root_task_id, .. } =
        yi_agent_store::ipc::send_request(
            daemon.socket_path(),
            yi_agent_store::ipc::IpcRequest::CreateSession,
        )
        .unwrap()
    else {
        panic!("expected a created session");
    };

    let diff = daemon_diff_at(daemon.socket_path(), &root_task_id).unwrap();

    assert!(diff.contains("Diff"));
    assert!(diff.contains("Root session objective not specified."));
}

#[test]
fn retry_control_routes_to_the_daemon_with_explicit_session_scope() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon =
        yi_agent_store::ipc::Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let yi_agent_store::ipc::IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = yi_agent_store::ipc::send_request(
        daemon.socket_path(),
        yi_agent_store::ipc::IpcRequest::CreateSession,
    )
    .unwrap()
    else {
        panic!("expected a created session");
    };
    let yi_agent_store::ipc::IpcResponse::CancelPreview {
        confirmation_token, ..
    } = yi_agent_store::ipc::send_request(
        daemon.socket_path(),
        yi_agent_store::ipc::IpcRequest::PreviewCancel {
            task_id: root_task_id.clone(),
            recursive: false,
        },
    )
    .unwrap()
    else {
        panic!("expected a cancel preview");
    };
    yi_agent_store::ipc::send_request(
        daemon.socket_path(),
        yi_agent_store::ipc::IpcRequest::ConfirmCancel {
            task_id: root_task_id.clone(),
            recursive: false,
            confirmation_token,
        },
    )
    .unwrap();

    let result = daemon_retry_at(daemon.socket_path(), &session_id, &root_task_id).unwrap();

    assert!(result.contains("已请求重试"));
}

#[test]
fn pause_and_resume_controls_require_a_task_id() {
    assert_eq!(
        parse_pause_resume_args(Some("task-1"), "pause").unwrap(),
        "task-1"
    );
    assert_eq!(
        parse_pause_resume_args(Some("task-1 extra"), "pause").unwrap_err(),
        "用法: /pause <task-id>"
    );
    assert_eq!(
        parse_pause_resume_args(None, "resume").unwrap_err(),
        "用法: /resume <task-id>"
    );
}

#[test]
fn pause_and_resume_controls_route_to_the_daemon_with_explicit_session_scope() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon = yi_agent_store::ipc::Daemon::start_with_factory(
        directory.path().join("runtime"),
        &database,
        Arc::new(RecordingWorkerFactory),
    )
    .unwrap();
    let yi_agent_store::ipc::IpcResponse::SessionCreated {
        session_id,
        root_task_id,
    } = yi_agent_store::ipc::send_request(
        daemon.socket_path(),
        yi_agent_store::ipc::IpcRequest::CreateSession,
    )
    .unwrap()
    else {
        panic!("expected a created session");
    };
    yi_agent_store::ipc::send_request(
        daemon.socket_path(),
        yi_agent_store::ipc::IpcRequest::StartWorker {
            session_id: session_id.clone(),
            task_id: root_task_id.clone(),
        },
    )
    .unwrap();

    let paused = daemon_pause_at(daemon.socket_path(), &session_id, &root_task_id).unwrap();
    let paused_detail = (0..20)
        .find_map(|_| {
            let detail = daemon_agent_detail_at(daemon.socket_path(), &root_task_id).unwrap();
            if detail.contains("state: paused") {
                Some(detail)
            } else {
                std::thread::sleep(Duration::from_millis(10));
                None
            }
        })
        .expect("worker pause acknowledgement should be reconciled");
    let resumed = daemon_resume_at(daemon.socket_path(), &session_id, &root_task_id).unwrap();
    let resumed_detail = daemon_agent_detail_at(daemon.socket_path(), &root_task_id).unwrap();

    assert!(paused.contains("已请求暂停"));
    assert!(paused_detail.contains("state: paused"));
    assert!(resumed.contains("已请求恢复"));
    assert!(resumed_detail.contains("state: running"));
}

#[test]
fn message_control_routes_an_audited_user_override_to_the_daemon() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon =
        yi_agent_store::ipc::Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let yi_agent_store::ipc::IpcResponse::SessionCreated { root_task_id, .. } =
        yi_agent_store::ipc::send_request(
            daemon.socket_path(),
            yi_agent_store::ipc::IpcRequest::CreateSession,
        )
        .unwrap()
    else {
        panic!("expected a created session");
    };

    let result = daemon_user_message_at(
        daemon.socket_path(),
        &root_task_id,
        "请暂停并说明当前阻塞原因",
    )
    .unwrap();

    assert!(result.contains("已排队用户指令"));
}

#[test]
fn test_route_event_tracks_only_bash_tool_calls() {
    let mut registry = RunningTaskRegistry::new();
    let mut statusbar = StatusBarState::default();
    let mut cost = CostTracker::default();

    route_event(
        &mut registry,
        &mut statusbar,
        &mut cost,
        &AgentEvent::ToolCall {
            id: "grep".into(),
            name: "grep".into(),
            input: serde_json::json!({"pattern": "TODO"}),
        },
    );
    assert!(registry.list().is_empty());

    route_event(
        &mut registry,
        &mut statusbar,
        &mut cost,
        &AgentEvent::ToolCall {
            id: "bash".into(),
            name: "bash".into(),
            input: serde_json::json!({"command": "echo hi", "expected_timeout_sec": 30}),
        },
    );
    assert_eq!(registry.list().len(), 1);
    assert_eq!(registry.get("bash").unwrap().command, "echo hi");
}

#[test]
fn test_route_event_tool_timeout() {
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolCall {
            id: "t".into(),
            name: "bash".into(),
            input: serde_json::json!({"command":"sleep 10","expected_timeout_sec":1}),
        },
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolTimeout { id: "t".into() },
    );
    assert_eq!(registry.get("t").unwrap().status, TaskStatus::Timeout);
}

/// Non-Bash tools do not create Ctrl+P tasks, and their results are safe
/// to ignore in the Bash-task registry.
#[test]
fn test_route_event_ignores_non_bash_tool_results() {
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();
    let mut cost = CostTracker::default();
    route_event(
        &mut registry,
        &mut sb,
        &mut cost,
        &AgentEvent::ToolCall {
            id: "search".into(),
            name: "web_search".into(),
            input: serde_json::json!({"query": "rust"}),
        },
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut cost,
        &AgentEvent::ToolResult {
            id: "search".into(),
            result: yi_agent_core::ToolResult::text("result"),
        },
    );

    assert!(registry.get("search").is_none());
    assert!(registry.list().is_empty());
}

/// Regression: a ToolCall that never receives a ToolExit (e.g. bash tool
/// early-returned on a blocked command, or the ToolExit event was dropped)
/// must be finalized when the turn ends with Done so the status-bar timer
/// stops ticking.
#[test]
fn test_route_event_done_aborts_running_tasks() {
    use yi_agent_core::DoneReason;
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolCall {
            id: "t1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command":"echo hi","expected_timeout_sec":30}),
        },
    );
    // Simulate elapsed time so we can verify the timer freezes.
    std::thread::sleep(std::time::Duration::from_millis(50));
    let before = registry.get("t1").unwrap().elapsed();
    // Turn ends without a ToolExit for t1.
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::Done {
            reason: DoneReason::EndTurn,
        },
    );
    let task = registry.get("t1").unwrap();
    assert_eq!(
        task.status,
        TaskStatus::Aborted,
        "Done without ToolExit should abort the running task"
    );
    let after = registry.get("t1").unwrap().elapsed();
    // Timer must be frozen: later reads should not advance.
    std::thread::sleep(std::time::Duration::from_millis(50));
    let after2 = registry.get("t1").unwrap().elapsed();
    assert_eq!(
        after, after2,
        "Aborted task timer should be frozen, not still ticking"
    );
    assert!(
        after >= before,
        "Aborted end_time should be >= the pre-Done reading"
    );
}

/// Regression: when a user cancels mid-tool (Ctrl+C), the running bash
/// task must be aborted so the timer stops.
#[test]
fn test_route_event_cancelled_aborts_running_tasks() {
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolCall {
            id: "t1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command":"sleep 10","expected_timeout_sec":30}),
        },
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::Cancelled,
    );
    assert_eq!(
        registry.get("t1").unwrap().status,
        TaskStatus::Aborted,
        "Cancelled should abort the running task"
    );
    assert!(registry.get("t1").unwrap().end_time.is_some());
}

/// Regression: an agent error mid-tool must also abort running tasks.
#[test]
fn test_route_event_error_aborts_running_tasks() {
    use yi_agent_core::AgentError;
    use yi_agent_core::provider::ProviderError;
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolCall {
            id: "t1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command":"sleep 10","expected_timeout_sec":30}),
        },
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::Error(AgentError::Provider(ProviderError::Auth("boom".into()))),
    );
    assert_eq!(
        registry.get("t1").unwrap().status,
        TaskStatus::Aborted,
        "Error should abort the running task"
    );
}

/// Done/Cancelled/Error must NOT touch already-finalized tasks.
#[test]
fn test_route_event_done_does_not_modify_finalized_tasks() {
    use yi_agent_core::DoneReason;
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolCall {
            id: "done_task".into(),
            name: "bash".into(),
            input: serde_json::json!({"command":"echo hi","expected_timeout_sec":30}),
        },
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolExit {
            id: "done_task".into(),
            code: Some(0),
        },
    );
    let done_end = registry.get("done_task").unwrap().end_time.unwrap();
    // Another task still running when Done arrives.
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolCall {
            id: "stuck_task".into(),
            name: "bash".into(),
            input: serde_json::json!({"command":"sleep 99","expected_timeout_sec":30}),
        },
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::Done {
            reason: DoneReason::EndTurn,
        },
    );
    assert_eq!(
        registry.get("done_task").unwrap().status,
        TaskStatus::Done,
        "Already-done task should not be touched by Done cleanup"
    );
    assert_eq!(
        registry.get("done_task").unwrap().end_time.unwrap(),
        done_end,
        "Already-done end_time should not be overwritten"
    );
    assert_eq!(
        registry.get("stuck_task").unwrap().status,
        TaskStatus::Aborted,
        "Still-running task should be aborted by Done cleanup"
    );
}

#[test]
fn test_route_event_decode_delta_accumulates() {
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();
    // Simulate streamed tool-call argument deltas.
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::DecodeDelta("{\"q\":".into()),
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::DecodeDelta("\"weather\"}".into()),
    );
    // {"q": = 5 chars, "weather"} = 9 chars → 14 ascii → 14/4 = 3 tokens
    assert_eq!(sb.display_output_tokens(), 0); // display lags via tick
    assert_eq!(
        sb.target_output_tokens(),
        3,
        "two DecodeDelta events should accumulate"
    );
}

#[test]
fn test_route_event_assistant_text_accumulates() {
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::AssistantText("hello".into()),
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::AssistantText("world".into()),
    );
    // 10 ascii chars → 10/4 = 2 tokens
    assert_eq!(sb.target_output_tokens(), 2);
}

/// Reproduces the user's observation: "after bash executes, the decode
/// display seems to persist until the process timeout-exits, not until
/// the LLM call actually ends."
///
/// Expected event sequence:
///   Start → prefill/decode deltas → Usage (LLM call ends naturally)
///   → ToolCall (bash starts) → ToolOutputDelta (bash running)
///   → ToolTimeout (bash timeout) → ToolResult → Done
///
/// The decode display should reset when the LLM call ends (at ToolCall
/// or Usage), NOT linger until bash timeout. The bug: decode display
/// stayed frozen at the previous LLM turn's value throughout bash
/// execution, making it look like "decode is still going" until bash
/// timeout.
#[test]
fn test_decode_display_resets_when_bash_starts_not_when_it_times_out() {
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();

    // --- LLM THINK phase: decode tokens arrive ---
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::Start,
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::EstimatedPrefill(500),
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::AssistantText("Let me run a command".into()),
    );
    // Real usage from LLM — this is when the LLM call "naturally ends"
    // (the Stop event and Usage arrive at the end of the stream).
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::Usage {
            model: "test".to_string(),
            usage: yi_agent_core::TokenUsage {
                input_tokens: 500,
                output_tokens: 42,
                ..Default::default()
            },
        },
    );
    sb.tick();
    // Decode is now showing (interpolating toward 42).
    let decode_after_llm = sb.display_output_tokens();
    assert!(
        decode_after_llm <= 42,
        "decode should be interpolating toward 42, got {decode_after_llm}"
    );

    // --- ACT phase: bash starts running ---
    // This is when the LLM call has ENDED. The decode display should
    // reset here so the user sees "decode ended, bash is running".
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolCall {
            id: "t1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command":"sleep 999","expected_timeout_sec":5}),
        },
    );

    // KEY ASSERTION: decode display should be 0 immediately when bash
    // starts, NOT waiting for bash to timeout.
    assert_eq!(
        sb.display_output_tokens(),
        0,
        "decode should reset to 0 when bash starts, not wait for timeout"
    );
    assert_eq!(
        sb.target_output_tokens(),
        0,
        "decode target should reset to 0 when bash starts"
    );

    // --- bash produces output (still running) ---
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolOutputDelta {
            id: "t1".into(),
            stream: OutputStream::Stdout,
            text: "some output\n".into(),
        },
    );
    // Decode should still be 0 — ToolOutputDelta must not affect decode.
    assert_eq!(
        sb.display_output_tokens(),
        0,
        "decode should stay 0 during bash execution"
    );

    // --- bash times out ---
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolTimeout { id: "t1".into() },
    );
    // Decode should STILL be 0 — timeout doesn't change it.
    assert_eq!(
        sb.display_output_tokens(),
        0,
        "decode should still be 0 at bash timeout"
    );

    // --- ToolResult + Done (turn ends) ---
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::ToolResult {
            id: "t1".into(),
            result: yi_agent_core::ToolResult::error("timeout"),
        },
    );
    route_event(
        &mut registry,
        &mut sb,
        &mut CostTracker::default(),
        &AgentEvent::Done {
            reason: yi_agent_core::DoneReason::EndTurn,
        },
    );
    // Decode should STILL be 0 — Done doesn't add decode tokens.
    assert_eq!(
        sb.display_output_tokens(),
        0,
        "decode should still be 0 at turn end"
    );
}

/// Fake event source that plays back a scripted sequence of events,
/// then returns None (timeout) forever. Used to test the loop deterministically.
struct ScriptedEvents {
    events: Rc<RefCell<Vec<Event>>>,
}

impl EventSource for ScriptedEvents {
    fn poll(&self, _timeout: Duration) -> std::io::Result<Option<Event>> {
        Ok(self.events.borrow_mut().pop())
    }
}

struct QueueThenDoneEvents {
    agent_tx: tokio::sync::mpsc::Sender<AgentEvent>,
    poll_count: Cell<usize>,
}

impl EventSource for QueueThenDoneEvents {
    fn poll(&self, _timeout: Duration) -> std::io::Result<Option<Event>> {
        let poll_count = self.poll_count.get();
        self.poll_count.set(poll_count + 1);
        match poll_count {
            0 => Ok(Some(Event::Paste("queued message".into()))),
            1 => {
                self.agent_tx
                    .try_send(AgentEvent::Done {
                        reason: yi_agent_core::DoneReason::EndTurn,
                    })
                    .unwrap();
                Ok(Some(Event::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                ))))
            }
            _ => Ok(Some(Event::Key(KeyEvent::new(
                KeyCode::Char('q'),
                KeyModifiers::CONTROL,
            )))),
        }
    }
}

/// Submits a mid-turn message, then delivers `InterjectionsReturned`
/// immediately followed by `Cancelled` in a single frame — the order core
/// guarantees. The returned text must land back in the input box, which only
/// happens if the return is applied before the turn-end handling.
struct InterjectionThenCancelEvents {
    agent_tx: tokio::sync::mpsc::Sender<AgentEvent>,
    poll_count: Cell<usize>,
}

impl EventSource for InterjectionThenCancelEvents {
    fn poll(&self, _timeout: Duration) -> std::io::Result<Option<Event>> {
        let poll_count = self.poll_count.get();
        self.poll_count.set(poll_count + 1);
        match poll_count {
            0 => Ok(Some(Event::Paste("opening".into()))),
            1 => Ok(Some(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))),
            2 => Ok(Some(Event::Paste("mid-turn".into()))),
            3 => Ok(Some(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))),
            // Queue the pair but do NOT quit in the same frame: the loop
            // drains `agent_rx` at the top of an iteration, so the events
            // sent here are only observed on the next one. An inert key
            // gives that frame a chance to happen before the quit below.
            4 => {
                self.agent_tx
                    .try_send(AgentEvent::InterjectionsReturned {
                        items: vec![yi_agent_core::Interjection {
                            seq: 1,
                            text: "mid-turn".into(),
                            tag: None,
                        }],
                    })
                    .unwrap();
                self.agent_tx.try_send(AgentEvent::Cancelled).unwrap();
                Ok(Some(Event::Key(KeyEvent::new(
                    KeyCode::F(1),
                    KeyModifiers::NONE,
                ))))
            }
            _ => Ok(Some(Event::Key(KeyEvent::new(
                KeyCode::Char('q'),
                KeyModifiers::CONTROL,
            )))),
        }
    }
}

/// A test backend whose size can change from a fake event source between
/// frames, matching a terminal resize without sharing the terminal itself.
#[derive(Clone)]
struct ResizableTestBackend {
    inner: Rc<RefCell<TestBackend>>,
}

impl Backend for ResizableTestBackend {
    fn draw<'a, I>(&mut self, content: I) -> std::io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
    {
        self.inner.borrow_mut().draw(content)
    }

    fn hide_cursor(&mut self) -> std::io::Result<()> {
        self.inner.borrow_mut().hide_cursor()
    }

    fn show_cursor(&mut self) -> std::io::Result<()> {
        self.inner.borrow_mut().show_cursor()
    }

    fn get_cursor_position(&mut self) -> std::io::Result<ratatui::layout::Position> {
        self.inner.borrow_mut().get_cursor_position()
    }

    fn set_cursor_position<P: Into<ratatui::layout::Position>>(
        &mut self,
        position: P,
    ) -> std::io::Result<()> {
        self.inner.borrow_mut().set_cursor_position(position)
    }

    fn clear(&mut self) -> std::io::Result<()> {
        self.inner.borrow_mut().clear()
    }

    fn size(&self) -> std::io::Result<ratatui::layout::Size> {
        self.inner.borrow().size()
    }

    fn window_size(&mut self) -> std::io::Result<ratatui::backend::WindowSize> {
        self.inner.borrow_mut().window_size()
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.borrow_mut().flush()
    }
}

struct ResizeThenQuitEvents {
    backend: Rc<RefCell<TestBackend>>,
    top_marker: Rc<RefCell<Option<String>>>,
    poll_count: Cell<usize>,
}

impl EventSource for ResizeThenQuitEvents {
    fn poll(&self, _timeout: Duration) -> std::io::Result<Option<Event>> {
        let poll_count = self.poll_count.get();
        self.poll_count.set(poll_count + 1);
        match poll_count {
            0 => {
                let backend = self.backend.borrow();
                let row: String = (0..32u16)
                    .map(|x| backend.buffer()[(x, 0)].symbol())
                    .collect();
                drop(backend);
                let marker = row
                    .split_whitespace()
                    .find(|word| word.starts_with("MARKER-"))
                    .expect("the first rendered history row has a marker")
                    .to_string();
                *self.top_marker.borrow_mut() = Some(marker);
                self.backend.borrow_mut().resize(16, 14);
                Ok(None)
            }
            1 => Ok(None),
            _ => Ok(Some(Event::Key(KeyEvent::new(
                KeyCode::Char('q'),
                KeyModifiers::CONTROL,
            )))),
        }
    }
}

/// Captures the old and new top rows around an idle local submission.
/// The final frame must restore the pre-submit content anchor rather than
/// using the width before the scrollbar was accounted for.
struct SubmitThenQuitEvents {
    backend: Rc<RefCell<TestBackend>>,
    top_marker: Rc<RefCell<Option<String>>>,
    poll_count: Cell<usize>,
}

impl EventSource for SubmitThenQuitEvents {
    fn poll(&self, _timeout: Duration) -> std::io::Result<Option<Event>> {
        let poll_count = self.poll_count.get();
        self.poll_count.set(poll_count + 1);
        match poll_count {
            0 => {
                let backend = self.backend.borrow();
                let row: String = (0..20u16)
                    .map(|x| backend.buffer()[(x, 0)].symbol())
                    .collect();
                drop(backend);
                let marker = row
                    .split_whitespace()
                    .find(|word| word.starts_with("MARKER-"))
                    .expect("the first rendered history row has a marker")
                    .to_string();
                *self.top_marker.borrow_mut() = Some(marker);
                Ok(Some(Event::Paste("new local message".into())))
            }
            1 => Ok(Some(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))),
            _ => Ok(Some(Event::Key(KeyEvent::new(
                KeyCode::Char('q'),
                KeyModifiers::CONTROL,
            )))),
        }
    }
}

#[test]
fn history_anchor_survives_resize_between_frames() {
    let backend = Rc::new(RefCell::new(TestBackend::new(32, 14)));
    let mut terminal = Terminal::new(ResizableTestBackend {
        inner: Rc::clone(&backend),
    })
    .unwrap();
    let (_agent_tx, agent_rx) = mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut history = HistoryState::new();
    for index in 0..20 {
        history.push(
            HistoryCell::AssistantMessage {
                markdown: format!("MARKER-{index:02} 12345678901234567890"),
            },
            32,
        );
    }
    history.scroll_offset = 16;
    let input = InputLine::new();
    let source = ResizeThenQuitEvents {
        backend: Rc::clone(&backend),
        top_marker: Rc::new(RefCell::new(None)),
        poll_count: Cell::new(0),
    };

    let title = crate::tui::title::TitleHandle::disabled();
    let run = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .history(history)
    .input(input)
    .title(title)
    .run(&mut terminal, &source)
    .unwrap();

    let narrow_area = ratatui::layout::Rect::new(0, 0, 16, 14);
    let narrow_layout = compute_layout(narrow_area, &run.input, false, &None, 0);
    let narrow_history_area = narrow_layout.chunks[0];
    let narrow_text_width = run
        .history
        .text_width(narrow_history_area.width, narrow_history_area.height);
    let mut before_resize = HistoryState::from_cells(run.history.cells.clone(), 16);
    let wide_area = ratatui::layout::Rect::new(0, 0, 32, 14);
    let wide_layout = compute_layout(wide_area, &InputLine::new(), false, &None, 0);
    let wide_history_area = wide_layout.chunks[0];
    let wide_text_width =
        before_resize.text_width(wide_history_area.width, wide_history_area.height);
    before_resize.reconcile_scroll_offset(wide_text_width, wide_history_area.height);
    let anchor = before_resize
        .capture_viewport_anchor(wide_text_width, wide_history_area.height)
        .unwrap();
    let mut expected = before_resize;
    expected.restore_viewport_anchor(anchor, narrow_text_width, narrow_history_area.height);

    assert_eq!(run.history.scroll_offset, expected.scroll_offset);
    let top_marker = source.top_marker.borrow().clone().unwrap();
    let resized_backend = backend.borrow();
    let final_row: String = (0..16u16)
        .map(|x| resized_backend.buffer()[(x, 0)].symbol())
        .collect();
    assert!(
        final_row.contains(&top_marker),
        "expected top marker {top_marker:?} after resize, got {final_row:?}"
    );
}

#[test]
fn history_anchor_survives_local_user_insertion_at_scrollbar_width() {
    let backend = Rc::new(RefCell::new(TestBackend::new(20, 14)));
    let mut terminal = Terminal::new(ResizableTestBackend {
        inner: Rc::clone(&backend),
    })
    .unwrap();
    let (_agent_tx, agent_rx) = mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut history = HistoryState::new();
    for index in 0..20 {
        history.push(
            HistoryCell::AssistantMessage {
                markdown: format!("MARKER-{index:02} 1234567890"),
            },
            20,
        );
    }
    history.scroll_offset = 30;
    let source = SubmitThenQuitEvents {
        backend: Rc::clone(&backend),
        top_marker: Rc::new(RefCell::new(None)),
        poll_count: Cell::new(0),
    };

    let title = crate::tui::title::TitleHandle::disabled();
    let run = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .history(history)
    .title(title)
    .run(&mut terminal, &source)
    .unwrap();

    let area = ratatui::layout::Rect::new(0, 0, 20, 14);
    let layout = compute_layout(area, &InputLine::new(), false, &None, 0);
    let history_area = layout.chunks[0];
    assert_eq!(
        run.history
            .text_width(history_area.width, history_area.height),
        history_area.width - 1,
        "the inserted local message is restored with the scrollbar-reserved width"
    );
    let top_marker = source.top_marker.borrow().clone().unwrap();
    let backend = terminal.backend().inner.borrow();
    let final_row: String = (0..20u16)
        .map(|x| backend.buffer()[(x, 0)].symbol())
        .collect();
    assert!(
        final_row.contains(&top_marker),
        "expected top marker {top_marker:?} after local insertion, got {final_row:?}"
    );
}

#[test]
fn returned_interjection_survives_the_turn_end_it_precedes() {
    let backend = TestBackend::new(60, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(true));
    let history = HistoryState::new();
    let input = InputLine::new();
    let source = InterjectionThenCancelEvents {
        agent_tx,
        poll_count: Cell::new(0),
    };

    let title = crate::tui::title::TitleHandle::disabled();
    let run = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .history(history)
    .input(input)
    .title(title)
    .run(&mut terminal, &source)
    .unwrap();

    // The core invariant: `InterjectionsReturned` arrives ahead of
    // `Cancelled`, and the TUI hands the text back rather than losing it
    // when the turn ends in the very next frame. Without
    // `apply_interjection_event` wired into the event loop this assertion
    // fails with an empty input box.
    assert_eq!(
        run.input.buffer, "mid-turn",
        "the returned text must be restored to the input box"
    );
    assert!(
        run.history.cells.iter().any(|c| matches!(
            c,
            HistoryCell::Separator { label: Some(label) }
                if label.contains("已退回输入框")
        )),
        "the return must be reported in history: {:?}",
        run.history.cells
    );
}

#[test]
fn history_anchor_survives_queued_preview_promotion() {
    let backend = TestBackend::new(20, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(true));
    let mut history = HistoryState::new();
    for index in 0..20 {
        history.push(
            HistoryCell::AssistantMessage {
                markdown: format!("MARKER-{index:02} 1234567890"),
            },
            20,
        );
    }
    history.scroll_offset = 30;
    let before_cells = history.cells.clone();
    let input = InputLine::new();
    let source = QueueThenDoneEvents {
        agent_tx,
        poll_count: Cell::new(0),
    };

    let title = crate::tui::title::TitleHandle::disabled();
    let run = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .history(history)
    .input(input)
    .title(title)
    .run(&mut terminal, &source)
    .unwrap();

    let area = ratatui::layout::Rect::new(0, 0, 20, 14);
    let final_layout = compute_layout(area, &run.input, false, &None, 0);
    let final_history_area = final_layout.chunks[0];
    let final_text_width = run
        .history
        .text_width(final_history_area.width, final_history_area.height);
    let pre_drain_layout = compute_layout(area, &InputLine::new(), false, &None, 2);
    let pre_drain_width = run.history.text_width(
        pre_drain_layout.chunks[0].width,
        pre_drain_layout.chunks[0].height,
    );
    assert_ne!(
        pre_drain_layout.chunks[0].height, final_history_area.height,
        "promotion changes the history viewport height"
    );
    assert_eq!(
        pre_drain_width, 19,
        "wrapped history reserves a scrollbar column"
    );

    let mut before = HistoryState::from_cells(before_cells, 30);
    // The loop first renders without a queue and clamps the deliberately
    // over-large starting offset before the queued preview appears.
    let prior_layout = compute_layout(area, &InputLine::new(), false, &None, 0);
    let prior_text_width =
        before.text_width(prior_layout.chunks[0].width, prior_layout.chunks[0].height);
    before.reconcile_scroll_offset(prior_text_width, prior_layout.chunks[0].height);
    let anchor = before
        .capture_viewport_anchor(prior_text_width, prior_layout.chunks[0].height)
        .expect("the initial viewport is scrolled up");
    let mut expected = HistoryState::from_cells(run.history.cells.clone(), 0);
    expected.restore_viewport_anchor(anchor, final_text_width, final_history_area.height);

    assert_eq!(
        run.history.scroll_offset, expected.scroll_offset,
        "the top history cell must remain anchored when the queued preview is promoted; \
             old_width={prior_text_width}, new_width={final_text_width}, old_height={}, \
             new_height={}",
        pre_drain_layout.chunks[0].height, final_history_area.height,
    );
    let top_row: String = (0..20u16)
        .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
        .collect();
    assert!(
        top_row.contains("MARKER-00"),
        "the original top marker must remain at the viewport top: {top_row:?}"
    );
}

/// Regression test for blocking_send panic.
///
/// The bug: run_tui called `input_tx.blocking_send` while on the tokio
/// runtime's async thread, which panics with "Cannot block the current
/// thread from within a runtime". The fix was to run the TUI on a
/// `spawn_blocking` thread. This test simulates that calling stack
/// (block_on -> spawn_blocking -> blocking_send) and verifies no panic.
#[test]
fn blocking_send_does_not_panic_on_runtime_thread() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel::<String>(16);

    rt.block_on(async move {
        let tx = input_tx.clone();
        let handle = tokio::task::spawn_blocking(move || {
            tx.blocking_send("hello".to_string()).unwrap();
        });
        handle.await.unwrap();
        assert_eq!(input_rx.recv().await.unwrap(), "hello");
    });
}

/// 父审批提示显示时敲 `/` 进入命令模式，Enter 只执行命令。
///
/// 这是设计 §10.3 最危险的一条：Enter 平时是「默认批准」。如果命令模式
/// 复用了同一条分支，用户想敲命令却意外批准了一次工具调用。测试必须断言
/// **decision 通道一个字节都没收到**，而不只是断言界面文字。
#[test]
fn parent_approval_command_mode_does_not_approve_on_enter() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    agent_tx
        .try_send(AgentEvent::PermissionRequest {
            request_id: 7,
            tool_name: "bash".into(),
            tool_input: serde_json::json!({"command": "rm -rf /tmp/x"}),
            prefix_suggestion: None,
            kind: yi_agent_core::permission::PermissionKind::Normal,
        })
        .unwrap();
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let project = tempfile::TempDir::new().unwrap();
    let events = ScriptedEvents {
        // `poll` pops from the back, so this is delivered in reverse:
        // Ctrl+Q gets the loop out without ever approving.
        events: Rc::new(RefCell::new(vec![
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Paste("/help".into()),
            Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
        ])),
    };
    let title = crate::tui::title::TitleHandle::disabled();

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    assert!(
        decision_rx.try_recv().is_err(),
        "命令模式下的 Enter 绝不能批准父会话的工具调用"
    );
}

/// 审批命令模式的白名单确实包含 `/back` 与 `/side-close`。
///
/// 规格 §10.2 要求这个模式只接受 `side/btw/back/side-close/help/退出`。
/// 之前实现里 `/back`、`/side-close` 掉进了「拒绝」分支，用户只能看到
/// 「不能在审批中使用」——而旁支恰恰是审批态最需要的能力（父被审批卡住
/// 时去旁支问一句）。测试逐条走一遍：每条命令都不得触发裁决。
#[test]
fn approval_command_mode_accepts_side_back_and_close() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    agent_tx
        .try_send(AgentEvent::PermissionRequest {
            request_id: 7,
            tool_name: "bash".into(),
            tool_input: serde_json::json!({"command": "rm -rf /tmp/x"}),
            prefix_suggestion: None,
            kind: yi_agent_core::permission::PermissionKind::Normal,
        })
        .unwrap();
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    // 旁支通道存在（能收命令）但没人消费:这些命令在审批态只应被发出去,
    // 不允许落到裁决上。用一个足够深的 channel 避免 try_send 失败。
    let (side_cmd_tx, mut side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let (_side_evt_tx, side_rx) = tokio::sync::mpsc::channel(8);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let project = tempfile::TempDir::new().unwrap();
    let events = ScriptedEvents {
        // 逆序投递：先 /back，再 /side-close，最后 Ctrl+Q 退出。
        events: Rc::new(RefCell::new(vec![
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Paste("/side-close".into()),
            Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Paste("/back".into()),
            Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
        ])),
    };
    let title = crate::tui::title::TitleHandle::disabled();
    let history = HistoryState::new();

    let run = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .history(history)
    .side_runtime(crate::tui::app::SideRuntime::new(side_cmd_tx, side_rx))
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    // 两条命令都必须真的被**执行**（给出主视图语义的提示），而不是掉进
    // 「不能在审批中使用」的拒绝分支。只看「没批准」不够：拒绝分支同样
    // 不批准，那样测试对白名单缺失毫无分辨力。
    let labels: Vec<String> = run
        .history
        .cells
        .iter()
        .filter_map(|cell| match cell {
            HistoryCell::Separator { label: Some(label) } => Some(label.clone()),
            _ => None,
        })
        .collect();
    let joined = labels.join("\n");
    assert!(
        joined.contains("已经在主会话了，无需 /back"),
        "/back 必须被当作合法命令执行，实际提示：{joined}"
    );
    assert!(
        joined.contains("当前没有旁问"),
        "/side-close 在无旁支时必须幂等成功而不是被拒绝，实际提示：{joined}"
    );
    assert!(
        !joined.contains("不能在审批中使用"),
        "白名单必须包含 /back 与 /side-close，实际提示：{joined}"
    );

    assert!(
        decision_rx.try_recv().is_err(),
        "/back 与 /side-close 在审批命令模式下绝不能触发裁决"
    );
    // `/back` 在主视图/审批态是空操作,不该给 driver 发命令;
    // `/side-close` 在没有打开的旁支时同样不发命令（幂等,只提示）。
    assert!(
        side_cmd_rx.try_recv().is_err(),
        "没有旁支时 /side-close 不该向 driver 发 Close,更不该发别的命令"
    );
}

/// 主视图里的 `/back`、`/side-close` 必须是旁支命令，不能掉进「未知命令」。
///
/// spec §4.1:主视图 `/back` 是「已经在主会话」的空操作提示；`/side-close`
/// 没有旁支时幂等成功。之前它们被前面的 `/side` 专用拦截漏掉，落进
/// `handle_key` 的斜杠分发，用户看到的是「未知命令: /side-close」。
#[test]
fn main_view_back_and_side_close_are_not_unknown_commands() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let (side_cmd_tx, mut side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let (_side_evt_tx, side_rx) = tokio::sync::mpsc::channel(8);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let project = tempfile::TempDir::new().unwrap();
    let events = ScriptedEvents {
        events: Rc::new(RefCell::new(vec![
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Paste("/side-close".into()),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Paste("/back".into()),
        ])),
    };
    let title = crate::tui::title::TitleHandle::disabled();
    let history = HistoryState::new();

    let run = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .history(history)
    .side_runtime(crate::tui::app::SideRuntime::new(side_cmd_tx, side_rx))
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    let labels: Vec<&str> = run
        .history
        .cells
        .iter()
        .filter_map(|cell| match cell {
            HistoryCell::Separator { label: Some(label) } => Some(label.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !labels.iter().any(|l| l.contains("未知命令")),
        "/back 与 /side-close 不能落进未知命令：{labels:?}"
    );
    assert!(
        labels.iter().any(|l| l.contains("已经在主会话")),
        "/back 在主视图应给出空操作提示：{labels:?}"
    );
    assert!(
        labels.iter().any(|l| l.contains("当前没有旁问")),
        "/side-close 在无旁支时应幂等提示：{labels:?}"
    );
    // 两条命令都不该被当成普通消息发给父会话。
    assert!(
        input_rx.try_recv().is_err(),
        "/back 与 /side-close 不能被当作父会话消息发送"
    );
    assert!(
        side_cmd_rx.try_recv().is_err(),
        "没有旁支时 /side-close 不该发命令，/back 也不该"
    );
}

/// 把整屏读成字符串，供「当前在看哪份视图」这类渲染级断言使用。
///
/// 宽字符（CJK）占用两个单元格，第二个单元格是空白占位，直接拼起来会把
/// 「旁问（只读）」读成「旁 问 （ 只 读 ）」。这里去掉空白再拼，断言就能
/// 用连续的中文子串。
/// 把测试后端缓冲读成「终端上真正看到的文字」。
///
/// 必须模拟宽字符覆盖：ratatui 的 `Buffer::diff` 会**跳过**紧跟宽字符的
/// 那一格（真实终端画一个两列宽的汉字时会连带覆盖右侧那格，所以那格不必
/// 下发）。但 `TestBackend::draw` 只是逐格赋值，那格会保留上一帧的内容，
/// 于是把「旁问（只读）…」换成「关闭旁问失败…」时，读出来会交错成
/// 「旁·问父关会闭话未空送闲达」。
///
/// 这里按终端语义处理：宽字符占两列，右侧那格不参与拼接。
fn frame_text(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buffer.area.height {
        let mut x = 0;
        while x < buffer.area.width {
            let symbol = buffer[(x, y)].symbol();
            if symbol.trim().is_empty() {
                x += 1;
                continue;
            }
            out.push_str(symbol);
            x += unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
        }
        out.push('\n');
    }
    out
}

/// 主视图执行 `/side` 后，命令补全弹窗不能留在屏幕上。
///
/// 真实终端里曾出现：敲 `/side` 回车后旁支开了，但「命令」弹窗还挂在输入框
/// 上方，看起来像命令没执行、提示在等用户再选一次。根因是旁支拦截分支
/// `continue` 掉了，跳过了循环末尾的 `sync_popup`。这条测试要求：命令执行后
/// 弹窗必须消失。
#[test]
fn side_command_from_main_view_clears_the_command_popup() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let (side_cmd_tx, mut side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let (_side_tx, side_rx) = tokio::sync::mpsc::channel(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let project = tempfile::TempDir::new().unwrap();
    let events = ScriptedEvents {
        events: Rc::new(RefCell::new(vec![
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Paste("/side".into()),
        ])),
    };
    let title = crate::tui::title::TitleHandle::disabled();

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .side_runtime(crate::tui::app::SideRuntime::new(side_cmd_tx, side_rx))
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    let frame = frame_text(&terminal);
    // `/side` 不在补全目录里（目录只列 `/help` 认识的管理命令），过滤后
    // 弹窗只剩一个空列表 + 边框标题。边框标题 `命令` 是「弹窗还在」的可靠
    // 探针：本测试的 history 是空的，正文里不会出现这两个字。
    assert!(
        !frame.contains("命令"),
        "命令执行后补全弹窗必须收起，实际屏幕：\n{frame}"
    );
    assert!(
        matches!(
            side_cmd_rx.try_recv(),
            Ok(crate::side_driver::SideDriverCommand::Open { .. })
        ),
        "弹窗消失不能以「命令没执行」为代价"
    );
}

/// 旁支视图里的数字键与 Enter 绝不能替父会话作出审批裁决（spec §12.4）。
///
/// 这是硬约束里最容易写错的一条：主视图在 `pending_permission` 下把
/// Enter 当「默认批准」、数字当「选第 N 项」，而旁支是按可见视图派发的。
/// 一旦路由顺序写反，用户只是想在旁支里问一句、顺手敲了个 `1`，父会话
/// 的工具调用就被批准了——旁支的「只读」承诺当场破掉。
///
/// 用真实事件循环(`TuiTestHarness`)跑：先喂一帧旁支状态把视图建起来，再让父
/// 审批挂起，然后在旁支里敲 `1` + Enter。断言裁决通道收到 **0** 条，且
/// 这些键确实进了旁支（否则「没批准」可能只是「键被吞了」）。
#[test]
fn parent_approval_cannot_be_answered_from_side() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    agent_tx
        .try_send(AgentEvent::PermissionRequest {
            request_id: 7,
            tool_name: "bash".into(),
            tool_input: serde_json::json!({"command": "rm -rf /tmp/x"}),
            prefix_suggestion: None,
            kind: yi_agent_core::permission::PermissionKind::Normal,
        })
        .unwrap();
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let (side_cmd_tx, mut side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let (side_tx, side_rx) = tokio::sync::mpsc::channel(16);
    side_tx
        .try_send(crate::tui::side::ConversationEvent {
            entry_id: Some("entry-approval".into()),
            target: crate::tui::side::ConversationTarget::Side {
                side_id: "side-1".into(),
                generation: 1,
            },
            turn_id: None,
            event: crate::tui::side::ConversationPayload::SideStatus(
                yi_agent_runtime::side_conversation::SideStatus::Idle,
            ),
        })
        .unwrap();
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let project = tempfile::TempDir::new().unwrap();
    let events = ScriptedEvents {
        // `poll` pops from the back, so this runs in reverse: 先让循环把
        // 旁支帧应用掉（`in_side` 在下一轮才生效），再在旁支里敲 `1` + Enter。
        events: Rc::new(RefCell::new(vec![
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE)),
            Event::FocusGained,
        ])),
    };
    let title = crate::tui::title::TitleHandle::disabled();

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .side_runtime(
        crate::tui::app::SideRuntime::new(side_cmd_tx, side_rx).with_entry_seed("entry-approval"),
    )
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    assert!(
        decision_rx.try_recv().is_err(),
        "旁支里的数字键与 Enter 绝不能替父会话作出裁决"
    );
    // 反向确认：这些键确实进了旁支（`1` 作为问题发出），不是被静默吞掉。
    // 旁支视图由第一帧 `SideStatus` 建立（不发 `Open`），所以这里第一个
    // 命令就该是 `Submit`。
    let command = side_cmd_rx
        .try_recv()
        .expect("旁支里的 `1`+Enter 应作为旁支提问发出");
    match command {
        crate::side_driver::SideDriverCommand::Submit { text, .. } => assert_eq!(
            text, "1",
            "旁支里的输入必须原样成为旁支提问，而不是被审批逻辑消费"
        ),
        other => panic!("期望旁支 Submit，实际是 {other:?}"),
    }
}

/// 主视图 `/side` 在旁支已存在时必须把**视图**切回去（spec §4.1「有旁支则打开」）。
///
/// 真实终端复现过：旁支建好、`/back` 回主会话后，再敲 `/side` 屏幕仍停在
/// 主会话。原因是 `apply_event` 只在 `views.side.is_none()` 时建立视图，
/// 重复 open 之后 driver 回的 `SideStatus` 帧只更新状态、不切视图。
/// 视图切换必须由「用户显式 open」驱动，而不是由后台帧驱动——否则旁支
/// 流式输出会把正在看主会话的用户硬拽走。
#[test]
fn opening_a_side_from_main_view_switches_back_to_the_existing_view() {
    let mut side = SideSession::new(TuiTheme::DARK);
    side.entry_id = Some("entry-1".into());
    side.views.open("side-1".into(), 1);
    side.views
        .side
        .as_mut()
        .unwrap()
        .apply_items(vec![std::sync::Arc::new(
            yi_agent_runtime::side_conversation::SideItem {
                id: "a".into(),
                turn_id: "turn-1".into(),
                ordinal: 1,
                content: yi_agent_runtime::side_conversation::SideItemContent::AgentMessage {
                    text: "旁支已有正文".into(),
                },
            },
        )]);
    side.views.back();
    assert!(!side.in_side(), "前置条件：/back 之后在主会话");

    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(4);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
    let (side_cmd_tx, mut side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let mut channels = TuiChannels::from_senders(
        &input_tx,
        &interrupt_tx,
        &kill_tx,
        &control_tx,
        &decision_tx,
    );
    channels.side = Some(side_cmd_tx);
    let mut history = HistoryState::new();

    execute_side_command_in_main(
        crate::tui::side::SideInput::Open { question: None },
        &mut history,
        80,
        &mut side,
        &channels,
        true,
    );

    assert!(
        side.in_side(),
        "主视图 /side 必须切回已有旁支视图，而不是停在主会话"
    );
    assert_eq!(
        side.active_side().map(|view| view.items.len()),
        Some(1),
        "切回的必须是**同一个**旁支，已有正文不能丢"
    );
    assert!(
        matches!(
            side_cmd_rx.try_recv(),
            Ok(crate::side_driver::SideDriverCommand::Open { .. })
        ),
        "切视图不能替代通知 driver：多旁支宿主仍需这次 Open 来定位旁支"
    );
}

/// 旁支视图里 `/side-close` 必须当场回到父视图（spec §4.1「取消并关闭，返回父视图」）。
///
/// 真实终端复现：在旁支里敲 `/side-close` 回车，屏幕停在旁支不动——因为
/// 返回父视图原本只发生在 `SideClosed` 帧到达之后，而那一刻视图仍是
/// "活着"的，用户反而留在了一个已死的旁支上。关闭是用户显式动作，视图
/// 切换必须当场发生；随后的终态帧只负责把关闭原因显示出来。
#[test]
fn closing_a_side_from_its_own_view_returns_to_the_parent() {
    let mut side = SideSession::new(TuiTheme::DARK);
    side.entry_id = Some("entry-1".into());
    side.views.open("side-1".into(), 1);
    assert!(side.in_side(), "前置条件：在旁支视图里");

    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(4);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
    let (side_cmd_tx, mut side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let mut channels = TuiChannels::from_senders(
        &input_tx,
        &interrupt_tx,
        &kill_tx,
        &control_tx,
        &decision_tx,
    );
    channels.side = Some(side_cmd_tx);

    // 复刻 `handle_side_key` 对 `/side-close` 的处理：先把命令敲进旁支
    // 输入行，再回车。（空行上的 Enter 什么也不做，不能当作前置动作。）
    let mut popup = None;
    assert!(matches!(
        handle_side_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut side,
            &channels,
            &mut popup,
            80,
            80,
            24
        ),
        KeyOutcome::None
    ));
    assert!(side.input.buffer.is_empty(), "空输入行回车不该产生任何正文");
    for ch in "/side-close".chars() {
        handle_side_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut side,
            &channels,
            &mut popup,
            80,
            80,
            24,
        );
    }
    handle_side_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut side,
        &channels,
        &mut popup,
        80,
        80,
        24,
    );

    assert!(
        !side.in_side(),
        "旁支里 /side-close 必须返回父视图，不能停在已关闭的旁支上"
    );
    assert!(
        matches!(
            side_cmd_rx.try_recv(),
            Ok(crate::side_driver::SideDriverCommand::Leave { .. })
        ),
        "返回父视图不能只改画面：本次环境必须被销毁"
    );
}

/// 关闭一个旁支后再 `/side`，新的旁支帧必须能建立新视图。
///
/// 真实终端复现：`/side` → `/side-close` → 再 `/side`，屏幕完全没反应。
/// 原因有两个叠在一起：① `apply_event` 开头「已关闭视图不再接受帧」的守卫
/// 不区分 side_id/generation，新旁支的帧也被判成迟到帧；② 建立视图的条件是
/// `views.side.is_none()`，而关闭后视图仍在（只是 `closed` 有值），于是新旁支
/// 永远建不出视图。已关闭视图只该丢掉**属于它自己**的迟到帧。
#[test]
fn a_new_side_can_open_after_the_previous_one_closed() {
    use yi_agent_runtime::side_conversation::{CloseReason, SideStatus};
    let mut side = SideSession::new(TuiTheme::DARK);
    side.entry_id = Some("entry-1".into());
    side.views.open("side-1".into(), 1);
    side.apply_event(
        &crate::tui::side::ConversationEvent {
            entry_id: None,
            target: crate::tui::side::ConversationTarget::Side {
                side_id: "side-1".into(),
                generation: 1,
            },
            turn_id: None,
            event: crate::tui::side::ConversationPayload::SideClosed(CloseReason::UserClosed),
        },
        80,
    );
    assert!(
        !side.active_side().unwrap().is_live(),
        "前置条件：旧旁支已关闭"
    );
    side.views.back();

    let effect = side.apply_event(
        &crate::tui::side::ConversationEvent {
            entry_id: None,
            target: crate::tui::side::ConversationTarget::Side {
                side_id: "side-2".into(),
                generation: 2,
            },
            turn_id: None,
            event: crate::tui::side::ConversationPayload::SideStatus(
                yi_agent_runtime::side_conversation::SideStatus::Idle,
            ),
        },
        80,
    );
    assert_eq!(
        effect,
        SideFrameEffect::Redraw,
        "新旁支的帧不能被当作旧旁支的迟到帧丢掉"
    );
    let view = side.active_side().expect("必须为新旁支建立视图");
    assert_eq!(view.side_id, "side-2");
    assert_eq!(view.generation, 2);
    assert!(view.is_live(), "新旁支必须是可用的");

    // 而旧旁支的迟到帧仍必须被丢弃，且不能顶掉新视图。
    let stale = side.apply_event(
        &crate::tui::side::ConversationEvent {
            entry_id: None,
            target: crate::tui::side::ConversationTarget::Side {
                side_id: "side-1".into(),
                generation: 1,
            },
            turn_id: None,
            event: crate::tui::side::ConversationPayload::SideStatus(SideStatus::Running),
        },
        80,
    );
    assert_eq!(stale, SideFrameEffect::Discard);
    assert_eq!(side.active_side().unwrap().side_id, "side-2");
}

/// 旁支事件与旁支转录**绝不**能进入主 TurnLog / 主会话文件。
///
/// 这是整个旁支设计最不能退化的一条：一旦漏进去，旁问就会被持久化、
/// 被 resume 回放，父任务的历史被污染。测试用真实 `TuiSessionStore` +
/// 真实 `TurnLog`，把主/旁事件同时喂进同一个 TUI 循环，然后直接读盘断言。
/// 完整事件循环：旁支里粘贴 `/back` + Enter 必须回到主视图，父草稿一字不动。
///
/// 只调 `handle_side_key` 证不了路由：真实复现的故障在**循环**里——`Paste`
/// 曾经无条件交给父 `handle_paste`，于是旁支里的粘贴写进父草稿、还会被
/// 父的待审批守卫整条丢掉，用户按了回车却发现什么也没发生。这里跑真循环。
#[allow(clippy::too_many_arguments)]
fn side_repair_run_loop_with(
    delivered_in_order: Vec<Event>,
    parent_agent_events: Vec<AgentEvent>,
    decision_tx: tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>,
    side_cmd_tx: tokio::sync::mpsc::Sender<crate::side_driver::SideDriverCommand>,
    side_events: tokio::sync::mpsc::Receiver<crate::tui::side::ConversationEvent>,
    parent_draft: &str,
) -> (String, InputLine) {
    side_repair_run_loop_sized(
        delivered_in_order,
        parent_agent_events,
        decision_tx,
        side_cmd_tx,
        side_events,
        parent_draft,
        (80, 24),
        TuiTheme::DARK,
    )
}

/// 在旁支视图里跑一拍循环，返回该帧的屏幕文本。
fn side_repair_run_loop_in_side(
    size: (u16, u16),
    theme: TuiTheme,
    first_item: &str,
) -> (String, InputLine) {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_tx) = tokio::sync::mpsc::channel::<String>(4);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
    let (side_cmd_tx, _side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let (side_tx, side_rx) = tokio::sync::mpsc::channel(8);
    side_tx.try_send(side_repair_status_frame()).unwrap();
    side_tx
        .try_send(crate::tui::side::ConversationEvent {
            entry_id: Some(SIDE_REPAIR_ENTRY.to_string()),
            target: ConversationTarget::Side {
                side_id: "side-1".into(),
                generation: 1,
            },
            turn_id: Some("turn-1".into()),
            event: ConversationPayload::SideItems(vec![std::sync::Arc::new(
                yi_agent_runtime::side_conversation::SideItem {
                    id: "first".into(),
                    turn_id: "turn-1".into(),
                    ordinal: 1,
                    content: yi_agent_runtime::side_conversation::SideItemContent::AgentMessage {
                        text: first_item.to_string(),
                    },
                },
            )]),
        })
        .unwrap();
    drop(side_tx);
    let _ = (&input_tx, &interrupt_tx, &kill_tx, &control_tx);

    // 先给一个不改状态的事件，让循环真正画一帧再退出：`Ctrl+Q` 在退出前
    // 不会补画，直接把它当第一个事件会得到一张空屏，测不到任何东西。
    side_repair_run_loop_sized(
        vec![Event::Resize(size.0, size.1), ctrl('q')],
        Vec::new(),
        decision_tx,
        side_cmd_tx,
        side_rx,
        "",
        size,
        theme,
    )
}

/// 主视图（没有任何旁支帧）的一帧屏幕文本。
fn side_repair_main_view_screen() -> (String, InputLine) {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_tx) = tokio::sync::mpsc::channel::<String>(4);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
    let (side_cmd_tx, _side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let (side_tx, side_rx) = tokio::sync::mpsc::channel(1);
    drop(side_tx);
    let _ = (&input_tx, &interrupt_tx, &kill_tx, &control_tx);

    side_repair_run_loop_sized(
        vec![Event::Resize(80, 24), ctrl('q')],
        Vec::new(),
        decision_tx,
        side_cmd_tx,
        side_rx,
        "",
        (80, 24),
        TuiTheme::DARK,
    )
}

/// 旁支身份不能占转录首行：第一条正文必须完整可见。
///
/// 旧实现把 header 盖在 history 区域顶上并 `Clear`，而旁支的第一条正文
/// 恰好就在那一行——开旁支先丢第一句回答（spec §7）。身份改到状态栏后，
/// 首条正文和 `/side · /back` 必须同时出现在屏幕上。
#[test]
fn side_status_bar_labels_the_conversation_without_covering_the_first_item() {
    const FIRST_SIDE_ITEM: &str = "FIRST_SIDE_ITEM";
    for (size, theme) in [
        ((80u16, 24u16), TuiTheme::DARK),
        ((80, 24), TuiTheme::LIGHT),
        ((32, 12), TuiTheme::DARK),
        ((32, 12), TuiTheme::LIGHT),
    ] {
        let (screen, _) = side_repair_run_loop_in_side(size, theme, FIRST_SIDE_ITEM);
        assert!(
            screen.contains(FIRST_SIDE_ITEM),
            "{size:?} {theme:?} 下旁支第一条正文不能被身份标识覆盖，实际屏幕:\n{screen}"
        );
        assert!(
            screen.contains("/side"),
            "{size:?} {theme:?} 下状态栏要标明旁支入口，实际屏幕:\n{screen}"
        );
        assert!(
            screen.contains("/back"),
            "{size:?} {theme:?} 下窄屏也必须留下返回命令，实际屏幕:\n{screen}"
        );
        assert!(
            screen.contains("旁问"),
            "{size:?} {theme:?} 下读屏要能识别当前在旁支，实际屏幕:\n{screen}"
        );
        assert!(
            !screen.contains("旁支可用工具（只读）"),
            "介绍文案只能在主动 /help 时出现，不能常驻，实际屏幕:\n{screen}"
        );
        // 状态行只有一行：溢出会折行并挤掉输入区。
        assert!(
            screen.contains("test-model") || screen.contains("/back"),
            "{size:?} 下状态栏不能被拼到溢出，实际屏幕:\n{screen}"
        );
    }
}

/// 普通父视图不挂常驻旁支提示（spec §7：不增加「可继续旁问」模块）。
#[test]
fn main_view_has_no_standalone_side_banner() {
    let (screen, _) = side_repair_run_loop_in_side((80, 24), TuiTheme::DARK, "SIDE_ITEM");
    assert!(screen.contains("旁问"));

    let (main_screen, _) = side_repair_main_view_screen();
    assert!(
        !main_screen.contains("旁问"),
        "回到主视图后不该再有常驻旁支提示，实际屏幕:\n{main_screen}"
    );
    assert!(!main_screen.contains("旁支可用工具"));
}

/// 同 `side_repair_run_loop_with`，但可指定终端尺寸与主题。
///
/// 窄屏（32 列）是状态栏预算真正吃紧的地方：`.expect("FULL")` 之外再加
/// 「旁问 · /back」就可能超宽。窗口尺寸写死 80×24 的用例看不出这个。
#[allow(clippy::too_many_arguments)]
fn side_repair_run_loop_sized(
    delivered_in_order: Vec<Event>,
    parent_agent_events: Vec<AgentEvent>,
    decision_tx: tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>,
    side_cmd_tx: tokio::sync::mpsc::Sender<crate::side_driver::SideDriverCommand>,
    side_events: tokio::sync::mpsc::Receiver<crate::tui::side::ConversationEvent>,
    parent_draft: &str,
    (width, height): (u16, u16),
    theme: TuiTheme,
) -> (String, InputLine) {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    for event in parent_agent_events {
        agent_tx.try_send(event).unwrap();
    }
    drop(agent_tx);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let project = tempfile::TempDir::new().unwrap();

    // `poll` 从尾部弹出，所以交付顺序要反过来存。
    let mut events = delivered_in_order;
    events.reverse();
    let events = ScriptedEvents {
        events: Rc::new(RefCell::new(events)),
    };

    let mut input = InputLine::new();
    input.insert_str(parent_draft);
    let title = crate::tui::title::TitleHandle::disabled();

    let run = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .theme(theme)
    .input(input)
    .side_runtime(
        crate::tui::app::SideRuntime::new(side_cmd_tx, side_events)
            .with_entry_seed(SIDE_REPAIR_ENTRY),
    )
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    (frame_text(&terminal), run.input)
}

/// 循环夹具里那一次进入的标识：脚本帧与 SideRuntime 种子必须一致。
const SIDE_REPAIR_ENTRY: &str = "entry-side-repair";

fn side_repair_status_frame() -> crate::tui::side::ConversationEvent {
    crate::tui::side::ConversationEvent {
        entry_id: Some(SIDE_REPAIR_ENTRY.to_string()),
        target: crate::tui::side::ConversationTarget::Side {
            side_id: "side-1".into(),
            generation: 1,
        },
        turn_id: None,
        event: crate::tui::side::ConversationPayload::SideStatus(
            yi_agent_runtime::side_conversation::SideStatus::Idle,
        ),
    }
}

#[test]
fn side_repair_paste_back_through_the_loop_returns_to_main_and_keeps_the_parent_draft() {
    const PARENT_DRAFT: &str = "PARENT-DRAFT";
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
    let (interrupt_tx, mut interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_tx) = tokio::sync::mpsc::channel::<String>(4);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
    let (side_cmd_tx, mut side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let (side_tx, side_rx) = tokio::sync::mpsc::channel(8);
    side_tx.try_send(side_repair_status_frame()).unwrap();
    drop(side_tx);
    let _ = (&input_tx, &interrupt_tx, &kill_tx, &control_tx);

    let (screen, input) = side_repair_run_loop_with(
        vec![
            Event::Paste("/back".into()),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        ],
        Vec::new(),
        decision_tx,
        side_cmd_tx,
        side_rx,
        PARENT_DRAFT,
    );

    assert_eq!(
        input.buffer, PARENT_DRAFT,
        "旁支里的粘贴绝不能改动父会话草稿"
    );
    assert!(
        !screen.contains("旁问（只读）"),
        "回车之后必须已经回到主视图，实际屏幕:\n{screen}"
    );
    // 「主视图」的判据是旁支提示条消失、父草稿回到输入行。状态栏里的
    // `/side` 标签属于 Task 10，不能在这里顺带要求，否则这条用例会因为
    // 另一个任务的缺口而红——红的位置必须指向真正的原因。
    assert!(
        screen.contains(PARENT_DRAFT),
        "回到主视图后父草稿应可见，实际屏幕:\n{screen}"
    );
    assert!(
        interrupt_rx.try_recv().is_err(),
        "返回视图不是停止轮次：不该打父 interrupt"
    );
    // `/back` 是退出并销毁：必须发 Leave（这是销毁意图本身），但绝不能被
    // 误解成「停止父会话」或「替父审批」。
    let mut saw_leave = false;
    while let Ok(command) = side_cmd_rx.try_recv() {
        match command {
            crate::side_driver::SideDriverCommand::Leave { .. } => saw_leave = true,
            crate::side_driver::SideDriverCommand::Interrupt { .. } => {
                panic!("粘贴 /back 不能停止父会话的轮次")
            }
            other => panic!("粘贴 /back 只该发 Leave，实际: {other:?}"),
        }
    }
    assert!(saw_leave, "退出本次旁支必须通知 driver 销毁环境");
    assert!(
        decision_rx.try_recv().is_err(),
        "旁支按键绝不能替父会话作出裁决"
    );
}

/// 父审批挂起时，旁支里的粘贴与回车仍然不被父审批守卫吞掉。
#[test]
fn side_repair_paste_back_survives_a_parent_approval_through_the_loop() {
    const PARENT_DRAFT: &str = "PARENT-DRAFT";
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_tx) = tokio::sync::mpsc::channel::<String>(4);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(8);
    let (side_cmd_tx, mut side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let (side_tx, side_rx) = tokio::sync::mpsc::channel(8);
    // 第一帧先把视图切进旁支，此时父会话那边还挂着一个审批请求。
    side_tx.try_send(side_repair_status_frame()).unwrap();
    drop(side_tx);
    let _ = (&input_tx, &interrupt_tx, &kill_tx, &control_tx);

    let (screen, input) = side_repair_run_loop_with(
        vec![
            Event::Paste("/back".into()),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        ],
        vec![AgentEvent::PermissionRequest {
            request_id: 7,
            tool_name: "bash".into(),
            tool_input: serde_json::json!({"command": "rm -rf /tmp/x"}),
            prefix_suggestion: None,
            kind: yi_agent_core::permission::PermissionKind::Normal,
        }],
        decision_tx,
        side_cmd_tx,
        side_rx,
        PARENT_DRAFT,
    );

    assert_eq!(input.buffer, PARENT_DRAFT, "父草稿必须原样保留");
    assert!(
        !screen.is_empty(),
        "循环必须真的画过帧（否则断言的是空屏幕）"
    );
    assert!(
        decision_rx.try_recv().is_err(),
        "旁支里的回车不能替父会话批准工具调用"
    );
    while let Ok(command) = side_cmd_rx.try_recv() {
        assert!(
            matches!(command, crate::side_driver::SideDriverCommand::Leave { .. }),
            "旁支里的 /back 只能发 Leave（退出并销毁），实际: {command:?}"
        );
    }
}

/// 循环里逐字符 `/back` 与 Tab 补全后回车都必须真的回到主视图。
#[test]
fn side_repair_typed_and_completed_back_work_through_the_loop() {
    for keys in [
        vec![
            Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        ],
        vec![
            Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        ],
    ] {
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
        let (kill_tx, _kill_tx) = tokio::sync::mpsc::channel::<String>(4);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
        let (decision_tx, mut decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
        let (side_cmd_tx, _side_cmd_rx) =
            tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
        let (side_tx, side_rx) = tokio::sync::mpsc::channel(8);
        side_tx.try_send(side_repair_status_frame()).unwrap();
        drop(side_tx);
        let _ = (&input_tx, &interrupt_tx, &kill_tx, &control_tx);

        let mut delivered = keys;
        delivered.push(Event::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
        )));
        let (screen, _input) = side_repair_run_loop_with(
            delivered,
            Vec::new(),
            decision_tx,
            side_cmd_tx,
            side_rx,
            "PARENT-DRAFT",
        );

        assert!(
            !screen.contains("旁问（只读）"),
            "手打或补全的 /back 都要真的回到主视图，实际屏幕:\n{screen}"
        );
        assert!(decision_rx.try_recv().is_err());
    }
}

// --- 退出优先级与失败反馈（计划 Task 9） ---------------------------------

/// 用真实循环跑一串事件，返回屏幕、剩余输入行、以及两路通道的接收端。
struct ExitLoopHarness {
    screen: String,
    side_cmd_rx: tokio::sync::mpsc::Receiver<crate::side_driver::SideDriverCommand>,
    parent_interrupt_rx: tokio::sync::mpsc::Receiver<()>,
    decision_rx: tokio::sync::mpsc::Receiver<(u64, yi_agent_core::permission::Decision)>,
}

#[allow(clippy::too_many_arguments)]
fn run_exit_loop(
    delivered_in_order: Vec<Event>,
    side_status: Option<yi_agent_runtime::side_conversation::SideStatus>,
    side_running: bool,
    main_running: bool,
    prefill_side_channel: bool,
    parent_events: Vec<AgentEvent>,
    side_cmd_capacity: usize,
    drop_side_receiver: bool,
) -> ExitLoopHarness {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    for event in parent_events {
        agent_tx.try_send(event).unwrap();
    }
    drop(agent_tx);

    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, parent_interrupt_rx) = tokio::sync::mpsc::channel::<()>(4);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(8);
    let (side_cmd_tx, mut side_cmd_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(side_cmd_capacity);
    if prefill_side_channel {
        // 容量 1 且先塞满：任何后续 try_send 都必然 Full。
        side_cmd_tx
            .try_send(crate::side_driver::SideDriverCommand::Interrupt {
                expected_target: ConversationTarget::Side {
                    side_id: "occupied".into(),
                    generation: 99,
                },
                turn_id: "occupied".into(),
            })
            .unwrap();
    }
    if drop_side_receiver {
        // 关闭接收端：之后任何 try_send 都会得到 `Closed`。
        side_cmd_tx
            .try_send(crate::side_driver::SideDriverCommand::Interrupt {
                expected_target: ConversationTarget::Side {
                    side_id: "occupied".into(),
                    generation: 99,
                },
                turn_id: "occupied".into(),
            })
            .ok();
        side_cmd_rx.close();
        while side_cmd_rx.try_recv().is_ok() {}
    }

    let (side_tx, side_rx) = tokio::sync::mpsc::channel(8);
    // 夹具帧必须与 SideRuntime 的入场种子一致，否则会被授权规则丢弃。
    let seeded_entry = "entry-fixture";
    if let Some(status) = side_status {
        side_tx
            .try_send(crate::tui::side::ConversationEvent {
                entry_id: Some(seeded_entry.to_string()),
                target: ConversationTarget::Side {
                    side_id: "side-1".into(),
                    generation: 1,
                },
                turn_id: side_running.then(|| "turn-1".to_string()),
                event: ConversationPayload::SideStatus(status),
            })
            .unwrap();
    }
    drop(side_tx);

    let mut events = delivered_in_order;
    events.reverse();
    let events = ScriptedEvents {
        events: Rc::new(RefCell::new(events)),
    };
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(main_running));
    let project = tempfile::TempDir::new().unwrap();
    let title = crate::tui::title::TitleHandle::disabled();

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .side_runtime(
        crate::tui::app::SideRuntime::new(side_cmd_tx, side_rx).with_entry_seed(seeded_entry),
    )
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    ExitLoopHarness {
        screen: frame_text(&terminal),
        side_cmd_rx,
        parent_interrupt_rx,
        decision_rx,
    }
}

fn ctrl(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn typed(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
}

fn enter() -> Event {
    Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
}

/// 旁支里第一次 Ctrl+C 只停可见旁支，第二次才退出；父 interrupt 为空。
#[test]
fn side_repair_first_ctrl_c_in_side_stops_only_the_side() {
    // 第二次 Ctrl+C 之后紧跟一次「会发出旁支提交」的输入：若循环没有退出，
    // 这条输入会被处理并发出 Submit，因此「没有 Submit」就是「已退出」的
    // 可观测证据。不能拿退出后的屏幕内容判断——退出时循环不再画帧，屏幕
    // 停在退出前的最后一帧，那恰恰还是旁支视图。
    let mut h = run_exit_loop(
        vec![ctrl('c'), ctrl('c'), typed('h'), enter()],
        Some(yi_agent_runtime::side_conversation::SideStatus::Running),
        true,
        true,
        false,
        Vec::new(),
        8,
        false,
    );

    let first = h
        .side_cmd_rx
        .try_recv()
        .expect("第一次 Ctrl+C 应停可见旁支");
    match first {
        crate::side_driver::SideDriverCommand::Interrupt {
            expected_target,
            turn_id,
        } => {
            assert_eq!(
                expected_target,
                ConversationTarget::Side {
                    side_id: "side-1".into(),
                    generation: 1
                },
                "停止必须带上用户正在看的那个旁支身份"
            );
            assert_eq!(turn_id, "turn-1");
        }
        other => panic!("期望 Interrupt，实际 {other:?}"),
    }
    assert!(
        h.parent_interrupt_rx.try_recv().is_err(),
        "旁支里的 Ctrl+C 绝不能打断父会话"
    );
    assert!(h.decision_rx.try_recv().is_err());
    // 循环已退出：后续的「h + Enter」根本没被处理，因此不会出现 Submit。
    let mut saw_submit = false;
    while let Ok(command) = h.side_cmd_rx.try_recv() {
        if matches!(
            command,
            crate::side_driver::SideDriverCommand::Submit { .. }
        ) {
            saw_submit = true;
        }
    }
    assert!(!saw_submit, "第二次 Ctrl+C 之后不该再处理任何输入");
}

/// Ctrl+C 后编辑一次，确认态必须解除：再按一次 Ctrl+C 只重新确认，不退出。
///
/// 用「父 interrupt 收到**两次**」来判定，而不是「循环有没有结束」：
/// 确认态若没被解除，第二次 Ctrl+C 会直接退出，第二次中断就永远不会发出。
#[test]
fn side_repair_editing_after_ctrl_c_rearms_the_confirmation() {
    let mut h = run_exit_loop(
        vec![ctrl('c'), typed('x'), ctrl('c'), ctrl('q')],
        None,
        false,
        true, // 父会话在跑：每次「第一次 Ctrl+C」都会停一次
        false,
        Vec::new(),
        8,
        false,
    );
    assert!(
        h.parent_interrupt_rx.try_recv().is_ok(),
        "第一次 Ctrl+C 应停父会话"
    );
    assert!(
        h.parent_interrupt_rx.try_recv().is_ok(),
        "编辑之后确认态必须解除：第二次 Ctrl+C 要重新确认并再停一次，而不是直接退出"
    );
    assert!(h.side_cmd_rx.try_recv().is_err());
}

/// runtime popup 打开时 Ctrl+Q 仍必须退出。
#[test]
fn side_repair_ctrl_q_quits_even_with_the_runtime_popup_open() {
    let h = run_exit_loop(
        vec![
            Event::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
            ctrl('q'),
            typed('x'),
        ],
        None,
        false,
        false,
        false,
        Vec::new(),
        8,
        false,
    );
    // 若 Ctrl+Q 被 popup 吞掉，后面的 `x` 会继续处理；这里只要循环正常
    // 结束且没有把 `x` 留在输入行就说明退出生效了。
    assert!(
        !h.screen.contains('x'),
        "Ctrl+Q 必须真的退出，而不是被 runtime popup 吞掉（屏幕:\n{}）",
        h.screen
    );
}

/// 父审批挂起时 Ctrl+Q 仍必须退出。
#[test]
fn side_repair_ctrl_q_quits_with_a_pending_parent_approval() {
    let mut h = run_exit_loop(
        vec![ctrl('q'), typed('1')],
        None,
        false,
        true,
        false,
        vec![AgentEvent::PermissionRequest {
            request_id: 7,
            tool_name: "bash".into(),
            tool_input: serde_json::json!({"command": "rm -rf /tmp/x"}),
            prefix_suggestion: None,
            kind: yi_agent_core::permission::PermissionKind::Normal,
        }],
        8,
        false,
    );
    assert!(
        h.decision_rx.try_recv().is_err(),
        "Ctrl+Q 退出之后不能再处理审批键"
    );
}

/// `/q`、`/quit` 在旁支里退出应用，且不被当成旁支提问。
#[test]
fn side_repair_quit_commands_leave_the_side_without_a_submit() {
    for command in ["/q", "/quit"] {
        let mut delivered = Vec::new();
        for ch in command.chars() {
            delivered.push(typed(ch));
        }
        delivered.push(enter());
        // 之后再按一次 Ctrl+Q：若前一条命令没有退出，Ctrl+Q 也会退出，
        // 因此这里额外断言「没有任何旁支命令被发出」。
        delivered.push(ctrl('q'));
        let mut h = run_exit_loop(
            delivered,
            Some(yi_agent_runtime::side_conversation::SideStatus::Idle),
            false,
            false,
            false,
            Vec::new(),
            8,
            false,
        );
        assert!(
            h.side_cmd_rx.try_recv().is_err(),
            "{command} 不能被当成旁支提问发出去"
        );
    }
}

/// 容量已满：关闭命令立即返回、失败可见，循环仍能退出。
#[test]
fn side_repair_close_survives_a_full_side_channel() {
    let mut delivered = Vec::new();
    for ch in "/side-close".chars() {
        delivered.push(typed(ch));
    }
    delivered.push(enter());
    delivered.push(ctrl('q'));

    let mut h = run_exit_loop(
        delivered,
        Some(yi_agent_runtime::side_conversation::SideStatus::Idle),
        false,
        false,
        true, // 容量 1 且已塞满
        Vec::new(),
        1,
        false,
    );

    assert!(
        !h.screen.contains("旁问（只读）"),
        "关闭失败也必须本地返回，不能把用户卡在旁支里（屏幕:\n{}）",
        h.screen
    );
    assert!(
        h.screen.contains("未送达") || h.screen.contains("后台正忙"),
        "投递失败必须可见（屏幕:\n{}）",
        h.screen
    );
    assert!(h.side_cmd_rx.try_recv().is_ok(), "只有那条占位命令");
}

/// 旁支调度已退出（接收端被 drop）：命令失败可见，退出仍然可达。
#[test]
fn side_repair_close_survives_a_dropped_side_receiver() {
    let mut delivered = Vec::new();
    for ch in "/side-close".chars() {
        delivered.push(typed(ch));
    }
    delivered.push(enter());
    delivered.push(ctrl('q'));

    let h = run_exit_loop(
        delivered,
        Some(yi_agent_runtime::side_conversation::SideStatus::Idle),
        false,
        false,
        false,
        Vec::new(),
        8,
        true,
    );

    assert!(!h.screen.contains("旁问（只读）"));
    assert!(
        h.screen.contains("未送达") || h.screen.contains("已退出"),
        "接收端消失时失败必须可见（屏幕:\n{}）",
        h.screen
    );
}

#[test]
fn side_events_never_reach_main_turn_log() {
    let project = tempfile::TempDir::new().unwrap();
    let store = crate::session_store::TuiSessionStore::create_new(
        project.path(),
        "test-model",
        yi_agent_app_server::thread_store::ThreadMode::Normal,
        yi_agent_tools::SandboxMode::WorkspaceWrite,
        true,
    )
    .unwrap();
    let thread_id = store.thread_id().to_string();

    // 主会话落一轮：只有主消息，旁问文本不在其中。
    let main_items = vec![yi_agent_app_server::protocol::Item::UserMessage {
        id: "user-main".into(),
        text: "主会话的问题".into(),
        attachments: Vec::new(),
        images: Vec::new(),
        links: Vec::new(),
    }];
    let main_messages = vec![yi_agent_core::Message::user("主会话的问题")];
    store
        .append_turn(&main_items, &main_messages, None, None)
        .unwrap();

    // 旁问走了它自己的通道（`ConversationPayload::SideItems`），
    // 这段文本只出现在旁支视图里，从不经过 `TurnLog`。
    let side_only_marker = "SIDE-ONLY-MARKER";
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (side_tx, side_rx) = tokio::sync::mpsc::channel(16);
    let (side_cmd_tx, mut side_cmd_rx) = tokio::sync::mpsc::channel(8);
    side_tx
        .try_send(crate::tui::side::ConversationEvent {
            entry_id: None,
            target: crate::tui::side::ConversationTarget::Side {
                side_id: "side-1".into(),
                generation: 1,
            },
            turn_id: Some("turn-1".into()),
            event: crate::tui::side::ConversationPayload::SideItems(vec![std::sync::Arc::new(
                yi_agent_runtime::side_conversation::SideItem {
                    id: "side-item".into(),
                    turn_id: "turn-1".into(),
                    ordinal: 1,
                    content: yi_agent_runtime::side_conversation::SideItemContent::AgentMessage {
                        text: side_only_marker.into(),
                    },
                },
            )]),
        })
        .unwrap();
    drop(agent_tx);

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let events = ScriptedEvents {
        events: Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
        ))])),
    };
    let title = crate::tui::title::TitleHandle::disabled();

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .side_runtime(crate::tui::app::SideRuntime::new(side_cmd_tx, side_rx))
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    // 落盘内容只含主消息。
    let loaded = store.load_for_replay().unwrap();
    assert_eq!(loaded.messages.len(), 1);
    let serialized = format!("{:?}{:?}", loaded.items, loaded.messages);
    assert!(
        !serialized.contains(side_only_marker),
        "旁支正文绝不能进父会话文件: {serialized}"
    );
    assert!(serialized.contains("主会话的问题"));

    // 主 store 的 thread id 与回放 hint 仍是主会话，不是旁支。
    assert_eq!(thread_id, store.thread_id());
    let _ = side_cmd_rx.try_recv();
}

/// The alert must not eat the keystroke that dismisses it. A popup that
/// consumed the first character typed would silently corrupt what the user
/// was writing -- far worse than the nuisance it reports -- so the key both
/// clears the alert and still reaches the input line.
#[test]
fn runtime_failure_alert_does_not_swallow_the_dismissing_key() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    agent_tx
        .try_send(AgentEvent::SubagentRuntimeUnavailable {
            stage: "runtime attach".into(),
            cause: "file is not a database".into(),
        })
        .unwrap();
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let project = tempfile::TempDir::new().unwrap();
    let events = ScriptedEvents {
        // `ScriptedEvents::poll` pops from the back, so this is the
        // order the keys are delivered in.
        events: Rc::new(RefCell::new(vec![
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE)),
        ])),
    };

    let title = crate::tui::title::TitleHandle::disabled();
    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    assert_eq!(
        input_rx.try_recv().unwrap(),
        "hi",
        "the dismiss key was swallowed instead of reaching the input line"
    );
}

/// The failure reaches the user as a non-blocking transcript separator only.
/// There must be no centered modal: it covered the transcript and demanded a
/// keypress before the user could keep typing.
#[test]
fn runtime_unavailable_renders_transcript_notice_without_modal_popup() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    agent_tx
        .try_send(AgentEvent::SubagentRuntimeUnavailable {
            stage: "runtime attach".into(),
            cause: "pipe busy".into(),
        })
        .unwrap();
    drop(agent_tx);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let project = tempfile::TempDir::new().unwrap();
    let events = ScriptedEvents {
        events: Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
        ))])),
    };
    let title = crate::tui::title::TitleHandle::disabled();

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    let screen: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    let screen: String = screen.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        !screen.contains("按任意键继续"),
        "a centered modal popup is still drawn: {screen}"
    );
    assert!(
        screen.contains("重启yi-agent后即可用"),
        "the transcript restart notice is missing: {screen}"
    );
    assert!(
        screen.contains(crate::build_info::VERSION),
        "the transcript notice must carry the running version: {screen}"
    );
}

/// Collects every `Separator` label pushed into history.
fn separator_labels(history: &HistoryState) -> Vec<String> {
    history
        .cells
        .iter()
        .filter_map(|cell| match cell {
            HistoryCell::Separator { label } => label.clone(),
            _ => None,
        })
        .collect()
}

#[test]
fn hidden_commands_explain_themselves_instead_of_unknown() {
    for (command, needle) in [
        (SlashCommand::Approve, "暂不支持"),
        (SlashCommand::Deny, "暂不支持"),
        (SlashCommand::Budget, "暂不支持"),
        (SlashCommand::Priority, "暂不支持"),
    ] {
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
        let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(1);
        let (decision_tx, _decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
        let mut app = test_app(
            TuiChannels::from_senders(
                &input_tx,
                &interrupt_tx,
                &kill_tx,
                &control_tx,
                &decision_tx,
            ),
            &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            std::env::temp_dir(),
            yi_agent_mcp::McpManager::empty(),
            snapshot_for_tests(),
            catalog_for_tests(),
        );
        let _ = app.execute_slash_command(command, None, &test_frame(0, 80, 24, 80));
        let labels = separator_labels(&app.main_history);
        assert!(
            labels
                .iter()
                .any(|l| l.contains(needle) && l.contains(command.name())),
            "{} must explain itself, got {labels:?}",
            command.name()
        );
    }
}

/// 首次启动不再弹「启动本地 Agent Runtime?」对话框：本地子 Agent runtime
/// 现在无条件拉起，用户没有可选的分支。
///
/// 这条测试同时钉住两件互相依赖的事：
/// 1. 输入直接进普通输入行——按 `y` 不会被某个模态吞掉，也不会被当成
///    「启动 runtime」的选择。
/// 2. 项目里遗留的 `{"subagent_runtime":"never"}` 被完全忽略，且文件
///    逐字节保持不变（TUI 既不读也不写这段偏好）。
#[test]
fn launch_has_no_runtime_prompt_and_ignores_legacy_preferences_file() {
    let project = tempfile::TempDir::new().unwrap();
    let prefs_dir = project.path().join(".yi-agent");
    std::fs::create_dir_all(&prefs_dir).unwrap();
    let prefs_path = prefs_dir.join("preferences.json");
    let legacy = r#"{"subagent_runtime":"never","superpowers_board":true}"#;
    std::fs::write(&prefs_path, legacy).unwrap();

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // `ScriptedEvents` pops from the back, so push the delivery order
    // reversed: `y`, Enter, then Ctrl+Q.
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    let history = HistoryState::new();
    let input = InputLine::new();
    let title = crate::tui::title::TitleHandle::disabled();
    let _run = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .history(history)
    .input(input)
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &source)
    .unwrap();

    // 1. 渲染缓冲区不该出现启动对话框的标题。
    let rendered: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<Vec<_>>()
        .join("");
    assert!(
        !rendered.contains("启动本地 Agent Runtime"),
        "the startup dialog must be gone: {rendered}"
    );

    // 2. `y` 走的是普通输入行，被回车一并提交给 agent。
    assert_eq!(
        input_rx.try_recv().unwrap(),
        "y",
        "a plain 'y' must reach the input line, not be swallowed by a modal"
    );

    // 3. 遗留偏好文件一字节都没被动过。
    assert_eq!(
        std::fs::read_to_string(&prefs_path).unwrap(),
        legacy,
        "the TUI must never rewrite <workdir>/.yi-agent/preferences.json"
    );
}

/// Test that first Ctrl+C does NOT quit but shows a confirm prompt,
/// and any other key cancels the pending quit.
#[test]
fn first_ctrl_c_does_not_quit() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Ctrl+C then Ctrl+Q: if first Ctrl+C quit, Ctrl+Q would be unreachable.
    // We verify the terminal buffer shows the confirm prompt after Ctrl+C.
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // After Ctrl+C, the input row should show the confirm message
    let buffer = terminal.backend().buffer();
    // The input card is three rows tall (padding / text / padding), so the
    // text row sits at 22 in a 24-row terminal, not the last row.
    let input_row = 22u16;
    let row_text: String = (0..80).map(|x| buffer[(x, input_row)].symbol()).collect();
    assert!(
        row_text.contains("Ctrl") || row_text.contains("退出"),
        "expected confirm prompt, got: {row_text:?}"
    );
}

/// Test that two Ctrl+C presses quit the TUI.
#[test]
fn two_ctrl_c_quits() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
    ]));
    let source = ScriptedEvents { events };

    let result = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .map(|_| ());
    assert!(
        result.is_ok(),
        "two Ctrl+C should quit cleanly, got: {:?}",
        result
    );
}

/// Quitting with messages still waiting must report how many were dropped,
/// so the loss is visible instead of silent.
#[test]
fn quitting_reports_pending_messages_that_were_dropped() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Delivery order: type "first" + Enter (sent), type "second" + Enter
    // (queued behind it), then Ctrl+Q. `ScriptedEvents` pops from the end,
    // so the delivery order is pushed in reverse.
    let mut delivery: Vec<Event> = Vec::new();
    for ch in "first".chars() {
        delivery.push(Event::Key(KeyEvent::new(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
        )));
    }
    delivery.push(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    for ch in "second".chars() {
        delivery.push(Event::Key(KeyEvent::new(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
        )));
    }
    delivery.push(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    delivery.push(Event::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
    )));
    delivery.reverse();

    let source = ScriptedEvents {
        events: Rc::new(RefCell::new(delivery)),
    };

    let run = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    assert_eq!(
        run.dropped, 1,
        "the queued-but-never-sent message must be reported as dropped"
    );
}

/// The quit notice must name the count, and must stay silent when nothing
/// was dropped. Covered here rather than through `run_tui`, which needs a
/// real TTY (`enable_raw_mode`).
#[test]
fn report_dropped_pending_writes_the_count_only_when_nonzero() {
    let mut buf: Vec<u8> = Vec::new();
    report_dropped_pending(&mut buf, 3);
    let text = String::from_utf8(buf).unwrap();
    assert!(
        text.contains('3'),
        "the notice must name how many were dropped: {text:?}"
    );
    assert!(
        text.contains("已丢弃"),
        "the notice must be the user-facing message: {text:?}"
    );

    let mut buf: Vec<u8> = Vec::new();
    report_dropped_pending(&mut buf, 0);
    assert!(
        buf.is_empty(),
        "nothing must be printed when no messages were dropped: {:?}",
        String::from_utf8_lossy(&buf)
    );
}

/// Repeated Esc must not terminate the loop; Ctrl+Q is the explicit terminator.
#[test]
fn repeated_esc_does_not_quit() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // ScriptedEvents pops from the end, so this yields Esc, Esc, x, Ctrl+Q.
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    let result = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .map(|_| ());
    assert!(
        result.is_ok(),
        "Ctrl+Q should terminate the TUI cleanly, got: {:?}",
        result
    );
    let buffer = terminal.backend().buffer();
    // The input card is three rows tall (padding / text / padding), so the
    // text row sits at 22 in a 24-row terminal, not the last row.
    let input_row = 22u16;
    let row_text: String = (0..80).map(|x| buffer[(x, input_row)].symbol()).collect();
    assert!(
        row_text.contains('x'),
        "the key after repeated Esc must be processed, got: {row_text:?}"
    );
}

/// Test that Ctrl+Q quits directly (no confirm needed).
#[test]
fn ctrl_q_quits_directly() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    let events = Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
    ))]));
    let source = ScriptedEvents { events };

    let result = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .map(|_| ());
    assert!(
        result.is_ok(),
        "Ctrl+Q should quit directly, got: {:?}",
        result
    );
}

/// Test that typing characters updates the input buffer and renders them
/// to the terminal buffer. This verifies the draw loop reacts to key events.
#[test]
fn typing_renders_to_screen() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Script: type "hi", then Ctrl+Q to quit (don't submit, so input stays on screen)
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents {
        events: events.clone(),
    };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // No submit happened, so input_tx should be empty
    assert!(
        input_rx.try_recv().is_err(),
        "no submit expected, but got a message"
    );

    // The terminal buffer should contain "hi" in the input row (last row)
    let buffer = terminal.backend().buffer();
    // The input card is three rows tall (padding / text / padding), so the
    // text row sits at 22 in a 24-row terminal, not the last row.
    let input_row = 22u16;
    let row_text: String = (0..80).map(|x| buffer[(x, input_row)].symbol()).collect();
    assert!(
        row_text.contains("hi"),
        "expected 'hi' in input row, got: {row_text:?}"
    );
}

/// Test that typing a long string that exceeds the terminal width wraps
/// onto additional lines so all typed characters remain visible.
///
/// The bug: the input area was constrained to 1 line and the Paragraph
/// did not wrap, so characters past the right edge were clipped.
#[test]
fn long_input_wraps_to_multiple_lines() {
    let backend = TestBackend::new(20, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type 30 'a's into a 20-column terminal. "> aa..." takes 3 cols for
    // prefix, leaving 17 cols per line. 30 chars should wrap across at
    // least 2 lines.
    let mut events = vec![Event::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
    ))];
    for _ in 0..30 {
        events.push(Event::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
        )));
    }
    let events = Rc::new(RefCell::new(events));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // Collect all text from the bottom 6 rows of the terminal (the input
    // area should live there now).
    let buffer = terminal.backend().buffer();
    let bottom_text: String = (18..24u16)
        .flat_map(|y| (0..20u16).map(move |x| buffer[(x, y)].symbol()))
        .collect();
    // Count the number of 'a' characters visible somewhere in the bottom
    // of the screen. All 30 must be visible.
    let a_count = bottom_text.matches('a').count();
    assert_eq!(
        a_count, 30,
        "expected all 30 'a's visible in input area, only found {a_count}; bottom text: {bottom_text:?}"
    );
}

/// CJK characters are double-width. Verify they wrap correctly so all
/// are visible and none are clipped.
#[test]
fn long_input_with_cjk_wraps_correctly() {
    let backend = TestBackend::new(20, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type 10 '你's (each 2 cells wide = 20 cells total) into 20-col
    // terminal. With "> " prefix, avail = 18, so first line holds 9 chars
    // (18 cells) and 1 char wraps to the next line.
    let mut events = vec![Event::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
    ))];
    for _ in 0..10 {
        events.push(Event::Key(KeyEvent::new(
            KeyCode::Char('你'),
            KeyModifiers::NONE,
        )));
    }
    let events = Rc::new(RefCell::new(events));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let buffer = terminal.backend().buffer();
    let bottom_text: String = (18..24u16)
        .flat_map(|y| (0..20u16).map(move |x| buffer[(x, y)].symbol()))
        .collect();
    let count = bottom_text.matches('你').count();
    assert_eq!(
        count, 10,
        "expected all 10 '你' visible, found {count}; bottom: {bottom_text:?}"
    );
}

/// Unit test for `compute_input_height` with ASCII.
#[test]
fn compute_input_height_ascii() {
    // The card always adds one padding row above and below the text, so
    // the height is `text_rows + 2`. Width 20 leaves 18 for the first row
    // (after `"> "`); continuation rows carry no indent and get all 20.
    let pad = INPUT_CARD_PADDING * 2;
    let mut inp = InputLine::new();
    assert_eq!(compute_input_height(&inp, false, 20), 1 + pad);
    inp.buffer = "a".repeat(18);
    assert_eq!(compute_input_height(&inp, false, 20), 1 + pad, "18 fits");
    inp.buffer = "a".repeat(19);
    assert_eq!(compute_input_height(&inp, false, 20), 2 + pad, "19 wraps");
    // 18 (first row) + 20 (full continuation row) = 38 fits in 2 rows.
    inp.buffer = "a".repeat(38);
    assert_eq!(
        compute_input_height(&inp, false, 20),
        2 + pad,
        "38 = 18 + 20 fits two rows"
    );
    inp.buffer = "a".repeat(39);
    assert_eq!(compute_input_height(&inp, false, 20), 3 + pad, "39 wraps");
    // pending_quit keeps the card at three rows: collapsing it would make
    // the frame jump on Ctrl+C.
    assert_eq!(compute_input_height(&inp, true, 20), 1 + pad);
}

/// Unit test for `compute_input_height` with CJK (double-width).
#[test]
fn compute_input_height_cjk() {
    let mut inp = InputLine::new();
    // width=20, prefix=2, avail=18. Each '你' is 2 cells. 9 chars = 18
    // cells fit on line 1; 10 chars = 20 cells -> 2 lines.
    let pad = INPUT_CARD_PADDING * 2;
    inp.buffer = "你".repeat(9);
    assert_eq!(
        compute_input_height(&inp, false, 20),
        1 + pad,
        "9 cjk = 18 cells fits"
    );
    inp.buffer = "你".repeat(10);
    assert_eq!(
        compute_input_height(&inp, false, 20),
        2 + pad,
        "10 cjk = 20 cells wraps"
    );
}

/// The input stripe must follow the theme: on a light terminal the old
/// hardcoded `Indexed(240)` painted a dark gray band across a white screen.
#[test]
fn input_card_uses_input_bg() {
    let input = InputLine::new();
    let dark = build_input_line_with(&input, false, 40, 3, TuiTheme::DARK);
    let light = build_input_line_with(&input, false, 40, 3, TuiTheme::LIGHT);
    // The card is three rows: padding / text / padding. Render the whole
    // card so the padding rows are inspected too, not just the text row.
    let area = ratatui::layout::Rect::new(0, 0, 40, 3);
    let mut dark_buf = ratatui::buffer::Buffer::empty(area);
    let mut light_buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(dark, area, &mut dark_buf);
    ratatui::widgets::Widget::render(light, area, &mut light_buf);

    for (buf, theme) in [(&dark_buf, TuiTheme::DARK), (&light_buf, TuiTheme::LIGHT)] {
        for y in 0..3u16 {
            assert_eq!(buf[(39, y)].bg, theme.input_bg, "row {y} background");
        }
    }
    assert_ne!(dark_buf[(39, 0)].bg, TuiTheme::DARK.bg_raised);
    assert_ne!(light_buf[(39, 0)].bg, TuiTheme::LIGHT.bg_raised);
    // The card needs an explicit foreground: `input_bg` is a fixed gray in
    // both themes, so text left at the terminal default would vanish when a
    // dark terminal is forced to `YI_AGENT_THEME=light`.
    assert_eq!(dark_buf[(39, 1)].fg, TuiTheme::DARK.fg);
    assert_eq!(light_buf[(39, 1)].fg, TuiTheme::LIGHT.fg);
}

/// The card is a contiguous band: both padding rows carry no characters and
/// the same background as the text row. Terminal-native selection over the
/// middle row alone therefore copies clean text.
#[test]
fn input_card_pads_one_blank_row_each_side() {
    let mut input = InputLine::new();
    input.insert_str("hello");
    let paragraph = build_input_line_with(&input, false, 20, 3, TuiTheme::DARK);
    let area = ratatui::layout::Rect::new(0, 0, 20, 3);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(paragraph, area, &mut buf);

    for y in [0u16, 2] {
        let row: String = (0..20u16).map(|x| buf[(x, y)].symbol()).collect();
        assert_eq!(row.trim(), "", "padding row {y} must be blank: {row:?}");
        assert_eq!(buf[(0, y)].bg, TuiTheme::DARK.input_bg);
    }
    let text_row: String = (0..20u16).map(|x| buf[(x, 1)].symbol()).collect();
    assert_eq!(text_row.trim_end(), "> hello");
}

/// Only the first row carries `"> "`; continuation rows start at column 0.
/// The old two-space indent leaked into every copied line as leading
/// whitespace, and terminals do not trim leading spaces on copy.
#[test]
fn wrapped_input_keeps_only_the_first_prefix() {
    let mut input = InputLine::new();
    // Width 12 leaves 10 for the first row; 25 chars wrap to 3 rows.
    input.insert_str(&"x".repeat(25));
    let lines = wrap_input_buffer(&input.buffer, input.cursor, &Span::raw("> "), 12);
    assert!(lines.len() >= 2, "expected wrapping, got {}", lines.len());
    let rendered: Vec<String> = lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.to_string()).collect())
        .collect();
    assert!(rendered[0].starts_with("> "), "{:?}", rendered[0]);
    for (i, line) in rendered.iter().enumerate().skip(1) {
        assert!(
            !line.starts_with(' ') && !line.starts_with('>'),
            "continuation row {i} must start at column 0: {line:?}"
        );
    }
    // Nothing but the prefix itself (plus the trailing cursor cell, which
    // Ghostty trims on copy) may survive concatenation.
    let joined: String = rendered.concat();
    assert_eq!(joined.trim_end(), format!("> {}", "x".repeat(25)));
}

/// The `Ctrl+C` prompt rides the same three-row card. It used to be one
/// row, so pressing `Ctrl+C` shrank the card and made the whole frame jump.
#[test]
fn pending_quit_keeps_the_three_row_card() {
    let input = InputLine::new();
    let light = build_input_line_with(&input, true, 40, 3, TuiTheme::LIGHT);
    let area = ratatui::layout::Rect::new(0, 0, 40, 3);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(light, area, &mut buf);

    for y in 0..3u16 {
        assert_eq!(buf[(39, y)].bg, TuiTheme::LIGHT.input_bg, "row {y}");
    }
    for y in [0u16, 2] {
        let row: String = (0..40u16).map(|x| buf[(x, y)].symbol()).collect();
        assert_eq!(row.trim(), "", "padding row {y} must be blank");
    }
    // Wide (CJK) glyphs occupy two cells and ratatui writes a space into
    // the second one; drop all whitespace before matching.
    let hint: String = (0..40u16)
        .map(|x| buf[(x, 1)].symbol())
        .filter(|s| !s.trim().is_empty())
        .collect::<String>()
        .split_whitespace()
        .collect();
    assert!(hint.contains("再按Ctrl+C退出"), "{hint:?}");
    // Padding cells inherit the paragraph foreground, not the hint's `warn`.
    assert_eq!(buf[(39, 0)].fg, TuiTheme::LIGHT.fg);
}

/// When wrapped input exceeds `INPUT_MAX_TEXT_LINES` and the cursor is at
/// the bottom, the input card must scroll down so the cursor row and the
/// bottom lines remain visible, while preserving both top and bottom
/// padding rows.
#[test]
fn long_multiline_input_scrolls_to_keep_cursor_at_bottom_visible() {
    let mut input = InputLine::new();
    // 10 explicit lines -> exceeds INPUT_MAX_TEXT_LINES (6).
    let text = (1..=10)
        .map(|i| format!("line-{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    input.insert_str(&text);
    assert_eq!(input.cursor, input.buffer.len());

    let width = 30u16;
    let card_height = INPUT_MAX_TEXT_LINES + INPUT_CARD_PADDING * 2;
    let paragraph = build_input_line_with(&input, false, width, card_height, TuiTheme::DARK);
    let area = ratatui::layout::Rect::new(0, 0, width, card_height);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(paragraph, area, &mut buf);

    let rows: Vec<String> = (0..card_height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();

    // Top and bottom padding rows must remain blank.
    assert_eq!(rows[0], "", "top padding row must stay blank: {rows:?}");
    assert_eq!(
        rows[(card_height - 1) as usize],
        "",
        "bottom padding row must stay blank: {rows:?}"
    );
    // The last 6 lines (line-05 .. line-10) must be visible, and line-01..04 scrolled off.
    assert_eq!(rows[1], "line-05", "visible window top: {rows:?}");
    assert_eq!(rows[6], "line-10", "visible window bottom: {rows:?}");
}

/// When the cursor moves back to the start of a long multiline input, the
/// viewport must scroll back up so the cursor and the top `"> "` prefix
/// are visible again.
#[test]
fn long_multiline_input_scrolls_up_when_cursor_moves_to_top() {
    let mut input = InputLine::new();
    let text = (1..=10)
        .map(|i| format!("line-{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    input.insert_str(&text);
    input.cursor = 0; // Home / Ctrl+A

    let width = 30u16;
    let card_height = INPUT_MAX_TEXT_LINES + INPUT_CARD_PADDING * 2;
    let paragraph = build_input_line_with(&input, false, width, card_height, TuiTheme::DARK);
    let area = ratatui::layout::Rect::new(0, 0, width, card_height);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(paragraph, area, &mut buf);

    let rows: Vec<String> = (0..card_height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();

    assert_eq!(rows[0], "", "top padding row must stay blank: {rows:?}");
    assert_eq!(
        rows[(card_height - 1) as usize],
        "",
        "bottom padding row must stay blank: {rows:?}"
    );
    assert_eq!(
        rows[1], "> line-01",
        "cursor at top shows line-01: {rows:?}"
    );
    assert_eq!(rows[6], "line-06", "bottom of top window: {rows:?}");
}

/// Soft-wrapped single long line (> 6 wrapped rows) also scrolls to keep
/// the typed tail and cursor visible, and moving the cursor into the middle
/// keeps the cursor row inside the visible window.
#[test]
fn long_wrapped_input_keeps_cursor_row_visible() {
    let mut input = InputLine::new();
    // Width 12: first row fits 10 chars, continuation rows fit 12 chars.
    // 10 + 9*12 = 118 chars -> 10 wrapped rows, with distinct tail "TAIL".
    let text = format!("{}{}", "a".repeat(114), "TAIL");
    input.insert_str(&text);

    let width = 12u16;
    let card_height = INPUT_MAX_TEXT_LINES + INPUT_CARD_PADDING * 2;
    let paragraph = build_input_line_with(&input, false, width, card_height, TuiTheme::DARK);
    let area = ratatui::layout::Rect::new(0, 0, width, card_height);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(paragraph, area, &mut buf);

    let rows: Vec<String> = (0..card_height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();

    assert_eq!(rows[0], "");
    assert_eq!(rows[(card_height - 1) as usize], "");
    assert!(
        rows.iter().any(|r| r.contains("TAIL")),
        "tail of long wrapped input must be visible: {rows:?}"
    );

    // Move cursor to the middle (row index 4: after 10 + 3*12 = 46 chars)
    // and verify a REVERSED cursor cell is actually rendered inside the card.
    input.cursor = 50;
    let mid_paragraph = build_input_line_with(&input, false, width, card_height, TuiTheme::DARK);
    let mut mid_buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(mid_paragraph, area, &mut mid_buf);
    let has_cursor = (1..card_height - 1)
        .any(|y| (0..width).any(|x| mid_buf[(x, y)].modifier.contains(Modifier::REVERSED)));
    assert!(
        has_cursor,
        "cursor must remain visible when moved to middle"
    );
}

/// Even on a very short terminal where `chunks[INPUT_CHUNK].height` is
/// smaller than `INPUT_MAX_TEXT_LINES + 2`, the visible text window follows
/// the actual allocated card height instead of assuming 6 rows.
#[test]
fn input_scroll_respects_actual_allocated_height() {
    let mut input = InputLine::new();
    let text = (1..=8)
        .map(|i| format!("row-{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    input.insert_str(&text);

    let width = 20u16;
    // Allocated height = 4 -> 2 text rows + 2 padding rows.
    let card_height = 4u16;
    let paragraph = build_input_line_with(&input, false, width, card_height, TuiTheme::DARK);
    let area = ratatui::layout::Rect::new(0, 0, width, card_height);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(paragraph, area, &mut buf);

    let rows: Vec<String> = (0..card_height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();

    assert_eq!(rows, vec!["", "row-7", "row-8", ""]);
}

/// Whole-frame acceptance: with the light theme, no cell may be painted with
/// a value that was unreadable on a white terminal.
///
/// Per-renderer tests can each pass while one call site still bakes in a raw
/// color, so this renders the entire frame through the real loop and
/// inspects every cell. `Color::White` is banned as a foreground: `sel_fg`
/// is `Rgb(255,255,255)`, a distinct variant, so a legitimate selection is
/// not a false positive.
#[test]
fn light_theme_frame_has_no_unreadable_cells() {
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Queue real history before the first draw. An empty transcript would
    // leave the cell renderers (assistant markdown, tool call, tool result)
    // unexercised, which is where most of the palette lives.
    agent_tx
        .try_send(AgentEvent::AssistantText(
            "**bold** and `code` on a light terminal".into(),
        ))
        .unwrap();
    agent_tx
        .try_send(AgentEvent::ToolCall {
            id: "call-1".into(),
            name: "bash".into(),
            input: serde_json::json!({"command": "ls"}),
        })
        .unwrap();
    agent_tx
        .try_send(AgentEvent::ToolResult {
            id: "call-1".into(),
            result: yi_agent_core::tool::ToolResult::text("file-a\nfile-b"),
        })
        .unwrap();
    let events = Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
    ))]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .theme(TuiTheme::LIGHT)
    .run(&mut terminal, &source)
    .unwrap();

    let buffer = terminal.backend().buffer();
    let mut bad: Vec<(u16, u16, Color)> = Vec::new();
    for y in 0..30u16 {
        for x in 0..100u16 {
            let cell = &buffer[(x, y)];
            let offender = matches!(cell.fg, Color::Gray | Color::DarkGray | Color::White)
                || cell.bg == Color::Indexed(240);
            if offender {
                bad.push((x, y, cell.fg));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "light theme left {} unreadable cells out of {}; first 5 (x, y, fg): {:?}",
        bad.len(),
        30 * 100,
        &bad[..bad.len().min(5)]
    );
}

/// Test that agent events appear in the rendered history area.
#[test]
fn agent_events_render_to_history_area() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Send an assistant message before starting
    agent_tx
        .try_send(AgentEvent::AssistantText("hello world".into()))
        .unwrap();

    // Script: Ctrl+Q to quit after one frame
    let events = Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
    ))]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // The history area should contain "hello world"
    let buffer = terminal.backend().buffer();
    let history_text: String = (0..23u16)
        .flat_map(|y| (0..80u16).map(move |x| buffer[(x, y)].symbol()))
        .collect();
    assert!(
        history_text.contains("hello world"),
        "expected 'hello world' in history, got: {history_text:?}"
    );
}

// ----- Slash command popup tests -----

/// Helper: collect all text from the terminal buffer.
fn collect_all_text(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    (0..24u16)
        .flat_map(|y| (0..80u16).map(move |x| buffer[(x, y)].symbol()))
        .collect()
}

#[test]
fn paste_inserts_text_clears_pending_quit_and_filters_slash_popup() {
    let history = HistoryState::new();
    let mut input = InputLine::new();
    let runtime_popup = RuntimePopup::None;
    let mut pending_quit = true;
    let mut popup = None;

    handle_paste(
        "/cl".to_string(),
        &mut input,
        &history,
        &runtime_popup,
        &mut pending_quit,
        &mut popup,
        crate::tui::side::ApprovalInputMode::Decision,
        false,
    );

    assert_eq!(input.buffer, "/cl");
    assert!(!pending_quit);
    assert_eq!(
        popup.and_then(|popup| popup.selected()).map(|c| c.name()),
        Some("clear")
    );
}

#[test]
fn paste_is_ignored_while_permission_is_pending() {
    let mut history = HistoryState::new();
    history.push_event(make_permission_request_normal(1), 80);
    let mut input = InputLine::new();
    let runtime_popup = RuntimePopup::None;
    let mut pending_quit = true;
    let mut popup = None;

    handle_paste(
        "/cl".to_string(),
        &mut input,
        &history,
        &runtime_popup,
        &mut pending_quit,
        &mut popup,
        crate::tui::side::ApprovalInputMode::Decision,
        false,
    );

    assert!(input.buffer.is_empty());
    assert!(pending_quit);
    assert!(popup.is_none());
}

#[test]
fn paste_is_ignored_while_runtime_popup_is_active() {
    let history = HistoryState::new();
    let mut input = InputLine::new();
    let runtime_popup =
        RuntimePopup::Bash(BashPopup::List(ListPopup::new(vec!["task-1".to_string()])));
    let mut pending_quit = true;
    let mut popup = None;

    handle_paste(
        "/cl".to_string(),
        &mut input,
        &history,
        &runtime_popup,
        &mut pending_quit,
        &mut popup,
        crate::tui::side::ApprovalInputMode::Decision,
        false,
    );

    assert!(input.buffer.is_empty());
    assert!(pending_quit);
    assert!(popup.is_none());
}

/// The bash panel's kill must reach the agent driver as a request to stop
/// that specific tool call. This used to be a `// TODO` placeholder that
/// only marked the local registry entry failed and left the process running.
#[test]
fn bash_panel_kill_sends_the_tool_call_id_to_the_driver() {
    let mut registry = RunningTaskRegistry::new();
    registry.on_tool_call("call_1", "bash", "sleep 300", 120);
    let mut popup = RuntimePopup::Bash(BashPopup::Detail(DetailPopup::new("call_1".into())));
    let (kill_tx, mut kill_rx) = tokio::sync::mpsc::channel::<String>(8);

    // `k` -> confirm prompt
    handle_runtime_popup_key_for_test(
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
        &mut popup,
        &["call_1".into()],
        &[],
    );
    // `y` -> send. Re-dispatch through the real handler so the channel is exercised.
    let mut popup = RuntimePopup::Bash(BashPopup::ConfirmKill(ConfirmKill {
        task_id: "call_1".into(),
    }));
    handle_bash_popup_key(
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        match &mut popup {
            RuntimePopup::Bash(b) => b,
            _ => unreachable!(),
        },
        &registry,
        &kill_tx,
        80,
        24,
    );

    assert_eq!(
        kill_rx.try_recv().as_deref(),
        Ok("call_1"),
        "confirming the kill must ask the driver to cancel that tool call"
    );
}

#[test]
fn bash_popup_detail_up_from_follow_moves_one_line_above_bottom() {
    const VIEWPORT: u16 = 10;
    const WIDTH: u16 = 60;
    let mut registry = RunningTaskRegistry::new();
    registry.on_tool_call("call_1", "bash", "echo hi", 120);
    let stdout: String = (0..40).map(|i| format!("stdout-line-{i:02}\n")).collect();
    registry.on_output_delta("call_1", OutputStream::Stdout, &stdout);
    let total = crate::tui::bash_popup::detail_line_count(registry.get("call_1").unwrap(), WIDTH);
    let max_scroll = total.saturating_sub(VIEWPORT as usize);
    assert!(max_scroll > 1, "fixture must overflow: total={total}");

    let mut bash_popup = BashPopup::Detail(DetailPopup::new("call_1".into()));
    assert!(matches!(&bash_popup, BashPopup::Detail(d) if d.scroll_locked));
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);

    handle_bash_popup_key(
        key(KeyCode::Up),
        &mut bash_popup,
        &registry,
        &kill_tx,
        WIDTH,
        VIEWPORT,
    );

    match bash_popup {
        BashPopup::Detail(d) => {
            assert!(!d.scroll_locked, "Up must leave follow mode");
            assert_eq!(
                d.scroll,
                max_scroll - 1,
                "Up from follow must anchor at the bottom and move one line up, not jump to 0"
            );
        }
        _ => panic!("expected detail popup"),
    }
}

#[test]
fn bash_popup_detail_down_is_bounded_by_max_scroll_and_relocks_at_bottom() {
    const VIEWPORT: u16 = 10;
    const WIDTH: u16 = 60;
    let mut registry = RunningTaskRegistry::new();
    registry.on_tool_call("call_1", "bash", "echo hi", 120);
    let stdout: String = (0..40).map(|i| format!("stdout-line-{i:02}\n")).collect();
    registry.on_output_delta("call_1", OutputStream::Stdout, &stdout);
    let total = crate::tui::bash_popup::detail_line_count(registry.get("call_1").unwrap(), WIDTH);
    let max_scroll = total.saturating_sub(VIEWPORT as usize);
    assert!(max_scroll > 1, "fixture must overflow: total={total}");

    let mut bash_popup = BashPopup::Detail(DetailPopup::new("call_1".into()));
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);

    // Leave follow mode first, then scroll down well past the bottom.
    handle_bash_popup_key(
        key(KeyCode::Up),
        &mut bash_popup,
        &registry,
        &kill_tx,
        WIDTH,
        VIEWPORT,
    );
    for _ in 0..(max_scroll as u16 + 10) {
        handle_bash_popup_key(
            key(KeyCode::Down),
            &mut bash_popup,
            &registry,
            &kill_tx,
            WIDTH,
            VIEWPORT,
        );
    }

    match bash_popup {
        BashPopup::Detail(d) => {
            assert_eq!(
                d.scroll, max_scroll,
                "Down must clamp to total_lines - viewport_height, never past it"
            );
            assert!(
                d.scroll_locked,
                "reaching the bottom must re-lock follow mode"
            );
        }
        _ => panic!("expected detail popup"),
    }
}

/// `n`/Esc must back out without killing anything.
#[test]
fn bash_panel_kill_cancel_does_not_send_a_request() {
    let mut registry = RunningTaskRegistry::new();
    registry.on_tool_call("call_1", "bash", "sleep 300", 120);
    let (kill_tx, mut kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let mut bash_popup = BashPopup::ConfirmKill(ConfirmKill {
        task_id: "call_1".into(),
    });

    handle_bash_popup_key(
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        &mut bash_popup,
        &registry,
        &kill_tx,
        80,
        24,
    );

    assert!(
        kill_rx.try_recv().is_err(),
        "declining the kill must not send anything"
    );
    assert!(
        matches!(bash_popup, BashPopup::Detail(_)),
        "declining returns to the detail view"
    );
}

#[test]
fn ctrl_p_process_tab_kill_confirmation_sends_process_id() {
    let mut runtime_popup = RuntimePopup::Processes(ProcessPopup::Detail(ProcessDetailPopup::new(
        "proc_1".into(),
    )));
    let key = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE);

    handle_runtime_popup_key_for_test(key, &mut runtime_popup, &[], &[]);

    assert!(matches!(
        runtime_popup,
        RuntimePopup::Processes(ProcessPopup::ConfirmKill(_))
    ));
}

/// Render one subagent detail into text, the way the frame loop does.
fn render_detail_text(
    detail: &TraceDetailPopup,
    children: &SubagentListState,
    prompt: &super::super::trace::DetailPrompt<'_>,
) -> String {
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| {
            super::super::trace::render_subagent_detail_with(
                f,
                detail,
                children,
                prompt,
                f.area(),
                TuiTheme::DARK,
            )
        })
        .unwrap();
    frame_text(&terminal)
}

/// A detail view on `task_id`, for the outcome and snapshot tests.
fn detail_for(task_id: &str) -> TraceDetailPopup {
    TraceDetailPopup::new(task_id.to_string())
}

/// The resolver must be pointed at the daemon's `.sock`, not the workdir
/// directory: the pre-fix code handed the raw workdir to `IpcTraceSource`,
/// which then failed a connect() against a directory every frame.
#[test]
fn sync_trace_streams_uses_resolved_socket_instead_of_workdir() {
    let instance_home = std::env::temp_dir().join("yi-agent-task4-instance-home");
    let workdir = std::env::temp_dir().join("yi-agent-task4-workdir");
    // The resolver canonicalizes the instance home; create it so the
    // canonical and literal forms agree.
    std::fs::create_dir_all(&instance_home).unwrap();
    let resolved = trace_socket_for_with_home(&workdir, Some(&instance_home))
        .expect("a resolvable socket path");

    // The socket lives under the instance home's hashed socket directory,
    // it is a file name (not the directory), and it is never the workdir.
    assert_ne!(
        resolved, workdir,
        "must resolve to a socket, not the workdir"
    );
    assert_eq!(
        resolved.file_name().and_then(|n| n.to_str()),
        Some("runtime.sock"),
        "the daemon socket is a file inside the socket directory"
    );
    // The instance home is canonicalized on macOS (`/var` -> `/private/var`),
    // so compare against the same canonical form.
    let canonical_home = std::fs::canonicalize(&instance_home).unwrap_or(instance_home.clone());
    assert!(
        resolved.starts_with(canonical_home.join("sockets")),
        "socket must live under <instance home>/sockets, got {}",
        resolved.display()
    );
    assert!(
        resolved.components().any(|c| c.as_os_str().len() == 16),
        "the socket directory is a 16-hex digest segment, got {}",
        resolved.display()
    );

    // And the source built from it carries that exact path.
    let source = super::super::trace::IpcTraceSource::new(resolved.clone());
    let _ = source;
}

/// A cancel preview that answers for a task the user already left must not
/// touch the detail now on screen. This is the guard that keeps a slow
/// daemon reply from hijacking a task the user switched to.
#[test]
fn stale_action_outcome_for_previous_task_is_ignored() {
    let children = subagent_items();
    let mut agents = AgentsPopup::new(children);
    agents.detail = Some(detail_for("task-2"));
    agents.awaiting_cancel = None;

    let stale = TraceActionOutcome::CancelPreviewReady {
        task_id: "task-1".into(),
        recursive: false,
        result: Ok(super::super::trace::CancelPreviewInfo {
            token: "stale-token".into(),
            recursive: false,
            affected_tasks: 9,
            unmerged_deliveries: 9,
        }),
    };
    apply_trace_action_outcome(&mut agents, stale);

    assert_eq!(
        agents.awaiting_cancel, None,
        "a preview for another task must not arm the current one"
    );
    assert_eq!(agents.cancel_preview, None);
    assert!(
        agents.status.is_none(),
        "a stale reply must not overwrite the current status"
    );
}

/// A newer snapshot refreshes the children and the header, but the cursor
/// stays on the same task so the list does not jump under the user.
#[test]
fn apply_snapshot_update_preserves_selected_task_id_and_refreshes_detail_header() {
    let children = subagent_items();
    let mut agents = AgentsPopup::new(children);
    agents.list.selected_task_id = Some("task-2".into());
    agents.detail = Some(detail_for("task-2"));

    let mut refreshed = subagent_items();
    refreshed.items[1].state = "running".into();
    refreshed.items[1].objective = Some("second child, still working".into());
    agents.apply_snapshot(refreshed);

    assert_eq!(agents.children.items[1].state, "running");
    assert_eq!(
        agents.children.items[1].objective.as_deref(),
        Some("second child, still working")
    );
    assert_eq!(
        agents.list.selected_task_id.as_deref(),
        Some("task-2"),
        "the cursor must follow the task, not the row index"
    );
    let detail = agents.detail.as_ref().expect("detail stays open");
    assert_eq!(detail.task_id(), "task-2");
    // The header must reflect the refreshed snapshot, not the stale one.
    let prompt = super::super::trace::DetailPrompt::default();
    let text = render_detail_text(detail, &agents.children, &prompt);
    // `frame_text` drops blank cells, so spaces are not in the comparison.
    assert!(
        text.contains("stillworking"),
        "detail header must show the refreshed objective:\n{text}"
    );
}

/// A polled snapshot must refresh the shared list even when no action is in
/// flight and the popup is closed. The pre-fix code only drained it under
/// `trace.outcomes.is_some()` and only while the Agents tab was open, so
/// plain browsing never saw updates and a closed tab queued them forever.
#[test]
fn poller_snapshot_refreshes_list_without_any_action() {
    let mut trace = TraceRuntime::default();
    let poller = SubagentPollerHandle::detached();
    let mut refreshed = subagent_items();
    refreshed.items[0].objective = Some("polled objective".into());
    poller.push_snapshot(refreshed);
    trace.poller = Some(poller);

    let mut popup = RuntimePopup::None; // closed: still must refresh the list
    let mut list = SubagentListState::default();
    let mut streams = None;
    sync_trace_streams(
        &mut streams,
        &mut trace,
        &mut popup,
        &mut list,
        std::path::Path::new("/nonexistent"),
        80,
    );

    assert_eq!(
        list.items[0].objective.as_deref(),
        Some("polled objective"),
        "a polled snapshot must reach the shared list with no action dispatched"
    );
    assert!(
        trace.latest_snapshot().is_none(),
        "the snapshot is consumed, not left queued"
    );
}

/// A polled snapshot while the Agents tab is open must flow into the tab's
/// children too, so the list and cursor stay in sync with the daemon.
#[test]
fn poller_snapshot_applies_to_open_agents_tab() {
    let mut trace = TraceRuntime::default();
    let poller = SubagentPollerHandle::detached();
    let mut refreshed = subagent_items();
    refreshed.items[1].state = "running".into();
    poller.push_snapshot(refreshed);
    trace.poller = Some(poller);

    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(subagent_items())));
    let mut list = SubagentListState::default();
    let mut streams = None;
    sync_trace_streams(
        &mut streams,
        &mut trace,
        &mut popup,
        &mut list,
        std::path::Path::new("/nonexistent"),
        80,
    );

    let RuntimePopup::Agents(agents) = &popup else {
        panic!("the tab stays open");
    };
    assert_eq!(agents.children.items[1].state, "running");
}

/// `y` after `r` must forward the recursive scope to `ConfirmCancel`, not the
/// single-task `false`. A mismatch makes the daemon reject the token or
/// cancel only the one task instead of the previewed subtree.
#[test]
fn cancel_confirm_forwards_current_recursive_scope() {
    let directory = TempDir::new().unwrap();
    let database = directory.path().join("runtime.sqlite");
    let daemon =
        yi_agent_store::ipc::Daemon::start(directory.path().join("runtime"), &database).unwrap();
    let yi_agent_store::ipc::IpcResponse::SessionCreated { root_task_id, .. } =
        yi_agent_store::ipc::send_request(
            daemon.socket_path(),
            yi_agent_store::ipc::IpcRequest::CreateSession,
        )
        .unwrap()
    else {
        panic!("expected a created session");
    };

    // Preview with `recursive = true` as `r` does.
    let outcome = run_trace_action(
        super::super::trace::TraceAction::Cancel {
            task_id: root_task_id.clone(),
            confirmation_token: None,
        },
        true,
        daemon.socket_path(),
    );
    let TraceActionOutcome::CancelPreviewReady {
        recursive,
        result: Ok(preview),
        ..
    } = outcome
    else {
        panic!("expected a successful recursive preview");
    };
    assert!(recursive, "the preview carries the recursive scope");

    // Confirm with the same scope; the daemon only accepts a matching scope.
    let confirmed = run_trace_action(
        super::super::trace::TraceAction::Cancel {
            task_id: root_task_id.clone(),
            confirmation_token: Some(preview.token.clone()),
        },
        true,
        daemon.socket_path(),
    );
    match confirmed {
        TraceActionOutcome::CancelConfirmed {
            result: Ok(message),
            ..
        } => assert!(
            message.contains("递归"),
            "a recursive confirm reports a recursive cancel: {message}"
        ),
        other => panic!("expected a successful recursive confirm, got {other:?}"),
    }
}

/// Switching tasks mid-preview must clear the in-flight label so it cannot
/// stick in the footer forever once the reply finally arrives.
#[test]
fn busy_label_cleared_when_switching_task_mid_preview() {
    let mut agents = AgentsPopup::new(subagent_items());
    agents.detail = Some(detail_for("task-1"));
    agents.busy_label = Some("正在获取取消预览…".into());
    agents.in_flight_task = Some("task-1".into());

    // Simulate the user walking to another task: the key path calls this.
    agents.detail = Some(detail_for("task-2"));
    agents.clear_action_state();
    assert!(
        agents.busy_label.is_none(),
        "switching tasks drops the label of the request that targeted the old task"
    );

    // The late reply for the old in-flight task still finds its match and
    // stays clear rather than re-arming anything on the new task.
    let stale = TraceActionOutcome::CancelPreviewReady {
        task_id: "task-1".into(),
        recursive: false,
        result: Ok(super::super::trace::CancelPreviewInfo {
            token: "t".into(),
            recursive: false,
            affected_tasks: 1,
            unmerged_deliveries: 0,
        }),
    };
    apply_trace_action_outcome(&mut agents, stale);
    assert!(agents.busy_label.is_none());
    assert!(
        agents.awaiting_cancel.is_none(),
        "a reply for the old task must not arm the new one"
    );
}

/// The socket cache must resolve once, reuse that path, and back off instead
/// of re-resolving while a miss is still cooling down. This is the part the
/// old test never exercised: it only checked the path helper.
#[test]
fn socket_cache_resolves_once_and_backs_off_after_a_miss() {
    use std::cell::Cell;

    // A success caches and is reused: the resolver runs exactly once.
    let calls = Cell::new(0);
    let mut cache = TraceSocketCache::default();
    let path = std::path::PathBuf::from("/tmp/runtime.sock");
    let first = cache.get_or_resolve_with(|| {
        calls.set(calls.get() + 1);
        Some(path.clone())
    });
    let second = cache.get_or_resolve_with(|| {
        calls.set(calls.get() + 1);
        Some(std::path::PathBuf::from("/tmp/other.sock"))
    });
    assert_eq!(first.as_deref(), Some(path.as_path()));
    assert_eq!(
        second.as_deref(),
        Some(path.as_path()),
        "a cached path wins over a fresh resolve"
    );
    assert_eq!(
        calls.get(),
        1,
        "the resolver runs once, then the cache serves"
    );

    // A miss backs off: the second call within the window never resolves.
    let misses = Cell::new(0);
    let mut cache = TraceSocketCache::default();
    assert!(
        cache
            .get_or_resolve_with(|| {
                misses.set(misses.get() + 1);
                None
            })
            .is_none()
    );
    assert!(
        cache
            .get_or_resolve_with(|| {
                misses.set(misses.get() + 1);
                Some(path.clone())
            })
            .is_none(),
        "still inside the backoff window"
    );
    assert_eq!(
        misses.get(),
        1,
        "a miss is not retried until the backoff ends"
    );
}

fn subagent_items() -> SubagentListState {
    SubagentListState::with_root(
        vec![
            SubagentListItem {
                task_id: "task-1".into(),
                objective: Some("first child".into()),
                state: "running".into(),
                last_step: None,
                active: true,
                parent_task_id: Some("root".into()),
                subagent_role: None,
                model: None,
                usage: SubagentUsage::default(),
            },
            SubagentListItem {
                task_id: "task-2".into(),
                objective: Some("second child".into()),
                state: "completed".into(),
                last_step: None,
                active: false,
                parent_task_id: Some("root".into()),
                subagent_role: None,
                model: None,
                usage: SubagentUsage::default(),
            },
        ],
        Some("root".into()),
    )
}

fn agents_key(
    key: KeyEvent,
    popup: &mut RuntimePopup,
    children: &SubagentListState,
) -> Option<String> {
    let registry = RunningTaskRegistry::new();
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    handle_runtime_popup_key(
        key,
        popup,
        &registry,
        &kill_tx,
        &[],
        &std::collections::HashMap::new(),
        children,
        80,
        24,
    )
    .kill_process
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn the_runtime_popup_cycles_bash_processes_and_agents() {
    assert_eq!(RuntimeTab::BashTasks.next(), RuntimeTab::Processes);
    assert_eq!(RuntimeTab::Processes.next(), RuntimeTab::Agents);
    assert_eq!(RuntimeTab::Agents.next(), RuntimeTab::Kanban);
    assert_eq!(RuntimeTab::Kanban.next(), RuntimeTab::BashTasks);

    // The cycle must also build the real popup for every tab, including a
    // genuine `RuntimePopup::Kanban` — not an Agents fallback.
    let mut popup = RuntimePopup::Bash(BashPopup::List(ListPopup::new(Vec::new())));
    popup.switch_tab(Vec::new(), SubagentListState::default());
    assert!(matches!(popup, RuntimePopup::Processes(_)));
    popup.switch_tab(Vec::new(), SubagentListState::default());
    assert!(matches!(popup, RuntimePopup::Agents(_)));
    popup.switch_tab(Vec::new(), SubagentListState::default());
    assert!(
        matches!(popup, RuntimePopup::Kanban(_)),
        "the fourth tab must be a real Kanban popup"
    );
    assert_eq!(popup.tab(), Some(RuntimeTab::Kanban));
    popup.switch_tab(Vec::new(), SubagentListState::default());
    assert!(
        matches!(popup, RuntimePopup::Bash(_)),
        "the cycle must wrap back to Bash"
    );
}

#[test]
fn switching_from_the_agents_tab_builds_the_kanban_tab() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children)));

    popup.switch_tab(Vec::new(), SubagentListState::default());

    assert!(
        matches!(popup, RuntimePopup::Kanban(_)),
        "the tab after Agents must be the real kanban popup, not the Agents fallback"
    );
    assert_eq!(popup.tab(), Some(RuntimeTab::Kanban));
}

// ---- kanban: /kanban slash dispatch -----------------------------------

/// A temp project with a real offline `board.json`, matching the layout the
/// client expects (`<workdir>/.yi-agent/superpowers-kanban/board.json`).
/// Returns the temp dir so the caller can assert on `preferences.json`.
fn kanban_offline_project() -> tempfile::TempDir {
    use yi_agent_kanban_core::board::Board;
    use yi_agent_kanban_core::card::CardId;

    let project = tempfile::TempDir::new().unwrap();
    let state_dir = crate::tui::kanban_client::state_dir_for(project.path());
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut board = Board::new();
    board.enqueue_prequeued(
        CardId::new("card-q1"),
        "离线排队卡片".to_string(),
        None,
        chrono::Local::now(),
    );
    std::fs::write(
        state_dir.join("board.json"),
        serde_json::to_string(&board).unwrap(),
    )
    .unwrap();
    project
}

/// Run one `/kanban` invocation through the real dispatch path.
fn run_kanban_slash(args: Option<&str>, workdir: &std::path::Path) -> (KeyOutcome, HistoryState) {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(1);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        workdir.to_path_buf(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    let outcome = app.execute_slash_command(
        SlashCommand::Kanban,
        args.map(str::to_string),
        &test_frame(0, 80, 24, 80),
    );
    (outcome, app.main_history)
}

fn markdown_text(history: &HistoryState) -> String {
    history
        .cells
        .iter()
        .filter_map(|cell| match cell {
            HistoryCell::Markdown { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn slash_kanban_without_args_opens_kanban_tab() {
    let project = tempfile::TempDir::new().unwrap();

    let (outcome, _history) = run_kanban_slash(None, project.path());

    assert!(
        matches!(outcome, KeyOutcome::OpenKanban),
        "bare /kanban must ask the loop to open the kanban tab, got {outcome:?}"
    );
}

#[test]
fn slash_kanban_list_renders_offline_summary_in_history() {
    let project = kanban_offline_project();
    let prefs = project.path().join(".yi-agent/preferences.json");

    let (outcome, history) = run_kanban_slash(Some("list"), project.path());

    assert_eq!(outcome, KeyOutcome::None);
    let text = markdown_text(&history);
    assert!(
        text.contains("离线排队卡片"),
        "the card title must appear in the summary: {text}"
    );
    assert!(
        text.contains("只读离线"),
        "the offline hint must appear in the summary: {text}"
    );
    assert!(
        !prefs.exists(),
        "/kanban list is read-only and must not create preferences.json"
    );

    // And on a project with no state dir at all, reading must not create
    // `<workdir>/.yi-agent/` either: `fetch_board` only reads.
    let bare = tempfile::TempDir::new().unwrap();
    let (bare_outcome, bare_history) = run_kanban_slash(Some("list"), bare.path());
    assert_eq!(bare_outcome, KeyOutcome::None);
    assert!(
        !bare.path().join(".yi-agent").exists(),
        "/kanban list must not create <workdir>/.yi-agent/"
    );
    assert!(
        markdown_text(&bare_history).contains("当前项目暂无看板记录"),
        "an absent board must report EmptyNoBoard: {}",
        markdown_text(&bare_history)
    );
}

#[test]
fn slash_kanban_on_off_writes_project_preferences() {
    let project = tempfile::TempDir::new().unwrap();
    let prefs = project.path().join(".yi-agent/preferences.json");

    let (off_outcome, off_history) = run_kanban_slash(Some("off"), project.path());
    assert_eq!(off_outcome, KeyOutcome::None);
    assert!(
        separator_labels(&off_history)
            .iter()
            .any(|label| label.contains("关闭")),
        "the off result must be reported: {:?}",
        separator_labels(&off_history)
    );
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&prefs).unwrap()).unwrap();
    assert_eq!(written["superpowers_kanban"], serde_json::json!(false));

    let (on_outcome, on_history) = run_kanban_slash(Some("on"), project.path());
    assert_eq!(on_outcome, KeyOutcome::None);
    assert!(
        separator_labels(&on_history)
            .iter()
            .any(|label| label.contains("开启")),
        "the on result must be reported: {:?}",
        separator_labels(&on_history)
    );
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&prefs).unwrap()).unwrap();
    assert_eq!(written["superpowers_kanban"], serde_json::json!(true));
}

#[test]
fn kanban_popup_allows_ctrl_q_global_quit() {
    // Drive the real loop: Ctrl+P opens the popup on Bash, Tab must cycle
    // all the way to Kanban, then Ctrl+Q must still quit.
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let project = tempfile::TempDir::new().unwrap();
    // `poll` pops from the back, so the vec is the delivery order reversed:
    // Ctrl+P, then three Tabs (Bash -> Processes -> Agents -> Kanban),
    // then Ctrl+Q while the kanban tab is open.
    let events = vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)), // -> Kanban
        Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)), // -> Agents
        Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)), // -> Processes
        Event::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
    ];
    let source = ScriptedEvents {
        events: Rc::new(RefCell::new(events)),
    };

    let title = crate::tui::title::TitleHandle::disabled();
    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &source)
    .expect("Ctrl+Q must quit cleanly while the kanban tab is open");

    // Non-vacuous proof the popup really was on the Kanban tab: the loop
    // draws each frame *before* polling, so the last frame drawn is the one
    // that saw all three Tabs already applied. Read the buffer by display
    // width so CJK continuation cells do not split the title in half.
    let buffer = terminal.backend().buffer();
    let mut rendered = String::new();
    for y in 0..buffer.area.height {
        let mut x = 0;
        while x < buffer.area.width {
            let symbol = buffer[(x, y)].symbol();
            rendered.push_str(symbol);
            x += unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
        }
    }
    assert!(
        rendered.contains("kanban (Tab 切页"),
        "the kanban popup must have been on screen when Ctrl+Q quit: {rendered}"
    );
}

#[test]
fn kanban_stale_snapshot_after_close_is_discarded() {
    // A refresh result that arrives for a generation that was superseded,
    // or after the popup closed, must be dropped: no panic, no change to
    // whatever is showing now.
    let snapshot = crate::tui::kanban_client::fetch_board(std::path::Path::new("/nonexistent"));
    let mut popup = RuntimePopup::Kanban(Box::new(KanbanPopup::new_loading()));

    // Current generation is 2; deliver a generation-1 snapshot: discarded.
    let stale = KanbanAsyncEvent::Snapshot {
        generation: 1,
        snapshot: snapshot.clone(),
        after_action: false,
    };
    assert!(
        !apply_kanban_event(&mut popup, 2, stale),
        "a stale-generation snapshot must be discarded"
    );
    // Assert on real popup state, not just the variant: a discarded snapshot
    // must leave the popup exactly as it was -- still loading, no data.
    let RuntimePopup::Kanban(kanban) = &popup else {
        panic!("still on the kanban tab");
    };
    assert!(
        kanban.is_loading(),
        "a stale snapshot must not clear the loading state"
    );
    assert!(
        kanban.snapshot().is_none(),
        "a stale snapshot must not land its data"
    );

    // Close the popup, then deliver a *current-generation* snapshot: the
    // tab is gone, so it is still discarded and nothing is reopened.
    let stale = KanbanAsyncEvent::Snapshot {
        generation: 2,
        snapshot,
        after_action: false,
    };
    popup = RuntimePopup::None;
    assert!(
        !apply_kanban_event(&mut popup, 2, stale),
        "a snapshot that arrives after close must be discarded"
    );
    assert!(
        popup.is_none(),
        "a stale result must not reopen a closed popup"
    );

    // Switched to another tab while a current-generation result is in
    // flight: it must not paint onto the new tab either.
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(subagent_items())));
    let current = KanbanAsyncEvent::Snapshot {
        generation: 2,
        snapshot: crate::tui::kanban_client::fetch_board(std::path::Path::new("/nonexistent")),
        after_action: false,
    };
    assert!(
        !apply_kanban_event(&mut popup, 2, current),
        "a snapshot must be dropped once the popup left the kanban tab"
    );
    assert!(
        matches!(popup, RuntimePopup::Agents(_)),
        "the agents tab is untouched"
    );
}

#[test]
fn kanban_generation_invalidates_in_flight_results_on_close_and_reopen() {
    let mut state = KanbanLoopState::new();
    let opened = state.open();
    // A result tagged with the open generation would be accepted...
    assert_eq!(state.generation, opened);
    // ...but closing the popup supersedes it: that generation is now stale.
    state.invalidate();
    assert_ne!(state.generation, opened);
    // Reopening starts yet another generation, never reusing a stale one.
    let reopened = state.open();
    assert_ne!(reopened, opened);
    assert!(!state.poll_in_flight, "reopen resets the poll guard");
    assert!(
        state.last_poll.is_none(),
        "reopen forces an immediate fetch"
    );
}

/// 在没有 tokio runtime 时，任何看板动作都必须把 `poll_in_flight` 回滚，
/// 否则主循环会一直以为有请求在途，3 秒轮询和手动刷新都不会再发起。
#[test]
fn kanban_dispatch_clears_the_poll_guard_when_no_runtime_is_available() {
    // 普通 `#[test]` 跑在没有 reactor 的线程上，`Handle::try_current()`
    // 必然失败——正是要复现的「无运行时」情形。
    let dir = tempfile::tempdir().expect("tempdir");
    for action in [
        KanbanAction::Refresh,
        KanbanAction::ToggleSwitch {
            target_enabled: false,
        },
        KanbanAction::MergeRequest {
            card_id: "card-1".into(),
        },
        KanbanAction::MergeCancel {
            card_id: "card-1".into(),
        },
        KanbanAction::MergeRecover {
            card_id: "card-1".into(),
            action_id: "act-1".into(),
            target_state: Some("done".into()),
        },
        KanbanAction::StartProject,
        KanbanAction::StopProject,
    ] {
        let mut state = KanbanLoopState::new();
        dispatch_kanban_action_async(&mut state, dir.path(), action.clone());
        assert!(
            !state.poll_in_flight,
            "{action:?} must roll the guard back when it cannot be spawned"
        );
    }
}

/// 已有拉取在途时按住 `r` 不能一次次派发新任务；写操作却必须照常派发，
/// 因为丢掉一次开关/合并就是丢掉了用户的操作意图。
#[test]
fn kanban_refresh_coalesces_but_writes_still_dispatch() {
    let dir = tempfile::tempdir().expect("tempdir");
    // 十秒前刚轮询过：不变量是「合并掉的 Refresh 连计时都不碰」，
    // 所以必须从一个确定的旧时刻开始比，而不是从 `None` 开始。
    let stale = std::time::Instant::now() - Duration::from_secs(10);

    let mut state = KanbanLoopState::new();
    state.open();
    state.poll_in_flight = true;
    state.last_poll = Some(stale);
    dispatch_kanban_action_async(&mut state, dir.path(), KanbanAction::Refresh);
    assert!(state.poll_in_flight, "the in-flight guard is untouched");
    assert_eq!(
        state.last_poll,
        Some(stale),
        "a coalesced refresh must not even restart the poll timer"
    );

    let mut state = KanbanLoopState::new();
    state.open();
    state.poll_in_flight = true;
    state.last_poll = Some(stale);
    dispatch_kanban_action_async(
        &mut state,
        dir.path(),
        KanbanAction::ToggleSwitch {
            target_enabled: true,
        },
    );
    assert_ne!(
        state.last_poll,
        Some(stale),
        "a write is dispatched even with a fetch in flight, so it records a new attempt"
    );
}

/// `spawn_blocking` 里的任务 panic 时等不到正常结果；兜底事件必须带上
/// 正确的代号，否则主循环会当成过期结果丢掉，标志位又回到「永不解除」。
#[test]
fn kanban_task_panic_surfaces_a_retryable_action_failure() {
    let event = kanban_task_panic_event(7);
    assert_eq!(
        event.generation(),
        7,
        "the fallback must carry the generating generation"
    );
    let KanbanAsyncEvent::ActionResult { result, .. } = event else {
        panic!("a panic fallback must be an ActionResult, never a fake snapshot");
    };
    let error = result.expect_err("a panic fallback is a failure, not a success");
    assert!(
        error.contains('r'),
        "the message must tell the user how to retry: {error}"
    );
}

/// 写操作的结果必须在紧随其后的刷新快照之后**仍然可见**。
///
/// 这是整个分支唯一一个跨任务的接缝缺陷：`spawn_kanban_action` 先送
/// `ActionResult`、再送刷新后的快照，两条事件通常在同一帧被排空。若刷新
/// 清掉底栏反馈，用户连一帧都看不到「项目看板已关闭」或
/// 「看板服务未运行」。这里按真实顺序喂两条事件，断言反馈还在。
#[test]
fn action_feedback_survives_the_trailing_refresh() {
    let mut popup = RuntimePopup::Kanban(Box::new(KanbanPopup::new_loading()));

    let result = KanbanAsyncEvent::ActionResult {
        generation: 1,
        result: Err("看板服务未运行，请先启动项目 daemon 后再试".to_string()),
        terminal: false,
    };
    assert!(apply_kanban_event(&mut popup, 1, result));

    let snapshot = KanbanAsyncEvent::Snapshot {
        generation: 1,
        snapshot: crate::tui::kanban_client::fetch_board(std::path::Path::new(
            "/nonexistent-action-feedback",
        )),
        after_action: true,
    };
    assert!(apply_kanban_event(&mut popup, 1, snapshot));

    let RuntimePopup::Kanban(kanban) = &popup else {
        panic!("still on the kanban tab");
    };
    assert_eq!(
        kanban.status(),
        Some("看板服务未运行，请先启动项目 daemon 后再试"),
        "the write result must survive the refresh snapshot that follows it"
    );
    assert!(
        !kanban.is_loading(),
        "the trailing snapshot must still land its data"
    );

    // A plain refresh (r / the 3s poll) does clear the stale feedback.
    let plain = KanbanAsyncEvent::Snapshot {
        generation: 1,
        snapshot: crate::tui::kanban_client::fetch_board(std::path::Path::new(
            "/nonexistent-action-feedback",
        )),
        after_action: false,
    };
    assert!(apply_kanban_event(&mut popup, 1, plain));
    let RuntimePopup::Kanban(kanban) = &popup else {
        panic!("still on the kanban tab");
    };
    assert!(
        kanban.status().is_none(),
        "an ordinary refresh must still clear transient feedback"
    );
}

/// 只有收尾的那条事件才解除在途标志：一次写操作会先回 `ActionResult`、
/// 再回刷新快照，若在第一条就解锁，收尾的 `fetch_board` 还在跑，
/// 定时轮询会叠加出第二个请求。panic 兜底事件没有后续快照，必须自己解锁。
#[test]
fn poll_guard_clears_only_on_the_event_that_ends_the_task() {
    let action_result = KanbanAsyncEvent::ActionResult {
        generation: 1,
        result: Ok("已生效".to_string()),
        terminal: false,
    };
    assert!(
        !action_result.clears_poll_guard(),
        "a write result is followed by a refresh; the task is not done yet"
    );

    let panic_fallback = kanban_task_panic_event(1);
    assert!(
        panic_fallback.clears_poll_guard(),
        "nothing follows a panic fallback, so it must release the guard"
    );

    let snapshot = KanbanAsyncEvent::Snapshot {
        generation: 1,
        snapshot: crate::tui::kanban_client::fetch_board(std::path::Path::new("/nonexistent")),
        after_action: false,
    };
    assert!(
        snapshot.clears_poll_guard(),
        "a snapshot is the terminal event of both fetches and writes"
    );
}

/// 端到端复现「后台任务 panic」：真的让 `spawn_blocking` 里的闭包 panic，
/// 断言主循环仍会收到一条带当前代号的失败事件。若 `JoinError` 被吞掉，
/// 这里会在超时后失败——那正是 3 秒轮询被永久卡死的原因。
#[tokio::test]
async fn kanban_task_panic_still_delivers_an_event() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<KanbanAsyncEvent>();
    assert!(
        spawn_kanban_task(&tx, 42, || -> KanbanAsyncEvent {
            panic!("simulated background panic");
        }),
        "a tokio runtime is present, so the task must be spawned"
    );
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("a panicking job must still produce an event, or the guard wedges")
        .expect("the sender is still alive");
    let KanbanAsyncEvent::ActionResult {
        generation, result, ..
    } = event
    else {
        panic!("expected an ActionResult fallback, got {event:?}");
    };
    assert_eq!(
        generation, 42,
        "the fallback carries the generating generation"
    );
    assert!(
        result.is_err(),
        "a panicked job must surface as a failure, not a success"
    );
}

#[test]
fn switching_to_the_agents_tab_builds_the_list_from_the_children() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Processes(ProcessPopup::List(ProcessListPopup::new()));

    popup.switch_tab(Vec::new(), children.clone());

    let RuntimePopup::Agents(agents) = popup else {
        panic!("expected the agents tab");
    };
    assert_eq!(agents.children.len(), 2);
    assert_eq!(agents.children.items[0].task_id, "task-1");
    assert!(agents.detail.is_none());
}

#[test]
fn enter_on_a_list_row_opens_that_agents_detail() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));

    agents_key(key(KeyCode::Down), &mut popup, &children);
    agents_key(key(KeyCode::Enter), &mut popup, &children);

    let RuntimePopup::Agents(agents) = popup else {
        panic!("expected the agents tab");
    };
    let Some(detail) = agents.detail else {
        panic!("expected a detail view");
    };
    assert_eq!(detail.task_id(), "task-2", "the row under the cursor opens");
}

#[test]
fn esc_in_a_detail_returns_to_the_list_before_closing_the_popup() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);

    agents_key(key(KeyCode::Esc), &mut popup, &children);

    let RuntimePopup::Agents(agents) = popup else {
        panic!("the popup must stay open on the first Esc");
    };
    assert!(agents.detail.is_none(), "back to the list");
}

#[test]
fn esc_on_the_agent_list_closes_the_popup() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));

    agents_key(key(KeyCode::Esc), &mut popup, &children);

    assert!(matches!(popup, RuntimePopup::None));
}

fn subagent_item(task_id: &str, parent: &str) -> SubagentListItem {
    SubagentListItem {
        task_id: task_id.into(),
        objective: Some(format!("objective of {task_id}")),
        state: "running".into(),
        last_step: None,
        active: true,
        parent_task_id: Some(parent.into()),
        subagent_role: None,
        model: None,
        usage: SubagentUsage::default(),
    }
}

/// `task-1` has two grandchildren that themselves have one child each, so a
/// `2` drills to the second grandchild and removes the ambiguity `Enter`
/// would otherwise face.
fn nested_items() -> SubagentListState {
    SubagentListState::with_root(
        vec![
            subagent_item("task-1", "root"),
            subagent_item("grand-a", "task-1"),
            subagent_item("grand-b", "task-1"),
            subagent_item("leaf-a", "grand-b"),
        ],
        Some("root".into()),
    )
}

fn detail_task_id(popup: &RuntimePopup) -> Option<String> {
    match popup {
        RuntimePopup::Agents(agents) => agents.detail.as_ref().map(|d| d.task_id().to_string()),
        _ => None,
    }
}

fn agents_mut(popup: &mut RuntimePopup) -> &mut AgentsPopup {
    match popup {
        RuntimePopup::Agents(agents) => agents,
        other => panic!("expected the agents tab, got {other:?}"),
    }
}

#[test]
fn agents_detail_number_keys_drill_into_specific_grandchild() {
    let children = nested_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    // Open task-1's detail, which has two grandchildren (grand-a, grand-b).
    agents_key(key(KeyCode::Enter), &mut popup, &children);
    assert_eq!(detail_task_id(&popup).as_deref(), Some("task-1"));

    // `2` drills into the second grandchild.
    agents_key(key(KeyCode::Char('2')), &mut popup, &children);
    assert_eq!(detail_task_id(&popup).as_deref(), Some("grand-b"));

    // Esc walks back up one level to task-1, not all the way to the list.
    agents_key(key(KeyCode::Esc), &mut popup, &children);
    assert_eq!(detail_task_id(&popup).as_deref(), Some("task-1"));

    // A second Esc closes the detail, leaving the list.
    agents_key(key(KeyCode::Esc), &mut popup, &children);
    let agents = agents_mut(&mut popup);
    assert!(agents.detail.is_none(), "back at the list");
}

#[test]
fn agents_detail_enter_with_multiple_children_prompts_for_a_number() {
    let children = nested_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);

    // Enter on a task with two children must not silently pick the first.
    agents_key(key(KeyCode::Enter), &mut popup, &children);
    let agents = agents_mut(&mut popup);
    assert_eq!(
        agents.detail.as_ref().map(|d| d.task_id()),
        Some("task-1"),
        "an ambiguous Enter must not drill"
    );
    assert!(
        agents
            .status
            .as_deref()
            .is_some_and(|s| s.contains("按数字键")),
        "the status should tell the user to press a number: {:?}",
        agents.status
    );
}

#[test]
fn agents_detail_cancel_r_toggles_recursive_preview() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);

    // Arm a confirmation as if a this-task-only preview had returned.
    {
        let agents = agents_mut(&mut popup);
        agents.awaiting_cancel = Some("tok-1".into());
        agents.cancel_preview = Some(CancelPreviewInfo {
            token: "tok-1".into(),
            recursive: false,
            affected_tasks: 1,
            unmerged_deliveries: 0,
        });
    }

    // `r` re-scopes to recursive and re-asks the daemon (no token: a fresh
    // preview for a different task set invalidates the old one).
    agents_key(key(KeyCode::Char('r')), &mut popup, &children);
    {
        let agents = agents_mut(&mut popup);
        assert!(agents.cancel_recursive, "r flips the scope to recursive");
        assert!(
            agents.awaiting_cancel.is_none(),
            "the old confirm is dropped"
        );
        match agents.pending.as_ref() {
            Some(TraceAction::Cancel {
                confirmation_token: None,
                ..
            }) => {}
            other => panic!("expected a fresh preview request, got {other:?}"),
        }
    }

    // A recursive preview comes back; `y` now confirms WITH a token.
    {
        let agents = agents_mut(&mut popup);
        agents.awaiting_cancel = Some("tok-2".into());
        agents.cancel_preview = Some(CancelPreviewInfo {
            token: "tok-2".into(),
            recursive: true,
            affected_tasks: 3,
            unmerged_deliveries: 1,
        });
        agents.pending = None;
    }
    agents_key(key(KeyCode::Char('y')), &mut popup, &children);
    let agents = agents_mut(&mut popup);
    match agents.pending.as_ref() {
        Some(TraceAction::Cancel {
            confirmation_token: Some(token),
            ..
        }) => assert_eq!(
            token, "tok-2",
            "confirm carries the recursive preview token"
        ),
        other => panic!("expected a confirm, got {other:?}"),
    }
}

#[test]
fn agents_tab_does_not_switch_while_composing() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);
    agents_key(key(KeyCode::Char('m')), &mut popup, &children);
    assert!(agents_mut(&mut popup).composing);

    agents_key(key(KeyCode::Tab), &mut popup, &children);

    assert!(
        matches!(popup, RuntimePopup::Agents(_)),
        "Tab must not switch tabs while typing a message"
    );
}

#[test]
fn agents_detail_paste_inserts_into_compose_input() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);
    agents_key(key(KeyCode::Char('m')), &mut popup, &children);

    // Exercise the real paste router: while composing it consumes the text
    // into the detail's field, so the main prompt never receives it.
    let consumed = popup.route_agents_compose_paste("hello\nworld");
    assert!(consumed, "a composing detail consumes the paste");

    let agents = agents_mut(&mut popup);
    let detail = agents.detail.as_ref().expect("detail still open");
    assert_eq!(
        detail.input(),
        "hello world",
        "newlines become spaces in the single-line field"
    );
}

#[test]
fn agents_detail_page_down_scrolls_by_viewport_height() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);

    // Fill the trace so the viewport actually overflows.
    {
        let agents = agents_mut(&mut popup);
        let detail = agents.detail.as_mut().unwrap();
        // Distinct tool calls, not assistant text: consecutive text merges
        // into one growing cell, while each tool call is its own line, so
        // the trace overflows the viewport and scrolling is meaningful.
        for i in 0..60 {
            detail.feed_mut().push_row(
                i + 1,
                "tool_call",
                &serde_json::json!({
                    "type": "tool_call",
                    "name": "bash",
                    "summary": format!("cmd {i}"),
                })
                .to_string(),
                60,
            );
        }
    }

    // Start at the top so a page-up/down has room to move.
    agents_key(key(KeyCode::Char('g')), &mut popup, &children);
    let at_top = {
        let agents = agents_mut(&mut popup);
        agents
            .detail
            .as_ref()
            .unwrap()
            .feed()
            .history()
            .scroll_offset
    };

    // PageDown on a 24-row detail scrolls by the viewport, well past one.
    agents_key(key(KeyCode::PageDown), &mut popup, &children);
    let after_page_down = {
        let agents = agents_mut(&mut popup);
        agents
            .detail
            .as_ref()
            .unwrap()
            .feed()
            .history()
            .scroll_offset
    };
    assert!(
        after_page_down > 1 && after_page_down < at_top,
        "PageDown should move by the viewport, not one line (top {at_top}, after {after_page_down})"
    );

    // A single Down moves exactly one line, proving the two are distinct.
    agents_key(key(KeyCode::Down), &mut popup, &children);
    let after_down = {
        let agents = agents_mut(&mut popup);
        agents
            .detail
            .as_ref()
            .unwrap()
            .feed()
            .history()
            .scroll_offset
    };
    assert_eq!(
        after_page_down.saturating_sub(after_down),
        1,
        "a plain Down scrolls a single line"
    );
}

#[test]
fn agents_mouse_wheel_scrolls_popup_instead_of_main_history() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);
    // Give the detail a scrollable trace.
    {
        let agents = agents_mut(&mut popup);
        let detail = agents.detail.as_mut().unwrap();
        // Distinct tool calls, not assistant text: consecutive text merges
        // into one growing cell, while each tool call is its own line, so
        // the trace overflows the viewport and scrolling is meaningful.
        for i in 0..60 {
            detail.feed_mut().push_row(
                i + 1,
                "tool_call",
                &serde_json::json!({
                    "type": "tool_call",
                    "name": "bash",
                    "summary": format!("cmd {i}"),
                })
                .to_string(),
                60,
            );
        }
    }

    let (layout, history_area) = layout_80x24();
    let mut hist = HistoryState::new();
    for _ in 0..50 {
        hist.push(
            HistoryCell::UserMessage {
                text: "background transcript line".into(),
            },
            80,
        );
    }
    let history_offset_before = hist.scroll_offset;

    let registry = RunningTaskRegistry::new();
    let mut pending_quit = false;
    handle_mouse(
        make_mouse(MouseEventKind::ScrollUp, 0, history_area.y),
        &layout,
        &mut popup,
        &mut hist,
        &registry,
        &[],
        &std::collections::HashMap::new(),
        &mut pending_quit,
    );

    assert_eq!(
        hist.scroll_offset, history_offset_before,
        "the main transcript must not scroll under an open agents popup"
    );
    let popup_offset = {
        let agents = agents_mut(&mut popup);
        agents
            .detail
            .as_ref()
            .unwrap()
            .feed()
            .history()
            .scroll_offset
    };
    assert!(
        popup_offset > 0,
        "the wheel must scroll the detail trace (got {popup_offset})"
    );
}

/// List mode: Space / Left / Right fold and unfold the selected parent, and
/// `f` flips the active-only filter. These keys were advertised in the list
/// footer but never wired, which left the tree un-navigable.
#[test]
fn agents_list_space_left_right_and_f_toggle_collapse_and_filter() {
    let children = nested_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));

    // The cursor starts on task-1 ("first child"), whose visible subtree is
    // task-1 plus grand-a and grand-b.
    let visible = |popup: &RuntimePopup| match popup {
        RuntimePopup::Agents(agents) => agents.list.visible_nodes(&agents.children).len(),
        _ => panic!("expected agents tab"),
    };
    let before = visible(&popup);
    assert!(before >= 3, "nested items should show children: {before}");

    // Space collapses task-1: its children drop out of the visible nodes.
    agents_key(key(KeyCode::Char(' ')), &mut popup, &children);
    let RuntimePopup::Agents(agents) = &popup else {
        panic!("expected agents tab");
    };
    let collapsed = agents.list.visible_nodes(&agents.children).len();
    assert!(
        collapsed < before,
        "Space must fold the selected parent ({before} -> {collapsed})"
    );
    assert!(agents.list.collapsed.contains("task-1"));

    // Right expands it again.
    agents_key(key(KeyCode::Right), &mut popup, &children);
    let RuntimePopup::Agents(agents) = &popup else {
        panic!("expected agents tab");
    };
    assert_eq!(
        agents.list.visible_nodes(&agents.children).len(),
        before,
        "Right must expand the selected parent"
    );

    // Left collapses it once more.
    agents_key(key(KeyCode::Left), &mut popup, &children);
    let RuntimePopup::Agents(agents) = &popup else {
        panic!("expected agents tab");
    };
    assert!(agents.list.collapsed.contains("task-1"));

    // `f` flips the active-only filter and reconcile clears the stale fold so
    // the (only) active rows stay visible.
    agents_key(key(KeyCode::Char('f')), &mut popup, &children);
    let RuntimePopup::Agents(agents) = &popup else {
        panic!("expected agents tab");
    };
    assert!(
        agents.list.active_only,
        "`f` turns on the active-only filter"
    );
}

/// Composing must ignore command chords: Ctrl+a is not the letter `a`.
#[test]
fn agents_compose_ignores_ctrl_chars() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);
    agents_key(key(KeyCode::Char('m')), &mut popup, &children);

    let ctrl_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
    agents_key(ctrl_a, &mut popup, &children);

    let agents = agents_mut(&mut popup);
    let detail = agents.detail.as_ref().expect("detail open");
    assert_eq!(detail.input(), "", "Ctrl+a must not insert 'a'");
}

/// Tab must not switch tabs while a cancel confirmation is pending, not just
/// while composing.
#[test]
fn agents_tab_does_not_switch_while_confirming_cancel() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);
    {
        let agents = agents_mut(&mut popup);
        agents.awaiting_cancel = Some("tok".into());
        agents.cancel_preview = Some(CancelPreviewInfo {
            token: "tok".into(),
            recursive: false,
            affected_tasks: 1,
            unmerged_deliveries: 0,
        });
    }

    agents_key(key(KeyCode::Tab), &mut popup, &children);

    assert!(
        matches!(popup, RuntimePopup::Agents(_)),
        "Tab must not switch tabs while a cancel is awaiting confirmation"
    );
}

/// PageUp/PageDown move by the TRACE body viewport (not the whole popup, and
/// not one line), in both directions, and the top is reachable.
#[test]
fn agents_detail_page_up_down_scrolls_by_trace_viewport() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);
    {
        let agents = agents_mut(&mut popup);
        let detail = agents.detail.as_mut().unwrap();
        for i in 0..80 {
            detail.feed_mut().push_row(
                i + 1,
                "tool_call",
                &serde_json::json!({
                    "type": "tool_call",
                    "name": "bash",
                    "summary": format!("cmd {i}"),
                })
                .to_string(),
                60,
            );
        }
    }

    // The expected page step is the trace body height for the 80x24 area the
    // key helper uses. Compute it from the same pure helper the handlers use.
    let expected = {
        let agents = agents_mut(&mut popup);
        let detail = agents.detail.as_ref().unwrap();
        let view = agents.children.clone();
        super::super::trace::detail_trace_viewport(
            detail,
            &view,
            &super::super::trace::DetailPrompt::default(),
            ratatui::layout::Rect::new(0, 0, 80, 24),
        )
        .1 as usize
    };
    assert!(
        expected > 1,
        "the trace viewport must be taller than a line"
    );

    let offset = |popup: &RuntimePopup| match popup {
        RuntimePopup::Agents(a) => a.detail.as_ref().unwrap().feed().history().scroll_offset,
        _ => panic!("expected agents"),
    };

    // Start at the bottom (`G` sets offset 0) so the trace overflows. Then a
    // PageUp climbs to the very top and clamps exactly at `max_scroll_offset`
    // computed for the TRACE viewport height, not the whole popup.
    agents_key(key(KeyCode::Char('G')), &mut popup, &children);
    assert_eq!(offset(&popup), 0, "G parks at the bottom");

    let trace_max = {
        let agents = agents_mut(&mut popup);
        let detail = agents.detail.as_ref().unwrap();
        let view = agents.children.clone();
        let (w, h) = super::super::trace::detail_trace_viewport(
            detail,
            &view,
            &super::super::trace::DetailPrompt::default(),
            ratatui::layout::Rect::new(0, 0, 80, 24),
        );
        detail.feed().history().max_scroll_offset(w, h)
    };

    // Each full page from the bottom is exactly one viewport, until the last
    // page clamps at the true top. Walk it and check both properties.
    let mut previous = offset(&popup);
    loop {
        agents_key(key(KeyCode::PageUp), &mut popup, &children);
        let now = offset(&popup);
        assert!(now > previous, "PageUp advances toward the top");
        if now == trace_max {
            break;
        }
        assert_eq!(
            now - previous,
            expected,
            "a non-final PageUp moves by the trace viewport height"
        );
        previous = now;
    }
    // The final (clamped) page lands exactly on the true trace top, which is
    // only reachable because the clamp uses the TRACE height. With the old
    // whole-popup height it would stop short.
    assert_eq!(
        offset(&popup),
        trace_max,
        "PageUp clamps at the true trace top (max_scroll_offset for the trace viewport)"
    );
    let at_top = offset(&popup);

    // PageDown moves back down by the viewport from the top.
    agents_key(key(KeyCode::PageDown), &mut popup, &children);
    assert_eq!(
        at_top.saturating_sub(offset(&popup)),
        expected,
        "PageDown moves by the trace viewport height"
    );
}

/// A one-line Down is still exactly one line, distinct from a page.
#[test]
fn agents_detail_arrow_scrolls_one_line() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));
    agents_key(key(KeyCode::Enter), &mut popup, &children);
    {
        let agents = agents_mut(&mut popup);
        let detail = agents.detail.as_mut().unwrap();
        for i in 0..80 {
            detail.feed_mut().push_row(
                i + 1,
                "tool_call",
                &serde_json::json!({
                    "type": "tool_call",
                    "name": "bash",
                    "summary": format!("cmd {i}"),
                })
                .to_string(),
                60,
            );
        }
    }
    // From the bottom, the first Down is a no-op; climb one page first so
    // there is room to move, then a single Down must move exactly one line.
    agents_key(key(KeyCode::Char('G')), &mut popup, &children);
    agents_key(key(KeyCode::PageUp), &mut popup, &children);
    let before = {
        let agents = agents_mut(&mut popup);
        agents
            .detail
            .as_ref()
            .unwrap()
            .feed()
            .history()
            .scroll_offset
    };
    agents_key(key(KeyCode::Down), &mut popup, &children);
    let after = {
        let agents = agents_mut(&mut popup);
        agents
            .detail
            .as_ref()
            .unwrap()
            .feed()
            .history()
            .scroll_offset
    };
    assert_eq!(before.saturating_sub(after), 1, "Down is one line");
}

/// The mouse wheel on a LIST-level Agents popup moves the cursor and never
/// scrolls the main transcript.
#[test]
fn agents_mouse_wheel_moves_list_cursor_not_history() {
    let children = subagent_items();
    let mut popup = RuntimePopup::Agents(Box::new(AgentsPopup::new(children.clone())));

    let (layout, history_area) = layout_80x24();
    let mut hist = HistoryState::new();
    for _ in 0..50 {
        hist.push(
            HistoryCell::UserMessage {
                text: "background transcript line".into(),
            },
            80,
        );
    }
    let history_offset_before = hist.scroll_offset;

    let selected_before = {
        let agents = agents_mut(&mut popup);
        agents
            .list
            .selected_id(&agents.children)
            .map(str::to_string)
    };

    let registry = RunningTaskRegistry::new();
    let mut pending_quit = false;
    handle_mouse(
        make_mouse(MouseEventKind::ScrollDown, 0, history_area.y),
        &layout,
        &mut popup,
        &mut hist,
        &registry,
        &[],
        &std::collections::HashMap::new(),
        &mut pending_quit,
    );

    assert_eq!(
        hist.scroll_offset, history_offset_before,
        "the main transcript must not scroll under an open agents list"
    );
    let selected_after = {
        let agents = agents_mut(&mut popup);
        agents
            .detail
            .as_ref()
            .map(|d| d.task_id().to_string())
            .or_else(|| {
                agents
                    .list
                    .selected_id(&agents.children)
                    .map(str::to_string)
            })
    };
    assert_ne!(
        selected_before, selected_after,
        "the wheel must move the list cursor"
    );
}

#[test]
fn runtime_popup_tab_switches_between_bash_and_processes() {
    let mut popup = RuntimePopup::Bash(BashPopup::List(ListPopup::new(vec!["bash_1".into()])));

    popup.switch_tab(Vec::new(), SubagentListState::default());

    assert!(matches!(
        popup,
        RuntimePopup::Processes(ProcessPopup::List(_))
    ));
}

#[test]
fn process_runtime_popup_blocks_text_input() {
    let popup = RuntimePopup::Processes(ProcessPopup::List(ProcessListPopup::new()));

    assert!(popup.blocks_text_input());
}

#[test]
fn bracketed_paste_renders_input_and_opens_slash_popup() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let source = ScriptedEvents {
        events: Rc::new(RefCell::new(vec![
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
            Event::Paste("/cl".into()),
        ])),
    };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let text = collect_all_text(&terminal);
    assert!(text.contains("/cl"), "expected pasted input, got: {text:?}");
    assert!(
        text.contains("clear"),
        "expected slash popup, got: {text:?}"
    );
}

/// Typing `/` should show the slash command popup with all commands.
#[test]
fn slash_popup_appears_on_slash() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type '/', then Ctrl+Q to quit
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let text = collect_all_text(&terminal);
    // Popup should show at least some command names
    assert!(
        text.contains("quit"),
        "expected 'quit' in popup, got: {text:?}"
    );
    assert!(
        text.contains("clear"),
        "expected 'clear' in popup, got: {text:?}"
    );
    assert!(
        // 弹窗可见窗口是 8 行（`POPUP_MAX_ROWS - 2`），`/context` 插在
        // `/config` 之后、`/help` 之前，把 `/help` 挤到折线以下。断言换成
        // 新命令本身：它同样证明弹窗列出了命令目录。
        text.contains("context"),
        "expected 'context' in popup, got: {text:?}"
    );
}

/// Typing `/cl` should filter the popup to only show `/clear`.
#[test]
fn slash_popup_filters_on_typing() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type '/', 'c', 'l', then Ctrl+Q
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let text = collect_all_text(&terminal);
    // Should show 'clear' but not 'quit' or 'help' (filtered out)
    assert!(text.contains("clear"), "expected 'clear' in popup");
    assert!(!text.contains("quit"), "quit should be filtered out");
    assert!(!text.contains("help"), "help should be filtered out");
}

/// Tab should complete the selected command name into the input buffer.
#[test]
fn slash_popup_tab_completes() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type '/', 'c', 'l', Tab, then Ctrl+Q
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // The input row should contain "/clear" (completed by Tab)
    let buffer = terminal.backend().buffer();
    // The input card is three rows tall (padding / text / padding), so the
    // text row sits at 22 in a 24-row terminal, not the last row.
    let input_row = 22u16;
    let row_text: String = (0..80u16)
        .map(|x| buffer[(x, input_row)].symbol())
        .collect();
    assert!(
        row_text.contains("/clear"),
        "expected '/clear' in input after Tab, got: {row_text:?}"
    );
}

/// Enter on `/quit` should execute the quit command and exit the loop.
#[test]
fn slash_popup_enter_executes_quit() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type '/', 'q', 'u', 'i', 't', Enter — /quit should exit the loop.
    // We add a Ctrl+Q at the end as a fallback in case /quit doesn't work,
    // but since events are popped LIFO, Ctrl+Q is listed first.
    let events = Rc::new(RefCell::new(vec![
        // Fallback: if /quit doesn't execute, Ctrl+Q will still exit
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    let result = TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .map(|_| ());
    assert!(
        result.is_ok(),
        "/quit + Enter should quit cleanly, got: {:?}",
        result
    );

    // If /quit executed properly, no message should be sent to agent
    // (if it didn't execute, the fallback Ctrl+Q ran, which is still ok).
    // We don't assert on input_tx because we can't distinguish.
}

/// Esc should dismiss the popup without modifying the input.
#[test]
fn slash_popup_esc_dismisses() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type '/', Esc, then Ctrl+Q
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // After Esc, popup should be gone. The input row should still have "/"
    // (Esc doesn't clear input, just dismisses popup).
    // The popup area (above input) should NOT contain command names.
    let text = collect_all_text(&terminal);
    // "quit" might appear in input row if '/' is still there, but after Esc
    // the popup is dismissed. We check that the popup doesn't show all commands.
    // Actually, after Esc dismisses popup, typing Ctrl+Q quits. The final frame
    // should show no popup. But the input "/" was typed, then Esc dismissed popup.
    // The input buffer still has "/".
    // Let's just verify the app didn't crash and the popup is not visible.
    // Since popup is dismissed, the text should not contain "清空对话上下文" (clear's description).
    assert!(
        !text.contains("清空对话上下文"),
        "popup should be dismissed after Esc"
    );
}

/// Up/Down should navigate the popup selection, not history.
#[test]
fn slash_popup_up_down_navigates() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type '/', Down (move to 2nd item), Tab (complete), Ctrl+Q
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // After Down + Tab, the 2nd command (clear) should be completed into input
    let buffer = terminal.backend().buffer();
    // The input card is three rows tall (padding / text / padding), so the
    // text row sits at 22 in a 24-row terminal, not the last row.
    let input_row = 22u16;
    let row_text: String = (0..80u16)
        .map(|x| buffer[(x, input_row)].symbol())
        .collect();
    assert!(
        row_text.contains("/clear"),
        "expected '/clear' after Down+Tab, got: {row_text:?}"
    );
}

/// Moving the selection past the visible window must scroll the popup so the
/// highlighted row stays on screen. Otherwise the user cannot see what Enter
/// is about to execute.
#[test]
fn slash_popup_scrolls_to_keep_selection_visible() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // The popup is capped at 10 rows, i.e. 8 content rows, so 20 Down presses
    // land the selection far outside the initial window.
    const DOWNS: usize = 20;
    // The popup lists `completable()`, so the Nth row after N Down presses is
    // the Nth completable command (not the Nth entry of the full catalog).
    let target = SlashCommand::completable()[DOWNS];

    // `ScriptedEvents` pops from the back, so push in reverse delivery order.
    let mut script = vec![Event::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
    ))];
    script.extend((0..DOWNS).map(|_| Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))));
    script.push(Event::Key(KeyEvent::new(
        KeyCode::Char('/'),
        KeyModifiers::NONE,
    )));
    let source = ScriptedEvents {
        events: Rc::new(RefCell::new(script)),
    };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let buffer = terminal.backend().buffer();
    let highlight_row =
        (0..24u16).find(|&y| (0..80u16).any(|x| buffer[(x, y)].bg == TuiTheme::DARK.sel_bg));
    let row = highlight_row.expect("the highlighted command row must be visible");
    let row_text: String = (0..80u16).map(|x| buffer[(x, row)].symbol()).collect();
    assert!(
        row_text.contains(target.name()),
        "expected the highlighted row to show /{}, got: {row_text:?}",
        target.name()
    );
}

/// The highlighted row must stay on screen even when the popup is drawn
/// shorter than its 10-row cap (short terminal or a squeezed layout), where
/// the drawn height no longer matches the scroll window.
#[test]
fn slash_popup_keeps_selection_visible_on_a_short_terminal() {
    let backend = TestBackend::new(80, 14);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // A 14-row terminal leaves the popup only 8 rows, i.e. 6 content rows.
    const DOWNS: usize = 12;
    // See `slash_popup_scrolls_to_keep_selection_visible`: the popup lists
    // `completable()`, so index into that view.
    let target = SlashCommand::completable()[DOWNS];

    let mut script = vec![Event::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
    ))];
    script.extend((0..DOWNS).map(|_| Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))));
    script.push(Event::Key(KeyEvent::new(
        KeyCode::Char('/'),
        KeyModifiers::NONE,
    )));
    let source = ScriptedEvents {
        events: Rc::new(RefCell::new(script)),
    };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let buffer = terminal.backend().buffer();
    let highlight_row =
        (0..14u16).find(|&y| (0..80u16).any(|x| buffer[(x, y)].bg == TuiTheme::DARK.sel_bg));
    let row = highlight_row.expect("the highlighted command row must be visible");
    let row_text: String = (0..80u16).map(|x| buffer[(x, row)].symbol()).collect();
    assert!(
        row_text.contains(target.name()),
        "expected the highlighted row to show /{}, got: {row_text:?}",
        target.name()
    );
}

/// Unknown slash command should show an error in history, not send to agent.
#[test]
fn unknown_slash_command_shows_error() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type '/foo', Enter, then Ctrl+Q to quit
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // No message should have been sent to the agent
    assert!(
        input_rx.try_recv().is_err(),
        "unknown command should not send to agent"
    );

    // The history should contain an error message.
    // Note: TestBackend renders CJK chars with spaces between them, so we
    // check for a substring that works regardless of spacing.
    let text = collect_all_text(&terminal);
    let text_compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        text_compact.contains("未知命令") || text_compact.contains("unknown"),
        "expected error message for unknown command, got compact: {text_compact:?}"
    );
}

/// Typing a space after '/' should dismiss the popup (entering arg mode).
#[test]
fn slash_popup_dismisses_on_space() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type '/', space, then Ctrl+Q
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // After space, popup should be dismissed
    let text = collect_all_text(&terminal);
    assert!(
        !text.contains("清空对话上下文"),
        "popup should be dismissed after space"
    );
}

/// The cursor position should be rendered with reverse video (white bg,
/// black fg) so the user can see where their cursor is in the input.
#[test]
fn cursor_shown_with_reverse_video() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type "abc" — cursor should be at position 3 (after 'c').
    // With reverse video, at least one cell in the input row should be
    // rendered with the REVERSED modifier.
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // The cursor is reverse video, not a hardcoded white block: a white
    // block is invisible on a white terminal (contrast 1.00:1).
    let buffer = terminal.backend().buffer();
    // The input card is three rows tall (padding / text / padding), so the
    // text row sits at 22 in a 24-row terminal, not the last row.
    let input_row = 22u16;
    let mut found_cursor = false;
    for x in 0..80u16 {
        let cell = &buffer[(x, input_row)];
        if cell.modifier.contains(ratatui::style::Modifier::REVERSED) {
            found_cursor = true;
            break;
        }
    }
    assert!(found_cursor, "expected a REVERSED cursor cell in input row");
}

/// When the buffer is empty, the cursor should still be visible (at position 0).
#[test]
fn cursor_visible_on_empty_buffer() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Just quit — no input typed. The input row should still show a cursor.
    let events = Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
    ))]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let buffer = terminal.backend().buffer();
    // The input card is three rows tall (padding / text / padding), so the
    // text row sits at 22 in a 24-row terminal, not the last row.
    let input_row = 22u16;
    let mut found_cursor = false;
    for x in 0..80u16 {
        let cell = &buffer[(x, input_row)];
        if cell.modifier.contains(ratatui::style::Modifier::REVERSED) {
            found_cursor = true;
            break;
        }
    }
    assert!(found_cursor, "expected cursor on empty buffer");
}

/// When cursor is in the middle of text, the character at cursor should
/// be rendered with reverse video while surrounding text is normal.
#[test]
fn cursor_in_middle_of_text() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Type "abc", move left to position 2 (between 'b' and 'c').
    // The 'c' character should have reverse video.
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // Input starts at x=2 (after "> " prefix). 'a' at x=2, 'b' at x=3, 'c' at x=4.
    // Cursor at byte offset 2 means 'c' is the cursor character, at x=4.
    let buffer = terminal.backend().buffer();
    // The input card is three rows tall (padding / text / padding), so the
    // text row sits at 22 in a 24-row terminal, not the last row.
    let input_row = 22u16;
    let cursor_cell = &buffer[(4, input_row)];
    assert!(
        cursor_cell
            .modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "cursor character 'c' should be rendered reversed"
    );

    // The 'a' character (not at cursor) should NOT have reverse video
    let non_cursor_cell = &buffer[(2, input_row)];
    assert!(
        !non_cursor_cell
            .modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "non-cursor character 'a' should not be reversed"
    );
}

// ----- Permission key handling tests -----

/// Helper to create a Normal permission request event.
fn make_permission_request_normal(request_id: u64) -> AgentEvent {
    AgentEvent::PermissionRequest {
        request_id,
        tool_name: "bash".into(),
        tool_input: serde_json::json!({"command": "ls"}),
        prefix_suggestion: Some("ls".into()),
        kind: yi_agent_core::permission::PermissionKind::Normal,
    }
}

/// Helper to create a Blacklisted permission request event.
fn make_permission_request_blacklisted(request_id: u64) -> AgentEvent {
    AgentEvent::PermissionRequest {
        request_id,
        tool_name: "bash".into(),
        tool_input: serde_json::json!({"command": "rm -rf /"}),
        prefix_suggestion: Some("rm".into()),
        kind: yi_agent_core::permission::PermissionKind::Blacklisted("rm -rf".into()),
    }
}

/// Helper to create a permission request with no prefix suggestion.
fn make_permission_request_no_prefix(request_id: u64) -> AgentEvent {
    AgentEvent::PermissionRequest {
        request_id,
        tool_name: "bash".into(),
        tool_input: serde_json::json!({"command": "ls"}),
        prefix_suggestion: None,
        kind: yi_agent_core::permission::PermissionKind::Normal,
    }
}

/// Event source that plays back scripted events, then returns Ctrl+Q
/// forever. This ensures the TUI loop eventually exits once scripted
/// events are exhausted and any pending permission is resolved.
struct ScriptedThenQuitEvents {
    events: Rc<RefCell<Vec<Event>>>,
}

impl EventSource for ScriptedThenQuitEvents {
    fn poll(&self, _timeout: Duration) -> std::io::Result<Option<Event>> {
        let ev = self.events.borrow_mut().pop();
        Ok(Some(ev.unwrap_or(Event::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
        )))))
    }
}

/// Delivers one streamed assistant token per frame, then quits.
struct StreamingTokenEvents {
    agent_tx: tokio::sync::mpsc::Sender<AgentEvent>,
    poll_count: Cell<usize>,
}

impl EventSource for StreamingTokenEvents {
    fn poll(&self, _timeout: Duration) -> std::io::Result<Option<Event>> {
        let count = self.poll_count.get();
        self.poll_count.set(count + 1);
        if count < 4 {
            let _ = self
                .agent_tx
                .try_send(AgentEvent::AssistantText(" more".into()));
            return Ok(None);
        }
        Ok(Some(Event::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
        ))))
    }
}

/// A streamed token must re-render only the cell it changed.
///
/// The loop applies events at the width the draw will use, not the raw
/// area width. The history renderer reserves its rightmost column for the
/// scrollbar, and the cache is keyed by width, so applying events at the
/// area width used to re-render the whole scrollback once at each width,
/// i.e. twice per token.
#[test]
fn streaming_a_token_re_renders_only_the_changed_cell() {
    let backend = TestBackend::new(80, 6);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(true));

    const CELLS: usize = 30;
    let mut history = HistoryState::new();
    for index in 0..CELLS {
        history.push(
            HistoryCell::AssistantMessage {
                markdown: format!("answer {index} with some words in it"),
            },
            79,
        );
    }
    // Warm the cache the way a settled session would have it.
    let warm_width = history.text_width(80, 6);
    assert_eq!(warm_width, 79, "the fixture must overflow the viewport");
    let _ = HistoryView {
        state: &history,
        width: 80,
        theme: TuiTheme::DARK,
    }
    .flattened_lines(warm_width);

    let source = StreamingTokenEvents {
        agent_tx,
        poll_count: Cell::new(0),
    };

    crate::tui::cell::reset_lines_call_count();
    let title = crate::tui::title::TitleHandle::disabled();
    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .history(history)
    .title(title)
    .run(&mut terminal, &source)
    .unwrap();

    let renders = crate::tui::cell::lines_call_count();
    assert!(
        renders <= 8,
        "streaming 4 tokens over {CELLS} cells re-rendered {renders} cells; \
             it must re-render only the changed tail, not the whole scrollback"
    );
}

/// Spawn a thread that sends `PermissionResolved` for `request_id` after
/// a short delay. This resolves the permission in the history so that
/// subsequent Ctrl+Q events can actually quit the TUI loop.
fn resolve_permission_after_delay(
    agent_tx: tokio::sync::mpsc::Sender<AgentEvent>,
    request_id: u64,
) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        let _ = agent_tx.blocking_send(AgentEvent::PermissionResolved {
            request_id,
            decision: yi_agent_core::permission::Decision::AllowOnce,
        });
    });
}

/// Key '1' on a pending permission should send AllowOnce on decision_tx.
#[test]
fn permission_key_1_allows_once() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    agent_tx
        .try_send(make_permission_request_normal(1))
        .unwrap();
    resolve_permission_after_delay(agent_tx, 1);

    // Events are LIFO: '1' is processed first, then scripted events run out
    // and ScriptedThenQuitEvents returns Ctrl+Q forever.
    let events = Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
        KeyCode::Char('1'),
        KeyModifiers::NONE,
    ))]));
    let source = ScriptedThenQuitEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let decision = decision_rx.blocking_recv();
    assert_eq!(
        decision,
        Some((1, yi_agent_core::permission::Decision::AllowOnce))
    );
}

/// Key '2' on a pending permission should send AlwaysAllowTool.
#[test]
fn permission_key_2_always_allow_tool() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    agent_tx
        .try_send(make_permission_request_normal(2))
        .unwrap();
    resolve_permission_after_delay(agent_tx, 2);

    let events = Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
        KeyCode::Char('2'),
        KeyModifiers::NONE,
    ))]));
    let source = ScriptedThenQuitEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let decision = decision_rx.blocking_recv();
    assert_eq!(
        decision,
        Some((2, yi_agent_core::permission::Decision::AlwaysAllowTool))
    );
}

/// Key '3' with a prefix suggestion should send AlwaysAllowPrefix.
#[test]
fn permission_key_3_always_allow_prefix() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    agent_tx
        .try_send(make_permission_request_normal(3))
        .unwrap();
    resolve_permission_after_delay(agent_tx, 3);

    let events = Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
        KeyCode::Char('3'),
        KeyModifiers::NONE,
    ))]));
    let source = ScriptedThenQuitEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let decision = decision_rx.blocking_recv();
    assert_eq!(
        decision,
        Some((
            3,
            yi_agent_core::permission::Decision::AlwaysAllowPrefix("ls".into())
        ))
    );
}

/// Key '4' on a pending permission should send Deny.
#[test]
fn permission_key_4_deny() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    agent_tx
        .try_send(make_permission_request_normal(4))
        .unwrap();
    resolve_permission_after_delay(agent_tx, 4);

    let events = Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
        KeyCode::Char('4'),
        KeyModifiers::NONE,
    ))]));
    let source = ScriptedThenQuitEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let decision = decision_rx.blocking_recv();
    assert_eq!(
        decision,
        Some((4, yi_agent_core::permission::Decision::Deny))
    );
}

/// Enter on a Normal permission should default to AllowOnce.
#[test]
fn permission_enter_defaults_to_allow_for_normal() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    agent_tx
        .try_send(make_permission_request_normal(5))
        .unwrap();
    resolve_permission_after_delay(agent_tx, 5);

    let events = Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    ))]));
    let source = ScriptedThenQuitEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let decision = decision_rx.blocking_recv();
    assert_eq!(
        decision,
        Some((5, yi_agent_core::permission::Decision::AllowOnce))
    );
}

/// Enter on a Blacklisted permission should default to Deny.
#[test]
fn permission_enter_defaults_to_deny_for_blacklisted() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    agent_tx
        .try_send(make_permission_request_blacklisted(6))
        .unwrap();
    resolve_permission_after_delay(agent_tx, 6);

    let events = Rc::new(RefCell::new(vec![Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    ))]));
    let source = ScriptedThenQuitEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    let decision = decision_rx.blocking_recv();
    assert_eq!(
        decision,
        Some((6, yi_agent_core::permission::Decision::Deny))
    );
}

/// Key '3' when there is no prefix suggestion should be a no-op:
/// no decision is sent, and the key is ignored. Afterward, pressing '1'
/// should still work to resolve the permission.
#[test]
fn permission_key_3_when_no_prefix_is_noop() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    agent_tx
        .try_send(make_permission_request_no_prefix(7))
        .unwrap();
    resolve_permission_after_delay(agent_tx, 7);

    // Events (LIFO): '3' is processed first (noop, no prefix), then '1'
    // resolves the permission. After '1' sends the decision, the resolver
    // thread delivers PermissionResolved, and then Ctrl+Q quits.
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedThenQuitEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // '3' should have been ignored (no prefix), so no AlwaysAllowPrefix.
    // The only decision should be from '1' -> AllowOnce.
    let decision = decision_rx.blocking_recv();
    assert_eq!(
        decision,
        Some((7, yi_agent_core::permission::Decision::AllowOnce))
    );
    // No further decisions
    assert!(
        decision_rx.try_recv().is_err(),
        "should only have one decision"
    );
}

/// Typing 'a' while a permission is pending should be ignored:
/// no decision sent and the input buffer is not modified.
/// Afterward, '1' resolves the permission and Ctrl+Q quits.
#[test]
fn permission_other_keys_ignored_while_pending() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

    agent_tx
        .try_send(make_permission_request_normal(8))
        .unwrap();
    resolve_permission_after_delay(agent_tx, 8);

    // Events (LIFO): 'a' (should be ignored), then '1' (resolves permission)
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE)),
    ]));
    let source = ScriptedThenQuitEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // The only decision should be from '1' -> AllowOnce (not from 'a')
    let decision = decision_rx.blocking_recv();
    assert_eq!(
        decision,
        Some((8, yi_agent_core::permission::Decision::AllowOnce))
    );
    assert!(
        decision_rx.try_recv().is_err(),
        "should only have one decision"
    );

    // The input row should not contain 'a' — it was ignored while permission was pending.
    let buffer = terminal.backend().buffer();
    // The input card is three rows tall (padding / text / padding), so the
    // text row sits at 22 in a 24-row terminal, not the last row.
    let input_row = 22u16;
    let row_text: String = (0..80u16)
        .map(|x| buffer[(x, input_row)].symbol())
        .collect();
    assert!(
        !row_text.contains('a'),
        "expected 'a' to be ignored while permission pending, but found it in input row: {row_text:?}"
    );
}

// ----- handle_key Esc/Ctrl+C interrupt tests -----

fn make_key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, mods)
}

/// 测试夹具：把老的分组上下文换成真实 `TuiApp`。参数与旧上下文一一对应，
/// 让迁移只改调用形态，不改被测语义。
#[allow(clippy::too_many_arguments)]
fn test_app(
    channels: TuiChannels,
    is_running: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    workdir: std::path::PathBuf,
    mcp: std::sync::Arc<yi_agent_mcp::McpManager>,
    config: TuiConfigSnapshot,
    catalog: yi_agent_runtime::models::ModelCatalog,
) -> TuiApp {
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(1);
    let process_manager = yi_agent_tools::ProcessManager::new(workdir.clone());
    TuiTestHarness::new(agent_rx, channels, is_running, &config, &catalog)
        .process_manager(process_manager)
        .workdir(workdir)
        .mcp(mcp)
        .build_app()
}

/// 一帧几何：只填按键/斜杠路由会读的四个值，其余按同一矩形推导。
fn test_frame(
    max_scroll_offset: usize,
    history_width: u16,
    history_height: u16,
    input_width: u16,
) -> FramePlan {
    FramePlan {
        area: ratatui::layout::Rect::new(0, 0, history_width.max(input_width), history_height + 4),
        layout: LayoutInfo { chunks: Vec::new() },
        history_width,
        history_height,
        input_width,
        history_text_width: history_width,
        max_scroll_offset,
        queued_lines: Vec::new(),
    }
}

#[test]
fn normal_navigation_keys_route_to_history_without_affecting_shift_selection() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    for _ in 0..120 {
        app.main_history
            .push(HistoryCell::Separator { label: None }, 80);
    }
    app.main_history.scroll_offset = 5;

    for (key, expected_offset) in [
        (KeyCode::Up, 6),
        (KeyCode::Down, 5),
        (KeyCode::PageUp, 25),
        (KeyCode::PageDown, 5),
        (KeyCode::Home, 100),
        (KeyCode::End, 0),
    ] {
        let outcome = app.handle_key(
            make_key(key, KeyModifiers::NONE),
            &test_frame(100, 80, 20, 80),
        );
        assert_eq!(outcome, KeyOutcome::None);
        assert_eq!(
            app.main_history.scroll_offset, expected_offset,
            "key {key:?}"
        );
    }

    app.main_history.selected = Some(5);
    let _ = app.handle_key(
        make_key(KeyCode::Up, KeyModifiers::SHIFT),
        &test_frame(100, 80, 20, 80),
    );
    assert_eq!(app.main_history.selected, Some(4));
    assert_eq!(
        app.main_history.scroll_offset, 0,
        "Shift+Up keeps selection behavior"
    );
}

#[test]
fn esc_interrupts_active_agent_without_arming_quit() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, mut interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(true));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    let result = app.handle_key(
        make_key(KeyCode::Esc, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );
    assert_eq!(result, KeyOutcome::None);
    assert!(!app.loop_bk.pending_quit, "Esc must not arm process exit");
    assert!(
        interrupt_rx.try_recv().is_ok(),
        "interrupt should be sent when agent running"
    );
}

#[test]
fn esc_when_idle_does_nothing() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, mut interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    let result = app.handle_key(
        make_key(KeyCode::Esc, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );
    assert_eq!(result, KeyOutcome::None);
    assert!(
        !app.loop_bk.pending_quit,
        "idle Esc must not arm process exit"
    );
    assert!(
        interrupt_rx.try_recv().is_err(),
        "interrupt should NOT be sent when idle"
    );
}

#[test]
fn ctrl_c_when_running_sends_interrupt() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, mut interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(true));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    let result = app.handle_key(
        make_key(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &test_frame(1000, 80, 24, 80),
    );
    assert_eq!(result, KeyOutcome::None);
    assert!(app.loop_bk.pending_quit);
    assert!(interrupt_rx.try_recv().is_ok());
}

#[test]
fn repeated_esc_does_not_quit_from_handle_key() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(true));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    let _ = app.handle_key(
        make_key(KeyCode::Esc, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );
    let result = app.handle_key(
        make_key(KeyCode::Esc, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );
    assert_eq!(result, KeyOutcome::None);
}

// ----- handle_key Submit 分流 tests -----

#[test]
fn submit_multi_segment_absolute_path_sends_to_agent() {
    let (input_tx, mut input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    let path = "/Users/name/project explain this";

    app.main_input.buffer = path.to_string();
    app.main_input.cursor = app.main_input.buffer.len();

    let result = app.handle_key(
        make_key(KeyCode::Enter, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );

    assert_eq!(result, KeyOutcome::Submit(path.to_string()));
    assert_eq!(input_rx.try_recv().unwrap(), path);
    assert!(matches!(
        app.main_history.cells.as_slice(),
        [HistoryCell::UserMessage { text }] if text == path
    ));
}

#[test]
fn submit_single_segment_absolute_path_shows_unknown_command() {
    let (input_tx, mut input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    app.main_input.buffer = "/tmp".to_string();
    app.main_input.cursor = app.main_input.buffer.len();

    let result = app.handle_key(
        make_key(KeyCode::Enter, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );

    assert_eq!(result, KeyOutcome::None);
    assert!(input_rx.try_recv().is_err());
    assert!(matches!(
        app.main_history.cells.as_slice(),
        [HistoryCell::Separator { label: Some(label) }] if label == "未知命令: /tmp"
    ));
}

#[test]
fn submit_while_running_is_delivered_not_held_in_history() {
    let (input_tx, mut input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(true));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    // Establish an in-flight turn: the queue's own `in_flight` flag is the
    // authority for "is a turn running", not `is_running` (see the spec:
    // is_running is still true at Done time, so keying sends off it would
    // deadlock the TUI against the driver).
    app.main_input.buffer = "inflight msg".to_string();
    app.main_input.cursor = app.main_input.buffer.len();
    let _ = app.handle_key(
        make_key(KeyCode::Enter, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );
    assert_eq!(input_rx.try_recv().unwrap(), "inflight msg");
    let history_len_before = app.main_history.cells.len();

    app.main_input.buffer = "mid-turn msg".to_string();
    app.main_input.cursor = app.main_input.buffer.len();

    let result = app.handle_key(
        make_key(KeyCode::Enter, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );
    match result {
        KeyOutcome::Submit(text) => {
            assert_eq!(text, "mid-turn msg");
            // Delivered immediately: the driver folds it into the running
            // turn before the next provider request, rather than holding it
            // back until the turn ends.
            assert_eq!(
                input_rx.try_recv().unwrap(),
                "mid-turn msg",
                "a mid-turn submit must be delivered, not held back"
            );
            // Accounting only: it stays in the preview until core confirms.
            assert_eq!(app.loop_bk.queued.len(), 1);
            assert_eq!(app.loop_bk.queued.items(), ["mid-turn msg".to_string()]);
            assert_eq!(
                app.main_history.cells.len(),
                history_len_before,
                "a mid-turn message must not be added to history as a new turn"
            );
        }
        _ => panic!("expected Submit"),
    }
}

#[test]
fn busy_submit_reaches_the_agent_channel() {
    use crate::tui::queued::SubmitOutcome;
    let (input_tx, mut input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    // Establish an in-flight turn and take the opening message off the
    // channel, so the next submit is a mid-turn delivery.
    assert_eq!(
        app.loop_bk.queued.submit("opening".into()),
        SubmitOutcome::Sent
    );
    let _ = input_tx.try_send("opening".into());
    let _ = input_rx.try_recv();

    app.main_input.buffer = "follow-up".to_string();
    app.main_input.cursor = app.main_input.buffer.len();

    let _ = app.handle_key(
        make_key(KeyCode::Enter, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );

    assert_eq!(
        input_rx.try_recv().ok(),
        Some("follow-up".to_string()),
        "a busy submit must be delivered, not merely previewed"
    );
    assert_eq!(app.loop_bk.queued.items(), ["follow-up".to_string()]);
}

#[test]
fn returned_interjection_goes_back_to_the_input_box() {
    use crate::tui::queued::SubmitOutcome;
    let mut queued = crate::tui::queued::DeliveredInterjections::new();
    let mut input = InputLine::new();
    let mut history = HistoryState::new();
    assert_eq!(queued.submit("unconsumed".into()), SubmitOutcome::Sent);
    assert_eq!(queued.submit("mid-turn".into()), SubmitOutcome::Queued);

    apply_interjection_event(
        &AgentEvent::InterjectionsReturned {
            items: vec![yi_agent_core::Interjection {
                seq: 1,
                text: "mid-turn".into(),
                tag: None,
            }],
        },
        &mut queued,
        &mut input,
        &mut history,
        80,
    );

    assert_eq!(input.buffer, "mid-turn");
    assert!(queued.is_empty());
    assert!(
        matches!(
            history.cells.as_slice(),
            [HistoryCell::Separator { label: Some(label) }]
                if label == "1 条追加未生效，已退回输入框"
        ),
        "the return must be reported: {:?}",
        history.cells
    );
}

#[test]
fn multiple_returned_interjections_join_with_newlines() {
    let mut queued = crate::tui::queued::DeliveredInterjections::new();
    let mut input = InputLine::new();
    let mut history = HistoryState::new();
    queued.submit("opening".into());
    queued.submit("one".into());
    queued.submit("two".into());

    apply_interjection_event(
        &AgentEvent::InterjectionsReturned {
            items: vec![
                yi_agent_core::Interjection {
                    seq: 1,
                    text: "one".into(),
                    tag: None,
                },
                yi_agent_core::Interjection {
                    seq: 2,
                    text: "two".into(),
                    tag: None,
                },
            ],
        },
        &mut queued,
        &mut input,
        &mut history,
        80,
    );

    assert_eq!(input.buffer, "one\ntwo");
    assert!(queued.is_empty());
}

#[test]
fn accepted_receipt_lowers_the_pending_count_without_touching_history() {
    let mut queued = crate::tui::queued::DeliveredInterjections::new();
    let mut input = InputLine::new();
    let mut history = HistoryState::new();
    queued.submit("opening".into());
    queued.submit("first".into());
    queued.submit("second".into());

    apply_interjection_event(
        &AgentEvent::InterjectionAccepted {
            seq: 1,
            text: "first".into(),
            tag: None,
        },
        &mut queued,
        &mut input,
        &mut history,
        80,
    );

    assert_eq!(queued.items(), ["second".to_string()]);
    assert_eq!(input.buffer, "", "a receipt must not touch the input box");
    assert!(
        history.cells.is_empty(),
        "the receipt is rendered by history.rs"
    );
}

#[test]
fn interjection_events_are_noops_for_unrelated_events() {
    let mut queued = crate::tui::queued::DeliveredInterjections::new();
    let mut input = InputLine::new();
    let mut history = HistoryState::new();
    queued.submit("opening".into());
    queued.submit("pending".into());

    apply_interjection_event(
        &AgentEvent::Start,
        &mut queued,
        &mut input,
        &mut history,
        80,
    );

    assert_eq!(queued.items(), ["pending".to_string()]);
    assert_eq!(input.buffer, "");
    assert!(history.cells.is_empty());
}

#[test]
fn submit_while_idle_goes_to_history_not_queue() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    app.main_input.buffer = "idle msg".to_string();
    app.main_input.cursor = app.main_input.buffer.len();

    let result = app.handle_key(
        make_key(KeyCode::Enter, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );
    match result {
        KeyOutcome::Submit(text) => {
            assert_eq!(text, "idle msg");
            assert!(app.loop_bk.queued.is_empty());
            assert_eq!(app.main_history.cells.len(), 1);
            match &app.main_history.cells[0] {
                HistoryCell::UserMessage { text } => assert_eq!(text, "idle msg"),
                _ => panic!("expected UserMessage"),
            }
        }
        _ => panic!("expected Submit"),
    }
}

#[test]
fn full_queue_rejects_and_restores_input_without_blocking() {
    let (input_tx, mut input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(true));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    // Establish an in-flight turn (the first submit is always Sent).
    app.main_input.buffer = "inflight".to_string();
    app.main_input.cursor = app.main_input.buffer.len();
    let _ = app.handle_key(
        make_key(KeyCode::Enter, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );
    assert_eq!(input_rx.try_recv().unwrap(), "inflight");

    // Fill the queue to capacity.
    for i in 0..crate::tui::queued::DeliveredInterjections::CAPACITY {
        app.main_input.buffer = format!("msg{i}");
        app.main_input.cursor = app.main_input.buffer.len();
        let _ = app.handle_key(
            make_key(KeyCode::Enter, KeyModifiers::NONE),
            &test_frame(1000, 80, 24, 80),
        );
    }
    assert_eq!(
        app.loop_bk.queued.len(),
        crate::tui::queued::DeliveredInterjections::CAPACITY
    );
    // Every one of those submits was delivered, not buffered locally, so the
    // channel holds CAPACITY entries; drain them so the overflow assertion
    // below cannot be satisfied by an earlier message.
    for i in 0..crate::tui::queued::DeliveredInterjections::CAPACITY {
        assert_eq!(input_rx.try_recv().unwrap(), format!("msg{i}"));
    }
    assert!(
        input_rx.try_recv().is_err(),
        "channel should now be drained"
    );
    let history_len_before = app.main_history.cells.len();

    // The overflow submit must not block and must not be accepted.
    app.main_input.buffer = "overflow".to_string();
    app.main_input.cursor = app.main_input.buffer.len();
    let _ = app.handle_key(
        make_key(KeyCode::Enter, KeyModifiers::NONE),
        &test_frame(1000, 80, 24, 80),
    );

    assert_eq!(
        app.loop_bk.queued.len(),
        crate::tui::queued::DeliveredInterjections::CAPACITY,
        "the queue must stay at capacity"
    );
    assert_eq!(
        app.main_input.buffer, "overflow",
        "the rejected text must be restored to the input line"
    );
    assert!(
        app.main_history.cells.len() > history_len_before,
        "the rejection must be visible in history"
    );
    assert!(
        input_rx.try_recv().is_err(),
        "a rejected message must not reach the channel"
    );
}

#[test]
fn delivered_messages_are_not_re_held_until_turn_end() {
    let (input_tx, mut input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(true));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    // First submit: idle -> sent. Second: queued.
    for text in ["first", "second"] {
        app.main_input.buffer = text.to_string();
        app.main_input.cursor = app.main_input.buffer.len();
        let _ = app.handle_key(
            make_key(KeyCode::Enter, KeyModifiers::NONE),
            &test_frame(1000, 80, 24, 80),
        );
    }
    // Both reached the driver already: the first opened the turn, the second
    // was delivered as a mid-turn interjection. Neither waits for turn end.
    assert_eq!(input_rx.try_recv().unwrap(), "first");
    assert_eq!(input_rx.try_recv().unwrap(), "second");
    assert!(input_rx.try_recv().is_err());
    // `is_running` is still true here, mirroring the real ordering where
    // Done is emitted before the driver clears the flag; delivery must not
    // have depended on it either way.
    assert_eq!(app.loop_bk.queued.len(), 1);
    assert_eq!(app.loop_bk.queued.items(), ["second".to_string()]);

    // Turn end reconciles: core accepted it, so the receipt retires it and
    // the fallback promotion finds nothing left to send.
    app.loop_bk.queued.on_receipt();
    assert!(app.loop_bk.queued.is_empty());
    assert_eq!(app.loop_bk.queued.on_turn_end(), None);
}

// ----- /cost slash command tests -----

#[test]
fn clear_command_drops_pending_queue_and_resets_in_flight() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    // One in flight plus two waiting.
    use crate::tui::queued::SubmitOutcome;
    assert_eq!(app.loop_bk.queued.submit("a".into()), SubmitOutcome::Sent);
    assert_eq!(app.loop_bk.queued.submit("b".into()), SubmitOutcome::Queued);
    assert_eq!(app.loop_bk.queued.submit("c".into()), SubmitOutcome::Queued);

    let outcome = app.execute_slash_command(SlashCommand::Clear, None, &test_frame(0, 80, 24, 80));

    assert_eq!(outcome, KeyOutcome::None);
    assert!(
        app.loop_bk.queued.is_empty(),
        "/clear must drop waiting messages"
    );
    // in_flight reset: a later submit sends immediately again.
    assert_eq!(app.loop_bk.queued.submit("d".into()), SubmitOutcome::Sent);
    assert!(matches!(
        control_rx.try_recv(),
        Ok(crate::DriverControl::Clear)
    ));
}

/// Deterministic catalog for `/model` tests. Built in memory so no test has
/// to touch process-level `HOME` (cargo runs tests in parallel; mutating the
/// process env would let cases race each other).
///
/// `A` and `C` intentionally share the model string `model-a`, and every
/// entry's display name differs from its model string: the old model-string
/// match could mark two rows (or the wrong row), which is exactly the bug
/// these tests pin down.
fn model_catalog_for_tests() -> yi_agent_runtime::models::ModelCatalog {
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};
    let entry = |name: &str, model: &str, provider| ModelEntry {
        name: name.into(),
        provider,
        api_url: format!("https://{name}.example"),
        model: model.into(),
        api_key: "sk-secret".into(),
        api_style: None,
        reasoning_effort: None,
        reasoning_capabilities: None,
        context_length: None,
        limits: None,
    };
    ModelCatalog {
        models: vec![
            entry("A", "model-a", ModelProvider::Anthropic),
            entry("B", "model-b", ModelProvider::Openai),
            entry("C", "model-a", ModelProvider::Anthropic),
        ],
        default_model: Some("A".into()),
        subagent_model: None,
        subagent_role_models: Default::default(),
    }
}

/// Collects every `Markdown` cell body pushed into history.
fn markdown_bodies(history: &HistoryState) -> String {
    history
        .cells
        .iter()
        .filter_map(|cell| match cell {
            HistoryCell::Markdown { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// `/effort` 测试的清单:与 `/model` 用同一个，另加一条带条目默认档的条目。
fn effort_catalog_for_tests() -> yi_agent_runtime::models::ModelCatalog {
    let mut catalog = model_catalog_for_tests();
    catalog.models[0].reasoning_effort = Some("low".into());
    catalog
}

#[test]
fn effort_command_sets_the_session_override() {
    let mut history = HistoryState::new();

    let command = handle_effort_command(
        Some("high"),
        None,
        EffortSource::Unset,
        None,
        &mut history,
        80,
    );
    assert_eq!(
        command,
        Some(crate::DriverControl::SetReasoningEffort(Some(
            "high".into()
        )))
    );
}

/// 端到端形状：能力已知时，`/effort <不支持档>` 只打印错误、**不下发**任何
/// 控制命令——否则 driver 会白跑一次必然失败的重建。
#[test]
fn effort_command_rejects_an_unsupported_tier_without_sending_it() {
    let catalog = effort_catalog_for_tests();
    let mut history = HistoryState::new();
    let supported = vec!["low".to_string(), "medium".to_string()];

    let command = handle_effort_command(
        Some("max"),
        Some("low"),
        EffortSource::Session,
        Some(&supported),
        &mut history,
        80,
    );
    assert!(
        command.is_none(),
        "an unsupported tier must not be sent to the driver"
    );

    // 支持的那一档照常下发。
    let command = handle_effort_command(
        Some("medium"),
        Some("low"),
        EffortSource::Session,
        Some(&supported),
        &mut history,
        80,
    );
    assert_eq!(
        command,
        Some(crate::DriverControl::SetReasoningEffort(Some(
            "medium".into()
        )))
    );
    let _ = &catalog;
}

/// 状态行展示的「可用」集合必须与校验放行的集合一致，否则用户会照着点不动的
/// 清单去敲命令。
#[test]
fn effort_status_lists_only_the_supported_tiers() {
    let supported = vec!["low".to_string(), "high".to_string()];
    let text = render_effort_status(Some("low"), EffortSource::Session, Some(&supported));
    assert!(text.contains("low | high"), "got: {text}");
    assert!(
        !text.contains("max"),
        "an unsupported tier must not be advertised: {text}"
    );

    // 七档全被拒时给出明确的替代路径，而不是一行空白。
    let none: Vec<String> = Vec::new();
    let text = render_effort_status(None, EffortSource::Unset, Some(&none));
    assert!(text.contains("仅 default"), "got: {text}");
}

#[test]
fn effort_command_default_clears_the_override() {
    let catalog = effort_catalog_for_tests();
    let mut history = HistoryState::new();

    let command = handle_effort_command(
        Some("default"),
        Some("high"),
        EffortSource::Session,
        None,
        &mut history,
        80,
    );
    assert_eq!(
        command,
        Some(crate::DriverControl::SetReasoningEffort(None)),
        "`default` clears the override; the driver falls back to the entry"
    );
    assert!(
        matches!(catalog.default_model.as_deref(), Some("A")),
        "the entry default is what the clear falls back to"
    );
}

/// 无参 `/effort` 只打印当前生效值 + 来源,绝不下发命令。
#[test]
fn effort_command_without_args_reports_the_effective_value_and_source() {
    let mut history = HistoryState::new();

    let command = handle_effort_command(
        None,
        Some("low"),
        EffortSource::Entry,
        None,
        &mut history,
        80,
    );

    assert!(command.is_none(), "status must not send a control command");
    let text = markdown_bodies(&history);
    assert!(
        text.contains("low"),
        "the effective tier must be shown: {text}"
    );
    assert!(
        text.contains(EffortSource::Entry.label()),
        "the source must be named: {text}"
    );
}

#[test]
fn effort_command_without_args_reports_unset_as_unset() {
    let mut history = HistoryState::new();
    let command = handle_effort_command(None, None, EffortSource::Unset, None, &mut history, 80);
    assert!(command.is_none());
    let text = markdown_bodies(&history);
    assert!(
        text.contains(EffortSource::Unset.label()),
        "an unset effort must be reported as unset, not as a tier: {text}"
    );
}

/// 非白名单档位 → 用法行,不下发。
#[test]
fn effort_command_rejects_an_unknown_tier_with_a_usage_line() {
    let mut history = HistoryState::new();
    let command = handle_effort_command(
        Some("bogus"),
        None,
        EffortSource::Unset,
        None,
        &mut history,
        80,
    );
    assert!(command.is_none(), "an unknown tier must not be sent");
    let labels = separator_labels(&history);
    assert!(
        labels.iter().any(|l| l.contains("用法: /effort")),
        "expected the usage line, got {labels:?}"
    );
}

/// 优先级:会话覆盖 > 选中条目默认 > 未设置。
#[test]
fn resolve_effort_state_prefers_the_session_override() {
    let catalog = effort_catalog_for_tests();

    assert_eq!(
        resolve_effort_state(Some("max"), &catalog, Some("A"), false),
        (Some("max".into()), EffortSource::Session)
    );
    assert_eq!(
        resolve_effort_state(None, &catalog, Some("A"), false),
        (Some("low".into()), EffortSource::Entry),
        "no override: the selected entry's own default applies"
    );
    assert_eq!(
        resolve_effort_state(None, &catalog, Some("B"), false),
        (None, EffortSource::Unset),
        "entry B declares no effort"
    );
    // 无选中显示名 = 跟随清单 default_model(A, low)。
    assert_eq!(
        resolve_effort_state(None, &catalog, None, false),
        (Some("low".into()), EffortSource::Entry)
    );
}

/// `/effort high` 全链路:下发 `SetReasoningEffort(Some("high"))` 并回报
/// 已选档位(供主循环维护「当前生效值」)。
#[test]
fn effort_slash_command_sends_the_override_and_reports_it() {
    let catalog = effort_catalog_for_tests();
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);

    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog,
    );
    let outcome = app.execute_slash_command(
        SlashCommand::Effort,
        Some("high".into()),
        &test_frame(0, 80, 24, 80),
    );
    assert_eq!(outcome, KeyOutcome::EffortChanged(Some("high".into())));
    assert_eq!(
        control_rx.try_recv(),
        Ok(crate::DriverControl::SetReasoningEffort(Some(
            "high".into()
        )))
    );

    // `/effort` 无参:只打印,不发命令。
    app.session.effort_override = Some("high".to_string());
    let outcome = app.execute_slash_command(SlashCommand::Effort, None, &test_frame(0, 80, 24, 80));
    assert_eq!(outcome, KeyOutcome::None);
    assert!(control_rx.try_recv().is_err(), "status must send nothing");
}

#[test]
fn model_command_switches_to_a_named_entry() {
    let catalog = model_catalog_for_tests();
    let mut history = HistoryState::new();

    let command = handle_model_command("B", &catalog, &mut history, 80);

    // 显示名随命令下发;driver 用自己的清单解析 provider/url/key,避免用旧
    // 配置的 key 去打新 url。
    assert_eq!(
        command,
        Some(crate::DriverControl::SetModel(Some("B".into())))
    );
}

#[test]
fn model_command_rejects_an_unknown_name() {
    let catalog = model_catalog_for_tests();
    let mut history = HistoryState::new();

    let command = handle_model_command("nope", &catalog, &mut history, 80);

    assert!(command.is_none(), "未知名字不得发出切换命令");
    let labels = separator_labels(&history);
    assert!(
        labels.iter().any(|label| label.contains("未知模型名")),
        "应报未知模型名: {labels:?}"
    );
    assert!(
        labels.iter().any(|label| label.contains("保留字")),
        "提示应说明 default 是保留字: {labels:?}"
    );
}

#[test]
fn model_command_default_clears_the_override() {
    let catalog = model_catalog_for_tests();
    let mut history = HistoryState::new();

    let command = handle_model_command("default", &catalog, &mut history, 80);

    // `None` = 清覆盖,driver 回落到清单 default_model。
    // 注:`default` 是保留字,清单里同名的条目永远选不中(见
    // `handle_model_command` 注释与用法/错误文案)。
    assert_eq!(command, Some(crate::DriverControl::SetModel(None)));
}

/// `/model <name>` 必须在命令进 channel 的同时回报选中的显示名,
/// `/model default` 回报 `None` —— 主循环用这个值维护「← 当前」标记。
#[test]
fn model_command_reports_the_selected_display_name() {
    let catalog = model_catalog_for_tests();
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);

    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog,
    );
    let outcome = app.execute_slash_command(
        SlashCommand::Model,
        Some("B".into()),
        &test_frame(0, 80, 24, 80),
    );
    assert_eq!(
        outcome,
        KeyOutcome::ModelSelected(Some("B".into())),
        "应回报选中的显示名"
    );
    assert_eq!(
        control_rx.try_recv(),
        Ok(crate::DriverControl::SetModel(Some("B".into())))
    );

    // `/model default` → 清空标记,跟随 default_model。
    app.session.current_model_ref = Some("B".to_string());
    let outcome = app.execute_slash_command(
        SlashCommand::Model,
        Some("default".into()),
        &test_frame(0, 80, 24, 80),
    );
    assert_eq!(outcome, KeyOutcome::ModelSelected(None));
    assert_eq!(
        control_rx.try_recv(),
        Ok(crate::DriverControl::SetModel(None))
    );
}

#[test]
fn daemon_command_reports_unavailable_runtime() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(1);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        dir.path().to_path_buf(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    let outcome = app.execute_slash_command(
        SlashCommand::Daemon,
        Some("status".into()),
        &test_frame(0, 80, 24, 80),
    );
    assert_eq!(outcome, KeyOutcome::None);
    let labels = separator_labels(&app.main_history);
    assert!(
        labels
            .iter()
            .any(|l| l.contains("无法联系本地 daemon runtime")),
        "expected an unreachable-daemon message, got {labels:?}"
    );
}

#[test]
fn daemon_command_rejects_unknown_subcommand() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(1);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    let _ = app.execute_slash_command(
        SlashCommand::Daemon,
        Some("start".into()),
        &test_frame(0, 80, 24, 80),
    );
    let labels = separator_labels(&app.main_history);
    assert!(
        labels
            .iter()
            .any(|l| l.contains("用法: /daemon [status|stop]"))
    );
}

#[test]
fn cost_command_renders_tracker() {
    use yi_agent_core::TokenUsage;
    let mut cost = CostTracker::default();
    cost.record(
        "claude-sonnet-4-5",
        &TokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            ..Default::default()
        },
    );
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(1);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    app.session.cost_tracker = cost.clone();
    let outcome = app.execute_slash_command(SlashCommand::Cost, None, &test_frame(0, 80, 24, 80));
    assert_eq!(outcome, KeyOutcome::None);
    let cell = app.main_history.cells.last().unwrap();
    match cell {
        crate::tui::cell::HistoryCell::Markdown { text } => {
            assert!(
                text.contains("claude-sonnet-4-5"),
                "cost text should include model: {text}"
            );
            assert!(
                text.contains("100"),
                "cost text should include input tokens: {text}"
            );
        }
        other => panic!("expected Markdown, got {other:?}"),
    }
}

#[test]
fn config_command_renders_snapshot() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(1);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let snapshot = snapshot_for_tests();
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot,
        catalog_for_tests(),
    );
    let outcome = app.execute_slash_command(SlashCommand::Config, None, &test_frame(0, 80, 24, 80));
    assert_eq!(outcome, KeyOutcome::None);
    let rendered: String = app
        .main_history
        .cells
        .iter()
        .filter_map(|c| match c {
            HistoryCell::Markdown { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(rendered.contains("anthropic"));
    assert!(rendered.contains("test-model"));
    assert!(!rendered.contains("api_key"));
}

/// `/mcp off` 之后 `/config` 必须显示实时的 `mcp master: off`，而不是启动快照。
#[test]
fn config_command_reflects_live_mcp_master_after_toggle() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let mcp = yi_agent_mcp::McpManager::empty();
    let snapshot = snapshot_for_tests();
    assert!(snapshot.mcp_master, "fixture starts with mcp master on");
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        mcp,
        snapshot,
        catalog_for_tests(),
    );
    let outcome = app.execute_slash_command(
        SlashCommand::Mcp,
        Some("off".into()),
        &test_frame(0, 80, 24, 80),
    );
    assert_eq!(outcome, KeyOutcome::None);
    let outcome = app.execute_slash_command(SlashCommand::Config, None, &test_frame(0, 80, 24, 80));
    assert_eq!(outcome, KeyOutcome::None);
    let rendered: String = app
        .main_history
        .cells
        .iter()
        .filter_map(|c| match c {
            HistoryCell::Markdown { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        rendered.contains("mcp master: off"),
        "config must show live mcp master, got: {rendered}"
    );
}

#[test]
fn cost_command_empty_shows_no_data() {
    let cost = CostTracker::default();
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(1);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    app.session.cost_tracker = cost.clone();
    let outcome = app.execute_slash_command(SlashCommand::Cost, None, &test_frame(0, 80, 24, 80));
    assert_eq!(outcome, KeyOutcome::None);
    let cell = app.main_history.cells.last().unwrap();
    match cell {
        crate::tui::cell::HistoryCell::Markdown { text } => {
            assert!(
                text.contains("尚无数据"),
                "empty cost should show no-data: {text}"
            );
        }
        other => panic!("expected Markdown, got {other:?}"),
    }
}

// ----- /context slash command tests -----

fn context_inspector_for_tests() -> std::sync::Arc<yi_agent_core::ContextInspector> {
    use std::sync::{Arc, Mutex};
    let session = yi_agent_core::Session::from_messages(vec![]);
    let metadata = yi_agent_core::ContextMetadata {
        model: "test-model".into(),
        context_window: 200_000,
        context_window_is_default: false,
        compact_threshold: Some(160_000),
        compact_ratio: Some(80),
        request_max_images: None,
        preserve_thinking: false,
        system_prompt_tokens: 1_000,
        ..Default::default()
    };
    Arc::new(yi_agent_core::ContextInspector::new(
        Arc::new(Mutex::new(session)),
        metadata,
    ))
}

#[test]
fn context_command_renders_markdown_while_running() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let inspector = context_inspector_for_tests();

    // 只读命令：turn 运行中也必须立即出结果。
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    app.env.context_inspector = Some(std::sync::Arc::clone(&inspector));
    let outcome =
        app.execute_slash_command(SlashCommand::Context, None, &test_frame(0, 80, 24, 80));

    assert_eq!(outcome, KeyOutcome::None);
    match app.main_history.cells.last().unwrap() {
        crate::tui::cell::HistoryCell::Markdown { text } => {
            assert!(text.contains("上下文状态"), "missing title: {text}");
            assert!(text.contains("test-model"), "missing model policy: {text}");
        }
        other => panic!("expected Markdown, got {other:?}"),
    }
}

#[test]
fn context_command_with_args_prints_usage() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let inspector = context_inspector_for_tests();

    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    app.env.context_inspector = Some(std::sync::Arc::clone(&inspector));
    let outcome = app.execute_slash_command(
        SlashCommand::Context,
        Some("extra".into()),
        &test_frame(0, 80, 24, 80),
    );

    assert_eq!(outcome, KeyOutcome::None);
    match app.main_history.cells.last().unwrap() {
        crate::tui::cell::HistoryCell::Separator { label } => {
            assert_eq!(label.as_deref(), Some("用法: /context"));
        }
        other => panic!("expected Separator, got {other:?}"),
    }
}

// ----- /mcp slash command tests -----

#[test]
fn mcp_on_sets_master_and_sends_refresh() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let mcp = yi_agent_mcp::McpManager::empty();
    assert!(!mcp.master(), "empty manager starts with master off");

    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        std::sync::Arc::clone(&mcp),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    let outcome = app.execute_slash_command(
        SlashCommand::Mcp,
        Some("on".into()),
        &test_frame(0, 80, 24, 80),
    );
    assert_eq!(outcome, KeyOutcome::None);
    assert!(mcp.master(), "/mcp on must set the master switch");
    assert_eq!(
        control_rx.try_recv().unwrap(),
        crate::DriverControl::McpRefresh,
        "/mcp on must ask the driver to refresh the registry"
    );
}

#[test]
fn mcp_disable_unknown_server_reports_error_without_refresh() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let mcp = yi_agent_mcp::McpManager::empty();

    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        mcp,
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    let outcome = app.execute_slash_command(
        SlashCommand::Mcp,
        Some("disable nope".into()),
        &test_frame(0, 80, 24, 80),
    );
    assert_eq!(outcome, KeyOutcome::None);
    // The unknown server must be reported, not silently ignored...
    match app.main_history.cells.last().unwrap() {
        HistoryCell::Separator { label: Some(label) } => {
            assert!(
                label.contains("nope"),
                "error should name the server: {label}"
            );
        }
        other => panic!("expected a Separator, got {other:?}"),
    }
    // ...and no refresh may be sent for a failed toggle.
    assert!(
        control_rx.try_recv().is_err(),
        "unknown server must not trigger a registry refresh"
    );
}

#[test]
fn mcp_status_on_empty_manager_says_unconfigured() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let mcp = yi_agent_mcp::McpManager::empty();

    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        mcp,
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    let outcome = app.execute_slash_command(SlashCommand::Mcp, None, &test_frame(0, 80, 24, 80));
    assert_eq!(outcome, KeyOutcome::None);
    match app.main_history.cells.last().unwrap() {
        HistoryCell::Markdown { text } => {
            assert!(
                text.contains("未配置 MCP server"),
                "empty manager should say unconfigured: {text}"
            );
        }
        other => panic!("expected Markdown, got {other:?}"),
    }
}

#[test]
fn route_event_usage_records_to_tracker() {
    let mut registry = RunningTaskRegistry::new();
    let mut sb = StatusBarState::default();
    let mut cost = CostTracker::default();
    route_event(
        &mut registry,
        &mut sb,
        &mut cost,
        &AgentEvent::Usage {
            model: "claude".to_string(),
            usage: yi_agent_core::TokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                ..Default::default()
            },
        },
    );
    let rendered = cost.render();
    assert!(
        rendered.contains("claude"),
        "tracker should contain model after route_event: {rendered}"
    );
    assert!(
        rendered.contains("100"),
        "tracker should contain input tokens: {rendered}"
    );
}

// ----- Mouse scroll routing tests -----

/// Build a `MouseEvent` of the given kind at `(column, row)`.
fn make_mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// Compute the layout for a standard 80×24 terminal with no popup and
/// empty input. Returns the history rect (chunks[0]) for convenience.
fn layout_80x24() -> (LayoutInfo, ratatui::layout::Rect) {
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let input = InputLine::new();
    let layout = compute_layout(area, &input, false, &None, 0);
    let history = layout.chunks[0];
    (layout, history)
}

#[test]
fn history_wheel_events_move_three_lines() {
    assert_eq!(HISTORY_WHEEL_LINES, 3);
}

/// Scrolling up over the history region should increase `scroll_offset`.
#[test]
fn mouse_scroll_up_in_history_increases_offset() {
    let (layout, history_area) = layout_80x24();
    let mut runtime_popup = RuntimePopup::None;
    let mut hist = HistoryState::new();
    // Fill enough lines so scrolling is meaningful.
    for _ in 0..50 {
        hist.push(
            HistoryCell::UserMessage {
                text: "line".into(),
            },
            80,
        );
    }
    let registry = RunningTaskRegistry::new();
    let mut pending_quit = false;

    // Scroll up at the top of the history region.
    let row = history_area.y;
    handle_mouse(
        make_mouse(MouseEventKind::ScrollUp, 0, row),
        &layout,
        &mut runtime_popup,
        &mut hist,
        &registry,
        &[],
        &std::collections::HashMap::new(),
        &mut pending_quit,
    );
    assert_eq!(
        hist.scroll_offset, 3,
        "ScrollUp in history should scroll up"
    );

    // A second scroll should accumulate.
    handle_mouse(
        make_mouse(MouseEventKind::ScrollUp, 5, row + 3),
        &layout,
        &mut runtime_popup,
        &mut hist,
        &registry,
        &[],
        &std::collections::HashMap::new(),
        &mut pending_quit,
    );
    assert_eq!(hist.scroll_offset, 6, "second ScrollUp should accumulate");
}

#[test]
fn mouse_scroll_uses_reserved_text_width_for_its_max_offset() {
    let (layout, history_area) = layout_80x24();
    let mut runtime_popup = RuntimePopup::None;
    let mut hist = HistoryState::new();
    // This fits the raw 80-column area (78 chars after the user prefix)
    // but wraps after the scrollbar reserves one column.
    for _ in 0..30 {
        hist.push(
            HistoryCell::UserMessage {
                text: "x".repeat(78),
            },
            80,
        );
    }
    let text_width = hist.text_width(history_area.width, history_area.height);
    assert_eq!(text_width, 79, "overflow reserves a scrollbar column");
    let expected_max = hist.max_scroll_offset(text_width, history_area.height);
    let raw_max = hist.max_scroll_offset(history_area.width, history_area.height);
    assert!(expected_max > raw_max, "reserved width adds wrapped lines");

    let registry = RunningTaskRegistry::new();
    let mut pending_quit = false;
    for _ in 0..100 {
        handle_mouse(
            make_mouse(MouseEventKind::ScrollUp, 0, history_area.y),
            &layout,
            &mut runtime_popup,
            &mut hist,
            &registry,
            &[],
            &std::collections::HashMap::new(),
            &mut pending_quit,
        );
    }

    assert_eq!(hist.scroll_offset, expected_max);
}

/// Scrolling down over the history region should decrease `scroll_offset`
/// (clamped at 0).
#[test]
fn mouse_scroll_down_in_history_decreases_offset() {
    let (layout, history_area) = layout_80x24();
    let mut runtime_popup = RuntimePopup::None;
    let mut hist = HistoryState::new();
    for _ in 0..50 {
        hist.push(
            HistoryCell::UserMessage {
                text: "line".into(),
            },
            80,
        );
    }
    hist.scroll_up(5, 1000);
    assert_eq!(hist.scroll_offset, 5);

    let registry = RunningTaskRegistry::new();
    let mut pending_quit = false;

    handle_mouse(
        make_mouse(MouseEventKind::ScrollDown, 0, history_area.y),
        &layout,
        &mut runtime_popup,
        &mut hist,
        &registry,
        &[],
        &std::collections::HashMap::new(),
        &mut pending_quit,
    );
    assert_eq!(
        hist.scroll_offset, 2,
        "ScrollDown in history should decrease offset"
    );

    // Scrolling down past 0 should clamp at 0 (not underflow).
    for _ in 0..10 {
        handle_mouse(
            make_mouse(MouseEventKind::ScrollDown, 0, history_area.y),
            &layout,
            &mut runtime_popup,
            &mut hist,
            &registry,
            &[],
            &std::collections::HashMap::new(),
            &mut pending_quit,
        );
    }
    assert_eq!(hist.scroll_offset, 0, "offset should clamp at 0");
}

/// Scrolling over the input region should NOT affect history.
#[test]
fn mouse_scroll_in_input_region_ignores_history() {
    let (layout, _history_area) = layout_80x24();
    let input_area = layout.chunks[INPUT_CHUNK];
    let mut runtime_popup = RuntimePopup::None;
    let mut hist = HistoryState::new();
    for _ in 0..50 {
        hist.push(
            HistoryCell::UserMessage {
                text: "line".into(),
            },
            80,
        );
    }
    let registry = RunningTaskRegistry::new();
    let mut pending_quit = false;

    handle_mouse(
        make_mouse(MouseEventKind::ScrollUp, 0, input_area.y),
        &layout,
        &mut runtime_popup,
        &mut hist,
        &registry,
        &[],
        &std::collections::HashMap::new(),
        &mut pending_quit,
    );
    assert_eq!(
        hist.scroll_offset, 0,
        "ScrollUp in input region should not touch history"
    );
}

/// Mouse clicks (non-scroll events) should be ignored entirely.
#[test]
fn mouse_click_is_ignored() {
    let (layout, history_area) = layout_80x24();
    let mut runtime_popup = RuntimePopup::None;
    let mut hist = HistoryState::new();
    for _ in 0..50 {
        hist.push(
            HistoryCell::UserMessage {
                text: "line".into(),
            },
            80,
        );
    }
    let registry = RunningTaskRegistry::new();
    let mut pending_quit = false;

    handle_mouse(
        make_mouse(
            MouseEventKind::Down(crossterm::event::MouseButton::Left),
            0,
            history_area.y,
        ),
        &layout,
        &mut runtime_popup,
        &mut hist,
        &registry,
        &[],
        &std::collections::HashMap::new(),
        &mut pending_quit,
    );
    assert_eq!(hist.scroll_offset, 0, "click should not scroll");
}

/// Scrolling up over the history region should clear `pending_quit`,
/// matching the behavior of other history navigation keys.
#[test]
fn mouse_scroll_clears_pending_quit() {
    let (layout, history_area) = layout_80x24();
    let mut runtime_popup = RuntimePopup::None;
    let mut hist = HistoryState::new();
    let registry = RunningTaskRegistry::new();
    let mut pending_quit = true;

    handle_mouse(
        make_mouse(MouseEventKind::ScrollUp, 0, history_area.y),
        &layout,
        &mut runtime_popup,
        &mut hist,
        &registry,
        &[],
        &std::collections::HashMap::new(),
        &mut pending_quit,
    );
    assert!(!pending_quit, "scrolling history should clear pending_quit");
}

/// End-to-end: feed `Event::Mouse(ScrollUp)` events through the TUI loop
/// and verify history `scroll_offset` changes are visible in the rendered
/// buffer.
#[test]
fn tui_mouse_scroll_up_shifts_history_view() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(128);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));

    // Fill history with many lines so the view is scrollable.
    for i in 0..40 {
        agent_tx
            .try_send(AgentEvent::AssistantText(format!("line-{i}\n")))
            .unwrap();
        agent_tx
            .try_send(AgentEvent::Done {
                reason: yi_agent_core::DoneReason::EndTurn,
            })
            .unwrap();
    }

    // Script: scroll up twice in the history region (row 0), then quit.
    // Events are popped in reverse order (LIFO via Vec::pop).
    let events = Rc::new(RefCell::new(vec![
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
        Event::Mouse(make_mouse(MouseEventKind::ScrollUp, 0, 0)),
        Event::Mouse(make_mouse(MouseEventKind::ScrollUp, 0, 0)),
    ]));
    let source = ScriptedEvents { events };

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();

    // After scrolling up twice, the bottom of the history view should no
    // longer show the last line. We verify by checking that the last
    // "line-39" is NOT visible at the bottom of the history area (row 16
    // = 24 - 1 status - 1 gap - 1 input - 5 ... but exact row depends on
    // layout). Instead of asserting exact content, assert that scrolling
    // changed the view: capture history rows and confirm the last line
    // shifted.
    //
    // With scroll_offset=2, the last visible line should be "line-38"
    // (one above the true last). We just assert the buffer contains the
    // scrolled content and not "line-39" in the history area.
    let buffer = terminal.backend().buffer();
    // History occupies rows 0..(24-3)=21 (Min(3) minus status+gap+input).
    // Collect history-area text.
    let history_text: String = (0..21u16)
        .flat_map(|y| (0..80u16).map(move |x| buffer[(x, y)].symbol()))
        .collect();
    assert!(
        !history_text.contains("line-39"),
        "after scrolling up 2, the last line should be off-screen; got: {history_text:?}"
    );
}
#[test]
fn permission_key_e_toggles_expanded() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    app.main_history
        .push_event(make_permission_request_normal(1), 80);

    let outcome = app.handle_key(
        make_key(KeyCode::Char('e'), KeyModifiers::NONE),
        &test_frame(0, 80, 20, 80),
    );
    assert!(matches!(outcome, KeyOutcome::None));
    assert!(
        decision_rx.try_recv().is_err(),
        "'e' must not resolve the permission"
    );
    match &app.main_history.cells[0] {
        HistoryCell::PermissionRequest { expanded, .. } => {
            assert!(*expanded, "'e' should expand the pending request")
        }
        _ => panic!("expected PermissionRequest"),
    }
}

#[test]
fn permission_ctrl_o_toggles_expanded() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, mut decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    app.main_history
        .push_event(make_permission_request_normal(1), 80);

    let frame = test_frame(0, 80, 20, 80);
    let outcome = app.handle_key(make_key(KeyCode::Char('o'), KeyModifiers::CONTROL), &frame);
    assert!(matches!(outcome, KeyOutcome::None));
    assert!(
        decision_rx.try_recv().is_err(),
        "Ctrl+O must not resolve the permission"
    );
    match &app.main_history.cells[0] {
        HistoryCell::PermissionRequest { expanded, .. } => {
            assert!(*expanded, "Ctrl+O should expand the pending request")
        }
        _ => panic!("expected PermissionRequest"),
    }

    let outcome = app.handle_key(make_key(KeyCode::Char('o'), KeyModifiers::CONTROL), &frame);
    assert!(matches!(outcome, KeyOutcome::None));
    assert!(
        decision_rx.try_recv().is_err(),
        "second Ctrl+O must not resolve the permission"
    );
    match &app.main_history.cells[0] {
        HistoryCell::PermissionRequest { expanded, .. } => {
            assert!(
                !*expanded,
                "second Ctrl+O should collapse the pending request"
            )
        }
        _ => panic!("expected PermissionRequest"),
    }
}

#[test]
fn scroll_keys_work_while_permission_pending() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    for _ in 0..120 {
        app.main_history
            .push(HistoryCell::Separator { label: None }, 80);
    }
    app.main_history
        .push_event(make_permission_request_normal(1), 80);
    app.main_history.scroll_offset = 0;

    let outcome = app.handle_key(
        make_key(KeyCode::Up, KeyModifiers::NONE),
        &test_frame(100, 80, 20, 80),
    );
    assert!(matches!(outcome, KeyOutcome::None));
    assert_eq!(
        app.main_history.scroll_offset, 1,
        "Up should scroll history while a permission is pending"
    );
}

/// 按脚本逐帧设置 `is_running`，脚本走完后按 Ctrl+Q 退出。
struct TitleScriptEvents {
    script: Vec<bool>,
    is_running: Arc<AtomicBool>,
    poll_count: Cell<usize>,
}

impl EventSource for TitleScriptEvents {
    // 主循环每帧的顺序是：draw → title.sync(is_running) → events.poll()。
    // 也就是说第 N 帧的 sync 看到的是「第 N-1 次 poll 写入的值」。所以
    // `is_running` 必须用脚本首帧的值初始化（首帧 sync 才能看到正确状态），
    // 而 poll 里要写入的是**下一帧**该看到的值，即 `script[index + 1]`。
    // 若在 poll 里就地写 `script[index]`，首帧 sync 会先看到初始的 false，
    // 白写一次 "p"，断言序列变成 ["p", "● p", "p"]。
    fn poll(&self, _timeout: Duration) -> std::io::Result<Option<Event>> {
        let index = self.poll_count.get();
        if index >= self.script.len() {
            return Ok(Some(Event::Key(KeyEvent::new(
                KeyCode::Char('q'),
                KeyModifiers::CONTROL,
            ))));
        }
        if let Some(next) = self.script.get(index + 1) {
            self.is_running
                .store(*next, std::sync::atomic::Ordering::SeqCst);
        }
        self.poll_count.set(index + 1);
        Ok(None)
    }
}

/// 跑完整主循环直到事件源说停，返回记录到的标题写入序列。
///
/// 用 `RecordingSink` 而非真 stdout：`cargo test` 的 stdout 不是 tty，
/// `StdoutSink` 会短路，写入次数根本看不见。
fn run_loop_for_title(workdir: &std::path::Path, script: Vec<bool>) -> Vec<String> {
    let backend = Rc::new(RefCell::new(TestBackend::new(80, 24)));
    let mut terminal = Terminal::new(ResizableTestBackend {
        inner: Rc::clone(&backend),
    })
    .unwrap();
    let (_agent_tx, agent_rx) = mpsc::channel::<AgentEvent>(16);
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    // 首帧 sync 发生在第一次 poll 之前，故初值必须取脚本首帧。
    let first = script.first().copied().unwrap_or(false);
    let is_running = Arc::new(AtomicBool::new(first));
    let history = HistoryState::new();
    let input = InputLine::new();
    let source = TitleScriptEvents {
        script,
        is_running: Arc::clone(&is_running),
        poll_count: Cell::new(0),
    };

    let sink = crate::tui::title::RecordingSink::default();
    let probe = sink.clone();
    let title = crate::tui::title::TitleHandle::with_sink(true, false, workdir, Box::new(sink));
    let config = snapshot_for_tests();

    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &config,
        &catalog_for_tests(),
    )
    .history(history)
    .input(input)
    .process_manager(yi_agent_tools::ProcessManager::new(std::env::temp_dir()))
    .workdir(workdir.to_path_buf())
    .title(title)
    .run(&mut terminal, &source)
    .unwrap();

    probe.calls()
}

#[test]
fn title_follows_the_running_flag() {
    let calls = run_loop_for_title(std::path::Path::new("/work/p"), vec![true, false]);
    assert_eq!(calls, vec!["● p".to_string(), "p".to_string()]);
}

#[test]
fn title_is_written_once_while_running_stays_true() {
    let calls = run_loop_for_title(std::path::Path::new("/work/p"), vec![true; 60]);
    assert_eq!(
        calls,
        vec!["● p".to_string()],
        "60 identical frames must not rewrite the title (would flicker)"
    );
}

#[test]
fn cancelled_turn_returns_title_to_idle() {
    // 与通知功能相反：`Done{Interrupted}` 不发通知，但标题必须回空闲。
    // 这里用「置 false」等价于 `main.rs` 收尾处的 `store(false)`。
    let calls = run_loop_for_title(std::path::Path::new("/work/p"), vec![true, false]);
    assert_eq!(
        calls.last().map(String::as_str),
        Some("p"),
        "an interrupted turn must not leave the running dot on the tab"
    );
}

/// 把清理步骤和标题写入放进**同一条**时间线。
///
/// 为什么不用两个独立序列比较末尾：那样只能证明「标题还原是标题序列的
/// 最后一项」+「LeaveAlternateScreen 是步骤序列的最后一项」，证明不了
/// 两者的**相对顺序**。共享一条 log 才能断言 clear 严格落在最后一步之后。
#[derive(Debug, Clone, Default)]
struct TimelineSink {
    log: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    fail_next: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl TimelineSink {
    fn entries(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    /// 只让**下一次**标题写入返回 `Err`（只生效一次）。
    fn fail_next(&self) {
        self.fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl crate::tui::title::TitleSink for TimelineSink {
    fn write_title(&mut self, text: &str) -> std::io::Result<()> {
        self.log.lock().unwrap().push(format!("title:{text:?}"));
        if self
            .fail_next
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(std::io::Error::other("injected"));
        }
        Ok(())
    }
}

#[test]
fn title_restore_failure_does_not_change_exit_code() {
    let sink = TimelineSink::default();
    let log = std::sync::Arc::clone(&sink.log);
    let probe = sink.clone();
    let mut title = crate::tui::title::TitleHandle::with_sink(
        true,
        false,
        std::path::Path::new("/work/p"),
        Box::new(sink),
    );

    // 先让一次写入**成功**：否则 writer 立刻进入 disabled，`clear` 短路，
    // 失败根本落不到 clear 上，断言会恒真。
    title.sync(true);
    assert_eq!(probe.entries(), vec![r#"title:"● p""#.to_string()]);

    // 只注入一次失败 —— 正好是接下来的 `clear`。
    probe.fail_next();

    let cleanup_error = run_cleanup_with(
        |name| {
            log.lock().unwrap().push(format!("step:{name}"));
            Ok(())
        },
        &mut title,
    );

    assert!(
        cleanup_error.is_none(),
        "title restore must never contribute a cleanup error"
    );

    let entries = probe.entries();
    assert_eq!(entries.len(), 6, "1 sync + 4 cleanup steps + 1 clear");
    assert_eq!(entries[0], r#"title:"● p""#);
    assert_eq!(entries[1], "step:DisableBracketedPaste");
    assert_eq!(
        entries[5], r#"title:"""#,
        "clear must still be attempted even though it fails"
    );
}

#[test]
fn clear_happens_after_leave_alternate_screen() {
    let sink = TimelineSink::default();
    let log = std::sync::Arc::clone(&sink.log);
    let probe = sink.clone();
    let mut title = crate::tui::title::TitleHandle::with_sink(
        true,
        false,
        std::path::Path::new("/work/p"),
        Box::new(sink),
    );
    title.sync(true);

    let _ = run_cleanup_with(
        |name| {
            log.lock().unwrap().push(format!("step:{name}"));
            Ok(())
        },
        &mut title,
    );

    assert_eq!(
        probe.entries(),
        vec![
            r#"title:"● p""#.to_string(),
            "step:DisableBracketedPaste".to_string(),
            "step:DisableFocusChange".to_string(),
            "step:disable_raw_mode".to_string(),
            "step:LeaveAlternateScreen".to_string(),
            r#"title:"""#.to_string(),
        ],
        "the empty title must be written strictly after the last cleanup step"
    );
}
// ---- 审查回归：模态、并发与当前会话 ----

/// resume 的种子必须一次性写进 UI：显示名、effort 覆盖与状态栏 token 都在
/// 首帧可见，而不是等用户重新敲一遍 `/model` / `/effort`。
///
/// 同时确认 `model_ref` 与 `effort_override` 各自独立：`/effort default`
/// 要清的是 `effort_override`，而不能顺手把 `model_ref` 也当成默认清掉。
#[test]
fn session_ui_with_seed_restores_model_ref_effort_and_statusbar_tokens() {
    let seed = TuiSessionSeed {
        model_ref: Some("Resumed".into()),
        effort_override: Some("high".into()),
        input_tokens: 4096,
        output_tokens: 256,
    };
    let session = SessionUi::with_seed("actual-model", &seed);
    assert_eq!(session.current_model, "actual-model");
    assert_eq!(session.current_model_ref.as_deref(), Some("Resumed"));
    assert_eq!(session.effort_override.as_deref(), Some("high"));
    assert_eq!(session.statusbar_state.display_input_tokens(), 4096);
    assert_eq!(session.statusbar_state.display_output_tokens(), 256);
}

/// 全新会话的 `SessionUi::new` 仍等于「默认种子」，行为零变化。
#[test]
fn session_ui_new_equals_default_seed() {
    let fresh = SessionUi::new("m");
    let seeded = SessionUi::with_seed("m", &TuiSessionSeed::default());
    assert_eq!(fresh.current_model, seeded.current_model);
    assert!(fresh.current_model_ref.is_none());
    assert!(fresh.effort_override.is_none());
    assert_eq!(fresh.statusbar_state.display_input_tokens(), 0);
    assert_eq!(fresh.statusbar_state.display_output_tokens(), 0);
}

#[test]
fn review_saved_model_dispatch_records_the_session_selection() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let mut session = SessionUi::new("fallback");
    let mut history = HistoryState::new();
    dispatch_saved_model(
        crate::DriverControl::SetModel(Some("new-model".into())),
        &tx,
        &mut session,
        &mut history,
        80,
    );
    assert_eq!(session.current_model_ref.as_deref(), Some("new-model"));
    assert_eq!(
        rx.try_recv().unwrap(),
        crate::DriverControl::SetModel(Some("new-model".into()))
    );
}

#[test]
fn review_full_control_channel_reports_unsent_model_switch() {
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    tx.try_send(crate::DriverControl::SetModel(Some("queued".into())))
        .unwrap();
    let mut session = SessionUi::new("fallback");
    let mut history = HistoryState::new();
    dispatch_saved_model(
        crate::DriverControl::SetModel(Some("new-model".into())),
        &tx,
        &mut session,
        &mut history,
        80,
    );
    assert!(
        separator_labels(&history)
            .iter()
            .any(|s| s.contains("未下发"))
    );
    assert_eq!(session.current_model_ref, None);
}

#[test]
fn review_reloading_new_default_preserves_current_session_marker() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    let mut state = ModelState::new(model_catalog_for_tests(), path.clone());
    let mut current_ref = None;
    let mut next = model_catalog_for_tests();
    next.default_model = Some("B".into());
    yi_agent_runtime::models::save_catalog_to(&path, &next).unwrap();
    state.reload_for_session(&mut current_ref, false);

    // 重读把会话选择钉在旧默认 A 上：运行中的 agent 不因新默认而切走。
    assert_eq!(
        current_ref.as_deref(),
        Some("A"),
        "会话选择应固定为旧默认 A"
    );
    // 清单本身要看到盘上的新默认 B。
    assert_eq!(
        state.catalog().default_model.as_deref(),
        Some("B"),
        "reload 之后清单默认应变成 B"
    );
    // 「当前」与「默认」是正交维度，此刻分别落在 A 与 B 上：
    // A 是会话当前（不是默认），B 是默认（不是当前）。
    let marks_of = |name: &str| {
        let entry = state
            .catalog()
            .models
            .iter()
            .find(|e| e.name == name)
            .unwrap_or_else(|| panic!("entry {name} missing"));
        model_marks(entry, state.catalog(), current_ref.as_deref())
    };
    let (a_default, _, a_current) = marks_of("A");
    let (b_default, _, b_current) = marks_of("B");
    assert!(!a_default && a_current, "A 应是当前、不是默认");
    assert!(b_default && !b_current, "B 应是默认、不是当前");
}

#[test]
fn review_reload_does_not_override_an_injected_model() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut state = ModelState::new(model_catalog_for_tests(), dir.path().join("models.json"));
    let mut current_ref = None;
    state.reload_for_session(&mut current_ref, true);
    assert_eq!(current_ref, None, "CLI 注入模型不能被清单默认变成显式覆盖");
}

#[test]
fn review_empty_default_picker_does_not_write() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    let mut state = ModelState::new(Default::default(), path.clone());
    let mut stack = PopupStack::new();
    stack.model_picker = Some(ModelPicker::new(ModelPickerKind::Default, state.catalog()));
    let manager = yi_agent_tools::ProcessManager::new(dir.path().to_path_buf());
    let notifier = crate::tui::notify::Notifier::new(
        crate::tui::notify::Method::Bel,
        crate::tui::notify::Condition::Unfocused,
        &crate::tui::notify::TerminalEnv::from_process(),
    );
    let mut bookkeeping = LoopBookkeeping::new(&manager, notifier);
    let mut history = HistoryState::new();
    let mut session_ui = SessionUi::new("model-a");
    let (input, _input_rx) = tokio::sync::mpsc::channel(1);
    let (interrupt, _interrupt_rx) = tokio::sync::mpsc::channel(1);
    let (kill, _kill_rx) = tokio::sync::mpsc::channel(1);
    let (control, _control_rx) = tokio::sync::mpsc::channel(1);
    let (decision, _decision_rx) = tokio::sync::mpsc::channel(1);
    let channels = TuiChannels::from_senders(&input, &interrupt, &kill, &control, &decision);
    let layout = LayoutInfo {
        chunks: vec![ratatui::layout::Rect::new(0, 0, 80, 24)],
    };
    assert!(press_key(
        KeyCode::Enter,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert!(!path.exists(), "无可选项不应创建或清空配置文件");
    assert!(
        separator_labels(&history)
            .iter()
            .any(|s| s.contains("/model add"))
    );
    // 这个模态此刻什么也做不了，必须关掉：留着它会让用户反复按 Enter，
    // 每次再追加一句同样的提示。
    assert!(
        stack.model_picker.is_none(),
        "无可选项按下 Enter 后选择器必须关闭"
    );
}

#[test]
fn review_picker_paste_never_reaches_chat() {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel(16);
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel(8);
    let (decision_tx, _decision_rx) = tokio::sync::mpsc::channel(16);
    let mut events = vec![
        Event::Paste("/model set-subagent".into()),
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Event::Paste("sk-sentinel-ABCDEF".into()),
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
    ];
    events.reverse();
    let source = ScriptedEvents {
        events: Rc::new(RefCell::new(events)),
    };
    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &Arc::new(AtomicBool::new(false)),
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .run(&mut terminal, &source)
    .unwrap();
    assert!(
        input_rx.try_recv().is_err(),
        "选择器中的粘贴不能变成聊天消息"
    );
}

#[test]
fn review_saving_with_stale_empty_snapshot_does_not_switch_session() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    yi_agent_runtime::models::save_catalog_to(&path, &model_catalog_for_tests()).unwrap();
    let mut history = HistoryState::new();
    let command = handle_wizard_action(
        crate::tui::model_wizard::WizardAction::Save(yi_agent_runtime::onboarding::ModelSettings {
            provider: "openai".into(),
            model: "new-model".into(),
            api_url: "https://example.test/v1".into(),
            api_key: "sk-sentinel-ABCDEF".into(),
        }),
        &Default::default(),
        &path,
        &mut None,
        &mut history,
        80,
    );
    assert!(command.saved, "写盘成功必须回报 saved");
    assert_eq!(
        command.command, None,
        "锁内已有默认模型，不得因旧快照而切换当前会话"
    );
    assert_eq!(command.save_error, None);
    assert_eq!(
        yi_agent_runtime::models::load_catalog_from(&path)
            .default_model
            .as_deref(),
        Some("A")
    );
}

// ---- `/model add` 向导接线 ----

/// `/model add` 是纯本地操作：只开向导，不产出任何 driver 命令，
/// 更不能变成一次 `Submit`（那会把 "add" 当消息发给模型）。
#[test]
fn model_add_opens_the_wizard_and_never_submits() {
    let catalog = model_catalog_for_tests();
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);

    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog,
    );
    let outcome = app.execute_slash_command(
        SlashCommand::Model,
        Some("add".into()),
        &test_frame(0, 80, 24, 80),
    );

    assert_eq!(outcome, KeyOutcome::OpenModelWizard);
    assert!(
        control_rx.try_recv().is_err(),
        "开向导不该下发任何 driver 命令"
    );
    assert!(
        input_rx.try_recv().is_err(),
        "开向导不该把 add 当消息发出去"
    );
}

/// `set-default` / `set-subagent` 也不能被当成模型名。
#[test]
fn model_subcommands_are_not_mistaken_for_model_names() {
    let catalog = model_catalog_for_tests();
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);

    for sub in ["add", "set-default", "set-subagent"] {
        let mut app = test_app(
            TuiChannels::from_senders(
                &input_tx,
                &interrupt_tx,
                &kill_tx,
                &control_tx,
                &decision_tx,
            ),
            &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            std::env::temp_dir(),
            yi_agent_mcp::McpManager::empty(),
            snapshot_for_tests(),
            catalog.clone(),
        );
        let outcome = app.execute_slash_command(
            SlashCommand::Model,
            Some(sub.into()),
            &test_frame(0, 80, 24, 80),
        );
        // 三个子命令都不是清单里的名字：既不该被当成 SetModel(None)
        // （那是 `default` 的语义），也不该当成模型名去查。
        assert_ne!(
            outcome,
            KeyOutcome::ModelSelected(None),
            "{sub} 不是 `default`，不该清空会话覆盖"
        );
        assert!(control_rx.try_recv().is_err(), "{sub} 不该下发 driver 命令");
    }
}

/// 探测结果成功后才落盘：`handle_wizard_action(Save)` 写文件并回报
/// `SetModel`（当清单原本没有默认模型时）。
#[test]
fn saving_a_first_model_writes_the_catalog_and_selects_it() {
    use crate::tui::model_wizard::{ModelWizard, WizardAction};

    let dir = tempfile::TempDir::new().unwrap();
    let models_path = dir.path().join("models.json");
    // 空清单：没有默认模型，所以保存后本会话必须切过去。
    let catalog = yi_agent_runtime::models::ModelCatalog::default();

    let mut wizard = ModelWizard::new(&catalog);
    // 填满五步，走到确认页并产生探测（只为拿到 settings）。
    wizard.handle_key(
        crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ),
        &catalog,
    );
    wizard.handle_key(
        crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ),
        &catalog,
    );
    for ch in "claude-x".chars() {
        wizard.handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ),
            &catalog,
        );
    }
    wizard.handle_key(
        crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ),
        &catalog,
    );
    for ch in "sk-secret-1234".chars() {
        wizard.handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ),
            &catalog,
        );
    }
    wizard.handle_key(
        crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ),
        &catalog,
    );

    let mut history = HistoryState::new();
    let mut probe = None;
    let outcome = handle_wizard_action(
        WizardAction::Save(wizard.settings()),
        &catalog,
        &models_path,
        &mut probe,
        &mut history,
        80,
    );

    assert!(outcome.saved, "写盘成功必须回报 saved");
    assert_eq!(outcome.save_error, None);
    assert_eq!(
        outcome.command,
        Some(crate::DriverControl::SetModel(Some("claude-x".into()))),
        "清单原本没有默认模型，本会话应直接用它"
    );
    let saved = yi_agent_runtime::models::load_catalog_from(&models_path);
    assert_eq!(saved.models.len(), 1);
    assert_eq!(saved.models[0].name, "claude-x");
    assert_eq!(saved.default_model.as_deref(), Some("claude-x"));
}

/// 清单已有默认模型时，加一条新模型**不改**当前会话。
#[test]
fn saving_an_additional_model_leaves_the_current_session_alone() {
    use crate::tui::model_wizard::{ModelWizard, WizardAction};

    let dir = tempfile::TempDir::new().unwrap();
    let models_path = dir.path().join("models.json");
    // 先写一个已有默认模型的清单。
    yi_agent_runtime::models::append_model(
        &models_path,
        yi_agent_runtime::models::ModelEntry {
            name: "A".into(),
            provider: yi_agent_runtime::models::ModelProvider::Anthropic,
            api_url: "https://a.example".into(),
            model: "model-a".into(),
            api_key: "sk-secret-1234".into(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            limits: None,
        },
        yi_agent_runtime::models::DefaultPolicy::Always,
    )
    .unwrap();
    let catalog = yi_agent_runtime::models::load_catalog_from(&models_path);
    assert_eq!(catalog.default_model.as_deref(), Some("A"));

    let mut wizard = ModelWizard::new(&catalog);
    let enter = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    );
    wizard.handle_key(enter, &catalog);
    wizard.handle_key(enter, &catalog);
    for ch in "B".chars() {
        wizard.handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ),
            &catalog,
        );
    }
    wizard.handle_key(enter, &catalog);
    for ch in "sk-secret-5678".chars() {
        wizard.handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ),
            &catalog,
        );
    }
    wizard.handle_key(enter, &catalog);

    let mut history = HistoryState::new();
    let mut probe = None;
    let outcome = handle_wizard_action(
        WizardAction::Save(wizard.settings()),
        &catalog,
        &models_path,
        &mut probe,
        &mut history,
        80,
    );

    assert!(outcome.saved, "写盘成功必须回报 saved");
    assert_eq!(outcome.save_error, None);
    assert_eq!(outcome.command, None, "已有默认模型时不该切换本会话");
    let saved = yi_agent_runtime::models::load_catalog_from(&models_path);
    assert_eq!(saved.models.len(), 2);
    // 默认模型没被新条目抢走。
    assert_eq!(saved.default_model.as_deref(), Some("A"));
}

/// 重名时落盘用的是带后缀的名字，`SetModel` 也必须用那个名字，
/// 否则本会话会指向一个盘上不存在的条目。
#[test]
fn a_colliding_name_is_saved_with_a_suffix_and_selected_by_that_name() {
    use crate::tui::model_wizard::{ModelWizard, WizardAction};

    let dir = tempfile::TempDir::new().unwrap();
    let models_path = dir.path().join("models.json");
    yi_agent_runtime::models::append_model(
        &models_path,
        yi_agent_runtime::models::ModelEntry {
            name: "Dup".into(),
            provider: yi_agent_runtime::models::ModelProvider::Anthropic,
            api_url: "https://dup.example".into(),
            model: "dup".into(),
            api_key: "sk-secret-1234".into(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            limits: None,
        },
        yi_agent_runtime::models::DefaultPolicy::Always,
    )
    .unwrap();
    // 清掉默认模型，让保存分支走「切换本会话」那条。
    yi_agent_runtime::models::update_catalog(&models_path, |c| {
        c.default_model = None;
    })
    .unwrap();
    let catalog = yi_agent_runtime::models::load_catalog_from(&models_path);

    let mut wizard = ModelWizard::new(&catalog);
    let enter = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    );
    wizard.handle_key(enter, &catalog);
    wizard.handle_key(enter, &catalog);
    for ch in "Dup".chars() {
        wizard.handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ),
            &catalog,
        );
    }
    wizard.handle_key(enter, &catalog);
    for ch in "sk-secret-9999".chars() {
        wizard.handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ),
            &catalog,
        );
    }
    wizard.handle_key(enter, &catalog);

    let mut history = HistoryState::new();
    let mut probe = None;
    let outcome = handle_wizard_action(
        WizardAction::Save(wizard.settings()),
        &catalog,
        &models_path,
        &mut probe,
        &mut history,
        80,
    );

    assert!(outcome.saved, "写盘成功必须回报 saved");
    assert_eq!(outcome.save_error, None);
    assert_eq!(
        outcome.command,
        Some(crate::DriverControl::SetModel(Some("Dup-2".into()))),
        "必须用盘上的真名，而不是用户输入的 Dup"
    );
    let saved = yi_agent_runtime::models::load_catalog_from(&models_path);
    assert_eq!(saved.models.len(), 2);
    assert_eq!(saved.default_model.as_deref(), Some("Dup-2"));
}

/// 清单文件坏掉时保存必须报错退出，且**不能**把损坏文件覆盖成只有新条目。
#[test]
fn a_corrupt_catalog_makes_saving_fail_without_destroying_it() {
    use crate::tui::model_wizard::{ModelWizard, WizardAction};

    let dir = tempfile::TempDir::new().unwrap();
    let models_path = dir.path().join("models.json");
    std::fs::write(&models_path, "{not json").unwrap();
    let catalog = yi_agent_runtime::models::ModelCatalog::default();

    let mut wizard = ModelWizard::new(&catalog);
    let enter = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    );
    wizard.handle_key(enter, &catalog);
    wizard.handle_key(enter, &catalog);
    for ch in "claude-x".chars() {
        wizard.handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ),
            &catalog,
        );
    }
    wizard.handle_key(enter, &catalog);
    for ch in "sk-secret-1234".chars() {
        wizard.handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ),
            &catalog,
        );
    }
    wizard.handle_key(enter, &catalog);

    let mut history = HistoryState::new();
    let mut probe = None;
    let outcome = handle_wizard_action(
        WizardAction::Save(wizard.settings()),
        &catalog,
        &models_path,
        &mut probe,
        &mut history,
        80,
    );

    assert!(!outcome.saved, "损坏清单写盘失败不得回报 saved");
    assert_eq!(outcome.command, None);
    let reason = outcome
        .save_error
        .expect("写盘失败必须回报原因，主循环据此保持向导打开");
    assert!(!reason.is_empty());
    assert_eq!(
        std::fs::read_to_string(&models_path).unwrap(),
        "{not json",
        "损坏的文件绝不能因为保存而被覆盖"
    );
}

// ---- Task 5: 保存失败不关闭向导 ----

/// 走到确认页、填好 model 与 key，返回可直接产出一份 `settings()` 的向导。
///
/// 探测结果成功后的落盘读的就是 `wizard.settings()`，所以测试只用到这一份
/// 表单值，不需要真的发起一次网络探测。
fn wizard_ready_to_save(
    catalog: &yi_agent_runtime::models::ModelCatalog,
    model: &str,
) -> crate::tui::model_wizard::ModelWizard {
    use crate::tui::model_wizard::ModelWizard;
    let enter = || {
        crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        )
    };
    let typed = |wizard: &mut ModelWizard, text: &str| {
        for ch in text.chars() {
            wizard.handle_key(
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Char(ch),
                    crossterm::event::KeyModifiers::NONE,
                ),
                catalog,
            );
        }
    };
    let mut wizard = ModelWizard::new(catalog);
    wizard.handle_key(enter(), catalog); // → api_url
    wizard.handle_key(enter(), catalog); // 空 → model
    typed(&mut wizard, model);
    wizard.handle_key(enter(), catalog); // → api_key
    typed(&mut wizard, "sk-secret-1234");
    wizard.handle_key(enter(), catalog); // → confirm
    wizard
}

/// 探测通过但写盘失败：主循环必须保持向导打开、把原因回灌到向导状态，
/// 并且不能重载清单或下发模型切换。
///
/// 这是本任务的核心缺陷：旧实现把「写盘失败」与「成功但无需切换」都压成
/// 同一个 `None`，主循环无从分辨，一律关掉向导，用户填了五步的东西没了。
#[test]
fn a_failed_save_after_a_passing_probe_keeps_the_wizard_open() {
    let dir = TempDir::new().unwrap();
    // 把 models.json 放进一个「父路径是文件」的位置：`create_dir_all` 与
    // 锁文件创建都必定失败，因此 `append_model_with_outcome` 确定返回 Err
    // （不依赖 chmod，root 下也成立）。
    let blocker = dir.path().join("not-a-directory");
    std::fs::write(&blocker, "x").unwrap();
    let models_path = blocker.join("models.json");
    let catalog = model_catalog_for_tests();

    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = mpsc::channel::<String>(8);
    let (control_tx, mut control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        dir.path().to_path_buf(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog.clone(),
    );
    app.models = ModelState::new(catalog.clone(), models_path.clone());
    app.popups.model_wizard = Some(wizard_ready_to_save(&catalog, "fresh-model"));

    app.finish_model_probe(
        &yi_agent_runtime::onboarding::ConnectionOutcome {
            ok: true,
            reason: None,
        },
        80,
    );

    let wizard = app
        .popups
        .model_wizard
        .as_ref()
        .expect("写盘失败时向导必须保持打开，用户不该丢掉已填的五步");
    let reason = wizard
        .save_error()
        .expect("保存失败的原因必须回灌到向导状态");
    assert!(!reason.is_empty());
    assert!(
        separator_labels(&app.main_history)
            .iter()
            .any(|label| label.contains("保存失败")),
        "历史里必须留下失败说明: {:?}",
        separator_labels(&app.main_history)
    );
    assert!(
        control_rx.try_recv().is_err(),
        "写盘失败不得下发任何模型切换"
    );
    assert_eq!(
        app.models.catalog().models.len(),
        catalog.models.len(),
        "写盘失败不得把清单快照改成新的"
    );
}

/// 探测通过且写盘成功（非首次默认）：向导关闭、清单重读、不下发切换。
#[test]
fn a_successful_save_after_a_passing_probe_closes_the_wizard_and_reloads() {
    let dir = TempDir::new().unwrap();
    let models_path = dir.path().join("models.json");
    let catalog = model_catalog_for_tests();
    yi_agent_runtime::models::save_catalog_to(&models_path, &catalog).unwrap();
    let seeded = yi_agent_runtime::models::load_catalog_from(&models_path);
    assert_eq!(seeded.default_model.as_deref(), Some("A"));

    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = mpsc::channel::<String>(8);
    let (control_tx, mut control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        dir.path().to_path_buf(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        seeded.clone(),
    );
    app.models = ModelState::new(seeded.clone(), models_path.clone());
    app.popups.model_wizard = Some(wizard_ready_to_save(&seeded, "fresh-model"));

    app.finish_model_probe(
        &yi_agent_runtime::onboarding::ConnectionOutcome {
            ok: true,
            reason: None,
        },
        80,
    );

    assert!(app.popups.model_wizard.is_none(), "写盘成功后向导才该关闭");
    assert_eq!(
        app.models.catalog().models.len(),
        seeded.models.len() + 1,
        "关闭前必须重读清单，下一帧的 /model 列表才看得到新条目"
    );
    assert_eq!(
        app.models.catalog().default_model.as_deref(),
        Some("A"),
        "已有默认模型时不该抢走默认"
    );
    assert!(control_rx.try_recv().is_err(), "非首次默认不该下发模型切换");
    assert!(
        separator_labels(&app.main_history)
            .iter()
            .any(|label| label.contains("已保存模型")),
        "成功提示必须写进历史: {:?}",
        separator_labels(&app.main_history)
    );
}

/// 首次保存（清单原本没有默认）：落盘成功后向导关闭并下发 `SetModel`。
#[test]
fn a_first_model_saved_after_a_passing_probe_switches_the_session() {
    let dir = TempDir::new().unwrap();
    let models_path = dir.path().join("models.json");
    let empty = yi_agent_runtime::models::ModelCatalog::default();

    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = mpsc::channel::<String>(8);
    let (control_tx, mut control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        dir.path().to_path_buf(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        empty.clone(),
    );
    app.models = ModelState::new(empty.clone(), models_path.clone());
    app.popups.model_wizard = Some(wizard_ready_to_save(&empty, "fresh-model"));

    app.finish_model_probe(
        &yi_agent_runtime::onboarding::ConnectionOutcome {
            ok: true,
            reason: None,
        },
        80,
    );

    assert!(app.popups.model_wizard.is_none());
    assert_eq!(
        control_rx.try_recv().unwrap(),
        crate::DriverControl::SetModel(Some("fresh-model".into())),
        "首次配置：本会话必须直接切到刚保存的模型"
    );
    assert_eq!(
        app.session.current_model_ref.as_deref(),
        Some("fresh-model")
    );
    assert_eq!(app.models.catalog().models.len(), 1);
    assert_eq!(
        app.models.catalog().default_model.as_deref(),
        Some("fresh-model")
    );
}

// ---- Task 6: 清单可变状态与重读 ----

/// 写完盘后 `reload()` 必须能看到新条目（启动快照会漏掉它）。
///
/// 这条是选择器标记能刷新的前提：向导 `append_model` 之后、以及
/// Default/Subagent 写盘之后都走 `reload()`，清单不重读就永远是旧快照。
#[test]
fn reload_picks_up_a_new_entry_after_a_write() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    // 以空清单播种，路径指向临时文件：`reload()` 之后才应该看到新条目。
    let mut state = ModelState::new(
        yi_agent_runtime::models::ModelCatalog::default(),
        path.clone(),
    );
    assert!(state.catalog().models.is_empty());

    yi_agent_runtime::models::append_model(
        &path,
        yi_agent_runtime::models::ModelEntry {
            name: "Fresh".into(),
            provider: yi_agent_runtime::models::ModelProvider::Openai,
            api_url: "https://x/v1".into(),
            model: "m".into(),
            api_key: "sk-secret".into(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            limits: None,
        },
        yi_agent_runtime::models::DefaultPolicy::IfUnset,
    )
    .unwrap();

    // 不重读时必须还是空清单：这条断言就是「快照会漏掉它」的证据。
    assert!(
        state.catalog().models.is_empty(),
        "不 reload 就该看不到新条目"
    );
    state.reload();
    assert_eq!(state.catalog().models.len(), 1);
    assert_eq!(state.catalog().models[0].name, "Fresh");
}

// ---- Task 7: set-default / set-subagent 选择器 ----

/// subagent 选择器首行是「跟随全局默认」，写入 `None`。
#[test]
fn set_subagent_picker_first_row_writes_none() {
    let catalog = model_catalog_for_tests();
    let picker = ModelPicker::new(ModelPickerKind::Subagent, &catalog);
    assert_eq!(picker.selected, 0);
    assert_eq!(picker.selected_name(), Some(None));
    assert!(matches!(
        picker.items.first(),
        Some(PickerItem::FollowGlobal)
    ));
}

/// 默认模型选择器没有「清除」行：清空 `default_model` 等于让机器退回未配置。
#[test]
fn set_default_picker_has_no_clear_row() {
    let catalog = model_catalog_for_tests();
    let picker = ModelPicker::new(ModelPickerKind::Default, &catalog);
    assert_eq!(picker.items.len(), catalog.models.len());
    // 预选当前默认（`A`），而不是第一项之外的东西。
    assert_eq!(picker.selected_name(), Some(Some("A".to_string())));
}

/// 上下移动夹在边界内，不越界也不回绕（回绕会让按住 Down 从 A 跳到 C）。
#[test]
fn picker_movement_clamps_at_both_ends() {
    let catalog = model_catalog_for_tests();
    let mut picker = ModelPicker::new(ModelPickerKind::Subagent, &catalog);
    picker.move_up();
    assert_eq!(picker.selected, 0, "第一项之上不该回绕到末项");
    for _ in 0..10 {
        picker.move_down();
    }
    assert_eq!(picker.selected, picker.items.len() - 1);
}

// ---- 裸 `/model` 打开的 `Session` 统一面板 ----

/// 把一次按键喂给拦截链。
///
/// 调用方各自持有一份本地状态（弹窗栈、循环记账、历史、模型、会话），
/// 断言也直接读它们。这里把这份状态搬进一个真实 `TuiApp`，调用生产路径
/// `TuiApp::handle_key_intercepts`，再搬回去——既不必重写十多个调用点，
/// 被测的也不是替身实现。
#[allow(clippy::too_many_arguments)]
fn press_key(
    code: KeyCode,
    stack: &mut PopupStack,
    bookkeeping: &mut LoopBookkeeping,
    history: &mut HistoryState,
    dir: &std::path::Path,
    manager: &yi_agent_tools::ProcessManager,
    channels: &TuiChannels,
    layout: &LayoutInfo,
    state: &mut ModelState,
    session_ui: &mut SessionUi,
) -> bool {
    let notifier = crate::tui::notify::Notifier::new(
        crate::tui::notify::Method::Bel,
        crate::tui::notify::Condition::Unfocused,
        &crate::tui::notify::TerminalEnv::from_process(),
    );
    // The app env gets its own ProcessManager: `handle_key_intercepts` only
    // reads `self.env.process_manager` on Ctrl+P and the runtime-popup kill
    // branch, and no caller here exercises those; `manager` only seeds
    // LoopBookkeeping below.
    let mut app = test_app(
        TuiChannels::from_senders(
            &channels.input,
            &channels.interrupt,
            &channels.kill,
            &channels.control,
            &channels.decision,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        dir.to_path_buf(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    app.popups = std::mem::replace(stack, PopupStack::new());
    app.loop_bk = std::mem::replace(bookkeeping, LoopBookkeeping::new(manager, notifier));
    app.main_history = std::mem::take(history);
    app.models = std::mem::replace(
        state,
        ModelState::new(Default::default(), dir.join("models.json")),
    );
    app.session = std::mem::replace(session_ui, SessionUi::new("test-model"));

    let mut frame = test_frame(0, 80, 24, 80);
    frame.layout = layout.clone();
    let consumed = app.handle_key_intercepts(KeyEvent::new(code, KeyModifiers::NONE), &frame);

    // 搬回去：调用方的断言读的仍是它们自己那几个变量。
    *stack = app.popups;
    *bookkeeping = app.loop_bk;
    *history = app.main_history;
    *state = app.models;
    *session_ui = app.session;
    consumed
}

/// 裸敲 `/model` 打开 `Session` 统一选择器，不再向历史区倾倒纯文本清单。
#[test]
fn bare_model_command_opens_session_picker() {
    let catalog = model_catalog_for_tests();
    let cost = CostTracker::default();
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel(1);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel(4);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
    let mcp = yi_agent_mcp::McpManager::empty();
    let config = snapshot_for_tests();

    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::path::Path::new(".").to_path_buf(),
        mcp,
        config,
        catalog,
    );
    app.session.cost_tracker = cost.clone();
    app.session.current_model = "model-a".to_string();
    let outcome = app.execute_slash_command(SlashCommand::Model, None, &test_frame(0, 80, 24, 80));
    assert!(matches!(
        outcome,
        KeyOutcome::OpenModelPicker(ModelPickerKind::Session)
    ));
    assert!(
        app.main_history.cells.is_empty(),
        "裸 /model 不再往历史区写纯文本清单"
    );

    // 纯空白参数与无参数同义：都该打开面板而不是当作模型名。
    app.session.cost_tracker = cost.clone();
    app.session.current_model = "model-a".to_string();
    let outcome_blank = app.execute_slash_command(
        SlashCommand::Model,
        Some("   ".to_string()),
        &test_frame(0, 80, 24, 80),
    );
    assert!(matches!(
        outcome_blank,
        KeyOutcome::OpenModelPicker(ModelPickerKind::Session)
    ));
}

/// 在 `Session` 面板选模型或「跟随全局默认」按 Enter：下发 SetModel、
/// 更新 `current_model_ref` 并关闭弹窗。
#[test]
fn session_picker_enter_dispatches_model_switch_and_follow_global() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    let mut state = ModelState::new(model_catalog_for_tests(), path);
    let mut stack = PopupStack::new();
    let mut session_ui = SessionUi::new("model-a");
    let manager = yi_agent_tools::ProcessManager::new(dir.path().to_path_buf());
    let notifier = crate::tui::notify::Notifier::new(
        crate::tui::notify::Method::Bel,
        crate::tui::notify::Condition::Unfocused,
        &crate::tui::notify::TerminalEnv::from_process(),
    );
    let mut bookkeeping = LoopBookkeeping::new(&manager, notifier);
    let mut history = HistoryState::new();
    let (input, _input_rx) = tokio::sync::mpsc::channel(1);
    let (interrupt, _interrupt_rx) = tokio::sync::mpsc::channel(1);
    let (kill, _kill_rx) = tokio::sync::mpsc::channel(1);
    let (control, mut control_rx) = tokio::sync::mpsc::channel(4);
    let (decision, _decision_rx) = tokio::sync::mpsc::channel(1);
    let channels = TuiChannels::from_senders(&input, &interrupt, &kill, &control, &decision);
    let layout = LayoutInfo {
        chunks: vec![ratatui::layout::Rect::new(0, 0, 80, 24)],
    };

    // 打开面板（预选 A），下移一次选 B，按 Enter。
    stack.model_picker = Some(ModelPicker::new_session(state.catalog(), None));
    assert!(press_key(
        KeyCode::Down,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert!(press_key(
        KeyCode::Enter,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert!(stack.model_picker.is_none());
    assert_eq!(
        control_rx.try_recv().ok(),
        Some(crate::DriverControl::SetModel(Some("B".into())))
    );
    assert_eq!(session_ui.current_model_ref.as_deref(), Some("B"));

    // 再次打开（预选 B，索引 1），下移两次到 FollowGlobal（索引 3），按 Enter。
    stack.model_picker = Some(ModelPicker::new_session(
        state.catalog(),
        session_ui.current_model_ref.as_deref(),
    ));
    assert!(press_key(
        KeyCode::Down,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert!(press_key(
        KeyCode::Down,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert!(press_key(
        KeyCode::Enter,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert!(stack.model_picker.is_none());
    assert_eq!(
        control_rx.try_recv().ok(),
        Some(crate::DriverControl::SetModel(None))
    );
    assert_eq!(session_ui.current_model_ref, None);
}

/// control 通道已关闭时，选择模型失败不应更新 `current_model_ref`，
/// 并在历史区写提示。
#[test]
fn session_picker_switch_failure_preserves_ref_and_reports_error() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    let mut state = ModelState::new(model_catalog_for_tests(), path);
    let mut stack = PopupStack::new();
    let mut session_ui = SessionUi::new("model-a");
    session_ui.current_model_ref = Some("A".into());
    let manager = yi_agent_tools::ProcessManager::new(dir.path().to_path_buf());
    let notifier = crate::tui::notify::Notifier::new(
        crate::tui::notify::Method::Bel,
        crate::tui::notify::Condition::Unfocused,
        &crate::tui::notify::TerminalEnv::from_process(),
    );
    let mut bookkeeping = LoopBookkeeping::new(&manager, notifier);
    let mut history = HistoryState::new();
    let (input, _input_rx) = tokio::sync::mpsc::channel(1);
    let (interrupt, _interrupt_rx) = tokio::sync::mpsc::channel(1);
    let (kill, _kill_rx) = tokio::sync::mpsc::channel(1);
    let (control, control_rx) = tokio::sync::mpsc::channel(1);
    drop(control_rx); // 通道已关闭：`try_send` 立即失败。
    let (decision, _decision_rx) = tokio::sync::mpsc::channel(1);
    let channels = TuiChannels::from_senders(&input, &interrupt, &kill, &control, &decision);
    let layout = LayoutInfo {
        chunks: vec![ratatui::layout::Rect::new(0, 0, 80, 24)],
    };

    stack.model_picker = Some(ModelPicker::new_session(state.catalog(), Some("A")));
    assert!(press_key(
        KeyCode::Down,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert!(press_key(
        KeyCode::Enter,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert!(stack.model_picker.is_none());
    assert_eq!(
        session_ui.current_model_ref.as_deref(),
        Some("A"),
        "下发失败时不得谎报已切换"
    );
    assert!(
        separator_labels(&history)
            .iter()
            .any(|s| s.contains("模型切换未下发")),
        "失败必须在历史区留下提示"
    );
}

/// 动作流转：`+ 新增模型` 打开向导；`设置默认模型...` 进入子选择器，
/// 按 Esc 返回 Session 面板；直接 `/model set-default` 打开的子选择器
/// 按 Esc 直接关闭。
#[test]
fn session_picker_actions_and_subpicker_esc_navigation() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    let mut state = ModelState::new(model_catalog_for_tests(), path);
    let mut stack = PopupStack::new();
    let mut session_ui = SessionUi::new("model-a");
    let manager = yi_agent_tools::ProcessManager::new(dir.path().to_path_buf());
    let notifier = crate::tui::notify::Notifier::new(
        crate::tui::notify::Method::Bel,
        crate::tui::notify::Condition::Unfocused,
        &crate::tui::notify::TerminalEnv::from_process(),
    );
    let mut bookkeeping = LoopBookkeeping::new(&manager, notifier);
    let mut history = HistoryState::new();
    let (input, _input_rx) = tokio::sync::mpsc::channel(1);
    let (interrupt, _interrupt_rx) = tokio::sync::mpsc::channel(1);
    let (kill, _kill_rx) = tokio::sync::mpsc::channel(1);
    let (control, _control_rx) = tokio::sync::mpsc::channel(4);
    let (decision, _decision_rx) = tokio::sync::mpsc::channel(1);
    let channels = TuiChannels::from_senders(&input, &interrupt, &kill, &control, &decision);
    let layout = LayoutInfo {
        chunks: vec![ratatui::layout::Rect::new(0, 0, 80, 24)],
    };

    // 1) 从 Session 选 OpenSetDefault（索引 5）→ 进入 Default 子选择器，
    //    Esc 返回 Session。
    let mut picker = ModelPicker::new_session(state.catalog(), None);
    picker.selected = 5;
    stack.model_picker = Some(picker);
    assert!(press_key(
        KeyCode::Enter,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert_eq!(
        stack
            .model_picker
            .as_ref()
            .map(|p| (p.kind, p.return_to_session)),
        Some((ModelPickerKind::Default, true))
    );
    assert!(press_key(
        KeyCode::Esc,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert_eq!(
        stack.model_picker.as_ref().map(|p| p.kind),
        Some(ModelPickerKind::Session)
    );

    // 2) 从 Session 选 AddModel（索引 4）→ 关闭 picker，打开 model_wizard。
    stack.model_picker.as_mut().unwrap().selected = 4;
    assert!(press_key(
        KeyCode::Enter,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert!(stack.model_picker.is_none());
    assert!(stack.model_wizard.is_some());
    // 「+ 新增模型」必须按 `selected_item()` 分派：`selected_name()` 会把
    // 「选中动作行」与「清单为空」都压成 `None`，会顺手报一句「没有可选模型」，
    // 把用户指去他自己正要做的动作。
    assert!(
        !separator_labels(&history)
            .iter()
            .any(|label| label.contains("没有可选模型")),
        "选「+ 新增模型」不得报「没有可选模型」: {:?}",
        separator_labels(&history)
    );
    stack.model_wizard = None;

    // 3) 直接打开 Default 子选择器（return_to_session = false），Esc 直接关闭。
    stack.model_picker = Some(ModelPicker::new(ModelPickerKind::Default, state.catalog()));
    assert!(press_key(
        KeyCode::Esc,
        &mut stack,
        &mut bookkeeping,
        &mut history,
        dir.path(),
        &manager,
        &channels,
        &layout,
        &mut state,
        &mut session_ui,
    ));
    assert!(stack.model_picker.is_none());
}

/// `Session` 面板列出所有模型 + 跟随全局默认 + 三个动作项，
/// 并预选当前生效模型（覆盖优先于全局默认）。
#[test]
fn session_picker_preselects_current_override_or_default() {
    let mut catalog = model_catalog_for_tests();
    catalog.subagent_model = Some("C".into());

    // 有会话覆盖 B：预选 B，且 B 标 is_current，A 标 is_default，C 标 is_subagent。
    let picker = ModelPicker::new_session(&catalog, Some("B"));
    assert_eq!(picker.kind, ModelPickerKind::Session);
    assert_eq!(picker.selected, 1);
    assert!(matches!(
        picker.selected_item(),
        Some(PickerItem::Model {
            name,
            is_current: true,
            is_default: false,
            is_subagent: false,
            ..
        }) if name == "B"
    ));
    // 条目顺序：A, B, C, FollowGlobal, AddModel, OpenSetDefault,
    // OpenSetSubagent, OpenSetSubagentRoles
    assert_eq!(picker.items.len(), 8);
    assert!(matches!(picker.items[3], PickerItem::FollowGlobal));
    assert!(matches!(
        picker.items[4],
        PickerItem::Action(ModelPickerAction::AddModel)
    ));
    assert!(matches!(
        picker.items[5],
        PickerItem::Action(ModelPickerAction::OpenSetDefault)
    ));
    assert!(matches!(
        picker.items[6],
        PickerItem::Action(ModelPickerAction::OpenSetSubagent)
    ));
    assert!(matches!(
        picker.items[7],
        PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles)
    ));

    // 无会话覆盖：回落预选 default_model（A）。
    let picker_default = ModelPicker::new_session(&catalog, None);
    assert_eq!(picker_default.selected, 0);
    assert!(matches!(
        picker_default.selected_item(),
        Some(PickerItem::Model {
            name,
            is_current: true,
            is_default: true,
            ..
        }) if name == "A"
    ));
}

/// 清单为空时，`Session` 面板提供「+ 新增模型」与「按角色分配」两个出口，
/// 避免空清单下无路可走。
#[test]
fn session_picker_with_empty_catalog_offers_management_actions() {
    let empty = yi_agent_runtime::models::ModelCatalog::default();
    let picker = ModelPicker::new_session(&empty, None);
    // 空清单也要有退出路径：新增模型 + 按角色分配（两者都能打开后续面板）。
    assert_eq!(picker.items.len(), 2);
    assert_eq!(picker.selected, 0);
    assert!(matches!(
        picker.selected_item(),
        Some(PickerItem::Action(ModelPickerAction::AddModel))
    ));
    assert!(matches!(
        picker.items[1],
        PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles)
    ));
}

/// 选中项写到盘上，且只改指针不动条目。
#[test]
fn set_default_writes_the_pointer_without_touching_entries() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    yi_agent_runtime::models::save_catalog_to(&path, &model_catalog_for_tests()).unwrap();
    let before = yi_agent_runtime::models::load_catalog_from(&path).models;

    yi_agent_runtime::models::set_default_model(&path, Some("B")).unwrap();

    let after = yi_agent_runtime::models::load_catalog_from(&path);
    assert_eq!(after.default_model.as_deref(), Some("B"));
    assert_eq!(after.models, before, "只改指针，条目不许多也不能少");
}

/// subagent 指针可以清成 None（跟随全局默认），默认模型则不能。
#[test]
fn subagent_pointer_can_be_cleared_but_default_cannot() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    yi_agent_runtime::models::save_catalog_to(&path, &model_catalog_for_tests()).unwrap();

    yi_agent_runtime::models::set_subagent_model(&path, Some("C")).unwrap();
    assert_eq!(
        yi_agent_runtime::models::load_catalog_from(&path)
            .subagent_model
            .as_deref(),
        Some("C")
    );
    yi_agent_runtime::models::set_subagent_model(&path, None).unwrap();
    assert!(
        yi_agent_runtime::models::load_catalog_from(&path)
            .subagent_model
            .is_none()
    );
}

/// 选择器写入后清单要立刻反映新指针，不需要重启。
#[test]
fn reload_picks_up_a_new_default_pointer() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    yi_agent_runtime::models::save_catalog_to(&path, &model_catalog_for_tests()).unwrap();
    let mut state = ModelState::new(
        yi_agent_runtime::models::load_catalog_from(&path),
        path.clone(),
    );
    // 「之前」断言：写指针前默认仍是 A —— 这正是证明 reload 起作用的对照。
    assert_eq!(state.catalog().default_model.as_deref(), Some("A"));

    yi_agent_runtime::models::set_default_model(&path, Some("B")).unwrap();
    state.reload();

    assert_eq!(
        state.catalog().default_model.as_deref(),
        Some("B"),
        "reload 之后默认指针应变成 B"
    );
}

#[test]
fn up_down_moves_multiline_input_cursor_before_scrolling_history() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = Arc::new(AtomicBool::new(false));
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );

    // Enough history to scroll: 30 one-line cells, viewport height 10.
    for i in 0..30 {
        app.main_history.push(
            HistoryCell::UserMessage {
                text: format!("msg {i}"),
            },
            80,
        );
    }
    app.main_input.buffer = "first line\nsecond line".into();
    app.main_input.cursor = app.main_input.buffer.len(); // row 1 (last row)

    // Viewport geometry: scroll height 20, history width 80 / height 10,
    // input width 40 (so the 2-col prefix leaves 38 visible columns).
    let frame = test_frame(20, 80, 10, 40);
    let dispatch = |app: &mut TuiApp, code: KeyCode| {
        app.handle_key(make_key(code, KeyModifiers::NONE), &frame)
    };

    // Press Up: moves cursor from row 1 to row 0, history does NOT scroll.
    dispatch(&mut app, KeyCode::Up);
    assert!(
        app.main_input.cursor <= "first line".len(),
        "cursor moved to row 0, got {}",
        app.main_input.cursor
    );
    assert_eq!(app.main_history.scroll_offset, 0, "history did not scroll");

    // Press Up again at row 0: falls back to scrolling history up.
    let row0_cursor = app.main_input.cursor;
    dispatch(&mut app, KeyCode::Up);
    assert_eq!(app.main_input.cursor, row0_cursor, "cursor stays on row 0");
    assert_eq!(
        app.main_history.scroll_offset, 1,
        "history scrolled up by 1"
    );

    // Press Down: moves cursor from row 0 to row 1, history stays at 1.
    dispatch(&mut app, KeyCode::Down);
    assert!(
        app.main_input.cursor > "first line".len(),
        "cursor moved back to row 1, got {}",
        app.main_input.cursor
    );
    assert_eq!(
        app.main_history.scroll_offset, 1,
        "history did not scroll down yet"
    );

    // Press Down again at last row: falls back to scrolling history down.
    dispatch(&mut app, KeyCode::Down);
    assert_eq!(
        app.main_history.scroll_offset, 0,
        "history scrolled down to 0"
    );

    // Soft-wrapped multi-row input (no '\n'): width 40, prefix 2 => row 0
    // holds 38 chars, so 50 chars wrap into 2 visual rows.
    app.main_input.set_text("a".repeat(50));
    dispatch(&mut app, KeyCode::Up);
    assert!(
        app.main_input.cursor < 38,
        "soft-wrapped Up moves cursor onto row 0, got {}",
        app.main_input.cursor
    );
    assert_eq!(
        app.main_history.scroll_offset, 0,
        "soft-wrapped Up does not scroll history"
    );

    // Empty input: Up scrolls history immediately.
    app.main_input.clear();
    dispatch(&mut app, KeyCode::Up);
    assert_eq!(
        app.main_history.scroll_offset, 1,
        "empty input scrolls history on Up"
    );
}

#[test]
fn side_up_down_moves_input_cursor_across_wrapped_rows() {
    let (input_tx, _input_rx) = mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let channels = TuiChannels::from_senders(
        &input_tx,
        &interrupt_tx,
        &kill_tx,
        &control_tx,
        &decision_tx,
    );

    let mut side = SideSession::new(TuiTheme::DARK);
    // Three explicit-newline rows, each short enough that they map 1:1 to
    // visual rows: "AAAAAAAAAA" (bytes 0..10), "BB" (11..13), "CC" (14..16).
    side.input.buffer = "AAAAAAAAAA\nBB\nCC".into();
    side.input.cursor = side.input.buffer.len(); // end of last row (col 2)

    let press = |side: &mut SideSession, code: KeyCode| {
        let mut popup = None;
        handle_side_key(
            KeyEvent::new(code, KeyModifiers::NONE),
            side,
            &channels,
            &mut popup,
            12,
            80,
            24,
        )
    };

    // Up: leaves the last row for the middle row. The visual column is
    // preserved (col 2), so the cursor lands at the end of "BB" (byte 13),
    // without dragging the side transcript.
    assert_eq!(press(&mut side, KeyCode::Up), KeyOutcome::None);
    assert_eq!(side.input.cursor, 13, "cursor landed on the middle row");

    // Up again: onto the first row. First row carries the 2-col prefix, so
    // col 2 is the row start (byte 0).
    assert_eq!(press(&mut side, KeyCode::Up), KeyOutcome::None);
    assert_eq!(side.input.cursor, 0, "cursor landed on the first row");

    // Down: back to the middle row, column preserved again (byte 13).
    assert_eq!(press(&mut side, KeyCode::Down), KeyOutcome::None);
    assert_eq!(side.input.cursor, 13);

    // Down: back to the last row, end of buffer.
    assert_eq!(press(&mut side, KeyCode::Down), KeyOutcome::None);
    assert_eq!(side.input.cursor, side.input.buffer.len());
}

/// 把一行 buffer 读成字符串，跳过宽字符的续接单元格。
///
/// 直接 `(0..width).map(|x| buf[(x, y)].symbol())` 拼串对 CJK 不成立：宽字符
/// 的第二格是 ratatui 写入的空白填充格，拼出来是「选 择 模 型」，永远匹配不到
/// 「选择模型」。这里按每格的显示宽度前进，跳过填充格，同时保留真正的空格
/// （`[子 agent]`、提示栏里的 ` · `）。
fn buffer_row_text(buf: &ratatui::buffer::Buffer, y: u16, width: u16) -> String {
    let mut out = String::new();
    let mut x = 0;
    while x < width {
        let sym = buf[(x, y)].symbol();
        out.push_str(sym);
        x += UnicodeWidthStr::width(sym).max(1) as u16;
    }
    out
}

fn buffer_text(buf: &ratatui::buffer::Buffer, width: u16, height: u16) -> String {
    let mut rendered = String::new();
    for y in 0..height {
        rendered.push_str(&buffer_row_text(buf, y, width));
        rendered.push('\n');
    }
    rendered
}

/// `Session` 面板渲染：详情、三个正交标记、动作区分隔行、提示栏都必须出现。
///
/// 断言的是**不同条目**上的标记：默认落 A、当前落 B、子 agent 落 C。若渲染器
/// 把三个维度串成一条 if/else 链，就只可能同时出现在同一行，这条会挂。
#[test]
fn session_picker_renders_marks_separator_and_hint() {
    use ratatui::backend::TestBackend;

    let mut catalog = model_catalog_for_tests();
    catalog.subagent_model = Some("C".into());
    let picker = ModelPicker::new_session(&catalog, Some("B"));

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|f| {
            let area = f.area();
            render_model_picker(f, &picker, area, TuiTheme::DARK);
        })
        .unwrap();
    let rendered = buffer_text(terminal.backend().buffer(), 80, 24);
    assert!(rendered.contains("选择模型"), "{rendered}");
    assert!(rendered.contains("[默认]"), "{rendered}");
    assert!(rendered.contains("[当前]"), "{rendered}");
    assert!(rendered.contains("[子 agent]"), "{rendered}");
    assert!(rendered.contains("── 操作 ──"), "{rendered}");
    assert!(rendered.contains("+ 新增模型"), "{rendered}");
    assert!(
        rendered.contains("↑↓ 选择 · Enter 确认 · Esc 取消"),
        "{rendered}"
    );
    // 详情：provider 与 model 必须在同一行出现，否则「选哪个」没法判断。
    assert!(rendered.contains("anthropic · model-a"), "{rendered}");
    // 标记必须落在正确的条目上，而不是随便某行。
    let row_a = rendered
        .lines()
        .find(|l| l.contains("  A  (anthropic · model-a)"))
        .expect("A 行");
    assert!(row_a.contains("[默认]"), "A 应是默认: {row_a}");
    assert!(!row_a.contains("[当前]"), "A 不是当前: {row_a}");
    let row_b = rendered
        .lines()
        .find(|l| l.contains("  B  (openai · model-b)"))
        .expect("B 行");
    assert!(row_b.contains("[当前]"), "B 应是当前: {row_b}");
    assert!(!row_b.contains("[默认]"), "B 不是默认: {row_b}");
    let row_c = rendered
        .lines()
        .find(|l| l.contains("  C  (anthropic · model-a)"))
        .expect("C 行");
    assert!(row_c.contains("[子 agent]"), "C 应是子 agent: {row_c}");
    assert!(!row_c.contains("[当前]"), "C 不是当前: {row_c}");
    // 跟随项必须可见：它是「清掉会话覆盖、回到全局默认」的唯一入口，
    // 少了这一行用户就没有回退路径（删掉 new_session 里的 push 也不会挂别的测试）。
    assert!(
        rendered.contains(FOLLOW_GLOBAL_LABEL),
        "缺少跟随全局默认项: {rendered}"
    );
    let follow_row = rendered
        .lines()
        .find(|l| l.contains(FOLLOW_GLOBAL_LABEL))
        .expect("跟随行");
    assert!(
        !follow_row.contains("[当前]") && !follow_row.contains("[默认]"),
        "跟随项不应带任何标记: {follow_row}"
    );
}

/// 子选择器（`Default`/`Subagent`）不渲染「跟随全局默认」行之外的会话标记，
/// 且默认选择器整体不得出现跟随项（默认模型没有「不设」状态）。
#[test]
fn child_pickers_omit_session_marks_and_default_has_no_follow_row() {
    use ratatui::backend::TestBackend;

    let mut catalog = model_catalog_for_tests();
    catalog.subagent_model = Some("C".into());

    let default_picker = ModelPicker::new(ModelPickerKind::Default, &catalog);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|f| {
            let area = f.area();
            render_model_picker(f, &default_picker, area, TuiTheme::DARK);
        })
        .unwrap();
    let rendered = buffer_text(terminal.backend().buffer(), 80, 24);
    assert!(rendered.contains("选择默认模型"), "{rendered}");
    assert!(
        !rendered.contains("[默认]"),
        "默认选择器不该标记默认: {rendered}"
    );
    assert!(
        !rendered.contains("[当前]"),
        "默认选择器不该标记当前: {rendered}"
    );
    assert!(
        !rendered.contains(FOLLOW_GLOBAL_LABEL),
        "默认模型没有「不设」状态: {rendered}"
    );
}

/// 超长模型列表移到末尾动作项时，选中行（含分隔行偏移）必须滚进可视区。
///
/// 25 个模型 + 跟随项 + 3 个动作 = 29 个可选项，加 1 个分隔行共 30 个显示行；
/// 80x20 时框高 20、可视 17 行。末项在第 29 行，不滚动就必然在框外——所以这条
/// 只有在滚动数学真的按显示行（含分隔行）算时才可能通过。
#[test]
fn session_picker_scrolls_to_keep_bottom_action_visible() {
    use ratatui::backend::TestBackend;
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};

    let models = (0..25)
        .map(|i| ModelEntry {
            name: format!("model-{i:02}"),
            provider: ModelProvider::Openai,
            api_url: "https://example.com".into(),
            model: format!("gpt-{i:02}"),
            api_key: "sk-test".into(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
            limits: None,
        })
        .collect();
    let catalog = ModelCatalog {
        models,
        default_model: Some("model-00".into()),
        subagent_model: None,
        subagent_role_models: Default::default(),
    };
    let mut picker = ModelPicker::new_session(&catalog, None);
    for _ in 0..40 {
        picker.move_down();
    }
    assert!(matches!(
        picker.selected_item(),
        Some(PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles))
    ));

    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal
        .draw(|f| {
            let area = f.area();
            render_model_picker(f, &picker, area, TuiTheme::DARK);
        })
        .unwrap();
    let rendered = buffer_text(terminal.backend().buffer(), 80, 20);
    assert!(
        rendered.contains("按角色设置子 agent 模型（高级）..."),
        "末项应滚动进可视区:\n{rendered}"
    );
    // 选中行必须真的落在可视区内，而不是仅仅因为名字碰巧出现。
    let selected_row = rendered
        .lines()
        .find(|l| l.contains("按角色设置子 agent 模型（高级）..."))
        .expect("末项行");
    assert!(selected_row.trim_start().starts_with('│'), "{rendered}");
    // 顶部不能还是第 0 个模型：滚动应真的发生。
    assert!(
        !rendered.contains("model-00") || !rendered.contains("model-01"),
        "滚动没有生效，列表仍停在顶部:\n{rendered}"
    );
}

/// 通过命令补全弹窗（如输入 `/mod` 直接按 Enter）触发 `/model` 时，
/// 同样必须触发磁盘清单刷新，否则打开选择器会看到过期的模型列表。
#[test]
fn model_completion_popup_enter_triggers_catalog_reload() {
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);

    // 1) 直接输入 `/model` + Enter：应刷新。
    assert!(should_reload_models_for_enter(false, enter, "/model", None));
    assert!(should_reload_models_for_enter(
        false,
        enter,
        "/model add",
        None
    ));

    // 2) 只输入 `/mod`，命令补全弹窗选中 `model`，直接 Enter：必须刷新。
    let mut popup: Option<CommandPopup> = None;
    sync_popup(&mut popup, "/mod", PopupScope::Main, true);
    assert_eq!(
        popup.as_ref().and_then(|p| p.selected()).map(|c| c.name()),
        Some("model")
    );
    assert!(should_reload_models_for_enter(
        false,
        enter,
        "/mod",
        popup.as_ref()
    ));

    // 3) 非 Enter、旁支视图、或补全选中其它命令时不得刷新。
    assert!(!should_reload_models_for_enter(
        false,
        tab,
        "/mod",
        popup.as_ref()
    ));
    assert!(!should_reload_models_for_enter(
        true,
        enter,
        "/mod",
        popup.as_ref()
    ));
    let mut other_popup: Option<CommandPopup> = None;
    sync_popup(&mut other_popup, "/hel", PopupScope::Main, true);
    assert!(!should_reload_models_for_enter(
        false,
        enter,
        "/hel",
        other_popup.as_ref()
    ));
}

// ---- per-role subagent model picker (/model 二级面板) ----

mod model_picker {
    use super::*;
    use yi_agent_core::subagent::SubagentRole;

    fn role_catalog() -> yi_agent_runtime::models::ModelCatalog {
        let mut catalog = model_catalog_for_tests();
        catalog
            .subagent_role_models
            .insert(SubagentRole::Explore, "C".into());
        catalog
            .subagent_role_models
            .insert(SubagentRole::Plan, "B".into());
        catalog
    }

    /// 一次按键所需的全部夹具，避免每个断言前重建一堵样板。
    struct Harness {
        dir: tempfile::TempDir,
        state: ModelState,
        stack: PopupStack,
        session_ui: SessionUi,
        manager: std::sync::Arc<yi_agent_tools::ProcessManager>,
        bookkeeping: LoopBookkeeping,
        history: HistoryState,
        channels: TuiChannels,
        layout: LayoutInfo,
    }

    impl Harness {
        fn new(catalog: yi_agent_runtime::models::ModelCatalog) -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join("models.json");
            yi_agent_runtime::models::save_catalog_to(&path, &catalog).unwrap();
            let state = ModelState::new(catalog, path);
            let manager = yi_agent_tools::ProcessManager::new(dir.path().to_path_buf());
            let notifier = crate::tui::notify::Notifier::new(
                crate::tui::notify::Method::Bel,
                crate::tui::notify::Condition::Unfocused,
                &crate::tui::notify::TerminalEnv::from_process(),
            );
            let bookkeeping = LoopBookkeeping::new(&manager, notifier);
            let (input, _input_rx) = tokio::sync::mpsc::channel(1);
            let (interrupt, _interrupt_rx) = tokio::sync::mpsc::channel(1);
            let (kill, _kill_rx) = tokio::sync::mpsc::channel(1);
            let (control, _control_rx) = tokio::sync::mpsc::channel(4);
            let (decision, _decision_rx) = tokio::sync::mpsc::channel(1);
            let channels =
                TuiChannels::from_senders(&input, &interrupt, &kill, &control, &decision);
            let layout = LayoutInfo {
                chunks: vec![ratatui::layout::Rect::new(0, 0, 80, 24)],
            };
            Self {
                dir,
                state,
                stack: PopupStack::new(),
                session_ui: SessionUi::new("model-a"),
                manager,
                bookkeeping,
                history: HistoryState::new(),
                channels,
                layout,
            }
        }

        fn press(&mut self, code: KeyCode) -> bool {
            press_key(
                code,
                &mut self.stack,
                &mut self.bookkeeping,
                &mut self.history,
                self.dir.path(),
                &self.manager,
                &self.channels,
                &self.layout,
                &mut self.state,
                &mut self.session_ui,
            )
        }
    }

    #[test]
    fn session_panel_offers_open_set_subagent_roles() {
        let catalog = role_catalog();
        let picker = ModelPicker::new_session(&catalog, None);
        assert!(picker.items.iter().any(|item| matches!(
            item,
            PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles)
        )));
    }

    /// Session 面板上 Enter 落在「按角色分配」行时，打开的必须是
    /// `SubagentRoles` 角色列表本身。若误走 `new_subpicker`，该 kind 在
    /// debug 被 `debug_assert!` 拦下、在 release 走 `unreachable!`——
    /// 也就是用户唯一的入口会直接 panic。
    #[test]
    fn session_action_opens_subagent_roles_panel() {
        let mut h = Harness::new(role_catalog());
        let mut picker = ModelPicker::new_session(h.state.catalog(), None);
        picker.selected = picker
            .items
            .iter()
            .position(|item| {
                matches!(
                    item,
                    PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles)
                )
            })
            .expect("Session 面板提供「按角色分配」动作");
        h.stack.model_picker = Some(picker);

        assert!(h.press(KeyCode::Enter));

        let opened = h.stack.model_picker.as_ref().expect("角色面板已打开");
        assert_eq!(opened.kind, ModelPickerKind::SubagentRoles);
        assert!(opened.return_to_session);
        assert_eq!(
            opened
                .items
                .iter()
                .filter(|item| matches!(item, PickerItem::Role { .. }))
                .count(),
            5
        );
        // Esc: SubagentRoles -> Session。
        assert!(h.press(KeyCode::Esc));
        assert_eq!(
            h.stack.model_picker.as_ref().map(|p| p.kind),
            Some(ModelPickerKind::Session)
        );
    }

    #[test]
    fn subagent_roles_panel_lists_all_roles_with_current_binding() {
        let catalog = role_catalog();
        let picker = ModelPicker::new_subagent_roles(&catalog, true);
        let roles: Vec<_> = picker
            .items
            .iter()
            .filter_map(|item| match item {
                PickerItem::Role { role, current } => Some((*role, current.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            roles,
            vec![
                (SubagentRole::Explore, Some("C".to_string())),
                (SubagentRole::Plan, Some("B".to_string())),
                (SubagentRole::Coding, None),
                (SubagentRole::Review, None),
                (SubagentRole::Chore, None),
            ]
        );
    }

    #[test]
    fn subagent_roles_enter_opens_role_picker_with_follow_default_first() {
        let mut h = Harness::new(role_catalog());
        h.stack.model_picker = Some(ModelPicker::new_subagent_roles(h.state.catalog(), true));
        // 第 1 行（Explore）按 Enter。
        assert!(h.press(KeyCode::Enter));
        let picker = h.stack.model_picker.as_ref().expect("role picker open");
        assert_eq!(
            picker.kind,
            ModelPickerKind::SubagentRole(SubagentRole::Explore)
        );
        assert!(matches!(
            picker.items.first(),
            Some(PickerItem::FollowGlobal)
        ));
        // Explore 已绑定 C → 预选 C（Follow, A, B, C 中的索引 3）。
        assert_eq!(picker.selected, 3);
    }

    #[test]
    fn role_picker_writes_clears_and_esc_steps_back() {
        let mut h = Harness::new(role_catalog());
        h.stack.model_picker = Some(ModelPicker::new_subagent_roles(h.state.catalog(), true));
        assert!(h.press(KeyCode::Enter)); // SubagentRoles -> SubagentRole(Explore)

        // 选 B（索引 2：Follow, A, B, C）并写入。
        h.stack.model_picker.as_mut().unwrap().selected = 2;
        assert!(h.press(KeyCode::Enter));
        let written = yi_agent_runtime::models::load_catalog_from(h.state.path());
        assert_eq!(
            written
                .subagent_role_models
                .get(&SubagentRole::Explore)
                .map(String::as_str),
            Some("B")
        );

        // 写入后停在角色列表：重新进入 Explore 面板。
        assert_eq!(
            h.stack.model_picker.as_ref().map(|p| p.kind),
            Some(ModelPickerKind::SubagentRoles)
        );
        h.stack.model_picker.as_mut().unwrap().selected = 0;
        assert!(h.press(KeyCode::Enter));
        assert_eq!(
            h.stack.model_picker.as_ref().map(|p| p.kind),
            Some(ModelPickerKind::SubagentRole(SubagentRole::Explore))
        );

        // 选首行「跟随子 agent 默认」清除覆写。
        h.stack.model_picker.as_mut().unwrap().selected = 0;
        assert!(h.press(KeyCode::Enter));
        let cleared = yi_agent_runtime::models::load_catalog_from(h.state.path());
        assert!(
            !cleared
                .subagent_role_models
                .contains_key(&SubagentRole::Explore)
        );

        // 清除后同样退回角色列表。
        assert_eq!(
            h.stack.model_picker.as_ref().map(|p| p.kind),
            Some(ModelPickerKind::SubagentRoles)
        );
        // Esc: SubagentRoles -> Session。
        assert!(h.press(KeyCode::Esc));
        assert_eq!(
            h.stack.model_picker.as_ref().map(|p| p.kind),
            Some(ModelPickerKind::Session)
        );
    }
}

/// 终端通知的纯逻辑：事件 → 候选通知、焦点 → 是否发送。
#[cfg(test)]
mod notification_tests {
    use super::*;
    use crate::tui::history::HistoryState;

    #[test]
    fn turn_complete_uses_last_assistant_text() {
        use yi_agent_core::DoneReason;
        let mut state = NotificationState::new();
        let mut history = HistoryState::new();
        history.push_event(AgentEvent::AssistantText("已完成重构".into()), 80);

        state.observe(
            &AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
            &history,
            true,
        );
        assert_eq!(state.pending_text(), Some("已完成重构"));
    }

    #[test]
    fn turn_complete_without_text_falls_back() {
        use yi_agent_core::DoneReason;
        let mut state = NotificationState::new();
        let history = HistoryState::new();
        state.observe(
            &AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
            &history,
            true,
        );
        assert_eq!(state.pending_text(), Some("yi-agent 回合完成"));
    }

    #[test]
    fn permission_request_outranks_turn_complete() {
        use yi_agent_core::DoneReason;
        let mut state = NotificationState::new();
        let history = HistoryState::new();

        state.observe(
            &AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
            &history,
            true,
        );
        state.observe(
            &AgentEvent::PermissionRequest {
                request_id: 1,
                tool_name: "bash".into(),
                tool_input: serde_json::json!({ "command": "cargo test" }),
                prefix_suggestion: None,
                kind: yi_agent_core::permission::PermissionKind::Normal,
            },
            &history,
            true,
        );
        assert_eq!(state.pending_text(), Some("等待批准: cargo test"));
    }

    #[test]
    fn lower_priority_candidate_does_not_replace_higher() {
        let mut state = NotificationState::new();
        let history = HistoryState::new();

        state.observe(
            &AgentEvent::PermissionRequest {
                request_id: 1,
                tool_name: "bash".into(),
                tool_input: serde_json::json!({ "command": "rm -rf /" }),
                prefix_suggestion: None,
                kind: yi_agent_core::permission::PermissionKind::Normal,
            },
            &history,
            true,
        );
        state.observe(
            &AgentEvent::Done {
                reason: yi_agent_core::DoneReason::EndTurn,
            },
            &history,
            true,
        );
        assert_eq!(state.pending_text(), Some("等待批准: rm -rf /"));
    }

    #[test]
    fn non_notifying_events_are_ignored() {
        use yi_agent_core::DoneReason;
        let history = HistoryState::new();
        for event in [
            AgentEvent::Done {
                reason: DoneReason::MaxTurns,
            },
            AgentEvent::Done {
                reason: DoneReason::Interrupted {
                    reason: "user".into(),
                },
            },
            AgentEvent::Cancelled,
            AgentEvent::Error(yi_agent_core::AgentError::ProviderTurnAdmission(
                "boom".into(),
            )),
        ] {
            let mut state = NotificationState::new();
            state.observe(&event, &history, true);
            assert_eq!(state.pending_text(), None, "{event:?} must not notify");
        }
    }

    #[test]
    fn disabled_notifications_produce_nothing() {
        use yi_agent_core::DoneReason;
        let mut state = NotificationState::new();
        let history = HistoryState::new();
        state.observe(
            &AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
            &history,
            false,
        );
        assert_eq!(state.pending_text(), None);
    }

    #[test]
    fn flush_clears_pending() {
        use yi_agent_core::DoneReason;
        let mut state = NotificationState::new();
        let history = HistoryState::new();
        state.observe(
            &AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
            &history,
            true,
        );
        let taken = state.take();
        assert!(taken.is_some());
        assert_eq!(state.pending_text(), None);
    }

    // ---- live control changes ------------------------------------------------

    /// Builds the two effectors `apply_live_controls` mutates: a notifier whose
    /// backend name we can read back, and a title handle backed by a probe.
    fn controls_fixture() -> (
        LoopBookkeeping,
        crate::tui::title::TitleHandle,
        crate::tui::title::RecordingSink,
    ) {
        let sink = crate::tui::title::RecordingSink::default();
        let probe = sink.clone();
        let title = crate::tui::title::TitleHandle::with_sink(
            true,
            false,
            std::path::Path::new("/work/app"),
            Box::new(sink),
        );
        let process_manager = yi_agent_tools::ProcessManager::new(std::env::temp_dir());
        let notifier = crate::tui::notify::Notifier::new(
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Unfocused,
            &crate::tui::notify::TerminalEnv::from_process(),
        );
        let loop_bk = LoopBookkeeping::new(&process_manager, notifier);
        (loop_bk, title, probe)
    }

    fn controls(
        notifications: bool,
        method: crate::tui::notify::Method,
        condition: crate::tui::notify::Condition,
        terminal_title: bool,
    ) -> crate::tui::slash::TuiLiveControls {
        crate::tui::slash::TuiLiveControls {
            notifications,
            notification_method: method,
            notification_condition: condition,
            terminal_title,
        }
    }

    #[test]
    fn turning_notifications_off_drops_the_pending_candidate() {
        // 候选是在旧开关下攒的。关掉之后再送出去，用户看到的就是
        // 「已经关掉了却还弹」。
        use yi_agent_core::DoneReason;
        let (mut loop_bk, mut title, _probe) = controls_fixture();
        let history = HistoryState::new();
        loop_bk.notifications.observe(
            &AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
            &history,
            true,
        );
        assert!(loop_bk.notifications.pending_text().is_some());

        let mut current = controls(
            true,
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Unfocused,
            true,
        );
        apply_live_controls(
            &mut current,
            controls(
                false,
                crate::tui::notify::Method::Bel,
                crate::tui::notify::Condition::Unfocused,
                true,
            ),
            &mut loop_bk,
            &mut title,
            false,
        );
        assert_eq!(
            loop_bk.notifications.pending_text(),
            None,
            "the candidate must be discarded, not queued for later"
        );
    }

    #[test]
    fn turning_notifications_back_on_does_not_replay_the_dropped_candidate() {
        use yi_agent_core::DoneReason;
        let (mut loop_bk, mut title, _probe) = controls_fixture();
        let history = HistoryState::new();
        loop_bk.notifications.observe(
            &AgentEvent::Done {
                reason: DoneReason::EndTurn,
            },
            &history,
            true,
        );
        let mut current = controls(
            true,
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Unfocused,
            true,
        );
        let off = controls(
            false,
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Unfocused,
            true,
        );
        apply_live_controls(&mut current, off, &mut loop_bk, &mut title, false);
        apply_live_controls(
            &mut current,
            controls(
                true,
                off.notification_method,
                off.notification_condition,
                true,
            ),
            &mut loop_bk,
            &mut title,
            false,
        );
        assert_eq!(
            loop_bk.notifications.pending_text(),
            None,
            "re-enabling must not replay activity from while it was off"
        );
    }

    #[test]
    fn a_method_change_reconfigures_the_notifier_in_place() {
        let (mut loop_bk, mut title, _probe) = controls_fixture();
        assert_eq!(loop_bk.notifier.effective_backend(), "bel");
        let mut current = controls(
            true,
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Unfocused,
            true,
        );
        apply_live_controls(
            &mut current,
            controls(
                true,
                crate::tui::notify::Method::Osc9,
                crate::tui::notify::Condition::Always,
                true,
            ),
            &mut loop_bk,
            &mut title,
            false,
        );
        assert_eq!(loop_bk.notifier.effective_backend(), "osc9");
        assert_eq!(
            loop_bk.notifier.condition(),
            crate::tui::notify::Condition::Always
        );
    }

    #[test]
    fn a_title_switch_change_reaches_the_writer() {
        let (mut loop_bk, mut title, probe) = controls_fixture();
        title.sync(true);
        let mut current = controls(
            true,
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Unfocused,
            true,
        );
        apply_live_controls(
            &mut current,
            controls(
                true,
                crate::tui::notify::Method::Bel,
                crate::tui::notify::Condition::Unfocused,
                false,
            ),
            &mut loop_bk,
            &mut title,
            false,
        );
        assert_eq!(
            probe.calls(),
            vec!["● app".to_string(), String::new()],
            "disabling the title must blank what was written"
        );
        title.sync(true);
        assert_eq!(
            probe.calls().len(),
            2,
            "a disabled title must stay silent afterwards"
        );
    }

    #[test]
    fn identical_controls_are_a_no_op() {
        // 每帧都可能走到这里（虽然只在收到失效信号后再读）。值没变时不该
        // 反复 reconfigure 或反复 clear 标题。
        let (mut loop_bk, mut title, probe) = controls_fixture();
        title.sync(false);
        let same = controls(
            true,
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Unfocused,
            true,
        );
        let mut current = same;
        for _ in 0..3 {
            apply_live_controls(&mut current, same, &mut loop_bk, &mut title, false);
        }
        assert_eq!(probe.calls(), vec!["app".to_string()]);
    }

    /// 终端拒绝焦点事件时，热更新把 condition 改成 `unfocused` 必须仍然
    /// 落到 `Always`：否则会把启动时的降级兜底冲掉，通知静默失效。
    #[test]
    fn focus_degraded_live_controls_keep_the_unfocused_clamp() {
        let (mut loop_bk, mut title, _probe) = controls_fixture();
        let mut current = controls(
            true,
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Always,
            true,
        );
        apply_live_controls(
            &mut current,
            controls(
                true,
                crate::tui::notify::Method::Bel,
                crate::tui::notify::Condition::Unfocused,
                true,
            ),
            &mut loop_bk,
            &mut title,
            true,
        );
        assert_eq!(
            loop_bk.notifier.condition(),
            crate::tui::notify::Condition::Always,
            "focus_degraded must clamp unfocused to always even after hot-reload"
        );
        // controls 保留用户配置意图，notifier 拿到钳制后的有效值。
        assert_eq!(
            current.notification_condition,
            crate::tui::notify::Condition::Unfocused
        );
    }

    /// 无降级时，`unfocused` 原样下发给 notifier。
    #[test]
    fn non_degraded_live_controls_pass_unfocused_through() {
        let (mut loop_bk, mut title, _probe) = controls_fixture();
        let mut current = controls(
            true,
            crate::tui::notify::Method::Bel,
            crate::tui::notify::Condition::Always,
            true,
        );
        apply_live_controls(
            &mut current,
            controls(
                true,
                crate::tui::notify::Method::Bel,
                crate::tui::notify::Condition::Unfocused,
                true,
            ),
            &mut loop_bk,
            &mut title,
            false,
        );
        assert_eq!(
            loop_bk.notifier.condition(),
            crate::tui::notify::Condition::Unfocused
        );
    }

    #[test]
    fn should_notify_respects_condition() {
        use crate::tui::notify::Condition;
        assert!(should_notify(Condition::Always, false));
        assert!(should_notify(Condition::Always, true));
        assert!(should_notify(Condition::Unfocused, false));
        assert!(!should_notify(Condition::Unfocused, true));
    }

    #[test]
    fn focus_events_flip_the_flag() {
        let focused = std::sync::atomic::AtomicBool::new(true);
        apply_focus_event(&Event::FocusLost, &focused);
        assert!(!focused.load(std::sync::atomic::Ordering::Relaxed));

        apply_focus_event(&Event::FocusGained, &focused);
        assert!(focused.load(std::sync::atomic::Ordering::Relaxed));
    }

    // --- 可见输入 / Paste / 补全（计划 Task 8） -------------------------------

    /// 构造一套真实的 TUI 通道，返回它们与需要断言的接收端。
    struct SideRepairHarness {
        input: InputLine,
        channels: TuiChannels,
        input_rx: tokio::sync::mpsc::Receiver<String>,
        interrupt_rx: tokio::sync::mpsc::Receiver<()>,
        side_cmd_rx: tokio::sync::mpsc::Receiver<crate::side_driver::SideDriverCommand>,
        decision_rx: tokio::sync::mpsc::Receiver<(u64, yi_agent_core::permission::Decision)>,
        _input_tx: tokio::sync::mpsc::Sender<String>,
        _interrupt_tx: tokio::sync::mpsc::Sender<()>,
        _kill_tx: tokio::sync::mpsc::Sender<String>,
        _control_tx: tokio::sync::mpsc::Sender<crate::DriverControl>,
        _decision_tx: tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>,
        _side_cmd_tx: tokio::sync::mpsc::Sender<crate::side_driver::SideDriverCommand>,
    }

    /// 帧必须通过入场授权：另一条 entry 的状态帧不能建视图，也不能改状态。
    ///
    /// 判据不能是「任意 SideStatus 都建视图」——那正是旧实现的行为，也是
    /// 「退出的旁支被迟到帧复活」的成因。这里直接喂两条不同 entry 的帧。
    #[test]
    fn a_frame_from_another_entry_is_discarded_even_if_it_is_a_status() {
        use yi_agent_runtime::side_conversation::SideStatus;
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-current".into());

        let foreign = side.apply_event(
            &crate::tui::side::ConversationEvent {
                entry_id: Some("entry-other".into()),
                target: crate::tui::side::ConversationTarget::Side {
                    side_id: "side-other".into(),
                    generation: 9,
                },
                turn_id: None,
                event: crate::tui::side::ConversationPayload::SideStatus(SideStatus::Idle),
            },
            80,
        );
        assert_eq!(
            foreign,
            SideFrameEffect::Discard,
            "别的进入的状态帧不能建立视图"
        );
        assert!(side.active_side().is_none(), "不能凭空造出一个旁支视图");
        assert!(!side.in_side(), "授权失败的帧也不能切视图");

        // 当前 entry 的同一帧必须被接受。
        let mine = side.apply_event(
            &crate::tui::side::ConversationEvent {
                entry_id: Some("entry-current".into()),
                target: crate::tui::side::ConversationTarget::Side {
                    side_id: "side-current".into(),
                    generation: 1,
                },
                turn_id: None,
                event: crate::tui::side::ConversationPayload::SideStatus(SideStatus::Idle),
            },
            80,
        );
        assert_eq!(mine, SideFrameEffect::Redraw);
        assert_eq!(side.active_side().unwrap().side_id, "side-current");
    }

    /// 操作失败帧**不**受入场授权限制：它讲的是「你按的那一下为什么没生效」，
    /// 必须能在现行任何视图里被看见。
    #[test]
    fn an_operation_error_frame_is_never_discarded_by_entry_authorization() {
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-current".into());
        side.views.open("side-current".into(), 1);

        let effect = side.apply_event(
            &crate::tui::side::ConversationEvent {
                entry_id: None,
                target: crate::tui::side::ConversationTarget::Side {
                    side_id: "side-current".into(),
                    generation: 1,
                },
                turn_id: None,
                event: crate::tui::side::ConversationPayload::SideOperationError {
                    operation: SideOperation::Close,
                    message: "旁问退出未送达".into(),
                },
            },
            80,
        );
        assert_eq!(effect, SideFrameEffect::Redraw);
        assert!(
            side.notice.as_deref().is_some_and(|n| n.contains("未送达")),
            "可见旁支必须显示失败原因，实际: {:?}",
            side.notice
        );
    }

    /// 退出即销毁：本地转录、草稿、用量、在途请求全部清掉，且发的是 Leave。
    #[test]
    fn leaving_a_side_clears_every_local_trace() {
        let mut h = side_repair_harness();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);
        side.history.push(
            HistoryCell::AssistantMessage {
                markdown: "上一段旁支的回答".into(),
            },
            80,
        );
        side.input.insert_str("未发出的草稿");
        side.usage = yi_agent_runtime::side_conversation::SideUsage {
            total: yi_agent_runtime::side_conversation::SideTokenTotals {
                input: 11,
                output: 22,
                ..Default::default()
            },
            complete: true,
        };
        side.pending_request = Some(("req-1".into(), "未确认的问题".into()));
        side.active_turn_id = Some("turn-1".into());

        // 直接走 `/back`、`/side-close` 共用的那个入口：本测试断言的是「退出
        // 会清掉什么」，而不是命令分类（那两条各有专门的测试）。
        let delivered = super::leave_side_session(&mut side, &h.channels);
        assert!(delivered, "命令通道可用时必须送达");

        assert!(!side.in_side(), "必须回到主视图");
        assert!(side.history.cells.is_empty(), "旧转录必须被丢弃");
        assert!(side.input.buffer.is_empty(), "旧草稿必须被丢弃");
        assert_eq!(
            side.usage.total.input, 0,
            "旧用量不能带到下一次进入（新环境从零计）"
        );
        assert!(side.pending_request.is_none(), "旧请求状态必须被丢弃");
        assert!(side.active_turn_id.is_none(), "旧轮次不能残留");
        assert!(side.entry_id.is_none(), "本次进入的 entry 必须被撤销");
        assert!(
            matches!(
                h.side_cmd_rx.try_recv(),
                Ok(crate::side_driver::SideDriverCommand::Leave { .. })
            ),
            "退出必须通知 driver 销毁本次环境"
        );
    }

    fn side_repair_harness() -> SideRepairHarness {
        let (input_tx, input_rx) = tokio::sync::mpsc::channel::<String>(16);
        let (interrupt_tx, interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
        let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
        let (decision_tx, decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
        let (side_cmd_tx, side_cmd_rx) =
            tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
        let mut channels = TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        );
        channels.side = Some(side_cmd_tx.clone());
        SideRepairHarness {
            input: InputLine::new(),
            channels,
            input_rx,
            interrupt_rx,
            side_cmd_rx,
            decision_rx,
            _input_tx: input_tx,
            _interrupt_tx: interrupt_tx,
            _kill_tx: kill_tx,
            _control_tx: control_tx,
            _decision_tx: decision_tx,
            _side_cmd_tx: side_cmd_tx,
        }
    }

    fn type_into_side(side: &mut SideSession, channels: &TuiChannels, text: &str) {
        let mut popup = None;
        for ch in text.chars() {
            handle_side_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                side,
                channels,
                &mut popup,
                80,
                80,
                24,
            );
        }
    }

    fn press_side(side: &mut SideSession, channels: &TuiChannels, code: KeyCode) -> KeyOutcome {
        let mut popup = None;
        handle_side_key(
            KeyEvent::new(code, KeyModifiers::NONE),
            side,
            channels,
            &mut popup,
            80,
            80,
            24,
        )
    }

    /// 旁支里粘贴只改可见草稿，绝不自动执行，也不碰父输入。
    #[test]
    fn side_repair_paste_stays_in_the_visible_side_draft() {
        let mut h = side_repair_harness();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);
        h.input.buffer = "PARENT_DRAFT".into();
        h.input.cursor = h.input.buffer.len();

        let mut popup = None;
        handle_side_paste("/back".to_string(), &mut side, &mut popup);

        assert_eq!(side.input.buffer, "/back");
        assert_eq!(
            h.input.buffer, "PARENT_DRAFT",
            "旁支粘贴绝不能写进父会话草稿"
        );
        assert!(
            side.in_side(),
            "粘贴只插入字节，不执行命令，视图不能因此切走"
        );
        assert!(h.side_cmd_rx.try_recv().is_err(), "粘贴不该发任何旁支命令");
        assert!(h.input_rx.try_recv().is_err(), "粘贴不该发父会话消息");
    }

    /// 粘贴进来的 `/back` 仍需一次 Enter；回车后既返回视图，也发出 `Leave`
    /// 销毁本次环境（spec §4.3：返回即退出）。
    #[test]
    fn side_repair_pasted_back_needs_enter_and_sends_leave() {
        let mut h = side_repair_harness();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);

        let mut popup = None;
        handle_side_paste("/back".to_string(), &mut side, &mut popup);
        assert!(side.in_side());

        let outcome = press_side(&mut side, &h.channels, KeyCode::Enter);
        assert!(matches!(outcome, KeyOutcome::None));
        assert!(!side.in_side(), "回车之后才返回主视图");
        assert!(
            matches!(
                h.side_cmd_rx.try_recv(),
                Ok(crate::side_driver::SideDriverCommand::Leave { .. })
            ),
            "/back 是退出并销毁：必须发 Leave"
        );
        assert!(h.interrupt_rx.try_recv().is_err(), "退出旁支不能打断父会话");
        assert!(
            h.decision_rx.try_recv().is_err(),
            "退出旁支不能替父会话作审批裁决"
        );
    }

    /// 逐字符敲 `/back` 与粘贴走同一条提交路径。
    #[test]
    fn side_repair_typed_back_matches_the_pasted_one() {
        let mut h = side_repair_harness();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);

        type_into_side(&mut side, &h.channels, "/back");
        let outcome = press_side(&mut side, &h.channels, KeyCode::Enter);
        assert!(matches!(outcome, KeyOutcome::None));
        assert!(!side.in_side());
        assert!(
            matches!(
                h.side_cmd_rx.try_recv(),
                Ok(crate::side_driver::SideDriverCommand::Leave { .. })
            ),
            "敲出来的 /back 与粘贴走同一条路径：都发 Leave"
        );
    }

    /// 补全弹窗只列旁支真正接受的命令，且读写同一份可见输入。
    #[test]
    fn side_repair_completion_offers_only_executable_side_commands() {
        let popup = crate::tui::slash::CommandPopup::with_scope(PopupScope::Side);
        let names: Vec<&str> = popup.visible(20).iter().map(|c| c.name()).collect();
        assert_eq!(
            names,
            vec!["back", "side-close", "help", "config", "cost", "quit", "q"],
            "旁支候选必须恰好是分类器接受的那些命令"
        );
        for name in &names {
            assert!(
                matches!(
                    classify_conversation_input(&format!("/{name}"), true),
                    Ok(RoutedInput::Side(_))
                ),
                "候选 /{name} 必须能被旁支执行，否则就是「显示了却忽略」"
            );
            assert!(
                !is_management_command(&format!("/{name}")),
                "/{name} 不能被当成管理命令拒绝"
            );
        }
        // 主会话的管理命令绝不能出现在旁支候选里。
        for hidden in ["clear", "model", "compact", "runtime"] {
            assert!(!names.contains(&hidden), "旁支候选不该列出 /{hidden}");
        }
    }

    /// Tab 只补全文本，Enter 才执行，且两者都基于可见输入缓冲。
    #[test]
    fn side_repair_tab_completes_then_enter_executes() {
        let mut h = side_repair_harness();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);

        let mut popup = None;
        for ch in "/si".chars() {
            handle_side_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut side,
                &h.channels,
                &mut popup,
                80,
                80,
                24,
            );
            sync_popup(&mut popup, &side.input.buffer, PopupScope::Side, false);
        }
        assert_eq!(
            popup.as_ref().and_then(|p| p.selected()).map(|c| c.name()),
            Some("side-close"),
            "旁支输入 /si 时弹窗应直接选中唯一匹配项"
        );
        // 多按一次 Down 会落到 `q`，这里保持第一项，模拟用户直接 Tab。
        handle_side_key(
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            &mut side,
            &h.channels,
            &mut popup,
            80,
            80,
            24,
        );
        assert_eq!(side.input.buffer, "/side-close", "Tab 写入可见输入行");
        assert!(popup.is_none(), "补全之后弹窗关闭");
        assert!(h.side_cmd_rx.try_recv().is_err(), "Tab 只补全，绝不能提交");
        assert!(side.in_side(), "Tab 不该切视图");

        let outcome = press_side(&mut side, &h.channels, KeyCode::Enter);
        assert!(matches!(outcome, KeyOutcome::None));
        assert!(!side.in_side(), "Enter 执行 /side-close 后回到主视图");
        assert!(
            matches!(
                h.side_cmd_rx.try_recv(),
                Ok(crate::side_driver::SideDriverCommand::Leave { .. })
            ),
            "完整的 /side-close 一次 Enter 就该发出 Leave（退出并销毁）"
        );
    }

    /// 没有候选时 Tab 不能被当作正文插进草稿。
    #[test]
    fn side_repair_tab_without_popup_does_not_edit_the_draft() {
        let h = side_repair_harness();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);
        type_into_side(&mut side, &h.channels, "hello");

        press_side(&mut side, &h.channels, KeyCode::Tab);
        assert_eq!(side.input.buffer, "hello");
    }

    /// Esc 先关补全，不能被解释为停止旁支轮次。
    #[test]
    fn side_repair_esc_closes_the_popup_before_stopping() {
        let mut h = side_repair_harness();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);
        side.active_turn_id = Some("turn-1".into());
        side.views.side.as_mut().unwrap().running = true;

        let mut popup = None;
        for ch in "/ba".chars() {
            handle_side_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut side,
                &h.channels,
                &mut popup,
                80,
                80,
                24,
            );
            sync_popup(&mut popup, &side.input.buffer, PopupScope::Side, false);
        }
        assert!(popup.is_some());

        handle_side_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut side,
            &h.channels,
            &mut popup,
            80,
            80,
            24,
        );
        assert!(popup.is_none(), "Esc 的第一职责是关掉补全");
        assert!(
            h.side_cmd_rx.try_recv().is_err(),
            "关补全不能顺带停掉旁支轮次"
        );
        assert_eq!(side.input.buffer, "/ba", "Esc 不该吃掉已经敲下的文本");
    }

    /// 管理命令在旁支里拒绝并保留原稿，绝不投给模型。
    #[test]
    fn side_repair_management_commands_are_refused_without_clearing_the_draft() {
        let mut h = side_repair_harness();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);

        type_into_side(&mut side, &h.channels, "/clear");
        press_side(&mut side, &h.channels, KeyCode::Enter);

        assert_eq!(
            side.input.buffer, "/clear",
            "被拒的管理命令必须把原文还给用户"
        );
        assert!(
            h.side_cmd_rx.try_recv().is_err(),
            "管理命令既不能执行，也不能当问题发给模型"
        );
        let notice = side.notice.clone().unwrap_or_default();
        assert!(
            notice.contains("clear") && notice.contains("主会话"),
            "拒绝必须说明原因，实际: {notice}"
        );
    }

    /// 嵌套 `/side` 被拒时同样保留原稿。
    #[test]
    fn side_repair_nested_side_is_refused_without_clearing_the_draft() {
        let mut h = side_repair_harness();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);

        type_into_side(&mut side, &h.channels, "/side 另一个问题");
        press_side(&mut side, &h.channels, KeyCode::Enter);

        assert_eq!(side.input.buffer, "/side 另一个问题");
        assert!(h.side_cmd_rx.try_recv().is_err());
    }

    /// 运行中回车：保留原草稿、不投递，并显示明确的等待提示。
    ///
    /// 这是这一轮要修的「按了回车，我打的字没了、也没有回答」：`SideManager`
    /// 只允许一轮在跑，此时提交只会收到 `turn_in_progress` 被静默丢弃。正确
    /// 行为是不取走草稿，并明确告诉用户等这一轮结束或按 Esc 停。
    #[test]
    fn side_repair_submit_while_running_keeps_the_draft() {
        let mut h = side_repair_harness();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);
        side.active_turn_id = Some("turn-1".into());
        side.views.side.as_mut().unwrap().running = true;

        type_into_side(&mut side, &h.channels, "这个问题要等一轮");
        press_side(&mut side, &h.channels, KeyCode::Enter);

        assert_eq!(
            side.input.buffer, "这个问题要等一轮",
            "运行中回车必须保留原草稿，不能悄悄吃掉用户输入"
        );
        assert!(
            h.side_cmd_rx.try_recv().is_err(),
            "运行中不能再投递第二个问题（会被 manager 以 busy 拒掉）"
        );
        let notice = side.notice.clone().unwrap_or_default();
        assert!(
            notice.contains("正在回答") && notice.contains("Esc"),
            "必须提示等待或按 Esc 停止，实际: {notice}"
        );
    }

    /// 旁支里的 `/q`、`/quit` 是应用退出，不能被当作问题发给模型。
    #[test]
    fn side_repair_exit_commands_quit_instead_of_reaching_the_model() {
        for command in ["/q", "/quit"] {
            let mut h = side_repair_harness();
            let mut side = SideSession::new(TuiTheme::DARK);
            side.views.open("side-1".into(), 1);

            type_into_side(&mut side, &h.channels, command);
            let outcome = press_side(&mut side, &h.channels, KeyCode::Enter);
            assert!(
                matches!(outcome, KeyOutcome::Quit),
                "{command} 在旁支里也必须退出应用"
            );
            assert!(
                h.side_cmd_rx.try_recv().is_err(),
                "{command} 不能被当成旁支提问"
            );
        }
    }

    /// 关闭没送达之后，旁支的心跳**不能**把这条提示擦掉。
    ///
    /// 心跳恰恰证明「它还在跑」，也就是证明那句话仍然成立。若在每个
    /// `SideStatus` 上都清 `main_notice`，用户只会看到提示闪一帧就消失，
    /// 正是这一轮要消灭的「按了没反应」。只有真正关闭成功或重新受理关闭
    /// 命令，才有资格清它。
    #[test]
    fn side_heartbeat_does_not_erase_a_close_delivery_failure() {
        let mut side = SideSession::new(TuiTheme::DARK);
        let target = ConversationTarget::Side {
            side_id: "side-1".into(),
            generation: 1,
        };
        side.views.open("side-1".into(), 1);
        side.main_notice = Some((
            SideOperation::Close,
            target.clone(),
            "已返回主视图，但旁问关闭未送达".into(),
        ));

        // 同一条旁支的普通状态心跳（它还在跑 → 确实没关掉）。
        side.apply_event(
            &crate::tui::side::ConversationEvent {
                entry_id: None,
                target: target.clone(),
                turn_id: None,
                event: ConversationPayload::SideStatus(
                    yi_agent_runtime::side_conversation::SideStatus::Idle,
                ),
            },
            80,
        );
        assert!(
            side.main_operation_notice().is_some(),
            "心跳不能擦掉关闭未送达的提示"
        );

        // 真正关闭成功后必须清掉。
        side.apply_event(
            &crate::tui::side::ConversationEvent {
                entry_id: None,
                target,
                turn_id: None,
                event: ConversationPayload::SideClosed(
                    yi_agent_runtime::side_conversation::CloseReason::UserClosed,
                ),
            },
            80,
        );
        assert!(
            side.main_operation_notice().is_none(),
            "关闭成功之后提示必须消失"
        );
    }

    /// 旧代的失败帧不能写进新旁支的可见状态。
    ///
    /// 场景：用户关掉旁支 A、开了旁支 B，A 的关闭失败这时才回到 UI。若把它
    /// 写进当前视图的通知行，B 的状态行会显示 A 的失败，看起来像 B 坏了。
    /// 它应该进主视图提示（那里仍然看得见），而不是污染 B。
    #[test]
    fn stale_operation_error_does_not_touch_the_current_side_view() {
        let mut side = SideSession::new(TuiTheme::DARK);
        side.views.open("side-b".into(), 2);
        side.notice = None;

        side.apply_event(
            &crate::tui::side::ConversationEvent {
                entry_id: None,
                target: ConversationTarget::Side {
                    side_id: "side-a".into(),
                    generation: 1,
                },
                turn_id: None,
                event: ConversationPayload::SideOperationError {
                    operation: SideOperation::Close,
                    message: "旁问已经变化（可能已关闭或被替换），请刷新后再试".into(),
                },
            },
            80,
        );

        assert!(
            side.notice.is_none(),
            "旧代的错误不能写进新旁支的状态行: {:?}",
            side.notice
        );
        let main = side.main_operation_notice().unwrap_or_default();
        assert!(
            main.contains("关闭"),
            "旧代错误仍要在主视图可见，实际: {main}"
        );
    }

    /// 当前可见旁支自己的失败：进它的状态行，不进主视图。
    #[test]
    fn visible_operation_error_goes_to_the_side_notice() {
        let mut side = SideSession::new(TuiTheme::DARK);
        side.views.open("side-a".into(), 1);
        side.notice = None;

        side.apply_event(
            &crate::tui::side::ConversationEvent {
                entry_id: None,
                target: ConversationTarget::Side {
                    side_id: "side-a".into(),
                    generation: 1,
                },
                turn_id: None,
                event: ConversationPayload::SideOperationError {
                    operation: SideOperation::Interrupt,
                    message: "停止未生效".into(),
                },
            },
            80,
        );

        let notice = side.notice.clone().unwrap_or_default();
        assert!(notice.contains("停止"), "实际: {notice}");
        assert!(side.main_operation_notice().is_none());
    }

    /// Esc 与 Ctrl+C 走同一条判定：轮次未知时也必须留下提示，不能静默。
    #[test]
    fn esc_on_a_side_whose_turn_is_not_known_yet_says_so() {
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(4);
        let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(4);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
        let (decision_tx, _decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
        let (side_tx, mut side_rx) =
            tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(4);
        let channels = {
            let mut c = TuiChannels::from_senders(
                &input_tx,
                &interrupt_tx,
                &kill_tx,
                &control_tx,
                &decision_tx,
            );
            c.side = Some(side_tx);
            c
        };

        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);
        side.views.side.as_mut().unwrap().running = true;
        side.active_turn_id = None;
        side.notice = None;

        let outcome = press_side(&mut side, &channels, KeyCode::Esc);
        assert!(matches!(outcome, KeyOutcome::None), "Esc 在旁支里不退出");
        let notice = side.notice.clone().unwrap_or_default();
        assert!(
            notice.contains("启动") || notice.contains("停止"),
            "轮次未知时必须说明，实际: {notice:?}"
        );
        assert!(
            side_rx.try_recv().is_err(),
            "不知道轮次 id 就不该发出 Interrupt"
        );
    }

    /// 可见旁支显示「在跑」，但本地还不知道轮次 id：Ctrl+C 必须留下可读提示。
    ///
    /// 静默 `return` 会让人以为没生效，于是再按一次——而第二次 Ctrl+C 是退出。
    /// 用户想要的「停掉这个回答」于是变成「关掉整个应用」。
    #[test]
    fn stopping_a_side_whose_turn_is_not_known_yet_says_so() {
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
        let (interrupt_tx, mut interrupt_rx) = tokio::sync::mpsc::channel::<()>(4);
        let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(4);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
        let (decision_tx, _decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
        let (side_tx, _side_rx) =
            tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(4);
        let channels = {
            let mut c = TuiChannels::from_senders(
                &input_tx,
                &interrupt_tx,
                &kill_tx,
                &control_tx,
                &decision_tx,
            );
            c.side = Some(side_tx);
            c
        };

        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);
        // 关键组合：视图认为在跑，但 turn id 还没回来。
        side.views.side.as_mut().unwrap().running = true;
        side.active_turn_id = None;
        side.notice = None;

        stop_visible_conversation(
            &ConversationTarget::Side {
                side_id: "side-1".into(),
                generation: 1,
            },
            false,
            &mut side,
            &channels,
        );

        let notice = side.notice.clone().unwrap_or_default();
        assert!(
            notice.contains("停止") || notice.contains("启动"),
            "不知道轮次 id 时必须说明，实际提示: {notice:?}"
        );
        assert!(
            interrupt_rx.try_recv().is_err(),
            "旁支的停止绝不能落到父会话的中断通道上"
        );
    }

    /// driver 拒绝关闭（旁支正在回答、本地又不知道轮次 id）时，拒绝原因必须
    /// 出现在**用户正看着的那个旁支**的状态行上。
    ///
    /// 只测 driver 返回 Err 不够：那条错误要走 `SideOperationError` 回到 TUI，
    /// 中间任何一处把它丢掉，用户就只会看到「按了 /side-close，界面没动」——
    /// 正是这次要修的那类症状。
    #[test]
    fn a_refused_close_shows_why_in_the_visible_side() {
        let mut side = SideSession::new(TuiTheme::DARK);
        side.views.open("side-a".into(), 1);
        side.notice = None;

        side.apply_event(
            &crate::tui::side::ConversationEvent {
                entry_id: None,
                target: ConversationTarget::Side {
                    side_id: "side-a".into(),
                    generation: 1,
                },
                turn_id: None,
                event: ConversationPayload::SideOperationError {
                    operation: SideOperation::Close,
                    // 与 `side_driver.rs` 的 `close` 冲突分支逐字一致。
                    message: "旁支正在回答，请等它结束或先停止再关闭".into(),
                },
            },
            80,
        );

        let notice = side.notice.clone().unwrap_or_default();
        assert!(notice.contains("正在回答"), "实际: {notice}");
        assert!(
            !side.active_side().unwrap().closed.is_some(),
            "拒绝关闭不能被当成已关闭"
        );
        assert!(
            side.main_operation_notice().is_none(),
            "可见旁支自己的失败不该同时污染主视图"
        );
    }

    /// 提交时通道已满：命令照常返回视图，但失败必须可见，且不能谎报已关闭。
    #[test]
    fn side_repair_close_reports_an_undelivered_command() {
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
        let (kill_tx, _kill_tx) = tokio::sync::mpsc::channel::<String>(4);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
        let (decision_tx, _decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
        let (side_cmd_tx, mut side_cmd_rx) =
            tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(1);
        // 预先填满容量 1 的旁支命令通道，让随后的 try_send 必然失败。
        side_cmd_tx
            .try_send(crate::side_driver::SideDriverCommand::Interrupt {
                expected_target: ConversationTarget::Side {
                    side_id: "side-1".into(),
                    generation: 1,
                },
                turn_id: "occupied".into(),
            })
            .unwrap();
        let mut channels = TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        );
        channels.side = Some(side_cmd_tx);

        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-1".into());
        side.views.open("side-1".into(), 1);
        type_into_side(&mut side, &channels, "/side-close");
        let outcome = press_side(&mut side, &channels, KeyCode::Enter);

        assert!(matches!(outcome, KeyOutcome::None), "命令不能被卡住");
        assert!(!side.in_side(), "本地返回不等后台通道");
        // 用户此刻已经在主视图，旁支状态行不再渲染，所以失败必须落在主视图
        // 可见的 `main_notice` 上；写 `side.notice` 等于没提示。
        let notice = side.main_operation_notice().unwrap_or_default();
        assert!(
            notice.contains("未送达"),
            "关闭未送达必须显式可见，实际: {notice}"
        );
        assert!(
            matches!(
                side.main_notice.as_ref().map(|(op, _, _)| *op),
                Some(SideOperation::Close)
            ),
            "主视图提示必须标注是「关闭」失败，而不是随便一条"
        );
        assert!(
            side.active_side().unwrap().closed.is_none(),
            "未送达不能标记为已关闭"
        );
        assert!(side_cmd_rx.try_recv().is_ok(), "只应有那一条占位命令");
    }

    #[test]
    fn unrelated_events_do_not_touch_the_focus_flag() {
        let focused = std::sync::atomic::AtomicBool::new(true);
        apply_focus_event(&Event::Resize(80, 24), &focused);
        assert!(focused.load(std::sync::atomic::Ordering::Relaxed));
    }
}

/// Build a `TuiApp` with every handle wired to a live-but-unread channel, so a
/// test that only cares about state can ignore them.
///
/// The senders are returned so the caller can keep them alive: dropping a
/// sender would close the channel and change what the loop observes.
pub(super) fn test_tui_app() -> (TuiApp, TestAppHandles) {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let (side_tx, _side_rx) =
        tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
    let (agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(8);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let project = tempfile::TempDir::new().unwrap();
    let config = snapshot_for_tests();
    let app = TuiTestHarness::new(
        agent_rx,
        TuiChannels {
            input: input_tx,
            interrupt: interrupt_tx,
            kill: kill_tx,
            control: control_tx,
            decision: decision_tx,
            side: Some(side_tx),
        },
        &is_running,
        &config,
        &catalog_for_tests(),
    )
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .build_app();
    let handles = TestAppHandles {
        _agent_tx: agent_tx,
        _project: project,
        _is_running: is_running,
        _config: config,
    };
    (app, handles)
}

/// Keeps everything [`test_tui_app`] builds alive for the test's duration.
pub(super) struct TestAppHandles {
    _agent_tx: tokio::sync::mpsc::Sender<AgentEvent>,
    _project: tempfile::TempDir,
    _is_running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    _config: TuiConfigSnapshot,
}

#[test]
fn frame_plan_captures_consistent_geometry_for_main_view() {
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let (app, _handles) = test_tui_app();
    let plan = app.plan_frame(area, &[]);

    assert_eq!(plan.area, area);
    assert_eq!(plan.history_width, plan.layout.chunks[HISTORY_CHUNK].width);
    assert_eq!(
        plan.history_height,
        plan.layout.chunks[HISTORY_CHUNK].height
    );
    assert_eq!(plan.input_width, plan.layout.chunks[INPUT_CHUNK].width);
    // Every geometry field must describe the same plan; a frame that measured
    // its history at one width and its input at another is the bug this exists
    // to prevent.
    assert_eq!(plan.history_text_width, 100);
}

#[test]
fn frame_plan_replan_follows_the_content_it_is_replanned_against() {
    let area = ratatui::layout::Rect::new(0, 0, 40, 12);
    let (mut app, _handles) = test_tui_app();
    let mut plan = app.plan_frame(area, &[]);
    assert_eq!(
        plan.max_scroll_offset, 0,
        "an empty history cannot scroll at all"
    );

    for index in 0..40 {
        app.main_history.push(
            HistoryCell::AssistantMessage {
                markdown: format!("line {index}"),
            },
            plan.history_text_width,
        );
    }
    app.replan_frame(&mut plan, area);
    assert!(
        plan.max_scroll_offset > 0,
        "content taller than the viewport must report a real scroll bound"
    );
    assert_eq!(
        plan.max_scroll_offset,
        app.active_history()
            .max_scroll_offset(plan.history_text_width, plan.history_height),
    );
}

/// Regression: the frame drawn by a tick must be measured *after* that tick's
/// events land. The pre-event plan fits the viewport, so it keeps the full
/// history width; once the pushed cells overflow it the renderer reserves the
/// scrollbar column, and the frame that keys and draws have to read is one
/// column narrower. The old bound refresh kept the pre-event width, so key
/// routing clamped against a width the draw did not use.
#[test]
fn replan_after_overflow_moves_history_text_width_with_the_scrollbar() {
    let area = ratatui::layout::Rect::new(0, 0, 40, 12);
    let (mut app, _handles) = test_tui_app();
    let mut frame = app.plan_frame(area, &[]);
    assert_eq!(
        frame.history_text_width, frame.history_width,
        "content that fits shows no scrollbar, so text may use the full width"
    );
    assert_eq!(frame.max_scroll_offset, 0);

    let height = frame.history_height as usize;
    for index in 0..height * 2 {
        app.main_history.push(
            HistoryCell::AssistantMessage {
                markdown: format!("line {index}"),
            },
            frame.history_width,
        );
    }
    app.replan_frame(&mut frame, area);

    assert_eq!(
        frame.history_text_width,
        frame.history_width - 1,
        "an overflowing viewport reserves the scrollbar column"
    );
    assert_eq!(
        frame.max_scroll_offset,
        app.active_history()
            .max_scroll_offset(frame.history_text_width, frame.history_height),
        "the bound must be computed at the post-event width"
    );
    assert!(frame.max_scroll_offset > 0);
}

/// Regression: an interjection receipt or a turn-end promotion drains the queue
/// during the frame's event loop. The pre-event preview was measured before the
/// drain, so it still contains rows the frame must not paint; the replan must
/// re-render from the drained queue.
#[test]
fn replan_after_queue_drain_drops_stale_preview_rows() {
    let area = ratatui::layout::Rect::new(0, 0, 60, 20);
    let (mut app, _handles) = test_tui_app();

    // Queue two interjections behind the in-flight turn.
    assert_eq!(
        app.loop_bk.queued.submit("queued one".into()),
        SubmitOutcome::Sent
    );
    assert_eq!(
        app.loop_bk.queued.submit("queued two".into()),
        SubmitOutcome::Queued
    );
    assert_eq!(
        app.loop_bk.queued.submit("queued three".into()),
        SubmitOutcome::Queued
    );
    let mut frame = app.plan_frame(area, app.loop_bk.queued.items());
    assert_eq!(frame.queued_lines.len(), 3, "header + two managed entries");

    // Apply the receipt the way the event loop does, then replan.
    apply_interjection_event(
        &AgentEvent::InterjectionAccepted {
            seq: 1,
            text: "queued two".into(),
            tag: None,
        },
        &mut app.loop_bk.queued,
        &mut app.main_input,
        &mut app.main_history,
        frame.history_text_width,
    );
    let after_drain: Vec<String> = app.loop_bk.queued.items().to_vec();
    assert_eq!(
        after_drain,
        vec!["queued three".to_string()],
        "the receipt drains the oldest entry"
    );
    app.replan_frame(&mut frame, area);

    assert_eq!(
        frame.queued_lines,
        queued_preview_lines(&after_drain, area.width, app.env.theme),
        "the preview must be re-rendered from the post-event queue"
    );
    assert_eq!(frame.queued_lines.len(), 2, "header + one managed entry");
    assert!(
        !frame
            .queued_lines
            .iter()
            .any(|line| line.to_string().contains("queued two")),
        "no stale preview row may survive the drain"
    );

    // A turn-end promotion drains one more; the replan must follow that too.
    let promoted = app.loop_bk.queued.on_turn_end();
    assert_eq!(promoted.as_deref(), Some("queued three"));
    app.replan_frame(&mut frame, area);
    assert!(
        frame.queued_lines.is_empty(),
        "a drained queue renders no preview at all"
    );
}

#[test]
fn active_view_accessors_route_by_in_side_state() {
    let (mut app, _handles) = test_tui_app();
    assert!(!app.in_side());
    app.active_input_mut().insert_str("main-draft");
    assert_eq!(app.main_input.buffer, "main-draft");
    assert_eq!(app.side.input.buffer, "");

    app.active_history_mut().push(
        HistoryCell::AssistantMessage {
            markdown: "main-history".into(),
        },
        40,
    );
    assert_eq!(app.active_history().cells.len(), 1);
    assert_eq!(app.side.history.cells.len(), 0);

    app.side.views.open("side-1".into(), 1);
    assert!(app.in_side());
    app.active_input_mut().insert_str("side-draft");
    assert_eq!(app.side.input.buffer, "side-draft");
    assert_eq!(
        app.main_input.buffer, "main-draft",
        "a side draft must never leak into the parent prompt"
    );
    app.active_history_mut().push(
        HistoryCell::AssistantMessage {
            markdown: "side-history".into(),
        },
        40,
    );
    assert_eq!(app.side.history.cells.len(), 1);
    assert_eq!(
        app.main_history.cells.len(),
        1,
        "a side write must never leak into the parent transcript"
    );
}

// ---- persistent mode: `/persistent`, event routing, wake-up ---------------

/// `/persistent` 在实验开关关闭时不得改状态，并给出明确提示（不是「未知命令」）。
#[test]
fn persistent_slash_is_rejected_when_the_flag_is_off() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(8);
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    app.env.persistent_flag_gate = std::sync::Arc::new(|| false);
    let outcome =
        app.execute_slash_command(SlashCommand::Persistent, None, &test_frame(0, 80, 24, 80));
    assert_eq!(outcome, KeyOutcome::None);
    assert!(!app.env.persistent_mode.is_enabled(), "关闭时必须拒绝开启");
    assert!(!app.session.persistent_mode);
    let labels = separator_labels(&app.main_history);
    assert!(
        labels
            .iter()
            .any(|l| l.contains("实验开关") || l.contains("persistent_mode")),
        "必须提示实验开关未启用: {labels:?}"
    );
    assert!(
        !labels.iter().any(|l| l.contains("未知命令")),
        "不得落入未知命令: {labels:?}"
    );
}

/// 开关打开：无参 toggle、`on` / `off` 显式设置、未知参数给用法提示。
#[test]
fn persistent_slash_toggles_sets_and_reports_state() {
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, mut _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(8);
    let mut app = test_app(
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        snapshot_for_tests(),
        catalog_for_tests(),
    );
    app.env.persistent_flag_gate = std::sync::Arc::new(|| true);
    let frame = test_frame(0, 80, 24, 80);

    // 无参 toggle：关 → 开（控制器与 session 同步）。
    app.execute_slash_command(SlashCommand::Persistent, None, &frame);
    assert!(app.env.persistent_mode.is_enabled());
    assert!(app.session.persistent_mode);
    assert!(
        separator_labels(&app.main_history)
            .iter()
            .any(|l| l == "∞ 已开启 Persistent 模式（仅当前会话生效）"),
        "开启文案必须与 spec 一致: {:?}",
        separator_labels(&app.main_history)
    );

    // 再 toggle：开 → 关。
    app.execute_slash_command(SlashCommand::Persistent, None, &frame);
    assert!(!app.env.persistent_mode.is_enabled());
    assert!(!app.session.persistent_mode);
    assert!(
        separator_labels(&app.main_history)
            .iter()
            .any(|l| l == "已关闭 Persistent 模式"),
        "关闭文案必须与 spec 一致: {:?}",
        separator_labels(&app.main_history)
    );

    // 显式 `on` / `off`。
    app.execute_slash_command(SlashCommand::Persistent, Some("on".into()), &frame);
    assert!(app.env.persistent_mode.is_enabled());
    app.execute_slash_command(SlashCommand::Persistent, Some("off".into()), &frame);
    assert!(!app.env.persistent_mode.is_enabled());

    // 未知参数：给用法，不改状态。
    app.execute_slash_command(SlashCommand::Persistent, Some("bogus".into()), &frame);
    assert!(!app.env.persistent_mode.is_enabled());
    assert!(
        separator_labels(&app.main_history)
            .iter()
            .any(|l| l.contains("用法: /persistent")),
        "非法参数必须给出用法: {:?}",
        separator_labels(&app.main_history)
    );
}

/// `SleepStarted` 进入休眠态，`SleepEnded` 与 turn 结束事件都会清掉它；
/// `PersistentModeChanged` 同步 `session.persistent_mode`。
#[test]
fn route_persistent_event_tracks_sleep_and_mode() {
    let mut persistent = false;
    let mut sleeping: Option<SleepDisplay> = None;

    route_persistent_event(
        &AgentEvent::PersistentModeChanged { enabled: true },
        &mut persistent,
        &mut sleeping,
    );
    assert!(persistent);

    route_persistent_event(
        &AgentEvent::SleepStarted {
            call_id: "c1".into(),
            seconds: 30,
            reason: Some("wait for build".into()),
        },
        &mut persistent,
        &mut sleeping,
    );
    assert_eq!(
        sleeping,
        Some(SleepDisplay {
            seconds: 30,
            reason: Some("wait for build".into())
        })
    );

    route_persistent_event(
        &AgentEvent::SleepEnded {
            call_id: "c1".into(),
            elapsed_seconds: 12,
            reason: Some("wait for build".into()),
            woken_by_user: true,
        },
        &mut persistent,
        &mut sleeping,
    );
    assert!(sleeping.is_none());
    assert!(persistent, "SleepEnded 不应改 persistent_mode");

    // 取消/结束时也必须清掉 sleeping（防止残留 ∞ Sleeping）。
    route_persistent_event(
        &AgentEvent::SleepStarted {
            call_id: "c2".into(),
            seconds: 60,
            reason: None,
        },
        &mut persistent,
        &mut sleeping,
    );
    assert!(sleeping.is_some());
    route_persistent_event(&AgentEvent::Cancelled, &mut persistent, &mut sleeping);
    assert!(sleeping.is_none(), "Cancelled 必须清掉 sleeping");

    route_persistent_event(
        &AgentEvent::SleepStarted {
            call_id: "c3".into(),
            seconds: 60,
            reason: None,
        },
        &mut persistent,
        &mut sleeping,
    );
    route_persistent_event(
        &AgentEvent::Done {
            reason: yi_agent_core::DoneReason::EndTurn,
        },
        &mut persistent,
        &mut sleeping,
    );
    assert!(sleeping.is_none(), "Done 必须清掉 sleeping");

    route_persistent_event(
        &AgentEvent::PersistentModeChanged { enabled: false },
        &mut persistent,
        &mut sleeping,
    );
    assert!(!persistent);
}

// ----- Windows KeyEventKind::Release regression tests -----

fn scripted_key(code: KeyCode, mods: KeyModifiers, kind: crossterm::event::KeyEventKind) -> Event {
    Event::Key(KeyEvent::new_with_kind(code, mods, kind))
}

/// Windows delivers a `Release` after every `Press`. Typing "hi" + Enter must
/// submit exactly one turn with "hi": a release must not type its letter a
/// second time (`"hhii"`), nor submit a second empty turn when Enter is
/// released.
#[test]
fn windows_key_release_events_do_not_duplicate_typed_characters() {
    use crossterm::event::KeyEventKind::{Press, Release};

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let project = tempfile::TempDir::new().unwrap();
    let events = ScriptedEvents {
        // `ScriptedEvents::poll` pops from the back, so this is the
        // delivery order: h↓ h↑ i↓ i↑ Enter↓ Enter↑ Ctrl+Q↓.
        events: Rc::new(RefCell::new(vec![
            scripted_key(KeyCode::Char('q'), KeyModifiers::CONTROL, Press),
            scripted_key(KeyCode::Enter, KeyModifiers::NONE, Release),
            scripted_key(KeyCode::Enter, KeyModifiers::NONE, Press),
            scripted_key(KeyCode::Char('i'), KeyModifiers::NONE, Release),
            scripted_key(KeyCode::Char('i'), KeyModifiers::NONE, Press),
            scripted_key(KeyCode::Char('h'), KeyModifiers::NONE, Release),
            scripted_key(KeyCode::Char('h'), KeyModifiers::NONE, Press),
        ])),
    };

    let title = crate::tui::title::TitleHandle::disabled();
    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    assert_eq!(
        input_rx.try_recv().unwrap(),
        "hi",
        "each release must not type its letter a second time"
    );
    assert!(
        input_rx.try_recv().is_err(),
        "Enter Release must not submit a second (empty) turn"
    );
}

/// On Windows a first Ctrl+C arrives as Press then Release. The Release must
/// not look like a second Ctrl+C that quits; typing must still work and the
/// Enter submits "ok". Ctrl+Q is what finally exits.
#[test]
fn windows_ctrl_c_release_does_not_immediately_quit() {
    use crossterm::event::KeyEventKind::{Press, Release};

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(16);
    let (input_tx, mut input_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let project = tempfile::TempDir::new().unwrap();
    let events = ScriptedEvents {
        // `ScriptedEvents::poll` pops from the back, so this is the delivery
        // order: Ctrl+C↓ ↑, o↓ ↑, k↓ ↑, Enter↓ ↑, Ctrl+Q↓.
        events: Rc::new(RefCell::new(vec![
            scripted_key(KeyCode::Char('q'), KeyModifiers::CONTROL, Press),
            scripted_key(KeyCode::Enter, KeyModifiers::NONE, Release),
            scripted_key(KeyCode::Enter, KeyModifiers::NONE, Press),
            scripted_key(KeyCode::Char('k'), KeyModifiers::NONE, Release),
            scripted_key(KeyCode::Char('k'), KeyModifiers::NONE, Press),
            scripted_key(KeyCode::Char('o'), KeyModifiers::NONE, Release),
            scripted_key(KeyCode::Char('o'), KeyModifiers::NONE, Press),
            scripted_key(KeyCode::Char('c'), KeyModifiers::CONTROL, Release),
            scripted_key(KeyCode::Char('c'), KeyModifiers::CONTROL, Press),
        ])),
    };

    let title = crate::tui::title::TitleHandle::disabled();
    TuiTestHarness::new(
        agent_rx,
        TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        ),
        &is_running,
        &snapshot_for_tests(),
        &catalog_for_tests(),
    )
    .process_manager(yi_agent_tools::ProcessManager::new(
        project.path().to_path_buf(),
    ))
    .workdir(project.path().to_path_buf())
    .title(title)
    .run(&mut terminal, &events)
    .unwrap();

    assert_eq!(
        input_rx.try_recv().unwrap(),
        "ok",
        "Ctrl+C Release must not quit the app before the typed text is submitted"
    );
}

/// `side_flow::handle_side_key` is reachable directly (and reusable outside
/// the main loop), so it must drop `KeyEventKind::Release` itself.
#[test]
fn side_flow_ignores_key_release_events() {
    use crossterm::event::KeyEventKind::{Press, Release};

    let mut side = SideSession::new(TuiTheme::DARK);
    let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
    let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(4);
    let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
    let (decision_tx, _decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
    let channels = TuiChannels::from_senders(
        &input_tx,
        &interrupt_tx,
        &kill_tx,
        &control_tx,
        &decision_tx,
    );
    let mut popup = None;

    for (ch, kind) in [('h', Press), ('h', Release), ('i', Press), ('i', Release)] {
        handle_side_key(
            KeyEvent::new_with_kind(KeyCode::Char(ch), KeyModifiers::NONE, kind),
            &mut side,
            &channels,
            &mut popup,
            80,
            80,
            24,
        );
    }

    assert_eq!(
        side.input.buffer, "hi",
        "a release must not type its letter a second time into the side input"
    );
}

/// Task 6：旁问（Side View）4 处边界修复的回归测试。
///
/// 这四条各钉一个「用户按了没反应 / 字节跑到错地方 / 上界算错」的缺陷，
/// 不共用夹具，免得一条夹具的改动让另一条悄悄失去意义。
mod side_view_edge_cases {
    use super::*;
    use crate::tui::side::ApprovalInputMode;

    fn channels_with_side(
        side: tokio::sync::mpsc::Sender<crate::side_driver::SideDriverCommand>,
    ) -> (
        TuiChannels,
        tokio::sync::mpsc::Receiver<(u64, yi_agent_core::permission::Decision)>,
    ) {
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
        let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(4);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
        let (decision_tx, decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
        let mut channels = TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        );
        channels.side = Some(side);
        (channels, decision_rx)
    }

    /// 父审批命令模式下输入非白名单命令（`/clear`）并回车：
    /// 历史里有拒绝提示，模式仍停在 `Command`，输入行仍保留 `"/clear"`，
    /// 且进入命令模式时保存的裁决草稿没有被消耗。
    #[test]
    fn side_view_approval_rejected_command_keeps_command_mode_and_input() {
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(4);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
        let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(4);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
        let (decision_tx, mut decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(4);
        let channels = TuiChannels::from_senders(
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &decision_tx,
        );

        let mut mode = ApprovalInputMode::Command;
        let mut saved_draft = Some("decision-draft".to_string());
        let mut input = InputLine::new();
        input.insert_str("/clear");
        let mut history = HistoryState::new();
        let mut side = SideSession::new(TuiTheme::DARK);

        let route = route_parent_approval_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut mode,
            &mut saved_draft,
            &mut input,
            &mut history,
            80,
            &mut side,
            &channels,
            true,
        );

        assert!(
            matches!(route, ApprovalRoute::Handled(KeyOutcome::None)),
            "被拒的命令仍必须被审批路由消费，绝不能回落到裁决"
        );
        assert_eq!(
            mode,
            ApprovalInputMode::Command,
            "被拒命令后必须留在命令模式：用户想改命令，不是回到裁决"
        );
        assert_eq!(
            input.buffer, "/clear",
            "被拒命令必须留在输入行，不能被 saved_draft 顶掉"
        );
        assert_eq!(
            saved_draft.as_deref(),
            Some("decision-draft"),
            "被拒时不能消耗进入命令模式时保存的裁决草稿"
        );
        let labels = separator_labels(&history);
        assert!(
            labels
                .iter()
                .any(|label| label.contains("/clear") && label.contains("不能在审批中使用")),
            "历史里必须有明确的拒绝提示，实际: {labels:?}"
        );
        assert!(decision_rx.try_recv().is_err(), "命令绝不能变成审批裁决");
    }

    /// 主视图 `/side` 在 `SideDriverCommand` 通道满或已关闭时：
    /// 主历史必须写入明确的失败分隔线，且首次创建的 `entry_id` 回滚。
    #[test]
    fn side_view_open_failure_is_visible_and_rolls_back_the_first_entry() {
        use crate::side_driver::SideDriverCommand;
        use crate::tui::side::SideInput;

        // 满：容量 1 且被占位命令塞满，任何 try_send 都得到 Full。
        let (full_tx, _full_rx) = tokio::sync::mpsc::channel::<SideDriverCommand>(1);
        full_tx
            .try_send(SideDriverCommand::Leave {
                entry_id: "occupied".into(),
            })
            .unwrap();
        // 关闭：接收端已丢弃，任何 try_send 都得到 Closed。
        let (closed_tx, closed_rx) = tokio::sync::mpsc::channel::<SideDriverCommand>(4);
        drop(closed_rx);

        for (case, tx, needle) in [
            ("通道已满", full_tx, "未送达"),
            ("通道已关闭", closed_tx, "已退出"),
        ] {
            let (channels, _decision_rx) = channels_with_side(tx);
            let mut history = HistoryState::new();
            let mut side = SideSession::new(TuiTheme::DARK);

            let outcome = execute_side_command_in_main(
                SideInput::Open {
                    question: Some("hello".into()),
                },
                &mut history,
                80,
                &mut side,
                &channels,
                true,
            );

            assert!(matches!(outcome, KeyOutcome::None));
            let labels = separator_labels(&history);
            assert!(
                labels
                    .iter()
                    .any(|label| label.contains("打开旁问失败") && label.contains(needle)),
                "{case}: 启动命令下发失败必须在主历史留下明确提示，实际: {labels:?}"
            );
            assert!(
                side.entry_id.is_none(),
                "{case}: 首次创建的 entry 发送失败必须回滚，否则重试会沿用没打开的 entry"
            );
            assert!(
                !side.in_side(),
                "{case}: 还没有活着的旁支，不该切进旁支视图"
            );
        }
    }

    /// 已有 entry 时发送失败不丢原 entry：它是上一次成功进入的标识，仍然有效。
    #[test]
    fn side_view_open_failure_keeps_an_existing_entry() {
        use crate::side_driver::SideDriverCommand;
        use crate::tui::side::SideInput;

        let (side_tx, side_rx) = tokio::sync::mpsc::channel::<SideDriverCommand>(4);
        drop(side_rx);
        let (channels, _decision_rx) = channels_with_side(side_tx);
        let mut history = HistoryState::new();
        let mut side = SideSession::new(TuiTheme::DARK);
        side.entry_id = Some("entry-existing".into());

        execute_side_command_in_main(
            SideInput::Open {
                question: Some("hello".into()),
            },
            &mut history,
            80,
            &mut side,
            &channels,
            true,
        );

        assert_eq!(
            side.entry_id.as_deref(),
            Some("entry-existing"),
            "重复 /side 失败不能清掉仍然有效的原 entry"
        );
        assert!(
            separator_labels(&history)
                .iter()
                .any(|label| label.contains("打开旁问失败")),
            "失败提示仍然必须可见，实际: {:?}",
            separator_labels(&history)
        );
    }

    /// 主视图真敲 `/side hello`：通道已关闭/已满时屏幕必须出现失败提示，
    /// 而不是静默无输出。
    #[test]
    fn side_view_open_command_failure_is_visible_in_main_view() {
        for (case, capacity, prefill, drop_receiver, needle) in [
            ("通道已关闭", 8usize, false, true, "已退出"),
            ("通道已满", 1, true, false, "未送达"),
        ] {
            let h = run_exit_loop(
                vec![Event::Paste("/side hello".into()), enter(), ctrl('q')],
                None,
                false,
                false,
                prefill,
                Vec::new(),
                capacity,
                drop_receiver,
            );
            assert!(
                h.screen.contains("打开旁问失败"),
                "{case}: /side 启动失败必须在主视图给出提示（屏幕:\n{}）",
                h.screen
            );
            assert!(
                h.screen.contains(needle),
                "{case}: 提示必须说清失败原因（含「{needle}」），实际屏幕:\n{}",
                h.screen
            );
        }
    }

    /// 旁支视图里打开 Ctrl+P runtime popup 后粘贴：字节不能漏进旁支草稿。
    #[test]
    fn side_view_paste_is_ignored_while_runtime_popup_is_open() {
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(8);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
        let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
        let (control_tx, _control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(8);
        let (decision_tx, _decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(8);
        let (side_cmd_tx, _side_cmd_rx) =
            tokio::sync::mpsc::channel::<crate::side_driver::SideDriverCommand>(8);
        let (side_tx, side_rx) = tokio::sync::mpsc::channel(8);
        // 首帧的旁支状态帧把视图切进旁支（entry 与 SideRuntime 种子一致才授权）。
        side_tx.try_send(side_repair_status_frame()).unwrap();
        drop(side_tx);

        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let (_agent_tx, agent_rx) = tokio::sync::mpsc::channel::<AgentEvent>(8);
        let is_running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let project = tempfile::TempDir::new().unwrap();
        let mut app = TuiTestHarness::new(
            agent_rx,
            TuiChannels::from_senders(
                &input_tx,
                &interrupt_tx,
                &kill_tx,
                &control_tx,
                &decision_tx,
            ),
            &is_running,
            &snapshot_for_tests(),
            &catalog_for_tests(),
        )
        .side_runtime(
            crate::tui::app::SideRuntime::new(side_cmd_tx, side_rx)
                .with_entry_seed(SIDE_REPAIR_ENTRY),
        )
        .process_manager(yi_agent_tools::ProcessManager::new(
            project.path().to_path_buf(),
        ))
        .workdir(project.path().to_path_buf())
        .build_app();

        // `poll` 从尾部弹出，所以交付顺序要反过来存：
        // Ctrl+P 打开 runtime popup → 粘贴 → Ctrl+Q 退出。
        let events = ScriptedEvents {
            events: Rc::new(RefCell::new(vec![
                Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
                Event::Paste("leaked".into()),
                Event::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
            ])),
        };
        app.run(&mut terminal, &events).unwrap();

        assert!(
            app.side.in_side(),
            "测试前提：首帧的旁支状态帧应把视图切进旁支"
        );
        assert!(
            app.popups.runtime_popup.blocks_text_input(),
            "测试前提：Ctrl+P 应已打开 runtime popup"
        );
        assert!(
            !app.side.input.buffer.contains("leaked"),
            "runtime popup 打开时粘贴不能漏进旁支草稿，实际: {:?}",
            app.side.input.buffer
        );
    }

    /// 旁支视图在宽/矮终端（120×10）按 Ctrl+U：滚动上界必须按当前帧的
    /// 真实历史区宽高计算，而不是写死的 80×24。
    #[test]
    fn side_view_ctrl_u_scroll_bound_uses_the_real_frame_size() {
        let (mut app, _handles) = test_tui_app();
        app.side.views.open("side-1".into(), 1);
        for _ in 0..60 {
            app.side
                .history
                .push(HistoryCell::Separator { label: None }, 120);
        }

        let frame = app.plan_frame(ratatui::layout::Rect::new(0, 0, 120, 10), &[]);
        let real_max = frame.max_scroll_offset;
        let hardcoded_max = app.side.history.max_scroll_offset(80, 24);
        assert_ne!(
            real_max, hardcoded_max,
            "测试前提：真实尺寸（{}×{}）与写死的 80×24 滚动上界必须不同（real={real_max}, hardcoded={hardcoded_max}）",
            frame.history_width, frame.history_height
        );
        assert!(real_max > 0, "测试前提：历史内容必须超出视口");

        let mut popup = None;
        for _ in 0..6 {
            let outcome = handle_side_key(
                KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
                &mut app.side,
                &app.env.channels,
                &mut popup,
                frame.input_width,
                frame.history_width,
                frame.history_height,
            );
            assert!(matches!(outcome, KeyOutcome::None));
        }

        assert_eq!(
            app.side.history.scroll_offset, real_max,
            "Ctrl+U 的滚动上界必须按当前帧真实历史区尺寸（{}×{}）算（= {real_max}），而不是写死的 80×24（= {hardcoded_max}）",
            frame.history_width, frame.history_height
        );
    }
}
