use super::*;

/// 把 runtime 的转录项映射成既有 `HistoryCell`，复用现成的渲染与折行。
///
/// 刻意不把旁支 item 转成 `AgentEvent` 再喂 `TurnLog`:那条路径会写父会话的
/// 落盘与用量，而旁支一个字节都不该进父文件。
pub(crate) fn side_items_to_cells(
    items: &[std::sync::Arc<yi_agent_runtime::side_conversation::SideItem>],
) -> Vec<HistoryCell> {
    use yi_agent_runtime::side_conversation::SideItemContent;
    let mut cells = Vec::with_capacity(items.len());
    for item in items {
        match &item.content {
            SideItemContent::UserMessage { text } => {
                cells.push(HistoryCell::UserMessage { text: text.clone() });
            }
            SideItemContent::AgentMessage { text } => {
                cells.push(HistoryCell::AssistantMessage {
                    markdown: text.clone(),
                });
            }
            SideItemContent::Thinking { text, .. } => {
                cells.push(HistoryCell::Reasoning {
                    text: text.clone(),
                    expanded: false,
                });
            }
            SideItemContent::ToolCall {
                call_id,
                name,
                input,
                result,
                status,
                ..
            } => {
                let state = match status {
                    yi_agent_runtime::side_conversation::SideToolStatus::Running => {
                        crate::tui::cell::CallState::Running
                    }
                    yi_agent_runtime::side_conversation::SideToolStatus::Completed => {
                        crate::tui::cell::CallState::Success
                    }
                    yi_agent_runtime::side_conversation::SideToolStatus::Failed => {
                        crate::tui::cell::CallState::Failed
                    }
                };
                cells.push(HistoryCell::ToolCall {
                    id: call_id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                    state,
                    expanded: false,
                });
                if let Some(result) = result {
                    cells.push(HistoryCell::ToolResult {
                        id: call_id.clone(),
                        result_text: result.clone(),
                        is_error: matches!(
                            status,
                            yi_agent_runtime::side_conversation::SideToolStatus::Failed
                        ),
                        expanded: false,
                    });
                }
            }
            SideItemContent::Notice { text } => {
                cells.push(HistoryCell::Separator {
                    label: Some(text.clone()),
                });
            }
        }
    }
    cells
}
pub(crate) fn intercept_side_command(
    key: KeyEvent,
    input: &mut InputLine,
    history: &mut HistoryState,
    history_width: u16,
    channels: &TuiChannels,
    side: &mut SideSession,
    side_capable: bool,
) -> bool {
    if key.code != KeyCode::Enter || !key.modifiers.is_empty() {
        return false;
    }
    let text = input.buffer.clone();
    let trimmed = text.trim();
    let Some(name) = side_command_name(trimmed) else {
        return false;
    };
    // 命中旁支命令就由这里负责到底:即使分类失败（例如 `/back 参数`）
    // 也不能落回「未知命令」或当成普通消息发给模型。
    input.clear();
    match crate::tui::side::classify_conversation_input(trimmed, false) {
        Ok(crate::tui::side::RoutedInput::Side(command)) => {
            execute_side_command_in_main(
                command,
                history,
                history_width,
                side,
                channels,
                side_capable,
            );
        }
        Ok(crate::tui::side::RoutedInput::Main(_)) => {
            unreachable!("side_command_name 已确认 {name} 是旁支命令,分类器不能再判成主会话")
        }
        Err(error) => {
            history.push(
                HistoryCell::Separator {
                    label: Some(error.message),
                },
                history_width,
            );
        }
    }
    true
}

/// 输入行的首 token 是否是一个旁支命令;是则返回命令名。
///
/// 只认完整 token:`/sidebar` 不是 `/side`。
pub(crate) fn side_command_name(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('/')?;
    let name_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..name_end];
    matches!(
        name,
        crate::tui::side::SIDE_COMMAND
            | crate::tui::side::SIDE_ALIAS
            | crate::tui::side::BACK_COMMAND
            | crate::tui::side::SIDE_CLOSE_COMMAND
    )
    .then_some(name)
}

