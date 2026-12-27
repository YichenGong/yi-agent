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
    CommandPopup, McpAction, PopupScope, SlashCommand, TuiConfigSnapshot, help_text_with_flag,
    parse_mcp_args, render_mcp_status,
};
use super::state::RunningTaskRegistry;
use super::statusbar::{
    PersistentBadge, SideStatusLabel, StatusBarState, render_statusbar_with_side_activity,
};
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
mod frame;
mod input_routing;
mod popups;
mod side_flow;
mod slash_exec;
mod state;

use daemon_ops::*;
use frame::*;
use input_routing::*;
use popups::*;
use side_flow::*;
// 三个纯逻辑斜杠辅助函数只在测试里直接调用；生产路径统一走
// `TuiApp::execute_slash_command`。
#[cfg(test)]
use slash_exec::*;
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
///
/// 生产路径改走 [`run_cleanup_steps`]（它带着启动时观测到的能力标志）；这个
/// 无标志包装保留给既有测试，语义等同「两项能力都正常」。
#[cfg(test)]
fn run_cleanup_with<F>(step: F, title: &mut crate::tui::title::TitleHandle) -> Option<io::Error>
where
    F: FnMut(&str) -> io::Result<()>,
{
    run_cleanup_steps(step, title, false, true)
}

/// Cleanup sequence with the terminal capabilities that were actually enabled
/// at startup.
///
/// A console that rejected `EnableFocusChange` / `EnableBracketedPaste` gets
/// the same rejection on the matching disable sequence, which used to bubble
/// out of `run_tui` as a non-zero exit on an otherwise clean quit. Passing the
/// observed capability flags lets the cleanup skip what was never turned on.
fn run_cleanup_steps<F>(
    mut step: F,
    title: &mut crate::tui::title::TitleHandle,
    focus_degraded: bool,
    paste_enabled: bool,
) -> Option<io::Error>
where
    F: FnMut(&str) -> io::Result<()>,
{
    let mut cleanup_error: Option<io::Error> = None;
    let mut steps: Vec<&str> = Vec::with_capacity(4);
    if paste_enabled {
        steps.push("DisableBracketedPaste");
    }
    if !focus_degraded {
        steps.push("DisableFocusChange");
    }
    steps.push("disable_raw_mode");
    steps.push("LeaveAlternateScreen");
    for name in steps {
        if let Err(error) = step(name) {
            cleanup_error.get_or_insert(error);
        }
    }
    // 必须在 `LeaveAlternateScreen` 之后：alternate screen 关闭时多数终端
    // 会重置标题，先写空串等于白写。
    title.clear();
    cleanup_error
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    fn collect_steps(
        focus_degraded: bool,
        paste_enabled: bool,
    ) -> (Vec<String>, Option<io::Error>) {
        let mut title = crate::tui::title::TitleHandle::disabled();
        let mut seen = Vec::new();
        let error = run_cleanup_steps(
            |name| {
                seen.push(name.to_string());
                // Mimic a console that rejects the capability sequences it
                // never accepted at startup: attempting them is what used to
                // turn a clean exit into an `Err`.
                if (!paste_enabled && name == "DisableBracketedPaste")
                    || (focus_degraded && name == "DisableFocusChange")
                {
                    return Err(io::Error::other("unsupported console sequence"));
                }
                Ok(())
            },
            &mut title,
            focus_degraded,
            paste_enabled,
        );
        (seen, error)
    }

    #[test]
    fn cleanup_skips_focus_disable_when_focus_was_degraded() {
        let (steps, error) = collect_steps(true, true);
        assert!(
            !steps.iter().any(|step| step == "DisableFocusChange"),
            "a console that rejected EnableFocusChange must not get DisableFocusChange: {steps:?}"
        );
        assert!(
            error.is_none(),
            "degraded focus must not surface as a cleanup error: {error:?}"
        );
    }

    #[test]
    fn cleanup_skips_bracketed_paste_disable_when_paste_was_disabled() {
        let (steps, error) = collect_steps(false, false);
        assert!(
            !steps.iter().any(|step| step == "DisableBracketedPaste"),
            "a console that rejected EnableBracketedPaste must not get DisableBracketedPaste: {steps:?}"
        );
        assert!(
            error.is_none(),
            "disabled paste must not surface as a cleanup error: {error:?}"
        );
    }

    #[test]
    fn cleanup_keeps_other_steps_when_capabilities_degraded() {
        let (steps, error) = collect_steps(true, false);
        assert_eq!(steps, vec!["disable_raw_mode", "LeaveAlternateScreen"]);
        assert!(error.is_none(), "no cleanup error expected: {error:?}");
    }
}

/// Run the ratatui TUI main loop with the real terminal.
///
/// Everything the session needs arrives in one [`TuiLaunchParams`], so adding a
/// capability never shifts a positional argument at the call site.
pub fn run_tui(params: TuiLaunchParams) -> std::io::Result<()> {
    enable_raw_mode()?;
    // Detect the terminal background BEFORE the alternate screen takes over:
    // the query needs raw mode, and any stray output must land in the normal
    // scrollback rather than inside a frame being drawn.
    let theme = TuiTheme::of(crate::tui::theme::detect_theme_from_terminal());
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen)?;

    // 无 ANSI 的老 conhost 同样不支持 bracketed paste 序列。Windows 上失败
    // 不致命：降级为不启用并记住它从未开启，退出清理才能跳过对应的关闭序列
    // （否则正常退出会因为那次 `Err` 变成非零）。其它平台维持原来的硬失败。
    let paste_enabled = match execute!(stdout, EnableBracketedPaste) {
        Ok(()) => true,
        Err(error) => {
            if cfg!(windows) {
                tracing::info!(error = %error, "bracketed paste unavailable; continuing without it");
                false
            } else {
                return Err(error);
            }
        }
    };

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
    let mut config = params.config;
    config.focus_degraded = focus_degraded;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // 标题：必须在 `workdir` 被 move 进 app 之前取项目名。**只造一份**句柄：
    // 会话期间它归 `TuiApp`（`/title` 之类的开关要能改它），退出时再取回来交给
    // `run_cleanup_with`。早先这里另建了一份只用于清理的句柄，而那份从未
    // `sync` 过，`clear()` 因为内部 `written == false` 直接跳过——终端标题
    // 于是再也没被还原。
    let title = crate::tui::title::TitleHandle::new(
        config.terminal_title,
        crate::tui::notify::is_multiplexed(&crate::tui::notify::TerminalEnv::from_process()),
        &params.workdir,
    );

    let mut app = TuiApp::new(TuiLaunchParams { config, ..params }, theme, title);

    let result = app.run(&mut terminal, &CrosstermEventSource);
    let mut cleanup_title = std::mem::replace(
        &mut app.io.title,
        crate::tui::title::TitleHandle::disabled(),
    );

    // Try every cleanup step so a failed write cannot leave the terminal in another mode.
    let cleanup_error = run_cleanup_steps(
        |name| match name {
            "DisableBracketedPaste" => execute!(terminal.backend_mut(), DisableBracketedPaste),
            "DisableFocusChange" => execute!(terminal.backend_mut(), DisableFocusChange),
            "disable_raw_mode" => disable_raw_mode(),
            _ => execute!(terminal.backend_mut(), LeaveAlternateScreen),
        },
        &mut cleanup_title,
        focus_degraded,
        paste_enabled,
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
        persistent_mode_flag_enabled: false,
    }
}

