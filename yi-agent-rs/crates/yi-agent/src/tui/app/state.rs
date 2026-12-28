use super::*;

/// 主循环与 `handle_key` 共用的出向 channel 集合。
///
/// 这些 channel 在整场 TUI 会话里成组存在、成组传递，故打包成一个结构体，
/// 避免每加一个能力就给 `handle_key` 再加一个参数（它已因此长到 25 个）。
pub struct TuiChannels {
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
    pub(crate) fn from_senders(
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
    pub events: Option<tokio::sync::mpsc::Receiver<crate::tui::side::ConversationEvent>>,
    /// 预置的入场标识。
    ///
    /// 生产恒为 `None`：entry 自然由用户敲 `/side` 时分配。测试需要它，是因为
    /// 夹具直接注入脚本化帧，而帧必须带**同一个** entry 才被授权——没有种子
    /// 就只能让测试去猜一个随机 UUID。种子只影响初始值，不改授权判据。
    pub entry_seed: Option<String>,
}

impl SideRuntime {
    /// 无旁支能力。仅测试用(生产一律经 `TuiLaunchParams` 装配)。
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
        events: tokio::sync::mpsc::Receiver<crate::tui::side::ConversationEvent>,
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
pub(crate) fn apply_live_controls(
    controls: &mut crate::tui::slash::TuiLiveControls,
    next: crate::tui::slash::TuiLiveControls,
    loop_bk: &mut LoopBookkeeping,
    title: &mut crate::tui::title::TitleHandle,
    focus_degraded: bool,
) {
    if *controls == next {
        return;
    }
    let notifications_were_on = controls.notifications;
    // 终端拒绝了焦点事件时 `unfocused` 无从判定，按 always 处理（与初始构造
    // 的兜底一致）。热更新不能把这层降级冲掉，否则通知会静默失效。
    // `controls` 仍保存用户配置意图，只有下发给 notifier 的才是钳制后的值。
    let effective_condition = if focus_degraded
        && next.notification_condition == crate::tui::notify::Condition::Unfocused
    {
        crate::tui::notify::Condition::Always
    } else {
        next.notification_condition
    };
    loop_bk
        .notifier
        .configure(next.notification_method, effective_condition);
    if notifications_were_on && !next.notifications {
        // 关掉时丢弃候选：它是旧开关下攒的，之后补发等于「关了还弹」。
        loop_bk.notifications.discard();
    }
    // 标题开关每次都设：`set_enabled` 自己会 diff（关闭时只在写过的情况下
    // 清一次，重开时让下一帧重写一遍），重复调用不会多发字节。
    title.set_enabled(next.terminal_title);
    *controls = next;
}

pub(crate) fn should_notify(condition: crate::tui::notify::Condition, focused: bool) -> bool {
    match condition {
        crate::tui::notify::Condition::Always => true,
        crate::tui::notify::Condition::Unfocused => !focused,
    }
}

/// 待发通知。优先级数字小的压过数字大的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NotificationPriority {
    TurnComplete = 0,
    ApprovalRequested = 1,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingNotification {
    pub(crate) priority: NotificationPriority,
    pub(crate) text: String,
}

/// 把 `AgentEvent` 收敛成「至多一条待发通知」。
///
/// 不直接写字节：通知必须等这一帧画完再发，否则会插进 ANSI 序列中间，
/// 把一帧切开造成渲染残影。
#[derive(Debug, Default)]
pub(crate) struct NotificationState {
    pub(crate) pending: Option<PendingNotification>,
}

impl NotificationState {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 观察一个事件，可能更新候选通知。
    ///
    /// `enabled` 为假时什么都不做；`history` 用于取回合正文（`Done` 不带
    /// 正文），必须在 `push_event` **之前**调用——`push_event` 会在末尾压
    /// 一条 `Separator`，`last_assistant_text` 也就还能跳过它找到正文。
    pub(crate) fn observe(&mut self, event: &AgentEvent, history: &HistoryState, enabled: bool) {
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
    pub(crate) fn take(&mut self) -> Option<PendingNotification> {
        self.pending.take()
    }

    /// 丢弃候选，不发出去。用户刚把通知关掉时调用。
    pub(crate) fn discard(&mut self) {
        self.pending = None;
    }

    #[cfg(test)]
    pub(crate) fn pending_text(&self) -> Option<&str> {
        self.pending.as_ref().map(|p| p.text.as_str())
    }
}

pub trait EventSource {
    /// Poll for an event, waiting up to `timeout`. Returns `Ok(None)` on timeout.
    fn poll(&self, timeout: Duration) -> std::io::Result<Option<Event>>;
}

/// Production event source using crossterm's global event queue.
pub(crate) struct CrosstermEventSource;

impl EventSource for CrosstermEventSource {
    fn poll(&self, timeout: Duration) -> std::io::Result<Option<Event>> {
        if event::poll(timeout)? {
            Ok(Some(event::read()?))
        } else {
            Ok(None)
        }
    }
}

/// 会话级 UI 的初始种子：resume 时把上次的模型选择、effort 覆盖与状态栏
/// token 带回首帧。
///
/// 收成一个结构而不是继续加函数参数：`TuiLaunchParams` 的参数已经很长，
/// 再加三个 `Option`/整数会让调用点难以核对。全新会话用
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

/// What the status bar shows while a `sleep` tool call is in flight.
///
/// Kept on [`SessionUi`] rather than on the agent so the TUI can clear it on
/// turn end (the event stream can drop a `SleepEnded` on cancellation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SleepDisplay {
    /// Requested sleep length in seconds.
    pub(crate) seconds: u64,
    /// Optional reason supplied by the model.
    pub(crate) reason: Option<String>,
}

/// 会话级 UI 状态：用户选的模型与 effort、状态栏、成本累计。
///
/// 这些值「活到下一帧」——任何时刻都可读可写，没有「必须在此之前释放」
/// 的时序约束。把散落的 `let mut` 收在这里，主循环的其余部分才看得清
/// 主流程。
pub(crate) struct SessionUi {
    pub(crate) current_model: String,
    /// 用户选中的清单**显示名**（`/model <name>` 下发后记下，`/model default` 清空）。
    /// 与 `current_model`（driver 回报的 model 串）分开：清单里两条条目可能共用
    /// 同一个 model 串，且 model 串未必等于显示名，故「当前选中」只能按显示名判定。
    /// 启动时为 `None`：TUI 跟随清单 `default_model`。
    pub(crate) current_model_ref: Option<String>,
    /// 本会话的 effort 覆盖（`/effort <tier>` 写入，`/effort default` 清空）。
    /// 生效值不缓存：每次现算（`resolve_effort_state`），因为清单与覆盖都会在
    /// 会话中变化。启动时无覆盖，与 TUI 没有持久化的 thread meta 一致。
    pub(crate) effort_override: Option<String>,
    pub(crate) statusbar_state: StatusBarState,
    pub(crate) cost_tracker: CostTracker,
    /// Session-level persistent mode (`/persistent` or a
    /// `PersistentModeChanged` event). Mirrors the shared controller.
    pub(crate) persistent_mode: bool,
    /// The in-flight `sleep` call, if any (status bar `∞ Sleeping`).
    pub(crate) sleeping: Option<SleepDisplay>,
}

impl SessionUi {
    /// 全新会话入口：等价于 `with_seed(model, &TuiSessionSeed::default())`。
    /// 生产路径统一走 `with_seed`（resume 要带种子），本方法留给测试与「无种子」
    /// 的显式调用点，故在非测试构建里标记为允许未使用。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(model: &str) -> Self {
        Self::with_seed(model, &TuiSessionSeed::default())
    }