/// 在主视图（含父审批的命令模式）里执行一条旁支命令。
///
/// 主视图里的语义（spec §4.1）:
///
/// - `/side`、`/btw` 打开/切到旁支;没有旁支能力时明确提示,不静默吞掉。
/// - `/back` 是空操作:已经在主会话了,但要给出提示,否则像是命令没生效。
/// - `/side-close` 关闭后台旁支;**没有旁支时幂等成功**,不报错。
pub(crate) fn execute_side_command_in_main(
    command: crate::tui::side::SideInput,
    history: &mut HistoryState,
    history_width: u16,
    side: &mut SideSession,
    channels: &TuiChannels,
    side_capable: bool,
) -> KeyOutcome {
    use crate::tui::side::SideInput;

    let notice = |history: &mut HistoryState, label: String| {
        history.push(HistoryCell::Separator { label: Some(label) }, history_width);
    };

    if !side_capable {
        // 没有能力时所有旁支命令都只能提示,不能假装执行成功。
        notice(history, "本次会话未启用旁支（/side 不可用）".to_string());
        return KeyOutcome::None;
    }
    if channels.side.is_none() {
        notice(history, "本次会话未启用旁支（/side 不可用）".to_string());
        return KeyOutcome::None;
    }

    match command {
        SideInput::Open { question } => {
            // 首次进入才分配 entry：重复 `/side` 是「定位当前环境」，沿用
            // 同一个 entry，于是迟到的重复首问不会被当成新的进入。
            //
            // 发送失败时必须把「本次首次分配」的 entry 回滚：否则这个 entry
            // 指向一次从未送达的进入，用户重试时会沿用它，driver 那边却根本
            // 没有这次进入的记录。
            let first_entry = side.entry_id.is_none();
            let entry_id = side
                .entry_id
                .clone()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            side.entry_id = Some(entry_id.clone());
            match send_side_command(
                channels,
                crate::side_driver::SideDriverCommand::Open {
                    entry_id,
                    request_id: uuid::Uuid::new_v4().to_string(),
                    question,
                },
                SideOperation::Open,
            ) {
                Ok(()) => {
                    // 已经把旁支建出来了就先把视图切回去,别等 driver 回帧:
                    // 已有旁支时 driver 走幂等路径,只补一帧 `SideStatus`,而那个帧
                    // 更新状态但不切视图（否则后台流式输出会把正在看主会话的人拽走）。
                    // 用户显式敲 `/side` 才是「我要看旁支」的信号,必须当场生效。
                    //
                    // 只在发送成功后才切：失败时用户仍在主视图,那里才看得见
                    // 上面那条失败提示；先切进旁支再漏掉提示等于把失败藏起来。
                    if let Some(view) = side.active_side()
                        && view.is_live()
                    {
                        let (side_id, generation) = (view.side_id.clone(), view.generation);
                        side.views.open(side_id, generation);
                    }
                }
                Err(message) => {
                    if first_entry {
                        side.entry_id = None;
                    }
                    notice(history, message);
                }
            }
        }
        SideInput::Back => {
            notice(history, "已经在主会话了，无需 /back".to_string());
        }
        SideInput::Close => match side.active_side() {
            None => notice(history, "当前没有旁问".to_string()),
            Some(view) if !view.is_live() => {
                let text = view
                    .closed
                    .map(crate::tui::side::close_reason_text)
                    .unwrap_or_else(|| "旁问已关闭".to_string());
                notice(history, text);
            }
            Some(view) => {
                // 主视图里的 `/side-close` 与旁支里的 `/back` 是同一个动作：
                // 退出并销毁本次环境（spec §4.3）。它不切换视图（本来就在主
                // 视图），所以失败只能在主视图里说出来。
                //
                // 目标取自当前视图而不是重新猜：一次迟到的退出不能落到用户
                // 之后重新进入建出来的那一套上。
                let target = ConversationTarget::Side {
                    side_id: view.side_id.clone(),
                    generation: view.generation,
                };
                match send_side_command(
                    channels,
                    crate::side_driver::SideDriverCommand::Leave {
                        entry_id: side.entry_id.clone().unwrap_or_default(),
                    },
                    SideOperation::Close,
                ) {
                    Ok(()) => {
                        // 重新受理了退出：上一次「未送达」已经不适用，现在的
                        // 状态是「正在退出」。只清同目标、同操作的提示，免得
                        // 顺手擦掉别的。
                        side.clear_main_operation_notice(Some(SideOperation::Close), &target);
                        // 本地状态立刻清掉：正文、草稿、用量都属于被销毁的
                        // 环境，留着只会让下次进入看见上一段的残留。
                        side.entry_id = None;
                        side.usage = Default::default();
                        side.pending_request = None;
                        side.active_turn_id = None;
                        notice(history, "正在退出旁问…".to_string())
                    }
                    Err(message) => {
                        side.main_notice = Some((SideOperation::Close, target, message))
                    }
                }
            }
        },
        // 分类器在主视图里不会产出这些变体。
        SideInput::Submit(_) | SideInput::LocalCommand(_) => {}
    }
    KeyOutcome::None
}

