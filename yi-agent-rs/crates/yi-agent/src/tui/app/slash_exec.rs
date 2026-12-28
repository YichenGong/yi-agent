//! Slash-command execution.
//!
//! [`TuiApp::execute_slash_command`] is the single entry point. It dispatches by
//! domain into three small helpers so no branch has to carry the whole session
//! environment: local UI commands, model/effort selection, and daemon calls.

use super::*;

impl TuiApp {
    /// Execute a slash command locally (does not send to agent).
    ///
    /// Replaces the old 22-parameter free function: history, channels, workdir
    /// and the model/effort state all live on `self`, and the frame carries the
    /// one piece of geometry this needs (the history text width). The former
    /// `_input_tx` / `_interrupt_tx` / `_kill_tx` parameters were never read.
    pub(super) fn execute_slash_command(
        &mut self,
        cmd: SlashCommand,
        args: Option<String>,
        frame: &FramePlan,
    ) -> KeyOutcome {
        let width = frame.history_text_width;
        match cmd {
            // Answered from TUI state alone.
            SlashCommand::Quit
            | SlashCommand::Clear
            | SlashCommand::Help
            | SlashCommand::Cost
            | SlashCommand::Config
            | SlashCommand::Context
            | SlashCommand::Compact
            | SlashCommand::Agent
            | SlashCommand::Approve
            | SlashCommand::Deny
            | SlashCommand::Budget
            | SlashCommand::Priority
            | SlashCommand::Mcp
            | SlashCommand::Kanban
            | SlashCommand::Persistent => self.exec_local_slash(cmd, args, width),
            // Selections that are validated against the live catalog.
            SlashCommand::Model | SlashCommand::Effort => {
                self.exec_model_or_effort_slash(cmd, args, width)
            }
            // Everything left is a daemon runtime call.
            SlashCommand::Daemon
            | SlashCommand::Agents
            | SlashCommand::Review
            | SlashCommand::Events
            | SlashCommand::Diff
            | SlashCommand::Mailbox
            | SlashCommand::Pause
            | SlashCommand::Resume
            | SlashCommand::Cancel
            | SlashCommand::Retry
            | SlashCommand::Message => self.exec_daemon_slash(cmd, args, width),
        }
    }

