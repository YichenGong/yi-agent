use std::io::{self, stdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange,
    Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use yi_agent_core::{AgentEvent, DoneReason};

use super::bash_popup::{BashPopup, ConfirmKill, DetailPopup, ListPopup};
use super::cell::HistoryCell;
use super::cost::CostTracker;
use super::history::{HistoryState, HistoryView, ViewportAnchor};
use super::input::{InputAction, InputLine};
use super::kanban_client::KanbanBoardSnapshot;
use super::kanban_popup::{KanbanAction, KanbanKeyResult, KanbanPopup, render_kanban_popup_with};
use super::process_popup::{
    ConfirmProcessKill as ConfirmProcessKillPopup, ProcessDetailPopup, ProcessListPopup,
    ProcessPopup, RuntimeTab,
};
use super::side::{
    ConversationPayload, ConversationTarget, RoutedInput, SideFrameEffect, SideInput,
    SideOperation, TuiSideView, TuiSideViews, classify_conversation_input,
};
use super::slash::{
    CommandPopup, McpAction, PopupScope, SlashCommand, TuiConfigSnapshot, help_text,
    parse_mcp_args, render_mcp_status,
};
use super::state::RunningTaskRegistry;
use super::statusbar::{SideStatusLabel, StatusBarState, render_statusbar_with_side_activity};
use super::subagent_tree::{
    TreeNodeSource, build_subagent_tree, format_role_badge, format_tokens_compact, short_task_id,
    task_state_presentation, tree_prefix,
};
use super::theme::TuiTheme;
use super::trace::{
    CancelPreviewInfo, SubagentListItem, SubagentListState, SubagentUsage, TraceAction,
    TraceDetailPopup, TraceListPopup, render_subagent_list_with,
};

mod daemon_ops;
mod popups;
mod side_flow;
mod state;

use daemon_ops::*;
use popups::*;
use side_flow::*;
use state::*;
pub use state::{EffortSource, SideRuntime, TuiChannels, TuiSessionSeed, resolve_effort_state};

const HISTORY_WHEEL_LINES: usize = 3;

fn is_active_managed_process(status: &yi_agent_tools::ProcessStatus) -> bool {
    matches!(
        status,
        yi_agent_tools::ProcessStatus::Starting
            | yi_agent_tools::ProcessStatus::Running
            | yi_agent_tools::ProcessStatus::Ready
    )
}

/// Write the "pending messages were dropped" notice, if any.
///
/// Split out from `run_tui` so the message and the `> 0` condition are both
/// testable: `run_tui` needs a real TTY (`enable_raw_mode`), so the notice
/// itself cannot be exercised through it.
fn report_dropped_pending<W: io::Write>(out: &mut W, dropped: usize) {
    if dropped > 0 {
        let _ = writeln!(out, "已丢弃 {dropped} 条排队消息（未发送）");
    }
}

/// 终端清理段。
///
/// 抽出来是为了让「标题还原发生在最后一步之后」可被测试断言。`step` 是
/// 可注入的执行器：生产传入真实 crossterm 调用，测试传入记录器。
///
/// 标题还原刻意**不**参与 `cleanup_error`：`TitleHandle::clear` 返回 `()`，
/// 签名层面就进不来。否则上百种不支持 OSC 2 的终端会在每次正常退出时
/// 返回非零，被 `set -e` / CI 脚本当成崩溃。
fn run_cleanup_with<F>(mut step: F, title: &mut crate::tui::title::TitleHandle) -> Option<io::Error>
where
    F: FnMut(&str) -> io::Result<()>,
{
    let mut cleanup_error: Option<io::Error> = None;
    for name in [
        "DisableBracketedPaste",
        "DisableFocusChange",
        "disable_raw_mode",
        "LeaveAlternateScreen",
    ] {
        if let Err(error) = step(name) {
            cleanup_error.get_or_insert(error);
        }
    }
    // 必须在 `LeaveAlternateScreen` 之后：alternate screen 关闭时多数终端
    // 会重置标题，先写空串等于白写。
    title.clear();
    cleanup_error
}

/// Run the ratatui TUI main loop with the real terminal.
///
/// - `agent_rx`: receives agent events to display in history
/// - `input_tx`: sends user-submitted input strings to the agent driver
/// - `interrupt_tx`: signals to interrupt the current agent run
/// - `is_running`: shared flag indicating if agent is currently running
#[allow(clippy::too_many_arguments)]
pub fn run_tui(
    mut agent_rx: tokio::sync::mpsc::Receiver<AgentEvent>,
    input_tx: tokio::sync::mpsc::Sender<String>,
    interrupt_tx: tokio::sync::mpsc::Sender<()>,
    kill_tx: tokio::sync::mpsc::Sender<String>,
    control_tx: tokio::sync::mpsc::Sender<crate::DriverControl>,
    decision_tx: tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>,
    is_running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    model: String,
    process_manager: std::sync::Arc<yi_agent_tools::ProcessManager>,
    workdir: std::path::PathBuf,
    mcp: std::sync::Arc<yi_agent_mcp::McpManager>,
    mut config: TuiConfigSnapshot,
    catalog: yi_agent_runtime::models::ModelCatalog,
    // resume 时的历史回放。空 vec 等价于全新会话。
    replay_cells: Vec<crate::tui::cell::HistoryCell>,
    side_runtime: SideRuntime,
    // `/context` 的只读快照句柄，由 `main.rs` 与 driver 共享同一实例。
    context_inspector: Option<std::sync::Arc<yi_agent_core::ContextInspector>>,
    // resume 带回来的会话初始状态（模型选择 / effort 覆盖 / 状态栏 token）。
    // 全新会话传 `TuiSessionSeed::default()`。
    session_seed: TuiSessionSeed,
) -> std::io::Result<()> {
    enable_raw_mode()?;
    // Detect the terminal background BEFORE the alternate screen takes over:
    // the query needs raw mode, and any stray output must land in the normal
    // scrollback rather than inside a frame being drawn.
    let theme = TuiTheme::of(crate::tui::theme::detect_theme_from_terminal());
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;

    // 焦点事件让 `unfocused` 条件才有意义。老 conhost 不支持这个序列，
    // 失败不致命：Windows 上退化成 always（宁可多响，不静默），其它平台
    // 只在日志里留痕。
    let focus_degraded = match execute!(stdout, EnableFocusChange) {
        Ok(()) => false,
        Err(error) => {
            if cfg!(windows) {
                tracing::info!(error = %error, "focus tracking unavailable; notifications will always fire");
                true
            } else {
                tracing::debug!(error = %error, "focus tracking unavailable");
                false
            }
        }
    };
    config.focus_degraded = focus_degraded;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut history = HistoryState::with_theme(theme);
    // resume 时把历史摊平成 cells。不注入的话上下文是对的但屏幕是空的，
    // 用户会以为历史丢了。裁剪交给既有 `push` 里的 `enforce_history_cap`，
    // 不新写裁剪逻辑。
    for cell in replay_cells {
        history.push(cell, terminal.size()?.width);
    }
    let mut input = InputLine::new();

    let channels = TuiChannels {
        input: input_tx,
        interrupt: interrupt_tx,
        kill: kill_tx,
        control: control_tx,
        decision: decision_tx,
        side: side_runtime.commands.clone(),
    };

    // 标题：必须在 `workdir` 被 move 进 `run_loop` 之前取项目名。
    let mut title = crate::tui::title::TitleHandle::new(
        config.terminal_title,
        crate::tui::notify::is_multiplexed(&crate::tui::notify::TerminalEnv::from_process()),
        &workdir,
    );

    let result = run_loop_with_side(
        &mut terminal,
        &mut agent_rx,
        &mut history,
        &mut input,
        channels,
        &is_running,
        &CrosstermEventSource,
        &model,
        process_manager,
        workdir,
        mcp,
        &config,
        &catalog,
        theme,
        &mut title,
        side_runtime,
        context_inspector.as_ref(),
        session_seed,
    );

    // Try every cleanup step so a failed write cannot leave the terminal in another mode.
    let cleanup_error = run_cleanup_with(
        |name| match name {
            "DisableBracketedPaste" => execute!(terminal.backend_mut(), DisableBracketedPaste),
            "DisableFocusChange" => execute!(terminal.backend_mut(), DisableFocusChange),
            "disable_raw_mode" => disable_raw_mode(),
            _ => execute!(terminal.backend_mut(), LeaveAlternateScreen),
        },
        &mut title,
    );

    // Report the dropped count only after the alternate screen is gone;
    // printing earlier would be erased along with it.
    if let Ok(dropped) = result {
        report_dropped_pending(&mut io::stderr(), dropped);
    }

    match (result, cleanup_error) {
        (Err(error), _) => Err(error),
        (Ok(_), Some(error)) => Err(error),
        (Ok(_), None) => Ok(()),
    }
}

/// Event source trait so the loop can be tested with fake events.
/// 焦点事件 → 原子标志。
fn apply_focus_event(event: &Event, focused: &std::sync::atomic::AtomicBool) {
    use std::sync::atomic::Ordering;
    match event {
        Event::FocusGained => focused.store(true, Ordering::Relaxed),
        Event::FocusLost => focused.store(false, Ordering::Relaxed),
        _ => {}
    }
}

/// A fixed, secret-free snapshot for tests that need the config threaded
/// through. Preferred single definition: changing the struct's fields only
/// needs one test-side update.
#[cfg(test)]
fn snapshot_for_tests() -> TuiConfigSnapshot {
    TuiConfigSnapshot {
        provider: "anthropic".into(),
        model_injected: false,
        workdir: std::path::PathBuf::from("/tmp/proj"),
        sandbox: "workspace-write".into(),
        yolo: false,
        max_turns: 200,
        compact_threshold: 160_000,
        mcp_master: true,
        notifications: true,
        notification_method: "auto".into(),
        notification_condition: "unfocused".into(),
        effective_backend: "bel".into(),
        terminal_title: true,
        title_status: "on".into(),
        focus_degraded: false,
        live: None,
    }
}

/// An empty model catalog for tests that thread one through the TUI wrappers
/// but never exercise `/model` or `/effort`. Kept in memory: tests must not
/// touch `HOME`.
#[cfg(test)]
fn catalog_for_tests() -> yi_agent_runtime::models::ModelCatalog {
    yi_agent_runtime::models::ModelCatalog::default()
}

/// Run the TUI loop with any ratatui backend (used by tests with TestBackend).
/// Does NOT call enable_raw_mode / EnterAlternateScreen.
#[cfg(test)]
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn run_tui_with_backend<B: Backend>(
    terminal: &mut Terminal<B>,
    agent_rx: &mut tokio::sync::mpsc::Receiver<AgentEvent>,
    input_tx: &tokio::sync::mpsc::Sender<String>,
    interrupt_tx: &tokio::sync::mpsc::Sender<()>,
    kill_tx: &tokio::sync::mpsc::Sender<String>,
    control_tx: &tokio::sync::mpsc::Sender<crate::DriverControl>,
    decision_tx: &tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>,
    is_running: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    workdir: &std::path::Path,
) -> std::io::Result<()> {
    let mut history = HistoryState::new();
    let mut input = InputLine::new();
    let channels = TuiChannels {
        input: input_tx.clone(),
        interrupt: interrupt_tx.clone(),
        kill: kill_tx.clone(),
        control: control_tx.clone(),
        decision: decision_tx.clone(),
        side: None,
    };
    let mut title = crate::tui::title::TitleHandle::disabled();
    run_loop(
        terminal,
        agent_rx,
        &mut history,
        &mut input,
        channels,
        is_running,
        &CrosstermEventSource,
        "test-model",
        yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        workdir.to_path_buf(),
        yi_agent_mcp::McpManager::empty(),
        &snapshot_for_tests(),
        &catalog_for_tests(),
        TuiTheme::DARK,
        &mut title,
    )
    .map(|_dropped| ())
}

/// Testable variant: accepts a custom EventSource for injecting fake key events.
///
/// Forwards [`TuiTheme::DARK`]: the ~31 existing callers assert the historical
/// look and must not silently change palette. Tests that need a specific theme
/// call [`run_tui_with_backend_and_events_themed`].
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn run_tui_with_backend_and_events<B: Backend, E: EventSource>(
    terminal: &mut Terminal<B>,
    agent_rx: &mut tokio::sync::mpsc::Receiver<AgentEvent>,
    input_tx: &tokio::sync::mpsc::Sender<String>,
    interrupt_tx: &tokio::sync::mpsc::Sender<()>,
    kill_tx: &tokio::sync::mpsc::Sender<String>,
    control_tx: &tokio::sync::mpsc::Sender<crate::DriverControl>,
    decision_tx: &tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>,
    is_running: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    events: &E,
    config: &TuiConfigSnapshot,
    catalog: &yi_agent_runtime::models::ModelCatalog,
) -> std::io::Result<()> {
    run_tui_with_backend_and_events_themed(
        terminal,
        agent_rx,
        input_tx,
        interrupt_tx,
        kill_tx,
        control_tx,
        decision_tx,
        is_running,
        events,
        config,
        catalog,
        TuiTheme::DARK,
    )
}

/// [`run_tui_with_backend_and_events`] with an explicit palette, so a whole
/// frame can be rendered for a light terminal and inspected cell by cell.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn run_tui_with_backend_and_events_themed<B: Backend, E: EventSource>(
    terminal: &mut Terminal<B>,
    agent_rx: &mut tokio::sync::mpsc::Receiver<AgentEvent>,
    input_tx: &tokio::sync::mpsc::Sender<String>,
    interrupt_tx: &tokio::sync::mpsc::Sender<()>,
    kill_tx: &tokio::sync::mpsc::Sender<String>,
    control_tx: &tokio::sync::mpsc::Sender<crate::DriverControl>,
    decision_tx: &tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>,
    is_running: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    events: &E,
    config: &TuiConfigSnapshot,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    theme: TuiTheme,
) -> std::io::Result<()> {
    let mut history = HistoryState::with_theme(theme);
    let mut input = InputLine::new();
    let channels = TuiChannels {
        input: input_tx.clone(),
        interrupt: interrupt_tx.clone(),
        kill: kill_tx.clone(),
        control: control_tx.clone(),
        decision: decision_tx.clone(),
        side: None,
    };
    let mut title = crate::tui::title::TitleHandle::disabled();
    run_loop(
        terminal,
        agent_rx,
        &mut history,
        &mut input,
        channels,
        is_running,
        events,
        "test-model",
        yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
        std::env::temp_dir(),
        yi_agent_mcp::McpManager::empty(),
        config,
        catalog,
        theme,
        &mut title,
    )
    .map(|_dropped| ())
}