    /// [`Self::new`] 加上 resume 带回来的初始种子。
    ///
    /// 全新会话走 `TuiSessionSeed::default()`，与改动前逐字等价（空覆盖、空
    /// token）。状态栏仅在确有历史用量时播种：0/0 直接留空，避免一次无意义的
    /// `seed_tokens(0, 0)`（结果虽相同，但语义上是「没有历史」而非「历史为 0」）。
    pub(crate) fn with_seed(model: &str, seed: &TuiSessionSeed) -> Self {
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
            persistent_mode: false,
            sleeping: None,
        }
    }
}

/// 本进程看到的模型清单。**可变**：本地写入后必须重读，否则
/// 「`/model add` 成功了但列表里没有」是必然结果。
pub(crate) struct ModelState {
    pub(crate) catalog: yi_agent_runtime::models::ModelCatalog,
    pub(crate) path: std::path::PathBuf,
}

impl ModelState {
    /// 用启动时的清单播种。`path` 只用于重读，不在这里读盘：仓库里
    /// 装配时的调用点大多传的是内存清单（测试不该碰 HOME），入口处
    /// 再读一次会把这些测试的清单冲掉。
    pub(crate) fn new(
        catalog: yi_agent_runtime::models::ModelCatalog,
        path: std::path::PathBuf,
    ) -> Self {
        Self { catalog, path }
    }

