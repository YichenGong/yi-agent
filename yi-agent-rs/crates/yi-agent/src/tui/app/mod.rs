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

const HISTORY_WHEEL_LINES: usize = 3;

fn is_active_managed_process(status: &yi_agent_tools::ProcessStatus) -> bool {
    matches!(
        status,
        yi_agent_tools::ProcessStatus::Starting
            | yi_agent_tools::ProcessStatus::Running
            | yi_agent_tools::ProcessStatus::Ready
    )
}

fn format_ipc_error(code: yi_agent_store::ipc::IpcErrorCode, message: Option<String>) -> String {
    match message {
        Some(message) => format!("{code}: {message}"),
        None => code.to_string(),
    }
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

/// `run_loop` / `handle_key` 共用的出向 channel 集合。
///
/// 这些 channel 在整场 TUI 会话里成组存在、成组传递，故打包成一个结构体，
/// 避免每加一个能力就给 `handle_key` 再加一个参数（它已因此长到 25 个）。
pub(crate) struct TuiChannels {
    pub input: tokio::sync::mpsc::Sender<String>,
    pub interrupt: tokio::sync::mpsc::Sender<()>,
    pub kill: tokio::sync::mpsc::Sender<String>,
    /// TUI→driver 的重建指令（Step 0 已改名为 `DriverControl`）。
    pub control: tokio::sync::mpsc::Sender<crate::DriverControl>,
    pub decision: tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>,
    /// 旁支命令通道。`None` 表示本次会话没有旁支能力（测试构造与不支持
    /// 的宿主），此时 `/side` 会明确报「不可用」而不是静默什么都不做。
    pub side: Option<tokio::sync::mpsc::Sender<crate::side_driver::SideDriverCommand>>,
}

impl TuiChannels {
    /// Build a bundle from borrowed senders, cloning each.
    ///
    /// Test call sites keep the individual senders so they can assert on the
    /// matching receivers, so they cannot hand over ownership.
    #[cfg(test)]
    fn from_senders(
        input: &tokio::sync::mpsc::Sender<String>,
        interrupt: &tokio::sync::mpsc::Sender<()>,
        kill: &tokio::sync::mpsc::Sender<String>,
        control: &tokio::sync::mpsc::Sender<crate::DriverControl>,
        decision: &tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>,
    ) -> Self {
        Self {
            input: input.clone(),
            interrupt: interrupt.clone(),
            kill: kill.clone(),
            control: control.clone(),
            decision: decision.clone(),
            side: None,
        }
    }
}

/// 旁支在 TUI 这一侧的两端通道。
///
/// `None` 表示本次会话没有旁支能力:测试构造与不支持旁支的宿主走这条路径,
/// 此时 `/side` 会明确提示不可用,而不是静默吞掉命令。
pub struct SideRuntime {
    pub commands: Option<tokio::sync::mpsc::Sender<crate::side_driver::SideDriverCommand>>,
    pub events: Option<tokio::sync::mpsc::Receiver<super::side::ConversationEvent>>,
    /// 预置的入场标识。
    ///
    /// 生产恒为 `None`：entry 自然由用户敲 `/side` 时分配。测试需要它，是因为
    /// 夹具直接注入脚本化帧，而帧必须带**同一个** entry 才被授权——没有种子
    /// 就只能让测试去猜一个随机 UUID。种子只影响初始值，不改授权判据。
    pub entry_seed: Option<String>,
}

impl SideRuntime {
    /// 无旁支能力。仅测试用(生产一律 `run_loop_with_side`)。
    #[cfg(test)]
    pub fn disabled() -> Self {
        Self {
            commands: None,
            events: None,
            entry_seed: None,
        }
    }

    pub fn new(
        commands: tokio::sync::mpsc::Sender<crate::side_driver::SideDriverCommand>,
        events: tokio::sync::mpsc::Receiver<super::side::ConversationEvent>,
    ) -> Self {
        Self {
            commands: Some(commands),
            events: Some(events),
            entry_seed: None,
        }
    }

    /// 仅测试：预置入场标识，让脚本化帧能通过授权。
    #[cfg(test)]
    pub fn with_entry_seed(mut self, entry: impl Into<String>) -> Self {
        self.entry_seed = Some(entry.into());
        self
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

/// 当前是否应当发送通知。`focused` 为真表示窗口在前台。
/// Applies a freshly read set of live controls to the loop's effectors.
///
/// Kept out of the loop body so the transition rules are testable without a
/// terminal. Two rules are load-bearing:
///
/// * Turning notifications **off** drops the pending candidate. It was collected
///   under the old switch; delivering it afterwards would notify about activity
///   the user already asked to be told nothing about. Re-enabling never replays
///   it either -- that candidate is gone, not queued.
/// * Turning notifications on, or changing the method/condition, reconfigures the
///   notifier in place. A failed backend stays failed (see
///   [`crate::tui::notify::Notifier::configure`]).
fn apply_live_controls(
    controls: &mut crate::tui::slash::TuiLiveControls,
    next: crate::tui::slash::TuiLiveControls,
    loop_bk: &mut LoopBookkeeping,
    title: &mut crate::tui::title::TitleHandle,
) {
    if *controls == next {
        return;
    }
    let notifications_were_on = controls.notifications;
    loop_bk
        .notifier
        .configure(next.notification_method, next.notification_condition);
    if notifications_were_on && !next.notifications {
        // 关掉时丢弃候选：它是旧开关下攒的，之后补发等于「关了还弹」。
        loop_bk.notifications.discard();
    }
    // 标题开关每次都设：`set_enabled` 自己会 diff（关闭时只在写过的情况下
    // 清一次，重开时让下一帧重写一遍），重复调用不会多发字节。
    title.set_enabled(next.terminal_title);
    *controls = next;
}

fn should_notify(condition: crate::tui::notify::Condition, focused: bool) -> bool {
    match condition {
        crate::tui::notify::Condition::Always => true,
        crate::tui::notify::Condition::Unfocused => !focused,
    }
}

/// 待发通知。优先级数字小的压过数字大的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum NotificationPriority {
    TurnComplete = 0,
    ApprovalRequested = 1,
}

#[derive(Debug, Clone)]
struct PendingNotification {
    priority: NotificationPriority,
    text: String,
}

/// 把 `AgentEvent` 收敛成「至多一条待发通知」。
///
/// 不直接写字节：通知必须等这一帧画完再发，否则会插进 ANSI 序列中间，
/// 把一帧切开造成渲染残影。
#[derive(Debug, Default)]
struct NotificationState {
    pending: Option<PendingNotification>,
}

impl NotificationState {
    fn new() -> Self {
        Self::default()
    }

    /// 观察一个事件，可能更新候选通知。
    ///
    /// `enabled` 为假时什么都不做；`history` 用于取回合正文（`Done` 不带
    /// 正文），必须在 `push_event` **之前**调用——`push_event` 会在末尾压
    /// 一条 `Separator`，`last_assistant_text` 也就还能跳过它找到正文。
    fn observe(&mut self, event: &AgentEvent, history: &HistoryState, enabled: bool) {
        if !enabled {
            return;
        }
        let candidate = match event {
            AgentEvent::Done {
                reason: DoneReason::EndTurn,
            } => Some(PendingNotification {
                priority: NotificationPriority::TurnComplete,
                text: history
                    .last_assistant_text()
                    .map(crate::tui::notify::text::summarize)
                    .unwrap_or_else(|| crate::tui::notify::text::EMPTY_FALLBACK.to_string()),
            }),
            AgentEvent::PermissionRequest {
                tool_name,
                tool_input,
                ..
            } => Some(PendingNotification {
                priority: NotificationPriority::ApprovalRequested,
                text: format!(
                    "等待批准: {}",
                    crate::tui::notify::text::truncate_graphemes(
                        &crate::tui::history::permission_summary(tool_name, tool_input),
                        crate::tui::notify::text::MAX_GRAPHEMES,
                    )
                ),
            }),
            _ => None,
        };

        let Some(candidate) = candidate else { return };
        match &self.pending {
            // 同优先级或更高优先级的已有候选不被覆盖：一轮里先到的权限
            // 请求不该被随后的回合完成盖掉。
            Some(existing) if existing.priority >= candidate.priority => {}
            _ => self.pending = Some(candidate),
        }
    }

    /// 取出并清空。绘制完成后调用。
    fn take(&mut self) -> Option<PendingNotification> {
        self.pending.take()
    }

    /// 丢弃候选，不发出去。用户刚把通知关掉时调用。
    fn discard(&mut self) {
        self.pending = None;
    }

    #[cfg(test)]
    fn pending_text(&self) -> Option<&str> {
        self.pending.as_ref().map(|p| p.text.as_str())
    }
}

pub trait EventSource {
    /// Poll for an event, waiting up to `timeout`. Returns `Ok(None)` on timeout.
    fn poll(&self, timeout: Duration) -> std::io::Result<Option<Event>>;
}

/// Production event source using crossterm's global event queue.
struct CrosstermEventSource;

impl EventSource for CrosstermEventSource {
    fn poll(&self, timeout: Duration) -> std::io::Result<Option<Event>> {
        if event::poll(timeout)? {
            Ok(Some(event::read()?))
        } else {
            Ok(None)
        }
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

/// 会话级 UI 的初始种子：resume 时把上次的模型选择、effort 覆盖与状态栏
/// token 带回首帧。
///
/// 收成一个结构而不是继续加函数参数：`run_tui` / `run_loop_with_side` 的参数
/// 已经很长，再加三个 `Option`/整数会让调用点难以核对。全新会话用
/// [`TuiSessionSeed::default`]，等价于今天「UI 从空开始」的行为。
#[derive(Debug, Clone, Default)]
pub struct TuiSessionSeed {
    /// 用户上次选中的清单**显示名**（`/model <name>` 落盘的那个）。`None` = 跟随
    /// 清单 `default_model`，或本次启动被 CLI/注入覆盖。
    pub model_ref: Option<String>,
    /// 上次的 effort 会话覆盖（`/effort <tier>`）。故意与条目默认分开：恢复后
    /// `/effort default` 要回落到条目默认，而不是把这个旧覆盖当成默认。
    pub effort_override: Option<String>,
    /// 上次请求的 prompt 总 token（状态栏静态播种，不做爬升动画）。
    pub input_tokens: u64,
    /// 上次请求的 output token。
    pub output_tokens: u64,
}

/// 会话级 UI 状态：用户选的模型与 effort、状态栏、成本累计。
///
/// 这些值「活到下一帧」——任何时刻都可读可写，没有「必须在此之前释放」
/// 的时序约束。把散落的 `let mut` 收在这里，`run_loop` 的其余部分才看得清
/// 主流程。
struct SessionUi {
    current_model: String,
    /// 用户选中的清单**显示名**（`/model <name>` 下发后记下，`/model default` 清空）。
    /// 与 `current_model`（driver 回报的 model 串）分开：清单里两条条目可能共用
    /// 同一个 model 串，且 model 串未必等于显示名，故「当前选中」只能按显示名判定。
    /// 启动时为 `None`：TUI 跟随清单 `default_model`。
    current_model_ref: Option<String>,
    /// 本会话的 effort 覆盖（`/effort <tier>` 写入，`/effort default` 清空）。
    /// 生效值不缓存：每次现算（`resolve_effort_state`），因为清单与覆盖都会在
    /// 会话中变化。启动时无覆盖，与 TUI 没有持久化的 thread meta 一致。
    effort_override: Option<String>,
    statusbar_state: StatusBarState,
    cost_tracker: CostTracker,
}

impl SessionUi {
    /// 全新会话入口：等价于 `with_seed(model, &TuiSessionSeed::default())`。
    /// 生产路径统一走 `with_seed`（resume 要带种子），本方法留给测试与「无种子」
    /// 的显式调用点，故在非测试构建里标记为允许未使用。
    #[cfg_attr(not(test), allow(dead_code))]
    fn new(model: &str) -> Self {
        Self::with_seed(model, &TuiSessionSeed::default())
    }

    /// [`Self::new`] 加上 resume 带回来的初始种子。
    ///
    /// 全新会话走 `TuiSessionSeed::default()`，与改动前逐字等价（空覆盖、空
    /// token）。状态栏仅在确有历史用量时播种：0/0 直接留空，避免一次无意义的
    /// `seed_tokens(0, 0)`（结果虽相同，但语义上是「没有历史」而非「历史为 0」）。
    fn with_seed(model: &str, seed: &TuiSessionSeed) -> Self {
        let mut statusbar_state = StatusBarState::default();
        if seed.input_tokens > 0 || seed.output_tokens > 0 {
            statusbar_state.seed_tokens(seed.input_tokens, seed.output_tokens);
        }
        Self {
            current_model: model.to_string(),
            current_model_ref: seed.model_ref.clone(),
            effort_override: seed.effort_override.clone(),
            statusbar_state,
            cost_tracker: CostTracker::default(),
        }
    }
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
fn side_items_to_cells(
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
                        super::cell::CallState::Running
                    }
                    yi_agent_runtime::side_conversation::SideToolStatus::Completed => {
                        super::cell::CallState::Success
                    }
                    yi_agent_runtime::side_conversation::SideToolStatus::Failed => {
                        super::cell::CallState::Failed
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

/// 当前浮在最上层的东西：命令补全弹窗、运行时选择弹窗、子 agent 列表、
/// trace 流、运行时提示。同一时刻通常只有一个非空，但它们各自独立开关。
/// 本进程看到的模型清单。**可变**：本地写入后必须重读，否则
/// 「`/model add` 成功了但列表里没有」是必然结果。
struct ModelState {
    catalog: yi_agent_runtime::models::ModelCatalog,
    path: std::path::PathBuf,
}

impl ModelState {
    /// 用启动时的清单播种。`path` 只用于重读，不在这里读盘：仓库里
    /// `run_loop` 的调用点大多传的是内存清单（测试不该碰 HOME），入口处
    /// 再读一次会把这些测试的清单冲掉。
    fn new(catalog: yi_agent_runtime::models::ModelCatalog, path: std::path::PathBuf) -> Self {
        Self { catalog, path }
    }

    /// 重读盘。坏文件按空清单处理（与 `load_catalog_from` 同语义），
    /// 不让一次手改失误把界面卡死。
    fn reload(&mut self) {
        self.catalog = yi_agent_runtime::models::load_catalog_from(&self.path);
    }

    /// 清单默认值可以变，但运行中的 agent 不会因此重建。
    /// 在丢弃旧快照之前固定会话选择，避免列表与 effort 偷偷跟随新默认。
    fn reload_for_session(&mut self, current_ref: &mut Option<String>, model_injected: bool) {
        if !model_injected && current_ref.is_none() {
            *current_ref = self.catalog.default_model.clone();
        }
        self.reload();
    }

    fn catalog(&self) -> &yi_agent_runtime::models::ModelCatalog {
        &self.catalog
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

/// `/model` 选择器的模式。
///
/// - `Session`：裸 `/model` 打开的统一入口面板（切换本会话模型 + 管理动作）。
/// - `Default` / `Subagent`：修改全局默认 / 子 agent 指针的子选择器。
///   subagent 可以「跟随全局默认」（写 `None`），默认模型没有「不设」这个状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelPickerKind {
    Session,
    Default,
    Subagent,
    /// 角色列表（高级：按角色覆写子 agent 模型）。
    SubagentRoles,
    /// 单个角色的模型选择子面板。
    SubagentRole(yi_agent_core::subagent::SubagentRole),
}

/// `Session` 面板末尾的管理动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelPickerAction {
    AddModel,
    OpenSetDefault,
    OpenSetSubagent,
    OpenSetSubagentRoles,
}

/// 选择器中的可选项。强类型替代哨兵字符串，避免与真实模型名冲突。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PickerItem {
    Model {
        name: String,
        provider: String,
        model: String,
        is_default: bool,
        is_subagent: bool,
        is_current: bool,
    },
    FollowGlobal,
    Action(ModelPickerAction),
    /// 角色列表中的一行，携带当前绑定的条目名（`None` = 跟随子 agent 默认）。
    Role {
        role: yi_agent_core::subagent::SubagentRole,
        current: Option<String>,
    },
}

/// subagent / session 选择器中「跟随全局默认」项的展示文案。
const FOLLOW_GLOBAL_LABEL: &str = "（跟随全局默认）";

/// 角色选择器里「不覆写、跟随子 agent 默认」的展示文案。
const FOLLOW_SUBAGENT_LABEL: &str = "（跟随子 agent 默认）";

/// 一条模型条目相对当前清单的三个**正交**状态。
///
/// 默认与子 agent 是持久配置，`is_current` 是本会话选择——三者可以落在三条
/// 不同条目上，所以是三个独立布尔而不是一个枚举。`is_current` 在会话没有覆盖
/// （`current_ref == None`，启动时或刚 `/model default`）时回落到清单默认，
/// 因为此时生效的就是默认条目。
fn model_marks(
    entry: &yi_agent_runtime::models::ModelEntry,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    current_ref: Option<&str>,
) -> (bool, bool, bool) {
    let is_default = catalog.default_model.as_deref() == Some(entry.name.as_str());
    let is_subagent = catalog.subagent_model.as_deref() == Some(entry.name.as_str());
    let is_current = match current_ref {
        Some(name) => entry.name == name,
        None => is_default,
    };
    (is_default, is_subagent, is_current)
}

/// 判断本次主视图按键是否将触发 `/model` 命令，需要预先从磁盘刷新模型清单。
///
/// 覆盖两种入口：直接敲 `/model ...` 回车，或在命令补全弹窗选中 `model`
/// （例如只敲了 `/mod`）直接回车。
fn should_reload_models_for_enter(
    in_side: bool,
    key: KeyEvent,
    buffer: &str,
    popup: Option<&CommandPopup>,
) -> bool {
    !in_side
        && key.code == KeyCode::Enter
        && (buffer.split_whitespace().next() == Some("/model")
            || popup
                .and_then(|p| p.selected())
                .is_some_and(|c| c.name() == "model"))
}

/// `/model` 选择器：上下选、Enter 确认、Esc 取消。
struct ModelPicker {
    kind: ModelPickerKind,
    items: Vec<PickerItem>,
    selected: usize,
    /// 子选择器（`Default`/`Subagent`）由 `Session` 面板进入时为 `true`，
    /// 按 `Esc` 返回 `Session` 面板而非直接关闭。
    return_to_session: bool,
}

impl ModelPicker {
    fn new(kind: ModelPickerKind, catalog: &yi_agent_runtime::models::ModelCatalog) -> Self {
        Self::new_subpicker(kind, catalog, false)
    }

    fn new_subpicker(
        kind: ModelPickerKind,
        catalog: &yi_agent_runtime::models::ModelCatalog,
        return_to_session: bool,
    ) -> Self {
        debug_assert!(!matches!(
            kind,
            ModelPickerKind::Session | ModelPickerKind::SubagentRoles
        ));
        let mut items: Vec<PickerItem> = Vec::new();
        if matches!(
            kind,
            ModelPickerKind::Subagent | ModelPickerKind::SubagentRole(_)
        ) {
            items.push(PickerItem::FollowGlobal);
        }
        for entry in &catalog.models {
            let (is_default, is_subagent, _) = model_marks(entry, catalog, None);
            items.push(PickerItem::Model {
                name: entry.name.clone(),
                provider: entry.provider.as_str().to_string(),
                model: entry.model.clone(),
                is_default,
                is_subagent,
                is_current: false,
            });
        }
        // 预选当前值：打开就落在第一项会让「按一下 Enter」变成一次误改。
        let current = match kind {
            ModelPickerKind::Default => catalog.default_model.clone(),
            ModelPickerKind::Subagent => catalog.subagent_model.clone(),
            ModelPickerKind::SubagentRole(role) => catalog.subagent_role_models.get(&role).cloned(),
            // `debug_assert!` 已在入口拦下这两条路径；release 构建里若真走到这里，
            // 静默选第 0 项会变成一次误改，故宁可响亮地失败。
            ModelPickerKind::Session | ModelPickerKind::SubagentRoles => {
                unreachable!("new_subpicker is not used for the Session/roles picker")
            }
        };
        let selected = current
            .and_then(|name| {
                items.iter().position(
                    |item| matches!(item, PickerItem::Model { name: n, .. } if n == &name),
                )
            })
            .unwrap_or(0);
        Self {
            kind,
            items,
            selected,
            return_to_session,
        }
    }

    /// 裸 `/model` 的统一入口面板。
    ///
    /// 与 `new_subpicker` 分开而不是加个分支：条目的组成规则完全不同——这里
    /// 除了模型还要「跟随全局默认」和三个管理动作，且要按会话覆盖预选。
    fn new_session(
        catalog: &yi_agent_runtime::models::ModelCatalog,
        current_model_ref: Option<&str>,
    ) -> Self {
        if catalog.models.is_empty() {
            return Self {
                kind: ModelPickerKind::Session,
                items: vec![
                    PickerItem::Action(ModelPickerAction::AddModel),
                    PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles),
                ],
                selected: 0,
                return_to_session: false,
            };
        }
        let mut items: Vec<PickerItem> = Vec::with_capacity(catalog.models.len() + 5);
        for entry in &catalog.models {
            let (is_default, is_subagent, is_current) =
                model_marks(entry, catalog, current_model_ref);
            items.push(PickerItem::Model {
                name: entry.name.clone(),
                provider: entry.provider.as_str().to_string(),
                model: entry.model.clone(),
                is_default,
                is_subagent,
                is_current,
            });
        }
        items.push(PickerItem::FollowGlobal);
        items.push(PickerItem::Action(ModelPickerAction::AddModel));
        items.push(PickerItem::Action(ModelPickerAction::OpenSetDefault));
        items.push(PickerItem::Action(ModelPickerAction::OpenSetSubagent));
        items.push(PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles));

        let selected = items
            .iter()
            .position(|item| {
                matches!(
                    item,
                    PickerItem::Model {
                        is_current: true,
                        ..
                    }
                )
            })
            .unwrap_or(0);
        Self {
            kind: ModelPickerKind::Session,
            items,
            selected,
            return_to_session: false,
        }
    }

    /// 角色列表（`/model` 高级子面板）。每行携带当前绑定的条目名。
    fn new_subagent_roles(
        catalog: &yi_agent_runtime::models::ModelCatalog,
        return_to_session: bool,
    ) -> Self {
        let items = yi_agent_core::subagent::SubagentRole::ALL
            .iter()
            .map(|role| PickerItem::Role {
                role: *role,
                current: catalog.subagent_role_models.get(role).cloned(),
            })
            .collect();
        Self {
            kind: ModelPickerKind::SubagentRoles,
            items,
            selected: 0,
            return_to_session,
        }
    }

    fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    fn move_down(&mut self) {
        if self.selected + 1 < self.items.len() {
            self.selected += 1;
        }
    }

    fn selected_item(&self) -> Option<&PickerItem> {
        self.items.get(self.selected)
    }

    /// 外层 `None` = 无可选模型（清单为空或选中了动作项）；内层 `None` = 清除指针（跟随全局默认）。
    fn selected_name(&self) -> Option<Option<String>> {
        match self.selected_item()? {
            PickerItem::FollowGlobal => Some(None),
            PickerItem::Model { name, .. } => Some(Some(name.clone())),
            PickerItem::Action(_) | PickerItem::Role { .. } => None,
        }
    }
}

struct PopupStack {
    popup: Option<CommandPopup>,
    runtime_popup: RuntimePopup,
    subagent_children: SubagentListState,
    /// The live trace streams, one at most, for whichever task the subagent tab
    /// is showing. Created lazily so a session that never opens the tab never
    /// pays for a socket.
    trace_streams: Option<super::trace::TraceStreams>,
    /// The socket cache, background action channel, and snapshot poller behind
    /// the subagent tab.
    trace_runtime: TraceRuntime,
    /// A one-shot alert shown when the runtime the user asked for fails to come
    /// up. It must be a popup, not only a history line: the failure can land
    /// many turns into a long session, where a separator appended to the
    /// transcript appears off-screen and is never seen.
    runtime_notice_popup: Option<String>,
    /// `/model add` 的向导。与 `runtime_popup` 平级：都是「吃掉所有按键的
    /// 模态」，但向导只处理自己的状态机。
    model_wizard: Option<crate::tui::model_wizard::ModelWizard>,
    /// 进行中的连接测试。至多一个：向导同一时刻只有一次探测。
    model_probe: Option<ModelProbe>,
    /// `set-default` / `set-subagent` 的选择器。
    model_picker: Option<ModelPicker>,
}

impl PopupStack {
    fn new() -> Self {
        Self {
            popup: None,
            runtime_popup: RuntimePopup::None,
            subagent_children: SubagentListState::default(),
            trace_streams: None,
            trace_runtime: TraceRuntime::default(),
            runtime_notice_popup: None,
            model_wizard: None,
            model_probe: None,
            model_picker: None,
        }
    }
}

/// Keep an open Agents tab consistent after the snapshot was refreshed: adopt
/// the new children and re-clamp the cursor/filter against them.
fn reconcile_open_agents(popup_stack: &mut PopupStack) {
    if let RuntimePopup::Agents(agents) = &mut popup_stack.runtime_popup {
        agents.children = popup_stack.subagent_children.clone();
        agents.list.reconcile(&agents.children);
    }
}

fn dispatch_saved_model(
    command: crate::DriverControl,
    channel: &tokio::sync::mpsc::Sender<crate::DriverControl>,
    session: &mut SessionUi,
    history: &mut HistoryState,
    width: u16,
) {
    let selected = match &command {
        crate::DriverControl::SetModel(name) => name.clone(),
        _ => None,
    };
    match channel.try_send(command) {
        Ok(()) => session.current_model_ref = selected,
        Err(_) => history.push(
            HistoryCell::Separator {
                label: Some(format!(
                    "模型已保存，但模型切换未下发（driver 未就绪）；请用 /model {} 重试",
                    selected.as_deref().unwrap_or("default"),
                )),
            },
            width,
        ),
    }
}

/// 一次进行中的连接测试。
///
/// 只持有 receiver：drop 掉它就没人收结果了，而 `test_connection` 自带 15 秒
/// 上限，任务自己会结束，不会泄漏线程。
struct ModelProbe {
    rx: tokio::sync::oneshot::Receiver<yi_agent_runtime::onboarding::ConnectionOutcome>,
}

/// 处理向导返回的动作，返回需要下发的 driver 命令。
///
/// 只有「测试通过并落盘」这一条路径可能返回 `Some`。其余动作（关掉、取消
/// 探测、发起探测）都只是向导内部状态，不碰盘、不碰 driver。
fn handle_wizard_action(
    action: crate::tui::model_wizard::WizardAction,
    _catalog: &yi_agent_runtime::models::ModelCatalog,
    models_path: &std::path::Path,
    probe: &mut Option<ModelProbe>,
    history: &mut HistoryState,
    width: u16,
) -> Option<crate::DriverControl> {
    use crate::tui::model_wizard::WizardAction;
    match action {
        WizardAction::Pending | WizardAction::Close => None,
        WizardAction::CancelProbe => {
            // 丢弃 receiver：没人收结果，文件一个字节都不写。
            *probe = None;
            None
        }
        WizardAction::Probe(settings) => {
            let handle = tokio::runtime::Handle::current();
            let (tx, rx) = tokio::sync::oneshot::channel();
            handle.spawn(async move {
                let outcome = yi_agent_runtime::onboarding::test_connection(&settings).await;
                let _ = tx.send(outcome);
            });
            *probe = Some(ModelProbe { rx });
            None
        }
        WizardAction::Save(settings) => {
            // 是否首次设默认必须与追加一起在锁内判断，不能用旧清单快照推断。
            match yi_agent_runtime::models::append_model_with_outcome(
                models_path,
                yi_agent_runtime::models::ModelEntry {
                    // 显示名 = 模型标识。`append_model` 自己处理重名后缀，
                    // 它返回的名字才是盘上的真名。
                    name: settings.model.clone(),
                    provider: yi_agent_runtime::models::ModelProvider::parse(&settings.provider)
                        .unwrap_or(yi_agent_runtime::models::ModelProvider::Openai),
                    api_url: settings.api_url.clone(),
                    model: settings.model.clone(),
                    api_key: settings.api_key.clone(),
                    api_style: None,
                    reasoning_effort: None,
                    reasoning_capabilities: None,
                    context_length: None,
                    limits: None,
                },
                yi_agent_runtime::models::DefaultPolicy::IfUnset,
            ) {
                Ok(outcome) => {
                    let saved_name = outcome.name;
                    if !outcome.became_default {
                        history.push(
                            HistoryCell::Separator {
                                label: Some(format!(
                                    "已保存模型「{saved_name}」。本会话仍用当前模型；要切过去用 `/model {saved_name}`"
                                )),
                            },
                            width,
                        );
                        None
                    } else {
                        history.push(
                            HistoryCell::Separator {
                                label: Some(format!("已保存模型「{saved_name}」并设为默认")),
                            },
                            width,
                        );
                        // 首次配置：本会话直接用它，否则用户会以为「加完却用不了」。
                        Some(crate::DriverControl::SetModel(Some(saved_name)))
                    }
                }
                Err(error) => {
                    history.push(
                        HistoryCell::Separator {
                            label: Some(format!("保存失败: {error}")),
                        },
                        width,
                    );
                    None
                }
            }
        }
    }
}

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

/// 循环本身的记账：退出标志、待发消息、在跑的任务、进程快照、视口锚点、
/// 通知状态。
struct LoopBookkeeping {
    pending_quit: bool,
    /// 父审批提示显示时，是否处于「敲命令」模式。
    ///
    /// 这必须与审批裁决分开存：模式本身不表达任何批准意图，只有
    /// `Decision` 模式下的数字/Enter 才会发给父 driver。
    approval_mode: crate::tui::side::ApprovalInputMode,
    /// 进入命令模式前用户正在输入的草稿。Esc 退出时原样恢复，
    /// 避免「按了 / 又按 Esc，已经打了一半的追加内容没了」。
    saved_approval_draft: Option<String>,
    queued: crate::tui::queued::DeliveredInterjections,
    task_registry: RunningTaskRegistry,
    process_events: tokio::sync::broadcast::Receiver<yi_agent_tools::ProcessEvent>,
    process_snapshots: Vec<yi_agent_tools::ManagedProcessSnapshot>,
    process_outputs: std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
    /// Keep the rendered viewport location so geometry that changes between
    /// frames (such as a resize or newly queued preview) has an old-width anchor.
    previous_viewport: Option<(ViewportAnchor, u16, u16)>,
    /// 终端通知：候选在这里攒着，等这一帧画完再 flush（见下面 `notifications.take()`）。
    notifications: NotificationState,
    /// 真正把通知送出去的终端器（方法 / 触发条件 / 终端环境）。
    /// 与 `notifications` 同属「终端通知」这一件事，故与它同组。
    notifier: crate::tui::notify::Notifier,
    /// 看板弹窗的异步结果通道、代号与轮询计时。
    kanban: KanbanLoopState,
}

impl LoopBookkeeping {
    fn new(
        process_manager: &yi_agent_tools::ProcessManager,
        notifier: crate::tui::notify::Notifier,
    ) -> Self {
        Self {
            pending_quit: false,
            approval_mode: crate::tui::side::ApprovalInputMode::Decision,
            saved_approval_draft: None,
            queued: crate::tui::queued::DeliveredInterjections::new(),
            task_registry: RunningTaskRegistry::new(),
            process_events: process_manager.subscribe(),
            process_snapshots: process_manager.list(),
            process_outputs: std::collections::HashMap::new(),
            previous_viewport: None,
            notifications: NotificationState::new(),
            notifier,
            kanban: KanbanLoopState::new(),
        }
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
fn choose_initial_runtime_tab(
    bash_count: usize,
    process_count: usize,
    subagent_count: usize,
) -> RuntimeTab {
    if bash_count > 0 {
        RuntimeTab::BashTasks
    } else if process_count > 0 {
        RuntimeTab::Processes
    } else if subagent_count > 0 {
        RuntimeTab::Agents
    } else {
        RuntimeTab::BashTasks
    }
}

#[derive(Debug)]
enum RuntimePopup {
    None,
    Bash(BashPopup),
    Processes(ProcessPopup),
    Agents(Box<AgentsPopup>),
    Kanban(Box<KanbanPopup>),
}

/// The subagent tab: the child list, the open detail, and the small amount of
/// state the two actions need before the background worker can carry them out.
#[derive(Debug)]
struct AgentsPopup {
    list: TraceListPopup,
    detail: Option<TraceDetailPopup>,
    children: SubagentListState,
    /// An action the user asked for and the loop has not dispatched yet.
    pending: Option<TraceAction>,
    /// True while a message is being typed into the open detail.
    composing: bool,
    /// The token of a cancel preview waiting for `y` / `n`. Holding the token
    /// is what makes the second press a confirmation rather than a fresh
    /// preview.
    awaiting_cancel: Option<String>,
    /// The preview behind `awaiting_cancel`, so the footer can say how much a
    /// confirm would cancel and `r` can flip the scope without re-asking.
    cancel_preview: Option<CancelPreviewInfo>,
    /// The scope to request for the next cancel preview. `false` is this task
    /// only; `r` on the preview flips it. Persists across previews so the
    /// user's choice sticks until they change it.
    cancel_recursive: bool,
    /// What is in flight in the background, shown in the footer. `None` when no
    /// action is pending, so a stale label never outlives its request.
    busy_label: Option<String>,
    /// The task whose action is currently in flight. A reply for any other
    /// task is stale; its guard still clears `busy_label` only when it matches
    /// this, so a label can never stick if the user switched tasks mid-action.
    in_flight_task: Option<String>,
    /// The result of the last action, shown in the footer so it is not silent.
    status: Option<String>,
}

impl AgentsPopup {
    fn new(children: SubagentListState) -> Self {
        // Seed the cursor on the first visible row so Enter works immediately,
        // exactly as the pre-tree list did with its index-based selection.
        let mut list = TraceListPopup::new();
        list.reconcile(&children);
        Self {
            list,
            detail: None,
            children,
            pending: None,
            composing: false,
            awaiting_cancel: None,
            cancel_preview: None,
            cancel_recursive: false,
            busy_label: None,
            in_flight_task: None,
            status: None,
        }
    }

    /// Whether `task_id` is the task the detail is showing right now. An
    /// outcome for any other task is stale and must not touch this tab.
    fn is_current_task(&self, task_id: &str) -> bool {
        self.detail
            .as_ref()
            .is_some_and(|detail| detail.task_id() == task_id)
    }

    /// Drop any per-task action state when the detail switches off `task_id`:
    /// a pending confirmation belongs to the task that produced it, and a
    /// busy label must not follow the user to a different task. The in-flight
    /// task stays recorded so a late reply can still clear the (now-stale)
    /// label without touching the new task's state.
    fn clear_action_state(&mut self) {
        self.awaiting_cancel = None;
        self.cancel_preview = None;
        self.composing = false;
        self.busy_label = None;
    }

    /// Fold a background snapshot in without moving the cursor off its task.
    ///
    /// The list is navigation state keyed by `task_id`, so a refresh must
    /// re-derive rows from the new snapshot and then re-clamp the cursor: a
    /// removed row falls back to its nearest still-visible ancestor, but a row
    /// that merely changed state keeps the cursor where the user left it.
    fn apply_snapshot(&mut self, children: SubagentListState) {
        self.children = children;
        self.list.reconcile(&self.children);
        if let Some(detail) = &mut self.detail {
            // A drill-down whose task left the snapshot has nothing left to
            // show; drop back to the list rather than render a ghost header.
            let task_id = detail.task_id().to_string();
            if self.children.get(&task_id).is_none()
                && !detail
                    .stack()
                    .iter()
                    .any(|id| self.children.get(id).is_some())
            {
                self.detail = None;
            }
        }
    }
}

impl RuntimePopup {
    fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    /// Route a paste into an open subagent detail's compose field when the user
    /// is composing a message there. Returns `true` when the paste was consumed
    /// (so it must not also land in the main prompt), `false` otherwise.
    fn route_agents_compose_paste(&mut self, text: &str) -> bool {
        let RuntimePopup::Agents(agents) = self else {
            return false;
        };
        if !agents.composing {
            return false;
        }
        let Some(detail) = agents.detail.as_mut() else {
            return false;
        };
        detail.input_push_str(text);
        true
    }

    fn blocks_text_input(&self) -> bool {
        !matches!(self, Self::None)
    }

    fn switch_tab(&mut self, process_ids: Vec<String>, children: SubagentListState) {
        *self = match self.tab().map(RuntimeTab::next) {
            Some(RuntimeTab::Processes) => {
                Self::Processes(ProcessPopup::List(ProcessListPopup::new()))
            }
            Some(RuntimeTab::BashTasks) => Self::Bash(BashPopup::List(ListPopup::new(process_ids))),
            Some(RuntimeTab::Agents) => Self::Agents(Box::new(AgentsPopup::new(children))),
            Some(RuntimeTab::Kanban) => Self::Kanban(Box::new(KanbanPopup::new_loading())),
            None => Self::None,
        };
    }

    fn tab(&self) -> Option<RuntimeTab> {
        match self {
            Self::None => None,
            Self::Bash(_) => Some(RuntimeTab::BashTasks),
            Self::Processes(_) => Some(RuntimeTab::Processes),
            Self::Agents(_) => Some(RuntimeTab::Agents),
            Self::Kanban(_) => Some(RuntimeTab::Kanban),
        }
    }
}

fn switch_runtime_tab(
    runtime_popup: &mut RuntimePopup,
    task_registry: &RunningTaskRegistry,
    children: &SubagentListState,
) {
    let ids = task_registry.list().iter().map(|t| t.id.clone()).collect();
    runtime_popup.switch_tab(ids, children.clone());
}

/// Refresh the managed-process snapshot list and, for each process, read its
/// buffered output. Called on process events and when the popup opens.
fn refresh_process_snapshots(
    process_manager: &yi_agent_tools::ProcessManager,
    process_snapshots: &mut Vec<yi_agent_tools::ManagedProcessSnapshot>,
    process_outputs: &mut std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
) {
    *process_snapshots = process_manager.list();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        for snapshot in process_snapshots.iter() {
            if let Ok(output) = handle.block_on(process_manager.read(
                yi_agent_tools::ProcessSelector::Id(snapshot.process_id.clone()),
                None,
                64 * 1024,
            )) {
                process_outputs.insert(snapshot.process_id.clone(), output);
            }
        }
    }
}

/// Renders the one-shot "runtime could not start" alert over the transcript.
///
/// Deliberately the same shape as the startup dialog: the two report the same
/// subject (the local runtime) and the user should not have to learn two
/// visual grammars for it.
fn render_runtime_notice_popup(
    f: &mut ratatui::Frame<'_>,
    text: &str,
    area: ratatui::layout::Rect,
) {
    // Width follows the text so the notice stays on one line. The fixed 58 was
    // sized for the bare remedy; with the running version appended the text
    // needs ~63 columns, so 58 wrapped it onto a second line and split the
    // version away from what it qualifies ("restart" is useless advice for a
    // stale binary). Wrapping is not truncation, so nothing was lost -- but the
    // one piece of diagnostic information ended up on a line of its own.
    // Still capped so a long line cannot cover the screen.
    // +2 for the block's left/right borders. Display width, not char count:
    // the notice is Chinese, and a CJK glyph occupies two terminal cells.
    let text_width: u16 = text
        .chars()
        .map(|c| if c.is_ascii() { 1u16 } else { 2u16 })
        .sum();
    let needed = text_width + 2;
    let box_w = needed.max(58).min(area.width.saturating_sub(4));
    let box_h = 5u16.min(area.height.max(1));
    let box_x = area.x + (area.width.saturating_sub(box_w)) / 2;
    let box_y = area.y + (area.height.saturating_sub(box_h)) / 3;
    let box_area = ratatui::layout::Rect {
        x: box_x,
        y: box_y,
        width: box_w,
        height: box_h,
    };
    f.render_widget(Clear, box_area);
    f.render_widget(
        ratatui::widgets::Paragraph::new(ratatui::text::Line::raw(text.to_string()))
            .wrap(ratatui::widgets::Wrap { trim: true })
            .block(
                ratatui::widgets::Block::default()
                    .borders(ratatui::widgets::Borders::ALL)
                    .title("子 Agent runtime 未启用（按任意键继续）"),
            ),
        box_area,
    );
}

fn render_runtime_popup(
    f: &mut ratatui::Frame<'_>,
    runtime_popup: &RuntimePopup,
    task_registry: &RunningTaskRegistry,
    process_snapshots: &[yi_agent_tools::ManagedProcessSnapshot],
    process_outputs: &std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
    area: ratatui::layout::Rect,
    theme: TuiTheme,
) {
    match runtime_popup {
        RuntimePopup::None => {}
        RuntimePopup::Bash(bash_popup) => {
            render_existing_bash_popup(f, bash_popup, task_registry, area, theme);
        }
        RuntimePopup::Processes(ProcessPopup::List(p)) => {
            f.render_widget(Clear, area);
            // `Clear` above stays so the raised surface fills a cleared cell
            // instead of ghosting.
            f.render_widget(
                super::process_popup::render_process_list_popup_with(
                    p,
                    process_snapshots,
                    area,
                    theme,
                ),
                area,
            );
        }
        RuntimePopup::Processes(ProcessPopup::Detail(p)) => {
            if let Some(process) = process_snapshots
                .iter()
                .find(|p2| p2.process_id == p.process_id)
            {
                f.render_widget(Clear, area);
                f.render_widget(
                    super::process_popup::render_process_detail_popup_with(
                        p,
                        process,
                        process_outputs.get(&p.process_id),
                        area,
                        theme,
                    ),
                    area,
                );
            }
        }
        RuntimePopup::Kanban(kanban) => {
            render_kanban_popup_with(f, kanban, area, theme);
        }
        RuntimePopup::Agents(agents) => {
            f.render_widget(Clear, area);
            match &agents.detail {
                None => {
                    f.render_widget(
                        render_subagent_list_with(&agents.list, &agents.children, area, theme),
                        area,
                    );
                }
                Some(detail) => {
                    let prompt = super::trace::DetailPrompt {
                        composing: agents.composing,
                        cancel_preview: agents.cancel_preview.as_ref(),
                        busy_label: agents.busy_label.as_deref(),
                        status: agents.status.as_deref(),
                    };
                    super::trace::render_subagent_detail_with(
                        f,
                        detail,
                        &agents.children,
                        &prompt,
                        area,
                        theme,
                    );
                }
            }
        }
        RuntimePopup::Processes(ProcessPopup::ConfirmKill(ck)) => {
            if let Some(process) = process_snapshots
                .iter()
                .find(|p| p.process_id == ck.process_id)
            {
                f.render_widget(Clear, area);
                let detail = ProcessDetailPopup::new(ck.process_id.clone());
                f.render_widget(
                    super::process_popup::render_process_detail_popup_with(
                        &detail,
                        process,
                        process_outputs.get(&ck.process_id),
                        area,
                        theme,
                    ),
                    area,
                );
                render_kill_confirmation_overlay(f, area, "kill this managed process?");
            }
        }
    }
}

/// Render the bash-tasks tab (list / detail / kill-confirm) into `area`.
fn render_existing_bash_popup(
    f: &mut ratatui::Frame<'_>,
    bash_popup: &BashPopup,
    task_registry: &RunningTaskRegistry,
    area: ratatui::layout::Rect,
    theme: TuiTheme,
) {
    match bash_popup {
        BashPopup::List(p) => {
            let list_area = ratatui::layout::Rect {
                x: area.x + 2,
                y: area.y + 1,
                width: area.width.saturating_sub(4),
                height: area
                    .height
                    .saturating_sub(2)
                    .min((p.task_ids.len() as u16 + 2).max(6)),
            };
            f.render_widget(Clear, list_area);
            f.render_widget(
                super::bash_popup::render_list_popup_with(p, task_registry, list_area, theme),
                list_area,
            );
        }
        BashPopup::Detail(p) => {
            if let Some(task) = task_registry.get(&p.task_id) {
                f.render_widget(Clear, area);
                f.render_widget(
                    super::bash_popup::render_detail_popup_with(p, task, area, theme),
                    area,
                );
            }
        }
        BashPopup::ConfirmKill(ck) => {
            if let Some(task) = task_registry.get(&ck.task_id) {
                f.render_widget(Clear, area);
                let detail = DetailPopup::new(ck.task_id.clone());
                f.render_widget(
                    super::bash_popup::render_detail_popup_with(&detail, task, area, theme),
                    area,
                );
            }
            render_kill_confirmation_overlay(f, area, "kill this process?");
        }
        BashPopup::None => {}
    }
}

fn render_kill_confirmation_overlay(
    f: &mut ratatui::Frame<'_>,
    area: ratatui::layout::Rect,
    prompt: &str,
) {
    let box_w = 40u16.min(area.width.saturating_sub(4));
    let box_h = 4u16;
    let box_x = area.x + (area.width.saturating_sub(box_w)) / 2;
    let box_y = area.y + (area.height.saturating_sub(box_h)) / 3;
    let box_area = ratatui::layout::Rect {
        x: box_x,
        y: box_y,
        width: box_w,
        height: box_h,
    };
    f.render_widget(Clear, box_area);
    f.render_widget(
        ratatui::widgets::Paragraph::new(vec![
            ratatui::text::Line::raw(prompt.to_string()),
            ratatui::text::Line::raw(""),
            ratatui::text::Line::raw("[y] confirm   [n/esc] cancel"),
        ])
        .block(
            ratatui::widgets::Block::default()
                .borders(ratatui::widgets::Borders::ALL)
                .title("confirm"),
        ),
        box_area,
    );
}

#[cfg(test)]
fn handle_runtime_popup_key_for_test(
    key: KeyEvent,
    runtime_popup: &mut RuntimePopup,
    bash_ids: &[String],
    processes: &[yi_agent_tools::ManagedProcessSnapshot],
) {
    // Drive the REAL handler (including its Tab guard): a hardcoded Tab shortcut
    // here would let a regression in the guard pass the tab-switch tests.
    let mut registry = RunningTaskRegistry::new();
    for id in bash_ids {
        registry.on_tool_call(id, "bash", "true", 120);
    }
    let outputs = std::collections::HashMap::new();
    let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
    let _ = handle_runtime_popup_key(
        key,
        runtime_popup,
        &registry,
        &kill_tx,
        processes,
        &outputs,
        &SubagentListState::default(),
        80,
        24,
    );
}

/// `handle_runtime_popup_key` 的另一半输出：弹窗本身不做 I/O，需要事件循环
/// 代劳的意图由这里向上返回。
///
/// 收成结构体而不是再加一个 `Option` 返回值：两个字段共用一次调用，分开返回
/// 会让调用点误以为只有其中之一可能发生。
#[derive(Debug, Default)]
struct RuntimePopupKeyOutcome {
    /// 用户确认了托管进程 kill：要发给 driver 的进程 id。
    kill_process: Option<String>,
    /// 看板弹窗产出的写操作意图，交给事件循环异步执行。
    kanban_action: Option<KanbanAction>,
}

/// Route a key to the active runtime popup. Returns the side effects the loop
/// must carry out (a confirmed process kill and/or a kanban write action).
#[allow(clippy::too_many_arguments)]
fn handle_runtime_popup_key(
    key: KeyEvent,
    runtime_popup: &mut RuntimePopup,
    task_registry: &RunningTaskRegistry,
    kill_tx: &tokio::sync::mpsc::Sender<String>,
    processes: &[yi_agent_tools::ManagedProcessSnapshot],
    process_outputs: &std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
    children: &SubagentListState,
    detail_width: u16,
    detail_height: u16,
) -> RuntimePopupKeyOutcome {
    let mut outcome = RuntimePopupKeyOutcome::default();
    match runtime_popup {
        RuntimePopup::None => {}
        RuntimePopup::Bash(bash_popup) => {
            if key.code == KeyCode::Tab {
                switch_runtime_tab(runtime_popup, task_registry, children);
            } else {
                handle_bash_popup_key(key, bash_popup, task_registry, kill_tx, detail_width);
                if matches!(bash_popup, BashPopup::None) {
                    *runtime_popup = RuntimePopup::None;
                }
            }
        }
        RuntimePopup::Processes(ProcessPopup::List(p)) => match key.code {
            KeyCode::Tab => {
                switch_runtime_tab(runtime_popup, task_registry, children);
            }
            KeyCode::Up => p.move_up(),
            KeyCode::Down => p.move_down(processes.len()),
            KeyCode::Enter => {
                if let Some(id) = p.selected_id(processes) {
                    *runtime_popup = RuntimePopup::Processes(ProcessPopup::Detail(
                        ProcessDetailPopup::new(id.to_string()),
                    ));
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => *runtime_popup = RuntimePopup::None,
            _ => {}
        },
        RuntimePopup::Processes(ProcessPopup::Detail(d)) => match key.code {
            KeyCode::Tab => {
                switch_runtime_tab(runtime_popup, task_registry, children);
            }
            KeyCode::Char('k') => {
                *runtime_popup =
                    RuntimePopup::Processes(ProcessPopup::ConfirmKill(ConfirmProcessKillPopup {
                        process_id: d.process_id.clone(),
                    }));
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                *runtime_popup =
                    RuntimePopup::Processes(ProcessPopup::List(ProcessListPopup::new()));
            }
            KeyCode::Up => {
                let max = process_detail_max_scroll(
                    d,
                    processes,
                    process_outputs,
                    detail_width,
                    detail_height,
                );
                d.scroll_up_from_bottom(1, max);
            }
            KeyCode::Down => {
                let max = process_detail_max_scroll(
                    d,
                    processes,
                    process_outputs,
                    detail_width,
                    detail_height,
                );
                d.scroll_down(1, max);
            }
            KeyCode::Char('f') => d.scroll_to_bottom(),
            _ => {}
        },
        RuntimePopup::Processes(ProcessPopup::ConfirmKill(ck)) => match key.code {
            KeyCode::Char('n') | KeyCode::Esc => {
                *runtime_popup = RuntimePopup::Processes(ProcessPopup::Detail(
                    ProcessDetailPopup::new(ck.process_id.clone()),
                ));
            }
            KeyCode::Char('y') => {
                let process_id = ck.process_id.clone();
                *runtime_popup =
                    RuntimePopup::Processes(ProcessPopup::List(ProcessListPopup::new()));
                outcome.kill_process = Some(process_id);
                return outcome;
            }
            _ => {}
        },
        RuntimePopup::Agents(agents) => {
            // Tab must not switch tabs while the user is typing a message or
            // confirming a cancel: a stray Tab there would silently move them
            // to another tab and lose the pending intervention. Swallow it
            // rather than risk the switch.
            if key.code == KeyCode::Tab {
                // `awaiting_cancel` is the state `handle_agents_key` actually
                // gates the confirm keys on, so it must also block the tab
                // switch (a preview object alone is not enough).
                if agents.composing
                    || agents.cancel_preview.is_some()
                    || agents.awaiting_cancel.is_some()
                {
                    return outcome;
                }
                switch_runtime_tab(runtime_popup, task_registry, children);
                return outcome;
            }
            if handle_agents_key(key, agents, children, detail_width, detail_height) {
                *runtime_popup = RuntimePopup::None;
            }
        }
        RuntimePopup::Kanban(kanban) => match kanban.handle_key(key) {
            KanbanKeyResult::Handled => {}
            KanbanKeyResult::Close => *runtime_popup = RuntimePopup::None,
            KanbanKeyResult::SwitchTab => {
                switch_runtime_tab(runtime_popup, task_registry, children);
            }
            // 弹窗本身不做 I/O：把意图交还事件循环，由它丢进后台线程。
            KanbanKeyResult::Action(action) => {
                outcome.kanban_action = Some(action);
            }
        },
    }
    outcome
}

/// Keys for the subagent tab. Returns true when the tab should close.
///
/// The list level navigates; the detail level is read-only apart from the two
/// interventions the design allows: a message (`m`, Enter to submit) and a
/// cancel (`k`, confirmed with `y`). Neither touches the socket here: the action
/// is recorded and the event loop carries it out, which keeps this function
/// testable without a daemon.
/// Open the subagent tab on one task's detail, from wherever it was asked for.
///
/// The tab owns the detail, so opening it means switching the popup to the
/// Agents tab and drilling straight to the task. The child list is replaced with
/// the snapshot the caller just read, so the detail's drill-down agrees with it.
fn open_agent_detail(
    runtime_popup: &mut RuntimePopup,
    children: &SubagentListState,
    task_id: String,
) {
    let mut agents = AgentsPopup::new(children.clone());
    agents.detail = Some(TraceDetailPopup::new(task_id));
    *runtime_popup = RuntimePopup::Agents(Box::new(agents));
}

fn handle_agents_key(
    key: KeyEvent,
    agents: &mut AgentsPopup,
    // The tab is the authority on its own snapshot (`agents.children`), which the
    // poller keeps current. The caller's copy is kept in the signature for API
    // stability but is no longer read here.
    _children: &SubagentListState,
    detail_width: u16,
    detail_height: u16,
) -> bool {
    // A clone of the snapshot so the cursor's `&mut self` and the state's
    // `&self` never overlap. The children are a snapshot; a clone per keypress
    // is cheap next to the socket fetches around it. Both the detail and the
    // list below read this one view, so they agree on what is on screen.
    let children_view = agents.children.clone();
    if let Some(detail) = &mut agents.detail {
        // A pending cancel confirmation takes every key, so a stray `m` cannot
        // quietly turn into a message while the daemon is asking to confirm.
        if let Some(token) = agents.awaiting_cancel.clone() {
            let task_id = detail.task_id().to_string();
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    agents.awaiting_cancel = None;
                    agents.pending = Some(super::trace::TraceAction::Cancel {
                        task_id,
                        confirmation_token: Some(token),
                    });
                }
                // `r` re-scopes the cancel and asks the daemon for a fresh
                // preview: the token from the old preview is not valid for a
                // different set of tasks.
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    let recursive = !agents
                        .cancel_preview
                        .as_ref()
                        .is_some_and(|preview| preview.recursive);
                    agents.awaiting_cancel = None;
                    agents.cancel_preview = None;
                    agents.cancel_recursive = recursive;
                    agents.pending = Some(super::trace::TraceAction::Cancel {
                        task_id,
                        confirmation_token: None,
                    });
                }
                _ => {
                    agents.awaiting_cancel = None;
                    agents.cancel_preview = None;
                    agents.status = Some("已取消该次操作".into());
                }
            }
            return false;
        }

        // Composing a message: the detail view owns the text until Enter.
        if agents.composing {
            match key.code {
                KeyCode::Enter => {
                    let text = detail.take_input();
                    agents.composing = false;
                    if text.trim().is_empty() {
                        agents.status = Some("消息为空，未发送".into());
                    } else {
                        agents.pending = Some(super::trace::TraceAction::SendMessage {
                            task_id: detail.task_id().to_string(),
                            text,
                        });
                    }
                }
                KeyCode::Esc => {
                    detail.take_input();
                    agents.composing = false;
                }
                KeyCode::Backspace => detail.input_backspace(),
                // A bare character (or Shift+char for uppercase/symbols) is
                // text. Ctrl/Alt combinations are commands, not literal input;
                // inserting them would send junk like "a" for Ctrl+a.
                KeyCode::Char(ch)
                    if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
                {
                    detail.input_push(ch)
                }
                _ => {}
            }
            return false;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                let popped = detail.pop();
                if !popped {
                    agents.detail = None;
                }
                agents.status = None;
                // Leaving/switching the task drops its pending confirmation and
                // in-flight label: they belong to the task being left.
                agents.clear_action_state();
            }
            KeyCode::Char('m') => {
                agents.composing = true;
                detail.take_input();
            }
            KeyCode::Char('k') => {
                // A fresh cancel always starts scoped to this task only; `r` is
                // the explicit per-preview opt-in to recurse.
                agents.cancel_recursive = false;
                agents.pending = Some(super::trace::TraceAction::Cancel {
                    task_id: detail.task_id().to_string(),
                    confirmation_token: None,
                });
            }
            KeyCode::Enter => {
                let task_id = detail.task_id().to_string();
                let targets = super::trace::drill_targets(&children_view, &task_id);
                match targets.len() {
                    0 => agents.status = Some("该任务没有可进入的子任务".into()),
                    1 => {
                        let child = targets[0].task_id.clone();
                        detail.push(child);
                        agents.status = None;
                        agents.clear_action_state();
                    }
                    n => {
                        agents.status = Some(format!("该任务有 {n} 个下级子任务，按数字键进入"));
                    }
                }
            }
            // `1`-`9` drill straight into that indexed child. Only the keys
            // that name a visible row act; anything past the count is a hint,
            // never an index panic.
            KeyCode::Char(c @ '1'..='9') => {
                let task_id = detail.task_id().to_string();
                let targets = super::trace::drill_targets(&children_view, &task_id);
                let index = (c as u8 - b'1') as usize;
                match targets.get(index) {
                    Some(target) => {
                        let child = target.task_id.clone();
                        detail.push(child);
                        agents.status = None;
                        agents.clear_action_state();
                    }
                    None => {
                        agents.status = Some(format!(
                            "没有第 {} 个下级子任务（共 {} 个）",
                            index + 1,
                            targets.len()
                        ));
                    }
                }
            }
            // `c` flips the children bar between auto/collapsed and expanded.
            KeyCode::Char('c') => {
                let task_id = detail.task_id().to_string();
                let count = super::trace::drill_targets(&children_view, &task_id).len();
                if count == 0 {
                    agents.status = Some("该任务没有下级子任务".into());
                } else {
                    detail.toggle_children_expanded(count);
                }
            }
            // Scrolling is over the TRACE body, not the whole popup. Clamp and
            // page-step against the same viewport the renderer draws, or the
            // user could never reach the top of a long trace and PageUp/Down
            // would skip unread lines.
            KeyCode::Up => {
                let (w, h) = trace_viewport(detail, &children_view, detail_width, detail_height);
                detail.feed_mut().scroll_clamped(-1, w, h);
            }
            KeyCode::Down => {
                let (w, h) = trace_viewport(detail, &children_view, detail_width, detail_height);
                detail.feed_mut().scroll_clamped(1, w, h);
            }
            // A page scrolls by one viewport (the trace body height), not one
            // line; the clamp keeps it from running past either end.
            KeyCode::PageUp => {
                let (w, h) = trace_viewport(detail, &children_view, detail_width, detail_height);
                detail.feed_mut().scroll_clamped(-(h as isize), w, h);
            }
            KeyCode::PageDown => {
                let (w, h) = trace_viewport(detail, &children_view, detail_width, detail_height);
                detail.feed_mut().scroll_clamped(h as isize, w, h);
            }
            KeyCode::Char('g') => detail.feed_mut().scroll_to_top(),
            KeyCode::Char('G') => detail.feed_mut().scroll_to_bottom(),
            _ => {}
        }
        return false;
    }

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => agents.list.move_up(&children_view),
        KeyCode::Down | KeyCode::Char('j') => agents.list.move_down(&children_view),
        // Space toggles the selected parent's fold; ← / → collapse / expand it.
        KeyCode::Char(' ') => agents.list.toggle_collapse(&children_view),
        KeyCode::Left => agents.list.collapse_selected(&children_view),
        KeyCode::Right => agents.list.expand_selected(&children_view),
        // `f` flips the active-only filter the list header advertises.
        KeyCode::Char('f') => agents.list.toggle_active_only(&children_view),
        KeyCode::Enter => {
            if let Some(task_id) = agents.list.selected_id(&children_view) {
                agents.detail = Some(TraceDetailPopup::new(task_id.to_string()));
            }
        }
        KeyCode::Esc | KeyCode::Char('q') => return true,
        _ => {}
    }
    false
}

/// The trace body's inner `(width, height)` for the detail drawn in the runtime
/// popup area `(area_width, area_height)`.
///
/// The detail owns the popup's whole area; the trace sits below its header and
/// optional children bar and above its dynamic footer, inside a border. This
/// wraps [`super::trace::detail_trace_viewport`] so the key/mouse handlers can
/// size their scroll clamp and page step with one call.
fn trace_viewport(
    detail: &TraceDetailPopup,
    children: &SubagentListState,
    area_width: u16,
    area_height: u16,
) -> (u16, u16) {
    let prompt = super::trace::DetailPrompt::default();
    super::trace::detail_trace_viewport(
        detail,
        children,
        &prompt,
        ratatui::layout::Rect::new(0, 0, area_width, area_height),
    )
}

/// A background action's reply, tagged with the task it belongs to so a reply
/// that arrives after the user switched tasks is dropped instead of applied to
/// the wrong detail.
#[derive(Debug)]
enum TraceActionOutcome {
    MessageSent(Result<String, String>),
    CancelPreviewReady {
        task_id: String,
        recursive: bool,
        result: Result<CancelPreviewInfo, String>,
    },
    CancelConfirmed {
        task_id: String,
        result: Result<String, String>,
    },
}

/// The background action channel: dispatched from the frame loop, drained by it
/// on the next frame.
#[derive(Debug)]
struct TraceOutcomeChannel {
    tx: tokio::sync::mpsc::UnboundedSender<TraceActionOutcome>,
    rx: tokio::sync::mpsc::UnboundedReceiver<TraceActionOutcome>,
}

impl TraceOutcomeChannel {
    fn new() -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self { tx, rx }
    }
}