/// 旁支会话在 TUI 里的整套状态。
///
/// 与主视图**完全分开**地持有 `HistoryState` / `InputLine`:两份视图各有自己的
/// 转录、草稿、滚动位置与折行缓存。渲染器是共用的（`HistoryView`），所以
/// 主题、resize、CJK 换行、缓存上限对两份视图一致，不需要第二套实现。
struct SideSession {
    /// 主/旁视图切换与每份视图的运行态。
    views: TuiSideViews,
    /// 旁支自己的转录。
    history: HistoryState,
    /// 旁支自己的输入行（草稿与历史不串到主会话）。
    input: InputLine,
    /// 旁支自己的用量，从零累计，不混入父会话的 `cost_tracker`。
    usage: yi_agent_runtime::side_conversation::SideUsage,
    /// 已发出但还没被 driver 确认的请求 id + 原文（用于同 id 重试）。
    pending_request: Option<(String, String)>,
    /// 本次进入的进程内标识（spec §8「UI 以本次入场取消 token 及准确代次
    /// 授权帧建立视图」）。
    ///
    /// 只由 TUI 生成：它在发 `Open` 时分配，在真正离开时清掉。此后所有
    /// `Submit`、`Leave` 以及帧的授权判断都用它。没有它就没法区分「上一段
    /// 旁支的迟到帧」与「这一段的正常帧」，界面只能靠 side_id 猜，而
    /// side_id 在退出后立刻变成新值。
    entry_id: Option<String>,
    /// 旁支当前轮次 id（来自 driver 的定向帧）。Esc 只停这个轮次。
    active_turn_id: Option<String>,
    /// 错误/状态提示行。
    notice: Option<String>,
    /// 主视图里需要显示的后台操作失败（按操作与目标记录）。
    ///
    /// 与 `notice` 分开存放：`notice` 属于旁支视图，回到主视图就看不见了；
    /// 而后台 `Close` 失败最容易发生在这种时刻——用户已经按 `/side-close`
    /// 并回到主视图，错误的唯一可见位置就是主视图。
    ///
    /// 带目标与操作：一个旧代的关闭失败不能盖住新旁支的正常提示，close 成功
    /// 之后也必须能被精确清掉（`SideOperation::Close` 且目标匹配）。
    main_notice: Option<(SideOperation, ConversationTarget, String)>,
}

impl SideSession {
    fn new(theme: TuiTheme) -> Self {
        Self {
            views: TuiSideViews::new(),
            history: HistoryState::with_theme(theme),
            input: InputLine::new(),
            usage: Default::default(),
            pending_request: None,
            entry_id: None,
            active_turn_id: None,
            notice: None,
            main_notice: None,
        }
    }

    fn in_side(&self) -> bool {
        self.views.in_side()
    }

    fn active_side(&self) -> Option<&TuiSideView> {
        self.views.side.as_ref()
    }

    fn side_running(&self) -> bool {
        self.active_side().is_some_and(|view| view.running)
    }

    /// 把一条事件写进旁支视图与转录。
    ///
    /// 返回是否需要重绘。**主事件在这里被丢弃**:它们由主循环写主 history,
    /// 这正是「后台父输出不污染旁支」的落点。
    fn apply_event(
        &mut self,
        event: &super::side::ConversationEvent,
        width: u16,
    ) -> SideFrameEffect {
        // 操作失败帧必须**先于**过期检查处理。
        //
        // 过期帧的默认结局是丢弃（旧代正文不能把新视图往回拨），但错误帧是
        // 唯一能说明「你那一下操作为什么没生效」的载体：一个已经过期的关闭
        // 目标，其失败正是最需要告诉用户的。若让它和正文一样被丢弃，用户
        // 经历的就是「按了关闭，界面什么也没发生」——这正是要修的问题本身。
        if let ConversationPayload::SideOperationError { operation, message } = &event.event {
            self.apply_operation_error(event.target.clone(), *operation, message.clone());
            return SideFrameEffect::Redraw;
        }
        // 入场授权：只有**本次进入**的帧可以建立/更新视图（spec §8）。
        //
        // 判据不是「有没有视图」也不是 `SideStatus` 本身——那会让一条旧旁支的
        // 迟到状态帧凭空把已经销毁的环境重建出来。TUI 在发 `Open` 时就分配了
        // 本次 entry，之后所有帧都必须带同一个；`None` 是操作失败帧与主事件，
        // 它们不属于任何进入，所以不受这条限制。
        if let Some(entry) = event.entry_id.as_deref()
            && self.entry_id.as_deref() != Some(entry)
        {
            return SideFrameEffect::Discard;
        }
        // 已经关闭的旁支不再接受**属于它自己**的帧：迟到的事件不能让一个已关闭
        // 的视图「复活」，否则用户会看到一个说已关闭、却还在长正文的旁支。
        //
        // 判据必须带上 side_id/generation：关闭之后用户可以再开一个新旁支，
        // 新旁支的帧来自另一个身份，拿「当前视图已关闭」一概拦掉，就等于
        // 关过一次之后再也开不了旁支。
        if self.views.side.as_ref().is_some_and(|view| {
            !view.is_live() && event.target.matches_side(&view.side_id, view.generation)
        }) {
            return SideFrameEffect::Discard;
        }
        // 用 `matches_side` 而不是就地再写一遍 `side_id`/`generation` 比较：
        // 这个谓词是「过期帧必须被丢弃」的唯一判据，散成多份就会有一天只改到一半。
        if let (ConversationPayload::SideItems(items), Some(view)) =
            (&event.event, self.views.side.as_mut())
            && event.target.matches_side(&view.side_id, view.generation)
        {
            view.apply_items(items.to_vec());
            self.render_items(width);
            return SideFrameEffect::Redraw;
        }
        // 第一条旁支帧就是「旁支已创建」的信号:此时才建立视图并切过去。
        // 在此之前不预先造一个空视图,否则创建失败会留下一个永远空着的旁支。
        //
        // 判据是「没有视图，或视图已死且属于**别的**旁支」，而不是只看
        // `is_none()`：关闭旧旁支后视图仍留着（`closed` 有值），只把
        // `is_none()` 当唯一触发条件会让新旁支永远建不出视图——用户看到的
        // 就是关掉后再也开不了。
        //
        // 反过来，「已死就重建」也不行：旧旁支的迟到帧身份不同，会把已关闭的
        // 旧视图重新造出来、再被 stale 检查放过，等于让关掉的旁支复活。所以
        // 只有视图已死**且**目标不是它自己时，才建立新视图。
        if let ConversationTarget::Side {
            side_id,
            generation,
        } = &event.target
            && self.views.side.as_ref().is_none_or(|view| {
                !view.is_live() && (view.side_id != *side_id || view.generation != *generation)
            })
        {
            self.views.open(side_id.clone(), *generation);
            self.history.clear();
        }
        // 定向帧先决定「是不是当前这个旁支」,再写状态:过期的 generation 与
        // 别的 side_id 的帧必须原样丢弃,不能把新视图往回拨。
        let stale = match (event.target.is_side(), self.views.side.as_ref()) {
            (true, Some(view)) => !event.target.matches_side(&view.side_id, view.generation),
            (true, None) => true,
            _ => false,
        };
        if stale {
            return SideFrameEffect::Discard;
        }
        let effect = self.views.route(event);
        match &event.event {
            ConversationPayload::SideUsage(usage) if effect == SideFrameEffect::Redraw => {
                self.usage = *usage;
            }
            ConversationPayload::SideClosed(reason) if effect == SideFrameEffect::Redraw => {
                self.notice = Some(super::side::close_reason_text(*reason));
                self.pending_request = None;
                self.active_turn_id = None;
                // 关闭真的成功了（或至少已经终态）：上一次「关闭未送达」的
                // 提示必须消失，否则界面会一直说没关掉，而旁支早就不在了。
                self.clear_main_operation_notice(Some(SideOperation::Close), &event.target);
            }
            // 轮次结束时清掉 active turn id:Esc 不能在已结束的轮次上「停止」,
            // 更不能误停下一轮。
            ConversationPayload::SideStatus(_)
                if effect == SideFrameEffect::Redraw && !self.side_running() =>
            {
                self.active_turn_id = None;
                // **不**清 `main_notice`。
                //
                // 一条状态心跳说明这个旁支还活着——也就是说「关闭未送达、
                // 旁问仍在后台运行」这句话**依然成立**。在这里清掉，用户只会
                // 看到提示闪一帧就消失，等于没提示。清理只有两处：
                // 真正收到 `SideClosed`，或用户重新发出了关闭命令。
            }
            _ => {}
        }
        if let Some(turn_id) = &event.turn_id
            && effect == SideFrameEffect::Redraw
        {
            self.active_turn_id = Some(turn_id.clone());
        }
        effect
    }

    /// 把一条操作失败放到「当前能看见它的位置」。
    ///
    /// - 目标是当前可见的旁支 → 写 `notice`（旁支状态行会把它渲染出来）；
    /// - 目标是主会话，或是一个**已经不在当前视图上**的旁支 → 写
    ///   `main_notice`。后者正是后台 `Close` 失败：用户已经回到主视图，
    ///   旁支转录和 `notice` 都不可见，错误只可能在这里被看见。
    fn apply_operation_error(
        &mut self,
        target: ConversationTarget,
        operation: SideOperation,
        message: String,
    ) {
        let visible = self
            .active_side()
            .map(|view| (view.side_id.clone(), view.generation));
        let is_visible_side = match (&target, &visible) {
            (
                ConversationTarget::Side {
                    side_id,
                    generation,
                },
                Some((visible_id, visible_gen)),
            ) => side_id == visible_id && generation == visible_gen,
            _ => false,
        };
        if is_visible_side && self.views.in_side() {
            self.notice = Some(format!("{}：{message}", operation.label()));
            return;
        }
        self.main_notice = Some((operation, target, message));
    }

    /// 主视图里当前要显示的后台操作失败。
    ///
    /// 只取最新的那一条：连续失败时用户最需要的是「最近一次为什么失败」，
    /// 而不是一个越堆越长的清单（状态行只有一行）。
    fn main_operation_notice(&self) -> Option<String> {
        self.main_notice
            .as_ref()
            .map(|(operation, _, message)| format!("{}：{message}", operation.label()))
    }

    /// 一次针对某个操作/目标的成功信号到达后，清掉对应的主视图提示。
    ///
    /// 不清就会出现「已经关掉/重试成功，屏幕上仍挂着上一次失败」。判据必须
    /// 同时看操作与目标：一次成功的 Submit 不能顺手擦掉一条 Close 失败。
    fn clear_main_operation_notice(
        &mut self,
        operation: Option<SideOperation>,
        target: &ConversationTarget,
    ) {
        let should_clear =
            self.main_notice
                .as_ref()
                .is_some_and(|(recorded, recorded_target, _)| {
                    recorded_target == target && operation.is_none_or(|op| op == *recorded)
                });
        if should_clear {
            self.main_notice = None;
        }
    }

    /// 主事件在旁支视图上的唯一正确结果:不改变任何旁支状态。
    ///
    /// 返回 `SideFrameEffect`,调用方可以据此断言「主事件没有写旁支」。
    fn apply_main_frame(&mut self) -> SideFrameEffect {
        let before = (self.active_turn_id.clone(), self.notice.clone());
        let effect = self.views.route(&super::side::ConversationEvent {
            entry_id: None,
            target: super::side::ConversationTarget::Main,
            turn_id: None,
            event: super::side::ConversationPayload::Main,
        });
        debug_assert_eq!(
            before,
            (self.active_turn_id.clone(), self.notice.clone()),
            "主事件绝不能改动旁支视图"
        );
        effect
    }

    /// 把旁支转录整批重画。
    ///
    /// 整批重画而不是增量插入:旁支的 item 是**可变**的（流式 delta 会更新同一个
    /// id），增量插入会在每帧留下旧文本。重画走 `enforce_history_cap`，所以长
    /// 旁支同样受既有缓存上限约束。
    fn render_items(&mut self, width: u16) {
        let Some(view) = self.views.side.as_ref() else {
            return;
        };
        let cells = side_items_to_cells(&view.items);
        self.history.clear();
        for cell in cells {
            self.history.push(cell, width);
        }
    }
}

/// 把 runtime 的转录项映射成既有 `HistoryCell`，复用现成的渲染与折行。
///
/// 刻意不把旁支 item 转成 `AgentEvent` 再喂 `TurnLog`:那条路径会写父会话的
/// 落盘与用量，而旁支一个字节都不该进父文件。