    /// 重读盘。坏文件按空清单处理（与 `load_catalog_from` 同语义），
    /// 不让一次手改失误把界面卡死。
    pub(crate) fn reload(&mut self) {
        self.catalog = yi_agent_runtime::models::load_catalog_from(&self.path);
    }

    /// 清单默认值可以变，但运行中的 agent 不会因此重建。
    /// 在丢弃旧快照之前固定会话选择，避免列表与 effort 偷偷跟随新默认。
    pub(crate) fn reload_for_session(
        &mut self,
        current_ref: &mut Option<String>,
        model_injected: bool,
    ) {
        if !model_injected && current_ref.is_none() {
            *current_ref = self.catalog.default_model.clone();
        }
        self.reload();
    }

    pub(crate) fn catalog(&self) -> &yi_agent_runtime::models::ModelCatalog {
        &self.catalog
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }
}

/// 循环本身的记账：退出标志、待发消息、在跑的任务、进程快照、视口锚点、
/// 通知状态。
pub(crate) struct LoopBookkeeping {
    pub(crate) pending_quit: bool,
    /// 父审批提示显示时，是否处于「敲命令」模式。
    ///
    /// 这必须与审批裁决分开存：模式本身不表达任何批准意图，只有
    /// `Decision` 模式下的数字/Enter 才会发给父 driver。
    pub(crate) approval_mode: crate::tui::side::ApprovalInputMode,
    /// 进入命令模式前用户正在输入的草稿。Esc 退出时原样恢复，
    /// 避免「按了 / 又按 Esc，已经打了一半的追加内容没了」。
    pub(crate) saved_approval_draft: Option<String>,
    pub(crate) queued: crate::tui::queued::DeliveredInterjections,
    pub(crate) task_registry: RunningTaskRegistry,
    pub(crate) process_events: tokio::sync::broadcast::Receiver<yi_agent_tools::ProcessEvent>,
    pub(crate) process_snapshots: Vec<yi_agent_tools::ManagedProcessSnapshot>,
    pub(crate) process_outputs:
        std::collections::HashMap<String, yi_agent_tools::ProcessReadResult>,
    /// Keep the rendered viewport location so geometry that changes between
    /// frames (such as a resize or newly queued preview) has an old-width anchor.
    pub(crate) previous_viewport: Option<(ViewportAnchor, u16, u16)>,
    /// 终端通知：候选在这里攒着，等这一帧画完再 flush（见下面 `notifications.take()`）。
    pub(crate) notifications: NotificationState,
    /// 真正把通知送出去的终端器（方法 / 触发条件 / 终端环境）。
    /// 与 `notifications` 同属「终端通知」这一件事，故与它同组。
    pub(crate) notifier: crate::tui::notify::Notifier,
    /// 看板弹窗的异步结果通道、代号与轮询计时。
    pub(crate) kanban: KanbanLoopState,
    /// `/kanban start|stop` 的后台结果。斜杠命令本身不能阻塞主循环，所以
    /// 生命周期调用丢到独立线程，结果在这里排队，由帧循环写进历史。
    pub(crate) kanban_slash_results: std::sync::mpsc::Receiver<String>,
    pub(crate) kanban_slash_tx: std::sync::mpsc::Sender<String>,
}

impl LoopBookkeeping {
    pub(crate) fn new(
        process_manager: &yi_agent_tools::ProcessManager,
        notifier: crate::tui::notify::Notifier,
    ) -> Self {
        let (kanban_slash_tx_owned, kanban_slash_rx) = std::sync::mpsc::channel();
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
            kanban_slash_results: kanban_slash_rx,
            kanban_slash_tx: kanban_slash_tx_owned,
        }
    }
}

/// Where the current effective reasoning effort comes from.
///
/// `/effort` must name the source, because "已设置 high" is useless when the
/// user cannot tell whether it is this session's override or the catalog
/// entry's default: the fix differs (clear the override vs edit the entry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffortSource {
    /// No value anywhere: the field is not sent and the model uses its own default.
    Unset,
    /// `/model`-style session override (what `/effort <tier>` sets).
    Session,
    /// The selected catalog entry's `reasoning_effort`.
    Entry,
}

impl EffortSource {
    pub(crate) fn label(self) -> &'static str {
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
pub fn resolve_effort_state(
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