    /// Commands answered entirely from TUI state: transcript output, the
    /// control channel, MCP toggles, and the kanban board file.
    fn exec_local_slash(
        &mut self,
        cmd: SlashCommand,
        args: Option<String>,
        width: u16,
    ) -> KeyOutcome {
        let persistent_enabled = self.persistent_enabled();
        let history = &mut self.main_history;
        let control_tx = &self.env.channels.control;
        let queued = &mut self.loop_bk.queued;
        let mcp = &self.env.mcp;
        let config = &self.env.config;
        let cost = &self.session.cost_tracker;
        let current_model = &self.session.current_model;
        let context_inspector = self.env.context_inspector.as_ref();
        let workdir = self.env.workdir.as_path();
        // `TuiLiveControls` is Copy and `effective_backend` is `&'static str`, so
        // taking them by value here keeps `config`/`mcp`/`history` borrows simple.
        let live_controls = self.controls;
        let effective_backend = self.loop_bk.notifier.effective_backend();
        match cmd {
            SlashCommand::Quit => KeyOutcome::Quit,
            SlashCommand::Persistent => {
                // 实验开关：先看进程级实时值（启动后改 flag 也立即生效），
                // 关闭时明确提示而不是把命令当成未知命令。
                if !persistent_enabled {
                    history.push(
                        HistoryCell::Separator {
                            label: Some(
                                "persistent_mode 实验开关未启用（dev 构建下可用 yi-agent flags set persistent_mode on）"
                                    .to_string(),
                            ),
                        },
                        width,
                    );
                    return KeyOutcome::None;
                }
                match crate::tui::slash::parse_persistent_args(args.as_deref()) {
                    Ok(desired) => {
                        let target = desired.unwrap_or(!self.env.persistent_mode.is_enabled());
                        self.env.persistent_mode.set_enabled(target);
                        self.session.persistent_mode = target;
                        let label = if target {
                            "∞ 已开启 Persistent 模式（仅当前会话生效）"
                        } else {
                            "已关闭 Persistent 模式"
                        };
                        history.push(
                            HistoryCell::Separator {
                                label: Some(label.to_string()),
                            },
                            width,
                        );
                        KeyOutcome::None
                    }
                    Err(usage) => {
                        history.push(HistoryCell::Separator { label: Some(usage) }, width);
                        KeyOutcome::None
                    }
                }
            }
            SlashCommand::Clear => {
                // 本地清空 history 显示,TUI 不等 driver 确认。
                // 通过 control channel 通知 driver 重建 agent(空 session)。
                let dropped = queued.clear();
                history.clear();
                history.push(
                    HistoryCell::Separator {
                        label: Some("对话已清空".to_string()),
                    },
                    width,
                );
                if dropped > 0 {
                    // 清空必须可见:否则用户以为排队消息还在。
                    history.push(
                        HistoryCell::Separator {
                            label: Some(format!("已丢弃 {dropped} 条排队消息")),
                        },
                        width,
                    );
                }
                let _ = control_tx.blocking_send(crate::DriverControl::Clear);
                KeyOutcome::None
            }
            SlashCommand::Help => {
                history.push(
                    HistoryCell::UserMessage {
                        text: help_text_with_flag(args.as_deref(), persistent_enabled),
                    },
                    width,
                );
                KeyOutcome::None
            }
            SlashCommand::Cost => {
                let text = cost.render();
                history.push(HistoryCell::Markdown { text }, width);
                KeyOutcome::None
            }
            SlashCommand::Config => {
                if args.is_some() {
                    history.push(
                        HistoryCell::Separator {
                            label: Some("用法: /config".to_string()),
                        },
                        width,
                    );
                } else {
                    let mut text = config.render_with_live(
                        current_model,
                        mcp.master(),
                        &live_controls,
                        effective_backend,
                    );
                    if config.focus_degraded
                        && live_controls.notification_condition
                            == crate::tui::notify::Condition::Unfocused
                    {
                        text.push_str(
                            "\n  注意: 本终端不支持焦点事件，notify condition 已从 unfocused 退化为 always",
                        );
                    }
                    history.push(HistoryCell::Markdown { text }, width);
                }
                KeyOutcome::None
            }
            SlashCommand::Context => {
                // 纯只读：不经过 `SessionCommand`/控制队列，所以 turn 运行中也立即出结果。
                if args.is_some() {
                    history.push(
                        HistoryCell::Separator {
                            label: Some("用法: /context".to_string()),
                        },
                        width,
                    );
                } else if let Some(inspector) = context_inspector {
                    // 只有热更新比例可用时才刷新阈值；比例取不到就保持装配时的值，
                    // 绝不把 `None` 当成「已关闭」写回去。
                    if let Some(live) = &config.live
                        && let Some(ratio) = live.compact_ratio()
                    {
                        inspector.update_metadata(|m| {
                            let threshold = (u64::from(m.context_window) * u64::from(ratio) / 100)
                                .min(u64::from(u32::MAX))
                                as u32;
                            m.compact_ratio = Some(ratio);
                            m.compact_threshold = (ratio > 0 && threshold > 0).then_some(threshold);
                        });
                    }
                    // 已知偏差（spec §4.2）：这里不刷新 `system_prompt_tokens`。
                    // 取最新 prompt 要重建 skills catalog，会阻塞 TUI 线程；与本仓
                    // app-server 的决定一致，装配时的估算值保持不变。
                    let status = inspector.snapshot();
                    let text = crate::tui::context::render_context_status(&status);
                    history.push(HistoryCell::Markdown { text }, width);
                } else {
                    history.push(
                        HistoryCell::Separator {
                            label: Some("当前会话暂无法读取上下文状态".to_string()),
                        },
                        width,
                    );
                }
                KeyOutcome::None
            }
            SlashCommand::Compact => {
                // 本地 push "正在压缩..." 提示,通过 control channel
                // 通知 driver 调用 compact_session 并重建 agent。
                history.push(
                    HistoryCell::Separator {
                        label: Some("正在压缩对话...".to_string()),
                    },
                    width,
                );
                let _ = control_tx.blocking_send(crate::DriverControl::Compact);
                KeyOutcome::None
            }
            SlashCommand::Agent => {
                // `/agent <id>` opens the same read-only detail as drilling in from
                // the subagent tab, so the two entry points cannot diverge. Without
                // an id there is nothing to open, and the usage line is the answer.
                match args.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
                    Some(task_id) => KeyOutcome::OpenAgentDetail(task_id.to_string()),
                    None => {
                        history.push(
                            HistoryCell::Separator {
                                label: Some("用法: /agent <task-id>".to_string()),
                            },
                            width,
                        );
                        KeyOutcome::None
                    }
                }
            }
            SlashCommand::Approve
            | SlashCommand::Deny
            | SlashCommand::Budget
            | SlashCommand::Priority => {
                let reason = cmd.unavailable_reason().unwrap_or("暂不支持");
                history.push(
                    HistoryCell::Separator {
                        label: Some(format!("/{} 暂不支持：{}", cmd.name(), reason)),
                    },
                    width,
                );
                KeyOutcome::None
            }
            SlashCommand::Mcp => {
                match parse_mcp_args(args.as_deref().unwrap_or("")) {
                    Ok(McpAction::Status) => {
                        let text = render_mcp_status(mcp.master(), &mcp.status());
                        history.push(HistoryCell::Markdown { text }, width);
                    }
                    Ok(McpAction::Reload) => {
                        // 真正的重读 + 探测由 driver 侧完成(那里才有 ToolRegistry
                        // 与 tokio runtime);这里只发出请求并给一句即时反馈。
                        let _ = control_tx.blocking_send(crate::DriverControl::McpReload);
                        history.push(
                            HistoryCell::Separator {
                                label: Some("正在重新读取 MCP 配置…".into()),
                            },
                            width,
                        );
                    }
                    Ok(McpAction::Master(on)) => {
                        mcp.set_master(on);
                        let _ = control_tx.blocking_send(crate::DriverControl::McpRefresh);
                        history.push(
                            HistoryCell::Separator {
                                label: Some(format!(
                                    "MCP master 已{}",
                                    if on { "开启" } else { "关闭" }
                                )),
                            },
                            width,
                        );
                    }
                    Ok(McpAction::Server { name, on }) => match mcp.set_server(&name, on) {
                        Ok(()) => {
                            let _ = control_tx.blocking_send(crate::DriverControl::McpRefresh);
                            history.push(
                                HistoryCell::Separator {
                                    label: Some(format!(
                                        "MCP server '{name}' 已{}",
                                        if on { "开启" } else { "关闭" }
                                    )),
                                },
                                width,
                            );
                        }
                        Err(err) => history.push(
                            HistoryCell::Separator {
                                label: Some(err.to_string()),
                            },
                            width,
                        ),
                    },
                    Err(msg) => history.push(HistoryCell::Separator { label: Some(msg) }, width),
                }
                KeyOutcome::None
            }
            SlashCommand::Kanban => {
                // `/kanban` 的每个子命令都落在这里。`list` 与 `on/off` 是同步 I/O：
                // 斜杠命令本就走阻塞路径（同 `/daemon`），同步执行换来确定性的
                // 历史输出，测试可以直接断言。弹窗里的定时刷新与写操作则另行异步。
                use crate::tui::slash::{KanbanSlashAction, parse_kanban_args};
                match parse_kanban_args(args.as_deref().unwrap_or("")) {
                    // 打开弹窗这件事由调用方完成：`execute_slash_command` 只返回意图，
                    // 不持有 `RuntimePopup`。
                    Ok(KanbanSlashAction::OpenPopup) => KeyOutcome::OpenKanban,
                    Ok(KanbanSlashAction::List { show_all }) => {
                        let snapshot = crate::tui::kanban_client::fetch_board(workdir);
                        let text =
                            crate::tui::slash::render_kanban_list_summary(&snapshot, show_all);
                        history.push(HistoryCell::Markdown { text }, width);
                        KeyOutcome::None
                    }
                    Ok(KanbanSlashAction::Switch(enabled)) => {
                        let label =
                            match crate::tui::kanban_client::set_project_switch(workdir, enabled) {
                                Ok(message) => message,
                                Err(error) => error,
                            };
                        history.push(HistoryCell::Separator { label: Some(label) }, width);
                        KeyOutcome::None
                    }
                    // 生命周期是慢操作（`start` 最多等 10 秒看板就绪）。丢到
                    // 独立线程，先给一条即时提示，结果由帧循环写回历史，主循环
                    // 一秒都不阻塞。
                    Ok(KanbanSlashAction::StartProject) => {
                        spawn_kanban_lifecycle(
                            self.loop_bk.kanban_slash_tx.clone(),
                            workdir.to_path_buf(),
                            true,
                        );
                        history.push(
                            HistoryCell::Separator {
                                label: Some("正在启动当前项目看板...".to_string()),
                            },
                            width,
                        );
                        KeyOutcome::None
                    }
                    Ok(KanbanSlashAction::StopProject) => {
                        spawn_kanban_lifecycle(
                            self.loop_bk.kanban_slash_tx.clone(),
                            workdir.to_path_buf(),
                            false,
                        );
                        history.push(
                            HistoryCell::Separator {
                                label: Some("正在停止当前项目看板...".to_string()),
                            },
                            width,
                        );
                        KeyOutcome::None
                    }
                    Ok(KanbanSlashAction::MergeRequest { card_id }) => {
                        let label =
                            match crate::tui::kanban_client::request_merge(workdir, &card_id) {
                                Ok(message) => message,
                                Err(error) => error,
                            };
                        history.push(HistoryCell::Separator { label: Some(label) }, width);
                        KeyOutcome::None
                    }
                    Ok(KanbanSlashAction::MergeCancel { card_id }) => {
                        let label = match crate::tui::kanban_client::cancel_merge(workdir, &card_id)
                        {
                            Ok(message) => message,
                            Err(error) => error,
                        };
                        history.push(HistoryCell::Separator { label: Some(label) }, width);
                        KeyOutcome::None
                    }
                    Ok(KanbanSlashAction::MergeRecover {
                        card_id,
                        action_id,
                        target_state,
                    }) => {
                        let label = match crate::tui::kanban_client::recover_merge(
                            workdir,
                            &card_id,
                            &action_id,
                            target_state.as_deref(),
                        ) {
                            Ok(message) => message,
                            Err(error) => error,
                        };
                        history.push(HistoryCell::Separator { label: Some(label) }, width);
                        KeyOutcome::None
                    }
                    Err(usage) => {
                        history.push(HistoryCell::Separator { label: Some(usage) }, width);
                        KeyOutcome::None
                    }
                }
            }
            _ => unreachable!("exec_local_slash: dispatched to another domain"),
        }
    }

    /// `/model` and `/effort`: both resolve against the live catalog and only
    /// report a selection once the driver actually accepted the command.
    fn exec_model_or_effort_slash(
        &mut self,
        cmd: SlashCommand,
        args: Option<String>,
        width: u16,
    ) -> KeyOutcome {
        // The catalog is cloned so the mutable borrow of `main_history` below
        // does not overlap the immutable borrow of `models`.
        let catalog = self.models.catalog().clone();
        let catalog = &catalog;
        let (current_effort, effort_source) = resolve_effort_state(
            self.session.effort_override.as_deref(),
            catalog,
            self.session.current_model_ref.as_deref(),
            self.env.config.model_injected,
        );
        let current_effort = current_effort.as_deref();
        let history = &mut self.main_history;
        let control_tx = &self.env.channels.control;
        let config = &self.env.config;
        let current_model_ref = self.session.current_model_ref.clone();
        let current_model_ref = current_model_ref.as_deref();
        match cmd {
            SlashCommand::Model => {
                // 清单是机器级全局文件（`~/.yi-agent/models.json`）；与 app-server 同口径，
                // 只在命令这一刻读。带参切换收在 `handle_model_command`，清单经参数注入，
                // 测试不碰进程级 HOME。
                // 子命令与裸命令都要开模态，而模态活在 `PopupStack` 里（本函数看不
                // 到），所以只回意图信号，由主循环打开。
                //
                // 裸 `/model`（无参数或全空白）打开 `Session` 统一面板：手输模型名在
                // 名字较长时既难写又易错，方向键选择才是主入口。`filter(|a| !a.is_empty())`
                // 让 `/model ` 与 `/model   ` 落到同一个 `None` 分支，否则它们会被当成
                // 一个空模型名去查清单、报「未知模型名」。
                let name = match args.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
                    None => return KeyOutcome::OpenModelPicker(ModelPickerKind::Session),
                    Some("add") => return KeyOutcome::OpenModelWizard,
                    Some("set-default") => {
                        return KeyOutcome::OpenModelPicker(ModelPickerKind::Default);
                    }
                    Some("set-subagent") => {
                        return KeyOutcome::OpenModelPicker(ModelPickerKind::Subagent);
                    }
                    // 走到这里名字一定非空且不是保留子命令：只有 `<name>` / `default`
                    // / 未知名字三种可能，全部交给 `handle_model_command`。
                    Some(name) => name,
                };
                if let Some(command) = handle_model_command(name, catalog, history, width) {
                    let selection = match &command {
                        crate::DriverControl::SetModel(selection) => selection.clone(),
                        _ => None,
                    };
                    // 确认行由 `ModelChanged` 事件驱动；这里不预写成功行，避免与
                    // driver 真实结果冲突。只有命令真的进了 channel 才回报选中名，
                    // 免得 channel 关闭时标记谎报一个 driver 从未收到的切换。
                    if control_tx.blocking_send(command).is_ok() {
                        return KeyOutcome::ModelSelected(selection);
                    }
                }
                KeyOutcome::None
            }
            SlashCommand::Effort => {
                // 当前档位与来源由本函数开头的 `resolve_effort_state` 解析
                // （会话覆盖 > 注入 > 清单默认），这里只负责校验 + 下发 + 打印状态。
                // 能力未知（`None`）时 `handle_effort_command` 沿用七档白名单。
                let supported = yi_agent_runtime::models::effective_entry_with_injection(
                    catalog,
                    current_model_ref,
                    config.model_injected,
                )
                .and_then(yi_agent_runtime::models::supported_efforts);
                if let Some(command) = handle_effort_command(
                    args.as_deref(),
                    current_effort,
                    effort_source,
                    supported.as_deref(),
                    history,
                    width,
                ) {
                    // 回报**本次要写入的档位**（`None` = 清覆盖），供主循环维护
                    // 本地覆盖。与 `/model` 一样，只有命令真的进了 channel 才回报。
                    let requested = match &command {
                        crate::DriverControl::SetReasoningEffort(effort) => effort.clone(),
                        _ => None,
                    };
                    // 确认行由 driver 的 `Notice` 事件驱动（与 `/model` 不预写成功行
                    // 同理）。
                    if control_tx.blocking_send(command).is_ok() {
                        return KeyOutcome::EffortChanged(requested);
                    }
                }
                KeyOutcome::None
            }
            _ => unreachable!("exec_model_or_effort_slash: dispatched to another domain"),
        }
    }

    /// Commands that read or write the local daemon runtime over its socket.
    fn exec_daemon_slash(
        &mut self,
        cmd: SlashCommand,
        args: Option<String>,
        width: u16,
    ) -> KeyOutcome {
        let history = &mut self.main_history;
        let workdir = self.env.workdir.as_path();
        match cmd {
            SlashCommand::Agents => {
                let text = match daemon_agents_summary(workdir, args.as_deref()) {
                    Ok(summary) => summary,
                    Err(error) => format!("无法读取本地 daemon runtime: {error}"),
                };
                history.push(HistoryCell::Markdown { text }, width);
                KeyOutcome::None
            }
            SlashCommand::Daemon => {
                let label =
                    match crate::tui::slash::parse_daemon_args(args.as_deref().unwrap_or("")) {
                        Ok(action) => {
                            let result = crate::runtime_socket_for(workdir)
                                .map_err(|error| error.to_string())
                                .and_then(|socket| match action {
                                    crate::tui::slash::DaemonAction::Status => {
                                        daemon_status_at(&socket)
                                    }
                                    crate::tui::slash::DaemonAction::Stop => {
                                        daemon_stop_at(&socket)
                                    }
                                });
                            match result {
                                Ok(message) => message,
                                Err(error) => format!("无法联系本地 daemon runtime: {error}"),
                            }
                        }
                        Err(error) => error,
                    };
                history.push(HistoryCell::Separator { label: Some(label) }, width);
                KeyOutcome::None
            }
            SlashCommand::Review => {
                let label = match parse_review_args(args.as_deref()) {
                    Ok(task_id) => match daemon_review(workdir, task_id) {
                        Ok(message) => message,
                        Err(error) => format!("无法读取审查信息: {error}"),
                    },
                    Err(error) => error,
                };
                history.push(HistoryCell::Separator { label: Some(label) }, width);
                KeyOutcome::None
            }
            SlashCommand::Events => {
                let label = match parse_review_args(args.as_deref()) {
                    Ok(task_id) => match daemon_events(workdir, task_id) {
                        Ok(message) => message,
                        Err(error) => format!("无法读取任务事件: {error}"),
                    },
                    Err(_) => "用法: /events <task-id>".into(),
                };
                history.push(HistoryCell::Separator { label: Some(label) }, width);
                KeyOutcome::None
            }
            SlashCommand::Diff => {
                let label = match parse_review_args(args.as_deref()) {
                    Ok(task_id) => match daemon_diff(workdir, task_id) {
                        Ok(message) => message,
                        Err(error) => format!("无法读取任务 diff: {error}"),
                    },
                    Err(_) => "用法: /diff <task-id>".into(),
                };
                history.push(HistoryCell::Separator { label: Some(label) }, width);
                KeyOutcome::None
            }
            SlashCommand::Mailbox => {
                let label = match parse_review_args(args.as_deref()) {
                    Ok(task_id) => match daemon_mailbox(workdir, task_id) {
                        Ok(message) => message,
                        Err(error) => format!("无法读取任务 mailbox: {error}"),
                    },
                    Err(_) => "用法: /mailbox <task-id>".into(),
                };
                history.push(HistoryCell::Separator { label: Some(label) }, width);
                KeyOutcome::None
            }
            SlashCommand::Pause => {
                let label = match parse_pause_resume_args(args.as_deref(), "pause") {
                    Ok(task_id) => match daemon_pause(workdir, task_id) {
                        Ok(message) => message,
                        Err(error) => format!("无法暂停任务: {error}"),
                    },
                    Err(error) => error,
                };
                history.push(HistoryCell::Separator { label: Some(label) }, width);
                KeyOutcome::None
            }
            SlashCommand::Resume => {
                let label = match parse_pause_resume_args(args.as_deref(), "resume") {
                    Ok(task_id) => match daemon_resume(workdir, task_id) {
                        Ok(message) => message,
                        Err(error) => format!("无法恢复任务: {error}"),
                    },
                    Err(error) => error,
                };
                history.push(HistoryCell::Separator { label: Some(label) }, width);
                KeyOutcome::None
            }
            SlashCommand::Cancel => {
                let label = match parse_cancel_args(args.as_deref()) {
                    Ok((task_id, recursive, confirmation)) => {
                        match daemon_cancel(workdir, task_id, recursive, confirmation) {
                            Ok(message) => message,
                            Err(error) => format!("无法取消任务: {error}"),
                        }
                    }
                    Err(error) => error,
                };
                history.push(HistoryCell::Separator { label: Some(label) }, width);
                KeyOutcome::None
            }
            SlashCommand::Retry => {
                let label = match parse_retry_args(args.as_deref()) {
                    Ok(task_id) => match daemon_retry(workdir, task_id) {
                        Ok(message) => message,
                        Err(error) => format!("无法重试任务: {error}"),
                    },
                    Err(error) => error,
                };
                history.push(HistoryCell::Separator { label: Some(label) }, width);
                KeyOutcome::None
            }
            SlashCommand::Message => {
                let label = match parse_user_message_args(args.as_deref()) {
                    Ok((task_id, message)) => {
                        match daemon_user_message(workdir, task_id, message) {
                            Ok(message) => message,
                            Err(error) => format!("无法发送用户指令: {error}"),
                        }
                    }
                    Err(error) => error,
                };
                history.push(HistoryCell::Separator { label: Some(label) }, width);
                KeyOutcome::None
            }
            _ => unreachable!("exec_daemon_slash: dispatched to another domain"),
        }
    }
}