/// 看板异步结果：事件循环从不直接做 socket/文件 I/O，而是把它丢进
/// `spawn_blocking`，结果从这条通道回到下一帧。
#[derive(Debug)]
enum KanbanAsyncEvent {
    /// 一次 `fetch_board` 的结果。`generation` 是发起它时的弹窗代号。
    Snapshot {
        generation: u64,
        snapshot: KanbanBoardSnapshot,
        /// 这次刷新是否紧跟在一次写操作之后。写操作的结果/错误先以
        /// [`Self::ActionResult`] 写入底栏，随后同一后台任务送回刷新后的快照。
        /// 这种「收尾快照」必须保留底栏反馈，否则用户永远看不到自己的操作结果。
        after_action: bool,
    },
    /// 一次写操作（开关 / 合并 / 取消 / 恢复）的结果，或失败原因。
    ActionResult {
        generation: u64,
        result: Result<String, String>,
        /// 是否不会再有后续快照。后台任务 panic 的兜底事件是唯一的 `true`
        /// 情况——它没有后续 `Snapshot`，必须自己解除在途标志，否则 3 秒
        /// 轮询会永久停摆。
        terminal: bool,
    },
}

impl KanbanAsyncEvent {
    fn generation(&self) -> u64 {
        match self {
            KanbanAsyncEvent::Snapshot { generation, .. }
            | KanbanAsyncEvent::ActionResult { generation, .. } => *generation,
        }
    }

    /// 这条事件被采纳后是否解除 `poll_in_flight`。
    ///
    /// 一次写操作会依次产生 `ActionResult` 与收尾 `Snapshot`，真正结束的是
    /// 后者；若在 `ActionResult` 就解锁，收尾的 `fetch_board` 还在跑，
    /// 定时轮询会叠加出第二个请求。
    fn clears_poll_guard(&self) -> bool {
        match self {
            KanbanAsyncEvent::Snapshot { .. } => true,
            KanbanAsyncEvent::ActionResult { terminal, .. } => *terminal,
        }
    }
}

/// 看板弹窗之外的循环状态：代号、上次轮询时刻、在途请求标志、结果通道。
///
/// 代号（`generation`）是丢弃过期结果的唯一依据：每次打开/关闭/切走看板
/// 弹窗都会自增，迟到的结果携带旧代号，与当前值不等即被丢弃。这样既不会
/// 把上一份快照糊到新弹窗上，也不会在弹窗关闭后又被异步结果「复活」。
struct KanbanLoopState {
    tx: tokio::sync::mpsc::UnboundedSender<KanbanAsyncEvent>,
    rx: tokio::sync::mpsc::UnboundedReceiver<KanbanAsyncEvent>,
    generation: u64,
    /// 上一次发起定时轮询的时刻。仅在看板弹窗打开时有意义。
    last_poll: Option<std::time::Instant>,
    /// 有请求在途时不重复发起，避免积压与重复覆盖。
    poll_in_flight: bool,
}

/// 自动轮询间隔。spec §4.4：弹窗停留在看板页时每 3 秒刷新一次。
const KANBAN_POLL_INTERVAL: Duration = Duration::from_secs(3);

impl KanbanLoopState {
    fn new() -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            tx,
            rx,
            generation: 0,
            last_poll: None,
            poll_in_flight: false,
        }
    }

    /// 打开或切到看板弹窗时调用：作废旧代号并重置轮询计时，使下一帧立刻
    /// 派发一次拉取。
    fn open(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.last_poll = None;
        self.poll_in_flight = false;
        self.generation
    }

    /// 弹窗关闭/切走时调用：只作废旧代号，这样在途结果回来时会被丢弃。
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.last_poll = None;
        self.poll_in_flight = false;
    }
}

/// 把一条看板异步结果应用到当前弹窗。返回 `true` 表示它被采纳。
///
/// 丢弃规则（spec §4.4）：代号不符，或此刻根本不是看板弹窗，一律丢弃。
/// 这是过期结果不 panic、不污染别页的全部保障。
fn apply_kanban_event(
    runtime_popup: &mut RuntimePopup,
    current_generation: u64,
    event: KanbanAsyncEvent,
) -> bool {
    if event.generation() != current_generation {
        return false;
    }
    let RuntimePopup::Kanban(kanban) = runtime_popup else {
        return false;
    };
    match event {
        KanbanAsyncEvent::Snapshot {
            snapshot,
            after_action,
            ..
        } => {
            if after_action {
                kanban.apply_snapshot_after_action(snapshot);
            } else {
                kanban.apply_snapshot(snapshot);
            }
        }
        KanbanAsyncEvent::ActionResult { result, .. } => {
            kanban.set_loading(false);
            match result {
                Ok(message) => kanban.set_status(message),
                Err(error) => kanban.set_status(error),
            }
        }
    }
    true
}

/// 后台任务异常（panic / 取消）时回给主循环的兜底事件。
///
/// `spawn_blocking` 的任务 panic 时返回 `JoinError`，而不是结果。若什么都不
/// 回，`poll_in_flight` 就再没人清，3 秒自动轮询会一直停摆到用户切走标签页。
/// 所以补一条「操作失败」事件：既能清标志，也把原因显示在底栏。
fn kanban_task_panic_event(generation: u64) -> KanbanAsyncEvent {
    KanbanAsyncEvent::ActionResult {
        generation,
        result: Err("看板后台任务异常终止，请按 r 重试".to_string()),
        // 没有后续快照来解标志，必须在这里自己解。
        terminal: true,
    }
}

/// 在 tokio 运行时上派发一次后台看板任务，结果写回通道。
///
/// 主循环跑在 `spawn_blocking` 线程上，因此这里不能用 `spawn_blocking(...)`
/// 直接起任务（那需要 reactor 上下文）；先取 `Handle`，再 `spawn` 一个
/// async 任务，由它在 reactor 里 `spawn_blocking` 执行同步 I/O。没有运行时
/// （纯测试路径）时什么都不做——不能因缺少 reactor 而卡死主循环。
/// Returns `false` when there is no tokio runtime to run it on, so the caller
/// can clear its in-flight flag instead of waiting forever for a result.
///
/// `generation` 只用于任务异常时的兜底事件；正常结果自带代号。
fn spawn_kanban_task<F>(
    tx: &tokio::sync::mpsc::UnboundedSender<KanbanAsyncEvent>,
    generation: u64,
    job: F,
) -> bool
where
    F: FnOnce() -> KanbanAsyncEvent + Send + 'static,
{
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return false;
    };
    let tx = tx.clone();
    handle.spawn(async move {
        let event = match tokio::task::spawn_blocking(job).await {
            Ok(event) => event,
            Err(_) => kanban_task_panic_event(generation),
        };
        let _ = tx.send(event);
    });
    true
}

/// 发起一次后台快照拉取。返回 `false` 表示没有运行时可用（结果不会回来）。
fn spawn_kanban_fetch(
    tx: &tokio::sync::mpsc::UnboundedSender<KanbanAsyncEvent>,
    workdir: std::path::PathBuf,
    generation: u64,
) -> bool {
    spawn_kanban_task(tx, generation, move || KanbanAsyncEvent::Snapshot {
        generation,
        snapshot: super::kanban_client::fetch_board(&workdir),
        after_action: false,
    })
}

/// 发起一次后台写操作，并在成功后顺手刷新一次界面。
/// 返回 `false` 表示没有运行时可用（结果不会回来）。
fn spawn_kanban_action(
    tx: &tokio::sync::mpsc::UnboundedSender<KanbanAsyncEvent>,
    workdir: std::path::PathBuf,
    generation: u64,
    action: KanbanAction,
) -> bool {
    let tx_for_action = tx.clone();
    let workdir_for_action = workdir.clone();
    spawn_kanban_task(tx, generation, move || {
        let result = dispatch_kanban_action(&action, &workdir_for_action);
        let _ = tx_for_action.send(KanbanAsyncEvent::ActionResult {
            generation,
            result,
            terminal: false,
        });
        // 写操作后立刻刷新：调用方在下一帧看到的就是新状态，而不是要再等
        // 一次 3 秒轮询。这条快照必须保留底栏反馈（`after_action`），否则
        // 上面那条 `ActionResult` 会在同一帧被清掉。
        KanbanAsyncEvent::Snapshot {
            generation,
            snapshot: super::kanban_client::fetch_board(&workdir_for_action),
            after_action: true,
        }
    })
}

/// 在事件循环里派发一条看板写操作（或立即刷新）。
///
/// 纯 `Refresh` 只是再拉一次快照，不需要写；其它动作成功后由
/// [`spawn_kanban_action`] 顺带刷新。在途拉取被标记后，下一帧的快照会解除它。
fn dispatch_kanban_action_async(
    state: &mut KanbanLoopState,
    workdir: &std::path::Path,
    action: KanbanAction,
) {
    // 刷新是幂等的：已有请求在途就直接并进那一次，否则按住 `r` 会派发
    // 一串各自可能阻塞到 1.5 秒超时的拉取。写操作（开关 / 合并）是用户
    // 意图，绝不能合并丢弃，所以只有 `Refresh` 走这条捷径。
    if matches!(action, KanbanAction::Refresh) && state.poll_in_flight {
        return;
    }
    let generation = state.generation;
    state.last_poll = Some(std::time::Instant::now());
    state.poll_in_flight = true;
    let started = if matches!(action, KanbanAction::Refresh) {
        spawn_kanban_fetch(&state.tx, workdir.to_path_buf(), generation)
    } else {
        spawn_kanban_action(&state.tx, workdir.to_path_buf(), generation, action)
    };
    if !started {
        state.poll_in_flight = false;
    }
}

/// 每帧维护看板定时轮询：弹窗在 Kanban 页且距上次超过 3 秒时发起一次拉取。
///
/// 只在这个位置判定「是否该刷新」，所以进入/离开标签页的代号处理仍然只写在
/// 一处（`handle_key_intercepts`）。`poll_in_flight` 防止慢 socket 让请求堆积。
fn poll_kanban_if_due(
    state: &mut KanbanLoopState,
    runtime_popup: &RuntimePopup,
    workdir: &std::path::Path,
) {
    if !matches!(runtime_popup, RuntimePopup::Kanban(_)) {
        return;
    }
    if state.poll_in_flight {
        return;
    }
    let due = match state.last_poll {
        None => true,
        Some(last) => last.elapsed() >= KANBAN_POLL_INTERVAL,
    };
    if !due {
        return;
    }
    state.last_poll = Some(std::time::Instant::now());
    state.poll_in_flight = true;
    if !spawn_kanban_fetch(&state.tx, workdir.to_path_buf(), state.generation) {
        state.poll_in_flight = false;
    }
}

/// 执行一条看板写操作。纯同步 I/O，供 [`spawn_kanban_action`] 在后台线程调用。
fn dispatch_kanban_action(
    action: &KanbanAction,
    workdir: &std::path::Path,
) -> Result<String, String> {
    use super::kanban_client::{cancel_merge, recover_merge, request_merge, set_project_switch};
    match action {
        KanbanAction::Refresh => Ok("已刷新看板".to_string()),
        KanbanAction::ToggleSwitch { target_enabled } => {
            set_project_switch(workdir, *target_enabled)
        }
        KanbanAction::MergeRequest { card_id } => request_merge(workdir, card_id),
        KanbanAction::MergeCancel { card_id } => cancel_merge(workdir, card_id),
        KanbanAction::MergeRecover {
            card_id,
            action_id,
            target_state,
        } => recover_merge(workdir, card_id, action_id, target_state.as_deref()),
    }
}