/// 旁支视图里的按键裁决。
///
/// 旁支**绝不**经过主视图的 `pending_permission` 分支:父会话的审批必须 `back`
/// 回去才能处理,在旁支里按 Enter 不能替父做决定。这也是把旁支按键单独抽出来
/// 的原因——它不是「主视图按键的一个分支」,而是一条独立的、只读的路。
/// Paste into the **visible** side input.
///
/// Deliberately unlike the parent's `handle_paste`: no runtime-popup check and
/// no pending-permission check. Both belong to the parent view — a parent's
/// approval must not swallow bytes the user is typing into a side draft, and
/// the side has no approval UI to be protected from. Paste only edits the
/// draft; it never executes anything, so a pasted `/back` still needs Enter.
pub(crate) fn handle_side_paste(
    text: String,
    side: &mut SideSession,
    popup: &mut Option<CommandPopup>,
) {
    side.input.insert_str(&text);
    sync_popup(popup, &side.input.buffer, PopupScope::Side, false);
}

/// 是否是一条「管理命令」（主会话的斜杠命令）。
///
/// 判据是**命令目录**而不是硬编码名单:主会话新增一条 `/foo` 时,旁支自动
/// 把它当管理命令拒绝,而不需要有人记得来这里补一行。
pub(crate) fn is_management_command(text: &str) -> bool {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix('/') else {
        return false;
    };
    let name = rest.split_whitespace().next().unwrap_or("");
    // `/help`、`/cost`、`/config` 同时存在于主目录与旁支本地命令里。它在这里
    // 的语义是**旁支只读版本**（不读父费用、不改配置），所以必须先排除，
    // 否则判定函数会说「这是管理命令」而分类器说「这是本地命令」——两处规则
    // 一旦分歧，改哪一边都只是在赌当前的匹配顺序。
    if crate::tui::side::SIDE_LOCAL_COMMANDS.contains(&name) {
        return false;
    }
    // `/quit`、`/q` 也是主目录成员，但它们在旁支里是**应用退出**（spec §6.2
    // 明确例外），归退出分支处理，不能被这条拒绝规则先拦下来。
    if is_exit_command(text) {
        return false;
    }
    !name.is_empty() && SlashCommand::from_name(name).is_some()
}

/// 管理命令在旁支里的拒绝文案。
pub(crate) fn management_command_rejection(text: &str) -> String {
    let name = text
        .trim()
        .trim_start_matches('/')
        .split_whitespace()
        .next()
        .unwrap_or("");
    format!("旁支只读：/{name} 只能在主会话使用（输入已保留）")
}

/// 是否为应用退出命令（`/quit`、`/q`）。
///
/// 主视图与旁支共用这一条：两处各写一份 `matches!` 迟早会出现「主视图能退出、
/// 旁支把 `/q` 当成提问」的分歧。退出的承受者是整个应用，与当前可见哪个视图
/// 无关。
pub(crate) fn is_exit_command(text: &str) -> bool {
    let trimmed = text.trim();
    if !trimmed.starts_with('/') {
        return false;
    }
    matches!(
        trimmed
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or(""),
        "quit" | "q"
    )
}

/// 状态栏里该显示的旁支段。
///
/// 规则只有一条：**错误优先于身份**。用户此刻需要知道的是「刚才那一下为什么
/// 没生效」，而不是「你在旁支里」。所以有通知时完整文本换成通知，但窄屏必留
/// 段仍是「旁问 · /back」——错误再重要，也不能让人不知道自己在哪、怎么出去。
///
/// 主视图只显示后台操作失败（spec §6.2）：旁支正文和身份都不进父视图，
/// 否则用户会以为自己在旁支里。
pub(crate) fn side_status_label(
    in_side: bool,
    parent: SideParentState,
    side: &SideSession,
) -> Option<SideStatusLabel> {
    let notice = side
        .notice
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    if in_side {
        // 错误优先：用户此刻要知道的是「刚才那一下为什么没生效」。
        let extra = match notice {
            Some(notice) => notice.to_string(),
            None => side_parent_state_text(parent),
        };
        return Some(SideStatusLabel::side(Some(&extra)));
    }
    // 回到主视图后，后台关闭失败仍然要能看到；旁支身份则不再显示。
    side.main_operation_notice()
        .map(|notice| SideStatusLabel::main(&notice))
}

/// 主会话此刻的状态，从旁支角度看。
///
/// 「等待审批」必须先于「运行中」判断：卡在审批上的父会话在技术上仍在运行，
/// 但对用户来说它是**停住了**，只说「运行中」会让人以为不用管。
#[derive(Debug, Clone, Copy)]
pub(crate) struct SideParentState {
    pub(crate) running: bool,
    pub(crate) awaiting_approval: bool,
}

/// 旁支里父会话状态的短文案。
///
/// 这三个词现在是旁支身份的唯一措辞来源（原来的转录首行 header 已删除，
/// 因为它遮住旁支第一条正文）。父会话的审批**详情**只能回父视图看，
/// 这里只允许一句状态（spec §7）。
pub(crate) fn side_parent_state_text(parent: SideParentState) -> String {
    if parent.awaiting_approval {
        "父会话等待审批".to_string()
    } else if parent.running {
        "父会话运行中".to_string()
    } else {
        "父会话空闲".to_string()
    }
}