/// The resolved daemon socket, cached with a retry deadline.
///
/// A session with no running daemon would otherwise resolve and attempt one
/// connection per frame. Resolution is cheap but the failing `connect()` is
/// not; a short backoff makes the miss cost one attempt per interval instead.
/// A resolved path is trusted for the rest of the session: it is derived from
/// the instance home and the project runtime directory, neither of which moves
/// under a live TUI.
#[derive(Debug, Default)]
struct TraceSocketCache {
    resolved: Option<std::path::PathBuf>,
    retry_at: Option<std::time::Instant>,
}

impl TraceSocketCache {
    /// Resolve the socket now, or `None` while the backoff from the last miss
    /// is still running.
    fn get_or_resolve(&mut self, workdir: &std::path::Path) -> Option<std::path::PathBuf> {
        self.get_or_resolve_with(|| trace_socket_for(workdir))
    }

    /// The seam behind [`Self::get_or_resolve`]: the resolver is injectable so a
    /// test can pin the result and count how often it is consulted without
    /// touching process-wide environment or the real socket layout.
    fn get_or_resolve_with(
        &mut self,
        resolve: impl FnOnce() -> Option<std::path::PathBuf>,
    ) -> Option<std::path::PathBuf> {
        if let Some(path) = &self.resolved {
            return Some(path.clone());
        }
        if let Some(retry_at) = self.retry_at
            && std::time::Instant::now() < retry_at
        {
            return None;
        }
        match resolve() {
            Some(path) => {
                self.resolved = Some(path.clone());
                self.retry_at = None;
                Some(path)
            }
            None => {
                self.retry_at = Some(std::time::Instant::now() + TRACE_SOCKET_RETRY_BACKOFF);
                None
            }
        }
    }
}

