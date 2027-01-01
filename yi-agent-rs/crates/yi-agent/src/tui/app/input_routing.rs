//! Key, mouse and agent-event routing.
//!
//! Every entry point here is a `TuiApp` method: the four borrow-bundle structs
//! (`KeyContext` / `ViewContext` / `RuntimeContext` / `ModelContext`) that used
//! to carry a dozen `&mut` into a free function are gone, because `self` already
//! owns every one of them.
//!
//! The two pure routing functions — [`handle_mouse`] and [`route_event`] — keep
//! their standalone form because they only touch the pieces they are handed
//! (a layout, a registry, a status bar): the tests drive them directly, and
//! threading a `TuiApp` through would make a pure mapping look like session
//! state. The `TuiApp` methods of the same name forward to them.

use super::*;
use yi_agent_tools::shell::bash::{DEFAULT_TIMEOUT, MAX_TIMEOUT, MIN_TIMEOUT};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum KeyOutcome {
    None,
    Quit,
    Submit(String),
    /// `/model` 已成功下发:携带用户选中的清单显示名（`None` = 清覆盖/跟随默认）。
    ModelSelected(Option<String>),
    /// `/effort` 已成功下发:携带本次要写入的档位（`None` = 清覆盖）。
    EffortChanged(Option<String>),
    /// Open the subagent tab directly on a task's read-only detail.
    OpenAgentDetail(String),
    /// `/model add` 已打开向导（本地操作：不发消息，也不产生 driver 命令）。
    OpenModelWizard,
    /// `/model`（`Session`）或 `/model set-default` / `set-subagent` 已请求打开选择器。
    OpenModelPicker(ModelPickerKind),
    /// `/kanban` 无参数：打开运行时弹窗并切到 Kanban 标签页。
    OpenKanban,
}

pub(super) fn starts_with_multi_segment_absolute_path(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .is_some_and(|token| token.starts_with('/') && token.matches('/').count() >= 2)
}