/// An empty model catalog for tests that thread one through the TUI wrappers
/// but never exercise `/model` or `/effort`. Kept in memory: tests must not
/// touch `HOME`.
#[cfg(test)]
fn catalog_for_tests() -> yi_agent_runtime::models::ModelCatalog {
    yi_agent_runtime::models::ModelCatalog::default()
}

/// Everything a whole-loop test observes after the run: the dropped count and
/// the two values the wrappers used to hand back through `&mut`. The title is
/// handed in but never read back; tests that inspect title writes pass their
/// own recording sink.
#[cfg(test)]
pub(crate) struct TuiTestRun {
    pub(crate) dropped: usize,
    pub(crate) history: HistoryState,
    pub(crate) input: InputLine,
}

/// One bench for every whole-loop TUI test.
///
/// Builds a [`TuiApp`] from defaults, lets a test override only what it cares
/// about, runs the loop, and hands the observable state back. This replaces the
/// four `#[cfg(test)]` forwarding wrappers whose parameter sets had grown to
/// mirror every field of the app.
#[cfg(test)]
pub(crate) struct TuiTestHarness<'a> {
    agent_rx: tokio::sync::mpsc::Receiver<AgentEvent>,
    channels: TuiChannels,
    is_running: &'a std::sync::Arc<std::sync::atomic::AtomicBool>,
    config: &'a TuiConfigSnapshot,
    catalog: &'a yi_agent_runtime::models::ModelCatalog,
    theme: TuiTheme,
    history: Option<HistoryState>,
    input: Option<InputLine>,
    title: crate::tui::title::TitleHandle,
    process_manager: Option<std::sync::Arc<yi_agent_tools::ProcessManager>>,
    workdir: Option<std::path::PathBuf>,
    mcp: Option<std::sync::Arc<yi_agent_mcp::McpManager>>,
    side_runtime: SideRuntime,
}

#[cfg(test)]
impl<'a> TuiTestHarness<'a> {
    pub(crate) fn new(
        agent_rx: tokio::sync::mpsc::Receiver<AgentEvent>,
        channels: TuiChannels,
        is_running: &'a std::sync::Arc<std::sync::atomic::AtomicBool>,
        config: &'a TuiConfigSnapshot,
        catalog: &'a yi_agent_runtime::models::ModelCatalog,
    ) -> Self {
        Self {
            agent_rx,
            channels,
            is_running,
            config,
            catalog,
            theme: TuiTheme::DARK,
            history: None,
            input: None,
            title: crate::tui::title::TitleHandle::disabled(),
            process_manager: None,
            workdir: None,
            mcp: None,
            side_runtime: SideRuntime::disabled(),
        }
    }

    pub(crate) fn theme(mut self, theme: TuiTheme) -> Self {
        self.theme = theme;
        self
    }

    pub(crate) fn history(mut self, history: HistoryState) -> Self {
        self.history = Some(history);
        self
    }

    pub(crate) fn input(mut self, input: InputLine) -> Self {
        self.input = Some(input);
        self
    }

    pub(crate) fn title(mut self, title: crate::tui::title::TitleHandle) -> Self {
        self.title = title;
        self
    }

    pub(crate) fn process_manager(
        mut self,
        process_manager: std::sync::Arc<yi_agent_tools::ProcessManager>,
    ) -> Self {
        self.process_manager = Some(process_manager);
        self
    }

    pub(crate) fn workdir(mut self, workdir: std::path::PathBuf) -> Self {
        self.workdir = Some(workdir);
        self
    }

    pub(crate) fn mcp(mut self, mcp: std::sync::Arc<yi_agent_mcp::McpManager>) -> Self {
        self.mcp = Some(mcp);
        self
    }

    pub(crate) fn side_runtime(mut self, side_runtime: SideRuntime) -> Self {
        self.side_runtime = side_runtime;
        self
    }

    /// Build the app without running it, for tests that drive individual
    /// methods (`plan_frame`, key routing) instead of the whole loop.
    pub(crate) fn build_app(self) -> TuiApp {
        let workdir = self.workdir.unwrap_or_else(std::env::temp_dir);
        let process_manager = self
            .process_manager
            .unwrap_or_else(|| yi_agent_tools::ProcessManager::new(workdir.clone()));
        let mcp = self.mcp.unwrap_or_else(yi_agent_mcp::McpManager::empty);
        let mut app = TuiApp::build(
            self.agent_rx,
            self.channels,
            std::sync::Arc::clone(self.is_running),
            "test-model",
            process_manager,
            workdir,
            mcp,
            self.config,
            self.catalog,
            Vec::new(),
            self.side_runtime,
            self.theme,
            self.title,
            None,
            &TuiSessionSeed::default(),
            None,
        );
        if let Some(history) = self.history {
            app.main_history = history;
        }
        if let Some(input) = self.input {
            app.main_input = input;
        }
        app
    }

    pub(crate) fn run<B: Backend, E: EventSource>(
        self,
        terminal: &mut Terminal<B>,
        events: &E,
    ) -> std::io::Result<TuiTestRun> {
        let mut app = self.build_app();
        let dropped = app.run(terminal, events)?;
        Ok(TuiTestRun {
            dropped,
            history: app.main_history,
            input: app.main_input,
        })
    }
}