/// How long a missing daemon is left alone before the socket is resolved again.
const TRACE_SOCKET_RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_secs(2);

/// Resolve the daemon socket for `workdir`, or `None` when it cannot be named.
///
/// The pre-task code handed the *workdir* to `IpcTraceSource`, which then
/// connect()ed to a directory. This is the single place that turns a workdir
/// into the `.sock` the daemon actually listens on.
fn trace_socket_for(workdir: &std::path::Path) -> Option<std::path::PathBuf> {
    crate::runtime_socket_for(workdir).ok()
}

/// [`trace_socket_for`] with the instance home passed explicitly, so a test can
/// pin the layout without mutating process-wide environment variables.
#[cfg(test)]
fn trace_socket_for_with_home(
    workdir: &std::path::Path,
    instance_home: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, yi_agent_store::ipc::IpcError> {
    let runtime_dir = crate::runtime_directory_for(workdir);
    let home = match instance_home {
        Some(home) => home.to_path_buf(),
        None => yi_agent_store::scope::instance_home_for_sockets()
            .ok_or(yi_agent_store::ipc::IpcError::InstanceHomeUnavailable)?,
    };
    Ok(yi_agent_store::scope::daemon_socket(&runtime_dir, &home))
}

/// Everything the subagent tab needs from the daemon that outlives one frame.
#[derive(Debug, Default)]
struct TraceRuntime {
    socket: TraceSocketCache,
    outcomes: Option<TraceOutcomeChannel>,
    poller: Option<SubagentPollerHandle>,
    /// The socket the current `TraceStreams` was built from. `TraceStreams`
    /// does not expose its source, so this is how the loop notices the socket
    /// moved (instance switch) and rebuilds.
    built_socket: Option<std::path::PathBuf>,
}

impl TraceRuntime {
    /// Take the newest snapshot the poller has produced, if any arrived.
    fn latest_snapshot(&mut self) -> Option<SubagentListState> {
        self.poller
            .as_mut()
            .and_then(SubagentPollerHandle::take_latest)
    }

    /// Start the poller once, if a root is attached and a runtime exists.
    fn ensure_poller(&mut self, workdir: &std::path::Path) {
        if self.poller.is_some() {
            return;
        }
        if crate::tui::subagents::current_attached_root().is_none() {
            return;
        }
        if let Some(handle) = SubagentPollerHandle::start(workdir.to_path_buf()) {
            self.poller = Some(handle);
        }
    }

    /// Tell the poller whether the popup is open, so it picks its interval.
    fn set_popup_open(&mut self, open: bool) {
        if let Some(poller) = self.poller.as_ref() {
            poller.set_popup_open(open);
        }
    }

    /// Stop the background poller and drop its handle.
    fn stop_background(&mut self) {
        if let Some(poller) = self.poller.take() {
            poller.stop();
        }
    }
}

/// One background snapshot poller for the subagent tab.
///
/// Started only when a root is attached and a tokio runtime is available. It
/// calls the blocking `ListTaskSummaries` IPC on a blocking worker, never on an
/// async worker, and pushes the newest snapshot back over a channel. The poll
/// interval is 500ms while the popup is open and 1.5s while it is closed, so a
/// closed tab still feeds the status bar without polling at full rate.
#[derive(Debug)]
struct SubagentPollerHandle {
    popup_open: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    rx: tokio::sync::mpsc::UnboundedReceiver<SubagentListState>,
    /// Kept in tests so a snapshot can be injected without a daemon or a
    /// spawned task; unused in production where the task owns the sender.
    #[cfg(test)]
    tx: tokio::sync::mpsc::UnboundedSender<SubagentListState>,
}

impl SubagentPollerHandle {
    /// Spawn the poller, or `None` when there is no tokio runtime to spawn on.
    fn start(workdir: std::path::PathBuf) -> Option<Self> {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let popup_open = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        #[cfg(test)]
        let test_tx = tx.clone();
        let open_flag = Arc::clone(&popup_open);
        let stop_flag = Arc::clone(&stop);
        handle.spawn(async move {
            while !stop_flag.load(Ordering::Relaxed) {
                let delay = if open_flag.load(Ordering::Relaxed) {
                    SUBAGENT_POLL_OPEN
                } else {
                    SUBAGENT_POLL_CLOSED
                };
                tokio::time::sleep(delay).await;
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                // `subagent_children_at` is blocking Unix-socket IPC: keep it
                // off the async worker.
                let dir = workdir.clone();
                let snapshot = tokio::task::spawn_blocking(move || {
                    // A detached session has no children to poll for; skip the
                    // IPC entirely instead of reporting a misleading empty list.
                    crate::tui::subagents::current_attached_root()?;
                    match trace_socket_for(&dir) {
                        Some(socket) => Some(subagent_children_at(&socket)),
                        None => Some(SubagentListState::default()),
                    }
                })
                .await;
                let Ok(snapshot) = snapshot else {
                    break;
                };
                let Some(snapshot) = snapshot else {
                    continue;
                };
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                if tx.send(snapshot).is_err() {
                    break;
                }
            }
        });
        Some(Self {
            popup_open,
            stop,
            rx,
            #[cfg(test)]
            tx: test_tx,
        })
    }

    /// Tell the poller whether the popup is open, so it can pick its interval.
    fn set_popup_open(&self, open: bool) {
        self.popup_open.store(open, Ordering::Relaxed);
    }

    /// The newest snapshot, dropping any older ones still queued.
    fn take_latest(&mut self) -> Option<SubagentListState> {
        let mut latest = None;
        while let Ok(snapshot) = self.rx.try_recv() {
            latest = Some(snapshot);
        }
        latest
    }

    /// Ask the loop to exit. The task checks the flag between IPC calls, so it
    /// never outlives the view for long and never blocks the exit.
    fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// A handle backed by nothing: no task, no runtime. Tests push snapshots in
    /// with [`Self::push_snapshot`] to exercise the frame loop's drain path.
    #[cfg(test)]
    fn detached() -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            popup_open: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            rx,
            tx,
        }
    }

    /// Queue one snapshot as if the poller had just produced it.
    #[cfg(test)]
    fn push_snapshot(&self, snapshot: SubagentListState) {
        let _ = self.tx.send(snapshot);
    }
}