/// Render the current effective effort and its source for `/effort` (no args).
pub(super) fn render_effort_status(
    effort: Option<&str>,
    source: EffortSource,
    supported: Option<&[String]>,
) -> String {
    // 状态行显示的「可用」必须与 `/effort <tier>` 实际放行的集合一致，否则用户
    // 会照着一份点不动的清单去敲。能力未知时回落到七档（与放行口径同源）。
    let available = match supported {
        Some(list) if !list.is_empty() => list.join(" | "),
        Some(_) => "（该模型不支持显式档位，仅 default 清覆盖）".to_string(),
        None => crate::tui::slash::REASONING_EFFORT_TIERS.join(" | "),
    };
    match effort {
        Some(tier) => format!(
            "当前推理档: {tier}（来源: {}）\n\
             可用: {available} | default\n\
             `/effort <档位>` 设置本会话覆盖，`/effort default` 清覆盖并回落条目默认。",
            source.label(),
        ),
        None => format!(
            "当前推理档: {}（即不发 `reasoning_effort` 字段，由模型自行决定）\n\
             可用: {available} | default",
            EffortSource::Unset.label(),
        ),
    }
}

/// Handle `/effort`: show the effective value, set a session override, or clear it.
///
/// Shaped like [`handle_model_command`]: transcript output goes into `history`
/// and the returned command is what the driver must act on (`None` = handled
/// locally, nothing to send).
///
/// The override is resolved by the driver against the *live* catalog entry, so
/// this function only validates the tier and reports; it never pretends a
/// switch succeeded (the driver's `Notice` is the authoritative confirmation).
///
/// Reserved keyword: `default` always means "clear the override" (see
/// `parse_effort_args`), so it can never be a tier.
pub(super) fn handle_effort_command(
    arg: Option<&str>,
    current_effort: Option<&str>,
    source: EffortSource,
    // 该模型实测支持的档位；`None` = 能力未知（按七档放行）。
    supported: Option<&[String]>,
    history: &mut HistoryState,
    width: u16,
) -> Option<crate::DriverControl> {
    match crate::tui::slash::parse_effort_args_with_caps(arg.unwrap_or(""), supported) {
        Ok(crate::tui::slash::EffortAction::Status) => {
            let text = render_effort_status(current_effort, source, supported);
            history.push(HistoryCell::Markdown { text }, width);
            None
        }
        Ok(crate::tui::slash::EffortAction::Clear) => {
            Some(crate::DriverControl::SetReasoningEffort(None))
        }
        Ok(crate::tui::slash::EffortAction::Set(tier)) => {
            Some(crate::DriverControl::SetReasoningEffort(Some(tier)))
        }
        Err(usage) => {
            history.push(HistoryCell::Separator { label: Some(usage) }, width);
            None
        }
    }
}