/// 旁支会话在 TUI 里的整套状态。
///
/// 与主视图**完全分开**地持有 `HistoryState` / `InputLine`:两份视图各有自己的
/// 转录、草稿、滚动位置与折行缓存。渲染器是共用的（`HistoryView`），所以
/// 主题、resize、CJK 换行、缓存上限对两份视图一致，不需要第二套实现。
pub(crate) struct SideSession {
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
pub(crate) struct KanbanLoopState {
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

/// `/kanban start|stop` 的后台执行体。
///
/// 生命周期调用自己会轮询看板（启动最多 10 秒、停止最多 3 秒），绝不能跑在
/// 帧循环线程上。这里用独立 OS 线程而不是 tokio：斜杠命令是阻塞路径，与其
/// 假设 reactor 存在（测试里往往没有），不如直接起线程。结果经
/// `LoopBookkeeping::kanban_slash_results` 回到下一帧。
fn spawn_kanban_lifecycle(
    tx: std::sync::mpsc::Sender<String>,
    workdir: std::path::PathBuf,
    start: bool,
) {
    std::thread::spawn(move || {
        let result = if start {
            super::kanban_client::start_project_kanban(&workdir)
        } else {
            super::kanban_client::stop_project_kanban(&workdir)
        };
        let label = match result {
            Ok(message) => message,
            Err(error) => error,
        };
        let _ = tx.send(label);
    });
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
    use super::kanban_client::{
        cancel_merge, recover_merge, request_merge, set_project_switch, start_project_kanban,
        stop_project_kanban,
    };
    match action {
        KanbanAction::Refresh => Ok("已刷新看板".to_string()),
        KanbanAction::ToggleSwitch { target_enabled } => {
            set_project_switch(workdir, *target_enabled)
        }
        KanbanAction::StartProject => start_project_kanban(workdir),
        KanbanAction::StopProject => stop_project_kanban(workdir),
        KanbanAction::MergeRequest { card_id } => request_merge(workdir, card_id),
        KanbanAction::MergeCancel { card_id } => cancel_merge(workdir, card_id),
        KanbanAction::MergeRecover {
            card_id,
            action_id,
            target_state,
        } => recover_merge(workdir, card_id, action_id, target_state.as_deref()),
    }
}

/// Everything `run_tui` needs to launch a session.
///
/// Replaces the 17 positional parameters `run_tui` used to take: adding a
/// capability no longer shifts every argument at the call site.
pub struct TuiLaunchParams {
    pub agent_rx: tokio::sync::mpsc::Receiver<AgentEvent>,
    pub channels: TuiChannels,
    pub is_running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub model: String,
    pub process_manager: std::sync::Arc<yi_agent_tools::ProcessManager>,
    pub workdir: std::path::PathBuf,
    pub mcp: std::sync::Arc<yi_agent_mcp::McpManager>,
    pub config: TuiConfigSnapshot,
    pub catalog: yi_agent_runtime::models::ModelCatalog,
    /// resume 时的历史回放。空 vec 等价于全新会话。
    pub replay_cells: Vec<HistoryCell>,
    pub side_runtime: SideRuntime,
    /// `/context` 的只读快照句柄，由 `main.rs` 与 driver 共享同一实例。
    pub context_inspector: Option<std::sync::Arc<yi_agent_core::ContextInspector>>,
    /// resume 带回来的会话初始状态（模型选择 / effort 覆盖 / 状态栏 token）。
    pub session_seed: TuiSessionSeed,
    /// 与 driver / core 共享的会话级 persistent mode 控制器。`None` 时新建
    /// 一个未开启的默认控制器（测试与不接 persistent 的宿主）。
    pub persistent_mode: Option<yi_agent_core::PersistentModeController>,
}

/// Everything this session owns, gathered under one owner.
///
/// The fields gather what used to be a long stack of locals: `env` and `io`
/// hold the session handles, the rest are state.
pub(crate) struct TuiApp {
    pub(crate) env: AppEnv,
    pub(crate) io: AppIo,
    pub(crate) main_history: HistoryState,
    pub(crate) main_input: InputLine,
    /// resume 的 cells，等 `run` 拿到真实终端宽度后再入 history。
    pub(crate) pending_replay: Vec<HistoryCell>,
    pub(crate) side: SideSession,
    pub(crate) session: SessionUi,
    pub(crate) models: ModelState,
    pub(crate) popups: PopupStack,
    pub(crate) controls: crate::tui::slash::TuiLiveControls,
    pub(crate) focused: std::sync::atomic::AtomicBool,
    pub(crate) loop_bk: LoopBookkeeping,
}

/// Session-lifetime handles and the startup config snapshot.
pub(crate) struct AppEnv {
    pub(crate) channels: TuiChannels,
    pub(crate) is_running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(crate) process_manager: std::sync::Arc<yi_agent_tools::ProcessManager>,
    pub(crate) workdir: std::path::PathBuf,
    pub(crate) mcp: std::sync::Arc<yi_agent_mcp::McpManager>,
    pub(crate) config: TuiConfigSnapshot,
    pub(crate) theme: TuiTheme,
    pub(crate) context_inspector: Option<std::sync::Arc<yi_agent_core::ContextInspector>>,
    /// 与 driver / core 共享的会话级 persistent mode 控制器。
    pub(crate) persistent_mode: yi_agent_core::PersistentModeController,
    /// `persistent_mode` 实验开关的实时判定（`/persistent` 执行前的门控）。
    /// 生产传 `yi_agent_flags::is_enabled(PERSISTENT_MODE_FLAG)` 的闭包；
    /// 测试可替换为固定值，避免依赖进程级 build kind。
    pub(crate) persistent_flag_gate: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
}

/// Input receiver, the settings-observer lease, and the terminal title handle.
///
/// `settings_lease` lives here on purpose: held for the whole run, it is the
/// existing invariant that the observing thread covers the entire session.
pub(crate) struct AppIo {
    pub(crate) agent_rx: tokio::sync::mpsc::Receiver<AgentEvent>,
    pub(crate) side_events:
        Option<tokio::sync::mpsc::Receiver<crate::tui::side::ConversationEvent>>,
    pub(crate) settings_lease:
        Option<yi_agent_runtime::live_settings::observer::SettingsObservationLease>,
    pub(crate) settings_wake: Option<tokio::sync::watch::Receiver<u64>>,
    pub(crate) title: crate::tui::title::TitleHandle,
}

impl TuiApp {
    /// `persistent_mode` 实验开关的实时值（`/persistent` 与补全弹窗共用）。
    pub(super) fn persistent_enabled(&self) -> bool {
        (self.env.persistent_flag_gate)()
    }