/// How often the snapshot poller runs while the popup is open / closed.
const SUBAGENT_POLL_OPEN: std::time::Duration = std::time::Duration::from_millis(500);
const SUBAGENT_POLL_CLOSED: std::time::Duration = std::time::Duration::from_millis(1_500);

/// Dispatch an action to a blocking worker so the frame loop never blocks on a
/// Unix-socket round trip.
fn dispatch_trace_action(
    action: TraceAction,
    recursive: bool,
    socket: Option<std::path::PathBuf>,
    tx: &tokio::sync::mpsc::UnboundedSender<TraceActionOutcome>,
) {
    let Some(socket) = socket else {
        let _ = tx.send(failed_outcome(action, recursive));
        return;
    };
    let tx = tx.clone();
    // `sync_trace_streams` normally runs inside the TUI's tokio runtime, but a
    // synchronous test or a no-runtime caller must not panic here. Without a
    // handle, fail the action immediately so the caller still gets a terminal
    // outcome and its `busy_label` clears.
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(move || {
                let outcome = run_trace_action(action, recursive, &socket);
                let _ = tx.send(outcome);
            });
        }
        Err(_) => {
            let _ = tx.send(failed_outcome(action, recursive));
        }
    }
}

/// The outcome for an action that could not even reach a socket.
fn failed_outcome(action: TraceAction, recursive: bool) -> TraceActionOutcome {
    let error = || "无法连接 daemon".to_string();
    match action {
        TraceAction::SendMessage { .. } => TraceActionOutcome::MessageSent(Err(error())),
        TraceAction::Cancel {
            task_id,
            confirmation_token: None,
        } => TraceActionOutcome::CancelPreviewReady {
            task_id,
            recursive,
            result: Err(error()),
        },
        TraceAction::Cancel {
            task_id,
            confirmation_token: Some(_),
        } => TraceActionOutcome::CancelConfirmed {
            task_id,
            result: Err(error()),
        },
    }
}