/// 当前可见旁支的目标身份（`None` = 主视图或还没有旁支）。
///
/// 每次发命令前现算，不从别处缓存：视图切换发生在同一帧内，缓存下来的目标
/// 会让一次关闭/停止打到刚被替换掉的旧旁支上。
pub(crate) fn visible_side_target(side: &SideSession) -> Option<ConversationTarget> {
    side.active_side().map(|view| ConversationTarget::Side {
        side_id: view.side_id.clone(),
        generation: view.generation,
    })
}

/// 把一条旁支命令投出去，失败时**当场**说清是哪一步、为什么。
///
/// 旧写法一律 `let _ = try_send(...)`：通道满（容量小、用户连按）或调度已经
/// 退出时，命令静默消失，用户看到的只是「按了没反应」。`Full` 与 `Closed`
/// 的区别必须保留——前者可以重试，后者这一会话已经没有旁支能力了。
pub(crate) fn send_side_command(
    channels: &TuiChannels,
    command: crate::side_driver::SideDriverCommand,
    operation: SideOperation,
) -> Result<(), String> {
    let Some(commands) = channels.side.as_ref() else {
        return Err(format!("{}：本次会话没有旁问能力", operation.label()));
    };
    match commands.try_send(command) {
        Ok(()) => Ok(()),
        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => Err(format!(
            "{}：后台正忙，命令未送达，请稍后重试",
            operation.label()
        )),
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
            Err(format!("{}：旁问后台已退出，请重开旁问", operation.label()))
        }
    }
}

/// Submit whatever is in the visible side input, and put the text back when the
/// input is refused.
///
/// `take_submitted()` consumes the buffer, so every refusal path must restore
/// it. Otherwise a rejected management command (`/clear`) or a refused nested
/// `/side` silently deletes what the user typed — the spec's rule is "拒绝不清稿".
/// Local navigation is the exception: `text` is not restored after `/back` or
/// `/side-close`, because the command has been consumed and re-entering a side
/// must not leave a stale command sitting in the draft to be executed again.
pub(crate) fn submit_side_draft(side: &mut SideSession, channels: &TuiChannels) -> KeyOutcome {
    // 运行中回车:不取走草稿、不提交。`SideManager` 只允许一轮在跑,此时把问题
    // 发出去只会收到 `turn_in_progress` 并被静默丢弃——用户看到的是「按了回车,
    // 我打的字没了,也没有回答」。保留原稿并明确告诉他等这一轮结束(或按 Esc 停)。
    //
    // 这个判断必须在 `take_submitted()` **之前**:取走再放回是两条路径,而
    // 「取走但没放回」的 bug 已经出现过——直接不取最稳。
    if side.side_running() {
        side.notice = Some("旁问正在回答，请等待本轮结束或按 Esc 停止".to_string());
        return KeyOutcome::None;
    }
    let text = side.input.take_submitted();
    if text.trim().is_empty() {
        return KeyOutcome::None;
    }
    // 退出命令必须在旁支分类**之前**处理。分类器只认旁支自己的三五个命令，
    // 其余一律当问题——于是旁支里的 `/q` 会被当成一句话发给模型，而主视图里
    // 同样的输入是退出（spec §6.2：/q、/quit 在旁问中也不能被当问题发送）。
    if is_exit_command(&text) {
        return KeyOutcome::Quit;
    }
    match classify_conversation_input(&text, true) {
        Ok(RoutedInput::Side(SideInput::Back)) | Ok(RoutedInput::Side(SideInput::Close)) => {
            // `/back` 与 `/side-close` 是同一个动作：退出并销毁本次环境
            // （spec §4.3）。都先发 Leave 再切视图，失败提示落在切换后可见的
            // 位置——写进 `side.notice` 不行，那一刻用户已经在主视图，旁支
            // 状态行不再渲染。
            let delivered = leave_side_session(side, channels);
            if !delivered {
                // 不能假报已关闭：本地返回仍然成立，但后台环境可能还在。
                side.main_notice = Some((
                    SideOperation::Close,
                    ConversationTarget::Main,
                    "已返回主视图，但旁问退出未送达（可再试）".to_string(),
                ));
            }
            KeyOutcome::None
        }
        Ok(RoutedInput::Side(SideInput::Submit(body))) => {
            // 分类器把所有「旁支不认识的 `/xxx`」也归到 Submit——它分不清那是
            // 一句话还是被误用的管理命令。这一步必须自己判（spec W12）：
            // `/clear`、`/model` 之类在旁支里**拒绝并保留原稿**，既不能执行
            // （会改父会话），也不能当问题发给模型（模型会认真回答一个跟旁问
            // 无关的斜杠串，同时用户以为命令生效了）。
            if matches!(body.trim_start().strip_prefix('/'), Some(rest) if !rest.trim().is_empty())
                && is_management_command(&body)
            {
                restore_rejected_side_draft(side, &text);
                side.notice = Some(management_command_rejection(&body));
                return KeyOutcome::None;
            }
            submit_side_question(side, channels, body);
            KeyOutcome::None
        }
        Ok(RoutedInput::Side(SideInput::LocalCommand(name))) => {
            side.notice = Some(side_local_command_text(side, &name));
            KeyOutcome::None
        }
        Ok(RoutedInput::Side(SideInput::Open { .. })) => {
            restore_rejected_side_draft(side, &text);
            side.notice = Some("已经在旁支里了，不能再开一个旁支".to_string());
            KeyOutcome::None
        }
        Ok(RoutedInput::Main(_)) => {
            // 分类器在旁支内不会返回 Main;真发生了说明规则被改坏了。
            restore_rejected_side_draft(side, &text);
            side.notice = Some("旁支里只能提问或使用 /back、/side-close".to_string());
            KeyOutcome::None
        }
        Err(error) => {
            restore_rejected_side_draft(side, &text);
            side.notice = Some(error.message);
            KeyOutcome::None
        }
    }
}