/// Handle `/model <arg>`: switch to a named entry, or clear the session
/// override.
///
/// Only argument forms reach here. The bare `/model` (opens the interactive
/// picker) and the `add` / `set-default` / `set-subagent` subcommands are all
/// intercepted earlier in `execute_slash_command`, so `arg` is always a
/// non-empty string that is not one of those reserved words.
///
/// Pushes transcript output into `history` and returns the control command to
/// send (`None` means an unknown name was reported locally). All catalog access
/// goes through the injected reference so no test needs to set `HOME`.
///
/// Reserved keyword: `default` always means "clear the override", so a catalog
/// entry literally named `default` can never be selected (surfaced in the usage
/// and unknown-name text; see `SlashCommand::Model`).
pub(super) fn handle_model_command(
    arg: &str,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    history: &mut HistoryState,
    width: u16,
) -> Option<crate::DriverControl> {
    match arg {
        "default" => Some(crate::DriverControl::SetModel(None)),
        name => {
            if catalog.models.iter().any(|entry| entry.name == name) {
                // 只下发显示名:driver 用自己的清单解析 provider/url/key,
                // 避免用旧配置的 key 去打新 url。
                Some(crate::DriverControl::SetModel(Some(name.to_string())))
            } else {
                history.push(
                    HistoryCell::Separator {
                        label: Some(format!(
                            "未知模型名: {name}（用 /model 查看清单；`default` 为保留字）"
                        )),
                    },
                    width,
                );
                None
            }
        }
    }
}