/// The blocking half of [`dispatch_trace_action`]: do the IPC and map the reply
/// straight onto an outcome. Runs on a blocking worker only.
fn run_trace_action(
    action: TraceAction,
    recursive: bool,
    socket: &std::path::Path,
) -> TraceActionOutcome {
    match action {
        TraceAction::SendMessage { task_id, text } => {
            TraceActionOutcome::MessageSent(daemon_user_message_at(socket, &task_id, &text))
        }
        TraceAction::Cancel {
            task_id,
            confirmation_token: None,
        } => TraceActionOutcome::CancelPreviewReady {
            task_id: task_id.clone(),
            recursive,
            result: preview_cancel_info_at(socket, &task_id, recursive),
        },
        TraceAction::Cancel {
            task_id,
            confirmation_token: Some(token),
        } => TraceActionOutcome::CancelConfirmed {
            task_id: task_id.clone(),
            result: daemon_cancel_at(socket, &task_id, recursive, Some(&token)),
        },
    }
}

/// Apply one background reply to the tab.
///
/// The guard is the point: a reply for a task that is no longer on screen is
/// dropped. Without it, a slow preview for the previous task could arm the
/// confirmation state of the task the user just opened.
fn apply_trace_action_outcome(agents: &mut AgentsPopup, outcome: TraceActionOutcome) {
    match outcome {
        TraceActionOutcome::MessageSent(result) => {
            agents.busy_label = None;
            agents.in_flight_task = None;
            agents.status = Some(match result {
                Ok(message) => message,
                Err(error) => format!("发送失败: {error}"),
            });
        }
        TraceActionOutcome::CancelPreviewReady {
            task_id,
            recursive,
            result,
        } => {
            // Clear the busy label when this is the request we were waiting on,
            // even if the user has since switched tasks: otherwise the footer
            // would keep saying "正在获取取消预览…" forever.
            if agents.in_flight_task.as_deref() == Some(task_id.as_str()) {
                agents.busy_label = None;
                agents.in_flight_task = None;
            }
            if !agents.is_current_task(&task_id) {
                return;
            }
            match result {
                Ok(mut preview) => {
                    preview.recursive = recursive;
                    agents.awaiting_cancel = Some(preview.token.clone());
                    agents.cancel_preview = Some(preview);
                    agents.status = Some(format!("继续按 y 确认取消 {task_id}"));
                }
                Err(error) => {
                    agents.awaiting_cancel = None;
                    agents.cancel_preview = None;
                    agents.status = Some(format!("取消预览失败: {error}"));
                }
            }
        }
        TraceActionOutcome::CancelConfirmed { task_id, result } => {
            if agents.in_flight_task.as_deref() == Some(task_id.as_str()) {
                agents.busy_label = None;
                agents.in_flight_task = None;
            }
            if !agents.is_current_task(&task_id) {
                return;
            }
            agents.awaiting_cancel = None;
            agents.cancel_preview = None;
            agents.status = Some(match result {
                Ok(message) => message,
                Err(error) => format!("取消失败: {error}"),
            });
        }
    }
}