/// 退出本次旁支：发 `Leave`、立刻清掉本地可见状态。
///
/// 本地状态**不等**资源排空就清（spec §4.3「本地界面立即离开，关闭输入与旧
/// 环境的提交通路」）：留着正文等一个最多 5 秒的 join，用户会以为返回没生效。
/// 页面已经回到主视图，旧正文再也无法被读到。
pub(crate) fn leave_side_session(side: &mut SideSession, channels: &TuiChannels) -> bool {
    let Some(entry_id) = side.entry_id.take() else {
        // 没有 entry 说明本次进入在 TUI 侧已经结束；仍是幂等成功。
        side.views.back();
        return true;
    };
    let delivered = match channels.side.as_ref() {
        Some(commands) => commands
            .try_send(crate::side_driver::SideDriverCommand::Leave { entry_id })
            .is_ok(),
        None => false,
    };
    side.views.back();
    // 本次进入的转录、草稿、用量、在途请求都属于被销毁的环境（spec §4.4
    // 不恢复旧问答/草稿/用量/pending 首问）。
    side.history.clear();
    side.input.clear();
    side.usage = Default::default();
    side.pending_request = None;
    side.active_turn_id = None;
    side.notice = None;
    delivered
}

/// 被拒的提交要把原文还给用户。
///
/// 只在输入行仍是空的时候写回：如果用户在等待期间已经开始敲新东西，覆盖它
/// 等于把新稿丢掉。不承诺找回用户自己手动改掉的旧文字。
pub(crate) fn restore_rejected_side_draft(side: &mut SideSession, text: &str) {
    if side.input.buffer.is_empty() {
        side.input.insert_str(text);
    }
}

/// 旁支本地命令（`/cost`、`/config`、`/help`）的输出文案。
pub(crate) fn side_local_command_text(side: &SideSession, name: &str) -> String {
    match name {
        "cost" => format_side_usage(side),
        "config" => "旁支继承父会话的模型与推理档；只读，不能改配置".to_string(),
        _ => {
            // 能力集合取自调度侧的同一份策略,不在 UI 里另写一份:两处各写一份,
            // 总有一天帮助里说能用的工具其实被拒。
            let tools = crate::side_driver::allowed_side_tools();
            let capability = if tools.is_empty() {
                "旁支不调用任何工具,只基于进入时的对话快照回答".to_string()
            } else {
                format!("旁支可用工具：{}", tools.join("、"))
            };
            format!("/back 返回主会话，/side-close 关闭旁支。{capability}")
        }
    }
}