/// 无旁支能力的测试入口。
///
/// 生产代码一律走 [`run_loop_with_side`]:旁支是 TUI 的一等能力,只有
/// 「这个宿主持不支持旁支」的区别,没有「另一条主循环」的区别。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_loop<B: Backend, E: EventSource>(
    terminal: &mut Terminal<B>,
    agent_rx: &mut tokio::sync::mpsc::Receiver<AgentEvent>,
    history: &mut HistoryState,
    input: &mut InputLine,
    channels: TuiChannels,
    is_running: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    events: &E,
    model: &str,
    process_manager: std::sync::Arc<yi_agent_tools::ProcessManager>,
    workdir: std::path::PathBuf,
    mcp: std::sync::Arc<yi_agent_mcp::McpManager>,
    config: &TuiConfigSnapshot,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    theme: TuiTheme,
    title: &mut crate::tui::title::TitleHandle,
) -> std::io::Result<usize> {
    // 默认入口没有旁支能力:测试与不支持旁支的宿主走这条路径。真正的生产入口
    // 用 `run_loop_with_side` 注入通道,这样不必给 16 处测试调用点各加一个参数。
    run_loop_with_side(
        terminal,
        agent_rx,
        history,
        input,
        channels,
        is_running,
        events,
        model,
        process_manager,
        workdir,
        mcp,
        config,
        catalog,
        theme,
        title,
        SideRuntime::disabled(),
        None,
        TuiSessionSeed::default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn run_loop_with_side<B: Backend, E: EventSource>(
    terminal: &mut Terminal<B>,
    agent_rx: &mut tokio::sync::mpsc::Receiver<AgentEvent>,
    history: &mut HistoryState,
    input: &mut InputLine,
    channels: TuiChannels,
    is_running: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    events: &E,
    model: &str,
    process_manager: std::sync::Arc<yi_agent_tools::ProcessManager>,
    workdir: std::path::PathBuf,
    mcp: std::sync::Arc<yi_agent_mcp::McpManager>,
    config: &TuiConfigSnapshot,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    theme: TuiTheme,
    title: &mut crate::tui::title::TitleHandle,
    side_runtime: SideRuntime,
    // `/context` 的只读快照句柄。`None` 表示宿主没装配（测试、或没有会话）。
    context_inspector: Option<&std::sync::Arc<yi_agent_core::ContextInspector>>,
    // resume 带回来的会话初始状态。测试包装器与全新会话传 default。
    session_seed: TuiSessionSeed,
) -> std::io::Result<usize> {
    let SideRuntime {
        commands: side_commands,
        events: mut side_events,
        entry_seed,
    } = side_runtime;
    // 旁支命令通道挂在 `TuiChannels.side` 上,于是所有按键/斜杠入口都能从
    // 同一处取到它,不必再往下传一个参数。`None` 表示本会话没有旁支能力。
    let mut channels = channels;
    channels.side = side_commands;
    // 三组状态各自打包：会话/模型选择、浮层、循环记账。它们的共同点是
    // 「活到下一帧、任何时刻可读可写」，没有 D1 那种「必须在此之前释放」
    // 的时序约束，散在那里只是让 538 行的循环更难读。
    let mut session_ui = SessionUi::with_seed(model, &session_seed);
    let mut side_session = SideSession::new(theme);
    side_session.entry_id = entry_seed;
    let mut popup_stack = PopupStack::new();
    // 清单状态：以启动快照播种，路径只解析一次（`models_path()` 读环境变量，
    // 每帧调一次既慢又可能在会话中途被改）。写入后 `reload()`。
    let mut model_state = ModelState::new(catalog.clone(), yi_agent_runtime::models::models_path());
    // 三个终端行为开关的可变镜像。`config` 是启动快照，保存后它不会变，
    // 所以渲染与事件路径必须读这里。`live_controls` 的 `None` 表示宿主没有
    // 运行期设置源（旧行为）：镜像就冻结在启动值上。
    let mut controls = crate::tui::slash::TuiLiveControls::from_config(config);
    let focused = std::sync::atomic::AtomicBool::new(true);
    let notifier = {
        let method = crate::tui::notify::Method::parse(&config.notification_method)
            .unwrap_or(crate::tui::notify::Method::Auto);
        let condition = crate::tui::notify::Condition::parse(&config.notification_condition)
            .unwrap_or(crate::tui::notify::Condition::Unfocused);
        // 终端拒绝了焦点事件时 `unfocused` 无从判定，按 always 处理：
        // 宁可多弹一次，也不要静默到用户以为功能坏了。
        let condition = if config.focus_degraded {
            crate::tui::notify::Condition::Always
        } else {
            condition
        };
        crate::tui::notify::Notifier::new(
            method,
            condition,
            &crate::tui::notify::TerminalEnv::from_process(),
        )
    };
    let mut loop_bk = LoopBookkeeping::new(&process_manager, notifier);
    // 观察线程的租约必须活到本循环结束：`Drop` 即停线程，挂在某个帧或某次
    // 请求上会让「别的进程改了设置」在本进程里永远看不到。
    let mut settings_lease = config.live.as_ref().map(|live| live.start_observing());
    let mut settings_wake = config.live.as_ref().map(|live| live.subscribe());
    if let Some(receiver) = settings_wake.as_mut() {
        // 启动时先清掉可能已经积压的序号：启动快照已经读过了，重放一次没有意义。
        receiver.borrow_and_update();
    }

    loop {
        // 设置失效 → 重算三个终端行为开关。放在帧首、绘制之前，这样本帧
        // 画出来的就是新值；通知候选也在同一步清掉（见下面 `NotificationState`）。
        if let Some(receiver) = settings_wake.as_mut()
            && receiver.has_changed().unwrap_or(false)
        {
            receiver.borrow_and_update();
            if let Some(live) = config.live.as_ref() {
                let next = live.refresh_controls();
                apply_live_controls(&mut controls, next, &mut loop_bk, title);
            }
        }

        // 当前可见的是哪一份视图。每帧重算:back/打开旁支只改状态,不重启循环。
        let in_side = side_session.in_side();
        // 旁支能力只看通道是否在:旁问已是默认功能,不再有实验开关需要每帧判读。
        let side_capable = channels.side.is_some();

        let size = terminal.size()?;
        let width = size.width;
        let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
        let initial_queued_lines =
            crate::tui::queued::render_queued_preview_with(loop_bk.queued.items(), width, theme);
        let initial_layout = compute_layout(
            area,
            if in_side { &side_session.input } else { input },
            loop_bk.pending_quit,
            &popup_stack.popup,
            initial_queued_lines.len() as u16,
        );
        let initial_history_area = initial_layout.chunks[0];
        // 当前可见的是哪一份视图:主视图或旁支。两份各有自己的转录与滚动位置,
        // 渲染器共用,所以这里只切换「读谁」。
        let active_history: &mut HistoryState = if in_side {
            &mut side_session.history
        } else {
            history
        };
        let initial_text_width =
            active_history.text_width(initial_history_area.width, initial_history_area.height);
        active_history.reconcile_scroll_offset(initial_text_width, initial_history_area.height);
        let viewport_anchor = match loop_bk.previous_viewport.take() {
            Some((anchor, previous_width, previous_height))
                if previous_width != initial_text_width
                    || previous_height != initial_history_area.height =>
            {
                Some(anchor)
            }
            _ => active_history
                .capture_viewport_anchor(initial_text_width, initial_history_area.height),
        };
        let mut pending_events = Vec::new();
        while let Ok(event) = agent_rx.try_recv() {
            pending_events.push(event);
        }
        // 旁支事件走独立通道。它们**只**写旁支视图,所以这里的顺序无关紧要,
        // 正是「父后台输出不改旁支、旁支不改父」的实现点。
        let mut pending_side_events = Vec::new();
        if let Some(rx) = side_events.as_mut() {
            while let Ok(event) = rx.try_recv() {
                pending_side_events.push(event);
            }
        }

        // A completed turn promotes one queued item into history and sends it.
        // Determine the resulting layout before applying those history mutations.
        let promotion_count = pending_events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    AgentEvent::Done { .. } | AgentEvent::Cancelled | AgentEvent::Error(_)
                )
            })
            .count()
            .min(loop_bk.queued.len());
        let final_queued_lines = crate::tui::queued::render_queued_preview_with(
            &loop_bk.queued.items()[promotion_count..],
            width,
            theme,
        );
        let final_layout = compute_layout(
            area,
            if in_side { &side_session.input } else { input },
            loop_bk.pending_quit,
            &popup_stack.popup,
            final_queued_lines.len() as u16,
        );
        let final_history_area = final_layout.chunks[0];

        // The width the draw will actually use, not the raw area width. The
        // history renderer reserves its rightmost column for the scrollbar, and
        // the cache is keyed by width, so applying events at the area width
        // would re-render the whole scrollback at one width and then again at
        // the other -- once per streamed token.
        let draw_text_width =
            active_history.text_width(final_history_area.width, final_history_area.height);

        for event in &pending_side_events {
            side_session.apply_event(event, draw_text_width);
        }

        for event in pending_events {
            // 主事件必须被旁支视图明确拒绝,而不是「碰巧没人发过来」。
            // 每帧都过一遍路由,零成本（变体不带载荷）,并且一旦有人把主事件
            // 塞进旁支路径,这里立刻能看出来。
            let _ = side_session.apply_main_frame();
            let is_turn_end = matches!(
                event,
                AgentEvent::Done { .. } | AgentEvent::Cancelled | AgentEvent::Error(_)
            );
            if let AgentEvent::SubagentRuntimeUnavailable { stage, cause } = &event {
                // The raw stage/cause pair is logged by the emitter; the user
                // only needs the remedy, which never varies. See
                // `runtime_restart_notice`.
                tracing::warn!(
                    stage = %stage,
                    cause = %cause,
                    "subagent runtime unavailable for this session"
                );
                popup_stack.runtime_notice_popup =
                    Some(crate::tui::subagents::runtime_restart_notice_text());
            }
            route_event(
                &mut loop_bk.task_registry,
                &mut session_ui.statusbar_state,
                &mut session_ui.cost_tracker,
                &event,
            );
            // 先应用收据/回推，再处理回合结束。核心保证 `InterjectionsReturned`
            // 排在 `Cancelled`/`Done` 之前；放在回合结束分支之后虽然通常也能生效
            // （二者是相邻的两帧），但那样就依赖事件循环的批处理边界，一旦将来
            // 把一帧内的多个事件合并处理，退回的文本就会被回合结束分支抢先消费。
            // 顺序固定下来后，两种情形都安全。
            apply_interjection_event(&event, &mut loop_bk.queued, input, history, draw_text_width);
            if let AgentEvent::ModelChanged { model: new_model } = &event {
                session_ui.current_model = new_model.clone();
            }
            // 必须在 `push_event` 之前：`Done` 不带正文，只能从 history 反查，
            // 而 `push_event` 会立刻压一条 `Separator`。
            loop_bk
                .notifications
                .observe(&event, history, controls.notifications);
            history.push_event(event, draw_text_width);
            // 回合结束:弹出下一条待发消息,立即发送并「转正」进 history。
            // 发送与转正是同一个动作,不再依赖 driver 是否取走。
            if is_turn_end && let Some(text) = loop_bk.queued.on_turn_end() {
                let _ = channels.input.try_send(text.clone());
                history.push(HistoryCell::UserMessage { text }, draw_text_width);
            }
        }

        let final_text_width = {
            let active_history: &mut HistoryState = if side_session.in_side() {
                &mut side_session.history
            } else {
                history
            };
            active_history.text_width(final_history_area.width, final_history_area.height)
        };
        let viewport_anchor = viewport_anchor.or_else(|| {
            let active_history: &HistoryState = if side_session.in_side() {
                &side_session.history
            } else {
                history
            };
            active_history.capture_viewport_anchor(final_text_width, final_history_area.height)
        });
        if let Some(anchor) = viewport_anchor {
            let active_history: &mut HistoryState = if side_session.in_side() {
                &mut side_session.history
            } else {
                history
            };
            active_history.restore_viewport_anchor(
                anchor,
                final_text_width,
                final_history_area.height,
            );
        } else {
            let active_history: &mut HistoryState = if side_session.in_side() {
                &mut side_session.history
            } else {
                history
            };
            active_history.reconcile_scroll_offset(final_text_width, final_history_area.height);
        }
        loop_bk.previous_viewport = {
            let active_history: &HistoryState = if side_session.in_side() {
                &side_session.history
            } else {
                history
            };
            active_history
                .capture_viewport_anchor(final_text_width, final_history_area.height)
                .map(|anchor| (anchor, final_text_width, final_history_area.height))
        };

        let queued_lines =
            crate::tui::queued::render_queued_preview_with(loop_bk.queued.items(), width, theme);
        let queued_height = queued_lines.len() as u16;
        // Advance status bar interpolation + spinner (~30hz).
        session_ui.statusbar_state.tick();
        if loop_bk.process_events.try_recv().is_ok() {
            refresh_process_snapshots(
                &process_manager,
                &mut loop_bk.process_snapshots,
                &mut loop_bk.process_outputs,
            );
            while loop_bk.process_events.try_recv().is_ok() {}
        }

        // Pre-compute layout so mouse hit-testing uses the same chunk rects
        // as the draw closure below.
        let size = terminal.size()?;
        let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
        let layout = compute_layout(
            area,
            input,
            loop_bk.pending_quit,
            &popup_stack.popup,
            queued_height,
        );

        let active_process_count = loop_bk
            .process_snapshots
            .iter()
            .filter(|snapshot| is_active_managed_process(&snapshot.status))
            .count();
        // Read the dropped-cell count *outside* the draw closure: the closure
        // already borrows `history` immutably, so this keeps that borrow simple
        // and the count is a plain copy.
        // 在绘制之前同步轨迹流与后台回包：首帧打开详情时快照已经就位，
        // 不再先闪一帧「暂无轨迹」。先启动轮询器再设置开关，否则首帧的
        // 「弹窗已打开」会因为没有句柄而被丢掉。
        popup_stack.trace_runtime.ensure_poller(&workdir);
        popup_stack
            .trace_runtime
            .set_popup_open(!popup_stack.runtime_popup.is_none());
        sync_trace_streams(
            &mut popup_stack.trace_streams,
            &mut popup_stack.trace_runtime,
            &mut popup_stack.runtime_popup,
            &mut popup_stack.subagent_children,
            &workdir,
            layout.chunks[0].width,
        );

        let trimmed_history = history.dropped_cells();
        terminal.draw(|f| {
            let chunks = layout.chunks.clone();

            // 渲染器共用:旁支只换 state 与顶部提示条,主题/折行/缓存上限一致。
            // 旁支身份与按需通知都进**既有状态栏**，不再占用转录首行。
            //
            // 旧实现在 history 区域顶上盖一行 header 并 `Clear`：旁支第一条
            // 正文正好在那一行，开旁支就先丢掉第一句回答（spec §7）。状态栏
            // 本来就每帧都画、且已有宽度预算，把身份放进去不新增布局行。
            let visible_history: &HistoryState = if in_side {
                &side_session.history
            } else {
                history
            };
            let side_label = side_status_label(
                in_side,
                SideParentState {
                    running: is_running.load(std::sync::atomic::Ordering::SeqCst),
                    awaiting_approval: history.pending_permission_info().is_some(),
                },
                &side_session,
            );
            let history_view = HistoryView {
                state: visible_history,
                width: chunks[0].width,
                theme,
            };
            f.render_widget(history_view, chunks[0]);

            // Render popup if active
            if let Some(p) = &popup_stack.popup {
                let popup_area = chunks[1];
                if popup_area.height > 0 {
                    f.render_widget(build_popup_with(p, popup_area.height, theme), popup_area);
                }
            }

            // Status bar.
            let statusbar_line = render_statusbar_with_side_activity(
                &session_ui.statusbar_state,
                &loop_bk.task_registry,
                active_process_count,
                trimmed_history,
                &session_ui.current_model,
                chunks[2].width,
                theme,
                side_label.as_ref(),
                popup_stack.subagent_children.activity(),
            );
            f.render_widget(statusbar_line, chunks[2]);

            // Render queued messages preview
            if queued_height > 0 {
                f.render_widget(Paragraph::new(queued_lines.clone()), chunks[3]);
            }

            let input_line = build_input_line_with(
                if in_side { &side_session.input } else { input },
                loop_bk.pending_quit,
                chunks[INPUT_CHUNK].width,
                chunks[INPUT_CHUNK].height,
                theme,
            );
            f.render_widget(input_line, chunks[INPUT_CHUNK]);

            if let Some(text) = &popup_stack.runtime_notice_popup {
                render_runtime_notice_popup(f, text, chunks[0]);
            }

            if let Some(picker) = &popup_stack.model_picker {
                render_model_picker(f, picker, chunks[0], theme);
            }

            // 向导画在 runtime popup 之上：它是最高优先级的模态。
            if let Some(wizard) = &popup_stack.model_wizard {
                crate::tui::model_wizard::render_model_wizard(
                    f,
                    wizard,
                    model_state.catalog(),
                    chunks[0],
                    theme,
                );
            }

            render_runtime_popup(
                f,
                &popup_stack.runtime_popup,
                &loop_bk.task_registry,
                &loop_bk.process_snapshots,
                &loop_bk.process_outputs,
                chunks[0],
                theme,
            );
        })?;

        // 通知只在两帧之间发：插在帧中间会把 ANSI 序列切断，留下渲染残影。
        //
        // 发送前再读一次镜像，而不是复用入队时的值：候选可能攒了几帧，期间
        // 用户刚把通知关掉，此时发出去就是「关了以后还弹」。
        if let Some(pending) = loop_bk.notifications.take() {
            let is_focused = focused.load(std::sync::atomic::Ordering::Relaxed);
            if controls.notifications && should_notify(loop_bk.notifier.condition(), is_focused) {
                let _ = loop_bk.notifier.notify(&pending.text);
            }
        }

        // 标题跟随运行态。值没变就不写（`TitleHandle` 内部 diff），所以每帧
        // 调用是安全的：一次会话只在状态翻转点真正写字节。
        title.sync(is_running.load(std::sync::atomic::Ordering::SeqCst));

        // 探测结果只在帧边界收：`test_connection` 自带 15 秒上限，绝不能
        // 在渲染线程上 `block_on`（那会让界面冻结最多 15 秒）。
        let probe_outcome = popup_stack
            .model_probe
            .as_mut()
            .and_then(|probe| probe.rx.try_recv().ok());
        if let Some(outcome) = probe_outcome {
            popup_stack.model_probe = None;
            let mut saved = false;
            if let Some(wizard) = popup_stack.model_wizard.as_mut() {
                wizard.apply_probe_result(&outcome);
                if outcome.ok {
                    // 测试通过即保存：这是「验证后才落盘」的一次性流程，
                    // 没有「测过了但先不存」这个中间态。
                    let action = crate::tui::model_wizard::WizardAction::Save(wizard.settings());
                    let command = handle_wizard_action(
                        action,
                        model_state.catalog(),
                        model_state.path(),
                        &mut popup_stack.model_probe,
                        history,
                        layout.chunks[0].width,
                    );
                    if let Some(command) = command {
                        dispatch_saved_model(
                            command,
                            &channels.control,
                            &mut session_ui,
                            history,
                            layout.chunks[0].width,
                        );
                    }
                    saved = true;
                }
            }
            if saved {
                // 写入后立刻重读：下一帧的 `/model` 列表必须能看到它。
                model_state.reload();
                popup_stack.model_wizard = None;
            }
        }

        // 看板异步结果：每帧排空。只采纳当前代号、且弹窗仍在 Kanban 页的
        // 结果；迟到的（弹窗已关/已切走/代号已作废）一律丢弃。
        while let Ok(event) = loop_bk.kanban.rx.try_recv() {
            let clears_guard = event.clears_poll_guard();
            let applied = apply_kanban_event(
                &mut popup_stack.runtime_popup,
                loop_bk.kanban.generation,
                event,
            );
            if applied && clears_guard {
                loop_bk.kanban.poll_in_flight = false;
            }
        }
        // 进入 Kanban 页的第一次拉取与每 3 秒的自动轮询都在这里判定。
        poll_kanban_if_due(&mut loop_bk.kanban, &popup_stack.runtime_popup, &workdir);

        // Poll for events with timeout (33ms → ~30hz refresh)
        match events.poll(Duration::from_millis(33))? {
            Some(event @ (Event::FocusGained | Event::FocusLost)) => {
                apply_focus_event(&event, &focused);
            }
            Some(Event::Key(key)) => {
                // 退出优先于一切：runtime popup、父审批、旁支补全都不能吞掉
                // Ctrl+Q / Ctrl+C。判定放在 intercept 之前，是因为 intercept
                // 一遇到打开的 popup 就整键消费。
                let visible_target =
                    visible_side_target(&side_session).unwrap_or(ConversationTarget::Main);
                match decide_exit_key(key, &mut loop_bk.pending_quit) {
                    ExitKeyVerdict::Quit => break,
                    ExitKeyVerdict::ArmConfirm => {
                        // 第一次 Ctrl+C：确认态已置位，并且只停**可见**会话。
                        // 真正的停止在这里发，因为 `decide_exit_key` 是纯函数，
                        // 不碰通道。
                        stop_visible_conversation(
                            &visible_target,
                            is_running.load(std::sync::atomic::Ordering::SeqCst),
                            &mut side_session,
                            &channels,
                        );
                        // 视觉上立刻反映「已确认」：输入行会换成确认提示，等
                        // 下一帧才刷会让用户以为第一下没生效。
                        continue;
                    }
                    ExitKeyVerdict::PassThrough => {
                        // 普通键解除「再按一次退出」的确认态。主视图里
                        // `handle_key` 本来就会做这件事，但旁支的按键路径不经过
                        // 它——两边各留一份就会出现「在旁支里按过 Ctrl+C，之后
                        // 随便敲什么都不会解除确认」。Esc 例外：它在主视图里
                        // 表示「取消当前轮」，不会解除确认。
                        if key.code != KeyCode::Esc {
                            loop_bk.pending_quit = false;
                        }
                    }
                }
                if handle_key_intercepts(
                    key,
                    &mut InterceptContext {
                        popup_stack: &mut popup_stack,
                        loop_bk: &mut loop_bk,
                        history,
                        workdir: &workdir,
                        process_manager: &process_manager,
                        channels: &channels,
                        layout: &layout,
                        model_state: &mut model_state,
                        session_ui: &mut session_ui,
                    },
                ) {
                    continue;
                }
                // 路由顺序是硬约束:先应用级退出/弹窗,再**可见视图**,最后才是
                // 父审批。旁支视图绝不经过主视图的 pending_permission 分支,
                // 否则在旁支里按 Enter 会替父会话批准一次工具调用。
                // 用**此刻**的可见视图判断，而不是本帧开头算出的 `in_side`
                // 快照：旁支帧是在本帧中途才应用的，拿快照路由会让「刚进入
                // 旁支」后的第一个键落进父输入行。spec §6.1 要求按键与粘贴
                // 统一选择当前可见的 InputLine。
                if side_session.in_side() {
                    match handle_side_key(
                        key,
                        &mut side_session,
                        &channels,
                        &mut popup_stack.popup,
                        layout.chunks[INPUT_CHUNK].width,
                    ) {
                        KeyOutcome::Quit => break,
                        _ => {
                            sync_popup(
                                &mut popup_stack.popup,
                                &side_session.input.buffer,
                                PopupScope::Side,
                            );
                            continue;
                        }
                    }
                }
                let history_area = layout.chunks[0];
                let history_text_width =
                    history.text_width(history_area.width, history_area.height);
                if !side_session.in_side()
                    && history.pending_permission_info().is_none()
                    && intercept_side_command(
                        key,
                        input,
                        history,
                        history_text_width,
                        &channels,
                        &mut side_session,
                        side_capable,
                    )
                {
                    // 拦截分支会 `continue`,从而跳过循环末尾那次 `sync_popup`。
                    // 弹窗是按输入缓冲算的:缓冲刚被 `input.clear()` 清空,
                    // 不在这里同步一次,补全面板就会一直挂在屏幕上,看起来
                    // 像命令没执行。旁支命令同样要遵守「弹窗跟随输入」。
                    sync_popup(&mut popup_stack.popup, &input.buffer, PopupScope::Main);
                    continue;
                }
                // 父审批提示显示时，先走「裁决 vs 命令」模式路由。这必须在
                // `handle_key` 之前：那里对 Enter 的处理是「默认批准」，而命令
                // 模式下的 Enter 只执行命令，两者绝不能共用一条分支。
                if history.pending_permission_info().is_some() {
                    match route_parent_approval_key(
                        key,
                        &mut loop_bk.approval_mode,
                        &mut loop_bk.saved_approval_draft,
                        input,
                        history,
                        history_text_width,
                        &mut side_session,
                        &channels,
                        side_capable,
                    ) {
                        ApprovalRoute::Handled(KeyOutcome::Quit) => break,
                        ApprovalRoute::Handled(_) => continue,
                        ApprovalRoute::PassThrough => {}
                    }
                } else {
                    // 审批消失后模式必须复位，否则下一次审批会凭空处于命令模式。
                    loop_bk.approval_mode = crate::tui::side::ApprovalInputMode::Decision;
                    loop_bk.saved_approval_draft = None;
                }
                // `/model` 的列表要反映盘上现状：桌面端或另一个 shell 可能
                // 刚加了一条。只在真的触发 `/model`（直接敲 `/model` 或在命令补全
                // 弹窗里选中了 `model` 并按 Enter）时重读，别的按键不付这个代价
                // （重读要 stat + parse 一个文件）。
                if should_reload_models_for_enter(
                    side_session.in_side(),
                    key,
                    &input.buffer,
                    popup_stack.popup.as_ref(),
                ) {
                    model_state.reload_for_session(
                        &mut session_ui.current_model_ref,
                        config.model_injected,
                    );
                }
                let max_offset = history.max_scroll_offset(history_text_width, history_area.height);
                // 每次按键现算:覆盖刚被 `/effort` 改过,清单也可能被 `/model`
                // 选中新条目——两者都不该缓存住。
                let (current_effort, effort_source) = resolve_effort_state(
                    session_ui.effort_override.as_deref(),
                    model_state.catalog(),
                    session_ui.current_model_ref.as_deref(),
                    config.model_injected,
                );
                match handle_key(
                    key,
                    &mut KeyContext {
                        view: ViewContext {
                            input,
                            history,
                            popup: &mut popup_stack.popup,
                            max_scroll_offset: max_offset,
                            history_width: history_text_width,
                            history_height: history_area.height,
                            input_width: layout.chunks[INPUT_CHUNK].width,
                            cost_tracker: &session_ui.cost_tracker,
                        },
                        runtime: RuntimeContext {
                            channels: &channels,
                            is_running,
                            queued: &mut loop_bk.queued,
                            pending_quit: &mut loop_bk.pending_quit,
                            workdir: &workdir,
                            mcp: &mcp,
                            config,
                            context_inspector,
                        },
                        model: ModelContext {
                            model: &session_ui.current_model,
                            current_model_ref: session_ui.current_model_ref.as_deref(),
                            catalog: model_state.catalog(),
                            current_effort: current_effort.as_deref(),
                            effort_source,
                        },
                    },
                ) {
                    KeyOutcome::Quit => break,
                    KeyOutcome::Submit(_) => {
                        loop_bk.pending_quit = false;
                    }
                    KeyOutcome::ModelSelected(selection) => {
                        // `/model <name>` 已下发:记下用户选中的显示名,供清单
                        // 「← 当前」标记使用;`/model default` 清空(跟随
                        // default_model)。只有命令真的进了 channel 才更新。
                        session_ui.current_model_ref = selection;
                    }
                    KeyOutcome::EffortChanged(effort) => {
                        // `/effort <tier>` 已下发:记下本会话覆盖。driver 收到的
                        // 就是这个值,故 TUI 侧不需要回读;下发失败的档位会被
                        // driver 以 `Notice` 告知(渲染在状态行)。
                        session_ui.effort_override = effort;
                    }
                    KeyOutcome::OpenModelPicker(kind) => {
                        popup_stack.model_picker = Some(match kind {
                            ModelPickerKind::Session => ModelPicker::new_session(
                                model_state.catalog(),
                                session_ui.current_model_ref.as_deref(),
                            ),
                            ModelPickerKind::Default
                            | ModelPickerKind::Subagent
                            | ModelPickerKind::SubagentRole(_) => {
                                ModelPicker::new(kind, model_state.catalog())
                            }
                            ModelPickerKind::SubagentRoles => {
                                ModelPicker::new_subagent_roles(model_state.catalog(), true)
                            }
                        });
                    }
                    KeyOutcome::OpenModelWizard => {
                        popup_stack.model_wizard = Some(
                            crate::tui::model_wizard::ModelWizard::new(model_state.catalog()),
                        );
                        popup_stack.model_probe = None;
                    }
                    KeyOutcome::OpenAgentDetail(task_id) => {
                        if let Ok(socket) = crate::runtime_socket_for(&workdir) {
                            popup_stack.subagent_children = subagent_children_at(&socket);
                        }
                        open_agent_detail(
                            &mut popup_stack.runtime_popup,
                            &popup_stack.subagent_children,
                            task_id,
                        );
                        reconcile_open_agents(&mut popup_stack);
                    }
                    KeyOutcome::OpenKanban => {
                        popup_stack.runtime_popup =
                            RuntimePopup::Kanban(Box::new(KanbanPopup::new_loading()));
                        loop_bk.kanban.open();
                        // 复用定时轮询那条路径：`open()` 已把 `last_poll` 置空，
                        // 这里立刻判定就会派发第一次拉取。手写一份重复的
                        // 「置标志 / 记时刻 / 起任务」逻辑只会和它悄悄走散。
                        poll_kanban_if_due(
                            &mut loop_bk.kanban,
                            &popup_stack.runtime_popup,
                            &workdir,
                        );
                    }
                    KeyOutcome::None => {}
                }
                // After any key, sync popup state with the (possibly modified) buffer
                sync_popup(&mut popup_stack.popup, &input.buffer, PopupScope::Main);
            }
            Some(Event::Paste(text)) => {
                // 向导开着时粘贴落进它当前那一步的编辑器，绝不进提示符。
                if let Some(wizard) = popup_stack.model_wizard.as_mut() {
                    wizard.insert_paste(&text);
                    continue;
                }
                if popup_stack.model_picker.is_some() {
                    // 选择器没有编辑器；粘贴不能在取消后变成待发送的聊天草稿。
                    continue;
                }
                // Typing a message into an open subagent detail owns the paste:
                // it must land in the detail's compose field, never the main
                // prompt, or the user's bytes would leak into the wrong view.
                // Checked after the modals above: a picker/wizard overlay sits
                // on top of a hidden detail and must absorb the paste first.
                if popup_stack.runtime_popup.route_agents_compose_paste(&text) {
                    continue;
                }
                // 粘贴也必须按**可见会话**路由（spec §6.1）。旁支里把字节写进
                // 父 input 是「粘贴一条 /back 结果父草稿变了」的直接原因；而走
                // 父 `handle_paste` 还会被父的待审批守卫整条挡掉——旁支的粘贴
                // 与父审批无关，用户的字节不该因为别处的审批消失。
                if side_session.in_side() {
                    handle_side_paste(text, &mut side_session, &mut popup_stack.popup);
                } else {
                    handle_paste(
                        text,
                        input,
                        history,
                        &popup_stack.runtime_popup,
                        &mut loop_bk.pending_quit,
                        &mut popup_stack.popup,
                        loop_bk.approval_mode,
                    );
                }
            }
            Some(Event::Mouse(mouse)) => {
                handle_mouse(
                    mouse,
                    &layout,
                    &mut popup_stack.runtime_popup,
                    history,
                    &loop_bk.task_registry,
                    &loop_bk.process_snapshots,
                    &loop_bk.process_outputs,
                    &mut loop_bk.pending_quit,
                );
            }
            _ => {}
        }
    }

    // 观察线程随事件循环结束一起收掉。用阻塞版：本函数就在阻塞线程上跑
    // （`run_tui` 由 `spawn_blocking` 承载），没有 reactor 可供 spawn_blocking。
    // 只 `drop` 也能让线程退出，但那就把「线程真的停了」变成退出路径上的猜测。
    if let Some(lease) = settings_lease.take() {
        lease.shutdown_blocking();
    }
    // The snapshot poller must not outlive the view it feeds. It checks its stop
    // flag between blocking IPC calls, so this returns promptly without joining.
    popup_stack.trace_runtime.stop_background();

    // Messages submitted during the last turn never got their chance to run.
    // Return the count so the caller can report the loss after the terminal is
    // restored (anything printed while the alternate screen is up is erased).
    Ok(loop_bk.queued.len())
}