impl TuiApp {
    pub(super) fn handle_key_intercepts(&mut self, key: KeyEvent, frame: &FramePlan) -> bool {
        // Windows reports key-up as `KeyEventKind::Release` (crossterm never
        // emits it on Unix). Every key is handled on press; a release must not
        // open popups, pick menu entries, or be reported as consumed.
        if key.kind == crossterm::event::KeyEventKind::Release {
            return false;
        }
        let layout = &frame.layout;
        let popup_stack = &mut self.popups;
        let loop_bk = &mut self.loop_bk;
        let history = &mut self.main_history;
        let workdir = self.env.workdir.as_path();
        let process_manager = &self.env.process_manager;
        let channels = &self.env.channels;
        let model_state = &mut self.models;
        let session_ui = &mut self.session;
        // 向导是**最高**优先级的模态：它开着的时候任何键都不许漏到输入行，
        // 否则敲 "api" 会让 "api" 出现在提示符后面。放在 Ctrl+P 之前，是为了
        // 连「打开一个弹窗」都被向导吞掉——两个模态同时活着只会让按键归属
        // 变成猜谜。
        if popup_stack.model_wizard.is_some() {
            let key_action = popup_stack
                .model_wizard
                .as_mut()
                .expect("just checked is_some")
                .handle_key(key, model_state.catalog());
            let close = matches!(key_action, crate::tui::model_wizard::WizardAction::Close);
            let outcome = handle_wizard_action(
                key_action,
                model_state.catalog(),
                model_state.path(),
                &mut popup_stack.model_probe,
                history,
                layout.chunks[0].width,
            );
            if let Some(command) = outcome.command {
                // try_send 而不是 blocking_send：向导在按键路径上，通道满（driver
                // 卡住）时宁可丢掉这条命令让用户重试，也不能冻结界面。
                if channels.control.try_send(command).is_err() {
                    history.push(
                        HistoryCell::Separator {
                            label: Some("模型切换未下发（driver 未就绪），请重试".to_string()),
                        },
                        layout.chunks[0].width,
                    );
                }
            }
            if let Some(error) = outcome.save_error {
                // 按键路径今天不会产出 `Save`，但新结果里的错误字段不能悄
                // 悄丢掉：真有写盘失败时用户要能在框里看到原因。
                if let Some(wizard) = popup_stack.model_wizard.as_mut() {
                    wizard.set_save_error(error);
                }
            }
            if close {
                popup_stack.model_wizard = None;
                popup_stack.model_probe = None;
            }
            return true;
        }
        // 选择器同样是完整模态：它开着时按键只归它。
        if popup_stack.model_picker.is_some() {
            // 状态转移用枚举而不是几个布尔：一帧只能发生一件事，几个 `close`/`wrote`
            // 标志迟早会出现「既关了又开了」这种自相矛盾的组合。
            enum PickerTransition {
                Keep,
                Close,
                ReturnToSession,
                /// 从单角色面板退回角色列表。
                BackToRoles,
                OpenWizard,
                OpenSubpicker(ModelPickerKind),
            }

            let mut transition = PickerTransition::Keep;
            let mut wrote = false;
            {
                let width = layout.chunks[0].width;
                let picker = popup_stack
                    .model_picker
                    .as_mut()
                    .expect("just checked is_some");
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => picker.move_up(),
                    KeyCode::Down | KeyCode::Char('j') => picker.move_down(),
                    KeyCode::Esc => {
                        // 从 `Session` 面板钻进子选择器时，Esc 是「退一层」而不是
                        // 「全关」——误点了「设置默认模型」不该顺手丢掉整个面板。
                        transition = if matches!(picker.kind, ModelPickerKind::SubagentRole(_)) {
                            // 单角色面板的上一层是角色列表，而不是 Session。
                            PickerTransition::BackToRoles
                        } else if picker.return_to_session {
                            PickerTransition::ReturnToSession
                        } else {
                            PickerTransition::Close
                        };
                    }
                    KeyCode::Enter => match picker.kind {
                        ModelPickerKind::Session => {
                            // 按 `selected_item` 分派，不用 `selected_name`：后者把
                            // 「清单为空」和「选中动作行」都压成 `None`，会让选
                            // `+ 新增模型` 的人收到「没有可选模型」的错提示。
                            match picker.selected_item().cloned() {
                                Some(PickerItem::Model { name, .. }) => {
                                    dispatch_session_model_switch(
                                        Some(name),
                                        &channels.control,
                                        session_ui,
                                        history,
                                        width,
                                    );
                                    transition = PickerTransition::Close;
                                }
                                Some(PickerItem::FollowGlobal) => {
                                    dispatch_session_model_switch(
                                        None,
                                        &channels.control,
                                        session_ui,
                                        history,
                                        width,
                                    );
                                    transition = PickerTransition::Close;
                                }
                                Some(PickerItem::Action(ModelPickerAction::AddModel)) => {
                                    transition = PickerTransition::OpenWizard;
                                }
                                Some(PickerItem::Action(ModelPickerAction::OpenSetDefault)) => {
                                    transition =
                                        PickerTransition::OpenSubpicker(ModelPickerKind::Default);
                                }
                                Some(PickerItem::Action(ModelPickerAction::OpenSetSubagent)) => {
                                    transition =
                                        PickerTransition::OpenSubpicker(ModelPickerKind::Subagent);
                                }
                                Some(PickerItem::Action(
                                    ModelPickerAction::OpenSetSubagentRoles,
                                )) => {
                                    transition = PickerTransition::OpenSubpicker(
                                        ModelPickerKind::SubagentRoles,
                                    );
                                }
                                // 角色行/跟随项只出现在角色面板里，Session 面板里不应出现。
                                Some(PickerItem::Role { .. }) => {
                                    transition = PickerTransition::Close;
                                }
                                // 手指落在空列表外（理论上不可能，但别让它变成 panic）。
                                None => transition = PickerTransition::Close,
                            }
                        }
                        ModelPickerKind::SubagentRoles => {
                            transition = match picker.selected_item() {
                                Some(PickerItem::Role { role, .. }) => {
                                    PickerTransition::OpenSubpicker(ModelPickerKind::SubagentRole(
                                        *role,
                                    ))
                                }
                                _ => PickerTransition::Keep,
                            };
                        }
                        kind @ (ModelPickerKind::Default
                        | ModelPickerKind::Subagent
                        | ModelPickerKind::SubagentRole(_)) => {
                            // 无论有没有可选项，这一键都要有出口：留着一个
                            // 「确认了没反应」的模态比让用户重来更糟。
                            // 单角色面板退回角色列表（用户可能继续配置其他角色），
                            // 其余子面板保持既有行为：直接关闭。
                            transition = if matches!(kind, ModelPickerKind::SubagentRole(_)) {
                                PickerTransition::BackToRoles
                            } else {
                                PickerTransition::Close
                            };
                            match picker.selected_name() {
                                None => {
                                    history.push(
                                        HistoryCell::Separator {
                                            label: Some(
                                                "没有可选模型，请先用 /model add 新增模型".into(),
                                            ),
                                        },
                                        width,
                                    );
                                }
                                Some(selected) => {
                                    let result = match kind {
                                        ModelPickerKind::Default => {
                                            yi_agent_runtime::models::set_default_model(
                                                model_state.path(),
                                                selected.as_deref(),
                                            )
                                        }
                                        ModelPickerKind::Subagent => {
                                            yi_agent_runtime::models::set_subagent_model(
                                                model_state.path(),
                                                selected.as_deref(),
                                            )
                                        }
                                        ModelPickerKind::SubagentRole(role) => {
                                            yi_agent_runtime::models::set_subagent_role_model(
                                                model_state.path(),
                                                role,
                                                selected.as_deref(),
                                            )
                                        }
                                        ModelPickerKind::Session
                                        | ModelPickerKind::SubagentRoles => {
                                            unreachable!()
                                        }
                                    };
                                    match result {
                                        Ok(()) => {
                                            wrote = true;
                                            let what = match kind {
                                                ModelPickerKind::Default => "默认模型".to_string(),
                                                ModelPickerKind::Subagent => {
                                                    "子 agent 模型".to_string()
                                                }
                                                ModelPickerKind::SubagentRole(role) => {
                                                    format!("{} 子 agent 模型", role.display_name())
                                                }
                                                ModelPickerKind::Session
                                                | ModelPickerKind::SubagentRoles => unreachable!(),
                                            };
                                            let value =
                                                selected.clone().unwrap_or_else(|| match kind {
                                                    ModelPickerKind::SubagentRole(_) => {
                                                        "跟随子 agent 默认".to_string()
                                                    }
                                                    _ => "跟随全局默认".to_string(),
                                                });
                                            history.push(
                                                HistoryCell::Separator {
                                                    label: Some(format!(
                                                        "{what}: {value}。本会话不受影响；要切过去用 /model <name>"
                                                    )),
                                                },
                                                width,
                                            );
                                        }
                                        Err(error) => {
                                            history.push(
                                                HistoryCell::Separator {
                                                    label: Some(format!("设置失败: {error}")),
                                                },
                                                width,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    },
                    _ => {}
                }
            }
            if wrote {
                // 写盘后重读：下一次 `/model` 列表必须反映新指针。
                model_state.reload();
            }
            match transition {
                PickerTransition::Keep => {}
                PickerTransition::Close => {
                    popup_stack.model_picker = None;
                }
                PickerTransition::BackToRoles => {
                    popup_stack.model_picker =
                        Some(ModelPicker::new_subagent_roles(model_state.catalog(), true));
                }
                PickerTransition::ReturnToSession => {
                    // 从子选择器按 Esc 退回：用当前清单与会话选择重建 `Session` 面板。
                    popup_stack.model_picker = Some(ModelPicker::new_session(
                        model_state.catalog(),
                        session_ui.current_model_ref.as_deref(),
                    ));
                }
                PickerTransition::OpenWizard => {
                    popup_stack.model_picker = None;
                    popup_stack.model_wizard = Some(crate::tui::model_wizard::ModelWizard::new(
                        model_state.catalog(),
                    ));
                    popup_stack.model_probe = None;
                }
                // `SubagentRoles` 不是普通子选择器：它没有模型条目，而是角色列表，
                // 由独立构造函数装配。走 `new_subpicker` 会触发其中的
                // `unreachable!`，把 Session 面板的主入口变成一次 panic。
                PickerTransition::OpenSubpicker(ModelPickerKind::SubagentRoles) => {
                    popup_stack.model_picker =
                        Some(ModelPicker::new_subagent_roles(model_state.catalog(), true));
                }
                PickerTransition::OpenSubpicker(kind) => {
                    popup_stack.model_picker = Some(ModelPicker::new_subpicker(
                        kind,
                        model_state.catalog(),
                        true,
                    ));
                }
            }
            return true;
        }
        // Ctrl+P opens the runtime popup (bash tasks tab) when no popup
        // is active. Tab then switches to the managed-processes tab.
        if key.code == KeyCode::Char('p')
            && key.modifiers == KeyModifiers::CONTROL
            && popup_stack.runtime_popup.is_none()
        {
            refresh_process_snapshots(
                process_manager,
                &mut loop_bk.process_snapshots,
                &mut loop_bk.process_outputs,
            );
            let ids: Vec<String> = loop_bk
                .task_registry
                .list()
                .iter()
                .map(|t| t.id.clone())
                .collect();
            if let Ok(socket) = crate::runtime_socket_for(workdir) {
                popup_stack.subagent_children = subagent_children_at(&socket);
            }
            let process_count = loop_bk
                .process_snapshots
                .iter()
                .filter(|snapshot| is_active_managed_process(&snapshot.status))
                .count();
            // Spec §3.6: land on Agents when there is any subagent — active OR a
            // non-empty list. `activity().total()` only counts active tasks, so a
            // session whose agents all finished would otherwise open an empty Bash
            // tab. `len()` covers both (it includes the active ones too).
            let subagent_count = popup_stack
                .subagent_children
                .activity()
                .total()
                .max(popup_stack.subagent_children.len());
            let target = choose_initial_runtime_tab(ids.len(), process_count, subagent_count);
            popup_stack.runtime_popup = match target {
                RuntimeTab::BashTasks => RuntimePopup::Bash(BashPopup::List(ListPopup::new(ids))),
                RuntimeTab::Processes => {
                    RuntimePopup::Processes(ProcessPopup::List(ProcessListPopup::new()))
                }
                RuntimeTab::Agents => RuntimePopup::Agents(Box::new(AgentsPopup::new(
                    popup_stack.subagent_children.clone(),
                ))),
                // `choose_initial_runtime_tab` never picks Kanban; the arm exists so
                // the match stays exhaustive when the enum grows.
                RuntimeTab::Kanban => RuntimePopup::Kanban(Box::new(KanbanPopup::new_loading())),
            };
            return true;
        }
        // Route keys to the runtime popup when active.
        if !popup_stack.runtime_popup.is_none() {
            let was_kanban = matches!(popup_stack.runtime_popup, RuntimePopup::Kanban(_));
            let key_outcome = handle_runtime_popup_key(
                key,
                &mut popup_stack.runtime_popup,
                &loop_bk.task_registry,
                &channels.kill,
                &loop_bk.process_snapshots,
                &loop_bk.process_outputs,
                &popup_stack.subagent_children,
                layout.chunks[0].width,
                layout.chunks[0].height,
            );
            if let Some(process_id) = key_outcome.kill_process {
                let _ = tokio::runtime::Handle::current().block_on(
                    process_manager.kill(yi_agent_tools::ProcessSelector::Id(process_id)),
                );
                refresh_process_snapshots(
                    process_manager,
                    &mut loop_bk.process_snapshots,
                    &mut loop_bk.process_outputs,
                );
            }
            let now_kanban = matches!(popup_stack.runtime_popup, RuntimePopup::Kanban(_));
            if was_kanban
                && now_kanban
                && let Some(action) = key_outcome.kanban_action
            {
                dispatch_kanban_action_async(&mut loop_bk.kanban, workdir, action);
            }
            // 刚切到 Kanban：作废旧代号、重新计轮询，下一帧 `poll_kanban_if_due`
            // 会立即发起一次拉取。刚离开（关闭或切到别页）则作废旧代号，
            // 让在途结果回来时被丢弃，不会糊到别的页上。
            if !was_kanban && now_kanban {
                loop_bk.kanban.open();
            } else if was_kanban && !now_kanban {
                loop_bk.kanban.invalidate();
            }
            return true;
        }
        false
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent, frame: &FramePlan) -> KeyOutcome {
        // See `handle_key_intercepts`: a key-up event carries no new user
        // intent, so it must not clear `pending_quit` or type a duplicate
        // character into the input line.
        if key.kind == crossterm::event::KeyEventKind::Release {
            return KeyOutcome::None;
        }
        let input = &mut self.main_input;
        let history = &mut self.main_history;
        let popup = &mut self.popups.popup;
        let max_scroll_offset = frame.max_scroll_offset;
        let history_width = frame.history_text_width;
        let history_height = frame.history_height;
        let input_width = frame.input_width;
        let channels = &self.env.channels;
        let is_running = &self.env.is_running;
        let queued = &mut self.loop_bk.queued;
        let pending_quit = &mut self.loop_bk.pending_quit;

        // Check if there's a pending permission request. Clone the small fields
        // we need so the immutable borrow ends before we mutate history.
        let pending_permission = history.pending_permission_info().map(
            |(request_id, tool_name, prefix_suggestion, kind)| {
                (
                    request_id,
                    tool_name.to_string(),
                    prefix_suggestion.map(str::to_string),
                    kind.clone(),
                )
            },
        );
        if let Some((request_id, _tool_name, prefix_suggestion, kind)) = pending_permission {
            // Allow quit keys to pass through even when permission is pending
            let is_quit_key = matches!(key.code, KeyCode::Char('q') if key.modifiers == KeyModifiers::CONTROL)
                || matches!(key.code, KeyCode::Esc);
            // Scrolling stays available so an expanded body can be read. These
            // keys are non-destructive and cannot resolve the request.
            let is_scroll_key = matches!(
                key.code,
                KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
            );
            if is_quit_key || is_scroll_key {
                // Fall through to global key handling below
            } else {
                if key.code == KeyCode::Char('e') && key.modifiers.is_empty() {
                    history.toggle_pending_permission_expanded();
                    return KeyOutcome::None;
                }
                if key.code == KeyCode::Char('o') && key.modifiers == KeyModifiers::CONTROL {
                    history.toggle_pending_permission_expanded();
                    return KeyOutcome::None;
                }
                let decision = match key.code {
                    KeyCode::Char('1') => Some(yi_agent_core::permission::Decision::AllowOnce),
                    KeyCode::Char('2') => {
                        Some(yi_agent_core::permission::Decision::AlwaysAllowTool)
                    }
                    KeyCode::Char('3') => prefix_suggestion.as_deref().map(|p| {
                        yi_agent_core::permission::Decision::AlwaysAllowPrefix(p.to_string())
                    }),
                    KeyCode::Char('4') => Some(yi_agent_core::permission::Decision::Deny),
                    KeyCode::Enter => {
                        let default = match kind {
                            yi_agent_core::permission::PermissionKind::Blacklisted(_) => {
                                yi_agent_core::permission::Decision::Deny
                            }
                            _ => yi_agent_core::permission::Decision::AllowOnce,
                        };
                        Some(default)
                    }
                    _ => None,
                };
                if let Some(d) = decision {
                    let _ = channels.decision.blocking_send((request_id, d));
                    return KeyOutcome::None;
                }
                // For other keys while permission pending, ignore (don't let user type input)
                return KeyOutcome::None;
            }
        }

        // Global keys first
        match key.code {
            KeyCode::Esc => {
                // Popup dismissal takes precedence over cancelling an agent turn.
                if popup.is_some() {
                    *popup = None;
                    return KeyOutcome::None;
                }
                if is_running.load(std::sync::atomic::Ordering::SeqCst) {
                    // Cancellation is idempotent; coalesce repeated Esc presses.
                    let _ = channels.interrupt.try_send(());
                }
                return KeyOutcome::None;
            }
            KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                if *pending_quit {
                    return KeyOutcome::Quit;
                }
                *pending_quit = true;
                if is_running.load(std::sync::atomic::Ordering::SeqCst) {
                    let _ = channels.interrupt.blocking_send(());
                }
                return KeyOutcome::None;
            }
            KeyCode::Char('q') if key.modifiers == KeyModifiers::CONTROL => {
                return KeyOutcome::Quit;
            }
            KeyCode::Char('o') if key.modifiers == KeyModifiers::CONTROL => {
                *pending_quit = false;
                history.toggle_fold_selected();
                return KeyOutcome::None;
            }
            KeyCode::Up if key.modifiers == KeyModifiers::SHIFT => {
                *pending_quit = false;
                history.select_up();
                return KeyOutcome::None;
            }
            KeyCode::Down if key.modifiers == KeyModifiers::SHIFT => {
                *pending_quit = false;
                history.select_down();
                return KeyOutcome::None;
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                *pending_quit = false;
                history.scroll_up(10, max_scroll_offset);
                return KeyOutcome::None;
            }
            KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => {
                *pending_quit = false;
                history.scroll_down(10);
                return KeyOutcome::None;
            }
            _ => {}
        }

        // Any other key cancels pending quit
        *pending_quit = false;

        // Popup-specific key handling (when popup is active)
        if popup.is_some() {
            match key.code {
                KeyCode::Up => {
                    if let Some(p) = popup.as_mut() {
                        p.move_up();
                    }
                    return KeyOutcome::None;
                }
                KeyCode::Down => {
                    if let Some(p) = popup.as_mut() {
                        p.move_down();
                    }
                    return KeyOutcome::None;
                }
                KeyCode::Tab => {
                    // Complete the selected command name into the input buffer
                    if let Some(p) = popup.as_ref()
                        && let Some(cmd) = p.selected()
                    {
                        input.set_text(format!("/{}", cmd.name()));
                    }
                    *popup = None;
                    return KeyOutcome::None;
                }
                KeyCode::Enter => {
                    // Execute the selected command. The popup now yields a
                    // `Completion`; resolve it back through `from_name` so the
                    // executed command is exactly the one that was drawn.
                    if let Some(p) = popup.as_ref() {
                        let selected = p
                            .selected()
                            .and_then(|completion| SlashCommand::from_name(completion.name()));
                        if let Some(cmd) = selected {
                            // Check if buffer has args (text after command name)
                            let buffer = &input.buffer;
                            let cmd_full = format!("/{}", cmd.name());
                            let args = if buffer.len() > cmd_full.len() {
                                Some(&buffer[cmd_full.len()..])
                            } else {
                                None
                            };
                            let args_str =
                                args.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                            *popup = None;
                            input.clear();
                            return self.execute_slash_command(cmd, args_str, frame);
                        } else {
                            // 弹窗候选为空（例如实验开关关闭隐藏了 `/persistent`）：先按原文本
                            // 检查是否为已知命令，命中则交由 `execute_slash_command` 输出门控提示，
                            // 避免误报「未知命令」。
                            let trimmed = input.buffer.trim_start();
                            if let Some(rest) = trimmed.strip_prefix('/') {
                                let name = rest.split_whitespace().next().unwrap_or("");
                                if let Some(cmd) = SlashCommand::from_name(name) {
                                    let args_str = rest
                                        .get(name.len()..)
                                        .map(|s| s.trim().to_string())
                                        .filter(|s| !s.is_empty());
                                    *popup = None;
                                    input.clear();
                                    return self.execute_slash_command(cmd, args_str, frame);
                                }
                            }
                            // No command selected (empty filter) — show error
                            // Not routed through `DeliveredInterjections`: this text never
                            // reaches the agent, so queuing it would make it look
                            // like a pending prompt.
                            let text = input.take_submitted();
                            *popup = None;
                            history.push(
                                HistoryCell::Separator {
                                    label: Some(format!("未知命令: {}", text)),
                                },
                                history_width,
                            );
                            return KeyOutcome::None;
                        }
                    }
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Up if key.modifiers.is_empty() => {
                if !input.move_up_visual(input_width, INPUT_PREFIX_WIDTH) {
                    history.scroll_up(1, max_scroll_offset);
                }
                return KeyOutcome::None;
            }
            KeyCode::Down if key.modifiers.is_empty() => {
                if !input.move_down_visual(input_width, INPUT_PREFIX_WIDTH) {
                    history.scroll_down(1);
                }
                return KeyOutcome::None;
            }
            KeyCode::PageUp if key.modifiers.is_empty() => {
                history.scroll_page_up(history_height, max_scroll_offset);
                return KeyOutcome::None;
            }
            KeyCode::PageDown if key.modifiers.is_empty() => {
                history.scroll_page_down(history_height);
                return KeyOutcome::None;
            }
            KeyCode::Home if key.modifiers.is_empty() => {
                history.scroll_to_top(history_width, history_height);
                return KeyOutcome::None;
            }
            KeyCode::End if key.modifiers.is_empty() => {
                history.scroll_to_bottom();
                return KeyOutcome::None;
            }
            _ => {}
        }

        // Input handling
        match input.handle_key(key) {
            InputAction::Submit => {
                let text = input.take_submitted();
                // Check if this is a slash command
                if text.starts_with('/') && !starts_with_multi_segment_absolute_path(&text) {
                    let name = text
                        .trim_start_matches('/')
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    let args = text
                        .trim_start_matches('/')
                        .get(name.len()..)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    if let Some(cmd) = SlashCommand::from_name(name) {
                        *popup = None;
                        return self.execute_slash_command(cmd, args, frame);
                    } else {
                        // Unknown slash command
                        // Not routed through `DeliveredInterjections`: a slash command is a
                        // local action, not a prompt for the agent.
                        *popup = None;
                        history.push(
                            HistoryCell::Separator {
                                label: Some(format!("未知命令: {}", text)),
                            },
                            history_width,
                        );
                        return KeyOutcome::None;
                    }
                }
                *popup = None;
                use crate::tui::queued::SubmitOutcome;
                match queued.submit(text.clone()) {
                    SubmitOutcome::Sent => {
                        history.push(
                            HistoryCell::UserMessage { text: text.clone() },
                            history_width,
                        );
                        let _ = channels.input.try_send(text.clone());
                    }
                    SubmitOutcome::Queued => {
                        // 已投递给 driver，由它在本轮下一次 provider 请求前折进上下文。
                        // 在收到 core 回执前，它一直留在预览区（"已送达，待生效"）。
                        if channels.input.try_send(text.clone()).is_err() {
                            // 通道满或已关闭：把文本放回输入框，不做静默丢弃。
                            // 此处 `text` 是 String（非对 input 的借用），故可变借 input 合法。
                            input.insert_str(&text);
                            history.push(
                                HistoryCell::Separator {
                                    label: Some(format!(
                                        "追加未送达（通道已满 {}），已退回输入框",
                                        crate::tui::queued::DeliveredInterjections::CAPACITY
                                    )),
                                },
                                history_width,
                            );
                        }
                    }
                    SubmitOutcome::Rejected => {
                        // 文本已被 take_submitted 取走,必须退回,否则静默丢失。
                        // 此处 `text` 是 String(非对 input 的借用),故可变借 input 合法。
                        input.insert_str(&text);
                        history.push(
                            HistoryCell::Separator {
                                label: Some(format!(
                                    "待生效追加已达上限 ({})，本条未投递，已退回输入框",
                                    crate::tui::queued::DeliveredInterjections::CAPACITY
                                )),
                            },
                            history_width,
                        );
                    }
                }
                KeyOutcome::Submit(text)
            }
            _ => KeyOutcome::None,
        }
    }
}

/// 应用级退出键的裁决结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExitKeyVerdict {
    /// 已经退出循环。
    Quit,
    /// 第一次 Ctrl+C：已进入「再按一次退出」确认态，键本身被消费。
    ArmConfirm,
    /// 这个键不属于退出语义，交给后续路由。
    PassThrough,
}

/// 应用级退出裁决。
///
/// 为什么必须在 `handle_key_intercepts` **之前**跑：那个函数先处理 runtime
/// popup（Bash 任务、进程、子 agent），popup 打开时会把所有键都吃掉——包括
/// Ctrl+Q。用户打开一个弹窗之后就无法退出应用，只能先关弹窗。父审批的
/// Decision 模式同理：除 Esc/Ctrl+Q 之外的键一律返回 `None`，Ctrl+C 在那里
/// 什么都不做。
///
/// 规则（spec §6.2）：
/// - Ctrl+Q 永远退出，任何视图、任何弹窗、任何审批态。
/// - Ctrl+C 第一次只「确认」，第二次才退出。第一次的「停可见会话」由调用方
///   在 `ArmConfirm` 分支完成（主会话跑着就停主会话，旁支跑着就停旁支，
///   两处都不跑时不动任何东西）。
/// - `/q`、`/quit` 归各视图的提交路径处理（旁支那边见 `submit_side_draft`），
///   这里只管按键。
///
/// 只维护 `pending_quit` **一个**状态：主视图与旁支各存一份，切视图后就会
/// 出现「旁支里按过 Ctrl+C，回主会话按一次就退出」这种莫名其妙的行为。
pub(super) fn decide_exit_key(key: KeyEvent, pending_quit: &mut bool) -> ExitKeyVerdict {
    // Windows delivers Ctrl+C as Press followed by Release (and `pending_quit`
    // only ever arms on Press). Without this guard the Release would look like
    // a second press and quit on the first Ctrl+C. A release is neither a quit
    // key nor a "regular key" that clears the confirm state.
    if key.kind == crossterm::event::KeyEventKind::Release {
        return ExitKeyVerdict::PassThrough;
    }
    if matches!(key.code, KeyCode::Char('q')) && key.modifiers.contains(KeyModifiers::CONTROL) {
        return ExitKeyVerdict::Quit;
    }
    if !(matches!(key.code, KeyCode::Char('c')) && key.modifiers == KeyModifiers::CONTROL) {
        return ExitKeyVerdict::PassThrough;
    }
    if *pending_quit {
        return ExitKeyVerdict::Quit;
    }
    *pending_quit = true;
    // 停哪个会话不在这里决定：这个函数不碰通道，调用方在 `ArmConfirm` 分支
    // 调 `stop_visible_conversation`。**不要**在这里顺手算一次
    // `visible_stop_target` 再丢掉——那会让读者以为停止已经发出去了。
    ExitKeyVerdict::ArmConfirm
}

/// 第一次 Ctrl+C 时停住「用户正在看的那个会话」。
///
/// 与 `visible_stop_target` 共用同一条判定：主视图只看主会话是否在跑，旁支
/// 只看旁支。两处各写一份迟早会出现「确认提示说停了旁支，实际停的是父」。
pub(super) fn stop_visible_conversation(
    visible: &ConversationTarget,
    main_running: bool,
    side: &mut SideSession,
    channels: &TuiChannels,
) {
    match crate::tui::side::visible_stop_target(visible, main_running, side.side_running()) {
        Some(ConversationTarget::Main) => {
            // 父会话的停止是幂等的：连按只会重复投递同一个中断。
            let _ = channels.interrupt.try_send(());
        }
        Some(ConversationTarget::Side { .. }) => {
            // 显示「在跑」但本地不知道是哪一轮：turn id 是异步事件回传的，
            // 提交后、事件被消费前就会短暂落到这里。静默 return 会让用户以为
            // Ctrl+C 没生效，于是连按——第二次就退出了应用。
            let Some(turn_id) = side.active_turn_id.clone() else {
                side.notice = Some("旁支正在启动，请稍候再停止".to_string());
                return;
            };
            if let Err(message) = send_side_command(
                channels,
                crate::side_driver::SideDriverCommand::Interrupt {
                    expected_target: visible.clone(),
                    turn_id,
                },
                SideOperation::Interrupt,
            ) {
                side.notice = Some(message);
            }
        }
        None => {}
    }
}

impl TuiApp {
    /// Scroll the region under the cursor. See [`handle_mouse`].
    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent, frame: &FramePlan) {
        handle_mouse(
            mouse,
            &frame.layout,
            &mut self.popups.runtime_popup,
            &mut self.main_history,
            &self.loop_bk.task_registry,
            &self.loop_bk.process_snapshots,
            &self.loop_bk.process_outputs,
            &mut self.loop_bk.pending_quit,
        );
    }

    /// Fold one agent event into the task registry and status bar.
    pub(super) fn route_event(&mut self, event: &AgentEvent) {
        route_event(
            &mut self.loop_bk.task_registry,
            &mut self.session.statusbar_state,
            &mut self.session.cost_tracker,
            event,
        );
        route_persistent_event(
            event,
            &mut self.session.persistent_mode,
            &mut self.session.sleeping,
        );
    }
}

/// Update the persistent-mode / sleeping display state from an agent event.
///
/// Kept separate from [`route_event`] so the task-registry tests keep their
/// existing call shape. `sleeping` is cleared on any turn-end event: a
/// cancelled turn drops the `sleep` future without a `SleepEnded`, and a stale
/// `∞ Sleeping` would otherwise stick forever.
pub(super) fn route_persistent_event(
    event: &AgentEvent,
    persistent_mode: &mut bool,
    sleeping: &mut Option<SleepDisplay>,
) {
    match event {
        AgentEvent::SleepStarted {
            seconds, reason, ..
        } => {
            *sleeping = Some(SleepDisplay {
                seconds: *seconds,
                reason: reason.clone(),
            });
        }
        AgentEvent::SleepEnded { .. } => {
            *sleeping = None;
        }
        AgentEvent::PersistentModeChanged { enabled } => {
            *persistent_mode = *enabled;
        }
        AgentEvent::Done { .. } | AgentEvent::Cancelled | AgentEvent::Error(_) => {
            *sleeping = None;
        }
        _ => {}
    }
}

/// Handle a mouse event by routing scroll wheel movement to whichever region
/// the cursor is over. Only scroll events are handled; clicks are ignored.
///
/// Routing priority:
/// 1. If a bash/process detail popup is active and the mouse is over the
///    history region (where the popup is rendered), scroll the popup.
/// 2. Otherwise, if the mouse is over the history region, scroll history.
/// 3. If the mouse is over the input region, do nothing — the input widget
///    handles its own scrolling internally.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_mouse(
    mouse: MouseEvent,
    layout: &LayoutInfo,
    runtime_popup: &mut RuntimePopup,
    history: &mut HistoryState,
    task_registry: &RunningTaskRegistry,
    processes: &[yi_agent_tools::ManagedProcessSnapshot],
    process_outputs: &std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
    pending_quit: &mut bool,
) {
    // Only react to scroll-wheel events.
    let scroll_delta = match mouse.kind {
        MouseEventKind::ScrollUp => Some(HISTORY_WHEEL_LINES),
        MouseEventKind::ScrollDown => Some(HISTORY_WHEEL_LINES),
        _ => None,
    };
    let Some(delta) = scroll_delta else {
        return;
    };
    let is_scroll_down = matches!(mouse.kind, MouseEventKind::ScrollDown);

    let history_area = layout.chunks[0];
    let pos = ratatui::layout::Position::from((mouse.column, mouse.row));

    // The bash detail popup occupies the history region (chunks[0]).
    if matches!(
        runtime_popup,
        RuntimePopup::Bash(BashPopup::Detail(_)) | RuntimePopup::Bash(BashPopup::ConfirmKill(_))
    ) && history_area.contains(pos)
    {
        if let RuntimePopup::Bash(BashPopup::Detail(d)) = runtime_popup {
            if is_scroll_down {
                let lines = task_registry
                    .get(&d.task_id)
                    .map(|t| crate::tui::bash_popup::detail_line_count(t, history_area.width))
                    .unwrap_or(0);
                d.scroll_down(delta, lines);
            } else {
                d.scroll_up(delta);
            }
        }
        return;
    }

    if matches!(
        runtime_popup,
        RuntimePopup::Processes(ProcessPopup::Detail(_))
            | RuntimePopup::Processes(ProcessPopup::ConfirmKill(_))
    ) && history_area.contains(pos)
    {
        if let RuntimePopup::Processes(ProcessPopup::Detail(d)) = runtime_popup {
            let max = process_detail_max_scroll(
                d,
                processes,
                process_outputs,
                history_area.width,
                history_area.height,
            );
            if is_scroll_down {
                d.scroll_down(delta, max);
            } else {
                d.scroll_up_from_bottom(delta, max);
            }
        }
        return;
    }

    // The subagent tab owns the wheel: it must scroll the popup (detail trace
    // or list cursor), never the transcript behind it.
    if let RuntimePopup::Agents(agents) = runtime_popup {
        if history_area.contains(pos) {
            let lines = if is_scroll_down {
                delta as isize
            } else {
                -(delta as isize)
            };
            match agents.detail.as_mut() {
                Some(detail) => {
                    // Scroll by the TRACE body viewport, not the whole popup, so
                    // the clamp matches what the renderer draws.
                    let view = agents.children.clone();
                    let (w, h) =
                        trace_viewport(detail, &view, history_area.width, history_area.height);
                    detail.feed_mut().scroll_clamped(lines, w, h)
                }
                None => {
                    let view = agents.children.clone();
                    for _ in 0..delta {
                        if is_scroll_down {
                            agents.list.move_down(&view);
                        } else {
                            agents.list.move_up(&view);
                        }
                    }
                }
            }
        }
        return;
    }

    // History region: scroll the conversation history.
    if history_area.contains(pos) {
        *pending_quit = false;
        let history_text_width = history.text_width(history_area.width, history_area.height);
        let max_offset = history.max_scroll_offset(history_text_width, history_area.height);
        if is_scroll_down {
            history.scroll_down(delta);
        } else {
            history.scroll_up(delta, max_offset);
        }
    }
    // Other regions (status bar, queued preview, input) are intentionally
    // ignored — the input widget handles its own scroll, and the others have
    // no scrollable content.
}

/// Route agent events to the task registry + status bar before they reach
/// history. Streaming events (ToolOutputDelta/ToolExit/ToolTimeout) are
/// consumed here and not pushed to history (history ignores them anyway).
pub(super) fn route_event(
    registry: &mut RunningTaskRegistry,
    statusbar: &mut StatusBarState,
    cost: &mut CostTracker,
    event: &AgentEvent,
) {
    match event {
        AgentEvent::Start => {
            statusbar.reset_for_new_call();
        }
        AgentEvent::ToolCall { id, name, input } => {
            // LLM turn ended, tool execution begins. Reset the decode
            // counter so it doesn't linger at the previous turn's value
            // throughout the entire tool execution phase.
            statusbar.on_tool_call_phase();
            if name == "bash" {
                let cmd = input.get("command").and_then(|v| v.as_str()).unwrap_or("");
                // `timeout` is bash's foreground wait budget in seconds: when
                // it elapses the command moves to the background (unless the
                // call asked for `kill_on_timeout`). Resolve and clamp it
                // exactly like `BashTool` does so the popup shows the budget
                // the tool actually applied. Legacy `expected_timeout_sec`
                // arguments are ignored, same as on the tool side.
                let wait = input
                    .get("timeout")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(DEFAULT_TIMEOUT)
                    .clamp(MIN_TIMEOUT, MAX_TIMEOUT);
                registry.on_tool_call(id, name, cmd, wait);
            }
        }
        AgentEvent::ToolOutputDelta { id, stream, text } => {
            registry.on_output_delta(id, *stream, text);
        }
        AgentEvent::ToolExit { id, code } => {
            registry.on_exit(id, *code);
        }
        AgentEvent::ToolTimeout { id } => {
            registry.on_timeout(id);
        }
        AgentEvent::ToolResult { id, result } => {
            registry.on_result(id, result.is_error);
        }
        AgentEvent::ToolRetry { .. } => {}
        // The retry is surfaced through a history separator; the status bar
        // needs no extra state (which would raise "when do we clear it?").
        AgentEvent::ProviderRetry { .. } => {}
        // Turn-end events finalize any still-running tasks. This is a
        // defense-in-depth cleanup: in the happy path each ToolCall gets a
        // matching ToolExit before Done arrives. But ToolExit can be missed
        // when (a) the bash tool early-returns on a blocked/parse/spawn
        // error without emitting ToolEvent::Exit, (b) the user cancels
        // mid-tool and the call_stream future is dropped, or (c) the
        // forwarder task silently drops the event on a full/closed channel.
        // Without this cleanup the status-bar timer would tick forever.
        AgentEvent::Done { .. } | AgentEvent::Cancelled | AgentEvent::Error(_) => {
            registry.abort_all_running();
        }
        AgentEvent::Usage { model, usage } => {
            // 上下文占用口径：Anthropic 原生通道的 `input_tokens` 不含缓存命中，
            // 必须用派生值；OpenAI 系两者相等。`statusbar` 内部对 input 取 max，
            // 因此 Anthropic 后续那条 `input_tokens == 0` 的 message_delta 不会闪回 0。
            statusbar.set_token_target(
                usage.prompt_total_tokens() as u64,
                usage.output_tokens as u64,
            );
            cost.record(model, usage);
        }
        AgentEvent::EstimatedPrefill(n) => {
            statusbar.set_prefill_estimate(*n as u64);
        }
        AgentEvent::AssistantText(text) => {
            statusbar.estimate_decode_tokens(text);
        }
        AgentEvent::DecodeDelta(text) => {
            statusbar.estimate_decode_tokens(text);
        }
        AgentEvent::AutoCompacting {
            old_msg_count,
            new_msg_count,
        } => {
            tracing::info!(
                old_msg_count,
                new_msg_count,
                "auto-compact: session compressed"
            );
        }
        // 推理遥测单独成仪表面板,不改状态栏的既有口径。
        AgentEvent::InferenceCallStarted { .. }
        | AgentEvent::InferenceCallCompleted { .. }
        | AgentEvent::ToolCallTiming { .. } => {}
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventKind;

    fn key_with_kind(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(code, modifiers, kind)
    }

    #[test]
    fn decide_exit_key_ignores_ctrl_c_release_between_presses() {
        let press = key_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        let release = key_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        );
        let mut pending_quit = false;

        assert_eq!(
            decide_exit_key(press, &mut pending_quit),
            ExitKeyVerdict::ArmConfirm
        );
        assert!(pending_quit, "the first press arms the confirm state");

        assert_eq!(
            decide_exit_key(release, &mut pending_quit),
            ExitKeyVerdict::PassThrough,
            "the Windows key-up event must not count as a second press"
        );
        assert!(pending_quit, "a release event must not clear pending_quit");

        assert_eq!(
            decide_exit_key(press, &mut pending_quit),
            ExitKeyVerdict::Quit
        );
    }

    #[test]
    fn decide_exit_key_ignores_ctrl_q_release() {
        // Ctrl+Q quits unconditionally on press; its Windows key-up must not.
        let release = key_with_kind(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        );
        let mut pending_quit = false;
        assert_eq!(
            decide_exit_key(release, &mut pending_quit),
            ExitKeyVerdict::PassThrough
        );
        assert!(!pending_quit);
    }

    #[test]
    fn decide_exit_key_ignores_regular_key_release() {
        let release = key_with_kind(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        let mut pending_quit = true;
        assert_eq!(
            decide_exit_key(release, &mut pending_quit),
            ExitKeyVerdict::PassThrough
        );
        assert!(
            pending_quit,
            "a regular release event must not clear pending_quit"
        );
    }

    fn frame_for_keys() -> FramePlan {
        FramePlan {
            area: ratatui::layout::Rect::new(0, 0, 80, 24),
            layout: LayoutInfo {
                chunks: vec![ratatui::layout::Rect::new(0, 0, 80, 20)],
            },
            history_width: 80,
            history_height: 20,
            input_width: 80,
            history_text_width: 80,
            max_scroll_offset: 0,
            queued_lines: Vec::new(),
        }
    }

    #[test]
    fn handle_key_ignores_character_release_and_keeps_pending_quit() {
        let (mut app, _handles) = super::super::tests::test_tui_app();
        app.loop_bk.pending_quit = true;
        let release = key_with_kind(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );

        let outcome = app.handle_key(release, &frame_for_keys());

        assert_eq!(outcome, KeyOutcome::None);
        assert!(
            app.loop_bk.pending_quit,
            "release must not clear pending_quit"
        );
        assert_eq!(
            app.main_input.buffer, "",
            "release must not insert duplicate text"
        );
    }

    #[test]
    fn handle_key_intercepts_ignores_release_events() {
        let (mut app, _handles) = super::super::tests::test_tui_app();
        let release = key_with_kind(
            KeyCode::Char('p'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        );

        let consumed = app.handle_key_intercepts(release, &frame_for_keys());

        assert!(!consumed, "a release event must not be consumed");
        assert!(
            matches!(app.popups.runtime_popup, RuntimePopup::None),
            "a release of Ctrl+P must not open the runtime popup"
        );
    }
}