pub(crate) fn handle_side_key(
    key: KeyEvent,
    side: &mut SideSession,
    channels: &TuiChannels,
    popup: &mut Option<CommandPopup>,
    input_width: u16,
    history_width: u16,
    history_height: u16,
) -> KeyOutcome {
    // Windows delivers a `KeyEventKind::Release` after every `Press`. The main
    // loop already drops releases, but `handle_side_key` is `pub(crate)` and
    // reachable directly; a release carries no new intent and must not type
    // its character twice.
    if key.kind == crossterm::event::KeyEventKind::Release {
        return KeyOutcome::None;
    }
    // 补全弹窗只吃自己那几个键。它读写的是**可见的**旁支输入行：候选按这一行
    // 过滤，Tab 也写回这一行——显示的候选和真正会提交的正文因此不可能分叉
    // （spec §6.1「不能显示候选却由另一套输入分支忽略」）。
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
                // Tab 只补全文本，绝不提交：补全与执行是两个明确动作。
                if let Some(p) = popup.as_ref()
                    && let Some(completion) = p.selected()
                {
                    side.input.set_text(completion.insertion());
                }
                *popup = None;
                return KeyOutcome::None;
            }
            KeyCode::Esc => {
                // Esc 先关补全（退出优先级），不停止旁支轮次。
                *popup = None;
                return KeyOutcome::None;
            }
            KeyCode::Enter => {
                // 确认候选 = 把候选文本写进输入行，然后走与手打完全相同的提交
                // 路径。这样「补全后回车」绝不会长成第三种语义。
                if let Some(p) = popup.as_ref()
                    && let Some(completion) = p.selected()
                {
                    side.input.set_text(completion.insertion());
                }
                *popup = None;
                return submit_side_draft(side, channels);
            }
            _ => {}
        }
    } else if key.code == KeyCode::Tab {
        // 没有候选时 Tab 不该被当成正文插进草稿。
        return KeyOutcome::None;
    }

    // 应用级退出在任何视图都必须可达,且不被字符输入吞掉。
    match key.code {
        KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            return KeyOutcome::Quit;
        }
        KeyCode::Esc => {
            // Esc 只停**当前可见**的旁支轮次,不退出、不碰父会话。
            //
            // 判定统一走 `visible_stop_target`:旁支空闲时它返回 `None`,
            // 也就是「什么也不做」。这条规则只写一遍,免得按键层与退出层
            // 各自实现一套、慢慢长出分歧。
            let active = match &side.active_side() {
                Some(view) => crate::tui::side::ConversationTarget::Side {
                    side_id: view.side_id.clone(),
                    generation: view.generation,
                },
                None => crate::tui::side::ConversationTarget::Main,
            };
            if let Some(crate::tui::side::ConversationTarget::Side { .. }) =
                crate::tui::side::visible_stop_target(&active, false, side.side_running())
            {
                // 停止失败同样必须可见：用户按了 Esc 却什么都没发生，比直接
                // 报错更糟——他会以为轮次还在跑。
                //
                // `None` 轮次同理：视图说在跑、本地还没拿到 turn id 时，
                // 静默跳过等于假装停下。宁可说一句「还在启动」。
                match side.active_turn_id.clone() {
                    Some(turn_id) => {
                        if let Err(message) = send_side_command(
                            channels,
                            crate::side_driver::SideDriverCommand::Interrupt {
                                expected_target: active.clone(),
                                turn_id,
                            },
                            SideOperation::Interrupt,
                        ) {
                            side.notice = Some(message);
                        }
                    }
                    None => side.notice = Some("旁支正在启动，请稍候再停止".to_string()),
                }
            }
            return KeyOutcome::None;
        }
        _ => {}
    }

    match key.code {
        KeyCode::Up if key.modifiers == KeyModifiers::SHIFT => {
            side.history.select_up();
            return KeyOutcome::None;
        }
        KeyCode::Down if key.modifiers == KeyModifiers::SHIFT => {
            side.history.select_down();
            return KeyOutcome::None;
        }
        KeyCode::Char('o') if key.modifiers == KeyModifiers::CONTROL => {
            side.history.toggle_fold_selected();
            return KeyOutcome::None;
        }
        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
            // 滚动上界按**当前帧**的历史区真实宽高算：写死 80×24 会让宽/矮
            // 终端上的上界偏小（滚不到顶）或偏大（滚出空白行）。
            let text_width = side.history.text_width(history_width, history_height);
            let max = side.history.max_scroll_offset(text_width, history_height);
            side.history.scroll_up(10, max);
            return KeyOutcome::None;
        }
        KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => {
            side.history.scroll_down(10);
            return KeyOutcome::None;
        }
        _ => {}
    }

    // Unmodified Up/Down move the cursor across the side input's visual rows
    // first; only when the cursor is already on the top/bottom row do they fall
    // through to `side.input.handle_key` (which walks the side history). Keeping
    // this as a small guarded match (not bare `if`s inside the arms above) is
    // what `avoid clippy::collapsible_match` wants while preserving the
    // fall-through.
    if key.modifiers.is_empty() {
        let moved = match key.code {
            KeyCode::Up => side.input.move_up_visual(input_width, INPUT_PREFIX_WIDTH),
            KeyCode::Down => side.input.move_down_visual(input_width, INPUT_PREFIX_WIDTH),
            _ => false,
        };
        if moved {
            return KeyOutcome::None;
        }
    }

    match side.input.handle_key(key) {
        InputAction::Submit => submit_side_draft(side, channels),
        InputAction::Consumed | InputAction::NotHandled => KeyOutcome::None,
    }
}

/// 审批模式路由的结果。
pub(crate) enum ApprovalRoute {
    /// 这一键已被审批/命令逻辑消费。
    Handled(KeyOutcome),
    /// 交给后续的常规按键处理（例如滚动、Ctrl+C）。
    PassThrough,
}