/// Ask the daemon for a cancel preview, keeping the whole answer.
fn preview_cancel_info_at(
    socket: &std::path::Path,
    task_id: &str,
    recursive: bool,
) -> Result<CancelPreviewInfo, String> {
    let response = yi_agent_store::ipc::send_request(
        socket,
        yi_agent_store::ipc::IpcRequest::PreviewCancel {
            task_id: task_id.to_owned(),
            recursive,
        },
    )
    .map_err(|error| error.to_string())?;
    match response {
        yi_agent_store::ipc::IpcResponse::CancelPreview {
            confirmation_token,
            task_ids,
            unmerged_deliveries,
            ..
        } => Ok(CancelPreviewInfo {
            token: confirmation_token,
            recursive,
            affected_tasks: task_ids.len(),
            unmerged_deliveries: unmerged_deliveries.len(),
        }),
        yi_agent_store::ipc::IpcResponse::Error { code, message } => Err(format!(
            "daemon 拒绝取消预览: {}",
            format_ipc_error(code, message)
        )),
        _ => Err("daemon 返回了非取消预览响应".into()),
    }
}

/// Keep at most one trace stream open, for whatever the subagent tab shows.
///
/// Runs once per frame *before* drawing so the first detail frame already has
/// its backlog, instead of flashing "no trace" and filling in on the next frame.
/// It drains finished background work, dispatches any newly recorded action,
/// folds in the latest snapshot, then points the stream at the open detail.
fn sync_trace_streams(
    streams: &mut Option<super::trace::TraceStreams>,
    trace: &mut TraceRuntime,
    runtime_popup: &mut RuntimePopup,
    list: &mut SubagentListState,
    workdir: &std::path::Path,
    width: u16,
) {
    let socket = trace.socket.get_or_resolve(workdir);

    // 1a. Fold in the newest poller snapshot every frame, regardless of any
    //     action being in flight. The poller also runs while the popup is
    //     closed, so the shared list (status bar, list tab) must adopt it —
    //     otherwise a closed popup queues snapshots nobody reads.
    if let Some(snapshot) = trace.latest_snapshot() {
        *list = snapshot.clone();
        if let RuntimePopup::Agents(agents) = runtime_popup {
            agents.apply_snapshot(snapshot);
        }
    }

    // 1b. Apply whatever actions finished in the background since the last
    //     frame. Only an open tab can show their effect.
    if let Some(channel) = trace.outcomes.as_mut() {
        let pending: Vec<TraceActionOutcome> =
            std::iter::from_fn(|| channel.rx.try_recv().ok()).collect();
        if let RuntimePopup::Agents(agents) = runtime_popup {
            for outcome in pending {
                apply_trace_action_outcome(agents, outcome);
            }
        }
    }

    // 2. Dispatch any action the user just recorded, and note it is in flight.
    let (showing, action) = match runtime_popup {
        RuntimePopup::Agents(agents) => {
            let action = agents.pending.take();
            if let Some(action) = action.as_ref() {
                let channel = trace.outcomes.get_or_insert_with(TraceOutcomeChannel::new);
                agents.busy_label = Some(busy_label_for(action));
                agents.in_flight_task = Some(action_task_id(action));
                dispatch_trace_action(
                    action.clone(),
                    agents.cancel_recursive,
                    socket.clone(),
                    &channel.tx,
                );
            }
            let showing = agents
                .detail
                .as_ref()
                .map(|detail| detail.task_id().to_string());
            (showing, action)
        }
        _ => (None, None),
    };
    let _ = action;

    // 3. The stream must not outlive the view it feeds: no open detail closes
    //    it, so a later visit re-reads the backlog instead of resuming a stream
    //    whose snapshot was never shown.
    let Some(task_id) = showing else {
        if let Some(streams) = streams {
            streams.close();
        }
        trace.built_socket = None;
        return;
    };
    let Some(socket) = socket else {
        if let Some(streams) = streams {
            streams.close();
        }
        trace.built_socket = None;
        if let RuntimePopup::Agents(agents) = runtime_popup {
            // Only on the transition into "no socket": a per-frame overwrite
            // would clobber a status the user just earned (a send failure, a
            // preview result) while the 2s backoff is still running.
            if agents.status.is_none() {
                agents.status = Some("无法连接 daemon: 未找到 runtime socket".into());
            }
        }
        return;
    };
    // Rebuild the source when the resolved socket changed, so a stale source
    // never points at a socket that is no longer the live one.
    if trace.built_socket.as_deref() != Some(socket.as_path()) {
        let source = super::trace::IpcTraceSource::new(socket.clone());
        *streams = Some(super::trace::TraceStreams::new(Box::new(source)));
        trace.built_socket = Some(socket);
    }
    let RuntimePopup::Agents(agents) = runtime_popup else {
        return;
    };
    let Some(detail) = &mut agents.detail else {
        return;
    };
    if let Some(streams) = streams.as_mut() {
        streams.sync(Some(&task_id), detail.feed_mut(), width);
    }
}