    /// Production constructor from the launch bundle.
    pub(crate) fn new(
        params: TuiLaunchParams,
        theme: TuiTheme,
        title: crate::tui::title::TitleHandle,
    ) -> Self {
        let TuiLaunchParams {
            agent_rx,
            channels,
            is_running,
            model,
            process_manager,
            workdir,
            mcp,
            config,
            catalog,
            replay_cells,
            side_runtime,
            context_inspector,
            session_seed,
            persistent_mode,
        } = params;
        Self::build(
            agent_rx,
            channels,
            is_running,
            &model,
            process_manager,
            workdir,
            mcp,
            &config,
            &catalog,
            replay_cells,
            side_runtime,
            theme,
            title,
            context_inspector,
            &session_seed,
            persistent_mode,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        agent_rx: tokio::sync::mpsc::Receiver<AgentEvent>,
        mut channels: TuiChannels,
        is_running: std::sync::Arc<std::sync::atomic::AtomicBool>,
        model: &str,
        process_manager: std::sync::Arc<yi_agent_tools::ProcessManager>,
        workdir: std::path::PathBuf,
        mcp: std::sync::Arc<yi_agent_mcp::McpManager>,
        config: &TuiConfigSnapshot,
        catalog: &yi_agent_runtime::models::ModelCatalog,
        replay_cells: Vec<HistoryCell>,
        side_runtime: SideRuntime,
        theme: TuiTheme,
        title: crate::tui::title::TitleHandle,
        context_inspector: Option<std::sync::Arc<yi_agent_core::ContextInspector>>,
        session_seed: &TuiSessionSeed,
        persistent_mode: Option<yi_agent_core::PersistentModeController>,
    ) -> TuiApp {
        let SideRuntime {
            commands: side_commands,
            events: side_events,
            entry_seed,
        } = side_runtime;
        // 旁支命令通道挂在 `TuiChannels.side` 上,于是所有按键/斜杠入口都能从
        // 同一处取到它,不必再往下传一个参数。`None` 表示本会话没有旁支能力。
        channels.side = side_commands;

        // resume 回放要按真实终端宽度折行，构造期还不知道终端多宽，所以在
        // `run` 的第一帧之前统一入账（见 `pending_replay`）。
        let main_history = HistoryState::with_theme(theme);

        let mut side = SideSession::new(theme);
        side.entry_id = entry_seed;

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

        // 观察线程的租约必须活到本循环结束：`Drop` 即停线程，挂在某个帧或某次
        // 请求上会让「别的进程改了设置」在本进程里永远看不到。
        let mut settings_wake = config.live.as_ref().map(|live| live.subscribe());
        if let Some(receiver) = settings_wake.as_mut() {
            // 启动时先清掉可能已经积压的序号：启动快照已经读过了。
            receiver.borrow_and_update();
        }

        TuiApp {
            session: SessionUi::with_seed(model, session_seed),
            models: ModelState::new(catalog.clone(), yi_agent_runtime::models::models_path()),
            popups: PopupStack::new(),
            controls: crate::tui::slash::TuiLiveControls::from_config(config),
            focused: std::sync::atomic::AtomicBool::new(true),
            loop_bk: LoopBookkeeping::new(&process_manager, notifier),
            env: AppEnv {
                channels,
                is_running,
                process_manager,
                workdir,
                mcp,
                config: config.clone(),
                theme,
                context_inspector,
                persistent_mode: persistent_mode.unwrap_or_else(|| {
                    yi_agent_core::PersistentModeController::new(
                        yi_agent_core::PersistentBudgetConfig::from_env(),
                    )
                }),
                persistent_flag_gate: std::sync::Arc::new(|| {
                    yi_agent_flags::is_enabled(yi_agent_flags::registry::PERSISTENT_MODE_FLAG)
                }),
            },
            io: AppIo {
                agent_rx,
                side_events,
                // 观察线程的租约必须活到本循环结束：`Drop` 即停线程。
                settings_lease: config.live.as_ref().map(|live| live.start_observing()),
                settings_wake,
                title,
            },
            main_history,
            main_input: InputLine::new(),
            pending_replay: replay_cells,
            side,
        }
    }

    pub(crate) fn in_side(&self) -> bool {
        self.side.in_side()
    }

    pub(crate) fn active_history(&self) -> &HistoryState {
        if self.side.in_side() {
            &self.side.history
        } else {
            &self.main_history
        }
    }

    pub(crate) fn active_history_mut(&mut self) -> &mut HistoryState {
        if self.side.in_side() {
            &mut self.side.history
        } else {
            &mut self.main_history
        }
    }

    pub(crate) fn active_input(&self) -> &InputLine {
        if self.side.in_side() {
            &self.side.input
        } else {
            &self.main_input
        }
    }

    #[cfg(test)]
    pub(crate) fn active_input_mut(&mut self) -> &mut InputLine {
        if self.side.in_side() {
            &mut self.side.input
        } else {
            &mut self.main_input
        }
    }

    /// The whole main loop: named fields instead of 19 parameters.
    pub(crate) fn run<B: Backend, E: EventSource>(
        &mut self,
        terminal: &mut Terminal<B>,
        events: &E,
    ) -> std::io::Result<usize> {
        // 首次入账 resume 历史：`push` 的折行缓存按宽度分桶，必须等终端
        // 尺寸可知再压入，否则回放会按 0 宽折行。
        if !self.pending_replay.is_empty() {
            let replay_width = terminal.size()?.width;
            for cell in std::mem::take(&mut self.pending_replay) {
                self.main_history.push(cell, replay_width);
            }
        }

        loop {
            // 设置失效 → 重算三个终端行为开关。放在帧首、绘制之前，这样本帧
            // 画出来的就是新值；通知候选也在同一步清掉（见下面 `NotificationState`）。
            if let Some(receiver) = self.io.settings_wake.as_mut()
                && receiver.has_changed().unwrap_or(false)
            {
                receiver.borrow_and_update();
                if let Some(live) = self.env.config.live.as_ref() {
                    let next = live.refresh_controls();
                    apply_live_controls(
                        &mut self.controls,
                        next,
                        &mut self.loop_bk,
                        &mut self.io.title,
                    );
                }
            }

            // 旁支能力只看通道是否在:旁问已是默认功能,不再有实验开关需要每帧判读。
            let side_capable = self.env.channels.side.is_some();

            let size = terminal.size()?;
            let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);

            let mut pending_events = Vec::new();
            while let Ok(event) = self.io.agent_rx.try_recv() {
                pending_events.push(event);
            }
            // 旁支事件走独立通道。它们**只**写旁支视图,所以这里的顺序无关紧要,
            // 正是「父后台输出不改旁支、旁支不改父」的实现点。
            let mut pending_side_events = Vec::new();
            if let Some(rx) = self.io.side_events.as_mut() {
                while let Ok(event) = rx.try_recv() {
                    pending_side_events.push(event);
                }
            }

            // 本帧会「转正」的队列条目：回合结束时排在最前的一条立刻下发并写进
            // 历史。事件按这个高度折行，所以预演要按转正**之后**的样子量。
            let promotion_count = pending_events
                .iter()
                .filter(|event| {
                    matches!(
                        event,
                        AgentEvent::Done { .. } | AgentEvent::Cancelled | AgentEvent::Error(_)
                    )
                })
                .count()
                .min(self.loop_bk.queued.len());

            // 事件写入时的几何。之后事件会让队列真正出队、历史越过视口多占一列
            // 滚动条，所以事件应用完还要 `replan_frame`:键路由、鼠标命中与绘制
            // 读的必须是同一份**事件之后**的几何。
            let mut frame = self.plan_frame(area, &self.loop_bk.queued.items()[promotion_count..]);

            // 视口锚点必须按「本帧事件写入之前」的滚动位置取:只有在内容增长
            // 前看过顶部,才知道要不要把它钉住。
            let viewport_anchor = match self.loop_bk.previous_viewport.take() {
                Some((anchor, previous_width, previous_height))
                    if previous_width != frame.history_text_width
                        || previous_height != frame.history_height =>
                {
                    Some(anchor)
                }
                _ => self
                    .active_history()
                    .capture_viewport_anchor(frame.history_text_width, frame.history_height),
            };

            let draw_text_width = frame.history_text_width;

            for event in &pending_side_events {
                self.side.apply_event(event, draw_text_width);
            }

            for event in pending_events {
                // 主事件必须被旁支视图明确拒绝,而不是「碰巧没人发过来」。
                // 每帧都过一遍路由,零成本（变体不带载荷）,并且一旦有人把主事件
                // 塞进旁支路径,这里立刻能看出来。
                let _ = self.side.apply_main_frame();
                let is_turn_end = matches!(
                    event,
                    AgentEvent::Done { .. } | AgentEvent::Cancelled | AgentEvent::Error(_)
                );
                if let AgentEvent::SubagentRuntimeUnavailable { stage, cause } = &event {
                    // The raw stage/cause pair is logged by the emitter; the user
                    // only needs the remedy, which never varies. The transcript
                    // separator (`runtime_restart_notice`) carries it; there is
                    // deliberately no centered modal -- it covered the transcript
                    // and demanded a keypress before the user could keep typing.
                    tracing::warn!(
                        stage = %stage,
                        cause = %cause,
                        "subagent runtime unavailable for this session"
                    );
                }
                self.route_event(&event);
                // 先应用收据/回推，再处理回合结束。核心保证 `InterjectionsReturned`
                // 排在 `Cancelled`/`Done` 之前；放在回合结束分支之后虽然通常也能生效
                // （二者是相邻的两帧），但那样就依赖事件循环的批处理边界，一旦将来
                // 把一帧内的多个事件合并处理，退回的文本就会被回合结束分支抢先消费。
                // 顺序固定下来后，两种情形都安全。
                apply_interjection_event(
                    &event,
                    &mut self.loop_bk.queued,
                    &mut self.main_input,
                    &mut self.main_history,
                    draw_text_width,
                );
                if let AgentEvent::ModelChanged { model: new_model } = &event {
                    self.session.current_model = new_model.clone();
                }
                // 必须在 `push_event` 之前：`Done` 不带正文，只能从 self.main_history 反查，
                // 而 `push_event` 会立刻压一条 `Separator`。
                self.loop_bk.notifications.observe(
                    &event,
                    &self.main_history,
                    self.controls.notifications,
                );
                self.main_history.push_event(event, draw_text_width);
                // 回合结束:弹出下一条待发消息,立即发送并「转正」进 self.main_history。
                // 发送与转正是同一个动作,不再依赖 driver 是否取走。
                if is_turn_end && let Some(text) = self.loop_bk.queued.on_turn_end() {
                    let _ = self.env.channels.input.try_send(text.clone());
                    self.main_history
                        .push(HistoryCell::UserMessage { text }, draw_text_width);
                }
            }

            // 事件已经写完历史：视口锚点按内容增长后的宽度重新判定。
            // 宽度只可能因为「滚动条要不要占一列」而变,所以这里只重算一次。
            let final_text_width = {
                let history = self.active_history();
                history.text_width(frame.history_width, frame.history_height)
            };
            let viewport_anchor = viewport_anchor.or_else(|| {
                self.active_history()
                    .capture_viewport_anchor(final_text_width, frame.history_height)
            });
            if let Some(anchor) = viewport_anchor {
                self.active_history_mut().restore_viewport_anchor(
                    anchor,
                    final_text_width,
                    frame.history_height,
                );
            } else {
                self.active_history_mut()
                    .reconcile_scroll_offset(final_text_width, frame.history_height);
            }
            self.loop_bk.previous_viewport = self
                .active_history()
                .capture_viewport_anchor(final_text_width, frame.history_height)
                .map(|anchor| (anchor, final_text_width, frame.history_height));

            // 事件已经应用完毕：重新按**事件之后**的真实状态规划这一帧。
            // 转正/回执会真正清掉队列条目（上面的事件按转正后的高度折行，但预览
            // 仍按 pre-event 队列渲染），历史也可能刚越过视口多占一列滚动条。
            // 从这一刻起 `frame` 描述的就是将要绘制的那一帧：键路由、鼠标命中
            // 测试与绘制读同一份 post-event 几何。
            self.replan_frame(&mut frame, area);

            // Advance status bar interpolation + spinner (~30hz).
            self.session.statusbar_state.tick();
            if self.loop_bk.process_events.try_recv().is_ok() {
                refresh_process_snapshots(
                    &self.env.process_manager,
                    &mut self.loop_bk.process_snapshots,
                    &mut self.loop_bk.process_outputs,
                );
                while self.loop_bk.process_events.try_recv().is_ok() {}
            }

            // 在绘制之前同步轨迹流与后台回包：首帧打开详情时快照已经就位，
            // 不再先闪一帧「暂无轨迹」。先启动轮询器再设置开关，否则首帧的
            // 「弹窗已打开」会因为没有句柄而被丢掉。
            self.popups.trace_runtime.ensure_poller(&self.env.workdir);
            self.popups
                .trace_runtime
                .set_popup_open(!self.popups.runtime_popup.is_none());
            sync_trace_streams(
                &mut self.popups.trace_streams,
                &mut self.popups.trace_runtime,
                &mut self.popups.runtime_popup,
                &mut self.popups.subagent_children,
                &self.env.workdir,
                frame.history_width,
            );

            self.draw_frame(terminal, &frame)?;

            // 通知只在两帧之间发：插在帧中间会把 ANSI 序列切断，留下渲染残影。
            //
            // 发送前再读一次镜像，而不是复用入队时的值：候选可能攒了几帧，期间
            // 用户刚把通知关掉，此时发出去就是「关了以后还弹」。
            if let Some(pending) = self.loop_bk.notifications.take() {
                let is_focused = self.focused.load(std::sync::atomic::Ordering::Relaxed);
                if self.controls.notifications
                    && should_notify(self.loop_bk.notifier.condition(), is_focused)
                {
                    let _ = self.loop_bk.notifier.notify(&pending.text);
                }
            }

            // 标题跟随运行态。值没变就不写（`TitleHandle` 内部 diff），所以每帧
            // 调用是安全的：一次会话只在状态翻转点真正写字节。
            self.io.title.sync(
                self.env
                    .is_running
                    .load(std::sync::atomic::Ordering::SeqCst),
            );

            // 探测结果只在帧边界收：`test_connection` 自带 15 秒上限，绝不能
            // 在渲染线程上 `block_on`（那会让界面冻结最多 15 秒）。
            let probe_outcome = self
                .popups
                .model_probe
                .as_mut()
                .and_then(|probe| probe.rx.try_recv().ok());
            if let Some(outcome) = probe_outcome {
                self.popups.model_probe = None;
                let mut saved = false;
                if let Some(wizard) = self.popups.model_wizard.as_mut() {
                    wizard.apply_probe_result(&outcome);
                    if outcome.ok {
                        // 测试通过即保存：这是「验证后才落盘」的一次性流程，
                        // 没有「测过了但先不存」这个中间态。
                        let action =
                            crate::tui::model_wizard::WizardAction::Save(wizard.settings());
                        let command = handle_wizard_action(
                            action,
                            self.models.catalog(),
                            self.models.path(),
                            &mut self.popups.model_probe,
                            &mut self.main_history,
                            frame.history_width,
                        );
                        if let Some(command) = command {
                            dispatch_saved_model(
                                command,
                                &self.env.channels.control,
                                &mut self.session,
                                &mut self.main_history,
                                frame.history_width,
                            );
                        }
                        saved = true;
                    }
                }
                if saved {
                    // 写入后立刻重读：下一帧的 `/model` 列表必须能看到它。
                    self.models.reload();
                    self.popups.model_wizard = None;
                }
            }

            // 看板异步结果：每帧排空。只采纳当前代号、且弹窗仍在 Kanban 页的
            // 结果；迟到的（弹窗已关/已切走/代号已作废）一律丢弃。
            while let Ok(event) = self.loop_bk.kanban.rx.try_recv() {
                let clears_guard = event.clears_poll_guard();
                let applied = apply_kanban_event(
                    &mut self.popups.runtime_popup,
                    self.loop_bk.kanban.generation,
                    event,
                );
                if applied && clears_guard {
                    self.loop_bk.kanban.poll_in_flight = false;
                }
            }
            // `/kanban start|stop` 的后台结果：与弹窗无关，直接写进历史。
            while let Ok(label) = self.loop_bk.kanban_slash_results.try_recv() {
                self.main_history.push(
                    HistoryCell::Separator { label: Some(label) },
                    frame.history_width,
                );
            }
            // 进入 Kanban 页的第一次拉取与每 3 秒的自动轮询都在这里判定。
            poll_kanban_if_due(
                &mut self.loop_bk.kanban,
                &self.popups.runtime_popup,
                &self.env.workdir,
            );

            // Poll for events with timeout (33ms → ~30hz refresh)
            match events.poll(Duration::from_millis(33))? {
                Some(event @ (Event::FocusGained | Event::FocusLost)) => {
                    apply_focus_event(&event, &self.focused);
                }
                Some(Event::Key(key)) => {
                    // Windows emits `KeyEventKind::Release` on every key-up
                    // (crossterm only reports it there; Unix stays Press-only
                    // unless enhancement flags are on). The release carries no
                    // new intent and would double every key: the second Ctrl+C
                    // release would quit on the first Ctrl+C, and a character
                    // release would type its letter twice.
                    if key.kind == crossterm::event::KeyEventKind::Release {
                        continue;
                    }
                    // 退出优先于一切：runtime popup、父审批、旁支补全都不能吞掉
                    // Ctrl+Q / Ctrl+C。判定放在 intercept 之前，是因为 intercept
                    // 一遇到打开的 popup 就整键消费。
                    let visible_target =
                        visible_side_target(&self.side).unwrap_or(ConversationTarget::Main);
                    match decide_exit_key(key, &mut self.loop_bk.pending_quit) {
                        ExitKeyVerdict::Quit => break,
                        ExitKeyVerdict::ArmConfirm => {
                            // 第一次 Ctrl+C：确认态已置位，并且只停**可见**会话。
                            // 真正的停止在这里发，因为 `decide_exit_key` 是纯函数，
                            // 不碰通道。
                            stop_visible_conversation(
                                &visible_target,
                                self.env
                                    .is_running
                                    .load(std::sync::atomic::Ordering::SeqCst),
                                &mut self.side,
                                &self.env.channels,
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
                                self.loop_bk.pending_quit = false;
                            }
                        }
                    }
                    if self.handle_key_intercepts(key, &frame) {
                        continue;
                    }
                    // 路由顺序是硬约束:先应用级退出/弹窗,再**可见视图**,最后才是
                    // 父审批。旁支视图绝不经过主视图的 pending_permission 分支,
                    // 否则在旁支里按 Enter 会替父会话批准一次工具调用。
                    // 用**此刻**的可见视图判断，而不是本帧开头算出的 `in_side`
                    // 快照：旁支帧是在本帧中途才应用的，拿快照路由会让「刚进入
                    // 旁支」后的第一个键落进父输入行。spec §6.1 要求按键与粘贴
                    // 统一选择当前可见的 InputLine。
                    if self.side.in_side() {
                        match handle_side_key(
                            key,
                            &mut self.side,
                            &self.env.channels,
                            &mut self.popups.popup,
                            frame.input_width,
                        ) {
                            KeyOutcome::Quit => break,
                            _ => {
                                let persistent_enabled = self.persistent_enabled();
                                sync_popup(
                                    &mut self.popups.popup,
                                    &self.side.input.buffer,
                                    PopupScope::Side,
                                    persistent_enabled,
                                );
                                continue;
                            }
                        }
                    }
                    let history_area =
                        ratatui::layout::Rect::new(0, 0, frame.history_width, frame.history_height);
                    let history_text_width = self
                        .main_history
                        .text_width(history_area.width, history_area.height);
                    if !self.side.in_side()
                        && self.main_history.pending_permission_info().is_none()
                        && intercept_side_command(
                            key,
                            &mut self.main_input,
                            &mut self.main_history,
                            history_text_width,
                            &self.env.channels,
                            &mut self.side,
                            side_capable,
                        )
                    {
                        // 拦截分支会 `continue`,从而跳过循环末尾那次 `sync_popup`。
                        // 弹窗是按输入缓冲算的:缓冲刚被 `self.main_input.clear()` 清空,
                        // 不在这里同步一次,补全面板就会一直挂在屏幕上,看起来
                        // 像命令没执行。旁支命令同样要遵守「弹窗跟随输入」。
                        let persistent_enabled = self.persistent_enabled();
                        sync_popup(
                            &mut self.popups.popup,
                            &self.main_input.buffer,
                            PopupScope::Main,
                            persistent_enabled,
                        );
                        continue;
                    }
                    // 父审批提示显示时，先走「裁决 vs 命令」模式路由。这必须在
                    // `handle_key` 之前：那里对 Enter 的处理是「默认批准」，而命令
                    // 模式下的 Enter 只执行命令，两者绝不能共用一条分支。
                    if self.main_history.pending_permission_info().is_some() {
                        match route_parent_approval_key(
                            key,
                            &mut self.loop_bk.approval_mode,
                            &mut self.loop_bk.saved_approval_draft,
                            &mut self.main_input,
                            &mut self.main_history,
                            history_text_width,
                            &mut self.side,
                            &self.env.channels,
                            side_capable,
                        ) {
                            ApprovalRoute::Handled(KeyOutcome::Quit) => break,
                            ApprovalRoute::Handled(_) => continue,
                            ApprovalRoute::PassThrough => {}
                        }
                    } else {
                        // 审批消失后模式必须复位，否则下一次审批会凭空处于命令模式。
                        self.loop_bk.approval_mode = crate::tui::side::ApprovalInputMode::Decision;
                        self.loop_bk.saved_approval_draft = None;
                    }
                    // `/model` 的列表要反映盘上现状：桌面端或另一个 shell 可能
                    // 刚加了一条。只在真的触发 `/model`（直接敲 `/model` 或在命令补全
                    // 弹窗里选中了 `model` 并按 Enter）时重读，别的按键不付这个代价
                    // （重读要 stat + parse 一个文件）。
                    if should_reload_models_for_enter(
                        self.side.in_side(),
                        key,
                        &self.main_input.buffer,
                        self.popups.popup.as_ref(),
                    ) {
                        self.models.reload_for_session(
                            &mut self.session.current_model_ref,
                            self.env.config.model_injected,
                        );
                    }
                    // 本帧后面还有几步会写历史（`model_probe` 校验通过后保存模型），
                    // 而按键的滚动夹取必须按**此刻**的内容算宽度与上界——旧实现就是在
                    // 每个按键前现算，改成复用一个帧级快照会重新引入「差一列」。
                    self.refresh_history_bound(&mut frame);
                    // effort 的现算搬到 `TuiApp::handle_key` 里了：它读的就是
                    // `self.session` / `self.models` 的当前值，在这里缓存一份反而
                    // 会漏掉刚被 `/effort`、`/model` 改过的那一版。
                    match self.handle_key(key, &frame) {
                        KeyOutcome::Quit => break,
                        KeyOutcome::Submit(_) => {
                            self.loop_bk.pending_quit = false;
                        }
                        KeyOutcome::ModelSelected(selection) => {
                            // `/model <name>` 已下发:记下用户选中的显示名,供清单
                            // 「← 当前」标记使用;`/model default` 清空(跟随
                            // default_model)。只有命令真的进了 channel 才更新。
                            self.session.current_model_ref = selection;
                        }
                        KeyOutcome::EffortChanged(effort) => {
                            // `/effort <tier>` 已下发:记下本会话覆盖。driver 收到的
                            // 就是这个值,故 TUI 侧不需要回读;下发失败的档位会被
                            // driver 以 `Notice` 告知(渲染在状态行)。
                            self.session.effort_override = effort;
                        }
                        KeyOutcome::OpenModelPicker(kind) => {
                            self.popups.model_picker = Some(match kind {
                                ModelPickerKind::Session => ModelPicker::new_session(
                                    self.models.catalog(),
                                    self.session.current_model_ref.as_deref(),
                                ),
                                ModelPickerKind::Default
                                | ModelPickerKind::Subagent
                                | ModelPickerKind::SubagentRole(_) => {
                                    ModelPicker::new(kind, self.models.catalog())
                                }
                                ModelPickerKind::SubagentRoles => {
                                    ModelPicker::new_subagent_roles(self.models.catalog(), true)
                                }
                            });
                        }
                        KeyOutcome::OpenModelWizard => {
                            self.popups.model_wizard = Some(
                                crate::tui::model_wizard::ModelWizard::new(self.models.catalog()),
                            );
                            self.popups.model_probe = None;
                        }
                        KeyOutcome::OpenAgentDetail(task_id) => {
                            if let Ok(socket) = crate::runtime_socket_for(&self.env.workdir) {
                                self.popups.subagent_children = subagent_children_at(&socket);
                            }
                            open_agent_detail(
                                &mut self.popups.runtime_popup,
                                &self.popups.subagent_children,
                                task_id,
                            );
                            reconcile_open_agents(&mut self.popups);
                        }
                        KeyOutcome::OpenKanban => {
                            self.popups.runtime_popup =
                                RuntimePopup::Kanban(Box::new(KanbanPopup::new_loading()));
                            self.loop_bk.kanban.open();
                            // 复用定时轮询那条路径：`open()` 已把 `last_poll` 置空，
                            // 这里立刻判定就会派发第一次拉取。手写一份重复的
                            // 「置标志 / 记时刻 / 起任务」逻辑只会和它悄悄走散。
                            poll_kanban_if_due(
                                &mut self.loop_bk.kanban,
                                &self.popups.runtime_popup,
                                &self.env.workdir,
                            );
                        }
                        KeyOutcome::None => {}
                    }
                    // After any key, sync popup state with the (possibly modified) buffer
                    let persistent_enabled = self.persistent_enabled();
                    sync_popup(
                        &mut self.popups.popup,
                        &self.main_input.buffer,
                        PopupScope::Main,
                        persistent_enabled,
                    );
                }
                Some(Event::Paste(text)) => {
                    // 向导开着时粘贴落进它当前那一步的编辑器，绝不进提示符。
                    if let Some(wizard) = self.popups.model_wizard.as_mut() {
                        wizard.insert_paste(&text);
                        continue;
                    }
                    if self.popups.model_picker.is_some() {
                        // 选择器没有编辑器；粘贴不能在取消后变成待发送的聊天草稿。
                        continue;
                    }
                    // Typing a message into an open subagent detail owns the paste:
                    // it must land in the detail's compose field, never the main
                    // prompt, or the user's bytes would leak into the wrong view.
                    // Checked after the modals above: a picker/wizard overlay sits
                    // on top of a hidden detail and must absorb the paste first.
                    if self.popups.runtime_popup.route_agents_compose_paste(&text) {
                        continue;
                    }
                    // 粘贴也必须按**可见会话**路由（spec §6.1）。旁支里把字节写进
                    // 父 self.main_input 是「粘贴一条 /back 结果父草稿变了」的直接原因；而走
                    // 父 `handle_paste` 还会被父的待审批守卫整条挡掉——旁支的粘贴
                    // 与父审批无关，用户的字节不该因为别处的审批消失。
                    if self.side.in_side() {
                        handle_side_paste(text, &mut self.side, &mut self.popups.popup);
                    } else {
                        let persistent_enabled = self.persistent_enabled();
                        handle_paste(
                            text,
                            &mut self.main_input,
                            &self.main_history,
                            &self.popups.runtime_popup,
                            &mut self.loop_bk.pending_quit,
                            &mut self.popups.popup,
                            self.loop_bk.approval_mode,
                            persistent_enabled,
                        );
                    }
                }
                Some(Event::Mouse(mouse)) => self.handle_mouse(mouse, &frame),
                _ => {}
            }
        }

        // 观察线程随事件循环结束一起收掉。用阻塞版：本函数就在阻塞线程上跑
        // （`run_tui` 由 `spawn_blocking` 承载），没有 reactor 可供 spawn_blocking。
        // 只 `drop` 也能让线程退出，但那就把「线程真的停了」变成退出路径上的猜测。
        if let Some(lease) = self.io.settings_lease.take() {
            lease.shutdown_blocking();
        }
        // The snapshot poller must not outlive the view it feeds. It checks its stop
        // flag between blocking IPC calls, so this returns promptly without joining.
        self.popups.trace_runtime.stop_background();

        // Messages submitted during the last turn never got their chance to run.
        // Return the count so the caller can report the loss after the terminal is
        // restored (anything printed while the alternate screen is up is erased).
        Ok(self.loop_bk.queued.len())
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

#[allow(clippy::too_many_arguments)]
fn handle_paste(
    text: String,
    input: &mut InputLine,
    history: &HistoryState,
    runtime_popup: &RuntimePopup,
    pending_quit: &mut bool,
    popup: &mut Option<CommandPopup>,
    approval_mode: crate::tui::side::ApprovalInputMode,
    persistent_enabled: bool,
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
    sync_popup(popup, &input.buffer, PopupScope::Main, persistent_enabled);
}

/// Synchronize popup state with the current input buffer.
/// Shows popup when buffer starts with '/' and cursor is in command name region.
/// Hides popup otherwise.
fn sync_popup(
    popup: &mut Option<CommandPopup>,
    buffer: &str,
    scope: PopupScope,
    persistent_enabled: bool,
) {
    // 切视图或实验开关翻转后旧候选必须作废：候选是按视图 + 开关生成的，
    // 留着上一份就等于「显示的候选来自另一个输入分支」。
    if popup
        .as_ref()
        .is_some_and(|p| p.scope() != scope || p.persistent_enabled() != persistent_enabled)
    {
        *popup = None;
    }
    if let Some(filter_text) = buffer.strip_prefix('/') {
        // Check if we're still in the command name region (no space yet)
        let in_name_region = !buffer.contains(' ');
        if in_name_region {
            if let Some(p) = popup.as_mut() {
                p.filter(filter_text);
            } else {
                let mut p = CommandPopup::with_scope_and_flag(scope, persistent_enabled);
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

#[cfg(test)]
mod tests;