/// 父审批提示显示时的一层按键前置路由。
///
/// 顺序是硬约束（设计 §10.3）：
///
/// 1. 应用级退出（Ctrl+Q）在任何模式下都可达；
/// 2. `/` 从裁决模式进入命令模式，并保存当前草稿；
/// 3. 命令模式下的 Enter 只执行命令，**永不**发裁决；
/// 4. Esc 在命令模式里只退出命令模式并恢复草稿；
/// 5. 其余键仍交给原有裁决逻辑（数字/Enter 批准）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn route_parent_approval_key(
    key: KeyEvent,
    mode: &mut crate::tui::side::ApprovalInputMode,
    saved_draft: &mut Option<String>,
    input: &mut InputLine,
    history: &mut HistoryState,
    history_width: u16,
    side: &mut SideSession,
    channels: &TuiChannels,
    side_capable: bool,
) -> ApprovalRoute {
    use crate::tui::side::{ApprovalInputMode, ApprovalKeyAction, route_approval_key};

    match route_approval_key(key, mode) {
        ApprovalKeyAction::ApplicationExit => ApprovalRoute::Handled(KeyOutcome::Quit),
        ApprovalKeyAction::EnterCommandMode => {
            *saved_draft = Some(input.buffer.clone());
            input.clear();
            ApprovalRoute::Handled(KeyOutcome::None)
        }
        ApprovalKeyAction::ExitCommandMode => {
            input.clear();
            if let Some(draft) = saved_draft.take() {
                input.insert_str(&draft);
            }
            ApprovalRoute::Handled(KeyOutcome::None)
        }
        ApprovalKeyAction::EditCommand(key) => {
            if key.code == KeyCode::Enter {
                let text = input.take_submitted();
                let outcome = exec_approval_command(
                    text,
                    input,
                    history,
                    history_width,
                    side,
                    channels,
                    side_capable,
                );
                match outcome {
                    ApprovalCommandOutcome::Executed(KeyOutcome::Quit) => {
                        return ApprovalRoute::Handled(KeyOutcome::Quit);
                    }
                    ApprovalCommandOutcome::Executed(_) => {
                        // 执行完一条命令就回到裁决模式:用户敲命令是为了「办一件事」,
                        // 不是为了离开审批。继续停在命令模式下,下一次回车会又一次
                        // 被当成命令,而用户以为自己在裁决——两者混淆比多按一次 `/` 危险得多。
                        // 进入命令模式时保存的原草稿也要还回去,否则草稿被命令顶掉。
                        *mode = ApprovalInputMode::Decision;
                        input.clear();
                        if let Some(draft) = saved_draft.take() {
                            input.insert_str(&draft);
                        }
                        return ApprovalRoute::Handled(KeyOutcome::None);
                    }
                    ApprovalCommandOutcome::Rejected => {
                        // 被拒的命令仍留在输入行（用户改一改就能重试）。这里**不能**
                        // 退回裁决模式、清输入或恢复规范草稿：那样用户刚敲的命令
                        // 会被清掉，而他仍以为自己在命令模式里改它。
                        return ApprovalRoute::Handled(KeyOutcome::None);
                    }
                }
            }
            // 命令模式下的普通编辑键：只改输入行，不碰裁决。
            let _ = input.handle_key(key);
            ApprovalRoute::Handled(KeyOutcome::None)
        }
        ApprovalKeyAction::DecisionKey(_) if *mode == ApprovalInputMode::Command => {
            // 理论上不可达（Command 分支已在上方返回），保守起见仍然消费掉。
            ApprovalRoute::Handled(KeyOutcome::None)
        }
        ApprovalKeyAction::DecisionKey(_) => ApprovalRoute::PassThrough,
    }
}

/// 父审批态「命令模式」里执行一条命令的结果。
///
/// 为什么要区分「执行了」和「被拒」：两者都要写历史，但对输入行与模式的
/// 后果相反。执行掉的命令该退出命令模式并还回裁决草稿；被拒的命令必须把
/// 原文留在输入行并停在命令模式，用户才能就地改它。
pub(crate) enum ApprovalCommandOutcome {
    /// 白名单内的命令已执行（或给出执行结果）。
    Executed(KeyOutcome),
    /// 白名单外的命令被拒绝；原文已写回 `input`，历史里已有拒绝提示。
    Rejected,
}