/// Top-level runtime popup: a Bash-tasks tab and a managed-processes tab,
/// switched with Tab. Wraps the per-tab popup state machines.
/// Pick the tab Ctrl+P lands on, given what is actually running.
///
/// Bash work outranks managed processes, which outrank subagents: the first
/// tab with a live count wins, and an empty board still opens Bash so Ctrl+P is
/// never a no-op. Subagents only take the landing when they are the *only*
/// thing running (e.g. the root is waiting on its children and nothing else is
/// in flight). This pins `(0,0,2) -> Agents`, `(1,0,2) -> BashTasks`,
/// `(0,1,2) -> Processes`, and the all-empty case to BashTasks.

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
fn handle_mouse(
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
                    .map(|t| super::bash_popup::detail_line_count(t, history_area.width))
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
fn route_event(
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
                let exp = input
                    .get("expected_timeout_sec")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(120) as u32;
                registry.on_tool_call(id, name, cmd, exp);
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

#[derive(Debug, PartialEq, Eq)]
enum KeyOutcome {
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

fn starts_with_multi_segment_absolute_path(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .is_some_and(|token| token.starts_with('/') && token.matches('/').count() >= 2)
}

/// `handle_key_intercepts` 要碰的那几样东西。
///
/// 打包的理由和 `KeyContext` 一样：这些引用总是一起出现，散在参数表里
/// 只会让调用点变成一长串位置参数。
struct InterceptContext<'a> {
    popup_stack: &'a mut PopupStack,
    loop_bk: &'a mut LoopBookkeeping,
    history: &'a mut HistoryState,
    workdir: &'a std::path::Path,
    process_manager: &'a yi_agent_tools::ProcessManager,
    channels: &'a TuiChannels,
    layout: &'a LayoutInfo,
    /// 模型清单状态。向导与选择器都要读它判断撞车/预选，写入后还要重读。
    model_state: &'a mut ModelState,
    /// 会话内的模型选择。`Session` 面板切模型时要同步这里：它是下一次打开
    /// 面板时的「当前」标记来源。
    session_ui: &'a mut SessionUi,
}

/// 按键的前置拦截：Ctrl+P、运行时弹窗路由、启动提示。
///
/// 返回 `true` 表示这一键已被消费，调用方应当直接进入下一轮循环。
///
/// 这三段之所以单独成函数：它们都是「这个键归谁处理」的判定，不碰
/// `session_ui`/`input`，返回值就是全部副作用之外的信息。留在 `run_loop`
/// 里会让真正的主按键处理淹没在拦截逻辑后面。
/// 应用级退出键的裁决结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitKeyVerdict {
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
fn decide_exit_key(key: KeyEvent, pending_quit: &mut bool) -> ExitKeyVerdict {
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
fn stop_visible_conversation(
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

fn handle_key_intercepts(key: KeyEvent, ctx: &mut InterceptContext<'_>) -> bool {
    let InterceptContext {
        popup_stack,
        loop_bk,
        history,
        workdir,
        process_manager,
        channels,
        layout,
        model_state,
        session_ui,
    } = ctx;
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
        let command = handle_wizard_action(
            key_action,
            model_state.catalog(),
            model_state.path(),
            &mut popup_stack.model_probe,
            history,
            layout.chunks[0].width,
        );
        if let Some(command) = command {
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
                            Some(PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles)) => {
                                transition =
                                    PickerTransition::OpenSubpicker(ModelPickerKind::SubagentRoles);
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
                            Some(PickerItem::Role { role, .. }) => PickerTransition::OpenSubpicker(
                                ModelPickerKind::SubagentRole(*role),
                            ),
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
                                    ModelPickerKind::Session | ModelPickerKind::SubagentRoles => {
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
            let _ = tokio::runtime::Handle::current()
                .block_on(process_manager.kill(yi_agent_tools::ProcessSelector::Id(process_id)));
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
    // Dismiss the failure notice on any key. Deliberately no
    // `continue`: a popup that consumed the first character typed
    // would silently corrupt what the user was writing, far worse
    // than the nuisance it reports, so the key clears the alert and
    // still reaches the input handling below.
    popup_stack.runtime_notice_popup = None;
    false
}

/// 一次按键处理需要的全部「环境」。
///
/// 分组依据是实测的使用频次：高频且互相纠缠的（history/input/popup/尺寸）
/// 放 `View`；只读的运行时依赖放 `Runtime`；模型选择放 `Model`。
/// 主视图里敲旁支命令（`/side`、`/btw`、`/back`、`/side-close`）的拦截。
///
/// 必须在 `handle_key` **之前**:那里会把回车当成一次普通提交投进主 `input`
/// 通道,于是运行中的父会话会被插话打断——正是旁支要避免的事。这里只拦
/// 「首 token 是旁支命令」的回车,其余按键与其它斜杠命令原样放行。
#[allow(clippy::too_many_arguments)]

struct KeyContext<'a> {
    view: ViewContext<'a>,
    runtime: RuntimeContext<'a>,
    model: ModelContext<'a>,
}

struct ViewContext<'a> {
    input: &'a mut InputLine,
    history: &'a mut HistoryState,
    popup: &'a mut Option<CommandPopup>,
    max_scroll_offset: usize,
    history_width: u16,
    history_height: u16,
    /// Width the input card reserves (`layout.chunks[INPUT_CHUNK].width` in
    /// production). Used for visual Up/Down movement so the cursor's wrapped
    /// row matches the one the renderer draws.
    input_width: u16,
    cost_tracker: &'a CostTracker,
}

struct RuntimeContext<'a> {
    channels: &'a TuiChannels,
    is_running: &'a std::sync::Arc<std::sync::atomic::AtomicBool>,
    queued: &'a mut crate::tui::queued::DeliveredInterjections,
    pending_quit: &'a mut bool,
    workdir: &'a std::path::Path,
    mcp: &'a std::sync::Arc<yi_agent_mcp::McpManager>,
    config: &'a TuiConfigSnapshot,
    /// `/context` 的只读快照句柄；`None` 表示宿主未装配。
    context_inspector: Option<&'a std::sync::Arc<yi_agent_core::ContextInspector>>,
}

struct ModelContext<'a> {
    model: &'a str,
    /// 用户选中的清单显示名（`None` = 跟随清单 default_model）。
    current_model_ref: Option<&'a str>,
    catalog: &'a yi_agent_runtime::models::ModelCatalog,
    /// 当前生效 effort 与来源（run_loop 维护；见 `EffortSource`）。
    current_effort: Option<&'a str>,
    effort_source: EffortSource,
}

fn handle_key(key: KeyEvent, ctx: &mut KeyContext<'_>) -> KeyOutcome {
    // Check if there's a pending permission request. Clone the small fields
    // we need so the immutable borrow ends before we mutate history.
    let pending_permission = ctx.view.history.pending_permission_info().map(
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
                ctx.view.history.toggle_pending_permission_expanded();
                return KeyOutcome::None;
            }
            let decision = match key.code {
                KeyCode::Char('1') => Some(yi_agent_core::permission::Decision::AllowOnce),
                KeyCode::Char('2') => Some(yi_agent_core::permission::Decision::AlwaysAllowTool),
                KeyCode::Char('3') => prefix_suggestion
                    .as_deref()
                    .map(|p| yi_agent_core::permission::Decision::AlwaysAllowPrefix(p.to_string())),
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
                let _ = ctx.runtime.channels.decision.blocking_send((request_id, d));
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
            if ctx.view.popup.is_some() {
                *ctx.view.popup = None;
                return KeyOutcome::None;
            }
            if ctx
                .runtime
                .is_running
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                // Cancellation is idempotent; coalesce repeated Esc presses.
                let _ = ctx.runtime.channels.interrupt.try_send(());
            }
            return KeyOutcome::None;
        }
        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
            if *ctx.runtime.pending_quit {
                return KeyOutcome::Quit;
            }
            *ctx.runtime.pending_quit = true;
            if ctx
                .runtime
                .is_running
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                let _ = ctx.runtime.channels.interrupt.blocking_send(());
            }
            return KeyOutcome::None;
        }
        KeyCode::Char('q') if key.modifiers == KeyModifiers::CONTROL => {
            return KeyOutcome::Quit;
        }
        KeyCode::Char('o') if key.modifiers == KeyModifiers::CONTROL => {
            *ctx.runtime.pending_quit = false;
            ctx.view.history.toggle_fold_selected();
            return KeyOutcome::None;
        }
        KeyCode::Up if key.modifiers == KeyModifiers::SHIFT => {
            *ctx.runtime.pending_quit = false;
            ctx.view.history.select_up();
            return KeyOutcome::None;
        }
        KeyCode::Down if key.modifiers == KeyModifiers::SHIFT => {
            *ctx.runtime.pending_quit = false;
            ctx.view.history.select_down();
            return KeyOutcome::None;
        }
        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
            *ctx.runtime.pending_quit = false;
            ctx.view.history.scroll_up(10, ctx.view.max_scroll_offset);
            return KeyOutcome::None;
        }
        KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => {
            *ctx.runtime.pending_quit = false;
            ctx.view.history.scroll_down(10);
            return KeyOutcome::None;
        }
        _ => {}
    }

    // Any other key cancels pending quit
    *ctx.runtime.pending_quit = false;

    // Popup-specific key handling (when popup is active)
    if ctx.view.popup.is_some() {
        match key.code {
            KeyCode::Up => {
                if let Some(p) = ctx.view.popup.as_mut() {
                    p.move_up();
                }
                return KeyOutcome::None;
            }
            KeyCode::Down => {
                if let Some(p) = ctx.view.popup.as_mut() {
                    p.move_down();
                }
                return KeyOutcome::None;
            }
            KeyCode::Tab => {
                // Complete the selected command name into the input buffer
                if let Some(p) = ctx.view.popup.as_ref()
                    && let Some(cmd) = p.selected()
                {
                    ctx.view.input.set_text(format!("/{}", cmd.name()));
                }
                *ctx.view.popup = None;
                return KeyOutcome::None;
            }
            KeyCode::Enter => {
                // Execute the selected command. The popup now yields a
                // `Completion`; resolve it back through `from_name` so the
                // executed command is exactly the one that was drawn.
                if let Some(p) = ctx.view.popup.as_ref() {
                    let selected = p
                        .selected()
                        .and_then(|completion| SlashCommand::from_name(completion.name()));
                    if let Some(cmd) = selected {
                        // Check if buffer has args (text after command name)
                        let buffer = &ctx.view.input.buffer;
                        let cmd_full = format!("/{}", cmd.name());
                        let args = if buffer.len() > cmd_full.len() {
                            Some(&buffer[cmd_full.len()..])
                        } else {
                            None
                        };
                        let args_str = args.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                        *ctx.view.popup = None;
                        ctx.view.input.clear();
                        return execute_slash_command(
                            cmd,
                            args_str,
                            ctx.view.history,
                            ctx.view.history_width,
                            ctx.view.cost_tracker,
                            &ctx.runtime.channels.input,
                            &ctx.runtime.channels.interrupt,
                            &ctx.runtime.channels.kill,
                            &ctx.runtime.channels.control,
                            ctx.runtime.workdir,
                            ctx.runtime.queued,
                            ctx.runtime.mcp,
                            ctx.runtime.config,
                            ctx.model.model,
                            ctx.model.current_model_ref,
                            ctx.model.catalog,
                            ctx.model.current_effort,
                            ctx.model.effort_source,
                            ctx.runtime.context_inspector,
                        );
                    } else {
                        // No command selected (empty filter) — show error
                        // Not routed through `DeliveredInterjections`: this text never
                        // reaches the agent, so queuing it would make it look
                        // like a pending prompt.
                        let text = ctx.view.input.take_submitted();
                        *ctx.view.popup = None;
                        ctx.view.history.push(
                            HistoryCell::Separator {
                                label: Some(format!("未知命令: {}", text)),
                            },
                            ctx.view.history_width,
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
            if !ctx
                .view
                .input
                .move_up_visual(ctx.view.input_width, INPUT_PREFIX_WIDTH)
            {
                ctx.view.history.scroll_up(1, ctx.view.max_scroll_offset);
            }
            return KeyOutcome::None;
        }
        KeyCode::Down if key.modifiers.is_empty() => {
            if !ctx
                .view
                .input
                .move_down_visual(ctx.view.input_width, INPUT_PREFIX_WIDTH)
            {
                ctx.view.history.scroll_down(1);
            }
            return KeyOutcome::None;
        }
        KeyCode::PageUp if key.modifiers.is_empty() => {
            ctx.view
                .history
                .scroll_page_up(ctx.view.history_height, ctx.view.max_scroll_offset);
            return KeyOutcome::None;
        }
        KeyCode::PageDown if key.modifiers.is_empty() => {
            ctx.view.history.scroll_page_down(ctx.view.history_height);
            return KeyOutcome::None;
        }
        KeyCode::Home if key.modifiers.is_empty() => {
            ctx.view
                .history
                .scroll_to_top(ctx.view.history_width, ctx.view.history_height);
            return KeyOutcome::None;
        }
        KeyCode::End if key.modifiers.is_empty() => {
            ctx.view.history.scroll_to_bottom();
            return KeyOutcome::None;
        }
        _ => {}
    }

    // Input handling
    match ctx.view.input.handle_key(key) {
        InputAction::Submit => {
            let text = ctx.view.input.take_submitted();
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
                    *ctx.view.popup = None;
                    return execute_slash_command(
                        cmd,
                        args,
                        ctx.view.history,
                        ctx.view.history_width,
                        ctx.view.cost_tracker,
                        &ctx.runtime.channels.input,
                        &ctx.runtime.channels.interrupt,
                        &ctx.runtime.channels.kill,
                        &ctx.runtime.channels.control,
                        ctx.runtime.workdir,
                        ctx.runtime.queued,
                        ctx.runtime.mcp,
                        ctx.runtime.config,
                        ctx.model.model,
                        ctx.model.current_model_ref,
                        ctx.model.catalog,
                        ctx.model.current_effort,
                        ctx.model.effort_source,
                        ctx.runtime.context_inspector,
                    );
                } else {
                    // Unknown slash command
                    // Not routed through `DeliveredInterjections`: a slash command is a
                    // local action, not a prompt for the agent.
                    *ctx.view.popup = None;
                    ctx.view.history.push(
                        HistoryCell::Separator {
                            label: Some(format!("未知命令: {}", text)),
                        },
                        ctx.view.history_width,
                    );
                    return KeyOutcome::None;
                }
            }
            *ctx.view.popup = None;
            use crate::tui::queued::SubmitOutcome;
            match ctx.runtime.queued.submit(text.clone()) {
                SubmitOutcome::Sent => {
                    ctx.view.history.push(
                        HistoryCell::UserMessage { text: text.clone() },
                        ctx.view.history_width,
                    );
                    let _ = ctx.runtime.channels.input.try_send(text.clone());
                }
                SubmitOutcome::Queued => {
                    // 已投递给 driver，由它在本轮下一次 provider 请求前折进上下文。
                    // 在收到 core 回执前，它一直留在预览区（"已送达，待生效"）。
                    if ctx.runtime.channels.input.try_send(text.clone()).is_err() {
                        // 通道满或已关闭：把文本放回输入框，不做静默丢弃。
                        // 此处 `text` 是 String（非对 input 的借用），故可变借 input 合法。
                        ctx.view.input.insert_str(&text);
                        ctx.view.history.push(
                            HistoryCell::Separator {
                                label: Some(format!(
                                    "追加未送达（通道已满 {}），已退回输入框",
                                    crate::tui::queued::DeliveredInterjections::CAPACITY
                                )),
                            },
                            ctx.view.history_width,
                        );
                    }
                }
                SubmitOutcome::Rejected => {
                    // 文本已被 take_submitted 取走,必须退回,否则静默丢失。
                    // 此处 `text` 是 String(非对 input 的借用),故可变借 input 合法。
                    ctx.view.input.insert_str(&text);
                    ctx.view.history.push(
                        HistoryCell::Separator {
                            label: Some(format!(
                                "待生效追加已达上限 ({})，本条未投递，已退回输入框",
                                crate::tui::queued::DeliveredInterjections::CAPACITY
                            )),
                        },
                        ctx.view.history_width,
                    );
                }
            }
            KeyOutcome::Submit(text)
        }
        _ => KeyOutcome::None,
    }
}

/// 应用两条追加生命周期事件（收据 / 回推）。
///
/// **必须在回合结束分支之前调用**：`InterjectionsReturned` 由 core 在
/// `Cancelled`/`Done` **之前**发出（D15 顺序不变量），若让回合结束分支先跑，
/// 回推的文本就再也无人接收了——这正是本设计要修掉的"文本静默丢失"。
fn apply_interjection_event(
    event: &AgentEvent,
    queued: &mut crate::tui::queued::DeliveredInterjections,
    input: &mut InputLine,
    history: &mut HistoryState,
    width: u16,
) {
    match event {
        AgentEvent::InterjectionAccepted { .. } => queued.on_receipt(),
        AgentEvent::InterjectionsReturned { items } => {
            let restored = queued.take_returned(items.len());
            if restored.is_empty() {
                return;
            }
            // 输入框是单行的；一批回推用换行连接，`wrap_input_buffer` 会折行。
            for (i, text) in restored.iter().enumerate() {
                if i > 0 {
                    input.insert_str("\n");
                }
                input.insert_str(text);
            }
            history.push(
                HistoryCell::Separator {
                    label: Some(format!("{} 条追加未生效，已退回输入框", restored.len())),
                },
                width,
            );
        }
        _ => {}
    }
}

fn handle_paste(
    text: String,
    input: &mut InputLine,
    history: &HistoryState,
    runtime_popup: &RuntimePopup,
    pending_quit: &mut bool,
    popup: &mut Option<CommandPopup>,
    approval_mode: crate::tui::side::ApprovalInputMode,
) {
    // 审批提示可见时，裁决模式不接受文字（粘贴等于没发生），但**命令模式
    // 必须接受**：那个模式的全部意义就是让用户敲一条命令。把粘贴一并挡掉，
    // 命令模式就成了「只能逐字符手打」的半残输入，粘贴进来的 `/side`
    // 会静默消失。
    let command_mode = approval_mode == crate::tui::side::ApprovalInputMode::Command;
    if runtime_popup.blocks_text_input()
        || (history.pending_permission_info().is_some() && !command_mode)
    {
        return;
    }

    input.insert_str(&text);
    *pending_quit = false;
    sync_popup(popup, &input.buffer, PopupScope::Main);
}

/// Synchronize popup state with the current input buffer.
/// Shows popup when buffer starts with '/' and cursor is in command name region.
/// Hides popup otherwise.
fn sync_popup(popup: &mut Option<CommandPopup>, buffer: &str, scope: PopupScope) {
    // 切视图后旧候选必须作废：候选是按视图生成的，留着上一份就等于「显示的
    // 候选来自另一个输入分支」。`scope()` 不同就直接重建。
    if popup.as_ref().is_some_and(|p| p.scope() != scope) {
        *popup = None;
    }
    if let Some(filter_text) = buffer.strip_prefix('/') {
        // Check if we're still in the command name region (no space yet)
        let in_name_region = !buffer.contains(' ');
        if in_name_region {
            if let Some(p) = popup.as_mut() {
                p.filter(filter_text);
            } else {
                let mut p = CommandPopup::with_scope(scope);
                p.filter(filter_text);
                *popup = Some(p);
            }
        } else {
            // Space found — dismiss popup (entering arg mode)
            *popup = None;
        }
    } else {
        *popup = None;
    }
}

/// 把 `Session` 面板里选中的模型下发给 driver，并同步本会话的选中项。
///
/// 只有命令真的进了 channel 才改 `session_ui.current_model_ref`：反过来会让
/// 面板的「当前」标记谎报一个 driver 从未收到的切换。
///
/// 用 `try_send` 而不是 `blocking_send`：这个函数跑在按键路径上，driver 卡住
/// 时宁可丢掉这一条让用户重试，也不能冻结界面。
fn dispatch_session_model_switch(
    selection: Option<String>,
    channel: &tokio::sync::mpsc::Sender<crate::DriverControl>,
    session_ui: &mut SessionUi,
    history: &mut HistoryState,
    width: u16,
) {
    match channel.try_send(crate::DriverControl::SetModel(selection.clone())) {
        Ok(()) => session_ui.current_model_ref = selection,
        Err(_) => history.push(
            HistoryCell::Separator {
                label: Some("模型切换未下发（driver 未就绪），请重试".to_string()),
            },
            width,
        ),
    }
}

/// 把一条选择器条目渲染成一行显示文本。
///
/// 纯函数：`render_model_picker` 用它，测试也直接用它，避免「测试断言的字面量」
/// 与「渲染真正输出的字面量」两处各写一遍而悄悄漂移。
///
/// 标记用方括号 `[当前]`/`[默认]`/`[子 agent]`——这是选择器唯一的模型清单画法，
/// 不要再引入第二套词汇。

/// Render the current effective effort and its source for `/effort` (no args).
fn render_effort_status(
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
fn handle_effort_command(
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
fn handle_model_command(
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

/// Execute a slash command locally (does not send to agent).
#[allow(clippy::too_many_arguments)]
fn execute_slash_command(
    cmd: SlashCommand,
    args: Option<String>,
    history: &mut HistoryState,
    width: u16,
    cost: &CostTracker,
    _input_tx: &tokio::sync::mpsc::Sender<String>,
    _interrupt_tx: &tokio::sync::mpsc::Sender<()>,
    _kill_tx: &tokio::sync::mpsc::Sender<String>,
    control_tx: &tokio::sync::mpsc::Sender<crate::DriverControl>,
    workdir: &std::path::Path,
    queued: &mut crate::tui::queued::DeliveredInterjections,
    mcp: &std::sync::Arc<yi_agent_mcp::McpManager>,
    config: &TuiConfigSnapshot,
    current_model: &str,
    // 用户选中的清单显示名（`None` = 跟随清单 default_model）。
    current_model_ref: Option<&str>,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    // 本会话的 effort 覆盖 / 当前生效值与来源。由 run_loop 维护并在每次
    // `Notice`/`SetReasoningEffort` 后更新（driver 是权威，TUI 只回显）。
    current_effort: Option<&str>,
    effort_source: EffortSource,
    // `/context` 的只读快照句柄；`None` 时命令只提示「暂无法读取」。
    context_inspector: Option<&std::sync::Arc<yi_agent_core::ContextInspector>>,
) -> KeyOutcome {
    match cmd {
        SlashCommand::Quit => KeyOutcome::Quit,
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
                    text: help_text(args.as_deref()),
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
                let mut text = config.render(current_model);
                if config.focus_degraded && config.notification_condition == "unfocused" {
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
        SlashCommand::Model => {
            // 清单是机器级全局文件（`~/.yi-agent/models.json`）；与 app-server 同口径，
            // 只在命令这一刻读。带参切换收在 `handle_model_command`，清单经参数注入，
            // 测试不碰进程级 HOME。
            // 子命令与裸命令都要开模态，而模态活在 `PopupStack` 里（本函数看不
            // 到），所以只回意图信号，由 run_loop 打开。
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
            // 与 `/model` 同形状：清单相关的判定（当前条目默认档）已经由
            // run_loop 解析成 `current_effort`/`effort_source` 传进来，
            // 这里只负责校验 + 下发 + 打印状态。
            // 条目选择与 `current_effort` 同一条规则：会话覆盖 > 注入 > 清单默认。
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
                // 回报**本次要写入的档位**（`None` = 清覆盖），供 run_loop 维护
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
        SlashCommand::Agents => {
            let text = match daemon_agents_summary(workdir, args.as_deref()) {
                Ok(summary) => summary,
                Err(error) => format!("无法读取本地 daemon runtime: {error}"),
            };
            history.push(HistoryCell::Markdown { text }, width);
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
        SlashCommand::Daemon => {
            let label = match crate::tui::slash::parse_daemon_args(args.as_deref().unwrap_or("")) {
                Ok(action) => {
                    let result = crate::runtime_socket_for(workdir)
                        .map_err(|error| error.to_string())
                        .and_then(|socket| match action {
                            crate::tui::slash::DaemonAction::Status => daemon_status_at(&socket),
                            crate::tui::slash::DaemonAction::Stop => daemon_stop_at(&socket),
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
                    let snapshot = super::kanban_client::fetch_board(workdir);
                    let text = crate::tui::slash::render_kanban_list_summary(&snapshot, show_all);
                    history.push(HistoryCell::Markdown { text }, width);
                    KeyOutcome::None
                }
                Ok(KanbanSlashAction::Switch(enabled)) => {
                    let label = match super::kanban_client::set_project_switch(workdir, enabled) {
                        Ok(message) => message,
                        Err(error) => error,
                    };
                    history.push(HistoryCell::Separator { label: Some(label) }, width);
                    KeyOutcome::None
                }
                Ok(KanbanSlashAction::MergeRequest { card_id }) => {
                    let label = match super::kanban_client::request_merge(workdir, &card_id) {
                        Ok(message) => message,
                        Err(error) => error,
                    };
                    history.push(HistoryCell::Separator { label: Some(label) }, width);
                    KeyOutcome::None
                }
                Ok(KanbanSlashAction::MergeCancel { card_id }) => {
                    let label = match super::kanban_client::cancel_merge(workdir, &card_id) {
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
                    let label = match super::kanban_client::recover_merge(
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
                Ok((task_id, message)) => match daemon_user_message(workdir, task_id, message) {
                    Ok(message) => message,
                    Err(error) => format!("无法发送用户指令: {error}"),
                },
                Err(error) => error,
            };
            history.push(HistoryCell::Separator { label: Some(label) }, width);
            KeyOutcome::None
        }
    }
}

/// Build the popup widget for rendering.
///
/// `height` is the popup's row budget, borders included -- the area the layout
/// actually gave us, which a squeezed terminal can make smaller than the popup
/// asked for. Only the windowed commands are drawn; the renderer clips the
/// rest, so rendering the whole list would hide the highlighted row once the
/// selection scrolls past the visible rows.
fn build_popup_with<'a>(popup: &'a CommandPopup, height: u16, theme: TuiTheme) -> Paragraph<'a> {
    let content_height = height.saturating_sub(2) as usize;
    let window = popup.visible(content_height);
    let window_start = popup.window_start(content_height);
    let lines: Vec<Line<'a>> = window
        .iter()
        .enumerate()
        .map(|(i, cmd)| {
            let arguments = SlashCommand::from_name(cmd.name())
                .and_then(|resolved| resolved.argument_usage())
                .map(|usage| format!(" {usage}"))
                .unwrap_or_default();
            let name = format!("/{}{}", cmd.name(), arguments);
            let desc = cmd.description();
            let is_selected = window_start + i == popup.selected_index();
            let style = if is_selected {
                Style::new().bg(theme.sel_bg).fg(theme.sel_fg)
            } else {
                Style::new()
            };
            Line::styled(format!("  {:<12} {}", name, desc), style)
        })
        .collect();

    Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title("命令"))
}

/// The input card, painted for `theme`.
///
/// The card is a contiguous band of `input_bg` three or more rows tall: one
/// blank padding row, the input itself (one or more rows), and one blank
/// padding row. The padding rows carry no characters, so selecting only the
/// middle row with the terminal's native selection copies clean text.
///
/// The foreground is explicit because `input_bg` is a fixed gray in both
/// themes: leaving text at the terminal default would be unreadable when a
/// dark terminal is forced to `YI_AGENT_THEME=light` and vice versa.
fn build_input_line_with(
    input: &InputLine,
    pending_quit: bool,
    area_width: u16,
    area_height: u16,
    theme: TuiTheme,
) -> Paragraph<'static> {
    let prefix = Span::styled(
        "> ",
        Style::new().add_modifier(Modifier::BOLD | Modifier::DIM),
    );
    if pending_quit {
        // Ride the same three-row card: collapsing to one row would make the
        // whole frame jump on Ctrl+C.
        return Paragraph::new(Text::from(vec![
            Line::from(""),
            Line::from(vec![
                prefix,
                Span::styled("再按 Ctrl+C 退出", Style::new().fg(theme.warn)),
            ]),
            Line::from(""),
        ]))
        .style(Style::new().bg(theme.input_bg).fg(theme.fg));
    }
    let (lines, cursor_row) =
        wrap_input_buffer_with_cursor(&input.buffer, input.cursor, &prefix, area_width);
    let visible_rows = area_height.saturating_sub(INPUT_CARD_PADDING * 2).max(1) as usize;
    let window = visible_input_window(&lines, cursor_row, visible_rows);
    let mut padded = Vec::with_capacity(window.len() + 2);
    padded.push(Line::from(""));
    padded.extend(window.iter().cloned());
    padded.push(Line::from(""));
    Paragraph::new(Text::from(padded)).style(Style::new().bg(theme.input_bg).fg(theme.fg))
}

/// Slice `lines` to at most `visible_rows` so the row holding `cursor_row` is
/// always inside the rendered window.
///
/// When the wrapped input exceeds the card's text viewport, anchoring the
/// window to `cursor_row` scrolls earlier lines off the top as the user types
/// at the bottom, and scrolls back up when the cursor moves toward the start.
fn visible_input_window<'a>(
    lines: &'a [Line<'static>],
    cursor_row: usize,
    visible_rows: usize,
) -> &'a [Line<'static>] {
    if lines.len() <= visible_rows || visible_rows == 0 {
        return lines;
    }
    let clamped_cursor = cursor_row.min(lines.len().saturating_sub(1));
    let start = (clamped_cursor + 1).saturating_sub(visible_rows);
    let end = (start + visible_rows).min(lines.len());
    &lines[start..end]
}

/// Number of terminal lines the input card occupies, including its two padding
/// rows.
fn compute_input_height(input: &InputLine, pending_quit: bool, area_width: u16) -> u16 {
    if pending_quit {
        return INPUT_CARD_PADDING * 2 + 1;
    }
    // Derive the height from the exact same wrapping the renderer uses. A
    // `div_ceil(width)` estimate was wrong for explicit newlines and for
    // per-character wrapping, and a too-small height silently hides the
    // overflow rows (the terminal only reserves `height` rows for the input).
    let prefix = Span::raw("> ");
    let lines = wrap_input_buffer(&input.buffer, input.cursor, &prefix, area_width).len() as u16;
    lines + INPUT_CARD_PADDING * 2
}

/// Pre-computed screen layout, shared between the draw closure and the mouse
/// handler so hit-testing uses the exact same chunk rects that were rendered.
#[derive(Clone, Debug)]
struct LayoutInfo {
    /// Vertical chunks: [0]=history, [1]=popup, [2]=status, [3]=queued,
    /// [4]=input card.
    ///
    /// The input card carries its own padding rows, so there is no separate
    /// blank gap above it any more.
    chunks: Vec<ratatui::layout::Rect>,
}

/// Index of the input card chunk in [`LayoutInfo::chunks`].
const INPUT_CHUNK: usize = 4;

/// Compute the screen layout from the current terminal size and widget state.
fn compute_layout(
    area: ratatui::layout::Rect,
    input: &InputLine,
    pending_quit: bool,
    popup: &Option<CommandPopup>,
    queued_height: u16,
) -> LayoutInfo {
    let input_width = area.width;
    // Cap the text rows, not the card: the two padding rows are always present
    // so the card keeps its shape once the input starts wrapping a lot.
    let max_height = INPUT_MAX_TEXT_LINES + INPUT_CARD_PADDING * 2;
    let input_height = compute_input_height(input, pending_quit, input_width).min(max_height);
    let popup_height = popup
        .as_ref()
        .map(|p| p.height(area.height) as u16)
        .unwrap_or(0);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),                // history
            Constraint::Length(popup_height),  // popup (0 when none)
            Constraint::Length(1),             // status bar
            Constraint::Length(queued_height), // queued preview
            Constraint::Length(input_height),  // input card (padding included)
        ])
        .split(area);

    LayoutInfo {
        chunks: chunks.to_vec(),
    }
}

/// Blank padding rows above and below the input text inside the input card.
///
/// The card is deliberately more than one row tall so it reads as a card rather
/// than a stripe. The padding carries no characters, so terminal-native
/// selection over just the middle row copies clean text.
const INPUT_CARD_PADDING: u16 = 1;

/// Maximum number of text rows the input card shows before it stops growing.
const INPUT_MAX_TEXT_LINES: u16 = 6;

/// Width of the `"> "` prefix on the first input row.
const INPUT_PREFIX_WIDTH: usize = 2;

/// Wrap the input buffer into multiple `Line`s so all typed text is visible.
///
/// Only the first line carries the `"> "` prefix. Continuation lines start at
/// column 0 with **no** indent: the two-space indent used to align the cursor
/// column, but it leaked into every copied line as leading whitespace, and
/// terminals do not trim leading spaces on copy. The ragged left edge is the
/// price of clean copy.
///
/// Wrapping is character-based using unicode display width (so CJK / wide chars
/// work). Because the first line is narrower by the prefix, the two row kinds
/// have different capacities.
///
/// The character at `cursor` (byte offset) is rendered with reverse video so
/// the user can see the cursor.
fn wrap_input_buffer(
    buffer: &str,
    cursor: usize,
    prefix: &Span<'static>,
    area_width: u16,
) -> Vec<Line<'static>> {
    wrap_input_buffer_with_cursor(buffer, cursor, prefix, area_width).0
}

/// Like [`wrap_input_buffer`], also returning the 0-based wrapped row index
/// containing `cursor` so the input card can scroll its viewport to keep the
/// cursor visible.
fn wrap_input_buffer_with_cursor(
    buffer: &str,
    cursor: usize,
    prefix: &Span<'static>,
    area_width: u16,
) -> (Vec<Line<'static>>, usize) {
    // Reverse video instead of a hardcoded white block: REVERSED is resolved by
    // the terminal against its own background, so the cursor stays visible on
    // both light and dark themes. A fixed `bg(White)` is 1.00:1 on a white
    // terminal — literally invisible.
    let cursor_style = Style::new().add_modifier(Modifier::REVERSED);

    // Helper to build spans for a chunk of text, applying cursor_style to the
    // character at the cursor byte offset if it falls within this chunk.
    // Returns `(spans, contains_cursor)` (without prefix — caller adds prefix).
    //
    // `is_segment_end` distinguishes a soft-wrapped chunk from the last chunk
    // of a newline-delimited segment: when `cursor == chunk_start + text.len()`
    // at a soft wrap boundary, the cursor belongs to the first char of the
    // *next* wrapped row rather than rendering a duplicate cursor at the end of
    // this row.
    let build_spans =
        |text: &str, chunk_start: usize, is_segment_end: bool| -> (Vec<Span<'static>>, bool) {
            // Note: an empty chunk still needs the cursor render below, so a blank
            // line (or the position after a trailing '\n') can show it.
            // Cursor byte offset relative to chunk start
            let cursor_rel = cursor.checked_sub(chunk_start);
            match cursor_rel {
                Some(rel) if rel < text.len() || (is_segment_end && rel == text.len()) => {
                    // Cursor is at or after chunk start, within or (at segment end)
                    // right after text.
                    let before = &text[..rel];
                    let after = &text[rel..];
                    if after.is_empty() {
                        // Cursor at end of text: render text normally, then a
                        // cursor-styled space to show the cursor position.
                        (
                            vec![
                                Span::raw(before.to_string()),
                                Span::styled(" ", cursor_style),
                            ],
                            true,
                        )
                    } else {
                        // Cursor is on the first char of `after`
                        let (cursor_char, rest) = after
                            .char_indices()
                            .next()
                            .map(|(i, c)| (&after[..i + c.len_utf8()], &after[i + c.len_utf8()..]))
                            .unwrap_or(("", after));
                        (
                            vec![
                                Span::raw(before.to_string()),
                                Span::styled(cursor_char.to_string(), cursor_style),
                                Span::raw(rest.to_string()),
                            ],
                            true,
                        )
                    }
                }
                _ => {
                    // Cursor not in this chunk
                    (vec![Span::raw(text.to_string())], false)
                }
            }
        };

    // Row breaks come from the same `layout_input_rows` the input editor uses
    // for visual Up/Down movement, so what the renderer draws and where the
    // cursor thinks a row is can never drift apart (CJK double-width, the
    // two-column `"> "` prefix, explicit newlines, soft-wrap boundaries).
    let rows = crate::tui::input::layout_input_rows(buffer, area_width, INPUT_PREFIX_WIDTH);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(rows.len());
    let mut cursor_row: Option<usize> = None;

    for (idx, row) in rows.iter().enumerate() {
        let text = &buffer[row.start..row.end];
        let (spans, has_cursor) = build_spans(text, row.start, row.is_segment_end);
        if has_cursor {
            cursor_row = Some(idx);
        }
        let mut all_spans = if idx == 0 {
            vec![prefix.clone()]
        } else {
            Vec::new()
        };
        all_spans.extend(spans);
        lines.push(Line::from(all_spans));
    }

    // An empty buffer yields one zero-width segment-end row, whose cursor render
    // produces the styled space above, so `lines` is never empty here. Keep the
    // fallback anyway so `cursor_row` is always a valid index.
    let resolved_cursor_row = cursor_row.unwrap_or_else(|| lines.len().saturating_sub(1));
    (lines, resolved_cursor_row)
}

#[cfg(test)]
mod tests;