/// The footer label for an action that just went out.
fn busy_label_for(action: &TraceAction) -> String {
    match action {
        TraceAction::SendMessage { .. } => "正在发送消息…".into(),
        TraceAction::Cancel {
            confirmation_token: None,
            ..
        } => "正在获取取消预览…".into(),
        TraceAction::Cancel {
            confirmation_token: Some(_),
            ..
        } => "正在取消…".into(),
    }
}

/// The task an action belongs to, recorded so a stale reply can be told apart
/// from the one the current footer is waiting on.
fn action_task_id(action: &TraceAction) -> String {
    match action {
        TraceAction::SendMessage { task_id, .. } | TraceAction::Cancel { task_id, .. } => {
            task_id.clone()
        }
    }
}

fn process_detail_max_scroll(
    detail: &ProcessDetailPopup,
    processes: &[yi_agent_tools::ManagedProcessSnapshot],
    process_outputs: &std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
    width: u16,
    height: u16,
) -> usize {
    processes
        .iter()
        .find(|process| process.process_id == detail.process_id)
        .map(|process| {
            super::process_popup::process_detail_line_count(
                process,
                process_outputs.get(&detail.process_id),
                width,
            )
            .saturating_sub(height as usize)
        })
        .unwrap_or(0)
}

/// Handle a key event for the bash popup state machine.
fn handle_bash_popup_key(
    key: KeyEvent,
    bash_popup: &mut BashPopup,
    task_registry: &RunningTaskRegistry,
    kill_tx: &tokio::sync::mpsc::Sender<String>,
    detail_width: u16,
) {
    match bash_popup {
        BashPopup::List(p) => match key.code {
            KeyCode::Up => p.move_up(),
            KeyCode::Down => p.move_down(),
            KeyCode::Enter => {
                if let Some(id) = p.selected_id() {
                    *bash_popup = BashPopup::Detail(DetailPopup::new(id.to_string()));
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                *bash_popup = BashPopup::None;
            }
            _ => {}
        },
        BashPopup::Detail(d) => match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                // Back to list (rebuild ids from registry so new tasks appear)
                let ids: Vec<String> = task_registry.list().iter().map(|t| t.id.clone()).collect();
                if ids.is_empty() {
                    *bash_popup = BashPopup::None;
                } else {
                    *bash_popup = BashPopup::List(ListPopup::new(ids));
                }
            }
            KeyCode::Char('k') => {
                // Only allow kill on running tasks.
                let is_running = task_registry
                    .get(&d.task_id)
                    .map(|t| t.status == super::state::TaskStatus::Running)
                    .unwrap_or(false);
                if is_running {
                    *bash_popup = BashPopup::ConfirmKill(ConfirmKill {
                        task_id: d.task_id.clone(),
                    });
                }
            }
            KeyCode::Up => {
                d.scroll_up(1);
            }
            KeyCode::Down => {
                let lines = task_registry
                    .get(&d.task_id)
                    .map(|t| super::bash_popup::detail_line_count(t, detail_width))
                    .unwrap_or(0);
                d.scroll_down(1, lines);
            }
            KeyCode::Char('f') => {
                d.scroll_to_bottom();
            }
            _ => {}
        },
        BashPopup::ConfirmKill(ck) => match key.code {
            KeyCode::Char('y') => {
                // Ask the agent driver to cancel this one tool call. Cancelling
                // the call drops the bash tool's future, which is what reaps the
                // command's whole process group — so this stops the command, not
                // just our wait for it. The driver answers by emitting a
                // `ToolExit` and an error `ToolResult`, which flips the registry
                // entry out of `Running` on its own.
                //
                // A failed send means the driver is gone (run over / app
                // shutting down); the task cannot be running then either, so the
                // entry is finalized directly to stop the timer.
                if kill_tx.try_send(ck.task_id.clone()).is_err() {
                    // `try_send` can only fail for a full or closed channel; a
                    // full one means the driver is busy and will drain it, so
                    // only the closed case needs the local fallback.
                    if kill_tx.is_closed() {
                        tracing::warn!(
                            tool_call = %ck.task_id,
                            "kill request dropped: the agent driver is gone"
                        );
                    }
                }
                let ids: Vec<String> = task_registry.list().iter().map(|t| t.id.clone()).collect();
                if ids.is_empty() {
                    *bash_popup = BashPopup::None;
                } else {
                    *bash_popup = BashPopup::List(ListPopup::new(ids));
                }
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                *bash_popup = BashPopup::Detail(DetailPopup::new(ck.task_id.clone()));
            }
            _ => {}
        },
        BashPopup::None => {}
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
fn intercept_side_command(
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
fn side_command_name(text: &str) -> Option<&str> {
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
fn execute_side_command_in_main(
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
    let Some(commands) = channels.side.as_ref() else {
        notice(history, "本次会话未启用旁支（/side 不可用）".to_string());
        return KeyOutcome::None;
    };

    match command {
        SideInput::Open { question } => {
            // 已经把旁支建出来了就先把视图切回去,别等 driver 回帧:
            // 已有旁支时 driver 走幂等路径,只补一帧 `SideStatus`,而那个帧
            // 更新状态但不切视图（否则后台流式输出会把正在看主会话的人拽走）。
            // 用户显式敲 `/side` 才是「我要看旁支」的信号,必须当场生效。
            if let Some(view) = side.active_side()
                && view.is_live()
            {
                let (side_id, generation) = (view.side_id.clone(), view.generation);
                side.views.open(side_id, generation);
            }
            // 首次进入才分配 entry：重复 `/side` 是「定位当前环境」，沿用
            // 同一个 entry，于是迟到的重复首问不会被当成新的进入。
            let entry_id = side
                .entry_id
                .clone()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            side.entry_id = Some(entry_id.clone());
            let _ = commands.try_send(crate::side_driver::SideDriverCommand::Open {
                entry_id,
                request_id: uuid::Uuid::new_v4().to_string(),
                question,
            });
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
fn handle_side_paste(text: String, side: &mut SideSession, popup: &mut Option<CommandPopup>) {
    side.input.insert_str(&text);
    sync_popup(popup, &side.input.buffer, PopupScope::Side);
}

/// 是否是一条「管理命令」（主会话的斜杠命令）。
///
/// 判据是**命令目录**而不是硬编码名单:主会话新增一条 `/foo` 时,旁支自动
/// 把它当管理命令拒绝,而不需要有人记得来这里补一行。
fn is_management_command(text: &str) -> bool {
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
fn management_command_rejection(text: &str) -> String {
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
fn side_status_label(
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
struct SideParentState {
    running: bool,
    awaiting_approval: bool,
}

/// 旁支里父会话状态的短文案。
///
/// 这三个词现在是旁支身份的唯一措辞来源（原来的转录首行 header 已删除，
/// 因为它遮住旁支第一条正文）。父会话的审批**详情**只能回父视图看，
/// 这里只允许一句状态（spec §7）。
fn side_parent_state_text(parent: SideParentState) -> String {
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
fn visible_side_target(side: &SideSession) -> Option<ConversationTarget> {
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
fn send_side_command(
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
fn submit_side_draft(side: &mut SideSession, channels: &TuiChannels) -> KeyOutcome {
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
fn leave_side_session(side: &mut SideSession, channels: &TuiChannels) -> bool {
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
fn restore_rejected_side_draft(side: &mut SideSession, text: &str) {
    if side.input.buffer.is_empty() {
        side.input.insert_str(text);
    }
}

/// 旁支本地命令（`/cost`、`/config`、`/help`）的输出文案。
fn side_local_command_text(side: &SideSession, name: &str) -> String {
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

fn handle_side_key(
    key: KeyEvent,
    side: &mut SideSession,
    channels: &TuiChannels,
    popup: &mut Option<CommandPopup>,
    input_width: u16,
) -> KeyOutcome {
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
            let max = side.history.max_scroll_offset(80, 24);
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
enum ApprovalRoute {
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
fn route_parent_approval_key(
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
                if matches!(outcome, KeyOutcome::Quit) {
                    return ApprovalRoute::Handled(outcome);
                }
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

/// 父审批态「命令模式」里执行一条命令。
///
/// 白名单刻意很小:只有 `/side`(`/btw`)、`/back`、`/side-close`、`/help`
/// 与 `/quit`（spec §10.2）。其余命令一律拒绝并**保留输入**——在审批提示
/// 上面执行 `/clear`、`/model` 之类的命令会让用户误以为对话框还能继续编辑，
/// 而且这些命令会在审批未决时改变父会话状态。
///
/// 本函数**不**触碰 `decision` 通道:命令永远不等于批准。
#[allow(clippy::too_many_arguments)]
fn exec_approval_command(
    text: String,
    input: &mut InputLine,
    history: &mut HistoryState,
    history_width: u16,
    side: &mut SideSession,
    channels: &TuiChannels,
    side_capable: bool,
) -> KeyOutcome {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return KeyOutcome::None;
    }
    let name = trimmed
        .trim_start_matches('/')
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();

    // 退出类：与主视图一致。
    if is_exit_command(trimmed) {
        return KeyOutcome::Quit;
    }

    // 旁支命令在这里与主视图共用同一份执行逻辑:审批态不是另一套命令语义,
    // 只是「Enter 的默认含义」不同。共用可以保证 /back 在主视图与审批态里
    // 给出同一句话,而不是两处各写一份、慢慢长出分歧。
    if side_command_name(trimmed).is_some() {
        return match crate::tui::side::classify_conversation_input(trimmed, false) {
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
        return KeyOutcome::None;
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
    KeyOutcome::None
}

/// 审批命令模式的白名单文案。
///
/// 与 [`exec_approval_command`] 的分支必须同步:帮助里说能用的命令,
/// 一定是真的能用的。桌面端 `/help` 的旁问分组同源（spec §4.1 三端一致）。
fn approval_command_line() -> String {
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
fn submit_side_question(side: &mut SideSession, channels: &TuiChannels, question: String) {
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
fn format_side_usage(side: &SideSession) -> String {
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
fn format_picker_item(kind: ModelPickerKind, item: &PickerItem) -> String {
    match item {
        PickerItem::FollowGlobal => {
            // 角色面板里「跟随」的对象是子 agent 默认，不是全局默认。
            if matches!(kind, ModelPickerKind::SubagentRole(_)) {
                format!("  {FOLLOW_SUBAGENT_LABEL}")
            } else {
                format!("  {FOLLOW_GLOBAL_LABEL}")
            }
        }
        PickerItem::Role { role, current } => {
            let bound = current.as_deref().unwrap_or(FOLLOW_SUBAGENT_LABEL);
            format!("  {}  {bound}", role.display_name())
        }
        PickerItem::Action(ModelPickerAction::AddModel) => "  + 新增模型".to_string(),
        PickerItem::Action(ModelPickerAction::OpenSetDefault) => "  设置默认模型...".to_string(),
        PickerItem::Action(ModelPickerAction::OpenSetSubagent) => {
            "  设置子 agent 模型...".to_string()
        }
        PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles) => {
            "  按角色设置子 agent 模型（高级）...".to_string()
        }
        PickerItem::Model {
            name,
            provider,
            model,
            is_default,
            is_subagent,
            is_current,
        } => {
            // 子选择器（`Default`/`Subagent`）里没有「当前」这些概念，只列名字。
            if kind != ModelPickerKind::Session {
                return format!("  {name}");
            }
            let mut marks = Vec::new();
            if *is_current {
                marks.push("[当前]");
            }
            if *is_default {
                marks.push("[默认]");
            }
            if *is_subagent {
                marks.push("[子 agent]");
            }
            let suffix = if marks.is_empty() {
                String::new()
            } else {
                format!("  {}", marks.join(" "))
            };
            format!("  {name}  ({provider} · {model}){suffix}")
        }
    }
}

/// `/model`（`Session`）及 `set-default` / `set-subagent` 的选择器浮层。
///
/// 与向导同一套视觉语法（`Clear` + 带边框 `Block`），选中行用
/// `sel_fg`/`sel_bg` 反色——和既有列表弹窗一致，用户不必学第三种「选中」画法。
fn render_model_picker(
    frame: &mut ratatui::Frame<'_>,
    picker: &ModelPicker,
    area: ratatui::layout::Rect,
    theme: TuiTheme,
) {
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span, Text};
    use ratatui::widgets::{Block, Borders, Clear, Paragraph};

    let title = match picker.kind {
        ModelPickerKind::Session => "选择模型".to_string(),
        ModelPickerKind::Default => "选择默认模型".to_string(),
        ModelPickerKind::Subagent => "选择子 agent 模型".to_string(),
        ModelPickerKind::SubagentRoles => "按角色设置子 agent 模型".to_string(),
        ModelPickerKind::SubagentRole(role) => format!("{} 子 agent 模型", role.display_name()),
    };

    let dim = Style::new().fg(theme.fg_faint).add_modifier(Modifier::DIM);
    let selected_style = Style::new().fg(theme.sel_fg).bg(theme.sel_bg);

    // 先把条目展开成显示行：在模型/跟随项与动作项之间插入一条**不可选**的分隔行。
    // 滚动必须按显示行下标算（含这条分隔行），否则一旦插入分隔行，`selected`
    // 与屏幕上第几行的对应关系就错位，末尾动作项会滚出可视区。
    enum DisplayRow {
        Item { text: String, selected: bool },
        Separator,
    }
    let mut rows: Vec<DisplayRow> = Vec::with_capacity(picker.items.len() + 1);
    let mut selected_row_idx: usize = 0;
    let mut seen_non_action = false;
    let mut inserted_sep = false;
    for (index, item) in picker.items.iter().enumerate() {
        let is_action = matches!(item, PickerItem::Action(_));
        if is_action && seen_non_action && !inserted_sep {
            rows.push(DisplayRow::Separator);
            inserted_sep = true;
        }
        if !is_action {
            seen_non_action = true;
        }
        let is_selected = index == picker.selected;
        if is_selected {
            selected_row_idx = rows.len();
        }
        rows.push(DisplayRow::Item {
            text: format_picker_item(picker.kind, item),
            selected: is_selected,
        });
    }

    // 行数 + 边框 2 行 + 提示 1 行。上限 20，避免在超大终端占满一屏。
    let wanted = rows.len() as u16 + 3;
    let height = wanted.clamp(6, 20).min(area.height);
    let width = area.width.saturating_sub(4).clamp(44, 76).min(area.width);
    let box_area = ratatui::layout::Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 3,
        width,
        height,
    };
    frame.render_widget(Clear, box_area);

    let visible = usize::from(box_area.height.saturating_sub(3));
    let start = if selected_row_idx >= visible && visible > 0 {
        selected_row_idx + 1 - visible
    } else {
        0
    };
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(visible + 1);
    for row in rows.into_iter().skip(start).take(visible) {
        match row {
            DisplayRow::Separator => {
                lines.push(Line::from(Span::styled("  ── 操作 ──".to_string(), dim)));
            }
            DisplayRow::Item { text, selected } => {
                if selected {
                    lines.push(Line::from(Span::styled(text, selected_style)));
                } else {
                    lines.push(Line::from(text));
                }
            }
        }
    }
    lines.push(Line::from(Span::styled(
        "↑↓ 选择 · Enter 确认 · Esc 取消".to_string(),
        dim,
    )));
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(Block::default().borders(Borders::ALL).title(title)),
        box_area,
    );
}

/// Where the current effective reasoning effort comes from.
///
/// `/effort` must name the source, because "已设置 high" is useless when the
/// user cannot tell whether it is this session's override or the catalog
/// entry's default: the fix differs (clear the override vs edit the entry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EffortSource {
    /// No value anywhere: the field is not sent and the model uses its own default.
    Unset,
    /// `/model`-style session override (what `/effort <tier>` sets).
    Session,
    /// The selected catalog entry's `reasoning_effort`.
    Entry,
}

impl EffortSource {
    fn label(self) -> &'static str {
        match self {
            Self::Unset => "未设置（使用模型默认）",
            Self::Session => "本会话覆盖",
            Self::Entry => "清单条目默认",
        }
    }
}

/// Resolve the effective effort and its source from the live session state.
///
/// Precedence mirrors the app-server and the startup resolver exactly: a session
/// override always wins; with no override, an **injected** package means no
/// catalog entry applies (the request carries no field); otherwise the selected
/// entry — `current_model_ref`, else the catalog's `default_model` — supplies
/// the value, and with none of those the field is not sent.
///
/// `current_model_ref` is the user-selected display name, and an absent one
/// means "follow the catalog's `default_model`". `model_injected` comes from the
/// real config (`RuntimeConfig::model_injected`) via [`TuiConfigSnapshot`]; it
/// must be truthful, never synthesized from the catalog, or this reports a
/// catalog tier the request will not carry.
///
/// The entry selection is `models::effective_entry_with_injection` — the *same*
/// function `models::resolve_effective` drives the startup/send path with, so
/// the effort `/effort` reports is the one the request carries (design §4.2
/// level 2). The cross-checks are
/// `main::tests::startup_sends_the_effort_the_tui_reports` and
/// `main::tests::an_injected_startup_reports_the_effort_it_sends`.
pub(crate) fn resolve_effort_state(
    session_effort: Option<&str>,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    current_model_ref: Option<&str>,
    model_injected: bool,
) -> (Option<String>, EffortSource) {
    if let Some(tier) = session_effort {
        return (Some(tier.to_string()), EffortSource::Session);
    }
    let entry = yi_agent_runtime::models::effective_entry_with_injection(
        catalog,
        current_model_ref,
        model_injected,
    );
    match entry.and_then(|e| e.reasoning_effort.as_deref()) {
        Some(tier) => (Some(tier.to_string()), EffortSource::Entry),
        None => (None, EffortSource::Unset),
    }
}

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

fn daemon_agents_summary(workdir: &std::path::Path, args: Option<&str>) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_agents_summary_at(&socket, args)
}

#[cfg(test)]
fn daemon_agent_detail_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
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

fn parse_cancel_args(args: Option<&str>) -> Result<(&str, bool, Option<&str>), String> {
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

fn parse_retry_args(args: Option<&str>) -> Result<&str, String> {
    parse_pause_resume_args(args, "retry")
}

fn parse_review_args(args: Option<&str>) -> Result<&str, String> {
    parse_pause_resume_args(args, "review")
}

fn parse_pause_resume_args<'a>(args: Option<&'a str>, command: &str) -> Result<&'a str, String> {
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

fn parse_user_message_args(args: Option<&str>) -> Result<(&str, &str), String> {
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

fn daemon_user_message(
    workdir: &std::path::Path,
    task_id: &str,
    message: &str,
) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_user_message_at(&socket, task_id, message)
}

fn daemon_user_message_at(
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

fn daemon_task_session_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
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

fn daemon_retry(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    let session_id = daemon_task_session_at(&socket, task_id)?;
    daemon_retry_at(&socket, &session_id, task_id)
}

fn daemon_pause(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    let session_id = daemon_task_session_at(&socket, task_id)?;
    daemon_pause_at(&socket, &session_id, task_id)
}

fn daemon_pause_at(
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

fn daemon_resume(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    let session_id = daemon_task_session_at(&socket, task_id)?;
    daemon_resume_at(&socket, &session_id, task_id)
}

fn daemon_resume_at(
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

fn daemon_retry_at(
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

fn daemon_cancel(
    workdir: &std::path::Path,
    task_id: &str,
    recursive: bool,
    confirmation: Option<&str>,
) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_cancel_at(&socket, task_id, recursive, confirmation)
}

fn daemon_cancel_at(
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

fn daemon_review(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_review_at(&socket, task_id)
}

fn daemon_review_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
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

fn daemon_events(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_events_at(&socket, task_id)
}

fn daemon_events_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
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

fn daemon_diff(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_diff_at(&socket, task_id)
}

fn daemon_diff_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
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

fn daemon_mailbox(workdir: &std::path::Path, task_id: &str) -> Result<String, String> {
    let socket = crate::runtime_socket_for(workdir).map_err(|error| error.to_string())?;
    daemon_mailbox_at(&socket, task_id)
}

fn daemon_mailbox_at(socket: &std::path::Path, task_id: &str) -> Result<String, String> {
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

fn daemon_status_at(socket: &std::path::Path) -> Result<String, String> {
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

fn daemon_stop_at(socket: &std::path::Path) -> Result<String, String> {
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

fn daemon_agents_summary_at(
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
fn subagent_children_at(socket: &std::path::Path) -> SubagentListState {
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
fn format_agents_summary(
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