/// 父审批态「命令模式」里执行一条命令。
///
/// 白名单刻意很小:只有 `/side`(`/btw`)、`/back`、`/side-close`、`/help`
/// 与 `/quit`（spec §10.2）。其余命令一律拒绝并**保留输入**——在审批提示
/// 上面执行 `/clear`、`/model` 之类的命令会让用户误以为对话框还能继续编辑，
/// 而且这些命令会在审批未决时改变父会话状态。
///
/// 本函数**不**触碰 `decision` 通道:命令永远不等于批准。
#[allow(clippy::too_many_arguments)]
pub(crate) fn exec_approval_command(
    text: String,
    input: &mut InputLine,
    history: &mut HistoryState,
    history_width: u16,
    side: &mut SideSession,
    channels: &TuiChannels,
    side_capable: bool,
) -> ApprovalCommandOutcome {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        // 空命令：按已执行处理（没有可拒绝的内容，也不该留下空行）。
        return ApprovalCommandOutcome::Executed(KeyOutcome::None);
    }
    let name = trimmed
        .trim_start_matches('/')
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();

    // 退出类：与主视图一致。
    if is_exit_command(trimmed) {
        return ApprovalCommandOutcome::Executed(KeyOutcome::Quit);
    }

    // 旁支命令在这里与主视图共用同一份执行逻辑:审批态不是另一套命令语义,
    // 只是「Enter 的默认含义」不同。共用可以保证 /back 在主视图与审批态里
    // 给出同一句话,而不是两处各写一份、慢慢长出分歧。
    if side_command_name(trimmed).is_some() {
        let outcome = match crate::tui::side::classify_conversation_input(trimmed, false) {
            Ok(crate::tui::side::RoutedInput::Side(command)) => execute_side_command_in_main(
                command,
                history,
                history_width,
                side,
                channels,
                side_capable,
            ),
            Ok(crate::tui::side::RoutedInput::Main(_)) => KeyOutcome::None,
            Err(error) => {
                history.push(
                    HistoryCell::Separator {
                        label: Some(error.message),
                    },
                    history_width,
                );
                KeyOutcome::None
            }
        };
        return ApprovalCommandOutcome::Executed(outcome);
    }

    if name == "help" {
        history.push(
            HistoryCell::Separator {
                label: Some(format!(
                    "审批中的命令（Enter 只执行命令，不会批准）：{}\n{}\n命令不会批准本请求",
                    approval_command_line(),
                    "其余命令请先裁决或 Esc 退出命令模式"
                )),
            },
            history_width,
        );
        return ApprovalCommandOutcome::Executed(KeyOutcome::None);
    }

    // 拒绝但保留原文：用户可能只是打错了，直接清空会让他重打一遍。
    input.insert_str(&text);
    history.push(
        HistoryCell::Separator {
            label: Some(format!(
                "/{name} 不能在审批中使用（只允许 {}）。这是命令，不会批准",
                approval_command_line()
            )),
        },
        history_width,
    );
    ApprovalCommandOutcome::Rejected
}

/// 审批命令模式的白名单文案。
///
/// 与 [`exec_approval_command`] 的分支必须同步:帮助里说能用的命令,
/// 一定是真的能用的。桌面端 `/help` 的旁问分组同源（spec §4.1 三端一致）。
pub(crate) fn approval_command_line() -> String {
    format!(
        "/{}（/{}）、/{}、/{}、/help、/quit",
        crate::tui::side::SIDE_COMMAND,
        crate::tui::side::SIDE_ALIAS,
        crate::tui::side::BACK_COMMAND,
        crate::tui::side::SIDE_CLOSE_COMMAND
    )
}

/// 把一个问题发给旁支。
///
/// 请求 id 在「第一次发送」时生成并记住;同一条草稿重试时复用同一个 id,
/// 这样 driver 侧的去重记录能把它认成同一次请求,而不是又跑一轮。
pub(crate) fn submit_side_question(
    side: &mut SideSession,
    channels: &TuiChannels,
    question: String,
) {
    let Some(commands) = channels.side.as_ref() else {
        side.notice = Some("本次会话未启用旁支".to_string());
        return;
    };
    let request_id = side
        .pending_request
        .as_ref()
        .filter(|(_, pending)| *pending == question)
        .map(|(id, _)| id.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    side.pending_request = Some((request_id.clone(), question.clone()));
    let Some(entry_id) = side.entry_id.clone() else {
        side.notice = Some("旁问尚未进入，请重新打开".to_string());
        return;
    };
    let command = crate::side_driver::SideDriverCommand::Submit {
        entry_id,
        request_id,
        text: question,
    };
    if commands.try_send(command).is_err() {
        side.notice = Some("旁支忙，问题未送达（请稍后重试）".to_string());
    }
}

/// 旁支用量的一行摘要。从零累计,不读父会话的费用。
pub(crate) fn format_side_usage(side: &SideSession) -> String {
    let total = side.usage.total;
    format!(
        "旁支用量：输入 {} · 输出 {} · 缓存读 {} · 缓存写 {}{}",
        total.input,
        total.output,
        total.cache_read,
        total.cache_creation,
        if side.usage.complete {
            ""
        } else {
            "（部分轮次未拿到供应商最终值）"
        }
    )
}
